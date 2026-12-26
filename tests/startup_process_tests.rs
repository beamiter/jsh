//! Shell startup must not start helper processes it does not need.
//!
//! Querying the terminal size used to go through `crossterm::terminal::size()`,
//! which falls back to running `tput cols` and `tput lines` through `PATH`
//! whenever there is no terminal to ask. Every `jsh -c`, script, and pipeline
//! therefore paid two process spawns and resolved a helper through mutable
//! shell state. These tests plant a `tput` that records being run.
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

fn plant_recording_helper(dir: &Path, name: &str, marker: &Path) {
    let script = format!("#!/bin/sh\necho ran >> '{}'\necho 80\n", marker.display());
    let path = dir.join(name);
    std::fs::write(&path, script).expect("write helper");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

fn run_without_terminal(path_dir: &Path, home: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(args)
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", path_dir.display()))
        .env("HOME", home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("spawn jsh")
}

#[test]
fn noninteractive_startup_does_not_run_tput() {
    let bin = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let marker = bin.path().join("tput-ran");
    plant_recording_helper(bin.path(), "tput", &marker);

    let out = run_without_terminal(bin.path(), home.path(), &["--norc", "-c", "echo ok"]);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "ok\n");
    assert!(out.status.success());
    assert!(
        !marker.exists(),
        "jsh ran a PATH-resolved tput during startup"
    );
}

#[test]
fn script_and_stdin_startup_do_not_run_tput() {
    let bin = tempfile::tempdir().expect("tempdir");
    let home = tempfile::tempdir().expect("tempdir");
    let marker = bin.path().join("tput-ran");
    plant_recording_helper(bin.path(), "tput", &marker);
    let script = home.path().join("s.sh");
    std::fs::write(&script, "echo from-script\n").expect("write script");

    let out = run_without_terminal(bin.path(), home.path(), &[script.to_str().unwrap()]);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "from-script\n");
    assert!(!marker.exists(), "script startup ran tput");
}

#[test]
fn columns_still_sets_the_width_without_a_terminal() {
    // COLUMNS remains the explicit override when no terminal can be queried.
    let home = tempfile::tempdir().expect("tempdir");
    let out = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", "echo '[{\"a\":1}]' | from-json | to-table"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home.path())
        .env("COLUMNS", "40")
        .stdin(Stdio::null())
        .output()
        .expect("spawn jsh");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains('a'));
}

#[test]
fn literal_queries_validate_every_stage_before_reading_a_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("-requests"),
        b"{\"code\":500,\"n\":2,\"n\":3}\r\n{\"code\":200,\"n\":4}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("batch.csv"), "code,n\n500,3\n200,4\n").unwrap();
    std::fs::write(dir.path().join("list.json"), "[{\"n\":3},{\"n\":4}]").unwrap();
    let run = |source: &str| {
        Command::new(env!("CARGO_BIN_EXE_jsh"))
            .current_dir(dir.path())
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .args(["--norc", "-euo", "pipefail", "-c", source])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    for (source, value) in [
        (
            "from-ndjson --strict -- -requests|where code -ge 500|math sum n",
            "3\n",
        ),
        (
            "#!/bin/jsh\n# header\nfrom-ndjson -- -requests\t| count;\n",
            "2\n",
        ),
        ("from-csv batch.csv | length", "2\n"),
        ("from-json --stream list.json | math sum n", "7\n"),
        ("from-ndjson -- -requests | math sum 'n'", "7\n"),
        ("from-ndjson -- -requests | math sum $(echo n)", "7\n"),
        (
            "from-ndjson -- -requests | math sum n; echo next",
            "7\nnext\n",
        ),
    ] {
        let result = run(source);
        assert_eq!(result, run(&format!(":; {source}")), "{source}");
        assert!(result.status.success(), "{source}: {result:?}");
        assert_eq!(result.stdout, value.as_bytes(), "{source}");
    }
    for source in [
        "from-ndjson missing | where x -gt | math sum n",
        "from-ndjson missing | math sum a b",
        "from-ndjson --bogus | count",
        "from-ndjson -- -requests | math sum $UNSET",
        "from-ndjson -- -requests | where code -ge 500 | math sum n |",
    ] {
        let result = run(source);
        assert!(!result.status.success(), "{source}: {result:?}");
        assert_eq!(result, run(&format!(":; {source}")), "{source}");
    }
    let out = run("from-ndjson -- -requests | math sum n >total");
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
    assert_eq!(std::fs::read(dir.path().join("total")).unwrap(), b"7\n");
}

#[test]
fn strict_scripts_with_quoted_query_parameters_preserve_expansion_and_errors() {
    let dir = tempfile::tempdir().unwrap();
    let file = "-data [1]* 三.jsonl";
    std::fs::write(
        dir.path().join(file),
        b"{\"ms\":4,\"s\":500}\n{\"ms\":3,\"s\":200}\n",
    )
    .unwrap();
    let run = |source: &str| {
        Command::new(env!("CARGO_BIN_EXE_jsh"))
            .current_dir(dir.path())
            .env_clear()
            .env("MIN", "400")
            .env("FIELD", "ms")
            .env("EMPTY", "")
            .args(["--norc", "-c", source, "worker", file, "s", "ms"])
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    let query = r#"from-ndjson --strict -- "$1" | where "$2" -ge "$MIN" | math sum "$FIELD""#;
    let good = format!("set -euo pipefail\n{query}");
    let result = run(&good);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"4\n");
    for text in [
        query,
        &good,
        r#"set -eu; from-ndjson "./$1" | math sum "$3""#,
        r#"set -e -u -o pipefail; from-ndjson -- "$1" | math sum "$4""#,
        r#"set -u; from-ndjson -- "$1" | where s -ge "$missing" | count"#,
        r#"set -u; from-ndjson "$EMPTY" | math sum "$FIELD""#,
        r#"set -u; from-ndjson -- "$1" | math sum "$@""#,
        r#"set -eu; from-ndjson -- "$1" | math sum "${NO_KEY:-ms}""#,
        r#"from-ndjson -- "$1" | math sum "$(echo ms)""#,
        r#"from-ndjson -- "$1" | math sum "$OPTIND""#,
        r#"from-ndjson -- "$1" | where s -gt "$#" | math sum "$3""#,
        r#"set -u; printf '%s\n' "$-""#,
        r#"set -eu; test -o nounset"#,
        r#"set -o pipefail; test -o pipefail"#,
        r#"set -eu; echo "$2:$1:$#""#,
        r#"set -e; false"#,
        r#"set -x; echo "$1""#,
        r#"set -- name; echo "$1""#,
        r#"set -u; false; echo ok"#,
    ] {
        assert_eq!(run(text), run(&format!(":; {text}")), "{text:?}");
    }
}
