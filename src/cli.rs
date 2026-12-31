//! Command-line parsing for the `jsh` binary.
//!
//! This deliberately stays dependency-free: shell startup is latency-sensitive,
//! and the supported surface is small enough to keep explicit and testable.

use std::ffi::OsString;
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// Choose an interactive shell when stdin is a terminal, otherwise read stdin.
    Auto,
    /// Read a program from standard input.
    Stdin { args: Vec<String> },
    /// Execute a command string. The first argument after the string is `$0`.
    Command {
        command: String,
        arg0: String,
        args: Vec<String>,
    },
    /// Execute a script file. The script path is `$0`.
    Script { path: PathBuf, args: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    pub input: Input,
    /// Parse input without executing it (`-n`).
    pub noexec: bool,
    /// Ordered -e, +u, -o pipefail, etc. Applied before reading user code.
    pub shell_options: StartupOptions,
    /// Explicitly request an interactive editor.
    pub interactive: bool,
    /// Do not load an interactive startup file.
    pub no_config: bool,
    /// Load this startup file instead of the default one.
    pub rcfile: Option<PathBuf>,
    /// Optional terminal session snapshot identifier.
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseResult {
    Run(Invocation),
    /// Query the execution journal without starting or interpreting a shell.
    Context(Vec<String>),
    /// Inspect the local jsh environment without starting a shell.
    Doctor(Vec<String>),
    Help,
    Version,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    message: String,
}

impl CliError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

/// Only accept flags with implemented semantics. In particular, accepting
/// an unsupported mode merely because `set` can remember it would mislead
/// scripts that rely on that mode at startup.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StartupOptions {
    changes: Vec<(&'static str, bool)>,
    // Bash applies -O and +O in their own order after all set flags.
    // In particular, +O extdebug also clears a later -T or -E.
    shopt_changes: Vec<(&'static str, bool)>,
    // Bash's -s and -c may both be set. The command string wins, but
    // both flags remain visible to scripts through $-.
    stdin: bool,
    // Original invocation for stdin, or explicit --argv0 for a script.
    // Keep it separate from the path the reader actually opens.
    input_arg0: Option<String>,
    pub(crate) initial_env: Option<InitialEnv>,
}

impl StartupOptions {
    pub(crate) fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.shopt_changes.is_empty() && !self.stdin
    }

    /// A standalone builtin or single numeric pipeline has one final
    /// status, no following command, and no expansion of unset variables.
    /// Keep the options intact for every other dispatch, including xtrace.
    pub(crate) fn allows_standalone(&self) -> bool {
        !self.stdin
            && self.shopt_changes.is_empty()
            && self
                .changes
                .iter()
                .all(|(name, _)| matches!(*name, "errexit" | "nounset" | "pipefail"))
    }

    pub(crate) fn apply(&self, state: &mut crate::environment::ShellState) {
        state.stdin_input |= self.stdin;
        for &(name, enabled) in &self.changes {
            crate::builtins::apply_shell_option(state, name, enabled);
        }
        for &(name, enabled) in &self.shopt_changes {
            crate::builtins::set_shopt_option(state, name, enabled);
        }
    }

    fn add_shopt(&mut self, name: &str, enable: bool) -> Result<(), CliError> {
        let name = crate::builtins::SHOPT_OPTIONS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(n, _)| *n)
            .ok_or_else(|| CliError::new(format!("unknown shopt option '{name}'")))?;
        match name {
            "cdable_vars" | "dotglob" | "execfail" | "extdebug" | "extglob" | "failglob"
            | "globskipdots" | "globstar" | "inherit_errexit" | "lastpipe" | "localvar_inherit"
            | "localvar_unset" | "nocaseglob" | "nocasematch" | "nullglob"
            | "patsub_replacement" | "sourcepath" | "xpg_echo" => {
                self.shopt_changes.push((name, enable));
                Ok(())
            }
            _ => Err(CliError::new(format!(
                "unsupported startup option '{name}'"
            ))),
        }
    }

    fn parse_flags(
        &mut self,
        args: &[OsString],
        index: &mut usize,
        option: &str,
        noexec: &mut bool,
    ) -> Result<bool, CliError> {
        let enable = option.starts_with('-');
        let mut command = false;
        for flag in option[1..].chars() {
            if enable && flag == 'c' {
                command = true;
                continue;
            }
            if enable && flag == 's' {
                self.stdin = true;
                continue;
            }
            if enable && flag == 'n' {
                *noexec = true;
                continue;
            }
            let name = if matches!(flag, 'o' | 'O') {
                *index += 1;
                let name = args
                    .get(*index)
                    .and_then(|arg| arg.to_str())
                    .ok_or_else(|| {
                        CliError::new(format!("option '-{flag}/+{flag}' requires an option name"))
                    })?;
                if flag == 'O' {
                    self.add_shopt(name, enable)?;
                    continue;
                }
                crate::builtins::SET_OPTIONS
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(n, _)| *n)
                    .ok_or_else(|| CliError::new(format!("unknown shell option '{name}'")))?
            } else {
                crate::builtins::set_option_name_for_flag(flag)
                    .ok_or_else(|| CliError::new(format!("unknown option '{option}'")))?
            };
            match name {
                "allexport" | "errexit" | "errtrace" | "functrace" | "noclobber" | "noglob"
                | "nounset" | "xtrace" | "pipefail" => self.changes.push((name, enable)),
                "noexec" if enable => *noexec = true,
                _ => {
                    return Err(CliError::new(format!(
                        "unsupported startup option '{name}'"
                    )))
                }
            }
        }
        Ok(command)
    }
}

