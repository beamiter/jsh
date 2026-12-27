//! Regression coverage for expansion evaluation order and UTF-8 semantics.
use std::process::{Command, Stdio};

fn run(script: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["-c", script])
        .stdin(Stdio::null())
        .output()
        .expect("run jsh");
    assert!(
        output.status.success(),
        "{script}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.stderr.is_empty(),
        "{script}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn unused_parameter_operands_do_not_run_commands() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("executed");
    for expression in [
        "${v:-WORD}",
        "${v-WORD}",
        "${v:=WORD}",
        "${missing:+WORD}",
        "${missing+WORD}",
        "${empty:+WORD}",
    ] {
        let expression = expression.replace("WORD", &format!("$(touch '{}')", marker.display()));
        run(&format!(
            "v=present; empty=''; unset missing; printf '%s' \"{expression}\""
        ));
        assert!(
            !marker.exists(),
            "unused operand was evaluated: {expression}"
        );
    }
}

#[test]
fn selected_parameter_operands_are_evaluated() {
    assert_eq!(
        run(
            r#"unset absent; empty=''; v=present; printf '%s|%s|%s|%s|%s' "${absent:-$(printf default)}" "${empty:=$(printf assigned)}" "$empty" "${v:+$(printf alternate)}" "${empty+$(printf set)}""#
        ),
        "default|assigned|assigned|alternate|set"
    );
}

#[test]
fn selected_unquoted_operands_split_only_unprotected_text() {
    assert_eq!(
        run(r#"
            unset opt missing
            printf '<%s>' before${opt:-A ${missing:-B C}}after
            printf '<%s>' ${opt:-first "keep together" tail}
            printf '<%s>' ${opt:-first\ second tail} "${opt:-outer quote}"
            printf '<%s>' ${opt:-left\
right tail}
            set -- ${opt:- } ${opt:-""}
            printf '<%s><%s>' "$#" "$1"
            set -- ${opt:-"" middle ""}
            printf '<%s><%s><%s><%s>' "$#" "$1" "$2" "$3"
            IFS='*'
            set -- ${opt:-**}
            printf '<%s><%s><%s>' "$#" "$1" "$2"
            IFS=:
            printf '<%s>' ${opt:-first\:inner:second::third}
            set -f
            printf '<%s>' ${opt:-[a\:b]:tail}
            printf '<%s>' "${opt:-[a\ b]}"
            opt=set
            printf '<%s>' ${opt:+first:second}
            IFS=
            printf '<%s>' ${opt:+no split}
        "#),
        concat!(
            "<beforeA><B><Cafter><first><keep together><tail>",
            "<first second><tail><outer quote><leftright><tail><1><>",
            "<3><><middle><><2><><>",
            "<first:inner><second><><third><[a:b]><tail><[a\\ b]><first><second><no split>"
        )
    );
}

#[test]
fn array_default_assignment_reports_both_invalid_key_errors_and_skips_the_line() {
    let script = r#"
        declare -A values=()
        key=
        printf '%s' "${values[$key]:=value}"; echo skipped
        printf 'size=%s\n' "${#values[@]}"
    "#;
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .stdin(Stdio::null())
        .output()
        .expect("run jsh");
    assert!(output.status.success());
    assert_eq!(output.stdout, b"size=0\n");
    assert_eq!(
        output.stderr,
        b"jsh: values: bad array subscript\njsh: values[$key]: bad array subscript\n"
    );
}

#[test]
fn parameter_assignment_failures_report_the_status_of_their_input_context() {
    let script = r#"
        readonly x
        printf '%s' "${x:=value}"; echo skipped
        printf 'line=%s\n' "$?"
        set -o pipefail
        printf '%s' "${x:=value}" | cat || printf 'pipeline=%s:%s\n' "$?" "${PIPESTATUS[*]}"
        (printf '%s' "${x:=value}" | cat || printf 'subshell=%s:%s\n' "$?" "${PIPESTATUS[*]}")
        set -u
        printf '%s' "$unset_value" | cat || printf 'nounset=%s:%s\n' "$?" "${PIPESTATUS[*]}"
        value="$(printf '%s' "$unset_value" | cat)"
        printf 'substitution=%s\n' "$?"
    "#;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("assignment-status.sh");
    std::fs::write(&path, script).unwrap();
    let file = path.to_str().unwrap();
    for (args, expected) in [
        (
            vec!["--norc", "-c", script],
            "line=1\npipeline=1:1 0\nsubshell=2:2 0\nnounset=127:127 0\nsubstitution=1\n",
        ),
        (
            vec!["--norc", file],
            "line=2\npipeline=2:2 0\nsubshell=2:2 0\nnounset=1:1 0\nsubstitution=1\n",
        ),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("run jsh");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, expected.as_bytes());
        assert_eq!(String::from_utf8_lossy(&output.stderr).lines().count(), 5);
    }
}

