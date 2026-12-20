//! Process-isolated redirection regressions. Bash is an independent oracle for
//! the supported shell forms; typed commands have direct jsh expectations.
use std::path::Path;
use std::process::{Command, Output};

fn run(binary: &str, cwd: &Path, script: &str) -> Output {
    Command::new(binary)
        .args(["-c", script])
        .current_dir(cwd)
        .env_remove("BASH_ENV")
        .output()
        .expect("run shell")
}

fn compare(script: &str, files: &[&str]) {
    let bash_dir = tempfile::tempdir().unwrap();
    let jsh_dir = tempfile::tempdir().unwrap();
    let expected = run("/bin/bash", bash_dir.path(), script);
    let actual = run(env!("CARGO_BIN_EXE_jsh"), jsh_dir.path(), script);
    assert_eq!(
        actual.status.code(),
        expected.status.code(),
        "{script}\njsh stderr: {}",
        String::from_utf8_lossy(&actual.stderr)
    );
    assert_eq!(
        actual.stdout,
        expected.stdout,
        "{script}\njsh stderr: {}",
        String::from_utf8_lossy(&actual.stderr)
    );
    for file in files {
        assert_eq!(
            std::fs::read(jsh_dir.path().join(file)).ok(),
            std::fs::read(bash_dir.path().join(file)).ok(),
            "{script}: file {file}"
        );
    }
}

#[test]
fn failed_redirect_prevents_builtin_function_group_and_external_execution() {
    for command in [
        "printf EXECUTED",
        "f",
        "{ printf EXECUTED; }",
        "(printf EXECUTED)",
        "/bin/sh -c 'printf EXECUTED'",
        "command /bin/sh -c 'printf EXECUTED'",
    ] {
        let script = format!(
            "f() {{ printf EXECUTED; }}; {command} > absent/output; printf '|%s\\n' \"$?\""
        );
        compare(&script, &[]);
    }
}

#[test]
fn redirects_without_commands_create_files_and_assignments_keep_error_status() {
    compare("> empty; printf old > truncated; > truncated; value=kept > absent/output; printf '<%s>:%s\\n' \"$value\" \"$?\"", &["empty", "truncated"]);
    compare("a=$(false) > empty; printf '%s\\n' $?", &["empty"]);
    compare("unset empty; $empty > created", &["created"]);
}

#[test]
fn failed_redirect_obeys_errexit_and_conditional_recovery() {
    compare(
        "set -e; printf NEVER > absent/output; printf ALSO_NEVER",
        &[],
    );
    compare(
        "set -e; printf NEVER > absent/output || printf recovered; printf after",
        &[],
    );
    compare(
        "trap 'printf ERR' ERR; printf NEVER > absent/output; printf after",
        &[],
    );
}

#[test]
fn redirects_apply_left_to_right_and_restore_after_partial_failure() {
    compare("printf payload > first > second; printf visible; printf NEVER > failed_first > absent/output; printf '|%s\\n' $?", &["first", "second", "failed_first"]);
    compare("/bin/sh -c 'printf out; printf err >&2' > first 2>&1; /bin/sh -c 'printf out; printf err >&2' 2>&1 > second; printf visible", &["first", "second"]);
    compare(
        "printf NEVER 2> errors > absent/output; printf visible",
        &[],
    );
}

#[test]
fn temporary_descriptors_return_to_their_originally_closed_state() {
    compare(": 3> out; printf NEVER >&3; printf '|%s\\n' $?", &["out"]);
    compare(
        "f() { printf function; }; f 3> out; printf NEVER >&3; printf '|%s\\n' $?",
        &["out"],
    );
    compare(
        "{ printf group; } 3> out; printf NEVER >&3; printf '|%s\\n' $?",
        &["out"],
    );
}

#[test]
fn refused_descriptor_assignment_closes_the_process_substitution_writer() {
    // Limit the read so an accidentally retained writer reports a timeout
    // instead of hanging the test in `wait`. EOF returns 1 in both shells.
    compare(
        r#"readonly fd=91; : {fd}> >(read -r -t 2 value; echo "$?"); status=$?; wait "$!"; echo "$status:$fd""#,
        &[],
    );
}

