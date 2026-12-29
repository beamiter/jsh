//! Unified metadata and discovery for commands implemented by jsh.
//!
//! Execution still lives in the classic and value-builtin routing tables.  The
//! catalog deliberately sits above both tables so help, completion,
//! highlighting, and suggestions all see the same stable set of names.

use crate::signature::{Signature, SIGNATURES};
use once_cell::sync::Lazy;
use std::collections::BTreeMap;

/// How a command participates in the in-process value pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueRoute {
    /// The command has no value-aware handler.
    None,
    /// The value-aware handler is available whenever the command is invoked.
    Always,
    /// The handler is used only in a multi-command value pipeline.
    ///
    /// `ls` and `ps` use this route so their bare forms continue to resolve to
    /// the user's external commands.
    ContextOnly,
}

impl ValueRoute {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Always => "always",
            Self::ContextOnly => "context-only",
        }
    }
}

/// One public command known to jsh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandInfo {
    pub name: &'static str,
    pub canonical_name: &'static str,
    /// Present in the classic/fork-path routing table.
    pub classic_route: bool,
    pub value_route: ValueRoute,
}

impl CommandInfo {
    /// Whether normal command dispatch may invoke this name as a shell builtin.
    ///
    /// Pipeline-only value routes remain discoverable but intentionally return
    /// false here, preserving external dispatch for a bare `ls` or `ps`.
    pub fn is_builtin(self) -> bool {
        self.classic_route || self.value_route == ValueRoute::Always
    }

    /// Declarative signature, following a compatibility alias to its canonical
    /// command when necessary.
    pub fn signature(self) -> Option<&'static Signature> {
        SIGNATURES
            .get(self.name)
            .copied()
            .or_else(|| SIGNATURES.get(self.canonical_name).copied())
    }

    /// Concise, user-facing description suitable for help and completion.
    pub fn summary(self) -> &'static str {
        self.signature()
            .map(|signature| signature.desc)
            .unwrap_or_else(|| fallback_summary(self.canonical_name))
    }

    /// Usage syntax retained for classic commands that do not yet have a
    /// declarative signature. Signed commands render their typed signature
    /// instead.
    pub fn usage(self) -> Option<&'static str> {
        fallback_usage(self.canonical_name)
    }

    /// Option and behavior notes retained from the classic help table.
    pub fn detail(self) -> Option<&'static str> {
        fallback_detail(self.canonical_name)
    }

    /// When this builtin shares its name with a system program, the help
    /// paragraph saying which invocations run the builtin and which the
    /// program (see [`crate::shadowing`]).
    pub fn shadow_note(self) -> Option<String> {
        crate::shadowing::get(self.name).map(|shadow| shadow.help_note())
    }

    /// Render the same examples, aliases and shadowing notes for both
    /// direct help and help piped into a value command.
    pub(crate) fn render_help(self) -> String {
        let alias = self.name != self.canonical_name;
        let mut help = if let Some(signature) = self.signature() {
            let mut text = signature.render_help();
            if alias {
                text.push_str(&format!(
                    "Alias: {} -> {}\n",
                    self.name, self.canonical_name
                ));
            }
            text
        } else {
            let mut text = self.name.to_owned();
            if alias {
                text.push_str(&format!(" (alias of {})", self.canonical_name));
            }
            text.push_str(&format!("\n  {}\n", self.summary()));
            if let Some(usage) = self.usage() {
                text.push_str(&format!("\nUsage: {usage}\n"));
            }
            text
        };
        for paragraph in [self.detail(), self.shadow_note().as_deref()]
            .into_iter()
            .flatten()
        {
            help.push('\n');
            help.push_str(paragraph);
            help.push('\n');
        }
        help
    }

    /// One stable machine-readable help schema shared by both execution paths.
    pub fn help_record(self) -> crate::value::Value {
        use crate::value::Value;
        use indexmap::IndexMap;

        let mut record = IndexMap::new();
        record.insert("name".to_string(), Value::String(self.name.to_string()));
        record.insert(
            "canonical_name".to_string(),
            Value::String(self.canonical_name.to_string()),
        );
        record.insert(
            "desc".to_string(),
            Value::String(self.summary().to_string()),
        );
        record.insert("classic_route".to_string(), Value::Bool(self.classic_route));
        record.insert(
            "value_route".to_string(),
            Value::String(self.value_route.as_str().to_string()),
        );
        if let Some(usage) = self.usage() {
            record.insert("usage".to_string(), Value::String(usage.to_string()));
        }
        if let Some(detail) = self.detail() {
            record.insert("detail".to_string(), Value::String(detail.to_string()));
        }
        if let Some(shadow) = crate::shadowing::get(self.name) {
            record.insert("shadows".to_string(), shadow.to_record());
        }
        if let Some(signature) = self.signature() {
            record.insert("signature".to_string(), signature.to_record());
        }
        Value::Record(record)
    }
}

