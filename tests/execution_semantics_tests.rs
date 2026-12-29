#[cfg(unix)]
#[path = "support/signal.rs"]
mod signal;

use std::io::{Read, Write};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

fn jsh(args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jsh");
    child
        .stdin
        .as_mut()
        .expect("piped stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("wait for jsh")
}

fn run_c(command: &str) -> Output {
    jsh(&["-c", command], "")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn fg_removes_completed_jobs_and_preserves_their_exit_status() {
    let output = run_c("sh -c 'exit 7' & fg; echo $?; jobs; fg");
    assert_eq!(output.status.code(), Some(1), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), "7\n");
    assert!(stderr(&output).contains("fg: no current job"));
}

#[cfg(unix)]
fn wait_promptly(child: &mut Child) -> ExitStatus {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;

    let deadline = Instant::now() + Duration::from_millis(750);
    loop {
        if let Some(status) = child.try_wait().expect("poll jsh") {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = kill(Pid::from_raw(child.id() as i32), Signal::SIGKILL);
            let _ = child.wait();
            panic!("jsh did not stop promptly");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn errexit_stops_the_current_top_level_list() {
    let output = run_c("set -e; false; echo unreachable");
    assert_eq!(output.status.code(), Some(1));
    assert!(!stdout(&output).contains("unreachable"));
}

#[test]
fn errexit_honors_and_or_and_negation_exemptions() {
    let output = run_c("set -e; false && echo skipped; ! true; echo reached");
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output).trim(), "reached");

    let output = run_c("set -e; true && false; echo unreachable");
    assert_eq!(output.status.code(), Some(1));
    assert!(!stdout(&output).contains("unreachable"));
}

#[test]
fn err_trap_obeys_the_same_conditional_exemptions() {
    let output = run_c("trap 'echo ERR' ERR; false && echo skipped; echo after");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output).trim(), "after");

    let output = run_c("trap 'echo ERR' ERR; false; echo after");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        stdout(&output).lines().collect::<Vec<_>>(),
        ["ERR", "after"]
    );
}

#[test]
fn pipefail_uses_the_rightmost_nonzero_status() {
    let output = run_c("set -o pipefail; sh -c 'exit 7' | sh -c 'exit 3' | true");
    assert_eq!(output.status.code(), Some(3), "stderr: {}", stderr(&output));
}

#[test]
fn command_arg0_and_positional_parameters_are_distinct() {
    let output = jsh(
        &[
            "-c",
            "printf '%s|%s|%s' \"$0\" \"$1\" \"$2\"",
            "named",
            "a",
            "b",
        ],
        "",
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), "named|a|b");
}

#[test]
fn source_arguments_start_at_one_and_preserve_arg0() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("source_args.jsh");
    std::fs::write(&path, "printf '%s|%s|%s' \"$0\" \"$1\" \"$2\"").expect("write source file");
    let command = format!("source {} a b", path.display());
    let output = jsh(&["-c", &command, "outer"], "");
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), "outer|a|b");
}

#[test]
fn script_path_is_arg0_and_script_arguments_start_at_one() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("argv.jsh");
    std::fs::write(&path, "printf '%s|%s' \"$0\" \"$1\"").expect("write script");
    let output = jsh(&[path.to_str().expect("utf8 path"), "value"], "");
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), format!("{}|value", path.display()));
}

#[test]
fn shift_accepts_a_count_and_rejects_out_of_range_without_mutation() {
    let output = run_c("set -- a b c; shift 2; printf '%s:%s' \"$#\" \"$1\"");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), "1:c");

    let output = run_c("set -- a; shift 2; printf '%s:%s' \"$?\" \"$1\"");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), "1:a");
    assert!(stderr(&output).is_empty());

    let output = run_c(r#"shopt -s shift_verbose; set -- a; shift 2; printf '%s:%s' "$?" "$1""#);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), "1:a");
    assert!(stderr(&output).contains("shift count out of range"));
}

#[test]
fn extra_shift_operands_abort_the_outer_line_or_command_string() {
    let script = r#"set -e
set -- a b
f() { shift 1 extra; echo skipped; }
f inner || echo skipped; echo skipped
printf 'function:%s:%s\n' "$?" "$*"
eval 'shift 0 extra; echo skipped'; echo skipped
printf 'eval:%s:%s\n' "$?" "$*"
"#;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shift.sh");
    std::fs::write(&path, script).unwrap();
    for output in [jsh(&[path.to_str().unwrap()], ""), jsh(&["-s"], script)] {
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(stdout(&output), "function:1:a b\neval:1:a b\n");
        assert_eq!(stderr(&output).matches("too many arguments").count(), 2);
    }
    let output = run_c(script);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_eq!(stderr(&output).matches("too many arguments").count(), 1);
}

#[test]
fn exit_without_argument_uses_last_status_and_stops_execution() {
    let output = run_c("false; exit; echo unreachable");
    assert_eq!(output.status.code(), Some(1));
    assert!(!stdout(&output).contains("unreachable"));
}

#[test]
fn assignment_only_command_uses_the_last_command_substitution_status() {
    let output = run_c("out=$(sh -c 'exit 7')");
    assert_eq!(output.status.code(), Some(7), "stderr: {}", stderr(&output));

    let output = run_c("first=$(false) second=$(true)");
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));

    let output = run_c("first=$(true) second=$(sh -c 'exit 9')");
    assert_eq!(output.status.code(), Some(9), "stderr: {}", stderr(&output));
}

#[test]
fn ordinary_assignment_arithmetic_recovers_in_file_and_stdin_input() {
    let script = r#"
set -e
declare -i n=7
a=(kept)
n+=1/0; echo skipped
printf 'scalar:%s:%s\n' "$?" "$n"
a[1/0]=lost; echo skipped
printf 'element:%s:%s\n' "$?" "${a[0]}"
eval 'a[1/0]=lost; echo skipped
echo skipped'; echo skipped
printf 'eval:%s:%s\n' "$?" "${a[0]}"
"#;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("assignment.sh");
    std::fs::write(&path, script).unwrap();
    for output in [jsh(&[path.to_str().unwrap()], ""), jsh(&["-s"], script)] {
        assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
        assert_eq!(stdout(&output), "scalar:1:7\nelement:1:kept\neval:1:kept\n");
        assert_eq!(stderr(&output).matches("division by 0").count(), 3);
    }

    for command in [script, "a=(); a[1/0]=lost\necho skipped"] {
        let output = run_c(command);
        assert_eq!(output.status.code(), Some(1));
        assert!(stdout(&output).is_empty());
        assert_eq!(stderr(&output).matches("division by 0").count(), 1);
    }
}

