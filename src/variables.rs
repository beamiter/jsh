//! Shell variables: values, attributes and bash's dynamic scope chain.
//!
//! Bash resolves every variable reference through a stack of variable
//! contexts — one per running function, plus the temporary environment that
//! a command's prefix assignments (`IFS=, read ...`) create — over the global
//! table. A reference finds the innermost context that holds the name, even
//! one that merely *declares* it (`local x` with no value shadows a global `x`
//! as unset), and an assignment to a name that no context holds creates a
//! global. Only `local`, `declare` and `typeset` inside a function make
//! locals. Getting this wrong is not cosmetic: a function that sets a global
//! (`f() { x=1; }`) is how most scripts return values.
//!
//! Every variable is one [`Variable`]: a [`VarValue`] (scalar, sparse indexed
//! array, associative array, or declared-but-unset) and its [`VarAttrs`].
//! The process environment is kept equal to the exported variables that are
//! visible from the current scope, because external commands are started
//! with `execvp`, which hands the child the process environment.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsStr, OsString};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::unix::ffi::OsStrExt;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use crate::environment::{remove_env_checked, set_env_checked, AbortKind, ShellState};
use crate::expand::constant_index;
use crate::parser::ast::Word;

/// Negative cache for process environment lookups. Store two bits of a
/// name's hash in one word. A collision only costs an extra getenv, which
/// remains authoritative. Never clearing bits makes removals and shared
/// shell snapshots safe, with fixed space even after many exports.
struct EnvNames([AtomicU64; 512]);

impl EnvNames {
    const fn new() -> Self {
        Self([const { AtomicU64::new(0) }; 512])
    }

    fn location(&self, name: &str) -> (&AtomicU64, u64) {
        let mut hash = DefaultHasher::new();
        name.hash(&mut hash);
        let bits = hash.finish();
        let mask = (1 << (bits & 63)) | (1 << ((bits >> 6) & 63));
        (&self.0[(bits >> 12) as usize % self.0.len()], mask)
    }

    fn record(&self, name: &str) {
        let (word, mask) = self.location(name);
        word.fetch_or(mask, Ordering::Relaxed);
    }

    fn may_contain(&self, name: &str) -> bool {
        let (word, mask) = self.location(name);
        word.load(Ordering::Relaxed) & mask == mask
    }
}

static ENV_NAMES: EnvNames = EnvNames::new();

/// Every shell imports its process environment before assigning variables.
/// Reuse that snapshot for the negative cache instead of retaining a second
/// copy of every name or locking a table on each arithmetic assignment.
pub(crate) fn inherited_variables(
    inherited: impl Iterator<Item = (OsString, OsString)>,
) -> HashMap<String, Variable> {
    // Allow space for IFS, the other shell defaults, and SHLVL.
    let mut globals = HashMap::with_capacity(inherited.size_hint().0 + 13);
    for (key, value) in inherited {
        let Ok(name) = key.into_string() else {
            continue;
        };
        // A non-UTF-8 value stays in the process environment for exec. Its
        // name still matters if the script assigns a shell variable later.
        ENV_NAMES.record(&name);
        if let Ok(value) = value.into_string() {
            globals.insert(name, Variable::exported(value));
        }
    }
    globals
}

fn may_be_in_env(name: &str) -> bool {
    ENV_NAMES.may_contain(name)
}

/// Bash's limit on following a chain of namerefs (`NAMEREF_MAX`). A longer
/// chain is reported as circular rather than followed forever.
const MAX_NAMEREF_DEPTH: usize = 8;

/// The variable attributes `declare` manages, as one bit set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct VarAttrs(u16);

impl VarAttrs {
    pub const NONE: Self = Self(0);
    /// `-x`: passed to the environment of executed commands.
    pub const EXPORT: Self = Self(1 << 0);
    /// `-r`: may not be assigned or unset.
    pub const READONLY: Self = Self(1 << 1);
    /// `-i`: assignments are evaluated as arithmetic.
    pub const INTEGER: Self = Self(1 << 2);
    /// `-l`: assigned values are lowercased.
    pub const LOWER: Self = Self(1 << 3);
    /// `-u`: assigned values are uppercased.
    pub const UPPER: Self = Self(1 << 4);
    /// `-c`: assigned values are capitalized (first character upper, rest lower).
    pub const CAPITALIZE: Self = Self(1 << 5);
    /// `-n`: the value names another variable that references resolve to.
    pub const NAMEREF: Self = Self(1 << 6);
    /// `-a`: indexed array.
    pub const ARRAY: Self = Self(1 << 7);
    /// `-A`: associative array.
    pub const ASSOC: Self = Self(1 << 8);
    /// `-t`: trace (only meaningful for functions; kept so `declare -p` echoes it).
    pub const TRACE: Self = Self(1 << 9);
    /// A function adopted this local from a prefix assignment (`x=4 f`).
    /// Internal only. Its first unset can retain the export attribute.
    const FROM_PREFIX: Self = Self(1 << 10);
    /// Bash 5.2 merges a prefix reached via a local reference at each
    /// function return. Unsetting the binding clears the pending merge.
    const PROPAGATE: Self = Self(1 << 11);
    /// A temporary target is visible to ordinary lookup but not local -p.
    pub(crate) const TEMP_TARGET: Self = Self(1 << 12);

    /// The case-conversion attributes, at most one of which is ever set.
    pub const CASE: Self = Self(Self::LOWER.0 | Self::UPPER.0 | Self::CAPITALIZE.0);

    /// Attribute letters in the order `declare -p` prints them.
    const LETTERS: [(char, VarAttrs); 10] = [
        ('a', Self::ARRAY),
        ('A', Self::ASSOC),
        ('i', Self::INTEGER),
        ('n', Self::NAMEREF),
        ('r', Self::READONLY),
        ('t', Self::TRACE),
        ('x', Self::EXPORT),
        ('c', Self::CAPITALIZE),
        ('l', Self::LOWER),
        ('u', Self::UPPER),
    ];

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The attribute for one `declare` option letter.
    pub fn from_letter(letter: char) -> Option<Self> {
        Self::LETTERS
            .iter()
            .find(|(l, _)| *l == letter)
            .map(|(_, attr)| *attr)
    }

    /// Letters as `declare -p` prints them (`declare -irx n=...` → `"irx"`).
    pub fn letters(self) -> String {
        Self::LETTERS
            .iter()
            .filter(|(_, attr)| self.contains(*attr))
            .map(|(l, _)| *l)
            .collect()
    }

    /// Parse [`Self::letters`] back (session snapshots store attributes so).
    pub fn from_letters(text: &str) -> Option<Self> {
        let mut attrs = Self::NONE;
        for letter in text.chars() {
            attrs.insert(Self::from_letter(letter)?);
        }
        Some(attrs)
    }
}

/// Upper bound on the UTF-8 payload stored by a single mapfile invocation.
pub(crate) const MAX_MAPFILE_BYTES: usize = 256 * 1024 * 1024;
/// Even empty records require indices and can later become owned strings.
pub(crate) const MAX_MAPFILE_RECORDS: usize = MAX_MAPFILE_BYTES / size_of::<(i64, String)>();

/// A checkpoint between complete records. Both fields fit within
/// mapfile's byte and record limits, including the retained separators.
#[derive(Debug)]
struct RecordPage {
    first: u32,
    start: u32,
}

/// ASCII delimiters identify whole records even after replacing malformed
/// UTF-8. A retained delimiter is part of the value, while a trimmed one
/// serves only as a boundary. Cache both edges for constant-time access,
/// including $_ after a full-array printf. Use sparse page boundaries
/// for occasional interior lookups, then count delimiters by byte window
/// for scattered reads. Only heavy use requires a full offset table.
#[derive(Debug, Default)]
struct DelimitedRecords {
    byte: u8,
    trim: bool,
    count: usize,
    first_end: usize,
    last_start: usize,
    // A retained line may end at EOF or at a NUL before its delimiter.
    // Its boundary is implicit until another record is appended.
    unterminated: bool,
    pages: Vec<RecordPage>,
    probes: AtomicUsize,
    ranks: OnceLock<Vec<u32>>,
    offsets: OnceLock<Vec<u32>>,
}

impl DelimitedRecords {
    fn append(&mut self, start: usize, end: usize, count: usize) {
        // Reuse the record count from each complete input block. Coalesce
        // short reads and individually decoded records up to 64 KiB.
        // Isolate an unterminated tail so earlier pages still end with
        // their delimiter, even when the final value is empty.
        if self.unterminated
            || self
                .pages
                .last()
                .is_none_or(|page| end - page.start as usize > 64 * 1024)
        {
            self.pages.push(RecordPage {
                first: self.count as u32,
                start: start as u32,
            });
        }
        self.count += count;
        self.ranks.take();
        self.offsets.take();
    }

    fn index(&self, text: &str, capacity: usize) -> Vec<u32> {
        let mut ends = Vec::with_capacity(capacity);
        // Enumerate delimiter positions in dense text a word at a time.
        // A lane is zero after XOR exactly when its byte matches. Adding
        // 127 to the low 7 bits sets bit 7 on any nonzero low bits, with
        // no carry into the next lane. Keep the original high bits too.
        if self.count * 32 >= text.len() {
            let (words, tail) = text.as_bytes().as_chunks::<8>();
            let mask = u64::from_le_bytes([self.byte; 8]);
            const LOW: u64 = 0x7f7f7f7f7f7f7f7f;
            for (i, &word) in words.iter().enumerate() {
                let diff = u64::from_le_bytes(word) ^ mask;
                let mut hits = !(((diff & LOW) + LOW) | diff | LOW);
                while hits != 0 {
                    ends.push((i * 8) as u32 + hits.trailing_zeros() / 8 + 1);
                    hits &= hits - 1;
                }
            }
            let base = words.len() * 8;
            ends.extend(memchr::memchr_iter(self.byte, tail).map(|pos| (base + pos + 1) as u32));
        } else {
            ends.extend(
                memchr::memchr_iter(self.byte, text.as_bytes()).map(|pos| (pos + 1) as u32),
            );
        }
        if self.unterminated {
            ends.push(text.len() as u32);
        }
        debug_assert_eq!(ends.len(), self.count);
        ends
    }

    /// Cumulative delimiter counts let an interior lookup search two
    /// small windows at most, even when the row spans many windows.
    fn ranked<'a>(&self, text: &'a str, index: usize) -> Option<&'a str> {
        const WIDTH: usize = 512;
        debug_assert!(index > 0 && index + 1 < self.count);
        let bytes = text.as_bytes();
        let ranks = self.ranks.get_or_init(|| {
            let mut count = 0;
            bytes
                .chunks(WIDTH)
                .map(|part| {
                    count += memchr::memchr_iter(self.byte, part).count() as u32;
                    count
                })
                .collect()
        });
        // Edge lookups, including an unterminated last row, are handled
        // before this method. Both delimiters therefore exist.
        let window = ranks.partition_point(|&n| n as usize <= index);
        let base = window * WIDTH;
        let before = if window == 0 {
            0
        } else {
            ranks[window - 1] as usize
        };
        let local = index - before;
        let mut ends =
            memchr::memchr_iter(self.byte, &bytes[base..(base + WIDTH).min(bytes.len())]);
        let start = if local == 0 {
            // Skip windows with no delimiter, without rescanning the row.
            let prev = ranks[..window].partition_point(|&n| (n as usize) < index) * WIDTH;
            prev + memchr::memrchr(self.byte, &bytes[prev..prev + WIDTH])? + 1
        } else {
            base + ends.nth(local - 1)? + 1
        };
        Some(&text[start..base + ends.next()? + usize::from(!self.trim)])
    }

    fn probe<'a>(&self, text: &'a str, index: usize) -> Option<&'a str> {
        let next = self.pages.partition_point(|p| p.first as usize <= index);
        let page = &self.pages[next - 1];
        let (end, limit) = self.pages.get(next).map_or((text.len(), self.count), |p| {
            (p.start as usize, p.first as usize)
        });
        let block = &text[page.start as usize..end];
        let count = limit - page.first as usize;
        // A record larger than the page budget occupies its own page.
        if count == 1 {
            return Some(&block[..block.len() - usize::from(self.trim)]);
        }
        if count == block.len() {
            return Some(&block[..usize::from(!self.trim)]);
        }
        let local = index - page.first as usize;
        // Start at the nearer edge, including for negative subscripts.
        if local >= count / 2 {
            let mut ends = memchr::memrchr_iter(self.byte, block.as_bytes());
            let end = ends.nth(count - 1 - local)? + usize::from(!self.trim);
            return Some(&block[ends.next()? + 1..end]);
        }
        let mut ends = memchr::memchr_iter(self.byte, block.as_bytes());
        let start = if local == 0 {
            0
        } else {
            ends.nth(local - 1)? + 1
        };
        Some(&block[start..ends.next()? + usize::from(!self.trim)])
    }
}

#[derive(Debug)]
enum RecordEnds {
    Explicit(Vec<u32>),
    Delimited(DelimitedRecords),
}

impl Default for RecordEnds {
    fn default() -> Self {
        Self::Explicit(Vec::new())
    }
}

/// An unmodified mapfile result. One 32-bit end offset per record covers
/// both the bounded payload and at most one separator byte per record.
/// No record borrows the reader's refillable input buffer.
#[derive(Debug, Default)]
pub(crate) struct PackedRecords {
    text: String,
    ends: RecordEnds,
    #[cfg(target_os = "linux")]
    prefault_failed: bool,
    // Preserve the public &String iterator for callers that require it.
    // Shell reads and printf can use slices without populating this cache.
    owned: OnceLock<Vec<Option<String>>>,
}

impl PackedRecords {
    pub(crate) fn new(delimiter: u8, trim: bool) -> Self {
        let mut records = Self::default();
        if delimiter.is_ascii() {
            records.ends = RecordEnds::Delimited(DelimitedRecords {
                byte: delimiter,
                trim: trim || delimiter == 0,
                ..DelimitedRecords::default()
            });
        }
        records
    }

    fn suffix(&self) -> &[u8] {
        match &self.ends {
            RecordEnds::Delimited(rows) if rows.trim => std::slice::from_ref(&rows.byte),
            _ => &[],
        }
    }

    /// Use the hint only to size storage. The reader still owns framing,
    /// EOF and both limits, even if the file size changes while reading.
    pub(crate) fn reserve_input(&mut self, remaining: usize) {
        let available = MAX_MAPFILE_BYTES + MAX_MAPFILE_RECORDS - self.text.len();
        // Allow for the boundary of a final unterminated record.
        let additional = remaining.saturating_add(self.suffix().len()).min(available);
        let _ = self.text.try_reserve_exact(additional);
    }

    fn prepare_append(&mut self, additional: usize) {
        // If data follows a NUL-truncated value, delimiter positions no
        // longer describe all the records. Round once so later growth by
        // doubling stops at the mapfile record cap.
        if let RecordEnds::Delimited(rows) = &mut self.ends {
            if rows.unterminated {
                let capacity = (rows.count + 1).next_power_of_two();
                let ends = if let Some(mut ends) = rows.offsets.take() {
                    ends.reserve_exact(capacity - ends.len());
                    ends
                } else {
                    rows.index(&self.text, capacity)
                };
                self.ends = RecordEnds::Explicit(ends);
            }
        }
        // Grow to a power of two even when a very long record arrives
        // first. Otherwise the next append could double an almost-full
        // 256 MiB allocation.
        let end = self.text.len() + additional;
        if end > self.text.capacity() {
            let capacity = end
                .next_power_of_two()
                .min(MAX_MAPFILE_BYTES + MAX_MAPFILE_RECORDS);
            self.text.reserve_exact(capacity - self.text.len());
        }
    }

    // Batch first-write faults for the pages this validated block will
    // overwrite. A file size hint alone must never populate pages. Older
    // kernels can reject the advice; push_str works unchanged either way.
    #[cfg(target_os = "linux")]
    fn prepare_pages(&mut self, bytes: usize) {
        use nix::libc;
        // SAFETY: sysconf reads a process constant and takes no pointers.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        if !page.is_power_of_two() || bytes < page {
            return;
        }
        // SAFETY: borrowing only the spare capacity leaves the string's
        // length and initialized UTF-8 bytes untouched.
        let spare = unsafe { self.text.as_mut_vec().spare_capacity_mut() };
        let dst = &mut spare[..bytes];
        let pad = dst.as_ptr().align_offset(page);
        let Some(aligned) = dst.get_mut(pad..) else {
            return;
        };
        let len = aligned.len() & !(page - 1);
        if len != 0 {
            // SAFETY: only whole pages within this exclusive destination
            // are advised. MADV_POPULATE_WRITE preserves their contents.
            self.prefault_failed = unsafe {
                libc::madvise(aligned.as_mut_ptr().cast(), len, libc::MADV_POPULATE_WRITE) != 0
            };
        }
    }

    /// Append a validated block ending at a complete ASCII delimiter.
    pub(crate) fn push_block(&mut self, text: &str, delimiter: u8, count: usize) {
        debug_assert!(delimiter.is_ascii() && text.as_bytes().last() == Some(&delimiter));
        debug_assert_eq!(
            count,
            memchr::memchr_iter(delimiter, text.as_bytes()).count()
        );
        let base = self.text.len();
        self.prepare_append(text.len());
        #[cfg(target_os = "linux")]
        if !self.prefault_failed && text.len() >= 32 * 1024 {
            self.prepare_pages(text.len());
        }
        self.text.push_str(text);
        let bytes = text.as_bytes();
        match &mut self.ends {
            RecordEnds::Explicit(ends) => {
                ends.extend(
                    memchr::memchr_iter(delimiter, bytes).map(|offset| (base + offset + 1) as u32),
                );
            }
            RecordEnds::Delimited(rows) => {
                debug_assert_eq!(rows.byte, delimiter);
                if rows.count == 0 {
                    rows.first_end =
                        memchr::memchr(delimiter, bytes).unwrap() + usize::from(!rows.trim);
                }
                rows.last_start = base
                    + memchr::memrchr(delimiter, &bytes[..bytes.len() - 1]).map_or(0, |i| i + 1);
                rows.append(base, self.text.len(), count);
            }
        }
    }

    pub(crate) fn push(&mut self, value: &str) {
        self.prepare_append(value.len() + self.suffix().len());
        self.text.push_str(value);
        self.finish_record(value.len());
    }

    fn finish_record(&mut self, len: usize) {
        match &mut self.ends {
            RecordEnds::Explicit(ends) => {
                ends.push(u32::try_from(self.text.len()).expect("bounded mapfile input"));
            }
            RecordEnds::Delimited(rows) => {
                rows.unterminated =
                    !rows.trim && (len == 0 || self.text.as_bytes().last() != Some(&rows.byte));
                if rows.count == 0 {
                    rows.first_end = len;
                }
                rows.last_start = self.text.len() - len;
                if rows.trim {
                    self.text.push(char::from(rows.byte));
                }
                rows.append(rows.last_start, self.text.len(), 1);
            }
        }
    }

    // Only for malformed UTF-8. Count replacement bytes before growing
    // storage so a rejected record never allocates a second decoded line.
    pub(crate) fn push_lossy(&mut self, input: &[u8], remaining: usize) -> Option<usize> {
        let mut len = 0;
        for chunk in input.utf8_chunks() {
            len += chunk.valid().len();
            if !chunk.invalid().is_empty() {
                len += char::REPLACEMENT_CHARACTER.len_utf8();
            }
            if len > remaining {
                return None;
            }
        }
        self.prepare_append(len + self.suffix().len());
        for chunk in input.utf8_chunks() {
            self.text.push_str(chunk.valid());
            if !chunk.invalid().is_empty() {
                self.text.push(char::REPLACEMENT_CHARACTER);
            }
        }
        self.finish_record(len);
        Some(len)
    }

    pub(crate) fn len(&self) -> usize {
        match &self.ends {
            RecordEnds::Explicit(ends) => ends.len(),
            RecordEnds::Delimited(rows) => rows.count,
        }
    }

    fn offsets(&self) -> &[u32] {
        match &self.ends {
            RecordEnds::Explicit(ends) => ends,
            RecordEnds::Delimited(rows) => rows
                .offsets
                .get_or_init(|| rows.index(&self.text, rows.count)),
        }
    }

    fn value_at(&self, ends: &[u32], index: usize) -> &str {
        let end = ends[index] as usize;
        let start = if index == 0 {
            0
        } else {
            ends[index - 1] as usize
        };
        &self.text[start..end - self.suffix().len()]
    }

    fn get(&self, index: usize) -> Option<&str> {
        if index >= self.len() {
            return None;
        }
        if let RecordEnds::Delimited(rows) = &self.ends {
            if let Some(ends) = rows.offsets.get() {
                return Some(self.value_at(ends, index));
            }
            if index == 0 {
                return Some(&self.text[..rows.first_end]);
            }
            if index + 1 == rows.count {
                return Some(&self.text[rows.last_start..self.text.len() - usize::from(rows.trim)]);
            }
            if !rows.unterminated && rows.count == self.text.len() {
                return Some(&self.text[..usize::from(!rows.trim)]);
            }
            // Bound rescans even for repeated reads of the same page.
            // Clones share this budget. Only OnceLock publishes any data.
            let probes = rows.probes.fetch_add(1, Ordering::Relaxed);
            if probes < rows.pages.len().div_ceil(8) {
                return rows.probe(&self.text, index);
            }
            // At most two 512-byte windows per lookup, for a cumulative
            // search budget of one quarter of the payload. For long rows,
            // go straight to offsets instead of building both tables.
            if probes < self.text.len() / 4096 && self.text.len() <= rows.count * 64 {
                return rows.ranked(&self.text, index);
            }
        }
        Some(self.value_at(self.offsets(), index))
    }

    fn values(&self) -> impl DoubleEndedIterator<Item = &str> + ExactSizeIterator {
        let ends = self.offsets();
        (0..ends.len()).map(move |index| self.value_at(ends, index))
    }

    fn materialize(&self) -> Vec<Option<String>> {
        self.values().map(|value| Some(value.to_owned())).collect()
    }
}

