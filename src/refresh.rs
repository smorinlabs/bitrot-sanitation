//! The detached session-start refresh (FR-STAT-6; design §5): the
//! [`RefreshPort`] `brot hook` uses.
//!
//! The hook starts `brot blocker evaluate --session ses_<n> --trigger
//! session-start` (the same binary, through [`std::env::current_exe`]) and
//! does not wait for it:
//!
//! - **Detached.** `process_group(0)` puts the child in its own process
//!   group, so a harness that waits on or signals the hook's group does not
//!   reach it. It has no terminal: stdin is the lock file below, stdout is
//!   null, and stderr is appended to `hook.log` (or null when that cannot
//!   be opened), so it writes nothing to the harness's streams.
//! - **Bounded.** Each `gh` call is bounded at 30 s (`GhCli`), and the child
//!   exits after [`REFRESH_DEADLINE`] whatever it is doing (the CLI's
//!   watchdog for `--trigger session-start`). An exit mid-write loses only
//!   the uncommitted transaction.
//! - **No pile-up.** A lock file per session,
//!   `$XDG_STATE_HOME/brot/refresh/ses_<n>.lock`, is locked with
//!   [`File::try_lock`] before the spawn. A held lock means a refresh for
//!   that session is still running, and none is started. The locked file
//!   is the child's stdin, so the child holds the lock (an `flock` belongs
//!   to the open file, which the child shares) until it exits; there is no
//!   gap between the hook's check and the child's run.

use std::fs::{self, File, OpenOptions};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use bitrot_sanitation_core::model::SessionId;
use bitrot_sanitation_core::ports::RefreshPort;
use bitrot_sanitation_core::{BrotError, ErrorCode};

/// How long the refresh child may run before its watchdog ends it.
pub const REFRESH_DEADLINE: Duration = Duration::from_secs(120);

/// Starts the refresh child (see the module docs).
#[derive(Debug, Clone)]
pub struct SpawnRefresh {
    /// The binary to run (`std::env::current_exe`).
    pub exe: PathBuf,
    /// `$XDG_STATE_HOME/brot/refresh`.
    pub lock_dir: PathBuf,
    /// `$XDG_STATE_HOME/brot/hook.log`, the child's stderr.
    pub log: PathBuf,
}

fn io(what: &str, e: &std::io::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("{what}: {}", e.kind()))
}

impl SpawnRefresh {
    fn stderr(&self) -> Stdio {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
            .map_or_else(|_| Stdio::null(), Stdio::from)
    }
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
        .stdin(Stdio::from(lock))
        .stdout(Stdio::null())
        .stderr(self.stderr());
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
