//! Read-only physical scope for archived execution search. Git markers delimit
//! directory groups for the search.
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const MAX_CACHED_CWDS: usize = 256;
const MAX_ANCESTORS: usize = 128;
const MAX_PATH_BYTES: usize = 4096;
const MAX_GIT_FILE_BYTES: usize = 8192;

pub(super) struct SearchScopeGuard {
    scope: Scope,
    cache: HashMap<String, bool>,
}

enum Scope {
    All,
    Cwd(String),
    Physical {
        root: PathBuf,
        label: String,
        project: bool,
    },
}

enum Boundary {
    Git(PathBuf),
    None,
    Blocked,
}

impl SearchScopeGuard {
    pub(super) fn new(scope: &super::ContextSearchScope) -> io::Result<Self> {
        match scope {
            super::ContextSearchScope::All => Ok(Self::with_scope(Scope::All)),
            super::ContextSearchScope::Cwd(cwd) => Ok(Self::with_scope(Scope::Cwd(cwd.clone()))),
            super::ContextSearchScope::Project => Self::project_at(&std::env::current_dir()?),
        }
    }

    fn with_scope(scope: Scope) -> Self {
        Self {
            scope,
            cache: HashMap::new(),
        }
    }

    fn project_at(cwd: &Path) -> io::Result<Self> {
        let cwd = fs::canonicalize(cwd)?;
        if !cwd.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "search scope is not a directory",
            ));
        }
        let (root, project) = match nearest_boundary(&cwd) {
            Boundary::Git(root) => (root, true),
            // An unreadable boundary or an exhausted ancestor budget limits
            // the search to the current directory.
            Boundary::None | Boundary::Blocked => (cwd, false),
        };
        let label = root
            .to_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "search scope is not UTF-8"))?
            .to_owned();
        Ok(Self::with_scope(Scope::Physical {
            root,
            label,
            project,
        }))
    }

    pub(super) fn kind(&self) -> &'static str {
        match &self.scope {
            Scope::All => "all",
            Scope::Cwd(_) | Scope::Physical { project: false, .. } => "cwd",
            Scope::Physical { project: true, .. } => "project",
        }
    }

    pub(super) fn root(&self) -> Option<&str> {
        match &self.scope {
            Scope::All => None,
            Scope::Cwd(cwd) => Some(cwd),
            Scope::Physical { label, .. } => Some(label),
        }
    }

    pub(super) fn matches(&mut self, cwd: &str) -> bool {
        let (root, project) = match &self.scope {
            Scope::All => return true,
            Scope::Cwd(expected) => return cwd == expected,
            Scope::Physical { root, project, .. } => (root, *project),
        };
        if let Some(result) = self.cache.get(cwd) {
            return *result;
        }
        if cwd.len() > MAX_PATH_BYTES || !Path::new(cwd).is_absolute() {
            return false;
        }
        let result = fs::canonicalize(cwd).ok().filter(|path| path.is_dir()).is_some_and(|path| {
            if project {
                path.starts_with(root) && matches!(nearest_boundary(&path), Boundary::Git(candidate) if candidate == *root)
            } else {
                path == *root
            }
        });
        // The journal bounds candidate records. A full cache still allows
        // checking later directories without retaining another cache entry.
        if self.cache.len() < MAX_CACHED_CWDS {
            self.cache.insert(cwd.to_owned(), result);
        }
        result
    }
}

