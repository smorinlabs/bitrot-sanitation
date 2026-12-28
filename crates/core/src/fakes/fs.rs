//! `FakeFs`: an in-memory filesystem for every filesystem port (P02 reads,
//! and the P05 handle-relative reads and mutations), with volumes, bind
//! mounts, modes, owners, flags, fault injection, race hooks and a call
//! log. Lane B owns it after the foundation.
//!
//! The tree is a graph of inodes: a directory maps names to inode numbers,
//! hard links are two names for one inode, and an open handle names an
//! inode, so renaming a directory does not change what a handle opened on
//! it names. [`crate::fs_contract::assert_fs_contract`] runs the same cases
//! against this fake and against the real adapter.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use crate::ports::{
    DirId, EntryStat, FileId, FileKind, FsAtPort, FsMutPort, FsPort, MountPort, UF_APPEND,
    UF_IMMUTABLE,
};

fn err(kind: io::ErrorKind, path: &Path, what: &str) -> io::Error {
    io::Error::new(kind, format!("{}: {what}", path.display()))
}

fn not_found(path: &Path) -> io::Error {
    err(io::ErrorKind::NotFound, path, "not found")
}

fn denied(path: &Path) -> io::Error {
    err(io::ErrorKind::PermissionDenied, path, "permission denied")
}

/// A filesystem call, as [`FakeFs::calls`] records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FsOp {
    /// [`FsPort::realpath`].
    Realpath,
    /// [`FsPort::lstat`].
    Lstat,
    /// [`FsPort::file_id`].
    FileId,
    /// [`FsPort::dir_entries`].
    DirEntries,
    /// [`FsAtPort::open_dir`].
    OpenDir,
    /// [`FsAtPort::open_dir_at`].
    OpenDirAt,
    /// [`FsAtPort::stat_dir`].
    StatDir,
    /// [`FsAtPort::stat_at`].
    StatAt,
    /// [`FsAtPort::list`].
    List,
    /// [`FsAtPort::read_link_at`].
    ReadLinkAt,
    /// [`FsAtPort::read_file_at`].
    ReadFileAt,
    /// [`FsAtPort::file_digest`].
    FileDigest,
    /// [`FsMutPort::mkdir_at`].
    MkdirAt,
    /// [`FsMutPort::create_file_at`].
    CreateFileAt,
    /// [`FsMutPort::symlink_at`].
    SymlinkAt,
    /// [`FsMutPort::rename_excl`] (recorded with its source path).
    RenameExcl,
    /// [`FsMutPort::unlink_at`].
    UnlinkAt,
    /// [`FsMutPort::rmdir_at`].
    RmdirAt,
    /// [`FsMutPort::add_owner_write_search`].
    AddOwnerWriteSearch,
    /// [`FsMutPort::clear_user_flags_at`].
    ClearUserFlagsAt,
    /// [`FsMutPort::sync_dir`].
    SyncDir,
}

impl FsOp {
    /// Whether the call changes the tree (a flush counts: it is only ever
    /// part of a mutation).
    #[must_use]
    pub const fn mutates(self) -> bool {
        matches!(
            self,
            FsOp::MkdirAt
                | FsOp::CreateFileAt
                | FsOp::SymlinkAt
                | FsOp::RenameExcl
                | FsOp::UnlinkAt
                | FsOp::RmdirAt
                | FsOp::AddOwnerWriteSearch
                | FsOp::ClearUserFlagsAt
                | FsOp::SyncDir
        )
    }
}

/// One recorded call: the operation, the absolute path it acted on (for a
/// rename, the source), and for a rename its destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsCall {
    /// The operation.
    pub op: FsOp,
    /// The path it acted on.
    pub path: PathBuf,
    /// A rename's destination.
    pub to: Option<PathBuf>,
}

#[derive(Debug, Clone)]
enum Kind {
    File(Vec<u8>),
    Dir(BTreeMap<OsString, u64>),
    Symlink(PathBuf),
}

#[derive(Debug, Clone)]
struct Node {
    kind: Kind,
    dev: u64,
    mount_id: u64,
    mtime: i128,
    ctime: i128,
    mode: u32,
    uid: u32,
    flags: u32,
    /// For a directory: its parent's inode and its name there.
    parent: u64,
    name: OsString,
}

impl Node {
    fn file_kind(&self) -> FileKind {
        match self.kind {
            Kind::File(_) => FileKind::File,
            Kind::Dir(_) => FileKind::Dir,
            Kind::Symlink(_) => FileKind::Symlink,
        }
    }

    fn entries(&self) -> Option<&BTreeMap<OsString, u64>> {
        match &self.kind {
            Kind::Dir(e) => Some(e),
            _ => None,
        }
    }
}

/// The inode of `/`.
const ROOT: u64 = 1;
/// The device of `/`.
const ROOT_DEV: u64 = 1;

type Hook = Box<dyn Fn(&FakeFs) + Send + Sync>;

struct Fault {
    op: FsOp,
    path: PathBuf,
    kind: io::ErrorKind,
    nth: usize,
    seen: usize,
}

#[derive(Debug)]
struct Tree {
    nodes: BTreeMap<u64, Node>,
    next_ino: u64,
    next_mount: u64,
    clock: i128,
    handles: BTreeMap<u64, u64>,
    next_handle: u64,
    unreadable: BTreeSet<PathBuf>,
    unsearchable: BTreeSet<PathBuf>,
    mount_points: BTreeSet<PathBuf>,
    table_unreadable: bool,
    report_mount_ids: bool,
    no_exclusive: BTreeSet<u64>,
    exdev: Vec<(PathBuf, PathBuf)>,
    flags_unsupported: bool,
    calls: Vec<FsCall>,
}

impl Default for Tree {
    fn default() -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(
            ROOT,
            Node {
                kind: Kind::Dir(BTreeMap::new()),
                dev: ROOT_DEV,
                mount_id: 1,
                mtime: 0,
                ctime: 0,
                mode: 0o755,
                uid: FakeFs::UID,
                flags: 0,
                parent: ROOT,
                name: OsString::new(),
            },
        );
        Self {
            nodes,
            next_ino: ROOT + 1,
            next_mount: 2,
            clock: 1_000_000_000_000_000_000,
            handles: BTreeMap::new(),
            next_handle: 1,
            unreadable: BTreeSet::new(),
            unsearchable: BTreeSet::new(),
            mount_points: BTreeSet::from([PathBuf::from("/")]),
            table_unreadable: false,
            report_mount_ids: false,
            no_exclusive: BTreeSet::new(),
            exdev: Vec::new(),
            flags_unsupported: false,
            calls: Vec::new(),
        }
    }
}

