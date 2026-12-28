use std::io::Write;
use std::process::{Command, Output, Stdio};

fn jsh() -> Command {
    Command::new(env!("CARGO_BIN_EXE_jsh"))
}

fn run(args: &[&str]) -> Output {
    jsh().args(args).output().expect("run jsh")
}

fn run_stdin(args: &[&str], input: &str) -> Output {
    let mut child = jsh()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jsh");
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(input.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("wait for jsh")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn help_and_version_are_real_cli_actions() {
    let help = run(&["--help"]);
    assert!(help.status.success());
    assert!(text(&help.stdout).contains("Usage:"));
    assert!(text(&help.stdout).contains("--rcfile"));
    assert!(text(&help.stdout).contains("doctor [--json] [--strict]"));

    let version = run(&["--version"]);
    assert!(version.status.success());
    assert_eq!(text(&version.stdout).trim(), "jsh 0.2.0");
}

fn workspace_command(directory: &std::path::Path) -> Command {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut command = jsh();
    command
        .current_dir(directory)
        .env(
            "JSH_WORKSPACE_JOURNAL_PATH",
            directory.join("validation.jsonl"),
        )
        .env("JSH_WORKSPACE_EXECUTION_ID", "validation-fixture")
        .env("JSH_WORKSPACE_SESSION_ID", "validation-fixture");
    command
}

#[test]
fn ordinary_command_does_not_record_an_execution() {
    let directory = tempfile::tempdir().unwrap();
    let journal = directory.path().join("ordinary.jsonl");
    let output = jsh()
        .env("JSH_EXECUTION_JOURNAL_PATH", &journal)
        .args(["-c", "printf ordinary"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"ordinary");
    assert!(!journal.exists());
}

#[test]
fn workspace_command_records_exact_digest_and_clears_binding_before_nested_shells() {
    use sha2::{Digest, Sha256};
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir(directory.path().join("after")).unwrap();
    let source = "printf '%s,%s,%s|' \"$JSH_WORKSPACE_JOURNAL_PATH\" \"$JSH_WORKSPACE_EXECUTION_ID\" \"$JSH_WORKSPACE_SESSION_ID\"; \"$1\" -c 'printf nested'; cd after; exit 7";
    let output = workspace_command(directory.path())
        .env("JSH_EXECUTION_JOURNAL", "off")
        .args(["-c", source, "fixture", env!("CARGO_BIN_EXE_jsh")])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(7), "{}", text(&output.stderr));
    assert_eq!(output.stdout, b",,|nested");
    let raw = std::fs::read_to_string(directory.path().join("validation.jsonl")).unwrap();
    assert!(!raw.contains("printf"));
    assert!(!raw.contains("nested"));
    let rows: Vec<serde_json::Value> = raw
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["event"], "start");
    assert_eq!(rows[0]["id"], "validation-fixture");
    assert_eq!(rows[0]["session_id"], "validation-fixture");
    assert_eq!(rows[0]["seq"], 1);
    assert_eq!(
        rows[0]["command"],
        format!("sha256:{:x}", Sha256::digest(source.as_bytes()))
    );
    assert_eq!(rows[0]["command_truncated"], false);
    assert_eq!(rows[0]["cwd"], directory.path().to_str().unwrap());
    assert_eq!(rows[1]["event"], "finish");
    assert_eq!(rows[1]["id"], "validation-fixture");
    assert_eq!(rows[1]["exit_code"], 7);
    assert_eq!(
        rows[1]["cwd_after"],
        directory.path().join("after").to_str().unwrap()
    );
}

#[test]
fn workspace_journal_reservation_rejects_replay_and_concurrent_execution() {
    let directory = tempfile::tempdir().unwrap();
    let source = "printf x >> marker";
    let mut first = workspace_command(directory.path())
        .args(["-c", source])
        .spawn()
        .unwrap();
    let mut second = workspace_command(directory.path())
        .args(["-c", source])
        .spawn()
        .unwrap();
    let mut statuses = [
        first.wait().unwrap().code().unwrap(),
        second.wait().unwrap().code().unwrap(),
    ];
    statuses.sort();
    assert_eq!(statuses, [0, 74]);
    let journal = directory.path().join("validation.jsonl");
    let before = std::fs::read(&journal).unwrap();
    let replay = workspace_command(directory.path())
        .args(["-c", source])
        .output()
        .unwrap();
    assert_eq!(replay.status.code(), Some(74));
    assert_eq!(std::fs::read(journal).unwrap(), before);
    assert_eq!(
        std::fs::read(directory.path().join("marker")).unwrap(),
        b"x"
    );
}

#[test]
fn invalid_workspace_binding_and_nonexecuting_modes_cannot_execute() {
    let directory = tempfile::tempdir().unwrap();
    for mode in [
        vec!["-n", "-c", "printf x > marker"],
        vec!["--help"],
        vec!["research", "--help"],
        vec!["--jsh-internal-agent-child", "printf x > marker"],
        vec!["--jsh-internal-model-request"],
    ] {
        let output = workspace_command(directory.path())
            .args(mode)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(74));
    }
    let incomplete = workspace_command(directory.path())
        .env_remove("JSH_WORKSPACE_SESSION_ID")
        .args(["-c", "printf x > marker"])
        .output()
        .unwrap();
    assert_eq!(incomplete.status.code(), Some(74));
    for (key, value) in [
        ("JSH_WORKSPACE_JOURNAL_PATH", "relative.jsonl"),
        ("JSH_WORKSPACE_SESSION_ID", "different"),
        (
            "JSH_WORKSPACE_EXECUTION_ID",
            "sensitive-invalid\nidentifier",
        ),
    ] {
        let output = workspace_command(directory.path())
            .env(key, value)
            .args(["-c", "printf x > marker"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(74));
        assert!(!text(&output.stderr).contains(value));
    }
    assert!(!directory.path().join("marker").exists());
    assert!(!directory.path().join("validation.jsonl").exists());
}

#[test]
fn replacing_workspace_shell_with_exec_leaves_only_start_evidence() {
    let directory = tempfile::tempdir().unwrap();
    let output = workspace_command(directory.path())
        .args(["-c", "exec /bin/sh -c 'exit 0'"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let raw = std::fs::read_to_string(directory.path().join("validation.jsonl")).unwrap();
    let rows: Vec<serde_json::Value> = raw
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["event"], "start");
}

#[test]
fn workspace_journal_rejects_a_preexisting_symlink_without_running_the_command() {
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let victim = directory.path().join("victim");
    std::fs::write(&victim, b"keep this file").unwrap();
    symlink(&victim, directory.path().join("validation.jsonl")).unwrap();
    let output = workspace_command(directory.path())
        .args(["-c", "printf x > marker"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(74));
    assert_eq!(std::fs::read(victim).unwrap(), b"keep this file");
    assert!(!directory.path().join("marker").exists());
}

#[test]
fn workspace_finish_write_failure_returns_74_and_keeps_the_recipe_private() {
    let directory = tempfile::tempdir().unwrap();
    let journal = directory.path().join("validation.jsonl");
    let source = "printf private-fixture-output; chmod 777 \"$1\"";
    let output = workspace_command(directory.path())
        .args(["-c", source, "fixture", journal.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(74));
    assert_eq!(output.stdout, b"private-fixture-output");
    assert!(text(&output.stderr).contains("Workspace Finish"));
    assert!(!text(&output.stderr).contains(journal.to_str().unwrap()));
    let raw = std::fs::read_to_string(journal).unwrap();
    assert_eq!(raw.lines().count(), 1);
    assert!(!raw.contains("private-fixture-output"));
    assert!(!raw.contains("chmod"));
}

#[test]
fn doctor_supports_human_and_machine_readable_diagnostics() {
    let human = run(&["doctor"]);
    assert!(human.status.success(), "{}", text(&human.stderr));
    assert!(text(&human.stdout).contains("jsh doctor 0.2.0"));
    assert!(text(&human.stdout).contains("Summary:"));

    let machine = run(&["doctor", "--json"]);
    assert!(machine.status.success(), "{}", text(&machine.stderr));
    let report: serde_json::Value =
        serde_json::from_slice(&machine.stdout).expect("doctor JSON report");
    assert_eq!(report["ok"], true);
    assert_eq!(report["schema_version"], 1);
    assert_eq!(report["kind"], "doctor");
    assert!(report["healthy"].is_boolean());
    assert!(report["checks"]
        .as_array()
        .is_some_and(|checks| !checks.is_empty()));

    let invalid = run(&["doctor", "--json", "--unknown"]);
    assert_eq!(invalid.status.code(), Some(2));
    let error: serde_json::Value =
        serde_json::from_slice(&invalid.stderr).expect("doctor JSON error");
    assert_eq!(error["error"]["kind"], "usage");
}

#[test]
fn doctor_strict_and_rcfile_are_ci_friendly() {
    let missing = run(&[
        "doctor",
        "--strict",
        "--json",
        "--rcfile=/definitely/missing/jsh-doctor-rc",
    ]);
    assert_eq!(missing.status.code(), Some(1));
    let report: serde_json::Value =
        serde_json::from_slice(&missing.stdout).expect("strict doctor JSON");
    assert_eq!(report["healthy"], false);
    assert!(report["summary"]["warnings"].as_u64().unwrap_or(0) >= 1);

    let home = tempfile::tempdir().expect("doctor home");
    let rcfile = home.path().join("custom.jsh");
    std::fs::write(&rcfile, "export JSH_DOCTOR_FIXTURE=1\n").expect("write rcfile");
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .env("HOME", home.path())
        .env("XDG_STATE_HOME", home.path().join("state"))
        .args([
            "doctor",
            "--strict",
            "--json",
            &format!("--rcfile={}", rcfile.display()),
        ])
        .output()
        .expect("diagnose custom rcfile");
    assert!(output.status.success(), "{}", text(&output.stderr));
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("custom rcfile report");
    assert!(report["checks"].as_array().unwrap().iter().any(|check| {
        check["name"] == "startup.file"
            && check["level"] == "pass"
            && check["message"]
                .as_str()
                .is_some_and(|message| message.contains("startup file is readable and bounded"))
    }));
}

#[cfg(unix)]
#[test]
fn doctor_reports_unsafe_persistence_entries_without_following_them() {
    use std::os::unix::fs::symlink;

    let home = tempfile::tempdir().expect("doctor home");
    let victim = home.path().join("victim");
    std::fs::write(&victim, "must remain untouched").expect("victim");
    symlink(&victim, home.path().join(".jsh_history")).expect("history symlink");

    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .env("HOME", home.path())
        .env("XDG_STATE_HOME", home.path().join("state"))
        .args(["doctor", "--strict", "--json"])
        .output()
        .expect("diagnose unsafe persistence");
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "must remain untouched"
    );
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("persistence report");
    assert!(report["checks"].as_array().unwrap().iter().any(|check| {
        check["name"] == "persistence.integrity"
            && check["level"] == "warn"
            && check["message"]
                .as_str()
                .is_some_and(|message| message.contains(".jsh_history is a symlink"))
    }));
}

#[test]
fn long_options_accept_equals_and_reject_duplicate_single_values() {
    let output = run(&[
        "--command=printf '%s|%s\\n' \"$0\" \"$1\"",
        "worker",
        "value",
    ]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout).trim(), "worker|value");

    for args in [
        vec!["--rcfile=one", "--rcfile", "two"],
        vec!["--session=one", "--session", "two"],
    ] {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(2));
        assert!(text(&output.stderr).contains("may only be specified once"));
    }
}

#[test]
fn doctor_json_never_echoes_credentials_or_helper_side_channel_warnings() {
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["doctor", "--json"])
        .env("JSH_AI_PROVIDER", "openai")
        .env("OPENAI_API_KEY", "jsh-doctor-secret-must-not-leak")
        .env("JSH_HELPER_BASH", "/not/a/trusted/bash")
        .output()
        .expect("run doctor with invalid environment");
    assert!(output.status.success());
    assert!(output.stderr.is_empty(), "{}", text(&output.stderr));
    let report = text(&output.stdout);
    assert!(!report.contains("jsh-doctor-secret-must-not-leak"));
    assert!(!report.contains("/not/a/trusted/bash"));
    let value: serde_json::Value = serde_json::from_str(&report).expect("doctor JSON report");
    assert_eq!(value["kind"], "doctor");
    assert!(value["summary"]["warnings"].as_u64().unwrap_or(0) >= 1);
}

