//! Numeric reducers shared by math and grouped summaries. First and last
//! retain one selected field per group. Exact median keeps all the samples.
use super::{NumericValue, PipelineData, ShellState, Value, ValueKey};
use crate::pipeline_data::{check_stream_completion, record_stream_failure};
use crate::value::NumberProjection;
use indexmap::IndexMap;
use std::collections::HashSet;

#[derive(Clone, Copy)]
enum Total {
    Integer(i128),
    Float(FloatTotal),
}

/// Neumaier compensated summation keeps small terms across cancellation.
/// A power-of-two scale lets a finite average survive an overflowing sum.
#[derive(Clone, Copy)]
struct FloatTotal {
    sum: f64,
    correction: f64,
    scale: f64,
}

impl FloatTotal {
    fn from_integer(value: i128) -> Self {
        let sum = value as f64;
        Self {
            sum,
            correction: (value - sum as i128) as f64,
            scale: 1.0,
        }
    }

    fn add(&mut self, value: f64) {
        let mut term = value / self.scale;
        let mut next = self.sum + term;
        if next.is_infinite() && self.sum.is_finite() && term.is_finite() {
            self.scale *= 2.0;
            self.sum *= 0.5;
            self.correction *= 0.5;
            term *= 0.5;
            next = self.sum + term;
        }
        if next.is_finite() {
            self.correction += if self.sum.abs() >= term.abs() {
                (self.sum - next) + term
            } else {
                (term - next) + self.sum
            };
        }
        self.sum = next;
    }

    fn result(self, divisor: u64) -> f64 {
        ((self.sum + self.correction) / divisor as f64) * self.scale
    }
}

impl Total {
    fn add(&mut self, value: NumericValue) {
        *self = match (*self, value) {
            // The product of even u64::MAX rows and an i64 fits in i128.
            (Self::Integer(sum), NumericValue::Int(n)) => Self::Integer(sum + i128::from(n)),
            (total, x) => {
                let mut sum = match total {
                    Self::Integer(n) => FloatTotal::from_integer(n),
                    Self::Float(f) => f,
                };
                let rounded = x.as_f64();
                sum.add(rounded);
                if let NumericValue::Int(n) = x {
                    let remainder = i128::from(n) - rounded as i128;
                    if remainder != 0 {
                        sum.add(remainder as f64);
                    }
                }
                Self::Float(sum)
            }
        };
    }

    fn mean(self, n: u64) -> NumericValue {
        match self {
            Self::Integer(sum) => {
                let divisor = i128::from(n);
                let (q, r) = (sum / divisor, sum % divisor);
                if r == 0 {
                    NumericValue::Int(q as i64)
                } else {
                    NumericValue::Float(fractional_mean(sum, n))
                }
            }
            Self::Float(sum) => NumericValue::Float(sum.result(n)),
        }
    }
}

/// Round the exact integer ratio once. Converting the quotient or sum
/// first can round down to a tie and lose the remainder above 2^53.
fn fractional_mean(sum: i128, count: u64) -> f64 {
    let mut numerator = sum.unsigned_abs();
    if numerator <= 1 << 53 && count <= 1 << 53 {
        return sum as f64 / count as f64;
    }
    let mut denominator = u128::from(count);
    // Scale to a 53-bit significand. Count fits in 64 bits and the result
    // is bounded by the i64 inputs, so both scaled values fit in u128.
    let mut shift = 52 + denominator.ilog2() as i32 - numerator.ilog2() as i32;
    if shift >= 0 {
        numerator <<= shift;
    } else {
        denominator <<= -shift;
    }
    if numerator < denominator << 52 {
        numerator <<= 1;
        shift += 1;
    }
    let significand = numerator / denominator;
    let twice_remainder = (numerator % denominator) * 2;
    let round_up =
        twice_remainder > denominator || (twice_remainder == denominator && significand & 1 == 1);
    let magnitude = (significand + u128::from(round_up)) as f64 * 2.0_f64.powi(-shift);
    if sum < 0 {
        -magnitude
    } else {
        magnitude
    }
}

/// Welford's recurrence in coordinates relative to the first sample. Subtract
/// integral inputs *before* projecting to f64: adjacent i64 counters above
/// 2^53 still have a measurable variance.
#[derive(Clone, Copy)]
struct Moments {
    origin: NumericValue,
    scale: f64,
    mean: f64,
    m2: f64,
}

