//! Lossless payloads for private pipes between value builtins.

use super::PipelineData;
use crate::value::{ClosureData, Value};
use indexmap::IndexMap;
use std::collections::HashMap;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::sync::Arc;

pub(super) const MAX_WIRE_BYTES: usize = 64 * 1024 * 1024;
const MAX_WIRE_ITEMS: usize = 1_000_000;
const MAX_WIRE_DEPTH: usize = 64;

const HEADER: [u8; 4] = *b"JVP\x01";
const EMPTY: u8 = 0;
const BYTES: u8 = 1;
const VALUES: u8 = 2;

const NULL: u8 = 0;
const FALSE: u8 = 1;
const TRUE: u8 = 2;
const INT: u8 = 3;
const FLOAT: u8 = 4;
const STRING: u8 = 5;
const LIST: u8 = 6;
const RECORD: u8 = 7;
const BINARY: u8 = 8;
const CLOSURE: u8 = 9;

pub(super) fn encode(
    payload: &PipelineData,
    writer: impl Write,
    row_limit: Option<usize>,
) -> io::Result<()> {
    let mut encoder = Encoder::new(writer)?;
    match payload {
        PipelineData::Empty => encoder.write(&[EMPTY])?,
        PipelineData::Bytes(bytes) => {
            encoder.write(&[BYTES])?;
            encoder.blob(bytes)?;
        }
        PipelineData::Values(values) => {
            encoder.write(&[VALUES])?;
            let limit = row_limit.unwrap_or(values.len()).min(values.len());
            encoder.values(&values[..limit], 0)?;
        }
        PipelineData::Stream(_) | PipelineData::DeferredValues(_) => {
            return Err(invalid_data("cannot encode an undrained stream"));
        }
    }
    encoder.writer.flush()
}

/// Write a sequence whose length is known without collecting the values.
pub(super) fn encode_counted_values(
    mut values: impl Iterator<Item = Value>,
    count: usize,
    writer: impl Write,
) -> io::Result<()> {
    let mut encoder = Encoder::new(writer)?;
    encoder.write(&[VALUES])?;
    encoder.count(count)?;
    for _ in 0..count {
        if crate::signal::pending_status().is_some() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let value = values
            .next()
            .ok_or_else(|| invalid_data("typed pipe sequence ended before its row count"))?;
        encoder.value(&value, 0)?;
    }
    encoder.writer.flush()
}

pub(super) fn decode(reader: impl Read, row_limit: Option<usize>) -> io::Result<PipelineData> {
    let mut decoder = Decoder {
        // Allow one extra byte to detect a malformed trailing suffix.
        reader: BufReader::new(reader.take(MAX_WIRE_BYTES as u64 + 1)),
        budget: Budget::new(),
    };
    if decoder.read::<4>()? != HEADER {
        return Err(invalid_data("unrecognized typed pipe payload header"));
    }
    let [tag] = decoder.read()?;
    let payload = match tag {
        EMPTY => PipelineData::Empty,
        BYTES => PipelineData::Bytes(decoder.blob()?),
        VALUES => PipelineData::Values(decoder.values(0, row_limit)?),
        _ => return Err(invalid_data("unrecognized typed pipe payload tag")),
    };
    match decoder.reader.read_exact(&mut [0]) {
        Ok(()) => Err(invalid_data("trailing bytes in typed pipe payload")),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(payload),
        Err(error) => Err(error),
    }
}

