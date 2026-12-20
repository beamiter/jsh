//! Shared field decoder for buffered documents, array members and NDJSON.
//! A requested field can be numeric-only, or retain its original type. The
//! required slot distinguishes a missing predicate field from a present null.
use super::{complete_array, plain, visit_array, Decode, JsonValueInput, NumberProjection};
use crate::value::{NumericValue, Value};
use indexmap::IndexMap;
use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};
use std::fmt;

const SMALL_COLUMNS: usize = 4;
type Pending<'a> = [Option<plain::Cell<'a>>; SMALL_COLUMNS];

#[derive(Clone, Copy)]
pub(crate) struct JsonFields<'a> {
    pub(crate) columns: &'a IndexMap<String, bool>,
    pub(crate) required: Option<usize>,
}

fn numeric_cell(sample: Option<NumericValue>) -> Value {
    match sample {
        Some(NumericValue::Int(n)) => Value::Int(n),
        Some(NumericValue::Float(n)) => Value::Float(n),
        None => Value::Null,
    }
}

impl JsonFields<'_> {
    fn index(self, name: &str) -> Option<usize> {
        if self.columns.len() <= SMALL_COLUMNS {
            self.columns.keys().position(|key| key == name)
        } else {
            self.columns.get_index_of(name)
        }
    }

    fn stage<'a>(self, pending: &mut Pending<'a>, key: &[u8], cell: plain::Cell<'a>) {
        if let Some(i) = self.columns.keys().position(|name| name.as_bytes() == key) {
            pending[i] = Some(cell);
        }
    }

    // Only the last occurrence of a key determines its type and value.
    // Always clear the scratch row, even when the predicate key is absent.
    fn commit(self, pending: &mut Pending<'_>, row: &mut [Value]) -> bool {
        let present = self.required.is_none_or(|i| pending[i].is_some());
        for (i, slot) in row.iter_mut().enumerate() {
            match pending[i].take() {
                None => *slot = Value::Null,
                Some(cell) if self.columns[i] => *slot = numeric_cell(cell.number()),
                Some(cell) => cell.write_value(slot),
            }
        }
        present
    }

    #[inline]
    fn scan<'b>(self, bytes: &'b [u8], pending: &mut Pending<'b>) -> Option<usize> {
        if self.columns.len() > SMALL_COLUMNS {
            return None;
        }
        plain::scan_object(bytes, |key, cell| self.stage(pending, key, cell))
    }

    /// Validate the whole object first. A rejected row needs neither a
    /// vector of fields nor a conversion of the output cell.
    pub(crate) fn plain_cell(
        self,
        bytes: &[u8],
        output: Option<usize>,
        accepts: impl FnOnce(&Value) -> bool,
    ) -> Option<(Option<Value>, usize)> {
        let mut pending = [const { None }; SMALL_COLUMNS];
        let used = self.scan(bytes, &mut pending)?;
        if let Some(i) = self.required {
            let Some(cell) = pending[i].take().map(plain::Cell::value).filter(accepts) else {
                return Some((None, used));
            };
            if output == Some(i) {
                return Some((Some(cell), used));
            }
        }
        let value = output.and_then(|i| {
            let cell = pending[i].take()?;
            Some(if self.columns[i] {
                numeric_cell(cell.number())
            } else {
                cell.value()
            })
        });
        Some((Some(value.unwrap_or(Value::Null)), used))
    }

    /// Decode grouping keys and metrics only for records that pass the
    /// predicate. The predicate slot may itself be a key or a measure.
    #[inline]
    pub(crate) fn plain_group(
        self,
        bytes: &[u8],
        accepts: impl FnOnce(&Value) -> bool,
    ) -> Option<(Option<Value>, usize)> {
        let mut pending = [const { None }; SMALL_COLUMNS];
        let used = self.scan(bytes, &mut pending)?;
        let mut tested = None;
        if let Some(i) = self.required {
            tested = pending[i].take().map(plain::Cell::value).filter(accepts);
            if tested.is_none() {
                return Some((None, used));
            }
        }
        let mut row = Vec::with_capacity(self.columns.len());
        for (i, cell) in pending.into_iter().take(self.columns.len()).enumerate() {
            row.push(match cell {
                Some(cell) if self.columns[i] => numeric_cell(cell.number()),
                Some(cell) => cell.value(),
                None if self.required == Some(i) => tested.take()?,
                None => Value::Null,
            });
        }
        Some((Some(Value::List(row)), used))
    }

    pub(crate) fn decode<'de, D: Deserializer<'de>>(
        self,
        parser: D,
    ) -> Result<Option<Vec<Value>>, D::Error> {
        let mut row = vec![Value::Null; self.columns.len()];
        let present = parser.deserialize_any(Row(self, &mut row))?;
        Ok(present.then_some(row))
    }

    pub(crate) fn array(self, bytes: &mut [u8], mut visit: impl FnMut(&[Value])) -> bool {
        // Reuse storage between rows and resume the general decoder at the
        // first uncommitted record, even on a late escape or nested value.
        if self.columns.len() > SMALL_COLUMNS {
            return visit_array(bytes, Rows(self, visit));
        }
        let mut row = vec![Value::Null; self.columns.len()];
        let parsed = plain::array_fields(
            bytes,
            [const { None }; SMALL_COLUMNS],
            |pending, key, cell| self.stage(pending, key, cell),
            |pending, _| {
                if self.commit(pending, &mut row) {
                    visit(&row);
                }
            },
        );
        complete_array(bytes, parsed, |suffix| {
            visit_array(suffix, Rows(self, visit))
        })
    }
}

