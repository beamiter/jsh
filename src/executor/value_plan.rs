//! Plan only already-resolved, in-process value builtins. The executor still
//! expands and checks every command in order. A prepared result changes what
//! a stage stores, not where expansion, stream errors or math errors surface.
use crate::environment::ShellState;
use crate::parser::ast::Command;
use crate::pipeline_data::PipelineData;
use crate::shadowing::{self, StreamDemand};
use crate::value_builtins::{
    self as vb, FieldComparison, GetColumn, JsonReduction, RowProjection, SliceReduction, SortPlan,
    SortSource, ValueBuiltin,
};

/// At most one plan is active. Pass through the where/get pair, or one
/// already-computed slice or column, before finalizing any fused reduction.
enum Prepared {
    Pass(Option<Box<Self>>),
    StrictGet,
    Slice(SliceReduction),
    Sort(SortSource),
    Reduce(JsonReduction),
    Read(vb::ReadReduction),
}

impl Prepared {
    /// The reader has already done the work of the preceding command.
    /// Its own turn still validates arguments before resuming the plan.
    fn after_pass(self) -> Self {
        Self::Pass(Some(Box::new(self)))
    }

    fn after_where(self, filtered: bool) -> Self {
        if filtered {
            self.after_pass()
        } else {
            self
        }
    }
}

pub(super) struct ValuePlan<'a> {
    commands: &'a [Command],
    pub(super) stdin_demand: Option<StreamDemand>,
    next: Option<Prepared>,
}

impl<'a> ValuePlan<'a> {
    pub(super) fn new(commands: &'a [Command]) -> Self {
        Self {
            commands,
            stdin_demand: None,
            next: None,
        }
    }

    fn resume(
        &mut self,
        step: Prepared,
        args: &[String],
        data: PipelineData,
        state: &mut ShellState,
    ) -> Result<PipelineData, i32> {
        match step {
            Prepared::Pass(next) => {
                self.next = next.map(|step| *step);
                Ok(data)
            }
            Prepared::StrictGet => vb::projected_get(data, args),
            Prepared::Slice(slice) => {
                self.next = Some(Prepared::Reduce(slice.stream(data)?));
                Ok(PipelineData::Empty)
            }
            Prepared::Sort(source) => {
                let (rows, projected) = source.finish(data)?;
                self.next = projected.then_some(Prepared::Pass(None));
                Ok(rows)
            }
            Prepared::Reduce(reducer) => reducer.finish(state),
            Prepared::Read(read) => read()?.finish(state),
        }
    }

    pub(super) fn run(
        &mut self,
        index: usize,
        builtin: ValueBuiltin,
        expanded: &[String],
        data: PipelineData,
        state: &mut ShellState,
    ) -> Result<PipelineData, i32> {
        let name = expanded[0].as_str();
        let args = &expanded[1..];
        if let Some(step) = self.next.take() {
            return self.resume(step, args, data, state);
        }
        let downstream = &self.commands[index + 1..];
        if name == "sort-by"
            && (data.is_stream() || matches!(&data, PipelineData::Values(rows) if rows.len() > 1))
        {
            if let Some(plan) = shadowing::sorted_column(args, downstream, state) {
                return self.resume(Prepared::Sort(SortSource::Table(plan)), args, data, state);
            }
        }
        if data.is_stream() {
            // An intervening transform or a dynamic slice argument can
            // rule out projection at the source. Fold the real rows here.
            if matches!(name, "take" | "first" | "last" | "skip" | "drop") {
                if let Some(slice) = downstream
                    .first()
                    .and_then(|next| shadowing::slice_consumer(name, args, next, state))
                {
                    return self.resume(Prepared::Slice(slice), args, data, state);
                }
            }
            if name == "wrap" {
                if let Some(source) =
                    shadowing::sort_projection(downstream, state).and_then(|plan| plan.wrap(args))
                {
                    self.next = Some(Prepared::Sort(source));
                    return Ok(data);
                }
            }
        }

        let stdin = index == 0 && self.stdin_demand.is_some();
        let read_ahead = self.stdin_demand != Some(StreamDemand::Prefix);
        let reader = match name {
            "from-json" | "from-ndjson" | "from-csv" => vb::reader_args(name, args).ok(),
            _ => None,
        };
        match reader {
            Some(source) if name == "from-json" && !source.stream => {
                let buffered = source.path.is_some() || matches!(data, PipelineData::Bytes(_));
                if let Some(query) = buffered
                    .then(|| Query::preview(downstream, state))
                    .flatten()
                {
                    let mut bytes = vb::document_bytes(name, data, args)?;
                    if let Some((result, next)) = query.document(&mut bytes) {
                        self.next = Some(next);
                        return Ok(result);
                    }
                    // Let the ordinary decoder try NDJSON and diagnose
                    // malformed input. Never reopen the source on fallback.
                    return PipelineData::Bytes(bytes)
                        .into_values()
                        .map(PipelineData::Values);
                }
            }
            Some(source) if source.path.is_some() || stdin => {
                if let Some(query) = Query::preview(downstream, state) {
                    if let Some((result, next)) = query.stream(name, &source, index, read_ahead)? {
                        self.next = Some(next);
                        return Ok(result);
                    }
                }
            }
            // Invalid arguments and already decoded input take the regular
            // builtin path, preserving its validation and fallback behavior.
            _ => {}
        }
        if stdin {
            return vb::stream_from_stdin(name, args, read_ahead);
        }
        if downstream.is_empty() {
            if name == "to-ndjson"
                && matches!(&self.commands[index], Command::Simple(s) if s.redirects.is_empty())
            {
                return vb::ndjson_output(data, args);
            }
            if matches!(name, "to-json" | "to-csv" | "to-ndjson") {
                return vb::document_output(name, data);
            }
        }
        super::run_value_stage(
            builtin,
            name,
            data,
            args,
            downstream,
            self.stdin_demand == Some(StreamDemand::Live),
            state,
        )
    }
}

