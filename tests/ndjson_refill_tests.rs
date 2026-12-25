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
