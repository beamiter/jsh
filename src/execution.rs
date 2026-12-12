//! Structured command execution journal shared with terminal emulators.
//!
//! The journal is deliberately separate from command history. It is an
//! append-only JSONL event stream so jsh and a terminal can safely contribute
//! metadata without redirecting a child's stdout/stderr away from its PTY.

use nix::fcntl::{Flock, FlockArg};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const EXECUTION_JOURNAL_VERSION: u32 = 1;
pub const MAX_COMMAND_BYTES: usize = 64 * 1024;
pub const MAX_CWD_BYTES: usize = 4 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 256 * 1024;
pub const MAX_EVENT_LINE_BYTES: usize = 1024 * 1024;
pub const MAX_JOURNAL_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum physical JSONL records inspected during one journal read.
///
/// This exceeds the number of shortest recognized v1 events that fit in the
/// byte window, while bounding CPU spent rejecting malformed short lines.
pub const MAX_JOURNAL_EVENT_LINES: usize = 512 * 1024;
pub const COMPACTED_JOURNAL_TARGET_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_RETAINED_EXECUTIONS: usize = 2_000;
pub(crate) const MAX_JOURNAL_PATH_BYTES: usize = 16 * 1024;
pub(crate) const JOURNAL_LOCK_FILE_NAME: &str = "executions.lock";
/// Maximum bytes in the execution identifier shared with terminal OSC 133
/// metadata and terminal-produced output events.
pub const MAX_EXECUTION_ID_BYTES: usize = 192;
/// Maximum bytes in a persistent terminal-session identifier.
pub const MAX_SESSION_ID_BYTES: usize = 128;
const MAX_JOURNAL_READ_BYTES: u64 = MAX_JOURNAL_FILE_BYTES + MAX_EVENT_LINE_BYTES as u64 + 1;
const JOURNAL_LOCK_TIMEOUT: Duration = Duration::from_secs(2);
const JOURNAL_LOCK_RETRY: Duration = Duration::from_millis(10);
const SAFE_FILE_OPEN_FLAGS: i32 =
    nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK | nix::libc::O_CLOEXEC;

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
struct AppendLineCountCache {
    path: PathBuf,
    device: u64,
    inode: u64,
    scanned_bytes: u64,
    newline_count: usize,
    ends_with_newline: bool,
}

static APPEND_LINE_COUNT_CACHE: Mutex<Option<AppendLineCountCache>> = Mutex::new(None);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExecutionOutput {
    pub text: String,
    pub truncated: bool,
    pub total_bytes: u64,
    pub captured_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ExecutionRecord {
    pub id: String,
    pub session_id: Option<String>,
    pub seq: u64,
    pub command: String,
    pub command_truncated: bool,
    pub cwd: String,
    pub started_at_ms: u64,
    pub exit_code: Option<i32>,
    pub duration_ms: Option<u64>,
    pub cwd_after: Option<String>,
    pub ended_at_ms: Option<u64>,
    pub output: Option<ExecutionOutput>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "event", deny_unknown_fields)]
enum ExecutionEvent {
    #[serde(rename = "start")]
    Start(StartEvent),
    #[serde(rename = "finish")]
    Finish {
        #[serde(alias = "rsh_execution_version")]
        jsh_execution_version: u32,
        id: String,
        exit_code: i32,
        duration_ms: u64,
        cwd_after: String,
        ended_at_ms: u64,
    },
    #[serde(rename = "output")]
    Output {
        #[serde(alias = "rsh_execution_version")]
        jsh_execution_version: u32,
        id: String,
        text: String,
        truncated: bool,
        total_bytes: u64,
        captured_at_ms: u64,
    },
    /// Durable ambiguity marker written only by compaction. Legacy v1 readers
    /// reject this additive event and therefore leave the slot unknown too.
    #[serde(rename = "conflict")]
    Conflict(ConflictEvent),
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct StartEvent {
    #[serde(alias = "rsh_execution_version")]
    jsh_execution_version: u32,
    id: String,
    session_id: Option<String>,
    seq: u64,
    command: String,
    #[serde(default)]
    command_truncated: bool,
    cwd: String,
    started_at_ms: u64,
}

#[derive(Debug, Deserialize)]
struct EventIdentity<'a> {
    #[serde(borrow)]
    event: Cow<'a, str>,
    #[serde(alias = "rsh_execution_version")]
    jsh_execution_version: u32,
    #[serde(borrow)]
    id: Cow<'a, str>,
}

#[derive(Debug, Deserialize)]
struct EventKindVersion<'a> {
    #[serde(borrow)]
    event: Cow<'a, str>,
    #[serde(alias = "rsh_execution_version")]
    jsh_execution_version: u32,
}

#[derive(Debug, Deserialize)]
struct VersionNamePresence {
    #[serde(default, deserialize_with = "present_json_value")]
    jsh_execution_version: bool,
    #[serde(default, deserialize_with = "present_json_value")]
    rsh_execution_version: bool,
}

fn present_json_value<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    serde::de::IgnoredAny::deserialize(deserializer).map(|_| true)
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct ConflictEvent {
    #[serde(alias = "rsh_execution_version")]
    jsh_execution_version: u32,
    id: String,
    slot: ConflictSlot,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ConflictSlot {
    Finish,
    Output,
}

impl ExecutionEvent {
    fn version(&self) -> u32 {
        match self {
            Self::Start(event) => event.jsh_execution_version,
            Self::Finish {
                jsh_execution_version,
                ..
            }
            | Self::Output {
                jsh_execution_version,
                ..
            } => *jsh_execution_version,
            Self::Conflict(event) => event.jsh_execution_version,
        }
    }
}

/// Extract the identity barrier without decoding any other Start metadata.
/// This keeps malformed replacement fields from leaving stale state active.
fn recognized_v1_start_id(line: &[u8]) -> Option<Cow<'_, str>> {
    let identity = serde_json::from_slice::<EventIdentity<'_>>(line).ok()?;
    (identity.event == "start"
        && identity.jsh_execution_version == EXECUTION_JOURNAL_VERSION
        && is_valid_execution_id(&identity.id))
    .then_some(identity.id)
}

fn known_v1_slot_event_has_extra_fields(line: &[u8]) -> bool {
    let Ok(envelope) = serde_json::from_slice::<EventKindVersion<'_>>(line) else {
        return false;
    };
    if envelope.jsh_execution_version != EXECUTION_JOURNAL_VERSION
        || !matches!(envelope.event.as_ref(), "finish" | "output")
    {
        return false;
    }
    let Ok(serde_json::Value::Object(object)) = serde_json::from_slice(line) else {
        return false;
    };
    object.keys().any(|key| {
        !matches!(
            key.as_str(),
            "event" | "jsh_execution_version" | "rsh_execution_version" | "id"
        ) && !match envelope.event.as_ref() {
            "finish" => matches!(
                key.as_str(),
                "exit_code" | "duration_ms" | "cwd_after" | "ended_at_ms"
            ),
            "output" => matches!(
                key.as_str(),
                "text" | "truncated" | "total_bytes" | "captured_at_ms"
            ),
            _ => unreachable!("slot event kind checked above"),
        }
    })
}

fn has_version_alias_collision(line: &[u8]) -> bool {
    let Ok(presence) = serde_json::from_slice::<VersionNamePresence>(line) else {
        return false;
    };
    presence.jsh_execution_version && presence.rsh_execution_version
}

#[derive(Debug, PartialEq, Eq)]
struct FoldedExecution {
    record: ExecutionRecord,
    finish_conflicted: bool,
    output_conflicted: bool,
}

impl FoldedExecution {
    fn new(record: ExecutionRecord) -> Self {
        Self {
            record,
            finish_conflicted: false,
            output_conflicted: false,
        }
    }

    fn apply_finish(
        &mut self,
        exit_code: i32,
        duration_ms: u64,
        cwd_after: String,
        ended_at_ms: u64,
    ) {
        if self.finish_conflicted {
            return;
        }
        if self.record.exit_code.is_none() {
            self.record.exit_code = Some(exit_code);
            self.record.duration_ms = Some(duration_ms);
            self.record.cwd_after = Some(cwd_after);
            self.record.ended_at_ms = Some(ended_at_ms);
        } else if self.record.exit_code != Some(exit_code)
            || self.record.duration_ms != Some(duration_ms)
            || self.record.cwd_after.as_deref() != Some(cwd_after.as_str())
            || self.record.ended_at_ms != Some(ended_at_ms)
        {
            self.poison_finish();
        }
    }

    fn apply_output(&mut self, output: ExecutionOutput) {
        if self.output_conflicted {
            return;
        }
        match self.record.output.as_ref() {
            None => self.record.output = Some(output),
            Some(existing) if existing == &output => {}
            Some(_) => self.poison_output(),
        }
    }

    fn poison_finish(&mut self) {
        self.record.exit_code = None;
        self.record.duration_ms = None;
        self.record.cwd_after = None;
        self.record.ended_at_ms = None;
        self.finish_conflicted = true;
    }

    fn poison_output(&mut self) {
        self.record.output = None;
        self.output_conflicted = true;
    }
}

#[derive(Clone, Debug)]
pub struct ExecutionJournal {
    path: PathBuf,
    lock_path: PathBuf,
    harden_existing_parent: bool,
}

/// Correlation supplied by a supervising Workspace process, never permission
/// inferred from a journal record. Only an executing `-c` invocation uses it.
pub(crate) struct WorkspaceExecution {
    pub journal: ExecutionJournal,
    pub id: String,
    pub session_id: String,
}

impl WorkspaceExecution {
    pub(crate) fn take_from_environment() -> io::Result<Option<Self>> {
        let names = [
            "JSH_WORKSPACE_JOURNAL_PATH",
            "JSH_WORKSPACE_EXECUTION_ID",
            "JSH_WORKSPACE_SESSION_ID",
        ];
        let values = names.map(std::env::var_os);
        if values.iter().all(Option::is_none) {
            return Ok(None);
        }
        // Remove before constructing a ShellState or spawning the approved
        // program, so nested shells cannot inherit this attempt's binding.
        for name in names {
            std::env::remove_var(name);
        }
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid Workspace execution binding",
            )
        };
        let [Some(path), Some(id), Some(session_id)] = values else {
            return Err(invalid());
        };
        let path = PathBuf::from(path);
        let id = id.into_string().map_err(|_| invalid())?;
        let session_id = session_id.into_string().map_err(|_| invalid())?;
        if !path.is_absolute()
            || !is_valid_journal_path(&path)
            || !is_valid_execution_id(&id)
            || !is_valid_session_id(&session_id)
            || id != session_id
        {
            return Err(invalid());
        }
        Ok(Some(Self {
            journal: ExecutionJournal::with_path(path),
            id,
            session_id,
        }))
    }
}

/// Filters for [`ExecutionJournal::query`].
///
/// Chronological records are filtered first, then the newest `limit` are kept.
/// A zero limit returns no records. An empty `cwd` filter is rejected by callers
/// at the parse layer; exact string equality is used against [`ExecutionRecord::cwd`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecutionQuery {
    pub session_id: Option<String>,
    pub cwd: Option<String>,
    pub failed_only: bool,
    pub limit: usize,
}

/// Proof that the interactive executor established this exact Start
/// lifecycle. Keeping the full Start private prevents a later Finish from
/// being correlated by execution ID alone.
#[derive(Clone, Debug)]
pub(crate) struct RecordedExecutionStart(StartEvent);

#[derive(Debug)]
struct CommitStateUnknown(String);

impl std::fmt::Display for CommitStateUnknown {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for CommitStateUnknown {}

fn commit_state_unknown(kind: io::ErrorKind, message: String) -> io::Error {
    io::Error::new(kind, CommitStateUnknown(message))
}

fn is_commit_state_unknown(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|source| source.downcast_ref::<CommitStateUnknown>().is_some())
}

impl ExecutionJournal {
    /// Return the configured journal. `JSH_EXECUTION_JOURNAL` is only an
    /// enable/disable switch; a custom location uses
    /// `JSH_EXECUTION_JOURNAL_PATH`.
    pub fn configured() -> Option<Self> {
        // The journal moved from ~/.local/state/rsh to ~/.local/state/jsh with
        // the 0.2.0 rename, so `exec last-failed` and the terminal integrations
        // would otherwise start from an empty stream.
        crate::config::migrate_legacy_rsh_data();

        if std::env::var("JSH_EXECUTION_JOURNAL")
            .ok()
            .as_deref()
            .is_some_and(env_value_is_false)
        {
            return None;
        }
        let override_path = std::env::var_os("JSH_EXECUTION_JOURNAL_PATH");
        let harden_existing_parent =
            journal_parent_hardening_for_override(override_path.as_deref());
        let path = select_journal_path(override_path)?;
        Some(Self::with_path_policy(path, harden_existing_parent))
    }

    pub fn with_path(path: PathBuf) -> Self {
        Self::with_path_policy(path, false)
    }

    fn with_path_policy(path: PathBuf, harden_existing_parent: bool) -> Self {
        let lock_path = path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(JOURNAL_LOCK_FILE_NAME);
        Self {
            path,
            lock_path,
            harden_existing_parent,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reserve a single supervised attempt under the ordinary journal locks.
    /// A crash leaves this pathname consumed, preventing a silent re-execution.
    pub(crate) fn reserve_new(&self) -> io::Result<()> {
        let lock = self.lock(FlockArg::LockExclusive)?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(SAFE_FILE_OPEN_FLAGS)
            .mode(0o600)
            .open(&self.path)?;
        ensure_regular_file(&file, &self.path)?;
        file.sync_all()?;
        lock._directory.sync_all()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_start(
        &self,
        id: &str,
        session_id: Option<&str>,
        seq: u64,
        command: &str,
        cwd: &str,
        started_at_ms: u64,
    ) -> io::Result<()> {
        let event = validated_start_event(id, session_id, seq, command, cwd, started_at_ms)?;
        self.append_event(ExecutionEvent::Start(event))
    }

    /// Record a Start for the interactive executor, recovering only an exact,
    /// complete terminal record after an indeterminate append result.
    ///
    /// This never appends the Start a second time. A partial tail, duplicate
    /// lifecycle identity, or any later physical event keeps the original
    /// commit-unknown error so the caller cannot attach a Finish to stale data.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_start_reconciled(
        &self,
        id: &str,
        session_id: Option<&str>,
        seq: u64,
        command: &str,
        cwd: &str,
        started_at_ms: u64,
    ) -> io::Result<RecordedExecutionStart> {
        self.record_start_reconciled_with_io(
            id,
            session_id,
            seq,
            command,
            cwd,
            started_at_ms,
            &SyncJournalAppendIo,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn record_start_reconciled_with_io(
        &self,
        id: &str,
        session_id: Option<&str>,
        seq: u64,
        command: &str,
        cwd: &str,
        started_at_ms: u64,
        append_io: &impl JournalAppendIo,
    ) -> io::Result<RecordedExecutionStart> {
        let event = validated_start_event(id, session_id, seq, command, cwd, started_at_ms)?;
        match self.append_event_with_limits_and_io(
            ExecutionEvent::Start(event.clone()),
            MAX_JOURNAL_EVENT_LINES,
            MAX_JOURNAL_FILE_BYTES,
            append_io,
        ) {
            Ok(()) => Ok(RecordedExecutionStart(event)),
            Err(error) if is_commit_state_unknown(&error) => {
                match self.has_exact_terminal_start(&event) {
                    Ok(true) => Ok(RecordedExecutionStart(event)),
                    Ok(false) => Err(error),
                    Err(recovery_error) => Err(commit_state_unknown(
                        recovery_error.kind(),
                        format!(
                            "execution journal Start recovery failed after an unknown append result: {recovery_error}; original error: {error}"
                        ),
                    )),
                }
            }
            Err(error) => Err(error),
        }
    }

    fn has_exact_terminal_start(&self, expected: &StartEvent) -> io::Result<bool> {
        self.ensure_valid_path()?;
        let lock = self.lock(FlockArg::LockShared)?;
        if !exact_terminal_start(&self.path, expected)? {
            return Ok(false);
        }
        // Retry only the durability barriers after proving the exact event is
        // already present. This makes a positive recovery restart-safe without
        // ever rewriting the Start or risking a duplicate lifecycle.
        let file = open_regular_file(&self.path, true, false, false)?;
        file.sync_data()?;
        lock._directory.sync_all()?;
        Ok(true)
    }

    pub fn record_finish(
        &self,
        id: &str,
        exit_code: i32,
        duration_ms: u64,
        cwd_after: &str,
        ended_at_ms: u64,
    ) -> io::Result<()> {
        self.append_event(validated_finish_event(
            id,
            exit_code,
            duration_ms,
            cwd_after,
            ended_at_ms,
        )?)
    }

    /// Record the Finish for an exact interactive Start, recovering only when
    /// the complete Finish is the sole terminal status for that lifecycle and
    /// remains the final physical journal record.
    ///
    /// An indeterminate append is never repeated. A torn or followed record,
    /// a reset Start, or a conflicting/duplicate Finish leaves the original
    /// commit-unknown error visible to the caller.
    pub(crate) fn record_finish_reconciled(
        &self,
        lifecycle: &RecordedExecutionStart,
        exit_code: i32,
        duration_ms: u64,
        cwd_after: &str,
        ended_at_ms: u64,
    ) -> io::Result<()> {
        self.record_finish_reconciled_with_io(
            lifecycle,
            exit_code,
            duration_ms,
            cwd_after,
            ended_at_ms,
            &SyncJournalAppendIo,
        )
    }

    fn record_finish_reconciled_with_io(
        &self,
        lifecycle: &RecordedExecutionStart,
        exit_code: i32,
        duration_ms: u64,
        cwd_after: &str,
        ended_at_ms: u64,
        append_io: &impl JournalAppendIo,
    ) -> io::Result<()> {
        let event = validated_finish_event(
            &lifecycle.0.id,
            exit_code,
            duration_ms,
            cwd_after,
            ended_at_ms,
        )?;
        match self.append_event_with_limits_and_io(
            event.clone(),
            MAX_JOURNAL_EVENT_LINES,
            MAX_JOURNAL_FILE_BYTES,
            append_io,
        ) {
            Ok(()) => Ok(()),
            Err(error) if is_commit_state_unknown(&error) => {
                match self.has_exact_terminal_finish(&lifecycle.0, &event) {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(error),
                    Err(recovery_error) => Err(commit_state_unknown(
                        recovery_error.kind(),
                        format!(
                            "execution journal Finish recovery failed after an unknown append result: {recovery_error}; original error: {error}"
                        ),
                    )),
                }
            }
            Err(error) => Err(error),
        }
    }

    fn has_exact_terminal_finish(
        &self,
        expected_start: &StartEvent,
        expected_finish: &ExecutionEvent,
    ) -> io::Result<bool> {
        self.ensure_valid_path()?;
        let lock = self.lock(FlockArg::LockShared)?;
        if !exact_terminal_finish(&self.path, expected_start, expected_finish)? {
            return Ok(false);
        }
        // The event is already visible. Retry only the durability barriers;
        // never rewrite a terminal status whose append result was unknown.
        let file = open_regular_file(&self.path, true, false, false)?;
        file.sync_data()?;
        lock._directory.sync_all()?;
        Ok(true)
    }

    /// Append terminal-rendered output. This is used by terminal integrations;
    /// jsh itself must not pipe child output because doing so breaks TTY
    /// detection, job control, and full-screen applications.
    pub fn record_output(
        &self,
        id: &str,
        text: &str,
        truncated: bool,
        total_bytes: u64,
        captured_at_ms: u64,
    ) -> io::Result<()> {
        let observed_bytes = u64::try_from(text.len()).unwrap_or(u64::MAX);
        let total_bytes = total_bytes.max(observed_bytes);
        let (mut text, limited) = bounded_text(text, MAX_OUTPUT_BYTES);
        let (truncated, total_bytes) =
            normalize_output_metadata(text.len(), truncated || limited, total_bytes);
        let mut event = ExecutionEvent::Output {
            jsh_execution_version: EXECUTION_JOURNAL_VERSION,
            id: validate_execution_id(id)?.to_string(),
            text: text.clone(),
            truncated,
            total_bytes,
            captured_at_ms,
        };
        // JSON escaping can expand control-heavy text beyond the line limit.
        // Shrink once more rather than writing an unreadable oversized event.
        if serde_json::to_vec(&event).map_err(io::Error::other)?.len() > MAX_EVENT_LINE_BYTES {
            (text, _) = bounded_text(&text, MAX_OUTPUT_BYTES / 2);
            event = ExecutionEvent::Output {
                jsh_execution_version: EXECUTION_JOURNAL_VERSION,
                id: id.to_string(),
                text,
                truncated: true,
                total_bytes,
                captured_at_ms,
            };
        }
        self.append_event(event)
    }

    /// Fold the append-only event stream into one record per execution.
    /// Malformed, oversized, unknown-version, and orphan events are ignored.
    pub fn records(&self) -> io::Result<Vec<ExecutionRecord>> {
        self.ensure_valid_path()?;
        if matches!(
            fs::symlink_metadata(&self.path),
            Err(error) if error.kind() == io::ErrorKind::NotFound
        ) {
            return Ok(Vec::new());
        }
        let _lock = self.lock(FlockArg::LockShared)?;
        match read_records(&self.path) {
            Ok(records) => Ok(records.into_iter().map(|folded| folded.record).collect()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    /// Filter records in chronological order, then keep the latest `limit`.
    pub fn query(&self, query: &ExecutionQuery) -> io::Result<Vec<ExecutionRecord>> {
        let mut records = self.records()?;
        if let Some(session_id) = query.session_id.as_deref() {
            records.retain(|record| record.session_id.as_deref() == Some(session_id));
        }
        if let Some(cwd) = query.cwd.as_deref() {
            records.retain(|record| record.cwd == cwd);
        }
        if query.failed_only {
            records.retain(|record| record.exit_code.is_some_and(|code| code != 0));
        }
        let keep_from = records.len().saturating_sub(query.limit);
        Ok(records.split_off(keep_from))
    }

    /// Return records in chronological order, optionally scoped to one
    /// terminal session. A zero limit returns no records.
    pub fn list(&self, session_id: Option<&str>, limit: usize) -> io::Result<Vec<ExecutionRecord>> {
        self.query(&ExecutionQuery {
            session_id: session_id.map(str::to_string),
            cwd: None,
            failed_only: false,
            limit,
        })
    }

    pub fn show(&self, id: &str) -> io::Result<Option<ExecutionRecord>> {
        self.get(id)
    }

    pub fn get(&self, id: &str) -> io::Result<Option<ExecutionRecord>> {
        Ok(self.records()?.into_iter().find(|record| record.id == id))
    }

    /// Most recent failed execution, optionally scoped by session and/or cwd.
    pub fn last_failed_matching(
        &self,
        session_id: Option<&str>,
        cwd: Option<&str>,
    ) -> io::Result<Option<ExecutionRecord>> {
        let mut records = self.query(&ExecutionQuery {
            session_id: session_id.map(str::to_string),
            cwd: cwd.map(str::to_string),
            failed_only: true,
            limit: 1,
        })?;
        Ok(records.pop())
    }

    pub fn last_failed(&self) -> io::Result<Option<ExecutionRecord>> {
        self.last_failed_matching(None, None)
    }

    fn append_event(&self, event: ExecutionEvent) -> io::Result<()> {
        self.append_event_with_limits(event, MAX_JOURNAL_EVENT_LINES, MAX_JOURNAL_FILE_BYTES)
    }

    fn append_event_with_limits(
        &self,
        event: ExecutionEvent,
        max_event_lines: usize,
        compact_after_bytes: u64,
    ) -> io::Result<()> {
        self.append_event_with_limits_and_io(
            event,
            max_event_lines,
            compact_after_bytes,
            &SyncJournalAppendIo,
        )
    }

    fn append_event_with_limits_and_io(
        &self,
        event: ExecutionEvent,
        max_event_lines: usize,
        compact_after_bytes: u64,
        append_io: &impl JournalAppendIo,
    ) -> io::Result<()> {
        let mut encoded = serde_json::to_vec(&event).map_err(io::Error::other)?;
        if encoded.len() > MAX_EVENT_LINE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "execution journal event exceeds size limit",
            ));
        }
        encoded.push(b'\n');

        let _lock = self.lock(FlockArg::LockExclusive)?;
        let (mut file, created_pathname) = open_or_create_regular_append_file(&self.path)?;
        set_private_open_file_permissions(&file)?;
        let source_len = file.metadata()?.len();
        let exact_line_count = if source_len < max_event_lines as u64 {
            None
        } else {
            Some(count_physical_lines_cached(
                &mut file, &self.path, source_len,
            )?)
        };
        // Check the source before compaction. Otherwise an append could erase
        // ignored physical events and use the smaller replacement to evade the
        // event-count budget.
        if exact_line_count.is_some_and(|line_count| line_count >= max_event_lines) {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "execution journal append exceeds event-count limit",
            ));
        }
        let compacted_before_append = source_len > compact_after_bytes;
        if compacted_before_append {
            drop(file);
            compact_unlocked_with_line_limit(&self.path, max_event_lines)?;
            // Successful compaction must have installed the replacement. Do
            // not silently create a second, unsynced pathname if it vanishes
            // before this reopen.
            file = open_regular_file(&self.path, true, true, false)?;
            set_private_open_file_permissions(&file)?;
        }
        let current_len = file.metadata()?.len();
        // A power loss can leave the prior write without its JSONL newline.
        // Separate that partial record before appending so one torn tail does
        // not consume the first valid event after recovery. The separator is
        // part of the prospective write budget: writing it first must never
        // make the journal unreadable when the event follows.
        let needs_separator = if current_len != 0 {
            file.seek(SeekFrom::End(-1))?;
            let mut last = [0_u8; 1];
            file.read_exact(&mut last)?;
            last[0] != b'\n'
        } else {
            false
        };
        let appended_bytes = encoded.len().saturating_add(usize::from(needs_separator));
        if !journal_append_within_bound(current_len, appended_bytes) {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "execution journal append exceeds reader recovery limit",
            ));
        }
        invalidate_append_line_count_cache(&self.path)?;
        let mut written = 0;
        if needs_separator {
            if let Err(error) = write_all_counted(append_io, &mut file, b"\n", &mut written) {
                return finish_failed_append_write(
                    &self.path,
                    file,
                    created_pathname,
                    written,
                    error,
                );
            }
        }
        if let Err(error) = write_all_counted(append_io, &mut file, &encoded, &mut written) {
            return finish_failed_append_write(&self.path, file, created_pathname, written, error);
        }
        let post_append_len = file
            .metadata()
            .map_err(|error| append_post_write_error("size check", error))?
            .len();
        if post_append_len > compact_after_bytes {
            drop(file);
            compact_unlocked_with_line_limit(&self.path, max_event_lines)
                .map_err(|error| append_post_write_error("post-append compaction", error))?;
            invalidate_append_line_count_cache(&self.path)
                .map_err(|error| append_post_write_error("cache invalidation", error))?;
        } else {
            if !compacted_before_append {
                if let Some(line_count) = exact_line_count {
                    cache_completed_append(&self.path, &file, line_count + 1).map_err(|error| {
                        append_post_write_error("line-count bookkeeping", error)
                    })?;
                }
            }
            // A returned post-write error is deliberately not retried. The
            // interactive facade may only continue this lifecycle after a
            // strict terminal-record recovery proves the exact Start visible.
            append_io
                .sync_data(&file)
                .map_err(|error| append_durability_error("data", error))?;
            if created_pathname {
                append_io
                    .sync_directory(&_lock)
                    .map_err(|error| append_durability_error("directory", error))?;
            }
        }
        Ok(())
    }

