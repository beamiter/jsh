//! Infer record columns without running the user's pipeline. Resolve only
//! simple words that can be previewed, and stop at unknown schema changes.
use super::{
    escape_shell_word, expand_completion_prefix, rank_prefix_then_fuzzy, unescape_shell_word,
    Completion, CompletionKind, ShellState, MAX_COMPLETION_ITEMS,
    MAX_COMPLETION_PROJECT_FILE_BYTES, MAX_COMPLETION_TEXT_BYTES,
};
use crate::parser::ast::{Command, PathSeg, RedirectKind, SimpleCommand, Word, WordPart};
use crate::value::{JsonValueInput, Value};
use crate::value_builtins::{
    coerce_string_to_value, detect_format, get_arguments, math_reduces, open_operand,
    parse_cell_path, reader_args, summary_expects_field, summary_fields, JoinPlan,
};
use indexmap::IndexMap;
use std::path::Path;

type Fields = IndexMap<String, Column>;

/// Keep a bounded nested sample for cell paths and downstream projections.
/// Scalar columns retain only the type, never the actual string or number.
struct Column {
    kind: String,
    sample: Option<Value>,
}

impl From<&str> for Column {
    fn from(kind: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            sample: None,
        }
    }
}

const SAMPLE_BYTES: usize = 256 * 1024;

fn last_pipeline(source: &str) -> Option<Vec<Command>> {
    if source.len() > MAX_COMPLETION_TEXT_BYTES {
        return None;
    }
    let mut list = crate::parser::parse(source).ok()?.pop()?.list;
    let pipeline = list.rest.pop().map_or(list.first, |(_, pipeline)| pipeline);
    Some(pipeline.commands)
}

fn head(cmd: &SimpleCommand) -> Option<&str> {
    match cmd.words.first()?.as_slice() {
        [WordPart::Literal(name)] => Some(name),
        _ => None,
    }
}

pub(super) fn previous_command(source: &str) -> Option<String> {
    let Command::Simple(cmd) = last_pipeline(source)?.pop()? else {
        return None;
    };
    Some(head(&cmd)?.to_owned())
}

fn preview(words: &[Word], state: &ShellState) -> Option<Vec<String>> {
    let mut result = Vec::new();
    let mut left = SAMPLE_BYTES;
    for word in words {
        if let [WordPart::Tilde(user), rest @ ..] = word.as_slice() {
            let home = expand_completion_prefix(&format!("~{user}/"), state)?;
            let mut path = vec![WordPart::SingleQuoted(
                home.trim_end_matches('/').to_owned(),
            )];
            path.extend_from_slice(rest);
            left = inline_budget(&path, state, left)?;
            result.extend(crate::expand::preview_word(&path, state)?);
        } else {
            left = inline_budget(word, state, left)?;
            result.extend(crate::expand::preview_word(word, state)?);
        }
        if result.len() > MAX_COMPLETION_ITEMS {
            return None;
        }
    }
    Some(result)
}

fn get_option(arg: &str) -> bool {
    matches!(arg, "-i" | "--ignore-errors" | "--optional" | "--")
}

fn field_position(name: &str, args: &[String]) -> bool {
    match name {
        "select" | "reject" | "sort-by" | "compact" => true,
        "get" => args
            .iter()
            .enumerate()
            .all(|(i, arg)| get_option(arg) && (arg != "--" || i + 1 == args.len())),
        "unique" => args
            .iter()
            .all(|arg| matches!(arg.as_str(), "-c" | "--count")),
        "move" => {
            args.is_empty()
                || matches!(args, [_, flag] if matches!(flag.as_str(), "--before" | "--after"))
        }
        "into" => args.len() == 1,
        "default" => !args.is_empty(),
        "math" => args.len() == 1 && math_reduces(args),
        "summarize" => summary_expects_field(args) == Some(true),
        _ => args.is_empty(),
    }
}

fn summary_operations(prefix: &str) -> Option<Vec<Completion>> {
    let choices = [
        ("--by", "Group by a column"),
        ("--runs", "Summarize consecutive equal keys"),
        ("count", "Count rows"),
        ("count-nonnull", "Count non-null values"),
        ("count-distinct", "Count distinct non-null values by type"),
        ("first", "First value in each group"),
        ("last", "Last value in each group"),
        ("sum", "Sum a numeric column"),
        ("avg", "Average a numeric column"),
        ("median", "Median of a numeric column"),
        ("p50", "50th percentile by nearest rank"),
        ("p90", "90th percentile by nearest rank"),
        ("p95", "95th percentile by nearest rank"),
        ("p99", "99th percentile by nearest rank"),
        ("product", "Multiply values in a numeric column"),
        ("min", "Minimum"),
        ("max", "Maximum"),
        ("variance", "Population variance"),
        ("stddev", "Population standard deviation"),
    ];
    let items = choices
        .into_iter()
        .filter(|(op, _)| op.starts_with(prefix))
        .map(|(op, help)| Completion::new(op.into(), CompletionKind::Subcommand).with_desc(help))
        .collect::<Vec<_>>();
    (!items.is_empty()).then_some(items)
}

