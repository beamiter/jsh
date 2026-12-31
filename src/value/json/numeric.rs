//! Reuse validated flat object layouts for numeric reductions within
//! one NDJSON buffer or one JSON document. Never retain a reader's bytes
//! across refills.
use super::plain::consume_prefix;
use super::{plain, JsonFields, JsonRecordEnd, NumberProjection, NumericValue};

/// Consume runs of equal-width integer records. Check the entire row
/// (including its terminator) in the same window as the selected fields.
/// Keep two widths for contiguous runs. If the first two lines each
/// have a different layout from the next, try a bounded cycle instead.
#[inline(never)]
fn integer_rows<'a, const N: usize>(
    mut rest: &'a [u8],
    names: [&str; N],
    end: JsonRecordEnd,
    mut visit: impl FnMut([i64; N]) -> bool,
) -> &'a [u8] {
    if rest.len() < NumberProjection::MIN_INTEGER_RUN_BYTES {
        return rest;
    }
    let mut slots = [None, None];
    let mut next = 0;
    let mut alternating = matches!(end, JsonRecordEnd::Line);
    loop {
        let slot = &mut slots[next];
        if slot.is_none() {
            *slot = IntegerRow::learn_row(rest, names, end);
        }
        let Some(row) = slot else {
            break;
        };
        let before = rest.len();
        let (tail, keep_going) = row.consume_run(rest, &mut visit);
        rest = tail;
        if !keep_going {
            return rest;
        }
        if rest.len() == before {
            break;
        }
        alternating &= before - rest.len() == usize::from(row.used);
        if alternating && next == 1 {
            return rotating_lines(rest, names, slots, visit);
        }
        next ^= 1;
    }
    rest
}

/// Reuse the first two validated lines, then try one expected position
/// per line. On a miss, append one more layout and restart at the first
/// position. A short tail, unsupported line or ninth layout remains
/// unconsumed. Keep this extra scratch space off the ordinary run path.
#[inline(never)]
fn rotating_lines<'a, const N: usize>(
    mut rest: &'a [u8],
    names: [&str; N],
    first: [Option<IntegerRow<N>>; 2],
    mut visit: impl FnMut([i64; N]) -> bool,
) -> &'a [u8] {
    let mut slots = [const { None }; 8];
    [slots[0], slots[1]] = first;
    let mut count = 2;
    let mut start = 0;
    loop {
        // Walk the same slice until a prediction fails. No index or
        // wraparound computation is needed on each successful line.
        'cycle: loop {
            for slot in &slots[std::mem::take(&mut start)..count] {
                let Some((values, used)) = slot.as_ref().and_then(|row| row.scan(rest)) else {
                    break 'cycle;
                };
                rest = &rest[used..];
                if !visit(values) {
                    return rest;
                }
            }
        }
        let Some(slot) = slots.get_mut(count) else {
            break;
        };
        let Some(row) = IntegerRow::learn_terminated(rest, names, JsonRecordEnd::Line) else {
            break;
        };
        // Use the same validation and callback loop for the new position.
        // Try only this slot once, then start the enlarged cycle at zero.
        start = count;
        *slot = Some(row);
        count += 1;
    }
    rest
}

impl JsonFields<'_> {
    /// A filter may test the output field itself, or have no output
    /// field at all (count). Learn each distinct field only once.
    pub(crate) fn filtered_integer_rows(
        self,
        bytes: &[u8],
        end: JsonRecordEnd,
        output: Option<usize>,
        mut visit: impl FnMut(i64, Option<i64>) -> bool,
    ) -> &[u8] {
        let Some(required) = self.required else {
            return bytes;
        };
        let names = self.columns.keys();
        let test = &names[required];
        if let Some(slot) = output.filter(|&i| i != required) {
            integer_rows(bytes, [test, &names[slot]], end, |[key, value]| {
                visit(key, Some(value))
            })
        } else {
            integer_rows(bytes, [test], end, |[key]| visit(key, output.map(|_| key)))
        }
    }
}

