//! Bash 5.2 parity for the execution engine: `break`/`continue N`, traps
//! (signals, EXIT, ERR, DEBUG, RETURN), the call stack (`$LINENO`,
//! `FUNCNAME`, `BASH_SOURCE`, `BASH_LINENO`, `caller`, `$_`,
//! `BASH_COMMAND`), the `time` reserved word, `{name}` and moving
//! redirections, `select`, `coproc`, `local -` and
//! `command_not_found_handle`.
//!
//! Every expected output below was produced by running the same script with
//! `bash --norc --noprofile -c` (bash 5.2) in an empty directory; bash is not
//! needed to run these tests.

use nix::libc;
use std::fs;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Generous: a broken trap or wait must fail the test, not hang the suite.
const DEADLINE: Duration = Duration::from_secs(30);

fn run_in(dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_jsh"));
    // Golden trap listings were recorded in a foreground shell with
    // default dispositions. Python ignores XFSZ, and a background test
    // driver can ignore INT and QUIT. Inheritance has separate tests in
    // inherited_signal_tests.rs.
    // SAFETY: only async-signal-safe signal(2) runs in the forked child.
    unsafe {
        command.pre_exec(|| {
            for sig in [
                libc::SIGINT,
                libc::SIGQUIT,
                libc::SIGHUP,
                libc::SIGTERM,
                libc::SIGXFSZ,
            ] {
                if libc::signal(sig, libc::SIG_DFL) == libc::SIG_ERR {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    let mut child = command
        .args(args)
        .current_dir(dir)
        .env("HOME", dir)
        .env("LC_ALL", "C.UTF-8")
        .env_remove("TIMEFORMAT")
        .env_remove("COLUMNS")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn jsh");
    let started = Instant::now();
    loop {
        if child.try_wait().expect("poll jsh").is_some() {
            return child.wait_with_output().expect("collect jsh output");
        }
        if started.elapsed() > DEADLINE {
            let _ = child.kill();
            let output = child.wait_with_output().expect("collect jsh output");
            panic!(
                "jsh did not finish: {args:?}\nstdout: {}\nstderr: {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Exit status, or minus the signal number for a process killed by one
/// (Python's convention, in which the expectations were recorded).
fn status_of(output: &Output) -> Option<i32> {
    output
        .status
        .code()
        .or_else(|| output.status.signal().map(|signal| -signal))
}

/// Run `script` with `jsh -c` in a fresh directory and compare stdout and
/// the exit status with bash's.
fn expect(script: &str, stdout: &str, status: i32) {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = run_in(dir.path(), &["--norc", "-c", script]);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        stdout,
        "script: {script}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        status_of(&output),
        Some(status),
        "script: {script}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A trapped signal interrupts `wait`, which returns 128+N, and the trap
/// runs. The sender repeats until it is killed, so the signal is certain to
/// land while `wait` blocks however the processes are scheduled; signals
/// that arrive earlier just run the (cheap) trap between commands.
#[test]
fn trapped_signal_interrupts_wait() {
    expect(
        r#"trap 'n=$((n+1))' USR1; pid=$$
(while kill -USR1 $pid 2>/dev/null; do sleep 0.02; done) & sender=$!
sleep 30 & sleeper=$!
wait $sleeper; echo "wait=$?"
kill $sender $sleeper
[ "$n" -ge 1 ] && echo trapped"#,
        "wait=138\ntrapped\n",
        0,
    );
}

/// A script is bash's `main` frame; sourced files and functions stack on it.
#[test]
fn call_stack_in_a_script_matches_bash() {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("main.sh"),
        r#"echo "top [${FUNCNAME[*]}] ${#FUNCNAME[@]} [${BASH_SOURCE[*]}] [${BASH_LINENO[*]}] $LINENO"
h() { echo "h [${BASH_LINENO[*]}] [${FUNCNAME[*]}] [${BASH_SOURCE[*]}]"; caller; caller 0; caller 1; echo st=$?; }
h
k() { h; }
k
. ./lib.sh
echo "after source $LINENO"
caller; echo st=$?
"#,
    )
    .expect("write main.sh");
    fs::write(
        dir.path().join("lib.sh"),
        r#"echo "lib [${FUNCNAME[*]}] [${BASH_SOURCE[*]}] [${BASH_LINENO[*]}] $LINENO"
caller; caller 0
h
"#,
    )
    .expect("write lib.sh");
    let output = run_in(dir.path(), &["main.sh"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "top [] 0 [main.sh] [0] 1
h [3 0] [h main] [main.sh main.sh]
3 main.sh
3 main main.sh
st=1
h [4 5 0] [h k main] [main.sh main.sh main.sh]
4 main.sh
4 k main.sh
5 main main.sh
st=0
lib [] [./lib.sh main.sh] [6 0] 1
6 main.sh
6 main main.sh
h [3 6 0] [h source main] [main.sh ./lib.sh main.sh]
3 ./lib.sh
3 source ./lib.sh
6 main main.sh
st=0
after source 7
0 NULL
st=0
"
    );
}

/// A non-numeric count is fatal for a non-interactive shell (status 128),
/// as for any POSIX special builtin error in bash.
#[test]
fn non_numeric_loop_count_is_fatal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = run_in(
        dir.path(),
        &[
            "--norc",
            "-c",
            "for i in 1; do break x; echo inloop; done; echo st=$?",
        ],
    );
    assert_eq!(output.status.code(), Some(128));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    assert!(String::from_utf8_lossy(&output.stderr).contains("break: x: numeric argument required"));
}

/// `break 2` leaves both loops.
#[test]
fn break_n_leaves_enclosing_loops() {
    expect(
        r##"for i in 1 2; do for j in 1 2; do echo $i$j; break 2; done; done; echo after"##,
        r##"11
after
"##,
        0,
    );
}

/// `continue 2` skips the rest of the outer iteration too.
#[test]
fn continue_n_continues_outer_loop() {
    expect(
        r##"for i in 1 2; do for j in 1 2; do continue 2; echo no; done; echo no2; done; echo done"##,
        r##"done
"##,
        0,
    );
}

/// A count larger than the nesting depth acts on the outermost loop.
#[test]
fn loop_count_beyond_depth_means_outermost() {
    expect(
        r##"for i in 1 2; do for j in a b; do echo $i$j; break 5; done; done; for i in 1 2; do for j in a b; do echo $i$j; continue 5; done; done; echo after"##,
        r##"1a
1a
2a
after
"##,
        0,
    );
}

/// `break 0` is an error (status 1) that leaves every enclosing loop.
#[test]
fn break_zero_reports_and_leaves_every_loop() {
    expect(
        r##"for i in 1 2; do for j in a b; do break 0; echo after-break; done; echo outer$i; done; echo st=$?"##,
        r##"st=1
"##,
        0,
    );
}

/// Counted control flow crosses `while`/`until` loops, including from their conditions.
#[test]
fn continue_n_through_while_and_until() {
    expect(
        r##"i=0; while [ $i -lt 3 ]; do i=$((i+1)); for j in 1 2; do continue 2; done; echo no; done; echo $i
for o in 1 2; do x=0; while x=$((x+1)); [ $x -lt 3 ] || break 2; do echo $o$x; done; echo after-while; done; echo end
x=0; until x=$((x+1)); if [ $x -lt 3 ]; then continue; fi; true; do echo unreachable; done; echo x=$x"##,
        r##"3
11
12
end
x=1
"##,
        0,
    );
}

/// Whitespace and a sign are accepted, as by bash's legal_number.
#[test]
fn loop_count_accepts_bash_number_syntax() {
    expect(
        r##"for i in 1 2; do break " 2"; done; for i in 1 2; do break +1; echo x; done; echo st=$?"##,
        r##"st=0
"##,
        0,
    );
}

/// A function's `break` cannot leave its caller's loop.
#[test]
fn functions_do_not_see_the_callers_loops() {
    expect(
        r##"f() { break; }; for i in 1 2; do f; echo $i; done 2>/dev/null"##,
        r##"1
2
"##,
        0,
    );
}

/// `select` is a loop for `break N`.
#[test]
fn select_counts_as_a_loop() {
    expect(
        r##"printf '1\n2\n' | { select x in a b; do for i in 1; do break 2; done; echo no; done; echo out; } 2>/dev/null"##,
        r##"out
"##,
        0,
    );
}

/// `trap` and `trap -p` list in signal order with re-readable quoting.
#[test]
fn trap_listing_is_ordered_and_quoted() {
    expect(
        r##"trap "echo a" INT TERM 10 SIGHUP; trap "" QUIT; trap "echo 'q'" EXIT; trap; echo ---; trap -p INT QUIT; echo ---; trap -p USR2; echo st=$?"##,
        r##"trap -- 'echo '\''q'\''' EXIT
trap -- 'echo a' SIGHUP
trap -- 'echo a' SIGINT
trap -- '' SIGQUIT
trap -- 'echo a' SIGUSR1
trap -- 'echo a' SIGTERM
---
trap -- 'echo a' SIGINT
trap -- '' SIGQUIT
---
st=0
q
"##,
        0,
    );
}

/// EXIT comes first and DEBUG, ERR, RETURN last.
#[test]
fn trap_listing_includes_shell_conditions() {
    expect(
        r##"trap "echo e" EXIT; trap "echo r" RETURN; trap "echo er" ERR; trap -p; trap - EXIT"##,
        r##"trap -- 'echo e' EXIT
trap -- 'echo er' ERR
trap -- 'echo r' RETURN
"##,
        0,
    );
}

/// Numbers, lowercase names and the SIG prefix name the same signal; one operand or a leading number resets.
#[test]
fn trap_condition_spellings() {
    expect(
        r##"trap -- "echo dd" INT; trap -p INT; trap INT; trap -p INT; trap 'echo a' usr1; trap -p; trap 10; trap 'echo b' sigint 0; trap -p; trap 0 2; trap -p; echo end"##,
        r##"trap -- 'echo dd' SIGINT
trap -- 'echo a' SIGUSR1
trap -- 'echo b' EXIT
trap -- 'echo b' SIGINT
end
"##,
        0,
    );
}

/// An invalid condition fails with status 1 but valid ones still apply.
#[test]
fn trap_rejects_unknown_conditions() {
    expect(
        r##"trap "echo x" FOO EXIT 2>/dev/null; echo st=$?; trap "echo x" 99 2>/dev/null; echo st=$?; trap -p EXIT FOO 2>/dev/null; echo st=$?; trap - EXIT"##,
        r##"st=1
st=1
trap -- 'echo x' EXIT
st=1
"##,
        0,
    );
}

/// Linux has 31 fixed signals, then the real-time range exposed by libc.
/// glibc and musl reserve different slots, so their last rows differ.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn trap_dash_l_matches_bash_layout() {
    let (min, max) = (libc::SIGRTMIN(), libc::SIGRTMAX());
    let last_row = (31 + max - min) % 5 + 1;
    let mut expected = String::from(concat!(
        " 1) SIGHUP\t 2) SIGINT\t 3) SIGQUIT\t 4) SIGILL\t 5) SIGTRAP\n",
        " 6) SIGABRT\t 7) SIGBUS\t 8) SIGFPE\t 9) SIGKILL\t10) SIGUSR1\n",
        "11) SIGSEGV\t12) SIGUSR2\t13) SIGPIPE\t14) SIGALRM\t15) SIGTERM\n",
    ));
    for delta in (1..last_row).rev() {
        expected.push_str(&format!("{}) SIGRTMAX-{delta}\t", max - delta));
    }
    expected.push_str(&format!("{max}) SIGRTMAX"));
    if last_row < 5 {
        expected.push('\t');
    }
    expected.push('\n');
    for builtin in ["trap", "kill"] {
        expect(
            &format!("{builtin} -l | head -3; {builtin} -l | tail -1"),
            &expected,
            0,
        );
    }
}

/// A subshell resets caught traps, but `trap -p` still shows the parent's until it sets its own.
#[test]
fn subshells_show_but_do_not_keep_parent_traps() {
    expect(
        r##"trap "echo hi" INT; echo "$(trap -p INT)"; (trap -p INT); (trap "echo z" USR1; trap -p)"##,
        r##"trap -- 'echo hi' SIGINT
trap -- 'echo hi' SIGINT
trap -- 'echo z' SIGUSR1
"##,
        0,
    );
}

/// Trapped INT, TERM, HUP and USR1 run their action and the shell carries on.
#[test]
fn trapped_signal_runs_action_and_continues() {
    expect(
        r##"trap 'echo int' INT; trap 'echo term' TERM; trap 'echo hup' HUP; trap 'echo usr1' 10; kill -INT $$; kill -TERM $$; kill -HUP $$; kill -USR1 $$; echo after"##,
        r##"int
term
hup
usr1
after
"##,
        0,
    );
}

/// A signal that arrives during a foreground command runs its trap after the command.
#[test]
fn trap_waits_for_the_foreground_command() {
    expect(
        r##"trap 'echo got' USR1; sh -c 'kill -USR1 $PPID; echo child-done'; echo after"##,
        r##"child-done
got
after
"##,
        0,
    );
}

/// Another signal's trap runs inside a trap action, as in bash.
#[test]
fn signal_trap_nests_inside_another_signals_trap() {
    expect(
        r##"pid=$$; trap 'echo usr2' USR2; trap 'echo usr1-start; kill -USR2 $pid; echo usr1-end' USR1; kill -USR1 $$; echo done"##,
        r##"usr1-start
usr2
usr1-end
done
"##,
        0,
    );
}

/// Real-time signals are trapped by name and listed with bash's names.
#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn realtime_signal_trap() {
    expect(
        &format!(
            "trap 'echo rt' RTMIN+1; trap -p; kill -{} $$; echo after",
            libc::SIGRTMIN() + 1
        ),
        r##"trap -- 'echo rt' SIGRTMIN+1
rt
after
"##,
        0,
    );
}

/// ERR and `set -e` apply to the commands of trap actions, EXIT included.
#[test]
fn trap_actions_run_as_command_lists() {
    expect(
        r##"trap 'echo err' ERR; trap 'false; echo t' USR1; kill -USR1 $$; trap 'false' EXIT; echo x"##,
        r##"err
t
x
err
"##,
        0,
    );
}

/// A failure under `set -e` in a trap action ends the shell.
#[test]
fn errexit_inside_a_trap_action_exits() {
    expect(
        r##"set -e; trap 'false; echo in-trap' USR1; kill -USR1 $$; echo after"##,
        r##""##,
        1,
    );
}

/// `return` in a trap action returns from the interrupted function.
#[test]
fn trap_action_can_return_from_function() {
    expect(
        r##"f() { trap 'return 3' USR1; kill -USR1 $$; echo no; }; f; echo "st=$?"; trap - USR1; for i in 1 2 3; do trap 'break' USR1; kill -USR1 $$; echo "i=$i"; done; echo end"##,
        r##"st=3
end
"##,
        0,
    );
}

/// `$?` after a trap action is the interrupted command's status.
#[test]
fn trap_action_preserves_status() {
    expect(
        r##"trap 'false' USR1; true; kill -USR1 $$; echo "st=$?""##,
        r##"st=0
"##,
        0,
    );
}

/// The `trap cleanup EXIT INT TERM` idiom.
#[test]
fn cleanup_trap_on_exit_int_and_term() {
    expect(
        r##"cleanup() { echo "cleaning $1"; }; trap 'cleanup term' TERM; trap 'cleanup exit' EXIT; kill -TERM $$; echo working"##,
        r##"cleaning term
working
cleaning exit
"##,
        0,
    );
}

/// `exit` inside a trap action ends the shell with that status, after the EXIT trap.
#[test]
fn trap_action_can_exit() {
    expect(
        r##"trap 'echo bye; exit 7' USR1; trap 'echo exiting $?' EXIT; kill -USR1 $$; echo not-reached"##,
        r##"bye
exiting 7
"##,
        7,
    );
}

/// `trap - SIG` puts back the default, so the signal kills the shell again.
#[test]
fn reset_trap_restores_default_action() {
    expect(
        r##"trap 'echo x' USR1; trap - USR1; kill -USR1 $$; echo survived"##,
        r##""##,
        -10,
    );
}

/// `trap '' SIG` ignores the signal in children too.
#[test]
fn ignored_signal_is_inherited_by_children() {
    expect(
        r##"trap '' USR1 TERM; sh -c 'kill -USR1 $$; kill -TERM $$; echo child-survived'; echo parent-alive"##,
        r##"child-survived
parent-alive
"##,
        0,
    );
}

/// A subshell does not run its parent's signal trap; the default action applies.
#[test]
fn subshell_resets_caught_signal() {
    expect(
        r##"trap 'echo parent' USR1; ( sh -c 'kill -USR1 $PPID'; echo sub-alive ); echo "st=$?""##,
        r##"st=138
"##,
        0,
    );
}

/// `$?` inside the EXIT trap is the exit status.
#[test]
fn exit_trap_sees_exit_status() {
    expect(
        r##"trap 'echo "exit=$?"' EXIT; exit 3"##,
        r##"exit=3
"##,
        3,
    );
}

/// A subshell's EXIT trap runs when the subshell ends.
#[test]
fn subshell_runs_its_own_exit_trap() {
    expect(
        r##"(trap 'echo sub-exit $?' EXIT; echo in-sub; exit 4); echo "after $?"; x=$(trap 'echo cs-exit' EXIT; echo hi); echo "[$x]""##,
        r##"in-sub
sub-exit 4
after 4
[hi
cs-exit]
"##,
        0,
    );
}

/// ERR fires for failing commands inside groups and bodies, once.
#[test]
fn err_trap_fires_once_per_failure() {
    expect(
        r##"trap 'echo err' ERR; { false; }; echo a; { false; echo x; }; if true; then false; fi; for i in 1; do false; done; case x in x) false;; esac; echo b"##,
        r##"err
a
err
x
err
err
err
b
"##,
        0,
    );
}

/// Conditions, negations and non-final `&&`/`||` operands do not fire ERR.
#[test]
fn err_trap_skips_conditional_contexts() {
    expect(
        r##"trap 'echo err' ERR; while false; do :; done; ! true; false && true; true && false; false | true; true | false; if false; then :; fi; echo c"##,
        r##"err
err
c
"##,
        0,
    );
}

/// A failing subshell, `((...))` and `[[...]]` fire ERR.
#[test]
fn err_trap_for_subshell_arith_and_cond() {
    expect(
        r##"trap 'echo err' ERR; (false); (( 0 )); [[ -z x ]]; echo d"##,
        r##"err
err
err
d
"##,
        0,
    );
}

/// Without `set -E`, a function does not see the ERR trap, but its failing call fires it.
#[test]
fn err_trap_not_inherited_by_functions() {
    expect(
        r##"trap 'echo err' ERR; f() { false; echo in; trap -p ERR; }; f; g() { false; }; g; g && echo yes; echo out; trap -p ERR"##,
        r##"in
err
out
trap -- 'echo err' ERR
"##,
        0,
    );
}

/// An ERR trap a function sets for itself stays after it returns.
#[test]
fn err_trap_set_in_function_persists() {
    expect(
        r##"trap 'echo err' ERR; f() { trap 'echo ferr' ERR; false; }; f; false"##,
        r##"ferr
ferr
ferr
"##,
        1,
    );
}

/// With `set -E` the trap fires inside functions, subshells and substitutions too.
#[test]
fn errtrace_inherits_err_trap() {
    expect(
        r##"set -E; trap 'echo err' ERR; f() { false; }; f; (false); x=$(false; echo z); echo "out $x""##,
        r##"err
err
err
err
out err
z
"##,
        0,
    );
}

/// `eval false` fails inside eval and as a command, as in bash.
#[test]
fn eval_failure_fires_err_twice() {
    expect(
        r##"trap 'echo err' ERR; eval false; echo m"##,
        r##"err
err
m
"##,
        0,
    );
}

/// DEBUG runs before simple commands and loop/case headers, with BASH_COMMAND.
#[test]
fn debug_trap_reports_each_command() {
    expect(
        r##"trap 'echo "d:$BASH_COMMAND"' DEBUG; for i in 1 2; do :; done; case x in x) :;; esac; f() { echo in f; }; f; x=$(echo cs); echo "$x" >/dev/null; { echo grp; }; while false; do :; done; true | cat; a=1 b=2; echo   "spaced   arg"  2>&1"##,
        r##"d:for i in 1 2
d::
d:for i in 1 2
d::
d:case x in 
d::
d:f
in f
d:x=$(echo cs)
d:echo "$x" > /dev/null
d:echo grp
grp
d:false
d:true
d:cat
d:a=1 b=2
d:echo "spaced   arg" 2>&1
spaced   arg
"##,
        0,
    );
}

/// DEBUG sees the previous status and the upcoming command's line.
#[test]
fn debug_trap_status_and_lineno() {
    expect(
        r##"trap 'echo "dbg $? $LINENO"' DEBUG; false
echo x"##,
        r##"dbg 0 1
dbg 1 2
x
"##,
        0,
    );
}

#[test]
fn debug_nonzero_without_extdebug_keeps_running() {
    expect(
        r#"trap 'false' DEBUG
false | true
echo "ran:$?:${PIPESTATUS[*]}"
echo normal"#,
        "ran:0:1 0\nnormal\n",
        0,
    );
}

#[test]
fn debug_action_has_its_own_errexit_context() {
    for command in [
        "echo run",
        "! echo run",
        "echo run || :",
        "if echo run; then :; fi",
    ] {
        for mode in ["set -e", "set -e; shopt -s extdebug"] {
            expect(
                &format!(
                    r#"{mode}; trap '[[ $BASH_COMMAND != "echo run" ]]' DEBUG; {command}; echo unreachable"#
                ),
                "",
                1,
            );
        }
    }
    expect("set -e; trap 'false || true' DEBUG; echo ran", "ran\n", 0);
}

#[test]
fn extdebug_lastpipe_with_no_upstream_child() {
    expect(
        r#"shopt -s lastpipe extdebug
trap '[[ $BASH_COMMAND != *skip* ]]' DEBUG
echo skip | true
echo "plain:$?:${PIPESTATUS[*]}"
set -o pipefail
echo skip | false
echo "pipefail:$?:${PIPESTATUS[*]}"
false | echo skip | true
echo "partial:$?:${PIPESTATUS[*]}""#,
        "plain:0:0\npipefail:127:1\npartial:1:1 0\n",
        0,
    );
}

#[test]
fn extdebug_toggle_updates_both_trace_flags() {
    expect(
        r#"shopt -s extdebug
[[ -o functrace && -o errtrace ]] && echo inherited
set +T
shopt -q extdebug && echo enabled
shopt -u extdebug
[[ ! -o functrace && ! -o errtrace ]] && echo off
set -ET
shopt -u extdebug
[[ ! -o functrace && ! -o errtrace ]] && echo off"#,
        "inherited\nenabled\noff\noff\n",
        0,
    );
}

#[test]
fn extdebug_skips_before_expansion_and_preserves_pipeline_statuses() {
    expect(
        r#"shopt -s extdebug
trap '[[ $BASH_COMMAND != *skip* ]]' DEBUG
false | true
echo skip "${missing:?bad}" > touched
echo "status:$?:${PIPESTATUS[*]}"
[[ ! -e touched ]] && echo clean
echo skip && echo continued
! echo skip
echo negated:$?"#,
        "status:0:1 0\nclean\ncontinued\nnegated:1\n",
        0,
    );
}

#[test]
fn extdebug_skips_pipeline_stages_without_leaking_descriptors() {
    expect(
        r#"shopt -s extdebug
trap '[[ $BASH_COMMAND != *skip* ]]' DEBUG
echo skip | cat
echo "first:$?:${PIPESTATUS[*]}"
false | echo skip
echo "last:$?:${PIPESTATUS[*]}"
false | echo skip | cat
echo "middle:$?:${PIPESTATUS[*]}"
false | true
echo skip | echo skip
echo "none:$?:${PIPESTATUS[*]}""#,
        "first:0:0\nlast:1:1\nmiddle:0:1 0\nnone:0:1 0\n",
        0,
    );
}

#[test]
fn extdebug_returns_the_started_pipeline_status_only_for_implicit_return() {
    expect(
        r#"debug_two(){ return 2; }
shopt -s extdebug
trap 'if [[ $BASH_COMMAND == "echo skip" ]]; then debug_two; fi' DEBUG
f(){ false | true | echo skip; echo unreachable; }
f
echo normal:$?
set -o pipefail
f
echo pipefail:$?
trap 'if [[ $BASH_COMMAND == "echo skip" ]]; then return 2; fi' DEBUG
f
echo explicit:$?"#,
        "normal:0\npipefail:1\nexplicit:2\n",
        0,
    );
}

#[test]
fn extdebug_status_two_unwinds_only_the_innermost_frame() {
    expect(
        r#"echo 'echo start; echo skip; echo tail' > example
shopt -s extdebug
trap 'if [[ $BASH_COMMAND == "echo skip" ]]; then (exit 2); fi' DEBUG
inner(){ echo first; echo skip; echo last; }
outer(){ inner; echo inner:$?; source ./example; echo source:$?; }
outer
echo skip
echo outside:$?"#,
        "first\ninner:2\nstart\nsource:2\noutside:0\n",
        0,
    );
}

#[test]
fn debug_explicit_return_suppresses_current_command() {
    expect(
        r#"set -T
trap 'if [[ $BASH_COMMAND == "echo skip" ]]; then return 7; fi' DEBUG
f(){ echo first; echo skip; echo last; }
f
echo function:$?"#,
        "first\nfunction:7\n",
        0,
    );
}

#[test]
fn extdebug_can_reject_function_entry() {
    expect(
        r#"shopt -s extdebug
trap 'if [[ $BASH_COMMAND == f && -n ${FUNCNAME[0]} ]]; then false; fi' DEBUG
f(){ echo body; }
f
echo function:$?"#,
        "function:1\n",
        0,
    );
}

#[test]
fn extdebug_skips_headers_and_arithmetic() {
    expect(
        r#"shopt -s extdebug
trap '[[ $BASH_COMMAND != *skip* ]]' DEBUG
x=0
(( x++, skip++ ))
echo arithmetic:$?:$x
[[ a == skip ]] && echo condition
for k in skip two; do echo body; done
echo for:$?:$k
case skip in *) echo matched;; esac
echo case:$?
select v in skip two; do echo nope; break; done < /dev/null
echo select:$?"#,
        "arithmetic:0:0\ncondition\nfor:1:\ncase:0\nselect:0\n",
        0,
    );
}

#[test]
fn debug_visits_arithmetic_loop_clauses_on_the_header_line() {
    expect(
        r#"shopt -s extdebug
trap 'echo "$LINENO:$BASH_COMMAND"; [[ $BASH_COMMAND != *stop* ]]' DEBUG
for ((i=0;i<1;i++)); do
    :
done
for ((;stop;)); do echo nope; break; done
(( i++ ))"#,
        "3:((i=0))\n3:((i<1))\n4::\n3:((i++))\n3:((i<1))\n6:((1))\n6:((stop))\n7:(( i++ ))\n",
        0,
    );
}

#[test]
fn extdebug_reports_function_definition_sites() {
    expect(
        r#"JSH_EXEC_COMPAT=5.2
f()
{ :; }
function g { :; }
echo 'f(){ :; }' > example
shopt -s extdebug
declare -F f g
source ./example
declare -F f
declare -Fp f
shopt -u extdebug
declare -F f"#,
        "f 2 environment\ng 4 environment\nf 1 ./example\ndeclare -f f\nf\n",
        0,
    );
}

/// DEBUG also runs before the commands of other trap actions.
#[test]
fn debug_trap_runs_inside_other_traps() {
    expect(
        r##"trap 'echo dbg' DEBUG; trap 'echo err' ERR; trap 'echo usr1' USR1; false; kill -USR1 $$; trap - DEBUG"##,
        r##"dbg
dbg
dbg
dbg
err
dbg
dbg
usr1
dbg
"##,
        0,
    );
}

/// `trap - DEBUG` stops it.
#[test]
fn debug_trap_off() {
    expect(
        r##"trap 'echo d' DEBUG; trap - DEBUG; echo plain"##,
        r##"d
plain
"##,
        0,
    );
}

/// With `set -T` DEBUG runs inside functions, once more as they start.
#[test]
fn functrace_passes_debug_to_functions() {
    expect(
        r##"set -T; trap 'echo "d:$BASH_COMMAND"' DEBUG; f() { echo infunc; }; f"##,
        r##"d:f
d:f
d:echo infunc
infunc
"##,
        0,
    );
}

/// A DEBUG trap set inside a function stays after it returns.
#[test]
fn debug_trap_set_in_function_persists() {
    expect(
        r##"f() { trap 'echo "fd:$BASH_COMMAND"' DEBUG; echo a; }; f; echo b; trap - DEBUG"##,
        r##"fd:echo a
a
fd:echo b
b
fd:trap - DEBUG
"##,
        0,
    );
}

/// RETURN fires when a function that set it, or a sourced file, finishes.
#[test]
fn return_trap_fires_for_functions_and_source() {
    expect(
        r##"f() { trap 'echo "ret $?"' RETURN; false; }; f; echo "st=$?"; echo 'echo in-src' > s.sh; . ./s.sh; echo after"##,
        r##"ret 1
st=1
in-src
ret 0
after
"##,
        0,
    );
}

/// A global RETURN trap is hidden from functions unless `set -T`.
#[test]
fn return_trap_not_inherited_without_functrace() {
    expect(
        r##"trap 'echo ret' RETURN; f() { :; }; f; echo x; set -T; f; echo y"##,
        r##"x
ret
y
"##,
        0,
    );
}

/// After `return N` the RETURN trap sees the previous command's status; the call returns N.
#[test]
fn return_trap_status_is_last_command() {
    expect(
        r##"f() { trap 'echo "ret $?"' RETURN; return 3; }; f; echo "st=$?""##,
        r##"ret 0
st=3
"##,
        0,
    );
}

/// LINENO for continuations, multi-line words, functions, eval and here-documents.
#[test]
fn lineno_follows_bash() {
    expect(
        r##"echo a \
  $LINENO
echo $LINENO; true &&
echo $LINENO
f() {
  echo "f $LINENO"
}
f
for i in $LINENO; do echo "for $i $LINENO"; done
eval "echo eval \$LINENO
echo eval2 \$LINENO"
echo "multi
line $LINENO"
(
echo sub $LINENO
)
cat <<END
hd $LINENO
END
x=1 \
  y=2
echo end $LINENO"##,
        r##"a 1
3
4
f 6
for 9 9
eval 11
eval2 12
multi
line 13
sub 15
hd 17
end 22
"##,
        0,
    );
}

/// A command substitution continues the line count of its command, from its first non-blank line.
#[test]
fn command_substitution_lines() {
    expect(
        r##"x=$(echo $LINENO); echo $x
y=$(

echo $LINENO
); echo $y"##,
        r##"1
5
"##,
        0,
    );
}

/// LINENO inside the ERR trap is the failing command's line.
#[test]
fn err_trap_reports_failing_line() {
    expect(
        r##"trap 'echo "err at $LINENO"' ERR
true
false
f() {
  false
}
f"##,
        r##"err at 3
err at 7
"##,
        1,
    );
}

/// FUNCNAME, BASH_LINENO, BASH_SOURCE and caller for `-c` code.
#[test]
fn call_stack_arrays_in_c_mode() {
    expect(
        r##"h() { echo "h ${BASH_LINENO[*]} ${FUNCNAME[*]} ${BASH_SOURCE[*]}"; caller; caller 0 || echo none; }
h
k() { h; }
k
echo "[${FUNCNAME[*]}] ${#FUNCNAME[@]} ${#BASH_LINENO[@]}"; caller; echo st=$?"##,
        r##"h 2 h environment
2 NULL
none
h 3 4 h k environment environment
3 environment
3 k environment
[] 0 0
st=1
"##,
        0,
    );
}

/// A sourced file is a frame; its functions keep their file.
#[test]
fn call_stack_through_sourced_files() {
    expect(
        r##"printf 'g() { echo "${FUNCNAME[*]} | ${BASH_SOURCE[*]} | ${BASH_LINENO[*]}"; }\ncaller\n' > lib.sh
. ./lib.sh
f() { g; }
f"##,
        r##"2 NULL
g f | ./lib.sh environment | 3 4
"##,
        0,
    );
}

/// `$_` is the previous simple command's last argument.
#[test]
fn underscore_is_last_argument() {
    expect(
        r##"true; echo "[$_]"; f() { echo in "$_"; }; true x; f arg1 arg2; echo "[$_]"; echo "a b" >/dev/null; echo "[$_]"; for i in 1 2; do :; done; echo "[$_]"; x=$(echo q r); echo "[$_]"; true v; eval 'echo ev: $_'; echo "e2: $_""##,
        r##"[true]
in x
[arg2]
[a b]
[:]
[]
ev: v
e2: echo ev: $_
"##,
        0,
    );
}

/// BASH_COMMAND, also inside an ERR trap.
#[test]
fn bash_command_names_current_command() {
    expect(
        r##"echo "$BASH_COMMAND"; trap 'echo "failed: $BASH_COMMAND"' ERR; false arg"##,
        r##"echo "$BASH_COMMAND"
failed: false arg
"##,
        1,
    );
}

#[test]
fn pipeline_negations_cancel_including_errexit_and_err() {
    expect(
        r#"set -eo pipefail
trap 'echo ERR:$?' ERR
! ! ! true
echo "odd:$?:${PIPESTATUS[*]}"
! ! (exit 17) | true
echo unreachable"#,
        "odd:1:0\nERR:17\n",
        17,
    );
    expect(
        r#"set -e
f() { false; echo continued; }
! ! ! f
! ! f
echo unreachable"#,
        "continued\n",
        1,
    );
}

#[test]
fn negation_only_suppresses_nested_failures_when_errexit_was_enabled() {
    expect(
        r#"set -E
trap 'echo "ERR:$?"' ERR
f() { false; echo ran; }
! f
! f || echo recovered
set -e
! f
echo done"#,
        "ERR:1\nran\nran\nrecovered\nran\ndone\n",
        0,
    );
    expect("f() { set -e; false; echo ran; }; ! f; echo after", "", 1);
}

#[test]
fn bare_and_continued_pipeline_prefixes() {
    expect(
        r#"false
! # one complete command
echo "$?:${PIPESTATUS[*]}"
! !
echo "$?:${PIPESTATUS[*]}"
! \
! \
! false
echo "$?:${PIPESTATUS[*]}"
TIMEFORMAT=timer
{ ! time ! time ! false; } 2>&1
echo "$?""#,
        "1:0\n0:0\n0:1\ntimer\n0\n",
        0,
    );
    expect("printf abc | ! ! true", "", 2);
    expect("! ! && echo unreachable", "", 2);
}

#[test]
fn repeated_negation_preserves_input_substitution_and_literal_bangs() {
    expect(
        r#"printf 'one two\n' >f
x=$(! ! <f); echo "$x:$?"
x=$(! ! ! <f); echo "$x:$?"
! ! [[ ! -n '' ]] && printf '<%s>' ! ! !! \! '! !'"#,
        "one two:0\none two:0\n<!><!><!!><!><! !>",
        0,
    );
}

#[test]
fn negated_conditionals_record_their_own_status_outside_pipes() {
    expect(
        r#"! ! ! [[ -n x ]]
echo "$?:${PIPESTATUS[*]}"
! ! ! ((0))
echo "$?:${PIPESTATUS[*]}"
! ! ! [[ -n x ]] | false
echo "$?:${PIPESTATUS[*]}""#,
        "1:1\n0:0\n0:0 1\n",
        0,
    );
}

#[test]
fn nounset_in_compound_pipeline_stages() {
    expect(
        r#"set -u; unset missing
{ [[ missing -eq 1 ]]; echo unreachable; } | cat
echo "${PIPESTATUS[*]}"
: | if true; then [[ $((missing)) == 1 ]]; fi | cat
echo "${PIPESTATUS[*]}"
f() { [[ missing -eq 1 ]]; }
f | cat
echo "${PIPESTATUS[*]}"
{ f; } | cat
echo "${PIPESTATUS[*]}""#,
        "1 0\n0 1 0\n127 0\n1 0\n",
        0,
    );
}

#[test]
fn compound_pipestatus() {
    expect(
        r#"! { false | true; }
echo "$?:${PIPESTATUS[*]}"
if true | false; then echo unreachable; fi
echo "$?:${PIPESTATUS[*]}"
while false | false; do echo unreachable; done
echo "$?:${PIPESTATUS[*]}"
(exit 3) | (exit 4)
for i in; do :; done
case z in a) true;; esac
f() { false | true; }
echo "$?:${PIPESTATUS[*]}"
! f
echo "$?:${PIPESTATUS[*]}"
! (exit 17)
echo "$?:${PIPESTATUS[*]}""#,
        "1:1 0\n0:0 1\n0:1 1\n0:3 4\n1:0\n0:17\n",
        0,
    );
}

#[test]
fn nounset_inside_pipeline_builtins() {
    expect(
        r#"set -u; unset missing
eval '[[ missing -eq 1 ]]' | cat
echo "${PIPESTATUS[*]}"
eval "$missing" | cat
echo "${PIPESTATUS[*]}"
let missing | cat
echo "${PIPESTATUS[*]}"
f() { eval '[[ missing -eq 1 ]]'; }
f | cat
echo "${PIPESTATUS[*]}""#,
        "1 0\n127 0\n1 0\n127 0\n",
        0,
    );
}

#[test]
fn negated_compound_redirects() {
    expect(
        r#"(exit 5) | (exit 3)
! { echo unreachable; } 2>/dev/null <missing
echo "$?:${PIPESTATUS[*]}"
! { true 2>/dev/null <missing; }
echo "$?:${PIPESTATUS[*]}"
(exit 5) | (exit 3)
! { { true; } 2>/dev/null <missing; }
echo "$?:${PIPESTATUS[*]}"
! (false) 2>/dev/null <missing
echo "$?:${PIPESTATUS[*]}"
! { true; } 2>/dev/null <missing | false
echo "$?:${PIPESTATUS[*]}""#,
        "1:5 3\n0:1\n0:5 3\n1:0\n0:1 1\n",
        0,
    );
}

#[test]
fn conditional_redirects() {
    expect(
        r#"(exit 5) | (exit 3)
! ((1)) 2>/dev/null <missing
echo "$?:${PIPESTATUS[*]}"
(exit 5) | (exit 3)
! [[ -n $(echo expanded >side) ]] 2>/dev/null <missing
echo "$?:${PIPESTATUS[*]}"
[[ ! -e side ]] && echo skipped
! [[ -n $(echo x) ]] </dev/null
echo "$?:${PIPESTATUS[*]}""#,
        "1:5 3\n1:5 3\nskipped\n1:1\n",
        0,
    );
}

/// `time` keeps the pipeline status and writes to the shell's stderr.
#[test]
fn time_reports_on_stderr_and_keeps_status() {
    expect(
        r##"TIMEFORMAT=T; time false; echo st=$?; time true 2>/dev/null | false; echo st=$?; { time ! false; echo st=$?; ! time false; echo st=$?; } 2>&1; time=5; echo $time time"##,
        r##"st=1
st=1
T
st=0
T
st=0
5 time
"##,
        0,
    );
}

/// TIMEFORMAT escapes, `-p`, the default layout and an empty format.
#[test]
fn time_formats() {
    expect(
        r##"TIMEFORMAT='a%%b %R|%3lR|%0R|%U|%1S|%P'; { time true; } 2>&1 | sed 's/[0-9][0-9]*/N/g'; unset TIMEFORMAT; { time true; } 2>&1 | sed 's/[0-9]/N/g'; { time -p true; } 2>&1 | sed 's/[0-9]/N/g'; TIMEFORMAT=; { time true; } 2>&1; TIMEFORMAT=x%q; { time true; } 2>/dev/null; echo done"##,
        r##"a%b N.N|NmN.Ns|N|N.N|N.N|N.N

real	NmN.NNNs
user	NmN.NNNs
sys	NmN.NNNs
real N.NN
user N.NN
sys N.NN
done
"##,
        0,
    );
}

/// `time` alone and with compound commands.
#[test]
fn time_without_pipeline_and_compounds() {
    expect(
        r##"TIMEFORMAT=t; { time { sleep 0; }; time (true); time for i in 1; do :; done; time; echo st=$?; } 2>&1"##,
        r##"t
t
t
t
st=0
"##,
        0,
    );
}

/// `{name}>file` allocates a descriptor from 10 and keeps it open.
#[test]
fn fd_variable_open_write_read_close() {
    expect(
        r##"exec {fd}>out.txt; [ $fd -ge 10 ] && echo ge10; echo hi >&$fd; exec {fd}>&-; cat out.txt; echo data > in.txt; exec {rfd}<in.txt; read -r l <&$rfd; echo $l; exec {rfd}<&-"##,
        r##"ge10
hi
data
"##,
        0,
    );
}

/// The variable is set by builtins and functions, not by external commands.
#[test]
fn fd_variable_on_builtins_functions_and_externals() {
    expect(
        r##"/bin/true {fd}>x.txt; echo "ext[$fd]"; true {g}>y.txt; echo "bi[$g]"; f() { echo inf >&$h; }; f {h}>z.txt; echo "fn[$h]"; cat z.txt"##,
        r##"ext[]
bi[10]
fn[11]
inf
"##,
        0,
    );
}

/// `{n}>&3`, array elements, and closing through an unset name.
#[test]
fn fd_variable_dup_array_and_errors() {
    expect(
        r##"exec 3>o.txt; exec {n}>&3; echo viaN >&$n; cat o.txt; arr=(); exec {arr[2]}>z.txt; echo "[${arr[2]}]"; exec {nope}<&- 2>/dev/null; echo st=$?"##,
        r##"viaN
[11]
st=1
"##,
        0,
    );
}

/// `N>&M-` moves the descriptor and leaves M closed.
#[test]
fn fd_move_closes_the_source() {
    expect(
        r##"exec 3>out.txt; exec 4>&3-; echo moved >&4; exec 4>&-; cat out.txt; { echo x >&3; } 2>/dev/null || echo fd3-closed; echo inp > i.txt; exec 5<i.txt; exec 6<&5-; read -r l <&6; echo $l
echo moved2 3>out2.txt 4>&3- >&4; cat out2.txt"##,
        r##"moved
fd3-closed
inp
moved2
"##,
        0,
    );
}

/// Writing to a closed stdout is an error, as in bash.
#[test]
fn closed_stdout_makes_echo_fail() {
    expect(
        r##"echo hi >&- 2>/dev/null; echo st=$?; (echo x >&-) 2>/dev/null; echo st=$?"##,
        r##"st=1
st=1
"##,
        0,
    );
}

/// Menu and prompt on stderr, invalid choices select nothing, EOF ends with status 1.
#[test]
fn select_reads_replies_like_bash() {
    expect(
        r##"printf '1\n\n3\nfoo\n2\n' | { select x in a b; do echo "[$x] [$REPLY]"; done; echo st=$?; } 2>&1"##,
        r##"1) a
2) b
#? [a] [1]
#? 1) a
2) b
#? [] [3]
#? [] [foo]
#? [b] [2]
#? 
st=1
"##,
        0,
    );
}

/// Long menus use columns across $COLUMNS.
#[test]
fn select_lays_out_columns() {
    expect(
        r##"printf '1\n' | { PS3='> '; select x in a b c d e f g h i j k l; do echo $x; break; done; } 2>&1"##,
        r##"1) a    3) c   5) e   7) g   9) i  11) k
2) b    4) d   6) f   8) h  10) j  12) l
> a
"##,
        0,
    );
}

