/// Built-in shell commands.
use crate::environment::ShellState;
use crate::parser;
use crate::pipeline_data::{ValuePipeOutput, ValuePipeStage};
use crate::stream::RecordReadError;
use std::env;
use std::io::IsTerminal;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

mod compgen;
pub(crate) use compgen::builtin_action_names;
mod conditional;
pub(crate) use conditional::run_words as run_conditional;
mod getopts;
mod limits;
mod mapfile;
mod signals;

/// Per-shell state owned by individual builtins.
pub struct BuiltinState {
    getopts: getopts::GetoptsState,
    /// Builtins turned off with `enable -n`. A disabled name resolves like any
    /// other command name (function, then `PATH`).
    disabled: std::collections::BTreeSet<String>,
    /// The `hash` table: command name to (path, lookups), in insertion order.
    hashed: indexmap::IndexMap<String, (String, u32)>,
    /// Statuses of background children `wait` has reaped, oldest first.
    reaped: std::collections::VecDeque<(i32, i32)>,
    /// When the shell started; `printf '%(...)T' -2` formats it.
    pub(crate) start_time: std::time::SystemTime,
    /// Only inspect argv for non-UTF-8 data after a byte-valued assignment.
    pub(crate) has_byte_scalars: bool,
}

impl BuiltinState {
    /// An explicit reset must restart getopts even if OPTIND's text did not change.
    pub(crate) fn optind_assigned(&mut self, value: &str) {
        self.getopts.optind_assigned(value);
    }
}

impl Default for BuiltinState {
    fn default() -> Self {
        Self::at_start(std::time::SystemTime::now())
    }
}

impl BuiltinState {
    pub(crate) fn at_start(start_time: std::time::SystemTime) -> Self {
        Self {
            getopts: Default::default(),
            disabled: Default::default(),
            hashed: Default::default(),
            reaped: Default::default(),
            start_time,
            has_byte_scalars: false,
        }
    }
}

/// An OS error's message without the ` (os error N)` suffix std appends,
/// so diagnostics read like bash's (`Bad file descriptor`).
fn os_error_text(error: &std::io::Error) -> String {
    let text = error.to_string();
    match text.find(" (os error") {
        Some(end) => text[..end].to_string(),
        None => text,
    }
}

/// Set by the `exit` builtin so the main loop can exit gracefully
/// (allowing session save, history save, EXIT trap to run).
pub static EXIT_REQUESTED: AtomicBool = AtomicBool::new(false);
pub static EXIT_CODE: AtomicI32 = AtomicI32::new(0);

pub fn reset_exit_request() {
    EXIT_CODE.store(0, Ordering::SeqCst);
    EXIT_REQUESTED.store(false, Ordering::SeqCst);
}

// Keep ordinary dispatch independent of the help and completion indexes.
// Both views of the classic router come from the same list.
macro_rules! classic_names {
    ($($name:literal),+ $(,)?) => {
        /// Low-level classic routes. Discover commands through [`crate::command_catalog`].
        pub const BUILTIN_NAMES: &[&str] = &[$($name),+];

        pub(crate) fn is_classic_builtin(name: &str) -> bool {
            matches!(name, $($name)|+)
        }
    };
}

classic_names! {
    "agent",
    "cd",
    "exit",
    "export",
    "unset",
    "echo",
    "printf",
    "pwd",
    "alias",
    "unalias",
    "type",
    "source",
    ".",
    "eval",
    "read",
    ":",
    "true",
    "false",
    "test",
    "[",
    "return",
    "caller",
    "break",
    "continue",
    "shift",
    "let",
    "set",
    "local",
    "jobs",
    "fg",
    "bg",
    "wait",
    "history",
    "context",
    "help",
    "pushd",
    "popd",
    "dirs",
    "trap",
    "command",
    "builtin",
    "hash",
    "[[",
    "declare",
    "typeset",
    "readonly",
    "z",
    "hook",
    "complete",
    "compgen",
    "disown",
    "shopt",
    "from-json",
    "to-json",
    "to-table",
    "where",
    "sort-by",
    "select",
    "bookmark",
    "workflow",
    "wf",
    "from-csv",
    "group-by",
    "unique",
    "count",
    "math",
    "exec",
    "getopts",
    "mapfile",
    "readarray",
    "umask",
    "ulimit",
    "times",
    "kill",
    "enable",
    // Stream processing commands
    "sum",
    "avg",
    "min",
    "max",
    "lines",
    "stats",
    "trim",
    "reverse",
    "upper",
    "lower",
    // Debug commands
    "debug-completion",
    "debug-trace",
    "debug-timing",
    "debug-profile",
    // Data processing commands
    "filter",
    "map",
    "dedupe",
    "shuffle",
    "uniq",
}

#[cfg(feature = "ai")]
fn builtin_agent(args: &[String], state: &mut ShellState) -> i32 {
    crate::agent::builtin_agent(args, state)
}

#[cfg(not(feature = "ai"))]
fn builtin_agent(_args: &[String], _state: &mut ShellState) -> i32 {
    eprintln!("agent: AI feature not enabled. Rebuild with --features ai");
    1
}

pub fn is_builtin(name: &str) -> bool {
    crate::command_catalog::is_builtin(name)
}

/// A builtin that `enable -n` has not turned off: what command lookup runs.
pub fn is_enabled_builtin(name: &str, state: &ShellState) -> bool {
    is_builtin(name) && !state.builtin_state.disabled.contains(name)
}

pub fn run_builtin(name: &str, args: &[String], state: &mut ShellState) -> i32 {
    run_builtin_in_pipeline(
        name,
        args,
        state,
        ValuePipeStage::default(),
        &crate::expand::EMPTY_BYTE_ARGS,
    )
}

pub(crate) fn runs_value_adapter(name: &str) -> bool {
    // The classic help dispatcher handles both help modes by itself.
    name != "help" && crate::value_builtins::is_value_aware_in_pipeline(name)
}

struct CommandOptions<'a> {
    describe: Option<char>,
    default_path: bool,
    operands: &'a [String],
}

fn command_options(mut operands: &[String]) -> Result<CommandOptions<'_>, &str> {
    let mut describe = None;
    let mut default_path = false;
    while let Some(first) = operands.first() {
        let Some(flags) = first.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            break;
        };
        operands = &operands[1..];
        if flags == "-" {
            break;
        }
        for flag in flags.chars() {
            match flag {
                'p' => default_path = true,
                'v' | 'V' => describe = Some(flag),
                _ => return Err(first),
            }
        }
    }
    Ok(CommandOptions {
        describe,
        default_path,
        operands,
    })
}

/// A plain `command external ...` can use the executor's existing child
/// directly. Keep description modes, builtins and PATH-dependent shadows
/// in the builtin dispatcher, which sees the final command environment.
pub(crate) fn external_command<'a>(
    mut args: &'a [String],
    state: &ShellState,
) -> Option<(&'a [String], bool)> {
    loop {
        let options = command_options(args).ok()?;
        if options.describe.is_some() {
            return None;
        }
        let (target, rest) = options.operands.split_first()?;
        if !is_enabled_builtin(target, state) {
            let default_path = options.default_path && !target.contains('/');
            return Some((options.operands, default_path));
        }
        if target != "command" {
            return None;
        }
        args = rest;
    }
}

/// Whether an already-selected builtin will enter the value adapter if its
/// setup succeeds. Used to mark redirected producers before opening files.
pub(crate) fn resolves_value_adapter<'a>(
    name: &'a str,
    args: &'a [String],
    state: &ShellState,
) -> bool {
    resolved_value_adapter(name, args, state, false).is_some()
}

pub(crate) fn resolved_value_adapter<'a>(
    name: &'a str,
    args: &'a [String],
    state: &ShellState,
    path_may_change: bool,
) -> Option<(&'a str, &'a [String])> {
    match predict_value_adapter(name, args, state, path_may_change) {
        AdapterPrediction::Value(name, args) => Some((name, args)),
        _ => None,
    }
}

pub(crate) enum AdapterPrediction<'a> {
    Bytes,
    Unresolved,
    Value(&'a str, &'a [String]),
}

pub(crate) fn predict_value_adapter<'a>(
    mut name: &'a str,
    mut args: &'a [String],
    state: &ShellState,
    path_may_change: bool,
) -> AdapterPrediction<'a> {
    loop {
        let command = match name {
            "command" => {
                let Ok(options) = command_options(args) else {
                    return AdapterPrediction::Bytes;
                };
                if options.describe.is_some() {
                    return AdapterPrediction::Bytes;
                }
                args = options.operands;
                Some(options.default_path)
            }
            "builtin" => None,
            _ if runs_value_adapter(name) => return AdapterPrediction::Value(name, args),
            _ => return AdapterPrediction::Bytes,
        };

        let Some((target, tail)) = args.split_first() else {
            return AdapterPrediction::Bytes;
        };
        if target == crate::shadowing::UNEXPANDED {
            return AdapterPrediction::Unresolved;
        }
        if !is_enabled_builtin(target, state) {
            return AdapterPrediction::Bytes;
        }
        if let Some(default_path) = command {
            if !default_path && path_may_change && crate::shadowing::get(target).is_some() {
                return AdapterPrediction::Unresolved;
            }
            if command_system_program(target, default_path).is_some() {
                return AdapterPrediction::Bytes;
            }
        }
        name = target;
        args = tail;
    }
}

pub(crate) fn default_program(name: &str) -> Option<String> {
    executable_paths(name, Some(&default_command_path())).next()
}

fn command_system_program(name: &str, default_path: bool) -> Option<String> {
    if default_path {
        crate::shadowing::get(name)?;
        default_program(name)
    } else {
        crate::shadowing::system_program(name)
    }
}

pub(crate) fn run_builtin_in_pipeline(
    name: &str,
    args: &[String],
    state: &mut ShellState,
    stage: ValuePipeStage<'_>,
    raw: &crate::expand::ByteArgs,
) -> i32 {
    match name {
        "agent" => builtin_agent(args, state),
        "cd" => builtin_cd(args, state),
        "exit" => builtin_exit(args, state),
        "export" => builtin_export(args, state),
        "unset" => builtin_unset(args, state),
        "echo" => builtin_echo(args, raw, Some(state)),
        "printf" => builtin_printf(args, state, raw),
        "pwd" => builtin_pwd(args, state),
        "alias" => builtin_alias(args, state),
        "unalias" => builtin_unalias(args, state),
        "type" => builtin_type(args, state),
        "source" | "." => builtin_source(name, args, state),
        "eval" => builtin_eval(args, state),
        "read" => builtin_read(args, state),
        ":" => 0,
        "true" => 0,
        "false" => 1,
        "test" | "[" => builtin_test(name, args, state),
        "set" => builtin_set(args, state),
        "local" => crate::var_builtins::local(args, state),
        "return" => builtin_return(args, state),
        "caller" => crate::callstack::builtin_caller(args, state),
        "break" => builtin_loop_control("break", args, state),
        "continue" => builtin_loop_control("continue", args, state),
        "shift" => builtin_shift(args, state),
        "let" => builtin_let(args, state),
        "exec" => builtin_exec(args, state, raw),
        "help" => builtin_help(args, state),
        "history" => builtin_history(args),
        "context" => crate::execution_context::run_args(args),
        "pushd" => builtin_pushd(args, state),
        "popd" => builtin_popd(args, state),
        "dirs" => builtin_dirs(args, state),
        "trap" => crate::traps::builtin_trap(args, state),
        "jobs" => {
            state.jobs.check_background();
            let mut print_pids = false;
            let mut running_only = false;
            let mut stopped_only = false;
            let mut args = args;
            while let Some(flag) = args.first().map(String::as_str) {
                if !flag.starts_with('-') || flag == "-" || flag == "--" {
                    break;
                }
                // Bash accepts clustered shorts (`-ps`, `-pr`) as well as
                // separate flags (`-p -s`). Reject unknown letters fail-closed.
                let mut ok = true;
                for ch in flag.chars().skip(1) {
                    match ch {
                        'p' => print_pids = true,
                        'r' => running_only = true,
                        's' => stopped_only = true,
                        _ => {
                            ok = false;
                            break;
                        }
                    }
                }
                if !ok || flag.len() < 2 {
                    break;
                }
                args = &args[1..];
            }
            if running_only && stopped_only {
                eprintln!("jsh: jobs: -r and -s are mutually exclusive");
                return 2;
            }
            if !args.is_empty() {
                eprintln!("jsh: jobs: too many arguments");
                return 2;
            }
            if print_pids && running_only {
                state.jobs.print_running_job_pids();
            } else if print_pids && stopped_only {
                state.jobs.print_stopped_job_pids();
            } else if print_pids {
                state.jobs.print_job_pids();
            } else if running_only {
                state.jobs.print_jobs_filtered(true, false);
            } else if stopped_only {
                state.jobs.print_jobs_filtered(false, true);
            } else {
                state.jobs.print_jobs();
            }
            0
        }
        "fg" => match args.first() {
            Some(spec) => match state.jobs.resolve_spec(spec) {
                Some(id) => state.jobs.continue_fg_on_terminal(id, state.interactive),
                None => {
                    eprintln!("jsh: fg: {}: no such job", spec);
                    1
                }
            },
            None => match state.jobs.resolve_spec("%+") {
                Some(id) => state.jobs.continue_fg_on_terminal(id, state.interactive),
                None => {
                    eprintln!("jsh: fg: no current job");
                    1
                }
            },
        },
        "bg" => {
            state.jobs.check_background();
            let id = if let Some(spec) = args.first() {
                let Some(id) = state.jobs.resolve_spec(spec) else {
                    eprintln!("jsh: bg: {spec}: no such job");
                    return 1;
                };
                id
            } else {
                let Some(job) = state.jobs.get_last_stopped() else {
                    eprintln!("jsh: bg: no current job");
                    return 1;
                };
                job.id
            };
            let status = state.jobs.continue_bg(id);
            if status == 0 {
                state.last_bg_pid = state
                    .jobs
                    .get_by_id(id)
                    .map(|job| job.last_pid().as_raw() as u32);
            }
            status
        }
        "[[" => conditional::run_args(args, state),
        "command" => {
            let CommandOptions {
                describe,
                default_path,
                operands: args,
            } = match command_options(args) {
                Ok(options) => options,
                Err(first) => {
                    eprintln!("jsh: command: {first}: invalid option");
                    eprintln!("command: usage: command [-pVv] command [arg ...]");
                    return 2;
                }
            };
            if let Some(mode) = describe {
                return command_describe(args, mode == 'V', default_path, state);
            }
            if args.is_empty() {
                return 0;
            }
            let cmd_name = &args[0];
            // `command sort` is how a user asks for the system program that a
            // structured builtin shadows; genuine shell builtins stay builtins.
            let program = command_system_program(cmd_name, default_path);
            if is_enabled_builtin(cmd_name, state) && program.is_none() {
                return run_builtin_in_pipeline(cmd_name, &args[1..], state, stage, raw);
            }
            // A prefix assignment can change PATH after early pipeline
            // preparation classified `command NAME` as a builtin.
            stage.byte_output();
            stage.discard_files();
            if default_path && !cmd_name.contains('/') {
                match program.or_else(|| default_program(cmd_name)) {
                    Some(program) => {
                        let mut argv = args.to_vec();
                        argv[0] = program;
                        crate::executor::spawn_external(&argv, state)
                    }
                    None => {
                        eprintln!("jsh: {cmd_name}: command not found");
                        127
                    }
                }
            } else {
                // Hand the already-expanded argv straight to exec. Re-joining
                // and re-parsing it would destroy any argument holding
                // whitespace, quotes or newlines.
                crate::executor::spawn_external(args, state)
            }
        }
        "builtin" => {
            if args.is_empty() {
                return 0;
            }
            let cmd_name = &args[0];
            if is_enabled_builtin(cmd_name, state) {
                run_builtin_in_pipeline(cmd_name, &args[1..], state, stage, raw)
            } else {
                eprintln!("jsh: builtin: {}: not a shell builtin", cmd_name);
                1
            }
        }
        "hash" => builtin_hash(args, state),
        "getopts" => getopts::builtin_getopts(args, state),
        "mapfile" | "readarray" => mapfile::builtin_mapfile(name, args, state),
        "umask" => limits::builtin_umask(args, state),
        "ulimit" => limits::builtin_ulimit(args, state),
        "times" => limits::builtin_times(args, state),
        "kill" => signals::builtin_kill(args, state),
        "enable" => builtin_enable(args, state),
        // New builtins
        "declare" | "typeset" => builtin_declare(args, state),
        "readonly" => crate::var_builtins::readonly(args, state),
        "z" => builtin_z(args, state),
        "hook" => builtin_hook(args, state),
        "complete" => builtin_complete(args, state),
        "compgen" => compgen::run(args, state),
        "disown" => builtin_disown(args, state),
        "wait" => builtin_wait(args, state),
        "shopt" => builtin_shopt(args, state),
        // Value-aware builtins: routed through the unified adapter at the
        // catch-all arm so single-stage AND mixed-pipeline use the same code.
        // Listed in BUILTIN_NAMES + VALUE_BUILTINS; falls through to `_`.
        "bookmark" => builtin_bookmark(args, state),
        "workflow" | "wf" => builtin_workflow(args, state),
        // Stream processing commands
        "sum" => crate::stream::builtin_sum(args),
        "avg" => crate::stream::builtin_avg(args),
        "min" => crate::stream::builtin_min(args),
        "max" => crate::stream::builtin_max(args),
        // `lines` is value-aware (Phase 6b); falls through to `_` adapter.
        "stats" => crate::stream::builtin_stats(args),
        "trim" => crate::stream::builtin_trim(args),
        // `reverse` is value-aware (Phase 5a); fall through to adapter.
        "upper" => crate::stream::upper(args, stage.disposable_stdin_pipe()),
        "lower" => crate::stream::lower(args, stage.disposable_stdin_pipe()),
        // Debug commands
        "debug-completion" => crate::debug::builtin_debug_completion(args, state),
        "debug-trace" => crate::debug::builtin_debug_trace(args),
        "debug-timing" => crate::debug::builtin_debug_timing(args),
        "debug-profile" => crate::debug::builtin_debug_profile(args),
        // Data processing commands
        "filter" => crate::data::filter(args, stage.disposable_stdin_pipe()),
        "map" => crate::data::map(args, stage.disposable_stdin_pipe()),
        // `group-by` and `select` are value-aware in Phase 5a ; fall through.
        "uniq" => crate::data::uniq(args, stage.disposable_stdin_pipe()),
        // `shuffle` is value-aware (Phase 10c) ; fall through to adapter.
        "dedupe" => crate::data::dedupe(stage.disposable_stdin_pipe()),
        _ => {
            // File descriptors carry public bytes. Adjacent value adapters
            // in a forked pipeline can also pass a private typed payload.
            if let Some(vfn) = crate::value_builtins::value_builtin(name) {
                stage.expect_output();
                stage.publish_output_origin(crate::shadowing::adapter_output_origin(name, args));
                return run_value_builtin_in_fork(name, vfn, args, state, stage);
            }
            eprintln!("jsh: {}: builtin not yet implemented", name);
            1
        }
    }
}

fn run_value_builtin_in_fork(
    name: &str,
    vfn: crate::value_builtins::ValueBuiltin,
    args: &[String],
    state: &mut ShellState,
    stage: ValuePipeStage<'_>,
) -> i32 {
    use crate::pipeline_data::{PipelineData, MAX_VALUE_PIPE_INPUT_BYTES};
    crate::pipeline_data::clear_stream_failure();
    if name == "range" {
        let demand = stage.prefix_demand();
        if demand.is_none_or(|demand| demand.transforms.is_empty()) {
            return run_forked_range(args, stage, demand.map(|demand| demand.count));
        }
    }
    let skip_stdin = crate::value_builtins::ignores_input_with_args(name, args);
    let output = if !skip_stdin
        && stage.reads_raw_prefix()
        && crate::value_builtins::streams_stdin(name, args)
    {
        crate::value_builtins::stream_from_stdin(name, args, true)
    } else {
        // A source such as `range` must leave the shell's stdin to whatever
        // reads it next (see value_builtins::ignores_input).
        let input = if !skip_stdin && !std::io::stdin().is_terminal() {
            let row_limit = crate::value_builtins::input_row_limit(name, args).map(|count| {
                if matches!(name, "zip" | "merge") {
                    if let Some(demand) = stage
                        .prefix_demand()
                        .filter(|demand| demand.transforms.is_empty())
                    {
                        return count.min(demand.count);
                    }
                }
                count
            });
            let input = if stage.stdin_switched() {
                stage.read_input(StdinFd, MAX_VALUE_PIPE_INPUT_BYTES, row_limit)
            } else {
                stage.read_input(
                    std::io::stdin().lock(),
                    MAX_VALUE_PIPE_INPUT_BYTES,
                    row_limit,
                )
            };
            match input {
                Ok(data) => data,
                Err(status) => return status,
            }
        } else {
            PipelineData::Empty
        };
        vfn(input, args, state)
    };
    match output {
        Ok(out) => {
            // Materialize values before writing the public and private output.
            let out = match out.interruptible() {
                PipelineData::Stream(it) | PipelineData::DeferredValues(it) => {
                    PipelineData::Values(match stage.prefix_demand() {
                        Some(demand) => demand.collect(it, &state.let_vars),
                        None => it.collect(),
                    })
                }
                other => other,
            };
            if let Some(message) = crate::pipeline_data::take_stream_failure() {
                eprintln!("jsh: {message}");
                return 1;
            }
            // Ctrl-C or a termination request ended the stream early; report
            // the signal rather than print a partial result.
            if let Some(status) = crate::signal::pending_status() {
                return status;
            }
            match write_value_builtin_output(
                stage,
                matches!(&out, PipelineData::Values(_)),
                |output| out.write_fork_output(output),
            ) {
                Ok(output) => {
                    if let Some(status) = crate::signal::pending_status() {
                        return status;
                    }
                    stage.complete_output(&out, output);
                    0
                }
                Err(error) => {
                    eprintln!("jsh: {name}: {error}");
                    1
                }
            }
        }
        Err(c) => {
            if let Some(message) = crate::pipeline_data::take_stream_failure() {
                eprintln!("jsh: {message}");
            }
            c
        }
    }
}

fn run_forked_range(args: &[String], stage: ValuePipeStage<'_>, row_limit: Option<usize>) -> i32 {
    let mut range = match crate::value_builtins::range_bounds(args) {
        Ok(range) => range,
        Err(status) => return status,
    };
    match row_limit {
        Some(0) => range = std::ops::RangeInclusive::new(1, 0),
        Some(limit) => {
            let last = i128::from(*range.start()) + limit as i128 - 1;
            let end = last.min(i128::from(*range.end())) as i64;
            range = *range.start()..=end;
        }
        None => {}
    }
    let result = write_value_builtin_output(stage, true, |output| {
        crate::pipeline_data::write_fork_range(output, range.clone())
    });
    if let Some(status) = crate::signal::pending_status() {
        return status;
    }
    match result {
        Ok(output) => {
            // The range is deterministic, so its private payload can be
            // replayed from the bounds without retaining the public rows.
            stage.complete_range_output(range, output);
            crate::signal::pending_status().unwrap_or(0)
        }
        Err(error) => {
            eprintln!("jsh: range: {error}");
            1
        }
    }
}

/// Reads the current descriptor 0 without reusing Rust's process-wide stdin
/// buffer, which can hold unread bytes from before a pipeline or redirection.
struct StdinFd;

impl std::io::Read for StdinFd {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        // SAFETY: the slice is writable for this call, even if fd 0 is closed.
        let read = unsafe { nix::libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
        if read < 0 {
            let error = std::io::Error::last_os_error();
            // Match Rust's stdin handle when no readable descriptor is open.
            return if error.raw_os_error() == Some(nix::libc::EBADF) {
                Ok(0)
            } else {
                Err(error)
            };
        }
        Ok(read as usize)
    }
}

