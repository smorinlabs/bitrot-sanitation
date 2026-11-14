//! Shipped fakes (R01 F013): in-memory stand-ins for the ports, usable by
//! this crate's tests and by downstream crates' tests.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use crate::ports::{Clock, FileKind, FsPort, GitPort};

fn not_found(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("{}: not found", path.display()),
    )
}

#[derive(Debug, Clone)]
enum Node {
    File,
    Dir,
    Symlink(PathBuf),
}

/// An in-memory filesystem: files, directories, and symlinks under `/`.
#[derive(Debug, Default)]
pub struct FakeFs {
    nodes: Mutex<BTreeMap<PathBuf, Node>>,
    case_insensitive: bool,
    unreadable: Mutex<BTreeSet<PathBuf>>,
}

/// Whether two entry names are the same name on a case-insensitive volume.
fn same_folded(a: &OsStr, b: &OsStr) -> bool {
    match (a.to_str(), b.to_str()) {
        (Some(a), Some(b)) => a.to_lowercase() == b.to_lowercase(),
        _ => a == b,
    }
}

impl FakeFs {
    /// An empty, case-sensitive filesystem holding only `/`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty filesystem that, like the macOS APFS default, matches names
    /// case-insensitively and keeps the case they were created with.
    #[must_use]
    pub fn case_insensitive() -> Self {
        Self {
            case_insensitive: true,
            ..Self::default()
        }
    }

    /// The stored path and node for `path`, whose parent is already in its
    /// stored spelling.
    fn lookup(&self, nodes: &BTreeMap<PathBuf, Node>, path: &Path) -> Option<(PathBuf, Node)> {
        if let Some(n) = nodes.get(path) {
            return Some((path.to_path_buf(), n.clone()));
        }
        let (parent, name) = (path.parent()?, path.file_name()?);
        if !self.case_insensitive {
            return None;
        }
        nodes
            .iter()
            .find(|(k, _)| {
                k.parent() == Some(parent) && k.file_name().is_some_and(|n| same_folded(n, name))
            })
            .map(|(k, n)| (k.clone(), n.clone()))
    }

    fn insert(&self, path: &Path, node: Node) {
        let mut nodes = self.nodes.lock().expect("fake fs lock");
        let mut cur = PathBuf::from("/");
        if let Some(parent) = path.parent() {
            for c in parent.components().skip(1) {
                cur.push(c);
                nodes.entry(cur.clone()).or_insert(Node::Dir);
            }
        }
        nodes.insert(path.to_path_buf(), node);
    }

    /// Add a directory (and its missing parents).
    pub fn dir(&self, path: impl AsRef<Path>) -> &Self {
        self.insert(path.as_ref(), Node::Dir);
        self
    }

    /// Add a file (and its missing parent directories).
    pub fn file(&self, path: impl AsRef<Path>) -> &Self {
        self.insert(path.as_ref(), Node::File);
        self
    }

    /// Add a symlink at `link` pointing to the absolute `target`.
    pub fn symlink(&self, link: impl AsRef<Path>, target: impl AsRef<Path>) -> &Self {
        self.insert(link.as_ref(), Node::Symlink(target.as_ref().to_path_buf()));
        self
    }

    /// Make listing the directory at `path` fail with `PermissionDenied`,
    /// like a `--x` directory, while its entries stay reachable.
    pub fn unreadable(&self, path: impl AsRef<Path>) -> &Self {
        self.unreadable
            .lock()
            .expect("fake fs lock")
            .insert(path.as_ref().to_path_buf());
        self
    }

    /// Remove an entry.
    pub fn remove(&self, path: impl AsRef<Path>) -> &Self {
        self.nodes
            .lock()
            .expect("fake fs lock")
            .remove(path.as_ref());
        self
    }

    fn resolve(&self, path: &Path, depth: u8) -> io::Result<PathBuf> {
        if depth > 40 {
            return Err(io::Error::other("too many levels of symbolic links"));
        }
        let nodes = self.nodes.lock().expect("fake fs lock").clone();
        let mut cur = PathBuf::from("/");
        for c in path.components() {
            match c {
                Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
                Component::ParentDir => {
                    cur.pop();
                }
                Component::Normal(name) => {
                    cur.push(name);
                    match self.lookup(&nodes, &cur) {
                        None => return Err(not_found(path)),
                        Some((_, Node::Symlink(target))) => {
                            cur = self.resolve(&target, depth + 1)?;
                        }
                        Some((stored, Node::File | Node::Dir)) => cur = stored,
                    }
                }
            }
        }
        Ok(cur)
    }
}

