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

#[test]
fn export_and_readonly_apply_attributes_even_with_print_options() {
    check(
        r#"
f() {
    local x=old
    export -p x+=new
    /bin/sh -c 'echo "$x"'
    readonly -p x
    export -np x=refused 2>/dev/null
    echo status=$?
    declare -p x
    /bin/sh -c 'echo "${x-unset}"'
}
f
export -n missing
declare -p missing 2>/dev/null
echo status=$?
"#,
        "oldnew\nstatus=1\ndeclare -r x=\"oldnew\"\nunset\nstatus=1\n",
    );
}

#[test]
fn attributes_follow_references_without_replacing_element_references() {
    check(
        r#"
a=(one two)
declare -n ref='a[i++]'
i=0
export ref+=A 2>/dev/null
readonly ref=B 2>/dev/null
echo "$?:$i:${a[*]}"
declare -p ref
export a[i++]=bad 2>/dev/null
echo "$?:$i:${a[*]}"
export 'a=(literal text)'
echo "${a[*]}"
"#,
        "0:2:oneA B\ndeclare -n ref=\"a[i++]\"\n1:2:oneA B\n(literal text) B\n",
    );
}

#[test]
fn indirect_attribute_assignments_cannot_initialize_a_bare_nameref() {
    check(
        r#"
declare -n x=y
declare -n y
export x=valid 2>/dev/null
echo export=$?
readonly x+=valid 2>/dev/null
echo readonly=$?
declare -p x y valid 2>/dev/null
echo lookup=$?
export y=direct
declare -p y direct
"#,
        "export=1\nreadonly=1\ndeclare -n x=\"y\"\ndeclare -n y\nlookup=1\ndeclare -n y=\"direct\"\ndeclare -x direct\n",
    );
}

#[test]
fn compound_attributes_replace_unbound_and_circular_references() {
    check(
        r#"
{
    declare -n x=y
    declare -n y=x
    readonly x+=(a b)
    declare -p x y
    declare -n ref
    export ref=(one two)
    declare -p ref
} 2>/dev/null
"#,
        r#"declare -ar x=([0]="a" [1]="b")
declare -n y="x"
declare -ax ref=([0]="one" [1]="two")
"#,
    );
}

#[test]
fn arithmetic_failure_stops_export_and_readonly_before_setting_attributes() {
    for command in ["export", "readonly", "export -p", "readonly -p"] {
        check(
            &format!(
                r#"(
    declare -i x=3
    trap 'declare -p x y 2>/dev/null' EXIT
    {command} 'x=1/0' y=after
    echo continued
) 2>/dev/null
echo status=$?"#
            ),
            "declare -i x=\"3\"\nstatus=1\n",
        );
    }
}

#[test]
fn circular_attribute_targets_warn_but_preserve_assignment_status() {
    check(
        r#"
declare -n x=y
declare -n y=x
export -p x 2>/dev/null
echo export=$?
readonly -p x 2>/dev/null
echo readonly=$?
export x=value 2>/dev/null
echo assignment=$?
declare -p x y
declare -n z
export -n z=z 2>/dev/null
echo unexport=$?
declare -p z
"#,
        "export=0\nreadonly=0\nassignment=1\ndeclare -n x=\"y\"\ndeclare -n y=\"x\"\nunexport=0\ndeclare -n z=\"z\"\n",
    );
}

#[test]
fn declaration_diagnostics_keep_operand_order_on_combined_output() {
    check(
        r#"
f() { local x=inner; local -p x missing x 2>&1; }
x=outer
declare -p x missing x 2>&1
f
declare -Fp f missing f 2>&1
:
"#,
        r#"declare -- x="outer"
jsh: declare: missing: not found
declare -- x="outer"
declare -- x="inner"
jsh: local: missing: not found
declare -- x="inner"
declare -f f
jsh: declare: missing: not found
declare -f f
"#,
    );
}

#[test]
fn declaration_listings_handle_closed_output_without_replaying_data() {
    check(
        r#"
f() { :; }
x=inside
declare -p x >&- 2>&-
echo named=$?
declare -p >&- 2>&-
echo listing=$?
declare -f f >&- 2>&-
echo function=$?
export -p >&- 2>&-
echo export=$?
readonly -p >&- 2>&-
echo readonly=$?
"#,
        "named=1\nlisting=0\nfunction=1\nexport=1\nreadonly=1\n",
    );
}

