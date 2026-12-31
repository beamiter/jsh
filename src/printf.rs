//! Streaming shell printf formatting. Only validated numeric conversions reach
//! libc's printf family; shell text is always written as data, never as a C
//! printf format. (`%(fmt)T` hands `fmt` to strftime, which has no varargs and
//! so cannot read or write memory it was not given.)
use std::borrow::Cow;
use std::ffi::{c_char, c_int, CString};
use std::io::{self, Write};
use std::mem::MaybeUninit;

const MAX_FIELD: usize = 1_048_576;

#[derive(Debug)]
pub(crate) enum Error {
    Format(String),
    /// A bad or missing conversion still assigns the formatted prefix to -v.
    Conversion(String),
    Io(io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Format(message) | Self::Conversion(message) => f.write_str(message),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Default)]
struct Spec<'a> {
    flags: String,
    width: usize,
    precision: Option<usize>,
    /// The strftime format of a `%(fmt)T` conversion.
    time_format: Option<&'a [u8]>,
}

pub(crate) type StoreCount<'a> = &'a mut dyn FnMut(&str, usize) -> Result<(), String>;

/// What a printf call needs from the shell beyond its arguments.
pub(crate) struct Context<'a> {
    pub(crate) raw: &'a crate::expand::ByteArgs,
    /// Bash %n writes to a shell variable. Never pass a user-provided
    /// pointer or the %n conversion to libc.
    pub(crate) store_count: Option<StoreCount<'a>>,
    /// Seconds since the epoch when the shell started: `%(fmt)T` with `-2`.
    pub(crate) shell_start: i64,
    /// A standalone command can consult the process locale on demand.
    /// Other calls may have unexported or temporary locale variables.
    pub(crate) byte_locale: Option<bool>,
    pub(crate) bash52: Option<bool>,
}

impl Context<'_> {
    // Most standalone calls only need plain strings. Resolve process
    // settings at most once, and only for fields that depend on them.
    fn byte_locale(&mut self) -> bool {
        *self
            .byte_locale
            .get_or_insert_with(|| byte_locale(|k| std::env::var(k).ok()))
    }

    fn bash52(&mut self) -> bool {
        *self.bash52.get_or_insert_with(|| {
            std::env::var_os("JSH_PRINTF_COMPAT").is_some_and(|v| v == "5.2")
        })
    }
}

fn argument<'a>(args: &'a [String], index: &mut usize) -> &'a str {
    let value = args.get(*index).map(String::as_str).unwrap_or("");
    *index += 1;
    value
}

/// Only ASCII bytes have syntax in a format or escape. Keep all other
/// bytes intact, including incomplete UTF-8 and strftime literals.
struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn peek(&self) -> Option<char> {
        self.0.first().copied().map(char::from)
    }

    fn next(&mut self) -> Option<char> {
        let (first, tail) = self.0.split_first()?;
        self.0 = tail;
        Some(char::from(*first))
    }

    fn literal(&mut self) -> &'a [u8] {
        // Tiny prefixes and suffixes are common around a single field.
        // Keep them local instead of dispatching the vector search.
        let n = if self.0.len() < 16 {
            self.0.iter().position(|b| matches!(b, b'%' | b'\\'))
        } else {
            memchr::memchr2(b'%', b'\\', self.0)
        }
        .unwrap_or(self.0.len());
        let (bytes, tail) = self.0.split_at(n);
        self.0 = tail;
        bytes
    }
}

fn field(chars: &mut Cursor<'_>) -> Result<usize, Error> {
    let mut value = 0usize;
    while let Some(digit) = chars.peek().and_then(|c| c.to_digit(10)) {
        chars.next();
        value = value
            .checked_mul(10)
            .and_then(|value| value.checked_add(digit as usize))
            .filter(|value| *value <= MAX_FIELD)
            .ok_or_else(|| Error::Format("field width or precision exceeds 1048576".into()))?;
    }
    Ok(value)
}

fn length_modifier(ch: char) -> bool {
    matches!(ch, 'h' | 'l' | 'L' | 'j' | 'z' | 't')
}

/// A possible count conversion requires normal shell dispatch. Conservative
/// for %%n or escaped formats, but a plain newline escape stays lightweight.
pub(crate) fn may_store_count(format: &str) -> bool {
    format.match_indices('n').any(|(i, _)| {
        format[..i]
            .trim_end_matches(|ch: char| {
                ch.is_ascii_digit() || length_modifier(ch) || "-+ #.*'".contains(ch)
            })
            .ends_with('%')
    })
}

fn star(
    args: &[String],
    context: &mut Context<'_>,
    index: &mut usize,
    invalid: &mut impl FnMut(&str),
) -> Result<i64, Error> {
    let remaining = args.len().saturating_sub(*index);
    let value = argument(args, index);
    match parse_number(
        value,
        context.raw.bytes(remaining, value),
        'd',
        context,
        remaining == 0,
    ) {
        (Numeric::Signed(n), status) if n.unsigned_abs() <= MAX_FIELD as u64 => {
            if matches!(status, NumberStatus::Invalid) {
                // Bash reports the error but uses the numeric prefix and
                // continues formatting, including subsequent arguments.
                invalid(value);
            }
            Ok(n)
        }
        _ => Err(Error::Format(format!(
            "invalid field width or precision: {value:?}"
        ))),
    }
}

