//! Adjacent groups differ from global summaries only in when a key closes.
use indexmap::indexmap;
use jsh::environment::ShellState;
use jsh::pipeline_data::PipelineData;
use jsh::value::{ClosureData, Value};
use jsh::value_builtins::VALUE_BUILTINS;
use serde_json::json;
use std::io::Write;
use std::process::{Command, Output, Stdio};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

fn summarize(input: PipelineData, args: &[&str]) -> Result<PipelineData, i32> {
    VALUE_BUILTINS["summarize"](
        input,
        &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        &mut ShellState::new(false),
    )
}

fn pipeline(script: &str, input: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn runs_group_adjacent_rows_by_typed_composite_keys_and_reopen_on_recurrence() {
    let input = br#"[
        {"k":1,"v":true,"n":3},
        {"k":1,"v":true,"n":"5"},
        {"k":1.0,"v":true,"n":1},
        {"k":"1","v":true,"n":4},
        {"k":"1","v":false,"n":"bad"},
        {"v":false},
        {"k":null,"v":false,"n":true},
        {"k":1,"v":true,"n":7}
    ]"#;
    let out = summarize(
        PipelineData::Bytes(input.to_vec()),
        &[
            "--runs", "--by", "k", "--by", "v", "count", "sum", "n", "avg", "n", "variance", "n",
        ],
    )
    .unwrap()
    .into_values()
    .unwrap();
    assert_eq!(out.len(), 6);
    assert_eq!(
        out[0].to_json(),
        json!({"k":1,"v":true,"count":2,"sum_n":8,"avg_n":4,"variance_n":1})
    );
    assert!(matches!(out[1].get("k"), Some(Value::Float(_))));
    assert_eq!(
        out[2].to_json(),
        json!({"k":"1","v":true,"count":1,"sum_n":4,"avg_n":4,"variance_n":0})
    );
    assert_eq!(
        out[3].to_json(),
        json!({"k":"1","v":false,"count":1,"sum_n":null,"avg_n":null,"variance_n":null})
    );
    assert_eq!(
        out[4].to_json(),
        json!({"k":null,"v":false,"count":2,"sum_n":1,"avg_n":1,"variance_n":0})
    );
    assert_eq!(
        out[5].to_json(),
        json!({"k":1,"v":true,"count":1,"sum_n":7,"avg_n":7,"variance_n":0})
    );
}

#[test]
fn a_run_closes_after_exactly_one_lookahead_row() {
    let count = Arc::new(AtomicUsize::new(0));
    let pulls = count.clone();
    let rows = (0_i64..).map(move |n| {
        assert!(n < 7, "read beyond the requested runs");
        pulls.fetch_add(1, Ordering::Relaxed);
        Value::Record(indexmap! { "k".into() => Value::Int(n / 3), "n".into() => Value::Int(n) })
    });
    let output = summarize(
        PipelineData::Stream(Box::new(rows)),
        &["--by", "k", "--runs", "sum", "n"],
    )
    .unwrap();
    assert!(output.is_stream());
    let mut iter = output.into_value_iter().unwrap();
    assert_eq!(count.load(Ordering::Relaxed), 0);
    assert_eq!(iter.next().unwrap().to_json(), json!({"k":0, "sum_n":3}));
    assert_eq!(count.load(Ordering::Relaxed), 4);
    assert_eq!(iter.next().unwrap().to_json(), json!({"k":1, "sum_n":12}));
    assert_eq!(count.load(Ordering::Relaxed), 7);
}

#[test]
fn completed_groups_release_their_keys_while_the_stream_is_live() {
    // Closures have typed identity and observable ownership. A map retaining
    // even just the keys of old groups would keep these allocations alive.
    let rows = (0..1000).map(|_| {
        let key = Value::Closure(Arc::new(ClosureData {
            params: Vec::new(),
            body_src: String::new(),
            captured: Default::default(),
        }));
        Value::Record(indexmap! { "key".into() => key })
    });
    let output = summarize(
        PipelineData::Stream(Box::new(rows)),
        &["--runs", "--by", "key"],
    )
    .unwrap();
    let mut groups = output.into_value_iter().unwrap();
    for _ in 0..999 {
        let row = groups.next().unwrap();
        let Some(Value::Closure(key)) = row.get("key") else {
            panic!("expected a closure key");
        };
        let probe = Arc::downgrade(key);
        drop(row);
        assert!(probe.upgrade().is_none());
    }
    assert_eq!(groups.count(), 1);
}

