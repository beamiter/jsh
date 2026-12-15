//! Ordered parallel maps over pure expressions. Each batch is joined before
//! the iterator yields, so no worker can survive into shell code or a fork.
use super::{
    lookup_closure, vb_each, ClosureStage, ClosureStageMode, PipelineData, ShellState, Value,
    ValueStream,
};
use crate::closure_expr::{MapSize, RowExpr};
use crate::pipeline_data::{
    record_stream_failure, take_stream_error, take_stream_failure, StreamFailure,
};
use crate::value::NumericValue;
use std::thread;

const MAX_THREADS: usize = 64;
const BATCH_ROWS: usize = 16 * 1024;
const BATCH_BYTES: usize = 4 * 1024 * 1024;
const ROWS_PER_WORKER: usize = 1024;

pub(crate) struct Options {
    pub(crate) closure: usize,
    pub(crate) keep_empty: bool,
    threads: Option<usize>,
}

pub(crate) fn parallel_options(args: &[String]) -> Result<Options, &'static str> {
    let mut keep_empty = false;
    let mut closure = None;
    let mut threads = None;
    let mut args = args.iter().enumerate();
    while let Some((index, arg)) = args.next() {
        let count = match arg.as_str() {
            "-k" | "--keep-empty" => {
                keep_empty = true;
                continue;
            }
            "-t" | "--threads" => args.next().map(|(_, value)| value.as_str()),
            flag if flag.starts_with("--threads=") => flag.strip_prefix("--threads="),
            flag if flag.starts_with('-') => return Err("unknown option"),
            _ if closure.is_none() => {
                closure = Some(index);
                continue;
            }
            _ => return Err("expected exactly one closure"),
        };
        threads = Some(
            count
                .and_then(|s| s.parse().ok())
                .filter(|n| (1..=MAX_THREADS).contains(n))
                .ok_or("thread count must be an integer from 1 to 64")?,
        );
    }
    Ok(Options {
        closure: closure.ok_or("missing closure")?,
        keep_empty,
        threads,
    })
}

pub(super) fn vb_par_each(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    // The standalone iterator API cannot predict how far a consumer reads.
    par_each(input, args, state, false)
}

pub(crate) fn par_each(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
    batch: bool,
) -> Result<PipelineData, i32> {
    let options = parallel_options(args).map_err(|detail| {
        eprintln!("par-each: {detail} (usage: par-each [-k] [-t N] {{|x| ...}})");
        2
    })?;
    let arg = &args[options.closure];
    let closure = lookup_closure(Some(arg), state).ok_or_else(|| {
        eprintln!("par-each: expected a closure");
        2
    })?;
    let expression = match crate::closure_expr::compile(&closure.body_src) {
        Ok(Some(expression)) => expression,
        Ok(None) => {
            // Shell bodies use the foreground evaluator and its original scope.
            let mut sequential = vec![arg.clone()];
            if options.keep_empty {
                sequential.push("-k".to_owned());
            }
            return vb_each(input, &sequential, state);
        }
        Err(message) => {
            // An empty collection has no expression to evaluate.
            let mut source = input.into_value_iter()?;
            if source.next().is_none() {
                crate::pipeline_data::check_stream_completion()?;
                return Ok(PipelineData::Values(Vec::new()));
            }
            state.set_error(message.clone(), 1);
            eprintln!("jsh: {message}");
            return Err(1);
        }
    };
    let expression = expression.bind_row(closure);
    let keep_empty = options.keep_empty;
    let streamed = input.is_stream();
    let source = input.into_value_iter()?;
    // Avoid staging, distributing and joining short arithmetic chains.
    // Keep prefix and live streams sequential too, so no later row is
    // read speculatively.
    let threads = if streamed && (!batch || expression.is_simple_arithmetic()) {
        1
    } else {
        options.threads.unwrap_or_else(|| {
            thread::available_parallelism()
                .map_or(1, usize::from)
                .min(MAX_THREADS)
        })
    };
    if streamed && threads == 1 {
        return Ok(PipelineData::Stream(Box::new(ClosureStage {
            source,
            expression,
            mode: ClosureStageMode::Map { keep_empty },
            finished: false,
        })));
    }
    let mapped = ParallelMap {
        source,
        size: expression.map_size(),
        expression,
        threads,
        keep_empty,
        rows: Vec::new(),
        cursor: 0,
        finished: false,
        error: None,
    };
    if streamed {
        return Ok(PipelineData::Stream(Box::new(mapped)));
    }
    // Collections still render as tables and fail before exposing any row.
    let rows = mapped.collect();
    if let Some(message) = take_stream_failure() {
        eprintln!("jsh: {message}");
        state.set_error(message, 1);
        return Err(1);
    }
    crate::pipeline_data::check_stream_completion()?;
    Ok(PipelineData::Values(rows))
}

struct ParallelMap {
    source: ValueStream,
    size: MapSize,
    expression: RowExpr,
    threads: usize,
    keep_empty: bool,
    rows: Vec<Value>,
    cursor: usize,
    finished: bool,
    error: Option<StreamFailure>,
}

impl Iterator for ParallelMap {
    type Item = Value;