fn nearest_boundary(cwd: &Path) -> Boundary {
    for (index, directory) in cwd.ancestors().enumerate() {
        if index >= MAX_ANCESTORS {
            return Boundary::Blocked;
        }
        let marker = directory.join(".git");
        let metadata = match fs::symlink_metadata(&marker) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => return Boundary::Blocked,
        };
        if metadata.is_dir() {
            return Boundary::Git(directory.to_owned());
        }
        if !metadata.is_file() || metadata.len() > MAX_GIT_FILE_BYTES as u64 {
            return Boundary::Blocked;
        }
        // Linked worktrees and submodules use a regular gitdir pointer. Read
        // the bounded marker to determine the worktree boundary.
        let mut bytes = Vec::new();
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK | nix::libc::O_CLOEXEC);
        }
        let Ok(file) = options.open(&marker) else {
            return Boundary::Blocked;
        };
        if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
            return Boundary::Blocked;
        }
        if file
            .take(MAX_GIT_FILE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() > MAX_GIT_FILE_BYTES
        {
            return Boundary::Blocked;
        }
        let target = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| text.trim().strip_prefix("gitdir:"))
            .map(str::trim)
            .filter(|text| !text.is_empty() && !text.chars().any(char::is_control));
        return match target {
            Some(target) if directory.join(target).is_dir() => Boundary::Git(directory.to_owned()),
            _ => Boundary::Blocked,
        };
    }
    Boundary::None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "jsh-search-scope-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            Self(fs::canonicalize(root).unwrap())
        }
        fn dir(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(&path).unwrap();
            path
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn spelling(path: &Path) -> &str {
        path.to_str().unwrap()
    }

    #[test]
    fn project_contains_siblings_but_not_nested_distinct_repositories_or_fake_cwds() {
        let f = Fixture::new();
        let root = f.dir("repo");
        f.dir("repo/.git");
        let current = f.dir("repo/src/deep");
        let sibling = f.dir("repo/tests");
        let nested = f.dir("repo/vendor/nested");
        f.dir("repo/vendor/nested/.git");
        let other = f.dir("other");
        let mut scope = SearchScopeGuard::project_at(&current).unwrap();
        assert_eq!(scope.kind(), "project");
        assert_eq!(scope.root(), Some(spelling(&root)));
        assert!(scope.matches(spelling(&root)));
        assert!(scope.matches(spelling(&current)));
        assert!(scope.matches(spelling(&sibling)));
        assert!(!scope.matches(spelling(&nested)));
        assert!(!scope.matches(spelling(&other)));
        assert!(!scope.matches(spelling(&root.join("missing"))));
        assert!(!scope.matches("repo/src/deep"));
        fs::write(root.join("file"), b"not a directory").unwrap();
        assert!(!scope.matches(spelling(&root.join("file"))));
    }

    #[test]
    fn gitdir_file_scopes_the_worktree_not_its_metadata_or_another_worktree() {
        let f = Fixture::new();
        let worktree = f.dir("worktree");
        let child = f.dir("worktree/src");
        let metadata = f.dir("metadata/worktrees/one");
        fs::write(worktree.join(".git"), "gitdir: ../metadata/worktrees/one\n").unwrap();
        let other = f.dir("other-tree");
        fs::write(other.join(".git"), "gitdir: ../metadata/worktrees/one\n").unwrap();
        let mut scope = SearchScopeGuard::project_at(&child).unwrap();
        assert_eq!(scope.kind(), "project");
        assert_eq!(scope.root(), Some(spelling(&worktree)));
        assert!(scope.matches(spelling(&child)));
        assert!(!scope.matches(spelling(&metadata)));
        assert!(!scope.matches(spelling(&other)));
    }

    #[test]
    fn non_git_fallback_is_exact_physical_cwd_and_malformed_markers_block_parent_scope() {
        let f = Fixture::new();
        let directory = f.dir("plain");
        let child = f.dir("plain/child");
        let mut scope = SearchScopeGuard::project_at(&directory).unwrap();
        assert_eq!(scope.kind(), "cwd");
        assert!(scope.matches(spelling(&directory)));
        assert!(!scope.matches(spelling(&child)));
        let outer = f.dir("outer");
        f.dir("outer/.git");
        let malformed = f.dir("outer/broken");
        let inner = f.dir("outer/broken/deep");
        fs::write(malformed.join(".git"), "not a gitdir pointer").unwrap();
        let mut scope = SearchScopeGuard::project_at(&outer).unwrap();
        assert!(!scope.matches(spelling(&inner)));
        let mut narrow = SearchScopeGuard::project_at(&inner).unwrap();
        assert_eq!(narrow.kind(), "cwd");
        assert!(narrow.matches(spelling(&inner)));
        assert!(!narrow.matches(spelling(&outer)));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_out_cannot_escape_project_and_physical_alias_is_resolved() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let root = f.dir("repo");
        f.dir("repo/.git");
        let outside = f.dir("outside");
        let child = f.dir("repo/child");
        symlink(&outside, root.join("escape")).unwrap();
        symlink(&child, f.0.join("alias")).unwrap();
        let mut scope = SearchScopeGuard::project_at(&root).unwrap();
        assert!(!scope.matches(spelling(&root.join("escape"))));
        assert!(scope.matches(spelling(&f.0.join("alias"))));
        symlink(&outside, root.join("nested-marker")).unwrap();
        assert!(!scope.matches(spelling(&root.join("nested-marker"))));
    }

    #[test]
    fn explicit_archived_cwd_and_all_require_no_filesystem_or_git_metadata() {
        let archived = "nonexistent/old/../literal".to_owned();
        let mut exact =
            SearchScopeGuard::new(&super::super::ContextSearchScope::Cwd(archived.clone()))
                .unwrap();
        assert_eq!(exact.kind(), "cwd");
        assert_eq!(exact.root(), Some(archived.as_str()));
        assert!(exact.matches(&archived));
        assert!(!exact.matches("nonexistent/literal"));
        let mut all = SearchScopeGuard::new(&super::super::ContextSearchScope::All).unwrap();
        assert_eq!(all.kind(), "all");
        assert_eq!(all.root(), None);
        assert!(all.matches("arbitrary old record"));
    }

    #[test]
    fn cache_storage_is_bounded_without_dropping_later_genuine_matches() {
        let f = Fixture::new();
        let root = f.dir("repo");
        f.dir("repo/.git");
        let mut scope = SearchScopeGuard::project_at(&root).unwrap();
        assert!(scope.matches(spelling(&root)));
        for n in 0..MAX_CACHED_CWDS {
            let missing = root.join(format!("missing-{n}"));
            assert!(!scope.matches(spelling(&missing)));
        }
        assert_eq!(scope.cache.len(), MAX_CACHED_CWDS);
        assert!(scope.matches(spelling(&root)));
        assert!(scope.matches(spelling(&f.dir("repo/late"))));
        assert_eq!(scope.cache.len(), MAX_CACHED_CWDS);
    }
}