pub(super) fn pipeline_field_completions(
    cmd: &str,
    prefix: &str,
    buf: &str,
    word_start: usize,
    state: &ShellState,
) -> Option<Vec<Completion>> {
    if !matches!(
        cmd,
        "where"
            | "select"
            | "sort-by"
            | "group-by"
            | "split-by"
            | "join-by"
            | "reject"
            | "get"
            | "unique"
            | "histogram"
            | "rename"
            | "move"
            | "update"
            | "upsert"
            | "compact"
            | "math"
            | "into"
            | "default"
            | "summarize"
    ) || state.functions.contains_key(cmd)
        || state.user_typed_fns.contains_key(cmd)
        || !crate::builtins::is_enabled_builtin(cmd, state)
    {
        return None;
    }
    let commands = last_pipeline(&buf[..word_start])?;
    let (Command::Simple(current), earlier) = commands.split_last()? else {
        return None;
    };
    let current = crate::executor::resolve_simple_aliases(current, state)?;
    if head(&current)? != cmd {
        return None;
    }
    let args = preview(&current.words[1..], state)?;
    if cmd == "summarize" && !summary_expects_field(&args)? {
        return summary_operations(prefix);
    }
    let mut fields = if cmd == "join-by" && args.len() >= 3 && args.last()? == "--right-key" {
        file_fields(&args[1], detect_format(&args[1]))?
    } else {
        if !field_position(cmd, &args)
            || (prefix.starts_with('-') && !args.iter().any(|a| a == "--"))
        {
            return None;
        }
        infer_fields(earlier, state)?
    };
    let decoded = unescape_shell_word(prefix);
    let (parent, prefix) = if cmd == "get" {
        if let Some((parent, leaf)) = decoded.rsplit_once('.') {
            fields = project(fields, parent, false)?;
            (&decoded[..=parent.len()], leaf)
        } else {
            ("", decoded.as_str())
        }
    } else {
        ("", decoded.as_str())
    };
    let skip_get_options =
        cmd == "get" && parent.is_empty() && args.last().is_none_or(|arg| arg != "--");
    let skip_used = matches!(cmd, "select" | "reject" | "compact" | "sort-by" | "move");
    let completions: Vec<_> = fields
        .into_iter()
        .filter(|(name, _)| !name.is_empty() && (!skip_used || !args.contains(name)))
        .filter(|(name, _)| !skip_get_options || !get_option(name))
        .filter(|(name, _)| {
            // These names cannot be addressed as field segments by get.
            cmd != "get" || (!name.contains(['.', '[', ']']) && name.parse::<i64>().is_err())
        })
        .map(|(name, column)| Completion::new(name, CompletionKind::Other).with_desc(&column.kind))
        .collect();
    let mut ranked = rank_prefix_then_fuzzy(completions, prefix);
    let parent = escape_shell_word(parent);
    // A long path prefix repeated for every candidate can dwarf the
    // original sample. Cap that amplification before building the strings.
    if !parent.is_empty() {
        ranked.truncate(SAMPLE_BYTES / parent.len());
    }
    for completion in &mut ranked {
        completion.text = escape_shell_word(&completion.text);
        if !parent.is_empty() {
            completion.text.insert_str(0, &parent);
        }
        if completion.text.starts_with('~') {
            completion.text.insert(0, '\\');
        }
    }
    (!ranked.is_empty()).then_some(ranked)
}