/// A printf run whose separators can be emitted in place or replaced
/// byte for byte. A replacement never touches bytes inside a value.
#[derive(Debug, PartialEq)]
pub(crate) struct JoinedRecords<'a> {
    pub bytes: &'a [u8],
    pub replace: Option<(u8, u8)>,
}

/// A bash indexed array. Bash arrays are sparse: `unset 'a[1]'` leaves a hole
/// that `${!a[@]}` shows, and `a=([2]=x [5]=y)` has exactly two elements.
#[derive(Debug, Clone, Default)]
pub struct IndexedArray {
    // Exclusive with slots and sparse. Convert on the first edit.
    records: Option<Arc<PackedRecords>>,
    // Sequential appends stay contiguous. An interior unset leaves a hole,
    // without having to move all later values into a tree. The last slot,
    // when present, is always occupied.
    slots: Vec<Option<String>>,
    holes: usize,
    // Only indices outside slots. A large subscript must never cause an
    // allocation proportional to its value.
    sparse: BTreeMap<i64, String>,
}

impl Eq for IndexedArray {}

impl PartialEq for IndexedArray {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.str_entries().eq(other.str_entries())
    }
}

impl IndexedArray {
    pub fn new() -> Self {
        Self::default()
    }

    /// A dense array `[0]=values[0] [1]=values[1] ...`.
    pub fn from_values(values: Vec<String>) -> Self {
        Self {
            slots: values.into_iter().map(Some).collect(),
            ..Self::default()
        }
    }

    pub(crate) fn from_records(records: PackedRecords) -> Self {
        Self {
            records: (records.len() != 0).then(|| Arc::new(records)),
            ..Self::default()
        }
    }

    pub(crate) fn joined_records(&self, suffix: &[u8]) -> Option<JoinedRecords<'_>> {
        let records = self.records.as_deref()?;
        let replace = match (records.suffix(), suffix) {
            (stored, requested) if stored == requested => None,
            ([from], [to]) => Some((*from, *to)),
            _ => return None,
        };
        Some(JoinedRecords {
            bytes: records.text.as_bytes(),
            replace,
        })
    }

    fn unpack(&mut self) {
        if let Some(records) = self.records.take() {
            self.slots = match Arc::try_unwrap(records) {
                Ok(mut unique) => unique.owned.take().unwrap_or_else(|| unique.materialize()),
                Err(shared) => shared.materialize(),
            };
        }
    }

    /// Bulk-build a nonzero mapfile origin without one tree lookup per entry.
    pub(crate) fn load_sparse(&mut self, records: impl Iterator<Item = (i64, String)>) {
        debug_assert!(self.is_empty());
        self.sparse = records.collect();
    }

    pub fn len(&self) -> usize {
        self.records.as_ref().map_or_else(
            || self.slots.len() - self.holes + self.sparse.len(),
            |records| records.len(),
        )
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, index: i64) -> Option<&str> {
        if let Some(records) = &self.records {
            return records.get(usize::try_from(index).ok()?);
        }
        match usize::try_from(index).ok().and_then(|i| self.slots.get(i)) {
            Some(slot) => slot.as_deref(),
            None => self.sparse.get(&index).map(String::as_str),
        }
    }

    pub fn set(&mut self, index: i64, value: String) {
        self.unpack();
        if index == self.slots.len() as i64 && self.sparse.is_empty() {
            self.slots.push(Some(value));
        } else if let Some(slot) = usize::try_from(index)
            .ok()
            .and_then(|i| self.slots.get_mut(i))
        {
            if slot.replace(value).is_none() {
                self.holes -= 1;
            }
        } else {
            self.sparse.insert(index, value);
        }
    }

    pub fn remove(&mut self, index: i64) -> Option<String> {
        if let Some(records) = &self.records {
            // An unset outside the array must not materialize every row.
            if usize::try_from(index).ok()? >= records.len() {
                return None;
            }
        }
        self.unpack();
        let Some(slot) = usize::try_from(index)
            .ok()
            .and_then(|i| self.slots.get_mut(i))
        else {
            return self.sparse.remove(&index);
        };
        let old = slot.take()?;
        self.holes += 1;
        while self.slots.last().is_some_and(Option::is_none) {
            self.slots.pop();
            self.holes -= 1;
        }
        // Release the backing vector when a mostly deleted array keeps
        // just a few high indices alive.
        if self.slots.len() >= 4096 && self.slots.len() - self.holes <= self.slots.len() / 8 {
            let slots = std::mem::take(&mut self.slots);
            self.holes = 0;
            self.sparse.extend(
                slots
                    .into_iter()
                    .enumerate()
                    .filter_map(|(i, value)| Some((i as i64, value?))),
            );
        } else if self.slots.capacity() > 4096 && self.slots.len() < self.slots.capacity() / 4 {
            self.slots.shrink_to_fit();
        }
        Some(old)
    }

    pub fn max_index(&self) -> Option<i64> {
        if let Some(records) = &self.records {
            return Some(records.len() as i64 - 1);
        }
        match self.sparse.last_key_value() {
            Some((&k, _)) if k >= 0 || self.slots.is_empty() => Some(k),
            _ => self.slots.len().checked_sub(1).map(|i| i as i64),
        }
    }

    /// The index `arr+=(x)` appends at: one past the highest set element.
    /// `None` once the array already reaches the largest representable index.
    pub fn next_index(&self) -> Option<i64> {
        match self.max_index() {
            Some(max) => max.checked_add(1),
            None => Some(0),
        }
    }

    /// Resolve a subscript that may count back from the end: `-1` is the
    /// highest set index, as in bash. `None` when it reaches before index 0.
    pub fn resolve(&self, index: i64) -> Option<i64> {
        if index >= 0 {
            return Some(index);
        }
        // Add the offset first so -1 still reaches i64::MAX.
        let resolved = self.max_index()?.checked_add(index + 1)?;
        (resolved >= 0).then_some(resolved)
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (i64, &String)> {
        let slots = self.records.as_ref().map_or(&self.slots, |records| {
            records.owned.get_or_init(|| records.materialize())
        });
        self.entries(slots)
    }

    pub(crate) fn str_entries(&self) -> impl DoubleEndedIterator<Item = (i64, &str)> {
        self.records
            .iter()
            .flat_map(|records| {
                records
                    .values()
                    .enumerate()
                    .map(|(i, value)| (i as i64, value))
            })
            .chain(self.entries(&self.slots).map(|(i, v)| (i, v.as_str())))
    }

    pub(crate) fn string_values(&self) -> impl DoubleEndedIterator<Item = &str> {
        self.str_entries().map(|(_, value)| value)
    }

    fn entries<'a>(
        &'a self,
        slots: &'a [Option<String>],
    ) -> impl DoubleEndedIterator<Item = (i64, &'a String)> {
        let slots = slots
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| Some((i as i64, slot.as_ref()?)));
        self.sparse
            .range(..0)
            .map(|(&i, v)| (i, v))
            .chain(slots)
            .chain(self.sparse.range(0..).map(|(&i, v)| (i, v)))
    }

    pub fn values(&self) -> impl DoubleEndedIterator<Item = &String> {
        self.iter().map(|(_, value)| value)
    }

    fn values_mut(&mut self) -> impl Iterator<Item = &mut String> {
        self.unpack();
        // Used to rewrite dense shell-maintained arrays in index order.
        debug_assert!(self.is_dense());
        self.slots
            .iter_mut()
            .flatten()
            .chain(self.sparse.values_mut())
    }

    pub fn indices(&self) -> impl DoubleEndedIterator<Item = i64> + '_ {
        // Dense indices are known without reading (or indexing) the text.
        let count = self.records.as_ref().map_or(0, |rows| rows.len() as i64);
        (0..count).chain(self.entries(&self.slots).map(|(index, _)| index))
    }

    /// True when the indices are exactly `0..len` (no holes).
    pub fn is_dense(&self) -> bool {
        self.holes == 0
            && (self.sparse.is_empty()
                || (self.sparse.first_key_value().is_some_and(|(&i, _)| i >= 0)
                    && self.max_index() == Some(self.len() as i64 - 1)))
    }
}

/// Bash's initial hash-table size for associative arrays (`ASSOC_HASH_BUCKETS`).
const ASSOC_INITIAL_BUCKETS: u64 = 1024;

/// A bash associative array.
///
/// Bash lists an associative array (`${!m[@]}`, `"${m[@]}"`, `declare -p`) in
/// the order of its hash table: bucket by bucket, each bucket's newest entry
/// first. Scripts print these and tests compare that output, so the order is
/// reproduced rather than left to Rust's randomized `HashMap`. Each entry
/// remembers bash's hash of its key and an insertion sequence number; listing
/// sorts by `(bucket, newest first)`. When bash grows the table (once the
/// entry count reaches twice the bucket count, to four times the buckets) it
/// re-inserts every item in listing order at the head of its new bucket,
/// which `Self::grow` mirrors by renumbering the sequence.
#[derive(Debug, Clone)]
pub struct AssocArray {
    entries: HashMap<String, AssocEntry>,
    buckets: u64,
    next_seq: u64,
}

#[derive(Debug, Clone)]
struct AssocEntry {
    value: String,
    hash: u32,
    seq: u64,
}

impl Default for AssocArray {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            buckets: ASSOC_INITIAL_BUCKETS,
            next_seq: 0,
        }
    }
}

impl PartialEq for AssocArray {
    /// Two associative arrays are equal when they map the same keys to the
    /// same values; the listing order is a property of their history.
    fn eq(&self, other: &Self) -> bool {
        self.entries.len() == other.entries.len()
            && self
                .entries
                .iter()
                .all(|(k, e)| other.entries.get(k).is_some_and(|o| o.value == e.value))
    }
}

/// Bash's `hash_string`: 32-bit FNV-1 (multiply, then xor) over the bytes.
fn bash_hash(key: &str) -> u32 {
    let mut hash: u32 = 2_166_136_261;
    for byte in key.bytes() {
        hash = hash.wrapping_mul(16_777_619);
        hash ^= u32::from(byte);
    }
    hash
}

impl AssocArray {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(|e| e.value.as_str())
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }

    /// Insert or replace. Replacing keeps the entry's position, as in bash.
    pub fn insert(&mut self, key: String, value: String) {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.value = value;
            return;
        }
        if self.entries.len() as u64 >= self.buckets.saturating_mul(2) {
            self.grow();
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        let hash = bash_hash(&key);
        self.entries.insert(key, AssocEntry { value, hash, seq });
    }

    pub fn remove(&mut self, key: &str) -> Option<String> {
        self.entries.remove(key).map(|e| e.value)
    }

    fn ordered(&self) -> Vec<(&String, &AssocEntry)> {
        let mask = self.buckets - 1;
        let mut items: Vec<_> = self.entries.iter().collect();
        items.sort_by_key(|(_, e)| (u64::from(e.hash) & mask, std::cmp::Reverse(e.seq)));
        items
    }

    fn grow(&mut self) {
        // Bash walks the old table in listing order and pushes each item onto
        // the head of its new bucket, so the item walked last leads it.
        let order: Vec<String> = self.ordered().into_iter().map(|(k, _)| k.clone()).collect();
        for key in order {
            if let Some(entry) = self.entries.get_mut(&key) {
                entry.seq = self.next_seq;
                self.next_seq += 1;
            }
        }
        self.buckets = self.buckets.saturating_mul(4);
    }

    /// `(key, value)` pairs in bash's listing order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.ordered()
            .into_iter()
            .map(|(k, e)| (k.as_str(), e.value.as_str()))
    }

    pub fn keys(&self) -> Vec<String> {
        self.iter().map(|(k, _)| k.to_string()).collect()
    }

    pub fn values(&self) -> Vec<String> {
        self.iter().map(|(_, v)| v.to_string()).collect()
    }
}

/// What a variable holds.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum VarValue {
    /// Declared without a value (`local x`, `declare -i n`, `export X` before
    /// any assignment), or a local unset inside its own function. It still
    /// shadows outer variables of the same name and keeps its attributes.
    #[default]
    Unset,
    Scalar(String),
    /// Formatted bytes that are not UTF-8. Keep a text view for shell
    /// operations and the exact payload for byte-oriented output.
    ByteScalar {
        text: String,
        bytes: Box<[u8]>,
    },
    Indexed(IndexedArray),
    Assoc(AssocArray),
}

/// One shell variable.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Variable {
    pub value: VarValue,
    pub attrs: VarAttrs,
}

impl Variable {
    pub fn scalar(value: impl Into<String>) -> Self {
        Self {
            value: VarValue::Scalar(value.into()),
            attrs: VarAttrs::NONE,
        }
    }

    /// A scalar with the export attribute, the shape of an inherited
    /// environment entry.
    pub fn exported(value: impl Into<String>) -> Self {
        Self {
            value: VarValue::Scalar(value.into()),
            attrs: VarAttrs::EXPORT,
        }
    }

    pub fn is_set(&self) -> bool {
        !matches!(self.value, VarValue::Unset)
    }

    /// Indexed array, set or merely declared with `-a`.
    pub fn is_indexed(&self) -> bool {
        matches!(self.value, VarValue::Indexed(_)) || self.attrs.contains(VarAttrs::ARRAY)
    }

    /// Associative array, set or merely declared with `-A`.
    pub fn is_assoc(&self) -> bool {
        matches!(self.value, VarValue::Assoc(_)) || self.attrs.contains(VarAttrs::ASSOC)
    }

    pub fn is_array(&self) -> bool {
        self.is_indexed() || self.is_assoc()
    }

    /// `$name` of this variable: the scalar, or element 0 of an array (bash
    /// treats `$arr` as `${arr[0]}` and `$assoc` as `${assoc[0]}`).
    pub fn scalar_value(&self) -> Option<&str> {
        match &self.value {
            VarValue::Scalar(s) | VarValue::ByteScalar { text: s, .. } => Some(s),
            VarValue::Indexed(a) => a.get(0),
            VarValue::Assoc(m) => m.get("0"),
            VarValue::Unset => None,
        }
    }

    /// Bash's attribute letters for this variable, including `a`/`A` for a
    /// value that is an array even without the declared attribute.
    pub fn attr_letters(&self) -> String {
        let mut attrs = self.attrs;
        match self.value {
            VarValue::Indexed(_) => attrs.insert(VarAttrs::ARRAY),
            VarValue::Assoc(_) => attrs.insert(VarAttrs::ASSOC),
            _ => {}
        }
        attrs.letters()
    }
}

/// Storage for a call-stack array while it is out of scope. A top-level
/// call normally adds and removes three single-element arrays. Keep their
/// small allocations, but never retain attributes or large user values.
#[derive(Debug, Default)]
pub(crate) struct CallArray {
    spare: Option<(String, IndexedArray)>,
}

impl CallArray {
    pub(crate) fn sync<T>(
        &mut self,
        globals: &mut HashMap<String, Variable>,
        name: &str,
        frames: &[T],
        write: impl Fn(&mut String, &T),
    ) {
        if frames.is_empty() {
            if let Some((
                key,
                Variable {
                    value: VarValue::Indexed(array),
                    ..
                },
            )) = globals.remove_entry(name)
            {
                if array.len() == 1 && array.values().all(|s| s.capacity() <= 4096) {
                    self.spare = Some((key, array));
                }
            }
            return;
        }

        // A script may have recreated the name, exported it, or made the
        // array sparse. Always rebuild the exact public contents.
        let var = if let Some((key, array)) = self.spare.take() {
            debug_assert_eq!(key, name);
            globals.entry(key).or_insert(Variable {
                value: VarValue::Indexed(array),
                attrs: VarAttrs::NONE,
            })
        } else if let Some(var) = globals.get_mut(name) {
            var
        } else {
            globals.entry(name.to_owned()).or_default()
        };
        if var.attrs.contains(VarAttrs::EXPORT) {
            var.attrs.remove(VarAttrs::EXPORT);
            remove_env_checked(name);
        }
        if !matches!(var.value, VarValue::Indexed(_)) {
            var.value = VarValue::Indexed(IndexedArray::new());
        }
        let VarValue::Indexed(array) = &mut var.value else {
            unreachable!()
        };
        if !array.is_dense() {
            *array = IndexedArray::new();
        }
        while array.len() > frames.len() {
            array.remove(array.len() as i64 - 1);
        }
        for i in array.len()..frames.len() {
            array.set(i as i64, String::new());
        }
        for (text, frame) in array.values_mut().zip(frames.iter().rev()) {
            text.clear();
            write(text, frame);
        }
    }
}

/// A prefix on the scope stack is visible to later assignments. A
/// redirect temporarily removes it from lookup, but a write during
/// expansion still updates a binding with the same name.
pub(crate) enum PendingPrefix {
    Visible(usize),
    Hidden(VarScope),
}

/// One function's (or one command's temporary) variables.
#[derive(Debug, Clone, Default)]
pub struct VarScope {
    pub vars: HashMap<String, Variable>,
    /// The scope holds a command's prefix assignments (`IFS=, read ...`, or
    /// `V=x f` for a function call) rather than a function's locals. Such a
    /// scope is searched like any other, but `local` declares into the
    /// nearest *function* scope beneath it.
    pub temporary: bool,
}

/// A prefixed declaration can introduce another binding of the same
/// name in one function. Only the newest belongs in ordinary lookup.
pub(crate) struct ShadowedLocal {
    scope: usize,
    name: String,
    var: Variable,
}

/// Where a variable lives in the scope chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    Global,
    /// Index into [`ShellState::local_vars_stack`].
    Local(usize),
}

/// The variable (and possibly array element) a name refers to once namerefs
/// are followed. `declare -n e='arr[1]'` makes `e` refer to one element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarRef {
    pub name: String,
    pub subscript: Option<String>,
}

type AssignmentResult<T> = Result<T, (String, AbortKind)>;

enum ElementAssignment<'a> {
    Ordinary { append: bool },
    Syntax { subscript: &'a str, append: bool },
}

enum CompoundInput<'a> {
    Words(&'a [Word]),
    Expanded(Vec<CompoundElement>),
}

/// Split `name[subscript]` into its parts; `None` for anything else.
pub fn split_subscripted(text: &str) -> Option<(&str, &str)> {
    let open = text.find('[')?;
    let inner = text.strip_suffix(']')?.get(open + 1..)?;
    let name = &text[..open];
    crate::environment::is_valid_identifier(name).then_some((name, inner))
}

/// One element of a compound assignment (`arr=(a [5]=b [k]+=c)`) after word
/// expansion. `key` is the expanded subscript text, still to be evaluated
/// arithmetically for an indexed array.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompoundElement {
    pub key: Option<String>,
    pub value: String,
    /// `[k]+=v`: append to the element instead of replacing it.
    pub append: bool,
}