impl Moments {
    fn add(&mut self, value: NumericValue, n: u64) {
        if n == 1 {
            self.origin = value;
        }
        let difference = match (value, self.origin) {
            (NumericValue::Int(a), NumericValue::Int(b)) => (i128::from(a) - i128::from(b)) as f64,
            (NumericValue::Int(a), NumericValue::Float(b)) => {
                (a as f64 - b) + (i128::from(a) - a as f64 as i128) as f64
            }
            (NumericValue::Float(a), NumericValue::Int(b)) => {
                (a - b as f64) - (i128::from(b) - b as f64 as i128) as f64
            }
            (a, b) => a.as_f64() - b.as_f64(),
        };
        if self.scale == 0.0 && difference == 0.0 {
            return;
        }
        // Squaring a very large or tiny difference can lose a representable
        // standard deviation. Keep ordinary inputs in their original units.
        // 1e140 leaves room to accumulate u64::MAX squared differences.
        let magnitude = difference.abs();
        let scale = if (1e-140..=1e140).contains(&magnitude) || magnitude.is_nan() {
            1.0
        } else {
            magnitude.min(f64::MAX)
        };
        if scale > self.scale {
            let ratio = self.scale / scale;
            self.mean *= ratio;
            self.m2 *= ratio * ratio;
            self.scale = scale;
        }
        let x = if difference.is_infinite() {
            value.as_f64() / self.scale - self.origin.as_f64() / self.scale
        } else {
            difference / self.scale
        };
        let delta = x - self.mean;
        self.mean += delta / n as f64;
        self.m2 += delta * (x - self.mean);
    }
}

#[derive(Clone)]
enum Fold {
    Count,
    Sum(Total),
    Average(Total),
    Median(Vec<NumericValue>),
    Product(Product),
    Extreme { minimum: bool, best: NumericValue },
    Spread { stddev: bool, moments: Moments },
}

impl Fold {
    fn new(op: &str) -> Option<Self> {
        Some(match op {
            "count" => Self::Count,
            "sum" => Self::Sum(Total::Integer(0)),
            "median" => Self::Median(Vec::new()),
            "product" => Self::Product(Product::new()),
            "avg" | "mean" => Self::Average(Total::Integer(0)),
            "min" | "max" => Self::Extreme {
                minimum: op == "min",
                best: NumericValue::Float(if op == "min" {
                    f64::INFINITY
                } else {
                    f64::NEG_INFINITY
                }),
            },
            "variance" | "var" | "stddev" | "std" => Self::Spread {
                stddev: matches!(op, "stddev" | "std"),
                moments: Moments {
                    origin: NumericValue::Int(0),
                    scale: 0.0,
                    mean: 0.0,
                    m2: 0.0,
                },
            },
            _ => return None,
        })
    }
}

#[derive(Clone)]
struct Accumulator {
    fold: Fold,
    n: u64,
}

impl Accumulator {
    fn new(fold: Fold) -> Self {
        Self { fold, n: 0 }
    }

    fn add(&mut self, value: NumericValue) {
        self.n += 1;
        match &mut self.fold {
            Fold::Count => {}
            Fold::Median(samples) => samples.push(value),
            Fold::Product(product) => product.add(value),
            Fold::Sum(total) | Fold::Average(total) => total.add(value),
            Fold::Extreme { minimum, best } => {
                // NaNs are absent for extrema, preserving math's infinity seed
                // for a column of only NaNs.
                if value.compare(*best).is_some_and(|order| {
                    if *minimum {
                        order.is_lt()
                    } else {
                        order.is_gt()
                    }
                }) {
                    *best = value;
                }
            }
            Fold::Spread { moments, .. } => moments.add(value, self.n),
        }
    }

    fn finish(self) -> Result<Value, &'static str> {
        if self.n == 0 && !matches!(self.fold, Fold::Count) {
            return Ok(Value::Null);
        }
        let number = match self.fold {
            Fold::Count => NumericValue::Int(
                i64::try_from(self.n)
                    .map_err(|_| "count: integer result is outside the i64 range")?,
            ),
            Fold::Sum(Total::Integer(sum)) => NumericValue::Int(
                i64::try_from(sum)
                    .map_err(|_| "math sum: integer result is outside the i64 range")?,
            ),
            Fold::Sum(Total::Float(sum)) => NumericValue::Float(sum.result(1)),
            Fold::Average(total) => total.mean(self.n),
            Fold::Median(samples) => median(samples),
            Fold::Product(product) => product.finish()?,
            Fold::Extreme { best, .. } => best,
            Fold::Spread { moments, stddev } => {
                let variance = moments.m2 / self.n as f64;
                NumericValue::Float(if stddev {
                    variance.sqrt() * moments.scale
                } else {
                    variance * moments.scale * moments.scale
                })
            }
        };
        Ok(numeric_math_result(number))
    }
}

