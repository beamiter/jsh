/// Main shell REPL loop.
use crate::builtins;
use crate::cli::StartupOptions;
use crate::config;
use crate::editor::Editor;
use crate::environment::ShellState;
use crate::execution;
use crate::executor;
use crate::history::History;
use crate::hooks;
use crate::osc;
use crate::parser;
use crate::prompt;
use crate::session;
use crate::signal;
use nix::errno::Errno;
use nix::fcntl::{open, OFlag};
use nix::libc;
use nix::sys::stat::Mode;
use nix::unistd::{getpgrp, getpid, setpgid, tcsetpgrp};
use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

pub struct Shell {
    pub state: ShellState,
    pub history: History,
    pub editor: Editor,
    pub session_id: Option<String>,
    /// True if a session snapshot was successfully restored (skip config loading).
    session_restored: bool,
    load_startup_config: bool,
    startup_file: Option<PathBuf>,
    terminal_vim: Option<config::TerminalVimIntegration>,
    execution_seq: u64,
}

pub(crate) const MAX_PROGRAM_BYTES: usize = 64 * 1024 * 1024;

fn execute_text(source: &str, state: &mut ShellState) -> i32 {
    // This is the complete, single-use input of a noninteractive shell.
    // Avoid copying its source and AST into the interactive parser cache.
    execute_parsed(parser::parse::Parser::new(source).parse_program(), state)
}

type Program = Result<Vec<parser::ast::CompleteCommand>, parser::parse::ParseError>;

fn execute_parsed(parsed: Program, state: &mut ShellState) -> i32 {
    match parsed {
        Ok(commands) => executor::execute_program(&commands, state),
        Err(e) => {
            eprintln!("jsh: {}", e);
            state.last_exit_code = 2;
            2
        }
    }
}

fn execution_journal_warning(event: &'static str, error: &io::Error) -> String {
    format!(
        "jsh: execution journal {event} was not confirmed ({:?})",
        error.kind()
    )
}

fn finish_noninteractive(mut state: ShellState, status: i32) -> i32 {
    state.last_exit_code = status;
    run_exit_trap(&mut state)
}

fn prepare_noninteractive() {
    builtins::reset_exit_request();
    signal::reset_pending_signals();
    signal::install_noninteractive_signals();
}

fn initial_state(arg0: String, args: Vec<String>, start: std::time::SystemTime) -> ShellState {
    let mut state = ShellState::with_invocation(false, arg0, args, start);
    // Like bash, every shell process — `-c`, a script, stdin — is one level
    // deeper than the one that started it.
    state.increment_shlvl();
    state
}

enum ProgramReadError {
    Signaled(i32),
    Io(io::Error),
}

// Keep short scripts in the caller's frame. An EOF is required even
// after a short read, since files and pipes can return partial input.
const SHORT_PROGRAM: usize = 512;

fn read_chunk(reader: &mut impl Read, buf: &mut [u8]) -> Result<usize, ProgramReadError> {
    loop {
        if let Some(status) = signal::take_pending_status() {
            return Err(ProgramReadError::Signaled(status));
        }
        match reader.read(buf) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(ProgramReadError::Io(error)),
            Ok(n) => {
                if let Some(status) = signal::take_pending_status() {
                    return Err(ProgramReadError::Signaled(status));
                }
                return Ok(n);
            }
        }
    }
}

fn program_too_large(max_bytes: usize) -> ProgramReadError {
    ProgramReadError::Io(io::Error::new(
        io::ErrorKind::InvalidData,
        format!("program exceeds the {max_bytes} byte limit"),
    ))
}

/// Read a complete noninteractive program. A short first read, partial
/// UTF-8 sequence or interruption must never execute a truncated program.
fn read_program(
    mut reader: impl Read,
    buf: &mut [u8; SHORT_PROGRAM],
    max_bytes: usize,
) -> Result<Cow<'_, str>, ProgramReadError> {
    let mut len = 0;
    while len < buf.len() {
        let n = read_chunk(&mut reader, &mut buf[len..])?;
        if n == 0 {
            return std::str::from_utf8(&buf[..len])
                .map(Cow::Borrowed)
                .map_err(|e| ProgramReadError::Io(io::Error::new(io::ErrorKind::InvalidData, e)));
        }
        len += n;
        if len > max_bytes {
            return Err(program_too_large(max_bytes));
        }
    }
    read_long_program(reader, buf, max_bytes).map(Cow::Owned)
}

// Only larger programs need a heap buffer and the larger read window.
#[inline(never)]
fn read_long_program(
    mut reader: impl Read,
    prefix: &[u8],
    max_bytes: usize,
) -> Result<String, ProgramReadError> {
    let mut input = Vec::with_capacity(8192 + prefix.len());
    input.extend_from_slice(prefix);
    let mut buffer = [0_u8; 8192];
    loop {
        let n = read_chunk(&mut reader, &mut buffer)?;
        if n == 0 {
            break;
        }
        if n > max_bytes - input.len() {
            return Err(program_too_large(max_bytes));
        }
        input.extend_from_slice(&buffer[..n]);
    }
    String::from_utf8(input)
        .map_err(|error| ProgramReadError::Io(io::Error::new(io::ErrorKind::InvalidData, error)))
}

fn open_script_interruptibly(path: &Path) -> Result<File, ProgramReadError> {
    let file = loop {
        if let Some(status) = signal::take_pending_status() {
            return Err(ProgramReadError::Signaled(status));
        }
        match open(path, OFlag::O_RDONLY | OFlag::O_CLOEXEC, Mode::empty()) {
            Ok(fd) => break File::from(fd),
            Err(Errno::EINTR) => {
                if let Some(status) = signal::take_pending_status() {
                    return Err(ProgramReadError::Signaled(status));
                }
            }
            Err(error) => {
                return Err(ProgramReadError::Io(io::Error::from_raw_os_error(
                    error as i32,
                )));
            }
        }
    };
    Ok(file)
}

/// Execute a `-c` command without loading startup files, history, or sessions.
pub fn run_command(command: &str, arg0: &str, args: &[String]) -> i32 {
    run_command_owned(command, arg0.to_owned(), args.to_vec())
}