fn write_value_builtin_output(
    stage: ValuePipeStage<'_>,
    writes_values: bool,
    write: impl FnOnce(&mut dyn std::io::Write) -> std::io::Result<()>,
) -> std::io::Result<ValuePipeOutput> {
    use std::io::{self, Write};
    let mut stdout = io::stdout().lock();
    stdout.flush()?;
    let mut output = io::BufWriter::new(stage.output_writer(StdoutFd, writes_values));
    let result = write(&mut output).and_then(|()| output.flush());
    // Discard any unwritten bytes after an error, without a second flush.
    let (writer, _) = output.into_parts();
    result.map(|()| writer.finish())
}

// ============================================================
// Original builtins
// ============================================================

/// Lexically resolve `.` and `..` in an absolute path, as bash's logical
/// `cd` does: `..` removes the previous component even if that component is
/// a symbolic link.
fn normalize_logical_path(path: &str) -> std::io::Result<String> {
    let mut logical = String::with_capacity(path.len());
    // POSIX permits a distinct root for exactly two leading slashes.
    logical.push_str(if double_slash_root(path) { "//" } else { "/" });
    let root_len = logical.len();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." if logical.len() == root_len => {}
            ".." => {
                // Only a directory can be cancelled by `..`. Resolving the
                // entire original path first would instead follow symlinks
                // into their physical parents, even in logical mode.
                if !std::fs::metadata(&logical)?.is_dir() {
                    return Err(std::io::Error::from_raw_os_error(nix::libc::ENOTDIR));
                }
                logical.truncate(logical.rfind('/').unwrap().max(root_len));
            }
            other => {
                if logical.len() > root_len {
                    logical.push('/');
                }
                logical.push_str(other);
            }
        }
    }
    Ok(logical)
}

fn double_slash_root(path: &str) -> bool {
    path.starts_with("//") && !path.starts_with("///")
}

/// The shell's logical working directory: `$PWD` when it is an absolute,
/// `.`/`..`-free name for the current directory (it may go through symbolic
/// links), otherwise the physical directory.
fn logical_cwd(state: &ShellState) -> String {
    use std::os::unix::fs::MetadataExt;
    if let Some(pwd) = state.get_var("PWD") {
        let clean = pwd.starts_with('/')
            && !pwd
                .split('/')
                .any(|component| component == "." || component == "..");
        let same_directory = || match (std::fs::metadata(pwd), std::fs::metadata(".")) {
            (Ok(named), Ok(current)) => {
                named.dev() == current.dev() && named.ino() == current.ino()
            }
            _ => false,
        };
        if clean && same_directory() {
            return pwd.to_string();
        }
    }
    env::current_dir()
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The home directory a person means by `cd` alone and by `~` in `dirs`
/// output: `$HOME`, as in bash, unless `JSH_REAL_HOME` separates the home a
/// person types from the (sandboxed) `$HOME` programs write to.
fn typed_home(state: &ShellState) -> Option<String> {
    if state
        .get_var("JSH_REAL_HOME")
        .is_some_and(|real| !real.is_empty())
    {
        return Some(state.home_dir.to_string_lossy().into_owned());
    }
    state.get_var("HOME").map(str::to_string)
}

/// `set -o physical` (`set -P`) makes `cd` and `pwd` resolve symbolic links.
fn physical_by_default(state: &ShellState) -> bool {
    shell_option_enabled(state, "physical")
}

/// Change directory and return the new logical directory. The logical form
/// (`$PWD` + target, with `..` resolved lexically) is tried first, as bash
/// does without `-P`; the physical path is the fallback and the `-P` answer.
fn change_directory(
    target: &str,
    physical: bool,
    old: &str,
    posix: bool,
) -> std::io::Result<String> {
    let absolute = if target.starts_with('/') {
        target.to_string()
    } else {
        let separator = if old.ends_with('/') { "" } else { "/" };
        format!("{old}{separator}{target}")
    };
    if !physical {
        let attempt = normalize_logical_path(&absolute).and_then(|logical| {
            env::set_current_dir(&logical)?;
            Ok(logical)
        });
        if attempt.is_ok() || posix {
            return attempt;
        }
    }
    env::set_current_dir(target)?;
    physical_cwd(&absolute)
}

fn physical_cwd(logical: &str) -> std::io::Result<String> {
    let mut new = env::current_dir()?.to_string_lossy().into_owned();
    if double_slash_root(logical) && !new.starts_with("//") {
        new.insert(0, '/');
    }
    Ok(new)
}

fn builtin_cd(args: &[String], state: &mut ShellState) -> i32 {
    let mut physical = physical_by_default(state);
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        if arg == "--" {
            index += 1;
            break;
        }
        // `-` alone is the OLDPWD operand; `-N` is a directory-stack index.
        if arg == "-" || !arg.starts_with('-') || arg[1..].bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        for flag in arg[1..].chars() {
            match flag {
                'L' => physical = false,
                'P' => physical = true,
                'e' | '@' => {}
                _ => {
                    eprintln!("jsh: cd: -{flag}: invalid option");
                    eprintln!("cd: usage: cd [-L|[-P [-e]] [-@]] [dir]");
                    return 2;
                }
            }
        }
        index += 1;
    }
    let operands = &args[index..];
    if operands.len() > 1 {
        eprintln!("jsh: cd: too many arguments");
        return 1;
    }
    let operand = operands.first().map(String::as_str);
    // Only cd has the jsh +N/-N extension. A saved pushd -n entry can
    // literally be named "+1" and must not recursively select the stack.
    if let Some((spec, index)) = operand.and_then(|arg| stack_index(arg).map(|index| (arg, index)))
    {
        let Some(position) = resolve_stack_index(index, state.dir_stack.len() + 1) else {
            eprintln!("jsh: cd: {spec}: directory stack index out of range");
            return 1;
        };
        let target = stack_entry(state, position).into_owned();
        return cd_to("cd", Some(&target), physical, state);
    }
    cd_to("cd", operand, physical, state)
}

/// Apply the same OLDPWD, CDPATH and logical-directory rules when pushd
/// or popd changes directories as when the user invokes cd directly.
fn cd_to(name: &str, operand: Option<&str>, physical: bool, state: &mut ShellState) -> i32 {
    let home;
    let target = match operand {
        None => {
            let Some(dir) = typed_home(state) else {
                eprintln!("jsh: {name}: HOME not set");
                return 1;
            };
            home = dir;
            &home
        }
        Some("-") => match state.get_var("OLDPWD") {
            Some(dir) => dir,
            None => {
                eprintln!("jsh: {name}: OLDPWD not set");
                return 1;
            }
        },
        Some(dir) => dir,
    };
    let old = logical_cwd(state);
    let posix = shell_option_enabled(state, "posix");
    // HOME and OLDPWD are direct destinations even if set to relative paths.
    let search = operand.is_some_and(|dir| dir != "-")
        && !target.starts_with('/')
        && !matches!(target.split('/').next(), Some("." | ".."));
    // An empty CDPATH disables search, but an empty component of a
    // nonempty CDPATH tries "./" silently, even for `cd -P ''`.
    if let Some(cdpath) = state
        .get_var("CDPATH")
        .filter(|path| search && !path.is_empty())
    {
        let mut candidate = String::new();
        for entry in cdpath.split(':') {
            search_path_candidate(&mut candidate, entry, target, true, state);
            if let Ok(new) = change_directory(&candidate, physical, &old, posix) {
                if !entry.is_empty() {
                    println!("{}", if physical { &candidate } else { &new });
                }
                update_directory_vars(Some(Path::new(&old)), Path::new(&new), state);
                return 0;
            }
        }
    }
    let changed = change_directory(target, physical, &old, posix).or_else(|error| {
        // cdable_vars is a last resort for an explicit name. Treat its
        // value as one literal path, without another CDPATH or variable
        // lookup. On failure Bash still diagnoses the original operand.
        if !search || state.shell_opts.shopt_opts.get("cdable_vars") != Some(&true) {
            return Err(error);
        }
        let dir = state.var_value(target).ok_or(error)?;
        let new = change_directory(&dir, physical, &old, posix)?;
        println!("{dir}");
        Ok(new)
    });
    match changed {
        Ok(new) => {
            if operand == Some("-") {
                println!("{target}");
            }
            update_directory_vars(Some(Path::new(&old)), Path::new(&new), state);
            0
        }
        Err(error) => {
            eprintln!("jsh: {name}: {target}: {}", os_error_text(&error));
            1
        }
    }
}

fn update_directory_vars(
    old_dir: Option<&std::path::Path>,
    new_dir: &std::path::Path,
    state: &mut ShellState,
) {
    let new_str = new_dir.to_string_lossy().to_string();
    state.export_var("PWD", &new_str);
    if let Some(old) = old_dir {
        let old_str = old.to_string_lossy();
        state.export_var("OLDPWD", &old_str);
    }

    // Frecency describes where a person navigates, not where a script happens
    // to `cd`. Keeping this interactive-only also prevents non-interactive
    // commands from mutating dotfiles or emitting persistence warnings.
    if state.interactive {
        if let Ok(mut z_db) = crate::zjump::get_z_db().lock() {
            z_db.add(&new_dir.to_string_lossy());
        }
    }

    // chpwd hooks
    let hooks = state.hooks.chpwd.clone();
    crate::hooks::run_hooks(&hooks, state);

    // OSC 7 + OSC 1337: report CWD to terminal
    if state.interactive {
        crate::osc::report_cwd(&state.hostname);
        crate::osc::report_cwd_iterm2();
    }
}

/// Bash accepts a signed long and exposes its low byte both to the caller
/// and to traps. A bare exit/return in EXIT uses the incoming trap status.
fn status_operand(name: &str, args: &[String], state: &ShellState) -> Result<i32, i32> {
    let args = match args.split_first() {
        Some((flag, rest)) if flag == "--" => rest,
        _ => args,
    };
    let Some(value) = args.first() else {
        return Ok(state
            .trap_runtime
            .exit_status
            .unwrap_or(state.last_exit_code)
            & 255);
    };
    let Ok(number) = value
        .trim_matches(|c: char| c.is_ascii_whitespace())
        .parse::<i64>()
    else {
        eprintln!("jsh: {name}: {value}: numeric argument required");
        return Err(2);
    };
    if args.len() > 1 {
        eprintln!("jsh: {name}: too many arguments");
        if !state.interactive {
            EXIT_CODE.store(1, Ordering::SeqCst);
            EXIT_REQUESTED.store(true, Ordering::SeqCst);
        }
        return Err(1);
    }
    Ok((number & 255) as i32)
}

fn builtin_exit(args: &[String], state: &mut ShellState) -> i32 {
    let code = match status_operand("exit", args, state) {
        Ok(code) => code,
        Err(1) => return 1,
        Err(code) => code,
    };
    EXIT_CODE.store(code, Ordering::SeqCst);
    EXIT_REQUESTED.store(true, Ordering::SeqCst);
    state.trap_runtime.explicit_exit = state.trap_runtime.exit_status.is_none();
    code
}

fn builtin_return(args: &[String], state: &mut ShellState) -> i32 {
    let status = status_operand("return", args, state);
    if status == Err(1) {
        return 1;
    }
    if state.return_depth == 0 {
        eprintln!("jsh: return: can only return from a function or sourced script");
        return 2;
    }
    state.return_requested = true;
    state.return_value = status.unwrap_or(2);
    // The function's status travels in return_value. A RETURN trap sees
    // the previous command's status, except for an invalid operand.
    if status.is_ok() {
        state.last_exit_code
    } else {
        2
    }
}

/// `break [N]` / `continue [N]`.
///
/// N counts enclosing loops of the current function (a function never sees
/// its caller's loops); a count beyond the depth means the outermost loop.
/// As in bash, a count below 1 is reported and leaves every loop, while a
/// non-numeric or extra argument is a fatal error for a non-interactive
/// shell, because both are POSIX special builtins.
fn builtin_loop_control(name: &str, args: &[String], state: &mut ShellState) -> i32 {
    let args = match args.first().map(String::as_str) {
        Some("--") => &args[1..],
        _ => args,
    };
    let fatal = |state: &mut ShellState, status: i32| {
        if state.interactive {
            state.abort_program(crate::environment::AbortKind::Fatal);
        } else {
            EXIT_CODE.store(status, Ordering::SeqCst);
            EXIT_REQUESTED.store(true, Ordering::SeqCst);
        }
        status
    };
    if args.len() > 1 {
        eprintln!("jsh: {name}: too many arguments");
        return fatal(state, 1);
    }
    // Bash's legal_number: surrounding whitespace and a sign are allowed.
    let levels = match args.first() {
        None => 1,
        Some(arg) => match arg.trim().parse::<i64>() {
            Ok(levels) => levels,
            Err(_) => {
                eprintln!("jsh: {name}: {arg}: numeric argument required");
                return fatal(state, 128);
            }
        },
    };
    if state.loop_depth == 0 {
        eprintln!("jsh: {name}: only meaningful in a `for', `while', or `until' loop");
        return 0;
    }
    if levels < 1 {
        eprintln!(
            "jsh: {name}: {}: loop count out of range",
            args.first().map_or("", |a| a.as_str())
        );
        // Bash then leaves every enclosing loop.
        state.loop_break = true;
        state.loop_unwind_levels = state.loop_depth - 1;
        return 1;
    }
    let levels = usize::try_from(levels).unwrap_or(usize::MAX);

    if name == "break" {
        state.loop_break = true;
    } else {
        state.loop_continue = true;
    }
    state.loop_unwind_levels = levels.min(state.loop_depth) - 1;
    0
}

fn builtin_export(args: &[String], state: &mut ShellState) -> i32 {
    crate::var_builtins::export(args, state)
}

fn builtin_unset(args: &[String], state: &mut ShellState) -> i32 {
    crate::var_builtins::unset(args, state)
}

/// A freshly invoked shell can run these builtins without an environment
/// snapshot. The caller has already ruled out expansion and redirections.
/// Keep printf options (notably -v) in the ordinary stateful dispatcher.
pub(crate) fn standalone_builtin(
    name: &str,
    args: &[String],
    start: std::time::SystemTime,
) -> Option<i32> {
    match name {
        "true" | ":" => Some(0),
        "false" => Some(1),
        "test" | "[" => run_test(name, args, None),
        "echo" => Some(builtin_echo(args, &crate::expand::EMPTY_BYTE_ARGS, None)),
        "printf" => {
            let (format, values) = args.split_first()?;
            standalone_printf(format, values, start)
        }
        _ => None,
    }
}

pub(crate) fn standalone_printf(
    format: &str,
    values: &[String],
    start: std::time::SystemTime,
) -> Option<i32> {
    if format.starts_with('-') || crate::printf::may_store_count(format) {
        return None;
    }
    Some(printf_stdout(format, values, printf_context(start, None)))
}

fn builtin_echo(args: &[String], raw: &crate::expand::ByteArgs, state: Option<&ShellState>) -> i32 {
    use std::io::Write;
    let mut newline = true;
    // xpg_echo defaults to escape processing. Only in POSIX mode does it
    // also make every argument (including -n, -e and -E) literal data.
    let xpg_echo = state.is_some_and(|s| s.shell_opts.shopt_opts.get("xpg_echo") == Some(&true));
    let mut interpret_escapes = xpg_echo;
    let mut start = 0;
    if !(xpg_echo && state.is_some_and(|s| shell_option_enabled(s, "posix"))) {
        for (i, arg) in args.iter().enumerate() {
            let Some(flags) = arg.strip_prefix('-').filter(|flags| {
                !flags.is_empty() && flags.chars().all(|c| matches!(c, 'n' | 'e' | 'E'))
            }) else {
                break;
            };
            for flag in flags.chars() {
                match flag {
                    'n' => newline = false,
                    'e' => interpret_escapes = true,
                    'E' => interpret_escapes = false,
                    _ => unreachable!(),
                }
            }
            start = i + 1;
        }
    }
    let byte_locale = interpret_escapes
        && match state {
            Some(state) => crate::printf::byte_locale(|name| state.get_var(name)),
            None => crate::printf::byte_locale(|name| std::env::var(name).ok()),
        };

    // Write to descriptor 1 itself: Rust's `Stdout` silently discards output
    // when the descriptor is closed, but `echo x >&-` must fail like bash's.
    // Anything still buffered in `Stdout` goes first to keep the order.
    let _ = std::io::stdout().flush();
    let mut output = std::io::BufWriter::new(StdoutFd);
    let result = (|| -> std::io::Result<()> {
        let mut stopped = false;
        for (i, arg) in args[start..].iter().enumerate() {
            if i > 0 {
                output.write_all(b" ")?;
            }
            let bytes = raw.bytes(args.len() - start - i, arg);
            if interpret_escapes {
                stopped = crate::printf::escaped_bytes(
                    &mut output,
                    bytes,
                    crate::printf::EscapeMode::Echo { byte_locale },
                )?;
                if stopped {
                    break;
                }
            } else {
                output.write_all(bytes)?;
            }
        }
        if newline && !stopped {
            output.write_all(b"\n")?;
        }
        output.flush()
    })();
    match result {
        Ok(()) => 0,
        Err(error) => {
            match error.raw_os_error() {
                Some(code) => eprintln!(
                    "jsh: echo: write error: {}",
                    nix::errno::Errno::from_raw(code).desc()
                ),
                None => eprintln!("jsh: echo: {error}"),
            }
            1
        }
    }
}

/// Unbuffered writer on descriptor 1 that reports every error, EBADF
/// included.
pub(crate) struct StdoutFd;

impl std::io::Write for StdoutFd {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        // SAFETY: the slice is valid for this call. A closed descriptor is
        // reported as EBADF without constructing a borrowed descriptor.
        let written = unsafe { nix::libc::write(1, buf.as_ptr().cast(), buf.len()) };
        if written < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(written as usize)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn builtin_pwd(args: &[String], state: &ShellState) -> i32 {
    let mut physical = physical_by_default(state);
    for arg in args {
        if arg == "--" || arg == "-" || !arg.starts_with('-') {
            break;
        }
        for flag in arg[1..].chars() {
            match flag {
                'L' => physical = false,
                'P' => physical = true,
                _ => {
                    eprintln!("jsh: pwd: -{flag}: invalid option");
                    eprintln!("pwd: usage: pwd [-LP]");
                    return 2;
                }
            }
        }
    }
    if physical {
        match physical_cwd(state.get_var("PWD").unwrap_or_default()) {
            Ok(dir) => {
                println!("{dir}");
                0
            }
            Err(error) => {
                eprintln!(
                    "jsh: pwd: error retrieving current directory: {}",
                    os_error_text(&error)
                );
                1
            }
        }
    } else {
        let dir = logical_cwd(state);
        if dir.is_empty() {
            eprintln!("jsh: pwd: error retrieving current directory");
            return 1;
        }
        println!("{dir}");
        0
    }
}

/// Both alias builtins accept one repeatable flag. Once the first operand
/// or `--` is seen, even `-a` and `-p` are ordinary alias names.
fn alias_options<'a>(
    args: &'a [String],
    state: &ShellState,
    builtin: &str,
    flag: char,
    usage: &str,
) -> Result<(bool, &'a [String]), i32> {
    let mut enabled = false;
    for (index, arg) in args.iter().enumerate() {
        if arg == "--" {
            return Ok((enabled, &args[index + 1..]));
        }
        if arg == "--help" {
            builtin_help(&[builtin.to_owned()], state);
            return Err(2);
        }
        let Some(flags) = arg.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            return Ok((enabled, &args[index..]));
        };
        if let Some(bad) = flags.chars().find(|&ch| ch != flag) {
            eprintln!("jsh: {builtin}: -{bad}: invalid option");
            eprintln!("{usage}");
            return Err(2);
        }
        enabled = true;
    }
    Ok((enabled, &[]))
}

fn builtin_alias(args: &[String], state: &mut ShellState) -> i32 {
    const USAGE: &str = "alias: usage: alias [-p] [name[=value] ... ]";
    let (list, args) = match alias_options(args, state, "alias", 'p', USAGE) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    let print = |name: &str, value: &str| {
        let end_options = if name.starts_with('-') { "-- " } else { "" };
        println!(
            "alias {end_options}{name}={}",
            parser::unparse::single_quote(value)
        );
    };
    // Bash lists the old definitions before processing assignments with -p.
    if list || args.is_empty() {
        let mut aliases: Vec<_> = state.aliases.iter().collect();
        aliases.sort_unstable_by_key(|(name, _)| *name);
        for (name, value) in aliases {
            print(name, value);
        }
    }
    let mut status = 0;
    for arg in args {
        if let Some((name, value)) = arg.split_once('=').filter(|(name, _)| !name.is_empty()) {
            // Alias names may include punctuation, but not shell separators,
            // quoting characters, substitutions or directory separators.
            if name.bytes().any(|b| b" \t\n\"$&'()/;<>\\`|".contains(&b)) {
                eprintln!("jsh: alias: `{name}': invalid alias name");
                status = 1;
                continue;
            }
            state.aliases.insert(name.to_owned(), value.to_owned());
        } else if let Some(value) = state.aliases.get(arg) {
            print(arg, value);
        } else {
            eprintln!("jsh: alias: {arg}: not found");
            status = 1;
        }
    }
    status
}

fn builtin_unalias(args: &[String], state: &mut ShellState) -> i32 {
    const USAGE: &str = "unalias: usage: unalias [-a] name [name ...]";
    let (clear, args) = match alias_options(args, state, "unalias", 'a', USAGE) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    if clear {
        state.aliases.clear();
        return 0;
    }
    if args.is_empty() {
        eprintln!("{USAGE}");
        return 2;
    }
    let mut status = 0;
    for name in args {
        if state.aliases.remove(name).is_none() {
            eprintln!("jsh: unalias: {name}: not found");
            status = 1;
        }
    }
    status
}

/// How `type` and `command -v/-V` report a name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Describe {
    /// `command -v`: the name, the alias definition, or the file's path.
    Terse,
    /// `type`, `command -V`: a sentence, with a function's definition.
    Verbose,
    /// `type -t`: one word (`alias`, `keyword`, `function`, `builtin`, `file`).
    Kind,
    /// `type -p`: a path, and only when the name would run a file.
    PathOnly,
}

#[derive(Clone, Copy)]
struct DescribeOptions {
    style: Describe,
    /// `type -a`: every match, not just the one that would run.
    all: bool,
    /// `type -f`: skip shell functions.
    skip_functions: bool,
    /// `type -P`: search `PATH` even for aliases, builtins and functions.
    force_path: bool,
    /// `command -p`: search the system default path instead of `PATH`.
    default_path: bool,
}

fn builtin_type(args: &[String], state: &mut ShellState) -> i32 {
    let mut options = DescribeOptions {
        style: Describe::Verbose,
        all: false,
        skip_functions: false,
        force_path: false,
        default_path: false,
    };
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        if arg == "--" {
            index += 1;
            break;
        }
        let Some(flags) = arg.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            break;
        };
        for flag in flags.chars() {
            match flag {
                't' => options.style = Describe::Kind,
                'p' => options.style = Describe::PathOnly,
                'P' => {
                    options.style = Describe::PathOnly;
                    options.force_path = true;
                }
                'a' => options.all = true,
                'f' => options.skip_functions = true,
                _ => {
                    eprintln!("jsh: type: -{flag}: invalid option");
                    eprintln!("type: usage: type [-afptP] name [name ...]");
                    return 2;
                }
            }
        }
        index += 1;
    }
    let mut status = 0;
    for name in &args[index..] {
        if !describe_command(name, options, state) {
            if options.style == Describe::Verbose {
                eprintln!("jsh: type: {name}: not found");
            }
            status = 1;
        }
    }
    status
}