/// Unnamed and named coprocesses, their descriptor arrays and PIDs.
#[test]
fn coproc_simple_and_named() {
    expect(
        r##"coproc cat; echo hi >&${COPROC[1]}; exec {COPROC[1]}>&-; read -r l <&${COPROC[0]}; echo $l; echo ${#COPROC[@]} ${COPROC_PID:+pid}
coproc UP { tr a-z A-Z; }; echo abc >&${UP[1]}; exec {UP[1]}>&-; read -r l <&${UP[0]}; echo $l; wait $UP_PID; echo st=$?"##,
        r##"hi
2 pid
ABC
st=0
"##,
        0,
    );
}

/// `local -` makes `set` options local to the function.
#[test]
fn local_dash_restores_set_options() {
    expect(
        r##"f() { local -; set -e; set -f; echo *; }; touch zz; f; [[ $- == *e* ]] && echo leaked || echo restored; echo *; local - 2>/dev/null; echo st=$?"##,
        r##"*
restored
zz
st=1
"##,
        0,
    );
}

/// The handler gets the command and arguments, in a separate environment.
#[test]
fn command_not_found_handle_runs_in_a_child() {
    expect(
        r##"command_not_found_handle() { x=changed; echo "cnf: $*"; return 3; }; x=orig; nosuch_zz a b; echo "st=$? $x"; ./nosuch_zz 2>/dev/null; echo st=$?"##,
        r##"cnf: nosuch_zz a b
st=3 orig
st=127
"##,
        0,
    );
}

