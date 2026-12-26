/// Typed pipeline values (nushell-style).
///
/// Phase 5a: foundation for in-process structured pipelines.
/// `Closure` is declared but only populated in Phase 5b.
use indexmap::IndexMap;
use serde_json::{Number, Value as JsonValue};
use std::borrow::Borrow;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

mod json;
pub(crate) use json::{
    json_count, json_slice, visit_json_array, JsonColumn, JsonFields, JsonKeyCache, JsonRecordEnd,
    JsonRow, JsonValueInput, NumberProjection,
};

#[derive(Debug, Clone)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    List(Vec<Value>),
    Record(IndexMap<String, Value>),
    Binary(Vec<u8>),
    Closure(Arc<ClosureData>),
}

/// Serialize a value directly, with each format's handling of floats.
pub(crate) struct SerializableValue<T>(pub(crate) T);

impl<T: Borrow<Value>> serde::Serialize for SerializableValue<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0.borrow() {
            Value::Null | Value::Closure(_) => serializer.serialize_unit(),
            Value::Bool(flag) => serializer.serialize_bool(*flag),
            Value::Int(number) => serializer.serialize_i64(*number),
            Value::Float(number) => serializer.serialize_f64(*number),
            Value::String(text) => serializer.serialize_str(text),
            Value::List(items) => serializer.collect_seq(items.iter().map(SerializableValue)),
            Value::Record(fields) => serializer.collect_map(
                fields
                    .iter()
                    .map(|(key, value)| (key, SerializableValue(value))),
            ),
            Value::Binary(data) => {
                serializer.serialize_str(&format!("<binary {} bytes>", data.len()))
            }
        }
    }
}

/// Closure payload. `captured` is a by-value snapshot of let_vars taken at
/// definition time so the closure is a pure value (no aliasing surprises).
#[derive(Debug, Clone)]
pub struct ClosureData {
    pub params: Vec<String>,
    pub body_src: String,
    pub captured: HashMap<String, Value>,
}

impl ClosureData {
    /// Resolve a closure-local binding without cloning its captured scope or
    /// argument records. Missing parameters still shadow captures with Null.
    pub(crate) fn lookup<'a>(&'a self, args: &'a [Value], name: &str) -> Option<&'a Value> {
        lookup_closure_binding(&self.params, &self.captured, args, name)
    }
}

pub(crate) fn lookup_closure_binding<'a>(
    params: &[String],
    captured: &'a HashMap<String, Value>,
    args: &'a [Value],
    name: &str,
) -> Option<&'a Value> {
    if let Some(index) = params.iter().rposition(|parameter| parameter == name) {
        return Some(args.get(index).unwrap_or(&Value::Null));
    }
    captured
        .get(name)
        .or_else(|| (name == "in").then(|| args.first().unwrap_or(&Value::Null)))
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => a == b,
            (Value::Int(a), Value::Float(b)) | (Value::Float(b), Value::Int(a)) => {
                compare_int_float(*a, *b) == Some(std::cmp::Ordering::Equal)
            }
            (Value::String(a), Value::String(b)) => a == b,
            (Value::List(a), Value::List(b)) => a == b,
            (Value::Record(a), Value::Record(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b.iter())
                        .all(|((ka, va), (kb, vb))| ka == kb && va == vb)
            }
            (Value::Binary(a), Value::Binary(b)) => a == b,
            _ => false,
        }
    }
}

/// Compare without rounding an integer to f64 first. Above 2^53, adjacent
/// integers no longer have distinct floating-point representations.
pub(crate) fn compare_int_float(integer: i64, float: f64) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;
    if float.is_nan() {
        return None;
    }
    if float >= 9_223_372_036_854_775_808.0 {
        return Some(Ordering::Less);
    }
    if float < -9_223_372_036_854_775_808.0 {
        return Some(Ordering::Greater);
    }
    match integer.cmp(&(float as i64)) {
        Ordering::Equal if float.fract() > 0.0 => Some(Ordering::Less),
        Ordering::Equal if float.fract() < 0.0 => Some(Ordering::Greater),
        order => Some(order),
    }
}

