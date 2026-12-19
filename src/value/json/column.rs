//! Select a single field without converting it. A missing field and a
//! present null must stay distinct until the predicate has been applied.
use super::{plain, visit_rows, Decode, FieldName, JsonValueInput, NumberProjection, Value};
use serde::de::{MapAccess, SeqAccess, Visitor};
use std::fmt;

#[derive(Clone, Copy)]
pub(crate) struct JsonColumn<'a>(pub(crate) &'a str);

impl JsonColumn<'_> {
    pub(crate) fn plain_object(self, bytes: &[u8]) -> Option<(Option<Value>, usize)> {
        let (sample, used) = plain::object(bytes, Some(self.0))?;
        Some((sample.map(plain::Cell::value), used))
    }

    /// Keep tentative results private until the entire document is valid.
    /// A noncompact row can appear after any number of compact records.
    pub(crate) fn fold<T>(
        self,
        bytes: &[u8],
        init: impl Fn() -> T,
        mut add: impl FnMut(&mut T, Value),
    ) -> Option<T> {
        let mut result = init();
        if plain::array(bytes, Some(self.0), |_, cell| {
            if let Some(cell) = cell {
                add(&mut result, cell.value());
            }
        }) {
            return Some(result);
        }
        result = init();
        visit_rows(bytes, self, |cell| {
            if let Some(value) = cell {
                add(&mut result, value);
            }
        })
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
