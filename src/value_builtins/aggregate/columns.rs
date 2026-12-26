//! A common column layout for summaries and filtered reductions. A record
//! may have several uses for one field, but needs to decode that field once.
use super::{
    numeric_sample, Fold, GroupedSummary, JsonReduction, Measure, NumericReduction, Reduction,
};
use crate::value::{
    JsonColumn, JsonFields, JsonKeyCache, JsonRecordEnd, JsonRow, JsonValueInput, NumericValue,
    Value,
};
use crate::value_builtins::{
    get_arguments, parse_cell_path, FieldComparison, PathSeg, RowProjection,
};
use indexmap::IndexMap;

enum Output {
    Group,
    Cell(Option<usize>),
    /// Strict get needs the first matching record for a possible diagnostic.
    FirstRecord,
}

pub(crate) struct ColumnProjection {
    pub(in crate::value_builtins) fields: IndexMap<String, bool>,
    predicate: Option<(usize, FieldComparison)>,
    output: Output,
    keys: JsonKeyCache,
}

impl ColumnProjection {
    pub(in crate::value_builtins) fn json(&self) -> JsonFields<'_> {
        JsonFields {
            columns: &self.fields,
            required: self.required(),
        }
    }

    fn array(&self, bytes: &mut [u8], visit: impl FnMut(&[Value])) -> bool {
        self.json().array(
            bytes,
            |cell| {
                self.predicate
                    .as_ref()
                    .is_none_or(|(_, test)| test.matches_cell(cell))
            },
            visit,
        )
    }

    pub(in crate::value_builtins) fn required(&self) -> Option<usize> {
        self.predicate.as_ref().map(|(slot, _)| *slot)
    }

    pub(in crate::value_builtins) fn needs_record(&self) -> bool {
        matches!(self.output, Output::FirstRecord)
    }

    /// Strict get needs the keys of the first matching row. Skip earlier
    /// records only after validating their entire contents and predicate.
    pub(in crate::value_builtins) fn rejected_prefix(&self, bytes: &[u8]) -> Option<usize> {
        let (_, test) = self.predicate.as_ref()?;
        let (cell, used) = JsonColumn(&test.field).plain_object(bytes)?;
        (!cell.is_some_and(|v| test.matches_cell(&v))).then_some(used)
    }

    pub(in crate::value_builtins) fn first_record(&mut self, row: Value) -> Option<Value> {
        if self
            .predicate
            .as_ref()
            .is_some_and(|(_, test)| !test.matches(&row))
        {
            return None;
        }
        self.output = Output::Cell(Some(0));
        Some(row)
    }

    pub(in crate::value_builtins) fn accepts(&self, row: &[Value]) -> bool {
        self.predicate
            .as_ref()
            .is_none_or(|(slot, filter)| filter.matches_cell(&row[*slot]))
    }

    /// Only for eager numeric folds. A rejected row still advances the
    /// source position, and a matched row without an output still counts.
    pub(in crate::value_builtins) fn fold_integer_rows<'a>(
        &self,
        bytes: &'a [u8],
        end: JsonRecordEnd,
        row_number: &mut usize,
        mut push: impl FnMut(Option<NumericValue>),
    ) -> &'a [u8] {
        let (Output::Cell(output), Some((_, test))) = (&self.output, &self.predicate) else {
            return bytes;
        };
        self.json()
            .filtered_integer_rows(bytes, end, *output, |key, sample| {
                *row_number += 1;
                if test.matches_cell(&Value::Int(key)) {
                    push(sample.map(NumericValue::Int));
                }
                crate::signal::pending_status().is_none()
            })
    }

    #[inline]
    pub(in crate::value_builtins) fn compact_prefix(
        &mut self,
        bytes: &[u8],
    ) -> Option<(Option<Value>, usize)> {
        let fields = JsonFields {
            columns: &self.fields,
            required: self.required(),
        };
        let accepts = |cell: &Value| {
            self.predicate
                .as_ref()
                .is_none_or(|(_, test)| test.matches_cell(cell))
        };
        match self.output {
            Output::Cell(slot) => fields.plain_cell(bytes, &mut self.keys, slot, accepts),
            Output::Group => fields.plain_group(bytes, &mut self.keys, accepts),
            Output::FirstRecord => self.rejected_prefix(bytes).map(|used| (None, used)),
        }
    }

    /// The reader has already checked that the predicate field is present.
    /// A missing numeric field on a matching row is a nonnumeric sample.
    pub(in crate::value_builtins) fn select(&self, row: &mut Vec<Value>) -> Option<Value> {
        if !self.accepts(row) {
            return None;
        }
        Some(match self.output {
            Output::Group => Value::List(std::mem::take(row)),
            Output::Cell(Some(slot)) => std::mem::replace(&mut row[slot], Value::Null),
            Output::Cell(None) => Value::Null,
            Output::FirstRecord => unreachable!("first record has its own decoder"),
        })
    }

    pub(in crate::value_builtins) fn project(&self, record: &Value) -> Option<Value> {
        if let Some((_, filter)) = &self.predicate {
            record.get(&filter.field)?;
        }
        let mut row = self
            .fields
            .keys()
            .map(|key| record.get(key).cloned().unwrap_or(Value::Null))
            .collect();
        self.select(&mut row)
    }
}

