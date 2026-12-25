//! Run both shells with explicit entry dispositions, independent of the
//! terminal or background job that launched the Rust test runner.
use nix::libc;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Output};

const SIGNALS: [i32; 4] = [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM];

fn run(binary: &str, code: &str, ignored: &[i32]) -> Output {
    let ignored = ignored.to_vec();
    let mut cmd = Command::new(binary);
    cmd.args(["--norc", "-c", code]).env_remove("BASH_ENV");
    // SAFETY: child only changes its own signal dispositions, with
    // async-signal-safe signal(2) before exec. No allocation on success.
    unsafe {
        cmd.pre_exec(move || {
            for sig in SIGNALS {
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
