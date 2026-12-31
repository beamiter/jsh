//! Recognize flat JSON records and validate shallow values for counting.
//! Check every byte, including ignored fields. Escapes, deep nesting,
//! exponents and long numbers use the normal serde parser.
use super::{NumericValue, Value};

pub(super) enum Cell<'a> {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(&'a [u8]),
}

impl Cell<'_> {
    pub(super) fn number(self) -> Option<NumericValue> {
        match self {
            Self::Null => None,
            Self::Bool(b) => Some(NumericValue::Int(i64::from(b))),
            Self::Int(n) => Some(NumericValue::Int(n)),
            Self::Float(n) => Some(NumericValue::Float(n)),
            Self::Text(text) => NumericValue::parse(std::str::from_utf8(text).ok()?),
        }
    }

    pub(super) fn write_value(self, slot: &mut Value) {
        // String keys often change every row while their lengths are stable.
        if let (Self::Text(bytes), Value::String(text)) = (&self, &mut *slot) {
            text.clear();
            text.push_str(std::str::from_utf8(bytes).expect("validated JSON string"));
        } else {
            *slot = self.value();
        }
    }

    pub(super) fn value(self) -> Value {
        match self {
            Self::Null => Value::Null,
            Self::Bool(b) => Value::Bool(b),
            Self::Int(n) => Value::Int(n),
            Self::Float(n) => Value::Float(n),
            Self::Text(text) => Value::String(
                std::str::from_utf8(text)
                    .expect("validated JSON string")
                    .to_owned(),
            ),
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

#[inline]
pub(super) fn scan_object<'a>(
    bytes: &'a [u8],
    mut field: impl FnMut(&'a [u8], Cell<'a>),
) -> Option<usize> {
    scan_fields(bytes, plain_string, |key, cell, _| field(key, cell))
}

/// Only horizontal JSON whitespace belongs within a single NDJSON line.
#[inline]
pub(super) fn horizontal(mut bytes: &[u8]) -> &[u8] {
    if bytes.first().is_some_and(|b| *b > b' ') {
        return bytes;
    }
    while let [b' ' | b'\t', tail @ ..] = bytes {
        bytes = tail;
    }
    bytes
}

/// Match the entire validated prefix, including separators. Two fixed-size
/// comparisons cover short keys without calling a variable-length memcmp.
/// The spans meet or overlap, so there is no unchecked gap in the middle.
#[inline(always)]
pub(super) fn consume_prefix<'b>(rest: &'b [u8], key: &[u8]) -> Option<&'b [u8]> {
    let actual = rest.get(..key.len())?;
    let matched = match key.len() {
        4..=8 => (actual[..4] == key[..4]) & (actual[key.len() - 4..] == key[key.len() - 4..]),
        9..=16 => (actual[..8] == key[..8]) & (actual[key.len() - 8..] == key[key.len() - 8..]),
        _ => actual == key,
    };
    matched.then_some(&rest[key.len()..])
}

/// Parse a complete separator, key and colon, including optional spaces.
#[inline]
pub(super) fn key_prefix<'a, K>(
    bytes: &'a [u8],
    first: bool,
    parse_key: &mut impl FnMut(&'a [u8]) -> Option<(K, &'a [u8])>,
) -> Option<(K, &'a [u8])> {
    let (delimiter, tail) = bytes.split_first()?;
    let expected = if first { b'{' } else { b',' };
    if *delimiter != expected {
        return None;
    }
    let name = match tail {
        [b'"', name @ ..] | [b' ', b'"', name @ ..] => name,
        _ => horizontal(tail).strip_prefix(b"\"")?,
    };
    let (key, tail) = parse_key(name)?;
    let rest = match tail {
        [b':', rest @ ..] => rest,
        _ => horizontal(tail).strip_prefix(b":")?,
    };
    Some((key, horizontal(rest)))
}

#[inline]
pub(super) fn scan_fields<'a, K>(
    bytes: &'a [u8],
    mut parse_key: impl FnMut(&'a [u8]) -> Option<(K, &'a [u8])>,
    field: impl FnMut(K, Cell<'a>, std::ops::Range<usize>),
) -> Option<usize> {
    scan_prefixed(
        bytes,
        |rest, first| key_prefix(rest, first, &mut parse_key),
        field,
    )
}

