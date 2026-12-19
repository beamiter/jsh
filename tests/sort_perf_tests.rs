//! Check the numeric column sort and the streaming heap against an independent,
//! stable ordering. The key column changes position from one row to the next.
use serde_json::{json, Value};
use std::process::Command;

fn sorted_ids(rows: &[Value], query: &str) -> Vec<usize> {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("input.json");
    std::fs::write(&file, serde_json::to_vec(rows).unwrap()).unwrap();
    let script = format!("from-json --stream input.json | {query} | get id | to-json");
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", &script])
        .current_dir(home.path())
        .env("HOME", home.path())
        .env_remove("JSH_SESSION_ID")
        .output()
        .unwrap();
    assert!(output.status.success(), "{query}: {output:?}");
    assert!(output.stderr.is_empty(), "{query}: {output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn numeric_keys_preserve_types_precision_and_input_order_at_both_ends() {
    let keys = [
        (0, json!("-inf")),
        (1, json!(-4)),
        (2, json!("-0.0")),
        (2, json!(false)),
        (3, json!(1.0)),
        (3, json!(true)),
        (3, json!("1")),
        (4, json!(1.25)),
        (5, json!(9_007_199_254_740_992_f64)),
        (6, json!("9007199254740993")),
        (6, json!(9_007_199_254_740_993_i64)),
        (7, json!("inf")),
        (8, json!("NaN")),
    ];
    let key = |id: usize| &keys[(id * 17) % keys.len()];
    for length in [63, 64, 65, 313] {
        let rows: Vec<_> = (0..length)
            .map(|id| {
                if id % 2 == 0 {
                    json!({"id":id,"score":key(id).1,"other":-1})
                } else {
                    json!({"score":key(id).1,"other":-1,"id":id})
                }
            })
            .collect();
        for (reverse, args) in [(false, "score"), (true, "-r score")] {
            let mut expected: Vec<_> = (0..length).collect();
            expected.sort_by_key(|&i| if reverse { -key(i).0 } else { key(i).0 });
            let query = format!("sort-by {args}");
            assert_eq!(sorted_ids(&rows, &query), expected);
            for (stage, slice) in [
                ("take 29", &expected[..29]),
                ("last 29", &expected[length - 29..]),
            ] {
                assert_eq!(sorted_ids(&rows, &format!("{query} | {stage}")), slice);
            }
        }
    }
}

#[test]
fn late_missing_and_text_fields_retain_the_generic_order() {
    let mut rows: Vec<_> = (0..128).map(|i| json!({"score":i, "id":i})).collect();
    rows.push(json!({"id":128, "other":5}));
    rows.push(json!({"other":42, "score":null, "id":129}));
    rows.push(json!({"score":"red", "id":130}));
    rows.push(json!({"id":131, "score":"blue"}));
    let mut expected = vec![128, 129];
    expected.extend(0..128);
    expected.extend([131, 130]);
    assert_eq!(sorted_ids(&rows, "sort-by score"), expected);
    assert_eq!(sorted_ids(&rows, "sort-by score | take 3"), [128, 129, 0]);
    assert_eq!(sorted_ids(&rows, "sort-by score | last 3"), [127, 131, 130]);
}
