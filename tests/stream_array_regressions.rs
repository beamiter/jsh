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

#[test]
fn integer_runs_keep_duplicate_keys_filtered_positions_and_final_member_validation() {
    let pair =
        "{\"p\":0,\"p\":7,\"n\":10,\"n\":12} \t,\r\n{\"p\":7,\"p\":0,\"n\":17,\"n\":88} \t,\r\n";
    let prefix = format!("[{}", pair.repeat(2048));
    let valid = format!(r#"{prefix}{{"p":7,"n":0.25}}]"#);
    let filtered = "where p -ge 5 | math sum n";
    check(valid.as_bytes(), filtered, "24576.25\n0 0 0 0\n", "");
    check(valid.as_bytes(), "math sum n", "204800.25\n0 0 0\n", "");
    check(valid.as_bytes(), "count", "4097\n0 0 0\n", "");
    // Corrupt a repeated layout while a full lookahead is still available.
    // Even the rejected row's overwritten n and the bytes after its comma
    // must be validated before any partial result can become visible.
    for (corrupt, error) in [
        (pair.replace("17", "07"), "array element 4: invalid number"),
        (
            pair.replacen(",\r", "\n\r", 1),
            "array element 3: trailing characters",
        ),
        (
            pair.replacen(",\r", ",\x0b", 1),
            "array element 4: expected value",
        ),
        (
            pair.replacen(",\r", "]\r", 1),
            "array element 3: trailing data",
        ),
    ] {
        let input = format!("[{pair}{corrupt}{}null]", pair.repeat(8));
        check(input.as_bytes(), filtered, "1 1 1 1\n", error);
        check(input.as_bytes(), "math sum n", "1 1 1\n", error);
    }
    for (suffix, error) in [
        ("]", "trailing comma"),
        (r#"{"p":0,"n":09}]"#, "invalid number"),
        (r#"{"p":7,"n":13}]junk"#, "trailing data"),
    ] {
        let input = format!("{prefix}{suffix}");
        let message = format!("array element 4097: {error}");
        check(input.as_bytes(), filtered, "1 1 1 1\n", &message);
        check(input.as_bytes(), "count", "1 1 1\n", &message);
        check(input.as_bytes(), "take 1 | math sum n", "12\n0 0 0 0\n", "");
    }
}

#[test]
fn projected_text_counts_include_nonnumeric_cells_at_buffer_boundaries() {
    let text = "0".repeat(WINDOW);
    let data = format!(r#"[{{"n":"{text}42"}},{{"n":"abc"}},{{"n":null}},{{"n":7}}]"#);
    for consumer in ["get -i n | count", "get -i n | length"] {
        check(data.as_bytes(), consumer, "4\n0 0 0 0\n", "");
    }
}

#[test]
fn alternating_integer_layouts_preserve_field_offsets_and_validate_both_separators() {
    let a = r#"{"p":0,"p":7,"n":3,"n":-4},"#;
    let b = "{\"n\":123,\"n\":507,\"p\":9,\"p\":0,\"q\":\"xy\"} \t,\r\n";
    let pair = format!("{a}{b}");
    let filtered = "where p -ge 5 | math sum n";

    // Put B's comma at the very start of a refill. An escaped duplicate
    // key then forces general decoding before the two layouts resume.
    let prefix_pairs = WINDOW / pair.len();
    let suffix_pairs = 128;
    let prefix = pair.repeat(prefix_pairs);
    let pad = " ".repeat(WINDOW + 2 - prefix.len());
    let middle = r#"{"n":9,"\u006e":0.25,"p":0,"p":7},"#;
    let data = format!("[{pad}{prefix}{middle}{}null]", pair.repeat(suffix_pairs));
    assert_eq!(&data.as_bytes()[WINDOW..WINDOW + 3], b",\r\n");
    // Each pair adds -4 + 507, of which the predicate only accepts -4.
    let pairs = prefix_pairs + suffix_pairs;
    check(
        data.as_bytes(),
        "count",
        &format!("{}\n0 0 0\n", 2 * pairs + 2),
        "",
    );
    check(
        data.as_bytes(),
        "math sum n",
        &format!("{}\n0 0 0\n", 503.0 * pairs as f64 + 0.25),
        "",
    );
    check(
        data.as_bytes(),
        filtered,
        &format!("{}\n0 0 0 0\n", -4.0 * pairs as f64 + 0.25),
        "",
    );

    // Both slots have repeated several times, with full lookahead after
    // the error. B is rejected, but even its overwritten n must be valid.
    for (broken, error) in [
        (pair.replace("},", "}]"), "array element 9: trailing data"),
        (
            pair.replace("123", "023"),
            "array element 10: invalid number",
        ),
        (
            pair.replace("xy", r"\q"),
            "array element 10: invalid escape",
        ),
        (
            pair.replace(",\r\n", " \r\n"),
            "array element 10: trailing characters",
        ),
    ] {
        let data = format!("[{}{broken}{}null]", pair.repeat(4), pair.repeat(8));
        check(data.as_bytes(), filtered, "1 1 1 1\n", error);
        check(data.as_bytes(), "count", "1 1 1\n", error);
        check(data.as_bytes(), "take 2 | math sum n", "503\n0 0 0 0\n", "");
    }
}

#[test]
fn mixed_counts_validate_nested_members_before_and_across_a_refill() {
    let rows = r#"{"n":9007199254740993,"k":{"t":[1,false,"x,]",{}]}},[null,{"k":"λ"}],{"n":-9007199254740993},false,{},[],null,"#;
    // Seven members per run. Deep nesting, exponents and escapes use the
    // full decoder. Only count can discard the projected integers.
    let tail = r#"[[[[[[[[[0]]]]]]]]],1e3,{"n":0.25,"k":"a\nb"}]"#;
    let valid = format!("[{}{tail}", rows.repeat(1024));
    for consumer in ["count", "length"] {
        check(valid.as_bytes(), consumer, "7171\n0 0 0\n", "");
    }
    check(valid.as_bytes(), "math sum n", "0.25\n0 0 0\n", "");

    let prefix = format!("[{}", rows.repeat(17));
    for pad in [0, WINDOW - prefix.len() - 7] {
        for (bad, error) in [
            (r#"{"k":{"t":[1,]}}"#, "trailing comma"),
            (r#"{"k":[1e999]}"#, "number out of range"),
            (r#"{"k":[1,"\uD800"]}"#, "unexpected end of hex escape"),
            (r#"{"k":[{"x":01}]}"#, "invalid number"),
        ] {
            let input = format!("{prefix}{}{bad},{rows}null]", " ".repeat(pad));
            check(
                input.as_bytes(),
                "count",
                "1 1 1\n",
                &format!("array element 120: {error}"),
            );
            check(
                input.as_bytes(),
                "take 1 | math sum n",
                "9007199254740993\n0 0 0 0\n",
                "",
            );
        }
    }
}