/// An in-memory filesystem: files, directories, symlinks and hard links
/// under `/`, on one or more fake volumes.
#[derive(Default)]
pub struct FakeFs {
    tree: Mutex<Tree>,
    case_insensitive: bool,
    faults: Mutex<Vec<Fault>>,
    hooks: Mutex<Vec<(FsOp, PathBuf, Hook)>>,
}

impl std::fmt::Debug for FakeFs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeFs")
            .field("case_insensitive", &self.case_insensitive)
            .finish_non_exhaustive()
    }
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

impl Tree {
    fn node(&self, ino: u64) -> &Node {
        self.nodes.get(&ino).expect("fake fs: dangling inode")
    }

    fn node_mut(&mut self, ino: u64) -> &mut Node {
        self.nodes.get_mut(&ino).expect("fake fs: dangling inode")
    }

    fn tick(&mut self) -> i128 {
        self.clock += 1;
        self.clock
    }

    /// The path of the directory `ino`, through its parent links.
    fn path_of(&self, ino: u64) -> PathBuf {
        let mut parts = Vec::new();
        let mut cur = ino;
        while cur != ROOT {
            let n = self.node(cur);
            parts.push(n.name.clone());
            cur = n.parent;
        }
        let mut p = PathBuf::from("/");
        for part in parts.iter().rev() {
            p.push(part);
        }
        p
    }

    /// Whether the directory `ino` is still linked into the tree.
    fn attached(&self, ino: u64) -> bool {
        let mut cur = ino;
        while cur != ROOT {
            let n = self.node(cur);
            match self.node(n.parent).entries() {
                Some(e) if e.get(&n.name) == Some(&cur) => cur = n.parent,
                _ => return false,
            }
        }
        true
    }

    fn nlink(&self, ino: u64) -> u64 {
        let n = self.node(ino);
        if let Kind::Dir(e) = &n.kind {
            let subdirs = e
                .values()
                .filter(|c| matches!(self.node(**c).kind, Kind::Dir(_)))
                .count();
            return 2 + subdirs as u64;
        }
        self.nodes
            .values()
            .filter_map(Node::entries)
            .map(|e| e.values().filter(|c| **c == ino).count() as u64)
            .sum()
    }

    fn stat(&self, ino: u64) -> EntryStat {
        let n = self.node(ino);
        let size = match &n.kind {
            Kind::File(b) => b.len() as u64,
            Kind::Dir(e) => e.len() as u64,
            Kind::Symlink(t) => t.as_os_str().len() as u64,
        };
        EntryStat {
            kind: n.file_kind(),
            id: FileId { dev: n.dev, ino },
            size,
            mtime_ns: n.mtime,
            ctime_ns: n.ctime,
            mode: n.mode,
            uid: n.uid,
            nlink: self.nlink(ino),
            flags: n.flags,
            mount_id: self.report_mount_ids.then_some(n.mount_id),
        }
    }

    /// Whether the owner (or, for another user's entry, everyone) holds
    /// all of `bits` (owner form, for example `0o300`).
    fn allows(&self, ino: u64, bits: u32) -> bool {
        let n = self.node(ino);
        let have = if n.uid == FakeFs::UID {
            n.mode & 0o700
        } else {
            (n.mode & 0o007) << 6
        };
        have & bits == bits
    }

    fn set_subtree(&mut self, ino: u64, dev: Option<u64>, mount: u64) {
        let mut todo = vec![ino];
        while let Some(i) = todo.pop() {
            let n = self.node_mut(i);
            if let Some(d) = dev {
                n.dev = d;
            }
            n.mount_id = mount;
            if let Kind::Dir(e) = &n.kind {
                todo.extend(e.values().copied());
            }
        }
    }
}

impl FakeFs {
    /// The user ID the fake runs as, and owns every entry it creates.
    pub const UID: u32 = 501;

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