static COMMANDS: Lazy<Vec<CommandInfo>> = Lazy::new(|| {
    let mut commands: BTreeMap<&'static str, CommandInfo> = BTreeMap::new();

    // BUILTIN_NAMES is the low-level classic/fork routing surface.  Discovery
    // must consume this catalog instead of reading that table directly.
    for &name in crate::builtins::BUILTIN_NAMES {
        commands
            .entry(name)
            .or_insert_with(|| command_info(name))
            .classic_route = true;
    }

    for &name in crate::value_builtins::VALUE_BUILTINS.keys() {
        commands
            .entry(name)
            .or_insert_with(|| command_info(name))
            .value_route = if matches!(name, "ls" | "ps") {
            ValueRoute::ContextOnly
        } else {
            ValueRoute::Always
        };
    }

    commands.into_values().collect()
});

static ALL_NAMES: Lazy<Vec<&'static str>> =
    Lazy::new(|| COMMANDS.iter().map(|command| command.name).collect());

static BUILTIN_NAMES: Lazy<Vec<&'static str>> = Lazy::new(|| {
    COMMANDS
        .iter()
        .copied()
        .filter(|command| command.is_builtin())
        .map(|command| command.name)
        .collect()
});

fn command_info(name: &'static str) -> CommandInfo {
    CommandInfo {
        name,
        canonical_name: canonical_name(name),
        classic_route: false,
        value_route: ValueRoute::None,
    }
}

fn canonical_name(name: &'static str) -> &'static str {
    match name {
        "." => "source",
        "[" => "test",
        "wf" => "workflow",
        _ => name,
    }
}

/// All catalog entries, sorted lexicographically by command name.
pub fn entries() -> &'static [CommandInfo] {
    COMMANDS.as_slice()
}

/// Every discoverable command name, sorted and unique.
///
/// This includes pipeline-only value routes such as `ls` and `ps`.
pub fn all_names() -> &'static [&'static str] {
    ALL_NAMES.as_slice()
}

/// Names that normal command dispatch recognises as builtins, sorted and
/// unique.  Pipeline-only `ls`/`ps` are intentionally absent.
pub fn builtin_names() -> &'static [&'static str] {
    BUILTIN_NAMES.as_slice()
}

/// Look up a discoverable command by its public name.
pub fn get(name: &str) -> Option<&'static CommandInfo> {
    COMMANDS
        .binary_search_by(|command| command.name.cmp(name))
        .ok()
        .map(|index| &COMMANDS[index])
}

/// True for every name in the discovery catalog, including context-only
/// value routes.
pub fn contains(name: &str) -> bool {
    get(name).is_some()
}

/// True when normal dispatch may invoke `name` as a shell builtin.
pub fn is_builtin(name: &str) -> bool {
    // A first invocation should not allocate and sort help metadata for
    // every other command. Pipeline-only names stay external here.
    crate::builtins::is_classic_builtin(name) || crate::value_builtins::is_value_aware(name)
}

/// Return a command's canonical name (for example, `.` resolves to `source`).
pub fn canonical(name: &str) -> Option<&'static str> {
    get(name).map(|command| command.canonical_name)
}

/// Return the static signature for a command or canonical compatibility alias.
pub fn signature(name: &str) -> Option<&'static Signature> {
    get(name).and_then(|command| command.signature())
}