struct Rows<'a, F>(JsonFields<'a>, F);
struct Row<'a, 'r>(JsonFields<'a>, &'r mut [Value]);

impl<'de> Visitor<'de> for JsonFields<'_> {
    type Value = Option<usize>;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a JSON field name")
    }

    fn visit_str<E>(self, name: &str) -> Result<Self::Value, E> {
        Ok(self.index(name))
    }
}

impl<'de> Visitor<'de> for Row<'_, '_> {
    type Value = bool;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a JSON value")
    }

    // A nonrecord has no fields but still contributes to a plain summary.
    fn visit_unit<E>(self) -> Result<bool, E> {
        Ok(self.0.required.is_none())
    }
    fn visit_bool<E>(self, _: bool) -> Result<bool, E> {
        Ok(self.0.required.is_none())
    }
    fn visit_i64<E>(self, _: i64) -> Result<bool, E> {
        Ok(self.0.required.is_none())
    }
    fn visit_u64<E>(self, _: u64) -> Result<bool, E> {
        Ok(self.0.required.is_none())
    }
    fn visit_f64<E>(self, _: f64) -> Result<bool, E> {
        Ok(self.0.required.is_none())
    }
    fn visit_str<E>(self, _: &str) -> Result<bool, E> {
        Ok(self.0.required.is_none())
    }

    fn visit_seq<S: SeqAccess<'de>>(self, seq: S) -> Result<bool, S::Error> {
        NumberProjection::Skip.visit_seq(seq)?;
        Ok(self.0.required.is_none())
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<bool, M::Error> {
        let mut present = self.0.required.is_none();
        while let Some(slot) = map.next_key_seed(Decode(self.0))? {
            let Some(i) = slot else {
                map.next_value_seed(Decode(NumberProjection::Skip))?;
                continue;
            };
            present |= self.0.required == Some(i);
            self.1[i] = if self.0.columns[i] {
                numeric_cell(map.next_value_seed(Decode(NumberProjection::Scalar))?)
            } else {
                map.next_value::<JsonValueInput>()?.0
            };
        }
        Ok(present)
    }
}

impl<'de, F: FnMut(&[Value])> Visitor<'de> for Rows<'_, F> {
    type Value = ();

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a JSON array")
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<(), S::Error> {
        let Self(fields, mut visit) = self;
        let mut row = vec![Value::Null; fields.columns.len()];
        while let Some(present) = seq.next_element_seed(Decode(Row(fields, &mut row)))? {
            if present {
                visit(&row);
            }
            row.fill(Value::Null);
        }
        Ok(())
    }
}
