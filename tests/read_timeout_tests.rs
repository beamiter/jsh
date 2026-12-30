#[path = "support/signal.rs"]
mod signal;

use std::io::{Read, Write};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

fn spawn_read(options: &str) -> Child {
    Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args([
            "--norc",
            "-c",
            &format!(r#"value=old; read {options} value; printf '%s:<%s>' "$?" "$value""#),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn read fixture")
}

fn finish_promptly(mut child: Child) -> Output {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if child.try_wait().expect("poll read fixture").is_some() {
            return child.wait_with_output().expect("capture read fixture");
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("read did not honor its timeout while stdin stayed open");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn counted_file_reads_preserve_character_and_descriptor_boundaries() {
    use std::io::Seek;

    let check = |options: &str, input: &[u8], expected: &str| {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(input).unwrap();
        file.rewind().unwrap();
        let script =
            format!(r#"IFS= read {options} value; printf '%s:<%s>' "$?" "$value"; /usr/bin/cat"#);
        let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &script])
            .env("LC_ALL", "C.UTF-8")
            .stdin(file)
            .output()
            .unwrap();
        assert!(output.status.success(), "{options}: {:?}", output.stderr);
        assert_eq!(output.stdout, expected.as_bytes(), "{options}");
    };

    // Split both multibyte characters across the reader's block boundaries.
    let text = format!("{}雪\n{}🐈", "x".repeat(255), "y".repeat(4092));
    check(
        "-rN 4350",
        format!("{text}tail\n").as_bytes(),
        &format!("0:<{text}>tail\n"),
    );
    check(
        "-rn 16",
        b"123456789012345\xe9\x9b\xaat",
        "0:<123456789012345雪>t",
    );
    check("-n 32 -d :", b"a\\:b:tail", "0:<a:b>tail");
    check("-rN 32", b"abc\xe9\x9b", "1:<abc�>");

    // A positive timeout does not apply to regular files, even for a
    // record long enough to outlast the timeout when read byte by byte.
    let long = "x".repeat(65536);
    check(
        "-r -t 0.000001",
        format!("{long}\ntail\n").as_bytes(),
        &format!("0:<{long}>tail\n"),
    );
}

#[test]
fn tmout_supplies_a_default_but_explicit_timeouts_take_precedence() {
    for (script, expected) in [
        ("TMOUT=.05; read -r value", "142:<part>"),
        ("TMOUT=10 read -N 8 -t .05 value", "142:<part>"),
        ("TMOUT=.05 read -t 0 value", "0:<old>"),
        ("TMOUT=0 read -n 4 value", "0:<part>"),
        ("TMOUT=invalid read -n 4 value", "0:<part>"),
    ] {
        // Preload a partial record and hold the pipe open through the read.
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(b"part").unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args([
                "--norc",
                "-c",
                &format!(r#"value=old; {script}; printf '%s:<%s>' "$?" "$value""#),
            ])
            .stdin(reader)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let output = finish_promptly(child);
        assert_eq!(output.stdout, expected.as_bytes(), "{script}");
        assert!(output.stderr.is_empty(), "{script}: {:?}", output.stderr);
    }
}

#[test]
fn fractional_timeout_finishes_without_stdin_eof_in_every_read_mode() {
    for options in ["-t 0.05", "-t 0.05 -n 10", "-t 0.05 -N 10"] {
        let mut child = spawn_read(options);
        let _input = child.stdin.take().expect("keep stdin open");
        let output = finish_promptly(child);
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(output.stdout, b"142:<>", "{options}: {:?}", output.stderr);
    }
}

#[test]
fn timeout_preserves_partial_input_in_every_read_mode() {
    for options in ["-r -t 0.05", "-t 0.05 -n 10", "-t 0.05 -N 10"] {
        let mut child = spawn_read(options);
        let mut input = child.stdin.take().unwrap();
        input.write_all(b"part\r").unwrap();
        input.flush().unwrap();
        let output = finish_promptly(child);
        assert_eq!(output.stdout, b"142:<part\r>", "{options}");
    }
}

#[test]
fn zero_timeout_checks_readiness_without_consuming_or_assigning() {
    let mut child = spawn_read("-t 0");
    let _input = child.stdin.take().unwrap();
    assert_eq!(finish_promptly(child).stdout, b"1:<old>");

    for value in ["0", "-0", "+0.0"] {
        // Fill and close the pipe before jsh starts. Writing after spawn raced
        // the readiness check itself: on a loaded machine `read -t 0` could
        // run first, correctly report "not ready" (1), and fail the test.
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(b"untouched\n").unwrap();
        drop(writer);
        let child = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &format!(
                r#"value=old; read -t '{value}' value; printf '%s:<%s>' "$?" "$value"; /usr/bin/cat"#
            )])
            .stdin(reader).stdout(Stdio::piped()).stderr(Stdio::piped())
            .spawn().unwrap();
        assert_eq!(finish_promptly(child).stdout, b"0:<old>untouched\n");
    }
}

#[test]
fn invalid_timeout_is_rejected_without_consuming_input() {
    let tiny_negative = format!("-0.{}1", "0".repeat(400));
    for value in [
        "-1",
        "NaN",
        "inf",
        "1e-3",
        "1.2.3",
        " 1",
        "1 ",
        "9999999999999999999999999999999",
        tiny_negative.as_str(),
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &format!(
                r#"value=old; read -t '{value}' value; printf '%s:<%s>' "$?" "$value"; /usr/bin/cat"#
            )])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .spawn().unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"untouched\n")
            .unwrap();
        assert_eq!(
            finish_promptly(child).stdout,
            b"1:<old>untouched\n",
            "{value}"
        );
    }
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", "read -t"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn incoming_bytes_do_not_restart_the_absolute_deadline() {
    for options in ["-t 0.12", "-t 0.12 -n 20", "-t 0.12 -N 20"] {
        let mut child = spawn_read(options);
        let mut input = child.stdin.take().unwrap();
        let writer = std::thread::spawn(move || {
            for _ in 0..10 {
                if input.write_all(b"x").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
        });
        let output = finish_promptly(child);
        writer.join().unwrap();
        assert!(
            output.stdout.starts_with(b"142:<"),
            "{options}: {:?}",
            output.stdout
        );
        let count = output.stdout.iter().filter(|&&byte| byte == b'x').count();
        assert!(count > 0 && count < 10, "{options}: {count}");
    }
}

#[test]
fn limited_reads_wait_for_the_count_or_delimiter() {
    let mut child = spawn_read("-t 0.5 -n 10");
    let mut input = child.stdin.take().unwrap();
    input.write_all(b"first").unwrap();
    input.flush().unwrap();
    std::thread::sleep(Duration::from_millis(30));
    input.write_all(b"\ntrailing").unwrap();
    input.flush().unwrap();
    let output = finish_promptly(child);
    assert_eq!(output.stdout, b"0:<first>");
}

#[test]
fn harmless_signals_do_not_extend_timeout_and_termination_wins() {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;
    for options in ["-t 0.15", "-t 0.15 -n 20", "-t 0.15 -N 20"] {
        for signal in [Signal::SIGWINCH, Signal::SIGTERM, Signal::SIGINT] {
            let mut child = signal::spawn_ready(
                Command::new(env!("CARGO_BIN_EXE_jsh"))
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped()),
                &format!(r#"value=old; read {options} value; printf '%s:<%s>' "$?" "$value""#),
            );
            let mut input = child.stdin.take().unwrap();
            input.write_all(b"x").unwrap();
            input.flush().unwrap();
            let pid = Pid::from_raw(child.id() as i32);
            let started = Instant::now();
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let stop_sender = stop.clone();
            let sender = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(30));
                for _ in 0..10 {
                    if stop_sender.load(std::sync::atomic::Ordering::SeqCst)
                        || kill(pid, signal).is_err()
                    {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(35));
                }
            });
            let output = finish_promptly(child);
            let elapsed = started.elapsed();
            stop.store(true, std::sync::atomic::Ordering::SeqCst);
            sender.join().unwrap();
            assert!(
                elapsed < Duration::from_millis(300),
                "signal restarted deadline: {elapsed:?}"
            );
            match signal {
                Signal::SIGWINCH => assert_eq!(output.stdout, b"142:<x>"),
                Signal::SIGTERM => assert_eq!(output.status.code(), Some(143)),
                Signal::SIGINT => assert_eq!(output.status.code(), Some(130)),
                _ => unreachable!(),
            }
        }
    }
}