#[test]
fn explicit_exit_preserves_function_context_and_redirects() {
    expect(
        r##"trap 'echo "exit $? ${FUNCNAME[*]} /$x/ $@ ($#) ${BASH_SOURCE[*]} ${BASH_LINENO[*]} $BASH_COMMAND"' EXIT; f() { local x=abc; g x y z; }; g() { exit 6; }; f A"##,
        "exit 6 g f /abc/ x y z (3) environment environment 1 1 exit 6\n",
        6,
    );
    let dir = tempfile::tempdir().unwrap();
    let script = r##"trap 'echo "exit $? $x $1"; exit 7' EXIT; f() { local x=abc; x=tmp exit 4 >inner; }; f A >outer"##;
    let out = run_in(dir.path(), &["--norc", "-c", script]);
    assert_eq!(status_of(&out), Some(7));
    assert!(out.stdout.is_empty());
    assert_eq!(
        fs::read(dir.path().join("inner")).unwrap(),
        b"exit 4 abc A\n"
    );
    assert_eq!(fs::read(dir.path().join("outer")).unwrap(), b"");
}

#[test]
fn exit_trap_runs_once_per_shell_and_can_override_the_status() {
    expect(
        r##"trap 'echo first; trap "echo again" EXIT; g' EXIT; g() { exit 8; }; f() { exit 2; }; f"##,
        "first\n",
        8,
    );
    expect(
        r##"trap 'echo parent; (trap "echo child" EXIT; exit 8); echo after:$?' EXIT; exit 5"##,
        "parent\nchild\nafter:8\n",
        5,
    );
    expect(
        r##"trap 'echo "exit $? ${FUNCNAME[*]} $@"; return 3; echo no' EXIT; f() { exit 5; }; f A"##,
        "exit 5 f A\n",
        3,
    );
    expect("trap 'true; exit' EXIT; exit 9", "", 9);
}

