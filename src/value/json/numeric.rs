//! Reuse validated flat object layouts for numeric reductions within
//! one NDJSON buffer or one JSON document. Never retain a reader's bytes
//! across refills.
use super::{plain, NumberProjection, NumericValue};

impl NumberProjection<'_> {
    /// First try records where only the selected cell changes. If other
    /// values change, keep just the key spellings and separators. After
    /// a key mismatch use ordinary projection for the rest of the batch.
    pub(crate) fn buffered_objects<'a>(
        &'a self,
    ) -> impl FnMut(&'a [u8]) -> Option<(Option<NumericValue>, usize)> + 'a {
        let mut first = true;
        let mut run: Option<plain::FieldRun<'a>> = None;
        let mut layout = NumberLayout::default();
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
            self.plain_object(bytes)
        }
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
            let (cell, tail) = plain::plain_cell(rest.strip_prefix(*key)?)?;
            if i == self.selected {
                sample = Some(cell);
            }
            rest = tail;
        }
        let rest = match rest {
            [b'}', tail @ ..] => tail,
            _ => plain::horizontal(rest).strip_prefix(b"}")?,
        };
        Some((
            sample.and_then(plain::Cell::number),
            bytes.len() - rest.len(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
