//! Recognize the subset of compact JSON records used in common log files.
//! Validate every byte of the object, including ignored fields. Escapes,
//! nesting, long strings and other numbers use the normal serde parser.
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
    let mut rest = bytes.strip_prefix(b"{")?;
    let mut sample = None;
    loop {
        let (key, tail) = plain_string(rest)?;
        rest = tail.strip_prefix(b":")?;
        let selected = Some(key) == wanted;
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
        if selected {
            sample = Some(value);
        }
        match rest.split_first()? {
            (b',', tail) => rest = tail,
            (b'}', tail) => return Some((sample, bytes.len() - tail.len())),
            _ => return None,
        }
    }
}

/// All results are tentative until the array and its final delimiter pass.
pub(super) fn array<'a>(
    bytes: &'a [u8],
    wanted: Option<&str>,
    mut visit: impl FnMut(&'a [u8], Option<Cell<'a>>),
) -> bool {
    let Some(mut rest) = bytes.trim_ascii().strip_prefix(b"[") else {
        return false;
    };
    loop {
        let Some((sample, used)) = object(rest, wanted) else {
            return false;
        };
        visit(&rest[..used], sample);
        match &rest[used..] {
            [b',', tail @ ..] => rest = tail,
            [b']'] => return true,
            _ => return false,
        }
    }
}

/// Accept printable ASCII only. Stop at quotes, escapes and control bytes.
fn plain_string(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let text = bytes.strip_prefix(b"\"")?;
    // serde_json scans long spans faster. Bound speculation to one
    // short string even if the row contains a multi-megabyte payload.
    for (i, &byte) in text.iter().take(64).enumerate() {
        match byte {
            b'"' => return Some((&text[..i], &text[i + 1..])),
            b'\\' | 0..=31 | 127.. => return None,
            _ => {}
        }
    }
    None
}

/// Eighteen digits fit in i64. Delegate longer integers, floats and -0 to
/// serde_json. A leading zero is complete and must be followed by a delimiter.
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
