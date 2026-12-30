use indexmap::IndexMap;
use jsh::environment::ShellState;
use jsh::pipeline_data::PipelineData;
use jsh::value::{ClosureData, Value};
use jsh::value_builtins::VALUE_BUILTINS;
use serde_json::{json, Value as JsonValue};
use std::collections::HashMap;
use std::process::Command;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

fn apply(
    name: &str,
    input: PipelineData,
    args: &[&str],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    VALUE_BUILTINS[name](
        input,
        &args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>(),
        state,
    )
}

fn json_values(input: PipelineData) -> JsonValue {
    JsonValue::Array(
        input
            .into_values()
            .unwrap()
            .iter()
            .map(Value::to_json)
            .collect(),
    )
}

fn counted(values: Vec<Value>) -> (PipelineData, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&count);
    let source = values.into_iter().inspect(move |_| {
        counter.fetch_add(1, Ordering::Relaxed);
    });
    (PipelineData::Stream(Box::new(source)), count)
}

// An unbounded source that fails deterministically if a consumer reads ahead.
// This catches accidental eager collection without relying on timing or OOM.
fn bounded_demand(limit: usize) -> (PipelineData, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&count);
    let source = (0_i64..).map(move |value| {
        let previous = counter.fetch_add(1, Ordering::Relaxed);
        assert!(previous < limit, "read beyond downstream demand: {limit}");
        Value::Int(value)
    });
    (PipelineData::Stream(Box::new(source)), count)
}

fn install_predicate(state: &mut ShellState, body: &str) {
    state.let_vars.insert(
        "predicate".to_owned(),
        Value::Closure(Arc::new(ClosureData {
            params: vec!["it".to_owned()],
            body_src: body.to_owned(),
            captured: HashMap::new(),
        })),
    );
}

#[test]
fn field_where_waits_for_demand_and_pulls_only_until_matches() {
    let mut state = ShellState::new(false);
    let (input, count) = bounded_demand(5);
    let wrapped = apply("wrap", input, &["n"], &mut state).unwrap();
    let filtered = apply("where", wrapped, &["n", "-ge", "3"], &mut state).unwrap();
    assert!(filtered.is_stream());
    assert_eq!(count.load(Ordering::Relaxed), 0);
    let selected = apply("take", filtered, &["2"], &mut state).unwrap();
    assert_eq!(json_values(selected), json!([{"n": 3}, {"n": 4}]));
    assert_eq!(count.load(Ordering::Relaxed), 5);
}

#[test]
fn invalid_field_where_is_rejected_without_reading_source() {
    let mut state = ShellState::new(false);
    for args in [
        vec!["n", "wat", "1"],
        vec!["n", "-gt"],
        vec!["n", "-gt", "1", "extra"],
    ] {
        let (input, count) = bounded_demand(0);
        assert!(apply("where", input, &args, &mut state).is_err());
        assert_eq!(count.load(Ordering::Relaxed), 0);
    }
}

#[test]
fn quantifiers_short_circuit_streams_at_the_deciding_row() {
    for (name, body, expected) in [("any", "$it >= 2", true), ("all", "$it < 2", false)] {
        let mut state = ShellState::new(false);
        install_predicate(&mut state, body);
        let (input, count) = bounded_demand(3);
        let result = apply(name, input, &["predicate"], &mut state).unwrap();
        assert_eq!(json_values(result), json!([expected]));
        assert_eq!(count.load(Ordering::Relaxed), 3, "{name}");
    }
}

#[test]
fn quantifiers_keep_empty_semantics_and_stop_on_predicate_error() {
    for (name, expected) in [("any", false), ("all", true)] {
        let mut state = ShellState::new(false);
        install_predicate(&mut state, "$it / 0");
        let (empty, _) = counted(vec![]);
        let result = apply(name, empty, &["predicate"], &mut state).unwrap();
        assert_eq!(json_values(result), json!([expected]));
        let (input, count) = bounded_demand(1);
        assert!(apply(name, input, &["predicate"], &mut state).is_err());
        assert_eq!(count.load(Ordering::Relaxed), 1);
        assert!(state.last_error.is_some());
    }
}

