//! Shipped fakes (R01 F013): in-memory stand-ins for the ports, usable by
//! this crate's tests and by downstream crates' tests.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use crate::ports::{Clock, FileId, FileKind, ForgePort, FsPort, GitPort, PrState};

fn not_found(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("{}: not found", path.display()),
    )
}

fn denied(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{}: permission denied", path.display()),
    )
}

#[derive(Debug, Clone)]
enum Kind {
    File,
    Dir,
    Symlink(PathBuf),
}

/// One directory entry. Hard links are entries that share an `ino`.
#[derive(Debug, Clone)]
struct Node {
    kind: Kind,
    ino: u64,
}

/// The fake's only device.
const DEV: u64 = 1;
/// The inode of `/`.
const ROOT_INO: u64 = 1;

#[derive(Debug)]
struct Tree {
    /// Entries keyed by their stored path.
    nodes: BTreeMap<PathBuf, Node>,
    next_ino: u64,
}

impl Default for Tree {
    fn default() -> Self {
        Self {
            nodes: BTreeMap::new(),
            next_ino: ROOT_INO + 1,
        }
    }
}

/// An in-memory filesystem: files, directories, symlinks, and hard links
/// under `/`, every entry with an inode on one device.
#[derive(Debug, Default)]
pub struct FakeFs {
    tree: Mutex<Tree>,
    case_insensitive: bool,
    unreadable: Mutex<BTreeSet<PathBuf>>,
    unsearchable: Mutex<BTreeSet<PathBuf>>,
}

/// The form a case-insensitive fake volume compares names in: lowercase,
/// `ß` as `ss`, and the decomposed accents `e`/`E` + U+0301 composed. This
/// is a small stand-in for APFS's case folding and normalization, enough
/// for tests; it is not the real table.
fn folded(name: &OsStr) -> Option<String> {
    let s = name.to_str()?;
    let composed = s.replace("e\u{301}", "é").replace("E\u{301}", "É");
    Some(composed.to_lowercase().replace('ß', "ss"))
}

impl FakeFs {
    /// An empty, case-sensitive filesystem holding only `/`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty filesystem that, like the macOS APFS default, matches names
    /// ignoring case and normalization (see [`folded`] for the fake's rule)
    /// and keeps the spelling they were created with. Two spellings of one
    /// name cannot coexist in a directory.
    #[must_use]
    pub fn case_insensitive() -> Self {
        Self {
            case_insensitive: true,
            ..Self::default()
        }
    }

    /// The stored path of the entry `name` in the stored directory
    /// `parent`, and its node.
    fn lookup(&self, tree: &Tree, parent: &Path, name: &OsStr) -> Option<(PathBuf, Node)> {
        let exact = parent.join(name);
        if let Some(n) = tree.nodes.get(&exact) {
            return Some((exact, n.clone()));
        }
        if !self.case_insensitive {
            return None;
        }
        let want = folded(name)?;
        tree.nodes
            .iter()
            .find(|(k, _)| {
                k.parent() == Some(parent)
                    && k.file_name().and_then(folded).is_some_and(|f| f == want)
            })
            .map(|(k, n)| (k.clone(), n.clone()))
    }

    /// The stored spelling of `path`'s parent, found lexically (no symlink
    /// is followed), creating missing directories when `create` is set.
    fn stored_parent(&self, tree: &mut Tree, path: &Path, create: bool) -> Option<PathBuf> {
        let mut cur = PathBuf::from("/");
        for c in path.parent()?.components().skip(1) {
            let name = c.as_os_str();
            cur = match self.lookup(tree, &cur, name) {
                Some((stored, _)) => stored,
                None if create => {
                    let p = cur.join(name);
                    let ino = tree.next_ino;
                    tree.next_ino += 1;
                    tree.nodes.insert(
                        p.clone(),
                        Node {
                            kind: Kind::Dir,
                            ino,
                        },
                    );
                    p
                }
                None => return None,
            };
        }
        Some(cur)
    }

