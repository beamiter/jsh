/// History management: file I/O, in-memory ring, search.
/// Supports timestamped entries for rich Ctrl+R panel display.
use nix::fcntl::{Flock, FlockArg};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const HISTORY_RECORD_VERSION: u32 = 1;
/// A command is useful only while it remains reviewable and cheaply
/// serializable. This includes the JSONL newline so readers and writers agree
/// exactly at the boundary.
const MAX_HISTORY_RECORD_BYTES: usize = 1024 * 1024;
/// Bound startup and merge memory even if a local file is malformed or was
/// produced by an older, unbounded build.
const MAX_HISTORY_FILE_BYTES: usize = 32 * 1024 * 1024;
const MAX_HISTORY_ENTRIES: usize = 100_000;
const MAX_HISTORY_CWD_BYTES: usize = 64 * 1024;
const MAX_FUZZY_RESULTS: usize = 20;
// Bound the cost of retaining one previous search on each keystroke.
const MAX_SAVED_CANDIDATES: usize = 4096;
const MAX_SAVED_QUERY_CHARS: usize = 1024;
const HISTORY_LOCK_TIMEOUT: Duration = Duration::from_secs(2);
const HISTORY_LOCK_RETRY: Duration = Duration::from_millis(10);
const SAFE_FILE_OPEN_FLAGS: i32 =
    nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK | nix::libc::O_CLOEXEC;
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);
/// One hint per process, however many `History` instances get built.
static LEGACY_HISTORY_HINT_SHOWN: AtomicBool = AtomicBool::new(false);
static HISTORY_IO_WARNING_SHOWN: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct HistoryEntry {
    pub command: String,
    pub timestamp: u64,
    pub cwd: Option<String>,
}

/// On-disk JSONL envelope. Keeping a format marker separate from
/// `HistoryEntry` lets us distinguish new records from legacy commands that
/// happen to contain JSON.
#[derive(Deserialize)]
struct HistoryRecord {
    /// The field was named `rsh_history_version` before the 0.2.0 rename. The
    /// alias is what makes a pre-rename history file readable at all: without
    /// it the record fails to deserialize, falls through to the legacy
    /// tab-separated branch, and each JSON line is stored as if the whole line
    /// were the command the user typed.
    #[serde(alias = "rsh_history_version")]
    jsh_history_version: u32,
    command: String,
    timestamp: u64,
    cwd: Option<String>,
}

#[derive(Serialize)]
struct HistoryRecordRef<'a> {
    jsh_history_version: u32,
    command: &'a str,
    timestamp: u64,
    cwd: Option<&'a str>,
}

struct StoredHistoryEntry {
    entry: HistoryEntry,
    encoded_size: usize,
    original_line: Option<Box<str>>,
}

impl StoredHistoryEntry {
    fn new(entry: HistoryEntry, encoded_size: usize) -> Self {
        Self {
            entry,
            encoded_size,
            original_line: None,
        }
    }

    fn from_line(entry: HistoryEntry, line: &str) -> io::Result<Self> {
        let encoded_size = History::format_entry(&entry)?.len() + 1;
        if encoded_size <= MAX_HISTORY_RECORD_BYTES {
            return Ok(Self::new(entry, encoded_size));
        }
        // An older record can fit on disk while its canonical JSON spelling
        // exceeds the limit. Preserve that readable record when rewriting.
        Ok(Self {
            entry,
            encoded_size: line.len() + 1,
            original_line: Some(line.into()),
        })
    }

    fn write_to(&self, file: &mut impl Write) -> io::Result<()> {
        if let Some(line) = &self.original_line {
            file.write_all(line.as_bytes())?;
            file.write_all(b"\n")
        } else {
            file.write_all(&encode_entry(&self.entry)?)
        }
    }
}

// A compact rejection filter for prefix and successor searches. Reading one
// word per command avoids chasing command and cwd strings on every keystroke.
// Trim only for this filter so the same keys can serve command-chain learning.
// The caller still compares the original command, including leading whitespace.
fn prefix_key(command: &str) -> u64 {
    let bytes = command.trim_start().as_bytes();
    let mut key = [0; 8];
    let len = bytes.len().min(key.len());
    key[..len].copy_from_slice(&bytes[..len]);
    u64::from_le_bytes(key)
}

/// Keep the original quoting for history expansion, Alt-. and Tab previews.
/// Scan token spans once, with no variable, glob or command expansion.
#[derive(Default)]
pub(crate) struct HistoryWords<'a> {
    pub(crate) first_argument: Option<&'a str>,
    pub(crate) last: Option<&'a str>,
}

impl<'a> HistoryWords<'a> {
    pub(crate) fn parse(command: &'a str) -> Self {
        use crate::parser::lexer::{Lexer, Token};

        let mut lexer = Lexer::new(command);
        let mut words = Self::default();
        loop {
            let token = lexer.next_token();
            match token.token {
                Token::Eof => return words,
                Token::Word(_) | Token::LBrace | Token::RBrace => {
                    let word = &command[token.span.0..token.span.1];
                    if words.last.is_some() && words.first_argument.is_none() {
                        words.first_argument = Some(word);
                    }
                    words.last = Some(word);
                }
                _ => {}
            }
        }
    }
}

pub struct History {
    entries: VecDeque<StoredHistoryEntry>,
    // Lazy so that history file readers and short-lived shells pay no cost.
    prefix_keys: OnceLock<VecDeque<u64>>,
    // Failed writes always form a suffix. Only the file-lock holder can
    // retire it from save(&self), so concurrent saves cannot replay it.
    pending: AtomicUsize,
    // Sum of the retained records' encoded sizes, including their newlines.
    encoded_bytes: usize,
    max_size: usize,
    file_path: PathBuf,
    position: usize,
}

pub(crate) type HistoryMatch = (String, Vec<usize>, u64, Option<String>);

/// Lives only while the editor has the search panel open and the history ring
/// cannot change. Keep every matching position, including those outside the
/// visible top 20. A low-ranked command can win after another keystroke.
#[derive(Default)]
pub(crate) struct HistorySearch {
    query: Vec<char>,
    candidates: Vec<(usize, FuzzyProgress)>,
    saved_query: Vec<char>,
    saved_candidates: Vec<(usize, FuzzyProgress)>,
}

impl HistorySearch {
    pub(crate) fn refresh(&mut self, history: &History, query: &str) -> Vec<HistoryMatch> {
        let lower: Vec<char> = query.to_lowercase().chars().collect();
        if lower.is_empty() {
            self.query.clear();
            self.candidates.clear();
            self.saved_query.clear();
            self.saved_candidates.clear();
            let mut seen = std::collections::HashSet::new();
            return history
                .iter()
                .rev()
                .filter(|entry| seen.insert(&entry.command))
                .take(MAX_FUZZY_RESULTS)
                .map(|entry| {
                    (
                        entry.command.clone(),
                        Vec::new(),
                        entry.timestamp,
                        entry.cwd.clone(),
                    )
                })
                .collect();
        }

        // A subsequence miss stays a miss on extension. Compare the actual
        // lowercase forms because an appended letter can change a final ς.
        let prefix = if !self.query.is_empty() && lower.starts_with(&self.query) {
            // Keep the last successful prefix through a run of typos. Include
            // hidden matches so correcting the suffix can promote any row.
            if lower.len() > self.query.len()
                && self.query.len() <= MAX_SAVED_QUERY_CHARS
                && (1..=MAX_SAVED_CANDIDATES).contains(&self.candidates.len())
                && self.saved_query != self.query
            {
                self.saved_query.clone_from(&self.query);
                self.saved_candidates.clone_from(&self.candidates);
            }
            self.query.len()
        } else if !self.saved_query.is_empty() && lower.starts_with(&self.saved_query) {
            self.candidates.clone_from(&self.saved_candidates);
            self.saved_query.len()
        } else {
            0
        };
        self.query = lower;
        history.fuzzy_results(&self.query, prefix, Some(&mut self.candidates))
    }
}

impl History {
    pub fn new(max_size: usize) -> Self {
        // The pre-rename ~/.rsh_history has to be in place before the first
        // read, or an interactive shell starts with an empty history panel and
        // the user assumes the data is gone.
        crate::config::migrate_legacy_rsh_data();

        let home = dirs::home_dir().unwrap_or_else(|| {
            // A shared /tmp parent is intentionally rejected by the directory
            // ownership check. Use a per-user fallback namespace instead.
            // SAFETY: geteuid has no preconditions and only reads process state.
            let uid = unsafe { nix::libc::geteuid() };
            std::env::temp_dir().join(format!("jsh-{uid}"))
        });
        let file_path = home.join(".jsh_history");

        let history = Self::new_with_path(max_size, file_path);
        history.warn_about_unimported_legacy_history(&home);
        history
    }

    /// Load decoded entries from the default history file. This is the
    /// compatibility boundary for non-editor consumers such as the `history`
    /// builtin and command completion; callers never need to understand the
    /// JSONL or legacy on-disk formats.
    pub fn load_default_entries(max_size: usize) -> Vec<HistoryEntry> {
        Self::new(max_size)
            .entries
            .into_iter()
            .map(|stored| stored.entry)
            .collect()
    }

    /// Tell the user, once, when a pre-rename history file was left behind.
    ///
    /// The automatic migration only ever copies into a path that does not
    /// exist yet, because it must never clobber newer data. That leaves one
    /// case uncovered: a user who already started the renamed binary has a
    /// small fresh ~/.jsh_history, so their full ~/.rsh_history will never be
    /// read by anything. Detecting that is read-only — importing stays the
    /// user's decision, since merging two histories is not something to do
    /// behind their back.
    fn warn_about_unimported_legacy_history(&self, home: &Path) {
        if LEGACY_HISTORY_HINT_SHOWN.swap(true, Ordering::SeqCst) {
            return;
        }
        // A hint is for a human at a terminal. Scripts compare stderr.
        if !io::stderr().is_terminal() {
            return;
        }
        let legacy_path = crate::config::legacy_history_path(home);
        let Ok(legacy_entries) = read_entries(&legacy_path, MAX_HISTORY_ENTRIES) else {
            return;
        };
        // The newest legacy record is the one that survives history trimming,
        // so its presence is a reliable "already imported" marker.
        let Some(newest) = legacy_entries
            .iter()
            .max_by_key(|stored| stored.entry.timestamp)
        else {
            return;
        };
        if self.iter().any(|entry| *entry == newest.entry) {
            return;
        }
        // `Path`'s Debug representation quotes and escapes arbitrary bytes.
        // Do not print a copy/paste shell command here: even correct-looking
        // paths may contain whitespace, control bytes, or shell metacharacters.
        eprintln!(
            "jsh: {legacy_path:?} holds {} command(s) from before the rsh->jsh rename, and {:?} already existed, so they were not imported automatically.",
            legacy_entries.len(),
            self.file_path
        );
        eprintln!(
            "jsh: review {legacy_path:?} and append it to {:?} manually if desired.",
            self.file_path
        );
    }

