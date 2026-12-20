//! Repeated shell commands must preserve dynamic state and expansion order.
use std::process::Command;

fn shell(script: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_jsh"));
    command
        .args(["--norc", "-c", script])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C.UTF-8");
    command
}

fn check(script: &str, expected: &str) {
    let output = shell(script).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
}

#[test]
fn braced_positions_reach_the_last_argument_after_shift() {
    let script = r#"set -u
echo "$#|${0000}|$10|${10}|${1000}|${8192}|${#8192}|${8193:-none}"
echo $10 ${8192}
shift
echo "$#|${8191}|${8192-none}""#;
    let output = shell(script)
        .arg("driver")
        .args((1..=8192).map(|i| format!("v{i}x")))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "8192|driver|v1x0|v10x|v1000x|v8192x|6|none\nv1x0 v8192x\n8191|v8192x|none\n",
    );
}

#[test]
fn out_of_range_positions_do_not_wrap_to_the_script_name() {
    check(r#"echo "${18446744073709551616:-missing}""#, "missing\n");
    for index in ["8192", "18446744073709551616"] {
        let script = format!(r#"set -u; echo "${{{index}}}"; echo missed"#);
        let output = shell(&script).output().unwrap();
        assert_eq!(output.status.code(), Some(127));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("unbound variable"));
    }
}

#[test]
fn nounset_checks_command_words_then_assignments_from_left_to_right() {
    for (words, name) in [
        (r#"a="$first" echo "$second""#, "second"),
        (r#"a=("$first" "$second")"#, "first"),
        (r#"a=("$first") b="$second""#, "first"),
        (r#"a="$first" b=("$second")"#, "first"),
    ] {
        let output = shell(&format!("set -u; {words}")).output().unwrap();
        assert_eq!(output.status.code(), Some(127));
        assert!(output.stdout.is_empty());
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("jsh: {name}: unbound variable\n")
        );
    }
    check(
        r#"set -u; a=(first) b="${a[0]}" c=("$b"); echo "$b ${c[0]}""#,
        "first first\n",
    );
}

#[test]
fn assignment_traces_use_the_values_expanded_once() {
    let assignments = r#"i=0; a[2]="x y"; b=("$((++i))" "two words"); c="$((++i))" d="a b""#;
    let show = r#"echo "$i|${a[2]}|${b[0]}|$c|$d""#;
    check(&format!("{assignments}; {show}"), "2|x y|1|2|a b\n");
    let output = shell(&format!("set -x; {assignments}; set +x; {show}"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"2|x y|1|2|a b\n");
    assert_eq!(
        output.stderr,
        b"+ i=0\n+ a[2]='x y'\n+ b=(1 'two words')\n+ c=2 d='a b'\n+ set +x\n"
    );
}

#[test]
fn literal_case_labels_respect_quoting_and_live_case_options() {
    check(
        r#"label() {
  case "$1" in
    add|subtract) echo num;;
    'x*') echo star;;
    '@(yes|ok)') echo literal;;
    bücher) echo unicode;;
    *) echo other;;
  esac
}
label ADD
shopt -s nocasematch
label ADD
label 'x*'
label xx
label '@(yes|ok)'
label BÜCHER
label missing"#,
        "other\nnum\nstar\nother\nliteral\nunicode\nother\n",
    );
}

#[test]
fn extended_patterns_fallthrough_and_retesting_keep_expansion_order() {
    check(
        r#"shopt -s extglob
case go in @(stop|go)) echo ext;; *) echo bad;; esac
n=0
case add in
  add) echo add ;&
  subtract) echo fall ;;&
  "$((n+=1))") echo bad ;;
  add) echo match ;;
  "$((n+=1))") echo unreachable ;;
esac
echo $n"#,
        "ext\nadd\nfall\nmatch\n1\n",
    );
}

#[test]
fn arithmetic_updates_the_debug_command_inside_redirections() {
    check(
        r#"trap 'echo "<$BASH_COMMAND>"' DEBUG
(( i = 2 ))
((i+=3))
((i++)) > /dev/null
echo "$i""#,
        "<(( i = 2 ))>\n<((i+=3))>\n<echo \"$i\">\n6\n",
    );
}

#[test]
fn arithmetic_reads_live_scalars_arrays_references_and_expressions() {
    check(
        r#"set -u
declare -a a=([1]=42)
declare -A map=([0]=7)
declare -n indirect=map
base=4; declare -n ref=base
calc='base+1'
echo "$((a)) $((map)) $((indirect)) $((ref)) $((calc))"
((map+=2, a+=3, ref+=8))
echo "$((a)) $((map)) $((indirect)) $((ref)) $((calc))""#,
        "0 7 7 4 5\n3 9 9 12 13\n",
    );
    check(
        r#"echo "$((LINENO))"
echo "$((LINENO))"
RANDOM=314
v=$((RANDOM))
RANDOM=314
echo "$((v == RANDOM))""#,
        "1\n2\n1\n",
    );
}

#[test]
fn nested_local_options_restore_the_saved_snapshot() {
    check(
        r#"f(){ local -; set -u; g; case $- in *u*) echo inside;; esac; }
g(){ local -; set +u; local -; }
f
case $- in *u*) echo failure;; *) echo outside;; esac"#,
        "inside\noutside\n",
    );
}