#[test]
fn ordinary_assignment_arithmetic_preserves_nounset_status() {
    for assignment in ["declare -i n=7; n=missing", "a=(); a[missing]=lost"] {
        let script = format!("set -u; unset missing; {assignment}\necho skipped");
        let command = run_c(&script);
        let input = jsh(&["-s"], &script);
        for (output, status) in [(command, 127), (input, 1)] {
            assert_eq!(output.status.code(), Some(status));
            assert!(stdout(&output).is_empty());
            assert!(stderr(&output).contains("missing: unbound variable"));
        }
    }
}

#[test]
fn ordinary_assignment_waits_for_value_and_subscript_expansion() {
    let output = run_c(
        r#"
set -e
n=kept; i=0; a=(kept)
n=$((1/0)); echo skipped
printf 'scalar:%s:%s\n' "$?" "$n"
a[$((i++))]=$((1/0)); echo skipped
printf 'value:%s:%s:%s\n' "$?" "$i" "${a[0]}"
a[$((1/0))]=$((i++)); echo skipped
printf 'key:%s:%s:%s\n' "$?" "$i" "${a[0]}"
a[$((i++))]=$((i++))
printf 'stored:%s:%s:%s\n' "$i" "${#a[@]}" "${a[2]}"
"#,
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "scalar:1:kept\nvalue:1:0:kept\nkey:1:1:kept\nstored:3:2:1\n"
    );
    assert_eq!(stderr(&output).matches("division by 0").count(), 3);
}

#[test]
fn declaration_arithmetic_failure_uses_the_input_recovery_scope() {
    let script = r#"
set -e
declare -i n=7
declare -r n=1/0; echo skipped
printf 'scalar:%s\n' "$?"
declare -p n
a=(kept)
declare a[1/0]=lost; echo skipped
printf 'element:%s:%s\n' "$?" "${a[0]}"
f() { local -i inner=1/0; echo skipped; }
f; echo skipped
printf 'function:%s\n' "$?"
"#;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("declaration.sh");
    std::fs::write(&path, script).unwrap();
    for output in [jsh(&[path.to_str().unwrap()], ""), jsh(&["-s"], script)] {
        assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
        assert_eq!(
            stdout(&output),
            "scalar:1\ndeclare -ir n=\"7\"\nelement:1:kept\nfunction:1\n"
        );
        assert_eq!(stderr(&output).matches("division by 0").count(), 3);
    }

    let output = run_c(script);
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout(&output).is_empty());
    assert_eq!(stderr(&output).matches("division by 0").count(), 1);
}

#[test]
fn declaration_arithmetic_failure_preserves_nounset_status() {
    for assignment in [
        "declare -i n=unset_number",
        "a=(); declare a[unset_number]=lost",
    ] {
        let script = format!("set -u; unset unset_number; {assignment}\necho skipped");
        for (output, status) in [(run_c(&script), 127), (jsh(&["-s"], &script), 1)] {
            assert_eq!(output.status.code(), Some(status));
            assert!(stdout(&output).is_empty());
            assert!(stderr(&output).contains("unset_number: unbound variable"));
        }
    }
}

#[test]
fn declaration_elements_distinguish_bad_subscripts_from_failed_expansion() {
    let output = run_c(
        r#"
a=(kept); empty=
declare 'a[$((1/0))]=lost'; echo skipped
printf 'arithmetic:%s:%s\n' "$?" "${a[0]}"
declare 'a[]=lost'; printf 'empty:%s:%s\n' "$?" "${a[0]}"
declare 'a[@]=lost'; printf 'at:%s:%s\n' "$?" "${a[0]}"
declare 'a[$empty]=updated'; printf 'dynamic:%s:%s\n' "$?" "${a[0]}"
declare -A m=([key]=kept)
declare 'm[$empty]=lost'; printf 'assoc:%s:%s:%s\n' "$?" "${#m[@]}" "${m[key]}"
"#,
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "arithmetic:1:kept\nempty:1:kept\nat:1:kept\ndynamic:0:updated\nassoc:1:1:kept\n"
    );
    assert_eq!(stderr(&output).matches("division by 0").count(), 1);
    assert_eq!(stderr(&output).matches("bad array subscript").count(), 3);
}

#[test]
fn indexed_compound_assignment_expands_before_binding_a_live_prefix() {
    let output = run_c(
        r#"
declare -ai a=(7 9)
a=(2 'a[0]+3')
printf 'replace:%s\n' "${a[*]}"
a+=('a[0]+3' 'a[2]+4')
printf 'append:%s\n' "${a[*]}"
i=0
a=(1 [$((1/0))]=2 $((i++))); echo skipped
printf 'failed-replace:%s:%s:%s\n' "$?" "$i" "${a[*]}"
a+=(1 "$((1/0))" "$((i++))"); echo skipped
printf 'failed-append:%s:%s:%s\n' "$?" "$i" "${a[*]}"
"#,
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "replace:2 5\nappend:2 5 5 9\nfailed-replace:1:0:2 5 5 9\nfailed-append:1:0:2 5 5 9\n"
    );
    assert_eq!(stderr(&output).matches("division by 0").count(), 2);
}