#[test]
fn is_empty_preserves_singleton_semantics_and_bounded_lookahead() {
    let mut state = ShellState::new(false);
    for (values, expected, pulls) in [
        (vec![], true, 0),
        (vec![Value::Null], true, 1),
        (vec![Value::String(String::new())], true, 1),
        (vec![Value::List(vec![])], true, 1),
        (vec![Value::Record(IndexMap::new())], true, 1),
        (vec![Value::Binary(vec![])], true, 1),
        (vec![Value::Bool(false)], false, 1),
        (vec![Value::Int(0)], false, 1),
        (vec![Value::Int(1), Value::Null, Value::Int(2)], false, 1),
        (vec![Value::Null, Value::Null, Value::Int(2)], false, 2),
    ] {
        let (input, count) = counted(values);
        assert_eq!(
            json_values(apply("is-empty", input, &[], &mut state).unwrap()),
            json!([expected])
        );
        assert_eq!(count.load(Ordering::Relaxed), pulls);
    }
    let (input, count) = bounded_demand(1);
    let result = apply("is-empty", input, &[], &mut state).unwrap();
    assert_eq!(json_values(result), json!([false]));
    assert_eq!(count.load(Ordering::Relaxed), 1);
}

#[test]
fn chunks_and_windows_wait_for_demand_without_reading_ahead() {
    let mut state = ShellState::new(false);
    for (name, args, pulls, expected) in [
        ("chunks", vec!["3"], 6, json!([[0, 1, 2], [3, 4, 5]])),
        ("window", vec!["3"], 4, json!([[0, 1, 2], [1, 2, 3]])),
        (
            "window",
            vec!["3", "--stride", "2"],
            5,
            json!([[0, 1, 2], [2, 3, 4]]),
        ),
        (
            "window",
            vec!["2", "--stride", "4"],
            6,
            json!([[0, 1], [4, 5]]),
        ),
    ] {
        let (input, count) = bounded_demand(pulls);
        let transformed = apply(name, input, &args, &mut state).unwrap();
        assert!(transformed.is_stream(), "{name} {args:?}");
        assert_eq!(count.load(Ordering::Relaxed), 0);
        let first_two = apply("take", transformed, &["2"], &mut state).unwrap();
        assert_eq!(json_values(first_two), expected);
        assert_eq!(count.load(Ordering::Relaxed), pulls);
    }
}

#[test]
fn take_zero_does_not_pull_new_lazy_filters_or_windows() {
    let mut state = ShellState::new(false);
    for (name, args) in [
        ("where", vec!["n", "-gt", "2"]),
        ("chunks", vec!["3"]),
        ("window", vec!["3", "-s", "2"]),
    ] {
        let (input, count) = bounded_demand(0);
        let transformed = apply(name, input, &args, &mut state).unwrap();
        let empty = apply("take", transformed, &["0"], &mut state).unwrap();
        assert_eq!(json_values(empty), json!([]));
        assert_eq!(count.load(Ordering::Relaxed), 0);
    }
}

#[test]
fn finite_windows_match_slice_semantics_for_every_stride() {
    let mut state = ShellState::new(false);
    for len in 0..9 {
        let original: Vec<Value> = (0..len).map(Value::Int).collect();
        for size in 1..11 {
            for stride in 1..12 {
                let expected: Vec<Value> = original
                    .windows(size)
                    .step_by(stride)
                    .map(|window| Value::List(window.to_vec()))
                    .collect();
                let args = [size.to_string(), "--stride".to_owned(), stride.to_string()];
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                for streaming in [false, true] {
                    let input = if streaming {
                        counted(original.clone()).0
                    } else {
                        PipelineData::Values(original.clone())
                    };
                    let out = apply("window", input, &args, &mut state).unwrap();
                    assert_eq!(out.is_stream(), streaming);
                    assert_eq!(out.into_values().unwrap(), expected);
                }
            }
        }
    }
}

#[test]
fn window_retains_only_rows_needed_by_the_next_window() {
    let mut state = ShellState::new(false);
    for stride in [1, 2, 3, 5] {
        let payload = Arc::new(ClosureData {
            params: vec![],
            body_src: String::new(),
            captured: HashMap::new(),
        });
        let source = std::iter::repeat(Value::Closure(Arc::clone(&payload)));
        let output = apply(
            "window",
            PipelineData::Stream(Box::new(source)),
            &["3", "-s", &stride.to_string()],
            &mut state,
        )
        .unwrap();
        let mut windows = output.into_value_iter().unwrap();
        for _ in 0..3 {
            let window = windows.next().unwrap();
            // One reference each in the test and source, three in the
            // result, and only overlapping rows in the iterator.
            assert_eq!(
                Arc::strong_count(&payload),
                5 + 3usize.saturating_sub(stride)
            );
            drop(window);
        }
    }
}

