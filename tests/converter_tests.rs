/// Phase 5d — format converters (`from-yaml`/`to-yaml`, `from-toml`/`to-toml`,
/// `from-xml`/`to-xml`) and structured `ls`/`ps`.
use std::io::Write;
use std::process::{Command, Stdio};

fn jsh_bin() -> String {
    env!("CARGO_BIN_EXE_jsh").to_string()
}

fn run(script: &str, stdin: impl AsRef<[u8]>) -> (String, String, i32) {
    let stdin = stdin.as_ref();
    let mut child = Command::new(jsh_bin())
        .arg("-c")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jsh");
    if !stdin.is_empty() {
        child.stdin.as_mut().unwrap().write_all(stdin).unwrap();
    }
    let out = child.wait_with_output().expect("wait");
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
        out.status.code().unwrap_or(-1),
    )
}

// ---------------------------------------------------------------------------
// YAML
// ---------------------------------------------------------------------------

#[test]
fn yaml_record_to_json() {
    // from-yaml wraps a single record in a one-element list (same shape as
    // from-json + Values pipeline), so to-json emits an array.
    let stdin = "name: alice\nage: 30\n";
    let (out, err, code) = run("from-yaml | to-json", stdin);
    assert_eq!(code, 0, "stderr: {}", err);
    let parsed: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let obj = if parsed.is_array() {
        parsed[0].clone()
    } else {
        parsed
    };
    assert_eq!(obj, serde_json::json!({"name":"alice","age":30}));
}

#[test]
fn yaml_round_trip_preserves_record() {
    let stdin = r#"{"k":"v","n":42}"#;
    let (out, err, code) = run("from-json | to-yaml | from-yaml | to-json", stdin);
    assert_eq!(code, 0, "stderr: {}", err);
    let parsed: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let obj = if parsed.is_array() {
        parsed[0].clone()
    } else {
        parsed
    };
    assert_eq!(obj, serde_json::json!({"k":"v","n":42}));
}

#[test]
fn mixed_yaml_round_trip_preserves_non_finite_floats() {
    let input = "positive: .inf\nnegative: -.inf\nnested: [.nan, -0.0]\n";
    let (out, err, code) = run("cat | from-yaml | to-yaml | from-yaml | to-toml", input);
    assert_eq!(code, 0, "stderr: {err}");
    let document: toml::Value = toml::from_str(&out).unwrap();
    assert_eq!(document["positive"].as_float(), Some(f64::INFINITY));
    assert_eq!(document["negative"].as_float(), Some(f64::NEG_INFINITY));
    let nested = document["nested"].as_array().unwrap();
    assert!(nested[0].as_float().unwrap().is_nan());
    assert_eq!(
        nested[1].as_float().unwrap().to_bits(),
        (-0.0_f64).to_bits()
    );
}

// ---------------------------------------------------------------------------
// TOML
// ---------------------------------------------------------------------------

#[test]
fn toml_to_json() {
    let stdin = "name = \"alice\"\nage = 30\n";
    let (out, err, code) = run("from-toml | to-json", stdin);
    assert_eq!(code, 0, "stderr: {}", err);
    let parsed: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    // from-toml wraps the top-level table in a single-record list
    let obj = if parsed.is_array() {
        parsed[0].clone()
    } else {
        parsed
    };
    assert_eq!(obj["name"], serde_json::json!("alice"));
    assert_eq!(obj["age"], serde_json::json!(30));
}

#[test]
fn from_toml_rejects_invalid_utf8_without_writing_partial_output() {
    let input = b"valid = 1\nname = \"br\xffken\"\n";
    for script in ["from-toml | to-json", "cat | from-toml | to-toml"] {
        let (out, err, code) = run(script, input);
        assert_eq!(code, 1, "{script}: {err}");
        assert!(out.is_empty(), "{out}");
        assert!(err.contains("from-toml: invalid UTF-8 at byte 21"), "{err}");
    }

    let (out, err, code) = run("from-toml | to-json", "name = \"br�ken\"\n");
    assert_eq!(code, 0, "{err}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap(),
        serde_json::json!([{"name": "br�ken"}])
    );
}