    fn lock(&self) -> std::sync::MutexGuard<'_, Tree> {
        self.tree.lock().expect("fake fs lock")
    }

    /// The stored name and inode of `name` in the directory `dir`.
    fn lookup(&self, t: &Tree, dir: u64, name: &OsStr) -> Option<(OsString, u64)> {
        let entries = t.node(dir).entries()?;
        if let Some(i) = entries.get(name) {
            return Some((name.to_os_string(), *i));
        }
        if !self.case_insensitive {
            return None;
        }
        let want = folded(name)?;
        entries
            .iter()
            .find(|(k, _)| folded(k).is_some_and(|f| f == want))
            .map(|(k, i)| (k.clone(), *i))
    }

    /// Resolve `path` to an inode, following every symlink but a final one
    /// when `follow_final` is false.
    fn resolve(&self, t: &Tree, path: &Path, follow_final: bool, depth: u8) -> io::Result<u64> {
        if depth > 40 {
            return Err(io::Error::other("too many levels of symbolic links"));
        }
        let comps: Vec<Component<'_>> = path.components().collect();
        let mut cur = ROOT;
        for (i, c) in comps.iter().enumerate() {
            match c {
                Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
                Component::ParentDir => cur = t.node(cur).parent,
                Component::Normal(name) => {
                    if !matches!(t.node(cur).kind, Kind::Dir(_)) {
                        return Err(err(io::ErrorKind::NotADirectory, path, "not a directory"));
                    }
                    if t.unsearchable.contains(&t.path_of(cur)) {
                        return Err(denied(path));
                    }
                    let (_, ino) = self.lookup(t, cur, name).ok_or_else(|| not_found(path))?;
                    let last = i + 1 == comps.len();
                    match &t.node(ino).kind {
                        Kind::Symlink(target) if !last || follow_final => {
                            let base = t.path_of(cur);
                            cur = self.resolve(t, &base.join(target), true, depth + 1)?;
                        }
                        _ => cur = ino,
                    }
                }
            }
        }
        Ok(cur)
    }

    /// The parent inode of `path` (symlinks followed) and its final name.
    fn parent_of<'p>(&self, t: &Tree, path: &'p Path) -> io::Result<(u64, &'p OsStr)> {
        let name = path
            .file_name()
            .ok_or_else(|| err(io::ErrorKind::InvalidInput, path, "no final component"))?;
        let parent = path.parent().unwrap_or(Path::new("/"));
        Ok((self.resolve(t, parent, true, 0)?, name))
    }

    /// The inode at `path` without following a final symlink.
    fn entry(&self, t: &Tree, path: &Path) -> io::Result<Option<u64>> {
        if path == Path::new("/") {
            return Ok(Some(ROOT));
        }
        let (dir, name) = match self.parent_of(t, path) {
            Ok(x) => x,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if t.unsearchable.contains(&t.path_of(dir)) {
            return Err(denied(path));
        }
        Ok(self.lookup(t, dir, name).map(|(_, i)| i))
    }

    fn require(&self, t: &Tree, path: &Path) -> u64 {
        self.entry(t, path)
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("fake fs: no entry at {}", path.display()))
    }

    /// Create (or replace) the entry at `path`, creating missing parent
    /// directories; returns its inode.
    fn insert(&self, path: &Path, kind: Kind, ino: Option<u64>) -> u64 {
        let mut t = self.lock();
        let mut dir = ROOT;
        let parent = path.parent().expect("absolute path");
        for c in parent.components().skip(1) {
            let name = c.as_os_str();
            dir = match self.lookup(&t, dir, name) {
                Some((_, i)) => match &t.node(i).kind {
                    Kind::Symlink(target) => {
                        let base = t.path_of(dir);
                        self.resolve(&t, &base.join(target), true, 0)
                            .expect("fake fs: a parent symlink resolves")
                    }
                    _ => i,
                },
                None => Self::add(&mut t, dir, name, Kind::Dir(BTreeMap::new()), None),
            };
        }
        let name = path.file_name().expect("a named entry");
        let stored = self
            .lookup(&t, dir, name)
            .map_or_else(|| name.to_os_string(), |(k, _)| k);
        // Replacing a directory by a directory keeps what was inside it.
        let kept = match (&kind, self.lookup(&t, dir, name)) {
            (Kind::Dir(_), Some((_, old))) => t.node(old).entries().cloned(),
            _ => None,
        };
        let kind = match (kind, kept) {
            (Kind::Dir(_), Some(entries)) => Kind::Dir(entries),
            (k, _) => k,
        };
        if let Some(Kind::Dir(e)) = t.nodes.get_mut(&dir).map(|n| &mut n.kind) {
            e.remove(&stored);
        }
        let ino = Self::add(&mut t, dir, &stored, kind, ino);
        Self::reparent(&mut t, ino);
        ino
    }

    /// Point the subdirectories of `ino` at it as their parent.
    fn reparent(t: &mut Tree, ino: u64) {
        let children: Vec<(OsString, u64)> = t
            .node(ino)
            .entries()
            .map(|e| e.iter().map(|(k, v)| (k.clone(), *v)).collect())
            .unwrap_or_default();
        for (name, c) in children {
            if matches!(t.node(c).kind, Kind::Dir(_)) {
                let n = t.node_mut(c);
                n.parent = ino;
                n.name = name;
            }
        }
    }

    /// Link a new node (or, with `ino`, another name for an existing one)
    /// into `dir`.
    fn add(t: &mut Tree, dir: u64, name: &OsStr, kind: Kind, ino: Option<u64>) -> u64 {
        let now = t.tick();
        let (dev, mount) = {
            let d = t.node(dir);
            (d.dev, d.mount_id)
        };
        let ino = ino.unwrap_or_else(|| {
            let i = t.next_ino;
            t.next_ino += 1;
            let mode = match kind {
                Kind::File(_) => 0o644,
                Kind::Dir(_) => 0o755,
                Kind::Symlink(_) => 0o755,
            };
            t.nodes.insert(
                i,
                Node {
                    kind,
                    dev,
                    mount_id: mount,
                    mtime: now,
                    ctime: now,
                    mode,
                    uid: FakeFs::UID,
                    flags: 0,
                    parent: dir,
                    name: name.to_os_string(),
                },
            );
            i
        });
        let d = t.node_mut(dir);
        d.mtime = now;
        d.ctime = now;
        if let Kind::Dir(e) = &mut d.kind {
            e.insert(name.to_os_string(), ino);
        }
        ino
    }

    /// Add a directory (and its missing parents).
    pub fn dir(&self, path: impl AsRef<Path>) -> &Self {
        self.insert(path.as_ref(), Kind::Dir(BTreeMap::new()), None);
        self
    }

    /// Add an empty file (and its missing parent directories).
    pub fn file(&self, path: impl AsRef<Path>) -> &Self {
        self.insert(path.as_ref(), Kind::File(Vec::new()), None);
        self
    }

    /// Write `bytes` to the file at `path`, creating it if absent.
    pub fn write(&self, path: impl AsRef<Path>, bytes: &[u8]) -> &Self {
        let path = path.as_ref();
        let existing = self.entry(&self.lock(), path).ok().flatten();
        match existing {
            Some(ino) => {
                let mut t = self.lock();
                let now = t.tick();
                let n = t.node_mut(ino);
                n.kind = Kind::File(bytes.to_vec());
                n.mtime = now;
                n.ctime = now;
            }
            None => {
                self.insert(path, Kind::File(bytes.to_vec()), None);
            }
        }
        self
    }

    /// Add a symlink at `link` pointing to `target` (absolute, or relative
    /// to the link's directory).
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
        let (ino, kind) = {
            let t = self.lock();
            let i = self
                .entry(&t, existing.as_ref())
                .ok()
                .flatten()
                .expect("hard_link: no such entry");
            (i, t.node(i).kind.clone())
        };
        self.insert(link.as_ref(), kind, Some(ino));
        self
    }

    /// Make listing the directory at `path` fail with `PermissionDenied`,
    /// like a `--x` directory, while its entries stay reachable.
    pub fn unreadable(&self, path: impl AsRef<Path>) -> &Self {
        self.lock().unreadable.insert(path.as_ref().to_path_buf());
        self
    }

    /// Make the directory at `path` like a `chmod 000` one: it can be named,
    /// but looking anything up in it or listing it fails with
    /// `PermissionDenied`.
    pub fn unsearchable(&self, path: impl AsRef<Path>) -> &Self {
        self.lock().unsearchable.insert(path.as_ref().to_path_buf());
        self
    }

    /// Remove the entry at `path`, found through any spelling the fake
    /// accepts (no symlink is followed), with everything beneath it.
    pub fn remove(&self, path: impl AsRef<Path>) -> &Self {
        let path = path.as_ref();
        let mut t = self.lock();
        let Ok((dir, name)) = self.parent_of(&t, path) else {
            return self;
        };
        if let Some((stored, _)) = self.lookup(&t, dir, name) {
            let now = t.tick();
            let d = t.node_mut(dir);
            if let Kind::Dir(e) = &mut d.kind {
                e.remove(&stored);
            }
            d.mtime = now;
            d.ctime = now;
        }
        self
    }

    /// Make `path` (created if absent) the root of a volume with device
    /// `dev`: it and everything below it get that `st_dev` and a new mount
    /// ID, and it is a mount point in the table.
    pub fn volume(&self, path: impl AsRef<Path>, dev: u64) -> &Self {
        let path = path.as_ref();
        if self.entry(&self.lock(), path).ok().flatten().is_none() {
            self.dir(path);
        }
        let mut t = self.lock();
        let ino = self.require(&t, path);
        let mount = t.next_mount;
        t.next_mount += 1;
        t.set_subtree(ino, Some(dev), mount);
        t.mount_points.insert(path.to_path_buf());
        self
    }

    /// Make the existing entry at `path` (a directory or a file) a bind
    /// mount: a mount point in the table with a new mount ID, on the same
    /// device.
    pub fn bind_mount(&self, path: impl AsRef<Path>) -> &Self {
        let path = path.as_ref();
        let mut t = self.lock();
        let ino = self.require(&t, path);
        let mount = t.next_mount;
        t.next_mount += 1;
        t.set_subtree(ino, None, mount);
        t.mount_points.insert(path.to_path_buf());
        self
    }

    /// Make [`MountPort::mount_points`] fail.
    pub fn mount_table_unreadable(&self) -> &Self {
        self.lock().table_unreadable = true;
        self
    }

    /// Report mount IDs, as `statx` does on Linux, and require them
    /// ([`MountPort::requires_mount_id`]).
    pub fn linux_mount_ids(&self) -> &Self {
        self.lock().report_mount_ids = true;
        self
    }

    /// Make [`FsMutPort::clear_user_flags_at`] return `Unsupported`, as on
    /// Linux.
    pub fn flags_unsupported(&self) -> &Self {
        self.lock().flags_unsupported = true;
        self
    }

    fn update(&self, path: &Path, f: impl FnOnce(&mut Node)) -> &Self {
        let mut t = self.lock();
        let ino = self.require(&t, path);
        let now = t.tick();
        let n = t.node_mut(ino);
        f(n);
        n.ctime = now;
        self
    }

    /// Set the permission bits of the entry at `path`.
    pub fn set_mode(&self, path: impl AsRef<Path>, mode: u32) -> &Self {
        self.update(path.as_ref(), |n| n.mode = mode & 0o7777)
    }

    /// Set the owner of the entry at `path`.
    pub fn set_owner(&self, path: impl AsRef<Path>, uid: u32) -> &Self {
        self.update(path.as_ref(), |n| n.uid = uid)
    }

    /// Set the `st_flags` of the entry at `path`.
    pub fn set_flags(&self, path: impl AsRef<Path>, flags: u32) -> &Self {
        self.update(path.as_ref(), |n| n.flags = flags)
    }

    /// Move the entry's mtime and ctime forward, as a write would.
    pub fn touch(&self, path: impl AsRef<Path>) -> &Self {
        let mut t = self.lock();
        let ino = self.require(&t, path.as_ref());
        let now = t.tick();
        let n = t.node_mut(ino);
        n.mtime = now;
        n.ctime = now;
        self
    }

    /// The volume that holds `path` has no exclusive rename: a rename into
    /// it fails with `Unsupported`.
    pub fn no_exclusive_rename(&self, path: impl AsRef<Path>) -> &Self {
        let mut t = self.lock();
        let dev = t.node(self.require(&t, path.as_ref())).dev;
        t.no_exclusive.insert(dev);
        self
    }

    /// A rename between anything under `a` and anything under `b` fails
    /// with `CrossesDevices` (two mounts of one filesystem, equal `st_dev`).
    pub fn exdev_between(&self, a: impl AsRef<Path>, b: impl AsRef<Path>) -> &Self {
        self.lock()
            .exdev
            .push((a.as_ref().to_path_buf(), b.as_ref().to_path_buf()));
        self
    }

    /// Make the `nth` (from 1) call of `op` on `path` fail with `kind`.
    pub fn fail(&self, op: FsOp, path: impl AsRef<Path>, kind: io::ErrorKind, nth: usize) -> &Self {
        self.faults.lock().expect("fake fs faults").push(Fault {
            op,
            path: path.as_ref().to_path_buf(),
            kind,
            nth,
            seen: 0,
        });
        self
    }

    /// Run `f` once, just before the next call of `op` on `path` (for
    /// example, to swap a directory between step 10b and the capture).
    pub fn before(
        &self,
        op: FsOp,
        path: impl AsRef<Path>,
        f: impl Fn(&FakeFs) + Send + Sync + 'static,
    ) -> &Self {
        self.hooks.lock().expect("fake fs hooks").push((
            op,
            path.as_ref().to_path_buf(),
            Box::new(f),
        ));
        self
    }

    /// Every call made, in order.
    #[must_use]
    pub fn calls(&self) -> Vec<FsCall> {
        self.lock().calls.clone()
    }

    /// Every call that changed the tree, in order.
    #[must_use]
    pub fn mutations(&self) -> Vec<FsCall> {
        self.calls()
            .into_iter()
            .filter(|c| c.op.mutates())
            .collect()
    }

    /// The inode a handle names.
    fn handle(t: &Tree, dir: DirId) -> io::Result<u64> {
        t.handles
            .get(&dir.0)
            .copied()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unknown directory handle"))
    }

    /// Record the call, run its race hook, and apply its fault.
    fn enter(&self, op: FsOp, path: &Path, to: Option<&Path>) -> io::Result<()> {
        let hook = {
            let mut hooks = self.hooks.lock().expect("fake fs hooks");
            hooks
                .iter()
                .position(|(o, p, _)| *o == op && p == path)
                .map(|i| hooks.remove(i).2)
        };
        if let Some(h) = hook {
            h(self);
        }
        self.lock().calls.push(FsCall {
            op,
            path: path.to_path_buf(),
            to: to.map(Path::to_path_buf),
        });
        let mut faults = self.faults.lock().expect("fake fs faults");
        for f in faults.iter_mut().filter(|f| f.op == op && f.path == path) {
            f.seen += 1;
            if f.seen == f.nth {
                return Err(err(f.kind, path, "injected failure"));
            }
        }
        Ok(())
    }

    /// The path `name` names inside the handle `dir`, for the call log.
    fn at_path(&self, dir: DirId, name: &OsStr) -> io::Result<PathBuf> {
        let t = self.lock();
        Ok(t.path_of(Self::handle(&t, dir)?).join(name))
    }

    fn dir_path(&self, dir: DirId) -> io::Result<PathBuf> {
        let t = self.lock();
        Ok(t.path_of(Self::handle(&t, dir)?))
    }

    fn new_handle(t: &mut Tree, ino: u64) -> DirId {
        let h = t.next_handle;
        t.next_handle += 1;
        t.handles.insert(h, ino);
        DirId(h)
    }

    /// The checks of a lookup inside `dir`: a directory, searchable.
    fn searchable(t: &Tree, dir: u64, path: &Path) -> io::Result<()> {
        if !t.allows(dir, 0o100) || t.unsearchable.contains(&t.path_of(dir)) {
            return Err(denied(path));
        }
        Ok(())
    }

    /// The checks of a change to the entries of `dir` (`remove`: an entry
    /// goes away, which `uappnd` forbids too).
    fn writable(t: &Tree, dir: u64, path: &Path, remove: bool) -> io::Result<()> {
        if !t.attached(dir) {
            return Err(not_found(path));
        }
        let flags = t.node(dir).flags;
        if flags & UF_IMMUTABLE != 0 || (remove && flags & UF_APPEND != 0) {
            return Err(denied(path));
        }
        if !t.allows(dir, 0o300) {
            return Err(denied(path));
        }
        Ok(())
    }

    /// An entry that `uchg` or `uappnd` keeps from being unlinked or
    /// renamed.
    fn movable(t: &Tree, ino: u64, path: &Path) -> io::Result<()> {
        if t.node(ino).flags & (UF_IMMUTABLE | UF_APPEND) != 0 {
            return Err(denied(path));
        }
        Ok(())
    }
}