/// A projection may replay an exact, previously validated key prefix.
/// Always parse each value anew and check the final delimiter.
#[inline]
pub(super) fn scan_prefixed<'a, K>(
    bytes: &'a [u8],
    mut prefix: impl FnMut(&'a [u8], bool) -> Option<(K, &'a [u8])>,
    mut field: impl FnMut(K, Cell<'a>, std::ops::Range<usize>),
) -> Option<usize> {
    let mut rest = bytes;
    loop {
        let (key, input) = prefix(rest, bytes.len() == rest.len())?;
        let start = bytes.len() - input.len();
        let (value, tail) = plain_cell(input)?;
        field(key, value, start..bytes.len() - tail.len());
        let tail = horizontal(tail);
        if tail.first() == Some(&b'}') {
            return Some(bytes.len() - tail.len() + 1);
        }
        rest = tail;
    }
}

#[inline(always)]
pub(super) fn plain_cell(mut rest: &[u8]) -> Option<(Cell<'_>, &[u8])> {
    let value = match *rest.first()? {
        b'"' => {
            let (text, tail) = plain_string(&rest[1..])?;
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
            if let [b'.', fraction @ ..] = tail {
                let (value, tail) = decimal(number.unsigned_abs(), fraction)?;
                let negative = rest[0] == b'-';
                rest = tail;
                Cell::Float(if negative { -value } else { value })
            } else {
                rest = tail;
                Cell::Int(number)
            }
        }
        _ => return None,
    };
    Some((value, rest))
}

/// Borrow the validated bytes on either side of the last occurrence of a
/// selected field. In a run of otherwise identical records, just that cell
/// needs parsing. After optional spaces the suffix starts with a comma or brace,
/// so matching it also verifies the end of the variable-length cell.
pub(super) struct FieldRun<'a> {
    before: &'a [u8],
    after: &'a [u8],
}

impl<'a> FieldRun<'a> {
    pub(super) fn new(row: &'a [u8], range: std::ops::Range<usize>) -> Self {
        Self {
            before: &row[..range.start],
            after: &row[range.end..],
        }
    }

    pub(super) fn first(
        bytes: &'a [u8],
        name: &str,
        run: &mut Option<Self>,
    ) -> Option<(Option<NumericValue>, usize)> {
        let mut last = None;
        let used = scan_fields(bytes, plain_string, |key, cell, range| {
            if key == name.as_bytes() {
                last = Some((cell, range));
            }
        })?;
        let sample = last.and_then(|(cell, range)| {
            *run = Some(Self::new(&bytes[..used], range));
            cell.number()
        });
        Some((sample, used))
    }