#[test]
fn exit_and_return_parse_a_signed_long_and_expose_the_low_byte() {
    expect(
        r##"f() { return -- '  -1  '; }; f; echo status=$?; g() { return 4294967297; }; g; echo status=$?; trap 'echo exit=$?' EXIT; exit -- 9223372036854775807"##,
        "status=255\nstatus=1\nexit=255\n",
        255,
    );
    expect(
        "trap 'echo exit=$?' EXIT; exit 9223372036854775808",
        "exit=2\n",
        2,
    );
    expect("f() { return 7 8; }; f || echo wrong; echo wrong", "", 1);
}

#[test]
fn readonly_functions_survive_redefinition_unset_and_attribute_removal() {
    expect(
        r##"f() { echo old; }; readonly -f f; echo ro=$?; f() { echo new; }; echo def=$?; f; unset -f f; echo us=$?; f; declare +r -f f; echo r=$?; f=5; unset f; echo var=$?; unset f; echo bare=$?; f"##,
        "ro=0\ndef=1\nold\nus=1\nold\nr=1\nvar=0\nbare=1\nold\n",
        0,
    );
    expect(
        "f() { :; }; g() { :; }; declare -fr f; declare -F; declare -F f; declare -fp f; readonly -f; declare -Fr; unset -fv g; echo status=$?; g",
        "declare -fr f\ndeclare -f g\nf\nf () \n{ \n    :\n}\ndeclare -fr f\nf () \n{ \n    :\n}\ndeclare -fr f\ndeclare -fr f\nstatus=1\n", 0,
    );
}