impl FsPort for FakeFs {
    fn realpath(&self, path: &Path) -> io::Result<PathBuf> {
        if !path.is_absolute() {
            return Err(io::Error::other("realpath needs an absolute path"));
        }
        let t = self.lock();
        let ino = self.resolve(&t, path, true, 0)?;
        match &t.node(ino).kind {
            Kind::Dir(_) => Ok(t.path_of(ino)),
            _ => {
                // A file's path: its resolved parent and its stored name.
                let (dir, name) = self.parent_of(&t, path)?;
                let (stored, i) = self.lookup(&t, dir, name).ok_or_else(|| not_found(path))?;
                if i == ino {
                    Ok(t.path_of(dir).join(stored))
                } else {
                    // The final component was a symlink to a file: find
                    // the target's own name.
                    let target = match &t.node(i).kind {
                        Kind::Symlink(tg) => t.path_of(dir).join(tg),
                        _ => return Ok(t.path_of(dir).join(stored)),
                    };
                    drop(t);
                    self.realpath(&target)
                }
            }
        }
    }

    fn lstat(&self, path: &Path) -> io::Result<Option<FileKind>> {
        self.enter(FsOp::Lstat, path, None)?;
        let t = self.lock();
        Ok(self.entry(&t, path)?.map(|i| t.node(i).file_kind()))
    }