fn run_command_owned(command: &str, arg0: String, args: Vec<String>) -> i32 {
    run_source(Source::Command(command), Cow::Owned(arg0), args, None)
}

pub(crate) fn run_cli_command(
    command: &str,
    arg0: String,
    args: Vec<String>,
    options: &StartupOptions,
) -> i32 {
    run_source(
        Source::Command(command),
        Cow::Owned(arg0),
        args,
        Some(options),
    )
}

#[derive(Clone, Copy)]
enum Source<'a> {
    Command(&'a str),
    Script(&'a Path),
    Stdin,
}

impl<'a> Source<'a> {
    fn read<'b>(
        &'b self,
        buf: &'b mut [u8; SHORT_PROGRAM],
    ) -> Result<Cow<'b, str>, ProgramReadError> {
        match *self {
            Self::Command(command) => Ok(Cow::Borrowed(command)),
            // The lexer treats a shebang as a comment. Keep it to preserve
            // the script's LINENO and BASH_LINENO positions.
            Self::Script(path) => {
                read_program(open_script_interruptibly(path)?, buf, MAX_PROGRAM_BYTES)
            }
            Self::Stdin => read_program(io::stdin().lock(), buf, MAX_PROGRAM_BYTES),
        }
    }
}

struct SimpleBuiltin<'a> {
    name: &'a str,
    args: Vec<String>,
    append_positionals: bool,
}

/// Ignore the shebang and header comments only for the startup probes.
/// A fallback must see the original source and line numbers.
fn skip_header(text: &str) -> Option<&str> {
    let mut text = text.trim_start_matches([' ', '\t', '\n']);
    while let Some(comment) = text.strip_prefix('#') {
        text = comment
            .split_once('\n')?
            .1
            .trim_start_matches([' ', '\t', '\n']);
    }
    Some(text)
}

fn command_body(text: &str) -> Option<&str> {
    let mut text = skip_header(text)?;
    // Inspect one literal set command only. The ordinary parser handles
    // substitutions, option changes with side effects and compound lists.
    if let Some(flags) = text
        .strip_prefix("set ")
        .or_else(|| text.strip_prefix("set\t"))
    {
        let (flags, remaining) = flags.split_once([';', '\n'])?;
        let words = flags.split([' ', '\t']).filter(|s| !s.is_empty()).map(Some);
        if !executor::silent_set_flags(words) {
            return None;
        }
        text = skip_header(remaining)?;
    }
    // One optional semicolon may precede trailing blank lines. Do not
    // trim a newline before the semicolon (a separate empty command).
    let text = text.trim_end_matches([' ', '\t', '\n']);
    Some(text.strip_suffix(';').unwrap_or(text))
}

/// Recognize a whole command of literals and protected arguments.
fn literal_builtin<'a>(
    text: &'a str,
    arg0: &str,
    positional: &[String],
    mut env: executor::StartupEnv,
) -> Option<SimpleBuiltin<'a>> {
    // Reject other programs after looking at most one builtin name ahead.
    let end = text
        .as_bytes()
        .iter()
        .take(7)
        .position(|b| matches!(b, b' ' | b'\t'))
        .unwrap_or(text.len());
    let (name, mut rest) = text.split_at(end);
    if !matches!(
        name,
        "true" | "false" | ":" | "echo" | "printf" | "test" | "["
    ) {
        return None;
    }

    let mut args = Vec::new();
    loop {
        rest = rest.trim_start_matches([' ', '\t']);
        // Only a comment at a word boundary on the final line is safe.
        if rest.starts_with('#') && !rest.contains('\n') {
            rest = "";
        }
        let Some(&first) = rest.as_bytes().first() else {
            return Some(SimpleBuiltin {
                name,
                args,
                append_positionals: false,
            });
        };
        let printf_format = name == "printf" && args.is_empty();
        let word;
        if matches!(first, b'\'' | b'"') {
            let (body, tail) = rest[1..].split_once(char::from(first))?;
            if (!tail.is_empty() && !tail.starts_with([' ', '\t'])) || body.contains('\0') {
                return None;
            }
            rest = tail;
            // In a double-quoted format, \n and similar escapes reach
            // printf intact. A final backslash may escape the quote
            // found above, so the parser must decide where that word ends.
            let literal = match first {
                b'\'' => true,
                _ if printf_format => {
                    !body.ends_with('\\')
                        && !body.contains("\\\\")
                        && !body.contains(['$', '`', '\r', '\n'])
                }
                _ => !body.contains(['\\', '$', '`']),
            };
            word = if literal {
                body
            } else {
                // Unbraced indices have exactly one digit. Leave missing
                // arguments and operators to expansion.
                match body.as_bytes() {
                    b"$@" if tail.trim_matches([' ', '\t']).is_empty() => {
                        return Some(SimpleBuiltin {
                            name,
                            args,
                            append_positionals: true,
                        });
                    }
                    b"$#" => {
                        args.push(positional.len().to_string());
                        continue;
                    }
                    b"$0" => arg0,
                    [b'$', digit @ b'1'..=b'9'] => positional.get(usize::from(*digit - b'1'))?,
                    _ if !printf_format => {
                        args.push(env.joined(body, arg0, positional)?);
                        continue;
                    }
                    _ => return None,
                }
            };
        } else {
            let end = rest.find([' ', '\t']).unwrap_or(rest.len());
            (word, rest) = rest.split_at(end);
            // A standalone closing bracket has no glob opener.
            if !(parser::parse::is_plain_word(word) || (name == "[" && word == "]")) {
                return None;
            }
        }
        if printf_format && (word.starts_with('-') || crate::printf::may_store_count(word)) {
            return None;
        }
        args.push(word.to_owned());
    }
}