enum Query {
    Get(GetColumn, Option<JsonReduction>),
    Slice(SliceReduction),
    Sort(SortPlan),
    Reduce(JsonReduction, Option<FieldComparison>),
}

impl Query {
    fn preview(downstream: &[Command], state: &ShellState) -> Option<Self> {
        if let Some(sort) = shadowing::sort_projection(downstream, state) {
            return Some(Self::Sort(sort));
        }
        if let Some(column) = shadowing::projected_column(downstream, state) {
            let consumer = downstream
                .get(if column.filtered() { 2 } else { 1 })
                .and_then(|cmd| shadowing::json_reduction(cmd, state));
            return Some(Self::Get(column, consumer));
        }
        if let Some((test, reducer)) = shadowing::filtered_reduction(downstream, state) {
            return Some(Self::Reduce(reducer, Some(test)));
        }
        if let Some(slice) = shadowing::sliced_reduction(downstream, state) {
            return Some(Self::Slice(slice));
        }
        shadowing::json_reduction(downstream.first()?, state)
            .map(|reducer| Self::Reduce(reducer, None))
    }

    /// Streams remain lazy. A downstream prefix can leave the rest unread.
    fn stream(
        self,
        name: &str,
        source: &vb::ReaderArgs<'_>,
        stage: usize,
        read_ahead: bool,
    ) -> Result<Option<(PipelineData, Prepared)>, i32> {
        let reduce = |projection, reducer| {
            vb::projected_stream(
                name,
                source,
                projection,
                read_ahead,
                vb::ReduceRows { stage, reducer },
            )
            .map(Prepared::Read)
        };
        let (projection, next) = match self {
            Self::Sort(plan) => {
                let (stream, order) = plan.read_stream(name, source, read_ahead)?;
                return Ok(Some((stream, Prepared::Sort(order))));
            }
            Self::Get(column, consumer) => {
                let filtered = column.filtered();
                let projection = column.stream();
                let next = if projection.needs_record() {
                    Prepared::StrictGet
                } else if let Some(reducer) = consumer.filter(JsonReduction::reads_cells) {
                    // get already emits the cells consumed by the fold.
                    // Defer reading until its turn, including argument checks.
                    let next = reduce(projection, reducer)?
                        .after_pass()
                        .after_where(filtered);
                    return Ok(Some((PipelineData::Empty, next)));
                } else {
                    Prepared::Pass(None)
                };
                (projection, next.after_where(filtered))
            }
            Self::Slice(mut slice) => (
                RowProjection::Reduce(slice.project()),
                Prepared::Slice(slice),
            ),
            Self::Reduce(mut reducer, filter) => {
                let filtered = filter.is_some();
                let Some(projection) = reducer.stream_projection(filter) else {
                    return Ok(None);
                };
                let next = reduce(projection, reducer)?.after_where(filtered);
                return Ok(Some((PipelineData::Empty, next)));
            }
        };
        let rows = vb::projected_stream(name, source, projection, read_ahead, vb::StreamRows)?;
        Ok(Some((rows, next)))
    }

