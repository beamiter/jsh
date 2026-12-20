//! Stable ordering for both full sorts and bounded head/tail queries.
use super::{PipelineData, RecordField, ShellState, Value};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

mod projection;
pub(super) use projection::RecordOrder;
pub(crate) use projection::{SortPlan, SortSource};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SortLimit {
    First(usize),
    Last(usize),
}

impl SortLimit {
    pub(crate) fn size(self) -> usize {
        let (Self::First(n) | Self::Last(n)) = self;
        n
    }
}

struct SortOrder<'a> {
    fields: Vec<RecordField<&'a str>>,
    reverse: bool,
}

impl<'a> SortOrder<'a> {
    fn from_args(name: &str, args: &'a [String]) -> Self {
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
        Self { fields, reverse }
    }

    fn parse(name: &str, args: &'a [String]) -> Result<Self, i32> {
        let order = Self::from_args(name, args);
        if name == "sort-by" && order.fields.is_empty() {
            eprintln!("Usage: sort-by [-r|--reverse] [--] <field> [field ...]");
            return Err(1);
        }
        Ok(order)
    }

    fn sort_all(&self, rows: &mut [Value]) {
        if rows.len() >= 64 {
            let cached = match self.fields.as_slice() {
                [field] => self.sort_keys(rows, Some(field)),
                [] if matches!(rows.first(), Some(Value::String(_) | Value::Float(_))) => {
                    self.sort_keys(rows, None)
                }
                _ => false,
            };
            if cached {
                return;
            }
        }
        rows.sort_by(|a, b| self.compare(a, b));
    }

    fn sort_keys(&self, rows: &mut [Value], field: Option<&RecordField<&str>>) -> bool {
        let mut keys = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            let value = match field {
                Some(field) => field.get(row),
                None => Some(row),
            };
            let Some(key) = ScalarKey::new(value) else {
                return false;
            };
            if index == 0 {
                keys.reserve_exact(rows.len());
            }
            keys.push((key, index));
        }
        keys.sort_unstable_by(|(a, i), (b, j)| {
            let order = if self.reverse {
                b.compare(*a)
            } else {
                a.compare(*b)
            };
            order.then_with(|| i.cmp(j))
        });

        // Each index points from a destination to its original source.
        // Follow each cycle once, marking completed slots as fixed points.
        let mut sources: Vec<_> = keys.into_iter().map(|(_, i)| i).collect();
        for start in 0..sources.len() {
            let mut dest = start;
            loop {
                let src = std::mem::replace(&mut sources[dest], dest);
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
                .map(|field| compare_fields(field.get(a), field.get(b)))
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

#[inline]
fn compare_fields(a: Option<&Value>, b: Option<&Value>) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Less,
        (Some(_), None) => Ordering::Greater,
        (Some(Value::Int(x)), Some(Value::Int(y))) => x.cmp(y),
        (Some(x), Some(y)) => x.compare_for_sort(y),
    }
}

/// Cache one scalar comparison per input row. Text keys borrow their
/// backing strings until the permutation is ready. Compound values still
/// use Value's display comparison, so no extra formatted rows are retained.
#[derive(Clone, Copy)]
enum ScalarKey<'a> {
    Missing,
    Null,
    Number(crate::value::NumericValue),
    Text(&'a str),
}

impl<'a> ScalarKey<'a> {
    fn new(value: Option<&'a Value>) -> Option<Self> {
        Some(match value {
            None => Self::Missing,
            Some(Value::Null) => Self::Null,
            Some(Value::String(text)) => {
                crate::value::NumericValue::parse(text).map_or(Self::Text(text), Self::Number)
            }
            Some(value) => Self::Number(value.as_number()?),
        })
    }

    fn compare(self, other: Self) -> Ordering {
        use ScalarKey::*;
        match (self, other) {
            (Missing, Missing) | (Null, Null) => Ordering::Equal,
            (Missing, _) | (Null, Number(_) | Text(_)) | (Number(_), Text(_)) => Ordering::Less,
            (Number(a), Number(b)) => a.sort_order(b),
            (Text(a), Text(b)) => a.cmp(b),
            _ => Ordering::Greater,
        }
    }
}

/// A raw record and a typed value share the same stable window. The order
/// is carried by every entry so a heap can compare its own elements.
trait RowOrder: Copy {
    type Row;
    fn compare_rows(self, a: &Self::Row, b: &Self::Row) -> Ordering;
}

impl RowOrder for &SortOrder<'_> {
    type Row = Value;
    fn compare_rows(self, a: &Value, b: &Value) -> Ordering {
        self.compare(a, b)
    }
}

// The largest entry is the first one to evict. Original position breaks ties
// even across the cutoff. For a tail query, reverse the *entire* stable order,
// including positions, then restore it after extracting the heap.
struct Entry<O: RowOrder> {
    row: O::Row,
    position: usize,
    order: O,
    tail: bool,
}

impl<O: RowOrder> Ord for Entry<O> {
    fn cmp(&self, other: &Self) -> Ordering {
        let order = self
            .order
            .compare_rows(&self.row, &other.row)
            .then_with(|| self.position.cmp(&other.position));
        if self.tail {
            order.reverse()
        } else {
            order
        }
    }
}

impl<O: RowOrder> PartialOrd for Entry<O> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<O: RowOrder> PartialEq for Entry<O> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl<O: RowOrder> Eq for Entry<O> {}

struct Window<O: RowOrder> {
    order: O,
    size: usize,
    tail: bool,
    position: usize,
    entries: Entries<O>,
}

enum Entries<O: RowOrder> {
    Ring { rows: Vec<Entry<O>>, worst: usize },
    Heap(BinaryHeap<Entry<O>>),
}

