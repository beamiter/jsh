//! Builtins that share their name with a common system program.
//!
//! Several structured builtins (`sort`, `date`, `split`, `last`, `zip`, ...)
//! and a few classic ones (`sum`, `uniq`, `context`) carry the name of a
//! program most systems install. Taking every invocation of such a name broke
//! ordinary shell use: `printf 'b\na\n' | sort` failed to parse JSON, `date +%Y`
//! was an unknown subcommand, and `uniq -d` silently ignored its flag. Each such
//! name is declared in `SHADOWS` with a predicate that recognises jsh's own
//! forms; every other invocation runs the program found on PATH, unchanged.
//!
//! # The rule
//!
//! A shadowing builtin runs when any of these holds:
//!
//! 1. its stdin carries typed values from an upstream jsh value stage and the
//!    builtin consumes typed input (`from-json | sort`). The system program
//!    would see only the public byte rendering of those values;
//! 2. its arguments use jsh's own syntax, as judged by the entry's predicate
//!    (`date now`, `split row ,`, `sum 1 2 3`);
//! 3. no program of that name is on PATH: the builtin keeps its behavior,
//!    including its errors.
//!
//! Otherwise the shell runs the program like any external command: same argv,
//! environment, redirections, stdin, stdout, stderr and exit status. `command
//! NAME` always selects the program (it is how a user asks for "the system
//! one"); `builtin NAME` always selects the builtin.
//!
//! # Where stdin comes from
//!
//! Rule 1 needs to know what fd 0 carries, and bytes alone cannot tell: a JSON
//! file piped from `cat` is text to the system `sort`. The shell therefore
//! tracks the provenance of fd 0 as an [`InputOrigin`]. A forked pipeline stage
//! records what its upstream stage runs, using words that can be inspected
//! without expansion side effects (`stage_output`). Ordered stdin
//! redirections can override or restore that connection.
//! A stage with unresolved output publishes its type as soon as dispatch and
//! redirections determine it.
//! Provenance describes data piped to the stage's own command: inside a
//! compound stage or a function body (`... | while read l; do last; done`)
//! commands see the shell's ordinary stdin ([`stage_input_origin`]).
//! Two kinds of jsh stage count as text producers. The `to-*` serializers exist
//! to turn values into text. `ls` and `ps` are the external programs outside
//! the in-process value pipeline, and a shadowing builtin downstream of them is
//! judged as if they were, so `ls -l | sort -k5n` stays a text pipeline.
//!
//! The decision is made before anything reads stdin, so the system program
//! inherits fd 0 itself: no input is buffered or replayed, and an unbounded
//! stream keeps streaming.
//!
//! # Routes
//!
//! * A single command and every forked pipeline stage decide after expansion,
//!   with exact arguments and the resolved input origin.
//! * The in-process value pipeline runs builtins only. It is chosen from the
//!   words before expansion ([`value_pipeline_runs_builtins`]); when any stage
//!   would run its system program, the pipeline takes the forked route instead,
//!   where each stage decides again after expansion.
//!
//! # Names left alone
//!
//! Every builtin name was checked against programs commonly installed on Linux
//! and macOS. Those not in `SHADOWS` stay builtins on purpose:
//!
//! * `ls` and `ps` are already pipeline-only routes in the command catalog, so
//!   their bare forms are the programs.
//! * `open` outside macOS: Debian's `open` is an alias of `openvt`, and the
//!   desktop opener there is `xdg-open`.
//! * `get`: a case-insensitive macOS filesystem resolves it to LWP's `GET`, but
//!   jsh's `get` is a core value command and LWP is invoked as `GET`.
//! * `echo`, `printf`, `pwd`, `test`, `[`, `true`, `false`: Bash runs its
//!   builtin as well.
//! * `format`, `stats`, `filter`, `map`, `count`, `where`, ...: no common Unix
//!   program has the name (`where` exists only on Windows).

use crate::environment::ShellState;
use crate::executor::{pipeline_fd, PipelineFd};
use crate::parser::ast::{Command, Redirect, SimpleCommand, Word, WordPart};
use crate::value::Value;
use indexmap::IndexMap;
use std::borrow::Cow;
use std::sync::atomic::{AtomicU8, Ordering};

/// What a command's fd 0 carries, as far as the shell can tell before running it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum InputOrigin {
    /// The shell's own stdin, unchanged: a terminal, `/dev/null`, or the file
    /// or pipe the shell was started with.
    Inherited = 0,
    /// Bytes from an earlier stage of the same pipeline that is not a jsh value
    /// stage (an external program, a classic builtin, a compound command), or
    /// from a stdin redirection on the command itself.
    Text = 1,
    /// Typed values from an upstream jsh value stage. Across a fork, connected
    /// value adapters receive the private payload alongside public stdout.
    Values = 2,
    /// The stage will publish its output type after expanding its arguments.
    Deferred = 3,
}

/// Provenance of this process's fd 0. It is process-wide because fd 0 is: a
/// forked pipeline stage sets it once for its whole lifetime, and the in-shell
/// `lastpipe` stage sets and restores it around its one command.
static STDIN_ORIGIN: AtomicU8 = AtomicU8::new(InputOrigin::Inherited as u8);

pub fn stdin_origin() -> InputOrigin {
    decode_origin(STDIN_ORIGIN.load(Ordering::Relaxed))
}

/// Record what fd 0 now carries. Returns the previous origin so a caller that
/// replaces fd 0 temporarily can restore it.
pub fn set_stdin_origin(origin: InputOrigin) -> InputOrigin {
    decode_origin(STDIN_ORIGIN.swap(origin as u8, Ordering::Relaxed))
}

fn decode_origin(raw: u8) -> InputOrigin {
    match raw {
        1 => InputOrigin::Text,
        2 => InputOrigin::Values,
        3 => InputOrigin::Deferred,
        _ => InputOrigin::Inherited,
    }
}

/// A builtin that shares its name with a system program.
pub struct Shadow {
    pub name: &'static str,
    /// Typed input from a jsh value stage selects the builtin (rule 1).
    typed_input: bool,
    /// Whether the arguments use jsh's own syntax (rule 2). The origin lets a
    /// predicate use where stdin comes from, which `last` needs.
    native_syntax: fn(&[String], InputOrigin) -> bool,
    /// When the builtin runs, completing "This builtin runs when ..." in help;
    /// `None` when it runs only as a fallback for a missing program.
    builtin_when: Option<&'static str>,
}

impl Shadow {
    /// Whether this invocation selects the builtin whatever PATH contains.
    pub fn selects_builtin(&self, args: &[String], origin: InputOrigin) -> bool {
        (self.typed_input && origin == InputOrigin::Values) || (self.native_syntax)(args, origin)
    }

    /// The paragraph `help NAME` appends to the builtin's own documentation.
    pub fn help_note(&self) -> String {
        let name = self.name;
        let when = match self.builtin_when {
            Some(when) => format!("when {when}, or when no `{name}` is on PATH"),
            None => format!("only when no `{name}` is on PATH"),
        };
        format!(
            "Shadows the system `{name}`. This builtin runs {when}; otherwise the \
             program runs with the same arguments and input. `command {name}` \
             always runs the program; `builtin {name}` always runs this builtin."
        )
    }

    /// Machine-readable form of [`Shadow::help_note`] for `help -r`.
    pub fn to_record(&self) -> Value {
        let mut record = IndexMap::new();
        record.insert("program".to_string(), Value::String(self.name.to_string()));
        record.insert(
            "builtin_when".to_string(),
            match self.builtin_when {
                Some(when) => Value::String(when.to_string()),
                None => Value::Null,
            },
        );
        Value::Record(record)
    }
}

