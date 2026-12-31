//! Numeric reducers shared by math and grouped summaries. First and last
//! retain one selected field per group. Exact order statistics share samples.
mod columns;
mod ranks;
mod slice;
mod total;
pub(super) use columns::ColumnProjection;
pub(crate) use columns::{ColumnData, GetColumn};
use ranks::{OrderStatistic, SamplePlan};
pub(crate) use slice::SliceReduction;
use total::Total;

use super::{NumericValue, PipelineData, RecordField, ShellState, Value, ValueKey};
use crate::pipeline_data::{check_stream_completion, record_stream_failure};
use crate::value::NumberProjection;
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};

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
    Order(OrderStatistic, Vec<NumericValue>),
    Product(Product),
    Extreme { minimum: bool, best: NumericValue },
    Spread { stddev: bool, moments: Moments },
}

impl Fold {
    fn new(op: &str) -> Option<Self> {
        Some(match op {
            "count" => Self::Count,
            "sum" => Self::Sum(Total::Integer(0)),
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
            _ => Self::Order(OrderStatistic::parse(op)?, Vec::new()),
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
            Fold::Order(_, samples) => samples.push(value),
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

    fn finish(&mut self) -> Result<Value, &'static str> {
        if self.n == 0 && !matches!(self.fold, Fold::Count) {
            return Ok(Value::Null);
        }
        let number = match &mut self.fold {
            Fold::Count => return count_result(self.n),
            Fold::Sum(Total::Integer(sum)) => NumericValue::Int(
                i64::try_from(*sum)
                    .map_err(|_| "math sum: integer result is outside the i64 range")?,
            ),
            Fold::Sum(sum) => NumericValue::Float(sum.result(1)),
            Fold::Average(total) => total.mean(self.n),
            Fold::Order(statistic, samples) => statistic.select(samples),
            Fold::Product(product) => product.finish()?,
            Fold::Extreme { best, .. } => *best,
            Fold::Spread { moments, stddev } => {
                let variance = moments.m2 / self.n as f64;
                NumericValue::Float(if *stddev {
                    variance.sqrt() * moments.scale
                } else {
                    variance * moments.scale * moments.scale
                })
            }
        };
        Ok(numeric_math_result(number))
    }
}

fn median(samples: &mut [NumericValue]) -> NumericValue {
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
            let mut total = Total::Integer(i128::from(n));
            total.add(NumericValue::Float(f));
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
    Numeric(NumericReduction),
    Groups(Box<GroupedSummary>),
    Histogram(String, Box<super::Histogram>),
    Slice {
        rows: Vec<Value>,
        limit: usize,
        tail: bool,
        project: Option<fn(Value) -> Vec<Value>>,
    },
}

/// A global summary with one numeric accumulator can read a single
/// column like math. A whole family of ranks on one field qualifies.
/// Keep the output plan for column order, nulls and overflow diagnostics.
struct NumericReduction {
    acc: Accumulator,
    field: Option<String>,
    summary: Option<Box<Summary>>,
}

impl NumericReduction {
    fn new(fold: Fold, field: Option<String>) -> Self {
        Self {
            acc: Accumulator::new(fold),
            field,
            summary: None,
        }
    }

    fn project(&mut self) -> StreamProjection {
        if matches!(self.acc.fold, Fold::Count) {
            StreamProjection::Count
        } else {
            self.field
                .take()
                .map_or(StreamProjection::Scalar, StreamProjection::Field)
        }
    }

    fn finish(mut self, state: &mut ShellState) -> Result<PipelineData, i32> {
        if let Some(plan) = self.summary {
            let group = Group {
                keys: Vec::new(),
                values: vec![Measure::Numeric(self.acc)],
            };
            return Ok(PipelineData::Values(vec![plan.finish_group(group, state)?]));
        }
        math_result(&mut self.acc, Some(state))
    }
}

impl Reduction {
    fn summary(plan: Summary) -> Self {
        if let (
            [],
            [Metric {
                field,
                initial: Measure::Numeric(acc),
            }],
        ) = (plan.by.as_slice(), plan.metrics.as_slice())
        {
            Self::Numeric(NumericReduction {
                acc: acc.clone(),
                field: field.as_ref().map(|field| field.name.clone()),
                summary: Some(Box::new(plan)),
            })
        } else {
            Self::Groups(Box::new(GroupedSummary::new(plan)))
        }
    }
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
    pub(super) fn visitor(&self) -> NumberProjection<'_> {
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

    #[inline]
    pub(super) fn compact_prefix(&self, bytes: &[u8]) -> Option<(Value, usize)> {
        let (number, used) = self.visitor().plain_object(bytes)?;
        Some((Self::value(number), used))
    }

    pub(super) fn decode<'de, D: serde::Deserializer<'de>>(
        &self,
        parser: D,
    ) -> Result<Value, D::Error> {
        parser.deserialize_any(self.visitor()).map(Self::value)
    }

    pub(super) fn project(&self, value: &Value) -> Value {
        Self::value(match self {
            Self::Count => None,
            Self::Scalar => value.as_number(),
            Self::Field(field) => numeric_sample(value, Some(field)),
        })
    }
}

impl JsonReduction {
    pub(super) fn is_numeric(&self) -> bool {
        matches!(self.0, Reduction::Numeric(_))
    }

    /// A named fold still needs its own lookup inside each projected cell.
    pub(crate) fn reads_cells(&self) -> bool {
        matches!(
            &self.0,
            Reduction::Numeric(NumericReduction { field: None, .. })
        )
    }

    pub(crate) fn stream_projection(
        &mut self,
        filter: Option<super::FieldComparison>,
    ) -> Option<super::RowProjection> {
        if filter.is_some() || matches!(self.0, Reduction::Groups(_) | Reduction::Histogram(..)) {
            return Some(super::RowProjection::Columns(Box::new(
                self.columns(filter)?,
            )));
        }
        let Reduction::Numeric(numeric) = &mut self.0 else {
            return None;
        };
        Some(super::RowProjection::Reduce(numeric.project()))
    }

    pub(crate) fn new(name: &str, args: &[String]) -> Option<Self> {
        let reduction = match (name, args) {
            ("count" | "length", []) => {
                Reduction::Numeric(NumericReduction::new(Fold::Count, None))
            }
            ("math", [op] | [op, _]) if op != "count" => {
                Reduction::Numeric(NumericReduction::new(Fold::new(op)?, args.get(1).cloned()))
            }
            ("histogram", [field]) => Reduction::Histogram(field.clone(), Box::default()),
            ("summarize", _) => {
                let plan = Summary::parse(args).ok()?;
                if plan.runs {
                    // Run summaries are lazy. A downstream prefix may skip
                    // arithmetic errors in unrequested runs.
                    return None;
                }
                Reduction::summary(plan)
            }
            ("take" | "first" | "last", _) => Reduction::Slice {
                rows: Vec::new(),
                limit: super::row_count(args)?,
                tail: name == "last",
                project: None,
            },
            ("columns" | "values", []) => Reduction::Slice {
                rows: Vec::new(),
                limit: 1,
                tail: false,
                project: Some(if name == "columns" {
                    super::row_columns
                } else {
                    super::row_values
                }),
            },
            _ => return None,
        };
        Some(Self(reduction))
    }

    pub(crate) fn decode(
        mut self,
        bytes: &mut [u8],
        filter: Option<super::FieldComparison>,
    ) -> Option<Self> {
        if let (
            Some(test),
            Reduction::Slice {
                rows, limit, tail, ..
            },
        ) = (&filter, &mut self.0)
        {
            *rows = crate::value::JsonColumn(&test.field).filtered_slice(
                bytes,
                *limit,
                *tail,
                |cell| test.matches_cell(cell),
            )?;
            return Some(self);
        }
        if filter.is_some() || matches!(self.0, Reduction::Groups(_) | Reduction::Histogram(..)) {
            return self.decode_columns(bytes, filter);
        }
        let valid = match &mut self.0 {
            Reduction::Numeric(NumericReduction { acc, .. }) if matches!(acc.fold, Fold::Count) => {
                acc.n += crate::value::json_count(bytes)? as u64;
                true
            }
            Reduction::Numeric(NumericReduction { acc, field, .. }) => {
                let projection = field
                    .as_deref()
                    .map_or(NumberProjection::Scalar, NumberProjection::Field);
                projection.project_array(bytes, |sample| {
                    if let Some(value) = sample {
                        acc.add(value);
                    }
                })
            }
            Reduction::Groups(_) | Reduction::Histogram(..) => {
                unreachable!("handled by the column decoder")
            }
            Reduction::Slice {
                rows, limit, tail, ..
            } => {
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

    /// A projected cell may still be text (for example after `get -i`).
    /// Count the cell itself without attempting numeric conversion.
    pub(super) fn push_projected(&mut self, row: &Value) {
        let Reduction::Numeric(NumericReduction { acc, .. }) = &mut self.0 else {
            unreachable!("numeric stream projection")
        };
        if matches!(acc.fold, Fold::Count) {
            acc.n += 1;
        } else if let Some(number) = row.as_number() {
            acc.add(number);
        }
    }

    /// A count can reuse the number of validated records in a batch.
    pub(super) fn count_total(&mut self) -> Option<&mut u64> {
        match &mut self.0 {
            Reduction::Numeric(plan) if matches!(plan.acc.fold, Fold::Count) => {
                Some(&mut plan.acc.n)
            }
            _ => None,
        }
    }

    /// A validated integer prefix can update the total and sample count
    /// once. After the first float all additions must use the mixed total.
    pub(super) fn integer_total(&mut self) -> Option<(&mut i128, &mut u64)> {
        let Reduction::Numeric(NumericReduction { acc, .. }) = &mut self.0 else {
            return None;
        };
        match &mut acc.fold {
            Fold::Sum(Total::Integer(sum)) | Fold::Average(Total::Integer(sum)) => {
                Some((sum, &mut acc.n))
            }
            _ => None,
        }
    }

    /// Resolve the numeric accumulator once per buffer. Count includes
    /// nulls and missing fields, whereas other operations ignore them.
    #[inline]
    pub(super) fn number_sink(&mut self) -> impl FnMut(Option<NumericValue>) + '_ {
        let Reduction::Numeric(NumericReduction { acc, .. }) = &mut self.0 else {
            unreachable!("numeric stream projection")
        };
        move |sample| match (&mut acc.fold, sample) {
            // Keep an all-integer column in the reader loop. As soon as
            // Total receives a float, even subsequent integers must use
            // its exact mixed-precision representation.
            (
                Fold::Sum(Total::Integer(sum)) | Fold::Average(Total::Integer(sum)),
                Some(NumericValue::Int(n)),
            ) => {
                *sum += i128::from(n);
                acc.n += 1;
            }
            (Fold::Count, _) => acc.n += 1,
            (_, Some(number)) => acc.add(number),
            (_, None) => {}
        }
    }

    /// Consume the source after validating the consumer arguments. Only a
    /// read failure belongs to the source. Arithmetic errors surface in finish.
    pub(super) fn read(mut self, rows: impl Iterator<Item = Value>) -> Result<Self, i32> {
        match &mut self.0 {
            Reduction::Numeric(NumericReduction { acc, .. }) if matches!(acc.fold, Fold::Count) => {
                acc.n = rows.count() as u64;
            }
            Reduction::Numeric(NumericReduction { acc, .. }) => {
                for row in rows {
                    if let Some(number) = row.as_number() {
                        acc.add(number);
                    }
                }
            }
            Reduction::Histogram(_, histogram) => {
                for cell in rows {
                    histogram.add(std::borrow::Cow::Owned(cell));
                }
            }
            Reduction::Groups(groups) => {
                for row in rows {
                    let Value::List(cells) = row else {
                        unreachable!("projected group columns")
                    };
                    groups.add_projected(&cells);
                }
            }
            Reduction::Slice { .. } => unreachable!("slices retain a row stream"),
        }
        check_stream_completion()?;
        Ok(self)
    }

    /// A fresh CLI evaluating only a numeric pipeline has no later command
    /// to observe the shell error record. Keep the same output and status.
    pub(crate) fn finish_standalone(self) -> Result<Value, i32> {
        let Reduction::Numeric(mut numeric) = self.0 else {
            unreachable!("only math, count and length can finish without shell state")
        };
        debug_assert!(numeric.summary.is_none());
        math_scalar(&mut numeric.acc, None)
    }

    pub(crate) fn finish(self, state: &mut ShellState) -> Result<PipelineData, i32> {
        match self.0 {
            Reduction::Numeric(numeric) => numeric.finish(state),
            Reduction::Groups(groups) => groups.finish(state),
            Reduction::Histogram(_, histogram) => Ok(histogram.finish()),
            Reduction::Slice {
                mut rows, project, ..
            } => {
                if let Some(project) = project {
                    rows = project(rows.pop().unwrap_or(Value::Null));
                }
                Ok(PipelineData::Values(rows))
            }
        }
    }
}

fn numeric_sample(row: &Value, field: Option<&str>) -> Option<NumericValue> {
    match field {
        Some(field) => row.get(field)?.as_number(),
        None => row.as_number(),
    }
}

fn no_numbers() -> Result<Value, i32> {
    crate::io_guard::diagnostic(format_args!("math: no numeric values"));
    Err(1)
}

pub(super) fn vb_math(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let Some(op) = args.first().map(String::as_str) else {
        crate::io_guard::diagnostic(format_args!("Usage: math <op> [field]  (aggregations: sum|avg|min|max|stddev|variance|median|p0..p100|product;  per-element: abs|ceil|floor|round|sqrt|log|log2|log10)"));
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
        crate::io_guard::diagnostic(format_args!("math: unknown op '{op}'"));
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
    math_result(&mut accumulator, Some(state))
}

fn math_result(
    accumulator: &mut Accumulator,
    state: Option<&mut ShellState>,
) -> Result<PipelineData, i32> {
    math_scalar(accumulator, state).map(|value| PipelineData::Values(vec![value]))
}

fn math_scalar(
    accumulator: &mut Accumulator,
    state: Option<&mut ShellState>,
) -> Result<Value, i32> {
    if accumulator.n == 0 && !matches!(accumulator.fold, Fold::Count) {
        return no_numbers();
    }
    accumulator.finish().map_err(|message| {
        crate::io_guard::diagnostic(format_args!("{message}"));
        if let Some(state) = state {
            state.set_error(message.to_owned(), 1);
        }
        1
    })
}

/// Keep row order distinct from numeric ordering. For first, Some(Null)
/// means the first row lacked the field and must not be skipped.
#[derive(Clone)]
enum Measure {
    Numeric(Accumulator),
    First(Option<Value>),
    Last(Value),
    NonNull(u64),
    Distinct(HashSet<ValueKey>),
}

impl Measure {
    fn new(op: &str) -> Option<Self> {
        Some(match op {
            "count-nonnull" => Self::NonNull(0),
            "count-distinct" => Self::Distinct(HashSet::new()),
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
            Self::NonNull(n) => *n += u64::from(!matches!(selected, Value::Null)),
            Self::Distinct(keys) => {
                if !matches!(selected, Value::Null) {
                    keys.insert(ValueKey::from(selected));
                }
            }
            Self::Numeric(accumulator) => {
                if matches!(accumulator.fold, Fold::Count) {
                    accumulator.n += 1;
                } else if let Some(number) = selected.as_number() {
                    accumulator.add(number);
                }
            }
        }
    }

    fn finish(&mut self) -> Result<Value, &'static str> {
        match self {
            Self::First(value) => Ok(value.take().unwrap_or(Value::Null)),
            Self::Last(value) => Ok(std::mem::replace(value, Value::Null)),
            Self::NonNull(n) => count_result(*n),
            Self::Distinct(keys) => count_result(keys.len() as u64),
            Self::Numeric(accumulator) => accumulator.finish(),
        }
    }
}

fn count_result(n: u64) -> Result<Value, &'static str> {
    i64::try_from(n)
        .map(Value::Int)
        .map_err(|_| "count: integer result is outside the i64 range")
}

struct Metric {
    field: Option<RecordField<String>>,
    initial: Measure,
}

/// Each field needs at most one sample buffer per group, even when
/// several percentiles and a median are interleaved with other measures.
struct SummaryOutput {
    name: String,
    metric: usize,
    sampled: bool,
}

struct Summary {
    by: Vec<RecordField<String>>,
    metrics: Vec<Metric>,
    outputs: Vec<SummaryOutput>,
    samples: Vec<SamplePlan>,
    runs: bool,
}

impl Summary {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut runs = false;
        let mut by = Vec::new();
        let mut metrics = Vec::new();
        let mut outputs = Vec::new();
        let mut sampled = HashMap::new();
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
                by.push(RecordField::new(key.to_owned()));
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
                (
                    Some(RecordField::new(field.to_owned())),
                    format!("{op}_{field}"),
                )
            };
            let (metric, from_samples) = match (&initial, &field) {
                (
                    Measure::Numeric(Accumulator {
                        fold: Fold::Order(stat, _),
                        ..
                    }),
                    Some(field),
                ) => {
                    let plan = sampled
                        .entry(field.name.clone())
                        .or_insert_with(|| SamplePlan::new(metrics.len()));
                    plan.add(*stat, outputs.len());
                    (plan.metric, true)
                }
                _ => (metrics.len(), false),
            };
            if metric == metrics.len() {
                metrics.push(Metric { field, initial });
            }
            outputs.push(SummaryOutput {
                name: output,
                metric,
                sampled: from_samples,
            });
        }
        if runs && by.is_empty() {
            return Err("--runs requires --by FIELD".into());
        }
        if metrics.is_empty() {
            metrics.push(Metric {
                field: None,
                initial: Measure::Numeric(Accumulator::new(Fold::Count)),
            });
            outputs.push(SummaryOutput {
                name: "count".into(),
                metric: 0,
                sampled: false,
            });
        }
        let mut names = HashSet::new();
        for name in by
            .iter()
            .map(|key| &key.name)
            .chain(outputs.iter().map(|out| &out.name))
        {
            if !names.insert(name) {
                return Err(format!("duplicate output column '{name}'"));
            }
        }
        Ok(Self {
            by,
            metrics,
            outputs,
            samples: sampled.into_values().map(SamplePlan::prepare).collect(),
            runs,
        })
    }

    fn keys<'a>(&'a self, row: &'a Value) -> impl Iterator<Item = &'a Value> + Clone {
        self.by
            .iter()
            .map(|field| field.get(row).unwrap_or(&Value::Null))
    }

    fn group<'a>(&self, keys: impl Iterator<Item = &'a Value>) -> Group {
        Group {
            keys: keys.cloned().collect(),
            values: self.metrics.iter().map(|m| m.initial.clone()).collect(),
        }
    }