pub const HELP: &str = concat!(
    "jsh — a modern Bash-inspired shell with structured data pipelines\n\n",
    "Usage:\n",
    "  jsh [OPTIONS] [SCRIPT [ARG ...]]\n",
    "  jsh [OPTIONS] -c COMMAND [NAME [ARG ...]]\n",
    "  jsh context <list|show|last-failed|summary|search> [OPTIONS]\n\n",
    "  jsh doctor [--json] [--strict] [--rcfile FILE]\n",
    "  jsh research --help    Bounded experiments and jagent proposal bridge\n\n",
    "Input:\n",
    "  -c, --command COMMAND  Execute COMMAND; NAME becomes $0\n",
    "  -s, --stdin            Read commands from standard input\n",
    "      --argv0 NAME       Set $0 for a script file\n",
    "  -n, --noexec, --check  Parse input without executing it\n",
    "  -aefuxCET              Set shell options, e.g. -euc COMMAND\n",
    "  -o NAME, +o NAME       Enable or disable a shell option, e.g. -o pipefail\n",
    "  -O NAME, +O NAME       Set or clear a supported shopt option, e.g. -O nullglob\n",
    "  -i, --interactive      Require an editor (incompatible with --check/input)\n\n",
    "Startup (interactive shells only):\n",
    "      --norc             Do not load a startup file\n",
    "      --rcfile FILE      Load FILE instead of the default startup file\n",
    "      --session ID       Restore and persist terminal session ID\n\n",
    "Other:\n",
    "  context ...            Query structured command execution context\n",
    "  doctor ...             Diagnose startup, persistence, helpers, and AI\n",
    "  -h, --help             Print this help\n",
    "  -V, --version          Print version information\n",
    "      --                 Stop parsing options, e.g. -s -- -e or -c -- COMMAND\n\n",
    "Examples:\n",
    "  jsh -n ./job.jsh\n",
    "  jsh -euo pipefail -c 'from-ndjson --strict | math sum ms' < requests.jsonl\n",
    "  jsh -c 'help mapfile'\n\n",
    "With no SCRIPT, jsh is interactive when stdin is a terminal and otherwise\n",
    "executes commands read from stdin. Unknown options are errors.\n",
);