#[test]
fn refused_descriptor_assignment_skips_the_command_and_preserves_move_sources() {
    compare(
        r#"printf 'payload\n' > input
           exec 5<input
           readonly fd=91
           printf NEVER {fd}<&5-
           status=$?
           read -r line <&5
           echo "$status:$fd:$line""#,
        &[],
    );
    for script in [
        "a=(91); readonly a; i=0; printf NEVER {a[i++]}>out; echo \"$?:${a[0]}:$i\"",
        "declare -A a=([fd]=91); readonly a; printf NEVER {a[fd]}>out; echo \"$?:${a[fd]}\"",
        "set -e; readonly fd=91; printf NEVER {fd}>out || echo UNREACHED",
        "a=(); printf NEVER {a[-1]}>out || echo recovered",
        "a=(); printf NEVER {a[1/0]}>out; echo UNREACHED",
        "set -u; printf NEVER {a[missing_index]}>out; echo UNREACHED",
    ] {
        compare(script, &["out"]);
    }
}

#[test]
fn backup_descriptors_cannot_become_user_duplication_sources() {
    // Before this fix stdout was saved using dup(), which could make a closed
    // user descriptor look open or be overwritten by a later redirection.
    for fd in [3, 10, 11, 12] {
        let dir = tempfile::tempdir().unwrap();
        let output = run(
            env!("CARGO_BIN_EXE_jsh"),
            dir.path(),
            &format!("printf NEVER > out 1>&{fd}; printf '|%s\\n' $?"),
        );
        assert_eq!(output.stdout, b"|1\n", "{:?}", output);
        assert_eq!(std::fs::read(dir.path().join("out")).unwrap(), b"");
    }
    compare(
        "printf payload > out 10>&1 11>&10; printf visible",
        &["out"],
    );
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        "fd=10; printf NEVER > out 1>&$fd; printf '|%s\\n' $?",
    );
    assert_eq!(output.stdout, b"|1\n");
}

#[test]
fn noclobber_preserves_existing_files_and_explicit_override_works() {
    compare("printf original > out; set -C; printf NEVER > out; printf '%s\\n' $?; cat out; printf replacement >| out; cat out; printf tail >> out; cat out", &["out"]);
    compare("printf original > out; set -C; /bin/sh -c 'printf NEVER' > out; printf '%s\\n' $?; cat out; /bin/sh -c 'printf replaced' 1>| out; cat out", &["out"]);
    compare("printf original > out; set -C; printf NEVER &> out; printf '%s\\n' $?; printf appended &>> out; cat out", &["out"]);
}

#[test]
fn noclobber_handles_symlinks_and_nonregular_outputs() {
    compare("printf original > out; ln -s out link; set -C; printf NEVER > link; printf '%s\\n' $?; cat out; printf ok > /dev/null; printf '%s\\n' $?; printf new > created", &["out", "created"]);
    compare(
        "ln -s missing link; set -C; printf NEVER > link; printf '%s\\n' $?",
        &["missing"],
    );
}

#[test]
fn redirection_expansion_requires_exactly_one_filename() {
    compare(
        "file='two words'; printf NEVER > $file; printf '%s\\n' $?; printf ok > \"$file\"",
        &["two words"],
    );
    compare(
        ": > a.txt; : > b.txt; printf NEVER > *.txt; printf '%s\\n' $?",
        &["a.txt", "b.txt"],
    );
    compare("unset file; printf NEVER > $file; printf '%s\\n' $?", &[]);
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        "set -u; printf NEVER > $missing; printf ALSO_NEVER",
    );
    // Bash's script shell exits with 127 on an unset variable.
    assert_eq!(output.status.code(), Some(127));
    assert!(output.stdout.is_empty());
}

#[test]
fn invalid_descriptor_duplication_fails_and_closed_descriptors_are_idempotent() {
    compare("printf NEVER 1>&99; printf '%s\\n' $?; : 99>&-; printf '%s\\n' $?; printf NEVER 2>&bad; printf '%s\\n' $?", &[]);
}

#[test]
fn exec_without_program_keeps_redirects() {
    compare("exec 3> out; printf first >&3; printf second >&3; exec 3>&-; printf NEVER >&3; printf '|%s\\n' $?; cat out", &["out"]);
    compare("exec > out; printf first; printf second", &["out"]);
}

#[test]
fn reopened_standard_fds_survive_exec_and_here_strings() {
    compare("/bin/sh -c 'printf payload' 1>&- > out; cat out", &["out"]);
    compare(
        "cat 0<&- <<< 'hello world'; read line 0<&- <<< 'another line'; printf '<%s>\\n' \"$line\"",
        &[],
    );
    compare(
        "cat <<< '$literal'; value='two words'; cat <<< \"$value\"",
        &[],
    );
}

