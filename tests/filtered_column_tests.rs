//! Filtering and projecting a column must preserve values, source errors and
//! the evaluation order of later stages for both file and standard input.
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

fn check(source: &str, input: &str, stages: &str, stdout: &str, stderr: &str) {
    check_bytes(source, input.as_bytes(), stages, stdout, stderr);
}

fn check_bytes(source: &str, input: &[u8], stages: &str, stdout: &str, stderr: &str) {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("rows"), input).unwrap();
    for (file, stdin) in [("", input), (" rows", &[][..])] {
        let script = format!(r#"{source}{file} | {stages}; echo status "$?" "${{PIPESTATUS[*]}}""#);
        let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &script])
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env_remove("JSH_SESSION_ID")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin).unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success(), "{script}: {result:?}");
        assert_eq!(String::from_utf8_lossy(&result.stderr), stderr, "{script}");
        assert_eq!(String::from_utf8_lossy(&result.stdout), stdout, "{script}");
    }
}

fn check_json(lines: &str, stages: &str, expected: &str) {
    let array = format!("[{}]", lines.lines().collect::<Vec<_>>().join(","));
    for source in ["from-json", "from-json --stream"] {
        check(source, &array, stages, expected, "");
    }
    check("from-ndjson --strict", lines, stages, expected, "");
}

#[test]
fn json_columns_use_the_last_decoded_key_and_distinguish_null_from_missing() {
    let rows = r#"{"n":4,"n":6}
{"\u006e":8}
{"n":99,"\u006e":3}
{"n":null}
{"other":{"n":9}}
{}
true
9
null
{"n":"7"}
{"n":[12]}
{"n":false}
{"n":{"n":5}}"#;
    check_json(
        rows,
        "where n != x | get n | to-ndjson",
        "6\n8\n3\nnull\n\"7\"\n[12]\nfalse\n{\"n\":5}\nstatus 0 0 0 0 0\n",
    );
    for (consumer, answer) in [("count", 8), ("math sum", 24), ("math sum n", 5)] {
        check_json(
            rows,
            &format!("where n != x | get n | {consumer}"),
            &format!("{answer}\nstatus 0 0 0 0 0\n"),
        );
    }
    check_json(
        rows,
        "where n == '' | get n | to-ndjson",
        "null\nstatus 0 0 0 0 0\n",
    );
}

#[test]
fn csv_short_records_keep_the_same_empty_value_as_blank_cells() {
    let csv =
        "id,n,label\r\n1,3,a\r\n2\r\n3,,c\r\n4,\"2\",d\r\n\"5\r\n5\",\"-1\",e\r\n6,\"a,b\",g\r\n";
    check(
        "from-csv",
        csv,
        "where n != x | get n | to-ndjson",
        "3\n\"\"\n\"\"\n2\n-1\n\"a,b\"\nstatus 0 0 0 0 0\n",
        "",
    );
    for (consumer, answer) in [("count", 6), ("math sum", 4), ("math median", 2)] {
        check(
            "from-csv",
            csv,
            &format!("where n != x | get n | {consumer}"),
            &format!("{answer}\nstatus 0 0 0 0 0\n"),
            "",
        );
    }
    check(
        "from-csv",
        csv,
        "where n == '' | get n | to-ndjson",
        "\"\"\n\"\"\nstatus 0 0 0 0 0\n",
        "",
    );
}

