/// AST executor: fork/exec, pipes, redirects, compound commands.
mod value_plan;
pub(crate) use value_plan::standalone_line;

use crate::builtins;
use crate::environment::{AbortKind, ShellState};
use crate::expand::{expand_word, expand_word_to_string, expand_words};
use crate::job::{capture_terminal_modes, restore_terminal_modes, ForegroundJob, Job};
use crate::parser::ast::*;
use crate::pipeline_data::{pipe_identity, ValuePipeCompletions, ValuePipeFile, ValuePipeStage};
use crate::signal;
use crate::traps;
use crate::variables::VarScope;

use nix::errno::Errno;
use nix::sys::wait::{waitpid, WaitStatus};
use nix::unistd::{close, execvp, pipe, setpgid, ForkResult, Pid};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};

fn shell_error(msg: &str) {
    eprintln!("{}", format_shell_error(msg, stderr_supports_color()));
}

fn shell_command_hint(suggestion: &str) {
    eprintln!(
        "{}",
        format_command_hint(suggestion, stderr_supports_color())
    );
}

fn stderr_supports_color() -> bool {
    should_use_color(
        std::io::stderr().is_terminal(),
        std::env::var_os("NO_COLOR").is_some(),
    )
}

fn should_use_color(is_terminal: bool, no_color_is_set: bool) -> bool {
    is_terminal && !no_color_is_set
}

fn format_shell_error(msg: &str, color: bool) -> String {
    if color {
        format!("\x1b[1;31mjsh:\x1b[0m {}", msg)
    } else {
        format!("jsh: {}", msg)
    }
}

fn format_command_hint(suggestion: &str, color: bool) -> String {
    let hint = format!("       did you mean '{suggestion}'?");
    if color {
        format!("\x1b[2;33m{}\x1b[0m", hint)
    } else {
        hint
    }
}

pub fn suggest_command(cmd: &str, state: &mut ShellState) -> Option<String> {
    // Refresh PATH before borrowing the other candidate sets. Earlier sets
    // win ties, so preserve their order without copying the entire cache.
    state.path_cache();
    let candidates = state
        .path_cache_if_scanned()
        .iter()
        .map(String::as_str)
        .chain(crate::command_catalog::builtin_names().iter().copied())
        .chain(state.user_signatures.keys().map(String::as_str))
        .chain(state.aliases.keys().map(String::as_str))
        .chain(state.functions.keys().map(String::as_str));
    crate::value_builtins::closest_name(cmd, candidates)
}

/// Give terminal foreground to `pgrp`, then wait for the process, then reclaim
/// the terminal for the shell's own process group.
fn wait_for_fg(pid: Pid, state: &mut ShellState, launch: Option<TerminalLaunch>) -> i32 {
    let foreground = ForegroundJob::claim(pid, state.interactive);
    if let Some(launch) = launch {
        if let Err(error) = launch.release(1) {
            abort_pipeline_launch(&[pid], Some(pid));
            shell_error(&format!("terminal launch: {error}"));
            return 1;
        }
    }
    let mut job = Job::new(pid, vec![pid], String::new(), false);
    let status = job.wait_foreground();
    finish_foreground(foreground, &job, status, state);
    if job.stop_status().is_some() {
        job.command = format!("(pid {pid})");
        state.jobs.save_stopped(job);
    }
    status
}

fn finish_foreground(foreground: ForegroundJob, job: &Job, status: i32, state: &mut ShellState) {
    foreground.finish(job);
    // The terminal delivered Ctrl-C to the foreground group, not the
    // interactive shell. Unless the user trapped or ignored INT, discard
    // the rest of the submitted command just as for a shell-side interrupt.
    if state.interactive && job.interrupted() && !state.traps.contains_key("INT") {
        // An unguarded failure still gets its ERR trap before unwinding.
        if status != 0
            && !state.trap_runtime.pipeline_negated
            && state.errexit_suppression_depth == 0
            && state.traps.contains_key("ERR")
        {
            state.last_exit_code = status;
            state.set_pipeline_statuses(&job.pipeline_statuses());
            traps::run_err_trap(state);
        }
        signal::SIGINT_RECEIVED.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

fn join_job(pid: Pid, group: Option<Pid>) -> Pid {
    let group = group.unwrap_or(pid);
    let _ = setpgid(pid, group);
    group
}

fn fork_foreground(state: &ShellState) -> io::Result<(ForkResult, Option<TerminalLaunch>)> {
    let launch = if state.interactive && state.job_pgid.is_none() {
        Some(TerminalLaunch::single()?)
    } else {
        None
    };
    // SAFETY: callers reset the signal handlers in the child before running code.
    let forked = unsafe { signal::fork_for_reset() }.map_err(io::Error::from)?;
    Ok((forked, launch))
}

fn start_foreground_child(state: &mut ShellState, launch: Option<TerminalLaunch>) {
    signal::reset_stage_signals(false, state);
    join_child_group(state, launch);
}

fn join_child_group(state: &mut ShellState, launch: Option<TerminalLaunch>) {
    state.job_pgid = Some(join_job(nix::unistd::getpid(), state.job_pgid));
    if let Some(launch) = launch {
        if let Err(error) = launch.await_terminal() {
            shell_error(&format!("terminal launch: {error}"));
            child_exit(1);
        }
    }
}

fn wait_for_child(pid: Pid, state: &mut ShellState, launch: Option<TerminalLaunch>) -> i32 {
    join_job(pid, state.job_pgid);
    if state.job_pgid.is_none()
        && (state.interactive || builtins::shell_option_enabled(state, "monitor"))
    {
        return wait_for_fg(pid, state, launch);
    }
    let _foreground = state
        .job_pgid
        .is_none()
        .then(|| ForegroundJob::claim(pid, false));
    wait_for_exit(pid).0
}

fn wait_for_exit(pid: Pid) -> (i32, bool) {
    loop {
        match waitpid(pid, None) {
            Ok(WaitStatus::Exited(_, code)) => return (code, false),
            Ok(WaitStatus::Signaled(_, sig, _)) => return (128 + sig as i32, true),
            Err(Errno::EINTR) if signal::pending_status().is_none() => continue,
            _ => return (1, false),
        }
    }
}

fn child_exit(code: i32) -> ! {
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    unsafe { nix::libc::_exit(code) }
}

fn exec_error_info(_cmd_name: &str) -> (&'static str, i32) {
    match Errno::last() {
        Errno::EACCES => ("Permission denied", 126),
        Errno::ENOEXEC => ("cannot execute binary file", 126),
        Errno::ENOENT => ("command not found", 127),
        _ => ("command not found", 127),
    }
}

/// Read a few quoted scalars without building the shell's variable tables.
/// Keep the ordering of inherited_variables even when execve supplied
/// duplicate names. Only the last valid UTF-8 value is imported.
#[derive(Default)]
pub(crate) struct StartupEnv {
    entries: Option<Vec<(OsString, OsString)>>,
    initial: Option<crate::cli::InitialEnv>,
    probes: u8,
}

// SHLVL warnings and standalone printf consult getenv, which returns
// the first entry. Leave ambiguous settings to the full shell.
fn special_setting(key: &[u8]) -> u8 {
    match key {
        b"SHLVL" => 1,
        b"LC_ALL" => 2,
        b"LC_CTYPE" => 4,
        b"LANG" => 8,
        b"JSH_PRINTF_COMPAT" => 16,
        _ => 0,
    }
}

/// The CLI reads at most eight names. Avoid allocating a key and a value
/// for every unrelated entry, even on a lookup that ultimately falls back.
fn insert_initial_values(
    _initial: crate::cli::InitialEnv,
    requests: &[(&str, usize)],
    check_settings: bool,
    output: &mut String,
) -> Option<()> {
    use std::ffi::{c_char, CStr};
    #[cfg(not(target_vendor = "apple"))]
    unsafe extern "C" {
        static mut environ: *const *const c_char;
    }
    // SAFETY: InitialEnv is issued only for single-threaded binary startup.
    // The OS provides a null-terminated table of NUL-terminated strings.
    // No environment updates, user code or callbacks occur in this walk.
    // No pointers or borrowed strings escape the lookup.
    unsafe {
        #[cfg(target_vendor = "apple")]
        let mut ptr = *nix::libc::_NSGetEnviron().as_ref()? as *const *const c_char;
        #[cfg(not(target_vendor = "apple"))]
        let mut ptr = environ;
        if ptr.is_null() {
            return None;
        }
        let rows = std::iter::from_fn(|| {
            let entry = *ptr;
            if entry.is_null() {
                return None;
            }
            ptr = ptr.add(1);
            Some(CStr::from_ptr(entry).to_bytes())
        });
        insert_values(rows, requests, check_settings, output)
    }
}

const MAX_STARTUP_NAMES: usize = 8;

// The raw environment is stable only during the initial CLI probe. Resolve
// every name in this word in one walk. Byte offsets refer to the protected
// literal and positional text already in output, before any insertions.
fn insert_values<'a>(
    rows: impl Iterator<Item = &'a [u8]>,
    requests: &[(&str, usize)],
    check_settings: bool,
    output: &mut String,
) -> Option<()> {
    let mut values = [None; MAX_STARTUP_NAMES];
    let values = values.get_mut(..requests.len())?;
    let mut seen = 0;
    for row in rows {
        if check_settings && matches!(row.first(), Some(b'S' | b'L' | b'J')) {
            if let Some(end) = memchr::memchr(b'=', row) {
                let bit = special_setting(&row[..end]);
                if seen & bit != 0 {
                    return None;
                }
                seen |= bit;
            }
        }
        for (&(key, _), slot) in requests.iter().zip(values.iter_mut()) {
            // Rule out different key lengths before comparing name bytes.
            if row.get(key.len()) == Some(&b'=') && row.starts_with(key.as_bytes()) {
                if let Ok(s) = std::str::from_utf8(&row[key.len() + 1..]) {
                    *slot = Some(s);
                }
            }
        }
    }
    let extra = values
        .iter()
        .try_fold(0usize, |total, s| total.checked_add((*s)?.len()))?;
    output.reserve(extra);
    // Reverse order keeps offsets stable even for adjacent variables.
    for (&(_, offset), value) in requests.iter().zip(values.iter()).rev() {
        output.insert_str(offset, (*value)?);
    }
    Some(())
}

impl StartupEnv {
    pub(crate) fn new(initial: Option<crate::cli::InitialEnv>) -> Self {
        Self {
            initial,
            ..Self::default()
        }
    }

    fn snapshot(
        iter: impl Iterator<Item = (OsString, OsString)>,
    ) -> Option<Vec<(OsString, OsString)>> {
        let mut seen = 0u8;
        let mut entries = Vec::with_capacity(iter.size_hint().0);
        for (key, value) in iter {
            let bit = special_setting(key.as_encoded_bytes());
            if seen & bit != 0 {
                return None;
            }
            seen |= bit;
            entries.push((key, value));
        }
        Some(entries)
    }

    /// An unescaped double-quoted word may combine plain scalars with
    /// separators. A dot or subscript could instead start a typed path.
    /// Leave those, operators and special parameters to the parser.
    pub(crate) fn joined(
        &mut self,
        text: &str,
        arg0: &str,
        positional: &[String],
    ) -> Option<String> {
        if text.contains(['\\', '`']) {
            return None;
        }
        let mut parts = text.split('$');
        let mut arg = parts.next()?.to_owned();
        let mut requests = [("", 0); MAX_STARTUP_NAMES];
        let mut count = 0;
        let check_settings = self.probes == 0;
        for (i, part) in parts.enumerate() {
            if i >= MAX_STARTUP_NAMES {
                return None;
            }
            let (name, suffix) = if let Some(braced) = part.strip_prefix('{') {
                // Only a plain name inside braces. Leave operators, lengths,
                // subscripts and alternate positional syntax to the parser.
                let (name, suffix) = braced.split_once('}')?;
                if !crate::environment::is_valid_identifier(name) || suffix.starts_with(['.', '['])
                {
                    return None;
                }
                (name, suffix)
            } else {
                let end = part
                    .find([':', '/', ' ', '\t', '-', '=', ','])
                    .unwrap_or(part.len());
                part.split_at(end)
            };
            match name.as_bytes() {
                b"#" => arg.push_str(&positional.len().to_string()),
                b"0" => arg.push_str(arg0),
                [digit @ b'1'..=b'9'] => arg.push_str(positional.get(usize::from(*digit - b'1'))?),
                _ if self.initial.is_some() => {
                    self.request(name)?;
                    requests[count] = (name, arg.len());
                    count += 1;
                }
                _ => self.append(name, &mut arg)?,
            }
            arg.push_str(suffix);
        }
        if let Some(initial) = self.initial.filter(|_| count != 0) {
            insert_initial_values(initial, &requests[..count], check_settings, &mut arg)?;
        }
        Some(arg)
    }

    /// Expand only a single, protected scalar. An unset name, dynamic
    /// parameter or operator still needs the shell and its option state.
    fn quoted(&mut self, parts: &[WordPart], arg0: &str, positional: &[String]) -> Option<String> {
        let mut arg = String::new();
        for part in parts {
            if let WordPart::Variable(name) = part {
                match name.as_str() {
                    "#" => arg.push_str(&positional.len().to_string()),
                    n if n.as_bytes().first().is_some_and(u8::is_ascii_digit) => {
                        arg.push_str(match n.parse::<usize>().ok()? {
                            0 => arg0,
                            index => positional.get(index - 1)?,
                        });
                    }
                    _ => self.append(name, &mut arg)?,
                }
            } else {
                append_literal_text(std::slice::from_ref(part), &mut arg)?;
            }
        }
        Some(arg)
    }

    fn request(&mut self, name: &str) -> Option<()> {
        // Bound linear lookups. Larger commands can use the normal hash map.
        // Shell initialization and the script's main frame can replace these
        // names before expansion, regardless of their inherited values.
        if usize::from(self.probes) >= MAX_STARTUP_NAMES
            || !crate::environment::is_valid_identifier(name)
            || crate::variables::DYNAMIC_NAMES.contains(&name)
            || name.starts_with("BASH_")
            || matches!(
                name,
                "IFS"
                    | "SHLVL"
                    | "PPID"
                    | "PWD"
                    | "OPTIND"
                    | "OPTERR"
                    | "LINENO"
                    | "FUNCNAME"
                    | "PIPESTATUS"
                    | "_"
            )
        {
            return None;
        }
        self.probes += 1;
        Some(())
    }

    fn append(&mut self, name: &str, output: &mut String) -> Option<()> {
        self.request(name)?;
        if let Some(initial) = self.initial {
            return insert_initial_values(
                initial,
                &[(name, output.len())],
                self.probes == 1,
                output,
            );
        }
        if self.entries.is_none() {
            self.entries = Some(Self::snapshot(std::env::vars_os())?);
        }
        let value = self
            .entries
            .as_ref()?
            .iter()
            .rev()
            .find_map(|(key, value)| if key == name { value.to_str() } else { None })?;
        output.push_str(value);
        Some(())
    }
}

fn foreground_pipeline(command: &CompleteCommand) -> Option<&[Command]> {
    let pipeline = &command.list.first;
    if command.background
        || command.disown
        || !command.list.rest.is_empty()
        || pipeline.timed.is_some()
        || pipeline.negated
    {
        return None;
    }
    Some(&pipeline.commands)
}

/// A leading set that only enables these flags has the same effect as
/// passing them to the CLI for an eligible final command. In particular,
/// nothing here can print options, replace positionals or enable tracing.
fn standalone_options(command: &CompleteCommand) -> bool {
    let Some([Command::Simple(set)]) = foreground_pipeline(command) else {
        return false;
    };
    if !set.assignments.is_empty() || !set.redirects.is_empty() {
        return false;
    }
    let mut words = set.words.iter().map(|word| match word.as_slice() {
        [WordPart::Literal(s)] => Some(s.as_str()),
        _ => None,
    });
    words.next() == Some(Some("set")) && silent_set_flags(words)
}

/// Share the exact same allowlist between the source and AST probes.
/// A nonliteral argument is represented by None, never silently skipped.
pub(crate) fn silent_set_flags<'a>(mut words: impl Iterator<Item = Option<&'a str>>) -> bool {
    let mut any = false;
    while let Some(word) = words.next() {
        any = true;
        match word {
            Some("-e" | "-u" | "-eu" | "-ue") => {}
            Some("-o" | "-eo" | "-uo" | "-euo" | "-ueo")
                if words.next() == Some(Some("pipefail")) => {}
            _ => return false,
        }
    }
    any
}

/// A foreground builtin with protected arguments needs no mutable shell
/// state in a fresh process. Inspect the entire AST before running anything.
/// Even an argument ignored by the builtin can have expansion side effects.
pub(crate) fn try_standalone(
    commands: &[CompleteCommand],
    arg0: &str,
    positional: &mut Vec<String>,
    start: std::time::SystemTime,
    mut env: StartupEnv,
) -> Option<i32> {
    if commands.is_empty() {
        return Some(signal::take_pending_status().unwrap_or(0));
    }
    let command = match commands {
        [only] => only,
        [options, last] if standalone_options(options) => last,
        _ => return None,
    };
    let pipeline = foreground_pipeline(command)?;
    let [Command::Simple(simple)] = pipeline else {
        return value_plan::standalone(pipeline, arg0, positional, env);
    };
    if !simple.redirects.is_empty() || !simple.assignments.is_empty() {
        return None;
    }
    let (head, words) = simple.words.split_first()?;
    let [WordPart::Literal(name)] = head.as_slice() else {
        return None;
    };
    if !matches!(
        name.as_str(),
        "echo" | "printf" | ":" | "true" | "false" | "test" | "["
    ) {
        return None;
    }
    let mut args = Vec::with_capacity(words.len());
    for (i, word) in words.iter().enumerate() {
        let arg = if let [WordPart::DoubleQuoted(parts)] = word.as_slice() {
            // Only a whole "$@" can be expanded as independent arguments.
            if matches!(parts.as_slice(), [WordPart::Variable(name)] if name == "@") {
                if i + 1 == words.len() {
                    return standalone_with_positionals(name, args, positional, start);
                }
                args.extend_from_slice(positional);
                continue;
            }
            env.quoted(parts, arg0, positional)?
        } else {
            let mut arg = String::new();
            append_literal_text(word, &mut arg)?;
            arg
        };
        args.push(arg);
    }
    standalone_builtin(name, &args, start)
}

/// A final "$@" needs no copies of the positional strings. Restore
/// them if printf options or a count assignment need the shell state.
pub(crate) fn standalone_with_positionals(
    name: &str,
    mut args: Vec<String>,
    positional: &mut Vec<String>,
    start: std::time::SystemTime,
) -> Option<i32> {
    if args.is_empty() {
        return standalone_builtin(name, positional, start);
    }
    // In printf FORMAT "$@", the values are already a contiguous slice.
    // Do not allocate and move argv just to add the format at the front.
    if let ("printf", [format]) = (name, args.as_slice()) {
        return standalone_status(|| builtins::standalone_printf(format, positional, start));
    }
    let prefix = args.len();
    args.append(positional);
    let status = standalone_builtin(name, &args, start);
    if status.is_none() {
        positional.extend(args.drain(prefix..));
    }
    status
}

pub(crate) fn standalone_builtin(
    name: &str,
    args: &[String],
    start: std::time::SystemTime,
) -> Option<i32> {
    standalone_status(|| builtins::standalone_builtin(name, args, start))
}

fn standalone_status(run: impl FnOnce() -> Option<i32>) -> Option<i32> {
    if let Some(code) = signal::take_pending_status() {
        return Some(code);
    }
    let status = run()?;
    Some(signal::take_pending_status().unwrap_or(status))
}

pub fn execute_program(commands: &[CompleteCommand], state: &mut ShellState) -> i32 {
    state.program_depth += 1;
    let status = execute_program_body(commands, state);
    state.program_depth -= 1;
    status
}

/// Inside `eval` or `source`, DEBUG and ERR see the individual commands.
/// Once the nested list ends, RETURN, ERR and EXIT see the caller again.
/// Save the outermost command separately for an explicit exit in a function.
pub(crate) fn execute_nested_program(commands: &[CompleteCommand], state: &mut ShellState) -> i32 {
    let caller = state
        .call_stack
        .dynamic_var("BASH_COMMAND")
        .unwrap_or_default()
        .to_owned();
    // At the outermost string evaluation, remember the script or subshell
    // scope that survives it. A -c invocation is itself a command string.
    let outermost = state.trap_runtime.nested_program.is_none();
    let context = state
        .trap_runtime
        .nested_program
        .get_or_insert_with(|| traps::NestedProgram {
            command: caller.clone(),
            base_depth: if state.command_string && !state.in_subshell {
                0
            } else {
                state.return_depth
            },
            unwind: 0,
        });
    let previous = context.unwind;
    context.unwind = state.return_depth.saturating_sub(context.base_depth);
    let status = execute_program(commands, state);
    state.call_stack.set_bash_command(&caller);
    if state.errexit_status.is_some() && keep_exit_frame(state) {
        state.trap_runtime.errexit_frame = Some(crate::callstack::ExitFrame::capture(state));
    }
    if outermost {
        state.trap_runtime.nested_program = None;
        // A script or subshell can leave the nested list before its
        // source frame or the redirect on the builtin is unwound.
        return finish_explicit_exit(state, status);
    }
    if let Some(context) = &mut state.trap_runtime.nested_program {
        context.unwind = previous;
    }
    status
}

fn keep_exit_frame(state: &ShellState) -> bool {
    !state.trap_runtime.redirected_call
        && state.trap_runtime.errexit_frame.is_none()
        && has_exit_trap(state)
}

/// A top-level exit from `-c` unwinds the command string's redirections
/// before running EXIT. In a function the current scope and redirects
/// remain visible. A nested program has its own unwind point above.
fn finish_explicit_exit(state: &mut ShellState, status: i32) -> i32 {
    if !state.trap_runtime.explicit_exit
        || ((state.command_string && !state.in_subshell
            || state.trap_runtime.nested_program.is_some())
            && state.call_stack.function_depth() == 0)
    {
        return status;
    }
    state.trap_runtime.explicit_exit = false;
    if has_exit_trap(state) {
        state.last_exit_code = builtins::EXIT_CODE.load(std::sync::atomic::Ordering::SeqCst);
        return crate::shell::run_exit_trap(state);
    }
    status
}

