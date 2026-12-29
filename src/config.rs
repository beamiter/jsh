/// Config file loading: source ~/.bashrc or ~/.jshrc on startup.
///
/// This module also owns the one-way migration of pre-rename `rsh` user data
/// (see [`migrate_legacy_rsh_data`]), because that migration is part of
/// startup-time file handling and has to run before any subsystem reads its
/// own data file.
use crate::environment::{ConfigSource, ShellState};
use crate::executor;
use crate::parser;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const MAX_STARTUP_FILE_BYTES: usize = 8 * 1024 * 1024;
const MAX_CONFIG_HELPER_STDOUT_BYTES: usize = 8 * 1024 * 1024;
const MAX_CONFIG_HELPER_STDERR_BYTES: usize = 512 * 1024;
const CONFIG_HELPER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const BASH_ENV_FRAME_MARKER: &[u8] = b"\0JSH_ENVIRONMENT_V1\0";
const MAX_BASH_ENV_VARS: usize = 4096;

/// Valid identifier names Bash consumes as its own dynamic/read-only state
/// instead of preserving as exported environment entries. Their absence from
/// a post-source frame is therefore indistinguishable from a sourced `unset`.
const BASH_IMPLICITLY_OMITTED_ENV_NAMES: &[&str] = &[
    "BASHPID",
    "BASH_ARGV0",
    "BASH_COMMAND",
    "BASH_SUBSHELL",
    "BASH_VERSINFO",
    "COMP_WORDBREAKS",
    "HISTCMD",
    "OLDPWD",
    "PPID",
    "RANDOM",
    "SRANDOM",
];

fn bash_frame_absence_is_ambiguous(name: &str) -> bool {
    matches!(name, "SHLVL" | "_" | "PS1" | "HISTFILE")
        || BASH_IMPLICITLY_OMITTED_ENV_NAMES.contains(&name)
}

/// Run a startup helper without making an interactive termination request wait
/// for the helper's (potentially long) timeout.  Startup imports run before the
/// editor gets a chance to observe signals, so cancellation has to be wired
/// into the bounded child session itself.
fn run_startup_helper(
    command: &mut std::process::Command,
    new_session: bool,
) -> io::Result<std::process::Output> {
    let cancelled = || crate::signal::pending_status().is_some();
    crate::io_guard::bounded_command_session(
        command,
        crate::io_guard::BoundedCommand {
            stdout_limit: MAX_CONFIG_HELPER_STDOUT_BYTES,
            stderr_limit: MAX_CONFIG_HELPER_STDERR_BYTES,
            timeout: CONFIG_HELPER_TIMEOUT,
            stdin: None,
            cancel: Some(&cancelled),
            die_with_parent: false,
            new_session,
        },
    )
}

fn interrupted_by_shell_signal(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Interrupted && crate::signal::pending_status().is_some()
}

pub fn load_config(state: &mut ShellState) {
    // Startup may source a ~/.jshrc that only exists once the pre-rename
    // ~/.rshrc has been copied across.
    migrate_legacy_rsh_data();
    match state.shell_opts.config_source {
        ConfigSource::Bashrc => load_bashrc(state),
        ConfigSource::Jshrc => load_jshrc(state),
    }
}

pub fn refresh_shell_integrations(state: &mut ShellState) {
    load_conda_hook(state);
}

/// The owning terminal's child-local Vim entry must survive rc files and
/// environment hooks that replace PATH. Capture it before session restore or
/// startup imports so a saved session cannot select a different frontend.
pub(crate) struct TerminalVimIntegration {
    shim_dir: String,
    frontend: String,
}

fn vim_entry_disabled(value: Option<&str>) -> bool {
    matches!(value, Some("0" | "false" | "off"))
}

