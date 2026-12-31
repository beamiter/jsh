//! Decode JSON straight into the pipeline's representation. This keeps
//! array elements and object fields in one tree throughout an import.
mod column;
mod fields;
mod numeric;
mod plain;
use super::{NumericValue, Value};
pub(crate) use column::{JsonColumn, JsonRow};
pub(crate) use fields::{JsonFields, JsonKeyCache};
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
/// Keep only the requested rows. If a tail needs the general decoder,
/// count only the uncommitted suffix before constructing the result.
pub(crate) fn json_slice(
    bytes: &mut [u8],
    limit: usize,
    tail: bool,
    rows: &mut Vec<Value>,
) -> bool {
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

    // Offsets stay valid while complete_array temporarily replaces the
    // comma before the first row that needs the general decoder.
    let mut selected = std::collections::VecDeque::new();
    let parsed = if limit <= 4096 {
        plain::validated_array(bytes, |range| {
            if tail && limit > 0 && selected.len() == limit {
                selected.pop_front();
            }
            if selected.len() < limit {
                selected.push_back(range);
            }
            tail || selected.len() < limit
        })
    } else {
        Err(0)
    };

    // A late escape or exponent can displace some or all of the retained
    // tail. Count just those remaining rows and discard displaced ranges
    // before decoding, even if those ranges contain very large records.
    let mut suffix_count = 0usize;
    if tail && limit > 0 && parsed.is_err() {
        if !complete_array(bytes, parsed, |suffix| {
            NumberProjection::Skip.visit(suffix, |_| suffix_count += 1)
        }) {
            return false;
        }
        let keep = limit.saturating_sub(suffix_count);
        selected.drain(..selected.len().saturating_sub(keep));
    }
    for range in selected {
        let Ok(JsonValueInput(value)) = serde_json::from_slice(&bytes[range]) else {
            return false;
        };
        rows.push(value);
    }
    complete_array(bytes, parsed, |suffix| {
        visit_array(
            suffix,
            Slice {
                skip: suffix_count.saturating_sub(limit),
                limit,
                rows,
            },
        )
    })
}

