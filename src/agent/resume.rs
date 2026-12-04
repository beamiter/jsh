//! Explicit private persistence for the standalone Agent. No provider or command
//! is dispatched here; jagent restore deliberately suspends uncertain outcomes.
use jagent::{AgentSession, AgentSessionSnapshot};
use nix::fcntl::{Flock, FlockArg};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
const MAX_RECORDS: usize = 32;
const MAX_FILE: u64 = 2 * jagent::session::MAX_AGENT_SNAPSHOT_JSON_BYTES as u64 + 16384;

pub(super) enum Entry {
    Ordinary(Vec<String>),
    Save { id: String, goal: Vec<String> },
    Resume(String),
    Forget(String),
    List { json: bool },
    Help,
}
pub(super) fn parse(args: &[String]) -> Result<Entry, &'static str> {
    match args.first().map(String::as_str) {
        Some("--help") if args.len() == 1 => Ok(Entry::Help),
        Some("--list") if args.len() == 1 => Ok(Entry::List { json: false }),
        Some("--list") if args.len() == 2 && args[1] == "--json" => Ok(Entry::List { json: true }),
        Some("--resume") | Some("--forget") if args.len() == 2 && valid_id(&args[1]) => {
            if args[0] == "--resume" {
                Ok(Entry::Resume(args[1].clone()))
            } else {
                Ok(Entry::Forget(args[1].clone()))
            }
        }
        Some("--save") if args.len() >= 3 && valid_id(&args[1]) => Ok(Entry::Save {
            id: args[1].clone(),
            goal: args[2..].to_vec(),
        }),
        Some("--save" | "--resume" | "--forget" | "--help" | "--list") => {
            Err("use agent --save ID GOAL, --resume ID, --forget ID, or --list [--json]")
        }
        Some("--") => Ok(Entry::Ordinary(args[1..].to_vec())),
        _ => Ok(Entry::Ordinary(args.to_vec())),
    }
}
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
}
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn lock(path: &Path) -> io::Result<Flock<File>> {
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => {
            file.sync_all()?;
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let file = crate::session::open_private_file(path)?;
    Flock::lock(file, FlockArg::LockExclusiveNonblock)
        .map_err(|(_, error)| io::Error::other(format!("Agent session is in use: {error}")))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u32,
    id: String,
    origin_cwd: PathBuf,
    cwd: PathBuf,
    /// Inner parsing uses jagent's bounded structural snapshot decoder.
    snapshot: Option<String>,
}
/// Saved factual state only. This is not an active-owner or resume-availability
/// claim: listing never probes a lock or restores/rearms an Agent session.
#[derive(Serialize)]
pub(super) struct CheckpointSummary {
    pub id: String,
    pub state: &'static str,
}

fn private_metadata(metadata: &fs::Metadata, directory: bool) -> bool {
    // SAFETY: geteuid has no preconditions and only reads process identity.
    metadata.uid() == unsafe { nix::libc::geteuid() }
        && metadata.mode() & 0o077 == 0
        && if directory {
            metadata.is_dir()
        } else {
            metadata.is_file() && metadata.nlink() == 1
        }
}

pub(super) fn list() -> io::Result<Vec<CheckpointSummary>> {
    let directory = crate::session::sessions_dir_read_only()
        .parent()
        .ok_or_else(|| invalid("no Agent state parent"))?
        .join("agents");
    list_in(&directory, &std::env::current_dir()?)
}

fn read_saved(file: &mut File) -> io::Result<Saved> {
    let mut bytes = Vec::new();
    Read::by_ref(file)
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(invalid("Agent checkpoint grew past its byte limit"));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

fn list_in(directory: &Path, origin: &Path) -> io::Result<Vec<CheckpointSummary>> {
    let metadata = match fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() || !private_metadata(&metadata, true) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Saved Agent directory is not private",
        ));
    }
    let origin = fs::canonicalize(origin)?;
    let mut sessions = Vec::new();
    let mut records = 0;
    for (index, entry) in fs::read_dir(directory)?.enumerate() {
        if index >= MAX_RECORDS * 3 + 8 {
            return Err(invalid("Agent state directory exceeds its entry limit"));
        }
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
            .filter(|id| valid_id(id))
        else {
            continue;
        };
        records += 1;
        if records > MAX_RECORDS {
            return Err(invalid("Agent checkpoint count exceeds its limit"));
        }
        let row = (|| -> io::Result<CheckpointSummary> {
            let mut file = OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK | nix::libc::O_CLOEXEC)
                .open(entry.path())?;
            let metadata = file.metadata()?;
            if !private_metadata(&metadata, false) || metadata.len() > MAX_FILE {
                return Err(invalid("checkpoint is not a bounded private file"));
            }
            let saved = read_saved(&mut file)?;
            if saved.version != 1
                || saved.id != id
                || !saved.cwd.is_absolute()
                || !saved.origin_cwd.is_absolute()
                || fs::canonicalize(&saved.origin_cwd)? != origin
            {
                return Err(invalid("checkpoint is outside this starting directory"));
            }
            let state = match saved.snapshot {
                None => "closed",
                Some(snapshot) => {
                    let snapshot =
                        AgentSessionSnapshot::from_json(&snapshot).map_err(io::Error::other)?;
                    if snapshot.version() != 1 {
                        return Err(invalid("unsupported checkpoint snapshot version"));
                    }
                    use jagent::AgentState;
                    match snapshot.state() {
                        AgentState::Ready => "ready",
                        AgentState::AwaitingModel => "awaiting_model",
                        AgentState::AwaitingApproval { .. } => "awaiting_approval",
                        AgentState::AwaitingObservation { .. } => "awaiting_observation",
                        AgentState::Completed => "completed",
                        AgentState::Cancelled => "cancelled",
                        AgentState::TurnLimitReached => "turn_limit_reached",
                    }
                }
            };
            Ok(CheckpointSummary {
                id: id.into(),
                state,
            })
        })();
        // Unsafe/corrupt/other-project records are not disclosed or repaired.
        if let Ok(row) = row {
            sessions.push(row);
        }
    }
    sessions.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(sessions)
}