impl FsPort for FakeFs {
    fn realpath(&self, path: &Path) -> io::Result<PathBuf> {
        if !path.is_absolute() {
            return Err(io::Error::other("realpath needs an absolute path"));
        }
        self.resolve(path, 0)
    }

    fn lstat(&self, path: &Path) -> io::Result<Option<FileKind>> {
        if path == Path::new("/") {
            return Ok(Some(FileKind::Dir));
        }
        let parent = match path.parent() {
            Some(p) => match self.resolve(p, 0) {
                Ok(p) => p,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e),
            },
            None => PathBuf::from("/"),
        };
        let Some(name) = path.file_name() else {
            return Ok(Some(FileKind::Dir));
        };
        let nodes = self.nodes.lock().expect("fake fs lock");
        Ok(self
            .lookup(&nodes, &parent.join(name))
            .map(|(_, n)| match n {
                Node::File => FileKind::File,
                Node::Dir => FileKind::Dir,
                Node::Symlink(_) => FileKind::Symlink,
            }))
    }

    fn dir_entries(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        let dir = self.realpath(dir)?;
        if self.unreadable.lock().expect("fake fs lock").contains(&dir) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{}: permission denied", dir.display()),
            ));
        }
        let nodes = self.nodes.lock().expect("fake fs lock");
        if dir != Path::new("/") && !matches!(nodes.get(&dir), Some(Node::Dir)) {
            return Err(io::Error::other(format!(
                "{}: not a directory",
                dir.display()
            )));
        }
        Ok(nodes
            .keys()
            .filter(|k| k.parent() == Some(dir.as_path()))
            .filter_map(|k| k.file_name().map(OsStr::to_os_string))
            .collect())
    }
}

/// One repository known to [`FakeGit`].
#[derive(Debug, Clone, Default)]
pub struct FakeRepo {
    /// Absolute common git dir, for example `/r/x/.git`.
    pub common_dir: PathBuf,
    /// Work tree roots; the first is the primary checkout.
    pub worktrees: Vec<PathBuf>,
    /// Remote name to URL.
    pub remotes: BTreeMap<String, String>,
    /// Full refs that exist.
    pub refs: BTreeSet<String>,
}

/// In-memory git: answers `rev-parse`-style queries from [`FakeRepo`]s.
#[derive(Debug, Default)]
pub struct FakeGit {
    repos: Mutex<Vec<FakeRepo>>,
}

impl FakeGit {
    /// No repositories.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a repository.
    pub fn repo(&self, repo: FakeRepo) -> &Self {
        self.repos.lock().expect("fake git lock").push(repo);
        self
    }

    fn find(&self, path: &Path) -> Option<FakeRepo> {
        self.repos
            .lock()
            .expect("fake git lock")
            .iter()
            .find(|r| {
                path.starts_with(&r.common_dir) || r.worktrees.iter().any(|w| path.starts_with(w))
            })
            .cloned()
    }
}

fn not_a_repo(path: &Path) -> io::Error {
    io::Error::other(format!("fatal: not a git repository: {}", path.display()))
}

impl GitPort for FakeGit {
    fn common_dir(&self, path: &Path) -> io::Result<PathBuf> {
        self.find(path)
            .map(|r| r.common_dir)
            .ok_or_else(|| not_a_repo(path))
    }

    fn toplevel(&self, path: &Path) -> io::Result<PathBuf> {
        let repo = self.find(path).ok_or_else(|| not_a_repo(path))?;
        repo.worktrees
            .iter()
            .filter(|w| path.starts_with(w))
            .max_by_key(|w| w.components().count())
            .cloned()
            .ok_or_else(|| io::Error::other("fatal: this operation must be run in a work tree"))
    }