impl NumberProjection<'_> {
    /// Leave a second validation window for learning a different width.
    pub(crate) const MIN_INTEGER_RUN_BYTES: usize = WINDOW * 2;

    pub(crate) fn integer_rows(
        self,
        bytes: &[u8],
        end: JsonRecordEnd,
        mut visit: impl FnMut(Option<i64>) -> bool,
    ) -> &[u8] {
        match self {
            Self::Field(name) => integer_rows(bytes, [name], end, |[value]| visit(Some(value))),
            // A count needs only a validated boundary. An object is
            // never itself a numeric scalar.
            Self::Skip | Self::Scalar => integer_rows(bytes, [], end, |[]| visit(None)),
        }
    }

    /// Prefer the fast flat layouts. On a miss only a count can consume
    /// mixed or nested values without decoding any of their fields.
    pub(crate) fn array_rows(
        self,
        bytes: &[u8],
        mut visit: impl FnMut(Option<i64>) -> bool,
    ) -> &[u8] {
        let rest = self.integer_rows(bytes, JsonRecordEnd::Comma, &mut visit);
        if rest.len() == bytes.len() && matches!(self, Self::Skip) {
            plain::count_prefix(bytes, || visit(None))
        } else {
            rest
        }
    }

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
        let mut integers = IntegerRows::default();
        move |bytes| {
            let Some(name) = self.field() else {
                return self.plain_object(bytes);
            };
            if std::mem::take(&mut first) {
                return plain::FieldRun::first(bytes, name, &mut run);
            }
            // After the first repeated record, a learned integer window
            // validates both fixed and changing unselected fields.
            if integers.budget != 0 && (layout.len != 0 || run.is_some()) {
                if let Some(([number], used)) = integers.scan(bytes) {
                    return Some((Some(NumericValue::Int(number)), used));
                }
            }
            if let Some(fixed) = &run {
                if let Some((cell, used)) = fixed.next(bytes) {
                    if integers.budget != 0 {
                        integers.observe(bytes, [name]);
                    }
                    return Some((cell.number(), used));
                }
                run = None;
                return layout.start(bytes, name);
            }
            if layout.len != 0 {
                if let Some(row) = layout.scan(bytes) {
                    if integers.budget != 0 {
                        integers.observe(bytes, [name]);
                    }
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
/// budget quickly. When at least two layouts recur, use the first key
/// only to choose a candidate. A full scan still validates every field.
#[derive(Default)]
struct LayoutSequence<'a> {
    slots: [Option<NumberLayout<'a>>; 8],
    learned: usize,
    next: usize,
    disabled: bool,
    // After all eight sequence slots fill, index distinct layouts
    // without copying any keys or allocating additional slots.
    order: [u8; 8],
    count: u8,
    misses: u8,
}

impl<'a> LayoutSequence<'a> {
    // Unordered streams can recur without following a cycle. Keep the
    // learned layouts and find one candidate by its validated first key.
    #[inline(never)]
    fn build_index(&mut self) -> bool {
        let mut repeats = 0u8;
        for (i, slot) in self.slots.iter().enumerate() {
            let current = slot.as_ref().expect("all sequence slots have been learned");
            let known = self.order[..self.count as usize].iter().find(|&&index| {
                let other = self.slots[index as usize].as_ref().unwrap();
                current.keys[..current.len] == other.keys[..other.len]
            });
            if let Some(&index) = known {
                repeats |= 1 << index;
                continue;
            }
            self.order[self.count as usize] = i as u8;
            self.count += 1;
        }
        if repeats.count_ones() < 2 {
            self.disabled = true;
            return false;
        }
        // A longer key prefix can include more spaces after the colon.
        self.order[..self.count as usize].sort_unstable_by_key(|&index| {
            std::cmp::Reverse(self.slots[index as usize].as_ref().unwrap().keys[0].len())
        });
        true
    }

    #[inline(always)]
    fn indexed(&mut self, name: &str, bytes: &[u8]) -> Option<(Option<NumericValue>, usize)> {
        for &i in &self.order[..self.count as usize] {
            let layout = self.slots[i as usize].as_mut().unwrap();
            if consume_prefix(bytes, layout.keys[0]).is_some() {
                if let Some(row) = layout.repeated(name, bytes) {
                    self.misses = 0;
                    return Some(row);
                }
                break;
            }
        }
        self.misses += 1;
        self.disabled = self.misses >= 4;
        None
    }

    // Keep a correct prediction in the caller's loop. The larger
    // learning and unordered lookup paths need no space on a hit.
    #[inline(always)]
    fn scan(&mut self, name: &str, bytes: &'a [u8]) -> Option<(Option<NumericValue>, usize)> {
        if self.count != 0 {
            return self.indexed(name, bytes);
        }
        if let Some(layout) = &mut self.slots[self.next] {
            if let Some(row) = layout.repeated(name, bytes) {
                self.next += 1;
                if self.next == self.learned {
                    self.next = 0;
                }
                return Some(row);
            }
        }
        self.learn(name, bytes)
    }

    #[inline(never)]
    fn learn(&mut self, name: &str, bytes: &'a [u8]) -> Option<(Option<NumericValue>, usize)> {
        let Some(slot) = self.slots.get_mut(self.learned) else {
            return if self.build_index() {
                self.indexed(name, bytes)
            } else {
                None
            };
        };
        let mut layout = NumberLayout::default();
        let row = layout.start(bytes, name)?;
        if layout.len == 0 {
            self.disabled = true;
        } else {
            if layout.selected != usize::MAX {
                // Allow occasional changes in integer width, while bounding
                // work per position even on a constantly changing stream.
                layout.integer = IntegerRow::learn(bytes, [name]);
                layout.relearn = 8;
            }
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
    fixed: Option<plain::FieldRun<'a>>,
    integer: Option<IntegerRow<1>>,
    relearn: u8,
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
                last = Some((cell, range.clone()));
            }
            count += 1;
            end = range.end;
        })?;
        if count <= COLUMNS {
            self.len = count;
        }
        let sample = last.and_then(|(cell, range)| {
            self.fixed = Some(plain::FieldRun::new(&bytes[..used], range));
            cell.number()
        });
        Some((sample, used))
    }

    // Try the validated integer window first. Fall back to the fixed
    // surroundings and then the keys. Only spend a relearning attempt
    // when this position really did match the incoming record.
    #[inline(always)]
    fn repeated(&mut self, name: &str, bytes: &[u8]) -> Option<(Option<NumericValue>, usize)> {
        if let Some(([value], used)) = self.integer.as_ref().and_then(|row| row.scan(bytes)) {
            return Some((Some(NumericValue::Int(value)), used));
        }
        self.recheck(name, bytes)
    }

    #[inline(never)]
    fn recheck(&mut self, name: &str, bytes: &[u8]) -> Option<(Option<NumericValue>, usize)> {
        let row = if let Some((cell, used)) = self.fixed.as_ref().and_then(|run| run.next(bytes)) {
            (cell.number(), used)
        } else {
            let row = self.scan(bytes)?;
            self.fixed = None;
            row
        };
        // A null or a different type need not disable later integers.
        self.integer = if self.relearn > 0 && matches!(row.0, Some(NumericValue::Int(_))) {
            self.relearn -= 1;
            IntegerRow::learn(bytes, [name])
        } else {
            None
        };
        Some(row)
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
            } else if let Some(string) = after.strip_prefix(b"\"") {
                // Still validate strings in unselected fields, but avoid
                // constructing a cell when only the end position is needed.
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

const WINDOW: usize = 128;
// Store offsets into the validation window in a single byte.
const _: () = assert!(WINDOW <= u8::MAX as usize);

/// For short records with a stable layout, learn the permitted range of
/// each byte. Exact bytes have width zero. This lets the compiler compare
/// a whole row in parallel, without skipping validation of ignored fields.
struct IntegerRow<const N: usize> {
    offset: [u8; WINDOW],
    limit: [i8; WINDOW],
    used: u8,
    fields: [Digits; N],
}

#[derive(Clone, Copy, Default)]
struct Digits {
    start: u8,
    end: u8,
    shift: u8,
    negative: bool,
}

impl<const N: usize> IntegerRow<N> {
    // Isolate the immutable template from slot replacement so the compiler
    // can hoist digit bounds and validation masks out of a repeated run.
    #[inline(never)]
    fn consume_run<'a>(
        &self,
        rest: &'a [u8],
        visit: &mut impl FnMut([i64; N]) -> bool,
    ) -> (&'a [u8], bool) {
        // For one short unsigned field, align the load at its end. Bytes
        // preceding the field are padding, masked out once per layout.
        // This avoids a variable shift and sign check on every row.
        if let [field] = self.fields.as_slice() {
            let end = usize::from(field.end);
            if !field.negative && field.shift < 64 && (8..=WINDOW).contains(&end) {
                let mask = 0x0f0f_0f0f_0f0f_0f0fu64 << field.shift;
                let decode = |input: &[u8; WINDOW]| {
                    let bytes = input[end - 8..end].try_into().unwrap();
                    [Digits::merge(u64::from_le_bytes(bytes) & mask); N]
                };
                return self.consume_compact(rest, visit, decode);
            }
        }
        if N == 0 {
            return self.consume_compact(rest, visit, |input| self.decode(input));
        }
        self.consume_with::<64>(rest, visit, |input| self.decode(input))
    }

    // Select a complete validation prefix once per run. Keep the less
    // frequent signed, wide-integer and multi-field decoders shared.
    #[inline(always)]
    fn consume_compact<'a>(
        &self,
        rest: &'a [u8],
        visit: &mut impl FnMut([i64; N]) -> bool,
        decode: impl Fn(&[u8; WINDOW]) -> [i64; N],
    ) -> (&'a [u8], bool) {
        match self.used {
            ..=32 => self.consume_with::<32>(rest, visit, decode),
            33..=48 => self.consume_with::<48>(rest, visit, decode),
            49..=64 => self.consume_with::<64>(rest, visit, decode),
            // Five 16-byte lanes can force a scalar reduction and a
            // broadcast back to SIMD. Six keep the comparisons in vectors.
            // The learned mask ignores bytes past the record terminator.
            65..=96 => self.consume_with::<96>(rest, visit, decode),
            97..=112 => self.consume_with::<112>(rest, visit, decode),
            _ => self.consume_with::<WINDOW>(rest, visit, decode),
        }
    }

    #[inline(always)]
    fn consume_with<'a, const PREFIX: usize>(
        &self,
        mut rest: &'a [u8],
        visit: &mut impl FnMut([i64; N]) -> bool,
        decode: impl Fn(&[u8; WINDOW]) -> [i64; N],
    ) -> (&'a [u8], bool) {
        let used = usize::from(self.used);
        while let Some(input) = self.validate::<PREFIX>(rest) {
            let values = decode(input);
            rest = &rest[used..];
            if !visit(values) {
                return (rest, false);
            }
        }
        (rest, true)
    }

    fn learn_row(input: &[u8], names: [&str; N], boundary: JsonRecordEnd) -> Option<Self> {
        let row = Self::learn_terminated(input, names, boundary)?;
        // A single validated line can be the end of a run at a buffer
        // boundary. Let the next line establish its own width.
        if matches!(boundary, JsonRecordEnd::Line) {
            return Some(row);
        }
        let next = &input[usize::from(row.used)..];
        if row.scan(next).is_none() {
            // A streamed array can alternate two layouts. Require A/B/A
            // before admitting A. The second slot verifies B/A/B in turn.
            // No lookahead advances the reader or contributes to the fold.
            let other = Self::learn_terminated(next, names, boundary)?;
            row.scan(&next[usize::from(other.used)..])?;
        }
        Some(row)
    }

    fn learn_terminated(input: &[u8], names: [&str; N], boundary: JsonRecordEnd) -> Option<Self> {
        let mut row = Self::learn(input, names)?;
        let end = usize::from(row.used);
        let len = match boundary {
            JsonRecordEnd::Line => match &input[end..] {
                [b'\n', ..] => 1,
                [b'\r', b'\n', ..] => 2,
                _ => return None,
            },
            JsonRecordEnd::Comma => {
                // Include spaces around the comma in the exact match.
                // Never scan beyond the fixed window looking for a separator.
                let tail = &input[end..WINDOW];
                let spaces = |s: &[u8]| {
                    s.iter()
                        .take_while(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
                        .count()
                };
                let before = spaces(tail);
                let after = tail[before..].strip_prefix(b",")?;
                before + 1 + spaces(after)
            }
        };
        // Offsets beyond the object still encode the original input.
        // Zero width (encoded as i8::MIN) requires an exact terminator.
        row.limit.get_mut(end..end + len)?.fill(i8::MIN);
        row.used += len as u8;
        Some(row)
    }

    #[inline(never)]
    fn learn(bytes: &[u8], names: [&str; N]) -> Option<Self> {
        let input = bytes.first_chunk::<WINDOW>()?;
        let mut lower = *input;
        let mut width = [0; WINDOW];
        let mut fields = [Digits::default(); N];
        let used = plain::scan_fields(input, plain::plain_string, |key, cell, span| {
            if let Some(i) = names.iter().position(|name| name.as_bytes() == key) {
                // Re-evaluate the type and width at every occurrence. A
                // duplicate can invalidate either side of a comparison.
                let negative = input[span.start] == b'-';
                let start = span.start + usize::from(negative);
                fields[i] = if matches!(cell, plain::Cell::Int(_)) && span.end - start <= 18 {
                    Digits::new(start as u8, span.end as u8, negative)
                } else {
                    Digits::default()
                };
            }
            match cell {
                plain::Cell::Int(_) => {
                    // Keep the sign and width. Neither leading zeroes nor
                    // bare -0 are accepted by the compact integer parser.
                    let negative = input[span.start] == b'-';
                    let start = span.start + usize::from(negative);
                    lower[start..span.end].fill(b'0');
                    width[start..span.end].fill(9);
                    if negative || span.end - start > 1 {
                        lower[start] = b'1';
                        width[start] = 8;
                    }
                }
                plain::Cell::Text(_) => {
                    // Vary bytes only within the same UTF-8 validation
                    // class. E0, ED, F0 and F4 have restricted second
                    // bytes, so keep those pairs exact. Never vary keys.
                    for i in span.start + 1..span.end - 1 {
                        let (min, max) = match input[i] {
                            b' '..=b'!' => (b' ', b'!'),
                            b'#'..=b'[' => (b'#', b'['),
                            b']'..=127 => (b']', 127),
                            0x80..=0xbf if !matches!(input[i - 1], 0xe0 | 0xed | 0xf0 | 0xf4) => {
                                (0x80, 0xbf)
                            }
                            0xc2..=0xdf => (0xc2, 0xdf),
                            0xe1..=0xec => (0xe1, 0xec),
                            0xee..=0xef => (0xee, 0xef),
                            0xf1..=0xf3 => (0xf1, 0xf3),
                            _ => continue,
                        };
                        lower[i] = min;
                        width[i] = max - min;
                    }
                }
                _ => {}
            }
        })?;
        if fields.iter().any(|field| field.end == 0) {
            return None;
        }
        // Bytes after the closing brace belong to the caller, which still
        // checks LF/CRLF or the array delimiter before committing a row.
        width[used..].fill(u8::MAX);
        // Bias both operands once when learning the row. Subtracting
        // (lower ^ 128) modulo 256 flips the high bit of (byte - lower),
        // mapping unsigned 0..=255 to signed -128..=127 in order. This
        // permits a direct signed SIMD compare even with SSE2.
        Some(Self {
            offset: lower.map(|min| min ^ 0x80),
            limit: width.map(|span| (span ^ 0x80) as i8),
            used: used as u8,
            fields,
        })
    }

    #[inline(always)]
    fn scan(&self, bytes: &[u8]) -> Option<([i64; N], usize)> {
        Some((
            self.decode(self.validate::<64>(bytes)?),
            usize::from(self.used),
        ))
    }

    #[inline(always)]
    fn validate<'a, const PREFIX: usize>(&self, bytes: &'a [u8]) -> Option<&'a [u8; WINDOW]> {
        let input = bytes.first_chunk::<WINDOW>()?;
        // Every learned interval lies within 0..=255, so bytes below its
        // lower bound wrap above the allowed width. Use fixed-size loops
        // so the compiler can compare in parallel. Bytes past the object
        // are unconstrained. Skip the suffix only when the prefix covers the row.
        let mut valid = true;
        for (i, &byte) in input[..PREFIX].iter().enumerate() {
            valid &= (byte.wrapping_sub(self.offset[i]) as i8) <= self.limit[i];
        }
        if usize::from(self.used) > PREFIX {
            for (i, &byte) in input[PREFIX..].iter().enumerate() {
                valid &=
                    (byte.wrapping_sub(self.offset[PREFIX + i]) as i8) <= self.limit[PREFIX + i];
            }
        }
        valid.then_some(input)
    }

    #[inline(always)]
    fn decode(&self, input: &[u8; WINDOW]) -> [i64; N] {
        // Decode directly into the fixed-size result after validating
        // every byte. This keeps both digit ranges in the run loop for
        // a two-column filter, avoiding an out-of-line array map.
        let mut values = [0; N];
        for (value, field) in values.iter_mut().zip(&self.fields) {
            *value = field.decode(input);
        }
        values
    }
}

