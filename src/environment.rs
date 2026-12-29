use std::collections::{HashMap, HashSet};
use std::env;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};

use serde::{Deserialize, Serialize};

use crate::job::JobTable;
use crate::parser::ast::CompoundCommand;

const PATH_SCAN_QUEUE_CAPACITY: usize = 1;
const MAX_PATH_SCAN_VALUE_BYTES: usize = 1024 * 1024;
const MAX_PATH_CACHE_ENTRIES: usize = 65_536;
const MAX_PATH_CACHE_BYTES: usize = 8 * 1024 * 1024;
static NEXT_PATH_SCAN: AtomicU64 = AtomicU64::new(1);

/// Longest `JSH_REAL_HOME` that will be honoured. A home directory is a path
/// like any other; the bound only stops a pathological value from propagating
/// into every expanded word for the rest of the session.
const MAX_REAL_HOME_BYTES: usize = 4096;

/// The home directory for paths a *person* writes: `~`, `cd` with no argument,
/// the `~/…` abbreviation in the prompt and in completions.
///
/// This is deliberately not the same question as "where does this shell keep
/// its own state". `dirs::home_dir` answers the second one, and history,
/// session snapshots, bookmarks and the frecency database all keep asking it.
/// The two answers differ in exactly one situation: `jsh-remote.sh --incognito`
/// points `HOME` at a sandbox so that nothing jsh writes can survive the
/// session, and sets `JSH_REAL_HOME` to the account's actual home so that the
/// person at the keyboard still gets `cd ~` and a `~/project` prompt.
///
/// Reading a startup file from the real home follows the same rule: reading it
/// changes nothing, and anything inside it that *writes* to `$HOME` still lands
/// in the sandbox, because `$HOME` itself is untouched by this function.
///
/// A value that is not an absolute path to an existing directory is ignored
/// rather than rejected: an unusable override must not stop a shell starting.
pub(crate) fn resolve_home_dir() -> PathBuf {
    real_home_override(env::var_os("JSH_REAL_HOME").as_deref())
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| PathBuf::from("/")))
}

/// The override half of [`resolve_home_dir`], parameterised on the raw value so
/// it is testable without mutating the process environment.
fn real_home_override(raw: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let raw = raw?;
    if raw.is_empty() || raw.len() > MAX_REAL_HOME_BYTES {
        return None;
    }
    let candidate = PathBuf::from(raw);
    if !candidate.is_absolute() || !candidate.is_dir() {
        return None;
    }
    Some(candidate)
}

fn bounded_path_value(value: &str) -> String {
    if value.len() <= MAX_PATH_SCAN_VALUE_BYTES {
        return value.to_string();
    }
    let mut end = MAX_PATH_SCAN_VALUE_BYTES;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_string()
}

fn scan_path_commands(path: &str) -> Vec<String> {
    scan_path_commands_with_limits(path, MAX_PATH_CACHE_ENTRIES, MAX_PATH_CACHE_BYTES)
}

