//! Decode terminal input from stdin without keeping private file descriptors
//! open between prompts. Shell redirections may use any of those descriptors.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use nix::libc;
use std::io;
use std::time::{Duration, Instant};

const ESC: u8 = 0x1b;
const PASTE_END: &[u8] = b"\x1b[201~";
const ESCAPE_WAIT: Duration = Duration::from_millis(25);

#[derive(Debug, PartialEq, Eq)]
pub(super) enum InputEvent {
    Key(KeyEvent),
    /// A raw CR (possibly Alt-prefixed) could be the first byte of CRLF.
    CarriageReturn(KeyEvent),
    Paste(Result<String, &'static str>),
}

pub(super) enum InputPoll {
    Event(InputEvent),
    Idle,
    Hangup,
}

#[derive(Default)]
enum EnterFraming {
    #[default]
    Legacy,
    Cr,
    CrLf(Option<KeyEvent>),
}

#[derive(Default)]
pub(super) struct TerminalInput {
    decoder: Decoder,
    escape_deadline: Option<Instant>,
    pushback: Option<u8>,
    enter_framing: EnterFraming,
}

impl TerminalInput {
    pub(super) fn set_enter_framing(&mut self, configured: Option<&str>) {
        self.enter_framing = match configured {
            Some("cr") => EnterFraming::Cr,
            Some("crlf") => EnterFraming::CrLf(None),
            _ => EnterFraming::Legacy,
        };
    }

    fn feed(&mut self, byte: u8) -> Option<InputEvent> {
        if let EnterFraming::CrLf(pending) = &mut self.enter_framing {
            if let Some(key) = pending.take() {
                if byte == b'\n' {
                    return Some(InputEvent::Key(key));
                }
                // An isolated CR violates the framing contract. Discard it
                // and process the next byte normally, without submitting.
            }
        }
        match self.decoder.feed(byte)? {
            InputEvent::CarriageReturn(key) => match &mut self.enter_framing {
                EnterFraming::Legacy => Some(InputEvent::CarriageReturn(key)),
                EnterFraming::Cr => Some(InputEvent::Key(key)),
                EnterFraming::CrLf(pending) => {
                    *pending = Some(key);
                    None
                }
            },
            event => Some(event),
        }
    }

    pub(super) fn poll(&mut self) -> io::Result<InputPoll> {
        // Do not read past a complete key. After Enter, the next input may
        // belong to a foreground command. Bound the work per poll so signals,
        // resize and AI replies can still be checked during a long paste.
        let mut wait_ms = self.escape_deadline.map_or(100, |deadline| {
            let remaining = deadline.saturating_duration_since(Instant::now());
            remaining.as_micros().div_ceil(1000) as i32
        });
        let mut bytes = [0; PASTE_END.len()];
        let mut remaining = 1024;
        while remaining != 0 {
            let limit = self.decoder.read_limit().min(remaining);
            let input = match self.pushback.take() {
                Some(byte) => {
                    bytes[0] = byte;
                    ReadPoll::Bytes(1)
                }
                None => poll_input(wait_ms, &mut bytes[..limit])?,
            };
            wait_ms = 0;
            match input {
                ReadPoll::Bytes(n) => {
                    remaining -= n;
                    let mut event = None;
                    for &byte in &bytes[..n] {
                        debug_assert!(event.is_none(), "read beyond a complete event");
                        event = self.feed(byte);
                    }
                    if self.decoder.ambiguous_escape() {
                        self.escape_deadline = Some(Instant::now() + ESCAPE_WAIT);
                    } else {
                        self.escape_deadline = None;
                    }
                    if let Some(event) = event {
                        return Ok(InputPoll::Event(event));
                    }
                }
                ReadPoll::Hangup => return Ok(InputPoll::Hangup),
                ReadPoll::Idle => {
                    if self
                        .escape_deadline
                        .is_some_and(|time| time <= Instant::now())
                    {
                        self.escape_deadline = None;
                        if let Some(event) = self.decoder.finish_escape() {
                            return Ok(InputPoll::Event(event));
                        }
                    }
                    break;
                }
            }
        }
        Ok(InputPoll::Idle)
    }