#[test]
fn reject_preserves_column_order_across_changing_schemas() {
    let mut state = ShellState::new(false);
    let rows = [
        json!({"a":0,"z":1,"b":2,"c":3,"y":[4],"x":5}),
        json!({"x":0,"b":1,"z":2}),
        json!({"c":0,"b":1,"a":2}),
        json!({"b":0,"x":1,"a":2,"y":3,"c":4,"z":5}),
        json!({"y":1,"x":2}),
        json!(7),
    ]
    .map(Value::from_json)
    .to_vec();
    let expected =
        r#"[{"z":1,"y":[4],"x":5},{"x":0,"z":2},{},{"x":1,"y":3,"z":5},{"y":1,"x":2},7]"#;
    for input in [counted(rows.clone()).0, PipelineData::Values(rows)] {
        let out = apply(
            "reject",
            input,
            &["missing", "c", "a", "b", "a"],
            &mut state,
        )
        .unwrap();
        assert_eq!(json_values(out).to_string(), expected);
    }
}

#[test]
fn reject_drops_many_fields_without_reading_ahead() {
    let mut state = ShellState::new(false);
    let (input, count) = bounded_demand(2);
    let wrapped = apply("wrap", input, &["n"], &mut state).unwrap();
    let indexed = apply("enumerate", wrapped, &[], &mut state).unwrap();
    let projected = apply("reject", indexed, &["index", "item"], &mut state).unwrap();
    assert_eq!(count.load(Ordering::Relaxed), 0);
    let taken = apply("take", projected, &["2"], &mut state).unwrap();
    assert_eq!(json_values(taken), json!([{}, {}]));
    assert_eq!(count.load(Ordering::Relaxed), 2);
}

#[test]
fn moving_and_selecting_columns_preserves_requested_order() {
    let mut state = ShellState::new(false);
    for (name, args, expected) in [
        ("move", vec!["a", "--before", "a"], "abc"),
        ("move", vec!["b", "--after", "b"], "abc"),
        ("move", vec!["a", "--before", "c"], "bac"),
        ("move", vec!["c", "--after", "a"], "acb"),
        ("move", vec!["a", "--after", "missing"], "bca"),
        ("select", vec!["c", "missing", "a", "c"], "ca"),
    ] {
        let row = Value::from_json(json!({"a": 1, "b": 2, "c": 3}));
        let (input, count) = counted(vec![row]);
        let output = apply(name, input, &args, &mut state).unwrap();
        assert_eq!(count.load(Ordering::Relaxed), 0);
        let rows = output.into_values().unwrap();
        let [Value::Record(record)] = rows.as_slice() else {
            panic!("expected a single record");
        };
        assert_eq!(
            record.keys().map(String::as_str).collect::<String>(),
            expected
        );
    }
}

#[test]
fn headers_reads_only_the_schema_and_requested_rows() {
    let mut state = ShellState::new(false);
    for n in [0, 1, 2] {
        let (source, count) = bounded_demand(2 * (n + 1));
        let rows = apply("chunks", source, &["2"], &mut state).unwrap();
        let records = apply("headers", rows, &[], &mut state).unwrap();
        assert_eq!(count.load(Ordering::Relaxed), 2);
        let result = apply("first", records, &[&n.to_string()], &mut state).unwrap();
        let expected = [json!({"0": 2, "1": 3}), json!({"0": 4, "1": 5})];
        assert_eq!(json_values(result), json!(&expected[..n]));
        assert_eq!(count.load(Ordering::Relaxed), 2 * (n + 1));
    }
}

#[test]
fn headers_reports_errors_only_for_consumed_rows() {
    let run = |count| {
        let script = format!(
            "range 0..7 | each {{|n| 12 / (4 - $n)}} | chunks 2 | headers | first {count} | to-json"
        );
        Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["-c", &script])
            .output()
            .unwrap()
    };
    let prefix = run(1);
    assert!(prefix.status.success());
    assert_eq!(
        serde_json::from_slice::<JsonValue>(&prefix.stdout).unwrap(),
        json!([{"3": 6, "4": 12}])
    );
    let failure = run(2);
    assert!(!failure.status.success());
    assert!(failure.stdout.is_empty());
    assert!(String::from_utf8_lossy(&failure.stderr).contains("division by zero"));
}