#[cfg(feature = "ai")]
#[test]
fn doctor_rejects_exact_transport_values_without_echoing_credentials() {
    let cases = [
        ("JSH_AI_MODEL", " gpt-4o-mini"),
        ("JSH_AI_BASE_URL", "https://2130706433/v1"),
        ("OPENAI_API_KEY", "doctor secret must-not-leak"),
    ];
    for (name, value) in cases {
        let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["doctor", "--json"])
            .env("JSH_AI_PROVIDER", "openai")
            .env("OPENAI_API_KEY", "safe-doctor-key")
            .env(name, value)
            .output()
            .expect("run doctor with invalid AI transport configuration");
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert!(output.stderr.is_empty(), "{}", text(&output.stderr));
        let rendered = text(&output.stdout);
        assert!(!rendered.contains(value), "doctor echoed invalid value");
        let report: serde_json::Value =
            serde_json::from_str(&rendered).expect("doctor JSON report");
        let check = report["checks"]
            .as_array()
            .and_then(|checks| {
                checks
                    .iter()
                    .find(|check| check["name"] == "ai.configuration")
            })
            .expect("AI configuration diagnostic");
        assert_eq!(check["level"], "warn");
        assert!(check["message"]
            .as_str()
            .is_some_and(|message| message.contains("invalid")));
    }
}

