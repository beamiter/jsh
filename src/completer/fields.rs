//! Infer record columns without running the user's pipeline. Resolve only
//! simple words that can be previewed, and stop at unknown schema changes.
use super::{
    escape_shell_word, expand_completion_prefix, rank_prefix_then_fuzzy, unescape_shell_word,
    Completion, CompletionKind, ShellState, MAX_COMPLETION_ITEMS,
    MAX_COMPLETION_PROJECT_FILE_BYTES, MAX_COMPLETION_TEXT_BYTES,
};
use crate::parser::ast::{Command, RedirectKind, SimpleCommand, Word, WordPart};
use crate::value_builtins::{
    detect_format, math_reduces, open_operand, reader_args, summary_expects_field, summary_fields,
    JoinPlan,
};
use indexmap::IndexMap;
use std::path::Path;

type Fields = IndexMap<String, String>;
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
    for word in words {
        if let [WordPart::Tilde(user), rest @ ..] = word.as_slice() {
            let home = expand_completion_prefix(&format!("~{user}/"), state)?;
            let mut path = vec![WordPart::SingleQuoted(
                home.trim_end_matches('/').to_owned(),
            )];
            path.extend_from_slice(rest);
            result.extend(crate::expand::preview_word(&path, state)?);
        } else {
            result.extend(crate::expand::preview_word(word, state)?);
        }
    }
    Some(result)
}

fn field_position(name: &str, args: &[String]) -> bool {
    match name {
        "select" | "reject" | "sort-by" | "compact" => true,
        "get" => args
            .iter()
            .all(|arg| matches!(arg.as_str(), "-i" | "--ignore-errors" | "--optional" | "--")),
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
        ("sum", "Sum a numeric column"),
        ("avg", "Average a numeric column"),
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
    let fields = if cmd == "join-by" && args.len() >= 3 && args.last()? == "--right-key" {
        file_fields(&args[1], detect_format(&args[1]))?
    } else {
        if !field_position(cmd, &args)
            || (prefix.starts_with('-') && !args.iter().any(|a| a == "--"))
        {
            return None;
        }
        infer_fields(earlier, state)?
    };
    let skip_used = matches!(cmd, "select" | "reject" | "compact" | "sort-by" | "move");
    let completions: Vec<_> = fields
        .into_iter()
        .filter(|(name, _)| !name.is_empty() && (!skip_used || !args.contains(name)))
        .map(|(name, kind)| Completion::new(name, CompletionKind::Other).with_desc(&kind))
        .collect();
    let mut ranked = rank_prefix_then_fuzzy(completions, &unescape_shell_word(prefix));
    for completion in &mut ranked {
        completion.text = escape_shell_word(&completion.text);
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
    for cmd in commands.iter().rev() {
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
                fields = source_fields(name, &simple, state).unwrap_or_default();
                break;
            }
            "where" | "sort-by" | "take" | "first" | "last" | "skip" | "drop" | "reverse"
            | "compact" | "shuffle" | "move" | "sort" => continue,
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
            "rename" | "select" | "reject" | "into" | "summarize" | "join-by" => {
                transforms.push((name.to_owned(), preview(words, state)?));
            }
            _ => break,
        }
    }
    for (name, args) in transforms.into_iter().rev() {
        match name.as_str() {
            "select" => fields.retain(|field, _| args.contains(field)),
            "reject" => fields.retain(|field, _| !args.contains(field)),
            "rename" => {
                if let Some(kind) = fields.shift_remove(args.first()?) {
                    fields.insert(args.get(1)?.clone(), kind);
                }
            }
            "update" | "insert" | "upsert" => {
                fields.insert(args.first()?.clone(), "value".into());
            }
            "into" => {
                if let Some(kind) = fields.get_mut(args.get(1)?) {
                    kind.clone_from(&args[0]);
                }
            }
            "summarize" => fields = summary_fields(&args, &fields)?,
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

fn source_fields(name: &str, cmd: &SimpleCommand, state: &ShellState) -> Option<Fields> {
    let args = preview(&cmd.words[1..], state)?;
    let redirected;
    let (path, format) = if name == "open" {
        let (path, raw) = open_operand(&args)?;
        if raw {
            return None;
        }
        (path, detect_format(path))
    } else {
        let source = reader_args(name, &args).ok()?;
        let path = if let Some(path) = source.path {
            path
        } else {
            let [redirect] = cmd.redirects.as_slice() else {
                return None;
            };
            if !matches!(redirect.kind, RedirectKind::Input)
                || redirect.fd.unwrap_or(0) != 0
                || redirect.fd_var.is_some()
            {
                return None;
            }
            redirected = preview(std::slice::from_ref(&redirect.target), state)?;
            let [path] = redirected.as_slice() else {
                return None;
            };
            path
        };
        if source.stream {
            let bytes =
                crate::io_guard::read_regular_file_prefix(Path::new(path), SAMPLE_BYTES).ok()?;
            let member = crate::value_builtins::first_json_member(&bytes)?;
            return Some(native_field_types(member)?.into_iter().collect());
        }
        (path, name.strip_prefix("from-")?)
    };
    file_fields(path, format)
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
    Some(structured_fields(content, format)?.into_iter().collect())
}

/// Field names and value types from one structured document.
pub(super) fn structured_fields(content: &str, format: &str) -> Option<Vec<(String, String)>> {
    let value: serde_json::Value = match format {
        "json" => serde_json::from_str(content).ok()?,
        "ndjson" | "jsonl" => {
            let first = content.lines().find(|line| !line.trim().is_empty())?;
            serde_json::from_str(first).ok()?
        }
        "yaml" | "yml" => {
            return native_field_types(crate::yaml::from_slice_value(content.as_bytes()).ok()?);
        }
        "toml" => {
            let parsed: toml::Value = toml::from_str(content).ok()?;
            return native_field_types(crate::value_builtins::value_from_toml(parsed));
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
                        (name.into_owned(), kind.to_string())
                    })
                    .collect(),
            );
        }
        _ => return None,
    };

    // A list of records is the common shape; a bare record works too.
    let record = match &value {
        serde_json::Value::Array(items) => items.iter().find(|item| item.is_object())?,
        other => other,
    };
    let object = record.as_object()?;
    Some(
        object
            .iter()
            .map(|(name, value)| (name.clone(), json_value_kind(value).to_string()))
            .take(MAX_COMPLETION_ITEMS)
            .collect(),
    )
}

fn native_field_types(value: crate::value::Value) -> Option<Vec<(String, String)>> {
    use crate::value::Value;

    let fields = match value {
        Value::Record(fields) => fields,
        Value::List(rows) => rows.into_iter().find_map(|row| match row {
            Value::Record(fields) => Some(fields),
            _ => None,
        })?,
        _ => return None,
    };
    Some(
        fields
            .into_iter()
            .take(MAX_COMPLETION_ITEMS)
            .map(|(name, value)| {
                let kind = match value {
                    Value::Null => "null",
                    Value::Bool(_) => "bool",
                    Value::Int(_) => "int",
                    Value::Float(_) => "float",
                    Value::String(_) => "string",
                    Value::List(_) => "list",
                    Value::Record(_) => "record",
                    Value::Binary(_) => "binary",
                    Value::Closure(_) => "closure",
                };
                (name, kind.to_owned())
            })
            .collect(),
    )
}

fn json_value_kind(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(number) if number.is_i64() => "int",
        serde_json::Value::Number(_) => "float",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "list",
        serde_json::Value::Object(_) => "record",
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
}