fn parse_spec<'a>(
    chars: &mut Cursor<'a>,
    args: &[String],
    context: &mut Context<'_>,
    index: &mut usize,
    mut invalid: impl FnMut(&str),
) -> Result<(Spec<'a>, char), Error> {
    let mut spec = Spec::default();
    while let Some(flag @ ('-' | '+' | ' ' | '#' | '0' | '\'')) = chars.peek() {
        chars.next();
        if !spec.flags.contains(flag) {
            spec.flags.push(flag);
        }
    }
    if chars.peek() == Some('*') {
        chars.next();
        let width = star(args, context, index, &mut invalid)?;
        if width < 0 && !spec.flags.contains('-') {
            spec.flags.push('-');
        }
        spec.width = width.unsigned_abs() as usize;
    } else {
        spec.width = field(chars)?;
    }
    let mut dynamic_precision = false;
    let mut bare_dot = false;
    if chars.peek() == Some('.') {
        chars.next();
        spec.precision = if chars.peek() == Some('*') {
            chars.next();
            dynamic_precision = true;
            let precision = star(args, context, index, &mut invalid)?;
            (precision >= 0).then_some(precision as usize)
        } else {
            bare_dot = !chars.peek().is_some_and(|ch| ch.is_ascii_digit());
            Some(field(chars)?)
        };
    }
    // Never forward length modifiers to snprintf: numeric() selects the
    // ABI for its own arguments. Bash 5.3 uses lowercase l to switch
    // strings and characters to wide fields in multibyte locales.
    let mut long = false;
    while chars.peek().is_some_and(length_modifier) {
        long |= chars.next() == Some('l');
    }
    if chars.peek() == Some('(') {
        // Parentheses inside a timestamp are literal pairs, for example
        // %(%Y-%m-%d (%Z))T. Scan once, without recursion or copying the
        // format. An unmatched opening parenthesis still fails the command.
        chars.next();
        let body = chars.0;
        let mut depth = 0;
        let len = loop {
            let n = body.len() - chars.0.len();
            if n > MAX_FIELD {
                return Err(Error::Format("time format exceeds 1048576 bytes".into()));
            }
            match chars.next() {
                Some('(') => depth += 1,
                Some(')') if depth == 0 => break n,
                Some(')') => depth -= 1,
                Some(_) => {}
                None => return Err(Error::Format("missing `)' in time format".into())),
            }
        };
        if chars.next() != Some('T') {
            return Err(Error::Format(
                "`(' must introduce a %(...)T conversion".into(),
            ));
        }
        spec.time_format = Some(&body[..len]);
        return Ok((spec, 'T'));
    }
    let rest = chars.0;
    let conversion = chars
        .next()
        .ok_or_else(|| Error::Conversion("incomplete format conversion".into()))?;
    if conversion == 'Q' {
        // A bare dot behaves like %.q in both versions. Bash 5.2
        // consumes a star argument but ignores its precision for %Q.
        if bare_dot {
            return Ok((spec, 'q'));
        }
        if dynamic_precision && context.bash52() {
            spec.precision = None;
        }
        return Ok((spec, conversion));
    }
    if long && matches!(conversion, 's' | 'c') && !context.bash52() && !context.byte_locale() {
        return Ok((spec, conversion.to_ascii_uppercase()));
    }
    if matches!(conversion, 'S' | 'C') && !context.bash52() {
        return Ok((spec, conversion));
    }
    if !matches!(
        conversion,
        's' | 'b'
            | 'n'
            | 'c'
            | 'q'
            | 'd'
            | 'i'
            | 'u'
            | 'o'
            | 'x'
            | 'X'
            | 'a'
            | 'A'
            | 'f'
            | 'F'
            | 'e'
            | 'E'
            | 'g'
            | 'G'
    ) {
        let conversion = rest
            .utf8_chunks()
            .next()
            .and_then(|chunk| chunk.valid().chars().next())
            .unwrap_or(char::REPLACEMENT_CHARACTER);
        return Err(Error::Conversion(format!(
            "invalid format conversion: %{conversion}"
        )));
    }
    Ok((spec, conversion))
}

fn padding(output: &mut impl Write, mut count: usize) -> io::Result<()> {
    const SPACES: [u8; 256] = [b' '; 256];
    while count != 0 {
        let chunk = count.min(SPACES.len());
        output.write_all(&SPACES[..chunk])?;
        count -= chunk;
    }
    Ok(())
}

fn text(output: &mut impl Write, bytes: &[u8], spec: &Spec<'_>) -> io::Result<()> {
    let bytes = &bytes[..spec.precision.unwrap_or(bytes.len()).min(bytes.len())];
    padded_text(output, bytes, bytes.len(), spec)
}

fn padded_text(
    output: &mut impl Write,
    bytes: &[u8],
    count: usize,
    spec: &Spec<'_>,
) -> io::Result<()> {
    let pad = spec.width.saturating_sub(count);
    if !spec.flags.contains('-') {
        padding(output, pad)?;
    }
    output.write_all(bytes)?;
    if spec.flags.contains('-') {
        padding(output, pad)?;
    }
    Ok(())
}