    fn new_with_path(max_size: usize, file_path: PathBuf) -> Self {
        let mut h = History {
            entries: VecDeque::new(),
            prefix_keys: OnceLock::new(),
            pending: AtomicUsize::new(0),
            encoded_bytes: 0,
            max_size: max_size.min(MAX_HISTORY_ENTRIES),
            file_path,
            position: 0,
        };
        h.load();
        h
    }

    /// Build a sibling-module test fixture without reading or appending to the
    /// user's real `~/.jsh_history`.
    #[cfg(test)]
    pub(crate) fn new_for_test(max_size: usize, file_path: PathBuf) -> Self {
        Self::new_with_path(max_size, file_path)
    }

    fn load(&mut self) {
        self.prefix_keys.take();
        // Updated jsh processes coordinate through a stable sidecar lock.
        // Atomic rewrites already protect readers from torn files; the lock
        // additionally keeps us from racing an append at startup.
        if matches!(
            fs::symlink_metadata(&self.file_path),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        ) {
            self.entries.clear();
            self.encoded_bytes = 0;
            self.position = 0;
            return;
        }
        self.entries = match lock_history_file(&self.file_path) {
            Ok(_lock) => match read_entries_or_empty(&self.file_path, self.max_size) {
                Ok(entries) => entries,
                Err(error) => {
                    warn_history_io("load", &self.file_path, &error);
                    VecDeque::new()
                }
            },
            Err(error) => {
                warn_history_io("lock", &self.file_path, &error);
                VecDeque::new()
            }
        };
        self.encoded_bytes = trim_to_storage_limits(&mut self.entries, self.max_size);
        self.position = self.entries.len();
    }

    fn parse_line(line: &str) -> Option<HistoryEntry> {
        if line.is_empty() {
            return None;
        }

        if let Ok(record) = serde_json::from_str::<HistoryRecord>(line) {
            return (record.jsh_history_version == HISTORY_RECORD_VERSION)
                .then_some(HistoryEntry {
                    command: record.command,
                    timestamp: record.timestamp,
                    cwd: record.cwd,
                })
                .and_then(normalize_history_entry);
        }

        // Legacy format: "timestamp\tcwd\tcommand" or a plain command.
        let parts: Vec<&str> = line.splitn(3, '\t').collect();
        if parts.len() == 3 {
            if let Ok(ts) = parts[0].parse::<u64>() {
                let cwd = if parts[1].is_empty() {
                    None
                } else {
                    Some(parts[1].to_string())
                };
                return normalize_history_entry(HistoryEntry {
                    command: parts[2].to_string(),
                    timestamp: ts,
                    cwd,
                });
            }
        }
        normalize_history_entry(HistoryEntry {
            command: line.to_string(),
            timestamp: 0,
            cwd: None,
        })
    }

    fn format_entry(entry: &HistoryEntry) -> io::Result<String> {
        serde_json::to_string(&HistoryRecordRef {
            jsh_history_version: HISTORY_RECORD_VERSION,
            command: &entry.command,
            timestamp: entry.timestamp,
            cwd: entry.cwd.as_deref(),
        })
        .map_err(io::Error::other)
    }

    pub fn save(&self) {
        if let Err(error) = self.save_inner() {
            warn_history_io("save", &self.file_path, &error);
        }
    }

    fn save_inner(&self) -> io::Result<()> {
        if self.max_size == 0 {
            return Ok(());
        }
        let _lock = lock_history_file(&self.file_path)?;

        // Successfully appended and loaded rows already went through the
        // shared file. A peer may since have pruned them. Replaying a stale
        // snapshot can evict newer commands with the same second timestamp.
        let first = self.entries.len() - self.pending.load(Ordering::Relaxed);
        let pending = self
            .entries
            .range(first..)
            .map(|stored| StoredHistoryEntry::new(stored.entry.clone(), stored.encoded_size));
        compact_history(&self.file_path, self.max_size, pending)?;
        self.pending.store(0, Ordering::Relaxed);
        Ok(())
    }

    pub fn add(&mut self, entry: &str) {
        self.add_with_cwd(entry, None);
    }

    pub fn add_with_cwd(&mut self, entry: &str, cwd: Option<&str>) {
        if self.max_size == 0 {
            return;
        }
        let command = entry.trim();
        if command.is_empty() || self.last() == Some(command) {
            return;
        }

        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let Some(he) = normalize_history_entry(HistoryEntry {
            command: command.to_string(),
            timestamp,
            cwd: cwd.map(|s| s.to_string()),
        }) else {
            warn_history_io(
                "append",
                &self.file_path,
                &io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "history command contains terminal-ambiguous text",
                ),
            );
            return;
        };
        // Never retain a command in memory that this same build refuses to
        // persist: history expansion must not expose a truncated surrogate.
        let record = match encode_entry(&he) {
            Ok(record) => record,
            Err(error) => {
                warn_history_io("append", &self.file_path, &error);
                return;
            }
        };

        let stored = StoredHistoryEntry::new(he, record.len());
        let pending = *self.pending.get_mut();
        let append_result = if pending == 0 {
            let result = append_entry(&self.file_path, &stored.entry, &record, self.max_size);
            self.push(stored);
            if result.is_err() {
                *self.pending.get_mut() = 1;
            }
            result
        } else {
            // A later successful append must never pass a failed one. A
            // delayed retry could reorder commands from the same second.
            // Publish the retained suffix and new command in one rewrite.
            self.push(stored);
            *self.pending.get_mut() = (pending + 1).min(self.entries.len());
            self.save_inner()
        };