fn median(mut samples: Vec<NumericValue>) -> NumericValue {
    // Select the upper median in linear time. The lower median is then
    // the largest element of the left partition. Sorting all rows is wasted.
    let n = samples.len();
    let (left, hi, _) = samples.select_nth_unstable_by(n / 2, |a, b| a.sort_order(*b));
    if n % 2 == 1 {
        return *hi;
    }
    let lo = *left.iter().max_by(|a, b| a.sort_order(**b)).unwrap();
    match (lo, *hi) {
        (NumericValue::Int(a), NumericValue::Int(b)) => {
            Total::Integer(i128::from(a) + i128::from(b)).mean(2)
        }
        (NumericValue::Float(a), NumericValue::Float(b)) => NumericValue::Float(a.midpoint(b)),
        (NumericValue::Int(n), NumericValue::Float(f))
        | (NumericValue::Float(f), NumericValue::Int(n)) => {
            // Preserve low integer bits when the two middle values cancel.
            let mut total = FloatTotal::from_integer(i128::from(n));
            total.add(f);
            NumericValue::Float(total.result(2))
        }
    }
}

fn elementwise(op: &str) -> Option<fn(f64) -> f64> {
    Some(match op {
        "abs" => f64::abs,
        "ceil" => f64::ceil,
        "floor" => f64::floor,
        "round" => f64::round,
        "sqrt" => f64::sqrt,
        "log" => f64::ln,
        "log2" => f64::log2,
        "log10" => f64::log10,
        _ => return None,
    })
}

pub(crate) fn math_reduces(args: &[String]) -> bool {
    args.first()
        .is_some_and(|op| op != "count" && Fold::new(op).is_some())
}

/// Only publish a reduction after the entire document has parsed and
/// the next command has validated its arguments. Preserve the originating
/// stage for parse errors, empty numeric input and arithmetic overflow.
pub(crate) struct JsonReduction(Reduction);

enum Reduction {
    Numeric(Accumulator, Option<String>),
    Groups(Box<GroupedSummary>),
    Slice {
        rows: Vec<Value>,
        limit: usize,
        tail: bool,
    },
}

/// A streaming reader owns this plan and emits exactly one scalar per
/// successfully decoded row. Null preserves cardinality for count and
/// lets math skip missing fields with its usual numeric conversion.
pub(crate) enum StreamProjection {
    Count,
    Scalar,
    Field(String),
}

impl StreamProjection {
    fn visitor(&self) -> NumberProjection<'_> {
        match self {
            Self::Count => NumberProjection::Skip,
            Self::Scalar => NumberProjection::Scalar,
            Self::Field(field) => NumberProjection::Field(field),
        }
    }

    fn value(number: Option<NumericValue>) -> Value {
        match number {
            Some(NumericValue::Int(n)) => Value::Int(n),
            Some(NumericValue::Float(n)) => Value::Float(n),
            None => Value::Null,
        }
    }

    pub(super) fn decode_prefix(&self, bytes: &[u8]) -> Option<(Value, usize)> {
        use serde::Deserializer;
        let projection = self.visitor();
        if let Some((number, used)) = projection.plain_object(bytes) {
            return Some((Self::value(number), used));
        }
        let mut parser = serde_json::Deserializer::from_slice(bytes);
        let number = parser.deserialize_any(projection).ok()?;
        // The stream iterator starts at the deserializer's current offset.
        // The array reader still needs to verify the following delimiter.
        let offset = parser.into_iter::<()>().byte_offset();
        Some((Self::value(number), offset))
    }

    pub(super) fn decode_line(&self, line: &str) -> serde_json::Result<Value> {
        use serde::Deserializer;
        let projection = self.visitor();
        if let Some((number, used)) = projection.plain_object(line.as_bytes()) {
            if used == line.len() {
                return Ok(Self::value(number));
            }
        }
        let mut parser = serde_json::Deserializer::from_str(line);
        let number = parser.deserialize_any(projection)?;
        parser.end()?;
        Ok(Self::value(number))
    }

    pub(super) fn project(&self, value: &Value) -> Value {
        Self::value(match self {
            Self::Count => None,
            Self::Scalar => value.as_number(),
            Self::Field(field) => numeric_sample(value, Some(field)),
        })
    }
}