/// Executable files in search order. A name with a slash is checked directly.
fn executable_paths<'a>(name: &'a str, path: Option<&'a str>) -> impl Iterator<Item = String> + 'a {
    let direct = name.contains('/');
    let explicit_path = direct.then(|| name.to_owned());
    let search_path = if direct { None } else { path };
    let searched_paths = search_path
        .into_iter()
        .flat_map(|path| path.split(':'))
        .map(move |dir| {
            let dir = if dir.is_empty() { "." } else { dir };
            format!("{dir}/{name}")
        });
    explicit_path
        .into_iter()
        .chain(searched_paths)
        .filter(|path| is_executable_file(Path::new(path)))
}

/// The system's default command path, used by `command -p`.
fn default_command_path() -> String {
    let mut buffer = [0u8; 256];
    // SAFETY: confstr writes at most buffer.len() bytes, NUL included.
    let length = unsafe {
        nix::libc::confstr(
            nix::libc::_CS_PATH,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if length > 1 && length <= buffer.len() {
        String::from_utf8_lossy(&buffer[..length - 1]).into_owned()
    } else {
        "/bin:/usr/bin".to_string()
    }
}

/// Report how `name` resolves, in the order the shell resolves a command:
/// alias, keyword, function, builtin, then files on the search path. Returns
/// whether anything was found.
fn describe_command(name: &str, options: DescribeOptions, state: &ShellState) -> bool {
    let style = options.style;
    let mut found = false;
    let mut program = None;
    if !options.force_path {
        if let Some(value) = state.aliases.get(name) {
            match style {
                Describe::Terse => {
                    println!("alias {name}={}", parser::unparse::single_quote(value))
                }
                Describe::Verbose => println!("{name} is aliased to `{value}'"),
                Describe::Kind => println!("alias"),
                Describe::PathOnly => {}
            }
            if !options.all {
                return true;
            }
            found = true;
        }
        if is_shell_keyword(name) {
            match style {
                Describe::Terse => println!("{name}"),
                Describe::Verbose => println!("{name} is a shell keyword"),
                Describe::Kind => println!("keyword"),
                Describe::PathOnly => {}
            }
            if !options.all {
                return true;
            }
            found = true;
        }
        if !options.skip_functions {
            let body = state.functions.get(name);
            if body.is_some() || state.user_typed_fns.contains_key(name) {
                match style {
                    Describe::Terse => println!("{name}"),
                    Describe::Verbose => match body {
                        Some(body) => println!(
                            "{name} is a function\n{}",
                            parser::unparse::format_function(name, body)
                        ),
                        None => println!("{name} is a typed function"),
                    },
                    Describe::Kind => println!("function"),
                    Describe::PathOnly => {}
                }
                if !options.all {
                    return true;
                }
                found = true;
            }
        }
        // A builtin that shadows an installed program (`sort`, `date`, ...)
        // yields to it for ordinary use, so report the program first; `-a`
        // still lists the builtin, and `help NAME` says when it runs.
        let builtin = is_enabled_builtin(name, state);
        if builtin && !options.all {
            program = command_system_program(name, options.default_path);
        }
        if builtin && program.is_none() {
            match style {
                Describe::Terse => println!("{name}"),
                Describe::Verbose => println!("{name} is a shell builtin"),
                Describe::Kind => println!("builtin"),
                Describe::PathOnly => {}
            }
            if !options.all {
                return true;
            }
            found = true;
        }
    }
    let report_path = |path: &str| match style {
        Describe::Terse | Describe::PathOnly => println!("{path}"),
        Describe::Verbose => println!("{name} is {path}"),
        Describe::Kind => println!("file"),
    };
    if let Some(path) = program {
        report_path(&path);
        return true;
    }

    let search_path = if options.default_path {
        default_command_path()
    } else {
        state.get_var("PATH").unwrap_or_default().to_string()
    };
    let mut seen = std::collections::HashSet::new();
    for path in executable_paths(name, Some(&search_path)) {
        if seen.contains(&path) {
            continue;
        }
        report_path(&path);
        if !options.all {
            return true;
        }
        seen.insert(path);
        found = true;
    }
    found
}

pub(crate) fn find_in_path(cmd: &str) -> Option<String> {
    let path = env::var("PATH").ok();
    let mut found = executable_paths(cmd, path.as_deref());
    found.next()
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(path) {
            Ok(md) => md.is_file() && md.permissions().mode() & 0o111 != 0,
            Err(_) => false,
        }
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn is_shell_keyword(name: &str) -> bool {
    matches!(
        name,
        "if" | "then"
            | "else"
            | "elif"
            | "fi"
            | "for"
            | "while"
            | "until"
            | "do"
            | "done"
            | "case"
            | "esac"
            | "in"
            | "function"
            | "select"
            | "time"
            | "{"
            | "}"
            | "!"
            | "[["
            | "]]"
            | "coproc"
    )
}

/// `command -v NAME...` / `command -V NAME...`: report how each name would be
/// resolved, without running it. As in bash, the status is 0 if any name was
/// found.
fn command_describe(
    names: &[String],
    verbose: bool,
    default_path: bool,
    state: &ShellState,
) -> i32 {
    let options = DescribeOptions {
        style: if verbose {
            Describe::Verbose
        } else {
            Describe::Terse
        },
        all: false,
        skip_functions: false,
        force_path: false,
        default_path,
    };
    let mut any_found = false;
    for name in names {
        if describe_command(name, options, state) {
            any_found = true;
        } else if verbose {
            eprintln!("jsh: command: {name}: not found");
        }
    }
    if any_found {
        0
    } else {
        1
    }
}

/// Bash's POSIX special builtins, which `enable -s` lists.
const SPECIAL_BUILTINS: &[&str] = &[
    "break", ":", ".", "continue", "eval", "exec", "exit", "export", "readonly", "return", "set",
    "shift", "times", "trap", "unset",
];

/// Builtins `enable` can list and toggle: every builtin except `[[`, which is
/// a keyword (bash says so too).
fn toggleable_builtins() -> impl Iterator<Item = &'static str> {
    crate::command_catalog::builtin_names()
        .iter()
        .copied()
        .filter(|name| *name != "[[")
}

/// `enable [-anps] [name ...]`: list builtins, or turn them off (`-n`) and on.
/// A disabled builtin's name then runs a function or a file of that name.
fn builtin_enable(args: &[String], state: &mut ShellState) -> i32 {
    let mut disable = false;
    let mut all = false;
    let mut special = false;
    let mut print = false;
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        if arg == "--" {
            index += 1;
            break;
        }
        let Some(flags) = arg.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            break;
        };
        for flag in flags.chars() {
            match flag {
                'n' => disable = true,
                'a' => all = true,
                's' => special = true,
                'p' => print = true,
                'f' | 'd' => {
                    eprintln!("jsh: enable: -{flag}: loadable builtins are not supported");
                    return 1;
                }
                _ => {
                    eprintln!("jsh: enable: -{flag}: invalid option");
                    eprintln!("enable: usage: enable [-a] [-dnps] [-f filename] [name ...]");
                    return 2;
                }
            }
        }
        index += 1;
    }
    let names = &args[index..];
    if names.is_empty() || print {
        // -a lists everything; -n the disabled builtins; otherwise the
        // enabled ones. Each line re-creates the current setting.
        for name in toggleable_builtins() {
            if special && !SPECIAL_BUILTINS.contains(&name) {
                continue;
            }
            let disabled = state.builtin_state.disabled.contains(name);
            if !all && disabled != disable {
                continue;
            }
            println!("enable {}{name}", if disabled { "-n " } else { "" });
        }
        return 0;
    }
    let mut status = 0;
    for name in names {
        if name == "[[" || !is_builtin(name) {
            eprintln!("jsh: enable: {name}: not a shell builtin");
            status = 1;
        } else if disable {
            state.builtin_state.disabled.insert(name.clone());
        } else {
            state.builtin_state.disabled.remove(name.as_str());
        }
    }
    status
}

/// Quote arguments for replaying a hash table with `hash -l`.
fn hash_word(text: &str) -> std::borrow::Cow<'_, str> {
    if text.is_empty()
        || crate::variables::contains_shell_metas(text)
        || text.contains(":~")
        || text.contains("=~")
        || text.chars().any(char::is_control)
    {
        crate::variables::single_quote_value(text).into()
    } else {
        text.into()
    }
}

/// `hash [-lrt] [-p path] [-d] [name ...]`: remember, list and forget command
/// locations. jsh looks commands up on every run, so the table records what
/// was asked for (`hash -t` and `hash -l` report it) without short-cutting
/// execution.
fn builtin_hash(args: &[String], state: &mut ShellState) -> i32 {
    let mut clear = false;
    let mut delete = false;
    let mut print_paths = false;
    let mut reusable = false;
    let mut explicit_path = None;
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        if arg == "--" {
            index += 1;
            break;
        }
        let Some(flags) = arg.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            break;
        };
        index += 1;
        for (at, flag) in flags.char_indices() {
            match flag {
                'r' => clear = true,
                'd' => delete = true,
                't' => print_paths = true,
                'l' => reusable = true,
                'p' => {
                    let attached = &flags[at + 1..];
                    explicit_path = if !attached.is_empty() {
                        Some(attached)
                    } else if let Some(path) = args.get(index) {
                        index += 1;
                        Some(path.as_str())
                    } else {
                        eprintln!("jsh: hash: -p: option requires an argument");
                        eprintln!("hash: usage: hash [-lr] [-p pathname] [-dt] [name ...]");
                        return 2;
                    };
                    break;
                }
                _ => {
                    eprintln!("jsh: hash: -{flag}: invalid option");
                    eprintln!("hash: usage: hash [-lr] [-p pathname] [-dt] [name ...]");
                    return 2;
                }
            }
        }
    }
    if clear {
        state.builtin_state.hashed.clear();
    }
    let names = &args[index..];
    if names.is_empty() {
        if print_paths || delete {
            eprintln!(
                "jsh: hash: -{}: option requires an argument",
                if print_paths { 't' } else { 'd' }
            );
            return 1;
        }
        if clear {
            return 0;
        }
        let table = &state.builtin_state.hashed;
        if table.is_empty() {
            if !reusable {
                println!("hash: hash table empty");
            }
            return 0;
        }
        if !reusable {
            println!("hits\tcommand");
        }
        for (name, (path, hits)) in table {
            if reusable {
                println!("builtin hash -p {} {}", hash_word(path), hash_word(name));
            } else {
                println!("{hits:4}\t{path}");
            }
        }
        return 0;
    }
    let mut status = 0;
    for name in names {
        if print_paths {
            // Bash counts a `-t` lookup as a use of the entry.
            match state.builtin_state.hashed.get_mut(name) {
                Some((path, hits)) => {
                    *hits += 1;
                    if reusable {
                        println!("builtin hash -p {path} {name}");
                    } else if names.len() > 1 {
                        println!("{name}\t{path}");
                    } else {
                        println!("{path}");
                    }
                }
                None => {
                    eprintln!("jsh: hash: {name}: not found");
                    status = 1;
                }
            }
        } else if name.contains('/') {
            // A direct path never goes through command-name lookup.
            continue;
        } else if let Some(path) = explicit_path {
            if Path::new(path).is_dir() {
                eprintln!("jsh: hash: {path}: Is a directory");
                status = 1;
                continue;
            }
            state
                .builtin_state
                .hashed
                .insert(name.clone(), (path.to_owned(), 0));
        } else if delete {
            if state.builtin_state.hashed.shift_remove(name).is_none() {
                eprintln!("jsh: hash: {name}: not found");
                status = 1;
            }
        } else if !state.functions.contains_key(name) && !state.user_typed_fns.contains_key(name) {
            // Record the ordinary program a shadowing builtin gives way to.
            let builtin = is_enabled_builtin(name, state);
            let found = if builtin {
                command_system_program(name, false)
            } else {
                let path = state.get_var("PATH").unwrap_or_default();
                executable_paths(name, Some(path)).next()
            };
            if let Some(found) = found {
                state.builtin_state.hashed.insert(name.clone(), (found, 0));
            } else if !builtin {
                eprintln!("jsh: hash: {name}: not found");
                status = 1;
            }
        }
    }
    status
}

/// Drop the two lines an interactive bash prints when it is started without a
/// controlling terminal.
///
/// The helper has to be interactive ; that is the only way the startup file it
/// is sourcing will run past its own `case $- in *i*)` guard ; but its stdin is
/// a pipe, so bash announces that it cannot claim the terminal. Reporting that
/// as a warning from the sourced file would put two lines of noise under every
/// `source` of anything jsh's own parser could not read.
fn strip_job_control_notices(stderr: &str) -> String {
    stderr
        .lines()
        .filter(|line| {
            !line.contains("cannot set terminal process group")
                && !line.contains("no job control in this shell")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Use bash to source a script file when jsh's parser can't handle it, then
/// reload its exported environment back into jsh.
fn source_via_bash(path: &str, state: &mut ShellState) -> i32 {
    const MAX_SOURCE_HELPER_OUTPUT_BYTES: usize = 16 * 1024 * 1024;
    const MAX_SOURCE_HELPER_STDERR_BYTES: usize = 1024 * 1024;
    // Create a bash script that sources the file and outputs environment variables
    let bash_script = r#"
# A startup file decides whether anyone is listening by looking at PS1 and at
# `$-`; both have to say the same thing or the file stops at its own first
# guard. See the matching helper in config.rs.
export PS1='$ '

set -a
source -- "$1" "${@:2}"
builtin set -- "$?"
builtin set +a
builtin trap - DEBUG RETURN ERR EXIT
builtin set +o history

# Preserve arbitrary exported values without reparsing shell quoting.  NUL is
# forbidden inside an environment entry, so `NAME=VALUE\0` is unambiguous.
# Use a fixed system `env` so a sourced PATH or function cannot replace it.
# Exclude helper-owned values while retaining PS1/HISTFILE if the sourced file
# deliberately changed their sentinel values. `$1` now holds the source
# status. Build the env argv in a subshell's positional parameters so no helper
# variable can collide with an exported value from the sourced file.
builtin printf '\0JSH_ENVIRONMENT_V1\0'
(
    builtin set -- -u SHLVL -u _
    [[ ${HISTFILE-} == /dev/null ]] && builtin set -- "$@" -u HISTFILE
    [[ ${PS1-} == '$ ' ]] && builtin set -- "$@" -u PS1
    if [[ -x /usr/bin/env ]]; then
        /usr/bin/env "$@" -0
    elif [[ -x /bin/env ]]; then
        /bin/env "$@" -0
    else
        builtin exit 127
    fi
) || builtin exit "$?"
builtin printf '\0'
builtin exit "$1"
"#;

    // Execute bash script to capture the environment
    let Some(bash) = crate::io_guard::trusted_helper("bash") else {
        eprintln!("jsh: source: no trusted system Bash is available");
        return 1;
    };
    let mut command = std::process::Command::new(bash);
    let prior_environment = state.configure_command_environment(&mut command);
    // The helper must open the file we selected even when sourcepath is
    // disabled in jsh or its shell-local PATH differs from the export.
    let path = if path.contains('/') {
        std::borrow::Cow::Borrowed(path)
    } else {
        std::borrow::Cow::Owned(format!("./{path}"))
    };
    command
        .arg("--norc")
        .arg("--noprofile")
        .arg("-i")
        .arg("-c")
        .arg(bash_script)
        .arg("jsh-source")
        .arg(path.as_ref())
        .args(&state.positional_params)
        .env("HISTFILE", "/dev/null");
    match crate::io_guard::bounded_command_output_detached(
        &mut command,
        MAX_SOURCE_HELPER_OUTPUT_BYTES,
        MAX_SOURCE_HELPER_STDERR_BYTES,
        std::time::Duration::from_secs(300),
    ) {
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);

            // If bash had errors, print them but continue
            let stderr = strip_job_control_notices(&stderr);
            if !stderr.is_empty() && !stderr.contains("warning") {
                eprintln!(
                    "jsh: bash source warnings: {}",
                    crate::terminal_text::escape_inline(stderr.trim(), 16 * 1024)
                );
            }

            if crate::config::import_bash_environment_frame(
                &output.stdout,
                state,
                &prior_environment,
            )
            .is_none()
            {
                eprintln!("jsh: source: bash fallback returned malformed environment framing");
                return 1;
            }

            output.status.code().unwrap_or(1)
        }
        Err(e) => {
            eprintln!("jsh: source: failed to execute bash fallback: {}", e);
            1
        }
    }
}

fn search_path_candidate(
    candidate: &mut String,
    dir: &str,
    filename: &str,
    expand_tilde: bool,
    state: &ShellState,
) {
    candidate.clear();
    // A quoted PATH or CDPATH can still contain a literal tilde prefix.
    let (head, suffix) = dir.split_at(dir.find('/').unwrap_or(dir.len()));
    let expanded = match head {
        "~" if expand_tilde => typed_home(state),
        "~+" if expand_tilde => state.get_var("PWD").map(str::to_owned),
        "~-" if expand_tilde => state.get_var("OLDPWD").map(str::to_owned),
        _ => None,
    };
    candidate.push_str(expanded.as_deref().unwrap_or(head));
    candidate.push_str(suffix);
    if candidate.is_empty() {
        candidate.push('.');
    }
    if !candidate.ends_with('/') {
        candidate.push('/');
    }
    candidate.push_str(filename);
}

/// A sourced file needs read permission, not the execute bit. Search the
/// shell's PATH (including unexported changes) before trying a bare name
/// in the current directory. Keep the selected spelling for BASH_SOURCE.
fn source_path<'a>(
    filename: &'a str,
    state: &ShellState,
    explicit_path: Option<&str>,
) -> Option<std::borrow::Cow<'a, str>> {
    use std::borrow::Cow;
    let direct = || {
        Path::new(filename)
            .is_file()
            .then_some(Cow::Borrowed(filename))
    };
    let posix = shell_option_enabled(state, "posix");
    if filename.contains('/') {
        // With -p, Bash 5.3 bypasses the search for /, ./ and ../ paths.
        // POSIX mode treats every name containing a slash as a direct path.
        return if explicit_path.is_none()
            || posix
            || filename.starts_with('/')
            || filename.starts_with("./")
            || filename.starts_with("../")
        {
            direct()
        } else {
            None
        };
    }
    // -p is independent of sourcepath and never falls back to PATH or
    // an implicit working directory. An empty component still names ".".
    if explicit_path.is_some() || shopt_enabled(state, "sourcepath") {
        // Bash 5.3 searches an explicitly empty PATH as ".". An unset
        // PATH, and Bash 5.2's empty PATH, retain the bare source name.
        let Some(path) = explicit_path.or_else(|| {
            state
                .get_var("PATH")
                .filter(|path| !path.is_empty() || state.get_var("JSH_EXEC_COMPAT") != Some("5.2"))
        }) else {
            return direct();
        };
        let mut candidate = String::new();
        for dir in path.split(':') {
            search_path_candidate(&mut candidate, dir, filename, !posix, state);
            if Path::new(&candidate).is_file() && is_readable(&candidate) {
                return Some(Cow::Owned(candidate));
            }
        }
    }
    if posix || explicit_path.is_some() {
        None
    } else {
        direct()
    }
}

fn builtin_source(name: &str, mut args: &[String], state: &mut ShellState) -> i32 {
    let mut path = None;
    while let Some((option, rest)) = args.split_first() {
        if option == "--" {
            args = rest;
            break;
        }
        if option == "--help" {
            builtin_help(&["source".to_owned()], state);
            return 2;
        }
        if let Some(attached) = option.strip_prefix("-p") {
            args = rest;
            path = if attached.is_empty() {
                let Some((value, rest)) = args.split_first() else {
                    crate::io_guard::diagnostic(format_args!(
                        "jsh: {name}: -p: option requires an argument"
                    ));
                    return 2;
                };
                args = rest;
                Some(value.as_str())
            } else {
                Some(attached)
            };
        } else if option.starts_with('-') && option.len() > 1 {
            crate::io_guard::diagnostic(format_args!("jsh: {name}: {option}: invalid option"));
            return 2;
        } else {
            break;
        }
    }
    let [filename, additional_args @ ..] = args else {
        crate::io_guard::diagnostic(format_args!("jsh: {name}: filename argument required"));
        return 2;
    };

    // Bash starts tracking argument changes before resolving the file,
    // even when the lookup fails.
    state.call_stack.reset_parameter_changes();
    let Some(resolved_path) = source_path(filename, state, path) else {
        let reason = if path.is_some() {
            "file not found"
        } else {
            "No such file or directory"
        };
        crate::io_guard::diagnostic(format_args!("jsh: {name}: {filename}: {reason}"));
        if !state.interactive && shell_option_enabled(state, "posix") {
            EXIT_CODE.store(1, Ordering::SeqCst);
            EXIT_REQUESTED.store(true, Ordering::SeqCst);
        }
        return 1;
    };

    // BASH_SOURCE and line numbering always change. Arguments are shared
    // with the caller unless the source command supplied its own.
    state.enter_source_frame(&resolved_path, additional_args);
    let saved_offset = std::mem::replace(&mut state.call_stack.line_offset, 0);

    state.return_depth += 1;
    let result = match crate::io_guard::read_regular_text(
        Path::new(resolved_path.as_ref()),
        16 * 1024 * 1024,
    ) {
        Ok(content) => {
            match parser::parse_shared(&content) {
                Ok(commands) => {
                    // Parse succeeded, execute all commands in current shell context
                    let last = crate::executor::execute_nested_program(&commands, state);
                    // `return` exits a sourced file but must not leak into the
                    // caller's command list.
                    let last = if state.return_requested {
                        state.return_requested = false;
                        std::mem::take(&mut state.return_value)
                    } else {
                        last
                    };
                    // The RETURN trap also fires when a sourced file finishes.
                    crate::traps::run_return_trap(state);
                    last
                }
                Err(e) => {
                    crate::io_guard::diagnostic(format_args!(
                        "jsh: source: {}: parse error: {}",
                        resolved_path, e
                    ));
                    // Try bash as fallback only for complex scripts
                    source_via_bash(&resolved_path, state)
                }
            }
        }
        Err(e) => {
            crate::io_guard::diagnostic(format_args!("jsh: source: {}: {}", resolved_path, e));
            1
        }
    };
    state.return_depth -= 1;

    state.leave_source_frame();
    state.call_stack.line_offset = saved_offset;

    result
}

fn builtin_eval(args: &[String], state: &mut ShellState) -> i32 {
    if args.is_empty() {
        return 0;
    }

    // A single argument already contains the entire program.
    let joined;
    let input = if let [arg] = args {
        arg.as_str()
    } else {
        joined = args.join(" ");
        &joined
    };

    // Parse and execute the input. Its first line is the line `eval` is on.
    match parser::parse_shared(input) {
        Ok(commands) => {
            let line = state.call_stack.lineno();
            let nested_offset = state.call_stack.nested_line_offset();
            let saved_offset = std::mem::replace(&mut state.call_stack.line_offset, nested_offset);
            let status = crate::executor::execute_nested_program(&commands, state);
            state.call_stack.line_offset = saved_offset;
            state.call_stack.set_lineno(line);
            status
        }
        Err(e) => {
            eprintln!("jsh: eval: parse error: {}", e);
            2
        }
    }
}

/// Upper bound on the bytes a single `read` collects. Input such as
/// `read -d '' < /dev/zero` never reaches its delimiter; failing loudly
/// beats exhausting memory.
const MAX_READ_BYTES: usize = 256 * 1024 * 1024;

const READ_USAGE: &str = "read: usage: read [-Eers] [-a array] [-d delim] [-i text] [-n nchars] [-N nchars] [-p prompt] [-t timeout] [-u fd] [name ...]";

/// Parsed `read` options.
struct ReadOptions {
    byte_locale: bool,
    raw: bool,
    silent: bool,
    prompt: Option<String>,
    timeout: Option<std::time::Duration>,
    /// `-n`/`-N` character count; `exact` is `-N`, which ignores the
    /// delimiter and does no field splitting.
    count: Option<usize>,
    exact: bool,
    /// The record delimiter; `-d ''` is NUL.
    delimiter: char,
    array: Option<String>,
    fd: std::os::fd::RawFd,
}