/// Which kind of array a compound assignment builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArrayKind {
    Indexed,
    Assoc,
}

/// The dynamic special variables' state.
#[derive(Debug)]
pub struct DynamicVars {
    /// `RANDOM`'s generator state (bash's `rseed`) and the value it last
    /// returned; bash never hands out the same value twice in a row.
    random_seed: std::cell::Cell<u32>,
    random_last: std::cell::Cell<u32>,
    /// The process that seeded the generator. A subshell (a fork) reseeds on
    /// first use, as bash does, so two command substitutions do not produce
    /// the same "random" numbers.
    random_pid: std::cell::Cell<u32>,
    /// `SECONDS`: the wall-clock second it was last set, and the value set.
    seconds_base: i64,
    seconds_assigned: i64,
    /// Names whose special meaning `unset` removed (bash: "If RANDOM is
    /// unset, it loses its special properties, even if it is subsequently
    /// reset").
    disabled: Vec<&'static str>,
}

/// Variables whose value is computed on every reference.
pub(crate) const DYNAMIC_NAMES: [&str; 6] = [
    "RANDOM",
    "SRANDOM",
    "SECONDS",
    "EPOCHSECONDS",
    "EPOCHREALTIME",
    "BASHPID",
];

fn now_epoch() -> std::time::Duration {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
}

impl DynamicVars {
    pub fn new() -> Self {
        Self::for_pid(std::process::id(), now_epoch())
    }

    pub(crate) fn for_pid(pid: u32, now: std::time::Duration) -> Self {
        Self {
            random_seed: std::cell::Cell::new(Self::time_seed(pid, now)),
            random_last: std::cell::Cell::new(0),
            random_pid: std::cell::Cell::new(pid),
            seconds_base: now.as_secs() as i64,
            seconds_assigned: 0,
            disabled: Vec::new(),
        }
    }

    /// Bash seeds from the time of day and the pid.
    fn time_seed(pid: u32, now: std::time::Duration) -> u32 {
        (now.as_secs() as u32) ^ now.subsec_micros() ^ pid
    }

    /// Bash's `intrand32`: the Park–Miller "minimal standard" generator.
    fn next_seed(last: u32) -> u32 {
        let last = if last == 0 { 123_459_876 } else { last } as i64;
        let high = last / 127_773;
        let low = last - 127_773 * high;
        let t = 16_807 * low - 2_836 * high;
        (if t < 0 { t + 0x7fff_ffff } else { t }) as u32
    }

    /// Bash's `get_random_number`, at its default compatibility level: the
    /// same seed yields the same sequence bash would produce.
    fn random(&self) -> u32 {
        let pid = std::process::id();
        if pid != self.random_pid.get() {
            self.random_seed.set(Self::time_seed(pid, now_epoch()));
            self.random_last.set(0);
            self.random_pid.set(pid);
        }
        loop {
            let seed = Self::next_seed(self.random_seed.get());
            self.random_seed.set(seed);
            let value = ((seed >> 16) ^ (seed & 0xffff)) & 0x7fff;
            if value != self.random_last.get() {
                self.random_last.set(value);
                return value;
            }
        }
    }

    fn seed_random(&self, seed: u32) {
        self.random_seed.set(seed);
        self.random_last.set(0);
        self.random_pid.set(std::process::id());
    }

    fn is_active(&self, name: &str) -> bool {
        DYNAMIC_NAMES.contains(&name) && !self.disabled.contains(&name)
    }
}

impl Default for DynamicVars {
    fn default() -> Self {
        Self::new()
    }
}

/// 32 bits from the operating system's random source, for `SRANDOM`.
fn os_random_u32() -> u32 {
    let mut buf = [0u8; 4];
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // SAFETY: getrandom writes at most `buf.len()` bytes into `buf`.
        let n = unsafe { nix::libc::getrandom(buf.as_mut_ptr().cast(), buf.len(), 0) };
        if n == buf.len() as isize {
            return u32::from_ne_bytes(buf);
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        use std::io::Read;
        if std::fs::File::open("/dev/urandom")
            .and_then(|mut file| file.read_exact(&mut buf))
            .is_ok()
        {
            return u32::from_ne_bytes(buf);
        }
    }
    // If the OS random source is unavailable, preserve the existing fallback
    // rather than failing a shell expansion.
    let now = now_epoch();
    now.subsec_nanos() ^ (now.as_secs() as u32) ^ std::process::id()
}

/// The kernel's host name (`gethostname`), which bash's `HOSTNAME` reports.
pub(crate) fn system_hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most `buf.len()` bytes into `buf`.
    let rc = unsafe { nix::libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return None;
    }
    let len = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    std::str::from_utf8(&buf[..len]).ok().map(str::to_string)
}