#[test]
fn associative_compound_assignment_respects_binding_and_expansion_phases() {
    let output = run_c(
        r#"
declare -A a=([x]=old)
a=([x]=new [y]=${a[x]})
printf 'replace:%s:%s\n' "${a[x]}" "${a[y]}"
a+=([x]=appended [y]=${a[x]})
printf 'append:%s:%s\n' "${a[x]}" "${a[y]}"
declare -A a+=([x]=declared [y]=${a[x]})
printf 'declare:%s:%s\n' "${a[x]}" "${a[y]}"
i=0
a=([x]=lost [bad]=$((1/0)) [later]=$((i++))); echo skipped
printf 'failed-replace:%s:%s:%s:%s\n' "$?" "$i" "${a[x]}" "${a[later]-missing}"
a+=([x]=retained [bad]=$((1/0)) [later]=$((i++))); echo skipped
printf 'failed-append:%s:%s:%s:%s\n' "$?" "$i" "${a[x]}" "${a[later]-missing}"
declare -A a+=([x]=lost [bad]=$((1/0)) [later]=$((i++))); echo skipped
printf 'failed-declare:%s:%s:%s:%s\n' "$?" "$i" "${a[x]}" "${a[later]-missing}"
"#,
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(
        stdout(&output),
        concat!(
            "replace:new:old\nappend:appended:appended\ndeclare:declared:appended\n",
            "failed-replace:1:0:declared:missing\nfailed-append:1:0:retained:missing\n",
            "failed-declare:1:0:retained:missing\n"
        )
    );
    assert_eq!(stderr(&output).matches("division by 0").count(), 3);
}

#[test]
fn array_declarations_expand_before_creating_or_retyping_the_target() {
    let output = run_c(
        r#"
set -e
outer=visible
f() { local -a outer=($outer second); declare -p outer; }
f
array=(old)
declare -n ref='array[0]'
g() { local -a ref=(first second); printf 'local:%s\n' "${ref[*]}"; }
g
h() { local -n ref='array[0]'; local -a ref=(ignored); printf 'local-reference:%s\n' "$ref"; }
h
printf 'referent:%s\n' "${array[0]}"
target=original
declare -a target=($((1/0))); echo skipped
declare -p target
declare -a missing=($((1/0))); echo skipped
printf 'next:%s\n' "$?"
if declare -p missing 2>/dev/null; then exit 91; fi
"#,
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "declare -a outer=([0]=\"visible\" [1]=\"second\")\nlocal:first second\nlocal-reference:old\nreferent:old\ndeclare -- target=\"original\"\nnext:1\n"
    );
    assert_eq!(stderr(&output).matches("division by 0").count(), 2);
}

#[test]
fn compound_declaration_kind_conflicts_recover_at_the_input_boundary() {
    let script = r#"
set -e
unset a
declare -A a=([x]=${a[1]:=kept}); echo skipped
printf 'created:%s:%s\n' "$?" "${a[1]}"
readonly -A map=([x]=kept)
if declare -a map=(ignored); then echo skipped; else echo skipped; fi
printf 'readonly:%s:%s\n' "$?" "${map[x]}"
eval 'declare -A a=([x]=ignored); echo skipped
printf "eval:%s:%s\n" "$?" "${a[1]}"'
f() {
    local -a inner=(held)
    if declare -A inner=([x]=ignored); then
        echo skipped
    else
        printf 'local:%s:%s\n' "$?" "${inner[0]}"
    fi
}
f
if declare -a 'map=(ignored)'; then echo skipped; else printf 'quoted:%s\n' "$?"; fi
"#;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("compound-conflict.sh");
    std::fs::write(&path, script).unwrap();
    for output in [
        run_c(script),
        jsh(&["-s"], script),
        jsh(&[path.to_str().unwrap()], ""),
    ] {
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(
            stdout(&output),
            "created:1:kept\nreadonly:1:kept\neval:1:kept\nlocal:1:held\nquoted:1\n"
        );
        assert_eq!(stderr(&output).matches("cannot convert").count(), 4);
        assert_eq!(stderr(&output).matches("readonly variable").count(), 1);
    }
}

#[test]
fn compound_assignment_arithmetic_retains_the_expected_values_after_failure() {
    let script = r#"
set -e
declare -ai a=([9]=7)
trap 'printf "exit:%s:%s:%s:%s\n" "$?" "${a[2]-missing}" "${a[5]-missing}" "${a[9]-missing}"' EXIT
a=([2]=2 [1/0]=bad [5]=5); echo skipped
printf 'indexed-replace:%s:%s:%s\n' "$?" "${a[2]}" "${a[5]-missing}"
a+=([5]='a[2]+3' [6]=1/0 [8]=8); echo skipped
printf 'indexed-append:%s:%s:%s\n' "$?" "${a[5]}" "${a[8]-missing}"
declare -Ai m=([old]=7)
m=([one]=2 [bad]=1/0 [later]=5); echo skipped
printf 'assoc-replace:%s:%s:%s\n' "$?" "${m[old]}" "${m[one]-missing}"
declare -Ai m+=([one]=2 [bad]=1/0 [later]=5); echo skipped
printf 'assoc-declare-append:%s:%s:%s:%s\n' "$?" "${m[old]}" "${m[one]}" "${m[later]-missing}"
"#;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("compound.sh");
    std::fs::write(&path, script).unwrap();
    for output in [jsh(&[path.to_str().unwrap()], ""), jsh(&["-s"], script)] {
        assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
        assert_eq!(
            stdout(&output),
            concat!(
                "indexed-replace:1:2:missing\nindexed-append:1:5:missing\n",
                "assoc-replace:1:7:missing\nassoc-declare-append:1:7:2:missing\n",
                "exit:0:2:5:missing\n"
            )
        );
        assert_eq!(stderr(&output).matches("division by 0").count(), 4);
    }
    let output = run_c(script);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(stdout(&output), "exit:1:2:missing:missing\n");
    assert_eq!(stderr(&output).matches("division by 0").count(), 1);
}

#[test]
fn compound_assignment_nounset_retains_prefix_and_input_specific_status() {
    let script = r#"
set -u; unset missing_integer
declare -Ai a=([old]=7)
trap 'printf "exit:%s:%s:%s:%s\n" "$?" "${a[old]}" "${a[one]-missing}" "${a[later]-missing}"' EXIT
a+=([one]=2 [bad]=missing_integer [later]=5); echo skipped
echo skipped
"#;
    for (output, status, expected) in [
        (run_c(script), 127, "exit:127:7:2:missing\n"),
        (jsh(&["-s"], script), 1, "exit:1:7:2:missing\n"),
    ] {
        assert_eq!(output.status.code(), Some(status));
        assert_eq!(stdout(&output), expected);
        assert!(stderr(&output).contains("missing_integer: unbound variable"));
    }
}

#[test]
fn compound_assignment_skips_invalid_elements_and_keeps_later_values() {
    let output = run_c(
        r#"
empty=; i=0
a=([2]=one [""]=$((i++)) [$empty]=bad []=bad [-20]=bad [@]=bad after)
printf 'indexed:%s:%s:%s:%s:%s\n' "$?" "$i" "${#a[@]}" "${a[2]}" "${a[3]}"
declare -A a_map=([old]=kept)
a_map+=([one]=one [""]=$((i++)) [$empty]=bad []=bad [@]=at [*]=star [after]=after)
printf 'assoc:%s:%s:%s:%s:%s:%s:%s\n' "$?" "$i" "${#a_map[@]}" "${a_map[old]}" "${a_map['@']}" "${a_map['*']}" "${a_map[after]}"
"#,
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "indexed:0:1:2:one:after\nassoc:0:1:5:kept:at:star:after\n"
    );
    assert_eq!(stderr(&output).lines().count(), 8);
    assert!(stderr(&output).matches("bad array subscript").count() >= 7);
}

#[test]
fn command_substitution_honors_exit_and_its_own_errexit() {
    let output = run_c(
        "out=$(exit 7; printf SHOULD_NOT); \
         printf '<%s>|%s\\n' \"$out\" \"$?\"",
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), "<>|7\n");

    let output = run_c(
        "out=$(set -e; false; printf SHOULD_NOT); \
         printf '<%s>|%s\\n' \"$out\" \"$?\"",
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), "<>|1\n");
}