#[test]
fn array_arithmetic_failures_recover_at_the_next_line_in_a_script_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("array-failure.sh");
    std::fs::write(
        dir.path().join("sourced.sh"),
        r#"
        printf '%s' "${a[1/0]:=value}"; echo skipped
        echo skipped
        "#,
    )
    .unwrap();
    std::fs::write(
        &path,
        r#"
        set -e
        a=()
        printf '%s' "${a[1/0]:=value}"; echo skipped
        i=0
        printf '%s' "${a[1/(1-i++)]:=value}"; echo skipped
        declare -Ai numbers=()
        printf '%s' "${numbers[key]:=1/0}"; echo skipped
        trap 'echo err-trap' ERR
        trap 'echo return-trap' RETURN
        eval 'printf "%s" "${a[1/0]:=value}"; echo skipped
        echo skipped'; echo skipped
        printf 'eval=%s\n' "$?"
        source sourced.sh; echo skipped
        printf 'source=%s\n' "$?"
        printf '%s:%s\n' "${#a[@]}" "${#numbers[@]}"
        "#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .arg("--norc")
        .arg(path)
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .output()
        .expect("run jsh");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"eval=1\nsource=1\n0:0\n");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr)
            .matches("division by 0")
            .count(),
        5
    );
}

#[test]
fn parameter_lengths_and_substrings_count_unicode_characters() {
    assert_eq!(
        run(
            r#"v='甲é🙂z'; a=('甲é🙂z'); printf '%s|%s|%s|%s|%s|%s|%s' "${#v}" "${#a[0]}" "${v:1:2}" "${v: -2}" "${v:0:-1}" "${v:9}" "${v:1:9223372036854775807}""#
        ),
        "4|4|é🙂|🙂z|甲é🙂||é🙂z"
    );
}