impl Digits {
    fn new(start: u8, end: u8, negative: bool) -> Self {
        // Learn the padding once per layout. A full-word shift marks
        // wider fields, which must use more than one group.
        let len = end - start;
        let shift = if len <= 8 { 8 * (8 - len) } else { 64 };
        Self {
            start,
            end,
            shift,
            negative,
        }
    }

    // Merge eight validated decimal nibbles into pairs, then groups of
    // four. Each retained lane fits (99, 9999 and 99999999). The discarded
    // parts of each product may overflow.
    #[inline(always)]
    fn merge(digits: u64) -> i64 {
        let pairs = (digits.wrapping_mul((10 << 8) + 1) >> 8) & 0x00ff_00ff_00ff_00ff;
        let quads = (pairs.wrapping_mul((100 << 16) + 1) >> 16) & 0x0000_ffff_0000_ffff;
        (quads.wrapping_mul((10_000 << 32) + 1) >> 32) as i64
    }

    #[inline]
    fn decode(&self, input: &[u8; WINDOW]) -> i64 {
        if self.shift < 64 {
            // A single optional lookup lets the run loop hoist the bounds check.
            if let Some(&bytes) = input
                .get(usize::from(self.start)..)
                .and_then(|tail| tail.first_chunk::<8>())
            {
                // All digits have already been validated. Keep their low
                // nibbles and shift out any bytes beyond the field, padding
                // the most significant decimal places with zeroes.
                let digits = (u64::from_le_bytes(bytes) & 0x0f0f_0f0f_0f0f_0f0f) << self.shift;
                let number = Self::merge(digits);
                return if self.negative { -number } else { number };
            }
        }
        self.decode_groups(input)
    }