        if let Err(error) = append_result {
            warn_history_io("append", &self.file_path, &error);
        }
    }

    fn push(&mut self, stored: StoredHistoryEntry) {
        if let Some(keys) = self.prefix_keys.get_mut() {
            keys.push_back(prefix_key(&stored.entry.command));
        }
        self.encoded_bytes += stored.encoded_size;
        self.entries.push_back(stored);
        while self.entries.len() > self.max_size || self.encoded_bytes > MAX_HISTORY_FILE_BYTES {
            let oldest = self.entries.pop_front().expect("history exceeds limit");
            self.encoded_bytes -= oldest.encoded_size;
            if let Some(keys) = self.prefix_keys.get_mut() {
                keys.pop_front();
            }
        }
        self.position = self.entries.len();
    }

    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = &HistoryEntry> + Clone {
        self.entries.iter().map(|stored| &stored.entry)
    }

    pub fn last(&self) -> Option<&str> {
        self.entries
            .back()
            .map(|stored| stored.entry.command.as_str())
    }

    pub fn get(&self, index: usize) -> Option<&str> {
        self.entries
            .get(index)
            .map(|stored| stored.entry.command.as_str())
    }

    /// Interactive history references. Inserting a previous command is a
    /// single pass. Never rescan its text for further references.
    pub(crate) fn expand(&self, line: &str) -> Result<String, &'static str> {
        self.expand_with_limit(line, crate::shell::MAX_PROGRAM_BYTES)
    }

    fn expand_with_limit(&self, line: &str, limit: usize) -> Result<String, &'static str> {
        const MISSING: &str = "event not found";
        const TOO_LONG: &str = "expanded command exceeds program size limit";
        if !line.contains('!') {
            return Ok(line.to_owned());
        }

        let mut output = String::with_capacity(line.len().min(limit));
        let mut chars = line.chars().peekable();
        let mut single = false;
        let mut double = false;
        let mut words = None;
        while let Some(c) = chars.next() {
            if c == '\\' && !single {
                output.push(c);
                if let Some(escaped) = chars.next() {
                    output.push(escaped);
                }
            } else if c == '!' && !single {
                let replacement = match chars.peek().copied() {
                    Some('!') => {
                        chars.next();
                        self.last()
                    }
                    Some(selector @ ('$' | '^')) => {
                        chars.next();
                        let last = self.last().ok_or(MISSING)?;
                        let previous = words.get_or_insert_with(|| HistoryWords::parse(last));
                        if selector == '^' {
                            previous.first_argument
                        } else {
                            previous.last
                        }
                    }
                    Some('-' | '0'..='9') => {
                        let relative = chars.next_if_eq(&'-').is_some();
                        let mut n = 0usize;
                        while let Some(digit) = chars.next_if(char::is_ascii_digit) {
                            n = n
                                .checked_mul(10)
                                .and_then(|v| v.checked_add(digit as usize - '0' as usize))
                                .ok_or(MISSING)?;
                        }
                        if n == 0 || n > self.len() {
                            return Err(MISSING);
                        }
                        self.get(if relative { self.len() - n } else { n - 1 })
                    }
                    _ => Some("!"),
                }
                .ok_or(MISSING)?;
                // Bound repeated references before copying a large record.
                if replacement.len() > limit.saturating_sub(output.len()) {
                    return Err(TOO_LONG);
                }
                output.push_str(replacement);
            } else {
                if c == '\'' && !double {
                    single = !single;
                } else if c == '"' && !single {
                    double = !double;
                }
                output.push(c);
            }
            if output.len() > limit {
                return Err(TOO_LONG);
            }
        }
        Ok(output)
    }

    pub fn entries(&self) -> Vec<&str> {
        self.iter().map(|e| e.command.as_str()).collect()
    }

    /// Commands recorded in one working directory, oldest first.
    pub fn commands_in_cwd(&self, cwd: &str) -> Vec<&str> {
        self.iter()
            .filter(|e| e.cwd.as_deref() == Some(cwd))
            .map(|e| e.command.as_str())
            .collect()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn prev(&mut self) -> Option<&str> {
        self.prev_prefix("")
    }

    // A miss leaves the position on the current entry, even if we
    // skipped unrelated commands on the way to the oldest record.
    pub(crate) fn prev_prefix(&mut self, prefix: &str) -> Option<&str> {
        self.position = self
            .entries
            .range(..self.position)
            .rposition(|stored| stored.entry.command.starts_with(prefix))?;
        self.get(self.position)
    }

    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> Option<&str> {
        self.next_prefix("")
    }

    // Moving past the newest match returns to the saved draft.
    pub(crate) fn next_prefix(&mut self, prefix: &str) -> Option<&str> {
        self.position = (self.position + 1..self.entries.len())
            .find(|&i| self.entries[i].entry.command.starts_with(prefix))
            .unwrap_or(self.entries.len());
        self.get(self.position)
    }

    pub fn reset_position(&mut self) {
        self.position = self.entries.len();
    }

    /// Candidate positions only. Commands sharing the first eight bytes
    /// still need an exact prefix or command-base comparison by the caller.
    pub(crate) fn prefix_candidates(
        &self,
        prefix: &str,
    ) -> impl DoubleEndedIterator<Item = (usize, &HistoryEntry)> {
        let keys = self.prefix_keys.get_or_init(|| {
            self.iter()
                .map(|entry| prefix_key(&entry.command))
                .collect()
        });
        let key = prefix_key(prefix);
        let mut mask = [0u8; 8];
        mask[..prefix.trim_start().len().min(8)].fill(u8::MAX);
        let mask = u64::from_le_bytes(mask);
        keys.iter()
            .enumerate()
            .filter(move |(_, stored)| **stored & mask == key)
            .map(|(i, _)| (i, &self.entries[i].entry))
    }

    fn find_prefix(&self, prefix: &str, cwd: Option<&str>) -> Option<&str> {
        if prefix.is_empty() {
            return None;
        }
        // Keep common repeats cheap, including the first keystroke after
        // loading a history file. A global fallback here would hide an older
        // match in the current directory, so only return a preferred match.
        for entry in self.iter().rev().take(8) {
            if (cwd.is_none() || entry.cwd.as_deref() == cwd)
                && entry.command.len() > prefix.len()
                && entry.command.starts_with(prefix)
            {
                return Some(&entry.command);
            }
        }
        let mut fallback = None;
        for (_, entry) in self.prefix_candidates(prefix).rev() {
            let local = cwd.is_none() || entry.cwd.as_deref() == cwd;
            if !local && fallback.is_some() {
                continue;
            }
            if entry.command.len() > prefix.len() && entry.command.starts_with(prefix) {
                if local {
                    return Some(&entry.command);
                }
                fallback = Some(entry.command.as_str());
            }
        }
        fallback
    }

    pub fn search_prefix(&self, prefix: &str) -> Option<&str> {
        self.find_prefix(prefix, None)
    }

    /// Prefer a matching command previously used in the current directory,
    /// then fall back to the global history. This keeps project-specific build
    /// and deploy commands from leaking into unrelated repositories.
    pub fn search_prefix_in_cwd(&self, prefix: &str, cwd: &str) -> Option<&str> {
        self.find_prefix(prefix, Some(cwd))
    }

    pub fn search_substring(&self, query: &str) -> Vec<&str> {
        if query.is_empty() {
            return Vec::new();
        }
        self.iter()
            .rev()
            .filter(|e| e.command.contains(query))
            .map(|e| e.command.as_str())
            .collect()
    }

    /// Fuzzy search with metadata: returns (command, matched_indices, timestamp, cwd).
    pub fn search_fuzzy(&self, query: &str) -> Vec<(String, Vec<usize>)> {
        self.search_fuzzy_rich(query)
            .into_iter()
            .map(|(cmd, idx, _, _)| (cmd, idx))
            .collect()
    }

    pub fn search_fuzzy_rich(&self, query: &str) -> Vec<(String, Vec<usize>, u64, Option<String>)> {
        if query.is_empty() {
            return Vec::new();
        }
        let query_lower: Vec<char> = query.to_lowercase().chars().collect();
        self.fuzzy_results(&query_lower, 0, None)
    }

    fn fuzzy_results(
        &self,
        query: &[char],
        prefix: usize,
        candidates: Option<&mut Vec<(usize, FuzzyProgress)>>,
    ) -> Vec<HistoryMatch> {
        let mut results: Vec<(i32, &HistoryEntry)> = Vec::with_capacity(MAX_FUZZY_RESULTS);
        // For one new ASCII key, compute both cases once for all rows.
        // Pasted suffixes and Unicode commands use the general matcher.
        let key = match &query[prefix..] {
            [ch] if ch.is_ascii() => Some((*ch as u8, ch.to_ascii_uppercase() as u8)),
            _ => None,
        };
        let mut consider = |index: usize, progress: &mut FuzzyProgress| {
            let entry = &self.entries[index].entry;
            let matched = match key {
                Some((lower, upper)) if progress.is_ascii_cursor(&entry.command) => {
                    progress.advance_ascii_key(prefix, entry.command.as_bytes(), lower, upper)
                }
                _ => progress.extend(query, prefix, &entry.command, |_| {}),
            };
            if matched.is_none() {
                return false;
            }
            let score = progress.score;
            if results.len() == MAX_FUZZY_RESULTS && results[MAX_FUZZY_RESULTS - 1].0 >= score {
                return true;
            }
            // Keep newer entries first within each score. An older duplicate
            // of an evicted match cannot get past the same or higher cutoff.
            let position = results.partition_point(|(kept_score, _)| *kept_score >= score);
            if results
                .iter()
                .any(|(_, kept)| kept.command == entry.command)
            {
                return true;
            }
            if results.len() == MAX_FUZZY_RESULTS {
                results.pop();
            }
            results.insert(position, (score, entry));
            true
        };
        if let Some(rows) = candidates {
            if prefix == 0 {
                // Build the first list directly from hits. A miss never
                // needs a candidate slot or an initialized cursor.
                rows.clear();
                rows.reserve(self.len());
                for index in (0..self.len()).rev() {
                    let mut progress = FuzzyProgress::default();
                    if consider(index, &mut progress) {
                        rows.push((index, progress));
                    }
                }
            } else {
                rows.retain_mut(|(index, progress)| consider(*index, progress));
            }
        } else {
            for index in (0..self.len()).rev() {
                consider(index, &mut FuzzyProgress::default());
            }
        }

        results
            .into_iter()
            .map(|(_, entry)| {
                (
                    entry.command.clone(),
                    fuzzy_match_indices(query, &entry.command),
                    entry.timestamp,
                    entry.cwd.clone(),
                )
            })
            .collect()
    }

    pub fn format_relative_time(timestamp: u64) -> String {
        if timestamp == 0 {
            return String::new();
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let diff = now.saturating_sub(timestamp);
        if diff < 60 {
            return format!("{}s", diff);
        }
        if diff < 3600 {
            return format!("{}m", diff / 60);
        }
        if diff < 86400 {
            return format!("{}h", diff / 3600);
        }
        if diff < 604800 {
            return format!("{}d", diff / 86400);
        }
        format!("{}w", diff / 604800)
    }
}

fn warn_history_io(operation: &str, path: &Path, error: &io::Error) {
    if !HISTORY_IO_WARNING_SHOWN.swap(true, Ordering::SeqCst) {
        eprintln!(
            "jsh: history {operation} failed for {path:?}: {error}; command execution will continue"
        );
    }
}

/// History is rendered by the interactive editor and can later become an
/// executable suggestion. Preserve structural newlines, but reject terminal
/// controls and invisible/bidirectional formatting that could disguise a
/// recalled command. Unsafe cwd metadata is nonessential, so drop it instead
/// of losing an otherwise valid command.
fn normalize_history_entry(mut entry: HistoryEntry) -> Option<HistoryEntry> {
    if entry.command.trim().is_empty()
        || entry
            .command
            .chars()
            .any(|ch| ch != '\n' && crate::terminal_text::is_terminal_ambiguous(ch))
    {
        return None;
    }
    if entry.cwd.as_ref().is_some_and(|cwd| {
        cwd.len() > MAX_HISTORY_CWD_BYTES
            || cwd
                .chars()
                .any(|ch| ch != '\t' && crate::terminal_text::is_terminal_ambiguous(ch))
    }) {
        entry.cwd = None;
    }
    Some(entry)
}

fn trim_to_storage_limits(entries: &mut VecDeque<StoredHistoryEntry>, max_entries: usize) -> usize {
    let mut retained_bytes = 0usize;
    let mut kept = 0;
    for stored in entries
        .iter()
        .rev()
        .take(max_entries.min(MAX_HISTORY_ENTRIES))
    {
        if retained_bytes + stored.encoded_size > MAX_HISTORY_FILE_BYTES {
            break;
        }
        retained_bytes += stored.encoded_size;
        kept += 1;
    }
    entries.drain(..entries.len() - kept);
    retained_bytes
}

fn read_entries(path: &Path, max_entries: usize) -> io::Result<VecDeque<StoredHistoryEntry>> {
    let mut file = open_regular_file(path, true, false, false)?;
    set_private_open_file_permissions(&file)?;
    if file.metadata()?.len() > MAX_HISTORY_FILE_BYTES as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "history file exceeds size limit",
        ));
    }

    let mut bytes = Vec::new();
    (&mut file)
        .take((MAX_HISTORY_FILE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_HISTORY_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "history file grew beyond size limit while being read",
        ));
    }
    let text = std::str::from_utf8(&bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("history is not valid UTF-8: {error}"),
        )
    })?;
    let max_entries = max_entries.min(MAX_HISTORY_ENTRIES);
    let mut entries = VecDeque::with_capacity(max_entries.min(10_000));
    // Only the newest accepted records need decoding. Still validate every
    // line's size so compaction cannot silently clobber an oversized prefix.
    for line in text.lines().rev() {
        if line.len().saturating_add(1) > MAX_HISTORY_RECORD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "history record exceeds size limit",
            ));
        }
        if entries.len() == max_entries {
            continue;
        }
        if let Some(entry) = History::parse_line(line) {
            entries.push_front(StoredHistoryEntry::from_line(entry, line)?);
        }
    }
    Ok(entries)
}

fn read_entries_or_empty(
    path: &Path,
    max_entries: usize,
) -> io::Result<VecDeque<StoredHistoryEntry>> {
    match read_entries(path, max_entries) {
        Ok(entries) => Ok(entries),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(VecDeque::new()),
        Err(error) => Err(error),
    }
}

fn encode_entry(entry: &HistoryEntry) -> io::Result<Vec<u8>> {
    if normalize_history_entry(entry.clone()).as_ref() != Some(entry) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "history entry contains terminal-ambiguous or oversized metadata",
        ));
    }
    let mut record = History::format_entry(entry)?.into_bytes();
    record.push(b'\n');
    if record.len() > MAX_HISTORY_RECORD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "history record exceeds size limit",
        ));
    }
    Ok(record)
}

fn append_entry(
    path: &Path,
    entry: &HistoryEntry,
    record: &[u8],
    max_entries: usize,
) -> io::Result<()> {
    let _lock = lock_history_file(path)?;
    let mut file = open_regular_file(path, true, true, true)?;
    set_private_open_file_permissions(&file)?;

    // Build the complete record first, then issue one append write. O_APPEND
    // plus the sidecar lock prevents updated jsh processes from interleaving
    // JSON records.
    let current_bytes = usize::try_from(file.metadata()?.len()).unwrap_or(usize::MAX);
    let needs_separator = if current_bytes == 0 {
        false
    } else {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0_u8; 1];
        file.read_exact(&mut last)?;
        last[0] != b'\n'
    };
    if current_bytes
        .saturating_add(usize::from(needs_separator))
        .saturating_add(record.len())
        <= MAX_HISTORY_FILE_BYTES
    {
        let mut separated;
        let bytes = if needs_separator {
            separated = Vec::with_capacity(record.len() + 1);
            separated.push(b'\n');
            separated.extend_from_slice(record);
            separated.as_slice()
        } else {
            record
        };
        return append_record_with(path, &mut file, current_bytes, bytes, File::write);
    }

    drop(file);
    compact_history(
        path,
        max_entries,
        [StoredHistoryEntry::new(entry.clone(), record.len())],
    )
}

