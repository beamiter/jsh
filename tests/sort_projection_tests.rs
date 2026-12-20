//! A planned sort still observes every input error, keeps stable ties,
//! and preserves the usual scalar, singleton and table behavior of get.
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn run(dir: &Path, query: &str, stdin: &[u8], output: &str, error: &str) {
    let script = format!(r#"{query}; echo status "$?" "${{PIPESTATUS[*]}}""#);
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
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success(), "{script}: {result:?}");
    assert_eq!(String::from_utf8_lossy(&result.stderr), error, "{script}");
    assert_eq!(String::from_utf8_lossy(&result.stdout), output, "{script}");
}

fn check(rows: &[u8], strict: bool, query: &str, output: &str, error: &str) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("rows"), rows).unwrap();
    for file in ["", " rows"] {
        let options = if strict { " --strict" } else { "" };
        run(
            dir.path(),
            &format!("from-ndjson{options}{file} | {query} | to-ndjson"),
            if file.is_empty() { rows } else { b"" },
            output,
            error,
        );
    }
}

#[test]
fn projected_keys_preserve_types_ties_missing_fields_and_integer_precision() {
    let rows = br#"{"score":1}
{"score":-7,"score":1}
{"score":"1"}
{"score":true}
{"score":1.0}
{"score":"01"}
{"score":0,"\u0073core":9007199254740993}
{"score":9007199254740992}
{"score":"NaN"}
{"score":null}
{}
false
{"score":"tail"}"#;
    check(
        rows,
        true,
        "sort-by score | get score",
        concat!(
            "null\nnull\nnull\n1\n1\n\"1\"\ntrue\n1.0\n\"01\"\n",
            "9007199254740992\n9007199254740993\n\"NaN\"\n\"tail\"\n",
            "status 0 0 0 0 0\n"
        ),
        "",
    );
    check(
        rows,
        true,
        "sort-by -r score | get -i score",
        concat!(
            "\"tail\"\n\"NaN\"\n9007199254740993\n9007199254740992\n",
            "1\n1\n\"1\"\ntrue\n1.0\n\"01\"\nnull\nnull\nnull\n",
            "status 0 0 0 0 0\n"
        ),
        "",
    );
}

#[test]
fn projected_records_keep_native_table_rendering() {
    let dir = tempfile::tempdir().unwrap();
    let rows = b"{\"k\":{\"n\":3}}\n{\"k\":{\"n\":2}}\n";
    run(
        dir.path(),
        "from-ndjson | sort-by k | get k",
        rows,
        "n\n-\n2\n3\nstatus 0 0 0 0\n",
        "",
    );
}

#[test]
fn bounded_windows_keep_original_rows_and_stable_positions_through_fallbacks() {
    let rows = r#"{"k":2,"id":"a"}
{"id":"b","k":1}
{"k":true,"id":"c"}
{"id":"d","k":1.0,"nested":[{"k":0}]}
{"k":0,"\u006b":"1","id":"e"}
{"k":2,"id":"f"}
{"id":"g"}
{"k":null,"id":"h"}
{"k":1,"id":"水"}"#;
    for (query, expected) in [
        ("sort-by k | take 5", "\"g\"\n\"h\"\n\"b\"\n\"c\"\n\"d\"\n"),
        ("sort-by k | last 4", "\"e\"\n\"水\"\n\"a\"\n\"f\"\n"),
        ("sort-by -r k | take 4", "\"a\"\n\"f\"\n\"b\"\n\"c\"\n"),
        (
            "sort-by --reverse k | last 4",
            "\"e\"\n\"水\"\n\"h\"\n\"g\"\n",
        ),
    ] {
        check(
            rows.as_bytes(),
            true,
            &format!("{query} | get id"),
            &format!("{expected}status 0 0 0 0 0 0\n"),
            "",
        );
    }
    check(
        rows.as_bytes(),
        true,
        "sort-by k | reverse | select id | skip 2 | take 3",
        "{\"id\":\"水\"}\n{\"id\":\"e\"}\n{\"id\":\"d\"}\nstatus 0 0 0 0 0 0 0 0\n",
        "",
    );
    // A long descending run rotates the window before a tied cutoff
    // forces the transition to heap comparisons.
    let input = [8, 7, 6, 5, 4, 3, 4, 2]
        .iter()
        .enumerate()
        .map(|(i, k)| format!("{{\"id\":{i},\"k\":{k}}}\n"))
        .collect::<String>();
    for (query, expected) in [
        ("sort-by k | take 3", "7\n5\n4\n"),
        ("sort-by -r k | last 3", "6\n5\n7\n"),
    ] {
        check(
            input.as_bytes(),
            true,
            &format!("{query} | get id"),
            &format!("{expected}status 0 0 0 0 0 0\n"),
            "",
        );
    }
    check(
        rows.as_bytes(),
        true,
        "sort-by k | skip 4 | first 2",
        concat!(
            "{\"id\":\"d\",\"k\":1.0,\"nested\":[{\"k\":0}]}\n",
            "{\"k\":\"1\",\"id\":\"e\"}\nstatus 0 0 0 0 0 0\n"
        ),
        "",
    );
}

