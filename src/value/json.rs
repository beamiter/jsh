//! Decode JSON straight into the pipeline's representation. This keeps
//! array elements and object fields in one tree throughout an import.
mod column;
mod plain;
use super::{NumericValue, Value};
pub(crate) use column::JsonColumn;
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

/// Visit only the columns requested by a summary. The map fixes their slot
/// order and marks columns that are only used as numbers. Reuse the same
/// slots across rows and wait for the end of each object before publishing
/// it, since a duplicate key replaces even a previously valid number.
pub(crate) fn visit_json_fields(
    bytes: &mut [u8],
    numeric_only: &IndexMap<String, bool>,
    mut visit: impl FnMut(&[Value]),
) -> bool {
    const SMALL_COLUMNS: usize = 4;
    struct Rows<'a, F>(&'a IndexMap<String, bool>, F);
    struct Row<'a>(&'a IndexMap<String, bool>, &'a mut [Value]);
    struct Column<'a>(&'a IndexMap<String, bool>);

    impl<'de> Visitor<'de> for Column<'_> {
        type Value = Option<usize>;

        fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            out.write_str("a JSON field name")
        }

        fn visit_str<E>(self, name: &str) -> Result<Self::Value, E> {
            // Small projections often have just one key and one measure.
            Ok(if self.0.len() <= SMALL_COLUMNS {
                self.0.keys().position(|key| key == name)
            } else {
                self.0.get_index_of(name)
            })
        }
    }

    impl<'de> Visitor<'de> for Row<'_> {
        type Value = ();

        fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            out.write_str("a JSON value")
        }

        // A nonrecord has no fields, but still contributes a row to count.
        fn visit_unit<E>(self) -> Result<(), E> {
            Ok(())
        }
        fn visit_bool<E>(self, _: bool) -> Result<(), E> {
            Ok(())
        }
        fn visit_i64<E>(self, _: i64) -> Result<(), E> {
            Ok(())
        }
        fn visit_u64<E>(self, _: u64) -> Result<(), E> {
            Ok(())
        }
        fn visit_f64<E>(self, _: f64) -> Result<(), E> {
            Ok(())
        }
        fn visit_str<E>(self, _: &str) -> Result<(), E> {
            Ok(())
        }

        fn visit_seq<S: SeqAccess<'de>>(self, seq: S) -> Result<(), S::Error> {
            NumberProjection::Skip.visit_seq(seq).map(|_| ())
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
            while let Some(slot) = map.next_key_seed(Decode(Column(self.0)))? {
                let Some(i) = slot else {
                    map.next_value_seed(Decode(NumberProjection::Skip))?;
                    continue;
                };
                self.1[i] = if self.0[i] {
                    numeric_cell(map.next_value_seed(Decode(NumberProjection::Scalar))?)
                } else {
                    map.next_value::<JsonValueInput>()?.0
                };
            }
            Ok(())
        }
    }

    impl<'de, F: FnMut(&[Value])> Visitor<'de> for Rows<'_, F> {
        type Value = ();

        fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
            out.write_str("a JSON array")
        }

        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<(), S::Error> {
            let Self(fields, mut visit) = self;
            let mut row = vec![Value::Null; fields.len()];
            while seq
                .next_element_seed(Decode(Row(fields, &mut row)))?
                .is_some()
            {
                visit(&row);
                row.fill(Value::Null);
            }
            Ok(())
        }
    }

    fn numeric_cell(sample: Option<NumericValue>) -> Value {
        match sample {
            Some(NumericValue::Int(n)) => Value::Int(n),
            Some(NumericValue::Float(n)) => Value::Float(n),
            None => Value::Null,
        }
    }

    // For small summaries, stage borrowed cells by slot. Only convert the
    // last occurrence of a key, and reuse string storage between rows.
    if numeric_only.len() > SMALL_COLUMNS {
        return visit_array(bytes, Rows(numeric_only, visit));
    }
    let mut row = vec![Value::Null; numeric_only.len()];
    let parsed = plain::array_fields(
        bytes,
        [const { None }; SMALL_COLUMNS],
        |pending, key, cell| {
            if let Some(i) = numeric_only.keys().position(|name| name.as_bytes() == key) {
                pending[i] = Some(cell);
            }
        },
        |pending, _| {
            for (i, slot) in row.iter_mut().enumerate() {
                match pending[i].take() {
                    None => *slot = Value::Null,
                    Some(cell) if numeric_only[i] => *slot = numeric_cell(cell.number()),
                    Some(cell) => cell.write_value(slot),
                }
            }
            visit(&row);
        },
    );
    complete_array(bytes, parsed, |suffix| {
        visit_array(suffix, Rows(numeric_only, visit))
    })
}

