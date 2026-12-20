use std::process::Command;

fn run_condition(name: &str, args: &[&str]) -> std::process::Output {
    let mut script = name.to_string();
    for arg in args {
        script.push_str(" '");
        script.push_str(&arg.replace('\'', "'\\''"));
        script.push('\'');
    }
    Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["-c", &script])
        .output()
        .expect("run jsh condition")
}

#[test]
fn bracket_requires_one_final_delimiter_and_preserves_literal_brackets() {
    for (name, args, status) in [
        ("test", vec!["]"], 0),
        ("test", vec!["]", "=", "]"], 0),
        ("[", vec![], 2),
        ("[", vec!["value"], 2),
        ("[", vec!["]"], 1),
        ("[", vec!["]", "]"], 0),
        ("[", vec!["]", "=", "]", "]"], 0),
        ("test", vec!["value", "]"], 2),
    ] {
        let output = run_condition(name, &args);
        assert_eq!(output.status.code(), Some(status), "{name} {args:?}");
        if status == 2 {
            assert!(!output.stderr.is_empty(), "missing diagnostic: {args:?}");
        }
    }
}

#[test]
fn operator_shaped_strings_obey_small_argument_rules() {
    for (args, status) in [
        (vec![], 1),
        (vec![""], 1),
        (vec!["!"], 0),
        (vec!["("], 0),
        (vec!["-n"], 0),
        (vec!["!", ""], 0),
        (vec!["!", "!"], 1),
        (vec!["!", "=", "!"], 0),
        (vec!["-n", "=", "-n"], 0),
        (vec!["(", "value", ")"], 0),
        (vec!["(", "", ")"], 1),
        (vec!["!", "(", "value", ")"], 1),
        (vec!["value", "-a", "other"], 0),
        (vec!["", "-o", "other"], 0),
        (vec!["", "-a", "other"], 1),
        (vec!["!", "-o", "x"], 0),
        (vec!["-n", "-a", ""], 1),
        (vec!["x", "-a", "!"], 0),
        (vec!["!", "-a", ""], 1),
        (vec!["!", "-z", ""], 1),
    ] {
        let output = run_condition("test", &args);
        assert_eq!(output.status.code(), Some(status), "test {args:?}");
        assert!(
            output.stderr.is_empty(),
            "test {args:?}: {:?}",
            output.stderr
        );
    }
}

#[test]
fn invalid_operands_are_never_accepted_as_successful_conditions() {
    for args in [
        vec!["x", "=", "x", "extra"],
        vec!["x", "=", "x", "-o"],
        vec!["", "=", "x", "-a"],
        vec!["x", "=", "x", "-o", "bad", "-eq", "1"],
        vec!["", "=", "x", "-a", "bad", "-eq", "1"],
        vec!["(", "x", "=", "x"],
        vec!["!", "!", "x"],
    ] {
        let output = run_condition("test", &args);
        assert_eq!(output.status.code(), Some(2), "test {args:?}");
        assert!(!output.stderr.is_empty(), "missing diagnostic: {args:?}");
    }
}

fn run_script(script: &str) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", script])
        .env_remove("BASH_ENV")
        .output()
        .expect("run jsh")
}

fn expect_condition(script: &str, stdout: &str) {
    let output = run_script(script);
    assert_eq!(output.status.code(), Some(0), "{script}: {output:?}");
    assert_eq!(output.stdout, stdout.as_bytes(), "{script}: {output:?}");
    assert!(output.stderr.is_empty(), "{script}: {output:?}");
}

#[test]
fn conditional_operator_syntax_survives_quoting_and_expansion() {
    expect_condition(
        r#"set -u
for x in '&&' '||' '!' '(' ')' '-n' '-v' '==' '=~' ']]'; do
    [[ "$x" && $x == "$x" ]] || exit 1
done
[[ \&\& && \|\| && \-n && \! && \( && \) && \]\] && ! "" ]] || exit 1
[[ -n -eq && ! -z == && -n =~ ]] || exit 1
[[ ( -n -gt ) || "${missing:?unexpected expansion}" ]] || exit 1
[[ '!' && '-z' && '&&' && '||' ]] || exit 1
[[ "中文" == "中"* && "a*b" == a\*b && abc != "a*" ]]"#,
        "",
    );
}

