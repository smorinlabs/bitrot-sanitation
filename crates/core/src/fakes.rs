//! Shipped fakes (R01 F013): in-memory stand-ins for the ports, usable by
//! this crate's tests and by downstream crates' tests.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use crate::ports::{Clock, FileKind, ForgePort, FsPort, GitPort, PrState};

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
    ancestry: Mutex<BTreeSet<(String, String)>>,
    symbolic: Mutex<BTreeMap<String, String>>,
    failing: Mutex<bool>,
    tips: Mutex<BTreeMap<String, String>>,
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

    /// Record that full ref `ancestor` is merged into full ref `descendant`
    /// in every repository (both must still exist in the repository).
    pub fn merged(&self, ancestor: &str, descendant: &str) -> &Self {
        self.ancestry
            .lock()
            .expect("fake git lock")
            .insert((ancestor.to_owned(), descendant.to_owned()));
        self
    }

    /// Make symbolic ref `name` point to the full ref `target`.
    pub fn symbolic(&self, name: &str, target: &str) -> &Self {
        self.symbolic
            .lock()
            .expect("fake git lock")
            .insert(name.to_owned(), target.to_owned());
        self
    }

    /// Point the full ref `full_ref` at commit `sha` in every repository
    /// (it must still exist in the repository). A ref without a tip set
    /// here reads as `sha-<full_ref>`.
    pub fn tip(&self, full_ref: &str, sha: &str) -> &Self {
        self.tips
            .lock()
            .expect("fake git lock")
            .insert(full_ref.to_owned(), sha.to_owned());
        self
    }

    /// Make every later merge and `rev-parse` query fail, like a broken `git`.
    pub fn fail_merge_queries(&self) -> &Self {
        *self.failing.lock().expect("fake git lock") = true;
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

    fn is_ancestor(&self, repo: &Path, ancestor: &str, descendant: &str) -> io::Result<bool> {
        let r = self.find(repo).ok_or_else(|| not_a_repo(repo))?;
        if *self.failing.lock().expect("fake git lock") {
            return Err(io::Error::other("fatal: git failed"));
        }
        if let Some(missing) = [ancestor, descendant]
            .into_iter()
            .find(|x| !r.refs.contains(*x))
        {
            return Err(io::Error::other(format!(
                "fatal: Not a valid object name {missing}"
            )));
        }
        Ok(ancestor == descendant
            || self
                .ancestry
                .lock()
                .expect("fake git lock")
                .contains(&(ancestor.to_owned(), descendant.to_owned())))
    }

    fn rev_parse(&self, repo: &Path, full_ref: &str) -> io::Result<Option<String>> {
        let r = self.find(repo).ok_or_else(|| not_a_repo(repo))?;
        if *self.failing.lock().expect("fake git lock") {
            return Err(io::Error::other("fatal: git failed"));
        }
        Ok(r.refs.contains(full_ref).then(|| {
            self.tips
                .lock()
                .expect("fake git lock")
                .get(full_ref)
                .cloned()
                .unwrap_or_else(|| format!("sha-{full_ref}"))
        }))
    }

    fn symbolic_ref(&self, repo: &Path, name: &str) -> io::Result<Option<String>> {
        self.find(repo).ok_or_else(|| not_a_repo(repo))?;
        Ok(self
            .symbolic
            .lock()
            .expect("fake git lock")
            .get(name)
            .cloned())
    }
}

/// An in-memory forge: PR states by canonical URL, with every call logged.
#[derive(Debug, Default)]
pub struct FakeForge {
    states: Mutex<BTreeMap<String, PrState>>,
    failing: Mutex<bool>,
    calls: Mutex<Vec<String>>,
}

impl FakeForge {
    /// No PRs.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the state of the PR at `url`.
    pub fn pr(&self, url: &str, state: PrState) -> &Self {
        self.states
            .lock()
            .expect("fake forge lock")
            .insert(url.to_owned(), state);
        self
    }

    /// Make every later call fail, like `gh` without a login.
    pub fn fail(&self) -> &Self {
        *self.failing.lock().expect("fake forge lock") = true;
        self
    }

    /// The URLs asked about, in order.
    #[must_use]
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("fake forge lock").clone()
    }
}

impl ForgePort for FakeForge {
    fn pr_state(&self, url: &str) -> io::Result<PrState> {
        self.calls
            .lock()
            .expect("fake forge lock")
            .push(url.to_owned());
        if *self.failing.lock().expect("fake forge lock") {
            return Err(io::Error::other("gh: not logged in"));
        }
        self.states
            .lock()
            .expect("fake forge lock")
            .get(url)
            .copied()
            .ok_or_else(|| io::Error::other(format!("no pull request found for {url}")))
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
