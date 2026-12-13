/// Phase 6b — text → structured bridges (`lines`, `split row|column`,
/// `parse`, `str <sub>`).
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

// ---------------------------------------------------------------------------
// lines
// ---------------------------------------------------------------------------

#[test]
fn lines_splits_stdin_drops_trailing_empty() {
    let (out, err, code) = run("lines | to-json", "a\nb\nc\n");
    assert_eq!(code, 0, "stderr: {}", err);
    let p: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(p, serde_json::json!(["a", "b", "c"]));
}

#[test]
fn lines_keeps_internal_empty() {
    let (out, err, code) = run("lines | to-json", "a\n\nb\n");
    assert_eq!(code, 0, "stderr: {}", err);
    let p: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(p, serde_json::json!(["a", "", "b"]));
}

// ---------------------------------------------------------------------------
// split row / split column
// ---------------------------------------------------------------------------

#[test]
fn split_row_csv() {
    let (out, err, code) = run(r#"split row "," | to-json"#, "a,b,c");
    assert_eq!(code, 0, "stderr: {}", err);
    let p: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(p, serde_json::json!(["a", "b", "c"]));
}

#[test]
fn split_column_per_line() {
    let (out, err, code) = run(
        r#"lines | split column "," name num | to-json"#,
        "a,1\nb,2\n",
    );
    assert_eq!(code, 0, "stderr: {}", err);
    let p: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(
        p,
        serde_json::json!([
            {"name":"a","num":"1"},
            {"name":"b","num":"2"}
        ])
    );
}

// ---------------------------------------------------------------------------
// parse template
// ---------------------------------------------------------------------------

#[test]
fn parse_named_captures() {
    let (out, err, code) = run(
        r#"lines | parse "{name} {age}" | to-json"#,
        "alice 30\nbob 25\n",
    );
    assert_eq!(code, 0, "stderr: {}", err);
    let p: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(
        p,
        serde_json::json!([
            {"name":"alice","age":"30"},
            {"name":"bob","age":"25"}
        ])
    );
}

#[test]
fn parse_skips_non_matching() {
    let (out, err, code) = run(
        r#"lines | parse "{user}:{role}" | to-json"#,
        "alice:admin\nnomatch\nbob:user\n",
    );
    assert_eq!(code, 0, "stderr: {}", err);
    let p: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(
        p,
        serde_json::json!([
            {"user":"alice","role":"admin"},
            {"user":"bob","role":"user"}
        ])
    );
}

// ---------------------------------------------------------------------------
// str subcommands
// ---------------------------------------------------------------------------

#[test]
fn str_trim_per_line() {
    let (out, err, code) = run("lines | str trim | to-json", "  a  \n  b  \n");
    assert_eq!(code, 0, "stderr: {}", err);
    let p: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(p, serde_json::json!(["a", "b"]));
}

#[test]
fn str_upcase_and_downcase() {
    let (out, err, code) = run("str upcase", "abc");
    assert_eq!(code, 0, "stderr: {}", err);
    assert_eq!(out.trim(), "ABC");
    let (out2, _, _) = run("str downcase", "ABC");
    assert_eq!(out2.trim(), "abc");
}

#[test]
fn str_contains_returns_bool() {
    let (out, err, code) = run(r#"str contains "world""#, "hello world");
    assert_eq!(code, 0, "stderr: {}", err);
    assert_eq!(out.trim(), "true");
    let (out2, _, _) = run(r#"str contains "xyz""#, "hello world");
    assert_eq!(out2.trim(), "false");
}

#[test]
fn str_replace_simple() {
    let (out, err, code) = run(r#"str replace "foo" "bar""#, "foo and foo");
    assert_eq!(code, 0, "stderr: {}", err);
    assert_eq!(out.trim(), "bar and bar");
}

#[test]
fn format_preserves_unicode_literals_fields_and_unmatched_braces() {
    let (out, err, code) = run(
        r#"from-json | format '用户 {姓名} 🧑‍💻：{明细[-1]}{缺省} 未闭合{' | to-json"#,
        r#"[{"姓名":"李雷","明细":["甲","乙"]}]"#,
    );
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap(),
        serde_json::json!(["用户 李雷 🧑‍💻：乙 未闭合{"])
    );
}

#[test]
fn str_results_are_typed_and_never_treat_user_text_as_magic() {
    for (script, input, expected) in [
        (
            "str trim",
            r#"[" __jsh_split__abc "]"#,
            serde_json::json!(["__jsh_split__abc"]),
        ),
        (
            "str split ,",
            r#"["a\u001fb,,c,"]"#,
            serde_json::json!([["a\u{1f}b", "", "c", ""]]),
        ),
        (
            "str replace -r -a '([0-9]+)' '[$1]'",
            r#"["a2b3","4"]"#,
            serde_json::json!(["a[2]b[3]", "[4]"]),
        ),
        (
            "str replace -- -r --",
            r#"["-r-r"]"#,
            serde_json::json!(["----"]),
        ),
        (
            "str reverse",
            r#"["中e\u0301🧑‍💻🇨🇳"]"#,
            serde_json::json!(["🇨🇳🧑‍💻e\u{301}中"]),
        ),
        ("str length", r#"["中e\u0301🧑‍💻"]"#, serde_json::json!([6])),
        (
            "str length --bytes",
            r#"["中e\u0301🧑‍💻"]"#,
            serde_json::json!([17]),
        ),
        (
            "str length --graphemes",
            r#"["中e\u0301🧑‍💻"]"#,
            serde_json::json!([3]),
        ),
        (
            "str length --width",
            r#"["中e\u0301🧑‍💻"]"#,
            serde_json::json!([5]),
        ),
        (
            "split row ''",
            r#"["汉🦀",""]"#,
            serde_json::json!(["", "汉", "🦀", "", "", ""]),
        ),
        (
            "lines",
            r#"["a\n","","b\n",""]"#,
            serde_json::json!(["a", "", "", "b", ""]),
        ),
    ] {
        let (out, err, code) = run(&format!("from-json | {script} | to-json"), input);
        assert_eq!(code, 0, "{script}: {err}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&out).unwrap(),
            expected,
            "{script}"
        );
    }
}

#[test]
fn str_validates_regex_and_length_modes_before_reading_any_rows() {
    for command in ["str replace -r '[' x", "str length --not-a-unit"] {
        let (out, err, code) = run(&format!("range '1..<1' | {command} | to-json"), "");
        assert_ne!(code, 0, "{command}");
        assert!(out.is_empty() && err.contains("str "), "{command}: {err:?}");
    }
}

#[test]
fn fill_streams_and_pads_display_columns_without_splitting_graphemes() {
    for (script, source, expected) in [
        (
            "fill --display-width -w 6 -a center -c .",
            r#"["中","e\u0301","🧑‍💻"]"#,
            serde_json::json!(["..中..", "..e\u{301}...", "..🧑‍💻.."]),
        ),
        (
            "fill --display-width -w 6 -a right -c 界",
            r#"["a","中文"]"#,
            serde_json::json!([" 界界a", "界中文"]),
        ),
        (
            "fill -w 3 -c .",
            r#"["中","e\u0301"]"#,
            serde_json::json!(["中..", "e\u{301}."]),
        ),
    ] {
        let (out, err, status) = run(&format!("from-json --stream | {script} | to-json"), source);
        assert_eq!(status, 0, "{script} {err}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&out).unwrap(),
            expected
        );
    }
    let (out, err, status) = run(
        "from-ndjson --strict | fill -w 3 -a right -c 0 | take 1 | to-json",
        "3\nbad\n",
    );
    assert_eq!(status, 0, "{err}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap(),
        serde_json::json!(["003"])
    );
}

#[test]
fn impossible_padding_limits_and_zero_width_fills_are_errors() {
    for cmd in [
        "str pad-left 18446744073709551615",
        "str pad-right -2",
        "fill --width abc",
        "fill --width 67108864 -c 界",
        "fill -a diagonal",
        "fill --display-width -c '\u{301}' -w 5",
    ] {
        let (out, err, status) = run(&format!("range 1..1 | {cmd} | to-json"), "");
        assert!(
            status != 0 && out.is_empty() && !err.is_empty(),
            "{cmd} {err:?}"
        );
    }
}