fn execute_program_body(commands: &[CompleteCommand], state: &mut ShellState) -> i32 {
    // An error that stops a command (a failed expansion, a refused
    // assignment) unwinds nested compound lists and function calls back to
    // here, where bash carries on with the next line; see `AbortKind`.
    state.abort_current_program = false;
    state.abort_fatal = false;
    state.abort_to_outer_line = false;
    state.errexit_status = None;
    state.trap_runtime.errexit_frame = None;
    state.last_failure_exempt = false;
    if exit_requested() {
        let status = builtins::EXIT_CODE.load(std::sync::atomic::Ordering::SeqCst);
        state.last_exit_code = status;
        return status;
    }
    // Nested eval/source and alias programs unwind to the same interactive
    // prompt. Only its outer program consumes an interrupt.
    let signal_status = if state.interactive && state.program_depth > 1 {
        signal::pending_status
    } else {
        signal::take_pending_status
    };
    if let Some(status) = signal_status() {
        state.last_exit_code = status;
        return status;
    }
    traps::run_pending_traps(state);
    let mut last = 0;
    let mut skip_line = false;
    for cmd in commands {
        if skip_line {
            skip_line = !cmd.ends_line;
            continue;
        }
        if let Some(status) = signal_status() {
            last = status;
            state.last_exit_code = status;
            break;
        }
        let outcome = execute_complete_command_outcome(cmd, state, ValuePipeStage::default());
        last = outcome.status;

        if let Some(signal_status) = signal_status() {
            last = signal_status;
            state.last_exit_code = last;
            break;
        }

        if exit_requested() {
            last = builtins::EXIT_CODE.load(std::sync::atomic::Ordering::SeqCst);
            state.last_exit_code = last;
            break;
        }

        if state.abort_current_program {
            if recover_from_abort(state, &mut last, state.program_depth == 1) {
                skip_line = !cmd.ends_line;
                continue;
            }
            state.last_exit_code = last;
            break;
        }

        // A nested list already handled this failure and its ERR trap. Keep
        // unwinding rather than running another iteration or firing it twice.
        if let Some(status) = state.errexit_status {
            last = status;
            state.last_exit_code = last;
            break;
        }

        let stop = after_list_command(state, last, outcome.failure_exempt);
        // `set -e` may also have stopped a trap action run just now.
        if let Some(status) = state.errexit_status {
            last = status;
        }

        if let Some(signal_status) = signal_status() {
            last = signal_status;
            state.last_exit_code = last;
            break;
        }
        if exit_requested() {
            last = builtins::EXIT_CODE.load(std::sync::atomic::Ordering::SeqCst);
            state.last_exit_code = last;
            break;
        }
        if stop || control_flow_requested(state) {
            break;
        }
    }
    state.last_exit_code = last;
    last
}

/// Bookkeeping after each command of a list: report a failure to the ERR
/// trap and `set -e`, then run the actions of signals that arrived while it
/// ran. Returns true when the list must stop.
///
/// Bash runs the ERR trap after every failing command outside a conditional
/// context. A compound command (`{ }`, `if`, a loop) only passes on the
/// status of the inner command that already reported it, so a reported
/// failure is marked exempt for the enclosing lists. A function call, `eval`
/// or `source` is a new simple command and reports again, as in bash.
fn after_list_command(state: &mut ShellState, status: i32, failure_exempt: bool) -> bool {
    if !failure_exempt && status != 0 {
        report_command_failure(state, status);
        if control_flow_requested(state) {
            return true;
        }
    }
    traps::run_pending_traps(state);
    control_flow_requested(state)
}

fn report_command_failure(state: &mut ShellState, status: i32) {
    if state.errexit_suppression_depth != 0 {
        return;
    }
    state.last_exit_code = status;
    traps::run_err_trap(state);
    // An ERR trap may intentionally disable errexit before returning.
    if !control_flow_requested(state) && errexit_active(state) {
        state.errexit_status = Some(status);
    }
    state.last_failure_exempt = true;
}

/// What a loop does after its body (or condition) ran.
enum LoopAction {
    Proceed,
    Break,
    Continue,
}

/// Consume a pending `break N`/`continue N` at this loop level. While levels
/// remain, the flag stays set so the enclosing loop sees it too; for
/// `continue N` only the outermost of the N loops continues.
fn take_loop_control(state: &mut ShellState) -> LoopAction {
    if state.loop_break {
        if state.loop_unwind_levels > 0 {
            state.loop_unwind_levels -= 1;
        } else {
            state.loop_break = false;
        }
        return LoopAction::Break;
    }
    if state.loop_continue {
        if state.loop_unwind_levels > 0 {
            state.loop_unwind_levels -= 1;
            return LoopAction::Break;
        }
        state.loop_continue = false;
        return LoopAction::Continue;
    }
    LoopAction::Proceed
}

/// A command parsed on `line` is about to run: update `$LINENO` and
/// `BASH_COMMAND`, then run the DEBUG trap as bash does before simple
/// commands and `for`/`case`/`select`/`((` headers. A nonzero result
/// asks the caller to skip this command before expanding its words.
fn begin_command(state: &mut ShellState, line: usize, parts: &[&str]) -> i32 {
    state.call_stack.enter_line(line);
    // Inside a trap action, BASH_COMMAND keeps naming the command that was
    // executing when the trap fired.
    if state.trap_runtime.running == 0 {
        state.call_stack.set_command_parts(parts);
    }
    if std::mem::take(&mut state.trap_runtime.skip_next_debug) {
        return 0;
    }
    if state.traps.contains_key("DEBUG") {
        return traps::run_debug_trap(state);
    }
    0
}

/// Leave a forked subshell: run the EXIT trap it set for itself (traps are
/// reset on entry), then exit with the resulting status.
pub(crate) fn exit_subshell(state: &mut ShellState, status: i32) -> ! {
    // A nested list may have run EXIT already and replaced the status
    // of the command that caused it to unwind.
    let status = if exit_requested() {
        builtins::EXIT_CODE.load(std::sync::atomic::Ordering::SeqCst)
    } else {
        state.errexit_status.unwrap_or(status)
    };
    state.last_exit_code = status;
    let status = if state.traps.get("EXIT").is_some_and(|a| !a.is_empty()) {
        crate::shell::run_exit_trap(state)
    } else {
        status
    };
    child_exit(status)
}

#[derive(Clone, Copy, Debug)]
struct CommandOutcome {
    status: i32,
    /// A non-zero result produced in a shell conditional context (`&&`, `||`,
    /// or `!`) does not trigger ERR/errexit.
    failure_exempt: bool,
}

fn exit_requested() -> bool {
    builtins::EXIT_REQUESTED.load(std::sync::atomic::Ordering::SeqCst)
}

/// After an error stopped a command, decide whether its program carries on.
/// Bash skips the rest of the line, leaves `$?` non-zero and reads the next
/// line, without running the ERR trap. A subshell exits instead, and a fatal
/// error ends the program. True when the caller should skip to the next line.
fn recover_from_abort(state: &mut ShellState, last: &mut i32, outer_program: bool) -> bool {
    if state.abort_fatal || state.in_subshell || (state.abort_to_outer_line && !outer_program) {
        return false;
    }
    state.abort_current_program = false;
    state.abort_to_outer_line = false;
    if *last == 0 {
        *last = 1;
    }
    state.last_exit_code = *last;
    true
}

fn control_flow_requested(state: &ShellState) -> bool {
    execution_unwind_requested(state) || state.loop_break || state.loop_continue
}

fn execution_unwind_requested(state: &ShellState) -> bool {
    exit_requested()
        || signal::pending_status().is_some()
        || state.abort_current_program
        || state.errexit_status.is_some()
        || state.return_requested
}

fn errexit_active(state: &ShellState) -> bool {
    state.shell_opts.errexit && state.errexit_suppression_depth == 0
}

fn with_errexit_suppressed<F>(state: &mut ShellState, f: F) -> i32
where
    F: FnOnce(&mut ShellState) -> i32,
{
    state.errexit_suppression_depth += 1;
    let result = f(state);
    state.errexit_suppression_depth -= 1;
    result
}

fn execute_pipeline_in_context(
    pipeline: &Pipeline,
    state: &mut ShellState,
    has_connector: bool,
    value_stage: ValuePipeStage<'_>,
    asynchronous: bool,
) -> i32 {
    // Keep the caller's process-substitution paths valid in a function,
    // but give consumers EOF before the next pipeline (including &&/||).
    let inherited_fds = state.procsub_fds.len();
    let outer = std::mem::replace(&mut state.trap_runtime.pipeline_negated, pipeline.negated);
    // A non-final &&/|| operand suppresses failures throughout its body.
    // A lone ! always exempts the outer status, but only propagates that
    // suppression into nested commands if -e was on at entry.
    let code = if has_connector || (pipeline.negated && state.shell_opts.errexit) {
        with_errexit_suppressed(state, |state| {
            execute_pipeline(pipeline, state, value_stage, asynchronous)
        })
    } else {
        execute_pipeline(pipeline, state, value_stage, asynchronous)
    };
    state.trap_runtime.pipeline_negated = outer;
    state.procsub_fds.truncate(inherited_fds);
    code
}

/// `$PS4` (default `+ `), the xtrace prefix.
pub(crate) fn xtrace_prefix(state: &ShellState) -> String {
    let prefix = state.get_var("PS4").unwrap_or("+ ");
    let mut result = String::new();
    if let Some(first) = prefix.chars().next() {
        result.extend(std::iter::repeat_n(first, state.substitution_depth));
    }
    result.push_str(prefix);
    result
}

/// Quote a traced word the way bash's xtrace does, so a word with spaces or
/// shell metacharacters reads back as one word.
fn xtrace_quote(word: &str) -> String {
    let needs_quotes = word.is_empty()
        || word
            .chars()
            .any(|c| c.is_whitespace() || "\"'$&|;<>()*?[]{}~#!^`\\".contains(c) || c.is_control());
    if needs_quotes {
        format!("'{}'", word.replace('\'', "'\\''"))
    } else {
        word.to_string()
    }
}

/// Keep a trace line together when pipeline children share a pipe. For
/// lines up to PIPE_BUF, one write prevents another stage from splicing
/// its trace between PS4 and the command. A trace error must not change
/// the command status (e.g. stderr redirected to a full filesystem).
pub(crate) fn write_xtrace(mut line: String) {
    line.push('\n');
    let _ = io::stderr().lock().write_all(line.as_bytes());
}

fn xtrace_line(state: &ShellState, words: &[String]) {
    let mut line = xtrace_prefix(state);
    for (i, word) in words.iter().enumerate() {
        if i != 0 {
            line.push(' ');
        }
        line.push_str(&xtrace_quote(word));
    }
    write_xtrace(line);
}

/// Evaluate a `((...))` command or one clause of a `for ((...))` header.
///
/// A malformed or failing expression reports `((: ...` and yields status 1,
/// and the script carries on, as in bash. A failure while *expanding* the text
/// (`(( $((1/0)) ))`, `${x:?}`) is an ordinary expansion error, which aborts.
fn run_arith_clause(expr: &str, state: &mut ShellState) -> Result<i64, i32> {
    ArithmeticClause::new(expr).run(state)
}

/// A loop owns its header tokens for the lifetime of that invocation. Only
/// unexpanded source is stable: a clause containing substitutions must still
/// expand and tokenize anew on every visit.
struct ArithmeticClause<'a> {
    expr: &'a str,
    tokens: Option<crate::expand::ArithmeticTokens<'a>>,
}

impl<'a> ArithmeticClause<'a> {
    fn new(expr: &'a str) -> Self {
        Self { expr, tokens: None }
    }

    /// Bash traces each arithmetic for clause, spelling an omitted one
    /// as `1`. The debugger can suppress the evaluation and yield zero.
    fn run_for(&mut self, state: &mut ShellState, line: usize) -> Result<i64, i32> {
        if !state.traps.is_empty() {
            let expr = if self.expr.is_empty() { "1" } else { self.expr };
            if begin_command(state, line, &["((", expr, "))"]) != 0 {
                return Ok(0);
            }
        }
        if self.expr.is_empty() {
            Ok(1)
        } else {
            self.run(state)
        }
    }

    fn run(&mut self, state: &mut ShellState) -> Result<i64, i32> {
        use std::borrow::Cow;

        let text = if self.tokens.is_some() {
            Cow::Borrowed(self.expr)
        } else {
            crate::expand::expand_arithmetic_text(self.expr, state)
                .ok_or_else(|| report_expansion_error(state).unwrap_or(1))?
        };
        if state.shell_opts.xtrace {
            write_xtrace(format!("{}(( {text} ))", xtrace_prefix(state)));
        }
        let result = match text {
            Cow::Borrowed(source) => self
                .tokens
                .get_or_insert_with(|| crate::expand::ArithmeticTokens::parse(source))
                .evaluate(state),
            Cow::Owned(text) => crate::expand::evaluate_arithmetic_text(&text, state),
        };
        result.map_err(|message| {
            // An unbound variable under `set -u` comes back as an expansion
            // error, which is fatal here too.
            if let Some(code) = report_expansion_error(state) {
                return code;
            }
            eprintln!("jsh: ((: {message}");
            1
        })
    }
}

pub(crate) fn report_expansion_error(state: &mut ShellState) -> Option<i32> {
    state.take_expansion_failure().map(|(message, kind)| {
        if let Some(status) = signal::pending_status() {
            return status;
        }
        eprintln!("jsh: {}", message);
        handle_expansion_failure(state, message, kind)
    })
}

fn handle_expansion_failure(state: &mut ShellState, message: String, kind: AbortKind) -> i32 {
    let status = match kind {
        AbortKind::Unbound => state.unbound_status(),
        AbortKind::AssignmentExpansion => state.assignment_expansion_status(),
        _ => 1,
    };
    state.set_error(message, status);
    state.last_exit_code = status;
    if kind == AbortKind::Unbound && state.interactive {
        return status;
    }
    state.abort_program(kind);
    // Under -e an unbound expansion invokes EXIT in the failing scope,
    // even in a conditional context where a nonzero command would not.
    if kind == AbortKind::Unbound && state.shell_opts.errexit && has_exit_trap(state) {
        return crate::shell::run_exit_trap(state);
    }
    status
}

fn has_exit_trap(state: &ShellState) -> bool {
    state.trap_runtime.exit_status.is_none()
        && state
            .traps
            .get("EXIT")
            .is_some_and(|action| !action.is_empty())
}

pub fn execute_complete_command(cmd: &CompleteCommand, state: &mut ShellState) -> i32 {
    execute_complete_command_outcome(cmd, state, ValuePipeStage::default()).status
}

fn execute_complete_command_outcome(
    cmd: &CompleteCommand,
    state: &mut ShellState,
    value_stage: ValuePipeStage<'_>,
) -> CommandOutcome {
    // Sweep up any finished process-substitution children (non-blocking).
    state.reap_procsubs();
    // Phase 5b: drop inline-closure stash from the prior top-level command.
    state.inline_closures.clear();
    if cmd.background {
        // Fork for background execution
        match unsafe { signal::fork_for_reset() } {
            Ok(ForkResult::Child) => {
                traps::enter_subshell(state);
                let unmonitored = !builtins::shell_option_enabled(state, "monitor");
                signal::reset_job_signals(unmonitored);
                if unmonitored {
                    state.trap_runtime.background_group = match cmd.list.first.commands.as_slice() {
                        [command] if cmd.list.rest.is_empty() => {
                            traps::BackgroundGroup::for_command(command)
                        }
                        _ => traps::BackgroundGroup::List,
                    };
                }
                let pid = nix::unistd::getpid();
                state.job_pgid = Some(join_job(pid, state.job_pgid));
                // With job control off, asynchronous lists read from /dev/null
                // unless an explicit redirection or pipeline supplies their input.
                if unmonitored {
                    if let Err(error) =
                        File::open("/dev/null").and_then(|file| redirect_file(file, &[0]))
                    {
                        shell_error(&format!("/dev/null: {error}"));
                        child_exit(1);
                    }
                }
                state.interactive = false;
                // Like bash, a lone simple command replaces the forked shell
                // instead of running as its grandchild, so `$!` is the
                // command's own PID and `kill $!` reaches it.
                let code = match lone_simple_command(&cmd.list) {
                    Some(simple) => {
                        execute_simple_with_mode(simple, state, false, ValuePipeStage::default())
                            .unwrap_or(0)
                    }
                    None => {
                        execute_and_or(&cmd.list, state, ValuePipeStage::default(), unmonitored)
                            .status
                    }
                };
                exit_subshell(state, code);
            }
            Ok(ForkResult::Parent { child }) => {
                join_job(child, state.job_pgid);
                state.last_bg_pid = Some(child.as_raw() as u32);
                if !cmd.disown {
                    let jid = state.jobs.add_background(
                        child,
                        crate::parser::unparse::format_job(cmd),
                        state.job_pgid.is_none(),
                    );
                    // Like bash, only an interactive shell announces the job.
                    if state.interactive {
                        eprintln!("[{}] {}", jid, child);
                    }
                }
                state.last_exit_code = 0;
                return CommandOutcome {
                    status: 0,
                    failure_exempt: true,
                };
            }
            Err(e) => {
                eprintln!("jsh: fork failed: {}", e);
                state.last_exit_code = 1;
                return CommandOutcome {
                    status: 1,
                    failure_exempt: false,
                };
            }
        }
    }

    let outcome = execute_and_or(&cmd.list, state, value_stage, false);
    state.last_exit_code = outcome.status;
    state.last_failure_exempt = outcome.failure_exempt;
    outcome
}

/// The single simple command an AND-OR list consists of, if that is all it is.
fn lone_simple_command(list: &AndOrList) -> Option<&SimpleCommand> {
    let pipeline = &list.first;
    if !list.rest.is_empty() || pipeline.negated || pipeline.timed.is_some() {
        return None;
    }
    match pipeline.commands.as_slice() {
        [Command::Simple(simple)] => Some(simple),
        _ => None,
    }
}

fn execute_and_or(
    list: &AndOrList,
    state: &mut ShellState,
    value_stage: ValuePipeStage<'_>,
    asynchronous: bool,
) -> CommandOutcome {
    let mut code = execute_pipeline_in_context(
        &list.first,
        state,
        !list.rest.is_empty(),
        value_stage,
        // Only a directly backgrounded pipeline starts asynchronous stages.
        // Foreground stages inside && and || can still inherit job ignores.
        asynchronous && list.rest.is_empty(),
    );
    let mut inherited_exemption = state.last_failure_exempt;
    // `$?` is observable while expanding the next pipeline in the same
    // AND-OR list, not only after the complete command finishes.
    state.last_exit_code = code;
    let mut last_executed = 0usize;

    for (index, (conn, pipeline)) in list.rest.iter().enumerate() {
        if control_flow_requested(state) {
            break;
        }
        let execute = match conn {
            Connector::And => code == 0,
            Connector::Or => code != 0,
        };
        // `kill -USR1 $$ && next`: the trap runs before `next`, as in bash.
        traps::run_pending_traps(state);
        if control_flow_requested(state) {
            break;
        }
        if execute {
            let has_following_connector = index + 1 < list.rest.len();
            code = execute_pipeline_in_context(
                pipeline,
                state,
                has_following_connector,
                ValuePipeStage::default(),
                false,
            );
            inherited_exemption = state.last_failure_exempt;
            state.last_exit_code = code;
            last_executed = index + 1;
        }
    }

    let final_pipeline = if last_executed == 0 {
        &list.first
    } else {
        &list.rest[last_executed - 1].1
    };
    CommandOutcome {
        status: code,
        failure_exempt: final_pipeline.negated
            || last_executed < list.rest.len()
            || inherited_exemption,
    }
}

/// True if `cmd` is a `Simple` command whose head literal names a value-aware
/// builtin AND has no redirects / assignments. Conservative: any expansion
/// in the command name disqualifies (we don't want to side-effect expansion).
fn is_value_aware_command(cmd: &Command) -> bool {
    let simple = match cmd {
        Command::Simple(s) => s,
        _ => return false,
    };
    if !simple.redirects.is_empty() || !simple.assignments.is_empty() {
        return false;
    }
    let first = match simple.words.first() {
        Some(w) => w,
        None => return false,
    };
    // Only accept the trivial case: a single literal word part.
    if first.len() != 1 {
        return false;
    }
    let name = match &first[0] {
        WordPart::Literal(s) => s.as_str(),
        _ => return false,
    };
    crate::value_builtins::is_value_aware_in_pipeline(name)
}

fn could_run_value_adapter(cmd: &Command, state: &ShellState) -> bool {
    let Command::Simple(simple) = cmd else {
        return false;
    };
    match simple.words.first().map(Vec::as_slice) {
        Some([WordPart::Literal(name)]) => {
            matches!(name.as_str(), "builtin" | "command")
                || builtins::runs_value_adapter(name)
                || state.aliases.contains_key(name)
                // Stage setup happens before DEBUG can bind this name to a
                // value adapter. Reserve completion metadata in that case.
                || (state.trap_runtime.running == 0 && state.traps.contains_key("DEBUG"))
        }
        Some(_) => true, // an expanded command name can still select a builtin
        None => false,
    }
}

fn prepare_deferred_for_next_stage(
    output: crate::pipeline_data::PipelineData,
    next: Option<&Command>,
    state: &ShellState,
    borrowed_stdin: bool,
) -> Result<crate::pipeline_data::PipelineData, i32> {
    use crate::pipeline_data::PipelineData;

    // Eager reducers must not hand a partial result to a subsequent
    // command, which might have side effects or start another pipeline.
    crate::pipeline_data::check_stream_completion()?;
    if !matches!(&output, PipelineData::DeferredValues(_)) {
        return Ok(output);
    }
    if let Some(Command::Simple(next)) = next {
        // A table merge limits its input like zip. A record merge passes
        // downstream demand through to the preceding deferred stage.
        let prefix_consumer = matches!(
            next.words.first().map(Vec::as_slice),
            Some([WordPart::Literal(name)]) if matches!(name.as_str(), "take" | "first" | "zip" | "merge")
        );
        // The inherited input iterator owns stdin until it is drained or
        // dropped. Materialize before a command substitution can read it.
        if prefix_consumer
            && (!borrowed_stdin
                || next.words[1..]
                    .iter()
                    .all(|word| crate::expand::preview_word(word, state).is_some()))
        {
            return Ok(output);
        }
    }
    output.materialize_deferred_values()
}

/// The slice commands still execute normally. Keeping them in the pipeline
/// preserves their argument validation, expansion order, and rendering.
fn run_value_stage(
    run: crate::value_builtins::ValueBuiltin,
    name: &str,
    input: crate::pipeline_data::PipelineData,
    args: &[String],
    downstream: &[Command],
    live_stdin: bool,
    state: &mut ShellState,
) -> Result<crate::pipeline_data::PipelineData, i32> {
    if name == "par-each" && input.is_stream() {
        let batch = (downstream.is_empty() && !live_stdin)
            || crate::shadowing::in_process_stream_demand(downstream, state)
                == Some(crate::shadowing::StreamDemand::Drain);
        return crate::value_builtins::par_each(input, args, state, batch);
    }
    if matches!(name, "sort" | "sort-by") {
        if let Some(limit) = crate::shadowing::sort_limit(downstream, state) {
            return crate::value_builtins::sort(input, name, args, Some(limit));
        }
    }
    run(input, args, state)
}