fn executable_file(path: &Path) -> bool {
    path.is_absolute()
        && path
            .metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

impl TerminalVimIntegration {
    pub(crate) fn capture() -> Option<Self> {
        if vim_entry_disabled(std::env::var("JTERM_VIM9_AUTO_GUI").ok().as_deref()) {
            return None;
        }
        let integration = Self {
            shim_dir: std::env::var("JTERM_VIM9_SHIM_DIR").ok()?,
            frontend: std::env::var("JTERM_VIM9_FRONTEND").ok()?,
        };
        integration.available().then_some(integration)
    }

    fn available(&self) -> bool {
        executable_file(&Path::new(&self.shim_dir).join("vim"))
            && executable_file(Path::new(&self.frontend))
    }

    pub(crate) fn restore(&self, state: &mut ShellState) {
        if vim_entry_disabled(state.get_var("JTERM_VIM9_AUTO_GUI")) || !self.available() {
            return;
        }
        let shim = Path::new(&self.shim_dir);
        let previous_shim = state.get_var("JTERM_VIM9_SHIM_DIR").map(Path::new);
        let paths = std::iter::once(shim.to_path_buf()).chain(
            std::env::split_paths(state.get_var("PATH").unwrap_or_default())
                .filter(|path| path != shim && Some(path.as_path()) != previous_shim),
        );
        let Ok(path) = std::env::join_paths(paths) else {
            return;
        };
        let Ok(path) = path.into_string() else {
            return;
        };
        // Export through ShellState so command lookup, child env, and PATH
        // completion caches agree. Aliases and functions retain precedence.
        state.export_var("JTERM_VIM9_SHIM_DIR", &self.shim_dir);
        state.export_var("JTERM_VIM9_FRONTEND", &self.frontend);
        state.export_var("PATH", &path);
    }
}

/// Load an explicitly selected startup file.
///
/// Native jsh syntax is attempted first. Files using syntax that jsh cannot
/// parse are imported through the same Bash compatibility bridge as `.bashrc`.
pub fn load_config_file(path: &Path, state: &mut ShellState) {
    source_file_lenient(path, state);
}

/// Load ~/.bashrc directly via bash, without attempting jsh parsing
fn load_bashrc(state: &mut ShellState) {
    let bashrc = state.home_dir.join(".bashrc");
    if bashrc.exists() {
        source_via_bash(&bashrc, state);
    }
}

/// Load ~/.jshrc via jsh parser with bash fallback for complex scripts
fn load_jshrc(state: &mut ShellState) {
    let jshrc = state.home_dir.join(".jshrc");
    if jshrc.exists() {
        source_file_lenient(&jshrc, state);
    }
}

/// Load bash file with lenient error handling - use bash as fallback for complex scripts
fn source_file_lenient(path: &Path, state: &mut ShellState) {
    let Ok(content) = crate::io_guard::read_regular_text(path, MAX_STARTUP_FILE_BYTES) else {
        return; // Missing default startup files are normal.
    };
    // Try parsing the entire file first.
    match parser::parse(&content) {
        Ok(commands) => {
            // Execute the startup file as one program so exit, failglob, and
            // errexit stop the remaining rc commands — but as a *sourced* one.
            // Every distribution's rc opens with a guard like
            // `[ -z "$PS1" ] && return`, and `return` there means "stop reading
            // this file". Without the depth it is an error printed on every
            // start of every shell whose rc was written for bash, which is all
            // of them; `--rcfile` made that the first line of a remote session.
            //
            // `BASH_SOURCE` comes with that: a startup file that locates its
            // own directory is a normal shape, and with the array empty
            // `$(dirname "${BASH_SOURCE[0]}")` silently resolves to the
            // working directory the shell happened to start in.
            state.push_call_frame(crate::callstack::CallFrame::sourced_file(
                &path.display().to_string(),
                0,
            ));
            let saved_offset = std::mem::replace(&mut state.call_stack.line_offset, 0);
            state.return_depth += 1;
            executor::execute_program(&commands, state);
            state.return_depth -= 1;
            // A return consumed here must not leak into the first command the
            // user types, exactly as in the `source` builtin.
            state.return_requested = false;
            state.call_stack.line_offset = saved_offset;
            state.pop_call_frame();
        }
        Err(_) => {
            // Full parse failed, use bash as fallback for complex scripts.
            source_via_bash(path, state);
        }
    }
}

/// Use bash to source a script file and extract environment variables, aliases, functions, and options
fn source_via_bash(path: &Path, state: &mut ShellState) {
    // `$1` transports the path as data. Interpolating it into this program would
    // make quotes, command substitutions, or newlines in a filename executable.
    let bash_script = r#"
# Set PS1 to make bash think it's interactive (some .bashrc check [ -z "$PS1" ] && return)
export PS1='$ '

set -a
source -- "$1"
builtin set -- "$?"
builtin set +a
builtin trap - DEBUG RETURN ERR EXIT
builtin set +o history

# Exported values are arbitrary strings: they may contain newlines, quotes,
# backslashes, or text identical to one of the section markers below.  NUL is
# the one byte a Unix environment entry cannot contain, so use `env -0`
# records instead of a loop variable that could overwrite an exported variable
# with the same name.  Absolute paths keep a sourced PATH/function from
# replacing this protocol helper. SHLVL and `_` describe the helper process,
# not jsh. HISTFILE=/dev/null and PS1='$ ' are helper sentinels unless the
# sourced file changed them. `$1` now holds the source status. Build the env
# argv in a subshell's positional parameters so no helper variable can collide
# with an exported value from the sourced file.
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

# Output aliases
echo "=== ALIASES ==="
alias -p 2>/dev/null || true

# Output function names
echo "=== FUNCTIONS ==="
declare -F 2>/dev/null | awk '{{print $3}}' || true

# Output shell options (shopt)
echo "=== SHOPTS ==="
shopt 2>/dev/null || true
builtin exit "$1"
"#;

    // Execute bash script to capture the environment, aliases, and functions
    let Some(bash) = crate::io_guard::trusted_helper("bash") else {
        eprintln!("jsh: Bash startup import unavailable: no trusted system Bash");
        return;
    };
    let mut command = std::process::Command::new(bash);
    let prior_environment = state.configure_command_environment(&mut command);
    command
        // `PS1` is only half of how a startup file asks whether anyone is
        // listening. The other half is `$-`, and the guard every distribution
        // ships — `case $- in *i*) ;; *) return;; esac` — is the *first* thing
        // in ~/.bashrc, so a helper bash without `i` in `$-` returns before
        // line ten and jsh imports an empty environment from a file full of
        // settings. That is how `conda activate` ends up reporting "run
        // 'conda init' first" under a jsh whose ~/.bashrc has been conda-init'd
        // for years: the block is there, it is simply never reached, so
        // `CONDA_EXE` never arrives and the hook that defines the `conda`
        // function has nothing to key off.
        //
        // `-i` sets that flag. `--norc` keeps it from meaning two sources of
        // the same file: bash would read ~/.bashrc on its own, and then again
        // below. `--noprofile` is for the login case, and `HISTFILE` keeps a
        // helper that exits like an interactive shell from appending to the
        // user's history.
        .arg("--norc")
        .arg("--noprofile")
        .arg("-i")
        .arg("-c")
        .arg(bash_script)
        .arg("jsh-config")
        .arg(path)
        .env("HISTFILE", "/dev/null");
    match run_startup_helper(&mut command, true) {
        Ok(output) if parse_bash_output(&output.stdout, state, &prior_environment) => {}
        Ok(_) => eprintln!(
            "jsh: bash startup import returned malformed environment framing for {path:?}"
        ),
        Err(error) if interrupted_by_shell_signal(&error) => {}
        Err(error) => eprintln!("jsh: bash startup import failed for {path:?}: {error}"),
    }
}

/// If conda is present after importing bashrc state, load its POSIX shell hook
/// into the current jsh process so `conda activate` works interactively.
fn load_conda_hook(state: &mut ShellState) {
    let Some(conda_cmd) = state
        .get_var("CONDA_EXE")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
    else {
        return;
    };
    // Every path out of this function used to be a bare `return`. A missing
    // hook does not announce itself — it surfaces much later as conda telling
    // the user to run `conda init`, in a shell where `conda init` has already
    // been run and cannot help. So each way of failing says so, once, naming
    // the path it failed on.
    let resolved_conda = match crate::io_guard::executable_named_by_startup(&conda_cmd) {
        crate::io_guard::StartupExecutable::Ok(path) => path,
        crate::io_guard::StartupExecutable::Unusable => {
            eprintln!(
                "jsh: conda: $CONDA_EXE is not an executable file: {}",
                conda_cmd.display()
            );
            return;
        }
        crate::io_guard::StartupExecutable::ForeignOwner => {
            eprintln!(
                "jsh: conda: refusing to run {} for its shell hook: it, or a \
                 directory above it, belongs to another user; `conda activate` \
                 will not be available",
                conda_cmd.display()
            );
            return;
        }
    };

    // Execute the exact canonical path whose ownership was checked. Running
    // the original symlink would reopen a replacement window between the
    // validation above and exec.
    let mut command = std::process::Command::new(&resolved_conda);
    command.args(["shell.posix", "hook"]);
    let output = match run_startup_helper(&mut command, false) {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            eprintln!(
                "jsh: conda: `{} shell.posix hook` failed: {}",
                conda_cmd.display(),
                crate::terminal_text::escape_inline(
                    String::from_utf8_lossy(&output.stderr).trim(),
                    4 * 1024
                )
            );
            return;
        }
        Err(error) if interrupted_by_shell_signal(&error) => return,
        Err(error) => {
            eprintln!(
                "jsh: conda: could not run {} for its shell hook: {error}",
                conda_cmd.display()
            );
            return;
        }
    };

    let hook = String::from_utf8_lossy(&output.stdout);
    if hook.trim().is_empty() {
        eprintln!(
            "jsh: conda: {} produced an empty shell hook",
            conda_cmd.display()
        );
        return;
    }

    match parser::parse(&hook) {
        Ok(commands) => {
            executor::execute_program(&commands, state);
        }
        Err(error) => eprintln!("jsh: conda: could not read the shell hook: {error}"),
    }
}