#[test]
fn process_substitution_body_uses_program_gates() {
    // Align with cmdsub: `exit` in a process-sub body must stop the body.
    let output = run_c("cat <(exit 7; printf SHOULD_NOT); printf done");
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), "done");
}

#[test]
fn lastpipe_runs_final_stage_in_current_shell() {
    let output = run_c(
        "set +m; shopt -s lastpipe; \
         echo hello | read x; \
         echo \"$x\"",
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output).trim(), "hello");

    // Without lastpipe, `read` runs in a subshell so `$x` stays empty.
    let output = run_c(
        "set +m; shopt -u lastpipe; \
         echo hello | read x; \
         echo \"<$x>\"",
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output).trim(), "<>");
}

#[test]
fn pipelines_connect_stages_when_standard_descriptors_are_closed() {
    let output = run_c(
        "exec 0<&-; printf 'through stdin\\n' | cat; \
         : 2>/dev/null 9<&0; printf 'stdin:%s\\n' \"$?\"; \
         exec 1>&-; printf 'through stdout\\n' | cat >&2; \
         : 2>/dev/null 9>&1; printf 'stdout:%s\\n' \"$?\" >&2",
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), "through stdin\nstdin:1\n");
    assert_eq!(stderr(&output), "through stdout\nstdout:1\n");
}

#[test]
fn debug_trap_redirections_leave_internal_pipeline_descriptors_usable() {
    let output = run_c("exec 3>&-; trap 'exec 3>&-' DEBUG; printf x | cat; printf 'reached\\n'");
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), "xreached\n");
}

#[test]
fn coprocess_connects_both_pipes_when_stdin_and_stdout_are_closed() {
    let output = run_c(
        r#"exec 0<&- 3>&1 1>&-; coproc cat
           printf 'coprocess data\n' >&"${COPROC[1]}"
           exec {COPROC[1]}>&-
           read -r item <&"${COPROC[0]}"
           printf '%s:%s\n' "$?" "$item" >&3
           wait "$COPROC_PID""#,
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), "0:coprocess data\n");
}

#[test]
fn lastpipe_restores_closed_stdin_after_reading_its_pipeline() {
    let output = run_c(
        "set +m; shopt -s lastpipe; exec 0<&-; \
         printf 'value\\n' | read -r item; printf '%s:%s\\n' \"$?\" \"$item\"; \
         : 2>/dev/null 9<&0; printf 'stdin:%s\\n' \"$?\"",
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), "0:value\nstdin:1\n");
    assert!(output.stderr.is_empty(), "stderr: {}", stderr(&output));
}

#[test]
fn background_stdin_defaults_to_dev_null_unless_redirected_or_monitored() {
    let output = jsh(
        &[
            "-c",
            "read -r item & wait $!; printf 'simple:%s\\n' \"$?\"; \
             { read -r item; } & wait $!; printf 'group:%s\\n' \"$?\"; \
             { read -r item; printf 'redirected:%s\\n' \"$item\"; } <<< explicit & wait $!; \
             read -r item; printf 'foreground:%s\\n' \"$item\"; \
             set -m; { read -r item; printf 'monitored:%s\\n' \"$item\"; } & wait $!",
        ],
        "kept\ninherited\n",
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "simple:1\ngroup:1\nredirected:explicit\nforeground:kept\nmonitored:inherited\n"
    );
}

#[test]
fn lastpipe_does_not_run_in_the_parent_with_monitor_enabled() {
    let output = run_c(
        "set -m; shopt -s lastpipe; unset item; printf 'value\\n' | read -r item; \
         printf '%s:<%s>\\n' \"$?\" \"$item\"",
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), "0:<>\n");
}

#[test]
fn command_substitution_err_trap_inheritance_is_opt_in() {
    let output = run_c(
        "trap 'printf OUTER' ERR; out=$(false); \
         printf '<%s>|%s\\n' \"$out\" \"$?\"",
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), "OUTER<>|1\n");

    let output = run_c(
        "trap 'printf OUTER' ERR; \
         out=$(trap 'printf INNER' ERR; false); \
         printf '<%s>|%s\\n' \"$out\" \"$?\"",
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), "OUTER<INNER>|1\n");

    let output = run_c(
        "set -E; trap 'printf OUTER' ERR; out=$(false); \
         printf '<%s>|%s\\n' \"$out\" \"$?\"",
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), "OUTER<OUTER>|1\n");
}