/// Numeric projection shared by comparisons and exact aggregations. Integer
/// strings and booleans retain their integral representation; explicitly
/// floating-point input stays floating point.
#[derive(Debug, Clone, Copy)]
pub(crate) enum NumericValue {
    Int(i64),
    Float(f64),
}

impl NumericValue {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        text.parse::<i64>()
            .map(Self::Int)
            .ok()
            .or_else(|| text.parse::<f64>().ok().map(Self::Float))
    }

    pub(crate) fn as_f64(self) -> f64 {
        match self {
            Self::Int(number) => number as f64,
            Self::Float(number) => number,
        }
    }

    pub(crate) fn is_nan(self) -> bool {
        matches!(self, Self::Float(number) if number.is_nan())
    }

    pub(crate) fn compare(self, other: Self) -> Option<std::cmp::Ordering> {
        match (self, other) {
            (Self::Int(a), Self::Int(b)) => Some(a.cmp(&b)),
            (Self::Int(a), Self::Float(b)) => compare_int_float(a, b),
            (Self::Float(a), Self::Int(b)) => {
                compare_int_float(b, a).map(std::cmp::Ordering::reverse)
            }
            (Self::Float(a), Self::Float(b)) => a.partial_cmp(&b),
        }
    }

    pub(crate) fn sort_order(self, other: Self) -> std::cmp::Ordering {
        // Relational comparisons remain unordered for NaN. Sorting needs a
        // total order, so all NaNs form a stable group after other numbers.
        self.compare(other)
            .unwrap_or_else(|| self.is_nan().cmp(&other.is_nan()))
    }
}

impl Value {
    /// Approximate retained bytes when a value is cloned. Used for soft
    /// batching limits, including nested data. Closures share their Arc.
    pub(crate) fn estimated_size(&self) -> usize {
        std::mem::size_of::<Self>()
            + match self {
                Self::String(s) => s.capacity(),
                Self::Binary(b) => b.capacity(),
                Self::Record(fields) => fields
                    .iter()
                    .map(|(key, value)| {
                        std::mem::size_of::<String>() + key.capacity() + value.estimated_size()
                    })
                    .sum(),
                Self::List(items) => items.iter().map(Self::estimated_size).sum(),
                _ => 0,
            }
    }

    /// Best-effort string projection for comparison/display.
    pub fn to_display_string(&self) -> String {
        self.display_text().to_string()
    }

