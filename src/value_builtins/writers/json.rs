//! A table commonly repeats the same field names in the same order.
//! Cache their escaped bytes together with the formatting before each
//! value. serde_json still serializes all values, including nested records.
use super::{SerializableValue, Value, ValueStream};
use serde::Serialize;
use serde_json::ser::{CompactFormatter, Formatter, PrettyFormatter, Serializer};
use std::io::{self, Write};

struct Layout<F> {
    fields: Vec<(String, Vec<u8>)>,
    value_format: F,
    end: Vec<u8>,
}

impl<F: Formatter + Clone> Layout<F> {
    fn build(
        fields: &indexmap::IndexMap<String, Value>,
        mut format: F,
    ) -> io::Result<Option<Self>> {
        // Keep at most one small schema, even with unrelated keys in every row.
        if fields.is_empty()
            || fields.len() > 64
            || fields.keys().map(String::len).sum::<usize>() > 4096
        {
            return Ok(None);
        }

        let mut prefixes = Vec::with_capacity(fields.len());
        let mut prefix = Vec::new();
        format.begin_object(&mut prefix)?;
        for name in fields.keys() {
            format.begin_object_key(&mut prefix, prefixes.is_empty())?;
            serde_json::to_writer(&mut prefix, name)?;
            format.end_object_key(&mut prefix)?;
            format.begin_object_value(&mut prefix)?;
            prefixes.push((name.clone(), std::mem::take(&mut prefix)));
            format.end_object_value(&mut prefix)?;
        }
        let value_format = format.clone();
        format.end_object(&mut prefix)?;
        Ok(Some(Self {
            fields: prefixes,
            value_format,
            end: prefix,
        }))
    }
}

fn write_row<F: Formatter + Clone>(
    out: &mut impl Write,
    row: &Value,
    format: &F,
    layout: &mut Option<Layout<F>>,
) -> io::Result<()> {
    if let Value::Record(fields) = row {
        if layout.is_none() {
            *layout = Layout::build(fields, format.clone())?;
        }
        if let Some(layout) = layout {
            if layout.fields.len() == fields.len()
                && layout.fields.iter().map(|(name, _)| name).eq(fields.keys())
            {
                for ((_, prefix), value) in layout.fields.iter().zip(fields.values()) {
                    out.write_all(prefix)?;
                    SerializableValue(value).serialize(&mut Serializer::with_formatter(
                        &mut *out,
                        layout.value_format.clone(),
                    ))?;
                }
                return out.write_all(&layout.end);
            }
        }
    }
    SerializableValue(row).serialize(&mut Serializer::with_formatter(out, format.clone()))?;
    Ok(())
}

pub(super) fn write_array(mut out: impl Write, values: ValueStream) -> io::Result<()> {
    let mut format = PrettyFormatter::new();
    let mut layout = None;
    format.begin_array(&mut out)?;
    for (i, value) in values.enumerate() {
        if crate::signal::pending_status().is_some() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        format.begin_array_value(&mut out, i == 0)?;
        write_row(&mut out, &value, &format, &mut layout)?;
        format.end_array_value(&mut out)?;
    }
    format.end_array(&mut out)?;
    out.write_all(b"\n")
}

pub(super) fn write_lines(mut out: impl Write, values: ValueStream, live: bool) -> io::Result<()> {
    let mut layout = None;
    let mut line = Vec::new();
    for value in values {
        if crate::signal::pending_status().is_some() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if live {
            // Publish each complete line with a single write before asking
            // for the next row. Release unusually large buffers promptly.
            write_row(&mut line, &value, &CompactFormatter, &mut layout)?;
            line.push(b'\n');
            out.write_all(&line)?;
            line.clear();
            if line.capacity() > 64 * 1024 {
                line = Vec::new();
            }
        } else {
            write_row(&mut out, &value, &CompactFormatter, &mut layout)?;
            out.write_all(b"\n")?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::indexmap;

    fn compare(rows: Vec<Value>) {
        let stream = || -> ValueStream { Box::new(rows.clone().into_iter()) };
        let mut expected = Vec::new();
        crate::pipeline_data::write_pretty_json(&mut expected, rows.iter(), false).unwrap();
        let mut bytes = Vec::new();
        write_array(&mut bytes, stream()).unwrap();
        assert_eq!(bytes, expected);

        expected.clear();
        for row in &rows {
            serde_json::to_writer(&mut expected, &SerializableValue(row)).unwrap();
            expected.push(b'\n');
        }
        for live in [false, true] {
            bytes.clear();
            write_lines(&mut bytes, stream(), live).unwrap();
            assert_eq!(bytes, expected);
        }
    }

    #[test]
    fn formatted_exports_match_serde_with_escaped_keys_and_changing_rows() {
        compare(vec![]);
        let key = "x\n\t\"\\\0中";
        let record = Value::Record(indexmap! {
            key.into() => Value::List(vec![
                Value::Null, Value::Float(-0.0), Value::Binary(vec![0, 255]),
                Value::Record(indexmap! { "n".into() => Value::Int(i64::MIN) }),
            ]),
            "".into() => Value::String("a\nb".into()),
        });
        compare(vec![
            record.clone(),
            Value::Record(indexmap! {
                key.into() => Value::Float(f64::NAN),
                "".into() => Value::Record(indexmap! { "child".into() => record.clone() }),
            }),
            Value::Record(indexmap! {
                "".into() => Value::Bool(false), key.into() => Value::List(vec![]),
            }),
            Value::Int(0),
            Value::Record(indexmap! {}),
            Value::Record(indexmap! { key.into() => Value::Int(i64::MAX) }),
            Value::String("z".repeat(131072)),
            record,
        ]);
    }

    #[test]
    fn over_budget_schemas_use_normal_encoding() {
        let wide = (0..65).map(|n| (n.to_string(), Value::Int(n))).collect();
        let long = indexmap! { "\n".repeat(4097) => Value::Null };
        for fields in [&wide, &long] {
            assert!(Layout::build(fields, CompactFormatter).unwrap().is_none());
        }
        compare(vec![Value::Record(wide), Value::Record(long)]);
    }

    #[test]
    fn live_writer_submits_complete_lines_and_stops_on_write_error() {
        struct Sink(u8);
        impl Write for Sink {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                self.0 += 1;
                assert_eq!(bytes, format!("{{\"n\":{}}}\n", self.0).as_bytes());
                if self.0 == 2 {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let rows = (1..=3).map(|n| {
            assert!(n < 3);
            Value::Record(indexmap! { "n".into() => Value::Int(n) })
        });
        let err = write_lines(Sink(0), Box::new(rows), true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }
}
