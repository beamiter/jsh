//! Byte-for-byte Bash 5.2 fixtures for echo options and locale handling.
use std::process::Command;

fn check(locale: &str, options: &[&str], script: &str, expected: &[u8]) {
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .env_clear()
        .env("PATH", "/bin:/usr/bin")
        .env("LANG", locale)
        .arg("--norc")
        .args(options)
        .args(["-c", script])
        .output()
        .expect("run jsh");
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{output:?}"
    );
    assert_eq!(output.stdout, expected, "{script}");
}

#[test]
fn xpg_echo_changes_the_default_and_respects_explicit_flags() {
    check(
        "C",
        &[],
        r#"echo 'a\t'; shopt -s xpg_echo
           echo 'b\t'; echo -enE 'c\t'; echo -E -e 'd\t'
           echo -- -E 'e\t'; echo 'f\c' ignored
           shopt -u xpg_echo; echo 'g\t'"#,
        b"a\\t\nb\t\nc\\td\t\n-- -E e\t\nfg\\t\n",
    );
}

#[test]
fn posix_treats_flags_as_arguments_only_with_xpg_echo() {
    check(
        "C",
        &[],
        r#"set -o posix; echo -n 'a\t'
           shopt -s xpg_echo; echo -n -e -E 'b\t'; builtin echo -E 'c\t'
           set +o posix; command echo -nE 'd\t'; echo 'e\t'"#,
        b"a\\t-n -e -E b\t\n-E c\t\nd\\te\t\n",
    );
}

#[test]
fn startup_xpg_echo_applies_even_to_a_single_command() {
    check("C", &["-O", "xpg_echo"], r"echo 'a\0b\0377'", b"a\0b\xff\n");
    check(
        "C",
        &["-O", "xpg_echo", "+O", "xpg_echo"],
        r"echo 'a\t'",
        b"a\\t\n",
    );
}

#[test]
fn unicode_escapes_use_process_and_command_local_locales() {
    for locale in ["C", "POSIX"] {
        check(
            locale,
            &[],
            r"echo -e '\u41 \u00ff \U000096ea \U0001f422 \xFF \u \U \x'",
            b"A \\u00FF \\u96EA \\U0001F422 \xff \\u \\U \\x\n",
        );
    }
    check(
        "C.UTF-8",
        &[],
        r"shopt -s xpg_echo; LC_CTYPE=POSIX echo '\u96ea'
          LC_ALL=C.UTF-8 LC_CTYPE=C echo '\u96ea'; echo '\U0001f422'",
        "\\u96EA\n雪\n🐢\n".as_bytes(),
    );
}

#[test]
fn xpg_echo_preserves_raw_arguments_with_and_without_flags() {
    check(
        "C",
        &[],
        r#"printf -v x '\377'; shopt -s xpg_echo
           echo -n "$x" '\x80'; set -o posix; echo -E "$x" '\u96ea'"#,
        b"\xff \x80-E \xff \\u96EA\n",
    );
}
