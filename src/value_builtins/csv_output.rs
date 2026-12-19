//! Encode a table with a first-seen union of column names. A late new
//! column can require padding every earlier record. Keep the body in its
//! final form for tables with a stable header.
use super::{
    writers::{spool, Staged},
    Value, ValueStream,
};
use indexmap::{IndexMap, IndexSet};
use memchr::{memchr, memchr3, memchr_iter};
use nix::libc;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};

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

struct CsvBody {
    data: Staged,
    columns: usize,
    changes: Vec<(usize, usize)>,
}

/// Save requires records. The original to-csv command also accepts
/// non-records and projects their missing cells as empty strings.
fn encode_csv(
    rows: ValueStream,
    limit: libc::rlim_t,
    records_only: bool,
) -> io::Result<(Vec<u8>, CsvBody)> {
    let mut body = spool(limit);
    let mut staged = BufWriter::with_capacity(64 * 1024, &mut body);
    let mut names = IndexSet::new();
    let mut line = Vec::new();
    let mut positions = Vec::new();
    let mut count = 0usize;
    // The union only grows. Even a long, sparse stream needs at most
    // one boundary per column, and a stable table needs no boundaries.
    let mut changes = Vec::new();
    for row in rows {
        if crate::signal::pending_status().is_some() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        line.clear();
        let width = names.len();
        if let Value::Record(record) = &row {
            encode_record(&mut line, &mut names, record, &mut positions)?;
        } else if records_only {
            return Err(io::Error::other(
                "CSV requires records or preformatted bytes",
            ));
        } else {
            encode_values(&mut line, std::iter::repeat_n(None, names.len()))?;
        }
        if width != names.len() && count != 0 {
            changes.push((count, width));
        }
        line.push(b'\n');
        staged.write_all(&line)?;
        count += 1;
    }
    staged.flush()?;
    drop(staged);
    let body = body.finish()?;

    let mut header = Vec::new();
    for (index, name) in names.iter().enumerate() {
        if index != 0 {
            header.push(b',');
        }
        cell(&mut header, name, names.len() == 1);
    }
    if !records_only || count != 0 {
        header.push(b'\n');
    }
    Ok((
        header,
        CsvBody {
            data: body,
            columns: names.len(),
            changes,
        },
    ))
}

/// An intermediate converter owns its final byte vector. Padding can
/// make a tiny input large, so write it directly into that vector.
pub(super) fn csv_bytes(rows: ValueStream, limit: libc::rlim_t) -> io::Result<Vec<u8>> {
    let (mut bytes, mut body) = encode_csv(rows, limit, false)?;
    if body.changes.is_empty() {
        let size = usize::try_from(body.data.remaining()).map_err(io::Error::other)?;
        let offset = bytes.len();
        bytes.try_reserve_exact(size).map_err(io::Error::other)?;
        bytes.resize(offset + size, 0);
        for chunk in bytes[offset..].chunks_mut(64 * 1024) {
            if crate::signal::pending_status().is_some() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            body.data.read_exact(chunk)?;
        }
    } else {
        write_padded(body, &mut bytes)?;
    }
    Ok(bytes)
}

pub(super) fn stage_csv(
    rows: ValueStream,
    limit: libc::rlim_t,
    records_only: bool,
) -> io::Result<Staged> {
    let (header, body) = encode_csv(rows, limit, records_only)?;
    if body.changes.is_empty() {
        return Ok(body.data.with_header(header));
    }
    let mut padded = spool(limit);
    let mut output = BufWriter::with_capacity(64 * 1024, &mut padded);
    output.write_all(&header)?;
    write_padded(body, &mut output)?;
    output.flush()?;
    drop(output);
    padded.finish()
}

fn write_padded(body: CsvBody, mut output: impl Write) -> io::Result<()> {
    // Only a table that acquired columns after its first row needs
    // another pass. Quoted line breaks belong to their cell.
    let mut input = BufReader::with_capacity(64 * 1024, body.data);
    let mut line = Vec::new();
    let mut start = 0;
    for (end, width) in body.changes {
        for _ in start..end {
            line.clear();
            let mut quoted = false;
            loop {
                if crate::signal::pending_status().is_some() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let offset = line.len();
                if input.read_until(b'\n', &mut line)? == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                // Escaped quotes occur in pairs and leave parity unchanged.
                quoted ^= memchr_iter(b'"', &line[offset..]).count() % 2 == 1;
                if !quoted {
                    break;
                }
            }
            line.pop();
            if width == 0 && body.columns == 1 {
                line.extend_from_slice(b"\"\"");
            }
            let extra = body.columns - width.max(1);
            line.resize(line.len() + extra, b',');
            line.push(b'\n');
            output.write_all(&line)?;
        }
        start = end;
    }
    // Rows after the final boundary already have the correct width.
    loop {
        if crate::signal::pending_status().is_some() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let chunk = input.fill_buf()?;
        if chunk.is_empty() {
            return Ok(());
        }
        output.write_all(chunk)?;
        let len = chunk.len();
        input.consume(len);
    }
}
