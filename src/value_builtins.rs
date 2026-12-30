/// Value-aware (in-process) builtins.
///
/// Each fn takes `PipelineData` input and returns `PipelineData`, threading
/// typed `Value`s through the pipeline without forking.
use crate::environment::ShellState;
use crate::expand::{list_item, resolve_cell_path};
use crate::parser::ast::PathSeg;
use crate::pipeline_data::{PipelineData, ValueStream};
use crate::value::{render_table, ClosureData, NumericValue, SerializableValue, Value};
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::sync::Arc;

mod aggregate;
pub(crate) use aggregate::{
    math_reduces, summary_expects_field, summary_fields, summary_streams, ColumnData, GetColumn,
    JsonReduction, SliceReduction,
};
mod csv_output;
mod join;
pub(crate) use join::JoinPlan;
mod json_array;
pub(crate) use json_array::first_json_member;
mod order;
mod parallel;
use parallel::vb_par_each;
pub(crate) use parallel::{par_each, parallel_options};
mod readers;
mod text;
mod writers;
pub(crate) use order::{sort, SortLimit, SortPlan, SortSource};
use order::{vb_sort, vb_sort_by};
pub(crate) use readers::{
    document_input, ignores_input_with_args, projected_stream, reader_args, stream_from_stdin,
    streams_stdin, CsvFields, QueryInput, ReadReduction, ReduceRows, RowProjection, StreamInput,
    StreamRows,
};
use readers::{read_document, vb_from_csv, vb_from_json, vb_from_ndjson, vb_lines};
use text::{vb_fill, vb_format, vb_parse, vb_split, vb_str};
pub(crate) use writers::{document_output, ndjson_output};
use writers::{vb_save, vb_to_csv, vb_to_ndjson};

const MAX_OPEN_FILE_BYTES: usize = 64 * 1024 * 1024;
const MAX_MODULE_FILE_BYTES: usize = 16 * 1024 * 1024;
#[cfg(feature = "ai")]
const MAX_HTTP_BODY_BYTES: usize = 16 * 1024 * 1024;
#[cfg(feature = "ai")]
const MAX_HTTP_URL_BYTES: usize = 16 * 1024;
#[cfg(feature = "ai")]
const MAX_HTTP_HEADERS: usize = 128;
#[cfg(feature = "ai")]
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;

/// Reusing a field's last position avoids hashing the name on uniform
/// records. Always verify it, since adjacent rows can have different schemas.
struct RecordField<S> {
    name: S,
    position: std::cell::Cell<usize>,
}

impl<S: AsRef<str>> RecordField<S> {
    fn new(name: S) -> Self {
        Self {
            name,
            position: std::cell::Cell::new(0),
        }
    }

    fn get<'r>(&self, row: &'r Value) -> Option<&'r Value> {
        let Value::Record(record) = row else {
            return None;
        };
        let name = self.name.as_ref();
        if let Some((key, value)) = record.get_index(self.position.get()) {
            if key == name {
                return Some(value);
            }
        }
        let (position, _, value) = record.get_full(name)?;
        self.position.set(position);
        Some(value)
    }
}

pub type ValueBuiltin = fn(PipelineData, &[String], &mut ShellState) -> Result<PipelineData, i32>;

// Dispatch a single name without building the entire public lookup map.
// Keep VALUE_BUILTINS available to library clients and catalog discovery.
macro_rules! value_routes {
    ($($name:literal => $handler:expr),+ $(,)?) => {
        pub(crate) fn value_builtin(name: &str) -> Option<ValueBuiltin> {
            Some(match name {
                $($name => $handler,)+
                _ => return None,
            })
        }

        pub static VALUE_BUILTINS: Lazy<HashMap<&'static str, ValueBuiltin>> = Lazy::new(|| {
            [$($name),+].into_iter().map(|name| {
                (name, value_builtin(name).expect("registered value builtin"))
            }).collect()
        });
    };
}

value_routes! {
    "from-json" => vb_from_json,
    "from-ndjson" => vb_from_ndjson,
    "to-json" => vb_to_json,
    "to-ndjson" => vb_to_ndjson,
    "to-table" => vb_to_table,
    "where" => vb_where,
    "sort-by" => vb_sort_by,
    "select" => vb_select,
    "group-by" => vb_group_by,
    "join-by" => join::vb_join_by,
    "unique" => vb_unique,
    "count" => vb_count,
    "math" => aggregate::vb_math,
    "summarize" => aggregate::vb_summarize,
    "from-csv" => vb_from_csv,
    "length" => vb_count,
    "first" => vb_first,
    "last" => vb_last,
    "reverse" => vb_reverse,
    "each" => vb_each,
    // Phase 16b — parallel each
    "par-each" => vb_par_each,
    "from-yaml" => vb_from_yaml,
    "to-yaml" => vb_to_yaml,
    "from-toml" => vb_from_toml,
    "to-toml" => vb_to_toml,
    "from-xml" => vb_from_xml,
    "to-xml" => vb_to_xml,
    "ls" => vb_ls,
    "ps" => vb_ps,
    "open" => vb_open,
    "save" => vb_save,
    "lines" => vb_lines,
    "split" => vb_split,
    "parse" => vb_parse,
    "str" => vb_str,
    "get" => vb_get,
    "update" => |input, args, state| {
        set_column("update", input, args, state)
    },
    "insert" => |input, args, state| {
        set_column("insert", input, args, state)
    },
    "reject" => vb_reject,
    "wrap" => vb_wrap,
    "flatten" => vb_flatten,
    "into" => vb_into,
    "range" => vb_range,
    // Phase 7a — iteration combinators
    "reduce" => vb_reduce,
    "take" => vb_take,
    "skip" => vb_skip,
    "enumerate" => vb_enumerate,
    "zip" => vb_zip,
    // Phase 7b — record/table shaping
    "columns" => vb_columns,
    "values" => vb_values,
    "rename" => vb_rename,
    "move" => vb_move,
    "merge" => vb_merge,
    "upsert" => |input, args, state| {
        set_column("upsert", input, args, state)
    },
    "compact" => vb_compact,
    // Phase 7c — predicates / reflection
    "any" => vb_any,
    "all" => vb_all,
    "is-empty" => vb_is_empty,
    "describe" => vb_describe,
    // Phase 7d — path / date
    "path" => vb_path,
    "date" => vb_date,
    // Phase 9b — format template
    "format" => vb_format,
    // Phase 9c — do (execute closure inline)
    "do" => vb_do,
    // Phase 10c — table utilities
    "default" => vb_default,
    "transpose" => vb_transpose,
    "shuffle" => vb_shuffle,
    // Phase 11a — more data utilities
    "sort" => vb_sort,
    "to-csv" => vb_to_csv,
    "chunks" => vb_chunks,
    "window" => vb_window,
    "split-by" => vb_split_by,
    // Phase 11b — encoding
    "encode" => vb_encode,
    "decode" => vb_decode,
    // Phase 12c — url parse/join
    "url" => vb_url,
    // Phase 13a — list utilities
    "prepend" => vb_prepend,
    "append" => vb_append,
    "drop" => vb_drop,
    "headers" => vb_headers,
    // Phase 13b — analytics + string distance
    "histogram" => vb_histogram,
    // Phase 13c — char / ansi / fill
    "char" => vb_char,
    "ansi" => vb_ansi,
    "fill" => vb_fill,
    // Phase 14a — structured errors + try/catch
    "try" => vb_try,
    "error" => vb_error,
    // Phase 14b — signatures / help
    "help" => vb_help,
    // Phase 15c — typed user functions
    "def" => vb_def,
    // Phase 16a — module import
    "use" => vb_use,
    // Phase 16c — http client
    "http" => vb_http,
}

/// Builtins that are *always* treated as value-aware (override bash/external).
/// `ls`/`ps` are intentionally excluded so a bare `ls` still runs the system
/// command — they're only value-aware inside multi-command pipelines (see
/// `is_value_aware_in_pipeline`).
pub fn is_value_aware(name: &str) -> bool {
    value_builtin(name).is_some() && !is_context_only(name)
}

/// Used by the pipeline pre-flight check: ls/ps participate as value-aware
/// only when there's at least one other command in the pipeline (e.g.
/// `ls | where ...`). For a bare `ls`, dispatch falls through to external.
pub fn is_value_aware_in_pipeline(name: &str) -> bool {
    value_builtin(name).is_some()
}

/// Value builtins that produce output without reading pipeline input.
///
/// When one starts an in-process value pipeline, the shell must leave its own
/// stdin alone. Reading it anyway made `range 1..5 | math sum` wait for EOF on
/// an idle terminal-less stdin (an ssh session, a pipe held open by a parent)
/// and, inside `... | while read line; do range 1..3 | count; done`, swallow
/// the loop's remaining input on the first iteration.
pub fn ignores_input(name: &str) -> bool {
    matches!(
        name,
        "open"
            | "ls"
            | "ps"
            | "range"
            | "char"
            | "ansi"
            | "error"
            | "use"
            | "def"
            | "help"
            | "http"
    )
}

fn is_context_only(name: &str) -> bool {
    matches!(name, "ls" | "ps")
}

// ---------------------------------------------------------------------------
// Individual builtins
// ---------------------------------------------------------------------------

fn vb_to_json(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    if input.is_stream() {
        let bytes = input.into_bytes();
        crate::pipeline_data::check_stream_completion()?;
        return Ok(PipelineData::Bytes(bytes));
    }
    let vs = input.into_values()?;
    let bytes = PipelineData::Values(vs).into_bytes();
    Ok(PipelineData::Bytes(bytes))
}

fn vb_to_table(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let vs = input.into_values()?;
    Ok(PipelineData::Bytes(render_table(&vs).into_bytes()))
}

fn vb_where(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    // Closure form: `where {|r| ...}` or `where $f` where f is a Value::Closure.
    if let Some(closure) = lookup_closure(args.first(), state) {
        let input = match lazy_closure_stage(input, &closure, ClosureStageMode::Filter, state)? {
            Ok(stream) => return Ok(stream),
            Err(input) => input,
        };
        let vs = input.into_values()?;
        let mut out = Vec::with_capacity(vs.len());
        state.last_error = None;
        for v in vs {
            let result = crate::executor::apply_closure(&closure, std::slice::from_ref(&v), state)
                .inspect_err(|_| report_closure_failure(state))?;
            if result.is_truthy() {
                out.push(v);
            }
        }
        return Ok(PipelineData::Values(out));
    }
    let [field, op, rhs] = args else {
        eprintln!("Usage: where <field> <op> <value> | where {{|r| ...}}");
        return Err(1);
    };
    let Some(comparison) = FieldComparison::new(field, op, rhs) else {
        eprintln!("where: unknown comparison operator '{op}'");
        return Err(1);
    };
    input.filter_values(move |value| comparison.matches(value))
}

pub(crate) struct FieldComparison {
    field: String,
    op: FieldOp,
    rhs: String,
}

/// Parse the operator and its constant once, before pulling any rows.
enum FieldOp {
    Equal { negate: bool, integer: Option<i64> },
    Contains,
    Order(Relation, Option<NumericValue>),
}

enum Relation {
    Greater,
    GreaterEqual,
    Less,
    LessEqual,
}

impl Relation {
    #[inline]
    fn accepts(&self, cmp: std::cmp::Ordering) -> bool {
        match self {
            Self::Greater => cmp.is_gt(),
            Self::GreaterEqual => cmp.is_ge(),
            Self::Less => cmp.is_lt(),
            Self::LessEqual => cmp.is_le(),
        }
    }
}

impl FieldComparison {
    pub(crate) fn new(field: &str, op: &str, rhs: &str) -> Option<Self> {
        let order = |relation| FieldOp::Order(relation, NumericValue::parse(rhs));
        let op = match op {
            "==" | "=" | "!=" => FieldOp::Equal {
                negate: op == "!=",
                // Equality compares display text. An integer can only
                // match its canonical spelling, never "+1", "01" or "-0".
                integer: rhs.parse::<i64>().ok().filter(|n| n.to_string() == rhs),
            },
            "=~" => FieldOp::Contains,
            ">" | "-gt" => order(Relation::Greater),
            ">=" | "-ge" => order(Relation::GreaterEqual),
            "<" | "-lt" => order(Relation::Less),
            "<=" | "-le" => order(Relation::LessEqual),
            _ => return None,
        };
        Some(Self {
            field: field.into(),
            op,
            rhs: rhs.into(),
        })
    }

    fn matches(&self, value: &Value) -> bool {
        value
            .get(&self.field)
            .is_some_and(|cell| self.matches_cell(cell))
    }

    pub(crate) fn from_args(args: &[String], state: &ShellState) -> Option<Self> {
        let [field, op, rhs] = args else { return None };
        if lookup_closure(Some(field), state).is_some() {
            return None;
        }
        Self::new(field, op, rhs)
    }

    fn matches_cell(&self, field: &Value) -> bool {
        match field {
            Value::Int(n) => self.matches_integer(*n),
            _ => self.matches_value(field),
        }
    }

    /// Validated integer rows can compare directly without constructing
    /// a Value. Preserve mixed numeric and display-text comparisons.
    #[inline]
    fn matches_integer(&self, n: i64) -> bool {
        match &self.op {
            FieldOp::Equal { negate, integer } => (*integer == Some(n)) != *negate,
            FieldOp::Order(relation, Some(NumericValue::Int(rhs))) => relation.accepts(n.cmp(rhs)),
            _ => self.matches_value(&Value::Int(n)),
        }
    }

    #[inline(never)]
    fn matches_value(&self, field: &Value) -> bool {
        use std::borrow::Cow;
        let text = || match field {
            Value::String(text) => Cow::Borrowed(text.as_str()),
            Value::Null => Cow::Borrowed(""),
            Value::Bool(true) => Cow::Borrowed("true"),
            Value::Bool(false) => Cow::Borrowed("false"),
            other => Cow::Owned(other.to_display_string()),
        };
        match &self.op {
            FieldOp::Equal { negate, .. } => (text().as_ref() == self.rhs) != *negate,
            FieldOp::Contains => text().contains(self.rhs.as_str()),
            FieldOp::Order(relation, rhs) => {
                let order = match rhs.and_then(|right| field.as_number().map(|left| (left, right)))
                {
                    Some((left, right)) => left.compare(right),
                    None => Some(text().as_ref().cmp(self.rhs.as_str())),
                };
                order.is_some_and(|cmp| relation.accepts(cmp))
            }
        }
    }
}

fn vb_each(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    // Split flags out from the closure argument: `each [-k|--keep-empty] {|x| ...}`.
    // Without -k, closure results that are Null are dropped (matches nushell's
    // default of treating Null as "skip this row").
    let (closure_arg, keep_empty) = each_closure_options(args);
    let closure = match lookup_closure(closure_arg, state) {
        Some(c) => c,
        None => {
            eprintln!("Usage: each [-k|--keep-empty] {{|x| ...}}");
            return Err(1);
        }
    };
    let mode = ClosureStageMode::Map { keep_empty };
    let input = match lazy_closure_stage(input, &closure, mode, state)? {
        Ok(stream) => return Ok(stream),
        Err(input) => input,
    };
    let vs = input.into_values()?;
    let mut out = Vec::with_capacity(vs.len());
    state.last_error = None;
    for v in vs {
        let r = crate::executor::apply_closure(&closure, std::slice::from_ref(&v), state)
            .inspect_err(|_| report_closure_failure(state))?;
        if !keep_empty && matches!(r, Value::Null) {
            continue;
        }
        out.push(r);
    }
    Ok(PipelineData::Values(out))
}

/// Route a failed closure's message to whoever reports this pipeline, the same
/// way a lazy stage's failure travels. It used to be dropped: `each {|x| $x /
/// 0}` exited 1 without saying why. Inside `try` the closure runner claims it
/// as the caught error instead of printing it.
fn report_closure_failure(state: &ShellState) {
    let message = match &state.last_error {
        Some(Value::Record(record)) => record.get("msg").map(Value::to_display_string),
        _ => None,
    };
    if let Some(message) = message {
        crate::pipeline_data::record_stream_failure(message);
    }
}

#[derive(Clone, Copy)]
enum ClosureStageMode {
    /// `where`: keep the rows for which the closure is truthy.
    Filter,
    /// `each`: yield the closure's results, dropping Null unless asked not to.
    Map { keep_empty: bool },
}

enum RowEffect {
    Keep,
    Drop,
    Replace(Value),
}