/// Run a pipeline composed entirely of value-aware builtins in-process.
/// On error report both the originating stage and its status.
fn execute_value_pipeline(cmds: &[Command], state: &mut ShellState) -> Result<(), (usize, i32)> {
    use crate::pipeline_data::{PipelineData, MAX_VALUE_PIPE_INPUT_BYTES};
    crate::pipeline_data::clear_stream_failure();

    let mut plan = value_plan::ValuePlan::new(cmds);
    let mut data = PipelineData::Empty;
    for (i, cmd) in cmds.iter().enumerate() {
        let simple = match cmd {
            Command::Simple(s) => s,
            _ => unreachable!("is_value_aware_command gate"),
        };
        // Expand the args (the head is known to be a literal, so expand_words is fine).
        let expanded = expand_words(&simple.words, state);
        if let Some(code) = report_expansion_error(state) {
            return Err((i, code));
        }
        if expanded.is_empty() {
            continue;
        }
        let name = &expanded[0];
        let args = &expanded[1..];
        let f = match crate::value_builtins::value_builtin(name) {
            Some(f) => f,
            None => {
                crate::io_guard::diagnostic(format_args!(
                    "jsh: {}: not value-aware (shouldn't happen)",
                    name
                ));
                return Err((i, 1));
            }
        };
        if let Some(sig) = crate::signature::SIGNATURES.get(name.as_str()) {
            if let Err(msg) = sig.validate_args(args) {
                crate::io_guard::diagnostic(format_args!("jsh: {}", msg));
                state.set_error(msg, 2);
                return Err((i, 2));
            }
        }
        // A file operand can be dynamic. Expand it once before deciding
        // whether this pipeline borrows stdin from the enclosing shell.
        if i == 0
            && !crate::value_builtins::ignores_input_with_args(name, args)
            && !std::io::stdin().is_terminal()
        {
            if crate::value_builtins::streams_stdin(name, args) {
                plan.stdin_demand = crate::shadowing::in_process_stream_demand(&cmds[1..], state);
            }
            if plan.stdin_demand.is_none() {
                match crate::io_guard::read_to_end_bounded(
                    std::io::stdin().lock(),
                    MAX_VALUE_PIPE_INPUT_BYTES,
                ) {
                    Ok(bytes) if !bytes.is_empty() => data = PipelineData::Bytes(bytes),
                    Ok(_) => {}
                    Err(error) => {
                        crate::io_guard::diagnostic(format_args!(
                            "jsh: value pipeline stdin: {error}"
                        ));
                        state.last_exit_code = 1;
                        return Err((i, 1));
                    }
                }
            }
        }
        let result = plan.run(i, f, &expanded, data, state).and_then(|out| {
            prepare_deferred_for_next_stage(
                out.interruptible_at(Some(i)),
                cmds.get(i + 1),
                state,
                plan.stdin_demand.is_some(),
            )
        });
        match result {
            Ok(out) => data = out,
            Err(code) => {
                // A lazy upstream stage that failed explains why this stage
                // saw a truncated input; nothing else has reported it.
                if let Some(error) = crate::pipeline_data::take_stream_error() {
                    crate::io_guard::diagnostic(format_args!("jsh: {error}"));
                    state.set_error(error.message, code);
                    return Err((error.stage.unwrap_or(i), code));
                }
                return Err((i, code));
            }
        }
        // Last command should print to stdout
        if i == cmds.len() - 1 {
            if let Err(e) = data.write_to_stdout() {
                // An interrupt or termination request cut the output short;
                // the executor reports the signal's status, not an error.
                if e.kind() == std::io::ErrorKind::Interrupted {
                    return Err((i, crate::signal::pending_status().unwrap_or(1)));
                }
                crate::io_guard::diagnostic(format_args!("jsh: {}", e));
                let stage = e
                    .get_ref()
                    .and_then(|error| error.downcast_ref::<crate::pipeline_data::StreamFailure>())
                    .and_then(|failure| failure.stage)
                    .unwrap_or(i);
                state.set_error(e.to_string(), 1);
                return Err((stage, 1));
            }
            data = PipelineData::Empty;
        }
    }
    Ok(())
}

fn execute_pipeline(
    pipeline: &Pipeline,
    state: &mut ShellState,
    value_stage: ValuePipeStage<'_>,
    asynchronous: bool,
) -> i32 {
    let Some(format) = pipeline.timed else {
        return execute_untimed_pipeline(pipeline, state, value_stage, asynchronous);
    };
    let start = TimeSample::now();
    let code = execute_untimed_pipeline(pipeline, state, value_stage, asynchronous);
    report_time(format, &start, state);
    code
}

/// CPU and wall-clock reading for the `time` reserved word. Like bash it
/// counts the shell itself plus every child it has waited for.
struct TimeSample {
    wall: std::time::Instant,
    user: std::time::Duration,
    sys: std::time::Duration,
}

impl TimeSample {
    fn now() -> Self {
        fn usage(who: nix::libc::c_int) -> (std::time::Duration, std::time::Duration) {
            let to_duration = |tv: nix::libc::timeval| {
                std::time::Duration::new(
                    u64::try_from(tv.tv_sec).unwrap_or(0),
                    u32::try_from(tv.tv_usec).unwrap_or(0).min(999_999) * 1000,
                )
            };
            // SAFETY: getrusage fills the zero-initialised struct it is given.
            let mut usage: nix::libc::rusage = unsafe { std::mem::zeroed() };
            if unsafe { nix::libc::getrusage(who, &mut usage) } != 0 {
                return Default::default();
            }
            (to_duration(usage.ru_utime), to_duration(usage.ru_stime))
        }
        let (self_user, self_sys) = usage(nix::libc::RUSAGE_SELF);
        let (child_user, child_sys) = usage(nix::libc::RUSAGE_CHILDREN);
        TimeSample {
            wall: std::time::Instant::now(),
            user: self_user + child_user,
            sys: self_sys + child_sys,
        }
    }
}

/// Bash's `time` report when `TIMEFORMAT` is unset.
const DEFAULT_TIMEFORMAT: &str = "\nreal\t%3lR\nuser\t%3lU\nsys\t%3lS";
/// `time -p`.
const POSIX_TIMEFORMAT: &str = "real %2R\nuser %2U\nsys %2S";

fn report_time(format: TimeFormat, start: &TimeSample, state: &ShellState) {
    let end = TimeSample::now();
    let real = end.wall.duration_since(start.wall);
    let user = end.user.saturating_sub(start.user);
    let sys = end.sys.saturating_sub(start.sys);
    let template = match format {
        TimeFormat::Posix => POSIX_TIMEFORMAT,
        TimeFormat::Shell => state.get_var("TIMEFORMAT").unwrap_or(DEFAULT_TIMEFORMAT),
    };
    // A null TIMEFORMAT turns the report off.
    if template.is_empty() {
        return;
    }
    let mut stderr = io::stderr().lock();
    let _ = match render_time_format(template, real, user, sys) {
        Ok(report) => writeln!(stderr, "{report}"),
        Err(bad) => writeln!(stderr, "jsh: TIMEFORMAT: `{bad}': invalid format character"),
    };
}

/// Whole seconds and rounded milliseconds, as bash's `timeval_to_secs`.
fn seconds_and_millis(duration: std::time::Duration) -> (u64, u64) {
    let micros = u64::from(duration.subsec_micros());
    let mut millis = micros / 1000 + u64::from(micros % 1000 >= 500);
    let mut seconds = duration.as_secs();
    if millis >= 1000 {
        seconds += 1;
        millis -= 1000;
    }
    (seconds, millis)
}

/// One `TIMEFORMAT` value: `precision` (0-3) truncated digits of the
/// millisecond fraction, and with `long` the `XmY.ZZZs` form.
fn format_time_value(precision: u32, long: bool, seconds: u64, millis: u64) -> String {
    let mut out = String::new();
    let mut seconds = seconds;
    if long {
        out.push_str(&format!("{}m", seconds / 60));
        seconds %= 60;
    }
    out.push_str(&seconds.to_string());
    if precision > 0 {
        let fraction = format!("{millis:03}");
        out.push('.');
        out.push_str(&fraction[..precision as usize]);
    }
    if long {
        out.push('s');
    }
    out
}

/// Expand a `TIMEFORMAT` template: `%%`, `%P` (CPU percentage) and
/// `%[p][l]R|U|S`. An unknown escape aborts the report, as in bash.
fn render_time_format(
    template: &str,
    real: std::time::Duration,
    user: std::time::Duration,
    sys: std::time::Duration,
) -> Result<String, char> {
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' || chars.peek().is_none() {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('%') => {
                chars.next();
                out.push('%');
            }
            Some('P') => {
                chars.next();
                // Hundredths of a percent, as bash's timeval_to_cpu.
                let cpu = match real.as_micros() {
                    0 => 0,
                    wall => (user + sys).as_micros().saturating_mul(10_000) / wall,
                };
                let cpu = u64::try_from(cpu).unwrap_or(u64::MAX);
                out.push_str(&format_time_value(2, false, cpu / 100, (cpu % 100) * 10));
            }
            _ => {
                let mut precision = 3;
                if let Some(digit) = chars.peek().and_then(|d| d.to_digit(10)) {
                    chars.next();
                    precision = digit.min(3);
                }
                let long = chars.next_if_eq(&'l').is_some();
                let value = match chars.next() {
                    Some('R' | 'E') => real,
                    Some('U') => user,
                    Some('S') => sys,
                    other => return Err(other.unwrap_or(' ')),
                };
                let (seconds, millis) = seconds_and_millis(value);
                out.push_str(&format_time_value(precision, long, seconds, millis));
            }
        }
    }
    Ok(out)
}

fn execute_untimed_pipeline(
    pipeline: &Pipeline,
    state: &mut ShellState,
    value_stage: ValuePipeStage<'_>,
    asynchronous: bool,
) -> i32 {
    state.last_failure_exempt = false;
    let cmds = &pipeline.commands;

    // A bare `!` or `time` applies to an empty command with status zero.
    if cmds.is_empty() {
        state.set_pipeline_statuses(&[0]);
        return i32::from(pipeline.negated);
    }

    if let [command] = cmds.as_slice() {
        // A failed redirect on a compound command stops this level before
        // inversion or publication of a new PIPESTATUS. A failure *inside*
        // the command body is an ordinary status and can still be inverted.
        let raw = match command {
            Command::Compound(compound) => {
                match try_execute_compound(compound, state, pipeline.negated) {
                    Ok(code) => code,
                    Err(code) => return code,
                }
            }
            Command::Simple(cmd) if is_conditional(cmd) => {
                return execute_conditional(cmd, state, value_stage, pipeline.negated);
            }
            Command::Simple(cmd) => {
                let Some(code) = execute_simple_with_mode(cmd, state, true, value_stage) else {
                    // A skipped simple command succeeds without publishing
                    // a new PIPESTATUS, even when the previous pipeline failed.
                    return i32::from(pipeline.negated);
                };
                state.last_failure_exempt = false;
                code
            }
            _ => execute_command_with_pipe(command, state, true, value_stage),
        };
        // A failing nested list or expansion is already unwinding. Do
        // not invert its exit status or replace the failing PIPESTATUS
        // with that of the enclosing function, source or eval.
        if state.abort_current_program || state.errexit_status.is_some() {
            if raw >= 128 {
                state.set_pipeline_statuses(&[raw]);
            }
            return raw;
        }
        let code = if pipeline.negated {
            i32::from(raw == 0)
        } else {
            raw
        };
        match command {
            Command::Compound(CompoundCommand::Arithmetic { .. }) => {
                state.set_pipeline_statuses(&[code]);
            }
            Command::Simple(_) | Command::Compound(CompoundCommand::Subshell { .. }) => {
                state.set_pipeline_statuses(&[raw]);
            }
            // Groups and control flow expose their last executed pipeline.
            // An empty loop or an unmatched case retains the previous one.
            Command::Compound(_) | Command::FunctionDef { .. } => {}
        }
        return code;
    }

    // Keep typed stages together. A simple file destination for the final
    // serializer can use the same path if every upstream stage is pure.
    // Always check for a system program or user-defined command override.
    let output_redirects = if cmds.iter().all(is_value_aware_command) {
        Some(&[][..])
    } else {
        crate::shadowing::redirected_value_output(cmds, state)
    };
    if let Some(redirects) = output_redirects.filter(|_| {
        !state.traps.contains_key("DEBUG")
            && crate::shadowing::value_pipeline_runs_builtins(cmds, state)
    }) {
        // A failed producer invalidates every dependent stage. Preserve
        // the original status as the pipeline's answer, including when a
        // lazy failure only becomes visible during final serialization.
        let mut statuses = vec![0; cmds.len()];
        let result = match setup_redirects(redirects, state) {
            Ok(_guard) => execute_value_pipeline(cmds, state),
            Err(status) => Err((cmds.len() - 1, status)),
        };
        let code = match result {
            Ok(()) => 0,
            Err((index, status)) => {
                statuses[index..].fill(status);
                status
            }
        };
        state.set_pipeline_statuses(&statuses);
        return if pipeline.negated {
            if code == 0 {
                1
            } else {
                0
            }
        } else {
            code
        };
    }

    let value_completions = if cmds
        .windows(2)
        .any(|pair| pair.iter().all(|cmd| could_run_value_adapter(cmd, state)))
    {
        match ValuePipeCompletions::new(cmds.len() - 1) {
            Ok(completions) => Some(completions),
            Err(error) => {
                shell_error(&format!("value pipeline: {error}"));
                return 1;
            }
        }
    } else {
        None
    };

    // Bash `shopt -s lastpipe`: run the last stage in the current shell when
    // job control is not active (so side effects like `read` persist).
    let use_lastpipe = !asynchronous
        && state.shell_opts.lastpipe
        && !builtins::shell_option_enabled(state, "monitor");
    // The shell keeps the terminal while the last stage runs in-process.
    let lastpipe_modes = (use_lastpipe && state.interactive)
        .then(capture_terminal_modes)
        .flatten();
    let own_group = !use_lastpipe && state.job_pgid.is_none();
    let monitor =
        own_group && (state.interactive || builtins::shell_option_enabled(state, "monitor"));
    let launch = if monitor && state.interactive {
        match TerminalLaunch::pipeline() {
            Ok(launch) => Some(launch),
            Err(error) => {
                shell_error(&format!("pipeline launch: {error}"));
                return 1;
            }
        }
    } else {
        None
    };

    let mut prev_read_fd: Option<PrivateFd> = None;
    let mut prev_value_file = None;
    let mut child_pids: Vec<Pid> = Vec::new();
    let mut pgid = state.job_pgid;
    let mut last_in_shell: Option<i32> = None;
    let mut debug_return_from_pipeline = false;
    // What each stage's stdin carries; shadowing builtins such as `sort` only
    // take typed values from an upstream value stage (see shadowing.rs).
    let mut stage_origin = crate::shadowing::stdin_origin();

    for (i, cmd) in cmds.iter().enumerate() {
        let is_last = i == cmds.len() - 1;

        let (read_fd, write_fd) = if !is_last {
            let pipe = prepare_pipeline_fd(&mut prev_value_file, pipe_for_stdio);
            match pipe {
                // A DEBUG trap can use the same descriptor numbers while
                // assembling the pipeline. Keep the endpoints private.
                Ok((r, w)) => (Some(PrivateFd::register(r)), Some(PrivateFd::register(w))),
                Err(e) => {
                    eprintln!("jsh: pipe failed: {}", e);
                    drop(prev_read_fd);
                    abort_pipeline_launch(&child_pids, pgid.filter(|_| own_group));
                    return 1;
                }
            }
        } else {
            (None, None)
        };
        // The parent keeps just the file for the next stage's input. Each
        // edge has its own file so a later stage can write from offset zero
        // even when the caller has imposed a small file size limit.
        let value_file = if value_completions.is_some()
            && could_run_value_adapter(cmd, state)
            && cmds
                .get(i + 1)
                .is_some_and(|next| could_run_value_adapter(next, state))
        {
            open_value_pipe_file().ok().map(ValuePipeFile::new)
        } else {
            None
        };
        let stage_completions = value_completions
            .as_ref()
            .filter(|_| could_run_value_adapter(cmd, state));

        if use_lastpipe && is_last {
            // Restore the original stdin, including a closed descriptor, after
            // running the final stage in the parent.
            let mut stdin = RedirectGuard::default();
            let input_fd = if let Some(fd) = prev_read_fd.take() {
                let reserved = HashSet::new();
                let saved = prepare_pipeline_fd(&mut prev_value_file, || stdin.save(0, &reserved));
                let result = saved.and_then(|()| dup2_raw(fd.raw_fd(), 0).map_err(io::Error::from));
                if let Err(error) = result {
                    shell_error(&format!("pipe stdin: {error}"));
                    last_in_shell = Some(1);
                    break;
                }
                Some(0)
            } else {
                None
            };
            let value_stage = stage_completions
                .map_or_else(ValuePipeStage::default, |completions| {
                    completions.stage(i, input_fd, None, prev_value_file.as_ref(), None)
                })
                .with_pipeline_stdin(input_fd.is_some(), state.traps.is_empty());
            let origin = crate::shadowing::stage_input_origin(cmd, stage_origin, state);
            let saved_origin = crate::shadowing::set_stdin_origin(origin);
            let code = execute_command_with_pipe(cmd, state, true, value_stage);
            crate::shadowing::set_stdin_origin(saved_origin);
            last_in_shell = Some(code);
            break;
        }

        let value_stage = stage_completions
            .map_or_else(ValuePipeStage::default, |completions| {
                completions.stage(
                    i,
                    prev_read_fd.as_ref().map(PrivateFd::raw_fd),
                    write_fd.as_ref().map(PrivateFd::raw_fd),
                    prev_value_file.as_ref(),
                    value_file.as_ref(),
                )
            })
            .with_pipeline_stdin(prev_read_fd.is_some(), state.traps.is_empty());

        // Bash runs the DEBUG trap for each stage in the shell itself, before
        // the stage's process starts.
        if let Command::Simple(simple) = cmd {
            let debug_status = begin_command(state, simple.line, &[&simple.text]);
            if debug_status != 0 {
                // No child and no PIPESTATUS slot. Close both sides of
                // the skipped stage so neither adjacent stage can block.
                drop(write_fd);
                prev_read_fd = read_fd;
                prev_value_file = None;
                stage_origin = crate::shadowing::InputOrigin::Text;
                if execution_unwind_requested(state) {
                    // An implicit extdebug return finishes an already
                    // started pipeline. An explicit return keeps its N.
                    debug_return_from_pipeline = debug_status == 2 && state.return_requested;
                    drop(prev_read_fd);
                    break;
                }
                continue;
            }
        }
        let demand = if value_stage.has_output() {
            crate::shadowing::stage_prefix_demand(cmd, &cmds[i + 1..], state)
        } else {
            None
        };
        let value_stage = if let Some(demand) = &demand {
            let raw_input = i > 0 && crate::shadowing::stage_writes_only_bytes(&cmds[i - 1], state);
            value_stage
                .with_prefix_demand(demand, raw_input)
                .with_payload_row_limit(demand.transforms.is_empty().then_some(demand.count))
        } else if value_stage.has_output() {
            let limit = cmds
                .get(i + 1)
                .and_then(|next| crate::shadowing::stage_payload_row_limit(next, state));
            value_stage.with_payload_row_limit(limit)
        } else {
            value_stage
        };
        // Expansion or a signal can stop a producer before it reaches the
        // adapter. Its downstream save must then see an incomplete stream.
        let output = crate::shadowing::stage_output(cmd, stage_origin, state);
        if matches!(output, crate::shadowing::StageOutput::Adapter(_)) {
            value_stage.expect_output();
        }

        state
            .fork_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match unsafe { signal::fork_for_reset() } {
            Ok(ForkResult::Child) => {
                // Only a simple command keeps the outer -c input mode.
                // [[ ]] is a compound command even when parsed as simple.
                let outer_pipeline_stage = !state.in_subshell
                    && matches!(cmd, Command::Simple(simple) if !is_conditional(simple));
                traps::enter_subshell(state);
                state.outer_pipeline_stage = outer_pipeline_stage;
                signal::reset_stage_signals(asynchronous, state);
                if asynchronous {
                    state.trap_runtime.background_group = traps::BackgroundGroup::for_command(cmd);
                }
                state.interactive = false;
                // The parent already ran this stage's DEBUG trap.
                state.trap_runtime.skip_next_debug = matches!(cmd, Command::Simple(_));
                if !use_lastpipe {
                    state.job_pgid = Some(join_job(nix::unistd::getpid(), pgid));
                }
                if let Some(launch) = launch {
                    if let Err(error) = launch.await_terminal() {
                        shell_error(&format!("pipeline launch: {error}"));
                        child_exit(1);
                    }
                }

                for (source, target) in [(prev_read_fd, 0), (write_fd, 1)] {
                    if let Some(fd) = source {
                        let source = fd.raw_fd();
                        if let Err(error) = dup2_raw(source, target) {
                            shell_error(&format!("pipe fd {source} to {target}: {error}"));
                            child_exit(1);
                        }
                    }
                }
                drop(read_fd);

                let origin = crate::shadowing::stage_input_origin(cmd, stage_origin, state);
                crate::shadowing::set_stdin_origin(origin);
                let code = execute_command_with_pipe(cmd, state, false, value_stage);
                exit_subshell(state, code);
            }
            Ok(ForkResult::Parent { child }) => {
                if !use_lastpipe {
                    let first = own_group && pgid.is_none() && launch.is_none();
                    pgid = Some(join_job(child, pgid));
                    // Register only once the group can receive pending signals.
                    if first {
                        signal::set_foreground_pgid(Some(child.as_raw()));
                    }
                }
                child_pids.push(child);
                drop(write_fd);
                prev_read_fd = read_fd;
                prev_value_file = value_file;
                stage_origin = output.origin();
            }
            Err(e) => {
                drop((prev_read_fd, read_fd, write_fd));
                abort_pipeline_launch(&child_pids, pgid.filter(|_| own_group));
                eprintln!("jsh: fork failed: {}", e);
                return 1;
            }
        }
    }

    // A completely skipped pipeline leaves the preceding PIPESTATUS
    // untouched. A real job stopped by Ctrl-Z publishes an empty array.
    if child_pids.is_empty() && last_in_shell.is_none() {
        return i32::from(pipeline.negated);
    }
    let (last_status, pipestatus) = if let Some(group) = pgid.filter(|_| monitor) {
        let foreground = ForegroundJob::claim(group, state.interactive);
        if let Some(launch) = launch {
            if let Err(error) = launch.release(child_pids.len()) {
                abort_pipeline_launch(&child_pids, Some(group));
                shell_error(&format!("pipeline launch: {error}"));
                return 1;
            }
        }
        let mut job = Job::new(group, child_pids, String::new(), state.shell_opts.pipefail);
        let status = job.wait_foreground();
        finish_foreground(foreground, &job, status, state);
        if job.stop_status().is_some() {
            job.command = crate::parser::unparse::format_pipeline(pipeline);
            state.jobs.save_stopped(job);
            (status, Vec::new())
        } else {
            (status, job.pipeline_statuses())
        }
    } else {
        let mut signaled_stage = false;
        let pipestatus: Vec<_> = child_pids
            .into_iter()
            .map(|pid| {
                let (code, signaled) = wait_for_exit(pid);
                signaled_stage |= signaled;
                code
            })
            .chain(last_in_shell)
            .collect();
        if signaled_stage || signal::pending_status().is_some() {
            if let Some(modes) = lastpipe_modes {
                restore_terminal_modes(&modes);
            }
        }
        if own_group {
            signal::set_foreground_pgid(None);
        }
        // When DEBUG skips every forked stage, Bash's lastpipe wait has
        // no child. Under pipefail its status is 127, while PIPESTATUS
        // still contains just the in-shell stage's actual result.
        let status =
            if last_in_shell.is_some() && pipestatus.len() == 1 && state.shell_opts.pipefail {
                127
            } else {
                pipestatus
                    .iter()
                    .rev()
                    .copied()
                    .find(|&code| !state.shell_opts.pipefail || code != 0)
                    .unwrap_or(0)
            };
        (status, pipestatus)
    };
    // A fatal failure in the current shell already set the status for
    // EXIT. Reap the other stages before unwinding without replacing it.
    if let Some(code) = last_in_shell {
        if state.abort_current_program || state.errexit_status.is_some() {
            return code;
        }
    }
    if debug_return_from_pipeline {
        state.return_value = last_status;
    }
    state.set_pipeline_statuses(&pipestatus);
    // A pipeline reports its aggregate status as a new command boundary.
    state.last_failure_exempt = false;

    if pipeline.negated {
        if last_status == 0 {
            1
        } else {
            0
        }
    } else {
        last_status
    }
}

