//! Optimized open queries keep the source's framing, diagnostics and stage.
use std::fs;
use std::path::Path;
use std::process::Command;

fn run(dir: &Path, script: &str) -> (String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .current_dir(dir)
        .env("HOME", dir)
        .env_remove("JSH_SESSION_ID")
        .args(["--norc", "-c", script])
        .output()
        .unwrap();
    assert!(output.status.success(), "{script}: {output:?}");
    (
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[test]
fn opened_arrays_and_lines_keep_typed_cells_and_last_duplicate_keys() {
    let dir = tempfile::tempdir().unwrap();
    let rows = [
        r#"{"n":8,"tag":"a","n":6}"#,
        r#"{"n":"4","tag":"b"}"#,
        r#"{"n":7,"tag":"b"}"#,
        r#"{"tag":"a"}"#,
    ];
    for (file, contents) in [
        ("-my rows.JSON", format!("[{}]", rows.join(","))),
        ("-my rows.JsonL", rows.join("\r\n")),
        ("-my rows.ndjson", rows.join("\n")),
    ] {
        fs::write(dir.path().join(file), contents).unwrap();
        let script = format!(
            r#"file='{file}'
            open -- "$file" | where tag = b | math sum n
            open -- "$file" | where tag = a | get n | to-ndjson
            open -- "$file" | sort-by -r n | take 2 | get n | to-ndjson
            open -- "$file" | summarize --by tag count sum n | to-ndjson"#
        );
        let (out, err) = run(dir.path(), &script);
        assert!(err.is_empty(), "{file}: {err}");
        assert_eq!(
            out,
            concat!(
                "11\n6\nnull\n7\n6\n",
                "{\"tag\":\"a\",\"count\":2,\"sum_n\":6}\n",
                "{\"tag\":\"b\",\"count\":2,\"sum_n\":11}\n"
            ),
            "{file}"
        );
    }
}

#[test]
fn only_the_strict_line_reader_can_leave_an_invalid_tail_unread() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("bad.jsonl"), "{\"n\":2}\r\ninvalid\n").unwrap();
    fs::write(dir.path().join("bad.json"), "[1,2,]").unwrap();
    let (out, err) = run(
        dir.path(),
        r#"open bad.jsonl | get n | take 1 | math sum
           open bad.jsonl | where n -gt 2 | math sum n
           echo "$?" "${PIPESTATUS[*]}"
           open bad.jsonl | sort-by n | take 0
           echo "$?" "${PIPESTATUS[*]}"
           open bad.json | take 0
           echo "$?" "${PIPESTATUS[*]}"
           open --raw -- bad.jsonl | take 0 | count
           echo "$?" "${PIPESTATUS[*]}""#,
    );
    assert_eq!(out, "2\n1 1 1 1\n1 1 1 1\n1 1 1\n1 0 1 1\n", "{err}");
    assert_eq!(err.matches("from-ndjson: line 2").count(), 2, "{err}");
    assert!(err.contains("trailing comma"), "{err}");
    assert!(err.contains("record on line 2"), "{err}");
}

#[test]
fn document_fallback_preserves_record_boundaries_and_expands_the_path_once() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("rows.json"), "[1,2]\n3\n4\n").unwrap();
    fs::write(dir.path().join("row.json"), r#"{"n":9007199254740993}"#).unwrap();
    let (out, err) = run(
        dir.path(),
        r#"open "$(echo once >> calls; printf rows.json)" | math sum
           open row.json | math sum n"#,
    );
    assert_eq!(out, "7\n9007199254740993\n");
    assert!(err.is_empty(), "{err}");
    assert_eq!(fs::read(dir.path().join("calls")).unwrap(), b"once\n");
}

#[test]
fn projected_files_keep_open_errors_and_the_document_size_limit() {
    let dir = tempfile::tempdir().unwrap();
    fs::File::create(dir.path().join("large.json"))
        .unwrap()
        .set_len(64 * 1024 * 1024 + 1)
        .unwrap();
    for (query, message) in [
        ("open large.json | count", "open: large.json: file exceeds"),
        ("open missing.jsonl | math sum n", "open: missing.jsonl:"),
        (
            "open missing.ndjson | sort-by n | take 2",
            "open: missing.ndjson:",
        ),
    ] {
        let (out, err) = run(dir.path(), &format!("{query}; echo $?"));
        assert_eq!(out, "1\n", "{query}: {err}");
        assert!(err.contains(message), "{query}: {err}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn opened_json_sum_fits_without_building_a_table_of_records() {
    let dir = tempfile::tempdir().unwrap();
    let rows = r#"{"n":7},"#.repeat(399_999);
    fs::write(
        dir.path().join("dense.json"),
        format!(r#"[{rows}{{"n":7}}]"#),
    )
    .unwrap();
    let (out, err) = run(
        dir.path(),
        "ulimit -v 131072 || exit 99; open dense.json | math sum n",
    );
    assert_eq!(out, "2800000\n", "{err}");
    assert!(err.is_empty(), "{err}");
}
