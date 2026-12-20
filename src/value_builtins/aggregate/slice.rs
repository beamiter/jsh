//! Fuse a row slice with a numeric fold. Missing and nonnumeric cells still
//! occupy a row in the window. Only remove them when updating the fold.
use super::{
    numeric_sample, Accumulator, Fold, JsonReduction, NumericReduction, Reduction, StreamProjection,
};
use crate::pipeline_data::{check_stream_completion, PipelineData};
use crate::value::{json_count, NumberProjection, NumericValue};
use std::collections::VecDeque;

#[derive(Clone, Copy)]
enum Slice {
    Take(usize),
    Skip(usize),
    Last(usize),
    Drop(usize),
}

impl Slice {
    fn len(self, total: usize) -> usize {
        match self {
            Self::Take(n) | Self::Last(n) => total.min(n),
            Self::Skip(n) | Self::Drop(n) => total.saturating_sub(n),
        }
    }
}

pub(crate) struct SliceReduction {
    slice: Slice,
    numeric: NumericReduction,
}

impl SliceReduction {
    pub(crate) fn new(name: &str, args: &[String], consumer: JsonReduction) -> Option<Self> {
        let Reduction::Numeric(numeric) = consumer.0 else {
            return None;
        };
        let n = super::super::row_count(args)?;
        let slice = match name {
            "take" | "first" => Slice::Take(n),
            "skip" => Slice::Skip(n),
            "last" => Slice::Last(n),
            "drop" => Slice::Drop(n),
            _ => return None,
        };
        Some(Self { slice, numeric })
    }

    /// Move the field lookup into the reader. A slice of any other stream
    /// keeps the lookup here and reads the actual records instead.
    pub(crate) fn project(&mut self) -> StreamProjection {
        self.numeric.project()
    }

    pub(crate) fn document(mut self, bytes: &mut [u8]) -> Option<JsonReduction> {
        if matches!(self.numeric.acc.fold, Fold::Count) {
            self.numeric.acc.n = self.slice.len(json_count(bytes)?) as u64;
        } else {
            // A large tail of a buffered document costs one validation pass
            // to locate. Revisit the bytes, keeping no window of samples.
            const MAX_BUFFERED_SAMPLES: usize = 4096;
            self.slice = match self.slice {
                Slice::Last(n) if n > MAX_BUFFERED_SAMPLES => {
                    Slice::Skip(json_count(bytes)?.saturating_sub(n))
                }
                Slice::Drop(n) if n > MAX_BUFFERED_SAMPLES => {
                    Slice::Take(json_count(bytes)?.saturating_sub(n))
                }
                other => other,
            };
            let projection = self
                .numeric
                .field
                .as_deref()
                .map_or(NumberProjection::Scalar, NumberProjection::Field);
            let mut window = Window::new(self.slice, &mut self.numeric.acc);
            if !projection.project_array(bytes, |sample| window.push(sample)) {
                return None;
            }
            window.finish();
        }
        Some(JsonReduction(Reduction::Numeric(self.numeric)))
    }

    pub(crate) fn stream(mut self, input: PipelineData) -> Result<JsonReduction, i32> {
        // Only a prefix can stop before EOF. Even last 0 must observe errors
        // in the source. Never allocate from an untrusted limit up front.
        let limit = match self.slice {
            Slice::Take(n) => n,
            _ => usize::MAX,
        };
        let rows = input.into_prefix_iter()?.take(limit);
        if matches!(self.numeric.acc.fold, Fold::Count) {
            self.numeric.acc.n = self.slice.len(rows.count()) as u64;
        } else {
            let mut window = Window::new(self.slice, &mut self.numeric.acc);
            for row in rows {
                window.push(numeric_sample(&row, self.numeric.field.as_deref()));
            }
            check_stream_completion()?;
            window.finish();
        }
        check_stream_completion()?;
        Ok(JsonReduction(Reduction::Numeric(self.numeric)))
    }
}

struct Window<'a> {
    slice: Slice,
    acc: &'a mut Accumulator,
    tail: VecDeque<Option<NumericValue>>,
}

impl<'a> Window<'a> {
    fn new(slice: Slice, acc: &'a mut Accumulator) -> Self {
        Self {
            slice,
            acc,
            tail: VecDeque::new(),
        }
    }

    fn push(&mut self, sample: Option<NumericValue>) {
        let selected = match &mut self.slice {
            Slice::Take(0) | Slice::Last(0) => return,
            Slice::Take(n) => {
                *n -= 1;
                sample
            }
            Slice::Skip(0) | Slice::Drop(0) => sample,
            Slice::Skip(n) => {
                *n -= 1;
                return;
            }
            Slice::Last(n) | Slice::Drop(n) => {
                let displaced = if self.tail.len() == *n {
                    self.tail.pop_front().flatten()
                } else {
                    None
                };
                self.tail.push_back(sample);
                if matches!(self.slice, Slice::Last(_)) {
                    return;
                }
                displaced
            }
        };
        if let Some(value) = selected {
            self.acc.add(value);
        }
    }

    fn finish(self) {
        if !matches!(self.slice, Slice::Last(_)) {
            return;
        }
        if let Fold::Order(_, samples) = &mut self.acc.fold {
            // Last has not fed the accumulator yet. Convert its deque to a
            // Vec and compact the numeric cells in place. FilterMap allows
            // Vec to reuse this allocation, while Flatten needs a second one.
            #[allow(clippy::filter_map_identity)]
            let selected: Vec<_> = Vec::from(self.tail)
                .into_iter()
                .filter_map(std::convert::identity)
                .collect();
            self.acc.n = selected.len() as u64;
            *samples = selected;
        } else {
            for number in self.tail.into_iter().flatten() {
                self.acc.add(number);
            }
        }
    }
}