fn standalone_source(
    text: &str,
    arg0: &str,
    args: &mut Vec<String>,
    start: std::time::SystemTime,
    env: executor::StartupEnv,
) -> Option<i32> {
    let text = command_body(text)?;
    if text.starts_with("from-") {
        return executor::standalone_line(text, arg0, args, env);
    }
    let builtin = literal_builtin(text, arg0, args, env)?;
    if builtin.append_positionals {
        executor::standalone_with_positionals(builtin.name, builtin.args, args, start)
    } else {
        executor::standalone_builtin(builtin.name, &builtin.args, start)
    }
}

/// Only a fresh CLI process can skip environment updates. Library and
/// supervised calls, tracing and SHLVL warnings take the full path
/// before reading input, even if the read will fail or block.
fn run_source(
    source: Source<'_>,
    arg0: Cow<'_, str>,
    mut args: Vec<String>,
    cli: Option<&StartupOptions>,
) -> i32 {
    // CLI fast paths may read a slow pipe before constructing ShellState.
    // Both SECONDS and printf's -2 must refer to the start of that wait.
    let start = std::time::SystemTime::now();
    prepare_noninteractive();
    let parsed = if let Some(options) = cli.filter(|options| {
        options.allows_standalone()
            && !std::env::var("SHLVL")
                .is_ok_and(|s| s.trim().parse::<i64>().is_ok_and(|n| n >= 999))
    }) {
        let env = || executor::StartupEnv::new(options.initial_env);
        let mut buf = [0; SHORT_PROGRAM];
        let parsed = match source.read(&mut buf) {
            Ok(text) => {
                if let Some(status) = standalone_source(&text, &arg0, &mut args, start, env()) {
                    return status;
                }
                let mut parser = parser::parse::Parser::new(&text);
                if let Some(name) = parser.single_command_name() {
                    if let Some(status) = executor::standalone_builtin(name, &[], start) {
                        return status;
                    }
                }
                let program = parser.parse_program();
                if let Ok(commands) = &program {
                    if let Some(status) =
                        executor::try_standalone(commands, &arg0, &mut args, start, env())
                    {
                        return status;
                    }
                }
                Ok(program)
            }
            Err(error) => Err(error),
        };
        Some(parsed)
    } else {
        None
    };
    run_with_state(source, parsed, arg0.into_owned(), args, cli, start)
}

// Keep the large ShellState stack frame off the standalone path.
#[inline(never)]
fn run_with_state(
    source: Source<'_>,
    parsed: Option<Result<Program, ProgramReadError>>,
    arg0: String,
    args: Vec<String>,
    cli: Option<&StartupOptions>,
    start: std::time::SystemTime,
) -> i32 {
    let mut state = initial_state(arg0, args, start);
    if let Some(options) = cli {
        options.apply(&mut state);
    }
    match source {
        Source::Command(_) => state.command_string = true,
        Source::Stdin => state.stdin_input = true,
        // The resolved path is BASH_SOURCE[0] in the main frame. Keep
        // the invocation spelling in $0, including for scripts on PATH.
        Source::Script(path) => state.push_call_frame(crate::callstack::CallFrame::main_script(
            &path.to_string_lossy(),
        )),
    }
    let status = match parsed.unwrap_or_else(|| {
        source
            .read(&mut [0; SHORT_PROGRAM])
            .map(|text| parser::parse::Parser::new(&text).parse_program())
    }) {
        Ok(program) => execute_parsed(program, &mut state),
        Err(ProgramReadError::Signaled(status)) => status,
        Err(ProgramReadError::Io(error)) if matches!(source, Source::Script(_)) => {
            eprintln!("jsh: {}: {}", state.arg0, error);
            if error.kind() == std::io::ErrorKind::NotFound {
                127
            } else {
                126
            }
        }
        Err(ProgramReadError::Io(error)) => {
            eprintln!("jsh: stdin: {}", error);
            1
        }
    };
    finish_noninteractive(state, status)
}

/// Record one supervised command without exposing the recipe in its journal.
/// The supervisor approves execution independently and checks this private
/// evidence against the process exit. A missing Finish remains unresolved.
pub(crate) fn run_workspace_command(
    command: &str,
    arg0: String,
    args: Vec<String>,
    binding: &execution::WorkspaceExecution,
) -> i32 {
    use sha2::{Digest, Sha256};

    let start = || -> io::Result<_> {
        let cwd = std::env::current_dir()?
            .into_os_string()
            .into_string()
            .map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "unrepresentable Workspace cwd")
            })?;
        binding.journal.reserve_new()?;
        binding.journal.record_start_reconciled(
            &binding.id,
            Some(&binding.session_id),
            1,
            &format!("sha256:{:x}", Sha256::digest(command.as_bytes())),
            &cwd,
            execution::unix_time_ms(),
        )
    };
    let lifecycle = match start() {
        Ok(lifecycle) => lifecycle,
        Err(error) => {
            eprintln!("{}", execution_journal_warning("Workspace Start", &error));
            return 74;
        }
    };
    let started = std::time::Instant::now();
    let status = run_command_owned(command, arg0, args);
    let finish = || -> io::Result<()> {
        let cwd = std::env::current_dir()?
            .into_os_string()
            .into_string()
            .map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "unrepresentable Workspace cwd")
            })?;
        binding.journal.record_finish_reconciled(
            &lifecycle,
            status,
            started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
            &cwd,
            execution::unix_time_ms(),
        )
    };
    if let Err(error) = finish() {
        eprintln!("{}", execution_journal_warning("Workspace Finish", &error));
        return 74;
    }
    status
}

/// Resolve the script named on the command line the way bash does: a bare name
/// (no slash) that is not a file in the cwd is looked up in `$PATH`. Bash only
/// needs the file to be readable there, not executable. Anything else — a
/// relative or absolute path — is opened exactly as given, and a name that
/// cannot be found anywhere is returned unchanged so the caller's diagnostic
/// still quotes what the user typed.
pub(crate) fn resolve_script_path(path: &Path) -> Cow<'_, Path> {
    resolve_script_in(path, || std::env::var("PATH").ok())
}

