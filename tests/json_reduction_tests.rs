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
fn projected_means_divide_the_exact_mixed_total() {
    // Both integer endpoints round to powers of two as f64. Their sum
    // is actually -1, making the final ratio an integer.
    let rows = br#"[{"k":1,"m":0},{"k":0,"m":1e16},
        {"k":0,"m":9223372036854775807},{"k":0,"m":-9223372036854775808}]"#;
    for stage in ["where k = 0", "last 3"] {
        check(
            rows,
            &format!("{stage} | math avg m"),
            "3333333333333333\nstatus 0 0 0 0\n",
            "",
        );
        check(
            rows,
            &format!("{stage} | summarize count avg m | to-ndjson"),
            "{\"count\":3,\"avg_m\":3333333333333333}\nstatus 0 0 0 0 0\n",
            "",
        );
    }
    // 9007199254740997 / 5 is closer to .5 than to .25 in binary64.
    check(
        b"[0,1.0,1,1,9007199254740993,1]",
        "skip 1 | math avg",
        "1801439850948199.5\nstatus 0 0 0 0\n",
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
    success("[0.1,0.2,0.3]", "math avg", "0.2");
    success("[1e50,1,1e100,-1e50,-1e100]", "math sum", "1");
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

#[test]
fn complete_document_slices_validate_the_tail_and_retain_the_selected_rows() {
    for stage in ["first", "take 0", "last 1", "summarize --by n count"] {
        check(b"[1,2,]", stage, "status 1 1 1\n", "trailing comma");
        check(b"[1,2]\nbad", stage, "status 1 1 1\n", "record on line 2");
    }
    success("[1,2,3]", "first", "1");
    success("[1,2,3]", "take 2", "1\n2");
    success("[1,2,3]", "last 2", "2\n3");
    success("[1,2,3]", &format!("last {}", usize::MAX), "1\n2\n3");
    success("[1,2]\n3\n4", "last 2", "3\n4");
    check(b"[1,2]", "last 0", "status 0 0 0\n", "");
    check(b"[]", "take 8", "status 0 0 0\n", "");
}

#[test]
fn document_groups_keep_the_same_order_as_a_drained_stream() {
    let dir = tempfile::tempdir().unwrap();
    let input = br#"[{"k":1,"x":7},{"k":"1","x":"2"},{"k":1,"x":5},{"x":3},{}]"#;
    let tail = " | summarize --by k count first x last x sum x | to-ndjson";
    let direct = run(dir.path(), &format!("from-json{tail}"), input);
    let streamed = run(dir.path(), &format!("from-json --stream{tail}"), input);
    assert_eq!(direct, streamed);
    assert!(direct.1.is_empty(), "{direct:?}");
    assert_eq!(
        direct.0,
        concat!(
            "{\"k\":1,\"count\":2,\"first_x\":7,\"last_x\":5,\"sum_x\":12}\n",
            "{\"k\":\"1\",\"count\":1,\"first_x\":\"2\",\"last_x\":\"2\",\"sum_x\":2}\n",
            "{\"k\":null,\"count\":2,\"first_x\":3,\"last_x\":null,\"sum_x\":3}\n",
            "status 0 0 0 0\n"
        )
    );
    let (out, err) = run(
        dir.path(),
        "from-json | summarize count | get count",
        b"[1,2]\n3\n4",
    );
    assert_eq!(out, "3\nstatus 0 0 0 0\n", "{err}");
    check(
        br#"[{"n":9223372036854775807},{"n":1}]"#,
        "summarize sum n",
        "status 1 0 1\n",
        "summarize: sum_n:",
    );
}

#[test]
fn projected_reductions_validate_unselected_fields_and_keep_the_last_duplicate() {
    for stage in ["count", "math median n", "math sum n", "math product n"] {
        for (data, why) in [
            (
                br#"[{"n":2,"other":{"v":1e999}}]"#.as_slice(),
                "number out of range",
            ),
            (
                br#"[{"n":2,"other":["\uD800"]}]"#,
                "unexpected end of hex escape",
            ),
        ] {
            check(data, stage, "status 1 1 1\n", why);
        }
    }
    let rows = r#"[{"n":-1,"\u006e":4},{"n":2},{"n":1,"n":[]},{"n":5,"n":null}]"#;
    success(rows, "math median n", "3");
    success(rows, "math product n", "8");
    success("[1,2]\n3\n5\n", "math product", "15");
    success("[1,2]\n3\n5\n", "math median", "4");
    check(b"[]", "math median", "status 1 0 1\n", "no numeric values");
}

#[test]
fn streamed_reductions_attribute_failures_to_the_reader_or_the_consumer() {
    let dir = tempfile::tempdir().unwrap();
    let pipeline = |source: &str, stage: &str| {
        run(
            dir.path(),
            &format!("range 1..5 | {source} rows | {stage} | to-ndjson"),
            b"",
        )
    };
    for (source, bad, diagnostic, empty) in [
        (
            "from-json --stream",
            r#"[{"n":1},{"n":2},{"n":3},]"#,
            "array element 4: trailing comma",
            r#"[{"n":"non-numeric"}]"#,
        ),
        (
            "from-ndjson --strict",
            "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n!\n",
            "line 4, column 1: invalid JSON",
            r#"{"n":"non-numeric"}"#,
        ),
        (
            "from-csv",
            "n\n1\n2\n3\n\"oops",
            "record 5: unterminated quoted field",
            "n\nnon-numeric\n",
        ),
    ] {
        fs::write(dir.path().join("rows"), bad).unwrap();
        for stage in ["count", "math avg n", "summarize count p95 n"] {
            for (prefix, status) in [
                ("", "status 1 0 1 1 1\n"),
                ("where n -gt 0 | ", "status 1 0 1 1 1 1\n"),
            ] {
                let (out, err) = pipeline(source, &format!("{prefix}{stage}"));
                assert_eq!(out, status, "{source} | {prefix}{stage}: {err}");
                assert!(
                    err.contains(diagnostic),
                    "{source} | {prefix}{stage}: {err}"
                );
                assert_eq!(err.lines().count(), 1, "{err}");
            }
        }
        fs::write(dir.path().join("rows"), empty).unwrap();
        let (out, err) = pipeline(source, "math avg n");
        assert_eq!(out, "status 1 0 0 1 1\n", "{source}: {err}");
        assert_eq!(err, "math: no numeric values\n");
    }
}

#[test]
fn projected_ndjson_preserves_duplicates_errors_and_status_in_both_input_modes() {
    let dir = tempfile::tempdir().unwrap();
    let input = br#"{"n":-1,"\u006e":3}
{"n":4,"bad":1e999}
{"n":"5"}
{"n":2,"n":null}
"#;
    fs::write(dir.path().join("rows.jsonl"), input).unwrap();
    for (path, stdin) in [("", input.as_slice()), (" rows.jsonl", &[][..])] {
        for (stage, expected) in [
            ("count", "3"),
            ("length", "3"),
            ("math sum n", "8"),
            ("math median n", "4"),
            ("math product n", "15"),
        ] {
            let (out, err) = run(dir.path(), &format!("from-ndjson{path} | {stage}"), stdin);
            assert_eq!(out, format!("{expected}\nstatus 0 0 0\n"), "{err}");
            assert!(err.is_empty(), "{err}");
            let (out, err) = run(
                dir.path(),
                &format!("from-ndjson --strict{path} | {stage}"),
                stdin,
            );
            assert_eq!(out, "status 1 1 1\n");
            assert!(
                err.contains("line 2, column 18: invalid JSON: number out of range"),
                "{err}"
            );
        }
    }
}

#[test]
fn ndjson_numeric_batches_resume_at_refills_and_report_the_first_bad_line() {
    let dir = tempfile::tempdir().unwrap();
    let mut input = String::new();
    for n in 0..500 {
        input.push_str(&format!("{{\"n\":-1,\"n\":{n},\"ok\":true}}\r\n"));
    }
    // Switch from a repeated layout to a missing field, nested data and
    // escaped duplicate, then start another run with a damaged suffix.
    input.push_str(concat!(
        "{\"m\":12}\n",
        "{\"n\":[12]}\n",
        "{\"n\":0,\"\\u006e\":2}\n",
        "\n",
        "{\"n\":4,\"x\":true}\n",
        "{\"n\":8,\"x\":true}\n",
        "{\"n\":99,\"x\":true}oops\n",
        "{\"n\":16,\"x\":true}"
    ));
    fs::write(dir.path().join("rows.jsonl"), &input).unwrap();
    for (path, stdin) in [("", input.as_bytes()), (" rows.jsonl", &[][..])] {
        for (stage, result) in [("math sum n", 124_780), ("count", 506)] {
            let (out, err) = run(dir.path(), &format!("from-ndjson{path} | {stage}"), stdin);
            assert_eq!(out, format!("{result}\nstatus 0 0 0\n"), "{err}");
            assert!(err.is_empty(), "{err}");
            let (out, err) = run(
                dir.path(),
                &format!("from-ndjson --strict{path} | {stage}"),
                stdin,
            );
            assert_eq!(out, "status 1 1 1\n", "{err}");
            assert!(err.contains("line 507, column 18: invalid JSON"), "{err}");
        }
    }
}

#[test]
fn ndjson_file_counts_only_valid_records_across_batches() {
    let dir = tempfile::tempdir().unwrap();
    // The first blank line puts the final CR and LF of this run on
    // opposite sides of a 64 KiB refill.
    let row = "{\"n\":12345,\"v\":true,\"tag\":\"z\"}\r\n";
    let block = row.repeat(2048);
    assert_eq!(block.len(), 64 * 1024);
    let bad = row.replace("12345", "01234");
    let data = format!(
        "\n{block}null\n[{{}}]\n \t\r\n{block}{bad}{}{{}}",
        row.repeat(16)
    );
    fs::write(dir.path().join("rows.jsonl"), data).unwrap();

    // The scalar, array and unterminated final object all count. Neither
    // blank lines nor the malformed integer do, even with no fields read.
    let (out, err) = run(dir.path(), "from-ndjson rows.jsonl | count", b"");
    assert_eq!(out, "4115\nstatus 0 0 0\n", "{err}");
    assert!(err.is_empty(), "{err}");
    let (out, err) = run(dir.path(), "from-ndjson --strict rows.jsonl | count", b"");
    assert_eq!(out, "status 1 1 1\n", "{err}");
    assert!(err.contains("line 4101, column"), "{err}");
}

#[test]
fn varying_numeric_layouts_validate_unselected_values_and_key_order() {
    // Exercise both sides of the bounded layout cache. A duplicate,
    // reordered key or missing field must change the selected sample.
    for extra in [0, 5, 6, 24] {
        let padding = r#""skip":0,"#.repeat(extra);
        let rows = [
            r#"{"tag":"a","n":1,"x":true}"#,
            r#"{"tag":"b","n":-0.25,"x":"ok"}"#,
            r#"{"tag":"c","n":"2.25","x":null}"#,
            r#"{"tag":"d","n":false,"x":23}"#,
            r#"{"tag":"e","n":5,"x":1,"n":3}"#,
            r#"{"tag":"f","x":7,"n":4}"#,
            r#"{"tag":"g","m":8,"x":2}"#,
            r#"{"tag":"h","n":1.5e1,"x":{}}"#,
        ]
        .map(|row| format!("{{{padding}{}", &row[1..]));
        success(&format!("[{}]", rows.join(",")), "math sum n", "25");
    }
    let dir = tempfile::tempdir().unwrap();
    let rows = [
        r#"{"tag":"a","n":1,"x":false}"#,
        r#"{"tag":"b","n":2,"x":"ok"}"#,
        r#"{"tag":"c","n":3,"x":true}"#,
        r#"{"tag":"d","n":4,"x":1e999}"#,
        r#"{"tag":"e","n":5,"x":null}"#,
    ];
    let lines = rows.join("\r\n");
    for (reader, result) in [
        ("from-ndjson", "11\nstatus 0 0 0\n"),
        ("from-ndjson --strict", "status 1 1 1\n"),
    ] {
        let (out, err) = run(
            dir.path(),
            &format!("{reader} | math sum n"),
            lines.as_bytes(),
        );
        assert_eq!(out, result, "{err}");
        if reader.ends_with("--strict") {
            assert!(
                err.contains("line 4, column") && err.contains("number out of range"),
                "{err}"
            );
        } else {
            assert!(err.is_empty(), "{err}");
        }
    }
    let array = format!("[{}]", rows.join(","));
    check(
        array.as_bytes(),
        "math sum n",
        "status 1 1 1\n",
        "number out of range",
    );
}

#[test]
fn rotating_numeric_layouts_keep_last_occurrences_and_validate_ignored_cells() {
    let dir = tempfile::tempdir().unwrap();
    let mut rows: Vec<_> = (0..300)
        .map(|i| match i % 3 {
            0 => format!(r#"{{"tag":{i},"n":-1,"n":{i},"ok":true}}"#),
            1 => format!(r#"{{"n": "{i}", "tag": false}}"#),
            _ => format!(r#"{{"other":{i},"n":{i}}}"#),
        })
        .collect();
    let sum = (0..300).sum::<i64>();
    success(
        &format!("[{}]", rows.join(",")),
        "math sum n",
        &sum.to_string(),
    );
    let read = |reader: &str, rows: &[String]| {
        run(
            dir.path(),
            &format!("{reader} | math sum n"),
            rows.join("\r\n").as_bytes(),
        )
    };
    let (out, err) = read("from-ndjson --strict", &rows);
    assert_eq!(out, format!("{sum}\nstatus 0 0 0\n"), "{err}");
    assert!(err.is_empty(), "{err}");

    rows.push(r#"{"tag":300,"n":-1,"n":300,"ok":1e999}"#.to_owned());
    rows.push(r#"{"n":7, "tag":false}"#.to_owned());
    let (out, err) = read("from-ndjson", &rows);
    assert_eq!(out, format!("{}\nstatus 0 0 0\n", sum + 7), "{err}");
    assert!(err.is_empty(), "{err}");
    let (out, err) = read("from-ndjson --strict", &rows);
    assert_eq!(out, "status 1 1 1\n", "{err}");
    assert!(
        err.contains("line 301, column") && err.contains("number out of range"),
        "{err}"
    );
    check(
        format!("[{}]", rows.join(",")).as_bytes(),
        "math sum n",
        "status 1 1 1\n",
        "number out of range",
    );
}

#[test]
fn hidden_rows_in_document_slices_are_validated_before_publication() {
    for query in ["take 1", "first 0", "last", "last 0"] {
        check(
            br#"[1,{"hidden":"\uD800"},3]"#,
            query,
            "status 1 1 1\n",
            "unexpected end of hex escape",
        );
        check(
            br#"[1,{"hidden":1e999},3]"#,
            query,
            "status 1 1 1\n",
            "number out of range",
        );
    }
    success("[0,1,2,3,4,5,6,7,8,9]", "last 3", "7\n8\n9");
    success("[1, 2]", "last 100000000", "1\n2");
}

#[test]
fn small_and_large_json_tails_keep_source_order_and_validate_skipped_rows() {
    let dir = tempfile::tempdir().unwrap();
    let records: Vec<_> = (0..5000)
        .map(|i| format!(r#"{{"n":{i},"note":"{}"}}"#, "x".repeat(60)))
        .collect();
    let input = format!("[{}]", records.join(","));
    for n in [1, 4096, 4097, 4999, 5000, 5001] {
        let script = format!("from-json | last {n} | get n");
        let (out, err) = run(dir.path(), &script, input.as_bytes());
        let expected = (5000_usize.saturating_sub(n)..5000)
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            out,
            format!("{expected}\nstatus 0 0 0 0\n"),
            "{script}: {err}"
        );
        assert!(err.is_empty(), "{err}");
    }
    let invalid = input.replacen(r#""n":0"#, r#""n":1e999"#, 1);
    for n in [1, 4096, 4097] {
        check(
            invalid.as_bytes(),
            &format!("last {n}"),
            "status 1 1 1\n",
            "number out of range",
        );
    }
}

#[test]
fn counted_slices_preserve_lengths_across_readers_and_later_stages() {
    let dir = tempfile::tempdir().unwrap();
    for (source, input) in [
        ("from-json", "[1,2,3]"),
        ("from-json --stream", "[1,2,3]"),
        ("from-ndjson --strict", "1\n2\n3"),
        ("from-csv", "n\n1\n2\n3"),
        ("range 1..3", ""),
    ] {
        for (op, expected) in [
            ("take 2 | length", 2),
            ("first | count", 1),
            ("last 0 | length", 0),
            ("last 2 | count", 2),
            ("drop 2 | count", 1),
            ("skip 7 | count", 0),
        ] {
            let script = format!("{source} | {op} | math sum");
            let (out, err) = run(dir.path(), &script, input.as_bytes());
            assert_eq!(out, format!("{expected}\nstatus 0 0 0 0 0\n"), "{script}");
            assert!(err.is_empty(), "{script}: {err}");
        }
    }
    success("[1,2,3]", "count", "3");
    // The first line is one array record in the NDJSON fallback.
    check(b"[1,2,3]\n4\n", "last 9 | count", "2\nstatus 0 0 0 0\n", "");
    check(
        b"[1,2,3]",
        "last -1 | count",
        "status 1 0 1 1\n",
        "non-negative",
    );
}

#[test]
fn counted_slices_validate_documents_and_preserve_stream_demand() {
    let dir = tempfile::tempdir().unwrap();
    for slice in ["last 0", "drop 99", "skip 99", "take 1"] {
        check(
            b"[1,{\"hidden\":1e999}]",
            &format!("{slice} | count"),
            "status 1 1 1 1\n",
            "number out of range",
        );
        let script = format!("from-ndjson --strict | {slice} | count");
        let (out, err) = run(dir.path(), &script, b"1\nbad\n");
        if slice == "take 1" {
            assert_eq!(out, "1\nstatus 0 0 0 0\n");
            assert!(err.is_empty());
        } else {
            assert_eq!(out, "status 1 1 1 1\n", "{script}: {err}");
            assert!(err.contains("from-ndjson: line 2"), "{script}: {err}");
        }
    }
    let (out, err) = run(
        dir.path(),
        "from-ndjson --strict | first 1 | length; read -r tail; echo \"$tail\"",
        b"1\nnext\n",
    );
    assert_eq!(out, "1\nnext\nstatus 0 0\n");
    assert!(err.is_empty());
}

#[test]
fn counted_slices_expand_substitutions_only_at_the_original_stage() {
    let dir = tempfile::tempdir().unwrap();
    let script = "from-json | last $(echo marker >> seen; echo 2) | count";
    let (out, _) = run(dir.path(), script, b"[1,2,3,]");
    assert_eq!(out, "status 1 1 1 1\n");
    let seen = dir.path().join("seen");
    assert!(!seen.exists());
    let (out, err) = run(dir.path(), script, b"[1,2,3]");
    assert_eq!(out, "2\nstatus 0 0 0 0\n");
    assert!(err.is_empty());
    assert_eq!(fs::read_to_string(seen).unwrap(), "marker\n");
}

#[test]
fn numeric_slices_count_rows_before_skipping_nonnumeric_cells() {
    let dir = tempfile::tempdir().unwrap();
    let lines = r#"{"n":99}
{"n":3,"n":null}
{"n":-5}
{"n":[1000]}
{"x":4}
{"n":"8"}
{"n":1,"\u006e":2}"#;
    let array = format!("[{}]", lines.lines().collect::<Vec<_>>().join(","));
    let csv = "x,n\r\n,99\r\n,\r\n,-5\r\n,\"ignored,\r\nvalue\"\r\n4\r\n,8\r\n,2";
    for (reader, input) in [
        ("from-json", array.as_str()),
        ("from-json --stream", array.as_str()),
        ("from-ndjson --strict", lines),
        ("from-csv", csv),
    ] {
        fs::write(dir.path().join("rows"), input).unwrap();
        for (stage, value) in [
            ("take 3 | math avg n", "47"),
            ("first | math max n", "99"),
            ("last 4 | math sum n", "10"),
            ("last 6 | math median n", "2"),
            ("skip 2 | math product n", "-80"),
            ("drop 3 | math min n", "-5"),
            ("drop 0 | math sum n", "104"),
            ("last 1 | math sum n | math sum", "2"),
        ] {
            for (file, stdin) in [("", input), (" rows", "")] {
                let script = format!("{reader}{file} | {stage}");
                let (out, err) = run(dir.path(), &script, stdin.as_bytes());
                let statuses = " 0".repeat(script.matches('|').count() + 1);
                assert_eq!(
                    out,
                    format!("{value}\nstatus 0{statuses}\n"),
                    "{script}: {err}"
                );
                assert!(err.is_empty(), "{script}: {err}");
            }
        }
    }
}

#[test]
fn numeric_slices_keep_boundary_sizes_order_and_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let rows = (1..=5010)
        .map(|n| format!(r#"{{"n":{n}}}"#))
        .collect::<Vec<_>>();
    let data = format!(
        r#"[{},{{"padding":"{}","\u006e":5011}}]"#,
        rows.join(","),
        "λ".repeat(36000)
    );
    let total = 5011usize * 5012 / 2;
    for n in [1, 4096, 4097, 5010, 5011, usize::MAX] {
        let skipped = 5011usize.saturating_sub(n);
        let prefix = skipped * (skipped + 1) / 2;
        for (slice, expected) in [("last", total - prefix), ("drop", prefix)] {
            if expected == 0 {
                continue;
            }
            for reader in ["from-json", "from-json --stream"] {
                let script = format!("{reader} | {slice} {n} | math sum n");
                let (out, err) = run(dir.path(), &script, data.as_bytes());
                assert_eq!(
                    out,
                    format!("{expected}\nstatus 0 0 0 0\n"),
                    "{script}: {err}"
                );
                assert!(err.is_empty(), "{script}: {err}");
            }
        }
    }
    check(
        b"[99,30]\n7\n8\n",
        "skip 1 | math sum",
        "15\nstatus 0 0 0 0\n",
        "",
    );
    check(
        b"[0,9007199254740993,1,-9007199254740992]",
        "last 3 | math sum",
        "2\nstatus 0 0 0 0\n",
        "",
    );
}

#[test]
fn numeric_slices_preserve_demand_and_original_failure_stage() {
    let dir = tempfile::tempdir().unwrap();
    for (source, input, tail) in [
        ("from-ndjson --strict", "1\nbad\n", "bad"),
        ("from-json --stream", "[1,bad]\n", "bad]"),
        ("from-csv", "n\n1\n2,extra\n", "2,extra"),
    ] {
        let field = if source == "from-csv" { " n" } else { "" };
        let script = format!(r#"{source} | first | math sum{field}; read -r rest; echo "$rest""#);
        let (out, err) = run(dir.path(), &script, input.as_bytes());
        assert_eq!(out, format!("1\n{tail}\nstatus 0 0\n"), "{script}: {err}");
        assert!(err.is_empty());
        for stage in ["last 0", "skip 4", "drop 1"] {
            let script = format!("{source} | {stage} | math sum{field}");
            let (out, err) = run(dir.path(), &script, input.as_bytes());
            assert_eq!(out, "status 1 1 1 1\n", "{script}: {err}");
            assert!(
                err.contains(source.split_whitespace().next().unwrap()),
                "{script}: {err}"
            );
            assert!(!err.contains("math:"), "{err}");
        }
    }
    check(
        b"[1,2,]",
        "take 1 | math sum",
        "status 1 1 1 1\n",
        "trailing comma",
    );
    for stage in ["last 0", "drop 2", "skip 2", "take 0"] {
        check(
            b"[1,2]",
            &format!("{stage} | math sum"),
            "status 1 0 0 1\n",
            "math: no numeric values",
        );
    }
    check(
        b"[9223372036854775807,1]",
        "last 2 | math sum",
        "status 1 0 0 1\n",
        "outside the i64 range",
    );
    let (out, err) = run(
        dir.path(),
        "range 1..5 | each {|x| $x / (5 - $x)} | last 2 | math sum",
        b"",
    );
    assert_eq!(out, "status 1 0 1 1 1\n");
    assert!(err.contains("division by zero"));
}

#[test]
fn sliced_math_substitutions_keep_their_evaluation_point() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"from-ndjson --strict | last 2 | math "$(printf m >> seen; echo sum)""#;
    let (out, err) = run(dir.path(), script, b"1\nbad\n");
    assert_eq!(out, "status 1 1 1 1\n", "{err}");
    assert!(!dir.path().join("seen").exists());
    let (out, err) = run(dir.path(), script, b"1\n2\n3\n");
    assert_eq!(out, "5\nstatus 0 0 0 0\n", "{err}");
    assert_eq!(fs::read(dir.path().join("seen")).unwrap(), b"m");
}