    #[inline(never)]
    fn decode_groups(&self, input: &[u8; WINDOW]) -> i64 {
        // At most 18 digits. Decode any leading remainder byte by byte,
        // then reuse the short decoder for each full eight-digit group.
        let mut number = 0i64;
        let (head, chunks) =
            input[usize::from(self.start)..usize::from(self.end)].as_rchunks::<8>();
        for &digit in head {
            number = number * 10 + i64::from(digit - b'0');
        }
        for &chunk in chunks {
            let digits = u64::from_le_bytes(chunk) & 0x0f0f_0f0f_0f0f_0f0f;
            number = number * 100_000_000 + Self::merge(digits);
        }
        if self.negative {
            -number
        } else {
            number
        }
    }
}

// Keep two widths, alternating replacements. Limit learning to an initial
// four attempts plus one per 32 hits, so varied inputs quickly fall back.
const LEARN_COST: usize = 32;
// Zero disables predictions. Keep the fourth observation usable until a miss.
const INITIAL_BUDGET: usize = 4 * LEARN_COST + 1;

/// Slices and counts need only a validated object boundary. Prefer the
/// two adjacent layouts. If short objects keep changing width, index a
/// second set by the first possible closing brace. A brace in a string
/// can select the wrong slot, but only a complete validation can hit.
#[derive(Default)]
pub(super) struct DocumentRows {
    adjacent: IntegerRows<0>,
    // One length can fit several distinct UTF-8 layouts. Keep indices
    // newest first, with u8::MAX marking the end of a partial bucket.
    widths: Vec<[u8; 4]>,
    rows: Vec<IntegerRow<0>>,
    next: usize,
    misses_left: usize,
}

impl DocumentRows {
    #[inline]
    pub(super) fn scan(&mut self, bytes: &[u8]) -> Option<usize> {
        if self.adjacent.budget != 0 {
            return self.adjacent.project(bytes, || []).map(|(_, used)| used);
        }
        self.by_width(bytes)
    }

    #[inline(never)]
    fn by_width(&mut self, bytes: &[u8]) -> Option<usize> {
        if self.widths.is_empty() {
            // Only allocate the table for large documents with evidence
            // of multiple learnable layouts. Long or nested rows stay on
            // the ordinary scanner.
            if bytes.len() < 32 * 1024 || self.adjacent.slots[1].is_none() {
                return None;
            }
            self.widths.resize(WINDOW, [u8::MAX; 4]);
            self.rows.reserve_exact(WINDOW);
            self.misses_left = WINDOW;
        }
        if self.misses_left == 0 || bytes.len() < WINDOW {
            return None;
        }
        self.misses_left -= 1;
        let end = memchr::memchr(b'}', &bytes[..WINDOW])?;
        let candidates = &mut self.widths[end];
        for &index in candidates.iter() {
            let Some(row) = self.rows.get(usize::from(index)) else {
                break;
            };
            if let Some(([], used)) = row.scan(bytes) {
                self.misses_left = (self.misses_left + 2).min(WINDOW);
                return Some(used);
            }
        }
        let row = IntegerRow::learn(bytes, [])?;
        let used = usize::from(row.used);
        // Keep a few layouts per width, backed by one fixed-size pool.
        // Replacing a slot can leave stale hints in other buckets. They
        // are safe because scan checks the full record at every hit.
        candidates.rotate_right(1);
        candidates[0] = self.next as u8;
        if self.rows.len() < WINDOW {
            self.rows.push(row);
        } else {
            self.rows[self.next] = row;
        }
        self.next = (self.next + 1) % WINDOW;
        Some(used)
    }
}

pub(super) struct IntegerRows<const N: usize> {
    slots: [Option<IntegerRow<N>>; 2],
    next: usize,
    last: usize,
    budget: usize,
}

impl<const N: usize> Default for IntegerRows<N> {
    fn default() -> Self {
        Self {
            slots: [None, None],
            next: 0,
            last: 0,
            budget: INITIAL_BUDGET,
        }
    }
}

impl<const N: usize> IntegerRows<N> {
    /// A column projection can survive many refills. Short tails must
    /// go to normal framing without consuming the learning budget.
    #[inline]
    pub(super) fn project<'a>(
        &mut self,
        bytes: &[u8],
        names: impl FnOnce() -> [&'a str; N],
    ) -> Option<([i64; N], usize)> {
        if self.budget == 0 || bytes.len() < WINDOW {
            return None;
        }
        let hit = self.scan(bytes);
        if hit.is_none() {
            self.observe(bytes, names());
        }
        hit
    }

    #[inline]
    fn scan(&mut self, bytes: &[u8]) -> Option<([i64; N], usize)> {
        // Adjacent rows often have the same width. Prefer the previous
        // hit without moving templates or changing replacement order.
        let hit = self.slots[self.last].as_ref()?.scan(bytes).or_else(|| {
            let row = self.slots[self.last ^ 1].as_ref()?.scan(bytes)?;
            self.last ^= 1;
            Some(row)
        })?;
        self.budget = (self.budget + 1).min(INITIAL_BUDGET);
        Some(hit)
    }

