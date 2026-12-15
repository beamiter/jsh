//! Build an index of the lookup file, then pull the left stream on demand.
//! Never expand duplicate matches into a temporary Cartesian product.
use super::{
    detect_format, readers, vb_from_csv, vb_from_json, PipelineData, ShellState, Value, ValueKey,
};
use crate::pipeline_data::{check_stream_completion, record_stream_failure};
use indexmap::IndexMap;

type Record = IndexMap<String, Value>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Inner,
    Left,
    Semi,
    Anti,
}

pub(crate) struct JoinPlan<'a> {
    left: &'a str,
    pub(crate) path: &'a str,
    pub(crate) right: &'a str,
    mode: Mode,
    prefix: &'a str,
}

impl<'a> JoinPlan<'a> {
    pub(crate) fn parse(args: &'a [String]) -> Result<Self, String> {
        let [left, path, options @ ..] = args else {
            return Err(
                "expected FIELD FILE [--right-key FIELD] [--left|--semi|--anti] [--prefix TEXT]"
                    .into(),
            );
        };
        let mut mode = Mode::Inner;
        let mut right = None;
        let mut prefix = None;
        let mut options = options.iter().map(String::as_str);
        while let Some(flag) = options.next() {
            match flag {
                "--left" | "--semi" | "--anti" if mode == Mode::Inner => {
                    mode = match flag {
                        "--left" => Mode::Left,
                        "--semi" => Mode::Semi,
                        _ => Mode::Anti,
                    };
                }
                "--right-key" | "--prefix" => {
                    let slot = if flag == "--right-key" {
                        &mut right
                    } else {
                        &mut prefix
                    };
                    let val = options
                        .next()
                        .filter(|s| !s.is_empty() && !s.starts_with("--"))
                        .ok_or_else(|| format!("{flag} requires a value"))?;
                    if slot.replace(val).is_some() {
                        return Err(format!("duplicate option '{flag}'"));
                    }
                }
                _ => return Err(format!("unexpected or conflicting option '{flag}'")),
            }
        }
        if left.is_empty() || path.is_empty() {
            return Err("expected a nonempty field and file".into());
        }
        if matches!(mode, Mode::Semi | Mode::Anti) && prefix.is_some() {
            return Err("--prefix needs a join that adds columns".into());
        }
        Ok(Self {
            left,
            path,
            right: right.unwrap_or(left),
            mode,
            prefix: prefix.unwrap_or(""),
        })
    }

    pub(crate) fn adds_columns(&self) -> bool {
        matches!(self.mode, Mode::Inner | Mode::Left)
    }

    pub(crate) fn column(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }

    fn index(&self, state: &mut ShellState) -> Result<IndexMap<ValueKey, Vec<Record>>, i32> {
        let file = || ["--".to_owned(), self.path.to_owned()];
        let rows = match detect_format(self.path) {
            "csv" => vb_from_csv(PipelineData::Empty, &file(), state)?,
            "ndjson" => readers::ndjson_file("join-by", self.path, true)?,
            "json" => vb_from_json(PipelineData::Empty, &file(), state)?,
            _ => {
                eprintln!("join-by: expected a .csv, .json, .jsonl or .ndjson file");
                return Err(2);
            }
        };
        let mut index = IndexMap::<ValueKey, Vec<Record>>::new();
        for (i, row) in rows.interruptible().into_value_iter()?.enumerate() {
            let Value::Record(mut fields) = row else {
                eprintln!("join-by: {}: expected a record at row {}", self.path, i + 1);
                return Err(1);
            };
            let Some(key) = fields.shift_remove(self.right) else {
                eprintln!(
                    "join-by: {}: missing '{}' at row {}",
                    self.path,
                    self.right,
                    i + 1
                );
                return Err(1);
            };
            if matches!(key, Value::Null) {
                continue;
            }
            let bucket = index.entry(ValueKey::from(&key)).or_default();
            // Membership queries keep only distinct keys.
            if self.adds_columns() {
                if !self.prefix.is_empty() {
                    fields = fields
                        .into_iter()
                        .map(|(k, v)| (self.column(&k), v))
                        .collect();
                }
                bucket.push(fields);
            }
        }
        check_stream_completion()?;
        Ok(index)
    }
}

pub(super) fn vb_join_by(
    input: PipelineData,
    args: &[String],
    state: &mut ShellState,
) -> Result<PipelineData, i32> {
    let plan = JoinPlan::parse(args).map_err(|detail| {
        eprintln!("join-by: {detail}");
        2
    })?;
    let index = plan.index(state)?;
    let field = plan.left.to_owned();
    let mode = plan.mode;
    let mut rows = input.interruptible().into_value_iter()?.enumerate();
    // Keep a cursor into the immutable index only while there are matches
    // left to emit. The last (usually only) match takes ownership of the row.
    let mut pending: Option<(Record, usize, usize)> = None;
    let joined = std::iter::from_fn(move || loop {
        if let Some((mut row, bucket, pos)) = pending.take() {
            let matches = &index[bucket];
            if pos + 1 < matches.len() {
                pending = Some((row.clone(), bucket, pos + 1));
            }
            for (name, value) in &matches[pos] {
                if row.insert(name.clone(), value.clone()).is_some() {
                    record_stream_failure(format!(
                        "join-by: duplicate column '{name}', use --prefix to disambiguate"
                    ));
                    return None;
                }
            }
            return Some(Value::Record(row));
        }
        let (i, value) = rows.next()?;
        let Value::Record(row) = value else {
            record_stream_failure(format!("join-by: expected a record at input row {}", i + 1));
            return None;
        };
        let hit = row
            .get(&field)
            .and_then(|k| index.get_index_of(&ValueKey::from(k)));
        match (mode, hit) {
            (Mode::Semi, Some(_)) | (Mode::Anti | Mode::Left, None) => {
                return Some(Value::Record(row))
            }
            (Mode::Inner | Mode::Left, Some(bucket)) => pending = Some((row, bucket, 0)),
            _ => {}
        }
    });
    Ok(PipelineData::Stream(Box::new(joined.fuse())))
}
