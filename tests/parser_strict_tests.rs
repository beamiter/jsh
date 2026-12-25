use jsh::parser::{is_incomplete, parse};
use std::process::Command;

fn assert_incomplete(source: &str) {
    assert!(
        is_incomplete(source),
        "input was not incomplete: {source:?}"
    );
    let error = parse(source).expect_err("strict parser accepted incomplete input");
    assert_eq!(error.to_string(), "incomplete input", "source: {source:?}");
}

#[test]
fn strict_parser_rejects_unclosed_quotes_and_substitutions() {
    for source in [
        "echo 'unterminated",
        "echo \"unterminated",
        "echo $'unterminated",
        "echo $(printf hi",
        "echo ${value:-fallback",
        "echo <(printf hi",
        "echo >(printf hi",
        "echo `printf hi",
        "echo $(printf 'unterminated",
        "a=(\"unterminated)",
    ] {
        assert_incomplete(source);
    }
}

#[test]
fn arithmetic_openers_are_adjacent_and_nested_subshells_still_parse() {
    assert!(parse("for ( (i=0;i<1;i++)); do echo ok; done").is_err());
    for source in [
        "for ((i=0;i<1;i++)); do ((x <<= 1)); done",
        "( (echo hi) )",
        "((echo hi) )",
        "((echo hi) || echo no)",
    ] {
        parse(source).unwrap_or_else(|error| panic!("{source:?}: {error}"));
    }
}

#[test]
fn command_and_process_substitutions_respect_quoted_delimiters() {
    for source in [
        r#"echo $(printf '%s' ")")"#,
        r#"echo <(printf '%s' ")")"#,
        r#"echo >(printf '%s' ")")"#,
        r#"echo ${value:-"}"}"#,
        "echo $(printf ok # \" $( ${ <(\n)\n",
    ] {
        assert!(!is_incomplete(source), "input was incomplete: {source:?}");
        parse(source).unwrap_or_else(|error| panic!("{source:?}: {error}"));
    }
}

#[test]
fn standalone_braces_are_words_outside_reserved_positions() {
    let source = r#"
        printf 'argument:%s\n' { }
        { printf 'group:%s\n' }; }
        for item in { }; do printf 'loop:%s\n' "$item"; done
        case } in }) printf 'case:}\n';; esac
        [[ { == '{' ]] && printf 'conditional:{\n'
        read -r brace <<< }
        printf 'redirect:%s\n' "$brace"
    "#;
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", source])
        .output()
        .expect("run jsh");
    assert!(output.status.success(), "{:?}", output.stderr);
    assert!(output.stderr.is_empty(), "{:?}", output.stderr);
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "argument:{\nargument:}\ngroup:}\nloop:{\nloop:}\ncase:}\nconditional:{\nredirect:}\n"
    );
}

#[test]
fn comments_and_here_docs_do_not_activate_embedded_syntax() {
    let comment = "echo ok # ' \" $' $( ${ <( >( | &&";
    assert!(!is_incomplete(comment));
    parse(comment).expect("comment punctuation must remain inert");

    let here_doc = "cat <<'EOF'\n' \" $' $( ${ <( >( | && \\\nEOF\necho done\n";
    assert!(!is_incomplete(here_doc));
    parse(here_doc).expect("here-doc body punctuation must remain inert");
}

#[test]
fn missing_here_doc_delimiter_is_incomplete() {
    assert_incomplete("cat <<EOF\nbody\n");
    assert_incomplete("cat <<END <<END\nfirst\nEND\nsecond\n");
    assert_incomplete("cat 4<<-END\nbody\n");
    assert_incomplete("echo $(cat <<END\nliteral )\nEND\n");
    assert_incomplete("echo $(cat <<END\nliteral )\n");
}

#[test]
fn nested_here_docs_and_case_labels_do_not_close_a_substitution() {
    for source in [
        "echo $(cat <<'END'\n' \" $( ! )\\\nEND\n)",
        "cat <(case x in x) printf ok;; esac)",
        "a=(\"$(cat <<END\nword )\nEND\n)\" tail)",
        "printf '%s' \"$(case x in x) cat <<A <<B\nfirst (\nA\nsecond )\nB\n;; esac)\"",
        "echo $(n=2; ((n<<=1)); echo $n)",
    ] {
        assert!(!is_incomplete(source), "input was incomplete: {source:?}");
        parse(source).unwrap_or_else(|error| panic!("{source:?}: {error}"));
    }
}