#[cfg(feature = "ai")]
#[test]
fn doctor_reports_agent_capability_errors_without_echoing_peer_tokens() {
    let cases = [
        (
            "not-a-token-jsh-peer-secret-must-not-leak",
            "malformed or unsupported",
        ),
        (
            "jagent-agent/1;protocols=text;delivery=complete",
            "unsupported",
        ),
    ];
    for (peer, category) in cases {
        let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["doctor", "--json"])
            .env("JSH_AI_PROVIDER", "ollama")
            .env("JSH_AGENT_PROTOCOL", "native-tools")
            .env("JSH_AGENT_PEER_CAPABILITIES", peer)
            .output()
            .expect("run doctor with invalid Agent negotiation");
        assert!(output.status.success(), "{}", text(&output.stderr));
        assert!(output.stderr.is_empty(), "{}", text(&output.stderr));
        let rendered = text(&output.stdout);
        assert!(!rendered.contains(peer), "doctor echoed peer token");
        let report: serde_json::Value =
            serde_json::from_str(&rendered).expect("doctor JSON report");
        let check = report["checks"]
            .as_array()
            .and_then(|checks| {
                checks
                    .iter()
                    .find(|check| check["name"] == "ai.agent_protocol")
            })
            .expect("Agent protocol diagnostic");
        assert_eq!(check["level"], "warn");
        assert!(check["message"]
            .as_str()
            .is_some_and(|message| message.contains(category)));
    }
}

