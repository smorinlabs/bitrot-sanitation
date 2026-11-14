//! Ports (design §1.2): dyn-compatible, `Send + Sync`, synchronous.
//!
//! P02 declares only the methods `canonicalize` and `locate` need. Later
//! milestones add the effectful ones (rename, worktree remove, …).

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// What `lstat` found at a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// A regular file.
    File,
    /// A directory.
    Dir,
    /// A symbolic link (not followed).
    Symlink,
    /// Anything else (socket, device, …).
    Other,
}

/// Local filesystem reads.
pub trait FsPort: Send + Sync {
    /// `realpath(3)` of an absolute path: every symlink resolved. Fails with
    /// `NotFound` when any component is missing.
    ///
    /// # Errors
    /// The underlying I/O error.
    fn realpath(&self, path: &Path) -> io::Result<PathBuf>;

    /// `lstat(2)` without following a final symlink; `Ok(None)` when absent.
    ///
    /// # Errors
    /// Any I/O error other than not-found.
    fn lstat(&self, path: &Path) -> io::Result<Option<FileKind>>;

    /// The names of the entries in directory `dir`, spelled as stored on
    /// disk, without `.` and `..`, in no particular order.
    ///
    /// # Errors
    /// `dir` is missing, is not a directory, or cannot be read.
    fn dir_entries(&self, dir: &Path) -> io::Result<Vec<OsString>>;
}

/// Local, non-network git queries (`git -C <path> rev-parse …`).
pub trait GitPort: Send + Sync {
    /// The absolute common git directory of the repository containing `path`.
    ///
    /// # Errors
    /// `path` is not inside a repository, or `git` failed.
    fn common_dir(&self, path: &Path) -> io::Result<PathBuf>;

    /// The absolute root of the work tree containing `path`.
    ///
    /// # Errors
    /// `path` is not inside a work tree, or `git` failed.
    fn toplevel(&self, path: &Path) -> io::Result<PathBuf>;

    /// The configured URL of `remote` in the repository at `repo`.
    ///
    /// # Errors
    /// No such remote, or `git` failed.
    fn remote_url(&self, repo: &Path, remote: &str) -> io::Result<String>;

    /// Whether the full ref exists in the repository at `repo`.
    ///
    /// # Errors
    /// `git` failed for a reason other than a missing ref.
    fn ref_exists(&self, repo: &Path, full_ref: &str) -> io::Result<bool>;

    /// Whether `ancestor` is an ancestor of (or equal to) `descendant` in
    /// the repository at `repo` (`git merge-base --is-ancestor`).
    ///
    /// # Errors
    /// Either ref does not resolve, or `git` failed.
    fn is_ancestor(&self, repo: &Path, ancestor: &str, descendant: &str) -> io::Result<bool>;

    /// The full ref a symbolic ref points to (`git symbolic-ref -q`);
    /// `Ok(None)` when `name` is not a symbolic ref.
    ///
    /// # Errors
    /// `git` failed.
    fn symbolic_ref(&self, repo: &Path, name: &str) -> io::Result<Option<String>>;

    /// The commit SHA the full ref points to (`git rev-parse --verify`);
    /// `Ok(None)` when the ref does not exist.
    ///
    /// # Errors
    /// `git` failed for a reason other than a missing ref.
    fn rev_parse(&self, repo: &Path, full_ref: &str) -> io::Result<Option<String>>;
}

/// Wall-clock time.
pub trait Clock: Send + Sync {
    /// The current instant.
    fn now(&self) -> jiff::Timestamp;
}

/// The ports a built-in type may use (design §6.1). P02 holds only local,
/// non-network ports, which is what keeps `canonicalize` and `locate`
/// network-free (contract C2).
#[derive(Clone, Copy)]
pub struct Ports<'a> {
    /// Filesystem reads.
    pub fs: &'a dyn FsPort,
    /// Local git queries.
    pub git: &'a dyn GitPort,
}

/// A pull request's state on its forge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrState {
    /// Open (including draft).
    Open,
    /// Merged.
    Merged,
    /// Closed without merging.
    Closed,
}

/// The code forge (design §1.2): network calls, reachable only from
/// `evaluate` (contract C2).
pub trait ForgePort: Send + Sync {
    /// The state of the PR at the canonical `url`.
    ///
    /// # Errors
    /// The forge tool is missing, not authenticated, or failed.
    fn pr_state(&self, url: &str) -> io::Result<PrState>;
}

/// The ports `evaluate` may use: the local ones plus the network-capable
/// forge. Kept apart from [`Ports`] so `canonicalize` and `locate` cannot
/// reach the network (contract C2).
#[derive(Clone, Copy)]
pub struct EvalPorts<'a> {
    /// Local ports.
    pub local: Ports<'a>,
    /// The forge.
    pub forge: &'a dyn ForgePort,
}
