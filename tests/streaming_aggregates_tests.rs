use indexmap::IndexMap;
use jsh::environment::ShellState;
use jsh::pipeline_data::PipelineData;
use jsh::value::{ClosureData, Value};
use jsh::value_builtins::VALUE_BUILTINS;
use std::collections::HashMap;
use std::ops::Range;
use std::process::Command;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

/// Every generated record owns a probe reference. Observing the peak number
/// of live references detects whole-stream buffering without allocator timing
/// or RSS thresholds, and without storing the generated rows in the test.
struct TrackedRows {
    range: Range<i64>,
    probe: Arc<ClosureData>,
    pulls: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

impl Iterator for TrackedRows {
    type Item = Value;

    fn next(&mut self) -> Option<Value> {
        let n = self.range.next()?;
        self.pulls.fetch_add(1, Ordering::Relaxed);
        let mut row = IndexMap::new();
        row.insert("n".to_owned(), Value::Int(n));
        row.insert(
            "payload".to_owned(),
            Value::Closure(Arc::clone(&self.probe)),
        );
        self.peak
            .fetch_max(Arc::strong_count(&self.probe), Ordering::Relaxed);
        Some(Value::Record(row))
    }
}

struct Probe {
    payload: Arc<ClosureData>,
    pulls: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

fn tracked(range: Range<i64>) -> (PipelineData, Probe) {
    let payload = Arc::new(ClosureData {
        params: vec![],
        body_src: String::new(),
        captured: HashMap::new(),
    });
    let pulls = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let input = PipelineData::Stream(Box::new(TrackedRows {
        range,
        probe: Arc::clone(&payload),
        pulls: Arc::clone(&pulls),
        peak: Arc::clone(&peak),
    }));
    (
        input,
        Probe {
            payload,
            pulls,
            peak,
        },
    )
}

fn apply(
    name: &str,
    input: PipelineData,
    args: &[&str],
    state: &mut ShellState,
) -> Result<Vec<Value>, i32> {
    VALUE_BUILTINS[name](
        input,
        &args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>(),
        state,
    )?
    .into_values()
}

#[test]
fn count_and_length_consume_rows_without_retaining_payloads() {
    for name in ["count", "length"] {
        let (input, probe) = tracked(0..1000);
        let output = apply(name, input, &[], &mut ShellState::new(false)).unwrap();
        assert_eq!(output, vec![Value::Int(1000)], "{name}");
        assert_eq!(probe.pulls.load(Ordering::Relaxed), 1000);
        assert!(
            probe.peak.load(Ordering::Relaxed) <= 3,
            "{name} retained input rows"
        );
        assert_eq!(Arc::strong_count(&probe.payload), 1);
    }
}

#[test]
fn simple_math_folds_retain_constant_rows_and_preserve_results() {
    for (op, expected) in [
        ("sum", Value::Int(4950)),
        ("avg", Value::Float(49.5)),
        ("mean", Value::Float(49.5)),
        ("min", Value::Int(0)),
        ("max", Value::Int(99)),
        ("product", Value::Int(0)),
    ] {
        let (input, probe) = tracked(0..100);
        let output = apply("math", input, &[op, "n"], &mut ShellState::new(false)).unwrap();
        assert_eq!(output, vec![expected], "{op}");
        assert_eq!(probe.pulls.load(Ordering::Relaxed), 100);
        assert!(
            probe.peak.load(Ordering::Relaxed) <= 3,
            "{op} retained input rows"
        );
        assert_eq!(Arc::strong_count(&probe.payload), 1);
    }
}

#[test]
fn last_keeps_only_requested_tail_in_original_order() {
    for n in [0, 1, 3, 1001] {
        let (input, probe) = tracked(0..1000);
        let output = apply(
            "last",
            input,
            &[&n.to_string()],
            &mut ShellState::new(false),
        )
        .unwrap();
        let expected_len = n.min(1000);
        assert_eq!(output.len(), expected_len);
        assert_eq!(probe.pulls.load(Ordering::Relaxed), 1000);
        assert!(probe.peak.load(Ordering::Relaxed) <= expected_len + 3);
        let indices: Vec<i64> = output
            .iter()
            .map(|row| match row.get("n") {
                Some(Value::Int(n)) => *n,
                _ => panic!("missing n"),
            })
            .collect();
        assert_eq!(
            indices,
            ((1000 - expected_len as i64)..1000).collect::<Vec<_>>()
        );
        drop(output);
        assert_eq!(Arc::strong_count(&probe.payload), 1);
    }
    let (input, _) = tracked(0..2);
    assert_eq!(
        apply(
            "last",
            input,
            &[&usize::MAX.to_string()],
            &mut ShellState::new(false)
        )
        .unwrap()
        .len(),
        2
    );
}

fn install_reducer(state: &mut ShellState, body: &str) {
    state.let_vars.insert(
        "f".to_owned(),
        Value::Closure(Arc::new(ClosureData {
            params: vec!["acc".to_owned(), "it".to_owned()],
            body_src: body.to_owned(),
            captured: HashMap::new(),
        })),
    );
}

#[test]
fn reduce_consumes_stream_incrementally_without_retaining_rows() {
    let (input, probe) = tracked(0..1000);
    let mut state = ShellState::new(false);
    install_reducer(&mut state, "$acc + $it.n");
    let output = apply("reduce", input, &["-i", "0", "f"], &mut state).unwrap();
    assert_eq!(output, vec![Value::Int(499500)]);
    assert_eq!(probe.pulls.load(Ordering::Relaxed), 1000);
    assert!(probe.peak.load(Ordering::Relaxed) <= 4);
    assert_eq!(Arc::strong_count(&probe.payload), 1);
}

#[test]
fn reduce_failure_stops_demand_and_empty_semantics_stay_unchanged() {
    let (input, probe) = tracked(0..1000);
    let mut state = ShellState::new(false);
    install_reducer(&mut state, "$acc / 0");
    assert!(apply("reduce", input, &["-i", "0", "f"], &mut state).is_err());
    assert_eq!(probe.pulls.load(Ordering::Relaxed), 1);
    assert_eq!(Arc::strong_count(&probe.payload), 1);
    assert_eq!(
        apply("reduce", PipelineData::Empty, &["f"], &mut state).unwrap(),
        vec![Value::Null]
    );
    assert_eq!(
        apply("reduce", PipelineData::Empty, &["-i", "7", "f"], &mut state).unwrap(),
        vec![Value::Int(7)]
    );
}

#[test]
fn math_keeps_numeric_coercion_missing_field_and_statistics_behavior() {
    let cases = [
        ("sum", "[1,\"2\",true,null,\"oops\",3.5]", 7.5),
        ("avg", "[1,\"2\",true,null,\"oops\",3.5]", 1.875),
        ("median", "[4,1,3,2]", 2.5),
        ("variance", "[1,2,3]", 2.0 / 3.0),
        ("stddev", "[1,2,3]", (2.0_f64 / 3.0).sqrt()),
    ];
    for (op, input, expected) in cases {
        let output = apply(
            "math",
            PipelineData::Bytes(input.as_bytes().to_vec()),
            &[op],
            &mut ShellState::new(false),
        )
        .unwrap();
        assert_eq!(output[0].as_f64().unwrap(), expected, "{op}");
    }
    for op in [
        "sum", "min", "max", "avg", "product", "median", "variance", "stddev",
    ] {
        assert!(
            apply(
                "math",
                PipelineData::Empty,
                &[op],
                &mut ShellState::new(false)
            )
            .is_err(),
            "{op}"
        );
    }
}

#[test]
fn aggregate_cli_pipelines_keep_their_public_results() {
    for (script, expected) in [
        ("range 1..1000 | count", "1000"),
        ("range 1..1000 | length", "1000"),
        ("range 1..1000 | math sum", "500500"),
        ("range 1..1000 | math avg", "500.5"),
        ("range 1..1000 | last 3 | to-json", "[998,999,1000]"),
        (
            "range 1..1000 | reduce -i 0 {|acc,it| $acc + $it}",
            "500500",
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["-c", script])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{script}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            json,
            serde_json::from_str::<serde_json::Value>(expected).unwrap(),
            "{script}"
        );
    }
}

#[test]
fn count_and_length_preserve_eager_input_and_json_error_behavior() {
    for name in ["count", "length"] {
        let mut state = ShellState::new(false);
        for input in [
            PipelineData::Values(vec![Value::Null, Value::Bool(false)]),
            PipelineData::Bytes(b"[null,false]".to_vec()),
        ] {
            assert_eq!(
                apply(name, input, &[], &mut state).unwrap(),
                vec![Value::Int(2)]
            );
        }
        assert_eq!(
            apply(name, PipelineData::Empty, &[], &mut state).unwrap(),
            vec![Value::Int(0)]
        );
        assert!(apply(
            name,
            PipelineData::Bytes(b"not json".to_vec()),
            &[],
            &mut state
        )
        .is_err());
    }
}

#[test]
fn summaries_keep_only_group_state_and_first_seen_order() {
    let (input, probe) = tracked(0..10_000);
    let input = input
        .map_values(|mut row| {
            if let Value::Record(r) = &mut row {
                let Value::Int(n) = r["n"] else {
                    unreachable!()
                };
                r.insert("bucket".into(), Value::Int(1 - n % 2));
            }
            row
        })
        .unwrap();
    let result = apply(
        "summarize",
        input,
        &[
            "--by", "bucket", "count", "min", "n", "max", "n", "sum", "n", "avg", "n",
        ],
        &mut ShellState::new(false),
    )
    .unwrap();
    assert_eq!(probe.pulls.load(Ordering::Relaxed), 10_000);
    assert!(probe.peak.load(Ordering::Relaxed) <= 3);
    assert_eq!(Arc::strong_count(&probe.payload), 1);
    assert_eq!(
        result.iter().map(Value::to_json).collect::<Vec<_>>(),
        serde_json::json!([
            {"bucket":1, "count":5000, "min_n":0, "max_n":9998, "sum_n":24995000, "avg_n":4999},
            {"bucket":0, "count":5000, "min_n":1, "max_n":9999, "sum_n":25000000, "avg_n":5000}
        ])
        .as_array()
        .unwrap()
        .as_slice()
    );
}

#[test]
fn typed_summary_keys_do_not_coalesce_values_with_matching_display_text() {
    let mut state = ShellState::new(false);
    let input = r#"[{"a":1,"b":true,"x":1},{"a":"1","b":true,"x":"3"},{"a":1.0,"b":true,"x":2},{"a":1,"b":false,"x":3},{"a":1,"b":true,"x":5},{"b":true},{"a":null,"b":true,"x":"bad"}]"#;
    let out = apply(
        "summarize",
        PipelineData::Bytes(input.as_bytes().to_vec()),
        &[
            "--by", "a", "--by", "b", "count", "sum", "x", "avg", "x", "variance", "x", "stddev",
            "x",
        ],
        &mut state,
    )
    .unwrap();
    assert_eq!(out.len(), 5);
    assert_eq!(
        out[0].to_json(),
        serde_json::json!({"a":1,"b":true,"count":2,"sum_x":6,"avg_x":3,"variance_x":4,"stddev_x":2})
    );
    assert!(matches!(out[1].get("a"), Some(Value::String(_))));
    assert!(matches!(out[2].get("a"), Some(Value::Float(_))));
    assert_eq!(out[3].get("b"), Some(&Value::Bool(false)));
    assert_eq!(out[4].get("count"), Some(&Value::Int(2)));
    for metric in ["sum_x", "avg_x", "variance_x", "stddev_x"] {
        assert_eq!(out[4].get(metric), Some(&Value::Null));
    }
}

#[test]
fn summaries_define_empty_inputs_validate_first_and_reject_overflow() {
    let mut state = ShellState::new(false);
    let global = apply(
        "summarize",
        PipelineData::Empty,
        &["count", "sum", "n"],
        &mut state,
    )
    .unwrap();
    assert_eq!(
        global[0].to_json(),
        serde_json::json!({"count":0,"sum_n":null})
    );
    let grouped = apply("summarize", PipelineData::Empty, &["--by", "n"], &mut state).unwrap();
    assert!(grouped.is_empty());
    let counts = apply("summarize", tracked(0..2).0, &["--by", "n"], &mut state).unwrap();
    assert_eq!(counts[1].to_json(), serde_json::json!({"n":1,"count":1}));
    for args in [
        &["bogus"][..],
        &["sum"],
        &["--by"],
        &["--by", "count"],
        &["--by", "k", "--by", "k"],
        &["count", "count"],
        &["avg", "x", "avg", "x"],
        &["--by", "sum_x", "sum", "x"],
    ] {
        let (input, probe) = tracked(0..10);
        assert!(
            apply("summarize", input, args, &mut state).is_err(),
            "{args:?}"
        );
        assert_eq!(probe.pulls.load(Ordering::Relaxed), 0);
    }
    let input = PipelineData::Bytes(br#"[{"n":9223372036854775807},{"n":1}]"#.to_vec());
    assert!(apply("summarize", input, &["sum", "n"], &mut state).is_err());
    assert!(state.last_error.is_some());
}

#[test]
fn large_integer_offsets_preserve_variance_and_median() {
    let mut state = ShellState::new(false);
    for origin in [i64::MIN, 9007199254740992, i64::MAX - 2] {
        for (op, expected) in [
            ("variance", Value::Float(2.0 / 3.0)),
            ("stddev", Value::Float((2.0_f64 / 3.0).sqrt())),
            ("median", Value::Int(origin + 1)),
        ] {
            let values = [origin + 2, origin, origin + 1].into_iter().map(Value::Int);
            let result = apply(
                "math",
                PipelineData::Stream(Box::new(values)),
                &[op],
                &mut state,
            )
            .unwrap();
            assert_eq!(result, vec![expected], "{op} at {origin}");
        }
    }
    for (numbers, expected) in [
        (
            vec![Value::Int(i64::MAX), Value::Int(i64::MIN)],
            Value::Float(-0.5),
        ),
        (vec![Value::Float(f64::MAX); 2], Value::Float(f64::MAX)),
        (
            vec![Value::Float(f64::NAN), Value::Int(4), Value::Int(1)],
            Value::Int(4),
        ),
    ] {
        let result = apply(
            "math",
            PipelineData::Values(numbers),
            &["median"],
            &mut state,
        )
        .unwrap();
        assert_eq!(result, vec![expected]);
    }
}

#[test]
fn means_and_even_medians_round_after_combining_the_middle_values() {
    let mut state = ShellState::new(false);
    let base = 1_i64 << 53;
    for (a, b, expected) in [
        (Value::Int(base + 1), Value::Float(-(base as f64)), 0.5),
        (
            Value::Int(base + 1),
            Value::Float(1e-17),
            4_503_599_627_370_497.0,
        ),
        (
            Value::Int(-base - 1),
            Value::Float(-1e-17),
            -4_503_599_627_370_497.0,
        ),
        (Value::Int(-base - 1), Value::Float(base as f64), -0.5),
        (Value::Int(i64::MAX), Value::Float(i64::MIN as f64), -0.5),
        (
            Value::Int(base + 1),
            Value::Int(base + 2),
            (base + 2) as f64,
        ),
        (
            Value::Int(-base - 1),
            Value::Int(-base - 2),
            (-base - 2) as f64,
        ),
        // Midpoints exactly halfway between f64 values round to even.
        (
            Value::Int(base / 2),
            Value::Int(base / 2 + 1),
            (base / 2) as f64,
        ),
        (
            Value::Int(base / 2 + 1),
            Value::Int(base / 2 + 2),
            (base / 2 + 2) as f64,
        ),
    ] {
        for op in ["avg", "median"] {
            for pair in [vec![a.clone(), b.clone()], vec![b.clone(), a.clone()]] {
                let result = apply("math", PipelineData::Values(pair), &[op], &mut state).unwrap();
                assert_eq!(result[0].as_f64(), Some(expected), "{op}({a:?}, {b:?})");
            }
        }
    }
    let rows = br#"[{"n":9007199254740993},{"n":9007199254740994},{"n":9007199254740993}]"#;
    let result = apply(
        "summarize",
        PipelineData::Bytes(rows.to_vec()),
        &["avg", "n"],
        &mut state,
    )
    .unwrap();
    assert_eq!(result[0].get("avg_n"), Some(&Value::Int(base + 2)));
}

#[test]
fn grouped_results_in_cli_have_deterministic_columns_and_expose_source_errors() {
    let script = "range 1..4 | wrap n | update k {|r| $r.n % 2} | summarize --by k count avg n max n | sort-by -r max_n | take 1 | to-json";
    let out = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let rows: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        rows.to_string(),
        r#"[{"k":0,"count":2,"avg_n":3,"max_n":4}]"#
    );
    let out = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args([
            "--norc",
            "-c",
            "range 0..5 | each {|x| 1 / (4 - $x)} | wrap n | summarize sum n | to-json",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("division by zero"));
}

#[test]
fn exact_sums_and_scaled_spread_handle_extreme_finite_inputs() {
    let large = 9_007_199_254_740_993_i64;
    let mut state = ShellState::new(false);
    for (op, values, expected) in [
        (
            "sum",
            vec![Value::Float(1e20), Value::Int(3), Value::Float(-1e20)],
            3.0,
        ),
        (
            "avg",
            vec![Value::Float(1e20), Value::Int(3), Value::Float(-1e20)],
            1.0,
        ),
        (
            "sum",
            vec![Value::Int(large), Value::Float(-((large - 1) as f64))],
            1.0,
        ),
        (
            "sum",
            vec![Value::Float(-((large - 1) as f64)), Value::Int(large)],
            1.0,
        ),
        (
            "variance",
            vec![Value::Int(large), Value::Float((large - 1) as f64)],
            0.25,
        ),
        (
            "stddev",
            vec![Value::Float((large - 1) as f64), Value::Int(large)],
            0.5,
        ),
        ("avg", vec![Value::Float(f64::MAX); 2], f64::MAX),
        (
            "sum",
            vec![
                Value::Float(1e50),
                Value::Int(1),
                Value::Float(1e100),
                Value::Float(-1e50),
                Value::Float(-1e100),
            ],
            1.0,
        ),
        (
            "stddev",
            vec![Value::Float(-1e308), Value::Float(1e308)],
            1e308,
        ),
        (
            "stddev",
            vec![Value::Float(-1e-300), Value::Float(1e-300)],
            1e-300,
        ),
        (
            "variance",
            vec![Value::Float(-1e150), Value::Float(1e150)],
            1e300,
        ),
        ("variance", vec![Value::Float(0.125); 10], 0.0),
    ] {
        let input = PipelineData::Stream(Box::new(values.into_iter()));
        let result = apply("math", input, &[op], &mut state).unwrap();
        let actual = result[0].as_f64().unwrap();
        assert!(
            actual == expected || (actual / expected - 1.0).abs() <= 3.0 * f64::EPSILON,
            "{op}: expected {expected:e}, got {actual:e}"
        );
    }
    let input = PipelineData::Bytes(br#"[{"n":1e20},{"n":3},{"n":-1e20}]"#.to_vec());
    let summary = apply("summarize", input, &["sum", "n", "avg", "n"], &mut state).unwrap();
    assert_eq!(
        summary[0].to_json(),
        serde_json::json!({"sum_n":3,"avg_n":1})
    );
}