#[test]
fn trace_attribute_selects_individual_functions_for_debug_and_return_traps() {
    expect(
        "f() { :; }; declare -ft f; declare -F; trap 'echo ret' RETURN; f; declare +t -f f; f; declare -F",
        "declare -ft f\nret\ndeclare -f f\n", 0,
    );
    expect(
        r##"f() { echo hi; }; declare -ft f; trap 'echo debug:${FUNCNAME[*]}' DEBUG; f; trap - DEBUG"##,
        "debug:\ndebug:f\ndebug:f\nhi\ndebug:\n",
        0,
    );
}

#[test]
fn function_export_tracks_redefinition_and_removal_without_implicit_import() {
    expect(
        "f() { :; }; export -f f; declare -F; declare -f f; echo ==; export -pf; export -nf f; declare -F",
        "declare -fx f\nf () \n{ \n    :\n}\n==\nf () \n{ \n    :\n}\ndeclare -fx f\ndeclare -f f\n", 0,
    );
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_jsh"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("BASH_FUNC_jsh_import_probe%%", "() { echo imported; }")
        .args(["--norc", "-c", "declare -F jsh_import_probe || echo absent"])
        .output()
        .unwrap();
    assert_eq!(output.stdout, b"absent\n");
}

#[test]
fn errexit_trap_retains_the_failing_frame_and_unwinds_redirected_calls() {
    expect(
        r##"set -eT; trap 'echo "exit $? $x ${FUNCNAME[*]} $# $* ${BASH_SOURCE[*]} ${BASH_LINENO[*]} $BASH_COMMAND"' EXIT; trap 'echo returned' RETURN; x=top; f(){ local x=f; g B C; }; g(){ local x=g; false; }; f aa"##,
        "exit 1 top g f 2 B C environment environment 1 1 false\n",
        1,
    );
    expect(
        r##"set -e; trap 'echo "exit $? $x ${FUNCNAME[*]} $# $*"' EXIT; x=top; f(){ local x=f; g B C 2>/dev/null; }; g(){ local x=g; false; }; f aa"##,
        "exit 1 top f 1 aa\n",
        1,
    );
    expect(
        r##"(set -e; trap 'echo "exit $? $x ${FUNCNAME[*]} $# $*"; return 12' EXIT; x=top; f(){ local x=f; g B C; }; g(){ local x=g; false; }; f aa)"##,
        "exit 1 g g f 2 B C\n",
        12,
    );
    expect(
        r##"(set -e; trap 'echo "exit $? $x ${FUNCNAME[*]} $# $*"' EXIT; x=top; f(){ local x=f; g B C 2>/dev/null; }; g(){ local x=g; false; }; f aa)"##,
        "exit 1 f f 1 aa\n",
        1,
    );
    expect(
        r##"set -e
trap 'echo "exit $? $LINENO /${FUNCNAME[*]}/ /${BASH_LINENO[*]}/ $*"' EXIT
f() {
 local x=abc
 false
}
f a"##,
        "exit 1 1 /f/ /7/ a\n",
        1,
    );
    expect(
        r##"set -eu; trap 'echo "exit $? $x ${FUNCNAME[*]} $# $*"; return 12' EXIT; x=top; unset undefined; f(){ local x=abc; echo "$undefined"; }; f aa 2>/dev/null || :"##,
        "exit 1 abc f 1 aa\n",
        12,
    );
    expect(
        r##"set -e; trap 'echo "exit $? $x ${FUNCNAME[*]} $# $*"' EXIT; x=top; unset undefined; f(){ local x=abc; echo "${undefined:?bad}"; }; f aa 2>/dev/null"##,
        "exit 1 abc f 1 aa\n",
        1,
    );
    expect(
        r##"set -u; trap 'echo "exit $? $x /${FUNCNAME[*]}/"' EXIT; x=top; unset undefined; f(){ local x=abc; echo "$undefined"; }; f aa 2>/dev/null"##,
        "exit 127 top //\n",
        127,
    );
}