#[test]
fn command_substitution_errexit_inheritance_is_opt_in() {
    let output = run_c(
        "set -e; out=$(false; printf SURVIVES); \
         printf 'outer:<%s>\\n' \"$out\"",
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), "outer:<SURVIVES>\n");

    let output = run_c(
        "set -e; shopt -s inherit_errexit; \
         out=$(false; printf SHOULD_NOT); printf SHOULD_NOT_RUN",
    );
    assert_eq!(output.status.code(), Some(1), "stderr: {}", stderr(&output));
    assert!(stdout(&output).is_empty());
}

#[test]
fn failed_assignment_only_substitution_obeys_err_trap_and_errexit() {
    let output = run_c(
        "trap 'printf \"ERR:%s\\n\" \"$?\"' ERR; \
         out=$(sh -c 'exit 7'); printf 'after:%s\\n' \"$?\"",
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(
        stdout(&output).lines().collect::<Vec<_>>(),
        ["ERR:7", "after:7"]
    );

    let output = run_c("set -e; out=$(false); echo SHOULD_NOT_RUN");
    assert_eq!(output.status.code(), Some(1), "stderr: {}", stderr(&output));
    assert!(!stdout(&output).contains("SHOULD_NOT_RUN"));
}

#[test]
fn failglob_reports_an_error_and_returns_nonzero() {
    let output = run_c("shopt -s failglob; echo /definitely-no-jsh-match-*; echo SHOULD_NOT_RUN");
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("no match: /definitely-no-jsh-match-*"));
    assert!(!stdout(&output).contains("definitely-no-jsh-match"));
    assert!(!stdout(&output).contains("SHOULD_NOT_RUN"));
}

#[test]
fn status_is_updated_between_and_or_pipelines() {
    let output = run_c("false || echo status:$?");
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output).trim(), "status:1");
}

#[test]
fn conditional_context_suppresses_errexit_through_compounds() {
    let output = run_c(
        "set -e; \
         f() { false; echo function-survived; }; \
         f && echo function-ok; \
         { false; echo brace-survived; } && echo brace-ok; \
         (false; echo subshell-survived) && echo subshell-ok; \
         ! f; echo after-negation",
    );
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(
        stdout(&output).lines().collect::<Vec<_>>(),
        [
            "function-survived",
            "function-ok",
            "brace-survived",
            "brace-ok",
            "subshell-survived",
            "subshell-ok",
            "function-survived",
            "after-negation",
        ]
    );

    let output = run_c("set -e; f() { false; echo SHOULD_NOT_RUN; }; f; echo ALSO_NOT");
    assert_eq!(output.status.code(), Some(1));
    assert!(!stdout(&output).contains("SHOULD_NOT"));
    assert!(!stdout(&output).contains("ALSO_NOT"));
}

#[test]
fn invalid_top_level_control_flow_diagnoses_and_continues() {
    let output = run_c(
        "break; printf 'break:%s\\n' \"$?\"; \
         continue; printf 'continue:%s\\n' \"$?\"; \
         return; printf 'return:%s\\n' \"$?\"; echo after",
    );
    assert_eq!(output.status.code(), Some(0));
    // Bash complains but returns 0 for `break`/`continue` outside a loop.
    assert_eq!(
        stdout(&output).lines().collect::<Vec<_>>(),
        ["break:0", "continue:0", "return:2", "after"]
    );
    let errors = stderr(&output);
    assert!(errors.contains("break: only meaningful in a `for', `while', or `until' loop"));
    assert!(errors.contains("continue: only meaningful in a `for', `while', or `until' loop"));
    assert!(errors.contains("return: can only return"));
}

#[test]
fn return_uses_current_status_and_validates_arguments() {
    let output = run_c("f() { false; return; echo SHOULD_NOT_RUN; }; f");
    assert_eq!(output.status.code(), Some(1), "stderr: {}", stderr(&output));
    assert!(!stdout(&output).contains("SHOULD_NOT_RUN"));

    let output = run_c("f() { return nope; echo SHOULD_NOT_RUN; }; f");
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("numeric argument required"));
    assert!(!stdout(&output).contains("SHOULD_NOT_RUN"));

    let output = run_c("f() { return 7 8; echo SHOULD_NOT_RUN; }; f");
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("too many arguments"));
    assert!(!stdout(&output).contains("SHOULD_NOT_RUN"));
}

#[test]
fn noninteractive_exit_argument_errors_terminate_with_bash_statuses() {
    let output = run_c("exit 7 8; echo SHOULD_NOT_RUN");
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("exit: too many arguments"));
    assert!(!stdout(&output).contains("SHOULD_NOT_RUN"));

    let output = run_c("exit nope extra; echo SHOULD_NOT_RUN");
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("exit: nope: numeric argument required"));
    assert!(!stdout(&output).contains("SHOULD_NOT_RUN"));
}

#[test]
fn interactive_exit_with_too_many_arguments_does_not_request_exit() {
    let mut state = jsh::environment::ShellState::new(true);
    jsh::builtins::reset_exit_request();
    let code = jsh::builtins::run_builtin("exit", &["7".to_string(), "8".to_string()], &mut state);
    assert_eq!(code, 1);
    assert!(!jsh::builtins::EXIT_REQUESTED.load(std::sync::atomic::Ordering::SeqCst));
    jsh::builtins::reset_exit_request();
}

