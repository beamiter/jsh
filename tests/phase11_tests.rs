/// Phase 11 — sort/to-csv/chunks/window/split-by + encode/decode (base64/hex).
use std::io::Write;
use std::process::{Command, Stdio};

fn jsh_bin() -> String {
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
        .expect("spawn");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let out = child.wait_with_output().expect("wait");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

fn squash(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

// ---------------------------------------------------------------------------
// 11a — sort / to-csv / chunks / window / split-by
// ---------------------------------------------------------------------------

#[test]
fn sort_ascending_numeric() {
    let (out, _, _) = run("from-json | sort | to-json", "[3, 1, 4, 1, 5, 9, 2, 6]");
    assert_eq!(squash(&out), "[1,1,2,3,4,5,6,9]");
}

#[test]
fn sort_descending_flag() {
    let (out, _, _) = run("from-json | sort -r | to-json", "[3, 1, 4, 1, 5]");
    assert_eq!(squash(&out), "[5,4,3,1,1]");
}

#[test]
fn sort_strings() {
    let (out, _, _) = run(
        "from-json | sort | to-json",
        r#"["banana", "apple", "cherry"]"#,
    );
    assert_eq!(squash(&out), r#"["apple","banana","cherry"]"#);
}

#[test]
fn to_csv_basic() {
    let (out, _, _) = run("from-json | to-csv", r#"[{"a":1,"b":"x"},{"a":2,"b":"y"}]"#);
    let lines: Vec<&str> = out.trim().lines().collect();
    assert_eq!(lines, vec!["a,b", "1,x", "2,y"]);
}

#[test]
fn to_csv_quotes_comma_and_quote() {
    let (out, _, _) = run(
        "from-json | to-csv",
        r#"[{"a":"x,y","b":"he said \"hi\""}]"#,
    );
    assert!(out.contains("\"x,y\""));
    assert!(out.contains("\"he said \"\"hi\"\"\""));
}

#[test]
fn csv_round_trip_preserves_multiline_and_empty_cells() {
    let records = serde_json::json!([
        {" note\r\nheading ": " first\r\nsecond, \"quoted\"\nthird\r  "},
        {" note\r\nheading ": ""},
        {" note\r\nheading ": "  "}
    ]);
    let (out, err, status) = run(
        "from-json | to-csv | from-csv | to-json",
        &records.to_string(),
    );
    assert_eq!(status, 0, "{err}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap(),
        records
    );
}

#[test]
fn csv_import_reads_logical_records_and_keeps_exact_integer_types() {
    let csv = concat!(
        "\u{feff}id,description\r\n",
        "1,  \"first\r\nsecond\"  \r\n",
        "9223372036854775807, trailing "
    );
    for command in ["from-csv | to-json", "builtin from-csv"] {
        let (out, err, status) = run(command, csv);
        assert_eq!(status, 0, "{command}: {err}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&out).unwrap(),
            serde_json::json!([
                {"id": 1, "description": "first\r\nsecond"},
                {"id": i64::MAX, "description": "trailing"}
            ])
        );
    }
}

#[test]
fn csv_import_does_not_publish_partial_records_after_a_quote_error() {
    for (csv, error) in [
        ("a\ncorrect\n\"missing\nquote", "unterminated quoted field"),
        ("a\ncorrect\n\"finished\"junk", "expected a delimiter"),
        (
            "a\ncorrect\nunquoted\"misplaced\"",
            "quote inside an unquoted field",
        ),
    ] {
        for command in ["from-csv | to-json", "builtin from-csv"] {
            let (out, err, status) = run(command, csv);
            assert_eq!(status, 1);
            assert!(out.is_empty(), "{out}");
            assert!(err.contains(&format!("record 3: {error}")), "{err}");
        }
    }
}

#[test]
fn csv_import_rejects_columns_that_cannot_be_represented_in_records() {
    for (csv, message) in [
        (
            "id,  \"id\" ,name\r\n1,2,target\r\n",
            "record 1: duplicate column \"id\"",
        ),
        (
            "id,name\r\n1,\"line\r\ncontinued\"\r\n2,kept,lost\r\n",
            "record 3: expected at most 2 fields, found 3",
        ),
    ] {
        for command in ["from-csv | to-json", "cat | from-csv | to-json"] {
            let (out, err, code) = run(command, csv);
            assert_eq!(code, 1, "{command}: {err}");
            assert!(out.is_empty(), "{out}");
            assert!(err.contains(message), "{err}");
        }
    }

    let (out, err, code) = run("from-csv | to-json", "id,name\r\n7\r\n");
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap(),
        serde_json::json!([{"id": 7, "name": ""}])
    );
}

#[test]
fn chunks_size_3() {
    let (out, _, _) = run("from-json | chunks 3 | to-json", "[1,2,3,4,5,6,7]");
    assert_eq!(squash(&out), "[[1,2,3],[4,5,6],[7]]");
}

#[test]
fn window_default_stride_1() {
    let (out, _, _) = run("from-json | window 3 | to-json", "[1,2,3,4,5]");
    assert_eq!(squash(&out), "[[1,2,3],[2,3,4],[3,4,5]]");
}

#[test]
fn window_custom_stride() {
    let (out, _, _) = run(
        "from-json | window 3 --stride 2 | to-json",
        "[1,2,3,4,5,6,7]",
    );
    assert_eq!(squash(&out), "[[1,2,3],[3,4,5],[5,6,7]]");
}

#[test]
fn split_by_field() {
    let (out, _, _) = run(
        "from-json | split-by k | to-json",
        r#"[{"k":"a","v":1},{"k":"b","v":2},{"k":"a","v":3}]"#,
    );
    // One Record output with keys "a" and "b".
    assert!(out.contains("\"a\":"));
    assert!(out.contains("\"b\":"));
    assert!(out.contains("\"v\": 3"));
}

// ---------------------------------------------------------------------------
// 11b — encode / decode (base64, hex)
// ---------------------------------------------------------------------------

#[test]
fn encode_base64_basic() {
    let (out, _, _) = run("printf 'hello world' | encode base64", "");
    assert_eq!(out.trim(), "aGVsbG8gd29ybGQ=");
}

#[test]
fn encode_base64_padding_variants() {
    let (out1, _, _) = run("printf 'a' | encode base64", "");
    assert_eq!(out1.trim(), "YQ==");
    let (out2, _, _) = run("printf 'ab' | encode base64", "");
    assert_eq!(out2.trim(), "YWI=");
    let (out3, _, _) = run("printf 'abc' | encode base64", "");
    assert_eq!(out3.trim(), "YWJj");
}

#[test]
fn decode_base64_basic() {
    let (out, _, _) = run("echo 'aGVsbG8gd29ybGQ=' | decode base64", "");
    assert_eq!(out.trim(), "hello world");
}

#[test]
fn base64_roundtrip() {
    let (out, _, _) = run("printf 'Phase 11!' | encode base64 | decode base64", "");
    assert_eq!(out.trim(), "Phase 11!");
}

#[test]
fn encode_hex_basic() {
    let (out, _, _) = run("printf 'hi' | encode hex", "");
    assert_eq!(out.trim(), "6869");
}

#[test]
fn decode_hex_basic() {
    let (out, _, _) = run("echo '6869' | decode hex", "");
    assert_eq!(out.trim(), "hi");
}

#[test]
fn hex_roundtrip() {
    let (out, _, _) = run("printf 'abc' | encode hex | decode hex", "");
    assert_eq!(out.trim(), "abc");
}

#[test]
fn decode_hex_uppercase_text() {
    // ASCII-text payload survives the fork boundary as String (vs. Binary,
    // which would be base64-recoded by the JSON serializer).
    let (out, _, _) = run("echo '68656c6c6f' | decode hex", "");
    assert_eq!(out.trim(), "hello");
}
