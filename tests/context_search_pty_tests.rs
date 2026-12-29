//! Exercise context-sensitive Tab completion and persisted history through a PTY.
#![cfg(target_os = "linux")]

use nix::pty::{openpty, Winsize};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::{fs::PermissionsExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const PROMPT: &str = "\x1b[?2004h";

struct Fixture {
    directory: tempfile::TempDir,
    home: PathBuf,
    journal: PathBuf,
    marker: PathBuf,
    path: String,
}
impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let home = directory.path().join("home");
        let bin = directory.path().join("bin");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&bin).unwrap();
        let cargo = bin.join("cargo");
        fs::write(
            &cargo,
            "#!/bin/sh\nprintf 'started\\n' >> \"$JSH_CONTEXT_TEST_MARKER\"\nexit 42\n",
        )
        .unwrap();
        fs::set_permissions(cargo, fs::Permissions::from_mode(0o700)).unwrap();
        Self {
            journal: directory.path().join("executions.jsonl"),
            marker: directory.path().join("starts"),
            path: format!("{}:/usr/bin:/bin", bin.display()),
            home,
            directory,
        }
    }
    fn command(&self, cwd: &Path) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_jsh"));
        command
            .current_dir(cwd)
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", &self.path)
            .env("TERM", "xterm-256color")
            .env("LC_ALL", "C.UTF-8")
            .env("NO_COLOR", "1")
            .env("JSH_EXECUTION_JOURNAL_PATH", &self.journal)
            .env("JSH_CONTEXT_TEST_MARKER", &self.marker);
        command
    }
    fn project(&self, name: &str) -> PathBuf {
        let root = self.directory.path().join(name);
        fs::create_dir(&root).unwrap();
        assert!(Command::new("git")
            .args(["init", "--quiet"])
            .arg(&root)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .status()
            .unwrap()
            .success());
        root.canonicalize().unwrap()
    }
    fn search(&self, cwd: &Path, arguments: &[&str]) -> Value {
        let output = self
            .command(cwd)
            .args(["context", "search"])
            .args(arguments)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "search {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
            panic!(
                "search JSON: {e}; {:?}",
                String::from_utf8_lossy(&output.stdout)
            )
        });
        assert_eq!(result["ok"], true);
        assert_eq!(result["kind"], "search");
        assert_eq!(
            result["count"].as_u64().unwrap() as usize,
            rows(&result).len()
        );
        for row in rows(&result) {
            assert_eq!(row["category"], "build");
            assert_eq!(row["exit_code"], 42);
            assert_eq!(row["state"], "failed");
            assert_eq!(
                row["review_ref"].as_str().unwrap(),
                format!(
                    "jsh-exec-v1/{}/{}/{}/{}",
                    row["session_id"].as_str().unwrap(),
                    row["id"].as_str().unwrap(),
                    row["seq"].as_u64().unwrap(),
                    row["started_at_ms"].as_u64().unwrap()
                )
            );
            assert!(!row["id"].as_str().unwrap().is_empty());
            assert!(row["command_preview"]
                .as_str()
                .unwrap()
                .starts_with("cargo "));
        }
        result
    }
}

fn rows(result: &Value) -> &[Value] {
    result["executions"].as_array().unwrap()
}
fn ids(result: &Value) -> Vec<&str> {
    rows(result)
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect()
}
fn quote(path: &Path) -> String {
    format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"))
}