/// Every shadowing builtin, with the program it shadows. The module docs list
/// the names considered and deliberately left alone.
static SHADOWS: &[Shadow] = &[
    // coreutils `date`: jsh's forms are subcommands, which GNU and BSD `date`
    // would reject as an invalid date or time to set.
    Shadow {
        name: "date",
        typed_input: true,
        native_syntax: date_syntax,
        builtin_when: Some("the first argument is `now` or `format`, or its input is typed values"),
    },
    // RCS `merge FILE1 FILE2 FILE3` never takes a JSON literal.
    Shadow {
        name: "merge",
        typed_input: true,
        native_syntax: merge_syntax,
        builtin_when: Some(
            "its only argument is a JSON record or table, or its input is typed values",
        ),
    },
    // util-linux/sysvinit/BSD `last` prints login history and never reads
    // stdin, so a row count over piped text can only mean the jsh filter.
    Shadow {
        name: "last",
        typed_input: true,
        native_syntax: last_syntax,
        builtin_when: Some(
            "its input is typed values, or it reads piped or redirected text with at most \
             a row count (`seq 10 | last 3`)",
        ),
    },
    // util-linux and Perl `rename OLD NEW FILE...` have the same shape as
    // jsh's column rename, so only typed input can tell them apart.
    Shadow {
        name: "rename",
        typed_input: true,
        native_syntax: no_native_syntax,
        builtin_when: Some("its input is typed values (`from-json | rename old new`)"),
    },
    // coreutils `sort`: every jsh flag (`-r`) is also a coreutils flag, so
    // only typed input selects the value sort.
    Shadow {
        name: "sort",
        typed_input: true,
        native_syntax: no_native_syntax,
        builtin_when: Some("its input is typed values from a jsh value stage (`from-json | sort`)"),
    },
    // coreutils `split [OPTION]... [FILE [PREFIX]]` would read a file named
    // `row` or `column`.
    Shadow {
        name: "split",
        typed_input: true,
        native_syntax: split_syntax,
        builtin_when: Some("the first argument is `row` or `column`, or its input is typed values"),
    },
    // Info-ZIP `zip` takes an archive name, never a JSON list.
    Shadow {
        name: "zip",
        typed_input: true,
        native_syntax: zip_syntax,
        builtin_when: Some(
            "its only argument is a JSON list (`zip '[1,2]'`), or its input is typed values",
        ),
    },
    // HTTPie's `http [METHOD] URL [ITEM...]`. jsh's lowercase method words are
    // its own syntax; HTTPie's conventional `GET`, a bare URL and every option
    // go to HTTPie. Without the `ai` feature the builtin cannot make requests,
    // so an installed HTTPie always wins.
    Shadow {
        name: "http",
        typed_input: cfg!(feature = "ai"),
        native_syntax: http_syntax,
        builtin_when: if cfg!(feature = "ai") {
            Some(
                "the first argument is `get`, `post`, `put` or `delete`, or its input is \
                 typed values",
            )
        } else {
            None
        },
    },
    // ConTeXt's `context [OPTION]... FILE` (TeX Live, MacTeX).
    Shadow {
        name: "context",
        typed_input: false,
        native_syntax: context_syntax,
        builtin_when: Some(
            "the first argument is `list`, `show`, `last-failed`, `summary`, `search` or `help`",
        ),
    },
    // coreutils `sum [OPTION]... [FILE]...` checksums files or stdin; jsh's
    // `sum` adds its numeric arguments.
    Shadow {
        name: "sum",
        typed_input: false,
        native_syntax: sum_syntax,
        builtin_when: Some("every argument is a number (`sum 1 2 3`)"),
    },
    // coreutils `uniq`: the builtin implements only `-c`, with a different
    // count width, so it is kept as a line-based fallback.
    Shadow {
        name: "uniq",
        typed_input: false,
        native_syntax: no_native_syntax,
        builtin_when: None,
    },
];

/// macOS `open` launches documents, folders and URLs. Elsewhere `open` is not
/// a desktop opener (Debian installs it as an alias of `openvt`), so jsh's
/// file reader keeps the name outright.
#[cfg(target_os = "macos")]
static PLATFORM_SHADOWS: &[Shadow] = &[Shadow {
    name: "open",
    typed_input: false,
    native_syntax: open_syntax,
    builtin_when: Some("it has exactly one operand that is not an option, a directory or a URL"),
}];
#[cfg(not(target_os = "macos"))]
static PLATFORM_SHADOWS: &[Shadow] = &[];

/// Every shadowing builtin known to this build.
pub fn entries() -> impl Iterator<Item = &'static Shadow> {
    SHADOWS.iter().chain(PLATFORM_SHADOWS.iter())
}

pub fn get(name: &str) -> Option<&'static Shadow> {
    entries().find(|shadow| shadow.name == name)
}

/// The program a shadowing builtin yields to, if one is installed. Looked up
/// in the process PATH, the same search `execvp` will perform.
pub fn system_program(name: &str) -> Option<String> {
    get(name)?;
    crate::builtins::find_in_path(name)
}

#[derive(PartialEq, Eq)]
pub(crate) enum CommandRoute {
    Builtin,
    System,
    DependsOnInput,
    DependsOnRedirects,
}

/// Whether a known invocation should run a system program.
pub fn runs_system_program(
    name: &str,
    args: &[String],
    redirects: &[Redirect],
    origin: InputOrigin,
    state: Option<&ShellState>,
) -> bool {
    command_route(name, args, redirects, origin, state) == CommandRoute::System
}

pub(crate) fn command_route(
    name: &str,
    args: &[String],
    redirects: &[Redirect],
    origin: InputOrigin,
    state: Option<&ShellState>,
) -> CommandRoute {
    let Some(shadow) = get(name) else {
        return CommandRoute::Builtin;
    };
    let mut pending = CommandRoute::DependsOnInput;
    let origin = if origin == InputOrigin::Text {
        origin
    } else {
        match pipeline_fd(redirects, 0, state) {
            PipelineFd::Connected => origin,
            PipelineFd::Unresolved
                if matches!(origin, InputOrigin::Values | InputOrigin::Deferred) =>
            {
                pending = CommandRoute::DependsOnRedirects;
                InputOrigin::Deferred
            }
            _ => InputOrigin::Text,
        }
    };
    match origin {
        InputOrigin::Deferred => {
            let builtin_for_text = shadow.selects_builtin(args, InputOrigin::Text);
            let builtin_for_values = shadow.selects_builtin(args, InputOrigin::Values);
            if (builtin_for_text && builtin_for_values) || system_program(name).is_none() {
                CommandRoute::Builtin
            } else if builtin_for_text != builtin_for_values {
                pending
            } else {
                CommandRoute::System
            }
        }
        origin => {
            if shadow.selects_builtin(args, origin) || system_program(name).is_none() {
                CommandRoute::Builtin
            } else {
                CommandRoute::System
            }
        }
    }
}

/// Whether the in-process value pipeline may run every stage of `cmds` as a
/// builtin. Each caller has already checked that every stage is a value-aware
/// simple command; this checks its actual command resolution.
pub fn value_pipeline_runs_builtins(cmds: &[Command], state: &ShellState) -> bool {
    let mut origin = stdin_origin();
    for cmd in cmds {
        if let Command::Simple(simple) = cmd {
            if literal_head(simple).is_some_and(|name| shell_overrides_value_builtin(name, state))
                || stage_runs_system_program(simple, origin, state)
            {
                return false;
            }
        }
        origin = stage_output(cmd, origin, state).origin();
    }
    true
}

