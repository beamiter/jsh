/// Phase 14b — command signatures.
///
/// Each value-aware builtin can declare a `Signature` describing its
/// expected pipeline input type, output type, and positional parameters.
/// Signatures power `help <cmd>` and `help -r <cmd>` (record form).
/// In-process value pipelines also use them to validate argument arity.
///
/// New entries: add a static `PARAMS_*` slice and an entry at the bottom
/// of `SIGNATURES`. Cheap to extend.
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use std::collections::HashMap;

use crate::value::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Type {
    Any,
    Null,
    Bool,
    Int,
    Float,
    Number,
    String,
    List,
    Record,
    Table,
    Binary,
    Closure,
    Stream,
    Path,
    Union(&'static [Type]),
}

impl Type {
    pub fn name(self) -> &'static str {
        match self {
            Type::Any => "any",
            Type::Null => "nothing",
            Type::Bool => "bool",
            Type::Int => "int",
            Type::Float => "float",
            Type::Number => "number",
            Type::String => "string",
            Type::List => "list",
            Type::Record => "record",
            Type::Table => "table",
            Type::Binary => "binary",
            Type::Closure => "closure",
            Type::Stream => "stream",
            Type::Path => "path",
            Type::Union(_) => "union",
        }
    }

    pub fn render(self) -> String {
        match self {
            Type::Union(parts) => parts
                .iter()
                .map(|t| t.name())
                .collect::<Vec<_>>()
                .join(" | "),
            other => other.name().to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Param {
    pub name: &'static str,
    pub kind: Type,
    pub optional: bool,
    pub rest: bool,
}

const fn p(name: &'static str, kind: Type) -> Param {
    Param {
        name,
        kind,
        optional: false,
        rest: false,
    }
}
const fn p_opt(name: &'static str, kind: Type) -> Param {
    Param {
        name,
        kind,
        optional: true,
        rest: false,
    }
}
const fn p_rest(name: &'static str, kind: Type) -> Param {
    Param {
        name,
        kind,
        optional: false,
        rest: true,
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Signature {
    pub name: &'static str,
    pub input: Type,
    pub output: Type,
    pub params: &'static [Param],
    pub desc: &'static str,
}

fn is_flag(arg: &str) -> bool {
    matches!(arg.as_bytes(), [b'-', second, ..] if !second.is_ascii_digit())
}

/// Both static and user-defined signatures defer to command-specific parsing
/// as soon as any flag appears. A lone dash and negative numbers are positional.
fn validate_arity<'a>(
    command: &str,
    args: &[String],
    mut params: impl ExactSizeIterator<Item = (&'a str, bool, bool)> + Clone,
) -> Result<(), String> {
    if args.iter().any(|arg| is_flag(arg)) {
        return Ok(());
    }

    let required = params
        .clone()
        .take_while(|&(_, optional, rest)| !optional && !rest)
        .count();
    if args.len() < required {
        let names: Vec<_> = params.take(required).map(|(name, _, _)| name).collect();
        return Err(format!(
            "{command}: missing required arg `{}` (expected {required}: {})",
            names[args.len()],
            names.join(", "),
        ));
    }
    let max = params.len();
    if args.len() > max && !params.any(|(_, _, rest)| rest) {
        return Err(format!(
            "{command}: too many args (expected at most {max}, got {})",
            args.len()
        ));
    }
    Ok(())
}

fn param_tag(optional: bool, rest: bool) -> &'static str {
    if rest {
        "..."
    } else if optional {
        "?"
    } else {
        ""
    }
}

fn param_record(name: &str, kind: Type, optional: bool, rest: bool) -> Value {
    let mut record = IndexMap::new();
    record.insert("name".to_string(), Value::String(name.to_owned()));
    record.insert("type".to_string(), Value::String(kind.render()));
    record.insert("optional".to_string(), Value::Bool(optional));
    record.insert("rest".to_string(), Value::Bool(rest));
    Value::Record(record)
}

impl Signature {
    /// Render the signature as a Record so it can flow through pipelines.
    pub fn to_record(&self) -> Value {
        let mut m = IndexMap::new();
        m.insert("name".to_string(), Value::String(self.name.to_string()));
        m.insert("input".to_string(), Value::String(self.input.render()));
        m.insert("output".to_string(), Value::String(self.output.render()));
        m.insert("desc".to_string(), Value::String(self.desc.to_string()));
        let params: Vec<Value> = self
            .params
            .iter()
            .map(|p| param_record(p.name, p.kind, p.optional, p.rest))
            .collect();
        m.insert("params".to_string(), Value::List(params));
        Value::Record(m)
    }

    /// Validate the arity of a positional argument list against this signature.
    ///
    /// Returns Err(message) if the user gave fewer args than there are
    /// required positionals, or supplied too many when there's no rest.
    /// The check is intentionally arity-only — type inspection happens
    /// inside each builtin where the runtime value is available.
    ///
    /// For the default check, args that start with `-` are treated as flags.
    pub fn validate_args(&self, args: &[String]) -> Result<(), String> {
        // `where` has two positional forms. Operators such as `-gt` are
        // part of the field comparison, so do not treat them as flags.
        if self.name == "where" {
            return match args {
                [_] | [_, _, _] => Ok(()),
                _ => Err(format!(
                    "where: expected a predicate or <field> <op> <value> (got {} args)",
                    args.len()
                )),
            };
        }

        validate_arity(
            self.name,
            args,
            self.params.iter().map(|p| (p.name, p.optional, p.rest)),
        )
    }

    pub fn render_help(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "{} :: {} -> {}\n",
            self.name,
            self.input.render(),
            self.output.render(),
        ));
        out.push_str(&format!("  {}\n", self.desc));
        if !self.params.is_empty() {
            out.push_str("\nParameters:\n");
            for p in self.params {
                let tag = param_tag(p.optional, p.rest);
                out.push_str(&format!("  {}{} : {}\n", tag, p.name, p.kind.render()));
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Static parameter slices
// ---------------------------------------------------------------------------

const CLOSURE_OR_STR: &[Type] = &[Type::Closure, Type::String];

const PARAMS_WHERE: &[Param] = &[
    p("predicate_or_field", Type::Union(CLOSURE_OR_STR)),
    p_opt("op", Type::String),
    p_opt("value", Type::Any),
];
const PARAMS_EACH: &[Param] = &[p("closure", Type::Closure)];
const PARAMS_REDUCE: &[Param] = &[p_opt("init", Type::Any), p("closure", Type::Closure)];
const PARAMS_PREDICATE: &[Param] = &[p("closure", Type::Closure)];
const PARAMS_FIRST: &[Param] = &[p_opt("n", Type::Int)];
const PARAMS_DROPN: &[Param] = &[p_opt("n", Type::Int)];
const PARAMS_GET: &[Param] = &[p_rest("path", Type::String)];
const PARAMS_SELECT: &[Param] = &[p_rest("cols", Type::String)];
const PARAMS_SORT_BY: &[Param] = &[p_rest("fields", Type::String)];
const PARAMS_GROUP_BY: &[Param] = &[p("field", Type::String)];
const PARAMS_RENAME: &[Param] = &[p_rest("pairs", Type::String)];
const PARAMS_SPLIT: &[Param] = &[p("sep_or_sub", Type::String), p_rest("args", Type::Any)];
const PARAMS_PARSE: &[Param] = &[p("template", Type::String)];
const PARAMS_STR: &[Param] = &[p("op", Type::String), p_rest("args", Type::Any)];
const PARAMS_FORMAT: &[Param] = &[p("template", Type::String)];
const PARAMS_MATH: &[Param] = &[p("op", Type::String), p_rest("cols", Type::String)];
const PARAMS_RANGE: &[Param] = &[p("spec", Type::String)];
const PARAMS_DO: &[Param] = &[p("closure", Type::Closure), p_rest("args", Type::Any)];
const PARAMS_TRY: &[Param] = &[
    p("closure", Type::Closure),
    p_opt("catch", Type::Any),
    p_opt("handler", Type::Closure),
];
const PARAMS_ERROR: &[Param] = &[p("subcmd", Type::String), p_opt("msg", Type::String)];
const PARAMS_HELP: &[Param] = &[p_opt("cmd", Type::String)];

// Phase 15a — additional parameter slices
const PARAMS_PATH_STR: &[Param] = &[p_opt("path", Type::String)];
const PARAMS_REQ_PATH: &[Param] = &[p("path", Type::String)];
const PARAMS_FIELD_VAL: &[Param] = &[p("field", Type::String), p("value", Type::Any)];
const PARAMS_NAME: &[Param] = &[p("name", Type::String)];
const PARAMS_INTO: &[Param] = &[p("type", Type::String), p_rest("cols", Type::String)];
const PARAMS_ZIP: &[Param] = &[p("other", Type::List)];
const PARAMS_MOVE: &[Param] = &[p_rest("args", Type::String)];
const PARAMS_MERGE: &[Param] = &[p("other", Type::Record)];
const PARAMS_SUBOP: &[Param] = &[p("op", Type::String), p_rest("args", Type::Any)];
const PARAMS_VALUE: &[Param] = &[p("value", Type::Any), p_rest("cols", Type::String)];
const PARAMS_N: &[Param] = &[p("n", Type::Int)];
const PARAMS_SPLIT_BY: &[Param] = &[p("by", Type::Union(CLOSURE_OR_STR))];
const PARAMS_SCHEME: &[Param] = &[p("scheme", Type::String)];
const PARAMS_ITEMS: &[Param] = &[p_rest("items", Type::Any)];
const PARAMS_CHAR: &[Param] = &[p("name", Type::String)];
const PARAMS_DEF: &[Param] = &[p("name", Type::String), p_rest("definition", Type::Any)];

// ---------------------------------------------------------------------------
// Signature registry
// ---------------------------------------------------------------------------

// These non-shadowing builtins are the entire vocabulary of a one-shot
// numeric query. Keep their signatures together so the CLI can validate
// a short pipeline without visiting the general dispatch tables.
const QUERY_SIGS: &[Signature] = &[
    Signature {
        name: "from-ndjson",
        input: Type::Stream,
        output: Type::Stream,
        params: PARAMS_PATH_STR,
        desc: "Stream JSON lines from a file or stdin. --strict reports a malformed line instead of skipping it.",
    },
    Signature {
        name: "from-json",
        input: Type::Stream,
        output: Type::Any,
        params: PARAMS_PATH_STR,
        desc: "Parse JSON or NDJSON from a file or stdin. --stream reads a top-level array one element at a time.",
    },
    Signature {
        name: "from-csv",
        input: Type::Stream,
        output: Type::Table,
        params: PARAMS_PATH_STR,
        desc: "Parse CSV from a file or stdin. Stream quoted, multiline records into filters, slices and aggregates.",
    },
    Signature {
        name: "where",
        input: Type::List,
        output: Type::List,
        params: PARAMS_WHERE,
        desc: "Filter rows by closure or `<field> <op> <value>`.",
    },
    Signature {
        name: "math",
        input: Type::List,
        output: Type::Number,
        params: PARAMS_MATH,
        desc: "Reduce with sum, avg, min, max, median, p0..p100, product, variance or stddev. Percentiles use nearest rank. Map with abs, ceil, floor, round, sqrt, log, log2 or log10.",
    },
    Signature {
        name: "count",
        input: Type::List,
        output: Type::Int,
        params: &[],
        desc: "Count items in a list (alias for `length`).",
    },
    Signature {
        name: "length",
        input: Type::Any,
        output: Type::Int,
        params: &[],
        desc: "Item count for list/table; char count for string.",
    },
];

const SIGS: &[Signature] = &[
    // structural transforms
    Signature {
        name: "to-json",
        input: Type::Any,
        output: Type::Stream,
        params: &[],
        desc: "Serialize values to pretty JSON bytes.",
    },
    Signature {
        name: "to-ndjson",
        input: Type::Any,
        output: Type::Stream,
        params: &[],
        desc: "Write one compact JSON value per line. A final in-process stage streams to pipes and terminals and stages regular files.",
    },
    Signature {
        name: "from-yaml",
        input: Type::Stream,
        output: Type::Any,
        params: PARAMS_PATH_STR,
        desc: "Parse YAML from a file or stdin into typed values.",
    },
    Signature {
        name: "to-yaml",
        input: Type::Any,
        output: Type::Stream,
        params: &[],
        desc: "Serialize values to YAML bytes.",
    },
    Signature {
        name: "from-toml",
        input: Type::Stream,
        output: Type::Record,
        params: PARAMS_PATH_STR,
        desc: "Parse TOML from a file or stdin into a record.",
    },
    Signature {
        name: "to-toml",
        input: Type::Record,
        output: Type::Stream,
        params: &[],
        desc: "Serialize a record to TOML bytes.",
    },
    Signature {
        name: "to-csv",
        input: Type::Table,
        output: Type::Stream,
        params: &[],
        desc: "Serialize a table to CSV bytes.",
    },
    Signature {
        name: "to-table",
        input: Type::Any,
        output: Type::Stream,
        params: &[],
        desc: "Render values as an aligned table.",
    },
    // filtering / iteration
    Signature {
        name: "each",
        input: Type::List,
        output: Type::List,
        params: PARAMS_EACH,
        desc: "Map each item through a closure. -k keeps Null results.",
    },
    Signature {
        name: "par-each",
        input: Type::List,
        output: Type::List,
        params: PARAMS_EACH,
        desc: "Map in order with bounded parallel batches (-t N, -k keeps null). Shell bodies run sequentially.",
    },
    Signature {
        name: "reduce",
        input: Type::List,
        output: Type::Any,
        params: PARAMS_REDUCE,
        desc: "Fold the list with an initial value and a 2-arg closure.",
    },
    Signature {
        name: "any",
        input: Type::List,
        output: Type::Bool,
        params: PARAMS_PREDICATE,
        desc: "True if any item satisfies the closure.",
    },
    Signature {
        name: "all",
        input: Type::List,
        output: Type::Bool,
        params: PARAMS_PREDICATE,
        desc: "True if every item satisfies the closure.",
    },
    Signature {
        name: "first",
        input: Type::List,
        output: Type::Any,
        params: PARAMS_FIRST,
        desc: "First N items (default 1).",
    },
    Signature {
        name: "last",
        input: Type::List,
        output: Type::Any,
        params: PARAMS_FIRST,
        desc: "Last N items (default 1).",
    },
    Signature {
        name: "reverse",
        input: Type::List,
        output: Type::List,
        params: &[],
        desc: "Reverse the order of pipeline values.",
    },
    Signature {
        name: "take",
        input: Type::List,
        output: Type::List,
        params: PARAMS_FIRST,
        desc: "Take the first N items (default 1).",
    },
    Signature {
        name: "skip",
        input: Type::List,
        output: Type::List,
        params: PARAMS_FIRST,
        desc: "Skip the first N items (default 1).",
    },
    Signature {
        name: "drop",
        input: Type::List,
        output: Type::List,
        params: PARAMS_DROPN,
        desc: "Drop the last N items (default 1).",
    },
    // records / tables
    Signature {
        name: "get",
        input: Type::Any,
        output: Type::Any,
        params: PARAMS_GET,
        desc: "Project a field path. -i returns Null on miss.",
    },
    Signature {
        name: "select",
        input: Type::Table,
        output: Type::Table,
        params: PARAMS_SELECT,
        desc: "Keep only the listed columns.",
    },
    Signature {
        name: "reject",
        input: Type::Table,
        output: Type::Table,
        params: PARAMS_SELECT,
        desc: "Drop the listed columns.",
    },
    Signature {
        name: "sort-by",
        input: Type::Table,
        output: Type::Table,
        params: PARAMS_SORT_BY,
        desc: "Sort rows by the listed fields in order. Use -r or --reverse for descending order and -- before literal field names that look like options.",
    },
    Signature {
        name: "join-by",
        input: Type::Table,
        output: Type::Table,
        params: &[p("field", Type::String), p("file", Type::Path), p_rest("options", Type::String)],
        desc: "Match typed keys against a CSV, JSON or NDJSON file. Use join-by FIELD FILE [--right-key FIELD] [--left|--semi|--anti] [--prefix TEXT]. Default inner join emits all matches. Null keys never match.",
    },
    Signature {
        name: "group-by",
        input: Type::Table,
        output: Type::Record,
        params: PARAMS_GROUP_BY,
        desc: "Group rows into a record keyed by field value.",
    },
    Signature {
        name: "rename",
        input: Type::Table,
        output: Type::Table,
        params: PARAMS_RENAME,
        desc: "Rename columns: rename old new [old2 new2 ...].",
    },
    // text
    Signature {
        name: "lines",
        input: Type::Stream,
        output: Type::List,
        params: PARAMS_PATH_STR,
        desc: "Split input on LF, keeping blank lines. Stream a regular file with lines FILE or read pipeline input with lines -.",
    },
    Signature {
        name: "split",
        input: Type::String,
        output: Type::List,
        params: PARAMS_SPLIT,
        desc: "Split a string on a separator.",
    },
    Signature {
        name: "parse",
        input: Type::String,
        output: Type::Table,
        params: PARAMS_PARSE,
        desc: "Parse each line with a template like `{a} {b}`.",
    },
    Signature {
        name: "str",
        input: Type::String,
        output: Type::String,
        params: PARAMS_STR,
        desc: "Transform text with trim, upcase, downcase, reverse, length, contains, starts-with, ends-with, index-of, split, replace, pad-left, pad-right, or distance. Length counts Unicode scalars by default. Use --bytes, --graphemes or --width for other units.",
    },
    Signature {
        name: "format",
        input: Type::Any,
        output: Type::String,
        params: PARAMS_FORMAT,
        desc: "Format a string template `{field}` against records.",
    },
    // numeric
    Signature {
        name: "summarize",
        input: Type::Table,
        output: Type::Table,
        params: &[p_rest("aggregates", Type::String)],
        desc: "Summarize in one pass. Repeat --by FIELD to group, then count or count-nonnull/count-distinct/first/last/sum/avg/min/max/median/p0..p100/product/variance/stddev FIELD. Field counts skip missing and null values. Distinct counts preserve types. Nearest-rank percentiles and median share numeric samples per field and group. First and last preserve input order and use null for missing fields. Defaults to count. With --runs, summarize consecutive equal keys separately. Try summarize --by service count avg ms p95 ms.",
    },
    Signature {
        name: "range",
        input: Type::Null,
        output: Type::List,
        params: PARAMS_RANGE,
        desc: "Generate an integer range with `range start..end` (inclusive) or `range 'start..<end'` (exclusive).",
    },
    // control flow
    Signature {
        name: "do",
        input: Type::Any,
        output: Type::Any,
        params: PARAMS_DO,
        desc: "Run a closure with the pipeline input as its argument.",
    },
    Signature {
        name: "try",
        input: Type::Any,
        output: Type::Any,
        params: PARAMS_TRY,
        desc: "Run a closure; on error optionally invoke catch.",
    },
    Signature {
        name: "error",
        input: Type::Any,
        output: Type::Any,
        params: PARAMS_ERROR,
        desc: "error make <msg> — raise a structured error.",
    },
    Signature {
        name: "def",
        input: Type::Null,
        output: Type::Null,
        params: PARAMS_DEF,
        desc: "Define a typed shell function from parameters and a closure.",
    },
    // reflection
    Signature {
        name: "describe",
        input: Type::Any,
        output: Type::String,
        params: &[],
        desc: "Report the runtime type of the pipeline input.",
    },
    Signature {
        name: "columns",
        input: Type::Record,
        output: Type::List,
        params: &[],
        desc: "List the keys of a record.",
    },
    Signature {
        name: "values",
        input: Type::Record,
        output: Type::List,
        params: &[],
        desc: "List the values of a record.",
    },
    Signature {
        name: "is-empty",
        input: Type::Any,
        output: Type::Bool,
        params: &[],
        desc: "True when the input is empty/Null.",
    },
    Signature {
        name: "help",
        input: Type::Any,
        output: Type::Any,
        params: PARAMS_HELP,
        desc: "Show help for a command, or list known commands; -r/--record emits structured help.",
    },
    // Phase 15a — full coverage of remaining value builtins
    Signature {
        name: "from-xml",
        input: Type::Stream,
        output: Type::Any,
        params: PARAMS_PATH_STR,
        desc: "Parse XML from a file or stdin into a record.",
    },
    Signature {
        name: "to-xml",
        input: Type::Any,
        output: Type::Stream,
        params: &[],
        desc: "Serialize a record to XML bytes.",
    },
    Signature {
        name: "ls",
        input: Type::Any,
        output: Type::Table,
        params: PARAMS_PATH_STR,
        desc: "List directory entries as a structured table.",
    },
    Signature {
        name: "ps",
        input: Type::Any,
        output: Type::Table,
        params: &[],
        desc: "List processes as a structured table.",
    },
    Signature {
        name: "open",
        input: Type::Any,
        output: Type::Any,
        params: PARAMS_REQ_PATH,
        desc: "Decode by extension, including strict .jsonl and .ndjson. Use --raw for bytes.",
    },
    Signature {
        name: "save",
        input: Type::Any,
        output: Type::Null,
        params: PARAMS_REQ_PATH,
        desc: "Write pipeline data by extension (including .csv and .jsonl). Use --append to add data.",
    },
    Signature {
        name: "update",
        input: Type::Any,
        output: Type::Any,
        params: PARAMS_FIELD_VAL,
        desc: "Update a field on each record (closure or literal).",
    },
    Signature {
        name: "insert",
        input: Type::Any,
        output: Type::Any,
        params: PARAMS_FIELD_VAL,
        desc: "Insert a new field on each record.",
    },
    Signature {
        name: "upsert",
        input: Type::Any,
        output: Type::Any,
        params: PARAMS_FIELD_VAL,
        desc: "Insert or replace a field on each record.",
    },
    Signature {
        name: "wrap",
        input: Type::Any,
        output: Type::Record,
        params: PARAMS_NAME,
        desc: "Wrap each value in a record with the given key.",
    },
    Signature {
        name: "flatten",
        input: Type::List,
        output: Type::List,
        params: &[],
        desc: "Flatten one level of nested lists.",
    },
    Signature {
        name: "into",
        input: Type::Any,
        output: Type::Any,
        params: PARAMS_INTO,
        desc: "Coerce input into the named type (int/string/...).",
    },
    Signature {
        name: "enumerate",
        input: Type::List,
        output: Type::Table,
        params: &[],
        desc: "Pair each item with its 0-based index.",
    },
    Signature {
        name: "zip",
        input: Type::List,
        output: Type::List,
        params: PARAMS_ZIP,
        desc: "Pair each item with the corresponding item of `other`.",
    },
    Signature {
        name: "move",
        input: Type::Table,
        output: Type::Table,
        params: PARAMS_MOVE,
        desc: "Reorder columns: move <col> --before/--after <pivot>.",
    },
    Signature {
        name: "merge",
        input: Type::Record,
        output: Type::Record,
        params: PARAMS_MERGE,
        desc: "Merge another record into the input record.",
    },
    Signature {
        name: "compact",
        input: Type::List,
        output: Type::List,
        params: PARAMS_SELECT,
        desc: "Drop Null items and records with Null/missing selected columns.",
    },
    Signature {
        name: "path",
        input: Type::Any,
        output: Type::Any,
        params: PARAMS_SUBOP,
        desc: "Path subcommand: join/dirname/basename/exists/...",
    },
    Signature {
        name: "date",
        input: Type::Any,
        output: Type::Any,
        params: PARAMS_SUBOP,
        desc: "Date subcommand: now/format/to-record/...",
    },
    Signature {
        name: "default",
        input: Type::Any,
        output: Type::Any,
        params: PARAMS_VALUE,
        desc: "Replace Null/missing with the given value.",
    },
    Signature {
        name: "transpose",
        input: Type::Table,
        output: Type::Table,
        params: &[p_rest("labels", Type::String)],
        desc: "Swap rows and columns. Labels replace column, row0, row1, ... in order.",
    },
    Signature {
        name: "shuffle",
        input: Type::List,
        output: Type::List,
        params: &[],
        desc: "Randomly reorder the list.",
    },
    Signature {
        name: "sort",
        input: Type::List,
        output: Type::List,
        params: &[],
        desc: "Sort a list of scalars.",
    },
    Signature {
        name: "unique",
        input: Type::List,
        output: Type::List,
        params: &[p_opt("field", Type::String)],
        desc: "Deduplicate rows or field values. -c also tallies counts.",
    },
    Signature {
        name: "chunks",
        input: Type::List,
        output: Type::List,
        params: PARAMS_N,
        desc: "Split a list into chunks of size N.",
    },
    Signature {
        name: "window",
        input: Type::List,
        output: Type::List,
        params: PARAMS_N,
        desc: "Sliding window of size N over the list.",
    },
    Signature {
        name: "split-by",
        input: Type::List,
        output: Type::Record,
        params: PARAMS_SPLIT_BY,
        desc: "Partition a list by a key closure or field.",
    },
    Signature {
        name: "encode",
        input: Type::Any,
        output: Type::String,
        params: PARAMS_SCHEME,
        desc: "Encode bytes/string with base64 or hex.",
    },
    Signature {
        name: "decode",
        input: Type::String,
        output: Type::Any,
        params: PARAMS_SCHEME,
        desc: "Decode a string with base64 or hex.",
    },
    Signature {
        name: "url",
        input: Type::Any,
        output: Type::Any,
        params: PARAMS_SUBOP,
        desc: "URL subcommand: parse/join/encode/decode.",
    },
    Signature {
        name: "prepend",
        input: Type::List,
        output: Type::List,
        params: PARAMS_ITEMS,
        desc: "Prepend items to the front of a list.",
    },
    Signature {
        name: "append",
        input: Type::List,
        output: Type::List,
        params: PARAMS_ITEMS,
        desc: "Append items to the end of a list.",
    },
    Signature {
        name: "headers",
        input: Type::Table,
        output: Type::Table,
        params: &[],
        desc: "Promote the first row to column headers.",
    },
    Signature {
        name: "histogram",
        input: Type::List,
        output: Type::Table,
        params: PARAMS_PATH_STR,
        desc: "Count occurrences (or by a field name).",
    },
    Signature {
        name: "char",
        input: Type::Any,
        output: Type::String,
        params: PARAMS_CHAR,
        desc: "Look up a named character (nl/tab/sp/...).",
    },
    Signature {
        name: "ansi",
        input: Type::Any,
        output: Type::String,
        params: PARAMS_CHAR,
        desc: "Look up a named ANSI escape (red/reset/...).",
    },
    Signature {
        name: "fill",
        input: Type::Any,
        output: Type::String,
        params: &[],
        desc: "Pad rows with -w WIDTH, -c CHAR and -a left|right|center. --display-width counts terminal columns.",
    },
    // Phase 16a — module import
    Signature {
        name: "use",
        input: Type::Null,
        output: Type::Null,
        params: PARAMS_USE,
        desc: "Import `def`s from a file: use PATH [name ...].",
    },
    // Phase 16c — http client
    Signature {
        name: "http",
        input: Type::Any,
        output: Type::Record,
        params: PARAMS_HTTP,
        desc: "HTTP client: http get|post|put|delete URL [-H K:V] [-d body] [--json].",
    },
];

const PARAMS_USE: &[Param] = &[p("path", Type::String), p_rest("names", Type::String)];
const PARAMS_HTTP: &[Param] = &[
    p("method", Type::String),
    p("url", Type::String),
    p_rest("opts", Type::String),
];

// ---------------------------------------------------------------------------
// Phase 15c — runtime signatures for user-defined functions (`def`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Hash)]
pub struct RuntimeParam {
    pub name: String,
    pub kind: Type,
    pub optional: bool,
    pub rest: bool,
}

#[derive(Debug, Clone)]
pub struct RuntimeSignature {
    pub name: String,
    pub params: Vec<RuntimeParam>,
    pub desc: String,
}

impl RuntimeSignature {
    /// Render user-defined help with the same machine-readable schema used by
    /// both standalone and structured-pipeline help routes.
    pub fn to_record(&self) -> Value {
        let mut record = IndexMap::new();
        record.insert("name".to_string(), Value::String(self.name.clone()));
        record.insert("desc".to_string(), Value::String(self.desc.clone()));
        record.insert("user_defined".to_string(), Value::Bool(true));
        let params = self
            .params
            .iter()
            .map(|p| param_record(&p.name, p.kind, p.optional, p.rest))
            .collect();
        record.insert("params".to_string(), Value::List(params));
        Value::Record(record)
    }

    /// Mirror Signature::validate_args for runtime sigs. Same flag/positional
    /// heuristic as static signatures.
    pub fn validate_args(&self, args: &[String]) -> Result<(), String> {
        validate_arity(
            &self.name,
            args,
            self.params
                .iter()
                .map(|p| (p.name.as_str(), p.optional, p.rest)),
        )
    }

    /// Render help in the same shape as Signature::render_help.
    pub fn render_help(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("{} :: user-defined\n", self.name));
        if !self.desc.is_empty() {
            out.push_str(&format!("  {}\n", self.desc));
        }
        if !self.params.is_empty() {
            out.push_str("\nParameters:\n");
            for p in &self.params {
                let tag = param_tag(p.optional, p.rest);
                out.push_str(&format!("  {}{} : {}\n", tag, p.name, p.kind.render()));
            }
        }
        out
    }
}

/// Parse a single `def`-style param token, e.g. `a`, `a:int`, `a?:int`,
/// `cols...:string`. Returns None on malformed input.
pub fn parse_def_param(tok: &str) -> Option<RuntimeParam> {
    let (head, kind_str) = match tok.split_once(':') {
        Some((h, t)) => (h, Some(t)),
        None => (tok, None),
    };
    let (name, optional, rest) = if let Some(stripped) = head.strip_suffix("...") {
        (stripped.to_string(), false, true)
    } else if let Some(stripped) = head.strip_suffix('?') {
        (stripped.to_string(), true, false)
    } else {
        (head.to_string(), false, false)
    };
    if name.is_empty() {
        return None;
    }
    let kind = match kind_str.map(|s| s.trim()) {
        None | Some("any") => Type::Any,
        Some("int") => Type::Int,
        Some("float") => Type::Float,
        Some("number") => Type::Number,
        Some("string") => Type::String,
        Some("bool") => Type::Bool,
        Some("list") => Type::List,
        Some("record") => Type::Record,
        Some("table") => Type::Table,
        Some("closure") => Type::Closure,
        Some("path") => Type::Path,
        Some("null") | Some("nothing") => Type::Null,
        Some(_) => return None,
    };
    Some(RuntimeParam {
        name,
        kind,
        optional,
        rest,
    })
}

/// Light runtime type check for `def` arg coercion. Returns Err with a
/// human-readable message if the value clearly doesn't fit. `Any` always
/// passes. Number accepts int or float. Strict types reject mismatches.
pub fn check_value_type(v: &Value, kind: Type, param_name: &str) -> Result<(), String> {
    use Value as V;
    let ok = match kind {
        Type::Any => true,
        Type::Null => matches!(v, V::Null),
        Type::Bool => matches!(v, V::Bool(_)),
        Type::Int => matches!(v, V::Int(_)),
        Type::Float => matches!(v, V::Float(_) | V::Int(_)),
        Type::Number => matches!(v, V::Int(_) | V::Float(_)),
        Type::String => matches!(v, V::String(_)),
        Type::List => matches!(v, V::List(_)),
        Type::Record => matches!(v, V::Record(_)),
        Type::Table => matches!(v, V::List(_)), // table is list-of-records
        Type::Closure => matches!(v, V::Closure(_)),
        Type::Stream | Type::Path | Type::Binary => true, // not strictly checkable
        Type::Union(parts) => parts
            .iter()
            .any(|p| check_value_type(v, *p, param_name).is_ok()),
    };
    if ok {
        Ok(())
    } else {
        let got = match v {
            V::Null => "null",
            V::Bool(_) => "bool",
            V::Int(_) => "int",
            V::Float(_) => "float",
            V::String(_) => "string",
            V::List(_) => "list",
            V::Record(_) => "record",
            V::Closure(_) => "closure",
            V::Binary(_) => "binary",
        };
        Err(format!(
            "`{}`: expected {}, got {}",
            param_name,
            kind.render(),
            got
        ))
    }
}

pub(crate) fn standalone_signature(name: &str) -> Option<&'static Signature> {
    QUERY_SIGS.iter().find(|sig| sig.name == name)
}

pub static SIGNATURES: Lazy<HashMap<&'static str, &'static Signature>> =
    Lazy::new(|| QUERY_SIGS.iter().chain(SIGS).map(|s| (s.name, s)).collect());

// ---------------------------------------------------------------------------
// Phase 16d — signature hints
// ---------------------------------------------------------------------------

/// Find the offset of the command segment that contains `cursor`.
/// Returns (segment_start, segment_end) where segment is delimited by
/// `|`, `;`, or newline. Cursor at exactly a delimiter is treated as being
/// in the segment that ENDS at that delimiter.
fn segment_around(buffer: &str, cursor: usize) -> (usize, usize) {
    let bytes = buffer.as_bytes();
    let cursor = cursor.min(bytes.len());
    let start = memchr::memrchr3(b'|', b';', b'\n', &bytes[..cursor]).map_or(0, |i| i + 1);
    let end =
        memchr::memchr3(b'|', b';', b'\n', &bytes[cursor..]).map_or(bytes.len(), |i| cursor + i);
    (start, end)
}

/// Render a one-line signature hint for the command segment containing `cursor`.
/// Returns None if no known command starts the segment.
///
/// Looks up `state.user_signatures` first (so user-defined `def`s shadow
/// builtins for the hint), then SIGNATURES.
pub fn hint_for(
    buffer: &str,
    cursor: usize,
    user_sigs: &std::collections::HashMap<String, RuntimeSignature>,
) -> Option<String> {
    let (start, end) = segment_around(buffer, cursor);
    let segment = buffer[start..end].trim_start();
    let cmd_name = segment.split_whitespace().next()?;
    if cursor <= end - segment.len() {
        return None;
    }

    // Most commands have no signature. Only scan the arguments after finding
    // one, and leave the token at the caret active until the next whitespace.
    let active = || {
        let complete = if cursor > end {
            segment
        } else {
            buffer[start..buffer.ceil_char_boundary(cursor)]
                .rsplit_once(char::is_whitespace)
                .map_or("", |(head, _)| head)
        };
        complete
            .split_whitespace()
            .skip(1)
            .filter(|arg| !is_flag(arg))
            .count()
    };
    if let Some(sig) = user_sigs.get(cmd_name) {
        render_hint(
            cmd_name,
            &sig.desc,
            sig.params
                .iter()
                .map(|p| (p.name.as_str(), p.kind, p.optional, p.rest)),
            active(),
        )
    } else {
        let sig = SIGNATURES.get(cmd_name)?;
        render_hint(
            cmd_name,
            sig.desc,
            sig.params
                .iter()
                .map(|p| (p.name, p.kind, p.optional, p.rest)),
            active(),
        )
    }
}

fn render_hint<'a>(
    cmd: &str,
    desc: &str,
    params: impl ExactSizeIterator<Item = (&'a str, Type, bool, bool)>,
    active: usize,
) -> Option<String> {
    let has_params = params.len() != 0;
    if !has_params && desc.is_empty() {
        return None;
    }

    let mut line = format!("\x1b[2m{cmd} ");
    for (i, (name, kind, optional, rest)) in params.enumerate() {
        if i > 0 {
            line.push(' ');
        }
        let highlight = i == active || (rest && i < active);
        if highlight {
            line.push_str("\x1b[1;36m");
        }
        line.push_str(param_tag(optional, rest));
        line.push_str(name);
        line.push(':');
        line.push_str(&kind.render());
        if highlight {
            line.push_str("\x1b[0;2m");
        }
    }
    if !desc.is_empty() {
        if has_params {
            line.push_str("  ");
        }
        line.push_str("— ");
        line.push_str(desc);
    }
    line.push_str("\x1b[0m");
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standalone_signatures_match_the_registry() {
        for signature in QUERY_SIGS {
            let name = signature.name;
            assert!(crate::value_builtins::is_value_aware_in_pipeline(name));
            assert!(crate::shadowing::get(name).is_none());
            assert!(!SIGS.iter().any(|s| s.name == name));
            let actual = standalone_signature(name).unwrap();
            assert_eq!(actual.render_help(), SIGNATURES[name].render_help());
        }
        for signature in SIGS {
            assert!(standalone_signature(signature.name).is_none());
        }
        assert!(standalone_signature("not a pipeline stage").is_none());
    }

    #[test]
    fn signature_has_input_output() {
        let s = SIGNATURES.get("where").expect("where signature exists");
        assert_eq!(s.input, Type::List);
        assert_eq!(s.output, Type::List);
        assert_eq!(s.params.len(), 3);
    }

    #[test]
    fn render_help_includes_name_and_desc() {
        let s = SIGNATURES.get("from-json").unwrap();
        let h = s.render_help();
        assert!(h.contains("from-json"));
        assert!(h.contains("Parse JSON"));
    }

    #[test]
    fn to_record_yields_record() {
        let s = SIGNATURES.get("each").unwrap();
        let v = s.to_record();
        match v {
            Value::Record(m) => {
                assert_eq!(
                    m.get("name").and_then(|v| match v {
                        Value::String(s) => Some(s.as_str()),
                        _ => None,
                    }),
                    Some("each"),
                );
            }
            _ => panic!("expected Record"),
        }
    }

    #[test]
    fn coverage_spot_check() {
        // The registry should cover at least the core commands.
        for n in &[
            "from-json",
            "to-json",
            "where",
            "each",
            "select",
            "math",
            "try",
            "error",
            "help",
        ] {
            assert!(SIGNATURES.contains_key(*n), "missing signature: {}", n);
        }
    }

    #[test]
    fn hint_for_known_builtin_renders_name_and_params() {
        let empty: std::collections::HashMap<String, RuntimeSignature> = Default::default();
        let h = hint_for("each ", 5, &empty).expect("each is a known signature");
        assert!(h.contains("each"), "got: {}", h);
        assert!(h.contains("closure"), "got: {}", h);
    }

    #[test]
    fn hint_for_unknown_command_returns_none() {
        let empty: std::collections::HashMap<String, RuntimeSignature> = Default::default();
        assert!(hint_for("xyznotacommand foo", 17, &empty).is_none());
    }

    #[test]
    fn hint_for_picks_segment_after_pipe() {
        let empty: std::collections::HashMap<String, RuntimeSignature> = Default::default();
        // Cursor is in the `where` segment; hint should describe `where`.
        let src = "ls | where size > 0";
        let cur = src.find("where").unwrap() + 5;
        let h = hint_for(src, cur, &empty).expect("where is known");
        assert!(h.contains("where"), "got: {}", h);
    }

    #[test]
    fn hint_tracks_the_cursor_without_counting_flags_or_later_tokens() {
        let empty = Default::default();
        let line = "x;  where --flag 雪\u{3000}-3 more| get a b\nselect c";
        let active = |cursor| {
            let hint = hint_for(line, cursor, &empty)?;
            Some(
                hint.split_once("\x1b[1;36m")?
                    .1
                    .split_once("\x1b[0;2m")?
                    .0
                    .to_string(),
            )
        };
        assert_eq!(active(line.find("where").unwrap()), None);
        for at in ["here", "--flag", "雪", "\u{3000}"] {
            assert_eq!(
                active(line.find(at).unwrap()).as_deref(),
                Some("predicate_or_field:closure | string")
            );
        }
        assert_eq!(
            active(line.find("-3").unwrap()).as_deref(),
            Some("?op:string")
        );
        assert_eq!(
            active(line.find('|').unwrap()).as_deref(),
            Some("?value:any")
        );
        assert_eq!(
            active(line.find('\n').unwrap()).as_deref(),
            Some("...path:string")
        );
        assert_eq!(active(line.len()).as_deref(), Some("...cols:string"));
        // Public callers can supply a byte inside a multi-byte character.
        assert_eq!(
            active(line.find("雪").unwrap() + 1),
            active(line.find("雪").unwrap())
        );
    }

    #[test]
    fn hint_for_user_def_overrides_builtin() {
        let mut sigs = std::collections::HashMap::new();
        sigs.insert(
            "each".to_string(),
            RuntimeSignature {
                name: "each".to_string(),
                params: vec![RuntimeParam {
                    name: "x".into(),
                    kind: Type::Int,
                    optional: false,
                    rest: false,
                }],
                desc: "USER".into(),
            },
        );
        let h = hint_for("each 1", 6, &sigs).expect("user each is known");
        assert!(h.contains("USER"), "got: {}", h);
    }

    #[test]
    fn hint_for_empty_buffer_is_none() {
        let empty: std::collections::HashMap<String, RuntimeSignature> = Default::default();
        assert!(hint_for("", 0, &empty).is_none());
        assert!(hint_for("    ", 2, &empty).is_none());
    }
}