// Bash accepts a signed decimal (including -0) with leading C whitespace.
// Only spaces and tabs may follow the number.
fn parse_signed_decimal(value: &str) -> Option<i64> {
    value
        .trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r'])
        .trim_end_matches([' ', '\t'])
        .parse::<i64>()
        .ok()
}

fn parse_read_count(value: &str) -> Option<u32> {
    parse_signed_decimal(value)?.try_into().ok()
}

/// `read`'s options, which may cluster (`-rn 2`) or carry their value in the
/// same word (`-d,`, `-n2`), as with bash's getopt. Returns the options and
/// the index of the first name, or the exit status for a usage error.
fn parse_read_options(args: &[String], state: &ShellState) -> Result<(ReadOptions, usize), i32> {
    let mut options = ReadOptions {
        byte_locale: crate::printf::byte_locale(|name| state.get_var(name)),
        raw: false,
        silent: false,
        prompt: None,
        timeout: None,
        count: None,
        exact: false,
        delimiter: '\n',
        array: None,
        fd: 0,
    };
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        if arg == "--help" {
            builtin_help(&["read".to_owned()], state);
            return Err(2);
        }
        if arg == "--" {
            index += 1;
            break;
        }
        let Some(flags) = arg.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            break;
        };
        index += 1;
        for (at, flag) in flags.char_indices() {
            match flag {
                'r' => options.raw = true,
                's' => options.silent = true,
                // Readline editing (-e or Bash 5.3 -E) and initial text (-i)
                // have no effect on nonterminal input. jsh's terminal read
                // currently also uses the ordinary read loop.
                'e' | 'E' => {}
                'a' | 'd' | 'i' | 'n' | 'N' | 'p' | 't' | 'u' => {
                    let attached = &flags[at + flag.len_utf8()..];
                    let value = if !attached.is_empty() {
                        attached
                    } else if let Some(next) = args.get(index) {
                        index += 1;
                        next.as_str()
                    } else {
                        eprintln!("jsh: read: -{flag}: option requires an argument");
                        eprintln!("{READ_USAGE}");
                        return Err(2);
                    };
                    match flag {
                        'a' => options.array = Some(value.to_owned()),
                        'd' if options.byte_locale => {
                            options.delimiter = char::from(value.bytes().next().unwrap_or(0))
                        }
                        'd' => options.delimiter = value.chars().next().unwrap_or('\0'),
                        'i' => {}
                        'p' => options.prompt = Some(value.to_owned()),
                        'n' | 'N' => {
                            match parse_read_count(value).and_then(|n| i32::try_from(n).ok()) {
                                Some(count) => {
                                    options.count = Some(count as usize);
                                    // -N disables delimiter checks for the rest of this read.
                                    options.exact |= flag == 'N';
                                }
                                None => {
                                    eprintln!("jsh: read: {value}: invalid number");
                                    return Err(1);
                                }
                            }
                        }
                        't' => match parse_read_timeout(value) {
                            Some(timeout) => options.timeout = Some(timeout),
                            None => {
                                eprintln!("jsh: read: {value}: invalid timeout specification");
                                return Err(1);
                            }
                        },
                        _ => match parse_read_count(value).and_then(|n| i32::try_from(n).ok()) {
                            Some(fd) => options.fd = fd,
                            _ => {
                                eprintln!(
                                    "jsh: read: {value}: invalid file descriptor specification"
                                );
                                return Err(1);
                            }
                        },
                    }
                    break;
                }
                _ => {
                    eprintln!("jsh: read: -{flag}: invalid option");
                    eprintln!("{READ_USAGE}");
                    return Err(2);
                }
            }
        }
    }
    Ok((options, index))
}

/// `read -a`, `compgen -V` and `mapfile` require a writable indexed array. Resolve
/// namerefs before clearing anything, especially element references.
fn read_array_target(builtin: &str, name: &str, state: &mut ShellState) -> Result<String, i32> {
    use crate::variables::VarAttrs;
    if !crate::environment::is_valid_identifier(name) {
        crate::io_guard::diagnostic(format_args!(
            "jsh: {builtin}: `{name}': not a valid identifier"
        ));
        return Err(1);
    }
    let target = state.resolve_nameref(name).map_err(|message| {
        crate::io_guard::diagnostic(format_args!("jsh: {builtin}: {message}"));
        1
    })?;
    let name = target.name;
    if let Some(index) = target.subscript {
        crate::io_guard::diagnostic(format_args!(
            "jsh: {builtin}: `{name}[{index}]': not a valid identifier"
        ));
        return Err(1);
    }
    if let Some(var) = state.find_variable(&name) {
        if var.attrs.contains(VarAttrs::READONLY) {
            crate::io_guard::diagnostic(format_args!("jsh: {name}: readonly variable"));
            return Err(1);
        }
        if var.is_assoc() {
            crate::io_guard::diagnostic(format_args!(
                "jsh: {builtin}: {name}: not an indexed array"
            ));
            return Err(1);
        }
        // With an unbound nameref the destination is the declaration itself.
        if var.attrs.contains(VarAttrs::NAMEREF) {
            crate::io_guard::diagnostic(format_args!(
                "jsh: warning: {name}: removing nameref attribute"
            ));
            state.set_attrs(&name, VarAttrs::NONE, VarAttrs::NAMEREF);
        }
    }
    Ok(name)
}

fn builtin_read(args: &[String], state: &mut ShellState) -> i32 {
    let (options, first_name) = match parse_read_options(args, state) {
        Ok(parsed) => parsed,
        Err(status) => return status,
    };
    let names = &args[first_name..];
    // Bash validates the first name before reading. Later targets (and
    // the -a array) are checked when their assignments are reached.
    if let Some(bad) = names.first().filter(|name| variable_target(name).is_none()) {
        eprintln!("jsh: read: `{bad}': not a valid identifier");
        return 1;
    }
    let fd = options.fd;
    // SAFETY: F_GETFD only queries the descriptor's flags.
    if unsafe { nix::libc::fcntl(fd, nix::libc::F_GETFD) } < 0 {
        let error = std::io::Error::last_os_error();
        eprintln!(
            "jsh: read: {fd}: invalid file descriptor: {}",
            os_error_text(&error)
        );
        return 1;
    }

    if options.timeout == Some(std::time::Duration::ZERO) {
        return poll_read_fd(fd, 0).map_or_else(|status| status, |ready| if ready { 0 } else { 1 });
    }
    // Only an explicit -t 0 probes readiness. A zero or invalid TMOUT
    // leaves read blocking, and any explicit -t overrides the variable.
    let timeout = options.timeout.or_else(|| {
        state
            .get_var("TMOUT")
            .and_then(parse_read_timeout)
            .filter(|duration| !duration.is_zero())
    });
    // Like Bash, positive timeouts have no effect on regular files.
    // This also keeps timed file reads on the buffered record path.
    let timeout = timeout.filter(|_| {
        // SAFETY: F_GETFD above validated fd, which remains open here.
        let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
        !nix::sys::stat::fstat(fd)
            .is_ok_and(|stat| stat.st_mode & nix::libc::S_IFMT == nix::libc::S_IFREG)
    });
    let deadline = match timeout {
        Some(timeout) => match std::time::Instant::now().checked_add(timeout) {
            Some(deadline) => Some(deadline),
            None => {
                eprintln!("jsh: read: invalid timeout specification");
                return 1;
            }
        },
        None => None,
    };

    // Character counts and custom delimiters must not wait for Enter.
    // Apply the mode before printing a prompt so a fast reply to a silent
    // read cannot be echoed by the terminal.
    let immediate = options.count.is_some_and(|n| n > 0) || options.delimiter != '\n';
    // SAFETY: isatty only inspects the descriptor.
    let terminal = (immediate || options.silent || options.prompt.is_some())
        && unsafe { nix::libc::isatty(fd) } == 1;
    let mode_guard = if terminal && (immediate || options.silent) {
        match ReadTerminalGuard::apply(fd, immediate, options.silent) {
            Ok(guard) => Some(guard),
            Err(error) => {
                eprintln!("jsh: read: cannot set terminal mode: {error}");
                return 1;
            }
        }
    } else {
        None
    };
    if let (Some(prompt), true) = (&options.prompt, terminal) {
        use std::io::Write;
        eprint!("{prompt}");
        std::io::stderr().flush().ok();
    }
    // A background job, subshell or sibling pipeline stage can be reading
    // the same open file description. Rewinding a block would race it.
    // Even a disowned job may still be using an inherited descriptor.
    let may_share_offset = state.in_subshell
        || state.last_bg_pid.is_some()
        || !state.jobs.jobs.is_empty()
        || state.shell_opts.lastpipe;
    let result = read_input(&options, deadline, may_share_offset);
    drop(mode_guard);
    // EOF assigns a partial line. An I/O error must leave every target intact.
    let (input, status) = match result {
        Ok(result) => result,
        Err(error) => {
            eprintln!("jsh: read: read error: {fd}: {}", os_error_text(&error));
            return 1;
        }
    };

    if status != 0 && status != 1 && status != READ_TIMEOUT_STATUS {
        // An error or a signal: nothing is assigned.
        return status;
    }

    if names.is_empty() && options.array.is_none() {
        // REPLY gets the line as read: escapes removed, nothing trimmed.
        return if assign_read_field("REPLY", &input.text, state) {
            status
        } else {
            1
        };
    }
    // -N disables splitting. Capture IFS once because an assignment can
    // itself modify IFS before the next field is processed.
    let ifs = if options.exact {
        String::new()
    } else {
        state.get_var("IFS").unwrap_or(" \t\n").to_owned()
    };
    if let Some(array) = &options.array {
        // Bash checks the destination type after consuming the line.
        let array = match read_array_target("read", array, state) {
            Ok(array) => array,
            Err(status) => return status,
        };
        let fields = input
            .fields(&ifs, options.byte_locale)
            .map(|field| String::from_utf8_lossy(field).into_owned())
            .collect();
        state.set_array(&array, fields);
    } else if let Some((last, leading)) = names.split_last() {
        let assigned = if ifs.is_empty() && leading.is_empty() {
            assign_read_field(last, &input.text, state)
        } else {
            let mut fields = input.fields(&ifs, options.byte_locale);
            for name in leading {
                if !assign_read_field(name, fields.next().unwrap_or_default(), state) {
                    return 1;
                }
            }
            assign_read_field(last, fields.remainder(), state)
        };
        if !assigned {
            return 1;
        }
    }
    status
}

/// In a byte locale a counted read or field split may stop inside UTF-8.
/// As for printf -v, retain the original bytes on plain scalar bindings.
fn assign_read_field(name: &str, field: &[u8], state: &mut ShellState) -> bool {
    let text = String::from_utf8_lossy(field);
    if !assign_target(name, &text, state) {
        return false;
    }
    if matches!(text, std::borrow::Cow::Owned(_)) && !name.contains('[') {
        state.preserve_printf_bytes(name, &text, field);
    }
    true
}

/// A backslash-escaped character cannot separate fields. The escape
/// flags are indexed by byte and stop after the last escape.
#[derive(Default)]
struct ReadLine {
    text: Vec<u8>,
    escaped: Vec<bool>,
}

impl ReadLine {
    fn push(&mut self, c: char, byte_locale: bool) {
        if byte_locale || c.is_ascii() {
            self.text.push(c as u8);
        } else {
            self.text
                .extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
        }
    }

    fn fields<'a>(&'a self, ifs: &'a str, byte_locale: bool) -> ReadFields<'a> {
        let mut fields = ReadFields {
            line: self,
            ifs,
            byte_locale,
            at: 0,
        };
        fields.skip_whitespace();
        fields
    }

    fn is_escaped(&self, offset: usize) -> bool {
        self.escaped.get(offset).copied().unwrap_or(false)
    }
}

struct ReadFields<'a> {
    line: &'a ReadLine,
    ifs: &'a str,
    byte_locale: bool,
    at: usize,
}

impl<'a> ReadFields<'a> {
    fn is_whitespace(&self, c: u8) -> bool {
        matches!(c, b' ' | b'\t' | b'\n') && self.ifs.as_bytes().contains(&c)
    }

    fn skip_whitespace(&mut self) {
        while let Some(&c) = self.line.text.get(self.at) {
            if !self.is_whitespace(c) || self.line.is_escaped(self.at) {
                break;
            }
            self.at += 1;
        }
    }

    fn separator_width(&self, at: usize) -> Option<usize> {
        let rest = &self.line.text[at..];
        let &first = rest.first()?;
        if self.line.is_escaped(at) {
            return None;
        }
        if self.byte_locale || first.is_ascii() || self.ifs.is_ascii() {
            return self.ifs.as_bytes().contains(&first).then_some(1);
        }
        self.ifs.chars().find_map(|c| {
            let mut buffer = [0; 4];
            let encoded = c.encode_utf8(&mut buffer);
            rest.starts_with(encoded.as_bytes())
                .then_some(encoded.len())
        })
    }

    fn field_len(&self, text: &[u8]) -> usize {
        if self.ifs.is_empty() {
            return text.len();
        }
        // Past the last escape we can search short separator sets directly.
        if text.len() >= 16 && self.at >= self.line.escaped.len() {
            let sep = self.ifs.as_bytes();
            if sep.len() <= 3 && (self.byte_locale || sep.is_ascii()) {
                return match *sep {
                    [a] => memchr::memchr(a, text),
                    [a, b] => memchr::memchr2(a, b, text),
                    [a, b, c] => memchr::memchr3(a, b, c, text),
                    _ => None,
                }
                .unwrap_or(text.len());
            }
        }
        (0..text.len())
            .find(|offset| self.separator_width(self.at + offset).is_some())
            .unwrap_or(text.len())
    }

    /// The last name keeps inner separators but loses trailing IFS
    /// whitespace. A single field also loses its separator (`IFS=, read a`
    /// with input `x,` gives `x`).
    fn remainder(mut self) -> &'a [u8] {
        let start = self.at;
        let field = self.next().unwrap_or_default();
        if self.at == self.line.text.len() {
            return field;
        }
        // When the last name spans multiple fields Bash trims IFS
        // whitespace after dequoting, even a final backslash-escaped space.
        let mut rest = &self.line.text[start..];
        while rest.last().is_some_and(|&byte| self.is_whitespace(byte)) {
            rest = &rest[..rest.len() - 1];
        }
        rest
    }
}

impl<'a> Iterator for ReadFields<'a> {
    type Item = &'a [u8];

    /// Bash's get_word_from_string consumes a field, surrounding IFS
    /// whitespace and at most one non-whitespace separator.
    fn next(&mut self) -> Option<Self::Item> {
        let text = &self.line.text[self.at..];
        if text.is_empty() {
            return None;
        }
        let end = self.field_len(text);
        self.at += end;
        self.skip_whitespace();
        if let Some(width) = self.separator_width(self.at) {
            self.at += width;
            self.skip_whitespace();
        }
        Some(&text[..end])
    }
}

/// Read one record: up to the delimiter (unless `-N`), `count` characters, end
/// of input, the deadline, or a signal. Without `-r`, a backslash escapes the
/// next character and a backslash-newline pair disappears. Returns the
/// characters read and the status: 0, 1 at end of input, 142 on timeout, or
/// another status for an error or signal.
fn read_input(
    options: &ReadOptions,
    deadline: Option<std::time::Instant>,
    may_share_offset: bool,
) -> std::io::Result<(ReadLine, i32)> {
    if options.count == Some(0) {
        // Bash probes the descriptor with a zero-byte read and still
        // assigns the empty string on failure.
        // SAFETY: builtin_read validated the descriptor for this call.
        let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(options.fd) };
        let status = i32::from(nix::unistd::read(fd, &mut []).is_err());
        return Ok((ReadLine::default(), status));
    }
    // A regular file can be read in blocks. Drop the reader here, before
    // any assignments can invoke shell code that reads the same descriptor.
    // Short counted reads cost less than probing and rewinding the file.
    // Larger counts use the same character decoder over buffered bytes.
    if !may_share_offset && deadline.is_none() && options.count.is_none_or(|n| n >= 16) {
        // SAFETY: builtin_read validated the descriptor for this call.
        let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(options.fd) };
        if let Some(mut reader) = crate::stream::RecordReader::for_read(fd) {
            let (input, status) = if options.count.is_none()
                && options.raw
                && (options.byte_locale || options.delimiter.is_ascii())
            {
                read_raw_record(
                    &mut reader,
                    options.delimiter as u8,
                    MAX_READ_BYTES,
                    options.byte_locale,
                )?
            } else {
                read_chars(options, || reader.next_byte())?
            };
            return Ok((input, crate::signal::pending_status().unwrap_or(status)));
        }
    }
    read_chars(options, || {
        let mut byte = [0];
        let n = read_fd_interruptibly(options.fd, &mut byte, deadline)?;
        Ok((n != 0).then_some(byte[0]))
    })
}

/// With -r and an ASCII delimiter, record boundaries can be found on
/// bytes before decoding. The reader rewinds any tail on drop.
fn read_raw_record(
    reader: &mut crate::stream::RecordReader,
    delimiter: u8,
    limit: usize,
    byte_locale: bool,
) -> std::io::Result<(ReadLine, i32)> {
    let decode = |bytes: &[u8]| {
        let mut text = if byte_locale {
            bytes.to_vec()
        } else {
            String::from_utf8_lossy(bytes).into_owned().into_bytes()
        };
        if delimiter != 0 && memchr::memchr(0, bytes).is_some() {
            text.retain(|&c| c != 0);
        }
        ReadLine {
            text,
            escaped: Vec::new(),
        }
    };
    Ok(match reader.next_record_bounded(delimiter, limit) {
        Ok(Some(bytes)) => match bytes.strip_suffix(&[delimiter]) {
            Some(line) => (decode(line), 0),
            None => (decode(bytes), 1),
        },
        Ok(None) => (ReadLine::default(), 1),
        Err(error) => {
            // The record scanner commits only complete records. A shell
            // read consumes the prefix even on failure, including the byte
            // that proved the record too long.
            let consumed = reader.buffer().len().min(limit.saturating_add(1));
            let result = match error {
                RecordReadError::Signal(status) => (ReadLine::default(), status),
                RecordReadError::Io(error) => {
                    reader.consume(consumed);
                    return Err(error);
                }
                RecordReadError::Limit => {
                    eprintln!("jsh: read: input exceeds {limit} bytes");
                    (decode(&reader.buffer()[..consumed.min(limit)]), 1)
                }
            };
            reader.consume(consumed);
            result
        }
    })
}

#[test]
fn raw_read_over_limit_consumes_the_overflow_byte_once() {
    use std::io::{Seek, Write};
    use std::os::fd::AsFd;

    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"abcXtail\n").unwrap();
    file.rewind().unwrap();
    let mut reader = crate::stream::RecordReader::for_read(file.as_fd()).unwrap();
    let (line, status) = read_raw_record(&mut reader, b'\n', 3, false).unwrap();
    assert_eq!((line.text.as_slice(), status), (b"abc".as_slice(), 1));
    let (line, status) = read_raw_record(&mut reader, b'\n', 5, false).unwrap();
    assert_eq!((line.text.as_slice(), status), (b"tail".as_slice(), 0));
}

fn read_chars(
    options: &ReadOptions,
    mut next: impl FnMut() -> Result<Option<u8>, RecordReadError>,
) -> std::io::Result<(ReadLine, i32)> {
    let mut line = ReadLine::default();
    let mut count = 0usize;
    let mut pending_byte = None;
    let mut bytes_read = 0usize;
    let mut escape_pending = false;
    let status = loop {
        if options.count == Some(count) {
            break 0;
        }
        let input = if options.byte_locale {
            next().map(|byte| byte.map(|b| (char::from(b), 1)))
        } else {
            read_char(&mut next, &mut pending_byte)
        };
        let c = match input {
            Ok(Some((c, width))) => {
                bytes_read += width;
                c
            }
            Ok(None) => break 1,
            Err(RecordReadError::Signal(status)) => break status,
            Err(RecordReadError::Io(error)) => return Err(error),
            Err(RecordReadError::Limit) => break 1,
        };
        if bytes_read > MAX_READ_BYTES {
            eprintln!("jsh: read: input exceeds {MAX_READ_BYTES} bytes");
            break 1;
        }
        if escape_pending {
            escape_pending = false;
            // A backslash-newline is a line continuation.
            if c != '\n' {
                line.escaped.resize(line.text.len(), false);
                line.escaped.push(true);
                line.push(c, options.byte_locale);
                count += 1;
            }
            continue;
        }
        if c == '\\' && !options.raw {
            escape_pending = true;
            continue;
        }
        if c == options.delimiter && !options.exact {
            break 0;
        }
        // Unescaped NULs neither enter shell variables nor consume
        // character counts. -d '' already stopped at the delimiter above.
        if c != '\0' {
            line.push(c, options.byte_locale);
            count += 1;
        }
    };
    if !line.escaped.is_empty() {
        // A backslash-quoted NUL counts as a character but terminates the
        // shell string. The remaining input was consumed normally.
        if let Some(end) = memchr::memchr(0, &line.text) {
            line.text.truncate(end);
        }
    }
    Ok((line, status))
}

/// Read one character. Both file and pipe paths use the same UTF-8 rules.
/// A byte that does not start valid UTF-8 counts as one character and reads
/// as U+FFFD. Returns the character and its width in bytes, or `None` at end
/// of input.
fn read_char(
    next: &mut impl FnMut() -> Result<Option<u8>, RecordReadError>,
    pending: &mut Option<u8>,
) -> Result<Option<(char, usize)>, RecordReadError> {
    let first = match pending.take() {
        Some(byte) => byte,
        None => match next()? {
            Some(byte) => byte,
            None => return Ok(None),
        },
    };
    let width = match first {
        0x00..=0x7f => return Ok(Some((first as char, 1))),
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return Ok(Some((char::REPLACEMENT_CHARACTER, 1))),
    };
    let mut buffer = [first, 0, 0, 0];
    let mut filled = 1;
    while filled < width {
        let Some(byte) = next()? else { break };
        if byte & 0xc0 != 0x80 {
            // The following byte may itself delimit this record.
            *pending = Some(byte);
            break;
        }
        buffer[filled] = byte;
        filled += 1;
    }
    let c = std::str::from_utf8(&buffer[..filled])
        .ok()
        .and_then(|text| text.chars().next())
        .unwrap_or(char::REPLACEMENT_CHARACTER);
    Ok(Some((c, filled)))
}

/// Restore the original mode and control characters even on timeout or signal.
struct ReadTerminalGuard {
    fd: std::os::fd::RawFd,
    original: nix::sys::termios::Termios,
}

impl ReadTerminalGuard {
    fn apply(fd: std::os::fd::RawFd, immediate: bool, silent: bool) -> nix::Result<Self> {
        use nix::sys::termios::{
            tcgetattr, tcsetattr, LocalFlags, SetArg, SpecialCharacterIndices,
        };

        // SAFETY: the descriptor is only borrowed for these two calls.
        let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
        let original = tcgetattr(borrowed)?;
        let mut mode = original.clone();
        if immediate {
            mode.local_flags.remove(LocalFlags::ICANON);
            mode.control_chars[SpecialCharacterIndices::VMIN as usize] = 1;
            mode.control_chars[SpecialCharacterIndices::VTIME as usize] = 0;
        }
        if silent {
            mode.local_flags
                .remove(LocalFlags::ECHO | LocalFlags::ECHONL);
        }
        tcsetattr(borrowed, SetArg::TCSANOW, &mode)?;
        Ok(Self { fd, original })
    }
}

impl Drop for ReadTerminalGuard {
    fn drop(&mut self) {
        // SAFETY: the descriptor outlives the read that created the guard.
        let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(self.fd) };
        let _ = nix::sys::termios::tcsetattr(
            borrowed,
            nix::sys::termios::SetArg::TCSANOW,
            &self.original,
        );
    }
}

const READ_TIMEOUT_STATUS: i32 = 128 + nix::libc::SIGALRM;