/// The origin a forked (or `lastpipe`) stage records for its own fd 0, given
/// what its upstream stage produces.
///
/// Provenance describes data piped to the stage's own command, alias
/// expansion included. A compound command or a function call runs shell code
/// whose commands read fd 0 for their own reasons: in `... | while read l; do
/// last; done` the bare `last` is the login history, not a row filter over the
/// loop's input, so such stages see the shell's ordinary stdin.
pub fn stage_input_origin(cmd: &Command, upstream: InputOrigin, state: &ShellState) -> InputOrigin {
    let runs_shell_code = match cmd {
        Command::Simple(simple) => match crate::executor::resolve_simple_aliases(simple, state) {
            Some(command) => preview_head(&command.words, state)
                .is_some_and(|(name, _, _)| is_shell_function(&name, state)),
            None => true,
        },
        _ => true,
    };
    if runs_shell_code {
        InputOrigin::Inherited
    } else {
        upstream
    }
}

/// A known byte producer cannot publish a typed payload or a stream failure
/// that a row reader would have to check at EOF.
pub(crate) fn stage_writes_only_bytes(cmd: &Command, state: &ShellState) -> bool {
    let Command::Simple(simple) = cmd else {
        return true;
    };
    let Some(simple) = crate::executor::resolve_simple_aliases(simple, state) else {
        return false;
    };
    let Some((name, args, remaining)) = preview_head(&simple.words, state) else {
        return false;
    };
    if is_shell_function(&name, state) || !crate::builtins::is_enabled_builtin(&name, state) {
        return true;
    }
    if !matches!(name.as_ref(), "command" | "builtin") {
        return !crate::builtins::runs_value_adapter(&name);
    }
    if !simple.assignments.is_empty() || !simple.redirects.is_empty() {
        return false;
    }
    let Some(args) = preview_args(args, remaining, state) else {
        return false;
    };
    matches!(
        crate::builtins::predict_value_adapter(&name, &args, state, false),
        crate::builtins::AdapterPrediction::Bytes
    )
}

/// A connected zip or table merge emits one row for each pairing, so an
/// adjacent prefix consumer can lower its demand. Redirecting the paired
/// output still requires the whole result.
fn stage_row_limit(downstream: &[Command], state: &ShellState) -> Option<usize> {
    let (first, rest) = downstream.split_first()?;
    let (mut count, mut follows_pair) = connected_row_limit(first, state)?;
    for cmd in rest {
        if count == 0 || !follows_pair {
            break;
        }
        let Some((next_count, next_follows_pair)) = connected_row_limit(cmd, state) else {
            break;
        };
        count = count.min(next_count);
        follows_pair = next_follows_pair;
    }
    Some(count)
}

fn connected_row_limit(cmd: &Command, state: &ShellState) -> Option<(usize, bool)> {
    let simple = simple_stage_for_demand(cmd, state)?;
    if !keeps_demand_fd(&simple, 0, state) {
        return None;
    }
    let (count, paired) = preview_row_limit(&simple, state)?;
    Some((count, paired && keeps_demand_fd(&simple, 1, state)))
}

/// Anticipate an immediate receiver's private payload capacity without
/// limiting how many rows the producer sends on stdout.
pub(crate) fn stage_payload_row_limit(cmd: &Command, state: &ShellState) -> Option<usize> {
    let simple = simple_stage_for_demand(cmd, state)?;
    preview_row_limit(&simple, state).map(|(count, _)| count)
}

fn preview_row_limit(simple: &SimpleCommand, state: &ShellState) -> Option<(usize, bool)> {
    let (name, args, remaining) = preview_head(&simple.words, state)?;
    if !(crate::value_builtins::accepts_prefix(&name)
        || matches!(name.as_ref(), "builtin" | "command"))
        || is_shell_function(&name, state)
        || !crate::builtins::is_enabled_builtin(&name, state)
    {
        return None;
    }
    let args = preview_args(args, remaining, state)?;
    let (adapter, args) = crate::builtins::resolved_value_adapter(&name, &args, state, false)?;
    let count = crate::value_builtins::input_row_limit(adapter, args)?;
    Some((count, matches!(adapter, "zip" | "merge")))
}

pub(crate) fn stage_prefix_demand(
    producer: &Command,
    downstream: &[Command],
    state: &ShellState,
) -> Option<crate::value_builtins::PrefixDemand> {
    use crate::value_builtins::PrefixDemand;

    let (first, rest) = downstream.split_first()?;
    if let Some(count) = stage_row_limit(downstream, state) {
        return Some(PrefixDemand {
            count,
            transforms: Vec::new(),
        });
    }
    let first_transform = preview_row_transform(first, state)?;
    let producer = simple_stage_for_demand(producer, state)?;
    if !keeps_demand_fd(&producer, 1, state) {
        return None;
    }
    let (name, args, words) = preview_head(&producer.words, state)?;
    if is_shell_function(&name, state) || !crate::builtins::is_enabled_builtin(&name, state) {
        return None;
    }
    let args = preview_args(args, words, state)?;
    let (source, _) = crate::builtins::resolved_value_adapter(&name, &args, state, false)?;
    if !matches!(
        source,
        "range" | "from-json" | "from-ndjson" | "from-csv" | "open" | "lines"
    ) {
        return None;
    }

    let mut transforms = vec![first_transform];
    for (index, cmd) in rest.iter().enumerate() {
        if let Some(count) = stage_row_limit(&rest[index..], state) {
            return Some(PrefixDemand { count, transforms });
        }
        transforms.push(preview_row_transform(cmd, state)?);
    }
    None
}

/// Preserve expansion and validation at the real command. Unpredictable
/// arguments must still see the complete records from the ordinary reader.
pub(crate) fn csv_fields(
    next: &Command,
    state: &ShellState,
) -> Option<crate::value_builtins::CsvFields> {
    use crate::value_builtins::CsvFields;
    let Command::Simple(simple) = next else {
        return None;
    };
    let plan = match literal_head(simple)? {
        "select" => CsvFields::Select,
        "reject" => CsvFields::Reject,
        _ => return None,
    };
    let names = preview_args(Vec::new(), &simple.words[1..], state)?;
    (!names.is_empty()).then(|| plan(names))
}

pub(crate) fn projected_column(
    downstream: &[Command],
    state: &ShellState,
) -> Option<crate::value_builtins::GetColumn> {
    let (filter, get) = match downstream {
        [Command::Simple(first), Command::Simple(second), ..]
            if literal_head(first)? == "where" =>
        {
            (Some(first), second)
        }
        [Command::Simple(first), ..] => (None, first),
        _ => return None,
    };
    if literal_head(get)? != "get" {
        return None;
    }
    let test = match filter {
        Some(filter) => {
            let args = preview_args(Vec::new(), &filter.words[1..], state)?;
            Some(crate::value_builtins::FieldComparison::from_args(
                &args, state,
            )?)
        }
        None => None,
    };
    let args = preview_args(Vec::new(), &get.words[1..], state)?;
    crate::value_builtins::GetColumn::new(&args, test)
}

/// A field predicate can feed a numeric or grouped fold. A following get
/// keeps its own missing-path rules and must not be bypassed here.
pub(crate) fn filtered_reduction(
    downstream: &[Command],
    state: &ShellState,
) -> Option<(
    crate::value_builtins::FieldComparison,
    crate::value_builtins::JsonReduction,
)> {
    let [Command::Simple(filter), next @ Command::Simple(consumer), ..] = downstream else {
        return None;
    };
    if literal_head(filter)? != "where"
        || !matches!(
            literal_head(consumer)?,
            "math" | "count" | "length" | "summarize" | "histogram"
        )
    {
        return None;
    }
    let args = preview_args(Vec::new(), &filter.words[1..], state)?;
    let test = crate::value_builtins::FieldComparison::from_args(&args, state)?;
    Some((test, json_reduction(next, state)?))
}