#[test]
fn headers_preserves_duplicate_names_scalar_rows_and_padding() {
    let mut state = ShellState::new(false);
    let rows = vec![
        json!(["a", "b", "b"]),
        json!([1, 2, {"nested": true}, 4]),
        json!([5, 6]),
        json!(7),
    ]
    .into_iter()
    .map(Value::from_json)
    .collect::<Vec<_>>();
    for input in [counted(rows.clone()).0, PipelineData::Values(rows)] {
        let result = apply("headers", input, &[], &mut state).unwrap();
        assert_eq!(
            json_values(result),
            json!([{"a":1,"b":{"nested":true}},{"a":5,"b":null},{"a":7,"b":null}])
        );
    }
    let (bad, count) = bounded_demand(1);
    assert!(apply("headers", bad, &[], &mut state).is_err());
    assert_eq!(count.load(Ordering::Relaxed), 1);
}

#[test]
fn merge_reads_only_the_requested_prefix_or_literal_length() {
    let mut state = ShellState::new(false);
    for (literal, take, expected) in [
        (r#"{"ok":true}"#, 0, json!([])),
        (
            r#"{"ok":true}"#,
            2,
            json!([{"n":0,"ok":true},{"n":1,"ok":true}]),
        ),
        ("[]", 1, json!([])),
        (r#"[{"n":42},{"x":[1]}]"#, 1, json!([{"n":42}])),
        (
            r#"[{"n":42},{"x":[1]}]"#,
            3,
            json!([{"n":42},{"n":1,"x":[1]}]),
        ),
    ] {
        let limit = expected.as_array().unwrap().len();
        let (source, count) = bounded_demand(limit);
        let records = apply("wrap", source, &["n"], &mut state).unwrap();
        let merged = apply("merge", records, &[literal], &mut state).unwrap();
        assert_eq!(count.load(Ordering::Relaxed), 0);
        let result = apply("take", merged, &[&take.to_string()], &mut state).unwrap();
        assert_eq!(json_values(result), expected);
        assert_eq!(count.load(Ordering::Relaxed), limit);
    }
}

#[test]
fn merge_reports_only_errors_in_consumed_rows() {
    let run = |suffix: &str| {
        let script =
            format!("range 1..3 | each {{|n| 1 / (2 - $n)}} | wrap n | merge {suffix} | to-json");
        Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["-c", &script])
            .output()
            .unwrap()
    };
    for suffix in [
        r#"'{"b":2}' | first 1"#,
        r#"'[{"b":2}]'"#,
        r#"'{}' | merge '[{"b":2}]'"#,
        r#"'{}' | merge '{"b":2}' | first 1"#,
    ] {
        let out = run(suffix);
        assert!(out.status.success(), "{:?}", out.stderr);
        assert_eq!(
            serde_json::from_slice::<JsonValue>(&out.stdout).unwrap(),
            json!([{"n":1,"b":2}])
        );
    }
    for suffix in ["'{}'", "'[{},{}]' | take 2", "'{}' | merge '[{},{}]'"] {
        let out = run(suffix);
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("division by zero"));
    }
}

#[test]
fn transpose_preserves_sparse_column_order_and_duplicate_labels() {
    let mut state = ShellState::new(false);
    let rows = vec![
        Value::Null,
        Value::from_json(json!({"b": 2, "a": [1]})),
        Value::from_json(json!({"c": {"nested": true}, "b": 3})),
        Value::Int(9),
    ];
    for input in [counted(rows.clone()).0, PipelineData::Values(rows.clone())] {
        let result = apply("transpose", input, &["field", "first"], &mut state).unwrap();
        assert_eq!(
            json_values(result),
            json!([
                {"field":"b","first":null,"row1":2,"row2":3,"row3":null},
                {"field":"a","first":null,"row1":[1],"row2":null,"row3":null},
                {"field":"c","first":null,"row1":null,"row2":{"nested":true},"row3":null}
            ])
        );
    }
    let result = apply(
        "transpose",
        counted(rows).0,
        &["column", "column", "x", "x", "last"],
        &mut state,
    )
    .unwrap();
    assert_eq!(
        json_values(result),
        json!([
            {"column":null,"x":3,"last":null},
            {"column":null,"x":null,"last":null},
            {"column":null,"x":{"nested":true},"last":null}
        ])
    );
}