fn parse_read_timeout(value: &str) -> Option<std::time::Duration> {
    let number = value.strip_prefix(['+', '-']).unwrap_or(value);
    if number.is_empty()
        || !number.bytes().any(|byte| byte.is_ascii_digit())
        || number.bytes().filter(|&byte| byte == b'.').count() > 1
        || !number
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
    {
        return None;
    }
    let nonzero = number
        .bytes()
        .any(|byte| byte.is_ascii_digit() && byte != b'0');
    if value.starts_with('-') && nonzero {
        return None;
    }
    let seconds = value.parse::<f64>().ok()?;
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    let duration = std::time::Duration::try_from_secs_f64(seconds).ok()?;
    Some(if nonzero && duration.is_zero() {
        std::time::Duration::from_nanos(1)
    } else {
        duration
    })
}

fn poll_read_fd(fd: std::os::fd::RawFd, timeout_ms: i32) -> Result<bool, i32> {
    if let Some(status) = crate::signal::pending_status() {
        return Err(status);
    }
    let mut descriptor = nix::libc::pollfd {
        fd,
        events: nix::libc::POLLIN,
        revents: 0,
    };
    let result = unsafe { nix::libc::poll(&mut descriptor, 1, timeout_ms) };
    if let Some(status) = crate::signal::pending_status() {
        return Err(status);
    }
    if result < 0 {
        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            // The caller recomputes the remaining absolute deadline.
            return Ok(false);
        }
        return Err(1);
    }
    if descriptor.revents & (nix::libc::POLLERR | nix::libc::POLLNVAL) != 0 {
        return Err(1);
    }
    Ok(descriptor.revents & (nix::libc::POLLIN | nix::libc::POLLHUP) != 0)
}

/// Read only the requested bytes from `fd`. A buffered reader may prefetch
/// bytes past a delimiter/count, hiding input from the next external command
/// that inherits the same descriptor.
fn read_fd_interruptibly(
    fd: std::os::fd::RawFd,
    buffer: &mut [u8],
    deadline: Option<std::time::Instant>,
) -> Result<usize, RecordReadError> {
    loop {
        if let Some(status) = crate::signal::pending_status() {
            return Err(RecordReadError::Signal(status));
        }
        if let Some(deadline) = deadline {
            let now = std::time::Instant::now();
            if now >= deadline {
                return Err(RecordReadError::Signal(READ_TIMEOUT_STATUS));
            }
            let remaining = deadline.duration_since(now);
            let millis = remaining
                .as_millis()
                .saturating_add(u128::from(remaining.subsec_nanos() % 1_000_000 != 0));
            if !poll_read_fd(fd, millis.min(100) as i32).map_err(RecordReadError::Signal)? {
                continue;
            }
            if std::time::Instant::now() >= deadline {
                return Err(RecordReadError::Signal(READ_TIMEOUT_STATUS));
            }
        }
        let borrowed = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
        match nix::unistd::read(borrowed, buffer) {
            Ok(read) => return Ok(read),
            Err(nix::errno::Errno::EINTR) => {
                if let Some(status) = crate::signal::pending_status() {
                    return Err(RecordReadError::Signal(status));
                }
            }
            Err(error) => return Err(RecordReadError::Io(error.into())),
        }
    }
}

fn builtin_test(name: &str, args: &[String], state: &mut ShellState) -> i32 {
    run_test(name, args, Some(state)).expect("a stateful test always returns a status")
}

/// Standalone invocations can decide small, fully expanded tests without
/// importing the environment. Compound expressions and shell predicates
/// defer to the stateful path before touching any operand with side effects.
fn run_test(name: &str, args: &[String], mut state: Option<&mut ShellState>) -> Option<i32> {
    // Only `[` has a closing delimiter. A literal `]` remains ordinary data
    // for `test`, and for `[` everywhere except its final argument.
    let args = if name == "[" {
        match args.split_last() {
            Some((last, rest)) if last == "]" => rest,
            _ => {
                eprintln!("jsh: [: missing ']'");
                return Some(2);
            }
        }
    } else {
        args
    };
    // POSIX gives the first four arities special rules. Keep the borrowed
    // arguments for those forms on the stack, including in loops.
    let mut short = [""; 4];
    let long;
    let words = if args.len() <= short.len() {
        for (slot, arg) in short.iter_mut().zip(args) {
            *slot = arg.as_str();
        }
        &short[..args.len()]
    } else {
        state.as_ref()?;
        long = args.iter().map(String::as_str).collect::<Vec<_>>();
        long.as_slice()
    };
    let result = evaluate_test(words, state.as_deref_mut())?;
    if let Some(status) = state.and_then(crate::executor::report_expansion_error) {
        return Some(status);
    }
    Some(match result {
        TestResult::True => 0,
        TestResult::False => 1,
        TestResult::Error(message) => {
            eprintln!(
                "jsh: {name}: {}",
                message.as_deref().unwrap_or("invalid expression")
            );
            2
        }
    })
}

#[derive(Debug, Clone)]
enum TestResult {
    True,
    False,
    /// A malformed expression. The message, when present, names the
    /// offending operand the way bash does (`x: integer expression expected`).
    Error(Option<String>),
}

impl TestResult {
    fn from_bool(value: bool) -> Self {
        if value {
            Self::True
        } else {
            Self::False
        }
    }

    fn negate(self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            error @ Self::Error(_) => error,
        }
    }
}

fn evaluate_test(args: &[&str], state: Option<&mut ShellState>) -> Option<TestResult> {
    // Small-argument rules disambiguate strings that happen to be operators:
    // `test !` tests a nonempty string, and `test ! = !` compares strings.
    Some(match args {
        [] => TestResult::False,
        [value] => TestResult::from_bool(!value.is_empty()),
        ["!", rest] => TestResult::from_bool(rest.is_empty()),
        [op, operand] if state.is_none() => TestResult::from_bool(plain_unary_test(op, operand)?),
        [_, op, _] if is_test_binary_op(op) => parse_test_binary(args, 0).0,
        [left, "-a", right] => TestResult::from_bool(!left.is_empty() && !right.is_empty()),
        [left, "-o", right] => TestResult::from_bool(!left.is_empty() || !right.is_empty()),
        ["(", value, ")"] => TestResult::from_bool(!value.is_empty()),
        ["!", "!", _] => TestResult::Error(None),
        ["!", rest @ ..] if args.len() <= 4 => evaluate_test(rest, state)?.negate(),
        ["(", inner @ .., ")"] if args.len() == 4 => evaluate_test(inner, state)?,
        _ => {
            let (result, consumed) = parse_or_expr(args, 0, state?);
            if consumed == args.len() || matches!(result, TestResult::Error(_)) {
                result
            } else {
                TestResult::Error(None)
            }
        }
    })
}

fn is_test_binary_op(op: &str) -> bool {
    matches!(
        op,
        "=" | "=="
            | "!="
            | "<"
            | ">"
            | "-eq"
            | "-ne"
            | "-lt"
            | "-le"
            | "-gt"
            | "-ge"
            | "-nt"
            | "-ot"
            | "-ef"
    )
}

fn parse_or_expr(args: &[&str], idx: usize, state: &mut ShellState) -> (TestResult, usize) {
    let (mut left, mut new_idx) = parse_and_expr(args, idx, state);

    while state.expansion_error.is_none() && new_idx < args.len() && args[new_idx] == "-o" {
        new_idx += 1;
        let (right, next_idx) = parse_and_expr(args, new_idx, state);

        left = match (left, right) {
            (error @ TestResult::Error(_), _) | (_, error @ TestResult::Error(_)) => error,
            (TestResult::True, _) | (_, TestResult::True) => TestResult::True,
            (TestResult::False, TestResult::False) => TestResult::False,
        };
        new_idx = next_idx;
    }

    (left, new_idx)
}

fn parse_and_expr(args: &[&str], idx: usize, state: &mut ShellState) -> (TestResult, usize) {
    let (mut left, mut new_idx) = parse_primary(args, idx, state);

    while state.expansion_error.is_none() && new_idx < args.len() && args[new_idx] == "-a" {
        new_idx += 1;
        let (right, next_idx) = parse_primary(args, new_idx, state);

        left = match (left, right) {
            (error @ TestResult::Error(_), _) | (_, error @ TestResult::Error(_)) => error,
            (TestResult::False, _) | (_, TestResult::False) => TestResult::False,
            (TestResult::True, TestResult::True) => TestResult::True,
        };
        new_idx = next_idx;
    }

    (left, new_idx)
}

fn parse_primary(args: &[&str], idx: usize, state: &mut ShellState) -> (TestResult, usize) {
    if idx >= args.len() {
        return (TestResult::Error(None), idx);
    }

    // Binary comparisons take precedence over interpreting the left operand
    // as a unary operator or a negation token.
    if idx + 2 < args.len() && is_test_binary_op(args[idx + 1]) {
        return parse_test_binary(args, idx);
    }

    // Handle negation
    if args[idx] == "!" {
        let (result, new_idx) = parse_primary(args, idx + 1, state);
        return (result.negate(), new_idx);
    }

    // Handle parentheses
    if args[idx] == "(" {
        let (result, new_idx) = parse_or_expr(args, idx + 1, state);
        if new_idx < args.len() && args[new_idx] == ")" {
            return (result, new_idx + 1);
        }
        return (TestResult::Error(None), new_idx);
    }

    if idx + 1 < args.len() {
        if let Some(result) = unary_test(args[idx], args[idx + 1], true, state) {
            return (TestResult::from_bool(result), idx + 2);
        }
    }

    // A bare string may end at a logical operator or closing parenthesis.
    if idx + 1 == args.len() || matches!(args.get(idx + 1), Some(&"-a" | &"-o" | &")")) {
        return (TestResult::from_bool(!args[idx].is_empty()), idx + 1);
    }

    (TestResult::Error(None), idx)
}

fn parse_test_binary(args: &[&str], idx: usize) -> (TestResult, usize) {
    let (left, op, right) = (args[idx], args[idx + 1], args[idx + 2]);
    let result = match op {
        "=" | "==" => TestResult::from_bool(left == right),
        "!=" => TestResult::from_bool(left != right),
        "<" => TestResult::from_bool(left < right),
        ">" => TestResult::from_bool(left > right),
        "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
            match (decimal_integer(left), decimal_integer(right)) {
                (Some(a), Some(b)) => TestResult::from_bool(compare_integers(op, a, b)),
                (None, _) => {
                    TestResult::Error(Some(format!("{left}: integer expression expected")))
                }
                (_, None) => {
                    TestResult::Error(Some(format!("{right}: integer expression expected")))
                }
            }
        }
        _ => match binary_file_test(op, left, right) {
            Some(result) => TestResult::from_bool(result),
            None => TestResult::Error(None),
        },
    };
    (result, idx + 3)
}

/// Integer operand as Bash's `legal_number` reads it: optional
/// blanks around an optionally signed decimal number that fits in 64 bits.
/// `010` is ten here; only `[[ ]]` evaluates operands arithmetically.
fn decimal_integer(text: &str) -> Option<i64> {
    // strtoimax skips leading C whitespace. After the digits Bash only
    // skips horizontal blanks. A trailing newline is still an error.
    text.trim_start_matches([' ', '\t', '\n', '\r', '\x0b', '\x0c'])
        .trim_end_matches([' ', '\t'])
        .parse::<i64>()
        .ok()
}

fn compare_integers(op: &str, a: i64, b: i64) -> bool {
    match op {
        "-eq" => a == b,
        "-ne" => a != b,
        "-lt" => a < b,
        "-le" => a <= b,
        "-gt" => a > b,
        _ => a >= b,
    }
}

/// The unary primaries `test`, `[` and `[[ ]]` share. `None` means `op` is
/// not a unary operator, so the caller can treat it as an ordinary string.
fn unary_test(op: &str, operand: &str, expand_key: bool, state: &mut ShellState) -> Option<bool> {
    Some(match op {
        "-o" => set_option_is_known(operand) && shell_option_enabled(state, operand),
        "-v" => variable_is_set(operand, expand_key, state),
        "-R" => is_nameref(operand, state),
        _ => return plain_unary_test(op, operand),
    })
}

fn plain_unary_test(op: &str, operand: &str) -> Option<bool> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    // Everything except -h/-L follows symbolic links, like stat(2).
    let metadata = || std::fs::metadata(operand).ok();
    let mode_bit = |bit: u32| metadata().is_some_and(|m| m.permissions().mode() & bit != 0);
    Some(match op {
        "-n" => !operand.is_empty(),
        "-z" => operand.is_empty(),
        "-a" | "-e" => metadata().is_some(),
        "-f" => metadata().is_some_and(|m| m.is_file()),
        "-d" => metadata().is_some_and(|m| m.is_dir()),
        "-b" => metadata().is_some_and(|m| m.file_type().is_block_device()),
        "-c" => metadata().is_some_and(|m| m.file_type().is_char_device()),
        "-p" => metadata().is_some_and(|m| m.file_type().is_fifo()),
        "-S" => metadata().is_some_and(|m| m.file_type().is_socket()),
        "-h" | "-L" => is_symlink(operand),
        "-s" => metadata().is_some_and(|m| m.len() > 0),
        "-g" => mode_bit(0o2000),
        "-u" => mode_bit(0o4000),
        "-k" => mode_bit(0o1000),
        "-r" => is_readable(operand),
        "-w" => is_writable(operand),
        "-x" => is_executable(operand),
        "-O" => metadata().is_some_and(|m| m.uid() == nix::unistd::geteuid().as_raw()),
        "-G" => metadata().is_some_and(|m| m.gid() == nix::unistd::getegid().as_raw()),
        // Modified since it was last read.
        "-N" => {
            metadata().is_some_and(|m| (m.mtime(), m.mtime_nsec()) > (m.atime(), m.atime_nsec()))
        }
        "-t" => decimal_integer(operand)
            .and_then(|fd| i32::try_from(fd).ok())
            .is_some_and(|fd| {
                // SAFETY: libc's isatty accepts any integer descriptor and
                // returns 0 for invalid/closed ones. Do not construct a
                // BorrowedFd: user input need not name an open descriptor,
                // and -1 would panic before isatty could report EBADF.
                unsafe { nix::libc::isatty(fd) == 1 }
            }),
        _ => return None,
    })
}

/// `-nt`, `-ot` and `-ef`. A missing file is older than any existing one.
fn binary_file_test(op: &str, left: &str, right: &str) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;
    let left_meta = std::fs::metadata(left).ok();
    let right_meta = std::fs::metadata(right).ok();
    let mtime = |m: &std::fs::Metadata| (m.mtime(), m.mtime_nsec());
    Some(match op {
        "-nt" => match (&left_meta, &right_meta) {
            (Some(l), Some(r)) => mtime(l) > mtime(r),
            (Some(_), None) => true,
            _ => false,
        },
        "-ot" => match (&left_meta, &right_meta) {
            (Some(l), Some(r)) => mtime(l) < mtime(r),
            (None, Some(_)) => true,
            _ => false,
        },
        "-ef" => match (&left_meta, &right_meta) {
            (Some(l), Some(r)) => l.dev() == r.dev() && l.ino() == r.ino(),
            _ => false,
        },
        _ => return None,
    })
}

/// `-v NAME` and `-v NAME[SUBSCRIPT]` test presence, including empty
/// values. Look up the selected key directly, even for sparse arrays.
fn variable_is_set(name: &str, expand_key: bool, state: &mut ShellState) -> bool {
    use crate::variables::VarValue;
    if !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()) {
        return name
            .parse::<usize>()
            .is_ok_and(|n| n <= state.positional_params.len());
    }
    let Some((base, subscript)) = variable_target(name) else {
        return false;
    };
    // A reference to a single element is not itself an array. An
    // explicit subscript on it still has to run for its side effects.
    let target = is_nameref(base, state).then(|| state.resolve_nameref(base));
    let base = match &target {
        Some(Ok(reference)) if reference.subscript.is_none() => Some(reference.name.as_str()),
        Some(_) => None,
        None => Some(base),
    };
    let present = |state: &ShellState| {
        base.is_some_and(|name| state.is_dynamic_var(name) || state.get_var(name).is_some())
    };
    let Some(subscript) = subscript else {
        return present(state);
    };
    let var = base.and_then(|name| state.find_variable(name));
    if var.is_some_and(|v| v.is_assoc()) {
        // A quoted 'map[$key]' can defer its parameter until the lookup.
        // Never reparse an expanded key as shell or arithmetic code.
        let expanded;
        let key = if expand_key && simple_key_parameter(subscript) {
            expanded = crate::expand::expand_subscript_text(subscript, state);
            if expanded.is_empty() && state.expansion_error.is_none() {
                eprintln!("jsh: {name}: bad array subscript");
            }
            &expanded
        } else {
            subscript
        };
        let var = base.and_then(|name| state.find_variable(name));
        return matches!(var.map(|v| &v.value), Some(VarValue::Assoc(map)) if map.contains_key(key));
    }
    if matches!(subscript, "@" | "*") {
        return match var.map(|v| &v.value) {
            Some(VarValue::Indexed(array)) => !array.is_empty(),
            _ => present(state),
        };
    }
    // Even an unset indexed array evaluates its subscript. An assignment
    // inside it may change the array, so look up the element afterwards.
    let index = match state.eval_assignment_index(subscript) {
        Ok(index) => index,
        Err((message, kind)) => {
            state.raise_expansion_error(message, kind);
            return false;
        }
    };
    let var = base.and_then(|name| state.find_variable(name));
    if let Some(VarValue::Indexed(array)) = var.map(|v| &v.value) {
        if let Some(index) = array.resolve(index) {
            return array.get(index).is_some();
        }
    } else if index >= 0 {
        return index == 0 && present(state);
    }
    eprintln!("jsh: {}: bad array subscript", base.unwrap_or(name));
    false
}

fn simple_key_parameter(text: &str) -> bool {
    let Some(param) = text.strip_prefix('$') else {
        return false;
    };
    let name = param
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or(param);
    crate::environment::is_valid_identifier(name)
}

/// `-R NAME` tests the variable's own attributes without following a reference.
fn is_nameref(name: &str, state: &ShellState) -> bool {
    state
        .find_variable(name)
        .is_some_and(|var| var.attrs.contains(crate::variables::VarAttrs::NAMEREF))
}

fn is_symlink(path: &str) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

/// Permission probe shared by `test`/`[` and `[[ ]]`, so the two can never
/// disagree again (`[[ -x /etc/passwd ]]` used to be a plain existence check).
///
/// `-r`/`-w`/`-x` must answer for the EFFECTIVE user, like bash's `sh_eaccess`:
/// plain `access(2)` asks about the REAL uid, which is the wrong answer in a
/// setuid or `su`-style context. `faccessat(AT_EACCESS)` is the portable
/// spelling of `eaccess`, which nix only exposes on Linux/FreeBSD.
///
/// Root is the case worth naming: the kernel grants root R_OK/W_OK on every
/// file and X_OK whenever *any* execute bit is set, so `[[ -w /etc/passwd ]]`
/// is legitimately true for root and false for everyone else. Differential
/// tests against bash therefore have to run as the same user.
fn access_ok(path: &str, mode: nix::unistd::AccessFlags) -> bool {
    use nix::fcntl::AtFlags;
    use std::os::fd::BorrowedFd;
    // SAFETY: AT_FDCWD is a valid special descriptor for the *at syscalls and is
    // only borrowed for the duration of the call.
    let cwd = unsafe { BorrowedFd::borrow_raw(nix::libc::AT_FDCWD) };
    nix::unistd::faccessat(cwd, std::path::Path::new(path), mode, AtFlags::AT_EACCESS).is_ok()
}

fn is_readable(path: &str) -> bool {
    access_ok(path, nix::unistd::AccessFlags::R_OK)
}

fn is_writable(path: &str) -> bool {
    access_ok(path, nix::unistd::AccessFlags::W_OK)
}

fn is_executable(path: &str) -> bool {
    access_ok(path, nix::unistd::AccessFlags::X_OK)
}

/// Every `set -o` name bash knows, in the order bash lists them, paired with
/// its short flag letter. jsh enforces a subset (errexit, nounset, xtrace,
/// noglob, pipefail, globstar, vi/emacs); the rest are remembered in
/// `shell_opts.tracked_opts` so they are neither silently mistaken for
/// positional parameters nor lost across `eval "$(set +o)"`.
///
/// The trap handlers consult the tracked `errtrace` and `functrace` flags.
/// Remembered but not otherwise enforced today: allexport, braceexpand, hashall,
/// histexpand, history, ignoreeof, interactive-comments, keyword, monitor,
/// noclobber, noexec, nolog, notify, onecmd, physical, privileged,
/// verbose. Rejecting them instead would be worse: bash accepts them, so
/// `set -a` in a real script must not become a hard error.
pub(crate) const SET_OPTIONS: &[(&str, Option<char>)] = &[
    ("allexport", Some('a')),
    ("braceexpand", Some('B')),
    ("emacs", None),
    ("errexit", Some('e')),
    ("errtrace", Some('E')),
    ("functrace", Some('T')),
    ("globstar", None), // jsh extension: bash exposes globstar via shopt only
    ("hashall", Some('h')),
    ("histexpand", Some('H')),
    ("history", None),
    ("ignoreeof", None),
    ("interactive-comments", None),
    ("keyword", Some('k')),
    ("monitor", Some('m')),
    ("noclobber", Some('C')),
    ("noexec", Some('n')),
    ("noglob", Some('f')),
    ("nolog", None),
    ("notify", Some('b')),
    ("nounset", Some('u')),
    ("onecmd", Some('t')),
    ("physical", Some('P')),
    ("pipefail", None),
    ("posix", None),
    ("privileged", Some('p')),
    ("verbose", Some('v')),
    ("vi", None),
    ("xtrace", Some('x')),
];

const SET_USAGE: &str = "set: usage: set [-abefhkmnptuvxBCEHPT] [-o option-name] [--] [arg ...]";

pub(crate) fn set_option_name_for_flag(c: char) -> Option<&'static str> {
    SET_OPTIONS
        .iter()
        .find(|(_, flag)| *flag == Some(c))
        .map(|(name, _)| *name)
}

fn set_option_is_known(name: &str) -> bool {
    SET_OPTIONS.iter().any(|(n, _)| *n == name)
}

/// Apply one `set -o NAME` / `set +o NAME`.
pub(crate) fn apply_shell_option(state: &mut ShellState, name: &str, enable: bool) {
    match name {
        "errexit" => state.shell_opts.errexit = enable,
        "nounset" => state.shell_opts.nounset = enable,
        "xtrace" => state.shell_opts.xtrace = enable,
        "noclobber" => state.shell_opts.noclobber = enable,
        "pipefail" => state.shell_opts.pipefail = enable,
        "noglob" => state.shell_opts.noglob = enable,
        "globstar" => state.shell_opts.globstar = enable,
        "vi" => {
            state.editing_mode = if enable {
                crate::environment::EditingMode::Vi
            } else {
                crate::environment::EditingMode::Emacs
            }
        }
        "emacs" => {
            state.editing_mode = if enable {
                crate::environment::EditingMode::Emacs
            } else {
                crate::environment::EditingMode::Vi
            }
        }
        other => {
            state
                .shell_opts
                .tracked_opts
                .insert(other.to_string(), enable);
        }
    }
}

pub(crate) fn shell_option_enabled(state: &ShellState, name: &str) -> bool {
    match name {
        "errexit" => state.shell_opts.errexit,
        "nounset" => state.shell_opts.nounset,
        "xtrace" => state.shell_opts.xtrace,
        "noclobber" => state.shell_opts.noclobber,
        "pipefail" => state.shell_opts.pipefail,
        "noglob" => state.shell_opts.noglob,
        "globstar" => state.shell_opts.globstar,
        "vi" => state.editing_mode == crate::environment::EditingMode::Vi,
        "emacs" => state.editing_mode == crate::environment::EditingMode::Emacs,
        other => match state.shell_opts.tracked_opts.get(other) {
            Some(&enabled) => enabled,
            // Defaults for the options jsh only remembers, as bash reports them.
            None => match other {
                "braceexpand" | "hashall" | "interactive-comments" => true,
                "history" | "monitor" => state.interactive,
                _ => false,
            },
        },
    }
}