/// Foreground children must start after the parent has captured modes and
/// handed off the terminal. Otherwise a terminal reader can stop with SIGTTIN.
struct TerminalLaunch {
    read: PrivateFd,
    write: PrivateFd,
}

impl TerminalLaunch {
    fn single() -> io::Result<Self> {
        let (read, write) = pipe_for_stdio()?;
        Ok(Self {
            read: PrivateFd::register(read),
            write: PrivateFd::register(write),
        })
    }

    fn pipeline() -> io::Result<Self> {
        let (read, write) = pipe().map_err(io::Error::from)?;
        Ok(Self {
            read: PrivateFd::register(move_fd_at_least(read, 10)?),
            write: PrivateFd::register(move_fd_at_least(write, 10)?),
        })
    }

    fn await_terminal(self) -> io::Result<()> {
        drop(self.write);
        let fd = self.read.raw_fd();
        let mut ready = 0u8;
        loop {
            // SAFETY: ready is a writeable one-byte buffer.
            match unsafe { nix::libc::read(fd, (&mut ready as *mut u8).cast(), 1) } {
                1 => return Ok(()),
                0 => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                _ => {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
        }
    }

    fn release(self, mut children: usize) -> io::Result<()> {
        drop(self.read);
        let fd = self.write.raw_fd();
        // Wake one stage per byte. A DEBUG trap can fork while assembling
        // the job, so relying on EOF would also wait for those descendants.
        let ready = [1u8; 256];
        while children > 0 {
            let count = children.min(ready.len());
            // SAFETY: ready contains at least count initialized bytes.
            let written = unsafe { nix::libc::write(fd, ready.as_ptr().cast(), count) };
            if written < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if error.kind() == io::ErrorKind::BrokenPipe {
                    // All stage readers may have received a terminal signal
                    // just after the handoff. Their wait statuses still count.
                    return Ok(());
                }
                return Err(error);
            }
            if written == 0 {
                return Err(io::Error::from(io::ErrorKind::WriteZero));
            }
            children -= written as usize;
        }
        Ok(())
    }
}

fn abort_pipeline_launch(children: &[Pid], group: Option<Pid>) {
    use nix::sys::signal::{kill, killpg, Signal};
    if let Some(group) = group {
        let _ = killpg(group, Signal::SIGKILL);
        signal::set_foreground_pgid(None);
    }
    for &pid in children {
        let _ = kill(pid, Signal::SIGKILL);
        let _ = wait_for_exit(pid);
    }
}

fn execute_command(cmd: &Command, state: &mut ShellState) -> i32 {
    execute_command_with_pipe(cmd, state, true, ValuePipeStage::default())
}

fn execute_command_with_pipe(
    cmd: &Command,
    state: &mut ShellState,
    fork_external: bool,
    value_stage: ValuePipeStage<'_>,
) -> i32 {
    match cmd {
        Command::Simple(simple) => {
            let code =
                execute_simple_with_mode(simple, state, fork_external, value_stage).unwrap_or(0);
            // Function/eval/source return statuses are new command statuses;
            // they do not inherit the body's final AND/OR exemption.
            if fork_external {
                state.last_failure_exempt = false;
            }
            code
        }
        Command::Compound(compound) => execute_compound(compound, state),
        Command::FunctionDef { name, line, body } => {
            if state
                .function_attributes(name)
                .contains(crate::variables::VarAttrs::READONLY)
            {
                eprintln!("jsh: {name}: readonly function");
                return 1;
            }
            state.note_function_definition_at(name, *line);
            state.functions.insert(name.clone(), *body.clone());
            state.refresh_function_export(name);
            0
        }
    }
}

/// Only render a trace when xtrace is enabled. Use the assigned value so
/// command substitutions run once regardless of the tracing option.
fn execute_assignment(assign: &Assignment, state: &mut ShellState) -> Option<String> {
    let op = if assign.append { "+=" } else { "=" };
    if let Some(ref array_words) = assign.array_value {
        let elements = match state.assign_array_words(&assign.name, array_words, assign.append) {
            Ok(elements) => elements,
            Err((message, kind)) => {
                state.raise_expansion_error(message, kind);
                return None;
            }
        };
        return state.shell_opts.xtrace.then(|| {
            format!(
                "{}{}({})",
                assign.name,
                op,
                elements
                    .iter()
                    .map(|e| match &e.key {
                        Some(key) => format!("[{}]={}", key, xtrace_quote(&e.value)),
                        None => xtrace_quote(&e.value),
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            )
        });
    }

    let value = expand_assignment_value(&assign.value, state);
    if state.expansion_error.is_some() {
        return None;
    }
    // Snapshot a plain scalar copy before assignment, including `x=$x`.
    // The usual assignment still checks attributes, scopes and namerefs.
    let original =
        if state.builtin_state.has_byte_scalars && assign.index.is_none() && !assign.append {
            let parts = match assign.value.as_slice() {
                [WordPart::DoubleQuoted(parts)] => parts.as_slice(),
                parts => parts,
            };
            if let [WordPart::Variable(name)] = parts {
                state.raw_scalar_bytes(name).map(<[_]>::to_vec)
            } else {
                None
            }
        } else {
            None
        };
    let (trace, result) = if let Some(ref index) = assign.index {
        // Bash expands the value before the subscript. An indexed array then
        // evaluates the expanded subscript as arithmetic.
        let key = crate::expand::expand_subscript_text(index, state);
        if state.expansion_error.is_some() {
            return None;
        }
        (
            state
                .shell_opts
                .xtrace
                .then(|| format!("{}[{}]{}{}", assign.name, key, op, xtrace_quote(&value))),
            state.try_assign_element(&assign.name, index, &key, &value, assign.append),
        )
    } else {
        (
            state
                .shell_opts
                .xtrace
                .then(|| format!("{}{}{}", assign.name, op, xtrace_quote(&value))),
            state.try_assign_scalar(&assign.name, &value, assign.append),
        )
    };
    if let Err((message, kind)) = result {
        state.raise_expansion_error(message, kind);
    } else if let Some(bytes) = original {
        state.preserve_printf_bytes(&assign.name, &value, &bytes);
    }
    trace
}

/// Expand an assignment's value: no splitting or globbing, and a `~` after
/// any `:` is expanded too (`PATH=~/bin:~/.local/bin`).
fn expand_assignment_value(value: &Word, state: &mut ShellState) -> String {
    let word = crate::expand::assignment_value_word(value);
    expand_word_to_string(&word, state)
}

/// Expand a prefix once, in the executing shell, before any command
/// redirects. Later assignments see the earlier ones. Detach the bindings
/// for redirect expansion, retaining unrelated side effects in the caller.
fn prepare_prefix(
    assignments: &[Assignment],
    state: &mut ShellState,
) -> Result<Option<VarScope>, i32> {
    if assignments.is_empty() {
        return Ok(None);
    }
    // Only later expansions can observe a prefix in the process
    // environment. For `IFS= read` and other simple prefixes, defer
    // exporting until the command starts.
    let export_early = assignments[1..].iter().any(|a| {
        a.append
            || a.array_value.is_some()
            || !a.value.iter().all(|part| match part {
                WordPart::Literal(text) => !text.contains('~'),
                WordPart::SingleQuoted(_) | WordPart::Escaped(_) => true,
                _ => false,
            })
    });
    let scope = state.collect_prefix(export_early, |state| {
        for a in assignments {
            let Some(name) = state.prefix_target(&a.name) else {
                continue;
            };
            let value = match &a.array_value {
                Some(words) => crate::expand::expand_array_prefix(words, state),
                None => expand_assignment_value(&a.value, state),
            };
            if state.expansion_error.is_some() {
                break;
            }
            state.bind_prefix(&name, value, a.append, export_early);
            if state.expansion_error.is_some() {
                break;
            }
        }
    });
    state.assignment_failed = false;
    match report_expansion_error(state) {
        Some(code) => Err(code),
        None => Ok(Some(scope)),
    }
}

/// Is this the command word of a declaration builtin (`declare`, `local`,
/// ...)? Their assignment arguments expand like assignments.
fn is_declaration_command(words: &[Word]) -> bool {
    matches!(
        words.first().map(Vec::as_slice),
        Some([WordPart::Literal(name)])
            if matches!(name.as_str(), "declare" | "typeset" | "local" | "export" | "readonly")
    )
}

/// `let NAME = ...` form: `=` must be the entire third word (a bare literal).
/// Bash arithmetic `let "x = 1+2"` quotes the assignment into one word.
fn is_typed_let(words: &[Word]) -> bool {
    if words.len() < 4 {
        return false;
    }
    let head_is_let = matches!(words[0].as_slice(), [WordPart::Literal(s)] if s == "let");
    let eq_is_bare = matches!(words[2].as_slice(), [WordPart::Literal(s)] if s == "=");
    head_is_let && eq_is_bare && is_simple_ident(&words[1])
}

fn is_simple_ident(w: &Word) -> bool {
    match w.as_slice() {
        [WordPart::Literal(s)] => {
            !s.is_empty()
                && s.chars()
                    .next()
                    .map(|c| c.is_alphabetic() || c == '_')
                    .unwrap_or(false)
                && s.chars().all(|c| c.is_alphanumeric() || c == '_')
        }
        _ => false,
    }
}

fn execute_typed_let(cmd: &SimpleCommand, state: &mut ShellState) -> i32 {
    let words = &cmd.words;
    let name = match &words[1][0] {
        WordPart::Literal(s) => s.clone(),
        _ => return 1,
    };
    let rhs = &words[3..];
    let value = build_let_value(rhs, state);
    if let Some(code) = report_expansion_error(state) {
        return code;
    }
    with_redirects(&cmd.redirects, state, |state| {
        state.let_vars.insert(name, value);
        0
    })
    .unwrap_or_else(std::convert::identity)
}

fn build_let_value(rhs: &[Word], state: &mut ShellState) -> crate::value::Value {
    use crate::value::{ClosureData, Value};
    use std::sync::Arc;

    // Single closure literal — bind with captured snapshot.
    if rhs.len() == 1 && rhs[0].len() == 1 {
        if let WordPart::Closure { params, body_src } = &rhs[0][0] {
            return Value::Closure(Arc::new(ClosureData {
                params: params.clone(),
                body_src: body_src.clone(),
                captured: state.let_vars.clone(),
            }));
        }
    }
    // Otherwise expand & sniff. Pure-literal RHS (no expansion) goes through
    // JSON; expanded text falls back to JSON if it parses, else String.
    let mut joined = String::new();
    for (index, word) in rhs.iter().enumerate() {
        if index != 0 {
            joined.push(' ');
        }
        joined.push_str(&expand_word_to_string(word, state));
        if state.expansion_error.is_some() {
            return Value::Null;
        }
    }
    let trimmed = joined.trim();
    if trimmed.is_empty() {
        return Value::Null;
    }
    if let Ok(j) = serde_json::from_str::<serde_json::Value>(trimmed) {
        return Value::from_json(j);
    }
    Value::String(trimmed.to_string())
}

/// Apply a closure to a positional argument list, returning the body's value.
/// Establishes a fresh let_vars scope = captured ∪ params, runs the body via
/// the parser/executor, and returns the closure's "result Value".
///
/// Result extraction: closures whose body is a single value-aware pipeline
/// already produce a `PipelineData::Values(...)` we can collect. For the
/// general case (single expression like `$x.age -gt 30`), we re-parse the body
/// and run it through `execute_value_pipeline`-compatible path; if that's not
/// available, we capture stdout as a string Value.
pub fn apply_closure(
    closure: &crate::value::ClosureData,
    args: &[crate::value::Value],
    state: &mut ShellState,
) -> Result<crate::value::Value, i32> {
    use crate::pipeline_data::PipelineData;
    use crate::value::Value;
    use std::collections::HashMap;

    // Every closure-driven builtin (each, where, reduce, sort-by, ...) calls
    // this once per row, inside the shell process: stop at the next row once
    // Ctrl-C or a termination request is pending instead of finishing a
    // potentially unbounded loop.
    if let Some(status) = crate::signal::pending_status() {
        return Err(status);
    }

    // Literal values and pure expressions never need to install a local shell
    // scope. Their parsed expression and borrowed bindings are reusable across
    // every row without cloning the captured map or entire argument records.
    // Expression-body shortcut: `{|a, b| $a + $b}`, `{|r| if $r.x > 5 ... }`,
    // etc. Runs BEFORE installing into state so the bulk-iteration case
    // (each / where / reduce) avoids per-iteration state churn.
    match crate::closure_expr::try_eval_with(&closure.body_src, |name| closure.lookup(args, name)) {
        Ok(Some(v)) => return Ok(v),
        Ok(None) => {} // not a pure expression — fall through to shell path
        Err(msg) => {
            state.set_error(msg, 1);
            return Err(1);
        }
    }

    // Fall through to the shell-command path: now we need state.let_vars to
    // hold the local view so variable resolution inside the parsed body works.
    let mut local_vars: HashMap<String, Value> = closure.captured.clone();
    for (index, parameter) in closure.params.iter().enumerate() {
        local_vars.insert(
            parameter.clone(),
            args.get(index).cloned().unwrap_or(Value::Null),
        );
    }
    local_vars
        .entry("in".into())
        .or_insert_with(|| args.first().cloned().unwrap_or(Value::Null));
    let saved = std::mem::replace(&mut state.let_vars, local_vars);

    let result = (|| -> Result<Value, i32> {
        let parsed = crate::parser::parse_shared(&closure.body_src).map_err(|_| 2_i32)?;
        // Pure-variable-path body shortcut: `{|r| $r.a}` → return the typed
        // value of that path, not "run $r.a as a command".
        if parsed.len() == 1 {
            let pipeline = &parsed[0].list.first;
            if pipeline.commands.len() == 1 {
                if let crate::parser::ast::Command::Simple(s) = &pipeline.commands[0] {
                    if s.words.len() == 1 && s.assignments.is_empty() && s.redirects.is_empty() {
                        if let [crate::parser::ast::WordPart::VariablePath { name, path }] =
                            s.words[0].as_slice()
                        {
                            if let Some(base) = state.let_vars.get(name) {
                                return Ok(crate::expand::resolve_path(base, path)
                                    .cloned()
                                    .unwrap_or(Value::Null));
                            }
                        }
                    }
                }
            }
        }
        let mut last: Value = Value::Null;
        for complete in parsed.iter() {
            // Try the value-aware pipeline path so the closure returns a Value
            // instead of writing to stdout. If the body's first pipeline isn't
            // all-value-aware, fall back to running it for its exit status and
            // returning Bool(exit==0).
            let pipeline = &complete.list.first;
            if !pipeline.commands.is_empty() && pipeline.commands.iter().all(is_value_aware_command)
            {
                // The body's pipeline starts with the first argument as input,
                // so `each {|x| select name}` projects from `x`.
                let mut data = match args.first() {
                    Some(v) => PipelineData::Values(vec![v.clone()]),
                    None => PipelineData::Empty,
                };
                for (index, cmd) in pipeline.commands.iter().enumerate() {
                    let simple = match cmd {
                        crate::parser::ast::Command::Simple(s) => s,
                        _ => unreachable!(),
                    };
                    let expanded = expand_words(&simple.words, state);
                    if let Some(code) = report_expansion_error(state) {
                        return Err(code);
                    }
                    if expanded.is_empty() {
                        continue;
                    }
                    let name = &expanded[0];
                    let extra_args = &expanded[1..];
                    let f = crate::value_builtins::value_builtin(name).ok_or(2_i32)?;
                    if let Some(sig) = crate::signature::SIGNATURES.get(name.as_str()) {
                        if let Err(msg) = sig.validate_args(extra_args) {
                            state.set_error(msg.clone(), 2);
                            eprintln!("jsh: {}", msg);
                            return Err(2);
                        }
                    }
                    let result = run_value_stage(
                        f,
                        name,
                        data,
                        extra_args,
                        &pipeline.commands[index + 1..],
                        false,
                        state,
                    )
                    .and_then(|out| {
                        prepare_deferred_for_next_stage(
                            out,
                            pipeline.commands.get(index + 1),
                            state,
                            false,
                        )
                    });
                    data = match result {
                        Ok(data) => data,
                        Err(code) => {
                            // Surface a lazy stage's failure as this closure's
                            // error, which `try` can catch, instead of leaving
                            // it pending for an unrelated pipeline to report.
                            if let Some(message) = crate::pipeline_data::take_stream_failure() {
                                state.set_error(message, code);
                            }
                            return Err(code);
                        }
                    };
                }
                let data = match data {
                    PipelineData::Stream(it) => PipelineData::Values(it.collect()),
                    other => other,
                };
                if let Some(message) = crate::pipeline_data::take_stream_failure() {
                    state.set_error(message, 1);
                    return Err(1);
                }
                last = match data {
                    PipelineData::Values(mut vs) if vs.len() == 1 => vs.remove(0),
                    PipelineData::Values(vs) => Value::List(vs),
                    PipelineData::Bytes(b) => {
                        Value::String(String::from_utf8_lossy(&b).to_string())
                    }
                    PipelineData::Empty => Value::Null,
                    PipelineData::Stream(_) | PipelineData::DeferredValues(_) => {
                        unreachable!("normalized above")
                    }
                };
            } else {
                // Fall back: run as a normal command (e.g. `test ...` style).
                let code = execute_complete_command(complete, state);
                last = Value::Bool(code == 0);
            }
        }
        Ok(last)
    })();

    state.let_vars = saved;
    result
}

thread_local! {
    /// Alias names currently being expanded. Bash stops re-expanding a word that
    /// is already in the chain, which is what keeps `alias ls='ls -la'` (and the
    /// mutual `alias a=b; alias b=a`) from looping forever.
    static ALIAS_CHAIN: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct AliasGuard;

impl AliasGuard {
    fn enter(name: &str) -> Option<AliasGuard> {
        ALIAS_CHAIN.with(|chain| {
            let mut chain = chain.borrow_mut();
            if chain.iter().any(|n| n == name) {
                return None;
            }
            chain.push(name.to_string());
            Some(AliasGuard)
        })
    }
}

impl Drop for AliasGuard {
    fn drop(&mut self) {
        ALIAS_CHAIN.with(|chain| {
            chain.borrow_mut().pop();
        });
    }
}

/// The alias name a command word could stand for.
///
/// Only a bare, unquoted literal can name an alias: bash substitutes aliases
/// textually before any expansion, so `$cmd` or `"ls"` never triggers one.
fn alias_head(cmd: &SimpleCommand) -> Option<&str> {
    match cmd.words.first()?.as_slice() {
        [WordPart::Literal(s)] => Some(s.as_str()),
        _ => None,
    }
}

/// The first / last `Simple` command of a parsed alias body, which is where the
/// caller's assignment prefix and trailing arguments belong (`alias ll='ls|less'`
/// plus `ll /tmp` is `ls | less /tmp` in bash).
fn simple_at(program: &mut [CompleteCommand], last: bool) -> Option<&mut SimpleCommand> {
    let cmd = if last {
        program.last_mut()?
    } else {
        program.first_mut()?
    };
    let pipeline = if last {
        match cmd.list.rest.last_mut() {
            Some((_, p)) => p,
            None => &mut cmd.list.first,
        }
    } else {
        &mut cmd.list.first
    };
    let command = if last {
        pipeline.commands.last_mut()?
    } else {
        pipeline.commands.first_mut()?
    };
    match command {
        Command::Simple(s) => Some(s),
        _ => None,
    }
}

/// Alias-expand the word at `idx` in place.
///
/// Bash re-checks the next word for an alias when the alias body ends in a
/// space, which is what makes `alias sudo='sudo '` expand the command after it.
fn expand_trailing_alias(words: &mut Vec<Word>, mut idx: usize, state: &ShellState) {
    let mut steps = 0;
    while idx < words.len() && steps < 16 {
        steps += 1;
        let name = match words[idx].as_slice() {
            [WordPart::Literal(s)] => s,
            _ => return,
        };
        let body = match state.aliases.get(name) {
            Some(b) => b,
            None => return,
        };
        let _guard = match AliasGuard::enter(name) {
            Some(g) => g,
            None => return,
        };
        // Only splice the leading simple command's words. Never edit
        // the shared body or attach its redirects to the outer command.
        let Ok(program) = crate::parser::parse_shared(body) else {
            return;
        };
        let [only] = program.as_slice() else {
            return;
        };
        let Some(Command::Simple(head)) = only.list.first.commands.first() else {
            return;
        };
        if !head.redirects.is_empty() || !head.assignments.is_empty() || head.words.is_empty() {
            return;
        }
        let len = head.words.len();
        words.splice(idx..idx + 1, head.words.iter().cloned());
        if !body.ends_with(' ') && !body.ends_with('\t') {
            return;
        }
        // This body also ends in a space, so the word after the substitution is
        // itself a candidate.
        idx += len;
    }
}

/// Substitute an alias for the command word and run the result.
///
/// The alias body is TEXTUAL: it is parsed, and the caller's remaining words are
/// carried over as already-parsed words. Re-joining the expanded argv into a
/// string and re-parsing it (what jsh used to do) ran a second expansion pass,
/// so `e '$(echo INJECTED)'` executed the substitution that single quotes were
/// supposed to protect, and the early return skipped redirection setup entirely.
fn try_alias(
    cmd: &SimpleCommand,
    state: &mut ShellState,
    value_stage: ValuePipeStage<'_>,
) -> Option<i32> {
    let (program, _guard) = expand_command_alias(cmd, state)?;

    // The body was parsed on its own, from line 1; it runs on the line of
    // the command that named the alias.
    let nested_offset = state.call_stack.nested_line_offset();
    let saved_offset = std::mem::replace(&mut state.call_stack.line_offset, nested_offset);
    // A transparent alias can rename the pipeline's command. A list,
    // compound body, or nested pipeline runs with its own data flow.
    let value_stage = match program.as_slice() {
        [only] if !only.background && lone_simple_command(&only.list).is_some() => value_stage,
        _ => {
            value_stage.byte_output();
            ValuePipeStage::default()
        }
    };
    let mut last = 0;
    for c in program.iter() {
        last = execute_complete_command_outcome(c, state, value_stage).status;
        if control_flow_requested(state) {
            break;
        }
    }
    state.call_stack.line_offset = saved_offset;
    Some(last)
}

fn expand_command_alias(
    cmd: &SimpleCommand,
    state: &ShellState,
) -> Option<(crate::parser::cache::SharedProgram, AliasGuard)> {
    let name = alias_head(cmd)?;
    let body = state.aliases.get(name)?;
    let guard = AliasGuard::enter(name)?;
    let mut program = crate::parser::parse_shared(body).ok()?;
    if program.is_empty() {
        return None;
    }

    if cmd.words.len() == 1 && cmd.redirects.is_empty() && cmd.assignments.is_empty() {
        return Some((program, guard));
    }
    let commands = Arc::make_mut(&mut program);
    // The caller's trailing arguments join the last command of the body; its
    // redirections come after the body's own, so `alias e='echo >a'; e >b`
    // writes to b, exactly as the textual `echo >a >b` would.
    let mut rest: Vec<Word> = cmd.words[1..].to_vec();
    if !rest.is_empty() && (body.ends_with(' ') || body.ends_with('\t')) {
        expand_trailing_alias(&mut rest, 0, state);
    }
    match simple_at(commands, true) {
        Some(tail) => {
            tail.words.extend(rest);
            tail.redirects.extend(cmd.redirects.iter().cloned());
        }
        None if rest.is_empty() && cmd.redirects.is_empty() => {}
        // A compound body (`alias x='if ...; fi'`) has nowhere to put the
        // caller's extras; bash would produce a syntax error, so decline the
        // alias rather than silently dropping them.
        None => return None,
    }
    if let Some(head) = simple_at(commands, false) {
        for (i, assign) in cmd.assignments.iter().enumerate() {
            head.assignments.insert(i, assign.clone());
        }
    }

    Some((program, guard))
}

/// Inspect aliases without evaluating shell words or running the alias body.
/// A compound or asynchronous alias is a separate shell-code boundary.
pub(crate) fn resolve_simple_aliases<'a>(
    cmd: &'a SimpleCommand,
    state: &ShellState,
) -> Option<Cow<'a, SimpleCommand>> {
    let mut command = Cow::Borrowed(cmd);
    let mut guards = Vec::new();
    for _ in 0..64 {
        let Some((program, guard)) = expand_command_alias(&command, state) else {
            return Some(command);
        };
        let [only] = program.as_slice() else {
            return None;
        };
        if only.background {
            return None;
        }
        command = Cow::Owned(lone_simple_command(&only.list)?.clone());
        guards.push(guard);
    }
    None
}

/// `None` means the debugger skipped the command entirely.
fn execute_simple_with_mode(
    cmd: &SimpleCommand,
    state: &mut ShellState,
    fork_external: bool,
    value_stage: ValuePipeStage<'_>,
) -> Option<i32> {
    if is_conditional(cmd) {
        return Some(execute_conditional(cmd, state, value_stage, false));
    }
    state.call_stack.enter_line(cmd.line);
    // Aliases are substituted for the command word before anything is expanded,
    // like bash does at parse time.
    if let Some(code) = try_alias(cmd, state, value_stage) {
        return Some(code);
    }
    if begin_command(state, cmd.line, &[&cmd.text]) != 0 {
        return None;
    }

    // `$_` becomes the command's last argument once it has finished, so the
    // command itself (a function body, an `eval` string) still sees the
    // previous command's.
    let mut last_argument = None;
    let code = execute_simple_body(cmd, state, fork_external, value_stage, &mut last_argument);
    if let Some(argument) = last_argument {
        state.call_stack.set_last_argument(&argument);
    }
    Some(code)
}

fn is_conditional(cmd: &SimpleCommand) -> bool {
    cmd.assignments.is_empty() && is_conditional_command(&cmd.words)
}

/// Although parsed as a simple command, [[ ]] has compound-command
/// redirection, expansion, ERR and PIPESTATUS ordering and leaves $_ alone.
fn execute_conditional(
    cmd: &SimpleCommand,
    state: &mut ShellState,
    value_stage: ValuePipeStage<'_>,
    negated: bool,
) -> i32 {
    value_stage.byte_output();
    value_stage.discard_files();
    let _guard = match setup_redirects_for_stage(&cmd.redirects, state, value_stage) {
        Ok(guard) => guard,
        Err(code) => return code,
    };
    if begin_command(state, cmd.line, &[&cmd.text]) != 0 {
        let code = i32::from(negated);
        state.set_pipeline_statuses(&[code]);
        return code;
    }
    state.last_command_sub_status = None;
    state.assignment_failed = false;
    state.expansion_error = None;
    let mut code = builtins::run_conditional(&cmd.words[1..], state);
    if let Some(status) = report_expansion_error(state) {
        return status;
    }
    if state.take_assignment_failure() && code == 0 {
        code = 1;
    }
    if negated {
        code = i32::from(code == 0);
    } else if code != 0 {
        // ERR sees the preceding PIPESTATUS and this command's redirects.
        report_command_failure(state, code);
        if control_flow_requested(state) {
            return code;
        }
    }
    state.set_pipeline_statuses(&[code]);
    code
}

/// No command remains, either syntactically or after word expansion.
/// Commit each assignment in order before expanding the redirect targets.
/// The rightmost command substitution supplies the status on success.
fn execute_null_command(
    cmd: &SimpleCommand,
    state: &mut ShellState,
    last_argument: &mut Option<String>,
) -> i32 {
    let mut traced = Vec::new();
    state.assignment_failed = false;
    for assign in &cmd.assignments {
        if let Some(trace) = execute_assignment(assign, state) {
            traced.push(trace);
        }
        if let Some(code) = report_expansion_error(state) {
            return code;
        }
        // A refused assignment statement (readonly variable, bad
        // subscript, malformed integer) stops the command line in bash:
        // nothing after it on the line runs.
        if state.take_assignment_failure() {
            state.last_exit_code = 1;
            let kind = if std::mem::take(&mut state.assignment_failure_fatal) {
                AbortKind::Fatal
            } else {
                AbortKind::Line
            };
            state.abort_program(kind);
            return 1;
        }
    }
    if state.shell_opts.xtrace {
        write_xtrace(format!("{}{}", xtrace_prefix(state), traced.join(" ")));
    }
    *last_argument = Some(String::new());
    // With no command, Bash isolates named descriptors in a child.
    // Neither opening a new one nor closing an existing one may change
    // the caller's descriptor table or leave a writer open across wait.
    if cmd.redirects.iter().any(|r| r.fd_var.is_some()) {
        return match fork_foreground(state) {
            Ok((ForkResult::Child, launch)) => {
                start_foreground_child(state, launch);
                let result =
                    apply_redirects_in_child(&cmd.redirects, state, ValuePipeStage::default());
                child_exit(result.err().unwrap_or(0));
            }
            Ok((ForkResult::Parent { child }, launch)) => wait_for_child(child, state, launch),
            Err(error) => {
                shell_error(&format!("fork failed: {error}"));
                1
            }
        };
    }
    match setup_redirects(&cmd.redirects, state) {
        Ok(_guard) => state.last_command_sub_status.take().unwrap_or(0),
        Err(code) => code,
    }
}

/// A single quoted indexed array can be streamed without constructing argv
/// when printf only reads strings. An assignment, redirect or dynamic format
/// could mutate the array after expansion, so keep normal snapshots there.
fn borrowed_printf_array<'a>(
    cmd: &SimpleCommand,
    state: &'a ShellState,
) -> Option<(
    crate::printf::StringRuns,
    &'a crate::variables::IndexedArray,
)> {
    let [head, format, values] = cmd.words.as_slice() else {
        return None;
    };
    if !matches!(head.as_slice(), [WordPart::Literal(name)] if name == "printf")
        || !cmd.redirects.is_empty()
        || !cmd.assignments.is_empty()
        || state.shell_opts.xtrace
        || state.expansion_error.is_some()
        || state.functions.contains_key("printf")
        || state.user_typed_fns.contains_key("printf")
        || !builtins::is_enabled_builtin("printf", state)
    {
        return None;
    }
    let [WordPart::DoubleQuoted(parts)] = values.as_slice() else {
        return None;
    };
    let [WordPart::Variable(body)] = parts.as_slice() else {
        return None;
    };
    let array = crate::expand::quoted_indexed_array(body, state)?;
    let format = match format.as_slice() {
        [WordPart::SingleQuoted(text)] => text,
        [WordPart::Literal(text)] if !state.shell_opts.extglob || !text.contains('(') => text,
        [WordPart::DoubleQuoted(parts)] => match parts.as_slice() {
            [WordPart::Literal(text)] => text,
            _ => return None,
        },
        _ => return None,
    };
    if format.starts_with('-') {
        return None;
    }
    Some((
        crate::printf::StringRuns::parse(format, array.len())?,
        array,
    ))
}

fn execute_simple_body(
    cmd: &SimpleCommand,
    state: &mut ShellState,
    fork_external: bool,
    value_stage: ValuePipeStage<'_>,
    last_argument: &mut Option<String>,
) -> i32 {
    state.last_command_sub_status = None;
    if cmd.words.is_empty() {
        return execute_null_command(cmd, state, last_argument);
    }
    // Phase 5b: nushell-style `let NAME = EXPR`.
    // Disambiguated from bash arithmetic `let "x = 1+2"` by requiring `=` as a
    // separate, bare word (no quoting). We access raw WordParts here so a
    // closure literal `{|x|...}` reaches build_value_from_words intact.
    if is_typed_let(&cmd.words) {
        return execute_typed_let(cmd, state);
    }

    if let Some((runs, array)) = borrowed_printf_array(cmd, state) {
        // Aliases and DEBUG have already run. As for a normal byte builtin,
        // notify the next pipeline stage before the first potentially blocking write.
        // A packed mapfile array tracks its last value directly. Reading
        // $_ must not build offsets or materialize the other arguments.
        *last_argument = array
            .max_index()
            .and_then(|index| array.get(index))
            .map(str::to_owned);
        value_stage.byte_output();
        let code = builtins::printf_array(&runs, array);
        if !fork_external {
            state.outer_pipeline_stage = false;
        }
        state.assignment_failed = false;
        return finish_explicit_exit(state, code);
    }

    // Expand words. A `[[ ]]` conditional keeps one operand per word: the
    // parser only ever produces a bare `[[` head word for that construct.
    let conditional = is_conditional_command(&cmd.words);
    let mut compound_args = Vec::new();
    let mut raw = crate::expand::ByteArgs::default();
    let mut expanded = if conditional {
        crate::expand::expand_conditional_words(&cmd.words, state)
    } else if is_declaration_command(&cmd.words) {
        let (words, compound) =
            crate::expand::expand_declaration_words(&cmd.words, &cmd.compound_args, state);
        compound_args = compound;
        words
    } else {
        crate::expand::expand_argv(&cmd.words, state, &mut raw)
    };
    if let Some(code) = report_expansion_error(state) {
        return code;
    }
    if expanded.is_empty() {
        value_stage.byte_output();
        return execute_null_command(cmd, state, last_argument);
    }
    // `[[ ]]` is a compound command in bash and leaves `$_` alone.
    if !conditional {
        *last_argument = expanded.last().cloned();
    }

    let cmd_name = &expanded[0];
    let args = &expanded[1..];

    if state.shell_opts.xtrace {
        xtrace_line(state, &expanded);
    }

    let prefix = match prepare_prefix(&cmd.assignments, state) {
        Ok(scope) => scope,
        Err(code) => return code,
    };

    // Check for function
    if let Some(func_body) = state.functions.resolve(cmd_name) {
        value_stage.byte_output();
        value_stage.discard_files();
        // A function call carries its redirections and its assignment prefix
        // exactly like a builtin does: `f 2>/dev/null` must silence everything
        // the body writes, and `V=x f` must expose V for the call only.
        let _redirects = match setup_redirects(&cmd.redirects, state) {
            Ok(guard) => guard,
            Err(code) => return code,
        };
        state.assignment_failed = false;
        // The callee owns its arguments (shift and set -- may change
        // them). Move the expanded words instead of cloning each string.
        let name = expanded.remove(0);
        return state.with_prefix(prefix, |state| {
            with_call_redirect(&cmd.redirects, state, |state| {
                call_function(name, &func_body, expanded, state)
            })
        });
    }

    // Phase 15c — typed user function registered via `def`. Validate arity
    // via RuntimeSignature, coerce each arg to a Value (best effort), run the
    // captured closure, then print the resulting value.
    if state.user_typed_fns.contains_key(cmd_name) {
        value_stage.byte_output();
        value_stage.discard_files();
        let _redirects = match setup_redirects(&cmd.redirects, state) {
            Ok(guard) => guard,
            Err(code) => return code,
        };
        let sig = state.user_signatures.get(cmd_name).cloned();
        if let Some(s) = &sig {
            if let Err(msg) = s.validate_args(args) {
                eprintln!("jsh: {}", msg);
                state.set_error(msg, 2);
                return 2;
            }
        }
        let closure = state.user_typed_fns.get(cmd_name).cloned().unwrap();
        let mut call_args: Vec<crate::value::Value> = Vec::with_capacity(args.len());
        for (i, a) in args.iter().enumerate() {
            // Skip flag tokens for now — only positional args become bound params.
            if a.starts_with('-') && a.len() > 1 && !a.chars().nth(1).unwrap().is_ascii_digit() {
                continue;
            }
            let v = if let Ok(j) = serde_json::from_str::<serde_json::Value>(a) {
                crate::value::Value::from_json(j)
            } else {
                crate::value_builtins::coerce_string_to_value(a)
            };
            if let Some(s) = &sig {
                if let Some(p) = s.params.get(i) {
                    if !p.rest {
                        if let Err(msg) = crate::signature::check_value_type(&v, p.kind, &p.name) {
                            eprintln!("jsh: {}: {}", cmd_name, msg);
                            state.set_error(msg, 2);
                            return 2;
                        }
                    }
                }
            }
            call_args.push(v);
        }
        let origin = crate::shadowing::set_stdin_origin(crate::shadowing::InputOrigin::Inherited);
        let result = state.with_prefix(prefix, |state| {
            crate::executor::apply_closure(&closure, &call_args, state)
        });
        crate::shadowing::set_stdin_origin(origin);
        match result {
            Ok(v) => {
                let pd = match v {
                    crate::value::Value::Null => crate::pipeline_data::PipelineData::Empty,
                    other => crate::pipeline_data::PipelineData::Values(vec![other]),
                };
                if let Err(e) = pd.write_to_stdout() {
                    crate::io_guard::diagnostic(format_args!("jsh: {}", e));
                    return 1;
                }
                return 0;
            }
            Err(code) => return code,
        }
    }

    execute_expanded_simple(
        cmd,
        ExpandedArgs {
            words: &expanded,
            compound: &compound_args,
            raw: &raw,
        },
        state,
        fork_external,
        value_stage,
        prefix,
    )
}

#[derive(Clone, Copy)]
struct ExpandedArgs<'a> {
    words: &'a [String],
    compound: &'a [usize],
    raw: &'a crate::expand::ByteArgs,
}

