//! Expected outputs recorded with Bash 5.2 in C.UTF-8. The corresponding
//! live comparisons run with the optional differential test suite.
use std::process::{Command, Stdio};

fn run(script: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .current_dir(dir.path())
        .env("LC_ALL", "C.UTF-8")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success() && out.stderr.is_empty(),
        "{script}: {out:?}"
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn named_classes_in_parameter_operators() {
    assert_eq!(
        run(r#"
        x=ab12-C_d9
        printf '%s\n' "${x//[[:digit:]]/X}" "${x//[![:alpha:]_]/.}" \
            "${x^^[[:lower:]]}" "${x#[[:alpha:]][[:alpha:]]}" "${x%[[:digit:]]}" \
            "${x/%[[:digit:]]/&!}" "${x/#[[:alpha:]]/!&}"
    "#),
        "abXX-C_dX\nab...C_d.\nAB12-C_D9\n12-C_d9\nab12-C_d\nab12-C_d9!\n!ab12-C_d9\n"
    );
}

#[test]
fn nocasematch_preserves_utf8_offsets_and_class_membership() {
    // U+0130 expands to two code points under full Unicode lowercasing.
    assert_eq!(
        run(r#"
        shopt -s nocasematch
        x=İzİ
        printf '%s\n' "${x//?/X}" "${x//i/Y}" "${x//z/Z}" "${x/[[:upper:]]/A}" "${x//[[:lower:]]/L}"
        [[ A == [[:upper:]] && A != [[:lower:]] && A == [a-z] ]] && echo case
    "#),
        "XXX\nYzY\nİZİ\nAzİ\nİLİ\ncase\n"
    );
}

#[test]
fn shell_patterns_keep_literal_quoting_and_active_wildcards_distinct() {
    assert_eq!(
        run(r#"
        p='[[:digit:]]'
        [[ 7 == $p && 7 != "$p" && '[[:digit:]]' == "$p" ]] && echo quoting
        [[ 12 == +([[:digit:]]) ]] && echo extended
        [[ '*abc' == *b* && '*abc' != '*' ]] && echo star
        case '*rest' in *t) echo wildcard;; esac
        case 4 in [[:digit:]]) echo digit;; esac
        [[ b != [z-a] && ']' == []a] ]] && echo brackets
    "#),
        "quoting\nextended\nstar\nwildcard\ndigit\nbrackets\n"
    );
}

#[test]
fn named_classes_in_directory_and_filename_components() {
    assert_eq!(
        run(r#"
        mkdir d1 dA d.
        touch d1/A.rs d1/1.rs dA/2.log d./2.log
        printf '%s\n' d[[:digit:]]/[[:alpha:]].rs d[[:alpha:]]/ d[![:digit:]]/*.log d1/"[[:digit:]]".rs
        shopt -s extglob
        printf '%s\n' d[[:digit:]]/@([[:alpha:]]|[[:digit:]]).rs
    "#),
        "d1/A.rs\ndA/\nd./2.log\ndA/2.log\nd1/[[:digit:]].rs\nd1/1.rs\nd1/A.rs\n"
    );
}

#[test]
fn expanded_conditional_operands_are_not_control_tokens() {
    assert_eq!(
        run(r#"
        for v in '!' '(' ')' ']]' '==' '&&' '||' '*'; do
            [[ "$v" == "$v" ]] && printf '<%s>' "$v"
        done
        q=']]'
        [[ "$q" == $q ]] && echo matched
        [[ ! ( a == b ) ]] && echo negated
    "#),
        "<!><(><)><]]><==><&&><||><*>matched\nnegated\n"
    );
}

#[test]
fn patsub_replacement_respects_quotes_escapes_and_shopt() {
    assert_eq!(
        run(r#"
            v=aBcDe
            rep='<&>'
            slash='\'
            for opt in -s -u; do
                shopt "$opt" patsub_replacement
                printf '%s\n' "${v//[[:upper:]]/$rep}" "${v//[[:upper:]]/"$rep"}" \
                    "${v/B/\&}" "${v/B/\\&}" "${v/B/<&>}" "${v/B/$slash&}"
            done
        "#),
        concat!(
            "a<B>c<D>e\na<&>c<&>e\na&cDe\na\\BcDe\na<B>cDe\na&cDe\n",
            "a<&>c<&>e\na<&>c<&>e\na&cDe\na\\&cDe\na<&>cDe\na\\&cDe\n",
        )
    );
}

#[test]
fn nested_replacement_words_are_expanded_once_before_matching() {
    assert_eq!(
        run(r#"
            v=xaax
            unset missing
            i=0
            printf '%s\n' "${v//x/${missing:-"&"&}}" "${v//x/$((5 & 3))}" \
                "${v//x/$(printf '<&>')}" "${v//x/$((++i))&}"
            echo "$i"
        "#),
        "&xaa&x\n1aa1\n<x>aa<x>\n1xaa1x\n1\n"
    );
}

#[test]
fn replacement_delimiters_and_anchors_are_only_active_at_top_level() {
    assert_eq!(
        run(r#"
            v='a/b/c'
            unset delim
            printf '%s\n' "${v//${delim:-/}/|}" "${v//$(printf /)/|}" "${v//\//|}" "${v//"a/b"/&!}"
            v='xx#x%x'
            printf '%s\n' "${v//#x/Y}" "${v//%x/Y}" "${v/#x/Y}" "${v/%x/Y}"
        "#),
        "a|b|c\na|b|c\na|b|c\na/b!/c\nxxY%x\nxx#xY\nYx#x%x\nxx#x%Y\n"
    );
}

#[test]
fn replacement_only_expands_a_complete_leading_tilde_prefix() {
    let output = run(r#"
        v=x
        suffix=tail
        printf '%s\n' "$HOME" "${v/x/~}" "${v/x/~/dir}" "${v/x/~:~}" \
            "${v/x/~*}" "${v/x/~?}" "${v/x/~[abc]}" "${v/x/~$suffix}" "${v/x/~'quoted'}"
    "#);
    let (home, values) = output.split_once('\n').unwrap();
    assert_eq!(
        values,
        format!("{home}\n{home}/dir\n{home}:~\n~*\n~?\n~[abc]\n~tail\n~quoted\n")
    );
}

#[test]
fn quoted_bracket_members_do_not_negate_or_create_ranges() {
    assert_eq!(
        run(r#"
            v='ab^-c'
            printf '%s\n' "${v//[\^a]/R}" "${v//[a\-c]/R}" "${v//["^"a]/R}" \
                "${v//[a"-"c]/R}" "${v//[^a]/R}" "${v//[a-c]/R}"
        "#),
        "RbR-c\nRb^RR\nRbR-c\nRb^RR\naRRRR\nRR^-R\n"
    );
}

#[test]
fn stars_choose_nonoverlapping_runs_in_both_directions() {
    assert_eq!(
        run(r#"
            x='雪/src/src/bin.雪.tar'
            printf '[%s]' "${x#*/}" "${x##*/}" "${x%.*}" "${x%%.*}" \
                "${x#*src*src*}" "${x%%*src*src*}"
            a=(xaaaabz xaabaxb ab abba 雪a雪b雪 '')
            printf '[%s]' "${a[@]//a**a*b/<&>}" "${a[@]//*/<&>}" \
                "${a[@]/#a*b/!}" "${a[@]/%a*b/!}"
        "#),
        concat!(
            "[src/src/bin.雪.tar][bin.雪.tar][雪/src/src/bin.雪][雪/src/src/bin][/bin.雪.tar][]",
            "[x<aaaab>z][x<aabaxb>][ab][abba][雪a雪b雪][]",
            "[<xaaaabz>][<xaabaxb>][<ab>][<abba>][<雪a雪b雪>][<>]",
            "[xaaaabz][xaabaxb][!][!a][雪a雪b雪][]",
            "[xaaaabz][x!][!][abba][雪a雪b雪][]"
        )
    );
}

#[test]
fn quoted_stars_at_the_end_of_a_substitution_follow_bash() {
    assert_eq!(
        run(r#"
            x='a*b*c'
            printf '[%s]' "${x#*\*}" "${x##*\*}" "${x//*\*/!}" "${x//a*\*/!}" \
                "${x/\**/!}" "${x/*"*"/!}"
            x='a*b*'
            printf '[%s]' "${x//*\*/!}" "${x/#*\*/!}" "${x/%*\*/!}" "${x//"*"*/!}"
        "#),
        "[b*c][c][a*b*c][!c][a!][a*b*c][!][!][!][a!]"
    );
}
