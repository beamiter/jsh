//! Encode a table with a first-seen union of column names. A late new
//! column can require padding every earlier record. Stage their CSV text
//! with its width and length, keeping only the header and one row in RAM.
use super::{writers::spool, Value, ValueStream};
use indexmap::IndexSet;
use nix::libc;
use std::io::{self, BufReader, BufWriter, Read, Seek, Write};

fn cell(bytes: &mut Vec<u8>, text: &str, single: bool) {
    // A one-cell empty row must be distinguishable from a blank line.
    if (single && text.is_empty())
        || text.trim() != text
        || text.starts_with('\u{feff}')
        || text.contains([',', '"', '\r', '\n'])
    {
        bytes.push(b'"');
        for byte in text.bytes() {
            if byte == b'"' {
                bytes.push(b'"');
            }
            bytes.push(byte);
        }
        bytes.push(b'"');
    } else {
        bytes.extend_from_slice(text.as_bytes());
    }
}

fn encode_line(bytes: &mut Vec<u8>, names: &IndexSet<String>, row: Option<&Value>) {
    bytes.clear();
    for (index, name) in names.iter().enumerate() {
        if index != 0 {
            bytes.push(b',');
        }
        let single = names.len() == 1;
        if let Some(value) = row {
            match value.get(name) {
                Some(Value::String(text)) => cell(bytes, text, single),
                Some(value) => cell(bytes, &value.to_display_string(), single),
                None => cell(bytes, "", single),
            }
        } else {
            cell(bytes, name, single);
        }
    }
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
    let mut count = 0;
    for row in rows {
        if crate::signal::pending_status().is_some() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if let Value::Record(record) = &row {
            for name in record.keys() {
                if !names.contains(name) {
                    names.insert(name.clone());
                }
            }
        } else if records_only {
            return Err(io::Error::other(
                "CSV requires records or preformatted bytes",
            ));
        }
        encode_line(&mut line, &names, Some(&row));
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

    encode_line(&mut line, &names, None);
    output.write_all(&line)?;
    output.write_all(b"\n")?;
    body.rewind()?;
    let mut body = BufReader::new(body);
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