#[test]
fn redefining_and_unsetting_a_running_function_keeps_both_active_bodies() {
    expect(
        r##"f(){ echo "old $*"; f(){ echo "new $*"; unset -f f; echo "removed $*"; }; f inner; echo "old continues $*"; }; f outer; type -t f || echo absent"##,
        "old outer\nnew inner\nremoved inner\nold continues outer\nabsent\n",
        0,
    );
}

#[test]
fn nested_programs_restore_the_callers_command_for_traps() {
    expect(
        r##"trap 'echo "err $? <$BASH_COMMAND>"' ERR; trap 'echo "end $? <$BASH_COMMAND>"' EXIT; eval 'echo "$BASH_COMMAND"; false'"##,
        r##"echo "$BASH_COMMAND"
err 1 <false>
err 1 <eval 'echo "$BASH_COMMAND"; false'>
end 1 <eval 'echo "$BASH_COMMAND"; false'>
"##,
        1,
    );
    expect(
        r##"echo false >part; trap 'echo "err $? <$BASH_COMMAND>"' ERR; trap 'echo "ret $? <$BASH_COMMAND>"' RETURN; trap 'echo "end $? <$BASH_COMMAND>"' EXIT; source ./part arg"##,
        "err 1 <false>\nret 1 <source ./part arg>\nerr 1 <source ./part arg>\nend 1 <source ./part arg>\n",
        1,
    );
    expect(
        r##"trap 'echo "end $? $x [$*] [${FUNCNAME[*]}] <$BASH_COMMAND>"' EXIT; f(){ local x=f; exit 9; }; eval 'eval "f bar"'"##,
        "end 9 f [bar] [f] <eval 'eval \"f bar\"'>\n",
        9,
    );
}