/// Import the last complete environment frame in `output` and return the
/// unconsumed suffix. Using the last marker means arbitrary output printed by
/// the sourced file before the helper's frame cannot impersonate it.
/// `prior_environment` is the exact set of names placed into the child; a name
/// missing from the validated result represents a sourced `unset`. The state
/// is changed only after the whole frame has been validated.
pub(crate) fn import_bash_environment_frame<'a>(
    output: &'a [u8],
    state: &mut ShellState,
    prior_environment: &HashSet<String>,
) -> Option<&'a [u8]> {
    let marker = output
        .windows(BASH_ENV_FRAME_MARKER.len())
        .rposition(|window| window == BASH_ENV_FRAME_MARKER)?;
    let mut cursor = marker.checked_add(BASH_ENV_FRAME_MARKER.len())?;
    let mut variables = Vec::new();

    loop {
        let record_end = output[cursor..].iter().position(|byte| *byte == 0)?;
        let record_end = cursor.checked_add(record_end)?;
        let record = &output[cursor..record_end];
        cursor = record_end.checked_add(1)?;
        if record.is_empty() {
            break;
        }
        if variables.len() >= MAX_BASH_ENV_VARS {
            return None;
        }

        let Some(equals) = record.iter().position(|byte| *byte == b'=') else {
            // Unix can carry environment entries that jsh's NAME=VALUE model
            // cannot represent. They are not a framing failure and must not
            // prevent ordinary exported variables from being imported.
            continue;
        };
        let name_bytes = &record[..equals];
        let value_bytes = &record[equals + 1..];
        let Ok(name) = std::str::from_utf8(name_bytes) else {
            continue;
        };
        // Bash encodes exported functions as BASH_FUNC_name%% entries. Their
        // names (and other implementation-specific environment entries) are
        // not shell identifiers, so skip them without rejecting the frame.
        if !crate::environment::is_valid_identifier(name) {
            continue;
        }
        if variables
            .iter()
            .any(|(previous, _): &(String, String)| previous == name)
        {
            return None;
        }
        let value = String::from_utf8_lossy(value_bytes).into_owned();
        variables.push((name.to_string(), value));
    }

    let imported_names: HashSet<&str> = variables.iter().map(|(name, _)| name.as_str()).collect();
    // A sourced `unset NAME` is represented by NAME being present in the
    // exact environment handed to Bash and absent from its validated result.
    // Do not diff against all of ShellState: invalid C-environment entries
    // were never sent, while names outside jsh's identifier model (notably
    // Bash's exported-function records, `BASH_FUNC_name%%`) are intentionally
    // skipped by the parser. Treating either category as an unset would turn a
    // helper limitation into unrelated state loss.
    //
    // Bash owns SHLVL and `_`, consumes several valid names as dynamic shell
    // state, and omits PS1/HISTFILE when they retain helper sentinel values.
    // Absence is ambiguous for all of them. A sourced non-sentinel
    // PS1/HISTFILE is present in the frame and still updates the shell below.
    let removed_names: Vec<String> = prior_environment
        .iter()
        .filter(|name| {
            crate::environment::is_valid_identifier(name)
                && !bash_frame_absence_is_ambiguous(name)
                && !imported_names.contains(name.as_str())
        })
        .cloned()
        .collect();

    for name in removed_names {
        state.unset_var(&name);
    }
    for (name, value) in variables {
        state.export_var(&name, &value);
    }
    Some(&output[cursor..])
}

/// Decode one line of Bash's `alias -p` output as data. An embedded
/// apostrophe closes the quoted segment, escapes the quote and reopens it.
/// Bash also has a shorter representation for a lone apostrophe.
fn parse_bash_alias(line: &str) -> Option<(&str, String)> {
    let definition = line.strip_prefix("alias ")?;
    let (name, encoded) = definition
        .strip_prefix("-- ")
        .unwrap_or(definition)
        .split_once('=')?;
    if name.is_empty() || name.contains([' ', '\t']) {
        return None;
    }
    if encoded == r"\'" {
        return Some((name, "'".to_owned()));
    }
    let mut rest = encoded.strip_prefix('\'')?;
    let mut value = String::new();
    loop {
        let (part, tail) = rest.split_once('\'')?;
        value.push_str(part);
        if tail.is_empty() {
            return Some((name, value));
        }
        rest = tail.strip_prefix(r"\''")?;
        value.push('\'');
    }
}

/// Parse bash output containing a NUL-framed environment followed by aliases,
/// functions, and shopt settings.
fn parse_bash_output(
    output: &[u8],
    state: &mut ShellState,
    prior_environment: &HashSet<String>,
) -> bool {
    let Some(remainder) = import_bash_environment_frame(output, state, prior_environment) else {
        return false;
    };
    let output = String::from_utf8_lossy(remainder);
    let mut current_section = "";

    for line in output.lines() {
        match line {
            "=== ALIASES ===" => {
                current_section = "ALIASES";
                continue;
            }
            "=== FUNCTIONS ===" => {
                current_section = "FUNCTIONS";
                continue;
            }
            "=== SHOPTS ===" => {
                current_section = "SHOPTS";
                continue;
            }
            _ => {}
        }

        match current_section {
            "ALIASES" => {
                if let Some((name, value)) = parse_bash_alias(line) {
                    state.aliases.insert(name.to_owned(), value);
                }
            }
            "FUNCTIONS" => {
                if !line.is_empty() {
                    // For now, just note that functions are defined
                    // Full function body parsing requires additional bash invocation
                    // Functions will be stored once we implement full parsing
                }
            }
            "SHOPTS" => {
                if line.is_empty() {
                    continue;
                }
                // Parse shopt output: "shopt_name     on/off"
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() >= 2 {
                    let opt_name = parts[0];
                    let opt_value = parts[parts.len() - 1];
                    let enabled = opt_value == "on";

                    // Map bash shopt names to jsh ShellOpts. Names jsh does not
                    // model are remembered rather than dropped, so `shopt
                    // histappend` answers the same in jsh as in the bash the
                    // settings came from.
                    if crate::builtins::shopt_option_is_known(opt_name) {
                        crate::builtins::set_shopt_option(state, opt_name, enabled);
                    }
                }
            }
            _ => {}
        }
    }
    true
}

// ─── Legacy `rsh` → `jsh` data migration ────────────────────────────────────
//
// The 0.2.0 rename moved every user-data path at once (~/.rshrc → ~/.jshrc,
// ~/.rsh_history → ~/.jsh_history, ~/.rsh/ → ~/.jsh/, ~/.local/state/rsh →
// ~/.local/state/jsh, …) with no migration, so the first start of the renamed
// binary looked like a factory reset: history, bookmarks, rc file, saved
// sessions and the execution journal all appeared to be gone. History is the
// one users notice and cannot reconstruct.
//
// The rules below exist because the failure this fixes is *data loss*, so the
// migration must not be able to cause any:
//   * copy, never move — an installed `rsh` binary may still be in use, and a
//     failed copy must not have eaten the original;
//   * create-new only — the destination is materialised through link(2), which
//     fails with EEXIST rather than overwriting, so newer jsh data can never be
//     clobbered even if it appears mid-migration;
//   * every error is a warning, never fatal — a shell must still start.

/// Directory tree copies stop here. The migrated trees (sessions,
/// completions, workflows) are one level deep; the bound only exists so a
/// symlink loop or a pathological tree cannot stall startup.
const MAX_LEGACY_COPY_DEPTH: u32 = 8;

static LEGACY_MIGRATION_DONE: AtomicBool = AtomicBool::new(false);

/// What one migration pass did, so callers (and tests) can report it.
#[derive(Debug, Default)]
pub struct LegacyMigration {
    /// Human-readable `old -> new` descriptions of files actually copied.
    pub migrated: Vec<String>,
    /// Non-fatal problems: unreadable sources, refused copies, odd file types.
    pub warnings: Vec<String>,
}

impl LegacyMigration {
    pub fn is_empty(&self) -> bool {
        self.migrated.is_empty() && self.warnings.is_empty()
    }
}

/// Pre-rename location of the history file, for diagnostics elsewhere.
pub fn legacy_history_path(home: &Path) -> PathBuf {
    home.join(".rsh_history")
}

