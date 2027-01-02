//! Ports (design §1.2): dyn-compatible, `Send + Sync`, synchronous.
//!
//! P02 declares only the methods `canonicalize` and `locate` need. Later
//! milestones add the effectful ones (rename, worktree remove, …).

use std::ffi::{OsStr, OsString};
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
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

    /// When what is at `path` was created (a final symlink is not followed);
    /// `Ok(None)` when it is absent or the filesystem does not record it,
    /// which is also the default.
    ///
    /// # Errors
    /// Any I/O error other than not-found.
    fn created(&self, _path: &Path) -> io::Result<Option<jiff::Timestamp>> {
        Ok(None)
    }

    /// The first line of the file at `path`, without its line end and cut to
    /// 64 KiB; `Ok(None)` when it is absent, which is also the default.
    ///
    /// # Errors
    /// Any I/O error other than not-found.
    fn first_line(&self, _path: &Path) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }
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

    /// The absolute git dir of the work tree containing `path`
    /// (`git rev-parse --absolute-git-dir`): the common dir for a primary
    /// checkout, `<common>/worktrees/<name>` for a linked worktree.
    ///
    /// # Errors
    /// `path` is not inside a repository, or `git` failed. Unsupported by
    /// default, which makes the recognizer reject the worktree.
    fn git_dir(&self, path: &Path) -> io::Result<PathBuf> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("no git dir for {}", path.display()),
        ))
    }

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

    /// The roots of the repository's linked worktrees (`git worktree list
    /// --porcelain`), without the primary checkout or a bare entry.
    ///
    /// # Errors
    /// `git` failed.
    fn linked_worktrees(&self, repo: &Path) -> io::Result<Vec<PathBuf>>;

    /// The repository's local branches as full refs (`refs/heads/…`).
    ///
    /// # Errors
    /// `git` failed.
    fn local_branches(&self, repo: &Path) -> io::Result<Vec<String>>;

    /// Whether patch-equivalence proves `base..head` is merged into `base`:
    /// the range holds at least one commit, no merge commit (`git cherry`
    /// cannot see merges), and every commit has a patch-equivalent in
    /// `base` (`git cherry <base> <head>` prints no `+` line).
    ///
    /// # Errors
    /// Either revision does not resolve, or `git` failed.
    fn patches_in_base(&self, repo: &Path, base: &str, head: &str) -> io::Result<bool>;

    /// Whether commit `sha` still exists in the repository (`git rev-parse
    /// --verify --quiet <sha>^{commit}`); `Ok(false)` after it was
    /// garbage-collected.
    ///
    /// # Errors
    /// `git` failed.
    fn commit_exists(&self, repo: &Path, sha: &str) -> io::Result<bool>;

    /// The commits `git rev-list --first-parent <exclude>..<include>`
    /// lists, as full SHAs, newest first.
    ///
    /// # Errors
    /// Either revision does not resolve, or `git` failed.
    fn first_parent_commits(
        &self,
        repo: &Path,
        exclude: &str,
        include: &str,
    ) -> io::Result<Vec<String>>;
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

/// A single forge response. State-only ports cannot certify a reviewed merge.
#[derive(Debug, Clone)]
pub struct PrObservation {
    /// Reported open, merged or closed state.
    pub state: PrState,
    /// URL returned by the forge, independent of the requested URL.
    pub url: Option<String>,
    /// Full source commit at observation.
    pub head: Option<String>,
    /// Forge timestamp of the merge.
    pub merged_at: Option<String>,
}

/// The code forge (design §1.2). Only authorized probes may use the network.
pub trait ForgePort: Send + Sync {
    /// The state of the PR at the canonical `url`.
    ///
    /// # Errors
    /// The forge tool is missing, not authenticated, or failed.
    fn pr_state(&self, url: &str) -> io::Result<PrState>;

    /// Fetch state and optional identity evidence in one reconciliation probe.
    ///
    /// # Errors
    /// The same errors as [`Self::pr_state`].
    fn pr_observation(&self, url: &str) -> io::Result<PrObservation> {
        self.pr_state(url).map(|state| PrObservation {
            state,
            url: None,
            head: None,
            merged_at: None,
        })
    }

    /// Whether the user asked to stop (SIGINT, SIGTERM or SIGHUP): evaluation
    /// checks it between blockers and then writes nothing.
    fn cancelled(&self) -> bool {
        false
    }

    /// The pending signal's code (`BROT901`, `BROT902` or `BROT903`) when
    /// [`cancelled`](Self::cancelled), so an operation stopped by it exits
    /// with that signal's status (P06 review m3). The default, for a port
    /// that cannot tell which signal, is `BROT901`.
    fn signal(&self) -> Option<crate::ErrorCode> {
        self.cancelled().then_some(crate::ErrorCode::Interrupted)
    }

