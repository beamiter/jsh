//! Value transport across forked pipeline stages and byte-oriented commands.

use serde_json::{json, Value};
use std::io::Write;
use std::process::{Command, Output, Stdio};

fn run(script: &str, stdin: &[u8]) -> Output {
    let home = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .current_dir(home.path())
        .env("HOME", home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jsh");
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().expect("wait for jsh")
}

fn success(script: &str, stdin: &[u8]) -> Vec<u8> {
    let output = run(script, stdin);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{script:?}: {stderr}");
    assert!(stderr.is_empty(), "{script:?}: {stderr}");
    output.stdout
}

// Raw producers may finish or receive SIGPIPE when no input row is demanded.
// Record the original pipefail result before the recorder overwrites it.
fn empty_raw_prefix(script: &str, stage_count: usize) {
    const MARKER: &str = "\n__JSH_ZERO_DEMAND_STATUS__";
    let captured =
        format!("{script}; printf '\\n__JSH_ZERO_DEMAND_STATUS__%s' \"$?\" \"${{PIPESTATUS[@]}}\"");
    let output = run(&captured, b"");
    assert!(
        output.status.success(),
        "status recorder failed: {script:?}"
    );
    assert!(output.stderr.is_empty(), "{script:?}: {:?}", output.stderr);
    let text = String::from_utf8(output.stdout).expect("empty JSON and numeric status record");
    let mut pieces = text.split(MARKER);
    let json = pieces.next().unwrap().as_bytes().to_vec();
    assert_eq!(json, b"[]\n", "{script:?}");
    let statuses = pieces
        .map(|code| code.parse::<i32>().expect("numeric pipeline status"))
        .collect::<Vec<_>>();
    assert_eq!(statuses.len(), stage_count + 1, "{script:?}");
    let aggregate = statuses[0];
    let stages = &statuses[1..];
    let sigpipe = 128 + nix::sys::signal::Signal::SIGPIPE as i32;
    assert!(
        stages[0] == 0 || stages[0] == sigpipe,
        "{script:?}: {stages:?}"
    );
    assert!(
        stages[1..].iter().all(|&code| code == 0),
        "{script:?}: {stages:?}"
    );
    assert_eq!(
        aggregate, stages[0],
        "pipefail must retain the producer status: {script:?}"
    );
}

#[test]
fn field_predicates_work_in_value_and_mixed_pipelines() {
    let rows = b"{\"n\":-3}\n{\"n\":-2}\n{\"n\":1}\n";
    for script in [
        "from-ndjson | where n == -2 | to-json",
        "cat | from-ndjson | where n == -2 | to-json",
        "from-ndjson | each {|r| where n == -2} | flatten | to-json",
        "let pred = {|r| $r.n == -2}; from-ndjson | where pred == ignored | to-json",
    ] {
        let result = success(script, rows);
        assert_eq!(
            serde_json::from_slice::<Value>(&result).unwrap(),
            json!([{"n": -2}]),
            "{script}"
        );
    }

    for operator in ["'>='", "-ge"] {
        let script = format!("from-ndjson | where n {operator} -2 | to-json");
        let result = success(&script, rows);
        assert_eq!(
            serde_json::from_slice::<Value>(&result).unwrap(),
            json!([{"n": -2}, {"n": 1}])
        );
    }

    let result = run("from-ndjson | where n -ge | to-json", rows);
    assert_eq!(result.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&result.stderr)
        .contains("expected a predicate or <field> <op> <value>"));
}

#[test]
fn unique_accepts_a_field_in_value_and_mixed_pipelines() {
    let rows = b"{}\n{\"key\":null}\n{\"key\":1,\"id\":1}\n{\"key\":1,\"id\":2}\n{}\n";
    for script in [
        "from-ndjson | unique key | to-json",
        "cat | from-ndjson | unique key | to-json",
    ] {
        let result = success(script, rows);
        assert_eq!(
            serde_json::from_slice::<Value>(&result).unwrap(),
            json!([{}, {"key": null}, {"key": 1, "id": 1}]),
            "{script}"
        );
    }
}

