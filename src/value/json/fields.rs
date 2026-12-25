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

/// Most log records repeat short keys in the same order. Keep a bounded
/// hint per position, including keys ignored by this particular projection.
/// Never retain slices from a reader's input buffer across refills.
#[derive(Default)]
pub(crate) struct JsonKeyCache([CachedKey; 16]);

#[derive(Default)]
struct CachedKey {
    spelling: [u8; 16],
    len: u8,
    slot: Option<u8>,
}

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

    // Evaluate the final occurrence of the predicate key before converting
    // any other columns. Text and numeric strings can be expensive. Clear
    // all pending slots on rejection, including when that key is absent.
    fn commit(
        self,
        pending: &mut Pending<'_>,
        row: &mut [Value],
        accepts: &impl Fn(&Value) -> bool,
    ) -> bool {
        if let Some(i) = self.required {
            let accepted = pending[i].take().is_some_and(|cell| {
                cell.write_value(&mut row[i]);
                accepts(&row[i])
            });
            if !accepted {
                *pending = [const { None }; SMALL_COLUMNS];
                return false;
            }
        }
        for (i, slot) in row.iter_mut().enumerate() {
            match pending[i].take() {
                None if Some(i) == self.required => {}
                None => *slot = Value::Null,
                Some(cell) if self.columns[i] => *slot = numeric_cell(cell.number()),
                Some(cell) => cell.write_value(slot),
            }
        }
        true
    }

    #[inline]
    fn column<'b>(
        self,
        text: &'b [u8],
        entry: Option<&mut CachedKey>,
    ) -> Option<(Option<u8>, &'b [u8])> {
        if let Some(key) = entry.as_deref() {
            // Include the closing quote. A longer name sharing the
            // same prefix must still go through full validation.
            if key.len != 0 {
                if let Some(tail) = text.strip_prefix(&key.spelling[..key.len as usize]) {
                    return Some((key.slot, tail));
                }
            }
        }
        let (name, tail) = plain::plain_string(text)?;
        let slot = self
            .columns
            .keys()
            .position(|k| k.as_bytes() == name)
            .map(|i| i as u8);
        if let Some(key) = entry {
            if name.len() < key.spelling.len() {
                key.spelling[..=name.len()].copy_from_slice(&text[..=name.len()]);
                key.len = (name.len() + 1) as u8;
                key.slot = slot;
            }
        }
        Some((slot, tail))
    }

    #[inline]
    fn scan<'b>(
        self,
        bytes: &'b [u8],
        pending: &mut Pending<'b>,
        keys: &mut JsonKeyCache,
    ) -> Option<usize> {
        if self.columns.len() > SMALL_COLUMNS {
            return None;
        }
        let mut entries = keys.0.iter_mut();
        plain::scan_fields(
            bytes,
            |text| self.column(text, entries.next()),
            |slot, cell, _| {
                if let Some(i) = slot {
                    pending[i as usize] = Some(cell);
                }
            },
        )
    }

    /// Validate the whole object first. A rejected row needs neither a
    /// vector of fields nor a conversion of the output cell.
    pub(crate) fn plain_cell(
        self,
        bytes: &[u8],
        keys: &mut JsonKeyCache,
        output: Option<usize>,
        accepts: impl FnOnce(&Value) -> bool,
    ) -> Option<(Option<Value>, usize)> {
        let mut pending = [const { None }; SMALL_COLUMNS];
        let used = self.scan(bytes, &mut pending, keys)?;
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
        keys: &mut JsonKeyCache,
        accepts: impl FnOnce(&Value) -> bool,
    ) -> Option<(Option<Value>, usize)> {
        let mut pending = [const { None }; SMALL_COLUMNS];
        let used = self.scan(bytes, &mut pending, keys)?;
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

    pub(crate) fn array(
        self,
        bytes: &mut [u8],
        accepts: impl Fn(&Value) -> bool,
        mut visit: impl FnMut(&[Value]),
    ) -> bool {
        // Reuse storage between rows and resume the general decoder at the
        // first uncommitted record, even on a late escape or nested value.
        if self.columns.len() > SMALL_COLUMNS {
            return visit_array(bytes, Rows(self, accepts, visit));
        }
        let mut row = vec![Value::Null; self.columns.len()];
        let mut keys = JsonKeyCache::default();
        let parsed = plain::array_fields(
            bytes,
            [const { None }; SMALL_COLUMNS],
            |pending, bytes| self.scan(bytes, pending, &mut keys),
            |pending, _| {
                if self.commit(pending, &mut row, &accepts) {
                    visit(&row);
                }
            },
        );
        complete_array(bytes, parsed, |suffix| {
            visit_array(suffix, Rows(self, accepts, visit))
        })
    }
}

struct Rows<'a, P, F>(JsonFields<'a>, P, F);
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

impl<'de, P: Fn(&Value) -> bool, F: FnMut(&[Value])> Visitor<'de> for Rows<'_, P, F> {
    type Value = ();

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a JSON array")
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<(), S::Error> {
        let Self(fields, accepts, mut visit) = self;
        let mut row = vec![Value::Null; fields.columns.len()];
        while let Some(present) = seq.next_element_seed(Decode(Row(fields, &mut row)))? {
            if present && fields.required.is_none_or(|i| accepts(&row[i])) {
                visit(&row);
            }
            row.fill(Value::Null);
        }
        Ok(())
    }
}