    #[inline]
    pub(super) fn next<'b>(&self, bytes: &'b [u8]) -> Option<(Cell<'b>, usize)> {
        let (cell, tail) = plain_cell(consume_prefix(bytes, self.before)?)?;
        let rest = consume_prefix(tail, self.after)?;
        Some((cell, bytes.len() - rest.len()))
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
        |sample, row| {
            scan_object(row, |key, cell| {
                if Some(key) == wanted {
                    *sample = Some(cell);
                }
            })
        },
        |sample, range| visit(&bytes[range], sample.take()),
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

// Bound recursion well below serde_json's nesting limit. Each level
// consumes one array or object, including the member itself.
const MAX_CONTAINERS: u8 = 8;

/// Returning false from visit stops delivery, never validation. A count or
/// tail needs every boundary. Once a prefix is full, validate whole runs
/// without extracting cells or reporting individual records.
pub(super) fn validated_array(
    bytes: &[u8],
    mut visit: impl FnMut(std::ops::Range<usize>) -> bool,
) -> Result<(), usize> {
    enum Mode {
        Collect,
        Discard { remaining: u16, interval: u16 },
    }
    const FIRST_RETRY: u16 = 8;
    let mut layouts = super::numeric::DocumentRows::default();
    array_fields(
        bytes,
        Mode::Collect,
        |mode, row| {
            if let Mode::Discard {
                remaining,
                interval,
            } = mode
            {
                if *remaining == 0 {
                    if let Some(used) = discard_run(row) {
                        *interval = FIRST_RETRY;
                        return Some(used);
                    }
                    // An escape or digit-width change at the start of a
                    // run can be isolated. Retry after 8, 64, 512, then
                    // 4096 individually validated rows on irregular input.
                    *remaining = *interval;
                    *interval = (*interval * 8).min(4096);
                }
                *remaining -= 1;
            }
            if let Some(used) = layouts.scan(row) {
                return Some(used);
            }
            document_length(row)
        },
        |mode, range| {
            if matches!(mode, Mode::Collect) && !visit(range) {
                *mode = Mode::Discard {
                    remaining: 0,
                    interval: FIRST_RETRY,
                };
            }
        },
    )
}

/// Validate a single member with the document scanner's nesting budget.
pub(super) fn document_length(row: &[u8]) -> Option<usize> {
    skip_value::<true>(row, MAX_CONTAINERS).map(|tail| row.len() - tail.len())
}

/// The streaming validator consumes the final comma and possibly some
/// following whitespace. Leave that comma for array_fields so it records
/// the correct restart offset and still requires another array member.
fn discard_run(row: &[u8]) -> Option<usize> {
    let tail =
        super::NumberProjection::Skip.integer_rows(row, super::JsonRecordEnd::Comma, |_| true);
    let checked = &row[..row.len() - tail.len()];
    Some(checked.trim_ascii_end().strip_suffix(b",")?.len())
}

/// Count has no selected cells. Validate a run without constructing rows,
/// leaving the last member and closing bracket to the stream reader. A
/// split, unsupported or invalid member stays intact for normal decoding.
pub(super) fn count_prefix(mut input: &[u8], mut visit: impl FnMut() -> bool) -> &[u8] {
    while let Some(end) = skip_value::<false>(input, MAX_CONTAINERS) {
        let Some(next) = skip_spaces(end).strip_prefix(b",") else {
            break;
        };
        input = skip_spaces(next);
        if !visit() {
            break;
        }
    }
    input
}

/// In a complete document, use serde for one exceptional scalar and
/// return to the compact scanner at its exact end. Never reframe a
/// container here: doing so would reset the array's nesting limit.
/// For a partial streaming buffer, leave the value for the stream reader.
fn skip_scalar(input: &[u8]) -> Option<&[u8]> {
    struct Scalar;
    impl<'de> serde::Deserialize<'de> for Scalar {
        fn deserialize<D: serde::Deserializer<'de>>(parser: D) -> Result<Self, D::Error> {
            parser.deserialize_any(super::NumberProjection::Skip)?;
            Ok(Self)
        }
    }
    if !matches!(input.first(), Some(b'"' | b'-' | b'0'..=b'9')) {
        return None;
    }
    let mut parser = serde_json::Deserializer::from_slice(input).into_iter::<Scalar>();
    parser.next()?.ok()?;
    Some(&input[parser.byte_offset()..])
}

#[inline]
fn skip_value<const DOCUMENT: bool>(input: &[u8], remaining: u8) -> Option<&[u8]> {
    match input {
        [b'{', rest @ ..] => skip_container::<DOCUMENT>(rest, b'}', remaining.checked_sub(1)?),
        [b'[', rest @ ..] => skip_container::<DOCUMENT>(rest, b']', remaining.checked_sub(1)?),
        _ => match plain_cell(input) {
            Some((_, tail)) if !DOCUMENT || !matches!(tail.first(), Some(b'e' | b'E')) => {
                Some(tail)
            }
            _ if DOCUMENT => skip_scalar(input),
            _ => None,
        },
    }
}

fn skip_container<const DOCUMENT: bool>(input: &[u8], close: u8, remaining: u8) -> Option<&[u8]> {
    let mut rest = skip_spaces(input);
    if rest.first() == Some(&close) {
        return Some(&rest[1..]);
    }
    loop {
        if close == b'}' {
            let after_key = match plain_string(rest.strip_prefix(b"\"")?) {
                Some((_, tail)) => tail,
                None if DOCUMENT => skip_scalar(rest)?,
                None => return None,
            };
            rest = skip_spaces(skip_spaces(after_key).strip_prefix(b":")?);
        }
        let end = skip_value::<DOCUMENT>(rest, remaining)?;
        let (&delimiter, tail) = skip_spaces(end).split_first()?;
        if delimiter == close {
            return Some(tail);
        }
        if delimiter != b',' {
            return None;
        }
        // Require another key or value. Only the initial check above can
        // accept a closing delimiter before parsing an item.
        rest = skip_spaces(tail);
    }
}