fn invalid_data(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn check_depth(depth: usize) -> io::Result<()> {
    if depth > MAX_WIRE_DEPTH {
        return Err(invalid_data("typed pipe payload exceeds the nesting limit"));
    }
    Ok(())
}

struct Budget {
    bytes: usize,
    items: usize,
}

impl Budget {
    fn new() -> Self {
        Self {
            bytes: MAX_WIRE_BYTES,
            items: MAX_WIRE_ITEMS,
        }
    }

    fn take_bytes(&mut self, count: usize) -> io::Result<()> {
        self.bytes = self
            .bytes
            .checked_sub(count)
            .ok_or_else(|| invalid_data("typed pipe payload exceeds the byte limit"))?;
        Ok(())
    }

    fn take_items(&mut self, count: usize) -> io::Result<()> {
        self.items = self
            .items
            .checked_sub(count)
            .ok_or_else(|| invalid_data("typed pipe payload exceeds the item limit"))?;
        Ok(())
    }
}

struct Encoder<W> {
    writer: W,
    budget: Budget,
}

impl<W: Write> Encoder<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.budget.take_bytes(bytes.len())?;
        self.writer.write_all(bytes)
    }

    fn length(&mut self, length: usize) -> io::Result<()> {
        let length = u32::try_from(length)
            .map_err(|_| invalid_data("typed pipe field exceeds the length limit"))?;
        self.write(&length.to_le_bytes())
    }

    fn count(&mut self, count: usize) -> io::Result<()> {
        self.budget.take_items(count)?;
        self.length(count)
    }

    fn blob(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.length(bytes.len())?;
        self.write(bytes)
    }

    fn values(&mut self, values: &[Value], depth: usize) -> io::Result<()> {
        self.count(values.len())?;
        for value in values {
            self.value(value, depth)?;
        }
        Ok(())
    }

    fn value(&mut self, value: &Value, depth: usize) -> io::Result<()> {
        check_depth(depth)?;
        match value {
            Value::Null => self.write(&[NULL]),
            Value::Bool(false) => self.write(&[FALSE]),
            Value::Bool(true) => self.write(&[TRUE]),
            Value::Int(number) => {
                self.write(&[INT])?;
                self.write(&number.to_le_bytes())
            }
            Value::Float(number) => {
                self.write(&[FLOAT])?;
                self.write(&number.to_bits().to_le_bytes())
            }
            Value::String(text) => {
                self.write(&[STRING])?;
                self.blob(text.as_bytes())
            }
            Value::List(values) => {
                self.write(&[LIST])?;
                self.values(values, depth + 1)
            }
            Value::Record(fields) => {
                self.write(&[RECORD])?;
                self.count(fields.len())?;
                for (key, value) in fields {
                    self.blob(key.as_bytes())?;
                    self.value(value, depth + 1)?;
                }
                Ok(())
            }
            Value::Binary(bytes) => {
                self.write(&[BINARY])?;
                self.blob(bytes)
            }
            Value::Closure(closure) => {
                self.write(&[CLOSURE])?;
                self.count(closure.params.len())?;
                for parameter in &closure.params {
                    self.blob(parameter.as_bytes())?;
                }
                self.blob(closure.body_src.as_bytes())?;
                self.count(closure.captured.len())?;
                for (key, value) in &closure.captured {
                    self.blob(key.as_bytes())?;
                    self.value(value, depth + 1)?;
                }
                Ok(())
            }
        }
    }
}

impl<W: Write> Encoder<BufWriter<W>> {
    fn new(writer: W) -> io::Result<Self> {
        let mut encoder = Self {
            writer: BufWriter::new(writer),
            budget: Budget::new(),
        };
        encoder.write(&HEADER)?;
        Ok(encoder)
    }
}

struct Decoder<R> {
    reader: R,
    budget: Budget,
}

impl<R: Read> Decoder<R> {
    fn read<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        self.budget.take_bytes(N)?;
        let mut bytes = [0; N];
        self.reader.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    fn length(&mut self) -> io::Result<usize> {
        Ok(u32::from_le_bytes(self.read()?) as usize)
    }

    fn count(&mut self) -> io::Result<usize> {
        let count = self.length()?;
        self.budget.take_items(count)?;
        Ok(count)
    }

