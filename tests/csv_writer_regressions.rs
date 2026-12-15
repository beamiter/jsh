//! Exercise ordered, reordered and sparse CSV records on both output paths.
use std::fs;
use std::process::Command;

fn csv(rows: &str, expect: &str, records_only: bool) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("input.jsonl"), rows).unwrap();
    for stage in ["to-csv", "to-csv | save middle.csv", "save direct.csv"] {
        let out = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .env("HOME", dir.path())
            .current_dir(dir.path())
            .args([
                "--norc",
                "-c",
                &format!("from-ndjson --strict input.jsonl | {stage}"),
            ])
            .output()
            .unwrap();
        if !records_only && stage == "save direct.csv" {
            assert_eq!(out.status.code(), Some(1));
            assert!(String::from_utf8_lossy(&out.stderr).contains("CSV requires records"));
            assert!(!dir.path().join("direct.csv").exists());
            continue;
        }
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        let bytes = if let Some((_, path)) = stage.rsplit_once(' ') {
            assert!(out.stdout.is_empty());
            fs::read(dir.path().join(path)).unwrap()
        } else {
            out.stdout
        };
        assert_eq!(String::from_utf8(bytes).unwrap(), expect, "{stage}");
    }
}

#[test]
fn switches_between_ordered_sparse_and_reordered_records() {
    csv(
        r#"{}
{"b":1,"a":true}
{"b":2,"a":false}
{"a":true,"b":3}
{"c":"late","a":"4"}
{}
{"b":-9223372036854775808,"d":5.0}
{"b":2.75,"a":null,"c":"x","d":-0.0}"#,
        concat!(
            "b,a,c,d\n,,,\n1,true,,\n2,false,,\n3,true,,\n,4,late,\n,,,\n",
            "-9223372036854775808,,,5\n2.75,,x,0\n"
        ),
        true,
    );
}

#[test]
fn escapes_quoted_headers_nested_display_and_unicode_padding() {
    csv(
        r#"{"q,\"\n":"\ufeffabc","v":"\u3000x"}
{"q,\"\n":"x\"y","v":"x\r"}
{"q,\"\n":["a",1],"v":{"q":"\"","x":2}}"#,
        concat!(
            "\"q,\"\"\n\",v\n\"\u{feff}abc\",\"\u{3000}x\"\n",
            "\"x\"\"y\",\"x\r\"\n\"[a, 1]\",\"{q: \"\", x: 2}\"\n"
        ),
        true,
    );
}

#[test]
fn distinguishes_empty_single_cells_from_blanks_before_header_expansion() {
    csv(
        "{}\nnull\n3\n{\"x\":null}\n{\"x\":\"\"}\n{}\n{\"x\":\"x\"}\ntrue",
        "x\n\"\"\n\"\"\n\"\"\n\"\"\n\"\"\n\"\"\nx\n\"\"\n",
        false,
    );
    csv(
        "{}\n{\"x\":\"\"}\n{\"x\":null}\n{\"y\":1}\nnull\n{}\n{\"x\":null,\"y\":null}",
        "x,y\n,\n\"\",\n\"\",\n,1\n,\n,\n,\n",
        false,
    );
}

#[test]
fn quotes_and_multibyte_text_across_large_rows_survive_late_padding() {
    let text = format!("{}λ\"\"中\r\n{},", "a".repeat(8191), "b".repeat(65535));
    let row = serde_json::json!({"x": text});
    let rows = format!("{row}\n{row}\n{{\"late\":true}}");
    let escaped = text.replace('"', "\"\"");
    csv(
        &rows,
        &format!("x,late\n\"{escaped}\",\n\"{escaped}\",\n,true\n"),
        true,
    );
}
