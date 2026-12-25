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
pub(crate) struct JsonKeyCache {
    keys: [CachedKey; 16],
    integers: super::numeric::IntegerRows<2>,
}

#[derive(Default)]
struct CachedKey {
    spelling: [u8; 24],
    len: u8,
    defer: bool,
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
        first: bool,
        entry: Option<&mut CachedKey>,
    ) -> Option<(Option<u8>, &'b [u8])> {
        if let Some(key) = entry.as_deref() {
            // Entries never move between positions. Position zero includes
            // the opening brace, later positions include their leading comma.
            // Quotes and colon must match. More spaces can follow the colon.
            if key.len != 0 {
                if let Some(tail) = plain::consume_prefix(text, &key.spelling[..key.len as usize]) {
                    return Some((key.slot, plain::horizontal(tail)));
                }
            }
        }
        self.learn(text, first, entry)
    }

    // Keep full key decoding and cache replacement out of the loop
    // for repeated layouts. A miss always validates the entire key.
    #[inline(never)]
    fn learn<'b>(
        self,
        text: &'b [u8],
        first: bool,
        entry: Option<&mut CachedKey>,
    ) -> Option<(Option<u8>, &'b [u8])> {
        let (name, tail) = plain::key_prefix(text, first, &mut plain::plain_string)?;
        let slot = self
            .columns
            .keys()
            .position(|k| k.as_bytes() == name)
            .map(|i| i as u8);
        if let Some(key) = entry {
            let used = text.len() - tail.len();
            // Skip one replacement after each update. This avoids copying
            // keys on every row when records alternate between layouts.
            if key.defer {
                key.defer = false;
            } else if used <= key.spelling.len() {
                key.defer = true;
                key.spelling[..used].copy_from_slice(&text[..used]);
                key.len = used as u8;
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
        // A two-column filter and projection often read two integers.
        // Keep the same pending cells and predicate logic on a hit. Any
        // mismatch, including a type change, rechecks the original bytes.
        if self.required.is_some() && self.columns.len() == 2 {
            if let Some(([a, b], used)) = keys.integers.project(bytes, || {
                let mut names = self.columns.keys();
                [names.next().unwrap(), names.next().unwrap()]
            }) {
                pending[0] = Some(plain::Cell::Int(a));
                pending[1] = Some(plain::Cell::Int(b));
                return Some(used);
            }
        }
        let mut entries = keys.keys.iter_mut();
        plain::scan_prefixed(
            bytes,
            |text, first| self.column(text, first, entries.next()),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_fields_accept_mixed_horizontal_spaces_and_key_changes() {
        let columns = [("status".to_owned(), false), ("ms".to_owned(), true)]
            .into_iter()
            .collect();
        let fields = JsonFields {
            columns: &columns,
            required: Some(0),
        };
        let mut keys = JsonKeyCache::default();
        let rows = [
            (r#"{"status":503,"ms":1}"#, Some(1)),
            ("{  \"status\"\t:\t503 ,\t\"ms\" :   2\t}", Some(2)),
            (r#"{"status": 503, "ms": 3, "ms": 4}"#, Some(4)),
            (r#"{"ms": 5, "status": 503, "status": 200}"#, None),
            (r#"{"statusX": 503, "ms": 6}"#, None),
            (r#"{"status":503, "ms":"7", "地区":"华东"}"#, Some(7)),
        ];
        for (row, expected) in rows.iter().cycle().take(48) {
            let (value, used) = fields
                .plain_cell(row.as_bytes(), &mut keys, Some(1), |cell| {
                    matches!(cell, Value::Int(503))
                })
                .unwrap();
            assert_eq!(used, row.len());
            assert_eq!(value, expected.map(Value::Int), "{row}");
        }
        for row in [
            "{\"status\":503,\n\"ms\": 1}",
            "{\"status\":503,\r\"ms\": 1}",
            "{\"status\":503,\x0c\"ms\":1}",
            "{\"status\":503,\x0b\"ms\":1}",
            r#"{"status":503, "ms" 1}"#,
            r#"{"status":503  "ms":1}"#,
            r#"{"status":503{ "ms":1}"#,
            r#"{"status":503, "ms":1,}"#,
        ] {
            assert!(
                fields
                    .plain_cell(row.as_bytes(), &mut keys, Some(1), |_| true)
                    .is_none(),
                "{row}"
            );
        }
    }

    #[test]
    fn cached_prefix_boundaries_preserve_slots_and_reject_truncation() {
        for len in [4, 8, 9, 16, 17, 24, 25] {
            let name = "x".repeat(len - 4);
            let columns = [(name.clone(), true)].into_iter().collect();
            let fields = JsonFields {
                columns: &columns,
                required: None,
            };
            let mut keys = JsonKeyCache::default();
            let row = format!(r#"{{"{name}":7}}"#);
            let mut parse = |bytes: &[u8]| fields.plain_cell(bytes, &mut keys, Some(0), |_| true);
            assert_eq!(
                parse(row.as_bytes()),
                Some((Some(Value::Int(7)), row.len()))
            );
            for end in 0..row.len() {
                assert!(parse(&row.as_bytes()[..end]).is_none());
            }
            let changed = row.replace('x', "y");
            if changed != row {
                assert_eq!(
                    parse(changed.as_bytes()),
                    Some((Some(Value::Null), row.len()))
                );
            }
            let spaced = format!(r#"{{"{name}":  9}}"#);
            assert_eq!(
                parse(spaced.as_bytes()),
                Some((Some(Value::Int(9)), spaced.len()))
            );
        }
    }

    #[test]
    fn cached_key_and_utf8_mutations_preserve_whole_row_validation() {
        let columns = [("ms".to_owned(), true)].into_iter().collect();
        let fields = JsonFields {
            columns: &columns,
            required: None,
        };
        let mut keys = JsonKeyCache::default();
        let row = r#"{"地区": "É华东3", "ms": 71, "ms": 9}"#.as_bytes();
        let mut changed = row.to_vec();
        for index in 0..row.len() {
            for byte in 0..=u8::MAX {
                assert_eq!(
                    fields.plain_cell(row, &mut keys, Some(0), |_| true),
                    Some((Some(Value::Int(9)), row.len()))
                );
                changed[index] = byte;
                if let Some((value, used)) =
                    fields.plain_cell(&changed, &mut keys, Some(0), |_| true)
                {
                    let decoded: serde_json::Value =
                        serde_json::from_slice(&changed[..used]).unwrap();
                    let expected = decoded["ms"].as_i64().map_or(Value::Null, Value::Int);
                    assert_eq!(value, Some(expected), "{index} {byte}");
                }
            }
            changed[index] = row[index];
        }
    }
}
