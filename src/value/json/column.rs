//! Select a single field without converting it. A missing field and a
//! present null must stay distinct until the predicate has been applied.
use super::{plain, project_rows, Decode, FieldName, JsonValueInput, NumberProjection, Value};
use serde::de::{MapAccess, SeqAccess, Visitor};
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
