//! Pull one member of a top-level JSON array from a buffered file.
//!
//! Only the outer delimiters are ours. serde_json validates each complete
//! element, including numbers, UTF-8, nested syntax and escapes. Keeping the
//! framing state across reads avoids repeatedly parsing a large partial row.
use super::{aggregate::StreamProjection, PipelineData, Value, MAX_OPEN_FILE_BYTES};
use crate::pipeline_data::record_stream_failure;
use crate::value::JsonValueInput;
use std::io::{self, BufRead};

/// Match the buffered stdin window for array files. A member larger than
/// this still works, up to the separate per-member byte limit.
pub(super) const BUFFER_BYTES: usize = 64 * 1024;

pub(super) fn rows(reader: impl BufRead + Send + 'static) -> PipelineData {
    array_rows(reader, None)
}

pub(super) fn projected_rows(
    reader: impl BufRead + Send + 'static,
    projection: StreamProjection,
) -> PipelineData {
    array_rows(reader, Some(projection))
}

fn array_rows(
    reader: impl BufRead + Send + 'static,
    projection: Option<StreamProjection>,
) -> PipelineData {
    let mut array = ArrayReader::new(reader);
    array.projection = projection;
    let members = std::iter::from_fn(move || match array.read_member() {
        Ok(value) => value,
        Err(error) => {
            if crate::signal::pending_status().is_none() {
                record_stream_failure(format!(
                    "from-json: array element {}: {error}",
                    array.element.max(1)
                ));
            }
            None
        }
    });
    PipelineData::Stream(Box::new(members.fuse()))
}

/// Field completion can inspect a bounded sample with the same framing
/// rules, without validating or allocating the rest of the document.
pub(crate) fn first_json_member(sample: &[u8]) -> Option<Value> {
    ArrayReader::new(sample).read_member().ok().flatten()
}

struct ArrayReader<R> {
    reader: R,
    projection: Option<StreamProjection>,
    partial: Vec<u8>,
    element: usize,
    closed: bool,
}

fn invalid(message: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn whitespace(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .take_while(|b| matches!(b, b' ' | b'\r' | b'\t' | b'\n'))
        .count()
}

/// Most rows fit in the current buffer. Let serde find their end while
/// decoding them, avoiding a separate framing scan. A successful parse
/// alone is insufficient: "12" at a buffer boundary might start "123".
/// Never consume input on a miss. The incremental scanner below handles
/// split members and preserves the diagnostics for malformed framing.
fn buffered_member(bytes: &[u8], projection: Option<&StreamProjection>) -> Option<(Value, usize)> {
    let (value, offset) = if let Some(projection) = projection {
        projection.decode_prefix(bytes)?
    } else {
        let mut parser = serde_json::Deserializer::from_slice(bytes).into_iter::<JsonValueInput>();
        let JsonValueInput(value) = parser.next()?.ok()?;
        (value, parser.byte_offset())
    };
    let end = offset + whitespace(&bytes[offset..]);
    matches!(bytes.get(end), Some(b',' | b']')).then_some((value, end))
}

impl<R: BufRead> ArrayReader<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            projection: None,
            partial: Vec::new(),
            element: 0,
            closed: false,
        }
    }

    fn read_member(&mut self) -> io::Result<Option<Value>> {
        let mut opening = self.element == 0;
        if !self.closed {
            self.element += 1;
        }
        // Keep leading whitespace and the member in a single buffer borrow.
        // Empty arrays and trailing data are checked only when pulled.
        loop {
            if crate::signal::pending_status().is_some() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let bytes = self.reader.fill_buf()?;
            if bytes.is_empty() {
                return if self.closed {
                    Ok(None)
                } else if opening {
                    Err(invalid("expected a top-level JSON array"))
                } else {
                    Err(invalid("unexpected EOF in array"))
                };
            }
            let spaces = whitespace(bytes);
            let member = &bytes[spaces..];
            let Some(&next) = member.first() else {
                self.reader.consume(spaces);
                continue;
            };
            if opening {
                if next != b'[' {
                    self.reader.consume(spaces);
                    return Err(invalid("expected a top-level JSON array"));
                }
                opening = false;
                self.reader.consume(spaces + 1);
                continue;
            }
            if self.closed {
                self.reader.consume(spaces);
                return Err(invalid("trailing data after array"));
            }
            match next {
                b']' if self.element == 1 => {
                    self.reader.consume(spaces + 1);
                    self.closed = true;
                    continue;
                }
                b']' | b',' => {
                    self.reader.consume(spaces);
                    return Err(invalid(if next == b']' {
                        "trailing comma in array"
                    } else {
                        "missing value before comma"
                    }));
                }
                _ => {}
            }
            if member.len() >= 2 {
                // Bound speculative work even when a Cursor exposes a
                // whole document. Never retry the fast path after refill.
                let window = &member[..member.len().min(BUFFER_BYTES).min(MAX_OPEN_FILE_BYTES + 1)];
                if let Some((value, end)) = buffered_member(window, self.projection.as_ref()) {
                    self.closed = member[end] == b']';
                    self.reader.consume(spaces + end + 1);
                    return Ok(Some(value));
                }
            }
            self.reader.consume(spaces);
            return self.read_split_member().map(Some);
        }
    }

    fn read_split_member(&mut self) -> io::Result<Value> {
        self.partial.clear();
        let mut frame = MemberFrame::default();
        loop {
            if crate::signal::pending_status().is_some() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let bytes = self.reader.fill_buf()?;
            if bytes.is_empty() {
                return Err(invalid("unexpected EOF, expected ',' or ']' after value"));
            }
            let end = frame.scan(bytes);
            let len = end.unwrap_or(bytes.len());
            if len > MAX_OPEN_FILE_BYTES - self.partial.len() {
                return Err(invalid(format!(
                    "exceeds the {MAX_OPEN_FILE_BYTES} byte limit"
                )));
            }
            if let Some(end) = end {
                self.closed = bytes[end] == b']';
                let item = if self.partial.is_empty() {
                    &bytes[..end]
                } else {
                    self.partial.extend_from_slice(&bytes[..end]);
                    self.partial.as_slice()
                };
                // A split row or failed fast parse goes through the ordinary
                // decoder first, preserving the exact syntax diagnostics.
                let JsonValueInput(value) = serde_json::from_slice(item).map_err(invalid)?;
                self.reader.consume(end + 1);
                return Ok(match &self.projection {
                    Some(projection) => projection.project(&value),
                    None => value,
                });
            }
            self.partial.extend_from_slice(bytes);
            self.reader.consume(len);
        }
    }
}