fn closure_effect(mode: ClosureStageMode, value: Value) -> RowEffect {
    match (mode, value) {
        (ClosureStageMode::Filter, value) if value.is_truthy() => RowEffect::Keep,
        (ClosureStageMode::Filter, _) => RowEffect::Drop,
        (ClosureStageMode::Map { keep_empty: false }, Value::Null) => RowEffect::Drop,
        (ClosureStageMode::Map { .. }, value) => RowEffect::Replace(value),
    }
}

enum RowOperation {
    Field(FieldComparison),
    Closure {
        params: Vec<String>,
        expression: crate::closure_expr::CompiledExpr,
        mode: ClosureStageMode,
    },
}

pub(crate) struct RowTransform(RowOperation);

impl RowTransform {
    pub(crate) fn field_comparison(args: &[String], state: &ShellState) -> Option<Self> {
        FieldComparison::from_args(args, state)
            .map(|comparison| Self(RowOperation::Field(comparison)))
    }

    pub(crate) fn closure(
        name: &str,
        params: &[String],
        body: &str,
        keep_empty: bool,
    ) -> Option<Self> {
        let expression = crate::closure_expr::compile(body).ok()??;
        let mode = if name == "where" {
            ClosureStageMode::Filter
        } else {
            ClosureStageMode::Map { keep_empty }
        };
        Some(Self(RowOperation::Closure {
            params: params.to_vec(),
            expression,
            mode,
        }))
    }

    fn apply(&self, row: &Value, captured: &HashMap<String, Value>) -> Result<RowEffect, String> {
        match &self.0 {
            RowOperation::Field(comparison) => Ok(if comparison.matches(row) {
                RowEffect::Keep
            } else {
                RowEffect::Drop
            }),
            RowOperation::Closure {
                params,
                expression,
                mode,
            } => expression
                .evaluate_with(|name| {
                    crate::value::lookup_closure_binding(
                        params,
                        captured,
                        std::slice::from_ref(row),
                        name,
                    )
                })
                .map(|value| closure_effect(*mode, value)),
        }
    }
}

pub(crate) struct PrefixDemand {
    pub(crate) count: usize,
    pub(crate) transforms: Vec<RowTransform>,
}

impl PrefixDemand {
    pub(crate) fn collect(
        &self,
        input: crate::pipeline_data::ValueStream,
        captured: &HashMap<String, Value>,
    ) -> Vec<Value> {
        if self.transforms.is_empty() || self.count == 0 {
            return input.take(self.count).collect();
        }
        let mut output = Vec::new();
        for row in input {
            match self.selects(&row, captured) {
                Ok(false) => continue,
                Ok(true) => output.push(row),
                Err(_) => {
                    // Keep the failing input so the real stage owns its
                    // diagnostic and status. Do not read past that row.
                    output.push(row);
                    break;
                }
            }
            if output.len() == self.count {
                break;
            }
        }
        output
    }

    fn selects(&self, row: &Value, captured: &HashMap<String, Value>) -> Result<bool, String> {
        let mut mapped = None;
        for transform in &self.transforms {
            match transform.apply(mapped.as_ref().unwrap_or(row), captured)? {
                RowEffect::Keep => {}
                RowEffect::Drop => return Ok(false),
                RowEffect::Replace(value) => mapped = Some(value),
            }
        }
        Ok(true)
    }
}

fn each_closure_options(args: &[String]) -> (Option<&String>, bool) {
    let mut closure_arg = None;
    let mut keep_empty = false;
    for arg in args {
        match arg.as_str() {
            "-k" | "--keep-empty" => keep_empty = true,
            _ => {
                closure_arg.get_or_insert(arg);
            }
        }
    }
    (closure_arg, keep_empty)
}

/// Prove a resolved closure stage can keep borrowing the shell's stdin. The
/// actual stage evaluates the closure with its own original captures.
pub(crate) fn bound_closure_stage_is_lazy(name: &str, args: &[String], state: &ShellState) -> bool {
    let closure_arg = match (name, args) {
        ("where", [arg] | [arg, _, _]) => Some(arg),
        ("each", args) => each_closure_options(args).0,
        ("par-each", args) => parallel_options(args)
            .ok()
            .map(|options| &args[options.closure]),
        ("insert" | "upsert" | "update", [_, value]) => {
            if lookup_closure(Some(value), state).is_none() {
                return true;
            }
            Some(value)
        }
        _ => return false,
    };
    lookup_closure(closure_arg, state).is_some_and(|closure| {
        matches!(crate::closure_expr::compile(&closure.body_src), Ok(Some(_)))
    })
}

/// Apply a closure to a stream lazily when that is observably the same as the
/// eager loop: the input is already a stream and the body is a pure expression.
///
/// A pure expression reads only its parameters and captures, never shell
/// state, so evaluating it as rows are pulled cannot reorder side effects;
/// `range 0..10000000 | where {|n| $n % 7 == 0} | take 3` then evaluates
/// 15 rows instead of ten million and retains none of them. Every other case
/// returns the input untouched (`Err`) for the established eager path, which
/// still runs shell-command bodies one row at a time in order.
///
/// A closure error ends the stream and is recorded as a stream failure: rows
/// before the failing one have already gone downstream, and the consumer that
/// drains the stream reports the error and fails the pipeline.
fn lazy_closure_stage(
    input: PipelineData,
    closure: &Arc<ClosureData>,
    mode: ClosureStageMode,
    state: &mut ShellState,
) -> Result<Result<PipelineData, PipelineData>, i32> {
    if !input.is_stream() {
        return Ok(Err(input));
    }
    let expression = match crate::closure_expr::compile(&closure.body_src) {
        Ok(Some(expression)) => expression,
        Ok(None) => return Ok(Err(input)),
        Err(message) => {
            eprintln!("jsh: {message}");
            state.set_error(message, 1);
            return Err(1);
        }
    };
    let PipelineData::Stream(source) = input else {
        unreachable!("checked is_stream above");
    };
    Ok(Ok(PipelineData::Stream(Box::new(ClosureStage {
        source,
        expression: expression.bind_row(Arc::clone(closure)),
        mode,
        finished: false,
    }))))
}

struct ClosureStage {
    source: crate::pipeline_data::ValueStream,
    expression: crate::closure_expr::RowExpr,
    mode: ClosureStageMode,
    /// Set after a failure so no further row is pulled or evaluated.
    finished: bool,
}

impl ClosureStage {
    #[cold]
    fn fail(&mut self, message: String) -> Option<Value> {
        self.finished = true;
        crate::pipeline_data::record_stream_failure(message);
        None
    }
}

impl Iterator for ClosureStage {
    type Item = Value;

    fn next(&mut self) -> Option<Value> {
        if self.finished {
            return None;
        }
        loop {
            if crate::signal::pending_status().is_some() {
                self.finished = true;
                return None;
            }
            let row = self.source.next()?;
            // A checked integer map can only yield a number or fail. Return
            // the scalar directly without moving a full Value through RowEffect.
            if let (ClosureStageMode::Map { .. }, Value::Int(input)) = (self.mode, &row) {
                if let Some(result) = self.expression.evaluate_integer(*input) {
                    return match result {
                        Ok(NumericValue::Int(n)) => Some(Value::Int(n)),
                        Ok(NumericValue::Float(n)) => Some(Value::Float(n)),
                        Err(message) => self.fail(message.to_owned()),
                    };
                }
            }
            let result = self.expression.evaluate(&row);
            match result.map(|value| closure_effect(self.mode, value)) {
                Ok(RowEffect::Keep) => return Some(row),
                Ok(RowEffect::Drop) => {}
                Ok(RowEffect::Replace(value)) => return Some(value),
                Err(message) => return self.fail(message),
            }
        }
    }
}

fn vb_select(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    if args.is_empty() {
        eprintln!("Usage: select <field1> [field2] ...");
        return Err(1);
    }
    let fields = args.to_vec();
    input.map_values(move |v| match v {
        Value::Record(mut map) => {
            let mut selected = IndexMap::new();
            for field in &fields {
                if let Some((key, value)) = map.swap_remove_entry(field) {
                    selected.insert(key, value);
                }
            }
            Value::Record(selected)
        }
        other => other,
    })
}

fn vb_group_by(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    if args.is_empty() {
        eprintln!("Usage: group-by <field>");
        return Err(1);
    }
    let field = &args[0];
    let mut groups: IndexMap<String, Vec<Value>> = IndexMap::new();
    for v in input.into_value_iter()? {
        let key = v
            .get(field)
            .map(|fv| fv.to_display_string())
            .unwrap_or_else(|| "null".to_string());
        groups.entry(key).or_default().push(v);
    }
    crate::pipeline_data::check_stream_completion()?;
    let mut rec = IndexMap::new();
    for (k, items) in groups {
        rec.insert(k, Value::List(items));
    }
    Ok(PipelineData::Values(vec![Value::Record(rec)]))
}

// A lazy consumer may drop an emitted closure before the next row is
// generated. Keep its allocation alive so a new closure cannot reuse its
// address and accidentally compare equal to the old one.
#[derive(Clone)]
struct ClosureKey(Arc<ClosureData>);

impl PartialEq for ClosureKey {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for ClosureKey {}

impl std::hash::Hash for ClosureKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::ptr::hash(Arc::as_ptr(&self.0), state);
    }
}

/// Hashable identity for grouping values without confusing their display text.
/// Keep type tags and collection boundaries, including record field order.
#[derive(Clone, Hash, PartialEq, Eq)]
enum ValueKey {
    Null,
    Bool(bool),
    Int(i64),
    Float(u64),
    String(String),
    List(Vec<ValueKey>),
    Record(Vec<(String, ValueKey)>),
    Binary(Vec<u8>),
    Closure(ClosureKey),
}

impl From<&Value> for ValueKey {
    fn from(value: &Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Bool(v) => Self::Bool(*v),
            Value::Int(v) => Self::Int(*v),
            // Positive and negative zero represent the same floating value.
            Value::Float(v) => Self::Float(if *v == 0.0 { 0 } else { v.to_bits() }),
            Value::String(v) => Self::String(v.clone()),
            Value::List(v) => Self::List(v.iter().map(Self::from).collect()),
            Value::Record(v) => {
                Self::Record(v.iter().map(|(k, v)| (k.clone(), Self::from(v))).collect())
            }
            Value::Binary(v) => Self::Binary(v.clone()),
            Value::Closure(v) => Self::Closure(ClosureKey(Arc::clone(v))),
        }
    }
}

fn unique_key(value: &Value, field: Option<&str>) -> Option<ValueKey> {
    match field {
        Some(field) => value.get(field).map(ValueKey::from),
        None => Some(ValueKey::from(value)),
    }
}

fn vb_unique(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    // `unique [-c|--count] [field]`. With -c the output is a list of
    // {value, count} records sorted by descending count.
    let mut count_mode = false;
    let mut field: Option<&str> = None;
    for a in args {
        match a.as_str() {
            "-c" | "--count" => count_mode = true,
            _ => field = Some(a.as_str()),
        }
    }
    if !count_mode {
        let field = field.map(str::to_owned);
        let mut seen = std::collections::HashSet::new();
        return input.filter_values(move |v| seen.insert(unique_key(v, field.as_deref())));
    }

    let mut counts: IndexMap<Option<ValueKey>, (Value, i64)> = IndexMap::new();
    for v in input.into_value_iter()? {
        let key = unique_key(&v, field);
        counts.entry(key).or_insert((v, 0)).1 += 1;
    }
    crate::pipeline_data::check_stream_completion()?;
    counts.sort_by_cached_key(|_, (_, n)| std::cmp::Reverse(*n));
    let rows = counts
        .into_values()
        .map(|(value, count)| {
            Value::Record(indexmap::indexmap! {
                "value".into() => value,
                "count".into() => Value::Int(count),
            })
        })
        .collect();
    Ok(PipelineData::Values(rows))
}

fn vb_count(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let count = match input {
        PipelineData::Stream(values) => values.count(),
        other => other.into_values()?.len(),
    };
    Ok(PipelineData::Values(vec![Value::Int(count as i64)]))
}

/// Row-count commands default to one row, but never silently reinterpret
/// malformed or additional arguments as that default.
pub(crate) fn row_count(args: &[String]) -> Option<usize> {
    match args {
        [] => Some(1),
        [count] => count.parse::<usize>().ok(),
        _ => None,
    }
}

/// Stages that can receive a deferred collection without draining it first.
/// A record merge passes demand through instead of supplying its own limit.
pub(crate) fn accepts_prefix(name: &str) -> bool {
    matches!(
        name,
        "take" | "first" | "columns" | "values" | "zip" | "merge"
    )
}

/// Upper bound on rows observed by a resolved value adapter.
pub(crate) fn input_row_limit(name: &str, args: &[String]) -> Option<usize> {
    match (name, args) {
        ("first" | "take", _) => row_count(args),
        ("columns" | "values", []) => Some(1),
        ("zip" | "merge", [list]) => Some(zip_list(list)?.len()),
        _ => None,
    }
}

fn parse_row_count(command: &str, args: &[String]) -> Result<usize, i32> {
    row_count(args).ok_or_else(|| {
        if args.len() == 1 {
            eprintln!("{command}: count must be a non-negative integer");
        } else {
            eprintln!("{command}: expected at most one count argument");
        }
        1
    })
}

fn vb_first(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    input.take_prefix(parse_row_count("first", args)?)
}

fn vb_last(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let n = parse_row_count("last", args)?;
    if !input.is_stream() {
        let mut values = input.into_values()?;
        let start = values.len().saturating_sub(n);
        // Move the selected values rather than cloning nested records. The
        // returned tail also releases the unused prefix allocation.
        return Ok(PipelineData::Values(if start == 0 {
            values
        } else {
            values.split_off(start)
        }));
    }
    // Preserve consumption of the whole input, but retain only the requested
    // tail. Do not allocate from an unchecked user count before seeing rows.
    let tail = last_rows(input.into_value_iter()?, n);
    crate::pipeline_data::check_stream_completion()?;
    Ok(PipelineData::Values(tail.into_iter().collect()))
}

fn last_rows(values: ValueStream, n: usize) -> std::collections::VecDeque<Value> {
    let mut tail = std::collections::VecDeque::new();
    for value in values {
        push_last(&mut tail, n, value);
    }
    tail
}

fn push_last(tail: &mut std::collections::VecDeque<Value>, n: usize, value: Value) {
    if n == 0 {
        return;
    }
    if tail.len() == n {
        tail.pop_front();
    }
    tail.push_back(value);
}

fn vb_reverse(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let mut vs = input.into_values()?;
    vs.reverse();
    Ok(PipelineData::Values(vs))
}

// ---------------------------------------------------------------------------
// Phase 5d — format converters
// ---------------------------------------------------------------------------

fn vb_from_yaml(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let bytes = readers::document_bytes("from-yaml", input, args)?;
    let value = crate::yaml::from_slice_value(&bytes).map_err(|e| {
        eprintln!("from-yaml: {}", e);
        1
    })?;
    let out = match value {
        Value::List(items) => items,
        other => vec![other],
    };
    Ok(PipelineData::Values(out))
}

fn vb_to_yaml(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let vs = input.into_values()?;
    let value = if vs.len() == 1 {
        vs.into_iter().next().unwrap()
    } else {
        Value::List(vs)
    };
    let s = serde_saphyr::to_string(&SerializableValue(&value)).map_err(|e| {
        eprintln!("to-yaml: {}", e);
        1
    })?;
    Ok(PipelineData::Bytes(s.into_bytes()))
}

fn vb_from_toml(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let bytes = readers::document_bytes("from-toml", input, args)?;
    let text = std::str::from_utf8(&bytes).map_err(|error| {
        eprintln!(
            "from-toml: invalid UTF-8 at byte {}",
            error.valid_up_to() + 1
        );
        1
    })?;
    let tval: toml::Value = toml::from_str(text).map_err(|e| {
        eprintln!("from-toml: {}", e);
        1
    })?;
    Ok(PipelineData::Values(vec![value_from_toml(tval)]))
}

fn vb_to_toml(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let vs = input.into_values()?;
    if vs.len() != 1 || !vs[0].is_record() {
        eprintln!("to-toml: expects a single record");
        return Err(1);
    }
    let s = toml::to_string(&SerializableValue(&vs[0])).map_err(|e| {
        eprintln!("to-toml: {}", e);
        1
    })?;
    Ok(PipelineData::Bytes(s.into_bytes()))
}

fn vb_from_xml(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let bytes = readers::document_bytes("from-xml", input, args)?;
    parse_xml(&bytes)
        .map(PipelineData::Values)
        .map_err(|error| {
            eprintln!("from-xml: {error}");
            1
        })
}

