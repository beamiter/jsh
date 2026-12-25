//! Reuse validated flat object layouts for numeric reductions within
//! one NDJSON buffer or one JSON document. Never retain a reader's bytes
//! across refills.
use super::{plain, NumberProjection, NumericValue};

impl NumberProjection<'_> {
    /// First try records where only the selected cell changes. If other
    /// values change, keep just the key spellings and separators. Try
    /// predicting a sequence of layouts only after a key mismatch.
    pub(crate) fn buffered_objects<'a>(
        &'a self,
    ) -> impl FnMut(&'a [u8]) -> Option<(Option<NumericValue>, usize)> + 'a {
        let mut first = true;
        let mut run: Option<plain::FieldRun<'a>> = None;
        let mut layout = NumberLayout::default();
        let mut sequence = LayoutSequence::default();
        move |bytes| {
            let Some(name) = self.field() else {
                return self.plain_object(bytes);
            };
            if std::mem::take(&mut first) {
                return plain::FieldRun::first(bytes, name, &mut run);
            }
            if let Some(fixed) = &run {
                if let Some((cell, used)) = fixed.next(bytes) {
                    return Some((cell.number(), used));
                }
                run = None;
                return layout.start(bytes, name);
            }
            if layout.len != 0 {
                if let Some(row) = layout.scan(bytes) {
                    return Some(row);
                }
                layout.len = 0;
            }
            if !sequence.disabled {
                if let Some(row) = sequence.scan(name, bytes) {
                    return Some(row);
                }
            }
            self.plain_object(bytes)
        }
    }
}

/// Interleaved records can follow a repeating sequence of key layouts.
/// On a miss learn one more position and probe again from the beginning.
/// Check only one prediction per row. Unrelated keys exhaust the fixed
/// budget quickly, then use ordinary projection for the remaining rows.
#[derive(Default)]
struct LayoutSequence<'a> {
    slots: [Option<NumberLayout<'a>>; 8],
    learned: usize,
    next: usize,
    disabled: bool,
}

impl<'a> LayoutSequence<'a> {
    // Keep the single-layout loop small.
    #[inline(never)]
    fn scan(&mut self, name: &str, bytes: &'a [u8]) -> Option<(Option<NumericValue>, usize)> {
        if let Some(layout) = &self.slots[self.next] {
            if let Some(row) = layout.scan(bytes) {
                self.next += 1;
                if self.next == self.learned {
                    self.next = 0;
                }
                return Some(row);
            }
        }
        let Some(slot) = self.slots.get_mut(self.learned) else {
            self.disabled = true;
            return None;
        };
        let mut layout = NumberLayout::default();
        let row = layout.start(bytes, name)?;
        if layout.len == 0 {
            self.disabled = true;
        } else {
            *slot = Some(layout);
            self.learned += 1;
            self.next = 0;
        }
        Some(row)
    }
}

// Bound stack usage even for unusually wide tables.
const COLUMNS: usize = 8;

#[derive(Default)]
struct NumberLayout<'a> {
    keys: [&'a [u8]; COLUMNS],
    len: usize,
    selected: usize,
}

impl<'a> NumberLayout<'a> {
    fn start(&mut self, bytes: &'a [u8], name: &str) -> Option<(Option<NumericValue>, usize)> {
        let mut last = None;
        let mut end = 0;
        let mut count = 0;
        self.selected = usize::MAX;
        let used = plain::scan_fields(bytes, plain::plain_string, |key, cell, range| {
            if let Some(slot) = self.keys.get_mut(count) {
                *slot = &bytes[end..range.start];
            }
            if key == name.as_bytes() {
                self.selected = count;
                last = Some(cell);
            }
            count += 1;
            end = range.end;
        })?;
        if count <= COLUMNS {
            self.len = count;
        }
        Some((last.and_then(plain::Cell::number), used))
    }