#[test]
fn sort_by_breaks_ties_by_each_field_and_preserves_equal_rows() {
    let rows = br#"[
        {"id":"later group","group":2,"n":0},
        {"id":"text","group":1,"n":"!"},
        {"id":"large","group":1,"n":9007199254740993},
        {"id":"null","group":1,"n":null},
        {"id":"missing","group":1},
        {"id":"nan","group":1,"n":"NaN"},
        {"id":"first tie","group":1,"n":9007199254740992.0,"tie":1},
        {"id":"second tie","group":1,"n":"9007199254740992","tie":1},
        {"id":"smaller tie-breaker","group":1,"n":9007199254740992,"tie":0}
    ]"#;
    let ascending = json!([
        "missing",
        "null",
        "smaller tie-breaker",
        "first tie",
        "second tie",
        "large",
        "nan",
        "text",
        "later group"
    ]);
    let descending = json!([
        "later group",
        "text",
        "nan",
        "large",
        "first tie",
        "second tie",
        "smaller tie-breaker",
        "null",
        "missing"
    ]);
    for prefix in ["", "cat | "] {
        for (args, expected) in [
            ("group n tie", &ascending),
            ("-r group n tie", &descending),
            ("group n tie --reverse", &descending),
        ] {
            let script = format!("{prefix}from-json | sort-by {args} | get id | to-json");
            let result = success(&script, rows);
            assert_eq!(
                &serde_json::from_slice::<Value>(&result).unwrap(),
                expected,
                "{script}"
            );
        }
    }
}

#[test]
fn sort_by_treats_arguments_after_double_dash_as_field_names() {
    let rows = br#"[{"id":"one","-r":1,"--":2},{"id":"two","-r":2,"--":1}]"#;
    for (args, expected) in [
        ("-- -r", json!(["one", "two"])),
        ("-r -- -r", json!(["two", "one"])),
        ("-- --", json!(["two", "one"])),
    ] {
        let script = format!("from-json | sort-by {args} | get id | to-json");
        let result = success(&script, rows);
        assert_eq!(
            serde_json::from_slice::<Value>(&result).unwrap(),
            expected,
            "{script}"
        );
    }

    let output = run("from-json | sort-by -r | to-json", rows);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Usage: sort-by"));
}

#[test]
fn prefix_demand_crosses_pure_filters_and_maps() {
    for (script, input, expected) in [
        (
            "cat | from-ndjson --strict | where {|n| $n > 0} | each {|n| $n * 3} | take 1 | to-json",
            "0\n2\ninvalid\n",
            json!([6]),
        ),
        (
            "cat | from-ndjson --strict | where status == ok | first | to-json",
            "{\"status\":\"skip\"}\n{\"status\":\"ok\"}\ninvalid\n",
            json!([{"status":"ok"}]),
        ),
        (
            "let min = 2; cat | from-ndjson --strict | each {|n| if $n > $min { $n } else { null }} | take 1 | to-json",
            "1\n3\ninvalid\n",
            json!([3]),
        ),
        (
            "cat | from-ndjson --strict | each -k {|n| null} | take 1 | to-json",
            "1\ninvalid\n",
            json!([null]),
        ),
        (
            "cat | from-ndjson --strict | where {|n| $n > 0} | take 0 | to-json",
            "invalid\n",
            json!([]),
        ),
        (
            "let predicate = {|r| $r.flag }; cat | from-ndjson | where predicate == fake | take 1 | to-json",
            "{\"flag\":true}\n{\"flag\":false}\n",
            json!([{"flag":true}]),
        ),
    ] {
        let result = success(script, input.as_bytes());
        assert_eq!(serde_json::from_slice::<Value>(&result).unwrap(), expected, "{script}");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn prefix_demand_crosses_reopened_standard_input() {
    for script in [
        "range 1..1200000 | take 2 </dev/stdin | to-json",
        "set +m; shopt -s lastpipe; range 1..1200000 | take 2 3<&0 </dev/null </proc/self/fd/3",
    ] {
        let output = success(script, b"");
        assert_eq!(
            serde_json::from_slice::<Value>(&output).unwrap(),
            json!([1, 2])
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn a_computed_pipe_reopen_can_take_a_prefix_past_the_wire_item_limit() {
    let output = success(
        r#"
        set -o pipefail
        range 1..1200000 |
            take 2 <"$(printf '%s\n' expanded >> expansions; printf /dev/stdin)" |
            to-json || exit "$?"
        cat expansions
        "#,
        b"",
    );
    assert_eq!(output, b"[\n  1,\n  2\n]\nexpanded\n");
}

#[test]
fn a_computed_count_can_take_a_prefix_past_the_wire_item_limit() {
    let output = success(
        r#"set -o pipefail; range 1..1200000 | builtin take "$(printf 3)" | to-json"#,
        b"",
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output).unwrap(),
        json!([1, 2, 3])
    );
}

#[test]
fn a_computed_redirect_to_another_file_preserves_upstream_failures() {
    let script = r#"
        set -o pipefail
        printf '%s\n' 80 81 > alternate.ndjson
        printf '%s\n' 1 invalid | from-ndjson --strict |
            take 1 <"$(printf alternate.ndjson)" | to-json
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
    "#;
    let output = run(script, b"");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"[\n  80\n]\n1:0 1 0 0\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("from-ndjson: line 2"), "{stderr}");
}

#[test]
#[cfg(target_os = "linux")]
fn a_computed_pipe_reopen_can_drain_all_rows_before_taking_a_prefix() {
    use nix::sys::signal::{killpg, Signal};
    use nix::unistd::Pid;
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};

    let home = tempfile::tempdir().unwrap();
    let script = r#"
        set +m
        shopt -s lastpipe
        set -o pipefail
        range 1..4 | take 2 <"$(cat > drained; printf /dev/stdin)" | to-json
    "#;
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .current_dir(home.path())
        .env("HOME", home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = killpg(Pid::from_raw(child.id() as i32), Signal::SIGKILL);
            let _ = child.wait();
            panic!("the redirect expansion could not drain the original pipe");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"[]\n");
    let drained = std::fs::read(home.path().join("drained")).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&drained).unwrap(),
        json!([1, 2, 3, 4])
    );
}

#[test]
fn prefix_demand_crosses_builtin_wrappers_and_preserved_descriptors() {
    let output = success(
        r#"
        set -o pipefail
        printf '%s\n' 0 2 invalid > records.ndjson
        builtin from-ndjson --strict < records.ndjson |
            command -- where {|n| $n > 0} |
            builtin each {|n| $n * 3} |
            command -- take 1 3<&0 </dev/null 0<&3 > result.json
        cat result.json
        "#,
        b"",
    );
    assert_eq!(serde_json::from_slice::<Value>(&output).unwrap(), json!(6));

    let output = success(
        "cat | from-ndjson --strict | builtin where status == ok | command -- each '--keep-empty' {|r| null} | first | to-json",
        b"{\"status\":\"skip\"}\n{\"status\":\"ok\"}\ninvalid\n",
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output).unwrap(),
        json!([null])
    );
}