fn parse_xml(bytes: &[u8]) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    use quick_xml::{escape::resolve_xml_entity, events::Event, Reader, XmlVersion};

    let mut reader = Reader::from_reader(bytes);
    let config = reader.config_mut();
    config.expand_empty_elements = true;
    config.check_comments = true;

    struct Open {
        fields: IndexMap<String, Value>,
        children: Vec<Value>,
        text: String,
    }
    let mut stack: Vec<Open> = Vec::new();
    let mut top_level = Vec::new();
    let mut version = XmlVersion::default();
    let mut seen_doctype = false;
    loop {
        let at_start = reader.buffer_position() == 0;
        let event = reader.read_event()?;
        validate_xml_characters(event.chars(), version, false)?;
        match event {
            Event::Start(element) => {
                let tag = element.name();
                if !valid_xml_name(tag.as_ref()) {
                    return Err(format!("invalid element name {:?}", tag.as_ref()).into());
                }
                let mut attrs = IndexMap::new();
                for attr in element.attributes() {
                    let attr = attr?;
                    if !valid_xml_name(attr.key.as_ref()) || attr.value.contains('<') {
                        return Err(format!("invalid attribute {:?}", attr.key.as_ref()).into());
                    }
                    let value = attr.normalized_value(version)?.into_owned();
                    validate_xml_characters(value.chars(), version, true)?;
                    attrs.insert(attr.key.as_ref().to_owned(), Value::String(value));
                }
                let mut fields = IndexMap::new();
                fields.insert("tag".to_owned(), Value::String(tag.as_ref().to_owned()));
                if !attrs.is_empty() {
                    fields.insert("attrs".to_owned(), Value::Record(attrs));
                }
                stack.push(Open {
                    fields,
                    children: Vec::new(),
                    text: String::new(),
                });
            }
            Event::Text(text) => {
                let text = text.xml_content(version);
                if let Some(element) = stack.last_mut() {
                    if text.contains("]]>") {
                        return Err("unexpected ]]> in character data".into());
                    }
                    element.text.push_str(&text);
                } else if !text
                    .bytes()
                    .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
                {
                    return Err("character data outside an element".into());
                }
            }
            Event::CData(text) => {
                let element = stack.last_mut().ok_or("CDATA outside an element")?;
                element.text.push_str(&text.xml_content(version));
            }
            Event::GeneralRef(reference) => {
                let element = stack.last_mut().ok_or("reference outside an element")?;
                if let Some(ch) = reference.resolve_char_ref()? {
                    validate_xml_characters(std::iter::once(ch), version, true)?;
                    element.text.push(ch);
                } else {
                    let name = reference.as_ref();
                    let replacement = resolve_xml_entity(name)
                        .ok_or_else(|| format!("unrecognized entity &{name};"))?;
                    element.text.push_str(replacement);
                }
            }
            Event::End(_) => {
                let mut element = stack.pop().ok_or("unmatched closing tag")?;
                if !element.text.is_empty() {
                    element
                        .fields
                        .insert("text".to_owned(), Value::String(element.text));
                }
                if !element.children.is_empty() {
                    element
                        .fields
                        .insert("children".to_owned(), Value::List(element.children));
                }
                let node = Value::Record(element.fields);
                match stack.last_mut() {
                    Some(parent) => parent.children.push(node),
                    None => top_level.push(node),
                }
            }
            Event::Decl(declaration) if at_start => version = declaration.xml_version()?,
            Event::Decl(_) => return Err("misplaced XML declaration".into()),
            Event::DocType(_) if stack.is_empty() && top_level.is_empty() && !seen_doctype => {
                // Recognize the declaration without evaluating DTDs or resolving entities.
                seen_doctype = true;
            }
            Event::DocType(_) => return Err("misplaced document type declaration".into()),
            Event::Comment(_) | Event::PI(_) => {}
            Event::Empty(_) => unreachable!("reader expands empty elements"),
            Event::Eof => {
                if let Some(element) = stack.last() {
                    return Err(format!(
                        "unclosed element {}",
                        element.fields["tag"].to_display_string()
                    )
                    .into());
                }
                return Ok(top_level);
            }
        }
    }
}

fn validate_xml_characters(
    mut chars: impl Iterator<Item = char>,
    version: quick_xml::XmlVersion,
    allow_restricted_references: bool,
) -> Result<(), &'static str> {
    let valid = chars.all(|ch| match ch {
        '\0' | '\u{FFFE}' | '\u{FFFF}' => false,
        '\u{1}'..='\u{8}' | '\u{B}'..='\u{C}' | '\u{E}'..='\u{1F}' => {
            version == quick_xml::XmlVersion::Explicit1_1 && allow_restricted_references
        }
        '\u{7F}'..='\u{84}' | '\u{86}'..='\u{9F}' => {
            version != quick_xml::XmlVersion::Explicit1_1 || allow_restricted_references
        }
        _ => true,
    });
    valid.then_some(()).ok_or("character not allowed in XML")
}

fn valid_xml_name(name: &str) -> bool {
    fn name_start(ch: char) -> bool {
        matches!(ch, ':' | '_' | 'A'..='Z' | 'a'..='z'
            | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}'
            | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}' | '\u{200C}'..='\u{200D}'
            | '\u{2070}'..='\u{218F}' | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
            | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}' | '\u{10000}'..='\u{EFFFF}')
    }
    let mut chars = name.chars();
    chars.next().is_some_and(name_start)
        && chars.all(|ch| {
            name_start(ch)
                || matches!(ch, '-' | '.' | '0'..='9' | '\u{B7}' | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
        })
}

fn vb_to_xml(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let vs = input.into_values()?;
    let mut out = String::new();
    for v in &vs {
        render_xml_node(v, &mut out);
    }
    Ok(PipelineData::Bytes(out.into_bytes()))
}

fn render_xml_node(v: &Value, out: &mut String) {
    let rec = match v {
        Value::Record(r) => r,
        other => {
            write_xml_escaped(out, &other.to_display_string(), false);
            return;
        }
    };
    let tag = rec
        .get("tag")
        .map(|t| t.to_display_string())
        .unwrap_or_else(|| "item".to_string());
    out.push('<');
    out.push_str(&tag);
    if let Some(Value::Record(attrs)) = rec.get("attrs") {
        for (k, v) in attrs {
            out.push(' ');
            out.push_str(k);
            out.push('=');
            out.push('"');
            write_xml_escaped(out, &v.to_display_string(), true);
            out.push('"');
        }
    }
    let text = rec.get("text").map(|t| t.to_display_string());
    let children = match rec.get("children") {
        Some(Value::List(items)) => Some(items),
        _ => None,
    };
    if text.is_none() && children.is_none() {
        out.push_str("/>");
        return;
    }
    out.push('>');
    if let Some(t) = text {
        write_xml_escaped(out, &t, false);
    }
    if let Some(items) = children {
        for c in items {
            render_xml_node(c, out);
        }
    }
    out.push_str("</");
    out.push_str(&tag);
    out.push('>');
}

fn write_xml_escaped(out: &mut String, text: &str, attribute: bool) {
    let mut start = 0;
    for (index, byte) in text.bytes().enumerate() {
        let escaped = match byte {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            b'\r' => "&#13;",
            b'\n' if attribute => "&#10;",
            b'\t' if attribute => "&#9;",
            _ => continue,
        };
        // Matched bytes are ASCII, so these offsets are character boundaries.
        out.push_str(&text[start..index]);
        out.push_str(escaped);
        start = index + 1;
    }
    out.push_str(&text[start..]);
}

pub(crate) fn value_from_toml(t: toml::Value) -> Value {
    use toml::Value as T;
    match t {
        T::String(s) => Value::String(s),
        T::Integer(i) => Value::Int(i),
        T::Float(f) => Value::Float(f),
        T::Boolean(b) => Value::Bool(b),
        T::Datetime(d) => Value::String(d.to_string()),
        T::Array(arr) => Value::List(arr.into_iter().map(value_from_toml).collect()),
        T::Table(tbl) => Value::Record(
            tbl.into_iter()
                .map(|(key, value)| (key, value_from_toml(value)))
                .collect(),
        ),
    }
}

// ---------------------------------------------------------------------------
// Phase 5d — structured `ls` and `ps`
// ---------------------------------------------------------------------------

fn vb_ls(
    _input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    use std::fs;
    let path = args.first().map(|s| s.as_str()).unwrap_or(".");
    let cwd = std::path::PathBuf::from(path);
    let entries = match fs::read_dir(&cwd) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("ls: {}: {}", path, e);
            return Err(1);
        }
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let md = match entry.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        let kind = if md.is_dir() {
            "dir"
        } else if md.is_symlink() {
            "link"
        } else {
            "file"
        };
        let size = md.len() as i64;
        let modified = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let mut rec = IndexMap::new();
        rec.insert("name".to_string(), Value::String(name));
        rec.insert("type".to_string(), Value::String(kind.to_string()));
        rec.insert("size".to_string(), Value::Int(size));
        rec.insert("modified".to_string(), Value::Int(modified));
        out.push(Value::Record(rec));
    }
    out.sort_by(|a, b| {
        a.get("name")
            .map(|v| v.to_display_string())
            .cmp(&b.get("name").map(|v| v.to_display_string()))
    });
    Ok(PipelineData::Values(out))
}

fn vb_ps(
    _input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    use std::fs;
    let mut out = Vec::new();
    let entries = match fs::read_dir("/proc") {
        Ok(e) => e,
        Err(e) => {
            eprintln!("ps: /proc: {}", e);
            return Err(1);
        }
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let pid_str = name.to_string_lossy();
        let pid: i64 = match pid_str.parse() {
            Ok(p) => p,
            Err(_) => continue,
        };
        let stat_path = entry.path().join("stat");
        let stat = match fs::read_to_string(&stat_path) {
            Ok(s) => s,
            Err(_) => continue,
        };
        // /proc/<pid>/stat: pid (comm) state ppid ...
        // comm can contain spaces & parens; find last ')' to split safely.
        let close = match stat.rfind(')') {
            Some(i) => i,
            None => continue,
        };
        let comm = &stat[stat.find('(').map(|i| i + 1).unwrap_or(0)..close];
        let rest: Vec<&str> = stat[close + 2..].split_whitespace().collect();
        if rest.len() < 2 {
            continue;
        }
        let state_ch = rest[0].to_string();
        let ppid: i64 = rest[1].parse().unwrap_or(0);
        let cmdline = fs::read_to_string(entry.path().join("cmdline"))
            .ok()
            .map(|s| s.replace('\0', " ").trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| comm.to_string());
        let mut rec = IndexMap::new();
        rec.insert("pid".to_string(), Value::Int(pid));
        rec.insert("ppid".to_string(), Value::Int(ppid));
        rec.insert("state".to_string(), Value::String(state_ch));
        rec.insert("name".to_string(), Value::String(comm.to_string()));
        rec.insert("cmd".to_string(), Value::String(cmdline));
        out.push(Value::Record(rec));
    }
    out.sort_by_key(|v| {
        v.get("pid")
            .and_then(|x| x.as_f64())
            .map(|f| f as i64)
            .unwrap_or(0)
    });
    Ok(PipelineData::Values(out))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Resolve a closure reference: either the inline-expansion sentinel
/// `\x01jsh-closure:<idx>\x02` or a let-bound `Value::Closure`.
fn lookup_closure(arg: Option<&String>, state: &ShellState) -> Option<Arc<ClosureData>> {
    let a = arg?;
    if let Some(rest) = a
        .strip_prefix('\u{01}')
        .and_then(|s| s.strip_suffix('\u{02}'))
    {
        if let Some(idx) = rest
            .strip_prefix("jsh-closure:")
            .and_then(|s| s.parse::<usize>().ok())
        {
            return state.inline_closures.get(idx).cloned();
        }
    }
    if let Some(Value::Closure(c)) = state.let_vars.get(a) {
        return Some(c.clone());
    }
    None
}

// ---------------------------------------------------------------------------
// Phase 6a — `open` / `save` (file I/O bridges to converters)
// ---------------------------------------------------------------------------

pub(crate) fn detect_format(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".json") {
        "json"
    } else if lower.ends_with(".ndjson") || lower.ends_with(".jsonl") {
        "ndjson"
    } else if lower.ends_with(".yaml") || lower.ends_with(".yml") {
        "yaml"
    } else if lower.ends_with(".toml") {
        "toml"
    } else if lower.ends_with(".xml") {
        "xml"
    } else if lower.ends_with(".csv") {
        "csv"
    } else if lower.ends_with(".txt") || lower.ends_with(".md") || lower.ends_with(".log") {
        "text"
    } else {
        "raw"
    }
}

pub(crate) fn open_operand(args: &[String]) -> Option<(&str, bool)> {
    match args {
        [path] if path != "--" && path != "--raw" => Some((path, false)),
        [flag, path] if flag == "--raw" => Some((path, true)),
        [flag, path] if flag == "--" => Some((path, false)),
        [raw, end, path] if raw == "--raw" && end == "--" => Some((path, true)),
        _ => None,
    }
}

fn vb_open(
    _input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let Some((path, raw)) = open_operand(args) else {
        eprintln!("open: expected [--raw] [--] FILE");
        return Err(2);
    };
    let fmt = if raw { "raw" } else { detect_format(path) };
    if fmt == "ndjson" {
        return readers::ndjson_file("open", path, true);
    }
    let bytes = read_document("open", path)?;
    let input = PipelineData::Bytes(bytes);
    match fmt {
        "json" => vb_from_json(input, &[], state),
        "yaml" => vb_from_yaml(input, &[], state),
        "toml" => vb_from_toml(input, &[], state),
        "xml" => vb_from_xml(input, &[], state),
        "csv" => vb_from_csv(input, &[], state),
        // Plain text: surface as a single String value so it can be piped to
        // `lines` / `parse` / `str ...` in Phase 6b.
        "text" => {
            let s = match input {
                PipelineData::Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
                _ => String::new(),
            };
            Ok(PipelineData::Values(vec![Value::String(s)]))
        }
        // Unknown extension: passthrough bytes — external commands keep working.
        _ => Ok(input),
    }
}

// ---------------------------------------------------------------------------
// Phase 6b — text → structured bridges
// ---------------------------------------------------------------------------

fn input_as_string(input: PipelineData) -> Result<String, i32> {
    let input = match input.materialize_deferred_values()? {
        PipelineData::Stream(it) => PipelineData::Values(it.collect()),
        other => other,
    };
    match input {
        PipelineData::Empty => Ok(String::new()),
        PipelineData::Bytes(b) => Ok(String::from_utf8_lossy(&b).into_owned()),
        PipelineData::Values(vs) => {
            if vs.len() == 1 {
                if let Value::String(s) = &vs[0] {
                    return Ok(s.clone());
                }
            }
            let mut s = String::new();
            for (i, v) in vs.iter().enumerate() {
                if i > 0 {
                    s.push('\n');
                }
                s.push_str(&v.to_display_string());
            }
            Ok(s)
        }
        PipelineData::Stream(_) | PipelineData::DeferredValues(_) => {
            unreachable!("normalized above")
        }
    }
}

// ---------------------------------------------------------------------------
// Phase 6c — table / record operators (`get`, `update`, `insert`, `reject`,
// `wrap`, `flatten`)
// ---------------------------------------------------------------------------

pub(crate) fn parse_cell_path(s: &str) -> Vec<PathSeg> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_bracket = false;
    let flush = |cur: &mut String, out: &mut Vec<PathSeg>| {
        if cur.is_empty() {
            return;
        }
        // Bare integer segment → Index (nushell-style `0.a.b`).
        if let Ok(n) = cur.parse::<i64>() {
            out.push(PathSeg::Index(n));
        } else {
            out.push(PathSeg::Field(std::mem::take(cur)));
        }
        cur.clear();
    };
    for c in s.chars() {
        match c {
            '.' if !in_bracket => flush(&mut cur, &mut out),
            '[' => {
                flush(&mut cur, &mut out);
                in_bracket = true;
            }
            ']' => {
                if in_bracket {
                    if let Ok(n) = cur.parse::<i64>() {
                        out.push(PathSeg::Index(n));
                    }
                    cur.clear();
                    in_bracket = false;
                }
            }
            _ => cur.push(c),
        }
    }
    flush(&mut cur, &mut out);
    out
}

pub(crate) fn get_arguments(args: &[String]) -> Option<(&str, bool)> {
    let mut ignore = false;
    let mut path_arg = None;
    let mut options = true;
    for a in args {
        match a.as_str() {
            "--" if options => options = false,
            "-i" | "--ignore-errors" | "--optional" if options => ignore = true,
            path if path_arg.is_none() => path_arg = Some(path),
            _ => return None,
        }
    }
    Some((path_arg?, ignore))
}

