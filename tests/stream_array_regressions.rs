//! Buffered and split members of a streamed JSON array share the same
//! projection rules, validation and consumption of the outer delimiters.
use std::fs::{self, File};
use std::process::Command;

const WINDOW: usize = 64 * 1024;

fn check(data: &[u8], consumer: &str, expected: &str, error: &str) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input.json");
    fs::write(&path, data).unwrap();
    for source in ["from-json --stream", "from-json --stream input.json"] {
        let script = format!(r#"{source} | {consumer}; echo "$?" "${{PIPESTATUS[*]}}""#);
        let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &script])
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env_remove("JSH_SESSION_ID")
            .stdin(File::open(&path).unwrap())
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(output.status.success(), "{script}: {stderr}");
        assert_eq!(stdout, expected, "{script}: {stderr}");
        if error.is_empty() {
            assert!(stderr.is_empty(), "{script}: {stderr}");
        } else {
            assert!(stderr.contains(error), "{script}: {stderr}");
        }
    }
}

#[test]
fn split_escapes_and_unicode_keep_duplicate_key_projection_and_outer_delimiters() {
    let mut data = String::from(r#"[{"n":5,"n":null}, {"n":21,"extra": [{"a":""#);
    // Put an escape at the last byte of one window and a multibyte
    // character across the next. Neither embedded comma ends the member.
    data.push_str(&"x".repeat(WINDOW - 1 - data.len()));
    data.push_str(r#"\",]{"#);
    data.push_str(&"y".repeat(2 * WINDOW - 1 - data.len()));
    data.push_str(r#"λ,]"}],"\u006e":"9007199254740993"}, {"n":true}, {"n":[8]}, null]"#);
    for (stage, expected) in [
        ("math sum n", "9007199254740994\n0 0 0\n"),
        ("math min n", "1\n0 0 0\n"),
        ("count", "5\n0 0 0\n"),
        ("length", "5\n0 0 0\n"),
    ] {
        check(data.as_bytes(), stage, expected, "");
    }
}

#[test]
fn invalid_unselected_fields_still_fail_at_the_array_source_after_a_valid_prefix() {
    for padding in [0, WINDOW * 2] {
        let data = format!(r#"[2, {{"n":3,"other":"{}\uD800"}}]"#, "q".repeat(padding));
        check(data.as_bytes(), "take 1", "2\n0 0 0\n", "");
        for stage in ["count", "math sum n", "math sum"] {
            check(
                data.as_bytes(),
                stage,
                "1 1 1\n",
                "array element 2: unexpected end of hex escape",
            );
        }
    }
}

#[test]
fn split_numbers_and_long_whitespace_keep_the_exact_end_of_the_array() {
    let text = format!(
        "[{}12e2, -4, true, \"5\", [8], null]{}",
        " ".repeat(WINDOW - 3),
        "\t".repeat(WINDOW + 1)
    );
    check(text.as_bytes(), "math sum", "1202\n0 0 0\n", "");
    let trailing = format!("{text}bad");
    check(trailing.as_bytes(), "take 1", "1200\n0 0 0\n", "");
    check(
        trailing.as_bytes(),
        "count",
        "1 1 1\n",
        "array element 6: trailing data",
    );
}