#[test]
fn ndjson_reads_only_the_requested_prefix_from_files() {
    let home = tempfile::tempdir().unwrap();
    // The requested rows fit even though draining the file exceeds the byte cap.
    let path = home.path().join("records.ndjson");
    let mut file = std::fs::File::create(&path).unwrap();
    file.write_all(b"0\n2\nnext row\n").unwrap();
    file.set_len(64 * 1024 * 1024 + 1).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args([
            "--norc",
            "-c",
            "from-ndjson --strict < records.ndjson | where {|n| $n > 0} | take 1 | to-json",
        ])
        .current_dir(home.path())
        .env("HOME", home.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([2])
    );

    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args([
            "--norc",
            "-c",
            r#"from-ndjson --strict | where {|n| $n > 0} | take 1 | to-json
            IFS= read -r rest
            printf '<%s>\n' "$rest""#,
        ])
        .current_dir(home.path())
        .env("HOME", home.path())
        .stdin(std::fs::File::open(path).unwrap())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(output.stdout, b"[\n  2\n]\n<next row>\n");
}

#[test]
fn prefix_demand_reports_the_first_consumed_failure_at_its_stage() {
    let script = r#"
        cat | from-ndjson --strict | each {|n| $n / 0} | take 2 | to-json
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
    "#;
    let result = run(script, b"1\ninvalid\n");
    let err = String::from_utf8_lossy(&result.stderr);
    assert!(err.contains("division by zero"), "{err}");
    assert!(!err.contains("from-ndjson"), "{err}");
    assert_eq!(result.stdout, b"1:0 0 1 1 1\n");

    let script = r#"
        cat | from-ndjson --strict | where {|n| $n > 0} | take 1 | to-json
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
    "#;
    let result = run(script, b"0\ninvalid\n1\n");
    assert!(String::from_utf8_lossy(&result.stderr).contains("from-ndjson: line 2"));
    assert_eq!(result.stdout, b"1:0 1 1 1 1\n");
}

#[test]
fn a_command_closure_can_observe_every_row_in_a_mixed_pipeline() {
    let output = success(
        r#"cat | from-ndjson --strict | where {|x| printf '%s' "$x" >> seen; : } | take 1 | to-json
        cat seen"#,
        b"1\n2\n3\n",
    );
    assert_eq!(output, b"[\n  1\n]\n123");
}

