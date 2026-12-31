//! Terminal ownership and process-group tests require a real controlling PTY.
#![cfg(target_os = "linux")]

use nix::pty::{openpty, Winsize};
use nix::sys::signal::{kill, killpg, Signal};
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
        Self::start_with_size(environment, 24, 120)
    }

    fn start_with_size(environment: &[(&str, &str)], rows: u16, cols: u16) -> Self {
        let home = tempfile::tempdir().unwrap();
        let size = Winsize {
            ws_row: rows,
            ws_col: cols,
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
        self.expect_within(text, Duration::from_secs(15));
    }

    fn expect_within(&mut self, text: &str, timeout: Duration) {
        let mut bytes = [0u8; 4096];
        let deadline = Instant::now() + timeout;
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

    fn expect_interrupted_substitution(&mut self) {
        self.expect_within(PROMPT_READY, Duration::from_secs(3));
        assert!(!self.home.path().join("unwanted").exists());
        self.send("printf 'after:%s:%s\\n' \"$?\" \"$v\"\r");
        self.expect("after:130:original\r\n");
        self.expect(PROMPT_READY);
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
fn shift_usage_error_aborts_only_the_current_prompt() {
    let mut shell = TerminalShell::start();
    for command in [
        "shift 1 2",
        "command shift 1 2",
        "builtin shift 1 2",
        "f() { shift 1 2; echo bad >ran; }; f x y",
    ] {
        shell.send(&format!("{command}; echo bad >ran\r"));
        shell.expect("shift: too many arguments");
        shell.expect(PROMPT_READY);
        assert!(!shell.home.path().join("ran").exists(), "{command}");
        shell.send("echo next:$?\r");
        shell.expect("next:1\r\n");
        shell.expect(PROMPT_READY);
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
fn backspace_restores_filtered_tab_candidates_before_acceptance() {
    let mut shell = TerminalShell::start();
    for name in ["demo_az", "demo_bq", "demo_cw"] {
        File::create(shell.home.path().join(name)).unwrap();
    }
    // Narrow to demo_az, erase the filter, then select demo_bq.
    shell.send("echo demo_\tz\x7fq\r > chosen\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("chosen")).unwrap(),
        "demo_bq\n"
    );
}

#[test]
fn history_search_recall_pages_recent_results_and_waits_for_a_second_enter() {
    let mut shell = TerminalShell::start_with_size(&[("JSH_TERMINAL_ENTER", "cr")], 6, 36);
    for text in ["old", "雪", "new", "old"] {
        shell.send(&format!("echo {text}\r"));
        shell.expect(PROMPT_READY);
    }
    shell.send("\x12");
    shell.expect("[1/3]");
    shell.send("\x1b[6~");
    shell.expect("[3/3]");
    shell.send("\r > chosen\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("chosen")).unwrap(),
        "雪\n"
    );
}

#[test]
fn completion_pages_and_search_edits_leave_submission_to_enter() {
    let mut shell = TerminalShell::start_with_size(&[("JSH_TERMINAL_ENTER", "cr")], 10, 80);
    for n in 0..16 {
        File::create(shell.home.path().join(format!("demo_{n:02}"))).unwrap();
    }
    // A ten-row terminal has five candidates per page. End then PageUp
    // previews item 10. Home then PageDown must preview item 05.
    shell.send("echo demo_\t\x1b[F\x1b[5~");
    shell.expect("11/16 matches");
    shell.send("\x1b[H\x1b[6~");
    shell.expect("6/16 matches");
    shell.send("\r> chosen\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("chosen")).unwrap(),
        "demo_05\n"
    );

    shell.send("echo second\r");
    shell.expect(PROMPT_READY);
    shell.send("\x12missing");
    shell.expect("[0/0]");
    shell.send("\x15");
    shell.expect("[1/2]");
    shell.send("echo bogus\x17second\r > recalled\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("recalled")).unwrap(),
        "second\n"
    );
}

#[test]
fn history_search_reconsiders_candidates_after_paste_erase_and_case_change() {
    let mut shell = TerminalShell::start_with_env(&[("JSH_TERMINAL_ENTER", "cr")]);
    for text in ["git ΟΣΑ", "git ΟΣ", "git status"] {
        shell.send(&format!("echo {text}\r"));
        shell.expect(PROMPT_READY);
    }
    shell.send("\x12g\x1b[200~it ΟΣ\x1b[201~");
    shell.expect("[1/1]");
    shell.send("x");
    shell.expect("[0/0]");
    shell.send("\x7f");
    shell.expect("[1/1]");
    // Appending Α changes the query's lowercase final ς into σ. The
    // matching command was absent from the previous candidate set.
    shell.send("Α\r > chosen\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("chosen")).unwrap(),
        "git ΟΣΑ\n"
    );
}

#[test]
fn history_search_corrects_a_pasted_prefix_without_leaving_the_panel() {
    let mut shell = TerminalShell::start_with_size(&[("JSH_TERMINAL_ENTER", "cr")], 8, 26);
    shell.send("echo 雪👍🏽e\u{301}x\r");
    shell.expect(PROMPT_READY);
    shell.send("echo draft\x12\x1b[200~bad👍🏽e\u{301}x\x1b[201~");
    shell.expect("[0/0]");
    // Cross x, the accented e and the emoji in three keystrokes.
    // A cursor key that closes the panel would edit the draft instead.
    shell.send("\x1b[D\x02\x1b[D\x7f\x7f\x7f\x1b[200~雪\x1b[201~");
    shell.expect("雪👍🏽e\u{301}x");
    shell.send("\r > chosen\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("chosen")).unwrap(),
        "雪👍🏽e\u{301}x\n"
    );
}

#[test]
fn prefix_history_pages_recall_matching_commands_and_restore_the_draft_caret() {
    let mut shell = TerminalShell::start_with_env(&[("JSH_TERMINAL_ENTER", "cr")]);
    for text in ["雪_one", "unrelated", "雪_two", "other"] {
        shell.send(&format!("echo {text}\r"));
        shell.expect(PROMPT_READY);
    }
    // PageUp twice skips unrelated commands. PageDown returns the newer
    // match. Appending the redirect also verifies that paging did not submit.
    shell.send("echo 雪_\x1b[5~\x1b[5~\x1b[6~ > chosen\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("chosen")).unwrap(),
        "雪_two\n"
    );

    // The suffix after the caret is neither part of the prefix nor lost.
    shell.send("echo 雪_👍🏽\x02\x1b[5~\x1b[6~draft\x05 > restored\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("restored")).unwrap(),
        "雪_draft👍🏽\n"
    );
}

#[test]
fn readline_history_navigation_and_transpose_keep_unicode_edits_local() {
    let mut shell = TerminalShell::start_with_env(&[("JSH_TERMINAL_ENTER", "cr")]);
    shell.send("echo previous\\ value\r");
    shell.expect(PROMPT_READY);
    // Ctrl-P crosses the multiline draft in one step. Ctrl-N restores
    // the original cursor, Ctrl-F moves by a cluster and Ctrl-T swaps it.
    shell.send("\x1b[200~echo 'first\n雪👍🏽x' > recalled\x1b[201~");
    shell.send("\x01\x10");
    shell.expect("previous\\ value");
    shell.send("\x0e\x06\x14!\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("recalled")).unwrap(),
        "first\n👍🏽雪!x\n"
    );
}

#[test]
fn tab_and_history_expansion_use_the_same_command_after_a_peer_rewrites_history() {
    let mut shell = TerminalShell::start_with_env(&[("JSH_TERMINAL_ENTER", "cr")]);
    shell.send("echo probe_雪\r");
    shell.expect(PROMPT_READY);
    // Simulate another shell pruning the shared history between prompts.
    std::fs::write(shell.home.path().join(".jsh_history"), "echo probe_peer\n").unwrap();
    shell.send("echo probe_\t !$ > chosen\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("chosen")).unwrap(),
        "probe_雪 probe_雪\n"
    );
}

#[test]
fn history_recall_and_expansion_keep_quoted_words_as_one_argument() {
    let mut shell = TerminalShell::start_with_env(&[("JSH_TERMINAL_ENTER", "cr")]);
    shell.send("echo '雪 a' next\\ word\r");
    shell.expect(PROMPT_READY);
    shell.send("printf '<%s>\\n' !^ !$ '!$' \\!^ > expanded\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("expanded")).unwrap(),
        "<雪 a>\n<next word>\n<!$>\n<!^>\n"
    );

    // Alt-. replaces the previous insertion while cycling, without
    // submitting anything until the command is complete.
    shell.send("printf '<%s>\\n' \x1b.\x1b. > cycled\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("cycled")).unwrap(),
        "<next word>\n"
    );
}

#[test]
fn editor_scrolls_a_long_unicode_draft_without_losing_the_tail() {
    let mut shell = TerminalShell::start_with_size(&[], 8, 40);
    let unit = "a雪👍🏽e\u{301}ﾊﾟ";
    let suffix = "' > scrolled";
    shell.send(&format!(
        "\x1b[200~printf '%s' '{}{suffix}\x1b[201~",
        unit.repeat(80)
    ));
    shell.expect("scrolled");
    // At Home the tail would push the caret offscreen. End reveals it again.
    shell.send("\x01");
    shell.expect("…");
    shell.send("\x05");
    shell.expect("scrolled");
    // Each unit occupies five editing positions, even at a soft wrap.
    shell.send(&"\x02".repeat(suffix.len() + 5));
    shell.send("X\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("scrolled")).unwrap(),
        format!("{}X{unit}", unit.repeat(79))
    );
}

#[test]
fn narrow_resize_and_interrupt_leave_no_completion_in_the_next_draft() {
    let mut shell = TerminalShell::start_with_size(&[], 8, 40);
    for name in ["demo_中文", "demo_雪山", "demo_👍🏽"] {
        File::create(shell.home.path().join(name)).unwrap();
    }
    // A keyboard interrupt must erase the visible completion rows before
    // the next prompt can overwrite just the beginning of each one.
    shell.send("echo demo_\t");
    shell.expect("▸");
    shell.send("\x03");
    shell.expect("\x1b[J^C\r\n");
    shell.expect(PROMPT_READY);

    let prefix = "echo demo_";
    shell.send(&format!(
        "\x1b[200~{prefix} > unwanted # {}TAIL\x1b[201~",
        "雪👍🏽".repeat(120)
    ));
    shell.expect("TAIL");
    shell.send("\x01");
    shell.expect("…");
    shell.send(&"\x1b[C".repeat(prefix.len()));
    shell.send("\t");
    shell.expect("▸");

    // SIGWINCH while a menu is open leaves room for just one candidate.
    let size = Winsize {
        ws_row: 3,
        ws_col: 5,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: the live PTY master accepts a pointer to a winsize.
    assert_eq!(
        unsafe { nix::libc::ioctl(shell.master.as_raw_fd(), nix::libc::TIOCSWINSZ, &size) },
        0
    );
    shell.expect("▸");
    kill(shell.pid(), Signal::SIGINT).unwrap();
    shell.expect("\x1b[J^C\r\n");
    shell.expect(PROMPT_READY);
    shell.send("echo fresh > chosen\r");
    shell.expect(PROMPT_READY);
    assert!(!shell.home.path().join("unwanted").exists());
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("chosen")).unwrap(),
        "fresh\n"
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
fn editor_word_edits_transform_case_and_swap_without_submitting() {
    let mut shell = TerminalShell::start_with_env(&[("JSH_TERMINAL_ENTER", "cr")]);
    // Move past echo, change the three following words, then swap two.
    shell.send("echo straße éCOLE MiX\x01\x1bf\x1bu\x1bc\x1bl\x1bt > words\r");
    shell.expect(PROMPT_READY);
    shell.send("echo first second\x1bt\x1f >> words\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("words")).unwrap(),
        "STRASSE mix École\nfirst second\n"
    );
}

#[test]
fn editor_yank_pop_rotates_across_prompts_and_stops_after_paste() {
    let mut shell = TerminalShell::start();
    // Two consecutive cuts make one entry, then a second prompt adds another.
    shell.send("雪/👍🏽/\x1b\x7f\x17:\r");
    shell.expect(PROMPT_READY);
    shell.send("new\x15:\r");
    shell.expect(PROMPT_READY);
    shell.send("echo \x19\x1by > cycled\r");
    shell.expect(PROMPT_READY);
    // Ctrl-Y remembers the selected entry. An intervening paste ends cycling.
    shell.send("echo \x19\x1by\x1b[200~!\x1b[201~\x1by >> cycled\r");
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("cycled")).unwrap(),
        "雪/👍🏽/\nnew!\n"
    );
}

#[test]
fn a_malformed_paste_keeps_the_draft_and_cannot_submit_a_command() {
    let mut shell = TerminalShell::start_with_env(&[("JSH_TERMINAL_ENTER", "cr")]);
    shell.send("echo 雪");
    shell.send_bytes(b"\x1b[200~\xff\recho rejected > unwanted\r\x1b[201~");
    shell.expect("Paste rejected: invalid UTF-8");
    shell.send(" tail > retained\r");
    shell.expect(PROMPT_READY);
    assert!(!shell.home.path().join("unwanted").exists());
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("retained")).unwrap(),
        "雪 tail\n"
    );
}

#[test]
fn pasted_commands_leave_queued_foreground_input_on_the_terminal() {
    let mut shell = TerminalShell::start_with_env(&[("JSH_TERMINAL_ENTER", "cr")]);
    // Exercise every possible alignment of the six-byte paste terminator.
    for padding in 0..6 {
        shell.send(&format!(
            "\x1b[200~sh -c 'IFS= read -r line; printf \"received:<%s>\\n\" \"$line\"'{}\x1b[201~\r界-{padding}\n",
            " ".repeat(padding)
        ));
        shell.expect(&format!("received:<界-{padding}>\r\n"));
        shell.expect(PROMPT_READY);
    }
}

#[test]
fn interrupting_a_partial_paste_never_submits_its_queued_remainder() {
    use nix::sys::wait::{waitpid, WaitPidFlag, WaitStatus};

    let mut shell = TerminalShell::start_with_env(&[("JSH_TERMINAL_ENTER", "cr")]);
    // Let the editor consume the paste opener and more than a poll's
    // worth of text. Then queue the rest while it cannot read from stdin.
    shell.send(&format!("\x1b[200~{}\x1b[20", "雪👍🏽".repeat(180)));
    std::thread::sleep(Duration::from_millis(50));
    let pid = shell.pid();
    kill(pid, Signal::SIGSTOP).unwrap();
    assert_eq!(
        waitpid(pid, Some(WaitPidFlag::WUNTRACED)).unwrap(),
        WaitStatus::Stopped(pid, Signal::SIGSTOP)
    );
    shell.send("echo discarded > stale\r\x1b[201~");
    kill(pid, Signal::SIGINT).unwrap();
    kill(pid, Signal::SIGCONT).unwrap();
    shell.expect("^C");
    shell.expect(PROMPT_READY);
    shell.send("echo recovered > fresh\r");
    shell.expect(PROMPT_READY);
    assert!(!shell.home.path().join("stale").exists());
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("fresh")).unwrap(),
        "recovered\n"
    );
}