#[test]
fn typed_readonly_replaces_unresolved_references_and_marks_refused_targets() {
    check(
        r#"
declare -n x=y
declare -n y
readonly -a x+=value
declare -p x y
declare -A map=([key]=kept)
declare -n ref=map
readonly -a ref=bad 2>/dev/null
echo status=$?
declare -p ref map
"#,
        r#"declare -ar x=([0]="value")
declare -n y
status=1
declare -n ref="map"
declare -Ar map=([key]="kept" )
"#,
    );
}

#[test]
fn typed_readonly_distinguishes_element_writes_from_compound_assignments() {
    check(
        r#"
i=0
a=(old)
declare -n ref='a[i++]'
readonly -a ref=ignored 2>/dev/null
echo "$?:$i"
declare -p ref a
b=(old)
declare -n other='b[i++]'
readonly -a 'other=(new more)' 2>/dev/null
echo "$?:$i"
declare -p other b
"#,
        r#"0:1
declare -n ref="a[i++]"
declare -ar a=([0]="old")
0:1
declare -n other="b[i++]"
declare -ar b=([0]="new" [1]="more")
"#,
    );
}

#[test]
fn typed_readonly_applies_global_and_visible_attributes_separately() {
    check(
        r#"
declare -n x=target
target=(global)
y=outer
f() {
    local x=inner y=local
    readonly -a x+=plus
    readonly -A y=replaced
    declare -p x y
}
f
declare -p x target y
"#,
        r#"declare -ar x=([0]="innerplus")
declare -r y="local"
declare -n x="target"
declare -ar target=([0]="global")
declare -Ar y=([0]="replaced" )
"#,
    );
}

#[test]
fn typed_readonly_integer_error_keeps_the_declaration_and_aborts_remaining_operands() {
    check(
        r#"
(
    declare -i x=3
    trap 'declare -p x y 2>/dev/null' EXIT
    readonly -a 'x=bad name' y=after
    echo continued
) 2>/dev/null
echo status=$?
"#,
        "declare -air x=([0]=\"3\")\nstatus=1\n",
    );
}

#[test]
fn export_and_readonly_promote_only_named_prefix_bindings() {
    check(
        r#"
x=old
y=keep
x=temp y=hidden export x
declare -p x y
x=temp export x+=b x+=c
declare -p x
x=temp export -n x+=end
declare -p x
x=temp export -n x
declare -p x
y=temp readonly -p y
declare -p y
/bin/sh -c 'echo "$x:$y"'
"#,
        r#"declare -x x="temp"
declare -- y="keep"
declare -x x="c"
declare -x x="cend"
declare -x x="cend"
declare -rx y="temp"
cend:temp
"#,
    );
}

#[test]
fn prefixed_declarations_rebind_locals_and_distinguish_global_scope() {
    check(
        r#"
x=old
f() {
    local -i x=4
    x=temp declare -x x+=tail
    declare -p x
    x=two local x
    declare -p x
    x=last readonly x
    declare -p x
}
f
declare -p x
x=prefix declare -x x+=tail
declare -p x
x=ignored declare -gx x
declare -p x
"#,
        r#"declare -x x="temptail"
declare -x x="two"
declare -rx x="last"
declare -- x="old"
declare -x x="prefixtail"
declare -x x="prefixtail"
"#,
    );
}

#[test]
fn prefix_promotion_distinguishes_references_from_their_targets() {
    check(
        r#"
declare -n x
x=target export x
declare -p x
declare -n r
r=tmp readonly r=dest
declare -p r
declare -n a=b
b=old
a=one export a
declare -p a b
a=two declare -r a
declare -p a b
"#,
        r#"declare -nx x="target"
declare -n r="dest"
declare -n a="b"
declare -- b="old"
declare -n a="b"
declare -rx b="two"
"#,
    );
}