pub fn version() -> String {
    format!("jsh {}", env!("CARGO_PKG_VERSION"))
}

pub fn parse_env() -> Result<ParseResult, CliError> {
    let mut parsed = parse_args(std::env::args_os().collect(), false)?;
    if let ParseResult::Run(invocation) = &mut parsed {
        invocation.inherit_session();
    }
    Ok(parsed)
}

impl Invocation {
    fn inherit_session(&mut self) {
        if self.session_id.is_none() {
            self.session_id = std::env::var("JSH_SESSION_ID")
                .ok()
                .filter(|id| valid_session_id(id));
        }
    }
}

/// Parse the process command line, dispatch it, and return the process status.
pub fn entrypoint() -> i32 {
    dispatch(None)
}

/// Only the binary can grant access to the process environment before
/// shell initialization. Public parse/run and library callers never do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InitialEnv(());

/// Start the jsh executable.
///
/// # Safety
/// Call only at process startup with no other threads or signal handlers
/// that can modify the environment during the initial command probes.
#[doc(hidden)]
pub unsafe fn process_entrypoint() -> i32 {
    dispatch(Some(InitialEnv(())))
}

fn dispatch(initial_env: Option<InitialEnv>) -> i32 {
    let workspace = match workspace_execution() {
        Ok(workspace) => workspace,
        Err(status) => return status,
    };
    // Collect argv once. On Unix even args_os().nth(1) copies every argument,
    // which can include a large command string or thousands of positionals.
    let args: Vec<_> = std::env::args_os().collect();
    if workspace.is_none() {
        if args.get(1).and_then(|arg| arg.to_str()) == Some("research") {
            return crate::research::entrypoint();
        }
        #[cfg(feature = "ai")]
        if let Some(status) = crate::agent::internal_child_entrypoint(&args) {
            return status;
        }
    }
    let parsed = parse_args(args, workspace.is_some());
    if workspace.is_some()
        && !matches!(
            &parsed,
            Ok(ParseResult::Run(Invocation {
                input: Input::Command { .. },
                noexec: false,
                ..
            }))
        )
    {
        eprintln!("jsh: Workspace execution requires an executing -c command");
        return 74;
    }

    match parsed {
        Ok(ParseResult::Help) => write_immediate(HELP.as_bytes()),
        Ok(ParseResult::Version) => write_immediate(format!("{}\n", version()).as_bytes()),
        Ok(ParseResult::Context(args)) => crate::execution_context::run_args(&args),
        Ok(ParseResult::Doctor(args)) => crate::doctor::run_args(&args),
        Ok(ParseResult::Run(mut invocation)) => {
            // Explicit inputs cannot restore a terminal session.
            if matches!(invocation.input, Input::Auto) {
                invocation.inherit_session();
            }
            // Capture inherited dispositions only for the noninteractive
            // CLI, never while reusing shell state or running a supervisor.
            if workspace.is_none()
                && !invocation.noexec
                && (!matches!(invocation.input, Input::Auto) || !std::io::stdin().is_terminal())
            {
                invocation.shell_options.initial_env = initial_env;
                crate::signal::capture_cli_ignores();
            }
            run_with_workspace(invocation, workspace.as_ref())
        }
        Err(error) => {
            eprintln!("jsh: {error}");
            eprintln!("Try 'jsh --help' for more information.");
            2
        }
    }
}

fn write_immediate(bytes: &[u8]) -> i32 {
    match std::io::stdout().lock().write_all(bytes) {
        Ok(()) => 0,
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => 0,
        Err(error) => {
            eprintln!("jsh: cannot write output: {error}");
            74
        }
    }
}

/// Execute a previously parsed invocation.
pub fn run(invocation: Invocation) -> i32 {
    run_with_workspace(invocation, None)
}

fn workspace_execution() -> Result<Option<crate::execution::WorkspaceExecution>, i32> {
    crate::execution::WorkspaceExecution::take_from_environment().map_err(|error| {
        eprintln!(
            "jsh: invalid Workspace execution configuration ({:?})",
            error.kind()
        );
        74
    })
}

