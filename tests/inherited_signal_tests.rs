//! Run both shells with explicit entry dispositions, independent of the
//! terminal or background job that launched the Rust test runner.
use nix::libc;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Output};

const SIGNALS: [i32; 4] = [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM];

fn run(binary: &str, code: &str, ignored: &[i32]) -> Output {
    let ignored = ignored.to_vec();
    let mut cmd = Command::new(binary);
    cmd.args(["--norc", "-c", code])
        .env_remove("BASH_ENV")
        .env_remove("JSH_EXEC_COMPAT");
    // SAFETY: child only changes its own signal dispositions, with
    // async-signal-safe signal(2) before exec. No allocation on success.
    unsafe {
        cmd.pre_exec(move || {
            for sig in SIGNALS.into_iter().chain(ignored.iter().copied()) {
                let handler = if ignored.contains(&sig) {
                    libc::SIG_IGN
                } else {
                    libc::SIG_DFL
                };
                if libc::signal(sig, handler) == libc::SIG_ERR {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    cmd.output().expect("spawn shell")
}

#[test]
fn ignored_entry_signals_keep_their_dispositions_in_commands_and_children() {
    for sig in ["INT", "QUIT", "HUP", "TERM"] {
        for script in [
            "trap -p SIG; trap 'echo unexpected' SIG; trap -p SIG; kill -s SIG $$; echo after",
            "trap - SIG; trap -p SIG; kill -s SIG $$; echo after",
            "trap '' SIG; trap - SIG; (trap -p SIG); echo after",
            "trap 'echo unexpected' SIG; /bin/sh -c 'kill -s SIG $$; echo child'; echo after",
            "trap - SIG; exec /bin/sh -c 'kill -s SIG $$; echo exec'",
        ] {
            check(&script.replace("SIG", sig), &SIGNALS);
        }
    }
}

fn check(script: &str, ignored: &[i32]) {
    let expected = run("/bin/bash", script, ignored);
    let actual = run(env!("CARGO_BIN_EXE_jsh"), script, ignored);
    assert!(
        expected.status.success() || expected.status.signal() == Some(libc::SIGINT),
        "{script}: {expected:?}"
    );
    assert_eq!(actual.status, expected.status, "{script}");
    assert_eq!(actual.stdout, expected.stdout, "{script}");
    assert!(actual.stderr.is_empty(), "{script}: {actual:?}");
}

#[test]
fn ignored_entry_signals_do_not_prevent_other_traps_or_script_resets() {
    check(
        "trap 'echo int' INT QUIT; trap -p INT QUIT; kill -s INT $$; echo done",
        &[libc::SIGQUIT],
    );
    check(
        "trap '' INT; trap - INT; trap 'echo int' INT; kill -s INT $$; echo done",
        &[],
    );
    check("trap 'echo unexpected' INT; trap 'echo term' TERM; kill -s INT $$; kill -s TERM $$; echo done", &[libc::SIGINT,libc::SIGQUIT]);
}

#[test]
fn asynchronous_programs_ignore_int_and_quit_without_job_control() {
    for script in [
        "/bin/bash --norc -c 'trap -p INT QUIT' & wait $!; trap -p INT QUIT",
        "trap 'echo parent' INT QUIT; /bin/bash --norc -c 'trap -p INT QUIT' & wait $!; trap -p INT QUIT",
        "/bin/sh -c 'kill -INT $$; kill -QUIT $$; echo child' & wait $!; echo parent=$?",
        "/bin/bash --norc -c 'trap -p INT QUIT' | cat & wait $!",
        "shopt -s lastpipe; : | /bin/bash --norc -c 'trap -p INT QUIT' & wait $!",
        "set -m; /bin/bash --norc -c 'trap -p INT QUIT' & wait $!; echo done",
    ] {
        check(script, &[]);
    }
}

// Keep the expected results independent of the installed Bash. The
// reference used to record the child dispositions is always /bin/bash.
fn check_modes(script: &str, ignored: &[i32], bash53: &str, bash52: &str) {
    for (mode, expected) in [
        ("", bash53),
        ("JSH_EXEC_COMPAT=5.3; ", bash53),
        ("JSH_EXEC_COMPAT=5.2; ", bash52),
    ] {
        let script = format!("{mode}{script}");
        let actual = run(env!("CARGO_BIN_EXE_jsh"), &script, ignored);
        assert!(actual.status.success(), "{script}: {actual:?}");
        assert_eq!(actual.stdout, expected.as_bytes(), "{script}: {ignored:?}");
        assert!(actual.stderr.is_empty(), "{script}: {actual:?}");
    }
}

#[test]
fn background_exec_and_foreground_descendants_observe_the_selected_version() {
    let child = "/bin/bash --norc -c 'trap -p INT QUIT; echo child'";
    let both = "trap -- '' SIGINT\ntrap -- '' SIGQUIT\nchild\nwait=0\n";
    let neither = "child\nwait=0\n";
    let int = "trap -- '' SIGINT\nchild\nwait=0\n";
    let quit = "trap -- '' SIGQUIT\nchild\nwait=0\n";
    for (template, ignored, current, legacy) in [
        ("exec @", &[][..], both, neither),
        ("true && exec @", &[], both, neither),
        (
            "trap 'echo parent' QUIT; false || exec @",
            &[],
            both,
            neither,
        ),
        ("{ exec @; }", &[], both, neither),
        (": | exec @", &[], both, neither),
        ("trap '' QUIT; exec @", &[], both, quit),
        ("true && exec @", &[libc::SIGINT], both, int),
        ("true && exec @", &[libc::SIGQUIT], both, quit),
        ("true && @", &[], both, neither),
        ("true && : | @", &[], both, neither),
        ("(:; @)", &[], both, neither),
        ("{ trap - INT; exec @; }", &[], quit, neither),
        ("{ trap - QUIT; : | @; }", &[], int, neither),
        ("{ trap - INT QUIT; exec @; }", &[], neither, neither),
        ("{ trap 'echo hit' INT; @; }", &[], quit, neither),
        ("{ trap '' INT; exec @; }", &[], both, int),
        (
            "{ trap 'echo hit' QUIT; trap - QUIT; exec @; }",
            &[],
            both,
            neither,
        ),
        ("set -m; exec @", &[], neither, neither),
        ("JSH_EXEC_COMPAT=5.2 exec @", &[], neither, neither),
        ("JSH_EXEC_COMPAT=5.3 exec @", &[], both, both),
    ] {
        let script = format!("{} & wait $!; echo wait=$?", template.replace('@', child));
        check_modes(&script, ignored, current, legacy);
    }
}

#[test]
fn job_ignores_reach_the_program_without_leaking_into_the_parent() {
    // Some /bin/sh implementations ignore QUIT themselves. Have an
    // external kill signal its own PID after exec restores dispositions.
    let kill = ["/bin/kill", "/usr/bin/kill"]
        .into_iter()
        .find(|path| nix::unistd::access(*path, nix::unistd::AccessFlags::X_OK).is_ok())
        .expect("an external kill executable");
    for (signal, status) in [("INT", 130), ("QUIT", 131)] {
        for prefix in ["", "exec "] {
            let script = format!(
                "true && {prefix}/bin/sh -c 'ulimit -c 0; exec {kill} -{signal} $$' & \
                 wait $! 2>/dev/null; echo wait=$?; trap -p INT QUIT"
            );
            check_modes(&script, &[], "wait=0\n", &format!("wait={status}\n"));
        }
    }
}

#[test]
fn execfail_only_allows_the_parent_shell_to_continue() {
    for script in [
        "shopt -s execfail; { exec /jsh-no-exec-861f725a 2>/dev/null; echo unexpected; } & wait $!; echo wait=$?",
        "shopt -s execfail; (exec /jsh-no-exec-861f725a 2>/dev/null; echo unexpected); echo status=$?",
        "shopt -s execfail; trap '' QUIT; exec /jsh-no-exec-861f725a 2>/dev/null; echo status=$?; trap -p QUIT",
    ] {
        check(script, &[]);
    }
}

#[test]
fn failed_exec_distinguishes_explicit_paths_from_lookup_failures_for_exit_traps() {
    for (program, status, stdout) in [
        ("/jsh-no-exec-861f725a", 127, ""),
        ("./jsh-no-exec-861f725a", 127, ""),
        ("/dev/null", 126, ""),
        ("jsh-no-exec-861f725a", 127, "exit=127\n"),
    ] {
        let body = format!("trap 'echo exit=$?' EXIT; exec {program} 2>/dev/null; echo survived");
        let actual = run(env!("CARGO_BIN_EXE_jsh"), &body, &[]);
        assert_eq!(actual.status.code(), Some(status), "{body}: {actual:?}");
        assert_eq!(actual.stdout, stdout.as_bytes(), "{body}");
        assert!(actual.stderr.is_empty(), "{body}: {actual:?}");

        // execfail lets the parent keep its trap. A subshell still exits,
        // without disturbing the outer shell's EXIT trap.
        check(&format!("shopt -s execfail; {body}"), &[]);
        check(
            &format!("shopt -s execfail; trap 'echo parent=$?' EXIT; ({body}); echo status=$?"),
            &[],
        );
    }
}

#[test]
fn explicit_resets_in_asynchronous_groups_distinguish_int_and_quit() {
    for script in [
        r#"{ trap - INT; kill -INT "$BASHPID"; echo unexpected; } & wait $!; echo wait=$?"#,
        r#"{ trap 'echo caught' INT; trap - INT; kill -INT "$BASHPID"; } & wait $!; echo wait=$?"#,
        r#"{ trap '' INT; trap - INT; kill -INT "$BASHPID"; } & wait $!; echo wait=$?"#,
        r#"{ trap - INT; trap 'echo hit' INT; kill -INT "$BASHPID"; echo ok; } & wait $!"#,
        r#"{ trap - QUIT; kill -QUIT "$BASHPID"; echo ok; } & wait $!; echo wait=$?"#,
        r#"trap '' INT QUIT; { trap - INT QUIT; kill -QUIT "$BASHPID"; echo ok; kill -INT "$BASHPID"; } & wait $!; echo wait=$?; trap -p INT QUIT"#,
    ] {
        check(script, &[]);
    }
}

#[test]
fn trap_lists_and_preserves_other_inherited_ignores() {
    let ignored = [
        libc::SIGXFSZ,
        libc::SIGXCPU,
        libc::SIGUSR1,
        libc::SIGUSR2,
        libc::SIGALRM,
        libc::SIGTTOU,
        libc::SIGWINCH,
    ];
    for script in [
        "trap -p; trap 'echo bad' XFSZ USR1 WINCH; trap - XFSZ USR2 ALRM; trap -p",
        "trap - XFSZ; kill -s XFSZ $$; kill -s USR1 $$; echo ok",
        "(trap -p XFSZ WINCH); /bin/bash --norc -c 'trap -p XFSZ WINCH TTOU'",
        "exec /bin/bash --norc -c 'trap -p XFSZ WINCH TTOU'",
    ] {
        check(script, &ignored);
    }
    // Rust starts with SIGPIPE ignored even when the launcher did not.
    check("trap -p PIPE; trap 'echo hit' PIPE; trap -p PIPE; kill -s PIPE $$; trap - PIPE; trap -p PIPE", &[]);
}

#[test]
fn ignored_chld_preserves_wait_status_until_exec() {
    for ignored in [&[][..], &[libc::SIGCHLD][..]] {
        check("trap '' CHLD; /bin/sh -c 'exit 7'; echo fg=$?; /bin/sh -c 'exit 8' & wait $!; echo bg=$?", ignored);
        check(
            "trap '' CHLD; (/bin/bash --norc -c 'trap -p CHLD; exit 9'; echo nested=$?)",
            ignored,
        );
    }
}

#[test]
fn pipe_distinguishes_inheritance_from_runtime_and_explicit_ignores() {
    for script in [
        "trap -p PIPE; trap 'echo caught' PIPE; trap -p PIPE; kill -PIPE $$; echo survived",
        "trap - PIPE; trap -p PIPE; kill -PIPE $$; echo survived",
        "(trap -p PIPE); /bin/sh -c 'kill -PIPE $$; echo child'; echo status=$?",
        "/bin/sh -c 'kill -PIPE $$; echo child' | cat; echo parent",
        "exec /bin/sh -c 'kill -PIPE $$; echo exec'",
        "shopt -s execfail; exec ./missing 2>/dev/null; trap -p PIPE; kill -PIPE $$; echo after",
    ] {
        check(script, &[libc::SIGPIPE]);
    }
    check(
        "trap '' PIPE; exec /bin/sh -c 'kill -PIPE $$; echo exec'",
        &[],
    );
    for script in [
        "kill -PIPE $$; echo unexpected",
        "trap '' PIPE; trap - PIPE; kill -PIPE $$; echo unexpected",
        "trap 'echo caught' PIPE; kill -PIPE $$; trap - PIPE; kill -PIPE $$; echo unexpected",
    ] {
        let expected = run("/bin/bash", script, &[]);
        let actual = run(env!("CARGO_BIN_EXE_jsh"), script, &[]);
        assert_eq!(expected.status.signal(), Some(libc::SIGPIPE), "{script}");
        assert_eq!(actual.status, expected.status, "{script}");
        assert_eq!(actual.stdout, expected.stdout, "{script}");
        assert_eq!(actual.stderr, expected.stderr, "{script}");
    }
}
