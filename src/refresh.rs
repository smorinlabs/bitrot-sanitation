//! The detached session-start refresh (FR-STAT-6; design §5): the
//! [`RefreshPort`] `brot hook` uses.
//!
//! The hook starts `brot blocker evaluate --session ses_<n> --trigger
//! session-start` (the same binary, through [`std::env::current_exe`]) and
//! does not wait for it:
//!
//! - **Detached.** `process_group(0)` puts the child in its own process
//!   group, so a harness that waits on or signals the hook's group does not
//!   reach it. It has no terminal: stdin is the lock file below, stdout and
//!   stderr are null, so it writes nothing to the harness's streams. A
//!   failure is logged to `hook.log` as its error code only
//!   ([`log_failure`]): messages can carry configuration paths, which
//!   `hook.log` never does.
//! - **Bounded.** Each `gh` call is bounded at 30 s (`GhCli`). At
//!   [`REFRESH_DEADLINE`] the child's watchdog (`main`, for `--trigger
//!   session-start`) raises its termination flag, as SIGTERM would: a `gh`
//!   call in flight is killed and nothing is written. After
//!   [`REFRESH_GRACE`] more it exits regardless; an exit mid-write loses
//!   only the uncommitted transaction.
//! - **No pile-up.** A lock file per session,
//!   `$XDG_STATE_HOME/brot/refresh/ses_<n>.lock`, is locked with
//!   [`File::try_lock`] before the spawn. A held lock means a refresh for
//!   that session is still running, and none is started. The locked file
//!   is the child's stdin, so the child holds the lock (an `flock` belongs
//!   to the open file, which the child shares) until it exits; there is no
//!   gap between the hook's check and the child's run.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bitrot_sanitation_core::model::SessionId;
use bitrot_sanitation_core::ports::{ForgePort, PrState, RefreshPort};

use crate::adapters::{Cancel, GhCli};
use bitrot_sanitation_core::{BrotError, ErrorCode};

/// How long the refresh child may run before its watchdog stops it.
pub const REFRESH_DEADLINE: Duration = Duration::from_secs(120);
/// How long the watchdog then waits for an orderly stop before exiting.
pub const REFRESH_GRACE: Duration = Duration::from_secs(5);

/// The watchdog's deadline: [`REFRESH_DEADLINE`]. Debug builds take
/// `BROT_REFRESH_TEST_DEADLINE_MS` instead, so a test can reach it.
#[must_use]
pub fn deadline() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("BROT_REFRESH_TEST_DEADLINE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    REFRESH_DEADLINE
}

/// Append `background refresh failed: <code>` to `hook.log`: the refresh
/// child's stderr is null, and only the code is logged.
pub fn log_failure(code: ErrorCode) {
    log_line(&format!("background refresh failed: {code}"));
}

/// Append one `WARN` line to `hook.log`, best-effort. `text` must hold no
/// path or payload text.
pub fn log_line(text: &str) {
    let Ok(dirs) = crate::paths::Dirs::from_process_env() else {
        return;
    };
    append_line(&dirs.hook_log(), text, jiff::Timestamp::now());
}

/// One `hook.log` line in the `tracing` format the hook's own lines use
/// (`2026-11-14T11:05:25.796015Z  WARN <text>`), written with one
/// `write_all` on an append-mode file, so it cannot interleave with a
/// concurrent appender's line.
fn append_line(path: &Path, text: &str, at: jiff::Timestamp) {
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    if let Ok(mut f) = options.open(path) {
        let line = format!("{at:.6}  WARN {text}\n");
        let _ = f.write_all(line.as_bytes());
    }
}

/// The refresh child's forge (design §5): `gh` through [`GhCli`], whose
/// call in flight is killed by a signal or by the deadline. The deadline is
/// reported as [`ForgePort::expired`], not as a cancellation, so the
/// results gathered before it are recorded; only a signal
/// ([`ForgePort::cancelled`]) discards them.
pub struct DeadlineForge {
    /// `gh`, cancelled by a signal or the deadline.
    pub inner: GhCli,
    /// Whether a SIGINT or SIGTERM is pending.
    pub signalled: Cancel,
    /// Set by the watchdog at the deadline.
    pub expired: Arc<AtomicBool>,
}

impl ForgePort for DeadlineForge {
    fn pr_state(&self, url: &str) -> std::io::Result<PrState> {
        self.inner.pr_state(url)
    }

    fn cancelled(&self) -> bool {
        (self.signalled)()
    }

    fn expired(&self) -> bool {
        self.expired.load(Ordering::SeqCst)
    }
}

/// Starts the refresh child (see the module docs).
#[derive(Debug, Clone)]
pub struct SpawnRefresh {
    /// The binary to run (`std::env::current_exe`).
    pub exe: PathBuf,
    /// `$XDG_STATE_HOME/brot/refresh`.
    pub lock_dir: PathBuf,
}

fn io(what: &str, e: &std::io::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("{what}: {}", e.kind()))
}

impl RefreshPort for SpawnRefresh {
    fn start(&self, session: SessionId) -> Result<bool, BrotError> {
        fs::create_dir_all(&self.lock_dir).map_err(|e| io("creating the refresh lock dir", &e))?;
        let lock: File = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.lock_dir.join(format!("{session}.lock")))
            .map_err(|e| io("opening the refresh lock", &e))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(io("locking the refresh lock", &e));
            }
        }
        let mut cmd = Command::new(&self.exe);
        cmd.args([
            "blocker",
            "evaluate",
            "--session",
            &session.to_string(),
            "--trigger",
            "session-start",
        ])
        // A neutral directory: the child reads no project configuration
        // from wherever the harness ran the hook (review X1). Nothing the
        // refresh reads depends on a project file: `evaluate.triggers` may
        // not be set there (design §13).
        .current_dir("/")
        .stdin(Stdio::from(lock))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        // The child is never waited for: the hook exits right after, and
        // the child is re-parented.
        cmd.spawn()
            .map(drop)
            .map_err(|e| io("starting the refresh", &e))?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_line_is_one_write_in_the_tracing_format() {
        let dir = std::env::temp_dir().join(format!("brot-refresh-log-{}", std::process::id()));
        let path = dir.join("hook.log");
        let at: jiff::Timestamp = "2026-11-14T11:05:25.796015Z".parse().unwrap_or_default();
        append_line(&path, "background refresh failed: BROT202", at);
        append_line(&path, "second", at);
        let text = fs::read_to_string(&path).unwrap_or_default();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(
            text,
            "2026-11-14T11:05:25.796015Z  WARN background refresh failed: BROT202\n\
             2026-11-14T11:05:25.796015Z  WARN second\n"
        );
    }
}