/// Stage a row in scratch space until all its fields and its delimiter
/// have been checked. Return ranges relative to the original document so
/// the caller can retain them across a temporary reframe of the suffix.
/// A failed scan can leave a partial row in scratch.
pub(super) fn array_fields<'a, R>(
    bytes: &'a [u8],
    mut scratch: R,
    mut scan: impl FnMut(&mut R, &'a [u8]) -> Option<usize>,
    mut visit: impl FnMut(&mut R, std::ops::Range<usize>),
) -> Result<(), usize> {
    let input = bytes.trim_ascii_end();
    let mut rest = input.trim_ascii_start().strip_prefix(b"[").ok_or(0usize)?;
    let mut resume = 0;
    loop {
        rest = skip_spaces(rest);
        let used = scan(&mut scratch, rest).ok_or(resume)?;
        let start = input.len() - rest.len();
        match skip_spaces(&rest[used..]) {
            [b',', tail @ ..] => {
                visit(&mut scratch, start..start + used);
                resume = input.len() - tail.len() - 1;
                rest = tail;
            }
            [b']'] => {
                visit(&mut scratch, start..start + used);
                return Ok(());
            }
            _ => return Err(resume),
        }
    }
}

const SHORT_STRING_BYTES: usize = 12;

/// One lookup per byte for the common short ASCII names and values.
/// Stop at quotes, escapes, controls or the start of a UTF-8 sequence.
/// DEL is permitted in JSON.
const STRING_STOP: [bool; 256] = {
    let mut flags = [true; 256];
    let mut i = 32;
    while i < 128 {
        flags[i] = i == b'"' as usize || i == b'\\' as usize;
        i += 1;
    }
    flags
};

#[inline(always)]
pub(super) fn plain_string(text: &[u8]) -> Option<(&[u8], &[u8])> {
    for (i, &byte) in text.iter().take(SHORT_STRING_BYTES).enumerate() {
        if STRING_STOP[byte as usize] {
            return if byte == b'"' {
                Some((&text[..i], &text[i + 1..]))
            } else {
                long_string(text, i)
            };
        }
    }
    long_string(text, SHORT_STRING_BYTES)
}

#[inline(never)]
fn long_string(text: &[u8], mut start: usize) -> Option<(&[u8], &[u8])> {
    // Common short UTF-8 strings can finish in a single pass. Restrict
    // this to lead bytes for which every continuation byte in 80..BF is
    // legal. Leave E0 (overlong), ED (surrogates), four-byte code points
    // and any malformed sequences to the general validator below.
    while start < SHORT_STRING_BYTES {
        let byte = *text.get(start)?;
        if !STRING_STOP[byte as usize] {
            start += 1;
        } else if byte == b'"' {
            return Some((&text[..start], &text[start + 1..]));
        } else {
            start += match &text[start..] {
                [0xc2..=0xdf, 0x80..=0xbf, ..] => 2,
                [0xe1..=0xec | 0xee..=0xef, 0x80..=0xbf, 0x80..=0xbf, ..] => 3,
                _ => break,
            };
        }
    }
    let tail = text.get(start..)?;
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
        // The prefix ends at a code point boundary.
        std::str::from_utf8(&tail[..end]).ok()?;
        if tail[..end].iter().any(|&byte| byte < b' ') {
            return None;
        }
    }
    Some((&text[..start + end], &tail[end + 1..]))
}