#[test]
fn transpose_releases_non_record_inputs_while_reading() {
    let mut state = ShellState::new(false);
    let payload = Arc::new(ClosureData {
        params: vec![],
        body_src: String::new(),
        captured: HashMap::new(),
    });
    let source = (0..100).map(move |_| {
        assert_eq!(Arc::strong_count(&payload), 1);
        Value::Closure(Arc::clone(&payload))
    });
    let input = PipelineData::Stream(Box::new(source));
    let result = apply("transpose", input, &[], &mut state).unwrap();
    assert_eq!(json_values(result), json!([]));
}

#[test]
fn transpose_rejects_incomplete_streams_before_rendering() {
    let out = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args([
            "-c",
            "range 0..3 | each {|n| 1 / (2 - $n)} | wrap n | transpose | to-json",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("division by zero"));
}

#[test]
fn chunks_keep_partial_tail_and_move_rows_without_cloning_payloads() {
    let mut state = ShellState::new(false);
    let payload = Arc::new(ClosureData {
        params: vec![],
        body_src: String::new(),
        captured: HashMap::new(),
    });
    let values = vec![Value::Closure(Arc::clone(&payload)); 5];
    let (input, count) = counted(values);
    let output = apply("chunks", input, &["3"], &mut state).unwrap();
    let chunks = output.into_values().unwrap();
    assert!(
        matches!(&chunks[..], [Value::List(a), Value::List(b)] if a.len() == 3 && b.len() == 2)
    );
    assert_eq!(count.load(Ordering::Relaxed), 5);
    assert_eq!(Arc::strong_count(&payload), 6);
    drop(chunks);
    assert_eq!(Arc::strong_count(&payload), 1);
}

#[test]
fn grouped_streams_retain_only_the_current_group_and_window() {
    let mut state = ShellState::new(false);
    let width = 7;
    for (name, args) in [
        ("chunks", vec!["7"]),
        ("window", vec!["7"]),
        ("window", vec!["7", "--stride", "3"]),
        ("window", vec!["7", "--stride", "12"]),
    ] {
        let payload = Arc::new(ClosureData {
            params: vec![],
            body_src: String::new(),
            captured: HashMap::new(),
        });
        let pulls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&pulls);
        let source_payload = Arc::clone(&payload);
        let source = (0..5000).map(move |_| {
            counter.fetch_add(1, Ordering::Relaxed);
            assert!(
                Arc::strong_count(&source_payload) <= 2 * width + 3,
                "input rows were retained beyond the current group"
            );
            Value::Closure(Arc::clone(&source_payload))
        });
        let output = apply(
            name,
            PipelineData::Stream(Box::new(source)),
            &args,
            &mut state,
        )
        .unwrap();
        for group in output.into_value_iter().unwrap() {
            assert!(matches!(group, Value::List(ref items) if items.len() <= width));
            assert!(Arc::strong_count(&payload) <= 2 * width + 3);
        }
        assert_eq!(pulls.load(Ordering::Relaxed), 5000);
        assert_eq!(Arc::strong_count(&payload), 1);
    }
}

#[test]
fn grouping_arguments_fail_before_consuming_input() {
    let mut state = ShellState::new(false);
    for (name, cases) in [
        (
            "chunks",
            vec![vec![], vec!["0"], vec!["-1"], vec!["x"], vec!["1", "2"]],
        ),
        (
            "window",
            vec![
                vec![],
                vec!["0"],
                vec!["-1"],
                vec!["x"],
                vec!["1", "2"],
                vec!["1", "--stride"],
                vec!["1", "--stride", "0"],
                vec!["1", "--stride", "-1"],
                vec!["1", "--stride", "x"],
                vec!["1", "--stride", "2", "-s", "3"],
                vec!["1", "--unknown", "2"],
            ],
        ),
    ] {
        for args in cases {
            let (input, count) = bounded_demand(0);
            assert!(
                apply(name, input, &args, &mut state).is_err(),
                "{name} {args:?}"
            );
            assert_eq!(count.load(Ordering::Relaxed), 0);
        }
    }
}

