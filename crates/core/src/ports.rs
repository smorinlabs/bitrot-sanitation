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

/// Which file a path names: its device and inode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileId {
    /// `st_dev`.
    pub dev: u64,
    /// `st_ino`.
    pub ino: u64,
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

    /// The identity of what is at `path`, from `lstat(2)` (a final symlink
    /// is not followed); `Ok(None)` when absent.
    ///
    /// # Errors
    /// Any I/O error other than not-found.
    fn file_id(&self, path: &Path) -> io::Result<Option<FileId>>;

    /// The entries of directory `dir` as (name spelled as stored on disk,
    /// inode from the directory entry), without `.` and `..`, in no
    /// particular order.
    ///
    /// # Errors
    /// `dir` is missing, is not a directory, or cannot be read.
    fn dir_entries(&self, dir: &Path) -> io::Result<Vec<(OsString, u64)>>;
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

/// Export and import files (NFR-STO-4, 7).
pub trait DumpFiles: Send + Sync {
    /// Read an import file; `-` reads standard input.
    ///
    /// # Errors
    /// The underlying I/O error.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;

    /// Write an export file, replacing any file at `path` atomically.
    ///
    /// # Errors
    /// The underlying I/O error.
    fn write(&self, path: &Path, bytes: &[u8]) -> io::Result<()>;

    /// Save the export `db prune` takes before it deletes anything, as a
    /// new, synced file in the backups directory beside the database.
    /// Returns its path.
    ///
    /// # Errors
    /// The underlying I/O error; nothing may be pruned then.
    fn save_backup(&self, bytes: &[u8]) -> io::Result<PathBuf>;
}

/// The facts session liveness reads (design §10.4; FR-HOOK-2). Every
/// method may fail; the caller treats a failure as "cannot tell", which
/// keeps the session alive.
pub trait LivenessPort: Send + Sync {
    /// The start time of process `pid` (`ps -o lstart=`), or `Ok(None)`
    /// when no such process exists.
    ///
    /// # Errors
    /// The check could not run.
    fn process_started(&self, pid: i64) -> io::Result<Option<String>>;

    /// The modification time of `path`, or `Ok(None)` when it is absent.
    ///
    /// # Errors
    /// Any I/O error other than not-found.
    fn modified(&self, path: &Path) -> io::Result<Option<jiff::Timestamp>>;

    /// Whether the harness's own session list includes the session:
    /// `Ok(None)` when the harness has no such list.
    ///
    /// # Errors
    /// The harness has a list but it could not be read.
    fn natively_listed(
        &self,
        harness: crate::model::Harness,
        harness_session_id: &str,
    ) -> io::Result<Option<bool>>;
}