#[test]
fn large_here_documents_are_complete_and_private_file_failures_are_errors() {
    let dir = tempfile::tempdir().unwrap();
    let body = "x".repeat(90_000);
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        &format!("wc -c <<'EOF'\n{body}\nEOF\n"),
    );
    assert!(output.status.success(), "{:?}", output);
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "90001");
    let failed = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["-c", "printf NEVER <<< hello"])
        .env("TMPDIR", dir.path().join("absent"))
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(1));
    assert!(failed.stdout.is_empty());
    assert!(!failed.stderr.is_empty());
}

#[test]
fn typed_functions_and_bindings_honor_redirection_failures() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(env!("CARGO_BIN_EXE_jsh"), dir.path(), "def add a:int b:int {|a,b| $a + $b}; add 2 3 > value; printf before; add 4 5 > absent/output; printf '|%s\\n' $?; let ignored = 42 > absent/output; printf '|%s\\n' $?");
    assert!(output.status.success(), "{:?}", output);
    assert_eq!(String::from_utf8_lossy(&output.stdout), "before|1\n|1\n");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("value"))
            .unwrap()
            .trim(),
        "5"
    );
}

#[test]
fn nested_redirects_cannot_close_or_replace_an_ancestors_backup() {
    // Some Bash versions expose or close their own fd-10 backup in these
    // cases, so assert the intended descriptor isolation directly.
    for script in [
        "f() { exec 10>&-; }; f > out; printf after",
        "f() { exec 10>inner; }; f >out; printf after; printf inner >&10; exec 10>&-",
        "g() { exec 10>&-; exec 11>&-; exec 12>&-; }; f() { g > inner; printf outer; }; f > out; printf after",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let output = run(env!("CARGO_BIN_EXE_jsh"), dir.path(), script);
        assert!(output.status.success(), "{script}: {output:?}");
        assert_eq!(output.stdout, b"after", "{script}: {output:?}");
        assert!(output.stderr.is_empty(), "{script}: {output:?}");
        if script.starts_with("g()") {
            assert_eq!(std::fs::read(dir.path().join("out")).unwrap(), b"outer");
        } else {
            assert_eq!(std::fs::read(dir.path().join("out")).unwrap(), b"");
        }
        if script.contains("printf inner") {
            assert_eq!(std::fs::read(dir.path().join("inner")).unwrap(), b"inner");
        }
    }
}

#[test]
fn exec_replaces_the_shell_and_preserves_argv_and_status() {
    compare(
        "exec /bin/sh -c 'printf \"<%s>\" \"$1\"; exit 7' worker 'a b'; printf NEVER",
        &[],
    );
    compare("exec -a custom /bin/sh -c 'printf \"%s\" \"$0\"'", &[]);
    compare("exec jsh_no_such_exec_program_861f725a; printf NEVER", &[]);
    compare(
        "shopt -s execfail; exec jsh_no_such_exec_program_861f725a; printf '|%s' $?",
        &[],
    );
    let dir = tempfile::tempdir().unwrap();
    let empty_env = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        "export JSH_EXEC_TEST=present; exec -c /usr/bin/env",
    );
    assert!(empty_env.status.success());
    assert!(empty_env.stdout.is_empty(), "{empty_env:?}");

    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        "printf '%s:' $$; exec /bin/sh -c 'printf %s $$'",
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let (before, after) = text.split_once(':').unwrap();
    assert_eq!(before, after, "exec must retain its process ID");
}

#[test]
fn here_docs_preserve_blank_lines_carriage_returns_and_trailing_newlines() {
    compare("cat <<'EOF'\n\nfirst\r\n\nlast\nEOF\n", &[]);
    compare("cat <<- 'EOF'\n\tfirst\n\t\n\tlast\n\tEOF\n", &[]);
}

#[test]
fn input_only_substitution_reads_the_expanded_filename_in_the_caller() {
    let dir = tempfile::tempdir().unwrap();
    let payload = format!("{} text\r\nline\r", "中文".repeat(12_000));
    std::fs::write(dir.path().join("two words"), format!("{payload}\n\n")).unwrap();
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        r#"
            files=('two words')
            i=0
            first=$(<"${files[i++]}")
            second=$(0<"${path:=two words}")
            printf '%s|%s|%s|%s|%s' "$?" "$i" "$path" "$first" "$second"
        "#,
    );
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty());
    assert_eq!(
        output.stdout,
        format!("0|1|two words|{payload}|{payload}").as_bytes()
    );
}

