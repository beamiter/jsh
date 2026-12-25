//! Exercise the same reduction through a file operand, seekable stdin and a pipe.
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn numeric_batches_keep_line_numbers_and_commit_only_complete_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows");
    let mut input = Vec::new();
    for i in 0..128 {
        writeln!(input, r#"{{"n":{i},"tag":"s{i}"}}"#).unwrap();
    }
    // End the first 64 KiB window between CR and LF.
    input.extend_from_slice(b"{\"n\":7,\"tag\":\"");
    input.resize(64 * 1024 - 3, b'x');
    input.extend_from_slice(b"\"}\r\n");
    for i in 0..4096 {
        writeln!(input, r#"{{"tag":"t{i}","n":{i}}}"#).unwrap();
    }
    // Blank lines count for diagnostics. An unterminated final line with
    // trailing junk must never contribute its otherwise valid number.
    input.extend_from_slice(b"\r\n{\"n\":1,\"n\":3}\n{\"n\":999}!");
    fs::write(&path, &input).unwrap();
    let sum = 127 * 128 / 2 + 7 + 4095 * 4096 / 2 + 3;

    for source in ["operand", "stdin", "pipe"] {
        for (options, stage, expected) in [
            ("", "math sum n", format!("{sum}\n")),
            ("", "count", "4226\n".to_owned()),
            ("--strict", "math sum n", String::new()),
        ] {
            let arg = if source == "operand" { "rows" } else { "" };
            let script = format!("from-ndjson {options} {arg} | {stage}");
            let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
                .args(["--norc", "-c", &script])
                .current_dir(dir.path())
                .env("HOME", dir.path())
                .env_remove("JSH_SESSION_ID")
                .stdin(match source {
                    "operand" => Stdio::null(),
                    "stdin" => Stdio::from(fs::File::open(&path).unwrap()),
                    _ => Stdio::piped(),
                })
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            if let Some(mut pipe) = child.stdin.take() {
                for chunk in input.chunks(997) {
                    pipe.write_all(chunk).unwrap();
                }
            }
            let output = child.wait_with_output().unwrap();
            let err = String::from_utf8(output.stderr).unwrap();
            assert_eq!(
                output.stdout,
                expected.as_bytes(),
                "{source} {script}: {err}"
            );
            if options.is_empty() {
                assert!(output.status.success() && err.is_empty(), "{source}: {err}");
            } else {
                assert_eq!(output.status.code(), Some(1));
                assert!(err.contains("line 4228, column 10:"), "{source}: {err}");
            }
        }
    }
}

#[test]
fn filtered_integer_runs_preserve_matches_and_diagnostics_across_refills() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rows");
    let matching = "{\"status\":200,\"ms\":99,\"status\":503,\"ms\":12}\r\n";
    let rejected = "{\"status\":503,\"ms\":12,\"status\":200,\"ms\":99}\r\n";
    let mut rows = format!("{matching}{rejected}").repeat(1024);
    let end_of_run = rows.len();
    rows.push_str("{\"status\":501,\"ms\":0.25}\n{\"status\":502,\"ms\":null}\n");
    rows.push_str(&matching.repeat(32));
    let run = |stage: &str| {
        let script = format!("from-ndjson --strict rows | where status -ge 500 | {stage}");
        Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &script])
            .current_dir(dir.path())
            .env("HOME", dir.path())
            .env_remove("JSH_SESSION_ID")
            .output()
            .unwrap()
    };
    fs::write(&path, &rows).unwrap();
    for (stage, expected) in [
        ("math sum ms", "12672.25\n"),
        ("math sum status", "532171\n"),
        ("count", "1058\n"),
    ] {
        let output = run(stage);
        assert!(output.status.success(), "{stage}: {output:?}");
        assert!(output.stderr.is_empty(), "{stage}: {output:?}");
        assert_eq!(output.stdout, expected.as_bytes(), "{stage}");
    }

    // Even a rejected row must pass full validation. Keep a long valid
    // suffix so the malformed number falls within a learned window.
    rows.insert_str(end_of_run, &rejected.replace("99", "09"));
    fs::write(path, rows).unwrap();
    let output = run("math sum ms");
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let err = String::from_utf8(output.stderr).unwrap();
    assert!(err.contains("line 2049,"), "{err}");
}