#[test]
fn empty_input_default_count_and_literal_flag_fields() {
    let empty = summarize(PipelineData::Empty, &["--runs", "--by", "k"]).unwrap();
    assert!(empty.into_values().unwrap().is_empty());

    let data = br#"[{"--runs":0},{"--runs":1},{"--runs":0}]"#;
    for (args, counts) in [
        (&["--by", "--runs"][..], vec![2, 1]),
        (&["--by", "--runs", "--runs"][..], vec![1, 1, 1]),
    ] {
        let output = summarize(PipelineData::Bytes(data.to_vec()), args).unwrap();
        let out = output.into_values().unwrap();
        assert_eq!(out.len(), counts.len());
        for (row, count) in out.iter().zip(counts) {
            assert_eq!(row.get("count"), Some(&Value::Int(count)));
        }
    }
}

#[test]
fn invalid_run_arguments_fail_before_reading_rows() {
    for args in [
        &["--runs"][..],
        &["--runs", "sum", "v"],
        &["--runs", "--by"],
        &["--runs", "--by", "k", "--runs"],
        &["--runs", "--by", "k", "sum"],
        &["--runs", "--by", "count"],
    ] {
        let input = PipelineData::Stream(Box::new(std::iter::from_fn(|| panic!("pulled a row"))));
        assert!(matches!(summarize(input, args), Err(2)), "{args:?}");
    }
}

#[test]
fn prefix_leaves_stdin_available_after_the_boundary_row() {
    for (limit, expected) in [(0, "first\n"), (1, "{\"k\":1,\"count\":2}\ntail\n")] {
        let out = pipeline(
            &format!(
                r#"from-ndjson --strict | summarize --runs --by k | take {limit} | to-ndjson
                IFS= read -r line; echo "$line""#
            ),
            if limit == 0 {
                "first\n"
            } else {
                "{\"k\":1}\n{\"k\":1}\n{\"k\":2}\ntail\n"
            },
        );
        assert!(out.status.success(), "{out:?}");
        assert!(out.stderr.is_empty(), "{out:?}");
        assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
    }
}

#[test]
fn malformed_input_never_publishes_the_unfinished_run() {
    let out = pipeline(
        r#"from-ndjson --strict | summarize --runs --by k | to-ndjson; echo "$?" "${PIPESTATUS[*]}""#,
        "{\"k\":1}\n{\"k\":2}\nbad\n",
    );
    assert_eq!(out.stdout, b"{\"k\":1,\"count\":1}\n1 1 1 1\n");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("from-ndjson: line 3"),
        "{out:?}"
    );
}

#[test]
fn delayed_overflow_reports_the_summary_stage_and_discards_staged_output() {
    let out = pipeline(
        r#"from-ndjson --strict | summarize --runs --by k sum n | to-json; echo "$?" "${PIPESTATUS[*]}""#,
        "{\"k\":1,\"n\":1}\n{\"k\":2,\"n\":9223372036854775807}\n{\"k\":2,\"n\":1}\n{\"k\":3}\n",
    );
    assert_eq!(out.stdout, b"1 0 1 1\n");
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("summarize: sum_n:") && error.contains("outside the i64 range"),
        "{error}"
    );
}

