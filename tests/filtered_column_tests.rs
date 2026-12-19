//! Filtering and projecting a column must preserve values, source errors and
//! the evaluation order of later stages for both file and standard input.
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

fn check(source: &str, input: &str, stages: &str, stdout: &str, stderr: &str) {
    check_bytes(source, input.as_bytes(), stages, stdout, stderr);
}

fn check_bytes(source: &str, input: &[u8], stages: &str, stdout: &str, stderr: &str) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("rows"), input).unwrap();
    for (file, stdin) in [("", input), (" rows", &[][..])] {
        let script = format!(r#"{source}{file} | {stages}; echo status "$?" "${{PIPESTATUS[*]}}""#);
        let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &script])
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env_remove("JSH_SESSION_ID")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin).unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success(), "{script}: {result:?}");
        assert_eq!(String::from_utf8_lossy(&result.stderr), stderr, "{script}");
        assert_eq!(String::from_utf8_lossy(&result.stdout), stdout, "{script}");
    }
}

fn check_json(lines: &str, stages: &str, expected: &str) {
    let array = format!("[{}]", lines.lines().collect::<Vec<_>>().join(","));
    for source in ["from-json", "from-json --stream"] {
        check(source, &array, stages, expected, "");
    }
    check("from-ndjson --strict", lines, stages, expected, "");
}

#[test]
fn json_columns_use_the_last_decoded_key_and_distinguish_null_from_missing() {
    let rows = r#"{"n":4,"n":6}
{"\u006e":8}
{"n":99,"\u006e":3}
{"n":null}
{"other":{"n":9}}
{}
true
9
null
{"n":"7"}
{"n":[12]}
{"n":false}
{"n":{"n":5}}"#;
    check_json(
        rows,
        "where n != x | get n | to-ndjson",
        "6\n8\n3\nnull\n\"7\"\n[12]\nfalse\n{\"n\":5}\nstatus 0 0 0 0 0\n",
    );
    check_json(
        rows,
        "where n == '' | get n | to-ndjson",
        "null\nstatus 0 0 0 0 0\n",
    );
}

#[test]
fn csv_short_records_keep_the_same_empty_value_as_blank_cells() {
    let csv =
        "id,n,label\r\n1,3,a\r\n2\r\n3,,c\r\n4,\"2\",d\r\n\"5\r\n5\",\"-1\",e\r\n6,\"a,b\",g\r\n";
    check(
        "from-csv",
        csv,
        "where n != x | get n | to-ndjson",
        "3\n\"\"\n\"\"\n2\n-1\n\"a,b\"\nstatus 0 0 0 0 0\n",
        "",
    );
    check(
        "from-csv",
        csv,
        "where n == '' | get n | to-ndjson",
        "\"\"\n\"\"\nstatus 0 0 0 0 0\n",
        "",
    );
}

#[test]
fn streaming_errors_follow_emitted_rows_but_document_errors_precede_output() {
    let ndjson = "{\"n\":2}\n{\"n\":4}\nbad\n";
    let array = r#"[{"n":2},{"n":4},]"#;
    let stages = "where n -gt 1 | get n | to-ndjson";
    check(
        "from-ndjson",
        ndjson,
        stages,
        "2\n4\nstatus 0 0 0 0 0\n",
        "",
    );
    check(
        "from-json",
        array,
        stages,
        "status 1 1 1 1 1\n",
        "jsh: cannot parse pipeline input as JSON: trailing comma at line 1 column 18\n",
    );
    for (source, data, error) in [
        (
            "from-ndjson --strict",
            ndjson,
            "jsh: from-ndjson: line 3, column 1: invalid JSON: expected value\n",
        ),
        (
            "from-json --stream",
            array,
            "jsh: from-json: array element 3: trailing comma in array\n",
        ),
        (
            "from-csv",
            "n,x\n2,r\n4,z\n5,\"oops",
            "jsh: from-csv: record 4: unterminated quoted field\n",
        ),
    ] {
        check(source, data, stages, "2\n4\nstatus 1 1 1 1 1\n", error);
        check(
            source,
            data,
            "where n -gt 1 | get n | math sum",
            "status 1 1 1 1 1\n",
            error,
        );
        check(
            source,
            data,
            "where n -gt 1 | get n | take 1 | to-ndjson",
            "2\nstatus 0 0 0 0 0 0\n",
            "",
        );
    }
}

