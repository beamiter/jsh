//! Bash 5.2 treats input as bytes in the C and POSIX locales. Check the
//! scalar values and the bytes left on the descriptor without decoding them.
use std::io::{Seek, Write};
use std::process::{Command, Stdio};

fn check(script: &str, input: &[u8], expected: &[u8]) {
    for pipe in [false, true] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_jsh"));
        command
            .args(["--norc", "-c", script])
            .env_clear()
            .env("PATH", "/bin:/usr/bin")
            .env("LANG", "C.UTF-8")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = if pipe {
            let mut child = command.stdin(Stdio::piped()).spawn().unwrap();
            child.stdin.take().unwrap().write_all(input).unwrap();
            child
        } else {
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(input).unwrap();
            file.rewind().unwrap();
            command.stdin(file).spawn().unwrap()
        };
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success() && out.stderr.is_empty(),
            "{script}: {out:?}"
        );
        assert_eq!(out.stdout, expected, "pipe={pipe} {script}");
    }
}

#[test]
fn counted_reads_stop_at_byte_boundaries_and_restore_the_locale() {
    check(
        r#"LC_ALL=C read -rn1 a; LC_ALL=C read -r b; printf '<%s><%s>' "$a" "$b""#,
        "雪x\n".as_bytes(),
        b"<\xe9><\x9b\xaax>",
    );
    check(
        r#"LC_CTYPE=POSIX read -rN2 a; printf '%s:<%s>' "$?" "$a"; cat"#,
        "雪x\n".as_bytes(),
        b"0:<\xe9\x9b>\xaax\n",
    );
    check(
        r#"LC_ALL=C read -rN1 a; read -rN1 b; printf '<%s><%s>' "$a" "$b""#,
        b"\xff\xe9\x9b\xaa",
        b"<\xff><\xe9\x9b\xaa>",
    );
    check(
        r#"LC_ALL=C read -rN16; printf '%s:<%s>' "$?" "$REPLY"; cat"#,
        "123456789012345雪tail".as_bytes(),
        b"0:<123456789012345\xe9>\x9b\xaatail",
    );
}

#[test]
fn delimiters_splits_escapes_and_partial_lines_keep_scalar_bytes() {
    check(
        r#"LC_ALL=C read -rd雪 a; LC_ALL=C read -r b; printf '<%s><%s>' "$a" "$b""#,
        "前雪后\n".as_bytes(),
        b"<\xe5\x89\x8d><\x9b\xaa\xe5\x90\x8e>",
    );
    check(
        r#"LC_ALL=C IFS=雪 read -r a b c d; printf '<%s><%s><%s><%s>' "$a" "$b" "$c" "$d""#,
        "前雪后\n".as_bytes(),
        "<前><><><后>".as_bytes(),
    );
    check(
        r#"LC_ALL=C IFS=: read a b; printf '<%s><%s>' "$a" "$b""#,
        b"\xff\\:x:\x80\n",
        b"<\xff:x><\x80>",
    );
    check(
        r#"LC_ALL=C read -r; printf '%s:<%s>' "$?" "$REPLY""#,
        b" \xff\0\x80 ",
        b"1:< \xff\x80 >",
    );
}
