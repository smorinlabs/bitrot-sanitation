//! The `brot hook <harness> <event>` process boundary (design §10.1, §5,
//! §14; FR-HOOK-1, 8).
//!
//! `main` routes here before anything a normal command does (argument
//! parsing, context resolution, configuration, the stderr logger), so none
//! of those can fail a hook. Every path returns exit status 0:
//!
//! - The panic hook is replaced, so a panic prints nothing; it is caught,
//!   logged, and written to `crash.jsonl`.
//! - Nothing is written to stderr. `tracing` writes to `hook.log`
//!   (`$XDG_STATE_HOME/brot/hook.log`), a plain append-only file; when it
//!   cannot be opened, log lines are dropped.
//! - stdin is read only for an event the adapter handles and only when it
//!   is not a terminal, and at most [`MAX_PAYLOAD`] + 1 bytes are kept.
//! - One deadline, [`HOOK_DEADLINE`], bounds the whole of hook mode: a
//!   watchdog thread logs one line and exits 0 when it expires, so a
//!   payload pipe the plugin never closes cannot hang the harness.
//! - `hook.log` is capped at [`LOG_CAP`] bytes: past it, the file becomes
//!   the one rotated copy `hook.log.1`, replacing the previous one.
//! - The database is opened with [`SqliteStore::open_unmigrated`] and the
//!   250 ms hook busy wait: a missing database is not created, a schema
//!   behind is not migrated, and the WAL mode is not converted. The event
//!   is then parsed and logged but not recorded.
//! - Signals keep their default disposition: a harness that kills a slow
//!   hook ends it, which loses at most one event.
//! - Log lines carry the harness, event, outcome, and reason, never payload
//!   or command text.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bitrot_sanitation_core::config::{Config, RecognizeConfig, Trigger};
use bitrot_sanitation_core::hook::dispatch::{HookReport, HookRequest, RecordOnly, handle};
use bitrot_sanitation_core::hook::output::render;
use bitrot_sanitation_core::hook::{HookEnv, MAX_NAME, MAX_PAYLOAD, bounded};
use bitrot_sanitation_core::model::{Harness, HookOutcome, SessionId, format_ts};
use bitrot_sanitation_core::ports::{Ports, RefreshPort};
use bitrot_sanitation_core::service::Services;
use bitrot_sanitation_core::service::hook::{HookHandler, HookPorts};
use bitrot_sanitation_core::types::builtin_registry;
use bitrot_sanitation_core::{BrotError, ErrorCode};

use crate::adapters::{
    HarnessRecords, HookGit, SystemClock, SystemFs, SystemLiveness, SystemProcesses, host_facts,
};
use crate::paths::Dirs;
use crate::refresh::SpawnRefresh;
use crate::sqlite::{SqliteStore, Unmigrated};
use crate::{BUILD_INFO, config, crash, database_path, logging};

/// The hook process's busy wait (design §5).
pub const HOOK_BUSY_TIMEOUT: Duration = Duration::from_millis(250);

/// The deadline for one whole hook run (E1): 1 s, the design's budget for
/// the slowest hook paths (§10.1: `session-start` and `session-end` under
/// 1 s). A normal run is far inside it (the 250 ms busy wait plus a
/// measured `session-start` p95 of 8 ms), so the watchdog fires only on a
/// run already over budget, such as a payload pipe left open, and the
/// harness never waits more than about a second.
pub const HOOK_DEADLINE: Duration = Duration::from_millis(1000);

/// The size past which `hook.log` is rotated to `hook.log.1` (E6): 1 MiB,
/// several thousand failure lines.
pub const LOG_CAP: u64 = 1024 * 1024;

/// Held while stdout is written, so the watchdog never exits halfway
/// through the harness's output.
static OUTPUT: Mutex<()> = Mutex::new(());

/// Whether `args` is a hook invocation: `hook` is the first argument and no
/// help was asked for (`brot hook --help` goes to the normal help).
#[must_use]
pub fn is_invocation(args: &[OsString]) -> bool {
    args.get(1).is_some_and(|a| a == "hook")
        && !args.iter().skip(2).any(|a| a == "-h" || a == "--help")
}