#[test]
fn prefix_consumers_stop_mixed_ndjson_input_early() {
    let output = success(
        "command yes 1 | from-ndjson --strict | first 2 | to-json",
        b"",
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output).unwrap(),
        json!([1, 1])
    );

    for script in [
        "cat | from-ndjson --strict | take 2 | to-json",
        "set +m; shopt -s lastpipe; cat | from-ndjson --strict | take 2",
        "rows=2; cat | builtin from-ndjson --strict | command -- take \"$rows\" | to-json",
        "alias sample='builtin first 2'; cat | from-ndjson --strict | sample | to-json",
    ] {
        let output = success(script, b"1\n1\ninvalid\n");
        assert_eq!(
            serde_json::from_slice::<Value>(&output).unwrap(),
            json!([1, 1])
        );
    }
    let output = success(
        "cat | from-ndjson --strict | take 0 | to-json",
        b"invalid\n",
    );
    assert_eq!(serde_json::from_slice::<Value>(&output).unwrap(), json!([]));

    let output = run(
        "cat | from-ndjson --strict | take 1 | to-json",
        b"invalid\n1\n",
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("from-ndjson: line 1"));

    let output = success("range 1..1200000 | take 2 | cat", b"");
    assert_eq!(
        serde_json::from_slice::<Value>(&output).unwrap(),
        json!([1, 2])
    );
}

#[test]
fn typed_ndjson_pulls_only_the_rows_demanded_downstream() {
    for (script, expected) in [
        (
            "range 1..3 | each {|n| 1 / ($n - 2)} | from-ndjson --strict | take 1 | to-json",
            json!([-1]),
        ),
        (
            "range 1..3 | each {|n| 1 / 0} | from-ndjson --strict | take 0 | to-json",
            json!([]),
        ),
    ] {
        let output = success(script, b"");
        assert_eq!(serde_json::from_slice::<Value>(&output).unwrap(), expected);
    }

    let output = run(
        "range 1..3 | each {|n| 1 / ($n - 2)} | from-ndjson --strict | take 2 | to-json",
        b"",
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("division by zero"));
}

#[test]
fn typed_ndjson_preserves_line_separators_across_values() {
    let rows = b"\"1\\n2\\n\"\n\"\"\n\"3\\r\\n\"\n\"not-json\"\n\"4\"\n";
    let output = success("from-ndjson --strict | from-ndjson | to-json", rows);
    assert_eq!(
        serde_json::from_slice::<Value>(&output).unwrap(),
        json!([1, 2, 3, 4])
    );

    let output = success(
        "from-ndjson --strict | from-ndjson --strict | take 3 | to-json",
        rows,
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output).unwrap(),
        json!([1, 2, 3])
    );

    let output = run(
        "from-ndjson --strict | from-ndjson --strict | to-json",
        rows,
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("from-ndjson: line 7,"));
}

#[test]
fn zip_consumes_only_values_that_have_a_partner_in_the_literal() {
    for (script, expected) in [
        (
            "range 1..3 | each {|n| 1 / ($n - 2)} | zip '[7]' | to-json",
            json!([[-1, 7]]),
        ),
        (
            "range 1..3 | each {|n| 1 / 0} | zip '[]' | to-json",
            json!([]),
        ),
        ("range 1..1 | zip '[7,8]' | to-json", json!([[1, 7]])),
    ] {
        let output = success(script, b"");
        assert_eq!(serde_json::from_slice::<Value>(&output).unwrap(), expected);
    }

    let output = run(
        "range 1..3 | each {|n| 1 / ($n - 2)} | zip '[7,8]' | to-json",
        b"",
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("division by zero"));
}

#[test]
fn forked_merge_limits_only_connected_table_inputs() {
    for suffix in [
        r#"builtin merge '[{"b":2}]'"#,
        r#"merge '[{"b":2},{}]' | first 1"#,
        r#"merge '[{},{}]' | merge '[{"b":2}]'"#,
    ] {
        let script = format!(
            r#"set -o pipefail; printf '{{"a":1}}\ninvalid\n' | from-ndjson --strict | {suffix} | to-json"#
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&success(&script, b"")).unwrap(),
            json!([{"a":1,"b":2}])
        );
    }
    empty_raw_prefix(
        r#"set -o pipefail; printf 'invalid\n' | from-ndjson --strict | builtin merge '[]' | to-json"#,
        4,
    );
    for literal in ["[{},{}]", "{}"] {
        let script = format!(
            r#"set -o pipefail; printf '{{}}\ninvalid\n' | from-ndjson --strict | merge '{literal}' | to-json"#
        );
        let result = run(&script, b"");
        assert_eq!(result.status.code(), Some(1));
        assert!(result.stdout.is_empty());
        assert!(String::from_utf8_lossy(&result.stderr).contains("from-ndjson: line 2"));
    }
}

#[test]
fn forked_zip_limits_producer_rows_for_a_known_literal() {
    {
        let (input, list, expected) = ("1\\ninvalid\\n", "[7]", json!([[1, 7]]));
        let script = format!(
            "set -o pipefail; printf '{input}' | from-ndjson --strict | builtin zip '{list}' | to-json"
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&success(&script, b"")).unwrap(),
            expected
        );
    }

    empty_raw_prefix(
        r#"set -o pipefail; printf 'invalid\n' | from-ndjson --strict | builtin zip '[]' | to-json"#,
        4,
    );

    let script = "set -o pipefail; printf '1\\ninvalid\\n' | from-ndjson --strict | builtin zip '[7,8]' | to-json";
    let result = run(script, b"");
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("from-ndjson: line 2"));
}