    /// Legacy terminals and IMEs can send CRLF for Enter in raw mode. The LF
    /// must not become an empty line for the foreground reader. A non-LF byte
    /// has already been consumed by this compatibility probe, so retain it for
    /// the next prompt. Known Enter framing skips the probe.
    pub(super) fn swallow_enter_tail(&mut self, wait: bool) {
        let mut byte = [0];
        if let Ok(ReadPoll::Bytes(1)) = poll_input(if wait { 20 } else { 0 }, &mut byte) {
            if byte[0] != b'\n' {
                self.pushback = Some(byte[0]);
            }
        }
    }

    pub(super) fn interrupt(&mut self) -> io::Result<()> {
        // In raw mode an external SIGINT does not flush typeahead. If the
        // paste opener was already consumed, a queued CR in the remainder
        // would become Enter at the next prompt. Cancel that pending input
        // only for an interrupted paste, never when handing off a command.
        if self.decoder.paste.is_some() {
            use nix::sys::termios::{tcflush, FlushArg};
            tcflush(io::stdin(), FlushArg::TCIFLUSH)?;
        }
        self.decoder.reset();
        self.escape_deadline = None;
        self.pushback = None;
        if let EnterFraming::CrLf(pending) = &mut self.enter_framing {
            *pending = None;
        }
        Ok(())
    }
}

enum ReadPoll {
    Bytes(usize),
    Idle,
    Hangup,
}

fn poll_input(timeout_ms: i32, bytes: &mut [u8]) -> io::Result<ReadPoll> {
    let mut input = libc::pollfd {
        fd: libc::STDIN_FILENO,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: input is a live pollfd, writable for one descriptor.
    match unsafe { libc::poll(&mut input, 1, timeout_ms) } {
        0 => return Ok(ReadPoll::Idle),
        -1 => return poll_error(),
        _ => {}
    }
    if input.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
        return Ok(ReadPoll::Hangup);
    }
    if input.revents & libc::POLLIN == 0 {
        return Ok(ReadPoll::Idle);
    }
    // SAFETY: bytes is a writable slice, and read cannot exceed its length.
    match unsafe { libc::read(input.fd, bytes.as_mut_ptr().cast(), bytes.len()) } {
        n if n > 0 => Ok(ReadPoll::Bytes(n as usize)),
        0 => Ok(ReadPoll::Hangup),
        _ => poll_error(),
    }
}

fn poll_error() -> io::Result<ReadPoll> {
    let error = io::Error::last_os_error();
    match error.kind() {
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock => Ok(ReadPoll::Idle),
        _ if error.raw_os_error() == Some(libc::EIO) => Ok(ReadPoll::Hangup),
        _ => Err(error),
    }
}

/// Hold a possible end marker separately. A rejected paste still consumes
/// input up to its own terminator, so its CRs cannot become editor keys.
struct Paste {
    bytes: Option<Vec<u8>>,
    limit: usize,
    matched: usize,
}

impl Paste {
    fn new(limit: usize) -> Self {
        Self {
            bytes: Some(Vec::new()),
            limit,
            matched: 0,
        }
    }

    fn feed(&mut self, byte: u8) -> bool {
        if byte == PASTE_END[self.matched] {
            self.matched += 1;
            return self.matched == PASTE_END.len();
        }

        // The marker contains ESC only at byte zero. On mismatch the
        // entire prefix is text, and only another ESC can restart it.
        if let Some(bytes) = &mut self.bytes {
            let extra = self.matched + usize::from(byte != ESC);
            if extra > self.limit - bytes.len() {
                self.bytes = None;
            } else {
                bytes.extend_from_slice(&PASTE_END[..self.matched]);
                if byte != ESC {
                    bytes.push(byte);
                }
            }
        }
        self.matched = usize::from(byte == ESC);
        false
    }

    fn finish(self) -> Result<String, &'static str> {
        let bytes = self.bytes.ok_or("paste exceeds program size limit")?;
        String::from_utf8(bytes).map_err(|_| "invalid UTF-8")
    }
}

#[derive(Default)]
struct Decoder {
    sequence: Vec<u8>,
    paste: Option<Paste>,
}