    fn next(&mut self) -> Option<Value> {
        loop {
            if crate::signal::pending_status().is_some() {
                return None;
            }
            if let Some(value) = self.rows.get_mut(self.cursor) {
                self.cursor += 1;
                if self.keep_empty || !matches!(value, Value::Null) {
                    return Some(std::mem::replace(value, Value::Null));
                }
                continue;
            }
            if self.finished {
                if let Some(error) = self.error.take() {
                    record_stream_failure(error);
                }
                return None;
            }
            self.fill_batch();
        }
    }
}

impl ParallelMap {
    fn fill_batch(&mut self) {
        self.rows.clear();
        self.cursor = 0;
        let mut bytes = 0;
        while self.rows.len() < BATCH_ROWS && bytes < BATCH_BYTES {
            let Some(row) = self.source.next() else {
                // A failed producer comes *after* the rows it produced.
                // Defer its error until those rows have been evaluated.
                self.error = take_stream_error();
                self.finished = true;
                break;
            };
            bytes = self.size.batch_bytes(&row).saturating_add(bytes);
            self.rows.push(row);
        }
        if self.rows.is_empty() || crate::signal::pending_status().is_some() {
            return;
        }
        if let Err((index, error)) = evaluate_batch(&mut self.rows, self.threads, &self.expression)
        {
            self.rows.truncate(index);
            self.error = Some(error.into());
            self.finished = true;
        }
    }
}

fn evaluate_batch(
    rows: &mut [Value],
    threads: usize,
    expression: &RowExpr,
) -> Result<(), (usize, String)> {
    let workers = threads.min(rows.len().div_ceil(ROWS_PER_WORKER));
    let evaluate = |start: usize, chunk: &mut [Value]| {
        for (index, row) in chunk.iter_mut().enumerate() {
            if crate::signal::pending_status().is_some() {
                break;
            }
            if let Value::Int(input) = row {
                if let Some(result) = expression.evaluate_integer(*input) {
                    match result {
                        Ok(NumericValue::Int(n)) => *input = n,
                        Ok(NumericValue::Float(n)) => *row = Value::Float(n),
                        Err(message) => return Err((start + index, message.to_owned())),
                    }
                    continue;
                }
            }
            *row = expression
                .evaluate(row)
                .map_err(|message| (start + index, message))?;
        }
        Ok(())
    };
    if workers <= 1 {
        return evaluate(0, rows);
    }

    thread::scope(|scope| {
        let chunk_size = rows.len().div_ceil(workers);
        let (first, rest) = rows.split_at_mut(chunk_size);
        let mut handles = Vec::with_capacity(workers - 1);
        for (index, chunk) in rest.chunks_mut(chunk_size).enumerate() {
            let start = (index + 1) * chunk_size;
            let handle = thread::Builder::new()
                .name(format!("jsh-par-each-{}", index + 1))
                .spawn_scoped(scope, move || evaluate(start, chunk))
                .map_err(|error| {
                    (
                        0,
                        format!("par-each: could not start worker thread: {error}"),
                    )
                })?;
            handles.push((start, handle));
        }
        // The caller handles the first chunk. Join every worker in input
        // order so the earliest failing expression wins on every run.
        let mut result = evaluate(0, first);
        for (start, handle) in handles {
            let status = handle
                .join()
                .unwrap_or_else(|_| Err((start, "par-each: worker thread panicked".into())));
            result = result.and(status);
        }
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::ClosureData;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn large_captured_results_limit_the_batch_before_mapping() {
        let captured = Value::String("x".repeat(BATCH_BYTES / 4));
        for body in [
            "$large",
            "$large + $large",
            "if $n > 0 { $large } else { null }",
            "match $n { 1 => $large, _ => null }",
        ] {
            let mut state = ShellState::new(false);
            state.let_vars.insert(
                "mapfn".into(),
                Value::Closure(Arc::new(ClosureData {
                    params: vec!["n".into()],
                    body_src: body.into(),
                    captured: [("large".into(), captured.clone())].into(),
                })),
            );
            let seen = Arc::new(AtomicUsize::new(0));
            let counter = seen.clone();
            let input = (1..=64).map(move |i| {
                assert!(counter.fetch_add(1, Ordering::Relaxed) < 4);
                Value::Int(i)
            });
            let mapped = par_each(
                PipelineData::Stream(Box::new(input)),
                &["-t".into(), "2".into(), "mapfn".into()],
                &mut state,
                true,
            )
            .unwrap();
            let first = mapped.into_value_iter().unwrap().next().unwrap();
            let copies = if body.contains('+') { 2 } else { 1 };
            assert_eq!(seen.load(Ordering::Relaxed), 4 / copies, "{body}");
            assert!(matches!(first, Value::String(s) if s.len() == BATCH_BYTES / 4 * copies));
        }
    }

    #[test]
    fn estimates_only_count_reachable_captures_and_respect_parameter_shadowing() {
        let closure = ClosureData {
            params: vec!["n".into()],
            body_src: String::new(),
            captured: [("n".into(), Value::String("x".repeat(8192)))].into(),
        };
        let row = Value::String("row".repeat(1024));
        let size = |body: &str| {
            crate::closure_expr::compile(body)
                .unwrap()
                .unwrap()
                .map_size(&closure)
                .batch_bytes(&row)
        };
        assert_eq!(size("$n"), row.estimated_size());
        assert_eq!(size("$n + $in"), 2 * row.estimated_size());
        assert_eq!(size("$n > 0"), row.estimated_size());
    }
}