#[test]
fn promoted_prefix_writes_apply_integer_and_array_attributes() {
    check(
        r#"
declare -i i=1 x=0
x=i++ export x
echo "$x:$i"
x=tmp export x+=i++
echo "$x:$i"
x=tmp export -n x+=i++
echo "$x:$i"
x=i++ declare -x x
echo "$x:$i"
declare -a a=(zero one)
a=first export a
declare -p a
"#,
        r#"1:2
3:4
7:5
6:7
declare -ax a=([0]="first" [1]="one")
"#,
    );
}

#[test]
fn exported_prefix_respects_the_callers_local_scope() {
    check(
        r#"
x=outer
f() {
    local x=local
    x=inside export x
    /bin/sh -c 'echo "$x"'
    x=temporary export -n x=again
    declare -p x
}
f
declare -p x
"#,
        r#"inside
declare -x x="again"
declare -- x="outer"
"#,
    );
}

#[test]
fn repeated_readonly_and_invalid_reference_prefixes_keep_the_correct_environment() {
    check(
        r#"
x=old
x=temp readonly -a x=updated x 2>/dev/null
echo status=$?
declare -p x
declare -n r
r="bad name" declare -x r 2>/dev/null
echo status=$?
declare -p r
/usr/bin/env | grep -E '^(r|bad name)='
declare -n self
self=self declare -rx self 2>/dev/null
echo status=$?
declare -p self
"#,
        "status=0\ndeclare -arx x=([0]=\"updated\")\nstatus=0\ndeclare -nx r=\"bad name\"\nr=bad name\nstatus=0\ndeclare -nrx self=\"self\"\n",
    );
}

#[test]
fn prefix_promotion_through_an_element_evaluates_the_index_once() {
    check(
        r#"
i=0
declare -n x='y[i++]'
y=(a b c)
x=temp y=shadow declare -x x+=tail
echo "i=$i"
declare -p x y
declare -n ref
ref=temp dest=shadow declare -x ref=dest
declare -p ref dest
"#,
        "i=1\ndeclare -n x=\"y[i++]\"\ndeclare -ax y=([0]=\"temptail\" [1]=\"b\" [2]=\"c\")\ndeclare -nx ref=\"dest\"\ndeclare -x dest=\"dest\"\n",
    );
}

#[test]
fn prefixed_integer_expressions_read_temporary_text_and_update_callers() {
    check(
        r#"
i=0
declare -i x=2
x=3 export 'x=i++<2?x:10'
echo "$x:$i"
x=3 i=4 export x=i++
echo "$x:$i"
x=3 export 'x=x=7,4'
echo "$x:$i"
( x=3 export x=x; echo unreachable ) 2>/dev/null
echo status=$?
( x=3 declare -x x=x; echo unreachable ) 2>/dev/null
echo status=$?
"#,
        "10:4\n5:6\n7:6\nstatus=1\nstatus=1\n",
    );
}

#[test]
fn readonly_type_changes_follow_the_selected_bash_version() {
    check(
        r#"
readonly x=old
declare -ux x 2>/dev/null
echo status=$?
declare -p x
JSH_EXEC_COMPAT=5.2
declare -ux x
echo status=$?
declare -p x
"#,
        "status=1\ndeclare -r x=\"old\"\nstatus=0\ndeclare -rxu x=\"old\"\n",
    );
}

#[test]
fn export_through_a_prefixed_local_reference_merges_in_bash_52() {
    check(
        r#"
x=outer
f() {
    local -n x=y
    y=old
    x=temp export x+=suffix
    declare -p x y
}
f
declare -p x y
JSH_EXEC_COMPAT=5.2
f
declare -p x y
"#,
        r#"declare -n x="y"
declare -- y="oldsuffix"
declare -- x="outer"
declare -- y="oldsuffix"
declare -n x="y"
declare -x y="temp"
declare -- x="outer"
declare -x y="temp"
"#,
    );
}

#[test]
fn a_prefixed_bare_local_reference_can_initialize_the_outer_target() {
    check(
        r#"
x=outer
f() {
    local -n x
    x=temp readonly x=y
    declare -p x y
}
f
declare -p x y
"#,
        "declare -n x=\"y\"\ndeclare -rx y=\"y\"\ndeclare -- x=\"outer\"\ndeclare -rx y=\"y\"\n",
    );
}