pub(crate) fn get_index(args: &[String]) -> Option<i64> {
    let (path, _) = get_arguments(args)?;
    match parse_cell_path(path).first()? {
        PathSeg::Index(i) => Some(*i),
        _ => None,
    }
}

fn vb_get(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let Some((path_str, ignore)) = get_arguments(args) else {
        eprintln!("get: expected one cell-path");
        return Err(1);
    };
    let path = parse_cell_path(path_str);
    if let PipelineData::Stream(values) = input {
        let mode = if ignore {
            GetMode::Optional
        } else {
            GetMode::Strict
        };
        return Ok(stream_get(values, path, path_str.to_owned(), mode));
    }
    let vs = input.into_values()?;
    // A leading index addresses the pipeline itself. Otherwise a single
    // row is strict, while projecting a column keeps nulls for missing cells.
    let found = match path.split_first() {
        Some((PathSeg::Index(i), rest)) => {
            list_item(&vs, *i).and_then(|row| resolve_cell_path(row, rest))
        }
        _ if vs.len() == 1 => resolve_cell_path(&vs[0], &path),
        _ => {
            let out = vs
                .into_iter()
                .map(|row| {
                    resolve_cell_path(&row, &path)
                        .cloned()
                        .unwrap_or(Value::Null)
                })
                .collect();
            return Ok(PipelineData::Values(out));
        }
    };
    if let Some(value) = found {
        return Ok(PipelineData::Values(vec![value.clone()]));
    }
    if ignore {
        return Ok(PipelineData::Values(vec![Value::Null]));
    }

    let msg = missing_path(&vs, &path, path_str);
    eprintln!("{msg}");
    state.set_error(msg, 1);
    Err(1)
}

fn missing_path(rows: &[Value], path: &[PathSeg], path_str: &str) -> String {
    // Suggest only the first field, even for a path starting with an index.
    let first_key = path.iter().find_map(|seg| match seg {
        PathSeg::Field(s) => Some(s.as_str()),
        _ => None,
    });
    let suggestion = first_key.and_then(|typed| {
        let keys = record_keys_from_input(rows);
        closest_match(typed, keys.iter().map(String::as_str))
    });
    match suggestion {
        Some(key) => format!("get: path '{path_str}' not found, did you mean '{key}'?"),
        None => format!("get: path '{path_str}' not found"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GetMode {
    Strict,
    Optional,
    /// One original record followed by already-projected cells.
    FirstRecord,
}

/// Check the first row at the get stage so that any error belongs to get.
pub(crate) fn projected_get(input: PipelineData, args: &[String]) -> Result<PipelineData, i32> {
    let PipelineData::Stream(values) = input else {
        unreachable!("projected reader returns a stream")
    };
    let (name, _) = get_arguments(args).ok_or(1)?;
    Ok(stream_get(
        values,
        parse_cell_path(name),
        name.to_owned(),
        GetMode::FirstRecord,
    ))
}

fn stream_get(
    mut values: ValueStream,
    path: Vec<PathSeg>,
    name: String,
    mode: GetMode,
) -> PipelineData {
    if let Some(PathSeg::Index(i)) = path.first() {
        let index = *i;
        // An indexed lookup has at most one result. Preserve ordinary scalar
        // rendering, while allowing an immediate take 0 to skip it entirely.
        let result = std::iter::once_with(move || {
            let row = if index < 0 {
                let n = usize::try_from(index.unsigned_abs()).unwrap_or(usize::MAX);
                let mut tail = last_rows(values, n);
                if tail.len() == n {
                    tail.pop_front()
                } else {
                    None
                }
            } else {
                values.nth(usize::try_from(index).unwrap_or(usize::MAX))
            };
            crate::pipeline_data::check_stream_completion().ok()?;
            if let Some(value) = row
                .as_ref()
                .and_then(|row| resolve_cell_path(row, &path[1..]))
            {
                return Some(value.clone());
            }
            if mode == GetMode::Optional {
                return Some(Value::Null);
            }
            crate::pipeline_data::record_stream_failure(missing_path(row.as_slice(), &path, &name));
            None
        });
        return PipelineData::DeferredValues(Box::new(result.flatten()));
    }

    // One missing field on a singleton is an error. For a table it is a
    // null cell. Only a missing first field needs to inspect a second row.
    let mut rows = values.peekable();
    let mut first = true;
    PipelineData::Stream(Box::new(
        std::iter::from_fn(move || {
            let row = rows.next()?;
            let initial = std::mem::take(&mut first);
            if mode == GetMode::FirstRecord && !initial {
                return Some(row);
            }
            if let Some(cell) = resolve_cell_path(&row, &path) {
                return Some(cell.clone());
            }
            if initial && mode != GetMode::Optional && rows.peek().is_none() {
                // Cancellation or a failed lookahead cannot establish that
                // the row is a singleton. Preserve the source's outcome.
                crate::pipeline_data::check_stream_completion().ok()?;
                crate::pipeline_data::record_stream_failure(missing_path(
                    std::slice::from_ref(&row),
                    &path,
                    &name,
                ));
                return None;
            }
            Some(Value::Null)
        })
        .fuse(),
    ))
}

/// Evaluate against the original record. In particular a conflicting
/// insert must not run a shell closure that could have side effects.
fn edit_column(
    row: &mut Value,
    column: &str,
    insert_only: bool,
    streaming: bool,
    evaluate: impl FnOnce(&Value) -> Result<Value, i32>,
) -> Result<(), i32> {
    if !row.is_record() {
        return Ok(());
    }
    if insert_only && row.get(column).is_some() {
        let message = format!("insert: column '{column}' already exists");
        if streaming {
            crate::pipeline_data::record_stream_failure(message);
        } else {
            eprintln!("{message}");
        }
        return Err(1);
    }
    let value = evaluate(row)?;
    if let Value::Record(record) = row {
        record.insert(column.to_owned(), value);
    }
    Ok(())
}

fn set_column(
    command: &str,
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let [column, argument] = args else {
        eprintln!("{command}: expected a column and a value or closure");
        return Err(1);
    };
    let insert_only = command == "insert";
    enum Change {
        Literal(Value),
        Expression(Arc<ClosureData>, crate::closure_expr::CompiledExpr),
    }
    let change = match lookup_closure(Some(argument), state) {
        None => Change::Literal(parse_literal_value(argument)),
        Some(closure) => {
            let Ok(Some(expression)) = crate::closure_expr::compile(&closure.body_src) else {
                // A shell body runs eagerly in the foreground with the
                // original bindings, even in front of a prefix consumer.
                let mut rows = input.into_values()?;
                state.last_error = None;
                for row in &mut rows {
                    edit_column(row, column, insert_only, false, |row| {
                        crate::executor::apply_closure(&closure, std::slice::from_ref(row), state)
                            .inspect_err(|_| report_closure_failure(state))
                    })?;
                }
                return Ok(PipelineData::Values(rows));
            };
            Change::Expression(closure, expression)
        }
    };
    let column = column.clone();
    let streaming = input.is_stream();
    let edit = move |mut row: Value| {
        if let Some(status) = crate::signal::pending_status() {
            return Err(status);
        }
        edit_column(
            &mut row,
            &column,
            insert_only,
            streaming,
            |row| match &change {
                Change::Literal(value) => Ok(value.clone()),
                Change::Expression(closure, expression) => expression
                    .evaluate_with(|name| closure.lookup(std::slice::from_ref(row), name))
                    .map_err(|message| {
                        crate::pipeline_data::record_stream_failure(message);
                        1
                    }),
            },
        )?;
        Ok(row)
    };
    match input {
        PipelineData::Stream(values) => Ok(PipelineData::Stream(Box::new(
            values.map_while(move |row| edit(row).ok()).fuse(),
        ))),
        other => other
            .into_values()?
            .into_iter()
            .map(edit)
            .collect::<Result<_, _>>()
            .map(PipelineData::Values),
    }
}

fn parse_literal_value(s: &str) -> Value {
    if let Ok(n) = s.parse::<i64>() {
        return Value::Int(n);
    }
    if let Ok(f) = s.parse::<f64>() {
        return Value::Float(f);
    }
    match s {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        "null" => Value::Null,
        _ => Value::String(s.to_string()),
    }
}

fn vb_reject(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    if args.is_empty() {
        eprintln!("reject: missing column names");
        return Err(1);
    }
    let columns = args.to_vec();
    let mut removed = Vec::new();
    input.map_values(move |mut row| {
        let Value::Record(record) = &mut row else {
            return row;
        };
        let mut hits = columns.iter().filter_map(|name| record.get_index_of(name));
        let Some(first) = hits.next() else {
            return row;
        };
        let Some(second) = hits.find(|&index| index != first) else {
            record.shift_remove_index(first);
            return row;
        };

        // Repeated shift_remove would move and reindex the tail for each
        // hit. Mark original positions and compact once, in insertion order.
        // Reuse the scratch buffer across rows, even when their schemas differ.
        removed.clear();
        removed.resize(record.len(), false);
        removed[first] = true;
        removed[second] = true;
        for index in hits {
            removed[index] = true;
        }
        let mut flags = removed.iter();
        record.retain(|_, _| !*flags.next().unwrap());
        row
    })
}

fn vb_wrap(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let col = match args.first() {
        Some(c) => c.clone(),
        None => {
            eprintln!("wrap: missing column name");
            return Err(1);
        }
    };
    input.map_values(move |value| wrap_value(&col, value))
}

fn wrap_value(column: &str, value: Value) -> Value {
    let mut record = IndexMap::new();
    record.insert(column.to_owned(), value);
    Value::Record(record)
}

fn vb_flatten(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let is_stream = input.is_stream();
    let values = input.into_value_iter()?.flat_map(|value| {
        let (items, scalar) = match value {
            Value::List(items) => (items, None),
            other => (Vec::new(), Some(other)),
        };
        items.into_iter().chain(scalar)
    });
    if is_stream {
        Ok(PipelineData::Stream(Box::new(values)))
    } else {
        Ok(PipelineData::Values(values.collect()))
    }
}

// ---------------------------------------------------------------------------
// Phase 6d — type conversions and ranges
// ---------------------------------------------------------------------------

fn vb_into(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let target = match args.first().map(|s| s.as_str()) {
        Some(t) => t,
        None => {
            eprintln!("into: missing type (int|float|string|bool)");
            return Err(1);
        }
    };
    let col = args.get(1).cloned();
    let target = target.to_owned();
    let convert = move |v: &Value| -> Value {
        match target.as_str() {
            "int" => match v {
                Value::Int(n) => Value::Int(*n),
                Value::Float(f) => Value::Int(*f as i64),
                Value::Bool(b) => Value::Int(if *b { 1 } else { 0 }),
                Value::String(s) => s
                    .trim()
                    .parse::<i64>()
                    .ok()
                    .or_else(|| s.trim().parse::<f64>().ok().map(|f| f as i64))
                    .map(Value::Int)
                    .unwrap_or(Value::Null),
                _ => Value::Null,
            },
            "float" => match v {
                Value::Int(n) => Value::Float(*n as f64),
                Value::Float(f) => Value::Float(*f),
                Value::String(s) => s
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .map(Value::Float)
                    .unwrap_or(Value::Null),
                _ => Value::Null,
            },
            "string" => Value::String(v.to_display_string()),
            "bool" => match v {
                Value::Bool(b) => Value::Bool(*b),
                Value::Int(n) => Value::Bool(*n != 0),
                Value::Float(f) => Value::Bool(*f != 0.0),
                Value::String(s) => Value::Bool(!s.is_empty() && s != "false" && s != "0"),
                Value::Null => Value::Bool(false),
                _ => Value::Bool(true),
            },
            _ => v.clone(),
        }
    };
    input.map_values(move |mut v| {
        if let (Some(c), Value::Record(r)) = (&col, &mut v) {
            if let Some(cell) = r.get_mut(c) {
                *cell = convert(cell);
            }
            v
        } else {
            convert(&v)
        }
    })
}

fn vb_range(
    _input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    Ok(PipelineData::Stream(Box::new(
        range_bounds(args)?.map(Value::Int),
    )))
}

pub(crate) fn range_bounds(args: &[String]) -> Result<std::ops::RangeInclusive<i64>, i32> {
    let spec = match args.first() {
        Some(s) => s,
        None => {
            eprintln!("range: usage `range N..M` (inclusive) or `range 'N..<M'` (exclusive)");
            return Err(1);
        }
    };
    let (lo, hi, inclusive) = if let Some((a, b)) = spec.split_once("..<") {
        (a.parse::<i64>().ok(), b.parse::<i64>().ok(), false)
    } else if let Some((a, b)) = spec.split_once("..") {
        (a.parse::<i64>().ok(), b.parse::<i64>().ok(), true)
    } else {
        eprintln!("range: bad spec '{}'", spec);
        return Err(1);
    };
    let (lo, hi) = match (lo, hi) {
        (Some(a), Some(b)) => (a, b),
        _ => {
            eprintln!("range: bounds must be integers");
            return Err(1);
        }
    };
    // Use one replayable iterator for both forms. Subtract only when an
    // exclusive range contains values, so i64::MIN is also a valid bound.
    if inclusive {
        Ok(lo..=hi)
    } else if lo < hi {
        Ok(lo..=(hi - 1))
    } else {
        Ok(std::ops::RangeInclusive::new(1, 0))
    }
}

// ---------------------------------------------------------------------------
// Phase 7a — iteration combinators
// ---------------------------------------------------------------------------

fn vb_reduce(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    // Forms: `reduce {|acc, it| ...}` (no init; first element is acc)
    //        `reduce -i <init> {|acc, it| ...}` (with literal initial value)
    let (init, closure_arg) = if args.first().map(|s| s.as_str()) == Some("-i") {
        if args.len() < 3 {
            eprintln!("reduce: usage `reduce [-i <init>] {{|acc, it| ...}}`");
            return Err(1);
        }
        (Some(parse_literal_value(&args[1])), Some(&args[2]))
    } else {
        (None, args.first())
    };
    let closure = match lookup_closure(closure_arg, state) {
        Some(c) => c,
        None => {
            eprintln!("reduce: missing closure");
            return Err(1);
        }
    };
    let mut iter = input.into_value_iter()?;
    let mut acc = match init {
        Some(v) => v,
        None => match iter.next() {
            Some(v) => v,
            None => return Ok(PipelineData::Values(vec![Value::Null])),
        },
    };
    for it in iter {
        acc = crate::executor::apply_closure(&closure, &[acc, it], state)?;
    }
    Ok(PipelineData::Values(vec![acc]))
}

fn vb_take(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    input.take_prefix(parse_row_count("take", args)?)
}

fn vb_skip(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let n = parse_row_count("skip", args)?;
    if input.is_stream() {
        return Ok(PipelineData::Stream(Box::new(
            input.into_value_iter()?.skip(n),
        )));
    }
    let vs = input.into_values()?;
    Ok(PipelineData::Values(vs.into_iter().skip(n).collect()))
}

fn vb_enumerate(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let mut index = 0usize;
    input.map_values(move |item| {
        let mut record = IndexMap::new();
        record.insert("index".to_string(), Value::Int(index as i64));
        record.insert("item".to_string(), item);
        index += 1;
        Value::Record(record)
    })
}

fn zip_list(arg: &str) -> Option<Vec<serde_json::Value>> {
    if !arg.trim_start().starts_with('[') {
        return None;
    }
    match serde_json::from_str(arg).ok()? {
        serde_json::Value::Array(items) => Some(items),
        _ => None,
    }
}

fn vb_zip(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    // `zip <json-list>` — pair pipeline values with values from a literal JSON list.
    let other_arg = match args.first() {
        Some(s) => s,
        None => {
            eprintln!("zip: missing other list (JSON literal)");
            return Err(1);
        }
    };
    let Some(other) = zip_list(other_arg) else {
        eprintln!("zip: argument must be a JSON list");
        return Err(1);
    };
    pair_literal_rows(input, other, |left, right| Value::List(vec![left, right]))
}

fn pair_literal_rows(
    input: PipelineData,
    other: Vec<serde_json::Value>,
    pair: fn(Value, Value) -> Value,
) -> Result<PipelineData, i32> {
    let streaming = matches!(
        &input,
        PipelineData::Stream(_) | PipelineData::DeferredValues(_)
    );
    let values = input.into_prefix_iter()?;
    // Drive the pairing with the finite literal so reaching its end never
    // requests another value from the upstream stream.
    let out = other
        .into_iter()
        .zip(values)
        .map(move |(right, left)| pair(left, Value::from_json(right)));
    if streaming {
        Ok(PipelineData::DeferredValues(Box::new(out)))
    } else {
        Ok(PipelineData::Values(out.collect()))
    }
}

// ---------------------------------------------------------------------------
// Phase 7b — record/table shaping
// ---------------------------------------------------------------------------

// A missing first row behaves like null. A failed read must never be
// reported as a successful empty projection, even for deferred zip/merge.
fn first_row(input: PipelineData) -> Result<Value, i32> {
    let first = input.into_prefix_iter()?.next();
    crate::pipeline_data::check_stream_completion()?;
    Ok(first.unwrap_or(Value::Null))
}

fn row_columns(first: Value) -> Vec<Value> {
    match first {
        Value::Record(m) => m.into_keys().map(Value::String).collect(),
        _ => Vec::new(),
    }
}

fn row_values(first: Value) -> Vec<Value> {
    match first {
        Value::Record(m) => m.into_values().collect(),
        Value::List(xs) => xs,
        other => vec![other],
    }
}

fn vb_columns(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    Ok(PipelineData::Values(row_columns(first_row(input)?)))
}

fn vb_values(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    Ok(PipelineData::Values(row_values(first_row(input)?)))
}

fn vb_rename(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    if args.len() < 2 {
        eprintln!("rename: usage `rename <old> <new>`");
        return Err(1);
    }
    let old = args[0].clone();
    let new = args[1].clone();
    input.map_values(move |mut row| {
        if let Value::Record(fields) = &mut row {
            if let Some(from) = fields.get_index_of(&old) {
                if let Err((to, _)) = fields.replace_index(from, new.clone()) {
                    // Preserve the original collect semantics on a collision:
                    // the first occurrence sets the position, the last the value.
                    let (_, value) = fields.shift_remove_index(from).unwrap();
                    if from < to {
                        fields.move_index(to - 1, from);
                    } else {
                        fields[to] = value;
                    }
                }
            }
        }
        row
    })
}

fn vb_move(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    // `move <col> --before <other>` or `move <col> --after <other>`
    if args.len() < 3 {
        eprintln!("move: usage `move <col> --before|--after <other>`");
        return Err(1);
    }
    let col = args[0].clone();
    let anchor = args[2].clone();
    let after = match args[1].as_str() {
        "--before" => false,
        "--after" => true,
        _ => {
            eprintln!("move: expected --before or --after");
            return Err(1);
        }
    };
    input.map_values(move |mut v| {
        if let Value::Record(m) = &mut v {
            if let Some(from) = m.get_index_of(&col) {
                // Account for the anchor shifting left if the source precedes
                // it. A missing anchor still means the end of the record.
                let to = match m.get_index_of(&anchor) {
                    Some(i) if i == from => from,
                    Some(i) => i - usize::from(from < i) + usize::from(after),
                    None => m.len() - 1,
                };
                m.move_index(from, to);
            }
        }
        v
    })
}

fn vb_merge(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    // `merge <json-record-or-table>` — per-row merge for table inputs;
    // for a single record input, merge the literal record into it.
    let other_arg = match args.first() {
        Some(s) => s,
        None => {
            eprintln!("merge: missing other (JSON record or table)");
            return Err(1);
        }
    };
    let other_json: serde_json::Value = match serde_json::from_str(other_arg) {
        Ok(v) => v,
        Err(_) => {
            eprintln!("merge: argument must be JSON");
            return Err(1);
        }
    };
    if let serde_json::Value::Array(rows) = other_json {
        return pair_literal_rows(input, rows, |mut left, right| {
            if let (Value::Record(target), Value::Record(fields)) = (&mut left, right) {
                target.extend(fields);
            }
            left
        });
    }

    // Broadcast one record without materializing the input. Deferred values
    // retain the native table rendering when there is no prefix consumer.
    let other = Value::from_json(other_json);
    let merge = move |mut row: Value| {
        if let (Value::Record(target), Value::Record(fields)) = (&mut row, &other) {
            for (key, value) in fields {
                target.insert(key.clone(), value.clone());
            }
        }
        row
    };
    match input {
        PipelineData::Stream(rows) | PipelineData::DeferredValues(rows) => {
            Ok(PipelineData::DeferredValues(Box::new(rows.map(merge))))
        }
        other => other.map_values(merge),
    }
}

fn vb_compact(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    // Without args: drop records containing any Null value, and drop Null elements
    // from lists. With column args: drop records where any named column is Null/missing.
    let columns = args.to_vec();
    input.filter_values(move |value| match value {
        Value::Null => false,
        Value::Record(record) => {
            if columns.is_empty() {
                record.values().all(|value| !matches!(value, Value::Null))
            } else {
                columns.iter().all(|column| {
                    matches!(record.get(column), Some(value) if !matches!(value, Value::Null))
                })
            }
        }
        _ => true,
    })
}

// ---------------------------------------------------------------------------
// Phase 7c — predicates / reflection
// ---------------------------------------------------------------------------

fn vb_any(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let closure = match lookup_closure(args.first(), state) {
        Some(c) => c,
        None => {
            eprintln!("any: usage `any {{|r| ...}}`");
            return Err(1);
        }
    };
    for v in input.into_value_iter()? {
        let r = crate::executor::apply_closure(&closure, std::slice::from_ref(&v), state)?;
        if r.is_truthy() {
            return Ok(PipelineData::Values(vec![Value::Bool(true)]));
        }
    }
    Ok(PipelineData::Values(vec![Value::Bool(false)]))
}

fn vb_all(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let closure = match lookup_closure(args.first(), state) {
        Some(c) => c,
        None => {
            eprintln!("all: usage `all {{|r| ...}}`");
            return Err(1);
        }
    };
    for v in input.into_value_iter()? {
        let r = crate::executor::apply_closure(&closure, std::slice::from_ref(&v), state)?;
        if !r.is_truthy() {
            return Ok(PipelineData::Values(vec![Value::Bool(false)]));
        }
    }
    Ok(PipelineData::Values(vec![Value::Bool(true)]))
}

fn vb_is_empty(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let mut values = input.into_value_iter()?;
    let empty = match values.next() {
        None => true,
        Some(value) => {
            let empty_value = match value {
                Value::Null => true,
                Value::String(s) => s.is_empty(),
                Value::List(x) => x.is_empty(),
                Value::Record(m) => m.is_empty(),
                Value::Binary(b) => b.is_empty(),
                _ => false,
            };
            // A nonempty first value already decides the result. For an empty
            // value, only one lookahead is needed: multi-value input is nonempty
            // even when every individual row is Null or an empty container.
            empty_value && values.next().is_none()
        }
    };
    Ok(PipelineData::Values(vec![Value::Bool(empty)]))
}

fn vb_describe(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let vs = input.into_values()?;
    // The pipeline model unwraps top-level JSON arrays into multiple Values, so
    // `[{"a":1}]` and `{"a":1}` both arrive here as `[Record]`. Disambiguate by
    // size: multi-value pipelines are list/table; single-value reports its own
    // type; empty is "nothing".
    let name = if vs.is_empty() {
        "nothing".to_string()
    } else if vs.iter().all(|x| matches!(x, Value::Record(_))) {
        "table".to_string()
    } else if vs.len() == 1 {
        match &vs[0] {
            Value::Null => "nothing",
            Value::Bool(_) => "bool",
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::String(_) => "string",
            Value::Binary(_) => "binary",
            Value::Closure(_) => "closure",
            Value::List(items) => {
                if !items.is_empty() && items.iter().all(|x| matches!(x, Value::Record(_))) {
                    "table"
                } else {
                    "list"
                }
            }
            Value::Record(_) => "record",
        }
        .to_string()
    } else {
        "list".to_string()
    };
    Ok(PipelineData::Values(vec![Value::String(name)]))
}

// ---------------------------------------------------------------------------
// Phase 7d — path / date
// ---------------------------------------------------------------------------

fn vb_path(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let sub = match args.first().map(|s| s.as_str()) {
        Some(s) => s,
        None => {
            eprintln!("path: usage `path <join|basename|dirname|parse|exists> ...`");
            return Err(1);
        }
    };
    let rest = &args[1..];
    // Helper: derive the input string(s) — either from rest args or from pipeline.
    let from_input_or_args =
        |input: PipelineData, fallback: &[String]| -> Result<Vec<String>, i32> {
            if !fallback.is_empty() {
                return Ok(fallback.to_vec());
            }
            let vs = input.into_values()?;
            Ok(vs.into_iter().map(|v| v.to_display_string()).collect())
        };
    match sub {
        "join" => {
            // `path join a b c` → "a/b/c"
            let pieces: Vec<String> = if !rest.is_empty() {
                rest.to_vec()
            } else {
                let vs = input.into_values()?;
                vs.into_iter().map(|v| v.to_display_string()).collect()
            };
            let mut p = std::path::PathBuf::new();
            for piece in &pieces {
                p.push(piece);
            }
            Ok(PipelineData::Values(vec![Value::String(
                p.to_string_lossy().to_string(),
            )]))
        }
        "basename" => {
            let inputs = from_input_or_args(input, rest)?;
            let out: Vec<Value> = inputs
                .into_iter()
                .map(|s| {
                    let p = std::path::Path::new(&s);
                    Value::String(
                        p.file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default(),
                    )
                })
                .collect();
            Ok(PipelineData::Values(out))
        }
        "dirname" => {
            let inputs = from_input_or_args(input, rest)?;
            let out: Vec<Value> = inputs
                .into_iter()
                .map(|s| {
                    let p = std::path::Path::new(&s);
                    Value::String(
                        p.parent()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_default(),
                    )
                })
                .collect();
            Ok(PipelineData::Values(out))
        }
        "exists" => {
            let inputs = from_input_or_args(input, rest)?;
            let out: Vec<Value> = inputs
                .into_iter()
                .map(|s| Value::Bool(std::path::Path::new(&s).exists()))
                .collect();
            Ok(PipelineData::Values(out))
        }
        "parse" => {
            let inputs = from_input_or_args(input, rest)?;
            let out: Vec<Value> = inputs
                .into_iter()
                .map(|s| {
                    let p = std::path::Path::new(&s);
                    let mut r = IndexMap::new();
                    r.insert(
                        "parent".to_string(),
                        Value::String(
                            p.parent()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default(),
                        ),
                    );
                    r.insert(
                        "stem".to_string(),
                        Value::String(
                            p.file_stem()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default(),
                        ),
                    );
                    r.insert(
                        "extension".to_string(),
                        Value::String(
                            p.extension()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default(),
                        ),
                    );
                    Value::Record(r)
                })
                .collect();
            Ok(PipelineData::Values(out))
        }
        _ => {
            eprintln!("path: unknown subcommand '{}'", sub);
            Err(1)
        }
    }
}

fn vb_date(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let sub = match args.first().map(|s| s.as_str()) {
        Some(s) => s,
        None => {
            eprintln!("date: usage `date now | date format <fmt>`");
            return Err(1);
        }
    };
    match sub {
        "now" => {
            // RFC3339 timestamp of "now" (UTC), no external chrono dependency.
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(|_| 1_i32)?;
            let secs = now.as_secs() as i64;
            let nanos = now.subsec_nanos();
            Ok(PipelineData::Values(vec![Value::String(format_rfc3339(
                secs, nanos,
            ))]))
        }
        "format" => {
            // `date format <fmt>` — accepts a few simple specifiers on UTC now or
            // on the input string (which must be an integer epoch second).
            let fmt = args
                .get(1)
                .map(|s| s.as_str())
                .unwrap_or("%Y-%m-%d %H:%M:%S");
            // Determine the source seconds: pipeline if non-empty, else now.
            let inputs = input.into_values().unwrap_or_default();
            let secs_list: Vec<i64> = if inputs.is_empty() {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| 1_i32)?;
                vec![now.as_secs() as i64]
            } else {
                inputs
                    .iter()
                    .filter_map(|v| match v {
                        Value::Int(i) => Some(*i),
                        Value::String(s) => s.parse().ok(),
                        _ => None,
                    })
                    .collect()
            };
            let out: Vec<Value> = secs_list
                .into_iter()
                .map(|s| Value::String(format_date(s, fmt)))
                .collect();
            Ok(PipelineData::Values(out))
        }
        _ => {
            eprintln!("date: unknown subcommand '{}'", sub);
            Err(1)
        }
    }
}

// Format seconds-since-epoch as RFC3339 (UTC), no external deps.
fn format_rfc3339(secs: i64, nanos: u32) -> String {
    let (y, mo, d, h, mi, se) = epoch_to_ymdhms(secs);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:09}Z",
        y, mo, d, h, mi, se, nanos
    )
}