fn execute_expanded_simple(
    cmd: &SimpleCommand,
    argv: ExpandedArgs<'_>,
    state: &mut ShellState,
    fork_external: bool,
    value_stage: ValuePipeStage<'_>,
    prefix: Option<VarScope>,
) -> i32 {
    use crate::shadowing::{CommandRoute, InputOrigin};

    let ExpandedArgs {
        words: expanded,
        compound: compound_args,
        raw,
    } = argv;
    let (cmd_name, args) = (&expanded[0], &expanded[1..]);
    let stdin_origin = match crate::shadowing::stdin_origin() {
        InputOrigin::Values | InputOrigin::Deferred if value_stage.input_pipe_replaced() => {
            InputOrigin::Text
        }
        origin => origin,
    };
    let mut route = if builtins::is_enabled_builtin(cmd_name, state) {
        crate::shadowing::command_route(cmd_name, args, &cmd.redirects, stdin_origin, Some(state))
    } else {
        CommandRoute::System
    };
    // The producer may need one of this stage's FIFO redirects to open
    // before it can resolve its own output type.
    let redirects_first = route == CommandRoute::DependsOnRedirects
        || (route == CommandRoute::DependsOnInput && !cmd.redirects.is_empty());
    if redirects_first && fork_external {
        // Even under lastpipe, an unresolved shadow may run an external
        // program. Keep its redirect expansions in the execution process.
        return match fork_foreground(state) {
            Ok((ForkResult::Child, launch)) => {
                start_foreground_child(state, launch);
                child_exit(execute_expanded_simple(
                    cmd,
                    argv,
                    state,
                    false,
                    value_stage,
                    prefix,
                ));
            }
            Ok((ForkResult::Parent { child }, launch)) => wait_for_child(child, state, launch),
            Err(error) => {
                shell_error(&format!("fork failed: {error}"));
                1
            }
        };
    }
    if redirects_first {
        let input = pipe_identity(0);
        if let Err(code) = apply_redirects_in_child(&cmd.redirects, state, value_stage) {
            return code;
        }
        let origin = if input.is_some() && input == pipe_identity(0) {
            stdin_origin
        } else {
            InputOrigin::Text
        };
        route = crate::shadowing::command_route(cmd_name, args, &[], origin, Some(state));
    }
    if route == CommandRoute::DependsOnInput {
        let origin = match value_stage.resolve_input_origin() {
            Ok(origin) => origin,
            Err(status) => return status,
        };
        route = crate::shadowing::command_route(cmd_name, args, &[], origin, Some(state));
    }
    // Redirects for an external program belong to its child even when
    // `command` bypasses functions, aliases and remote entry helpers.
    let external = if route == CommandRoute::Builtin && cmd_name == "command" {
        builtins::external_command(args, state)
    } else {
        None
    };
    if route == CommandRoute::Builtin && external.is_none() {
        let publish_output = |value_stage: ValuePipeStage<'_>, state: &ShellState| {
            let path_may_change = !cmd.assignments.is_empty() || !cmd.redirects.is_empty();
            match builtins::predict_value_adapter(cmd_name, args, state, path_may_change) {
                builtins::AdapterPrediction::Value(adapter, args) => {
                    value_stage.expect_output();
                    value_stage.publish_output_origin(crate::shadowing::adapter_output_origin(
                        adapter, args,
                    ));
                }
                builtins::AdapterPrediction::Bytes => value_stage.byte_output(),
                builtins::AdapterPrediction::Unresolved => {}
            }
        };
        // A redirect can block before execution. Tell the next stage as soon
        // as it is known whether its connection carries values or bytes.
        let publish_early = !redirects_first
            && value_stage.output_pipe_connected()
            && keeps_pipeline_fd(&cmd.redirects, 1, Some(state));
        if publish_early {
            publish_output(value_stage, state);
        }
        // A substitution can pass fd 0 to a process that outlives this stage.
        let preserves_private_stdin = !redirects_first
            && value_stage.disposable_stdin_pipe()
            && cmd.assignments.is_empty()
            && cmd
                .words
                .iter()
                .all(|word| crate::expand::preview_word(word, state).is_some())
            && redirects_preserve_private_stdin(&cmd.redirects, state);
        let mut redirects = if redirects_first {
            RedirectGuard::default()
        } else {
            match setup_redirects_for_stage(&cmd.redirects, state, value_stage) {
                Ok(guard) => guard,
                Err(code) => return code,
            }
        };
        let connected_stage = value_stage.connected(
            owns_redirected_stdin(&cmd.redirects),
            preserves_private_stdin,
        );
        if !connected_stage.has_output() {
            value_stage.byte_output();
        } else if !publish_early {
            publish_output(connected_stage, state);
        }
        let value_stage = connected_stage;
        // A forked builtin keeps -c status rules for its arguments and
        // redirects, then uses subshell rules inside eval, source or let.
        // A function was dispatched earlier and keeps its caller's mode.
        if !fork_external {
            state.outer_pipeline_stage = false;
        }
        state.assignment_failed = false;
        let code = state.with_prefix(prefix, |state| {
            let code = if !compound_args.is_empty() {
                crate::var_builtins::run_declaration(cmd_name, args, compound_args, state)
            } else {
                if value_stage.has_output()
                    && !builtins::resolves_value_adapter(cmd_name, args, state)
                {
                    value_stage.byte_output();
                }
                with_call_redirect(&cmd.redirects, state, |state| {
                    builtins::run_builtin_in_pipeline(cmd_name, args, state, value_stage, raw)
                })
            };
            // A builtin that assigns (read, printf -v, getopts, ...) fails
            // when one of its assignments was refused.
            if state.take_assignment_failure() && code == 0 {
                1
            } else {
                code
            }
        });
        // The temporary assignment prefix has ended, but the caller's
        // variables, arguments and all redirects are still in scope.
        let code = finish_explicit_exit(state, code);
        if commits_exec_redirects(cmd_name, args) && code == 0 {
            redirects.commit(state);
        }
        return code;
    }

    value_stage.byte_output();
    value_stage.discard_files();

    // Explicit `command docker ...` and `command ssh ...` use the
    // original argv and skip automatic shell selection.
    let upgraded = if external.is_none() {
        crate::container::upgrade_entry(expanded, state)
            .or_else(|| crate::ssh_entry::upgrade_entry(expanded, state))
    } else {
        None
    };
    let (expanded, default_path) =
        external.unwrap_or((upgraded.as_deref().unwrap_or(expanded), false));
    let cmd_name = &expanded[0];

    // A pipeline stage already owns a child. A standalone command forks
    // here, after any prefix expansion errors have reached the caller.
    let exec = |state: &mut ShellState| {
        if !redirects_first {
            if let Err(code) =
                apply_redirects_in_child(&cmd.redirects, state, ValuePipeStage::default())
            {
                return code;
            }
        }
        state.with_prefix(prefix, |state| {
            let default_program;
            let name = if default_path {
                let Some(path) = builtins::default_program(cmd_name) else {
                    if let Some(code) = command_not_found_handler(expanded, state) {
                        return code;
                    }
                    shell_error(&format!("{cmd_name}: command not found"));
                    return 127;
                };
                default_program = path;
                &default_program
            } else {
                cmd_name
            };
            let c_cmd = CString::new(name.as_str()).unwrap_or_default();
            // A container or remote-entry adapter may have rebuilt argv.
            // Only map bytes back onto the original command's operands.
            let c_args: Vec<CString> = expanded
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let bytes = if i != 0 && upgraded.is_none() {
                        raw.bytes(expanded.len() - i, s)
                    } else {
                        s.as_bytes()
                    };
                    CString::new(bytes).unwrap_or_default()
                })
                .collect();

            let restore = signal::prepare_exec();
            let _ = execvp(&c_cmd, &c_args);
            drop(restore);
            let (msg, code) = exec_error_info(cmd_name);
            if Errno::last() == Errno::ENOENT {
                if let Some(code) = command_not_found_handler(expanded, state) {
                    return code;
                }
            }
            shell_error(&format!("{}: {}", cmd_name, msg));
            if external.is_none() && !fork_external && code == 127 {
                if let Some(suggestion) = suggest_command(cmd_name, state) {
                    shell_command_hint(&suggestion);
                }
            }
            code
        })
    };
    if !fork_external {
        return exec(state);
    }
    match fork_foreground(state) {
        Ok((ForkResult::Child, launch)) => {
            start_foreground_child(state, launch);
            child_exit(exec(state));
        }
        Ok((ForkResult::Parent { child }, launch)) => {
            let exit_code = wait_for_child(child, state, launch);
            // A command_not_found_handle owns the not-found report.
            if external.is_none()
                && exit_code == 127
                && !state.functions.contains_key(COMMAND_NOT_FOUND_HANDLE)
            {
                if let Some(suggestion) = suggest_command(cmd_name, state) {
                    shell_command_hint(&suggestion);
                }
            }
            exit_code
        }
        Err(e) => {
            shell_error(&format!("fork failed: {}", e));
            1
        }
    }
}

