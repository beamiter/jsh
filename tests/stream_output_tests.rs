//! A two-row handshake proves that a row is visible before the producer can
//! make progress. No large source, scheduling sleep, or throughput assumption.

use jsh::pipeline_data::PipelineData;
use jsh::value::Value;
use std::io::{self, BufRead, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const CHILD_MODE: &str = "JSH_TEST_STREAM_OUTPUT_CHILD";
const FIRST_ROW: &str = "jsh-stream-output-first-row-861f725a";
const SECOND_ROW: &str = "jsh-stream-output-second-row-861f725a";
const TIMEOUT: Duration = Duration::from_secs(10);

struct HelperProcess {
    child: Child,
    reader: Option<JoinHandle<io::Result<()>>>,
}

impl Drop for HelperProcess {
    fn drop(&mut self) {
        // This also runs on assertion failure or timeout while the child is
        // waiting for ACK. Reap it before joining the stdout reader.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

fn start_helper(mut command: Command) -> (HelperProcess, Receiver<Option<String>>) {
    let child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn stream-output helper");
    let mut helper = HelperProcess {
        child,
        reader: None,
    };
    let stdout = helper.child.stdout.take().expect("helper stdout");
    let (sender, receiver) = mpsc::channel();
    helper.reader = Some(std::thread::spawn(move || {
        let mut stdout = io::BufReader::new(stdout);
        loop {
            let mut line = String::new();
            if stdout.read_line(&mut line)? == 0 {
                let _ = sender.send(None);
                return Ok(());
            }
            if sender.send(Some(line)).is_err() {
                return Ok(());
            }
        }
    }));
    (helper, receiver)
}

fn receive_until(
    receiver: &Receiver<Option<String>>,
    marker: Option<&str>,
    transcript: &mut String,
) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let event = receiver
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|error| {
                panic!("stream output did not reach {marker:?}: {error}; output={transcript:?}")
            });
        match event {
            Some(line) => {
                transcript.push_str(&line);
                // libtest may write its test-name prefix before the first row.
                if marker.is_some_and(|marker| line.trim_end().ends_with(marker)) {
                    return;
                }
            }
            None if marker.is_none() => return,
            None => panic!("helper exited before {marker:?}; output={transcript:?}"),
        }
    }
}

fn child_stream() {
    let mut stage = 0;
    let values = std::iter::from_fn(move || match stage {
        0 => {
            stage = 1;
            Some(Value::String(FIRST_ROW.to_owned()))
        }
        1 => {
            let mut acknowledgement = [0];
            io::stdin()
                .read_exact(&mut acknowledgement)
                .expect("parent must acknowledge the visible first row");
            assert_eq!(acknowledgement, *b"A");
            stage = 2;
            Some(Value::String(SECOND_ROW.to_owned()))
        }
        _ => None,
    });
    PipelineData::Stream(Box::new(values))
        .write_to_stdout()
        .expect("write stream rows");
}