fn builtin_set(args: &[String], state: &mut ShellState) -> i32 {
    if args.is_empty() {
        for (name, _, var) in state.visible_variables() {
            if !crate::environment::is_valid_identifier(name) {
                continue;
            }
            if let Some(line) = crate::var_builtins::set_style_line(name, var) {
                println!("{}", line);
            }
        }
        return 0;
    }

    // Bash parses the whole option list before it changes anything: `set -e -q`
    // reports the bad option and leaves errexit OFF. Collect the requested
    // changes first, then apply them, so a typo cannot half-apply.
    let mut pending: Vec<(&'static str, bool)> = Vec::new();
    let mut list_long = false; // `set -o` with no name
    let mut list_short = false; // `set +o` with no name
    let mut operand_start: Option<usize> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        // `--` ends option parsing; the rest become the positional parameters
        // even when there is nothing left (`set --` clears them).
        if arg == "--" {
            operand_start = Some(i + 1);
            break;
        }
        // A lone `-` also ends option parsing and, as a bash special case,
        // turns xtrace and verbose off. A lone `+` just ends option parsing.
        if arg == "-" || arg == "+" {
            if arg == "-" {
                pending.push(("xtrace", false));
                pending.push(("verbose", false));
            }
            operand_start = Some(i + 1);
            break;
        }
        let mut chars = arg.chars();
        let sign = chars.next().unwrap_or(' ');
        if sign != '-' && sign != '+' {
            // First operand: everything from here on is a positional parameter.
            operand_start = Some(i);
            break;
        }
        let enable = sign == '-';
        // Short options cluster: `-euo` is `-e -u -o`.
        for c in chars {
            if c == 'o' {
                // `-o` takes the next word as the option name, but only when
                // that word is not itself an option; `set -o` alone lists.
                let next_is_name = args
                    .get(i + 1)
                    .map(|n| !n.starts_with('-') && !n.starts_with('+'))
                    .unwrap_or(false);
                if next_is_name {
                    i += 1;
                    let name = args[i].as_str();
                    if !set_option_is_known(name) {
                        eprintln!("jsh: set: {}: invalid option name", name);
                        return 2;
                    }
                    let canonical = SET_OPTIONS
                        .iter()
                        .find(|(n, _)| *n == name)
                        .map(|(n, _)| *n)
                        .unwrap();
                    pending.push((canonical, enable));
                } else if enable {
                    list_long = true;
                } else {
                    list_short = true;
                }
                continue;
            }
            match set_option_name_for_flag(c) {
                Some(name) => pending.push((name, enable)),
                None => {
                    // Loud failure, like bash. Never reinterpret an unknown
                    // flag as a positional parameter: that turned every
                    // `set -euo pipefail` into a silent no-op.
                    eprintln!("jsh: set: -{}: invalid option", c);
                    eprintln!("{}", SET_USAGE);
                    return 2;
                }
            }
        }
        i += 1;
    }

    for (name, enable) in pending {
        apply_shell_option(state, name, enable);
    }
    if list_long {
        for (name, _) in SET_OPTIONS {
            println!(
                "{:<15}\t{}",
                name,
                if shell_option_enabled(state, name) {
                    "on"
                } else {
                    "off"
                }
            );
        }
    }
    if list_short {
        for (name, _) in SET_OPTIONS {
            println!(
                "set {}o {}",
                if shell_option_enabled(state, name) {
                    "-"
                } else {
                    "+"
                },
                name
            );
        }
    }
    if let Some(start) = operand_start {
        state.positional_params = args[start..].to_vec();
        state.call_stack.parameters_replaced();
    }
    0
}

fn builtin_history(args: &[String]) -> i32 {
    let operands = match args.split_first() {
        Some((flag, rest)) if flag == "--" => rest,
        Some((flag, _)) if flag.starts_with('-') && flag != "-" => {
            eprintln!("jsh: history: {flag}: invalid option");
            eprintln!("history: usage: history [--] [N]");
            return 2;
        }
        _ => args,
    };
    let count = match operands {
        [] => usize::MAX,
        [value] => match decimal_integer(value) {
            Some(0) => return 0,
            Some(n) => usize::try_from(n.unsigned_abs()).unwrap_or(usize::MAX),
            None => {
                eprintln!("jsh: history: {value}: numeric argument required");
                return 1;
            }
        },
        _ => {
            eprintln!("jsh: history: too many arguments");
            return 1;
        }
    };

    // Keep the numbering of the full retained history, including when
    // invalid records were skipped and a multiline command occupies one slot.
    let history = crate::history::History::new(usize::MAX);
    let start = history.len().saturating_sub(count);
    let result = write_value_builtin_output(ValuePipeStage::default(), false, |out| {
        for (i, entry) in history.iter().enumerate().skip(start) {
            writeln!(out, "{:5}  {}", i + 1, entry.command)?;
        }
        Ok(())
    });
    if let Err(error) = result {
        eprintln!("jsh: history: write error: {error}");
        return 1;
    }
    0
}

/// Upper bound on what `printf -v` collects in memory. Streaming output has
/// no such limit, but a variable has to hold the whole result at once, and a
/// format repeated over many arguments with wide fields could otherwise grow
/// without bound.
const MAX_PRINTF_VAR_BYTES: usize = 64 * 1024 * 1024;

/// A `Write` sink for `printf -v` that refuses to grow past its limit.
struct BoundedBuffer {
    bytes: Vec<u8>,
    limit: usize,
}

impl std::io::Write for BoundedBuffer {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        if self.bytes.len().saturating_add(data.len()) > self.limit {
            return Err(std::io::Error::other(format!(
                "-v: output exceeds {} bytes",
                self.limit
            )));
        }
        self.bytes.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Split `name[subscript]` into its parts; a plain name has no subscript.
/// `None` when the text is neither a valid name nor a valid element reference.
fn variable_target(target: &str) -> Option<(&str, Option<&str>)> {
    let (name, subscript) = match target.find('[') {
        Some(open) if target.ends_with(']') && open + 1 < target.len() - 1 => {
            (&target[..open], Some(&target[open + 1..target.len() - 1]))
        }
        Some(_) => return None,
        None => (target, None),
    };
    crate::environment::is_valid_identifier(name).then_some((name, subscript))
}

/// Assign to a variable or array element named by a builtin's operand (`read
/// 'a[1]'`, `printf -v 'a[1]'`), exactly as the assignment `a[1]=value` would.
fn assign_target(target: &str, value: &str, state: &mut ShellState) -> bool {
    match variable_target(target) {
        Some((name, Some(subscript))) => state.assign_element(name, subscript, value, false),
        Some((name, None)) => state.assign_scalar(name, value, false),
        None => {
            eprintln!("jsh: `{target}': not a valid identifier");
            false
        }
    }
}

fn builtin_printf(args: &[String], state: &mut ShellState, raw: &crate::expand::ByteArgs) -> i32 {
    let mut target: Option<String> = None;
    let mut args = args;
    while let Some(option) = args.first() {
        if option == "--" {
            args = &args[1..];
            break;
        }
        if option == "-v" {
            let Some(name) = args.get(1) else {
                eprintln!("jsh: printf: -v: option requires an argument");
                eprintln!("printf: usage: printf [-v var] format [arguments]");
                return 2;
            };
            target = Some(name.clone());
            args = &args[2..];
        } else if let Some(name) = option.strip_prefix("-v") {
            target = Some(name.to_string());
            args = &args[1..];
        } else if option.starts_with('-') && option.len() > 1 {
            eprintln!(
                "jsh: printf: {option}: invalid option; use -- before a format beginning with '-'"
            );
            eprintln!("printf: usage: printf [-v var] format [arguments]");
            return 2;
        } else {
            break;
        }
    }
    if let Some(name) = &target {
        if variable_target(name).is_none() {
            eprintln!("jsh: printf: `{name}': not a valid identifier");
            return 2;
        }
    }
    let Some(format) = args.first() else {
        eprintln!("jsh: printf: usage: printf [-v var] format [arguments]");
        return 2;
    };
    let start = state.builtin_state.start_time;
    let byte_locale = crate::printf::byte_locale(|name| state.get_var(name));
    let bash52 = state.get_var("JSH_PRINTF_COMPAT") == Some("5.2");
    let mut store_count = |name: &str, count: usize| {
        state.expose_printf_target(name);
        // Bash continues past a readonly destination unless errexit is
        // enabled, in which case even an enclosing conditional unwinds.
        if let Err((message, _)) = state.try_assign_scalar(name, &count.to_string(), false) {
            if state.shell_opts.errexit {
                state.abort_program(crate::environment::AbortKind::Fatal);
                return Err(message);
            }
            eprintln!("jsh: {message}");
        }
        Ok(())
    };
    let mut context = printf_context(start, Some(&mut store_count));
    context.raw = raw;
    context.byte_locale = Some(byte_locale);
    context.bash52 = Some(bash52);
    if let Some(name) = target {
        let report = |message| eprintln!("jsh: printf: {message}");
        let mut buffer = BoundedBuffer {
            bytes: Vec::new(),
            limit: MAX_PRINTF_VAR_BYTES,
        };
        let status =
            match crate::printf::write_printf(&mut buffer, format, &args[1..], context, report) {
                Ok(status) => status,
                Err(crate::printf::Error::Conversion(message)) => {
                    report(message);
                    1
                }
                // Keep the destination intact on output limits and fatal errors.
                Err(error) => {
                    eprintln!("jsh: printf: {error}");
                    return 1;
                }
            };
        // A shell variable ends at the first NUL. Keep stdout binary-safe.
        let bytes = &buffer.bytes;
        let len = memchr::memchr(0, bytes).unwrap_or(bytes.len());
        let value = String::from_utf8_lossy(&bytes[..len]);
        if let Some((base, _)) = variable_target(&name) {
            state.expose_printf_target(base);
        }
        return if assign_target(&name, &value, state) {
            if matches!(value, std::borrow::Cow::Owned(_)) && !name.contains('[') {
                state.preserve_printf_bytes(&name, &value, &bytes[..len]);
            }
            status
        } else {
            1
        };
    }

    printf_stdout(format, &args[1..], context)
}

fn printf_context<'a>(
    start: std::time::SystemTime,
    store_count: Option<crate::printf::StoreCount<'a>>,
) -> crate::printf::Context<'a> {
    crate::printf::Context {
        raw: &crate::expand::EMPTY_BYTE_ARGS,
        byte_locale: None,
        bash52: None,
        store_count,
        shell_start: start
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs() as i64),
    }
}

fn printf_stdout(format: &str, args: &[String], context: crate::printf::Context<'_>) -> i32 {
    buffered_printf(std::io::BufWriter::new(StdoutFd), |output| {
        let report = |message| eprintln!("jsh: printf: {message}");
        crate::printf::write_printf(output, format, args, context, report)
    })
}

pub(crate) fn printf_array(
    runs: &crate::printf::StringRuns,
    array: &crate::variables::IndexedArray,
) -> i32 {
    if let Some(records) = runs.single_suffix().and_then(|s| array.joined_records(s)) {
        // Already contiguous. Only changing the separator needs scratch
        // space, bounded independently of the number and size of records.
        return buffered_printf(std::io::BufWriter::with_capacity(0, StdoutFd), |output| {
            use std::io::{ErrorKind, Write};
            const BLOCK: usize = 64 * 1024;
            let mut scratch = records
                .replace
                .map(|(from, to)| (from, to, vec![0; BLOCK.min(records.bytes.len())]));
            for chunk in records.bytes.chunks(BLOCK) {
                let mut bytes = if let Some((from, to, buf)) = &mut scratch {
                    for (out, &input) in buf.iter_mut().zip(chunk) {
                        *out = if input == *from { *to } else { input };
                    }
                    &buf[..chunk.len()]
                } else {
                    chunk
                };
                // A full pipe can return a short write or EINTR. Check for
                // cancellation before writing again in either case.
                while !bytes.is_empty() {
                    if let Some(status) = crate::signal::pending_status() {
                        return Ok(status);
                    }
                    match output.write(bytes) {
                        Ok(0) => return Err(std::io::Error::from(ErrorKind::WriteZero).into()),
                        Ok(n) => bytes = &bytes[n..],
                        Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                        Err(error) => return Err(error.into()),
                    }
                }
            }
            Ok(0)
        });
    }
    let output = if array.len() >= 4096 {
        std::io::BufWriter::with_capacity(64 * 1024, StdoutFd)
    } else {
        std::io::BufWriter::new(StdoutFd)
    };
    buffered_printf(output, |output| runs.write(output, array.string_values()))
}

fn buffered_printf(
    mut output: std::io::BufWriter<StdoutFd>,
    write: impl FnOnce(&mut std::io::BufWriter<StdoutFd>) -> Result<i32, crate::printf::Error>,
) -> i32 {
    use std::io::Write;
    // Like echo, bypass Rust's closed-descriptor sink so >&- reports EBADF.
    let _ = std::io::stdout().flush();
    let result = write(&mut output);
    // Preserve output before a bad conversion and report write failures without
    // a print!/stdout panic (including a closed downstream pipe).
    let result = match result {
        Err(crate::printf::Error::Io(_)) => result,
        _ => output.flush().map_err(crate::printf::Error::Io).and(result),
    };
    // Do not retry a failed write in BufWriter::drop.
    let _ = output.into_parts();
    match result {
        Ok(status) => status,
        Err(crate::printf::Error::Io(error)) => {
            eprintln!("jsh: printf: write error: {error}");
            1
        }
        Err(error) => {
            eprintln!("jsh: printf: {error}");
            1
        }
    }
}

/// Bash `let`: evaluate each argument as an arithmetic expression. The status
/// is 0 when the last value is non-zero and 1 otherwise; an expression that
/// fails reports an error and returns 1 without evaluating the rest.
///
/// The arguments were already expanded as ordinary words, so they are not
/// expanded again. jsh's typed `let NAME = EXPR` binding never reaches here:
/// the executor intercepts it before word expansion.
fn builtin_let(args: &[String], state: &mut ShellState) -> i32 {
    let args = match args.first() {
        Some(first) if first == "--" => &args[1..],
        _ => args,
    };
    if args.is_empty() {
        eprintln!("jsh: let: expression expected");
        return 1;
    }
    let mut last = 0;
    for expression in args {
        match crate::expand::evaluate_arithmetic_text(expression, state) {
            Ok(value) => last = value,
            Err(message) => {
                // `set -u` rejecting an unset variable is fatal, as it is in
                // any expansion; other failures just make `let` return 1.
                if state.expansion_error.take().is_none() {
                    eprintln!("jsh: let: {message}");
                    return 1;
                }
                eprintln!("jsh: {message}");
                if !state.interactive {
                    state.abort_program(crate::environment::AbortKind::Unbound);
                    return state.unbound_status();
                }
                return 1;
            }
        }
    }
    i32::from(last == 0)
}

fn builtin_shift(args: &[String], state: &mut ShellState) -> i32 {
    let operands = match args {
        [flag, rest @ ..] if flag == "--" => rest,
        [flag, ..] if flag == "--help" => {
            builtin_help(&["shift".to_owned()], state);
            return 2;
        }
        _ => args,
    };
    // Bash validates the first operand before checking for extra ones.
    // Only a valid number followed by more arguments aborts the input line.
    let count = match operands.first() {
        None => 1,
        Some(value) => match parse_signed_decimal(value) {
            Some(count) => count,
            None => {
                eprintln!("jsh: shift: {value}: numeric argument required");
                return 1;
            }
        },
    };
    if operands.len() > 1 {
        eprintln!("jsh: shift: too many arguments");
        state.abort_program(crate::environment::AbortKind::ShiftUsage);
        return 1;
    }
    let Some(n) = usize::try_from(count)
        .ok()
        .filter(|&n| n <= state.positional_params.len())
    else {
        if count < 0 || shopt_enabled(state, "shift_verbose") {
            if let Some(value) = args.first() {
                eprintln!("jsh: shift: {value}: shift count out of range");
            } else {
                eprintln!("jsh: shift: shift count out of range");
            }
        }
        return 1;
    };
    state.positional_params.drain(..n);
    0
}

/// Bash resolves a bare name before clearing the environment or attempting
/// exec. Once an executable is found, a broken interpreter must not cause
/// execvp to continue searching later PATH entries.
fn exec_target<'a>(program: &'a str, path: Option<&str>) -> Option<std::borrow::Cow<'a, str>> {
    use std::borrow::Cow;
    if program.contains('/') {
        return Some(Cow::Borrowed(program));
    }
    let Some(path) = path.filter(|path| !path.is_empty()) else {
        // An unset or empty PATH makes Bash try the name directly.
        return Some(Cow::Owned(format!("./{program}")));
    };
    let mut denied = None;
    for dir in path.split(':') {
        let dir = if dir.is_empty() { "." } else { dir };
        let candidate = format!("{dir}/{program}");
        let Ok(metadata) = std::fs::metadata(&candidate) else {
            continue;
        };
        if metadata.is_dir() {
            continue;
        }
        if is_executable(&candidate) {
            return Some(Cow::Owned(candidate));
        }
        // Keep a permission failure only if no later entry can run.
        denied.get_or_insert(candidate);
    }
    denied.map(Cow::Owned)
}

// Use execv, never execvp: the latter silently replaces the shell with
// /bin/sh on ENOEXEC, bypassing both execfail and Jsh script handling.
fn exec_image(
    path: &std::ffi::CStr,
    argv: &[std::ffi::CString],
    clear: bool,
) -> std::io::Result<std::convert::Infallible> {
    if clear {
        nix::unistd::execve(path, argv, &[] as &[std::ffi::CString])
    } else {
        nix::unistd::execv(path, argv)
    }
    .map_err(Into::into)
}

/// ENOENT can mean either a missing program or a missing interpreter.
/// Bash 5.3 only reports the latter when it can read a shebang. An
/// execute-only script or an ELF file with a missing loader still gets 127.
fn exec_missing_interpreter(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut file = crate::io_guard::open_regular_file_following(path).ok()?;
    let mut header = [0u8; 256];
    let n = file.read(&mut header).ok()?;
    let name = header[..n]
        .strip_prefix(b"#!")?
        .split(|&b| matches!(b, b'\n' | 0))
        .next()?
        .split(|&b| matches!(b, b' ' | b'\t'))
        .find(|word| !word.is_empty())?;
    // CR belongs to the interpreter name on Linux. Make it visible and
    // escape other control bytes instead of sending them to the terminal.
    Some(
        String::from_utf8_lossy(name)
            .replace('\r', "^M")
            .escape_debug()
            .to_string(),
    )
}

fn exec_script(
    target: &Path,
    override_name: bool,
    argv: Vec<std::ffi::CString>,
    clear: bool,
) -> std::io::Result<std::convert::Infallible> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    // Never relaunch an embedding application. Retain the prior /bin/sh
    // fallback for byte arguments that Jsh's CLI would reject. Invoke the
    // interpreter directly once, without another ENOEXEC fallback.
    let cli = crate::signal::is_cli() && argv[1..].iter().all(|arg| arg.to_str().is_ok());
    let interpreter = if !cli {
        CString::from(c"/bin/sh")
    } else if cfg!(target_os = "linux") {
        CString::from(c"/proc/self/exe")
    } else {
        CString::new(std::env::current_exe()?.as_os_str().as_bytes())?
    };
    let script = CString::new(std::path::absolute(target)?.as_os_str().as_bytes())?;
    let mut args = vec![interpreter.clone()];
    if cli && override_name {
        args.extend([CString::from(c"--argv0"), argv[0].clone()]);
    }
    args.extend([CString::from(c"--"), script]);
    args.extend(argv.into_iter().skip(1));
    exec_image(&interpreter, &args, clear)
}

enum ExecFailure {
    Lookup,
    Attempted,
    Unreadable,
}

fn finish_failed_exec(state: &mut ShellState, status: i32, failure: ExecFailure) -> i32 {
    // Bash always exits a subshell on exec failure, even with execfail.
    let execfail = state
        .shell_opts
        .shopt_opts
        .get("execfail")
        .copied()
        .unwrap_or(false);
    if state.in_subshell
        || (!state.interactive && !execfail)
        || matches!(failure, ExecFailure::Unreadable)
    {
        // A lookup failure occurs before Bash discards EXIT.
        if !matches!(failure, ExecFailure::Lookup) {
            state.traps.remove("EXIT");
        }
        EXIT_CODE.store(status, std::sync::atomic::Ordering::SeqCst);
        EXIT_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    status
}

fn builtin_exec(args: &[String], state: &mut ShellState, raw: &crate::expand::ByteArgs) -> i32 {
    use std::ffi::CString;
    use std::io::{Read, Write};
    let mut index = 0;
    let mut clear_environment = false;
    let mut login = false;
    let mut arg0 = None;
    while let Some(option) = args.get(index) {
        if option == "--" {
            index += 1;
            break;
        }
        if !option.starts_with('-') || option == "-" {
            break;
        }
        let mut flags = option[1..].chars();
        while let Some(flag) = flags.next() {
            match flag {
                'c' => clear_environment = true,
                'l' => login = true,
                'a' => {
                    let attached = flags.as_str();
                    if attached.is_empty() {
                        index += 1;
                        let Some(name) = args.get(index) else {
                            eprintln!("jsh: exec: -a requires an argument");
                            return 2;
                        };
                        arg0 = Some(name.clone());
                    } else {
                        arg0 = Some(attached.to_string());
                    }
                    break;
                }
                _ => {
                    eprintln!("jsh: exec: invalid option: {option}");
                    return 2;
                }
            }
        }
        index += 1;
    }
    let Some(program) = args.get(index) else {
        // The executor commits this command's redirections on success.
        return 0;
    };
    let Some(target) = exec_target(program, state.get_var("PATH")) else {
        let status = if Path::new(program).is_dir() {
            eprintln!("jsh: exec: {program}: is a directory");
            126
        } else {
            eprintln!("jsh: exec: {program}: not found");
            127
        };
        return finish_failed_exec(state, status, ExecFailure::Lookup);
    };
    let operands = &args[index + 1..];
    let name = arg0.as_deref().unwrap_or(program);
    let argv = std::iter::once(if login {
        CString::new(format!("-{name}"))
    } else {
        CString::new(name)
    })
    .chain(
        operands
            .iter()
            .enumerate()
            .map(|(i, text)| CString::new(raw.bytes(operands.len() - i, text))),
    )
    .collect::<Result<Vec<_>, _>>();
    let (Ok(executable), Ok(argv)) = (CString::new(target.as_bytes()), argv) else {
        eprintln!("jsh: exec: unexpected NUL in argument");
        return finish_failed_exec(state, 126, ExecFailure::Attempted);
    };
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    // Bash 5.3 keeps temporary job ignores across exec. If exec fails and
    // we continue, restore the exact dispositions in either mode.
    let bash52 = state.get_var("JSH_EXEC_COMPAT") == Some("5.2");
    use nix::sys::signal::{self, SaFlags, SigAction, SigHandler, SigSet, Signal};
    let default = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
    let saved: Vec<_> = [
        Signal::SIGINT,
        Signal::SIGQUIT,
        Signal::SIGHUP,
        Signal::SIGTERM,
        Signal::SIGTSTP,
        Signal::SIGTTIN,
        Signal::SIGTTOU,
        Signal::SIGPIPE,
        Signal::SIGCHLD,
        Signal::SIGWINCH,
    ]
    .into_iter()
    // `trap '' SIG` carries over to the new program, as in bash.
    .filter_map(|sig| {
        let ignore;
        let disposition = if crate::signal::ignored_for_exec(sig as i32, bash52) {
            ignore = SigAction::new(SigHandler::SigIgn, SaFlags::empty(), SigSet::empty());
            &ignore
        } else {
            &default
        };
        unsafe { signal::sigaction(sig, disposition) }
            .ok()
            .map(|old| (sig, old))
    })
    .collect();
    let Err(error) = exec_image(&executable, &argv, clear_environment);
    let mut failure = ExecFailure::Attempted;
    let (status, error) = if error.raw_os_error() == Some(nix::libc::ENOEXEC) {
        // Bash samples up to 128 bytes after the kernel rejects the file.
        // Do not require read permission on executable native programs.
        let path = Path::new(target.as_ref());
        let mut sample = [0u8; 128];
        match crate::io_guard::open_regular_file_following(path)
            .and_then(|mut file| file.read(&mut sample))
        {
            Err(error) => {
                failure = ExecFailure::Unreadable;
                (126, error)
            }
            Ok(0) => (0, std::io::Error::other("empty executable file")),
            Ok(n)
                if sample.starts_with(b"\x7fELF")
                    || sample[..n]
                        .iter()
                        .take_while(|&&b| b != b'\n')
                        .any(|&b| b == 0) =>
            {
                (126, std::io::Error::other("cannot execute binary file"))
            }
            Ok(_) => {
                let Err(error) = exec_script(path, arg0.is_some(), argv, clear_environment);
                (126, error)
            }
        }
    } else if error.kind() == std::io::ErrorKind::NotFound {
        // BASH_COMPAT does not control this change in Bash itself.
        let interpreter = if bash52 {
            None
        } else {
            exec_missing_interpreter(Path::new(target.as_ref()))
        };
        match interpreter {
            Some(name) => (
                126,
                std::io::Error::other(format!("{name}: bad interpreter: {error}")),
            ),
            None => (127, error),
        }
    } else {
        (126, error)
    };
    for (sig, old) in saved {
        let _ = unsafe { signal::sigaction(sig, &old) };
    }
    eprintln!("jsh: exec: {program}: {error}");
    finish_failed_exec(state, status, failure)
}

// ============================================================
// Directory stack: pushd, popd, dirs
// ============================================================
//
// Bash's stack is the current directory followed by the saved ones:
// `dirs` prints entry 0 (the logical cwd) first. `state.dir_stack` keeps the
// saved entries with the most recent LAST, so stack entry i >= 1 lives at
// `dir_stack[len - i]`.

/// Fetch one resolved index without copying the rest of a deep stack.
fn stack_entry(state: &ShellState, position: usize) -> std::borrow::Cow<'_, str> {
    if position == 0 {
        std::borrow::Cow::Owned(logical_cwd(state))
    } else {
        state.dir_stack[state.dir_stack.len() - position].to_string_lossy()
    }
}