#[test]
fn exit_redirection_depends_on_the_enclosing_command_string() {
    let dir = tempfile::tempdir().unwrap();
    let script = r##"trap 'echo "$? <$BASH_COMMAND>"' EXIT; exit 7 >inner"##;
    fs::write(dir.path().join("script"), script).unwrap();
    for (args, file_trap) in [
        (vec!["--norc", "-c", script], false),
        (vec!["--norc", "script"], true),
    ] {
        let out = run_in(dir.path(), &args);
        assert_eq!(status_of(&out), Some(7));
        let expected = b"7 <exit 7 > inner>\n".as_slice();
        assert_eq!(out.stdout, if file_trap { b"" } else { expected });
        assert_eq!(
            fs::read(dir.path().join("inner")).unwrap(),
            if file_trap { expected } else { b"" }
        );
    }
    let script = r##"trap 'echo "$? <$BASH_COMMAND>"' EXIT; eval 'exit 3 >inner' >outer"##;
    let out = run_in(dir.path(), &["--norc", "-c", script]);
    assert_eq!(status_of(&out), Some(3));
    assert_eq!(out.stdout, b"3 <eval 'exit 3 >inner' > outer>\n");
    for name in ["inner", "outer"] {
        assert_eq!(fs::read(dir.path().join(name)).unwrap(), b"");
    }
}

