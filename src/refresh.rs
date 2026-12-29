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
//! - **No pile-up (namespaced per database).** A lock file per `(db, session)`,
//!   `$XDG_STATE_HOME/brot/refresh/<db-hash>-ses_<n>.lock`, is locked with
//!   [`File::try_lock`] before the spawn, where `<db-hash>` is derived from
//!   the canonical database path so distinct databases sharing one
//!   `$XDG_STATE_HOME` never collide on bare numeric session IDs. A held lock
//!   means a refresh for that session in that database is still running, and
//!   none is started. The locked file is the child's stdin, so the child holds
//!   the lock (an `flock` belongs to the open file, which the child shares)
//!   until it exits; there is no gap between the hook's check and the child's
//!   run.

use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bitrot_sanitation_core::harness_spec::HARNESS_SPECS;
use bitrot_sanitation_core::model::SessionId;
use bitrot_sanitation_core::ports::{ForgePort, PrObservation, PrState, RefreshPort};
use sha2::{Digest, Sha256};

use crate::adapters::GhCli;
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

/// The variable the hook sets for the refresh child (`1`), so the child
/// knows a hook started it. A run by hand does not have it and writes
/// nothing to `hook.log`.
pub const CHILD_MARKER: &str = "BROT_HOOK_REFRESH";

/// Whether a hook started this process ([`CHILD_MARKER`] is `1`).
#[must_use]
pub fn started_by_hook() -> bool {
    std::env::var_os(CHILD_MARKER).is_some_and(|v| v == "1")
}

/// Append one `WARN` line to `hook.log`, best-effort, when a hook started
/// this process ([`started_by_hook`]); a run by hand writes nothing there
/// and creates no state directory. `text` must hold no path or payload
/// text.
pub fn log_line(text: &str) {
    if !started_by_hook() {
        return;
    }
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
    /// The pending SIGINT, SIGTERM or SIGHUP, as its code.
    pub signalled: crate::command::SignalCode,
    /// Set by the watchdog at the deadline.
    pub expired: Arc<AtomicBool>,
}

impl ForgePort for DeadlineForge {
    fn pr_state(&self, url: &str) -> std::io::Result<PrState> {
        self.inner.pr_state(url)
    }

    fn pr_observation(&self, url: &str) -> std::io::Result<PrObservation> {
        self.inner.pr_observation(url)
    }

    fn cancelled(&self) -> bool {
        (self.signalled)().is_some()
    }

    fn signal(&self) -> Option<bitrot_sanitation_core::ErrorCode> {
        (self.signalled)()
    }

    fn expired(&self) -> bool {
        self.expired.load(Ordering::SeqCst)
    }
}

/// The path-valued settings the child reads, made absolute exactly as the
/// hook resolved them (review X5): the child runs in `/`, so a relative
/// value would name another file there.
///
/// - `BROT_DB`: always set, to the database path the hook used
///   (`BROT_DB`, else `$XDG_DATA_HOME/brot/brot.db`).
/// - `BROT_CONFIG`: `config`, the absolute path of the file the hook read
///   for `BROT_CONFIG` (P08-T01: the hook reads a relative one against the
///   payload's `cwd`, not its own directory); the caller removes the
///   variable when it is `None`.
/// - `HOME`: when relative, since every default directory derives from it.
///   (`XDG_*` values that are relative are ignored by both processes, so
///   they need nothing.)
///
/// A relative value with no readable working directory is passed on
/// unchanged; the child then refuses on a missing database.
fn child_env(
    cwd: Option<&Path>,
    db_path: &Path,
    config: Option<&Path>,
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
    if let Some(cfg) = config {
        out.push(("BROT_CONFIG", absolute(cfg.to_path_buf())));
    }
    out
}

/// Canonicalize `db_path` for stable refresh-lock namespacing across relative
/// and symlinked spellings of the same database file.
fn canonical_db_identity_path(db_path: &Path) -> PathBuf {
    if let Ok(real) = fs::canonicalize(db_path) {
        return real;
    }
    let abs = if db_path.is_relative() {
        std::env::current_dir()
            .map(|cwd| cwd.join(db_path))
            .unwrap_or_else(|_| db_path.to_path_buf())
    } else {
        db_path.to_path_buf()
    };
    if let (Some(parent), Some(name)) = (abs.parent(), abs.file_name())
        && let Ok(real_parent) = fs::canonicalize(parent)
    {
        return real_parent.join(name);
    }
    abs
}