#[test]
fn forked_zip_passes_prefix_limits_through_connected_stages() {
    for (pipeline, expected) in [
        (
            r#"printf '1\ninvalid\n' | from-ndjson --strict | builtin zip '[7,8]' | take 1 | to-json"#,
            json!([[1, 7]]),
        ),
        (
            r#"printf '0\n2\ninvalid\n' | from-ndjson --strict | where {|n| $n > 0} | zip '[7,8]' | first 1 | to-json"#,
            json!([[2, 7]]),
        ),
        (
            r#"true | range 1..3 | each {|n| 10 / (2 - $n)} | zip '[7,8,9]' | take 1 | to-json"#,
            json!([[10, 7]]),
        ),
        (
            r#"shopt -s lastpipe; printf '1\ninvalid\n' | from-ndjson --strict | zip '[7,8]' | zip '[4,5]' | first 1 | to-json"#,
            json!([[[1, 7], 4]]),
        ),
    ] {
        let script = format!("set -o pipefail; {pipeline}");
        let output = success(&script, b"");
        assert_eq!(
            serde_json::from_slice::<Value>(&output).unwrap(),
            expected,
            "{pipeline}"
        );
    }

    empty_raw_prefix(
        r#"set -o pipefail; printf 'invalid\n' | from-ndjson --strict | zip '[7,8]' | take 0 | to-json"#,
        5,
    );

    for (pipeline, diagnostic) in [
        (
            r#"printf '1\ninvalid\n' | from-ndjson --strict | zip '[7,8]' | take 2 | to-json"#,
            "from-ndjson: line 2",
        ),
        (
            r#"true | range 1..3 | builtin zip '[1e999]' | take 0 | to-json"#,
            "zip: argument must be a JSON list",
        ),
    ] {
        let result = run(&format!("set -o pipefail; {pipeline}"), b"");
        assert_eq!(result.status.code(), Some(1), "{pipeline}");
        assert!(result.stdout.is_empty(), "{pipeline}");
        assert!(String::from_utf8_lossy(&result.stderr).contains(diagnostic));
    }
}

#[test]
fn forked_zip_keeps_all_pairs_when_its_standard_output_is_redirected() {
    let output = success(
        r#"
        set -o pipefail
        true | range 1..2 | zip '[7,8]' > pairs | take 1 | to-json || exit $?
        printf '|'
        cat pairs
        "#,
        b"",
    );
    let separator = output.iter().position(|&byte| byte == b'|').unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&output[..separator]).unwrap(),
        json!([])
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output[separator + 1..]).unwrap(),
        json!([[1, 7], [2, 8]])
    );
}

#[test]
fn forked_zip_limits_private_payload_for_a_computed_literal() {
    let output = success(
        r#"set -o pipefail
        range 1..1200000 | builtin zip "$(printf '[7,8]')" | to-json"#,
        b"",
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output).unwrap(),
        json!([[1, 7], [2, 8]])
    );
}

#[test]
fn forked_zip_keeps_public_bytes_for_an_explicit_external_command() {
    let output = success(
        r#"set -o pipefail
        printf '%s\n' '#!/bin/sh' 'cat' > zip
        chmod +x zip
        PATH="$PWD:$PATH"
        range 1..3 | command zip '[7]' | cat"#,
        b"",
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output).unwrap(),
        json!([1, 2, 3])
    );
}

#[test]
fn zip_preserves_single_pair_output_and_decodes_byte_input() {
    assert_eq!(success("range 1..1 | zip '[7]'", b""), b"1\n7\n");
    assert_eq!(success("range 1..1 | zip '[7]' | cat", b""), b"[1, 7]\n");

    let output = run("printf malformed | zip '[]' | to-json", b"");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cannot parse pipeline input"));
}