    fn lock(&self, arg: FlockArg) -> io::Result<JournalLock> {
        self.ensure_valid_path()?;
        let directory = ensure_journal_parent(&self.path, self.harden_existing_parent)?;
        // Updated peers lock the directory before opening the sidecar, so one
        // cannot rename it and acquire a different lock inode mid-operation.
        let directory = flock_with_timeout(directory, arg, JOURNAL_LOCK_TIMEOUT)?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(SAFE_FILE_OPEN_FLAGS)
            .mode(0o600)
            .open(&self.lock_path)?;
        ensure_regular_file(&file, &self.lock_path)?;
        set_private_open_file_permissions(&file)?;
        let file = flock_with_timeout(file, arg, JOURNAL_LOCK_TIMEOUT)?;
        Ok(JournalLock {
            _directory: directory,
            _file: file,
        })
    }

    fn ensure_valid_path(&self) -> io::Result<()> {
        if is_valid_journal_path(&self.path) {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "execution journal path is invalid or collides with its lock sidecar",
            ))
        }
    }
}

struct JournalLock {
    _directory: Flock<File>,
    _file: Flock<File>,
}

trait JournalAppendIo {
    fn write(&self, file: &mut File, bytes: &[u8]) -> io::Result<usize>;
    fn sync_data(&self, file: &File) -> io::Result<()>;
    fn sync_directory(&self, lock: &JournalLock) -> io::Result<()>;
}

struct SyncJournalAppendIo;

impl JournalAppendIo for SyncJournalAppendIo {
    fn write(&self, file: &mut File, bytes: &[u8]) -> io::Result<usize> {
        file.write(bytes)
    }

    fn sync_data(&self, file: &File) -> io::Result<()> {
        file.sync_data()
    }

    fn sync_directory(&self, lock: &JournalLock) -> io::Result<()> {
        lock._directory.sync_all()
    }
}

fn write_all_counted(
    append_io: &impl JournalAppendIo,
    file: &mut File,
    mut bytes: &[u8],
    written: &mut usize,
) -> io::Result<()> {
    while !bytes.is_empty() {
        match append_io.write(file, bytes) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write the complete execution journal event",
                ));
            }
            Ok(count) if count <= bytes.len() => {
                *written = written.saturating_add(count);
                bytes = &bytes[count..];
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "execution journal writer reported an invalid byte count",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn append_write_error(error: io::Error, written: usize) -> io::Error {
    if written == 0 {
        io::Error::new(
            error.kind(),
            format!("execution journal append failed before writing any bytes: {error}"),
        )
    } else {
        commit_state_unknown(
            error.kind(),
            format!(
                "execution journal append failed after writing a visible prefix; commit state is unknown: {error}"
            ),
        )
    }
}

fn append_durability_error(stage: &str, error: io::Error) -> io::Error {
    commit_state_unknown(
        error.kind(),
        format!(
            "execution journal {stage} durability barrier failed after writing; commit state is unknown: {error}"
        ),
    )
}

fn append_post_write_error(stage: &str, error: io::Error) -> io::Error {
    commit_state_unknown(
        error.kind(),
        format!("execution journal {stage} failed after writing; commit state is unknown: {error}"),
    )
}

fn finish_failed_append_write(
    journal_path: &Path,
    file: File,
    created_pathname: bool,
    written: usize,
    error: io::Error,
) -> io::Result<()> {
    if created_pathname && written == 0 {
        remove_created_empty_journal(journal_path, &file).map_err(|cleanup_error| {
            io::Error::new(
                cleanup_error.kind(),
                format!(
                    "execution journal append failed before writing and its empty pathname could not be removed: {error}; cleanup failed: {cleanup_error}"
                ),
            )
        })?;
    }
    drop(file);
    Err(append_write_error(error, written))
}

fn remove_created_empty_journal(journal_path: &Path, file: &File) -> io::Result<()> {
    let opened = file.metadata()?;
    let named = fs::symlink_metadata(journal_path)?;
    if opened.len() != 0
        || !named.is_file()
        || (opened.dev(), opened.ino()) != (named.dev(), named.ino())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "new execution journal pathname no longer names the empty opened file",
        ));
    }
    fs::remove_file(journal_path)
}

trait CompactionCommitIo {
    fn sync_temporary(&self, file: &File) -> io::Result<()>;
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()>;
    fn sync_directory(&self, directory: &File) -> io::Result<()>;
}

struct SyncCompactionCommitIo;

impl CompactionCommitIo for SyncCompactionCommitIo {
    fn sync_temporary(&self, file: &File) -> io::Result<()> {
        file.sync_all()
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        fs::rename(from, to)
    }

    fn sync_directory(&self, directory: &File) -> io::Result<()> {
        directory.sync_all()
    }
}

fn compaction_commit_unknown(stage: &str, error: io::Error) -> io::Error {
    commit_state_unknown(
        error.kind(),
        format!(
            "execution journal compaction {stage} failed after rename; commit state is unknown: {error}"
        ),
    )
}

fn flock_with_timeout(mut file: File, arg: FlockArg, timeout: Duration) -> io::Result<Flock<File>> {
    let nonblocking = match arg {
        FlockArg::LockShared | FlockArg::LockSharedNonblock => FlockArg::LockSharedNonblock,
        FlockArg::LockExclusive | FlockArg::LockExclusiveNonblock => {
            FlockArg::LockExclusiveNonblock
        }
        FlockArg::Unlock => FlockArg::Unlock,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unsupported execution journal lock mode",
            ));
        }
    };
    let started = Instant::now();
    loop {
        match Flock::lock(file, nonblocking) {
            Ok(lock) => return Ok(lock),
            Err((returned, errno)) => {
                file = returned;
                if errno != nix::errno::Errno::EAGAIN {
                    return Err(io::Error::from_raw_os_error(errno as i32));
                }
                if started.elapsed() >= timeout {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "timed out waiting for execution journal lock",
                    ));
                }
                let remaining = timeout
                    .checked_sub(started.elapsed())
                    .unwrap_or(Duration::ZERO);
                std::thread::sleep(JOURNAL_LOCK_RETRY.min(remaining));
            }
        }
    }
}

fn ensure_journal_parent(path: &Path, harden_existing: bool) -> io::Result<File> {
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
    if !existed || harden_existing {
        directory.set_permissions(fs::Permissions::from_mode(0o700))?;
    }
    ensure_unshared_directory(&directory, parent)?;
    Ok(directory)
}

fn open_regular_file(path: &Path, read: bool, append: bool, create: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(read)
        .append(append)
        .create(create)
        .truncate(false)
        .custom_flags(SAFE_FILE_OPEN_FLAGS)
        .mode(0o600)
        .open(path)?;
    ensure_regular_file(&file, path)?;
    Ok(file)
}

fn open_or_create_regular_append_file(path: &Path) -> io::Result<(File, bool)> {
    let created = OpenOptions::new()
        .read(true)
        .append(true)
        .create_new(true)
        .custom_flags(SAFE_FILE_OPEN_FLAGS)
        .mode(0o600)
        .open(path);
    match created {
        Ok(file) => {
            ensure_regular_file(&file, path)?;
            Ok((file, true))
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            open_regular_file(path, true, true, false).map(|file| (file, false))
        }
        Err(error) => Err(error),
    }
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
    // Do not "repair" a file another account can already have open for
    // writing: chmod cannot revoke that existing descriptor. Owner-only files
    // with extra read bits are tightened to 0600 by the caller after this
    // integrity gate.
    if metadata.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{path:?} is writable by another user or group"),
        ));
    }
    Ok(())
}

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

/// Shared runtime/doctor rule for a journal namespace that no peer can replace.
pub(crate) fn journal_parent_mode_is_safe(mode: u32) -> bool {
    mode & 0o022 == 0
}

fn ensure_unshared_directory(file: &File, path: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;

    let mode = file.metadata()?.mode();
    if !journal_parent_mode_is_safe(mode) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{path:?} is writable by another user or group"),
        ));
    }
    Ok(())
}

fn set_private_open_file_permissions(file: &File) -> io::Result<()> {
    // fchmod updates ctime even when the requested mode is already present.
    // Reads and rejected appends must not manufacture metadata changes on an
    // already-private journal or lockfile.
    if file.metadata()?.permissions().mode() & 0o7777 == 0o600 {
        Ok(())
    } else {
        file.set_permissions(fs::Permissions::from_mode(0o600))
    }
}

pub fn default_journal_path() -> Option<PathBuf> {
    let state_dir = dirs::state_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join(".local").join("state")));
    state_dir.map(|state_dir| state_dir.join("jsh").join("executions.jsonl"))
}

fn journal_parent_hardening_for_override(override_path: Option<&std::ffi::OsStr>) -> bool {
    override_path.is_none() || override_path.is_some_and(std::ffi::OsStr::is_empty)
}

fn select_journal_path(override_path: Option<std::ffi::OsString>) -> Option<PathBuf> {
    let path = match override_path {
        Some(path) if path.is_empty() => default_journal_path()?,
        Some(path) => {
            let path = PathBuf::from(path);
            if !path.is_absolute() {
                return None;
            }
            path
        }
        None => default_journal_path()?,
    };
    is_valid_journal_path(&path).then_some(path)
}

/// Whether a selected execution-journal path matches jterm_core's bounded,
/// terminal-visible file-name boundary. Non-UTF-8 Unix names remain valid as
/// long as their raw bytes contain no ASCII controls.
pub(crate) fn is_valid_journal_path(path: &Path) -> bool {
    let Some(file_name) = path.file_name() else {
        return false;
    };
    if file_name
        .to_str()
        .is_some_and(|name| name.eq_ignore_ascii_case(JOURNAL_LOCK_FILE_NAME))
    {
        return false;
    }
    let bytes = path.as_os_str().as_bytes();
    bytes.len() <= MAX_JOURNAL_PATH_BYTES
        && !bytes.iter().any(|byte| matches!(*byte, 0..=0x1f | 0x7f))
        && !path.to_str().is_some_and(|text| {
            text.chars()
                .any(crate::terminal_text::is_terminal_ambiguous)
        })
}

fn env_value_is_false(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "off" | "false" | "no"
    )
}

pub fn unix_time_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// Generate a compact, OSC-safe correlation ID without adding a UUID
/// dependency. Timestamp, process, session hash, and per-shell sequence make
/// collisions impractical while the value remains non-secret.
pub fn execution_id(session_id: Option<&str>, seq: u64) -> String {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in session_id.unwrap_or("").bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!(
        "jsh-{hash:016x}-{:x}-{:x}-{seq:x}",
        std::process::id(),
        unix_time_ms()
    )
}

fn validated_start_event(
    id: &str,
    session_id: Option<&str>,
    seq: u64,
    command: &str,
    cwd: &str,
    started_at_ms: u64,
) -> io::Result<StartEvent> {
    let (command, command_truncated) = bounded_text(command, MAX_COMMAND_BYTES);
    validate_command_text(&command, MAX_COMMAND_BYTES)?;
    Ok(StartEvent {
        jsh_execution_version: EXECUTION_JOURNAL_VERSION,
        id: validate_execution_id(id)?.to_string(),
        session_id: match session_id {
            Some(id) => Some(validate_session_id(id)?.to_string()),
            None => None,
        },
        seq,
        command,
        command_truncated,
        cwd: validate_cwd(cwd)?.to_string(),
        started_at_ms,
    })
}

fn validated_finish_event(
    id: &str,
    exit_code: i32,
    duration_ms: u64,
    cwd_after: &str,
    ended_at_ms: u64,
) -> io::Result<ExecutionEvent> {
    Ok(ExecutionEvent::Finish {
        jsh_execution_version: EXECUTION_JOURNAL_VERSION,
        id: validate_execution_id(id)?.to_string(),
        exit_code,
        duration_ms,
        cwd_after: validate_cwd(cwd_after)?.to_string(),
        ended_at_ms,
    })
}

fn validate_execution_id(id: &str) -> io::Result<&str> {
    if is_valid_execution_id(id) {
        Ok(id)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid execution ID",
        ))
    }
}

/// Exact correlation-key grammar shared by OSC lifecycle metadata and JSONL.
pub(crate) fn is_valid_execution_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_EXECUTION_ID_BYTES
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn validate_session_id(id: &str) -> io::Result<&str> {
    if is_valid_session_id(id) {
        Ok(id)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid session ID",
        ))
    }
}

/// Exact grammar shared by execution-journal records and OSC 7770 emission.
///
/// Session identifiers are correlation keys, so callers must reject invalid
/// values rather than truncate or escape them into a different valid key.
pub(crate) fn is_valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_SESSION_ID_BYTES
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// Whether a cwd can be shared exactly with terminal and journal consumers.
///
/// A cwd has no truncation marker in schema v1. Silently shortening it would
/// identify a different directory, while controls or invisible formatting
/// could disguise terminal chrome. Callers therefore omit the optional OSC
/// field or reject the journal event unless the exact value passes.
pub(crate) fn is_valid_cwd(cwd: &str) -> bool {
    !cwd.is_empty()
        && cwd.len() <= MAX_CWD_BYTES
        && !cwd.chars().any(crate::terminal_text::is_terminal_ambiguous)
}

fn validate_cwd(cwd: &str) -> io::Result<&str> {
    is_valid_cwd(cwd).then_some(cwd).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "cwd must be exact, bounded, and visually unambiguous",
        )
    })
}

/// Whether command text is exact, bounded, and safe to carry as reviewed
/// metadata. Newline and tab remain structural shell syntax; other controls
/// and invisible formatting cannot enter a terminal or journal display path.
pub(crate) fn is_valid_command_text(command: &str, max_bytes: usize) -> bool {
    !command.is_empty()
        && command.len() <= max_bytes
        && !command.chars().any(|ch| {
            (ch.is_control() && !matches!(ch, '\n' | '\t'))
                || (!ch.is_control() && crate::terminal_text::is_terminal_ambiguous(ch))
        })
}

fn validate_command_text(command: &str, max_bytes: usize) -> io::Result<&str> {
    is_valid_command_text(command, max_bytes)
        .then_some(command)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "command text must be exact, bounded, and visually unambiguous",
            )
        })
}

fn normalize_output_metadata(
    retained_bytes: usize,
    truncated: bool,
    total_bytes: u64,
) -> (bool, u64) {
    let retained_bytes = u64::try_from(retained_bytes).unwrap_or(u64::MAX);
    let total_bytes = total_bytes.max(retained_bytes);
    (truncated || total_bytes > retained_bytes, total_bytes)
}

fn bounded_text(value: &str, max_bytes: usize) -> (String, bool) {
    if value.len() <= max_bytes {
        return (value.to_string(), false);
    }
    let head_budget = max_bytes / 2;
    let tail_budget = max_bytes - head_budget;
    let mut head_end = head_budget;
    while !value.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = value.len() - tail_budget;
    while !value.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let mut result = String::with_capacity(max_bytes);
    result.push_str(&value[..head_end]);
    result.push_str(&value[tail_start..]);
    (result, true)
}

fn journal_append_within_bound(current_bytes: u64, appended_bytes: usize) -> bool {
    current_bytes.saturating_add(u64::try_from(appended_bytes).unwrap_or(u64::MAX))
        <= MAX_JOURNAL_READ_BYTES
}

