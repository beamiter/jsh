//! File operands and byte input share the same parsers. Streaming file
//! sources own a private descriptor, independent of the shell's stdin.
use super::aggregate::{ColumnProjection, StreamProjection};
use super::order::RecordOrder;
use super::{PipelineData, ShellState, Value, ValueStream, MAX_OPEN_FILE_BYTES};
use crate::executor::PrivateFd;
use crate::pipeline_data::record_stream_failure;
use crate::value::{JsonRecordEnd, JsonValueInput, NumberProjection, NumericValue};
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

/// Classify only resolved builtins. An open operand is always a filename,
/// even with a leading dash. It must not be reparsed as a from-* option.
pub(crate) enum QueryInput<'a> {
    Document(Option<&'a str>),
    Stream(StreamInput<'a>),
}

#[derive(Clone, Copy)]
pub(crate) enum StreamInput<'a> {
    Array(Option<&'a str>),
    Csv(Option<&'a str>),
    Ndjson {
        command: &'static str,
        path: Option<&'a str>,
        strict: bool,
    },
}

impl<'a> QueryInput<'a> {
    pub(crate) fn resolve(name: &str, args: &'a [String]) -> Option<Self> {
        if name == "open" {
            let (path, false) = super::open_operand(args)? else {
                return None;
            };
            return match super::detect_format(path) {
                "json" => Some(Self::Document(Some(path))),
                "ndjson" => Some(Self::Stream(StreamInput::Ndjson {
                    command: "open",
                    path: Some(path),
                    strict: true,
                })),
                // In particular, open on CSV requires a complete document.
                _ => None,
            };
        }
        if !matches!(name, "from-json" | "from-csv" | "from-ndjson") {
            return None;
        }
        let ReaderArgs {
            path,
            stream,
            strict,
        } = reader_args(name, args).ok()?;
        Some(match name {
            "from-json" if !stream => Self::Document(path),
            "from-json" => Self::Stream(StreamInput::Array(path)),
            "from-csv" => Self::Stream(StreamInput::Csv(path)),
            _ => Self::Stream(StreamInput::Ndjson {
                command: "from-ndjson",
                path,
                strict,
            }),
        })
    }
}

impl StreamInput<'_> {
    pub(crate) fn is_file(&self) -> bool {
        match self {
            Self::Array(path) | Self::Csv(path) | Self::Ndjson { path, .. } => path.is_some(),
        }
    }
}

fn usage(message: String) -> i32 {
    crate::io_guard::diagnostic(format_args!("{message}"));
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
    let reader = stdin_reader(read_ahead);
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
    Columns(Box<ColumnProjection>),
    Filter(Box<super::FieldComparison>),
}

impl super::FieldComparison {
    /// Resolve simple integer comparisons once per buffer. Keep impossible
    /// strict bounds and noninteger operands on the normal comparison path.
    fn integer_range(&self) -> Option<std::ops::RangeInclusive<i64>> {
        use super::{FieldOp, Relation};
        let FieldOp::Order(relation, Some(NumericValue::Int(rhs))) = &self.op else {
            return None;
        };
        Some(match relation {
            Relation::Greater => rhs.checked_add(1)?..=i64::MAX,
            Relation::GreaterEqual => *rhs..=i64::MAX,
            Relation::Less => i64::MIN..=rhs.checked_sub(1)?,
            Relation::LessEqual => i64::MIN..=*rhs,
        })
    }

    /// For `where n ... | get n` the predicate and output are the same
    /// cell. Consume only validated, terminated integer records. On a miss
    /// keep the single-field decoder for nested, escaped and mixed input.
    pub(super) fn fold_integer_rows<'a>(
        &self,
        bytes: &'a [u8],
        end: JsonRecordEnd,
        row_number: &mut usize,
        fold: &mut super::JsonReduction,
    ) -> &'a [u8] {
        let visitor = NumberProjection::Field(&self.field);
        if let (Some(range), Some((sum, n))) = (self.integer_range(), fold.integer_total()) {
            // Every validated record advances the physical position. Only
            // hits contribute to the total and the divisor for an average.
            let mut rows = 0;
            let mut hits = 0;
            let mut subtotal = 0i128;
            let tail = visitor.integer_rows(bytes, end, |cell| {
                rows += 1;
                let value = cell.expect("integer field");
                if range.contains(&value) {
                    subtotal += i128::from(value);
                    hits += 1;
                }
                crate::signal::pending_status().is_none()
            });
            *row_number += rows;
            *sum += subtotal;
            *n += hits;
            return tail;
        }
        let mut push = fold.number_sink();
        visitor.integer_rows(bytes, end, |cell| {
            *row_number += 1;
            if let Some(n) = cell.filter(|n| self.matches_integer(*n)) {
                push(Some(NumericValue::Int(n)));
            }
            crate::signal::pending_status().is_none()
        })
    }
}

impl RowProjection {
    pub(crate) fn needs_record(&self) -> bool {
        matches!(self, Self::Columns(plan) if plan.needs_record())
    }

    fn initial(&mut self) -> Option<&mut ColumnProjection> {
        match self {
            Self::Columns(plan) if plan.needs_record() => Some(plan),
            _ => None,
        }
    }

    /// The compact scanner validates the entire flat object but
    /// leaves the delimiter check to the caller. A rejected row still
    /// consumes its input and contributes to later error locations.
    #[inline]
    pub(super) fn compact_prefix(&mut self, bytes: &[u8]) -> Option<(Option<Value>, usize)> {
        match self {
            Self::Reduce(plan) => plan.compact_prefix(bytes).map(|(v, n)| (Some(v), n)),
            Self::Columns(plan) => plan.compact_prefix(bytes),
            Self::Filter(test) => crate::value::JsonColumn(&test.field)
                .plain_object(bytes)
                .map(|(cell, used)| (cell.filter(|v| test.matches_cell(v)), used)),
        }
    }

    pub(super) fn decode_prefix(&self, bytes: &[u8]) -> Option<(Option<Value>, usize)> {
        let mut parser = serde_json::Deserializer::from_slice(bytes);
        let value = self.decode(&mut parser).ok()?;
        Some((value, parser.into_iter::<()>().byte_offset()))
    }

    fn decode<'de, D: serde::Deserializer<'de>>(
        &self,
        parser: D,
    ) -> Result<Option<Value>, D::Error> {
        match self {
            Self::Reduce(plan) => plan.decode(parser).map(Some),
            Self::Columns(plan) => Ok(plan
                .json()
                .decode(parser)?
                .and_then(|mut row| plan.select(&mut row))),
            Self::Filter(test) => {
                let cell = parser.deserialize_any(crate::value::JsonColumn(&test.field))?;
                Ok(cell.filter(|v| test.matches_cell(v)))
            }
        }
    }