#[test]
fn singleton_get_errors_still_belong_to_get_and_use_original_field_names() {
    let rows = b"bad\r\n\n{\"socre\":1}\r\n\n";
    check(
        rows,
        false,
        "sort-by score | get score",
        "status 1 0 0 1 1\n",
        "get: path 'score' not found, did you mean 'socre'?\n",
    );
    check(
        rows,
        false,
        "sort-by score | get --optional score",
        "null\nstatus 0 0 0 0 0\n",
        "",
    );
    check(
        b"{\"-r\":null}",
        true,
        "sort-by -- -r | get -- -r",
        "null\nstatus 0 0 0 0 0\n",
        "",
    );
    check(
        b" \n\t",
        true,
        "sort-by score | get score",
        "status 0 0 0 0 0\n",
        "",
    );
}

#[test]
fn document_windows_preserve_the_validated_prefix_when_the_decoder_changes() {
    let dir = tempfile::tempdir().unwrap();
    let rows = br#"[{"k":2,"id":"a"},{"k":1,"id":"b"},{"k":2,"k":1,"id":"c"},{"k":5,"\u006b":1,"id":"d","other":[]},{"id":"e","k":0}]"#;
    fs::write(dir.path().join("rows"), rows).unwrap();
    for (reader, input) in [
        ("from-json", rows.as_slice()),
        ("from-json rows", &[][..]),
        ("from-json --stream", rows.as_slice()),
        ("from-json --stream rows", &[][..]),
    ] {
        run(
            dir.path(),
            &format!("{reader} | sort-by k | first 3 | get id | to-ndjson"),
            input,
            "\"e\"\n\"b\"\n\"c\"\nstatus 0 0 0 0 0 0\n",
            "",
        );
        run(
            dir.path(),
            &format!("{reader} | sort-by k | get k | to-ndjson"),
            input,
            "0\n1\n1\n1\n2\nstatus 0 0 0 0 0\n",
            "",
        );
    }
}

#[test]
fn streamed_sorts_keep_short_rows_escaped_cells_and_stable_ties() {
    let dir = tempfile::tempdir().unwrap();
    let rows = b"\xef\xbb\xbfid,n,note\r\na,2,first\r\nb,1,\"line\r\nbreak\"\r\nc\r\nd,1,\"two \"\"quotes\"\"\"\r\ne,0,\r\nf,1,tail\r\n";
    fs::write(dir.path().join("rows.csv"), rows).unwrap();
    for (reader, input) in [
        ("from-csv", rows.as_slice()),
        ("from-csv rows.csv", &[][..]),
    ] {
        for (stage, expected) in [
            ("get n", "0\n1\n1\n1\n2\n\"\"\n"),
            (
                "first 4",
                concat!(
                    "{\"id\":\"e\",\"n\":0,\"note\":\"\"}\n",
                    "{\"id\":\"b\",\"n\":1,\"note\":\"line\\r\\nbreak\"}\n",
                    "{\"id\":\"d\",\"n\":1,\"note\":\"two \\\"quotes\\\"\"}\n",
                    "{\"id\":\"f\",\"n\":1,\"note\":\"tail\"}\n",
                ),
            ),
            (
                "last 3",
                concat!(
                    "{\"id\":\"f\",\"n\":1,\"note\":\"tail\"}\n",
                    "{\"id\":\"a\",\"n\":2,\"note\":\"first\"}\n",
                    "{\"id\":\"c\",\"n\":\"\",\"note\":\"\"}\n",
                ),
            ),
        ] {
            run(
                dir.path(),
                &format!("{reader} | sort-by n | {stage} | to-ndjson"),
                input,
                &format!("{expected}status 0 0 0 0 0\n"),
                "",
            );
        }
    }
}