pub(super) struct Store {
    id: String,
    directory: PathBuf,
    origin_cwd: PathBuf,
    _lock: Flock<File>,
}
impl Store {
    pub fn open(id: &str, create: bool) -> io::Result<Self> {
        let directory = crate::session::sessions_dir()
            .parent()
            .ok_or_else(|| invalid("no Agent state parent"))?
            .join("agents");
        Self::open_in(&directory, id, create)
    }
    fn open_in(directory: &Path, id: &str, create: bool) -> io::Result<Self> {
        if !valid_id(id) {
            return Err(invalid("invalid Agent session ID"));
        }
        crate::session::ensure_private_directory(directory)?;
        let _catalog = lock(&directory.join(".catalog.lock"))?;
        let path = directory.join(format!("{id}.json"));
        if create {
            let mut count = 0;
            let mut seen = 0;
            for entry in fs::read_dir(directory)? {
                let entry = entry?;
                seen += 1;
                if seen > MAX_RECORDS * 3 + 8 {
                    return Err(invalid("Agent state directory exceeds its entry limit"));
                }
                if entry.path().extension().is_some_and(|ext| ext == "json") {
                    count += 1;
                }
            }
            if count >= MAX_RECORDS {
                return Err(invalid(
                    "Agent session limit reached; use agent --forget ID",
                ));
            }
            if fs::symlink_metadata(&path).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "Agent session already exists",
                ));
            }
            // Reserve this ID while holding the catalog lock. Never overwrite a
            // previous session merely because a new invocation chose its name.
            // The stable per-session lock is acquired below before reserving.
        } else {
            crate::session::open_private_file(&path)?;
        }
        let guard = lock(&directory.join(format!("{id}.lock")))?;
        // Only this ID's exclusive owner can remove its abandoned atomic-write
        // files. The dot delimiter cannot occur in another valid ID.
        let prefix = format!("checkpoint-{id}.");
        for (seen, entry) in fs::read_dir(directory)?.enumerate() {
            if seen > MAX_RECORDS * 3 + 8 {
                return Err(invalid("Agent state directory exceeds its entry limit"));
            }
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with(&prefix))
            {
                crate::session::open_private_file(&entry.path())?;
                fs::remove_file(entry.path())?;
            }
        }
        if create {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_CLOEXEC)
                .open(path)?
                .sync_all()?;
        }
        Ok(Self {
            id: id.into(),
            directory: directory.into(),
            origin_cwd: std::env::current_dir()?,
            _lock: guard,
        })
    }
    pub fn load(&mut self) -> io::Result<(AgentSession, PathBuf)> {
        let mut file = crate::session::open_private_file(&self.path())?;
        if file.metadata()?.len() > MAX_FILE {
            return Err(invalid("Agent checkpoint exceeds its byte limit"));
        }
        let saved = read_saved(&mut file)?;
        if saved.version != 1
            || saved.id != self.id
            || !saved.cwd.is_absolute()
            || !saved.cwd.is_dir()
            || fs::canonicalize(&saved.origin_cwd)? != fs::canonicalize(std::env::current_dir()?)?
        {
            return Err(invalid(
                "Agent checkpoint identity or starting directory changed",
            ));
        }
        self.origin_cwd = saved.origin_cwd;
        let snapshot = saved
            .snapshot
            .ok_or_else(|| invalid("Agent session was closed and cannot be resumed"))?;
        let snapshot = AgentSessionSnapshot::from_json(&snapshot).map_err(io::Error::other)?;
        let session = AgentSession::restore(snapshot).map_err(io::Error::other)?;
        Ok((session, saved.cwd))
    }
    fn path(&self) -> PathBuf {
        self.directory.join(format!("{}.json", self.id))
    }
    pub fn save(&self, session: &AgentSession, cwd: &Path) -> io::Result<()> {
        crate::session::ensure_private_directory(&self.directory)?;
        let snapshot = session
            .snapshot()
            .map(|value| value.to_json())
            .transpose()
            .map_err(io::Error::other)?;
        let bytes = serde_json::to_vec(&Saved {
            version: 1,
            id: self.id.clone(),
            origin_cwd: self.origin_cwd.clone(),
            cwd: cwd.into(),
            snapshot,
        })
        .map_err(io::Error::other)?;
        if bytes.len() as u64 > MAX_FILE {
            return Err(invalid("Agent checkpoint exceeds its byte limit"));
        }
        let prefix = format!("checkpoint-{}.", self.id);
        let mut temporary = tempfile::Builder::new()
            .prefix(&prefix)
            .tempfile_in(&self.directory)?;
        temporary.write_all(&bytes)?;
        temporary.as_file().sync_all()?;
        temporary
            .persist(self.path())
            .map_err(|failure| failure.error)?;
        File::open(&self.directory)?.sync_all()
    }
    pub fn forget(self) -> io::Result<()> {
        let catalog = lock(&self.directory.join(".catalog.lock"))?;
        fs::remove_file(self.path())?;
        // All openers take catalog then try the session lock without waiting.
        // No other opener can hold a successful lock on this inode. Remove it
        // while catalog is held, and drop our ownership before releasing that
        // catalog so an ID can be deliberately reused without accumulating locks.
        fs::remove_file(self.directory.join(format!("{}.lock", self.id)))?;
        let result = File::open(&self.directory)?.sync_all();
        drop(self);
        drop(catalog);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jagent::AgentState;
    use std::os::unix::fs::PermissionsExt;
    fn directory() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }
    fn session() -> AgentSession {
        let mut session = AgentSession::new(4);
        session.submit_user("inspect").unwrap();
        session
    }
    #[test]
    fn parser_preserves_ordinary_goals_and_requires_explicit_persistence() {
        assert!(matches!(
            parse(&["explain".into(), "a".into()]).unwrap(),
            Entry::Ordinary(_)
        ));
        assert!(matches!(
            parse(&["--".into(), "--resume".into()]).unwrap(),
            Entry::Ordinary(_)
        ));
        for bad in [
            vec!["--resume".into()],
            vec!["--resume".into(), "../escape".into()],
            vec!["--save".into(), "safe".into()],
        ] {
            assert!(parse(&bad).is_err());
        }
    }
    #[test]
    fn durable_unknown_model_and_command_outcomes_never_rearm_themselves() {
        let dir = directory();
        let cwd = std::env::current_dir().unwrap();
        let mut store = Store::open_in(dir.path(), "model", true).unwrap();
        store.save(&session(), &cwd).unwrap();
        let (model, _) = store.load().unwrap();
        assert_eq!(model.state(), AgentState::Ready);
        assert!(model.model_request_token().is_none());
        assert!(model.can_retry_model());
        let mut pending = session();
        pending
            .accept_model_reply(r#"{"action":"run","command":"printf checked"}"#)
            .unwrap();
        store.save(&pending, &cwd).unwrap();
        let (mut recovered, _) = store.load().unwrap();
        let id = recovered.pending_proposal().unwrap().id;
        assert!(matches!(
            recovered.state(),
            AgentState::AwaitingApproval { .. }
        ));
        let _approved = recovered.approve(id).unwrap();
        store.save(&recovered, &cwd).unwrap();
        let (unknown, _) = store.load().unwrap();
        assert!(matches!(
            unknown.state(),
            AgentState::Ready | AgentState::TurnLimitReached
        ));
        assert!(unknown.pending_proposal().is_none());
        assert!(unknown.model_request_token().is_none());
        store.save(&unknown, &cwd).unwrap();
        assert!(store.load().unwrap().0.model_request_token().is_none());
        assert_eq!(
            fs::metadata(store.path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    #[test]
    fn crashed_temporary_files_are_cleaned_only_after_exclusive_ownership() {
        let dir = directory();
        let store = Store::open_in(dir.path(), "held", true).unwrap();
        store
            .save(&session(), &std::env::current_dir().unwrap())
            .unwrap();
        let orphan = dir.path().join("checkpoint-held.abandoned");
        let other = dir.path().join("checkpoint-held-other.abandoned");
        fs::write(&orphan, b"private incomplete checkpoint").unwrap();
        fs::write(&other, b"other owner").unwrap();
        assert!(Store::open_in(dir.path(), "held", false).is_err());
        assert!(
            orphan.exists(),
            "a live owner must retain its temporary write"
        );
        drop(store);
        let mut recovered = Store::open_in(dir.path(), "held", false).unwrap();
        assert!(!orphan.exists());
        assert!(
            other.exists(),
            "an ID prefix cannot consume another ID's files"
        );
        let (mut session, cwd) = recovered.load().unwrap();
        session.cancel();
        recovered.save(&session, &cwd).unwrap();
        assert!(
            recovered.load().is_err(),
            "closed approvals cannot be revived"
        );
        recovered.forget().unwrap();
        drop(Store::open_in(dir.path(), "held", true).unwrap());
    }

    #[test]
    fn exclusive_private_records_refuse_overwrite_aliases_oversize_and_capacity() {
        let dir = directory();
        let store = Store::open_in(dir.path(), "held", true).unwrap();
        assert!(Store::open_in(dir.path(), "held", false).is_err());
        assert!(Store::open_in(dir.path(), "held", true).is_err());
        store
            .save(&session(), &std::env::current_dir().unwrap())
            .unwrap();
        drop(store);
        std::os::unix::fs::symlink(dir.path().join("held.json"), dir.path().join("alias.json"))
            .unwrap();
        assert!(Store::open_in(dir.path(), "alias", false).is_err());
        fs::remove_file(dir.path().join("alias.json")).unwrap();
        let mut reopened = Store::open_in(dir.path(), "held", false).unwrap();
        let mut saved: serde_json::Value =
            serde_json::from_slice(&fs::read(reopened.path()).unwrap()).unwrap();
        saved["id"] = "other".into();
        fs::write(reopened.path(), serde_json::to_vec(&saved).unwrap()).unwrap();
        assert!(reopened.load().is_err());
        reopened
            .save(&session(), &std::env::current_dir().unwrap())
            .unwrap();
        OpenOptions::new()
            .write(true)
            .open(reopened.path())
            .unwrap()
            .set_len(MAX_FILE + 1)
            .unwrap();
        assert!(reopened.load().is_err());
        reopened.forget().unwrap();
        for index in 0..MAX_RECORDS {
            drop(Store::open_in(dir.path(), &format!("item-{index}"), true).unwrap());
        }
        assert!(Store::open_in(dir.path(), "extra", true).is_err());
    }
    #[test]
    fn listing_is_a_read_only_scoped_snapshot_even_while_the_real_owner_is_locked() {
        let dir = directory();
        let origin = dir.path().join("project");
        fs::create_dir(&origin).unwrap();
        let states = dir.path().join("agents");
        let mut held = Store::open_in(&states, "held", true).unwrap();
        held.origin_cwd = origin.clone();
        held.save(&session(), &origin).unwrap();
        let before = fs::read(held.path()).unwrap();
        let metadata = fs::metadata(held.path()).unwrap();
        let listed = list_in(&states, &origin).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "held");
        assert_eq!(listed[0].state, "awaiting_model");
        let after = fs::metadata(held.path()).unwrap();
        assert_eq!(fs::read(held.path()).unwrap(), before);
        assert_eq!(
            (
                metadata.mode(),
                metadata.mtime(),
                metadata.mtime_nsec(),
                metadata.ctime(),
                metadata.ctime_nsec()
            ),
            (
                after.mode(),
                after.mtime(),
                after.mtime_nsec(),
                after.ctime(),
                after.ctime_nsec()
            )
        );
        assert!(
            Store::open_in(&states, "held", false).is_err(),
            "listing did not steal or release the owner's lease"
        );
        let other = dir.path().join("other");
        fs::create_dir(&other).unwrap();
        assert!(list_in(&states, &other).unwrap().is_empty());
    }
    #[test]
    fn listing_never_repairs_missing_insecure_or_malformed_state() {
        let dir = directory();
        let origin = dir.path();
        let absent = origin.join("absent");
        assert!(list_in(&absent, origin).unwrap().is_empty());
        assert!(!absent.exists());
        let states = origin.join("agents");
        let mut saved = Store::open_in(&states, "valid", true).unwrap();
        saved.origin_cwd = origin.into();
        saved.save(&session(), origin).unwrap();
        drop(saved);
        fs::write(states.join("corrupt.json"), b"{invalid secret-goal}").unwrap();
        fs::set_permissions(
            states.join("corrupt.json"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        std::os::unix::fs::symlink(states.join("valid.json"), states.join("linked.json")).unwrap();
        let mut malformed: serde_json::Value =
            serde_json::from_slice(&fs::read(states.join("valid.json")).unwrap()).unwrap();
        malformed["id"] = "mismatch".into();
        fs::write(
            states.join("wrong.json"),
            serde_json::to_vec(&malformed).unwrap(),
        )
        .unwrap();
        fs::set_permissions(states.join("wrong.json"), fs::Permissions::from_mode(0o600)).unwrap();
        let mut future: serde_json::Value =
            serde_json::from_slice(&fs::read(states.join("valid.json")).unwrap()).unwrap();
        future["id"] = "future".into();
        let mut snapshot: serde_json::Value =
            serde_json::from_str(future["snapshot"].as_str().unwrap()).unwrap();
        snapshot["version"] = 999.into();
        future["snapshot"] = serde_json::to_string(&snapshot).unwrap().into();
        fs::write(
            states.join("future.json"),
            serde_json::to_vec(&future).unwrap(),
        )
        .unwrap();
        fs::set_permissions(
            states.join("future.json"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let listed = list_in(&states, origin).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "valid");
        fs::set_permissions(states.join("valid.json"), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(list_in(&states, origin).unwrap().is_empty());
        assert_eq!(
            fs::metadata(states.join("valid.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
        fs::set_permissions(&states, fs::Permissions::from_mode(0o770)).unwrap();
        assert_eq!(
            list_in(&states, origin).err().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            fs::metadata(&states).unwrap().permissions().mode() & 0o777,
            0o770
        );
        let alias = origin.join("alias");
        std::os::unix::fs::symlink(&states, &alias).unwrap();
        assert!(list_in(&alias, origin).is_err());
    }
    #[test]
    fn list_flags_are_explicit_and_never_reinterpret_ordinary_goals() {
        assert!(matches!(
            parse(&["--list".into()]).unwrap(),
            Entry::List { json: false }
        ));
        assert!(matches!(
            parse(&["--list".into(), "--json".into()]).unwrap(),
            Entry::List { json: true }
        ));
        assert!(parse(&["--list".into(), "extra".into()]).is_err());
        assert!(matches!(
            parse(&["--".into(), "--list".into()]).unwrap(),
            Entry::Ordinary(_)
        ));
    }
}