#[test]
fn only_a_single_stdin_file_redirect_reads_substitution_output() {
    compare(
        r#"
            printf 'one two\n' >a
            printf '[%s]' "$(<a)" "$(<a;)" "$(<a 2>/dev/null)" "$(<a <a)"
            printf '[%s]' "$(1<a)" "$(x=1 <a)" "$(: <a)" "$(<a | cat)" "$(<<<text)"
            printf '[%s]' "$(printf '%s' "$(<a)")" "$(<"$(printf a)")"
            printf '[%s]' "$(< <(printf pipe))"
            set -- $(<a); printf '%s:%s:%s' "$#" "$1" "$2"
        "#,
        &[],
    );
}

#[test]
fn substitution_errors_and_the_rightmost_status_propagate() {
    compare(
        r#"
            printf ok >aa; : >ab
            x=$(<aa) y=$(<missing); printf '[%s:%s:%s]' "$?" "$x" "$y"
            y=$(<missing) x=$(<aa); printf '[%s:%s:%s]' "$?" "$x" "$y"
            z=$(<a*); printf '[%s:%s]' "$?" "$z"
            set -u; printf NEVER "$(<"$missing")"; printf NEVER
        "#,
        &[],
    );
    compare("set -e; result=$(<missing); printf NEVER", &[]);
}

#[test]
fn nounset_observes_earlier_expansions_in_words_assignments_and_redirects() {
    for command in [
        r#"echo "${x:=ok}" "$x" "${x}" $x "$x.txt" "$((y=42))" "$y""#,
        r#"a="${x:=ok}$x" b=$a; echo "$a:$b:$x""#,
        r#"a="${x:=ok}$x" b=$x /bin/sh -c 'echo "$a:$b"'; echo "$x""#,
        r#"a=("${x:=ok}" "$x") b=$a; echo "${a[*]}:$b""#,
        r#"a=("${x:=ok}" "$x") b=$x /bin/sh -c 'echo "$a:$b"'"#,
        r#"a=(~ {a,b} {1..3} [${x:=key}]="$x") /bin/sh -c 'echo "$a"'"#,
        r#"declare -a a=("${x:=ok}" "$x") b="$a"; echo "${a[*]}:$b""#,
        r#"declare -A a=([k]="${x:=ok}" [v]="$x"); echo "${a[k]}:${a[v]}""#,
        r#"printf value >"${x:=file}$x"; echo "$(<"$x$x")"; cat <<<"${y:=ok}$y""#,
        r#"x=set; echo "${x:-$unset_y}" "${unset_y:+$y}" "${x:+$x}""#,
    ] {
        compare(
            &format!("unset a b x y unset_y; set -u; {command}"),
            &["filefile"],
        );
    }
}

#[test]
fn refused_array_attributes_keep_earlier_bindings_and_expand_later_words() {
    for command in [
        r#"declare -ar a=(7 8); f(){ local a=(0 1) b=($a z); echo "$?:${b[*]}"; }; f"#,
        r#"declare -n a=(x); echo "$?:${a[*]}"; declare -p a"#,
        r#"declare -an a=(x); echo "$?:${a[*]}"; declare -p a"#,
        r#"a=(old); declare +a a=(new); echo "$?:${a[*]}""#,
    ] {
        compare(command, &[]);
    }
}

#[test]
fn selected_unbound_parameters_stop_before_later_substitutions_and_redirects() {
    for command in [
        r#"echo "$(printf seen >>before)" "${x:-$y}" "$(touch after)""#,
        r#"a="${x:=$y}" b=$(touch after) /bin/echo NEVER"#,
        r#"a=("${x:-$y}" "$(touch after)") /bin/echo NEVER"#,
        r#"a=([$y]=value "$(touch after)") /bin/echo NEVER"#,
        r#"a=("$y") b=$(touch after)"#,
        r#"declare -a a=("$(printf seen >>before)" "$y") b=$(touch after)"#,
        r#"declare -A a=([one]="${x:-$y}" [two]="$(touch after)")"#,
        r#"export a=("$y")"#,
        r#"echo "${x[$y]:-$(touch after)}""#,
        r#"x=word; echo "${x/$y/$(touch after)}""#,
        r#"echo "${#y}" "$(touch after)""#,
    ] {
        compare(
            &format!("printf original >out; unset a b x y; set -u; {command} >out; echo NEVER"),
            &["out", "before", "after"],
        );
    }
}

