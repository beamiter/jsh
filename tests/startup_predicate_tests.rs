//! Standalone test and [ must agree with the same command in a running shell.
use std::process::{Command, Output};

fn invoke(script: &str, flags: &[&str], args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_jsh"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .args(["--norc"])
        .args(flags)
        .args(["-c", script, "task"])
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn predicates_preserve_status_and_diagnostics_in_both_dispatch_modes() {
    for (script, expected) in [
        ("test", 1),
        ("[ ]", 1),
        ("[ -n ]", 0),
        ("test ''", 1),
        ("test ']'", 0),
        ("[ ']' ]", 0),
        ("[ '$1' = 'a b' ]", 1),
        ("[ \"$1\" = 'a b' ]", 0),
        ("[ \"$2\" -eq 042 ]", 0),
        ("test \"$#\" -gt 2", 1),
        ("test -n \"$0\"", 0),
        ("test -e /dev/null", 0),
        ("test -f /dev/null", 1),
        ("test -t -1", 1),
        ("test -z \"$1\"", 1),
        ("test 2 -lt invalid", 2),
        ("[ 2 -lt invalid ]", 2),
        ("[ -e /dev/null", 2),
        ("test -v OPTIND", 0),
        ("test -v 3", 1),
        ("test -o nounset", 0),
        ("test -R HOME", 1),
        ("test x -a y", 0),
        ("test '!' -o n", 0),
        ("test \"$2\" -eq 42 -a -v OPTIND", 0),
        ("test -n \"$@\" ", 2),
    ] {
        let run = |text: &str| invoke(text, &["-eu"], &["a b", "42"]);
        let direct = run(script);
        let stateful = run(&format!(":; {script}"));
        assert_eq!(direct.status.code(), Some(expected), "{script}: {direct:?}");
        assert_eq!(direct.status, stateful.status, "{script}");
        assert_eq!(direct.stdout, stateful.stdout, "{script}");
        assert_eq!(direct.stderr, stateful.stderr, "{script}");
    }
}

#[test]
fn quoted_positionals_can_require_stateful_test_evaluation() {
    for (script, args, expected) in [
        ("test \"$@\"", &["-v", "OPTIND"][..], 0),
        ("test \"$@\"", &["-o", "pipefail"][..], 0),
        ("test -v \"$@\"", &["2"][..], 1),
        ("[ \"$@\"", &["-v", "1", "]"][..], 0),
        ("test \"$@\"", &["-n", ""][..], 1),
    ] {
        let output = invoke(script, &["-o", "pipefail"], args);
        assert_eq!(output.status.code(), Some(expected), "{args:?}: {output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
    }
    let traced = invoke("test -n x", &["-x"], &[]);
    assert_eq!(traced.stderr, b"+ test -n x\n");
}

#[test]
fn large_environment_preserves_outer_exports_and_unset_variables() {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jsh"));
    cmd.env_clear().env("PATH", "/usr/bin:/bin");
    for i in 0..4096 {
        cmd.env(format!("V_{i}"), i.to_string());
    }
    let script = r#"
export -n V_1024
unset V_2048
export V_4096=added
V_4095=updated
f() {
    # Removing the local export exposes the outer export to child processes.
    local V_0=local
    export -n V_0
    sh -c 'echo "${V_0-unset}/${V_1024-unset}/${V_2048-unset}/$V_4095/$V_4096"'
}
f
sh -c 'echo "$V_0/$V_4095"'
"#;
    let output = cmd.args(["--norc", "-c", script]).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(output.stdout, b"0/unset/unset/updated/added\n0/updated\n");
}

#[test]
fn quoted_scalars_match_stateful_expansion_without_splitting_or_evaluation() {
    use std::os::unix::ffi::OsStrExt;
    let run = |text: &str| {
        Command::new(env!("CARGO_BIN_EXE_jsh"))
            .env_clear()
            .env("PATH", "/bin:/usr/bin")
            .env("MSG", "a b\n*[$(false)]")
            .env("EMPTY", "")
            .env("NUMBER", "42")
            .env("FORMAT", "<%s>\\n")
            .env("BAD", std::ffi::OsStr::from_bytes(b"\xff"))
            .env("MODE", "-v")
            .args(["--norc", "-euo", "pipefail", "-c", text, "task", "", "a b"])
            .output()
            .unwrap()
    };
    let text = r#"printf "$FORMAT" "$MSG:$EMPTY:$0/$1/$2/$#" "$@""#;
    let out = run(text);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(out.stdout, b"<a b\n*[$(false)]::task//a b/2>\n<>\n<a b>\n");
    for text in [
        text,
        r#"echo "$EMPTY$EMPTY" "$MSG""#,
        r#"echo "${NUMBER}0:$20:$2""#,
        r#"printf '%s\n' "$@" "$MSG:$2""#,
        r#"printf '%s\n' "$MSG$MSG$MSG$MSG$MSG$MSG$MSG$MSG$MSG""#,
        r#"test "$NUMBER" -ge 20"#,
        r#"[ "$NUMBER" -eq "$2" ]"#,
        r#"test "$MODE" OPTIND"#,
        r#"test "$MODE" "$@""#,
        r#"printf "$MODE" saved '%s' "$MSG""#,
        r#"echo "$MSG" "$UNSET""#,
        r#"echo "$MSG:$BAD""#,
        r#"echo "$MSG:$9""#,
        r#"echo "$MSG:${item:=changed}:$item""#,
        r#"echo "$MSG:${#NUMBER}:${MSG%% *}""#,
        r#"echo "$MSG:$(printf inside)" "$((NUMBER + 1))""#,
        r#"echo $MSG"#,
        r#"echo "$MSG"; false"#,
        r#"true "${missing:?required}""#,
    ] {
        let direct = run(text);
        let stateful = run(&format!(":; {text}"));
        assert_eq!(direct, stateful, "{text}");
    }
}

#[test]
fn quoted_scalars_cannot_bypass_shell_initialization() {
    let out = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .env_clear()
        .env("SHLVL", "3")
        .env("OPTIND", "4")
        .env("OPTERR", "0")
        .env("IFS", ":")
        .env("LINENO", "200")
        .args([
            "--norc",
            "-c",
            r#"echo "$SHLVL:$OPTIND:$OPTERR:$IFS:$LINENO""#,
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"4:1:1: \t\n:1\n");
}

#[test]
fn large_environment_uses_exact_names_for_raw_and_parsed_commands() {
    let vars: Vec<_> = (0..4096)
        .map(|i| (format!("V_{i}"), format!("item={i}")))
        .collect();
    for text in [
        r#"echo "$V_1:$V_12/$V_4095""#,
        r#"echo "${V_1}:${V_12}/${V_4095}""#,
        r#"set -euo pipefail; echo "$V_1:$V_12/$V_4095""#,
        r#"printf '%s\n' "${V_1}:${V_12}/${V_4095}""#,
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .envs(vars.iter().map(|(k, v)| (k, v)))
            .env("V_1", "  a b\n$HOME * 雪")
            .env("V_12", "")
            .args(["--norc", "-u", "-c", text])
            .output()
            .unwrap();
        assert!(out.status.success(), "{text}: {out:?}");
        assert!(out.stderr.is_empty(), "{text}: {out:?}");
        assert_eq!(
            out.stdout,
            "  a b\n$HOME * 雪:/item=4095\n".as_bytes(),
            "{text}"
        );
    }
}
