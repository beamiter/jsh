//! An immediately projected sort key needs no other columns. A bounded
//! sort can also postpone building complete records until it knows the
//! surviving keys. Both optimizations still drain the source at sort-by.

use super::{limited_sort, RowOrder, SortLimit, SortOrder, Window};
use crate::pipeline_data::{check_stream_completion, PipelineData, ValueStream};
use crate::value::{JsonColumn, JsonRow, JsonValueInput, Value};
use crate::value_builtins::{get_arguments, parse_cell_path, readers, wrap_value, PathSeg};
use std::cmp::Ordering;

pub(crate) struct SortPlan {
    field: String,
    reverse: bool,
    // None means the following command projects just this key.
    limit: Option<SortLimit>,
    stream: bool,
}

pub(crate) enum SortSource {
    Wrapped(SortPlan),
    Table(SortPlan),
    Ordered { column: bool, stream: bool },
}

impl SortPlan {
    pub(crate) fn new(args: &[String], limit: Option<SortLimit>) -> Option<Self> {
        let order = SortOrder::from_args("sort-by", args);
        let [field] = order.fields.as_slice() else {
            return None;
        };
        Some(Self {
            field: field.name.to_owned(),
            reverse: order.reverse,
            limit,
            stream: false,
        })
    }

    pub(crate) fn column(args: &[String], get: &[String], stream: bool) -> Option<Self> {
        let mut plan = Self::new(args, None)?;
        let (path, _) = get_arguments(get)?;
        if !matches!(parse_cell_path(path).as_slice(), [PathSeg::Field(name)] if name == &plan.field)
        {
            return None;
        }
        plan.stream = stream;
        Some(plan)
    }

    pub(crate) fn wrap(self, args: &[String]) -> Option<SortSource> {
        matches!(args, [name] if name == &self.field).then_some(SortSource::Wrapped(self))
    }

    fn source(&self) -> SortSource {
        SortSource::Ordered {
            column: self.limit.is_none(),
            stream: self.stream,
        }
    }

    /// Keep the tentative window private until the complete document has
    /// validated. A failed parse must still allow the usual NDJSON fallback.
    pub(crate) fn document(self, bytes: &mut [u8]) -> Option<(PipelineData, SortSource)> {
        let source = self.source();
        let field = self.field.clone();
        let mut order = RecordOrder::new(self);
        let mut valid = true;
        let parsed = JsonColumn(&field).rows(bytes, |row| match row {
            JsonRow::Compact(data, key) if !order.needs_record(data.len()) => order.push(key, data),
            JsonRow::Compact(data, _) => match serde_json::from_slice(data) {
                Ok(JsonValueInput(row)) => order.push_row(row),
                Err(_) => valid = false,
            },
            JsonRow::Decoded(row) => order.push_row(row),
        });
        if !parsed || !valid {
            return None;
        }
        let sorted = std::iter::once_with(move || order.finish_json()).flatten();
        Some((PipelineData::Stream(Box::new(sorted)), source))
    }

    pub(crate) fn read_stream(
        self,
        name: &str,
        options: &readers::ReaderArgs<'_>,
        read_ahead: bool,
    ) -> Result<(PipelineData, SortSource), i32> {
        let source = self.source();
        let data = readers::sorted_stream(name, options, read_ahead, RecordOrder::new(self))?;
        Ok((data, source))
    }
}

impl SortSource {
    /// The caller executes the original get unless its column is ready.
    pub(crate) fn finish(self, input: PipelineData) -> Result<(PipelineData, bool), i32> {
        match self {
            Self::Ordered { column: false, .. } => {
                Ok((PipelineData::Values(input.into_values()?), false))
            }
            Self::Ordered { stream, .. } => column_output(input.into_value_iter()?, stream, true),
            Self::Table(plan) => {
                let mut column = Column::default();
                for row in input.into_value_iter()? {
                    column.push_row(&plan.field, row);
                }
                check_stream_completion()?;
                column_output(column.sorted(plan.reverse), plan.stream, true)
            }
            Self::Wrapped(plan) => {
                if let Some(limit) = plan.limit {
                    let order = SortOrder {
                        fields: Vec::new(),
                        reverse: plan.reverse,
                    };
                    let rows = limited_sort(input, &order, limit)?;
                    let wrapped = rows.map_values(move |v| wrap_value(&plan.field, v))?;
                    return Ok((wrapped, false));
                }
                let mut column = Column::default();
                for key in input.into_value_iter()? {
                    column.push(key);
                }
                check_stream_completion()?;
                column_output(column.sorted(plan.reverse), plan.stream, false)
            }
        }
    }
}

