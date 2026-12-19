//! Bash parity for repeated function calls, dynamic scope and argument ownership.

use std::process::Command;

fn check(script: &str, expected: &str) {
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("spawn jsh");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), expected);
}

#[test]
fn nested_calls_restore_positional_arguments_locals_and_last_argument() {
    check(
        r#"inner() {
  local q=$1
  shift
  printf 'i <%s> <%s> <%s> [%s] %s %s\n' "$q" "$1" "$2" "${FUNCNAME[*]}" "${BASH_LINENO[*]}" "${BASH_SOURCE[*]}"
  set -- mutated
}
outer() {
  local q=$1
  inner nested '' 'two words'
  printf 'o <%s> <%s> <%s> [%s] %s %s\n' "$q" "$1" "$2" "${FUNCNAME[*]}" "${BASH_LINENO[*]}" "${BASH_SOURCE[*]}"
}
set -- original
outer first arg
outer second arg2
echo "$_" "$1" "${q-unset}" "${#FUNCNAME[@]}"
"#,
        "i <nested> <> <two words> [inner outer] 9 13 environment environment
o <first> <first> <arg> [outer] 13 environment
i <nested> <> <two words> [inner outer] 9 14 environment environment
o <second> <second> <arg2> [outer] 14 environment
arg2 original unset 0
",
    );
}

#[test]
fn local_assignment_honors_export_and_temporary_scopes() {
    check(
        r#"probe() {
  local JSH_FP_FRESH=$1
  declare JSH_FP_FRESH2=$2
  local JSH_FP_SHADOW=$3
  local JSH_FP_PREFIX
  local -i n=2+3
  echo "$JSH_FP_FRESH|$JSH_FP_FRESH2|$JSH_FP_SHADOW|$JSH_FP_PREFIX|$n"
  /bin/sh -c 'echo "$JSH_FP_FRESH|$JSH_FP_FRESH2|$JSH_FP_SHADOW|$JSH_FP_PREFIX"'
}
unset JSH_FP_FRESH JSH_FP_FRESH2 JSH_FP_PREFIX
export JSH_FP_SHADOW=outer
set -a
JSH_FP_PREFIX=temp probe 'a b' '' inside
set +a
JSH_FP_PREFIX=next probe 'x y' z again
echo "${JSH_FP_FRESH-unset}|${JSH_FP_FRESH2-unset}|$JSH_FP_SHADOW|${JSH_FP_PREFIX-unset}"
"#,
        "a b||inside|temp|5
a b||inside|temp
x y|z|again|next|5
||again|next
unset|unset|outer|unset
",
    );
}

#[test]
fn modified_call_arrays_are_refreshed_on_entry_and_return() {
    check(
        r#"verify() {
  echo "${FUNCNAME[*]}|${BASH_SOURCE[*]}|${BASH_LINENO[*]}"
}
damage() {
  FUNCNAME[0]=bad
  BASH_SOURCE[3]=bad
  BASH_LINENO[2]=999
  verify
  echo "${FUNCNAME[*]}|${BASH_SOURCE[*]}|${BASH_LINENO[*]}"
}
damage
verify
"#,
        "verify damage|environment environment|8 11
damage|environment|11
verify|environment|12
",
    );
}