// Caller holds the history lock. Track short writes so a reported failure
// cannot leave half a UTF-8 character or a record that a retry duplicates.
// Rollback is best effort: a crash, a failed truncate or an uncoordinated
// writer can still leave a partial record. Never reopen the pathname.
fn append_record_with(
    path: &Path,
    file: &mut File,
    start: usize,
    bytes: &[u8],
    mut write: impl FnMut(&mut File, &[u8]) -> io::Result<usize>,
) -> io::Result<()> {
    let mut written = 0;
    while written < bytes.len() {
        let error = match write(file, &bytes[written..]) {
            Ok(0) => io::Error::from(io::ErrorKind::WriteZero),
            Ok(n) => {
                written += n;
                continue;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => error,
        };
        if written > 0 {
            let rollback = ensure_regular_file(file, path).and_then(|()| {
                if file.metadata()?.len() != (start + written) as u64 {
                    return Err(io::Error::other("history size changed during append"));
                }
                file.set_len(start as u64)
            });
            if let Err(failure) = rollback {
                return Err(io::Error::new(
                    error.kind(),
                    format!("{error}, history rollback failed: {failure}"),
                ));
            }
        }
        return Err(error);
    }
    Ok(())
}

// Caller holds the shared history lock. Preserve insertion order for equal
// timestamps, including distinct events with identical fields.
fn compact_history(
    path: &Path,
    max_entries: usize,
    additions: impl IntoIterator<Item = StoredHistoryEntry>,
) -> io::Result<()> {
    let mut entries = read_entries_or_empty(path, MAX_HISTORY_ENTRIES)?;
    entries.extend(additions);
    entries
        .make_contiguous()
        .sort_by_key(|stored| stored.entry.timestamp);
    trim_to_storage_limits(&mut entries, max_entries);
    write_entries_atomically(path, &entries)
}

fn write_entries_atomically(path: &Path, entries: &VecDeque<StoredHistoryEntry>) -> io::Result<()> {
    let encoded_bytes = entries
        .iter()
        .try_fold(0usize, |total, stored| {
            total.checked_add(stored.encoded_size)
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "history size overflow"))?;
    if encoded_bytes > MAX_HISTORY_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "history file exceeds size limit",
        ));
    }
    let counter = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let tmp_path = path.with_extension(format!(
        "tmp.{}.{}.{}",
        std::process::id(),
        timestamp,
        counter
    ));
    let result = (|| {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
            .mode(0o600)
            .open(&tmp_path)?;
        set_private_open_file_permissions(&file)?;
        let mut output = io::BufWriter::new(&file);
        for stored in entries {
            stored.write_to(&mut output)?;
        }
        output.flush()?;
        file.sync_all()?;
        fs::rename(&tmp_path, path)?;
        if let Some(parent) = path.parent() {
            if let Ok(dir) = File::open(parent) {
                let _ = dir.sync_all();
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

struct HistoryFileLock {
    _directory: Flock<File>,
    _file: Flock<File>,
}

fn lock_history_file(path: &Path) -> io::Result<HistoryFileLock> {
    lock_history_file_with_timeout(path, HISTORY_LOCK_TIMEOUT)
}

fn lock_history_file_with_timeout(path: &Path, timeout: Duration) -> io::Result<HistoryFileLock> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let existed = match fs::symlink_metadata(parent) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    if !existed {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
        .open(parent)?;
    ensure_owned_directory(&directory, parent)?;
    if !existed {
        directory.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    // Updated peers lock the directory before opening the sidecar, so one of
    // them cannot rename it and obtain a different lock inode mid-operation.
    let directory = flock_exclusive_with_timeout(directory, timeout)?;

    let mut lock_name = path.as_os_str().to_os_string();
    lock_name.push(".lock");
    let lock_path = PathBuf::from(lock_name);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(SAFE_FILE_OPEN_FLAGS)
        .mode(0o600)
        .open(&lock_path)?;
    ensure_regular_file(&file, &lock_path)?;
    set_private_open_file_permissions(&file)?;
    let file = flock_exclusive_with_timeout(file, timeout)?;
    Ok(HistoryFileLock {
        _directory: directory,
        _file: file,
    })
}

fn flock_exclusive_with_timeout(mut file: File, timeout: Duration) -> io::Result<Flock<File>> {
    let started = Instant::now();
    loop {
        match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => return Ok(lock),
            Err((returned, errno)) => {
                file = returned;
                if errno != nix::errno::Errno::EAGAIN {
                    return Err(io::Error::from_raw_os_error(errno as i32));
                }
                if started.elapsed() >= timeout {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "timed out waiting for history lock",
                    ));
                }
                let remaining = timeout
                    .checked_sub(started.elapsed())
                    .unwrap_or(Duration::ZERO);
                std::thread::sleep(HISTORY_LOCK_RETRY.min(remaining));
            }
        }
    }
}

fn open_regular_file(path: &Path, read: bool, append: bool, create: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(read)
        .append(append)
        .create(create)
        .custom_flags(SAFE_FILE_OPEN_FLAGS)
        .mode(0o600)
        .open(path)?;
    ensure_regular_file(&file, path)?;
    Ok(file)
}

fn ensure_regular_file(file: &File, path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{path:?} is not a regular file"),
        ));
    }
    if metadata.nlink() != 1 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{path:?} must have exactly one hard link"),
        ));
    }
    // SAFETY: geteuid has no preconditions and only reads process state.
    if metadata.uid() != unsafe { nix::libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{path:?} is not owned by the current user"),
        ));
    }
    Ok(())
}

/// The directory has to be the user's. It does not have to be private.
///
/// Privacy is a property of the file, and it is established on the file's own
/// descriptor a few lines down: `O_NOFOLLOW`, one hard link, owned by this
/// user, forced to 0600. A history file planted by somebody else fails the
/// ownership check and is never appended to, whatever the directory allows —
/// so the directory's mode is a second, weaker statement of something already
/// proven, and reading it as a refusal only loses the feature.
///
/// It loses it exactly where people notice: a container image that ships
/// `$HOME` at 0777 gave every shell inside it no history at all, and a line
/// saying so at every start.
fn ensure_owned_directory(file: &File, path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let metadata = file.metadata()?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{path:?} is not a directory"),
        ));
    }
    // SAFETY: geteuid has no preconditions and only reads process state.
    if metadata.uid() != unsafe { nix::libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{path:?} is not owned by the current user"),
        ));
    }
    Ok(())
}

fn set_private_open_file_permissions(file: &File) -> io::Result<()> {
    file.set_permissions(fs::Permissions::from_mode(0o600))
}

fn fuzzy_match_indices(query: &[char], command: &str) -> Vec<usize> {
    let mut indices = Vec::new();
    let mut progress = FuzzyProgress::default();
    let _ = progress.extend(query, 0, command, |index| indices.push(index));
    // A resumable match already uses one position per source scalar.
    if progress.next != 0 || indices.is_empty() {
        return indices;
    }

    // Lowercasing can expand a single source character, such as İ.
    // The panel highlights positions in the original command.
    let mut next_match = 0;
    let mut lowercase_end = 0;
    for (source_index, character) in command.chars().enumerate() {
        lowercase_end += character.to_lowercase().count();
        while let Some(index) = indices
            .get_mut(next_match)
            .filter(|index| **index < lowercase_end)
        {
            *index = source_index;
            next_match += 1;
        }
        if next_match == indices.len() {
            break;
        }
    }
    indices.dedup();
    indices
}

/// A greedy subsequence keeps its earlier matches when the query grows.
/// Only the visible winners need the full list of highlight positions.
#[derive(Clone, Copy, Default)]
struct FuzzyProgress {
    score: i32,
    // A nonzero byte cursor resumes a Unicode command. History records
    // are capped at 1 MiB, so this fits alongside score without growing
    // the per-candidate state.
    unicode_byte: u32,
    // One past the last matched lowercase scalar. Zero requests a fresh scan.
    next: usize,
}

impl FuzzyProgress {
    // A nonzero ASCII cursor already implies the entire command was ASCII.
    #[inline]
    fn is_ascii_cursor(&self, command: &str) -> bool {
        self.unicode_byte == 0 && (self.next != 0 || command.is_ascii())
    }

    #[inline]
    fn advance_ascii_key(
        &mut self,
        prefix: usize,
        bytes: &[u8],
        lower: u8,
        upper: u8,
    ) -> Option<()> {
        let index = self.next
            + bytes[self.next..]
                .iter()
                .position(|&byte| byte == lower || byte == upper)?;
        if prefix == 0 {
            *self = Self::new(bytes.len());
        }
        self.record(
            prefix,
            index,
            index == 0 || !bytes[index - 1].is_ascii_alphanumeric(),
        );
        Some(())
    }

    // Update surviving candidates in place. A miss may leave partial
    // progress, which the caller discards along with the candidate.
    #[inline]
    fn extend(
        &mut self,
        query: &[char],
        prefix: usize,
        command: &str,
        mut on_match: impl FnMut(usize),
    ) -> Option<()> {
        if !self.is_ascii_cursor(command) {
            *self = self.extend_unicode(query, prefix, command, on_match)?;
            return Some(());
        }
        let bytes = command.as_bytes();
        if bytes.len() < query.len() {
            return None;
        }
        let mut matched = prefix;
        if self.next == 0 {
            self.score = Self::new(bytes.len()).score;
            matched = 0;
        }
        if matched == query.len() {
            return Some(());
        }
        for (index, &byte) in bytes.iter().enumerate().skip(self.next) {
            if char::from(byte.to_ascii_lowercase()) == query[matched] {
                self.record(
                    matched,
                    index,
                    index == 0 || !bytes[index - 1].is_ascii_alphanumeric(),
                );
                on_match(index);
                matched += 1;
                if matched == query.len() {
                    return Some(());
                }
            }
        }
        None
    }

    // Keep Unicode case handling out of the tight ASCII candidate loop.
    #[inline(never)]
    fn extend_unicode(
        self,
        query: &[char],
        prefix: usize,
        command: &str,
        on_match: impl FnMut(usize),
    ) -> Option<Self> {
        // Σ needs whole-string context and İ expands to two scalars, so
        // a match could end halfway through one source character. Rescan
        // these uncommon cases using the standard string conversion.
        if self.next == 0 && (command.contains('Σ') || command.contains('İ')) {
            let lowercase = command.to_lowercase();
            let len = lowercase.chars().count();
            if len < query.len() {
                return None;
            }
            let mut progress = Self::new(len).scan(query, 0, lowercase.chars(), ' ', on_match)?;
            progress.next = 0;
            return Some(progress);
        }

        let mut byte = self.unicode_byte as usize;
        let (progress, matched, previous) = if byte == 0 {
            let len = command.chars().count();
            if len < query.len() {
                return None;
            }
            (Self::new(len), 0, ' ')
        } else {
            // The previous source scalar matched the last lowercased key.
            // Reuse it for boundary scoring without decoding backwards.
            (self, prefix, query[prefix - 1])
        };
        let remaining = command[byte..].chars().inspect(|ch| byte += ch.len_utf8());
        let mut progress = progress.scan(query, matched, remaining, previous, on_match)?;
        progress.unicode_byte = byte as u32;
        Some(progress)
    }