    /// Whether the session-start refresh's own deadline has passed
    /// (design §5). Not an interrupt: evaluation starts no further check,
    /// drops the check the deadline cut, and records the rest.
    fn expired(&self) -> bool {
        false
    }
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

/// One process, as `ps -o ppid= -o comm=` reports it (design §10.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    /// Its parent's PID.
    pub ppid: i64,
    /// Its command name, as `ps` prints it: a bare name, a path, or a
    /// login shell's `-zsh`.
    pub command: String,
}

/// The process facts a hook reads at session start to find the harness
/// process (design §10.4; FR-HOOK-2). Every failure means "cannot tell",
/// which leaves the harness PID unknown.
pub trait ProcessPort: Send + Sync {
    /// The hook process's own parent PID.
    fn parent(&self) -> Option<i64>;

    /// Process `pid`'s parent and command name; `Ok(None)` when no such
    /// process exists.
    ///
    /// # Errors
    /// The check could not run.
    fn info(&self, pid: i64) -> io::Result<Option<ProcessInfo>>;
}

/// A harness's own session records, read after the fact (FR-HOOK-3,
/// design §10.3). Best-effort: a failure or an absent answer leaves the
/// link out and never blocks the event.
pub trait HarnessRecordsPort: Send + Sync {
    /// The harness session ID that `harness_session_id` was forked from,
    /// as the harness's own records give it; `Ok(None)` when they name
    /// none, or when `brot` reads no records for that harness.
    ///
    /// # Errors
    /// The records exist but could not be read.
    fn forked_from(
        &self,
        harness: crate::model::Harness,
        harness_session_id: &str,
    ) -> io::Result<Option<String>>;
}

/// Starts the detached session-start refresh of a session's checked
/// blockers (FR-STAT-6; design §5). The hook calls it after its commit and
/// never waits on what it starts.
pub trait RefreshPort {
    /// Start a refresh for `session`'s D-21 scope without waiting for it.
    /// `Ok(false)` when one for the same session is still running, so
    /// none was started (the pile-up guard).
    ///
    /// # Errors
    /// The refresh could not be started.
    fn start(&self, session: crate::model::SessionId) -> Result<bool, crate::BrotError>;
}

/// How much of each output stream a check command keeps: the rest is read
/// and dropped, so a chatty command cannot stall or fill the action log
/// (design §11).
pub const CHECK_OUTPUT_LIMIT: usize = 4096;

/// How a command run by [`CommandPort`] ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandExit {
    /// It exited with this status.
    Code(i32),
    /// A signal ended it (its number, when known).
    Signal(Option<i32>),
    /// It ran past its timeout and was killed.
    TimedOut,
    /// A pending SIGINT, SIGTERM or SIGHUP stopped it; it was killed.
    Interrupted,
    /// A signal was already pending, so it was never started (round 2,
    /// N7): not a run, and never logged as one.
    Cancelled,
    /// It could not be started (for example, no such program).
    NotStarted(String),
    /// It ran past its timeout, and killing its process group failed or it
    /// did not exit within a bounded wait after SIGKILL (P06 review F16).
    KillFailed(String),
    /// brot refused to start it, for this reason (its program is not an
    /// absolute path: P06 review F2).
    Refused(String),
}

/// One run of a user-supplied command (FR-CLOUD-6, 7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandRun {
    /// How it ended.
    pub exit: CommandExit,
    /// How long it ran.
    pub duration: std::time::Duration,
    /// Standard output, at most [`CHECK_OUTPUT_LIMIT`] bytes, lossily
    /// decoded.
    pub stdout: String,
    /// Standard error, likewise bounded.
    pub stderr: String,
    /// Whether either stream had more than the limit.
    pub truncated: bool,
    /// The working directory it ran in, when known.
    pub cwd: Option<String>,
    /// The program that ran, as the runner resolved it (symlinks
    /// followed), when known.
    pub program: Option<String>,
}

/// Runs a user-supplied check command (design §1.2, §11; FR-CLOUD-7):
/// an argument vector, never a shell; stdin is null; stdout and stderr are
/// captured, bounded, and returned for the action log only; the command is
/// killed at `timeout`. Infallible: every failure is a [`CommandExit`].
///
/// Deliberately absent from [`Ports`], [`EvalPorts`], `Services` and the
/// hook's ports: only the commands FR-CLOUD-6 names (on-demand
/// evaluation, `doctor --fix`, `object mark-cleaned`) are handed one, as an
/// explicit argument, so no hook code path can reach it (FR-CLOUD-7d).
pub trait CommandPort: Send + Sync {
    /// Run `argv[0]` with the arguments `argv[1..]`.
    fn run(&self, argv: &[String], timeout: std::time::Duration) -> CommandRun;

