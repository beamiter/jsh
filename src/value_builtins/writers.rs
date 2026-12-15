//! Structured exports. stdout can publish completed JSON lines immediately.
//! File destinations are only opened after the entire input has succeeded.
use super::csv_output::write_csv;
use super::{detect_format, PipelineData, SerializableValue, ShellState, Value, ValueStream};
use crate::pipeline_data::{check_stream_completion, record_stream_failure, write_pretty_json};
use nix::libc;
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Read, Seek, Write};
use std::path::Path;

/// Stage a complete JSON array or CSV table before publishing its first
/// byte. An intermediate converter still returns bytes for the next stage.
pub(crate) fn document_output(name: &str, input: PipelineData) -> Result<PipelineData, i32> {
    let report = |error| {
        if let Some(status) = crate::signal::pending_status() {
            return status;
        }
        eprintln!("{name}: {error}");
        1
    };
    let rows = input.into_value_iter()?;
    let mut output = crate::pipeline_data::stdout_destination().map_err(report)?;
    let limit = file_size_limit().map_err(report)?;
    // Redirected NDJSON is also staged. In particular, appending to the
    // input file must not cause the producer to consume its own output.
    let format = match name {
        "to-csv" => "csv",
        "to-ndjson" => "ndjson",
        _ => "json",
    };
    let staged = stage_rows(format, rows, limit, false).map_err(report)?;
    check_stream_completion()?;
    if limit != libc::RLIM_INFINITY {
        check_stdout_size(&mut output, staged.remaining, limit).map_err(report)?;
    }
    staged.publish(&mut output).map_err(report)?;
    Ok(PipelineData::Empty)
}

/// An in-process serializer must not deliver SIGXFSZ to the entire shell.
/// The descriptor can come from the parent, so inspect its actual flags.
/// Append writes start at EOF even when the descriptor is positioned at 0.
fn check_stdout_size(file: &mut std::fs::File, len: u64, limit: libc::rlim_t) -> io::Result<()> {
    use nix::fcntl::{fcntl, FcntlArg};
    let metadata = file.metadata()?;
    if len == 0 || !metadata.is_file() {
        return Ok(());
    }
    let offset = if fcntl(&*file, FcntlArg::F_GETFL)? & libc::O_APPEND != 0 {
        metadata.len()
    } else {
        file.stream_position()?
    };
    check_save_size(offset, len, limit)
}

pub(super) fn vb_to_csv(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let mut output = Vec::new();
    let rows = input.into_value_iter()?;
    file_size_limit()
        .and_then(|limit| write_csv(&mut output, rows, limit, false))
        .map_err(|error| {
            eprintln!("to-csv: {error}");
            crate::signal::pending_status().unwrap_or(1)
        })?;
    check_stream_completion()?;
    Ok(PipelineData::Bytes(output))
}

fn ndjson_values(input: PipelineData, args: &[String]) -> Result<ValueStream, i32> {
    if !args.is_empty() {
        eprintln!("to-ndjson: expected no arguments");
        return Err(2);
    }
    input.into_value_iter()
}

/// Only used at the stdout boundary. The regular Stream renderer binds a
/// line buffer to fd 1, prints these strings verbatim and reports late errors.
pub(crate) fn ndjson_output(input: PipelineData, args: &[String]) -> Result<PipelineData, i32> {
    let rows = ndjson_values(input, args)?;
    // The parent process (or an earlier exec) can redirect stdout too.
    // Appending live rows to the same regular file we are reading would
    // feed the output back into the reader indefinitely. Keep live output
    // for pipes and terminals, stage regular files like shell redirects.
    if nix::sys::stat::fstat(io::stdout())
        .is_ok_and(|stat| stat.st_mode & libc::S_IFMT == libc::S_IFREG)
    {
        return document_output("to-ndjson", PipelineData::Stream(rows));
    }
    let rows = rows.map_while(
        |value| match serde_json::to_string(&SerializableValue(value)) {
            Ok(line) => Some(Value::String(line)),
            Err(error) => {
                record_stream_failure(format!("to-ndjson: {error}"));
                None
            }
        },
    );
    Ok(PipelineData::Stream(Box::new(rows.fuse())))
}

pub(super) fn vb_to_ndjson(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let mut bytes = Vec::new();
    write_ndjson(&mut bytes, ndjson_values(input, args)?).map_err(|error| {
        eprintln!("to-ndjson: {error}");
        1
    })?;
    check_stream_completion()?;
    Ok(PipelineData::Bytes(bytes))
}

fn write_ndjson(mut output: impl Write, values: ValueStream) -> io::Result<()> {
    for value in values {
        if crate::signal::pending_status().is_some() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        serde_json::to_writer(&mut output, &SerializableValue(value))?;
        output.write_all(b"\n")?;
    }
    Ok(())
}

