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
//! - Log lines carry an error code and fixed text, plus the harness, event
//!   and outcome; never an error's own message (which can hold a path),
//!   never payload or command text (H1). A harness or event name that is
//!   not plain `[A-Za-z0-9._-]` is logged as `invalid`.

use std::cell::RefCell;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, IsTerminal, Read, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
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
/// through the harness's output, unless the write stays blocked longer
/// than [`OUTPUT_GRACE`] (H2).
static OUTPUT: Mutex<()> = Mutex::new(());

/// How long the watchdog waits for a stdout write in progress.
const OUTPUT_GRACE: Duration = Duration::from_millis(100);

/// What the hook is doing, for the deadline line (H3).
static PHASE: AtomicU8 = AtomicU8::new(0);
const PHASES: [&str; 5] = [
    "starting",
    "reading stdin",
    "waiting for the database",
    "running the dispatcher",
    "writing stdout",
];

fn phase(p: u8) {
    PHASE.store(p, Ordering::Relaxed);
}

/// The validated harness and event names, for the deadline line.
static NAMES: OnceLock<(&'static str, String)> = OnceLock::new();

/// `name` when it is plain `[A-Za-z0-9._-]` text, else `invalid`: a name
/// from the command line is never copied into `hook.log` unchecked (H1).
fn log_safe(name: &str) -> &str {
    if !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        name
    } else {
        "invalid"
    }
}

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
        // The cause goes to `crash.jsonl` only: it can hold any text (H1).
        tracing::error!(
            harness = log_safe(harness.as_deref().unwrap_or("-")),
            event = log_safe(event.as_deref().unwrap_or("-")),
            "{}: panic caught at the hook boundary",
            ErrorCode::Unexpected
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
        drain_stdin();
        tracing::warn!("no harness given; nothing recorded");
        return;
    };
    let harness = match name.parse::<Harness>() {
        Ok(h) if h != Harness::Other => h,
        _ => {
            drain_stdin();
            tracing::warn!(
                harness = log_safe(name),
                "unknown harness; nothing recorded"
            );
            return;
        }
    };
    let Some(event) = event else {
        drain_stdin();
        tracing::warn!(harness = name, "no event given; nothing recorded");
        return;
    };
    let _ = NAMES.set((harness.as_str(), log_safe(event).to_owned()));
    let safe_event = log_safe(event);
    // An event no adapter handles is drained and discarded, never parsed,
    // so a harness writing to it gets no broken pipe (H4).
    let payload = if bitrot_sanitation_core::hook::reads_payload(harness, event) {
        read_stdin()
    } else {
        drain_stdin();
        Vec::new()
    };
    #[cfg(debug_assertions)]
    if std::env::var_os("BROT_HOOK_TEST_PANIC").is_some() {
        panic!("injected test panic (BROT_HOOK_TEST_PANIC, debug builds only)");
    }
    let env = HookEnv {
        muse_session_id: var("MUSE_SESSION_ID"),
    };
    phase(2);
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
    phase(3);
    let report = match &store {
        Some(store) => dispatch(store, dirs, &req),
        // No usable database: the event is parsed and logged only.
        None => handle(None, &RecordOnly, &req),
    };
    if report.needs_log() {
        log_report(harness, safe_event, &report, store_problem.as_deref());
    } else if report.ignored.is_some() {
        // Its `ignored` row already exists (E6).
        tracing::debug!(harness = harness.as_str(), event = safe_event, "ignored");
    }
    if let Some(text) = render(harness, event, &report.output) {
        // A closed stdout loses the context, never the exit status.
        let _held = OUTPUT.lock();
        phase(4);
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
        muse_session_index_db: etcetera::base_strategy::choose_base_strategy()
            .ok()
            .map(|s| etcetera::BaseStrategy::data_dir(&s).join("muse/session-index.db")),
    };
    type CachedConfig = Option<(Option<PathBuf>, Result<Config, BrotError>)>;
    let cached_cfg: RefCell<CachedConfig> = RefCell::new(None);
    let load_cfg = |cwd: Option<&Path>| -> Result<Config, BrotError> {
        let key = cwd.map(Path::to_path_buf);
        if let Some((cached_key, cached_res)) = cached_cfg.borrow().as_ref()
            && *cached_key == key
        {
            return cached_res.clone();
        }
        let res = recognize_config(dirs, cwd);
        *cached_cfg.borrow_mut() = Some((key, res.clone()));
        res
    };
    let recognize = |cwd: Option<&Path>| -> Result<RecognizeConfig, BrotError> {
        load_cfg(cwd).map(|c| c.recognize)
    };
    let guard_config = |cwd: Option<&Path>| -> Result<Config, BrotError> { load_cfg(cwd) };
    let clean_env = || -> Option<bitrot_sanitation_core::clean::CleanEnv> {
        let d = dirs?;
        let h = home.clone()?;
        let db = database_path(d, std::env::var_os("BROT_DB"));
        crate::clean_env::clean_env(d, &db, h).ok()
    };
    // Read only at a session start. An unreadable configuration turns the
    // refresh off: no network call the configuration did not ask for.
    // The configuration file the trigger was read from, handed to the
    // refresh child (P08-T01): it runs elsewhere, so it must not resolve a
    // relative `BROT_CONFIG` again.
    let loaded_config: RefCell<Option<PathBuf>> = RefCell::new(None);
    let session_start_trigger = |cwd: Option<&Path>| -> bool {
        match recognize_config(dirs, cwd) {
            Ok(c) => {
                *loaded_config.borrow_mut() = explicit_config(cwd);
                c.triggers_on(Trigger::SessionStart)
            }
            Err(e) => {
                tracing::warn!(
                    "{}: the configuration could not be read; no background refresh",
                    e.code
                );
                false
            }
        }
    };
    let refresh = LoggedRefresh(
        dirs.and_then(|d| {
            Some(SpawnRefresh {
                exe: std::env::current_exe().ok()?,
                lock_dir: d.state_dir().join("refresh"),
                config: None,
            })
        }),
        &loaded_config,
    );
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
        guard_config: &guard_config,
        clean_env: &clean_env,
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