    /// Whole-document work is tentative until the last byte validates.
    fn document(self, bytes: &mut [u8]) -> Option<(PipelineData, Prepared)> {
        Some(match self {
            Self::Sort(plan) => {
                let (rows, source) = plan.document(bytes)?;
                (rows, Prepared::Sort(source))
            }
            Self::Get(column, consumer) => {
                let filtered = column.filtered();
                match column.document(bytes, consumer)? {
                    vb::ColumnData::Cells(cells) => (
                        PipelineData::Values(cells),
                        Prepared::Pass(None).after_where(filtered),
                    ),
                    vb::ColumnData::Reduced(reducer) => (
                        PipelineData::Empty,
                        Prepared::Reduce(reducer).after_pass().after_where(filtered),
                    ),
                    vb::ColumnData::Filtered(row) => {
                        (PipelineData::Values(vec![row]), Prepared::Pass(None))
                    }
                }
            }
            Self::Slice(slice) => (
                PipelineData::Empty,
                Prepared::Reduce(slice.document(bytes)?).after_pass(),
            ),
            Self::Reduce(reducer, filter) => {
                let filtered = filter.is_some();
                (
                    PipelineData::Empty,
                    Prepared::Reduce(reducer.decode(bytes, filter)?).after_where(filtered),
                )
            }
        })
    }
}

/// A single foreground stream ending in a numeric result needs neither
/// variables nor jobs. Only accept literal words with known field boundaries.
/// A fresh CLI has no aliases, function overrides or bound closures. Reject
/// names subject to system-command routing even if PATH currently looks empty.
fn literal_stage(command: &Command) -> Option<(&str, Vec<String>)> {
    use crate::parser::ast::WordPart::{Literal, SingleQuoted};
    let Command::Simple(simple) = command else {
        return None;
    };
    if !simple.assignments.is_empty() || !simple.redirects.is_empty() {
        return None;
    }
    let (head, words) = simple.words.split_first()?;
    let [Literal(name)] = head.as_slice() else {
        return None;
    };
    if shadowing::get(name).is_some() || !vb::is_value_aware_in_pipeline(name) {
        return None;
    }
    let mut args = Vec::with_capacity(words.len());
    for word in words {
        args.push(match word.as_slice() {
            [Literal(s)] if !s.is_empty() => s.clone(),
            [SingleQuoted(s)] => s.clone(),
            _ => return None,
        });
    }
    crate::signature::SIGNATURES
        .get(name.as_str())?
        .validate_args(&args)
        .ok()?;
    Some((name, args))
}

/// Planning must finish before opening a file or reading fd 0. In particular
/// an invalid consumer takes the normal path, preserving error precedence.
pub(super) fn standalone(commands: &[Command]) -> Option<i32> {
    use crate::{pipeline_data, signal};
    use std::io::IsTerminal;
    let [reader, middle @ .., last] = commands else {
        return None;
    };
    if middle.len() > 1 || !signal::is_cli() {
        return None;
    }
    let (name @ ("from-ndjson" | "from-csv" | "from-json"), args) = literal_stage(reader)? else {
        return None;
    };
    let source = vb::reader_args(name, &args).ok()?;
    if (name == "from-json" && !source.stream)
        || (source.path.is_none() && std::io::stdin().is_terminal())
    {
        return None;
    }
    let (op @ ("math" | "count" | "length"), params) = literal_stage(last)? else {
        return None;
    };
    let mut reducer = JsonReduction::new(op, &params)?;
    let filter = if let [predicate] = middle {
        let ("where", args) = literal_stage(predicate)? else {
            return None;
        };
        let [key, op, rhs] = args.as_slice() else {
            return None;
        };
        Some(FieldComparison::new(key, op, rhs)?)
    } else {
        None
    };
    let projection = reducer.stream_projection(filter)?;
    if let Some(status) = signal::take_pending_status() {
        return Some(status);
    }
    pipeline_data::clear_stream_failure();
    let result = vb::projected_stream(
        name,
        &source,
        projection,
        true,
        vb::ReduceRows { stage: 0, reducer },
    )
    .and_then(|read| read())
    .and_then(JsonReduction::finish_standalone);
    let status = match result {
        Ok(data) => match data.write_to_stdout() {
            Ok(()) => 0,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::Interrupted {
                    eprintln!("jsh: {error}");
                }
                1
            }
        },
        Err(status) => {
            if let Some(error) = pipeline_data::take_stream_error() {
                eprintln!("jsh: {error}");
            }
            status
        }
    };
    Some(signal::take_pending_status().unwrap_or(status))
}