#[test]
fn each_stream_row_is_visible_before_requesting_the_next_row() {
    if std::env::var(CHILD_MODE).as_deref() == Ok("1") {
        child_stream();
        return;
    }

    let mut command = Command::new(std::env::current_exe().expect("current test executable"));
    command
        .args([
            "--exact",
            "each_stream_row_is_visible_before_requesting_the_next_row",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_MODE, "1");
    let (mut helper, receiver) = start_helper(command);

    let mut transcript = String::new();
    receive_until(&receiver, Some(FIRST_ROW), &mut transcript);
    // The producer cannot finish its stream before this acknowledgement. A
    // whole-stream or block buffer therefore deadlocks until the test timeout.
    let mut stdin = helper.child.stdin.take().expect("helper stdin");
    stdin.write_all(b"A").expect("acknowledge first row");
    stdin.flush().expect("flush acknowledgement");
    drop(stdin);
    receive_until(&receiver, Some(SECOND_ROW), &mut transcript);
    receive_until(&receiver, None, &mut transcript);
    let status = helper.child.wait().expect("wait for stream-output helper");
    assert!(status.success(), "{status}: {transcript}");
    helper
        .reader
        .take()
        .unwrap()
        .join()
        .expect("reader thread")
        .expect("read helper output");
}

#[test]
fn mixed_structured_prefix_is_visible_before_input_eof() {
    let home = tempfile::tempdir().unwrap();
    for (script, input, expected) in [
        ("cat | lines | take 1 | to-json", "hello\n", "[\n  \"hello\"\n]\n"),
        ("cat | from-csv | take 1 | to-json", "id\n7\n", "[\n  {\n    \"id\": 7\n  }\n]\n"),
        ("cat | from-ndjson --strict | take 1 | to-json", "1\n", "[\n  1\n]\n"),
        (
            "cat | from-ndjson --strict | where {|n| $n > 0} | each {|n| $n * 3} | take 1 | to-json",
            "0\n2\n",
            "[\n  6\n]\n",
        ),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_jsh"));
        command.args(["--norc", "-c", script])
            .current_dir(home.path()).env("HOME", home.path());
        let (mut helper, receiver) = start_helper(command);
        let mut stdin = helper.child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        let mut transcript = String::new();
        // Keep the input pipe open until the requested row has been rendered.
        receive_until(&receiver, Some("]"), &mut transcript);
        assert_eq!(transcript, expected, "{script}");
        drop(stdin);
        receive_until(&receiver, None, &mut transcript);
        assert!(helper.child.wait().unwrap().success(), "{transcript}");
    }
}

#[test]
fn structured_prefix_is_visible_before_eof_and_leaves_unread_input() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("owners.csv"), "id,team\n1,ops\n1,qa\n").unwrap();
    for (pipeline, input, resumed, expected) in [
        ("lines | take 0 | to-json", "", "next row\n", "[]\n"),
        (
            "lines | take 1 | to-json",
            "a\nnext row\n",
            "",
            "[\n  \"a\"\n]\n",
        ),
        (
            "from-csv | join-by id owners.csv | take 2 | get team | to-json",
            "id\n0\n1\nnext row\n",
            "",
            "[\n  \"ops\",\n  \"qa\"\n]\n",
        ),
        (
            "from-csv | summarize --runs --by k | take 1 | get count",
            "k\na\na\nb\nnext row\n",
            "",
            "2\n",
        ),
        ("from-csv | get 0.id", "id\r7\rnext row\n", "", "7\n"),
        (
            "from-csv | take 2 | math sum id",
            "id\r7\r5\r",
            "next row\n",
            "12\n",
        ),
        (
            "from-csv | get 0.id",
            "id,label\r\n7,\"a\r\nb\"\r\nnext row\n",
            "",
            "7\n",
        ),
        (
            "from-csv - | where id -gt 3 | take 1 | math sum id",
            "id\n3\n5\nnext row\n",
            "",
            "5\n",
        ),
        ("from-csv | take 0 | to-json", "", "next row\n", "[]\n"),
        (
            "from-json --stream - | take 2 | to-json",
            "[1,2,next row\n",
            "",
            "[\n  1,\n  2\n]\n",
        ),
        (
            "from-json --stream | take 0 | to-json",
            "",
            "next row\n",
            "[]\n",
        ),
        (
            "from-ndjson --strict | get 1.n",
            "{\"n\":1}\n{\"n\":2}\nnext row\n",
            "",
            "2\n",
        ),
        (
            "from-ndjson --strict | get -i '[0].n' | to-json",
            "{}\nnext row\n",
            "",
            "[\n  null\n]\n",
        ),
        (
            "from-ndjson --strict | where {|n| $n > 0} | each {|n| $n * 3} | first | to-json",
            "0\n2\nnext row\n",
            "",
            "[\n  6\n]\n",
        ),
        (
            "from-ndjson --strict | take 0 | to-json",
            "",
            "next row\n",
            "[]\n",
        ),
        (
            "from-ndjson --strict | skip 1 | window 2 | take 1 | to-json",
            "1\n2\n3\nnext row\n",
            "",
            "[\n  [\n    2,\n    3\n  ]\n]\n",
        ),
    ] {
        let script = format!(
            r#"{pipeline}; printf '%s\n' prefix-complete; IFS= read -r rest; printf '<%s>\n' "$rest""#
        );
        let mut command = Command::new(env!("CARGO_BIN_EXE_jsh"));
        command
            .args(["--norc", "-c", &script])
            .current_dir(home.path())
            .env("HOME", home.path());
        let (mut helper, receiver) = start_helper(command);
        let mut stdin = helper.child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        let mut transcript = String::new();
        receive_until(&receiver, Some("prefix-complete"), &mut transcript);
        let prefix = format!("{expected}prefix-complete\n");
        assert_eq!(transcript, prefix, "{script}");
        stdin.write_all(resumed.as_bytes()).unwrap();
        receive_until(&receiver, Some("<next row>"), &mut transcript);
        drop(stdin);
        receive_until(&receiver, None, &mut transcript);
        assert_eq!(transcript, format!("{prefix}<next row>\n"), "{script}");
        assert!(helper.child.wait().unwrap().success(), "{transcript}");
    }
}