/// The absolute path of the file [`recognize_config`] read for
/// `BROT_CONFIG` with `cwd` ([`config::explicit_path`], then the process's
/// directory for a path still relative); `None` when it is unset.
fn explicit_config(cwd: Option<&Path>) -> Option<PathBuf> {
    let p = config::explicit_path(
        Path::new(&std::env::var_os("BROT_CONFIG").filter(|v| !v.is_empty())?),
        cwd,
    );
    Some(match std::env::current_dir() {
        Ok(d) if p.is_relative() => d.join(p),
        _ => p,
    })
}

/// [`SpawnRefresh`] that logs why a refresh did not start to `hook.log`
/// (the dispatcher's `after_commit` cannot fail), with no path in the line.
/// The second field is the configuration file the trigger was read from.
struct LoggedRefresh<'a>(Option<SpawnRefresh>, &'a RefCell<Option<PathBuf>>);

impl RefreshPort for LoggedRefresh<'_> {
    fn start(&self, session: SessionId) -> Result<bool, BrotError> {
        let Some(inner) = &self.0 else {
            tracing::warn!("no state directory or executable; no background refresh");
            return Ok(false);
        };
        let result = SpawnRefresh {
            config: self.1.borrow().clone(),
            ..inner.clone()
        }
        .start(session);
        match &result {
            Ok(true) => tracing::info!("background refresh started for {session}"),
            Ok(false) => {
                tracing::info!("a background refresh for {session} is still running; none started");
            }
            // The code only: the message can hold a path (H1).
            Err(e) => tracing::warn!("{}: no background refresh", e.code),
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
    phase(1);
    let mut buf = Vec::new();
    let mut lock = stdin.lock();
    let limit = u64::try_from(MAX_PAYLOAD).unwrap_or(u64::MAX) + 1;
    let _ = (&mut lock).take(limit).read_to_end(&mut buf);
    if buf.len() > MAX_PAYLOAD {
        let _ = io::copy(&mut lock, &mut io::sink());
    }
    buf
}

/// Read and discard stdin without keeping it, bounded by the deadline;
/// nothing from a terminal (H4).
fn drain_stdin() {
    let stdin = io::stdin();
    if stdin.is_terminal() {
        return;
    }
    phase(1);
    let _ = io::copy(&mut stdin.lock(), &mut io::sink());
}

fn open_store(dirs: Option<&Dirs>) -> Result<SqliteStore, String> {
    let dirs = dirs.ok_or_else(|| "no home directory".to_owned())?;
    let path = database_path(dirs, std::env::var_os("BROT_DB"));
    match SqliteStore::open_unmigrated(&path, HOOK_BUSY_TIMEOUT, Arc::new(|| None)) {
        Ok(Unmigrated::Current(s)) => Ok(s),
        // No path: `hook.log` never holds one (E6).
        Ok(Unmigrated::Missing) => Err("no database; a hook never creates one".to_owned()),
        Ok(Unmigrated::Behind(v)) => Err(format!(
            "database schema v{v} is behind; a hook never migrates (run 'brot doctor --fix')"
        )),
        // The code only: SQLite's message names the file (H1).
        Err(e) => Err(format!("{}: the database could not be opened", e.code)),
    }
}

/// The installed plugin's version (design §15 DEP-03): the manifest under
/// the plugin root the harness exports to plugin hooks. Best-effort: any
/// failure gives `None`.
fn plugin_version() -> Option<String> {
    const ROOTS: [&str; 3] = ["MUSE_PLUGIN_ROOT", "CLAUDE_PLUGIN_ROOT", "PLUGIN_ROOT"];
    const MANIFESTS: [&str; 5] = [
        ".claude-plugin/plugin.json",
        ".muse-plugin/plugin.json",
        ".codex-plugin/plugin.json",
        ".antigravity-plugin/plugin.json",
        "plugin.json",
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
            // Wait briefly for a stdout write in progress; a write blocked
            // on a full pipe does not hold the hook past the deadline (H2).
            let until = std::time::Instant::now() + OUTPUT_GRACE;
            let held = loop {
                match OUTPUT.try_lock() {
                    Ok(g) => break Some(g),
                    Err(std::sync::TryLockError::Poisoned(p)) => break Some(p.into_inner()),
                    Err(std::sync::TryLockError::WouldBlock)
                        if std::time::Instant::now() < until =>
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(std::sync::TryLockError::WouldBlock) => break None,
                }
            };
            let (harness, event) = NAMES.get().map_or(("-", "-"), |(h, e)| (*h, e.as_str()));
            let doing = PHASES[usize::from(PHASE.load(Ordering::Relaxed)).min(PHASES.len() - 1)];
            let incomplete = if held.is_some() {
                ""
            } else {
                "; stdout output may be incomplete"
            };
            tracing::error!(
                harness,
                event,
                "the hook deadline of {} ms passed while {doing}; exiting 0{incomplete}",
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
