//! File operands and byte input share the same parsers. Streaming file
//! sources own a private descriptor, independent of the shell's stdin.
use super::aggregate::StreamProjection;
use super::{PipelineData, ShellState, Value, ValueStream, MAX_OPEN_FILE_BYTES};
use crate::executor::PrivateFd;
use crate::pipeline_data::record_stream_failure;
use crate::value::{JsonValueInput, NumericValue};
use indexmap::IndexMap;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

pub(crate) struct ReaderArgs<'a> {
    pub(crate) path: Option<&'a str>,
    pub(crate) strict: bool,
    pub(crate) stream: bool,
}

pub(crate) fn reader_args<'a>(name: &str, args: &'a [String]) -> Result<ReaderArgs<'a>, String> {
    let mut options = true;
    let mut strict = false;
    let mut stream = false;
    let mut source = None;
    for arg in args {
        match arg.as_str() {
            "--" if options => options = false,
            "--strict" if options && name == "from-ndjson" => strict = true,
            "--stream" if options && name == "from-json" => stream = true,
            "-" if options && source.is_none() => source = Some(None),
            flag if options && flag.starts_with('-') && flag != "-" => {
                return Err(format!("{name}: unknown option '{flag}'"));
            }
            path if source.is_none() => source = Some(Some(path)),
            _ => return Err(format!("{name}: expected at most one file")),
        }
    }
    Ok(ReaderArgs {
        path: source.flatten(),
        strict,
        stream,
    })
}

fn usage(message: String) -> i32 {
    eprintln!("{message}");
    2
}

/// Decide after expansion, before acquiring the stdin lock. Invalid options
/// should fail immediately even if a parent still holds the pipe open.
pub(crate) fn ignores_input_with_args(name: &str, args: &[String]) -> bool {
    super::ignores_input(name)
        || ((name.starts_with("from-") || name == "lines")
            && !matches!(reader_args(name, args), Ok(ReaderArgs { path: None, .. })))
}

pub(crate) fn streams_stdin(name: &str, args: &[String]) -> bool {
    matches!(name, "from-ndjson" | "from-csv" | "lines")
        || (name == "from-json" && reader_args(name, args).is_ok_and(|args| args.stream))
}

pub(crate) fn stream_from_stdin(
    name: &str,
    args: &[String],
    read_ahead: bool,
) -> Result<PipelineData, i32> {
    if matches!(name, "from-ndjson" | "lines") {
        let options = reader_args(name, args).map_err(usage)?;
        let format = if name == "lines" {
            LineFormat::Text
        } else {
            LineFormat::Json {
                strict: options.strict,
                projection: None,
            }
        };
        return Ok(lines_from_stdin(format, read_ahead));
    }
    let reader = crate::stream::BoundedFdReader::new(
        0,
        read_ahead,
        crate::pipeline_data::MAX_VALUE_PIPE_INPUT_BYTES,
    );
    match name {
        "from-json" => Ok(super::json_array::rows(reader)),
        "from-csv" => Ok(csv_rows(reader, None)),
        _ => unreachable!("checked by streams_stdin"),
    }
}

/// Numeric reducers keep one item per record, while a fused where/get
/// emits only matching cells. Some(Null) is a real value in either case.
pub(crate) enum RowProjection {
    Reduce(StreamProjection),
    Filter(Box<super::FieldComparison>),
}

impl RowProjection {
    pub(super) fn decode_prefix(&self, bytes: &[u8]) -> Option<(Option<Value>, usize)> {
        use serde::Deserializer;
        match self {
            Self::Reduce(plan) => plan.decode_prefix(bytes).map(|(v, n)| (Some(v), n)),
            Self::Filter(test) => {
                let column = crate::value::JsonColumn(&test.field);
                if let Some((cell, used)) = column.plain_object(bytes) {
                    return Some((cell.filter(|v| test.matches_cell(v)), used));
                }
                let mut parser = serde_json::Deserializer::from_slice(bytes);
                let cell = parser.deserialize_any(column).ok()?;
                Some((
                    cell.filter(|v| test.matches_cell(v)),
                    parser.into_iter::<()>().byte_offset(),
                ))
            }
        }
    }