fn run_with_workspace(
    mut invocation: Invocation,
    workspace: Option<&crate::execution::WorkspaceExecution>,
) -> i32 {
    if workspace.is_some()
        && (invocation.noexec
            || !invocation.shell_options.is_empty()
            || !matches!(&invocation.input, Input::Command { .. }))
    {
        eprintln!("jsh: Workspace execution requires an executing -c command");
        return 74;
    }
    if invocation.noexec {
        return check_input(invocation.input);
    }

    let program = invocation.shell_options.input_arg0.take();
    let options = &invocation.shell_options;
    match invocation.input {
        Input::Command {
            command,
            arg0,
            args,
        } => match workspace {
            Some(binding) => crate::shell::run_workspace_command(&command, arg0, args, binding),
            None => crate::shell::run_cli_command(&command, arg0, args, options),
        },
        Input::Script { path, args } => {
            crate::shell::run_script_owned(&path, program, args, Some(options))
        }
        Input::Stdin { args } => crate::shell::run_stdin_owned(
            program.unwrap_or_else(|| "jsh".to_owned()),
            args,
            Some(options),
        ),
        Input::Auto if std::io::stdin().is_terminal() => run_interactive(invocation),
        Input::Auto if invocation.interactive => {
            eprintln!("jsh: option '-i/--interactive' requires a terminal");
            2
        }
        Input::Auto => crate::shell::run_stdin_owned(
            program.unwrap_or_else(|| "jsh".to_owned()),
            Vec::new(),
            Some(options),
        ),
    }
}

// Keep the editor's stack frame and raw-mode recovery hook off the script path.
#[inline(never)]
fn run_interactive(invocation: Invocation) -> i32 {
    install_terminal_panic_hook();
    let mut shell = crate::shell::Shell::new();
    shell.configure_startup(!invocation.no_config, invocation.rcfile);
    if let Some(session_id) = invocation.session_id {
        shell.restore_session(&session_id);
    }
    invocation.shell_options.apply(&mut shell.state);
    shell.run()
}

fn check_input(input: Input) -> i32 {
    let (source, label) = match input {
        Input::Command { command, .. } => (command, None),
        Input::Script { path, .. } => match crate::io_guard::read_regular_text_following(
            &crate::shell::resolve_script_path(&path),
            crate::shell::MAX_PROGRAM_BYTES,
        ) {
            Ok(content) => (content, Some(path.display().to_string())),
            Err(error) => {
                eprintln!("jsh: {}: {error}", path.display());
                return if error.kind() == std::io::ErrorKind::NotFound {
                    127
                } else {
                    126
                };
            }
        },
        Input::Stdin { .. } | Input::Auto => {
            let mut source = String::new();
            let mut stdin =
                std::io::stdin().take(crate::shell::MAX_PROGRAM_BYTES.saturating_add(1) as u64);
            if let Err(error) = stdin.read_to_string(&mut source) {
                eprintln!("jsh: stdin: {error}");
                return 1;
            }
            if source.len() > crate::shell::MAX_PROGRAM_BYTES {
                eprintln!(
                    "jsh: stdin: program exceeds the {} byte limit",
                    crate::shell::MAX_PROGRAM_BYTES
                );
                return 1;
            }
            (source, Some("stdin".to_string()))
        }
    };

    match crate::parser::parse::Parser::new(&source).check_program() {
        Ok(()) => 0,
        Err(error) => {
            match label {
                Some(label) => eprintln!("jsh: {label}: {error}"),
                None => eprintln!("jsh: {error}"),
            }
            2
        }
    }
}

fn install_terminal_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = crossterm::terminal::disable_raw_mode();
        default_hook(info);
    }));
}

pub fn parse_from<I, T>(args: I) -> Result<ParseResult, CliError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    parse_args(args.into_iter().map(Into::into).collect(), false)
}