    fn file_id(&self, path: &Path) -> io::Result<Option<FileId>> {
        let t = self.lock();
        Ok(self.entry(&t, path)?.map(|i| FileId {
            dev: t.node(i).dev,
            ino: i,
        }))
    }

    fn dir_entries(&self, dir: &Path) -> io::Result<Vec<(OsString, u64)>> {
        let real = self.realpath(dir)?;
        let t = self.lock();
        if t.unreadable.contains(&real) || t.unsearchable.contains(&real) {
            return Err(denied(&real));
        }
        let ino = self.resolve(&t, &real, true, 0)?;
        let entries = t
            .node(ino)
            .entries()
            .ok_or_else(|| io::Error::other(format!("{}: not a directory", real.display())))?;
        Ok(entries.iter().map(|(k, i)| (k.clone(), *i)).collect())
    }
}

impl FsAtPort for FakeFs {
    fn open_dir(&self, path: &Path) -> io::Result<DirId> {
        self.enter(FsOp::OpenDir, path, None)?;
        let mut t = self.lock();
        let ino = self.entry(&t, path)?.ok_or_else(|| not_found(path))?;
        if !matches!(t.node(ino).kind, Kind::Dir(_)) {
            return Err(err(io::ErrorKind::NotADirectory, path, "not a directory"));
        }
        if !t.allows(ino, 0o400) {
            return Err(denied(path));
        }
        Ok(Self::new_handle(&mut t, ino))
    }

    fn open_dir_at(&self, dir: DirId, name: &OsStr) -> io::Result<DirId> {
        let path = self.at_path(dir, name)?;
        self.enter(FsOp::OpenDirAt, &path, None)?;
        let mut t = self.lock();
        let d = Self::handle(&t, dir)?;
        Self::searchable(&t, d, &path)?;
        let (_, ino) = self.lookup(&t, d, name).ok_or_else(|| not_found(&path))?;
        if !matches!(t.node(ino).kind, Kind::Dir(_)) {
            return Err(err(io::ErrorKind::NotADirectory, &path, "not a directory"));
        }
        if !t.allows(ino, 0o400) {
            return Err(denied(&path));
        }
        Ok(Self::new_handle(&mut t, ino))
    }

    fn close(&self, dir: DirId) {
        self.lock().handles.remove(&dir.0);
    }