    /// The pending signal's code (`BROT901`, `BROT902` or `BROT903`), if
    /// the port can tell: what a run ended `Interrupted` or `Cancelled`
    /// stops the operation with (P06 review m3). `None` means `BROT901`.
    fn signal(&self) -> Option<crate::ErrorCode> {
        None
    }
}

// ---------------------------------------------------------------------------
// P05: the ports of the safe-delete pipeline (design §9). Everything below
// is reached only from `object clean`, `object restore`, `quarantine purge`
// and `doctor --fix` recovery; `canonicalize` and `locate` keep [`Ports`].
// ---------------------------------------------------------------------------

/// An open directory handle of an [`FsAtPort`], bound to the inode it was
/// opened on: a rename of the directory does not change what it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DirId(pub u64);

/// An open directory that closes itself when dropped.
pub struct OpenDir<'a> {
    fs: &'a dyn FsAtPort,
    id: DirId,
}

impl<'a> OpenDir<'a> {
    /// Open the absolute path `path` (no final symlink is followed).
    ///
    /// # Errors
    /// As [`FsAtPort::open_dir`].
    pub fn open(fs: &'a dyn FsAtPort, path: &Path) -> io::Result<Self> {
        Ok(Self {
            fs,
            id: fs.open_dir(path)?,
        })
    }

    /// Open the directory `name` inside this one, without following a
    /// symlink.
    ///
    /// # Errors
    /// As [`FsAtPort::open_dir_at`].
    pub fn open_at(&self, name: &OsStr) -> io::Result<OpenDir<'a>> {
        Ok(OpenDir {
            fs: self.fs,
            id: self.fs.open_dir_at(self.id, name)?,
        })
    }

    /// The handle, for the port's own calls.
    #[must_use]
    pub const fn id(&self) -> DirId {
        self.id
    }

    /// The port it was opened through.
    #[must_use]
    pub fn fs(&self) -> &'a dyn FsAtPort {
        self.fs
    }
}

impl Drop for OpenDir<'_> {
    fn drop(&mut self) {
        self.fs.close(self.id);
    }
}

impl std::fmt::Debug for OpenDir<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("OpenDir").field(&self.id).finish()
    }
}

/// What `fstatat(.., AT_SYMLINK_NOFOLLOW)` (or `statx` on Linux) found:
/// the fields the walk manifest records (design §9.1 step 6a) and the
/// deletion rule reads (§9.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryStat {
    /// The file type; a symlink is never followed.
    pub kind: FileKind,
    /// `(st_dev, st_ino)`. On Linux `dev` is built from the `statx` major
    /// and minor so it equals what [`FsPort::file_id`] returns.
    pub id: FileId,
    /// `st_size`.
    pub size: u64,
    /// Modification time, in nanoseconds since the epoch.
    pub mtime_ns: i128,
    /// Status-change time, in nanoseconds since the epoch.
    pub ctime_ns: i128,
    /// `st_mode` permission bits (`0o7777`), without the file type.
    pub mode: u32,
    /// `st_uid`.
    pub uid: u32,
    /// `st_nlink`.
    pub nlink: u64,
    /// `st_flags` (`UF_IMMUTABLE`, `UF_APPEND`, …); always 0 on Linux.
    pub flags: u32,
    /// The mount ID (`statx` `STATX_MNT_ID`) on Linux; `None` elsewhere,
    /// and on a Linux kernel that does not report it.
    pub mount_id: Option<u64>,
}

/// `UF_IMMUTABLE` (`uchg` on macOS).
pub const UF_IMMUTABLE: u32 = 0x0000_0002;
/// `UF_APPEND` (`uappnd` on macOS).
pub const UF_APPEND: u32 = 0x0000_0004;

/// Read-only, handle-relative filesystem calls (design §9.1 step 6a): every
/// name is one component inside an open directory, and no call follows a
/// symlink.
pub trait FsAtPort: Send + Sync {
    /// Open the absolute directory `path`. A final symlink is not followed:
    /// it fails with `NotADirectory`, as does any other non-directory.
    ///
    /// # Errors
    /// `NotFound`, `NotADirectory`, `PermissionDenied`, or another I/O error.
    fn open_dir(&self, path: &Path) -> io::Result<DirId>;

    /// `openat(dir, name, O_DIRECTORY | O_NOFOLLOW)`. A symlink or any
    /// other non-directory at `name` fails with `NotADirectory`.
    ///
    /// # Errors
    /// `NotFound`, `NotADirectory`, `PermissionDenied`, or another I/O error.
    fn open_dir_at(&self, dir: DirId, name: &OsStr) -> io::Result<DirId>;