#[test]
fn streaming_errors_follow_emitted_rows_but_document_errors_precede_output() {
    let ndjson = "{\"n\":2}\n{\"n\":4}\nbad\n";
    let array = r#"[{"n":2},{"n":4},]"#;
    let stages = "where n -gt 1 | get n | to-ndjson";
    check(
        "from-ndjson",
        ndjson,
        stages,
        "2\n4\nstatus 0 0 0 0 0\n",
        "",
    );
    check(
        "from-json",
        array,
        stages,
        "status 1 1 1 1 1\n",
        "jsh: cannot parse pipeline input as JSON: trailing comma at line 1 column 18\n",
    );
    for (source, data, error) in [
        (
            "from-ndjson --strict",
            ndjson,
            "jsh: from-ndjson: line 3, column 1: invalid JSON: expected value\n",
        ),
        (
            "from-json --stream",
            array,
            "jsh: from-json: array element 3: trailing comma in array\n",
        ),
        (
            "from-csv",
            "n,x\n2,r\n4,z\n5,\"oops",
            "jsh: from-csv: record 4: unterminated quoted field\n",
        ),
    ] {
        check(source, data, stages, "2\n4\nstatus 1 1 1 1 1\n", error);
        for stage in ["histogram n", "summarize count-distinct n"] {
            check(
                source,
                data,
                &format!("where n -gt 1 | {stage} | to-ndjson"),
                "status 1 1 1 1 1\n",
                error,
            );
        }
        check(
            source,
            data,
            "where n -gt 1 | get n | math sum",
            "status 1 1 1 1 1\n",
            error,
        );
        check(
            source,
            data,
            "where n -gt 1 | get n | take 1 | to-ndjson",
            "2\nstatus 0 0 0 0 0 0\n",
            "",
        );
    }
}

#[test]
fn ndjson_projections_validate_the_whole_line_before_using_a_compact_prefix() {
    let prefix = concat!(
        "{\"n\":1,\"x\":null}\r\n",
        " \u{2003}\r\n",
        "{\"n\":2,\"x\":\"水\"}\r\n",
        "{\"n\":3,\"x\":[{\"n\":99}]}\t\r\n",
        "{\"n\":4,\"\\u006e\":5}\r\n",
    )
    .as_bytes();
    let last = br#"{"n":7}"#.as_slice();
    let bad_lines: [(&[u8], usize, &str); 3] = [
        // The filter would discard this row, but its ignored field is invalid.
        (b"{\"n\":0,\"x\":\"\xff\"}\r\n", 13, "invalid UTF-8"),
        (
            b"{\"n\":100}garbage\r\n",
            10,
            "invalid JSON: trailing characters",
        ),
        // UTF-8 validation takes precedence even over an earlier syntax error.
        (b"{\"n\":100}x\xff\r\n", 11, "invalid UTF-8"),
    ];
    let clean = [prefix, last].concat();
    let mut mixed = prefix.to_vec();
    for (line, _, _) in bad_lines {
        mixed.extend_from_slice(line);
    }
    mixed.extend_from_slice(last);
    for (stages, success, failure) in [
        ("count", "5\nstatus 0 0 0\n", "status 1 1 1\n"),
        ("math sum n", "18\nstatus 0 0 0\n", "status 1 1 1\n"),
        (
            "where n -gt 2 | get n | math sum",
            "15\nstatus 0 0 0 0 0\n",
            "status 1 1 1 1 1\n",
        ),
    ] {
        check_bytes("from-ndjson --strict", &clean, stages, success, "");
        check_bytes("from-ndjson", &mixed, stages, success, "");
        for (line, column, detail) in bad_lines {
            check_bytes(
                "from-ndjson --strict",
                &[prefix, line, last].concat(),
                stages,
                failure,
                &format!("jsh: from-ndjson: line 6, column {column}: {detail}\n"),
            );
        }
    }
}

