use indexmap::IndexMap;
use jsh::environment::ShellState;
use jsh::pipeline_data::PipelineData;
use jsh::value::{ClosureData, Value};
use jsh::value_builtins::VALUE_BUILTINS;
use std::collections::HashMap;
use std::sync::Arc;

fn run(
    command: &str,
    values: Vec<Value>,
    params: &[&str],
    body: &str,
    captured: HashMap<String, Value>,
    keep_empty: bool,
    threads: usize,
) -> Result<Vec<Value>, i32> {
    let mut state = ShellState::new(false);
    state.let_vars.insert(
        "f".to_owned(),
        Value::Closure(Arc::new(ClosureData {
            params: params.iter().map(|name| (*name).to_owned()).collect(),
            body_src: body.to_owned(),
            captured,
        })),
    );
    let mut args = vec![];
    if command == "par-each" {
        args.extend(["-t".to_owned(), threads.to_string()]);
    }
    if keep_empty {
        args.push("--keep-empty".to_owned());
    }
    args.push("f".to_owned());
    VALUE_BUILTINS[command](PipelineData::Values(values), &args, &mut state)?.into_values()
}

#[test]
fn par_each_matches_sequential_bindings_for_captures_in_and_missing_parameters() {
    for (params, body, captured) in [
        (
            vec![],
            "$in",
            HashMap::from([("in".to_owned(), Value::Int(7))]),
        ),
        (
            vec!["x"],
            "$in",
            HashMap::from([("in".to_owned(), Value::Int(7))]),
        ),
        (
            vec!["in"],
            "$in",
            HashMap::from([("in".to_owned(), Value::Int(7))]),
        ),
        (
            vec!["x", "y"],
            "$y",
            HashMap::from([("y".to_owned(), Value::Int(99))]),
        ),
        (
            vec!["x", "x"],
            "$x",
            HashMap::from([("x".to_owned(), Value::Int(99))]),
        ),
        (
            vec![],
            "$x + 1",
            HashMap::from([("x".to_owned(), Value::Int(41))]),
        ),
        (vec![], "$in * 2", HashMap::new()),
    ] {
        for keep in [false, true] {
            let input = vec![Value::Int(1), Value::Int(2), Value::Int(3)];
            let expected = run(
                "each",
                input.clone(),
                &params,
                body,
                captured.clone(),
                keep,
                1,
            )
            .unwrap();
            for threads in [1, 2, 20] {
                let output = run(
                    "par-each",
                    input.clone(),
                    &params,
                    body,
                    captured.clone(),
                    keep,
                    threads,
                )
                .unwrap();
                assert_eq!(
                    output, expected,
                    "params={params:?}, body={body}, keep={keep}, threads={threads}"
                );
            }
        }
    }
}

#[test]
fn par_each_matches_sequential_json_literal_decoding() {
    for body in [
        r#""\u4e2d\u6587""#,
        r#"[1,"two",null]"#,
        r#"{"a":1,"b":"\u4e2d"}"#,
        "9223372036854775808",
    ] {
        let input = vec![Value::Int(1), Value::Int(2)];
        let expected = run("each", input.clone(), &["x"], body, HashMap::new(), true, 1).unwrap();
        let actual = run("par-each", input, &["x"], body, HashMap::new(), true, 2).unwrap();
        assert_eq!(actual, expected, "{body}");
    }
}

#[test]
fn par_each_preserves_record_order_and_captured_snapshot() {
    let probe = Arc::new(ClosureData {
        params: vec![],
        body_src: String::new(),
        captured: HashMap::new(),
    });
    let mut config = IndexMap::new();
    config.insert("offset".to_owned(), Value::Int(7));
    config.insert(
        "unused_payload".to_owned(),
        Value::List(vec![Value::Closure(Arc::clone(&probe)); 100]),
    );
    let captured = HashMap::from([("config".to_owned(), Value::Record(config))]);
    let input: Vec<Value> = (0..1000)
        .map(|n| Value::Record(IndexMap::from([("n".to_owned(), Value::Int(n))])))
        .collect();
    let output = run(
        "par-each",
        input,
        &["row"],
        "$row.n + $config.offset",
        captured,
        false,
        4,
    )
    .unwrap();
    assert_eq!(output, (7..1007).map(Value::Int).collect::<Vec<_>>());
    assert_eq!(Arc::strong_count(&probe), 1);
}

#[test]
fn par_each_expression_failures_never_return_partial_or_null_results() {
    for body in [
        "$x / 0",
        "$x + 18446744073709551616",
        "$x + 9223372036854775807",
    ] {
        for command in ["each", "par-each"] {
            let output = run(
                command,
                vec![Value::Int(1); 100],
                &["x"],
                body,
                HashMap::new(),
                true,
                4,
            );
            assert!(output.is_err(), "{command}: {body}");
        }
    }
    let empty = run(
        "par-each",
        vec![],
        &["x"],
        "$x + 18446744073709551616",
        HashMap::new(),
        false,
        4,
    )
    .unwrap();
    assert!(empty.is_empty());
}

