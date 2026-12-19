//! Recognize the subset of compact JSON records used in common log files.
//! Validate every byte of the object, including ignored fields. Escapes,
//! nesting and other numbers use the normal serde parser.
use super::{NumericValue, Value};

pub(super) enum Cell<'a> {
    Null,
    Bool(bool),
    Int(i64),
    Text(&'a [u8]),
}

impl Cell<'_> {
    pub(super) fn number(self) -> Option<NumericValue> {
        match self {
            Self::Null => None,
            Self::Bool(b) => Some(NumericValue::Int(i64::from(b))),
            Self::Int(n) => Some(NumericValue::Int(n)),
            Self::Text(text) => NumericValue::parse(std::str::from_utf8(text).ok()?),
        }
    }

    pub(super) fn write_value(self, slot: &mut Value) {
        // String keys often change every row while their lengths are stable.
        if let (Self::Text(bytes), Value::String(text)) = (&self, &mut *slot) {
            text.clear();
            text.push_str(std::str::from_utf8(bytes).expect("ASCII string"));
        } else {
            *slot = self.value();
        }
    }

    pub(super) fn value(self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Bool(b) => Value::Bool(b),
            Self::Int(n) => Value::Int(n),
            Self::Text(text) => {
                Value::String(std::str::from_utf8(text).expect("ASCII string").to_owned())
            }
        }
    }
}

/// The caller checks the following delimiter before publishing a result.
pub(super) fn object<'a>(
    bytes: &'a [u8],
    wanted: Option<&str>,
) -> Option<(Option<Cell<'a>>, usize)> {
    let wanted = wanted.map(str::as_bytes);
    let mut sample = None;
    let used = scan_object(bytes, |key, cell| {
        if Some(key) == wanted {
            sample = Some(cell);
        }
    })?;
    Some((sample, used))
}

fn scan_object<'a>(bytes: &'a [u8], mut field: impl FnMut(&'a [u8], Cell<'a>)) -> Option<usize> {
    let mut rest = bytes.strip_prefix(b"{")?;
    loop {
        let (key, tail) = plain_string(rest)?;
        rest = tail.strip_prefix(b":")?;
        let value = match *rest.first()? {
            b'"' => {
                let (text, tail) = plain_string(rest)?;
                rest = tail;
                Cell::Text(text)
            }
            b't' => {
                rest = rest.strip_prefix(b"true")?;
                Cell::Bool(true)
            }
            b'f' => {
                rest = rest.strip_prefix(b"false")?;
                Cell::Bool(false)
            }
            b'n' => {
                rest = rest.strip_prefix(b"null")?;
                Cell::Null
            }
            b'-' | b'0'..=b'9' => {
                let (number, tail) = plain_integer(rest)?;
                rest = tail;
                Cell::Int(number)
            }
            _ => return None,
        };
        field(key, value);
        match rest.split_first()? {
            (b',', tail) => rest = tail,
            (b'}', tail) => return Some(bytes.len() - tail.len()),
            _ => return None,
        }
    }
}

/// Commit a row only after checking its delimiter. On fallback report
/// the comma preceding the first uncommitted row, or zero for a full parse.
pub(super) fn array<'a>(
    bytes: &'a [u8],
    wanted: Option<&str>,
    mut visit: impl FnMut(&'a [u8], Option<Cell<'a>>),
) -> Result<(), usize> {
    let wanted = wanted.map(str::as_bytes);
    array_fields(
        bytes,
        None,
        |sample, key, cell| {
            if Some(key) == wanted {
                *sample = Some(cell);
            }
        },
        |sample, row| visit(row, sample.take()),
    )
}

/// Inside a JSON array, only these four whitespace bytes are legal.
pub(super) fn skip_spaces(mut bytes: &[u8]) -> &[u8] {
    // Compact arrays normally start directly with a record or delimiter.
    if bytes.first().is_some_and(|&b| b > b' ') {
        return bytes;
    }
    while let [b' ' | b'\t' | b'\n' | b'\r', tail @ ..] = bytes {
        bytes = tail;
    }
    bytes
}

