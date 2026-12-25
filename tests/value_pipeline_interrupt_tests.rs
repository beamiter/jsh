//! In-process value pipelines must honor signals and leave stdin alone.
//!
//! A value pipeline runs inside the shell process, where the signal handlers
//! only latch a flag. Before these fixes `range 0..100000000 | count` ignored
//! Ctrl-C and SIGTERM until it finished, and a pipeline starting with `range`
//! read the shell's stdin to EOF first: it hung on an idle open stdin and
//! swallowed the input of an enclosing `while read` loop.
#[path = "support/signal.rs"]
mod signal;

use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn spawn_interruptible(script: &str, dir: &std::path::Path) -> Child {
    signal::spawn_ready(
        Command::new(env!("CARGO_BIN_EXE_jsh"))
            .current_dir(dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null()),
        script,
    )
}

/// Signal the child until it exits (a single early signal could land before
/// the pipeline starts), and return its exit code.
fn signal_until_exit(mut child: Child, signal: nix::sys::signal::Signal) -> Option<i32> {
    let pid = nix::unistd::Pid::from_raw(child.id() as i32);
    let deadline = Instant::now() + Duration::from_secs(20);
    // Let the pipeline get going so the signal interrupts real work.
    std::thread::sleep(Duration::from_millis(150));
    loop {
        if let Some(status) = child.try_wait().expect("poll jsh") {
            return status.code();
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("jsh ignored {signal:?} for 20 seconds");
        }
        let _ = nix::sys::signal::kill(pid, signal);
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn assert_interrupted(script: &str) {
    use nix::sys::signal::Signal;
    for (signal, status) in [(Signal::SIGTERM, 143), (Signal::SIGINT, 130)] {
        let child = spawn_interruptible(script, std::path::Path::new("."));
        assert_eq!(
            signal_until_exit(child, signal),
            Some(status),
            "{script} under {signal:?}"
        );
    }
}

#[test]
fn a_lazy_source_into_an_aggregate_stops_on_a_signal() {
    assert_interrupted("range 0..100000000000 | count");
}

fn interrupt_blocked_reader(stage: &str) {
    for (reader, prefix) in [
        // Retain a split line while the next read blocks. Cancellation
        // must not turn those bytes into a malformed final record.
        ("from-ndjson --strict", "{\"p\":1,\"socre\":2}\n{\"p\":"),
        ("from-json --stream", "[{\"p\":1,\"socre\":2},"),
        ("from-csv", "p,socre\n1,2\n"),
    ] {
        let script = format!("{reader} | {stage} | to-ndjson");
        let mut child = signal::spawn_ready(
            Command::new(env!("CARGO_BIN_EXE_jsh"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped()),
            &script,
        );
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(prefix.as_bytes())
            .unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut stderr = child.stderr.take().unwrap();
        assert_eq!(
            signal_until_exit(child, nix::sys::signal::Signal::SIGINT),
            Some(130),
            "{script}"
        );
        let mut output = String::new();
        stdout.read_to_string(&mut output).unwrap();
        stderr.read_to_string(&mut output).unwrap();
        assert!(output.is_empty(), "{script}: {output}");
    }
}

#[test]
fn interrupted_get_lookahead_is_not_a_missing_field_or_a_parse_error() {
    // The first matching row lacks score. Keep the writer open so get
    // has to wait for a second match before it can decide if this is a table.
    interrupt_blocked_reader("where p -gt 0 | get score | first");
}

#[test]
fn interrupted_sort_publishes_neither_a_partial_window_nor_a_parse_error() {
    interrupt_blocked_reader("sort-by p | first 1");
    interrupt_blocked_reader("sort-by p | get p");
}

#[test]
fn interrupted_reduction_does_not_publish_a_partial_result() {
    interrupt_blocked_reader("math sum p");
    interrupt_blocked_reader("summarize count p95 p");
}

#[test]
fn an_interrupted_save_leaves_the_destination_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.txt");
    for script in [
        "range 0..100000000000 | save data.txt",
        "set -o pipefail; range 0..100000000000 | save data.txt 2>/dev/null",
    ] {
        std::fs::write(&path, b"original\n").unwrap();
        let child = spawn_interruptible(script, dir.path());

        assert_eq!(
            signal_until_exit(child, nix::sys::signal::Signal::SIGTERM),
            Some(143),
            "{script}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"original\n", "{script}");
    }
}

#[test]
fn closure_stages_stop_on_a_signal() {
    assert_interrupted("range 0..100000000000 | each {|n| $n + 1} | count");
    assert_interrupted("range 0..100000000000 | where {|n| $n < 0} | to-json");
    assert_interrupted("range 0..100000000000 | reduce -i 0 {|acc, it| $acc + $it}");
}

#[test]
fn shell_body_closures_stop_on_a_signal() {
    assert_interrupted("range 0..100000000000 | each {|n| echo $n} | count");
}

#[test]
fn a_single_value_command_stops_on_a_signal() {
    assert_interrupted("range 0..100000000000");
}

fn run_with_open_stdin(script: &str) -> (String, i32) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn jsh");
    // Hold stdin open without writing: a pipeline that reads it would hang.
    let stdin = child.stdin.take();
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().expect("poll jsh").is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("{script} waited on an idle stdin");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(stdin);
    let output = child.wait_with_output().expect("collect jsh");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        output.status.code().unwrap_or(-1),
    )
}

#[test]
fn sources_do_not_wait_for_stdin() {
    assert_eq!(
        run_with_open_stdin("range 1..5 | math sum"),
        ("15\n".into(), 0)
    );
    let (out, code) = run_with_open_stdin("range 1..2 | to-json");
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out).unwrap(),
        serde_json::json!([1, 2])
    );
    assert_eq!(run_with_open_stdin("range 1..3 | count; echo done").1, 0);
    assert_eq!(
        run_with_open_stdin("range 1..2 >/dev/null; echo done").0,
        "done\n"
    );
}

#[test]
fn sources_inside_a_read_loop_leave_its_input_alone() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args([
            "--norc",
            "-c",
            r#"while read -r l; do echo "$l $(range 1..3 | math sum)"; range 1..2 >/dev/null; done"#,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn jsh");
    child.stdin.take().unwrap().write_all(b"a\nb\nc\n").unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), "a 6\nb 6\nc 6\n");
}

#[test]
fn piped_input_still_reaches_a_consuming_first_stage() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", "from-json | math sum"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn jsh");
    child.stdin.take().unwrap().write_all(b"[1, 2, 3]").unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), "6\n");
}