#[test]
fn toml_round_trip_preserves_non_finite_floats() {
    let stdin = "positive = inf\nnegative = -inf\n[nested]\nnumbers = [nan, -0.0, 2.5]\n";
    let (out, err, code) = run("from-toml | to-toml", stdin);
    assert_eq!(code, 0, "stderr: {err}");
    let parsed: toml::Value = toml::from_str(&out).unwrap();
    assert_eq!(parsed["positive"].as_float(), Some(f64::INFINITY));
    assert_eq!(parsed["negative"].as_float(), Some(f64::NEG_INFINITY));
    let numbers = parsed["nested"]["numbers"].as_array().unwrap();
    assert!(numbers[0].as_float().unwrap().is_nan());
    assert_eq!(
        numbers[1].as_float().unwrap().to_bits(),
        (-0.0_f64).to_bits()
    );
    assert_eq!(numbers[2].as_float(), Some(2.5));

    let (out, err, code) = run("from-toml | get positive | describe", stdin);
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(out.trim(), "float");
}

// ---------------------------------------------------------------------------
// XML
// ---------------------------------------------------------------------------

#[test]
fn xml_parses_nested_elements() {
    let stdin = r#"<root><a>1</a><b foo="bar">x</b></root>"#;
    let (out, err, code) = run("from-xml | to-json", stdin);
    assert_eq!(code, 0, "stderr: {}", err);
    let parsed: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let root = &parsed[0];
    assert_eq!(root["tag"], serde_json::json!("root"));
    let kids = root["children"].as_array().expect("children");
    assert_eq!(kids[0]["tag"], serde_json::json!("a"));
    assert_eq!(kids[0]["text"], serde_json::json!("1"));
    assert_eq!(kids[1]["attrs"]["foo"], serde_json::json!("bar"));
}

#[test]
fn xml_self_closing_element() {
    let stdin = r#"<root><c/></root>"#;
    let (out, err, code) = run("from-xml | to-json", stdin);
    assert_eq!(code, 0, "stderr: {}", err);
    let parsed: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let kids = parsed[0]["children"].as_array().expect("children");
    assert_eq!(kids[0]["tag"], serde_json::json!("c"));
}

#[test]
fn xml_preserves_direct_text_across_entities_cdata_and_children() {
    let stdin = concat!(
        "\u{feff}<?xml version=\"1.0\"?>",
        "<根 a=\"x &amp; y &lt; &#x1F642;\" b=\"one\r\n\ttwo&#10;three\">",
        "  a &amp; b &#65; <![CDATA[<ok>&amp;]]><child/> tail  </根>\n<second/>"
    );
    let (out, err, code) = run("from-xml | to-json", stdin);
    assert_eq!(code, 0, "stderr: {err}");
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        parsed,
        serde_json::json!([
            {"tag":"根", "attrs":{"a":"x & y < 🙂", "b":"one  two\nthree"},
             "text":"  a & b A <ok>&amp; tail  ", "children":[{"tag":"child"}]},
            {"tag":"second"}
        ])
    );
}

#[test]
fn xml_round_trip_preserves_text_and_attribute_whitespace() {
    let node = serde_json::json!({
        "tag": "r", "attrs": {"a": "\t\n\r\r\n<&\" >"}, "text": "\t\r\n  "
    });
    let (out, err, code) = run("from-json | to-xml | from-xml | to-json", node.to_string());
    assert_eq!(code, 0, "stderr: {err}");
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed, serde_json::json!([node]));
}