#[test]
fn ndjson_projections_validate_the_whole_line_before_using_a_compact_prefix() {
    let prefix = concat!(
        "{\"n\":1,\"x\":null}\r\n",
        " \u{2003}\r\n",
        "{\"n\":2,\"x\":\"水\"}\r\n",
        "{\"n\":3,\"x\":[{\"n\":99}]}\t\r\n",
        "{\"n\":4,\"\\u006e\":5}\r\n",
    )
    .as_bytes();
    let last = br#"{"n":7}"#.as_slice();
    let bad_lines: [(&[u8], usize, &str); 3] = [
        // The filter would discard this row, but its ignored field is invalid.
        (b"{\"n\":0,\"x\":\"\xff\"}\r\n", 13, "invalid UTF-8"),
        (
            b"{\"n\":100}garbage\r\n",
            10,
            "invalid JSON: trailing characters",
        ),
        // UTF-8 validation takes precedence even over an earlier syntax error.
        (b"{\"n\":100}x\xff\r\n", 11, "invalid UTF-8"),
    ];
    let clean = [prefix, last].concat();
    let mut mixed = prefix.to_vec();
    for (line, _, _) in bad_lines {
        mixed.extend_from_slice(line);
    }
    mixed.extend_from_slice(last);
    for (stages, success, failure) in [
        ("count", "5\nstatus 0 0 0\n", "status 1 1 1\n"),
        ("math sum n", "18\nstatus 0 0 0\n", "status 1 1 1\n"),
        (
            "where n -gt 2 | get n | math sum",
            "15\nstatus 0 0 0 0 0\n",
            "status 1 1 1 1 1\n",
        ),
    ] {
        check_bytes("from-ndjson --strict", &clean, stages, success, "");
        check_bytes("from-ndjson", &mixed, stages, success, "");
        for (line, column, detail) in bad_lines {
            check_bytes(
                "from-ndjson --strict",
                &[prefix, line, last].concat(),
                stages,
                failure,
                &format!("jsh: from-ndjson: line 6, column {column}: {detail}\n"),
            );
        }
    }
}

#[test]
fn filtering_survives_empty_batches_and_keys_after_a_large_skipped_value() {
    let mut rows = String::from("{\"n\":2}\n");
    rows.push_str(&"{\"n\":0}\n".repeat(4097));
    rows.push_str(r#"{"n":1,"junk":""#);
    rows.push_str(&"界".repeat(30_000));
    rows.push_str(
        r#"","\u006e":12}
{"n":4}
{"n":7}"#,
    );
    check_json(
        &rows,
        "where n -gt 1 | get n | last 3 | math sum",
        "23\nstatus 0 0 0 0 0 0\n",
    );
}

#[test]
fn different_or_computed_columns_keep_singleton_errors_and_expand_once() {
    let rows = r#"[{"n":1,"x":6},{"n":5,"x":1}]"#;
    for (source, input) in [
        ("from-json", rows),
        ("from-json --stream", rows),
        (
            "from-ndjson --strict",
            "{\"n\":1,\"x\":6}\n{\"n\":5,\"x\":1}\n",
        ),
        ("from-csv", "n,x\n1,6\n5,1\n"),
    ] {
        let prefix = if source == "from-json" { "" } else { "jsh: " };
        check(
            source,
            input,
            "where n -gt 1 | get other | to-ndjson",
            "status 1 0 0 1 1\n",
            &format!("{prefix}get: path 'other' not found\n"),
        );
        check(
            source,
            input,
            r#"where n -gt "$(printf w >&2; printf 1)" | get n | math sum"#,
            "5\nstatus 0 0 0 0 0\n",
            "w",
        );
        check(
            source,
            input,
            r#"where n -gt 1 | get "$(printf g >&2; printf x)" | to-ndjson"#,
            "1\nstatus 0 0 0 0 0\n",
            "g",
        );
    }
}

#[test]
fn filtered_document_keeps_aggregates_when_a_late_row_requires_full_json() {
    let input = r#"[{"n":1},{"n":null},{"x":4},{"n":true},{"n":"003"},{"n":7},{"n":{"k":2}},{"\u006e":11}]"#;
    for (consumer, answer) in [
        ("math sum", 23),
        ("math median", 3),
        ("math sum k", 2),
        ("count", 7),
    ] {
        check(
            "from-json",
            input,
            &format!("where n != x | get n | {consumer}"),
            &format!("{answer}\nstatus 0 0 0 0 0\n"),
            "",
        );
    }
    check(
        "from-json",
        input,
        "where n == x | get n | math sum",
        "status 1 0 0 0 1\n",
        "math: no numeric values\n",
    );
}