/// Delay copying PATH until a bare name needs a search. The callable also
/// lets tests verify lookup behavior without changing the process environment.
fn resolve_script_in(path: &Path, search_path: impl FnOnce() -> Option<String>) -> Cow<'_, Path> {
    if path.as_os_str().as_encoded_bytes().contains(&b'/') || path.is_file() {
        return Cow::Borrowed(path);
    }
    for dir in search_path().as_deref().unwrap_or("").split(':') {
        let dir = if dir.is_empty() { "." } else { dir };
        let candidate = Path::new(dir).join(path);
        if candidate.is_file() {
            return Cow::Owned(candidate);
        }
    }
    Cow::Borrowed(path)
}

/// Execute a script file without loading startup files, history, or sessions.
pub fn run_script(path: &Path, args: &[String]) -> i32 {
    run_script_owned(path, None, args.to_vec(), None)
}

pub(crate) fn run_script_owned(
    path: &Path,
    name: Option<String>,
    args: Vec<String>,
    cli: Option<&StartupOptions>,
) -> i32 {
    let arg0 = name
        .map(Cow::Owned)
        .unwrap_or_else(|| path.to_string_lossy());
    let script_path = resolve_script_path(path);
    run_source(Source::Script(&script_path), arg0, args, cli)
}

/// Read and execute standard input without loading or writing user state.
pub fn run_stdin(arg0: &str, args: &[String]) -> i32 {
    run_stdin_owned(arg0.to_owned(), args.to_vec(), None)
}

pub(crate) fn run_stdin_owned(
    arg0: String,
    args: Vec<String>,
    cli: Option<&StartupOptions>,
) -> i32 {
    run_source(Source::Stdin, Cow::Owned(arg0), args, cli)
}

/// Run non-interactive modes (-c command, script file) without creating
/// Editor or History, avoiding fork overhead from `tput` / terminal queries.
pub fn run_noninteractive() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();

    if args.len() >= 3 && args[1] == "-c" {
        let cmd_str = &args[2];
        let (arg0, positional) = match args.get(3) {
            Some(arg0) => (arg0.as_str(), &args[4..]),
            None => (args[0].as_str(), &args[0..0]),
        };
        return Some(run_command(cmd_str, arg0, positional));
    }

    if args.len() >= 2 && !args[1].starts_with('-') {
        return Some(run_script(Path::new(&args[1]), &args[2..]));
    }

    None // interactive mode
}

pub(crate) fn run_exit_trap(state: &mut ShellState) -> i32 {
    state.trap_runtime.explicit_exit = false;
    if let Some(program) = &state.trap_runtime.nested_program {
        state.call_stack.set_bash_command(&program.command);
    }
    let incoming_status = state.last_exit_code;
    let prior_exit_requested = builtins::EXIT_REQUESTED.swap(false, Ordering::SeqCst);
    let prior_exit_code = builtins::EXIT_CODE.load(Ordering::SeqCst);
    let prior_abort = std::mem::replace(&mut state.abort_current_program, false);
    let prior_abort_fatal = std::mem::replace(&mut state.abort_fatal, false);
    let prior_abort_to_outer_line = std::mem::replace(&mut state.abort_to_outer_line, false);
    let prior_errexit = state.errexit_status.take();
    let mut frame = state
        .trap_runtime
        .errexit_frame
        .take()
        .filter(|_| prior_errexit.is_some());
    let prior_failure_exempt = std::mem::replace(&mut state.last_failure_exempt, false);
    let mut trap_return = None;
    if let Some(cmd) = state
        .traps
        .get("EXIT")
        .filter(|_| state.trap_runtime.exit_status.is_none())
        .cloned()
    {
        state.trap_runtime.exit_status = Some(incoming_status);
        if let Ok(commands) = parser::parse_shared(&cmd) {
            // EXIT keeps BASH_COMMAND but numbers its own text from line 1.
            if let Some(context) = &mut frame {
                context.swap(state);
            }
            state.trap_runtime.running += 1;
            let offset = std::mem::take(&mut state.call_stack.line_offset);
            let prior_return = std::mem::take(&mut state.return_requested);
            let prior_value = std::mem::take(&mut state.return_value);
            executor::execute_trap_commands(&commands, state);
            if state.return_requested {
                trap_return = Some(state.return_value);
            }
            state.return_requested = prior_return;
            state.return_value = prior_value;
            state.call_stack.line_offset = offset;
            state.trap_runtime.running -= 1;
            if let Some(context) = &mut frame {
                context.swap(state);
            }
        }
    }
    let trap_requested_exit = builtins::EXIT_REQUESTED.load(Ordering::SeqCst);
    // `set -e` stopping the trap ends the shell with the failing status.
    let trap_errexit = state.errexit_status;
    let requested_status = if trap_requested_exit {
        builtins::EXIT_CODE.load(Ordering::SeqCst)
    } else if let Some(status) = trap_return.or(trap_errexit) {
        status
    } else if prior_exit_requested {
        prior_exit_code
    } else {
        incoming_status
    };
    // A terminating signal wins over the command or EXIT-trap status, including
    // when it arrived while an EXIT-trap child was in the foreground.
    let pending_status = signal::take_pending_status();
    let final_status = pending_status.unwrap_or(requested_status);
    builtins::EXIT_CODE.store(final_status, Ordering::SeqCst);
    builtins::EXIT_REQUESTED.store(
        prior_exit_requested || trap_requested_exit || pending_status.is_some(),
        Ordering::SeqCst,
    );
    state.abort_current_program = prior_abort;
    state.abort_fatal = prior_abort_fatal;
    state.abort_to_outer_line = prior_abort_to_outer_line;
    state.errexit_status = prior_errexit;
    state.last_failure_exempt = prior_failure_exempt;
    state.last_exit_code = final_status;
    final_status
}

impl Default for Shell {
    fn default() -> Self {
        Self::new()
    }
}

impl Shell {
    pub fn new() -> Self {
        let terminal_vim = config::TerminalVimIntegration::capture();
        let mut state = ShellState::new(true);
        state.increment_shlvl();
        Shell {
            state,
            history: History::new(10000),
            editor: Editor::new(),
            session_id: None,
            session_restored: false,
            load_startup_config: true,
            startup_file: None,
            terminal_vim,
            execution_seq: 0,
        }
    }