    fn decode_line(&self, line: &str) -> serde_json::Result<Option<Value>> {
        let mut parser = serde_json::Deserializer::from_str(line);
        let value = self.decode(&mut parser)?;
        parser.end()?;
        Ok(value)
    }

    pub(super) fn project(&self, value: &Value) -> Option<Value> {
        match self {
            Self::Reduce(plan) => Some(plan.project(value)),
            Self::Columns(plan) => plan.project(value),
            Self::Filter(test) => value
                .get(&test.field)
                .filter(|v| test.matches_cell(v))
                .cloned(),
        }
    }
}

/// Select the reader once. A lazy prefix consumes a boxed row stream,
/// while a full reduction can drain the concrete iterator in a single call.
pub(crate) trait ReadTarget {
    type Output;
    fn accept(self, rows: impl Iterator<Item = Value> + Send + 'static) -> Self::Output;

    fn accept_array(
        self,
        reader: impl BufRead + Send + 'static,
        projection: RowProjection,
    ) -> Self::Output
    where
        Self: Sized,
    {
        self.accept(super::json_array::members(reader, Some(projection)))
    }

    fn accept_lines(
        self,
        parser: LineParser,
        source: impl FnMut(&mut LineParser) -> Option<Value> + Send + 'static,
    ) -> Self::Output
    where
        Self: Sized,
    {
        self.accept(line_rows(parser, source))
    }
}

pub(crate) struct StreamRows;

impl ReadTarget for StreamRows {
    type Output = PipelineData;
    fn accept(self, rows: impl Iterator<Item = Value> + Send + 'static) -> PipelineData {
        PipelineData::Stream(Box::new(rows))
    }
}

pub(crate) struct ReduceRows {
    pub(crate) stage: usize,
    pub(crate) reducer: super::JsonReduction,
}

pub(crate) type ReadReduction = Box<dyn FnOnce() -> Result<super::JsonReduction, i32>>;

impl ReadTarget for ReduceRows {
    type Output = ReadReduction;

    fn accept_array(
        self,
        reader: impl BufRead + Send + 'static,
        projection: RowProjection,
    ) -> ReadReduction {
        if !self.reducer.is_numeric() || projection.needs_record() {
            return self.accept(super::json_array::members(reader, Some(projection)));
        }
        Box::new(move || {
            super::json_array::reduce(reader, projection, self.reducer)
                .inspect_err(|_| crate::pipeline_data::attribute_stream_failure(self.stage))
        })
    }

    fn accept_lines(
        self,
        mut parser: LineParser,
        mut source: impl FnMut(&mut LineParser) -> Option<Value> + Send + 'static,
    ) -> ReadReduction {
        // A filtered numeric fold and a histogram both project a cell.
        // Only the reducer knows whether that cell can go to a number sink.
        // Slices and other lazy consumers use StreamRows instead.
        if !self.reducer.is_numeric() {
            return self.accept(line_rows(parser, source));
        }

        parser.fold = Some(Box::new(self.reducer));
        Box::new(move || {
            while let Some(row) = source(&mut parser) {
                // Split lines and general JSON use the ordinary decoder.
                let mut push = parser.fold.as_mut().unwrap().number_sink();
                push(row.as_number());
            }
            crate::pipeline_data::check_stream_completion()
                .inspect_err(|_| crate::pipeline_data::attribute_stream_failure(self.stage))?;
            Ok(*parser.fold.unwrap())
        })
    }