#[test]
fn forked_range_preserves_public_output_at_range_boundaries() {
    for (bounds, expected) in [
        ("2..1", "[]\n"),
        ("-9223372036854775808..<-9223372036854775808", "[]\n"),
        (
            "-9223372036854775808..-9223372036854775808",
            "-9223372036854775808\n",
        ),
        ("1..3", "[\n  1,\n  2,\n  3\n]\n"),
        ("1..<3", "[\n  1,\n  2\n]\n"),
        (
            "9223372036854775806..9223372036854775807",
            "[\n  9223372036854775806,\n  9223372036854775807\n]\n",
        ),
    ] {
        let script = format!("set -o pipefail; range '{bounds}' | cat");
        assert_eq!(success(&script, b""), expected.as_bytes(), "{script}");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn a_forked_range_can_write_to_an_early_consumer_under_a_memory_limit() {
    let output = success(
        r#"
        set -o pipefail
        ulimit -v 131072 || exit 99
        range 1..5000000 | head -c 1
        printf '\n%s:%s\n' "$?" "${PIPESTATUS[*]}"
        "#,
        b"",
    );
    assert_eq!(output, b"[\n141:141 0\n");
}

#[test]
#[cfg(target_os = "linux")]
fn typed_take_drains_public_output_past_the_byte_limit_under_a_memory_limit() {
    // The range renders 64 MiB plus eleven bytes. The computed count keeps
    // the producer from trimming stdout before the receiver drains it.
    let output = success(
        r#"
        set -o pipefail
        ulimit -v 131072 || exit 99
        range 1..6201816 | builtin take "$(printf 2)" | to-json
        "#,
        b"",
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output).unwrap(),
        json!([1, 2])
    );
}

#[test]
#[cfg(target_os = "linux")]
fn typed_take_keeps_its_requested_rows_under_tight_address_space_limits() {
    for (limit, rows) in [(49152, 5000000), (65536, 1000000)] {
        let script = format!(
            r#"set -o pipefail
            ulimit -v {limit} || exit 99
            range 1..{rows} | builtin take "$(printf 2)" | to-json"#
        );
        let output = success(&script, b"");
        assert_eq!(
            serde_json::from_slice::<Value>(&output).unwrap(),
            json!([1, 2])
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn typed_consumers_use_replaced_public_bytes_even_when_the_length_matches() {
    let output = success(
        r#"
        set -o pipefail
        range 7..7 | builtin take "$(head -c 2 > consumed; printf '8\n' 2>/dev/stdin >&2; printf 1)" | to-json || exit $?
        cat consumed
        "#,
        b"",
    );
    let (json, consumed) = output.split_at(output.len() - 2);
    assert_eq!(consumed, b"7\n");
    assert_eq!(serde_json::from_slice::<Value>(json).unwrap(), json!([8]));
}

#[test]
#[cfg(target_os = "linux")]
fn memory_limited_consumers_reject_missing_or_unmatched_payloads() {
    for pipeline in [
        r#"range 1..5000000 | cat | builtin take "$(printf 2)" | to-json"#,
        r#"range 1..5000000 | builtin take "$(head -c 2 >/dev/null; printf 2)" | to-json"#,
    ] {
        let script = format!("set -o pipefail\nulimit -v 49152 || exit 99\n{pipeline}");
        let output = run(&script, b"");
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("value pipeline stdin: out of memory"),
            "{stderr}"
        );
    }
}

#[test]
fn prefix_limits_respect_redirects_and_shell_overrides() {
    let output = success(
        "take() { count; }; cat | from-ndjson --strict | take 1",
        b"1\n2\n3\n",
    );
    assert_eq!(output, b"3\n");

    let output = run(
        "set -o pipefail; cat | from-ndjson --strict | take 1 </dev/null",
        b"1\ninvalid\n",
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("from-ndjson: line 2"));

    let output = run(
        "set -o pipefail; dest='two words'; cat | from-ndjson --strict | take 1 > $dest",
        b"1\ninvalid\n",
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ambiguous redirect"), "{stderr}");
    assert!(stderr.contains("from-ndjson: line 2"), "{stderr}");

    let output = success(
        r#"from-ndjson | chunks "$(if IFS= read -r row; then printf 2; else printf 1; fi)" | take 1 | to-json"#,
        b"1\n2\n",
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output).unwrap(),
        json!([[1]])
    );
}

#[test]
fn mixed_json_pipeline_preserves_singleton_and_empty_values() {
    for (input, expected) in [
        (r#""true""#, json!(["true"])),
        ("null", json!([null])),
        (r#""""#, json!([""])),
        ("[]", json!([])),
        ("[[1,2]]", json!([[1, 2]])),
    ] {
        let output = success("cat | from-json | to-json", input.as_bytes());
        assert_eq!(serde_json::from_slice::<Value>(&output).unwrap(), expected);
    }
}

#[test]
fn mixed_toml_pipeline_preserves_nonfinite_floats() {
    let output = success(
        "set -o pipefail; cat | from-toml | to-toml | cat",
        b"positive = inf\nnegative = -inf\n[nested]\nnumbers = [nan, -0.0]\n",
    );
    let parsed: toml::Value = toml::from_str(std::str::from_utf8(&output).unwrap()).unwrap();
    assert_eq!(parsed["positive"].as_float(), Some(f64::INFINITY));
    assert_eq!(parsed["negative"].as_float(), Some(f64::NEG_INFINITY));
    let numbers = parsed["nested"]["numbers"].as_array().unwrap();
    assert!(numbers[0].as_float().unwrap().is_nan());
    assert!(numbers[1].as_float().unwrap().is_sign_negative());
}

#[test]
fn mixed_pipeline_preserves_binary_values() {
    let output = success("cat | decode base64 | encode hex", b"/wA=");
    assert_eq!(output, b"ff00\n");
}

#[test]
fn byte_input_that_looks_like_a_json_array_stays_text() {
    for (script, input, expected) in [
        ("cat | from-yaml | to-json", "[1,2]", json!([1, 2])),
        (
            "cat | from-json | to-json | from-yaml | to-json",
            "[]",
            json!([]),
        ),
    ] {
        let output = success(script, input.as_bytes());
        assert_eq!(serde_json::from_slice::<Value>(&output).unwrap(), expected);
    }
    assert_eq!(
        success("cat | save raw.bin && cat raw.bin", b"[1, 2]\n"),
        b"[1, 2]\n"
    );
}

#[test]
fn closed_lastpipe_stdout_reports_failure_and_restores_output() {
    let output = run(
        r#"
        set +m
        shopt -s lastpipe
        cat | from-json >&-
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        printf '%s\n' restored
        "#,
        br#""value""#,
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("from-json:"), "{stderr}");
    assert_eq!(output.stdout, b"1:0 1\nrestored\n");
}

#[test]
fn external_commands_and_final_stdout_keep_the_public_byte_format() {
    for (script, input, expected) in [
        ("cat | from-json", r#""true""#, "true\n"),
        ("cat | from-json | cat", r#""true""#, "true\n"),
        ("cat | from-json | cat", "null", "\n"),
        ("cat | from-json | cat", "[]", "[]\n"),
        (
            "cat | from-json | cat",
            r#"[[1,{"a":[true,null]},"bé"]]"#,
            "[1, {a: [true, ]}, bé]\n",
        ),
    ] {
        assert_eq!(success(script, input.as_bytes()), expected.as_bytes());
    }
}

#[test]
fn merged_diagnostics_remain_part_of_the_byte_stream() {
    let output = success(
        r#"
        set -o pipefail
        : | do {|x| printf '%s\n' notice >&2; : } 2>&1 | save merged.txt
        cat merged.txt
        "#,
        b"",
    );
    assert_eq!(output, b"notice\ntrue\n");
}

#[cfg(target_os = "linux")]
#[test]
fn byte_pipeline_can_reclaim_an_optional_file_descriptor() {
    let output = success(
        r#"
        ulimit -n 6 || exit 99
        command printf '%s\n' low-limit | command cat | command cat
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        "#,
        b"",
    );
    assert_eq!(output, b"low-limit\n0:0 0 0\n");

    let redirected = success(
        r#"
        exec 3>&2 4>&2 5>&2 6>&2
        ulimit -n 12 || exit 99
        set +m
        shopt -s lastpipe
        consumer=cat
        printf '%s\n' '"true"' | from-json | command "$consumer" > output.txt
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        cat output.txt
        "#,
        b"",
    );
    assert_eq!(redirected, b"0:0 0 0\ntrue\n");
}

#[test]
fn lastpipe_receives_native_values_and_retains_stage_statuses() {
    let output = success(
        r#"
        set +m
        shopt -s lastpipe
        serializer=to-json
        cat | from-json | builtin "$serializer"
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        "#,
        br#""true""#,
    );
    let output = std::str::from_utf8(&output).unwrap();
    let (data, status) = output.trim_end().rsplit_once('\n').unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(data).unwrap(),
        json!(["true"])
    );
    assert_eq!(status, "0:0 0 0");
}

#[test]
fn redirected_descriptors_use_the_actual_byte_source_and_destination() {
    let output = success(
        r#"
        printf '%s\n' '"replacement"' > input.json
        cat | from-json | to-json < input.json
        printf '%s\n' '"redirected"' | from-json > stdout.txt | to-json
        cat stdout.txt
        "#,
        br#""original""#,
    );
    assert_eq!(output, b"[\n  \"replacement\"\n]\n[]\nredirected\n");
}

#[test]
fn unavailable_payload_fails_a_value_consumer_without_changing_public_output() {
    let output = run(
        r#"
        ulimit -f 0 || exit 99
        printf '%s\n' '"true"' | from-json | to-json
        status=$? stages="${PIPESTATUS[*]}"
        printf '%s:%s\n' "$status" "$stages"
        consumer=cat
        printf '%s\n' '"true"' | from-json | "$consumer"
        printf '%s:%s\n' "$?" "${PIPESTATUS[*]}"
        exit "$status"
        "#,
        b"",
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("structured payload"), "{stderr}");
    assert_eq!(output.stdout, b"1:0 0 1\ntrue\n0:0 0 0\n");
}

#[test]
fn in_process_statuses_identify_the_origin_of_lazy_failures() {
    for (command, input, expected, message) in [
        ("range 1..3 | math sum | to-json", "", "0:0 0 0", ""),
        (
            "range 1..3 | each {|x| $x / (3 - $x)} | math sum | to-json",
            "",
            "1:0 1 1 1",
            "division by zero",
        ),
        (
            "from-ndjson --strict | get n | count | to-json",
            "{\"n\":1}\nbad\n",
            "1:1 1 1 1",
            "line 2",
        ),
        (
            "from-ndjson --strict | get n | to-ndjson",
            "{\"n\":1}\nbad\n",
            "1:1 1 1",
            "line 2",
        ),
        (
            "range 1..3 | wrap n | insert n 9 | to-json",
            "",
            "1:0 0 1 1",
            "already exists",
        ),
        (
            "range 1..3 | summarize --by | to-json",
            "",
            "2:0 2 2",
            "--by requires a field",
        ),
        (
            "range 1..3 | wrap n | get 1.missing | first | to-json",
            "",
            "1:0 0 1 1 1",
            "not found",
        ),
        (
            "from-ndjson --strict | par-each -t 2 {|n| 1 / $n} | math sum",
            "1\n2\nbad\n",
            "1:1 1 1",
            "line 3",
        ),
        (
            "from-ndjson --strict | par-each -t 2 {|n| 1 / $n} | math sum",
            "1\n0\nbad\n",
            "1:0 1 1",
            "division by zero",
        ),
        (
            "range 1..3 | wrap n | save nonexisting-dir/data.json",
            "",
            "1:0 0 1",
            "save:",
        ),
    ] {
        let script = format!(
            r#"{command}; printf 'status=%s:%s\n' "$?" "${{PIPESTATUS[*]}}"; range 1..1 | count; echo "${{PIPESTATUS[*]}}""#
        );
        let output = run(&script, input.as_bytes());
        let err = String::from_utf8_lossy(&output.stderr);
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{command}: {err}");
        assert!(
            text.ends_with(&format!("status={expected}\n1\n0 0\n")),
            "{command}: {text:?} {err}"
        );
        assert_eq!(
            err.lines().count(),
            usize::from(!message.is_empty()),
            "{command}: {err}"
        );
        assert!(err.contains(message), "{command}: {err}");
    }
}

#[test]
fn nounset_applies_to_typed_stage_arguments_but_not_to_closure_bindings() {
    for command in [
        r#"range 1..4 | take "$jsh_unbound" | to-json"#,
        r#"from-ndjson "$jsh_unbound" | count"#,
        r#"range 1..4 | sort | take "${jsh_unbound}" | to-json"#,
    ] {
        let output = run(
            &format!("unset jsh_unbound; set -u; {command}; echo wrong"),
            b"",
        );
        assert_eq!(output.status.code(), Some(127), "{command}: {output:?}");
        assert!(output.stdout.is_empty(), "{command}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("jsh_unbound: unbound variable"));
    }
    let script = r#"unset jsh_unbound; set -u; range 1..4 | each {|v| $v + 1} | take "${jsh_unbound:-2}" | math sum"#;
    assert_eq!(success(script, b""), b"5\n");

    // A redirect with an unresolved argument uses a forked pipeline.
    // Only the failing child exits, and its status reaches the parent.
    let output = run(
        r#"unset jsh_unbound; set -u; range 1..4 | sort | take "${jsh_unbound}" | to-json >result; echo "${PIPESTATUS[2]}""#,
        b"",
    );
    assert!(output.status.success());
    assert_eq!(output.stdout, b"127\n");
    assert!(String::from_utf8_lossy(&output.stderr).contains("jsh_unbound: unbound variable"));
}

#[test]
fn forked_first_row_projections_limit_connected_streams() {
    for (stage, expected) in [
        ("builtin columns", json!(["n", "x"])),
        ("command values", json!([2, true])),
        ("merge '[{},{}]' | columns", json!(["n", "x"])),
        ("zip '[1,2]' | values", json!([{"n":2,"x":true},1])),
    ] {
        let script = format!(
            r#"set -o pipefail; printf '{{"n":2,"x":true}}\ninvalid\n' | from-ndjson --strict | {stage} | to-json"#
        );
        let output = success(&script, b"");
        assert_eq!(serde_json::from_slice::<Value>(&output).unwrap(), expected);
    }
}
