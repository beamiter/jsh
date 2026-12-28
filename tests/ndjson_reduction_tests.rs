//! Compare a same-field filter/get reduction with a dynamic field name that
//! forces the ordinary row path. Check stage attribution as well as output.
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

fn compare(input: &[u8], strict: bool, predicate: &str, consumer: &str) -> (String, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.ndjson");
    fs::write(&path, input).unwrap();
    let run = |field: &str, file: bool| {
        let flag = if strict { "--strict " } else { "" };
        let operand = if file { "events.ndjson" } else { "-" };
        let script = format!(
            r#"from-ndjson {flag}{operand} | where {field} {predicate} | get n | {consumer}
               echo status "$?" "${{PIPESTATUS[*]}}""#
        );
        let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &script])
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env_remove("JSH_SESSION_ID")
            .stdin(if file {
                Stdio::null()
            } else {
                Stdio::from(fs::File::open(&path).unwrap())
            })
            .output()
            .unwrap();
        assert!(output.status.success(), "{script}: {output:?}");
        (
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let expected = run(r#""$(printf n)""#, true);
    for file in [true, false] {
        assert_eq!(
            run("n", file),
            expected,
            "{predicate} | get n | {consumer}, file={file}, strict={strict}"
        );
    }
    expected
}

#[test]
fn same_field_fold_survives_split_crlf_digit_growth_and_mixed_numbers() {
    let mut input = b"{\"n\":66666,\"v\":true,\"tag\":\"text\"}\n".repeat(1500);
    // Split the first matching row between CR and LF at the 64 KiB refill.
    input.extend_from_slice(b"{\"n\":70000,\"tag\":\"");
    input.resize(64 * 1024 - 3, b'x');
    input.extend_from_slice(b"\"}\r\n");
    for n in 99_900..100_100 {
        writeln!(input, r#"{{"n":{n},"v":true,"tag":"text"}}"#).unwrap();
    }
    input.extend_from_slice(
        br#"{"n":99999,"\u006e":0}
{"n":1,"\u006e":77777}
{"n":"80000"}
{"n":100000.25}
{"n":3e5}
"#,
    );
    input.extend_from_slice(&b"{\"n\":90000}\n".repeat(4096));
    input.extend_from_slice(br#"{"n":88888}"#);
    let sum = 70000
        + (99_900..100_100).sum::<i64>()
        + 77777
        + 80000
        + 100000
        + 300000
        + 4096 * 90000
        + 88888;
    let (out, err) = compare(&input, false, "-gt 66666", "math sum");
    assert!(err.is_empty(), "{err}");
    assert_eq!(out, format!("{sum}.25\nstatus 0 0 0 0 0\n"));
}

#[test]
fn rejected_rows_advance_line_numbers_and_still_require_complete_validation() {
    let valid = b"{\"n\":77777,\"tag\":\"text\"}\r\n";
    for bad in [
        b"{\"n\":66666,\"tag\":\"t\xffxt\"}\r\n".as_slice(),
        b"{\"n\":06666,\"tag\":\"text\"}\r\n",
        b"{\"n\":66666,\"tag\":\"text\"}junk\r\n",
        b"{\"n\":66666,\"tag\":1e999}\r\n",
        b"{\"n\":88888,\"tag\":\"text\"}junk\r\n",
    ] {
        // An all-rejected run still establishes a layout and advances the
        // physical line number. Leave enough complete rows after the bad
        // line that it falls inside a full scanner window.
        let mut input = vec![b'\n'];
        input.extend_from_slice(&b"{\"n\":66666,\"tag\":\"text\"}\r\n".repeat(2048));
        input.extend_from_slice(bad);
        input.extend_from_slice(&valid.repeat(128));
        let (out, err) = compare(&input, true, "-gt 66666", "math sum");
        assert_eq!(out, "status 1 1 1 1 1\n");
        assert!(err.contains("from-ndjson: line 2050, column "), "{err}");
        let (out, err) = compare(&input, false, "-gt 66666", "math avg");
        assert!(err.is_empty(), "{err}");
        assert_eq!(out, "77777\nstatus 0 0 0 0 0\n");
    }
}

#[test]
fn integer_bounds_count_only_matching_rows_in_an_average() {
    let mut input = Vec::new();
    for n in -9..=9 {
        for _ in 0..64 {
            writeln!(input, r#"{{"n":{n}}}"#).unwrap();
        }
    }
    for (predicate, expected) in [
        ("-gt 3", "6.5"),
        ("-ge 3", "6"),
        ("-lt -3", "-6.5"),
        ("-le -3", "-6"),
        ("-ge -9223372036854775808", "0"),
        ("-le 9223372036854775807", "0"),
    ] {
        let (out, err) = compare(&input, true, predicate, "math avg");
        assert!(err.is_empty(), "{predicate}: {err}");
        assert_eq!(
            out,
            format!("{expected}\nstatus 0 0 0 0 0\n"),
            "{predicate}"
        );
    }
    for predicate in ["-gt 9223372036854775807", "-lt -9223372036854775808"] {
        let (out, err) = compare(&input, true, predicate, "math avg");
        assert_eq!(out, "status 1 0 0 0 1\n", "{predicate}");
        assert!(err.contains("no numeric values"), "{predicate}: {err}");
    }
}

#[test]
fn exact_integer_comparisons_distinguish_display_spelling_and_missing_keys() {
    // Keep adjacent integers beyond f64 precision inside the same run.
    let input = format!(
        "{}{}{}{}",
        "{\"n\":9007199254740992}\n".repeat(1024),
        "{\"n\":9007199254740993}\n",
        "{\"n\":1}\n".repeat(1024),
        "{\"n\":\"01\"}\n{\"n\":null}\n{}"
    );
    for (predicate, consumer, expected) in [
        ("-gt 9007199254740992", "math sum", "9007199254740993"),
        ("-gt 9007199254740992.0", "math sum", "9007199254740993"),
        ("== 01", "count", "1"),
        ("!= 0", "count", "2051"),
    ] {
        let (out, err) = compare(input.as_bytes(), true, predicate, consumer);
        assert!(err.is_empty(), "{err}");
        assert_eq!(out, format!("{expected}\nstatus 0 0 0 0 0\n"));
    }
}

#[test]
fn a_late_source_error_precedes_integer_overflow_but_a_prefix_can_stop() {
    let mut input = b"{\"n\":9223372036854775807}\n".repeat(512);
    let (out, err) = compare(&input, true, "-gt 66666", "math sum");
    assert_eq!(out, "status 1 0 0 0 1\n");
    assert!(err.contains("outside the i64 range"), "{err}");

    input.extend_from_slice(br#"{"n":0}!"#);
    let (out, err) = compare(&input, true, "-gt 66666", "math sum");
    assert_eq!(out, "status 1 1 1 1 1\n");
    assert!(err.contains("from-ndjson: line 513,"), "{err}");
    assert!(!err.contains("outside the i64 range"), "{err}");

    let (out, err) = compare(&input, true, "-gt 66666", "take 1 | math sum");
    assert!(err.is_empty(), "{err}");
    assert_eq!(out, "9223372036854775807\nstatus 0 0 0 0 0 0\n");
}
