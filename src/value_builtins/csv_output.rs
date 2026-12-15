//! Encode a table with a first-seen union of column names. A late new
//! column can require padding every earlier record. Stage their CSV text
//! with its width and length, keeping only the header and one row in RAM.
use super::{writers::spool, Value, ValueStream};
use indexmap::{IndexMap, IndexSet};
use memchr::{memchr, memchr3, memchr_iter};
use nix::libc;
use std::io::{self, BufReader, BufWriter, Read, Write};

fn cell(bytes: &mut Vec<u8>, text: &str, single: bool) {
    // A one-cell empty row must be distinguishable from a blank line.
    if text.is_empty() {
        if single {
            bytes.extend_from_slice(b"\"\"");
        }
        return;
    }
    if text.trim() != text
        || text.starts_with('\u{feff}')
        || memchr3(b',', b'"', b'\n', text.as_bytes()).is_some()
        || memchr(b'\r', text.as_bytes()).is_some()
    {
        bytes.push(b'"');
        let mut start = 0;
        for quote in memchr_iter(b'"', text.as_bytes()) {
            bytes.extend_from_slice(&text.as_bytes()[start..=quote]);
            bytes.push(b'"');
            start = quote + 1;
        }
        bytes.extend_from_slice(&text.as_bytes()[start..]);
        bytes.push(b'"');
    } else {
        bytes.extend_from_slice(text.as_bytes());
    }
}

fn encode_values<'a>(
    bytes: &mut Vec<u8>,
    values: impl ExactSizeIterator<Item = Option<&'a Value>>,
) -> io::Result<()> {
    let single = values.len() == 1;
    for (index, value) in values.enumerate() {
        if index != 0 {
            bytes.push(b',');
        }
        match value {
            None | Some(Value::Null) => cell(bytes, "", single),
            Some(Value::String(text)) => cell(bytes, text, single),
            Some(value @ (Value::List(_) | Value::Record(_))) => {
                cell(bytes, &value.to_display_string(), single)
            }
            // Primitive display forms contain no delimiters or padding.
            // Write directly into the reusable row instead of allocating
            // a temporary String for every number and boolean.
            Some(Value::Bool(flag)) => {
                bytes.extend_from_slice(if *flag { b"true" } else { b"false" })
            }
            Some(Value::Int(number)) => write!(bytes, "{number}")?,
            Some(value) => write!(bytes, "{}", value.display_text())?,
        }
    }
    Ok(())
}

fn encode_record(
    bytes: &mut Vec<u8>,
    names: &mut IndexSet<String>,
    record: &IndexMap<String, Value>,
    positions: &mut Vec<usize>,
) -> io::Result<()> {
    // Most tables have an identical ordered schema on every row. A linear
    // key comparison lets us write the values without hashing each key twice.
    if names.len() == record.len() && record.keys().eq(names.iter()) {
        return encode_values(bytes, record.values().map(Some));
    }

    // Sparse or reordered row. Resolve only its present fields, preserving
    // first-seen order for new names. Missing slots have no record index.
    positions.clear();
    positions.resize(names.len(), usize::MAX);
    for (position, name) in record.keys().enumerate() {
        if let Some(column) = names.get_index_of(name) {
            positions[column] = position;
        } else {
            names.insert(name.clone());
            positions.push(position);
        }
    }
    encode_values(
        bytes,
        positions
            .iter()
            .map(|&i| record.get_index(i).map(|(_, v)| v)),
    )
}

/// Save requires records. The original to-csv command also accepts
/// non-records and projects their missing cells as empty strings.
pub(super) fn write_csv(
    mut output: impl Write,
    rows: ValueStream,
    limit: libc::rlim_t,
    records_only: bool,
) -> io::Result<()> {
    let mut body = spool(limit);
    let mut staged = BufWriter::new(&mut body);
    let mut names = IndexSet::new();
    let mut line = Vec::new();
    let mut positions = Vec::new();
    let mut count = 0;
    for row in rows {
        if crate::signal::pending_status().is_some() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        line.clear();
        if let Value::Record(record) = &row {
            encode_record(&mut line, &mut names, record, &mut positions)?;
        } else if records_only {
            return Err(io::Error::other(
                "CSV requires records or preformatted bytes",
            ));
        } else {
            encode_values(&mut line, std::iter::repeat_n(None, names.len()))?;
        }
        staged.write_all(&names.len().to_le_bytes())?;
        staged.write_all(&line.len().to_le_bytes())?;
        staged.write_all(&line)?;
        count += 1usize;
    }
    staged.flush()?;
    drop(staged);
    if records_only && count == 0 {
        return Ok(());
    }

    line.clear();
    for (index, name) in names.iter().enumerate() {
        if index != 0 {
            line.push(b',');
        }
        cell(&mut line, name, names.len() == 1);
    }
    output.write_all(&line)?;
    output.write_all(b"\n")?;
    let mut body = BufReader::new(body.finish()?);
    for _ in 0..count {
        if crate::signal::pending_status().is_some() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut bytes = [0; size_of::<usize>()];
        body.read_exact(&mut bytes)?;
        let width = usize::from_le_bytes(bytes);
        body.read_exact(&mut bytes)?;
        let length = usize::from_le_bytes(bytes);
        line.resize(length, 0);
        body.read_exact(&mut line)?;
        // An empty record had no columns at all when we encoded it.
        if width == 0 && names.len() == 1 {
            line.extend_from_slice(b"\"\"");
        }
        let extra = names.len().saturating_sub(width.max(1));
        line.resize(line.len() + extra, b',');
        line.push(b'\n');
        output.write_all(&line)?;
    }
    Ok(())
}
