//! String scanning must stop at the same byte whether a column is kept or skipped.
use std::fs;
use std::process::Command;

fn check(rows: &[Vec<u8>], stages: &str, expected: &str, error: Option<&str>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows");
    for source in ["from-json", "from-json --stream", "from-ndjson --strict"] {
        let input = if source.starts_with("from-ndjson") {
            rows.join(&b'\n')
        } else {
            [b"[".as_slice(), &rows.join(&b','), b"]"].concat()
        };
        fs::write(&path, input).unwrap();
        for operand in ["", " rows"] {
            let script =
                format!(r#"{source}{operand} | {stages}; echo status "$?" "${{PIPESTATUS[*]}}""#);
            let out = Command::new(env!("CARGO_BIN_EXE_jsh"))
                .args(["--norc", "-c", &script])
                .current_dir(dir.path())
                .env("HOME", dir.path())
                .env_remove("JSH_SESSION_ID")
                .stdin(fs::File::open(&path).unwrap())
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{script}: {stderr}");
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                expected,
                "{script}: {stderr}"
            );
            if let Some(detail) = error {
                let detail = match (source, detail) {
                    ("from-json --stream", "invalid UTF-8") => "invalid unicode code point",
                    _ => detail,
                };
                assert!(stderr.contains(detail), "{script}: {stderr}");
                if source == "from-json --stream" {
                    assert!(stderr.contains("array element 2"), "{stderr}");
                } else if source.starts_with("from-ndjson") {
                    assert!(stderr.contains("line 2,"), "{stderr}");
                }
            } else {
                assert!(stderr.is_empty(), "{script}: {stderr}");
            }
        }
    }
}

#[test]
fn string_boundaries_preserve_selected_types_and_numeric_conversion() {
    let mut rows = Vec::new();
    let mut text = String::new();
    let mut numbers = String::new();
    // Exercise 15–17 byte tails after the first 12 bytes too.
    let mut pads = Vec::from(
        [
            11, 12, 13, 15, 16, 17, 27, 28, 29, 63, 64, 65, 1023, 1024, 1025,
        ]
        .map(|n| "x".repeat(n)),
    );
    // Space and DEL are valid inside a JSON string, including its last byte.
    pads.push(format!("{} \x7f{}\x7f", "x".repeat(12), " ".repeat(14)));
    pads.push(format!("{}\\", "x".repeat(12)));
    pads.push(format!("{}\n", "x".repeat(28)));
    pads.push(format!("{}\"}},]\\tail", "a".repeat(1024)));
    pads.push(format!("{}中文", "b".repeat(1024)));
    for (i, pad) in pads.iter().enumerate() {
        let encoded = serde_json::to_string(pad).unwrap();
        let n = ["true", "false", "null", r#""007""#, "-2"][i % 5];
        rows.push(format!(r#"{{"pad":{encoded},"n":{n}}}"#).into_bytes());
        text.push_str(&format!("{encoded}\n"));
        numbers.push_str(&format!("{n}\n"));
    }
    // Each cycle contributes 1 + 0 + 7 - 2, skipping null.
    check(&rows, "math sum n", "24\nstatus 0 0 0\n", None);
    for (field, values) in [("pad", text), ("n", numbers)] {
        check(
            &rows,
            &format!("where {field} != missing | get {field} | to-ndjson"),
            &format!("{values}status 0 0 0 0 0\n"),
            None,
        );
    }
}

#[test]
fn spaced_utf8_rows_preserve_duplicate_fields_and_escaped_fallbacks() {
    let rows = [
        r#"{"地区": "华东", "n": 1}"#,
        r#"{"n": 3, "地区": "重复", "地区": "华北"}"#,
        r#"{"地区": "华南", "n": 9, "\u006e": 2}"#,
        r#"{"地区":"中文𝄞","n":5}"#,
    ]
    .map(|row| row.as_bytes().to_vec());
    check(&rows, "math sum n", "11\nstatus 0 0 0\n", None);
    check(
        &rows,
        "where n -gt 1 | get 地区 | to-ndjson",
        "\"华北\"\n\"华南\"\n\"中文𝄞\"\nstatus 0 0 0 0 0\n",
        None,
    );
    check(
        &rows,
        "sort-by n | take 2 | get 地区 | to-ndjson",
        "\"华东\"\n\"华南\"\nstatus 0 0 0 0 0 0\n",
        None,
    );
}

#[test]
fn skipped_long_strings_still_reject_control_bytes_and_invalid_utf8() {
    for (offset, byte, trailing) in [
        (11, 31, 16),
        (12, 0, 16),
        (16, 0xff, 16),
        (27, 31, 0),
        (28, 0x80, 0),
        (63, 0x80, 16),
        (64, 1, 0),
        (1024, 0xff, 16),
    ] {
        let mut bad = br#"{"n":2,"pad":""#.to_vec();
        bad.resize(bad.len() + offset, b'x');
        bad.push(byte);
        bad.resize(bad.len() + trailing, b'y');
        bad.extend_from_slice(br#""}"#);
        let rows = [br#"{"n":1}"#.to_vec(), bad];
        let error = if byte < 32 {
            "control character"
        } else {
            "invalid UTF-8"
        };
        check(&rows, "math sum n", "status 1 1 1\n", Some(error));
    }
}