pub(super) fn vb_save(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let mut append = false;
    let mut path = None;
    let mut options = true;
    for arg in args {
        match arg.as_str() {
            "--" if options => options = false,
            "--append" | "-a" if options => append = true,
            operand if path.is_none() => path = Some(operand),
            _ => {
                eprintln!("save: expected [-a | --append] [--] FILE");
                return Err(2);
            }
        }
    }
    let Some(path) = path else {
        eprintln!("save: missing path");
        return Err(1);
    };
    let report = |error| {
        if let Some(status) = crate::signal::pending_status() {
            return status;
        }
        eprintln!("save: {path}: {error}");
        1
    };
    let format = detect_format(path);
    let data = match format {
        "yaml" => super::vb_to_yaml(input, &[], state)?,
        "toml" => super::vb_to_toml(input, &[], state)?,
        "xml" => super::vb_to_xml(input, &[], state)?,
        "json" => PipelineData::Stream(input.into_value_iter()?),
        _ => input,
    };
    let path = Path::new(path);
    let limit = file_size_limit().map_err(report)?;
    match data {
        PipelineData::Bytes(bytes) => {
            check_stream_completion()?;
            open_save_file(path, bytes.len() as u64, append, limit)
                .and_then(|mut file| file.write_all(&bytes))
                .map_err(report)?;
        }
        other => {
            let values = other.into_value_iter()?;
            let mut staged = stage_rows(format, values, limit, true).map_err(report)?;
            let len = staged.remaining;
            // Never replace, append or create a file after a late stream error.
            check_stream_completion()?;
            staged.check_destination(path).map_err(report)?;
            if append && len > 0 && matches!(format, "csv" | "ndjson") {
                append_records(path, format, staged, len, limit).map_err(report)?;
            } else {
                let mut file = staged
                    .open_destination(|| open_save_file(path, len, append, limit))
                    .map_err(report)?;
                staged.publish(&mut file).map_err(report)?;
            }
        }
    }
    Ok(PipelineData::Empty)
}

// A finite RLIMIT_FSIZE applies to each spill file too. CSV staging can
// require two usize lengths per row, even for empty rows. Separate parts
// let this metadata exceed the final file limit without raising SIGXFSZ.
const MEMORY_BYTES: usize = 1024 * 1024;
const MAX_PARTS: usize = 16;

pub(super) struct Spool {
    part_size: u64,
    space: u64,
    parts: Vec<tempfile::SpooledTempFile>,
    tail: Vec<u8>,
    written: u64,
}

pub(super) struct Staged {
    parts: VecDeque<tempfile::SpooledData>,
    tail: io::Cursor<Vec<u8>>,
    remaining: u64,
}

pub(super) fn spool(limit: libc::rlim_t) -> Spool {
    // With a low descriptor limit preserve the old memory-only path
    // under finite file limits. Leave room for the destination and for
    // two independent sets of parts when exporting a CSV table.
    let mut fds = std::mem::MaybeUninit::<libc::rlimit>::uninit();
    let spill = limit == libc::RLIM_INFINITY
        || (limit > MEMORY_BYTES as u64 && {
            // SAFETY: getrlimit initializes fds on success.
            unsafe {
                libc::getrlimit(libc::RLIMIT_NOFILE, fds.as_mut_ptr()) == 0
                    && fds.assume_init().rlim_cur >= (4 * MAX_PARTS) as u64
            }
        });
    Spool {
        part_size: if spill { limit } else { 0 },
        space: 0,
        parts: Vec::new(),
        tail: Vec::new(),
        written: 0,
    }
}

impl Write for Spool {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        if self.space == 0 && self.part_size != 0 && self.parts.len() < MAX_PARTS {
            self.parts.push(tempfile::spooled_tempfile(MEMORY_BYTES));
            self.space = self.part_size;
        }
        let n = if self.space == 0 {
            // Devices can accept output even at a zero limit. Keep the
            // in-memory fallback fallible and never open unbounded files.
            let tail = &mut self.tail;
            tail.try_reserve(bytes.len()).map_err(io::Error::other)?;
            tail.extend_from_slice(bytes);
            bytes.len()
        } else {
            let n = self.space.min(bytes.len() as u64) as usize;
            let part = self.parts.last_mut().unwrap();
            match part.write(&bytes[..n]) {
                Ok(written) => {
                    self.space -= written as u64;
                    written
                }
                Err(error)
                    if !part.is_rolled()
                        && matches!(error.raw_os_error(), Some(libc::ENFILE | libc::EMFILE)) =>
                {
                    // No part of this write reached the spill file.
                    self.space = 0;
                    self.part_size = 0;
                    return self.write(bytes);
                }
                Err(error) => return Err(error),
            }
        };
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(last) = self.parts.last_mut() {
            last.flush()?;
        }
        Ok(())
    }
}

