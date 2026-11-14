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

/// The code forge (design §1.2): network calls, reachable only from
/// `evaluate` (contract C2).
pub trait ForgePort: Send + Sync {
    /// The state of the PR at the canonical `url`.
    ///
    /// # Errors
    /// The forge tool is missing, not authenticated, or failed.
    fn pr_state(&self, url: &str) -> io::Result<PrState>;

    /// Whether the user asked to stop (SIGINT or SIGTERM): evaluation
    /// checks it between blockers and then writes nothing.
    fn cancelled(&self) -> bool {
        false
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

/// Reads a harness's own configuration for the brot hook (design §10.5;
/// FR-HOOK-9, 17). Read-only: an adapter opens only the files design §10.5
/// names, writes, creates and repairs nothing, and runs no harness.
/// Infallible: a file it cannot read or understand gives
/// [`Declaration::Unknown`](crate::harness_config::Declaration::Unknown)
/// with a fixed reason that never quotes the file.
pub trait HarnessConfigPort: Send + Sync {
    /// What `harness`'s configuration says about the brot hook.
    fn hook_config(&self, harness: crate::model::Harness) -> crate::harness_config::HookConfig;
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
}