/// Track the lifetime of a call's already installed redirects. Only the
/// innermost redirect needs to unwind before EXIT can observe its caller.
fn with_call_redirect(
    redirects: &[Redirect],
    state: &mut ShellState,
    run: impl FnOnce(&mut ShellState) -> i32,
) -> i32 {
    if redirects.is_empty() {
        return run(state);
    }
    let previous = std::mem::replace(&mut state.trap_runtime.redirected_call, true);
    let result = run(state);
    state.trap_runtime.redirected_call = previous && state.errexit_status.is_none();
    result
}

/// Call shell function `name` in the current shell: positional parameters,
/// local scope, a call-stack frame, bash's trap inheritance rules, and
/// `return`. The caller owns the call's redirections and prefix assignments.
fn call_function(
    name: String,
    body: &CompoundCommand,
    args: Vec<String>,
    state: &mut ShellState,
) -> i32 {
    // A function is shell code, even when an expanded word resolved to its
    // name. Commands in its body must make their own stdin decisions.
    let origin = crate::shadowing::set_stdin_origin(crate::shadowing::InputOrigin::Inherited);
    state.push_local_scope();
    state.push_positional_params(args);
    let caller_loop_depth = std::mem::replace(&mut state.loop_depth, 0);
    let caller_offset = state.enter_function_frame(name);
    let saved_traps = traps::enter_function(state);
    state.return_depth += 1;
    // With functrace the DEBUG trap is inherited, and bash runs it once more
    // as the body starts, still naming the call.
    let debug_status = traps::run_debug_trap(state);
    let code = if debug_status != 0 {
        debug_status
    } else {
        execute_compound(body, state)
    };
    if let Some(status) = state.errexit_status {
        if keep_exit_frame(state) {
            let nested = state.trap_runtime.nested_program.is_some();
            if state.in_subshell && !nested {
                // A subshell runs its own EXIT action before popping locals.
                state.last_exit_code = status;
                state.errexit_status = Some(crate::shell::run_exit_trap(state));
            } else if !state.interactive && (state.program_depth == 1 || nested) {
                state.trap_runtime.errexit_frame =
                    Some(crate::callstack::ExitFrame::capture(state));
            }
        }
    }
    state.return_depth -= 1;

    let status = if state.return_requested {
        state.return_requested = false;
        std::mem::take(&mut state.return_value)
    } else {
        code
    };
    // `$?` in the RETURN trap is the last command's status; after
    // `return N` that is the command before it, as in bash.
    traps::run_return_trap(state);
    traps::leave_function(state, saved_traps);
    state.leave_function_frame(caller_offset);
    state.loop_depth = caller_loop_depth;
    state.pop_positional_params();
    state.pop_local_scope();
    crate::shadowing::set_stdin_origin(origin);
    // Merging a Bash 5.2 prefix into an integer in the caller can fail.
    report_expansion_error(state).unwrap_or(status)
}

const COMMAND_NOT_FOUND_HANDLE: &str = "command_not_found_handle";

/// Bash's `command_not_found_handle`: when a PATH search for a command fails
/// and that function exists, the forked child that would have run the
/// command calls it with the command and its arguments, and exits with its
/// status. The caller has established that the program is missing.
fn command_not_found_handler(argv: &[String], state: &mut ShellState) -> Option<i32> {
    if argv.first()?.contains('/') {
        return None;
    }
    let body = state.functions.resolve(COMMAND_NOT_FOUND_HANDLE)?;
    // This child is the handler's subshell: no parent traps run in it.
    traps::enter_subshell(state);
    Some(call_function(
        COMMAND_NOT_FOUND_HANDLE.to_string(),
        &body,
        argv.to_vec(),
        state,
    ))
}

/// `command` preserves exec's special redirection behavior, whereas the
/// ordinary `builtin` wrapper has its own temporary redirection scope.
fn commits_exec_redirects<'a>(mut name: &'a str, mut args: &'a [String]) -> bool {
    loop {
        if name == "exec" {
            return true;
        }
        if name != "command" {
            return false;
        }
        while let Some(option) = args.first() {
            match option.as_str() {
                "-v" | "-V" => return false,
                "-p" => args = &args[1..],
                "--" => {
                    args = &args[1..];
                    break;
                }
                _ => break,
            }
        }
        let Some((next, rest)) = args.split_first() else {
            return false;
        };
        name = next;
        args = rest;
    }
}

/// Run an external program from an already-expanded argv, bypassing functions
/// and aliases. Redirections and assignments belong to the caller's frame and
/// are expected to be in place before this is called.
///
/// The `command` builtin needs this: re-joining argv with spaces and re-parsing
/// the result destroyed every argument that contained whitespace, quotes or a
/// newline (`command sed -e "$multiline_script"` lost its script entirely).
pub fn spawn_external(argv: &[String], state: &mut ShellState) -> i32 {
    let Some(cmd_name) = argv.first() else {
        return 0;
    };
    match fork_foreground(state) {
        Ok((ForkResult::Child, launch)) => {
            start_foreground_child(state, launch);

            let c_cmd = CString::new(cmd_name.as_str()).unwrap_or_default();
            let c_args: Vec<CString> = argv
                .iter()
                .map(|s| CString::new(s.as_str()).unwrap_or_default())
                .collect();

            let restore = signal::prepare_exec();
            let _ = execvp(&c_cmd, &c_args);
            drop(restore);
            let (msg, code) = exec_error_info(cmd_name);
            shell_error(&format!("{}: {}", cmd_name, msg));
            child_exit(code);
        }
        Ok((ForkResult::Parent { child }, launch)) => wait_for_child(child, state, launch),
        Err(e) => {
            shell_error(&format!("fork failed: {}", e));
            1
        }
    }
}

// Keep redirect setup errors distinct from the status returned by the body.
fn with_redirects<F>(redirects: &[Redirect], state: &mut ShellState, f: F) -> Result<i32, i32>
where
    F: FnOnce(&mut ShellState) -> i32,
{
    let _redirects = setup_redirects(redirects, state)?;
    Ok(f(state))
}

pub fn execute_compound(cmd: &CompoundCommand, state: &mut ShellState) -> i32 {
    try_execute_compound(cmd, state, false).unwrap_or_else(std::convert::identity)
}

fn try_execute_compound(
    cmd: &CompoundCommand,
    state: &mut ShellState,
    negated: bool,
) -> Result<i32, i32> {
    state.last_failure_exempt = false;
    match cmd {
        CompoundCommand::BraceGroup { body, redirects } => {
            with_redirects(redirects, state, |state| execute_command_list(body, state))
        }
        CompoundCommand::Subshell { body, redirects } => Ok(match fork_foreground(state) {
            Ok((ForkResult::Child, launch)) => {
                let background =
                    state.trap_runtime.background_group == traps::BackgroundGroup::Subshell;
                traps::enter_subshell(state);
                signal::reset_stage_signals(background, state);
                if background {
                    state.trap_runtime.background_group = traps::BackgroundGroup::List;
                }
                join_child_group(state, launch);
                state.interactive = false;
                state.loop_depth = 0;
                if let Err(code) =
                    apply_redirects_in_child(redirects, state, ValuePipeStage::default())
                {
                    // The parent also inverts the child status. Bash reports
                    // 1 with PIPESTATUS=(0) for `! (cmd) <missing`.
                    child_exit(if negated { i32::from(code == 0) } else { code });
                }
                let code = execute_command_list(body, state);
                exit_subshell(state, code);
            }
            Ok((ForkResult::Parent { child }, launch)) => wait_for_child(child, state, launch),
            Err(_) => 1,
        }),
        CompoundCommand::If {
            conditions,
            else_branch,
            redirects,
        } => with_redirects(redirects, state, |state| {
            let mut code = 0;
            let mut matched = false;

            for (condition, body) in conditions {
                let cond_code = execute_condition(condition, state);
                if control_flow_requested(state) {
                    return cond_code;
                }
                if cond_code == 0 {
                    code = execute_command_list(body, state);
                    matched = true;
                    break;
                }
            }

            if !matched {
                if let Some(else_body) = else_branch {
                    code = execute_command_list(else_body, state);
                } else {
                    state.last_failure_exempt = false;
                }
            }
            code
        }),
        CompoundCommand::For {
            var,
            words,
            body,
            redirects,
            line,
            text,
        } => {
            with_redirects(redirects, state, |state| {
                state.call_stack.enter_line(*line);
                let word_list = match words {
                    Some(ws) => expand_words(ws, state),
                    None => state.positional_params.clone(),
                };
                if let Some(code) = report_expansion_error(state) {
                    return code;
                }

                let mut code = 0;
                state.loop_depth += 1;
                state.assignment_failed = false;
                for w in &word_list {
                    // Bash reports the header before every iteration.
                    let debug_status = begin_command(state, *line, &[text]);
                    if debug_status != 0 {
                        code = debug_status;
                        if execution_unwind_requested(state) {
                            break;
                        }
                        continue;
                    }
                    state.assign_loop_variable(var, w);
                    // Bash abandons the loop when its variable is readonly.
                    if state.take_assignment_failure() {
                        code = 1;
                        break;
                    }
                    code = execute_command_list(body, state);
                    if execution_unwind_requested(state) {
                        break;
                    }
                    if let LoopAction::Break = take_loop_control(state) {
                        break;
                    }
                }
                state.loop_depth -= 1;
                code
            })
        }
        CompoundCommand::CStyleFor {
            line,
            init,
            condition,
            update,
            body,
            redirects,
        } => {
            with_redirects(redirects, state, |state| {
                // A header clause that fails to evaluate ends the loop with
                // status 1, but bash does not apply errexit to that failure:
                // `set -e; for ((i=0; i<1/0; i++)) ...; echo after` reaches
                // `echo`. Hence the exemption on each failure below.
                if let Err(code) = ArithmeticClause::new(init).run_for(state, *line) {
                    state.last_failure_exempt = true;
                    return code;
                }

                let mut condition_clause = ArithmeticClause::new(condition);
                let mut update_clause = ArithmeticClause::new(update);
                let mut code = 0;
                let mut failure_exempt = false;
                state.loop_depth += 1;
                while !execution_unwind_requested(state) {
                    match condition_clause.run_for(state, *line) {
                        Ok(0) => break,
                        Ok(_) => {}
                        Err(status) => {
                            code = status;
                            failure_exempt = true;
                            break;
                        }
                    }

                    // Execute body
                    code = execute_command_list(body, state);
                    failure_exempt = state.last_failure_exempt;

                    if execution_unwind_requested(state) {
                        break;
                    }

                    // `continue` still runs the update expression.
                    if let LoopAction::Break = take_loop_control(state) {
                        break;
                    }

                    // Execute update expression
                    if let Err(status) = update_clause.run_for(state, *line) {
                        code = status;
                        failure_exempt = true;
                        break;
                    }
                }
                state.loop_depth -= 1;
                state.last_failure_exempt = failure_exempt;
                code
            })
        }
        CompoundCommand::While {
            condition,
            body,
            redirects,
        }
        | CompoundCommand::Until {
            condition,
            body,
            redirects,
        } => with_redirects(redirects, state, |state| {
            let until = matches!(cmd, CompoundCommand::Until { .. });
            let mut code = 0;
            let mut failure_exempt = false;
            state.loop_depth += 1;
            loop {
                let cond = execute_condition(condition, state);
                if execution_unwind_requested(state) {
                    code = cond;
                    break;
                }
                let finished = if until { cond == 0 } else { cond != 0 };
                if finished {
                    // The test ended the loop. A `break`/`continue` it ran is
                    // used up at this level, as in bash.
                    take_loop_control(state);
                    break;
                }
                match take_loop_control(state) {
                    LoopAction::Break => {
                        code = cond;
                        failure_exempt = false;
                        break;
                    }
                    LoopAction::Continue => continue,
                    LoopAction::Proceed => {}
                }
                code = execute_command_list(body, state);
                failure_exempt = state.last_failure_exempt;
                if execution_unwind_requested(state) {
                    break;
                }
                if let LoopAction::Break = take_loop_control(state) {
                    break;
                }
            }
            state.loop_depth -= 1;
            state.last_failure_exempt = failure_exempt;
            code
        }),
        CompoundCommand::Case {
            word,
            arms,
            redirects,
            line,
            text,
        } => {
            with_redirects(redirects, state, |state| {
                if begin_command(state, *line, &[text]) != 0 {
                    return 0;
                }
                let value = expand_word_to_string(word, state);
                if let Some(code) = report_expansion_error(state) {
                    return code;
                }
                let mut last = 0;
                let mut i = 0;
                // `fall` is true when the previous arm ended with ;& and we must
                // run this arm's body unconditionally.
                let mut fall = false;
                while i < arms.len() {
                    let arm = &arms[i];
                    // Quoted parts of a pattern match literally, and
                    // `shopt -s nocasematch` ignores case, as in bash.
                    let hit = fall
                        || arm.patterns.iter().any(|p| {
                            crate::expand::case_pattern_matches(p, &value, state)
                                || state.expansion_error.is_some()
                        });
                    if let Some(code) = report_expansion_error(state) {
                        return code;
                    }
                    if hit {
                        last = execute_command_list(&arm.body, state);
                        if control_flow_requested(state) {
                            return last;
                        }
                        match arm.terminator {
                            CaseTerminator::Break => return last,
                            CaseTerminator::FallThrough => {
                                fall = true;
                                i += 1;
                            }
                            CaseTerminator::ContinueMatch => {
                                fall = false;
                                i += 1;
                            }
                        }
                    } else {
                        i += 1;
                    }
                }
                last
            })
        }
        CompoundCommand::Select {
            var,
            words,
            body,
            redirects,
            line,
            text,
        } => with_redirects(redirects, state, |state| {
            if begin_command(state, *line, &[text]) != 0 {
                return 0;
            }
            let items = match words {
                Some(ws) => expand_words(ws, state),
                None => state.positional_params.clone(),
            };
            if let Some(code) = report_expansion_error(state) {
                return code;
            }
            if items.is_empty() {
                return 0;
            }

            state.loop_depth += 1;
            let mut show_menu = true;
            let code = loop {
                let prompt = state.get_var("PS3").unwrap_or("#? ").to_string();
                let Some(selection) = select_query(&items, &prompt, show_menu, state) else {
                    // EOF on the reply ends the loop with status 1.
                    break 1;
                };
                state.set_var(var, &selection);
                let code = execute_command_list(body, state);
                if execution_unwind_requested(state) {
                    break code;
                }
                if let LoopAction::Break = take_loop_control(state) {
                    break code;
                }
                // Bash (ksh-compatible select) redraws the menu only when the
                // body leaves REPLY empty.
                show_menu = state.get_var("REPLY") == Some("");
            };
            state.loop_depth -= 1;
            code
        }),
        CompoundCommand::Arithmetic {
            line,
            expr,
            redirects,
        } => {
            with_redirects(redirects, state, |state| {
                if begin_command(state, *line, &["((", expr, "))"]) != 0 {
                    return 0;
                }
                let code = match run_arith_clause(expr, state) {
                    Ok(value) => i32::from(value == 0),
                    Err(status) => status,
                };
                // Like [[ ]], (( )) reports before restoring redirects
                // and publishing its own PIPESTATUS.
                if code != 0 && !negated && !control_flow_requested(state) {
                    report_command_failure(state, code);
                }
                code
            })
        }
        CompoundCommand::Coproc {
            name,
            command,
            redirects,
        } => with_redirects(redirects, state, |state| {
            start_coprocess(name.as_deref().unwrap_or("COPROC"), command, state)
        }),
    }
}

/// Bash's `select` prompt: show the menu (on stderr), print the prompt, read
/// a reply into REPLY the way `read` does, and return the chosen item. An
/// empty reply redraws the menu; a reply that is not an item's number
/// selects nothing (the empty string). None means EOF.
fn select_query(
    items: &[String],
    prompt: &str,
    show_menu: bool,
    state: &mut ShellState,
) -> Option<String> {
    let mut print_menu = show_menu;
    loop {
        if print_menu {
            print_select_menu(items, state);
        }
        {
            let mut stderr = io::stderr().lock();
            let _ = stderr.write_all(prompt.as_bytes());
            let _ = stderr.flush();
        }
        if builtins::run_builtin("read", &[], state) != 0 {
            // Bash ends the prompt line on standard output at EOF.
            println!();
            return None;
        }
        let reply = state.get_var("REPLY").unwrap_or("").to_string();
        if reply.is_empty() {
            print_menu = true;
            continue;
        }
        let chosen = reply
            .trim()
            .parse::<i64>()
            .ok()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| (1..=items.len()).contains(n))
            .map(|n| items[n - 1].clone());
        return Some(chosen.unwrap_or_default());
    }
}

/// The `select` menu laid out in columns across `$COLUMNS` (default 80),
/// numbered down each column, exactly as bash's `print_select_list` does.
fn print_select_menu(items: &[String], state: &ShellState) {
    use unicode_width::UnicodeWidthStr;
    const TAB: usize = 8;
    let columns: usize = state
        .get_var("COLUMNS")
        .and_then(|c| c.trim().parse().ok())
        .filter(|&c| c > 0)
        .unwrap_or(80);
    let count = items.len();
    let digits = |n: usize| n.to_string().len();
    let index_width = digits(count);
    let widest = items.iter().map(|item| item.width()).max().unwrap_or(0);
    // Room for the number, ") " and two spaces of gutter.
    let cell = widest + index_width + 2 + 2;

    let mut cols = (columns / cell).max(1);
    let mut rows = count.div_ceil(cols);
    cols = count.div_ceil(rows);
    if rows == 1 {
        rows = cols;
    }
    let first_index_width = digits(rows);

    let mut out = String::new();
    for row in 0..rows {
        let mut index = row;
        let mut pos = 0;
        loop {
            let width = if pos == 0 {
                first_index_width
            } else {
                index_width
            };
            let item = &items[index];
            out.push_str(&format!("{:>width$}) {item}", index + 1));
            let used = pos + width + 2 + item.width();
            index += rows;
            if index >= count {
                break;
            }
            // Pad to the next cell with tabs where they fit, then spaces.
            let target = pos + cell;
            let mut at = used;
            while at < target {
                if target / TAB > at / TAB {
                    out.push('\t');
                    at += TAB - at % TAB;
                } else {
                    out.push(' ');
                    at += 1;
                }
            }
            pos += cell;
        }
        out.push('\n');
    }
    let _ = io::stderr().lock().write_all(out.as_bytes());
}