#[test]
fn deferred_origin_allows_system_consumers_to_drain_large_byte_output() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;

    let home = tempfile::tempdir().unwrap();
    let program = home.path().join("sort");
    // The producer waits at a read-only FIFO redirect. The system program
    // needs to run before that redirect can finish and before output exists.
    std::fs::write(&program, b"#!/bin/sh\nprintf ready > gate\nexec /bin/cat\n").unwrap();
    std::fs::set_permissions(program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let input = b"ordinary text\n".repeat(100_000);
    std::fs::write(home.path().join("data.raw"), &input).unwrap();
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let path = std::env::join_paths(
        std::iter::once(home.path().to_path_buf()).chain(std::env::split_paths(&path)),
    )
    .unwrap();

    let mut command = Command::new(env!("CARGO_BIN_EXE_jsh"));
    command
        .args([
            "--norc",
            "-c",
            r#"
                set +m
                shopt -s lastpipe
                set -o pipefail
                mkfifo gate
                open "$(printf data.raw)" 3<gate | sort | wc -c
            "#,
        ])
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("PATH", path)
        .process_group(0);
    let (mut helper, receiver) = start_helper(command);
    drop(helper.child.stdin.take());
    let mut transcript = match receiver.recv_timeout(TIMEOUT) {
        Ok(Some(line)) => line,
        Ok(None) => panic!("pipeline exited before reporting its byte count"),
        Err(error) => {
            let group = nix::unistd::Pid::from_raw(helper.child.id() as i32);
            let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
            panic!("pipeline blocked before reporting its byte count: {error}");
        }
    };
    receive_until(&receiver, None, &mut transcript);
    assert!(helper.child.wait().unwrap().success(), "{transcript}");
    assert_eq!(transcript.trim().parse::<usize>().unwrap(), input.len());
}

#[test]
fn deferred_origin_allows_consumers_to_open_redirects_before_the_producer_writes() {
    use std::os::unix::process::CommandExt;

    let home = tempfile::tempdir().unwrap();
    nix::unistd::mkfifo(
        &home.path().join("gate"),
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_jsh"));
    command
        .args([
            "--norc",
            "-c",
            r#"
                set +m
                shopt -s lastpipe
                set -o pipefail
                printf '[20,3,1]' | from-json 3>&1 >gate 1>&"$(printf 3)" |
                    sort 4<gate | to-json > result || exit $?
                printf 'complete\n'
            "#,
        ])
        .current_dir(home.path())
        .env("HOME", home.path())
        .process_group(0);
    let (mut helper, receiver) = start_helper(command);
    drop(helper.child.stdin.take());
    let done = receiver.recv_timeout(TIMEOUT).unwrap_or_else(|error| {
        let group = nix::unistd::Pid::from_raw(helper.child.id() as i32);
        let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
        panic!("pipeline blocked before opening the FIFO: {error}");
    });
    assert_eq!(done.as_deref(), Some("complete\n"));
    assert!(helper.child.wait().unwrap().success());
    let output = std::fs::read_to_string(home.path().join("result")).unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<i32>>(&output).unwrap(),
        [1, 3, 20]
    );
}