/// Walk backward to the nearest source, then apply known projections
/// forward. An external program, a command substitution in a path or a
/// user-defined function cannot be trusted to preserve a record's schema.
fn infer_fields(commands: &[Command], state: &ShellState) -> Option<Fields> {
    let mut transforms = Vec::new();
    let mut fields = Fields::new();
    for (index, cmd) in commands.iter().enumerate().rev() {
        let Command::Simple(simple) = cmd else { break };
        let simple = crate::executor::resolve_simple_aliases(simple, state)?;
        let name = head(&simple)?;
        if state.functions.contains_key(name)
            || state.user_typed_fns.contains_key(name)
            || !crate::builtins::is_enabled_builtin(name, state)
            || !simple.assignments.is_empty()
        {
            break;
        }
        let words = &simple.words[1..];
        match name {
            "from-json" | "from-ndjson" | "from-yaml" | "from-csv" | "from-toml" | "open" => {
                fields =
                    source_fields(name, &simple, &commands[..index], state).unwrap_or_default();
                break;
            }
            "where" | "sort-by" | "take" | "first" | "last" | "skip" | "drop" | "reverse"
            | "compact" | "shuffle" | "sort" => continue,
            "wrap" => {
                fields.insert(preview(words, state)?.into_iter().next()?, "value".into());
                break;
            }
            "enumerate" => {
                fields.insert("index".into(), "int".into());
                fields.insert("item".into(), "value".into());
                break;
            }
            "histogram" | "unique" => {
                if name == "unique"
                    && !preview(words, state)?
                        .iter()
                        .any(|a| matches!(a.as_str(), "-c" | "--count"))
                {
                    continue;
                }
                fields.insert("value".into(), "value".into());
                fields.insert("count".into(), "int".into());
                if name == "histogram" {
                    fields.insert("freq".into(), "float".into());
                    fields.insert("bar".into(), "string".into());
                }
                break;
            }
            "update" | "insert" | "upsert" => {
                transforms.push((name.to_owned(), preview(words.get(..1)?, state)?));
            }
            "get" | "flatten" | "default" | "move" | "rename" | "select" | "reject" | "into"
            | "summarize" | "join-by" => {
                transforms.push((name.to_owned(), preview(words, state)?));
            }
            _ => break,
        }
    }
    let mut transforms = transforms.into_iter().rev().peekable();
    while let Some((name, args)) = transforms.next() {
        match name.as_str() {
            "get" => {
                let (path, _) = get_arguments(&args)?;
                let flatten = transforms.peek().is_some_and(|(name, _)| name == "flatten");
                fields = project(fields, path, flatten)?;
            }
            // Flatten preserves records. A list projected by get above
            // supplies a representative row only at this explicit boundary.
            "flatten" => {}
            "default" => {
                let fallback = coerce_string_to_value(args.first()?);
                for name in &args[1..] {
                    let column = fields.entry(name.clone()).or_insert_with(|| "null".into());
                    if column.kind == "null" {
                        *column = value_kind(&fallback).into();
                    }
                }
            }
            "select" => {
                fields = args
                    .into_iter()
                    .filter_map(|key| fields.swap_remove_entry(&key))
                    .collect();
            }
            "move" => {
                let [name, flag, anchor, ..] = args.as_slice() else {
                    return None;
                };
                if let Some((name, column)) = fields.shift_remove_entry(name) {
                    let position = fields
                        .get_index_of(anchor)
                        .map_or(fields.len(), |i| i + usize::from(flag == "--after"));
                    fields.shift_insert(position, name, column);
                }
            }
            "reject" => fields.retain(|field, _| !args.contains(field)),
            "rename" => {
                // Match rename's insertion order. On a key collision the
                // later column supplies the value at the earlier position.
                let [old, new, ..] = args.as_slice() else {
                    return None;
                };
                fields = fields
                    .into_iter()
                    .map(|(key, column)| (if &key == old { new.clone() } else { key }, column))
                    .collect();
            }
            "update" | "insert" | "upsert" => {
                fields.insert(args.first()?.clone(), "value".into());
            }
            "into" => {
                if let Some(column) = fields.get_mut(args.get(1)?) {
                    *column = args[0].as_str().into();
                }
            }
            "summarize" => {
                let kinds = fields
                    .into_iter()
                    .map(|(name, column)| (name, column.kind))
                    .collect();
                fields = summary_fields(&args, &kinds)?
                    .into_iter()
                    .map(|(name, kind)| (name, Column { kind, sample: None }))
                    .collect();
            }
            "join-by" => {
                let plan = JoinPlan::parse(&args).ok()?;
                if plan.adds_columns() {
                    for (name, kind) in file_fields(plan.path, detect_format(plan.path))? {
                        if name != plan.right {
                            fields.insert(plan.column(&name), kind);
                        }
                    }
                }
            }
            _ => return None,
        }
    }
    Some(fields)
}

/// A leading index selects a pipeline row. All other indices address
/// list values inside that row, using the same rules as the get builtin.
fn project(mut fields: Fields, path: &str, flatten: bool) -> Option<Fields> {
    let path = parse_cell_path(path);
    let parts = match path.as_slice() {
        [PathSeg::Index(_)] => return Some(fields),
        [PathSeg::Index(_), rest @ ..] => rest,
        parts => parts,
    };
    let [PathSeg::Field(name), rest @ ..] = parts else {
        return None;
    };
    let value = fields.swap_remove(name)?.sample?;
    let value = if rest.is_empty() {
        value
    } else {
        crate::expand::resolve_cell_path(&value, rest)?.clone()
    };
    if !flatten && !value.is_record() {
        return None;
    }
    native_fields(value)
}

/// Charge every occurrence before preview_word copies values or splits fields.
fn inline_budget(parts: &[WordPart], state: &ShellState, mut left: usize) -> Option<usize> {
    for part in parts {
        let bytes = match part {
            WordPart::Literal(text) | WordPart::SingleQuoted(text) | WordPart::Glob(text) => {
                text.len()
            }
            WordPart::Escaped(ch) => ch.len_utf8(),
            WordPart::DoubleQuoted(inner) => {
                left = inline_budget(inner, state, left)?;
                continue;
            }
            WordPart::Variable(name) => {
                let crate::variables::VarValue::Scalar(value) = &state.find_variable(name)?.value
                else {
                    return None;
                };
                value.len()
            }
            _ => return None,
        };
        left = left.checked_sub(bytes)?;
    }
    Some(left)
}