#[test]
fn sorted_streams_report_late_errors_before_publishing_a_window() {
    let dir = tempfile::tempdir().unwrap();
    for (reader, input, error) in [
        (
            "from-csv",
            "id,n\r\na,2\r\nb,1\r\nc,0,extra\r\n",
            "from-csv: record 4: expected at most 2 fields, found 3",
        ),
        (
            "from-csv",
            "id,n\r\na,2\r\nb,1\r\nc,\"0\r\n",
            "from-csv: record 4: unterminated quoted field",
        ),
        (
            "from-json --stream",
            r#"[{"n":1},{"n":3},]"#,
            "from-json: array element 3: trailing comma in array",
        ),
        (
            "from-json --stream",
            r#"[{"n":1},{"n":3}] 0"#,
            "from-json: array element 2: trailing data after array",
        ),
        (
            "from-json --stream",
            r#"[{"n":1},{"n":3}{}]"#,
            "from-json: array element 2: trailing characters at line 1 column 8",
        ),
    ] {
        for stage in ["take 0", "get n", "first 1"] {
            run(
                dir.path(),
                &format!("{reader} | sort-by n | {stage} | to-ndjson"),
                input.as_bytes(),
                "status 1 1 1 1 1\n",
                &format!("jsh: {error}\n"),
            );
        }
    }
}

#[test]
fn split_members_are_committed_once_when_sorting_streams() {
    let dir = tempfile::tempdir().unwrap();
    // Try both sides of the buffered array boundary, including the
    // whitespace between a compact object and its delimiter.
    let first = r#"[{"n":3,"id":"a","pad":""#;
    let end = r#""}  ,{"n":1,"id":"b"},{"n":1,"id":"c"},{"n":2,"id":"d"}]"#;
    for offset in 0..=5 {
        let padding = "x".repeat(65536 - first.len() - offset);
        fs::write(
            dir.path().join("rows.json"),
            format!("{first}{padding}{end}"),
        )
        .unwrap();
        run(
            dir.path(),
            "from-json --stream rows.json | sort-by n | first 4 | get id | to-ndjson",
            b"",
            "\"b\"\n\"c\"\n\"d\"\n\"a\"\nstatus 0 0 0 0 0 0\n",
            "",
        );
    }

    // One encoded candidate is too large for its share of the window.
    // The full row path must sort it alongside the smaller records.
    let csv = format!(
        "id,n,pad\nfirst,1,\"{}\"\nsecond,1,x\nthird,0,y\n",
        "a,b\n".repeat(20_000)
    );
    fs::write(dir.path().join("rows.csv"), csv).unwrap();
    run(
        dir.path(),
        "from-csv rows.csv | sort-by n | first 256 | get id | to-ndjson",
        b"",
        "\"third\"\n\"first\"\n\"second\"\nstatus 0 0 0 0 0 0\n",
        "",
    );
}

#[test]
fn document_sort_defers_output_and_preserves_fallback_errors_and_suggestions() {
    let dir = tempfile::tempdir().unwrap();
    for query in [
        "sort-by k | take 0",
        "sort-by k | first",
        "sort-by k | get k",
    ] {
        run(
            dir.path(),
            &format!("from-json | {query} | to-ndjson"),
            br#"[{"k":1},{"k":3},]"#,
            "status 1 1 1 1 1\n",
            "jsh: cannot parse pipeline input as JSON: trailing comma at line 1 column 18\n",
        );
    }
    run(
        dir.path(),
        "from-json | sort-by score | get score | to-ndjson",
        br#"[{"socre":4}]"#,
        "status 1 0 0 1 1\n",
        "get: path 'score' not found, did you mean 'socre'?\n",
    );
    // The top-level array is just the first row in this NDJSON document.
    run(
        dir.path(),
        "from-json | sort-by k | get k | to-ndjson",
        b"[{\"k\":1}]\n{\"k\":2}\n",
        "null\n2\nstatus 0 0 0 0 0\n",
        "",
    );
}

#[test]
fn sorted_input_must_validate_even_rejected_rows_and_empty_windows() {
    let prefix = b"{\"k\":1}\r\n\n{\"k\":2}\r\n";
    let dirty = [prefix.as_slice(), b"{\"k\":99}garbage\n{\"k\":0}"].concat();
    for query in [
        "sort-by k | take 0",
        "sort-by k | first",
        "sort-by k | last 1",
        "sort-by k | get k",
    ] {
        check(
            &dirty,
            true,
            query,
            "status 1 1 1 1 1\n",
            "jsh: from-ndjson: line 4, column 9: invalid JSON: trailing characters\n",
        );
        check(
            &[prefix.as_slice(), b"{\"k\":9,\"x\":\"\xff\"}"].concat(),
            true,
            query,
            "status 1 1 1 1 1\n",
            "jsh: from-ndjson: line 4, column 13: invalid UTF-8\n",
        );
    }
    check(
        &dirty,
        false,
        "sort-by k | take 2",
        "{\"k\":0}\n{\"k\":1}\nstatus 0 0 0 0 0\n",
        "",
    );
}