    /// Close a handle; an unknown handle is ignored.
    fn close(&self, dir: DirId);

    /// `fstat` of the open directory itself.
    ///
    /// # Errors
    /// The handle is unknown, or an I/O error.
    fn stat_dir(&self, dir: DirId) -> io::Result<EntryStat>;

    /// `fstatat(dir, name, AT_SYMLINK_NOFOLLOW)`; `Ok(None)` when absent.
    ///
    /// # Errors
    /// Any I/O error other than not-found.
    fn stat_at(&self, dir: DirId, name: &OsStr) -> io::Result<Option<EntryStat>>;

    /// The entry names of the open directory, without `.` and `..`, sorted.
    ///
    /// # Errors
    /// `PermissionDenied` or another I/O error.
    fn list(&self, dir: DirId) -> io::Result<Vec<OsString>>;

    /// The target text of the symlink `name`.
    ///
    /// # Errors
    /// `NotFound`, `InvalidInput` when it is not a symlink, or an I/O error.
    fn read_link_at(&self, dir: DirId, name: &OsStr) -> io::Result<OsString>;

    /// A small regular file opened with `O_NOFOLLOW` (`area.json`,
    /// `record.json`), at most `max` bytes.
    ///
    /// # Errors
    /// `NotFound`; `InvalidData` when it is larger than `max` or not a
    /// regular file (a symlink included); or an I/O error.
    fn read_file_at(&self, dir: DirId, name: &OsStr, max: usize) -> io::Result<Vec<u8>> {
        self.read_file_with_stat_at(dir, name, max)
            .map(|(_, bytes)| bytes)
    }

    /// As `read_file_at`, with metadata from the same open file as the bytes.
    ///
    /// # Errors
    /// The same bounded regular-file and I/O checks as `read_file_at`.
    fn read_file_with_stat_at(
        &self,
        dir: DirId,
        name: &OsStr,
        max: usize,
    ) -> io::Result<(EntryStat, Vec<u8>)>;

    /// Stream-hash the regular file `name` inside `dir` without following
    /// symlinks (`O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK`), returning
    /// its 32-byte SHA-256 content digest (ADR-0001 §3.2 item 4).
    ///
    /// Fails closed (`InvalidData`) for symlinks, directories, FIFOs, sockets,
    /// or any other non-regular file.
    ///
    /// # Errors
    /// `NotFound`; `InvalidData` when `name` is not a regular file (a symlink
    /// included); `PermissionDenied`; or another I/O error.
    fn file_digest(&self, dir: DirId, name: &OsStr) -> io::Result<[u8; 32]>;
}

/// The mutations of design §9.5. Reached only from `execute`, `object
/// restore`, `quarantine purge` and `doctor --fix` recovery.
pub trait FsMutPort: FsAtPort {
    /// `mkdirat`, exclusive: `AlreadyExists` when anything is at `name`.
    ///
    /// # Errors
    /// `AlreadyExists`, `PermissionDenied`, or another I/O error.
    fn mkdir_at(&self, dir: DirId, name: &OsStr, mode: u32) -> io::Result<()>;

    /// `O_CREAT | O_EXCL | O_NOFOLLOW`, write `bytes`, then flush the file.
    ///
    /// # Errors
    /// `AlreadyExists` when anything is at `name`, or an I/O error.
    fn create_file_at(&self, dir: DirId, name: &OsStr, bytes: &[u8]) -> io::Result<()>;

    /// Like [`create_file_at`](Self::create_file_at), setting permission bits
    /// `mode & 0o777` (not masked by `umask`).
    ///
    /// # Errors
    /// `AlreadyExists` when anything is at `name`, or an I/O error.
    fn create_file_mode_at(
        &self,
        dir: DirId,
        name: &OsStr,
        bytes: &[u8],
        _mode: u32,
    ) -> io::Result<()> {
        self.create_file_at(dir, name, bytes)
    }