    fn stat_dir(&self, dir: DirId) -> io::Result<EntryStat> {
        let path = self.dir_path(dir)?;
        self.enter(FsOp::StatDir, &path, None)?;
        let t = self.lock();
        Ok(t.stat(Self::handle(&t, dir)?))
    }

    fn stat_at(&self, dir: DirId, name: &OsStr) -> io::Result<Option<EntryStat>> {
        let path = self.at_path(dir, name)?;
        self.enter(FsOp::StatAt, &path, None)?;
        let t = self.lock();
        let d = Self::handle(&t, dir)?;
        Self::searchable(&t, d, &path)?;
        Ok(self.lookup(&t, d, name).map(|(_, i)| t.stat(i)))
    }

    fn list(&self, dir: DirId) -> io::Result<Vec<OsString>> {
        let path = self.dir_path(dir)?;
        self.enter(FsOp::List, &path, None)?;
        let t = self.lock();
        let d = Self::handle(&t, dir)?;
        if t.unreadable.contains(&path) || t.unsearchable.contains(&path) || !t.allows(d, 0o400) {
            return Err(denied(&path));
        }
        Ok(t.node(d)
            .entries()
            .map(|e| e.keys().cloned().collect())
            .unwrap_or_default())
    }

    fn read_link_at(&self, dir: DirId, name: &OsStr) -> io::Result<OsString> {
        let path = self.at_path(dir, name)?;
        self.enter(FsOp::ReadLinkAt, &path, None)?;
        let t = self.lock();
        let d = Self::handle(&t, dir)?;
        Self::searchable(&t, d, &path)?;
        let (_, ino) = self.lookup(&t, d, name).ok_or_else(|| not_found(&path))?;
        match &t.node(ino).kind {
            Kind::Symlink(target) => Ok(target.as_os_str().to_os_string()),
            _ => Err(err(io::ErrorKind::InvalidInput, &path, "not a symlink")),
        }
    }

    fn read_file_with_stat_at(
        &self,
        dir: DirId,
        name: &OsStr,
        max: usize,
    ) -> io::Result<(EntryStat, Vec<u8>)> {
        let path = self.at_path(dir, name)?;
        self.enter(FsOp::ReadFileAt, &path, None)?;
        let t = self.lock();
        let d = Self::handle(&t, dir)?;
        Self::searchable(&t, d, &path)?;
        let (_, ino) = self.lookup(&t, d, name).ok_or_else(|| not_found(&path))?;
        match &t.node(ino).kind {
            Kind::File(bytes) if bytes.len() <= max => {
                if !t.allows(ino, 0o400) {
                    return Err(denied(&path));
                }
                Ok((t.stat(ino), bytes.clone()))
            }
            Kind::File(_) => Err(err(io::ErrorKind::InvalidData, &path, "file too large")),
            _ => Err(err(io::ErrorKind::InvalidData, &path, "not a regular file")),
        }
    }

    fn file_digest(&self, dir: DirId, name: &OsStr) -> io::Result<[u8; 32]> {
        let path = self.at_path(dir, name)?;
        self.enter(FsOp::FileDigest, &path, None)?;
        let t = self.lock();
        let d = Self::handle(&t, dir)?;
        Self::searchable(&t, d, &path)?;
        let (_, ino) = self.lookup(&t, d, name).ok_or_else(|| not_found(&path))?;
        match &t.node(ino).kind {
            Kind::File(bytes) => {
                if !t.allows(ino, 0o400) {
                    return Err(denied(&path));
                }
                Ok(super::clean::fake_digest256(bytes))
            }
            _ => Err(err(io::ErrorKind::InvalidData, &path, "not a regular file")),
        }
    }
}

impl FsMutPort for FakeFs {
    fn mkdir_at(&self, dir: DirId, name: &OsStr, mode: u32) -> io::Result<()> {
        let path = self.at_path(dir, name)?;
        self.enter(FsOp::MkdirAt, &path, None)?;
        let mut t = self.lock();
        let d = Self::handle(&t, dir)?;
        Self::writable(&t, d, &path, false)?;
        if self.lookup(&t, d, name).is_some() {
            return Err(err(io::ErrorKind::AlreadyExists, &path, "exists"));
        }
        let ino = Self::add(&mut t, d, name, Kind::Dir(BTreeMap::new()), None);
        t.node_mut(ino).mode = mode & 0o7777;
        Ok(())
    }

    fn create_file_at(&self, dir: DirId, name: &OsStr, bytes: &[u8]) -> io::Result<()> {
        self.create_file_mode_at(dir, name, bytes, 0o644)
    }

    fn create_file_mode_at(
        &self,
        dir: DirId,
        name: &OsStr,
        bytes: &[u8],
        mode: u32,
    ) -> io::Result<()> {
        let path = self.at_path(dir, name)?;
        self.enter(FsOp::CreateFileAt, &path, None)?;
        let mut t = self.lock();
        let d = Self::handle(&t, dir)?;
        Self::writable(&t, d, &path, false)?;
        if self.lookup(&t, d, name).is_some() {
            return Err(err(io::ErrorKind::AlreadyExists, &path, "exists"));
        }
        let ino = Self::add(&mut t, d, name, Kind::File(bytes.to_vec()), None);
        t.node_mut(ino).mode = mode & 0o7777;
        Ok(())
    }

    fn symlink_at(&self, dir: DirId, name: &OsStr, target: &OsStr) -> io::Result<()> {
        let path = self.at_path(dir, name)?;
        self.enter(FsOp::SymlinkAt, &path, None)?;
        let mut t = self.lock();
        let d = Self::handle(&t, dir)?;
        Self::writable(&t, d, &path, false)?;
        if self.lookup(&t, d, name).is_some() {
            return Err(err(io::ErrorKind::AlreadyExists, &path, "exists"));
        }
        Self::add(&mut t, d, name, Kind::Symlink(PathBuf::from(target)), None);
        Ok(())
    }