/// Return a concise description for every discoverable command.
pub fn summary(name: &str) -> Option<&'static str> {
    get(name).map(|command| command.summary())
}

fn fallback_summary(name: &str) -> &'static str {
    match name {
        ":" => "Do nothing successfully.",
        "[[" => "Evaluate an extended conditional expression.",
        "agent" => "Run the optional AI assistant.",
        "alias" => "Define or display command aliases.",
        "avg" => "Calculate the average of numeric input.",
        "bg" => "Resume a stopped job in the background.",
        "bookmark" => "Manage named directory bookmarks.",
        "break" => "Exit one or more enclosing loops.",
        "builtin" => "Run a shell builtin by name.",
        "caller" => "Print the line and file of the current function call.",
        "cd" => "Change the current working directory.",
        "command" => "Run or describe a command without alias expansion.",
        "compgen" => "Generate completion candidates.",
        "complete" => "Register or inspect command completion rules.",
        "context" => "Inspect captured command execution context.",
        "continue" => "Resume an enclosing loop at its next iteration.",
        "debug-completion" => "Inspect completion results for an input buffer.",
        "debug-profile" => "Profile repeated command execution.",
        "debug-timing" => "Measure command execution time.",
        "debug-trace" => "Trace command execution.",
        "declare" => "Declare variables and set variable or function attributes.",
        "dedupe" => "Remove duplicate input lines.",
        "dirs" => "Display the directory stack.",
        "disown" => "Remove jobs from the shell's job table.",
        "echo" => "Print arguments separated by spaces.",
        "enable" => "Enable or disable shell builtins.",
        "eval" => "Parse and execute arguments as shell code.",
        "exec" => "Replace the shell with another command.",
        "exit" => "Exit the shell with an optional status.",
        "export" => "Export variables or shell functions to child processes.",
        "false" => "Return an unsuccessful status.",
        "fg" => "Bring a job to the foreground.",
        "filter" => "Filter input lines by a pattern.",
        "getopts" => "Parse positional parameters as options.",
        "hash" => "Record and inspect command locations.",
        "history" => "Display recorded commands, optionally limited to the last N entries.",
        "hook" => "Manage shell lifecycle hooks.",
        "jobs" => "List active jobs.",
        "kill" => "Send a signal to processes or jobs.",
        "let" => "Evaluate arithmetic expressions.",
        "local" => "Declare variables local to a function.",
        "lower" => "Convert text to lowercase.",
        "map" => "Transform input lines with a replacement expression.",
        "mapfile" => "Read lines from input into an indexed array.",
        "max" => "Find the maximum numeric input.",
        "min" => "Find the minimum numeric input.",
        "popd" => "Pop a directory from the stack and change to it.",
        "printf" => "Print formatted output.",
        "pushd" => "Push a directory onto the stack and change to it.",
        "pwd" => "Print the current working directory.",
        "read" => "Read a line into shell variables.",
        "readarray" => "Read lines from input into an indexed array.",
        "readonly" => "Protect variables or function definitions against changes.",
        "return" => "Return from a function with an optional status.",
        "set" => "Set shell options or positional parameters.",
        "shift" => "Shift positional parameters to the left.",
        "shopt" => "Set or display optional shell behavior.",
        "source" => "Execute a file in the current shell.",
        "stats" => "Calculate summary statistics for numeric input.",
        "sum" => "Sum numeric input.",
        "test" => "Evaluate a conditional expression.",
        "times" => "Print accumulated user and system CPU times.",
        "trap" => "Set signal and shell-exit handlers.",
        "trim" => "Trim surrounding whitespace from text.",
        "true" => "Return a successful status.",
        "type" => "Describe how command names resolve.",
        "typeset" => "Set variable or function attributes (synonym for declare).",
        "ulimit" => "Display or set process resource limits.",
        "umask" => "Display or set the file mode creation mask.",
        "unalias" => "Remove command aliases.",
        "uniq" => "Remove adjacent duplicate input lines.",
        "unset" => "Remove variables or functions.",
        "upper" => "Convert text to uppercase.",
        "wait" => "Wait for jobs or processes to finish.",
        "workflow" => "List, inspect, or render local workflow templates.",
        "z" => "Jump to a frecency-ranked directory.",
        _ => "Run a jsh built-in command.",
    }
}