#[cfg(target_os = "linux")]
#[test]
fn ctrl_c_interrupts_noninteractive_command_under_a_pty() {
    let command = format!("{} -c 'sleep 1; echo JSH_DONE'", env!("CARGO_BIN_EXE_jsh"));
    let mut child = Command::new("script")
        .args(["-qfec", &command, "/dev/null"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn script PTY helper");
    std::thread::sleep(Duration::from_millis(150));
    child
        .stdin
        .as_mut()
        .expect("script stdin")
        .write_all(b"\x03")
        .expect("send Ctrl-C");
    let output = child.wait_with_output().expect("wait for PTY command");
    assert_eq!(
        output.status.code(),
        Some(130),
        "stderr: {}",
        stderr(&output)
    );
    assert!(!stdout(&output).contains("JSH_DONE"));
}

#[cfg(unix)]
#[test]
fn direct_hup_and_term_stop_noninteractive_program_and_child() {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;

    for (signal, expected) in [(Signal::SIGHUP, 129), (Signal::SIGTERM, 143)] {
        let child = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["-c", "sleep 2; echo JSH_DONE"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn jsh");
        std::thread::sleep(Duration::from_millis(150));
        kill(Pid::from_raw(child.id() as i32), signal).expect("signal jsh");
        let output = child.wait_with_output().expect("wait for signaled jsh");
        assert_eq!(
            output.status.code(),
            Some(expected),
            "signal {signal:?}, stderr: {}",
            stderr(&output)
        );
        assert!(!stdout(&output).contains("JSH_DONE"));
    }
}

#[cfg(unix)]
#[test]
fn hup_and_term_interrupt_blocked_noninteractive_stdin() {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;
    use std::os::fd::AsRawFd;

    let cases = [
        (vec!["-s"], Signal::SIGHUP, 129),
        (Vec::new(), Signal::SIGTERM, 143),
    ];
    for (args, signal, expected) in cases {
        let (reader, mut input) = std::io::pipe().expect("stdin pipe");
        let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(args)
            .stdin(reader.try_clone().expect("clone stdin reader"))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn stdin-reading jsh");
        input
            .write_all(b"echo SHOULD_NOT_RUN\n")
            .expect("write partial program");

        // The shell buffers stdin until EOF. Wait for it to consume the
        // partial program before signalling, without closing the writer.
        let mut watch = nix::libc::pollfd {
            fd: reader.as_raw_fd(),
            events: nix::libc::POLLIN,
            revents: 0,
        };
        let ready_by = Instant::now() + Duration::from_secs(5);
        loop {
            // SAFETY: watch is one initialized pollfd and reader is still open.
            let ready = unsafe { nix::libc::poll(&mut watch, 1, 0) };
            if ready == 0 {
                break;
            }
            if Instant::now() >= ready_by || child.try_wait().unwrap().is_some() {
                let _ = child.kill();
                let _ = child.wait();
                panic!("jsh did not consume the partial program");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let pid = Pid::from_raw(child.id() as i32);
        kill(pid, signal).expect("signal blocked jsh");

        let deadline = Instant::now() + Duration::from_millis(750);
        let status = loop {
            if let Some(status) = child.try_wait().expect("poll jsh") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = kill(pid, Signal::SIGKILL);
                drop(input);
                let _ = child.wait();
                panic!("jsh did not stop promptly for {signal:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        drop(input);

        let mut output = String::new();
        child
            .stdout
            .take()
            .expect("piped stdout")
            .read_to_string(&mut output)
            .expect("read stdout");
        let mut errors = String::new();
        child
            .stderr
            .take()
            .expect("piped stderr")
            .read_to_string(&mut errors)
            .expect("read stderr");

        assert_eq!(
            status.code(),
            Some(expected),
            "signal {signal:?}, stderr: {errors}"
        );
        assert!(!output.contains("SHOULD_NOT_RUN"));
    }
}

#[cfg(unix)]
#[test]
fn term_interrupts_blocking_read_builtin() {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;

    let mut child = signal::spawn_ready(
        Command::new(env!("CARGO_BIN_EXE_jsh"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped()),
        "read value; echo SHOULD_NOT_RUN",
    );
    let input = child.stdin.take().expect("piped stdin");
    std::thread::sleep(Duration::from_millis(100));
    kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).expect("signal blocked read");
    let status = wait_promptly(&mut child);
    drop(input);

    let mut output = String::new();
    child
        .stdout
        .take()
        .expect("piped stdout")
        .read_to_string(&mut output)
        .expect("read stdout");
    assert_eq!(status.code(), Some(143));
    assert!(!output.contains("SHOULD_NOT_RUN"));
}

#[cfg(unix)]
#[test]
fn hup_interrupts_script_blocked_opening_fifo() {
    use nix::sys::signal::{kill, Signal};
    use nix::sys::stat::Mode;
    use nix::unistd::{mkfifo, Pid};

    let dir = tempfile::tempdir().expect("tempdir");
    let fifo = dir.path().join("blocked-script.jsh");
    mkfifo(&fifo, Mode::S_IRUSR | Mode::S_IWUSR).expect("create fifo");
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .arg(&fifo)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jsh fifo script");
    std::thread::sleep(Duration::from_millis(100));
    kill(Pid::from_raw(child.id() as i32), Signal::SIGHUP).expect("signal fifo reader");
    let status = wait_promptly(&mut child);
    assert_eq!(status.code(), Some(129));
}

#[cfg(unix)]
#[test]
fn nested_substitutions_before_here_documents_parse_promptly() {
    // Encountering the redirect after a recursive scan used to revisit the
    // entire prefix, doubling work at each level.
    let mut nested = String::from("word");
    for level in 0..64 {
        nested = match level % 3 {
            0 => format!("$(echo {nested} <<<input)"),
            1 => format!("$(echo \"{nested}\" <<END\nliteral )\nEND\n)"),
            _ => format!("$(echo {nested} case item)"),
        };
    }
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["--norc", "-n", "-c", &nested])
        .spawn()
        .unwrap();
    assert!(wait_promptly(&mut child).success());
}

#[cfg(unix)]
#[test]
fn term_interrupts_file_and_nested_command_substitutions() {
    use nix::sys::signal::{kill, Signal};
    use nix::sys::stat::Mode;
    use nix::unistd::{mkfifo, Pid};

    let dir = tempfile::tempdir().unwrap();
    mkfifo(&dir.path().join("input"), Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
    // Cover a blocked FIFO open, a blocked read, a wait after early EOF
    // on stdout, and two shells waiting on nested substitutions.
    for script in [
        "echo ready >&2; result=$(<input); echo NEVER",
        "echo ready >&2; result=$(</dev/stdin); echo NEVER",
        "result=$(exec 1>&-; echo ready >&2; read value); echo NEVER",
        "result=$(inner=$(echo ready >&2; read value)); echo NEVER",
    ] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
            .args(["--norc", "-c", script])
            .current_dir(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = [0; 6];
        child
            .stderr
            .as_mut()
            .unwrap()
            .read_exact(&mut line)
            .unwrap();
        assert_eq!(&line, b"ready\n", "{script}");
        std::thread::sleep(Duration::from_millis(40));
        kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).unwrap();
        assert_eq!(wait_promptly(&mut child).code(), Some(143), "{script}");
        let output = child.wait_with_output().unwrap();
        assert!(output.stdout.is_empty(), "{script}: {output:?}");
    }
}

#[cfg(unix)]
#[test]
fn process_substitution_closes_before_wait_and_retains_exit_status() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args([
            "--norc",
            "-c",
            r#"printf first > >(cat >first; exit 7) && wait "$!"
               echo status=$?
               printf second > >(cat >second; exit 9)
               pid=$!
               wait
               cat first second
               wait "$pid"; echo ":$?"
               : <(exit 5)
               pid=$!
               sleep 0.02
               wait "$pid"; echo status=$?
            "#,
        ])
        .current_dir(dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    assert!(wait_promptly(&mut child).success());
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.stdout, b"status=7\nfirstsecond:9\nstatus=5\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn process_substitutions_return_their_descriptors_also_on_failure() {
    // Keep the limit lower than the number of iterations. A stale endpoint
    // from either the failed or successful command exhausts it quickly.
    let output = run_c(
        r#"
            ulimit -n 16 || exit 4
            for ((i=0;i<32;i++)); do
                read -r word < <(echo "$i") || exit 5
                [[ $word == "$i" ]] || exit 6
                : <(:) 2>/dev/null < /definitely-missing-jsh-procsub/input && exit 7
            done
            wait
            printf '%s' "$i"
        "#,
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"32");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[cfg(unix)]
#[test]
fn nested_pipelines_keep_their_callers_process_substitution_endpoints() {
    let output = run_c(
        r#"
            inner() { cat "$1"; }
            outer() { inner <(echo nested); cat <(cat "$1"); }
            outer <(echo outer)
            path=<(printf temporary)
            cat "$path" 2>/dev/null || echo closed
            exec 3< <(printf numbered)
            cat <&3
            exec 3<&-
            exec {fd}< <(printf named)
            cat <&"$fd"
            exec {fd}<&-
        "#,
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"nested\nouter\nclosed\nnumberednamed");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[cfg(unix)]
#[test]
fn temporary_redirects_do_not_leak_a_shadowed_process_substitution() {
    // Both exec operations change a temporary redirect, not the pipe saved
    // by the surrounding brace group. Its reader still needs EOF at return.
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args([
            "--norc",
            "-c",
            r#"write_to_pipe() {
                   fd=${1##*/}
                   eval "{ exec $fd</dev/null; } $fd</dev/null"
                   eval "{ exec 3<&$fd-; } $fd</dev/null"
                   exec 3<&-
                   eval "{ cat <(echo nested); } $fd>&-"
                   echo restored >"$1"
               }
               write_to_pipe >(cat >out)
               wait
               cat out
               path=>(cat >/dev/null)
               wait
               echo closed
            "#,
        ])
        .current_dir(dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    assert!(wait_promptly(&mut child).success());
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.stdout, b"nested\nrestored\nclosed\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[cfg(unix)]
#[test]
fn a_process_substitution_descriptor_can_be_moved_closed_or_replaced() {
    let output = run_c(
        r#"
            move_input() { fd=${1##*/}; exec 3<&"$fd"-; }
            close_input() { fd=${1##*/}; exec {fd}<&-; }
            replace_input() { fd=${1##*/}; eval "exec $fd< /dev/null"; }
            move_input <(echo moved)
            cat <&3
            exec 3<&-
            close_input <(:)
            replace_input <(:)
            cat <&"$fd" && echo retained
            exec {fd}<&-
        "#,
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"moved\nretained\n");
    assert!(output.stderr.is_empty(), "{output:?}");
}

#[cfg(unix)]
#[test]
fn signal_during_exit_trap_overrides_final_status() {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;

    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["-c", "trap 'sleep 2' EXIT"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jsh EXIT trap");
    std::thread::sleep(Duration::from_millis(200));
    kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).expect("signal EXIT trap");
    let status = wait_promptly(&mut child);
    assert_eq!(status.code(), Some(143));
}

#[cfg(unix)]
#[test]
fn signal_stops_remaining_err_trap_commands() {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;

    let mut child = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .args(["-c", "trap 'sleep 2; echo SHOULD_NOT_RUN' ERR; false"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jsh ERR trap");
    std::thread::sleep(Duration::from_millis(200));
    kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).expect("signal ERR trap");
    let status = wait_promptly(&mut child);
    let mut output = String::new();
    child
        .stdout
        .take()
        .expect("piped stdout")
        .read_to_string(&mut output)
        .expect("read stdout");
    assert_eq!(status.code(), Some(143));
    assert!(!output.contains("SHOULD_NOT_RUN"));
}

#[cfg(target_os = "linux")]
#[test]
fn idle_interactive_term_returns_signal_status() {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;

    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("jsh.pid");
    let rc_file = dir.path().join("idle.jsh");
    std::fs::write(
        &rc_file,
        format!("sh -c 'echo $PPID > {}'\n", pid_file.display()),
    )
    .expect("write rc file");
    let command = format!(
        "{} --rcfile {}",
        env!("CARGO_BIN_EXE_jsh"),
        rc_file.display()
    );
    let mut script = Command::new("script")
        .args(["-qfec", &command, "/dev/null"])
        .env("HOME", dir.path())
        .env_remove("JSH_REAL_HOME")
        .env_remove("JSH_SESSION_ID")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn interactive jsh");
    let input = script.stdin.take().expect("script stdin");
    let deadline = Instant::now() + Duration::from_secs(2);
    let shell_pid = loop {
        // The redirected write creates the file before it publishes the PID.
        // Keep waiting for the complete line, not merely an openable file.
        if let Some(line) = std::fs::read_to_string(&pid_file)
            .ok()
            .filter(|line| line.ends_with('\n'))
        {
            let pid = line.trim_end().parse::<i32>().expect("numeric jsh pid");
            assert!(
                pid > 0,
                "must signal the dedicated shell, not a process group"
            );
            break pid;
        }
        if Instant::now() >= deadline {
            drop(input);
            let _ = script.kill();
            let _ = script.wait();
            panic!("interactive jsh did not reach its prompt");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    kill(Pid::from_raw(shell_pid), Signal::SIGTERM).expect("signal interactive jsh");
    let status = wait_promptly(&mut script);
    drop(input);
    assert_eq!(status.code(), Some(143));
}

#[test]
fn repeated_eval_and_alias_calls_keep_expansions_and_redirects_private() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("redirect");
    let script = r#"
alias say='echo "$word"'
word=first
say extra > "$1"
word=second
say
say last
program='for ((i=0;i<300;i++)); do eval ": $i"; done; echo "$word:$i"'
eval "$program"
word=third
eval "$program"
eval echo '"$word x"'
"#;
    let output = jsh(&["-c", script, "name", path.to_str().unwrap()], "");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "second\nsecond last\nsecond:300\nthird:300\nthird x\n"
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "first extra\n");
}

#[test]
fn trailing_alias_expansion_uses_the_leading_words_of_a_pipeline() {
    let output = run_c("alias wrap='echo '\nalias arg='abc | cat'\nwrap arg\nwrap arg");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "abc\nabc\n");
}

#[test]
fn sourced_files_share_or_save_arguments_at_the_correct_scope() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("args.jsh");
    std::fs::write(
        &path,
        r#"shift
printf 'inside:%s:%s\n' "$0" "$*"
return 7
"#,
    )
    .unwrap();
    let script = r#"
file=$1
set -- one 'two words'
. "$file"
echo "caller:$?:$#:$*"
f() {
    source "$file" temp replace
    echo "restored:$?:$*"
    source "$file"
    echo "function:$?:$*"
}
f x y
echo "after:$*"
"#;
    let output = jsh(&["-c", script, "name", path.to_str().unwrap()], "");
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "inside:name:two words\ncaller:7:1:two words\ninside:name:replace\nrestored:7:x y\ninside:name:y\nfunction:7:y\nafter:two words\n");
}

#[test]
fn set_in_a_sourced_file_replaces_only_the_nearest_argument_list() {
    let dir = tempfile::tempdir().unwrap();
    let inner = dir.path().join("inner.jsh");
    let outer = dir.path().join("outer.jsh");
    std::fs::write(&inner, "set -- 'new value' ''\n").unwrap();
    std::fs::write(&outer, ". \"$inner\" \"$@\"\necho \"nested:$#:$1\"\n").unwrap();
    let script = r#"
inner=$1 outer=$2
set -- original
. "$outer" tmp
echo "after:$#:$1"
f() { . "$inner" tmp; echo "local:$#:$1"; }
f original
. "$inner" tmp
echo "global:$#:$1"
"#;
    let output = jsh(
        &[
            "-c",
            script,
            "name",
            inner.to_str().unwrap(),
            outer.to_str().unwrap(),
        ],
        "",
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "nested:2:new value\nafter:1:original\nlocal:1:original\nglobal:2:new value\n"
    );
}

#[test]
fn errexit_unwinds_an_argumentless_source_without_undoing_its_shift() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fail.jsh");
    std::fs::write(&path, "shift\nfalse\n").unwrap();
    let script = r#"file=$1
set -- one two
trap 'echo "exit:$?:$*:${#BASH_SOURCE[@]}"' EXIT
set -e
. "$file"
echo unreachable"#;
    let output = jsh(&["-c", script, "name", path.to_str().unwrap()], "");
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert_eq!(stdout(&output), "exit:1:two:0\n");
}

#[test]
fn explicit_source_tracks_replacement_since_the_last_function_or_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("args.jsh");
    let inner = dir.path().join("inner.jsh");
    std::fs::write(&inner, ":\n").unwrap();
    let script = r#"file=$1 inner=$2
f() { :; }
set -- caller
. "$file" arg
echo "$*""#;
    for (after, expected) in [
        ("shift", "y"),
        ("f", "caller"),
        (". \"$inner\"", "caller"),
        (". \"$inner\" explicit", "caller"),
        (". \"$inner.missing\" 2>/dev/null", "caller"),
        ("f; set --", ""),
        ("eval 'set -- again'", "again"),
    ] {
        std::fs::write(&path, format!("set -- x y; {after}\n")).unwrap();
        let output = jsh(
            &[
                "-c",
                script,
                "main",
                path.to_str().unwrap(),
                inner.to_str().unwrap(),
            ],
            "",
        );
        assert!(output.status.success(), "{}", stderr(&output));
        assert_eq!(stdout(&output), format!("{expected}\n"), "{after}");
    }
}

#[test]
fn source_errexit_counts_argument_saves_at_nested_program_entry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fail.jsh");
    for (body, args, expected) in [
        ("set -- new; false", "arg", "new"),
        ("fail one two", "", "two"),
        ("fail one two", "arg", "arg"),
    ] {
        std::fs::write(&path, body).unwrap();
        let script = format!(
            r#"file=$1
set -- caller
fail() {{ shift; false; }}
trap 'echo "$?:$*"' EXIT
set -e
. "$file" {args}"#
        );
        let output = jsh(&["-c", &script, "main", path.to_str().unwrap()], "");
        assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
        assert_eq!(stdout(&output), format!("1:{expected}\n"), "{body} {args}");
    }
}

#[test]
fn source_accepts_a_dash_prefixed_filename_after_end_of_options() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("-file"), r#"echo "$1""#).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .current_dir(dir.path())
        .args([
            "-c",
            r#"
source -- -file one
. -- -file two
source -file invalid
echo "$?"
. --
echo "$?"
"#,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output), "one\ntwo\n2\n2\n");
}