    fn rename_excl(
        &self,
        from: DirId,
        from_name: &OsStr,
        to: DirId,
        to_name: &OsStr,
    ) -> io::Result<()> {
        let src = self.at_path(from, from_name)?;
        let dst = self.at_path(to, to_name)?;
        self.enter(FsOp::RenameExcl, &src, Some(&dst))?;
        let mut t = self.lock();
        let (fd, td) = (Self::handle(&t, from)?, Self::handle(&t, to)?);
        Self::searchable(&t, fd, &src)?;
        Self::searchable(&t, td, &dst)?;
        let (stored, ino) = self
            .lookup(&t, fd, from_name)
            .ok_or_else(|| not_found(&src))?;
        if self.lookup(&t, td, to_name).is_some() {
            return Err(err(
                io::ErrorKind::AlreadyExists,
                &dst,
                "destination occupied",
            ));
        }
        let crosses = t.node(ino).dev != t.node(td).dev
            || t.exdev.iter().any(|(a, b)| {
                (src.starts_with(a) && dst.starts_with(b))
                    || (src.starts_with(b) && dst.starts_with(a))
            });
        if crosses {
            return Err(err(
                io::ErrorKind::CrossesDevices,
                &dst,
                "cross-device rename",
            ));
        }
        if t.no_exclusive.contains(&t.node(td).dev) {
            return Err(err(
                io::ErrorKind::Unsupported,
                &dst,
                "no exclusive rename on this filesystem",
            ));
        }
        Self::writable(&t, fd, &src, true)?;
        Self::writable(&t, td, &dst, false)?;
        Self::movable(&t, ino, &src)?;
        if matches!(t.node(ino).kind, Kind::Dir(_)) {
            let mut cur = td;
            loop {
                if cur == ino {
                    return Err(err(io::ErrorKind::InvalidInput, &dst, "inside the source"));
                }
                if cur == ROOT {
                    break;
                }
                cur = t.node(cur).parent;
            }
        }
        let now = t.tick();
        if let Kind::Dir(e) = &mut t.node_mut(fd).kind {
            e.remove(&stored);
        }
        if let Kind::Dir(e) = &mut t.node_mut(td).kind {
            e.insert(to_name.to_os_string(), ino);
        }
        for d in [fd, td] {
            let n = t.node_mut(d);
            n.mtime = now;
            n.ctime = now;
        }
        let n = t.node_mut(ino);
        n.ctime = now;
        if matches!(n.kind, Kind::Dir(_)) {
            n.parent = td;
            n.name = to_name.to_os_string();
        }
        Ok(())
    }

    fn unlink_at(&self, dir: DirId, name: &OsStr) -> io::Result<()> {
        let path = self.at_path(dir, name)?;
        self.enter(FsOp::UnlinkAt, &path, None)?;
        let mut t = self.lock();
        let d = Self::handle(&t, dir)?;
        Self::searchable(&t, d, &path)?;
        let (stored, ino) = self.lookup(&t, d, name).ok_or_else(|| not_found(&path))?;
        if matches!(t.node(ino).kind, Kind::Dir(_)) {
            return Err(err(io::ErrorKind::IsADirectory, &path, "is a directory"));
        }
        Self::writable(&t, d, &path, true)?;
        Self::movable(&t, ino, &path)?;
        let now = t.tick();
        let n = t.node_mut(d);
        if let Kind::Dir(e) = &mut n.kind {
            e.remove(&stored);
        }
        n.mtime = now;
        n.ctime = now;
        t.node_mut(ino).ctime = now;
        Ok(())
    }

    fn rmdir_at(&self, dir: DirId, name: &OsStr) -> io::Result<()> {
        let path = self.at_path(dir, name)?;
        self.enter(FsOp::RmdirAt, &path, None)?;
        let mut t = self.lock();
        let d = Self::handle(&t, dir)?;
        Self::searchable(&t, d, &path)?;
        let (stored, ino) = self.lookup(&t, d, name).ok_or_else(|| not_found(&path))?;
        match t.node(ino).entries() {
            None => return Err(err(io::ErrorKind::NotADirectory, &path, "not a directory")),
            Some(e) if !e.is_empty() => {
                return Err(err(io::ErrorKind::DirectoryNotEmpty, &path, "not empty"));
            }
            Some(_) => {}
        }
        Self::writable(&t, d, &path, true)?;
        Self::movable(&t, ino, &path)?;
        let now = t.tick();
        let n = t.node_mut(d);
        if let Kind::Dir(e) = &mut n.kind {
            e.remove(&stored);
        }
        n.mtime = now;
        n.ctime = now;
        Ok(())
    }

    fn add_owner_write_search(&self, dir: DirId) -> io::Result<()> {
        let path = self.dir_path(dir)?;
        self.enter(FsOp::AddOwnerWriteSearch, &path, None)?;
        let mut t = self.lock();
        let d = Self::handle(&t, dir)?;
        let n = t.node(d);
        if n.flags & UF_IMMUTABLE != 0 || n.uid != Self::UID {
            return Err(denied(&path));
        }
        let now = t.tick();
        let n = t.node_mut(d);
        n.mode |= 0o300;
        n.ctime = now;
        Ok(())
    }

    fn clear_user_flags_at(&self, dir: DirId, name: &OsStr) -> io::Result<()> {
        let path = self.at_path(dir, name)?;
        self.enter(FsOp::ClearUserFlagsAt, &path, None)?;
        let mut t = self.lock();
        if t.flags_unsupported {
            return Err(err(io::ErrorKind::Unsupported, &path, "no user flags here"));
        }
        let d = Self::handle(&t, dir)?;
        Self::searchable(&t, d, &path)?;
        let (_, ino) = self.lookup(&t, d, name).ok_or_else(|| not_found(&path))?;
        let n = t.node(ino);
        if matches!(n.kind, Kind::Symlink(_)) {
            return Err(err(io::ErrorKind::InvalidInput, &path, "a symlink"));
        }
        if n.uid != Self::UID {
            return Err(denied(&path));
        }
        let now = t.tick();
        let n = t.node_mut(ino);
        n.flags &= !(UF_IMMUTABLE | UF_APPEND);
        n.ctime = now;
        Ok(())
    }

    fn sync_dir(&self, dir: DirId) -> io::Result<()> {
        let path = self.dir_path(dir)?;
        self.enter(FsOp::SyncDir, &path, None)?;
        let t = self.lock();
        Self::handle(&t, dir).map(drop)
    }
}

impl MountPort for FakeFs {
    fn mount_points(&self) -> io::Result<Vec<PathBuf>> {
        let t = self.lock();
        if t.table_unreadable {
            return Err(io::Error::other("the mount table cannot be read"));
        }
        Ok(t.mount_points.iter().cloned().collect())
    }