/// Look through one slice only when both commands are predictable. Dynamic
/// arguments must expand at their normal stage, even when the input is empty.
pub(crate) fn sliced_reduction(
    downstream: &[Command],
    state: &ShellState,
) -> Option<crate::value_builtins::SliceReduction> {
    let [Command::Simple(slice), next, ..] = downstream else {
        return None;
    };
    let name = literal_head(slice)?;
    if !matches!(name, "take" | "first" | "last" | "skip" | "drop") {
        return None;
    }
    let args = preview_args(Vec::new(), &slice.words[1..], state)?;
    slice_consumer(name, &args, next, state)
}

pub(crate) fn slice_consumer(
    name: &str,
    args: &[String],
    next: &Command,
    state: &ShellState,
) -> Option<crate::value_builtins::SliceReduction> {
    let Command::Simple(simple) = next else {
        return None;
    };
    if !matches!(
        literal_head(simple)?,
        "math" | "count" | "length" | "summarize"
    ) {
        return None;
    }
    crate::value_builtins::SliceReduction::new(name, args, json_reduction(next, state)?)
}

/// Only inspect a direct, already resolved builtin consumer. Substitutions
/// and other words that could have side effects must wait for the full parse.
pub(crate) fn json_reduction(
    next: &Command,
    state: &ShellState,
) -> Option<crate::value_builtins::JsonReduction> {
    let Command::Simple(simple) = next else {
        return None;
    };
    let name = literal_head(simple)?;
    if !matches!(
        name,
        "math"
            | "count"
            | "length"
            | "summarize"
            | "histogram"
            | "take"
            | "first"
            | "last"
            | "columns"
            | "values"
    ) {
        return None;
    }
    let args = preview_args(Vec::new(), &simple.words[1..], state)?;
    crate::value_builtins::JsonReduction::new(name, &args)
}

/// A direct single-key sort may only need a column or a bounded window.
/// The real commands still expand their arguments in pipeline order.
pub(crate) fn sort_projection(
    downstream: &[Command],
    state: &ShellState,
) -> Option<crate::value_builtins::SortPlan> {
    let [Command::Simple(sort), rest @ ..] = downstream else {
        return None;
    };
    if literal_head(sort)? != "sort-by" {
        return None;
    }
    let args = preview_args(Vec::new(), &sort.words[1..], state)?;
    if let Some(plan) = sorted_column(&args, rest, state) {
        return Some(plan);
    }
    crate::value_builtins::SortPlan::new(&args, Some(sort_limit(rest, state)?))
}

pub(crate) fn sorted_column(
    args: &[String],
    downstream: &[Command],
    state: &ShellState,
) -> Option<crate::value_builtins::SortPlan> {
    let [Command::Simple(get), rest @ ..] = downstream else {
        return None;
    };
    if literal_head(get)? != "get" {
        return None;
    }
    let get = preview_args(Vec::new(), &get.words[1..], state)?;
    // A sort must finish before the following get. Its sorted column can
    // stay compact for a consumer that handles streams and lists alike.
    // Preserve native collection rendering and all other shape-sensitive uses.
    let stream = match rest.first() {
        Some(Command::Simple(next)) => match literal_head(next) {
            Some(
                "to-ndjson" | "to-json" | "to-csv" | "count" | "length" | "first" | "take" | "last",
            ) => true,
            Some("math") => preview_args(Vec::new(), &next.words[1..], state)
                .is_some_and(|args| crate::value_builtins::math_reduces(&args)),
            _ => false,
        },
        _ => false,
    };
    let plan = crate::value_builtins::SortPlan::column(args, &get, stream)?;
    // A small head or tail can discard keys as well as payloads. For a
    // large window prefer a compact column over retaining entire records.
    if sort_limit(downstream, state).is_some_and(|limit| limit.size() <= 4096) {
        return None;
    }
    Some(plan)
}

