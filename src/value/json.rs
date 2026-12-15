//! Decode JSON straight into the pipeline's representation. This keeps
//! array elements and object fields in one tree throughout an import.
use super::{NumericValue, Value};
use indexmap::IndexMap;
use serde::de::{Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use std::fmt;

/// The JSON number model is specific to these adapters. Other formats can
/// still provide native types and conversions of their own.
#[derive(Debug)]
pub(crate) struct JsonValueInput(pub(crate) Value);

/// Both normal rows and projected numbers use the same array framing,
/// nesting limit and end-of-input check. Discard tentative work on failure:
/// even a valid closing bracket may be followed by more input (NDJSON).
fn visit_rows<'de, V, F>(bytes: &'de [u8], visitor: V, visit: F) -> bool
where
    V: Visitor<'de> + Copy,
    F: FnMut(V::Value),
{
    struct Rows<V, F>(V, F);

    impl<'de, V: Visitor<'de> + Copy, F: FnMut(V::Value)> Visitor<'de> for Rows<V, F> {
        type Value = ();

        fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            out.write_str("a JSON array")
        }

        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<(), S::Error> {
            let Self(visitor, mut visit) = self;
            while let Some(row) = seq.next_element_seed(Decode(visitor))? {
                visit(row);
            }
            Ok(())
        }
    }

    visit_array(bytes, Rows(visitor, visit))
}

fn visit_array<'de>(bytes: &'de [u8], visitor: impl Visitor<'de, Value = ()>) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let text = text.trim();
    if !text.starts_with('[') {
        return false;
    }
    let mut parser = serde_json::Deserializer::from_str(text);
    parser.deserialize_seq(visitor).is_ok() && parser.end().is_ok()
}

struct Decode<V>(V);

impl<'de, V: Visitor<'de>> DeserializeSeed<'de> for Decode<V> {
    type Value = V::Value;

    fn deserialize<D: Deserializer<'de>>(self, parser: D) -> Result<Self::Value, D::Error> {
        parser.deserialize_any(self.0)
    }
}

pub(crate) fn visit_json_array(bytes: &[u8], visit: impl FnMut(Value)) -> bool {
    visit_rows(bytes, JsonVisitor, visit)
}

/// In document mode a prefix must still validate the rest of the array.
/// A small tail gets a validation/count pass to locate its first row,
/// avoiding the construction and destruction of all preceding records.
pub(crate) fn json_slice(bytes: &[u8], limit: usize, tail: bool, rows: &mut Vec<Value>) -> bool {
    struct Slice<'a> {
        skip: usize,
        limit: usize,
        rows: &'a mut Vec<Value>,
    }

    impl<'de> Visitor<'de> for Slice<'_> {
        type Value = ();

        fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            out.write_str("a JSON array")
        }

        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<(), S::Error> {
            let skip = || Decode(NumberProjection::Skip);
            for _ in 0..self.skip {
                if seq.next_element_seed(skip())?.is_none() {
                    return Ok(());
                }
            }
            while self.rows.len() < self.limit {
                let Some(JsonValueInput(row)) = seq.next_element()? else {
                    return Ok(());
                };
                self.rows.push(row);
            }
            while seq.next_element_seed(skip())?.is_some() {}
            Ok(())
        }
    }

    // Every member requires at least a byte plus a delimiter. A request
    // covering even the densest possible array needs no counting pass.
    let mut count = 0usize;
    if tail
        && limit > 0
        && limit < bytes.len() / 2
        && !NumberProjection::Skip.visit(bytes, |_| count += 1)
    {
        return false;
    }
    visit_array(
        bytes,
        Slice {
            skip: count.saturating_sub(limit),
            limit,
            rows,
        },
    )
}

/// Decode only the requested numeric scalar. Even an unselected value
/// must pass serde_json's ordinary Unicode, number and nesting checks.
/// IgnoredAny would accept some malformed strings and out-of-range numbers.
#[derive(Clone, Copy)]
pub(crate) enum NumberProjection<'a> {
    Scalar,
    Field(&'a str),
    Skip,
}

impl NumberProjection<'_> {
    pub(crate) fn visit(self, bytes: &[u8], visit: impl FnMut(Option<NumericValue>)) -> bool {
        visit_rows(bytes, self, visit)
    }
}

struct FieldName<'a>(Option<&'a str>);

impl<'de> Visitor<'de> for FieldName<'_> {
    type Value = bool;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a JSON field name")
    }

    fn visit_str<E>(self, name: &str) -> Result<bool, E> {
        Ok(self.0 == Some(name))
    }
}

impl<'de> Visitor<'de> for NumberProjection<'_> {
    type Value = Option<NumericValue>;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_bool<E: serde::de::Error>(self, value: bool) -> Result<Self::Value, E> {
        self.visit_i64(i64::from(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
        Ok(matches!(self, Self::Scalar).then_some(NumericValue::Int(value)))
    }

    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
        match i64::try_from(value) {
            Ok(n) => self.visit_i64(n),
            Err(_) => self.visit_f64(value as f64),
        }
    }

    fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
        Ok(matches!(self, Self::Scalar).then_some(NumericValue::Float(value)))
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
        Ok(match self {
            Self::Scalar => NumericValue::parse(value),
            _ => None,
        })
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
        while seq.next_element_seed(Decode(Self::Skip))?.is_some() {}
        Ok(None)
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let wanted = match self {
            Self::Field(name) => Some(name),
            _ => None,
        };
        let mut sample = None;
        while let Some(selected) = map.next_key_seed(Decode(FieldName(wanted)))? {
            if selected {
                // The last duplicate wins, even if it is null or nonnumeric.
                sample = map.next_value_seed(Decode(Self::Scalar))?;
            } else {
                map.next_value_seed(Decode(Self::Skip))?;
            }
        }
        Ok(sample)
    }
}

