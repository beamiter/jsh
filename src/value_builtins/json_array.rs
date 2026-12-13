//! Pull one member of a top-level JSON array from a buffered file.
//!
//! Only the outer delimiters are ours. serde_json validates each complete
//! element, including numbers, UTF-8, nested syntax and escapes. Keeping the
//! framing state across reads avoids repeatedly parsing a large partial row.
use super::{PipelineData, Value, MAX_OPEN_FILE_BYTES};
use crate::pipeline_data::record_stream_failure;
use crate::value::JsonValueInput;
use std::io::{self, BufRead};

pub(super) fn rows(reader: impl BufRead + Send + 'static) -> PipelineData {
    let mut array = ArrayReader::new(reader);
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
    partial: Vec<u8>,
    element: usize,
    closed: bool,
}

fn invalid(message: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl<R: BufRead> ArrayReader<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            partial: Vec::new(),
            element: 0,
            closed: false,
        }
    }

    fn peek_nonblank(&mut self) -> io::Result<Option<u8>> {
        loop {
            if crate::signal::pending_status().is_some() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let bytes = self.reader.fill_buf()?;
            if bytes.is_empty() {
                return Ok(None);
            }
            let spaces = bytes
                .iter()
                .take_while(|b| matches!(b, b' ' | b'\r' | b'\t' | b'\n'))
                .count();
            let next = bytes.get(spaces).copied();
            self.reader.consume(spaces);
            if next.is_some() {
                return Ok(next);
            }
        }
    }

    fn finish(&mut self) -> io::Result<Option<Value>> {
        if self.peek_nonblank()?.is_some() {
            return Err(invalid("trailing data after array"));
        }
        Ok(None)
    }

    fn read_member(&mut self) -> io::Result<Option<Value>> {
        if self.closed {
            return self.finish();
        }
        if self.element == 0 {
            if self.peek_nonblank()? != Some(b'[') {
                return Err(invalid("expected a top-level JSON array"));
            }
            self.reader.consume(1);
        }
        self.element += 1;
        match self.peek_nonblank()? {
            Some(b']') if self.element == 1 => {
                self.reader.consume(1);
                self.closed = true;
                return self.finish();
            }
            Some(b']') => return Err(invalid("trailing comma in array")),
            Some(b',') => return Err(invalid("missing value before comma")),
            None => return Err(invalid("unexpected EOF in array")),
            _ => {}
        }
        self.partial.clear();
        let mut depth = 0usize;
        let mut quoted = false;
        let mut escaped = false;
        loop {
            if crate::signal::pending_status().is_some() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let bytes = self.reader.fill_buf()?;
            if bytes.is_empty() {
                return Err(invalid("unexpected EOF, expected ',' or ']' after value"));
            }
            let end = bytes.iter().position(|byte| {
                match byte {
                    _ if escaped => escaped = false,
                    b'\\' if quoted => escaped = true,
                    b'"' => quoted = !quoted,
                    _ if quoted => {}
                    b',' | b']' if depth == 0 => return true,
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => depth = depth.saturating_sub(1),
                    _ => {}
                }
                false
            });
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
                let JsonValueInput(value) = serde_json::from_slice(item).map_err(invalid)?;
                self.reader.consume(end + 1);
                return Ok(Some(value));
            }
            self.partial.extend_from_slice(bytes);
            self.reader.consume(len);
        }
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
}
