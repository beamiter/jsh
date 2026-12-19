//! Keep these process-wide signal dispositions in a dedicated test binary.
use jsh::signal;
use nix::libc;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};

#[test]
fn foreground_registration_forwards_only_unconsumed_signals() {
    signal::install_noninteractive_signals();
    for (sig, consume) in [
        (libc::SIGINT, true),
        (libc::SIGINT, false),
        (libc::SIGHUP, false),
        (libc::SIGTERM, false),
    ] {
        signal::reset_pending_signals();
        // The child has started, but the shell has not yet published its
        // process group. Keeping stdin open lets us order signal and EOF.
        let mut child = Command::new("/bin/cat")
            .stdin(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        assert_eq!(unsafe { libc::raise(sig) }, 0);
        assert_eq!(signal::pending_status(), Some(128 + sig));
        if consume {
            assert_eq!(signal::take_pending_status(), Some(128 + sig));
        }
        signal::set_foreground_pgid(Some(child.id() as i32));
        drop(child.stdin.take());
        let status = child.wait().unwrap();
        signal::set_foreground_pgid(None);
        if consume {
            assert!(status.success(), "{status}");
        } else {
            assert_eq!(status.signal(), Some(sig), "{status}");
        }
    }
    signal::reset_pending_signals();

    // A previous shutdown request determines the shell's exit status, but
    // a running group should still get the actual signal sent to it.
    let mut child = Command::new("/bin/cat")
        .stdin(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    signal::set_foreground_pgid(Some(child.id() as i32));
    signal::TERMINATION_SIGNAL.store(libc::SIGTERM, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
    drop(child.stdin.take());
    let status = child.wait().unwrap();
    signal::set_foreground_pgid(None);
    assert_eq!(status.signal(), Some(libc::SIGINT));
    assert_eq!(signal::pending_status(), Some(128 + libc::SIGTERM));
    signal::reset_pending_signals();
}