#[test]
fn first_and_last_preserve_order_and_types_in_groups_and_runs() {
    let data = br#"[
        {"k":"a","v":{"n":1},"x":1},
        {"k":"a","v":[2,"z"],"x":2},
        {"k":"b","x":3},
        {"k":"b","v":false,"x":4},
        {"k":"a","v":"007","x":5}
    ]"#;
    let args = ["--by", "k", "first", "v", "last", "v", "sum", "x", "count"];
    for runs in [false, true] {
        let mut ops = args.to_vec();
        if runs {
            ops.push("--runs");
        }
        let rows = summarize(PipelineData::Bytes(data.to_vec()), &ops)
            .unwrap()
            .into_values()
            .unwrap();
        assert_eq!(rows.len(), if runs { 3 } else { 2 });
        assert_eq!(
            rows[1].to_json(),
            json!({"k":"b","first_v":null,"last_v":false,"sum_x":7,"count":2})
        );
        if runs {
            assert_eq!(
                rows[0].to_json(),
                json!({"k":"a","first_v":{"n":1},"last_v":[2,"z"],"sum_x":3,"count":2})
            );
            assert_eq!(
                rows[2].to_json(),
                json!({"k":"a","first_v":"007","last_v":"007","sum_x":5,"count":1})
            );
        } else {
            assert_eq!(
                rows[0].to_json(),
                json!({"k":"a","first_v":{"n":1},"last_v":"007","sum_x":8,"count":3})
            );
        }
    }
}

#[test]
fn first_and_last_keep_missing_endpoints_and_validate_the_output_schema() {
    for data in [b"[]".as_slice(), br#"[{"v":null},{"v":4},{}]"#] {
        let values = summarize(
            PipelineData::Bytes(data.to_vec()),
            &["first", "v", "last", "v"],
        )
        .unwrap()
        .into_values()
        .unwrap();
        assert_eq!(values[0].to_json(), json!({"first_v":null,"last_v":null}));
    }
    for args in [
        &["first"][..],
        &["last", "--by", "k"],
        &["last", "v", "last", "v"],
        &["--by", "first_v", "first", "v"],
    ] {
        assert!(matches!(summarize(PipelineData::Empty, args), Err(2)));
    }
}

#[test]
fn median_and_product_follow_group_and_adjacent_run_boundaries() {
    let data = br#"[
        {"k":"a","n":5}, {"k":"a","n":"4"}, {"k":"a","n":2},
        {"k":"b","n":true}, {"k":"b","n":6}, {"k":"b","n":null},
        {"k":"a","n":1}, {"k":"c","n":"?"}, {"k":"c"}
    ]"#;
    for runs in [false, true] {
        let mut args = vec!["--by", "k", "median", "n", "product", "n"];
        if runs {
            args.push("--runs");
        }
        let out = summarize(PipelineData::Bytes(data.to_vec()), &args)
            .unwrap()
            .into_values()
            .unwrap();
        let values: Vec<_> = out.iter().map(Value::to_json).collect();
        assert_eq!(
            values[0],
            json!({"k":"a", "median_n": if runs {json!(4)} else {json!(3)}, "product_n":40})
        );
        assert_eq!(values[1], json!({"k":"b","median_n":3.5,"product_n":6}));
        if runs {
            assert_eq!(values[2], json!({"k":"a","median_n":1,"product_n":1}));
        }
        assert_eq!(
            values.last().unwrap(),
            &json!({"k":"c","median_n":null,"product_n":null})
        );
    }
    let empty = summarize(PipelineData::Empty, &["median", "n", "product", "n"])
        .unwrap()
        .into_values()
        .unwrap();
    assert_eq!(
        empty[0].to_json(),
        json!({"median_n":null,"product_n":null})
    );
}

#[test]
fn grouped_products_recover_from_intermediate_overflow_and_report_final_errors() {
    let input = r#"[{"n":9223372036854775807},{"n":9223372036854775807},{"n":9223372036854775807},{"n":0}]"#;
    let output = pipeline(
        "from-json | summarize product n median n | to-ndjson",
        input,
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        json!({"product_n":0,"median_n":9223372036854775807_i64})
    );
    let output = pipeline(
        "from-json | summarize --by k product n | to-json",
        r#"[{"k":1,"n":9223372036854775807},{"k":1,"n":2}]"#,
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("summarize: product_n: math product"));
}