/// `+N` (from the left, 0 = current directory) or `-N` (from the right).
#[derive(Clone, Copy)]
enum StackIndex {
    FromTop(usize),
    FromBottom(usize),
}

fn stack_index(spec: &str) -> Option<StackIndex> {
    let digits = &spec.get(1..)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = digits.parse().ok()?;
    match spec.as_bytes()[0] {
        b'+' => Some(StackIndex::FromTop(n)),
        b'-' => Some(StackIndex::FromBottom(n)),
        _ => None,
    }
}

fn resolve_stack_index(index: StackIndex, len: usize) -> Option<usize> {
    match index {
        StackIndex::FromTop(n) => (n < len).then_some(n),
        StackIndex::FromBottom(n) => len.checked_sub(1)?.checked_sub(n),
    }
}

fn invalid_stack_arg(name: &str, arg: &str) -> i32 {
    let reason = if arg.starts_with(['+', '-']) {
        "invalid number"
    } else if name == "dirs" {
        "invalid option"
    } else {
        "invalid argument"
    };
    eprintln!("jsh: {name}: {arg}: {reason}");
    let usage = match name {
        "pushd" => "[-n] [+N | -N | dir]",
        "popd" => "[-n] [+N | -N]",
        _ => "[-clpv] [+N] [-N]",
    };
    eprintln!("{name}: usage: {name} {usage}");
    2
}

fn builtin_pushd(mut args: &[String], state: &mut ShellState) -> i32 {
    let mut no_change = false;
    let mut rotate = None;
    while let [arg, rest @ ..] = args {
        match arg.as_str() {
            "--" => {
                args = rest;
                break;
            }
            "--help" => {
                builtin_help(&["pushd".to_string()], state);
                return 2;
            }
            "-n" => no_change = true,
            "-" => break,
            spec if spec.starts_with(['+', '-']) => {
                let Some(index) = stack_index(spec) else {
                    return invalid_stack_arg("pushd", spec);
                };
                let Some(position) = resolve_stack_index(index, state.dir_stack.len() + 1) else {
                    eprintln!("jsh: pushd: {spec}: directory stack index out of range");
                    return 1;
                };
                rotate = Some(position);
            }
            _ => break,
        }
        args = rest;
    }
    let physical = physical_by_default(state);
    // The saved stack is stored in reverse display order. Bash commits
    // swaps and rotations before cd, but saves a new directory only after
    // a successful cd. These differ if a saved directory disappeared.
    let destination = if let Some(position) = rotate {
        let old = logical_cwd(state);
        state.dir_stack.push(old.into());
        state.dir_stack.rotate_right(position);
        state.dir_stack.pop().unwrap()
    } else if let Some(dir) = args.first() {
        if no_change {
            state.dir_stack.push(dir.into());
        } else {
            if args.len() > 1 {
                eprintln!("jsh: pushd: too many arguments");
                return 1;
            }
            let old = logical_cwd(state);
            let status = cd_to("pushd", Some(dir), physical, state);
            if status != 0 {
                return status;
            }
            state.dir_stack.push(old.into());
        }
        return builtin_dirs(&[], state);
    } else {
        if no_change {
            return 0;
        }
        let old = logical_cwd(state);
        let Some(top) = state.dir_stack.last_mut() else {
            eprintln!("jsh: pushd: no other directory");
            return 1;
        };
        std::mem::replace(top, old.into())
    };
    if no_change {
        return 0;
    }
    let status = cd_to(
        "pushd",
        Some(&destination.to_string_lossy()),
        physical,
        state,
    );
    if status != 0 {
        return status;
    }
    builtin_dirs(&[], state)
}

fn builtin_popd(args: &[String], state: &mut ShellState) -> i32 {
    let mut no_change = false;
    let mut select = None;
    for arg in args {
        match arg.as_str() {
            "--" => break,
            "--help" => {
                builtin_help(&["popd".to_string()], state);
                return 2;
            }
            "-n" => no_change = true,
            spec => match stack_index(spec) {
                Some(index) => select = Some((spec, index)),
                None => return invalid_stack_arg("popd", spec),
            },
        }
    }
    let len = state.dir_stack.len();
    if len == 0 {
        eprintln!("jsh: popd: directory stack empty");
        return 1;
    }
    let mut position = 0;
    if let Some((spec, index)) = select {
        let Some(resolved) = resolve_stack_index(index, len + 1) else {
            eprintln!("jsh: popd: {spec}: directory stack index out of range");
            return 1;
        };
        position = resolved;
    }
    if position == 0 && !no_change {
        let target = state.dir_stack[len - 1].to_string_lossy().into_owned();
        let status = cd_to("popd", Some(&target), physical_by_default(state), state);
        if status != 0 {
            return status;
        }
        state.dir_stack.pop();
    } else {
        state.dir_stack.remove(len - position.max(1));
    }
    builtin_dirs(&[], state)
}

fn builtin_dirs(args: &[String], state: &mut ShellState) -> i32 {
    let mut long = false;
    let mut per_line = false;
    let mut numbered = false;
    let mut clear = false;
    let mut select = None;
    for arg in args {
        match arg.as_str() {
            "--" => break,
            "--help" => {
                builtin_help(&["dirs".to_string()], state);
                return 2;
            }
            "-c" => clear = true,
            "-l" => long = true,
            "-p" => per_line = true,
            "-v" => numbered = true,
            spec => match stack_index(spec) {
                Some(index) => select = Some((spec, index)),
                None => return invalid_stack_arg("dirs", spec),
            },
        }
    }
    if clear {
        state.dir_stack.clear();
        return 0;
    }
    let len = state.dir_stack.len();
    let positions = if let Some((spec, index)) = select {
        let Some(position) = resolve_stack_index(index, len + 1) else {
            eprintln!(
                "jsh: dirs: {}: directory stack index out of range",
                &spec[1..]
            );
            return 1;
        };
        position..=position
    } else {
        0..=len
    };
    let home = typed_home(state).filter(|home| !long && !home.is_empty() && home != "/");
    let mut output = String::new();
    for position in positions {
        use std::fmt::Write;
        let dir = stack_entry(state, position);
        if numbered {
            write!(output, "{position:2}  ").unwrap();
        }
        let suffix = home
            .as_deref()
            .and_then(|home| dir.strip_prefix(home))
            .filter(|rest| rest.is_empty() || rest.starts_with('/'));
        if let Some(rest) = suffix {
            output.push('~');
            output.push_str(rest);
        } else {
            output.push_str(&dir);
        }
        output.push(if numbered || per_line { '\n' } else { ' ' });
    }
    output.pop();
    println!("{output}");
    0
}

// ============================================================
// declare (Phase 1)
// ============================================================

fn builtin_declare(args: &[String], state: &mut ShellState) -> i32 {
    crate::var_builtins::declare(args, state)
}

// ============================================================
// z-jump (Phase 5)
// ============================================================

fn builtin_z(args: &[String], state: &mut ShellState) -> i32 {
    let z_db = crate::zjump::get_z_db();

    // Handle list/remove/clear operations with the lock held
    {
        let mut z_db = z_db.lock().unwrap_or_else(|e| e.into_inner());

        if args.is_empty() || (args.len() == 1 && args[0] == "-l") {
            for (path, score) in z_db.list() {
                println!("{:>10.1}  {}", score, path);
            }
            return 0;
        }

        if args.len() == 2 && args[0] == "-x" {
            return match z_db.try_remove(&args[1]) {
                Ok(()) => 0,
                Err(error) => {
                    eprintln!("jsh: z: could not persist removal: {error}");
                    1
                }
            };
        }

        if args.len() == 1 && args[0] == "-c" {
            let result = env::current_dir().and_then(|cwd| z_db.try_remove(&cwd.to_string_lossy()));
            return match result {
                Ok(()) => 0,
                Err(error) => {
                    eprintln!("jsh: z: could not persist removal: {error}");
                    1
                }
            };
        }
    }

    // Query and cd: drop the lock before calling update_directory_vars
    // (which also acquires z_db lock)
    let keywords: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    let target = {
        let z_db = z_db.lock().unwrap_or_else(|e| e.into_inner());
        z_db.query(&keywords)
    };

    match target {
        Some(target) => {
            let old_dir = env::current_dir().ok();
            match env::set_current_dir(&target) {
                Ok(()) => {
                    println!("{}", target);
                    if let Ok(new_dir) = env::current_dir() {
                        update_directory_vars(old_dir.as_deref(), &new_dir, state);
                    }
                    0
                }
                Err(e) => {
                    eprintln!("jsh: z: {}: {}", target, e);
                    1
                }
            }
        }
        None => {
            eprintln!("jsh: z: no match for: {}", args.join(" "));
            1
        }
    }
}

// ============================================================
// hook (Phase 4)
// ============================================================

fn builtin_hook(args: &[String], state: &mut ShellState) -> i32 {
    if args.is_empty() || args[0] == "list" {
        println!("precmd:  {:?}", state.hooks.precmd);
        println!("preexec: {:?}", state.hooks.preexec);
        println!("chpwd:   {:?}", state.hooks.chpwd);
        return 0;
    }

    if args.len() < 3 {
        eprintln!("Usage: hook add|remove precmd|preexec|chpwd <function>");
        return 1;
    }

    let action = &args[0];
    let hook_type = &args[1];
    let func = &args[2];

    let hook_list = match hook_type.as_str() {
        "precmd" => &mut state.hooks.precmd,
        "preexec" => &mut state.hooks.preexec,
        "chpwd" => &mut state.hooks.chpwd,
        _ => {
            eprintln!("jsh: hook: unknown hook type: {}", hook_type);
            return 1;
        }
    };

    match action.as_str() {
        "add" => {
            if !hook_list.contains(func) {
                hook_list.push(func.clone());
            }
        }
        "remove" => {
            hook_list.retain(|h| h != func);
        }
        _ => {
            eprintln!("jsh: hook: unknown action: {} (use add or remove)", action);
            return 1;
        }
    }
    0
}

// ============================================================
// complete / compgen (Phase 7)
// ============================================================

/// The action each short `complete` flag stands for, as bash defines them.
fn short_flag_action(flag: char) -> &'static str {
    match flag {
        'a' => "alias",
        'b' => "builtin",
        'c' => "command",
        'd' => "directory",
        'f' => "file",
        'e' => "export",
        'g' => "group",
        'j' => "job",
        'k' => "keyword",
        's' => "service",
        'u' => "user",
        'v' => "variable",
        _ => "",
    }
}

fn builtin_complete(args: &[String], state: &mut ShellState) -> i32 {
    if args.is_empty() {
        // List all completion specs
        for (cmd, spec) in &state.completion_specs {
            let mut parts = Vec::new();
            if let Some(ref wl) = spec.word_list {
                parts.push(format!("-W \"{}\"", wl.join(" ")));
            }
            if let Some(ref f) = spec.function {
                parts.push(format!("-F {}", f));
            }
            if spec.directory {
                parts.push("-d".to_string());
            }
            if spec.file {
                parts.push("-f".to_string());
            }
            println!("complete {} {}", parts.join(" "), cmd);
        }
        return 0;
    }

    // Parse flags
    let mut word_list: Option<Vec<String>> = None;
    let mut function: Option<String> = None;
    let mut directory = false;
    let mut file = false;
    let mut glob_pattern: Option<String> = None;
    let mut filter_pattern: Option<String> = None;
    let mut prefix: Option<String> = None;
    let mut suffix: Option<String> = None;
    let mut actions: Vec<String> = Vec::new();
    let mut remove = false;
    let mut fallback_spec = false;
    let mut command_names: Vec<String> = Vec::new();
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            // `-o` names a behaviour flag jsh does not act on, and `-C`
            // names a command to run for completions, which this shell will
            // not do on a keystroke. Both still consume their argument:
            // `complete -o default -F __nvm nvm` must not register a spec
            // for the word `default`.
            "-o" | "-C" => i += 1,
            // `-A <action>` names one of the sources this shell already has.
            "-A" => {
                i += 1;
                if let Some(action) = args.get(i) {
                    actions.push(action.clone());
                }
            }
            // `-D`, `-E` and `-I` name no command: they install the fallback
            // completion, the empty-line completion and the first-word one.
            // jsh has nowhere to put them yet, but they are valid calls and
            // must not be reported as a missing command name.
            "-D" | "-E" | "-I" => fallback_spec = true,
            // The short spellings of the same actions, as bash defines them.
            "-a" | "-b" | "-c" | "-e" | "-g" | "-j" | "-k" | "-s" | "-u" | "-v" => {
                actions.push(short_flag_action(char::from(args[i].as_bytes()[1])).to_string());
            }
            // `-p` prints specs rather than naming an action.
            "-p" => {}
            // Everything after `--` is a command name, empty string included.
            "--" => {
                command_names.extend(args[i + 1..].iter().cloned());
                i = args.len();
            }
            "-W" => {
                i += 1;
                if i < args.len() {
                    word_list = Some(args[i].split_whitespace().map(|s| s.to_string()).collect());
                }
            }
            "-F" => {
                i += 1;
                if i < args.len() {
                    function = Some(args[i].clone());
                }
            }
            "-d" => directory = true,
            "-f" => file = true,
            "-G" => {
                i += 1;
                if i < args.len() {
                    glob_pattern = Some(args[i].clone());
                }
            }
            "-X" => {
                i += 1;
                if i < args.len() {
                    filter_pattern = Some(args[i].clone());
                }
            }
            "-P" => {
                i += 1;
                if i < args.len() {
                    prefix = Some(args[i].clone());
                }
            }
            "-S" => {
                i += 1;
                if i < args.len() {
                    suffix = Some(args[i].clone());
                }
            }
            "-r" => remove = true,
            name => command_names.push(name.to_string()),
        }
        i += 1;
    }

    // One `complete` call names any number of commands ; bash-completion
    // registers `_longopt` for two dozen at a time ; and `''` is one of them,
    // the spec bash uses when the command word is empty.
    if command_names.is_empty() {
        if remove {
            state.completion_specs.clear();
            return 0;
        }
        if fallback_spec {
            return 0;
        }
        eprintln!("jsh: complete: no command specified");
        return 1;
    }

    for command_name in command_names {
        if remove {
            state.completion_specs.remove(&command_name);
            continue;
        }
        state.completion_specs.insert(
            command_name.clone(),
            crate::environment::CompletionSpec {
                command: command_name,
                word_list: word_list.clone(),
                function: function.clone(),
                directory,
                file,
                actions: actions.clone(),
                glob_pattern: glob_pattern.clone(),
                filter_pattern: filter_pattern.clone(),
                prefix: prefix.clone(),
                suffix: suffix.clone(),
            },
        );
    }
    0
}

// ============================================================
// disown (Phase 8)
// ============================================================

fn builtin_disown(args: &[String], state: &mut ShellState) -> i32 {
    if args.is_empty() || args[0] == "-a" {
        // Disown all or last
        if args.first().map(|s| s.as_str()) == Some("-a") {
            state.jobs.jobs.clear();
        } else if let Some(job) = state.jobs.get_last() {
            let id = job.id;
            state.jobs.jobs.retain(|j| j.id != id);
        } else {
            eprintln!("jsh: disown: no current job");
            return 1;
        }
        return 0;
    }

    let mut last_status = 0;
    for arg in args {
        match state.jobs.resolve_spec(arg) {
            Some(id) => state.jobs.jobs.retain(|j| j.id != id),
            None => {
                eprintln!("jsh: disown: {arg}: no such job");
                last_status = 1;
            }
        }
    }
    last_status
}

/// How many reaped background statuses `wait` remembers, so that waiting
/// again for a PID that already finished still reports its status (bash keeps
/// a similar bounded list).
const MAX_REMEMBERED_STATUSES: usize = 1024;

fn remember_status(remembered: &mut std::collections::VecDeque<(i32, i32)>, pid: i32, status: i32) {
    remembered.retain(|(known, _)| *known != pid);
    if remembered.len() == MAX_REMEMBERED_STATUSES {
        remembered.pop_front();
    }
    remembered.push_back((pid, status));
}

pub(crate) fn remember_finished_jobs(state: &mut ShellState) {
    for job in &state.jobs.jobs {
        if let crate::job::JobStatus::Done(code) = job.status {
            for pid in job.member_pids() {
                remember_status(&mut state.builtin_state.reaped, pid.as_raw(), code);
            }
        }
    }
}

fn complete_job(index: usize, code: i32, state: &mut ShellState) -> (i32, i32) {
    let job = state.jobs.jobs.remove(index);
    for pid in job.member_pids() {
        remember_status(&mut state.builtin_state.reaped, pid.as_raw(), code);
    }
    (job.last_pid().as_raw(), code)
}

/// Shell-style status of a finished child, or `None` if it has not finished.
fn exit_status(status: nix::sys::wait::WaitStatus) -> Option<(i32, i32)> {
    use nix::sys::wait::WaitStatus;
    match status {
        WaitStatus::Exited(pid, code) => Some((pid.as_raw(), code)),
        WaitStatus::Signaled(pid, signal, _) => Some((pid.as_raw(), 128 + signal as i32)),
        _ => None,
    }
}

/// Process substitutions are reaped between commands. Keep their results
/// available to an explicit `wait "$!"` just like completed jobs.
pub(crate) fn remember_procsub_status(
    state: &mut BuiltinState,
    status: nix::sys::wait::WaitStatus,
) {
    if let Some((pid, code)) = exit_status(status) {
        remember_status(&mut state.reaped, pid, code);
    }
}

/// Block until `pid` finishes and return its status. A job the shell already
/// reaped (an interactive shell polls its background jobs) answers from the
/// job table or from the remembered statuses.
fn wait_for_pid(pid: i32, observe_stop: bool, state: &mut ShellState) -> Result<(i32, i32), i32> {
    use crate::job::JobStatus;
    use nix::sys::wait::WaitPidFlag;
    use nix::unistd::Pid;

    let events = if observe_stop {
        crate::job::JOB_EVENTS
    } else {
        WaitPidFlag::empty()
    };
    if let Some(index) = state
        .jobs
        .jobs
        .iter()
        .position(|job| job.contains_pid(Pid::from_raw(pid)))
    {
        state.jobs.jobs[index].poll();
        loop {
            let job = &mut state.jobs.jobs[index];
            if observe_stop && job.status == JobStatus::Stopped {
                job.poll();
            }
            if let JobStatus::Done(code) = job.status {
                return Ok(complete_job(index, code, state));
            }
            if let Some(code) = job.stop_status().filter(|_| observe_stop) {
                return Ok((job.last_pid().as_raw(), code));
            }
            let Some(child) = job.next_wait_pid(observe_stop) else {
                return Err(127);
            };
            match interruptible_wait(child.as_raw(), events)? {
                Ok(event) => job.record(event),
                Err(nix::errno::Errno::EINTR) => continue,
                Err(_) => return Err(127),
            }
        }
    }
    loop {
        match interruptible_wait(pid, events)? {
            Ok(status) => {
                if let Some((_, code)) = exit_status(status) {
                    remember_status(&mut state.builtin_state.reaped, pid, code);
                    return Ok((pid, code));
                }
                if let nix::sys::wait::WaitStatus::Stopped(_, signal) = status {
                    return Ok((pid, 128 + signal as i32));
                }
            }
            Err(nix::errno::Errno::EINTR) => {
                if let Some(status) = crate::signal::pending_status() {
                    return Err(status);
                }
            }
            Err(_) => {
                return match state
                    .builtin_state
                    .reaped
                    .iter()
                    .find(|(known, _)| *known == pid)
                {
                    Some(&(_, code)) => Ok((pid, code)),
                    None => Err(127),
                };
            }
        }
    }
}

/// One blocking waitpid that a trapped signal interrupts, as bash's `wait`
/// is: the builtin then returns 128+N and the trap runs at the next safe
/// point. A latched termination unwinds with its own status.
fn interruptible_wait(
    pid: i32,
    events: nix::sys::wait::WaitPidFlag,
) -> Result<nix::Result<nix::sys::wait::WaitStatus>, i32> {
    match crate::signal::wait_interruptibly_with_events(nix::unistd::Pid::from_raw(pid), events) {
        crate::signal::WaitOutcome::Done(waited) => Ok(waited),
        crate::signal::WaitOutcome::Trapped(signal) => Err(128 + signal),
        crate::signal::WaitOutcome::Terminating(status) => Err(status),
    }
}