    /// A complete compact object is already validated ASCII, including
    /// ignored fields. None requests normal decoding, while Some(None)
    /// means a valid record did not pass its filter.
    fn compact_line(&self, bytes: &[u8]) -> Option<Option<Value>> {
        match self {
            Self::Reduce(plan) => plan.compact_line(bytes).map(Some),
            Self::Filter(test) => {
                let column = crate::value::JsonColumn(&test.field);
                let (cell, used) = column.plain_object(bytes)?;
                (used == bytes.len()).then(|| cell.filter(|v| test.matches_cell(v)))
            }
        }
    }

    fn decode_line(&self, line: &str) -> serde_json::Result<Option<Value>> {
        use serde::Deserializer;
        match self {
            Self::Reduce(plan) => plan.decode_line(line).map(Some),
            Self::Filter(test) => {
                let column = crate::value::JsonColumn(&test.field);
                let mut parser = serde_json::Deserializer::from_str(line);
                let cell = parser.deserialize_any(column)?;
                parser.end()?;
                Ok(cell.filter(|v| test.matches_cell(v)))
            }
        }
    }

    pub(super) fn project(&self, value: &Value) -> Option<Value> {
        match self {
            Self::Reduce(plan) => Some(plan.project(value)),
            Self::Filter(test) => value
                .get(&test.field)
                .filter(|v| test.matches_cell(v))
                .cloned(),
        }
    }
}

/// Called only for a file operand or a direct consumer that drains stdin.
/// Keep the same readers, caps, interrupt points and source diagnostics as
/// the ordinary row pipeline.
pub(crate) fn projected_stream(
    name: &str,
    options: &ReaderArgs<'_>,
    projection: RowProjection,
) -> Result<PipelineData, i32> {
    if name == "from-ndjson" {
        let format = LineFormat::Json {
            strict: options.strict,
            projection: Some(projection),
        };
        return match options.path {
            Some(path) => file_lines("from-ndjson", path, format),
            None => Ok(lines_from_stdin(format, true)),
        };
    }
    let stdin = || {
        crate::stream::BoundedFdReader::new(
            0,
            true,
            crate::pipeline_data::MAX_VALUE_PIPE_INPUT_BYTES,
        )
    };
    Ok(match (name, options.path) {
        ("from-csv", Some(path)) => csv_rows(file_reader(name, path)?, Some(projection)),
        ("from-csv", None) => csv_rows(stdin(), Some(projection)),
        (_, Some(path)) => super::json_array::projected_rows(file_reader(name, path)?, projection),
        (_, None) => super::json_array::projected_rows(stdin(), projection),
    })
}

pub(super) fn read_document(name: &str, path: &str) -> Result<Vec<u8>, i32> {
    crate::io_guard::read_regular_file_following(Path::new(path), MAX_OPEN_FILE_BYTES).map_err(
        |error| {
            eprintln!("{name}: {path}: {error}");
            1
        },
    )
}

fn file_reader(name: &str, path: &str) -> Result<BufReader<io::Take<PrivateFd>>, i32> {
    crate::io_guard::open_regular_file_following(Path::new(path))
        .and_then(|file| {
            let end = crate::io_guard::stdout_alias_len(&file).unwrap_or(u64::MAX);
            Ok(PrivateFd::from_file(file)?.take(end))
        })
        .map(|file| match name {
            "from-json" => BufReader::with_capacity(super::json_array::BUFFER_BYTES, file),
            _ => BufReader::new(file),
        })
        .map_err(|error| {
            eprintln!("{name}: {path}: {error}");
            1
        })
}