fn count_physical_lines_cached(
    journal: &mut File,
    journal_path: &Path,
    current_len: u64,
) -> io::Result<usize> {
    let metadata = journal.metadata()?;
    let mut cache = APPEND_LINE_COUNT_CACHE
        .lock()
        .map_err(|_| io::Error::other("journal line-count cache is poisoned"))?;
    let can_resume = cache.as_ref().is_some_and(|cached| {
        cached.path == journal_path
            && cached.device == metadata.dev()
            && cached.inode == metadata.ino()
            && cached.scanned_bytes <= current_len
    });
    let (offset, mut newline_count, mut ends_with_newline) = if can_resume {
        let cached = cache.as_ref().expect("cache presence checked above");
        (
            cached.scanned_bytes,
            cached.newline_count,
            cached.ends_with_newline,
        )
    } else {
        (0, 0, false)
    };

    journal.seek(SeekFrom::Start(offset))?;
    let mut remaining = current_len.saturating_sub(offset);
    let mut buffer = [0_u8; 64 * 1024];
    while remaining != 0 {
        let requested = usize::try_from(remaining.min(buffer.len() as u64)).unwrap_or(buffer.len());
        let read = journal.read(&mut buffer[..requested])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "execution journal changed while counting events",
            ));
        }
        newline_count = newline_count
            .checked_add(buffer[..read].iter().filter(|byte| **byte == b'\n').count())
            .ok_or_else(|| io::Error::other("execution journal event count overflowed"))?;
        ends_with_newline = buffer[read - 1] == b'\n';
        remaining -= read as u64;
    }

    *cache = Some(AppendLineCountCache {
        path: journal_path.to_owned(),
        device: metadata.dev(),
        inode: metadata.ino(),
        scanned_bytes: current_len,
        newline_count,
        ends_with_newline,
    });
    newline_count
        .checked_add(usize::from(current_len != 0 && !ends_with_newline))
        .ok_or_else(|| io::Error::other("execution journal event count overflowed"))
}

fn invalidate_append_line_count_cache(journal_path: &Path) -> io::Result<()> {
    let mut cache = APPEND_LINE_COUNT_CACHE
        .lock()
        .map_err(|_| io::Error::other("journal line-count cache is poisoned"))?;
    if cache
        .as_ref()
        .is_some_and(|cached| cached.path == journal_path)
    {
        *cache = None;
    }
    Ok(())
}

fn cache_completed_append(
    journal_path: &Path,
    journal: &File,
    physical_lines: usize,
) -> io::Result<()> {
    let metadata = journal.metadata()?;
    let mut cache = APPEND_LINE_COUNT_CACHE
        .lock()
        .map_err(|_| io::Error::other("journal line-count cache is poisoned"))?;
    *cache = Some(AppendLineCountCache {
        path: journal_path.to_owned(),
        device: metadata.dev(),
        inode: metadata.ino(),
        scanned_bytes: metadata.len(),
        newline_count: physical_lines,
        ends_with_newline: true,
    });
    Ok(())
}

fn exact_terminal_start(path: &Path, expected: &StartEvent) -> io::Result<bool> {
    let file = open_regular_file(path, true, false, false)?;
    set_private_open_file_permissions(&file)?;
    if file.metadata()?.len() > MAX_JOURNAL_READ_BYTES {
        return Ok(false);
    }
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut bytes_read = 0_u64;
    let mut event_lines = 0usize;
    let mut matching_identities = 0usize;
    let mut terminal_match = false;

    while let Some(within_limit) = read_bounded_line(&mut reader, &mut line, &mut bytes_read)? {
        event_lines = event_lines.checked_add(1).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "execution journal event count overflowed during Start recovery",
            )
        })?;
        if event_lines > MAX_JOURNAL_EVENT_LINES {
            return Ok(false);
        }
        // Only this physical terminal record can authorize the Finish. Any
        // later blank, malformed, conflict, or torn record resets the match.
        terminal_match = false;
        if !within_limit || !line.ends_with(b"\n") {
            continue;
        }
        if jagent::validate_no_duplicate_members(&line).is_err() {
            // Preserve recovery past an older torn line, while failing closed
            // for structurally valid JSON whose identity is ambiguous.
            if serde_json::from_slice::<serde_json::Value>(&line).is_ok() {
                return Ok(false);
            }
            continue;
        }
        if serde_json::from_slice::<EventIdentity<'_>>(&line)
            .ok()
            .is_some_and(|identity| identity.id == expected.id)
        {
            matching_identities = matching_identities.saturating_add(1);
        }
        terminal_match = matches!(
            serde_json::from_slice::<ExecutionEvent>(&line),
            Ok(ExecutionEvent::Start(ref event)) if event == expected
        );
    }

    Ok(terminal_match && matching_identities == 1)
}

fn exact_terminal_finish(
    path: &Path,
    expected_start: &StartEvent,
    expected_finish: &ExecutionEvent,
) -> io::Result<bool> {
    let expected_finish_id = match expected_finish {
        ExecutionEvent::Finish { id, .. } if id == &expected_start.id => id,
        _ => return Ok(false),
    };
    let file = open_regular_file(path, true, false, false)?;
    set_private_open_file_permissions(&file)?;
    if file.metadata()?.len() > MAX_JOURNAL_READ_BYTES {
        return Ok(false);
    }
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut bytes_read = 0_u64;
    let mut event_lines = 0usize;
    let mut exact_starts = 0usize;
    let mut active_expected_start = false;
    let mut matching_finishes = 0usize;
    let mut finish_seen_or_conflicted = false;
    let mut terminal_match = false;

    while let Some(within_limit) = read_bounded_line(&mut reader, &mut line, &mut bytes_read)? {
        event_lines = event_lines.checked_add(1).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "execution journal event count overflowed during Finish recovery",
            )
        })?;
        if event_lines > MAX_JOURNAL_EVENT_LINES {
            return Ok(false);
        }
        // Recovery is authorized only by the final physical record. A blank,
        // malformed, oversized, or torn successor therefore clears the match.
        terminal_match = false;
        if !within_limit || !line.ends_with(b"\n") {
            continue;
        }
        if jagent::validate_no_duplicate_members(&line).is_err() {
            if serde_json::from_slice::<serde_json::Value>(&line).is_ok() {
                return Ok(false);
            }
            continue;
        }

        let recognized_start = recognized_v1_start_id(&line);
        let decoded = serde_json::from_slice::<ExecutionEvent>(&line).ok();
        if recognized_start.as_deref() == Some(expected_start.id.as_str()) {
            // Every recognized same-ID Start is a lifecycle barrier, including
            // one whose remaining metadata is malformed.
            active_expected_start = false;
            finish_seen_or_conflicted = false;
            if matches!(decoded, Some(ExecutionEvent::Start(ref event)) if event == expected_start)
            {
                exact_starts = exact_starts.saturating_add(1);
                active_expected_start = true;
            }
            continue;
        }
        if !active_expected_start
            || serde_json::from_slice::<EventIdentity<'_>>(&line)
                .ok()
                .is_none_or(|identity| identity.id != expected_finish_id.as_str())
        {
            continue;
        }

        match decoded {
            Some(event @ ExecutionEvent::Finish { .. }) => {
                if !finish_seen_or_conflicted && &event == expected_finish {
                    matching_finishes = matching_finishes.saturating_add(1);
                    finish_seen_or_conflicted = true;
                    terminal_match = true;
                } else {
                    // A duplicate exact Finish is folded idempotently, but it
                    // cannot prove that this unknown append was not retried.
                    finish_seen_or_conflicted = true;
                }
            }
            Some(ExecutionEvent::Conflict(ConflictEvent {
                slot: ConflictSlot::Finish,
                ..
            })) => finish_seen_or_conflicted = true,
            _ => {}
        }
    }

    Ok(terminal_match && exact_starts == 1 && matching_finishes == 1 && finish_seen_or_conflicted)
}

fn read_records(path: &Path) -> io::Result<Vec<FoldedExecution>> {
    read_records_with_line_limit(path, MAX_JOURNAL_EVENT_LINES)
}

fn read_records_with_line_limit(
    path: &Path,
    max_event_lines: usize,
) -> io::Result<Vec<FoldedExecution>> {
    read_records_with_line_limit_policy(path, max_event_lines, false)
}

fn read_records_with_line_limit_policy(
    path: &Path,
    max_event_lines: usize,
    strict_compaction: bool,
) -> io::Result<Vec<FoldedExecution>> {
    let file = open_regular_file(path, true, false, false)?;
    set_private_open_file_permissions(&file)?;
    if file.metadata()?.len() > MAX_JOURNAL_READ_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "execution journal exceeds size limit",
        ));
    }
    let mut records = HashMap::<String, FoldedExecution>::new();
    // Keep the working set bounded while preserving the newest start-event
    // chronology. A second start for one ID is authoritative and must move to
    // its new position rather than retaining the first event's eviction age.
    // Retention authority follows physical Start order, never untrusted or
    // reset-prone event timestamps and sequence numbers. The two indexes keep
    // replacement and eviction logarithmic under a hostile event stream.
    let mut record_order = BTreeMap::<usize, String>::new();
    let mut record_positions = HashMap::<String, usize>::new();
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut bytes_read = 0_u64;
    let mut event_lines = 0usize;
    while let Some(within_limit) = read_bounded_line(&mut reader, &mut line, &mut bytes_read)? {
        event_lines = event_lines.checked_add(1).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "execution journal event count overflowed",
            )
        })?;
        if event_lines > max_event_lines {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "execution journal exceeds event-count limit",
            ));
        }
        if !within_limit {
            continue;
        }
        // JSON object identity must be unambiguous before even the lightweight
        // Start envelope can retire an existing lifecycle. This also rejects
        // duplicate unknown members that Serde would otherwise skip while
        // decoding Finish/Output events.
        if jagent::validate_no_duplicate_members(&line).is_err() {
            // A malformed/torn event remains skippable, but compaction must
            // not turn structurally valid duplicate-member JSON into one
            // canonical last-wins interpretation. Value decoding is used only
            // to distinguish valid-but-ambiguous JSON from syntax damage; the
            // decoded tree is discarded without touching lifecycle state.
            if strict_compaction && serde_json::from_slice::<serde_json::Value>(&line).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "execution journal contains ambiguous JSON object members",
                ));
            }
            continue;
        }
        // A recognized v1 Start owns this ID even when strict decoding of its
        // remaining metadata fails. Retire the old lifecycle first so later
        // Finish/Output events cannot bind back to stale command/session data.
        if let Some(id) = recognized_v1_start_id(&line) {
            if records.remove(id.as_ref()).is_some() {
                if let Some(position) = record_positions.remove(id.as_ref()) {
                    record_order.remove(&position);
                }
            }
        }
        let event = match serde_json::from_slice::<ExecutionEvent>(&line) {
            Ok(event) => event,
            Err(_) => {
                if strict_compaction
                    && (known_v1_slot_event_has_extra_fields(&line)
                        || has_version_alias_collision(&line))
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "execution journal event envelope is ambiguous",
                    ));
                }
                continue;
            }
        };
        if event.version() != EXECUTION_JOURNAL_VERSION {
            continue;
        }
        match event {
            ExecutionEvent::Start(StartEvent {
                id,
                session_id,
                seq,
                command,
                command_truncated,
                cwd,
                started_at_ms,
                ..
            }) => {
                if validate_execution_id(&id).is_err()
                    || session_id
                        .as_deref()
                        .is_some_and(|id| validate_session_id(id).is_err())
                    || !is_valid_command_text(&command, MAX_COMMAND_BYTES)
                    || validate_cwd(&cwd).is_err()
                {
                    continue;
                }
                let record = ExecutionRecord {
                    id: id.clone(),
                    session_id,
                    seq,
                    command,
                    command_truncated,
                    cwd,
                    started_at_ms,
                    exit_code: None,
                    duration_ms: None,
                    cwd_after: None,
                    ended_at_ms: None,
                    output: None,
                };
                record_order.insert(event_lines, id.clone());
                record_positions.insert(id.clone(), event_lines);
                records.insert(id, FoldedExecution::new(record));
                while records.len() > MAX_RETAINED_EXECUTIONS {
                    let Some((_, oldest_id)) = record_order.pop_first() else {
                        break;
                    };
                    record_positions.remove(&oldest_id);
                    records.remove(&oldest_id);
                }
            }
            ExecutionEvent::Finish {
                id,
                exit_code,
                duration_ms,
                cwd_after,
                ended_at_ms,
                ..
            } => {
                if validate_execution_id(&id).is_err() || validate_cwd(&cwd_after).is_err() {
                    continue;
                }
                if let Some(record) = records.get_mut(&id) {
                    record.apply_finish(exit_code, duration_ms, cwd_after, ended_at_ms);
                }
            }
            ExecutionEvent::Output {
                id,
                text,
                truncated,
                total_bytes,
                captured_at_ms,
                ..
            } => {
                if validate_execution_id(&id).is_err() || text.len() > MAX_OUTPUT_BYTES {
                    continue;
                }
                if let Some(record) = records.get_mut(&id) {
                    let (truncated, total_bytes) =
                        normalize_output_metadata(text.len(), truncated, total_bytes);
                    record.apply_output(ExecutionOutput {
                        total_bytes,
                        text,
                        truncated,
                        captured_at_ms,
                    });
                }
            }
            ExecutionEvent::Conflict(event) => {
                if validate_execution_id(&event.id).is_err() {
                    continue;
                }
                if let Some(record) = records.get_mut(&event.id) {
                    match event.slot {
                        ConflictSlot::Finish => record.poison_finish(),
                        ConflictSlot::Output => record.poison_output(),
                    }
                }
            }
        }
    }
    let mut ordered_records = Vec::with_capacity(records.len());
    for record in records.into_values() {
        let Some(position) = record_positions.remove(&record.record.id) else {
            return Err(io::Error::other(
                "execution journal retention index became inconsistent",
            ));
        };
        ordered_records.push((position, record));
    }
    ordered_records
        .sort_by(|left, right| (left.0, &left.1.record.id).cmp(&(right.0, &right.1.record.id)));
    Ok(ordered_records
        .into_iter()
        .map(|(_, record)| record)
        .collect())
}

/// Read and, when necessary, discard one JSONL record without allocating more
/// than the public per-event limit. `false` denotes an oversized record.
fn read_bounded_line(
    reader: &mut impl BufRead,
    line: &mut Vec<u8>,
    bytes_read: &mut u64,
) -> io::Result<Option<bool>> {
    line.clear();
    let mut saw_bytes = false;
    let mut oversized = false;
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok(saw_bytes.then_some(!oversized));
        }
        saw_bytes = true;
        let newline = buffer.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(buffer.len(), |index| index + 1);
        if !oversized {
            // The public limit covers the JSON event, not its optional line
            // delimiter.  Counting `+ 1` unconditionally admitted an
            // unterminated event with MAX_EVENT_LINE_BYTES + 1 payload bytes.
            // Discount a newline only when this chunk actually contains one.
            let payload_bytes = consumed.saturating_sub(usize::from(newline.is_some()));
            if line.len().saturating_add(payload_bytes) <= MAX_EVENT_LINE_BYTES {
                line.extend_from_slice(&buffer[..consumed]);
            } else {
                line.clear();
                oversized = true;
            }
        }
        reader.consume(consumed);
        *bytes_read = bytes_read.saturating_add(consumed as u64);
        if *bytes_read > MAX_JOURNAL_READ_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "execution journal grew beyond size limit while being read",
            ));
        }
        if newline.is_some() {
            return Ok(Some(!oversized));
        }
    }
}

#[cfg(test)]
fn compact_unlocked(path: &Path) -> io::Result<()> {
    compact_unlocked_with_line_limit(path, MAX_JOURNAL_EVENT_LINES)
}

fn compact_unlocked_with_line_limit(path: &Path, max_event_lines: usize) -> io::Result<()> {
    compact_unlocked_with_line_limit_and_commit(path, max_event_lines, &SyncCompactionCommitIo)
}