    fn remote_url(&self, repo: &Path, remote: &str) -> io::Result<String> {
        let r = self.find(repo).ok_or_else(|| not_a_repo(repo))?;
        r.remotes
            .get(remote)
            .cloned()
            .ok_or_else(|| io::Error::other(format!("error: No such remote '{remote}'")))
    }

    fn ref_exists(&self, repo: &Path, full_ref: &str) -> io::Result<bool> {
        let r = self.find(repo).ok_or_else(|| not_a_repo(repo))?;
        Ok(r.refs.contains(full_ref))
    }
}

/// A clock that returns a fixed instant, advanced by one millisecond per
/// call so that consecutive timestamps stay ordered.
#[derive(Debug)]
pub struct FixedClock {
    next: Mutex<jiff::Timestamp>,
}

impl FixedClock {
    /// Start at `start`.
    #[must_use]
    pub fn new(start: jiff::Timestamp) -> Self {
        Self {
            next: Mutex::new(start),
        }
    }

    /// Start at 2026-11-12T09:00:00Z.
    #[must_use]
    pub fn default_start() -> Self {
        Self::new(jiff::Timestamp::from_second(1_794_474_000).expect("valid fixed timestamp"))
    }
}

impl Clock for FixedClock {
    fn now(&self) -> jiff::Timestamp {
        let mut next = self.next.lock().expect("clock lock");
        let now = *next;
        *next = now
            .checked_add(jiff::SignedDuration::from_millis(1))
            .expect("fixed clock in range");
        now
    }
}

/// A scripted [`LivenessPort`](crate::ports::LivenessPort): processes,
/// file modification times, and native session lists set by the test.
#[derive(Debug, Default)]
pub struct FakeLiveness {
    processes: Mutex<BTreeMap<i64, String>>,
    mtimes: Mutex<BTreeMap<PathBuf, jiff::Timestamp>>,
    native: Mutex<BTreeMap<&'static str, BTreeSet<String>>>,
    failing: Mutex<bool>,
}

impl FakeLiveness {
    /// Nothing running, no files, no native lists.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Process `pid` is running and started at `started`.
    pub fn process(&self, pid: i64, started: &str) -> &Self {
        self.processes
            .lock()
            .expect("fake liveness lock")
            .insert(pid, started.to_owned());
        self
    }

    /// Process `pid` has exited.
    pub fn kill(&self, pid: i64) -> &Self {
        self.processes
            .lock()
            .expect("fake liveness lock")
            .remove(&pid);
        self
    }

    /// `path` exists and was last modified at `at`.
    pub fn modified_at(&self, path: impl AsRef<Path>, at: jiff::Timestamp) -> &Self {
        self.mtimes
            .lock()
            .expect("fake liveness lock")
            .insert(path.as_ref().to_path_buf(), at);
        self
    }

    /// `harness` has a native session list holding exactly `ids`.
    pub fn native_list(&self, harness: crate::model::Harness, ids: &[&str]) -> &Self {
        self.native.lock().expect("fake liveness lock").insert(
            harness.as_str(),
            ids.iter().map(|s| (*s).to_owned()).collect(),
        );
        self
    }

    /// Make every check fail.
    pub fn fail(&self) -> &Self {
        *self.failing.lock().expect("fake liveness lock") = true;
        self
    }

    fn check(&self) -> io::Result<()> {
        if *self.failing.lock().expect("fake liveness lock") {
            Err(io::Error::other("liveness check failed"))
        } else {
            Ok(())
        }
    }
}

impl crate::ports::LivenessPort for FakeLiveness {
    fn process_started(&self, pid: i64) -> io::Result<Option<String>> {
        self.check()?;
        Ok(self
            .processes
            .lock()
            .expect("fake liveness lock")
            .get(&pid)
            .cloned())
    }

    fn modified(&self, path: &Path) -> io::Result<Option<jiff::Timestamp>> {
        self.check()?;
        Ok(self
            .mtimes
            .lock()
            .expect("fake liveness lock")
            .get(path)
            .copied())
    }

    fn natively_listed(
        &self,
        harness: crate::model::Harness,
        harness_session_id: &str,
    ) -> io::Result<Option<bool>> {
        self.check()?;
        Ok(self
            .native
            .lock()
            .expect("fake liveness lock")
            .get(harness.as_str())
            .map(|ids| ids.contains(harness_session_id)))
    }
}