#[test]
fn nounset_preserves_typed_bindings_and_skips_a_failed_let_redirect() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        r#"set -u; unset x y; let name = "${x:=ok}$x"; echo "$name"
           let other = "$y" "$(touch after)" >out; echo NEVER"#,
    );
    assert_eq!(output.status.code(), Some(127));
    assert_eq!(output.stdout, b"okok\n");
    assert!(!dir.path().join("after").exists());
    assert!(!dir.path().join("out").exists());
}

#[test]
fn closing_an_unset_descriptor_does_not_poison_a_later_assignment() {
    compare("unset fd; set -u; : {fd}>&-; status=$?; echo $status", &[]);
}

#[test]
fn nounset_checks_path_roots_and_stops_expansion_within_a_word() {
    for script in [
        r#"set -u; unset absent; echo "$absent.txt"; echo NEVER"#,
        r#"set -u; unset absent; echo "$(<"$absent.txt")"; echo NEVER"#,
        r#"set -u; unset absent; v="$(<$absent)$(touch marker)"; echo NEVER"#,
        r#"set -u; unset absent; printf '%s' "$(<$absent)$(touch marker)"; echo NEVER"#,
        r#"set -u; name=sample; printf contents >"$name.txt"; echo "$(<"$name.txt")""#,
    ] {
        compare(script, &["marker"]);
    }

    let dir = tempfile::tempdir().unwrap();
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        r#"set -u; let path = {"name":"sample"}; printf abc >sample; echo "$path.name" "$(<$path.name)""#,
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"sample abc\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn a_previously_queued_trap_does_not_cancel_a_file_open() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        r#"echo payload >input; trap 'echo caught' INT
           v=$(kill -s INT $$)$(<input); echo "status=$? value=$v""#,
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"caught\nstatus=0 value=payload\n");
}

#[test]
fn backticks_preserve_escapes_for_the_inner_command() {
    compare(
        r#"one=`printf 'a\nb\n'`
        two="`printf '%s' a\ b`"
        three=`printf '%s' 'left\
right'`
        printf '[%s][%s][%s]\n' "$one" "$two" "$three"
        cat <<END
`printf '%s' '\$arg \"quoted\"'`
`printf '%s' \`printf inner\``
END
"#,
        &[],
    );
}

#[test]
fn command_substitution_discards_nuls_before_trimming_trailing_line_feeds() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        r#"printf 'a\0b\nc\0\n\0' >data
           printf '[%s][%s]' "$(<data)" "$(printf 'a\0b\nc\0\n\0')""#,
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"[ab\nc][ab\nc]");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr)
            .matches("ignored null byte in input")
            .count(),
        2,
    );
}

#[test]
fn here_docs_share_a_header_but_consume_each_body_once_in_source_order() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        r#"cat <<END <<END
ignored
END
printf wrong >marker
END
cat 3<<LEFT 4<<RIGHT <&4
left
LEFT
right
RIGHT
cat 5<<<"two words" <&5
printf done
"#,
    );
    assert!(!dir.path().join("marker").exists(), "executed a body line");
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout,
        b"printf wrong >marker\nright\ntwo words\ndone"
    );
}

#[test]
fn probing_select_syntax_keeps_here_documents_out_of_the_command_stream() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        r#"cat <<END | from-json | select name
[{"name":"Ada","extra":1}]
END
cat <<END | select name 2>/dev/null
touch marker
END
echo done"#,
    );
    assert!(output.status.success(), "{output:?}");
    assert!(!dir.path().join("marker").exists());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Ada") && !stdout.contains("extra"),
        "{output:?}"
    );
    assert!(stdout.ends_with("done\n"), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[test]
fn here_docs_expand_only_substitutions_and_keep_literal_shell_syntax() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        r#"v="hello world"
cat <<END
"$v" '$v' \$v \" \\ \t ~ {a,b} <(touch marker)
${v// /-} $(printf yes) $((2 + 3)) $[7+8] `printf text`
END
cat <<E"ND"
$(touch marker) $v
END
"#,
    );
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert!(!dir.path().join("marker").exists(), "executed literal text");
    assert_eq!(
        output.stdout,
        br#""hello world" 'hello world' $v \" \ \t ~ {a,b} <(touch marker)
hello-world yes 5 15 text
$(touch marker) $v
"#
    );
}