impl Spool {
    pub(super) fn finish(mut self) -> io::Result<Staged> {
        for part in &mut self.parts {
            part.rewind()?;
        }
        Ok(Staged {
            parts: self
                .parts
                .into_iter()
                .map(tempfile::SpooledTempFile::into_inner)
                .collect(),
            remaining: self.written,
            tail: io::Cursor::new(self.tail),
        })
    }
}

impl Staged {
    fn check_destination(&self, path: &Path) -> io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        // A previously closed /dev/fd/N (or a symlink to it) can now
        // name a temporary spill file. Never truncate or append to it.
        if !self
            .parts
            .iter()
            .any(|part| matches!(part, tempfile::SpooledData::OnDisk(_)))
        {
            return Ok(());
        }
        let Ok(target) = path.metadata() else {
            return Ok(());
        };
        for part in &self.parts {
            if let tempfile::SpooledData::OnDisk(file) = part {
                let spill = file.metadata()?;
                if (target.dev(), target.ino()) == (spill.dev(), spill.ino()) {
                    return Err(io::Error::other("destination refers to staged output"));
                }
            }
        }
        Ok(())
    }

    /// A spill can take the last available descriptor. Only on a failed
    /// open, move one part back to memory and release its descriptor before
    /// retrying. No staged data has been read or published at this point.
    fn open_destination(&mut self, open: impl Fn() -> io::Result<File>) -> io::Result<File> {
        let error = match open() {
            Err(e) if matches!(e.raw_os_error(), Some(libc::EMFILE | libc::ENFILE)) => e,
            result => return result,
        };
        for part in &mut self.parts {
            if let tempfile::SpooledData::OnDisk(file) = part {
                let size = usize::try_from(file.metadata()?.len()).map_err(io::Error::other)?;
                let mut bytes = Vec::new();
                bytes.try_reserve_exact(size).map_err(io::Error::other)?;
                bytes.resize(size, 0);
                file.read_exact(&mut bytes)?;
                *part = tempfile::SpooledData::InMemory(io::Cursor::new(bytes));
                return open();
            }
        }
        Err(error)
    }

    /// Pass actual files to io::copy so platforms with kernel file-copy
    /// support need not bounce every block through a userspace read buffer.
    /// An append may have already consumed a header and prefetched data.
    fn publish(mut self, output: &mut File) -> io::Result<()> {
        for part in self.parts {
            match part {
                tempfile::SpooledData::OnDisk(mut file) => {
                    io::copy(&mut file, output)?;
                }
                tempfile::SpooledData::InMemory(mut cursor) => {
                    output.write_all(cursor.fill_buf()?)?
                }
            }
        }
        output.write_all(self.tail.fill_buf()?)
    }
}

impl Read for Staged {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        while let Some(part) = self.parts.front_mut() {
            let n = match part {
                tempfile::SpooledData::OnDisk(file) => file.read(bytes)?,
                tempfile::SpooledData::InMemory(cursor) => cursor.read(bytes)?,
            };
            if n != 0 {
                self.remaining -= n as u64;
                return Ok(n);
            }
            self.parts.pop_front();
        }
        let n = self.tail.read(bytes)?;
        self.remaining -= n as u64;
        Ok(n)
    }
}

fn stage_rows(
    format: &str,
    values: ValueStream,
    limit: libc::rlim_t,
    saving: bool,
) -> io::Result<Staged> {
    let mut staged = spool(limit);
    let mut output = io::BufWriter::with_capacity(64 * 1024, &mut staged);
    match format {
        "json" => write_pretty_json(&mut output, values, true)?,
        "ndjson" => write_ndjson(&mut output, values)?,
        "csv" => write_csv(&mut output, values, limit, saving)?,
        _ => {
            for (index, value) in values.enumerate() {
                if crate::signal::pending_status().is_some() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                if index > 0 {
                    output.write_all(b"\n")?;
                }
                write!(output, "{}", value.display_text())?;
            }
        }
    }
    output.flush()?;
    drop(output);
    staged.finish()
}