/// A sort can retain just the rows that a following slice will inspect.
/// Only used after resolving the in-process builtin pipeline. Previewing a
/// count must never run a substitution, expand a glob, or advance RANDOM.
pub(crate) fn sort_limit(
    downstream: &[Command],
    state: &ShellState,
) -> Option<crate::value_builtins::SortLimit> {
    use crate::parser::ast::PathSeg;
    use crate::value_builtins::{get_arguments, parse_cell_path, row_count, SortLimit};
    let mut skipped = 0usize;
    let mut minimum = 0usize;
    let mut reversed = false;
    let mut indexed = false;
    for cmd in downstream {
        let Command::Simple(simple) = cmd else {
            return None;
        };
        let name = literal_head(simple)?;
        // Filters, fallible conversions and shell code can change which
        // rows a slice observes. Even an unused argument can have effects.
        let args = preview_args(Vec::new(), &simple.words[1..], state)?;
        let (count, tail) = match name {
            "select" | "reject" | "wrap" | "rename" | "move" => continue,
            "enumerate" => {
                indexed = true;
                continue;
            }
            "reverse" if skipped == 0 && !indexed => {
                reversed = !reversed;
                continue;
            }
            "skip" => {
                skipped = skipped.checked_add(row_count(&args)?)?;
                continue;
            }
            "get" => {
                let (path, optional) = get_arguments(&args)?;
                let path = parse_cell_path(path);
                let Some(PathSeg::Index(i)) = path.first() else {
                    // A missing field is an error only for a singleton.
                    // Keep enough rows to distinguish it after every skip.
                    if !optional {
                        minimum = minimum.max(skipped.checked_add(2)?);
                    }
                    continue;
                };
                // A failed nested lookup can suggest a field from any
                // record, including ones outside the selected window.
                if !optional && path.len() > 1 {
                    return None;
                }
                let offset = usize::try_from(i.unsigned_abs()).ok()?;
                (offset.checked_add(usize::from(*i >= 0))?, *i < 0)
            }
            "take" | "first" | "last" => (row_count(&args)?, name == "last"),
            "columns" | "values" if args.is_empty() => (1, false),
            _ => return None,
        };
        // Dropping a prefix would change row numbers and the effect of
        // skip. The slice or indexed get itself still executes normally.
        if tail && (skipped != 0 || indexed) {
            return None;
        }
        let n = skipped.checked_add(count)?.max(minimum);
        return Some(if reversed != tail {
            SortLimit::Last(n)
        } else {
            SortLimit::First(n)
        });
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StreamDemand {
    Prefix,
    Live,
    Drain,
}

/// Borrow fd 0 only through pure transforms, up to a known consumer. A
/// prefix must leave unread input for later shell commands. Full consumers
/// can buffer reads on a pipe, like the eager reader they replace.
pub(crate) fn in_process_stream_demand(
    downstream: &[Command],
    state: &ShellState,
) -> Option<StreamDemand> {
    for cmd in downstream {
        match pure_stage(cmd, state)? {
            Stage::Transform => {}
            Stage::Consume(demand) => return Some(demand),
            Stage::Save => return Some(StreamDemand::Drain),
        }
    }
    // A chain of pure row transforms ending at stdout can publish each
    // row as it arrives. A producer can wait for that row before sending
    // the next one. Unknown stages still short-circuit via pure_stage.
    Some(StreamDemand::Live)
}

enum Stage {
    Transform,
    Consume(StreamDemand),
    Save,
}

/// Classify a stage without performing expansions or running shell bodies.
/// None means the shell must assume it can read stdin or change state.
fn pure_stage(cmd: &Command, state: &ShellState) -> Option<Stage> {
    let Command::Simple(simple) = cmd else {
        return None;
    };
    let name = literal_head(simple)?;
    let words = &simple.words[1..];
    if matches!(name, "where" | "each" | "par-each") {
        if preview_row_transform(cmd, state).is_some() {
            return Some(Stage::Transform);
        }
        let args = preview_args(Vec::new(), words, state)?;
        return crate::value_builtins::bound_closure_stage_is_lazy(name, &args, state)
            .then_some(Stage::Transform);
    }
    if matches!(name, "update" | "insert" | "upsert") {
        if let [field, value] = words {
            if let [WordPart::Closure { body_src, .. }] = value.as_slice() {
                crate::expand::preview_word(field, state)?;
                crate::closure_expr::compile(body_src).ok()??;
                return Some(Stage::Transform);
            }
        }
        let args = preview_args(Vec::new(), words, state)?;
        return crate::value_builtins::bound_closure_stage_is_lazy(name, &args, state)
            .then_some(Stage::Transform);
    }
    let args = preview_args(Vec::new(), words, state)?;
    Some(match name {
        // A broadcast record passes demand through, with no limit of its own.
        "merge" if matches!(args.as_slice(), [other] if json_is(other, serde_json::Value::is_object)) => {
            Stage::Transform
        }
        name if crate::value_builtins::accepts_prefix(name) => {
            crate::value_builtins::input_row_limit(name, &args)?;
            Stage::Consume(StreamDemand::Prefix)
        }
        "get" => match crate::value_builtins::get_index(&args) {
            Some(index) if index < 0 => Stage::Consume(StreamDemand::Drain),
            Some(_) => Stage::Consume(StreamDemand::Prefix),
            None => Stage::Transform,
        },
        "skip" | "enumerate" | "wrap" | "flatten" | "select" | "reject" | "compact" | "default"
        | "chunks" | "window" | "unique" | "drop" | "into" | "rename" | "move" | "lines"
        | "split" | "str" | "fill" | "parse" | "format" | "append" | "prepend" => Stage::Transform,
        "join-by" => Stage::Transform,
        "summarize" if crate::value_builtins::summary_streams(&args) => Stage::Transform,
        "math" if !crate::value_builtins::math_reduces(&args) => Stage::Transform,
        "to-ndjson" => Stage::Consume(StreamDemand::Live),
        "count" | "length" | "math" | "summarize" | "sort" | "sort-by" | "histogram"
        | "group-by" | "last" | "to-json" | "to-csv" => Stage::Consume(StreamDemand::Drain),
        "save" => Stage::Save,
        _ => return None,
    })
}

/// A sole final stdout file redirect can stay in process when the stages
/// cannot run shell code. A FIFO, dynamic expansion, shell override or trap
/// must keep the original concurrent pipeline and descriptor semantics.
pub(crate) fn redirected_value_output<'a>(
    cmds: &'a [Command],
    state: &ShellState,
) -> Option<&'a [Redirect]> {
    use crate::parser::ast::RedirectKind;
    let (Command::Simple(last), upstream) = cmds.split_last()? else {
        return None;
    };
    let [redirect] = last.redirects.as_slice() else {
        return None;
    };
    if !state.traps.is_empty()
        || state.shell_opts.xtrace
        || !last.assignments.is_empty()
        || last.words.len() != 1
        || !matches!(literal_head(last)?, "to-json" | "to-csv" | "to-ndjson")
        || redirect.fd_var.is_some()
        || redirect.fd.unwrap_or(1) != 1
        || !matches!(
            redirect.kind,
            RedirectKind::Output | RedirectKind::Clobber | RedirectKind::Append
        )
    {
        return None;
    }
    for (index, cmd) in upstream.iter().enumerate() {
        let Command::Simple(simple) = cmd else {
            return None;
        };
        if !simple.redirects.is_empty() || !simple.assignments.is_empty() {
            return None;
        }
        let name = literal_head(simple)?;
        if index == 0 {
            if !matches!(
                name,
                "range" | "open" | "from-json" | "from-ndjson" | "from-csv" | "lines"
            ) {
                return None;
            }
            preview_args(Vec::new(), &simple.words[1..], state)?;
        } else if matches!(pure_stage(cmd, state)?, Stage::Save) {
            return None;
        }
    }
    let fields = crate::expand::preview_word(&redirect.target, state)?;
    let [path] = fields.as_slice() else {
        return None;
    };
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() || path == "/dev/null" => Some(&last.redirects),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(&last.redirects),
        _ => None,
    }
}

fn simple_stage_for_demand<'a>(
    cmd: &'a Command,
    state: &ShellState,
) -> Option<Cow<'a, SimpleCommand>> {
    let Command::Simple(simple) = cmd else {
        return None;
    };
    if !state.traps.is_empty() || state.shell_opts.xtrace {
        return None;
    }
    let simple = crate::executor::resolve_simple_aliases(simple, state)?;
    simple.assignments.is_empty().then_some(simple)
}

fn keeps_demand_fd(simple: &SimpleCommand, fd: std::os::fd::RawFd, state: &ShellState) -> bool {
    simple.redirects.iter().all(|redirect| {
        redirect.fd_var.is_none()
            && !redirect
                .here_doc
                .as_ref()
                .is_some_and(|doc| doc.expand_vars)
            && crate::expand::preview_word(&redirect.target, state)
                .is_some_and(|fields| fields.len() == 1)
    }) && crate::executor::keeps_pipeline_fd(&simple.redirects, fd, Some(state))
}

fn preview_row_transform(
    cmd: &Command,
    state: &ShellState,
) -> Option<crate::value_builtins::RowTransform> {
    use crate::value_builtins::RowTransform;

    let simple = simple_stage_for_demand(cmd, state)?;
    if !simple.redirects.is_empty() {
        return None;
    }
    let (name, mut args, words) = preview_head(&simple.words, state)?;
    if !matches!(
        name.as_ref(),
        "where" | "each" | "par-each" | "builtin" | "command"
    ) || is_shell_function(&name, state)
        || !crate::builtins::is_enabled_builtin(&name, state)
    {
        return None;
    }
    let mut closure = None;
    for word in words {
        if let [WordPart::Closure { params, body_src }] = word.as_slice() {
            if closure.is_some() {
                return None;
            }
            // Resolve wrappers without registering the closure in shell state.
            closure = Some((args.len(), params, body_src));
            args.push(UNEXPANDED.to_owned());
        } else {
            args.extend(crate::expand::preview_word(word, state)?);
        }
    }
    let (adapter, operands) = crate::builtins::resolved_value_adapter(&name, &args, state, false)?;
    let Some((index, params, body)) = closure else {
        return match adapter {
            "where" => RowTransform::field_comparison(operands, state),
            _ => None,
        };
    };
    let index = index.checked_sub(args.len() - operands.len())?;
    match adapter {
        "where" if index == 0 && operands.len() == 1 => {
            RowTransform::closure(adapter, params, body, false)
        }
        "par-each" => {
            let options = crate::value_builtins::parallel_options(operands).ok()?;
            (options.closure == index).then_some(())?;
            RowTransform::closure(adapter, params, body, options.keep_empty)
        }
        "each"
            if operands.iter().enumerate().all(|(i, operand)| {
                i == index || matches!(operand.as_str(), "-k" | "--keep-empty")
            }) =>
        {
            RowTransform::closure(adapter, params, body, operands.len() > 1)
        }
        _ => None,
    }
}