    fn insert(&self, path: &Path, kind: Kind, ino: Option<u64>) {
        let mut tree = self.tree.lock().expect("fake fs lock");
        let parent = self
            .stored_parent(&mut tree, path, true)
            .expect("absolute path");
        let name = path.file_name().expect("a named entry");
        let key = self
            .lookup(&tree, &parent, name)
            .map_or_else(|| parent.join(name), |(k, _)| k);
        let ino = ino.unwrap_or_else(|| {
            tree.next_ino += 1;
            tree.next_ino - 1
        });
        tree.nodes.insert(key, Node { kind, ino });
    }

    /// Add a directory (and its missing parents).
    pub fn dir(&self, path: impl AsRef<Path>) -> &Self {
        self.insert(path.as_ref(), Kind::Dir, None);
        self
    }

    /// Add a file (and its missing parent directories).
    pub fn file(&self, path: impl AsRef<Path>) -> &Self {
        self.insert(path.as_ref(), Kind::File, None);
        self
    }

    /// Add a symlink at `link` pointing to the absolute `target`.
    pub fn symlink(&self, link: impl AsRef<Path>, target: impl AsRef<Path>) -> &Self {
        self.insert(
            link.as_ref(),
            Kind::Symlink(target.as_ref().to_path_buf()),
            None,
        );
        self
    }