#[test]
fn malformed_cli_exits_two_with_a_diagnostic() {
    for args in [vec!["--unknown"], vec!["-c"], vec!["--rcfile"]] {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(2), "args: {args:?}");
        assert!(!output.stderr.is_empty(), "args: {args:?}");
        assert!(text(&output.stderr).contains("jsh:"), "args: {args:?}");
    }
}

#[test]
fn command_mode_assigns_arg0_and_positionals_like_bash() {
    let output = run(&[
        "-c",
        "printf '%s|%s|%s|%s\\n' \"$0\" \"$1\" \"$2\" \"$#\"",
        "worker",
        "one",
        "two",
    ]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout).trim(), "worker|one|two|2");
}

#[test]
fn default_arg0_preserves_the_invoked_path_for_command_and_stdin() {
    use std::os::unix::process::CommandExt;

    let code = r#"printf '<%s>\n' "$0""#;
    let input = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(input.path(), code).unwrap();
    for name in ["./tools/jsh", "/path with spaces/worker", "alias", ""] {
        for args in [
            &["-c", code][..],
            &["-c", "--", code],
            &["-s"],
            &["--stdin"],
            &[],
        ] {
            let out = jsh()
                .arg0(name)
                .args(args)
                .stdin(std::fs::File::open(input.path()).unwrap())
                .output()
                .unwrap();
            assert!(
                out.status.success() && out.stderr.is_empty(),
                "{args:?}: {out:?}"
            );
            assert_eq!(text(&out.stdout), format!("<{name}>\n"), "{args:?}");
        }
    }
    let out = jsh()
        .arg0("./bin/jsh")
        .args(["-c", code, "override"])
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"<override>\n");
    let dir = tempfile::tempdir().unwrap();
    let out = workspace_command(dir.path())
        .arg0("./bin/jsh")
        .args(["-c", code])
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"<jsh>\n");
}

#[test]
fn script_mode_uses_path_as_arg0() {
    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("args.jsh");
    std::fs::write(&script, "printf '%s|%s|%s\\n' \"$0\" \"$1\" \"$#\"\n").expect("write script");

    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .arg(&script)
        .arg("one")
        .output()
        .expect("run script");
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout).trim(),
        format!("{}|one|1", script.display())
    );
}

#[test]
fn syntax_check_does_not_execute() {
    let dir = tempfile::tempdir().expect("tempdir");
    let marker = dir.path().join("must-not-exist");
    let command = format!("echo touched > {}", marker.display());

    let output = run(&["--check", "-c", &command]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(!marker.exists());

    let invalid = run(&["--check", "-c", "if true"]);
    assert_eq!(invalid.status.code(), Some(2));
    assert!(text(&invalid.stderr).contains("incomplete"));
}

#[test]
fn stdin_mode_propagates_status_and_skips_interactive_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(".bashrc"), "export JSH_RC_WAS_LOADED=yes\n")
        .expect("write bashrc");

    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .env("HOME", dir.path())
        .arg("-s")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            child
                .stdin
                .as_mut()
                .expect("stdin")
                .write_all(b"echo ${JSH_RC_WAS_LOADED:-no}; false\n")?;
            child.wait_with_output()
        })
        .expect("run stdin mode");

    assert_eq!(text(&output.stdout).trim(), "no");
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn noninteractive_cd_does_not_mutate_the_frecency_database() {
    let home = tempfile::tempdir().expect("temp home");
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .env("HOME", home.path())
        .args(["-c", "cd /; pwd"])
        .output()
        .expect("run noninteractive cd");
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout).trim(), "/");
    assert!(!home.path().join(".jsh_z").exists());
}

