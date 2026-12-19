//! Stable ordering for both full sorts and bounded head/tail queries.
use super::{PipelineData, RecordField, ShellState, Value};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SortLimit {
    First(usize),
    Last(usize),
}

struct SortOrder<'a> {
    fields: Vec<RecordField<&'a str>>,
    reverse: bool,
}

impl<'a> SortOrder<'a> {
    fn parse(name: &str, args: &'a [String]) -> Result<Self, i32> {
        let mut fields = Vec::new();
        let mut reverse = false;
        let mut options = true;
        for arg in args {
            match arg.as_str() {
                "-r" | "--reverse" if options => reverse = true,
                "--" if name == "sort-by" && options => options = false,
                field if name == "sort-by" => fields.push(RecordField::new(field)),
                _ => {}
            }
        }
        if name == "sort-by" && fields.is_empty() {
            eprintln!("Usage: sort-by [-r|--reverse] [--] <field> [field ...]");
            return Err(1);
        }
        Ok(Self { fields, reverse })
    }

    fn sort_all(&self, rows: &mut [Value]) {
        // Sorting compact numeric keys avoids repeatedly looking up the same
        // fields, parsing numeric strings and moving whole records. Keep the
        // normal stable sort for small inputs, mixed keys and multi-key sorts.
        if let [field] = self.fields.as_slice() {
            if rows.len() >= 64 && self.sort_numbers(rows, field) {
                return;
            }
        }
        rows.sort_by(|a, b| self.compare(a, b));
    }

    fn sort_numbers(&self, rows: &mut [Value], field: &RecordField<&str>) -> bool {
        let mut keys = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            let Some(number) = field.get(row).and_then(Value::as_number) else {
                return false;
            };
            if index == 0 {
                keys.reserve_exact(rows.len());
            }
            keys.push((number, index));
        }
        keys.sort_unstable_by(|(a, i), (b, j)| {
            let order = if self.reverse {
                b.sort_order(*a)
            } else {
                a.sort_order(*b)
            };
            order.then_with(|| i.cmp(j))
        });

        // Each index points from a destination to its original source.
        // Follow each cycle once, marking completed slots as fixed points.
        for start in 0..keys.len() {
            let mut dest = start;
            loop {
                let src = std::mem::replace(&mut keys[dest].1, dest);
                if src == start {
                    break;
                }
                rows.swap(dest, src);
                dest = src;
            }
        }
        true
    }

    #[inline]
    fn compare(&self, a: &Value, b: &Value) -> Ordering {
        let order = if self.fields.is_empty() {
            // Keep integer streams on the same direct path as integer fields.
            // Mixed numeric types still need the exact cross-type comparison.
            match (a, b) {
                (Value::Int(x), Value::Int(y)) => x.cmp(y),
                _ => a.compare_for_sort(b),
            }
        } else {
            self.fields
                .iter()
                .map(|field| match (field.get(a), field.get(b)) {
                    (None, None) => Ordering::Equal,
                    (None, Some(_)) => Ordering::Less,
                    (Some(_), None) => Ordering::Greater,
                    (Some(Value::Int(x)), Some(Value::Int(y))) => x.cmp(y),
                    (Some(x), Some(y)) => x.compare_for_sort(y),
                })
                .find(|ord| !ord.is_eq())
                .unwrap_or(Ordering::Equal)
        };
        if self.reverse {
            order.reverse()
        } else {
            order
        }
    }
}

// The largest entry is the first one to evict. Original position breaks ties
// even across the cutoff. For a tail query, reverse the *entire* stable order,
// including positions, then restore it after extracting the heap.
struct Entry<'a> {
    row: Value,
    position: usize,
    order: &'a SortOrder<'a>,
    tail: bool,
}

impl Ord for Entry<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        let order = self
            .order
            .compare(&self.row, &other.row)
            .then_with(|| self.position.cmp(&other.position));
        if self.tail {
            order.reverse()
        } else {
            order
        }
    }
}

impl PartialOrd for Entry<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Entry<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for Entry<'_> {}

