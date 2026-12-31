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

#[test]
fn short_json_prefix_validates_late_changes_to_a_long_run_of_records() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("events.json");
    let query = r#"open events.json | take 5 | to-ndjson; echo "$?" "${PIPESTATUS[*]}""#;
    let mut document = vec![b'['];
    let mut expected = String::new();
    for i in 0..4096 {
        let row = format!(r#"{{"n":{i},"v":true,"tag":"text"}}"#);
        document.extend_from_slice(row.as_bytes());
        document.push(b',');
        if i < 5 {
            expected.push_str(&row);
            expected.push('\n');
        }
    }
    // Switching decoder after the requested rows must neither duplicate
    // the prefix nor skip validation of the rest of the array.
    let offset = document.len();
    document.extend_from_slice(br#"{"tag":"a\"]},","v":[1e-3,{"n":null}]},false,[]]"#);
    fs::write(&file, &document).unwrap();
    let (out, err) = run(dir.path(), query);
    assert_eq!(out, format!("{expected}0 0 0 0\n"), "{err}");
    assert!(err.is_empty(), "{err}");

    for (tail, diagnostic) in [
        (
            &b"{\"n\":4096,\"v\":true,\"tag\":\"te\xfft\"}]"[..],
            "invalid UTF-8",
        ),
        (br#"{"n":4096,"v":true,"tag":"te\uD800"}]"#, "escape"),
        (br#"{"n":0001,"v":true,"tag":"text"}]"#, "invalid number"),
        (
            br#"{"n":1e400,"v":true,"tag":"text"}]"#,
            "number out of range",
        ),
        (br#"{"n":4096,"v":true,"tag":"text"]}]"#, "expected"),
        (br#"{"n":4096,"v":[{"x":[1,]}]}]"#, "trailing comma"),
        (b" \r\n]", "trailing comma"),
        (b"null] garbage", "trailing characters"),
        (b"null]\r\ntrue\r\ninvalid", "record on line 3"),
    ] {
        document.truncate(offset);
        document.extend_from_slice(tail);
        fs::write(&file, &document).unwrap();
        let (out, err) = run(dir.path(), query);
        assert_eq!(out, "1 1 1 1\n", "{diagnostic}: {err}");
        assert!(err.contains(diagnostic), "{diagnostic}: {err}");
    }
}

#[test]
fn short_json_prefix_checks_each_restart_after_an_escaped_sixth_record() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("events.json");
    let query = r#"open events.json | take 5 | to-ndjson; echo "$?" "${PIPESTATUS[*]}""#;
    let mut bytes = br#"[{"n":0},{"n":1},{"n":2},{"n":3},{"n":4}"#.to_vec();
    let regular = br#"{"n":1234,"tag":"text"}"#;
    let mut seams = Vec::new();
    // The very first discarded row needs the escape decoder. Separate
    // later exceptions by runs long enough to resume batch validation.
    for exceptional in [
        r#"{"n":1234,"tag":"te\u0078t"}"#,
        r#"{"n":1.25e3,"tag":"text"}"#,
        r#"{"n":12345,"tag":"雪"}"#,
        r#"{"n":1234,"tag":"a\"],b"}"#,
    ] {
        bytes.push(b',');
        bytes.extend_from_slice(exceptional.as_bytes());
        seams.push(bytes.len());
        for _ in 0..512 {
            bytes.push(b',');
            bytes.extend_from_slice(regular);
        }
    }
    let last = bytes.len() - regular.len();
    bytes.push(b']');
    fs::write(&file, &bytes).unwrap();
    let (out, err) = run(dir.path(), query);
    assert!(err.is_empty(), "{err}");
    assert_eq!(
        out,
        "{\"n\":0}\n{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n{\"n\":4}\n0 0 0 0\n"
    );

    // Check the delimiter and first regular record at each handoff, then
    // the last record where there is no full validation window left.
    let number = br#"{"n":"#.len();
    let text = br#"{"n":1234,"tag":""#.len();
    let mut damage = vec![
        (last - 1, b';', "expected"),
        (last + number, b'0', "invalid number"),
        (last + text, 0xff, "invalid UTF-8"),
    ];
    for comma in seams {
        damage.push((comma, b';', "expected"));
        damage.push((comma + 1 + number, b'0', "invalid number"));
        damage.push((
            comma + 1 + 256 * (regular.len() + 1) + text,
            0xff,
            "invalid UTF-8",
        ));
    }
    for (at, byte, diagnostic) in damage {
        let mut invalid = bytes.clone();
        invalid[at] = byte;
        fs::write(&file, invalid).unwrap();
        let (out, err) = run(dir.path(), query);
        assert_eq!(out, "1 1 1 1\n", "byte {at}: {err}");
        assert!(err.contains(diagnostic), "byte {at}: {diagnostic}: {err}");
    }
}

#[test]
fn short_json_prefix_restarts_at_the_first_record_on_ndjson_fallback() {
    let dir = tempfile::tempdir().unwrap();
    // Enough array members for take 5, but the second line makes that
    // entire array a single record. Keep the first spelling of a duplicate
    // key in position and its last value in the retained record.
    let first = r#"[{"z":0,"a":null,"z":9007199254740993},1,2,3,4,5]"#;
    fs::write(
        dir.path().join("events.json"),
        format!("{first}\r\ntrue\r\n\r\n[6,7]\r\n8\r\nnull\r\n9\r\n"),
    )
    .unwrap();
    let (out, err) = run(dir.path(), "open events.json | take 5 | to-ndjson");
    assert!(err.is_empty(), "{err}");
    assert_eq!(
        out,
        "[{\"z\":9007199254740993,\"a\":null},1,2,3,4,5]\ntrue\n[6,7]\n8\nnull\n"
    );
}

#[test]
fn short_json_prefix_checks_middle_rows_and_delimiters_with_full_lookahead() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("events.json");
    let query = r#"open events.json | take 2 | to-ndjson; echo "$?" "${PIPESTATUS[*]}""#;
    // Alternate layouts across both digit-width changes. Leave many more
    // records after the damaged one so it cannot fall in a short final read.
    let rows: Vec<_> = (9..137)
        .map(|n| {
            if n % 2 == 0 {
                format!(r#"{{"n":{n},"ignored":true}}"#)
            } else {
                format!(r#"{{"tag":"ok","n":{n}}}"#)
            }
        })
        .collect();
    let before = rows[..55].join(",");
    let after = rows[56..].join(",");
    let middle = rows[55].as_str();
    for (separator, row, end, diagnostic) in [
        (",", middle, "]", ""),
        (" \t\r\n,\r\n\t ", middle, "]", ""),
        (",", r#"{"n":64,"ignored":truX}"#, "]", "expected"),
        (",", r#"{"n":64,"ignored":true]"#, "]", "expected"),
        (" ,\t, ", middle, "]", "expected"),
        ("\t, ", middle, "\r\n, \t\n]", "trailing comma"),
    ] {
        let doc = format!("  [{before}{separator}{row}{separator}{after}{end}");
        fs::write(&file, doc).unwrap();
        let (out, err) = run(dir.path(), query);
        if diagnostic.is_empty() {
            assert!(err.is_empty(), "{err}");
            assert_eq!(
                out,
                "{\"tag\":\"ok\",\"n\":9}\n{\"n\":10,\"ignored\":true}\n0 0 0 0\n"
            );
        } else {
            assert_eq!(out, "1 1 1 1\n", "{row} {separator:?}: {err}");
            assert!(err.contains(diagnostic), "{diagnostic}: {err}");
        }
    }
}

#[test]
fn json_width_changes_recheck_unicode_and_escapes_beyond_the_selected_rows() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("rows.json");
    // Let the width table fill, then change a record far from either end.
    // The first and last records also require the scalar decoder.
    let mut bytes = br#"[{"a":0,"\u0061":"\u96ea"},"#.to_vec();
    let mut middle = 0;
    for n in 1000..3000 {
        let label = if n % 2 == 0 { "林" } else { "森" }.repeat(1 + n % 19);
        if n == 2000 {
            middle = bytes.len();
        }
        bytes.extend_from_slice(format!(r#"{{"n":{n},"label":"{label}"}}, "#).as_bytes());
    }
    bytes.extend_from_slice(br#"{"n":1.25e1}]"#);
    fs::write(&file, &bytes).unwrap();
    let (out, err) = run(
        dir.path(),
        "open rows.json | take 1 | to-ndjson; open rows.json | last 1 | to-ndjson; open rows.json | count",
    );
    assert_eq!(out, "{\"a\":\"雪\"}\n{\"n\":12.5}\n2002\n", "{err}");
    assert!(err.is_empty(), "{err}");

    let label = middle + br#"{"n":2000,"label":""#.len();
    for (at, replacement, diagnostic) in [
        (label + 1, b"\xff".as_slice(), "invalid UTF-8"),
        (label, b"\xed\xa0\x80", "invalid UTF-8"),
        (middle + 5, b"0", "invalid number"),
    ] {
        let mut invalid = bytes.clone();
        invalid[at..at + replacement.len()].copy_from_slice(replacement);
        fs::write(&file, invalid).unwrap();
        for stage in ["take 1", "last 1", "count"] {
            let query = format!(r#"open rows.json | {stage}; echo "$?" "${{PIPESTATUS[*]}}""#);
            let (out, err) = run(dir.path(), &query);
            assert_eq!(out, "1 1 1\n", "{stage}: {err}");
            assert!(err.contains(diagnostic), "{stage}: {err}");
        }
    }
}

#[test]
fn filtered_slices_keep_original_records_and_missing_field_rules() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("rows.json"),
        r#"[{"n":0,"n":9007199254740993,"id":1},{"n":"01","id":2},
            {"id":3},{"n":null,"id":4},{"n":"1","id":5},{"n":1.5e1,"id":6},
            {"n":-1,"id":7},{"\u006e":9,"id":8,"nested":[1,2]}]"#,
    )
    .unwrap();
    let (out, err) = run(
        dir.path(),
        r#"open rows.json | where n -gt 9007199254740992 | take 1 | to-ndjson
           open rows.json | where n '!=' '' | last 2 | to-ndjson
           open rows.json | where n = '' | first | to-ndjson
           open rows.json | where n = 01 | columns | to-ndjson
           open rows.json | where n = 01 | values | to-ndjson
           open rows.json | where n = missing | values | to-ndjson
           open rows.json | where n -gt 0 | first 0 | count
           echo "$?" "${PIPESTATUS[*]}""#,
    );
    assert!(err.is_empty(), "{err}");
    assert_eq!(
        out,
        concat!(
            "{\"n\":9007199254740993,\"id\":1}\n",
            "{\"n\":-1,\"id\":7}\n",
            "{\"n\":9,\"id\":8,\"nested\":[1,2]}\n",
            "{\"n\":null,\"id\":4}\n",
            "\"n\"\n\"id\"\n\"01\"\n2\nnull\n0\n0 0 0 0 0\n"
        )
    );
}

#[test]
fn filtered_slices_validate_documents_preserve_line_laziness_and_expand_once() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("bad.json"), r#"[{"n":2},{"n":3},]"#).unwrap();
    fs::write(dir.path().join("bad.jsonl"), "{\"n\":2}\ninvalid\n").unwrap();
    fs::write(
        dir.path().join("lines.json"),
        "[{\"n\":2},{\"n\":4}]\n{\"n\":3}\n",
    )
    .unwrap();
    let (out, err) = run(
        dir.path(),
        r#"open bad.json | where n -gt 1 | take 1 | to-ndjson
           echo "$?" "${PIPESTATUS[*]}"
           open bad.json | where n -gt 1 | last 0
           echo "$?" "${PIPESTATUS[*]}"
           open bad.jsonl | where n -gt 1 | first | to-ndjson
           open lines.json | where n -gt 1 | take 1 | to-ndjson
           open lines.json | where n -gt 0 | take "$(echo called >> calls; echo 1)" | to-ndjson"#,
    );
    assert_eq!(
        out, "1 1 1 1 1\n1 1 1 1\n{\"n\":2}\n{\"n\":3}\n{\"n\":3}\n",
        "{err}"
    );
    assert_eq!(err.matches("trailing comma").count(), 2, "{err}");
    assert_eq!(fs::read(dir.path().join("calls")).unwrap(), b"called\n");
}

#[test]
fn filtered_tail_keeps_order_across_the_general_decoder_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let nested = format!("{}0{}", "[".repeat(12), "]".repeat(12));
    let rows = format!(r#"[{{"n":1}},{{"n":2}},{{"n":3,"a":{nested}}},{{"n":0}},{{"n":4}}]"#);
    fs::write(dir.path().join("rows.json"), rows).unwrap();
    let (out, err) = run(
        dir.path(),
        "open rows.json | where n -gt 0 | last 3 | get n | to-ndjson",
    );
    assert_eq!(out, "2\n3\n4\n", "{err}");
    assert!(err.is_empty(), "{err}");
}

#[cfg(target_os = "linux")]
#[test]
fn filtered_json_windows_fit_without_materializing_all_matching_records() {
    let dir = tempfile::tempdir().unwrap();
    let rows = r#"{"n":7,"tag":"text"},"#.repeat(249_999);
    fs::write(
        dir.path().join("rows.json"),
        format!(r#"[{rows}{{"n":9}}]"#),
    )
    .unwrap();
    let (out, err) = run(
        dir.path(),
        r#"ulimit -v 131072 || exit 99
           open rows.json | where n -gt 7 | take 5 | math sum n
           open rows.json | where n -gt 0 | last 5 | math sum n"#,
    );
    assert_eq!(out, "9\n37\n", "{err}");
    assert!(err.is_empty(), "{err}");
}
