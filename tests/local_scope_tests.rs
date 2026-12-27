//! Local scope fixtures checked against Bash 5.2 and 5.3.
//! See scripts/check_local_scope.py for the full differential comparison.

use std::process::Command;

#[track_caller]
fn check(script: &str, expected: &str) {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .env_clear()
        .env("PATH", "/bin:/usr/bin")
        .env("HOME", dir.path())
        .env("LC_ALL", "C")
        .current_dir(dir.path())
        .args(["--norc", "-c", script])
        .output()
        .unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), expected);
}

#[test]
fn inherit_applies_to_new_declarations_and_preserves_array_kinds() {
    check(
        r#"
declare -ix n=6
declare -u word=up
f() { local n+=2; declare word+=per; local n; echo "$n:$word"; }
f
shopt -s localvar_inherit
f
a=([2]=first [7]=last)
declare -A m=([one]=old)
g() {
    local a+=(tail)
    declare m+=([two]=new)
    a[2]=inner
    echo "${!a[*]}:${a[*]}:${m[one]}:${m[two]}"
}
g
echo "${!a[*]}:${a[*]}:${m[one]}:${m[two]-missing}"
shopt -u localvar_inherit
f
echo "$n:$word"
"#,
        "2:per\n8:UPPER\n2 7 8:inner last tail:old:new\n2 7:first last:old:missing\n2:per\n6:UP\n",
    );
}

#[test]
fn a_new_local_shadows_outer_references_and_can_copy_their_spelling() {
    check(
        r#"
declare -n ref=target
target=outer
plain() { local ref; echo "${ref-unset}:$target"; }
copy() { local -I ref; declare -p ref; ref=other; echo "$ref:$target"; }
plain
copy
shopt -s localvar_inherit
plain
echo "$ref:$target"
"#,
        "unset:outer\ndeclare -- ref=\"target\"\nother:outer\ntarget:outer\nouter:outer\n",
    );
}

#[test]
fn global_declarations_follow_only_global_references() {
    check(
        r#"
declare -n ref=link
declare -n link=target
target=before
f() {
    local link=local
    declare -g ref=changed
    echo "$ref:$link:$target"
}
g() {
    local -n extra=target
    declare -g extra=global
    echo "$extra:$target"
}
f
g
echo "$ref:$extra:$target"
"#,
        "local:local:changed\nchanged:changed\nchanged:global:changed\n",
    );
}

#[test]
fn inherited_readonly_locals_refuse_assignment_and_unset() {
    check(
        r#"
shopt -s localvar_inherit localvar_unset
f() { local -ir n=5; g; echo "outer:$n"; }
g() {
    local n=3 2>/dev/null
    echo "$?:$n"
    unset n 2>/dev/null
    echo "$?:$n"
}
f
echo "top:${n-unset}"
"#,
        "1:5\n1:5\nouter:5\ntop:unset\n",
    );
}

#[test]
fn unsetting_a_callers_local_respects_prefix_and_export_lifetimes() {
    check(
        r#"
export x=outer
f() { local x; g; echo "caller=$x"; }
g() {
    unset x
    declare -p x
    /bin/sh -c 'echo "child=$x"'
    x=changed
    /bin/sh -c 'echo "child=$x"'
}
shopt -s localvar_unset
x=prefix f
echo "global=$x"
shopt -u localvar_unset
x=prefix f
echo "global=$x"
"#,
        "declare -x x\nchild=outer\nchild=changed\ncaller=changed\nglobal=outer\n\
         declare -x x=\"outer\"\nchild=outer\nchild=changed\ncaller=changed\nglobal=changed\n",
    );
}

#[test]
fn unset_n_only_removes_references_and_skips_subscript_side_effects() {
    check(
        r#"
a=(x y)
x=keep
f() { echo function; }
declare -n ref=x
i=0
unset -n a 'a[i++]' x f ref
echo "$?:$i:${a[*]}:$x:${ref-gone}"
f
unset -vn 'a[0]' 2>/dev/null
echo "$?:${a[*]}"
"#,
        "0:0:x y:keep:gone\nfunction\n1:x y\n",
    );
}