fn format_date(secs: i64, fmt: &str) -> String {
    let (y, mo, d, h, mi, se) = epoch_to_ymdhms(secs);
    let mut out = String::with_capacity(fmt.len());
    let mut chars = fmt.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            match chars.next() {
                Some('Y') => out.push_str(&format!("{:04}", y)),
                Some('m') => out.push_str(&format!("{:02}", mo)),
                Some('d') => out.push_str(&format!("{:02}", d)),
                Some('H') => out.push_str(&format!("{:02}", h)),
                Some('M') => out.push_str(&format!("{:02}", mi)),
                Some('S') => out.push_str(&format!("{:02}", se)),
                Some('%') => out.push('%'),
                Some(other) => {
                    out.push('%');
                    out.push(other);
                }
                None => out.push('%'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

// Civil-from-days algorithm (Howard Hinnant). secs is UTC seconds since epoch.
fn epoch_to_ymdhms(secs: i64) -> (i32, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let h = (secs_of_day / 3600) as u32;
    let mi = ((secs_of_day % 3600) / 60) as u32;
    let se = (secs_of_day % 60) as u32;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = (if m <= 2 { y + 1 } else { y }) as i32;
    (y, m, d, h, mi, se)
}

// ---------------------------------------------------------------------------
// Phase 9c — do (execute closure inline)
// ---------------------------------------------------------------------------

fn vb_do(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let closure = match lookup_closure(args.first(), state) {
        Some(c) => c,
        None => {
            eprintln!("do: missing closure argument");
            return Err(1);
        }
    };
    // Closure positional args come from args[1..]. If no extra args are given
    // and the pipeline has input, pass the input as a single value.
    let mut call_args: Vec<Value> = args
        .iter()
        .skip(1)
        .map(|s| Value::String(s.clone()))
        .collect();
    if call_args.is_empty() {
        match input.materialize_deferred_values()? {
            PipelineData::Empty => {}
            PipelineData::Bytes(b) => {
                let s = String::from_utf8_lossy(&b)
                    .trim_end_matches('\n')
                    .to_string();
                if !s.is_empty() {
                    call_args.push(Value::String(s));
                }
            }
            PipelineData::Values(mut vs) => {
                if vs.len() == 1 {
                    call_args.push(vs.remove(0));
                } else if !vs.is_empty() {
                    call_args.push(Value::List(vs));
                }
            }
            PipelineData::Stream(it) | PipelineData::DeferredValues(it) => {
                let mut vs: Vec<Value> = it.collect();
                if vs.len() == 1 {
                    call_args.push(vs.remove(0));
                } else if !vs.is_empty() {
                    call_args.push(Value::List(vs));
                }
            }
        }
    }
    let result = crate::executor::apply_closure(&closure, &call_args, state)?;
    // Spread List results into pipeline values so downstream stages see them
    // element-wise (matches nushell's auto-spread).
    let out = match result {
        Value::List(vs) => PipelineData::Values(vs),
        other => PipelineData::Values(vec![other]),
    };
    Ok(out)
}

// ---------------------------------------------------------------------------
// Phase 10c — table utilities
// ---------------------------------------------------------------------------

/// `default <value> [fields...]` — replace Null with `value`. With fields,
/// fill each missing/Null field on Record inputs; without fields, replace
/// Null pipeline values directly.
fn vb_default(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let default_str = match args.first() {
        Some(s) => s.clone(),
        None => {
            eprintln!("default: missing value");
            return Err(1);
        }
    };
    let fields = args[1..].to_vec();
    let default_val = coerce_string_to_value(&default_str);
    input.map_values(move |value| match value {
        Value::Record(mut record) if !fields.is_empty() => {
            for field in &fields {
                if record
                    .get(field)
                    .is_none_or(|value| matches!(value, Value::Null))
                {
                    record.insert(field.clone(), default_val.clone());
                }
            }
            Value::Record(record)
        }
        Value::Null if fields.is_empty() => default_val.clone(),
        other => other,
    })
}

pub fn coerce_string_to_value(s: &str) -> Value {
    if let Ok(i) = s.parse::<i64>() {
        return Value::Int(i);
    }
    if let Ok(f) = s.parse::<f64>() {
        return Value::Float(f);
    }
    match s {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        "null" => Value::Null,
        _ => Value::String(s.to_string()),
    }
}

/// `transpose` — flip rows/columns. Input: list of records → list of
/// {column, row1, row2, ...} records. With positional names, those replace
/// the default "column"/"row0"/"row1"/... labels.
fn vb_transpose(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    // Move each cell into its column in first-seen order. Keep columns
    // sparse until the entire input is validated, including stream errors.
    let mut columns: IndexMap<String, Vec<(usize, Value)>> = IndexMap::new();
    let mut n_rows = 0;
    for row in input.into_value_iter()? {
        if let Value::Record(fields) = row {
            for (name, value) in fields {
                columns.entry(name).or_default().push((n_rows, value));
            }
        }
        n_rows += 1;
    }
    crate::pipeline_data::check_stream_completion()?;
    if columns.is_empty() {
        return Ok(PipelineData::Values(Vec::new()));
    }
    let header_label = args
        .first()
        .cloned()
        .unwrap_or_else(|| "column".to_string());
    let row_labels: Vec<String> = (0..n_rows)
        .map(|i| {
            args.get(i + 1)
                .cloned()
                .unwrap_or_else(|| format!("row{}", i))
        })
        .collect();
    let mut out = Vec::with_capacity(columns.len());
    for (name, cells) in columns {
        let mut rec = IndexMap::with_capacity(n_rows + 1);
        rec.insert(header_label.clone(), Value::String(name));
        let mut cells = cells.into_iter().peekable();
        for (i, label) in row_labels.iter().enumerate() {
            let value = cells
                .next_if(|(row, _)| *row == i)
                .map_or(Value::Null, |(_, value)| value);
            rec.insert(label.clone(), value);
        }
        out.push(Value::Record(rec));
    }
    Ok(PipelineData::Values(out))
}

/// `shuffle` — random permutation of the input list.
fn vb_shuffle(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let mut vs = input.into_values()?;
    // Lightweight Fisher–Yates with a hash-of-time seed; no external rand
    // dep needed for what is essentially a convenience tool.
    use std::time::{SystemTime, UNIX_EPOCH};
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0) as u64;
    let mut state = seed ^ 0x9E3779B97F4A7C15u64;
    let mut next = || -> u64 {
        // @@KEEPXOJSHIFT@@64
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let n = vs.len();
    for i in (1..n).rev() {
        let j = (next() as usize) % (i + 1);
        vs.swap(i, j);
    }
    Ok(PipelineData::Values(vs))
}

// ---------------------------------------------------------------------------
// Phase 11a — sort / to-csv / chunks / window / split-by
// ---------------------------------------------------------------------------

/// `chunks <size>` — split the pipeline list into fixed-size chunks. The
/// last chunk may be shorter.
fn vb_chunks(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let [size] = args else {
        eprintln!("chunks: expected one positive integer size");
        return Err(1);
    };
    let size = positive_group_size("chunks", "size", size)?;
    let streaming = input.is_stream();
    let mut source = input.into_value_iter()?.fuse();
    let chunks = std::iter::from_fn(move || {
        let first = source.next()?;
        // Grow only for rows that actually arrive. Reserving from the user
        // size (or an infinite iterator's size_hint) could overflow capacity.
        let mut chunk = vec![first];
        for _ in 1..size {
            match source.next() {
                Some(value) => chunk.push(value),
                None => break,
            }
        }
        Some(Value::List(chunk))
    });
    if streaming {
        Ok(PipelineData::Stream(Box::new(chunks)))
    } else {
        Ok(PipelineData::Values(chunks.collect()))
    }
}

fn positive_group_size(command: &str, argument: &str, value: &str) -> Result<usize, i32> {
    value
        .parse::<usize>()
        .ok()
        .filter(|number| *number > 0)
        .ok_or_else(|| {
            eprintln!("{command}: {argument} must be a positive integer");
            1
        })
}

/// `window <size> [--stride N]` — sliding window of `size` over the input.
/// Default stride is 1. The last window is dropped if it would be short.
fn vb_window(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let mut size = None;
    let mut stride = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--stride" | "-s" => {
                if stride.is_some() {
                    eprintln!("window: stride may only be specified once");
                    return Err(1);
                }
                i += 1;
                let Some(value) = args.get(i) else {
                    eprintln!("window: stride requires a positive integer");
                    return Err(1);
                };
                stride = Some(positive_group_size("window", "stride", value)?);
            }
            other => {
                if size.is_some() {
                    eprintln!("window: expected one size and optional --stride N");
                    return Err(1);
                }
                size = Some(positive_group_size("window", "size", other)?);
            }
        }
        i += 1;
    }
    let Some(size) = size else {
        eprintln!("window: expected a positive integer size");
        return Err(1);
    };
    let stride = stride.unwrap_or(1);
    let streaming = input.is_stream();
    let mut source = input.into_value_iter()?.fuse();
    let mut buffer = std::collections::VecDeque::new();
    let mut started = false;
    let mut finished = false;
    let windows = std::iter::from_fn(move || {
        if finished {
            return None;
        }
        if started {
            // When windows do not overlap, skip the intervening input without
            // retaining it. Subtraction avoids overflowing start + size or
            // start + stride for user-supplied usize::MAX boundaries.
            let gap = stride.saturating_sub(size);
            if gap > 0 && source.nth(gap - 1).is_none() {
                finished = true;
                return None;
            }
        }
        started = true;
        while buffer.len() < size {
            match source.next() {
                Some(value) => buffer.push_back(value),
                None => {
                    finished = true;
                    buffer.clear();
                    return None;
                }
            }
        }
        // Move rows that won't recur and clone only the shared suffix.
        // The size is safe to allocate now that a full window has arrived.
        let mut rows = Vec::with_capacity(size);
        rows.extend(buffer.drain(..stride.min(size)));
        rows.extend(buffer.iter().cloned());
        Some(Value::List(rows))
    });
    if streaming {
        Ok(PipelineData::Stream(Box::new(windows)))
    } else {
        Ok(PipelineData::Values(windows.collect()))
    }
}