/// Copy pre-rename `rsh` user data into the `jsh` locations, at most once per
/// process. Called from every subsystem that opens a default data path, so
/// whichever one touches disk first performs the whole pass; that keeps the
/// migration independent of any single startup hook.
pub fn migrate_legacy_rsh_data() {
    // Unit tests run against the developer's real $HOME. Migrating there would
    // write outside the test's scratch directory, so the implicit pass is
    // disabled under `cargo test`; tests call `migrate_legacy_rsh_data_in`
    // with an isolated root, and tests/legacy_rsh_migration_tests.rs covers
    // the real startup path by spawning the binary with HOME set.
    if cfg!(test) {
        return;
    }
    if LEGACY_MIGRATION_DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let state_dir = dirs::state_dir().unwrap_or_else(|| home.join(".local").join("state"));
    let report = migrate_legacy_rsh_data_in(&home, &state_dir);
    report_legacy_migration(&report);
}

/// Emit the single info line a bug report needs, plus any warnings.
fn report_legacy_migration(report: &LegacyMigration) {
    if !report.migrated.is_empty() {
        eprintln!(
            "jsh: migrated {} pre-rename rsh file(s): {} (the rsh copies were left in place)",
            report.migrated.len(),
            report.migrated.join(", ")
        );
    }
    for warning in &report.warnings {
        eprintln!("jsh: warning: legacy rsh migration: {warning}");
    }
}

/// The migration proper, parameterised on its roots so it is testable with an
/// isolated HOME. Idempotent: a second pass finds every destination present
/// and reports nothing.
pub fn migrate_legacy_rsh_data_in(home: &Path, state_dir: &Path) -> LegacyMigration {
    let mut report = LegacyMigration::default();

    // Flat dotfiles. `.rsh_z` is zjump's frecency database: it is not this
    // module's data, but the rename moved it too and copying it needs no
    // change in zjump.rs.
    for (old_name, new_name) in [
        (".rshrc", ".jshrc"),
        (".rsh_history", ".jsh_history"),
        (".rsh_bookmarks", ".jsh_bookmarks"),
        (".rsh_z", ".jsh_z"),
    ] {
        copy_legacy_file(&home.join(old_name), &home.join(new_name), &mut report);
    }

    // ~/.rsh/ holds sessions/, completions/ and workflows/. Copying the tree
    // rather than an enumerated list means data added by a sibling module does
    // not get left behind.
    copy_legacy_tree(&home.join(".rsh"), &home.join(".jsh"), 0, &mut report);

    // The execution journal is the only path that honours XDG_STATE_HOME.
    copy_legacy_tree(
        &state_dir.join("rsh"),
        &state_dir.join("jsh"),
        0,
        &mut report,
    );

    report
}

/// Recursively copy `old` into `new`, file by file, skipping anything that
/// already exists on the new side.
fn copy_legacy_tree(old: &Path, new: &Path, depth: u32, report: &mut LegacyMigration) {
    if depth > MAX_LEGACY_COPY_DEPTH {
        report.warnings.push(format!(
            "{} is nested deeper than {MAX_LEGACY_COPY_DEPTH} levels; not copied",
            old.display()
        ));
        return;
    }
    // A symlinked source directory is not followed: it could point anywhere,
    // and copying through it is not something a migration should decide.
    match fs::symlink_metadata(old) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            report
                .warnings
                .push(format!("cannot inspect {}: {error}", old.display()));
            return;
        }
    }
    let entries = match fs::read_dir(old) {
        Ok(entries) => entries,
        Err(error) => {
            report
                .warnings
                .push(format!("cannot read {}: {error}", old.display()));
            return;
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let old_child = old.join(&name);
        let new_child = new.join(&name);
        match fs::symlink_metadata(&old_child) {
            Ok(metadata) if metadata.is_dir() => {
                copy_legacy_tree(&old_child, &new_child, depth + 1, report)
            }
            // Lock files carry no data and their whole point is to be
            // per-installation.
            Ok(metadata)
                if metadata.is_file() && old_child.extension().is_some_and(|ext| ext == "lock") => {
            }
            Ok(metadata) if metadata.is_file() => copy_legacy_file(&old_child, &new_child, report),
            Ok(_) => {}
            Err(error) => report
                .warnings
                .push(format!("cannot inspect {}: {error}", old_child.display())),
        }
    }
}

/// Copy one legacy file if — and only if — the new path does not exist yet.
fn copy_legacy_file(old: &Path, new: &Path, report: &mut LegacyMigration) {
    // symlink_metadata, not exists(): a dangling symlink at the destination is
    // still something the user put there, and following it could write
    // somewhere unrelated.
    if fs::symlink_metadata(new).is_ok() {
        return;
    }
    match fs::symlink_metadata(old) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => {
            report.warnings.push(format!(
                "{} is not a regular file; not copied",
                old.display()
            ));
            return;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => {
            report
                .warnings
                .push(format!("cannot inspect {}: {error}", old.display()));
            return;
        }
    }
    match copy_into_new_path(old, new) {
        Ok(true) => report
            .migrated
            .push(format!("{} -> {}", old.display(), new.display())),
        // The destination appeared while we were copying: whoever wrote it
        // wins, by design.
        Ok(false) => {}
        Err(error) => report.warnings.push(format!(
            "could not copy {} to {}: {error}",
            old.display(),
            new.display()
        )),
    }
}

/// Copy `old` to a sibling temporary file, then publish it with link(2), which
/// fails instead of overwriting an existing destination. Returns false when the
/// destination already existed.
fn copy_into_new_path(old: &Path, new: &Path) -> io::Result<bool> {
    let parent = new
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "destination has no parent"))?;
    ensure_private_dir(parent)?;

    let mut file_name = new.file_name().unwrap_or_default().to_os_string();
    file_name.push(format!(".jsh-migrate.{}", std::process::id()));
    let tmp = parent.join(file_name);
    let _ = fs::remove_file(&tmp); // A previous crashed pass may have left one.

    let result = (|| -> io::Result<bool> {
        let mut source = File::open(old)?;
        // 0600 from creation: session snapshots and the journal contain
        // environment variables, and history contains commands.
        let mut destination = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        io::copy(&mut source, &mut destination)?;
        destination.sync_all()?;
        drop(destination);
        match fs::hard_link(&tmp, new) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            Err(error) => Err(error),
        }
    })();
    let _ = fs::remove_file(&tmp);
    result
}

