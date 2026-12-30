//! Closure-form `where`/`each` stay lazy on streams when the body is a pure
//! expression, and failures inside a lazy stage are reported rather than
//! passing a truncated stream off as complete.
use jsh::environment::ShellState;
use jsh::pipeline_data::PipelineData;
use jsh::value::{ClosureData, Value};
use jsh::value_builtins::VALUE_BUILTINS;
use serde_json::{json, Value as JsonValue};
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

fn apply(
    name: &str,
    input: PipelineData,
    args: &[&str],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    VALUE_BUILTINS[name](
        input,
        &args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>(),
        state,
    )
}

fn json_values(input: PipelineData) -> JsonValue {
    JsonValue::Array(
        input
            .into_values()
            .unwrap()
            .iter()
            .map(Value::to_json)
            .collect(),
    )
}

/// An unbounded source that panics if a consumer reads past `limit` rows, so
/// eager collection is caught deterministically rather than by timing.
fn bounded_demand(limit: usize) -> (PipelineData, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&count);
    let source = (0_i64..).map(move |value| {
        let previous = counter.fetch_add(1, Ordering::Relaxed);
        assert!(previous < limit, "read beyond downstream demand: {limit}");
        Value::Int(value)
    });
    (PipelineData::Stream(Box::new(source)), count)
}

fn install_closure(state: &mut ShellState, body: &str) {
    state.let_vars.insert(
        "f".to_owned(),
        Value::Closure(Arc::new(ClosureData {
            params: vec!["it".to_owned()],
            body_src: body.to_owned(),
            captured: HashMap::new(),
        })),
    );
}

fn run(script: &str, stdin: impl AsRef<[u8]>) -> (String, String, i32) {
    use std::io::Write;
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jsh");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_ref())
        .unwrap();
    let out = child.wait_with_output().expect("wait jsh");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

#[test]
fn closure_where_pulls_only_until_downstream_demand_is_met() {
    let mut state = ShellState::new(false);
    install_closure(&mut state, "$it % 7 == 0");
    let (input, count) = bounded_demand(15);
    let filtered = apply("where", input, &["f"], &mut state).unwrap();
    assert!(filtered.is_stream());
    assert_eq!(count.load(Ordering::Relaxed), 0, "built without reading");
    let taken = apply("take", filtered, &["3"], &mut state).unwrap();
    assert_eq!(json_values(taken), json!([0, 7, 14]));
    assert_eq!(count.load(Ordering::Relaxed), 15);
}

#[test]
fn closure_each_maps_on_demand_and_drops_null_unless_kept() {
    let mut state = ShellState::new(false);
    install_closure(&mut state, "if $it % 2 == 0 { $it * 10 } else { null }");
    let (input, count) = bounded_demand(5);
    let mapped = apply("each", input, &["f"], &mut state).unwrap();
    assert!(mapped.is_stream());
    let taken = apply("take", mapped, &["3"], &mut state).unwrap();
    assert_eq!(json_values(taken), json!([0, 20, 40]));
    assert_eq!(count.load(Ordering::Relaxed), 5);

    let (input, _) = bounded_demand(3);
    let kept = apply("each", input, &["-k", "f"], &mut state).unwrap();
    let taken = apply("take", kept, &["3"], &mut state).unwrap();
    assert_eq!(json_values(taken), json!([0, null, 20]));
}

#[test]
fn materialized_input_and_shell_bodies_keep_the_eager_path() {
    let mut state = ShellState::new(false);
    install_closure(&mut state, "$it + 1");
    let values = PipelineData::Values(vec![Value::Int(1), Value::Int(2)]);
    let mapped = apply("each", values, &["f"], &mut state).unwrap();
    assert!(!mapped.is_stream());
    assert_eq!(json_values(mapped), json!([2, 3]));
}

#[test]
fn a_failing_lazy_stage_fails_whatever_drains_it() {
    let mut state = ShellState::new(false);
    install_closure(&mut state, "10 / ($it - 3)");
    let (input, count) = bounded_demand(4);
    let mapped = apply("each", input, &["f"], &mut state).unwrap();
    // The fourth row fails: collecting must not present three rows as all.
    assert_eq!(mapped.into_values(), Err(1));
    assert_eq!(
        count.load(Ordering::Relaxed),
        4,
        "nothing read past the error"
    );
}

#[test]
fn cli_lazy_where_over_a_huge_range_returns_promptly() {
    let (out, err, code) = run(
        "range 0..100000000 | where {|n| $n % 7 == 0} | take 3 | to-json",
        "",
    );
    assert_eq!(code, 0, "{err}");
    let parsed: JsonValue = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed, json!([0, 7, 14]));
}

