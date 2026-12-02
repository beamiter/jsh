use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::{Command, Output};

fn run(home: &Path, command: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", command])
        .env("HOME", home)
        .output()
        .expect("run shell with isolated persistence")
}

fn blocked_store(home: &Path, name: &str, contents: &str) {
    let path = home.join(name);
    fs::write(&path, contents).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let outside = home.join(format!("{name}.outside"));
    fs::write(&outside, b"do not change").unwrap();
    symlink(outside, home.join(format!("{name}.lock"))).unwrap();
}

#[test]
fn bookmark_add_reports_persistence_failure_instead_of_success() {
    let home = tempfile::tempdir().unwrap();
    blocked_store(home.path(), ".jsh_bookmarks", "existing|/original\n");
    let result = run(home.path(), "bookmark add new /new");
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("bookmark save failed"));
    assert_eq!(
        fs::read_to_string(home.path().join(".jsh_bookmarks")).unwrap(),
        "existing|/original\n"
    );
}

#[test]
fn bookmark_remove_distinguishes_write_failure_from_missing_name() {
    let home = tempfile::tempdir().unwrap();
    blocked_store(home.path(), ".jsh_bookmarks", "existing|/original\n");
    let result = run(home.path(), "bookmark rm existing");
    let error = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    assert!(error.contains("could not persist removal"), "{error}");
    assert!(!error.contains("not found"), "{error}");
    assert_eq!(
        fs::read_to_string(home.path().join(".jsh_bookmarks")).unwrap(),
        "existing|/original\n"
    );
}

#[test]
fn z_remove_modes_report_persistence_failures() {
    let home = tempfile::tempdir().unwrap();
    blocked_store(home.path(), ".jsh_z", "/original|4|123\n");
    for command in ["z -x /original", "z -c"] {
        let result = run(home.path(), command);
        let error = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.status.code(), Some(1), "{command}: {error}");
        assert!(error.contains("could not persist removal"), "{error}");
    }
    assert_eq!(
        fs::read_to_string(home.path().join(".jsh_z")).unwrap(),
        "/original|4|123\n"
    );
}

#[cfg(target_os = "linux")]
fn run_terminal_session(home: &Path, input: &str, exported_marker: Option<&str>) {
    use nix::fcntl::{fcntl, FcntlArg, OFlag};
    use nix::pty::{openpty, Winsize};
    use std::io::{self, Read, Write};
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let size = Winsize {
        ws_row: 24,
        ws_col: 120,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let pty = openpty(Some(&size), None).expect("open isolated terminal");
    let mut shell = Command::new(env!("CARGO_BIN_EXE_jsh"));
    shell
        .args(["--norc", "--session", "declarations"])
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "xterm-256color")
        .current_dir(home)
        .stdin(Stdio::from(pty.slave.try_clone().unwrap()))
        .stdout(Stdio::from(pty.slave.try_clone().unwrap()))
        .stderr(Stdio::from(pty.slave));
    if let Some(value) = exported_marker {
        shell.env("JSH_SESSION_UNSET_EXPORT", value);
    }
    // SAFETY: these calls only create a new session and attach its stdin PTY.
    unsafe {
        shell.pre_exec(|| {
            nix::unistd::setsid().map_err(io::Error::from)?;
            if nix::libc::ioctl(0, nix::libc::TIOCSCTTY, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut master = fs::File::from(pty.master);
    fcntl(&master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).expect("nonblocking PTY");
    let mut child = shell.spawn().expect("spawn interactive session");
    // Closing this builder releases the parent's copies of the PTY slave.
    drop(shell);

    let ready = b"\x1b[?2004h";
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut output = Vec::new();
    let mut received = [0; 4096];
    let mut sent = false;
    let status = loop {
        match master.read(&mut received) {
            Ok(len) => output.extend_from_slice(&received[..len]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) if error.raw_os_error() == Some(nix::libc::EIO) => {}
            Err(error) => panic!("read interactive session: {error}"),
        }
        if !sent && output.windows(ready.len()).any(|window| window == ready) {
            // Submit as one paste event so shell startup and redraw timing do
            // not change which characters reach the editor.
            write!(master, "\x1b[200~{input}\x1b[201~\r").expect("submit terminal command");
            sent = true;
        }
        if let Some(status) = child.try_wait().expect("poll interactive session") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "interactive session timed out: {}",
                String::from_utf8_lossy(&output)
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        sent && status.success(),
        "{status}: {}",
        String::from_utf8_lossy(&output)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn declared_but_unset_variables_survive_session_reattach() {
    let home = tempfile::tempdir().unwrap();
    run_terminal_session(
        home.path(),
        "declare pending_plain; declare -i pending_integer; export JSH_SESSION_UNSET_EXPORT; \
         readonly pending_readonly; present_empty=; exit 0",
        None,
    );
    run_terminal_session(
        home.path(),
        concat!(
            "declare -p pending_plain pending_integer JSH_SESSION_UNSET_EXPORT ",
            "pending_readonly present_empty > declarations || exit 21; ",
            r#"/bin/sh -c 'test -z "${JSH_SESSION_UNSET_EXPORT+x}"' || exit 22; "#,
            "pending_integer=2+3; JSH_SESSION_UNSET_EXPORT=assigned; ",
            r#"/bin/sh -c 'printf "%s\n" "$JSH_SESSION_UNSET_EXPORT"' > exported; "#,
            r#"printf '%s\n' "$pending_integer" > integer; exit 0"#,
        ),
        Some("inherited"),
    );
    assert_eq!(
        fs::read_to_string(home.path().join("declarations")).unwrap(),
        "declare -- pending_plain\ndeclare -i pending_integer\ndeclare -x JSH_SESSION_UNSET_EXPORT\n\
         declare -r pending_readonly\ndeclare -- present_empty=\"\"\n"
    );
    assert_eq!(
        fs::read_to_string(home.path().join("exported")).unwrap(),
        "assigned\n"
    );
    assert_eq!(
        fs::read_to_string(home.path().join("integer")).unwrap(),
        "5\n"
    );
}