    fn blob(&mut self) -> io::Result<Vec<u8>> {
        let len = self.length()?;
        self.budget.take_bytes(len)?;
        // Grow from bytes actually received, even for a forged length field.
        let mut bytes = Vec::new();
        crate::io_guard::read_prefix(&mut self.reader, &mut bytes, len)?;
        if bytes.len() != len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated bytes in typed pipe payload",
            ));
        }
        Ok(bytes)
    }

    fn string(&mut self) -> io::Result<String> {
        String::from_utf8(self.blob()?).map_err(|_| invalid_data("invalid typed pipe UTF-8"))
    }

    fn values(&mut self, depth: usize, row_limit: Option<usize>) -> io::Result<Vec<Value>> {
        let count = self.count()?;
        let retained = row_limit.unwrap_or(count).min(count);
        let values = (0..retained)
            .map(|_| self.value(depth))
            .collect::<io::Result<_>>()?;
        // Validate the whole frame, including rows the consumer will drop.
        for _ in retained..count {
            self.value(depth)?;
        }
        Ok(values)
    }

    fn value(&mut self, depth: usize) -> io::Result<Value> {
        check_depth(depth)?;
        let [tag] = self.read()?;
        Ok(match tag {
            NULL => Value::Null,
            FALSE => Value::Bool(false),
            TRUE => Value::Bool(true),
            INT => Value::Int(i64::from_le_bytes(self.read()?)),
            FLOAT => Value::Float(f64::from_bits(u64::from_le_bytes(self.read()?))),
            STRING => Value::String(self.string()?),
            LIST => Value::List(self.values(depth + 1, None)?),
            RECORD => {
                let mut fields = IndexMap::new();
                for _ in 0..self.count()? {
                    let key = self.string()?;
                    let value = self.value(depth + 1)?;
                    if fields.insert(key, value).is_some() {
                        return Err(invalid_data("duplicate record field in typed pipe payload"));
                    }
                }
                Value::Record(fields)
            }
            BINARY => Value::Binary(self.blob()?),
            CLOSURE => {
                let params = (0..self.count()?)
                    .map(|_| self.string())
                    .collect::<Result<_, _>>()?;
                let body_src = self.string()?;
                let mut captured = HashMap::new();
                for _ in 0..self.count()? {
                    let key = self.string()?;
                    let value = self.value(depth + 1)?;
                    if captured.insert(key, value).is_some() {
                        return Err(invalid_data(
                            "duplicate closure capture in typed pipe payload",
                        ));
                    }
                }
                Value::Closure(Arc::new(ClosureData {
                    params,
                    body_src,
                    captured,
                }))
            }
            _ => return Err(invalid_data("unrecognized typed pipe value tag")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(data: PipelineData) -> PipelineData {
        let mut wire = Vec::new();
        encode(&data, &mut wire, None).unwrap();
        decode(wire.as_slice(), None).unwrap()
    }

    #[test]
    fn decoding_a_prefix_validates_the_discarded_rows() {
        let data = PipelineData::Values(vec![Value::Int(3), Value::Null]);
        let mut wire = Vec::new();
        encode(&data, &mut wire, None).unwrap();
        let decoded = decode(wire.as_slice(), Some(1)).unwrap();
        assert!(matches!(decoded, PipelineData::Values(values) if values == [Value::Int(3)]));
        *wire.last_mut().unwrap() = 255;
        assert_eq!(
            decode(wire.as_slice(), Some(1)).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn preserves_empty_bytes_and_values_as_distinct_variants() {
        assert!(matches!(
            round_trip(PipelineData::Empty),
            PipelineData::Empty
        ));
        assert!(
            matches!(round_trip(PipelineData::Bytes(vec![])), PipelineData::Bytes(bytes) if bytes.is_empty())
        );
        assert!(
            matches!(round_trip(PipelineData::Values(vec![])), PipelineData::Values(values) if values.is_empty())
        );
        let bytes = vec![0, 0xff, b'[', b']'];
        assert!(
            matches!(round_trip(PipelineData::Bytes(bytes.clone())), PipelineData::Bytes(output) if output == bytes)
        );
    }

    #[test]
    fn preserves_native_values_nested_order_and_float_bits() {
        let floats = [
            -0.0,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::from_bits(0x7ff8_0000_0000_0042),
        ];
        let nested = Value::Record(IndexMap::from([
            ("wide".into(), Value::Int(i64::MIN)),
            ("μ".into(), Value::String("true\n🙂".into())),
            ("opaque".into(), Value::Binary(vec![0, 0xff])),
        ]));
        let data = PipelineData::Values(vec![
            Value::Null,
            Value::Bool(false),
            Value::Bool(true),
            nested.clone(),
            Value::List(floats.into_iter().map(Value::Float).collect()),
            Value::Closure(Arc::new(ClosureData {
                params: vec!["z".into(), "a".into()],
                body_src: "echo $z $a".into(),
                captured: HashMap::from([("ordered".into(), nested.clone())]),
            })),
        ]);
        let PipelineData::Values(decoded) = round_trip(data) else {
            panic!("expected values");
        };
        assert_eq!(
            decoded[..4],
            [
                Value::Null,
                Value::Bool(false),
                Value::Bool(true),
                nested.clone()
            ]
        );
        let Value::List(numbers) = &decoded[4] else {
            panic!("expected a list");
        };
        assert_eq!(numbers.len(), floats.len());
        for (actual, expected) in numbers.iter().zip(floats) {
            assert!(
                matches!(actual, Value::Float(number) if number.to_bits() == expected.to_bits())
            );
        }
        let Value::Closure(closure) = &decoded[5] else {
            panic!("expected a closure");
        };
        assert_eq!(closure.params, ["z", "a"]);
        assert_eq!(closure.body_src, "echo $z $a");
        assert_eq!(closure.captured.get("ordered"), Some(&nested));
    }

    #[test]
    fn rejects_truncation_unknown_tags_trailing_bytes_and_invalid_utf8() {
        let invalid_utf8 = [VALUES, 1, 0, 0, 0, STRING, 1, 0, 0, 0, 0xff];
        let invalid_value = [VALUES, 1, 0, 0, 0, 0xff];
        for tail in [&[EMPTY, 0][..], &[0xff], &invalid_utf8, &invalid_value] {
            let wire = [HEADER.as_slice(), tail].concat();
            assert_eq!(
                decode(wire.as_slice(), None).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        let short_blob = [HEADER.as_slice(), &[BYTES, 2, 0, 0, 0, 1]].concat();
        assert_eq!(
            decode(short_blob.as_slice(), None).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn rejects_duplicate_fields_and_captures() {
        let fields = [2, 0, 0, 0, 1, 0, 0, 0, b'k', NULL, 1, 0, 0, 0, b'k', NULL];
        let prefix = [HEADER.as_slice(), &[VALUES, 1, 0, 0, 0]].concat();
        let record = [prefix.as_slice(), &[RECORD], &fields].concat();
        let closure = [
            prefix.as_slice(),
            &[CLOSURE, 0, 0, 0, 0, 0, 0, 0, 0],
            &fields,
        ]
        .concat();
        for wire in [record, closure] {
            assert_eq!(
                decode(wire.as_slice(), None).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    #[test]
    fn rejects_oversized_lengths_and_excessive_nesting() {
        for (tag, length) in [(BYTES, MAX_WIRE_BYTES), (VALUES, MAX_WIRE_ITEMS + 1)] {
            let wire = [HEADER.as_slice(), &[tag], &(length as u32).to_le_bytes()].concat();
            assert_eq!(
                decode(wire.as_slice(), None).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }

        let mut value = Value::Null;
        let mut wire = [HEADER.as_slice(), &[VALUES, 1, 0, 0, 0]].concat();
        for _ in 0..=MAX_WIRE_DEPTH {
            value = Value::List(vec![value]);
            wire.extend_from_slice(&[LIST, 1, 0, 0, 0]);
        }
        wire.push(NULL);
        assert_eq!(
            decode(wire.as_slice(), None).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            encode(&PipelineData::Values(vec![value]), Vec::new(), None)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}