pub(crate) fn document_bytes(
    name: &str,
    input: PipelineData,
    args: &[String],
) -> Result<Vec<u8>, i32> {
    if let Some(path) = reader_args(name, args).map_err(usage)?.path {
        return read_document(name, path);
    }
    match input.materialize_deferred_values()? {
        PipelineData::Empty => Ok(Vec::new()),
        PipelineData::Bytes(bytes) => Ok(bytes),
        _ => {
            eprintln!("{name}: expected text input");
            Err(1)
        }
    }
}

pub(super) fn vb_from_json(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let options = reader_args("from-json", args).map_err(usage)?;
    if options.stream {
        return Ok(if let Some(path) = options.path {
            super::json_array::rows(file_reader("from-json", path)?)
        } else {
            let bytes = document_bytes("from-json", input, &[])?;
            super::json_array::rows(io::Cursor::new(bytes))
        });
    }
    let input = match options.path {
        Some(path) => PipelineData::Bytes(read_document("from-json", path)?),
        None => input,
    };
    let vs = input.into_values()?;
    Ok(PipelineData::Values(vs))
}

/// Phase 15b — streaming NDJSON parser. Parses one JSON value per line
/// lazily, so `from-ndjson big.jsonl | take 5 | ...` doesn't need to
/// touch every line of the file.
///
/// Blank lines are skipped. By default a malformed line is skipped too, which
/// suits log files with occasional junk; `--strict` instead ends the stream
/// at that line and fails the pipeline, naming the line number, so a damaged
/// export cannot pass as a shorter, complete one.
pub(super) fn vb_from_ndjson(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let options = reader_args("from-ndjson", args).map_err(usage)?;
    if let Some(path) = options.path {
        return ndjson_file("from-ndjson", path, options.strict);
    }
    let parser = LineParser::new(LineFormat::Json {
        strict: options.strict,
        projection: None,
    });
    let (bytes, values): (_, Option<ValueStream>) = match input.materialize_deferred_values()? {
        PipelineData::Empty => (Vec::new(), None),
        PipelineData::Bytes(bytes) => (bytes, None),
        PipelineData::Values(values) => (Vec::new(), Some(Box::new(values.into_iter()))),
        PipelineData::Stream(values) => (Vec::new(), Some(values)),
        PipelineData::DeferredValues(_) => unreachable!("materialized above"),
    };
    Ok(PipelineData::Stream(Box::new(
        NdjsonLines {
            bytes,
            offset: 0,
            values,
            final_segment: false,
            parser,
        }
        .fuse(),
    )))
}

pub(super) fn ndjson_file(
    name: &'static str,
    path: &str,
    strict: bool,
) -> Result<PipelineData, i32> {
    file_lines(
        name,
        path,
        LineFormat::Json {
            strict,
            projection: None,
        },
    )
}

pub(super) fn vb_lines(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    match reader_args("lines", args).map_err(usage)?.path {
        Some(path) => file_lines("lines", path, LineFormat::Text),
        None => super::text::lines(input),
    }
}

fn file_lines(name: &'static str, path: &str, format: LineFormat) -> Result<PipelineData, i32> {
    let mut reader = file_reader(name, path)?;
    let mut parser = LineParser::new(format);
    let mut line = Vec::new();
    let records = std::iter::from_fn(move || {
        while !parser.finished && crate::signal::pending_status().is_none() {
            // Parse complete buffered lines in place. A refill, a split
            // line or a final line without LF still uses bounded read_until.
            let bytes = reader.buffer();
            if let Some(end) = memchr::memchr(b'\n', &bytes[..bytes.len().min(MAX_OPEN_FILE_BYTES)])
            {
                let value = parser.parse_line(&bytes[..end]);
                reader.consume(end + 1);
                if value.is_some() {
                    return value;
                }
                continue;
            }
            line.clear();
            let mut bounded = reader.by_ref().take(MAX_OPEN_FILE_BYTES as u64 + 1);
            match bounded.read_until(b'\n', &mut line) {
                Ok(0) => return None,
                Ok(n) if n > MAX_OPEN_FILE_BYTES => {
                    record_stream_failure(format!(
                        "{name}: line {} exceeds the {MAX_OPEN_FILE_BYTES} byte limit",
                        parser.line_number + 1
                    ));
                    return None;
                }
                Err(error) => {
                    record_stream_failure(format!("{name}: {error}"));
                    return None;
                }
                _ => {}
            }
            if let Some(value) = parser.parse_line(line.strip_suffix(b"\n").unwrap_or(&line)) {
                return Some(value);
            }
        }
        None
    });
    Ok(PipelineData::Stream(Box::new(records.fuse())))
}