/// Run one hook. Always exits 0: everything, including log setup and the
/// panic report, runs inside one outer `catch_unwind` whose result is
/// discarded.
#[must_use = "main must return this exit code"]
pub fn run(args: &[OsString]) -> ExitCode {
    panic::set_hook(Box::new(|_| {}));
    let _ = panic::catch_unwind(AssertUnwindSafe(|| guarded(args)));
    ExitCode::SUCCESS
}

fn guarded(args: &[OsString]) {
    let dirs = Dirs::from_process_env().ok();
    install_log(dirs.as_ref().map(Dirs::hook_log));
    start_watchdog(HOOK_DEADLINE);
    let arg = |i: usize| args.get(i).map(|a| bounded(&a.to_string_lossy(), MAX_NAME));
    let (harness, event) = (arg(2), arg(3));
    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
        body(harness.as_deref(), event.as_deref(), dirs.as_ref());
    }));
    if let Err(payload) = outcome {
        let cause = payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".to_owned());
        tracing::error!(
            harness = harness.as_deref().unwrap_or("-"),
            event = event.as_deref().unwrap_or("-"),
            "panic caught at the hook boundary: {cause}"
        );
        if let Some(d) = &dirs {
            crash::record(
                &d.crash_log(),
                BUILD_INFO.version,
                BUILD_INFO.commit,
                &[cause],
            );
        }
    }
}

fn body(harness: Option<&str>, event: Option<&str>, dirs: Option<&Dirs>) {
    let Some(name) = harness else {
        tracing::warn!("no harness given; nothing recorded");
        return;
    };
    let harness = match name.parse::<Harness>() {
        Ok(h) if h != Harness::Other => h,
        _ => {
            tracing::warn!(harness = name, "unknown harness; nothing recorded");
            return;
        }
    };
    let Some(event) = event else {
        tracing::warn!(harness = name, "no event given; nothing recorded");
        return;
    };
    // An event no adapter handles never reads stdin (E1).
    let payload = if bitrot_sanitation_core::hook::reads_payload(harness, event) {
        read_stdin()
    } else {
        Vec::new()
    };
    #[cfg(debug_assertions)]
    if std::env::var_os("BROT_HOOK_TEST_PANIC").is_some() {
        panic!("injected test panic (BROT_HOOK_TEST_PANIC, debug builds only)");
    }
    let env = HookEnv {
        muse_session_id: var("MUSE_SESSION_ID"),
    };
    let (store, store_problem) = match open_store(dirs) {
        Ok(s) => (Some(s), None),
        Err(p) => (None, Some(p)),
    };
    let req = HookRequest {
        harness,
        event,
        payload: &payload,
        env: &env,
        plugin_version: plugin_version(),
        received_at: format_ts(jiff::Timestamp::now()),
    };
    let report = match &store {
        Some(store) => dispatch(store, dirs, &req),
        // No usable database: the event is parsed and logged only.
        None => handle(None, &RecordOnly, &req),
    };
    if report.needs_log() {
        log_report(harness, event, &report, store_problem.as_deref());
    } else if report.ignored.is_some() {
        // Its `ignored` row already exists (E6).
        tracing::debug!(harness = harness.as_str(), event, "ignored");
    }
    if let Some(text) = render(harness, event, &report.output) {
        // A closed stdout loses the context, never the exit status.
        let _held = OUTPUT.lock();
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{text}").and_then(|()| out.flush());
    }
}