/// In document mode a prefix must still validate the rest of the array.
/// A small tail gets a validation/count pass to locate its first row,
/// avoiding the construction and destruction of all preceding records.
pub(crate) fn json_slice(bytes: &[u8], limit: usize, tail: bool, rows: &mut Vec<Value>) -> bool {
    // Retain byte slices only for a small selection. Even a short prefix
    // in document mode must validate all rows, including those after it.
    if limit <= 4096 {
        let mut selected = std::collections::VecDeque::new();
        if plain::array(bytes, None, |row, _| {
            if tail && limit > 0 && selected.len() == limit {
                selected.pop_front();
            }
            if selected.len() < limit {
                selected.push_back(row);
            }
        })
        .is_ok()
        {
            for row in selected {
                let Ok(JsonValueInput(value)) = serde_json::from_slice(row) else {
                    return false;
                };
                rows.push(value);
            }
            return true;
        }
    }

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

    let mut count = 0usize;
    if tail && limit > 0 && !NumberProjection::Skip.visit(bytes, |_| count += 1) {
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

    fn field(&self) -> Option<&str> {
        match self {
            Self::Field(key) => Some(key),
            _ => None,
        }
    }

    pub(crate) fn plain_object(self, bytes: &[u8]) -> Option<(Option<NumericValue>, usize)> {
        let (sample, used) = plain::object(bytes, self.field())?;
        Some((sample.and_then(plain::Cell::number), used))
    }

    pub(crate) fn project_array(
        self,
        bytes: &mut [u8],
        visit: impl FnMut(Option<NumericValue>),
    ) -> bool {
        project_rows(
            bytes,
            self,
            self.field(),
            |cell| cell.and_then(plain::Cell::number),
            visit,
        )
    }
}

fn project_rows<T>(
    bytes: &mut [u8],
    visitor: impl for<'de> Visitor<'de, Value = Option<T>> + Copy,
    wanted: Option<&str>,
    convert: impl Fn(Option<plain::Cell<'_>>) -> Option<T>,
    mut visit: impl FnMut(Option<T>),
) -> bool {
    let parsed = plain::array(bytes, wanted, |_, cell| visit(convert(cell)));
    complete_array(bytes, parsed, |suffix| visit_rows(suffix, visitor, visit))
}

/// Resume normal decoding at a row boundary. The reader owns the document,
/// so its preceding comma can temporarily frame the suffix as a JSON array.
/// This preserves the original nesting limit without copying or rereading
/// the prefix. Restore the comma before any fallback or diagnostic.
fn complete_array(
    bytes: &mut [u8],
    parsed: Result<(), usize>,
    fallback: impl FnOnce(&[u8]) -> bool,
) -> bool {
    match parsed {
        Ok(()) => true,
        Err(0) => fallback(bytes),
        Err(offset) => {
            debug_assert_eq!(bytes[offset], b',');
            // An empty suffix would accept an illegal trailing comma.
            if plain::skip_spaces(&bytes[offset + 1..]).starts_with(b"]") {
                return false;
            }
            bytes[offset] = b'[';
            let valid = fallback(&bytes[offset..]);
            bytes[offset] = b',';
            valid
        }
    }
}

pub(crate) fn json_count(bytes: &mut [u8]) -> Option<usize> {
    let mut count = 0;
    NumberProjection::Skip
        .project_array(bytes, |_| count += 1)
        .then_some(count)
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
    fn compact_projection_matches_serde_on_single_byte_mutations() {
        let sample = br#"[{"x":"ab","n":-23,"y":true},{"n":false,"n":"3.5"},{"n":4,"n":null}]"#;
        let projection = NumberProjection::Field("n");
        let check = |bytes: &[u8]| {
            let mut fast = Vec::new();
            let mut input = bytes.to_vec();
            let valid = projection.project_array(&mut input, |n| fast.push(n));
            assert_eq!(input, bytes);
            let mut expected = Vec::new();
            assert_eq!(
                valid,
                projection.visit(bytes, |n| expected.push(n)),
                "{bytes:?}"
            );
            if !valid {
                return false;
            }
            assert_eq!(format!("{fast:?}"), format!("{expected:?}"), "{bytes:?}");
            true
        };
        assert!(check(sample));
        let mut changed = sample.to_vec();
        for (i, &original) in sample.iter().enumerate() {
            for byte in 0..=u8::MAX {
                changed[i] = byte;
                check(&changed);
            }
            changed[i] = original;
            changed.remove(i);
            check(&changed);
            changed.insert(i, original);
        }
    }

    #[test]
    fn compact_projection_defers_noncanonical_rows_to_serde() {
        for row in [
            r#"{"n":-0}"#,
            r#"{"n":01}"#,
            r#"{"n":0.5}"#,
            r#"{"n":9999999999999999999}"#,
            r#"{"n":1,"x":1e999}"#,
            r#"{"n":1,"x":"λ"}"#,
            r#"{"n":1,"x":"\uD800"}"#,
            r#"{"n":1,}"#,
            r#"{"n":1},"#,
            r#"{"n": 1}"#,
        ] {
            let bytes = format!("[{row}]");
            assert!(
                plain::array(bytes.as_bytes(), None, |_, _| {}).is_err(),
                "{row}"
            );
        }
    }

    #[test]
    fn projected_summaries_match_full_rows_across_compact_and_general_input() {
        let columns = [
            ("service", false),
            ("n", true),
            ("v", false),
            ("amount", true),
            ("extra", false),
        ];
        let check = |input: &[u8]| {
            for width in 0..=columns.len() {
                let fields = columns[..width]
                    .iter()
                    .map(|&(name, numeric)| (name.to_owned(), numeric))
                    .collect();
                let mut bytes = input.to_vec();
                let mut actual = Vec::new();
                let accepted = visit_json_fields(&mut bytes, &fields, |row| {
                    actual.push(row.to_vec());
                });
                assert_eq!(bytes, input);
                let mut expected = Vec::new();
                let valid = visit_json_array(input, |row| {
                    let mut projected = Vec::new();
                    for (name, &numeric) in &fields {
                        let cell = row.get(name).unwrap_or(&Value::Null);
                        projected.push(if numeric {
                            match cell.as_number() {
                                Some(NumericValue::Int(n)) => Value::Int(n),
                                Some(NumericValue::Float(n)) => Value::Float(n),
                                None => Value::Null,
                            }
                        } else {
                            cell.clone()
                        });
                    }
                    expected.push(projected);
                });
                assert_eq!(accepted, valid, "width {width}, {input:?}");
                if valid {
                    assert_eq!(
                        format!("{actual:?}"),
                        format!("{expected:?}"),
                        "width {width}"
                    );
                }
            }
        };
        let rows = [
            r#"{"service":"a","n":1,"amount":"3","v":"01"}"#,
            r#"{"service":"longer","n":-10,"n":null,"amount":true}"#,
            r#"{"v":"s","n":"4.5","service":"b","service":"c"}"#,
            r#"{"amount":-4,"extra":false}"#,
            r#"{"service":"d","service":true,"n":true}"#,
            r#"{"n":"1","service":"z","amount":"9007199254740993"}"#,
        ];
        let prefix = rows.join(" \t\r\n,");
        check(format!("[{prefix}\n]").as_bytes());
        for suffix in [
            r#"{"n":1,"\u006e":2,"service":"λ"}"#,
            r#"{"n":5,"ignored":[[],{"x":0}],"service":"a","v":[]},1,null"#,
            r#"{"service":null,"n":-0,"amount":1.5,"v":1e8}"#,
            r#"{"n":1,"ignored":1e999}"#,
            r#"{"n":2,"ignored":"\uD800"}"#,
            r#"{"n":3,}"#,
            r#"{"n":4}{}"#,
            r#"{"n":5}]"#,
            r#"{"n":6},"#,
            "\u{000c}",
            " \t\r\n",
            "",
        ] {
            check(format!(" [{prefix}, {suffix}] ").as_bytes());
            check(format!("[{prefix},{suffix}]").as_bytes());
        }
        let mut bad = format!(r#"[{prefix},{{"service":"a","ignored":"#).into_bytes();
        bad.extend_from_slice(b"\"\xff\"}]");
        check(&bad);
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