#[test]
fn conditional_expands_operands_only_after_selecting_a_test() {
    expect_condition(
        r#"set -u
unset missing x
i=0
[[ yes || ( "$missing" && $((i++)) ) ]] || exit 1
[[ "" && ${x:=never} || 0 -eq i++ && "$i" == 1 ]] || exit 1
[[ ( "" || ${x:=ok} ) && "$x" == ok ]] || exit 1
[[ i++ -eq $i && $i == 2 ]] || exit 1
a=(a b c)
[[ -v a[i++] && "$i" == 3 ]] || exit 1
echo "$x:$i""#,
        "ok:3\n",
    );
}

#[test]
fn variable_presence_follows_the_array_type_and_expands_keys_once() {
    expect_condition(
        r#"set -u
declare -A m=([0]=zero [1]=one)
i=0
[[ -v m && ! -v m[0+1] && ! -v m[@] && ! -v m[*] ]] || exit 1
[[ ! -v m[i++] && $i == 0 ]] || exit 2
[[ -v 'm[$i]' ]] && [ -v 'm[$i]' ] && test -v 'm[$i]' || exit 3
key='$i'
[[ ! -v m[$key] ]] || exit 4
arr=([2]=two [10]=ten)
declare -n ref=arr
[[ ! -v ref && -v ref[@] && -v ref[-1] && -v ref[i+2] ]] || exit 5
declare -n item='arr[2]'
[[ ! -v item && ! -v item[i++] && $i == 1 ]] || exit 6
[[ -v RANDOM && -v 0 && ! -v 1 ]]"#,
        "",
    );
}

#[test]
fn variable_presence_propagates_unbound_and_invalid_index_errors() {
    for (subscript, status) in [("missing_index", 127), ("1/0", 1), ("08", 1)] {
        for test in ["[[ -v 'a[k]' ]]", "test -v 'a[k]'", "[ -v 'a[k]' ]"] {
            let test = test.replace("[k]", &format!("[{subscript}]"));
            let script = format!("unset missing_index; set -u; a=(x); {test}; echo unreachable");
            let output = run_script(&script);
            assert_eq!(output.status.code(), Some(status), "{script}: {output:?}");
            assert!(output.stdout.is_empty(), "{script}: {output:?}");
            assert!(!output.stderr.is_empty(), "{script}: {output:?}");
        }
    }
}

#[test]
fn regex_captures_are_immediately_visible_and_skips_leave_them_untouched() {
    expect_condition(
        r#"set -u
[[ abc =~ ^(a)(b)c$ && ${BASH_REMATCH[1]} == a && ${BASH_REMATCH[2]} == b ]] || exit 1
[[ yes || abc =~ ^(z)$ ]] || exit 1
[[ "" && abc =~ ^(x)$ || ${BASH_REMATCH[1]} == a ]] || exit 1
[[ ${BASH_REMATCH[2]}c =~ ^(b)(c)$ && ${BASH_REMATCH[2]} == c ]] || exit 1
echo "${BASH_REMATCH[*]}""#,
        "bc b c\n",
    );
}

#[test]
fn invalid_regex_status_depends_on_negation_and_grouping() {
    expect_condition(
        r#"bad='['
[[ x =~ $bad ]]; echo "$?:${PIPESTATUS[*]}"
[[ x =~ $bad && yes ]]; echo "$?"
[[ x =~ $bad || yes ]]; echo "$?"
[[ ! x =~ $bad ]]; echo "$?"
[[ ! ! x =~ $bad ]]; echo "$?"
[[ ! ( ! x =~ $bad ) ]]; echo "$?""#,
        "2:2\n2\n0\n0\n2\n1\n",
    );
}

#[test]
fn trace_only_reports_expanded_tests_and_preserves_quote_boundaries() {
    let output = run_script(
        r#"PS4='+ '; set -ux
[[ "" && "$missing" || ( $(printf abc) == "a"* && "中文" == "中文" ) ]]"#,
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "+ [[ -n '' ]]\n++ printf abc\n+ [[ abc == \\a* ]]\n+ [[ 中文 == \\中\\文 ]]\n",
    );
}

#[test]
fn conditional_nesting_and_repeated_bangs_do_not_use_the_native_stack() {
    let grouped = format!(
        "{}$(echo unreachable >&2){}",
        "( ".repeat(4096),
        " )".repeat(4096)
    );
    let script = format!("set -u; [[ '' && {grouped} || {}yes ]]", "! ".repeat(8192));
    expect_condition(&script, "");
}
