//! Exercise changing record layouts and a late change in sort direction.
use serde_json::{json, Value};
use std::process::Command;

fn query(input: &str, stages: &str) -> Value {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("rows.json"), input).unwrap();
    let command = format!("from-json --stream rows.json | {stages} | to-json");
    let out = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("JSH_SESSION_ID")
        .args(["--norc", "-c", &command])
        .output()
        .unwrap();
    assert!(out.status.success(), "{command}: {out:?}");
    assert!(out.stderr.is_empty(), "{command}: {out:?}");
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn summary_checks_key_and_metric_names_on_every_row() {
    let input = r#"[
        {"key":"x","n":"9007199254740993","other":-7},
        {"n":-9007199254740992,"key":"x"},
        {"other":"y","n":10,"key":"x"},
        {"n":2,"alias":"x","other":"x"},
        null,
        {"key":null,"n":4},
        {"other":9,"key":"y"},
        {"n":"12","key":"y"}
    ]"#;
    for op in ["summarize", "summarize --runs"] {
        let stages = format!("{op} --by key count sum n first n last n");
        assert_eq!(
            query(input, &stages),
            json!([
                {"key":"x", "count":3, "sum_n":11, "first_n":"9007199254740993", "last_n":10},
                {"key":null, "count":3, "sum_n":6, "first_n":2, "last_n":4},
                {"key":"y", "count":2, "sum_n":12, "first_n":null, "last_n":"12"}
            ])
        );
    }
}

#[test]
fn repeated_single_keys_keep_typed_identity_through_collisions_and_growth() {
    let mut keys = vec![
        json!("a-12345678"),
        json!("b-12345678"),
        json!(1),
        json!(257),
        json!(1.0),
        json!(true),
        json!("1"),
        Value::Null,
        json!([1]),
        json!({"id": 1}),
    ];
    let mut rows = Vec::new();
    for _ in 0..3 {
        rows.extend(keys.iter().map(|key| json!({"key": key})));
    }
    let first = keys.len();
    keys.extend((1000..1300).map(|key| json!(key)));
    rows.extend(keys.iter().map(|key| json!({"key": key})));
    rows.extend(keys.iter().rev().map(|key| json!({"key": key})));
    let expected = keys
        .iter()
        .enumerate()
        .map(|(i, key)| json!({"key": key, "count": if i < first { 5 } else { 2 }}))
        .collect::<Vec<_>>();
    assert_eq!(
        query(
            &serde_json::to_string(&rows).unwrap(),
            "summarize --by key count"
        ),
        Value::Array(expected),
    );
}

#[test]
fn ordered_window_keeps_a_late_candidate_and_breaks_ties_by_input_order() {
    for next in [0, 9, 11, 12, 13, 14] {
        let scores = (0..14).chain([next, 12, 15, 11]).collect::<Vec<_>>();
        let rows = scores
            .iter()
            .enumerate()
            .map(|(i, score)| json!({"id": i, "score": score}))
            .collect::<Vec<_>>();
        let input = serde_json::to_string(&rows).unwrap();
        let mut ids = (0..scores.len()).collect::<Vec<_>>();
        ids.sort_by_key(|&i| std::cmp::Reverse(scores[i]));
        assert_eq!(
            query(&input, "sort-by -r score | take 5 | get id"),
            json!(ids[..5]),
        );
        ids.sort_unstable_by_key(|&i| (scores[i], i));
        assert_eq!(
            query(&input, "sort-by score | last 5 | get id"),
            json!(ids[ids.len() - 5..]),
        );
    }
}

#[test]
fn ordered_window_rotates_at_end_of_stream_and_preserves_tail_ties() {
    let rows = (0..18)
        .map(|i| json!({"id":i, "score":i / 3}))
        .collect::<Vec<_>>();
    let input = serde_json::to_string(&rows).unwrap();
    assert_eq!(
        query(&input, "sort-by score | last 5 | get id"),
        json!([13, 14, 15, 16, 17]),
    );
    assert_eq!(
        query(&input, "sort-by -r id | take 5 | get id"),
        json!([17, 16, 15, 14, 13]),
    );
}

#[test]
fn scalar_sort_keeps_equal_mixed_values_stable_and_large_integers_exact() {
    let input = r#"[9007199254740993,"1",1,true,9007199254740992,-3,0]"#;
    assert_eq!(
        query(input, "sort"),
        json!([
            -3,
            0,
            "1",
            1,
            true,
            9007199254740992_i64,
            9007199254740993_i64
        ]),
    );
    assert_eq!(
        query(input, "sort -r"),
        json!([
            9007199254740993_i64,
            9007199254740992_i64,
            "1",
            1,
            true,
            0,
            -3
        ]),
    );
}