    /// `symlinkat(target, dir, name)`: create a symlink at `name` inside `dir`.
    ///
    /// # Errors
    /// `AlreadyExists` when anything is at `name`, or an I/O error.
    fn symlink_at(&self, _dir: DirId, _name: &OsStr, _target: &OsStr) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "symlink_at unsupported",
        ))
    }

    /// The exclusive rename (design §9.5); it never replaces anything.
    ///
    /// # Errors
    /// `AlreadyExists`: the destination is occupied (a dangling symlink and
    /// an empty directory too). `CrossesDevices`: `EXDEV`. `Unsupported`:
    /// the filesystem has no exclusive form (there is no fallback). `NotFound`:
    /// the source is gone. Or another I/O error.
    fn rename_excl(
        &self,
        from: DirId,
        from_name: &OsStr,
        to: DirId,
        to_name: &OsStr,
    ) -> io::Result<()>;

    /// `unlinkat(dir, name, 0)` of a non-directory.
    ///
    /// # Errors
    /// `NotFound`; `IsADirectory` for a directory; `PermissionDenied`; or
    /// another I/O error.
    fn unlink_at(&self, dir: DirId, name: &OsStr) -> io::Result<()>;

    /// `unlinkat(dir, name, AT_REMOVEDIR)`.
    ///
    /// # Errors
    /// `NotFound`; `NotADirectory`; `DirectoryNotEmpty`; `PermissionDenied`;
    /// or another I/O error.
    fn rmdir_at(&self, dir: DirId, name: &OsStr) -> io::Result<()>;

    /// `fchmod` on the open directory: add owner write and search
    /// permission (`u+wx`), keeping the other bits.
    ///
    /// # Errors
    /// `PermissionDenied` (for example under `uchg`), or an I/O error.
    fn add_owner_write_search(&self, dir: DirId) -> io::Result<()>;

    /// Clear `UF_IMMUTABLE` and `UF_APPEND` on the entry `name`, which must
    /// not be a symlink.
    ///
    /// # Errors
    /// `Unsupported` where no safe call exists (Linux has no such flag);
    /// `InvalidInput` for a symlink; `NotFound`; or another I/O error.
    fn clear_user_flags_at(&self, dir: DirId, name: &OsStr) -> io::Result<()>;

    /// Flush the open directory (`F_FULLFSYNC` on macOS, `fsync` on Linux;
    /// design §9.5 "The flush").
    ///
    /// # Errors
    /// The underlying I/O error.
    fn sync_dir(&self, dir: DirId) -> io::Result<()>;
}

/// The mount table (design §9.1 step 6c).
pub trait MountPort: Send + Sync {
    /// Every mount point, as absolute paths.
    ///
    /// # Errors
    /// The table cannot be read; a recursive effect then refuses with
    /// `BROT505`.
    fn mount_points(&self) -> io::Result<Vec<PathBuf>>;

    /// Whether every walked entry must carry a mount ID (Linux, where
    /// `statx` reports one); an entry without one is then refused like an
    /// unreadable mount table. Default: no.
    fn requires_mount_id(&self) -> bool {
        false
    }
}

/// How a git child is run (design §6.2 "GitCli rules").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitClass {
    /// Read-only (`GIT_OPTIONAL_LOCKS=0`, `GIT_NO_LAZY_FETCH=1`).
    Read,
    /// The completeness walk (`--local-env-vars` cleared too).
    Completeness,
    /// A ref transaction or config write.
    Write,
    /// `git worktree remove`.
    WorktreeRemove,
}

/// One git child, as core builds it; the adapter applies the §6.2 rules.
#[derive(Debug, Clone, Copy)]
pub struct GitCall<'a> {
    /// Working directory (`-C` is never used).
    pub cwd: &'a Path,
    /// Passed as `--git-dir=<dir>`, when set (never as `GIT_DIR`, which
    /// class `Completeness` removes with git's other local variables).
    pub git_dir: Option<&'a Path>,
    /// `-c key=value` options, in order.
    pub config: &'a [(&'a str, &'a str)],
    /// The arguments after `git` and the `-c` options.
    pub args: &'a [&'a str],
    /// Bytes for stdin (`update-ref --stdin`).
    pub stdin: Option<&'a [u8]>,
    /// The class of the call.
    pub class: GitClass,
}

/// How a git child ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitEnd {
    /// It exited with this status.
    Exit(i32),
    /// Its time limit passed; it was killed and reaped.
    TimedOut,
}

/// A git child's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitOutput {
    /// How it ended.
    pub end: GitEnd,
    /// Its stdout.
    pub stdout: Vec<u8>,
    /// Its stderr.
    pub stderr: Vec<u8>,
}

impl GitOutput {
    /// Exit 0 with this stdout and no stderr (for fakes and tests).
    #[must_use]
    pub fn ok(stdout: impl Into<Vec<u8>>) -> Self {
        Self {
            end: GitEnd::Exit(0),
            stdout: stdout.into(),
            stderr: Vec::new(),
        }
    }

    /// Whether it exited 0.
    #[must_use]
    pub fn success(&self) -> bool {
        self.end == GitEnd::Exit(0)
    }
}