/// Eighteen digits fit in i64. Delegate longer integers and bare -0 to
/// serde_json. A leading zero needs a delimiter or a decimal point.
/// Inline this loop so projections that discard numbers can drop the
/// accumulation and streamed records avoid a call per integer.
#[inline(always)]
fn plain_integer(bytes: &[u8]) -> Option<(i64, &[u8])> {
    if let [b'0', tail @ ..] = bytes {
        return Some((0, tail));
    }
    let negative = *bytes.first()? == b'-';
    let digits = &bytes[usize::from(negative)..];
    if !matches!(digits.first(), Some(b'1'..=b'9')) {
        return digits.starts_with(b"0.").then(|| (0, &digits[1..]));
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

/// Keep both integers exactly representable in binary64. A single division
/// then agrees with the normal decoder, including halfway cases. Use the
/// full parser when the significand or the scale needs more than 15 digits.
#[inline(never)]
fn decimal(mut value: u64, fraction: &[u8]) -> Option<(f64, &[u8])> {
    let mut scale = 1u64;
    for (i, &byte) in fraction.iter().enumerate() {
        if !byte.is_ascii_digit() {
            return (i != 0).then(|| (value as f64 / scale as f64, &fraction[i..]));
        }
        if i == 15 || value >= 100_000_000_000_000 {
            return None;
        }
        value = value * 10 + u64::from(byte - b'0');
        scale *= 10;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_prefix_stops_at_the_first_incomplete_member_or_interrupt() {
        let mut input = String::new();
        let mut ends = Vec::new();
        for member in [
            r#"{"k":{"t":[1,false,"λ,]",{}]},"n":47}"#,
            r#"[[],{},null,true,0.5]"#,
            "[[[[[[[[0]]]]]]]]",
            "-0.25",
            r#""text""#,
            "false",
        ] {
            input.push_str(member);
            input.push_str(" \t,");
            ends.push(input.len());
            input.push_str("\r\n");
        }
        input.push_str("null]");
        let bytes = input.as_bytes();
        for cut in 0..=bytes.len() {
            let mut n = 0;
            let rest = count_prefix(&bytes[..cut], || {
                n += 1;
                true
            });
            let expected = ends.partition_point(|&end| end <= cut);
            assert_eq!(n, expected, "cut {cut}");
            let used = ends[..expected].last().copied().unwrap_or(0);
            assert_eq!(rest, skip_spaces(&bytes[used..cut]), "cut {cut}");
        }
        assert_eq!(
            count_prefix(bytes, || false),
            skip_spaces(&bytes[ends[0]..])
        );
    }

    #[test]
    fn count_prefix_leaves_unsupported_or_malformed_nested_values_unconsumed() {
        for value in [
            r#"{"k":"\u0061"}"#,
            "[[[[[[[[[0]]]]]]]]]",
            r#"{"n":1e999}"#,
            "[1,]",
            r#"{"x":1,}"#,
            r#"{"x" 1}"#,
            "[true false]",
            "[0\x0b]",
            r#"{"t":[1,2}}"#,
            "[01]",
            "[12345678901234567890]",
        ] {
            let input = format!("[0], {value}, null]");
            let mut n = 0;
            let rest = count_prefix(input.as_bytes(), || {
                n += 1;
                true
            });
            assert_eq!(n, 1, "{value}");
            assert_eq!(rest, &input.as_bytes()[5..], "{value}");
        }
    }

    #[test]
    fn prefix_comparison_covers_every_byte_and_never_reads_past_input() {
        let bytes: Vec<_> = (0..=64).collect();
        for n in 0..=bytes.len() {
            let key = &bytes[..n];
            assert_eq!(consume_prefix(&bytes, key), Some(&bytes[n..]));
            assert_eq!(consume_prefix(key, key), Some(&[][..]));
            for i in 0..n {
                assert_eq!(consume_prefix(&bytes[..i], key), None);
                let mut changed = bytes.clone();
                changed[i] ^= 0x80;
                assert_eq!(consume_prefix(&changed, key), None);
            }
        }
    }

    #[test]
    fn short_decimals_match_the_full_decoder_bit_for_bit() {
        for token in [
            "0.0",
            "-0.0",
            "-0.25",
            "0.000000000000001",
            "0.999999999999999",
            "123456789.123456",
            "-99999999999999.9",
            "0.1",
            "1.00",
        ] {
            let input = format!(r#"{{"k":{token},"k":{token}}}"#);
            let Some((Some(Cell::Float(number)), used)) = object(input.as_bytes(), Some("k"))
            else {
                panic!("expected a compact decimal in {input}");
            };
            assert_eq!(used, input.len());
            let expected: f64 = serde_json::from_str(token).unwrap();
            assert_eq!(number.to_bits(), expected.to_bits(), "{token}");
        }
    }

    #[test]
    fn ambiguous_and_invalid_decimals_defer_to_the_full_decoder_even_when_ignored() {
        for token in [
            "0.0000000000000001",
            "99999999999999.99",
            "123456789012345678.1",
            "1.25e2",
            "-0",
            "00.1",
            "-00.0",
            "1.",
            "-0.",
            ".1",
            "1.2.3",
            "0.1e999",
        ] {
            let input = format!(r#"{{"key":1,"ignore":{token}}}"#);
            assert!(object(input.as_bytes(), Some("key")).is_none(), "{input}");
        }
    }
}