fn fallback_usage(name: &str) -> Option<&'static str> {
    Some(match name {
        "cd" => "cd [-] [dir]",
        "exit" => "exit [N]",
        "export" => "export [-fn] [name[=value] ...] or export -p",
        "unset" => "unset [-f] [-v] [-n] [name ...]",
        "echo" => "echo [-neE] [args...]",
        "printf" => "printf [-v var] format [args...]",
        "pwd" => "pwd [-LP]",
        "alias" => "alias [-p] [name[=value]...]",
        "unalias" => "unalias [-a] name...",
        "type" => "type [-afptP] name...",
        "source" => "source [-p path] [--] file [args...]",
        "eval" => "eval [args...]",
        "read" => "read [-Eers] [-a array] [-d delim] [-i text] [-n nchars] [-N nchars] [-p prompt] [-t timeout] [-u fd] [name ...]",
        "test" => "test expr",
        "set" => "set [-/+euxo option]",
        "local" => "local [option] [name[=value] ...]",
        "shift" => "shift [N]",
        "let" => "let expression...",
        "jobs" => "jobs [-prs]",
        "fg" => "fg [%N]",
        "bg" => "bg [%N]",
        "wait" => "wait [pid|%jobspec...]",
        "trap" => "trap [-Plp] [[action] signal ...]",
        "return" => "return [N]",
        "caller" => "caller [expr]",
        "break" => "break [N]",
        "continue" => "continue [N]",
        "declare" => "declare [-aAfFgiIlnrtux] [-p] [name[=value] ...]",
        "typeset" => "typeset [-aAfFgiIlnrtux] [-p] [name[=value] ...]",
        "readonly" => "readonly [-aAf] [name[=value] ...] or readonly -p",
        "history" => "history [--] [N]",
        "context" => "context <list|show|last-failed|summary|search> [options]",
        "pushd" => "pushd [-n] [+N | -N | dir]",
        "popd" => "popd [-n] [+N | -N]",
        "dirs" => "dirs [-clpv] [+N | -N]",
        "getopts" => "getopts optstring name [arg ...]",
        "mapfile" | "readarray" => "mapfile [-d delim] [-n count] [-O origin] [-s count] [-t] [-u fd] [-C callback] [-c quantum] [array]",
        "umask" => "umask [-p] [-S] [mode]",
        "ulimit" => "ulimit [-SHa] [-cdefilmnpqrstuvx [limit]]",
        "times" => "times",
        "kill" => "kill [-s sigspec | -n signum | -sigspec] pid | jobspec ... or kill -l [sigspec]",
        "enable" => "enable [-a] [-nps] [name ...]",
        "complete" => "complete [-W words] [-F func] cmd",
        "compgen" => "compgen [-V array] [-abcdefgjksuv] [-A action] [-o option] [-W words] [-G glob] [-X filter] [-P prefix] [-S suffix] [word]",
        "disown" => "disown [-a] [%N]",
        "shopt" => "shopt [-su] opt...",
        "exec" => "exec [-cl] [-a name] [--] [command [args...]]",
        "hash" => "hash [-lr] [-p pathname] [-dt] [name ...]",
        "z" => "z [query]",
        "bookmark" => "bookmark <add|go|ls|rm> [name]",
        "hook" => "hook <add|remove|list> <precmd|preexec|chpwd> [cmd]",
        "workflow" => "workflow <list|show|render> [name] [parameter=value ...]",
        // Declarative signatures are the detailed usage source for these and
        // future value commands; everything else still has a useful summary.
        _ => return None,
    })
}