/// The last member of a JSON array stays with the ordinary reader, which
/// owns the closing bracket and any trailing data.
#[derive(Clone, Copy)]
pub(crate) enum JsonRecordEnd {
    Line,
    Comma,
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
        // A count and a scalar fold over records need a validated row
        // boundary only. No field names or integer values need retaining.
        let Self::Field(name) = self else {
            return plain::scan_object(bytes, |_, _| {}).map(|used| (None, used));
        };
        let (sample, used) = plain::object(bytes, Some(name))?;
        Some((sample.and_then(plain::Cell::number), used))
    }

    pub(crate) fn project_array(
        self,
        bytes: &mut [u8],
        mut visit: impl FnMut(Option<NumericValue>),
    ) -> bool {
        if matches!(self, Self::Skip) {
            let parsed = plain::validated_array(bytes, |_| {
                visit(None);
                true
            });
            return complete_array(bytes, parsed, |suffix| visit_rows(suffix, self, visit));
        }
        if self.field().is_none() {
            return project_rows(bytes, self, None, |_| None, visit);
        }
        let parsed = {
            let mut scan = self.buffered_objects();
            plain::array_fields(
                bytes,
                None,
                |sample, row| {
                    let (value, used) = scan(row)?;
                    *sample = value;
                    Some(used)
                },
                |sample, _| visit(sample.take()),
            )
        };
        complete_array(bytes, parsed, |suffix| visit_rows(suffix, self, visit))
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
    fallback: impl FnOnce(&mut [u8]) -> bool,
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
            let valid = fallback(&mut bytes[offset..]);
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
        let sample = r#"[{"x":"ab","n":-23,"y":true},{"n":false,"n":"3.5"},{"n":4,"n":null},{"n":-0.125,"v":17.02},{"标签": "华东", "n": 2}]"#.as_bytes();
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
    fn repeated_fields_match_uncached_projection_on_every_byte_change() {
        let first = r#"{"n":7,"标签":"东","n":123,"ok":true}"#.as_bytes();
        let projection = NumberProjection::Field("n");
        let check = |row: &[u8]| {
            let ordinary = projection.plain_object(row);
            for dynamic in [false, true] {
                let mut scan = projection.buffered_objects();
                scan(first).unwrap();
                if dynamic {
                    // A changing unselected cell transitions to key matching.
                    scan(r#"{"n":3,"标签":"西","n":2,"ok":false}"#.as_bytes()).unwrap();
                }
                let cached = scan(row);
                assert_eq!(format!("{cached:?}"), format!("{ordinary:?}"), "{row:?}");
            }
        };
        let mut row = first.to_vec();
        for (index, &original) in first.iter().enumerate() {
            for byte in 0..=u8::MAX {
                row[index] = byte;
                check(&row);
            }
            row.remove(index);
            check(&row);
            row.insert(index, original);
        }
        for cell in [
            "0",
            "-0",
            "true",
            "null",
            r#""3.50""#,
            "1e999",
            "[1]",
            "2,\"n\":4",
        ] {
            check(format!(r#"{{"n":7,"标签":"东","n":{cell},"ok":true}}"#).as_bytes());
        }
    }

    #[test]
    fn plain_rows_accept_utf8_and_common_separator_spacing() {
        for n in [0, 1, 11, 12, 13, 31, 64, 1024] {
            let pad = "x".repeat(n);
            let text = format!("{pad}华东𝄞λ{pad}");
            let key = format!("{pad}地区");
            let bytes =
                format!(r#"[{{"{key}":1,"{key}":"{text}"}}, {{"n": true, "{key}": "{text}"}}]"#);
            let mut count = 0;
            plain::array(bytes.as_bytes(), Some(&key), |row, cell| {
                let JsonValueInput(full) = serde_json::from_slice(row).unwrap();
                let selected = cell.unwrap().value();
                assert_eq!(Some(&selected), full.get(&key));
                assert_eq!(selected, Value::String(text.clone()));
                count += 1;
            })
            .unwrap();
            assert_eq!(count, 2);
        }
    }

    #[test]
    fn compact_projection_defers_noncanonical_rows_to_serde() {
        for row in [
            r#"{"n":-0}"#,
            r#"{"n":01}"#,
            r#"{"n":0.5e2}"#,
            r#"{"n":0.0000000000000005}"#,
            r#"{"n":9999999999999999999}"#,
            r#"{"n":1,"x":1e999}"#,
            r#"{"n":1,"x":"\u03bb"}"#,
            r#"{"n":1,"x":"\uD800"}"#,
            r#"{"n":1,}"#,
            r#"{"n":1},"#,
            "{\"n\":\n1}",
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
                let accepted = JsonFields {
                    columns: &fields,
                    required: None,
                }
                .array(
                    &mut bytes,
                    |_| true,
                    |row| {
                        actual.push(row.to_vec());
                    },
                );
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
            r#"{"service": "华东", "n": 1, "v": "地区", "amount": 1.75}"#,
            r#"{"service":0.5,"n":-0.25,"amount":42.0,"v":-0.0}"#,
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

    // Decode all rows with serde as a reference for the compact scanner.
    // A failed probe must leave the original document intact for NDJSON retry.
    fn check_count_and_slices(input: &[u8], limit: usize) {
        let mut expected = Vec::new();
        let valid = visit_json_array(input, |row| expected.push(row));
        let mut bytes = input.to_vec();
        assert_eq!(
            json_count(&mut bytes),
            valid.then_some(expected.len()),
            "{input:?}"
        );
        assert_eq!(bytes, input);
        for tail in [false, true] {
            let mut rows = Vec::new();
            assert_eq!(
                json_slice(&mut bytes, limit, tail, &mut rows),
                valid,
                "tail={tail}, {input:?}"
            );
            assert_eq!(bytes, input);
            if valid {
                let len = limit.min(expected.len());
                let start = if tail { expected.len() - len } else { 0 };
                assert_eq!(
                    rows,
                    &expected[start..start + len],
                    "tail={tail}, {input:?}"
                );
            }
        }
    }

    #[test]
    fn validated_arrays_recheck_every_byte_in_a_repeated_layout() {
        // Exercise the second half of the 128-byte window, including the
        // final field, closing brace, array delimiter and following space.
        let row =
            r#"{"n":123,"label":"西a?1","ok":true,"other":"0123456789abcdefgh","end":-987}, "#;
        let mut bytes = format!("[{}null]", row.repeat(9)).into_bytes();
        let start = 1 + 6 * row.len();
        // The head excludes the changed row, the tail includes it. Two more
        // whole records follow it so the scanner still has full lookahead.
        check_count_and_slices(&bytes, 4);
        for (i, original) in row.bytes().enumerate() {
            for replacement in [0xff, 0, b'0', b'9', b'"', b'\\', b',', b']', b' '] {
                bytes[start + i] = replacement;
                check_count_and_slices(&bytes, 4);
            }
            bytes[start + i] = original;
        }
    }

    #[test]
    fn scalar_exceptions_leave_the_rest_of_the_document_on_the_compact_path() {
        let head = r#"  [{"n":1},{"n":2}"#;
        for value in [
            r#"{"n":3,"\u006e":4}"#,
            r#"{"n":1.5e2}"#,
            r#""\uD83D\uDE03""#,
            r#"{"\u006b":[{"\u0066":[-0,1E+2,12345678901234567890123456789]}]}"#,
            r#"{"m":"line\n\t\"},] ", "n":5e-324}"#,
            r#"0.12345678901234567890123456789"#,
        ] {
            let doc = format!("{head}, \r\n{value},null,42,0]");
            let mut ranges = Vec::new();
            let parsed = plain::validated_array(doc.as_bytes(), |range| {
                ranges.push(range);
                true
            });
            assert_eq!(parsed, Ok(()), "{doc}");
            assert_eq!(ranges.len(), 6);
            assert_eq!(&doc[ranges[2].clone()], value);
            for limit in [1, 3, 5] {
                check_count_and_slices(doc.as_bytes(), limit);
            }
        }
    }

    #[test]
    fn partial_json_heads_resume_at_the_comma_and_restore_it_on_error_or_success() {
        let head = r#"  [{"n":1},{"n":2},{"n":1e2}"#;
        for suffix in [
            "[[[[[[[[[1e2]]]]]]]]]",
            r#"{"n":"\uD800"}"#,
            r#"{"\uDC00":0}"#,
            r#"{"n":1e999}"#,
            "[1,]",
        ] {
            let doc = format!("{head}, \r\n{suffix},null,42,0]");
            let bytes = doc.as_bytes();
            assert_eq!(plain::validated_array(bytes, |_| true), Err(head.len()));
            check_count_and_slices(bytes, 5);
        }
    }

    #[test]
    fn tails_retain_only_the_rows_not_displaced_by_the_decoded_suffix() {
        // Mix whitespace and repeated layouts so a range is always relative
        // to the document, never to the first record or a trimmed slice.
        let mut head = String::from("  \r\n[");
        for i in 0..40 {
            head.push_str(&format!(r#" {{"n":{i},"x":"行"}} "#));
            if i != 39 {
                head.push_str(",\n");
            }
        }
        for following in 0..=7 {
            let extra = ", 42".repeat(following);
            for value in [
                r#"{"x":"a\tb","x":"\u0063"}"#,
                r#"{"n":1e3}"#,
                r#""\uD83D\uDE03""#,
                "18446744073709551615",
                "[[[[[[[[[1e3]]]]]]]]]",
            ] {
                let text = format!("{head}, \r\n{value}{extra}]  ");
                assert_eq!(
                    plain::validated_array(text.as_bytes(), |_| true),
                    if value.starts_with('[') {
                        Err(head.len())
                    } else {
                        Ok(())
                    }
                );
                for limit in [0, 1, 5, 40, 4096, 4097] {
                    check_count_and_slices(text.as_bytes(), limit);
                }
            }
        }
        for invalid in [
            r#"1e2, 42,"#,
            r#""\ud800""#,
            "1e9999",
            "1e2] []",
            "1e2, [0,]",
        ] {
            let text = format!("{head}, {invalid}]");
            check_count_and_slices(text.as_bytes(), 5);
        }
    }

    #[test]
    fn discarded_runs_leave_the_last_comma_for_the_suffix_decoder() {
        let mut prefix = String::from(" \n[");
        prefix.push_str("{\"n\":42,\"tag\":\"x\"} \r\n,\t ".repeat(40).as_str());
        let comma = prefix.rfind(',').unwrap();
        prefix.push_str(&" ".repeat(256));
        for suffix in [
            "[[[[[[[[[1e2]]]]]]]]]]",
            "]",
            "\x0c1]",
            r#"{"n":01}]"#,
            r#"{"v":"a\uD800b"}]"#,
        ] {
            let text = format!("{prefix}{suffix}");
            let mut seen = 0;
            let parsed = plain::validated_array(text.as_bytes(), |range| {
                assert_eq!(&text[range], r#"{"n":42,"tag":"x"}"#);
                seen += 1;
                seen < 5
            });
            assert_eq!(seen, 5);
            assert_eq!(parsed, Err(comma));
            for limit in [0, 1, 5] {
                check_count_and_slices(text.as_bytes(), limit);
            }
        }
    }
}