    fn add(&self, group: &mut Group, row: &Value) {
        for (metric, accumulator) in self.metrics.iter().zip(&mut group.values) {
            let value = metric.field.as_ref().and_then(|field| field.get(row));
            accumulator.add(value.unwrap_or(&Value::Null));
        }
    }

    fn finish_group(&self, group: Group, state: &mut ShellState) -> Result<Value, i32> {
        self.finish(group).map_err(|msg| {
            crate::io_guard::diagnostic(format_args!("{msg}"));
            state.set_error(msg, 1);
            1
        })
    }

    fn finish(&self, mut group: Group) -> Result<Value, String> {
        let mut record = IndexMap::with_capacity(self.by.len() + self.outputs.len());
        for (field, key) in self.by.iter().zip(group.keys) {
            record.insert(field.name.clone(), key);
        }
        for output in &self.outputs {
            // Reserve sample columns in command order. A group with no
            // numeric observations leaves its placeholders as null.
            let value = if output.sampled {
                Value::Null
            } else {
                group.values[output.metric]
                    .finish()
                    .map_err(|detail| format!("summarize: {}: {detail}", output.name))?
            };
            record.insert(output.name.clone(), value);
        }
        for plan in &self.samples {
            let Measure::Numeric(Accumulator {
                fold: Fold::Order(_, samples),
                ..
            }) = &mut group.values[plan.metric]
            else {
                unreachable!("sample plans are compiled only for order statistics")
            };
            plan.fill(samples, |output, result| {
                record[self.by.len() + output] = numeric_math_result(result);
            });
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
        let kind = input.get(&key.name).map_or("column", String::as_str);
        fields.insert(key.name, kind.into());
    }
    for output in plan.outputs {
        let metric = &plan.metrics[output.metric];
        let field_type = metric
            .field
            .as_ref()
            .and_then(|field| input.get(&field.name))
            .map(String::as_str);
        let kind = match &metric.initial {
            Measure::First(_) | Measure::Last(_) => field_type.unwrap_or("column"),
            Measure::NonNull(_) | Measure::Distinct(_) => "int",
            Measure::Numeric(acc) => match acc.fold {
                Fold::Count => "int",
                Fold::Average(_) | Fold::Spread { .. } => "float",
                Fold::Order(..) | Fold::Product(_) => "number",
                _ => field_type.unwrap_or("number"),
            },
        };
        fields.insert(output.name, kind.to_owned());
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
        crate::io_guard::diagnostic(format_args!("{msg}"));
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

/// A small hint table for frequently repeated scalar keys. A hit avoids both
/// a string copy and a hash lookup. Always check the full typed key. On a
/// collision or for a large set of groups the ordered map is authoritative.
struct GroupIndex {
    groups: IndexMap<Vec<ValueKey>, Group>,
    scratch: Vec<ValueKey>,
    hints: [u8; 256],
}

impl GroupIndex {
    fn new(plan: &Summary) -> Self {
        let mut groups = IndexMap::new();
        if plan.by.is_empty() {
            // A global summary has a row even if its input is empty.
            groups.insert(Vec::new(), plan.group(std::iter::empty()));
        }
        Self {
            groups,
            scratch: Vec::with_capacity(plan.by.len()),
            hints: [0; 256],
        }
    }

    fn lookup<'k>(
        &mut self,
        plan: &Summary,
        keys: impl Iterator<Item = &'k Value> + Clone,
    ) -> &mut Group {
        if plan.by.is_empty() {
            return &mut self.groups[0];
        }
        let mut hint = None;
        if plan.by.len() == 1 && self.groups.len() <= self.hints.len() {
            let key = keys.clone().next().unwrap();
            let slot = match key {
                Value::Int(n) => Some(*n as u8),
                Value::String(s) => Some(
                    s.as_bytes()
                        .iter()
                        .rev()
                        .take(8)
                        .fold(0u8, |h, b| h.wrapping_mul(31).wrapping_add(*b)),
                ),
                _ => None,
            };
            if let Some(slot) = slot {
                let position = &mut self.hints[usize::from(slot)];
                let index = usize::from(*position);
                if let Some((stored, _)) = self.groups.get_index(index) {
                    let hit = match (&stored[0], key) {
                        (ValueKey::String(a), Value::String(b)) => a == b,
                        (ValueKey::Int(a), Value::Int(b)) => a == b,
                        _ => false,
                    };
                    if hit {
                        return &mut self.groups[index];
                    }
                }
                hint = Some(position);
            }
        }
        // Reuse string storage as well as the vector for repeated keys.
        for (i, value) in keys.clone().enumerate() {
            match (self.scratch.get_mut(i), value) {
                (Some(ValueKey::String(slot)), Value::String(text)) => slot.clone_from(text),
                (Some(slot), _) => *slot = ValueKey::from(value),
                (None, _) => self.scratch.push(ValueKey::from(value)),
            }
        }
        let index = self
            .groups
            .get_index_of(self.scratch.as_slice())
            .unwrap_or_else(|| {
                self.groups
                    .insert_full(std::mem::take(&mut self.scratch), plan.group(keys))
                    .0
            });
        if let (Some(position), Ok(index)) = (hint, u8::try_from(index)) {
            *position = index;
        }
        &mut self.groups[index]
    }
}

/// The stream and document paths share key identity, order and finalization.
struct GroupedSummary {
    plan: Summary,
    index: GroupIndex,
    slots: Vec<Option<usize>>,
}

impl GroupedSummary {
    fn new(plan: Summary) -> Self {
        let index = GroupIndex::new(&plan);
        Self {
            plan,
            index,
            slots: Vec::new(),
        }
    }

    fn add(&mut self, row: &Value) {
        let group = self.index.lookup(&self.plan, self.plan.keys(row));
        self.plan.add(group, row);
    }

    fn finish(self, state: &mut ShellState) -> Result<PipelineData, i32> {
        let mut result = Vec::with_capacity(self.index.groups.len());
        for group in self.index.groups.into_values() {
            result.push(self.plan.finish_group(group, state)?);
        }
        Ok(PipelineData::Values(result))
    }
}

/// An integer product stays exact unless a float occurs. Keep a rounded
/// prefix in parallel in case a later float follows an i128 overflow. A
/// subsequent integer zero always recovers the exact product.
#[derive(Clone, Copy)]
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
    fn one_sample_vector_per_field_and_group() {
        let args = "p99 n median m p50 n p95 m median n p0 n"
            .split_ascii_whitespace()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let summary = Summary::parse(&args).unwrap();
        assert_eq!(summary.outputs.len(), 6);
        assert_eq!(summary.metrics.len(), 2);
        let mut group = summary.group(std::iter::empty());
        for i in 0..50 {
            let row = Value::Record(indexmap::indexmap! {
                "n".to_owned() => Value::Int(i),
                "m".to_owned() => Value::Int(-i),
            });
            summary.add(&mut group, &row);
        }
        for measure in group.values {
            let Measure::Numeric(Accumulator {
                fold: Fold::Order(_, samples),
                ..
            }) = measure
            else {
                panic!("expected an order statistic")
            };
            assert_eq!(samples.len(), 50);
        }
    }

    #[test]
    fn number_sink_preserves_low_bits_when_a_float_interrupts_integer_runs() {
        for (op, expected) in [("sum", 1.5), ("avg", 0.375)] {
            let mut reduction = JsonReduction::new("math", &[op.into()]).unwrap();
            {
                let mut push = reduction.number_sink();
                push(Some(NumericValue::Int(i64::MAX)));
                push(Some(NumericValue::Int(1)));
                push(None);
                push(Some(NumericValue::Float(0.5)));
                push(Some(NumericValue::Int(-i64::MAX)));
            }
            let value = reduction.finish_standalone().unwrap();
            assert_eq!(value, Value::Float(expected), "{op}");
        }
    }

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
                let Reduction::Numeric(NumericReduction { mut acc, .. }) = plan
                    .unwrap()
                    .decode(&mut input.as_bytes().to_vec(), None)
                    .unwrap()
                    .0
                else {
                    unreachable!()
                };
                assert_eq!(acc.n, 3, "{input} {op}");
                assert_eq!(acc.finish().unwrap(), Value::Int(expected), "{input} {op}");
            }
        }
    }
}