fn scan_path_commands_with_limits(path: &str, max_entries: usize, max_bytes: usize) -> Vec<String> {
    let mut cache = Vec::new();
    let mut bytes = 0usize;
    let mut visited = HashSet::new();
    'directories: for dir in path.split(':') {
        if !visited.insert(dir) {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                if let Ok(ft) = entry.file_type() {
                    if ft.is_file() || ft.is_symlink() {
                        if let Some(name) = entry.file_name().to_str() {
                            if !crate::terminal_text::is_safe_inline(name) {
                                continue;
                            }
                            if cache.len() >= max_entries
                                || bytes.saturating_add(name.len()) > max_bytes
                            {
                                break 'directories;
                            }
                            bytes += name.len();
                            cache.push(name.to_string());
                        }
                    }
                }
            }
        }
    }
    cache.sort_unstable();
    cache.dedup();
    cache
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EditingMode {
    Emacs,
    Vi,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ConfigSource {
    Bashrc, // 使用 .bashrc，直接用 bash 执行
    Jshrc,  // 使用 .jshrc，用 jsh 解析器执行
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PromptStyle {
    Full,    // user@host ~/path (branch) took duration ❯
    Compact, // user ~/path (branch) ❯
    Minimal, // ~/path ❯
    #[default]
    Auto, // Automatically choose based on terminal width
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellOpts {
    pub errexit: bool, // set -e
    #[serde(default)]
    pub nounset: bool, // set -u
    pub xtrace: bool,  // set -x
    #[serde(default)]
    pub noclobber: bool, // set -C
    pub pipefail: bool, // set -o pipefail
    pub globstar: bool, // set -o globstar
    pub dotglob: bool, // shopt dotglob: match hidden files
    pub nullglob: bool, // shopt nullglob: empty string for no matches
    pub failglob: bool, // shopt failglob: error on no matches
    pub extglob: bool, // shopt extglob: extended glob patterns
    pub nocaseglob: bool, // shopt nocaseglob: case-insensitive matching
    pub noglob: bool,  // shopt noglob: disable pathname expansion
    pub lastpipe: bool, // shopt lastpipe: last pipe component in current shell
    pub autocd: bool,  // shopt autocd: cd to bare directory names
    pub cdspell: bool, // shopt cdspell: correct cd spelling errors
    pub checkwinsize: bool, // shopt checkwinsize: update LINES/COLUMNS
    pub inherit_errexit: bool, // shopt inherit_errexit: subshells inherit errexit
    pub config_source: ConfigSource, // which config file to use: .bashrc or .jshrc
    /// On/off state of the `set -o` names bash accepts but jsh does not model
    /// (`allexport`, `monitor`, `posix`, ...). They are remembered rather than
    /// dropped so the `eval "$(set +o)"` save/restore idiom round-trips, and so
    /// `set -o NAME` for a real bash option is never mistaken for an operand.
    #[serde(default)]
    pub tracked_opts: HashMap<String, bool>,
    /// On/off state of the `shopt` names bash accepts but jsh does not model
    /// (`histappend`, `progcomp`, `expand_aliases`, ...). Remembered for the
    /// same reason as `tracked_opts`: a `.bashrc` full of `shopt -s` lines must
    /// not spray "invalid option name" errors, and a later `shopt NAME` has to
    /// answer with what was set.
    #[serde(default)]
    pub shopt_opts: HashMap<String, bool>,
}

impl Default for ShellOpts {
    fn default() -> Self {
        ShellOpts {
            errexit: false,
            nounset: false,
            xtrace: false,
            noclobber: false,
            pipefail: false,
            globstar: true,
            dotglob: false,
            nullglob: false,
            failglob: false,
            extglob: false,
            nocaseglob: false,
            noglob: false,
            lastpipe: false,
            autocd: false,
            cdspell: false,
            checkwinsize: false,
            inherit_errexit: false,
            config_source: ConfigSource::Bashrc,
            tracked_opts: HashMap::new(),
            shopt_opts: HashMap::new(),
        }
    }
}

/// True if `name` is a shell identifier (`[A-Za-z_][A-Za-z0-9_]*`) — the only
/// spelling bash's `export`, `unset` and `declare` accept as a variable name.
pub fn is_valid_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c == '_' || c.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// True if `name` may be handed to the C environment.
///
/// `std::env::set_var` / `remove_var` PANIC — killing the whole shell with exit
/// 101 — on an empty name, a name containing `=`, or an interior NUL. A typo
/// such as `export =` must not be able to do that, so every call goes through
/// the two helpers below.
fn env_name_ok(name: &str) -> bool {
    !name.is_empty() && !name.contains('=') && !name.contains('\0')
}

pub(crate) fn set_env_checked(name: &str, value: impl AsRef<std::ffi::OsStr>) {
    let value = value.as_ref();
    if env_name_ok(name) && !value.as_encoded_bytes().contains(&0) {
        env::set_var(name, value);
    }
}

pub(crate) fn remove_env_checked(name: &str) {
    if env_name_ok(name) {
        env::remove_var(name);
    }
}

/// The controlling terminal's `(columns, rows)`, or `None` without one.
///
/// This deliberately avoids `crossterm::terminal::size()`: when the ioctl
/// fails — every `jsh -c`, script, or pipeline without a terminal — that call
/// falls back to running `tput cols` and `tput lines` through `PATH`. That put
/// two process spawns on every shell start and resolved a helper through
/// mutable shell state, which jsh never does for its other helpers.
pub(crate) fn query_terminal_size() -> Option<(u16, u16)> {
    let size = crossterm::terminal::window_size().ok()?;
    (size.columns > 0 && size.rows > 0).then_some((size.columns, size.rows))
}

/// Hook lists for shell events.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShellHooks {
    pub precmd: Vec<String>,  // run before each prompt
    pub preexec: Vec<String>, // run before each command
    pub chpwd: Vec<String>,   // run after directory change
}

/// Completion specification for a command.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionSpec {
    pub command: String,
    pub word_list: Option<Vec<String>>,
    pub function: Option<String>,
    pub directory: bool,
    pub file: bool,
    /// `-A <action>` and the short flags that stand for one (`-c`, `-u`,
    /// `-v`, …). Several may apply to one command, as bash allows.
    #[serde(default)]
    pub actions: Vec<String>,
    pub glob_pattern: Option<String>,
    pub filter_pattern: Option<String>,
    pub prefix: Option<String>,
    pub suffix: Option<String>,
}

/// How bash recovers from an error that stops a command before it runs.
///
/// A non-interactive bash discards the rest of the input line and reads the
/// next one (`echo $((1/0)); echo skipped` newline `echo runs`), but inside a
/// subshell the subshell exits. `eval`, `source` and trap actions recover
/// line by line within their own text. Some errors end the program instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbortKind {
    /// Skip the rest of the line; under `set -e` exit. Bad substitutions,
    /// failglob, refused assignment statements.
    Line,
    /// Parameter expansion could not assign its default value.
    AssignmentExpansion,
    /// Skip the rest of the line, even under `set -e`: an arithmetic error
    /// during expansion or certain invalid compound assignment targets.
    Arithmetic,
    /// An assignment or index calculation stopped. A command string ends;
    /// file input skips to its next line after unwinding nested execution.
    AssignmentArithmetic,
    /// Extra shift operands discard the outer command line, or the whole
    /// program for -c, even when the error occurs inside a function.
    ShiftUsage,
    /// End the program.
    Fatal,
    /// End the program, with status 127 for a `-c` string: an unset
    /// parameter under `set -u`, or `${x:?}`.
    Unbound,
}