#[test]
fn here_doc_continuations_are_folded_before_delimiter_and_tab_checks() {
    compare(
        "cat <<-END \\\n| cat\n\tone\\\n\ttwo\n\tthree\\\\\n\tEN\\\nD\ncat <<'E'\nword\\\nE\n",
        &[],
    );
    compare("cat <<A | cat <<B\nleft\nA\nright\nB\necho end", &[]);
    compare("cat <<END >'a\nb'\nhello\nEND\ncat 'a\nb'", &[]);
    compare("cat <<-END\n\\\n\tone\n\t\\\n\t\\\n\ttwo\n\\\n\tEND\n", &[]);
    compare("cat <<-'\tEND'\n\tone\n\tEND\necho done", &[]);
}

#[test]
fn here_doc_delimiters_receive_quote_removal_without_expansion() {
    compare(
        r#"set -u
v=present
cat <<$unknown
$v
$unknown
cat <<'END'WORD
$v
ENDWORD
cat <<E\ND
$v
END
cat <<$'E\x4eD'
$v
END
f() { cat <<E"ND"
$v
END
}
type f
f
"#,
        &[],
    );
}

#[test]
fn here_doc_expansions_are_checked_in_order_and_skipped_when_unselected() {
    compare(
        "set -u; cat <<END\n${x:=value} $x\nEND\ncat <<END\n$missing\nEND\necho status=$?\n",
        &[],
    );
    compare("set -u; : <<END\n$missing\nEND\necho NEVER\n", &[]);
    for incomplete in [
        "$(touch marker",
        "`touch marker",
        "${missing:=$(touch marker)",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let output = run(
            env!("CARGO_BIN_EXE_jsh"),
            dir.path(),
            &format!("cat <<END\n{incomplete}\nEND\necho next"),
        );
        assert_eq!(output.stdout, b"next\n", "{output:?}");
        assert!(!output.stderr.is_empty());
        assert!(!dir.path().join("marker").exists());
    }
    compare(
        "false && cat <<END\n$(touch marker)\nEND\necho done",
        &["marker"],
    );
}

#[test]
fn exec_resets_child_signal_dispositions_and_restores_them_on_failure() {
    compare("exec /bin/sh -c 'kill -PIPE $$; printf NEVER'", &[]);
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        "shopt -s execfail; exec jsh_no_such_exec_program_861f725a; kill -TERM $$; printf NEVER",
    );
    // jsh translates a caught TERM into an orderly shutdown with status 143.
    assert_eq!(output.status.code(), Some(143));
    assert!(output.stdout.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn buffered_scalar_output_errors_return_failure_before_restoring_stdout() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        "def answer {| | 42}; answer > /dev/full; printf 'status=%s' $?",
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"status=1");
    assert!(!output.stderr.is_empty());
}

#[test]
fn command_exec_preserves_its_special_scope_and_prefix_environment() {
    compare("command exec > out; printf visible", &["out"]);
    compare("command -p -- command exec > out; printf visible", &["out"]);
    compare("builtin exec > out; printf visible", &["out"]);
    compare("command -v exec > out; printf visible", &["out"]);
    compare(
        "f() { JSH_EXEC_TEST=expected exec /bin/sh -c 'printf \"<%s>\" \"$JSH_EXEC_TEST\"'; }; f",
        &[],
    );
    compare("f() { JSH_EXEC_TEST=expected command exec /bin/sh -c 'printf \"<%s>\" \"$JSH_EXEC_TEST\"'; }; f", &[]);
    compare("f() { shopt -s execfail; JSH_EXEC_TEST=temporary exec no_jsh_exec_program_861f725a; /bin/sh -c 'printf \"<%s>\" \"${JSH_EXEC_TEST-unset}\"'; }; f", &[]);
}

#[test]
fn assignments_and_command_prefixes_expand_before_redirects() {
    for script in [
        r#"unset x; set -u; x=new >"$x" y=$x; echo "$?:$x:$y""#,
        r#"x=old; x=new >"$x" y=$x /bin/sh -c 'echo "$x:$y"'; echo "$?:$x""#,
        r#"x=old; x=new >"$x" y=$x eval 'echo "$x:$y"'; echo "$?:$x""#,
        r#"f(){ echo "$x:$y"; }; x=old; >"$x" x=new y=$x f; echo "$?:$x""#,
        r#"x=old; empty=; x=new $empty >"$x"; echo "$?:$x""#,
        r#"x=1; >"$((x++))" y=$((x++)) /bin/sh -c 'echo "$y"'; echo "$?:$x""#,
        r#"x=1; y=$((x++)) >"$((x++))"; echo "$?:$x:$y""#,
        r#"x=old; x=new >absent/file; echo "$?:$x""#,
        r#"x=$(false) >$(echo new); echo "$?:$x"; x=$(true) >$(echo old;false); echo "$?:$x""#,
    ] {
        compare(script, &["new", "old", "1", "2"]);
    }
}

