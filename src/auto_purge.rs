//! Opportunistic detached quarantine auto-purge runner (design §5, §9.5; P29).
//!
//! Mirrors [`crate::refresh`]'s detached-child + `flock` + `process_group(0)`
//! + watchdog pattern:
//!
//! - **Detached.** `process_group(0)` puts the child in its own process group
//!   with `current_dir("/")` (so no project `.brot/brot_config.toml` is read),
//!   locked `stdin` holding `<db-dir>/locks/auto-purge.lock`, and null
//!   `stdout`/`stderr`.
//! - **No pile-up.** Non-blocking [`File::try_lock`] on
//!   `<db-dir>/locks/auto-purge.lock` before spawning; if held, another
//!   background purge is already running and this call returns immediately.
//!   Because the locked file becomes the child's `stdin`, the child holds the
//!   `flock` until it exits with zero gap.
//! - **Recursion-safe.** Sets `BROT_AUTO_PURGE_CHILD=1`; when set, the child
//!   never spawns another auto-purge, never creates a missing database
//!   ([`child_may_run`]), runs under a bounded watchdog ([`AUTO_PURGE_DEADLINE`]),
//!   and logs failure codes only (never paths) to `$XDG_STATE_HOME/brot/auto-purge.log`.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use bitrot_sanitation_core::{BrotError, ErrorCode};

/// How long the detached auto-purge child may run before its watchdog stops it.
pub const AUTO_PURGE_DEADLINE: Duration = Duration::from_secs(120);
/// How long the watchdog then waits for an orderly stop between rows before exiting.
pub const AUTO_PURGE_GRACE: Duration = Duration::from_secs(5);

/// Recursion-guard environment variable set on the detached auto-purge child.
pub const CHILD_MARKER: &str = "BROT_AUTO_PURGE_CHILD";

/// Session environment variables stripped from the background child so it
/// never creates or revives an agent session row while purging.
const SESSION_VARS: &[&str] = &[
    "BROT_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CODEX_THREAD_ID",
    "MUSE_SESSION_ID",
    "OPENCODE_SESSION_ID",
    "ANTIGRAVITY_CONVERSATION_ID",
    "BORG1_SESSION_ID",
    "PI_SESSION_ID",
    "DSH_SESSION_ID",
];

/// Whether this process is a detached background auto-purge child.
#[must_use]
pub fn is_child() -> bool {
    std::env::var_os(CHILD_MARKER).is_some_and(|v| v == "1")
}

/// The watchdog's deadline: [`AUTO_PURGE_DEADLINE`]. Debug builds accept
/// `BROT_AUTO_PURGE_TEST_DEADLINE_MS` so tests can exercise the deadline.
#[must_use]
pub fn deadline() -> Duration {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("BROT_AUTO_PURGE_TEST_DEADLINE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    AUTO_PURGE_DEADLINE
}

/// Append `background auto-purge failed: <code>` to `auto-purge.log`. Only the
/// error code is logged (never paths or messages).
pub fn log_failure(code: ErrorCode) {
    log_line(&format!("background auto-purge failed: {code}"));
}

/// Append one `WARN` line to `$XDG_STATE_HOME/brot/auto-purge.log`, best-effort,
/// only when [`is_child`] is true. `text` must contain no paths or payload text.
pub fn log_line(text: &str) {
    if !is_child() {
        return;
    }
    let Ok(dirs) = crate::paths::Dirs::from_process_env() else {
        return;
    };
    append_line(&dirs.auto_purge_log(), text, jiff::Timestamp::now());
}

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

/// Run first when [`is_child`] is true: never create a missing database.
#[must_use]
pub fn child_may_run() -> bool {
    let path = crate::paths::Dirs::from_process_env()
        .ok()
        .map(|dirs| crate::database_path(&dirs, std::env::var_os("BROT_DB")));
    if path.as_ref().is_some_and(|p| p.is_file()) {
        return true;
    }
    log_line("background auto-purge skipped: no database at the target path");
    false
}

/// `<db-dir>/locks/auto-purge.lock` for `db_path`.
#[must_use]
pub fn lock_path(db_path: &Path) -> PathBuf {
    let dir = crate::paths::db_dir(db_path)
        .unwrap_or_else(|_| db_path.parent().unwrap_or(Path::new(".")).to_path_buf());
    dir.join("locks").join("auto-purge.lock")
}

fn child_env(
    db_path: &Path,
    cwd: Option<&Path>,
    explicit_config: Option<&Path>,
) -> Vec<(&'static str, PathBuf)> {
    let absolute = |p: PathBuf| match cwd {
        Some(d) if p.is_relative() => d.join(p),
        _ => p,
    };
    let set = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    let mut out = Vec::new();
    if let Some(home) = set("HOME").map(PathBuf::from).filter(|p| p.is_relative()) {
        out.push(("HOME", absolute(home)));
    }
    out.push(("BROT_DB", absolute(db_path.to_path_buf())));
    if let Some(cfg) = explicit_config {
        out.push(("BROT_CONFIG", absolute(cfg.to_path_buf())));
    }
    out
}

fn io(what: &str, e: &std::io::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("{what}: {}", e.kind()))
}

/// Try to spawn a detached `brot quarantine purge --yes` child for `db_path`.
///
/// Returns `Ok(true)` if a child was spawned, `Ok(false)` if suppressed by a
/// recursion guard or because `<db-dir>/locks/auto-purge.lock` is already held.
///
/// # Errors
/// I/O error opening/locking the lock file or spawning `current_exe`.
pub fn spawn(db_path: &Path, explicit_config: Option<&Path>) -> Result<bool, BrotError> {
    if is_child() || crate::reconcile::is_child() || crate::refresh::started_by_hook() {
        return Ok(false);
    }
    let path = lock_path(db_path);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| io("creating the auto-purge lock dir", &e))?;
    }
    let lock: File = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| io("opening the auto-purge lock", &e))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(io("locking the auto-purge lock", &e));
        }
    }
    let exe = std::env::current_exe().map_err(|e| io("finding brot executable", &e))?;
    let mut cmd = Command::new(exe);
    cmd.args(["quarantine", "purge", "--yes"])
        .current_dir("/")
        .env_remove("BROT_CONFIG")
        .env(CHILD_MARKER, "1")
        .envs(child_env(
            db_path,
            std::env::current_dir().ok().as_deref(),
            explicit_config,
        ))
        .stdin(Stdio::from(lock))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for var in SESSION_VARS {
        cmd.env_remove(var);
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    cmd.spawn()
        .map(drop)
        .map_err(|e| io("starting background auto-purge", &e))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_purge_log_line_is_one_write_with_code_only() {
        let dir = std::env::temp_dir().join(format!("brot-autopurge-log-{}", std::process::id()));
        let path = dir.join("auto-purge.log");
        let at: jiff::Timestamp = "2026-12-17T10:00:00.123456Z".parse().unwrap_or_default();
        append_line(&path, "background auto-purge failed: BROT203", at);
        let text = fs::read_to_string(&path).unwrap_or_default();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(
            text,
            "2026-12-17T10:00:00.123456Z  WARN background auto-purge failed: BROT203\n"
        );
    }
}