impl<'de> Deserialize<'de> for JsonValueInput {
    fn deserialize<D: Deserializer<'de>>(parser: D) -> Result<Self, D::Error> {
        parser.deserialize_any(JsonVisitor).map(Self)
    }
}

#[derive(Clone, Copy)]
struct JsonVisitor;

impl<'de> Visitor<'de> for JsonVisitor {
    type Value = Value;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("a JSON value")
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Int(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(match i64::try_from(value) {
            Ok(number) => Value::Int(number),
            Err(_) => Value::Float(value as f64),
        })
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(Value::Float(value))
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> Result<Value, E> {
        Ok(Value::String(value))
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Value, S::Error> {
        let mut items = Vec::new();
        while let Some(JsonValueInput(item)) = seq.next_element()? {
            items.push(item);
        }
        Ok(Value::List(items))
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Value, M::Error> {
        let mut record = IndexMap::new();
        while let Some((key, JsonValueInput(value))) = map.next_entry()? {
            record.insert(key, value);
        }
        Ok(Value::Record(record))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::SerializableValue;

    #[test]
    fn direct_decode_preserves_json_boundary_rules() {
        for text in [
            r#"{"z":0,"a":null,"z":["\u03bb",{"x":true,"y":false}]}"#,
            r#"[9007199254740993,-9223372036854775808,9223372036854775807,9223372036854775808,18446744073709551615]"#,
            r#"[-0,1.0,1e-8,3.5,"000123","𝄞","熵",{},[]]"#,
        ] {
            let JsonValueInput(decoded) = serde_json::from_str(text).unwrap();
            let legacy = Value::from_json(serde_json::from_str(text).unwrap());
            assert_eq!(format!("{decoded:?}"), format!("{legacy:?}"));
            assert_eq!(
                serde_json::to_string(&SerializableValue(decoded)).unwrap(),
                serde_json::to_string(&legacy.to_json()).unwrap()
            );
        }
    }

    #[test]
    fn invalid_documents_keep_parser_diagnostics_and_depth_limit() {
        let deep = format!("{}0{}", "[".repeat(130), "]".repeat(130));
        for text in ["[1,2,]", r#"{"a":1, "b" 2}"#, r#""\uD830""#, "1e999", &deep] {
            let before = serde_json::from_str::<serde_json::Value>(text).unwrap_err();
            let after = serde_json::from_str::<JsonValueInput>(text).unwrap_err();
            assert_eq!(before.to_string(), after.to_string());
        }
    }

    #[test]
    fn projected_numbers_agree_with_materialized_rows() {
        let text = r#"[{"n":1,"\u006e":"9007199254740993","other":[1,{"n":10}]},
            {"n":42,"n":null},{"n":false},{"n":"3.50"},{"n":18446744073709551615},
            {"n":1,"n":{"n":5}},{"n":[1,2]},{"n":"NaN"},{"n":1e-99},
            7,9.5,-0,true,"0.3",null,[],{}]"#;
        let JsonValueInput(Value::List(rows)) = serde_json::from_str(text).unwrap() else {
            unreachable!()
        };
        for mode in [
            NumberProjection::Scalar,
            NumberProjection::Field("n"),
            NumberProjection::Skip,
        ] {
            let expected: Vec<_> = rows
                .iter()
                .map(|row| match mode {
                    NumberProjection::Scalar => row.as_number(),
                    NumberProjection::Field(field) => row.get(field).and_then(Value::as_number),
                    NumberProjection::Skip => None,
                })
                .collect();
            let mut actual = Vec::new();
            assert!(mode.visit(text.as_bytes(), |x| actual.push(x)));
            assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
        }
    }

    #[test]
    fn projected_numbers_still_validate_every_byte_and_nesting_level() {
        let nested = format!("{}1{}", "[".repeat(130), "]".repeat(130));
        for bad in [
            r#"{"n":1,"extra":1e999}"#,
            r#"{"n":1,"extra":"\uD800"}"#,
            r#"{"n":1,"\uDC00":2}"#,
            r#"[1,2,]"#,
            &nested,
        ] {
            let text = format!("[1,{bad}]");
            for mode in [
                NumberProjection::Skip,
                NumberProjection::Scalar,
                NumberProjection::Field("n"),
            ] {
                assert!(!mode.visit(text.as_bytes(), |_| {}), "{text}");
            }
        }
        for depth in 124..=129 {
            let text = format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
            let valid = serde_json::from_str::<JsonValueInput>(&text).is_ok();
            assert_eq!(
                NumberProjection::Skip.visit(text.as_bytes(), |_| {}),
                valid,
                "depth={depth}"
            );
        }
    }
}