/// Select the prefix and its character count without building a wide
/// string. CountingWriter still counts output bytes for a later %n.
fn wide_prefix(bytes: &[u8], limit: usize) -> (&[u8], usize) {
    if let Ok(s) = std::str::from_utf8(bytes) {
        let mut chars = s.chars();
        let count = chars.by_ref().take(limit).count();
        (&bytes[..bytes.len() - chars.as_str().len()], count)
    } else {
        // Bash counts malformed strings by byte. Only an ASCII prefix
        // can be rendered, but width still accounts for the selected span.
        let n = limit.min(bytes.len());
        let prefix = &bytes[..n];
        (if prefix.is_ascii() { prefix } else { &[] }, n)
    }
}

fn wide_text(
    output: &mut impl Write,
    bytes: &[u8],
    spec: &Spec<'_>,
    conversion: char,
    single_byte: bool,
) -> Result<(), Error> {
    let limit = spec.precision.unwrap_or(usize::MAX);
    let (bytes, count) = if single_byte {
        // In the C locale %lc and %ls keep the ordinary byte path.
        // Uppercase %C and %S are distinct conversions. Do not pass
        // a byte string to libc as a pointer to wide characters.
        match conversion {
            'S' if limit == 0 => (&[][..], 0),
            'C' if bytes.first().is_none_or(u8::is_ascii) => (bytes.get(..1).unwrap_or(b"\0"), 1),
            _ => {
                return Err(Error::Conversion(
                    "invalid wide character in byte locale".into(),
                ))
            }
        }
    } else if limit == 0 {
        (&[][..], 0)
    } else if conversion == 'C' {
        let first = if bytes.is_empty() {
            &b"\0"[..]
        } else {
            // Invalid bytes following the first character are irrelevant.
            let mut parts = bytes[..bytes.len().min(4)].utf8_chunks();
            let valid = parts.next().unwrap().valid();
            &bytes[..valid.chars().next().map_or(0, char::len_utf8)]
        };
        (first, 1)
    } else {
        wide_prefix(bytes, limit)
    };
    Ok(padded_text(output, bytes, count, spec)?)
}

// Rust has no portable equivalent of C long double. Only the C helpers
// interpret these bytes. The representation can contain uninitialized
// padding, and its size is checked at compile time in printf_float.c.
#[repr(transparent)]
struct LongDouble([MaybeUninit<u8>; 16]);

unsafe extern "C" {
    fn jsh_printf_strtold(result: *mut LongDouble, text: *const c_char, end: *mut *mut c_char);
    fn jsh_printf_from_code(result: *mut LongDouble, code: u32);
    fn jsh_printf_format_float(
        dst: *mut c_char,
        size: usize,
        format: *const c_char,
        value: *const LongDouble,
    ) -> c_int;
}

enum Numeric {
    Signed(i64),
    Unsigned(u64),
    Float(LongDouble),
}

enum NumberStatus {
    Valid,
    Invalid,
    OutOfRange,
}

fn binary_operand(value: &str) -> Option<String> {
    let text = value.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b');
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let bits = unsigned
        .strip_prefix("0b")
        .or_else(|| unsigned.strip_prefix("0B"))?;
    // A bare prefix, a second sign or extra whitespace is invalid.
    if !bits.starts_with(['0', '1']) {
        return None;
    }
    let sign = &text[..text.len() - unsigned.len()];
    Some(format!("{sign}{bits}"))
}

pub(crate) fn byte_locale<T: AsRef<str>>(mut lookup: impl FnMut(&str) -> Option<T>) -> bool {
    let value = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .find_map(|name| lookup(name).filter(|s| !s.as_ref().is_empty()));
    matches!(
        value.as_ref().map(AsRef::as_ref),
        None | Some("C" | "POSIX")
    )
}

fn parse_number(
    value: &str,
    bytes: &[u8],
    conversion: char,
    context: &mut Context<'_>,
    missing: bool,
) -> (Numeric, NumberStatus) {
    let float = matches!(conversion, 'a' | 'A' | 'f' | 'F' | 'e' | 'E' | 'g' | 'G');
    let signed = matches!(conversion, 'd' | 'i' | 'T');
    let from_code = |n: u32| {
        if float {
            let mut result = LongDouble([MaybeUninit::uninit(); 16]);
            // SAFETY: the helper copies a long double into the writable slot.
            unsafe { jsh_printf_from_code(&mut result, n) };
            Numeric::Float(result)
        } else if signed {
            Numeric::Signed(n as i64)
        } else {
            Numeric::Unsigned(n as u64)
        }
    };
    if value.is_empty() {
        // Missing operands default to zero. Bash 5.3 diagnoses a
        // supplied empty string, including an empty * field.
        let status = if missing || context.bash52() {
            NumberStatus::Valid
        } else {
            NumberStatus::Invalid
        };
        return (from_code(0), status);
    }
    if matches!(bytes.first(), Some(b'\'' | b'"')) {
        // A quoted operand is the first character or, for an incomplete
        // sequence, its first unsigned byte. Adjacent expansions may join
        // into a valid character. Inspect at most one UTF-8 scalar.
        let rest = &bytes[1..bytes.len().min(5)];
        let code = match rest.first() {
            None => 0,
            Some(&first) if first.is_ascii() || context.byte_locale() => u32::from(first),
            Some(&first) => rest
                .utf8_chunks()
                .next()
                .and_then(|chunk| chunk.valid().chars().next())
                .map_or(u32::from(first), u32::from),
        };
        return (from_code(code), NumberStatus::Valid);
    }
    // C23 strto* accepts 0b with base zero. Rust's libc bindings can
    // still call the older ABI. Pass signed binary digits with base 2 so
    // partial conversions and overflow retain the same diagnostics.
    let binary = if float { None } else { binary_operand(value) };
    let (value, base) = match binary {
        Some(digits) => (CString::new(digits), 2),
        None => (CString::new(value), 0),
    };
    let Ok(value) = value else {
        return (from_code(0), NumberStatus::Invalid);
    };
    let start = value.as_ptr();
    let mut end = std::ptr::null_mut();
    nix::errno::Errno::clear();
    // SAFETY: CString supplies a NUL-terminated input. libc sets end to a
    // pointer into that same allocation (possibly its terminating NUL).
    // These parsers accept data, not format strings, and report range errors.
    let result = unsafe {
        if float {
            let mut result = LongDouble([MaybeUninit::uninit(); 16]);
            jsh_printf_strtold(&mut result, start, &mut end);
            Numeric::Float(result)
        } else if signed {
            Numeric::Signed(nix::libc::strtoll(start, &mut end, base))
        } else {
            Numeric::Unsigned(nix::libc::strtoull(start, &mut end, base))
        }
    };
    let range_error = nix::errno::Errno::last() == nix::errno::Errno::ERANGE;
    // SAFETY: end is within the live CString above, as required by strto*.
    let complete = end != start.cast_mut() && unsafe { *end == 0 };
    let status = if !complete {
        NumberStatus::Invalid
    } else if range_error {
        NumberStatus::OutOfRange
    } else {
        NumberStatus::Valid
    };
    (result, status)
}