fn file_size_limit() -> io::Result<libc::rlim_t> {
    let mut limit = std::mem::MaybeUninit::<libc::rlimit>::uninit();
    // SAFETY: getrlimit initializes the result on success.
    if unsafe { libc::getrlimit(libc::RLIMIT_FSIZE, limit.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { limit.assume_init() }.rlim_cur)
}

/// Typed appends must not concatenate the first new record onto a final
/// unterminated line. A CSV file has exactly one ordered logical header,
/// which can include quoted newlines or a UTF-8 BOM.
fn append_records(
    path: &Path,
    format: &str,
    mut staged: Staged,
    len: u64,
    limit: libc::rlim_t,
) -> io::Result<()> {
    use std::os::unix::fs::{FileExt, OpenOptionsExt};

    match path.metadata() {
        Ok(metadata) if metadata.is_file() => {}
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {
            let mut file = staged.open_destination(|| open_save_file(path, len, true, limit))?;
            return staged.publish(&mut file);
        }
    }
    let mut file = staged.open_destination(|| {
        OpenOptions::new()
            .read(true)
            .append(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
    })?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("append target changed file type"));
    }
    let offset = metadata.len();
    let mut input = io::BufReader::new(staged);
    let mut newline = false;
    if offset > 0 {
        if format == "csv" {
            let existing = csv_header(&mut io::BufReader::new(&file))?;
            if existing != csv_header(&mut input)? {
                return Err(io::Error::other(
                    "CSV columns differ from the existing header",
                ));
            }
        }
        let mut last = [0];
        file.read_exact_at(&mut last, offset - 1)?;
        newline = last[0] != b'\n' && !(format == "csv" && last[0] == b'\r');
    }
    // The CSV header reader may have prefetched part of the first row.
    let remaining = input.get_ref().remaining + input.buffer().len() as u64;
    check_save_size(offset, remaining + u64::from(newline), limit)?;
    if newline {
        file.write_all(b"\n")?;
    }
    file.write_all(input.buffer())?;
    input.into_inner().publish(&mut file)
}

fn csv_header(reader: &mut impl io::BufRead) -> io::Result<Vec<String>> {
    let mut bytes = Vec::new();
    if !super::readers::CsvFraming::default().read(reader, &mut bytes)? {
        return Err(io::Error::other("missing CSV header"));
    }
    let input = std::str::from_utf8(&bytes).map_err(io::Error::other)?;
    let (header, _) = crate::structured::CsvSchema::default()
        .parse(input.strip_prefix('\u{feff}').unwrap_or(input))?;
    Ok(header
        .fields
        .into_iter()
        .map(|name| name.into_owned())
        .collect())
}

fn open_save_file(path: &Path, len: u64, append: bool, limit: libc::rlim_t) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).append(append);
    if limit == libc::RLIM_INFINITY || len == 0 {
        return opts.create(true).truncate(!append).open(path);
    }

    // Avoid truncating an existing file, or creating a missing target, until
    // a write that cannot fit has been ruled out. Opening follows symlinks and
    // preserves an existing inode. A finite size limit does not apply to
    // devices or pipes, so check the opened descriptor's file type.
    let file = match opts.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            check_save_size(0, len, limit)?;
            opts.create(true).open(path)?
        }
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if metadata.is_file() {
        let offset = if append { metadata.len() } else { 0 };
        check_save_size(offset, len, limit)?;
        if !append {
            file.set_len(0)?;
        }
    }
    // Other writers can still grow an append target after the size check.
    Ok(file)
}

fn check_save_size(offset: u64, len: u64, limit: nix::libc::rlim_t) -> std::io::Result<()> {
    if u128::from(offset) + u128::from(len) > limit as u128 {
        return Err(std::io::Error::from_raw_os_error(nix::libc::EFBIG));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finite_limits_spill_to_disk_and_preserve_part_boundaries() {
        let limit = MEMORY_BYTES + 13;
        let mut output = spool(libc::RLIM_INFINITY);
        output.part_size = limit as u64;
        let bytes = vec![b'a'; limit];
        output.write_all(&bytes).unwrap();
        output.write_all(b"second part").unwrap();
        assert_eq!(output.parts.len(), 2);
        assert!(output.parts[0].is_rolled());
        let mut input = output.finish().unwrap();
        assert_eq!(input.read(&mut []).unwrap(), 0);
        let mut result = Vec::new();
        input.read_to_end(&mut result).unwrap();
        assert_eq!(result[..limit], bytes);
        assert_eq!(&result[limit..], b"second part");
        assert_eq!(input.remaining, 0);
    }

    #[test]
    fn device_sized_staging_caps_open_parts_and_keeps_the_tail() {
        let mut output = spool(0);
        // Exercise the per-spool part cap without opening large files.
        output.part_size = 3;
        let bytes = b"abcdefghijklmnopqrstuvwxyz".repeat(3);
        output.write_all(&bytes).unwrap();
        assert_eq!(output.parts.len(), MAX_PARTS);
        let mut input = output.finish().unwrap();
        let mut result = Vec::new();
        input.read_to_end(&mut result).unwrap();
        assert_eq!(result, bytes);
    }
}