/// A literal, single-field get can project its column at the reader.
pub(crate) struct GetColumn {
    field: String,
    filter: Option<FieldComparison>,
    optional: bool,
}

pub(crate) enum ColumnData {
    Cells(Vec<Value>),
    Reduced(JsonReduction),
    /// Only the where stage is complete. Let get inspect the original row.
    Filtered(Value),
}

impl GetColumn {
    pub(crate) fn new(args: &[String], filter: Option<FieldComparison>) -> Option<Self> {
        let (path, optional) = get_arguments(args)?;
        let path = parse_cell_path(path);
        let [PathSeg::Field(field)] = path.as_slice() else {
            return None;
        };
        Some(Self {
            field: field.clone(),
            filter,
            optional,
        })
    }

    pub(crate) fn filtered(&self) -> bool {
        self.filter.is_some()
    }

    fn columns(self) -> ColumnProjection {
        let mut fields = IndexMap::new();
        fields.insert(self.field, false);
        let predicate = self.filter.map(|test| {
            let (slot, _) = fields.insert_full(test.field.clone(), false);
            (slot, test)
        });
        ColumnProjection {
            fields,
            predicate,
            output: Output::Cell(Some(0)),
            keys: JsonKeyCache::default(),
        }
    }

    pub(crate) fn stream(self) -> RowProjection {
        // Testing the same column guarantees its presence. Otherwise a
        // strict get may need the original singleton's keys for suggestions.
        match self {
            Self {
                field,
                filter: Some(test),
                ..
            } if test.field == field => RowProjection::Filter(Box::new(test)),
            column => {
                let strict = !column.optional;
                let mut columns = column.columns();
                if strict {
                    columns.output = Output::FirstRecord;
                }
                RowProjection::Columns(Box::new(columns))
            }
        }
    }

    pub(crate) fn document(
        self,
        bytes: &mut [u8],
        consumer: Option<JsonReduction>,
    ) -> Option<ColumnData> {
        let mut reducer = match consumer {
            Some(JsonReduction(Reduction::Numeric(numeric))) => Some(numeric),
            _ => None,
        };
        let mut values = Vec::new();
        let mut count = 0usize;
        let mut first_null = false;
        let mut emit = |cell| {
            if count == 0 {
                first_null = matches!(cell, Value::Null);
            }
            count += 1;
            if let Some(NumericReduction { acc, field, .. }) = &mut reducer {
                if matches!(acc.fold, Fold::Count) {
                    acc.n += 1;
                } else if let Some(number) = numeric_sample(&cell, field.as_deref()) {
                    acc.add(number);
                }
            } else {
                values.push(cell);
            }
        };
        let optional = self.optional;
        if self
            .filter
            .as_ref()
            .is_some_and(|test| test.field != self.field)
        {
            let columns = self.columns();
            columns
                .array(bytes, |row| emit(row[0].clone()))
                .then_some(())?;
            if !optional && count == 1 && first_null {
                // Only a singleton needs the original keys for strict get.
                // Recover just that row, never the entire unfiltered table.
                let (_, test) = columns.predicate?;
                return matching_row(bytes, &test).map(ColumnData::Filtered);
            }
        } else {
            JsonColumn(&self.field)
                .cells(bytes, |cell| {
                    if let Some(test) = &self.filter {
                        if let Some(value) = cell.filter(|v| test.matches_cell(v)) {
                            emit(value);
                        }
                    } else {
                        emit(cell.unwrap_or(Value::Null));
                    }
                })
                .then_some(())?;
            // A same-field predicate guarantees presence. Without a filter
            // the entire input here is a single row, so normal get is cheap.
            if !optional && self.filter.is_none() && count == 1 && first_null {
                return None;
            }
        }
        Some(match reducer {
            Some(numeric) => ColumnData::Reduced(JsonReduction(Reduction::Numeric(numeric))),
            None => ColumnData::Cells(values),
        })
    }
}