/// 32-char lowercase hex prefix (128 bits) of SHA-256 over the canonical
/// database path, used to namespace refresh locks across distinct databases.
#[must_use]
pub fn db_namespace(db_path: &Path) -> String {
    let canonical = canonical_db_identity_path(db_path);
    #[cfg(unix)]
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(canonical.as_os_str());
    #[cfg(not(unix))]
    let utf8 = canonical.to_string_lossy();
    #[cfg(not(unix))]
    let bytes = utf8.as_bytes();
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(32);
    for b in &digest[..16] {
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Namespaced refresh lock path `<lock_dir>/<db_namespace>-<session>.lock`.
#[must_use]
pub fn lock_path(lock_dir: &Path, db_path: &Path, session: SessionId) -> PathBuf {
    lock_dir.join(format!("{}-{session}.lock", db_namespace(db_path)))
}

/// Run first for `--trigger session-start`: whether it may go on. It never
/// creates a database (review X5). The guard is on the database path the
/// command would open (P08-T02): `BROT_DB`, which the hook always sets for
/// its child, else the default `$XDG_DATA_HOME/brot/brot.db`, so a run by
/// hand without `BROT_DB` evaluates the default database. When no file is
/// there it logs that to `hook.log` (without the path; only when a hook
/// started it), says so on stderr
/// (the child's is null), and the caller exits 0, as report-only `doctor`
/// does for a missing database, without opening anything.
#[must_use]
pub fn child_may_run() -> bool {
    let path = crate::paths::Dirs::from_process_env()
        .ok()
        .map(|dirs| crate::database_path(&dirs, std::env::var_os("BROT_DB")));
    if path.as_ref().is_some_and(|p| p.is_file()) {
        return true;
    }
    log_line("background refresh skipped: no database at the path the hook used");
    let shown = path.map(|p| p.display().to_string()).unwrap_or_default();
    // A broken stderr changes nothing.
    let _ = bitrot_sanitation_cli::write_warning(
        &mut std::io::stderr().lock(),
        &format!("no database at {shown}; nothing evaluated, and none created"),
    );
    false
}

/// Starts the refresh child (see the module docs).
#[derive(Debug, Clone)]
pub struct SpawnRefresh {
    /// The binary to run (`std::env::current_exe`).
    pub exe: PathBuf,
    /// `$XDG_STATE_HOME/brot/refresh`.
    pub lock_dir: PathBuf,
    /// Database path used to namespace the refresh lock and populate child `BROT_DB`.
    pub db_path: PathBuf,
    /// The configuration file the hook read for `BROT_CONFIG`, absolute;
    /// `None` when it read none (the child then gets no `BROT_CONFIG`).
    pub config: Option<PathBuf>,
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
            .open(lock_path(&self.lock_dir, &self.db_path, session))
            .map_err(|e| io("opening the refresh lock", &e))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
            Err(std::fs::TryLockError::Error(e)) => {
                return Err(io("locking the refresh lock", &e));
            }
        }
        let mut cmd = Command::new(&self.exe);
        // The hook resolved the event session. The launching shell may
        // still describe its parent, so pass only the event's --session
        // to this child. Ordinary CLI invocations keep the selector guard.
        cmd.env_remove("BROT_SESSION");
        for spec in HARNESS_SPECS {
            cmd.env_remove(spec.session_env_var);
        }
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
        .env_remove("BROT_CONFIG")
        .env(CHILD_MARKER, "1")
        .envs(child_env(
            std::env::current_dir().ok().as_deref(),
            &self.db_path,
            self.config.as_deref(),
        ))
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

    #[test]
    fn refresh_lock_path_is_namespaced_by_canonical_db_path() {
        let base = std::env::temp_dir().join(format!(
            "brot-refresh-ns-{}-{}",
            std::process::id(),
            jiff::Timestamp::now().as_nanosecond()
        ));
        let db_a = base.join("a/brot.db");
        let db_b = base.join("b/brot.db");
        fs::create_dir_all(db_a.parent().unwrap()).unwrap();
        fs::create_dir_all(db_b.parent().unwrap()).unwrap();
        fs::write(&db_a, b"").unwrap();
        fs::write(&db_b, b"").unwrap();
        let link_a = base.join("link-a.db");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&db_a, &link_a).unwrap();

        let lock_dir = base.join("refresh");
        let lock_a = lock_path(&lock_dir, &db_a, SessionId(1));
        let lock_b = lock_path(&lock_dir, &db_b, SessionId(1));
        assert_ne!(lock_a, lock_b, "distinct DBs must have distinct locks");
        assert_ne!(
            lock_a.file_name().unwrap().to_str().unwrap(),
            "ses_1.lock",
            "lock must not use bare session ID"
        );
        assert!(
            lock_a
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with("-ses_1.lock")
        );
        #[cfg(unix)]
        assert_eq!(
            lock_a,
            lock_path(&lock_dir, &link_a, SessionId(1)),
            "symlink to same DB must share exact same refresh lock"
        );
        let _ = fs::remove_dir_all(&base);
    }
}