impl super::FieldComparison {
    /// A document must be validated before any output. When the projected
    /// cells feed a reducer, retain its state instead of a second table.
    pub(crate) fn document(
        &self,
        bytes: &[u8],
        consumer: Option<JsonReduction>,
    ) -> Option<(PipelineData, Option<JsonReduction>)> {
        let column = crate::value::JsonColumn(&self.field);
        if let Some(JsonReduction(Reduction::Numeric(initial, field))) = consumer {
            let result = column.fold(
                bytes,
                || initial.clone(),
                |acc, cell| {
                    if !self.matches_cell(&cell) {
                        return;
                    }
                    if matches!(acc.fold, Fold::Count) {
                        acc.n += 1;
                    } else if let Some(number) = numeric_sample(&cell, field.as_deref()) {
                        acc.add(number);
                    }
                },
            )?;
            let reduced = JsonReduction(Reduction::Numeric(result, field));
            return Some((PipelineData::Empty, Some(reduced)));
        }
        let rows = column.fold(bytes, Vec::new, |rows, cell| {
            if self.matches_cell(&cell) {
                rows.push(cell);
            }
        })?;
        Some((PipelineData::Values(rows), None))
    }
}

impl JsonReduction {
    pub(crate) fn stream_projection(&self) -> Option<StreamProjection> {
        match &self.0 {
            Reduction::Numeric(acc, _) if matches!(acc.fold, Fold::Count) => {
                Some(StreamProjection::Count)
            }
            Reduction::Numeric(_, Some(field)) => Some(StreamProjection::Field(field.clone())),
            Reduction::Numeric(_, None) => Some(StreamProjection::Scalar),
            _ => None,
        }
    }

    pub(crate) fn new(name: &str, args: &[String]) -> Option<Self> {
        let reduction = match (name, args) {
            ("count" | "length", []) => Reduction::Numeric(Accumulator::new(Fold::Count), None),
            ("math", [op] | [op, _]) if op != "count" => {
                Reduction::Numeric(Accumulator::new(Fold::new(op)?), args.get(1).cloned())
            }
            ("summarize", _) => {
                let plan = Summary::parse(args).ok()?;
                if plan.runs {
                    // Run summaries are lazy. A downstream prefix may skip
                    // arithmetic errors in unrequested runs.
                    return None;
                }
                Reduction::Groups(Box::new(GroupedSummary::new(plan)))
            }
            ("take" | "first" | "last", _) => Reduction::Slice {
                rows: Vec::new(),
                limit: super::row_count(args)?,
                tail: name == "last",
            },
            _ => return None,
        };
        Some(Self(reduction))
    }

    pub(crate) fn decode(mut self, bytes: &[u8]) -> Option<Self> {
        let valid = match &mut self.0 {
            Reduction::Numeric(acc, _) if matches!(acc.fold, Fold::Count) => {
                acc.n += crate::value::json_count(bytes)? as u64;
                true
            }
            Reduction::Numeric(acc, field) => {
                let projection = field
                    .as_deref()
                    .map_or(NumberProjection::Scalar, NumberProjection::Field);
                // A late miss restarts from byte zero, including for median.
                let initial = acc.clone();
                let add = |acc: &mut Accumulator, sample| {
                    if let Some(value) = sample {
                        acc.add(value);
                    }
                };
                if projection.plain_array(bytes, |sample| add(acc, sample)) {
                    true
                } else {
                    *acc = initial;
                    projection.visit(bytes, |sample| add(acc, sample))
                }
            }
            Reduction::Groups(groups) => groups.decode(bytes),
            Reduction::Slice { rows, limit, tail } => {
                // Counting before decoding helps small tails. For large
                // requests or short documents the extra scan can cost
                // more than just keeping the requested rows in one pass.
                if *tail
                    && *limit != 0
                    && (*limit > 4096 || limit.saturating_mul(64) >= bytes.len())
                {
                    let mut recent = std::collections::VecDeque::new();
                    let valid = crate::value::visit_json_array(bytes, |row| {
                        super::push_last(&mut recent, *limit, row)
                    });
                    *rows = recent.into();
                    valid
                } else {
                    crate::value::json_slice(bytes, *limit, *tail, rows)
                }
            }
        };
        valid.then_some(self)
    }