    pub(crate) fn display_text(&self) -> impl fmt::Display + '_ {
        ValueText(self)
    }

    /// Try to coerce to f64 for numeric comparisons / math.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(i) => Some(*i as f64),
            Value::Float(f) => Some(*f),
            Value::String(s) => s.parse::<f64>().ok(),
            Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            _ => None,
        }
    }

    pub(crate) fn as_number(&self) -> Option<NumericValue> {
        match self {
            Self::Int(number) => Some(NumericValue::Int(*number)),
            Self::Float(number) => Some(NumericValue::Float(*number)),
            Self::String(text) => NumericValue::parse(text),
            Self::Bool(value) => Some(NumericValue::Int(i64::from(*value))),
            _ => None,
        }
    }

    /// Shared ordering for `sort` and `sort-by`: null, numeric values, then
    /// other values by their display text. Fixed classes keep the comparison
    /// transitive when numeric and nonnumeric strings are mixed.
    pub(crate) fn compare_for_sort(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match (self, other) {
            (Self::Null, Self::Null) => Ordering::Equal,
            (Self::Null, _) => Ordering::Less,
            (_, Self::Null) => Ordering::Greater,
            _ => match (self.as_number(), other.as_number()) {
                (Some(a), Some(b)) => a.sort_order(b),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => match (self, other) {
                    (Self::String(a), Self::String(b)) => a.cmp(b),
                    _ => self.to_display_string().cmp(&other.to_display_string()),
                },
            },
        }
    }

    pub(crate) fn is_truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Bool(b) => *b,
            Self::Int(i) => *i != 0,
            Self::Float(f) => *f != 0.0,
            Self::String(s) => !s.is_empty(),
            Self::List(items) => !items.is_empty(),
            Self::Record(map) => !map.is_empty(),
            Self::Binary(b) => !b.is_empty(),
            Self::Closure(_) => true,
        }
    }

    pub fn is_record(&self) -> bool {
        matches!(self, Value::Record(_))
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Record(map) => map.get(key),
            _ => None,
        }
    }

    /// Convert from `serde_json::Value` (boundary adapter for the fork path).
    pub fn from_json(j: JsonValue) -> Value {
        match j {
            JsonValue::Null => Value::Null,
            JsonValue::Bool(b) => Value::Bool(b),
            JsonValue::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Value::Int(i)
                } else if let Some(f) = n.as_f64() {
                    Value::Float(f)
                } else {
                    Value::String(n.to_string())
                }
            }
            JsonValue::String(s) => Value::String(s),
            JsonValue::Array(arr) => Value::List(arr.into_iter().map(Value::from_json).collect()),
            JsonValue::Object(obj) => {
                let mut map = IndexMap::with_capacity(obj.len());
                for (k, v) in obj {
                    map.insert(k, Value::from_json(v));
                }
                Value::Record(map)
            }
        }
    }

    /// Lossy round-trip to JSON. Binary→base64-ish, Closure→Null.
    pub fn to_json(&self) -> JsonValue {
        match self {
            Value::Null => JsonValue::Null,
            Value::Bool(b) => JsonValue::Bool(*b),
            Value::Int(i) => JsonValue::Number((*i).into()),
            Value::Float(f) => Number::from_f64(*f)
                .map(JsonValue::Number)
                .unwrap_or(JsonValue::Null),
            Value::String(s) => JsonValue::String(s.clone()),
            Value::List(items) => JsonValue::Array(items.iter().map(|v| v.to_json()).collect()),
            Value::Record(map) => {
                let mut obj = serde_json::Map::with_capacity(map.len());
                for (k, v) in map {
                    obj.insert(k.clone(), v.to_json());
                }
                JsonValue::Object(obj)
            }
            Value::Binary(b) => JsonValue::String(format!("<binary {} bytes>", b.len())),
            Value::Closure(_) => JsonValue::Null,
        }
    }
}

/// The inline display form used in a cell, argument or standalone scalar.
struct ValueText<'a>(&'a Value);

impl fmt::Display for ValueText<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Value::Null => Ok(()),
            Value::Bool(value) => write!(f, "{value}"),
            Value::Int(value) => write!(f, "{value}"),
            Value::Float(value) if value.fract() == 0.0 && value.abs() < 1e16 => {
                write!(f, "{}", *value as i64)
            }
            Value::Float(value) => write!(f, "{value}"),
            Value::String(text) => f.write_str(text),
            Value::List(items) => {
                f.write_str("[")?;
                for (index, value) in items.iter().enumerate() {
                    if index != 0 {
                        f.write_str(", ")?;
                    }
                    value.display_text().fmt(f)?;
                }
                f.write_str("]")
            }
            Value::Record(fields) => {
                f.write_str("{")?;
                for (index, (key, value)) in fields.iter().enumerate() {
                    if index != 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{key}: {}", value.display_text())?;
                }
                f.write_str("}")
            }
            Value::Binary(bytes) => write!(f, "<{} bytes>", bytes.len()),
            Value::Closure(_) => f.write_str("<closure>"),
        }
    }
}

impl fmt::Display for Value {
    /// "Show" form for top-level pipeline output.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::List(items) if items.iter().all(|v| v.is_record()) && !items.is_empty() => {
                f.write_str(&render_table(items))
            }
            Value::Record(map) => {
                for (k, v) in map {
                    writeln!(f, "{}: {}", k, v.display_text())?;
                }
                Ok(())
            }
            Value::List(items) => {
                for item in items {
                    writeln!(f, "{}", item.display_text())?;
                }
                Ok(())
            }
            _ => self.display_text().fmt(f),
        }
    }
}

