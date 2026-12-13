//! Structured exports. stdout can publish completed JSON lines immediately.
//! File destinations are only opened after the entire input has succeeded.
use super::csv_output::write_csv;
use super::{detect_format, PipelineData, SerializableValue, ShellState, Value, ValueStream};
use crate::pipeline_data::{check_stream_completion, record_stream_failure, write_pretty_json};
use nix::libc;
use std::fs::OpenOptions;
use std::io::{self, Read, Seek, Write};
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
    let mut staged = stage_rows(format, rows, limit, false).map_err(report)?;
    check_stream_completion()?;
    if limit != libc::RLIM_INFINITY {
        let len = staged.stream_position().map_err(report)?;
        check_stdout_size(&mut output, len, limit).map_err(report)?;
    }
    staged.rewind().map_err(report)?;
    io::copy(&mut staged, &mut output).map_err(report)?;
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
            write_save_file(path, bytes.as_slice(), bytes.len() as u64, append, limit)
                .map_err(report)?;
        }
        other => {
            let values = other.into_value_iter()?;
            let mut staged = stage_rows(format, values, limit, true).map_err(report)?;
            let len = staged.stream_position().map_err(report)?;
            staged.rewind().map_err(report)?;
            // Never replace, append or create a file after a late stream error.
            check_stream_completion()?;
            if append && len > 0 && matches!(format, "csv" | "ndjson") {
                append_records(path, format, staged, len, limit).map_err(report)?;
            } else {
                write_save_file(path, staged, len, append, limit).map_err(report)?;
            }
        }
    }
    Ok(PipelineData::Empty)
}

pub(super) fn spool(limit: libc::rlim_t) -> tempfile::SpooledTempFile {
    // A spill file also obeys RLIMIT_FSIZE. Keep the existing in-memory
    // path under finite limits so a write to a device remains possible.
    let threshold = if limit == libc::RLIM_INFINITY {
        1024 * 1024
    } else {
        usize::MAX
    };
    tempfile::spooled_tempfile(threshold)
}

fn stage_rows(
    format: &str,
    values: ValueStream,
    limit: libc::rlim_t,
    saving: bool,
) -> io::Result<tempfile::SpooledTempFile> {
    let mut staged = spool(limit);
    let mut output = io::BufWriter::new(&mut staged);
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
    Ok(staged)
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
    staged: tempfile::SpooledTempFile,
    len: u64,
    limit: libc::rlim_t,
) -> io::Result<()> {
    use std::os::unix::fs::{FileExt, OpenOptionsExt};

    match path.metadata() {
        Ok(metadata) if metadata.is_file() => {}
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => return write_save_file(path, staged, len, true, limit),
    }
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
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
    let remaining = len - input.stream_position()?;
    check_save_size(offset, remaining + u64::from(newline), limit)?;
    if newline {
        file.write_all(b"\n")?;
    }
    io::copy(&mut input, &mut file)?;
    Ok(())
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

fn write_save_file(
    path: &Path,
    mut source: impl Read,
    len: u64,
    append: bool,
    limit: libc::rlim_t,
) -> io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).append(append);
    if limit == libc::RLIM_INFINITY || len == 0 {
        let mut file = opts.create(true).truncate(!append).open(path)?;
        return io::copy(&mut source, &mut file).map(|_| ());
    }

    // Avoid truncating an existing file, or creating a missing target, until
    // a write that cannot fit has been ruled out. Opening follows symlinks and
    // preserves an existing inode. A finite size limit does not apply to
    // devices or pipes, so check the opened descriptor's file type.
    let mut file = match opts.open(path) {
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
    io::copy(&mut source, &mut file).map(|_| ())
}

fn check_save_size(offset: u64, len: u64, limit: nix::libc::rlim_t) -> std::io::Result<()> {
    if u128::from(offset) + u128::from(len) > limit as u128 {
        return Err(std::io::Error::from_raw_os_error(nix::libc::EFBIG));
    }
    Ok(())
}