fn preview_args(mut args: Vec<String>, words: &[Word], state: &ShellState) -> Option<Vec<String>> {
    for word in words {
        args.extend(crate::expand::preview_word(word, state)?);
    }
    Some(args)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StageOutput {
    Bytes,
    Unresolved,
    Adapter(InputOrigin),
}

impl StageOutput {
    pub(crate) fn origin(self) -> InputOrigin {
        match self {
            Self::Bytes => InputOrigin::Text,
            Self::Unresolved => InputOrigin::Deferred,
            Self::Adapter(origin) => origin,
        }
    }
}

/// Predict the output of a stage before expansion. Only a proven value adapter
/// can be marked incomplete before the command actually runs.
///
/// `to-*` serializers and raw `open` preserve the adapter's failure tracking
/// and produce bytes. `save` also uses the adapter and emits no values.
pub(crate) fn stage_output(cmd: &Command, origin: InputOrigin, state: &ShellState) -> StageOutput {
    use crate::builtins::AdapterPrediction;

    let Command::Simple(simple) = cmd else {
        return StageOutput::Bytes;
    };
    let Some(simple) = crate::executor::resolve_simple_aliases(simple, state) else {
        return StageOutput::Bytes;
    };
    let Some((name, mut args, arguments)) = preview_head(&simple.words, state) else {
        return if !simple.words.is_empty()
            && pipeline_fd(&simple.redirects, 1, None) != PipelineFd::Replaced
        {
            StageOutput::Unresolved
        } else {
            StageOutput::Bytes
        };
    };
    if is_shell_function(&name, state) || !crate::builtins::is_enabled_builtin(&name, state) {
        return StageOutput::Bytes;
    }
    let redirect_state = (!simple.redirects.is_empty()
        && arguments
            .iter()
            .all(|word| crate::expand::preview_word(word, state).is_some()))
    .then_some(state);
    let output = pipeline_fd(&simple.redirects, 1, redirect_state);
    if output == PipelineFd::Replaced {
        return StageOutput::Bytes;
    }
    let adapter_output = |name, args| {
        let origin = adapter_output_origin(name, args);
        if output == PipelineFd::Connected {
            StageOutput::Adapter(origin)
        } else if origin == InputOrigin::Text {
            StageOutput::Bytes
        } else {
            StageOutput::Unresolved
        }
    };
    if !matches!(name.as_ref(), "builtin" | "command" | "open") && get(&name).is_none() {
        return if crate::builtins::runs_value_adapter(&name) {
            adapter_output(name.as_ref(), &[])
        } else {
            StageOutput::Bytes
        };
    }
    args.extend(static_args(arguments, state));
    if cfg!(target_os = "macos") && name == "open" && args.iter().any(|arg| arg == UNEXPANDED) {
        return StageOutput::Unresolved;
    }
    match command_route(&name, &args, &simple.redirects, origin, redirect_state) {
        CommandRoute::System => return StageOutput::Bytes,
        CommandRoute::DependsOnInput | CommandRoute::DependsOnRedirects => {
            return StageOutput::Unresolved
        }
        CommandRoute::Builtin => {}
    }
    // `command` looks up a shadowed program after redirections and temporary
    // assignments take effect. Other adapter names do not depend on PATH.
    let path_may_change = !simple.assignments.is_empty()
        || !simple.redirects.is_empty()
        || args.iter().any(|arg| arg == UNEXPANDED);
    match crate::builtins::predict_value_adapter(&name, &args, state, path_may_change) {
        AdapterPrediction::Bytes => StageOutput::Bytes,
        AdapterPrediction::Unresolved => StageOutput::Unresolved,
        AdapterPrediction::Value(adapter, args) => adapter_output(adapter, args),
    }
}

pub(crate) fn adapter_output_origin(name: &str, args: &[String]) -> InputOrigin {
    if name == "open" {
        if args.iter().any(|arg| arg == UNEXPANDED) {
            return InputOrigin::Deferred;
        }
        if let Some((path, raw)) = crate::value_builtins::open_operand(args) {
            if raw || crate::value_builtins::detect_format(path) == "raw" {
                return InputOrigin::Text;
            }
        }
    }
    if name == "save" || name.starts_with("to-") {
        return InputOrigin::Text;
    }
    InputOrigin::Values
}

fn is_shell_function(name: &str, state: &ShellState) -> bool {
    state.functions.contains_key(name) || state.user_typed_fns.contains_key(name)
}

fn shell_overrides_value_builtin(name: &str, state: &ShellState) -> bool {
    is_shell_function(name, state)
        || state.aliases.contains_key(name)
        // Context-only ls and ps participate in the in-process route even
        // though dispatch of an individual command treats them as external.
        || (crate::value_builtins::is_value_aware(name)
            && !crate::builtins::is_enabled_builtin(name, state))
}

/// Before expansion: whether this stage runs a shadowing builtin's program.
fn stage_runs_system_program(
    simple: &SimpleCommand,
    origin: InputOrigin,
    state: &ShellState,
) -> bool {
    let Some(name) = literal_head(simple) else {
        return false;
    };
    if get(name).is_none() {
        return false;
    }
    let args = static_args(&simple.words[1..], state);
    command_route(name, &args, &simple.redirects, origin, None) != CommandRoute::Builtin
}

/// The command word, when it is a bare literal. Like the value pipeline's own
/// gate, anything that needs expansion to name the command is not judged.
fn literal_head(simple: &SimpleCommand) -> Option<&str> {
    match simple.words.first()?.as_slice() {
        [WordPart::Literal(name)] => Some(name.as_str()),
        _ => None,
    }
}

/// Stands in for an argument that still needs expansion. A real argument can
/// never contain NUL (argv entries are C strings), so this matches no jsh
/// syntax: every predicate treats a word it cannot see yet as not being jsh's
/// own form. Such a stage takes the forked route, which decides again after
/// expansion, so a wrong guess costs a fork rather than correctness.
pub(crate) const UNEXPANDED: &str = "\0";

/// Arguments determined by quoting, stored values, and IFS without evaluating
/// substitutions or expanding filenames. Unknown words use [`UNEXPANDED`].
fn static_args(words: &[Word], state: &ShellState) -> Vec<String> {
    words
        .iter()
        .flat_map(|word| {
            crate::expand::preview_word(word, state).unwrap_or_else(|| vec![UNEXPANDED.to_string()])
        })
        .collect()
}

fn preview_head<'a>(
    mut words: &'a [Word],
    state: &ShellState,
) -> Option<(Cow<'a, str>, Vec<String>, &'a [Word])> {
    while let Some((word, rest)) = words.split_first() {
        if let [WordPart::Literal(name)] = word.as_slice() {
            if !name.is_empty() && (!state.shell_opts.extglob || !name.contains('(')) {
                return Some((Cow::Borrowed(name), Vec::new(), rest));
            }
        }
        let mut fields = crate::expand::preview_word(word, state)?.into_iter();
        if let Some(name) = fields.next() {
            return Some((Cow::Owned(name), fields.collect(), rest));
        }
        words = rest;
    }
    None
}

// ---------------------------------------------------------------------------
// Native-syntax predicates
// ---------------------------------------------------------------------------

fn no_native_syntax(_args: &[String], _origin: InputOrigin) -> bool {
    false
}

fn first_arg(args: &[String]) -> Option<&str> {
    args.first().map(String::as_str)
}

fn date_syntax(args: &[String], _origin: InputOrigin) -> bool {
    matches!(first_arg(args), Some("now" | "format"))
}

fn split_syntax(args: &[String], _origin: InputOrigin) -> bool {
    matches!(first_arg(args), Some("row" | "column"))
}

fn last_syntax(args: &[String], origin: InputOrigin) -> bool {
    // Only text this pipeline or a redirection feeds in: the shell's own stdin
    // may be a terminal or `/dev/null` under cron, where `last` means logins.
    origin == InputOrigin::Text
        && match args {
            [] => true,
            [count] => !count.is_empty() && count.bytes().all(|b| b.is_ascii_digit()),
            _ => false,
        }
}