    /// Configure interactive startup-file loading.
    ///
    /// `rcfile` replaces the default `.bashrc`/`.jshrc` choice when present.
    pub fn configure_startup(&mut self, load_config: bool, rcfile: Option<PathBuf>) {
        self.load_startup_config = load_config;
        self.startup_file = rcfile;
    }

    /// Restore session state from a snapshot file.
    /// Always sets session_id so that save_session() works on exit,
    /// even if no prior snapshot exists (first launch).
    pub fn restore_session(&mut self, session_id: &str) {
        self.session_id = Some(session_id.to_string());

        match session::SessionSnapshot::load(session_id) {
            Ok(snapshot) => {
                let ctx = snapshot.environment_context.clone();
                snapshot.apply(&mut self.state);
                session::reactivate_environment(&ctx, &mut self.state);
                self.session_restored = true;
            }
            Err(error) => {
                // A missing snapshot is normal on first launch. Corrupt,
                // unsupported, or insecure snapshots need a visible diagnostic.
                let not_found = error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io_error| io_error.kind() == std::io::ErrorKind::NotFound);
                if !not_found {
                    eprintln!("jsh: session restore: {error}");
                }
            }
        }
    }

    /// Whether a session snapshot was successfully loaded (controls config skip).
    pub fn was_restored(&self) -> bool {
        self.session_restored
    }

    /// Save session state to disk.
    fn save_session(&self) {
        if let Some(ref id) = self.session_id {
            let snapshot = session::SessionSnapshot::capture(&self.state, id);
            if let Err(e) = snapshot.save() {
                eprintln!("jsh: failed to save session: {}", e);
            }
        }
    }

    pub fn run(&mut self) -> i32 {
        builtins::reset_exit_request();
        signal::reset_pending_signals();
        signal::install_shell_signals();
        // A restored session's signal traps take effect again.
        crate::traps::rearm_restored_traps(&mut self.state);

        // Check if stdin is a TTY for interactive mode
        // Use libc::isatty directly to catch deleted/invalid ptys that a
        // high-level terminal check might miss.
        let stdin_is_tty = unsafe { libc::isatty(libc::STDIN_FILENO) == 1 };

        // Update interactive mode based on stdin
        self.state.interactive = stdin_is_tty;

        if stdin_is_tty {
            // jsh draws its own prompt and never reads PS1, but every rc ever
            // written tests it — `[ -z "$PS1" ] && return` is how a startup
            // file decides it is talking to an interactive shell. Leaving it
            // unset makes jsh look non-interactive to the file it is about to
            // read, so the aliases and settings below that line never load. A
            // user's own PS1 assignment overwrites this, as it does in bash.
            if self.state.get_var("PS1").is_none() {
                self.state.set_var("PS1", "$ ");
            }
            // Only interactive shells load startup configuration. A restored
            // snapshot already contains the accumulated startup state.
            if self.load_startup_config && !self.session_restored {
                if let Some(path) = self.startup_file.as_deref() {
                    config::load_config_file(path, &mut self.state);
                } else {
                    config::load_config(&mut self.state);
                }
            }
            if builtins::EXIT_REQUESTED.load(Ordering::SeqCst) {
                self.state.last_exit_code = builtins::EXIT_CODE.load(Ordering::SeqCst);
                return self.finish_interactive();
            }
            if signal::pending_status().is_some() {
                return self.finish_interactive();
            }
            config::refresh_shell_integrations(&mut self.state);
            if builtins::EXIT_REQUESTED.load(Ordering::SeqCst) {
                self.state.last_exit_code = builtins::EXIT_CODE.load(Ordering::SeqCst);
                return self.finish_interactive();
            }
            if signal::pending_status().is_some() {
                return self.finish_interactive();
            }
            if let Some(integration) = &self.terminal_vim {
                integration.restore(&mut self.state);
            }
            init_interactive_job_control();
            // Interactive mode with editor
            self.run_interactive()
        } else {
            // Defensive fallback for legacy callers. The CLI normally calls
            // `run_stdin` directly, avoiding Editor/History construction too.
            signal::install_noninteractive_signals();
            self.run_from_stdin()
        }
    }

    fn run_interactive(&mut self) -> i32 {
        // Report session ID to the terminal emulator via OSC 7770
        if let Some(ref id) = self.session_id {
            osc::report_session_id(id);
        }

        // Initial OSC emissions so the terminal knows CWD at startup
        osc::report_cwd(&self.state.hostname);
        osc::report_cwd_iterm2();

        loop {
            // Trapped signals that arrived while the prompt was up.
            crate::traps::run_pending_traps(&mut self.state);
            if builtins::EXIT_REQUESTED.load(Ordering::SeqCst) {
                self.state.last_exit_code = builtins::EXIT_CODE.load(Ordering::SeqCst);
                break;
            }
            // Check background jobs
            self.state.jobs.check_background();
            builtins::remember_finished_jobs(&mut self.state);
            self.state
                .jobs
                .notify_done_with_notification(self.state.notification_threshold);

            // Run precmd hooks
            let precmd = self.state.hooks.precmd.clone();
            hooks::run_hooks(&precmd, &mut self.state);

            // OSC 2 — set window title to current directory
            {
                let title = prompt::get_short_cwd(&self.state);
                osc::set_title(&format!("jsh: {}", title));
            }

            // Probe Git once per prompt. Both prompt rendering and smart suggestions
            // consume this cache, so commands such as `git commit` do not trigger a
            // second Git lookup while the next prompt is being drawn.
            let git = prompt::probe_git_context();
            self.state.cached_git_branch = git.branch;
            self.state.cached_git_remote = git.remote;
            // The branch list matters only where a branch resolved; outside a
            // repository this skips spawning a second Git that would fail.
            self.state.cached_git_branches = if self.state.cached_git_branch.is_some() {
                prompt::probe_git_branches()
            } else {
                Vec::new()
            };
            self.state.cached_git_has_staged = git.has_staged;
            self.state.cached_git_has_unstaged = git.has_unstaged;
            self.state.cached_git_has_conflicts = git.has_conflicts;
            self.state.cached_git_ahead = git.ahead;
            self.state.cached_git_behind = git.behind;

            match self.editor.read_line(&mut self.state, &mut self.history) {
                Ok(Some(line)) => {
                    let line = line.trim().to_string();
                    if line.is_empty() {
                        continue;
                    }

                    // History expansion
                    let line = match self.history.expand(&line) {
                        Ok(expanded) => {
                            if expanded != line {
                                eprintln!("{}", expanded);
                            }
                            expanded
                        }
                        Err(message) => {
                            eprintln!("jsh: !: {message}");
                            continue;
                        }
                    };

                    self.history.add_with_cwd(
                        &line,
                        std::env::current_dir()
                            .ok()
                            .as_ref()
                            .map(|p| p.to_string_lossy().as_ref().to_string())
                            .as_deref(),
                    );
                    self.state.last_command = Some(line.clone());

                    // Run preexec hooks
                    let preexec = self.state.hooks.preexec.clone();
                    hooks::run_hooks(&preexec, &mut self.state);

                    // OSC 2 — set window title to the running command
                    osc::set_title(&line);

                    // Assign every accepted interactive command a stable ID shared by
                    // OSC metadata, the execution journal, and AI error context.
                    self.execution_seq = self.execution_seq.wrapping_add(1);
                    if self.execution_seq == 0 {
                        self.execution_seq = 1;
                    }
                    let execution_id =
                        execution::execution_id(self.session_id.as_deref(), self.execution_seq);
                    // Cwd metadata is an identity, not display text. An
                    // unrepresentable path must omit correlation rather than
                    // replacing bytes with U+FFFD and naming another path.
                    let cwd_before = std::env::current_dir()
                        .ok()
                        .and_then(|path| path.into_os_string().into_string().ok())
                        .unwrap_or_default();
                    let started_at_ms = execution::unix_time_ms();
                    let journal = execution::ExecutionJournal::configured();
                    let journal_lifecycle = match journal.as_ref() {
                        Some(journal) => match journal.record_start_reconciled(
                            &execution_id,
                            self.session_id.as_deref(),
                            self.execution_seq,
                            &line,
                            &cwd_before,
                            started_at_ms,
                        ) {
                            Ok(lifecycle) => Some(lifecycle),
                            Err(error) => {
                                // Do not print the command: this warning can
                                // share a terminal with sensitive input.
                                eprintln!("{}", execution_journal_warning("Start", &error));
                                None
                            }
                        },
                        None => None,
                    };

                    // OSC 133;C — command output start
                    osc::command_output_start(
                        &execution_id,
                        self.session_id.as_deref(),
                        self.execution_seq,
                        started_at_ms,
                        &line,
                        &cwd_before,
                    );

                    // Parse and execute
                    let cmd_start = std::time::Instant::now();
                    match parser::parse_shared(&line) {
                        Ok(commands) => {
                            if let Some(path) =
                                crate::desktop_open::path_to_open(&line, &commands, &mut self.state)
                            {
                                self.state.last_exit_code =
                                    crate::desktop_open::open(&path, &self.state);
                            } else {
                                executor::execute_program(&commands, &mut self.state);
                            }
                        }
                        Err(e) => {
                            eprintln!("jsh: {}", e);
                            self.state.last_exit_code = 2;
                        }
                    }
                    let command_duration = cmd_start.elapsed();
                    self.state.last_command_duration = Some(command_duration);
                    let duration_ms = command_duration.as_millis().min(u128::from(u64::MAX)) as u64;

                    // Files, variables, Git state, PATH and CWD may all have
                    // changed. Never carry dynamic Tab results across commands.
                    crate::completer::clear_cache();

                    // Capture error info for AI fix suggestions
                    if self.state.last_exit_code != 0 {
                        self.editor.last_error_info = Some((
                            line.clone(),
                            format!("exit code {}", self.state.last_exit_code),
                            self.state.last_exit_code,
                        ));
                        self.editor.last_error_execution_id = Some(execution_id.clone());
                    } else {
                        self.editor.last_error_info = None;
                        self.editor.last_error_execution_id = None;
                    }

                    let cwd_after = std::env::current_dir()
                        .ok()
                        .and_then(|path| path.into_os_string().into_string().ok())
                        .unwrap_or_default();
                    let ended_at_ms = execution::unix_time_ms();

                    // OSC 133;D must reach the terminal before the journal finish
                    // event is appended, so the terminal can close and capture the
                    // rendered output range associated with this execution ID.
                    osc::command_finished(
                        self.state.last_exit_code,
                        &execution_id,
                        duration_ms,
                        &cwd_after,
                    );
                    if let (Some(journal), Some(lifecycle)) =
                        (journal.as_ref(), journal_lifecycle.as_ref())
                    {
                        if let Err(error) = journal.record_finish_reconciled(
                            lifecycle,
                            self.state.last_exit_code,
                            duration_ms,
                            &cwd_after,
                            ended_at_ms,
                        ) {
                            // The lower layer may describe journal contents;
                            // expose only the stable error category.
                            eprintln!("{}", execution_journal_warning("Finish", &error));
                        }
                    }

                    // Check if `exit` builtin was called
                    if builtins::EXIT_REQUESTED.load(Ordering::SeqCst) {
                        self.state.last_exit_code = builtins::EXIT_CODE.load(Ordering::SeqCst);
                        break;
                    }
                }
                Ok(None) => {
                    break;
                }
                Err(e) => {
                    // A read_line error usually means the terminal/pty was torn down
                    // (e.g. EIO once the master is closed). Don't use eprintln! here:
                    // writing to a dead stderr fails and eprintln! would panic, which
                    // would skip the session/history save below. Report best-effort.
                    let _ = writeln!(io::stderr(), "jsh: editor error: {}", e);
                    break;
                }
            }
        }

        self.finish_interactive()
    }

    fn finish_interactive(&mut self) -> i32 {
        let mut final_status = run_exit_trap(&mut self.state);
        self.save_session();
        self.history.save();
        // What was completed this session ranks the next one's lists.
        if let Ok(mut accepted) = crate::accepted::get_accepted_db().lock() {
            accepted.save();
        }

        // Opportunistically clean up stale session files (older than 7 days)
        session::cleanup_stale_sessions(std::time::Duration::from_secs(7 * 24 * 3600));
        if let Some(signal_status) = signal::take_pending_status() {
            final_status = signal_status;
            self.state.last_exit_code = signal_status;
            builtins::EXIT_CODE.store(signal_status, Ordering::SeqCst);
            builtins::EXIT_REQUESTED.store(true, Ordering::SeqCst);
        }
        final_status
    }

    fn run_from_stdin(&mut self) -> i32 {
        // Non-interactive stdin commonly contains shell scripts and hook payloads
        // with multi-line function definitions. Parse the whole buffer at once.
        let mut buf = [0; SHORT_PROGRAM];
        let script = match Source::Stdin.read(&mut buf) {
            Ok(script) => script,
            Err(ProgramReadError::Signaled(status)) => {
                self.state.last_exit_code = status;
                return run_exit_trap(&mut self.state);
            }
            Err(ProgramReadError::Io(error)) => {
                eprintln!("jsh: stdin: {}", error);
                self.state.last_exit_code = 1;
                return run_exit_trap(&mut self.state);
            }
        };

        if script.trim().is_empty() {
            return run_exit_trap(&mut self.state);
        }

        let preexec = self.state.hooks.preexec.clone();
        hooks::run_hooks(&preexec, &mut self.state);

        let cmd_start = std::time::Instant::now();
        execute_text(&script, &mut self.state);
        self.state.last_command_duration = Some(cmd_start.elapsed());

        run_exit_trap(&mut self.state)
    }
}