#[test]
fn computed_output_path_to_a_fifo_starts_the_system_consumer() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;

    let home = tempfile::tempdir().unwrap();
    nix::unistd::mkfifo(
        &home.path().join("gate"),
        nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
    )
    .unwrap();
    let sort = home.path().join("sort");
    std::fs::write(&sort, b"#!/bin/sh\nexec /bin/cat gate\n").unwrap();
    std::fs::set_permissions(&sort, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let path = std::env::join_paths(
        std::iter::once(home.path().to_path_buf()).chain(std::env::split_paths(&path)),
    )
    .unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_jsh"));
    command
        .args([
            "--norc",
            "-c",
            r#"
                set +m
                shopt -s lastpipe
                set -o pipefail
                printf '[20,3,1]' | from-json >"$(printf gate)" |
                    sort | to-json > result || exit $?
                printf 'complete\n'
            "#,
        ])
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("PATH", path)
        .process_group(0);
    let (mut helper, receiver) = start_helper(command);
    drop(helper.child.stdin.take());
    let done = receiver.recv_timeout(TIMEOUT).unwrap_or_else(|error| {
        let group = nix::unistd::Pid::from_raw(helper.child.id() as i32);
        let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
        panic!("system consumer did not open the FIFO: {error}");
    });
    assert_eq!(done.as_deref(), Some("complete\n"));
    assert!(helper.child.wait().unwrap().success());
    let output = std::fs::read_to_string(home.path().join("result")).unwrap();
    assert_eq!(
        serde_json::from_str::<Vec<i32>>(&output).unwrap(),
        [20, 3, 1]
    );
}

#[test]
fn deferred_origin_propagates_failure_before_the_producer_publishes() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("result.txt"), b"original\n").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_jsh"));
    command
        .args([
            "--norc",
            "-c",
            r#"
                set -o pipefail
                unset missing
                open "${missing:?open path required}" | sort | save result.txt
                printf '%s/%s\n' "$?" "${PIPESTATUS[*]}"
            "#,
        ])
        .current_dir(home.path())
        .env("HOME", home.path());
    let (mut helper, receiver) = start_helper(command);
    drop(helper.child.stdin.take());
    let mut transcript = String::new();
    receive_until(&receiver, None, &mut transcript);
    assert!(helper.child.wait().unwrap().success(), "{transcript}");
    assert_eq!(transcript, "1/127 1 1\n");
    assert_eq!(
        std::fs::read(home.path().join("result.txt")).unwrap(),
        b"original\n"
    );
}

#[test]
fn value_builtins_read_current_stdin_after_descriptor_changes() {
    let home = tempfile::tempdir().unwrap();
    let script = r#"
        set +m
        shopt -s lastpipe
        printf '\377\n3\n' | upper
        printf '1\n' | from-ndjson --strict | cat
        printf '2\n' | from-ndjson --strict | where {|n| $n > 0} | take 1 | to-json
        printf 'ignored\n' | from-ndjson --strict <&- | to-json
        printf '4\n' > rows.ndjson
        from-ndjson --strict < rows.ndjson
    "#;
    let result = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .current_dir(home.path())
        .env("HOME", home.path())
        .stdin(Stdio::null())
        .output()
        .expect("run value pipelines after a lastpipe input error");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{stderr}");
    assert!(stderr.contains("upper: stdin:"), "{stderr}");
    assert_eq!(result.stdout, b"1\n[\n  2\n]\n[]\n4\n", "{stderr}");
}

#[test]
fn text_builtins_read_current_stdin_after_descriptor_changes() {
    let home = tempfile::tempdir().unwrap();
    let script = r#"
        printf '\377\nprivate\n' > first
        printf 'PUBLIC\r\nTRAILING\r' > second
        upper < first
        lower < second
        upper <&-

        set +m
        shopt -s lastpipe
        printf '\377\nprivate\n' | upper
        printf 'PUBLIC PIPE\n' | lower
    "#;
    let result = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .current_dir(home.path())
        .env("HOME", home.path())
        .stdin(Stdio::null())
        .output()
        .expect("run text builtins with switched stdin");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{stderr}");
    assert_eq!(
        stderr
            .matches("upper: stdin: stream did not contain valid UTF-8")
            .count(),
        2,
        "{stderr}"
    );
    assert_eq!(
        result.stdout, b"public\ntrailing\r\npublic pipe\n",
        "{stderr}"
    );
}