/// `split-by <field>` — group records by `field` value, producing a Record
/// keyed by group values (vs. group-by which returns key/items records).
/// Useful when downstream needs `$grouped.<key>` access.
fn vb_split_by(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let field = match args.first() {
        Some(f) => f,
        None => {
            eprintln!("split-by: missing field");
            return Err(1);
        }
    };
    let mut groups: IndexMap<String, Vec<Value>> = IndexMap::new();
    for v in input.into_value_iter()? {
        let key = v
            .get(field)
            .map(|fv| fv.to_display_string())
            .unwrap_or_default();
        groups.entry(key).or_default().push(v);
    }
    crate::pipeline_data::check_stream_completion()?;
    let mut rec = IndexMap::new();
    for (k, items) in groups {
        rec.insert(k, Value::List(items));
    }
    Ok(PipelineData::Values(vec![Value::Record(rec)]))
}

// ---------------------------------------------------------------------------
// Phase 11b — encode / decode (base64 / hex), hand-rolled, no extra deps
// ---------------------------------------------------------------------------

fn input_as_bytes(input: PipelineData) -> Result<Vec<u8>, i32> {
    let input = match input.materialize_deferred_values()? {
        PipelineData::Stream(it) => PipelineData::Values(it.collect()),
        other => other,
    };
    Ok(match input {
        PipelineData::Empty => Vec::new(),
        PipelineData::Bytes(b) => {
            // Strip one trailing newline so `echo foo | encode hex` doesn't
            // include the implicit newline from echo. Matches the str-builtin
            // convention adopted in Phase 9b.
            if b.last() == Some(&b'\n') {
                b[..b.len() - 1].to_vec()
            } else {
                b
            }
        }
        PipelineData::Stream(_) | PipelineData::DeferredValues(_) => {
            unreachable!("normalized above")
        }
        PipelineData::Values(vs) => {
            if vs.len() == 1 {
                match &vs[0] {
                    Value::String(s) => s.as_bytes().to_vec(),
                    Value::Binary(b) => b.clone(),
                    other => other.to_display_string().into_bytes(),
                }
            } else {
                vs.iter()
                    .map(|v| v.to_display_string())
                    .collect::<Vec<_>>()
                    .join("\n")
                    .into_bytes()
            }
        }
    })
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, rem) = input.as_chunks::<3>();
    for c in chunks {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32);
        out.push(B64_TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(B64_TABLE[(n & 0x3F) as usize] as char);
    }
    match rem.len() {
        1 => {
            let n = (rem[0] as u32) << 16;
            out.push(B64_TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(B64_TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(B64_TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(B64_TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(B64_TABLE[((n >> 6) & 0x3F) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

fn b64_decode(input: &str) -> Result<Vec<u8>, String> {
    let mut lut = [255u8; 256];
    for (i, &b) in B64_TABLE.iter().enumerate() {
        lut[b as usize] = i as u8;
    }
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    // Strip padding chars; bit-accumulator naturally drops the partial byte.
    let trimmed: &[u8] = clean
        .strip_suffix(b"==")
        .or_else(|| clean.strip_suffix(b"="))
        .unwrap_or(&clean);
    let mut out = Vec::with_capacity(trimmed.len() / 4 * 3);
    let mut buf: u32 = 0;
    let mut bits = 0;
    for &b in trimmed {
        let v = lut[b as usize];
        if v == 255 {
            return Err(format!("invalid base64 char: {}", b as char));
        }
        buf = (buf << 6) | (v as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

fn hex_encode(input: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(input.len() * 2);
    for &b in input {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xF) as usize] as char);
    }
    out
}

fn hex_decode(input: &str) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(2) {
        return Err("odd number of hex digits".into());
    }
    let from_hex = |b: u8| -> Result<u8, String> {
        match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            b'A'..=b'F' => Ok(b - b'A' + 10),
            _ => Err(format!("invalid hex char: {}", b as char)),
        }
    };
    let mut out = Vec::with_capacity(clean.len() / 2);
    for pair in clean.as_chunks::<2>().0 {
        out.push((from_hex(pair[0])? << 4) | from_hex(pair[1])?);
    }
    Ok(out)
}

/// `encode <base64|hex>` — encode pipeline bytes to a string.
fn vb_encode(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let scheme = match args.first().map(|s| s.as_str()) {
        Some(s) => s,
        None => {
            eprintln!("encode: missing scheme (base64|hex)");
            return Err(1);
        }
    };
    let bytes = input_as_bytes(input)?;
    let s = match scheme {
        "base64" | "b64" => b64_encode(&bytes),
        "hex" => hex_encode(&bytes),
        other => {
            eprintln!("encode: unknown scheme '{}'", other);
            return Err(1);
        }
    };
    Ok(PipelineData::Values(vec![Value::String(s)]))
}

/// `decode <base64|hex>` — decode a string into bytes. Output is a String
/// when the result is valid UTF-8, otherwise Binary.
fn vb_decode(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let scheme = match args.first().map(|s| s.as_str()) {
        Some(s) => s,
        None => {
            eprintln!("decode: missing scheme (base64|hex)");
            return Err(1);
        }
    };
    let bytes = input_as_bytes(input)?;
    let s = String::from_utf8_lossy(&bytes).into_owned();
    let decoded = match scheme {
        "base64" | "b64" => b64_decode(&s).map_err(|e| {
            eprintln!("decode: {}", e);
            1
        })?,
        "hex" => hex_decode(&s).map_err(|e| {
            eprintln!("decode: {}", e);
            1
        })?,
        other => {
            eprintln!("decode: unknown scheme '{}'", other);
            return Err(1);
        }
    };
    let v = match String::from_utf8(decoded.clone()) {
        Ok(s) => Value::String(s),
        Err(_) => Value::Binary(decoded),
    };
    Ok(PipelineData::Values(vec![v]))
}

// ---------------------------------------------------------------------------
// Phase 12c — url parse / url join
// ---------------------------------------------------------------------------

/// `url parse [<str>]` — split a URL into a Record with `scheme`, `username`,
/// `password`, `host`, `port`, `path`, `query`, `fragment`, and `params`
/// (parsed query as a Record). If no positional arg is given, reads the URL
/// from pipeline input.
///
/// `url join <record>` — opposite: serialize a Record back to a URL string.
/// Missing/empty fields are omitted (no `:port`, no `?`, no `#`).
fn vb_url(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let sub = match args.first().map(|s| s.as_str()) {
        Some(s) => s,
        None => {
            eprintln!("url: missing subcommand (parse|join)");
            return Err(1);
        }
    };
    let rest = &args[1..];
    match sub {
        "parse" => {
            let s = if let Some(arg) = rest.first() {
                arg.clone()
            } else {
                input_as_string(input)?.trim().to_string()
            };
            let rec = parse_url(&s);
            Ok(PipelineData::Values(vec![Value::Record(rec)]))
        }
        "join" => {
            let rec = if let Some(_arg) = rest.first() {
                // Allow `url join <json-record-string>` for ergonomic CLI use.
                let txt = rest[0].clone();
                match serde_json::from_str::<serde_json::Value>(&txt) {
                    Ok(j) => match Value::from_json(j) {
                        Value::Record(r) => r,
                        _ => {
                            eprintln!("url join: argument must be a Record");
                            return Err(1);
                        }
                    },
                    Err(_) => {
                        eprintln!("url join: argument must be a JSON Record");
                        return Err(1);
                    }
                }
            } else {
                let vs = input.into_values()?;
                match vs.into_iter().next() {
                    Some(Value::Record(r)) => r,
                    _ => {
                        eprintln!("url join: pipeline input must be a Record");
                        return Err(1);
                    }
                }
            };
            let s = join_url(&rec);
            Ok(PipelineData::Values(vec![Value::String(s)]))
        }
        other => {
            eprintln!("url: unknown subcommand '{}'", other);
            Err(1)
        }
    }
}

fn parse_url(input: &str) -> IndexMap<String, Value> {
    let mut rec: IndexMap<String, Value> = IndexMap::new();
    let mut rest = input;

    // scheme://
    let scheme = if let Some(idx) = rest.find("://") {
        let s = &rest[..idx];
        rest = &rest[idx + 3..];
        s.to_string()
    } else {
        String::new()
    };

    // fragment (split first so it's never confused with query)
    let fragment = if let Some(idx) = rest.find('#') {
        let f = rest[idx + 1..].to_string();
        rest = &rest[..idx];
        f
    } else {
        String::new()
    };

    // query
    let query = if let Some(idx) = rest.find('?') {
        let q = rest[idx + 1..].to_string();
        rest = &rest[..idx];
        q
    } else {
        String::new()
    };

    // path (everything from first '/')
    let (authority, path) = if let Some(idx) = rest.find('/') {
        (&rest[..idx], rest[idx..].to_string())
    } else {
        (rest, String::new())
    };

    // userinfo@host:port
    let (userinfo, hostport) = if let Some(idx) = authority.rfind('@') {
        (&authority[..idx], &authority[idx + 1..])
    } else {
        ("", authority)
    };
    let (username, password) = if userinfo.is_empty() {
        (String::new(), String::new())
    } else if let Some(idx) = userinfo.find(':') {
        (userinfo[..idx].to_string(), userinfo[idx + 1..].to_string())
    } else {
        (userinfo.to_string(), String::new())
    };
    // host:port — handle IPv6 `[::1]:8080` as a special case.
    let (host, port) = if let Some(stripped) = hostport.strip_prefix('[') {
        if let Some(end) = stripped.find(']') {
            let h = format!("[{}]", &stripped[..end]);
            let after = &stripped[end + 1..];
            let p = after.strip_prefix(':').unwrap_or("").to_string();
            (h, p)
        } else {
            (hostport.to_string(), String::new())
        }
    } else if let Some(idx) = hostport.rfind(':') {
        (hostport[..idx].to_string(), hostport[idx + 1..].to_string())
    } else {
        (hostport.to_string(), String::new())
    };

    // params = parsed query
    let mut params: IndexMap<String, Value> = IndexMap::new();
    if !query.is_empty() {
        for kv in query.split('&') {
            if kv.is_empty() {
                continue;
            }
            let (k, v) = match kv.find('=') {
                Some(i) => (&kv[..i], &kv[i + 1..]),
                None => (kv, ""),
            };
            params.insert(k.to_string(), Value::String(v.to_string()));
        }
    }

    rec.insert("scheme".to_string(), Value::String(scheme));
    rec.insert("username".to_string(), Value::String(username));
    rec.insert("password".to_string(), Value::String(password));
    rec.insert("host".to_string(), Value::String(host));
    rec.insert("port".to_string(), Value::String(port));
    rec.insert("path".to_string(), Value::String(path));
    rec.insert("query".to_string(), Value::String(query));
    rec.insert("fragment".to_string(), Value::String(fragment));
    rec.insert("params".to_string(), Value::Record(params));
    rec
}

fn join_url(rec: &IndexMap<String, Value>) -> String {
    let get = |k: &str| -> String {
        match rec.get(k) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Null) | None => String::new(),
            Some(v) => v.to_display_string(),
        }
    };
    let scheme = get("scheme");
    let username = get("username");
    let password = get("password");
    let host = get("host");
    let port = get("port");
    let path = get("path");
    let fragment = get("fragment");
    // Prefer params (Record) when present, else fall back to literal query.
    let query = match rec.get("params") {
        Some(Value::Record(p)) if !p.is_empty() => p
            .iter()
            .map(|(k, v)| format!("{}={}", k, v.to_display_string()))
            .collect::<Vec<_>>()
            .join("&"),
        _ => get("query"),
    };

    let mut out = String::new();
    if !scheme.is_empty() {
        out.push_str(&scheme);
        out.push_str("://");
    }
    if !username.is_empty() {
        out.push_str(&username);
        if !password.is_empty() {
            out.push(':');
            out.push_str(&password);
        }
        out.push('@');
    }
    out.push_str(&host);
    if !port.is_empty() {
        out.push(':');
        out.push_str(&port);
    }
    if !path.is_empty() {
        out.push_str(&path);
    }
    if !query.is_empty() {
        out.push('?');
        out.push_str(&query);
    }
    if !fragment.is_empty() {
        out.push('#');
        out.push_str(&fragment);
    }
    out
}

// ---------------------------------------------------------------------------
// Phase 13a — list utilities (prepend, append, drop, headers)
// ---------------------------------------------------------------------------

/// `prepend <val>` — push a single value to the front of the pipeline list.
/// `<val>` is coerced via `coerce_string_to_value` (int / float / bool / null /
/// string), or accepted as a JSON literal for structured values.
fn vb_prepend(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let v = arg_to_value(args)?;
    if let PipelineData::Stream(values) = input {
        return Ok(PipelineData::Stream(Box::new(
            std::iter::once(v).chain(values),
        )));
    }
    let mut vs = input.into_values()?;
    vs.insert(0, v);
    Ok(PipelineData::Values(vs))
}

/// `append <val>` — push a single value to the back of the pipeline list.
fn vb_append(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let v = arg_to_value(args)?;
    if let PipelineData::Stream(values) = input {
        // Do not append a synthetic final row after a failed stream.
        let tail = std::iter::once_with(move || {
            crate::pipeline_data::check_stream_completion()
                .ok()
                .map(|_| v)
        })
        .flatten();
        return Ok(PipelineData::Stream(Box::new(values.chain(tail))));
    }
    let mut vs = input.into_values()?;
    vs.push(v);
    Ok(PipelineData::Values(vs))
}

fn arg_to_value(args: &[String]) -> Result<Value, i32> {
    let a = match args.first() {
        Some(a) => a,
        None => {
            eprintln!("expected a value argument");
            return Err(1);
        }
    };
    // Try JSON first (so `[1,2,3]` / `{"a":1}` work); fall back to coercion.
    if let Ok(j) = serde_json::from_str::<serde_json::Value>(a) {
        return Ok(Value::from_json(j));
    }
    Ok(coerce_string_to_value(a))
}

/// `drop [n]` — drop the last `n` rows (default 1). Complementary to `last n`.
fn vb_drop(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let n = parse_row_count("drop", args)?;
    if let PipelineData::Stream(mut values) = input {
        if n == 0 {
            return Ok(PipelineData::Stream(values));
        }
        let mut tail = std::collections::VecDeque::new();
        return Ok(PipelineData::Stream(Box::new(
            std::iter::from_fn(move || {
                while tail.len() < n {
                    tail.push_back(values.next()?);
                }
                let next = values.next()?;
                let first = tail.pop_front();
                tail.push_back(next);
                first
            })
            .fuse(),
        )));
    }
    let mut vs = input.into_values()?;
    let keep = vs.len().saturating_sub(n);
    vs.truncate(keep);
    Ok(PipelineData::Values(vs))
}

/// `headers` — interpret a list-of-lists as a table with the first row as
/// column headers, producing a list of records. Trailing rows that are shorter
/// than the header row get Null in the missing columns.
fn vb_headers(
    input: PipelineData,
    _args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let streaming = input.is_stream();
    let mut rows = input.into_value_iter()?;
    let first = rows.next();
    crate::pipeline_data::check_stream_completion()?;
    let names = match first {
        None => return Ok(PipelineData::Values(Vec::new())),
        Some(Value::List(xs)) => xs
            .into_iter()
            .map(|value| match value {
                Value::String(name) => name,
                other => other.to_display_string(),
            })
            .collect::<Vec<_>>(),
        _ => {
            eprintln!("headers: first row must be a list of column names");
            return Err(1);
        }
    };
    let records = rows.map(move |row| {
        let (items, scalar) = match row {
            Value::List(items) => (items, None),
            other => (Vec::new(), Some(other)),
        };
        let mut cells = items.into_iter().chain(scalar);
        Value::Record(
            names
                .iter()
                .map(|name| (name.clone(), cells.next().unwrap_or(Value::Null)))
                .collect(),
        )
    });
    // Keep native table rendering, but let a following first/take/zip stop
    // before reading unused rows from a streaming source.
    if streaming {
        Ok(PipelineData::DeferredValues(Box::new(records)))
    } else {
        Ok(PipelineData::Values(records.collect()))
    }
}

// ---------------------------------------------------------------------------
// Phase 13b — histogram + Levenshtein
// ---------------------------------------------------------------------------

/// `histogram [field]` — like `unique -c` but adds a `freq` ratio and a
/// rendered ASCII `bar`. With `field`, counts grouped by `<row>.<field>`.
fn vb_histogram(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let mut histogram = Histogram::default();
    for row in input.into_value_iter()? {
        let cell = match (args.first(), row) {
            (None, value) => value,
            (Some(field), Value::Record(mut record)) => {
                record.swap_remove(field).unwrap_or(Value::Null)
            }
            _ => Value::Null,
        };
        histogram.add(std::borrow::Cow::Owned(cell));
    }
    crate::pipeline_data::check_stream_completion()?;
    Ok(histogram.finish())
}

/// Keep the first representative (including the sign of floating zero) and
/// break frequency ties by insertion order, regardless of the input reader.
#[derive(Default)]
struct Histogram {
    buckets: IndexMap<ValueKey, (Value, usize)>,
    total: usize,
}

impl Histogram {
    fn add(&mut self, cell: std::borrow::Cow<'_, Value>) {
        let key = ValueKey::from(cell.as_ref());
        self.buckets
            .entry(key)
            .or_insert_with(|| (cell.into_owned(), 0))
            .1 += 1;
        self.total += 1;
    }

    fn finish(self) -> PipelineData {
        let Self { buckets, total } = self;
        // Drop the identity keys before allocating output records. A stable
        // sort on the counts preserves first-seen order without reindexing.
        let mut rows: Vec<_> = buckets.into_values().collect();
        rows.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        let max = rows.first().map_or(1, |(_, count)| *count);
        let out = rows
            .into_iter()
            .map(|(val, count)| {
                let freq = count as f64 / total as f64;
                let bar_len = ((count as f64 / max as f64) * 30.0).round() as usize;
                let bar: String = std::iter::repeat_n('*', bar_len).collect();
                let mut rec: IndexMap<String, Value> = IndexMap::new();
                rec.insert("value".to_string(), val);
                rec.insert("count".to_string(), Value::Int(count as i64));
                rec.insert("freq".to_string(), Value::Float(freq));
                rec.insert("bar".to_string(), Value::String(bar));
                Value::Record(rec)
            })
            .collect();
        PipelineData::Values(out)
    }
}

/// Find the nearest nonempty name for a did-you-mean hint.
pub fn closest_match<'a, I>(typed: &str, candidates: I) -> Option<String>
where
    I: IntoIterator<Item = &'a str>,
{
    closest_name(
        typed,
        candidates.into_iter().filter(|name| !name.is_empty()),
    )
}

/// Equal distances keep the first candidate. The cutoff uses the typed
/// byte length for compatibility, while edits count Unicode characters.
pub(crate) fn closest_name<'a>(
    typed: &str,
    candidates: impl Iterator<Item = &'a str>,
) -> Option<String> {
    candidates
        .filter_map(|name| {
            let distance = levenshtein(typed, name);
            (distance != 0 && distance <= 2 && distance < typed.len()).then_some((name, distance))
        })
        .min_by_key(|&(_, distance)| distance)
        .map(|(name, _)| name.to_owned())
}

/// Collect candidate field/column names from a typical pipeline-input value
/// (single record, list of records, or single list-element record).
fn record_keys_from_input(vs: &[Value]) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for v in vs {
        if let Value::Record(r) = v {
            for k in r.keys() {
                if !keys.iter().any(|x| x == k) {
                    keys.push(k.clone());
                }
            }
        }
    }
    keys
}

/// Character-level edit distance with two rolling rows.
fn levenshtein(a: &str, b: &str) -> usize {
    let av: Vec<char> = a.chars().collect();
    let bv: Vec<char> = b.chars().collect();
    if av.is_empty() {
        return bv.len();
    }
    if bv.is_empty() {
        return av.len();
    }
    let mut prev: Vec<usize> = (0..=bv.len()).collect();
    let mut cur: Vec<usize> = vec![0; bv.len() + 1];
    for i in 1..=av.len() {
        cur[0] = i;
        for j in 1..=bv.len() {
            let cost = if av[i - 1] == bv[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[bv.len()]
}

// ---------------------------------------------------------------------------
// Phase 13c — char / ansi / fill
// ---------------------------------------------------------------------------

/// `char <name>` — emit a single character or short escape sequence by name.
/// Aligns with nushell's `char` for common cases.
fn vb_char(
    _input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let name = match args.first() {
        Some(s) => s.as_str(),
        None => {
            eprintln!("char: missing name");
            return Err(1);
        }
    };
    let s = match name {
        "newline" | "nl" | "lf" => "\n".to_string(),
        "tab" => "\t".to_string(),
        "cr" => "\r".to_string(),
        "crlf" => "\r\n".to_string(),
        "space" | "sp" => " ".to_string(),
        "null" | "nul" => "\0".to_string(),
        "esc" | "escape" => "\x1b".to_string(),
        "bel" => "\x07".to_string(),
        "backspace" | "bs" => "\x08".to_string(),
        // Hex codepoint: `char 0x41` → "A". Also accepts plain `41` if it
        // parses as hex but not decimal-only — keep it strict for safety.
        s if s.starts_with("0x") || s.starts_with("0X") => {
            match u32::from_str_radix(&s[2..], 16)
                .ok()
                .and_then(char::from_u32)
            {
                Some(c) => c.to_string(),
                None => {
                    eprintln!("char: bad hex codepoint '{}'", s);
                    return Err(1);
                }
            }
        }
        // Single-char passthrough.
        s if s.chars().count() == 1 => s.to_string(),
        other => {
            eprintln!("char: unknown name '{}'", other);
            return Err(1);
        }
    };
    Ok(PipelineData::Values(vec![Value::String(s)]))
}

/// `ansi <code>` — emit an ANSI escape sequence. Names cover the common
/// colors plus `reset`. Use `ansi 0` for plain reset.
fn vb_ansi(
    _input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let name = match args.first() {
        Some(s) => s.as_str(),
        None => {
            eprintln!("ansi: missing color/code");
            return Err(1);
        }
    };
    let code = match name {
        "reset" | "rst" => "0",
        "bold" => "1",
        "dim" => "2",
        "italic" => "3",
        "underline" | "u" => "4",
        "black" => "30",
        "red" | "r" => "31",
        "green" | "g" => "32",
        "yellow" | "y" => "33",
        "blue" | "b" => "34",
        "magenta" | "m" | "purple" => "35",
        "cyan" | "c" => "36",
        "white" | "w" => "37",
        "bg_black" => "40",
        "bg_red" => "41",
        "bg_green" => "42",
        "bg_yellow" => "43",
        "bg_blue" => "44",
        "bg_magenta" => "45",
        "bg_cyan" => "46",
        "bg_white" => "47",
        // Numeric passthrough: `ansi 91` → bright red.
        s if s.bytes().all(|b| b.is_ascii_digit() || b == b';') => s,
        other => {
            eprintln!("ansi: unknown code '{}'", other);
            return Err(1);
        }
    };
    Ok(PipelineData::Values(vec![Value::String(format!(
        "\x1b[{}m",
        code
    ))]))
}

// ---------------------------------------------------------------------------
// Phase 14a — structured errors + try/catch
// ---------------------------------------------------------------------------

/// Convert a pipeline input to a single Value for closure-arg passing.
/// Mirrors the convention used by `vb_do`: single value passes through,
/// multiple are wrapped in a List, bytes become a trimmed string.
fn input_to_value(input: PipelineData) -> Result<Value, i32> {
    Ok(match input.materialize_deferred_values()? {
        PipelineData::Empty => Value::Null,
        PipelineData::Bytes(b) => {
            let s = String::from_utf8_lossy(&b);
            Value::String(s.trim_end_matches('\n').to_string())
        }
        PipelineData::Values(mut vs) => {
            if vs.is_empty() {
                Value::Null
            } else if vs.len() == 1 {
                vs.remove(0)
            } else {
                Value::List(vs)
            }
        }
        PipelineData::Stream(it) | PipelineData::DeferredValues(it) => {
            let mut vs: Vec<Value> = it.collect();
            if vs.is_empty() {
                Value::Null
            } else if vs.len() == 1 {
                vs.remove(0)
            } else {
                Value::List(vs)
            }
        }
    })
}

/// Wrap a closure-result Value back into PipelineData. List results are spread
/// so downstream stages iterate over them (matches nushell's auto-spread).
fn value_to_pipeline(v: Value) -> PipelineData {
    match v {
        Value::Null => PipelineData::Values(vec![Value::Null]),
        Value::List(vs) => PipelineData::Values(vs),
        other => PipelineData::Values(vec![other]),
    }
}

/// `try {|in| ... } [catch {|e| ... }]`
///
/// Runs the first closure with the pipeline input as its single positional
/// argument. On success, returns the closure's value. On error, consumes
/// `state.last_error` (or synthesizes a generic record if none was set) and
/// either invokes the catch closure with it, or — if no catch — returns Null.
fn vb_try(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let try_closure = match lookup_closure(args.first(), state) {
        Some(c) => c,
        None => {
            eprintln!("Usage: try {{|in| ...}} [catch {{|e| ...}}]");
            return Err(1);
        }
    };
    let catch_closure = if args.len() >= 3 && args[1] == "catch" {
        match lookup_closure(args.get(2), state) {
            Some(c) => Some(c),
            None => {
                eprintln!("try: `catch` requires a closure argument");
                return Err(1);
            }
        }
    } else {
        None
    };

    let in_val = input_to_value(input)?;
    let call_args: Vec<Value> = if matches!(in_val, Value::Null) {
        Vec::new()
    } else {
        vec![in_val]
    };

    // Clear any stale error so the try block starts from a known state.
    state.last_error = None;
    let saved_exit = state.last_exit_code;

    match crate::executor::apply_closure(&try_closure, &call_args, state) {
        Ok(v) => {
            state.last_error = None;
            Ok(value_to_pipeline(v))
        }
        Err(code) => {
            let err_rec = state.take_error().unwrap_or_else(|| {
                let mut rec = indexmap::IndexMap::new();
                rec.insert(
                    "msg".to_string(),
                    Value::String(format!("exit code {}", code)),
                );
                rec.insert("code".to_string(), Value::Int(code as i64));
                Value::Record(rec)
            });
            // Errors inside `try` are recovered: don't poison the outer exit code.
            state.last_exit_code = saved_exit;
            match catch_closure {
                Some(c) => {
                    let r = crate::executor::apply_closure(&c, &[err_rec], state)?;
                    Ok(value_to_pipeline(r))
                }
                None => Ok(PipelineData::Values(vec![Value::Null])),
            }
        }
    }
}

/// `error make <msg>` — raise a structured error with the given message.
/// The error is stored in `state.last_error` so an enclosing `try` can catch
/// it; the builtin itself returns Err(1) to interrupt the pipeline.
fn vb_error(
    _input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    if args.first().map(|s| s.as_str()) != Some("make") {
        eprintln!("Usage: error make <msg>");
        return Err(1);
    }
    let msg = args.get(1).cloned().unwrap_or_else(|| "error".to_string());
    state.set_error(msg, 1);
    Err(1)
}

// ---------------------------------------------------------------------------
// Phase 16a — module system: `use ./path.jsh [names...]`
// ---------------------------------------------------------------------------

/// `use PATH [NAME ...]`
///
/// Reads PATH as a jsh source file and executes it in the current shell, so
/// any `def`-registered functions land in `state.user_signatures` /
/// `state.user_typed_fns`. If extra NAMEs are supplied, only those newly
/// defined functions are kept; the rest are rolled back.
fn vb_use(
    _input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let path = match args.first() {
        Some(p) => p,
        None => {
            eprintln!("Usage: use PATH [name ...]");
            return Err(1);
        }
    };
    let content = match crate::io_guard::read_regular_text_following(
        std::path::Path::new(path),
        MAX_MODULE_FILE_BYTES,
    ) {
        Ok(s) => s,
        Err(e) => {
            let msg = format!("use: cannot read `{}`: {}", path, e);
            eprintln!("{}", msg);
            state.set_error(msg, 1);
            return Err(1);
        }
    };
    let parsed = match crate::parser::parse(&content) {
        Ok(p) => p,
        Err(e) => {
            let msg = format!("use: parse error in `{}`: {:?}", path, e);
            eprintln!("{}", msg);
            state.set_error(msg, 1);
            return Err(1);
        }
    };
    let before: std::collections::HashSet<String> = state.user_signatures.keys().cloned().collect();
    for c in &parsed {
        let _ = crate::executor::execute_complete_command(c, state);
    }
    let added: Vec<String> = state
        .user_signatures
        .keys()
        .filter(|k| !before.contains(k.as_str()))
        .cloned()
        .collect();
    if args.len() > 1 {
        let keep: std::collections::HashSet<&str> = args[1..].iter().map(|s| s.as_str()).collect();
        for name in &added {
            if !keep.contains(name.as_str()) {
                state.user_signatures.remove(name);
                state.user_typed_fns.remove(name);
            }
        }
    }
    Ok(PipelineData::Empty)
}

// ---------------------------------------------------------------------------
// Phase 15c — typed user functions: `def NAME [a:int b:string ...] { ... }`
// ---------------------------------------------------------------------------

/// `def NAME [PARAM[:TYPE] ...] { |params| body }`
///
/// Registers a typed user function. The closure body is stored verbatim and
/// invoked through `apply_closure`. The parameter list is captured as a
/// `RuntimeSignature` so calls validate arity, `help NAME` works, completion
/// surfaces it, and the highlighter recognises it as a known command.
fn vb_def(
    _input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    if args.is_empty() {
        eprintln!("Usage: def NAME [params...] {{ |params| body }}");
        return Err(1);
    }
    let name = args[0].clone();
    if name.is_empty() {
        eprintln!("def: function name must be non-empty");
        return Err(1);
    }

    // The closure is the last argument (sentinel). Everything between
    // the name and that closure is a parameter declaration.
    let last_idx = args.len() - 1;
    let closure = match lookup_closure(args.get(last_idx), state) {
        Some(c) => c,
        None => {
            eprintln!("def {}: expected a closure body as the last argument", name);
            return Err(1);
        }
    };

    let mut params: Vec<crate::signature::RuntimeParam> = Vec::new();
    for raw in &args[1..last_idx] {
        // Allow trailing commas / brackets in param lists, mostly for ergonomic
        // forms like `def f [a:int, b:string] { ... }`. We strip cosmetic chars.
        let cleaned = raw.trim_matches(|c: char| c == ',' || c == '[' || c == ']');
        if cleaned.is_empty() {
            continue;
        }
        match crate::signature::parse_def_param(cleaned) {
            Some(p) => params.push(p),
            None => {
                eprintln!("def {}: malformed param `{}`", name, raw);
                return Err(1);
            }
        }
    }

    let sig = crate::signature::RuntimeSignature {
        name: name.clone(),
        params,
        desc: String::new(),
    };
    state.user_signatures.insert(name.clone(), sig);
    state.user_typed_fns.insert(name, closure);
    Ok(PipelineData::Empty)
}

// ---------------------------------------------------------------------------
// Phase 14b — `help <cmd>` (signature-driven)
// ---------------------------------------------------------------------------

/// `help <cmd>` — print the human-readable signature, or with `-r` return
/// the signature as a Record so it can flow through a pipeline.
fn vb_help(
    _input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let mut as_record = false;
    let mut cmd: Option<&str> = None;
    for a in args {
        match a.as_str() {
            "-r" | "--record" => as_record = true,
            other => {
                if cmd.is_none() {
                    cmd = Some(other);
                }
            }
        }
    }
    let name = match cmd {
        Some(n) => n,
        None => {
            // No command given — list every catalog command, including those
            // whose help is summary-only, plus user-defined functions.
            let mut names: Vec<String> = crate::command_catalog::all_names()
                .iter()
                .map(|name| (*name).to_string())
                .chain(state.user_signatures.keys().cloned())
                .collect();
            names.sort();
            names.dedup();
            let out: Vec<Value> = names.into_iter().map(Value::String).collect();
            return Ok(PipelineData::Values(out));
        }
    };
    // User signatures shadow static ones — `def` lets users redefine semantics.
    if let Some(rsig) = state.user_signatures.get(name) {
        if as_record {
            return Ok(PipelineData::Values(vec![rsig.to_record()]));
        }
        return Ok(PipelineData::Bytes(rsig.render_help().into_bytes()));
    }
    if let Some(command) = crate::command_catalog::get(name) {
        if as_record {
            Ok(PipelineData::Values(vec![command.help_record()]))
        } else {
            Ok(PipelineData::Bytes(command.render_help().into_bytes()))
        }
    } else {
        state.set_error(format!("no signature for `{}`", name), 1);
        Err(1)
    }
}

// ---------------------------------------------------------------------------
// Phase 16c — http get/post
// ---------------------------------------------------------------------------

/// `http get URL [-H "K: V"] [--query "k=v"]`
/// `http post URL [-d body] [--json] [-H ...]`
///
/// Returns a record `{status: int, headers: record, body: string|value}`. If
/// the response content type is JSON the body is auto-parsed into a Value.
/// Append `--query` pairs to a URL, percent-encoding anything outside the
/// unreserved set. ureq 3 drives requests through `http::Uri`, which has no
/// query builder of its own, so the encoding lives here.
#[cfg(feature = "ai")]
fn append_query(url: &str, query: &[(String, String)]) -> String {
    let mut out = url.to_string();
    for (idx, (k, v)) in query.iter().enumerate() {
        let sep = if idx == 0 && !url.contains('?') {
            '?'
        } else {
            '&'
        };
        out.push(sep);
        push_query_encoded(&mut out, k);
        out.push('=');
        push_query_encoded(&mut out, v);
    }
    out
}

#[cfg(feature = "ai")]
fn push_query_encoded(out: &mut String, value: &str) {
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{:02X}", byte)),
        }
    }
}

/// Serialize typed pipeline input incrementally so an infinite stream or one
/// with a very large prefix cannot grow an HTTP request body without bound.
#[cfg(feature = "ai")]
fn bounded_http_values(values: impl Iterator<Item = Value>) -> Result<Option<Vec<u8>>, String> {
    bounded_http_values_with_limit(values, MAX_HTTP_BODY_BYTES)
}

#[cfg(feature = "ai")]
fn bounded_http_values_with_limit(
    values: impl Iterator<Item = Value>,
    limit: usize,
) -> Result<Option<Vec<u8>>, String> {
    struct BoundedBody {
        bytes: Vec<u8>,
        limit: usize,
    }

    impl std::io::Write for BoundedBody {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if self.bytes.len().saturating_add(bytes.len()) > self.limit {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "request body byte limit exceeded",
                ));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut body = BoundedBody {
        bytes: Vec::new(),
        limit,
    };
    let mut count = 0usize;
    std::io::Write::write_all(&mut body, b"[").map_err(|error| error.to_string())?;
    for value in values {
        if count != 0 {
            std::io::Write::write_all(&mut body, b",").map_err(|error| error.to_string())?;
        }
        serde_json::to_writer(&mut body, &value.to_json()).map_err(|error| error.to_string())?;
        count = count.saturating_add(1);
    }
    if count == 0 {
        return Ok(None);
    }
    std::io::Write::write_all(&mut body, b"]\n").map_err(|error| error.to_string())?;
    Ok(Some(body.bytes))
}

#[cfg(feature = "ai")]
fn vb_http(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let method = match args.first().map(|s| s.as_str()) {
        Some("get") => "GET",
        Some("post") => "POST",
        Some("put") => "PUT",
        Some("delete") => "DELETE",
        Some(other) => {
            let msg = format!("http: unknown method `{}`", other);
            eprintln!("{}", msg);
            state.set_error(msg, 1);
            return Err(1);
        }
        None => {
            eprintln!("Usage: http get|post|put|delete URL [-H \"K: V\"] [-d body] [--json]");
            return Err(1);
        }
    };
    let url = match args.get(1) {
        Some(u) => u.clone(),
        None => {
            eprintln!("http: missing URL");
            return Err(1);
        }
    };
    if url.len() > MAX_HTTP_URL_BYTES || url.chars().any(char::is_control) {
        let msg = "http: URL contains a control character or exceeds its byte limit".to_string();
        eprintln!("{}", msg);
        state.set_error(msg, 1);
        return Err(1);
    }

    let mut headers: Vec<(String, String)> = Vec::new();
    let mut body_arg: Option<String> = None;
    let mut as_json = false;
    let mut query: Vec<(String, String)> = Vec::new();
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "-H" | "--header" => {
                if let Some(h) = args.get(i + 1) {
                    if let Some((k, v)) = h.split_once(':') {
                        headers.push((k.trim().to_string(), v.trim().to_string()));
                    }
                    i += 1;
                }
            }
            "-d" | "--data" => {
                body_arg = args.get(i + 1).cloned();
                i += 1;
            }
            "--json" => {
                as_json = true;
            }
            "--query" => {
                if let Some(q) = args.get(i + 1) {
                    if let Some((k, v)) = q.split_once('=') {
                        query.push((k.to_string(), v.to_string()));
                    }
                    i += 1;
                }
            }
            _ => {}
        }
        i += 1;
    }

    if as_json {
        headers.push(("Content-Type".to_string(), "application/json".to_string()));
    }
    let header_bytes = headers.iter().fold(0usize, |total, (name, value)| {
        total.saturating_add(name.len()).saturating_add(value.len())
    });
    if headers.len() > MAX_HTTP_HEADERS
        || header_bytes > MAX_HTTP_HEADER_BYTES
        || headers.iter().any(|(name, value)| {
            name.is_empty()
                || name.chars().any(|ch| ch.is_control() || ch.is_whitespace())
                || value.chars().any(char::is_control)
        })
    {
        let msg = "http: headers are malformed or exceed their count/byte limit".to_string();
        eprintln!("{}", msg);
        state.set_error(msg, 1);
        return Err(1);
    }

    // Body: explicit -d wins; else use the pipeline input if non-empty.
    let body_bytes: Option<Vec<u8>> = if let Some(b) = body_arg {
        if b.len() > MAX_HTTP_BODY_BYTES {
            let msg = format!("http: request body exceeds the {MAX_HTTP_BODY_BYTES} byte limit");
            eprintln!("{}", msg);
            state.set_error(msg, 1);
            return Err(1);
        }
        Some(b.into_bytes())
    } else {
        match input.materialize_deferred_values()? {
            PipelineData::Empty => None,
            PipelineData::Bytes(b) if b.len() > MAX_HTTP_BODY_BYTES => {
                let msg =
                    format!("http: request body exceeds the {MAX_HTTP_BODY_BYTES} byte limit");
                eprintln!("{}", msg);
                state.set_error(msg, 1);
                return Err(1);
            }
            PipelineData::Bytes(b) if !b.is_empty() => Some(b),
            PipelineData::Bytes(_) => None,
            PipelineData::Values(vs) => bounded_http_values(vs.into_iter()).map_err(|error| {
                let msg = format!("http: request body serialization failed: {error}");
                eprintln!("{msg}");
                state.set_error(msg, 1);
                1
            })?,
            PipelineData::Stream(it) | PipelineData::DeferredValues(it) => bounded_http_values(it)
                .map_err(|error| {
                    let msg = format!("http: request body serialization failed: {error}");
                    eprintln!("{msg}");
                    state.set_error(msg, 1);
                    1
                })?,
        }
    };

    let request_url = append_query(&url, &query);
    if request_url.len() > MAX_HTTP_URL_BYTES {
        let msg =
            format!("http: URL exceeds the {MAX_HTTP_URL_BYTES} byte limit after query encoding");
        eprintln!("{}", msg);
        state.set_error(msg, 1);
        return Err(1);
    }

    let (status, header_rec, body_string) = {
        let agent = http_agent();

        let mut builder = ureq::http::Request::builder()
            .method(method)
            .uri(request_url);
        for (k, v) in &headers {
            builder = builder.header(k.as_str(), v.as_str());
        }

        let response = match body_bytes.as_deref() {
            Some(b) => builder
                .body(b)
                .map_err(|e| e.to_string())
                .and_then(|req| agent.run(req).map_err(|e| e.to_string())),
            None => builder
                .body(())
                .map_err(|e| e.to_string())
                .and_then(|req| agent.run(req).map_err(|e| e.to_string())),
        };

        let mut resp = match response {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("http: request failed: {}", e);
                eprintln!("{}", msg);
                state.set_error(msg, 1);
                return Err(1);
            }
        };

        let status = resp.status().as_u16() as i64;
        let mut header_rec = indexmap::IndexMap::new();
        for (name, value) in resp.headers() {
            header_rec.insert(
                name.as_str().to_string(),
                Value::String(value.to_str().unwrap_or_default().to_string()),
            );
        }
        let body_string = match resp
            .body_mut()
            .with_config()
            .limit(MAX_HTTP_BODY_BYTES as u64)
            .read_to_string()
        {
            Ok(s) => s,
            Err(e) => {
                let msg = format!("http: body read failed: {}", e);
                eprintln!("{}", msg);
                state.set_error(msg, 1);
                return Err(1);
            }
        };
        (status, header_rec, body_string)
    };

    let content_type = header_rec
        .get("content-type")
        .or_else(|| header_rec.get("Content-Type"))
        .and_then(|v| {
            if let Value::String(s) = v {
                Some(s.clone())
            } else {
                None
            }
        })
        .unwrap_or_default();
    let body_value = if content_type.contains("json") {
        match serde_json::from_str::<serde_json::Value>(&body_string) {
            Ok(j) => Value::from_json(j),
            Err(_) => Value::String(body_string),
        }
    } else {
        Value::String(body_string)
    };

    let mut rec = indexmap::IndexMap::new();
    rec.insert("status".to_string(), Value::Int(status));
    rec.insert("headers".to_string(), Value::Record(header_rec));
    rec.insert("body".to_string(), body_value);
    Ok(PipelineData::Values(vec![Value::Record(rec)]))
}