impl Decoder {
    // Outside a paste even a single byte can submit a command. Inside one,
    // only the end marker can finish an event. Read at most the bytes still
    // needed for its earliest possible completion, even across short reads.
    fn read_limit(&self) -> usize {
        let Some(paste) = &self.paste else {
            return 1;
        };
        PASTE_END.len() - paste.matched
    }

    fn reset(&mut self) {
        self.sequence.clear();
        self.paste = None;
    }

    fn ambiguous_escape(&self) -> bool {
        matches!(self.sequence.as_slice(), [ESC] | [ESC, b'[' | b'O'])
    }

    fn finish_escape(&mut self) -> Option<InputEvent> {
        let key = match self.sequence.as_slice() {
            [ESC] => KeyCode::Esc.into(),
            [ESC, byte @ (b'[' | b'O')] => text_key(char::from(*byte), KeyModifiers::ALT),
            _ => return None,
        };
        self.sequence.clear();
        Some(InputEvent::Key(key))
    }

    fn feed(&mut self, byte: u8) -> Option<InputEvent> {
        if let Some(paste) = &mut self.paste {
            return paste
                .feed(byte)
                .then(|| InputEvent::Paste(self.paste.take().unwrap().finish()));
        }

        if byte == ESC && self.sequence == [ESC] {
            return Some(InputEvent::Key(KeyCode::Esc.into()));
        }
        self.sequence.push(byte);
        let key = match self.sequence.as_slice() {
            [b'\r'] | [ESC, b'\r'] => {
                let modifiers = if self.sequence.len() == 1 {
                    KeyModifiers::NONE
                } else {
                    KeyModifiers::ALT
                };
                self.sequence.clear();
                return Some(InputEvent::CarriageReturn(KeyEvent::new(
                    KeyCode::Enter,
                    modifiers,
                )));
            }
            [ESC] | [ESC, b'[' | b'O'] => return None,
            [ESC, b'[', b'['] => return None,
            [ESC, b'[', b'[', key @ b'A'..=b'E'] => Some(KeyCode::F(*key - b'A' + 1).into()),
            // Old X10 mouse reports include three bytes after CSI M.
            [ESC, b'[', b'M', rest @ ..] if rest.len() < 3 => return None,
            [ESC, b'[', b'M', ..] => None,
            [ESC, b'[' | b'O', ..] if (0x40..=0x7e).contains(&byte) => {
                if self.sequence == b"\x1b[200~" {
                    self.paste = Some(Paste::new(crate::shell::MAX_PROGRAM_BYTES));
                }
                escape_key(&self.sequence[2..])
            }
            [ESC, b'[' | b'O', ..] if (0x20..=0x3f).contains(&byte) => {
                if self.sequence.len() <= 128 {
                    return None;
                }
                None
            }
            [ESC, b'[' | b'O', ..] => {
                self.sequence.clear();
                return self.feed(byte);
            }
            bytes => {
                let (text, modifiers) = match bytes {
                    [ESC, text @ ..] => (text, KeyModifiers::ALT),
                    text => (text, KeyModifiers::NONE),
                };
                match decode_text(text, modifiers) {
                    Text::Incomplete => return None,
                    Text::Key(key) => Some(key),
                    Text::Invalid if text.len() > 1 => {
                        self.sequence.clear();
                        return self.feed(byte);
                    }
                    Text::Invalid => None,
                }
            }
        };
        self.sequence.clear();
        key.map(InputEvent::Key)
    }
}

enum Text {
    Key(KeyEvent),
    Incomplete,
    Invalid,
}

fn decode_text(bytes: &[u8], modifiers: KeyModifiers) -> Text {
    let event = match bytes {
        [b'\t'] => KeyEvent::new(KeyCode::Tab, modifiers),
        [0x7f] => KeyEvent::new(KeyCode::Backspace, modifiers),
        [0] => text_key(' ', modifiers | KeyModifiers::CONTROL),
        [byte @ 1..=26] => text_key(
            char::from(b'a' + *byte - 1),
            modifiers | KeyModifiers::CONTROL,
        ),
        [byte @ 28..=31] => text_key(
            char::from(b'4' + *byte - 28),
            modifiers | KeyModifiers::CONTROL,
        ),
        _ => match std::str::from_utf8(bytes) {
            Ok(text) => text_key(text.chars().next().unwrap(), modifiers),
            Err(error) if error.error_len().is_none() => return Text::Incomplete,
            Err(_) => return Text::Invalid,
        },
    };
    Text::Key(event)
}