#[test]
fn filtering_survives_empty_batches_and_keys_after_a_large_skipped_value() {
    let mut rows = String::from("{\"n\":2}\n");
    rows.push_str(&"{\"n\":0}\n".repeat(4097));
    rows.push_str(r#"{"n":1,"junk":""#);
    rows.push_str(&"界".repeat(30_000));
    rows.push_str(
        r#"","\u006e":12}
{"n":4}
{"n":7}"#,
    );
    check_json(
        &rows,
        "where n -gt 1 | get n | last 3 | math sum",
        "23\nstatus 0 0 0 0 0 0\n",
    );
}

#[test]
fn strict_get_keeps_the_first_matching_record_across_many_rejected_rows() {
    let rows = format!(
        "{}{}\n",
        "{\"p\":1,\"score\":8,\"p\":0}\n{}\n".repeat(4_096),
        r#"{"p":1,"score":{"nested":7}}"#
    );
    check_json(
        &rows,
        "where p -gt 0 | get score | to-ndjson",
        "{\"nested\":7}\nstatus 0 0 0 0 0\n",
    );
    let csv = format!("p,socre,extra\r\n{}1,15,x\r\n", "0,9,\r\n".repeat(4_096));
    check(
        "from-csv",
        &csv,
        "where p -gt 0 | get score | to-ndjson",
        "status 1 0 0 1 1\n",
        "jsh: get: path 'score' not found, did you mean 'socre'?\n",
    );
}

#[test]
fn strict_get_validates_rejected_rows_before_the_first_match() {
    for (reader, rows, error) in [
        (
            "from-json --stream",
            r#"[{"p":0},{"p":0}oops,{"p":1,"score":15}]"#,
            "jsh: from-json: array element 2: trailing characters at line 1 column 8\n",
        ),
        (
            "from-ndjson --strict",
            "{\"p\":0}\n{\"p\":0}junk\n{\"p\":1,\"score\":15}\n",
            "jsh: from-ndjson: line 2, column 8: invalid JSON: trailing characters\n",
        ),
        (
            "from-csv",
            "p,score\n0,2\n0,2,3\n1,15\n",
            "jsh: from-csv: record 3: expected at most 2 fields, found 3\n",
        ),
    ] {
        check(
            reader,
            rows,
            "where p -gt 0 | get score | to-ndjson",
            "status 1 1 1 1 1\n",
            error,
        );
    }
}

#[test]
fn different_or_computed_columns_keep_singleton_errors_and_expand_once() {
    let rows = r#"[{"n":1,"x":6},{"n":5,"x":1}]"#;
    for (source, input) in [
        ("from-json", rows),
        ("from-json --stream", rows),
        (
            "from-ndjson --strict",
            "{\"n\":1,\"x\":6}\n{\"n\":5,\"x\":1}\n",
        ),
        ("from-csv", "n,x\n1,6\n5,1\n"),
    ] {
        let prefix = if source == "from-json" { "" } else { "jsh: " };
        check(
            source,
            input,
            "where n -gt 1 | get other | to-ndjson",
            "status 1 0 0 1 1\n",
            &format!("{prefix}get: path 'other' not found\n"),
        );
        check(
            source,
            input,
            r#"where n -gt "$(printf w >&2; printf 1)" | get n | math sum"#,
            "5\nstatus 0 0 0 0 0\n",
            "w",
        );
        check(
            source,
            input,
            r#"where n -gt 1 | get "$(printf g >&2; printf x)" | to-ndjson"#,
            "1\nstatus 0 0 0 0 0\n",
            "g",
        );
    }
}

#[test]
fn filtered_document_keeps_aggregates_when_a_late_row_requires_full_json() {
    let input = r#"[{"n":1},{"n":null},{"x":4},{"n":true},{"n":"003"},{"n":7},{"n":{"k":2}},{"\u006e":11}]"#;
    for (consumer, answer) in [
        ("math sum", 23),
        ("math median", 3),
        ("math sum k", 2),
        ("count", 7),
    ] {
        check(
            "from-json",
            input,
            &format!("where n != x | get n | {consumer}"),
            &format!("{answer}\nstatus 0 0 0 0 0\n"),
            "",
        );
    }
    check(
        "from-json",
        input,
        "where n == x | get n | math sum",
        "status 1 0 0 0 1\n",
        "math: no numeric values\n",
    );
}

#[test]
fn projected_get_distinguishes_one_missing_key_from_a_null_or_a_table() {
    let rows = r#"{"id":1,"nmae":4}
{"id":2,"name":null}
{"id":3,"name":4}"#;
    let array = format!("[{}]", rows.lines().collect::<Vec<_>>().join(","));
    for (reader, input, prefix) in [
        ("from-json", array.as_str(), ""),
        ("from-json --stream", array.as_str(), "jsh: "),
        ("from-ndjson --strict", rows, "jsh: "),
    ] {
        check(
            reader,
            input,
            "where id == 1 | get name | count",
            "status 1 0 0 1 1\n",
            &format!("{prefix}get: path 'name' not found, did you mean 'nmae'?\n"),
        );
    }
    for stage in [
        "where id == 1 | get --optional name | count",
        "where id == 2 | get name | count",
    ] {
        check_json(rows, stage, "1\nstatus 0 0 0 0 0\n");
    }
    check_json(
        rows,
        "where id -ge 1 | get name | to-ndjson",
        "null\nnull\n4\nstatus 0 0 0 0 0\n",
    );
    check_json(rows, "get name | math sum", "4\nstatus 0 0 0 0\n");
    check_json(
        rows,
        "get --optional missing | count",
        "3\nstatus 0 0 0 0\n",
    );
}

#[test]
fn projected_get_preserves_nested_values_and_lazy_source_errors() {
    let rows = r#"{"ok":1,"r":{"n":3}}
{"ok":0,"r":[]}
{"ok":1,"r":null,"\u0072":{"n":9}}"#;
    check_json(
        rows,
        "where ok == 1 | get r | math sum n",
        "12\nstatus 0 0 0 0 0\n",
    );
    check_json(
        rows,
        "where ok == 1 | get -i r | to-ndjson",
        "{\"n\":3}\n{\"n\":9}\nstatus 0 0 0 0 0\n",
    );
    check(
        "from-ndjson --strict",
        &format!("{rows}\nbad"),
        "get --optional r | take 1 | to-ndjson",
        "{\"n\":3}\nstatus 0 0 0 0 0\n",
        "",
    );
    check(
        "from-csv",
        "ok,name\n1\n1,A\n0,B\n",
        "where ok == 1 | get --optional name | to-ndjson",
        "\"\"\n\"A\"\nstatus 0 0 0 0 0\n",
        "",
    );
}

#[test]
fn integer_equality_uses_display_spelling_and_ordering_uses_numeric_values() {
    let rows = r#"{"k":1}
{"k":"1"}
{"k":"01"}
{"k":"+1"}
{"k":0}
{"k":"-0"}
{"k":true}
{"k":"NaN"}
{"k":null}
{}"#;
    for (op, expected) in [
        ("== 1", 2),
        ("== 01", 1),
        ("= +1", 1),
        ("== -0", 1),
        ("!= 0", 8),
        ("== true", 1),
        ("-ge 1", 5),
        ("-gt 1", 0),
        ("-le 0", 3),
        ("-lt 0", 1),
    ] {
        check_json(
            rows,
            &format!("where k {op} | count"),
            &format!("{expected}\nstatus 0 0 0 0\n"),
        );
    }
}

#[test]
fn filtered_reductions_keep_the_predicate_type_and_last_duplicate() {
    let rows = r#"{"k":"01","n":5,"n":7}
{"n":900,"k":"01","\u006b":null}
{"n":99}
{"k":"01","n":"3"}
{"k":"1","n":true}
{"k":1,"n":2}
{"k":"01","x":false}
{"k":null,"n":-5}
[]
null
42"#;
    for (stage, value) in [
        ("where k == 01 | math sum n", 10),
        ("where k == 01 | math sum k", 3),
        ("where k == 01 | count", 3),
        ("where k == '' | math sum n", 895),
        ("where k != Z | length", 7),
    ] {
        check_json(rows, stage, &format!("{value}\nstatus 0 0 0 0\n"));
    }
    check_json(
        rows,
        "where k != Z | summarize --by k count first n last n sum n | to-ndjson",
        concat!(
            "{\"k\":\"01\",\"count\":3,\"first_n\":7,\"last_n\":null,\"sum_n\":10}\n",
            "{\"k\":null,\"count\":2,\"first_n\":900,\"last_n\":-5,\"sum_n\":895}\n",
            "{\"k\":\"1\",\"count\":1,\"first_n\":true,\"last_n\":true,\"sum_n\":1}\n",
            "{\"k\":1,\"count\":1,\"first_n\":2,\"last_n\":2,\"sum_n\":2}\n",
            "status 0 0 0 0 0\n"
        ),
    );
    check_json(
        rows,
        "where k == X | summarize count sum n | to-ndjson",
        "{\"count\":0,\"sum_n\":null}\nstatus 0 0 0 0 0\n",
    );
}

#[test]
fn filtered_csv_summaries_keep_blank_cells_and_validate_unused_columns() {
    let rows = "n,id,k\r\n1,0,ok\n2,1\n3,2,\n4,3,\"a,b\"\r\n5,4,\"a\nb\"\r\n6,5,ok\n";
    check(
        "from-csv",
        rows,
        "where k == '' | math sum n",
        "5\nstatus 0 0 0 0\n",
        "",
    );
    check(
        "from-csv",
        rows,
        "where missing != X | length",
        "0\nstatus 0 0 0 0\n",
        "",
    );
    check(
        "from-csv",
        rows,
        "where k != bad | summarize --by k count first id last id sum n sum missing | to-ndjson",
        concat!(
            "{\"k\":\"ok\",\"count\":2,\"first_id\":0,\"last_id\":5,\"sum_n\":7,\"sum_missing\":null}\n",
            "{\"k\":\"\",\"count\":2,\"first_id\":1,\"last_id\":2,\"sum_n\":5,\"sum_missing\":null}\n",
            "{\"k\":\"a,b\",\"count\":1,\"first_id\":3,\"last_id\":3,\"sum_n\":4,\"sum_missing\":null}\n",
            "{\"k\":\"a\\nb\",\"count\":1,\"first_id\":4,\"last_id\":4,\"sum_n\":5,\"sum_missing\":null}\n",
            "status 0 0 0 0 0\n",
        ),
        "",
    );
    check(
        "from-csv",
        "k,n,x\nkeep,1,a\nno,10,z,extra\n",
        "where k == keep | summarize sum n",
        "status 1 1 1 1\n",
        "jsh: from-csv: record 3: expected at most 3 fields, found 4\n",
    );
}

#[test]
fn projected_groups_validate_entire_rows_and_restore_boundaries_on_fallback() {
    let padding = "λ".repeat(36_000);
    let rows = format!(
        r#"{{"k":"no","n":8}}
{{"n":6,"k":"no","other":"{padding}","\u006b":"ok","\u006e":9}}
{{"k":"ok","n":3,"n":5}}"#
    );
    check_json(&rows, "where k == ok | math sum n", "14\nstatus 0 0 0 0\n");
    check_json(
        &rows,
        "where k == ok | summarize --by k count first n last n sum n | to-ndjson",
        "{\"k\":\"ok\",\"count\":2,\"first_n\":9,\"last_n\":5,\"sum_n\":14}\nstatus 0 0 0 0 0\n",
    );
    let invalid = "{\"k\":1,\"n\":9223372036854775807}\n{\"k\":1,\"n\":1}\n{\"k\":0,\"x\":1e999}\n";
    for stage in ["math sum n", "summarize sum n", "count"] {
        check(
            "from-ndjson --strict",
            invalid,
            &format!("where k == 1 | {stage}"),
            "status 1 1 1 1\n",
            "jsh: from-ndjson: line 3, column 16: invalid JSON: number out of range\n",
        );
    }
    check(
        "from-ndjson",
        invalid,
        "where k == 1 | math sum n",
        "status 1 0 0 1\n",
        "math sum: integer result is outside the i64 range\n",
    );
    check(
        "from-json",
        "[{\"k\":1,\"n\":900}]\n{\"k\":1,\"n\":2}\n",
        "where k == 1 | math sum n",
        "2\nstatus 0 0 0 0\n",
        "",
    );
}

#[test]
fn histogram_projections_preserve_ties_nulls_and_whole_typed_cells() {
    let rows = r#"{"n":"1","p":1}
{"n":null,"p":1}
{"n":1,"p":0}
{"n":1,"\u006e":"1","p":1}
{"p":1}
{"n":[1],"p":1}
{"n":{"k":2},"p":1}
{"n":1.0,"p":0}
{"n":1,"p":0}"#;
    check_json(
        rows,
        "where p -gt 0 | histogram n | select value count | to-ndjson",
        concat!(
            "{\"value\":\"1\",\"count\":2}\n",
            "{\"value\":null,\"count\":2}\n",
            "{\"value\":[1],\"count\":1}\n",
            "{\"value\":{\"k\":2},\"count\":1}\n",
            "status 0 0 0 0 0 0\n",
        ),
    );
    check_json(
        rows,
        "histogram n | get value | to-ndjson",
        "\"1\"\nnull\n1\n[1]\n{\"k\":2}\n1.0\nstatus 0 0 0 0 0\n",
    );
    check_json(
        r#"{"n":-0.0}
{"n":0.0}
{"n":1}
{"n":1}"#,
        "where n -ge 0 | histogram n | to-ndjson",
        concat!(
            "{\"value\":-0.0,\"count\":2,\"freq\":0.5,\"bar\":\"******************************\"}\n",
            "{\"value\":1,\"count\":2,\"freq\":0.5,\"bar\":\"******************************\"}\n",
            "status 0 0 0 0 0\n",
        ),
    );
}

#[test]
fn field_counts_preserve_typed_identity_and_skip_only_null_and_missing() {
    let rows = r#"{"n":null}
{}
{"n":"1"}
{"n":1}
{"n":1.0}
{"n":true}
{"n":""}
{"n":-0.0}
{"n":0.0}
{"n":[1]}
{"n":[1]}
{"n":{"a":1,"b":2}}
{"n":{"b":2,"a":1}}"#;
    check_json(
        rows,
        "summarize count count-nonnull n count-distinct n | to-ndjson",
        "{\"count\":13,\"count-nonnull_n\":11,\"count-distinct_n\":9}\nstatus 0 0 0 0\n",
    );
    check_json(
        "",
        "summarize count-distinct n count-nonnull n | to-ndjson",
        "{\"count-distinct_n\":0,\"count-nonnull_n\":0}\nstatus 0 0 0 0\n",
    );
    let records = r#"{"k":"a","n":1}
{"k":"a","n":1}
{"k":"b","n":null}
{"k":"a","n":"1"}"#;
    check_json(
        records,
        "summarize --by k count-distinct n sum n | to-ndjson",
        concat!(
            "{\"k\":\"a\",\"count-distinct_n\":2,\"sum_n\":3}\n",
            "{\"k\":\"b\",\"count-distinct_n\":0,\"sum_n\":null}\n",
            "status 0 0 0 0\n",
        ),
    );
    check_json(
        records,
        "summarize --runs --by k count-distinct n | get count-distinct_n | to-ndjson",
        "1\n0\n1\nstatus 0 0 0 0 0\n",
    );
    let csv = "k,n\na,\na\na,y\nb,x\n";
    check(
        "from-csv",
        csv,
        "where k == a | summarize count-nonnull n count-distinct n | to-ndjson",
        "{\"count-nonnull_n\":3,\"count-distinct_n\":2}\nstatus 0 0 0 0 0\n",
        "",
    );
    check(
        "from-csv",
        csv,
        "where k == a | histogram n | get value | to-ndjson",
        "\"\"\n\"y\"\nstatus 0 0 0 0 0 0\n",
        "",
    );
}

#[test]
fn projected_json_rechecks_key_order_prefixes_and_duplicate_keys() {
    // Keep the last selected column beyond the positional key cache on
    // one row. A later escaped key still takes precedence after fallback.
    let ignored = (0..20)
        .map(|i| format!(r#""key{i}":false,"#))
        .collect::<String>();
    let rows = [
        r#"{"匹配":1,"n":3}"#,
        r#"{"匹配":1,"n":4}"#,
        r#"{"匹配":0,"n":500}"#,
        r#"{"匹配":1,"n0":500}"#,
        r#"{"匹配":1,"n":5,"n":6}"#,
        r#"{"n":7,"匹配":1}"#,
        r#"{"匹配项":1,"n":500}"#,
        r#"{"匹配":1,"n":500,"匹配":0}"#,
        &format!(r#"{{"匹配":1,{ignored}"n":8}}"#),
        r#"{"匹配":1,"n":9,"\u006e":10}"#,
    ]
    .join("\r\n");
    check_json(
        &rows,
        "where 匹配 -ge 1 | math sum n",
        "38\nstatus 0 0 0 0\n",
    );
    check_json(
        &rows,
        "where 匹配 -ge 1 | get --optional n | to-ndjson",
        "3\n4\nnull\n6\n7\n8\n10\nstatus 0 0 0 0 0\n",
    );
    check_json(
        &rows,
        "where 匹配 -ge 1 | summarize sum n count-nonnull n | to-ndjson",
        "{\"sum_n\":38,\"count-nonnull_n\":6}\nstatus 0 0 0 0 0\n",
    );
}

#[test]
fn rejected_ndjson_rows_still_check_framing_and_count_crlf_lines() {
    let prefix = "{\"x\":0,\"n\":999}\r\n".repeat(5000);
    let lines = format!("{prefix}{{\"x\":0,\"n\":42}}z\n{{\"x\":1,\"n\":3}}");
    let stage = "where x -gt 0 | math sum n";
    check(
        "from-ndjson --strict",
        &lines,
        stage,
        "status 1 1 1 1\n",
        "jsh: from-ndjson: line 5001, column 15: invalid JSON: trailing characters\n",
    );
    check("from-ndjson", &lines, stage, "3\nstatus 0 0 0 0\n", "");
}

#[test]
fn filtered_integers_use_the_last_status_and_ms_at_the_window_boundary() {
    // Keep both projected fields beyond byte 64. Include object widths
    // where the closing brace fits the 128-byte window but CRLF does not.
    let row = |tag: &str, status, ms| {
        format!(r#"{{"status": 599, "ms": 9999, "tag": "{tag}", "status": {status}, "ms": {ms}}}"#)
    };
    for width in [95, 96, 97, 125, 126, 127, 128, 129] {
        let tag = "x".repeat(width - row("", 499, 1111).len());
        let rejected = row(&tag, 499, 1111);
        let accepted = row(&tag, 500, 2345);
        let mut rows = format!("{rejected}\r\n").repeat(8);
        rows.push_str(&format!("{accepted}\r\n{rejected}\r\n{accepted}\r\n"));
        rows.push_str(
            r#"{"status":503,"ms":1111,"status":"499"}
{"status":503,"ms":1111,"ms":"0005"}
{"status":503,"ms":100,"\u006ds":-7}
{"ms":8,"status":503,"sta\u0074us":200}
{"status":500}"#,
        );
        check_json(
            &rows,
            "where status -ge 500 | math sum ms",
            "4688\nstatus 0 0 0 0\n",
        );
        check_json(
            &rows,
            "where status -ge 500 | get -i ms | to-ndjson",
            "2345\n2345\n\"0005\"\n-7\nnull\nstatus 0 0 0 0 0\n",
        );
    }
}

#[test]
fn filtered_integer_runs_validate_rejected_ndjson_before_skipping_it() {
    let rejected = "{\"service\": \"ab\", \"status\": 200, \"ms\": 1234, \"tag\": \"x\"}\r\n";
    let accepted = rejected.replace("200", "503").replace("1234", "4321");
    let prefix = format!("{accepted}{}", rejected.repeat(49));
    // Preserve the learned widths. Corrupt an ignored string or give
    // the unselected number a leading zero, with valid rows still ahead.
    for (offset, byte, diagnostic) in [
        (
            rejected.find('x').unwrap(),
            0xff,
            "column 54: invalid UTF-8",
        ),
        (
            rejected.find("1234").unwrap(),
            b'0',
            "column 41: invalid JSON: invalid number",
        ),
    ] {
        let mut rows = format!("{prefix}{}{accepted}", rejected.repeat(5)).into_bytes();
        rows[prefix.len() + offset] = byte;
        for (tail, ok, failed) in [
            ("math sum ms", "0 0 0 0", "1 1 1 1"),
            ("get ms | math sum", "0 0 0 0 0", "1 1 1 1 1"),
        ] {
            let stages = format!("where status -ge 500 | {tail}");
            check_bytes(
                "from-ndjson --strict",
                &rows,
                &stages,
                &format!("status {failed}\n"),
                &format!("jsh: from-ndjson: line 51, {diagnostic}\n"),
            );
            check_bytes(
                "from-ndjson",
                &rows,
                &stages,
                &format!("8642\nstatus {ok}\n"),
                "",
            );
        }
    }
}
