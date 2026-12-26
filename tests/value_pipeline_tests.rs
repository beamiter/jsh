/// Phase 5a — typed-value pipeline tests.
///
/// These exercise the in-process value-aware pipeline path: from-json, where,
/// select, sort-by, to-json, to-table, count, math. Tests run an `jsh -c ...`
/// subprocess, capture stdout, and assert against expected JSON / table.
use std::io::Write;
use std::process::{Command, Stdio};

fn jsh_bin() -> String {
    // CARGO_BIN_EXE_<name> is populated by Cargo for integration tests.
    env!("CARGO_BIN_EXE_jsh").to_string()
}

fn run(script: &str, stdin: &str) -> (String, String, i32) {
    let mut child = Command::new(jsh_bin())
        .arg("-c")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jsh");
    if !stdin.is_empty() {
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().expect("wait");
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

#[test]
fn strict_get_peeks_only_when_the_first_matching_field_is_missing() {
    let tail = r#"| where p -gt 0 | get score | first | to-ndjson
echo status "$?" "${PIPESTATUS[*]}"
IFS= read -r tail
echo "tail=<$tail>""#;
    let ndjson = "from-ndjson --strict";
    let missing = "jsh: get: path 'score' not found, did you mean 'socre'?\n";
    for (reader, input, stdout, stderr) in [
        (
            ndjson,
            "{\"p\":1,\"socre\":2}\n{\"p\":0}\n{\nsentinel\n",
            "status 1 1 1 1 1 1\ntail=<sentinel>\n",
            "jsh: from-ndjson: line 3, column 1: invalid JSON: EOF while parsing an object\n",
        ),
        (
            ndjson,
            "{\"p\":1,\"socre\":2}\n{\"p\":0}\n",
            "status 1 0 0 1 1 1\ntail=<>\n",
            missing,
        ),
        (
            ndjson,
            "{\"p\":1,\"score\":null}\n{\nsentinel\n",
            "null\nstatus 0 0 0 0 0 0\ntail=<{>\n",
            "",
        ),
        (
            ndjson,
            "{\"p\":1}\n{\"p\":0}\n{\"p\":1,\"score\":7}\nsentinel\n",
            "null\nstatus 0 0 0 0 0 0\ntail=<sentinel>\n",
            "",
        ),
        (
            "from-csv",
            "p,score\n1\n0,8\n",
            "\"\"\nstatus 0 0 0 0 0 0\ntail=<0,8>\n",
            "",
        ),
        (
            "from-csv",
            "p,socre\n1,2\n0,8\n",
            "status 1 0 0 1 1 1\ntail=<>\n",
            missing,
        ),
        (
            "from-csv",
            "p,socre\n1,2\n0,8\n1,3\nsentinel\n",
            "null\nstatus 0 0 0 0 0 0\ntail=<sentinel>\n",
            "",
        ),
    ] {
        let (out, err, code) = run(&format!("{reader} {tail}"), input);
        assert_eq!(code, 0, "{input}: {err}");
        assert_eq!(err, stderr, "{input}");
        assert_eq!(out, stdout, "{input}");
    }
    // The peeked cell is already projected. Its own score field must not
    // make the next get pull apply the projection a second time.
    let rows = concat!(
        "{\"p\":1}\n{\"p\":0}\n",
        "{\"p\":2,\"score\":{\"score\":8}}\nsentinel\n"
    );
    let two = tail.replace("first |", "first 2 |");
    let (out, err, code) = run(&format!("{ndjson} {two}"), rows);
    assert_eq!(code, 0, "{err}");
    assert!(err.is_empty(), "{err}");
    assert_eq!(
        out,
        "null\n{\"score\":8}\nstatus 0 0 0 0 0 0\ntail=<sentinel>\n"
    );
}

#[test]
fn from_json_where_select_to_json() {
    let script = r#"echo '[{"name":"a","age":20},{"name":"b","age":40},{"name":"c","age":50}]' | from-json | where age -gt 30 | select name | to-json"#;
    let (out, err, code) = run(script, "");
    assert_eq!(code, 0, "stderr: {}", err);
    let parsed: serde_json::Value = serde_json::from_str(out.trim()).expect("valid JSON");
    let expected: serde_json::Value =
        serde_json::from_str(r#"[{"name":"b"},{"name":"c"}]"#).unwrap();
    assert_eq!(parsed, expected);
}

#[test]
fn from_json_to_table_renders_columns() {
    let script = r#"echo '[{"a":1,"b":"xx"},{"a":22,"b":"y"}]' | from-json | to-table"#;
    let (out, _err, code) = run(script, "");
    assert_eq!(code, 0);
    assert!(out.contains("a "), "missing header `a`: {:?}", out);
    assert!(out.contains("22"), "missing row value: {:?}", out);
    assert!(out.contains("--"), "missing separator: {:?}", out);
}

#[test]
fn record_key_order_preserved() {
    // Insertion order b, a, c must round-trip exactly.
    let script = r#"echo '[{"b":1,"a":2,"c":3}]' | from-json | to-json"#;
    let (out, _err, code) = run(script, "");
    assert_eq!(code, 0);
    let idx_b = out.find("\"b\"").expect("b");
    let idx_a = out.find("\"a\"").expect("a");
    let idx_c = out.find("\"c\"").expect("c");
    assert!(idx_b < idx_a && idx_a < idx_c, "key order lost: {}", out);
}

#[test]
fn sort_by_reverse() {
    let script = r#"echo '[{"n":3},{"n":1},{"n":2}]' | from-json | sort-by n -r | to-json"#;
    let (out, _err, code) = run(script, "");
    assert_eq!(code, 0);
    let parsed: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let expected: serde_json::Value = serde_json::from_str(r#"[{"n":3},{"n":2},{"n":1}]"#).unwrap();
    assert_eq!(parsed, expected);
}

#[test]
fn math_avg() {
    let script = r#"echo '[{"x":2},{"x":4},{"x":6}]' | from-json | math avg x"#;
    let (out, _err, code) = run(script, "");
    assert_eq!(code, 0);
    assert_eq!(out.trim(), "4");
}

#[test]
fn count_returns_int() {
    let script = r#"echo '[{},{},{},{}]' | from-json | count"#;
    let (out, _err, code) = run(script, "");
    assert_eq!(code, 0);
    assert_eq!(out.trim(), "4");
}

#[test]
fn external_then_value_aware_uses_fork_boundary() {
    // `echo` is external (well, builtin printed via fork in pipelines), feeds
    // into from-json which is value-aware. The boundary must serialize.
    let script = r#"echo '[{"k":1}]' | from-json | to-json"#;
    let (out, _err, code) = run(script, "");
    assert_eq!(code, 0);
    let parsed: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(parsed, serde_json::json!([{"k": 1}]));
}

#[test]
fn first_and_last() {
    let script_first =
        r#"echo '[{"i":1},{"i":2},{"i":3},{"i":4}]' | from-json | first 2 | to-json"#;
    let (out, _, code) = run(script_first, "");
    assert_eq!(code, 0);
    let parsed: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(parsed, serde_json::json!([{"i":1},{"i":2}]));

    let script_last = r#"echo '[{"i":1},{"i":2},{"i":3},{"i":4}]' | from-json | last 2 | to-json"#;
    let (out, _, code) = run(script_last, "");
    assert_eq!(code, 0);
    let parsed: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(parsed, serde_json::json!([{"i":3},{"i":4}]));
}

#[test]
fn group_by_field() {
    let script = r#"echo '[{"t":"a","v":1},{"t":"b","v":2},{"t":"a","v":3}]' | from-json | group-by t | to-json"#;
    let (out, _, code) = run(script, "");
    assert_eq!(code, 0);
    let parsed: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let expected: serde_json::Value = serde_json::json!([{
        "a": [{"t":"a","v":1},{"t":"a","v":3}],
        "b": [{"t":"b","v":2}]
    }]);
    assert_eq!(parsed, expected);
}

#[test]
fn integer_field_totals_survive_refills_and_a_float_between_runs() {
    // Each integer run exceeds both the read window and an i64 subtotal.
    // Converting either to f64 before cancellation loses the low bits.
    let left = "{\"n\":9007199254740993}\n".repeat(8192);
    let right = "{\"n\":0,\"n\":-9007199254740991}\r\n".repeat(8192);
    let mut data = format!("{left}{{\"n\":null}}\n{{}}\n{right}");
    for (sum, mean) in [("16384\n", "1\n"), ("16386\n", "1\n")] {
        for (op, expected) in [("sum", sum), ("avg", mean)] {
            let query = format!("from-ndjson --strict | math {op} n");
            assert_eq!(run(&query, &data), (expected.to_owned(), String::new(), 0));
        }
        data = format!("{left}{{\"n\":0.25}}\n{{\"n\":1.75}}\n{right}");
    }
    data.push_str("{bad}\n");
    let (out, err, status) = run("from-ndjson --strict | math sum n", &data);
    assert_eq!((out.as_str(), status), ("", 1));
    assert!(err.contains("line 16387,"), "{err}");
}

#[test]
fn one_shot_numeric_streams_match_the_stateful_pipeline() {
    // Adding a second command forces normal shell execution. The one-shot
    // path must preserve source and math diagnostics, including their order.
    let rows = "{\"p\":1,\"n\":7,\"n\":9}\r\n{\"p\":0,\"n\":1}\n{\"p\":2,\"n\":null}\n";
    for (query, input, status, stdout) in [
        (
            "from-ndjson --strict | where p -gt 0 | math sum n",
            rows,
            0,
            "9\n",
        ),
        ("from-ndjson | where p -ge 1 | count", rows, 0, "2\n"),
        ("from-ndjson --strict | length", "", 0, "0\n"),
        ("from-ndjson --strict | math sum", "1\n3\n", 0, "4\n"),
        ("from-ndjson | math avg n", rows, 0, "5\n"),
        (
            "from-csv | where p = 'yes' | math sum n",
            "p,n\nyes,8\nno,3\n",
            0,
            "8\n",
        ),
        (
            "from-json --stream | math max n",
            r#"[{"n":1},{"n":4}]"#,
            0,
            "4\n",
        ),
        ("from-ndjson | math sum missing", rows, 1, ""),
        ("from-ndjson | math sum", "9223372036854775807\n1\n", 1, ""),
        (
            "from-ndjson --strict | math sum",
            "9223372036854775807\n1\n{\n",
            1,
            "",
        ),
        (
            "from-ndjson --strict | where p -gt 0 | math sum n",
            "{\"p\":1,\"n\":9}\n{\"p\":0,}\n",
            1,
            "",
        ),
    ] {
        let actual = run(query, input);
        assert_eq!(actual, run(&format!(":; {query}"), input), "{query}");
        assert_eq!(actual.0, stdout, "{query}");
        assert_eq!(actual.2, status, "{query}");
    }
}

#[test]
fn one_shot_candidates_keep_shell_effects_and_fallbacks() {
    let rows = "{\"n\":5}\n";
    for (query, expected) in [
        ("from-ndjson | math sum \"$(printf n)\"", "5\n"),
        (
            "! from-ndjson | math sum n || echo inverted",
            "5\ninverted\n",
        ),
        ("from-ndjson | math sum n; echo status=$?", "5\nstatus=0\n"),
        ("from-ndjson | math sum n | to-json", "[\n  5\n]\n"),
        (
            "math() { echo override; }; from-ndjson | math sum n",
            "override\n",
        ),
        ("from-ndjson | where n -ge 1 | get n | math sum", "5\n"),
    ] {
        let (stdout, stderr, status) = run(query, rows);
        assert_eq!(stdout, expected, "{query}: {stderr}");
        assert_eq!(status, 0, "{query}: {stderr}");
    }
}