impl<O: RowOrder> Window<O> {
    fn new(order: O, limit: SortLimit) -> Self {
        Self {
            order,
            size: limit.size(),
            tail: matches!(limit, SortLimit::Last(_)),
            position: 0,
            // Never reserve from an unchecked count, even usize::MAX.
            entries: Entries::Ring {
                rows: Vec::new(),
                worst: 0,
            },
        }
    }

    /// Save a borrowed payload only if the row enters the window. An
    /// evicted row can donate its buffers without affecting the sort key.
    fn push(&mut self, row: O::Row, save: impl FnOnce(&mut O::Row, Option<&mut O::Row>)) {
        if self.size == 0 {
            return;
        }
        let mut entry = Entry {
            row,
            position: self.position,
            order: self.order,
            tail: self.tail,
        };
        self.position += 1;
        match &mut self.entries {
            Entries::Heap(heap) => {
                if heap.peek().is_some_and(|worst| entry < *worst) {
                    let mut worst = heap.peek_mut().unwrap();
                    save(&mut entry.row, Some(&mut worst.row));
                    *worst = entry;
                }
            }
            Entries::Ring { rows, worst } => {
                if rows.len() < self.size {
                    save(&mut entry.row, None);
                    rows.push(entry);
                    if rows.len() < self.size || rows.windows(2).all(|pair| pair[0] > pair[1]) {
                        return;
                    }
                } else {
                    // In a run ordered from worst to best, the oldest row
                    // is always the next to evict. Fall back on the first
                    // out-of-order key, keeping the initial allocation.
                    let best = if *worst == 0 {
                        self.size - 1
                    } else {
                        *worst - 1
                    };
                    if entry < rows[best] {
                        save(&mut entry.row, Some(&mut rows[*worst].row));
                        rows[*worst] = entry;
                        *worst += 1;
                        if *worst == self.size {
                            *worst = 0;
                        }
                        return;
                    }
                    if entry < rows[*worst] {
                        save(&mut entry.row, Some(&mut rows[*worst].row));
                        rows[*worst] = entry;
                    }
                }
                self.entries = Entries::Heap(BinaryHeap::from(std::mem::take(rows)));
            }
        }
    }

    fn sorted(self) -> impl Iterator<Item = O::Row> {
        let (mut entries, reverse) = match self.entries {
            Entries::Ring { mut rows, worst } if rows.len() == self.size => {
                rows.rotate_left(worst);
                (rows, !self.tail)
            }
            Entries::Ring { mut rows, .. } => {
                // All positions differ, so an unstable sort still preserves
                // the input order within equal keys.
                rows.sort_unstable();
                (rows, self.tail)
            }
            Entries::Heap(heap) => (heap.into_sorted_vec(), self.tail),
        };
        if reverse {
            entries.reverse();
        }
        entries.into_iter().map(|e| e.row)
    }
}

pub(crate) fn sort(
    input: PipelineData,
    name: &str,
    args: &[String],
    limit: Option<SortLimit>,
) -> Result<PipelineData, i32> {
    let order = SortOrder::parse(name, args)?;
    let limit = limit.filter(|limit| {
        // A materialized input already fits. Reuse its allocation and
        // stable sort instead of copying every row into a heap.
        !matches!(&input, PipelineData::Values(rows) if rows.len() <= limit.size())
    });
    let Some(limit) = limit else {
        let mut rows = input.into_values()?;
        order.sort_all(&mut rows);
        return Ok(PipelineData::Values(rows));
    };
    limited_sort(input, &order, limit)
}

fn limited_sort(
    input: PipelineData,
    order: &SortOrder<'_>,
    limit: SortLimit,
) -> Result<PipelineData, i32> {
    // A sort remains a full-input barrier, including for a zero limit,
    // so a late upstream failure cannot turn into a successful empty result.
    let mut window = Window::new(order, limit);
    for row in input.into_value_iter()? {
        window.push(row, |_, _| {});
    }
    crate::pipeline_data::check_stream_completion()?;
    Ok(PipelineData::Values(window.sorted().collect()))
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
    fn cached_scalar_order_matches_the_stable_comparator() {
        let keys = [
            Value::Null,
            Value::Bool(false),
            Value::Int(i64::MIN),
            Value::Int(i64::MAX),
            Value::Int(9_007_199_254_740_993),
            Value::Float(9_007_199_254_740_992.0),
            Value::Float(-0.0),
            Value::Float(f64::NAN),
            Value::String("0".into()),
            Value::String("NaN".into()),
            Value::String("-inf".into()),
            Value::String("x".into()),
            Value::String("一".into()),
        ];
        let cells = || std::iter::once(None).chain(keys.iter().map(Some));
        for a in cells() {
            for b in cells() {
                let cached = ScalarKey::new(a)
                    .unwrap()
                    .compare(ScalarKey::new(b).unwrap());
                assert_eq!(cached, compare_fields(a, b), "{a:?} and {b:?}");
            }
        }
        assert!(ScalarKey::new(Some(&Value::List(Vec::new()))).is_none());
        let rows: Vec<_> = (0..227)
            .map(|i| {
                let mut row = indexmap! { "id".into() => Value::Int(i) };
                if i % 7 != 0 {
                    row.insert("k".into(), keys[i as usize * 5 % keys.len()].clone());
                }
                Value::Record(row)
            })
            .collect();
        for reverse in [false, true] {
            let order = SortOrder {
                fields: vec![RecordField::new("k")],
                reverse,
            };
            let mut reference = rows.clone();
            reference.sort_by(|a, b| order.compare(a, b));
            let mut actual = rows.clone();
            order.sort_all(&mut actual);
            // Compare row identities, including the order of tied NaNs.
            for (row, expected) in actual.iter().zip(reference) {
                assert_eq!(row.get("id"), expected.get("id"));
            }
        }
    }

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