#[test]
fn associative_subscripts_respect_quotes_and_escapes() {
    assert_eq!(
        run(r#"
            declare -A a
            a['right]key=part']=one
            a['right]key=part']+=two
            a["左[key"]='中文'
            a[\]]=escaped
            a[$(printf %s '[[]')]=command
            printf '%s|%s|%s|%s|%s|%s' "${a['right]key=part']}" "${#a["左[key"]}" "${a["左[key"]}" "${a[\]]}" "${a[$(printf %s '[[]')]}" "${a['no[']:-fallback}"
        "#),
        "onetwo|2|中文|escaped|command|fallback"
    );
}

#[test]
fn compound_assignments_keep_brackets_inside_associative_keys() {
    assert_eq!(
        run(r#"
            declare -A a
            a=(['k]part']=one ["k[part"]=two [k\]]=three)
            a+=([k\]]+=! ['k]part']+=!)
            declare -A b=(['q]part']=four ["q[part"]=five)
            printf '%s|%s|%s|%s|%s' "${a['k]part']}" "${a['k[part']}" "${a['k]']}" "${b['q]part']}" "${b['q[part']}"
        "#),
        "one!|two|three!|four|five"
    );
}

#[test]
fn compound_assignments_keep_parentheses_inside_keys_and_values() {
    assert_eq!(
        run(r#"
            declare -A a
            a=(
                # A closing parenthesis in a comment: )
                ['right)key']=one
                ["left(key"]=$(printf %s 'two)')
                [name;#tag]=four
            )
            declare -A b=([escaped\)key]='three(')
            printf '%s|%s|%s|%s' "${a['right)key']}" "${a['left(key']}" "${b['escaped)key']}" "${a['name;#tag']}"
        "#),
        "one|two)|three(|four"
    );
}

#[test]
fn compound_array_elements_preserve_escaped_ansi_c_quotes() {
    assert_eq!(
        run(r#"
            a=($'it\'s good' tail)
            declare -a b=($'don\'t split\tthis' tail)
            declare -A map=([$'it\'s key']=$'a \'quoted\' value')
            declare -a string="(\$'re-parse \'inside\'' tail)"
            key="it's key"
            printf '%s|%s|%s|%s|%s|%s|%s' \
                "${#a[@]}" "${a[0]}" "${a[1]}" "${b[0]}" "${map[$key]}" "${string[0]}" "${string[1]}"
        "#),
        "2|it's good|tail|don't split\tthis|a 'quoted' value|re-parse 'inside'|tail"
    );
}

#[test]
fn compound_array_elements_preserve_process_substitutions() {
    assert_eq!(
        run(r#"
            a=(<(: 'input ) with spaces') >(: "output ( with spaces") tail)
            declare -A map=([input]=<(: $'it\'s ) here') [tail]=last)
            literal=("literal <(" 'literal >(')
            printf '%s|%s|%s|%s|%s|%s' \
                "${#a[@]}" "${a[2]}" "${#map[@]}" "${map[tail]}" "${literal[0]}" "${literal[1]}"
        "#),
        "3|tail|2|last|literal <(|literal >("
    );
}

#[test]
fn substitution_comments_do_not_close_the_body() {
    assert_eq!(
        run(r#"
            value=$(printf '%s' command # ) ' ignored
            )
            process=$(cat <(printf '%s' process # ) ignored
            ))
            array=(<(: # ) ignored
            ) $(printf '%s' 'first second' # ) ignored
            ) tail)
            continued=$(printf '%s' next \
# ) ignored
            )
            literal=$(printf '%s|%s|%s' mid\
#word \# ${missing:-;#fallback})
            printf '%s|%s|%s|%s|%s|%s|%s|%s' \
                "$value" "$process" "${#array[@]}" "${array[1]}" "${array[2]}" "${array[3]}" "$continued" "$literal"
        "#),
        "command|process|4|first|second|tail|next|mid#word|#|;#fallback"
    );
}

#[test]
fn nested_substitutions_respect_quoted_delimiters() {
    assert_eq!(
        run(r#"
            unset missing other
            brace="${missing:-"$(printf '%s' "x}y")"}"
            paren=$(printf '%s' "${missing:-"x)y"}")
            nested="${missing:-"${other:-"a}b"}"}"
            legacy="${missing:-`printf '%s' }legacy`}"
            comment="${missing:-"$(printf '%s' "x}y" # ) } ignored
            )"}"
            printf '%s|%s|%s|%s|%s' "$brace" "$paren" "$nested" "$legacy" "$comment"
        "#),
        "x}y|x)y|a}b|}legacy|x}y"
    );
}

#[test]
fn declaration_operands_require_balanced_expanded_subscripts() {
    assert_eq!(
        run(r#"declare -A a["left[key"]=foo 2>/dev/null; printf '%s' "$?""#),
        "1"
    );
}

#[test]
fn extended_globs_work_in_unicode_directories() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join("中文");
    std::fs::create_dir(&directory).unwrap();
    for name in ["one.txt", "two.txt", "other.log"] {
        std::fs::write(directory.join(name), "").unwrap();
    }
    assert_eq!(
        run(&format!(
            "shopt -s extglob; printf '%s\\n' {}/@(one|two).txt",
            directory.display()
        )),
        format!(
            "{}/one.txt\n{}/two.txt\n",
            directory.display(),
            directory.display()
        )
    );
}

#[test]
fn command_substitution_strips_newlines_but_preserves_carriage_returns() {
    assert_eq!(
        run(r#"x=$(printf 'first\r\nsecond\r\n\n'); printf '%s' "$x""#),
        "first\r\nsecond\r"
    );
    assert_eq!(run(r#"x=$(printf '\r'); printf '<%s>' "$x""#), "<\r>");
    assert_eq!(run(r#"x=$(printf '\n\n'); printf '<%s>' "$x""#), "<>");
}

#[test]
fn custom_ifs_preserves_list_delimiters_until_word_splitting() {
    assert_eq!(
        run(r#"
            report() { printf '%s' "$#"; printf '[%s]' "$@"; echo; }
            IFS=:
            set -- 'a:' '' b :c ''
            a=("$@")
            report $@
            report p$*q
            report ${a[@]}
            report ${a[*]/b/B}
            report "${a[@]}"
            report "${a[*]}"
            report ${@:2:3}
        "#),
        concat!(
            "6[a][][][b][][c]\n7[pa][][][b][][c][q]\n",
            "6[a][][][b][][c]\n6[a][][][B][][c]\n",
            "5[a:][][b][:c][]\n1[a:::b::c:]\n4[][b][][c]\n"
        )
    );
}

#[test]
fn list_boundaries_merge_with_ifs_whitespace_but_not_quoted_data() {
    assert_eq!(
        run(r#"
            report() { printf '%s' "$#"; printf '[%s]' "$@"; echo; }
            set -- ' ' ':a' 'b:' '' ' c'
            a=("$@")
            for delim in ': ' ' :' '' ' '; do
                IFS=$delim
                report $@
                report p${a[*]}q
                report ${a[@]}
            done
        "#),
        concat!(
            "6[][a][b][][][c]\n7[p][][a][b][][][cq]\n6[][a][b][][][c]\n",
            "3[a][b][c]\n4[p][a][b][cq]\n3[a][b][c]\n",
            "4[ ][:a][b:][ c]\n4[p ][:a][b:][ cq]\n4[ ][:a][b:][ c]\n",
            "3[:a][b:][c]\n4[p][:a][b:][cq]\n3[:a][b:][c]\n"
        )
    );
}

#[test]
fn list_expansions_inside_a_selected_default_preserve_quoting() {
    assert_eq!(
        run(r#"
            report() { printf '%s' "$#"; printf '[%s]' "$@"; echo; }
            unset missing
            set -- 'a:b' '' c
            a=("$@")
            for delim in : ': ' '' ; do
                IFS=$delim
                report ${missing:-$@}
                report ${missing:-${a[@]}}
                report ${missing:-$*}
                report "${missing:-$@}"
            done
            IFS=
            set -- '' a '' b ''
            report p${missing:-$*}q
            report p${missing:-$@}q
        "#),
        concat!(
            "1[a:b  c]\n1[a:b  c]\n4[a][b][][c]\n3[a:b][][c]\n",
            "3[a:b][][c]\n3[a:b][][c]\n4[a][b][][c]\n3[a:b][][c]\n",
            "2[a:b][c]\n2[a:b][c]\n2[a:b][c]\n3[a:b][][c]\n",
            "2[pa][bq]\n4[p][a][b][q]\n"
        )
    );
}

#[test]
fn mixed_ifs_distinguishes_braced_star_and_empty_quoted_defaults() {
    assert_eq!(
        run(r#"
            report() { printf '%s' "$#"; printf '[%s]' "$@"; echo; }
            unset z
            IFS=': '
            set -- ' :k' b
            report $*
            report ${*}
            report "${*}"
            report ${*}q
            set --
            x=' :X'
            report "${z:-$@}"
            report "${z:-$@}"$x
            report $x"${z:-$@}"
            report ${z:-"$@"}$x
            report $x${z:-"$@"}
            report "$@"$x
            report "$@"${z:-"$@"}$x
        "#),
        concat!(
            "2[k][b]\n3[][k][b]\n1[ :k:b]\n3[][k][bq]\n",
            "1[]\n2[][X]\n1[X]\n2[][X]\n2[][X]\n1[X]\n1[X]\n"
        )
    );
}

#[test]
fn indexed_subscripts_use_arithmetic_constants_but_associative_keys_stay_literal() {
    assert_eq!(
        run(r#"
            a=([010]=eight [10]=ten [13]=end)
            i=010
            declare -n ref='a[010]' via='a[i]'
            printf '[%s]' "${a[8]}" "${a[010]}" "${a[+010]}" "${a[0x8]}" "${a[2#1000]}"
            printf '[%s]' "${a[$i]}" "${a[i]}" "${a[ 010 ]}" "$ref" "$via"
            a[010]+=!
            printf '[%s]' "${a[8]}" "${a[10]}"
            a[-010]=six
            printf '[%s]' "${a[6]}" "${a[-010]}" "${!a[@]}"
            unset 'a[010]'
            printf '[%s]' "${a[8]-gone}" "${a[10]}"
            declare -A b=([010]=literal [8]=eight [08]=text)
            printf '[%s]' "${b[010]}" "${b[8]}" "${b[08]}"
            echo
        "#),
        concat!(
            "[eight][eight][eight][eight][eight]",
            "[eight][eight][eight][eight][eight]",
            "[eight!][ten][six][six][6][8][10][13][gone][ten]",
            "[literal][eight][text]\n"
        )
    );
}

#[test]
fn invalid_octal_indices_stop_the_command_line() {
    for operation in [r#"echo "${a[08]}""#, "a[08]=bad", "unset 'a[08]' b"] {
        let script = format!(
            r#"a=([8]=unexpected); b=kept; trap 'echo "status=$? b=${{b-unset}}"' EXIT; {operation}; echo unexpected"#
        );
        let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", &script])
            .stdin(Stdio::null())
            .output()
            .expect("run jsh");
        assert_eq!(output.status.code(), Some(1), "{script}: {output:?}");
        assert_eq!(output.stdout, b"status=1 b=kept\n", "{script}: {output:?}");
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(
            err.contains("value too great for base") && err.contains("08"),
            "{err}"
        );
    }
}

#[test]
fn list_defaults_distinguish_empty_lists_null_elements_and_empty_star_joins() {
    assert_eq!(
        run(r#"
            report() { printf '%s' "$#"; printf '[%s]' "$@"; echo; }
            set --
            a=()
            report "${@:+yes}" "${a[@]:+yes}"
            set -- ''
            a=('')
            report "${@:+yes}" "${a[@]:+yes}" "${@+yes}" "${a[@]+yes}"
            unset u
            IFS=:
            report ${u:-${@:+yes}} ${u:-${a[@]:-empty}} "${u:-${@:+yes}}" "${u:-${a[@]:-empty}}"
            set -- '' ''
            a=("$@")
            IFS=
            report "${*:-empty}" "${a[*]:-empty}" "${*:+yes}" "${a[*]:+yes}"
            report ${*:-empty} ${a[*]:-empty} ${*:+yes} ${a[*]:+yes}
            report "${@:+yes}" "${a[@]:+yes}"
            v=${*:-empty}
            w="${a[*]:-empty}"
            report "$v" "$w"
            IFS=:
            report "${*:+yes}" "${a[*]:-empty}"
        "#),
        concat!(
            "0[]\n4[][][yes][yes]\n4[yes][][][empty]\n4[empty][empty][][]\n",
            "2[yes][yes]\n2[yes][yes]\n2[empty][empty]\n2[yes][:]\n"
        )
    );
}

#[test]
fn substring_boundaries_skip_length_side_effects_only_out_of_range() {
    assert_eq!(
        run(r#"
            x='甲é🙂z'; i=0
            printf '[%s]' "${x: -4:1}" "${x: -3:-1}" "${x:2:-2}" \
                "${x:4:++i}" "${x:5:++i}" "${x: -5:++i}" \
                "${x: 9223372036854775807:++i}" "${x: -9223372036854775807-1:++i}" "$i"
        "#),
        "[甲][é🙂][][][][][][][1]"
    );
}