    fn requires_mount_id(&self) -> bool {
        self.lock().report_mount_ids
    }
}

impl crate::fs_contract::FsFixture for FakeFs {
    fn dir(&self, path: &Path) {
        FakeFs::dir(self, path);
    }

    fn file(&self, path: &Path, bytes: &[u8]) {
        FakeFs::write(self, path, bytes);
    }

    fn symlink(&self, link: &Path, target: &Path) {
        FakeFs::symlink(self, link, target);
    }

    fn set_mode(&self, path: &Path, mode: u32) {
        FakeFs::set_mode(self, path, mode);
    }

    fn set_user_flags(&self, path: &Path, flags: u32) -> bool {
        if self.lock().flags_unsupported {
            return false;
        }
        FakeFs::set_flags(self, path, flags);
        true
    }

    fn exists(&self, path: &Path) -> bool {
        self.lstat(path).ok().flatten().is_some()
    }

    fn modify(&self, path: &Path, bytes: &[u8]) {
        FakeFs::write(self, path, bytes);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::fs_contract::{FsFixture, FsUnderTest, assert_fs_contract};

    fn world(linux: bool) -> FsUnderTest {
        let fs = Arc::new(FakeFs::new());
        fs.dir("/scratch");
        if linux {
            fs.linux_mount_ids().flags_unsupported();
        }
        FsUnderTest {
            fs: Arc::clone(&fs) as Arc<dyn FsMutPort>,
            fixture: fs,
            root: PathBuf::from("/scratch"),
            user_flags: !linux,
            mount_ids: linux,
        }
    }

    /// The fake against the shared contract, as macOS and as Linux.
    #[test]
    fn fake_fs_meets_the_fs_contract() {
        assert_fs_contract(|| world(false));
        assert_fs_contract(|| world(true));
    }

    /// A directory removed and created again is empty, as on a real file
    /// system: a race hook that swaps a directory must not get the old
    /// contents back.
    #[test]
    fn a_removed_directory_comes_back_empty() {
        let fs = FakeFs::new();
        fs.file("/a/d/x").dir("/a/d/sub");
        fs.remove("/a/d");
        assert!(!fs.exists(Path::new("/a/d/x")));
        fs.dir("/a/d");
        assert!(fs.exists(Path::new("/a/d")));
        assert!(!fs.exists(Path::new("/a/d/x")), "the file stays removed");
        assert!(!fs.exists(Path::new("/a/d/sub")), "the subdirectory too");
        fs.file("/a/e/f/y");
        fs.remove("/a/e");
        fs.file("/a/e/f/z");
        assert!(!fs.exists(Path::new("/a/e/f/y")), "nor through a parent");
    }

    #[test]
    fn volumes_and_bind_mounts_show_in_stats_and_the_table() {
        let fs = FakeFs::new();
        fs.linux_mount_ids();
        fs.file("/a/x")
            .volume("/v", 7)
            .file("/v/y")
            .dir("/a/b")
            .bind_mount("/a/b");
        let t = fs.lock();
        let (a, v, b) = (
            t.stat(fs.require(&t, Path::new("/a/x"))),
            t.stat(fs.require(&t, Path::new("/v/y"))),
            t.stat(fs.require(&t, Path::new("/a/b"))),
        );
        drop(t);
        assert_eq!((a.id.dev, v.id.dev, b.id.dev), (1, 7, 1));
        assert_ne!(a.mount_id, b.mount_id, "a bind mount has its own mount ID");
        let points = fs.mount_points().unwrap();
        assert!(points.contains(&PathBuf::from("/v")) && points.contains(&PathBuf::from("/a/b")));
        fs.mount_table_unreadable();
        assert!(fs.mount_points().is_err());
    }

    #[test]
    fn renames_across_volumes_or_without_an_exclusive_form_fail() {
        let fs = FakeFs::new();
        fs.file("/a/x").volume("/v", 7).dir("/a/q").dir("/b");
        fs.no_exclusive_rename("/b").exdev_between("/a/x", "/a/q");
        let a = fs.open_dir(Path::new("/a")).unwrap();
        let v = fs.open_dir(Path::new("/v")).unwrap();
        let q = fs.open_dir(Path::new("/a/q")).unwrap();
        let e = fs
            .rename_excl(a, OsStr::new("x"), v, OsStr::new("x"))
            .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::CrossesDevices);
        let e = fs
            .rename_excl(a, OsStr::new("x"), q, OsStr::new("x"))
            .unwrap_err();
        assert_eq!(
            e.kind(),
            io::ErrorKind::CrossesDevices,
            "equal st_dev, two mounts"
        );
        fs.volume("/b", 1);
        let b = fs.open_dir(Path::new("/b")).unwrap();
        let e = fs
            .rename_excl(a, OsStr::new("x"), b, OsStr::new("x"))
            .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Unsupported);
    }

    #[test]
    fn faults_hooks_and_the_call_log() {
        let fs = Arc::new(FakeFs::new());
        fs.file("/d/a").file("/d/b");
        fs.fail(FsOp::UnlinkAt, "/d/b", io::ErrorKind::Other, 1);
        let swapped = Arc::clone(&fs);
        fs.before(FsOp::RenameExcl, "/d/a", move |f| {
            f.remove("/d/a");
            f.dir("/d/a");
        });
        let _ = &swapped;
        let d = fs.open_dir(Path::new("/d")).unwrap();
        assert!(fs.unlink_at(d, OsStr::new("b")).is_err());
        fs.unlink_at(d, OsStr::new("b"))
            .expect("only the first call fails");
        let before = fs.stat_at(d, OsStr::new("a")).unwrap().unwrap().kind;
        assert_eq!(before, FileKind::File);
        fs.rename_excl(d, OsStr::new("a"), d, OsStr::new("c"))
            .unwrap();
        let moved = fs.stat_at(d, OsStr::new("c")).unwrap().unwrap().kind;
        assert_eq!(moved, FileKind::Dir, "the hook swapped the entry first");
        let muts: Vec<FsOp> = fs.mutations().iter().map(|c| c.op).collect();
        assert_eq!(muts, [FsOp::UnlinkAt, FsOp::UnlinkAt, FsOp::RenameExcl]);
        assert_eq!(fs.mutations()[2].to.as_deref(), Some(Path::new("/d/c")));
    }
}