fn column_output(
    mut keys: ValueStream,
    stream: bool,
    preserve_singleton: bool,
) -> Result<(PipelineData, bool), i32> {
    // Pulling the first item completes the sort and validates the whole
    // input before any later arguments expand, even for a following take 0.
    let mut prefix = keys.by_ref().take(2).collect::<Vec<_>>();
    check_stream_completion()?;
    if prefix.len() == 1 && preserve_singleton {
        return Ok((PipelineData::Values(prefix), false));
    }
    if stream {
        return Ok((
            PipelineData::Stream(Box::new(prefix.into_iter().chain(keys))),
            true,
        ));
    }
    prefix.extend(keys);
    check_stream_completion()?;
    Ok((PipelineData::Values(prefix), true))
}

/// A strict get on a singleton needs the original record for its missing
/// field diagnostic. Drop that record as soon as the second row arrives.
#[derive(Default)]
struct Column {
    first: Option<Value>,
    integers: Vec<i64>,
    mixed: Option<Vec<Value>>,
}

impl Column {
    fn empty(&self) -> bool {
        self.first.is_none() && self.integers.is_empty() && self.mixed.is_none()
    }

    fn push_row(&mut self, field: &str, row: Value) {
        if self.empty() {
            self.first = Some(row);
        } else {
            self.push_key(field, take_key(row, field));
        }
    }

    fn push_key(&mut self, field: &str, key: Value) {
        if let Some(first) = self.first.take() {
            self.push(take_key(first, field));
        }
        self.push(key);
    }

    fn push(&mut self, value: Value) {
        if let Some(keys) = &mut self.mixed {
            keys.push(value);
        } else if let Value::Int(n) = value {
            self.integers.push(n);
        } else {
            let mut rows = Vec::with_capacity(self.integers.len() + 1);
            rows.extend(
                std::mem::take(&mut self.integers)
                    .into_iter()
                    .map(Value::Int),
            );
            rows.push(value);
            self.mixed = Some(rows);
        }
    }

    fn sorted(self, reverse: bool) -> ValueStream {
        if let Some(row) = self.first {
            return Box::new(std::iter::once(row));
        }
        if let Some(mut rows) = self.mixed {
            SortOrder {
                fields: Vec::new(),
                reverse,
            }
            .sort_all(&mut rows);
            return Box::new(rows.into_iter());
        }
        // Equal integers are indistinguishable as projected keys. Mixed
        // values above always use the ordinary stable comparator.
        let mut keys = self.integers;
        keys.sort_unstable();
        if reverse {
            keys.reverse();
        }
        Box::new(keys.into_iter().map(Value::Int))
    }
}