#[test]
fn bytes_arriving_after_timeout_remain_for_the_next_command() {
    use std::io::BufRead;
    use std::sync::mpsc;
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args([
            "--norc",
            "-c",
            r#"read -t 0.05 value; printf '%s:<%s>\n' "$?" "$value"; /usr/bin/cat"#,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(b"part").unwrap();
    input.flush().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut stdout = std::io::BufReader::new(stdout);
        let mut first = String::new();
        stdout.read_line(&mut first).unwrap();
        sender.send(first).unwrap();
        let mut remaining = Vec::new();
        stdout.read_to_end(&mut remaining).unwrap();
        remaining
    });
    let first = receiver
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_else(|_| {
            let _ = child.kill();
            let _ = child.wait();
            panic!("read did not report timeout before later input");
        });
    assert_eq!(first, "142:<part>\n");
    input.write_all(b"later\n").unwrap();
    drop(input);
    assert!(finish_promptly(child).status.success());
    assert_eq!(reader.join().unwrap(), b"later\n");
}

#[cfg(target_os = "linux")]
#[test]
fn terminal_read_accepts_keys_without_enter_and_restores_mode() {
    use nix::pty::openpty;
    use nix::sys::termios::{tcgetattr, tcsetattr, LocalFlags, SetArg, SpecialCharacterIndices};
    use std::fs::File;

    for (options, input, expected) in [
        ("-n1", "雪", "0:<雪>"),
        ("-sN2", "x\n", "0:<x\n>"),
        ("-sd:", "中:", "0:<中>"),
        ("-sn2", "x", "142:<x>"),
    ] {
        let pty = openpty(None, None).unwrap();
        let mut master = File::from(pty.master);
        // Exercise restoration of the noncanonical control characters too.
        let mut mode = tcgetattr(&pty.slave).unwrap();
        mode.control_chars[SpecialCharacterIndices::VMIN as usize] = 4;
        mode.control_chars[SpecialCharacterIndices::VTIME as usize] = 3;
        tcsetattr(&pty.slave, SetArg::TCSANOW, &mode).unwrap();
        let saved = tcgetattr(&pty.slave).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args([
                "--norc",
                "-c",
                &format!(r#"read {options} -p ready -t 0.5 v; printf '%s:<%s>' "$?" "$v""#),
            ])
            .env("LC_ALL", "C.UTF-8")
            .stdin(pty.slave.try_clone().unwrap())
            .stderr(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut prompt = [0; 5];
        child
            .stderr
            .as_mut()
            .unwrap()
            .read_exact(&mut prompt)
            .unwrap();
        assert_eq!(&prompt, b"ready");
        let active = tcgetattr(&pty.slave).unwrap();
        master.write_all(input.as_bytes()).unwrap();
        let output = finish_promptly(child);
        assert_eq!(output.stdout, expected.as_bytes(), "{options}");
        assert!(!active.local_flags.contains(LocalFlags::ICANON));
        assert_eq!(
            active.local_flags.contains(LocalFlags::ECHO),
            !options.contains('s')
        );
        assert_eq!(tcgetattr(&pty.slave).unwrap(), saved, "{options}");
    }
}