/// Create a destination directory the migration needs, private like the code
/// that normally owns it (`~/.jsh/sessions`, `~/.local/state/jsh`). An existing
/// directory keeps its permissions.
fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    if fs::symlink_metadata(dir).is_ok() {
        return Ok(());
    }
    // Create every missing component 0700 instead of letting create_dir_all
    // leave the intermediates at the process umask: ~/.jsh holds session
    // snapshots, and those carry the session's environment variables.
    let mut missing = Vec::new();
    let mut cursor = Some(dir);
    while let Some(path) = cursor {
        if path.as_os_str().is_empty() || fs::symlink_metadata(path).is_ok() {
            break;
        }
        missing.push(path);
        cursor = path.parent();
    }
    for path in missing.into_iter().rev() {
        match fs::create_dir(path) {
            Ok(()) => fs::set_permissions(path, fs::Permissions::from_mode(0o700))?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment::ShellState;
    use std::os::unix::fs::MetadataExt;

    fn framed_bash_output(variables: &[(&str, &str)], sections: &str) -> Vec<u8> {
        let mut output = BASH_ENV_FRAME_MARKER.to_vec();
        for (name, value) in variables {
            output.extend_from_slice(name.as_bytes());
            output.push(b'=');
            output.extend_from_slice(value.as_bytes());
            output.push(0);
        }
        output.push(0);
        output.extend_from_slice(sections.as_bytes());
        output
    }

    fn parse_test_bash_output(output: &[u8], state: &mut ShellState) -> bool {
        parse_bash_output(output, state, &HashSet::new())
    }

    #[test]
    fn test_parse_bash_output_env_vars() {
        let output = framed_bash_output(
            &[("TEST_VAR", "hello_world"), ("MY_PATH", "/custom/path")],
            r#"=== ALIASES ===
=== FUNCTIONS ===
=== SHOPTS ==="#,
        );

        let mut state = ShellState::new(false);
        assert!(parse_test_bash_output(&output, &mut state));

        assert_eq!(state.get_var("TEST_VAR"), Some("hello_world"));
        assert_eq!(state.get_var("MY_PATH"), Some("/custom/path"));
    }

    #[test]
    fn test_parse_bash_output_aliases() {
        let output = framed_bash_output(
            &[],
            r#"=== ALIASES ===
alias ll='ls -la'
alias grep='grep --color=auto'
=== FUNCTIONS ===
=== SHOPTS ==="#,
        );

        let mut state = ShellState::new(false);
        assert!(parse_test_bash_output(&output, &mut state));

        assert_eq!(state.aliases.get("ll"), Some(&"ls -la".to_string()));
        assert_eq!(
            state.aliases.get("grep"),
            Some(&"grep --color=auto".to_string())
        );
    }

    #[test]
    fn bash_alias_listing_decodes_option_names_and_literal_quotes() {
        let output = framed_bash_output(
            &[],
            r#"=== ALIASES ===
alias -- -p='echo it'\''s ready'
alias -- --='"$HOME"'
alias edges=''\''a'\'''
alias quote=\'
alias empty=''
alias literal='echo $(pwd) \n'
alias broken='unfinished
alias extra='x' trailing
=== FUNCTIONS ===
=== SHOPTS ==="#,
        );
        let mut state = ShellState::new(false);
        assert!(parse_test_bash_output(&output, &mut state));
        assert_eq!(state.aliases["-p"], "echo it's ready");
        assert_eq!(state.aliases["--"], r#""$HOME""#);
        assert_eq!(state.aliases["edges"], "'a'");
        assert_eq!(state.aliases["quote"], "'");
        assert_eq!(state.aliases["empty"], "");
        assert_eq!(state.aliases["literal"], r"echo $(pwd) \n");
        assert!(!state.aliases.contains_key("broken"));
        assert!(!state.aliases.contains_key("extra"));
    }

    #[test]
    fn test_parse_bash_output_shopts() {
        let output = framed_bash_output(
            &[],
            r#"=== ALIASES ===
=== FUNCTIONS ===
=== SHOPTS ===
extglob         on
dotglob         off
globstar        on"#,
        );

        let mut state = ShellState::new(false);
        assert!(parse_test_bash_output(&output, &mut state));

        assert!(state.shell_opts.extglob);
        assert!(!state.shell_opts.dotglob);
        assert!(state.shell_opts.globstar);
    }

    #[test]
    fn test_parse_bash_output_mixed() {
        let output = framed_bash_output(
            &[("APP_NAME", "myapp")],
            r#"=== ALIASES ===
alias ll='ls -lah'
=== FUNCTIONS ===
=== SHOPTS ===
extglob         on"#,
        );

        let mut state = ShellState::new(false);
        assert!(parse_test_bash_output(&output, &mut state));

        assert_eq!(state.get_var("APP_NAME"), Some("myapp"));
        assert_eq!(state.aliases.get("ll"), Some(&"ls -lah".to_string()));
        assert!(state.shell_opts.extglob);
    }

    #[test]
    fn environment_frame_preserves_arbitrary_values_and_is_atomic_on_errors() {
        let complex = "line one\nline two 'single' \"double\" \\ === ALIASES ===";
        let output = framed_bash_output(
            &[("JSH_FRAMED_COMPLEX", complex), ("JSH_FRAMED_EMPTY", "")],
            "=== ALIASES ===\n",
        );
        let mut state = ShellState::new(false);
        assert!(parse_test_bash_output(&output, &mut state));
        assert_eq!(state.get_var("JSH_FRAMED_COMPLEX"), Some(complex));
        assert_eq!(state.get_var("JSH_FRAMED_EMPTY"), Some(""));

        let special = framed_bash_output(
            &[
                ("BASH_FUNC_exported%%", "() {  :\n}"),
                ("JSH_AFTER_SPECIAL", "imported"),
            ],
            "",
        );
        assert!(parse_test_bash_output(&special, &mut state));
        assert_eq!(state.get_var("BASH_FUNC_exported%%"), None);
        assert_eq!(state.get_var("JSH_AFTER_SPECIAL"), Some("imported"));

        let malformed = b"\0JSH_ENVIRONMENT_V1\0JSH_PARTIAL=not-terminated";
        assert!(import_bash_environment_frame(malformed, &mut state, &HashSet::new()).is_none());
        assert_eq!(state.get_var("JSH_PARTIAL"), None);

        let duplicate = framed_bash_output(
            &[("JSH_DUPLICATE", "first"), ("JSH_DUPLICATE", "second")],
            "",
        );
        assert!(import_bash_environment_frame(&duplicate, &mut state, &HashSet::new()).is_none());
        assert_eq!(state.get_var("JSH_DUPLICATE"), None);
        state.unset_var("JSH_FRAMED_COMPLEX");
        state.unset_var("JSH_FRAMED_EMPTY");
        state.unset_var("JSH_AFTER_SPECIAL");
    }

    #[test]
    fn environment_frame_applies_prior_removals_atomically_and_protects_sentinels() {
        let mut state = ShellState::new(false);
        for (name, value) in [
            ("JSH_FRAME_REMOVE", "old"),
            ("JSH_FRAME_UPDATE", "old"),
            ("JSH_FRAME_UNSENT", "keep"),
            ("BASH_FUNC_jsh_frame%%", "() {  :\n}"),
            ("ODD.NAME", "keep"),
            ("SHLVL", "7"),
            ("_", "jsh"),
            ("PS1", "jsh-prompt"),
            ("HISTFILE", "jsh-history"),
        ] {
            // Populate only this ShellState. In particular, do not rewrite
            // process-wide SHLVL/PS1/HISTFILE while tests run in parallel.
            state.globals.insert(
                name.to_string(),
                crate::variables::Variable::exported(value.to_string()),
            );
        }
        let mut prior_environment: HashSet<String> = [
            "JSH_FRAME_REMOVE",
            "JSH_FRAME_UPDATE",
            "BASH_FUNC_jsh_frame%%",
            "ODD.NAME",
            "SHLVL",
            "_",
            "PS1",
            "HISTFILE",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        for name in BASH_IMPLICITLY_OMITTED_ENV_NAMES {
            state.globals.insert(
                (*name).to_string(),
                crate::variables::Variable::exported("keep".to_string()),
            );
            prior_environment.insert((*name).to_string());
        }

        let malformed = b"\0JSH_ENVIRONMENT_V1\0JSH_FRAME_UPDATE=new";
        assert!(import_bash_environment_frame(malformed, &mut state, &prior_environment).is_none());
        assert_eq!(state.get_var("JSH_FRAME_REMOVE"), Some("old"));
        assert_eq!(state.get_var("JSH_FRAME_UPDATE"), Some("old"));

        let duplicate = framed_bash_output(
            &[
                ("JSH_FRAME_UPDATE", "first"),
                ("JSH_FRAME_UPDATE", "second"),
            ],
            "",
        );
        assert!(
            import_bash_environment_frame(&duplicate, &mut state, &prior_environment).is_none()
        );
        assert_eq!(state.get_var("JSH_FRAME_REMOVE"), Some("old"));
        assert_eq!(state.get_var("JSH_FRAME_UPDATE"), Some("old"));

        let valid = framed_bash_output(&[("JSH_FRAME_UPDATE", "new")], "");
        assert!(import_bash_environment_frame(&valid, &mut state, &prior_environment).is_some());
        assert_eq!(state.get_var("JSH_FRAME_REMOVE"), None);
        assert_eq!(state.get_var("JSH_FRAME_UPDATE"), Some("new"));
        assert_eq!(state.get_var("JSH_FRAME_UNSENT"), Some("keep"));
        assert_eq!(state.get_var("BASH_FUNC_jsh_frame%%"), Some("() {  :\n}"));
        assert_eq!(state.get_var("ODD.NAME"), Some("keep"));
        assert_eq!(state.get_var("SHLVL"), Some("7"));
        assert_eq!(state.get_var("_"), Some("jsh"));
        assert_eq!(state.get_var("PS1"), Some("jsh-prompt"));
        assert_eq!(state.get_var("HISTFILE"), Some("jsh-history"));
        for name in BASH_IMPLICITLY_OMITTED_ENV_NAMES {
            assert_eq!(state.get_var(name), Some("keep"), "{name} was removed");
        }

        // The importer exported this unique test variable into the process
        // environment. The protected and unrepresentable fixtures stayed
        // local to ShellState and can be removed without global side effects.
        state.unset_var("JSH_FRAME_UPDATE");
        for name in [
            "JSH_FRAME_UNSENT",
            "BASH_FUNC_jsh_frame%%",
            "ODD.NAME",
            "SHLVL",
            "_",
            "PS1",
            "HISTFILE",
        ] {
            state.globals.remove(name);
        }
        for name in BASH_IMPLICITLY_OMITTED_ENV_NAMES {
            state.globals.remove(*name);
        }
    }

    #[test]
    fn bash_bridge_round_trips_multiline_and_quoted_environment_values() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("complex-env.bashrc");
        std::fs::write(
            &path,
            r#"export JSH_COMPLEX_BASH_VALUE=$'line one\nline two "double" \'single\' \\ === ALIASES ==='
export JSH_DERIVED_FROM_STATE="${JSH_STATE_ONLY_INPUT-unset}"
export __jsh_env_name=original
unset JSH_REMOVED_BY_BASH_STARTUP
jsh_exported_function() { :; }
export -f jsh_exported_function
trap 'builtin printf "\0JSH_ENVIRONMENT_V1\0DEBUG_FORGED=bad\0\0"' DEBUG
trap 'builtin printf "\0JSH_ENVIRONMENT_V1\0RETURN_FORGED=bad\0\0"' RETURN
trap 'builtin printf "\0JSH_ENVIRONMENT_V1\0FORGED=bad\0\0"' EXIT
"#,
        )
        .expect("write rc file");

        let mut state = ShellState::new(false);
        // Populate only ShellState, not the Rust process environment: this is
        // the boundary a restored session and the live `export` builtin both
        // rely on before the fallback Bash evaluates the sourced file.
        state.globals.insert(
            "JSH_STATE_ONLY_INPUT".to_string(),
            crate::variables::Variable::exported("state-value".to_string()),
        );
        state.globals.insert(
            "JSH_REMOVED_BY_BASH_STARTUP".to_string(),
            crate::variables::Variable::exported("old-value".to_string()),
        );
        for (name, value) in [
            ("HISTFILE", "original-history-path"),
            ("PS1", "jsh-prompt"),
            ("SHLVL", "7"),
            ("_", "jsh"),
        ] {
            state.globals.insert(
                name.to_string(),
                crate::variables::Variable::exported(value.to_string()),
            );
        }
        source_via_bash(&path, &mut state);
        assert_eq!(
            state.get_var("JSH_COMPLEX_BASH_VALUE"),
            Some("line one\nline two \"double\" 'single' \\ === ALIASES ===")
        );
        assert_eq!(state.get_var("__jsh_env_name"), Some("original"));
        assert_eq!(state.get_var("JSH_DERIVED_FROM_STATE"), Some("state-value"));
        assert_eq!(state.get_var("JSH_REMOVED_BY_BASH_STARTUP"), None);
        assert_eq!(state.get_var("HISTFILE"), Some("original-history-path"));
        assert_eq!(state.get_var("PS1"), Some("jsh-prompt"));
        assert_eq!(state.get_var("SHLVL"), Some("7"));
        assert_eq!(state.get_var("_"), Some("jsh"));
        assert_eq!(state.get_var("DEBUG_FORGED"), None);
        assert_eq!(state.get_var("RETURN_FORGED"), None);
        assert_eq!(state.get_var("FORGED"), None);
        state.unset_var("JSH_COMPLEX_BASH_VALUE");
        state.unset_var("JSH_STATE_ONLY_INPUT");
        state.unset_var("JSH_DERIVED_FROM_STATE");
        state.unset_var("__jsh_env_name");
        for name in ["HISTFILE", "PS1", "SHLVL", "_"] {
            state.globals.remove(name);
        }
    }

    #[test]
    fn bash_bridge_treats_special_config_path_as_data() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("startup \"$(false)\" file");
        std::fs::write(&path, "export JSH_SPECIAL_RC_PATH=loaded\n").expect("write rc file");

        let mut state = ShellState::new(false);
        source_via_bash(&path, &mut state);

        assert_eq!(state.get_var("JSH_SPECIAL_RC_PATH"), Some("loaded"));
        state.unset_var("JSH_SPECIAL_RC_PATH");
    }

    /// The guard that opens ~/.bashrc on Debian, Ubuntu, Fedora and every
    /// image built from them. Everything a user configures lives below it.
    const INTERACTIVE_GUARD: &str = "case $- in\n    *i*) ;;\n      *) return;;\nesac\n";

    #[test]
    fn bash_bridge_runs_past_the_stock_interactive_guard() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("guarded.bashrc");
        std::fs::write(
            &path,
            format!("{INTERACTIVE_GUARD}export JSH_PAST_THE_GUARD=loaded\n"),
        )
        .expect("write rc file");

        let mut state = ShellState::new(false);
        source_via_bash(&path, &mut state);

        assert_eq!(
            state.get_var("JSH_PAST_THE_GUARD"),
            Some("loaded"),
            "the helper bash reported a non-interactive $-, so the rc returned \
             at its first line and jsh imported nothing"
        );
        state.unset_var("JSH_PAST_THE_GUARD");
    }

    /// A stand-in for `/opt/conda/bin/conda` that answers the two subcommands
    /// the shell hook is built out of, and nothing else.
    ///
    /// The `activate` reply is conda's own protocol: the `conda` shell function
    /// asks the binary what to do, and evaluates the answer in the *shell's own*
    /// process. That is the whole reason the hook has to exist — a `conda`
    /// resolved from PATH runs in a child and cannot change this shell's
    /// environment, which is what "run 'conda init' before 'conda activate'" is
    /// telling the user. Anything but `shell.posix` gets that same refusal, so
    /// a test that loses the hook fails the way the bug did.
    fn fake_conda(dir: &Path) -> PathBuf {
        let root = dir.join("miniconda");
        fs::create_dir_all(root.join("bin")).expect("conda bin dir");
        let exe = root.join("bin").join("conda");
        fs::write(
            &exe,
            r#"#!/bin/sh
case "$1 $2" in
"shell.posix hook")
    cat <<'HOOK'
export CONDA_EXE='__SELF__'
export CONDA_SHLVL=0
__conda_activate() {
    \local ask_conda
    ask_conda="$("$CONDA_EXE" shell.posix "$@")" || \return
    \eval "$ask_conda"
}
conda() {
    \local cmd="${1-__missing__}"
    case "$cmd" in
        activate|deactivate)
            __conda_activate "$@"
            ;;
        *)
            "$CONDA_EXE" "$@"
            ;;
    esac
}
HOOK
    ;;