    /// Add a hard link at `link` to the existing entry `existing`.
    ///
    /// # Panics
    /// `existing` is not an entry.
    pub fn hard_link(&self, link: impl AsRef<Path>, existing: impl AsRef<Path>) -> &Self {
        let node = {
            let mut tree = self.tree.lock().expect("fake fs lock");
            let existing = existing.as_ref();
            let parent = self.stored_parent(&mut tree, existing, false);
            parent
                .and_then(|p| self.lookup(&tree, &p, existing.file_name()?))
                .map(|(_, n)| n)
                .expect("hard_link: no such entry")
        };
        self.insert(link.as_ref(), node.kind, Some(node.ino));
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

    /// Make the directory at `path` like a `chmod 000` one: it can be named,
    /// but looking anything up in it or listing it fails with
    /// `PermissionDenied`.
    pub fn unsearchable(&self, path: impl AsRef<Path>) -> &Self {
        self.unsearchable
            .lock()
            .expect("fake fs lock")
            .insert(path.as_ref().to_path_buf());
        self
    }

    fn is_unsearchable(&self, dir: &Path) -> bool {
        self.unsearchable
            .lock()
            .expect("fake fs lock")
            .contains(dir)
    }

    /// Remove the entry at `path`, found through any spelling the fake
    /// accepts (no symlink is followed). Nothing beneath it is removed.
    pub fn remove(&self, path: impl AsRef<Path>) -> &Self {
        let path = path.as_ref();
        let mut tree = self.tree.lock().expect("fake fs lock");
        let found = self
            .stored_parent(&mut tree, path, false)
            .and_then(|p| self.lookup(&tree, &p, path.file_name()?));
        if let Some((key, _)) = found {
            tree.nodes.remove(&key);
        }
        self
    }

    fn resolve(&self, path: &Path, depth: u8) -> io::Result<PathBuf> {
        if depth > 40 {
            return Err(io::Error::other("too many levels of symbolic links"));
        }
        let mut cur = PathBuf::from("/");
        for c in path.components() {
            match c {
                Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
                Component::ParentDir => {
                    cur.pop();
                }
                Component::Normal(name) => {
                    if self.is_unsearchable(&cur) {
                        return Err(denied(path));
                    }
                    let found = {
                        let tree = self.tree.lock().expect("fake fs lock");
                        self.lookup(&tree, &cur, name)
                    };
                    match found {
                        None => return Err(not_found(path)),
                        Some((
                            _,
                            Node {
                                kind: Kind::Symlink(target),
                                ..
                            },
                        )) => {
                            cur = self.resolve(&target, depth + 1)?;
                        }
                        Some((stored, _)) => cur = stored,
                    }
                }
            }
        }
        Ok(cur)
    }

    /// The node at `path` without following a final symlink.
    fn node(&self, path: &Path) -> io::Result<Option<Node>> {
        if path == Path::new("/") {
            return Ok(Some(Node {
                kind: Kind::Dir,
                ino: ROOT_INO,
            }));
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
            return self.node(&parent);
        };
        if self.is_unsearchable(&parent) {
            return Err(denied(path));
        }
        let tree = self.tree.lock().expect("fake fs lock");
        Ok(self.lookup(&tree, &parent, name).map(|(_, n)| n))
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
        Ok(self.node(path)?.map(|n| match n.kind {
            Kind::File => FileKind::File,
            Kind::Dir => FileKind::Dir,
            Kind::Symlink(_) => FileKind::Symlink,
        }))
    }

    fn file_id(&self, path: &Path) -> io::Result<Option<FileId>> {
        Ok(self.node(path)?.map(|n| FileId {
            dev: DEV,
            ino: n.ino,
        }))
    }

    fn dir_entries(&self, dir: &Path) -> io::Result<Vec<(OsString, u64)>> {
        let dir = self.realpath(dir)?;
        if self.unreadable.lock().expect("fake fs lock").contains(&dir)
            || self.is_unsearchable(&dir)
        {
            return Err(denied(&dir));
        }
        let tree = self.tree.lock().expect("fake fs lock");
        if dir != Path::new("/")
            && !matches!(
                tree.nodes.get(&dir),
                Some(Node {
                    kind: Kind::Dir,
                    ..
                })
            )
        {
            return Err(io::Error::other(format!(
                "{}: not a directory",
                dir.display()
            )));
        }
        Ok(tree
            .nodes
            .iter()
            .filter(|(k, _)| k.parent() == Some(dir.as_path()))
            .filter_map(|(k, n)| Some((k.file_name()?.to_os_string(), n.ino)))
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
    equivalent: Mutex<BTreeSet<(String, String)>>,
    merges: Mutex<BTreeSet<(String, String)>>,
    gone: Mutex<BTreeSet<String>>,
    first_parent: Mutex<BTreeMap<(String, String), Vec<String>>>,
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

    /// Record that every commit of `base..head` has a patch-equivalent in
    /// `base` (a rebased copy was merged). Names are refs or commit SHAs.
    pub fn patch_equivalent(&self, head: &str, base: &str) -> &Self {
        self.equivalent
            .lock()
            .expect("fake git lock")
            .insert((self.resolve(head), self.resolve(base)));
        self
    }

    /// Make commit `sha` disappear, as after `git gc --prune=now`.
    pub fn forget(&self, sha: &str) -> &Self {
        self.gone
            .lock()
            .expect("fake git lock")
            .insert(sha.to_owned());
        self
    }

    /// Record that `base..head` holds a merge commit, which patch
    /// equivalence cannot vouch for (review N1).
    pub fn merge_commits_in(&self, head: &str, base: &str) -> &Self {
        self.merges
            .lock()
            .expect("fake git lock")
            .insert((self.resolve(head), self.resolve(base)));
        self
    }

    /// Set what `rev-list --first-parent <exclude>..<include>` lists. Names
    /// are refs or commit SHAs; unset pairs list nothing.
    pub fn first_parent(&self, exclude: &str, include: &str, commits: &[&str]) -> &Self {
        self.first_parent.lock().expect("fake git lock").insert(
            (self.resolve(exclude), self.resolve(include)),
            commits.iter().map(|c| (*c).to_owned()).collect(),
        );
        self
    }

    /// A ref's tip (`sha-<ref>` unless set with [`FakeGit::tip`]); any
    /// other name is taken as a commit SHA.
    fn resolve(&self, name: &str) -> String {
        if !name.starts_with("refs/") {
            return name.to_owned();
        }
        self.tips
            .lock()
            .expect("fake git lock")
            .get(name)
            .cloned()
            .unwrap_or_else(|| format!("sha-{name}"))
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

    /// The primary checkout's git dir is the common dir; a linked
    /// worktree's is `<common>/worktrees/<its directory name>`.
    fn git_dir(&self, path: &Path) -> io::Result<PathBuf> {
        let repo = self.find(path).ok_or_else(|| not_a_repo(path))?;
        let top = self.toplevel(path)?;
        if repo.worktrees.first() == Some(&top) {
            return Ok(repo.common_dir);
        }
        let name = top.file_name().unwrap_or_default();
        Ok(repo.common_dir.join("worktrees").join(name))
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
            .find(|x| x.starts_with("refs/") && !r.refs.contains(*x))
        {
            return Err(io::Error::other(format!(
                "fatal: Not a valid object name {missing}"
            )));
        }
        let (a, d) = (self.resolve(ancestor), self.resolve(descendant));
        let ancestry = self.ancestry.lock().expect("fake git lock");
        Ok(ancestor == descendant
            || a == d
            || ancestry.contains(&(ancestor.to_owned(), descendant.to_owned()))
            || ancestry.contains(&(a, d)))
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

    fn linked_worktrees(&self, repo: &Path) -> io::Result<Vec<PathBuf>> {
        let r = self.find(repo).ok_or_else(|| not_a_repo(repo))?;
        Ok(r.worktrees.into_iter().skip(1).collect())
    }

    fn local_branches(&self, repo: &Path) -> io::Result<Vec<String>> {
        let r = self.find(repo).ok_or_else(|| not_a_repo(repo))?;
        Ok(r.refs
            .into_iter()
            .filter(|x| x.starts_with("refs/heads/"))
            .collect())
    }

    fn commit_exists(&self, repo: &Path, sha: &str) -> io::Result<bool> {
        self.find(repo).ok_or_else(|| not_a_repo(repo))?;
        if *self.failing.lock().expect("fake git lock") {
            return Err(io::Error::other("fatal: git failed"));
        }
        Ok(!self.gone.lock().expect("fake git lock").contains(sha))
    }

    fn patches_in_base(&self, repo: &Path, base: &str, head: &str) -> io::Result<bool> {
        if self.is_ancestor(repo, head, base)? {
            return Ok(false);
        }
        let key = (self.resolve(head), self.resolve(base));
        Ok(!self.merges.lock().expect("fake git lock").contains(&key)
            && self
                .equivalent
                .lock()
                .expect("fake git lock")
                .contains(&key))
    }

    fn first_parent_commits(
        &self,
        repo: &Path,
        exclude: &str,
        include: &str,
    ) -> io::Result<Vec<String>> {
        self.find(repo).ok_or_else(|| not_a_repo(repo))?;
        if *self.failing.lock().expect("fake git lock") {
            return Err(io::Error::other("fatal: git failed"));
        }
        Ok(self
            .first_parent
            .lock()
            .expect("fake git lock")
            .get(&(self.resolve(exclude), self.resolve(include)))
            .cloned()
            .unwrap_or_default())
    }
}

/// An in-memory forge: PR states by canonical URL, with every call logged.
#[derive(Debug, Default)]
pub struct FakeForge {
    states: Mutex<BTreeMap<String, PrState>>,
    failing: Mutex<bool>,
    calls: Mutex<Vec<String>>,
    cancel_after: Mutex<Option<usize>>,
    expire_after: Mutex<Option<usize>>,
}

impl FakeForge {
    /// Report a pending signal (`cancelled`) once `n` calls were made,
    /// like SIGINT arriving during a slow `gh` call.
    pub fn cancel_after(&self, n: usize) -> &Self {
        *self.cancel_after.lock().expect("fake forge lock") = Some(n);
        self
    }

    /// Report the refresh deadline passed (`expired`) from the start of
    /// call `n + 1` on: `n` checks finish, the next one is cut.
    pub fn expire_after(&self, n: usize) -> &Self {
        *self.expire_after.lock().expect("fake forge lock") = Some(n);
        self
    }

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

    fn cancelled(&self) -> bool {
        let after = *self.cancel_after.lock().expect("fake forge lock");
        after.is_some_and(|n| self.calls.lock().expect("fake forge lock").len() >= n)
    }

    fn expired(&self) -> bool {
        let after = *self.expire_after.lock().expect("fake forge lock");
        after.is_some_and(|n| self.calls.lock().expect("fake forge lock").len() > n)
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

/// In-memory [`crate::ports::DumpFiles`]: files by path, plus every backup
/// saved, in order. `fail_backups` makes `save_backup` fail.
#[derive(Debug, Default)]
pub struct FakeDumpFiles {
    /// Files by path (`-` is standard input).
    pub files: Mutex<BTreeMap<PathBuf, Vec<u8>>>,
    /// Backups saved by `save_backup`, in order.
    pub backups: Mutex<Vec<Vec<u8>>>,
    /// Whether `save_backup` fails.
    pub fail_backups: std::sync::atomic::AtomicBool,
}

impl crate::ports::DumpFiles for FakeDumpFiles {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.files
            .lock()
            .expect("fake files lock")
            .get(path)
            .cloned()
            .ok_or_else(|| not_found(path))
    }

    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.files
            .lock()
            .expect("fake files lock")
            .insert(path.to_path_buf(), bytes.to_vec());
        Ok(())
    }

    fn save_backup(&self, bytes: &[u8]) -> io::Result<PathBuf> {
        if self.fail_backups.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(io::Error::other("disk full"));
        }
        let mut backups = self.backups.lock().expect("fake backups lock");
        backups.push(bytes.to_vec());
        Ok(PathBuf::from(format!(
            "/backups/export-{}.json",
            backups.len()
        )))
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

/// A scripted [`ProcessPort`](crate::ports::ProcessPort): the hook's parent
/// and a process table, set by the test.
#[derive(Debug, Default)]
pub struct FakeProcesses {
    parent: Mutex<Option<i64>>,
    table: Mutex<BTreeMap<i64, crate::ports::ProcessInfo>>,
    failing: Mutex<bool>,
}

impl FakeProcesses {
    /// No parent, no processes.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The hook process's parent is `pid`.
    pub fn parent(&self, pid: i64) -> &Self {
        *self.parent.lock().expect("fake processes lock") = Some(pid);
        self
    }

    /// Process `pid` runs `command` under parent `ppid`.
    pub fn process(&self, pid: i64, ppid: i64, command: &str) -> &Self {
        self.table.lock().expect("fake processes lock").insert(
            pid,
            crate::ports::ProcessInfo {
                ppid,
                command: command.to_owned(),
            },
        );
        self
    }

    /// Make every lookup fail.
    pub fn fail(&self) -> &Self {
        *self.failing.lock().expect("fake processes lock") = true;
        self
    }
}

impl crate::ports::ProcessPort for FakeProcesses {
    fn parent(&self) -> Option<i64> {
        *self.parent.lock().expect("fake processes lock")
    }

    fn info(&self, pid: i64) -> io::Result<Option<crate::ports::ProcessInfo>> {
        if *self.failing.lock().expect("fake processes lock") {
            return Err(io::Error::other("ps failed"));
        }
        Ok(self
            .table
            .lock()
            .expect("fake processes lock")
            .get(&pid)
            .cloned())
    }
}

/// A scripted [`HarnessRecordsPort`](crate::ports::HarnessRecordsPort):
/// fork parents by (harness, session ID), set by the test.
#[derive(Debug, Default)]
pub struct FakeHarnessRecords {
    forks: Mutex<BTreeMap<(&'static str, String), String>>,
    failing: Mutex<bool>,
    reads: Mutex<usize>,
}

impl FakeHarnessRecords {
    /// No records.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `harness`'s records say `child` was forked from `parent`.
    pub fn fork(&self, harness: crate::model::Harness, child: &str, parent: &str) -> &Self {
        self.forks
            .lock()
            .expect("fake records lock")
            .insert((harness.as_str(), child.to_owned()), parent.to_owned());
        self
    }

    /// Make every read fail.
    pub fn fail(&self) -> &Self {
        *self.failing.lock().expect("fake records lock") = true;
        self
    }

    /// How many reads were made.
    #[must_use]
    pub fn reads(&self) -> usize {
        *self.reads.lock().expect("fake records lock")
    }
}

impl crate::ports::HarnessRecordsPort for FakeHarnessRecords {
    fn forked_from(
        &self,
        harness: crate::model::Harness,
        harness_session_id: &str,
    ) -> io::Result<Option<String>> {
        *self.reads.lock().expect("fake records lock") += 1;
        if *self.failing.lock().expect("fake records lock") {
            return Err(io::Error::other("records unreadable"));
        }
        Ok(self
            .forks
            .lock()
            .expect("fake records lock")
            .get(&(harness.as_str(), harness_session_id.to_owned()))
            .cloned())
    }
}

/// A recording [`RefreshPort`](crate::ports::RefreshPort): every session a
/// refresh was asked for, in order. Nothing runs.
#[derive(Debug, Default)]
pub struct FakeRefresh {
    started: Mutex<Vec<crate::model::SessionId>>,
}

impl FakeRefresh {
    /// Nothing started yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The sessions a refresh was started for.
    #[must_use]
    pub fn started(&self) -> Vec<crate::model::SessionId> {
        self.started.lock().expect("fake refresh lock").clone()
    }
}

impl crate::ports::RefreshPort for FakeRefresh {
    fn start(&self, session: crate::model::SessionId) -> Result<bool, crate::BrotError> {
        self.started
            .lock()
            .expect("fake refresh lock")
            .push(session);
        Ok(true)
    }
}

/// A [`crate::ports::HarnessConfigPort`] answering from a table: a harness
/// not set reads as not declared, with nothing read.
#[derive(Debug, Default)]
pub struct FakeHarnessConfig {
    configs: Mutex<BTreeMap<&'static str, crate::harness_config::HookConfig>>,
}

impl FakeHarnessConfig {
    /// Nothing declared anywhere.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// `harness`'s configuration reads as `config`.
    pub fn set(
        &self,
        harness: crate::model::Harness,
        config: crate::harness_config::HookConfig,
    ) -> &Self {
        self.configs
            .lock()
            .expect("fake harness config lock")
            .insert(harness.as_str(), config);
        self
    }
}

impl crate::ports::HarnessConfigPort for FakeHarnessConfig {
    fn hook_config(&self, harness: crate::model::Harness) -> crate::harness_config::HookConfig {
        self.configs
            .lock()
            .expect("fake harness config lock")
            .get(harness.as_str())
            .cloned()
            .unwrap_or_else(|| {
                crate::harness_config::HookConfig::not_declared("no configuration", Vec::new())
            })
    }
}

/// A recording [`CommandPort`](crate::ports::CommandPort): each program
/// (`argv[0]`) answers with the exit it was given, and every call is
/// logged. An unscripted program does not start, so a test sees `unknown`
/// rather than a made-up answer.
#[derive(Debug, Default)]
pub struct FakeCommand {
    exits: Mutex<BTreeMap<String, crate::ports::CommandExit>>,
    calls: Mutex<Vec<(Vec<String>, std::time::Duration)>>,
}

impl FakeCommand {
    /// No programs scripted.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Make `program` end with `exit`.
    pub fn answer(&self, program: &str, exit: crate::ports::CommandExit) -> &Self {
        self.exits
            .lock()
            .expect("fake command lock")
            .insert(program.to_owned(), exit);
        self
    }

    /// Every argument vector run, in order.
    #[must_use]
    pub fn calls(&self) -> Vec<Vec<String>> {
        self.calls
            .lock()
            .expect("fake command lock")
            .iter()
            .map(|(argv, _)| argv.clone())
            .collect()
    }

    /// The timeout each call was given, in order.
    #[must_use]
    pub fn timeouts(&self) -> Vec<std::time::Duration> {
        self.calls
            .lock()
            .expect("fake command lock")
            .iter()
            .map(|(_, t)| *t)
            .collect()
    }
}

impl crate::ports::CommandPort for FakeCommand {
    fn run(&self, argv: &[String], timeout: std::time::Duration) -> crate::ports::CommandRun {
        self.calls
            .lock()
            .expect("fake command lock")
            .push((argv.to_vec(), timeout));
        let exit = argv
            .first()
            .and_then(|p| {
                self.exits
                    .lock()
                    .expect("fake command lock")
                    .get(p)
                    .cloned()
            })
            .unwrap_or_else(|| crate::ports::CommandExit::NotStarted("not scripted".to_owned()));
        crate::ports::CommandRun {
            exit,
            duration: std::time::Duration::from_millis(5),
            stdout: format!("ran {}", argv.join(" ")),
            stderr: String::new(),
            truncated: false,
            cwd: Some("/fake/cwd".to_owned()),
            program: argv.first().cloned(),
        }
    }
}