/// Function invocations hold one reference to the body they started with.
/// A recursive call can pick up a redefinition, and an unset cannot change
/// the body of a call that is already running. A snapshot owns its bodies.
#[derive(Clone, Debug, Default)]
pub struct FunctionTable(HashMap<String, Arc<CompoundCommand>>);

impl FunctionTable {
    pub fn insert(&mut self, name: String, body: CompoundCommand) -> Option<CompoundCommand> {
        self.0
            .insert(name, Arc::new(body))
            .map(Arc::unwrap_or_clone)
    }

    pub fn remove(&mut self, name: &str) -> Option<CompoundCommand> {
        self.0.remove(name).map(Arc::unwrap_or_clone)
    }

    pub fn get(&self, name: &str) -> Option<&CompoundCommand> {
        self.0.get(name).map(Arc::as_ref)
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut CompoundCommand> {
        self.0.get_mut(name).map(Arc::make_mut)
    }

    pub fn contains_key(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    pub fn keys(&self) -> impl ExactSizeIterator<Item = &String> {
        self.0.keys()
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&String, &CompoundCommand)> {
        self.0.iter().map(|(name, body)| (name, body.as_ref()))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub(crate) fn resolve(&self, name: &str) -> Option<Arc<CompoundCommand>> {
        self.0.get(name).cloned()
    }
}

impl std::ops::Index<&str> for FunctionTable {
    type Output = CompoundCommand;

    fn index(&self, name: &str) -> &Self::Output {
        &self.0[name]
    }
}

impl From<HashMap<String, CompoundCommand>> for FunctionTable {
    fn from(bodies: HashMap<String, CompoundCommand>) -> Self {
        Self(
            bodies
                .into_iter()
                .map(|(name, body)| (name, Arc::new(body)))
                .collect(),
        )
    }
}

pub struct ShellState {
    /// Global shell variables, the outermost scope. Variables inherited from
    /// the environment start here with the export attribute; see
    /// `crate::variables` for the scoping rules and the attribute model.
    pub globals: HashMap<String, crate::variables::Variable>,
    /// Function scopes, and the temporary scopes of `NAME=value cmd` prefix
    /// assignments, innermost last.
    pub local_vars_stack: Vec<crate::variables::VarScope>,
    /// Locals hidden by a later prefixed declaration in the same function.
    pub(crate) shadowed_locals: Vec<crate::variables::ShadowedLocal>,
    /// While expanding a command's prefix, earlier bindings are visible
    /// to later values. Redirect targets still use the caller's scope.
    pub(crate) expanding_prefix: Option<crate::variables::PendingPrefix>,
    /// Temporary scope of the currently dispatched command only. An
    /// enclosing function or eval can also have temporary bindings.
    pub(crate) has_command_prefix: bool,
    /// State behind the dynamic special variables (`RANDOM`, `SECONDS`, ...).
    pub dynamic: crate::variables::DynamicVars,
    /// An assignment was refused (readonly variable, malformed `-i` value,
    /// bad array subscript) since this was last taken. The message is already
    /// on stderr. See [`ShellState::take_assignment_failure`].
    pub assignment_failed: bool,
    /// The shell's own pid, which `$$` reports even inside subshells.
    pub shell_pid: u32,
    pub aliases: HashMap<String, String>,
    pub functions: FunctionTable,
    /// Bash function attributes are independent of variables with the same name.
    pub(crate) function_attrs: HashMap<String, crate::variables::VarAttrs>,
    pub last_exit_code: i32,
    pub last_bg_pid: Option<u32>,
    pub interactive: bool,
    pub home_dir: PathBuf,
    pub hostname: String,
    path_cache: Option<Vec<String>>,
    path_cache_revision: u64,
    path_hash: u64,
    path_scan_rx: Option<mpsc::Receiver<Vec<String>>>,
    /// Invocation name exposed as shell parameter `$0`.
    ///
    /// Unlike ordinary positional parameters, this is preserved across shell
    /// function calls and `source` invocations.
    pub arg0: String,
    pub positional_params: Vec<String>,
    pub positional_stack: Vec<Vec<String>>,
    pub dir_stack: Vec<PathBuf>,
    pub shell_opts: ShellOpts,
    pub traps: HashMap<String, String>,
    pub pipestatus: Vec<i32>,
    /// Deferred word-expansion failure (for example an unmatched failglob).
    /// Expansion returns vectors for compatibility, so the executor consumes
    /// this immediately after `expand_words`.
    pub expansion_error: Option<String>,
    /// How bash recovers from the pending `expansion_error`, recorded with
    /// the message it applies to. See [`ShellState::raise_expansion_error`].
    pub expansion_error_kind: Option<(String, AbortKind)>,
    /// Stop the remainder of the current command line after an error such as
    /// a failed expansion or a refused assignment. Unlike `errexit`, failglob
    /// aborts the list even when `set -e` is disabled.
    pub abort_current_program: bool,
    /// The abort ends the whole program (a script, a `-c` string) rather
    /// than just the rest of its line. See [`ShellState::abort_program`].
    pub abort_fatal: bool,
    /// Recover from this abort at the outer input line, past eval/source
    /// and trap actions.
    pub(crate) abort_to_outer_line: bool,
    /// Number of active calls to the program executor.
    pub(crate) program_depth: usize,
    /// This process is a subshell (`( )`, a pipeline stage, a command
    /// substitution, ...). An error that would skip one line of the main
    /// shell's input ends a subshell instead.
    pub in_subshell: bool,
    /// A pipeline stage forked directly by the outer shell keeps its input mode.
    pub(crate) outer_pipeline_stage: bool,
    /// Process group inherited by commands running inside a shell job.
    pub(crate) job_pgid: Option<nix::unistd::Pid>,
    /// The refused assignment was a malformed `-i` value, which bash treats
    /// as fatal rather than skipping the rest of the line.
    pub assignment_failure_fatal: bool,
    /// The shell is running a `-c` command string.
    pub command_string: bool,
    /// Standard input was requested (the s in Bash's $-, even with -c).
    pub stdin_input: bool,
    /// Nesting depth for contexts where Bash ignores `errexit` (the tested
    /// operands of `&&`, `||`, `!`, and shell-condition command lists).
    pub errexit_suppression_depth: usize,
    /// A non-exempt failure has requested unwinding the current program. This
    /// survives nested loops/functions until the next independently run program.
    pub errexit_status: Option<i32>,
    /// The last directly executed compound inherited its status from an
    /// exempt AND/OR/negation context. Simple command boundaries clear this.
    pub last_failure_exempt: bool,
    // PIDs of process-substitution children awaiting non-blocking reaping.
    pub procsub_pids: Vec<i32>,
    /// Endpoints backing /dev/fd paths through execution of their pipeline.
    /// Nested pipelines own a suffix. A permanent user redirect can take
    /// over a slot, so keep its position until the original scope ends.
    pub(crate) procsub_fds: Vec<Option<std::os::fd::OwnedFd>>,
    /// State private to individual builtins (getopts position, `enable -n`,
    /// the `hash` table, the shell start time for `printf %(...)T`).
    pub builtin_state: crate::builtins::BuiltinState,
    pub jobs: JobTable,
    // Hooks (Phase 4)
    pub hooks: ShellHooks,
    // Completion specs (Phase 7)
    pub completion_specs: HashMap<String, CompletionSpec>,
    // Notification threshold (Phase 8)
    pub notification_threshold: std::time::Duration,
    // Last command duration for rprompt
    pub last_command_duration: Option<std::time::Duration>,
    // Editing mode (vi or emacs)
    pub editing_mode: EditingMode,
    // Prompt style and terminal width
    pub prompt_style: PromptStyle,
    pub terminal_width: usize,
    // Loop control flow (break/continue)
    pub loop_break: bool,
    pub loop_continue: bool,
    /// Number of active loop constructs in the current execution context.
    pub loop_depth: usize,
    /// `break N`/`continue N`: how many loops beyond the innermost the
    /// pending `loop_break`/`loop_continue` still has to leave.
    pub loop_unwind_levels: usize,
    // Function return control flow
    pub return_requested: bool,
    pub return_value: i32,
    /// Number of active function/source contexts in which `return` is valid.
    pub return_depth: usize,
    /// Last executed command line (for sequential command suggestions)
    pub last_command: Option<String>,
    /// Cached git branch for current directory (avoids filesystem I/O per keystroke)
    pub cached_git_branch: Option<String>,
    /// Tracking remote for the current branch, discovered together with the branch.
    pub cached_git_remote: Option<String>,
    /// Local branch names, most recently committed first, refreshed with the
    /// rest of the Git cache once per prompt.
    pub cached_git_branches: Vec<String>,
    /// Git worktree state, refreshed once before each prompt.
    pub cached_git_has_staged: bool,
    pub cached_git_has_unstaged: bool,
    pub cached_git_has_conflicts: bool,
    pub cached_git_ahead: usize,
    pub cached_git_behind: usize,
    /// Extensible completion spec registry (Phase 3: spec system)
    pub spec_registry: crate::completion_spec::SpecRegistry,
    /// Workflow registry (Phase 4: parameterized command templates)
    pub workflow_registry: crate::workflows::WorkflowRegistry,
    /// Typed let-bindings (Phase 5a foundation; populated by `let` in 5b).
    pub let_vars: HashMap<String, crate::value::Value>,
    /// Phase 5b: closure literals (`{|x|...}`) seen as command arguments are
    /// stashed here and referenced via a sentinel string returned by expansion.
    /// Cleared at the start of each top-level command so it does not grow.
    pub inline_closures: Vec<std::sync::Arc<crate::value::ClosureData>>,
    /// Number of fork() calls executed for pipelines (test instrumentation).
    pub fork_count: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Phase 14a: structured error from the most recent failing value-aware
    /// builtin or closure body. Populated alongside the conventional i32 exit
    /// code so `try { ... } catch { |e| ... }` can surface a Record `{msg, code}`
    /// to the handler. Cleared on success and at the entry of each `try` block.
    pub last_error: Option<crate::value::Value>,
    /// Phase 15c: signatures registered for user-defined functions via `def`.
    /// Looked up alongside the static `SIGNATURES` so `help my-fn` works and
    /// `my-fn` calls can validate args.
    pub user_signatures: HashMap<String, crate::signature::RuntimeSignature>,
    /// Phase 15c: typed user functions — name → closure body. The closure
    /// captures let_vars at def time, like inline `{||...}` closures.
    pub user_typed_fns: HashMap<String, std::sync::Arc<crate::value::ClosureData>>,
    /// Exit status of the most recently completed command substitution, or
    /// `None` when none has run since the last command. Bash gives a command
    /// made up of nothing but assignments the status of the last command
    /// substitution in it (`out=$(false)` leaves `$?` at 1), which is the only
    /// way that status is observable.
    ///
    /// Set by `expand::expand_command_sub` when it reaps the child; consumed by
    /// `executor::execute_simple`.
    pub last_command_sub_status: Option<i32>,
    /// Command and process substitutions repeat the first character of PS4.
    pub(crate) substitution_depth: usize,
    /// Command text a builtin (the agent's insert-only review path) asks the
    /// editor to prefill into the next prompt. Review-only: taking this never
    /// executes anything.
    pub pending_editor_insert: Option<String>,
    /// Functions, sourced files and the current line: `FUNCNAME`,
    /// `BASH_SOURCE`, `BASH_LINENO`, `$LINENO`, `BASH_COMMAND`, `$_`.
    pub call_stack: crate::callstack::CallStack,
    /// Signal dispositions and in-progress state behind `traps`.
    pub trap_runtime: crate::traps::TrapRuntime,
}

impl ShellState {
    pub fn new(interactive: bool) -> Self {
        let arg0 = env::args_os()
            .next()
            .and_then(|name| name.into_string().ok())
            .unwrap_or_else(|| "jsh".to_string());
        Self::with_invocation(interactive, arg0, Vec::new(), std::time::SystemTime::now())
    }

    /// Use an already parsed invocation without collecting the process argv again.
    pub(crate) fn with_invocation(
        interactive: bool,
        arg0: String,
        positional_params: Vec<String>,
        start: std::time::SystemTime,
    ) -> Self {
        use crate::variables::{VarValue, Variable};
        let mut globals = crate::variables::inherited_variables(env::vars_os());
        // Bash always starts with IFS at its default. Scripts routinely save and
        // restore it (`old=$IFS; ...; IFS=$old`), so leaving it unset would let
        // that idiom clobber IFS to the empty string and kill word splitting for
        // the rest of the session.
        globals.entry("IFS".to_string()).or_default().value = VarValue::Scalar(" \t\n".to_string());
        let mut aliases = HashMap::new();
        if interactive {
            aliases.insert("ls".to_string(), "ls --color=auto".to_string());
            aliases.insert("ll".to_string(), "ls -alF --color=auto".to_string());
            aliases.insert("la".to_string(), "ls -A --color=auto".to_string());
        }

        let home_dir = resolve_home_dir();
        let configured_hostname = || {
            std::fs::read_to_string("/etc/hostname")
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|_| String::from("localhost"))
        };
        // Preserve the interactive prompt's configured name. In a script
        // the prompt escapes \h and \H should see the live kernel name,
        // even if the file is missing or names a different host.
        let hostname = if interactive {
            configured_hostname()
        } else {
            crate::variables::system_hostname().unwrap_or_else(configured_hostname)
        };

        let path_hash = Self::hash_path(
            globals
                .get("PATH")
                .and_then(Variable::scalar_value)
                .unwrap_or(""),
        );
        let shell_pid = std::process::id();
        let mut state = ShellState {
            globals,
            local_vars_stack: Vec::new(),
            shadowed_locals: Vec::new(),
            expanding_prefix: None,
            has_command_prefix: false,
            dynamic: crate::variables::DynamicVars::for_pid(
                shell_pid,
                start
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default(),
            ),
            assignment_failed: false,
            shell_pid,
            aliases,
            functions: FunctionTable::default(),
            function_attrs: HashMap::new(),
            last_exit_code: 0,
            last_bg_pid: None,
            interactive,
            home_dir,
            hostname,
            path_cache: None,
            path_cache_revision: 0,
            path_hash,
            path_scan_rx: None,
            arg0,
            positional_params,
            positional_stack: Vec::new(),
            dir_stack: Vec::new(),
            shell_opts: ShellOpts::default(),
            traps: HashMap::new(),
            pipestatus: Vec::new(),
            expansion_error: None,
            expansion_error_kind: None,
            abort_current_program: false,
            abort_fatal: false,
            abort_to_outer_line: false,
            program_depth: 0,
            in_subshell: false,
            outer_pipeline_stage: false,
            job_pgid: None,
            assignment_failure_fatal: false,
            command_string: false,
            stdin_input: interactive,
            errexit_suppression_depth: 0,
            errexit_status: None,
            last_failure_exempt: false,
            procsub_pids: Vec::new(),
            procsub_fds: Vec::new(),
            builtin_state: crate::builtins::BuiltinState::at_start(start),
            jobs: JobTable::new(),
            hooks: ShellHooks::default(),
            completion_specs: HashMap::new(),
            notification_threshold: std::time::Duration::from_secs(10),
            last_command_duration: None,
            editing_mode: EditingMode::Emacs,
            prompt_style: PromptStyle::Auto,
            terminal_width: Self::detect_terminal_width(interactive),
            loop_break: false,
            loop_continue: false,
            loop_depth: 0,
            loop_unwind_levels: 0,
            return_requested: false,
            return_value: 0,
            return_depth: 0,
            last_command: None,
            cached_git_branch: None,
            cached_git_remote: None,
            cached_git_branches: Vec::new(),
            cached_git_has_staged: false,
            cached_git_has_unstaged: false,
            cached_git_has_conflicts: false,
            cached_git_ahead: 0,
            cached_git_behind: 0,
            spec_registry: crate::completion_spec::SpecRegistry::for_shell(interactive),
            workflow_registry: crate::workflows::WorkflowRegistry::for_shell(interactive),
            let_vars: HashMap::new(),
            inline_closures: Vec::new(),
            fork_count: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            last_error: None,
            user_signatures: HashMap::new(),
            user_typed_fns: HashMap::new(),
            last_command_sub_status: None,
            substitution_depth: 0,
            pending_editor_insert: None,
            call_stack: crate::callstack::CallStack::default(),
            trap_runtime: crate::traps::TrapRuntime::default(),
        };
        state.init_shell_variables();
        state.sync_env("IFS");
        state
    }

    /// Set `$0` and the positional parameters for a new shell invocation.
    pub fn set_invocation(&mut self, arg0: impl Into<String>, args: &[String]) {
        self.arg0 = arg0.into();
        self.positional_params = args.to_vec();
    }

    pub fn take_expansion_error(&mut self) -> Option<String> {
        self.expansion_error.take()
    }

    /// Record an expansion error that bash recovers from in a particular
    /// way; a plain `expansion_error` is an [`AbortKind::Line`] error.
    pub fn raise_expansion_error(&mut self, message: String, kind: AbortKind) {
        self.expansion_error_kind = Some((message.clone(), kind));
        self.expansion_error = Some(message);
    }

    /// Take the pending expansion error and how to recover from it.
    pub fn take_expansion_failure(&mut self) -> Option<(String, AbortKind)> {
        let message = self.expansion_error.take()?;
        let kind = match self.expansion_error_kind.take() {
            Some((raised, kind)) if raised == message => kind,
            _ => AbortKind::Line,
        };
        Some((message, kind))
    }

    /// The status of a command stopped by `set -u` or `${x:?}`. Bash's
    /// `-c` command string exits with 127; a script file, standard input, a
    /// subshell and an interactive shell use 1.
    pub fn unbound_status(&self) -> i32 {
        if self.in_command_string_input() && !self.interactive && !self.shell_opts.errexit {
            127
        } else {
            1
        }
    }

    pub(crate) fn assignment_expansion_status(&self) -> i32 {
        if self.shell_opts.errexit || self.program_depth > 1 || self.in_command_string_input() {
            1
        } else {
            2
        }
    }

    fn in_command_string_input(&self) -> bool {
        self.command_string && (!self.in_subshell || self.outer_pipeline_stage)
    }

    /// Stop the rest of the current command line after an error, the way
    /// bash does. Whether the program then carries on with its next line
    /// depends on `kind` and `set -e`; see [`AbortKind`].
    pub fn abort_program(&mut self, kind: AbortKind) {
        self.abort_current_program = true;
        // A failed expansion or assignment publishes a failed command,
        // even when the enclosing -c invocation exits with status 127.
        self.set_pipeline_statuses(&[1]);
        let fatal = match kind {
            AbortKind::Fatal | AbortKind::Unbound => true,
            AbortKind::Line | AbortKind::AssignmentExpansion => self.shell_opts.errexit,
            AbortKind::Arithmetic => false,
            AbortKind::AssignmentArithmetic | AbortKind::ShiftUsage => {
                self.abort_to_outer_line = true;
                self.command_string
            }
        };
        self.abort_fatal |= fatal;
    }

    /// Phase 14a: record a structured error. `msg` is the human-readable
    /// description; `code` is the conventional exit code the builtin returns
    /// alongside it. Stored as a Record so `catch { |e| $e.msg }` works.
    pub fn set_error(&mut self, msg: impl Into<String>, code: i32) {
        use crate::value::Value;
        let mut rec = indexmap::IndexMap::new();
        rec.insert("msg".to_string(), Value::String(msg.into()));
        rec.insert("code".to_string(), Value::Int(code as i64));
        self.last_error = Some(Value::Record(rec));
    }

    /// Phase 14a: pop the structured error (consumed by `try`).
    pub fn take_error(&mut self) -> Option<crate::value::Value> {
        self.last_error.take()
    }

    fn hash_path(path: &str) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let mut hasher = DefaultHasher::new();
        path.hash(&mut hasher);
        hasher.finish()
    }

    /// The `$-` string: one letter per currently enabled option, in the order
    /// bash prints them. Scripts test it to detect `set -e`/`set -x` before
    /// toggling an option and restoring it (nvm.sh does this on every call),
    /// so the letters jsh does not model simply never appear.
    pub fn option_flags(&self) -> String {
        let mut flags = String::new();
        if crate::builtins::shell_option_enabled(self, "allexport") {
            flags.push('a');
        }
        if self.shell_opts.errexit {
            flags.push('e');
        }
        if self.shell_opts.noglob {
            flags.push('f');
        }
        // Command hashing and brace expansion are always on, as in bash.
        flags.push('h');
        if self.interactive {
            flags.push('i');
        }
        if self.shell_opts.nounset {
            flags.push('u');
        }
        if self.shell_opts.xtrace {
            flags.push('x');
        }
        flags.push('B');
        if self.shell_opts.noclobber {
            flags.push('C');
        }
        if crate::builtins::shell_option_enabled(self, "errtrace") {
            flags.push('E');
        }
        if crate::builtins::shell_option_enabled(self, "functrace") {
            flags.push('T');
        }
        if self.command_string {
            flags.push('c');
        }
        if self.stdin_input {
            flags.push('s');
        }
        flags
    }

    /// Give a helper process the shell's exported environment exactly.
    ///
    /// `Command` otherwise inherits the Rust process environment, which can
    /// lag behind a restored or otherwise directly populated `ShellState` and
    /// can reintroduce a variable the shell considers unset. Invalid C
    /// environment entries are ignored instead of reaching `Command::env`,
    /// whose platform conversion would panic on an interior NUL.
    pub(crate) fn configure_command_environment(
        &self,
        command: &mut std::process::Command,
    ) -> HashSet<String> {
        command.env_clear();
        let mut names = HashSet::new();
        for (name, value) in self.exported_vars() {
            if env_name_ok(&name) && !value.contains('\0') {
                command.env(&name, &value);
                names.insert(name);
            }
        }
        names
    }

    fn detect_terminal_width(interactive: bool) -> usize {
        // Try COLUMNS environment variable first
        if let Ok(cols_str) = env::var("COLUMNS") {
            if let Ok(cols) = cols_str.parse::<usize>() {
                if (1..=u16::MAX as usize).contains(&cols) {
                    return cols;
                }
            }
        }

        // This field controls prompt layout. A script has no prompt, so it
        // should not have to open /dev/tty and issue an ioctl at startup.
        if interactive {
            if let Some((columns, _)) = query_terminal_size() {
                return columns as usize;
            }
        }

        // Default fallback
        80
    }

    pub(crate) fn invalidate_path_cache(&mut self) {
        self.path_cache = None;
        // A delayed worker for the old PATH must never publish over the new
        // one. Drop its receiver even when the new value hashes identically.
        self.path_scan_rx = None;
        self.path_cache_revision = 0;
        // Update the hash for the next check
        self.path_hash = Self::hash_path(self.get_var("PATH").unwrap_or(""));
    }

    /// Commands already discovered on PATH, without starting a scan.
    ///
    /// [`Self::path_cache`] refreshes and may block on a first scan, which is
    /// right when someone pressed Tab and wrong on a keystroke: ghost text is
    /// drawn while typing and must never wait on the filesystem. An empty
    /// slice here simply means the scan has not finished yet.
    pub fn path_cache_if_scanned(&self) -> &[String] {
        self.path_cache.as_deref().unwrap_or(&[])
    }

    fn publish_path_cache(&mut self, commands: Vec<String>) {
        self.path_cache = Some(commands);
        self.path_scan_rx = None;
        self.path_cache_revision = NEXT_PATH_SCAN.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn path_cache_revision(&mut self) -> u64 {
        self.path_cache();
        self.path_cache_revision
    }

    pub fn path_cache(&mut self) -> &Vec<String> {
        let current_path_hash = Self::hash_path(self.get_var("PATH").unwrap_or(""));

        if self.path_hash != current_path_hash {
            self.invalidate_path_cache();
        }

        // Check for completed background scan
        let scan_result = self.path_scan_rx.as_ref().map(mpsc::Receiver::try_recv);
        match scan_result {
            Some(Ok(result)) => self.publish_path_cache(result),
            Some(Err(mpsc::TryRecvError::Disconnected)) => {
                self.invalidate_path_cache();
            }
            _ => {}
        }

        if self.path_cache.is_none() && self.path_scan_rx.is_none() {
            // Start async scan
            let path_val = bounded_path_value(self.get_var("PATH").unwrap_or_default());
            let (tx, rx) = mpsc::sync_channel(PATH_SCAN_QUEUE_CAPACITY);
            let worker_path = path_val.clone();
            match std::thread::Builder::new()
                .name("jsh-path-scan".to_string())
                .spawn(move || {
                    let cache = scan_path_commands(&worker_path);
                    let _ = tx.send(cache);
                }) {
                Ok(_) => self.path_scan_rx = Some(rx),
                Err(_) => self.publish_path_cache(scan_path_commands(&path_val)),
            }
            // Return empty vec on first call (scan is in progress)
            // For immediate use, do a synchronous scan as fallback
            if self.path_cache.is_none() {
                self.path_cache = Some(Vec::new());
                // Block briefly for the first scan to complete
                if let Some(ref rx) = self.path_scan_rx {
                    if let Ok(result) = rx.recv_timeout(std::time::Duration::from_millis(100)) {
                        self.publish_path_cache(result);
                    }
                }
            }
        }
        self.path_cache.as_ref().unwrap()
    }

    pub fn command_in_path(&mut self, name: &str) -> bool {
        self.path_cache()
            .binary_search_by(|s| s.as_str().cmp(name))
            .is_ok()
    }

    #[cfg(test)]
    pub(crate) fn replace_path_for_test(&mut self, path: &str) {
        // Unit tests need to model a shell PATH without changing the process
        // environment shared by Rust's parallel test threads.
        self.globals
            .insert("PATH".to_string(), crate::variables::Variable::scalar(path));
        self.invalidate_path_cache();
        self.publish_path_cache(scan_path_commands(path));
    }

    pub fn push_positional_params(&mut self, args: Vec<String>) {
        self.positional_stack
            .push(std::mem::replace(&mut self.positional_params, args));
    }

    pub fn pop_positional_params(&mut self) {
        if let Some(old) = self.positional_stack.pop() {
            self.positional_params = old;
        }
    }

    /// Non-blocking reap of finished process-substitution children, so they do
    /// not linger as zombies. Still-running children are kept for a later sweep.
    pub fn reap_procsubs(&mut self) {
        use nix::sys::wait::{waitpid, WaitPidFlag, WaitStatus};
        use nix::unistd::Pid;
        if self.procsub_pids.is_empty() {
            return;
        }
        self.procsub_pids.retain(|&pid| {
            match waitpid(Pid::from_raw(pid), Some(WaitPidFlag::WNOHANG)) {
                Ok(WaitStatus::StillAlive) | Err(nix::errno::Errno::EINTR) => true,
                Ok(status) => {
                    crate::builtins::remember_procsub_status(&mut self.builtin_state, status);
                    false
                }
                Err(_) => false,
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{
        bounded_path_value, real_home_override, scan_path_commands_with_limits,
        MAX_PATH_SCAN_VALUE_BYTES, MAX_REAL_HOME_BYTES,
    };
    use std::ffi::OsStr;

    #[test]
    fn active_calls_share_a_body_until_redefinition() {
        use super::{Arc, CompoundCommand, FunctionTable};
        let body = |source| CompoundCommand::BraceGroup {
            body: crate::parser::parse(source).unwrap(),
            redirects: Vec::new(),
        };
        let mut table = FunctionTable::default();
        table.insert("f".into(), body("echo original"));
        let active = table.resolve("f").unwrap();
        let recursive = table.resolve("f").unwrap();
        assert!(Arc::ptr_eq(&active, &recursive));
        *table.get_mut("f").unwrap() = body("echo replacement");
        assert_eq!(*active, body("echo original"));
        assert_eq!(table["f"], body("echo replacement"));
        table.remove("f");
        assert!(table.is_empty());
        assert_eq!(*recursive, body("echo original"));
    }

    #[test]
    fn real_home_override_accepts_only_an_absolute_existing_directory() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path();
        let file = dir.join("not-a-directory");
        std::fs::write(&file, "").expect("fixture file");

        assert_eq!(
            real_home_override(Some(dir.as_os_str())).as_deref(),
            Some(dir)
        );

        // Everything an unusable value can be. None of these may stop a shell
        // from starting, so each one falls back rather than failing.
        assert_eq!(real_home_override(None), None);
        assert_eq!(real_home_override(Some(OsStr::new(""))), None);
        assert_eq!(real_home_override(Some(OsStr::new("relative/home"))), None);
        assert_eq!(
            real_home_override(Some(OsStr::new("/no/such/directory/anywhere"))),
            None
        );
        assert_eq!(
            real_home_override(Some(file.as_os_str())),
            None,
            "a regular file is not a home"
        );

        let overlong = format!("/{}", "a".repeat(MAX_REAL_HOME_BYTES));
        assert_eq!(real_home_override(Some(OsStr::new(&overlong))), None);
    }

    #[test]
    fn repeated_path_directories_do_not_spend_the_scan_budget_twice() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        std::fs::write(a.path().join("alpha"), "").unwrap();
        std::fs::write(b.path().join("beta"), "").unwrap();
        let path = format!("{0}:{0}:{1}", a.path().display(), b.path().display());
        assert_eq!(
            scan_path_commands_with_limits(&path, 2, 9),
            ["alpha", "beta"]
        );
    }

    #[test]
    fn delayed_path_results_invalidate_an_identical_tab_and_are_discarded_on_reassignment() {
        use crate::completer::{clear_cache, complete};
        let mut state = super::ShellState::new(false);
        state.replace_path_for_test("");
        let (tx, rx) = std::sync::mpsc::channel();
        state.path_scan_rx = Some(rx);
        clear_cache();
        let buffer = "jsh_late_scan_probe";
        assert!(!complete(buffer, buffer.len(), &mut state)
            .1
            .iter()
            .any(|c| c.text == buffer));
        tx.send(vec![buffer.to_owned()]).unwrap();
        assert!(complete(buffer, buffer.len(), &mut state)
            .1
            .iter()
            .any(|c| c.text == buffer));

        let (tx, rx) = std::sync::mpsc::channel();
        state.path_scan_rx = Some(rx);
        state.invalidate_path_cache();
        assert!(tx.send(vec![buffer.to_owned()]).is_err());
        assert!(state.path_cache().is_empty());
    }

    #[test]
    fn path_scan_payload_has_entry_and_byte_bounds() {
        let temp = tempfile::tempdir().expect("tempdir");
        for name in ["alpha", "beta", "gamma"] {
            std::fs::write(temp.path().join(name), "").expect("PATH fixture");
        }
        let path = temp.path().to_str().expect("UTF-8 tempdir");

        assert_eq!(scan_path_commands_with_limits(path, 2, 100).len(), 2);
        let byte_bounded = scan_path_commands_with_limits(path, 10, 5);
        assert_eq!(byte_bounded.len(), 1);
        assert!(byte_bounded.iter().map(String::len).sum::<usize>() <= 5);
    }

    #[test]
    fn path_value_crossing_thread_is_utf8_safely_bounded() {
        let value = "雪".repeat(MAX_PATH_SCAN_VALUE_BYTES);
        let bounded = bounded_path_value(&value);
        assert!(bounded.len() <= MAX_PATH_SCAN_VALUE_BYTES);
        assert!(std::str::from_utf8(bounded.as_bytes()).is_ok());
    }
}