/// Stage a row in scratch space until all its fields and its delimiter
/// have been checked. A failed scan can leave a partial row in scratch.
pub(super) fn array_fields<'a, R>(
    bytes: &'a [u8],
    mut scratch: R,
    mut field: impl FnMut(&mut R, &'a [u8], Cell<'a>),
    mut visit: impl FnMut(&mut R, &'a [u8]),
) -> Result<(), usize> {
    let input = bytes.trim_ascii_end();
    let mut rest = input.trim_ascii_start().strip_prefix(b"[").ok_or(0usize)?;
    let mut resume = 0;
    loop {
        rest = skip_spaces(rest);
        let used = scan_object(rest, |key, cell| field(&mut scratch, key, cell)).ok_or(resume)?;
        match skip_spaces(&rest[used..]) {
            [b',', tail @ ..] => {
                visit(&mut scratch, &rest[..used]);
                resume = input.len() - tail.len() - 1;
                rest = tail;
            }
            [b']'] => {
                visit(&mut scratch, &rest[..used]);
                return Ok(());
            }
            _ => return Err(resume),
        }
    }
}

const SHORT_STRING_BYTES: usize = 12;

/// Accept unescaped ASCII only. Stop at quotes, escapes and control bytes.
fn plain_string(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let text = bytes.strip_prefix(b"\"")?;
    // Short keys and values usually end in the first few bytes.
    for (i, &byte) in text.iter().take(SHORT_STRING_BYTES).enumerate() {
        match byte {
            b'"' => return Some((&text[..i], &text[i + 1..])),
            b'\\' | 0..=31 | 128.. => return None,
            _ => {}
        }
    }
    long_string(text)
}

#[inline(never)]
fn long_string(text: &[u8]) -> Option<(&[u8], &[u8])> {
    let tail = text.get(SHORT_STRING_BYTES..)?;
    let end = memchr::memchr2(b'"', b'\\', tail)?;
    if tail[end] == b'\\' {
        return None;
    }
    // Check whole spans without per-byte branches. A high bit in the
    // original byte means non-ASCII. A byte below space sets the high
    // bit on subtraction. A borrow into another byte is possible only
    // after an invalid byte has already set a flag. JSON permits DEL.
    let (chunks, remainder) = tail[..end].as_chunks::<8>();
    let mut flags = 0_u64;
    for &chunk in chunks {
        let word = u64::from_ne_bytes(chunk);
        flags |= word | word.wrapping_sub(u64::from_ne_bytes([b' '; 8]));
    }
    if !flags.to_ne_bytes().is_ascii() || remainder.iter().any(|b| !(32..128).contains(b)) {
        return None;
    }
    Some((&text[..SHORT_STRING_BYTES + end], &tail[end + 1..]))
}

/// Eighteen digits fit in i64. Delegate longer integers, floats and -0 to
/// serde_json. A leading zero is complete and must be followed by a delimiter.
/// Inline this loop so projections that discard numbers can drop the
/// accumulation and streamed records avoid a call per integer.
#[inline(always)]
fn plain_integer(bytes: &[u8]) -> Option<(i64, &[u8])> {
    if let Some(tail) = bytes.strip_prefix(b"0") {
        return Some((0, tail));
    }
    let negative = *bytes.first()? == b'-';
    let digits = &bytes[usize::from(negative)..];
    if !matches!(digits.first(), Some(b'1'..=b'9')) {
        return None;
    }
    let mut value = 0i64;
    for (i, &byte) in digits.iter().enumerate() {
        if !byte.is_ascii_digit() {
            return Some((if negative { -value } else { value }, &digits[i..]));
        }
        if i == 18 {
            return None;
        }
        value = value * 10 + i64::from(byte - b'0');
    }
    None
}
