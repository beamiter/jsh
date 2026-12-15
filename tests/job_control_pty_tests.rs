//! Terminal ownership and process-group tests require a real controlling PTY.
#![cfg(target_os = "linux")]

use nix::pty::{openpty, Winsize};
use nix::sys::signal::{killpg, Signal};
use nix::unistd::{getpgid, tcgetpgrp, Pid};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const PROMPT_READY: &str = "\x1b[?2004h";

struct TerminalShell {
    child: Child,
    master: File,
    buffer: Vec<u8>,
    job: Option<Pid>,
    home: tempfile::TempDir,
}

impl TerminalShell {
    fn start() -> Self {
        Self::start_with_env(&[])
    }

    fn start_with_env(environment: &[(&str, &str)]) -> Self {
        let home = tempfile::tempdir().unwrap();
        let size = Winsize {
            ws_row: 24,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = openpty(Some(&size), None).expect("open PTY");
        let mut command = Command::new(env!("CARGO_BIN_EXE_jsh"));
        command
            .arg("--norc")
            .current_dir(home.path())
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", "/usr/bin:/bin")
            .env("TERM", "xterm-256color")
            .env("NO_COLOR", "1")
            .envs(environment.iter().copied())
            .stdin(Stdio::from(pty.slave.try_clone().unwrap()))
            .stdout(Stdio::from(pty.slave.try_clone().unwrap()))
            .stderr(Stdio::from(pty.slave));
        // SAFETY: only async-signal-safe system calls run after fork. Stdio
        // already points to the PTY slave when pre_exec is called.
        unsafe {
            command.pre_exec(|| {
                nix::unistd::setsid().map_err(io::Error::from)?;
                if nix::libc::ioctl(0, nix::libc::TIOCSCTTY, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().expect("spawn JSH on PTY");
        let master = File::from(pty.master);
        let flags = nix::fcntl::OFlag::O_NONBLOCK.bits();
        // SAFETY: master is a live file descriptor owned by the test.
        assert_eq!(
            unsafe { nix::libc::fcntl(master.as_raw_fd(), nix::libc::F_SETFL, flags) },
            0
        );
        let mut shell = Self {
            child,
            master,
            buffer: Vec::new(),
            job: None,
            home,
        };
        shell.expect(PROMPT_READY);
        shell
    }

    fn pid(&self) -> Pid {
        Pid::from_raw(self.child.id() as i32)
    }

    fn send(&mut self, text: &str) {
        self.send_bytes(text.as_bytes());
    }

    fn send_bytes(&mut self, bytes: &[u8]) {
        self.master.write_all(bytes).expect("write to PTY");
    }

    fn expect(&mut self, text: &str) {
        let mut bytes = [0u8; 4096];
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(position) = self
                .buffer
                .windows(text.len())
                .position(|s| s == text.as_bytes())
            {
                self.buffer.drain(..position + text.len());
                return;
            }
            assert!(
                Instant::now() < deadline,
                "waiting for {text:?} in {:?}",
                String::from_utf8_lossy(&self.buffer)
            );
            match self.master.read(&mut bytes) {
                Ok(0) => panic!("PTY closed while waiting for {text:?}"),
                Ok(read) => self.buffer.extend_from_slice(&bytes[..read]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!(
                    "read PTY while waiting for {text:?}: {error}. Output tail: {:?}",
                    String::from_utf8_lossy(&self.buffer[self.buffer.len().saturating_sub(512)..])
                ),
            }
        }
    }

    fn foreground_job(&mut self) -> Pid {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let group = tcgetpgrp(&self.master).expect("get terminal foreground group");
            if group.as_raw() > 0 && group != self.pid() {
                self.job = Some(group);
                return group;
            }
            assert!(
                Instant::now() < deadline,
                "terminal was never handed to a job"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for TerminalShell {
    fn drop(&mut self) {
        for group in [self.job, tcgetpgrp(&self.master).ok()]
            .into_iter()
            .flatten()
        {
            if group.as_raw() > 0 && group != self.pid() {
                let _ = killpg(group, Signal::SIGKILL);
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn explicit_descriptor_redirections_leave_the_editor_usable() {
    let mut shell = TerminalShell::start();
    shell.send("exec 3> redirected 4>&- 5>&- 6>&- 7>&- 8>&- 9>&- 10>&- 11>&-\r");
    shell.expect(PROMPT_READY);

    shell.send("printf '%s:%s\\n' fd live; printf '%s\\n' payload >&3\r");
    shell.expect("fd:live\r\n");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read(shell.home.path().join("redirected")).unwrap(),
        b"payload\n"
    );
}

#[test]
fn editor_handles_split_utf8_arrow_keys_and_bracketed_paste() {
    let mut shell = TerminalShell::start();
    let character = "界".as_bytes();
    shell.send("printf '%s:%s\\n' typed 'a");
    shell.send_bytes(&character[..1]);
    std::thread::sleep(Duration::from_millis(30));
    shell.send_bytes(&character[1..]);
    shell.send("z'\x1b[D\x1b[D!\r");
    shell.expect("typed:a界!z\r\n");
    shell.expect(PROMPT_READY);

    shell.send("\x1b[200~printf '%s:%s\\n' pasted 'α\nβ'\x1b[201~\r");
    shell.expect("pasted:α\r\nβ\r\n");
    shell.expect(PROMPT_READY);
}

#[test]
fn editor_keeps_pasted_lines_editable_and_discards_completion_previews() {
    let mut shell = TerminalShell::start();
    shell.send("\x1b[200~printf '%s' '雪\r\n123456\rx\nabcdef' > edited\x1b[201~");
    // Move to column five on the last line, then up past the short line.
    shell.send("\x1b[H\x1b[C\x1b[C\x1b[C\x1b[C\x1b[C\x1b[A\x1b[A!\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("edited")).unwrap(),
        "雪\n12345!6\nx\nabcdef"
    );

    for name in ["demo_a", "demo_b"] {
        File::create(shell.home.path().join(name)).unwrap();
    }
    shell.send("echo demo_\t\x1b[200~custom > pasted\x1b[201~\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("pasted")).unwrap(),
        "demo_custom\n"
    );
}

#[test]
fn editor_undo_redo_stays_within_the_prompt_and_preserves_cuts() {
    let mut shell = TerminalShell::start();
    // Ctrl-_ undoes the entire bracketed paste, Alt-_ restores it.
    shell.send("echo a\x1b[200~雪👍🏽\x1b[201~\x1f\x1b_ > redone\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("redone")).unwrap(),
        "a雪👍🏽\n"
    );
    // An undo at a fresh prompt cannot bring back a submitted command.
    // Ctrl-W cuts a word, undo restores the line and Ctrl-Y still has the cut.
    shell.send("\x1fecho a 雪\x17\x1f\x19 > undone\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("undone")).unwrap(),
        "a 雪雪\n"
    );
}

#[test]
fn editor_yanks_consecutive_kills_across_prompts_and_preserves_word_order() {
    let mut shell = TerminalShell::start();
    // Alt-Backspace and Ctrl-W cut one path component each.
    shell.send("echo α/雪/👍🏽/\x1b\x7f\x17 > cut\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("cut")).unwrap(),
        "α/\n"
    );

    shell.send("echo \x19 > yanked\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("yanked")).unwrap(),
        "雪/👍🏽/\n"
    );

    // Ctrl-A, Alt-F, Alt-D, Ctrl-E, Ctrl-Y move the first argument to the end.
    shell.send("echo alpha beta\x01\x1bf\x1bd\x05\x19 > moved\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("moved")).unwrap(),
        "beta alpha\n"
    );
}

#[test]
fn foreground_job_reads_input_queued_after_editor_crlf() {
    let mut shell = TerminalShell::start();
    // Submit and queue the job's first input line in the same PTY write.
    shell.send(concat!(
        "sh -c 'IFS= read -r first; printf \"queued:<%s>\\n\" \"$first\"; ",
        "IFS= read -r second; printf \"received:<%s>\\n\" \"$second\"'\r\n",
        "line already queued\n",
    ));
    shell.expect("queued:<line already queued>\r\n");
    shell.foreground_job();
    shell.send("line sent to job\r");
    shell.expect("received:<line sent to job>\r\n");
    shell.expect(PROMPT_READY);
    assert_eq!(tcgetpgrp(&shell.master).unwrap(), shell.pid());
    shell.job = None;
}

#[test]
fn cr_only_frontend_preserves_first_empty_foreground_line() {
    let mut shell = TerminalShell::start_with_env(&[("JSH_TERMINAL_ENTER", "cr")]);
    // The LF after Enter belongs to the program. It is an intentional empty
    // answer, followed by a line the user also queued before handoff.
    shell.send(concat!(
        "sh -c 'IFS= read -r first; printf \"first:<%s>\\n\" \"$first\"; ",
        "IFS= read -r second; printf \"second:<%s>\\n\" \"$second\"'\r",
        "\n界 queued\n",
    ));
    shell.expect("first:<>\r\n");
    shell.expect("second:<界 queued>\r\n");
    shell.expect(PROMPT_READY);
}

#[test]
fn crlf_frontend_waits_for_the_line_feed_before_handoff() {
    let mut shell = TerminalShell::start_with_env(&[("JSH_TERMINAL_ENTER", "crlf")]);
    shell.send("sh -c 'IFS= read -r line; printf \"queued:<%s>\\n\" \"$line\"'\r");
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(tcgetpgrp(&shell.master).unwrap(), shell.pid());
    shell.send("\nactual answer\n");
    shell.expect("queued:<actual answer>\r\n");
    shell.expect(PROMPT_READY);
}

#[test]
fn framed_enter_does_not_consume_queued_foreground_input() {
    let mut shell = TerminalShell::start();
    for enter in ["\x1b[13u", "\x1b[27;1;13~", "\x1bOM"] {
        shell.send(&format!(
            "sh -c 'IFS= read -r line; printf \"queued:<%s>\\n\" \"$line\"'{enter}界 queued\n"
        ));
        shell.expect("queued:<界 queued>\r\n");
        shell.expect(PROMPT_READY);
    }
}

#[test]
fn enhanced_enter_release_does_not_submit_the_editor_buffer() {
    let mut shell = TerminalShell::start();
    shell.send("printf 'key:%s\\n' pre\x1b[13;1:3upost\x1b[13u");
    shell.expect("key:prepost\r\n");
    shell.expect(PROMPT_READY);
}

#[test]
fn ctrl_z_reclaims_terminal_and_fg_restores_the_pipeline_status() {
    let mut shell = TerminalShell::start();
    shell.send("set -o pipefail; sh -c 'exit 7' | { cat >/dev/null; sh -c 'printf \"stage:%s\\n\" ready; read ignored; exit 0' </dev/tty & wait \"$!\"; }\r");
    shell.expect("stage:ready");
    let group = shell.foreground_job();
    shell.send("\x1a");
    shell.expect("Stopped");
    shell.expect(PROMPT_READY);
    assert_eq!(tcgetpgrp(&shell.master).unwrap(), shell.pid());

    shell.send("printf 'stopped:%s:%s\\n' \"$?\" \"${PIPESTATUS[*]}\"; jobs -ps; wait %1; printf 'wait:%s\\n' \"$?\"; wait -n %1; printf 'next:%s\\n' \"$?\"\r");
    let stop = 128 + Signal::SIGTSTP as i32;
    shell.expect(&format!("stopped:{stop}:\r\n"));
    shell.expect(&format!("{group}\r\n"));
    shell.expect(&format!("wait:{stop}"));
    shell.expect("next:127");
    shell.expect(PROMPT_READY);

    shell.send("set +o pipefail; fg; printf 'resumed:%s\\n' \"$?\"\r");
    assert_eq!(shell.foreground_job(), group);
    shell.send("go\r");
    shell.expect("resumed:7");
    shell.expect(PROMPT_READY);
    assert_eq!(tcgetpgrp(&shell.master).unwrap(), shell.pid());
    shell.job = None;
}

#[test]
fn terminal_reader_waits_for_all_pipeline_stages_before_starting() {
    let mut shell = TerminalShell::start();
    // Reuse a slot the shell allocator has confirmed to be available.
    shell.send("exec {probe}>&2; exec {probe}>&-; trap 'exec {probe}>&-; case \"$BASH_COMMAND\" in tr*) sleep 0.2; printf \"setup:%s\\n\" done;; esac' DEBUG; cat | tr a-z A-Z\r");
    shell.expect("setup:done");
    shell.foreground_job();
    shell.send("pipeline-input\r");
    shell.expect("PIPELINE-INPUT");
    shell.send("\x04");
    shell.expect(PROMPT_READY);
    assert_eq!(tcgetpgrp(&shell.master).unwrap(), shell.pid());
    shell.job = None;
}

#[test]
fn background_pipeline_keeps_nested_commands_in_its_job_group() {
    let mut shell = TerminalShell::start();
    shell.send("sh -c 'printf \"%s\\n\" $$ > left; exec sleep 30' | { sh -c 'printf \"%s\\n\" $$ > right; exec sleep 30'; } &\r");
    shell.expect(PROMPT_READY);
    let read_pid = |name: &str| -> Pid {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Ok(text) = std::fs::read_to_string(shell.home.path().join(name)) {
                if let Ok(pid) = text.trim().parse() {
                    return Pid::from_raw(pid);
                }
            }
            assert!(Instant::now() < deadline, "waiting for {name} stage");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let left = getpgid(Some(read_pid("left"))).unwrap();
    let right = getpgid(Some(read_pid("right"))).unwrap();
    shell.job = Some(left);
    assert_ne!(left, shell.pid());
    assert_eq!(left, right);
    shell.send("printf 'leader:%s\\n' \"$!\"; kill %1; wait %1; printf 'killed:%s\\n' \"$?\"\r");
    shell.expect(&format!("leader:{left}"));
    shell.expect(&format!("killed:{}", 128 + Signal::SIGTERM as i32));
    shell.expect(PROMPT_READY);
    shell.job = None;
}

#[test]
fn bg_and_wait_handle_the_complete_pipeline_and_its_last_pid() {
    let mut shell = TerminalShell::start();
    shell.send(
        "sh -c 'kill -STOP $$; exit 6' | sh -c 'printf %s $$ > last-pid; kill -STOP $$; exit 9'\r",
    );
    shell.expect("Stopped");
    shell.expect(PROMPT_READY);
    let last_raw: i32 = std::fs::read_to_string(shell.home.path().join("last-pid"))
        .unwrap()
        .parse()
        .unwrap();
    let group = getpgid(Some(Pid::from_raw(last_raw))).unwrap();
    shell.job = Some(group);
    shell.send("bg; printf 'resumed-pid:%s\\n' \"$!\"; wait -n -p done %1; printf 'finished:%s:%s\\n' \"$?\" \"$done\"; wait \"$done\"; printf 'remembered:%s\\n' \"$?\"\r");
    shell.expect(&format!("resumed-pid:{last_raw}"));
    shell.expect(&format!("finished:9:{last_raw}"));
    shell.expect("remembered:9");
    shell.expect(PROMPT_READY);
    shell.job = None;
}

#[test]
fn wait_rechecks_stopped_jobs_after_external_cont_and_ignores_invalid_pid() {
    let mut shell = TerminalShell::start();
    shell.send("sh -c 'printf \"%s\\n\" $$ > stopped-pid; kill -STOP $$; sleep .1; exit 9'\r");
    shell.expect("Stopped");
    shell.expect(PROMPT_READY);
    let pid = std::fs::read_to_string(shell.home.path().join("stopped-pid")).unwrap();
    shell.job = Some(Pid::from_raw(pid.trim().parse().unwrap()));
    shell.send("wait -n %1 99999999; printf 'next:%s\\n' \"$?\"; kill -CONT %1; wait %1; printf 'exited:%s\\n' \"$?\"\r");
    shell.expect("next:127");
    shell.expect("exited:9");
    shell.expect(PROMPT_READY);
    shell.job = None;
}

#[test]
fn pipeline_wait_reaps_a_stage_that_leaves_the_process_group() {
    let mut shell = TerminalShell::start();
    shell.send("sleep .05 | setsid sh -c 'sleep .1; exit 9'; printf 'stages:%s:%s\\n' \"$?\" \"${PIPESTATUS[*]}\"\r");
    shell.expect("stages:9:0 9");
    shell.expect(PROMPT_READY);
}

#[test]
fn stopped_and_resumed_pipeline_uses_the_shells_terminal_modes() {
    let mut shell = TerminalShell::start();
    shell.send("stty -g > original; : | sh -c 'stty eof ^B </dev/tty; stty -g </dev/tty > changed; printf %s $$ > stopped-pid; kill -STOP $$; stty -g </dev/tty > resumed; stty eof ^B </dev/tty; kill -TERM $$'\r");
    shell.expect("Stopped");
    let stopped = std::fs::read_to_string(shell.home.path().join("stopped-pid")).unwrap();
    shell.job = Some(getpgid(Some(Pid::from_raw(stopped.parse().unwrap()))).unwrap());
    shell.expect(PROMPT_READY);

    shell.send(
        "stty -g > after-stop; stty eof ^E; stty -g > before-resume; fg; stty -g > after-resume\r",
    );
    shell.expect(PROMPT_READY);
    let modes = |name| std::fs::read_to_string(shell.home.path().join(name)).unwrap();
    assert_ne!(modes("changed"), modes("original"));
    assert_eq!(modes("after-stop"), modes("original"));
    assert_ne!(modes("before-resume"), modes("original"));
    assert_eq!(modes("resumed"), modes("before-resume"));
    assert_eq!(modes("after-resume"), modes("before-resume"));
    shell.job = None;
}

#[test]
fn terminal_modes_distinguish_signals_from_numeric_exit_codes() {
    let mut shell = TerminalShell::start();
    shell.send("stty -g > original; sh -c 'stty eof ^B; kill -PIPE $$' | cat; stty -g > after-pipe; sh -c 'stty eof ^B; kill -TERM $$'; stty -g > after-term; sh -c 'stty eof ^B; exit 143'; stty -g > after-exit\r");
    shell.expect(PROMPT_READY);
    let modes = |name| std::fs::read_to_string(shell.home.path().join(name)).unwrap();
    assert_eq!(modes("after-pipe"), modes("original"));
    assert_eq!(modes("after-term"), modes("original"));
    assert_ne!(modes("after-exit"), modes("original"));
}

#[test]
fn lastpipe_restores_terminal_modes_after_an_upstream_signal() {
    let mut shell = TerminalShell::start();
    shell.send("set +m; shopt -s lastpipe; stty -g > original; sh -c 'stty eof ^B; kill -TERM $$' | :; stty -g > after-signal; sh -c 'stty eof ^B; exit 143' | :; stty -g > after-exit\r");
    shell.expect(PROMPT_READY);
    let modes = |name| std::fs::read_to_string(shell.home.path().join(name)).unwrap();
    assert_eq!(modes("after-signal"), modes("original"));
    assert_ne!(modes("after-exit"), modes("original"));
}