fn lines_from_stdin(format: LineFormat, read_ahead: bool) -> PipelineData {
    use crate::pipeline_data::{record_stream_failure, MAX_VALUE_PIPE_INPUT_BYTES};
    use crate::stream::{RecordReadError, RecordReader};

    let mut parser = LineParser::new(format);
    let mut reader = RecordReader::new(0, read_ahead, MAX_VALUE_PIPE_INPUT_BYTES);
    let mut remaining = MAX_VALUE_PIPE_INPUT_BYTES;
    let records = std::iter::from_fn(move || {
        while !parser.finished {
            let line = match reader.next_record_bounded(b'\n', remaining) {
                Ok(Some(line)) => line,
                Ok(None) | Err(RecordReadError::Signal(_)) => return None,
                Err(RecordReadError::Io(error)) => {
                    if error.raw_os_error() != Some(nix::libc::EBADF) {
                        record_stream_failure(format!("value pipeline stdin: {error}"));
                    }
                    return None;
                }
                Err(RecordReadError::Limit) => {
                    record_stream_failure(format!(
                        "value pipeline stdin: input exceeds the {MAX_VALUE_PIPE_INPUT_BYTES} byte limit"
                    ));
                    return None;
                }
            };
            remaining -= line.len();
            if let Some(value) = parser.parse_line(line.strip_suffix(b"\n").unwrap_or(line)) {
                return Some(value);
            }
        }
        None
    });
    PipelineData::Stream(Box::new(records.fuse()))
}

/// Parse an owned byte buffer, or refill it with one typed value at a time.
struct NdjsonLines {
    bytes: Vec<u8>,
    offset: usize,
    values: Option<ValueStream>,
    final_segment: bool,
    parser: LineParser,
}

enum LineFormat {
    Text,
    Json {
        strict: bool,
        projection: Option<RowProjection>,
    },
}

struct LineParser {
    line_number: usize,
    format: LineFormat,
    finished: bool,
}

impl LineParser {
    fn new(format: LineFormat) -> Self {
        Self {
            line_number: 0,
            format,
            finished: false,
        }
    }

    fn fail(&mut self, column: usize, detail: impl std::fmt::Display) {
        if matches!(self.format, LineFormat::Json { strict: true, .. }) {
            self.finished = true;
            crate::pipeline_data::record_stream_failure(format!(
                "from-ndjson: line {}, column {column}: {detail}",
                self.line_number
            ));
        }
    }

    fn parse_line(&mut self, bytes: &[u8]) -> Option<Value> {
        self.line_number += 1;
        let LineFormat::Json { projection, .. } = &self.format else {
            // Match the existing byte-to-text bridge, including empty lines,
            // literal CRs, and replacement characters for invalid UTF-8.
            let text = match std::str::from_utf8(bytes) {
                Ok(line) => line.to_owned(),
                Err(_) => String::from_utf8_lossy(bytes).into_owned(),
            };
            return Some(Value::String(text));
        };
        let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
        if let Some(plan) = projection {
            if let Some(value) = plan.compact_line(bytes) {
                return value;
            }
        }
        let line = match std::str::from_utf8(bytes) {
            Ok(line) => line,
            Err(error) => {
                self.fail(error.valid_up_to() + 1, "invalid UTF-8");
                return None;
            }
        };
        if line.trim_start().is_empty() {
            return None;
        }
        let value = match projection {
            Some(plan) => plan.decode_line(line),
            None => serde_json::from_str(line).map(|JsonValueInput(value)| Some(value)),
        };
        match value {
            Ok(value) => value,
            Err(error) if matches!(self.format, LineFormat::Json { strict: true, .. }) => {
                let detail = error.to_string();
                let detail = detail
                    .rsplit_once(" at line ")
                    .map_or(detail.as_str(), |(detail, _)| detail);
                self.fail(error.column(), format_args!("invalid JSON: {detail}"));
                None
            }
            Err(_) => None,
        }
    }
}