fn zip_syntax(args: &[String], _origin: InputOrigin) -> bool {
    crate::value_builtins::input_row_limit("zip", args).is_some()
}

fn merge_syntax(args: &[String], _origin: InputOrigin) -> bool {
    matches!(args, [other] if json_is(other, |value| value.is_object() || value.is_array()))
}

/// Only text that starts like a JSON container is parsed, so an ordinary
/// argument such as a long file name is rejected without building a value.
fn json_is(text: &str, accept: fn(&serde_json::Value) -> bool) -> bool {
    matches!(text.trim_start().as_bytes().first(), Some(b'[' | b'{'))
        && serde_json::from_str::<serde_json::Value>(text).is_ok_and(|value| accept(&value))
}

fn sum_syntax(args: &[String], _origin: InputOrigin) -> bool {
    // Decimal notation only: `inf`, `nan` and `infinity` parse as floats but
    // are just as plausibly file names for the coreutils checksum.
    !args.is_empty()
        && args.iter().all(|arg| {
            arg.bytes().any(|b| b.is_ascii_digit())
                && arg
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E'))
                && arg.parse::<f64>().is_ok()
        })
}

fn context_syntax(args: &[String], _origin: InputOrigin) -> bool {
    matches!(
        first_arg(args),
        Some("list" | "show" | "last-failed" | "summary" | "search" | "help" | "-h" | "--help")
    )
}

fn http_syntax(args: &[String], _origin: InputOrigin) -> bool {
    cfg!(feature = "ai") && matches!(first_arg(args), Some("get" | "post" | "put" | "delete"))
}

/// The one form jsh's `open` serves: a single operand naming something other
/// than a directory or URL. A word not yet expanded counts as a file, which
/// keeps `open "$file" | where ...` on the in-process route.
#[cfg(any(target_os = "macos", test))]
fn open_syntax(args: &[String], _origin: InputOrigin) -> bool {
    match args {
        [raw, _] | [raw, _, _] if raw == "--raw" => {
            crate::value_builtins::open_operand(args).is_some()
        }
        [operand] => {
            !operand.starts_with('-')
                && !std::path::Path::new(operand).is_dir()
                && !has_url_scheme(operand)
        }
        _ => false,
    }
}

