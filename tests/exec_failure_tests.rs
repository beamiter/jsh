//! Linux exec outcomes recorded with Bash 5.2. A missing shebang interpreter
//! returns 127 there, but can produce 126 on Bash 5.3.
#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::Command;

fn fixture(dir: &Path, name: &str, script: &str, mode: u32) {
    let file = dir.join(name);
    fs::write(&file, script).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(mode)).unwrap();
}

fn check(dir: &Path, path: &str, script: &str, status: i32, stdout: &str) {
    let result = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .current_dir(dir)
        .env_clear()
        .env("PATH", path)
        .env("MARK", "present")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(status), "{script}: {result:?}");
    assert_eq!(result.stdout, stdout.as_bytes(), "{script}: {result:?}");
    assert!(result.stderr.is_empty(), "{script}: {result:?}");
}

#[test]
fn bare_name_only_loses_exit_trap_after_lookup_finds_a_file() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fixture(dir, "denied", "", 0o644);
    fixture(dir, "broken", "#!./missing\n", 0o755);
    fs::create_dir(dir.join("directory")).unwrap();
    symlink("missing", dir.join("dangling")).unwrap();
    for (name, status, stdout) in [
        ("missing", 127, "exit=127\n"),
        ("dangling", 127, "exit=127\n"),
        ("directory", 126, "exit=126\n"),
        ("./directory", 126, ""),
        ("denied", 126, ""),
        ("broken", 127, ""),
    ] {
        let script = format!("trap 'echo exit=$?' EXIT; exec {name} 2>/dev/null; echo unexpected");
        check(dir, ".", &script, status, stdout);
    }
    check(
        dir,
        ".",
        "shopt -s execfail; { trap 'echo child' EXIT; exec broken 2>/dev/null; echo unexpected; } & wait $!; echo status=$?",
        0,
        "status=127\n",
    );
}

#[test]
fn path_search_skips_denied_files_but_stops_at_a_broken_interpreter() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::create_dir(dir.join("later")).unwrap();
    for name in ["denied", "broken", "empty"] {
        fixture(
            dir,
            &format!("later/{name}"),
            "#!/bin/sh\necho later\n",
            0o755,
        );
    }
    fixture(dir, "denied", "", 0o644);
    fixture(dir, "broken", "#!./missing\n", 0o755);
    fixture(dir, "empty", "", 0o755);
    check(dir, ".:later", "exec denied", 0, "later\n");
    check(dir, ":later", "exec broken 2>/dev/null", 127, "");
    check(
        dir,
        ".:later",
        "shopt -s execfail; trap 'echo exit=$?' EXIT; exec empty 2>/dev/null; echo survived=$?",
        0,
        "survived=0\nexit=0\n",
    );
}

#[test]
fn exec_resolves_before_clearing_the_environment_and_preserves_argv_zero() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fs::create_dir(dir.join("tools")).unwrap();
    symlink("/bin/sh", dir.join("tools/probe")).unwrap();
    for (options, expected) in [("-c", "probe:\n"), ("-c -a custom", "custom:\n")] {
        let script = format!(r#"exec {options} probe -c 'echo "$0:$MARK"'"#);
        check(dir, "tools", &script, 0, expected);
    }
    fixture(dir, "local-tool", "#!/bin/sh\necho local\n", 0o755);
    check(dir, "tools", "unset PATH; exec local-tool", 0, "local\n");
    check(dir, "tools", "PATH= exec local-tool", 0, "local\n");
}