/// Run the hook dispatcher (design §10.3) against `store` with the
/// production adapters.
fn dispatch(store: &SqliteStore, dirs: Option<&Dirs>, req: &HookRequest<'_>) -> HookReport {
    let types = builtin_registry();
    let host = host_facts(BUILD_INFO.version);
    let git = HookGit::default();
    let home = etcetera::home_dir().ok();
    let records = HarnessRecords {
        opencode_db: std::env::var_os("OPENCODE_DB")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                // `Dirs::data_dir` is brot's own; OpenCode's sits beside it.
                etcetera::base_strategy::choose_base_strategy()
                    .ok()
                    .map(|s| etcetera::BaseStrategy::data_dir(&s).join("opencode/opencode.db"))
            }),
    };
    let recognize = |cwd: Option<&Path>| -> Result<RecognizeConfig, BrotError> {
        recognize_config(dirs, cwd).map(|c| c.recognize)
    };
    // Read only at a session start. An unreadable configuration turns the
    // refresh off: no network call the configuration did not ask for.
    let session_start_trigger = |cwd: Option<&Path>| -> bool {
        match recognize_config(dirs, cwd) {
            Ok(c) => c.triggers_on(Trigger::SessionStart),
            Err(e) => {
                tracing::warn!(
                    "{}: the configuration could not be read; no background refresh",
                    e.code
                );
                false
            }
        }
    };
    let refresh = LoggedRefresh(dirs.and_then(|d| {
        Some(SpawnRefresh {
            exe: std::env::current_exe().ok()?,
            lock_dir: d.state_dir().join("refresh"),
        })
    }));
    let handler = HookHandler {
        svc: Services {
            store,
            types: &types,
            ports: Ports {
                fs: &SystemFs,
                git: &git,
            },
            clock: &SystemClock,
            host: &host,
        },
        ports: HookPorts {
            processes: &SystemProcesses,
            liveness: &SystemLiveness,
            records: &records,
        },
        event_name: req.event,
        home: home.as_deref(),
        git_env: [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_COMMON_DIR",
            "GIT_NAMESPACE",
        ]
        .iter()
        .any(|v| std::env::var_os(v).is_some_and(|x| !x.is_empty())),
        recognize: &recognize,
        session_start_trigger: &session_start_trigger,
        refresh: &refresh,
    };
    handle(Some(store), &handler, req)
}

/// The layered configuration (design §13) for the event's directory.
fn recognize_config(dirs: Option<&Dirs>, cwd: Option<&Path>) -> Result<Config, BrotError> {
    let dirs = dirs.ok_or_else(|| BrotError::new(ErrorCode::Io, "no home directory"))?;
    let explicit = std::env::var_os("BROT_CONFIG")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let system = config::system_files(std::env::var_os("XDG_CONFIG_DIRS"));
    config::load(dirs, &system, explicit.as_deref(), cwd)
}

/// [`SpawnRefresh`] that logs why a refresh did not start to `hook.log`
/// (the dispatcher's `after_commit` cannot fail), with no path in the line.
struct LoggedRefresh(Option<SpawnRefresh>);

impl RefreshPort for LoggedRefresh {
    fn start(&self, session: SessionId) -> Result<bool, BrotError> {
        let Some(inner) = &self.0 else {
            tracing::warn!("no state directory or executable; no background refresh");
            return Ok(false);
        };
        let result = inner.start(session);
        match &result {
            Ok(true) => tracing::info!("background refresh started for {session}"),
            Ok(false) => {
                tracing::info!("a background refresh for {session} is still running; none started");
            }
            Err(e) => tracing::warn!("{}: {}; no background refresh", e.code, e.message),
        }
        result
    }
}

fn log_report(harness: Harness, event: &str, report: &HookReport, store_problem: Option<&str>) {
    let mut why: Vec<String> = Vec::new();
    if let Some(r) = &report.ignored {
        why.push(format!("ignored: {}", ignore_label(r)));
    }
    if let Some(p) = &report.problem {
        why.push(p.clone());
    }
    if let Some(p) = store_problem {
        why.push(format!("not recorded: {p}"));
    }
    let why = why.join("; ");
    let (harness, outcome) = (harness.as_str(), report.outcome.as_str());
    // An error is logged at `error`, so `BROT_LOG_LEVEL=error` keeps it.
    if report.outcome == HookOutcome::Error {
        tracing::error!(harness, event, outcome, "{why}");
    } else {
        tracing::warn!(harness, event, outcome, "{why}");
    }
}