fn parse_args(mut args: Vec<OsString>, supervised: bool) -> Result<ParseResult, CliError> {
    // `context` is a process-level query action, not a script path. Keep the
    // recognition deliberately before ordinary option/script parsing so the
    // shell never attempts to open a file literally named `context`.
    if args.get(1).and_then(|arg| arg.to_str()) == Some("context") {
        return Ok(ParseResult::Context(utf8_args(args, 2)?));
    }
    if args.get(1).and_then(|arg| arg.to_str()) == Some("doctor") {
        return Ok(ParseResult::Doctor(utf8_args(args, 2)?));
    }

    let mut noexec = false;
    let mut interactive = false;
    let mut no_config = false;
    let mut rcfile = None;
    let mut session_id = None;
    let mut index = 1usize;
    let mut command = false;
    let mut inline_command = None;
    let mut shell_options = StartupOptions::default();

    // Short -c and -s select the input but do not end option parsing.
    // The first operand or an explicit terminator fixes the boundary.
    while let Some(raw) = args.get(index) {
        if !matches!(raw.as_encoded_bytes().first(), Some(b'-' | b'+')) {
            break;
        }
        let Some(option) = raw.to_str() else { break };
        match option {
            "--" => {
                index += 1;
                break;
            }
            "-" if command || shell_options.stdin => {
                index += 1;
                break;
            }
            // Unlike a lone minus, a lone plus is an empty option group.
            "+" if command || shell_options.stdin => {
                index += 1;
                continue;
            }
            "-" => break,
            _ if (command || shell_options.stdin) && option.starts_with("--") => {
                return Err(CliError::new(format!("unknown option '{option}'")));
            }
            "-h" | "--help" => return Ok(ParseResult::Help),
            "-V" | "--version" => return Ok(ParseResult::Version),
            "-n" | "--noexec" | "--check" => {
                noexec = true;
                index += 1;
                continue;
            }
            "-i" | "--interactive" => {
                interactive = true;
                index += 1;
                continue;
            }
            "--norc" => {
                no_config = true;
                index += 1;
                continue;
            }
            "--rcfile" => {
                if rcfile.is_some() {
                    return Err(CliError::new(
                        "option '--rcfile' may only be specified once",
                    ));
                }
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| CliError::new("option '--rcfile' requires a file"))?;
                if value.is_empty() {
                    return Err(CliError::new("option '--rcfile' requires a file"));
                }
                rcfile = Some(PathBuf::from(value));
                index += 2;
                continue;
            }
            "--session" => {
                if session_id.is_some() {
                    return Err(CliError::new(
                        "option '--session' may only be specified once",
                    ));
                }
                let value = required_utf8(&args, index + 1, "option '--session' requires an ID")?;
                if !valid_session_id(&value) {
                    return Err(CliError::new(
                        "session ID must be 1-128 ASCII letters, digits, '-' or '_'",
                    ));
                }
                session_id = Some(value);
                index += 2;
                continue;
            }
            _ if option.starts_with("--rcfile=") => {
                if rcfile.is_some() {
                    return Err(CliError::new(
                        "option '--rcfile' may only be specified once",
                    ));
                }
                let value = &option["--rcfile=".len()..];
                if value.is_empty() {
                    return Err(CliError::new("option '--rcfile' requires a file"));
                }
                rcfile = Some(PathBuf::from(value));
                index += 1;
                continue;
            }
            _ if option.starts_with("--session=") => {
                if session_id.is_some() {
                    return Err(CliError::new(
                        "option '--session' may only be specified once",
                    ));
                }
                let value = &option["--session=".len()..];
                if !valid_session_id(value) {
                    return Err(CliError::new(
                        "session ID must be 1-128 ASCII letters, digits, '-' or '_'",
                    ));
                }
                session_id = Some(value.to_string());
                index += 1;
                continue;
            }
            "--argv0" => {
                if shell_options.input_arg0.is_some() {
                    return Err(CliError::new("option '--argv0' may only be specified once"));
                }
                shell_options.input_arg0 = Some(required_utf8(
                    &args,
                    index + 1,
                    "option '--argv0' requires a name",
                )?);
                index += 2;
                continue;
            }
            "--command" => {
                command = true;
                index += 1;
                break;
            }
            _ if option.starts_with("--command=") => {
                command = true;
                inline_command = Some(option["--command=".len()..].to_owned());
                index += 1;
                break;
            }
            "--stdin" => {
                shell_options.stdin = true;
                index += 1;
                if args.get(index).is_some_and(|arg| arg == "--") {
                    index += 1;
                }
                break;
            }
            _ if option.starts_with("--") => {
                return Err(CliError::new(format!("unknown option '{option}'")));
            }
            _ if option.starts_with('+')
                && (option.len() == 1
                    || !option[1..].chars().all(|c| "aefuxCEToO".contains(c))) =>
            {
                break;
            }
            "-c" => command = true,
            "-s" => shell_options.stdin = true,
            _ => command |= shell_options.parse_flags(&args, &mut index, option, &mut noexec)?,
        }
        index += 1;
        // A Workspace supervisor binds the exact word following -c. Never
        // reinterpret that word as a flag and run a positional as code.
        if supervised && (command || shell_options.stdin) {
            break;
        }
    }

    let stdin = shell_options.stdin || args.get(index).is_none_or(|path| path == "-");
    if shell_options.input_arg0.is_some() && (command || stdin) {
        return Err(CliError::new("option '--argv0' requires a script file"));
    }
    if !command && stdin {
        shell_options.input_arg0 = args
            .first_mut()
            .and_then(|name| std::mem::take(name).into_string().ok());
    }
    let input = if command {
        let mut argv = args.into_iter();
        let program = argv.next().unwrap_or_default();
        let mut trailing = argv.skip(index - 1).map(utf8_arg);
        let command = match inline_command {
            Some(command) => command,
            None => trailing
                .next()
                .transpose()?
                .ok_or_else(|| CliError::new("option '-c/--command' requires a command string"))?,
        };
        let arg0 = trailing.next().transpose()?.unwrap_or_else(|| {
            // Bash keeps the original invocation spelling, even a relative
            // path. Retain the Workspace contract for approved commands.
            if !supervised {
                return program.into_string().unwrap_or_else(|_| "jsh".to_owned());
            }
            std::path::Path::new(&program)
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .unwrap_or("jsh")
                .to_owned()
        });
        Input::Command {
            command,
            arg0,
            args: trailing.collect::<Result<_, _>>()?,
        }
    } else if shell_options.stdin {
        // Stdin alone is fully represented by Input::Stdin.
        shell_options.stdin = false;
        Input::Stdin {
            args: utf8_args(args, index)?,
        }
    } else if let Some(path) = args.get_mut(index) {
        if path == "-" {
            Input::Stdin {
                args: utf8_args(args, index + 1)?,
            }
        } else {
            Input::Script {
                path: PathBuf::from(std::mem::take(path)),
                args: utf8_args(args, index + 1)?,
            }
        }
    } else if noexec {
        Input::Stdin { args: Vec::new() }
    } else {
        Input::Auto
    };
    finish(
        input,
        noexec,
        interactive,
        no_config,
        rcfile,
        session_id,
        shell_options,
    )
}