    /// Each key includes the preceding opening brace or comma and the
    /// following colon. Require the same order and the closing brace,
    /// including after a missing or duplicated field. Validate each cell.
    #[inline]
    fn scan(&self, bytes: &[u8]) -> Option<(Option<NumericValue>, usize)> {
        let mut rest = bytes;
        let mut sample = None;
        for (i, key) in self.keys[..self.len].iter().enumerate() {
            let after = consume_prefix(rest, key)?;
            if i == self.selected {
                let (cell, tail) = plain::plain_cell(after)?;
                sample = cell.number();
                rest = tail;
            // Still validate strings in unselected fields, but avoid
            // constructing a cell when only the end position is needed.
            } else if let Some(string) = after.strip_prefix(b"\"") {
                rest = plain::plain_string(string)?.1;
            } else {
                rest = plain::plain_cell(after)?.1;
            }
        }
        let rest = match rest {
            [b'}', tail @ ..] => tail,
            _ => plain::horizontal(rest).strip_prefix(b"}")?,
        };
        Some((sample, bytes.len() - rest.len()))
    }
}

/// Match the entire validated prefix, including separators. Two fixed-size
/// comparisons cover short keys without calling a variable-length memcmp.
/// The spans meet or overlap, so there is no unchecked gap in the middle.
#[inline(always)]
fn consume_prefix<'b>(rest: &'b [u8], key: &[u8]) -> Option<&'b [u8]> {
    let actual = rest.get(..key.len())?;
    let matched = match key.len() {
        4..=8 => (actual[..4] == key[..4]) & (actual[key.len() - 4..] == key[key.len() - 4..]),
        9..=16 => (actual[..8] == key[..8]) & (actual[key.len() - 8..] == key[key.len() - 8..]),
        _ => actual == key,
    };
    matched.then_some(&rest[key.len()..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_comparison_covers_every_byte_and_never_reads_past_input() {
        let bytes: Vec<_> = (0..=64).collect();
        for n in 0..=bytes.len() {
            let key = &bytes[..n];
            assert_eq!(consume_prefix(&bytes, key), Some(&bytes[n..]));
            assert_eq!(consume_prefix(key, key), Some(&[][..]));
            for i in 0..n {
                assert_eq!(consume_prefix(&bytes[..i], key), None);
                let mut changed = bytes.clone();
                changed[i] ^= 0x80;
                assert_eq!(consume_prefix(&changed, key), None);
            }
        }
    }

    #[test]
    fn rotating_layouts_predict_only_validated_positions_and_stop_on_churn() {
        let rows: Vec<_> = (0..40)
            .map(|i| {
                format!(
                    r#"{{"n":0,"key{}":{},"n":{},"tail":true}}"#,
                    i % 5,
                    i + 1,
                    i
                )
            })
            .collect();
        let mut sequence = LayoutSequence::default();
        for (i, row) in rows.iter().enumerate() {
            let (value, used) = sequence.scan("n", row.as_bytes()).unwrap();
            assert_eq!(used, row.len());
            assert!(matches!(value, Some(NumericValue::Int(v)) if v == i as i64));
        }
        assert_eq!(sequence.learned, 5);
        assert_eq!(sequence.next, 0);
        assert!(!sequence.disabled);
        // The next prediction matches until the invalid final cell.
        assert!(sequence
            .scan("n", br#"{"n":0,"key0":1,"n":9,"tail":1e999}"#)
            .is_none());

        let changing: Vec<_> = (0..32)
            .map(|i| format!(r#"{{"k{i}":0,"n":{i}}}"#))
            .collect();
        let mut sequence = LayoutSequence::default();
        for row in &changing {
            if sequence.scan("n", row.as_bytes()).is_none() {
                break;
            }
        }
        assert!(sequence.disabled);
        assert_eq!(sequence.learned, sequence.slots.len());
    }

    #[test]
    fn closing_brace_accepts_horizontal_space_without_crossing_records() {
        let mut layout = NumberLayout::default();
        layout.start(br#"{"n":0,"ok":true}"#, "n").unwrap();
        let row = b"{\"n\":2,\"ok\":false \t }\r\n";
        let (sample, used) = layout.scan(row).unwrap();
        assert!(matches!(sample, Some(NumericValue::Int(2))));
        assert_eq!(&row[used..], b"\r\n");
        for space in ['\n', '\r', '\x0b', '\x0c'] {
            let row = format!("{{\"n\":2,\"ok\":false {space}}}");
            assert!(layout.scan(row.as_bytes()).is_none());
        }
    }
}