#[test]
fn extreme_sizes_do_not_overflow_or_allocate_a_user_sized_buffer() {
    let mut state = ShellState::new(false);
    let max = usize::MAX.to_string();
    for (name, args, expected) in [
        ("chunks", vec![max.as_str()], json!([[1, 2, 3]])),
        ("window", vec![max.as_str()], json!([])),
        (
            "window",
            vec!["2", "--stride", max.as_str()],
            json!([[1, 2]]),
        ),
    ] {
        for streaming in [false, true] {
            let values = vec![Value::Int(1), Value::Int(2), Value::Int(3)];
            let input = if streaming {
                counted(values).0
            } else {
                PipelineData::Values(values)
            };
            assert_eq!(
                json_values(apply(name, input, &args, &mut state).unwrap()),
                expected,
                "{name} {args:?}"
            );
        }
    }
}

#[test]
fn new_stream_consumers_still_reject_malformed_json_boundaries() {
    let mut state = ShellState::new(false);
    install_predicate(&mut state, "true");
    for (name, args) in [
        ("where", vec!["n", "-gt", "0"]),
        ("any", vec!["predicate"]),
        ("all", vec!["predicate"]),
        ("is-empty", vec![]),
        ("chunks", vec!["2"]),
        ("window", vec!["2"]),
    ] {
        let input = PipelineData::Bytes(b"1\ninvalid\n".to_vec());
        assert!(apply(name, input, &args, &mut state).is_err(), "{name}");
    }
}