fn ignore_label(r: &bitrot_sanitation_core::hook::IgnoreReason) -> String {
    serde_json::to_value(r)
        .ok()
        .and_then(|v| v["reason"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "ignored".to_owned())
}

fn var(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

/// At most [`MAX_PAYLOAD`] + 1 bytes of stdin; nothing from a terminal.
/// The rest of an oversized payload is drained, so the harness's write
/// does not fail on a closed pipe.
fn read_stdin() -> Vec<u8> {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    let mut lock = stdin.lock();
    let limit = u64::try_from(MAX_PAYLOAD).unwrap_or(u64::MAX) + 1;
    let _ = (&mut lock).take(limit).read_to_end(&mut buf);
    if buf.len() > MAX_PAYLOAD {
        let _ = io::copy(&mut lock, &mut io::sink());
    }
    buf
}

fn open_store(dirs: Option<&Dirs>) -> Result<SqliteStore, String> {
    let dirs = dirs.ok_or_else(|| "no home directory".to_owned())?;
    let path = database_path(dirs, std::env::var_os("BROT_DB"));
    match SqliteStore::open_unmigrated(&path, HOOK_BUSY_TIMEOUT, Arc::new(|| false)) {
        Ok(Unmigrated::Current(s)) => Ok(s),
        // No path: `hook.log` never holds one (E6).
        Ok(Unmigrated::Missing) => Err("no database; a hook never creates one".to_owned()),
        Ok(Unmigrated::Behind(v)) => Err(format!(
            "database schema v{v} is behind; a hook never migrates (run 'brot doctor --fix')"
        )),
        Err(e) => Err(format!("{}: {}", e.code, e.message)),
    }
}

/// The installed plugin's version (design §15 DEP-03): the manifest under
/// the plugin root the harness exports to plugin hooks. Best-effort: any
/// failure gives `None`.
fn plugin_version() -> Option<String> {
    const ROOTS: [&str; 3] = ["MUSE_PLUGIN_ROOT", "CLAUDE_PLUGIN_ROOT", "PLUGIN_ROOT"];
    const MANIFESTS: [&str; 3] = [
        ".claude-plugin/plugin.json",
        ".muse-plugin/plugin.json",
        ".codex-plugin/plugin.json",
    ];
    ROOTS.iter().filter_map(|k| var(k)).find_map(|root| {
        MANIFESTS
            .iter()
            .find_map(|m| manifest_version(&Path::new(&root).join(m)))
    })
}

fn manifest_version(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut text = String::new();
    file.take(64 * 1024).read_to_string(&mut text).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    v["version"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| bounded(s, MAX_NAME))
}

/// Install the `hook.log` subscriber (design §14): the same level ladder as
/// stderr logging (`BROT_LOG_LEVEL`, default `warn`), no ANSI colors.
fn install_log(path: Option<PathBuf>) {
    let file = path.and_then(|p| {
        rotate(&p);
        open_log(&p).ok()
    });
    let env = std::env::var("BROT_LOG_LEVEL").ok();
    let filter = tracing_subscriber::EnvFilter::try_new(logging::directive(None, env.as_deref()))
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_target(false)
        // A failed write (a full disk, a file-size limit) must not fall
        // back to stderr (E2).
        .log_internal_errors(false);
    let _ = match file {
        Some(f) => builder.with_writer(Mutex::new(f)).try_init(),
        None => builder.with_writer(io::sink).try_init(),
    };
}

/// End the process with status 0 once `deadline` passes, after one log
/// line. Nothing is printed; an uncommitted write rolls back.
fn start_watchdog(deadline: Duration) {
    let _ = std::thread::Builder::new()
        .name("hook-deadline".to_owned())
        .spawn(move || {
            std::thread::sleep(deadline);
            let _held = OUTPUT.lock();
            tracing::error!(
                "the hook deadline of {} ms passed; exiting 0 (was stdin left open?)",
                deadline.as_millis()
            );
            std::process::exit(0);
        });
}

/// Rotate `hook.log` to `hook.log.1` once it is over [`LOG_CAP`]. Only one
/// hook rotates at a time (an advisory lock on `hook.log.lock`, never
/// waited for), and the size is checked again under the lock, so
/// concurrent hooks rotate once. A hook that opened the file before the
/// rename keeps writing into `hook.log.1`, so no line is lost. Any failure
/// skips the rotation.
fn rotate(path: &Path) {
    let over = |p: &Path| fs::metadata(p).is_ok_and(|m| m.len() > LOG_CAP);
    if !over(path) {
        return;
    }
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let Ok(lock) = options.open(path.with_extension("log.lock")) else {
        return;
    };
    if lock.try_lock().is_ok() && over(path) {
        let _ = fs::rename(path, path.with_extension("log.1"));
    }
}

fn open_log(path: &Path) -> io::Result<File> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn only_a_leading_hook_without_help_is_a_hook() {
        assert!(is_invocation(&args(&["brot", "hook", "claude-code", "x"])));
        assert!(is_invocation(&args(&["brot", "hook"])));
        assert!(!is_invocation(&args(&["brot", "hook", "--help"])));
        assert!(!is_invocation(&args(&["brot", "-q", "hook", "a", "b"])));
        assert!(!is_invocation(&args(&["brot", "help", "hook"])));
        assert!(!is_invocation(&args(&["brot"])));
    }
}
