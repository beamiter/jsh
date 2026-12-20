//! Exact order statistics. Plan the requested ranks once and partition
//! each sample buffer in place, without sorting it or copying its values.
use super::{median, NumericValue};

#[derive(Clone, Copy)]
pub(super) enum OrderStatistic {
    Median,
    Percentile(u8),
}

impl OrderStatistic {
    pub(super) fn parse(op: &str) -> Option<Self> {
        if op == "median" {
            return Some(Self::Median);
        }
        let digits = op.strip_prefix('p')?;
        if digits.len() > 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let p = digits.parse::<u8>().ok()?;
        (p <= 100).then_some(Self::Percentile(p))
    }

    pub(super) fn select(self, samples: &mut [NumericValue]) -> NumericValue {
        match self {
            Self::Median => median(samples),
            Self::Percentile(p) => {
                let index = nearest(p, samples.len());
                *samples.select_nth_unstable_by(index, compare).1
            }
        }
    }
}

// Use integer ranks even for counts above the precision of f64.
// p0 selects the first sample, as does p1 in a small group.
fn nearest(p: u8, count: usize) -> usize {
    let rank = (u128::from(p) * count as u128).div_ceil(100);
    (rank as usize).saturating_sub(1)
}

fn compare(a: &NumericValue, b: &NumericValue) -> std::cmp::Ordering {
    a.sort_order(*b).then_with(|| {
        // Equal numbers can have different JSON representations. Make
        // the selected type independent of earlier partitions.
        matches!(a, NumericValue::Float(_)).cmp(&matches!(b, NumericValue::Float(_)))
    })
}

pub(super) struct SamplePlan {
    pub(super) metric: usize,
    median: Option<usize>,
    ranks: Vec<(u8, usize)>,
}

impl SamplePlan {
    pub(super) fn new(metric: usize) -> Self {
        Self {
            metric,
            median: None,
            ranks: Vec::new(),
        }
    }

    pub(super) fn add(&mut self, statistic: OrderStatistic, output: usize) {
        match statistic {
            OrderStatistic::Median => self.median = Some(output),
            OrderStatistic::Percentile(p) => self.ranks.push((p, output)),
        }
    }

    pub(super) fn prepare(mut self) -> Self {
        self.ranks.sort_unstable_by_key(|&(p, _)| p);
        self
    }

    pub(super) fn fill(
        &self,
        samples: &mut [NumericValue],
        mut emit: impl FnMut(usize, NumericValue),
    ) {
        if samples.is_empty() {
            return;
        }
        // Preserve the exact result of a standalone median, including
        // ties between large integers and floating-point values.
        if let Some(output) = self.median {
            emit(output, median(samples));
        }
        partition(samples, 0, samples.len(), &self.ranks, &mut emit);
    }
}

/// Split the requests at their middle rank. Each recursive step visits
/// only the relevant partition, for O(n log(k + 1)) work across k ranks.
/// Several percentiles may denote the same observation in a small group.
fn partition(
    samples: &mut [NumericValue],
    offset: usize,
    total: usize,
    ranks: &[(u8, usize)],
    emit: &mut impl FnMut(usize, NumericValue),
) {
    if ranks.is_empty() {
        return;
    }
    let middle = ranks.len() / 2;
    let rank = nearest(ranks[middle].0, total);
    let (left, value, right) = samples.select_nth_unstable_by(rank - offset, compare);
    let mut lo = middle;
    let mut hi = middle + 1;
    while lo > 0 && nearest(ranks[lo - 1].0, total) == rank {
        lo -= 1;
    }
    while hi < ranks.len() && nearest(ranks[hi].0, total) == rank {
        hi += 1;
    }
    for &(_, output) in &ranks[lo..hi] {
        emit(output, *value);
    }
    partition(left, offset, total, &ranks[..lo], emit);
    partition(right, rank + 1, total, &ranks[hi..], emit);
}
