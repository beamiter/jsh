//! Pull one member of a top-level JSON array from a buffered file.
//!
//! Validate complete elements before publishing them. Numeric projections
//! recognize flat records and counts can skip shallow nested values.
//! Keep framing state across reads to avoid rescanning split rows.
use super::{
    aggregate::StreamProjection, order::RecordOrder, readers::RowProjection, PipelineData, Value,
    MAX_OPEN_FILE_BYTES,
};
use crate::pipeline_data::{record_stream_failure, ValueStream};
use crate::value::{JsonRecordEnd, JsonValueInput, NumericValue};
use std::io::{self, BufRead};

/// Match the buffered stdin window for array files. A member larger than
/// this still works, up to the separate per-member byte limit.
pub(super) const BUFFER_BYTES: usize = 64 * 1024;

pub(super) fn rows(reader: impl BufRead + Send + 'static) -> PipelineData {
    PipelineData::Stream(Box::new(members(reader, None)))
}

pub(super) fn members(
    reader: impl BufRead,
    projection: Option<RowProjection>,
) -> impl Iterator<Item = Value> {
    let mut array = ArrayReader::new(reader);
    array.projection = projection;
    std::iter::from_fn(move || match array.read_member() {
        Ok(value) => value,
        Err(error) => {
            array.report(error);
            None
        }
    })
    .fuse()
}

/// Numeric consumers drain the array. Keep the usual framing and errors,
/// but fold runs of complete comma-terminated objects in one buffer borrow.
pub(super) fn reduce(
    reader: impl BufRead,
    projection: RowProjection,
    reducer: super::JsonReduction,
) -> Result<super::JsonReduction, i32> {
    let mut array = ArrayReader::new(reader);
    array.projection = Some(projection);
    let mut fold = ArrayFold {
        reducer,
        previous_window: 0,
    };
    loop {
        match array.read_or_retain(Some(&mut fold), |_| None) {
            Ok(Some(row)) => fold.reducer.push_projected(&row),
            Ok(None) => break,
            Err(error) => {
                array.report(error);
                break;
            }
        }
    }
    crate::pipeline_data::check_stream_completion()?;
    Ok(fold.reducer)
}

struct ArrayFold {
    reducer: super::JsonReduction,
    previous_window: usize,
}

impl ArrayFold {
    // On mixed inputs limit unsuccessful layout probes to one per
    // 4 KiB. A refill or a matched run lets us retry immediately.
    #[inline]
    fn should_probe(&self, projection: &RowProjection, window: &[u8]) -> bool {
        (window.starts_with(b"{")
            || matches!(projection, RowProjection::Reduce(StreamProjection::Count)))
            && (window.len() > self.previous_window || self.previous_window - window.len() >= 4096)
    }

    fn consume(&mut self, projection: &RowProjection, window: &[u8], element: &mut usize) -> usize {
        let rest = match projection {
            RowProjection::Reduce(plan) => {
                let mut push = self.reducer.number_sink();
                plan.visitor().array_rows(window, |n| {
                    *element += 1;
                    push(n.map(NumericValue::Int));
                    crate::signal::pending_status().is_none()
                })
            }
            RowProjection::Columns(plan) => plan.fold_integer_rows(
                window,
                JsonRecordEnd::Comma,
                element,
                self.reducer.number_sink(),
            ),
            RowProjection::Filter(test) => {
                test.fold_integer_rows(window, JsonRecordEnd::Comma, element, &mut self.reducer)
            }
        };
        let used = window.len() - rest.len();
        self.previous_window = if used == 0 { window.len() } else { 0 };
        used
    }
}

pub(super) fn ordered_rows(
    reader: impl BufRead + Send + 'static,
    mut order: RecordOrder,
) -> PipelineData {
    let rows = std::iter::once_with(move || {
        let mut array = ArrayReader::new(reader);
        loop {
            let member = array.read_or_retain(None, |window| {
                order.compact_member(window, |used| delimiter(window, used))
            });
            match member {
                Ok(Some(row)) => order.push_row(row),
                Ok(None) => return order.finish_json(),
                Err(error) => {
                    array.report(error);
                    return Box::new(std::iter::empty()) as ValueStream;
                }
            }
        }
    });
    PipelineData::Stream(Box::new(rows.flatten()))
}

/// Field completion can inspect a bounded sample with the same framing
/// rules, without validating or allocating the rest of the document.
pub(crate) fn first_json_member(sample: &[u8]) -> Option<Value> {
    ArrayReader::new(sample).read_member().ok().flatten()
}