    fn new(len: usize) -> Self {
        Self {
            score: 100i32.saturating_sub(len as i32),
            unicode_byte: 0,
            next: 0,
        }
    }

    #[inline]
    fn record(&mut self, matched: usize, index: usize, boundary: bool) {
        if matched > 0 && index == self.next {
            self.score += 5;
        }
        if boundary {
            self.score += 3;
        }
        if index == matched {
            self.score += 2;
        }
        self.next = index + 1;
    }

    #[inline]
    fn scan(
        mut self,
        query: &[char],
        mut matched: usize,
        candidate: impl Iterator<Item = char>,
        mut previous: char,
        mut on_match: impl FnMut(usize),
    ) -> Option<Self> {
        if matched == query.len() {
            return Some(self);
        }
        for (index, character) in (self.next..).zip(candidate) {
            // The caller has already normalized commands with Σ or İ.
            // Other scalars lowercase one-to-one. Skip the Unicode lookup
            // entirely on exact matches and ASCII runs in mixed commands.
            let lower = if character == query[matched] {
                character
            } else if character.is_ascii() {
                character.to_ascii_lowercase()
            } else {
                character.to_lowercase().next()?
            };
            if lower == query[matched] {
                self.record(matched, index, !previous.is_alphanumeric());
                on_match(index);
                matched += 1;
                if matched == query.len() {
                    return Some(self);
                }
            }
            previous = lower;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::sys::stat::Mode;
    use nix::unistd::mkfifo;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn history_words_preserve_original_shell_spelling() {
        for (command, first, last) in [
            (
                "echo 'first arg' final\\ word",
                Some("'first arg'"),
                Some("final\\ word"),
            ),
            (
                r#"echo "雪 a" "$(printf '%s' hi)""#,
                Some(r#""雪 a""#),
                Some(r#""$(printf '%s' hi)""#),
            ),
            (
                r#"echo '' $'a b' # ignore comment"#,
                Some("''"),
                Some("$'a b'"),
            ),
            ("echo", None, Some("echo")),
            ("# only comment", None, None),
        ] {
            let words = HistoryWords::parse(command);
            assert_eq!(
                (words.first_argument, words.last),
                (first, last),
                "{command}"
            );
        }
    }

    #[test]
    fn history_expansion_reuses_quoted_words_and_respects_literals() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = History::new_for_test(10, dir.path().join("history"));
        assert!(history.expand("!$").is_err());
        history.add("old");
        assert!(history.expand("!^").is_err());
        history.add(r#"echo '雪 a' final\ word"#);
        for (input, expected) in [
            ("!^ !$", r#"'雪 a' final\ word"#),
            ("!1 !-2 !!", r#"old old echo '雪 a' final\ word"#),
            (r#"echo '!$' \!^ \!!"#, r#"echo '!$' \!^ \!!"#),
            (r#"echo "it's" '!^' !$"#, r#"echo "it's" '!^' final\ word"#),
            ("! cmd != !", "! cmd != !"),
        ] {
            assert_eq!(history.expand(input).unwrap(), expected);
        }
        for bad in ["!0", "!-0", "!3", "!-3", "!99999999999999999999999999999"] {
            assert_eq!(history.expand(bad).unwrap_err(), "event not found");
        }
        history.add("echo '!!'");
        assert_eq!(history.expand("!$").unwrap(), "'!!'");
        assert_eq!(history.expand_with_limit("!1!1", 6).unwrap(), "oldold");
        for input in ["!1!1!", "!1!1x", "!1!!"] {
            assert_eq!(
                history.expand_with_limit(input, 6).unwrap_err(),
                "expanded command exceeds program size limit"
            );
        }
    }

    fn load_test_history(path: &Path, max_size: usize) -> History {
        if let Some(parent) = path.parent().filter(|parent| parent.is_dir()) {
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
                .expect("private history fixture parent");
        }
        History::new_with_path(max_size, path.to_path_buf())
    }

    /// A container image that ships `$HOME` at 0777 used to mean no history at
    /// all inside it, announced once per session. The file jsh writes there is
    /// still its own and still 0600 — which is what "private" meant all along,
    /// and is checked on the descriptor rather than inferred from the directory.
    #[test]
    fn history_persists_under_a_world_writable_home() {
        let home = tempfile::tempdir().expect("tempdir");
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o777)).expect("0777 home");
        let path = home.path().join(".jsh_history");

        let mut history = History::new_with_path(16, path.clone());
        history.add("echo persisted");
        drop(history);

        let reloaded = History::new_with_path(16, path.clone());
        assert_eq!(
            reloaded.last(),
            Some("echo persisted"),
            "the command never reached the file"
        );
        assert_eq!(
            fs::metadata(&path).expect("metadata").permissions().mode() & 0o7777,
            0o600,
            "the history file itself must still be private"
        );
    }

    /// The check that does the work: a file somebody else owns is never
    /// appended to, whatever the directory around it allows.
    #[test]
    fn a_history_file_owned_by_another_user_is_refused() {
        if unsafe { nix::libc::geteuid() } == 0 {
            return; // root owns /etc/hostname, so there is no third party here
        }
        let error = open_regular_file(Path::new("/etc/hostname"), true, false, false)
            .expect_err("another user's file must be refused");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn prefix_search_prefers_current_directory_then_falls_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history");
        let mut history = load_test_history(&path, 10);
        history.add_with_cwd("cargo test --workspace", Some("/project/a"));
        history.add_with_cwd("cargo test --release", Some("/project/b"));

        assert_eq!(
            history.search_prefix_in_cwd("cargo t", "/project/a"),
            Some("cargo test --workspace")
        );
        assert_eq!(
            history.search_prefix_in_cwd("cargo t", "/project/unknown"),
            Some("cargo test --release")
        );
    }

    #[test]
    fn prefix_filter_tracks_wraparound_and_preserves_exact_text_and_directory_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = load_test_history(&dir.path().join("history"), 11);
        history.add_with_cwd("run this", Some("/one"));
        assert_eq!(
            history.search_prefix_in_cwd("run", "/one"),
            Some("run this")
        );
        assert!(history.prefix_keys.get().is_none());
        let commands = [
            "  echo a",
            "echo b",
            "你好世界",
            "你好世間",
            "cargo test --all",
            "cargo test --doc",
            "cargo test --release",
            "c",
            "git push",
            "git push origin",
            "echo c",
            "git pull",
        ];
        for (i, command) in commands.iter().cycle().take(45).enumerate() {
            history.push(StoredHistoryEntry::new(
                HistoryEntry {
                    command: command.to_string(),
                    timestamp: i as u64,
                    cwd: [None, Some("/one"), Some("/two")][i % 3].map(str::to_owned),
                },
                100,
            ));
            for prefix in [
                "",
                " ",
                "  e",
                "echo",
                "你",
                "你好世",
                "你好世界",
                "c",
                "cargo test",
                "cargo test --a",
                "git push",
                "git pull",
                "missing",
            ] {
                let matches = |e: &&HistoryEntry| {
                    !prefix.is_empty()
                        && e.command.len() > prefix.len()
                        && e.command.starts_with(prefix)
                };
                let global = history
                    .iter()
                    .rev()
                    .find(matches)
                    .map(|e| e.command.as_str());
                assert_eq!(history.search_prefix(prefix), global);
                for cwd in ["/one", "/two", "/other", ""] {
                    let expected = history
                        .iter()
                        .rev()
                        .filter(matches)
                        .find(|e| e.cwd.as_deref() == Some(cwd))
                        .map(|e| e.command.as_str())
                        .or(global);
                    assert_eq!(history.search_prefix_in_cwd(prefix, cwd), expected);
                }
            }
        }
        history.load();
        assert_eq!(history.search_prefix("echo"), None);
    }

    #[test]
    fn fuzzy_search_ranks_the_whole_history_and_keeps_recent_metadata() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut history = load_test_history(&dir.path().join("history"), 32);
        history.add_with_cwd("cargo test", Some("/project/old"));
        history.add("pwd");
        history.add_with_cwd("cargo test", Some("/project/current"));
        for index in 0..21 {
            history.add(&format!("echo c-a-r-g-o t-e-s-t {index:02}"));
        }

        let results = history.search_fuzzy_rich("cargo test");
        assert_eq!(results.len(), 20);
        assert_eq!(results[0].0, "cargo test");
        assert_eq!(results[0].1, (0..10).collect::<Vec<_>>());
        assert_eq!(results[0].3.as_deref(), Some("/project/current"));
        for (result, index) in results[1..].iter().zip((2..=20).rev()) {
            assert_eq!(result.0, format!("echo c-a-r-g-o t-e-s-t {index:02}"));
        }
    }

    #[test]
    fn history_search_starts_with_distinct_recent_commands_and_latest_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = load_test_history(&dir.path().join("history"), 32);
        for index in 0..25 {
            history.add(&format!("echo {index}"));
        }
        history.add_with_cwd("echo 23", Some("/current"));
        let mut panel = HistorySearch::default();
        let recent = panel.refresh(&history, "");
        assert_eq!(recent.len(), MAX_FUZZY_RESULTS);
        assert_eq!(recent[0].0, "echo 23");
        assert!(recent[0].1.is_empty());
        assert_eq!(recent[0].3.as_deref(), Some("/current"));
        assert_eq!(recent[1].0, "echo 24");
        assert_eq!(recent[2].0, "echo 22");
        assert_eq!(recent.last().unwrap().0, "echo 5");
        assert!(panel.refresh(&history, "zzz").is_empty());
        assert_eq!(panel.refresh(&history, ""), recent);
        // Empty searches outside the panel still match nothing.
        assert!(history.search_fuzzy_rich("").is_empty());
    }

    #[test]
    fn history_search_resumes_after_the_last_greedy_match() {
        let command = "Git cherry-pick";
        let query = ['g', 'i', 'c', 'p', 'i'];
        let mut progress = FuzzyProgress::default();
        for (start, end, expected) in [
            (0, 1, &[0usize][..]),
            (1, 3, &[1, 4][..]),
            (3, 3, &[][..]),
            (3, 5, &[11, 12][..]),
        ] {
            let mut added = Vec::new();
            progress
                .extend(&query[..end], start, command, |i| added.push(i))
                .unwrap();
            assert_eq!(added, expected);
            let mut fresh = FuzzyProgress::default();
            fresh.extend(&query[..end], 0, command, |_| {}).unwrap();
            assert_eq!((progress.score, progress.next), (fresh.score, fresh.next));
        }
        // Three word starts, two adjacent matches and two exact prefix matches.
        assert_eq!(progress.score, 100 - 15 + 3 * 3 + 2 * 5 + 2 * 2);
    }

    #[test]
    fn ascii_key_matches_general_scan_for_printable_bytes_and_boundaries() {
        // Punctuation must not alias characters that differ only by bit 5.
        for ch in b' '..=b'~' {
            let lower = ch.to_ascii_lowercase();
            let upper = ch.to_ascii_uppercase();
            for byte in b' '..=b'~' {
                let command = format!("X{}-{}", char::from(byte), char::from(upper));
                let query = ['x', char::from(lower)];
                let mut key = FuzzyProgress::default();
                for (prefix, needle) in [b'x', lower].into_iter().enumerate() {
                    key.advance_ascii_key(
                        prefix,
                        command.as_bytes(),
                        needle,
                        needle.to_ascii_uppercase(),
                    )
                    .unwrap();
                    let mut fresh = FuzzyProgress::default();
                    fresh
                        .extend(&query[..=prefix], 0, &command, |_| {})
                        .unwrap();
                    assert_eq!(
                        (key.next, key.score),
                        (fresh.next, fresh.score),
                        "{command} {ch}"
                    );
                }
                assert!(key.advance_ascii_key(2, command.as_bytes(), 0, 0).is_none());
            }
        }
    }

    #[test]
    fn ascii_search_matches_scalar_scoring_at_every_split() {
        for command in [
            "",
            "Git cherry-pick",
            "a_B.a/BB",
            "x123-x",
            "a b",
            "AaAa",
            "X",
        ] {
            for query in [
                "gcp", "git c", "gx", "ab", "abb", "x1x", "aaa", "a b", "x", "aé",
            ] {
                let query: Vec<_> = query.chars().collect();
                let lower = command.to_lowercase();
                let mut expected = Vec::new();
                let reference =
                    FuzzyProgress::new(command.len())
                        .scan(&query, 0, lower.chars(), ' ', |i| expected.push(i));
                for split in 0..=query.len() {
                    let mut progress = FuzzyProgress::default();
                    let mut positions = Vec::new();
                    let found = progress
                        .extend(&query[..split], 0, command, |i| positions.push(i))
                        .and_then(|()| {
                            progress.extend(&query, split, command, |i| positions.push(i))
                        });
                    assert_eq!(
                        found.is_some(),
                        reference.is_some(),
                        "{command} {query:?} {split}"
                    );
                    if let Some(full) = reference {
                        assert_eq!((progress.score, progress.next), (full.score, full.next));
                        assert_eq!(positions, expected);
                    }
                }
            }
        }
    }

    #[test]
    fn unicode_search_resumes_at_source_bytes_and_scores_lowercase_scalars() {
        let command = "部署 Kit-Été 🦀";
        let query: Vec<_> = "部署kit夏".chars().collect();
        let mut progress = FuzzyProgress::default();
        for (start, end, expected, consumed) in [
            (0, 1, &[0usize][..], "部"),
            (1, 3, &[1, 3][..], "部署 K"),
            (3, 3, &[][..], "部署 K"),
            (3, 5, &[4, 5][..], "部署 Kit"),
        ] {
            let mut added = Vec::new();
            progress
                .extend(&query[..end], start, command, |i| added.push(i))
                .unwrap();
            assert_eq!(added, expected);
            assert_eq!(progress.unicode_byte as usize, consumed.len());
            let lower = command.to_lowercase();
            let reference = FuzzyProgress::new(lower.chars().count())
                .scan(&query[..end], 0, lower.chars(), ' ', |_| {})
                .unwrap();
            assert_eq!(
                (progress.score, progress.next),
                (reference.score, reference.next)
            );
        }
        assert!(progress.extend(&query, 5, command, |_| {}).is_none());
    }

    #[test]
    fn mixed_search_matches_whole_string_lowercase_at_every_split() {
        for (command, query, highlights) in [
            ("集成 Test-KΩ", "集tkω", &[0, 3, 8, 9][..]),
            ("🦀ǅ-ÅﬂX", "🦀ǆåx", &[0, 1, 3, 5]),
            ("Kit /部署Z", "kit部署z", &[0, 1, 2, 5, 6, 7]),
            ("ΟΣ ΣΑİX", "οςσi\u{307}x", &[0, 1, 3, 5, 6]),
            ("İ⚙İ", "i\u{307}⚙i", &[0, 1, 2]),
        ] {
            let query: Vec<_> = query.chars().collect();
            let lower: Vec<_> = command.to_lowercase().chars().collect();
            let mut expected = FuzzyProgress::new(lower.len());
            for (matched, needle) in query.iter().enumerate() {
                let index = expected.next
                    + lower[expected.next..]
                        .iter()
                        .position(|ch| ch == needle)
                        .unwrap();
                expected.record(
                    matched,
                    index,
                    index == 0 || !lower[index - 1].is_alphanumeric(),
                );
            }
            assert_eq!(
                fuzzy_match_indices(&query, command),
                highlights,
                "{command}"
            );
            for split in 0..=query.len() {
                let mut progress = FuzzyProgress::default();
                progress
                    .extend(&query[..split], 0, command, |_| {})
                    .unwrap();
                progress.extend(&query, split, command, |_| {}).unwrap();
                assert_eq!(progress.score, expected.score, "{command} at {split}");
            }
        }
    }

    #[test]
    fn history_search_narrows_all_matches_and_recovers_on_erase_or_unicode_case_change() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = load_test_history(&dir.path().join("history"), 32);
        history.add("ΟΣΑ");
        history.add("ΟΣ");
        history.add("İX");
        history.add("echo zebra");
        for index in 0..25 {
            history.add(&format!("e{index}"));
        }
        let mut panel = HistorySearch::default();
        for query in ["e", "ez", "eZb", "ezbz", "e", "Ο", "ΟΣ", "ΟΣΑ", "İ", "İx"] {
            let matches = panel.refresh(&history, query);
            assert_eq!(matches, history.search_fuzzy_rich(query), "{query:?}");
            if query == "e" {
                assert_eq!(matches.len(), MAX_FUZZY_RESULTS);
                assert_eq!(panel.candidates.len(), 26);
                assert!(matches.iter().all(|m| m.0 != "echo zebra"));
            } else if query == "ez" {
                assert_eq!(panel.candidates.len(), 1);
                assert_eq!(matches[0].0, "echo zebra");
            } else if query == "ΟΣΑ" {
                assert_eq!(matches[0].0, "ΟΣΑ");
            }
        }
    }

    #[test]
    fn history_search_corrects_misses_without_losing_hidden_candidates() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = load_test_history(&dir.path().join("history"), 64);
        history.add_with_cwd("集成 test zebra", Some("/project"));
        for index in 0..25 {
            history.add(&format!("集成 test {index}"));
        }
        let mut panel = HistorySearch::default();
        for query in ["集t", "集tx", "集txy", "集tx", "集T", "集tz", "集t2"] {
            let matches = panel.refresh(&history, query);
            assert_eq!(matches, history.search_fuzzy_rich(query), "{query:?}");
            if query == "集txy" {
                assert_eq!(panel.saved_query, ['集', 't']);
                assert_eq!(panel.saved_candidates.len(), 26);
            }
            if query == "集tz" {
                assert_eq!(matches[0].3.as_deref(), Some("/project"));
            }
        }
        panel.refresh(&history, "");
        assert!(panel.saved_query.is_empty());
        assert!(panel.saved_candidates.is_empty());
    }

    #[test]
    fn history_search_rescans_when_previous_prefix_exceeds_budget() {
        let dir = tempfile::tempdir().unwrap();
        let mut history = load_test_history(&dir.path().join("history"), MAX_SAVED_CANDIDATES + 2);
        for index in 0..=MAX_SAVED_CANDIDATES {
            history.add(&format!("echo {index}"));
        }
        let long = "a".repeat(MAX_SAVED_QUERY_CHARS + 1);
        history.add(&long);
        let mut panel = HistorySearch::default();
        for prefix in ["e", &long] {
            let expected = history.search_fuzzy_rich(prefix);
            assert!(!expected.is_empty());
            assert_eq!(panel.refresh(&history, prefix), expected);
            assert!(panel.refresh(&history, &format!("{prefix}z")).is_empty());
            assert!(panel.saved_query.is_empty());
            assert_eq!(panel.refresh(&history, prefix), expected);
            panel.refresh(&history, "");
        }
    }

    #[test]
    fn fuzzy_search_highlights_original_unicode_characters() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut history = load_test_history(&dir.path().join("history"), 8);
        history.add("İX");
        history.add("ΟΣ");

        assert_eq!(
            history.search_fuzzy("i\u{307}x"),
            vec![("İX".to_owned(), vec![0, 1])]
        );
        assert_eq!(
            history.search_fuzzy("ος"),
            vec![("ΟΣ".to_owned(), vec![0, 1])]
        );
    }