#[test]
fn excessive_substitution_nesting_is_a_syntax_error() {
    for (open, close) in [
        ("$(case x in x) echo ", ";; esac)"),
        ("\"$(echo ", ")\""),
        ("<(echo ", ")"),
        ("${x:-", "}"),
    ] {
        let script = format!("echo {}x{}", open.repeat(1024), close.repeat(1024));
        let error = parse(&script).expect_err("excessive substitution depth");
        assert!(error.to_string().contains("nesting"), "{open}: {error}");
        assert!(!is_incomplete(&script));
    }
}

#[test]
fn command_mode_returns_syntax_status_two() {
    for source in [
        "echo '",
        "echo \"",
        "echo $'",
        "echo $(echo",
        "echo ${value",
        "echo <(echo",
        "echo >(echo",
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["-c", source])
            .output()
            .expect("run jsh");
        assert_eq!(output.status.code(), Some(2), "source: {source:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("incomplete input"),
            "source: {source:?}, stderr: {:?}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn a_newline_already_terminates_a_bare_pipeline_prefix() {
    for source in ["!\n;", "{ !\n; }", "( ! ! # note\n; )", "time -p !\n; true"] {
        assert!(parse(source).is_err(), "{source:?}");
        assert!(!is_incomplete(source), "{source:?}");
    }
    for source in ["!", "{ !\n}", "( ! !; )", "time !;\n\ntrue"] {
        parse(source).unwrap_or_else(|error| panic!("{source:?}: {error}"));
    }
}

#[test]
fn empty_compound_bodies_are_syntax_errors() {
    // bash rejects an empty body with status 2; `while do done` used to parse
    // as an endless loop with no condition.
    for source in [
        "while do done",
        "until do done",
        "{ }",
        "f() { }",
        "( )",
        "if then fi",
        "if true; then fi",
        "if true; then :; else fi",
        "if true; then :; elif then :; fi",
        "for i in a; do done",
        "for ((;;)); do done",
        "select x in a; do done",
    ] {
        assert!(!is_incomplete(source), "input was incomplete: {source:?}");
        assert!(parse(source).is_err(), "parser accepted {source:?}");
        let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", source])
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run jsh");
        assert_eq!(output.status.code(), Some(2), "source: {source:?}");
    }
}

#[test]
fn unfinished_compound_bodies_stay_incomplete() {
    for source in [
        "while true; do",
        "if true; then",
        "{",
        "(",
        "f() {",
        "{ printf '%s' }",
    ] {
        assert_incomplete(source);
    }
    for source in ["}", "! }", ": | }"] {
        assert!(parse(source).is_err(), "parser accepted {source:?}");
    }
    // An empty case arm is still valid.
    parse("case x in a) ;; esac").expect("empty case arm");
}

#[test]
fn malformed_function_headers_never_invoke_the_name_or_a_valid_prefix() {
    for source in [
        "echo() echo ignored",
        "echo (bad",
        "function echo( { :; }",
        "function echo() printf ignored",
        "echo() if true; then fi",
        "function f [[ x ; echo bad",
        "f() [[ x ]] trailing",
        "function f [[ x ]] 2>&1 invalid",
        "function f (echo yes) echo trailing; f",
        "f() { :; } echo trailing",
    ] {
        let program = format!("echo prefix; {source}");
        for mode in ["-c", "-nc"] {
            let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
                .args([mode, &program])
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(2), "{mode} {source:?}");
            assert!(output.stdout.is_empty(), "{mode} {source:?}");
            assert!(!output.stderr.is_empty(), "{mode} {source:?}");
        }
    }
    for source in ["f(", "f()", "function f (", "function f ()\n", "f() [[ x"] {
        assert_incomplete(source);
    }
}

#[test]
fn function_parens_are_distinct_from_subshell_and_arithmetic_bodies() {
    for source in [
        "coproc (printf ok); wait",
        "coproc (( i += 1 )); wait",
        "f() { [[ -n a ]] }",
        "if [[ -n x ]] then echo yes; fi",
        "f() [[ -n x ]] 2>&1",
    ] {
        parse(source).unwrap_or_else(|error| panic!("{source}: {error}"));
    }
    let program = r#"
        n=2
        function isolated (n=4; echo "$n")
        function increment (( n += 1 ))
        match() [[ "$1" == x* ]] && echo defined
        function differs () [[ "$1" != "$2" ]]
        isolated
        increment
        echo "$n"
        match xray && echo yes
        match nay || echo no
        differs a b && echo different
        differs a a || echo same
    "#;
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-c", program])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(output.stdout, b"defined\n4\n3\nyes\nno\ndifferent\nsame\n");
}