    pub(crate) fn finish(
        self,
        input: PipelineData,
        state: &mut ShellState,
    ) -> Result<PipelineData, i32> {
        match self.0 {
            Reduction::Numeric(mut acc, _) => {
                // A document is already reduced. Streaming sources are
                // consumed here, after normal consumer argument validation.
                if let PipelineData::Stream(rows) = input {
                    if matches!(acc.fold, Fold::Count) {
                        acc.n = rows.count() as u64;
                    } else {
                        for row in rows {
                            if let Some(number) = row.as_number() {
                                acc.add(number);
                            }
                        }
                    }
                    check_stream_completion()?;
                }
                if acc.n == 0 && !matches!(acc.fold, Fold::Count) {
                    return no_numbers();
                }
                math_result(acc.finish(), state)
            }
            Reduction::Groups(groups) => groups.finish(state),
            Reduction::Slice { rows, .. } => Ok(PipelineData::Values(rows)),
        }
    }
}

fn numeric_sample(row: &Value, field: Option<&str>) -> Option<NumericValue> {
    match field {
        Some(field) => row.get(field)?.as_number(),
        None => row.as_number(),
    }
}

fn no_numbers() -> Result<PipelineData, i32> {
    eprintln!("math: no numeric values");
    Err(1)
}

pub(super) fn vb_math(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let Some(op) = args.first().map(String::as_str) else {
        eprintln!("Usage: math <op> [field]  (aggregations: sum|avg|min|max|stddev|variance|median|product;  per-element: abs|ceil|floor|round|sqrt|log|log2|log10)");
        return Err(1);
    };
    if let Some(apply) = elementwise(op) {
        let abs = op == "abs";
        let integral = abs || matches!(op, "ceil" | "floor" | "round");
        return input.map_values(move |v| {
            let Some(number) = v.as_number() else {
                return v;
            };
            if integral {
                if let NumericValue::Int(n) = number {
                    if !abs {
                        return Value::Int(n);
                    }
                    if let Some(n) = n.checked_abs() {
                        return Value::Int(n);
                    }
                }
            }
            numeric_math_result(NumericValue::Float(apply(number.as_f64())))
        });
    }
    let Some(fold) = Fold::new(op).filter(|f| !matches!(f, Fold::Count)) else {
        eprintln!("math: unknown op '{op}'");
        return Err(1);
    };
    let field = args.get(1).map(String::as_str);
    let mut accumulator = Accumulator::new(fold);
    for row in input.into_value_iter()? {
        if let Some(value) = numeric_sample(&row, field) {
            accumulator.add(value);
        }
    }
    check_stream_completion()?;
    if accumulator.n == 0 {
        return no_numbers();
    }
    math_result(accumulator.finish(), state)
}

fn math_result(
    answer: Result<Value, &'static str>,
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let result = answer.map_err(|message| {
        eprintln!("{message}");
        state.set_error(message.to_owned(), 1);
        1
    })?;
    Ok(PipelineData::Values(vec![result]))
}

/// Keep row order distinct from numeric ordering. For first, Some(Null)
/// means the first row lacked the field and must not be skipped.
#[derive(Clone)]
enum Measure {
    Numeric(Accumulator),
    First(Option<Value>),
    Last(Value),
}

impl Measure {
    fn new(op: &str) -> Option<Self> {
        Some(match op {
            "first" => Self::First(None),
            "last" => Self::Last(Value::Null),
            _ => Self::Numeric(Accumulator::new(Fold::new(op)?)),
        })
    }

    fn add(&mut self, selected: &Value) {
        match self {
            Self::First(slot) => {
                slot.get_or_insert_with(|| selected.clone());
            }
            Self::Last(slot) => slot.clone_from(selected),
            Self::Numeric(accumulator) => {
                if matches!(accumulator.fold, Fold::Count) {
                    accumulator.n += 1;
                } else if let Some(number) = selected.as_number() {
                    accumulator.add(number);
                }
            }
        }
    }

    fn finish(self) -> Result<Value, &'static str> {
        match self {
            Self::First(value) => Ok(value.unwrap_or(Value::Null)),
            Self::Last(value) => Ok(value),
            Self::Numeric(accumulator) => accumulator.finish(),
        }
    }
}

