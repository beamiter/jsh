//! Scalar expansion must preserve the argument boundaries of the full field builder.
use std::process::{Command, Stdio};

fn run(script: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    for name in ["one.txt", "two.txt"] {
        std::fs::write(dir.path().join(name), "").unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .current_dir(dir.path())
        .args(["-c", script])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success() && output.stderr.is_empty(),
        "{script}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn positional_parameters_keep_quoted_empties_and_local_values() {
    assert_eq!(
        run(r#"
            IFS=:
            f() {
                local x=$1 y="<$1>"
                local -n ref=x
                printf '[%s][%s][%s][%s]\n' "$x" "$y" "$ref" "$*"
                printf '<%s>\n' "$@" "" "$2" "$x:$3"
            }
            f 'a:b *.txt' '' '第三'
        "#),
        "[a:b *.txt][<a:b *.txt>][a:b *.txt][a:b *.txt::第三]\n<a:b *.txt>\n<>\n<第三>\n<>\n<>\n<a:b *.txt:第三>\n"
    );
}

#[test]
fn unquoted_scalars_split_before_globbing() {
    assert_eq!(
        run(r#"
            IFS=界
            x='a界界*.txt'
            empty=''
            printf '<%s>\n' $x "$x" $empty "$empty" \*
            set -f
            printf '<%s>\n' $x
            IFS=''
            printf '<%s>\n' $x
        "#),
        "<a>\n<>\n<one.txt>\n<two.txt>\n<a界界*.txt>\n<>\n<*>\n<a>\n<>\n<*.txt>\n<a界界*.txt>\n"
    );
}

#[test]
fn dynamic_values_are_read_once_even_when_splitting() {
    let output = run(r#"
        RANDOM=12
        first=$RANDOM
        next=$RANDOM
        RANDOM=12
        IFS=0123456789
        : $RANDOM
        printf '%s\n' "$next" "$RANDOM"
    "#);
    let lines: Vec<_> = output.lines().collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0], lines[1]);
}

#[test]
fn simple_quoted_parameter_still_obeys_nounset() {
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args([
            "-c",
            r#"set -u; unset jsh_missing; printf '%s' "$jsh_missing""#,
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("jsh_missing: unbound variable"));
}