fn numeric(
    output: &mut impl Write,
    spec: &Spec<'_>,
    conversion: char,
    value: Numeric,
) -> Result<(), Error> {
    let mut format = format!("%{}", spec.flags);
    if spec.width != 0 {
        format.push_str(&spec.width.to_string());
    }
    if let Some(precision) = spec.precision {
        format.push_str(&format!(".{precision}"));
    }
    format.push_str(if matches!(value, Numeric::Float(_)) {
        "L"
    } else {
        "ll"
    });
    format.push(conversion);
    let format = CString::new(format).expect("validated printf format is ASCII");
    // SAFETY: format is constructed only from validated flags, bounded decimal
    // fields and the conversion whitelist. Integer conversions carry `ll` and
    // receive the matching C long long type. Float conversions carry L and
    // receive a long double previously stored by one of the C helpers.
    // No user-controlled string or `%n` can become a conversion here.
    let render = |buffer: *mut nix::libc::c_char, size: usize| unsafe {
        match value {
            Numeric::Signed(n) => {
                nix::libc::snprintf(buffer, size, format.as_ptr(), n as nix::libc::c_longlong)
            }
            Numeric::Unsigned(n) => {
                nix::libc::snprintf(buffer, size, format.as_ptr(), n as nix::libc::c_ulonglong)
            }
            Numeric::Float(ref n) => jsh_printf_format_float(buffer, size, format.as_ptr(), n),
        }
    };
    // Avoid a sizing pass and a heap allocation for ordinary fields.
    let mut small = [0u8; 128];
    let size = render(small.as_mut_ptr().cast(), small.len());
    if size < 0 || size as usize > MAX_FIELD * 2 {
        return Err(Error::Format("numeric format result is too large".into()));
    }
    if (size as usize) < small.len() {
        output.write_all(&small[..size as usize])?;
        return Ok(());
    }
    let mut bytes = vec![0u8; size as usize + 1];
    if render(bytes.as_mut_ptr().cast(), bytes.len()) != size {
        return Err(Error::Format("numeric formatting failed".into()));
    }
    output.write_all(&bytes[..size as usize])?;
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EscapeMode {
    Format,
    Argument,
    Echo { byte_locale: bool },
}

/// printf needs both a locale and a diagnostic sink, including for %b.
/// Echo and predecoded literal segments never report missing digits.
struct EscapeSettings<'a, 'b> {
    context: &'a mut Context<'b>,
    diagnostic: &'a mut dyn FnMut(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EscapeStep {
    Continue,
    Stop,
    /// The literal fast path has neither the locale nor a diagnostic sink.
    NeedContext,
}

/// Write a backslash escape after its initial slash. `%b` and echo recognize
/// `\c`; only echo requires a leading zero for octal escapes.
fn escape(
    output: &mut impl Write,
    chars: &mut Cursor<'_>,
    mode: EscapeMode,
    settings: Option<&mut EscapeSettings<'_, '_>>,
) -> io::Result<EscapeStep> {
    // In a format, a slash before '%' is literal. Leave the percent
    // for the conversion parser, including when it starts a '%%' pair.
    if mode == EscapeMode::Format && chars.peek() == Some('%') {
        output.write_all(b"\\")?;
        return Ok(EscapeStep::Continue);
    }
    let Some(ch) = chars.next() else {
        output.write_all(b"\\")?;
        return Ok(EscapeStep::Continue);
    };
    let byte = match ch {
        'a' => Some(7),
        'b' => Some(8),
        'e' | 'E' => Some(27),
        'f' => Some(12),
        'n' => Some(b'\n'),
        'r' => Some(b'\r'),
        't' => Some(b'\t'),
        'v' => Some(11),
        '\\' => Some(b'\\'),
        '?' | '"' | '\'' if mode == EscapeMode::Format => Some(ch as u8),
        'c' if mode != EscapeMode::Format => return Ok(EscapeStep::Stop),
        _ => None,
    };
    if let Some(byte) = byte {
        output.write_all(&[byte])?;
    } else if ch == '0' || (!matches!(mode, EscapeMode::Echo { .. }) && matches!(ch, '1'..='7')) {
        let mut value = ch.to_digit(8).unwrap();
        let remaining = if ch == '0' && mode != EscapeMode::Format {
            3
        } else {
            2
        };
        for _ in 0..remaining {
            let Some(digit) = chars.peek().and_then(|c| c.to_digit(8)) else {
                break;
            };
            chars.next();
            value = value * 8 + digit;
        }
        output.write_all(&[value as u8])?;
    } else if matches!(ch, 'x' | 'u' | 'U') {
        let count = match ch {
            'x' => 2,
            'u' => 4,
            _ => 8,
        };
        let mut value = 0u32;
        let start = chars.0;
        for _ in 0..count {
            let Some(digit) = chars.peek().and_then(|c| c.to_digit(16)) else {
                break;
            };
            chars.next();
            value = value * 16 + digit;
        }
        let len = start.len() - chars.0.len();
        if mode == EscapeMode::Format
            && settings.is_none()
            && (len == 0 || (ch != 'x' && value > 0x7f))
        {
            return Ok(EscapeStep::NeedContext);
        }
        if len == 0 {
            // A missing digit is a warning only. Keep the literal escape
            // and leave any following conversion for the main parser.
            if let Some(settings) = settings {
                let kind = if ch == 'x' { "hex" } else { "unicode" };
                (settings.diagnostic)(format!("missing {kind} digit for \\{ch}"));
            }
            output.write_all(&[b'\\', ch as u8])?;
        } else if ch == 'x' || value <= 0x7f {
            output.write_all(&[value as u8])?;
        } else if matches!(mode, EscapeMode::Echo { byte_locale: true })
            || settings.is_some_and(|s| s.context.byte_locale())
        {
            // The C and POSIX locales cannot render non-ASCII characters.
            // Bash preserves their code points as canonical ASCII escapes.
            if value <= 0xffff {
                write!(output, "\\u{value:04X}")?;
            } else if value <= i32::MAX as u32 {
                write!(output, "\\U{value:08X}")?;
            }
        } else if let Some(value) = char::from_u32(value) {
            output.write_all(value.encode_utf8(&mut [0u8; 4]).as_bytes())?;
        } else {
            output.write_all(&[b'\\', ch as u8])?;
            output.write_all(&start[..len])?;
        }
    } else {
        output.write_all(&[b'\\', ch as u8])?;
    }
    Ok(EscapeStep::Continue)
}

pub(crate) fn escaped_bytes(
    output: &mut impl Write,
    value: &[u8],
    mode: EscapeMode,
) -> io::Result<bool> {
    write_escaped(output, value, mode, None)
}

fn write_escaped(
    output: &mut impl Write,
    value: &[u8],
    mode: EscapeMode,
    mut settings: Option<&mut EscapeSettings<'_, '_>>,
) -> io::Result<bool> {
    let mut chars = Cursor(value);
    while let Some(pos) = memchr::memchr(b'\\', chars.0) {
        output.write_all(&chars.0[..pos])?;
        chars.0 = &chars.0[pos + 1..];
        if escape(output, &mut chars, mode, settings.as_deref_mut())? == EscapeStep::Stop {
            return Ok(true);
        }
    }
    output.write_all(chars.0)?;
    Ok(false)
}

fn quote_octal(out: &mut String, byte: u8) {
    out.push('\\');
    for shift in [6, 3, 0] {
        out.push(char::from(b'0' + ((byte >> shift) & 7)));
    }
}

/// A byte precision may cut a UTF-8 character. Quote all invalid spans as
/// octal escapes inside the same ANSI-C quoted string. In a C/POSIX locale
/// every non-ASCII byte needs this treatment, even in a valid UTF-8 scalar.
fn quote_bytes(bytes: &[u8], single_byte: bool, alternate: bool) -> Cow<'_, str> {
    let Some(text) = std::str::from_utf8(bytes)
        .ok()
        .filter(|s| (!single_byte || s.is_ascii()) && !s.chars().any(char::is_control))
    else {
        let mut out = String::from("$'");
        for chunk in bytes.utf8_chunks() {
            for c in chunk.valid().chars() {
                match c {
                    '\u{1b}' => out.push_str("\\E"),
                    '\u{07}' => out.push_str("\\a"),
                    '\u{0b}' => out.push_str("\\v"),
                    '\u{08}' => out.push_str("\\b"),
                    '\u{0c}' => out.push_str("\\f"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    '\\' => out.push_str("\\\\"),
                    '\'' => out.push_str("\\'"),
                    c if c.is_control() || (single_byte && !c.is_ascii()) => {
                        // Each byte of the character as a three-digit octal escape.
                        for byte in c.encode_utf8(&mut [0u8; 4]).bytes() {
                            quote_octal(&mut out, byte);
                        }
                    }
                    c => out.push(c),
                }
            }
            for byte in chunk.invalid() {
                quote_octal(&mut out, *byte);
            }
        }
        out.push('\'');
        return Cow::Owned(out);
    };
    if text.is_empty() {
        return Cow::Borrowed("''");
    }
    if alternate {
        // A lone single quote is shorter as a backslash escape.
        return if text == "'" {
            Cow::Borrowed("\\'")
        } else {
            Cow::Owned(crate::parser::unparse::single_quote(text))
        };
    }
    // Plain arguments can be printed directly without copying.
    let mut out = String::new();
    let mut start = 0;
    let mut previous: Option<char> = None;
    for (offset, c) in text.char_indices() {
        let special = matches!(
            c,
            ' ' | '!'
                | '"'
                | '$'
                | '&'
                | '\''
                | '('
                | ')'
                | '*'
                | ','
                | ';'
                | '<'
                | '>'
                | '?'
                | '['
                | '\\'
                | ']'
                | '^'
                | '`'
                | '{'
                | '|'
                | '}'
        ) || (c == '#' && previous.is_none())
            // A tilde expands at the start of a word and after `:` or `=`.
            || (c == '~' && matches!(previous, None | Some(':' | '=')));
        if special {
            out.push_str(&text[start..offset]);
            out.push('\\');
            start = offset;
        }
        previous = Some(c);
    }
    if out.is_empty() {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[start..]);
    Cow::Owned(out)
}

/// strftime `format` for the local time at `seconds` since the epoch, as bash's
/// `%(fmt)T` does (an empty format means `%X`). TZ is re-read first so a
/// `TZ=... printf` prefix assignment takes effect.
fn format_time(format: &[u8], seconds: i64) -> Result<Vec<u8>, Error> {
    let format = if format.is_empty() { b"%X" } else { format };
    let c_format = CString::new(format)
        .map_err(|_| Error::Format("time format contains a NUL byte".into()))?;
    // Infer localtime_r's actual argument type, which varies by libc/ABI.
    let time = seconds as _;
    if i128::from(time) != i128::from(seconds) {
        return Err(Error::Format(format!("time out of range: {seconds}")));
    }
    // SAFETY: tm is plain old data; localtime_r fills it in completely.
    let mut broken_down: nix::libc::tm = unsafe { std::mem::zeroed() };
    extern "C" {
        // POSIX; not exported by the libc crate. localtime_r (unlike
        // localtime) need not re-read TZ, so call it explicitly.
        fn tzset();
    }
    // SAFETY: tzset only reads the environment; localtime_r writes to the
    // valid `broken_down` and reports failure (an unrepresentable year) as NULL.
    let converted = unsafe {
        tzset();
        nix::libc::localtime_r(&time, &mut broken_down)
    };
    if converted.is_null() {
        // Bash retries at the epoch if localtime cannot represent the year.
        // A numeric range warning or error has already been reported.
        let epoch = 0;
        // SAFETY: same initialized tm and time_t arguments as above.
        if unsafe { nix::libc::localtime_r(&epoch, &mut broken_down) }.is_null() {
            return Err(Error::Format(format!("time out of range: {seconds}")));
        }
    }
    // strftime returns 0 both for an empty result and for a buffer that was
    // too small, so grow the buffer (up to the field limit) before accepting
    // an empty answer.
    let mut size = 256usize.max(format.len().saturating_mul(4));
    loop {
        let mut buffer = vec![0u8; size.min(MAX_FIELD)];
        // SAFETY: strftime writes at most buffer.len() bytes into buffer and
        // reads only the NUL-terminated format and the tm filled in above.
        let written = unsafe {
            nix::libc::strftime(
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                c_format.as_ptr(),
                &broken_down,
            )
        };
        if written > 0 || buffer.len() >= MAX_FIELD {
            buffer.truncate(written);
            return Ok(buffer);
        }
        size = size.saturating_mul(4);
    }
}

/// Literal bytes before, between and after one or more plain %s fields.
pub(crate) struct StringRuns(Vec<Vec<u8>>);

impl StringRuns {
    /// Validate every field before any output. Other conversions (especially
    /// %n) need the normal argument snapshot and full printf parser.
    pub(crate) fn parse(format: &str, argc: usize) -> Option<Self> {
        // Bound scratch space and keep short calls allocation-free.
        if argc < 8 || format.len() > 4096 {
            return None;
        }
        let mut runs = Vec::new();
        let mut literal = Vec::new();
        let mut chars = Cursor(format.as_bytes());
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    if escape(&mut literal, &mut chars, EscapeMode::Format, None).ok()?
                        == EscapeStep::NeedContext
                    {
                        return None;
                    }
                }
                '%' => match chars.next()? {
                    '%' => literal.push(b'%'),
                    's' => runs.push(std::mem::take(&mut literal)),
                    _ => return None,
                },
                _ => literal.push(ch as u8),
            }
        }
        if runs.is_empty() {
            return None;
        }
        runs.push(literal);
        Some(Self(runs))
    }

    /// A single plain %s without a prefix repeats the same suffix after
    /// every argument. Compare the decoded bytes, including escaped NULs.
    pub(crate) fn single_suffix(&self) -> Option<&[u8]> {
        match self.0.as_slice() {
            [prefix, suffix] if prefix.is_empty() => Some(suffix),
            _ => None,
        }
    }

    pub(crate) fn write<'a>(
        &self,
        output: &mut impl Write,
        values: impl Iterator<Item = &'a str>,
    ) -> Result<i32, Error> {
        if let [prefix, suffix] = self.0.as_slice() {
            for value in values {
                if !prefix.is_empty() {
                    output.write_all(prefix)?;
                }
                output.write_all(value.as_bytes())?;
                output.write_all(suffix)?;
            }
            return Ok(0);
        }
        let mut values = values.peekable();
        while values.peek().is_some() {
            if !self.0[0].is_empty() {
                output.write_all(&self.0[0])?;
            }
            // Missing values in a partial last group are empty.
            for suffix in &self.0[1..] {
                if let Some(value) = values.next() {
                    output.write_all(value.as_bytes())?;
                }
                output.write_all(suffix)?;
            }
        }
        Ok(0)
    }
}