fn fallback_detail(name: &str) -> Option<&'static str> {
    Some(match name {
        "source" => "Use source -p lib:shared setup to search only the specified directories for a bare filename. An empty entry searches the current directory. Explicit ./, ../ and absolute paths bypass the search.",
        "compgen" => concat!(
            "Use compgen -V hits -W 'red rose blue' r to store matches in an indexed array ",
            "without printing them. No matches clears the array and returns 1. Word lists ",
            "support quoted and escaped spaces without running shell code.\n\n",
            "Use -o dirnames to try directories if nothing matches, -o plusdirs to append ",
            "directories, or -o default to try filenames if no candidates remain. ",
            "Use compgen -d dir/. to include dir/. and dir/.. alongside hidden directories."
        ),
        "read" => "Use read -Er name for Bash 5.3 scripts reading from a pipe or file. Jsh accepts -E, -e and -i but does not run Readline during read.",
        "cd" => "Use cd - to return to the previous directory in OLDPWD. In Jsh, cd +N and cd -N select a directory from the left or right of the dirs listing, starting at zero.",
        "dirs" | "pushd" | "popd" => "Use dirs -v to see the stack. +0 is the current directory and -0 is the rightmost entry. Type + or - and press Tab to preview the destinations.",
        "exit" => "Without N, exits with the most recent command status.",
        "exec" => concat!(
            "Replace the current process, preserving its PID. Without a command, keep ",
            "redirections in the shell. -c clears the environment, -a sets argv[0], ",
            "-l prefixes argv[0] with '-'.\n\n",
            "A missing command returns 127. A readable script with a missing shebang ",
            "interpreter returns 126 as in Bash 5.3. Without job control, exec ",
            "preserves a background job's temporary INT and QUIT ignores. ",
            "Set JSH_EXEC_COMPAT=5.2 to return 127 for that missing interpreter ",
            "and drop those temporary ignores."
        ),
        "export" => "Use -f to export a function to a Bash child. Use -n to remove the export attribute without deleting the value or definition. With no names, export -p lists exported variables. With names, it still exports them.",
        "readonly" => "Use -f to prevent a function from being redefined or unset. With no names, readonly -p lists readonly variables. With names, it still marks them readonly.",
        "declare" | "typeset" => concat!(
            "Inside a function, use -g for a global variable or -I to inherit a value and ",
            "attributes for a new local. Inheritance excludes the nameref attribute.\n\n",
            "Use -F to list functions, -fr to protect a function, -ft to inherit DEBUG ",
            "and RETURN traps, and -fx to export it to Bash children."
        ),
        "local" => concat!(
            "Use local -I name to copy an outer value and its attributes except nameref. ",
            "Enable this for new locals with shopt -s localvar_inherit. ",
            "A new local shadows an outer name reference.\n\n",
            "Use local -p to list this function's declarations. Use local - to restore set ",
            "options on return. The query local -p - checks for a saved option set."
        ),
        "unset" => concat!(
            "Use unset -n ref to remove the name reference itself. Use unset 'a[@]' to ",
            "clear an indexed array while keeping its declaration. With shopt -s localvar_unset, ",
            "unsetting a caller's local keeps outer values hidden until that caller returns."
        ),
        "open" => concat!(
            "For a complete .json document, even take 1 checks the rest of the file. ",
            "Files ending in .jsonl or .ndjson use strict line parsing and can stop early.\n\n",
            "  open requests.jsonl | where status -ge 500 | math sum ms"
        ),
        "echo" => "Use -n to omit the newline and -e to interpret escapes.",
        "printf" => concat!(
            "Write to stdout or assign with -v NAME. %q quotes a shell word, ",
            "%Q applies precision before quoting, and %n stores the byte count ",
            "for this pass. In UTF-8 locales, %lc and %ls count characters.\n\n",
            "Use %a or %A for hexadecimal floating-point output, and %(FORMAT)T ",
            "for a timestamp. Floating-point formats use the platform's long double.\n\n",
            "  printf '%a\\n' 1.5\n",
            "  TZ=UTC printf '%(%Y-%m-%d)T\\n' 0\n\n",
            "Set JSH_PRINTF_COMPAT=5.2 to keep the older behavior for wide ",
            "characters, quoting, empty numeric arguments and overflow."
        ),
        "unalias" => "Use -a to remove all aliases.",
        "set" => "Use -e to enable errexit; a leading + disables an option.",
        "shift" => "N defaults to 1.",
        "let" => "Each argument is a shell arithmetic expression. The status is 0 when the last one is non-zero. `let NAME = EXPR` (with a bare `=`) binds a typed jsh value instead.",
        "trap" => "An empty action (`trap '' SIGNAL`) ignores the signal. Use trap -p to list reusable commands, trap -P INT to print just the action (Bash 5.3), and trap -l to list signals.",
        "disown" => "Disowned jobs are removed from the table and do not receive shell SIGHUP.",
        "hash" => "Use -p PATH to record a location, -t to print it, -l to list reusable commands, -d to forget one or -r to clear all. Execution still searches PATH.",
        "history" => "Use history 10 to list the ten most recent saved commands with their original numbers. A count of zero prints nothing.",
        "pwd" => "Use -L for the logical path and -P to resolve symbolic links. The last option wins.",
        "getopts" => "Each call stores the next option letter in NAME, its argument in OPTARG and the next index in OPTIND. A leading ':' in OPTSTRING selects silent error reporting.",
        "mapfile" | "readarray" => concat!(
            "Reads into MAPFILE by default. -t strips the delimiter. -d '' reads NUL-terminated records.\n",
            "Use -n COUNT to read at most COUNT records. Zero reads all remaining records.\n\n",
            "  mapfile -t rows < input.txt\n",
            "  printf '%s\\n' \"${rows[@]}\"\n\n",
            "This adds a newline to an unterminated last line. To preserve line endings, use\n\n",
            "  mapfile rows < input.txt\n",
            "  printf '%s' \"${rows[@]}\"\n\n",
            "An empty array still runs the printf format once. Check ${#rows[@]} to skip it."
        ),
        "from-ndjson" => concat!(
            "Use --strict to stop on malformed input. Use -- before a path starting with '-'.\n\n",
            "  from-ndjson --strict requests.jsonl | where status -ge 500 | math sum ms\n",
            "  from-ndjson --strict requests.jsonl | where ms -ge 20 | get ms | math sum\n",
            "  from-ndjson --strict | count"
        ),
        "enable" => "-n disables a builtin so its name runs a function or file instead; -a lists all builtins.",
        "kill" => "Job specs such as %1 signal the job's process group. -l lists signal names.",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn catalog_is_the_sorted_unique_union_of_both_execution_tables() {
        let classic: BTreeSet<&str> = crate::builtins::BUILTIN_NAMES.iter().copied().collect();
        let value: BTreeSet<&str> = crate::value_builtins::VALUE_BUILTINS
            .keys()
            .copied()
            .collect();
        assert_eq!(classic.len(), crate::builtins::BUILTIN_NAMES.len());
        assert_eq!(value.len(), crate::value_builtins::VALUE_BUILTINS.len());

        let expected: BTreeSet<&str> = classic.union(&value).copied().collect();
        let actual: Vec<&str> = all_names().to_vec();

        assert_eq!(actual, expected.iter().copied().collect::<Vec<_>>());
        assert!(actual.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(entries().len(), actual.len());
        assert!(builtin_names().windows(2).all(|pair| pair[0] < pair[1]));

        for name in classic {
            assert!(get(name).is_some_and(|command| command.classic_route));
        }
        for name in value {
            assert_ne!(get(name).unwrap().value_route, ValueRoute::None);
        }
    }

    #[test]
    fn every_public_command_has_help_metadata() {
        for &name in all_names() {
            let summary = summary(name).unwrap();
            assert!(!summary.trim().is_empty(), "{name}");
            assert_ne!(summary, "Run a jsh built-in command.", "{name}");
        }
        for &name in SIGNATURES.keys() {
            assert!(
                contains(name),
                "signature without executable command: {name}"
            );
        }
    }

    #[test]
    fn aliases_and_pipeline_only_routes_are_explicit() {
        assert_eq!(canonical("."), Some("source"));
        assert_eq!(summary("."), summary("source"));
        assert_eq!(canonical("["), Some("test"));

        for name in ["ls", "ps"] {
            let command = get(name).unwrap();
            assert_eq!(command.value_route, ValueRoute::ContextOnly);
            assert!(!command.is_builtin());
            assert!(contains(name));
        }
    }
}