/// Render a list of Records as an aligned table.
/// Moved from `structured.rs::to_table` and rewritten for `Value`.
pub fn render_table(records: &[Value]) -> String {
    if records.is_empty() {
        return String::new();
    }

    let mut columns: Vec<String> = Vec::new();
    for rec in records {
        if let Value::Record(map) = rec {
            for key in map.keys() {
                if !columns.iter().any(|c| c == key) {
                    columns.push(key.clone());
                }
            }
        }
    }
    if columns.is_empty() {
        return String::new();
    }

    let mut rows: Vec<Vec<String>> = Vec::new();
    rows.push(columns.clone());
    for rec in records {
        let row: Vec<String> = columns
            .iter()
            .map(|col| {
                rec.get(col)
                    .map(|v| v.to_display_string())
                    .unwrap_or_default()
            })
            .collect();
        rows.push(row);
    }

    let mut widths: Vec<usize> = columns.iter().map(|c| c.width()).collect();
    for row in &rows[1..] {
        for (i, cell) in row.iter().enumerate() {
            if i < widths.len() {
                widths[i] = widths[i].max(cell.width());
            }
        }
    }

    let mut out = String::new();
    for (ri, row) in rows.iter().enumerate() {
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                out.push_str("  ");
            }
            let w = widths.get(i).copied().unwrap_or(0);
            out.push_str(cell);
            out.push_str(&" ".repeat(w.saturating_sub(cell.width())));
        }
        out.push('\n');
        if ri == 0 {
            for (i, w) in widths.iter().enumerate() {
                if i > 0 {
                    out.push_str("  ");
                }
                out.push_str(&"-".repeat(*w));
            }
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_round_trip_preserves_order() {
        let src = r#"{"b":1,"a":2,"c":3}"#;
        let j: JsonValue = serde_json::from_str(src).unwrap();
        let v = Value::from_json(j);
        if let Value::Record(map) = &v {
            let keys: Vec<&String> = map.keys().collect();
            assert_eq!(keys, vec!["b", "a", "c"]);
        } else {
            panic!("expected record");
        }
        let back = v.to_json();
        assert_eq!(serde_json::to_string(&back).unwrap(), src);
    }

    #[test]
    fn display_record_list_renders_table() {
        let r1 = {
            let mut m = IndexMap::new();
            m.insert("a".to_string(), Value::Int(1));
            m.insert("b".to_string(), Value::String("xx".to_string()));
            Value::Record(m)
        };
        let r2 = {
            let mut m = IndexMap::new();
            m.insert("a".to_string(), Value::Int(22));
            m.insert("b".to_string(), Value::String("y".to_string()));
            Value::Record(m)
        };
        let s = format!("{}", Value::List(vec![r1, r2]));
        assert!(s.contains("a "));
        assert!(s.contains("22"));
    }

    #[test]
    fn as_f64_coercions() {
        assert_eq!(Value::Int(5).as_f64(), Some(5.0));
        assert_eq!(Value::Float(2.5).as_f64(), Some(2.5));
        assert_eq!(Value::String("2.5".to_string()).as_f64(), Some(2.5));
        assert_eq!(Value::Bool(true).as_f64(), Some(1.0));
        assert_eq!(Value::Null.as_f64(), None);
    }

    #[test]
    fn mixed_sort_order_is_antisymmetric_and_transitive() {
        let values = [
            Value::Null,
            Value::Int(i64::MIN),
            Value::Int(i64::MIN + 1),
            Value::Int(9_007_199_254_740_993),
            Value::Int(i64::MAX),
            Value::Int(2),
            Value::Int(10),
            Value::Float(-1.5),
            Value::Float(-0.0),
            Value::Float(9_007_199_254_740_992.0),
            Value::Float(f64::NEG_INFINITY),
            Value::Float(f64::INFINITY),
            Value::Float(f64::NAN),
            Value::Bool(false),
            Value::Bool(true),
            Value::String("9007199254740993".to_owned()),
            Value::String("1x".to_owned()),
            Value::String("!".to_owned()),
            Value::String("NaN".to_owned()),
            Value::List(vec![Value::Int(1)]),
            Value::Record(IndexMap::new()),
        ];
        for a in &values {
            for b in &values {
                assert_eq!(a.compare_for_sort(b), b.compare_for_sort(a).reverse());
                for c in &values {
                    if a.compare_for_sort(b).is_le() && b.compare_for_sort(c).is_le() {
                        assert!(a.compare_for_sort(c).is_le(), "{a:?}, {b:?}, {c:?}");
                    }
                }
            }
        }
    }
}