#[test]
fn text_data_builtins_respect_stdin_descriptor_boundaries() {
    let script = r#"
        set +m
        shopt -s lastpipe

        printf '\377\nprivate file\n' > invalid
        printf 'public\r\npublic\r\nfinal\r' > valid
        DATA_BUILTIN < invalid
        [ "$?" = 1 ] || exit 91
        DATA_BUILTIN < valid

        printf '\377\nprivate pipe\n' | DATA_BUILTIN
        [ "$?" = 1 ] || exit 92
        printf 'public\r\npublic\r\nfinal\r' | DATA_BUILTIN

        printf '\377\nnext row\n' | {
            DATA_BUILTIN
            [ "$?" = 1 ] || exit 93
            IFS= read -r next
            printf '<%s>\n' "$next"
        }
    "#;
    for (name, command, rendered) in [
        ("filter", "filter ''", "public\npublic\nfinal\r\n"),
        ("map", "map '{0}'", "public\npublic\nfinal\n"),
        ("uniq", "builtin uniq -c", "2 public\n1 final\r\n"),
        ("dedupe", "dedupe", "public\nfinal\r\n"),
    ] {
        let home = tempfile::tempdir().unwrap();
        let script = script.replace("DATA_BUILTIN", command);
        let result = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &script])
            .current_dir(home.path())
            .env("HOME", home.path())
            .stdin(Stdio::null())
            .output()
            .expect("run text data builtin with shared stdin");
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "{command}: {stderr}");
        assert_eq!(
            stderr,
            format!("jsh: {name}: stdin: stream did not contain valid UTF-8\n").repeat(3),
            "{command}"
        );
        assert_eq!(
            result.stdout,
            format!("{rendered}{rendered}<next row>\n").as_bytes(),
            "{command}"
        );
    }
}

