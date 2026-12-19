//! Select a single field without converting it. A missing field and a
//! present null must stay distinct until the predicate has been applied.
use super::{plain, project_rows, Decode, FieldName, JsonValueInput, NumberProjection, Value};
use serde::de::{MapAccess, SeqAccess, Visitor};
use std::fmt;

#[derive(Clone, Copy)]
pub(crate) struct JsonColumn<'a>(pub(crate) &'a str);

impl JsonColumn<'_> {
    pub(crate) fn plain_object(self, bytes: &[u8]) -> Option<(Option<Value>, usize)> {
        let (sample, used) = plain::object(bytes, Some(self.0))?;
        Some((sample.map(plain::Cell::value), used))
    }

    pub(crate) fn fold<T>(
        self,
        bytes: &mut [u8],
        mut result: T,
        mut add: impl FnMut(&mut T, Value),
    ) -> Option<T> {
        project_rows(
            bytes,
            self,
            Some(self.0),
            |cell| cell.map(plain::Cell::value),
            |cell| {
                if let Some(value) = cell {
                    add(&mut result, value);
                }
            },
        )
        .then_some(result)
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