#[test]
fn explicit_exit_status_reaches_the_parent_process() {
    let output = run_stdin(&[], "exit 7\n");
    assert_eq!(output.status.code(), Some(7));
}

#[test]
fn non_utf8_process_environment_is_inherited_without_breaking_startup() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::process::CommandExt;

    let output = jsh()
        .arg0(OsStr::from_bytes(b"jsh-\xff"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("JSH_TEST_TEXT", "present")
        .env("JSH_TEST_RAW", OsStr::from_bytes(b"a\xffb"))
        .env(OsStr::from_bytes(b"JSH_TEST_NAME_\xfe"), "value")
        .args(["--norc", "-c", "echo \"$JSH_TEST_TEXT\"; env"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert!(output.stdout.starts_with(b"present\n"));
    let lines: Vec<_> = output.stdout.split(|byte| *byte == b'\n').collect();
    assert!(lines.contains(&b"JSH_TEST_RAW=a\xffb".as_slice()));
    assert!(lines.contains(&b"JSH_TEST_NAME_\xfe=value".as_slice()));
}

#[test]
fn startup_flags_apply_before_command_script_or_stdin_without_consuming_positionals() {
    let out = run(&[
        "-euo",
        "pipefail",
        "-c",
        r#"printf '<%s>\n' "$0" "$@"; false | true; echo unreachable"#,
        "task",
        "-u",
        "--",
        "second arg",
    ]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(out.stdout, b"<task>\n<-u>\n<-->\n<second arg>\n");
    assert!(out.stderr.is_empty(), "{out:?}");

    let out = run(&[
        "-o",
        "nounset",
        "-ec",
        "printf '%s' \"$missing\"; echo unreachable",
    ]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(text(&out.stderr).contains("missing"), "{out:?}");
    let out = run(&[
        "-eu",
        "+u",
        "-o",
        "pipefail",
        "+o",
        "pipefail",
        "-c",
        r#"false | true; printf 'ok%s' "$missing""#,
    ]);
    assert_eq!(out.stdout, b"ok", "{out:?}");
    assert!(out.status.success() && out.stderr.is_empty());

    let out = run_stdin(
        &["-seu", "--", "-e"],
        "printf '%s\\n' \"$1\"; false; echo unreachable\n",
    );
    assert_eq!(out.stdout, b"-e\n");
    assert_eq!(out.status.code(), Some(1));
    let out = run_stdin(&["-e"], "false; echo unreachable\n");
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("-script"),
        "printf '%s\\n' \"$1\"; false; echo unreachable",
    )
    .unwrap();
    let out = jsh()
        .current_dir(dir.path())
        .args(["-e", "--", "-script", "-x"])
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"-x\n", "{out:?}");
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stderr.is_empty());
}

#[test]
fn startup_flags_preserve_syntax_checks_and_cannot_alter_workspace_commands() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        vec!["-e", "-o", "bogus", "-c", "echo bad > marker"],
        vec!["-eou", "-c", "echo bad > marker"],
        vec!["-o"],
        vec!["-n", "-ec"],
        vec!["-n", "+o", "noexec", "-c", "echo bad > marker"],
        vec!["-ec", "if true"],
    ] {
        let out = jsh().current_dir(dir.path()).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(!out.stderr.is_empty());
    }
    for args in [
        vec!["-nexc", "echo bad > marker"],
        vec!["-o", "noexec", "-ec", "echo bad > marker"],
    ] {
        let out = jsh().current_dir(dir.path()).args(args).output().unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    }
    let out = workspace_command(dir.path())
        .args(["-ec", "echo bad > marker"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(74));
    assert!(!dir.path().join("marker").exists());
    assert!(!dir.path().join("validation.jsonl").exists());
}

#[test]
fn strict_single_commands_match_full_script_dispatch() {
    let json = r#"{"n":3,"n":7,"ok":1}
{"n":1,"ok":0}
"#;
    for (code, input) in [
        ("false", ""),
        ("printf '%s\\n' \"$@\"", ""),
        ("printf '%d' nope", ""),
        ("printf '%s' \"$2\"", ""),
        ("echo \"$-\"", ""),
        ("false | true", ""),
        ("from-ndjson --strict | math sum n", json),
        ("from-ndjson --strict | where ok -gt 0 | math sum n", json),
        ("from-ndjson --strict | math sum n", "{\"n\":7}\n{\n"),
        ("from-csv | math sum n", "n\n1\n2\n"),
        ("from-json --stream | count", "[1,2]"),
    ] {
        let execute = |source: &str| {
            run_stdin(
                &["--norc", "-euo", "pipefail", "-c", source, "job", "a b"],
                input,
            )
        };
        assert_eq!(execute(code), execute(&format!(":; {code}")), "{code}");
    }
    let out = run(&["-euo", "pipefail", "-xc", "echo traced"]);
    assert_eq!(out.stdout, b"traced\n");
    assert!(text(&out.stderr).contains("+ echo traced"));
}

#[test]
fn inline_builtins_agree_with_regular_dispatch_including_failures() {
    for script in [
        ":",
        "true extra",
        "   true\targ --flag=ok  ;",
        "echo abc ./path -3 a=b 7:8\n",
        "echo   -n\tfirst\tsecond",
        "echo x\necho y",
        "echo x; echo y",
        "echo x # comment",
        "echo x | tr x y",
        "echo a&& echo b",
        "echo +-{1,2}",
        "echo ok $(printf next)",
        "true   # trailing comment",
        "false",
        "false # ignored ; true",
        "echo",
        "printf",
        "echo -ne 'hi\\t' 中",
        "echo '' \"a b\" c\\ d",
        "printf '%s=%d\\n' first 1 second 2",
        "printf '%d' invalid",
        "printf 'before%Z'",
        "printf -v result '%s' ok",
        "printf -- '-%s' abc",
        "printf '%s' \"$1\"",
        "! false",
        "echo before && false",
        "printf '%s' {one,two}",
        "echo \"$SHLVL\"",
    ] {
        let command = |code: &str| {
            jsh()
                .args(["--norc", "-c", code, "name", "a b"])
                .env("SHLVL", "2")
                .output()
                .unwrap()
        };
        let standalone = command(script);
        let regular = command(&format!(":; {script}"));
        assert_eq!(standalone, regular, "{script}");
    }
    let out = jsh()
        .env("SHLVL", "999")
        .args(["-c", "true"])
        .output()
        .unwrap();
    assert!(
        text(&out.stderr).contains("shell level (1000) too high"),
        "{out:?}"
    );
    let out = run(&["-xc", "echo traced"]);
    assert_eq!(out.stdout, b"traced\n");
    assert!(text(&out.stderr).contains("echo traced"), "{out:?}");
}

#[test]
fn inline_builtins_preserve_substitutions_redirections_and_late_syntax_errors() {
    let dir = tempfile::tempdir().unwrap();
    let command = |code: &str| {
        jsh()
            .current_dir(dir.path())
            .args(["-c", code])
            .output()
            .unwrap()
    };
    let out = command(r#"true "$(echo expanded > marker)""#);
    assert!(out.status.success());
    assert_eq!(
        std::fs::read(dir.path().join("marker")).unwrap(),
        b"expanded\n"
    );
    let out = command("echo redirected > marker");
    assert!(out.stdout.is_empty() && out.status.success());
    assert_eq!(
        std::fs::read(dir.path().join("marker")).unwrap(),
        b"redirected\n"
    );
    let out = command("echo never; if");
    assert!(out.stdout.is_empty());
    assert_eq!(out.status.code(), Some(2));
    let out = command("echo m*");
    assert_eq!(out.stdout, b"marker\n");
}

#[test]
fn syntax_checks_find_the_same_script_on_path_without_executing_it() {
    let scripts = tempfile::tempdir().unwrap();
    let working = tempfile::tempdir().unwrap();
    let path = scripts.path().join("task");
    let check = || {
        jsh()
            .current_dir(working.path())
            .env("PATH", scripts.path())
            .args(["-en", "task"])
            .output()
            .unwrap()
    };
    std::fs::write(&path, "echo never > marker").unwrap();
    assert!(check().status.success());
    assert!(!working.path().join("marker").exists());
    std::fs::write(&path, "if true").unwrap();
    assert_eq!(check().status.code(), Some(2));
    std::fs::write(working.path().join("task"), ":").unwrap();
    assert!(check().status.success());
}

#[test]
fn startup_options_control_globs_clobbering_and_export() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("item"), "untouched").unwrap();
    let out = jsh()
        .current_dir(dir.path())
        .args([
            "-afCETc",
            r#"printf '%s\n' i*; JSH_EXAMPLE=exported; printenv JSH_EXAMPLE; echo replaced > item"#,
        ])
        .output()
        .unwrap();
    assert_eq!(out.stdout, b"i*\nexported\n", "{out:?}");
    assert!(!out.status.success());
    assert_eq!(
        std::fs::read(dir.path().join("item")).unwrap(),
        b"untouched"
    );
}