struct ArrayReader<R> {
    reader: R,
    projection: Option<RowProjection>,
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

fn delimiter(bytes: &[u8], used: usize) -> Option<usize> {
    let end = used + whitespace(&bytes[used..]);
    matches!(bytes.get(end), Some(b',' | b']')).then_some(end)
}

/// Most rows fit in the current buffer. Let the decoder find their end while
/// decoding them, avoiding a separate framing scan. A successful parse
/// alone is insufficient: "12" at a buffer boundary might start "123".
/// Never consume input on a miss. The incremental scanner below handles
/// split members and preserves the diagnostics for malformed framing.
fn buffered_member(
    bytes: &[u8],
    projection: Option<&RowProjection>,
) -> Option<(Option<Value>, usize)> {
    let (value, offset) = if let Some(projection) = projection {
        projection.decode_prefix(bytes)?
    } else {
        let mut parser = serde_json::Deserializer::from_slice(bytes).into_iter::<JsonValueInput>();
        let JsonValueInput(value) = parser.next()?.ok()?;
        (Some(value), parser.byte_offset())
    };
    Some((value, delimiter(bytes, offset)?))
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

    fn report(&self, error: io::Error) {
        if crate::signal::pending_status().is_none() {
            record_stream_failure(format!(
                "from-json: array element {}: {error}",
                self.element.max(1)
            ));
        }
    }

    fn read_member(&mut self) -> io::Result<Option<Value>> {
        // Validate and commit a complete member before switching a strict
        // get to its column projection. A split delimiter may require a retry.
        if let Some(RowProjection::Columns(mut plan)) = self
            .projection
            .take_if(|projection| projection.needs_record())
        {
            while let Some(row) = self.read_or_retain(None, |window| {
                delimiter(window, plan.rejected_prefix(window)?)
            })? {
                if let Some(first) = plan.first_record(row) {
                    self.projection = Some(RowProjection::Columns(plan));
                    return Ok(Some(first));
                }
            }
            return Ok(None);
        }
        self.next_member()
    }

    fn next_member(&mut self) -> io::Result<Option<Value>> {
        self.read_or_retain(None, |_| None)
    }

    /// An ordered reader can retain a validated slice without building a
    /// row. Ordinary projections and unprojected reads never retain bytes.
    fn read_or_retain(
        &mut self,
        mut fold: Option<&mut ArrayFold>,
        mut retain: impl FnMut(&[u8]) -> Option<usize>,
    ) -> io::Result<Option<Value>> {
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
            let window = &member[..member.len().min(BUFFER_BYTES).min(MAX_OPEN_FILE_BYTES + 1)];
            // On compact objects the scanner finds the member end as
            // it validates the fields. A split delimiter still needs framing.
            if let Some(projection) = &mut self.projection {
                if let Some(fold) = fold
                    .as_deref_mut()
                    .filter(|f| f.should_probe(projection, window))
                {
                    let used = fold.consume(projection, window, &mut self.element);
                    if used != 0 {
                        self.reader.consume(spaces + used);
                        continue;
                    }
                }
                if let Some((value, used)) = projection.compact_prefix(window) {
                    let end = used + whitespace(&window[used..]);
                    if let Some(delimiter @ (b',' | b']')) = window.get(end) {
                        self.closed = *delimiter == b']';
                        self.reader.consume(spaces + end + 1);
                        if value.is_some() {
                            return Ok(value);
                        }
                        if !self.closed {
                            self.element += 1;
                        }
                        continue;
                    }
                }
            } else if let Some(end) = retain(window) {
                self.closed = window[end] == b']';
                self.reader.consume(spaces + end + 1);
                if !self.closed {
                    self.element += 1;
                }
                continue;
            }
            let cell = if let Some((value, end)) = buffered_member(window, self.projection.as_ref())
            {
                self.closed = member[end] == b']';
                self.reader.consume(spaces + end + 1);
                value
            } else {
                self.reader.consume(spaces);
                self.read_split_member()?
            };
            if cell.is_some() {
                return Ok(cell);
            }
            // A rejected row still counts for source error locations.
            if !self.closed {
                self.element += 1;
            }
        }
    }

    fn read_split_member(&mut self) -> io::Result<Option<Value>> {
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
                // A row spanning buffers can still avoid materializing a
                // record. Retry only after a refill, and use the ordinary
                // decoder on any miss to preserve syntax diagnostics.
                if !self.partial.is_empty() {
                    if let Some((value, used)) =
                        self.projection.as_ref().and_then(|p| p.decode_prefix(item))
                    {
                        if used + whitespace(&item[used..]) == item.len() {
                            self.reader.consume(end + 1);
                            return Ok(value);
                        }
                    }
                }
                let JsonValueInput(value) = serde_json::from_slice(item).map_err(invalid)?;
                self.reader.consume(end + 1);
                return Ok(match &self.projection {
                    Some(projection) => projection.project(&value),
                    None => Some(value),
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
    fn rejected_compact_rows_count_towards_split_diagnostics() {
        let input = br#"[{"n":0},{"n":3,"n":1},{"n":2}  ,{"n":0},{"n":4}{}]"#;
        for size in 1..=input.len() {
            let mut reader = ArrayReader::new(BufReader::with_capacity(size, input.as_slice()));
            let filter = crate::value_builtins::FieldComparison::new("n", "-gt", "1").unwrap();
            reader.projection = Some(RowProjection::Filter(Box::new(filter)));
            assert_eq!(reader.read_member().unwrap(), Some(Value::Int(2)));
            assert_eq!(reader.element, 3);
            assert!(reader.read_member().is_err(), "chunk size {size}");
            assert_eq!(reader.element, 5);
        }
    }

    #[test]
    fn split_projections_match_complete_records_and_diagnostics() {
        for input in [
            r#"[{"n":2,"n":-13},{"n":0,"s":"λ"} ,{"n":true},{"n":"4.5"}]"#,
            r#"[{"n":1}{"n":2}]"#,
            r#"[{"n":1,"other":1e999}]"#,
            r#"[{"n":1,"other":"\uD800"}]"#,
            r#"[{"n":1},]"#,
        ] {
            for size in 1..=input.len() {
                let mut plain = ArrayReader::new(input.as_bytes());
                let mut fast = ArrayReader::new(BufReader::with_capacity(size, input.as_bytes()));
                fast.projection = Some(RowProjection::Reduce(
                    crate::value_builtins::aggregate::StreamProjection::Field("n".to_owned()),
                ));
                loop {
                    let expected = plain
                        .read_member()
                        .map(|row| {
                            row.and_then(|row| fast.projection.as_ref().unwrap().project(&row))
                        })
                        .map_err(|e| e.to_string());
                    let actual = fast.read_member().map_err(|e| e.to_string());
                    assert_eq!(actual, expected, "{input}, chunk size {size}");
                    if !matches!(actual, Ok(Some(_))) {
                        break;
                    }
                }
            }
        }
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
