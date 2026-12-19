//! Projected summaries must match full row decoding, including group order.
use std::process::Command;

fn summarize(input: &str, stream: bool, plan: &str) -> (String, String) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("rows.json"), input).unwrap();
    let source = if stream {
        "from-json --stream"
    } else {
        "from-json"
    };
    let script = format!(
        r#"{source} rows.json | summarize {plan} | to-ndjson; echo status "$?" "${{PIPESTATUS[*]}}""#
    );
    let out = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env_remove("JSH_SESSION_ID")
        .args(["--norc", "-c", &script])
        .output()
        .unwrap();
    assert!(out.status.success(), "{script}: {out:?}");
    (
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[test]
fn duplicate_columns_replace_samples_before_any_measure_is_updated() {
    let input = r#"[{"k":"x","n":1,"\u006e":"9007199254740993","k":"y"},
        {"k":"x","n":2,"n":null},{"k":"y","n":true},{"k":false,"n":"3"},
        {"k":"x","n":{}},{"k":"y"}]"#;
    let (out, err) = summarize(input, false, "--by k count sum n min n max n");
    assert!(err.is_empty(), "{err}");
    assert_eq!(
        out,
        concat!(
            "{\"k\":\"y\",\"count\":3,\"sum_n\":9007199254740994,\"min_n\":1,\"max_n\":9007199254740993}\n",
            "{\"k\":\"x\",\"count\":2,\"sum_n\":null,\"min_n\":null,\"max_n\":null}\n",
            "{\"k\":false,\"count\":1,\"sum_n\":3,\"min_n\":3,\"max_n\":3}\n",
            "status 0 0 0 0\n"
        )
    );
}

#[test]
fn projected_fields_keep_typed_keys_and_raw_first_and_last_values() {
    let rows = r#"[{"k":"01","b":1,"n":"09","a":true,"x":[7],"y":{"nested":1}},
        {"k":"01","b":1,"n":[1],"a":2,"x":null,"y":"5"},
        {"k":"01","b":2,"n":0,"a":3.5,"x":"λ","y":"02"},
        {"k":1},{"k":true},{"k":"1"},{"k":1.0},{"k":-0.0},{"k":0.0},
        {"k":{"a":0,"b":2}},{"k":{"b":2,"a":0}},{"k":{"a":0,"b":2}},
        {"k":[1,"2"]},null,{},false,9,1.5,18446744073709551615,"s",["a"]]"#;
    for input in [rows, "[]"] {
        for plan in [
            "--by k --by b count sum n first n last n sum a first x last y",
            "--by k sum k avg k median n product a count",
            "--by k first n last n sum n",
            "count",
            "avg n min a max y",
        ] {
            let projected = summarize(input, false, plan);
            assert_eq!(projected, summarize(input, true, plan), "{plan}");
            assert!(projected.1.is_empty(), "{plan}: {projected:?}");
            assert!(
                projected.0.ends_with("status 0 0 0 0\n"),
                "{plan}: {projected:?}"
            );
        }
    }
}

#[test]
fn invalid_hidden_values_win_over_tentative_summary_errors() {
    let plan = "--by k count sum n";
    for (bad, message) in [
        ("1e999", "number out of range"),
        (r#""\uD800""#, "hex escape"),
        ("[1,]", "trailing comma"),
    ] {
        let input =
            format!(r#"[{{"n":9223372036854775807}},{{"n":1,"unused":{{"field":{bad}}}}}]"#);
        let (out, err) = summarize(&input, false, plan);
        assert_eq!(out, "status 1 1 1 1\n");
        assert!(err.contains(message), "{err}");
    }
    let (out, err) = summarize(r#"[{"n":9223372036854775807},{"n":1}]"#, false, plan);
    assert_eq!(out, "status 1 0 1 1\n");
    assert!(err.contains("outside the i64 range"), "{err}");
    let (out, err) = summarize("[{\"n\":99}]\n{\"n\":2}", false, plan);
    assert_eq!(
        out, "{\"k\":null,\"count\":2,\"sum_n\":2}\nstatus 0 0 0 0\n",
        "{err}"
    );
}
