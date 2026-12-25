//! Linux exec outcomes recorded with Bash 5.2.37 and 5.3.15. Keep the
//! version-specific assertions independent of the host's installed shell.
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
        ("broken", 126, ""),
    ] {
        let script = format!("trap 'echo exit=$?' EXIT; exec {name} 2>/dev/null; echo unexpected");
        check(dir, ".", &script, status, stdout);
    }
    check(
        dir,
        ".",
        "shopt -s execfail; { trap 'echo child' EXIT; exec broken 2>/dev/null; echo unexpected; } & wait $!; echo status=$?",
        0,
        "status=126\n",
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
    check(dir, ":later", "exec broken 2>/dev/null", 126, "");
    check(
        dir,
        ":later",
        "shopt -s execfail; JSH_EXEC_COMPAT=5.2 exec broken 2>/dev/null; echo first=$?; exec broken 2>/dev/null; echo second=$?",
        0,
        "first=127\nsecond=126\n",
    );
    check(
        dir,
        ".:later",
        "shopt -s execfail; trap 'echo exit=$?' EXIT; exec empty 2>/dev/null; echo survived=$?",
        0,
        "survived=0\nexit=0\n",
    );
}

#[test]
fn missing_interpreter_defaults_to_bash_53_and_supports_52_explicitly() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fixture(dir, "bad", "#! \t./missing -x\n", 0o755);
    fixture(dir, "ok", "#!/bin/sh\nexit 0\n", 0o755);
    fixture(dir, "crlf", "#!./ok\r\n", 0o755);
    symlink("bad", dir.join("link")).unwrap();
    for (name, interpreter) in [
        ("bad", "./missing"),
        ("./link", "./missing"),
        ("crlf", "./ok^M"),
    ] {
        for (level, status) in [(None, 126), (Some("5.3"), 126), (Some("5.2"), 127)] {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_jsh"));
            cmd.args(["--norc", "-c", "exec -c \"$1\"", "probe", name])
                .current_dir(dir)
                .env_clear()
                .env("PATH", ".")
                .env("BASH_COMPAT", "5.2");
            if let Some(value) = level {
                cmd.env("JSH_EXEC_COMPAT", value);
            }
            let result = cmd.output().unwrap();
            assert_eq!(result.status.code(), Some(status), "{cmd:?}: {result:?}");
            let stderr = String::from_utf8_lossy(&result.stderr);
            if status == 126 {
                assert!(
                    stderr.contains(&format!("{interpreter}: bad interpreter")),
                    "{stderr}"
                );
                assert!(!stderr.contains('\r'));
            }
        }
    }
}

#[test]
fn enoent_without_a_readable_shebang_still_means_not_found() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    symlink("missing", dir.join("dangling")).unwrap();
    check(dir, ".", "exec ./missing 2>/dev/null", 127, "");
    check(dir, ".", "exec ./dangling 2>/dev/null", 127, "");
    fixture(dir, "restricted", "#!./missing\n", 0o111);
    // The file can be read by root even with no read bits set.
    let status = if fs::File::open(dir.join("restricted")).is_ok() {
        126
    } else {
        127
    };
    check(dir, ".", "exec restricted 2>/dev/null", status, "");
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

#[test]
fn kernel_format_errors_distinguish_binary_data_from_plain_scripts() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    for data in ["\x7fELFbad", "echo unexpected\0more\n"] {
        fixture(dir, "bad", data, 0o755);
        check(dir, ".", "exec bad 2>/dev/null", 126, "");
        check(
            dir,
            ".",
            "shopt -s execfail; trap 'echo exit=$?' EXIT; exec bad 2>/dev/null; echo after=$?",
            0,
            "after=126\nexit=0\n",
        );
    }
}

#[test]
fn plain_script_uses_jsh_with_the_resolved_path_and_original_operands() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let name = "-plain file";
    fixture(
        dir,
        name,
        r#"[[ $1 == 'first item' ]] || exit 99
printf '<%s><%s><%s><%s><%s><%s>\n' "$0" "$#" "$1" "$2" "$3" "$MARK"
exit 13
"#,
        0o755,
    );
    for (flags, mark) in [("", "present"), ("-c", "")] {
        let script = format!("exec {flags} -- '-plain file' 'first item' '' --");
        let output = format!(
            "<{}><3><first item><><--><{mark}>\n",
            dir.join(name).display()
        );
        check(dir, ".", &script, 13, &output);
    }
}

#[test]
fn unreadable_scripts_are_fatal_even_with_execfail_but_native_code_can_run() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fixture(dir, "empty", "", 0o111);
    // Root and callers with permission overrides can still read this file.
    if fs::File::open(dir.join("empty")).is_err() {
        check(
            dir,
            ".",
            "shopt -s execfail; trap 'echo unexpected' EXIT; exec empty 2>/dev/null; echo survived",
            126,
            "",
        );
    }
    let native = dir.join("native");
    fs::copy("/bin/true", &native).unwrap();
    fs::set_permissions(native, fs::Permissions::from_mode(0o111)).unwrap();
    check(dir, ".", "exec native", 0, "");
}

#[test]
fn plain_script_does_not_lose_non_utf8_operands() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fixture(dir, "plain", r#"printf '%s' "$1""#, 0o755);
    let result = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", r#"printf -v x '\xff'; exec ./plain "$x""#])
        .current_dir(dir)
        .env_clear()
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(result.stdout, b"\xff");
}

#[test]
fn exec_a_sets_script_name_without_changing_path_or_positionals() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    fixture(dir, "plain", r#"printf '<%s>|%s|%s' "$0" "$#" "$1""#, 0o755);
    for (flags, name) in [
        ("-a 'alias one'", "alias one"),
        ("-cla alias", "-alias"),
        ("-a ''", ""),
        ("-a --", "--"),
    ] {
        check(
            dir,
            ".",
            &format!("exec {flags} plain value"),
            0,
            &format!("<{name}>|1|value"),
        );
    }
}