#[test]
fn errexit_unwinds_nested_calls_and_stops_at_the_innermost_redirect() {
    expect(
        r##"set -e; trap 'echo "end $? $x [$*] [${FUNCNAME[*]}] <$BASH_COMMAND>"' EXIT; x=top; f(){ local x=f; g b 2>/dev/null; }; g(){ local x=g; false; }; f a 2>/dev/null"##,
        "end 1 top [a] [f] <false>\n",
        1,
    );
    expect(
        r##"(set -e; trap 'echo "end $? $x [$*] [${FUNCNAME[*]}] <$BASH_COMMAND>"' EXIT; x=top; f(){ local x=f; g b 2>/dev/null; }; g(){ local x=g; false; }; f a 2>/dev/null)"##,
        "end 1 f [a] [f] <false>\n",
        1,
    );
    expect(
        r##"set -e; set -- outer; echo 'f inside' >part; trap 'echo "end $? $x [$*] [${FUNCNAME[*]}] <$BASH_COMMAND>"' EXIT; x=top; f(){ local x=f; false; }; source ./part file"##,
        "end 1 top [file] [source] <source ./part file>\n",
        1,
    );
    expect(
        r##"(set -e; trap 'echo "end $? $x [$*] [${FUNCNAME[*]}] <$BASH_COMMAND>"' EXIT; x=top; f(){ local x=f; false; }; eval 'f arg')"##,
        "end 1 top [arg] [f] <eval 'f arg'>\n",
        1,
    );
}

#[test]
fn script_shebang_preserves_function_and_caller_line_numbers() {
    let dir = tempfile::tempdir().unwrap();
    let script = r##"#!/usr/bin/env jsh
echo "line=$LINENO"
f(){ echo "line=$LINENO fn=${FUNCNAME[*]} at=${BASH_LINENO[*]}"; }
f
"##;
    fs::write(dir.path().join("script"), script).unwrap();
    let checked = run_in(dir.path(), &["--check", "script"]);
    assert_eq!(status_of(&checked), Some(0), "{checked:?}");
    assert!(checked.stdout.is_empty());
    let out = run_in(dir.path(), &["--norc", "script"]);
    assert_eq!(status_of(&out), Some(0));
    assert_eq!(out.stdout, b"line=2\nline=3 fn=f main at=4 0\n");
}

#[test]
fn prefix_binding_expands_left_to_right_and_restores_the_parent_scope() {
    expect(
        r#"unset x y; set -u
           x=old; x=new x+=er y="$x" /bin/sh -c 'echo "$x:$y"'
           echo "$x:${y-unset}"
           x=7 y=$((x++)) /bin/sh -c 'echo "$x:$y"'
           echo "$x:${y-unset}"
           x=left y=$x /bin/sh -c 'echo "$x:$y"' | cat
           echo "$x:${y-unset}""#,
        "newer:newer\nold:unset\n8:7\n8:unset\nleft:left\n8:unset\n",
        0,
    );
}

#[test]
fn prefixes_use_plain_exported_scalars_and_honor_readonly_before_expansion() {
    expect(
        r#"declare -i n=4; declare -u tag=old; readonly fixed=original
           n=2+3 tag=raw fixed=${missing:?bad} /bin/sh -c 'echo "$n:$tag:${fixed-unset}"'
           n+=2+3 tag+=tail /bin/sh -c 'echo "$n:$tag"'
           tag= y=${tag:=changed} z=$tag /bin/sh -c 'echo "$tag:$y:$z"'
           echo "$n:$tag:$fixed""#,
        "2+3:raw:unset\n9:OLDTAIL\nchanged:CHANGED:changed\n4:CHANGED:original\n",
        0,
    );
}

#[test]
fn arithmetic_rejects_readonly_writes_before_the_next_operand() {
    expect(
        r#"readonly x=1; i=0; ((x++,i++)); echo "$?:$i"
           a=(7); readonly a; ((a[0]=4,i++)); echo "$?:$i"
           y=$((x++)) /bin/echo NEVER; echo NEVER"#,
        "1:0\n1:0\n",
        1,
    );
}

#[test]
fn command_forwards_the_original_argv_to_the_missing_command_handler() {
    expect(
        r#"command_not_found_handle(){ echo "$1:$2:$flag"; flag=child; return 43; }
           flag=outer
           flag=one command jsh_missing_33a1 "a b"; echo "$?:$flag"
           flag=two command -p jsh_missing_33a1 "a b"; echo "$?:$flag""#,
        "jsh_missing_33a1:a b:one\n43:outer\njsh_missing_33a1:a b:two\n43:outer\n",
        0,
    );
}
