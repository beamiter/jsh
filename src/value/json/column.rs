//! Select a single field without converting it. A missing field and a
//! present null must stay distinct until the predicate has been applied.
use super::{plain, project_rows, Decode, FieldName, JsonValueInput, NumberProjection, Value};
use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::Deserializer;
use std::collections::VecDeque;
use std::fmt;

/// A validated compact object can be retained as bytes alongside its key.
/// After an escape or a nested value, continue with ordinary decoded rows.
pub(crate) enum JsonRow<'a> {
    Compact(&'a [u8], Option<Value>),
    Decoded(Value),
}

#[derive(Clone, Copy)]
pub(crate) struct JsonColumn<'a>(pub(crate) &'a str);

impl JsonColumn<'_> {
    pub(crate) fn plain_object(self, bytes: &[u8]) -> Option<(Option<Value>, usize)> {
        let (sample, used) = plain::object(bytes, Some(self.0))?;
        Some((sample.map(plain::Cell::value), used))
    }

    /// Retain the byte ranges of the first or last matches. A full prefix
    /// hands the rest of the document to the ordinary validation-only path.
    pub(crate) fn filtered_slice(
        self,
        bytes: &mut [u8],
        limit: usize,
        tail: bool,
        accepts: impl Fn(&Value) -> bool,
    ) -> Option<Vec<Value>> {
        let mut selected = VecDeque::new();
        let mut layouts = super::numeric::IntegerRows::<1>::default();
        let parsed = plain::array_fields(
            bytes,
            (false, limit == 0),
            |(matched, full), row| {
                if *full {
                    return None;
                }
                let (cell, used) = if let Some(([n], used)) = layouts.project(row, || [self.0]) {
                    (Some(Value::Int(n)), used)
                } else if let Some(pair) = self.plain_object(row) {
                    pair
                } else {
                    // A single escape or nested object needn't disable the
                    // compact scanner for every subsequent record.
                    let used = plain::document_length(row)?;
                    let mut parser = serde_json::Deserializer::from_slice(&row[..used]);
                    (parser.deserialize_any(self).ok()?, used)
                };
                *matched = cell.as_ref().is_some_and(&accepts);
                Some(used)
            },
            |(matched, full), range| {
                if *matched {
                    if selected.len() == limit {
                        selected.pop_front();
                    }
                    selected.push_back(range);
                    *full = !tail && selected.len() == limit;
                }
            },
        );

        let mut rows = VecDeque::new();
        for range in selected {
            rows.push_back(
                serde_json::from_slice::<JsonValueInput>(&bytes[range])
                    .ok()?
                    .0,
            );
        }
        let valid = super::complete_array(bytes, parsed, |suffix| {
            if limit == 0 || (!tail && rows.len() == limit) {
                return super::json_slice(suffix, 0, false, &mut Vec::new());
            }
            // Deep values need the general reader with the original array
            // nesting limit. Keep the same bound across the handoff.
            super::visit_json_array(suffix, |row| {
                if (tail || rows.len() < limit) && row.get(self.0).is_some_and(&accepts) {
                    if rows.len() == limit {
                        rows.pop_front();
                    }
                    rows.push_back(row);
                }
            })
        });
        valid.then(|| rows.into())
    }

    pub(crate) fn rows(self, bytes: &mut [u8], mut visit: impl FnMut(JsonRow<'_>)) -> bool {
        let parsed = plain::array(bytes, Some(self.0), |row, key| {
            visit(JsonRow::Compact(row, key.map(plain::Cell::value)));
        });
        super::complete_array(bytes, parsed, |suffix| {
            super::visit_json_array(suffix, |row| visit(JsonRow::Decoded(row)))
        })
    }

    pub(crate) fn cells(self, bytes: &mut [u8], visit: impl FnMut(Option<Value>)) -> bool {
        project_rows(
            bytes,
            self,
            Some(self.0),
            |cell| cell.map(plain::Cell::value),
            visit,
        )
    }
}

impl<'de> Visitor<'de> for JsonColumn<'_> {
    type Value = Option<Value>;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_seq<S: SeqAccess<'de>>(self, seq: S) -> Result<Self::Value, S::Error> {
        NumberProjection::Skip.visit_seq(seq).map(|_| None)
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut cell = None;
        while let Some(selected) = map.next_key_seed(Decode(FieldName(Some(self.0))))? {
            if selected {
                // Last duplicate wins, just as for a full record.
                cell = Some(map.next_value::<JsonValueInput>()?.0);
            } else {
                map.next_value_seed(Decode(NumberProjection::Skip))?;
            }
        }
        Ok(cell)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn filtered_prefix_stops_testing_but_validates_and_restores_the_suffix() {
        for end in ["]", ",]", ",1e999]", "] null", ",{\"n\":1,}]"] {
            let mut bytes = br#"[{"n":0},{"n":1},{"n":2}"#.to_vec();
            bytes.extend_from_slice(end.as_bytes());
            let original = bytes.clone();
            let tests = Cell::new(0);
            let result = JsonColumn("n").filtered_slice(&mut bytes, 1, false, |v| {
                tests.set(tests.get() + 1);
                matches!(v, Value::Int(1))
            });
            assert_eq!(tests.get(), 2);
            assert_eq!(result.is_some(), end == "]", "{end}");
            assert_eq!(bytes, original);
        }
    }
}