/// Relocate an owned descriptor and make the new descriptor close-on-exec.
fn move_fd_at_least(fd: OwnedFd, minimum: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: duplicating a descriptor this function owns.
    let raw = unsafe { nix::libc::fcntl(fd.as_raw_fd(), nix::libc::F_DUPFD_CLOEXEC, minimum) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fcntl returned a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

fn open_value_pipe_file() -> io::Result<PrivateFd> {
    #[cfg(target_os = "linux")]
    let file = {
        // SAFETY: the name is a static C string and the returned fd is owned.
        let fd =
            unsafe { nix::libc::memfd_create(c"jsh-value-pipe".as_ptr(), nix::libc::MFD_CLOEXEC) };
        if fd >= 0 {
            unsafe { File::from_raw_fd(fd) }
        } else {
            tempfile::tempfile()?
        }
    };
    #[cfg(not(target_os = "linux"))]
    let file = tempfile::tempfile()?;
    PrivateFd::from_file(file)
}

fn prepare_pipeline_fd<T>(
    value_file: &mut Option<ValuePipeFile>,
    mut prepare: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let result = prepare();
    if result.as_ref().err().and_then(io::Error::raw_os_error) == Some(nix::libc::EMFILE) {
        if let Some(file) = value_file.take() {
            // Give the ordinary byte pipe and stdin backup priority over the
            // optional carrier. A typed reader can report its absence.
            drop(file);
            return prepare();
        }
    }
    result
}

/// A pipe may claim closed standard descriptors. Keep its endpoints out of
/// those slots until the child or last pipeline stage connects them.
fn pipe_for_stdio() -> io::Result<(OwnedFd, OwnedFd)> {
    let (read, write) = pipe().map_err(io::Error::from)?;
    let relocate = |fd: OwnedFd| {
        if fd.as_raw_fd() <= 2 {
            move_fd_at_least(fd, 3)
        } else {
            Ok(fd)
        }
    };
    Ok((relocate(read)?, relocate(write)?))
}

/// `coproc [NAME] command`: run `command` asynchronously with its stdin and
/// stdout connected to the shell through pipes. `NAME[0]` reads its output,
/// `NAME[1]` writes its input, and `NAME_PID` is its process ID.
fn start_coprocess(name: &str, command: &Command, state: &mut ShellState) -> i32 {
    let (to_child_read, to_child_write) = match pipe_for_stdio() {
        Ok(fds) => fds,
        Err(e) => {
            eprintln!("jsh: coproc: pipe failed: {e}");
            return 1;
        }
    };
    let (from_child_read, from_child_write) = match pipe_for_stdio() {
        Ok(fds) => fds,
        Err(e) => {
            eprintln!("jsh: coproc: pipe failed: {e}");
            return 1;
        }
    };
    let _ = io::stdout().flush();
    let _ = io::stderr().flush();
    match unsafe { signal::fork_for_reset() } {
        Ok(ForkResult::Child) => {
            traps::enter_subshell(state);
            let unmonitored = !builtins::shell_option_enabled(state, "monitor");
            signal::reset_job_signals(unmonitored);
            if unmonitored {
                state.trap_runtime.background_group = traps::BackgroundGroup::for_command(command);
            }
            let pid = nix::unistd::getpid();
            setpgid(pid, pid).ok();
            state.interactive = false;
            if dup2_raw(to_child_read.as_raw_fd(), 0).is_err()
                || dup2_raw(from_child_write.as_raw_fd(), 1).is_err()
            {
                child_exit(1);
            }
            drop((
                to_child_read,
                to_child_write,
                from_child_read,
                from_child_write,
            ));
            let code = execute_command(command, state);
            exit_subshell(state, code);
        }
        Ok(ForkResult::Parent { child }) => {
            drop((to_child_read, from_child_write));
            // Leave the standard user redirection range (0–9) available.
            let fds = move_fd_at_least(from_child_read, 10)
                .and_then(|read| Ok((read, move_fd_at_least(to_child_write, 10)?)));
            let (read, write) = match fds {
                Ok(fds) => fds,
                Err(e) => {
                    eprintln!("jsh: coproc: {e}");
                    return 1;
                }
            };
            // The descriptors now belong to the script, which closes them
            // with `exec {NAME[1]}>&-` and the like.
            let read = read.into_raw_fd();
            let write = write.into_raw_fd();
            state.set_array(name, vec![read.to_string(), write.to_string()]);
            state.set_var(&format!("{name}_PID"), &child.as_raw().to_string());
            state.last_bg_pid = Some(child.as_raw() as u32);
            0
        }
        Err(e) => {
            eprintln!("jsh: coproc: fork failed: {e}");
            1
        }
    }
}

/// Run a trap action's commands as a command list: between them the ERR
/// trap, `set -e` and newly arrived signals apply, as they do in bash.
/// Like `eval`, an action recovers from an error line by line.
pub(crate) fn execute_trap_commands(cmds: &[CompleteCommand], state: &mut ShellState) -> i32 {
    if control_flow_requested(state) {
        return state.last_exit_code;
    }
    let mut code = 0;
    let mut skip_line = false;
    for cmd in cmds {
        if skip_line {
            skip_line = !cmd.ends_line;
            continue;
        }
        let outcome = execute_complete_command_outcome(cmd, state, ValuePipeStage::default());
        code = outcome.status;
        if state.abort_current_program && recover_from_abort(state, &mut code, false) {
            skip_line = !cmd.ends_line;
            continue;
        }
        if control_flow_requested(state) {
            return code;
        }
        if after_list_command(state, code, outcome.failure_exempt) {
            return code;
        }
    }
    code
}

fn execute_command_list(cmds: &[CompleteCommand], state: &mut ShellState) -> i32 {
    if control_flow_requested(state) {
        return state.last_exit_code;
    }
    let mut code = 0;
    for cmd in cmds {
        let outcome = execute_complete_command_outcome(cmd, state, ValuePipeStage::default());
        code = outcome.status;
        if control_flow_requested(state) {
            return code;
        }
        if after_list_command(state, code, outcome.failure_exempt) {
            return code;
        }
    }
    code
}

fn execute_condition(cmds: &[CompleteCommand], state: &mut ShellState) -> i32 {
    with_errexit_suppressed(state, |state| execute_command_list(cmds, state))
}

/// True for a `[[ ... ]]` conditional, whose operands expand by different rules
/// than a normal command's arguments.
fn is_conditional_command(words: &[Word]) -> bool {
    // `[[` reaches the word parser as one part, but as a Glob rather than a
    // Literal: it opens with a bracket.
    matches!(
        words.first().map(|w| w.as_slice()),
        Some([WordPart::Literal(head)] | [WordPart::Glob(head)]) if head == "[["
    )
}

// --- Redirect handling ---

struct SavedFd {
    original_fd: RawFd,
    // None records an originally closed descriptor, which must be closed again.
    saved_fd: Option<PrivateFd>,
    original_flags: i32,
}

// ValueStream is Send. A stream that owns a file must still participate in
// descriptor relocation when a nested shell command redirects the same fd.
pub(crate) struct PrivateFd(Arc<Mutex<OwnedFd>>);

impl PrivateFd {
    fn register(fd: OwnedFd) -> Self {
        let fd = Arc::new(Mutex::new(fd));
        PRIVATE_FDS.with(|registry| {
            let mut registry = registry.borrow_mut();
            registry.retain(|entry| entry.strong_count() > 0);
            registry.push(Arc::downgrade(&fd));
        });
        Self(fd)
    }

    pub(crate) fn from_file(file: File) -> io::Result<Self> {
        let fd = OwnedFd::from(file);
        if fd.as_raw_fd() <= 2 {
            return move_fd_at_least(fd, 3).map(Self::register);
        }
        Ok(Self::register(fd))
    }

    pub(crate) fn raw_fd(&self) -> RawFd {
        self.0.lock().unwrap().as_raw_fd()
    }
}

impl io::Read for PrivateFd {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        nix::unistd::read(&*self.0.lock().unwrap(), buf).map_err(Into::into)
    }
}

#[derive(Default)]
struct RedirectGuard {
    saved: Vec<Rc<RefCell<SavedFd>>>,
}

thread_local! {
    // Shell execution is single-threaded; forks inherit the currently active
    // frames. Weak slots let nested functions move any ancestor's backup
    // before a user redirect closes, replaces, or references that fd number.
    static REDIRECT_BACKUPS: RefCell<Vec<Weak<RefCell<SavedFd>>>> = const { RefCell::new(Vec::new()) };
    // Internal descriptors are relocated if a user command references their
    // current number, even when a DEBUG trap runs during pipeline assembly.
    static PRIVATE_FDS: RefCell<Vec<std::sync::Weak<Mutex<OwnedFd>>>> = const { RefCell::new(Vec::new()) };
}

fn protected_fd_reservations(reserved: &HashSet<RawFd>) -> HashSet<RawFd> {
    let mut all = reserved.clone();
    REDIRECT_BACKUPS.with(|registry| {
        registry.borrow_mut().retain(|entry| {
            if let Some(saved) = entry.upgrade() {
                all.insert(saved.borrow().original_fd);
                true
            } else {
                false
            }
        });
    });
    all
}

/// Release a process substitution if the shell permanently closes or
/// replaces it. An outer guard can be hiding the real pipe behind another
/// redirect on this number, in which case that guard will bring it back.
fn release_process_pipe(state: &mut ShellState, fd: RawFd) {
    let Some(slot) = state
        .procsub_fds
        .iter_mut()
        .find(|slot| slot.as_ref().is_some_and(|owned| owned.as_raw_fd() == fd))
    else {
        return;
    };
    if !protected_fd_reservations(&HashSet::new()).contains(&fd) {
        let _ = slot.take().expect("checked above").into_raw_fd();
    }
}

fn reserve_user_fd(fd: RawFd, reserved: &HashSet<RawFd>) -> io::Result<()> {
    let mut all = protected_fd_reservations(reserved);
    all.insert(fd);
    PRIVATE_FDS.with(|registry| {
        let mut registry = registry.borrow_mut();
        registry.retain(|entry| entry.strong_count() > 0);
        for entry in registry.iter() {
            if let Some(slot) = entry.upgrade() {
                let mut owned = slot.lock().unwrap();
                if owned.as_raw_fd() == fd {
                    *owned = duplicate_private_fd(fd, &all)?;
                }
            }
        }
        Ok(())
    })
}

impl RedirectGuard {
    fn save(&mut self, fd: RawFd, reserved: &HashSet<RawFd>) -> io::Result<()> {
        if fd < 0 {
            return Err(io::Error::from_raw_os_error(nix::libc::EBADF));
        }
        if self
            .saved
            .iter()
            .any(|saved| saved.borrow().original_fd == fd)
        {
            return Ok(());
        }
        let flags = unsafe { nix::libc::fcntl(fd, nix::libc::F_GETFD) };
        let backup = if flags < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(nix::libc::EBADF) {
                return Err(error);
            }
            None
        } else {
            Some(PrivateFd::register(duplicate_private_fd(
                fd,
                &protected_fd_reservations(reserved),
            )?))
        };
        let slot = Rc::new(RefCell::new(SavedFd {
            original_fd: fd,
            saved_fd: backup,
            original_flags: flags.max(0),
        }));
        REDIRECT_BACKUPS.with(|registry| registry.borrow_mut().push(Rc::downgrade(&slot)));
        self.saved.push(slot);
        Ok(())
    }

    /// `exec` without a program makes its successful redirections permanent.
    fn commit(&mut self, state: &mut ShellState) {
        for slot in self.saved.drain(..) {
            let fd = slot.borrow().original_fd;
            drop(slot);
            release_process_pipe(state, fd);
        }
    }
}

impl Drop for RedirectGuard {
    fn drop(&mut self) {
        if !self.saved.is_empty() {
            // Rust stdout is buffered even when its underlying descriptor is
            // redirected. Drain it while the command's destination is active.
            let _ = io::stdout().flush();
            let _ = io::stderr().flush();
        }
        for slot in self.saved.drain(..).rev() {
            let mut saved = slot.borrow_mut();
            if let Some(backup) = saved.saved_fd.take() {
                if dup2_raw(backup.raw_fd(), saved.original_fd).is_ok() {
                    unsafe {
                        nix::libc::fcntl(
                            saved.original_fd,
                            nix::libc::F_SETFD,
                            saved.original_flags,
                        );
                    }
                }
            } else {
                let _ = close(saved.original_fd);
            }
        }
    }
}

fn duplicate_private_fd(fd: RawFd, reserved: &HashSet<RawFd>) -> io::Result<OwnedFd> {
    duplicate_available_fd(fd, reserved, 10, true)
}

/// Keep common redirection slots free for the script. Unlike shell-private
/// backups, /dev/fd paths must survive exec. Even under a low descriptor
/// limit, avoid a slot that an enclosing redirect has temporarily closed.
pub(crate) fn process_pipe_fd(fd: OwnedFd) -> io::Result<OwnedFd> {
    let reserved = protected_fd_reservations(&HashSet::new());
    let raw = fd.as_raw_fd();
    let duplicate = |minimum| duplicate_available_fd(raw, &reserved, minimum, false);
    match duplicate(63).or_else(|_| duplicate(10)) {
        Ok(copy) => Ok(copy),
        Err(_) if raw >= 3 && !reserved.contains(&raw) => Ok(fd),
        Err(_) => duplicate(3),
    }
}

fn duplicate_available_fd(
    fd: RawFd,
    reserved: &HashSet<RawFd>,
    mut minimum: RawFd,
    close_on_exec: bool,
) -> io::Result<OwnedFd> {
    let operation = if close_on_exec {
        nix::libc::F_DUPFD_CLOEXEC
    } else {
        nix::libc::F_DUPFD
    };
    loop {
        let raw = unsafe { nix::libc::fcntl(fd, operation, minimum) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        let owned = unsafe { OwnedFd::from_raw_fd(raw) };
        if !reserved.contains(&raw) {
            return Ok(owned);
        }
        minimum = raw
            .checked_add(1)
            .ok_or_else(|| io::Error::from_raw_os_error(nix::libc::EMFILE))?;
    }
}

/// Helper to call dup2 with raw file descriptors.
fn dup2_raw(oldfd: RawFd, newfd: RawFd) -> nix::Result<()> {
    unsafe {
        match nix::libc::dup2(oldfd, newfd) {
            -1 => Err(nix::Error::last()),
            _ => Ok(()),
        }
    }
}

/// Materialize here-doc / here-string content into a private, immediately
/// unlinked file. A pipe would deadlock before execution for a large body.
fn heredoc_file(data: &str) -> io::Result<File> {
    use std::io::{Seek, SeekFrom};
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_HEREDOC: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for _ in 0..128 {
        let serial = NEXT_HEREDOC.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "jsh-heredoc-{}-{nanos}-{serial}",
            std::process::id()
        ));
        let mut file = match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        // Fail before writing sensitive here-doc bytes if unlinking failed.
        std::fs::remove_file(&path)?;
        file.write_all(data.as_bytes())?;
        file.seek(SeekFrom::Start(0))?;
        return Ok(file);
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "cannot allocate here-document",
    ))
}

fn open_output(path: &str, noclobber: bool) -> io::Result<File> {
    if !noclobber {
        return File::create(path);
    }
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => Ok(file),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            // Open without O_TRUNC/O_CREAT, then check the actual opened inode.
            // Existing devices/FIFOs (including /dev/null) remain usable, while
            // a symlink or racing rename cannot make us truncate a regular file.
            let file = OpenOptions::new().write(true).open(path)?;
            if file.metadata()?.is_file() {
                Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "cannot overwrite existing file",
                ))
            } else {
                Ok(file)
            }
        }
        Err(error) => Err(error),
    }
}

fn redirect_file(file: File, targets: &[RawFd]) -> io::Result<()> {
    let source = file.as_raw_fd();
    for &fd in targets {
        dup2_raw(source, fd).map_err(io::Error::from)?;
        if source == fd {
            // File::open uses CLOEXEC. dup2(fd, fd) leaves that flag intact,
            // so reopening a closed stdio fd would otherwise disappear at exec.
            if unsafe { nix::libc::fcntl(fd, nix::libc::F_SETFD, 0) } < 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    if targets.contains(&source) {
        // This descriptor is now a user redirection, not an owned temporary.
        let _ = file.into_raw_fd();
    }
    Ok(())
}

/// The word after `>&` or `<&`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DupTarget {
    /// `N>&-`: close N.
    Close,
    /// `N>&M`: make N a copy of M.
    Copy(RawFd),
    /// `N>&M-`: move M to N (copy, then close M).
    Move(RawFd),
}

impl DupTarget {
    /// The descriptor read from, if any.
    fn source(self) -> Option<RawFd> {
        match self {
            DupTarget::Close => None,
            DupTarget::Copy(fd) | DupTarget::Move(fd) => Some(fd),
        }
    }
}

fn duplicate_target(data: &str) -> io::Result<DupTarget> {
    if data == "-" {
        return Ok(DupTarget::Close);
    }
    let (digits, moved) = match data.strip_suffix('-') {
        Some(digits) => (digits, true),
        None => (data, false),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bad file descriptor",
        ));
    }
    let fd = digits
        .parse::<RawFd>()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad file descriptor"))?;
    Ok(if moved {
        DupTarget::Move(fd)
    } else {
        DupTarget::Copy(fd)
    })
}

fn apply_one_redirect(
    kind: &RedirectKind,
    fd: RawFd,
    data: &str,
    noclobber: bool,
) -> io::Result<()> {
    match kind {
        RedirectKind::Output | RedirectKind::Clobber => redirect_file(
            open_output(data, noclobber && *kind != RedirectKind::Clobber)?,
            &[fd],
        ),
        RedirectKind::Append => redirect_file(
            OpenOptions::new().create(true).append(true).open(data)?,
            &[fd],
        ),
        RedirectKind::Input => redirect_file(File::open(data)?, &[fd]),
        RedirectKind::HereString | RedirectKind::HereDoc => {
            redirect_file(heredoc_file(data)?, &[fd])
        }
        RedirectKind::DupOutput | RedirectKind::DupInput => {
            match duplicate_target(data)? {
                DupTarget::Close => {
                    if let Err(error) = close(fd) {
                        // Closing an already closed descriptor is legal.
                        if error != Errno::EBADF {
                            return Err(error.into());
                        }
                    }
                }
                DupTarget::Copy(source) => dup2_raw(source, fd).map_err(io::Error::from)?,
                DupTarget::Move(source) => {
                    dup2_raw(source, fd).map_err(io::Error::from)?;
                    if source != fd {
                        close(source).map_err(io::Error::from)?;
                    }
                }
            }
            Ok(())
        }
        RedirectKind::OutputAll => redirect_file(open_output(data, noclobber)?, &[1, 2]),
        RedirectKind::AppendAll => redirect_file(
            OpenOptions::new().create(true).append(true).open(data)?,
            &[1, 2],
        ),
    }
}

fn redirect_fd(redir: &Redirect) -> RawFd {
    match redir.kind {
        RedirectKind::Output
        | RedirectKind::Clobber
        | RedirectKind::Append
        | RedirectKind::DupOutput
        | RedirectKind::OutputAll
        | RedirectKind::AppendAll => redir.fd.unwrap_or(1),
        RedirectKind::Input
        | RedirectKind::HereString
        | RedirectKind::HereDoc
        | RedirectKind::DupInput => redir.fd.unwrap_or(0),
    }
}

fn redirect_targets(redir: &Redirect) -> Vec<RawFd> {
    if matches!(
        redir.kind,
        RedirectKind::OutputAll | RedirectKind::AppendAll
    ) {
        vec![1, 2]
    } else {
        vec![redirect_fd(redir)]
    }
}

fn append_literal_text(parts: &[WordPart], text: &mut String) -> Option<()> {
    for part in parts {
        match part {
            WordPart::Literal(part) | WordPart::SingleQuoted(part) => text.push_str(part),
            WordPart::DoubleQuoted(parts) => append_literal_text(parts, text)?,
            WordPart::Escaped(ch) => text.push(*ch),
            _ => return None,
        }
    }
    Some(())
}

fn preview_redirect_target(redir: &Redirect, state: Option<&ShellState>) -> Option<String> {
    if let Some(state) = state {
        let mut fields = crate::expand::preview_word(&redir.target, state)?;
        return if fields.len() == 1 {
            fields.pop()
        } else {
            None
        };
    }
    let mut text = String::new();
    append_literal_text(&redir.target, &mut text)?;
    Some(text)
}

fn preview_dup_target(redir: &Redirect, state: Option<&ShellState>) -> Option<DupTarget> {
    duplicate_target(&preview_redirect_target(redir, state)?).ok()
}

fn descriptor_path(path: &Path) -> Option<RawFd> {
    let number = path.file_name()?.to_str()?;
    let fd = number.parse::<RawFd>().ok()?;
    if fd < 0 || fd.to_string() != number {
        return None;
    }
    let parent = path.parent()?;
    if cfg!(any(target_os = "linux", target_os = "android")) {
        if parent == Path::new("/proc/self/fd") || parent == Path::new("/proc/thread-self/fd") {
            return Some(fd);
        }
        // Resolve directory aliases without following proc's final magic link.
        let parent = std::fs::canonicalize(parent).ok()?;
        ["/proc/self/fd", "/proc/thread-self/fd"]
            .iter()
            .any(|directory| std::fs::canonicalize(directory).is_ok_and(|dir| dir == parent))
            .then_some(fd)
    } else {
        (parent == Path::new("/dev/fd")).then_some(fd)
    }
}

/// An open creates its usual file description. This only models whether the
/// pathname can refer to a pipe already available through an fd.
fn redirect_path_source(path: &Path) -> Option<RawFd> {
    let mut path = Cow::Borrowed(path);
    for _ in 0..40 {
        if let Some(source) = descriptor_path(&path) {
            return Some(source);
        }
        let link = std::fs::read_link(&path).ok()?;
        path = Cow::Owned(path.parent()?.join(link));
    }
    None
}

fn standard_descriptor_path(path: &Path) -> bool {
    ["/dev/stdin", "/dev/stdout", "/dev/stderr"]
        .iter()
        .any(|name| path == Path::new(name))
        || path.parent().is_some_and(|directory| {
            ["/dev/fd", "/proc/self/fd", "/proc/thread-self/fd"]
                .iter()
                .any(|name| directory == Path::new(name))
        })
}

fn redirects_output_to_path(kind: &RedirectKind) -> bool {
    matches!(
        kind,
        RedirectKind::Output
            | RedirectKind::Clobber
            | RedirectKind::Append
            | RedirectKind::OutputAll
            | RedirectKind::AppendAll
    )
}

fn preview_fd_variable(name: &str, state: &ShellState) -> Option<RawFd> {
    let word = vec![WordPart::DoubleQuoted(vec![WordPart::Variable(
        name.to_owned(),
    )])];
    let fields = crate::expand::preview_word(&word, state)?;
    let [text] = fields.as_slice() else {
        return None;
    };
    text.trim().parse::<RawFd>().ok().filter(|fd| *fd >= 0)
}

fn owns_redirected_stdin(redirects: &[Redirect]) -> bool {
    let Some(index) = redirects.iter().rposition(|redir| {
        redir.fd_var.is_none()
            && redirect_fd(redir) == 0
            && matches!(
                redir.kind,
                RedirectKind::Input | RedirectKind::HereString | RedirectKind::HereDoc
            )
    }) else {
        return false;
    };
    // An owned input can be dropped after a prefix. A dup from elsewhere
    // might share an open descriptor that the shell will read again.
    keeps_pipeline_fd(&redirects[index + 1..], 0, None)
}