#[test]
fn very_long_records_and_computed_columns_keep_full_decoder_behavior() {
    let rows = format!(
        "{{\"k\":1,\"id\":3}}\r\n{{\"x\":\"{}\",\"k\":0,\"id\":2}}\r\n{{\"k\":-1,\"id\":1}}",
        "x".repeat(90_000)
    );
    for query in ["sort-by k | first 2", "sort-by k | last 2"] {
        let sorted = if query.ends_with("first 2") {
            "1\n2"
        } else {
            "2\n3"
        };
        check(
            rows.as_bytes(),
            true,
            &format!("{query} | get id"),
            &format!("{sorted}\nstatus 0 0 0 0 0 0\n"),
            "",
        );
    }
    check(
        rows.as_bytes(),
        true,
        &format!("sort-by k | take {} | get id", usize::MAX),
        "1\n2\n3\nstatus 0 0 0 0 0 0\n",
        "",
    );
    check(
        rows.as_bytes(),
        true,
        r#"sort-by "$(printf s >&2; printf k)" | get "$(printf g >&2; printf id)""#,
        "1\n2\n3\nstatus 0 0 0 0 0\n",
        "sg",
    );
    check(
        rows.as_bytes(),
        true,
        "sort-by k | get k",
        "-1\n0\n1\nstatus 0 0 0 0 0\n",
        "",
    );
}

#[test]
fn sort_windows_look_through_get_without_changing_singleton_errors_or_suggestions() {
    let rows = b"{\"k\":2,\"name\":\"b\"}\n{\"k\":1}\n{\"k\":3,\"socre\":9}\n";
    for query in ["sort-by k | get -2", "sort-by -r k | get 1"] {
        check(
            rows,
            true,
            query,
            "{\"k\":2,\"name\":\"b\"}\nstatus 0 0 0 0 0\n",
            "",
        );
    }
    check(
        rows,
        true,
        "sort-by k | get name | first",
        "null\nstatus 0 0 0 0 0 0\n",
        "",
    );
    check(
        rows,
        true,
        "sort-by k | skip 2 | get score | first",
        "status 1 0 0 0 1 1 1\n",
        "get: path 'score' not found, did you mean 'socre'?\n",
    );
    // The suggestion comes from a record other than the indexed one.
    check(
        rows,
        true,
        "sort-by k | get 0.score",
        "status 1 0 0 1 1\n",
        "get: path '0.score' not found, did you mean 'socre'?\n",
    );
    check(
        rows,
        true,
        "sort-by k | get -i 0.score",
        "null\nstatus 0 0 0 0 0\n",
        "",
    );
}

#[test]
fn sorted_columns_work_after_other_readers_and_pure_transforms() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("rows.csv"), "k,id\n1,2\n0,3\n1,4\n").unwrap();
    fs::write(
        dir.path().join("rows.json"),
        br#"[{"k":1,"id":2},{"k":0,"id":3},{"k":1,"id":4}]"#,
    )
    .unwrap();
    fs::write(dir.path().join("one.json"), br#"[{"socre":4}]"#).unwrap();
    let run = |query: &str, stdout: &str, stderr: &str| {
        run(
            dir.path(),
            &format!("{query} | to-ndjson"),
            b"",
            stdout,
            stderr,
        )
    };
    for source in [
        "from-json rows.json",
        "from-json --stream rows.json",
        "from-csv rows.csv",
    ] {
        run(
            &format!("{source} | sort-by -r k | get k"),
            "1\n1\n0\nstatus 0 0 0 0 0\n",
            "",
        );
    }
    run(
        "from-json --stream one.json | sort-by score | get score",
        "status 1 0 0 1 1\n",
        "get: path 'score' not found, did you mean 'socre'?\n",
    );
    run(
        "from-json --stream one.json | sort-by score | get --optional score",
        "null\nstatus 0 0 0 0 0\n",
        "",
    );
    run(
        "range 1..1 | wrap k | sort-by k | get k",
        "1\nstatus 0 0 0 0 0 0\n",
        "",
    );
    run(
        "range 1..4 | wrap k | sort-by -r k | get k",
        "4\n3\n2\n1\nstatus 0 0 0 0 0 0\n",
        "",
    );
    for query in ["first", "get k"] {
        run(
            &format!("range 1..4 | each {{|n| 8 / (4 - $n)}} | wrap k | sort-by k | {query}"),
            "status 1 0 1 1 1 1 1\n",
            "jsh: division by zero\n",
        );
    }
    run(
        "range 1..4 | each {|n| 8 / (4 - $n)} | wrap k | sort-by k | get k | take 0",
        "status 1 0 1 1 1 1 1 1\n",
        "jsh: division by zero\n",
    );
}