fn text_key(ch: char, mut modifiers: KeyModifiers) -> KeyEvent {
    modifiers.set(KeyModifiers::SHIFT, ch.is_uppercase());
    KeyEvent::new(KeyCode::Char(ch), modifiers)
}

fn escape_key(sequence: &[u8]) -> Option<KeyEvent> {
    let (&final_byte, parameters) = sequence.split_last()?;
    let parameters = std::str::from_utf8(parameters).ok()?;
    // Ignore terminal replies, such as SGR mouse reports and device attributes.
    if !parameters
        .bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b';' | b':'))
    {
        return None;
    }
    let mut fields = parameters.split(';');
    let first = fields.next()?;
    let mut key_fields = first.split(':');
    let number = key_fields.next()?.parse::<u32>().ok();
    let mut flags = fields
        .next()
        .unwrap_or(match final_byte {
            b'A'..=b'D' | b'F' | b'H' | b'P'..=b'S' => first,
            _ => "1",
        })
        .split(':');
    let mask = flags.next()?.parse::<u8>().unwrap_or(1).saturating_sub(1);
    // The protocol orders Shift, Alt, Control. Crossterm's first three
    // modifier bits are ordered Shift, Control, Alt.
    let mut modifiers = KeyModifiers::from_bits_truncate(mask & !0b110);
    modifiers.set(KeyModifiers::ALT, mask & 0b010 != 0);
    modifiers.set(KeyModifiers::CONTROL, mask & 0b100 != 0);
    let kind = match flags.next() {
        Some("2") => KeyEventKind::Repeat,
        Some("3") => KeyEventKind::Release,
        _ => KeyEventKind::Press,
    };
    let mut state = KeyEventState::from_bits_truncate((mask & 0xc0) >> 5);
    let code = match final_byte {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'E' => KeyCode::KeypadBegin,
        b'F' => KeyCode::End,
        b'H' => KeyCode::Home,
        b'M' if parameters.is_empty() => KeyCode::Enter,
        b'P' | b'Q' | b'S' => KeyCode::F(final_byte - b'P' + 1),
        b'R' if number.is_none() || number == Some(1) => KeyCode::F(3),
        b'Z' => {
            modifiers.insert(KeyModifiers::SHIFT);
            KeyCode::BackTab
        }
        b'~' => match number? {
            1 | 7 => KeyCode::Home,
            2 => KeyCode::Insert,
            3 => KeyCode::Delete,
            4 | 8 => KeyCode::End,
            5 => KeyCode::PageUp,
            6 => KeyCode::PageDown,
            number @ 11..=15 => KeyCode::F((number - 10) as u8),
            number @ 17..=21 => KeyCode::F((number - 11) as u8),
            number @ 23..=26 => KeyCode::F((number - 12) as u8),
            27 => codepoint_key(fields.next()?.parse().ok()?, modifiers)?,
            number @ 28..=29 => KeyCode::F((number - 15) as u8),
            number @ 31..=34 => KeyCode::F((number - 17) as u8),
            _ => return None,
        },
        b'u' => {
            let number = number?;
            state.set(KeyEventState::KEYPAD, (57399..=57427).contains(&number));
            if modifiers.contains(KeyModifiers::SHIFT) {
                if let Some(shifted) = key_fields
                    .next()
                    .and_then(|field| field.parse().ok())
                    .and_then(char::from_u32)
                {
                    modifiers.remove(KeyModifiers::SHIFT);
                    return Some(KeyEvent::new_with_kind_and_state(
                        KeyCode::Char(shifted),
                        modifiers,
                        kind,
                        state,
                    ));
                }
            }
            codepoint_key(number, modifiers)?
        }
        _ => return None,
    };
    Some(KeyEvent::new_with_kind_and_state(
        code, modifiers, kind, state,
    ))
}