/// Preview only simple byte producers with a known output spelling. Never
/// invoke a builtin, run substitutions, or follow a redirect on the producer.
fn inline_input(cmd: &SimpleCommand, upstream: &[Command], state: &ShellState) -> Option<String> {
    let (mut text, newline) = match cmd.redirects.as_slice() {
        [redirect]
            if redirect.kind == RedirectKind::HereString
                && redirect.fd.unwrap_or(0) == 0
                && redirect.fd_var.is_none() =>
        {
            // Here-strings expand without globbing or IFS splitting.
            inline_budget(&redirect.target, state, SAMPLE_BYTES - 1)?;
            let quoted = vec![WordPart::DoubleQuoted(redirect.target.clone())];
            (crate::expand::preview_word(&quoted, state)?.pop()?, true)
        }
        [] => {
            let Command::Simple(previous) = upstream.last()? else {
                return None;
            };
            let previous = crate::executor::resolve_simple_aliases(previous, state)?;
            let name = head(&previous)?;
            if !matches!((name, previous.words.len()), ("echo", 2) | ("printf", 3))
                || !previous.assignments.is_empty()
                || !previous.redirects.is_empty()
                || state.functions.contains_key(name)
                || state.user_typed_fns.contains_key(name)
                || !crate::builtins::is_enabled_builtin(name, state)
            {
                return None;
            }
            let words = &previous.words[1..];
            words
                .iter()
                .try_fold(SAMPLE_BYTES, |left, word| inline_budget(word, state, left))?;
            let mut args = preview(words, state)?;
            let text = args.pop()?;
            let newline = match (name, args.as_slice()) {
                ("echo", []) if !text.starts_with('-') => true,
                ("printf", [format]) if format == "%s" => false,
                ("printf", [format]) if format == r"%s\n" => true,
                _ => return None,
            };
            (text, newline)
        }
        _ => return None,
    };
    if text.len() > SAMPLE_BYTES - usize::from(newline) {
        return None;
    }
    if newline {
        text.push('\n');
    }
    Some(text)
}

fn source_fields(
    name: &str,
    cmd: &SimpleCommand,
    upstream: &[Command],
    state: &ShellState,
) -> Option<Fields> {
    let args = preview(&cmd.words[1..], state)?;
    if name == "open" {
        let (path, raw) = open_operand(&args)?;
        return if raw {
            None
        } else {
            file_fields(path, detect_format(path))
        };
    }

    let source = reader_args(name, &args).ok()?;
    let format = name.strip_prefix("from-")?;
    let redirected;
    let path = match (source.path, cmd.redirects.as_slice()) {
        (Some(path), _) => path,
        (None, [redirect])
            if redirect.kind == RedirectKind::Input
                && redirect.fd.unwrap_or(0) == 0
                && redirect.fd_var.is_none() =>
        {
            redirected = preview(std::slice::from_ref(&redirect.target), state)?;
            let [path] = redirected.as_slice() else {
                return None;
            };
            path
        }
        _ => {
            let input = inline_input(cmd, upstream, state)?;
            return if source.stream {
                array_fields(input.as_bytes())
            } else {
                structured_columns(&input, format)
            };
        }
    };
    if source.stream {
        let bytes =
            crate::io_guard::read_regular_file_prefix(Path::new(path), SAMPLE_BYTES).ok()?;
        return array_fields(&bytes);
    }
    file_fields(path, format)
}

fn array_fields(bytes: &[u8]) -> Option<Fields> {
    // A streamed member already represents one row. An array here is a list
    // cell, even if it contains records of its own.
    let member @ crate::value::Value::Record(_) = crate::value_builtins::first_json_member(bytes)?
    else {
        return None;
    };
    native_fields(member)
}

fn file_fields(path: &str, format: &str) -> Option<Fields> {
    let path = Path::new(path);
    let sample;
    let text;
    let content = if matches!(format, "csv" | "ndjson" | "jsonl") {
        sample = crate::io_guard::read_regular_file_prefix(path, SAMPLE_BYTES + 1).ok()?;
        let bytes = if sample.len() > SAMPLE_BYTES {
            let end = sample[..SAMPLE_BYTES]
                .iter()
                .rposition(|b| matches!(b, b'\r' | b'\n'))?;
            &sample[..=end]
        } else {
            &sample
        };
        std::str::from_utf8(bytes).ok()?
    } else {
        text = crate::io_guard::read_regular_text(path, MAX_COMPLETION_PROJECT_FILE_BYTES).ok()?;
        &text
    };
    structured_columns(content, format)
}

#[cfg(test)]
pub(super) fn structured_fields(content: &str, format: &str) -> Option<Vec<(String, String)>> {
    Some(
        structured_columns(content, format)?
            .into_iter()
            .map(|(name, column)| (name, column.kind))
            .collect(),
    )
}

/// Field names and value types from one structured document.
fn structured_columns(content: &str, format: &str) -> Option<Fields> {
    let value = match format {
        "json" => {
            // Validate every member without retaining the entire decoded array.
            let mut first = None;
            if crate::value::visit_json_array(content.as_bytes(), |row| {
                if first.is_none() && row.is_record() {
                    first = Some(row);
                }
            }) {
                first?
            } else if let Ok(JsonValueInput(value)) = serde_json::from_str(content.trim()) {
                value
            } else {
                // Each NDJSON line is a single row, even when it's a list.
                first = None;
                for line in content
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                {
                    let JsonValueInput(row) = serde_json::from_str(line).ok()?;
                    if first.is_none() && row.is_record() {
                        first = Some(row);
                    }
                }
                first?
            }
        }
        "ndjson" | "jsonl" => {
            let first = content.lines().find(|line| !line.trim().is_empty())?;
            let JsonValueInput(row) = serde_json::from_str(first).ok()?;
            if !row.is_record() {
                return None;
            }
            row
        }
        "yaml" | "yml" => crate::yaml::from_slice_value(content.as_bytes()).ok()?,
        "toml" => {
            let parsed: toml::Value = toml::from_str(content).ok()?;
            crate::value_builtins::value_from_toml(parsed)
        }
        "csv" => {
            // Use the same logical header and row boundaries as CSV import.
            // Only sample the first nonblank data record.
            let (header, sample) = crate::structured::csv_header_and_sample(content).ok()??;
            return Some(
                header
                    .fields
                    .into_iter()
                    .enumerate()
                    .filter(|(_, name)| !name.is_empty())
                    .take(MAX_COMPLETION_ITEMS)
                    .map(|(index, name)| {
                        let kind = match &sample {
                            Some(record) => csv_value_kind(
                                record.fields.get(index).map_or("", |cell| cell.as_ref()),
                            ),
                            None => "column",
                        };
                        (name.into_owned(), kind.into())
                    })
                    .collect(),
            );
        }
        _ => return None,
    };

    native_fields(value)
}