    #[test]
    fn jsonl_roundtrip_preserves_multiline_commands_and_metadata() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history");
        let mut history = load_test_history(&path, 10);
        history.add_with_cwd("if true\nthen echo \"hello\"\nfi", Some("/tmp/a\tb"));
        history.save();

        let restored = load_test_history(&path, 10);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored.last(), Some("if true\nthen echo \"hello\"\nfi"));
        assert_eq!(restored.entries[0].entry.cwd.as_deref(), Some("/tmp/a\tb"));

        let on_disk = fs::read_to_string(&path).expect("history JSONL");
        assert_eq!(on_disk.lines().count(), 1);
        assert!(on_disk.contains("\\n"));
        assert!(on_disk.contains("jsh_history_version"));
    }

    #[test]
    fn loader_accepts_legacy_and_mixed_history_records() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history");
        let json_entry = HistoryEntry {
            command: "printf 'new\\nrecord'".into(),
            timestamp: 12,
            cwd: Some("/new".into()),
        };
        let content = format!(
            "plain legacy\n10\t/old\tlegacy with metadata\n{}\n",
            History::format_entry(&json_entry).expect("serialize")
        );
        fs::write(&path, content).expect("fixture");

        let history = load_test_history(&path, 10);
        assert_eq!(history.len(), 3);
        assert_eq!(history.entries[0].entry.command, "plain legacy");
        assert_eq!(history.entries[1].entry.timestamp, 10);
        assert_eq!(history.entries[1].entry.cwd.as_deref(), Some("/old"));
        assert_eq!(history.entries[2].entry, json_entry);
    }

    /// A pre-rename history file uses `rsh_history_version`. Without the serde
    /// alias the record fails to deserialize, the loader falls through to the
    /// legacy tab-separated branch, and every entry becomes a "command" whose
    /// text is the raw JSON line — with timestamp 0 and no cwd. That is what a
    /// hand-renamed ~/.rsh_history did before this fix.
    #[test]
    fn pre_rename_history_records_keep_command_timestamp_and_cwd() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history");
        fs::write(
            &path,
            concat!(
                r#"{"rsh_history_version":1,"command":"echo one","timestamp":10,"cwd":"/p"}"#,
                "\n",
                r#"{"rsh_history_version":1,"command":"if true\nthen echo hi\nfi","timestamp":11,"cwd":"/q"}"#,
                "\n",
            ),
        )
        .expect("pre-rename fixture");

        let history = load_test_history(&path, 10);

        assert_eq!(history.len(), 2);
        assert_eq!(
            history.entries[0].entry,
            HistoryEntry {
                command: "echo one".into(),
                timestamp: 10,
                cwd: Some("/p".into()),
            }
        );
        assert_eq!(
            history.entries[1].entry,
            HistoryEntry {
                command: "if true\nthen echo hi\nfi".into(),
                timestamp: 11,
                cwd: Some("/q".into()),
            }
        );
    }

    /// The realistic post-import state: pre-rename records concatenated onto a
    /// file that already holds new-format ones, plus a corrupt line. Nothing
    /// may be dropped and saving must not lose either side.
    #[test]
    fn mixed_pre_and_post_rename_records_survive_a_save() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history");
        fs::write(
            &path,
            concat!(
                r#"{"jsh_history_version":1,"command":"ls","timestamp":30,"cwd":"/new"}"#,
                "\n",
                "{not json at all\n",
                r#"{"rsh_history_version":1,"command":"echo old","timestamp":10,"cwd":"/old"}"#,
                "\n",
            ),
        )
        .expect("mixed fixture");

        let history = load_test_history(&path, 10);
        history.save();

        let restored = load_test_history(&path, 10);
        let commands = restored.entries();
        assert!(commands.contains(&"ls"), "{commands:?}");
        assert!(commands.contains(&"echo old"), "{commands:?}");
        // The unparsable line is preserved verbatim rather than discarded.
        assert!(commands.contains(&"{not json at all"), "{commands:?}");
        let cwds: Vec<Option<&str>> = restored.iter().map(|entry| entry.cwd.as_deref()).collect();
        assert!(cwds.contains(&Some("/old")), "{cwds:?}");
    }

    /// A corrupt pre-rename file must not take the shell down, and must not
    /// affect the current history file.
    #[test]
    fn a_corrupt_pre_rename_file_does_not_disturb_the_current_history() {
        let temp = tempfile::tempdir().expect("tempdir");
        let home = temp.path().join("home");
        let state = temp.path().join("state");
        fs::create_dir_all(&home).expect("home");
        fs::write(home.join(".rsh_history"), b"\x00\x01 garbage \xff\n").expect("corrupt fixture");
        fs::write(
            home.join(".jsh_history"),
            r#"{"jsh_history_version":1,"command":"keep","timestamp":5,"cwd":null}"#.to_owned()
                + "\n",
        )
        .expect("current history");

        let report = crate::config::migrate_legacy_rsh_data_in(&home, &state);
        assert!(report.migrated.is_empty(), "{report:?}");

        let history = load_test_history(&home.join(".jsh_history"), 10);
        assert_eq!(history.entries(), vec!["keep"]);
    }

    #[test]
    fn save_merges_entries_appended_by_another_shell() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history");
        let mut first = load_test_history(&path, 10);
        let mut second = load_test_history(&path, 10);

        first.add("echo from-first");
        second.add("echo from-second");
        first.save();

        let restored = load_test_history(&path, 10);
        let commands = restored.entries();
        assert!(commands.contains(&"echo from-first"));
        assert!(commands.contains(&"echo from-second"));
    }

    #[test]
    fn stale_saves_never_resurrect_pruned_commands_from_the_same_second() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history");
        fs::write(&path, "7\t/tmp\tfirst\n7\t/tmp\tsecond\n").unwrap();
        let stale = load_test_history(&path, 2);
        // A peer appends and compacts while this shell still remembers first.
        fs::write(&path, "7\t/tmp\tfirst\n7\t/tmp\tsecond\n7\t/tmp\tthird\n").unwrap();
        load_test_history(&path, 2).save_inner().unwrap();
        stale.save_inner().unwrap();
        assert_eq!(load_test_history(&path, 2).entries(), ["second", "third"]);
    }

    #[test]
    fn compaction_counts_repeated_commands_in_the_same_second_as_distinct_events() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history");
        fs::write(&path, "7\t/tmp\ta\n7\t/tmp\tb\n").unwrap();
        let _lock = lock_history_file(&path).unwrap();
        let repeated = read_entries(&path, 2).unwrap().pop_front().unwrap();
        compact_history(&path, 2, [repeated]).unwrap();
        let saved = read_entries(&path, 2).unwrap();
        assert_eq!(saved[0].entry.command, "b");
        assert_eq!(saved[1].entry.command, "a");
    }

    #[test]
    fn save_retries_failed_appends_until_persisted_without_replaying_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history");
        let mut history = load_test_history(&path, 10);
        history.add("initial");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        history.add_with_cwd("pending", Some("/project"));
        assert!(history.save_inner().is_err());
        fs::remove_dir(&path).unwrap();
        fs::write(&path, "peer\n").unwrap();
        history.save_inner().unwrap();
        let restored = load_test_history(&path, 10);
        assert_eq!(restored.entries(), ["peer", "pending"]);
        assert_eq!(restored.commands_in_cwd("/project"), ["pending"]);

        fs::write(&path, "peer\n").unwrap();
        history.save_inner().unwrap();
        assert_eq!(load_test_history(&path, 10).entries(), ["peer"]);
    }

    #[test]
    fn a_recovered_append_publishes_the_failed_suffix_in_order_before_exit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history");
        let mut history = load_test_history(&path, 10);
        history.add("already persisted");
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        history.add_with_cwd("pending one", Some("/project"));
        history.add("pending two");
        fs::remove_dir(&path).unwrap();
        fs::write(&path, "peer\n").unwrap();

        history.add("newest");
        // A different shell must see all three before this shell calls save.
        let peer = load_test_history(&path, 10);
        assert_eq!(
            peer.entries(),
            ["peer", "pending one", "pending two", "newest"]
        );
        assert_eq!(peer.commands_in_cwd("/project"), ["pending one"]);
        history.save_inner().unwrap();
        assert_eq!(load_test_history(&path, 10).entries(), peer.entries());
    }

    #[test]
    fn retrying_a_full_history_only_keeps_the_retained_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history");
        let mut history = load_test_history(&path, 2);
        fs::create_dir(&path).unwrap();
        for command in ["first", "second", "third"] {
            history.add(command);
        }
        fs::remove_dir(&path).unwrap();
        history.add("fourth");
        assert_eq!(load_test_history(&path, 10).entries(), ["third", "fourth"]);

        // A peer can prune the recovered suffix without a later save replaying it.
        fs::write(&path, "peer\n").unwrap();
        history.save_inner().unwrap();
        assert_eq!(load_test_history(&path, 10).entries(), ["peer"]);
    }

    #[test]
    fn disabled_history_does_not_erase_a_shared_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history");
        fs::write(&path, "peer\n").unwrap();
        let mut disabled = load_test_history(&path, 0);
        disabled.add("ignored");
        disabled.save_inner().unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "peer\n");
    }

    #[test]
    fn append_after_an_unterminated_tail_keeps_the_new_command_separate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history");
        fs::write(&path, "legacy tail without newline").expect("history fixture");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("history mode");
        let mut history = load_test_history(&path, 10);

        history.add("echo after-tail");

        let restored = load_test_history(&path, 10);
        assert_eq!(
            restored.entries(),
            vec!["legacy tail without newline", "echo after-tail"]
        );
    }

    #[test]
    fn failed_short_append_restores_the_original_tail_and_allows_retry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history");
        let original = b"legacy tail";
        fs::write(&path, original).unwrap();
        let mut history = load_test_history(&path, 10);
        {
            let _lock = lock_history_file(&path).unwrap();
            let mut file = open_regular_file(&path, true, true, false).unwrap();
            let bytes = "\n中文\n".as_bytes();
            let error =
                append_record_with(&path, &mut file, original.len(), bytes, |file, rest| {
                    if rest.len() == bytes.len() {
                        // The added separator and one byte of a multibyte character.
                        file.write_all(&rest[..2])?;
                        Ok(2)
                    } else {
                        Err(io::Error::from_raw_os_error(nix::libc::ENOSPC))
                    }
                })
                .unwrap_err();
            assert_eq!(error.raw_os_error(), Some(nix::libc::ENOSPC));
            assert_eq!(fs::read(&path).unwrap(), original);
        }
        history.add("中文");
        history.save_inner().unwrap();
        assert_eq!(
            load_test_history(&path, 10).entries(),
            ["legacy tail", "中文"]
        );
    }

    #[test]
    fn failed_short_append_never_truncates_an_unexpected_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history");
        let _lock = lock_history_file(&path).unwrap();
        let mut file = open_regular_file(&path, true, true, true).unwrap();
        let error = append_record_with(&path, &mut file, 0, b"one\n", |file, rest| {
            if rest.len() == 4 {
                file.write_all(&rest[..1])?;
                Ok(1)
            } else {
                open_regular_file(&path, false, true, false)?.write_all(b"peer\n")?;
                Ok(0)
            }
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WriteZero);
        assert!(error.to_string().contains("history rollback failed"));
        assert_eq!(fs::read(&path).unwrap(), b"opeer\n");
    }

    #[test]
    fn a_large_legacy_record_survives_appending_and_rewriting() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history");
        let legacy = format!("echo '{}'", "\\".repeat(MAX_HISTORY_RECORD_BYTES / 2));
        fs::write(&path, format!("{legacy}\n")).expect("legacy fixture");
        let mut history = load_test_history(&path, 10);
        assert_eq!(history.last(), Some(legacy.as_str()));
        assert!(encode_entry(&history.entries[0].entry).is_err());

        history.add("echo after legacy record");
        assert_eq!(history.last(), Some("echo after legacy record"));
        history.save_inner().expect("rewrite mixed history");

        let restored = load_test_history(&path, 10);
        assert_eq!(
            restored.entries(),
            [legacy.as_str(), "echo after legacy record"]
        );
        assert_eq!(
            restored.encoded_bytes,
            fs::metadata(&path).unwrap().len() as usize
        );
    }

    #[test]
    fn the_history_queue_keeps_an_exact_byte_limit_and_evicts_the_oldest() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut history = load_test_history(&dir.path().join("history"), 100);
        let records_at_limit = MAX_HISTORY_FILE_BYTES / MAX_HISTORY_RECORD_BYTES;
        for index in 0..records_at_limit {
            history.push(StoredHistoryEntry::new(
                HistoryEntry {
                    command: index.to_string(),
                    timestamp: 0,
                    cwd: None,
                },
                MAX_HISTORY_RECORD_BYTES,
            ));
        }
        assert_eq!(history.encoded_bytes, MAX_HISTORY_FILE_BYTES);
        assert_eq!(history.get(0), Some("0"));

        history.add("echo overflow");
        assert_eq!(history.len(), records_at_limit);
        assert_eq!(history.get(0), Some("1"));
        assert_eq!(history.prev(), Some("echo overflow"));
        assert_eq!(
            history.encoded_bytes,
            MAX_HISTORY_FILE_BYTES - MAX_HISTORY_RECORD_BYTES
                + history.entries.back().unwrap().encoded_size
        );
    }

    #[test]
    fn history_and_lock_files_are_private() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history");
        let mut history = load_test_history(&path, 10);
        history.add("echo private");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("loosen fixture");
        history.save();

        let mode = fs::metadata(&path)
            .expect("history metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let lock_mode = fs::metadata(dir.path().join("history.lock"))
            .expect("lock metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(lock_mode, 0o600);
    }

    #[test]
    fn writing_history_creates_a_missing_parent_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("missing").join("nested").join("history");
        let mut history = load_test_history(&path, 10);
        history.add("echo creates-parent");

        let restored = load_test_history(&path, 10);
        assert_eq!(restored.last(), Some("echo creates-parent"));
        assert!(path.exists());
    }

    /// A shared parent directory is where the user put their home, not a
    /// verdict on the file. The file that lands in it is this user's and is
    /// 0600, which is the property that was ever being defended.
    #[test]
    fn history_accepts_a_group_writable_parent_namespace() {
        let dir = tempfile::tempdir().expect("tempdir");
        let parent = dir.path().join("shared");
        fs::create_dir(&parent).expect("shared parent");
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o770))
            .expect("shared parent mode");
        let path = parent.join("history");
        let entry = HistoryEntry {
            command: "echo private".into(),
            timestamp: 1,
            cwd: None,
        };

        let record = encode_entry(&entry).expect("fixture record");
        append_entry(&path, &entry, &record, 10).expect("a shared parent is not a private file");

        assert_eq!(
            fs::metadata(&path).expect("metadata").permissions().mode() & 0o7777,
            0o600
        );
    }

    /// The directory rule that remains: somebody else's directory is somebody
    /// else's, whatever it lets this user do inside it. `/tmp` is root-owned
    /// and 1777 on every system that has one.
    #[test]
    fn history_rejects_a_parent_directory_owned_by_another_user() {
        if unsafe { nix::libc::geteuid() } == 0 {
            return; // root owns /tmp, so there is no third party to test against
        }
        let path = Path::new("/tmp/.jsh-history-namespace-probe");
        let entry = HistoryEntry {
            command: "echo private".into(),
            timestamp: 1,
            cwd: None,
        };

        let record = encode_entry(&entry).expect("fixture record");
        let error =
            append_entry(path, &entry, &record, 10).expect_err("another user's directory accepted");

        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(!path.exists());
    }

    #[test]
    fn history_file_symlink_never_exposes_commands_or_changes_the_target() {
        let dir = tempfile::tempdir().expect("tempdir");
        let victim = dir.path().join("victim");
        let path = dir.path().join("history");
        fs::write(&victim, "keep me\n").expect("victim");
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o640)).expect("victim mode");
        symlink(&victim, &path).expect("history symlink");

        let mut history = load_test_history(&path, 10);
        assert!(history.is_empty());
        history.add("secret command");
        history.save();

        assert!(fs::symlink_metadata(&path)
            .expect("history link")
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::read_to_string(&victim).expect("victim contents"),
            "keep me\n"
        );
        assert_eq!(
            fs::metadata(&victim)
                .expect("victim metadata")
                .permissions()
                .mode()
                & 0o777,
            0o640
        );
    }

    #[test]
    fn history_lock_symlink_never_changes_the_target() {
        let dir = tempfile::tempdir().expect("tempdir");
        let victim = dir.path().join("victim");
        let path = dir.path().join("history");
        let lock_path = dir.path().join("history.lock");
        fs::write(&victim, "keep me\n").expect("victim");
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o640)).expect("victim mode");
        symlink(&victim, &lock_path).expect("lock symlink");

        let mut history = load_test_history(&path, 10);
        history.add("secret command");

        assert!(!path.exists());
        assert_eq!(
            fs::read_to_string(&victim).expect("victim contents"),
            "keep me\n"
        );
        assert_eq!(
            fs::metadata(&victim)
                .expect("victim metadata")
                .permissions()
                .mode()
                & 0o777,
            0o640
        );
    }

    #[test]
    fn history_and_lock_hard_links_are_rejected_before_writing_or_chmod() {
        let dir = tempfile::tempdir().expect("tempdir");
        let history_victim = dir.path().join("history-victim");
        let history_path = dir.path().join("history");
        fs::write(&history_victim, "keep history\n").expect("history victim");
        fs::set_permissions(&history_victim, fs::Permissions::from_mode(0o640))
            .expect("history victim mode");
        fs::hard_link(&history_victim, &history_path).expect("history hard link");

        let mut history = load_test_history(&history_path, 10);
        assert!(history.is_empty());
        history.add("secret command");
        history.save();
        assert_eq!(
            fs::read_to_string(&history_victim).expect("history victim contents"),
            "keep history\n"
        );
        assert_eq!(
            fs::metadata(&history_victim)
                .expect("history victim metadata")
                .permissions()
                .mode()
                & 0o777,
            0o640
        );

        let lock_victim = dir.path().join("lock-victim");
        let separate_history = dir.path().join("separate-history");
        let lock_path = dir.path().join("separate-history.lock");
        fs::write(&lock_victim, "keep lock\n").expect("lock victim");
        fs::set_permissions(&lock_victim, fs::Permissions::from_mode(0o640))
            .expect("lock victim mode");
        fs::hard_link(&lock_victim, &lock_path).expect("lock hard link");

        assert!(lock_history_file(&separate_history).is_err());
        assert_eq!(
            fs::read_to_string(&lock_victim).expect("lock victim contents"),
            "keep lock\n"
        );
        assert_eq!(
            fs::metadata(&lock_victim)
                .expect("lock victim metadata")
                .permissions()
                .mode()
                & 0o777,
            0o640
        );
    }

    #[test]
    fn history_loader_rejects_a_fifo_without_blocking() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history");
        mkfifo(&path, Mode::S_IRUSR | Mode::S_IWUSR).expect("history fifo");

        let history = load_test_history(&path, 10);

        assert!(history.is_empty());
    }

    #[test]
    fn history_lock_descriptor_closes_across_exec() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("private parent");
        let path = dir.path().join("history");
        let lock = lock_history_file(&path).expect("history lock");

        let flags = unsafe { nix::libc::fcntl(lock._file.as_raw_fd(), nix::libc::F_GETFD) };

        assert!(flags >= 0, "F_GETFD failed");
        assert_ne!(flags & nix::libc::FD_CLOEXEC, 0);
        let directory_flags =
            unsafe { nix::libc::fcntl(lock._directory.as_raw_fd(), nix::libc::F_GETFD) };
        assert!(directory_flags >= 0, "directory F_GETFD failed");
        assert_ne!(directory_flags & nix::libc::FD_CLOEXEC, 0);
    }

    #[test]
    fn history_load_and_save_refuse_an_oversized_file_without_replacing_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history");
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .expect("history fixture");
        file.set_len((MAX_HISTORY_FILE_BYTES + 1) as u64)
            .expect("sparse oversized fixture");
        drop(file);

        let mut history = load_test_history(&path, 10);
        assert!(history.is_empty());
        history.add("echo must not replace oversized history");
        history.save();

        assert_eq!(
            fs::metadata(&path).expect("history metadata").len(),
            (MAX_HISTORY_FILE_BYTES + 1) as u64
        );
    }

    #[test]
    fn oversized_history_records_are_not_retained_or_persisted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history");
        let mut history = load_test_history(&path, 10);

        history.add(&"x".repeat(MAX_HISTORY_RECORD_BYTES));

        assert!(history.is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn terminal_ambiguous_commands_are_never_loaded_or_recalled() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history");
        let records = [
            HistoryEntry {
                command: "echo safe".into(),
                timestamp: 1,
                cwd: Some("/tmp/unsafe\nmetadata".into()),
            },
            HistoryEntry {
                command: "echo \x1b]52;c;payload\x07".into(),
                timestamp: 2,
                cwd: None,
            },
            HistoryEntry {
                command: "echo \u{202e}hidden".into(),
                timestamp: 3,
                cwd: None,
            },
        ];
        let content = records
            .iter()
            .map(History::format_entry)
            .collect::<io::Result<Vec<_>>>()
            .expect("serialize")
            .join("\n");
        fs::write(&path, format!("{content}\n")).expect("fixture");

        let mut history = load_test_history(&path, 10);

        assert_eq!(history.entries(), vec!["echo safe"]);
        assert_eq!(history.entries[0].entry.cwd, None);
        history.add("echo \u{200b}hidden");
        assert_eq!(history.entries(), vec!["echo safe"]);
    }

    #[test]
    fn loader_keeps_only_the_newest_requested_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("history");
        let mut fixture = load_test_history(&path, 5);
        for index in 0..5 {
            fixture.add(&format!("echo {index}"));
        }

        let mut history = load_test_history(&path, 2);

        assert_eq!(history.entries(), vec!["echo 3", "echo 4"]);
        history.add("echo 5");
        assert_eq!(history.entries(), vec!["echo 4", "echo 5"]);
    }

    #[test]
    fn recent_history_skips_rejected_rows_but_checks_older_record_limits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history");
        let tail = "first\n\nsecond\r\nrejected\u{1b}\nthird";
        fs::write(&path, tail).unwrap();
        assert_eq!(load_test_history(&path, 2).entries(), ["second", "third"]);

        let oversized = "x".repeat(MAX_HISTORY_RECORD_BYTES);
        fs::write(&path, format!("{oversized}\n{tail}")).unwrap();
        assert!(load_test_history(&path, 2).is_empty());
        assert!(read_entries(&path, 2).is_err());
    }

    #[test]
    fn lock_wait_is_bounded_and_lock_name_replacement_cannot_bypass_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("private parent");
        let path = dir.path().join("history");
        let lock_path = dir.path().join("history.lock");
        let displaced = dir.path().join("displaced.lock");
        let first = lock_history_file(&path).expect("first lock");
        fs::rename(&lock_path, &displaced).expect("replace lock namespace");

        let error = lock_history_file_with_timeout(&path, Duration::ZERO)
            .err()
            .expect("second lock must time out");
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(!lock_path.exists(), "contender created a bypass lock inode");

        drop(first);
        let second = lock_history_file_with_timeout(&path, Duration::from_millis(50));
        assert!(second.is_ok(), "lock should recover after owner exits");
    }
}