fn finish(
    input: Input,
    noexec: bool,
    interactive: bool,
    no_config: bool,
    rcfile: Option<PathBuf>,
    session_id: Option<String>,
    shell_options: StartupOptions,
) -> Result<ParseResult, CliError> {
    if no_config && rcfile.is_some() {
        return Err(CliError::new("options '--norc' and '--rcfile' conflict"));
    }
    if interactive && noexec {
        return Err(CliError::new(
            "options '-i/--interactive' and '-n/--noexec' conflict",
        ));
    }
    if interactive && !matches!(&input, Input::Auto) {
        return Err(CliError::new(
            "option '-i/--interactive' cannot be combined with an explicit input",
        ));
    }
    Ok(ParseResult::Run(Invocation {
        input,
        noexec,
        interactive,
        no_config,
        rcfile,
        session_id,
        shell_options,
    }))
}

fn required_utf8(args: &[OsString], index: usize, missing: &str) -> Result<String, CliError> {
    let value = args.get(index).ok_or_else(|| CliError::new(missing))?;
    utf8_arg(value.clone())
}

fn utf8_arg(value: OsString) -> Result<String, CliError> {
    value
        .into_string()
        .map_err(|_| CliError::new("command-line argument is not valid UTF-8"))
}

fn utf8_args(args: Vec<OsString>, start: usize) -> Result<Vec<String>, CliError> {
    args.into_iter().skip(start).map(utf8_arg).collect()
}

fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_dispatch_is_distinct_from_an_empty_option_list() {
        for (flags, eligible) in [
            (&["-euo", "pipefail"][..], true),
            (&["-o", "nounset", "+u"], true),
            (&["-s"], false),
            (&["-x"], false),
            (&["-e", "-f"], false),
            (&["-O", "lastpipe"], false),
            (&["+O", "globstar"], false),
        ] {
            let args = std::iter::once("jsh")
                .chain(flags.iter().copied())
                .chain(["-c", "true"]);
            let ParseResult::Run(run) = parse_from(args).unwrap() else {
                panic!("expected execution");
            };
            // Supervised execution always checks is_empty.
            assert!(!run.shell_options.is_empty());
            assert_eq!(run.shell_options.allows_standalone(), eligible, "{flags:?}");
        }
    }

    fn run(args: &[&str]) -> Invocation {
        match parse_from(args).unwrap() {
            ParseResult::Run(invocation) => invocation,
            other => panic!("expected invocation, got {other:?}"),
        }
    }

    #[test]
    fn command_assigns_arg0_and_positionals_like_bash() {
        let invocation = run(&["jsh", "-c", "echo $0 $1 $#", "worker", "one", "two"]);
        assert_eq!(
            invocation.input,
            Input::Command {
                command: "echo $0 $1 $#".into(),
                arg0: "worker".into(),
                args: vec!["one".into(), "two".into()],
            }
        );
    }

    #[test]
    fn command_defaults_arg0_to_original_invocation_path() {
        let invocation = run(&["/usr/bin/jsh", "-c", "true"]);
        assert_eq!(
            invocation.input,
            Input::Command {
                command: "true".into(),
                arg0: "/usr/bin/jsh".into(),
                args: Vec::new(),
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn command_rejects_non_utf8_text_and_arguments_but_falls_back_for_program_name() {
        use std::os::unix::ffi::OsStringExt;
        let invalid = OsString::from_vec(vec![0xff]);
        for prefix in [
            &["jsh", "-c"][..],
            &["jsh", "-c", "true"],
            &["jsh", "--command=true", "worker"],
            &["jsh", "-s", "--"],
            &["jsh", "script"],
        ] {
            let args = prefix
                .iter()
                .copied()
                .map(OsString::from)
                .chain([invalid.clone()]);
            assert!(parse_from(args).is_err());
        }
        assert_eq!(
            parse_from([invalid, "-c".into(), "true".into()]),
            parse_from(["jsh", "-c", "true"])
        );
    }

    #[test]
    fn script_stops_option_parsing() {
        let invocation = run(&["jsh", "script.jsh", "--norc", "x"]);
        assert_eq!(
            invocation.input,
            Input::Script {
                path: PathBuf::from("script.jsh"),
                args: vec!["--norc".into(), "x".into()],
            }
        );
        assert!(!invocation.no_config);
    }

    #[test]
    fn double_dash_allows_dash_prefixed_script() {
        let invocation = run(&["jsh", "--", "-script.jsh", "x"]);
        assert_eq!(
            invocation.input,
            Input::Script {
                path: PathBuf::from("-script.jsh"),
                args: vec!["x".into()],
            }
        );
    }

    #[test]
    fn explicit_stdin_has_positionals() {
        let invocation = run(&["jsh", "-n", "-s", "a", "b"]);
        assert!(invocation.noexec);
        assert_eq!(
            invocation.input,
            Input::Stdin {
                args: vec!["a".into(), "b".into()]
            }
        );
    }

    #[test]
    fn validates_errors_and_conflicts() {
        assert!(parse_from(["jsh", "--wat"]).is_err());
        assert!(parse_from(["jsh", "--argv0"]).is_err());
        assert!(parse_from(["jsh", "--argv0", "name", "-"]).is_err());
        assert!(parse_from(["jsh", "--argv0", "name", "-c", "true"]).is_err());
        assert!(parse_from(["jsh", "--argv0", "a", "--argv0", "b", "script"]).is_err());
        assert!(parse_from(["jsh", "-c"]).is_err());
        assert!(parse_from(["jsh", "--rcfile"]).is_err());
        assert!(parse_from(["jsh", "--norc", "--rcfile", "x"]).is_err());
        assert!(parse_from(["jsh", "--session", "../bad"]).is_err());
        assert!(parse_from(["jsh", "-i", "-n"]).is_err());
        assert!(parse_from(["jsh", "--rcfile="]).is_err());
        assert!(parse_from(["jsh", "--session="]).is_err());
        assert!(parse_from(["jsh", "--rcfile", "one", "--rcfile=two"]).is_err());
        assert!(parse_from(["jsh", "--session", "one", "--session=two"]).is_err());
    }

    #[test]
    fn long_options_accept_equals_values() {
        let invocation = run(&[
            "jsh",
            "--rcfile=custom.jsh",
            "--session=tab-7",
            "--command=echo $0:$1",
            "worker",
            "value",
        ]);
        assert_eq!(invocation.rcfile, Some(PathBuf::from("custom.jsh")));
        assert_eq!(invocation.session_id.as_deref(), Some("tab-7"));
        assert_eq!(
            invocation.input,
            Input::Command {
                command: "echo $0:$1".into(),
                arg0: "worker".into(),
                args: vec!["value".into()],
            }
        );
    }

    #[test]
    fn recognizes_immediate_actions() {
        assert_eq!(parse_from(["jsh", "--help"]).unwrap(), ParseResult::Help);
        assert_eq!(
            parse_from(["jsh", "--version"]).unwrap(),
            ParseResult::Version
        );
        assert_eq!(
            parse_from(["jsh", "context", "list", "-n", "3", "--json"]).unwrap(),
            ParseResult::Context(vec![
                "list".into(),
                "-n".into(),
                "3".into(),
                "--json".into(),
            ])
        );
        assert_eq!(
            parse_from(["jsh", "doctor", "--json"]).unwrap(),
            ParseResult::Doctor(vec!["--json".into()])
        );
    }

    #[test]
    fn context_is_an_action_but_double_dash_still_allows_a_script_named_context() {
        assert!(matches!(
            parse_from(["jsh", "context", "show", "jsh-1"]).unwrap(),
            ParseResult::Context(_)
        ));
        let invocation = run(&["jsh", "--", "context", "arg"]);
        assert_eq!(
            invocation.input,
            Input::Script {
                path: PathBuf::from("context"),
                args: vec!["arg".into()],
            }
        );
    }

    #[test]
    fn doctor_is_an_action_but_double_dash_still_allows_a_script_named_doctor() {
        assert!(matches!(
            parse_from(["jsh", "doctor", "--json"]).unwrap(),
            ParseResult::Doctor(_)
        ));
        let invocation = run(&["jsh", "--", "doctor", "arg"]);
        assert_eq!(
            invocation.input,
            Input::Script {
                path: PathBuf::from("doctor"),
                args: vec!["arg".into()],
            }
        );
    }
}
