//! Decode JSON straight into the pipeline's representation. This keeps
//! array elements and object fields in one tree throughout an import.
use super::Value;
use indexmap::IndexMap;
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use std::fmt;

/// The JSON number model is specific to these adapters. Other formats can
/// still provide native types and conversions of their own.
#[derive(Debug)]
pub(crate) struct JsonValueInput(pub(crate) Value);

/// Visit one complete array with the normal JSON number, nesting and
/// duplicate-key rules. Callers must discard tentative work on failure:
/// even a valid closing bracket may be followed by more input (NDJSON).
pub(crate) fn visit_json_array(bytes: &[u8], visit: impl FnMut(Value)) -> bool {
    struct Rows<F>(F);

    impl<'de, F: FnMut(Value)> Visitor<'de> for Rows<F> {
        type Value = ();

        fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            out.write_str("a JSON array")
        }

        fn visit_seq<S: SeqAccess<'de>>(mut self, mut seq: S) -> Result<(), S::Error> {
            while let Some(JsonValueInput(row)) = seq.next_element()? {
                (self.0)(row);
            }
            Ok(())
        }
    }

    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let text = text.trim();
    if !text.starts_with('[') {
        return false;
    }
    let mut parser = serde_json::Deserializer::from_str(text);
    parser.deserialize_seq(Rows(visit)).is_ok() && parser.end().is_ok()
}

impl<'de> Deserialize<'de> for JsonValueInput {
    fn deserialize<D: Deserializer<'de>>(parser: D) -> Result<Self, D::Error> {
        parser.deserialize_any(JsonVisitor).map(Self)
    }
}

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
}