#[test]
fn bash_52_reference_prefixes_merge_at_each_function_return() {
    check(
        r#"
JSH_EXEC_COMPAT=5.2
y=global
child() {
    local -n x=y
    x=temp export x
    declare -p y
}
parent() {
    local -u y=parent
    child
    declare -p y
    y=after
}
parent
declare -p y
cancel() {
    local -n x=y
    x=hidden export x
    unset y
}
cancel
declare -p y
clear_local() {
    local -n x=y
    local y=local
    x=hidden export x
    unset y
    declare -p y
}
clear_local
declare -p y
items=(old second last)
replace() {
    local -n ref=items
    local -a items=(first next)
    ref=changed export ref
}
replace
declare -p items
"#,
        r#"declare -x y="temp"
declare -xu y="TEMP"
declare -xu y="AFTER"
declare -xu y="AFTER"
declare -x y
declare -xu y="AFTER"
declare -ax items=([0]="changed" [1]="next")
"#,
    );
}

#[test]
fn local_self_reference_keeps_the_outer_reference_intact() {
    check(
        r#"
declare -n x=y
y=old
f() { local -n x; x=temp export x=x; }
f
declare -p x y
g() { local -n ref; ref=temp y=side export -n ref=y ref+=tail; }
g
declare -p y
"#,
        "declare -n x=\"y\"\ndeclare -x y=\"x\"\ndeclare -x y=\"xtail\"\n",
    );
}

#[test]
fn chained_references_promote_the_final_target_for_the_selected_bash_version() {
    check(
        r#"
y=old
f() {
    local -n x=ref
    local -n ref=y
    x=temp export x+=tail
    declare -p x ref y
}
f
declare -p y
JSH_EXEC_COMPAT=5.2
y=old
f
declare -p y
"#,
        r#"declare -n x="ref"
declare -n ref="y"
declare -- y="oldtail"
declare -- y="oldtail"
declare -n x="ref"
declare -n ref="y"
declare -x y="temp"
declare -x y="temp"
"#,
    );
}

#[test]
fn bash_52_converts_the_prefix_in_the_receiving_scope_and_propagates_errors() {
    check(
        r#"
JSH_EXEC_COMPAT=5.2
i=4
f() {
    local -n x=y
    local -i y=2
    x=y+1 export x
    echo "$y:$i"
    x=i++ i=9 readonly x
    echo "$y:$i"
}
f
declare -p y
(
    declare -i z=8
    g() { local -n ref=z; ref=1/0 export ref; echo inside; }
    g; echo unreachable
) 2>/dev/null
echo status=$?
"#,
        "3:4\n4:5\ndeclare -irx y=\"4\"\ninside\nstatus=1\n",
    );
}

#[test]
fn bash_52_only_inherited_locals_pass_changes_back_to_the_prefix() {
    check(
        r#"
JSH_EXEC_COMPAT=5.2
reader() { local y; echo "seen=$y"; y=private; }
inheritor() { local -I y; y=returned; }
f() {
    local -n x=y
    x=tmp export x
    reader
    echo "unchanged=$y"
    inheritor
    local -p y
}
f
declare -p y
"#,
        "seen=tmp\nunchanged=tmp\ndeclare -x y=\"returned\"\ndeclare -x y=\"returned\"\n",
    );
}

#[test]
fn a_callee_can_uncover_each_shadowed_local_and_its_environment() {
    check(
        r#"
y=outer
clear_y() { unset y; }
f() {
    local -x y=first
    y=second local y
    y=third local y
    clear_y
    /bin/sh -c 'echo "$y"'
    clear_y
    /bin/sh -c 'echo "$y"'
}
f
declare -p y
"#,
        "second\nfirst\ndeclare -- y=\"outer\"\n",
    );
}

#[test]
fn bash_52_preserves_a_hidden_pending_merge_until_an_explicit_unset() {
    check(
        r#"
JSH_EXEC_COMPAT=5.2
y=outer
f() {
    local -n x=y
    x=first export x
    y=second local y
    y=changed
    echo "$y"
}
f
declare -p y
g() {
    local -n x=y
    x=discarded export x
    y=second local y
    unset y
}
g
declare -p y
"#,
        "changed\ndeclare -x y=\"first\"\ndeclare -x y=\"first\"\n",
    );
}