fn fifo_writer(path: &std::path::Path) -> std::os::fd::OwnedFd {
    use nix::fcntl::{open, OFlag};
    use nix::sys::stat::Mode;

    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match open(path, OFlag::O_WRONLY | OFlag::O_NONBLOCK, Mode::empty()) {
            Ok(writer) => return writer,
            Err(nix::errno::Errno::ENXIO) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(err) => panic!("waiting for the shell to open the FIFO: {err}"),
        }
    }
}

fn interrupt_fifo_substitution(hold_writer: bool) {
    use nix::sys::stat::Mode;

    let mut shell = TerminalShell::start();
    let fifo = shell.home.path().join("fifo");
    nix::unistd::mkfifo(&fifo, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
    let output = shell.home.path().join("output");
    std::fs::write(&output, "preserved").unwrap();
    let capture = if hold_writer {
        r#"printf '%s' "$(<fifo)" > output"#
    } else {
        "v=$(<fifo)"
    };
    shell.send(&format!(
        "v=original; printf 'begin:%s\\n' fifo; {capture}; echo ran > unwanted\r"
    ));
    shell.expect("begin:fifo\r\n");
    // Without a writer open(2) blocks. Keep a writer open without sending
    // any bytes to exercise read(2) independently, with no EOF to wake it.
    let _writer = hold_writer.then(|| fifo_writer(&fifo));
    std::thread::sleep(Duration::from_millis(50));
    shell.send("\x03");
    shell.expect_interrupted_substitution();
    assert_eq!(std::fs::read_to_string(output).unwrap(), "preserved");
}

#[test]
fn ctrl_c_interrupts_a_file_substitution_blocked_opening_a_fifo() {
    interrupt_fifo_substitution(false);
}

#[test]
fn ctrl_c_interrupts_a_file_substitution_blocked_reading_a_fifo() {
    interrupt_fifo_substitution(true);
}

#[test]
fn a_trapped_interrupt_fails_the_fifo_open_but_keeps_an_open_read_alive() {
    use nix::sys::stat::Mode;

    let mut shell = TerminalShell::start();
    let fifo = shell.home.path().join("fifo");
    nix::unistd::mkfifo(&fifo, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
    shell.send("trap 'echo caught >> events' INT; printf 'begin:%s\\n' open; v=$(<fifo); printf 'open:%s:%s\\n' \"$?\" \"$v\"\r");
    shell.expect("begin:open\r\n");
    std::thread::sleep(Duration::from_millis(50));
    shell.send("\x03");
    shell.expect_within("open:1:\r\n", Duration::from_secs(3));
    shell.expect(PROMPT_READY);

    shell.send("v=$(<fifo); printf 'read:%s:%s\\n' \"$?\" \"$v\"\r");
    let writer = fifo_writer(&fifo);
    std::thread::sleep(Duration::from_millis(50));
    shell.send("\x03");
    std::thread::sleep(Duration::from_millis(30));
    nix::unistd::write(&writer, b"payload\n").unwrap();
    drop(writer);
    shell.expect_within("read:0:payload\r\n", Duration::from_secs(3));
    shell.expect(PROMPT_READY);
    assert_eq!(
        std::fs::read_to_string(shell.home.path().join("events")).unwrap(),
        "caught\ncaught\n"
    );
}

#[test]
fn sigint_to_just_the_shell_cancels_an_ordinary_command_substitution() {
    let mut shell = TerminalShell::start();
    shell.send("v=original; v=$(sh -c 'printf \"sub:%s\\n\" ready >&2; exec sleep 10'); echo ran > unwanted\r");
    // Only the shell gets SIGINT. It must leave the capture read and
    // forward cancellation, well before sleep would normally finish.
    shell.expect("sub:ready\r\n");
    kill(shell.pid(), Signal::SIGINT).unwrap();
    shell.expect_interrupted_substitution();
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

#[test]
fn foreground_ctrl_c_cancels_the_list_including_recovery_commands() {
    let mut shell = TerminalShell::start();
    for command in [
        "sleep 10",
        "sleep 10 | cat",
        "cat <(yes) >/dev/null",
        "eval 'sleep 10; echo nested > unwanted'",
        "f() { sleep 10; echo nested > unwanted; }; f",
    ] {
        shell.send(&format!(
            "\x1b[200~printf 'begin:%s\\n' job; {command} || echo recovered > unwanted; echo tail > unwanted\x1b[201~\r"
        ));
        shell.expect("begin:job\r\n");
        shell.foreground_job();
        shell.send("\x03");
        shell.expect_within(PROMPT_READY, Duration::from_secs(3));
        assert_eq!(tcgetpgrp(&shell.master).unwrap(), shell.pid());
        shell.job = None;
        assert!(!shell.home.path().join("unwanted").exists(), "{command}");
        shell.send("printf 'interrupted:%s\\n' \"$?\"\r");
        shell.expect("interrupted:130\r\n");
        shell.expect(PROMPT_READY);
    }
}

#[test]
fn negated_sigint_only_guards_the_current_pipeline_err_trap() {
    let mut shell = TerminalShell::start();
    shell.send("trap 'echo \"$?\" >> errors' ERR; ! sh -c 'kill -INT $$'\r");
    shell.expect(PROMPT_READY);
    assert!(!shell.home.path().join("errors").exists());
    shell.send("! { sh -c 'kill -INT $$'; }\r");
    shell.expect(PROMPT_READY);
    let errors = std::fs::read_to_string(shell.home.path().join("errors")).unwrap();
    assert_eq!(errors, "130\n");
}

#[test]
fn real_sigint_is_distinct_from_exit_130_and_respects_traps() {
    let mut shell = TerminalShell::start();
    shell.send("trap 'echo \"$?\" >> errors' ERR; sh -c 'kill -INT $$'; echo ran > unwanted\r");
    shell.expect(PROMPT_READY);
    assert!(!shell.home.path().join("unwanted").exists());
    shell.send("sh -c 'kill -INT $$' | cat; echo ran > unwanted\r");
    shell.expect(PROMPT_READY);
    assert!(!shell.home.path().join("unwanted").exists());
    shell.send("sh -c 'exit 130' || echo numeric > recovered\r");
    shell.expect(PROMPT_READY);
    shell.send(
        "trap 'echo caught > caught' INT; sh -c 'kill -INT $$' || echo trapped >> recovered\r",
    );
    shell.expect(PROMPT_READY);
    assert!(!shell.home.path().join("caught").exists());
    let read = |name| std::fs::read_to_string(shell.home.path().join(name)).unwrap();
    assert_eq!(read("errors"), "130\n");
    assert_eq!(read("recovered"), "numeric\ntrapped\n");
}

#[test]
fn substitution_waits_preserve_user_signal_dispositions() {
    let mut shell = TerminalShell::start();
    shell.send(
        "trap 'echo caught > caught' INT; v=$(printf ok); kill -s INT $$; echo \"$v\" > result\r",
    );
    shell.expect(PROMPT_READY);
    shell.send("trap '' INT; x=$(<result); kill -s INT $$; echo \"$x\" >> result\r");
    shell.expect(PROMPT_READY);
    let read = |name| std::fs::read_to_string(shell.home.path().join(name)).unwrap();
    assert_eq!(read("caught"), "caught\n");
    assert_eq!(read("result"), "ok\nok\n");
}