#[test]
fn prefix_substitutions_keep_the_callers_input_and_redirect_environment() {
    for script in [
        r#"printf first >a; printf second >b
           x=a; x=b y=$(<"$x") z=$(cat "$x") /bin/sh -c 'echo "$x:$y:$z"'; echo "$x""#,
        r#"printf first >a; printf second >b
           unset x; x=b y=$(<"${x:=a}") /bin/sh -c 'echo "$x:$y"'; echo "$x""#,
        r#"printf second >b; printf first | { y=$(cat) /bin/sh -c 'echo "$y"' <b; }"#,
        r#"y=$(echo value >&2) /bin/echo marker 2>log; echo "$?""#,
        r#"y=$(echo value >&2) 2>log; echo "$?""#,
        r#"y=$(<missing) 2>log; echo "$?""#,
    ] {
        compare(script, &["log"]);
    }
}

#[test]
fn failed_assignment_expansion_cannot_start_the_command_or_truncate_a_file() {
    for command in [
        "/bin/echo marker",
        "echo marker",
        "command /bin/echo marker",
        "f",
        "/bin/echo marker >out | cat",
    ] {
        for assignment in [r#"x=$(<"$missing")"#, "x=${missing:?bad}", "x=$((1/0))"] {
            let script = format!(
                r#"printf original >out; f(){{ echo marker; }}; unset missing; set -u
                   {assignment} y=$(touch touched) >out {command}
                   echo "after:$?:${{PIPESTATUS[*]}}""#
            );
            compare(&script, &["out", "touched"]);
        }
    }
    compare(
        r#"printf original >out; x=old; unset missing; set -u
           trap 'echo "exit:$?:$x"' EXIT; x=new y=$missing >out; echo NEVER"#,
        &["out"],
    );
}

#[test]
fn null_command_named_redirects_do_not_change_the_callers_descriptors() {
    compare(
        r#"unset fd; x=old; x=new {fd}>out y=$fd; echo "$?:$x:$y:${fd-unset}"
           exec {fd}>open
           {fd}>&-
           echo still-open >&$fd
           exec {fd}>&-"#,
        &["out", "open"],
    );
}