fn compact_unlocked_with_line_limit_and_commit(
    path: &Path,
    max_event_lines: usize,
    commit: &impl CompactionCommitIo,
) -> io::Result<()> {
    // Compaction must first accept the source under the same physical-line
    // budget its output promises to satisfy. Otherwise ignored future events
    // could be erased from an over-budget source and make it appear valid.
    let records = read_records_with_line_limit_policy(path, max_event_lines, true)?;
    let mut retained = Vec::<Vec<u8>>::new();
    let mut retained_bytes = 0usize;
    let mut retained_event_lines = 0usize;
    for record in records.iter().rev().take(MAX_RETAINED_EXECUTIONS) {
        let encoded = encode_compacted_record(record)?;
        if retained_bytes + encoded.len() > COMPACTED_JOURNAL_TARGET_BYTES {
            break;
        }
        retained_event_lines = retained_event_lines
            .checked_add(encoded.iter().filter(|byte| **byte == b'\n').count())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "compacted execution journal event count overflowed",
                )
            })?;
        if retained_event_lines > max_event_lines {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "compacted execution journal exceeds event-count limit",
            ));
        }
        retained_bytes += encoded.len();
        retained.push(encoded);
    }
    let counter = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_extension(format!("tmp.{}.{}", std::process::id(), counter));
    let mut renamed = false;
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
            .mode(0o600)
            .open(&tmp_path)?;
        set_private_open_file_permissions(&file)?;
        for encoded in retained.iter().rev() {
            file.write_all(encoded)?;
        }
        commit.sync_temporary(&file)?;
        commit.rename(&tmp_path, path)?;
        renamed = true;
        let directory = ensure_journal_parent(path, false)
            .map_err(|error| compaction_commit_unknown("parent reopen", error))?;
        commit
            .sync_directory(&directory)
            .map_err(|error| compaction_commit_unknown("parent sync", error))
    })();
    if result.is_err() && !renamed {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

fn encode_compacted_record(folded: &FoldedExecution) -> io::Result<Vec<u8>> {
    let mut encoded = Vec::new();
    let record = &folded.record;
    write_compacted_event(
        &mut encoded,
        &ExecutionEvent::Start(StartEvent {
            jsh_execution_version: EXECUTION_JOURNAL_VERSION,
            id: record.id.clone(),
            session_id: record.session_id.clone(),
            seq: record.seq,
            command: record.command.clone(),
            command_truncated: record.command_truncated,
            cwd: record.cwd.clone(),
            started_at_ms: record.started_at_ms,
        }),
    )?;
    if folded.finish_conflicted {
        write_compacted_event(
            &mut encoded,
            &ExecutionEvent::Conflict(ConflictEvent {
                jsh_execution_version: EXECUTION_JOURNAL_VERSION,
                id: record.id.clone(),
                slot: ConflictSlot::Finish,
            }),
        )?;
    } else if let (Some(exit_code), Some(duration_ms), Some(cwd_after), Some(ended_at_ms)) = (
        record.exit_code,
        record.duration_ms,
        record.cwd_after.clone(),
        record.ended_at_ms,
    ) {
        write_compacted_event(
            &mut encoded,
            &ExecutionEvent::Finish {
                jsh_execution_version: EXECUTION_JOURNAL_VERSION,
                id: record.id.clone(),
                exit_code,
                duration_ms,
                cwd_after,
                ended_at_ms,
            },
        )?;
    }
    if folded.output_conflicted {
        write_compacted_event(
            &mut encoded,
            &ExecutionEvent::Conflict(ConflictEvent {
                jsh_execution_version: EXECUTION_JOURNAL_VERSION,
                id: record.id.clone(),
                slot: ConflictSlot::Output,
            }),
        )?;
    } else if let Some(output) = &record.output {
        write_compacted_event(
            &mut encoded,
            &ExecutionEvent::Output {
                jsh_execution_version: EXECUTION_JOURNAL_VERSION,
                id: record.id.clone(),
                text: output.text.clone(),
                truncated: output.truncated,
                total_bytes: output.total_bytes,
                captured_at_ms: output.captured_at_ms,
            },
        )?;
    }
    Ok(encoded)
}

fn write_compacted_event(file: &mut impl Write, event: &ExecutionEvent) -> io::Result<()> {
    serde_json::to_writer(&mut *file, event).map_err(io::Error::other)?;
    file.write_all(b"\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use nix::sys::stat::Mode;
    use nix::unistd::mkfifo;
    use std::os::unix::fs::symlink;

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum AppendFaultStage {
        WriteAfter(usize),
        DataSync,
        DirectorySync,
    }

    struct FaultingAppendIo {
        stage: AppendFaultStage,
        write_calls: std::cell::Cell<usize>,
        written: std::cell::Cell<usize>,
        data_calls: std::cell::Cell<usize>,
        directory_calls: std::cell::Cell<usize>,
    }

    impl FaultingAppendIo {
        fn new(stage: AppendFaultStage) -> Self {
            Self {
                stage,
                write_calls: std::cell::Cell::new(0),
                written: std::cell::Cell::new(0),
                data_calls: std::cell::Cell::new(0),
                directory_calls: std::cell::Cell::new(0),
            }
        }
    }

    impl JournalAppendIo for FaultingAppendIo {
        fn write(&self, file: &mut File, bytes: &[u8]) -> io::Result<usize> {
            self.write_calls.set(self.write_calls.get() + 1);
            let requested = match self.stage {
                AppendFaultStage::WriteAfter(limit) => {
                    let remaining = limit.saturating_sub(self.written.get());
                    if remaining == 0 {
                        return Err(io::Error::other("injected append-write failure"));
                    }
                    remaining.min(bytes.len())
                }
                AppendFaultStage::DataSync | AppendFaultStage::DirectorySync => bytes.len(),
            };
            let count = file.write(&bytes[..requested])?;
            self.written.set(self.written.get() + count);
            Ok(count)
        }

        fn sync_data(&self, file: &File) -> io::Result<()> {
            self.data_calls.set(self.data_calls.get() + 1);
            if self.stage == AppendFaultStage::DataSync {
                Err(io::Error::other("injected data-sync failure"))
            } else {
                file.sync_data()
            }
        }

        fn sync_directory(&self, lock: &JournalLock) -> io::Result<()> {
            self.directory_calls.set(self.directory_calls.get() + 1);
            if self.stage == AppendFaultStage::DirectorySync {
                Err(io::Error::other("injected directory-sync failure"))
            } else {
                lock._directory.sync_all()
            }
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum CompactionFaultStage {
        TemporarySync,
        Rename,
        DirectorySync,
    }

    struct FaultingCompactionCommitIo {
        stage: CompactionFaultStage,
        temporary_sync_calls: std::cell::Cell<usize>,
        rename_calls: std::cell::Cell<usize>,
        directory_sync_calls: std::cell::Cell<usize>,
    }

    impl FaultingCompactionCommitIo {
        fn new(stage: CompactionFaultStage) -> Self {
            Self {
                stage,
                temporary_sync_calls: std::cell::Cell::new(0),
                rename_calls: std::cell::Cell::new(0),
                directory_sync_calls: std::cell::Cell::new(0),
            }
        }
    }

    impl CompactionCommitIo for FaultingCompactionCommitIo {
        fn sync_temporary(&self, file: &File) -> io::Result<()> {
            self.temporary_sync_calls
                .set(self.temporary_sync_calls.get() + 1);
            if self.stage == CompactionFaultStage::TemporarySync {
                Err(io::Error::other("injected temporary-sync failure"))
            } else {
                file.sync_all()
            }
        }

        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.rename_calls.set(self.rename_calls.get() + 1);
            if self.stage == CompactionFaultStage::Rename {
                Err(io::Error::other("injected rename failure"))
            } else {
                fs::rename(from, to)
            }
        }

        fn sync_directory(&self, directory: &File) -> io::Result<()> {
            self.directory_sync_calls
                .set(self.directory_sync_calls.get() + 1);
            if self.stage == CompactionFaultStage::DirectorySync {
                Err(io::Error::other("injected directory-sync failure"))
            } else {
                directory.sync_all()
            }
        }
    }

    fn journal() -> (tempfile::TempDir, ExecutionJournal) {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let journal = ExecutionJournal::with_path(dir.path().join("executions.jsonl"));
        (dir, journal)
    }

    fn start_event_with_raw_bytes(id: &str, raw_bytes: usize) -> Vec<u8> {
        let prefix = format!(
            "{{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"{id}\",\"session_id\":\"wanted\",\"seq\":9,\"command\":\""
        );
        let suffix = b"\",\"cwd\":\"/new\",\"started_at_ms\":9}";
        assert!(raw_bytes >= prefix.len() + suffix.len());
        let mut event = prefix.into_bytes();
        event.resize(raw_bytes - suffix.len(), b'x');
        event.extend_from_slice(suffix);
        assert_eq!(event.len(), raw_bytes);
        assert!(serde_json::from_slice::<serde_json::Value>(&event).is_ok());
        event
    }

    fn escaped_multibyte_output_event(id: &str, decoded_bytes: usize) -> Vec<u8> {
        let mut event = format!(
            "{{\"jsh_execution_version\":1,\"event\":\"output\",\"id\":\"{id}\",\"text\":\""
        )
        .into_bytes();
        for _ in 0..decoded_bytes / "界".len() {
            event.extend_from_slice(br"\u754c");
        }
        event.resize(event.len() + decoded_bytes % "界".len(), b'x');
        event.extend_from_slice(
            format!(
                "\",\"truncated\":false,\"total_bytes\":{decoded_bytes},\"captured_at_ms\":2}}"
            )
            .as_bytes(),
        );
        event
    }

    fn unknown_event_with_raw_bytes(id: &str, raw_bytes: usize) -> Vec<u8> {
        let prefix = format!(
            "{{\"jsh_execution_version\":1,\"event\":\"future\",\"id\":\"{id}\",\"payload\":\""
        );
        let suffix = b"\"}";
        assert!(raw_bytes >= prefix.len() + suffix.len());
        let mut event = prefix.into_bytes();
        event.resize(raw_bytes - suffix.len(), b'x');
        event.extend_from_slice(suffix);
        assert_eq!(event.len(), raw_bytes);
        event
    }

    fn output_event_with_raw_bytes(id: &str, raw_bytes: usize) -> ExecutionEvent {
        let empty = ExecutionEvent::Output {
            jsh_execution_version: EXECUTION_JOURNAL_VERSION,
            id: id.to_string(),
            text: String::new(),
            truncated: true,
            total_bytes: u64::MAX,
            captured_at_ms: 2,
        };
        let overhead = serde_json::to_vec(&empty).unwrap().len();
        assert!(raw_bytes >= overhead);
        let event = ExecutionEvent::Output {
            jsh_execution_version: EXECUTION_JOURNAL_VERSION,
            id: id.to_string(),
            text: "x".repeat(raw_bytes - overhead),
            truncated: true,
            total_bytes: u64::MAX,
            captured_at_ms: 2,
        };
        assert_eq!(serde_json::to_vec(&event).unwrap().len(), raw_bytes);
        event
    }

    fn assert_unique_jsonl(contents: &[u8]) {
        for line in contents
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            jagent::validate_no_duplicate_members(line).unwrap();
        }
    }

    /// A journal written before the 0.2.0 rename tags every event with
    /// `rsh_execution_version`. Without the serde alias those events fail to
    /// deserialize and a migrated journal reads as empty, so `context
    /// last-failed` loses everything recorded under the old name.
    #[test]
    fn pre_rename_journal_events_are_still_readable() {
        let (_dir, journal) = journal();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(journal.path())
            .unwrap();
        writeln!(file, "{{\"rsh_execution_version\":1,\"event\":\"start\",\"id\":\"rsh-a\",\"session_id\":\"tab-1\",\"seq\":3,\"command\":\"make\",\"cwd\":\"/p\",\"started_at_ms\":10}}").unwrap();
        writeln!(file, "{{\"rsh_execution_version\":1,\"event\":\"finish\",\"id\":\"rsh-a\",\"exit_code\":2,\"duration_ms\":5,\"cwd_after\":\"/p\",\"ended_at_ms\":15}}").unwrap();
        writeln!(file, "{{\"rsh_execution_version\":1,\"event\":\"output\",\"id\":\"rsh-a\",\"text\":\"boom\",\"truncated\":false,\"total_bytes\":4,\"captured_at_ms\":16}}").unwrap();
        drop(file);

        let records = journal.records().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, "rsh-a");
        assert_eq!(records[0].seq, 3);
        assert_eq!(records[0].command, "make");
        assert_eq!(records[0].exit_code, Some(2));
        assert_eq!(records[0].output.as_ref().unwrap().text, "boom");
        assert_eq!(journal.last_failed().unwrap().unwrap().id, "rsh-a");
    }

    #[test]
    fn folds_start_finish_and_terminal_output() {
        let (_dir, journal) = journal();
        journal
            .record_start("jsh-a", Some("tab-1"), 7, "false", "/before", 10)
            .unwrap();
        journal.record_finish("jsh-a", 1, 25, "/after", 35).unwrap();
        journal
            .record_output("jsh-a", "real terminal error", false, 19, 36)
            .unwrap();

        let records = journal.records().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].exit_code, Some(1));
        assert_eq!(records[0].cwd_after.as_deref(), Some("/after"));
        assert_eq!(
            records[0].output.as_ref().unwrap().text,
            "real terminal error"
        );
        assert_eq!(journal.last_failed().unwrap().unwrap().id, "jsh-a");
        assert_eq!(journal.show("jsh-a").unwrap().unwrap().seq, 7);
        assert_eq!(journal.list(Some("tab-1"), 1).unwrap().len(), 1);
        assert!(journal.list(Some("another-tab"), 10).unwrap().is_empty());
    }

    #[test]
    fn chronological_apis_use_physical_order_across_clock_reset_and_ties() {
        let (_dir, journal) = journal();
        for (id, seq, started_at_ms, exit_code) in [
            ("old-high", 99, 999, 9),
            ("z-tie", 1, 1, 7),
            ("a-tie", 1, 1, 0),
        ] {
            journal
                .record_start(id, Some("wanted"), seq, id, "/tmp", started_at_ms)
                .unwrap();
            journal
                .record_finish(id, exit_code, 1, "/tmp", started_at_ms + 1)
                .unwrap();
        }

        let assert_chronology = || {
            assert_eq!(
                journal
                    .records()
                    .unwrap()
                    .iter()
                    .map(|record| record.id.as_str())
                    .collect::<Vec<_>>(),
                ["old-high", "z-tie", "a-tie"]
            );
            assert_eq!(
                journal
                    .list(Some("wanted"), 2)
                    .unwrap()
                    .iter()
                    .map(|record| record.id.as_str())
                    .collect::<Vec<_>>(),
                ["z-tie", "a-tie"]
            );
            assert_eq!(
                journal.last_failed().unwrap().unwrap().id,
                "z-tie",
                "the physically latest failure wins, not the largest timestamp"
            );
        };

        assert_chronology();
        compact_unlocked(journal.path()).unwrap();
        assert_chronology();
    }

    #[test]
    fn output_byte_evidence_cannot_deny_truncation() {
        let (_writer_dir, writer_journal) = journal();
        writer_journal
            .record_start("jsh-writer", None, 1, "true", "/tmp", 1)
            .unwrap();
        writer_journal
            .record_output("jsh-writer", "hi", false, 3, 2)
            .unwrap();

        let writer_output = writer_journal
            .get("jsh-writer")
            .unwrap()
            .unwrap()
            .output
            .unwrap();
        assert!(writer_output.truncated);
        assert_eq!(writer_output.total_bytes, 3);

        let (_reader_dir, reader_journal) = journal();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(reader_journal.path())
            .unwrap();
        writeln!(file, "{{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"jsh-reader\",\"session_id\":null,\"seq\":1,\"command\":\"true\",\"cwd\":\"/tmp\",\"started_at_ms\":1}}").unwrap();
        writeln!(file, "{{\"jsh_execution_version\":1,\"event\":\"output\",\"id\":\"jsh-reader\",\"text\":\"hi\",\"truncated\":false,\"total_bytes\":3,\"captured_at_ms\":2}}").unwrap();
        drop(file);

        let reader_output = reader_journal
            .get("jsh-reader")
            .unwrap()
            .unwrap()
            .output
            .unwrap();
        assert!(reader_output.truncated);
        assert_eq!(reader_output.total_bytes, 3);
    }

    #[test]
    fn a_later_duplicate_start_replaces_lifecycle_and_chronology() {
        let (_dir, journal) = journal();
        journal
            .record_start("jsh-reused", Some("old-tab"), 1, "old", "/old", 10)
            .unwrap();
        journal
            .record_finish("jsh-reused", 9, 5, "/old-after", 15)
            .unwrap();
        journal
            .record_start("jsh-middle", None, 2, "middle", "/middle", 20)
            .unwrap();
        journal
            .record_start("jsh-reused", Some("new-tab"), 3, "new", "/new", 30)
            .unwrap();

        let records = journal.records().unwrap();
        assert_eq!(
            records
                .iter()
                .map(|record| record.id.as_str())
                .collect::<Vec<_>>(),
            ["jsh-middle", "jsh-reused"]
        );
        let replacement = &records[1];
        assert_eq!(replacement.seq, 3);
        assert_eq!(replacement.session_id.as_deref(), Some("new-tab"));
        assert_eq!(replacement.command, "new");
        assert_eq!(replacement.cwd, "/new");
        assert_eq!(replacement.exit_code, None);
        assert!(journal.list(Some("old-tab"), 10).unwrap().is_empty());
    }

    #[test]
    fn conflicting_lifecycle_slots_do_not_resolve_last_wins() {
        let (_dir, journal) = journal();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(journal.path())
            .unwrap();
        writeln!(file, "{{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"jsh-conflict\",\"session_id\":\"tab-1\",\"seq\":1,\"command\":\"true\",\"cwd\":\"/tmp\",\"started_at_ms\":1}}").unwrap();
        for event in [
            "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"jsh-conflict\",\"exit_code\":0,\"duration_ms\":2,\"cwd_after\":\"/tmp\",\"ended_at_ms\":3}",
            "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"jsh-conflict\",\"exit_code\":0,\"duration_ms\":2,\"cwd_after\":\"/tmp\",\"ended_at_ms\":3}",
            "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"jsh-conflict\",\"exit_code\":9,\"duration_ms\":8,\"cwd_after\":\"/other\",\"ended_at_ms\":9}",
            "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"jsh-conflict\",\"exit_code\":0,\"duration_ms\":2,\"cwd_after\":\"/tmp\",\"ended_at_ms\":3}",
            "{\"jsh_execution_version\":1,\"event\":\"output\",\"id\":\"jsh-conflict\",\"text\":\"first\",\"truncated\":false,\"total_bytes\":5,\"captured_at_ms\":4}",
            "{\"jsh_execution_version\":1,\"event\":\"output\",\"id\":\"jsh-conflict\",\"text\":\"first\",\"truncated\":false,\"total_bytes\":5,\"captured_at_ms\":4}",
            "{\"jsh_execution_version\":1,\"event\":\"output\",\"id\":\"jsh-conflict\",\"text\":\"second\",\"truncated\":false,\"total_bytes\":6,\"captured_at_ms\":10}",
            "{\"jsh_execution_version\":1,\"event\":\"output\",\"id\":\"jsh-conflict\",\"text\":\"first\",\"truncated\":false,\"total_bytes\":5,\"captured_at_ms\":4}",
        ] {
            writeln!(file, "{event}").unwrap();
        }
        drop(file);

        let record = journal.get("jsh-conflict").unwrap().unwrap();
        assert_eq!(record.exit_code, None);
        assert_eq!(record.duration_ms, None);
        assert_eq!(record.cwd_after, None);
        assert_eq!(record.ended_at_ms, None);
        assert_eq!(record.output, None);

        let before_compaction = journal.records().unwrap();
        compact_unlocked(journal.path()).unwrap();
        let after_compaction = journal.records().unwrap();
        assert_eq!(after_compaction, before_compaction);

        let compacted = fs::read_to_string(journal.path()).unwrap();
        let compacted_lines = compacted.lines().collect::<Vec<_>>();
        assert_eq!(compacted_lines.len(), 3);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(compacted_lines[1]).unwrap(),
            serde_json::json!({
                "event": "conflict",
                "jsh_execution_version": 1,
                "id": "jsh-conflict",
                "slot": "finish",
            })
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(compacted_lines[2]).unwrap(),
            serde_json::json!({
                "event": "conflict",
                "jsh_execution_version": 1,
                "id": "jsh-conflict",
                "slot": "output",
            })
        );

        let mut file = OpenOptions::new()
            .append(true)
            .open(journal.path())
            .unwrap();
        writeln!(file, "{}", compacted_lines[1]).unwrap();
        writeln!(file, "{}", compacted_lines[2]).unwrap();
        drop(file);
        journal
            .record_finish("jsh-conflict", 0, 2, "/tmp", 3)
            .unwrap();
        journal
            .record_output("jsh-conflict", "first", false, 5, 4)
            .unwrap();
        assert_eq!(journal.records().unwrap(), before_compaction);

        journal
            .record_start("jsh-conflict", Some("tab-1"), 2, "fresh", "/tmp", 20)
            .unwrap();
        let mut file = OpenOptions::new()
            .append(true)
            .open(journal.path())
            .unwrap();
        for malformed in [
            "{\"jsh_execution_version\":1,\"event\":\"conflict\",\"id\":\"jsh-conflict\",\"slot\":\"finish\",\"extra\":true}",
            "{\"jsh_execution_version\":1,\"event\":\"conflict\",\"id\":\"jsh-conflict\",\"slot\":\"unknown\"}",
            "{\"jsh_execution_version\":1,\"event\":\"conflict\",\"id\":\"jsh-conflict\"}",
            "{\"jsh_execution_version\":1,\"event\":\"conflicts\",\"id\":\"jsh-conflict\",\"slot\":\"finish\"}",
            "{\"jsh_execution_version\":99,\"event\":\"conflict\",\"id\":\"jsh-conflict\",\"slot\":\"finish\"}",
            "{\"jsh_execution_version\":1,\"event\":\"conflict\",\"id\":\"bad id\",\"slot\":\"finish\"}",
            "{\"jsh_execution_version\":1,\"event\":\"conflict\",\"id\":\"orphan\",\"slot\":\"finish\"}",
        ] {
            writeln!(file, "{malformed}").unwrap();
        }
        drop(file);
        journal
            .record_finish("jsh-conflict", 7, 2, "/after", 22)
            .unwrap();
        journal
            .record_output("jsh-conflict", "exact", false, 5, 23)
            .unwrap();

        let reset = journal.get("jsh-conflict").unwrap().unwrap();
        assert_eq!(reset.seq, 2);
        assert_eq!(reset.command, "fresh");
        assert_eq!(reset.exit_code, Some(7));
        assert_eq!(reset.duration_ms, Some(2));
        assert_eq!(reset.cwd_after.as_deref(), Some("/after"));
        assert_eq!(reset.ended_at_ms, Some(22));
        assert_eq!(
            reset.output.as_ref().map(|output| output.text.as_str()),
            Some("exact")
        );
    }

    #[test]
    fn known_extra_fields_block_compaction_but_unknown_events_remain_skippable() {
        let (_dir, strict_journal) = journal();
        fs::write(
            strict_journal.path(),
            concat!(
                "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"strict-known\",\"session_id\":\"wanted\",\"seq\":1,\"command\":\"true\",\"cwd\":\"/tmp\",\"started_at_ms\":1}\n",
                "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"strict-known\",\"session_id\":\"other\",\"exit_code\":91,\"duration_ms\":91,\"cwd_after\":\"/wrong\",\"ended_at_ms\":91}\n",
                "{\"jsh_execution_version\":1,\"event\":\"output\",\"id\":\"strict-known\",\"execution_id\":\"other\",\"text\":\"wrong\",\"truncated\":false,\"total_bytes\":5,\"captured_at_ms\":92}\n",
                "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"strict-known\",\"exit_code\":7,\"duration_ms\":2,\"cwd_after\":\"/after\",\"ended_at_ms\":3}\n",
                "{\"jsh_execution_version\":1,\"event\":\"output\",\"id\":\"strict-known\",\"text\":\"exact\",\"truncated\":false,\"total_bytes\":5,\"captured_at_ms\":4}\n"
            ),
        )
        .unwrap();
        fs::set_permissions(strict_journal.path(), fs::Permissions::from_mode(0o600)).unwrap();

        let record = strict_journal.get("strict-known").unwrap().unwrap();
        assert_eq!(record.exit_code, Some(7));
        assert_eq!(
            record.output.as_ref().map(|output| output.text.as_str()),
            Some("exact")
        );
        let directory_entries = |path: &Path| {
            let mut entries = fs::read_dir(path)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>();
            entries.sort();
            entries
        };
        let bytes_before = fs::read(strict_journal.path()).unwrap();
        let identity_before = fs::metadata(strict_journal.path()).unwrap();
        let entries_before = directory_entries(strict_journal.path().parent().unwrap());
        let error = compact_unlocked(strict_journal.path()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(strict_journal.path()).unwrap(), bytes_before);
        let identity_after = fs::metadata(strict_journal.path()).unwrap();
        assert_eq!(
            (identity_after.dev(), identity_after.ino()),
            (identity_before.dev(), identity_before.ino())
        );
        let entries_after = directory_entries(strict_journal.path().parent().unwrap());
        assert_eq!(entries_after, entries_before);

        let (_vendor_dir, vendor_journal) = journal();
        fs::write(
            vendor_journal.path(),
            concat!(
                "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"vendor-safe\",\"session_id\":\"wanted\",\"seq\":2,\"command\":\"true\",\"cwd\":\"/tmp\",\"started_at_ms\":5}\n",
                "{\"jsh_execution_version\":1,\"event\":\"vendor_extension\",\"id\":\"vendor-safe\",\"session_id\":\"other\",\"execution_id\":\"other\",\"exit_code\":90,\"text\":\"ignored\"}\n",
                "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"vendor-safe\",\"exit_code\":0,\"duration_ms\":2,\"cwd_after\":\"/after\",\"ended_at_ms\":7}\n",
                "{\"jsh_execution_version\":1,\"event\":\"output\",\"id\":\"vendor-safe\",\"text\":\"kept\",\"truncated\":false,\"total_bytes\":4,\"captured_at_ms\":8}\n"
            ),
        )
        .unwrap();
        fs::set_permissions(vendor_journal.path(), fs::Permissions::from_mode(0o600)).unwrap();
        let vendor_before = vendor_journal.records().unwrap();
        compact_unlocked(vendor_journal.path()).unwrap();
        assert_eq!(vendor_journal.records().unwrap(), vendor_before);
        assert!(!fs::read_to_string(vendor_journal.path())
            .unwrap()
            .contains("vendor_extension"));
    }

    #[test]
    fn compaction_preserves_restart_reset_generation() {
        let (_dir, journal) = journal();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(journal.path())
            .unwrap();
        file.write_all(
            concat!(
                "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"jsh-restarted\",\"session_id\":\"wanted\",\"seq\":90,\"command\":\"old\",\"cwd\":\"/old\",\"started_at_ms\":900}\n",
                "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"jsh-restarted\",\"exit_code\":9,\"duration_ms\":8,\"cwd_after\":\"/old-after\",\"ended_at_ms\":908}\n",
                "{\"jsh_execution_version\":1,\"event\":\"output\",\"id\":\"jsh-restarted\",\"text\":\"old output\",\"truncated\":false,\"total_bytes\":10,\"captured_at_ms\":909}\n",
                "{\"jsh_execution_version\":1,\"event\":\"conflict\",\"id\":\"jsh-restarted\",\"slot\":\"finish\"}\n",
                "{\"jsh_execution_version\":1,\"event\":\"conflict\",\"id\":\"jsh-restarted\",\"slot\":\"output\"}\n",
                "{\"jsh_execution_version\":2,\"event\":\"start\",\"id\":\"jsh-restarted\",\"session_id\":\"wanted\",\"seq\":0,\"command\":\"future\",\"cwd\":\"/future\",\"started_at_ms\":0}\n",
                "{\"jsh_execution_version\":1,\"event\":\"future\",\"id\":\"jsh-restarted\",\"payload\":true}\n",
                "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"jsh-restarted\",\"session_id\":\"wanted\",\"seq\":1,\"command\":\"new\",\"cwd\":\"/new\",\"started_at_ms\":10}\n"
            )
            .as_bytes(),
        )
        .unwrap();
        drop(file);

        let before = read_records(journal.path()).unwrap();
        assert_eq!(before.len(), 1);
        let restarted = &before[0];
        assert_eq!(restarted.record.seq, 1);
        assert_eq!(restarted.record.started_at_ms, 10);
        assert_eq!(restarted.record.command, "new");
        assert_eq!(restarted.record.cwd, "/new");
        assert_eq!(restarted.record.exit_code, None);
        assert_eq!(restarted.record.output, None);
        assert!(!restarted.finish_conflicted);
        assert!(!restarted.output_conflicted);

        compact_unlocked(journal.path()).unwrap();
        let compacted = fs::read(journal.path()).unwrap();
        assert_unique_jsonl(&compacted);
        assert_eq!(compacted.split(|byte| *byte == b'\n').count(), 2);
        let compacted_text = String::from_utf8(compacted).unwrap();
        assert!(!compacted_text.contains("old output"));
        assert!(!compacted_text.contains("/old"));
        assert!(!compacted_text.contains("\"event\":\"conflict\""));
        assert!(!compacted_text.contains("\"event\":\"future\""));
        assert!(!compacted_text.contains("\"jsh_execution_version\":2"));
        assert_eq!(read_records(journal.path()).unwrap(), before);

        journal
            .record_finish("jsh-restarted", 7, 2, "/new-after", 20)
            .unwrap();
        journal
            .record_output("jsh-restarted", "new output", false, 10, 21)
            .unwrap();
        let rebound = journal.get("jsh-restarted").unwrap().unwrap();
        assert_eq!(rebound.command, "new");
        assert_eq!(rebound.exit_code, Some(7));
        assert_eq!(rebound.duration_ms, Some(2));
        assert_eq!(rebound.cwd_after.as_deref(), Some("/new-after"));
        assert_eq!(rebound.ended_at_ms, Some(20));
        assert_eq!(
            rebound.output.as_ref().map(|output| output.text.as_str()),
            Some("new output")
        );
    }

    #[test]
    fn recognized_start_ids_barrier_invalid_replacement_lifecycles() {
        let (_dir, journal) = journal();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(journal.path())
            .unwrap();
        let valid_start = |id: &str, seq: u64| {
            serde_json::json!({
                "jsh_execution_version": 1,
                "event": "start",
                "id": id,
                "session_id": "wanted",
                "seq": seq,
                "command": "old",
                "cwd": "/old",
                "started_at_ms": seq,
            })
        };
        let finish = |id: &str| {
            serde_json::json!({
                "jsh_execution_version": 1,
                "event": "finish",
                "id": id,
                "exit_code": 9,
                "duration_ms": 1,
                "cwd_after": "/after",
                "ended_at_ms": 99,
            })
        };
        let mut replacements = vec![
            (
                "bad-session",
                serde_json::json!({
                    "jsh_execution_version": 1,
                    "event": "start",
                    "id": "bad-session",
                    "session_id": "bad session",
                    "seq": 10,
                    "command": "new",
                    "cwd": "/new",
                    "started_at_ms": 10,
                }),
            ),
            (
                "bad-command",
                serde_json::json!({
                    "jsh_execution_version": 1,
                    "event": "start",
                    "id": "bad-command",
                    "session_id": "wanted",
                    "seq": 11,
                    "command": "hidden\u{202e}command",
                    "cwd": "/new",
                    "started_at_ms": 11,
                }),
            ),
            (
                "bad-cwd",
                serde_json::json!({
                    "jsh_execution_version": 1,
                    "event": "start",
                    "id": "bad-cwd",
                    "session_id": "wanted",
                    "seq": 12,
                    "command": "new",
                    "cwd": "",
                    "started_at_ms": 12,
                }),
            ),
            (
                "bad-type",
                serde_json::json!({
                    "jsh_execution_version": 1,
                    "event": "start",
                    "id": "bad-type",
                    "session_id": "wanted",
                    "seq": "13",
                    "command": "new",
                    "cwd": "/new",
                    "started_at_ms": 13,
                }),
            ),
            (
                "extra-field",
                serde_json::json!({
                    "jsh_execution_version": 1,
                    "event": "start",
                    "id": "extra-field",
                    "session_id": "wanted",
                    "seq": 14,
                    "command": "new",
                    "cwd": "/new",
                    "started_at_ms": 14,
                    "extra": true,
                }),
            ),
            (
                "legacy-barrier",
                serde_json::json!({
                    "rsh_execution_version": 1,
                    "event": "start",
                    "id": "legacy-barrier",
                    "session_id": "wanted",
                    "seq": 15,
                    "command": "new",
                    "cwd": "",
                    "started_at_ms": 15,
                }),
            ),
        ];
        replacements.push((
            "oversized-command",
            serde_json::json!({
                "jsh_execution_version": 1,
                "event": "start",
                "id": "oversized-command",
                "session_id": "wanted",
                "seq": 16,
                "command": "x".repeat(MAX_COMMAND_BYTES + 1),
                "cwd": "/new",
                "started_at_ms": 16,
            }),
        ));

        for (index, (id, replacement)) in replacements.iter().enumerate() {
            writeln!(file, "{}", valid_start(id, index as u64 + 1)).unwrap();
            writeln!(file, "{replacement}").unwrap();
            writeln!(file, "{}", finish(id)).unwrap();
        }
        writeln!(file, "{}", valid_start("escaped-id", 17)).unwrap();
        writeln!(file, "{{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"escaped\\u002did\",\"session_id\":\"wanted\",\"seq\":17,\"command\":\"new\",\"cwd\":\"\",\"started_at_ms\":17}}").unwrap();
        writeln!(file, "{}", finish("escaped-id")).unwrap();

        writeln!(file, "{}", valid_start("survivor", 20)).unwrap();
        for ignored in [
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"session_id\":\"wanted\",\"seq\":21,\"command\":\"missing id\",\"cwd\":\"/new\",\"started_at_ms\":21}",
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":7,\"session_id\":\"wanted\",\"seq\":22,\"command\":\"wrong id type\",\"cwd\":\"/new\",\"started_at_ms\":22}",
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"survivor \" ,\"session_id\":\"wanted\",\"seq\":22,\"command\":\"invalid id\",\"cwd\":\"/new\",\"started_at_ms\":22}",
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"survivor\"",
            "{\"jsh_execution_version\":99,\"event\":\"start\",\"id\":\"survivor\",\"session_id\":\"wanted\",\"seq\":23,\"command\":\"future\",\"cwd\":\"/new\",\"started_at_ms\":23}",
            "{\"jsh_execution_version\":1,\"event\":\"future-start\",\"id\":\"survivor\",\"session_id\":\"wanted\",\"seq\":24,\"command\":\"extension\",\"cwd\":\"/new\",\"started_at_ms\":24}",
        ] {
            writeln!(file, "{ignored}").unwrap();
        }
        writeln!(file, "{}", finish("survivor")).unwrap();
        drop(file);

        let before_compaction = journal.records().unwrap();
        assert_eq!(before_compaction.len(), 1);
        assert_eq!(before_compaction[0].id, "survivor");
        assert_eq!(before_compaction[0].exit_code, Some(9));

        compact_unlocked(journal.path()).unwrap();
        assert_eq!(journal.records().unwrap(), before_compaction);
        let compacted = fs::read_to_string(journal.path()).unwrap();
        for (id, _) in &replacements {
            assert!(
                !compacted.contains(id),
                "stale id survived compaction: {id}"
            );
        }
        assert!(!compacted.contains("escaped-id"));

        journal
            .record_start("bad-cwd", Some("wanted"), 30, "fresh", "/fresh", 30)
            .unwrap();
        journal
            .record_finish("bad-cwd", 0, 1, "/fresh", 31)
            .unwrap();
        let revived = journal.records().unwrap();
        assert_eq!(
            revived
                .iter()
                .map(|record| record.id.as_str())
                .collect::<Vec<_>>(),
            ["survivor", "bad-cwd"]
        );
        assert_eq!(revived[1].command, "fresh");
    }

    /// Golden event emitted by `jterm_core::execution_journal`. Keep this
    /// independent of jsh's private `ExecutionEvent` serializer so a field or
    /// tag drift on either side breaks an explicit interoperability test.
    #[test]
    fn folds_jterm_core_v1_output_event_fixture() {
        let (_dir, journal) = journal();
        journal
            .record_start(
                "jsh-core-fixture",
                Some("tab-1"),
                9,
                "printf one\nprintf two",
                "/tmp",
                10,
            )
            .unwrap();
        let mut file = OpenOptions::new()
            .append(true)
            .open(journal.path())
            .unwrap();
        writeln!(file, "{{\"jsh_execution_version\":1,\"event\":\"output\",\"id\":\"jsh-core-fixture\",\"text\":\"one\\ntwo\",\"truncated\":false,\"total_bytes\":1,\"captured_at_ms\":12}}").unwrap();
        drop(file);

        let record = journal.get("jsh-core-fixture").unwrap().unwrap();
        assert_eq!(record.command, "printf one\nprintf two");
        let output = record.output.unwrap();
        assert_eq!(output.text, "one\ntwo");
        // Match jterm_core: a producer cannot claim fewer source bytes than
        // the exact UTF-8 payload retained in the event.
        assert_eq!(output.total_bytes, 7);
    }

    #[test]
    fn public_journal_contract_values_match_jterm_core_v1() {
        assert_eq!(EXECUTION_JOURNAL_VERSION, 1);
        assert_eq!(MAX_EVENT_LINE_BYTES, 1024 * 1024);
        assert_eq!(MAX_EXECUTION_ID_BYTES, 192);
        assert_eq!(MAX_SESSION_ID_BYTES, 128);
        assert_eq!(MAX_COMMAND_BYTES, 64 * 1024);
        assert_eq!(MAX_CWD_BYTES, 4 * 1024);
        assert_eq!(MAX_OUTPUT_BYTES, 256 * 1024);
        assert_eq!(MAX_JOURNAL_FILE_BYTES, 32 * 1024 * 1024);
        assert_eq!(MAX_JOURNAL_EVENT_LINES, 512 * 1024);
        assert_eq!(MAX_RETAINED_EXECUTIONS, 2_000);
    }

    #[test]
    fn malformed_unknown_and_orphan_events_are_ignored() {
        let (_dir, journal) = journal();
        journal
            .record_start("jsh-good", None, 1, "echo ok", "/tmp", 1)
            .unwrap();
        let mut file = OpenOptions::new()
            .append(true)
            .open(journal.path())
            .unwrap();
        writeln!(file, "not json").unwrap();
        writeln!(file, "{{\"jsh_execution_version\":99,\"event\":\"start\",\"id\":\"future\",\"session_id\":null,\"seq\":2,\"command\":\"x\",\"cwd\":\"/\",\"started_at_ms\":2}}").unwrap();
        writeln!(file, "{{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"orphan\",\"exit_code\":1,\"duration_ms\":1,\"cwd_after\":\"/\",\"ended_at_ms\":2}}").unwrap();
        assert_eq!(journal.records().unwrap().len(), 1);
    }

    #[test]
    fn append_after_a_torn_tail_preserves_the_new_event() {
        let (_dir, journal) = journal();
        fs::write(journal.path(), br#"{"event":"start"#).unwrap();
        fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o600)).unwrap();

        journal
            .record_start("jsh-after-torn", None, 1, "echo recovered", "/tmp", 1)
            .unwrap();

        let records = journal.records().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, "jsh-after-torn");
    }

    #[test]
    fn torn_tail_separator_is_counted_before_mutating_the_journal() {
        let (_dir, journal) = journal();
        let original_len = MAX_JOURNAL_FILE_BYTES as usize;
        fs::write(journal.path(), vec![b'x'; original_len]).unwrap();
        fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o600)).unwrap();
        let event = output_event_with_raw_bytes("jsh-hard-bound", MAX_EVENT_LINE_BYTES);

        let error = journal.append_event(event).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        let unchanged = fs::read(journal.path()).unwrap();
        assert_eq!(unchanged.len(), original_len);
        assert!(unchanged.iter().all(|byte| *byte == b'x'));
    }

    #[test]
    fn exact_reader_bound_is_accepted_before_post_append_compaction() {
        let (_dir, journal) = journal();
        let event = output_event_with_raw_bytes("jsh-exact-bound", MAX_EVENT_LINE_BYTES);
        let append_bytes = MAX_EVENT_LINE_BYTES as u64 + 1;
        let original_len = MAX_JOURNAL_READ_BYTES - append_bytes - 1;
        assert_eq!(original_len, MAX_JOURNAL_FILE_BYTES - 1);
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(journal.path())
            .unwrap();
        file.set_len(original_len).unwrap();
        drop(file);

        journal.append_event(event).unwrap();

        // The append reaches the exact read ceiling, then compaction consumes
        // it successfully. The oversized orphan output retains no state.
        assert_eq!(fs::metadata(journal.path()).unwrap().len(), 0);
        assert!(journal.records().unwrap().is_empty());
    }

    #[test]
    fn append_recomputes_separator_and_budget_after_pre_compaction() {
        let (_dir, journal) = journal();
        let start = ExecutionEvent::Start(StartEvent {
            jsh_execution_version: EXECUTION_JOURNAL_VERSION,
            id: "jsh-recomputed-bound".into(),
            session_id: None,
            seq: 1,
            command: "true".into(),
            command_truncated: false,
            cwd: "/tmp".into(),
            started_at_ms: 1,
        });
        let mut source = serde_json::to_vec(&start).unwrap();
        source.push(b'\n');
        source.resize(MAX_JOURNAL_FILE_BYTES as usize + 1, b'x');
        fs::write(journal.path(), source).unwrap();
        fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o600)).unwrap();

        journal
            .record_finish("jsh-recomputed-bound", 7, 2, "/tmp", 3)
            .unwrap();

        let compacted = fs::read_to_string(journal.path()).unwrap();
        assert_eq!(compacted.lines().count(), 2);
        assert!(!compacted.contains("\n\n"));
        let record = journal.get("jsh-recomputed-bound").unwrap().unwrap();
        assert_eq!(record.exit_code, Some(7));
        assert_eq!(record.duration_ms, Some(2));
    }

    #[test]
    fn append_durability_errors_report_unknown_visible_state_without_retry() {
        let start = |id: &str| {
            ExecutionEvent::Start(StartEvent {
                jsh_execution_version: EXECUTION_JOURNAL_VERSION,
                id: id.into(),
                session_id: Some("wanted".into()),
                seq: 1,
                command: "true".into(),
                command_truncated: false,
                cwd: "/tmp".into(),
                started_at_ms: 1,
            })
        };

        let (_data_dir, data_journal) = journal();
        let data_fault = FaultingAppendIo::new(AppendFaultStage::DataSync);
        let error = data_journal
            .append_event_with_limits_and_io(
                start("data-fault"),
                MAX_JOURNAL_EVENT_LINES,
                u64::MAX,
                &data_fault,
            )
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(error.to_string().contains("commit state is unknown"));
        assert_eq!(data_fault.data_calls.get(), 1);
        assert_eq!(data_fault.directory_calls.get(), 0);
        assert_eq!(
            fs::read_to_string(data_journal.path())
                .unwrap()
                .lines()
                .count(),
            1,
            "the writer must not retry after a post-write barrier failure"
        );
        assert_eq!(data_journal.records().unwrap()[0].id, "data-fault");

        let (_directory_dir, directory_journal) = journal();
        let directory_fault = FaultingAppendIo::new(AppendFaultStage::DirectorySync);
        let error = directory_journal
            .append_event_with_limits_and_io(
                start("directory-fault"),
                MAX_JOURNAL_EVENT_LINES,
                u64::MAX,
                &directory_fault,
            )
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(error.to_string().contains("commit state is unknown"));
        assert_eq!(directory_fault.data_calls.get(), 1);
        assert_eq!(directory_fault.directory_calls.get(), 1);
        assert_eq!(
            fs::read_to_string(directory_journal.path())
                .unwrap()
                .lines()
                .count(),
            1
        );

        let existing_path = FaultingAppendIo::new(AppendFaultStage::DirectorySync);
        directory_journal
            .append_event_with_limits_and_io(
                ExecutionEvent::Finish {
                    jsh_execution_version: EXECUTION_JOURNAL_VERSION,
                    id: "directory-fault".into(),
                    exit_code: 7,
                    duration_ms: 2,
                    cwd_after: "/tmp".into(),
                    ended_at_ms: 3,
                },
                MAX_JOURNAL_EVENT_LINES,
                u64::MAX,
                &existing_path,
            )
            .unwrap();
        assert_eq!(existing_path.data_calls.get(), 1);
        assert_eq!(
            existing_path.directory_calls.get(),
            0,
            "an existing pathname needs only the data barrier"
        );
        let record = directory_journal.get("directory-fault").unwrap().unwrap();
        assert_eq!(record.exit_code, Some(7));
        assert_eq!(
            fs::read_to_string(directory_journal.path())
                .unwrap()
                .lines()
                .count(),
            2,
            "neither barrier path retries an event internally"
        );
    }

    #[test]
    fn reconciled_start_distinguishes_a_complete_tail_from_a_torn_tail() {
        let (_pre_write_directory, pre_write_journal) = journal();
        let pre_write = FaultingAppendIo::new(AppendFaultStage::WriteAfter(0));
        let error = pre_write_journal
            .record_start_reconciled_with_io(
                "pre-write-start",
                Some("wanted"),
                6,
                "never written",
                "/tmp",
                9,
                &pre_write,
            )
            .unwrap_err();
        assert!(!is_commit_state_unknown(&error));
        assert!(!pre_write_journal.path().exists());
        assert_eq!(pre_write.written.get(), 0);
        assert_eq!(pre_write.data_calls.get(), 0);
        assert_eq!(pre_write.directory_calls.get(), 0);

        let (_data_directory, data_journal) = journal();
        let data_fault = FaultingAppendIo::new(AppendFaultStage::DataSync);
        data_journal
            .record_start_reconciled_with_io(
                "data-recovered-start",
                Some("wanted"),
                6,
                "data recovery",
                "/tmp",
                9,
                &data_fault,
            )
            .unwrap();
        assert_eq!(data_fault.data_calls.get(), 1);
        assert_eq!(data_fault.directory_calls.get(), 0);
        assert_eq!(data_journal.records().unwrap().len(), 1);

        let (_directory, recovered_journal) = journal();
        let directory_fault = FaultingAppendIo::new(AppendFaultStage::DirectorySync);

        recovered_journal
            .record_start_reconciled_with_io(
                "recovered-start",
                Some("wanted"),
                7,
                "secret command",
                "/tmp",
                10,
                &directory_fault,
            )
            .unwrap();

        assert_eq!(directory_fault.data_calls.get(), 1);
        assert_eq!(directory_fault.directory_calls.get(), 1);
        assert_eq!(
            fs::read_to_string(recovered_journal.path())
                .unwrap()
                .lines()
                .count(),
            1
        );
        let reopened = ExecutionJournal::with_path(recovered_journal.path().to_owned());
        reopened
            .record_finish("recovered-start", 7, 2, "/after", 12)
            .unwrap();
        let record = reopened.get("recovered-start").unwrap().unwrap();
        assert_eq!(record.command, "secret command");
        assert_eq!(record.exit_code, Some(7));
        assert_eq!(
            fs::read_to_string(recovered_journal.path())
                .unwrap()
                .lines()
                .count(),
            2
        );

        let (_torn_directory, torn) = journal();
        let partial = FaultingAppendIo::new(AppendFaultStage::WriteAfter(12));
        let error = torn
            .record_start_reconciled_with_io(
                "torn-start",
                Some("wanted"),
                8,
                "must not be rebound",
                "/tmp",
                20,
                &partial,
            )
            .unwrap_err();
        assert!(is_commit_state_unknown(&error));
        assert_eq!(partial.written.get(), 12);
        assert_eq!(partial.data_calls.get(), 0);
        assert_eq!(partial.directory_calls.get(), 0);
        assert!(!fs::read(torn.path()).unwrap().ends_with(b"\n"));
        let reopened = ExecutionJournal::with_path(torn.path().to_owned());
        assert!(reopened.records().unwrap().is_empty());
    }

    #[test]
    fn start_recovery_requires_one_exact_complete_terminal_identity() {
        let expected = validated_start_event(
            "strict-recovery",
            Some("wanted"),
            9,
            "expected command",
            "/tmp",
            30,
        )
        .unwrap();
        let encode = |event: ExecutionEvent| {
            let mut line = serde_json::to_vec(&event).unwrap();
            line.push(b'\n');
            line
        };
        let exact = encode(ExecutionEvent::Start(expected.clone()));
        let check = |label: &str, bytes: &[u8], accepted: bool| {
            let (_directory, journal) = journal();
            fs::write(journal.path(), bytes).unwrap();
            fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(
                journal.has_exact_terminal_start(&expected).unwrap(),
                accepted,
                "fixture {label}"
            );
        };

        check("exact", &exact, true);

        let mut prior_torn = b"{\"torn\":".to_vec();
        prior_torn.push(b'\n');
        prior_torn.extend_from_slice(&exact);
        check("prior torn record then exact", &prior_torn, true);

        let mut torn = exact.clone();
        torn.pop();
        check("unterminated exact start", &torn, false);

        let mut duplicate = exact.clone();
        duplicate.extend_from_slice(&exact);
        check("duplicate identity", &duplicate, false);

        let duplicate_member = b"{\"event\":\"start\",\"jsh_execution_version\":1,\"id\":\"strict-recovery\",\"\\u0069d\":\"strict-recovery\",\"session_id\":\"wanted\",\"seq\":9,\"command\":\"expected command\",\"command_truncated\":false,\"cwd\":\"/tmp\",\"started_at_ms\":30}\n";
        check("decoded duplicate id member", duplicate_member, false);

        let mut different = expected.clone();
        different.command = "different payload".into();
        check(
            "same identity and sequence with different payload",
            &encode(ExecutionEvent::Start(different)),
            false,
        );

        let mut garbage_tail = exact.clone();
        garbage_tail.extend_from_slice(b"trailing garbage");
        check("valid start followed by garbage", &garbage_tail, false);

        let mut finish_tail = exact.clone();
        finish_tail.extend_from_slice(&encode(ExecutionEvent::Finish {
            jsh_execution_version: EXECUTION_JOURNAL_VERSION,
            id: expected.id.clone(),
            exit_code: 0,
            duration_ms: 1,
            cwd_after: "/tmp".into(),
            ended_at_ms: 31,
        }));
        check("successor finish", &finish_tail, false);

        let mut conflict_tail = exact;
        conflict_tail.extend_from_slice(&encode(ExecutionEvent::Conflict(ConflictEvent {
            jsh_execution_version: EXECUTION_JOURNAL_VERSION,
            id: expected.id.clone(),
            slot: ConflictSlot::Finish,
        })));
        check("successor conflict", &conflict_tail, false);
    }

    #[test]
    fn reconciled_finish_distinguishes_complete_and_torn_terminal_records() {
        let (_pre_write_directory, pre_write_journal) = journal();
        let pre_write_lifecycle = pre_write_journal
            .record_start_reconciled("pre-write-finish", Some("wanted"), 10, "true", "/tmp", 40)
            .unwrap();
        let bytes_before = fs::read(pre_write_journal.path()).unwrap();
        let pre_write = FaultingAppendIo::new(AppendFaultStage::WriteAfter(0));
        let error = pre_write_journal
            .record_finish_reconciled_with_io(&pre_write_lifecycle, 7, 2, "/after", 42, &pre_write)
            .unwrap_err();
        assert!(!is_commit_state_unknown(&error));
        assert_eq!(fs::read(pre_write_journal.path()).unwrap(), bytes_before);
        assert_eq!(pre_write.written.get(), 0);
        assert_eq!(pre_write.data_calls.get(), 0);

        let (_data_directory, recovered) = journal();
        let recovered_lifecycle = recovered
            .record_start_reconciled(
                "data-recovered-finish",
                Some("wanted"),
                11,
                "secret command",
                "/tmp",
                50,
            )
            .unwrap();
        let data_fault = FaultingAppendIo::new(AppendFaultStage::DataSync);
        recovered
            .record_finish_reconciled_with_io(&recovered_lifecycle, 9, 3, "/after", 53, &data_fault)
            .unwrap();
        assert_eq!(data_fault.data_calls.get(), 1);
        assert_eq!(data_fault.directory_calls.get(), 0);
        assert_eq!(
            fs::read_to_string(recovered.path())
                .unwrap()
                .lines()
                .count(),
            2
        );
        let record = ExecutionJournal::with_path(recovered.path().to_owned())
            .get("data-recovered-finish")
            .unwrap()
            .unwrap();
        assert_eq!(record.session_id.as_deref(), Some("wanted"));
        assert_eq!(record.seq, 11);
        assert_eq!(record.command, "secret command");
        assert_eq!(record.exit_code, Some(9));

        let (_torn_directory, torn) = journal();
        let torn_lifecycle = torn
            .record_start_reconciled(
                "torn-finish",
                Some("wanted"),
                12,
                "must remain bound only to this Start",
                "/tmp",
                60,
            )
            .unwrap();
        let partial = FaultingAppendIo::new(AppendFaultStage::WriteAfter(18));
        let error = torn
            .record_finish_reconciled_with_io(&torn_lifecycle, 5, 4, "/after", 64, &partial)
            .unwrap_err();
        assert!(is_commit_state_unknown(&error));
        assert_eq!(partial.written.get(), 18);
        assert_eq!(partial.data_calls.get(), 0);
        assert!(!fs::read(torn.path()).unwrap().ends_with(b"\n"));
        let record = ExecutionJournal::with_path(torn.path().to_owned())
            .get("torn-finish")
            .unwrap()
            .unwrap();
        assert_eq!(record.session_id.as_deref(), Some("wanted"));
        assert_eq!(record.seq, 12);
        assert_eq!(record.exit_code, None);
    }

    #[test]
    fn finish_recovery_requires_the_exact_lifecycle_and_physical_tail() {
        let expected_start = validated_start_event(
            "strict-finish-recovery",
            Some("wanted"),
            13,
            "expected command",
            "/tmp",
            70,
        )
        .unwrap();
        let expected_finish =
            validated_finish_event(&expected_start.id, 7, 5, "/after", 75).unwrap();
        let encode = |event: &ExecutionEvent| {
            let mut line = serde_json::to_vec(event).unwrap();
            line.push(b'\n');
            line
        };
        let start = encode(&ExecutionEvent::Start(expected_start.clone()));
        let finish = encode(&expected_finish);
        let check = |label: &str, bytes: &[u8], accepted: bool| {
            let (_directory, journal) = journal();
            fs::write(journal.path(), bytes).unwrap();
            fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(
                journal
                    .has_exact_terminal_finish(&expected_start, &expected_finish)
                    .unwrap(),
                accepted,
                "fixture {label}"
            );
        };

        let mut exact = start.clone();
        exact.extend_from_slice(&finish);
        check("exact Start and terminal Finish", &exact, true);

        let output = ExecutionEvent::Output {
            jsh_execution_version: EXECUTION_JOURNAL_VERSION,
            id: expected_start.id.clone(),
            text: "captured".into(),
            truncated: false,
            total_bytes: 8,
            captured_at_ms: 74,
        };
        let mut output_before_finish = start.clone();
        output_before_finish.extend_from_slice(&encode(&output));
        output_before_finish.extend_from_slice(&finish);
        check(
            "independent Output slot before terminal Finish",
            &output_before_finish,
            true,
        );

        let mut duplicate_finish = exact.clone();
        duplicate_finish.extend_from_slice(&finish);
        check("duplicate exact Finish", &duplicate_finish, false);

        let different_finish =
            validated_finish_event(&expected_start.id, 9, 5, "/after", 75).unwrap();
        let mut conflicting_finish = start.clone();
        conflicting_finish.extend_from_slice(&encode(&different_finish));
        conflicting_finish.extend_from_slice(&finish);
        check(
            "conflicting Finish before expected",
            &conflicting_finish,
            false,
        );

        let mut duplicate_start = start.clone();
        duplicate_start.extend_from_slice(&start);
        duplicate_start.extend_from_slice(&finish);
        check("duplicate exact Start generation", &duplicate_start, false);

        let mut malformed_barrier = start.clone();
        malformed_barrier.extend_from_slice(
            b"{\"event\":\"start\",\"jsh_execution_version\":1,\"id\":\"strict-finish-recovery\",\"extra\":true}\n",
        );
        malformed_barrier.extend_from_slice(&finish);
        check(
            "later malformed same-ID Start barrier",
            &malformed_barrier,
            false,
        );

        let mut output_successor = exact.clone();
        output_successor.extend_from_slice(&encode(&output));
        check("complete Output successor", &output_successor, false);

        let mut torn_output_successor = exact;
        torn_output_successor.extend_from_slice(b"{\"event\":\"output\",\"id\":");
        check("torn Output successor", &torn_output_successor, false);
    }

    #[test]
    fn append_rejects_an_exact_event_budget_before_compaction() {
        let (_dir, journal) = journal();
        let original = concat!(
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"known\",\"session_id\":\"wanted\",\"seq\":1,\"command\":\"true\",\"cwd\":\"/\",\"started_at_ms\":1}\n",
            "{\"jsh_execution_version\":1,\"event\":\"future\",\"payload\":true}\n",
            "{\"malformed\":\n",
            "{\"jsh_execution_version\":2,\"event\":\"output\",\"id\":\"known\",\"text\":\"future\",\"truncated\":false,\"total_bytes\":6,\"captured_at_ms\":2}\n"
        );
        fs::write(journal.path(), original).unwrap();
        fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o600)).unwrap();
        let metadata_before = fs::metadata(journal.path()).unwrap();
        let stable_metadata_before = (
            metadata_before.mode(),
            metadata_before.uid(),
            metadata_before.nlink(),
            metadata_before.mtime(),
            metadata_before.mtime_nsec(),
            metadata_before.ctime(),
            metadata_before.ctime_nsec(),
        );
        // Keep a redundant fchmod observably separate from fixture creation.
        std::thread::sleep(Duration::from_millis(2));
        let finish = || ExecutionEvent::Finish {
            jsh_execution_version: EXECUTION_JOURNAL_VERSION,
            id: "known".into(),
            exit_code: 7,
            duration_ms: 2,
            cwd_after: "/tmp".into(),
            ended_at_ms: 3,
        };

        let error = journal
            .append_event_with_limits(finish(), 4, 1)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        assert_eq!(fs::read(journal.path()).unwrap(), original.as_bytes());
        let metadata_after = fs::metadata(journal.path()).unwrap();
        assert_eq!(
            (
                metadata_after.mode(),
                metadata_after.uid(),
                metadata_after.nlink(),
                metadata_after.mtime(),
                metadata_after.mtime_nsec(),
                metadata_after.ctime(),
                metadata_after.ctime_nsec(),
            ),
            stable_metadata_before,
            "a rejected append must not fchmod an already-private source"
        );
        let unexpected = fs::read_dir(journal.path().parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name != "executions.jsonl" && name != JOURNAL_LOCK_FILE_NAME)
            .collect::<Vec<_>>();
        assert!(
            unexpected.is_empty(),
            "left compaction artifacts: {unexpected:?}"
        );

        let reopened = ExecutionJournal::with_path(journal.path().to_owned());
        assert_eq!(
            read_records_with_line_limit(reopened.path(), 4)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(fs::read(reopened.path()).unwrap(), original.as_bytes());

        compact_unlocked_with_line_limit(reopened.path(), 4).unwrap();
        reopened
            .append_event_with_limits(finish(), 4, u64::MAX)
            .unwrap();
        let after_restart = ExecutionJournal::with_path(reopened.path().to_owned())
            .get("known")
            .unwrap()
            .unwrap();
        assert_eq!(after_restart.exit_code, Some(7));
        assert_eq!(after_restart.duration_ms, Some(2));
    }

    #[test]
    fn peer_tail_growth_and_compaction_keep_line_cache_exact() {
        let (_dir, journal) = journal();
        let start = b"{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"known\",\"session_id\":\"wanted\",\"seq\":1,\"command\":\"true\",\"cwd\":\"/tmp\",\"started_at_ms\":1}\n";
        fs::write(journal.path(), start).unwrap();
        fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o600)).unwrap();

        let mut observer = open_regular_file(journal.path(), true, true, false).unwrap();
        let mut observed_len = observer.metadata().unwrap().len();
        assert_eq!(
            count_physical_lines_cached(&mut observer, journal.path(), observed_len).unwrap(),
            1
        );

        let mut peer = OpenOptions::new()
            .append(true)
            .open(journal.path())
            .unwrap();
        peer.write_all(b"{\"jsh_execution_version\":1,\"event\":\"future\",\"payload\":true}\n")
            .unwrap();
        observed_len = observer.metadata().unwrap().len();
        assert_eq!(
            count_physical_lines_cached(&mut observer, journal.path(), observed_len).unwrap(),
            2
        );
        assert_eq!(
            read_records_with_line_limit(journal.path(), 2)
                .unwrap()
                .len(),
            1
        );

        peer.write_all(b"{\"malformed\":").unwrap();
        observed_len = observer.metadata().unwrap().len();
        assert_eq!(
            count_physical_lines_cached(&mut observer, journal.path(), observed_len).unwrap(),
            3
        );
        assert_eq!(
            read_records_with_line_limit(journal.path(), 3)
                .unwrap()
                .len(),
            1
        );

        peer.write_all(b"\n").unwrap();
        drop(peer);
        observed_len = observer.metadata().unwrap().len();
        assert_eq!(
            count_physical_lines_cached(&mut observer, journal.path(), observed_len).unwrap(),
            3,
            "a later LF terminates the cached tail instead of adding a line"
        );
        drop(observer);

        let output = || ExecutionEvent::Output {
            jsh_execution_version: EXECUTION_JOURNAL_VERSION,
            id: "known".into(),
            text: "new".into(),
            truncated: false,
            total_bytes: 3,
            captured_at_ms: 2,
        };
        let unchanged = fs::read(journal.path()).unwrap();
        let error = journal
            .append_event_with_limits(output(), 3, u64::MAX)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        assert_eq!(fs::read(journal.path()).unwrap(), unchanged);

        journal
            .append_event_with_limits(output(), 4, u64::MAX)
            .unwrap();
        assert_eq!(
            journal.get("known").unwrap().unwrap().output.unwrap().text,
            "new"
        );

        let identity_before_compaction = fs::metadata(journal.path()).unwrap();
        compact_unlocked_with_line_limit(journal.path(), 4).unwrap();
        let identity_after_compaction = fs::metadata(journal.path()).unwrap();
        assert_ne!(
            (
                identity_before_compaction.dev(),
                identity_before_compaction.ino()
            ),
            (
                identity_after_compaction.dev(),
                identity_after_compaction.ino()
            ),
            "atomic compaction must replace the cached journal inode"
        );
        let finish = ExecutionEvent::Finish {
            jsh_execution_version: EXECUTION_JOURNAL_VERSION,
            id: "known".into(),
            exit_code: 7,
            duration_ms: 2,
            cwd_after: "/tmp".into(),
            ended_at_ms: 3,
        };
        journal
            .append_event_with_limits(finish, 3, u64::MAX)
            .unwrap();
        let reopened = ExecutionJournal::with_path(journal.path().to_owned())
            .get("known")
            .unwrap()
            .unwrap();
        assert_eq!(reopened.exit_code, Some(7));
        assert_eq!(reopened.output.unwrap().text, "new");
    }

    #[test]
    fn output_and_commands_are_hard_bounded_and_files_private() {
        let (dir, journal) = journal();
        let command = "x".repeat(MAX_COMMAND_BYTES + 100);
        let output = "e".repeat(MAX_OUTPUT_BYTES + 100);
        journal
            .record_start("jsh-bounded", None, 1, &command, "/tmp", 1)
            .unwrap();
        journal
            .record_output("jsh-bounded", &output, false, 0, 2)
            .unwrap();
        let record = journal.get("jsh-bounded").unwrap().unwrap();
        assert_eq!(record.command.len(), MAX_COMMAND_BYTES);
        assert!(record.command_truncated);
        assert_eq!(record.output.as_ref().unwrap().text.len(), MAX_OUTPUT_BYTES);
        assert!(record.output.as_ref().unwrap().truncated);
        assert_eq!(
            record.output.as_ref().unwrap().total_bytes,
            output.len() as u64
        );
        assert_eq!(
            fs::metadata(journal.path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(dir.path().join("executions.lock"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn compaction_replacement_is_private_without_touching_coordination_metadata() {
        let (dir, journal) = journal();
        journal
            .record_start("jsh-compaction-metadata", None, 1, "true", "/tmp", 1)
            .unwrap();

        let lock_path = dir.path().join(JOURNAL_LOCK_FILE_NAME);
        let journal_before = fs::metadata(journal.path()).unwrap();
        let parent_before = fs::metadata(dir.path()).unwrap();
        let lock_before = fs::metadata(&lock_path).unwrap();
        let stable_parent_before = (
            parent_before.dev(),
            parent_before.ino(),
            parent_before.uid(),
            parent_before.nlink(),
            parent_before.mode() & 0o7777,
        );
        let stable_lock_before = (
            lock_before.dev(),
            lock_before.ino(),
            lock_before.uid(),
            lock_before.nlink(),
            lock_before.mode(),
            lock_before.mtime(),
            lock_before.mtime_nsec(),
            lock_before.ctime(),
            lock_before.ctime_nsec(),
        );
        std::thread::sleep(Duration::from_millis(2));

        {
            let _lock = journal.lock(FlockArg::LockExclusive).unwrap();
            compact_unlocked(journal.path()).unwrap();
        }

        let journal_after = fs::metadata(journal.path()).unwrap();
        assert_ne!(
            (journal_after.dev(), journal_after.ino()),
            (journal_before.dev(), journal_before.ino())
        );
        // SAFETY: geteuid has no preconditions and only reads process state.
        assert_eq!(journal_after.uid(), unsafe { nix::libc::geteuid() });
        assert_eq!(journal_after.nlink(), 1);
        assert_eq!(journal_after.mode() & 0o7777, 0o600);

        let parent_after = fs::metadata(dir.path()).unwrap();
        assert_eq!(
            (
                parent_after.dev(),
                parent_after.ino(),
                parent_after.uid(),
                parent_after.nlink(),
                parent_after.mode() & 0o7777,
            ),
            stable_parent_before,
            "rename may update directory times, not its trust metadata"
        );
        let lock_after = fs::metadata(&lock_path).unwrap();
        assert_eq!(
            (
                lock_after.dev(),
                lock_after.ino(),
                lock_after.uid(),
                lock_after.nlink(),
                lock_after.mode(),
                lock_after.mtime(),
                lock_after.mtime_nsec(),
                lock_after.ctime(),
                lock_after.ctime_nsec(),
            ),
            stable_lock_before,
            "locking for compaction must not fchmod an already-private sidecar"
        );
        let mut entries = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        entries.sort();
        assert_eq!(
            entries,
            vec![
                std::ffi::OsString::from("executions.jsonl"),
                std::ffi::OsString::from(JOURNAL_LOCK_FILE_NAME),
            ]
        );
    }

    #[test]
    fn compaction_commit_failures_preserve_their_visible_commit_stage() {
        const SOURCE: &str = concat!(
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"commit-stage\",\"session_id\":\"wanted\",\"seq\":1,\"command\":\"true\",\"cwd\":\"/tmp\",\"started_at_ms\":1}\n",
            "{\"jsh_execution_version\":1,\"event\":\"future\",\"payload\":true}\n",
            "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"commit-stage\",\"exit_code\":9,\"duration_ms\":2,\"cwd_after\":\"/tmp\",\"ended_at_ms\":3}\n"
        );
        let directory_entries = |path: &Path| {
            let mut entries = fs::read_dir(path)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>();
            entries.sort();
            entries
        };

        for stage in [
            CompactionFaultStage::TemporarySync,
            CompactionFaultStage::Rename,
        ] {
            let (dir, journal) = journal();
            fs::write(journal.path(), SOURCE).unwrap();
            fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o600)).unwrap();
            let records_before = journal.records().unwrap();
            let bytes_before = fs::read(journal.path()).unwrap();
            let identity_before = fs::metadata(journal.path()).unwrap();
            let entries_before = directory_entries(dir.path());
            let fault = FaultingCompactionCommitIo::new(stage);

            let error = compact_unlocked_with_line_limit_and_commit(
                journal.path(),
                MAX_JOURNAL_EVENT_LINES,
                &fault,
            )
            .unwrap_err();

            assert!(!error.to_string().contains("commit state is unknown"));
            assert_eq!(fs::read(journal.path()).unwrap(), bytes_before);
            let identity_after = fs::metadata(journal.path()).unwrap();
            assert_eq!(
                (identity_after.dev(), identity_after.ino()),
                (identity_before.dev(), identity_before.ino())
            );
            assert_eq!(journal.records().unwrap(), records_before);
            assert_eq!(directory_entries(dir.path()), entries_before);
            assert_eq!(fault.temporary_sync_calls.get(), 1);
            match stage {
                CompactionFaultStage::TemporarySync => {
                    assert_eq!(fault.rename_calls.get(), 0);
                }
                CompactionFaultStage::Rename => {
                    assert_eq!(fault.rename_calls.get(), 1);
                }
                CompactionFaultStage::DirectorySync => unreachable!(),
            }
            assert_eq!(fault.directory_sync_calls.get(), 0);
        }

        let (dir, journal) = journal();
        fs::write(journal.path(), SOURCE).unwrap();
        fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o600)).unwrap();
        let records_before = journal.records().unwrap();
        let bytes_before = fs::read(journal.path()).unwrap();
        let identity_before = fs::metadata(journal.path()).unwrap();
        let entries_before = directory_entries(dir.path());
        let fault = FaultingCompactionCommitIo::new(CompactionFaultStage::DirectorySync);

        let error = compact_unlocked_with_line_limit_and_commit(
            journal.path(),
            MAX_JOURNAL_EVENT_LINES,
            &fault,
        )
        .unwrap_err();

        assert!(error.to_string().contains("commit state is unknown"));
        assert_eq!(fault.temporary_sync_calls.get(), 1);
        assert_eq!(fault.rename_calls.get(), 1);
        assert_eq!(fault.directory_sync_calls.get(), 1);
        let visible_after_error = fs::read(journal.path()).unwrap();
        assert_ne!(visible_after_error, bytes_before);
        assert_unique_jsonl(&visible_after_error);
        assert_eq!(
            visible_after_error
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
                .count(),
            2
        );
        let identity_after = fs::metadata(journal.path()).unwrap();
        assert_ne!(
            (identity_after.dev(), identity_after.ino()),
            (identity_before.dev(), identity_before.ino())
        );
        assert_eq!(journal.records().unwrap(), records_before);
        assert_eq!(directory_entries(dir.path()), entries_before);

        compact_unlocked(journal.path()).unwrap();
        assert_eq!(fs::read(journal.path()).unwrap(), visible_after_error);
        assert_eq!(journal.records().unwrap(), records_before);
        assert_eq!(directory_entries(dir.path()), entries_before);
    }

    #[test]
    fn shared_writable_journal_and_lock_files_are_rejected_without_repair() {
        for target in ["journal", "lock"] {
            let (dir, journal) = journal();
            let path = if target == "journal" {
                journal.path().to_path_buf()
            } else {
                dir.path().join("executions.lock")
            };
            fs::write(&path, b"").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o622)).unwrap();

            assert!(
                journal
                    .record_start("jsh-shared-file", None, 1, "true", "/tmp", 1)
                    .is_err(),
                "target={target}"
            );
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o622,
                "target={target}"
            );
        }
    }

    #[test]
    fn owner_readable_journal_is_tightened_after_validation() {
        let (_dir, journal) = journal();
        fs::write(
            journal.path(),
            b"{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"jsh-readable\",\"session_id\":null,\"seq\":1,\"command\":\"true\",\"cwd\":\"/tmp\",\"started_at_ms\":1}\n",
        )
        .unwrap();
        fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o644)).unwrap();

        assert_eq!(journal.records().unwrap().len(), 1);
        assert_eq!(
            fs::metadata(journal.path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn json_escape_shrinking_preserves_the_observed_output_size() {
        let (_dir, journal) = journal();
        journal
            .record_start("jsh-control-output", None, 1, "printf data", "/tmp", 1)
            .unwrap();
        let output = "\0".repeat(MAX_OUTPUT_BYTES);

        journal
            .record_output("jsh-control-output", &output, false, 0, 2)
            .unwrap();

        let record = journal.get("jsh-control-output").unwrap().unwrap();
        let captured = record.output.unwrap();
        assert!(captured.text.len() <= MAX_OUTPUT_BYTES / 2);
        assert!(captured.truncated);
        assert_eq!(captured.total_bytes, output.len() as u64);
        let serialized = fs::read(journal.path()).unwrap();
        assert_unique_jsonl(&serialized);
        assert!(serialized
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .all(|line| line.len() <= MAX_EVENT_LINE_BYTES));
    }

    #[test]
    fn cwd_values_are_exact_or_the_journal_event_is_rejected() {
        let (_dir, journal) = journal();
        let at_limit = "x".repeat(MAX_CWD_BYTES);
        journal
            .record_start("jsh-exact-cwd", None, 1, "true", &at_limit, 1)
            .unwrap();
        journal
            .record_finish("jsh-exact-cwd", 0, 1, "/after", 2)
            .unwrap();

        for invalid in [
            String::new(),
            "x".repeat(MAX_CWD_BYTES + 1),
            "/tmp/line\nbreak".to_string(),
            "/tmp/left\u{202e}right".to_string(),
        ] {
            assert!(journal
                .record_start("jsh-invalid-cwd", None, 2, "true", &invalid, 3)
                .is_err());
            assert!(journal
                .record_finish("jsh-exact-cwd", 0, 1, &invalid, 3)
                .is_err());
        }

        let records = journal.records().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].cwd, at_limit);
        assert_eq!(records[0].cwd_after.as_deref(), Some("/after"));
    }

    #[test]
    fn command_values_preserve_structure_but_reject_display_ambiguity() {
        let (_dir, journal) = journal();
        journal
            .record_start(
                "jsh-structured-command",
                None,
                1,
                "printf one\nprintf '\t%s' two",
                "/tmp",
                1,
            )
            .unwrap();

        for invalid in ["", "echo\rhidden", "echo\x1b[2J", "left\u{202e}right"] {
            assert!(journal
                .record_start("jsh-invalid-command", None, 2, invalid, "/tmp", 2)
                .is_err());
        }

        let records = journal.records().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].command, "printf one\nprintf '\t%s' two");
    }

    #[test]
    fn custom_existing_parent_permissions_are_not_changed() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let journal = ExecutionJournal::with_path(dir.path().join("custom.jsonl"));
        journal
            .record_start("jsh-custom", None, 1, "true", "/tmp", 1)
            .unwrap();
        assert_eq!(
            fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[test]
    fn an_explicit_default_path_remains_a_custom_namespace() {
        let default = default_journal_path().expect("state directory");
        let journal = ExecutionJournal::with_path(default.clone());

        assert!(!journal.harden_existing_parent);
        assert!(!journal_parent_hardening_for_override(Some(
            default.as_os_str()
        )));
        assert!(journal_parent_hardening_for_override(None));
        assert!(journal_parent_hardening_for_override(Some(
            std::ffi::OsStr::new("")
        )));
    }

    #[test]
    fn shared_writable_custom_parents_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        for (name, mode) in [("group", 0o770), ("sticky", 0o1777)] {
            let parent = dir.path().join(name);
            fs::create_dir(&parent).unwrap();
            fs::set_permissions(&parent, fs::Permissions::from_mode(mode)).unwrap();
            let journal = ExecutionJournal::with_path(parent.join("custom.jsonl"));

            assert!(
                journal
                    .record_start("jsh-custom", None, 1, "true", "/tmp", 1)
                    .is_err(),
                "mode={mode:o}"
            );
            assert!(!journal.path().exists(), "mode={mode:o}");
        }
    }

    #[test]
    fn a_default_parent_is_hardened_before_the_mode_gate() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("default-state");
        fs::create_dir(&parent).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o770)).unwrap();

        let held = ensure_journal_parent(&parent.join("executions.jsonl"), true).unwrap();
        drop(held);
        assert_eq!(
            fs::metadata(parent).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    /// The directory rule that remains: a parent belonging to another account
    /// is refused. `/tmp` is root-owned and 1777 wherever it exists.
    #[test]
    fn a_custom_parent_owned_by_another_user_is_rejected() {
        if unsafe { nix::libc::geteuid() } == 0 {
            return; // root owns /tmp, so there is no third party to test against
        }
        let journal = ExecutionJournal::with_path(PathBuf::from("/tmp/.jsh-journal-probe.jsonl"));

        let error = journal
            .record_start("jsh-custom", None, 1, "true", "/tmp", 1)
            .expect_err("another user's directory accepted");

        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(!journal.path().exists());
    }

    #[test]
    fn newly_created_custom_parent_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("new-jsh-state");
        let journal = ExecutionJournal::with_path(parent.join("custom.jsonl"));
        journal
            .record_start("jsh-custom", None, 1, "true", "/tmp", 1)
            .unwrap();
        assert_eq!(
            fs::metadata(parent).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn start_rejects_unsafe_or_oversized_session_ids() {
        let (_dir, journal) = journal();
        assert!(journal
            .record_start("jsh-a", Some("bad;osc"), 1, "true", "/tmp", 1)
            .is_err());
        assert!(journal
            .record_start("jsh-b", Some(&"x".repeat(129)), 2, "true", "/tmp", 2)
            .is_err());
        assert!(journal.records().unwrap().is_empty());
    }

    #[test]
    fn execution_id_validation_matches_the_shared_protocol_grammar() {
        let generated = execution_id(Some("tab_1"), 7);
        for valid in [
            generated,
            "jsh-a_b.c-1".into(),
            "x".repeat(MAX_EXECUTION_ID_BYTES),
        ] {
            assert!(is_valid_execution_id(&valid), "id={valid:?}");
        }
        for invalid in [
            String::new(),
            "x".repeat(MAX_EXECUTION_ID_BYTES + 1),
            "jsh:1".into(),
            "has space".into(),
            "line\nbreak".into(),
            "雪".into(),
        ] {
            assert!(!is_valid_execution_id(&invalid), "id={invalid:?}");
        }
    }

    #[test]
    fn journal_path_override_must_be_absolute() {
        assert_eq!(
            select_journal_path(Some(std::ffi::OsString::new())),
            default_journal_path(),
            "an empty override must match jterm_core's unset/default semantics"
        );
        assert!(select_journal_path(Some("relative/file.jsonl".into())).is_none());
        assert_eq!(
            select_journal_path(Some("/tmp/jsh-test/executions.jsonl".into())),
            Some(PathBuf::from("/tmp/jsh-test/executions.jsonl"))
        );
    }

    #[test]
    fn journal_path_override_matches_the_terminal_path_boundary() {
        use std::os::unix::ffi::OsStringExt;

        assert_eq!(
            select_journal_path(Some("/tmp/executions.locked".into())),
            Some(PathBuf::from("/tmp/executions.locked"))
        );
        let maximum = format!("/{}", "x".repeat(MAX_JOURNAL_PATH_BYTES - 1));
        assert_eq!(
            select_journal_path(Some(maximum.clone().into())),
            Some(PathBuf::from(maximum))
        );
        assert!(select_journal_path(Some(
            format!("/{}", "x".repeat(MAX_JOURNAL_PATH_BYTES)).into()
        ))
        .is_none());

        for unsafe_path in [
            "/",
            "/tmp/bad\nname.jsonl",
            "/tmp/bad\u{0080}name.jsonl",
            "/tmp/bad\u{202e}name.jsonl",
            "/tmp/bad\u{fff9}name.jsonl",
            "/tmp/executions.lock",
            "/tmp/./executions.lock",
            "/tmp/EXECUTIONS.LOCK",
        ] {
            assert!(
                select_journal_path(Some(unsafe_path.into())).is_none(),
                "accepted {unsafe_path:?}"
            );
        }

        let non_utf8 = std::ffi::OsString::from_vec(b"/tmp/jsh-\xff.jsonl".to_vec());
        assert_eq!(
            select_journal_path(Some(non_utf8.clone())),
            Some(PathBuf::from(non_utf8))
        );
    }

    #[test]
    fn direct_journal_paths_cannot_alias_the_fixed_lock_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();

        for name in ["executions.lock", "EXECUTIONS.LOCK"] {
            let path = dir.path().join(name);
            let journal = ExecutionJournal::with_path(path.clone());
            let error = journal
                .records()
                .expect_err("reserved lock sidecar alias was readable");
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "name={name}");
            let error = journal
                .record_start("jsh-reserved", None, 1, "true", "/tmp", 1)
                .expect_err("reserved lock sidecar alias accepted");

            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "name={name}");
            assert!(!path.exists(), "created reserved alias {name:?}");
        }
    }

    #[test]
    fn oversized_line_is_discarded_without_hiding_the_next_event() {
        let (_dir, journal) = journal();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(journal.path())
            .unwrap();
        for _ in 0..=MAX_EVENT_LINE_BYTES {
            file.write_all(b"x").unwrap();
        }
        file.write_all(b"\n").unwrap();
        write_compacted_event(
            &mut file,
            &ExecutionEvent::Start(StartEvent {
                jsh_execution_version: EXECUTION_JOURNAL_VERSION,
                id: "jsh-after-large-line".into(),
                session_id: None,
                seq: 1,
                command: "echo recovered".into(),
                command_truncated: false,
                cwd: "/tmp".into(),
                started_at_ms: 1,
            }),
        )
        .unwrap();
        drop(file);

        let records = journal.records().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, "jsh-after-large-line");
    }

    #[test]
    fn raw_line_budget_precedes_start_barrier_semantics() {
        let (_dir, journal) = journal();
        let mut contents = concat!(
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"raw-exact\",\"session_id\":\"wanted\",\"seq\":1,\"command\":\"old\",\"cwd\":\"/old\",\"started_at_ms\":1}\n",
            "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"raw-exact\",\"exit_code\":9,\"duration_ms\":1,\"cwd_after\":\"/old\",\"ended_at_ms\":2}\n",
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"raw-over\",\"session_id\":\"wanted\",\"seq\":2,\"command\":\"old\",\"cwd\":\"/old\",\"started_at_ms\":2}\n",
            "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"raw-over\",\"exit_code\":9,\"duration_ms\":1,\"cwd_after\":\"/old\",\"ended_at_ms\":3}\n"
        )
        .as_bytes()
        .to_vec();
        contents.extend_from_slice(&start_event_with_raw_bytes(
            "raw-exact",
            MAX_EVENT_LINE_BYTES,
        ));
        contents.push(b'\n');
        contents.extend_from_slice(&start_event_with_raw_bytes(
            "raw-over",
            MAX_EVENT_LINE_BYTES + 1,
        ));
        contents.push(b'\n');
        fs::write(journal.path(), contents).unwrap();
        fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o600)).unwrap();

        let records = journal.records().unwrap();

        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, "raw-over");
        assert_eq!(records[0].command, "old");
        assert_eq!(records[0].exit_code, Some(9));
    }

    #[test]
    fn duplicate_json_members_never_mutate_lifecycle_state() {
        let (_dir, journal) = journal();
        let contents = concat!(
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"duplicate-start\",\"session_id\":\"wanted\",\"seq\":1,\"command\":\"old\",\"cwd\":\"/old\",\"started_at_ms\":1}\n",
            "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"duplicate-start\",\"exit_code\":9,\"duration_ms\":1,\"cwd_after\":\"/old\",\"ended_at_ms\":2}\n",
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"duplicate-start\",\"session_id\":\"wanted\",\"seq\":4,\"command\":\"new\",\"cwd\":\"/new\",\"started_at_ms\":4,\"extension\":1,\"\\u0065xtension\":2}\n",
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"duplicate-finish\",\"session_id\":\"wanted\",\"seq\":2,\"command\":\"two\",\"cwd\":\"/\",\"started_at_ms\":2}\n",
            "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"duplicate-finish\",\"exit_code\":7,\"duration_ms\":1,\"cwd_after\":\"/\",\"ended_at_ms\":3,\"extension\":1,\"\\u0065xtension\":2}\n",
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"duplicate-output\",\"session_id\":\"wanted\",\"seq\":3,\"command\":\"three\",\"cwd\":\"/\",\"started_at_ms\":3}\n",
            "{\"jsh_execution_version\":1,\"event\":\"output\",\"id\":\"duplicate-output\",\"text\":\"wrong\",\"truncated\":false,\"total_bytes\":5,\"captured_at_ms\":4,\"extension\":{\"nested\":1,\"nested\":2}}\n",
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"duplicate-identity\",\"session_id\":\"wanted\",\"seq\":4,\"command\":\"four\",\"cwd\":\"/old\",\"started_at_ms\":4}\n",
            "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"duplicate-identity\",\"exit_code\":9,\"duration_ms\":1,\"cwd_after\":\"/old\",\"ended_at_ms\":5}\n",
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"duplicate-identity\",\"\\u0069d\":\"other\",\"session_id\":\"wanted\",\"seq\":5,\"command\":\"new\",\"cwd\":\"/new\",\"started_at_ms\":5}\n"
        );
        fs::write(journal.path(), contents).unwrap();
        fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o600)).unwrap();

        let records = journal.records().unwrap();

        assert_eq!(records.len(), 4);
        assert_eq!(records[0].id, "duplicate-start");
        assert_eq!(records[0].command, "old");
        assert_eq!(records[0].exit_code, Some(9));
        assert_eq!(records[1].id, "duplicate-finish");
        assert_eq!(records[1].exit_code, None);
        assert_eq!(records[2].id, "duplicate-output");
        assert_eq!(records[2].output, None);
        assert_eq!(records[3].id, "duplicate-identity");
        assert_eq!(records[3].command, "four");
        assert_eq!(records[3].exit_code, Some(9));

        let bytes_before = fs::read(journal.path()).unwrap();
        let identity_before = fs::metadata(journal.path()).unwrap();
        let mut entries_before = fs::read_dir(journal.path().parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        entries_before.sort();
        let error = compact_unlocked(journal.path()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(journal.path()).unwrap(), bytes_before);
        let identity_after = fs::metadata(journal.path()).unwrap();
        assert_eq!(
            (identity_after.dev(), identity_after.ino()),
            (identity_before.dev(), identity_before.ino())
        );
        let mut entries_after = fs::read_dir(journal.path().parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>();
        entries_after.sort();
        assert_eq!(entries_after, entries_before);
    }

    #[test]
    fn ambiguous_envelopes_fail_compaction_while_future_known_kinds_stay_skippable() {
        let (_dir, ambiguous_journal) = journal();
        let contents = concat!(
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"stable\",\"session_id\":\"wanted\",\"seq\":1,\"command\":\"old\",\"cwd\":\"/old\",\"started_at_ms\":1}\n",
            "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"stable\",\"exit_code\":9,\"duration_ms\":2,\"cwd_after\":\"/old-after\",\"ended_at_ms\":3}\n",
            "{\"jsh_execution_version\":1,\"event\":\"output\",\"id\":\"stable\",\"text\":\"old output\",\"truncated\":false,\"total_bytes\":10,\"captured_at_ms\":4}\n",
            "{\"jsh_execution_version\":2,\"rsh_execution_version\":1,\"event\":\"start\",\"id\":\"stable\",\"session_id\":\"wanted\",\"seq\":12,\"command\":\"alias last v1\",\"cwd\":\"/new\",\"started_at_ms\":12}\n",
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"\\u0065vent\":\"finish\",\"id\":\"stable\",\"session_id\":\"wanted\",\"seq\":10,\"command\":\"duplicate kind\",\"cwd\":\"/new\",\"started_at_ms\":10}\n",
            "{\"jsh_execution_version\":1,\"jsh_execution_\\u0076ersion\":1,\"event\":\"start\",\"id\":\"stable\",\"session_id\":\"wanted\",\"seq\":11,\"command\":\"duplicate version\",\"cwd\":\"/new\",\"started_at_ms\":11}\n",
            "{\"rsh_execution_version\":1,\"jsh_execution_version\":2,\"event\":\"start\",\"id\":\"stable\",\"session_id\":\"wanted\",\"seq\":13,\"command\":\"alias first v1\",\"cwd\":\"/new\",\"started_at_ms\":13}\n",
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"stable\",\"\\u0069d\":\"other\",\"session_id\":\"wanted\",\"seq\":14,\"command\":\"duplicate id\",\"cwd\":\"/new\",\"started_at_ms\":14}\n",
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"stable\",\"session_id\":\"wanted\",\"\\u0073ession_id\":\"other\",\"seq\":15,\"command\":\"duplicate session\",\"cwd\":\"/new\",\"started_at_ms\":15}\n",
            "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"other\",\"\\u0069d\":\"stable\",\"exit_code\":70,\"duration_ms\":70,\"cwd_after\":\"/wrong\",\"ended_at_ms\":70}\n",
            "{\"jsh_execution_version\":2,\"rsh_execution_version\":1,\"event\":\"finish\",\"id\":\"stable\",\"exit_code\":71,\"duration_ms\":71,\"cwd_after\":\"/wrong\",\"ended_at_ms\":71}\n",
            "{\"jsh_execution_version\":1,\"event\":\"output\",\"id\":\"other\",\"\\u0069d\":\"stable\",\"text\":\"duplicate id output\",\"truncated\":false,\"total_bytes\":19,\"captured_at_ms\":72}\n",
            "{\"jsh_execution_version\":2,\"event\":\"start\",\"id\":\"stable\",\"session_id\":\"wanted\",\"seq\":20,\"command\":\"future start\",\"cwd\":\"/future\",\"started_at_ms\":20}\n",
            "{\"jsh_execution_version\":2,\"event\":\"finish\",\"id\":\"stable\",\"exit_code\":72,\"duration_ms\":72,\"cwd_after\":\"/future\",\"ended_at_ms\":72}\n",
            "{\"jsh_execution_version\":2,\"event\":\"output\",\"id\":\"stable\",\"text\":\"future output\",\"truncated\":false,\"total_bytes\":13,\"captured_at_ms\":73}\n"
        );
        fs::write(ambiguous_journal.path(), contents).unwrap();
        fs::set_permissions(ambiguous_journal.path(), fs::Permissions::from_mode(0o600)).unwrap();

        let records = ambiguous_journal.records().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, "stable");
        assert_eq!(records[0].seq, 1);
        assert_eq!(records[0].command, "old");
        assert_eq!(records[0].cwd, "/old");
        assert_eq!(records[0].exit_code, Some(9));
        assert_eq!(records[0].duration_ms, Some(2));
        assert_eq!(records[0].cwd_after.as_deref(), Some("/old-after"));
        assert_eq!(
            records[0]
                .output
                .as_ref()
                .map(|output| output.text.as_str()),
            Some("old output")
        );

        let directory_entries = |path: &Path| {
            let mut entries = fs::read_dir(path)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect::<Vec<_>>();
            entries.sort();
            entries
        };
        let bytes_before = fs::read(ambiguous_journal.path()).unwrap();
        let identity_before = fs::metadata(ambiguous_journal.path()).unwrap();
        let entries_before = directory_entries(ambiguous_journal.path().parent().unwrap());
        let error = compact_unlocked(ambiguous_journal.path()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(ambiguous_journal.path()).unwrap(), bytes_before);
        let identity_after = fs::metadata(ambiguous_journal.path()).unwrap();
        assert_eq!(
            (identity_after.dev(), identity_after.ino()),
            (identity_before.dev(), identity_before.ino())
        );
        assert_eq!(
            directory_entries(ambiguous_journal.path().parent().unwrap()),
            entries_before
        );

        let (_future_dir, future_journal) = journal();
        let future_contents = concat!(
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"future-safe\",\"session_id\":\"wanted\",\"seq\":1,\"command\":\"old\",\"cwd\":\"/old\",\"started_at_ms\":1}\n",
            "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"future-safe\",\"exit_code\":9,\"duration_ms\":2,\"cwd_after\":\"/old-after\",\"ended_at_ms\":3}\n",
            "{\"jsh_execution_version\":1,\"event\":\"output\",\"id\":\"future-safe\",\"text\":\"old output\",\"truncated\":false,\"total_bytes\":10,\"captured_at_ms\":4}\n",
            "{\"jsh_execution_version\":2,\"event\":\"start\",\"id\":\"future-safe\",\"session_id\":\"wanted\",\"seq\":2,\"command\":\"future start\",\"cwd\":\"/future\",\"started_at_ms\":5}\n",
            "{\"jsh_execution_version\":2,\"event\":\"finish\",\"id\":\"future-safe\",\"exit_code\":70,\"duration_ms\":70,\"cwd_after\":\"/future\",\"ended_at_ms\":70}\n",
            "{\"jsh_execution_version\":2,\"event\":\"output\",\"id\":\"future-safe\",\"text\":\"future output\",\"truncated\":false,\"total_bytes\":13,\"captured_at_ms\":71}\n"
        );
        fs::write(future_journal.path(), future_contents).unwrap();
        fs::set_permissions(future_journal.path(), fs::Permissions::from_mode(0o600)).unwrap();
        let future_before = future_journal.records().unwrap();
        compact_unlocked(future_journal.path()).unwrap();
        assert_eq!(future_journal.records().unwrap(), future_before);
        assert!(!fs::read_to_string(future_journal.path())
            .unwrap()
            .contains("future start"));
    }

    #[test]
    fn unknown_additive_events_never_accumulate_state_at_raw_boundaries() {
        let (_dir, journal) = journal();
        let mut contents = b"{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"known\",\"session_id\":\"wanted\",\"seq\":1,\"command\":\"old\",\"cwd\":\"/old\",\"started_at_ms\":1}\n".to_vec();
        contents.extend_from_slice(&unknown_event_with_raw_bytes("known", MAX_EVENT_LINE_BYTES));
        contents.push(b'\n');
        contents.extend_from_slice(&unknown_event_with_raw_bytes(
            "orphan-over",
            MAX_EVENT_LINE_BYTES + 1,
        ));
        contents.extend_from_slice(b"\n{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"known\",\"exit_code\":9,\"duration_ms\":1,\"cwd_after\":\"/old\",\"ended_at_ms\":2}\n");
        fs::write(journal.path(), contents).unwrap();
        fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o600)).unwrap();

        let records = journal.records().unwrap();

        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id, "known");
        assert_eq!(records[0].command, "old");
        assert_eq!(records[0].exit_code, Some(9));
    }

    #[test]
    fn decoded_utf8_budget_is_charged_after_json_unescaping() {
        let (_dir, journal) = journal();
        let mut contents = concat!(
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"decoded-exact\",\"session_id\":\"wanted\",\"seq\":1,\"command\":\"true\",\"cwd\":\"/\",\"started_at_ms\":1}\n",
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"decoded-over\",\"session_id\":\"wanted\",\"seq\":2,\"command\":\"true\",\"cwd\":\"/\",\"started_at_ms\":2}\n"
        )
        .as_bytes()
        .to_vec();
        contents.extend_from_slice(&escaped_multibyte_output_event(
            "decoded-exact",
            MAX_OUTPUT_BYTES,
        ));
        contents.push(b'\n');
        contents.extend_from_slice(&escaped_multibyte_output_event(
            "decoded-over",
            MAX_OUTPUT_BYTES + 1,
        ));
        contents.push(b'\n');
        fs::write(journal.path(), contents).unwrap();
        fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o600)).unwrap();

        let records = journal.records().unwrap();

        assert_eq!(records.len(), 2);
        assert_eq!(records[0].id, "decoded-exact");
        assert_eq!(
            records[0].output.as_ref().unwrap().text.len(),
            MAX_OUTPUT_BYTES
        );
        assert_eq!(records[1].id, "decoded-over");
        assert_eq!(records[1].output, None);

        compact_unlocked(journal.path()).unwrap();
        let compacted = fs::read_to_string(journal.path()).unwrap();
        assert_unique_jsonl(compacted.as_bytes());
        assert!(compacted
            .lines()
            .all(|line| line.len() <= MAX_EVENT_LINE_BYTES));
        assert_eq!(journal.records().unwrap(), records);
    }

    #[test]
    fn reader_charges_unknown_events_to_the_physical_line_limit() {
        let (_dir, journal) = journal();
        let accepted = concat!(
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"bounded\",\"session_id\":\"wanted\",\"seq\":1,\"command\":\"true\",\"cwd\":\"/\",\"started_at_ms\":1}\n",
            "{\"jsh_execution_version\":2,\"event\":\"start\",\"id\":\"bounded\",\"session_id\":\"wanted\",\"seq\":2,\"command\":\"future\",\"cwd\":\"/future\",\"started_at_ms\":2}\n",
            "{\"jsh_execution_version\":1,\"event\":\"future\",\"id\":\"bounded\",\"payload\":true}\n",
            "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"bounded\",\"exit_code\":0,\"duration_ms\":1,\"cwd_after\":\"/\",\"ended_at_ms\":2}\n"
        );
        fs::write(journal.path(), accepted).unwrap();
        fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o600)).unwrap();
        let records = read_records_with_line_limit(journal.path(), 4).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].record.command, "true");
        assert_eq!(records[0].record.exit_code, Some(0));

        let over_limit = format!(
            "{accepted}{{\"jsh_execution_version\":2,\"event\":\"future\",\"id\":\"orphan\"}}\n"
        );
        fs::write(journal.path(), over_limit).unwrap();
        let error = read_records_with_line_limit(journal.path(), 4).unwrap_err();

        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("event-count limit"));
    }

    #[test]
    fn compaction_cannot_wash_away_over_limit_unknown_events() {
        let (_dir, journal) = journal();
        let accepted = concat!(
            "{\"jsh_execution_version\":1,\"event\":\"start\",\"id\":\"bounded\",\"session_id\":\"wanted\",\"seq\":1,\"command\":\"true\",\"cwd\":\"/\",\"started_at_ms\":1}\n",
            "{\"jsh_execution_version\":2,\"event\":\"start\",\"id\":\"bounded\",\"session_id\":\"wanted\",\"seq\":2,\"command\":\"future\",\"cwd\":\"/future\",\"started_at_ms\":2}\n",
            "{\"jsh_execution_version\":1,\"event\":\"future\",\"id\":\"bounded\",\"payload\":true}\n",
            "{\"jsh_execution_version\":1,\"event\":\"finish\",\"id\":\"bounded\",\"exit_code\":0,\"duration_ms\":1,\"cwd_after\":\"/\",\"ended_at_ms\":2}\n",
        );
        fs::write(journal.path(), accepted).unwrap();
        fs::set_permissions(journal.path(), fs::Permissions::from_mode(0o600)).unwrap();
        let before_compaction = read_records_with_line_limit(journal.path(), 4).unwrap();

        compact_unlocked_with_line_limit(journal.path(), 4).unwrap();
        let compacted = fs::read(journal.path()).unwrap();
        assert_unique_jsonl(&compacted);
        assert_eq!(
            compacted
                .split(|byte| *byte == b'\n')
                .filter(|line| !line.is_empty())
                .count(),
            2
        );
        assert_eq!(
            read_records_with_line_limit(journal.path(), 4).unwrap(),
            before_compaction
        );

        let over_limit = format!(
            "{accepted}{{\"jsh_execution_version\":2,\"event\":\"future\",\"id\":\"orphan\"}}\n"
        );
        fs::write(journal.path(), over_limit.as_bytes()).unwrap();
        let original = fs::read(journal.path()).unwrap();
        let error = compact_unlocked_with_line_limit(journal.path(), 4).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("event-count limit"));
        assert_eq!(fs::read(journal.path()).unwrap(), original);
    }

    #[test]
    fn event_line_limit_counts_only_a_real_newline_as_framing() {
        for terminated in [false, true] {
            let mut bytes = vec![b'x'; MAX_EVENT_LINE_BYTES];
            if terminated {
                bytes.push(b'\n');
            }
            let mut reader = bytes.as_slice();
            let mut line = Vec::new();
            let mut bytes_read = 0;
            assert_eq!(
                read_bounded_line(&mut reader, &mut line, &mut bytes_read).unwrap(),
                Some(true),
                "an event exactly at the payload limit must be retained"
            );
            assert_eq!(line, bytes);
        }

        for terminated in [false, true] {
            let mut bytes = vec![b'x'; MAX_EVENT_LINE_BYTES + 1];
            if terminated {
                bytes.push(b'\n');
            }
            let mut reader = bytes.as_slice();
            let mut line = Vec::new();
            let mut bytes_read = 0;
            assert_eq!(
                read_bounded_line(&mut reader, &mut line, &mut bytes_read).unwrap(),
                Some(false),
                "one byte beyond the payload limit must be discarded"
            );
            assert!(line.is_empty());
        }
    }

    #[test]
    fn compaction_keeps_the_most_recent_execution_records() {
        let (_dir, journal) = journal();
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(journal.path())
            .unwrap();
        for seq in 0..(MAX_RETAINED_EXECUTIONS as u64 + 5) {
            write_compacted_event(
                &mut file,
                &ExecutionEvent::Start(StartEvent {
                    jsh_execution_version: EXECUTION_JOURNAL_VERSION,
                    id: format!("jsh-{seq}"),
                    session_id: Some("tab".into()),
                    seq,
                    command: format!("echo {seq}"),
                    command_truncated: false,
                    cwd: "/tmp".into(),
                    started_at_ms: seq,
                }),
            )
            .unwrap();
        }
        drop(file);

        compact_unlocked(journal.path()).unwrap();
        let records = journal.records().unwrap();
        assert_eq!(records.len(), MAX_RETAINED_EXECUTIONS);
        assert_eq!(records.first().unwrap().seq, 5);
        assert_eq!(
            records.last().unwrap().seq,
            MAX_RETAINED_EXECUTIONS as u64 + 4
        );
    }

    #[test]
    fn compaction_also_enforces_the_byte_target() {
        let (_dir, journal) = journal();
        let output = "x".repeat(MAX_OUTPUT_BYTES);
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(journal.path())
            .unwrap();
        for seq in 0..100_u64 {
            let id = format!("jsh-large-{seq}");
            write_compacted_event(
                &mut file,
                &ExecutionEvent::Start(StartEvent {
                    jsh_execution_version: EXECUTION_JOURNAL_VERSION,
                    id: id.clone(),
                    session_id: Some("tab".into()),
                    seq,
                    command: "failing-command".into(),
                    command_truncated: false,
                    cwd: "/tmp".into(),
                    started_at_ms: seq,
                }),
            )
            .unwrap();
            write_compacted_event(
                &mut file,
                &ExecutionEvent::Output {
                    jsh_execution_version: EXECUTION_JOURNAL_VERSION,
                    id,
                    text: output.clone(),
                    truncated: false,
                    total_bytes: MAX_OUTPUT_BYTES as u64,
                    captured_at_ms: seq,
                },
            )
            .unwrap();
        }
        drop(file);
        assert!(
            fs::metadata(journal.path()).unwrap().len() > COMPACTED_JOURNAL_TARGET_BYTES as u64
        );

        compact_unlocked(journal.path()).unwrap();
        assert!(
            fs::metadata(journal.path()).unwrap().len() <= COMPACTED_JOURNAL_TARGET_BYTES as u64
        );
        let records = journal.records().unwrap();
        assert!(!records.is_empty());
        assert!(records.len() < 100);
        assert_eq!(records.last().unwrap().seq, 99);
    }

    #[test]
    fn journal_symlinks_hard_links_and_fifos_are_rejected_without_touching_targets() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        fs::write(&victim, "keep me\n").unwrap();
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o640)).unwrap();

        let symlink_path = dir.path().join("symlink.jsonl");
        symlink(&victim, &symlink_path).unwrap();
        let symlink_journal = ExecutionJournal::with_path(symlink_path);
        assert!(symlink_journal
            .record_start("jsh-link", None, 1, "true", "/tmp", 1)
            .is_err());

        let hardlink_path = dir.path().join("hardlink.jsonl");
        fs::hard_link(&victim, &hardlink_path).unwrap();
        let hardlink_journal = ExecutionJournal::with_path(hardlink_path);
        assert!(hardlink_journal.records().is_err());

        let fifo_path = dir.path().join("fifo.jsonl");
        mkfifo(&fifo_path, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
        let fifo_journal = ExecutionJournal::with_path(fifo_path);
        assert!(fifo_journal.records().is_err());
        assert!(fifo_journal
            .record_start("jsh-fifo", None, 1, "true", "/tmp", 1)
            .is_err());

        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me\n");
        assert_eq!(
            fs::metadata(&victim).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[test]
    fn journal_lock_special_files_never_block_or_change_a_target() {
        for kind in ["symlink", "hardlink", "fifo"] {
            let dir = tempfile::tempdir().unwrap();
            let victim = dir.path().join("victim");
            let journal = ExecutionJournal::with_path(dir.path().join("events.jsonl"));
            fs::write(&victim, "keep lock\n").unwrap();
            fs::set_permissions(&victim, fs::Permissions::from_mode(0o640)).unwrap();
            match kind {
                "symlink" => symlink(&victim, &journal.lock_path).unwrap(),
                "hardlink" => fs::hard_link(&victim, &journal.lock_path).unwrap(),
                "fifo" => {
                    fs::remove_file(&victim).unwrap();
                    mkfifo(&journal.lock_path, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
                }
                _ => unreachable!(),
            }

            assert!(journal
                .record_start("jsh-lock", None, 1, "true", "/tmp", 1)
                .is_err());
            assert!(!journal.path().exists());
            if kind != "fifo" {
                assert_eq!(fs::read_to_string(&victim).unwrap(), "keep lock\n");
                assert_eq!(
                    fs::metadata(&victim).unwrap().permissions().mode() & 0o777,
                    0o640
                );
            }
        }
    }

    #[test]
    fn journal_parent_symlink_is_rejected_without_writing_through_it() {
        let dir = tempfile::tempdir().unwrap();
        let real_parent = dir.path().join("real");
        let linked_parent = dir.path().join("linked");
        fs::create_dir(&real_parent).unwrap();
        fs::set_permissions(&real_parent, fs::Permissions::from_mode(0o750)).unwrap();
        symlink(&real_parent, &linked_parent).unwrap();
        let journal = ExecutionJournal::with_path(linked_parent.join("events.jsonl"));

        assert!(journal
            .record_start("jsh-parent", None, 1, "true", "/tmp", 1)
            .is_err());
        assert!(!real_parent.join("events.jsonl").exists());
        assert!(!real_parent.join("executions.lock").exists());
        assert_eq!(
            fs::metadata(&real_parent).unwrap().permissions().mode() & 0o777,
            0o750
        );
    }

    #[test]
    fn journal_reader_rejects_a_file_beyond_the_recovery_budget() {
        let (_dir, journal) = journal();
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(journal.path())
            .unwrap();
        file.set_len(MAX_JOURNAL_READ_BYTES + 1).unwrap();
        drop(file);

        assert!(journal.records().is_err());
        assert!(journal
            .record_start("jsh-too-large", None, 1, "true", "/tmp", 1)
            .is_err());
        assert_eq!(
            fs::metadata(journal.path()).unwrap().len(),
            MAX_JOURNAL_READ_BYTES + 1
        );
    }

    #[test]
    fn decoder_retains_only_the_newest_bounded_execution_set() {
        let (_dir, journal) = journal();
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(journal.path())
            .unwrap();
        for seq in 0..(MAX_RETAINED_EXECUTIONS as u64 + 5) {
            write_compacted_event(
                &mut file,
                &ExecutionEvent::Start(StartEvent {
                    jsh_execution_version: EXECUTION_JOURNAL_VERSION,
                    id: format!("jsh-bounded-{seq}"),
                    session_id: None,
                    seq,
                    command: "true".into(),
                    command_truncated: false,
                    cwd: "/tmp".into(),
                    started_at_ms: seq,
                }),
            )
            .unwrap();
        }
        drop(file);

        let records = journal.records().unwrap();
        assert_eq!(records.len(), MAX_RETAINED_EXECUTIONS);
        assert_eq!(records.first().unwrap().seq, 5);
        assert_eq!(
            records.last().unwrap().seq,
            MAX_RETAINED_EXECUTIONS as u64 + 4
        );
    }

    #[test]
    fn compaction_preserves_physical_retention_order_across_restart() {
        let (_dir, journal) = journal();
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(journal.path())
            .unwrap();
        write_compacted_event(
            &mut file,
            &ExecutionEvent::Start(StartEvent {
                jsh_execution_version: EXECUTION_JOURNAL_VERSION,
                id: "restarted".into(),
                session_id: Some("wanted".into()),
                seq: u64::MAX,
                command: "old".into(),
                command_truncated: false,
                cwd: "/tmp".into(),
                started_at_ms: u64::MAX,
            }),
        )
        .unwrap();
        for ordinal in 1..MAX_RETAINED_EXECUTIONS {
            write_compacted_event(
                &mut file,
                &ExecutionEvent::Start(StartEvent {
                    jsh_execution_version: EXECUTION_JOURNAL_VERSION,
                    id: format!("other-{ordinal}"),
                    session_id: Some("wanted".into()),
                    seq: ordinal as u64,
                    command: "other".into(),
                    command_truncated: false,
                    cwd: "/tmp".into(),
                    started_at_ms: ordinal as u64,
                }),
            )
            .unwrap();
        }
        for (id, command) in [("restarted", "new"), ("zz-newest", "newest")] {
            write_compacted_event(
                &mut file,
                &ExecutionEvent::Start(StartEvent {
                    jsh_execution_version: EXECUTION_JOURNAL_VERSION,
                    id: id.into(),
                    session_id: Some("wanted".into()),
                    seq: 0,
                    command: command.into(),
                    command_truncated: false,
                    cwd: "/tmp".into(),
                    started_at_ms: 0,
                }),
            )
            .unwrap();
        }
        drop(file);

        let before = read_records(journal.path()).unwrap();
        assert_eq!(before.len(), MAX_RETAINED_EXECUTIONS);
        assert!(before.iter().any(|record| {
            record.record.id == "restarted"
                && record.record.seq == 0
                && record.record.command == "new"
        }));
        assert!(before.iter().any(|record| record.record.id == "zz-newest"));
        assert!(!before.iter().any(|record| record.record.id == "other-1"));
        assert!(before.iter().any(|record| record.record.id == "other-2"));

        compact_unlocked(journal.path()).unwrap();
        assert_eq!(read_records(journal.path()).unwrap(), before);
        let compacted = fs::read(journal.path()).unwrap();
        assert_unique_jsonl(&compacted);
        let lines = compacted
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>();
        assert_eq!(lines.len(), MAX_RETAINED_EXECUTIONS);
        let id_at = |index: usize| {
            serde_json::from_slice::<serde_json::Value>(lines[index]).unwrap()["id"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(id_at(0), "other-2");
        assert_eq!(id_at(lines.len() - 2), "restarted");
        assert_eq!(id_at(lines.len() - 1), "zz-newest");

        journal
            .record_start("post-compact", Some("wanted"), 0, "post", "/tmp", 0)
            .unwrap();
        let after_append = journal.records().unwrap();
        assert_eq!(after_append.len(), MAX_RETAINED_EXECUTIONS);
        assert!(after_append.iter().any(|record| record.id == "restarted"));
        assert!(after_append.iter().any(|record| record.id == "zz-newest"));
        assert!(after_append
            .iter()
            .any(|record| record.id == "post-compact"));
        assert!(!after_append.iter().any(|record| record.id == "other-2"));
        assert!(after_append.iter().any(|record| record.id == "other-3"));
    }
}