fn init_interactive_job_control() {
    let shell_pid = getpid();

    // Interactive shells need their own process group before handing the
    // terminal to child jobs and reclaiming it later.
    setpgid(shell_pid, shell_pid).ok();

    let shell_pgid = getpgrp();
    tcsetpgrp(std::io::stdin(), shell_pgid).ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn simple_builtin<'a>(
        text: &'a str,
        arg0: &str,
        positional: &[String],
    ) -> Option<SimpleBuiltin<'a>> {
        literal_builtin(
            command_body(text)?,
            arg0,
            positional,
            executor::StartupEnv::default(),
        )
    }

    #[test]
    fn joined_parameters_are_one_quoted_field_without_typed_paths() {
        let args = [String::from("a b"), String::new()];
        let result = simple_builtin(r#"echo "$0:$1/$2-$#" "$1$2""#, "test", &args).unwrap();
        assert_eq!(result.args, ["test:a b/-2", "a b"]);
        for source in [
            r#"echo "$1.field""#,
            r#"echo "$1[0]""#,
            r#"echo "$1:$2.foo""#,
            r#"echo "$1:$3""#,
            r#"echo "$1:\$2""#,
            r#"echo "$1:$@""#,
            r#"echo "$1:$(echo hi)""#,
            r#"echo "$1:${2:-fallback}""#,
            r#"echo "$1:$((1+3))""#,
            r#"echo "$1:$1:$1:$1:$1:$1:$1:$1:$1""#,
        ] {
            assert!(
                simple_builtin(source, "test", &args).is_none(),
                "{source:?}"
            );
        }
    }

    #[test]
    fn standalone_literals_require_a_complete_command() {
        let command = simple_builtin(
            "#!/usr/bin/env jsh\nprintf '<%s>\\n' 'first item' ''\n",
            "",
            &[],
        )
        .unwrap();
        assert_eq!(command.args, ["<%s>\\n", "first item", ""]);
        let command = simple_builtin("  echo\t\"雪 ❄\" 'x$y' hello;", "", &[]).unwrap();
        assert_eq!(command.args, ["雪 ❄", "x$y", "hello"]);
        for source in [
            "#!jsh\necho 'ok'\nfalse\n",
            "echo 'x'foo",
            "echo 'x'&",
            "echo ''>log",
            "echo \"$PWD\"",
            "echo \"x\\\"\"",
            "echo \"`true`\"",
            "echo $(true)",
            "true '*'\n;",
            "printf -v x hello",
            "printf '%s%n' text n",
            "echo 'broken",
            "true;;",
            "echo 'abc'&&false",
            "echo 'x'\\\n",
        ] {
            assert!(simple_builtin(source, "", &[]).is_none(), "{source:?}");
        }
    }

    #[test]
    fn short_programs_allow_one_silent_strict_header() {
        for prefix in [
            "set -eu; ",
            "set\t-uo pipefail\n",
            "#!jsh\nset -euo pipefail\n# header\n",
            "set -e -o pipefail -u; # ready\n",
        ] {
            let source = format!("{prefix}printf '%s' \"$1\";\n");
            let builtin = simple_builtin(&source, "test", &["a b".into()]).unwrap();
            assert_eq!(builtin.args, ["%s", "a b"]);
        }
        for source in [
            "set; echo x",
            "set -e -o; echo x",
            "set -e -x; echo x",
            "set -eo pipefail extra; echo x",
            "set -u; set -e; echo x",
            "set -e;; echo x",
            "set -e && echo x",
            "set -e >log; echo x",
            "set -e; echo x; date",
            "set -u; echo \"$9\"",
            "set -eu; printf '%n' x",
        ] {
            assert!(simple_builtin(source, "", &[]).is_none(), "{source:?}");
        }
    }

    #[test]
    fn standalone_comments_must_end_before_another_command() {
        let command = simple_builtin(
            "#!/bin/jsh\n  # usage\n\n\t# notes\nprintf '%s' '#data' # trailing \n",
            "",
            &[],
        )
        .unwrap();
        assert_eq!(command.args, ["%s", "#data"]);
        assert_eq!(
            simple_builtin("echo '(x)' # comment", "", &[])
                .unwrap()
                .args,
            ["(x)"]
        );
        for source in [
            "echo x # trailing\nfalse",
            "echo x#data",
            "# header\necho x; false",
            "echo x # suffix\n;",
            "# header\ntrue # suffix\n> file",
        ] {
            assert!(simple_builtin(source, "", &[]).is_none(), "{source:?}");
        }
    }

    #[test]
    fn simple_printf_preserves_only_literal_format_escapes() {
        let command = simple_builtin(
            "#!/usr/bin/env jsh\n \n\tprintf \"<%s>\\n\\t\\x41\" \"$@\";\n",
            "",
            &[],
        )
        .unwrap();
        assert_eq!(command.args, [r"<%s>\n\t\x41"]);
        assert!(command.append_positionals);
        for text in [
            r#"printf "%s\\n" x"#,
            r#"printf "bad\" x"#,
            r#"printf "say \"hi\"\n""#,
            r#"printf "\$1\n""#,
            r#"printf "$1\n""#,
            r#"printf "\n$(echo hello)""#,
            "printf \"\\n`echo x`\"",
            "printf \"a\\\nb\"",
            "printf \"a\nb\"",
            r#"printf "%n\n" name"#,
            r#"printf "%s" "\n""#,
            r#"echo "\n""#,
        ] {
            assert!(simple_builtin(text, "", &[]).is_none(), "{text:?}");
        }
    }

    #[test]
    fn simple_command_accepts_only_complete_quoted_positionals() {
        let argv = ["first one".to_owned(), String::new()];
        let command = simple_builtin(
            "printf '%s' \"$0\" \"$#\" \"$1\" \"$2\" \"$@\"; \n\n",
            "file",
            &argv,
        )
        .unwrap();
        assert_eq!(command.args, ["%s", "file", "2", "first one", ""]);
        assert!(command.append_positionals);
        for text in [
            r#"echo "$10""#,
            r#"echo "$3""#,
            r#"echo "$1b""#,
            r#"echo "$2"b"#,
            r#"echo "$@" "$1""#,
            r#"echo $@"#,
            r#"printf "$1" "$@" > out"#,
            "true\n; \n",
            "true;;\n",
            "true; ;\n",
        ] {
            assert!(simple_builtin(text, "file", &argv).is_none(), "{text:?}");
        }
    }

    #[test]
    fn a_single_use_program_does_not_populate_the_interactive_parse_cache() {
        let mut state = ShellState::new(false);
        parser::cache_clear();
        assert_eq!(execute_text("true", &mut state), 0);
        assert_eq!(parser::cache_stats().unwrap().entries, 0);
    }

    /// Bash searches `$PATH` for a bare script name and reports the file it
    /// actually opened as `${BASH_SOURCE[0]}`; a name with a slash, or one that
    /// exists in the cwd, is never searched for.
    #[test]
    fn script_path_is_searched_in_path_only_for_a_bare_name() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).expect("mkdir bin");
        std::fs::write(bin.join("onpath.sh"), "true\n").expect("write script");

        let search = || Some(bin.to_str().unwrap().to_owned());
        assert_eq!(
            resolve_script_in(Path::new("onpath.sh"), search),
            bin.join("onpath.sh")
        );
        // A slash or an existing file in the cwd must avoid even reading PATH.
        let local = Path::new("Cargo.toml");
        assert!(local.is_file());
        for direct in [Path::new("./onpath.sh"), local] {
            assert_eq!(
                resolve_script_in(direct, || panic!("unexpected PATH lookup for {direct:?}"))
                    .as_ref(),
                direct
            );
        }
        // A name found nowhere is returned unchanged so the diagnostic can still
        // quote what the user typed.
        assert_eq!(
            resolve_script_in(Path::new("missing.sh"), search),
            PathBuf::from("missing.sh")
        );
        assert_eq!(
            resolve_script_in(Path::new("onpath.sh"), || None),
            PathBuf::from("onpath.sh")
        );
    }

    #[test]
    fn short_and_long_programs_require_eof_and_validate_all_bytes() {
        for len in [
            0,
            1,
            SHORT_PROGRAM - 1,
            SHORT_PROGRAM,
            SHORT_PROGRAM + 1,
            8192,
            16385,
        ] {
            let data = "x".repeat(len);
            let mut buf = [0; SHORT_PROGRAM];
            let Ok(script) = read_program(data.as_bytes(), &mut buf, len) else {
                panic!("valid {len}-byte program rejected");
            };
            assert_eq!(script, data);
            assert_eq!(matches!(script, Cow::Borrowed(_)), len < SHORT_PROGRAM);
            if len > 0 {
                assert!(matches!(
                    read_program(data.as_bytes(), &mut buf, len - 1),
                    Err(ProgramReadError::Io(_))
                ));
            }
        }
        let prefix = vec![b'x'; SHORT_PROGRAM - 1];
        let mut buf = [0; SHORT_PROGRAM];
        let split = prefix.as_slice().chain("中".as_bytes());
        let Ok(code) = read_program(split, &mut buf, 1024) else {
            panic!("split codepoint");
        };
        assert!(code.ends_with('中'));
        for size in [1, SHORT_PROGRAM - 1, SHORT_PROGRAM + 1] {
            let mut broken = vec![b'x'; size];
            broken.push(0xff);
            assert!(matches!(
                read_program(&broken[..], &mut buf, 1024),
                Err(ProgramReadError::Io(_))
            ));
        }
    }

    #[test]
    fn complete_program_reads_are_bounded_before_parsing() {
        let error = read_program(&b"12345"[..], &mut [0; SHORT_PROGRAM], 4).unwrap_err();
        assert!(matches!(error, ProgramReadError::Io(_)));
    }

    #[test]
    fn execution_journal_warning_never_includes_error_payload_or_command_text() {
        let error = io::Error::other("secret command embedded by a lower layer");
        let start_warning = execution_journal_warning("Start", &error);
        let finish_warning = execution_journal_warning("Finish", &error);

        for warning in [start_warning, finish_warning] {
            assert!(warning.contains("execution journal"));
            assert!(warning.contains("was not confirmed"));
            assert!(warning.contains("Other"));
            assert!(!warning.contains("secret command"));
            assert!(!warning.contains("lower layer"));
        }
    }
}