#[test]
fn named_shopt_startup_changes_apply_before_execution_in_argument_order() {
    let script = r#"printf 'good\n' | read result; set -- missing-glob*; echo "$result:$#""#;
    let dir = tempfile::tempdir().unwrap();
    let command = jsh()
        .current_dir(dir.path())
        .args(["-O", "lastpipe", "-cO", "nullglob", script])
        .output()
        .unwrap();
    assert!(command.status.success(), "{command:?}");
    assert_eq!(command.stdout, b"good:0\n");
    assert!(command.stderr.is_empty());

    let stdin = run_stdin(
        &["-sO", "nullglob", "+O", "nullglob", "--", "-O"],
        "shopt -q nullglob; echo \"$?:$1\"\n",
    );
    assert_eq!(stdin.stdout, b"1:-O\n");

    let path = dir.path().join("script");
    std::fs::write(&path, "shopt -q globstar; echo status:$?").unwrap();
    let script = jsh().args(["+O", "globstar"]).arg(path).output().unwrap();
    assert_eq!(script.stdout, b"status:1\n");

    let flags = run(&["-O", "extdebug", "+T", "-c", "echo $-"]);
    assert_eq!(flags.stdout, b"hBETc\n");
    let flags = run(&["+O", "extdebug", "-ET", "-c", "echo $-"]);
    assert_eq!(flags.stdout, b"hBc\n");
}