/// Argument-level git (plan choice O1), beside the semantic [`GitPort`].
pub trait GitRunPort: Send + Sync {
    /// One git child under the "GitCli rules" of design §6.2.
    ///
    /// # Errors
    /// The child could not start, or (class `Completeness`) git's
    /// `--local-env-vars` list could not be read.
    fn run(&self, call: &GitCall<'_>) -> io::Result<GitOutput>;

    /// Create or reverify a self-contained recovery bundle in private storage.
    /// The names and original object IDs must match exactly.
    ///
    /// # Errors
    /// Fails closed on unsupported hosts, occupied destinations or incomplete copies.
    fn preserve_bundle(
        &self,
        _cwd: &Path,
        _path: &Path,
        _refs: &[(String, String)],
        _create: bool,
    ) -> io::Result<()> {
        Err(io::Error::other("independent recovery is unavailable"))
    }

    /// Whether `GIT_ALTERNATE_OBJECT_DIRECTORIES` is set for brot itself
    /// (design §6.2, the alternates test).
    fn alternates_env_set(&self) -> bool;
}

/// Why a forge effect failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForgeFailure {
    /// `gh` is not authenticated (`BROT401`).
    Unauthenticated(String),
    /// GitHub API rate limit or secondary rate limit exceeded (`BROT102`; trips
    /// the status/sweep rate-limit circuit breaker).
    RateLimited(String),
    /// A network or transport failure (`BROT102`).
    Network(String),
    /// The tool failed otherwise (`BROT103`).
    Tool(String),
}

impl ForgeFailure {
    /// The error code of design §9.1 step 10c.
    #[must_use]
    pub const fn code(&self) -> crate::ErrorCode {
        match self {
            ForgeFailure::Unauthenticated(_) => crate::ErrorCode::GhUnauthenticated,
            ForgeFailure::RateLimited(_) | ForgeFailure::Network(_) => crate::ErrorCode::Transport,
            ForgeFailure::Tool(_) => crate::ErrorCode::ExternalTool,
        }
    }

    /// Whether this failure represents a GitHub rate-limit response.
    #[must_use]
    pub const fn is_rate_limited(&self) -> bool {
        matches!(self, ForgeFailure::RateLimited(_))
    }

    /// The message.
    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            ForgeFailure::Unauthenticated(m)
            | ForgeFailure::RateLimited(m)
            | ForgeFailure::Network(m)
            | ForgeFailure::Tool(m) => m,
        }
    }
}

/// State and optional remote head branch name read from the forge (`P23`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrInfo {
    /// Whether the PR is open, merged, or closed.
    pub state: PrState,
    /// Remote head branch name (`headRefName`), when reported by the forge.
    pub head_ref: Option<String>,
}

/// One pull request associated with a branch head, read from the forge (`P30`, `P31`, `P36`).
///
/// Returned by [`ForgeEffects::prs_for_branch`] across all PR states so local-branch
/// merge checks (`P30`) can match `PrState::Merged` while remote-branch cleanup (`P31`, `P36`)
/// can distinguish `Merged`, `Closed`, and `Open` PRs and filter out cross-repository fork PRs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchPrInfo {
    /// Pull request number.
    pub number: u64,
    /// Pull request URL.
    pub url: String,
    /// Whether the PR is open, merged, or closed.
    pub state: PrState,
    /// Head commit SHA recorded on the PR (`headRefOid`).
    pub head_ref_oid: String,
    /// RFC 3339 merge timestamp (`mergedAt`), when merged.
    pub merged_at: Option<String>,
    /// Whether the PR head comes from a fork (`isCrossRepository`), when reported.
    pub is_cross_repository: Option<bool>,
    /// Login of the head repository owner (`headRepositoryOwner.login`), when reported.
    pub head_repo_owner: Option<String>,
}

impl BranchPrInfo {
    /// Whether this PR's head branch belongs to the same repository as `repo_slug`
    /// (`<owner>/<repo>`), failing closed when `isCrossRepository` is missing or
    /// `true`, or when `headRepositoryOwner` disagrees with `repo_slug` (`P36`).
    #[must_use]
    pub fn is_same_repo(&self, repo_slug: &str) -> bool {
        if self.is_cross_repository != Some(false) {
            return false;
        }
        if let Some(head_owner) = self.head_repo_owner.as_deref()
            && let Some((repo_owner, _)) = repo_slug.split_once('/')
            && !head_owner.eq_ignore_ascii_case(repo_owner)
        {
            return false;
        }
        true
    }
}

/// One pull request returned by a repository-wide batch query
/// ([`ForgeEffects::repo_prs`]), pairing [`BranchPrInfo`] with its head and
/// base branch names so `brot status` can serve many branches and PRs in one
/// repository from a single `gh pr list` subprocess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoPrEntry {
    /// Same-schema branch PR metadata.
    pub pr: BranchPrInfo,
    /// Head branch name (`headRefName`).
    pub head_ref_name: String,
    /// Base branch name (`baseRefName`).
    pub base_ref_name: String,
}