#[cfg(feature = "ai")]
fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        // User-supplied headers may be credentials unknown to ureq. Return a
        // 3xx record and let the script explicitly choose the next origin.
        .max_redirects(0)
        .timeout_connect(Some(std::time::Duration::from_secs(10)))
        .timeout_recv_response(Some(std::time::Duration::from_secs(30)))
        .timeout_recv_body(Some(std::time::Duration::from_secs(30)))
        .http_status_as_error(false)
        .build()
        .into()
}

#[cfg(not(feature = "ai"))]
fn vb_http(
    _input: PipelineData,
    _args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let msg = "http: not available — jsh was built without the `ai` feature".to_string();
    eprintln!("{}", msg);
    state.set_error(msg, 1);
    Err(1)
}

#[cfg(all(test, feature = "ai"))]
mod http_boundary_tests {
    use super::*;

    #[test]
    fn typed_http_bodies_are_incrementally_bounded() {
        assert_eq!(http_agent().config().max_redirects(), 0);
        let values = std::iter::repeat_with(|| Value::String("12345678".to_string()));
        assert!(bounded_http_values_with_limit(values, 64).is_err());

        let body = bounded_http_values_with_limit(
            [Value::Int(1), Value::String("two".to_string())].into_iter(),
            64,
        )
        .expect("bounded serialization")
        .expect("nonempty body");
        assert_eq!(
            body,
            br#"[1,"two"]
"#
        );
    }
}