/// Count emitted bytes (including NULs) before buffering or assigning -v.
/// The count starts over each time printf reuses its format.
struct CountingWriter<'a, W> {
    sink: &'a mut W,
    bytes: usize,
}

impl<W: Write> Write for CountingWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.sink.write(buf)?;
        self.bytes = self.bytes.saturating_add(n);
        Ok(n)
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.sink.write_all(buf)?;
        self.bytes = self.bytes.saturating_add(buf.len());
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.sink.flush()
    }
}

pub(crate) fn write_printf(
    output: &mut impl Write,
    format: &str,
    args: &[String],
    mut context: Context<'_>,
    mut diagnostic: impl FnMut(String),
) -> Result<i32, Error> {
    if context.raw.is_empty() {
        if let Some(runs) = StringRuns::parse(format, args.len()) {
            return runs.write(output, args.iter().map(String::as_str));
        }
    }
    let format = context.raw.bytes(args.len() + 1, format);
    let mut index = 0;
    let mut status = 0;
    loop {
        let start = index;
        let output = &mut CountingWriter {
            sink: &mut *output,
            bytes: 0,
        };
        let mut chars = Cursor(format);
        while let Some(ch) = chars.peek() {
            if !matches!(ch, '%' | '\\') {
                output.write_all(chars.literal())?;
                continue;
            }
            chars.next();
            match ch {
                '\\' => {
                    escape(
                        output,
                        &mut chars,
                        EscapeMode::Format,
                        Some(&mut EscapeSettings {
                            context: &mut context,
                            diagnostic: &mut diagnostic,
                        }),
                    )?;
                }
                '%' if chars.peek() == Some('%') => {
                    chars.next();
                    output.write_all(b"%")?;
                }
                // Plain strings have no flags, padding or precision.
                // Keep the same byte view and counter for a later %n.
                '%' if chars.peek() == Some('s') => {
                    chars.next();
                    let remaining = args.len().saturating_sub(index);
                    let value = argument(args, &mut index);
                    output.write_all(context.raw.bytes(remaining, value))?;
                }
                '%' => {
                    let (spec, conversion) =
                        parse_spec(&mut chars, args, &mut context, &mut index, |bad| {
                            status = 1;
                            diagnostic(format!("{bad}: invalid number"));
                        })?;
                    let missing = index >= args.len();
                    let remaining = args.len().saturating_sub(index);
                    let value = argument(args, &mut index);
                    let bytes = context.raw.bytes(remaining, value);
                    match conversion {
                        's' => text(output, bytes, &spec)?,
                        'S' | 'C' => {
                            wide_text(output, bytes, &spec, conversion, context.byte_locale())?
                        }
                        'n' if value.is_empty() => {}
                        'n' => {
                            if !crate::environment::is_valid_identifier(value) {
                                diagnostic(format!("`{value}': not a valid identifier"));
                                return Ok(1);
                            }
                            let Some(store) = &mut context.store_count else {
                                return Err(Error::Format("missing shell state for %n".into()));
                            };
                            store(value, output.bytes).map_err(Error::Format)?;
                        }
                        'q' | 'Q' => {
                            // %Q limits the input bytes, %q limits the quoted output.
                            let mut spec = spec;
                            let bytes = if conversion == 'Q' {
                                let end = spec.precision.take().unwrap_or(bytes.len());
                                &bytes[..end.min(bytes.len())]
                            } else {
                                bytes
                            };
                            let alternate = spec.flags.contains('#') && !context.bash52();
                            let quoted = quote_bytes(bytes, context.byte_locale(), alternate);
                            text(output, quoted.as_bytes(), &spec)?;
                        }
                        'c' => {
                            // Bash %c emits one byte, even in a multibyte locale.
                            // A missing or empty operand produces a NUL.
                            let byte = bytes.first().copied().unwrap_or(0);
                            text(
                                output,
                                &[byte],
                                &Spec {
                                    precision: None,
                                    ..spec
                                },
                            )?;
                        }
                        'b' => {
                            // Without padding or truncation %b can stream directly
                            // to stdout or the bounded -v buffer, including NULs.
                            let settings = Some(&mut EscapeSettings {
                                context: &mut context,
                                diagnostic: &mut diagnostic,
                            });
                            let stop = if spec.width == 0 && spec.precision.is_none() {
                                write_escaped(output, bytes, EscapeMode::Argument, settings)?
                            } else {
                                let mut decoded = Vec::new();
                                let stop = write_escaped(
                                    &mut decoded,
                                    bytes,
                                    EscapeMode::Argument,
                                    settings,
                                )?;
                                text(output, &decoded, &spec)?;
                                stop
                            };
                            if stop {
                                return Ok(status);
                            }
                        }
                        _ => {
                            // %(...)T reads the same signed integer as %d, including
                            // a usable numeric prefix and version-specific overflow.
                            let (number, number_status) =
                                parse_number(value, bytes, conversion, &mut context, missing);
                            match number_status {
                                NumberStatus::Invalid => {
                                    status = 1;
                                    diagnostic(format!("invalid numeric argument: {value:?}"));
                                }
                                NumberStatus::OutOfRange => {
                                    let prefix = if context.bash52() {
                                        "warning: "
                                    } else {
                                        status = 1;
                                        ""
                                    };
                                    diagnostic(format!(
                                        "{prefix}numeric argument out of range: {value:?}"
                                    ));
                                }
                                NumberStatus::Valid => {}
                            }
                            if let Some(format) = spec.time_format {
                                let Numeric::Signed(seconds) = number else {
                                    unreachable!("time conversion requires a signed integer");
                                };
                                let seconds = match seconds {
                                    _ if missing || seconds == -1 => std::time::SystemTime::now()
                                        .duration_since(std::time::UNIX_EPOCH)
                                        .map_or(0, |elapsed| elapsed.as_secs() as i64),
                                    -2 => context.shell_start,
                                    other => other,
                                };
                                text(output, &format_time(format, seconds)?, &spec)?;
                            } else {
                                numeric(output, &spec, conversion, number)?;
                            }
                        }
                    }
                }
                _ => unreachable!(),
            }
        }
        if index == start || index >= args.len() {
            return Ok(status);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BrokenWriter;
    impl Write for BrokenWriter {
        fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "closed test pipe",
            ))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    const CONTEXT: Context<'static> = Context {
        shell_start: 0,
        byte_locale: Some(false),
        bash52: Some(false),
        store_count: None,
        raw: &crate::expand::EMPTY_BYTE_ARGS,
    };

    #[test]
    fn output_errors_are_propagated_for_text_numbers_and_escapes() {
        for format in ["text", "%d", "%b", r"\n"] {
            let result = write_printf(&mut BrokenWriter, format, &["1".into()], CONTEXT, |_| {});
            assert!(
                matches!(result, Err(Error::Io(error)) if error.kind() == io::ErrorKind::BrokenPipe)
            );
        }
    }

    fn render(format: &str, args: &[&str]) -> (String, i32) {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let mut out = Vec::new();
        let status = write_printf(&mut out, format, &args, CONTEXT, |_| {}).unwrap();
        (String::from_utf8(out).unwrap(), status)
    }

    /// Expected values are bash 5.2's `printf %q` output (UTF-8 locale).
    #[test]
    fn q_quotes_like_bash() {
        let cases = [
            ("a b", "a\\ b"),
            ("it's", "it\\'s"),
            ("$x", "\\$x"),
            ("", "''"),
            ("plain", "plain"),
            ("tab\there", "$'tab\\there'"),
            ("é", "é"),
            ("a,b", "a\\,b"),
            ("~x", "\\~x"),
            ("x~y", "x~y"),
            ("a=~b", "a=\\~b"),
            ("a:~b", "a:\\~b"),
            ("#c", "\\#c"),
            ("c#", "c#"),
            ("!x", "\\!x"),
            ("%^_+-./:=@", "%\\^_+-./:=@"),
            ("\u{1}\u{7f}", "$'\\001\\177'"),
            ("nl\n", "$'nl\\n'"),
            ("a'b c", "a\\'b\\ c"),
            (
                "[]{}|&;<>()*?\\`\"",
                "\\[\\]\\{\\}\\|\\&\\;\\<\\>\\(\\)\\*\\?\\\\\\`\\\"",
            ),
            ("\u{1b}\u{7}\u{b}\u{8}\u{c}\r", "$'\\E\\a\\v\\b\\f\\r'"),
            ("日本", "日本"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                quote_bytes(input.as_bytes(), false, false),
                expected,
                "{input:?}"
            );
        }
        assert_eq!(
            render("[%10q][%-6q][%.3q]", &["a b", "x", "abcdef"]).0,
            "[      a\\ b][x     ][abc]"
        );
    }

    #[test]
    fn time_conversion_formats_epoch_seconds() {
        // Every test that reads the local time zone sets it to UTC.
        std::env::set_var("TZ", "UTC");
        assert_eq!(
            render("%(%Y-%m-%d %H:%M:%S)T", &["86400"]).0,
            "1970-01-02 00:00:00"
        );
        assert_eq!(
            render("[%12(%H:%M)T][%-8(%H)T][%.2(%Y)T]", &["3600", "3600", "0"]).0,
            "[       01:00][01      ][19]"
        );
        assert_eq!(render("%()T", &["0"]).0, "00:00:00");
        assert_eq!(render("%(%s)T", &["-2"]).0, "0");
        assert_eq!(render("%(%Y)T", &["abc"]), ("1970".to_string(), 1));
        let (now, _) = render("%(%Y)T", &[]);
        assert!(now.parse::<u32>().unwrap() >= 2024, "{now}");
        assert!(matches!(
            write_printf(&mut Vec::new(), "%(%Y", &[], CONTEXT, |_| {}),
            Err(Error::Format(_))
        ));
    }
}