/// Result of a repository-wide pull request batch query ([`ForgeEffects::repo_prs`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoPrBatch {
    /// Pull requests returned (newest first).
    pub prs: Vec<RepoPrEntry>,
    /// `true` when the repository had at most the batch limit of PRs so `prs`
    /// is complete; `false` when truncated (callers must fall back to
    /// per-branch queries when completeness is required).
    pub complete: bool,
}

/// GitHub branch-protection and active repository-ruleset state (`P36` Rung 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BranchProtection {
    /// Classic branch protection flag from `repos/<o>/<r>/branches/<branch>`.
    pub protected: bool,
    /// Count of active repository ruleset rules targeting `<branch>` from
    /// `repos/<o>/<r>/rules/branches/<branch>`.
    pub active_rulesets: usize,
}

impl BranchProtection {
    /// Whether any GitHub protection or ruleset applies to the branch.
    #[must_use]
    pub const fn is_protected(&self) -> bool {
        self.protected || self.active_rulesets > 0
    }
}

/// The forge calls of the clean pipeline (design §9.1 "Network").
pub trait ForgeEffects: Send + Sync {
    /// The PR's state, read in stage 5 (`gh pr view <url> --json state`).
    ///
    /// # Errors
    /// As [`ForgeFailure`].
    fn pr_view(&self, url: &str) -> Result<PrState, ForgeFailure>;

    /// The PR's state and optional remote head branch name (`headRefName`),
    /// read in stage 5 for PR `close` mode (`P23`). Defaults to delegating to
    /// [`pr_view`](Self::pr_view) with `head_ref: None`.
    ///
    /// # Errors
    /// As [`ForgeFailure`].
    fn pr_info(&self, url: &str) -> Result<PrInfo, ForgeFailure> {
        Ok(PrInfo {
            state: self.pr_view(url)?,
            head_ref: None,
        })
    }

    /// Pull requests whose head branch is `branch` in GitHub repository
    /// `repo_slug` (`<owner>/<repo>`), across all states (`open`, `merged`,
    /// `closed`), newest first (`P30`, `P31`).
    ///
    /// Defaults to `Ok(Vec::new())` so existing test stubs that only implement
    /// `pr_view` and `pr_close` keep compiling.
    ///
    /// # Errors
    /// As [`ForgeFailure`].
    fn prs_for_branch(
        &self,
        _repo_slug: &str,
        _branch: &str,
    ) -> Result<Vec<BranchPrInfo>, ForgeFailure> {
        Ok(Vec::new())
    }

    /// Open pull requests targeting `base_branch` as their base in `repo_slug`
    /// (`gh pr list --repo <o/r> --base <branch> --state open`; `P36` stacked-PR check).
    ///
    /// # Errors
    /// As [`ForgeFailure`].
    fn open_prs_by_base(
        &self,
        _repo_slug: &str,
        _base_branch: &str,
    ) -> Result<Vec<BranchPrInfo>, ForgeFailure> {
        Ok(Vec::new())
    }

    /// GitHub branch-protection and active repository-ruleset state for `branch`
    /// in `repo_slug` (`P36` Rung 4). Callers must fail closed on error.
    ///
    /// # Errors
    /// As [`ForgeFailure`].
    fn branch_protection(
        &self,
        _repo_slug: &str,
        _branch: &str,
    ) -> Result<BranchProtection, ForgeFailure> {
        Ok(BranchProtection::default())
    }

    /// Optional repository-wide batch pull request query (`gh pr list --repo
    /// <o/r> --state all --limit 101`) used by `brot status` to collapse N
    /// per-branch / per-PR `gh` calls in one repository into one subprocess.
    ///
    /// Returns `None` when unsupported so callers fall back transparently to
    /// [`prs_for_branch`](Self::prs_for_branch), [`pr_info`](Self::pr_info),
    /// and [`open_prs_by_base`](Self::open_prs_by_base).
    fn repo_prs(&self, _repo_slug: &str) -> Option<Result<RepoPrBatch, ForgeFailure>> {
        None
    }

    /// Close the PR, the one network effect of step 10c (`gh pr close`, without
    /// deleting the remote head branch).
    ///
    /// # Errors
    /// As [`ForgeFailure`].
    fn pr_close(&self, url: &str) -> Result<(), ForgeFailure>;
}

/// The platform Trash (`trash` mode, macOS only; FR-DEL-12).
pub trait TrashPort: Send + Sync {
    /// Whether this platform has it; choosing `trash` elsewhere is
    /// `BROT203`.
    fn supported(&self) -> bool;