#[test]
fn clearing_an_indexed_array_keeps_its_scope_and_attributes() {
    check(
        r#"
a=global
f() {
    local -ai a=(1 2)
    g
    declare -p a
    a+=(3+4)
    echo "${a[*]}"
}
g() { unset 'a[@]'; }
f
echo "$a"
declare -A m=([@]=at [*]=star [x]=other)
unset 'm[*]'
echo "${m[@]}:${#m[@]}"
unset 'a[*]' 2>/dev/null
echo "$?:$a"
"#,
        "declare -ai a=()\n7\nglobal\nat other:2\n1:global\n",
    );
}

#[test]
fn converting_a_local_scalar_differs_from_plain_array_append() {
    check(
        r#"
f() {
    local x=old
    local x+=(one)
    echo "${x[*]}"
    local y=old
    y+=(one)
    echo "${y[*]}"
    local z=old i=2
    local z[i++]=new
    echo "$i:${!z[*]}:${z[*]}"
}
f
shopt -s localvar_inherit
f
"#,
        "one\nold one\n3:2:new\nold one\nold one\n3:0 2:old new\n",
    );
}

#[test]
fn global_array_attributes_and_individual_element_writes_use_distinct_scopes() {
    check(
        r#"
x=(first second)
f() {
    local -u x=local
    local i=2
    declare -gx x+=end
    declare -g x[i++]=more
    echo "$i:${!x[*]}:${x[*]}"
    declare -g x+=(tail)
    echo "${x[*]}"
}
f
declare -p x
"#,
        "3:0 2:LOCALEND MORE\nLOCALEND MORE\ndeclare -ax x=([0]=\"first\" [1]=\"second\" [2]=\"tail\")\n",
    );
}

#[test]
fn local_queries_only_report_the_current_functions_bindings() {
    check(
        r#"
global=global
parent() { local outer=caller; prefix=temp child; }
child() {
    local z='two words' empty
    local -n ref=outer
    local
    local -p global z outer prefix z 2>/dev/null
    echo status=$?
    z=temporary local -p z 2>/dev/null
    echo status=$?
    local -p ref empty
}
parent
"#,
        "declare -- empty\ndeclare -n ref=\"outer\"\ndeclare -- z=\"two words\"\n\
         declare -- z=\"two words\"\ndeclare -- z=\"two words\"\nstatus=1\nstatus=1\n\
         declare -n ref=\"outer\"\ndeclare -- empty\n",
    );
}

#[test]
fn plus_p_is_an_operand_for_export_and_readonly() {
    check(
        r#"
x=before
export +p x=after 2>/dev/null
echo $?
readonly +p y=value 2>/dev/null
echo $?
declare -p x y
"#,
        "1\n1\ndeclare -x x=\"after\"\ndeclare -r y=\"value\"\n",
    );
}

#[test]
fn local_option_queries_do_not_create_snapshots_or_capture_callers() {
    check(
        r#"
parent() {
    local - x=inside
    local -p
    local -p -
    JSH_EXEC_COMPAT=5.2 local -p -
    child
    [[ $- == *f* ]] && echo child-changed
}
child() {
    local -p - 2>/dev/null
    echo status=$?
    declare -p -
    set -f
}
parent
[[ $- != *f* ]] && echo restored
"#,
        "local -\ndeclare -- x=\"inside\"\nlocal -\ndeclare -- -\nstatus=1\n\
         declare -- -\nchild-changed\nrestored\n",
    );
}

#[test]
fn failed_local_listing_does_not_replay_on_restored_output() {
    check(
        r#"
f() {
    local x=inside
    local -p x >&- 2>&-
    echo named=$?
    local >&- 2>&-
    echo listing=$?
}
f
"#,
        "named=1\nlisting=0\n",
    );
}