fn codepoint_key(number: u32, modifiers: KeyModifiers) -> Option<KeyCode> {
    Some(match number {
        9 if modifiers.contains(KeyModifiers::SHIFT) => KeyCode::BackTab,
        9 => KeyCode::Tab,
        13 | 57414 => KeyCode::Enter,
        27 => KeyCode::Esc,
        127 => KeyCode::Backspace,
        57348 | 57425 => KeyCode::Insert,
        57349 | 57426 => KeyCode::Delete,
        57350 | 57417 => KeyCode::Left,
        57351 | 57418 => KeyCode::Right,
        57352 | 57419 => KeyCode::Up,
        57353 | 57420 => KeyCode::Down,
        57354 | 57421 => KeyCode::PageUp,
        57355 | 57422 => KeyCode::PageDown,
        57356 | 57423 => KeyCode::Home,
        57357 | 57424 => KeyCode::End,
        57363 => KeyCode::Menu,
        57364..=57398 => KeyCode::F((number - 57363) as u8),
        57399..=57408 => KeyCode::Char(char::from(b'0' + (number - 57399) as u8)),
        57409..=57413 => KeyCode::Char(char::from(b"./*-+"[(number - 57409) as usize])),
        57415 => KeyCode::Char('='),
        57416 => KeyCode::Char(','),
        57427 => KeyCode::KeypadBegin,
        // Kitty reserves this range for non-textual keys, including media keys.
        57344..=57454 => return None,
        _ => KeyCode::Char(char::from_u32(number)?),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(bytes: &[u8]) -> Vec<InputEvent> {
        let mut decoder = Decoder::default();
        bytes
            .iter()
            .filter_map(|byte| decoder.feed(*byte))
            .collect()
    }

    #[test]
    fn raw_input_preserves_control_and_unicode_keys() {
        assert_eq!(
            decode("A\nx\u{1b}é🦀\r".as_bytes()),
            [
                InputEvent::Key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::SHIFT)),
                InputEvent::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL)),
                InputEvent::Key(KeyCode::Char('x').into()),
                InputEvent::Key(KeyEvent::new(KeyCode::Char('é'), KeyModifiers::ALT)),
                InputEvent::Key(KeyCode::Char('🦀').into()),
                InputEvent::CarriageReturn(KeyCode::Enter.into()),
            ]
        );
        assert_eq!(
            decode(b"\xf0\x9fx"),
            [InputEvent::Key(KeyCode::Char('x').into())]
        );
    }

    #[test]
    fn only_raw_carriage_returns_can_have_an_unframed_line_feed() {
        assert_eq!(
            decode(b"\r\x1b\r\x1bOM\x1b[13u\x1b[27;1;13~\x1b[13;1:3u"),
            [
                InputEvent::CarriageReturn(KeyCode::Enter.into()),
                InputEvent::CarriageReturn(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT)),
                InputEvent::Key(KeyCode::Enter.into()),
                InputEvent::Key(KeyCode::Enter.into()),
                InputEvent::Key(KeyCode::Enter.into()),
                InputEvent::Key(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                )),
            ]
        );
    }

    #[test]
    fn crlf_requires_a_pair_and_cancels_a_pending_carriage_return() {
        let mut input = TerminalInput::default();
        input.set_enter_framing(Some("crlf"));
        assert_eq!(input.feed(b'\r'), None);
        assert_eq!(
            input.feed(b'x'),
            Some(InputEvent::Key(KeyCode::Char('x').into()))
        );
        assert_eq!(input.feed(b'\r'), None);
        assert_eq!(
            input.feed(b'\n'),
            Some(InputEvent::Key(KeyCode::Enter.into()))
        );
        assert_eq!(input.feed(b'\r'), None);
        input.interrupt().unwrap();
        assert_eq!(
            input.feed(b'\n'),
            Some(InputEvent::Key(KeyEvent::new(
                KeyCode::Char('j'),
                KeyModifiers::CONTROL,
            )))
        );
    }

    #[test]
    fn escape_sequences_preserve_navigation_and_modifiers() {
        assert_eq!(
            decode(b"\x1b[1;5D\x1b[5C\x1b[1;3C\x1bOP\x1b[Z\x1b[27;3;102~\x1b[99;5:2u"),
            [
                InputEvent::Key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL)),
                InputEvent::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::CONTROL)),
                InputEvent::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::ALT)),
                InputEvent::Key(KeyCode::F(1).into()),
                InputEvent::Key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT)),
                InputEvent::Key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::ALT)),
                InputEvent::Key(KeyEvent::new_with_kind(
                    KeyCode::Char('c'),
                    KeyModifiers::CONTROL,
                    KeyEventKind::Repeat,
                )),
            ]
        );
        let mut decoder = Decoder::default();
        assert_eq!(decoder.feed(ESC), None);
        assert_eq!(
            decoder.finish_escape(),
            Some(InputEvent::Key(KeyCode::Esc.into()))
        );
        assert_eq!(
            decode(b"\x1b\x1b[D"),
            [
                InputEvent::Key(KeyCode::Esc.into()),
                InputEvent::Key(KeyCode::Left.into())
            ]
        );
    }

    #[test]
    fn paste_reads_end_exactly_at_the_marker_even_after_a_short_read() {
        for padding in 0..PASTE_END.len() {
            let text = format!("雪\x1b[201x\x1b[2🦀{}\r\n", "a".repeat(padding));
            let input = format!("\x1b[200~{text}\x1b[201~\rnext\n");
            for max_read in 1..=PASTE_END.len() {
                let mut decoder = Decoder::default();
                let mut rest = input.as_bytes();
                loop {
                    let n = decoder.read_limit().min(max_read);
                    let (chunk, tail) = rest.split_at(n);
                    rest = tail;
                    let mut event = None;
                    for &byte in chunk {
                        assert!(event.is_none());
                        event = decoder.feed(byte);
                    }
                    if let Some(event) = event {
                        assert_eq!(event, InputEvent::Paste(Ok(text.clone())));
                        assert_eq!(rest, b"\rnext\n");
                        assert_eq!(decoder.read_limit(), 1);
                        break;
                    }
                }
            }
        }
    }

    #[test]
    fn paste_limits_exclude_the_marker_and_discard_oversize_input_through_its_end() {
        let content = "雪\x1b[201x\x1b\x1b[\r";
        for limit in 0..=content.len() {
            let mut decoder = Decoder {
                paste: Some(Paste::new(limit)),
                ..Decoder::default()
            };
            for byte in content.bytes() {
                assert_eq!(decoder.feed(byte), None);
            }
            if limit < content.len() {
                assert!(decoder.paste.as_ref().unwrap().bytes.is_none());
                for &byte in b"\recho discarded\r\x1b[20\x1b" {
                    assert_eq!(decoder.feed(byte), None);
                }
            }
            let mut rest = b"\x1b[201~\rnext\n".as_slice();
            let event = loop {
                let (chunk, tail) = rest.split_at(decoder.read_limit());
                rest = tail;
                if let Some(event) = chunk.iter().find_map(|b| decoder.feed(*b)) {
                    break event;
                }
            };
            if limit == content.len() {
                assert_eq!(event, InputEvent::Paste(Ok(content.into())));
            } else {
                assert_eq!(
                    event,
                    InputEvent::Paste(Err("paste exceeds program size limit"))
                );
            }
            assert_eq!(rest, b"\rnext\n");
            assert_eq!(decoder.read_limit(), 1);
        }
    }

    #[test]
    fn malformed_paste_is_not_rewritten_or_partially_inserted() {
        assert_eq!(
            decode(b"\x1b[200~before\xff\rafter\x1b[201~x"),
            [
                InputEvent::Paste(Err("invalid UTF-8")),
                InputEvent::Key(KeyCode::Char('x').into())
            ]
        );
    }

    #[test]
    fn paste_and_ignored_terminal_reports_do_not_generate_keys() {
        assert_eq!(
            decode("\x1b[M !!\x1b[<0;3;3M\x1b[200~é\n\x1b[20X🦀\x1b[201~\r".as_bytes()),
            [
                InputEvent::Paste(Ok("é\n\x1b[20X🦀".to_string())),
                InputEvent::CarriageReturn(KeyCode::Enter.into()),
            ]
        );
        assert_eq!(
            decode(b"\x1b[123\x03"),
            [InputEvent::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL
            ))]
        );
    }
}