impl Iterator for NdjsonLines {
    type Item = Value;

    fn next(&mut self) -> Option<Value> {
        while !self.parser.finished && crate::signal::pending_status().is_none() {
            if self.offset == self.bytes.len() {
                // A typed value represents one display string before join's
                // separator. Count its trailing empty segment without
                // growing the buffer just to add a newline.
                if std::mem::take(&mut self.final_segment) {
                    self.parser.parse_line(b"");
                }
                let values = self.values.as_mut()?;
                self.bytes = Vec::new();
                let value = values.next()?;
                self.bytes = match value {
                    Value::String(text) => text.into_bytes(),
                    value => value.to_display_string().into_bytes(),
                };
                self.offset = 0;
                self.final_segment = true;
            }
            let rest = &self.bytes[self.offset..];
            let (line, advance) = match memchr::memchr(b'\n', rest) {
                Some(end) => (&rest[..end], end + 1),
                None => {
                    self.final_segment = false;
                    (rest, rest.len())
                }
            };
            self.offset += advance;
            if let Some(value) = self.parser.parse_line(line) {
                return Some(value);
            }
        }
        None
    }
}

pub(super) fn vb_from_csv(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    if let Some(path) = reader_args("from-csv", args).map_err(usage)?.path {
        return Ok(csv_rows(file_reader("from-csv", path)?, None));
    }
    let bytes = document_bytes("from-csv", input, &[])?;
    let s = std::str::from_utf8(&bytes).map_err(|error| {
        eprintln!(
            "from-csv: invalid UTF-8 at byte {}",
            error.valid_up_to() + 1
        );
        1
    })?;
    let mut rows = crate::structured::csv_records(s);
    let report_error = |error| {
        eprintln!("from-csv: {error}");
        1
    };
    let Some(headers) = rows.next().transpose().map_err(report_error)? else {
        return Ok(PipelineData::Values(Vec::new()));
    };
    let mut out = Vec::new();
    for row in rows {
        let row = row.map_err(report_error)?;
        if !row.blank {
            out.push(csv_value(&headers.fields, row));
        }
    }
    Ok(PipelineData::Values(out))
}

fn csv_number(cell: &str) -> Option<Value> {
    Some(match NumericValue::parse(cell)? {
        NumericValue::Int(number) => Value::Int(number),
        NumericValue::Float(number) => Value::Float(number),
    })
}

fn csv_cell(cell: std::borrow::Cow<'_, str>) -> Value {
    csv_number(&cell).unwrap_or_else(|| Value::String(cell.into_owned()))
}

fn csv_value(headers: &[impl AsRef<str>], row: crate::structured::CsvRecord<'_>) -> Value {
    let mut cells = row.fields.into_iter();
    let mut rec = IndexMap::with_capacity(headers.len());
    for header in headers {
        let cell = cells.next().unwrap_or_default();
        let val = csv_cell(cell);
        rec.insert(header.as_ref().to_owned(), val);
    }
    Value::Record(rec)
}

fn consume_csv_lf(reader: &mut impl BufRead) -> io::Result<bool> {
    let found = reader.fill_buf()?.starts_with(b"\n");
    if found {
        reader.consume(1);
    }
    Ok(found)
}

/// Determine the line ending while reading the header. Once a bare CR
/// has been seen, checking the byte after every CR could take a byte
/// from the next command's stdin, or wait forever on a still-open pipe.
/// Check for a possible LF only if another row is actually requested.
#[derive(Default)]
pub(super) struct CsvFraming {
    bare_cr: bool,
    pending_lf: bool,
}

