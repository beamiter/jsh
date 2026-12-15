//! Document-mode reductions must validate the entire JSON input before the
//! consumer runs, including when a second line changes an array into NDJSON.
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn run(dir: &Path, pipeline: &str, input: &[u8]) -> (String, String) {
    let script = format!(r#"{pipeline}; echo status "$?" "${{PIPESTATUS[*]}}""#);
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", &script])
        .current_dir(dir)
        .env("HOME", dir)
        .env_remove("JSH_SESSION_ID")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{script}: {out:?}");
    (
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

fn check(input: &[u8], stage: &str, stdout: &str, diagnostic: &str) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("rows.json"), input).unwrap();
    for (source, stdin) in [("from-json", input), ("from-json rows.json", &[][..])] {
        let script = format!("{source} | {stage}");
        let (out, err) = run(dir.path(), &script, stdin);
        assert_eq!(out, stdout, "{script}: {err}");
        if diagnostic.is_empty() {
            assert!(err.is_empty(), "{script}: {err}");
        } else {
            assert!(err.contains(diagnostic), "{script}: {err}");
        }
    }
}

fn success(input: &str, stage: &str, result: &str) {
    check(
        input.as_bytes(),
        stage,
        &format!("{result}\nstatus 0 0 0\n"),
        "",
    );
}

#[test]
fn field_folds_use_the_last_key_and_skip_nested_or_missing_numbers() {
    let rows = r#"[
        {"n":4,"n":6,"extra":{"n":17}}, {"n":"2"}, {"n":12,"n":null},
        {"n":[7]}, {"n":{"x":8}}, {"other":3}
    ]"#;
    for (op, result) in [
        ("sum", "8"),
        ("avg", "4"),
        ("mean", "4"),
        ("min", "2"),
        ("max", "6"),
        ("variance", "4"),
        ("var", "4"),
        ("stddev", "2"),
        ("std", "2"),
    ] {
        success(rows, &format!("math {op} n"), result);
    }
    success(rows, "length", "6");
}

#[test]
fn scalar_folds_keep_integer_precision_and_mixed_input_rules() {
    success("[9007199254740993,2]", "math sum", "9007199254740995");
    success(
        "[9223372036854775807,1,-1]",
        "math sum",
        "9223372036854775807",
    );
    success("[9007199254740993,9007199254740995]", "math variance", "1");
    success(r#"[1,[2,3],true,"4",null]"#, "math sum", "6");
    success(r#"{"n":4}"#, "math sum n", "4");
}

#[test]
fn fallback_treats_a_first_line_array_as_one_ndjson_record() {
    success("[1,2]\n3\n4\n", "count", "3");
    success("[1,2]\n3\n4\n", "math sum", "7");
    success("{\"n\":1}\n\n{\"n\":2}\n", "math sum n", "3");
}

#[test]
fn valid_documents_report_math_errors_at_the_consumer() {
    success("[]", "count", "0");
    success("", "length", "0");
    for input in ["[]", r#"[null,{},[42],"text"]"#] {
        check(
            input.as_bytes(),
            "math avg",
            "status 1 0 1\n",
            "math: no numeric values",
        );
    }
    check(
        b"[9223372036854775807,1]",
        "math sum",
        "status 1 0 1\n",
        "outside the i64 range",
    );
}

#[test]
fn malformed_documents_fail_at_the_source_before_any_result() {
    for (input, diagnostic) in [
        (
            &b"[9223372036854775807,1] trailing"[..],
            "trailing characters",
        ),
        (b"[1,2]\nbad", "record on line 2"),
        (b"[1,2,]", "trailing comma"),
        (b"[1,2,\"\xff\"]", "invalid UTF-8"),
    ] {
        for stage in ["count", "math sum"] {
            check(input, stage, "status 1 1 1\n", diagnostic);
        }
    }
}

#[test]
fn dynamic_math_arguments_expand_once_only_after_a_successful_parse() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"from-json | math "$(printf o >> log; echo sum)" "$(printf f >> log; echo n)""#;
    let (out, err) = run(dir.path(), script, b"[1] bad");
    assert_eq!(out, "status 1 1 1\n");
    assert!(err.contains("trailing characters"), "{err}");
    assert!(!dir.path().join("log").exists());

    let (out, err) = run(dir.path(), script, br#"[{"n":7}]"#);
    assert_eq!(out, "7\nstatus 0 0 0\n", "{err}");
    assert_eq!(fs::read(dir.path().join("log")).unwrap(), b"of");
}