/// `wait -n`: the status of the next job (among `pids`, or any job) to finish.
fn wait_for_next(pids: Option<Vec<i32>>, state: &mut ShellState) -> Result<(i32, i32), i32> {
    use crate::job::JobStatus;
    use nix::sys::wait::{waitpid, WaitPidFlag, WaitStatus};
    use nix::unistd::Pid;

    state.jobs.check_background();
    let mut candidates = Vec::new();
    if let Some(pids) = pids {
        for number in pids {
            if state.procsub_pids.contains(&number) {
                // Process substitutions accept an explicit wait, but are
                // not jobs eligible for `wait -n`.
                eprintln!("jsh: wait: {number}: no such job");
                continue;
            }
            let pid = Pid::from_raw(number);
            if state.jobs.jobs.iter().any(|job| job.contains_pid(pid)) {
                candidates.push(number);
                continue;
            }
            // An invalid numeric operand must not make wait -n block while
            // the remaining selected jobs are stopped.
            match waitpid(pid, Some(WaitPidFlag::WNOHANG | WaitPidFlag::WUNTRACED)) {
                Ok(WaitStatus::StillAlive) => candidates.push(number),
                Ok(event) => {
                    if let Some((pid, code)) = exit_status(event) {
                        remember_status(&mut state.builtin_state.reaped, pid, code);
                        return Ok((pid, code));
                    }
                }
                Err(_) => {}
            }
        }
    } else {
        candidates.extend(state.jobs.jobs.iter().map(|job| job.pid.as_raw()));
    }
    if candidates.is_empty() {
        return Err(127);
    }
    let matches = |job: &crate::job::Job| {
        candidates
            .iter()
            .any(|&pid| job.contains_pid(Pid::from_raw(pid)))
    };
    loop {
        // A job whose stages were already reaped is still a complete job.
        if let Some((index, code)) =
            state
                .jobs
                .jobs
                .iter()
                .enumerate()
                .find_map(|(index, job)| match job.status {
                    JobStatus::Done(code) if matches(job) => Some((index, code)),
                    _ => None,
                })
        {
            return Ok(complete_job(index, code, state));
        }
        // `wait -n` has no eligible child when all selected jobs are stopped.
        if candidates.iter().all(|&pid| {
            state
                .jobs
                .jobs
                .iter()
                .any(|job| job.status == JobStatus::Stopped && job.contains_pid(Pid::from_raw(pid)))
        }) {
            return Err(127);
        }
        match interruptible_wait(-1, crate::job::JOB_EVENTS)? {
            Ok(status) => {
                let Some(child) = status.pid() else {
                    continue;
                };
                if let Some((index, job)) = state
                    .jobs
                    .jobs
                    .iter_mut()
                    .enumerate()
                    .find(|(_, job)| job.contains_pid(child))
                {
                    job.record(status);
                    if let JobStatus::Done(code) = job.status {
                        let wanted = matches(job);
                        let result = complete_job(index, code, state);
                        if wanted {
                            return Ok(result);
                        }
                    }
                } else if let Some((pid, code)) = exit_status(status) {
                    remember_status(&mut state.builtin_state.reaped, pid, code);
                    if candidates.contains(&pid) {
                        return Ok((pid, code));
                    }
                }
            }
            Err(nix::errno::Errno::EINTR) => {
                if let Some(status) = crate::signal::pending_status() {
                    return Err(status);
                }
            }
            Err(_) => return Err(127),
        }
    }
}

fn builtin_wait(args: &[String], state: &mut ShellState) -> i32 {
    let mut next = false;
    let mut force = false;
    let mut pid_variable: Option<String> = None;
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        if arg == "--" {
            index += 1;
            break;
        }
        let Some(flags) = arg.strip_prefix('-').filter(|flags| !flags.is_empty()) else {
            break;
        };
        // A negative number is not an option list.
        if flags.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        index += 1;
        for flag in flags.chars() {
            match flag {
                'n' => next = true,
                'f' => force = true,
                'p' => match args.get(index) {
                    Some(name) => {
                        pid_variable = Some(name.clone());
                        index += 1;
                    }
                    None => {
                        eprintln!("jsh: wait: -p: option requires an argument");
                        return 2;
                    }
                },
                _ => {
                    eprintln!("jsh: wait: -{flag}: invalid option");
                    eprintln!("wait: usage: wait [-fn] [-p var] [id ...]");
                    return 2;
                }
            }
        }
    }
    if let Some(name) = &pid_variable {
        if !crate::environment::is_valid_identifier(name) {
            eprintln!("jsh: wait: `{name}': not a valid identifier");
            return 2;
        }
        state.unset_var(name);
    }

    // Resolve every operand to a PID first, reporting bad ones as bash does.
    let mut pids = Vec::new();
    let mut status = 0;
    for arg in &args[index..] {
        if arg.starts_with('%') {
            match state
                .jobs
                .resolve_spec(arg)
                .and_then(|id| state.jobs.get_by_id(id).map(|job| job.pid.as_raw()))
            {
                Some(pid) => pids.push(pid),
                None => {
                    eprintln!("jsh: wait: {arg}: no such job");
                    status = 127;
                }
            }
        } else {
            match arg.parse::<i32>() {
                Ok(pid) if pid > 0 => pids.push(pid),
                _ => {
                    eprintln!("jsh: wait: `{arg}': not a pid or valid job spec");
                    status = 1;
                }
            }
        }
    }

    if next {
        let operands = (index < args.len()).then_some(pids);
        if operands.as_ref().is_some_and(Vec::is_empty) {
            return status;
        }
        return match wait_for_next(operands, state) {
            Ok((pid, code)) => {
                if let Some(name) = &pid_variable {
                    state.set_var(name, &pid.to_string());
                }
                code
            }
            Err(code) => code,
        };
    }

    let observe_stop = !force && shell_option_enabled(state, "monitor");
    if index == args.len() {
        // `wait` alone waits for jobs and process substitutions and returns 0.
        let jobs: Vec<i32> = state
            .jobs
            .jobs
            .iter()
            .map(|job| job.pid.as_raw())
            .chain(state.procsub_pids.iter().copied())
            .collect();
        for pid in jobs {
            if let Err(code) = wait_for_pid(pid, observe_stop, state) {
                if code != 127 {
                    return code;
                }
            }
        }
        return 0;
    }

    for pid in pids {
        status = match wait_for_pid(pid, observe_stop, state) {
            Ok((waited, code)) => {
                if let Some(name) = &pid_variable {
                    state.set_var(name, &waited.to_string());
                }
                code
            }
            Err(127) => {
                eprintln!("jsh: wait: pid {pid} is not a child of this shell");
                127
            }
            Err(code) => return code,
        };
    }
    status
}

// ============================================================
// shopt (shell options)
// ============================================================

/// Every `shopt` name bash knows, in the order bash lists them, paired with the
/// value a fresh bash reports for it.
///
/// jsh enforces globbing, navigation and sourcepath. Other options are remembered in
/// `shell_opts.shopt_opts` so a `.bashrc` that opens with `shopt -s histappend`
/// starts a shell instead of an error, and `shopt histappend` still answers
/// with what was set. Rejecting them would be worse than remembering them: the
/// stock Debian `.bashrc` alone sets two, and bash-completion sets two more.
pub(crate) const SHOPT_OPTIONS: &[(&str, bool)] = &[
    ("autocd", false),
    ("assoc_expand_once", false),
    ("cdable_vars", false),
    ("cdspell", false),
    ("checkhash", false),
    ("checkjobs", false),
    ("checkwinsize", true),
    ("cmdhist", true),
    ("compat31", false),
    ("compat32", false),
    ("compat40", false),
    ("compat41", false),
    ("compat42", false),
    ("compat43", false),
    ("compat44", false),
    ("complete_fullquote", true),
    ("direxpand", false),
    ("dirspell", false),
    ("dotglob", false),
    ("execfail", false),
    ("expand_aliases", true),
    ("extdebug", false),
    ("extglob", false),
    ("extquote", true),
    ("failglob", false),
    ("force_fignore", true),
    ("globasciiranges", true),
    ("globskipdots", true),
    ("globstar", false),
    ("gnu_errfmt", false),
    ("histappend", false),
    ("histreedit", false),
    ("histverify", false),
    ("hostcomplete", true),
    ("huponexit", false),
    ("inherit_errexit", false),
    ("interactive_comments", true),
    ("lastpipe", false),
    ("lithist", false),
    ("localvar_inherit", false),
    ("localvar_unset", false),
    ("login_shell", false),
    ("mailwarn", false),
    ("no_empty_cmd_completion", false),
    ("nocaseglob", false),
    ("nocasematch", false),
    ("noexpand_translation", false),
    ("noglob", false), // jsh extension: bash spells this `set -f`
    ("nullglob", false),
    ("patsub_replacement", true),
    ("progcomp", true),
    ("progcomp_alias", false),
    ("promptvars", true),
    ("restricted_shell", false),
    ("shift_verbose", false),
    ("sourcepath", true),
    ("varredir_close", false),
    ("xpg_echo", false),
];

const SHOPT_USAGE: &str = "shopt: usage: shopt [-pqsu] [-o] [optname ...]";

pub fn shopt_option_is_known(name: &str) -> bool {
    SHOPT_OPTIONS.iter().any(|(n, _)| *n == name)
}

/// The live value of one `shopt` name: the field jsh keeps for it, else what
/// was last remembered, else bash's default.
fn shopt_enabled(state: &ShellState, name: &str) -> bool {
    match name {
        "dotglob" => state.shell_opts.dotglob,
        "nullglob" => state.shell_opts.nullglob,
        "failglob" => state.shell_opts.failglob,
        "extglob" => state.shell_opts.extglob,
        "nocaseglob" => state.shell_opts.nocaseglob,
        "noglob" => state.shell_opts.noglob,
        "globstar" => state.shell_opts.globstar,
        "lastpipe" => state.shell_opts.lastpipe,
        "autocd" => state.shell_opts.autocd,
        "cdspell" => state.shell_opts.cdspell,
        "checkwinsize" => state.shell_opts.checkwinsize,
        "inherit_errexit" => state.shell_opts.inherit_errexit,
        other => match state.shell_opts.shopt_opts.get(other) {
            Some(&enabled) => enabled,
            None => SHOPT_OPTIONS
                .iter()
                .find(|(n, _)| *n == other)
                .map(|(_, default)| *default)
                .unwrap_or(false),
        },
    }
}

/// Apply one `shopt -s NAME` / `shopt -u NAME`.
pub fn set_shopt_option(state: &mut ShellState, name: &str, enable: bool) {
    // Bash changes both trace flags on every explicit extdebug setting.
    // A subsequent `set +T` or `set +E` can still turn either one off.
    if name == "extdebug" {
        apply_shell_option(state, "functrace", enable);
        apply_shell_option(state, "errtrace", enable);
    }
    match name {
        "dotglob" => state.shell_opts.dotglob = enable,
        "nullglob" => state.shell_opts.nullglob = enable,
        "failglob" => state.shell_opts.failglob = enable,
        "extglob" => state.shell_opts.extglob = enable,
        "nocaseglob" => state.shell_opts.nocaseglob = enable,
        "noglob" => state.shell_opts.noglob = enable,
        "globstar" => state.shell_opts.globstar = enable,
        "lastpipe" => state.shell_opts.lastpipe = enable,
        "autocd" => state.shell_opts.autocd = enable,
        "cdspell" => state.shell_opts.cdspell = enable,
        "checkwinsize" => state.shell_opts.checkwinsize = enable,
        "inherit_errexit" => state.shell_opts.inherit_errexit = enable,
        other => {
            state
                .shell_opts
                .shopt_opts
                .insert(other.to_string(), enable);
        }
    }
}

fn builtin_shopt(args: &[String], state: &mut ShellState) -> i32 {
    // shopt [-pqsu] [-o] [optname ...]
    // -s/-u set or unset, -p prints a line that can be read back, -q prints
    // nothing and answers through the exit status, -o works on `set -o` names.
    let mut setting: Option<bool> = None;
    let mut reusable = false;
    let mut quiet = false;
    let mut set_o = false;

    let mut first_name = args.len();
    for (i, arg) in args.iter().enumerate() {
        if arg == "--" {
            first_name = i + 1;
            break;
        }
        // Only a `-` cluster is an option; the first bare word starts the names.
        if !(arg.len() > 1 && arg.starts_with('-')) {
            first_name = i;
            break;
        }
        for c in arg.chars().skip(1) {
            match c {
                's' => setting = Some(true),
                'u' => setting = Some(false),
                'p' => reusable = true,
                'q' => quiet = true,
                'o' => set_o = true,
                _ => {
                    eprintln!("jsh: shopt: -{}: invalid option", c);
                    eprintln!("jsh: {}", SHOPT_USAGE);
                    return 2;
                }
            }
        }
        first_name = i + 1;
    }
    let names = &args[first_name..];

    if names.is_empty() {
        if !quiet {
            print_shopt_options(state, setting, reusable, set_o);
        }
        return 0;
    }

    let mut exit_code = 0;
    // Query mode reports failure unless *every* name is on, so it has to look at
    // all of them; `-s`/`-u` still apply the names that are valid.
    let mut all_enabled = true;
    for name in names {
        let known = if set_o {
            set_option_is_known(name)
        } else {
            shopt_option_is_known(name)
        };
        if !known {
            eprintln!("jsh: shopt: {}: invalid shell option name", name);
            exit_code = 1;
            all_enabled = false;
            continue;
        }
        match setting {
            Some(enable) => {
                if set_o {
                    apply_shell_option(state, name, enable);
                } else {
                    set_shopt_option(state, name, enable);
                }
            }
            None => {
                let enabled = if set_o {
                    shell_option_enabled(state, name)
                } else {
                    shopt_enabled(state, name)
                };
                all_enabled &= enabled;
                if !quiet {
                    print_shopt_line(name, enabled, reusable, set_o);
                }
            }
        }
    }

    if setting.is_none() && !all_enabled && exit_code == 0 {
        exit_code = 1;
    }
    exit_code
}

fn print_shopt_line(name: &str, enabled: bool, reusable: bool, set_o: bool) {
    match (reusable, set_o) {
        (true, true) => println!("set {}o {}", if enabled { '-' } else { '+' }, name),
        (true, false) => println!("shopt -{} {}", if enabled { 's' } else { 'u' }, name),
        // Bash pads the name to 15 columns, then a tab.
        (false, _) => println!("{:<15}\t{}", name, if enabled { "on" } else { "off" }),
    }
}

/// `shopt` with no names lists options: all of them, or ; after `-s` / `-u` ;
/// only those currently on or off.
fn print_shopt_options(state: &ShellState, setting: Option<bool>, reusable: bool, set_o: bool) {
    if set_o {
        for (name, _) in SET_OPTIONS {
            let enabled = shell_option_enabled(state, name);
            if setting.is_none_or(|want| want == enabled) {
                print_shopt_line(name, enabled, reusable, true);
            }
        }
        return;
    }
    for (name, _) in SHOPT_OPTIONS {
        let enabled = shopt_enabled(state, name);
        if setting.is_none_or(|want| want == enabled) {
            print_shopt_line(name, enabled, reusable, false);
        }
    }
}

// ============================================================
// bookmark (Feature 10)
// ============================================================

fn builtin_bookmark(args: &[String], state: &mut ShellState) -> i32 {
    if args.is_empty() {
        eprintln!("Usage: bookmark <add|go|ls|rm> [args...]");
        return 1;
    }
    match args[0].as_str() {
        "add" => {
            let name = match args.get(1) {
                Some(n) => n.clone(),
                None => {
                    eprintln!("Usage: bookmark add <name> [path]");
                    return 1;
                }
            };
            let path = args.get(2).cloned().unwrap_or_else(|| {
                std::env::current_dir()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|_| ".".to_string())
            });
            if let Ok(mut db) = crate::bookmarks::get_bookmark_db().lock() {
                if !db.add(&name, &path) {
                    return 1;
                }
                println!(
                    "Bookmark '{}' -> {}",
                    crate::terminal_text::escape_inline(&name, 16 * 1024),
                    crate::terminal_text::escape_inline(&path, 16 * 1024)
                );
            }
            0
        }
        "go" => {
            let name = match args.get(1) {
                Some(n) => n,
                None => {
                    eprintln!("Usage: bookmark go <name>");
                    return 1;
                }
            };
            let path = {
                if let Ok(db) = crate::bookmarks::get_bookmark_db().lock() {
                    db.get(name).cloned()
                } else {
                    None
                }
            };
            match path {
                Some(path) => {
                    let old_dir = std::env::current_dir().ok();
                    if let Err(e) = std::env::set_current_dir(&path) {
                        eprintln!("jsh: bookmark go: {}: {}", path, e);
                        return 1;
                    }
                    if let Ok(new_dir) = std::env::current_dir() {
                        update_directory_vars(old_dir.as_deref(), &new_dir, state);
                    }
                    0
                }
                None => {
                    eprintln!("jsh: bookmark '{}' not found", name);
                    1
                }
            }
        }
        "ls" => {
            if let Ok(db) = crate::bookmarks::get_bookmark_db().lock() {
                for (name, path) in db.list() {
                    println!("  {:<16} {}", name, path);
                }
            }
            0
        }
        "rm" => {
            let name = match args.get(1) {
                Some(n) => n,
                None => {
                    eprintln!("Usage: bookmark rm <name>");
                    return 1;
                }
            };
            if let Ok(mut db) = crate::bookmarks::get_bookmark_db().lock() {
                match db.try_remove(name) {
                    Ok(true) => {
                        println!("Removed bookmark '{}'", name);
                        0
                    }
                    Ok(false) => {
                        eprintln!("jsh: bookmark '{}' not found", name);
                        1
                    }
                    Err(error) => {
                        eprintln!("jsh: bookmark: could not persist removal: {error}");
                        1
                    }
                }
            } else {
                1
            }
        }
        _ => {
            eprintln!("Usage: bookmark <add|go|ls|rm> [args...]");
            1
        }
    }
}

fn builtin_workflow(args: &[String], state: &ShellState) -> i32 {
    const USAGE: &str = "Usage: workflow <list|show|render> [name] [parameter=value ...]";

    let (subcommand, rest) = match args.split_first() {
        None => ("list", &[][..]),
        Some((subcommand, rest)) => (subcommand.as_str(), rest),
    };
    match subcommand {
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            println!("  list [--json]                 List available workflows");
            println!("  show NAME [--json]            Inspect one workflow template");
            println!("  render NAME parameter=value;  Render without executing");
            0
        }
        "list" => {
            if rest == ["--json"] {
                match serde_json::to_string_pretty(&state.workflow_registry.all()) {
                    Ok(json) => println!("{json}"),
                    Err(error) => {
                        eprintln!("jsh: workflow: cannot render registry: {error}");
                        return 1;
                    }
                }
            } else if rest.is_empty() {
                for workflow in state.workflow_registry.all() {
                    println!("{:<28} {}", workflow.name, workflow.description);
                }
            } else {
                eprintln!("jsh: workflow: list accepts only --json");
                return 2;
            }
            0
        }
        "show" => {
            let Some(name) = rest.first() else {
                eprintln!("jsh: workflow: show requires a name");
                return 2;
            };
            let json = rest.get(1).is_some_and(|argument| argument == "--json");
            if rest.len() > if json { 2 } else { 1 } {
                eprintln!("jsh: workflow: unexpected argument to show");
                return 2;
            }
            let Some(workflow) = state.workflow_registry.get(name) else {
                eprintln!("jsh: workflow: unknown workflow '{name}'");
                return 1;
            };
            if json {
                match serde_json::to_string_pretty(workflow) {
                    Ok(json) => println!("{json}"),
                    Err(error) => {
                        eprintln!("jsh: workflow: cannot render '{name}': {error}");
                        return 1;
                    }
                }
            } else {
                println!("{} ; {}", workflow.name, workflow.description);
                println!("  {}", workflow.command);
                if !workflow.parameters.is_empty() {
                    println!("Parameters:");
                    for parameter in &workflow.parameters {
                        let requirement = parameter
                            .default
                            .as_deref()
                            .map(|value| format!("default: {value}"))
                            .unwrap_or_else(|| "required".to_string());
                        let description = parameter.description.as_deref().unwrap_or("");
                        println!("  {:16} {:20} {}", parameter.name, requirement, description);
                    }
                }
            }
            0
        }
        "render" => {
            let Some(name) = rest.first() else {
                eprintln!("jsh: workflow: render requires a name");
                return 2;
            };
            let Some(workflow) = state.workflow_registry.get(name) else {
                eprintln!("jsh: workflow: unknown workflow '{name}'");
                return 1;
            };
            let mut values: Vec<(String, String)> = workflow
                .parameters
                .iter()
                .filter_map(|parameter| {
                    parameter
                        .default
                        .as_ref()
                        .map(|value| (parameter.name.clone(), value.clone()))
                })
                .collect();
            let mut assigned = std::collections::HashSet::new();
            for assignment in &rest[1..] {
                let Some((key, value)) = assignment.split_once('=') else {
                    eprintln!("jsh: workflow: expected parameter=value, got '{assignment}'");
                    return 2;
                };
                if !workflow
                    .parameters
                    .iter()
                    .any(|parameter| parameter.name == key)
                {
                    eprintln!("jsh: workflow: '{name}' has no parameter '{key}'");
                    return 2;
                }
                if !assigned.insert(key) {
                    eprintln!("jsh: workflow: duplicate value for parameter '{key}'");
                    return 2;
                }
                if let Some(existing) = values.iter_mut().find(|(parameter, _)| parameter == key) {
                    existing.1 = value.to_string();
                } else {
                    values.push((key.to_string(), value.to_string()));
                }
            }
            for parameter in &workflow.parameters {
                if !values.iter().any(|(name, _)| name == &parameter.name) {
                    eprintln!(
                        "jsh: workflow: missing value for '{}' (pass {}=value)",
                        parameter.name, parameter.name
                    );
                    return 2;
                }
            }
            match crate::workflows::fill_template(&workflow.command, &values) {
                Ok(command) => {
                    println!("{command}");
                    0
                }
                Err(error) => {
                    eprintln!("jsh: workflow: cannot render '{name}': {error}");
                    1
                }
            }
        }
        // A workflow name by itself is a convenient read-only shorthand for
        // `show`; Ctrl-G remains the parameter-filling interface.
        name if rest.is_empty() && state.workflow_registry.get(name).is_some() => {
            builtin_workflow(&["show".to_string(), name.to_string()], state)
        }
        _ => {
            eprintln!("jsh: workflow: unknown subcommand or workflow '{subcommand}'");
            eprintln!("{USAGE}");
            2
        }
    }
}

fn builtin_help(args: &[String], state: &ShellState) -> i32 {
    use std::io::{self, Write};

    let mut as_record = false;
    let mut name = None;
    for arg in args {
        match arg.as_str() {
            "-r" | "--record" => as_record = true,
            other if name.is_none() => name = Some(other),
            _ => {}
        }
    }
    // Resolve user overrides before looking up the static command.
    let user = name.and_then(|n| state.user_signatures.get(n));
    let command = name
        .filter(|_| user.is_none())
        .and_then(crate::command_catalog::get);
    if let Some(name) = name {
        if user.is_none() && command.is_none() {
            let _ = writeln!(io::stderr(), "jsh: help: no help for '{name}'");
            return 1;
        }
    }

    // Use the same checked descriptor writer as the other builtin outputs.
    // A closed stdout must fail, and a failed write must not panic or retry.
    let result = write_value_builtin_output(ValuePipeStage::default(), false, |out| {
        if as_record {
            if let Some(record) = user
                .map(|sig| sig.to_record())
                .or_else(|| command.map(|cmd| cmd.help_record()))
            {
                serde_json::to_writer_pretty(&mut *out, &record.to_json())?;
                return writeln!(out);
            }
        }
        if let Some(sig) = user {
            return write!(out, "{}", sig.render_help());
        }
        if let Some(command) = command {
            return out.write_all(command.render_help().as_bytes());
        }

        writeln!(
            out,
            "jsh, a Bash-inspired shell with structured data pipelines\n"
        )?;
        writeln!(out, "Commands:")?;
        for command in crate::command_catalog::entries() {
            writeln!(out, "  {:18} {}", command.name, command.summary())?;
        }
        if !state.user_signatures.is_empty() {
            let mut names: Vec<_> = state.user_signatures.keys().map(String::as_str).collect();
            names.sort_unstable();
            writeln!(out, "\nUser-defined functions:")?;
            for chunk in names.chunks(6) {
                writeln!(out, "  {}", chunk.join("  "))?;
            }
        }
        writeln!(
            out,
            "\nType 'help <command>' for details or 'help -r <command>' for a JSON record."
        )
    });
    if let Err(error) = result {
        let _ = writeln!(io::stderr(), "jsh: help: write error: {error}");
        return 1;
    }
    0
}