#[test]
fn command_line_grouped_stream_pipeline_preserves_values() {
    let out = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args([
            "-c",
            "range 0..1000 | wrap n | where n -ge 3 | window 3 --stride 2 | take 2 | to-json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<JsonValue>(&out.stdout).unwrap(),
        json!([[{"n": 3}, {"n": 4}, {"n": 5}], [{"n": 5}, {"n": 6}, {"n": 7}]])
    );
}

#[test]
fn rowwise_text_numeric_and_table_transforms_are_lazy() {
    let mut state = ShellState::new(false);
    for (name, args, expected) in [
        ("str", vec!["upcase"], json!(["0", "1"])),
        ("parse", vec!["{n}"], json!([{"n":"0"},{"n":"1"}])),
        ("format", vec!["第{}行"], json!(["第0行", "第1行"])),
        ("lines", vec![], json!(["0", "1"])),
        ("split", vec!["row", ","], json!(["0", "1"])),
        (
            "split",
            vec!["column", ",", "n"],
            json!([{"n":"0"},{"n":"1"}]),
        ),
        ("into", vec!["string"], json!(["0", "1"])),
        ("unique", vec![], json!([0, 1])),
        ("math", vec!["abs"], json!([0, 1])),
        ("append", vec!["42"], json!([0, 1])),
        ("prepend", vec!["42"], json!([42, 0])),
    ] {
        let n = if name == "prepend" { 1 } else { 2 };
        let (input, count) = bounded_demand(n);
        let stage = apply(name, input, &args, &mut state).unwrap();
        assert!(stage.is_stream(), "{name}");
        assert_eq!(count.load(Ordering::Relaxed), 0, "{name}");
        let result = apply("take", stage, &["2"], &mut state).unwrap();
        assert_eq!(json_values(result), expected, "{name}");
        assert_eq!(count.load(Ordering::Relaxed), n, "{name}");
    }
    install_predicate(&mut state, "$it.n + 1");
    let (mut input, count) = bounded_demand(2);
    for (name, args) in [
        ("wrap", vec!["n"]),
        ("insert", vec!["a", "predicate"]),
        ("upsert", vec!["b", "0"]),
        ("update", vec!["a", "predicate"]),
        ("move", vec!["b", "--before", "n"]),
        ("rename", vec!["a", "x"]),
        ("get", vec!["x"]),
    ] {
        input = apply(name, input, &args, &mut state).unwrap();
        assert!(input.is_stream(), "{name}");
        assert_eq!(count.load(Ordering::Relaxed), 0);
    }
    assert_eq!(
        json_values(apply("take", input, &["2"], &mut state).unwrap()),
        json!([1, 2])
    );
    assert_eq!(count.load(Ordering::Relaxed), 2);
}

#[test]
fn stream_get_only_looks_ahead_for_an_initial_missing_cell() {
    let mut state = ShellState::new(false);
    for (args, pulls, expected) in [
        (vec!["n"], 1, json!([0])),
        (vec!["missing"], 2, json!([null])),
        (vec!["-i", "missing"], 1, json!([null])),
        (vec!["3.n"], 4, json!([3])),
    ] {
        let (input, count) = bounded_demand(pulls);
        let rows = apply("wrap", input, &["n"], &mut state).unwrap();
        let projected = apply("get", rows, &args, &mut state).unwrap();
        assert_eq!(count.load(Ordering::Relaxed), 0);
        let out = apply("take", projected, &["1"], &mut state).unwrap();
        assert_eq!(json_values(out), expected);
        assert_eq!(count.load(Ordering::Relaxed), pulls);
    }
    let (input, _) = counted((0..10).map(Value::Int).collect());
    assert_eq!(
        json_values(apply("get", input, &["-3"], &mut state).unwrap()),
        json!([7])
    );
}

#[test]
fn drop_only_buffers_its_tail_and_unique_only_scans_to_the_requested_key() {
    let mut state = ShellState::new(false);
    for (drop, limit, pulls) in [(0, 2, 2), (4, 2, 6), (usize::MAX, 0, 0)] {
        let (input, count) = bounded_demand(pulls);
        let dropped = apply("drop", input, &[&drop.to_string()], &mut state).unwrap();
        assert_eq!(count.load(Ordering::Relaxed), 0);
        let out = apply("take", dropped, &[&limit.to_string()], &mut state).unwrap();
        assert_eq!(out.into_values().unwrap().len(), limit);
        assert_eq!(count.load(Ordering::Relaxed), pulls);
    }
    let (input, count) = counted([1, 1, 1, 2, 3].into_iter().map(Value::Int).collect());
    let unique = apply("unique", input, &[], &mut state).unwrap();
    assert_eq!(
        json_values(apply("first", unique, &["2"], &mut state).unwrap()),
        json!([1, 2])
    );
    assert_eq!(count.load(Ordering::Relaxed), 4);
}

#[test]
fn par_each_without_proven_full_demand_never_speculates() {
    let mut state = ShellState::new(false);
    install_predicate(&mut state, "if $it % 2 == 0 { $it * 10 } else { null }");
    let (input, pulled) = bounded_demand(5);
    let stream = apply(
        "par-each",
        input,
        &["--threads", "4", "predicate"],
        &mut state,
    )
    .unwrap();
    assert!(stream.is_stream());
    assert_eq!(pulled.load(Ordering::Relaxed), 0);
    let rows = apply("take", stream, &["3"], &mut state).unwrap();
    assert_eq!(json_values(rows), json!([0, 20, 40]));
    assert_eq!(pulled.load(Ordering::Relaxed), 5);
}

#[test]
fn par_each_rejects_bad_options_before_pulling_rows() {
    let mut state = ShellState::new(false);
    install_predicate(&mut state, "$it");
    for args in [
        vec!["-t", "0", "predicate"],
        vec!["--threads", "NaN", "predicate"],
        vec!["--threads=9999999", "predicate"],
        vec!["predicate", "-t"],
        vec!["predicate", "predicate"],
        vec!["--typo", "predicate"],
    ] {
        let (input, _) = bounded_demand(0);
        assert!(matches!(
            apply("par-each", input, &args, &mut state),
            Err(2)
        ));
    }
}

#[test]
fn first_row_projections_never_probe_a_second_row() {
    let mut state = ShellState::new(false);
    for (name, expected) in [("columns", json!(["n"])), ("values", json!([0]))] {
        let (source, count) = bounded_demand(1);
        let records = apply("wrap", source, &["n"], &mut state).unwrap();
        let deferred = apply("merge", records, &["[{},{}]"], &mut state).unwrap();
        let output = apply(name, deferred, &[], &mut state).unwrap();
        assert_eq!(json_values(output), expected);
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn rename_preserves_the_first_position_and_last_value_on_collisions() {
    let mut state = ShellState::new(false);
    let rows = vec![
        json!({"a":1, "k":2, "b":3, "end":4}),
        json!({"b":5, "k":6, "a":[7], "end":8}),
        json!({"k":9, "a":null, "end":10}),
        json!({"b":false}),
        json!(42),
    ];
    let expected = json!([
        {"b":3, "k":2, "end":4},
        {"b":[7], "k":6, "end":8},
        {"k":9, "b":null, "end":10},
        {"b":false},
        42
    ]);
    for (target, expected) in [("b", expected), ("a", json!(rows))] {
        let values = rows.iter().cloned().map(Value::from_json).collect();
        let (input, count) = counted(values);
        let result = apply("rename", input, &["a", target], &mut state).unwrap();
        assert_eq!(count.load(Ordering::Relaxed), 0);
        // JSON object equality alone would ignore field order.
        assert_eq!(json_values(result).to_string(), expected.to_string());
    }
}