#[derive(Default)]
struct MemberFrame {
    depth: usize,
    quoted: bool,
    escaped: bool,
}

impl MemberFrame {
    /// Skip long string spans in split members. A trailing backslash
    /// protects exactly one byte in the next buffer. serde_json still
    /// checks escape sequences, Unicode and nesting on the complete row.
    fn scan(&mut self, bytes: &[u8]) -> Option<usize> {
        let mut i = 0;
        while i < bytes.len() {
            if self.escaped {
                self.escaped = false;
            } else if self.quoted {
                i += memchr::memchr2(b'"', b'\\', &bytes[i..])?;
                if bytes[i] == b'\\' {
                    self.escaped = true;
                } else {
                    self.quoted = false;
                }
            } else {
                match bytes[i] {
                    b'"' => self.quoted = true,
                    b',' | b']' if self.depth == 0 => return Some(i),
                    b'{' | b'[' => self.depth += 1,
                    b'}' | b']' => self.depth = self.depth.saturating_sub(1),
                    _ => {}
                }
            }
            i += 1;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufReader;

    #[test]
    fn framing_works_at_every_buffer_boundary() {
        let input = r#" [true,-123.456e-10,"],{\\\"x",{"b":[1,{"c":"λ,]"}]},"\\",null,[]] "#;
        let expected = serde_json::from_str::<serde_json::Value>(input).unwrap();
        for size in 1..=input.len() {
            let mut reader = ArrayReader::new(BufReader::with_capacity(size, input.as_bytes()));
            let mut items = Vec::new();
            while let Some(value) = reader.read_member().unwrap() {
                items.push(value.to_json());
            }
            assert_eq!(
                expected,
                serde_json::Value::Array(items),
                "chunk size {size}"
            );
        }
    }

    #[test]
    fn buffered_values_require_an_outer_delimiter_and_leave_the_tail_unread() {
        for incomplete in [
            b"12".as_slice(),
            b"12 ",
            b"12e+",
            b"true false,",
            b"{}{}]",
            b"[]",
        ] {
            assert!(
                buffered_member(incomplete, None).is_none(),
                "{incomplete:?}"
            );
        }
        let mut reader = ArrayReader::new(&b"[12e+2 \t, {\"k\": [\"],\", 2]} \n]tail"[..]);
        assert_eq!(reader.read_member().unwrap(), Some(Value::Float(1200.0)));
        assert_eq!(reader.reader, b" {\"k\": [\"],\", 2]} \n]tail");
        let second = reader.read_member().unwrap().unwrap();
        assert_eq!(second.to_json(), serde_json::json!({"k": ["],", 2]}));
        assert_eq!(reader.reader, b"tail");
        assert_eq!(
            reader.read_member().unwrap_err().to_string(),
            "trailing data after array"
        );
    }

    #[test]
    fn malformed_members_have_the_same_errors_as_bytewise_input() {
        for input in [
            b"[0, 1 2]".as_slice(),
            b"[0, trueX]",
            b"[0, \"\\uD800\"]",
            b"[0, {\"k\": \"\xff\"}]",
            b"[0, [1,2]{}]",
            b"[0, 1e999]",
            b"[0, \"unterminated]",
        ] {
            let error = |size| {
                let mut reader = ArrayReader::new(BufReader::with_capacity(size, input));
                assert_eq!(reader.read_member().unwrap(), Some(Value::Int(0)));
                let error = reader.read_member().unwrap_err();
                assert_eq!(reader.element, 2);
                error.to_string()
            };
            let expected = error(1);
            for size in 2..=input.len() {
                assert_eq!(error(size), expected, "{input:?}, chunk size {size}");
            }
        }
    }

    #[test]
    fn long_member_survives_bounded_lookahead_and_many_refills() {
        let payload = "λ,]\\\"".repeat(24_000);
        let input = serde_json::to_vec(&serde_json::json!([payload, 42])).unwrap();
        for size in [8192, BUFFER_BYTES, input.len()] {
            let mut reader = ArrayReader::new(BufReader::with_capacity(size, input.as_slice()));
            assert_eq!(
                reader.read_member().unwrap(),
                Some(Value::String(payload.clone()))
            );
            assert_eq!(reader.read_member().unwrap(), Some(Value::Int(42)));
            assert_eq!(reader.read_member().unwrap(), None);
        }
    }
}