pub(crate) fn sort(
    input: PipelineData,
    name: &str,
    args: &[String],
    limit: Option<SortLimit>,
) -> Result<PipelineData, i32> {
    let order = SortOrder::parse(name, args)?;
    let limit = limit.filter(|limit| {
        let (SortLimit::First(n) | SortLimit::Last(n)) = *limit;
        // A materialized input already fits. Reuse its allocation and
        // stable sort instead of copying every row into a heap.
        !matches!(&input, PipelineData::Values(rows) if rows.len() <= n)
    });
    let (size, tail) = match limit {
        Some(SortLimit::First(n)) => (n, false),
        Some(SortLimit::Last(n)) => (n, true),
        None => {
            let mut rows = input.into_values()?;
            order.sort_all(&mut rows);
            return Ok(PipelineData::Values(rows));
        }
    };
    // Never allocate from the count. Even usize::MAX is valid on a small
    // input. A sort remains a full-input barrier, including for a zero limit,
    // so a late upstream failure cannot turn into a successful empty result.
    let mut entries = input
        .into_value_iter()?
        .enumerate()
        .map(|(position, row)| Entry {
            row,
            position,
            order: &order,
            tail,
        });
    // Build the first heap in linear time. Push into a fresh Vec without
    // trusting the requested count or the iterator's size hint.
    let mut initial = Vec::new();
    for entry in entries.by_ref().take(size) {
        initial.push(entry);
    }
    // When the source is ordered from worst to best, the oldest row in
    // the window is always the next to evict. Use the initial allocation
    // as a ring until that ordering breaks, then continue with the heap.
    if size > 1 && initial.len() == size && initial.windows(2).all(|pair| pair[0] > pair[1]) {
        let mut worst = 0;
        loop {
            let Some(entry) = entries.next() else {
                crate::pipeline_data::check_stream_completion()?;
                // The ring still runs from worst to best, the opposite of
                // the heap's ascending output.
                initial.rotate_left(worst);
                return Ok(ordered_rows(initial, !tail));
            };
            let best = if worst == 0 { size - 1 } else { worst - 1 };
            if entry > initial[best] {
                if entry < initial[worst] {
                    initial[worst] = entry;
                }
                break;
            }
            initial[worst] = entry;
            worst += 1;
            if worst == size {
                worst = 0;
            }
        }
    }
    let mut heap = BinaryHeap::from(initial);
    for entry in entries {
        if heap.peek().is_some_and(|worst| entry < *worst) {
            *heap.peek_mut().unwrap() = entry;
        }
    }
    crate::pipeline_data::check_stream_completion()?;
    Ok(ordered_rows(heap.into_sorted_vec(), tail))
}

fn ordered_rows(mut rows: Vec<Entry<'_>>, reverse: bool) -> PipelineData {
    if reverse {
        rows.reverse();
    }
    PipelineData::Values(rows.into_iter().map(|e| e.row).collect())
}

pub(super) fn vb_sort(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    sort(input, "sort", args, None)
}

pub(super) fn vb_sort_by(
    input: PipelineData,
    args: &[String],
    _state: &mut ShellState,
) -> Result<PipelineData, i32> {
    sort(input, "sort-by", args, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::ClosureData;
    use indexmap::indexmap;
    use std::sync::Arc;

    #[test]
    fn bounded_sorts_match_stable_full_sort_including_at_tie_boundaries() {
        let keys = [
            Value::Null,
            Value::Bool(true),
            Value::Int(1),
            Value::Float(1.0),
            Value::String("1".into()),
            Value::Float(f64::NAN),
            Value::Float(f64::INFINITY),
            Value::Int(9_007_199_254_740_993),
            Value::Float(9_007_199_254_740_992.0),
            Value::String("一".into()),
            Value::List(vec![]),
        ];
        let rows: Vec<_> = (0..137)
            .map(|i| {
                let mut fields =
                    indexmap! { "id".into() => Value::Int(i), "b".into() => Value::Int(i % 3) };
                if i % 7 != 0 {
                    fields.insert("-r".into(), keys[i as usize * 13 % keys.len()].clone());
                }
                Value::Record(fields)
            })
            .collect();
        let ids = |out: PipelineData| {
            out.into_values()
                .unwrap()
                .into_iter()
                .map(|v| v.get("id").unwrap().clone())
                .collect::<Vec<_>>()
        };
        for args in [
            vec!["--", "-r"],
            vec!["-r", "--", "-r"],
            vec!["--reverse", "--", "-r", "b"],
        ] {
            let args = args.into_iter().map(String::from).collect::<Vec<_>>();
            let full =
                ids(sort(PipelineData::Values(rows.clone()), "sort-by", &args, None).unwrap());
            for n in [0, 1, 2, 6, 11, 42, 136, 137, usize::MAX] {
                for (limit, expected) in [
                    (SortLimit::First(n), &full[..n.min(full.len())]),
                    (SortLimit::Last(n), &full[full.len().saturating_sub(n)..]),
                ] {
                    for source in [
                        PipelineData::Stream(Box::new(rows.clone().into_iter())),
                        PipelineData::Values(rows.clone()),
                    ] {
                        assert_eq!(
                            ids(sort(source, "sort-by", &args, Some(limit)).unwrap()),
                            expected
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn retained_rows_never_exceed_requested_window() {
        let payload = Arc::new(ClosureData {
            params: vec![],
            body_src: String::new(),
            captured: Default::default(),
        });
        for limit in [SortLimit::First(5), SortLimit::Last(5)] {
            let probe = Arc::clone(&payload);
            let input = (0..10000).map(move |i| {
                assert!(Arc::strong_count(&probe) <= 7);
                Value::Record(indexmap! {
                    "n".into() => Value::Int(i % 73),
                    "probe".into() => Value::Closure(Arc::clone(&probe)),
                })
            });
            let result = sort(
                PipelineData::Stream(Box::new(input)),
                "sort-by",
                &["n".into()],
                Some(limit),
            )
            .unwrap();
            assert_eq!(result.into_values().unwrap().len(), 5);
            assert_eq!(Arc::strong_count(&payload), 1);
        }
    }
}