#[test]
fn xml_rejects_malformed_input_without_emitting_finished_siblings() {
    for bad in [
        "<open>partial",
        "<r><child></r>",
        "<r a=unquoted/>",
        "<r a=\"duplicate\" a=\"twice\"/>",
        "<r a=\"<\"/>",
        "<1r/>",
        "<r>broken &</r>",
        "<r>&unknown;</r>",
        "<r>&#1;</r>",
        "<r a=\"&#xFFFF;\"/>",
        "<r>raw\0character</r>",
        "<r>invalid ]]></r>",
        "<!-- double--hyphen -->",
        "<![CDATA[outside]]>",
        "garbage",
    ] {
        let input = format!("<finished/>{bad}");
        let (out, err, code) = run("from-xml | to-json", &input);
        assert_ne!(code, 0, "accepted {input:?}");
        assert!(out.is_empty(), "partial XML output: {out:?}");
        assert!(
            err.contains("from-xml:"),
            "missing error for {input:?}: {err}"
        );
    }
}

#[test]
fn xml_11_restricted_characters_require_references() {
    let input = "<?xml version=\"1.1\"?><r a=\"&#1;\">a\u{85}b&#1;c</r>";
    let (out, err, code) = run("from-xml | to-json", input);
    assert_eq!(code, 0, "stderr: {err}");
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        parsed,
        serde_json::json!([{"tag": "r", "attrs": {"a": "\u{1}"}, "text": "a\nb\u{1}c"}])
    );

    let (out, err, code) = run("from-xml | to-json", "<?xml version=\"1.1\"?><r>\u{1}</r>");
    assert_ne!(code, 0, "accepted raw restricted character");
    assert!(out.is_empty(), "partial XML output: {out:?}");
    assert!(err.contains("from-xml:"), "stderr: {err}");
}

#[test]
fn xml_recognizes_doctype_without_resolving_custom_entities() {
    let declaration = "<!DOCTYPE r [<!ENTITY declared 'replacement'>]>";
    let (_, err, code) = run("from-xml | to-json", format!("{declaration}<r/>"));
    assert_eq!(code, 0, "stderr: {err}");
    for element in ["<r>&declared;</r>", "<r a=\"&declared;\"/>"] {
        let (out, err, code) = run("from-xml | to-json", format!("{declaration}{element}"));
        assert_ne!(code, 0, "accepted {element:?}");
        assert!(out.is_empty(), "partial XML output: {out:?}");
        assert!(err.contains("declared"), "stderr: {err}");
    }
}

// ---------------------------------------------------------------------------
// Structured `ls`
// ---------------------------------------------------------------------------

#[test]
fn ls_produces_records_with_size_and_type() {
    // ls of the project root: filter to Cargo.toml.
    let (out, err, code) = run(r#"ls | where {|r| [ $r.name = Cargo.toml ]} | to-json"#, "");
    assert_eq!(code, 0, "stderr: {}", err);
    let parsed: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let arr = parsed.as_array().expect("list");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], serde_json::json!("Cargo.toml"));
    assert_eq!(arr[0]["type"], serde_json::json!("file"));
    assert!(arr[0]["size"].as_i64().unwrap_or(0) > 0);
}

#[test]
fn ls_dispatch_bare_runs_text_path() {
    // Single-command pipeline should bypass value-aware and produce plain text.
    let (out, err, code) = run("ls", "");
    assert_eq!(code, 0, "stderr: {}", err);
    // text-path `ls` doesn't emit JSON
    assert!(!out.trim_start().starts_with('['));
}

// ---------------------------------------------------------------------------
// Structured `ps`
// ---------------------------------------------------------------------------

#[test]
fn ps_records_have_pid_and_name() {
    let (out, err, code) = run("ps | first 1 | to-json", "");
    assert_eq!(code, 0, "stderr: {}", err);
    let parsed: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    let arr = parsed.as_array().expect("list");
    assert_eq!(arr.len(), 1);
    assert!(arr[0]["pid"].as_i64().is_some());
    assert!(arr[0]["name"].is_string());
}