struct Metric {
    field: Option<String>,
    output: String,
    initial: Measure,
}

struct Summary {
    by: Vec<String>,
    metrics: Vec<Metric>,
    runs: bool,
}

impl Summary {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut runs = false;
        let mut by = Vec::new();
        let mut metrics = Vec::new();
        let mut args = args.iter().map(String::as_str);
        while let Some(op) = args.next() {
            if op == "--runs" {
                if runs {
                    return Err("duplicate --runs".into());
                }
                runs = true;
                continue;
            }
            if op == "--by" {
                let key = args
                    .next()
                    .filter(|name| *name != "--by" && !name.is_empty())
                    .ok_or("--by requires a field")?;
                by.push(key.to_owned());
                continue;
            }
            let initial = Measure::new(op).ok_or_else(|| format!("unknown aggregate '{op}'"))?;
            let (field, output) = if op == "count" {
                (None, "count".to_owned())
            } else {
                let field = args
                    .next()
                    .filter(|name| *name != "--by" && !name.is_empty())
                    .ok_or_else(|| format!("{op} requires a field"))?;
                (Some(field.to_owned()), format!("{op}_{field}"))
            };
            metrics.push(Metric {
                field,
                output,
                initial,
            });
        }
        if runs && by.is_empty() {
            return Err("--runs requires --by FIELD".into());
        }
        if metrics.is_empty() {
            metrics.push(Metric {
                field: None,
                output: "count".into(),
                initial: Measure::Numeric(Accumulator::new(Fold::Count)),
            });
        }
        let mut names = HashSet::new();
        for name in by.iter().chain(metrics.iter().map(|m| &m.output)) {
            if !names.insert(name) {
                return Err(format!("duplicate output column '{name}'"));
            }
        }
        Ok(Self { by, metrics, runs })
    }

    fn keys<'a>(&'a self, row: &'a Value) -> impl Iterator<Item = &'a Value> + Clone {
        self.by
            .iter()
            .map(|field| row.get(field).unwrap_or(&Value::Null))
    }

    fn group<'a>(&self, keys: impl Iterator<Item = &'a Value>) -> Group {
        Group {
            keys: keys.cloned().collect(),
            values: self.metrics.iter().map(|m| m.initial.clone()).collect(),
        }
    }

    fn add(&self, group: &mut Group, row: &Value) {
        for (metric, accumulator) in self.metrics.iter().zip(&mut group.values) {
            let value = metric.field.as_deref().and_then(|field| row.get(field));
            accumulator.add(value.unwrap_or(&Value::Null));
        }
    }

    fn lookup<'a, 'k>(
        &self,
        groups: &'a mut IndexMap<Vec<ValueKey>, Group>,
        scratch: &mut Vec<ValueKey>,
        keys: impl Iterator<Item = &'k Value> + Clone,
    ) -> &'a mut Group {
        if self.by.is_empty() {
            return &mut groups[0];
        }
        // Reuse string storage as well as the vector for repeated keys.
        for (i, value) in keys.clone().enumerate() {
            match (scratch.get_mut(i), value) {
                (Some(ValueKey::String(slot)), Value::String(text)) => slot.clone_from(text),
                (Some(slot), _) => *slot = ValueKey::from(value),
                (None, _) => scratch.push(ValueKey::from(value)),
            }
        }
        if let Some(index) = groups.get_index_of(scratch.as_slice()) {
            return &mut groups[index];
        }
        groups
            .entry(std::mem::take(scratch))
            .or_insert_with(|| self.group(keys))
    }

    fn finish(&self, group: Group) -> Result<Value, String> {
        let mut record = IndexMap::with_capacity(self.by.len() + self.metrics.len());
        for (field, key) in self.by.iter().zip(group.keys) {
            record.insert(field.clone(), key);
        }
        for (metric, accumulator) in self.metrics.iter().zip(group.values) {
            let value = accumulator
                .finish()
                .map_err(|detail| format!("summarize: {}: {detail}", metric.output))?;
            record.insert(metric.output.clone(), value);
        }
        Ok(Value::Record(record))
    }

    /// Reduce the first row of the next run before publishing the previous
    /// one. Only the key and accumulators survive between requests.
    fn adjacent_runs(self, input: PipelineData) -> Result<PipelineData, i32> {
        let mut rows = input.into_prefix_iter()?.fuse();
        let mut current = None;
        let mut keys = Vec::with_capacity(self.by.len());
        let mut next = Vec::with_capacity(self.by.len());
        let output = std::iter::from_fn(move || {
            let finished = loop {
                let Some(row) = rows.next() else {
                    break current.take()?;
                };
                next.extend(self.keys(&row).map(ValueKey::from));
                let previous = if next != keys {
                    std::mem::swap(&mut next, &mut keys);
                    current.take()
                } else {
                    None
                };
                next.clear();
                self.add(
                    current.get_or_insert_with(|| self.group(self.keys(&row))),
                    &row,
                );
                if let Some(group) = previous {
                    break group;
                }
            };
            // A failed source did not establish the end of this run.
            check_stream_completion().ok()?;
            self.finish(finished).map_err(record_stream_failure).ok()
        });
        Ok(PipelineData::Stream(Box::new(output.fuse())))
    }
}