impl CsvFraming {
    /// Borrow a complete LF or CRLF record directly from the reader.
    /// Copy split records and bare CRs. Quote parity carries across chunks
    /// even if a doubled quote or a quoted line ending straddles a refill.
    #[inline(always)]
    pub(super) fn read<T>(
        &mut self,
        reader: &mut impl BufRead,
        record: &mut Vec<u8>,
        parse: impl FnOnce(&[u8], bool) -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        if std::mem::take(&mut self.pending_lf) {
            consume_csv_lf(reader)?;
        }
        record.clear();
        let mut quoted = false;
        let mut has_quotes = false;
        loop {
            if crate::signal::pending_status().is_some() {
                return Ok(None);
            }
            let bytes = reader.fill_buf()?;
            if bytes.is_empty() {
                if record.is_empty() {
                    return Ok(None);
                }
                break;
            }
            let end = memchr::memchr3_iter(b'"', b'\n', b'\r', bytes).find(|&index| {
                if bytes[index] == b'"' {
                    quoted = !quoted;
                    has_quotes = true;
                    false
                } else {
                    !quoted
                }
            });
            let length = end.map_or(bytes.len(), |index| index + 1);
            if length > MAX_OPEN_FILE_BYTES - record.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("record exceeds the {MAX_OPEN_FILE_BYTES} byte limit"),
                ));
            }
            // A CR at the buffer edge may require a fallible read before
            // parsing. Keep that ordering, even for a malformed record.
            if record.is_empty() && end.is_some() {
                let cr = bytes[length - 1] == b'\r';
                if !cr || (!self.bare_cr && bytes.get(length) == Some(&b'\n')) {
                    let result = parse(&bytes[..length], has_quotes);
                    reader.consume(length + usize::from(cr));
                    return result.map(Some);
                }
            }
            record.extend_from_slice(&bytes[..length]);
            reader.consume(length);
            if end.is_some() {
                break;
            }
        }
        if record.last() == Some(&b'\r') {
            if self.bare_cr {
                self.pending_lf = true;
            } else {
                self.bare_cr = !consume_csv_lf(reader)?;
            }
        }
        parse(record, has_quotes).map(Some)
    }
}

enum CsvColumns {
    Records(Vec<String>),
    // A count, a missing field or a scalar fold over records needs no
    // numeric cell. Emit null once per nonblank row in all three cases.
    Projected(Option<usize>),
    Filtered(Option<usize>, Box<super::FieldComparison>),
}