fn redirects_preserve_private_stdin(redirects: &[Redirect], state: &ShellState) -> bool {
    redirects.iter().all(|redir| {
        if redir.fd_var.is_some() || redirect_fd(redir) == 0 {
            return false;
        }
        match redir.kind {
            RedirectKind::Output
            | RedirectKind::Clobber
            | RedirectKind::Append
            | RedirectKind::OutputAll
            | RedirectKind::AppendAll => crate::expand::preview_word(&redir.target, state)
                .is_some_and(|fields| fields.len() == 1),
            RedirectKind::DupInput | RedirectKind::DupOutput => {
                preview_dup_target(redir, Some(state))
                    .is_some_and(|target| target.source() != Some(0))
            }
            _ => false,
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PipelineFd {
    Connected,
    Replaced,
    Unresolved,
}

pub(crate) fn keeps_pipeline_fd(
    redirects: &[Redirect],
    fd: RawFd,
    state: Option<&ShellState>,
) -> bool {
    pipeline_fd(redirects, fd, state) == PipelineFd::Connected
}

/// Follow ordered descriptor copies and path-based reopens without expanding
/// effectful words.
pub(crate) fn pipeline_fd(
    redirects: &[Redirect],
    fd: RawFd,
    mut state: Option<&ShellState>,
) -> PipelineFd {
    use PipelineFd::{Connected, Replaced, Unresolved};

    if redirects.is_empty() {
        return Connected;
    }
    let mut connections = HashMap::from([(fd, Connected)]);
    let mut named_copy = false;
    let connection = |source, connections: &HashMap<_, _>, named_copy| {
        connections.get(&source).copied().unwrap_or({
            if named_copy && source >= FIRST_NAMED_FD {
                Unresolved
            } else {
                Replaced
            }
        })
    };

    for redir in redirects {
        let duplicates = matches!(redir.kind, RedirectKind::DupOutput | RedirectKind::DupInput);
        let may_copy = || named_copy || connections.values().any(|fd| *fd != Replaced);
        let dup = if duplicates {
            preview_dup_target(redir, state)
        } else {
            None
        };
        let source;
        if duplicates {
            source = if let Some(dup) = dup {
                dup.source().map_or(Replaced, |source| {
                    connection(source, &connections, named_copy)
                })
            } else {
                // An unknown target may also move and close its source.
                let may_copy = may_copy();
                for fd in connections.values_mut().filter(|fd| **fd == Connected) {
                    *fd = Unresolved;
                }
                state = None;
                if may_copy {
                    Unresolved
                } else {
                    Replaced
                }
            };
        } else {
            let word = preview_redirect_target(redir, state);
            let writes = redirects_output_to_path(&redir.kind);
            let reads = redir.kind == RedirectKind::Input;
            source = if (reads || writes) && may_copy() {
                match word.as_deref() {
                    Some(word) => {
                        let path = Path::new(word);
                        let same_direction = (fd == 0 && reads) || (fd == 1 && writes);
                        match redirect_path_source(path) {
                            Some(source) => match connection(source, &connections, named_copy) {
                                Connected if same_direction && standard_descriptor_path(path) => {
                                    Connected
                                }
                                Replaced if standard_descriptor_path(path) => Replaced,
                                _ => Unresolved,
                            },
                            None if state.is_none()
                                && std::fs::symlink_metadata(path)
                                    .ok()
                                    .is_none_or(|metadata| metadata.file_type().is_symlink()) =>
                            {
                                // An earlier expansion can create or retarget the link.
                                Unresolved
                            }
                            None => Replaced,
                        }
                    }
                    None => Unresolved,
                }
            } else {
                Replaced
            };
            // Later targets may see assignments from this redirect's expansion.
            if redir.here_doc.as_ref().is_some_and(|doc| doc.expand_vars) || word.is_none() {
                state = None;
            }
        }
        if let Some(name) = &redir.fd_var {
            if dup == Some(DupTarget::Close) {
                if let Some(source) = state.and_then(|state| preview_fd_variable(name, state)) {
                    connections.insert(source, Replaced);
                } else {
                    for fd in connections.values_mut().filter(|fd| **fd == Connected) {
                        *fd = Unresolved;
                    }
                }
                continue;
            }
            // A fresh descriptor can reuse a previously closed fd.
            if source != Replaced {
                named_copy = true;
                for (_, fd) in connections
                    .iter_mut()
                    .filter(|(number, fd)| **number >= FIRST_NAMED_FD && **fd == Replaced)
                {
                    *fd = Unresolved;
                }
            }
            state = None;
        } else {
            for target in redirect_targets(redir) {
                connections.insert(target, source);
            }
        }
        if let Some(DupTarget::Move(source)) = dup {
            if redir.fd_var.is_some() || source != redirect_fd(redir) {
                connections.insert(source, Replaced);
            }
        }
    }
    connection(fd, &connections, named_copy)
}

pub(crate) fn redirect_error(data: &str, error: io::Error, state: &mut ShellState) -> i32 {
    let message = format!("{data}: {error}");
    // Respect earlier stderr redirects without panicking when stderr is closed.
    let _ = writeln!(std::io::stderr(), "jsh: {message}");
    state.set_error(message, 1);
    1
}

/// Expand one file name for a redirection or `$(<file)`. Leave fatal word
/// expansion errors pending so the *enclosing* command can stop before it
/// assigns a value or runs a builtin. An ambiguous redirect only fails the
/// operation that opened the file.
pub(crate) fn expand_redirect_path(target: &Word, state: &mut ShellState) -> Option<String> {
    let mut targets = expand_word(target, state);
    if state.expansion_error.is_some() {
        return None;
    }
    if targets.len() != 1 {
        redirect_error(
            "redirection",
            io::Error::new(io::ErrorKind::InvalidInput, "ambiguous redirect"),
            state,
        );
        return None;
    }
    targets.pop()
}

fn expand_redirect(redir: &Redirect, state: &mut ShellState) -> Result<String, i32> {
    state.without_pending_prefix(|state| expand_redirect_target(redir, state))
}

fn expand_redirect_target(redir: &Redirect, state: &mut ShellState) -> Result<String, i32> {
    let data = if redir.kind == RedirectKind::HereString {
        // No field splitting or pathname expansion; exactly one appended LF.
        format!("{}\n", expand_word_to_string(&redir.target, state))
    } else if let Some(options) = &redir.here_doc {
        if options.expand_vars {
            crate::expand::expand_here_doc(&options.content, state)
        } else {
            options.content.clone()
        }
    } else {
        return expand_redirect_path(&redir.target, state)
            .ok_or_else(|| report_expansion_error(state).unwrap_or(1));
    };
    if let Some(code) = report_expansion_error(state) {
        return Err(code);
    }
    Ok(data)
}

/// Descriptors the redirections write to, which backups must not occupy.
/// A `{name}` redirection picks a free descriptor and has no fixed target.
fn reserved_targets(redirects: &[Redirect]) -> HashSet<RawFd> {
    redirects
        .iter()
        .filter(|redir| redir.fd_var.is_none())
        .flat_map(redirect_targets)
        .collect()
}

/// The descriptor number a `{name}` variable holds.
fn fd_variable_value(name: &str, state: &mut ShellState) -> Option<RawFd> {
    // Closing an unbound name is an ambiguous redirect, not a read of
    // an unset parameter. Still propagate errors in its subscript.
    let default = if state.let_vars.contains_key(name) {
        ""
    } else {
        "-"
    };
    let word = crate::parser::parse_word_parts(&format!("${{{name}{default}}}"));
    let value = expand_word_to_string(&word, state);
    value.trim().parse::<RawFd>().ok().filter(|fd| *fd >= 0)
}

fn assign_fd_variable(name: &str, fd: OwnedFd, state: &mut ShellState) -> Result<(), i32> {
    let value = fd.as_raw_fd().to_string();
    let result = match name.find('[') {
        Some(open) => {
            let subscript = &name[open + 1..name.len() - 1];
            state.try_assign_element(&name[..open], subscript, subscript, &value, false)
        }
        None => state.try_assign_scalar(name, &value, false),
    };
    if let Err((message, kind)) = result {
        // A leaked writer can keep a process substitution blocked in `wait`.
        drop(fd);
        let _ = writeln!(io::stderr(), "jsh: {message}");
        // Under errexit Bash treats even a refused descriptor binding as
        // an assignment failure, including in an OR list.
        return Err(if kind == AbortKind::Line && !state.shell_opts.errexit {
            redirect_error(
                name,
                io::Error::other("cannot assign fd to variable"),
                state,
            )
        } else {
            handle_expansion_failure(state, message, kind)
        });
    }
    // The script now owns the descriptor until it explicitly closes it.
    let _ = fd.into_raw_fd();
    Ok(())
}

/// `{name}>file`, `{name}<file`, `{name}>&N`: open the target on the lowest
/// free descriptor from 10 up and store its number in `name`. `{name}>&-`
/// closes the descriptor `name` holds. Bash leaves these descriptors open
/// after the command (and to its children) for the script to manage, so
/// nothing is saved for restoration.
const FIRST_NAMED_FD: RawFd = 10;

fn apply_fd_variable_redirect(
    redir: &Redirect,
    name: &str,
    state: &mut ShellState,
    reserved: &mut HashSet<RawFd>,
) -> Result<(), i32> {
    let data = expand_redirect(redir, state)?;
    let is_dup = matches!(redir.kind, RedirectKind::DupOutput | RedirectKind::DupInput);
    if is_dup && data == "-" {
        let Some(fd) = fd_variable_value(name, state) else {
            if let Some(code) = report_expansion_error(state) {
                return Err(code);
            }
            let error = io::Error::new(io::ErrorKind::InvalidInput, "ambiguous redirect");
            return Err(redirect_error(name, error, state));
        };
        reserved.insert(fd);
        reserve_user_fd(fd, reserved).map_err(|error| redirect_error(name, error, state))?;
        // Closing a descriptor that is already closed is not an error.
        release_process_pipe(state, fd);
        let _ = close(fd);
        return Ok(());
    }
    let noclobber = state.shell_opts.noclobber;
    let opened = (|| -> io::Result<(OwnedFd, Option<RawFd>)> {
        let (source, owned, moved) = match redir.kind {
            RedirectKind::Output | RedirectKind::Clobber => {
                let file = open_output(&data, noclobber && redir.kind != RedirectKind::Clobber)?;
                (file.as_raw_fd(), Some(file), None)
            }
            RedirectKind::Append => {
                let file = OpenOptions::new().create(true).append(true).open(&data)?;
                (file.as_raw_fd(), Some(file), None)
            }
            RedirectKind::Input => {
                let file = File::open(&data)?;
                (file.as_raw_fd(), Some(file), None)
            }
            RedirectKind::DupOutput | RedirectKind::DupInput => {
                let target = duplicate_target(&data)?;
                if let Some(source) = target.source() {
                    reserved.insert(source);
                    reserve_user_fd(source, reserved)?;
                }
                match target {
                    DupTarget::Copy(fd) => (fd, None, None),
                    DupTarget::Move(fd) => (fd, None, Some(fd)),
                    DupTarget::Close => unreachable!("handled above"),
                }
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "unsupported redirection for a descriptor variable",
                ))
            }
        };
        // SAFETY: duplicating a descriptor that is open (or failing with EBADF).
        let fd = unsafe { nix::libc::fcntl(source, nix::libc::F_DUPFD, FIRST_NAMED_FD) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        drop(owned);
        // SAFETY: F_DUPFD created a new descriptor owned by this redirect.
        Ok((unsafe { OwnedFd::from_raw_fd(fd) }, moved))
    })();
    let (fd, moved) = opened.map_err(|error| redirect_error(&data, error, state))?;
    assign_fd_variable(name, fd, state)?;
    if let Some(moved) = moved {
        release_process_pipe(state, moved);
        let _ = close(moved);
    }
    Ok(())
}

fn setup_redirects(redirects: &[Redirect], state: &mut ShellState) -> Result<RedirectGuard, i32> {
    setup_redirects_for_stage(redirects, state, ValuePipeStage::default())
}

fn setup_redirects_for_stage(
    redirects: &[Redirect],
    state: &mut ShellState,
    value_stage: ValuePipeStage<'_>,
) -> Result<RedirectGuard, i32> {
    let mut guard = RedirectGuard::default();
    if redirects.is_empty() {
        return Ok(guard);
    }
    let _ = io::stdout().flush();
    let _ = io::stderr().flush();
    apply_redirects(redirects, state, value_stage, Some(&mut guard))?;
    Ok(guard)
}

fn apply_redirects_in_child(
    redirects: &[Redirect],
    state: &mut ShellState,
    value_stage: ValuePipeStage<'_>,
) -> Result<(), i32> {
    apply_redirects(redirects, state, value_stage, None)
}

fn apply_redirects(
    redirects: &[Redirect],
    state: &mut ShellState,
    value_stage: ValuePipeStage<'_>,
    mut guard: Option<&mut RedirectGuard>,
) -> Result<(), i32> {
    let mut reserved = reserved_targets(redirects);
    let last_stdout = if value_stage.has_output() {
        redirects
            .iter()
            .rposition(|redir| redir.fd_var.is_none() && redirect_targets(redir).contains(&1))
    } else {
        None
    };
    for (index, redir) in redirects.iter().enumerate() {
        if let Some(name) = &redir.fd_var {
            apply_fd_variable_redirect(redir, name, state, &mut reserved)?;
            continue;
        }
        let data = expand_redirect(redir, state)?;
        if last_stdout == Some(index)
            && redirects_output_to_path(&redir.kind)
            && redirect_path_source(Path::new(&data)).is_none()
        {
            // A dynamically named FIFO can need the system consumer to
            // start before the open finishes.
            value_stage.byte_output();
        }
        let mut moved = None;
        let result = (|| -> io::Result<()> {
            if matches!(redir.kind, RedirectKind::DupOutput | RedirectKind::DupInput) {
                // Bash leaves a move's source closed after the command.
                let target = duplicate_target(&data)?;
                if let Some(source) = target.source() {
                    reserved.insert(source);
                    value_stage.prepare_fd(|| reserve_user_fd(source, &reserved))?;
                    if matches!(target, DupTarget::Move(_)) && source != redirect_fd(redir) {
                        moved = Some(source);
                    }
                }
            }
            for fd in redirect_targets(redir) {
                value_stage.prepare_fd(|| reserve_user_fd(fd, &reserved))?;
                if let Some(guard) = guard.as_deref_mut() {
                    value_stage.prepare_fd(|| guard.save(fd, &reserved))?;
                }
            }
            apply_one_redirect(
                &redir.kind,
                redirect_fd(redir),
                &data,
                state.shell_opts.noclobber,
            )
        })();
        if let Err(error) = result {
            return Err(redirect_error(&data, error, state));
        }
        if let Some(source) = moved {
            release_process_pipe(state, source);
        }
    }
    Ok(())
}

#[cfg(test)]
mod output_tests {
    use super::*;

    #[test]
    fn only_silent_strict_mode_options_can_precede_a_standalone_command() {
        for (source, allowed) in [
            ("set -eu", true),
            ("set -euo pipefail", true),
            ("set -u -e -o pipefail", true),
            ("set -eo pipefail -u", true),
            ("set", false),
            ("set -o", false),
            ("set +o pipefail", false),
            ("set -ex", false),
            ("set -eu --", false),
            ("set -u foo", false),
            ("set -o pipefail >log", false),
            ("X=y set -eu", false),
            ("set -e && echo ok", false),
            ("set -u | count", false),
            ("set -e &", false),
            ("! set -u", false),
            ("set -o $mode", false),
        ] {
            let commands = crate::parser::parse::Parser::new(source)
                .parse_program()
                .unwrap();
            assert_eq!(standalone_options(&commands[0]), allowed, "{source}");
        }
    }

    #[test]
    fn initial_lookup_obeys_import_order_and_exact_names() {
        let rows: &[&[u8]] = &[
            b"MISSING",
            b"=bad",
            b"X=first",
            b"X=yes=ok",
            b"XX=no",
            b"X=\xff",
            b"EMPTY=",
        ];
        for check in [false, true] {
            let mut arg = String::from("雪:/");
            let names = [("X", 3), ("XX", 3), ("X", 4), ("EMPTY", 5)];
            insert_values(rows.iter().copied(), &names, check, &mut arg).unwrap();
            assert_eq!(arg, "雪yes=okno:yes=ok/");
            for missing in ["MISSING", "OTHER"] {
                assert_eq!(
                    insert_values(
                        rows.iter().copied(),
                        &[(missing, 0), ("X", 0)],
                        check,
                        &mut arg
                    ),
                    None
                );
                assert_eq!(arg, "雪yes=okno:yes=ok/");
            }
        }
        for key in ["LC_ALL", "LC_CTYPE", "LANG", "SHLVL", "JSH_PRINTF_COMPAT"] {
            let setting = format!("{key}=one");
            let rows = [setting.as_bytes(), b"X=yes", setting.as_bytes()];
            let mut arg = String::new();
            assert_eq!(
                insert_values(rows.into_iter(), &[("X", 0)], true, &mut arg),
                None
            );
            assert!(arg.is_empty());
        }
    }

    #[test]
    fn startup_environment_preserves_import_order_and_bounds_lookups() {
        use std::os::unix::ffi::OsStringExt;
        for key in ["LC_ALL", "LC_CTYPE", "LANG", "SHLVL", "JSH_PRINTF_COMPAT"] {
            assert!(StartupEnv::snapshot(
                [(key.into(), "one".into()), (key.into(), "two".into())].into_iter()
            )
            .is_none());
        }
        let mut env = StartupEnv {
            entries: Some(vec![
                ("TEXT".into(), "first".into()),
                ("TEXT".into(), "last".into()),
                ("TEXT".into(), std::ffi::OsString::from_vec(vec![0xff])),
                ("EMPTY".into(), "".into()),
            ]),
            ..StartupEnv::default()
        };
        let mut out = String::new();
        env.append("EMPTY", &mut out).unwrap();
        assert!(out.is_empty());
        for _ in 0..7 {
            env.append("TEXT", &mut out).unwrap();
        }
        assert!(env.append("TEXT", &mut out).is_none());
        assert_eq!(out, "last".repeat(7));
        let mut guarded = StartupEnv::default();
        for name in [
            "",
            "SHLVL",
            "PWD",
            "LINENO",
            "BASH_COMMAND",
            "BASH_SOURCE",
            "_",
            "FUNCNAME",
            "PPID",
            "OPTIND",
            "OPTERR",
            "IFS",
            "RANDOM",
            "SECONDS",
            "PIPESTATUS",
            "item[0]",
            "arg:-default",
            "@",
            "*",
            "!",
            "?",
            "-",
        ] {
            assert_eq!(guarded.append(name, &mut out), None);
        }
        assert!(guarded.entries.is_none());
    }

    #[test]
    fn forked_value_input_can_exceed_the_public_byte_limit() {
        use crate::pipeline_data::PipelineData;
        use crate::value::Value;

        let completions = ValuePipeCompletions::new(1).unwrap();
        let carrier = ValuePipeFile::new(open_value_pipe_file().unwrap());
        let (read_end, write_end) = pipe_for_stdio().unwrap();
        let producer =
            completions.stage(0, None, Some(write_end.as_raw_fd()), None, Some(&carrier));
        let consumer = completions.stage(1, Some(read_end.as_raw_fd()), None, Some(&carrier), None);
        let values = vec![Value::String("typed value".into())];
        let output = PipelineData::Values(values.clone());
        let public = b"public bytes\n";
        let limit = 4;

        let mut writer = producer.output_writer(io::sink(), true);
        writer.write_all(public).unwrap();
        assert!(consumer.read_input(public.as_slice(), limit, None).is_err());

        struct ChunkedRead<F>(F);
        impl<F: FnMut(&mut [u8]) -> io::Result<usize>> io::Read for ChunkedRead<F> {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                self.0(buffer)
            }
        }
        let mut sent = 0;
        let mut writer = Some(producer.output_writer(io::sink(), true));
        let reader = ChunkedRead(|buffer: &mut [u8]| {
            // Each read wakes the producer to publish just the next chunk.
            let length = buffer.len().min(2).min(public.len() - sent);
            if length == 0 {
                producer.complete_output(&output, writer.take().unwrap().finish());
                return Ok(0);
            }
            let bytes = &public[sent..sent + length];
            writer.as_mut().unwrap().write_all(bytes)?;
            buffer[..length].copy_from_slice(bytes);
            sent += length;
            Ok(length)
        });
        let input = consumer.read_input(reader, limit, None).unwrap();
        assert!(matches!(input, PipelineData::Values(actual) if actual == values));

        // Extra bytes invalidate the private payload, even with a carrier.
        let extra = [public.as_slice(), b"diagnostic\n"].concat();
        assert!(consumer.read_input(extra.as_slice(), limit, None).is_err());
        let buffered = consumer
            .read_input(extra.as_slice(), extra.len(), None)
            .unwrap();
        assert!(matches!(buffered, PipelineData::Bytes(actual) if actual == extra));

        // An ordinary producer gets only one extra byte to detect overflow.
        producer.byte_output();
        let mut ordinary = io::Cursor::new(public);
        assert!(consumer.read_input(&mut ordinary, limit, None).is_err());
        assert_eq!(ordinary.position(), (limit + 1) as u64);
    }

    #[test]
    fn a_partial_value_payload_requires_a_matching_row_request_and_byte_stream() {
        use crate::pipeline_data::PipelineData;
        use crate::value::Value;

        let completions = ValuePipeCompletions::new(1).unwrap();
        let carrier = ValuePipeFile::new(open_value_pipe_file().unwrap());
        let (read_end, write_end) = pipe_for_stdio().unwrap();
        let producer = completions
            .stage(0, None, Some(write_end.as_raw_fd()), None, Some(&carrier))
            .with_payload_row_limit(Some(1));
        let consumer = completions.stage(1, Some(read_end.as_raw_fd()), None, Some(&carrier), None);
        let first = Value::Binary(vec![0, 255]);
        let mut deep = Value::Null;
        for _ in 0..66 {
            deep = Value::List(vec![deep]);
        }
        let output = PipelineData::Values(vec![first.clone(), deep]);
        let public = b"complete public output\n";
        struct ShortWriter;
        impl io::Write for ShortWriter {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                Ok(bytes.len().min(3))
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut writer = producer.output_writer(ShortWriter, true);
        writer.write_all(public).unwrap();
        producer.complete_output(&output, writer.finish());

        let input = consumer.read_input(public.as_slice(), 4, Some(1)).unwrap();
        assert!(matches!(input, PipelineData::Values(rows) if rows == vec![first]));
        assert!(consumer.read_input(public.as_slice(), 4, Some(2)).is_err());
        assert!(consumer.read_input(public.as_slice(), 4, None).is_err());
        let remainder = &public[1..];
        let input = consumer
            .read_input(remainder, remainder.len(), Some(1))
            .unwrap();
        assert!(matches!(input, PipelineData::Bytes(bytes) if bytes == remainder));
        let replaced = b"Complete public output\n";
        assert_eq!(replaced.len(), public.len());
        let input = consumer
            .read_input(replaced.as_slice(), replaced.len(), Some(1))
            .unwrap();
        assert!(matches!(input, PipelineData::Bytes(bytes) if bytes == replaced));
        assert!(consumer
            .read_input(replaced.as_slice(), 4, Some(1))
            .is_err());
    }

    #[test]
    fn initial_foreground_stop_status_preserves_the_actual_signal() {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "kill -STOP $$"])
            .spawn()
            .expect("spawn stopping child");
        let pid = Pid::from_raw(child.id() as i32);
        let mut state = ShellState::new(false);
        let status = wait_for_fg(pid, &mut state, None);
        let stopped = state.jobs.jobs.first().map(|job| job.status.clone());
        let _ = child.kill();
        let _ = child.wait();

        assert_eq!(status, 128 + nix::sys::signal::Signal::SIGSTOP as i32);
        assert_eq!(stopped, Some(crate::job::JobStatus::Stopped));
    }

    #[test]
    fn color_requires_a_terminal_and_no_color_must_be_absent() {
        assert!(should_use_color(true, false));
        assert!(!should_use_color(false, false));
        assert!(!should_use_color(true, true));
    }

    #[test]
    fn redirected_errors_and_hints_are_plain_text() {
        let error = format_shell_error("ech: command not found", false);
        let hint = format_command_hint("echo", false);

        assert_eq!(error, "jsh: ech: command not found");
        assert_eq!(hint, "       did you mean 'echo'?");
        assert!(!error.contains('\x1b'));
        assert!(!hint.contains('\x1b'));
        assert!(format_command_hint("echo", true).contains('\x1b'));
    }

    /// TIMEFORMAT values round microseconds to milliseconds and then
    /// truncate to the requested precision, as bash does.
    #[test]
    fn timeformat_rendering_matches_bash() {
        let real = std::time::Duration::from_micros(61_234_500);
        let user = std::time::Duration::from_micros(500_400);
        let sys = std::time::Duration::from_micros(499_600);
        assert_eq!(
            render_time_format("%R|%3lR|%0R|%1U|%2S|%lS|%P|%%|end%", real, user, sys),
            Ok("61.235|1m1.235s|61|0.5|0.50|0m0.500s|1.63|%|end%".to_string())
        );
        assert_eq!(render_time_format("%x", real, user, sys), Err('x'));
        assert_eq!(render_time_format("%3", real, user, sys), Err(' '));
        assert_eq!(
            render_time_format(POSIX_TIMEFORMAT, real, user, sys),
            Ok("real 61.23\nuser 0.50\nsys 0.50".to_string())
        );
    }
}