#[test]
fn par_each_shell_body_still_uses_sequential_fallback() {
    let input = vec![Value::Int(1), Value::Int(2)];
    let expected = run(
        "each",
        input.clone(),
        &["x"],
        "test $x -gt 0",
        HashMap::new(),
        false,
        1,
    )
    .unwrap();
    let output = run(
        "par-each",
        input,
        &["x"],
        "test $x -gt 0",
        HashMap::new(),
        false,
        4,
    )
    .unwrap();
    assert_eq!(output, expected);
}

#[test]
fn integer_maps_bind_each_closure_independently_and_preserve_other_row_types() {
    let rows = vec![Value::Int(1), Value::Float(1.25), Value::String("n".into())];
    let captured = HashMap::from([("in".to_owned(), Value::Int(99))]);
    for (params, captures, expected) in [
        (
            vec!["in"],
            captured.clone(),
            vec![
                Value::Int(3),
                Value::Float(3.25),
                Value::String("n2".into()),
            ],
        ),
        (vec!["x"], captured, vec![Value::Int(101); 3]),
        (
            vec![],
            HashMap::new(),
            vec![
                Value::Int(3),
                Value::Float(3.25),
                Value::String("n2".into()),
            ],
        ),
    ] {
        let output = run(
            "par-each",
            rows.clone(),
            &params,
            "$in + 2",
            captures,
            false,
            4,
        )
        .unwrap();
        assert_eq!(output, expected);
    }
    // The second parameter is missing and shadows the first.
    assert!(run(
        "par-each",
        vec![Value::Int(1)],
        &["in", "in"],
        "$in + 2",
        HashMap::new(),
        false,
        4,
    )
    .is_err());
}

#[test]
fn ordered_integer_batches_match_regular_arithmetic_at_the_boundaries() {
    let mut rows: Vec<_> = (-2048..=2048).map(Value::Int).collect();
    rows.extend([Value::Int(i64::MIN), Value::Int(i64::MAX)]);
    for body in ["$x / 2", "$x % -1", "$x * 1", "$x - 0", "$x + 0"] {
        let result = run(
            "par-each",
            rows.clone(),
            &["x"],
            body,
            HashMap::new(),
            false,
            4,
        )
        .unwrap();
        let expected = run("each", rows.clone(), &["x"], body, HashMap::new(), false, 1).unwrap();
        assert_eq!(result, expected, "{body}");
        if body == "$x / 2" {
            assert!(matches!(result[0], Value::Int(-1024)));
            assert!(matches!(result[1], Value::Float(-1023.5)));
        }
    }
    for body in ["$x / -1", "$x % 0", "$x - 1", "$x * 2"] {
        assert!(
            run(
                "par-each",
                rows.clone(),
                &["x"],
                body,
                HashMap::new(),
                false,
                4
            )
            .is_err(),
            "{body}"
        );
    }
}

#[test]
fn streamed_integer_maps_keep_checked_arithmetic_and_failure_attribution() {
    for command in ["each", "par-each -t 4"] {
        let script = format!(
            r#"range 1..100000 | {command} {{|n| $n * 2}} | math sum
               range 1..3 | {command} {{|n| $n + 9223372036854775806}} | take 1 | to-ndjson
               range 1..3 | {command} {{|n| $n + 9223372036854775806}} | math sum
               echo "$?" "${{PIPESTATUS[*]}}""#
        );
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &script])
            .output()
            .unwrap();
        assert_eq!(
            out.stdout, b"10000100000\n9223372036854775807\n1 0 1 1\n",
            "{out:?}"
        );
        let err = String::from_utf8(out.stderr).unwrap();
        assert_eq!(err.matches("integer overflow").count(), 1, "{err}");
    }
}

#[test]
fn streamed_chains_stop_at_the_first_checked_error_and_respect_take() {
    for command in ["each", "par-each -t 4"] {
        let script = format!(
            r#"range 1..10000 | {command} {{|n| $n * 2 + 1}} | math sum
               range 1..4 | {command} {{|n| $n * 48271 % 2147483647}} | math sum
               range 1..2 | {command} {{|n| $n + 9223372036854775806 - 1}} | take 1 | to-ndjson
               range 1..2 | {command} {{|n| $n + 9223372036854775806 - 1}} | math sum
               echo "$?" "${{PIPESTATUS[*]}}""#
        );
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &script])
            .output()
            .unwrap();
        assert_eq!(
            out.stdout, b"100020000\n482710\n9223372036854775806\n1 0 1 1\n",
            "{out:?}"
        );
        let err = String::from_utf8(out.stderr).unwrap();
        assert_eq!(err.matches("integer overflow").count(), 1, "{err}");
    }
}

#[test]
fn repeated_input_maps_use_the_original_row_and_report_late_errors() {
    for command in ["each", "par-each -t 4"] {
        let script = format!(
            r#"range 1..30000 | {command} {{|n| $n * 2 + $n}} | math sum
               range 1..5000 | {command} {{|n| $n / 2 * $n}} | math sum
               range -3000..1 | {command} {{|n| $n / $n}} | math sum
               echo "$?" "${{PIPESTATUS[*]}}""#
        );
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &script])
            .output()
            .unwrap();
        assert_eq!(out.stdout, b"1350045000\n20839583750\n1 0 1 1\n", "{out:?}");
        let err = String::from_utf8(out.stderr).unwrap();
        assert_eq!(err.matches("division by zero").count(), 1, "{err}");
    }
}