    #[inline(never)]
    fn observe(&mut self, bytes: &[u8], names: [&str; N]) {
        if self.budget <= LEARN_COST {
            self.budget = 0;
            return;
        }
        // Charge even a failed attempt. A single missing field or long
        // record should not disable a cache that spans many refills.
        self.budget -= LEARN_COST;
        if let Some(row) = IntegerRow::learn(bytes, names) {
            self.slots[self.next] = Some(row);
            self.next ^= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn padded(input: &[u8]) -> [u8; WINDOW] {
        let mut bytes = [0xff; WINDOW];
        bytes[..input.len()].copy_from_slice(input);
        bytes
    }

    #[test]
    fn document_width_hints_require_a_complete_object_and_stop_on_churn() {
        let mut rows = DocumentRows::default();
        let mut input = vec![0xff; 65536];
        for i in 0..100 {
            let label = if i % 2 == 0 { "京" } else { "深" }.repeat(i % 17 + 1);
            let text = format!(r#"{{"n":24,"name":"{label}"}}"#);
            input[..text.len()].copy_from_slice(text.as_bytes());
            let used = rows.scan(&input);
            if i >= 5 {
                assert_eq!(used, Some(text.len()));
            }
        }
        assert_eq!(rows.rows.len(), 17);
        assert_eq!(rows.misses_left, WINDOW);
        // The first closing brace can be quoted data. Its offset cannot
        // prove where the record ends, even on a cache hit.
        let text = br#"{"n":25,"name":"}"}"#;
        input[..text.len()].copy_from_slice(text);
        for _ in 0..2 {
            assert_eq!(rows.scan(&input), Some(text.len()));
        }
        input[text.len() - 1] = b']';
        for _ in 0..WINDOW {
            assert_eq!(rows.scan(&input), None);
        }
        assert_eq!(rows.misses_left, 0);
        input[..text.len()].copy_from_slice(text);
        assert_eq!(rows.scan(&input), None);
    }

    #[test]
    fn equal_byte_widths_share_the_pool_and_revalidate_recycled_slots() {
        let mut rows = DocumentRows::default();
        let mut input = vec![0xff; 65536];
        for label in [
            "a".repeat(12),
            "é".repeat(6),
            "雪".repeat(4),
            "👍".repeat(3),
        ]
        .iter()
        .cycle()
        .take(512)
        {
            let text = format!(r#"{{"s":"{label}"}}"#);
            input[..text.len()].copy_from_slice(text.as_bytes());
            rows.scan(&input);
        }
        assert_eq!(rows.rows.len(), 4);
        assert_eq!(rows.misses_left, WINDOW);
        // Cycle the entire pool on another width. The first bucket still
        // points into this pool but no longer names the original layouts.
        for i in 0..WINDOW {
            let text = format!(r#"{{"key{i:03}":42}}"#);
            input[..text.len()].copy_from_slice(text.as_bytes());
            for _ in 0..2 {
                assert_eq!(rows.scan(&input), Some(text.len()));
            }
        }
        assert_eq!(rows.rows.len(), WINDOW);
        let invalid = br#"{"s"!"aaaaaaaaaaaa"}"#;
        input[..invalid.len()].copy_from_slice(invalid);
        assert_eq!(rows.scan(&input), None);
    }

    #[test]
    fn utf8_windows_preserve_valid_sequences_and_exact_keys() {
        let label = "é华\u{800}\u{d7ff}\u{e000}😀\u{40000}\u{10ffff}";
        let text = format!(r#"{{"名":123,"s":"{label}"}}"#);
        let mut bytes = padded(text.as_bytes());
        let row = IntegerRow::learn(&bytes, ["名"]).unwrap();
        for pos in 0..text.len() {
            let old = bytes[pos];
            for byte in 0..=255 {
                bytes[pos] = byte;
                if let Some(([value], len)) = row.scan(&bytes) {
                    let decoded: serde_json::Value = serde_json::from_slice(&bytes[..len]).unwrap();
                    assert_eq!(decoded["名"], value);
                }
            }
            bytes[pos] = old;
        }
        let next = text.replace("é华", "Ω森");
        assert_eq!(
            row.scan(&padded(next.as_bytes())),
            Some(([123], next.len()))
        );
    }

    #[test]
    fn validated_digits_ignore_neighbors_at_every_offset_and_width() {
        for len in 1..=18 {
            for text in [
                "987654321098765432",
                "100000000000000000",
                "999999999999999999",
            ] {
                let text = &text[..len];
                let value = text.parse::<i64>().unwrap();
                for start in 0..=WINDOW - len {
                    let mut bytes = [0xff; WINDOW];
                    bytes[start..start + len].copy_from_slice(text.as_bytes());
                    for negative in [false, true] {
                        let field = Digits::new(start as u8, (start + len) as u8, negative);
                        assert_eq!(field.decode(&bytes), if negative { -value } else { value });
                    }
                }
            }
        }
    }

    #[test]
    fn single_column_runs_mask_only_bytes_before_the_selected_digits() {
        for digits in [
            "0",
            "9",
            "12",
            "123",
            "4567",
            "56789",
            "602013",
            "9000111",
            "99999999",
            "100000000",
            "-123456",
        ] {
            // Put the end of the number on either side of the eight-byte
            // load boundary and near the end of the validation window.
            let prefix = r#"{"n":"#;
            for spaces in [0, 1, 2, WINDOW - prefix.len() - digits.len() - 3] {
                let line = format!("{prefix}{}{digits}}}\r\n", " ".repeat(spaces));
                let bytes = padded(line.as_bytes());
                let row = IntegerRow::learn_terminated(&bytes, ["n"], JsonRecordEnd::Line).unwrap();
                let expected = digits.parse::<i64>().unwrap();
                let mut seen = Vec::new();
                let (rest, keep_going) = row.consume_run(&bytes, &mut |[n]| {
                    seen.push(n);
                    false
                });
                assert_eq!(seen, [expected]);
                assert!(!keep_going);
                assert_eq!(rest, &bytes[line.len()..]);

                // Ignored prefix bytes, the selected digits and terminator
                // all still belong to the strict validation mask.
                for i in 0..line.len() {
                    let mut bad = bytes;
                    bad[i] = 0xff;
                    assert_eq!(
                        row.consume_run(&bad, &mut |_| panic!()),
                        (bad.as_slice(), true)
                    );
                }
            }
        }
    }

    #[test]
    fn rotating_widths_reuse_digit_groups_and_leave_overwide_rows_unread() {
        let widths = [7, 8, 9, 15, 16, 17, 18];
        let mut text = String::new();
        let mut expected = Vec::new();
        for cycle in 0..4 {
            for width in widths {
                let n = 10_i64.pow(width - 1) + cycle;
                let n = if width % 2 == 0 { n } else { -n };
                text.push_str(&format!("{{\"n\":0, \"n\":{n}}}\r\n"));
                expected.push(n);
            }
        }
        let tail = "{\"n\":0, \"n\":1000000000000000000}\r\n".repeat(8);
        text.push_str(&tail);
        let mut seen = Vec::new();
        let rest = integer_rows(text.as_bytes(), ["n"], JsonRecordEnd::Line, |[n]| {
            seen.push(n);
            true
        });
        assert_eq!(seen, expected);
        assert_eq!(rest, tail.as_bytes());
    }

    #[test]
    fn rotating_lines_validate_duplicates_and_stop_at_exact_row_boundaries() {
        for period in 2..=8 {
            let mut input = String::new();
            let mut expected = Vec::new();
            let mut offsets = Vec::new();
            for i in 0..period * 4 {
                let slot = i % period;
                let tag = i % 10;
                let key = 100 + i;
                let n = -10 - i;
                if slot % 2 == 0 {
                    input.push_str(&format!(
                        r#"{{"n":123,"k{slot}":"{tag}","p":{key},"n":{n}}}"#
                    ));
                    input.push('\n');
                } else {
                    input.push_str(&format!(
                        r#"{{"p":99, "n":{n}, "k{slot}":"{tag}", "p":{key}}}"#
                    ));
                    input.push_str("\r\n");
                }
                expected.push([key, n]);
                offsets.push(input.len());
            }
            let bad = "{\"p\":111,\"n\":01}\n".repeat(12);
            input.push_str(&bad);
            for (i, offset) in offsets.iter().enumerate() {
                let mut seen = Vec::new();
                let tail = integer_rows(input.as_bytes(), ["p", "n"], JsonRecordEnd::Line, |row| {
                    seen.push(row);
                    seen.len() <= i
                });
                assert_eq!(seen, expected[..=i]);
                assert_eq!(tail, &input.as_bytes()[*offset..]);
            }
            let mut count = 0;
            let tail = integer_rows(input.as_bytes(), [], JsonRecordEnd::Line, |[]| {
                count += 1;
                true
            });
            assert_eq!(count, expected.len());
            assert_eq!(tail, bad.as_bytes());
        }
    }

    #[test]
    fn rotating_lines_grow_after_a_partial_cycle_and_preserve_the_failed_row() {
        // A and B start a two-line cycle. C appears instead of B, then D
        // instead of C. A failure after the layout budget still belongs
        // to the ordinary reader, even if the earlier rows were valid.
        let keys = concat!("ab", "ac", "abd", "abcde", "abcdef", "abcdefg", "abcdefgh", "abcdefgh");
        let mut data = String::new();
        let mut ends = Vec::new();
        for (i, key) in keys.chars().enumerate() {
            data.push_str(&format!("{{\"{key}\":1,\"n\":{}}}\n", 10 + i));
            ends.push(data.len());
        }
        let extra = "{\"i\":1,\"n\":99}\n".repeat(12);
        data.push_str(&extra);
        for limit in 1..=keys.len() + 1 {
            let mut seen = 0;
            let tail = integer_rows(data.as_bytes(), ["n"], JsonRecordEnd::Line, |[n]| {
                assert_eq!(n, 10 + seen as i64);
                seen += 1;
                seen < limit
            });
            assert_eq!(seen, limit.min(keys.len()));
            assert_eq!(tail, &data.as_bytes()[ends[seen - 1]..]);
        }
    }

    #[test]
    fn dynamic_width_runs_stop_on_the_exact_record_requested() {
        let mut data = String::new();
        let mut ends = Vec::new();
        for i in 0..48 {
            data.push_str(&format!(
                "{{\"tag\":\"s{}\",\"n\":{},\"other\":{}}}\r\n",
                i % 16,
                100 + i,
                i % 10
            ));
            ends.push(data.len());
        }
        data.push_str(&" ".repeat(WINDOW));
        for (stop, &end) in ends.iter().enumerate() {
            let mut seen = 0;
            let tail = integer_rows(data.as_bytes(), ["n"], JsonRecordEnd::Line, |[n]| {
                assert_eq!(n, 100 + seen as i64);
                seen += 1;
                seen <= stop
            });
            assert_eq!(seen, stop + 1);
            assert_eq!(tail, &data.as_bytes()[end..]);
        }
    }

    #[test]
    fn biased_ranges_accept_all_and_only_the_learned_bytes() {
        let text = "{\"key\":\" !#[]a华\",\"n\":42}\r\n";
        let mut bytes = padded(text.as_bytes());
        let row = IntegerRow::learn_terminated(&bytes, ["n"], JsonRecordEnd::Line).unwrap();
        let tag = text.find(' ').unwrap();
        let number = text.find("42").unwrap();
        for i in 0..WINDOW {
            let original = bytes[i];
            for byte in 0..=255 {
                bytes[i] = byte;
                let valid = if i >= text.len() {
                    true
                } else if (tag..tag + 6).contains(&i) {
                    match (i - tag) / 2 {
                        0 => (b' '..=b'!').contains(&byte),
                        1 => (b'#'..=b'[').contains(&byte),
                        _ => (b']'..=127).contains(&byte),
                    }
                } else if i == tag + 6 {
                    // 华 starts with E5. Accept any unrestricted lead of
                    // the same class and keep both continuations valid.
                    (0xe1..=0xec).contains(&byte)
                } else if (tag + 7..tag + 9).contains(&i) {
                    (0x80..=0xbf).contains(&byte)
                } else if i == number {
                    (b'1'..=b'9').contains(&byte)
                } else if i == number + 1 {
                    byte.is_ascii_digit()
                } else {
                    byte == original
                };
                assert_eq!(row.scan(&bytes).is_some(), valid, "offset {i}, byte {byte}");
            }
            bytes[i] = original;
        }
    }

    #[test]
    fn integer_rows_require_complete_terminators_within_the_window() {
        let field = NumberProjection::Field("n");
        for (end, ending) in [
            (JsonRecordEnd::Line, "\n"),
            (JsonRecordEnd::Line, "\r\n"),
            (JsonRecordEnd::Comma, ","),
            (JsonRecordEnd::Comma, " \t,"),
        ] {
            // Cross every compact validation prefix, including the largest
            // one where an additional byte requires ordinary decoding.
            for len in (32..=WINDOW)
                .step_by(16)
                .flat_map(|limit| [limit - 1, limit, limit + 1])
            {
                let prefix = r#"{"n":-1,"n":42"#;
                let pad = " ".repeat(len - prefix.len() - 1 - ending.len());
                let line = format!("{prefix}{pad}}}{ending}");
                let input = line.repeat(10);
                let mut seen = 0;
                let rest = field.integer_rows(input.as_bytes(), end, |n| {
                    assert_eq!(n, Some(42));
                    seen += 1;
                    seen < 2
                });
                let expected = if len <= WINDOW { 2 } else { 0 };
                assert_eq!(seen, expected);
                assert_eq!(rest, &input.as_bytes()[expected * len..]);
                // Changing any byte in a learned terminator must fail,
                // even if the next object and its own terminator are intact.
                for i in len - ending.len()..len {
                    let mut bytes = input.as_bytes().to_vec();
                    bytes[2 * len + i] = b'x';
                    for projection in [field, NumberProjection::Skip] {
                        let rest = projection.integer_rows(&bytes, end, |_| true);
                        assert_eq!(rest, &bytes[expected * len..]);
                    }
                }
            }
        }
    }

    #[test]
    fn array_rows_confirm_both_layouts_without_consuming_lookahead() {
        let a = r#"{"n":42,"flag":true},"#;
        let b = r#"{"flag":false,"n":-7} , "#;
        let prefix = format!("{a}{b}").repeat(32);
        let bad = r#"{"n":01,"flag":true},"#;
        let data = format!("{prefix}{bad}{prefix}");
        let field = NumberProjection::Field("n");
        let mut values = Vec::new();
        let tail = field.integer_rows(data.as_bytes(), JsonRecordEnd::Comma, |n| {
            values.push(n.unwrap());
            true
        });
        assert_eq!(values, [42, -7].repeat(32));
        assert_eq!(tail, &data.as_bytes()[prefix.len()..]);

        let mut first = None;
        let tail = field.integer_rows(data.as_bytes(), JsonRecordEnd::Comma, |n| {
            first = n;
            false
        });
        assert_eq!(first, Some(42));
        assert_eq!(tail, &data.as_bytes()[a.len()..]);

        // Invalid separators and a third, unrelated layout cannot confirm A.
        let other = r#"{"x":1,"n":11},"#;
        for text in [
            format!("{a}{}{a}{prefix}", b.replace(" , ", " ; ")),
            format!("{a}{b}{other}{prefix}"),
        ] {
            let rest = field.integer_rows(text.as_bytes(), JsonRecordEnd::Comma, |_| {
                panic!("an unconfirmed layout must stay in the ordinary reader")
            });
            assert_eq!(rest, text.as_bytes());
        }
    }

    #[test]
    fn integer_rows_keep_final_fields_and_stop_before_unmatched_records() {
        let a = "{\"n\":0,\"n\":42,\"t\":\"a\"}\n";
        let b = "{\"n\":1,\"n\":-123,\"t\":\"bb\"}\r\n";
        let prefix = format!("{a}{a}{b}{b}{a}{a}");
        for other in [
            r#"{"n":0,"n":01,"t":"a"}"#,
            r#"{"n":0,"n":42,"t":"\q"}"#,
            r#"{"n":0,"n":42,"n":null}"#,
            r#"{"n":"42"}"#,
            r#"{"n":9223372036854775808}"#,
            r#"{"n":3.5}"#,
            r#"{"x":42}"#,
        ] {
            let input = format!("{prefix}{other}\n{}", a.repeat(8));
            let mut values = Vec::new();
            let rest = NumberProjection::Field("n").integer_rows(
                input.as_bytes(),
                JsonRecordEnd::Line,
                |n| {
                    values.push(n.unwrap());
                    true
                },
            );
            assert_eq!(values, [42, 42, -123, -123, 42, 42]);
            assert_eq!(rest, &input.as_bytes()[prefix.len()..]);
        }
    }

    #[test]
    fn integer_rows_validate_ignored_bytes_even_with_zero_or_two_projected_cells() {
        let accepted = "{\"p\":0,\"x\":11,\"p\":7,\"n\":99,\"n\":-3}\r\n";
        let rejected = "{\"p\":7,\"x\":22,\"p\":0,\"n\":42,\"n\":-5}\r\n";
        let bad = rejected.replace("22", "02");
        let input = format!("{accepted}{rejected}{accepted}{bad}{}", rejected.repeat(4));
        let unconsumed = &input.as_bytes()[2 * accepted.len() + rejected.len()..];
        for projection in [NumberProjection::Skip, NumberProjection::Scalar] {
            let mut count = 0;
            let rest = projection.integer_rows(input.as_bytes(), JsonRecordEnd::Line, |value| {
                assert!(value.is_none());
                count += 1;
                true
            });
            assert_eq!(count, 3);
            assert_eq!(rest, unconsumed);
        }

        let fields = JsonFields {
            columns: &indexmap::indexmap! { "n".into() => true, "p".into() => false },
            required: Some(1),
        };
        for (output, first, second) in [
            (None, None, None),
            (Some(1), Some(7), Some(0)),
            (Some(0), Some(-3), Some(-5)),
        ] {
            let mut rows = Vec::new();
            let rest = fields.filtered_integer_rows(
                input.as_bytes(),
                JsonRecordEnd::Line,
                output,
                |key, value| {
                    rows.push((key, value));
                    true
                },
            );
            assert_eq!(rows, [(7, first), (0, second), (7, first)]);
            assert_eq!(rest, unconsumed);
        }
    }

    #[test]
    fn integer_row_accepts_only_equivalent_validated_bytes() {
        let rows: &[&[u8]] = &[
            br#"{"tag":"abcdefghijklmnopqrstuvwxyzabcdefghijklmnopqrstuvwxyz","n":9876,"tail":true}"#,
            br#"{"n":0,"ignored":-3,"s":"!#a[ ]"}"#,
            br#"{"n":123456789012345678,"v":-123456789012345678,"t":true}"#,
            r#"{"n":0, "tag":"华东12😀", "n":-21, "tail": -0.25 }"#.as_bytes(),
        ];
        for &row in rows {
            let mut bytes = padded(row);
            let shape = IntegerRow::learn(&bytes, ["n"]).unwrap();
            assert_eq!(shape.scan(&bytes).unwrap().1, row.len());
            assert!(shape.scan(&bytes[..WINDOW - 1]).is_none());
            // Any accepted one-byte mutation must be a complete object with
            // exactly the same boundary and value under the plain decoder.
            for i in 0..WINDOW {
                let original = bytes[i];
                for byte in 0..=255 {
                    bytes[i] = byte;
                    if let Some(([n], used)) = shape.scan(&bytes) {
                        assert_eq!(used, row.len());
                        assert!(
                            matches!(
                                plain::object(&bytes, Some("n")),
                                Some((Some(plain::Cell::Int(value)), len)) if value == n && len == used
                            ),
                            "position {i}, byte {byte}"
                        );
                    }
                }
                bytes[i] = original;
            }
        }
    }

    #[test]
    fn paired_windows_validate_both_final_fields_and_ignore_short_tails() {
        let row = r#"{"a": true, "b": 7, "tag": "华东", "a": -19, "b": 503}"#.as_bytes();
        let mut sample = padded(row);
        let mut rows = IntegerRows::default();
        let names = || ["b", "a"];
        assert!(rows.project(&sample, names).is_none());
        for _ in 0..10 {
            assert!(rows.project(row, names).is_none());
        }
        assert_eq!(rows.project(&sample, names), Some(([503, -19], row.len())));
        let shape = rows.slots[0].as_ref().unwrap();
        for i in 0..row.len() {
            for byte in 0..=255 {
                sample[i] = byte;
                if let Some((values, end)) = shape.scan(&sample) {
                    assert_eq!(end, row.len());
                    for (field, value) in names().into_iter().zip(values) {
                        assert!(matches!(
                            plain::object(&sample, Some(field)),
                            Some((Some(plain::Cell::Int(n)), used)) if n == value && used == end
                        ));
                    }
                }
            }
            sample[i] = row[i];
        }
        for invalid in [
            br#"{"a":7,"b":9,"b":"1"}"#.as_slice(),
            br#"{"a":7,"b":9,"a":null}"#,
            br#"{"a":7,"b":1000000000000000000}"#,
            br#"{"a":7,"c":1}"#,
        ] {
            assert!(IntegerRow::learn(&padded(invalid), names()).is_none());
        }
    }

    #[test]
    fn paired_windows_recover_after_a_missing_field_but_bound_failed_attempts() {
        let names = || ["status", "ms"];
        let missing = padded(br#"{"status":200}"#);
        let sample = br#"{"status":503,"ms":11}"#;
        let row = padded(sample);
        let mut rows = IntegerRows::default();
        assert!(rows.project(&missing, names).is_none());
        assert!(rows.project(&row, names).is_none());
        assert_eq!(rows.project(&row, names), Some(([503, 11], sample.len())));
        for _ in 0..8 {
            assert!(rows.project(&missing, names).is_none());
        }
        assert_eq!(rows.budget, 0);
        assert!(rows
            .project(&row, || panic!("learning should be disabled"))
            .is_none());
    }

    #[test]
    fn compact_offsets_cover_the_last_byte_of_the_window() {
        let mut row = [b' '; WINDOW];
        row[0] = b'{';
        let tail = br#""n":0,"n":-999999999999999999}"#;
        row[WINDOW - tail.len()..].copy_from_slice(tail);
        let shape = IntegerRow::learn(&row, ["n"]).unwrap();
        assert_eq!(shape.scan(&row), Some(([-999_999_999_999_999_999], WINDOW)));
        row[WINDOW - 1] = b']';
        assert!(shape.scan(&row).is_none());
    }

    #[test]
    fn rotating_layouts_resume_integer_validation_after_type_changes() {
        let mut sequence = LayoutSequence::default();
        let first = padded(br#"{"n":-1,"n":null}"#);
        let second = padded(br#"{"x":1,"n":50}"#);
        let integer = padded(br#"{"n":-1,"n":42}"#);
        let malformed = padded(br#"{"n":-1,"n":01}"#);
        for row in [&first, &second, &integer, &second] {
            sequence.scan("n", row).unwrap();
        }
        let layout = sequence.slots[0].as_ref().unwrap();
        assert!(layout.integer.is_some());
        assert_eq!(layout.relearn, 7);
        assert!(sequence.scan("n", &malformed).is_none());
        assert!(matches!(
            sequence.scan("n", &integer),
            Some((Some(NumericValue::Int(42)), _))
        ));
    }

    #[test]
    fn integer_rows_respect_last_key_and_stop_learning_on_churn() {
        let sample = padded(br#"{"n":0,"n":-12,"tag":"run-1"}"#);
        let mut rows = IntegerRows::default();
        rows.observe(&sample, ["n"]);
        let changed = br#"{"n":5,"n":-97,"tag":"abc-9"}"#;
        assert_eq!(rows.scan(&padded(changed)), Some(([-97], changed.len())));
        for bad in [
            br#"{"n":0,"n":-01,"tag":"run-1"}"#.as_slice(),
            br#"{"n":0,"n":-12,"tag":"ru\-1"}"#,
            b"{\"n\":0,\"n\":-12,\"tag\":\"ru\xff-1\"}",
            br#"{"n":0,"n":-12,"tag":"run-1"]"#,
        ] {
            assert!(rows.scan(&padded(bad)).is_none());
        }
        for row in [
            br#"{"n":0,"n":-0}"#.as_slice(),
            br#"{"n":1,"n":"2"}"#,
            br#"{"n":1,"n":2.3}"#,
            br#"{"m":1}"#,
            br#"{"n":1000000000000000000}"#,
            br#"{"n":123,"other":"bad\q"}"#,
        ] {
            assert!(IntegerRow::learn(&padded(row), ["n"]).is_none());
        }
        for i in 1..16 {
            let row = format!(r#"{{"n":1,"tag":"{}"}}"#, "x".repeat(i));
            let buffer = padded(row.as_bytes());
            assert!(rows.scan(&buffer).is_none());
            rows.observe(&buffer, ["n"]);
        }
        assert_eq!(rows.budget, 0);
    }

    #[test]
    fn integer_slots_follow_width_changes_and_keep_last_duplicate() {
        let mut slots = IntegerRows::default();
        for width in 1..=18 {
            let digits = &"987654321012345678"[..width];
            let text = format!(r#"{{"n":5,"n":-{digits}}}"#);
            let row = padded(text.as_bytes());
            slots.observe(&row, ["n"]);
            for _ in 0..LEARN_COST {
                assert_eq!(
                    slots.scan(&row),
                    Some(([-digits.parse::<i64>().unwrap()], text.len()))
                );
            }
        }
    }

    #[test]
    fn rotating_integers_bound_relearning_and_validate_the_suffix() {
        let rows: Vec<_> = (0..32)
            .map(|i| {
                let text = format!(
                    r#"{{"n":0,"n":{},"ok":true}}"#,
                    if i % 2 == 0 { 9 } else { 10 }
                );
                padded(text.as_bytes())
            })
            .collect();
        let other = padded(br#"{"tag":"x","n":-1}"#);
        let mut sequence = LayoutSequence::default();
        for (i, row) in rows.iter().enumerate() {
            let expected = if i % 2 == 0 { 9 } else { 10 };
            assert!(
                matches!(sequence.scan("n",row), Some((Some(NumericValue::Int(v)),_)) if v == expected)
            );
            assert!(sequence.scan("n", &other).is_some());
        }
        let slot = sequence.slots[0].as_ref().unwrap();
        assert_eq!(slot.relearn, 0);
        assert!(slot.integer.is_none());
        assert!(sequence.slots[1].as_ref().unwrap().integer.is_some());
        let bad = padded(br#"{"n":0,"n":11,"ok":truX}"#);
        assert!(sequence.scan("n", &bad).is_none());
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
    fn rotating_field_runs_validate_the_last_value_and_both_sides() {
        let first: &[u8] = br#"{"n":0,"n":1,"ok":true}"#;
        let second: &[u8] = br#"{"ok":false,"n":2}"#;
        let mut sequence = LayoutSequence::default();
        for row in [first, second] {
            sequence.scan("n", row).unwrap();
        }
        let changed = br#"{"n":0,"n":-12345,"ok":true},{}"#;
        let (sample, used) = sequence.scan("n", changed).unwrap();
        assert!(matches!(sample, Some(NumericValue::Int(-12345))));
        assert_eq!(&changed[used..], b",{}");
        sequence.scan("n", second).unwrap();
        assert!(sequence.slots[0].as_ref().unwrap().fixed.is_some());
        for row in [
            br#"{"n":01,"n":3,"ok":true}"#.as_slice(),
            br#"{"n":0,"n":03,"ok":true}"#,
            br#"{"n":0,"n":3,"ok":tru}"#,
            br#"{"n":0,"n":3,"ok":true"#,
        ] {
            assert!(sequence.scan("n", row).is_none());
        }
        let other = br#"{"n":9,"n":42,"ok":false}"#;
        let (sample, used) = sequence.scan("n", other).unwrap();
        assert!(matches!(sample, Some(NumericValue::Int(42))));
        assert_eq!(used, other.len());
        assert!(sequence.slots[0].as_ref().unwrap().fixed.is_none());
        assert!(sequence.slots[1].as_ref().unwrap().fixed.is_some());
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

    #[test]
    fn unordered_layouts_check_the_full_row_and_stop_after_four_misses() {
        let tight: &[u8] = br#"{"id":0,"n":11}"#;
        let spaced: &[u8] = br#"{"id": 1,"n":-1,"n":22,"ok":true}"#;
        let other: &[u8] = br#"{"tag":"x","n":33}"#;
        let last: &[u8] = br#"{"x":0,"n":44,"v":1}"#;
        let mut sequence = LayoutSequence::default();
        // Each miss resets the prediction to tight. Several other layouts
        // recur before all eight slots have been used.
        for row in [tight, spaced, other, last, spaced, other, last, spaced] {
            assert!(sequence.scan("n", row).is_some());
        }
        assert_eq!(sequence.learned, sequence.slots.len());
        assert_eq!(sequence.count, 0);

        // The longer prefix must win even when the shorter one was seen first.
        let changed: &[u8] = br#"{"id": 8,"n":99,"n":-23,"ok":false}"#;
        for (row, expected) in [(changed, -23), (tight, 11), (other, 33), (last, 44)] {
            let (sample, used) = sequence.scan("n", row).unwrap();
            assert_eq!(used, row.len());
            assert!(matches!(sample, Some(NumericValue::Int(n)) if n == expected));
        }
        assert_eq!(sequence.count, 4);

        // Same first key, different remaining keys: retry ordinary projection.
        let reordered = br#"{"x":0,"v":1,"n":55}"#;
        assert!(sequence.scan("n", reordered).is_none());
        let (sample, used) = NumberProjection::Field("n")
            .plain_object(reordered)
            .unwrap();
        assert_eq!(used, reordered.len());
        assert!(matches!(sample, Some(NumericValue::Int(55))));
        assert_eq!(sequence.misses, 1);
        assert!(sequence.scan("n", other).is_some());
        assert_eq!(sequence.misses, 0);

        for (i, row) in [
            br#"{"id": 8,"n":99,"n":2,"ok":1e999}"#.as_slice(),
            br#"{"id":0,"n":01}"#,
            br#"{"tag":"bad\q","n":33}"#,
            br#"{"missing":0,"n":1}"#,
        ]
        .into_iter()
        .enumerate()
        {
            assert!(sequence.scan("n", row).is_none());
            assert_eq!(sequence.disabled, i == 3);
        }
    }

    #[test]
    fn a_single_repeated_layout_does_not_enable_the_index() {
        let rows: Vec<_> = [0, 1, 2, 1, 3, 1, 4, 5, 6]
            .iter()
            .map(|i| format!(r#"{{"key{i}":0,"n":1}}"#))
            .collect();
        let mut sequence = LayoutSequence::default();
        for row in &rows[..8] {
            assert!(sequence.scan("n", row.as_bytes()).is_some());
        }
        assert!(sequence.scan("n", rows[8].as_bytes()).is_none());
        assert!(sequence.disabled);
    }
}