fn native_fields(value: Value) -> Option<Fields> {
    let fields = match value {
        Value::Record(fields) => fields,
        Value::List(rows) => rows.into_iter().find_map(|row| match row {
            Value::Record(fields) => Some(fields),
            _ => None,
        })?,
        _ => return None,
    };
    let mut budget = SAMPLE_BYTES;
    Some(
        fields
            .into_iter()
            .take(MAX_COMPLETION_ITEMS)
            .map(|(name, value)| {
                let mut column = Column::from(value_kind(&value));
                if matches!(value, Value::Record(_) | Value::List(_)) {
                    if let Some(left) = budget.checked_sub(value.estimated_size()) {
                        budget = left;
                        column.sample = Some(value);
                    }
                }
                (name, column)
            })
            .collect(),
    )
}

fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Int(_) => "int",
        Value::Float(_) => "float",
        Value::String(_) => "string",
        Value::List(_) => "list",
        Value::Record(_) => "record",
        Value::Binary(_) => "binary",
        Value::Closure(_) => "closure",
    }
}

fn csv_value_kind(value: &str) -> &'static str {
    use crate::value::NumericValue;
    match NumericValue::parse(value) {
        Some(NumericValue::Int(_)) => "int",
        Some(NumericValue::Float(_)) => "float",
        None => "string",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::completer::{clear_cache, complete, complete_pipe_targets};
    use std::fs;
    use std::io::Write;

    fn candidates(line: &str, state: &mut ShellState) -> Vec<String> {
        clear_cache();
        complete(line, line.len(), state)
            .1
            .into_iter()
            .map(|item| item.text)
            .collect()
    }

    #[test]
    fn rename_collisions_keep_the_later_value_in_current_column_order() {
        let mut state = ShellState::new(false);
        let source = r#"from-json <<< '{"old":{"x":1},"new":{"y":2}}'"#;
        for (stage, expected) in [
            ("rename old new", "new.y"),
            ("select new old | rename old new", "new.x"),
            ("move old --after new | rename old new", "new.x"),
            ("move old --before new | rename old new", "new.y"),
        ] {
            let line = format!("{source} | {stage} | get new.");
            assert_eq!(candidates(&line, &mut state), [expected], "{line}");
        }
    }

    #[test]
    fn get_option_names_only_complete_as_unambiguous_fields() {
        let mut state = ShellState::new(false);
        let source = r#"from-json <<< '{"-i":1,"--optional":2,"--ignore-errors":3,"--":4,"data":{"-i":5}}' | get"#;
        for options in ["", " -i", " --optional"] {
            let line = format!("{source}{options} ");
            assert_eq!(candidates(&line, &mut state), ["data"]);
        }
        for options in ["--", "-i --"] {
            let line = format!("{source} {options} -");
            let fields = candidates(&line, &mut state);
            for key in ["-i", "--", "--optional", "--ignore-errors"] {
                assert!(fields.iter().any(|f| f == key), "{line}: {fields:?}");
            }
        }
        let line = format!("{source} data.");
        assert_eq!(candidates(&line, &mut state), ["data.-i"]);
        assert!(!field_position("get", &["--".into(), "-i".into()]));
    }

    #[test]
    fn get_completes_nested_records_and_indices_with_shell_quoting() {
        let mut state = ShellState::new(false);
        let sample =
            r#"[{"user profile":{"city name":"Ada","zip":1},"items":[{"sku":"A"},{"price":3}]}]"#;
        for source in ["from-json", "from-json --stream"] {
            for (query, expected) in [
                (r"get user\ profile.ci", r"user\ profile.city\ name"),
                (r#"get "user profile.ci"#, r#""user profile.city name""#),
                ("get -i 0.items.0.sk", "0.items.0.sku"),
                ("get items[-1].pr", r"items\[-1\].price"),
                ("get items[0].sk", r"items\[0\].sku"),
                ("get 'user profile' | select zi", "zip"),
                ("rename 'user profile' owner | get owner.zi", "owner.zip"),
                ("get 0 | get items.1.pr", "items.1.price"),
                ("get items | flatten | select sk", "sku"),
                ("get --optional items.0 | get sk", "sku"),
                ("get items | flatten | summarize --by sk", "sku"),
            ] {
                let line = format!("{source} <<< '{sample}' | {query}");
                assert_eq!(candidates(&line, &mut state), [expected], "{line}");
            }
        }
    }

    #[test]
    fn nested_samples_do_not_cross_type_changes_or_run_substitutions() {
        let mut state = ShellState::new(false);
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("never");
        let sample = r#"{"items":[{"secret_sku":1}],"info":{"secret_sku":1}}"#;
        for query in [
            "get items | select secret_s",
            "get items.secret_s",
            "get items.4.secret_s",
            "reject info | get info.secret_s",
            "update info cleared | get info.secret_s",
            "into string info | get info.secret_s",
            "get info | unknown | select secret_s",
        ] {
            let line = format!("from-ndjson <<< '{sample}' | {query}");
            assert!(candidates(&line, &mut state).is_empty(), "{line}");
        }
        let line = format!(
            "from-json <<< '{sample}' | get $(touch {}; echo info) | select secret_s",
            marker.display()
        );
        assert!(candidates(&line, &mut state).is_empty());
        assert!(!marker.exists());
    }

    #[test]
    fn default_preserves_fields_and_supplies_missing_columns_and_kinds() {
        let mut state = ShellState::new(false);
        let input =
            r#"from-json <<< '{"user":{"name":"Ada"},"missing":null}' | default 0 missing visits"#;
        for (cmd, expected) in [
            ("get user.na", "user.name"),
            ("split-by vis", "visits"),
            ("where miss", "missing"),
        ] {
            let line = format!("{input} | {cmd}");
            assert_eq!(candidates(&line, &mut state), [expected], "{line}");
        }
        let line = format!("{input} | select ");
        let fields = complete(&line, line.len(), &mut state).1;
        for name in ["missing", "visits"] {
            let column = fields.iter().find(|item| item.text == name).unwrap();
            assert_eq!(column.description.as_deref(), Some("int"));
        }
    }

    #[test]
    fn nested_file_samples_are_bounded_and_validate_the_entire_document() {
        let mut state = ShellState::new(false);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("users.json");
        let line = format!("open {} | get profile.ci", file.display());
        fs::write(&file, r#"[{"profile":{"city":"Ada"}}]"#).unwrap();
        assert_eq!(candidates(&line, &mut state), ["profile.city"]);
        fs::write(&file, r#"[{"profile":{"city":"Ada"}},bad]"#).unwrap();
        assert!(!candidates(&line, &mut state).contains(&"profile.city".to_owned()));
        let huge = "x".repeat(SAMPLE_BYTES);
        fs::write(&file, format!(r#"{{"profile":{{"city":"{huge}"}}}}"#)).unwrap();
        assert!(!candidates(&line, &mut state).contains(&"profile.city".to_owned()));
        let parent = format!("open {} | get prof", file.display());
        assert_eq!(candidates(&parent, &mut state), ["profile"]);
    }

    #[test]
    fn builtin_options_and_operations_follow_the_argument_position() {
        let mut state = ShellState::new(false);
        for (line, expected) in [
            ("from-ndjson --st", "--strict"),
            ("from-json --s", "--stream"),
            ("open --ra", "--raw"),
            ("from-json | save --ap", "--append"),
            ("from-csv | sort-by --re", "--reverse"),
            ("from-json | where n -g", "-gt"),
            ("range 1..3 | str le", "length"),
            ("range 1..3 | str length --gr", "--graphemes"),
            ("range 1..3 | str replace --r", "--regex"),
            ("range 1..3 | math std", "stddev"),
            ("range 1..3 | par-each --th", "--threads"),
            ("range 1..3 | fill -a ce", "center"),
            ("range 1..3 | fill --di", "--display-width"),
        ] {
            let items = candidates(line, &mut state);
            assert!(items.contains(&expected.to_owned()), "{line}: {items:?}");
        }
        for line in ["from-json -- --s", "from-json --stream --s"] {
            assert!(!candidates(line, &mut state).contains(&"--stream".into()));
        }
        state.functions.insert(
            "from-json".into(),
            crate::parser::ast::CompoundCommand::BraceGroup {
                body: vec![],
                redirects: vec![],
            },
        );
        assert!(!candidates("from-json --s", &mut state).contains(&"--stream".into()));
    }

    #[test]
    fn join_completion_distinguishes_the_two_sides_and_projects_new_columns() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("owner data.csv");
        fs::write(&file, "id,team name\n1,ops\n").unwrap();
        let mut state = ShellState::new(false);
        let start = "range 1..3 | wrap key | join-by ";
        assert!(candidates(start, &mut state).contains(&"key".into()));
        let join = format!("{start}key '{}' ", file.display());
        assert!(candidates(&format!("{join}--ri"), &mut state).contains(&"--right-key".into()));
        assert!(candidates(&format!("{join}--right-key i"), &mut state).contains(&"id".into()));
        let fields = candidates(
            &format!("{join}--right-key id --prefix r_ | select "),
            &mut state,
        );
        assert!(fields.contains(&"key".into()) && fields.contains(&r"r_team\ name".into()));
        assert!(!fields.contains(&"r_id".into()));
        let semi = format!("{join}--right-key id --semi | select ");
        assert_eq!(candidates(&semi, &mut state), ["key"]);
        assert!(
            candidates("range 1..5 | wrap k | summarize --ru", &mut state)
                .contains(&"--runs".into())
        );
        let runs = "range 1..5 | wrap k | summarize --runs --by k sum k | select sum_";
        assert!(candidates(runs, &mut state).contains(&"sum_k".into()));
    }

    #[test]
    fn summary_measures_complete_inputs_and_project_output_names() {
        let mut state = ShellState::new(false);
        let start = "range 1..3 | wrap k | insert foo 1 | summarize --by k";
        for op in ["first", "last", "count-nonnull", "count-distinct"] {
            assert!(candidates(&format!("{start} "), &mut state).contains(&op.into()));
            assert_eq!(candidates(&format!("{start} {op} fo"), &mut state), ["foo"]);
            let line = format!("{start} {op} foo | select {op}_");
            assert_eq!(candidates(&line, &mut state), [format!("{op}_foo")]);
        }
    }

    #[test]
    fn inline_input_preserves_quoted_fields_and_supports_projections() {
        let mut state = ShellState::new(false);
        state.set_var("JSH_SAMPLE", r#"[{"user name": "Ada"}]"#);
        for source in [
            r#"echo '[{"user name":"Ada"}]' | from-json"#,
            r#"printf '%s\n' "$JSH_SAMPLE" | from-json --stream"#,
            r#"from-json <<< $JSH_SAMPLE"#,
            r#"from-json --stream <<< '[{"user name":"Ada"}]'"#,
            r#"from-csv <<< 'user name,total'"#,
        ] {
            let line = format!("{source} | select us");
            assert_eq!(candidates(&line, &mut state), [r"user\ name"], "{line}");
            let line = format!("{source} | rename 'user name' customer | sort-by cust");
            assert_eq!(candidates(&line, &mut state), ["customer"], "{line}");
        }
    }

    #[test]
    fn inline_preview_charges_repeated_variables_before_ifs_splitting() {
        let mut state = ShellState::new(false);
        state.set_var("JSH_PAD", &" ".repeat(SAMPLE_BYTES / 2));
        // Splitting would discard all padding and leave one small JSON word.
        let line = r#"echo $JSH_PAD$JSH_PAD'{"inline_key":1}' | from-json | get inline_k"#;
        assert!(!candidates(line, &mut state).contains(&"inline_key".into()));
        let transform = r#"from-json <<< '{"profile":{"inline_key":1}}' | get $JSH_PAD$JSH_PAD'profile' | select inline_k"#;
        assert!(!candidates(transform, &mut state).contains(&"inline_key".into()));
        state.set_var("JSH_PAD", " ");
        assert!(candidates(transform, &mut state).contains(&"inline_key".into()));
        assert!(candidates(line, &mut state).contains(&"inline_key".into()));
    }

    #[test]
    fn streaming_readers_do_not_promote_nested_list_fields() {
        let mut state = ShellState::new(false);
        for source in [
            r#"from-json --stream <<< '[[{"inner":1}]]'"#,
            r#"from-ndjson <<< '[{"inner":1}]'"#,
            r#"from-json <<< '[[{"inner":1}]]'"#,
        ] {
            let line = format!("{source} | select in");
            assert!(
                !candidates(&line, &mut state).contains(&"inner".into()),
                "{line}"
            );
        }
        let line = r#"from-json <<< '[{"inner":1}]' | select in"#;
        assert!(candidates(line, &mut state).contains(&"inner".into()));
    }

    #[test]
    fn json_document_completion_also_recognizes_valid_ndjson() {
        let mut state = ShellState::new(false);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("records");
        let line = format!("from-json {} | get customer", path.display());
        let rows = "[1,2]\n\n{\"customerName\":\"Ada\"}\n{\"customerName\":\"Lin\"}\n";
        fs::write(&path, rows).unwrap();
        assert_eq!(candidates(&line, &mut state), ["customerName"]);
        fs::write(&path, format!("{rows}bad")).unwrap();
        assert!(!candidates(&line, &mut state).contains(&"customerName".into()));
    }

    #[test]
    fn inline_input_never_runs_substitutions_or_trusts_shadowed_producers() {
        let mut state = ShellState::new(false);
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker");
        let json = r#"'{"inline_key":42}'"#;
        for source in [
            format!("echo {json}$(touch {}) | from-json", marker.display()),
            format!("from-json <<< {json}$(touch {})", marker.display()),
            format!("echo {json} > {} | from-json", marker.display()),
            format!("from-json 3<<< {json}"),
            format!("printf -v var %s {json} | from-json"),
        ] {
            let line = format!("{source} | get inline_k");
            assert!(
                !candidates(&line, &mut state).contains(&"inline_key".into()),
                "{line}"
            );
            assert!(!marker.exists());
        }
        state.functions.insert(
            "echo".into(),
            crate::parser::ast::CompoundCommand::BraceGroup {
                body: vec![],
                redirects: vec![],
            },
        );
        let line = format!("echo {json} | from-json | get inline_k");
        assert!(!candidates(&line, &mut state).contains(&"inline_key".into()));
    }

    #[test]
    fn projections_and_aggregates_change_the_fields_of_later_stages() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("orders | today.json");
        fs::write(
            &path,
            r#"[{"user name":"张三","region":"cn","price":3,"private_key":9}]"#,
        )
        .unwrap();
        let mut state = ShellState::new(false);
        state.set_var("JSH_TEST_FIELD_PATH", path.to_str().unwrap());
        for reader in [
            format!("open '{}'", path.display()),
            format!("from-json < '{}'", path.display()),
            format!("from-json --stream < '{}'", path.display()),
            r#"from-json "$JSH_TEST_FIELD_PATH""#.to_string(),
        ] {
            let pipeline = format!("{reader} | where {{|r| $r.price > 0}} | select 'user name' region price | rename price cost | update gross {{|r| $r.cost * 2}}");
            let fields = candidates(&format!("{pipeline} | select region "), &mut state);
            assert!(
                fields.contains(&r"user\ name".to_string()),
                "{pipeline} {fields:?}"
            );
            assert!(fields.contains(&"cost".into()) && fields.contains(&"gross".into()));
            assert!(!fields
                .iter()
                .any(|field| matches!(field.as_str(), "price" | "private_key" | "region")));
            for stage in [
                "unique --count co",
                "summarize --by region avg co",
                "math sum co",
                "get -i co",
                "into int co",
                "move region --after co",
                "sort-by -r region co",
            ] {
                let line = format!("{pipeline} | {stage}");
                assert!(
                    candidates(&line, &mut state).contains(&"cost".into()),
                    "{line}"
                );
            }
            let line = format!(
                "{pipeline} | summarize --by region count avg cost sum gross | sort-by -r "
            );
            let fields = candidates(&line, &mut state);
            for name in ["region", "count", "avg_cost", "sum_gross"] {
                assert!(fields.contains(&name.to_owned()), "{line} {fields:?}");
            }
            assert_eq!(fields.len(), 4, "{fields:?}");
        }
    }

    #[test]
    fn sample_large_files_and_quote_field_names_at_the_insertion_boundary() {
        let home = tempfile::tempdir().unwrap();
        let mut state = ShellState::new(false);
        for (file, header, cmd) in [
            ("logs.JSONL", "\n{\"total $\":42}\r\n", "open"),
            ("logs.json", " [{\"total $\":42},", "from-json --stream"),
            ("logs.csv", "\"total $\",count\r\n4,2\r\n", "from-csv"),
            ("data.ndjson", "{\"total $\":42}\n", "from-ndjson --strict"),
        ] {
            let path = home.path().join(file);
            let mut file = fs::File::create(&path).unwrap();
            file.write_all(header.as_bytes()).unwrap();
            file.set_len(128 * 1024 * 1024).unwrap();
            let line = format!("{cmd} {} | where ", path.display());
            assert!(candidates(&format!("{line}tot"), &mut state).contains(&r"total\ \$".into()));
            assert!(
                candidates(&format!("{line}\"tot"), &mut state).contains(&r#""total \$""#.into())
            );
        }
    }

    #[test]
    fn never_run_a_pipeline_or_reuse_fields_across_an_unknown_boundary() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("rows.json");
        let marker = home.path().join("side-effect");
        fs::write(&path, r#"{"never_guess_this_key": 1}"#).unwrap();
        let mut state = ShellState::new(false);
        for source in [
            format!(
                "from-json $(touch {}; echo {})",
                marker.display(),
                path.display()
            ),
            format!("open {} | external_transform", path.display()),
            format!(
                "open {} | each {{|r| $r.never_guess_this_key}}",
                path.display()
            ),
            format!("open --raw {}", path.display()),
            format!("open {}; echo ready", path.display()),
        ] {
            let line = format!("{source} | select never_guess");
            assert!(
                !candidates(&line, &mut state).contains(&"never_guess_this_key".into()),
                "{line}"
            );
            assert!(!marker.exists());
        }
    }

    #[test]
    fn recommend_operations_for_the_immediately_preceding_command() {
        let mut state = ShellState::new(false);
        assert!(
            candidates("range 1..4 | wrap n | summarize --b", &mut state).contains(&"--by".into())
        );
        assert!(
            candidates("range 1..4 | wrap n | summarize --by ", &mut state).contains(&"n".into())
        );
        assert!(
            candidates("range 1..4 | wrap n | summarize --by n st", &mut state)
                .contains(&"stddev".into())
        );
        let targets =
            complete_pipe_targets("cat file | from-ndjson | where {|x| $x.ok} | su", "su");
        assert_eq!(targets.first().unwrap().text, "summarize");
    }

    #[test]
    fn percentile_operations_complete_fields_and_projected_output_names() {
        let mut state = ShellState::new(false);
        for command in ["summarize", "math"] {
            let start = format!("range 1..4 | wrap ms | {command}");
            assert!(candidates(&format!("{start} p9"), &mut state).contains(&"p95".into()));
            assert_eq!(candidates(&format!("{start} p73 m"), &mut state), ["ms"]);
        }
        let query = "range 1..4 | wrap ms | summarize p95 ms median ms p99 ms | get p99_";
        assert_eq!(candidates(query, &mut state), ["p99_ms"]);
    }

    #[test]
    fn summary_median_and_product_complete_operations_and_fields() {
        let mut state = ShellState::new(false);
        let start = "range 1..3 | wrap score | summarize";
        for op in ["median", "product"] {
            let line = format!("{start} {}", &op[..3]);
            assert_eq!(candidates(&line, &mut state), [op]);
            let line = format!("{start} {op} sco");
            assert_eq!(candidates(&line, &mut state), ["score"]);
        }
    }
}