#[test]
fn text_builtins_leave_unread_records_on_shared_stdin() {
    let home = tempfile::tempdir().unwrap();
    let script = r#"
        read_remaining() {
            upper
            IFS= read -r first
            mapfile -n 1 -t second
            printf '<%s> <%s>\n' "$first" "${second[0]}"
            cat
        }

        printf '\377\nalpha\nbeta\ngamma\n' > records
        read_remaining < records
        printf '\377\nalpha\nbeta\ngamma\n' | read_remaining

        set +m
        shopt -s lastpipe
        printf '\377\nredirect tail\n' | upper {saved}<&0 > output
        cat <&"$saved"
        trap 'case $BASH_COMMAND in upper) exec 8<&0; trap - DEBUG;; esac' DEBUG
        printf '\377\ntrap tail\n' | upper
        cat <&8

        printf '\377\nsubstitution tail\n' | upper $(exec 9<&0; exec /bin/sh -c '
            i=0
            while [ ! -f ready ] && [ "$i" -lt 100 ]; do sleep .02; i=$((i + 1)); done
            [ -f ready ] || exit 1
            cat <&9 > substitution_tail
            : > finished
        ' >/dev/null 2>&1 &)
        : > ready
        for i in {1..100}; do [ -f finished ] && break; sleep .02; done
        cat substitution_tail
    "#;
    let result = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .current_dir(home.path())
        .env("HOME", home.path())
        .stdin(Stdio::null())
        .output()
        .expect("run shell readers with shared stdin");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{stderr}");
    assert_eq!(
        stderr
            .matches("upper: stdin: stream did not contain valid UTF-8")
            .count(),
        5,
        "{stderr}"
    );
    assert_eq!(
        result.stdout,
        b"<alpha> <beta>\ngamma\n<alpha> <beta>\ngamma\nredirect tail\ntrap tail\nsubstitution tail\n",
        "{stderr}"
    );
}

#[test]
fn terminal_row_transforms_do_not_wait_for_eof_or_a_full_batch() {
    let home = tempfile::tempdir().unwrap();
    for (script, start, first, second, end) in [
        ("lines | str trim", "", " 1\n", " 2\n", ""),
        (
            "from-ndjson --strict | where n -gt 0 | get n",
            "",
            "{\"n\":1}\n",
            "{\"n\":2}\n",
            "",
        ),
        (
            "from-ndjson | par-each -t 4 {|r| $r.n}",
            "",
            "{\"n\":1}\n",
            "{\"n\":2}\n",
            "",
        ),
        ("from-csv | get n | unique", "n\n", "1\n", "2\n", ""),
        ("from-json --stream | math abs", "[", "-1,", "-2]", "\n"),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_jsh"));
        command
            .args(["--norc", "-c", script])
            .current_dir(home.path())
            .env("HOME", home.path())
            .env_remove("JSH_SESSION_ID");
        let (mut helper, receiver) = start_helper(command);
        let mut stdin = helper.child.stdin.take().unwrap();
        let mut transcript = String::new();
        stdin.write_all(start.as_bytes()).unwrap();
        for (row, expected) in [(first, "1"), (second, "2")] {
            stdin.write_all(row.as_bytes()).unwrap();
            receive_until(&receiver, Some(expected), &mut transcript);
        }
        stdin.write_all(end.as_bytes()).unwrap();
        drop(stdin);
        receive_until(&receiver, None, &mut transcript);
        assert!(helper.child.wait().unwrap().success(), "{script}");
        assert_eq!(transcript, "1\n2\n", "{script}");
    }
}

#[test]
fn to_ndjson_flushes_a_complete_record_before_the_next_input_arrives() {
    let home = tempfile::tempdir().unwrap();
    for script in [
        "from-ndjson --strict | get n | unique | math abs | wrap n | to-ndjson",
        "from-ndjson --strict | par-each -t 4 {|r| $r.n} | wrap n | to-ndjson",
        "from-ndjson --strict | update n {|r| $r.n + 0} | to-ndjson",
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_jsh"));
        command
            .args(["--norc", "-c", script])
            .current_dir(home.path())
            .env("HOME", home.path())
            .env_remove("JSH_SESSION_ID");
        let (mut helper, receiver) = start_helper(command);
        let mut stdin = helper.child.stdin.take().unwrap();
        let mut transcript = String::new();
        for n in 1..=3 {
            let line = format!("{{\"n\":{n}}}");
            writeln!(stdin, "{line}").unwrap();
            receive_until(&receiver, Some(&line), &mut transcript);
        }
        drop(stdin);
        receive_until(&receiver, None, &mut transcript);
        assert!(helper.child.wait().unwrap().success(), "{script}");
        assert_eq!(transcript, "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n", "{script}");
    }
}

#[test]
fn a_failing_diagnostic_does_not_abort_numeric_queries() {
    if !std::path::Path::new("/dev/full").exists() {
        return;
    }
    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("input");
    for (query, input) in [
        ("from-ndjson --strict | count", "{}\n"),
        ("from-ndjson --strict | math sum n", "{\"n\":7}\n"),
        ("from-ndjson --strict | math sum n", "{\n"),
        ("from-ndjson --strict | math sum n", ""),
        (
            "from-ndjson --strict | math sum n",
            "{\"n\":9223372036854775807}\n{\"n\":1}\n",
        ),
        ("from-ndjson --strict missing | count", ""),
        ("from-csv | math sum n", "n\n1\n"),
        ("from-json --stream | count", "[]"),
    ] {
        std::fs::write(&path, input).unwrap();
        for prefix in ["", ":; "] {
            let full = std::fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .unwrap();
            let status = Command::new(env!("CARGO_BIN_EXE_jsh"))
                .current_dir(work.path())
                .args(["--norc", "-c", &format!("{prefix}{query}")])
                .stdin(std::fs::File::open(&path).unwrap())
                .stdout(full.try_clone().unwrap())
                .stderr(full)
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(1), "{prefix}{query}, {input:?}");
        }
    }
}