struct Shell {
    child: Child,
    master: File,
    buffer: Vec<u8>,
}
impl Shell {
    fn start(fixture: &Fixture, cwd: &Path, session: &str) -> Self {
        let pty = openpty(
            Some(&Winsize {
                ws_row: 30,
                ws_col: 160,
                ws_xpixel: 0,
                ws_ypixel: 0,
            }),
            None,
        )
        .unwrap();
        let mut command = fixture.command(cwd);
        command
            .arg("--norc")
            .env("JSH_SESSION_ID", session)
            .stdin(Stdio::from(pty.slave.try_clone().unwrap()))
            .stdout(Stdio::from(pty.slave.try_clone().unwrap()))
            .stderr(Stdio::from(pty.slave));
        // SAFETY: the child only performs async-signal-safe session/TTY calls.
        unsafe {
            command.pre_exec(|| {
                nix::unistd::setsid().map_err(io::Error::from)?;
                if nix::libc::ioctl(0, nix::libc::TIOCSCTTY, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        let master = File::from(pty.master);
        // SAFETY: this live descriptor belongs to master for the test lifetime.
        assert_eq!(
            unsafe {
                nix::libc::fcntl(
                    master.as_raw_fd(),
                    nix::libc::F_SETFL,
                    nix::libc::O_NONBLOCK,
                )
            },
            0
        );
        let mut shell = Self {
            child,
            master,
            buffer: Vec::new(),
        };
        shell.prompt();
        shell
    }
    fn prompt(&mut self) -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut bytes = [0u8; 4096];
        loop {
            if let Some(index) = self
                .buffer
                .windows(PROMPT.len())
                .position(|part| part == PROMPT.as_bytes())
            {
                let transcript = String::from_utf8_lossy(&self.buffer[..index]).into_owned();
                self.buffer.drain(..index + PROMPT.len());
                return transcript;
            }
            assert!(
                Instant::now() < deadline,
                "PTY prompt timeout: {:?}",
                String::from_utf8_lossy(&self.buffer)
            );
            match self.master.read(&mut bytes) {
                Ok(0) => panic!("PTY closed"),
                Ok(n) => self.buffer.extend_from_slice(&bytes[..n]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(error) => panic!("PTY read: {error}"),
            }
        }
    }
    fn run(&mut self, command: &str) -> String {
        self.master.write_all(command.as_bytes()).unwrap();
        self.master.write_all(b"\r").unwrap();
        self.prompt()
    }
    fn finish(mut self) {
        self.master.write_all(b"exit 0\r").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success());
                return;
            }
            assert!(Instant::now() < deadline, "jsh exit timeout");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
impl Drop for Shell {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn project_completion_passes_literal_script_names_and_make_goals() {
    let fixture = Fixture::new();
    let cwd = fixture.directory.path();
    fs::write(
        cwd.join("package.json"),
        r#"{"scripts":{"test one":"ok","test two;$x":"ok","test three":"ok"}}"#,
    )
    .unwrap();
    fs::write(
        cwd.join("Makefile"),
        "build test:\ncheck&lint:\ndocs\\ notes docs-index:\nlocal-only other-goal:\n",
    )
    .unwrap();
    for name in ["npm", "make"] {
        let executable = cwd.join("bin").join(name);
        fs::write(
            &executable,
            "#!/bin/sh\nprintf '%s\\0' \"$@\" > \"$JSH_CONTEXT_TEST_MARKER\"\n",
        )
        .unwrap();
        fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut shell = Shell::start(&fixture, cwd, "project-completion");
    // In a menu the first Enter accepts the filtered candidate. Shell::run
    // supplies the second Enter to execute it. Compare actual argv boundaries.
    for (keys, expected) in [
        ("npm run test\\ \ttw\r", "run\0test two;$x\0"),
        ("npm run \"test \ttw\x7fh\r", "run\0test three\0"),
        ("npm run 'test tw\t", "run\0test two;$x\0"),
        ("make build che\t", "build\0check&lint\0"),
        ("make 'docs notes' do\t", "docs notes\0docs-index\0"),
        (
            "make -sj4 'docs notes' do\t",
            "-sj4\0docs notes\0docs-index\0",
        ),
        (
            "make -j 4 build --silent che\t",
            "-j\x004\0build\0--silent\0check&lint\0",
        ),
        ("make --jobs=8 te\t", "--jobs=8\0test\0"),
        ("make -C bin loc\t", "-C\0bin\0loc\0"),
        ("make -f custom.mk oth\t", "-f\0custom.mk\0oth\0"),
    ] {
        let transcript = shell.run(keys);
        let argv = fs::read(&fixture.marker)
            .unwrap_or_else(|err| panic!("{keys:?}: {err}, PTY: {transcript:?}"));
        assert_eq!(argv, expected.as_bytes(), "{keys:?}: {transcript:?}");
        fs::remove_file(&fixture.marker).unwrap();
    }
    shell.finish();
}

#[test]
fn tab_completes_options_and_columns_after_projection_rename_and_summary() {
    let fixture = Fixture::new();
    let cwd = fixture.directory.path();
    fs::write(
        cwd.join("my events.jsonl"),
        include_bytes!("../examples/pipelines/requests.jsonl"),
    )
    .unwrap();
    fs::write(
        cwd.join("owners.csv"),
        include_bytes!("../examples/pipelines/owners.csv"),
    )
    .unwrap();
    let mut shell = Shell::start(&fixture, cwd, "completion-session");
    // Send real Tab keystrokes, then verify the result of the completed
    // command independently of the editor's prompt and repaint sequences.
    for (index, (command, expected)) in [
        (
            "from-ndjson --str\t 'my events.jsonl' | summarize --by serv\t count sum ms | sort-by sum_m\t | take 1",
            serde_json::json!([{"service":"web","count":2,"sum_ms":16}]),
        ),
        (
            "from-ndjson 'my events.jsonl' | select serv\t ms | get serv\t | take 2",
            serde_json::json!(["api", "search"]),
        ),
        (
            "from-ndjson 'my events.jsonl' | rename ms duration | get dur\t | take 2",
            serde_json::json!([20, 35]),
        ),
        (
            "from-ndjson 'my events.jsonl' | join-by serv\t owners.csv --ri\t serv\t | summarize --by tea\t count sum ms",
            serde_json::json!([{"team":"platform","count":4,"sum_ms":76},{"team":"discovery","count":2,"sum_ms":50}]),
        ),
        (
            "from-ndjson 'my events.jsonl' | summarize --ru\t --by serv\t sum ms | get sum_m\t",
            serde_json::json!([20, 35, 40, 15, 16]),
        ),
        (
            "echo '[{\"service\":\"api\"}]' | from-json | get serv\t",
            serde_json::json!(["api"]),
        ),
        (
            "from-json <<< '[{\"code\":200},{\"code\":503}]' | summarize fir\t cod\t las\t cod\t | get last_\t",
            serde_json::json!([503]),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let file = format!("result-{index}.json");
        let transcript = shell.run(&format!("{command} | save {file}"));
        let bytes = fs::read(cwd.join(file))
            .unwrap_or_else(|e| panic!("missing result for {command:?}: {e}, PTY: {transcript:?}"));
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), expected);
    }
    shell.finish();
}

#[test]
fn failed_build_search_reads_real_pty_history_with_physical_scope_and_never_reexecutes() {
    let fixture = Fixture::new();
    let project = fixture.project("project-a");
    let other = fixture.project("project-b");
    let child = project.join("child");
    fs::create_dir(&child).unwrap();
    let alias = fixture.directory.path().join("project-alias");
    std::os::unix::fs::symlink(&child, &alias).unwrap();
    let mut shell = Shell::start(&fixture, &project, "search-session-a");
    shell.run("cargo check");
    shell.run("echo 'failed builds 构建失败'; false");
    shell.run(&format!("cd {}", quote(&child)));
    shell.run("cargo check --workspace");
    shell.run(&format!("cd {}", quote(&other)));
    shell.run("cargo check");
    shell.run("true");
    shell.finish();
    let mut restarted = Shell::start(&fixture, &project, "search-session-b");
    restarted.run("cargo build");
    restarted.run("true");
    let interactive = fixture.directory.path().join("interactive-search.json");
    let transcript = restarted.run(&format!(
        "context search --json 'failed builds' > {}",
        quote(&interactive)
    ));
    restarted.finish();

    let starts = fs::read(&fixture.marker).unwrap();
    assert_eq!(starts, b"started\nstarted\nstarted\nstarted\n");
    let journal_before_search = fs::read(&fixture.journal).unwrap_or_else(|error| {
        panic!("cannot read the PTY execution journal: {error}, PTY output: {transcript:?}")
    });
    let english = fixture.search(&alias, &["--json", "failed builds"]);
    assert_eq!(english["scope"]["kind"], "project");
    assert_eq!(english["scope"]["root"], project.to_str().unwrap());
    assert_eq!(rows(&english).len(), 3);
    assert!(rows(&english)
        .iter()
        .all(|row| Path::new(row["cwd"].as_str().unwrap()).starts_with(&project)));
    let chinese = fixture.search(&child, &["--json", "最近一次构建失败"]);
    let words = fixture.search(&child, &["--json", "failed", "builds"]);
    assert_eq!(ids(&english), ids(&chinese));
    assert_eq!(ids(&english), ids(&words));
    let builtin_output = fs::read(interactive).unwrap_or_else(|error| {
        panic!("cannot read interactive search output: {error}, PTY output: {transcript:?}")
    });
    let from_builtin: Value = serde_json::from_slice(&builtin_output).unwrap();
    assert_eq!(ids(&english), ids(&from_builtin));

    let exact = fixture.search(
        &project,
        &["--json", "--cwd", child.to_str().unwrap(), "failed builds"],
    );
    assert_eq!(exact["scope"]["kind"], "cwd");
    assert_eq!(rows(&exact).len(), 1);
    assert_eq!(exact["scope"]["root"], child.to_str().unwrap());
    assert_eq!(
        rows(&exact)[0]["command_preview"],
        "cargo check --workspace"
    );
    let session = fixture.search(
        &project,
        &["--json", "--session", "search-session-a", "failed builds"],
    );
    assert_eq!(rows(&session).len(), 2);
    assert!(rows(&session)
        .iter()
        .all(|row| row["session_id"] == "search-session-a"));
    let all = fixture.search(&project, &["--json", "--all", "failed builds"]);
    let distinct_references: std::collections::HashSet<_> = rows(&all)
        .iter()
        .map(|row| row["review_ref"].as_str().unwrap())
        .collect();
    assert_eq!(distinct_references.len(), 4);
    assert!(distinct_references
        .iter()
        .any(|reference| reference.starts_with("jsh-exec-v1/search-session-a/")));
    assert!(distinct_references
        .iter()
        .any(|reference| reference.starts_with("jsh-exec-v1/search-session-b/")));
    let human = fixture
        .command(&project)
        .args(["context", "search", "--all", "failed builds"])
        .output()
        .unwrap();
    assert!(human.status.success());
    let human = String::from_utf8(human.stdout).unwrap();
    for reference in &distinct_references {
        assert!(human.contains(&format!("Review {reference}\n")));
    }
    assert_eq!(all["scope"]["kind"], "all");
    assert_eq!(rows(&all).len(), 4);
    let limited = fixture.search(&project, &["--json", "--all", "-n", "1", "failed builds"]);
    assert_eq!(rows(&limited).len(), 1);
    assert_eq!(rows(&limited)[0]["id"], rows(&all)[0]["id"]);
    assert_eq!(rows(&limited)[0]["command_preview"], "cargo build");
    assert_eq!(
        fs::read(&fixture.journal).unwrap(),
        journal_before_search,
        "standalone search wrote to the execution journal"
    );
    assert_eq!(
        fs::read(&fixture.marker).unwrap(),
        starts,
        "search reran a recorded executable"
    );
}