fn take_key(row: Value, field: &str) -> Value {
    // Missing sorts before Null, but both yield Null when projected from
    // a table. Collapsing them cannot reorder any distinct output values.
    match row {
        Value::Record(mut record) => record.swap_remove(field).unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// Limit retained source bytes even if a line is mostly whitespace or
/// duplicate keys. Larger rows use the ordinary decoded representation.
const ENCODED_BUDGET: usize = 16 * 1024 * 1024;

pub(in crate::value_builtins) struct RecordOrder {
    field: String,
    output: Output,
}

enum Output {
    Column {
        column: Column,
        reverse: bool,
    },
    Window {
        rows: Window<LineOrder>,
        max_bytes: usize,
    },
}

impl RecordOrder {
    fn new(plan: SortPlan) -> Self {
        let output = match plan.limit {
            None => Output::Column {
                column: Column::default(),
                reverse: plan.reverse,
            },
            Some(limit) => Output::Window {
                rows: Window::new(LineOrder(plan.reverse), limit),
                max_bytes: ENCODED_BUDGET / limit.size().max(1),
            },
        };
        Self {
            field: plan.field,
            output,
        }
    }

    pub(in crate::value_builtins) fn field(&self) -> &str {
        &self.field
    }

    pub(in crate::value_builtins) fn needs_record(&self, len: usize) -> bool {
        match &self.output {
            Output::Column { column, .. } => column.empty(),
            Output::Window { max_bytes, .. } => len > *max_bytes,
        }
    }

    /// The compact scanner validates the entire record. Delegate other
    /// inputs to the regular decoder, including its precise diagnostics.
    pub(in crate::value_builtins) fn compact_line(&mut self, bytes: &[u8]) -> bool {
        if self.needs_record(bytes.len()) {
            return false;
        }
        let Some((key, used)) = JsonColumn(&self.field).plain_object(bytes) else {
            return false;
        };
        if used != bytes.len() {
            return false;
        }
        self.push(key, bytes);
        true
    }

    /// An array member may span buffers, including its delimiter. Commit
    /// the row only after the array reader confirms a complete boundary.
    pub(in crate::value_builtins) fn compact_member(
        &mut self,
        bytes: &[u8],
        delimiter: impl FnOnce(usize) -> Option<usize>,
    ) -> Option<usize> {
        let (key, used) = JsonColumn(&self.field).plain_object(bytes)?;
        if self.needs_record(used) {
            return None;
        }
        let end = delimiter(used)?;
        self.push(key, &bytes[..used]);
        Some(end)
    }

    pub(in crate::value_builtins) fn decode_line(&mut self, line: &str) -> serde_json::Result<()> {
        use serde::Deserializer;
        if self.needs_record(line.len()) {
            let JsonValueInput(row) = serde_json::from_str(line)?;
            self.push_row(row);
        } else {
            let mut parser = serde_json::Deserializer::from_str(line);
            let key = parser.deserialize_any(JsonColumn(&self.field))?;
            parser.end()?;
            self.push(key, line.as_bytes());
        }
        Ok(())
    }

    pub(in crate::value_builtins) fn push_row(&mut self, row: Value) {
        match &mut self.output {
            Output::Column { column, .. } => column.push_row(&self.field, row),
            Output::Window { rows, .. } => {
                let key = match &row {
                    Value::Record(fields) => fields.get_index_of(&self.field),
                    _ => None,
                };
                rows.push(Line::Decoded { row, key }, |_, _| {});
            }
        }
    }

    pub(in crate::value_builtins) fn push(&mut self, key: Option<Value>, bytes: &[u8]) {
        match &mut self.output {
            Output::Column { column, .. } => {
                column.push_key(&self.field, key.unwrap_or(Value::Null))
            }
            Output::Window { rows, .. } => rows.push(
                Line::Encoded {
                    key,
                    bytes: Vec::new(),
                },
                |row, old| row.save(bytes, old),
            ),
        }
    }

    pub(in crate::value_builtins) fn finish_json(self) -> ValueStream {
        self.finish_with(|bytes| serde_json::from_slice::<JsonValueInput>(bytes).map(|row| row.0))
    }

    pub(in crate::value_builtins) fn finish_with<E: std::fmt::Display>(
        self,
        mut decode: impl FnMut(&[u8]) -> Result<Value, E> + Send + 'static,
    ) -> ValueStream {
        match self.output {
            Output::Column { column, reverse } => column.sorted(reverse),
            Output::Window { rows, .. } => {
                Box::new(rows.sorted().map_while(move |row| row.decode(&mut decode)))
            }
        }
    }
}

enum Line {
    Encoded { key: Option<Value>, bytes: Vec<u8> },
    Decoded { row: Value, key: Option<usize> },
}

impl Line {
    fn key(&self) -> Option<&Value> {
        match self {
            Self::Encoded { key, .. } => key.as_ref(),
            Self::Decoded {
                row: Value::Record(fields),
                key: Some(i),
            } => fields.get_index(*i).map(|(_, v)| v),
            Self::Decoded { .. } => None,
        }
    }

    fn save(&mut self, line: &[u8], old: Option<&mut Self>) {
        if let Self::Encoded { bytes, .. } = self {
            if let Some(Self::Encoded { bytes: reused, .. }) = old {
                *bytes = std::mem::take(reused);
                bytes.clear();
            }
            bytes.reserve_exact(line.len());
            bytes.extend_from_slice(line);
        }
    }

    fn decode<E: std::fmt::Display>(
        self,
        decode: impl FnOnce(&[u8]) -> Result<Value, E>,
    ) -> Option<Value> {
        match self {
            Self::Decoded { row, .. } => Some(row),
            Self::Encoded { bytes, .. } => {
                match decode(&bytes) {
                    Ok(row) => Some(row),
                    Err(error) => {
                        // A retained record has already passed complete
                        // validation. Never publish a partial sorted result
                        // if a future decoder changes that contract.
                        crate::pipeline_data::record_stream_failure(format!(
                            "sort-by: cannot decode retained record: {error}"
                        ));
                        None
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
struct LineOrder(bool);

impl RowOrder for LineOrder {
    type Row = Line;
    fn compare_rows(self, a: &Line, b: &Line) -> Ordering {
        let order = super::compare_fields(a.key(), b.key());
        if self.0 {
            order.reverse()
        } else {
            order
        }
    }
}
