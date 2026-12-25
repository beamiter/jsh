//! Indexed array results captured with Bash 5.2. Keep the fixtures runnable
//! on systems whose /bin/bash predates mapfile.
use std::process::{Command, Stdio};

fn check(script: &str, expected: &str) {
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .output()
        .expect("run jsh");
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{script}: {output:?}"
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        expected,
        "{script}"
    );
}

#[test]
fn mapfile_wraps_into_holes_then_appends_after_the_surviving_tail() {
    check(
        r#"
            mapfile -t a <<< $'zero\none\ntwo\nthree\nfour\nfive'
            unset 'a[1]' 'a[3]' 'a[4]' 'a[5]'
            a+=(tail)
            readarray -t -O4294967294 a <<< $'A\nB\nC\nD'
            printf '%s|%s|%s\n' "${#a[@]}" "${!a[*]}" "${a[*]}"
            unset 'a[-1]' 'a[-1]'
            a+=(next)
            printf '%s|%s|%s\n' "${#a[@]}" "${!a[*]}" "${a[*]}"
        "#,
        "6|0 1 2 3 4294967294 4294967295|C D two tail A B\n5|0 1 2 3 4|C D two tail next\n",
    );
}

#[test]
fn mapfile_callbacks_can_remove_the_last_slot_and_restore_a_missing_prefix() {
    check(
        r#"
            change() {
                printf '%s:%s\n' "$1" "${!a[*]}"
                if [[ $1 == 1 ]]; then unset 'a[0]'; a[20]=hold; fi
                if [[ $1 == 2 ]]; then a[0]=restored; unset 'a[20]'; fi
            }
            mapfile -t -C change -c1 a <<< $'x\ny\nz\n'
            printf '%s|%s\n' "${!a[*]}" "${a[*]}"
            mapfile -t a <<< fresh
            printf '%s|%s\n' "${!a[*]}" "${a[*]}"
        "#,
        "0:\n1:0\n2:1 20\n3:0 1 2\n0 1 2 3|restored y z \n0|fresh\n",
    );
}

#[test]
fn negative_subscripts_reach_the_largest_signed_index() {
    check(
        r#"
            mapfile -t a <<< first
            a[9223372036854775807]=last
            a[9223372036854775806]=prev
            printf '[%s][%s]\n' "${a[-1]}" "${a[-2]}"
            unset 'a[-1]'
            printf '%s|%s\n' "${!a[*]}" "${a[-1]}"
        "#,
        "[last][prev]\n0 9223372036854775806|prev\n",
    );
}