/// Recognize the flag only in operation position. A column can be named
/// `--runs` and a normal grouped summary must still drain the entire input.
pub(crate) fn summary_streams(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--runs") && Summary::parse(args).is_ok_and(|plan| plan.runs)
}

/// Inspect the argument grammar for Tab completion without evaluating rows.
pub(crate) fn summary_expects_field(args: &[String]) -> Option<bool> {
    let mut args = args.iter();
    while let Some(op) = args.next() {
        if op == "--runs" || op == "count" {
            continue;
        }
        if op != "--by" {
            Measure::new(op)?;
        }
        if args.next().is_none() {
            return Some(true);
        }
    }
    Some(false)
}

/// Keep the names that completion offers in sync with actual summary output.
pub(crate) fn summary_fields(
    args: &[String],
    input: &IndexMap<String, String>,
) -> Option<IndexMap<String, String>> {
    let plan = Summary::parse(args).ok()?;
    let mut fields = IndexMap::new();
    for key in plan.by {
        let kind = input.get(&key).map_or("column", String::as_str);
        fields.insert(key, kind.into());
    }
    for metric in plan.metrics {
        let field_type = metric
            .field
            .as_ref()
            .and_then(|name| input.get(name))
            .map(String::as_str);
        let kind = match metric.initial {
            Measure::First(_) | Measure::Last(_) => field_type.unwrap_or("column"),
            Measure::Numeric(acc) => match acc.fold {
                Fold::Count => "int",
                Fold::Average(_) | Fold::Spread { .. } => "float",
                Fold::Median(_) | Fold::Product(_) => "number",
                _ => field_type.unwrap_or("number"),
            },
        };
        fields.insert(metric.output, kind.to_owned());
    }
    Some(fields)
}

struct Group {
    keys: Vec<Value>,
    values: Vec<Measure>,
}

pub(super) fn vb_summarize(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let plan = Summary::parse(args).map_err(|detail| {
        let msg = format!("summarize: {detail}");
        eprintln!("{msg}");
        state.set_error(msg, 2);
        2
    })?;
    if plan.runs {
        return plan.adjacent_runs(input);
    }
    let mut groups = GroupedSummary::new(plan);
    for row in input.into_value_iter()? {
        groups.add(&row);
    }
    check_stream_completion()?;
    groups.finish(state)
}

/// The stream and document paths use the same key identity, group order
/// and finalization. Reuse the scratch key allocation on a hit.
struct GroupedSummary {
    plan: Summary,
    groups: IndexMap<Vec<ValueKey>, Group>,
    keys: Vec<ValueKey>,
}

impl GroupedSummary {
    fn new(plan: Summary) -> Self {
        let mut groups = IndexMap::new();
        if plan.by.is_empty() {
            // A global summary has a row even if its input is empty.
            groups.insert(Vec::new(), plan.group(std::iter::empty()));
        }
        let keys = Vec::with_capacity(plan.by.len());
        Self { plan, groups, keys }
    }

    fn add(&mut self, row: &Value) {
        let group = self
            .plan
            .lookup(&mut self.groups, &mut self.keys, self.plan.keys(row));
        self.plan.add(group, row);
    }