"shell.posix activate")
    echo "export CONDA_PREFIX='__ROOT__/envs/$3'"
    echo "export CONDA_DEFAULT_ENV='$3'"
    echo "export CONDA_SHLVL=1"
    ;;
*)
    echo "CondaError: Run 'conda init' before 'conda activate'" >&2
    exit 1
    ;;
esac
"#
            .replace("__SELF__", &exe.display().to_string())
            .replace("__ROOT__", &root.display().to_string()),
        )
        .expect("write fake conda");
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).expect("chmod fake conda");
        exe
    }

    /// The bug this whole path exists for, start to finish: a stock guarded
    /// `~/.bashrc` carrying a `conda init` block, imported at startup, followed
    /// by the user typing `conda activate`.
    ///
    /// Every stage is load-bearing. The guard is what a non-interactive helper
    /// bash returns at, taking `CONDA_EXE` with it; `CONDA_EXE` is what the
    /// hook loader keys off; and the hook is what makes `conda` a function that
    /// can change *this* process rather than a binary that cannot.
    #[test]
    fn conda_activate_survives_a_guarded_bashrc() {
        // This test mutates the process environment and forks through command
        // substitution. Other test threads can be inside environment/library
        // locks at fork time, so exercise the scenario in its own process.
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "config::tests::internal_guarded_conda_process",
                "--test-threads=1",
                "--nocapture",
            ])
            .output()
            .expect("isolated guarded conda test");
        assert!(
            output.status.success(),
            "stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    #[ignore = "isolated process for guarded conda startup"]
    fn internal_guarded_conda_process() {
        let dir = tempfile::tempdir().expect("tempdir");
        let conda = fake_conda(dir.path());
        let home = dir.path().join("home");
        fs::create_dir_all(&home).expect("home dir");
        fs::write(
            home.join(".bashrc"),
            format!(
                "{INTERACTIVE_GUARD}\n\
                 # >>> conda initialize >>>\n\
                 export CONDA_EXE='{}'\n\
                 # <<< conda initialize <<<\n",
                conda.display()
            ),
        )
        .expect("write bashrc");

        let mut state = ShellState::new(false);
        state.home_dir = home;
        state.shell_opts.config_source = ConfigSource::Bashrc;

        load_config(&mut state);
        assert_eq!(
            state.get_var("CONDA_EXE"),
            Some(conda.display().to_string().as_str()),
            "the conda init block never ran, so nothing downstream can work"
        );

        refresh_shell_integrations(&mut state);
        assert!(
            state.functions.contains_key("conda"),
            "the shell hook did not define conda as a function, so `conda \
             activate` would run the binary in a child and report that \
             `conda init` has not been run"
        );

        let activate = parser::parse("conda activate demo").expect("parse activate");
        executor::execute_program(&activate, &mut state);

        assert_eq!(state.get_var("CONDA_DEFAULT_ENV"), Some("demo"));
        assert_eq!(
            state.get_var("CONDA_PREFIX"),
            Some(
                dir.path()
                    .join("miniconda")
                    .join("envs")
                    .join("demo")
                    .display()
                    .to_string()
                    .as_str()
            ),
        );
        for name in [
            "CONDA_EXE",
            "CONDA_PREFIX",
            "CONDA_DEFAULT_ENV",
            "CONDA_SHLVL",
        ] {
            state.unset_var(name);
        }
    }

    /// Loose permissions on the user's own tree are not a reason to drop the
    /// hook. They are the normal state of the container images this keeps being
    /// reported from, where `$HOME` and the conda prefix are both mode 0777 —
    /// and where jsh has already sourced the equally loose `.bashrc` that named
    /// the binary, and bash has already run it.
    #[test]
    fn a_world_writable_conda_prefix_still_yields_a_hook() {
        let dir = tempfile::tempdir().expect("tempdir");
        let conda = fake_conda(dir.path());
        fs::set_permissions(&conda, fs::Permissions::from_mode(0o777)).expect("chmod conda");
        fs::set_permissions(
            conda.parent().expect("bin dir"),
            fs::Permissions::from_mode(0o777),
        )
        .expect("chmod bin");

        let mut state = ShellState::new(false);
        state.export_var("CONDA_EXE", &conda.display().to_string());
        refresh_shell_integrations(&mut state);

        assert!(
            state.functions.contains_key("conda"),
            "a mode 0777 conda under the user's own directory was refused"
        );
        for name in ["CONDA_EXE", "CONDA_SHLVL"] {
            state.unset_var(name);
        }
    }

    #[test]
    fn native_config_uses_program_control_flow() {
        let dir = tempfile::tempdir().expect("tempdir");
        let errexit_path = dir.path().join("errexit.jsh");
        std::fs::write(
            &errexit_path,
            "set -e; false; export JSH_AFTER_FAILED_RC=bad\n",
        )
        .expect("write rc file");

        let mut state = ShellState::new(false);
        load_config_file(&errexit_path, &mut state);
        assert_eq!(state.last_exit_code, 1);
        assert_eq!(state.get_var("JSH_AFTER_FAILED_RC"), None);

        let exit_path = dir.path().join("exit.jsh");
        std::fs::write(&exit_path, "exit 7; export JSH_AFTER_EXIT_RC=bad\n")
            .expect("write rc file");
        crate::builtins::reset_exit_request();
        load_config_file(&exit_path, &mut state);
        assert_eq!(state.last_exit_code, 7);
        assert_eq!(state.get_var("JSH_AFTER_EXIT_RC"), None);
        assert!(crate::builtins::EXIT_REQUESTED.load(std::sync::atomic::Ordering::SeqCst));

        let integration = parser::parse("export JSH_AFTER_PREEXISTING_EXIT=bad")
            .expect("parse integration command");
        executor::execute_program(&integration, &mut state);
        assert_eq!(state.last_exit_code, 7);
        assert_eq!(state.get_var("JSH_AFTER_PREEXISTING_EXIT"), None);
        crate::builtins::reset_exit_request();
    }

    // ── Legacy rsh → jsh migration ──────────────────────────────────────────
    //
    // Every test below drives `migrate_legacy_rsh_data_in` with an explicit
    // root under the test's own tempdir. The implicit `migrate_legacy_rsh_data`
    // entry point resolves $HOME and is disabled under cfg(test) precisely so
    // that no unit test can write into the developer's home directory.

    const OLD_HISTORY: &str = concat!(
        r#"{"rsh_history_version":1,"command":"echo one","timestamp":10,"cwd":"/p"}"#,
        "\n",
        r#"{"rsh_history_version":1,"command":"make -j","timestamp":11,"cwd":"/p"}"#,
        "\n"
    );

    fn legacy_layout(root: &Path) -> (PathBuf, PathBuf) {
        let home = root.join("home");
        let state = root.join("state");
        fs::create_dir_all(home.join(".rsh").join("sessions")).expect("legacy sessions dir");
        fs::create_dir_all(home.join(".rsh").join("workflows")).expect("legacy workflows dir");
        fs::create_dir_all(state.join("rsh")).expect("legacy state dir");
        fs::write(home.join(".rshrc"), "export FROM_RSHRC=1\n").expect("rc");
        fs::write(home.join(".rsh_history"), OLD_HISTORY).expect("history");
        fs::write(home.join(".rsh_bookmarks"), "proj|/p\n").expect("bookmarks");
        fs::write(home.join(".rsh_z"), "/p|1.5|10\n").expect("zjump");
        fs::write(home.join(".rsh").join("sessions").join("tab1.json"), "{}").expect("snapshot");
        fs::write(
            home.join(".rsh").join("workflows").join("w.yaml"),
            "name: w",
        )
        .expect("workflow");
        fs::write(state.join("rsh").join("executions.jsonl"), "{}\n").expect("journal");
        fs::write(state.join("rsh").join("executions.lock"), "").expect("journal lock");
        (home, state)
    }

    fn mode_of(path: &Path) -> u32 {
        fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    #[test]
    fn legacy_rsh_data_is_copied_when_the_jsh_path_is_absent() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (home, state) = legacy_layout(temp.path());

        let report = migrate_legacy_rsh_data_in(&home, &state);

        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(report.migrated.len(), 7, "{:?}", report.migrated);
        assert_eq!(
            fs::read_to_string(home.join(".jsh_history")).expect("new history"),
            OLD_HISTORY
        );
        assert_eq!(
            fs::read_to_string(home.join(".jshrc")).expect("new rc"),
            "export FROM_RSHRC=1\n"
        );
        assert_eq!(
            fs::read_to_string(home.join(".jsh_bookmarks")).expect("new bookmarks"),
            "proj|/p\n"
        );
        assert_eq!(
            fs::read_to_string(home.join(".jsh_z")).expect("new zjump db"),
            "/p|1.5|10\n"
        );
        assert!(home
            .join(".jsh")
            .join("sessions")
            .join("tab1.json")
            .is_file());
        assert!(home.join(".jsh").join("workflows").join("w.yaml").is_file());
        assert!(state.join("jsh").join("executions.jsonl").is_file());
        // Lock files are per-installation coordination, not data.
        assert!(!state.join("jsh").join("executions.lock").exists());

        // Copy, never move: an installed rsh binary may still be in use.
        assert!(home.join(".rsh_history").is_file());
        assert!(home.join(".rshrc").is_file());
        assert!(home
            .join(".rsh")
            .join("sessions")
            .join("tab1.json")
            .is_file());
        assert!(state.join("rsh").join("executions.jsonl").is_file());

        // History, snapshots and the journal are private data.
        assert_eq!(mode_of(&home.join(".jsh_history")), 0o600);
        assert_eq!(
            mode_of(&home.join(".jsh").join("sessions").join("tab1.json")),
            0o600
        );
        assert_eq!(mode_of(&home.join(".jsh").join("sessions")), 0o700);
        assert_eq!(mode_of(&home.join(".jsh")), 0o700);
        assert_eq!(mode_of(&state.join("jsh")), 0o700);

        // No temporary artefacts left behind.
        let leftovers: Vec<String> = fs::read_dir(&home)
            .expect("read home")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("jsh-migrate"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn migration_never_overwrites_existing_jsh_data() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (home, state) = legacy_layout(temp.path());
        fs::write(home.join(".jsh_history"), "keep me\n").expect("existing history");
        fs::create_dir_all(home.join(".jsh").join("sessions")).expect("existing sessions dir");
        fs::write(
            home.join(".jsh").join("sessions").join("tab1.json"),
            "{\"keep\":1}",
        )
        .expect("existing snapshot");

        let report = migrate_legacy_rsh_data_in(&home, &state);

        assert_eq!(
            fs::read_to_string(home.join(".jsh_history")).expect("history"),
            "keep me\n"
        );
        assert_eq!(
            fs::read_to_string(home.join(".jsh").join("sessions").join("tab1.json"))
                .expect("snapshot"),
            "{\"keep\":1}"
        );
        assert!(!report
            .migrated
            .iter()
            .any(|line| line.contains(".rsh_history")));
        // Untouched destinations do not stop the rest of the pass.
        assert!(report.migrated.iter().any(|line| line.contains(".rshrc")));
    }

    #[test]
    fn a_second_migration_pass_is_a_no_op() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (home, state) = legacy_layout(temp.path());

        let first = migrate_legacy_rsh_data_in(&home, &state);
        assert!(!first.migrated.is_empty());
        let history_before = fs::metadata(home.join(".jsh_history")).expect("history metadata");

        let second = migrate_legacy_rsh_data_in(&home, &state);
        assert!(second.is_empty(), "{second:?}");
        // Same inode: the file was not rewritten, not even identically.
        assert_eq!(
            history_before.ino(),
            fs::metadata(home.join(".jsh_history"))
                .expect("history metadata")
                .ino()
        );
    }

    #[test]
    fn an_unreadable_legacy_file_is_a_warning_and_the_rest_still_migrates() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (home, state) = legacy_layout(temp.path());
        fs::set_permissions(home.join(".rsh_history"), fs::Permissions::from_mode(0o000))
            .expect("make history unreadable");
        fs::set_permissions(
            home.join(".rsh").join("workflows"),
            fs::Permissions::from_mode(0o000),
        )
        .expect("make workflows unreadable");

        let report = migrate_legacy_rsh_data_in(&home, &state);

        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains(".rsh_history")),
            "{:?}",
            report.warnings
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|warning| warning.contains("workflows")),
            "{:?}",
            report.warnings
        );
        assert!(!home.join(".jsh_history").exists());
        assert!(home.join(".jshrc").is_file());
        assert!(state.join("jsh").join("executions.jsonl").is_file());

        // Leave the tempdir removable.
        fs::set_permissions(
            home.join(".rsh").join("workflows"),
            fs::Permissions::from_mode(0o700),
        )
        .expect("restore workflows permissions");
    }

    #[test]
    fn a_symlink_is_never_followed_on_either_side() {
        let temp = tempfile::tempdir().expect("tempdir");
        let (home, state) = legacy_layout(temp.path());
        let outside = temp.path().join("outside.txt");
        fs::write(&outside, "must not be touched\n").expect("outside file");

        // A symlinked source is data we refuse to interpret.
        fs::remove_file(home.join(".rsh_bookmarks")).expect("drop bookmarks");
        std::os::unix::fs::symlink(&outside, home.join(".rsh_bookmarks")).expect("link source");
        // A dangling destination symlink is still something the user placed.
        std::os::unix::fs::symlink(temp.path().join("nowhere"), home.join(".jsh_z"))
            .expect("link destination");

        let report = migrate_legacy_rsh_data_in(&home, &state);

        assert!(!home.join(".jsh_bookmarks").exists());
        assert!(report
            .warnings
            .iter()
            .any(|warning| warning.contains(".rsh_bookmarks")));
        assert!(!temp.path().join("nowhere").exists());
        assert_eq!(
            fs::read_to_string(&outside).expect("outside file"),
            "must not be touched\n"
        );
    }
}