#[test]
fn cli_zip_defers_until_the_following_prefix_consumer_requests_rows() {
    let source = "range 1..3 | each {|n| 1 / ($n - 2)} | zip '[7,8]'";
    for (suffix, expected) in [
        ("take 1", json!([[-1, 7]])),
        (r#"take "$(printf '%s' 1)""#, json!([[-1, 7]])),
        ("first 0", json!([])),
        ("zip '[9,10]' | first 1", json!([[[-1, 7], 9]])),
    ] {
        let (out, err, code) = run(&format!("{source} | {suffix} | to-json"), "");
        assert_eq!(code, 0, "{suffix}: {err}");
        assert_eq!(err, "");
        assert_eq!(serde_json::from_str::<JsonValue>(&out).unwrap(), expected);
    }

    for suffix in ["", " | first 2 | to-json", " | skip 1"] {
        let (out, err, code) = run(&format!("{source}{suffix}"), "");
        assert_eq!(code, 1, "{suffix}: {err}");
        assert!(out.is_empty(), "{suffix}: {out}");
        assert!(err.contains("division by zero"), "{suffix}: {err}");
    }
}

#[test]
fn cli_zip_preserves_materialized_native_output() {
    for (script, expected) in [
        ("range 1..2 | zip '[]'", ""),
        ("range 1..2 | zip '[7]'", "1\n7\n"),
        ("range 1..2 | zip '[7,8]'", "[1, 7]\n[2, 8]\n"),
        ("range 1..2 | zip '[7,8]' | skip 1", "2\n8\n"),
    ] {
        let (out, err, code) = run(script, "");
        assert_eq!(code, 0, "{script}: {err}");
        assert_eq!(err, "");
        assert_eq!(out, expected, "{script}");
    }
}

#[test]
fn cli_merge_reads_only_the_requested_stdin_prefix() {
    for suffix in [
        r#"'[{"b":2}]'"#,
        r#"'{"b":2}' | first 1"#,
        r#"'{}' | merge '[{"b":2},{}]' | take 1"#,
    ] {
        let script = format!(
            "from-ndjson --strict | merge {suffix} | to-json; IFS= read -r rest; echo \"$rest\""
        );
        let (out, err, code) = run(&script, "{\"a\":1}\ninvalid\n");
        assert_eq!(code, 0, "{suffix}: {err}");
        assert_eq!(err, "", "{suffix}");
        let json = out.strip_suffix("invalid\n").expect("unread second line");
        assert_eq!(
            serde_json::from_str::<JsonValue>(json).unwrap(),
            json!([{"a":1,"b":2}])
        );
    }
}

#[test]
fn cli_merge_materializes_borrowed_stdin_before_dynamic_merge_arguments() {
    let (out, err, code) = run(
        r#"from-ndjson --strict | merge '[{}]' | merge "$(IFS= read -r rest; printf '%s' "$rest")" | to-json"#,
        "{\"a\":1}\n{\"b\":2}\n",
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(err, "");
    assert_eq!(
        serde_json::from_str::<JsonValue>(&out).unwrap(),
        json!([{"a":1,"b":2}])
    );
}

#[test]
fn cli_zip_materializes_borrowed_stdin_before_a_command_substitution_reads() {
    let (out, err, code) = run(
        r#"from-ndjson --strict | zip '[7,8]' | take "$(IFS= read -r rest; printf '%s' "$rest")" | to-json"#,
        "1\n2\n1\n4\n",
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(err, "");
    assert_eq!(
        serde_json::from_str::<JsonValue>(&out).unwrap(),
        json!([[1, 7]])
    );
}

#[test]
fn cli_stream_error_prints_rows_before_it_then_fails_with_a_message() {
    let (out, err, code) = run("range 0..5 | each {|x| 10 / (3 - $x)}", "");
    assert_eq!(out, "3.3333333333333335\n5\n10\n");
    assert!(err.contains("division by zero"), "{err}");
    assert_eq!(code, 1);
}

#[test]
fn cli_aggregates_over_a_failed_stream_are_not_reported_as_results() {
    let (out, err, code) = run("range 0..5 | each {|x| 10 / (3 - $x)} | count", "");
    assert_eq!(out, "");
    assert!(err.contains("division by zero"), "{err}");
    assert_eq!(code, 1);
}

#[test]
fn cli_eager_closure_errors_are_no_longer_silent() {
    let (out, err, code) = run(r#"echo "[1,0]" | from-json | each {|x| 10 / $x}"#, "");
    assert_eq!(out, "");
    assert!(err.contains("division by zero"), "{err}");
    assert_eq!(code, 1);
}

#[test]
fn cli_try_catches_a_lazy_stage_failure_without_printing_it() {
    let (out, err, code) = run(
        "try {|| range 0..5 | each {|x| 10 / (3 - $x)} } catch {|e| $e.msg}",
        "",
    );
    assert_eq!(out, "division by zero\n");
    assert_eq!(err, "");
    assert_eq!(code, 0);
}

#[test]
fn cli_a_failure_does_not_leak_into_the_next_command() {
    let (out, _, code) = run(
        "range 0..5 | each {|x| 1 / ($x - 1)} | take 1; range 1..3 | count",
        "",
    );
    assert_eq!(out, "-1\n3\n");
    assert_eq!(code, 0);
}

#[test]
fn cli_from_ndjson_skips_malformed_lines_by_default() {
    let (out, _, code) = run(
        "from-ndjson | length",
        "{\"a\":1}\nnot json\n\n{\"a\":3}\r\n",
    );
    assert_eq!((out.as_str(), code), ("2\n", 0));
}

#[test]
fn cli_from_ndjson_strict_names_the_bad_line_and_fails() {
    let (out, err, code) = run(
        "from-ndjson --strict | to-json",
        "{\"a\":1}\n\n{\"a\":2}\nnot json\n{\"a\":3}\n",
    );
    assert_eq!(out, "");
    assert!(
        err.contains("from-ndjson: line 4, column 2: invalid JSON"),
        "{err}"
    );
    assert!(!err.contains("at line 1"), "{err}");
    assert_eq!(code, 1);
}

#[test]
fn cli_from_ndjson_strict_stays_lazy_before_the_bad_line() {
    let (out, err, code) = run(
        "from-ndjson --strict | take 1 | to-json",
        "{\"a\":1}\nnot json\n",
    );
    assert_eq!(code, 0, "{err}");
    let parsed: JsonValue = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed, json!([{"a": 1}]));
}

#[test]
fn cli_bound_closures_finish_ndjson_prefixes_before_eof() {
    use std::io::{Read, Write};
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    for (pipeline, input, expected) in [
        ("where predicate", "0\n2\nleftover\n", json!([2])),
        ("each mapper", "0\n2\nleftover\n", json!([3])),
        (
            "each -k mapper ignored --keep-empty",
            "0\nleftover\n",
            json!([null]),
        ),
    ] {
        let script = format!(
            r#"
            let threshold = 1
            let predicate = {{|n| $n > $threshold}}
            let mapper = {{|n| if $n == 0 {{ null }} else {{ $n + $threshold }} }}
            let threshold = 99
            from-ndjson --strict | {pipeline} | take 1 | to-json
            IFS= read -r tail
            printf '<%s>\n' "$tail"
            "#
        );
        let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &script])
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let (sender, receiver) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut output = String::new();
            let _ = sender.send(stdout.read_to_string(&mut output).map(|_| output));
        });

        stdin.write_all(input.as_bytes()).unwrap();
        let output = receiver.recv_timeout(Duration::from_secs(10));
        drop(stdin);
        if output.is_err() {
            let _ = child.kill();
        }
        let status = child.wait_with_output().unwrap();
        reader.join().unwrap();
        let output = output
            .unwrap_or_else(|error| panic!("{pipeline} did not finish before EOF: {error}"))
            .unwrap();

        assert!(status.status.success(), "{pipeline}: {status:?}");
        assert!(status.stderr.is_empty(), "{pipeline}: {status:?}");
        assert_eq!(
            output,
            format!(
                "{}\n<leftover>\n",
                serde_json::to_string_pretty(&expected).unwrap()
            ),
            "{pipeline}"
        );
    }
}