    fn decode(&mut self, bytes: &[u8]) -> bool {
        // The grouping columns come first. All measures sharing a field
        // use one slot, keeping its original type for keys, first and last.
        let mut fields = IndexMap::new();
        for key in &self.plan.by {
            fields.insert(key.clone(), false);
        }
        let mut slots = Vec::with_capacity(self.plan.metrics.len());
        for metric in &self.plan.metrics {
            let slot = metric.field.as_ref().map(|field| {
                let entry = fields.entry(field.clone());
                let index = entry.index();
                *entry.or_insert(true) &= matches!(metric.initial, Measure::Numeric(_));
                index
            });
            slots.push(slot);
        }
        let plan = &self.plan;
        crate::value::visit_json_fields(bytes, &fields, |row| {
            let keys = row[..plan.by.len()].iter();
            let group = plan.lookup(&mut self.groups, &mut self.keys, keys);
            for (acc, slot) in group.values.iter_mut().zip(&slots) {
                acc.add(slot.map_or(&Value::Null, |i| &row[i]));
            }
        })
    }

    fn finish(self, state: &mut ShellState) -> Result<PipelineData, i32> {
        let mut result = Vec::with_capacity(self.groups.len());
        for group in self.groups.into_values() {
            result.push(self.plan.finish(group).map_err(|msg| {
                eprintln!("{msg}");
                state.set_error(msg, 1);
                1
            })?);
        }
        Ok(PipelineData::Values(result))
    }
}

/// An integer product stays exact unless a float occurs. Keep a rounded
/// prefix in parallel in case a later float follows an i128 overflow. A
/// subsequent integer zero always recovers the exact product.
#[derive(Clone)]
enum Product {
    Integer { exact: Option<i128>, rounded: f64 },
    Float(f64),
}

impl Product {
    fn new() -> Self {
        Self::Integer {
            exact: Some(1),
            rounded: 1.0,
        }
    }

    fn add(&mut self, value: NumericValue) {
        match self {
            Self::Float(product) => *product *= value.as_f64(),
            Self::Integer { exact, rounded } => match value {
                NumericValue::Int(n) => {
                    *rounded *= n as f64;
                    *exact = if n == 0 {
                        Some(0)
                    } else {
                        exact.and_then(|prefix| prefix.checked_mul(i128::from(n)))
                    };
                }
                NumericValue::Float(n) => {
                    *self = Self::Float(exact.map_or(*rounded, |prefix| prefix as f64) * n);
                }
            },
        }
    }

    fn finish(self) -> Result<NumericValue, &'static str> {
        match self {
            Self::Float(value) => Ok(NumericValue::Float(value)),
            Self::Integer { exact, .. } => exact
                .and_then(|n| i64::try_from(n).ok())
                .map(NumericValue::Int)
                .ok_or("math product: integer result is outside the i64 range"),
        }
    }
}

fn numeric_math_result(value: NumericValue) -> Value {
    match value {
        NumericValue::Int(number) => Value::Int(number),
        NumericValue::Float(number)
            if number.fract() == 0.0 && number.is_finite() && number.abs() < 1e16 =>
        {
            Value::Int(number as i64)
        }
        NumericValue::Float(number) => Value::Float(number),
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;

    #[test]
    fn late_fallback_never_repeats_a_numeric_prefix() {
        for input in [
            r#"[{"n":4},{"n":8},{"n":12}]"#,
            r#"[{"n":4},{"n":8},{"n":12.0}]"#,
            r#"[{"n":4},{"n":8},{"n":9,"\u006e":12}]"#,
            r#"[{"n":4},{"n":8},{"n":12,"x":"λ"}]"#,
            r#"[{"n":4},{"n":8}, {"n":12}]"#,
        ] {
            for (op, expected) in [("count", 3), ("sum", 24), ("median", 8), ("product", 384)] {
                let plan = if op == "count" {
                    JsonReduction::new(op, &[])
                } else {
                    JsonReduction::new("math", &[op.to_owned(), "n".to_owned()])
                };
                let Reduction::Numeric(acc, _) = plan.unwrap().decode(input.as_bytes()).unwrap().0
                else {
                    unreachable!()
                };
                assert_eq!(acc.n, 3, "{input} {op}");
                assert_eq!(acc.finish().unwrap(), Value::Int(expected), "{input} {op}");
            }
        }
    }

    #[test]
    fn line_projection_requires_the_whole_record() {
        let plan = StreamProjection::Field("n".to_owned());
        for input in [r#"{"n":4}{}"#, r#"{"n":4},"#, r#"{"n":4,"x":1e999}"#] {
            let expected = serde_json::from_str::<serde_json::Value>(input).unwrap_err();
            let actual = plan.decode_line(input).unwrap_err();
            assert_eq!(actual.to_string(), expected.to_string(), "{input}");
        }
    }
}