fn csv_rows(
    mut reader: impl BufRead + Send + 'static,
    projection: Option<RowProjection>,
) -> PipelineData {
    let mut schema = crate::structured::CsvSchema::default();
    let mut buf = Vec::new();
    let mut framing = CsvFraming::default();
    let mut columns = None;
    let mut projection = projection;
    let mut parse = move |bytes: &[u8], has_quotes: bool| -> io::Result<Option<Value>> {
        if !has_quotes && matches!(columns, Some(CsvColumns::Projected(None))) {
            if let Some(nonblank) = schema.count_ascii_record(bytes)? {
                return Ok(nonblank.then_some(Value::Null));
            }
        }
        let text = std::str::from_utf8(bytes).map_err(|error| {
            io::Error::other(format!(
                "invalid UTF-8 at byte {} of record",
                error.valid_up_to() + 1
            ))
        })?;
        let text = if columns.is_none() {
            text.strip_prefix('\u{feff}').unwrap_or(text)
        } else {
            text
        };
        if text.is_empty() {
            return Ok(None);
        }
        match &columns {
            None => {
                let (header, rest) = schema.parse(text)?;
                debug_assert!(rest.is_empty());
                columns = Some(match projection.take() {
                    None => CsvColumns::Records(
                        header
                            .fields
                            .into_iter()
                            .map(|name| name.into_owned())
                            .collect(),
                    ),
                    Some(RowProjection::Filter(test)) => CsvColumns::Filtered(
                        header.fields.iter().position(|field| field == &test.field),
                        test,
                    ),
                    Some(RowProjection::Reduce(StreamProjection::Field(name))) => {
                        CsvColumns::Projected(header.fields.iter().position(|field| field == &name))
                    }
                    Some(_) => CsvColumns::Projected(None),
                });
            }
            Some(CsvColumns::Records(headers)) => {
                let (row, rest) = schema.parse(text)?;
                debug_assert!(rest.is_empty());
                if !row.blank {
                    return Ok(Some(csv_value(headers, row)));
                }
            }
            Some(CsvColumns::Filtered(column, test)) => {
                let (blank, cell) = schema.project_record(text, *column, has_quotes)?;
                // A short record supplies an empty string, whereas an
                // absent header supplies no field at all.
                if !blank && column.is_some() {
                    let cell = csv_cell(cell.unwrap_or_default());
                    if test.matches_cell(&cell) {
                        return Ok(Some(cell));
                    }
                }
            }
            Some(CsvColumns::Projected(column)) => {
                let (blank, cell) = schema.project_record(text, *column, has_quotes)?;
                if !blank {
                    let number = cell.as_deref().and_then(csv_number);
                    return Ok(Some(number.unwrap_or(Value::Null)));
                }
            }
        }
        Ok(None)
    };
    let rows = std::iter::from_fn(move || loop {
        match framing.read(&mut reader, &mut buf, &mut parse) {
            Ok(Some(Some(value))) => return Some(value),
            Ok(Some(None)) => continue,
            Ok(None) => return None,
            Err(error) => {
                record_stream_failure(format!("from-csv: {error}"));
                return None;
            }
        }
    });
    PipelineData::Stream(Box::new(rows.fuse()))
}

#[cfg(test)]
mod csv_framing_tests {
    use super::CsvFraming;
    use std::io::{self, BufReader, Read};

    #[test]
    fn csv_frames_match_at_every_split_and_leave_the_next_record_unread() {
        let records = [
            ("x,n\r", false),
            ("\"one\r\ntwo\",1\n", true),
            ("二,\"2\"\"2\"\r", true),
            (",3\r", false),
            ("wide,4\r", false),
            ("last,5", false),
        ];
        let input = "x,n\r\n\"one\r\ntwo\",1\n二,\"2\"\"2\"\r,3\r\nwide,4\rlast,5";
        for capacity in 1..=input.len() {
            let mut reader = BufReader::with_capacity(capacity, input.as_bytes());
            let mut framing = CsvFraming::default();
            let mut buf = Vec::new();
            for (want, quotes) in records {
                let result = framing.read(&mut reader, &mut buf, |bytes, found| {
                    assert_eq!(bytes, want.as_bytes(), "capacity {capacity}");
                    assert_eq!(found, quotes);
                    Ok(())
                });
                assert_eq!(result.unwrap(), Some(()));
            }
            assert!(framing
                .read(&mut reader, &mut buf, |_, _| Ok(()))
                .unwrap()
                .is_none());
        }
        let mut input = &b"a\nb\r\n\"c\nd\"\nremaining"[..];
        let mut framing = CsvFraming::default();
        let mut buf = Vec::new();
        for _ in 0..3 {
            framing
                .read(&mut input, &mut buf, |_, _| Ok(()))
                .unwrap()
                .unwrap();
            assert_eq!(buf.capacity(), 0);
        }
        assert_eq!(input, b"remaining");
    }

    #[test]
    fn csv_cr_read_failure_precedes_any_record_error() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("cannot read LF"))
            }
        }
        let mut reader = BufReader::new(b"\xff\r".as_slice().chain(Broken));
        let err = CsvFraming::default()
            .read(&mut reader, &mut Vec::new(), |_, _| -> io::Result<()> {
                panic!("record parsed before reading the possible LF")
            })
            .unwrap_err();
        assert_eq!(err.to_string(), "cannot read LF");
    }
}