fn matching_row(bytes: &mut [u8], test: &FieldComparison) -> Option<Value> {
    let mut matched = None;
    JsonColumn(&test.field)
        .rows(bytes, |row| match row {
            JsonRow::Compact(raw, Some(key)) if test.matches_cell(&key) => {
                matched = serde_json::from_slice::<JsonValueInput>(raw)
                    .ok()
                    .map(|row| row.0);
            }
            JsonRow::Decoded(row) if test.matches(&row) => matched = Some(row),
            _ => {}
        })
        .then_some(matched)?
}

impl GroupedSummary {
    fn columns(&mut self) -> IndexMap<String, bool> {
        // Put grouping columns first. Preserve original values for keys
        // and ordered measures, even when also used by a numeric measure.
        let mut fields = IndexMap::new();
        for key in &self.plan.by {
            fields.insert(key.name.clone(), false);
        }
        self.slots = self
            .plan
            .metrics
            .iter()
            .map(|metric| {
                metric.field.as_ref().map(|field| {
                    let entry = fields.entry(field.name.clone());
                    let index = entry.index();
                    *entry.or_insert(true) &= matches!(metric.initial, Measure::Numeric(_));
                    index
                })
            })
            .collect();
        fields
    }

    pub(super) fn add_projected(&mut self, row: &[Value]) {
        let keys = row[..self.plan.by.len()].iter();
        let group = self.index.lookup(&self.plan, keys);
        for (acc, slot) in group.values.iter_mut().zip(&self.slots) {
            acc.add(slot.map_or(&Value::Null, |i| &row[i]));
        }
    }
}

impl JsonReduction {
    pub(super) fn columns(&mut self, filter: Option<FieldComparison>) -> Option<ColumnProjection> {
        let (mut fields, output) = match &mut self.0 {
            Reduction::Groups(groups) => (groups.columns(), Output::Group),
            Reduction::Histogram(field, _) => (
                indexmap::indexmap! { field.clone() => false },
                Output::Cell(Some(0)),
            ),
            Reduction::Numeric(NumericReduction { field, .. }) => {
                let mut fields = IndexMap::new();
                let slot = field
                    .as_ref()
                    .map(|name| fields.insert_full(name.clone(), true).0);
                (fields, Output::Cell(slot))
            }
            Reduction::Slice { .. } => return None,
        };
        let predicate = filter.map(|test| {
            // Predicates compare the original cell, including strings such
            // as "01". A duplicate key must be settled before comparison.
            let (index, _) = fields.insert_full(test.field.clone(), false);
            (index, test)
        });
        Some(ColumnProjection {
            fields,
            predicate,
            output,
            keys: JsonKeyCache::default(),
        })
    }

    pub(super) fn decode_columns(
        mut self,
        bytes: &mut [u8],
        filter: Option<FieldComparison>,
    ) -> Option<Self> {
        let layout = self.columns(filter)?;
        let valid = match (&mut self.0, &layout.output) {
            (Reduction::Histogram(_, histogram), Output::Cell(Some(slot))) => {
                layout.array(bytes, |row| {
                    histogram.add(std::borrow::Cow::Borrowed(&row[*slot]));
                })
            }
            (Reduction::Groups(groups), Output::Group) => {
                layout.array(bytes, |row| groups.add_projected(row))
            }
            (Reduction::Numeric(NumericReduction { acc, .. }), Output::Cell(slot)) => {
                layout.array(bytes, |row| {
                    if matches!(acc.fold, Fold::Count) {
                        acc.n += 1;
                    } else if let Some(number) = slot.and_then(|i| row[i].as_number()) {
                        acc.add(number);
                    }
                })
            }
            _ => unreachable!("layout was compiled from this reducer"),
        };
        valid.then_some(self)
    }
}