#[test]
fn command_external_uses_a_child_for_redirects_and_preserves_search_options() {
    for command in [
        "command -- /bin/echo external",
        "command sh -c 'echo external'",
        "command -p sh -c 'echo external'",
        "command command /bin/echo external",
        "command echo builtin",
        "builtin command /bin/echo wrapped",
    ] {
        let script = format!(r#"i=1; {command} >"$((i++))"; echo "$?:$i""#);
        compare(&script, &["1"]);
    }
    compare(
        r#"unset x; set -u; x=2 >"$x" y="$x" command /bin/sh -c 'echo NEVER'
           echo "$?:${x-unset}:${y-unset}""#,
        &["2"],
    );
    compare(
        r#"PATH=missing; command -p sh -c 'echo "$PATH"'; echo "$?""#,
        &[],
    );
}

#[test]
fn conditional_skipped_branches_have_no_file_or_expansion_side_effects() {
    compare(
        r#"set -u; unset unset_operand
[[ yes || $(echo unexpected >skipped) ]]
[[ "" && ${unset_operand:?unexpected} || $(echo expected >selected; echo yes) ]]
echo "$?:${PIPESTATUS[*]}"
[[ $(echo unexpected >skipped; echo yes) ]] >absent/file
echo "$?:${PIPESTATUS[*]}""#,
        &["selected", "skipped"],
    );
}

#[test]
fn test_failures_run_err_before_publishing_status_and_restoring_redirects() {
    for test in [r#"[[ "" ]]"#, "[[ a =~ $bad ]]", "(( 0 ))"] {
        for options in ["", "set -e; "] {
            let script = format!(
                r#"{options}bad='['
trap 'echo "ERR $?:${{PIPESTATUS[*]}}"' ERR
trap 'echo "EXIT $?:${{PIPESTATUS[*]}}"' EXIT
false | true
{test} >out
echo "after $?:${{PIPESTATUS[*]}}""#
            );
            compare(&script, &["out"]);
        }
    }
}

#[test]
fn fatal_expansions_keep_the_failed_status_through_negation_and_function_calls() {
    for test in [
        r#"! [[ "$unset_operand" ]]"#,
        r#"f(){ [[ yes && "$unset_operand" ]]; }; f"#,
        r#"f(){ echo "$unset_operand"; }; ! f"#,
        "[[ $((unset_operand)) -eq 1 ]]",
        "(( unset_operand ))",
        "unset_target=$unset_operand",
        "shopt -s lastpipe; : | [[ unset_operand -eq 0 ]]",
    ] {
        for options in ["-u", "-ue"] {
            let script = format!(
                r#"unset unset_operand; set {options}
trap 'echo "EXIT $?:${{PIPESTATUS[*]}}"' EXIT
trap 'echo ERR' ERR
false | true
{test} >out
echo unreachable"#
            );
            compare(&script, &["out"]);
        }
    }
}

#[test]
fn a_conditional_in_a_pipeline_is_a_compound_command() {
    for test in [
        r#"[[ "$unset_operand" ]] | cat"#,
        "(( unset_operand )) | cat",
        r#": | [[ "$unset_operand" ]]"#,
        r#"! : | [[ "$unset_operand" ]]"#,
        r#"shopt -s lastpipe; : | [[ "" ]] >out"#,
    ] {
        let script = format!(
            r#"unset unset_operand; set -u; trap 'echo "ERR $?:${{PIPESTATUS[*]}}"' ERR
false | true
{test}
echo "after $?:${{PIPESTATUS[*]}}""#
        );
        compare(&script, &["out"]);
    }
}

#[test]
fn read_rewinds_regular_files_before_the_next_consumer() {
    for size in [0, 1, 253, 254, 255, 256, 257, 4350, 4351, 4352, 8193] {
        let line = "x".repeat(size);
        let script = format!(
            r#"printf '%s\n%s\n%s\n' '{line}雪' 'second' 'third' >input
exec 3<input 4<&3
IFS= read -r -u 3 first; printf '%s<%s>\n' "$?" "$first"
IFS= read -r -u 4 second; printf '%s<%s>\n' "$?" "$second"
cat <&3"#
        );
        compare(&script, &[]);
    }
}

#[test]
fn read_file_boundaries_keep_escapes_counts_delimiters_and_partial_eof() {
    let script = format!(
        r#"printf '%s\\\ncontinued:two\000雪tail' '{}' >input
{{
    IFS= read -d : first; printf '%s<%s>\n' "$?" "$first"
    IFS= read -r -d '' second; printf '%s<%s>\n' "$?" "$second"
    IFS= read -r -N 1 third; printf '%s<%s>\n' "$?" "$third"
    IFS= read -r fourth; printf '%s<%s>\n' "$?" "$fourth"
    IFS= read -r final; printf '%s<%s>\n' "$?" "$final"
}} <input"#,
        "a".repeat(255)
    );
    compare(&script, &[]);
}

#[test]
fn read_leaves_following_bytes_for_an_external_command_on_files_and_pipes() {
    for mode in ["-r", "-r -d ,", "-r -n 2", "-r -N 6", "-r -t 2"] {
        let body = format!(r#"{{ IFS= read {mode} a; printf '%s<%s>\n' "$?" "$a"; cat; }}"#);
        compare(
            &format!(r#"printf 'ab,cd\nef\ngh' >input; {body} <input"#),
            &[],
        );
        compare(&format!(r#"printf 'ab,cd\nef\ngh' | {body}"#), &[]);
    }
}

#[test]
fn concurrent_reads_on_an_inherited_file_offset_preserve_all_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let mut input = Vec::new();
    for i in 0..1000 {
        input.extend(format!("{i:05}{}\n", "abcde".repeat(i % 7 + 1)).bytes());
    }
    std::fs::write(dir.path().join("input"), &input).unwrap();
    let output = run(
        env!("CARGO_BIN_EXE_jsh"),
        dir.path(),
        r#"exec 3<input
worker() {
    while IFS= read -r -u 3 line || test -n "$line"; do printf '%s' "$line"; done
}
worker >a &
worker >b
wait"#,
    );
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    // Readers can split a line between them. Count bytes regardless of order.
    let mut counts = [0i32; 256];
    for byte in input {
        if byte != b'\n' {
            counts[byte as usize] += 1;
        }
    }
    for file in ["a", "b"] {
        for byte in std::fs::read(dir.path().join(file)).unwrap() {
            counts[byte as usize] -= 1;
        }
    }
    assert_eq!(counts, [0; 256]);
}