#[test]
fn cli_from_ndjson_checks_utf8_only_when_it_reads_each_row() {
    let input = b"\"caf\xc3\xa9\"\r\n\r\n\"a\xc3\xa9\xffb\"\r\n\"literal \xef\xbf\xbd\"\n";

    let (out, err, code) = run("from-ndjson --strict | to-json", input);
    assert_eq!(code, 1, "{err}");
    assert!(out.is_empty(), "{out}");
    assert!(
        err.contains("from-ndjson: line 3, column 5: invalid UTF-8"),
        "{err}"
    );

    for (script, expected) in [
        ("from-ndjson | to-json", json!(["café", "literal �"])),
        ("from-ndjson --strict | take 1 | to-json", json!(["café"])),
    ] {
        let (out, err, code) = run(script, input);
        assert_eq!(code, 0, "{err}");
        assert!(err.is_empty(), "{err}");
        assert_eq!(serde_json::from_str::<JsonValue>(&out).unwrap(), expected);
    }
}

#[test]
fn cli_from_ndjson_rejects_unknown_options() {
    // Keep a reader alive even when validation finishes before the parent
    // writes to the pipe. An invalid invocation must leave the row untouched.
    let (out, err, code) = run(
        r#"from-ndjson --bogus; result=$?; IFS= read -r line; echo "$line"; exit "$result""#,
        "{}\n",
    );
    assert_eq!(out, "{}\n");
    assert!(err.contains("unknown option"), "{err}");
    assert_eq!(code, 2);
}