    fn accept(self, rows: impl Iterator<Item = Value> + Send + 'static) -> ReadReduction {
        // Open the source in its own stage and defer all reads until the
        // reducer validates its arguments. The reader checks interrupts
        // between records, even when a predicate rejects a long sequence.
        Box::new(move || {
            self.reducer
                .read(rows)
                .inspect_err(|_| crate::pipeline_data::attribute_stream_failure(self.stage))
        })
    }
}

/// Keep the same readers, read-ahead policy, caps, interrupt points and
/// source diagnostics as the ordinary row pipeline.
pub(crate) fn projected_stream<T: ReadTarget>(
    source: StreamInput<'_>,
    projection: RowProjection,
    read_ahead: bool,
    target: T,
) -> Result<T::Output, i32> {
    Ok(match source {
        StreamInput::Ndjson {
            command,
            path,
            strict,
        } => {
            let parser = LineParser::new(LineFormat::Json {
                strict,
                projection: Some(projection),
            });
            match path {
                Some(path) => target.accept_lines(parser, file_source(command, path)?),
                None => target.accept_lines(parser, stdin_source(read_ahead)),
            }
        }
        StreamInput::Csv(Some(path)) => target.accept(csv_members(
            file_reader("from-csv", path)?,
            CsvPlan::Project(projection),
        )),
        StreamInput::Csv(None) => target.accept(csv_members(
            stdin_reader(read_ahead),
            CsvPlan::Project(projection),
        )),
        StreamInput::Array(Some(path)) => {
            target.accept_array(file_reader("from-json", path)?, projection)
        }
        StreamInput::Array(None) => target.accept_array(stdin_reader(read_ahead), projection),
    })
}

fn stdin_reader(read_ahead: bool) -> crate::stream::BoundedFdReader {
    crate::stream::BoundedFdReader::new(
        0,
        read_ahead,
        crate::pipeline_data::MAX_VALUE_PIPE_INPUT_BYTES,
    )
}

pub(super) fn read_document(name: &str, path: &str) -> Result<Vec<u8>, i32> {
    crate::io_guard::read_regular_file_following(Path::new(path), MAX_OPEN_FILE_BYTES).map_err(
        |error| {
            crate::io_guard::diagnostic(format_args!("{name}: {path}: {error}"));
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
            "from-json" | "from-ndjson" | "open" => {
                BufReader::with_capacity(super::json_array::BUFFER_BYTES, file)
            }
            _ => BufReader::new(file),
        })
        .map_err(|error| {
            crate::io_guard::diagnostic(format_args!("{name}: {path}: {error}"));
            1
        })
}

pub(super) fn document_bytes(
    name: &str,
    input: PipelineData,
    args: &[String],
) -> Result<Vec<u8>, i32> {
    document_input(name, input, reader_args(name, args).map_err(usage)?.path)
}

pub(crate) fn document_input(
    name: &str,
    input: PipelineData,
    path: Option<&str>,
) -> Result<Vec<u8>, i32> {
    if let Some(path) = path {
        return read_document(name, path);
    }
    match input.materialize_deferred_values()? {
        PipelineData::Empty => Ok(Vec::new()),
        PipelineData::Bytes(bytes) => Ok(bytes),
        _ => {
            crate::io_guard::diagnostic(format_args!("{name}: expected text input"));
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

pub(super) fn sorted_stream(
    source: StreamInput<'_>,
    read_ahead: bool,
    order: RecordOrder,
) -> Result<PipelineData, i32> {
    match source {
        StreamInput::Ndjson {
            command,
            path,
            strict,
        } => {
            let format = LineFormat::Ordered {
                strict,
                order: Box::new(order),
            };
            match path {
                Some(path) => file_lines(command, path, format),
                None => Ok(lines_from_stdin(format, read_ahead)),
            }
        }
        StreamInput::Csv(Some(path)) => Ok(sorted_csv(file_reader("from-csv", path)?, order)),
        StreamInput::Csv(None) => Ok(sorted_csv(stdin_reader(read_ahead), order)),
        StreamInput::Array(Some(path)) => Ok(super::json_array::ordered_rows(
            file_reader("from-json", path)?,
            order,
        )),
        StreamInput::Array(None) => Ok(super::json_array::ordered_rows(
            stdin_reader(read_ahead),
            order,
        )),
    }
}

fn line_stream(
    format: LineFormat,
    mut next: impl FnMut(&mut LineParser) -> Option<Value> + Send + 'static,
) -> PipelineData {
    let mut parser = LineParser::new(format);
    if matches!(parser.format, LineFormat::Ordered { .. }) {
        // The sort is a barrier. Its first pull validates all input using
        // the same line framing, limits and failure tracking as normal rows.
        let rows = std::iter::once_with(move || {
            let row = next(&mut parser);
            debug_assert!(row.is_none());
            let LineFormat::Ordered { order, .. } = parser.format else {
                unreachable!()
            };
            if crate::pipeline_data::check_stream_completion().is_err() {
                return Box::new(std::iter::empty()) as ValueStream;
            }
            order.finish_json()
        });
        return PipelineData::Stream(Box::new(rows.flatten()));
    }
    PipelineData::Stream(Box::new(line_rows(parser, next)))
}

fn line_rows(
    mut parser: LineParser,
    mut next: impl FnMut(&mut LineParser) -> Option<Value>,
) -> impl Iterator<Item = Value> {
    std::iter::from_fn(move || next(&mut parser)).fuse()
}

fn file_lines(name: &'static str, path: &str, format: LineFormat) -> Result<PipelineData, i32> {
    Ok(line_stream(format, file_source(name, path)?))
}

fn file_source(
    name: &'static str,
    path: &str,
) -> Result<impl FnMut(&mut LineParser) -> Option<Value> + Send + 'static, i32> {
    let mut reader = file_reader(name, path)?;
    let mut line = Vec::new();
    Ok(move |parser: &mut LineParser| {
        while !parser.finished && crate::signal::pending_status().is_none() {
            // Include the first line of each new buffer in the batch. Only
            // split lines and a final line without LF need copying.
            let bytes = match reader.fill_buf() {
                Ok([]) => return None,
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    record_stream_failure(format!("{name}: {error}"));
                    return None;
                }
            };
            let bytes = &bytes[..bytes.len().min(MAX_OPEN_FILE_BYTES)];
            if let Some((value, len)) = parser.buffered_projection(bytes) {
                reader.consume(len);
                if value.is_some() {
                    return value;
                }
                continue;
            }
            if let Some(end) = memchr::memchr(b'\n', bytes) {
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
    })
}

fn lines_from_stdin(format: LineFormat, read_ahead: bool) -> PipelineData {
    line_stream(format, stdin_source(read_ahead))
}

fn stdin_source(read_ahead: bool) -> impl FnMut(&mut LineParser) -> Option<Value> {
    use crate::pipeline_data::{record_stream_failure, MAX_VALUE_PIPE_INPUT_BYTES};
    use crate::stream::{RecordReadError, RecordReader};

    let mut reader = RecordReader::new(0, read_ahead, MAX_VALUE_PIPE_INPUT_BYTES);
    let mut remaining = MAX_VALUE_PIPE_INPUT_BYTES;
    move |parser: &mut LineParser| {
        while !parser.finished && crate::signal::pending_status().is_none() {
            let bytes = reader.buffer();
            let bytes = &bytes[..bytes.len().min(remaining)];
            if let Some((value, len)) = parser.buffered_projection(bytes) {
                reader.consume(len);
                remaining -= len;
                if value.is_some() {
                    return value;
                }
                continue;
            }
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
    }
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
    Ordered {
        strict: bool,
        order: Box<RecordOrder>,
    },
}

pub(crate) struct LineParser {
    fold: Option<Box<super::JsonReduction>>,
    line_number: usize,
    failed_window: usize,
    format: LineFormat,
    finished: bool,
}

impl LineParser {
    fn new(format: LineFormat) -> Self {
        Self {
            fold: None,
            line_number: 0,
            failed_window: 0,
            format,
            finished: false,
        }
    }

    fn strict(&self) -> bool {
        matches!(
            self.format,
            LineFormat::Json { strict: true, .. } | LineFormat::Ordered { strict: true, .. }
        )
    }

    fn fail(&mut self, column: usize, detail: impl std::fmt::Display) {
        if self.strict() {
            self.finished = true;
            crate::pipeline_data::record_stream_failure(format!(
                "from-ndjson: line {}, column {column}: {detail}",
                self.line_number
            ));
        }
    }

    /// A compact object is not a complete line until LF or CRLF follows.
    #[inline]
    fn line_length(bytes: &[u8], used: usize) -> Option<usize> {
        match &bytes[used..] {
            [b'\n', ..] => Some(used + 1),
            [b'\r', b'\n', ..] => Some(used + 2),
            _ => None,
        }
    }

    /// Keep the layout scanner's per-buffer scratch space off the stack
    /// of lazy readers and filtered reductions.
    #[inline(never)]
    fn buffered_numbers(
        numbers: &StreamProjection,
        fold: &mut super::JsonReduction,
        bytes: &[u8],
        line_number: &mut usize,
    ) -> usize {
        let visitor = numbers.visitor();
        let mut rows = 0;
        let rest =
            if let (StreamProjection::Field(_), Some((sum, n))) = (numbers, fold.integer_total()) {
                // The field scanner only accepts rows with a matching integer.
                // Keep the subtotal local and poll for interruption at every row.
                let mut subtotal = 0i128;
                let tail = Self::integer_lines(visitor, bytes, |number| {
                    subtotal += i128::from(number.expect("integer field"));
                    rows += 1;
                });
                *sum += subtotal;
                *n += rows as u64;
                tail
            } else if let Some(n) = fold.count_total() {
                let tail = Self::integer_lines(visitor, bytes, |_| rows += 1);
                *n += rows as u64;
                tail
            } else {
                let mut push = fold.number_sink();
                Self::integer_lines(visitor, bytes, |number| {
                    push(number.map(NumericValue::Int));
                    rows += 1;
                })
            };
        *line_number += rows;
        let used = bytes.len() - rest.len();
        if rest.is_empty() {
            return used;
        }
        used + if rest.len() < NumberProjection::MIN_INTEGER_RUN_BYTES {
            Self::number_lines(rest, line_number, fold, |input| visitor.plain_object(input))
        } else {
            Self::layout_lines(rest, line_number, fold, visitor)
        }
    }

    /// A digit boundary can invalidate several stable layouts at once.
    /// Allow one restart after a short run. Thereafter require 4 KiB of
    /// progress per restart so that irregular input falls back promptly.
    #[inline]
    fn integer_lines<'a>(
        visitor: NumberProjection<'_>,
        mut bytes: &'a [u8],
        mut push: impl FnMut(Option<i64>),
    ) -> &'a [u8] {
        let mut retry = true;
        loop {
            let tail = visitor.integer_rows(bytes, JsonRecordEnd::Line, |number| {
                push(number);
                crate::signal::pending_status().is_none()
            });
            let used = bytes.len() - tail.len();
            if used == 0
                || tail.len() < NumberProjection::MIN_INTEGER_RUN_BYTES
                || crate::signal::pending_status().is_some()
                || (used < 4096 && !std::mem::take(&mut retry))
            {
                return tail;
            }
            bytes = tail;
        }
    }

    // The layout cache occupies several KiB. Materialize it only for
    // sizable inputs which did not follow the integer layouts.
    #[inline(never)]
    fn layout_lines(
        bytes: &[u8],
        line_number: &mut usize,
        fold: &mut super::JsonReduction,
        visitor: NumberProjection<'_>,
    ) -> usize {
        Self::number_lines(bytes, line_number, fold, visitor.buffered_objects())
    }

    #[inline]
    fn number_lines<'a>(
        bytes: &'a [u8],
        line_number: &mut usize,
        fold: &mut super::JsonReduction,
        mut scan: impl FnMut(&'a [u8]) -> Option<(Option<NumericValue>, usize)>,
    ) -> usize {
        let mut rest = bytes;
        let mut rows = 0;
        let mut push = fold.number_sink();
        while !rest.is_empty() && crate::signal::pending_status().is_none() {
            let Some((number, used)) = scan(rest) else {
                break;
            };
            let Some(len) = Self::line_length(rest, used) else {
                break;
            };
            push(number);
            rows += 1;
            rest = &rest[len..];
        }
        *line_number += rows;
        bytes.len() - rest.len()
    }

    /// Fold a run of complete compact records directly from a single
    /// bounded buffer. Stop before the first unsupported row, including
    /// split CRLF and trailing junk, so normal line framing can resume.
    #[inline]
    fn buffered_projection(&mut self, bytes: &[u8]) -> Option<(Option<Value>, usize)> {
        if bytes.is_empty() {
            return None;
        }
        let LineFormat::Json {
            projection: Some(plan),
            ..
        } = &mut self.format
        else {
            return None;
        };
        if matches!(plan, RowProjection::Columns(_)) || self.fold.is_some() {
            // parse_line already tries the compact decoder. After a failed
            // batch, use the remaining length as a hint. Retry when the
            // buffer grows, 4 KiB pass or a compact line is recognized.
            if self.failed_window >= bytes.len() && self.failed_window - bytes.len() < 4096 {
                return None;
            }
            if let (RowProjection::Reduce(numbers), Some(fold)) = (&*plan, &mut self.fold) {
                let consumed = Self::buffered_numbers(numbers, fold, bytes, &mut self.line_number);
                // Even a successful run already probed its first
                // unconsumed line. Frame that line before trying again.
                self.failed_window = bytes.len() - consumed;
                return (consumed != 0).then_some((None, consumed));
            }
            let end = JsonRecordEnd::Line;
            let mut rest = match (&*plan, &mut self.fold) {
                (RowProjection::Filter(test), Some(fold)) => {
                    test.fold_integer_rows(bytes, end, &mut self.line_number, fold)
                }
                (RowProjection::Columns(columns), Some(fold)) => {
                    columns.fold_integer_rows(bytes, end, &mut self.line_number, fold.number_sink())
                }
                _ => bytes,
            };
            let mut push = self.fold.as_mut().map(|fold| fold.number_sink());
            while !rest.is_empty() && crate::signal::pending_status().is_none() {
                let Some((value, used)) = plan.compact_prefix(rest) else {
                    break;
                };
                let Some(len) = Self::line_length(rest, used) else {
                    break;
                };
                self.line_number += 1;
                rest = &rest[len..];
                if let Some(value) = value {
                    let Some(push) = &mut push else {
                        // Lazy readers must stop at the first match.
                        return Some((Some(value), bytes.len() - rest.len()));
                    };
                    // A matching null counts as a row. A rejection never does.
                    push(value.as_number());
                }
            }
            // Leave a split line or unsupported record for normal framing
            // and strict diagnostics, even when its predicate would fail.
            let consumed = bytes.len() - rest.len();
            self.failed_window = if consumed == 0 && push.is_some() {
                bytes.len()
            } else {
                0
            };
            return (consumed != 0).then_some((None, consumed));
        }
        let (value, used) = plan.compact_prefix(bytes)?;
        let len = Self::line_length(bytes, used)?;
        self.line_number += 1;
        Some((value, len))
    }

    #[inline]
    fn parse_line(&mut self, bytes: &[u8]) -> Option<Value> {
        self.line_number += 1;
        if matches!(self.format, LineFormat::Text) {
            // Match the existing byte-to-text bridge, including empty lines,
            // literal CRs, and replacement characters for invalid UTF-8.
            let text = match std::str::from_utf8(bytes) {
                Ok(line) => line.to_owned(),
                Err(_) => String::from_utf8_lossy(bytes).into_owned(),
            };
            return Some(Value::String(text));
        }
        let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
        match &mut self.format {
            LineFormat::Json {
                projection: Some(plan),
                ..
            } => {
                if let Some((value, used)) = plan.compact_prefix(bytes) {
                    if used == bytes.len() {
                        // An isolated general record must not hold back the
                        // next run of compact rows for an entire window.
                        self.failed_window = 0;
                        return value;
                    }
                }
            }
            LineFormat::Ordered { order, .. } => {
                // A sort folds many buffered records in one iterator pull.
                // Keep it interruptible between records as well as on refill.
                if crate::signal::pending_status().is_some() {
                    self.finished = true;
                    return None;
                }
                if order.compact_line(bytes) {
                    return None;
                }
            }
            _ => {}
        }
        self.decode_json(bytes)
    }

    fn decode_json(&mut self, bytes: &[u8]) -> Option<Value> {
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
        let value = match &mut self.format {
            LineFormat::Ordered { order, .. } => order.decode_line(line).map(|()| None),
            LineFormat::Json {
                projection: Some(plan),
                ..
            } => match plan.initial() {
                Some(first) => {
                    serde_json::from_str(line).map(|JsonValueInput(row)| first.first_record(row))
                }
                None => plan.decode_line(line),
            },
            _ => serde_json::from_str(line).map(|JsonValueInput(value)| Some(value)),
        };
        match value {
            Ok(value) => value,
            Err(error) if self.strict() => {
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
        crate::io_guard::diagnostic(format_args!(
            "from-csv: invalid UTF-8 at byte {}",
            error.valid_up_to() + 1
        ));
        1
    })?;
    let mut rows = crate::structured::csv_records(s);
    let report_error = |error| {
        crate::io_guard::diagnostic(format_args!("from-csv: {error}"));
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

/// Map header positions to the consumer's slots once. Short records
/// supply empty strings for known columns and nulls for missing headers.
struct CsvProjection {
    plan: Box<ColumnProjection>,
    positions: Vec<Option<usize>>,
    defaults: Vec<Value>,
    scratch: Vec<Value>,
    has_required: bool,
    first_headers: Option<Vec<String>>,
}

impl CsvProjection {
    fn new(plan: Box<ColumnProjection>, header: crate::structured::CsvRecord<'_>) -> Self {
        let positions: Vec<_> = header
            .fields
            .iter()
            .map(|field| plan.fields.get_index_of(field.as_ref()))
            .collect();
        let has_required = plan.required().is_none_or(|i| positions.contains(&Some(i)));
        let mut defaults = vec![Value::Null; plan.fields.len()];
        for &i in positions.iter().flatten() {
            if !plan.fields[i] {
                defaults[i] = Value::String(String::new());
            }
        }
        let first_headers = plan.needs_record().then(|| csv_headers(header));
        Self {
            plan,
            positions,
            defaults,
            scratch: Vec::new(),
            has_required,
            first_headers,
        }
    }

    fn parse(
        &mut self,
        schema: &mut crate::structured::CsvSchema,
        text: &str,
    ) -> io::Result<Option<Value>> {
        // A scalar output or a rejected group leaves the row allocation
        // available for the next record. Reset short rows to header defaults.
        self.scratch.clone_from(&self.defaults);
        let (blank, rest) = schema.visit_record(text, |index, cell| {
            if let Some(&Some(i)) = self.positions.get(index) {
                self.scratch[i] = if self.plan.fields[i] {
                    csv_number(&cell).unwrap_or(Value::Null)
                } else {
                    csv_cell(cell)
                };
            }
        })?;
        debug_assert!(rest.is_empty());
        if blank || !self.has_required {
            return Ok(None);
        }
        if self.first_headers.is_some() {
            if !self.plan.accepts(&self.scratch) {
                return Ok(None);
            }
            // Strict get uses the selected cell and the header names for
            // suggestions. Only the first matching row needs those names.
            let headers = self.first_headers.take().unwrap();
            let row = headers
                .into_iter()
                .zip(&self.positions)
                .map(|(key, slot)| {
                    let cell = slot.map_or(Value::Null, |i| {
                        std::mem::replace(&mut self.scratch[i], Value::Null)
                    });
                    (key, cell)
                })
                .collect();
            return Ok(self.plan.first_record(Value::Record(row)));
        }
        Ok(self.plan.select(&mut self.scratch))
    }
}

/// All CSV consumers share record boundaries, error reporting and the
/// decision to leave unread input for the next command.
struct CsvInput<R> {
    reader: R,
    framing: CsvFraming,
    buf: Vec<u8>,
}

impl<R: BufRead> CsvInput<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            framing: CsvFraming::default(),
            buf: Vec::new(),
        }
    }

    fn next_with(
        &mut self,
        mut parse: impl FnMut(&[u8], bool) -> io::Result<Option<Value>>,
    ) -> Option<Value> {
        loop {
            match self
                .framing
                .read(&mut self.reader, &mut self.buf, &mut parse)
            {
                Ok(Some(Some(value))) => return Some(value),
                Ok(Some(None)) => continue,
                Ok(None) => return None,
                Err(error) => {
                    if error.kind() != io::ErrorKind::Interrupted
                        || crate::signal::pending_status().is_none()
                    {
                        record_stream_failure(format!("from-csv: {error}"));
                    }
                    return None;
                }
            }
        }
    }
}

fn csv_text(bytes: &[u8], header: bool) -> io::Result<&str> {
    let text = std::str::from_utf8(bytes).map_err(|error| {
        io::Error::other(format!(
            "invalid UTF-8 at byte {} of record",
            error.valid_up_to() + 1
        ))
    })?;
    Ok(if header {
        text.strip_prefix('\u{feff}').unwrap_or(text)
    } else {
        text
    })
}

fn csv_headers(header: crate::structured::CsvRecord<'_>) -> Vec<String> {
    header
        .fields
        .into_iter()
        .map(|name| name.into_owned())
        .collect()
}

/// Sort only after validating every record. Keep the header and schema
/// for decoding retained rows with the same rules as normal CSV input.
fn sorted_csv(reader: impl BufRead + Send + 'static, mut order: RecordOrder) -> PipelineData {
    let rows = std::iter::once_with(move || {
        let mut schema = crate::structured::CsvSchema::default();
        let mut headers = None;
        let mut column = None;
        CsvInput::new(reader).next_with(|bytes, has_quotes| {
            let text = csv_text(bytes, headers.is_none())?;
            if text.is_empty() {
                return Ok(None);
            }
            let Some(names) = &headers else {
                let (header, _) = schema.parse(text)?;
                column = header.fields.iter().position(|name| name == order.field());
                headers = Some(csv_headers(header));
                return Ok(None);
            };
            if order.needs_record(bytes.len()) {
                let (row, _) = schema.parse(text)?;
                if !row.blank {
                    order.push_row(csv_value(names, row));
                }
            } else {
                let (blank, cell) = schema.project_record(text, column, has_quotes)?;
                if !blank {
                    // A short row has an empty cell. An absent header has
                    // no key, which has a different position in sort-by.
                    let key = column.map(|_| csv_cell(cell.unwrap_or_default()));
                    order.push(key, bytes);
                }
            }
            Ok(None)
        });
        if crate::pipeline_data::check_stream_completion().is_err() {
            return Box::new(std::iter::empty()) as ValueStream;
        }
        let headers = headers.unwrap_or_default();
        order.finish_with(move |bytes| {
            let (row, _) = schema.parse(csv_text(bytes, false)?)?;
            Ok::<_, io::Error>(csv_value(&headers, row))
        })
    });
    PipelineData::Stream(Box::new(rows.flatten()))
}

pub(crate) enum CsvFields {
    Select(Vec<String>),
    Reject(Vec<String>),
}

impl CsvFields {
    /// Resolve names once after the reader has validated the full header.
    /// A selected name appears at most once, at its first requested position.
    fn resolve(self, header: crate::structured::CsvRecord<'_>) -> Vec<(usize, String)> {
        match self {
            Self::Select(names) => {
                let mut indices: std::collections::HashMap<_, _> = header
                    .fields
                    .iter()
                    .enumerate()
                    .map(|(i, key)| (key.as_ref(), i))
                    .collect();
                names
                    .into_iter()
                    .filter_map(|key| indices.remove(key.as_str()).map(|i| (i, key)))
                    .collect()
            }
            Self::Reject(names) => {
                let rejected: std::collections::HashSet<_> = names.into_iter().collect();
                header
                    .fields
                    .into_iter()
                    .enumerate()
                    .filter(|(_, key)| !rejected.contains(key.as_ref()))
                    .map(|(i, key)| (i, key.into_owned()))
                    .collect()
            }
        }
    }

    pub(crate) fn read(self, path: Option<&str>, read_ahead: bool) -> Result<PipelineData, i32> {
        Ok(match path {
            Some(path) => csv_rows(file_reader("from-csv", path)?, Some(self)),
            None => csv_rows(stdin_reader(read_ahead), Some(self)),
        })
    }
}

enum CsvPlan {
    Table(Option<CsvFields>),
    Project(RowProjection),
}

enum CsvColumns {
    Records(Vec<String>),
    Subset(Vec<(usize, String)>),
    Columns(CsvProjection),
    // A count, a missing field or a scalar fold over records needs no
    // numeric cell. Emit null once per nonblank row in all three cases.
    Projected(Option<usize>),
    Filtered(Option<usize>, Box<super::FieldComparison>),
}

fn csv_rows(reader: impl BufRead + Send + 'static, fields: Option<CsvFields>) -> PipelineData {
    PipelineData::Stream(Box::new(csv_members(reader, CsvPlan::Table(fields))))
}

fn csv_members(reader: impl BufRead, plan: CsvPlan) -> impl Iterator<Item = Value> {
    let mut schema = crate::structured::CsvSchema::default();
    let mut input = CsvInput::new(reader);
    let mut columns = None;
    let mut plan = Some(plan);
    let mut parse = move |bytes: &[u8], has_quotes: bool| -> io::Result<Option<Value>> {
        if !has_quotes && matches!(columns, Some(CsvColumns::Projected(None))) {
            if let Some(nonblank) = schema.count_ascii_record(bytes)? {
                return Ok(nonblank.then_some(Value::Null));
            }
        }
        let text = csv_text(bytes, columns.is_none())?;
        if text.is_empty() {
            return Ok(None);
        }
        match &mut columns {
            None => {
                let (header, rest) = schema.parse(text)?;
                debug_assert!(rest.is_empty());
                columns = Some(match plan.take().expect("first CSV header") {
                    CsvPlan::Table(None) => CsvColumns::Records(csv_headers(header)),
                    CsvPlan::Table(Some(fields)) => CsvColumns::Subset(fields.resolve(header)),
                    CsvPlan::Project(RowProjection::Columns(plan)) => {
                        CsvColumns::Columns(CsvProjection::new(plan, header))
                    }
                    CsvPlan::Project(RowProjection::Filter(test)) => CsvColumns::Filtered(
                        header.fields.iter().position(|field| field == &test.field),
                        test,
                    ),
                    CsvPlan::Project(RowProjection::Reduce(StreamProjection::Field(name))) => {
                        CsvColumns::Projected(header.fields.iter().position(|field| field == &name))
                    }
                    CsvPlan::Project(_) => CsvColumns::Projected(None),
                });
            }
            Some(CsvColumns::Columns(fields)) => return fields.parse(&mut schema, text),
            Some(CsvColumns::Records(headers)) => {
                let (row, rest) = schema.parse(text)?;
                debug_assert!(rest.is_empty());
                if !row.blank {
                    return Ok(Some(csv_value(headers, row)));
                }
            }
            Some(CsvColumns::Subset(fields)) => {
                // Parse the whole row before selecting any cells so extra fields
                // and bad quoting in discarded columns keep their diagnostics.
                let (mut row, rest) = schema.parse(text)?;
                debug_assert!(rest.is_empty());
                if !row.blank {
                    let mut record = IndexMap::with_capacity(fields.len());
                    for (i, key) in fields {
                        let cell = row
                            .fields
                            .get_mut(*i)
                            .map(std::mem::take)
                            .unwrap_or_default();
                        record.insert(key.clone(), csv_cell(cell));
                    }
                    return Ok(Some(Value::Record(record)));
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
    std::iter::from_fn(move || input.next_with(&mut parse)).fuse()
}

#[cfg(test)]
mod reader_tests {
    use super::{CsvFraming, LineFormat, LineParser, RowProjection, StreamProjection, Value};
    use std::io::{self, BufReader, Read};

    #[test]
    fn line_projection_requires_the_whole_record() {
        let mut parser = LineParser::new(LineFormat::Json {
            strict: true,
            projection: Some(RowProjection::Reduce(StreamProjection::Field("n".into()))),
        });
        for input in [r#"{"n":4}{}"#, r#"{"n":4},"#, r#"{"n":4,"x":1e999}"#] {
            let expected = serde_json::from_str::<serde_json::Value>(input).unwrap_err();
            assert!(parser
                .buffered_projection(format!("{input}\n").as_bytes())
                .is_none());
            let LineFormat::Json {
                projection: Some(plan),
                ..
            } = &parser.format
            else {
                unreachable!()
            };
            let actual = plan.decode_line(input).unwrap_err();
            assert_eq!(actual.to_string(), expected.to_string(), "{input}");
        }
        let bytes = b"{\"n\":4}\r\n{\"n\":2}\ntail";
        for end in 0..9 {
            assert!(parser.buffered_projection(&bytes[..end]).is_none());
        }
        assert_eq!(parser.line_number, 0);
        assert_eq!(
            parser.buffered_projection(bytes),
            Some((Some(Value::Int(4)), 9))
        );
        assert_eq!(
            parser.buffered_projection(&bytes[9..]),
            Some((Some(Value::Int(2)), 8))
        );
        assert_eq!(parser.line_number, 2);
    }

    #[test]
    fn integer_lines_resume_across_width_changes_and_limit_retries() {
        use crate::value::NumberProjection;

        let field = NumberProjection::Field("n");
        let input: String = (1..2000).map(|n| format!("{{\"n\":{n}}}\n")).collect();
        let mut seen = 0;
        let rest = LineParser::integer_lines(field, input.as_bytes(), |n| {
            seen += 1;
            assert_eq!(n, Some(seen));
        });
        assert!(rest.len() < NumberProjection::MIN_INTEGER_RUN_BYTES);
        assert!(rest.starts_with(format!("{{\"n\":{}}}\n", seen + 1).as_bytes()));

        // Each line changes the first key, exhausting the rotating slots.
        // Only two sets of eight may be tried before the normal scanner.
        let input: String = (0..100)
            .map(|n| format!("{{\"key{n}\":0,\"n\":{n}}}\n"))
            .collect();
        let mut seen = 0;
        let rest = LineParser::integer_lines(field, input.as_bytes(), |n| {
            assert_eq!(n, Some(seen));
            seen += 1;
        });
        assert_eq!(seen, 16);
        assert!(rest.starts_with(b"{\"key16\":"));
    }

    #[test]
    fn numeric_tails_validate_duplicate_fields_and_split_terminators() {
        use crate::value_builtins::JsonReduction;

        let row = b"{\"n\":1,\"n\":2}\r\n";
        let prefix = row.repeat(16);
        // A valid numeric prefix of the last line cannot hide trailing junk.
        let mut input = prefix.clone();
        input.extend_from_slice(b"{\"n\":3}x\n");
        for end in 0..=input.len() {
            let mut sum = JsonReduction::new("math", &["sum".into(), "n".into()]).unwrap();
            let mut parser = LineParser::new(LineFormat::Json {
                strict: true,
                projection: sum.stream_projection(None),
            });
            parser.fold = Some(Box::new(sum));
            let count = prefix.len().min(end) / row.len();
            let expected = (count != 0).then_some((None, count * row.len()));
            assert_eq!(parser.buffered_projection(&input[..end]), expected, "{end}");
            assert_eq!(parser.line_number, count);
            let (total, n) = parser.fold.as_mut().unwrap().integer_total().unwrap();
            assert_eq!((*total, *n), (2 * count as i128, count as u64));
        }
    }

    #[test]
    fn numeric_batches_resume_after_general_json_without_skipping_a_record() {
        use crate::value_builtins::JsonReduction;

        let mut sum = JsonReduction::new("math", &["sum".into(), "n".into()]).unwrap();
        let mut parser = LineParser::new(LineFormat::Json {
            strict: true,
            projection: sum.stream_projection(None),
        });
        parser.fold = Some(Box::new(sum));
        let nested = "{\"n\":3,\"meta\":[1]}\n";
        let escaped = "{\"\\u006e\":5}\r\n";
        let compact = "{\"n\":7}\n";
        let run = compact.repeat(64);
        let input = format!("{nested}{escaped}{run}");
        let mut bytes = input.as_bytes();
        for line in [nested, escaped, compact] {
            assert!(parser.buffered_projection(bytes).is_none());
            // Only the first miss should try to learn a layout.
            assert_eq!(parser.failed_window, input.len());
            let row = parser.parse_line(&bytes[..line.len() - 1]).unwrap();
            parser.fold.as_mut().unwrap().push_projected(&row);
            bytes = &bytes[line.len()..];
        }
        assert_eq!(parser.buffered_projection(bytes), Some((None, bytes.len())));
        assert_eq!(parser.line_number, 66);
        let (total, n) = parser.fold.as_mut().unwrap().integer_total().unwrap();
        assert_eq!((*total, *n), (3 + 5 + 7 * 64, 66));
    }

    #[test]
    fn integer_runs_resume_the_same_fold_and_leave_bad_or_split_lines_unread() {
        use crate::value_builtins::JsonReduction;

        let row = "{\"n\":-1,\"n\":42}\r\n";
        let prefix = format!(
            "{}{{\"n\":0.25}}\n{{\"x\":2}}\n{{\"n\":null}}\n{{\"n\":\"-2\"}}\n{}",
            row.repeat(16),
            row.repeat(8)
        );
        for tail in [
            "{\"n\":42}\r",
            "{\"n\":42}",
            "{\"n\":42}junk\n",
            "{\"n\":42,\"x\":01}\n",
        ] {
            let mut sum = JsonReduction::new("math", &["sum".into(), "n".into()]).unwrap();
            let mut parser = LineParser::new(LineFormat::Json {
                strict: true,
                projection: sum.stream_projection(None),
            });
            parser.fold = Some(Box::new(sum));
            let input = format!("{prefix}{tail}");
            assert_eq!(
                parser.buffered_projection(input.as_bytes()),
                Some((None, prefix.len()))
            );
            assert_eq!(parser.line_number, 28);
            assert!(parser.buffered_projection(tail.as_bytes()).is_none());
            assert_eq!(parser.line_number, 28);
            let result = parser.fold.unwrap().finish_standalone().unwrap();
            assert_eq!(result, Value::Float(1006.25));
        }
    }

    #[test]
    fn same_field_get_batches_reductions_but_keeps_prefix_reads_lazy() {
        use crate::value_builtins::{FieldComparison, GetColumn, JsonReduction};

        let plan = || {
            let test = FieldComparison::new("n", "-gt", "5").unwrap();
            let column = GetColumn::new(&["n".into()], Some(test)).unwrap();
            LineParser::new(LineFormat::Json {
                strict: true,
                projection: Some(column.stream()),
            })
        };
        let row = "{\"n\":8}\r\n";
        let complete = format!("{row}{{\"n\":2}}\r\n").repeat(256);
        let bytes = format!("{complete}{{\"n\":9}}\r");
        let mut lazy = plan();
        assert_eq!(
            lazy.buffered_projection(bytes.as_bytes()),
            Some((Some(Value::Int(8)), row.len()))
        );
        assert_eq!(lazy.line_number, 1);

        let mut eager = plan();
        let sum = JsonReduction::new("math", &["sum".into()]).unwrap();
        eager.fold = Some(Box::new(sum));
        assert_eq!(
            eager.buffered_projection(bytes.as_bytes()),
            Some((None, complete.len()))
        );
        assert_eq!(eager.line_number, 512);
        let (total, n) = eager.fold.as_mut().unwrap().integer_total().unwrap();
        assert_eq!((*total, *n), (2048, 256));
    }

    #[test]
    fn buffered_filter_consumes_a_rejected_line_without_emitting_a_number() {
        let filter = crate::value_builtins::FieldComparison::new("n", "-gt", "1").unwrap();
        let mut parser = LineParser::new(LineFormat::Json {
            strict: true,
            projection: Some(RowProjection::Filter(Box::new(filter))),
        });
        let bytes = b"{\"n\":0}\r\n{\"n\":2}\n";
        assert!(parser.buffered_projection(&bytes[..8]).is_none());
        assert_eq!(parser.line_number, 0);
        assert_eq!(parser.buffered_projection(bytes), Some((None, 9)));
        assert_eq!(
            parser.buffered_projection(&bytes[9..]),
            Some((Some(Value::Int(2)), 8))
        );
        assert_eq!(parser.line_number, 2);
    }

    #[test]
    fn buffered_columns_skip_rejections_but_stop_at_the_first_match_or_bad_line() {
        use crate::value_builtins::{FieldComparison, JsonReduction};

        let filter = FieldComparison::new("status", "-ge", "500").unwrap();
        let mut sum = JsonReduction::new("math", &["sum".into(), "ms".into()]).unwrap();
        let mut parser = LineParser::new(LineFormat::Json {
            strict: true,
            projection: sum.stream_projection(Some(filter)),
        });
        let rejected = "{\"ms\": 1}\r\n{\"status\": 503, \"status\": 200}\n";
        let matched = "{\"status\": 503, \"ms\": 7}\r\n";
        let input = format!("{rejected}{matched}{matched}");
        assert_eq!(
            parser.buffered_projection(input.as_bytes()),
            Some((Some(Value::Int(7)), rejected.len() + matched.len()))
        );
        assert_eq!(parser.line_number, 3);

        for tail in [
            "{\"status\": 200}\r",
            "{\"status\": 200}junk\n",
            "{\"status\": 200, \"x\": 01}\n",
        ] {
            let input = format!("{rejected}{tail}");
            let before = parser.line_number;
            assert_eq!(
                parser.buffered_projection(input.as_bytes()),
                Some((None, rejected.len()))
            );
            assert!(parser.buffered_projection(tail.as_bytes()).is_none());
            assert_eq!(parser.line_number, before + 2);
        }
    }

    #[test]
    fn integer_predicates_agree_with_general_numeric_and_display_comparisons() {
        use crate::value_builtins::FieldComparison;

        for op in ["==", "!=", "=~", "-gt", "-ge", "-lt", "-le"] {
            for rhs in [
                "0",
                "-0",
                "01",
                "+1",
                "-1",
                "1.5",
                "NaN",
                "text",
                "9007199254740992.0",
                "9007199254740993",
                "-9223372036854775808",
                "9223372036854775807",
                "9223372036854775808",
            ] {
                let test = FieldComparison::new("key", op, rhs).unwrap();
                for key in [i64::MIN, -1, 0, 1, 2, 9_007_199_254_740_993, i64::MAX] {
                    assert_eq!(
                        test.matches_integer(key),
                        test.matches_value(&Value::Int(key)),
                        "{key} {op} {rhs}"
                    );
                }
            }
        }
    }

    #[test]
    fn integer_filters_validate_rejected_rows_and_use_both_last_keys() {
        use crate::value_builtins::{FieldComparison, JsonReduction};

        let accepted = "{\"地区\": \"华东\", \"p\": 200, \"ms\": 99, \"p\": 503, \"ms\": -3}\r\n";
        let rejected = "{\"地区\": \"华东\", \"p\": 503, \"ms\": 88, \"p\": 200, \"ms\": -4}\r\n";
        let prefix = format!("{}{}", accepted.repeat(12), rejected.repeat(8));
        for tail in [
            rejected.replace("88", "08"),
            rejected.replace("88", "1e999"),
            rejected.replace("\r\n", "junk\n"),
            rejected.trim_end_matches('\n').to_owned(),
        ] {
            let filter = FieldComparison::new("p", "-ge", "500").unwrap();
            let mut reducer = JsonReduction::new("math", &["sum".into(), "ms".into()]).unwrap();
            let mut parser = LineParser::new(LineFormat::Json {
                strict: true,
                projection: reducer.stream_projection(Some(filter)),
            });
            parser.fold = Some(Box::new(reducer));
            let mut input = format!("{prefix}{tail}");
            if tail.ends_with('\n') {
                input.push_str(&accepted.repeat(4));
            }
            assert_eq!(
                parser.buffered_projection(input.as_bytes()),
                Some((None, prefix.len()))
            );
            assert_eq!(parser.line_number, 20);
            let (total, n) = parser.fold.as_mut().unwrap().integer_total().unwrap();
            assert_eq!((*total, *n), (-36, 12));
        }
    }

    #[test]
    fn filtered_folds_consume_multiple_matches_but_leave_a_partial_line_uncommitted() {
        use crate::value_builtins::{FieldComparison, JsonReduction};

        let prefix = concat!(
            "{\"status\": 503, \"ms\": 7}\r\n",
            "{\"status\": 200, \"ms\": 99}\n",
            "{\"status\": 500, \"ms\": null}\n",
            "{\"ms\": 3, \"status\": 501}\n",
            "{\"status\": 502}\n",
            "{\"ms\": 100}\n",
        );
        let input = format!("{prefix}{{\"status\": 503, \"ms\": 11}}\r");
        for (name, args, expected) in [
            ("math", vec!["sum".into(), "ms".into()], 10),
            ("count", vec![], 4),
        ] {
            let filter = FieldComparison::new("status", "-ge", "500").unwrap();
            let mut reducer = JsonReduction::new(name, &args).unwrap();
            let mut parser = LineParser::new(LineFormat::Json {
                strict: true,
                projection: reducer.stream_projection(Some(filter)),
            });
            parser.fold = Some(Box::new(reducer));
            assert_eq!(
                parser.buffered_projection(input.as_bytes()),
                Some((None, prefix.len()))
            );
            assert_eq!(parser.line_number, 6);
            let result = parser.fold.unwrap().finish_standalone().unwrap();
            assert_eq!(result, Value::Int(expected));
        }
    }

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