#[test]
fn invalid_startup_shopts_do_not_execute_the_command() {
    for args in [
        &["-O"][..],
        &["+O"],
        &["-O", "not_a_shopt", "-c", "echo unexpected"],
        &["+O", "pipefail", "-c", "echo unexpected"],
        &["-O", "restricted_shell", "-c", "echo unexpected"],
    ] {
        let output = run(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty());
        assert!(!output.stderr.is_empty());
    }
}

#[test]
fn option_letters_distinguish_invocation_modes_and_survive_set() {
    let command = run(&["-aefuxCETc", r#"echo "$-"; set +x; echo "$-""#]);
    assert_eq!(command.stdout, b"aefhuxBCETc\naefhuBCETc\n");
    let stdin = run_stdin(&["-eus"], "echo \"$-\"\n");
    assert_eq!(stdin.stdout, b"ehuBs\n");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("options");
    std::fs::write(&path, "echo \"$-\"").unwrap();
    let script = jsh().arg("-eu").arg(path).output().unwrap();
    assert_eq!(script.stdout, b"ehuB\n");
}

#[test]
fn short_input_selectors_accept_startup_options_until_the_first_operand() {
    let script = r#"printf '<%s>\n' "$-" "$#" "$@"; false; echo reached"#;
    for args in [
        &["-s", "-e", "--", "-u", "--", "two words"][..],
        &["-se", "-", "-u", "--", "two words"],
        &["-es", "-s", "--", "-u", "--", "two words"],
        &["-s", "+", "+", "-e", "--", "-u", "--", "two words"],
    ] {
        let out = run_stdin(args, script);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
        assert_eq!(out.stdout, b"<ehBs>\n<3>\n<-u>\n<-->\n<two words>\n");
        assert!(out.stderr.is_empty(), "{args:?}: {out:?}");
    }
    let out = run_stdin(&["-s", "-e", "+e", "arg", "-e", "--"], script);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"<hBs>\n<3>\n<arg>\n<-e>\n<-->\nreached\n");

    let script = r#"printf '<%s>\n' "$-" "$0" "$@"; false | true; echo unreachable"#;
    for flags in [
        &["-c", "-e", "-o", "pipefail", "--"][..],
        &["-eco", "pipefail", "-"],
        &["-c", "+", "-o", "pipefail", "+", "-e", "--"],
        &["-o", "pipefail", "-c", "-ec"],
    ] {
        let out = jsh()
            .args(flags)
            .args([script, "-u", "-e", "--"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{flags:?}: {out:?}");
        assert_eq!(out.stdout, b"<ehBc>\n<-u>\n<-e>\n<-->\n");
        assert!(out.stderr.is_empty(), "{flags:?}: {out:?}");
    }
    for flags in [&["-cs"][..], &["-sc"], &["-c", "-s"], &["-s", "-c"]] {
        let out = jsh()
            .args(flags)
            .args(["--", "echo \"$-:$0:$1\"", "--", "-e"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{flags:?}: {out:?}");
        assert_eq!(out.stdout, b"hBcs:--:-e\n");
    }
}

#[test]
fn option_boundaries_protect_literals_syntax_checks_and_workspace_commands() {
    let dir = tempfile::tempdir().unwrap();
    let marker = "echo touched > marker";
    for flags in [
        &["-c", "-n", "--", marker][..],
        &["-c", "-o", "noexec", marker],
    ] {
        let out = jsh().current_dir(dir.path()).args(flags).output().unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    }
    for flags in [
        &["-c", "--"][..],
        &["-s", "-z"],
        &["-c", "-eo", "bogus", marker],
    ] {
        let out = jsh().current_dir(dir.path()).args(flags).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{flags:?}: {out:?}");
    }
    // An option-like literal must not shift a positional into executable code.
    let ordinary = jsh()
        .current_dir(dir.path())
        .env("PATH", "")
        .args(["--command", "--", marker])
        .output()
        .unwrap();
    assert_eq!(ordinary.status.code(), Some(127), "{ordinary:?}");
    let supervised = workspace_command(dir.path())
        .env("PATH", "")
        .args(["-c", "--", marker])
        .output()
        .unwrap();
    assert_eq!(supervised.status.code(), Some(127), "{supervised:?}");
    assert!(!dir.path().join("marker").exists());
    let stdin = run_stdin(&["--stdin", "-e", "arg"], "echo \"$-:$1:$2\"");
    assert_eq!(stdin.stdout, b"hBs:-e:arg\n");
}

#[test]
fn quoted_positionals_and_regular_dispatch_agree_across_input_modes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("probe");
    let path = path.to_str().unwrap();
    for source in [
        "# comment only",
        r#"printf '<%s>\n' 'first item' ''"#,
        "printf '<%s>\n' 'first item' ''",
        r#"echo 'a; b' "c d" '雪' '$(false)' '#'"#,
        r#"echo hello"$1" end"#,
        r#"echo "$LINENO" "$#" "$1""#,
        r#"echo before > /dev/null"#,
        r#"echo 'valid'; if"#,
        r#"echo 'incomplete"#,
        r#"printf '<%s>\n' "$#" "$@""#,
        r#"printf -- '<%s>\n' "$@""#,
        r#"echo "$@""#,
        r#"printf '<%s>\n' "$0" "$1" "$2" "$3" "${10}" "$@""#,
        r#"echo "$@" "$@" "$#""#,
        r#"echo "$1" "${10}" "${999:-fallback}""#,
        r#"echo "$@" "$1$2" "pre${3}post""#,
        r#"printf '%s\n' "$@"; if"#,
        r#"false "$@""#,
    ] {
        for args in [
            &[][..],
            &["", "a b", "*", "--", "-e", "6", "7", "8", "9", "中"],
        ] {
            let command = |code: &str| {
                jsh()
                    .args(["-c", "--", code, "--"])
                    .args(args)
                    .output()
                    .unwrap()
            };
            let stdin = |code: &str| run_stdin(&[&["-s", "--"][..], args].concat(), code);
            let script = |code: &str| {
                std::fs::write(path, format!("#!/usr/bin/env jsh\n{code}\n")).unwrap();
                jsh().arg(path).args(args).output().unwrap()
            };
            let regular = format!(":; {source}");
            assert_eq!(command(source), command(&regular), "command {source}");
            assert_eq!(stdin(source), stdin(&regular), "stdin {source}");
            assert_eq!(script(source), script(&regular), "script {source}");
        }
    }
    std::fs::write(path, ":").unwrap();
    for args in [["-s"].as_slice(), &[path]] {
        let out = jsh().env("SHLVL", "999").args(args).output().unwrap();
        assert!(
            text(&out.stderr).contains("shell level (1000) too high"),
            "{out:?}"
        );
    }
}

#[test]
fn plain_builtin_candidates_keep_trailing_syntax_errors() {
    for script in [
        "true;;",
        "echo never\\",
        "echo no\n;",
        "echo x &&",
        "true 'open",
        "echo x >",
    ] {
        let out = run(&["--norc", "-c", script]);
        assert_eq!(out.status.code(), Some(2), "{script:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{script:?}: {out:?}");
    }
}

#[test]
fn pipeline_traces_are_complete_lines_in_any_order() {
    let code = std::iter::repeat_n("true | false | echo ok", 16)
        .collect::<Vec<_>>()
        .join("\n");
    let out = jsh()
        .env_remove("PS4")
        .args(["-xc", &code])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"ok\n".repeat(16));
    let trace = text(&out.stderr);
    let mut lines: Vec<_> = trace.lines().collect();
    lines.sort_unstable();
    assert_eq!(
        lines,
        [["+ echo ok"; 16], ["+ false"; 16], ["+ true"; 16]].concat()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn full_trace_destination_does_not_abort_dispatch() {
    for (code, status) in [
        ("true", 0),
        ("false", 1),
        ("x=ok", 0),
        ("(( 6 / 2 ))", 0),
        ("[[ a == b ]]", 1),
    ] {
        let sink = std::fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap();
        let result = jsh().args(["-xc", code]).stderr(sink).status().unwrap();
        assert_eq!(result.code(), Some(status), "{code}");
    }
}
