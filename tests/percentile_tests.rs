//! Exact nearest-rank percentiles across readers, grouped and adjacent folds.
use serde_json::{json, Value};
use std::process::Command;

fn run(script: &str, data: &str) -> (String, String) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("rows"), data).unwrap();
    let command = format!(r#"{script}; echo status "$?" "${{PIPESTATUS[*]}}""#);
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("JSH_SESSION_ID")
        .args(["--norc", "-c", &command])
        .output()
        .unwrap();
    assert!(output.status.success(), "{command}: {output:?}");
    (
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

fn query(command: &str, data: &str) -> Vec<Value> {
    let script = format!("{command} | to-ndjson");
    let (out, err) = run(&script, data);
    assert!(err.is_empty(), "{script}: {err}");
    let status = format!("status 0{}\n", " 0".repeat(script.matches('|').count() + 1));
    out.strip_suffix(&status)
        .unwrap_or_else(|| panic!("{script}: {out}"))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn all_ranks_in_one_summary_match_a_sorted_reference() {
    // Interleave low and high ranks so subsequent selections see permuted samples.
    let percentiles = (0..=100).map(|p| p * 37 % 101).collect::<Vec<usize>>();
    let metrics = percentiles
        .iter()
        .map(|p| format!("p{p} n"))
        .collect::<Vec<_>>()
        .join(" ");
    for n in [1, 2, 19, 20, 99, 100, 101, 1001] {
        let mut values = (0..n)
            .map(|i| (i * 193 % 241) as i64 - 120)
            .collect::<Vec<_>>();
        let data = values
            .iter()
            .map(|x| format!(r#"{{"n":{x}}}"#))
            .collect::<Vec<_>>()
            .join("\n");
        let records = query(
            &format!("from-ndjson --strict rows | summarize {metrics}"),
            &data,
        );
        assert_eq!(records.len(), 1);
        let record = records[0].as_object().unwrap();
        values.sort_unstable();
        assert_eq!(record.len(), 101);
        for ((key, actual), &p) in record.iter().zip(&percentiles) {
            assert_eq!(key, &format!("p{p}_n"));
            let rank = (1..=n).find(|r| r * 100 >= p * n).unwrap();
            assert_eq!(actual, values[rank - 1], "n={n} p={p}");
        }
    }
}

#[test]
fn percentiles_share_samples_without_merging_fields_groups_or_runs() {
    let lines = r#"{"k":"a","n":"9","m":3}
{"k":"a","n":1,"m":7}
{"k":"b","n":null,"m":12}
{"k":"a","n":3,"m":5}
{"k":"a","n":5,"m":1}"#;
    let array = format!("[{}]", lines.lines().collect::<Vec<_>>().join(","));
    let csv = "k,n,m\na,9,3\na,1,7\nb,,12\na,3,5\na,5,1";
    for (reader, rows) in [
        ("from-json rows", array.as_str()),
        ("from-json --stream rows", array.as_str()),
        ("from-ndjson --strict rows", lines),
        ("from-csv rows", csv),
    ] {
        let command = format!(
            "{reader} | summarize --by k p95 n count median m p50 n p0 m median n p100 n p25 m"
        );
        assert_eq!(
            query(&command, rows),
            [
                json!({"k":"a","p95_n":9,"count":4,"median_m":4,"p50_n":3,"p0_m":1,"median_n":4,"p100_n":9,"p25_m":1}),
                json!({"k":"b","p95_n":null,"count":1,"median_m":12,"p50_n":null,"p0_m":12,"median_n":null,"p100_n":null,"p25_m":12})
            ],
            "{reader}"
        );
        assert_eq!(
            query(
                &format!("{reader} | summarize --runs --by k p50 n p95 n median n"),
                rows
            ),
            [
                json!({"k":"a","p50_n":1,"p95_n":9,"median_n":5}),
                json!({"k":"b","p50_n":null,"p95_n":null,"median_n":null}),
                json!({"k":"a","p50_n":3,"p95_n":5,"median_n":4})
            ]
        );
        assert_eq!(
            query(&format!("{reader} | where k == a | math p75 n"), rows),
            [5]
        );
        assert_eq!(query(&format!("{reader} | last 3 | math p50 n"), rows), [3]);
    }
}

#[test]
fn nearest_rank_preserves_large_integers_and_skips_missing_samples() {
    let rows = r#"[9007199254740993,9007199254740992.0,"9007199254740994",false,null,{},[],true]"#;
    assert_eq!(
        query("from-json rows | math p80", rows),
        [json!(9007199254740993_i64)]
    );
    assert_eq!(
        query("from-json rows | math p100", rows),
        [json!(9007199254740994_i64)]
    );
    assert_eq!(query("range 1..100 | math p95", ""), [95]);
    assert_eq!(query("range 1..100 | math p0", ""), [1]);
    assert_eq!(query("range 1..100 | math p100", ""), [100]);
    assert_eq!(
        query("from-json rows | summarize p95 ms median ms", "[]"),
        [json!({"p95_ms":null,"median_ms":null})]
    );
    let (out, err) = run("from-json rows | math p90 n", r#"[null,{"n":"none"}]"#);
    assert_eq!(out, "status 1 0 1\n");
    assert_eq!(err, "math: no numeric values\n");
}

#[test]
fn selecting_other_ranks_never_changes_the_type_of_a_tied_median() {
    // At this magnitude jsh preserves the distinction between an exact
    // integer and an equal float when serializing numeric results.
    let rows = r#"[{"n":10000000000000000.0},{"n":10000000000000000},{"n":10000000000000000.0}]"#;
    let median = query("from-json rows | math median n", rows);
    let p50 = query("from-json rows | math p50 n", rows);
    // The existing median need not choose a particular representation
    // among equal values. Its grouped form must make the same choice.
    assert_eq!(median[0].as_f64(), Some(1e16));
    assert!(p50[0].is_f64());
    for stats in [
        "p50 n median n p95 n",
        "p95 n median n p50 n",
        "p0 n p100 n p50 n median n",
    ] {
        let results = query(&format!("from-json rows | summarize {stats}"), rows);
        assert_eq!(results[0]["median_n"], median[0]);
        assert_eq!(results[0]["p50_n"], p50[0]);
    }
}

#[test]
fn invalid_percentiles_fail_at_the_consumer_and_strict_sources_win_on_bad_input() {
    for name in ["p", "p-5", "p+1", "p99.9", "p101", "p999999999999"] {
        let (out, err) = run(&format!("range 1..10 | math {name}"), "");
        assert_eq!(out, "status 1 0 1\n", "{err}");
        assert!(err.contains("unknown op"), "{err}");
        let (out, err) = run(
            &format!("from-ndjson --strict rows | summarize {name} n"),
            "bad",
        );
        assert_eq!(out, "status 2 0 2\n", "{err}");
        assert!(err.contains("unknown aggregate"), "{err}");
    }
    let (out, err) = run("from-json rows | summarize p95 n p95 n", "[]");
    assert_eq!(out, "status 2 0 2\n");
    assert!(err.contains("duplicate output column 'p95_n'"));
    let (out, err) = run(
        "from-ndjson --strict rows | summarize p95 n p99 n",
        "{\"n\":1}\nbad",
    );
    assert_eq!(out, "status 1 1 1\n");
    assert!(err.contains("line 2"), "{err}");
}

#[test]
fn mixed_medians_round_once_even_when_the_smaller_term_breaks_a_tie() {
    for (a, b, expected) in [
        ("9007199254740993", "1e-17", json!(4503599627370497_i64)),
        ("-1e-17", "-9007199254740993", json!(-4503599627370497_i64)),
        ("9007199254740993", "0.0", json!(4503599627370496_i64)),
        ("9007199254740993", "-9007199254740992.0", json!(0.5)),
        (
            "9007199254740993",
            "8.112963841460668e31",
            json!(4.056481920730335e31),
        ),
    ] {
        let rows = format!(r#"[{{"n":{a}}},{{"n":{b}}}]"#);
        assert_eq!(
            query("from-json rows | math median n", &rows),
            std::slice::from_ref(&expected)
        );
        let results = query("from-json rows | summarize p50 n median n p100 n", &rows);
        assert_eq!(results[0]["median_n"], expected);
    }
}

#[test]
fn one_numeric_summary_retains_output_order_nulls_and_row_windows() {
    let json = r#"[{"n":1},{"n":2},{"n":4},{"n":-10},{"n":null},{"n":3.25}]"#;
    let lines = json[1..json.len() - 1].replace("},{", "}\n{");
    let csv = "n,id\n1,a\n2,b\n4,c\n-10,d\n,e\n3.25,f\n";
    for (reader, rows) in [
        ("from-json rows", json),
        ("from-json --stream rows", json),
        ("from-ndjson --strict rows", &lines),
        ("from-csv rows", csv),
    ] {
        for (prefix, expected) in [
            ("where n -gt 1", r#"{"p95_n":4,"median_n":3.25,"p0_n":2}"#),
            ("last 3", r#"{"p95_n":3.25,"median_n":-3.375,"p0_n":-10}"#),
            ("skip 4", r#"{"p95_n":3.25,"median_n":3.25,"p0_n":3.25}"#),
            ("drop 3", r#"{"p95_n":4,"median_n":2,"p0_n":1}"#),
            ("take 0", r#"{"p95_n":null,"median_n":null,"p0_n":null}"#),
            ("last 0", r#"{"p95_n":null,"median_n":null,"p0_n":null}"#),
        ] {
            let pipeline =
                format!("{reader} | {prefix} | summarize p95 n median n p0 n | to-ndjson");
            let (out, err) = run(&pipeline, rows);
            assert!(err.is_empty(), "{pipeline}: {err}");
            assert_eq!(out, format!("{expected}\nstatus 0 0 0 0 0\n"), "{pipeline}");
        }
        assert_eq!(
            query(&format!("{reader} | last 3 | summarize count"), rows),
            vec![json!({"count":3})]
        );
    }
}

#[test]
fn single_field_summary_keeps_get_errors_and_overflow_in_the_original_stage() {
    assert_eq!(
        query(
            "from-json rows | get item | summarize p95 n median n p0 n",
            r#"[{"item":{"n":3}},{"item":{}},{"item":{"n":7}}]"#,
        ),
        vec![json!({"p95_n":7,"median_n":5,"p0_n":3})]
    );
    let (out, err) = run(
        "from-json rows | get item | summarize p95 n | to-ndjson",
        r#"[{"items":1}]"#,
    );
    assert_eq!(out, "status 1 0 1 1 1\n");
    assert!(err.contains("items"), "{err}");
    for reader in ["from-json rows", "from-json --stream rows"] {
        let (out, err) = run(
            &format!("{reader} | last 2 | summarize sum n | to-ndjson"),
            r#"[{"n":-1},{"n":9223372036854775807},{"n":1}]"#,
        );
        assert_eq!(out, "status 1 0 0 1 1\n");
        assert_eq!(
            err,
            "summarize: sum_n: math sum: integer result is outside the i64 range\n"
        );
    }
}

#[test]
fn empty_rank_tails_preserve_missing_rows_and_source_errors() {
    let source = "from-ndjson --strict rows";
    let tail = r#"{"n":99}
{}
{"n":"missing"}
{"n":null}"#;
    assert_eq!(
        query(&format!("{source} | last 3 | summarize p95 n"), tail),
        [json!({"p95_n":null})]
    );
    let (out, err) = run(&format!("{source} | last 0 | summarize p95 n"), "bad");
    assert_eq!(out, "status 1 1 1 1\n");
    assert!(err.contains("line 1"), "{err}");
}
