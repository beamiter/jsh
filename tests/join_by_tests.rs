//! Typed file lookups should behave the same on both execution paths.
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn run(dir: &Path, command: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", command])
        .env("HOME", dir)
        .env_remove("JSH_SESSION_ID")
        .current_dir(dir)
        .output()
        .unwrap()
}

fn rows(dir: &Path, command: &str) -> Value {
    let out = run(dir, &format!("{command} | to-json"));
    assert!(
        out.status.success() && out.stderr.is_empty(),
        "{command}: {out:?}"
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn duplicate_keys_expand_in_file_order_and_membership_preserves_left_rows() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(
        dir.join("owners list.csv"),
        "service,team\na,red\nb,blue\na,green\n",
    )
    .unwrap();
    fs::write(
        dir.join("events.json"),
        r#"[{"id":"b"},{"id":"a"},{"id":"c"},{"id":"a"},{}]"#,
    )
    .unwrap();
    let base = "from-json --stream events.json | join-by id 'owners list.csv' --right-key service";
    assert_eq!(
        rows(dir, base),
        json!([
            {"id":"b","team":"blue"},{"id":"a","team":"red"},{"id":"a","team":"green"},
            {"id":"a","team":"red"},{"id":"a","team":"green"}
        ])
    );
    assert_eq!(
        rows(dir, &format!("{base} --semi")),
        json!([{"id":"b"},{"id":"a"},{"id":"a"}])
    );
    assert_eq!(rows(dir, &format!("{base} --anti")), json!([{"id":"c"},{}]));
    assert_eq!(
        rows(
            dir,
            &format!("{base} --left --prefix owner_ | skip 2 | take 2")
        ),
        json!([{"id":"a","owner_team":"green"},{"id":"c"}])
    );
    assert_eq!(rows(dir,"/bin/cat events.json | from-json | join-by id 'owners list.csv' --right-key service --anti"),
        json!([{"id":"c"},{}]));
}

#[test]
fn typed_keys_do_not_alias_across_types_or_match_nulls() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(
        dir.join("lookup.json"),
        r#"[
        {"k":1,"v":"number"},{"k":true,"v":"bool"},{"k":null,"v":"null"},
        {"k":"1","v":"str"},{"k":1.0,"v":"float"},{"k":[1,2],"v":"list"}
    ]"#,
    )
    .unwrap();
    fs::write(
        dir.join("input.json"),
        r#"[{"k":"1"},{"k":1.0},{"k":null},{"k":1},{"k":true},{"k":[1,2]}]"#,
    )
    .unwrap();
    let result = rows(dir, "open input.json | join-by k lookup.json --left");
    assert_eq!(
        result,
        json!([
            {"k":"1","v":"str"},{"k":1.0,"v":"float"},{"k":null},{"k":1,"v":"number"},
            {"k":true,"v":"bool"},{"k":[1,2],"v":"list"}
        ])
    );
}

#[test]
fn validates_lookup_before_scanning_left_and_checks_only_requested_left_rows() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("source"), "{\"k\":1}\nbad\n").unwrap();
    fs::write(dir.join("index.jsonl"), "{\"k\":1,\"v\":2}\n").unwrap();
    let base = "from-ndjson --strict source | join-by k index.jsonl";
    assert_eq!(
        rows(dir, &format!("{base} | take 1")),
        json!([{"k":1,"v":2}])
    );
    let status = r#"echo "${PIPESTATUS[@]}""#;
    let out = run(dir, &format!("{base} | count; {status}"));
    assert_eq!(out.stdout, b"1 1 1\n");
    fs::write(dir.join("index.jsonl"), "{\"k\":1}\nbad\n").unwrap();
    let out = run(dir, &format!("{base} | take 1; {status}"));
    assert_eq!(out.stdout, b"0 1 1\n");
    assert!(String::from_utf8(out.stderr).unwrap().contains("line 2"));
}

#[test]
fn rejects_bad_options_and_never_overwrites_a_column_or_commits_partial_output() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::write(dir.join("lookup.csv"), "k,name\n1,x\n2,y\n").unwrap();
    fs::write(
        dir.join("data.json"),
        r#"[{"k":1},{"k":2,"name":"original"}]"#,
    )
    .unwrap();
    fs::write(dir.join("out.json"), "intact").unwrap();
    let base = "open data.json | join-by k lookup.csv";
    let out = run(dir, &format!("{base} | save out.json"));
    assert!(!out.status.success());
    assert!(String::from_utf8(out.stderr).unwrap().contains("--prefix"));
    assert_eq!(fs::read(dir.join("out.json")).unwrap(), b"intact");
    assert_eq!(
        rows(dir, &format!("{base} --prefix r_")),
        json!([
            {"k":1,"r_name":"x"},{"k":2,"name":"original","r_name":"y"}
        ])
    );
    for option in [
        "--left --semi",
        "--right-key",
        "--prefix",
        "--right-key foo --right-key bar",
        "--unknown",
        "--prefix a --anti",
    ] {
        let out = run(dir, &format!("{base} {option} | count"));
        assert_eq!(out.status.code(), Some(2), "{option}: {out:?}");
        assert!(out.stdout.is_empty());
    }
    for command in [
        "range 1..2 | join-by k lookup.csv",
        "open data.json | join-by k lookup.csv --right-key absent",
        "open data.json | join-by k missing.json",
        "open data.json | join-by k /dev/null",
    ] {
        let out = run(dir, &format!("{command} | count"));
        assert!(
            !out.status.success() && out.stdout.is_empty() && !out.stderr.is_empty(),
            "{command}: {out:?}"
        );
    }
}
