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