/// Do two paths name the same directory (same device and inode)?
fn same_directory(a: &str, b: &std::path::Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.is_dir() && a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// Lowercase, uppercase or capitalize a value per its case attribute.
fn apply_case(attrs: VarAttrs, value: &str) -> String {
    if attrs.contains(VarAttrs::UPPER) {
        value.to_uppercase()
    } else if attrs.contains(VarAttrs::LOWER) {
        value.to_lowercase()
    } else if attrs.contains(VarAttrs::CAPITALIZE) {
        let mut chars = value.chars();
        match chars.next() {
            Some(first) => first
                .to_uppercase()
                .chain(chars.as_str().to_lowercase().chars())
                .collect(),
            None => String::new(),
        }
    } else {
        value.to_string()
    }
}

impl ShellState {
    // ------------------------------------------------------------------
    // Scope chain
    // ------------------------------------------------------------------

    /// The innermost scope that holds `name` (set or merely declared).
    pub fn slot_of(&self, name: &str) -> Option<Slot> {
        for (i, scope) in self.local_vars_stack.iter().enumerate().rev() {
            if scope.vars.contains_key(name) {
                return Some(Slot::Local(i));
            }
        }
        self.globals.contains_key(name).then_some(Slot::Global)
    }

    pub fn var_at(&self, slot: Slot, name: &str) -> Option<&Variable> {
        match slot {
            Slot::Global => self.globals.get(name),
            Slot::Local(i) => self.local_vars_stack.get(i)?.vars.get(name),
        }
    }

    pub fn var_at_mut(&mut self, slot: Slot, name: &str) -> Option<&mut Variable> {
        match slot {
            Slot::Global => self.globals.get_mut(name),
            Slot::Local(i) => self.local_vars_stack.get_mut(i)?.vars.get_mut(name),
        }
    }

    fn table_mut(&mut self, slot: Slot) -> &mut HashMap<String, Variable> {
        match slot {
            Slot::Local(i) if i < self.local_vars_stack.len() => &mut self.local_vars_stack[i].vars,
            _ => &mut self.globals,
        }
    }

    /// Index of the innermost function scope, skipping temporary scopes.
    pub fn function_scope(&self) -> Option<usize> {
        self.local_vars_stack
            .iter()
            .rposition(|scope| !scope.temporary)
    }

    /// True while a shell function is running (where `local` is allowed).
    pub fn in_function(&self) -> bool {
        self.function_scope().is_some()
    }

    /// The variable `name` refers to from here, without following namerefs.
    pub fn find_variable(&self, name: &str) -> Option<&Variable> {
        self.local_vars_stack
            .iter()
            .rev()
            .find_map(|scope| scope.vars.get(name))
            .or_else(|| self.globals.get(name))
    }

    /// Follow `name` through namerefs to the variable (or element) it names.
    ///
    /// A nameref that is unset or empty refers to itself, which is how
    /// `declare -n r; r=x` stores `x` as the reference. A chain longer than
    /// bash's limit is reported as circular.
    pub fn resolve_nameref(&self, name: &str) -> Result<VarRef, String> {
        Self::follow_nameref(name, |key| self.find_variable(key))
    }

    /// `declare -g` ignores local shadows throughout a reference chain.
    pub(crate) fn resolve_global_nameref(&self, name: &str) -> Result<VarRef, String> {
        Self::follow_nameref(name, |key| self.globals.get(key))
    }

    fn follow_nameref<'a>(
        name: &str,
        lookup: impl Fn(&str) -> Option<&'a Variable>,
    ) -> Result<VarRef, String> {
        let mut current = name.to_string();
        for _ in 0..=MAX_NAMEREF_DEPTH {
            let target = match lookup(&current) {
                Some(var) if var.attrs.contains(VarAttrs::NAMEREF) => match &var.value {
                    VarValue::Scalar(target) | VarValue::ByteScalar { text: target, .. }
                        if !target.is_empty() =>
                    {
                        Some(target.clone())
                    }
                    _ => None,
                },
                _ => None,
            };
            let Some(target) = target else {
                return Ok(VarRef {
                    name: current,
                    subscript: None,
                });
            };
            if let Some((base, subscript)) = split_subscripted(&target) {
                return Ok(VarRef {
                    name: base.to_string(),
                    subscript: Some(subscript.to_string()),
                });
            }
            if target == name {
                break;
            }
            current = target;
        }
        Err(format!("{name}: circular name reference"))
    }

    /// The variable `name` refers to after following namerefs. A reference
    /// to one array element yields the array.
    pub fn resolved_variable(&self, name: &str) -> Option<&Variable> {
        let var = self.find_variable(name)?;
        if !var.attrs.contains(VarAttrs::NAMEREF) {
            return Some(var);
        }
        let target = self.resolve_nameref(name).ok()?;
        self.find_variable(&target.name)
    }

    /// Attach the original bytes only to the scalar that actually received
    /// this printf assignment. Storing them on the binding keeps ordinary
    /// reassignment, unset and shadowing independent of the text view.
    pub(crate) fn preserve_printf_bytes(&mut self, name: &str, text: &str, bytes: &[u8]) {
        if bytes == text.as_bytes() || bytes.contains(&0) || std::str::from_utf8(bytes).is_ok() {
            return;
        }
        let Ok(target) = self.resolve_nameref(name) else {
            return;
        };
        let name = &target.name;
        if target.subscript.is_some()
            || self.is_dynamic_var(name)
            || self.call_stack.dynamic_var(name).is_some()
        {
            return;
        }
        let Some(slot) = self.slot_of(name) else {
            return;
        };
        let Some(var) = self.var_at_mut(slot, name) else {
            return;
        };
        let VarValue::Scalar(stored) = &mut var.value else {
            return;
        };
        if stored != text
            || var.attrs.intersects(
                VarAttrs::CASE
                    .union(VarAttrs::INTEGER)
                    .union(VarAttrs::NAMEREF)
                    .union(VarAttrs::READONLY),
            )
        {
            return;
        }
        var.value = VarValue::ByteScalar {
            text: std::mem::take(stored),
            bytes: bytes.into(),
        };
        self.builtin_state.has_byte_scalars = true;
        self.sync_env(name);
    }

    pub(crate) fn raw_scalar_bytes(&self, name: &str) -> Option<&[u8]> {
        let var = self.find_variable(name)?;
        let var = if var.attrs.contains(VarAttrs::NAMEREF) {
            let target = self.resolve_nameref(name).ok()?;
            if target.subscript.is_some() {
                return None;
            }
            self.find_variable(&target.name)?
        } else {
            var
        };
        match &var.value {
            VarValue::ByteScalar { bytes, .. } => Some(bytes),
            _ => None,
        }
    }

    // ------------------------------------------------------------------
    // Reading
    // ------------------------------------------------------------------

    /// The stored value of `$name`: a scalar, or element 0 of an array.
    /// Follows namerefs. Dynamic specials such as `RANDOM` are not stored;
    /// [`Self::var_value`] computes them.
    pub fn get_var(&self, name: &str) -> Option<&str> {
        if name == "?" {
            return None; // handled by expand
        }
        // `LINENO`, `BASH_COMMAND` and `$_` change with every command; they
        // are read from the call stack rather than stored (and exported) as
        // ordinary variables.
        if let Some(value) = self.call_stack.dynamic_var(name) {
            return Some(value);
        }
        // Most variables are not namerefs: answer without a second lookup.
        let var = self.find_variable(name)?;
        if !var.attrs.contains(VarAttrs::NAMEREF) {
            return var.scalar_value();
        }
        let target = self.resolve_nameref(name).ok()?;
        let var = self.find_variable(&target.name)?;
        match target.subscript {
            None => var.scalar_value(),
            Some(subscript) => match &var.value {
                VarValue::Indexed(a) => {
                    let index = self.literal_index(&subscript)?;
                    a.get(a.resolve(index)?)
                }
                VarValue::Assoc(m) => m.get(&subscript),
                VarValue::Scalar(s) | VarValue::ByteScalar { text: s, .. } => {
                    (self.literal_index(&subscript)? == 0).then_some(s.as_str())
                }
                VarValue::Unset => None,
            },
        }
    }

    /// The value `$name` expands to: [`Self::get_var`], or the computed value
    /// of a dynamic special (`RANDOM`, `SRANDOM`, `SECONDS`, `EPOCHSECONDS`,
    /// `EPOCHREALTIME`, `BASHPID`) unless a local shadows it or `unset`
    /// removed its special meaning.
    pub fn var_value(&self, name: &str) -> Option<Cow<'_, str>> {
        if let Some(value) = self.dynamic_value(name) {
            return Some(Cow::Owned(value));
        }
        self.get_var(name).map(Cow::Borrowed)
    }

    /// Is `name` currently computed rather than stored?
    pub fn is_dynamic_var(&self, name: &str) -> bool {
        self.dynamic.is_active(name) && !matches!(self.slot_of(name), Some(Slot::Local(_)))
    }

    fn dynamic_value(&self, name: &str) -> Option<String> {
        if !self.is_dynamic_var(name) {
            return None;
        }
        Some(match name {
            "RANDOM" => self.dynamic.random().to_string(),
            "SRANDOM" => os_random_u32().to_string(),
            "SECONDS" => {
                let elapsed = now_epoch().as_secs() as i64 - self.dynamic.seconds_base;
                self.dynamic
                    .seconds_assigned
                    .wrapping_add(elapsed)
                    .to_string()
            }
            "EPOCHSECONDS" => now_epoch().as_secs().to_string(),
            "EPOCHREALTIME" => {
                let now = now_epoch();
                format!("{}.{:06}", now.as_secs(), now.subsec_micros())
            }
            "BASHPID" => std::process::id().to_string(),
            _ => return None,
        })
    }

    /// An integer subscript written literally (`3`, `-1`), or a variable
    /// holding one. Callers with a general arithmetic subscript evaluate it
    /// themselves; this is the read-only fallback `&self` lookups can afford.
    fn literal_index(&self, subscript: &str) -> Option<i64> {
        let text = subscript.trim();
        if crate::environment::is_valid_identifier(text) {
            return self.get_var(text).and_then(constant_index);
        }
        constant_index(text)
    }

    /// Element `index` of indexed array `name` (negative counts from the end),
    /// or key `index` of an associative array. A scalar is a one-element
    /// array. `index` is an already evaluated integer for indexed arrays.
    pub fn get_array_element(&self, name: &str, index: &str) -> Option<String> {
        let target = self.resolve_nameref(name).ok()?;
        let var = self.find_variable(&target.name)?;
        match &var.value {
            VarValue::Assoc(m) => m.get(index).map(str::to_string),
            VarValue::Indexed(a) => {
                let i = self.literal_index(index)?;
                a.get(a.resolve(i)?).map(str::to_string)
            }
            VarValue::Scalar(s) | VarValue::ByteScalar { text: s, .. } => {
                (self.literal_index(index)? == 0).then(|| s.clone())
            }
            VarValue::Unset => None,
        }
    }

    /// Element `index` of an indexed array, negative counting from the end.
    pub fn indexed_element(&self, name: &str, index: i64) -> Option<&str> {
        let target = self.resolve_nameref(name).ok()?;
        match &self.find_variable(&target.name)?.value {
            VarValue::Indexed(a) => a.get(a.resolve(index)?),
            VarValue::Scalar(s) | VarValue::ByteScalar { text: s, .. }
                if index == 0 || index == -1 =>
            {
                Some(s)
            }
            VarValue::Assoc(m) => m.get(&index.to_string()),
            _ => None,
        }
    }

    /// The values of array `name` in index order (bash's order for an
    /// associative array). Empty for scalars and unset names.
    pub fn array_values(&self, name: &str) -> Vec<String> {
        match self.resolved_variable(name).map(|v| &v.value) {
            Some(VarValue::Indexed(a)) => a.string_values().map(str::to_owned).collect(),
            Some(VarValue::Assoc(m)) => m.values(),
            _ => Vec::new(),
        }
    }

    /// The subscripts of array `name`: set indices, or associative keys.
    pub fn array_keys(&self, name: &str) -> Vec<String> {
        match self.resolved_variable(name).map(|v| &v.value) {
            Some(VarValue::Indexed(a)) => a.indices().map(|i| i.to_string()).collect(),
            Some(VarValue::Assoc(m)) => m.keys(),
            _ => Vec::new(),
        }
    }

    /// The number of set elements of array `name`.
    pub fn array_length(&self, name: &str) -> usize {
        match self.resolved_variable(name).map(|v| &v.value) {
            Some(VarValue::Indexed(a)) => a.len(),
            Some(VarValue::Assoc(m)) => m.len(),
            _ => 0,
        }
    }

    /// Is `name` an indexed or associative array (possibly declared only)?
    pub fn is_array(&self, name: &str) -> bool {
        self.resolved_variable(name).is_some_and(Variable::is_array)
    }

    pub fn is_assoc(&self, name: &str) -> bool {
        self.resolved_variable(name).is_some_and(Variable::is_assoc)
    }

    /// Bash's `-v name` test: is the variable (or `name[subscript]`) set?
    pub fn is_var_set(&self, name: &str) -> bool {
        if let Some((base, subscript)) = split_subscripted(name) {
            return match subscript {
                "@" | "*" => self.array_length(base) > 0,
                _ => self.get_array_element(base, subscript).is_some(),
            };
        }
        if self.is_dynamic_var(name) {
            return true;
        }
        match self.resolved_variable(name) {
            // An array counts as set when element 0 is.
            Some(var) => var.scalar_value().is_some(),
            None => false,
        }
    }

    /// Names of every visible variable that is set or declared, sorted.
    pub fn var_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.globals.keys().cloned().collect();
        for scope in &self.local_vars_stack {
            names.extend(scope.vars.keys().cloned());
        }
        names.sort();
        names.dedup();
        names
    }

    /// Every visible variable with the scope it is visible from, sorted by
    /// name. Unset declarations are included; callers filter as they need.
    pub fn visible_variables(&self) -> Vec<(&str, Slot, &Variable)> {
        self.var_names_ref()
            .into_iter()
            .filter_map(|name| {
                let slot = self.slot_of(name)?;
                Some((name, slot, self.var_at(slot, name)?))
            })
            .collect()
    }

    fn var_names_ref(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.globals.keys().map(String::as_str).collect();
        for scope in &self.local_vars_stack {
            names.extend(scope.vars.keys().map(String::as_str));
        }
        names.sort_unstable();
        names.dedup();
        names
    }

    // ------------------------------------------------------------------
    // The environment
    // ------------------------------------------------------------------

    /// The value `name` has in the environment of executed commands: the
    /// innermost variable of that name that is set and exported. As in bash,
    /// a declared-but-unset or unexported variable does not hide an exported
    /// one further out, and arrays are never exported.
    fn exported_binding(&self, name: &str) -> Option<&VarValue> {
        let candidates = self
            .local_vars_stack
            .iter()
            .rev()
            .filter_map(|scope| scope.vars.get(name))
            .chain(self.globals.get(name));
        for var in candidates {
            if var.attrs.contains(VarAttrs::EXPORT) && var.is_set() {
                return Some(&var.value);
            }
        }
        None
    }

    pub fn exported_value(&self, name: &str) -> Option<&str> {
        match self.exported_binding(name)? {
            VarValue::Scalar(s) | VarValue::ByteScalar { text: s, .. } => Some(s),
            _ => None,
        }
    }

    /// Every exported `(name, value)`, sorted by name.
    pub fn exported_vars(&self) -> Vec<(String, String)> {
        self.var_names_ref()
            .into_iter()
            .filter_map(|name| Some((name.to_string(), self.exported_value(name)?.to_string())))
            .collect()
    }

    fn sync_exported_scalar(name: &str, value: impl AsRef<OsStr>) {
        let value = value.as_ref();
        if std::env::var_os(name).as_deref() != Some(value) {
            ENV_NAMES.record(name);
            set_env_checked(name, value);
        }
    }

    /// Bring the process environment entry for `name` in line with the
    /// shell's exported view of it. External commands inherit the process
    /// environment through `execvp`, so it has to be exact.
    pub(crate) fn sync_env(&self, name: &str) {
        match self.exported_binding(name) {
            Some(VarValue::Scalar(value)) => Self::sync_exported_scalar(name, value),
            Some(VarValue::ByteScalar { bytes, .. }) => {
                Self::sync_exported_scalar(name, OsStr::from_bytes(bytes))
            }
            _ => {
                // Every assignment to an unexported variable lands here, and
                // getenv locks and scans the whole environment: skip it for
                // names the environment has never held.
                if may_be_in_env(name) && std::env::var_os(name).is_some() {
                    remove_env_checked(name);
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Assignment
    // ------------------------------------------------------------------

    /// Report a refused assignment the way bash does — immediately, on
    /// stderr — and remember it for [`Self::take_assignment_failure`].
    pub(crate) fn report_assignment_error(&mut self, message: &str) {
        crate::io_guard::diagnostic(format_args!("jsh: {message}"));
        self.assignment_failed = true;
        self.assignment_failure_fatal = false;
    }

    /// Was an assignment refused since the flag was last taken? Callers clear
    /// it before an operation and check it after: an assignment statement
    /// turns it into a fatal error for the command line, a builtin into
    /// status 1.
    pub fn take_assignment_failure(&mut self) -> bool {
        std::mem::take(&mut self.assignment_failed)
    }

    fn report_assignment_result<T>(&mut self, result: AssignmentResult<T>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err((message, kind)) => {
                self.report_assignment_error(&message);
                self.assignment_failure_fatal = matches!(
                    kind,
                    AbortKind::AssignmentArithmetic | AbortKind::Fatal | AbortKind::Unbound
                );
                None
            }
        }
    }

    fn allexport(&self) -> bool {
        self.shell_opts
            .tracked_opts
            .get("allexport")
            .copied()
            .unwrap_or(false)
    }

    /// Evaluate the arithmetic in an integer value or indexed subscript.
    fn eval_integer_assignment(&mut self, expr: &str) -> AssignmentResult<i64> {
        let outer = self.take_expansion_failure();
        let evaluated = crate::expand::expand_arithmetic_text(expr, self)
            .map(|text| crate::expand::evaluate_arithmetic_text(&text, self));
        let failure = self.take_expansion_failure();
        if let Some((message, kind)) = outer {
            self.raise_expansion_error(message, kind);
        }
        match (evaluated, failure) {
            (_, Some((message, AbortKind::Unbound))) => Err((message, AbortKind::Unbound)),
            (_, Some((message, _))) | (Some(Err(message)), None) => {
                Err((message, AbortKind::AssignmentArithmetic))
            }
            (Some(Ok(value)), None) => Ok(value),
            (None, None) => unreachable!("failed arithmetic expansion records a diagnostic"),
        }
    }

    /// The value actually stored when `value` is assigned to a variable with
    /// `attrs`: arithmetic for `-i`, case conversion for `-l`/`-u`/`-c`.
    /// `old` is the current value for `+=`. `None` if evaluation failed.
    fn transform_value(
        &mut self,
        attrs: VarAttrs,
        value: &str,
        old: Option<&str>,
    ) -> Option<String> {
        let result = self.transform_assignment_value(attrs, value, old);
        self.report_assignment_result(result)
    }

    fn transform_assignment_value(
        &mut self,
        attrs: VarAttrs,
        value: &str,
        old: Option<&str>,
    ) -> AssignmentResult<String> {
        if attrs.contains(VarAttrs::INTEGER) {
            let mut n = self.eval_integer_assignment(value)?;
            if let Some(old) = old {
                let base = self.eval_integer_assignment(if old.is_empty() { "0" } else { old })?;
                n = base.wrapping_add(n);
            }
            return Ok(n.to_string());
        }
        let joined = match old {
            Some(old) => format!("{old}{value}"),
            None => value.to_string(),
        };
        Ok(if attrs.intersects(VarAttrs::CASE) {
            apply_case(attrs, &joined)
        } else {
            joined
        })
    }

    /// Resolve an assignment target, reporting a circular nameref.
    fn assignment_target(&mut self, name: &str) -> Option<VarRef> {
        match self.resolve_nameref(name) {
            Ok(target) => Some(target),
            Err(message) => {
                self.report_assignment_error(&message);
                None
            }
        }
    }

    /// Refuse to modify a readonly variable, reporting it as bash does.
    fn check_writable(&mut self, slot: Option<Slot>, name: &str) -> bool {
        let result = self.ensure_writable(slot, name);
        self.report_assignment_result(result).is_some()
    }

    fn ensure_writable(&self, slot: Option<Slot>, name: &str) -> AssignmentResult<()> {
        let readonly = slot
            .and_then(|slot| self.var_at(slot, name))
            .is_some_and(|v| v.attrs.contains(VarAttrs::READONLY));
        if readonly {
            return Err((format!("{name}: readonly variable"), AbortKind::Line));
        }
        Ok(())
    }

    /// Reuse the storage of an existing plain scalar. Resolve the scope on
    /// every write since even the right operand can change the destination.
    /// Leave attributes, arrays and special hooks to normal assignment.
    fn update_plain_scalar(&mut self, name: &str, write: impl FnOnce(&mut String)) -> bool {
        if self.allexport() || matches!(name, "OPTIND" | "PATH") || self.dynamic.is_active(name) {
            return false;
        }
        let variable = self
            .local_vars_stack
            .iter_mut()
            .rev()
            .find_map(|scope| scope.vars.get_mut(name))
            .or_else(|| self.globals.get_mut(name));
        let Some(Variable {
            attrs: VarAttrs::NONE,
            value: VarValue::Scalar(stored),
        }) = variable
        else {
            return false;
        };
        write(stored);
        // The variable is still unexported. Only revisit the scope chain
        // if the process may have a value for this name.
        if may_be_in_env(name) {
            self.sync_env(name);
        }
        true
    }

    pub(crate) fn try_store_arithmetic_scalar(&mut self, name: &str, value: i64) -> bool {
        use std::fmt::Write;
        self.update_plain_scalar(name, |stored| {
            stored.clear();
            write!(stored, "{value}").expect("writing to a String cannot fail");
        })
    }

    /// Assign `$name` (an ordinary `name=value`): the innermost scope that
    /// holds `name`, else a new global. An array gets element 0.
    pub fn set_var(&mut self, name: &str, value: &str) {
        self.assign_scalar(name, value, false);
    }

    /// `name+=value` for a scalar: string append, or integer addition for a
    /// `-i` variable. An array appends to element 0.
    pub fn append_var(&mut self, name: &str, value: &str) {
        self.assign_scalar(name, value, true);
    }

    /// Assign or append to `$name`; false when the assignment was refused
    /// (and reported).
    pub fn assign_scalar(&mut self, name: &str, value: &str, append: bool) -> bool {
        let result = self.try_assign_scalar(name, value, append);
        self.report_assignment_result(result).is_some()
    }

    /// Assign or append without reporting failures before the caller handles them.
    pub(crate) fn try_assign_scalar(
        &mut self,
        name: &str,
        value: &str,
        append: bool,
    ) -> AssignmentResult<()> {
        if self.update_plain_scalar(name, |stored| {
            if !append {
                // Don't pin a large former value when a script clears it.
                if stored.capacity() > 4096 && value.len() < stored.capacity() / 4 {
                    *stored = value.to_owned();
                    return;
                }
                stored.clear();
            }
            stored.push_str(value);
        }) {
            return Ok(());
        }
        let target = self
            .resolve_nameref(name)
            .map_err(|message| (message, AbortKind::Line))?;
        if let Some(subscript) = target.subscript {
            return self.assign_element_with(
                &target.name,
                &subscript,
                value,
                ElementAssignment::Ordinary { append },
                |_| (),
            );
        }
        let name = target.name;
        match self.slot_of(&name) {
            Some(slot) => self.try_assign_scalar_at(slot, &name, value, append),
            None => {
                let stored =
                    self.transform_assignment_value(VarAttrs::NONE, value, append.then_some(""))?;
                // Evaluating the value cannot have declared `name` in an inner
                // scope, but it may have created it as a global.
                let slot = self.slot_of(&name).unwrap_or(Slot::Global);
                self.store_scalar_at(slot, &name, stored);
                Ok(())
            }
        }
    }

    /// Assign or append to the variable `name` in exactly `slot` (the
    /// declaration builtins pick the scope themselves), applying its
    /// attributes. False when refused (and reported).
    pub fn assign_scalar_at(&mut self, slot: Slot, name: &str, value: &str, append: bool) -> bool {
        let result = self.try_assign_scalar_at(slot, name, value, append);
        self.report_assignment_result(result).is_some()
    }

    pub(crate) fn try_assign_scalar_at(
        &mut self,
        slot: Slot,
        name: &str,
        value: &str,
        append: bool,
    ) -> AssignmentResult<()> {
        self.ensure_writable(Some(slot), name)?;
        let var = self.var_at(slot, name);
        let attrs = var.map_or(VarAttrs::NONE, |v| v.attrs);
        let old = append.then(|| {
            var.and_then(Variable::scalar_value)
                .unwrap_or_default()
                .to_owned()
        });
        let stored = self.transform_assignment_value(attrs, value, old.as_deref())?;
        self.store_scalar_at(slot, name, stored);
        Ok(())
    }

    /// Store an already transformed value into `name` at `slot` (no attribute
    /// processing), creating the variable there if needed.
    fn store_scalar_at(&mut self, slot: Slot, name: &str, value: String) {
        self.apply_scalar_hooks(name, slot, &value);
        let allexport = self.allexport();
        let var = self.table_mut(slot).entry(name.to_string()).or_default();
        match &mut var.value {
            VarValue::Indexed(a) => a.set(0, value),
            VarValue::Assoc(m) => m.insert("0".to_string(), value),
            other => {
                if var.attrs.contains(VarAttrs::ARRAY) {
                    let mut a = IndexedArray::new();
                    a.set(0, value);
                    *other = VarValue::Indexed(a);
                } else if var.attrs.contains(VarAttrs::ASSOC) {
                    let mut m = AssocArray::new();
                    m.insert("0".to_string(), value);
                    *other = VarValue::Assoc(m);
                } else {
                    *other = VarValue::Scalar(value);
                }
            }
        }
        if allexport {
            var.attrs.insert(VarAttrs::EXPORT);
        }
        self.after_assign(name);
    }

    /// These special variables only need the incoming text. Handle them
    /// before moving the owned string into its slot.
    fn apply_scalar_hooks(&mut self, name: &str, slot: Slot, value: &str) {
        if name == "OPTIND" {
            self.builtin_state.optind_assigned(value);
        }
        if slot == Slot::Global && self.dynamic.is_active(name) {
            match name {
                "RANDOM" => {
                    if let Ok(seed) = value.trim().parse::<i64>() {
                        self.dynamic.seed_random(seed as u32);
                    }
                }
                "SECONDS" => {
                    self.dynamic.seconds_assigned = value.trim().parse().unwrap_or(0);
                    self.dynamic.seconds_base = now_epoch().as_secs() as i64;
                }
                _ => {}
            }
        }
    }

    /// Side effects that must see the updated variable.
    fn after_assign(&mut self, name: &str) {
        if name == "PATH" {
            self.invalidate_path_cache();
        }
        self.sync_env(name);
    }

    /// `export name=value`: assign, then give the variable the export
    /// attribute (in whichever scope the assignment landed).
    pub fn export_var(&mut self, name: &str, value: &str) {
        if self.assign_scalar(name, value, false) {
            self.set_attrs(name, VarAttrs::EXPORT, VarAttrs::NONE);
        }
    }

    /// Turn attributes on and off for the variable `name` resolves to,
    /// creating an unset global declaration when none exists (`export X`).
    pub fn set_attrs(&mut self, name: &str, on: VarAttrs, off: VarAttrs) {
        let target = self
            .resolve_nameref(name)
            .map(|t| t.name)
            .unwrap_or_else(|_| name.to_string());
        let slot = self.slot_of(&target).unwrap_or(Slot::Global);
        let var = self.table_mut(slot).entry(target.clone()).or_default();
        var.attrs.insert(on);
        var.attrs.remove(off);
        self.sync_env(&target);
    }

    /// Unset `name` as the `unset` builtin does, following namerefs:
    /// a local of the running function stays declared (and keeps shadowing
    /// outer variables) but loses its value and attributes. With
    /// `localvar_unset` this applies to callers' locals as well.
    pub fn unset_variable(&mut self, name: &str) -> Result<(), String> {
        let target = self.resolve_nameref(name)?;
        if let Some(subscript) = target.subscript {
            return self.unset_element(&target.name, &subscript);
        }
        self.unset_exact(&target.name)
    }

    /// `unset -n name`: unset the variable itself even when it is a nameref.
    pub fn unset_exact(&mut self, name: &str) -> Result<(), String> {
        let Some(slot) = self.slot_of(name) else {
            self.disable_dynamic(name);
            return Ok(());
        };
        if self
            .var_at(slot, name)
            .is_some_and(|v| v.attrs.contains(VarAttrs::READONLY))
        {
            return Err(format!("{name}: cannot unset: readonly variable"));
        }
        // A temporary environment (`x=value f`) is not a local declaration.
        let keep_shadow = matches!(slot, Slot::Local(i)
            if !self.local_vars_stack[i].temporary
                && !self.var_at(slot, name).is_some_and(|v| v.attrs.contains(VarAttrs::TEMP_TARGET))
                && (Some(i) == self.function_scope()
                    || self.shell_opts.shopt_opts.get("localvar_unset") == Some(&true)));
        // A callee can uncover the previous binding. An unset that
        // retains the local instead replaces that binding with a tombstone.
        let previous = self
            .shadowed_locals
            .iter()
            .rposition(|old| slot == Slot::Local(old.scope) && old.name == name)
            .map(|index| self.shadowed_locals.remove(index));
        if keep_shadow {
            if let Some(var) = self.var_at_mut(slot, name) {
                let exported_prefix = var.attrs.contains(VarAttrs::EXPORT)
                    && var
                        .attrs
                        .intersects(VarAttrs::FROM_PREFIX.union(VarAttrs::PROPAGATE));
                *var = Variable::default();
                if exported_prefix {
                    var.attrs.insert(VarAttrs::EXPORT);
                }
            }
        } else if let Some(old) = previous {
            self.table_mut(slot).insert(old.name, old.var);
        } else {
            self.table_mut(slot).remove(name);
        }
        if slot == Slot::Global {
            self.disable_dynamic(name);
        }
        if name == "PATH" {
            self.invalidate_path_cache();
        }
        self.sync_env(name);
        Ok(())
    }

    /// `unset RANDOM` (and the other computed variables) removes the special
    /// meaning for good, as in bash.
    fn disable_dynamic(&mut self, name: &str) {
        if let Some(dynamic) = DYNAMIC_NAMES.iter().find(|d| **d == name) {
            if !self.dynamic.disabled.contains(dynamic) {
                self.dynamic.disabled.push(dynamic);
            }
        }
    }

    /// Unset `name` (see [`Self::unset_variable`]); a readonly variable is
    /// silently kept. For internal callers that are not the `unset` builtin.
    pub fn unset_var(&mut self, name: &str) {
        let _ = self.unset_variable(name);
    }

    // ------------------------------------------------------------------
    // Arrays
    // ------------------------------------------------------------------

    /// Evaluate an indexed-array subscript. The subscript is an arithmetic
    /// expression (`a[i+1]`); a plain integer skips the evaluator.
    pub(crate) fn eval_index(&mut self, subscript: &str) -> Option<i64> {
        let result = self.eval_assignment_index(subscript);
        self.report_assignment_result(result)
    }

    pub(crate) fn eval_assignment_index(&mut self, subscript: &str) -> AssignmentResult<i64> {
        if let Some(n) = constant_index(subscript) {
            return Ok(n);
        }
        self.eval_integer_assignment(subscript)
    }

    /// `name[subscript]=value` (or `+=`): an associative array takes the
    /// subscript as its key; anything else treats it as an arithmetic index,
    /// negative counting back from the end. A scalar becomes an array whose
    /// element 0 is the old value. False when refused (and reported).
    pub fn assign_element(
        &mut self,
        name: &str,
        subscript: &str,
        value: &str,
        append: bool,
    ) -> bool {
        let result = self.assign_element_with(
            name,
            subscript,
            value,
            ElementAssignment::Ordinary { append },
            |_| (),
        );
        self.report_assignment_result(result).is_some()
    }

    /// Arithmetic has already resolved the subscript. A refused write
    /// stops the expression before evaluating any subsequent operands.
    pub(crate) fn assign_arithmetic(
        &mut self,
        name: &str,
        key: Option<&str>,
        value: &str,
    ) -> AssignmentResult<()> {
        match key.or_else(|| self.is_array(name).then_some("0")) {
            Some(key) => self.assign_element_with(
                name,
                key,
                value,
                ElementAssignment::Ordinary { append: false },
                |_| (),
            ),
            None => self.assign_expansion_scalar(name, value, |_| ()),
        }
    }

    /// Assign an element from shell syntax and pass failures to the caller.
    pub(crate) fn try_assign_element(
        &mut self,
        name: &str,
        source_subscript: &str,
        subscript: &str,
        value: &str,
        append: bool,
    ) -> AssignmentResult<()> {
        self.assign_element_with(
            name,
            subscript,
            value,
            ElementAssignment::Syntax {
                subscript: source_subscript,
                append,
            },
            |_| (),
        )
    }

    /// Assign an element and return the value stored after applying attributes.
    pub(crate) fn assign_element_value(
        &mut self,
        name: &str,
        source_subscript: &str,
        subscript: &str,
        value: &str,
    ) -> AssignmentResult<String> {
        self.assign_element_with(
            name,
            subscript,
            value,
            ElementAssignment::Syntax {
                subscript: source_subscript,
                append: false,
            },
            str::to_owned,
        )
    }

    fn assign_element_with<T>(
        &mut self,
        name: &str,
        subscript: &str,
        value: &str,
        assignment: ElementAssignment<'_>,
        result: impl FnOnce(&str) -> T,
    ) -> AssignmentResult<T> {
        let target = self
            .resolve_nameref(name)
            .map_err(|msg| (msg, AbortKind::Line))?;
        let name = target.name;
        let slot = self.slot_of(&name);
        let append = match assignment {
            ElementAssignment::Ordinary { append } => {
                self.ensure_writable(slot, &name)?;
                append
            }
            ElementAssignment::Syntax { append, .. } => append,
        };
        let (attrs, assoc) = match slot.and_then(|s| self.var_at(s, &name)) {
            Some(var) => (var.attrs, var.is_assoc()),
            None => (VarAttrs::NONE, false),
        };
        if assoc {
            if let ElementAssignment::Syntax {
                subscript: source, ..
            } = assignment
            {
                if subscript.is_empty() {
                    return Err((
                        format!("{name}[{source}]: bad array subscript"),
                        AbortKind::Line,
                    ));
                }
                self.ensure_writable(slot, &name)?;
            }
            let old = append.then(|| self.assoc_get(&name, subscript).unwrap_or_default());
            let stored = self.transform_assignment_value(attrs, value, old.as_deref())?;
            let result = result(&stored);
            let slot = self.slot_of(&name).unwrap_or(Slot::Global);
            let var = self.table_mut(slot).entry(name.clone()).or_default();
            if !matches!(var.value, VarValue::Assoc(_)) {
                var.value = VarValue::Assoc(AssocArray::new());
            }
            if let VarValue::Assoc(m) = &mut var.value {
                m.insert(subscript.to_string(), stored);
            }
            if name == "OPTIND" {
                let scalar = self.get_var(&name).unwrap_or("").to_string();
                self.builtin_state.optind_assigned(&scalar);
            }
            self.sync_env(&name);
            return Ok(result);
        }
        let index = self.eval_assignment_index(subscript)?;
        let resolved = {
            let array = self.find_variable(&name).map(|v| &v.value);
            match array {
                Some(VarValue::Indexed(a)) => a.resolve(index),
                Some(VarValue::Scalar(_) | VarValue::ByteScalar { .. }) => {
                    if index >= 0 {
                        Some(index)
                    } else {
                        // A scalar is a one-element array: -1 is element 0.
                        (index == -1).then_some(0)
                    }
                }
                _ => (index >= 0).then_some(index),
            }
        };
        let Some(index) = resolved else {
            let source = match assignment {
                ElementAssignment::Ordinary { .. } => subscript,
                ElementAssignment::Syntax { subscript, .. } => subscript,
            };
            return Err((
                format!("{name}[{source}]: bad array subscript"),
                AbortKind::Line,
            ));
        };
        if matches!(assignment, ElementAssignment::Syntax { .. }) {
            // Shell syntax evaluates the subscript before rejecting readonly.
            self.ensure_writable(slot, &name)?;
        }
        let old = if append {
            Some(self.indexed_element(&name, index).unwrap_or("").to_string())
        } else {
            None
        };
        let stored = self.transform_assignment_value(attrs, value, old.as_deref())?;
        let result = result(&stored);
        let slot = self.slot_of(&name).unwrap_or(Slot::Global);
        let allexport = self.allexport();
        let var = self.table_mut(slot).entry(name.clone()).or_default();
        let mut array = match std::mem::take(&mut var.value) {
            VarValue::Indexed(a) => a,
            VarValue::Scalar(s) | VarValue::ByteScalar { text: s, .. } => {
                IndexedArray::from_values(vec![s])
            }
            _ => IndexedArray::new(),
        };
        array.set(index, stored);
        var.value = VarValue::Indexed(array);
        if allexport {
            var.attrs.insert(VarAttrs::EXPORT);
        }
        if name == "OPTIND" {
            let scalar = self.get_var(&name).unwrap_or("").to_string();
            self.builtin_state.optind_assigned(&scalar);
        }
        self.sync_env(&name);
        Ok(result)
    }

    fn assoc_get(&self, name: &str, key: &str) -> Option<String> {
        match &self.find_variable(name)?.value {
            VarValue::Assoc(m) => m.get(key).map(str::to_string),
            _ => None,
        }
    }

    /// A plain indexed variable needs no assignment-time transformations.
    /// Recheck after every callback, which can change the target's attributes.
    fn plain_record_array(&mut self, name: &str) -> Option<&mut IndexedArray> {
        if self.allexport() || name == "OPTIND" || self.dynamic.is_active(name) {
            return None;
        }
        let variable = self
            .local_vars_stack
            .iter_mut()
            .rev()
            .find_map(|scope| scope.vars.get_mut(name))
            .or_else(|| self.globals.get_mut(name));
        match variable {
            Some(Variable {
                attrs: VarAttrs::ARRAY,
                value: VarValue::Indexed(array),
            }) => Some(array),
            _ => None,
        }
    }

    /// Load records in index order without resolving the variable per line.
    /// Do not start reading if assignment needs the ordinary path.
    pub(crate) fn try_load_records(
        &mut self,
        name: &str,
        load: impl FnOnce(&mut IndexedArray),
    ) -> bool {
        let Some(array) = self.plain_record_array(name).filter(|a| a.is_empty()) else {
            return false;
        };
        load(array);
        self.sync_env(name);
        true
    }

    pub(crate) fn assign_record(&mut self, name: &str, index: u32, value: String) -> bool {
        if let Some(array) = self.plain_record_array(name) {
            array.set(i64::from(index), value);
            if may_be_in_env(name) {
                self.sync_env(name);
            }
            return true;
        }
        self.assign_element(name, &index.to_string(), &value, false)
    }

    /// Set one element of array `name`; `index` is an associative key or an
    /// arithmetic index expression (see [`Self::assign_element`]).
    pub fn set_array_element(&mut self, name: &str, index: &str, value: &str) {
        self.assign_element(name, index, value, false);
    }

    /// Replace the array `name` resolves to (a visible local, else the global)
    /// with the dense list `values`. Used for `read -a`, `mapfile`,
    /// `BASH_REMATCH`, `PIPESTATUS` and the like.
    pub fn set_array(&mut self, name: &str, values: Vec<String>) {
        let elements = values
            .into_iter()
            .map(|value| CompoundElement {
                key: None,
                value,
                append: false,
            })
            .collect();
        let target = self
            .resolve_nameref(name)
            .map(|t| t.name)
            .unwrap_or_else(|_| name.to_string());
        let slot = self.slot_of(&target);
        // An associative array is replaced by an indexed one: these callers
        // produce lists.
        if let Some(var) = slot.and_then(|s| self.var_at_mut(s, &target)) {
            if var.is_assoc() && !var.attrs.contains(VarAttrs::READONLY) {
                var.attrs.remove(VarAttrs::ASSOC);
                var.value = VarValue::Unset;
            }
        }
        let _ = self.assign_compound(&target, slot, elements, false, Some(ArrayKind::Indexed));
    }

    /// Keep the numeric statuses and the shell's PIPESTATUS array in sync.
    /// A loop usually publishes the same number of entries every time.
    /// Overwrite each string even if the command edited the public array,
    /// and rebuild if it made the array sparse or changed its type.
    pub(crate) fn set_pipeline_statuses(&mut self, codes: &[i32]) {
        use std::fmt::Write as _;
        self.pipestatus.clear();
        self.pipestatus.extend_from_slice(codes);
        if let Some(Variable {
            value: VarValue::Indexed(array),
            attrs,
        }) = self.globals.get_mut("PIPESTATUS")
        {
            if !attrs.contains(VarAttrs::EXPORT) && array.len() == codes.len() && array.is_dense() {
                for (value, code) in array.values_mut().zip(codes) {
                    value.clear();
                    let _ = write!(value, "{code}");
                }
                return;
            }
        }
        self.set_shell_array("PIPESTATUS", codes.iter().map(i32::to_string).collect());
    }

    /// Restore a shell-maintained global array when it cannot be updated
    /// in place. These arrays are never exported, even if the shell first
    /// inherited the name as a scalar from its parent.
    fn set_shell_array(&mut self, name: &str, values: Vec<String>) {
        let var = self.globals.entry(name.to_string()).or_default();
        if var.attrs.contains(VarAttrs::EXPORT) {
            var.attrs.remove(VarAttrs::EXPORT);
            remove_env_checked(name);
        }
        var.value = VarValue::Indexed(IndexedArray::from_values(values));
    }

    /// Append `values` to indexed array `name` (`arr+=(...)` with plain words).
    pub fn append_array(&mut self, name: &str, values: Vec<String>) {
        let elements = values
            .into_iter()
            .map(|value| CompoundElement {
                key: None,
                value,
                append: false,
            })
            .collect();
        let slot = self.slot_of(name);
        let _ = self.assign_compound(name, slot, elements, true, None);
    }

    /// Perform a compound assignment `name=(...)` / `name+=(...)` into the
    /// variable at `slot` (`None`: create a global). `kind` forces the array
    /// kind (`declare -a`/`-A`); otherwise an existing associative array stays
    /// associative and anything else becomes indexed. Element values go
    /// through the variable's attributes. On error nothing is changed.
    pub fn assign_compound(
        &mut self,
        name: &str,
        slot: Option<Slot>,
        elements: Vec<CompoundElement>,
        append: bool,
        kind: Option<ArrayKind>,
    ) -> Result<(), String> {
        let slot = slot.filter(|s| self.var_at(*s, name).is_some());
        let (attrs, existing_assoc) = match slot.and_then(|s| self.var_at(s, name)) {
            Some(var) => (var.attrs, var.is_assoc()),
            None => (VarAttrs::NONE, false),
        };
        if attrs.contains(VarAttrs::READONLY) {
            let message = format!("{name}: readonly variable");
            self.report_assignment_error(&message);
            return Err(message);
        }
        let kind = kind.unwrap_or(if existing_assoc {
            ArrayKind::Assoc
        } else {
            ArrayKind::Indexed
        });
        // An append extends the array where it is; take it out of the
        // variable for the duration (cloning it made every `arr+=(x)` in a
        // loop copy the whole array) and put the original back on error.
        let original = match (append, slot) {
            (true, Some(slot)) => self
                .var_at_mut(slot, name)
                .map(|var| std::mem::take(&mut var.value))
                .unwrap_or_default(),
            _ => VarValue::Unset,
        };
        let restore = |state: &mut ShellState, value: VarValue| {
            if let Some(var) = slot.and_then(|slot| state.var_at_mut(slot, name)) {
                var.value = value;
            }
        };
        let new_value = match kind {
            ArrayKind::Indexed => {
                let array = match original {
                    VarValue::Indexed(a) => a,
                    VarValue::Scalar(s) | VarValue::ByteScalar { text: s, .. } => {
                        IndexedArray::from_values(vec![s])
                    }
                    _ => IndexedArray::new(),
                };
                match self.fill_indexed(name, attrs, array, elements) {
                    Ok(array) => VarValue::Indexed(array),
                    Err((message, array)) => {
                        let value = if array.is_empty() && !append {
                            VarValue::Unset
                        } else {
                            VarValue::Indexed(array)
                        };
                        if append {
                            restore(self, value);
                        }
                        return Err(message);
                    }
                }
            }
            ArrayKind::Assoc => {
                let map = match original {
                    VarValue::Assoc(m) => m,
                    other => {
                        if append {
                            restore(self, other);
                        }
                        AssocArray::new()
                    }
                };
                match self.fill_assoc(name, attrs, map, elements) {
                    Ok(map) => VarValue::Assoc(map),
                    Err((message, map)) => {
                        if append {
                            restore(self, VarValue::Assoc(map));
                        }
                        return Err(message);
                    }
                }
            }
        };
        let slot = slot.or_else(|| self.slot_of(name)).unwrap_or(Slot::Global);
        let allexport = self.allexport();
        let var = self.set_compound_value(name, slot, new_value);
        if allexport {
            var.attrs.insert(VarAttrs::EXPORT);
        }
        self.sync_env(name);
        Ok(())
    }

    fn set_compound_value(&mut self, name: &str, slot: Slot, value: VarValue) -> &mut Variable {
        let var = self.table_mut(slot).entry(name.to_string()).or_default();
        match value {
            VarValue::Indexed(_) => {
                var.attrs.remove(VarAttrs::ASSOC);
                var.attrs.insert(VarAttrs::ARRAY);
            }
            VarValue::Assoc(_) => {
                var.attrs.remove(VarAttrs::ARRAY);
                var.attrs.insert(VarAttrs::ASSOC);
            }
            _ => {}
        }
        var.value = value;
        var
    }

    /// Bind an assignment statement to its actual array target.
    pub(crate) fn assign_array_words(
        &mut self,
        name: &str,
        words: &[Word],
        append: bool,
    ) -> AssignmentResult<Vec<CompoundElement>> {
        let target = self
            .resolve_nameref(name)
            .map_err(|message| (message, AbortKind::Line))?;
        if let Some(index) = target.subscript {
            return Err((
                format!("`{}[{index}]': not a valid identifier", target.name),
                AbortKind::Arithmetic,
            ));
        }
        let slot = self.slot_of(&target.name).unwrap_or(Slot::Global);
        self.bind_compound_words(&target.name, slot, CompoundInput::Words(words), append)
    }

    /// A declaration expands all the words before it starts binding elements.
    pub(crate) fn assign_declared_array_elements(
        &mut self,
        name: &str,
        slot: Slot,
        elements: Vec<CompoundElement>,
        append: bool,
    ) -> AssignmentResult<()> {
        self.bind_compound_words(name, slot, CompoundInput::Expanded(elements), append)
            .map(|_| ())
    }

    fn bind_compound_words(
        &mut self,
        name: &str,
        slot: Slot,
        input: CompoundInput<'_>,
        append: bool,
    ) -> AssignmentResult<Vec<CompoundElement>> {
        self.ensure_writable(Some(slot), name)?;
        let (attrs, assoc) = self
            .var_at(slot, name)
            .map_or((VarAttrs::NONE, false), |var| (var.attrs, var.is_assoc()));
        let result = if assoc {
            self.bind_associative_words(name, slot, attrs, input, append)
        } else {
            let declaration = matches!(&input, CompoundInput::Expanded(_));
            let elements = match input {
                CompoundInput::Expanded(elements) => elements,
                CompoundInput::Words(words) => {
                    crate::expand::expand_compound_before_binding(name, words, false, self)?
                }
            };
            let was_unassigned = self.var_at(slot, name).is_some_and(|var| !var.is_set());
            let array = if append {
                match self
                    .var_at_mut(slot, name)
                    .map(|var| std::mem::take(&mut var.value))
                {
                    Some(VarValue::Indexed(array)) => array,
                    Some(VarValue::Scalar(value) | VarValue::ByteScalar { text: value, .. }) => {
                        IndexedArray::from_values(vec![value])
                    }
                    _ => IndexedArray::new(),
                }
            } else {
                IndexedArray::new()
            };
            let next = array.next_index();
            // Raw subscripts and integer values may address the prefix that
            // is already bound, or assign more elements themselves.
            self.set_compound_value(name, slot, VarValue::Indexed(array));
            self.sync_env(name);
            let binding = self.bind_indexed_elements(name, slot, attrs, next, &elements);
            if declaration && was_unassigned && binding.is_err() {
                if let Some(var) = self.var_at_mut(slot, name) {
                    if matches!(&var.value, VarValue::Indexed(array) if array.is_empty()) {
                        var.value = VarValue::Unset;
                    }
                }
            }
            binding.map(|()| elements)
        };
        self.sync_env(name);
        result
    }

    fn bind_indexed_elements(
        &mut self,
        name: &str,
        slot: Slot,
        attrs: VarAttrs,
        mut next: Option<i64>,
        elements: &[CompoundElement],
    ) -> AssignmentResult<()> {
        for element in elements {
            let index = match element.key.as_deref() {
                Some(target @ ("@" | "*")) => {
                    eprintln!("jsh: {name}[{target}]: cannot assign to non-numeric index");
                    continue;
                }
                Some("") => None,
                Some(key) => {
                    let index = self.eval_assignment_index(key)?;
                    match &self.var_at(slot, name).expect("live indexed array").value {
                        VarValue::Indexed(array) => array.resolve(index),
                        _ => unreachable!("indexed compound assignment"),
                    }
                }
                None => next,
            };
            let Some(index) = index else {
                let target = element.key.as_deref().unwrap_or("");
                eprintln!("jsh: {name}[{target}]: bad array subscript");
                continue;
            };
            let old = element.append.then(|| {
                self.var_at(slot, name)
                    .and_then(|var| match &var.value {
                        VarValue::Indexed(array) => array.get(index),
                        _ => None,
                    })
                    .unwrap_or("")
                    .to_string()
            });
            let stored = self.transform_assignment_value(attrs, &element.value, old.as_deref())?;
            let VarValue::Indexed(array) = &mut self
                .var_at_mut(slot, name)
                .expect("live indexed array")
                .value
            else {
                unreachable!("indexed compound assignment");
            };
            array.set(index, stored);
            next = index.checked_add(1);
        }
        Ok(())
    }

    fn bind_associative_words(
        &mut self,
        name: &str,
        slot: Slot,
        attrs: VarAttrs,
        input: CompoundInput<'_>,
        append: bool,
    ) -> AssignmentResult<Vec<CompoundElement>> {
        let mut replacement = (!append).then(AssocArray::new);
        let elements = match input {
            CompoundInput::Expanded(elements) => {
                for element in &elements {
                    self.bind_associative_element(name, slot, attrs, &mut replacement, element)?;
                }
                elements
            }
            CompoundInput::Words(words) => {
                let keyed = crate::expand::compound_has_keys(words);
                let mut elements = Vec::new();
                for words in words.chunks(if keyed { 1 } else { 2 }) {
                    if let Some(element) = crate::expand::expand_assoc_compound_element(
                        name, words, keyed, false, self,
                    )? {
                        self.bind_associative_element(
                            name,
                            slot,
                            attrs,
                            &mut replacement,
                            &element,
                        )?;
                        if keyed {
                            elements.push(element);
                        } else {
                            elements.push(CompoundElement {
                                key: None,
                                value: element.key.expect("alternating associative key"),
                                append: false,
                            });
                            if words.len() == 2 {
                                elements.push(CompoundElement {
                                    key: None,
                                    value: element.value,
                                    append: false,
                                });
                            }
                        }
                    }
                }
                elements
            }
        };
        // Replacements are staged, so expansion and integer values can still
        // read the original map. Appends have been inserted in place.
        if let Some(map) = replacement {
            self.set_compound_value(name, slot, VarValue::Assoc(map));
        } else if self.var_at(slot, name).is_none_or(|var| !var.is_set()) {
            self.set_compound_value(name, slot, VarValue::Assoc(AssocArray::new()));
        }
        Ok(elements)
    }

    fn bind_associative_element(
        &mut self,
        name: &str,
        slot: Slot,
        attrs: VarAttrs,
        replacement: &mut Option<AssocArray>,
        element: &CompoundElement,
    ) -> AssignmentResult<()> {
        let key = element.key.as_deref().expect("associative compound key");
        if key.is_empty() {
            eprintln!("jsh: {name}[]: bad array subscript");
            return Ok(());
        }
        let old = element.append.then(|| {
            self.var_at(slot, name)
                .and_then(|var| match &var.value {
                    VarValue::Assoc(map) => map.get(key),
                    _ => None,
                })
                .unwrap_or("")
                .to_string()
        });
        let value = self.transform_assignment_value(attrs, &element.value, old.as_deref())?;
        if let Some(map) = replacement {
            map.insert(key.to_string(), value);
        } else {
            if self.var_at(slot, name).is_none_or(|var| !var.is_set()) {
                self.set_compound_value(name, slot, VarValue::Assoc(AssocArray::new()));
            }
            let VarValue::Assoc(map) = &mut self
                .var_at_mut(slot, name)
                .expect("live associative array")
                .value
            else {
                unreachable!("associative compound assignment");
            };
            map.insert(key.to_string(), value);
        }
        Ok(())
    }

    /// Apply compound-assignment elements to an indexed array. On error the
    /// array comes back as it was, with the message.
    fn fill_indexed(
        &mut self,
        name: &str,
        attrs: VarAttrs,
        mut array: IndexedArray,
        elements: Vec<CompoundElement>,
    ) -> Result<IndexedArray, (String, IndexedArray)> {
        // What each assignment replaced, newest last, to undo a failure.
        let mut undo: Vec<(i64, Option<String>)> = Vec::new();
        let mut next = array.next_index();
        let mut failure = None;
        for element in elements {
            let index = match &element.key {
                Some(key) => match self.eval_index(key) {
                    Some(raw) => array
                        .resolve(raw)
                        .ok_or_else(|| format!("{name}[{key}]: bad array subscript")),
                    // The arithmetic error has been reported.
                    None => {
                        failure = Some(format!("{name}: bad array subscript"));
                        break;
                    }
                },
                None => next.ok_or_else(|| format!("{name}: bad array subscript")),
            };
            let index = match index {
                Ok(index) => index,
                Err(message) => {
                    self.report_assignment_error(&message);
                    failure = Some(message);
                    break;
                }
            };
            let old = element
                .append
                .then(|| array.get(index).unwrap_or("").to_string());
            let Some(stored) = self.transform_value(attrs, &element.value, old.as_deref()) else {
                failure = Some(format!("{name}: assignment failed"));
                break;
            };
            undo.push((index, array.get(index).map(str::to_string)));
            array.set(index, stored);
            next = index.checked_add(1);
        }
        match failure {
            None => Ok(array),
            Some(message) => {
                for (index, old) in undo.into_iter().rev() {
                    match old {
                        Some(value) => array.set(index, value),
                        None => {
                            array.remove(index);
                        }
                    }
                }
                Err((message, array))
            }
        }
    }

    /// Apply compound-assignment elements to an associative array; see
    /// [`Self::fill_indexed`].
    fn fill_assoc(
        &mut self,
        name: &str,
        attrs: VarAttrs,
        mut map: AssocArray,
        elements: Vec<CompoundElement>,
    ) -> Result<AssocArray, (String, AssocArray)> {
        // `m=(k1 v1 k2 v2)` with no subscripts at all is a list of key/value
        // pairs (bash 5.1+).
        let pairs: Vec<(String, String, bool)> =
            if !elements.is_empty() && elements.iter().all(|e| e.key.is_none()) {
                let mut iter = elements.into_iter();
                let mut pairs = Vec::new();
                while let Some(key) = iter.next() {
                    let value = iter.next().map(|e| e.value).unwrap_or_default();
                    pairs.push((key.value, value, false));
                }
                pairs
            } else {
                elements
                    .into_iter()
                    .filter_map(|element| match element.key {
                        Some(key) => Some((key, element.value, element.append)),
                        None => {
                            eprintln!(
                            "jsh: {name}: {}: must use subscript when assigning associative array",
                            element.value
                        );
                            None
                        }
                    })
                    .collect()
            };
        let mut undo: Vec<(String, Option<String>)> = Vec::new();
        for (key, value, append) in pairs {
            let old = append.then(|| map.get(&key).unwrap_or("").to_string());
            let Some(stored) = self.transform_value(attrs, &value, old.as_deref()) else {
                for (key, old) in undo.into_iter().rev() {
                    match old {
                        Some(value) => map.insert(key, value),
                        None => {
                            map.remove(&key);
                        }
                    }
                }
                return Err((format!("{name}: assignment failed"), map));
            };
            undo.push((key.clone(), map.get(&key).map(str::to_string)));
            map.insert(key, stored);
        }
        Ok(map)
    }

    /// `name=(...)` / `name+=(...)` from an assignment statement: the
    /// variable `name` resolves to (a visible local, else a global) becomes
    /// an array. A refused assignment is reported.
    pub fn assign_array_literal(
        &mut self,
        name: &str,
        elements: Vec<CompoundElement>,
        append: bool,
    ) {
        let Some(target) = self.assignment_target(name) else {
            return;
        };
        let slot = self.slot_of(&target.name);
        let _ = self.assign_compound(&target.name, slot, elements, append, None);
    }

    /// Set a `for`/`select` loop variable. A nameref loop variable is
    /// pointed at each word in turn (bash's special case) instead of
    /// assigning through it.
    pub fn assign_loop_variable(&mut self, name: &str, value: &str) {
        if let Some(slot) = self.slot_of(name) {
            if self
                .var_at(slot, name)
                .is_some_and(|v| v.attrs.contains(VarAttrs::NAMEREF))
            {
                if !self.check_writable(Some(slot), name) {
                    return;
                }
                if let Some(var) = self.var_at_mut(slot, name) {
                    var.value = VarValue::Scalar(value.to_string());
                }
                return;
            }
        }
        self.set_var(name, value);
    }

    /// `unset 'name[subscript]'`.
    pub fn unset_element(&mut self, name: &str, subscript: &str) -> Result<(), String> {
        let Some(slot) = self.slot_of(name) else {
            return Ok(());
        };
        let Some(var) = self.var_at_mut(slot, name) else {
            return Ok(());
        };
        if var.attrs.contains(VarAttrs::READONLY) {
            return Err(format!("{name}: cannot unset: readonly variable"));
        }
        if var.is_assoc() {
            // For associative arrays @ and * are literal keys.
            if let VarValue::Assoc(map) = &mut var.value {
                map.remove(subscript);
            }
            return Ok(());
        }
        if matches!(subscript, "@" | "*") {
            // Clearing an indexed array keeps its attributes and its slot,
            // including when the array belongs to a calling function.
            if !var.is_indexed() {
                return Err(format!("{name}: not an array variable"));
            }
            if let VarValue::Indexed(array) = &mut var.value {
                *array = IndexedArray::new();
            }
            return Ok(());
        }
        // A malformed arithmetic subscript aborts the current input line
        // with the same status as an indexed assignment.
        let raw = self
            .eval_assignment_index(subscript)
            .map_err(|(message, kind)| {
                self.abort_program(kind);
                message
            })?;
        let Some(var) = self.var_at_mut(slot, name) else {
            return Ok(());
        };
        if let VarValue::Indexed(array) = &mut var.value {
            let index = array
                .resolve(raw)
                .ok_or_else(|| format!("{name}[{subscript}]: bad array subscript"))?;
            array.remove(index);
        } else if var.is_indexed() {
            if raw < 0 {
                return Err(format!("{name}[{subscript}]: bad array subscript"));
            }
        } else if raw == 0 {
            return self.unset_exact(name);
        } else {
            return Err(format!("{name}: not an array variable"));
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Scopes
    // ------------------------------------------------------------------

    /// Push a new local variable scope (for function entry).
    pub fn push_local_scope(&mut self) {
        self.local_vars_stack.push(VarScope::default());
    }

    /// Push a scope for a command's prefix assignments (`NAME=value cmd`).
    pub fn push_temp_scope(&mut self) {
        self.local_vars_stack.push(VarScope {
            vars: HashMap::new(),
            temporary: true,
        });
    }

    pub(crate) fn collect_prefix(
        &mut self,
        export_early: bool,
        expand: impl FnOnce(&mut Self),
    ) -> VarScope {
        let index = self.local_vars_stack.len();
        let outer = self.expanding_prefix.replace(PendingPrefix::Visible(index));
        self.push_temp_scope();
        expand(self);
        let scope = if export_early {
            self.detach_scope()
        } else {
            self.local_vars_stack.pop()
        }
        .expect("pending prefix scope");
        self.expanding_prefix = outer;
        scope
    }

    /// Resolve a prefix before expanding its value. A readonly name skips
    /// that assignment, including any substitutions in its right-hand side.
    pub(crate) fn prefix_target<'a>(&mut self, name: &'a str) -> Option<Cow<'a, str>> {
        let mut target = Cow::Borrowed(name);
        let Some(var) = self.find_variable(name) else {
            return Some(target);
        };
        if var.attrs.contains(VarAttrs::NAMEREF) {
            let resolved = self.assignment_target(name)?;
            if resolved.subscript.is_none() {
                target = Cow::Owned(resolved.name);
            }
        } else if !var.attrs.contains(VarAttrs::READONLY) {
            return Some(target);
        }
        self.check_writable(self.slot_of(&target), &target)
            .then_some(target)
    }

    /// Bind a command's prefix variable as an exported scalar.
    pub fn set_temp_var(&mut self, name: &str, value: &str) -> bool {
        let Some(target) = self.prefix_target(name) else {
            return false;
        };
        self.bind_prefix(&target, value.to_owned(), false, true);
        true
    }

    /// The caller has checked that the prefix target is writable. An
    /// append uses the old variable's arithmetic and case attributes, but
    /// the temporary binding itself is always a plain exported string.
    pub(crate) fn bind_prefix(
        &mut self,
        name: &str,
        mut value: String,
        append: bool,
        export_early: bool,
    ) {
        if append {
            let attrs = self
                .find_variable(name)
                .map(|v| v.attrs)
                .unwrap_or_default();
            let old = self.get_var(name).unwrap_or_default().to_owned();
            value = match self.transform_assignment_value(attrs, &value, Some(&old)) {
                Ok(value) => value,
                Err((message, kind)) => {
                    self.raise_expansion_error(message, kind);
                    return;
                }
            };
        }
        let Some(scope) = self.local_vars_stack.last_mut() else {
            self.store_scalar_at(Slot::Global, name, value);
            return;
        };
        scope
            .vars
            .insert(name.to_string(), Variable::exported(value));
        if export_early {
            self.sync_env(name);
        }
    }

    /// Remove a scope and restore the environment entries it shadowed.
    fn detach_scope(&mut self) -> Option<VarScope> {
        let scope = self.local_vars_stack.pop()?;
        for name in scope.vars.keys() {
            self.sync_env(name);
        }
        Some(scope)
    }

    pub fn pop_local_scope(&mut self) {
        let Some(scope) = self.local_vars_stack.pop() else {
            return;
        };
        for (name, var) in scope.vars {
            if !scope.temporary
                && var.attrs.contains(VarAttrs::PROPAGATE)
                && self.expansion_error.is_none()
            {
                self.merge_reference_prefix(name, var);
            } else {
                self.sync_env(&name);
            }
        }
        // A hidden binding is no longer visible, but a pending Bash 5.2
        // merge still runs on return, newest binding first.
        let index = self.local_vars_stack.len();
        while let Some(old) = self.shadowed_locals.pop_if(|old| old.scope == index) {
            if old.var.attrs.contains(VarAttrs::PROPAGATE) && self.expansion_error.is_none() {
                self.merge_reference_prefix(old.name, old.var);
            }
        }
    }

    /// Bash 5.2 removes the command's entire temporary environment before
    /// converting the promoted values. Arithmetic must read and update the
    /// caller's variables, including those shadowed by other assignments.
    pub(crate) fn merge_command_prefixes(&mut self, names: Vec<String>, readonly: bool) {
        let Some(mut scope) = self.detach_scope() else {
            return;
        };
        debug_assert!(scope.temporary && self.has_command_prefix);
        self.has_command_prefix = false;
        for name in names {
            if let Some(mut var) = scope.vars.remove(&name) {
                if readonly {
                    var.attrs.insert(VarAttrs::READONLY);
                }
                self.merge_reference_prefix(name, var);
                if self.expansion_error.is_some() {
                    break;
                }
            }
        }
        self.has_command_prefix = true;
        self.restore_prefix(scope);
    }

    /// Each function receives a separate binding in Bash 5.2. A scalar
    /// is converted by the receiving scope (including array element zero).
    /// An array replaces the entire value. Assignments later in the
    /// function therefore affect the value its caller eventually sees.
    fn merge_reference_prefix(&mut self, name: String, mut incoming: Variable) {
        let slot = self.function_scope().map_or(Slot::Global, Slot::Local);
        let returning = incoming.attrs.contains(VarAttrs::PROPAGATE);
        let temporary = !returning || incoming.attrs.contains(VarAttrs::TEMP_TARGET);
        incoming
            .attrs
            .remove(VarAttrs::PROPAGATE.union(VarAttrs::TEMP_TARGET));
        let prior = self.var_at(slot, &name).map(|v| v.attrs);
        if prior.is_some_and(|a| a.contains(VarAttrs::NAMEREF)) {
            self.sync_env(&name);
            return;
        }
        if slot != Slot::Global {
            incoming.attrs.insert(VarAttrs::PROPAGATE);
            if temporary && prior.is_none_or(|a| a.contains(VarAttrs::TEMP_TARGET)) {
                incoming.attrs.insert(VarAttrs::TEMP_TARGET);
            }
        }
        if prior.is_some_and(|a| a.contains(VarAttrs::READONLY)) {
            crate::io_guard::diagnostic(format_args!("jsh: {name}: readonly variable"));
            // A refused write cannot change the receiving value's shape.
            incoming
                .attrs
                .remove(VarAttrs::ARRAY.union(VarAttrs::ASSOC));
        } else if incoming.is_array() {
            let var = self.table_mut(slot).entry(name.clone()).or_default();
            var.attrs.remove(VarAttrs::ARRAY.union(VarAttrs::ASSOC));
            var.value = incoming.value;
        } else if let Some(value) = incoming.scalar_value() {
            if let Err((message, kind)) = self.try_assign_scalar_at(slot, &name, value, false) {
                // During the initial merge Bash keeps the literal text on
                // a failed integer conversion. A failure while returning
                // to a typed caller aborts the command line instead.
                if !returning && kind == AbortKind::AssignmentArithmetic {
                    crate::io_guard::diagnostic(format_args!("jsh: {message}"));
                    self.store_scalar_at(slot, &name, value.to_owned());
                } else {
                    self.raise_expansion_error(message, kind);
                    self.sync_env(&name);
                    return;
                }
            }
        }
        if let Some(var) = self.var_at_mut(slot, &name) {
            var.attrs.remove(VarAttrs::TEMP_TARGET);
            var.attrs.insert(incoming.attrs);
        }
        self.sync_env(&name);
    }

    fn restore_prefix(&mut self, scope: VarScope) {
        debug_assert!(scope.temporary);
        self.local_vars_stack.push(scope);
        // The top scope already supplies the exported scalar. Avoid
        // looking up the same binding again in the scope chain.
        for (name, var) in &self.local_vars_stack.last().unwrap().vars {
            match &var.value {
                VarValue::Scalar(value) if var.attrs.contains(VarAttrs::EXPORT) => {
                    Self::sync_exported_scalar(name, value);
                }
                _ => self.sync_env(name),
            }
        }
    }

    /// A redirect in a prefix substitution uses the surrounding shell,
    /// even when the substitution itself can see earlier prefix assignments.
    /// An intervening function scope establishes a new command context.
    pub(crate) fn without_pending_prefix<R>(&mut self, run: impl FnOnce(&mut Self) -> R) -> R {
        let Some(PendingPrefix::Visible(index)) = self.expanding_prefix else {
            return run(self);
        };
        if self.local_vars_stack.len() != index + 1 {
            return run(self);
        }
        let scope = self.detach_scope().expect("pending prefix scope");
        self.expanding_prefix = Some(PendingPrefix::Hidden(scope));
        let result = run(self);
        let Some(PendingPrefix::Hidden(scope)) =
            self.expanding_prefix.replace(PendingPrefix::Visible(index))
        else {
            unreachable!("nested prefixes restore the enclosing scope")
        };
        self.restore_prefix(scope);
        result
    }

    /// An assignment made *by* an expansion writes to the caller. If a
    /// preceding prefix bound the same name, also update its raw text.
    /// The expansion yields the caller's attribute-processed value.
    pub(crate) fn assign_expansion_scalar<T>(
        &mut self,
        name: &str,
        value: &str,
        result: impl FnOnce(&str) -> T,
    ) -> AssignmentResult<T> {
        let write = |state: &mut Self| {
            state.try_assign_scalar(name, value, false)?;
            if let Some(PendingPrefix::Hidden(scope)) = &mut state.expanding_prefix {
                if let Some(var) = scope.vars.get_mut(name) {
                    var.value = VarValue::Scalar(value.to_owned());
                }
            }
            Ok(result(state.get_var(name).unwrap_or(value)))
        };
        if let Some(PendingPrefix::Visible(index)) = self.expanding_prefix {
            if self.local_vars_stack[index].vars.contains_key(name) {
                return self.without_pending_prefix(write);
            }
        }
        write(self)
    }

    /// Reinstall the expanded prefix only for the command itself. Its
    /// redirects have already seen the caller's variables and environment.
    pub(crate) fn with_prefix<R>(
        &mut self,
        scope: Option<VarScope>,
        run: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let outer = std::mem::replace(&mut self.has_command_prefix, scope.is_some());
        if let Some(scope) = scope {
            self.restore_prefix(scope);
        }
        let result = run(self);
        if self.has_command_prefix {
            self.pop_local_scope();
        }
        self.has_command_prefix = outer;
        result
    }

    pub(crate) fn command_prefix_variable(&self, name: &str) -> Option<&Variable> {
        if !self.has_command_prefix {
            return None;
        }
        self.local_vars_stack
            .last()
            .filter(|s| s.temporary)?
            .vars
            .get(name)
    }

    /// Let a declaration update the caller without disturbing unrelated
    /// prefix bindings. Keep this name in the temporary environment for
    /// subsequent operands of the same command (including repeated names).
    pub(crate) fn with_exposed_prefix<R>(
        &mut self,
        name: &str,
        run: impl FnOnce(&mut Self, &mut Variable) -> R,
    ) -> Option<R> {
        if !self.has_command_prefix {
            return None;
        }
        let scope = self.local_vars_stack.last_mut().filter(|s| s.temporary)?;
        let (key, mut prefix) = scope.vars.remove_entry(name)?;
        self.sync_env(name);
        let result = run(self, &mut prefix);
        self.local_vars_stack
            .last_mut()
            .expect("command prefix scope")
            .vars
            .insert(key, prefix);
        self.sync_env(name);
        Some(result)
    }

    /// During a prefixed integer declaration, arithmetic reads the raw
    /// temporary text, but writes to the caller's integer slot. Reuse the
    /// expansion context so side effects also update other prefix values.
    pub(crate) fn try_assign_prefix_value_at(
        &mut self,
        slot: Slot,
        name: &str,
        prefix: &mut Variable,
        append: bool,
    ) -> AssignmentResult<()> {
        let value = prefix.scalar_value().unwrap_or_default();
        if !self
            .var_at(slot, name)
            .is_some_and(|var| var.attrs.contains(VarAttrs::INTEGER))
        {
            return self.try_assign_scalar_at(slot, name, value, append);
        }
        let index = self.local_vars_stack.len() - 1;
        let scope = &mut self.local_vars_stack[index];
        debug_assert!(scope.temporary && !scope.vars.contains_key(name));
        scope.vars.insert(name.to_owned(), prefix.clone());
        let outer = self.expanding_prefix.replace(PendingPrefix::Visible(index));
        let result = self.try_assign_scalar_at(slot, name, value, append);
        self.expanding_prefix = outer;
        if let Some(updated) = self.local_vars_stack[index].vars.remove(name) {
            *prefix = updated;
        }
        self.sync_env(name);
        result
    }

    /// Bash printf writes a directly named %n or -v target through the
    /// command's temporary binding. Drop just that shadow, leaving the
    /// caller's attributes, other prefix bindings and namerefs in effect.
    pub(crate) fn expose_printf_target(&mut self, name: &str) {
        if !self.has_command_prefix {
            return;
        }
        // A function-local nameref writes to its referent in the caller,
        // whereas a global nameref resolves through the temporary binding.
        let local = self
            .local_vars_stack
            .iter()
            .rev()
            .find_map(|scope| scope.vars.get(name));
        let target = if local.is_some_and(|var| var.attrs.contains(VarAttrs::NAMEREF)) {
            self.resolve_nameref(name).ok()
        } else {
            None
        };
        let name = target.as_ref().map_or(name, |target| target.name.as_str());
        if self
            .local_vars_stack
            .last_mut()
            .is_some_and(|scope| scope.temporary && scope.vars.remove(name).is_some())
        {
            self.sync_env(name);
        }
    }

    /// Bind a plain scalar declaration after the caller established that
    /// no scope contains the name. No attributes or prior value can be
    /// inherited, but assignment still has the usual shell side effects.
    pub(crate) fn bind_new_local(&mut self, scope: usize, name: &str, value: &str) {
        let attrs = if self.allexport() {
            VarAttrs::EXPORT
        } else {
            VarAttrs::NONE
        };
        self.local_vars_stack[scope].vars.insert(
            name.to_string(),
            Variable {
                value: VarValue::Scalar(value.to_string()),
                attrs,
            },
        );
        self.apply_scalar_hooks(name, Slot::Local(scope), value);
        self.after_assign(name);
    }

    pub(crate) fn localvar_inherit(&self) -> bool {
        self.shell_opts.shopt_opts.get("localvar_inherit") == Some(&true)
    }

    /// Create (or find) `name` in the running function's scope, as `local`
    /// and `declare` inside a function do.
    pub fn declare_local(&mut self, name: &str) -> Result<Slot, String> {
        self.declare_local_with_inheritance(name, false)
    }

    pub(crate) fn declare_local_with_inheritance(
        &mut self,
        name: &str,
        explicit: bool,
    ) -> Result<Slot, String> {
        let Some(scope) = self.function_scope() else {
            return Err("can only be used in a function".to_string());
        };
        // A prefix on the declaration itself supplies a fresh binding,
        // even when this function already has a local with that name.
        if let Some(var) = self.command_prefix_variable(name).cloned() {
            if let Some(old) = self.local_vars_stack[scope]
                .vars
                .insert(name.to_owned(), var)
            {
                self.shadowed_locals.push(ShadowedLocal {
                    scope,
                    name: name.to_owned(),
                    var: old,
                });
            }
            return Ok(Slot::Local(scope));
        }
        if let Some(var) = self.local_vars_stack[scope].vars.get_mut(name) {
            var.attrs.remove(VarAttrs::TEMP_TARGET);
            return Ok(Slot::Local(scope));
        }
        let mut var = Variable::default();
        if let Some(slot) = self.slot_of(name) {
            let outer = self.var_at(slot, name).expect("located above");
            if slot == Slot::Global && outer.attrs.contains(VarAttrs::READONLY) {
                return Err(format!("{name}: readonly variable"));
            }
            let prefix = match slot {
                Slot::Local(i) if self.local_vars_stack[i].temporary => Some(i),
                _ => None,
            };
            if let Some(i) = prefix.filter(|&i| i + 1 == scope) {
                // The function's prefix and its local are one binding in
                // Bash. If a callee unsets it, the prefix must not reappear.
                var = self.local_vars_stack[i]
                    .vars
                    .remove(name)
                    .expect("located above");
                var.attrs.insert(VarAttrs::FROM_PREFIX);
            } else if explicit || self.localvar_inherit() {
                // Copy the binding itself. A nameref contributes its target's
                // spelling, never the ability to write through the reference.
                var = outer.clone();
                // An inherited local remains eligible for the Bash 5.2
                // return-time merge, but is now a named local itself.
                var.attrs
                    .remove(VarAttrs::NAMEREF.union(VarAttrs::TEMP_TARGET));
                if prefix.is_some() {
                    var.attrs.insert(VarAttrs::FROM_PREFIX);
                }
            } else {
                if outer.attrs.contains(VarAttrs::EXPORT) {
                    var.attrs.insert(VarAttrs::EXPORT);
                }
                // Another function's prefix supplies the initial text only.
                if (prefix.is_some()
                    || outer
                        .attrs
                        .intersects(VarAttrs::FROM_PREFIX.union(VarAttrs::PROPAGATE)))
                    && matches!(
                        outer.value,
                        VarValue::Scalar(_) | VarValue::ByteScalar { .. }
                    )
                {
                    var.value = outer.value.clone();
                }
            }
        }
        self.local_vars_stack[scope]
            .vars
            .insert(name.to_string(), var);
        Ok(Slot::Local(scope))
    }

    /// The slot `declare -g name` operates on, creating an unset global
    /// declaration when there is none.
    pub fn declare_global(&mut self, name: &str) -> Slot {
        self.globals.entry(name.to_string()).or_default();
        Slot::Global
    }

    /// Increment `SHLVL` the way a starting bash does: an unset or
    /// non-numeric value counts as 0, a negative result becomes 0, a level of
    /// 1000 or more is reset to 1 with a warning, and the result is exported.
    pub fn increment_shlvl(&mut self) {
        let mut level = self
            .get_var("SHLVL")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(0)
            .saturating_add(1);
        if level < 0 {
            level = 0;
        } else if level >= 1000 {
            eprintln!("jsh: warning: shell level ({level}) too high, resetting to 1");
            level = 1;
        }
        self.export_var("SHLVL", &level.to_string());
    }

    /// Install the variables bash defines at startup: `UID`, `EUID` and
    /// `PPID` (readonly integers), `OPTIND`, `OPTERR`, `PWD`, `OLDPWD`, and `HOSTNAME`,
    /// `HOSTTYPE`, `OSTYPE`, `MACHTYPE` unless the environment already
    /// supplied them.
    pub(crate) fn init_shell_variables(&mut self) {
        // SAFETY: these libc calls take no arguments and cannot fail.
        let (uid, euid, ppid) = unsafe {
            (
                nix::libc::getuid(),
                nix::libc::geteuid(),
                nix::libc::getppid(),
            )
        };
        let readonly_int = VarAttrs::READONLY.union(VarAttrs::INTEGER);
        for (name, value) in [("UID", uid.to_string()), ("EUID", euid.to_string())] {
            if !self.globals.contains_key(name) {
                self.globals.insert(
                    name.to_string(),
                    Variable {
                        value: VarValue::Scalar(value),
                        attrs: readonly_int,
                    },
                );
            }
        }
        // PPID always describes this process's parent, whatever was inherited.
        let ppid_attrs = self
            .globals
            .get("PPID")
            .map_or(VarAttrs::NONE, |v| v.attrs)
            .union(readonly_int);
        self.globals.insert(
            "PPID".to_string(),
            Variable {
                value: VarValue::Scalar(ppid.to_string()),
                attrs: ppid_attrs,
            },
        );
        self.sync_env("PPID");
        // Each invocation starts a new getopts scan. Preserve the export
        // attribute of inherited variables, but reset both values.
        for (name, attrs) in [("OPTIND", VarAttrs::INTEGER), ("OPTERR", VarAttrs::NONE)] {
            let var = self.globals.entry(name.to_owned()).or_default();
            var.value = VarValue::Scalar("1".to_owned());
            var.attrs.insert(attrs);
            if var.attrs.contains(VarAttrs::EXPORT) {
                self.sync_env(name);
            }
        }
        let arch = std::env::consts::ARCH;
        let ostype = if cfg!(target_os = "linux") {
            if cfg!(target_env = "musl") {
                "linux-musl"
            } else {
                "linux-gnu"
            }
        } else {
            std::env::consts::OS
        };
        let vendor = if matches!(arch, "x86_64" | "x86") {
            "pc"
        } else {
            "unknown"
        };
        // PWD is exported and must name the working directory; an inherited
        // value that names some other directory is replaced. OLDPWD starts
        // out exported but unset.
        if let Ok(cwd) = std::env::current_dir() {
            let inherited_ok = self
                .globals
                .get("PWD")
                .and_then(Variable::scalar_value)
                .is_some_and(|pwd| {
                    // Identical paths require no metadata lookups. Keep
                    // a valid logical path through a symlink as before.
                    pwd.starts_with('/') && (cwd.as_os_str() == pwd || same_directory(pwd, &cwd))
                });
            if !inherited_ok {
                self.globals.insert(
                    "PWD".to_string(),
                    Variable::exported(cwd.to_string_lossy().into_owned()),
                );
                self.sync_env("PWD");
            }
        }
        self.globals
            .entry("OLDPWD".to_string())
            .or_insert_with(|| Variable {
                value: VarValue::Unset,
                attrs: VarAttrs::EXPORT,
            });
        self.globals
            .entry("HOSTNAME".to_owned())
            .or_insert_with(|| {
                // Noninteractive construction already queried gethostname.
                let name = if self.interactive {
                    system_hostname().unwrap_or_else(|| self.hostname.clone())
                } else {
                    self.hostname.clone()
                };
                Variable::scalar(name)
            });
        for (name, value) in [("HOSTTYPE", arch), ("OSTYPE", ostype)] {
            self.globals
                .entry(name.to_string())
                .or_insert_with(|| Variable::scalar(value));
        }
        self.globals
            .entry("MACHTYPE".to_owned())
            .or_insert_with(|| Variable::scalar(format!("{arch}-{vendor}-{ostype}")));
    }
}

// ----------------------------------------------------------------------
// Quoting, as `declare -p`, `${v@Q}` and `${v@A}` print values
// ----------------------------------------------------------------------

/// Does bash's `ansic_shouldquote` want `$'...'` for this text? True when it
/// holds a character that is not printable.
fn needs_ansi_c_quoting(text: &str) -> bool {
    text.chars().any(|c| c.is_control())
}

/// Bash's `ansic_quote`: `$'...'` with C escapes.
pub fn ansi_c_quote(text: &str) -> String {
    let mut out = String::from("$'");
    for c in text.chars() {
        match c {
            '\x1b' => out.push_str("\\E"),
            '\x07' => out.push_str("\\a"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x0b' => out.push_str("\\v"),
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            c if c.is_control() => {
                let mut buf = [0u8; 4];
                for byte in c.encode_utf8(&mut buf).bytes() {
                    out.push_str(&format!("\\{:03o}", byte));
                }
            }
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// A value as `declare -p` prints it: `"..."` with `"`, `$`, `` ` `` and `\`
/// escaped, or `$'...'` when it holds control characters.
pub fn double_quote_value(text: &str) -> String {
    if needs_ansi_c_quoting(text) {
        return ansi_c_quote(text);
    }
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        if matches!(c, '"' | '$' | '`' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// A value as `${v@Q}` prints it: `'...'` (with `'\''` for quotes), or
/// `$'...'` when it holds control characters.
pub fn single_quote_value(text: &str) -> String {
    if needs_ansi_c_quoting(text) {
        return ansi_c_quote(text);
    }
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Bash's `sh_contains_shell_metas`, which decides whether an associative
/// key is quoted in `declare -p` output.
pub(crate) fn contains_shell_metas(text: &str) -> bool {
    text.chars().enumerate().any(|(i, c)| match c {
        ' ' | '\t' | '\n' | '\'' | '"' | '\\' | '|' | '&' | ';' | '(' | ')' | '<' | '>' | '!'
        | '{' | '}' | '*' | '[' | '?' | ']' | '^' | '$' | '`' => true,
        '~' | '#' => i == 0,
        _ => false,
    })
}

/// An associative key as `declare -p` prints it.
pub fn quote_assoc_key(key: &str) -> String {
    if needs_ansi_c_quoting(key) {
        ansi_c_quote(key)
    } else if contains_shell_metas(key) || key == "@" || key == "*" {
        double_quote_value(key)
    } else {
        key.to_string()
    }
}

/// The `(...)` part of `declare -p` for an array value: `([0]="a" [1]="b")`
/// for an indexed array, `([k]="v" )` for an associative one (bash leaves the
/// trailing space).
pub fn array_assignment_body(value: &VarValue) -> String {
    match value {
        VarValue::Indexed(a) => {
            let items: Vec<String> = a
                .str_entries()
                .map(|(i, v)| format!("[{}]={}", i, double_quote_value(v)))
                .collect();
            format!("({})", items.join(" "))
        }
        VarValue::Assoc(m) => {
            let mut out = String::from("(");
            for (k, v) in m.iter() {
                out.push_str(&format!(
                    "[{}]={} ",
                    quote_assoc_key(k),
                    double_quote_value(v)
                ));
            }
            out.push(')');
            out
        }
        _ => String::new(),
    }
}

/// One `declare -p` line for `name`: `declare -ix n="5"`, `declare -a a=(...)`,
/// `declare -- x="1"`, or just `declare -i n` for a declared but unset one.
pub fn declare_line(name: &str, var: &Variable) -> String {
    let letters = var.attr_letters();
    let flags = if letters.is_empty() {
        "--".to_string()
    } else {
        format!("-{letters}")
    };
    match &var.value {
        VarValue::Unset => format!("declare {flags} {name}"),
        VarValue::Scalar(s) | VarValue::ByteScalar { text: s, .. } => {
            format!("declare {flags} {name}={}", double_quote_value(s))
        }
        array => format!("declare {flags} {name}={}", array_assignment_body(array)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_environment_insertions_never_forget_a_name() {
        let names = EnvNames::new();
        assert!(!names.may_contain("first"));
        names.record("first");
        std::thread::scope(|scope| {
            for group in 0..4 {
                let names = &names;
                scope.spawn(move || {
                    for i in 0..2048 {
                        names.record(&format!("var_{group}_{i}"));
                    }
                });
            }
        });
        assert!(names.may_contain("first"));
        for group in 0..4 {
            for i in 0..2048 {
                assert!(names.may_contain(&format!("var_{group}_{i}")));
            }
        }
    }

    #[test]
    fn new_invocations_extend_the_name_cache_even_for_non_utf8_values() {
        use std::os::unix::ffi::OsStringExt;
        let first = "JSH_FIRST_SNAPSHOT";
        let second = "JSH_LATER_SNAPSHOT";
        let globals = inherited_variables([(first.into(), "one".into())].into_iter());
        assert_eq!(globals[first], Variable::exported("one"));
        let raw = OsString::from_vec(vec![0xff]);
        let globals = inherited_variables([(second.into(), raw)].into_iter());
        assert!(globals.is_empty());
        assert!(may_be_in_env(first));
        assert!(may_be_in_env(second));
    }

    #[test]
    fn packed_blocks_preserve_unaligned_prefixes_and_exact_reservations() {
        for trim in [true, false] {
            for prefix in [1, 4095, 4096, 4097] {
                let first = format!("{}\n", "x".repeat(prefix - 1));
                let block = "雪\n".repeat(16_383);
                let input = format!("{first}{block}");
                let mut records = PackedRecords::new(b'\n', trim);
                records.reserve_input(input.len());
                let capacity = records.text.capacity();
                records.push_block(&first, b'\n', 1);
                records.push_block(&block, b'\n', 16_383);
                assert_eq!(records.text.capacity(), capacity);
                assert_eq!(records.text, input);
                assert_eq!(records.get(16_383), Some(if trim { "雪" } else { "雪\n" }));
            }
        }
    }

    #[test]
    fn packed_lossy_rows_count_replacements_before_appending() {
        let mut rows = PackedRecords::default();
        rows.push("start");
        let bytes = b"ok\xff\xf0\x9f\x98\x80\xed\xa0\x80end\xe0\x80";
        let expected = String::from_utf8_lossy(bytes);
        assert_eq!(rows.push_lossy(bytes, expected.len() - 1), None);
        assert_eq!(rows.text, "start");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows.push_lossy(bytes, expected.len()), Some(expected.len()));
        assert_eq!(rows.get(1), Some(expected.as_ref()));
    }

    #[test]
    fn delimited_edges_indices_and_matching_output_defer_the_offset_table() {
        for (byte, trim) in [(b':', true), (0, false), (0, true)] {
            let delimiter = char::from(byte);
            let mut records = PackedRecords::new(byte, trim);
            assert_eq!(records.get(0), None);
            records.push_block(&format!("雪{delimiter}{delimiter}"), byte, 2);
            records.push("");
            records.push_block(&format!("last{delimiter}"), byte, 1);
            let mut array = IndexedArray::from_records(records);
            assert_eq!(array.len(), 4);
            assert_eq!(array.get(0), Some("雪"));
            assert_eq!(array.get(3), Some("last"));
            assert_eq!(array.get(4), None);
            assert_eq!(array.remove(i64::MAX), None);
            assert!(array.indices().rev().eq((0..4).rev()));
            let output = format!("雪{delimiter}{delimiter}{delimiter}last{delimiter}");
            assert_eq!(
                array.joined_records(&[byte]).unwrap().bytes,
                output.as_bytes()
            );
            let RecordEnds::Delimited(rows) = &array.records.as_ref().unwrap().ends else {
                panic!("expected a lazy index");
            };
            assert!(rows.offsets.get().is_none());
            let clone = array.clone();
            assert_eq!(clone.get(1), Some(""));
            assert!(rows.offsets.get().is_none());
            assert_eq!(array.get(2), Some(""));
            assert_eq!(rows.offsets.get().unwrap().len(), 4);
            assert!(array.string_values().rev().eq(["last", "", "", "雪"]));
        }
    }

    #[test]
    fn sparse_probes_find_records_on_both_sides_of_page_boundaries() {
        let mut records = PackedRecords::new(b'\n', true);
        let block = "é\n\n".repeat(16_384);
        let oversized = "雪".repeat(30_000);
        for _ in 0..24 {
            records.push_block(&block, b'\n', 32_768);
        }
        records.push(&oversized);
        records.push("");
        records.push("next");
        records.push_block("last\n", b'\n', 1);
        let RecordEnds::Delimited(rows) = &records.ends else {
            panic!("expected delimited records");
        };
        assert_eq!(rows.pages.len(), 26);
        let boundary = 24 * 32_768;
        for (index, value) in [
            (0, "é"),
            (32_767, ""),
            (32_768, "é"),
            (boundary - 1, ""),
            (boundary, oversized.as_str()),
            (boundary + 1, ""),
            (boundary + 2, "next"),
            (boundary + 3, "last"),
        ] {
            assert_eq!(rows.probe(&records.text, index), Some(value));
        }
        assert_eq!(records.get(boundary), Some(oversized.as_str()));
        assert_eq!(records.get(32_767), Some(""));
        assert_eq!(records.get(32_768), Some("é"));
        assert_eq!(records.get(boundary + 2), Some("next"));
        assert!(rows.offsets.get().is_none());
        // Repeated probes narrow the search to short byte windows.
        assert_eq!(records.get(boundary - 2), Some("é"));
        assert!(rows.ranks.get().is_some());
        assert!(rows.offsets.get().is_none());
        // Heavy use eventually materializes every offset.
        for _ in 0..records.text.len() / 4096 {
            assert_eq!(records.get(boundary + 1), Some(""));
        }
        assert!(rows.offsets.get().is_some());
        assert_eq!(records.get(boundary), Some(oversized.as_str()));
        assert_eq!(records.get(boundary + 1), Some(""));
        assert_eq!(records.get(boundary + 2), Some("next"));
    }

    #[test]
    fn ranked_lookups_span_empty_windows_split_utf8_and_a_partial_tail() {
        for (delimiter, trim) in [(b'\n', true), (b':', false), (0, false)] {
            let mut records = PackedRecords::new(delimiter, trim);
            let sep = char::from(delimiter);
            // Put a separator exactly on a window boundary and a UTF-8
            // character across one. The long row has empty windows inside.
            let input = format!(
                "{}{sep}{}雪{sep}{}{sep}",
                "x".repeat(512),
                "y".repeat(510),
                "雪".repeat(24_000)
            ) + &format!("短{sep}{sep}").repeat(10_000);
            records.push_block(&input, delimiter, 20_003);
            records.push("tail");
            let RecordEnds::Delimited(rows) = &records.ends else {
                unreachable!()
            };
            for (i, item) in input.split_inclusive(sep).enumerate().skip(1) {
                let expected = if rows.trim {
                    item.strip_suffix(sep).unwrap()
                } else {
                    item
                };
                assert_eq!(rows.ranked(&records.text, i), Some(expected));
            }
            assert!(rows.offsets.get().is_none());
            if rows.trim {
                records.push("more");
                let RecordEnds::Delimited(rows) = &records.ends else {
                    unreachable!()
                };
                assert!(rows.ranks.get().is_none());
                assert_eq!(rows.ranked(&records.text, 20_003), Some("tail"));
            }
        }
    }

    #[test]
    fn dense_offsets_match_delimiter_positions_in_every_byte_lane() {
        for byte in [0, b'\n', b':', 127] {
            let sep = char::from(byte);
            for pad in 0..8 {
                let input = "x".repeat(pad) + &format!("雪{sep}{sep}é{sep}a{sep}{sep}").repeat(19);
                let expected = memchr::memchr_iter(byte, input.as_bytes())
                    .map(|offset| (offset + 1) as u32)
                    .collect::<Vec<_>>();
                let mut records = PackedRecords::new(byte, false);
                records.push_block(&input, byte, expected.len());
                assert_eq!(records.offsets(), expected);
            }
        }
    }

    #[test]
    fn empty_records_need_no_offsets_even_for_repeated_interior_reads() {
        let mut records = PackedRecords::new(0, false);
        records.push_block(&"\0".repeat(65_536), 0, 65_536);
        for _ in 0..1024 {
            records.push("");
        }
        for index in [1, 32_768, 65_535, 65_536, 66_558, 32_768] {
            assert_eq!(records.get(index), Some(""));
        }
        let RecordEnds::Delimited(rows) = &records.ends else {
            panic!("expected delimited records");
        };
        assert_eq!(rows.pages.len(), 2);
        assert!(rows.offsets.get().is_none());
        records.push("nonempty");
        records.push("");
        assert_eq!(records.get(65_535), Some(""));
        assert_eq!(records.get(66_560), Some("nonempty"));
    }

    #[test]
    fn delimited_offsets_survive_lossy_edges_and_rebuild_after_append() {
        let mut rows = PackedRecords::new(b'\n', true);
        assert_eq!(rows.push_lossy(b"\xff", 3), Some(3));
        rows.push_block("two\nthree\n", b'\n', 2);
        assert_eq!(rows.get(0), Some("�"));
        assert_eq!(rows.get(1), Some("two"));
        rows.push_block("\nfour\n", b'\n', 2);
        assert_eq!(rows.get(3), Some(""));
        assert_eq!(rows.push_lossy(b"\xff", 2), None);
        assert_eq!(rows.get(4), Some("four"));
        assert_eq!(rows.push_lossy(b"\xff", 3), Some(3));
        assert_eq!(rows.get(5), Some("�"));
        assert!(rows.values().eq(["�", "two", "three", "", "four", "�"]));
    }

    #[test]
    fn retained_delimiters_share_the_text_without_hiding_the_last_byte() {
        let mut records = PackedRecords::new(b':', false);
        records.push("snow:");
        records.push_block("::雪:", b':', 3);
        assert_eq!(records.push_lossy(b"\xff:", 4), Some(4));
        let mut array = IndexedArray::from_records(records);
        assert_eq!(array.get(0), Some("snow:"));
        assert_eq!(array.get(2), Some(":"));
        assert_eq!(array.get(4), Some("�:"));
        let RecordEnds::Delimited(rows) = &array.records.as_ref().unwrap().ends else {
            panic!("retained delimiters are recoverable");
        };
        assert!(rows.offsets.get().is_none());
        assert_eq!(
            array.joined_records(b"").unwrap().bytes,
            "snow:::雪:�:".as_bytes()
        );
        // A printf suffix is extra text in this mode, never a replacement.
        assert!(array.joined_records(b":").is_none());
        assert!(array.joined_records(b"\0").is_none());
        assert!(array.string_values().eq(["snow:", ":", ":", "雪:", "�:"]));
        let copy = array.clone();
        array.set(4, "changed".into());
        assert_eq!(copy.get(4), Some("�:"));
        assert_eq!(array.get(4), Some("changed"));
        assert_eq!(array.get(3), Some("雪:"));
    }

    #[test]
    fn retained_final_record_does_not_force_offsets() {
        for tail in ["", "partial", "雪"] {
            let mut records = PackedRecords::new(b'\n', false);
            let block = "\n".repeat(65_536);
            records.push_block(&block, b'\n', block.len());
            records.push("a\n");
            records.push(tail);
            // An empty truncated value can make the total record count
            // equal to the text length without all records being empty.
            assert_eq!(records.get(65_536), Some("a\n"));
            assert_eq!(records.get(65_537), Some(tail));
            let array = IndexedArray::from_records(records);
            assert_eq!(
                array.joined_records(b"").unwrap().bytes,
                format!("{block}a\n{tail}").as_bytes()
            );
            let RecordEnds::Delimited(rows) = &array.records.as_ref().unwrap().ends else {
                panic!("the retained tail has an implicit end");
            };
            assert!(rows.offsets.get().is_none());
            assert!(array.string_values().rev().take(3).eq([tail, "a\n", "\n"]));
        }
    }

    #[test]
    fn truncated_records_keep_offset_growth_bounded() {
        // The NUL-truncated value is followed by another record. Growing
        // directly from 5,121 would double to 10,242 rather than 8,192.
        for indexed in [false, true] {
            let mut records = PackedRecords::new(b'\n', false);
            records.push_block(&"\n".repeat(5_120), b'\n', 5_120);
            if indexed {
                assert_eq!(records.offsets().len(), 5_120);
            }
            records.push("x");
            if indexed {
                assert_eq!(records.offsets().len(), 5_121);
            }
            records.push("\n");
            let RecordEnds::Explicit(ends) = &records.ends else {
                panic!("a truncated record requires offsets");
            };
            assert_eq!(ends.capacity(), 8_192);
            assert_eq!(records.get(5_120), Some("x"));
            assert_eq!(records.get(5_121), Some("\n"));
        }
    }

    #[test]
    fn retained_empty_and_unterminated_records_keep_distinct_offsets() {
        for tail in ["", "partial"] {
            let mut records = PackedRecords::new(b'\n', false);
            records.push_block(&"\n".repeat(65_536), b'\n', 65_536);
            assert_eq!(records.get(1234), Some("\n"));
            records.push("a\n");
            records.push(tail);
            records.push_block("\nlast\n", b'\n', 2);
            assert_eq!(records.len(), 65_540);
            assert_eq!(records.get(65_535), Some("\n"));
            assert_eq!(records.get(65_536), Some("a\n"));
            assert_eq!(records.get(65_537), Some(tail));
            assert_eq!(records.get(65_538), Some("\n"));
            assert_eq!(records.get(65_539), Some("last\n"));
        }
    }

    #[test]
    fn records_without_recoverable_boundaries_keep_explicit_offsets() {
        // A NUL can truncate an untrimmed record before its delimiter.
        for (byte, trim) in [(b'\n', false), (0xc3, true)] {
            let mut rows = PackedRecords::new(byte, trim);
            rows.push("a");
            rows.push("");
            rows.push("b");
            assert!(matches!(rows.ends, RecordEnds::Explicit(_)));
            assert!(rows.values().eq(["a", "", "b"]));
        }
    }

    #[test]
    fn packed_separators_are_visible_only_to_matching_output() {
        let mut rows = PackedRecords::new(b':', true);
        rows.push_block("雪::two:", b':', 3);
        assert_eq!(rows.push_lossy(b"\xff", 3), Some(3));
        rows.push("last");
        let mut array = IndexedArray::from_records(rows);
        assert!(array.string_values().eq(["雪", "", "two", "�", "last"]));
        assert_eq!(
            array.joined_records(b":"),
            Some(JoinedRecords {
                bytes: "雪::two:�:last:".as_bytes(),
                replace: None
            })
        );
        assert_eq!(
            array.joined_records(b"\0").unwrap().replace,
            Some((b':', 0))
        );
        assert!(array.joined_records(b"").is_none());
        assert!(array.joined_records(b"::").is_none());
        assert!(array.records.as_ref().unwrap().owned.get().is_none());

        let original = array.clone();
        assert_eq!(array.remove(1).as_deref(), Some(""));
        assert!(array.joined_records(b":").is_none());
        assert!(array.string_values().eq(["雪", "two", "�", "last"]));
        assert_eq!(
            original.joined_records(b":"),
            Some(JoinedRecords {
                bytes: "雪::two:�:last:".as_bytes(),
                replace: None
            })
        );
    }

    #[test]
    fn printf_updates_last_argument_without_unpacking_all_records() {
        let mut shell = state();
        let mut records = PackedRecords::default();
        // Enough arguments to take the array path without writing bytes.
        for _ in 0..16 {
            records.push("");
        }
        let array = IndexedArray::from_records(records);
        let packed = array.records.clone().unwrap();
        shell.globals.insert(
            "rows".into(),
            Variable {
                attrs: VarAttrs::ARRAY,
                value: VarValue::Indexed(array),
            },
        );
        shell.call_stack.set_last_argument("sentinel");
        let program = crate::parser::parse(r#"printf '%s' "${rows[@]}""#).unwrap();
        assert_eq!(crate::executor::execute_program(&program, &mut shell), 0);
        assert_eq!(shell.get_var("_"), Some(""));
        assert!(packed.owned.get().is_none());
    }

    #[test]
    fn packed_records_preserve_empty_values_and_unpack_only_on_edit() {
        let values = ["", "雪", "", "x\\y\n", ""];
        let mut records = PackedRecords::default();
        for value in values {
            records.push(value);
        }
        let mut array = IndexedArray::from_records(records);
        let mut copy = array.clone();
        assert!(array.string_values().eq(values));
        assert!(array.indices().rev().eq((0..5).rev()));
        assert_eq!(array.get(1), Some("雪"));
        assert_eq!(array.get(-1), None);
        assert_eq!(array.resolve(-1), Some(4));
        assert_eq!(array.next_index(), Some(5));
        assert_eq!(
            array,
            IndexedArray::from_values(values.map(str::to_owned).to_vec())
        );
        assert_eq!(array.remove(i64::MAX), None);
        assert_eq!(array.remove(-1), None);
        assert!(array.records.as_ref().unwrap().owned.get().is_none());

        copy.set(i64::MAX, "tail".into());
        copy.set(0, "changed".into());
        assert_eq!(copy.remove(1).as_deref(), Some("雪"));
        assert!(copy.indices().eq([0, 2, 3, 4, i64::MAX]));
        assert!(copy
            .string_values()
            .rev()
            .eq(["tail", "", "x\\y\n", "", "changed"]));
        assert!(array.values().map(String::as_str).eq(values));
        assert_eq!(array.remove(4).as_deref(), Some(""));
        array.set(4, "last".into());
        assert!(array.is_dense());
        assert_eq!(array.get(4), Some("last"));
    }

    #[test]
    fn indexed_array_order_and_holes_match_an_ordered_map() {
        let mut array = IndexedArray::new();
        let mut reference = BTreeMap::new();
        for i in 0..128 {
            array.set(i, i.to_string());
            reference.insert(i, i.to_string());
        }
        assert!(array.sparse.is_empty());
        for index in [126, 125, 126, 127] {
            assert_eq!(array.remove(index), reference.remove(&index));
        }
        assert_eq!(array.max_index(), Some(124));
        assert!(array.is_dense());

        let mut seed = 41u64;
        for step in 0..2000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let index = match step % 113 {
                0 => i64::MAX,
                1 => i64::MIN,
                2 => -1,
                _ => (seed >> 32) as i64 % 200,
            };
            if seed & 2 != 0 {
                array.set(index, step.to_string());
                reference.insert(index, step.to_string());
            } else {
                assert_eq!(array.remove(index), reference.remove(&index));
            }
            assert_eq!(array.get(index), reference.get(&index).map(String::as_str));
            assert_eq!(array.max_index(), reference.keys().next_back().copied());
            assert_eq!(array.len(), reference.len());
            assert!(array.iter().eq(reference.iter().map(|(&i, v)| (i, v))));
            assert!(array.indices().rev().eq(reference.keys().rev().copied()));
            assert!(array.values().rev().eq(reference.values().rev()));
            assert_eq!(
                array.is_dense(),
                reference.keys().copied().eq(0..reference.len() as i64)
            );
        }
    }

    #[test]
    fn mostly_deleted_arrays_release_slots_and_keep_their_remaining_keys() {
        let mut array = IndexedArray::from_values((0..8192).map(|i| i.to_string()).collect());
        array.set(i64::MAX, "tail".into());
        for i in 0..8100 {
            assert_eq!(array.remove(i), Some(i.to_string()));
        }
        assert_eq!(array.slots.capacity(), 0);
        assert_eq!(array.len(), 93);
        assert!(array.indices().eq((8100..8192).chain([i64::MAX])));
        assert_eq!(array.get(8191), Some("8191"));
        assert_eq!(array.get(i64::MAX), Some("tail"));
    }

    #[test]
    fn indexed_array_equality_ignores_construction_order() {
        let dense = IndexedArray::from_values(vec!["a".into(), "b".into(), "c".into()]);
        let mut mixed = IndexedArray::new();
        mixed.set(0, "a".into());
        mixed.set(2, "c".into());
        mixed.set(1, "b".into());
        assert!(mixed.is_dense());
        assert_eq!(mixed, dense);
        mixed.set(i64::MAX, "last".into());
        assert_eq!(mixed.resolve(-1), Some(i64::MAX));
        assert_eq!(mixed.resolve(i64::MIN), Some(0));
        assert_eq!(mixed.next_index(), None);
        assert_eq!(mixed.slots.len(), 1);
        assert_ne!(mixed, dense);
        mixed.remove(i64::MAX);
        assert_eq!(mixed, dense);
    }

    #[test]
    fn indexed_array_resolves_negative_subscripts_from_the_end() {
        let mut a = IndexedArray::new();
        a.set(2, "x".into());
        a.set(5, "y".into());
        assert_eq!(a.resolve(-1), Some(5));
        assert_eq!(a.resolve(-6), Some(0));
        assert_eq!(a.resolve(-7), None);
        assert_eq!(a.next_index(), Some(6));
        assert!(!a.is_dense());
    }

    #[test]
    fn assoc_listing_matches_bash_hash_order() {
        // Verified against bash 5.2: declare -A m=([b]=2 [a]=1 [c]=3 [zz]=1
        // [hello]=2); echo ${!m[@]}  →  hello c b a zz
        let mut m = AssocArray::new();
        for k in ["b", "a", "c", "zz", "hello"] {
            m.insert(k.into(), "v".into());
        }
        assert_eq!(m.keys(), vec!["hello", "c", "b", "a", "zz"]);
        // Replacing a value keeps the key's place.
        m.insert("b".into(), "new".into());
        assert_eq!(m.keys(), vec!["hello", "c", "b", "a", "zz"]);
    }

    #[test]
    fn random_sequence_matches_bash_for_a_seed() {
        // bash 5.2: RANDOM=42; echo $RANDOM $RANDOM $RANDOM  →  17772 26794 1435
        let vars = DynamicVars::new();
        vars.seed_random(42);
        let got: Vec<u32> = (0..3).map(|_| vars.random()).collect();
        assert_eq!(got, vec![17772, 26794, 1435]);
    }

    fn state() -> ShellState {
        ShellState::new(false)
    }

    #[test]
    fn pipestatus_replaces_sparse_or_edited_values_and_reuses_dense_ones() {
        let mut state = state();
        let statuses = |shell: &ShellState| match &shell.globals["PIPESTATUS"].value {
            VarValue::Indexed(array) => array.clone(),
            _ => panic!("expected an indexed PIPESTATUS"),
        };
        state.set_pipeline_statuses(&[0, 1, 55]);
        let mut edited = statuses(&state);
        edited.set(0, "wrong".into());
        state.globals.get_mut("PIPESTATUS").unwrap().value = VarValue::Indexed(edited);
        state.set_pipeline_statuses(&[0, 1, 55]);
        assert_eq!(statuses(&state).get(0), Some("0"));
        state.set_pipeline_statuses(&[130, 0, 1]);
        assert_eq!(state.pipestatus, [130, 0, 1]);
        assert_eq!(statuses(&state).get(2), Some("1"));
        let mut sparse = IndexedArray::new();
        sparse.set(12, "edited".into());
        state.globals.get_mut("PIPESTATUS").unwrap().value = VarValue::Indexed(sparse);
        state.set_pipeline_statuses(&[7]);
        assert_eq!(state.pipestatus, [7]);
        assert_eq!(
            statuses(&state),
            IndexedArray::from_values(vec!["7".into()])
        );
    }

    #[test]
    fn printf_bytes_belong_to_the_actual_binding_not_its_text() {
        let mut state = state();
        let name = "jsh_byte_target";
        let alias = "jsh_byte_ref";
        let replacement = "\u{fffd}";
        state.set_var(alias, name);
        state.set_attrs(alias, VarAttrs::NAMEREF, VarAttrs::NONE);
        state.set_var(alias, replacement);
        state.preserve_printf_bytes(alias, replacement, b"\xff");
        assert_eq!(state.raw_scalar_bytes(alias), Some(&b"\xff"[..]));
        assert_eq!(state.raw_scalar_bytes(name), Some(&b"\xff"[..]));
        assert_eq!(state.get_var(alias), Some(replacement));

        state.push_local_scope();
        state.declare_local(name).unwrap();
        state.set_var(name, replacement);
        assert_eq!(state.raw_scalar_bytes(alias), None);
        state.preserve_printf_bytes(name, replacement, b"\xe4");
        assert_eq!(state.raw_scalar_bytes(alias), Some(&b"\xe4"[..]));
        state.pop_local_scope();
        assert_eq!(state.raw_scalar_bytes(alias), Some(&b"\xff"[..]));
        state.set_var(alias, replacement);
        assert_eq!(state.raw_scalar_bytes(name), None);
    }

    #[test]
    fn printf_bytes_skip_attribute_conversions_and_inapplicable_values() {
        let mut state = state();
        let name = "jsh_byte_converted";
        state.set_attrs(name, VarAttrs::UPPER, VarAttrs::NONE);
        state.set_var(name, "a\u{fffd}");
        state.preserve_printf_bytes(name, "a\u{fffd}", b"a\xff");
        assert_eq!(state.get_var(name), Some("A\u{fffd}"));
        assert_eq!(state.raw_scalar_bytes(name), None);
        state.set_attrs(name, VarAttrs::NONE, VarAttrs::UPPER);
        for bytes in [&b"A\0\xff"[..], "A\u{fffd}".as_bytes()] {
            state.preserve_printf_bytes(name, "A\u{fffd}", bytes);
            assert_eq!(state.raw_scalar_bytes(name), None);
        }
    }

    #[test]
    fn assignment_in_a_function_creates_a_global() {
        let mut state = state();
        state.push_local_scope();
        state.set_var("jsh_scope_new", "1");
        state.pop_local_scope();
        assert_eq!(state.get_var("jsh_scope_new"), Some("1"));
    }

    #[test]
    fn assignment_updates_the_nearest_scope_holding_the_name() {
        let mut state = state();
        state.set_var("jsh_scope_x", "global");
        state.push_local_scope();
        state.declare_local("jsh_scope_x").unwrap();
        state.set_var("jsh_scope_x", "outer-local");
        // A callee without its own local assigns the caller's.
        state.push_local_scope();
        state.set_var("jsh_scope_x", "from-callee");
        state.pop_local_scope();
        assert_eq!(state.get_var("jsh_scope_x"), Some("from-callee"));
        state.pop_local_scope();
        assert_eq!(state.get_var("jsh_scope_x"), Some("global"));
    }

    #[test]
    fn unset_keeps_an_own_local_declared_but_removes_a_callers() {
        let mut state = state();
        state.set_var("jsh_scope_u", "global");
        state.push_local_scope();
        state.declare_local("jsh_scope_u").unwrap();
        state.set_var("jsh_scope_u", "local");
        state.unset_var("jsh_scope_u");
        // Still shadowing the global, as an unset local.
        assert_eq!(state.get_var("jsh_scope_u"), None);
        state.set_var("jsh_scope_u", "again");
        state.push_local_scope();
        state.unset_var("jsh_scope_u");
        // The caller's local is gone: the global shows through.
        assert_eq!(state.get_var("jsh_scope_u"), Some("global"));
        state.pop_local_scope();
        state.pop_local_scope();
        assert_eq!(state.get_var("jsh_scope_u"), Some("global"));
    }

    #[test]
    fn temporary_scope_holds_prefix_assignments_for_one_command() {
        let mut state = state();
        state.set_var("jsh_scope_t", "before");
        state.push_temp_scope();
        assert!(state.set_temp_var("jsh_scope_t", "during"));
        assert_eq!(state.exported_value("jsh_scope_t"), Some("during"));
        // `local` inside the command's function goes beneath it, so the
        // temporary scope alone does not count as a function.
        assert!(!state.in_function());
        state.pop_local_scope();
        assert_eq!(state.get_var("jsh_scope_t"), Some("before"));
        assert_eq!(state.exported_value("jsh_scope_t"), None);
    }

    #[test]
    fn readonly_refusal_is_recorded_for_the_executor() {
        let mut state = state();
        state.set_var("jsh_ro", "1");
        state.set_attrs("jsh_ro", VarAttrs::READONLY, VarAttrs::NONE);
        state.assignment_failed = false;
        state.set_var("jsh_ro", "2");
        assert!(state.take_assignment_failure());
        assert!(!state.take_assignment_failure(), "taking clears the flag");
        assert_eq!(state.get_var("jsh_ro"), Some("1"));
        assert!(state.unset_variable("jsh_ro").is_err());
    }

    #[test]
    fn namerefs_assign_through_and_detect_cycles() {
        let mut state = state();
        state.set_var("jsh_target", "old");
        state.set_var("jsh_ref", "jsh_target");
        state.set_attrs("jsh_ref", VarAttrs::NAMEREF, VarAttrs::NONE);
        state.set_var("jsh_ref", "new");
        assert_eq!(state.get_var("jsh_target"), Some("new"));
        state.set_var("jsh_loop_a", "jsh_loop_b");
        state.set_var("jsh_loop_b", "jsh_loop_a");
        state.set_attrs("jsh_loop_a", VarAttrs::NAMEREF, VarAttrs::NONE);
        state.set_attrs("jsh_loop_b", VarAttrs::NAMEREF, VarAttrs::NONE);
        assert!(state.resolve_nameref("jsh_loop_a").is_err());
        assert_eq!(state.get_var("jsh_loop_a"), None);
    }

    #[test]
    fn sparse_arrays_keep_holes_and_append_after_the_last_index() {
        let mut state = state();
        state.set_array("jsh_arr", vec!["a".into(), "b".into(), "c".into()]);
        state.unset_element("jsh_arr", "1").unwrap();
        state.append_array("jsh_arr", vec!["d".into()]);
        assert_eq!(state.array_keys("jsh_arr"), vec!["0", "2", "3"]);
        assert_eq!(
            state.get_array_element("jsh_arr", "-1").as_deref(),
            Some("d")
        );
        assert_eq!(state.array_length("jsh_arr"), 3);
    }

    #[test]
    fn assoc_listing_survives_table_growth_like_bash() {
        // bash 5.2: declare -A m; for i in {1..3000}; do m[k$i]=1; done;
        // echo "${!m[@]}" | tr ' ' '\n' | head -3  →  k1698 k1699 k1696
        let mut m = AssocArray::new();
        for i in 1..=3000 {
            m.insert(format!("k{i}"), "1".into());
        }
        assert_eq!(&m.keys()[..3], ["k1698", "k1699", "k1696"]);
    }

    #[test]
    fn quoting_follows_bash() {
        assert_eq!(double_quote_value("a\"b$c`d\\e"), "\"a\\\"b\\$c\\`d\\\\e\"");
        assert_eq!(double_quote_value("tab\there"), "$'tab\\there'");
        assert_eq!(single_quote_value("it's"), "'it'\\''s'");
        assert_eq!(quote_assoc_key("b c"), "\"b c\"");
        assert_eq!(quote_assoc_key("a"), "a");
        assert_eq!(VarAttrs::from_letters("xri").unwrap().letters(), "irx");
    }
}