    /// Move `path` (a symlink itself, never its target) to the Trash.
    ///
    /// # Errors
    /// `Unsupported` where [`supported`](Self::supported) is false, or the
    /// failure.
    fn trash(&self, path: &Path) -> io::Result<()>;
}

/// Which advisory lock under `<db-dir>/locks/` (design §9.1 step 10a, §9.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LockName {
    /// `obj_<id>.lock`.
    Object(crate::model::ObjectId),
    /// `watch_<id>.lock`, serializing inventories for a single watch.
    Watch(u64),
    /// `areas.lock`, the area-marker lock.
    Areas,
}

impl LockName {
    /// The lock file's name.
    #[must_use]
    pub fn file_name(self) -> String {
        match self {
            LockName::Object(id) => format!("{id}.lock"),
            LockName::Watch(id) => format!("watch_{id}.lock"),
            LockName::Areas => "areas.lock".to_owned(),
        }
    }
}

/// Exclusive or shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockMode {
    /// One holder.
    Exclusive,
    /// Many holders, no exclusive one.
    Shared,
}

/// A held lock; dropping it releases the lock.
pub trait LockGuard: Send {}

/// Advisory locks held by the brot process only (no child inherits them).
pub trait LockPort: Send + Sync {
    /// `File::try_lock` (or `try_lock_shared`) on the lock file, creating
    /// it; `Ok(None)` when another holder has it.
    ///
    /// # Errors
    /// The lock file cannot be created or locked.
    fn try_lock(&self, name: LockName, mode: LockMode) -> io::Result<Option<Box<dyn LockGuard>>>;

    /// Whether another holder has the lock, for a command that only
    /// reports: the lock file is never created, and nothing stays held. A
    /// lock file that does not exist is held by nobody, because every
    /// holder creates it and no one removes it.
    ///
    /// # Errors
    /// The lock file exists and cannot be opened or tested.
    fn held_elsewhere(&self, name: LockName) -> io::Result<bool>;
}

/// A held signal deferral; dropping it ends the deferral.
pub trait SignalDeferral {}

/// SIGINT, SIGTERM and SIGHUP, as the process boundary records them (design §9.1
/// "Signals").
pub trait SignalPort: Send + Sync {
    /// The pending signal's code (`BROT901`, `BROT902` or `BROT903`), if
    /// any.
    fn pending(&self) -> Option<crate::ErrorCode>;

    /// Until the guard drops, a pending signal neither fails a commit nor
    /// ends a busy wait: the caller checks [`pending`](Self::pending) at its
    /// own points.
    fn defer(&self) -> Box<dyn SignalDeferral>;
}

/// Random tokens: `attempt_token` and the area ID (plan choice O5).
pub trait TokenPort: Send + Sync {
    /// A fresh token of 32 lowercase hexadecimal digits.
    fn token(&self) -> String;
}

/// Test boundaries of the crash tables (design §8.3); a no-op in release
/// builds.
pub trait CheckpointPort: Send + Sync {
    /// The run reached `at`.
    fn reach(&self, at: crate::clean::Checkpoint);
}

/// Cryptographic SHA-256 digest port (ADR-0001 §3.2 item 4).
///
/// Implemented in the root facade (`bitrot-sanitation`) using `sha2` so
/// `bitrot-sanitation-core` remains strictly within its 5-crate allow-list.
pub trait DigestPort: Send + Sync {
    /// Return the 32-byte SHA-256 digest of `bytes`.
    fn sha256(&self, bytes: &[u8]) -> [u8; 32];
}

/// Every port of the clean pipeline and its recovery.
#[derive(Clone, Copy)]
pub struct CleanPorts<'a> {
    /// Read-only, handle-relative filesystem calls.
    pub at: &'a dyn FsAtPort,
    /// Filesystem mutations.
    pub fs: &'a dyn FsMutPort,
    /// The mount table.
    pub mounts: &'a dyn MountPort,
    /// Argument-level git.
    pub git: &'a dyn GitRunPort,
    /// Forge effects.
    pub forge: &'a dyn ForgeEffects,
    /// The Trash.
    pub trash: &'a dyn TrashPort,
    /// Advisory locks.
    pub locks: &'a dyn LockPort,
    /// Signals.
    pub signals: &'a dyn SignalPort,
    /// Random tokens.
    pub tokens: &'a dyn TokenPort,
    /// Test boundaries.
    pub checkpoints: &'a dyn CheckpointPort,
    /// SHA-256 digest port for canonical `plan_fingerprint` hashing.
    pub digest: &'a dyn DigestPort,
    /// What the facade resolved once.
    pub env: &'a crate::clean::CleanEnv,
}