#[test]
fn first_row_projections_leave_unread_stdin_and_keep_errors_at_the_source() {
    for (stage, expected) in [
        ("columns", json!(["z", "a"])),
        ("values", json!([2, null])),
        ("merge '[{},{}]' | columns", json!(["z", "a"])),
        ("zip '[3,4]' | values", json!([{"z":2, "a":null}, 3])),
    ] {
        let script =
            format!(r#"from-ndjson --strict | {stage} | to-json; IFS= read -r rest; echo "$rest""#);
        let (out, err, code) = run(&script, "{\"z\":2,\"a\":null}\ninvalid\n");
        assert_eq!((err.as_str(), code), ("", 0), "{script}");
        let result = out.strip_suffix("invalid\n").expect("unread second row");
        assert_eq!(serde_json::from_str::<JsonValue>(result).unwrap(), expected);
    }

    for stage in ["columns", "values"] {
        let script =
            format!(r#"from-ndjson --strict | {stage} | to-json; echo "${{PIPESTATUS[@]}}""#);
        let (out, err, _) = run(&script, "invalid\n");
        assert!(err.contains("from-ndjson: line 1"), "{stage}: {err}");
        assert_eq!(out, "1 1 1\n", "{stage}");
    }
}

#[test]
fn first_row_projections_keep_document_validation_and_row_shapes() {
    for (doc, stage, expected) in [
        ("[]", "columns", json!([])),
        ("[]", "values", json!([null])),
        ("[42,7]", "values", json!([42])),
        ("[[3,null],[]]", "values", json!([3, null])),
        (
            r#"[{"z":1,"a":null,"z":[2]},{}]"#,
            "values",
            json!([[2], null]),
        ),
        (
            r#"[{"z":1,"a":null,"z":[2]},{}]"#,
            "columns",
            json!(["z", "a"]),
        ),
        (
            r#"[{"n":1},{"n":3,"b":2},{"n":3}]"#,
            "sort-by -r n | values",
            json!([3, 2]),
        ),
        (
            r#"[{"n":1},{"n":3,"b":2},{"n":3}]"#,
            "sort-by n | skip 1 | columns",
            json!(["n", "b"]),
        ),
    ] {
        let script = format!("from-json | {stage} | to-json");
        let (out, err, code) = run(&script, doc);
        assert_eq!((err.as_str(), code), ("", 0), "{script}");
        assert_eq!(serde_json::from_str::<JsonValue>(&out).unwrap(), expected);
    }
    for stage in ["columns", "values"] {
        let script = format!("from-json | {stage} | to-json");
        let (out, err, code) = run(&script, r#"[{"a":1}, invalid]"#);
        assert_eq!(code, 1);
        assert!(out.is_empty() && !err.is_empty(), "{stage}: {out} {err}");
    }
}