#[cfg(any(target_os = "macos", test))]
fn has_url_scheme(text: &str) -> bool {
    text.split_once("://").is_some_and(|(scheme, _)| {
        scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|arg| arg.to_string()).collect()
    }

    fn selects(name: &str, list: &[&str], origin: InputOrigin) -> bool {
        get(name).unwrap().selects_builtin(&args(list), origin)
    }

    #[test]
    fn every_shadow_is_a_dispatchable_builtin_with_help() {
        for shadow in entries() {
            assert!(
                crate::command_catalog::is_builtin(shadow.name),
                "{}",
                shadow.name
            );
            let note = shadow.help_note();
            assert!(
                note.contains(&format!("`command {}`", shadow.name)),
                "{note}"
            );
            if shadow.typed_input {
                assert!(
                    crate::value_builtins::VALUE_BUILTINS.contains_key(shadow.name),
                    "{} cannot receive typed input",
                    shadow.name
                );
            }
        }
        assert!(get("ls").is_none() && get("where").is_none() && get("cd").is_none());
    }

    #[test]
    fn typed_input_selects_value_builtins_only() {
        for name in ["sort", "date", "split", "last", "zip", "rename", "merge"] {
            assert!(selects(name, &["-n", "x"], InputOrigin::Values), "{name}");
            assert!(!selects(name, &["-n", "x"], InputOrigin::Text), "{name}");
            assert!(
                !selects(name, &["-n", "x"], InputOrigin::Inherited),
                "{name}"
            );
        }
        for name in ["sum", "uniq", "context"] {
            assert!(!selects(name, &["-x"], InputOrigin::Values), "{name}");
        }
        assert_eq!(
            selects("http", &["GET", "u"], InputOrigin::Values),
            cfg!(feature = "ai")
        );
    }

    #[test]
    fn native_syntax_recognises_only_jsh_forms() {
        use InputOrigin::*;
        assert!(selects("date", &["now"], Inherited));
        assert!(selects("date", &["format", "%Y"], Inherited));
        assert!(!selects("date", &[], Inherited));
        assert!(!selects("date", &["+%Y"], Inherited));
        assert!(!selects("date", &["-u", "now"], Inherited));

        assert!(selects("split", &["row", ","], Text));
        assert!(selects("split", &["column", ",", "a"], Inherited));
        assert!(!selects("split", &["-l", "1", "f"], Text));

        assert!(selects("zip", &["[10,20]"], Text));
        assert!(!selects("zip", &["{\"a\":1}"], Text));
        assert!(!selects("zip", &["[1]", "extra"], Text));
        assert!(!selects("zip", &["-r", "out.zip", "dir"], Inherited));

        assert!(selects("merge", &["{\"b\":1}"], Inherited));
        assert!(selects("merge", &["[{\"b\":1}]"], Inherited));
        assert!(!selects("merge", &["mine", "base", "theirs"], Inherited));

        assert!(selects("sum", &["1", "2.5", "-3", "1e3"], Inherited));
        assert!(!selects("sum", &[], Text));
        assert!(!selects("sum", &["file"], Inherited));
        assert!(!selects("sum", &["1", "file"], Inherited));
        assert!(!selects("sum", &["inf"], Inherited));
        assert!(!selects("sum", &["-r"], Inherited));

        assert!(selects("context", &["last-failed"], Inherited));
        assert!(selects("context", &["search", "failed builds"], Inherited));
        assert!(!selects("context", &[], Inherited));
        assert!(!selects("context", &["paper.tex"], Inherited));

        assert!(!selects("sort", &[], Text));
        assert!(!selects("rename", &["a", "b"], Text));
        assert!(!selects("uniq", &["-c"], Text));
    }

    #[test]
    fn last_counts_rows_only_for_text_this_pipeline_feeds_in() {
        use InputOrigin::*;
        assert!(selects("last", &[], Text));
        assert!(selects("last", &["3"], Text));
        assert!(!selects("last", &["-n", "1"], Text));
        assert!(!selects("last", &["root"], Text));
        // The shell's own stdin is often a terminal or /dev/null; bare `last`
        // there is the login history.
        assert!(!selects("last", &[], Inherited));
        assert!(!selects("last", &["3"], Inherited));
    }

    #[test]
    fn http_methods_are_native_only_with_a_client() {
        assert_eq!(
            selects("http", &["get", "http://x"], InputOrigin::Inherited),
            cfg!(feature = "ai")
        );
        assert!(!selects("http", &["GET", "x"], InputOrigin::Inherited));
        assert!(!selects("http", &["example.org"], InputOrigin::Inherited));
        assert_eq!(
            get("http").unwrap().builtin_when.is_some(),
            cfg!(feature = "ai")
        );
    }

    #[test]
    fn open_serves_one_file_operand() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("data.json");
        std::fs::write(&file, "[]").unwrap();
        let open = |list: &[&str]| open_syntax(&args(list), InputOrigin::Inherited);
        assert!(open(&[file.to_str().unwrap()]));
        assert!(open(&["missing.json"]));
        assert!(open(&[UNEXPANDED]));
        assert!(!open(&[temp.path().to_str().unwrap()]));
        assert!(!open(&["https://example.org"]));
        assert!(!open(&["-a", "Safari"]));
        assert!(!open(&[]));
        assert!(!open(&["a.json", "b.json"]));
        assert!(has_url_scheme("x-man-page://ls"));
        assert!(!has_url_scheme("dir/://x"));
    }

    #[test]
    fn unexpanded_words_never_look_like_jsh_syntax() {
        let mut state = ShellState::new(false);
        state.set_var("sub", "now");
        let words =
            crate::parser::parse("date \"$unset_x\" 'x' \"lit\" $sub \"$(echo now)\" ${sub:-y}")
                .unwrap();
        let Command::Simple(simple) = &words[0].list.first.commands[0] else {
            panic!("simple command");
        };
        assert_eq!(
            static_args(&simple.words[1..], &state),
            args(&[UNEXPANDED, "x", "lit", "now", UNEXPANDED, UNEXPANDED])
        );
        for shadow in entries().filter(|shadow| shadow.name != "open") {
            assert!(
                !(shadow.native_syntax)(&args(&[UNEXPANDED]), InputOrigin::Text),
                "{}",
                shadow.name
            );
        }
    }

    #[test]
    fn predicts_pipeline_stdin_after_ordered_redirections() {
        let parsed = crate::parser::parse(
            r#"sort < f; sort 0<&3; sort <<< x; sort 2>&1;
               sort 3<&0 < f 0<&"$(printf 3)"; sort 3<&"$(printf 0)" < /dev/null"#,
        )
        .unwrap();
        let state = ShellState::new(false);
        let connections: Vec<PipelineFd> = parsed
            .iter()
            .map(|complete| match &complete.list.first.commands[0] {
                Command::Simple(simple) => pipeline_fd(&simple.redirects, 0, Some(&state)),
                _ => unreachable!(),
            })
            .collect();
        use PipelineFd::*;
        assert_eq!(
            connections,
            [Replaced, Replaced, Replaced, Connected, Unresolved, Replaced]
        );
    }

    fn stages(source: &str) -> Vec<Command> {
        crate::parser::parse(source).unwrap()[0]
            .list
            .first
            .commands
            .clone()
    }

    #[test]
    fn sort_windows_look_through_position_preserving_stages_only() {
        use crate::value_builtins::SortLimit::{First, Last};
        let state = ShellState::new(false);
        for (query, expected) in [
            (
                "select a b | rename b n | skip 2 | enumerate | take 5",
                Some(First(7)),
            ),
            ("reject a | wrap row | last 4", Some(Last(4))),
            ("reverse | skip 2 | select b | first", Some(Last(3))),
            ("reverse | last 2", Some(First(2))),
            ("reverse | reverse | take 1", Some(First(1))),
            ("get value | take 0", Some(First(2))),
            ("get value | first", Some(First(2))),
            ("get -i value | first", Some(First(1))),
            ("get value | last", Some(Last(2))),
            ("skip 7 | get value | first", Some(First(9))),
            ("get value | get other | reverse | take 1", Some(Last(2))),
            ("get 2", Some(First(3))),
            ("get -2", Some(Last(2))),
            ("reverse | get -2", Some(First(2))),
            ("get --optional 0.value", Some(First(1))),
            ("get 0.value", None),
            ("get -1.value", None),
            ("enumerate | get -1", None),
            ("skip 1 | get -2", None),
            ("get $(echo field) | take 1", None),
            ("enumerate | last 1", None),
            ("enumerate | reverse | take 1", None),
            ("skip 2 | reverse | take 10", None),
            ("where x -gt 0 | take 10", None),
            ("select $(echo name) | take 1", None),
            ("join-by a b.csv | take 2", None),
        ] {
            assert_eq!(sort_limit(&stages(query), &state), expected, "{query}");
        }
    }

    #[test]
    fn in_process_prefix_proves_only_pure_bound_closures() {
        let mut state = ShellState::new(false);
        for (name, body) in [("pure", "$n > 0"), ("effectful", "printf '%s' \"$n\"")] {
            state.let_vars.insert(
                name.to_owned(),
                Value::Closure(std::sync::Arc::new(crate::value::ClosureData {
                    params: vec!["n".to_owned()],
                    body_src: body.to_owned(),
                    captured: Default::default(),
                })),
            );
        }
        for (transform, expected) in [
            ("where pure", true),
            ("where pure == operand", true),
            ("each -k pure ignored --keep-empty", true),
            ("where effectful", false),
            ("each --keep-empty effectful pure -k", false),
            ("each -k pure $(printf ignored)", false),
        ] {
            let commands = stages(&format!("from-ndjson | {transform} | take 1"));
            assert_eq!(
                in_process_stream_demand(&commands[1..], &state) == Some(StreamDemand::Prefix),
                expected,
                "{transform}"
            );
            assert!(
                stage_prefix_demand(&commands[0], &commands[1..], &state).is_none(),
                "{transform}"
            );
        }
    }

    #[test]
    fn only_value_builtins_running_as_builtins_hand_on_values() {
        use InputOrigin::*;
        let mut state = ShellState::new(false);
        let output = |source: &str, origin: InputOrigin, state: &ShellState| {
            stage_output(&stages(source)[0], origin, state).origin()
        };
        assert_eq!(output("from-json", Inherited, &state), Values);
        assert_eq!(output("where a -gt 1", Text, &state), Values);
        assert_eq!(output("where a > 1", Text, &state), Text);
        assert_eq!(output("to-json", Values, &state), Text);
        assert_eq!(output("ls", Inherited, &state), Text);
        assert_eq!(output("cat", Values, &state), Text);
        assert_eq!(output("{ from-json; }", Inherited, &state), Text);
        assert_eq!(output("\"$cmd\"", Values, &state), Deferred);
        // A shadowing builtin hands on values exactly when it runs as one.
        assert_eq!(output("sort", Values, &state), Values);
        let sort_without_values = if system_program("sort").is_some() {
            Text
        } else {
            Values
        };
        assert_eq!(output("sort", Text, &state), sort_without_values);
        assert_eq!(output("date now", Inherited, &state), Values);
        // A function or alias runs instead of the builtin of the same name.
        state.aliases.insert("from-json".into(), "cat".into());
        assert_eq!(output("from-json", Inherited, &state), Text);
    }

    #[test]
    fn provenance_reaches_only_the_stage_command_itself() {
        use InputOrigin::*;
        let mut state = ShellState::new(false);
        state.aliases.insert("rsort".into(), "sort -r".into());
        state.functions.insert(
            "wrapped".into(),
            match stages("f() { sort; }").remove(0) {
                Command::FunctionDef { body, .. } => *body,
                _ => unreachable!("function definition"),
            },
        );
        let input = |source: &str| stage_input_origin(&stages(source)[0], Values, &state);
        assert_eq!(input("sort -r"), Values);
        assert_eq!(input("rsort"), Values);
        assert_eq!(input("X=1 sort 2>/dev/null"), Values);
        assert_eq!(input("{ sort; }"), Inherited);
        assert_eq!(input("while read l; do last; done"), Inherited);
        assert_eq!(input("wrapped"), Inherited);
    }

    #[test]
    fn in_process_route_requires_every_stage_to_run_a_builtin() {
        // Assumes this test process's fd 0 provenance is the default; no unit
        // test changes it.
        let mut state = ShellState::new(false);
        state.set_var("sub", "now");
        let in_process = |source: &str| value_pipeline_runs_builtins(&stages(source), &state);
        assert!(in_process("from-json | sort | last 2"));
        assert!(in_process("date now | split row -"));
        assert!(in_process("date $sub | str length"));
        assert!(in_process("range 1..3 | to-json | last 2"));
        assert!(in_process("ls | get name | sort"));
        if system_program("sort").is_some() {
            assert!(!in_process("sort | from-json"));
            assert!(!in_process("ls | sort"));
            assert!(!in_process("range 1..3 | to-json | sort"));
        }
        if system_program("date").is_some() {
            assert!(!in_process("date +%s | into int"));
            assert!(!in_process("date \"$(echo now)\" | into int"));
        }
    }
}
