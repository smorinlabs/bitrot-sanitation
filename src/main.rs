//! `brot` entry point: the process boundary (R67; design §1.3, §14).
//!
//! Signals (design §14): a SIGINT, SIGTERM or SIGHUP ends a blocked wait,
//! and a write transaction that has not committed rolls back; the command
//! then exits 130, 143 or 129. The `check-run` entry of a check command a
//! signal interrupted is still written ([`Store::write_record`]). A signal that arrives once a write has committed, or
//! during a command that otherwise succeeds, is ignored: the command keeps
//! its normal exit status. Otherwise the precedence is a broken result
//! pipe, then a classified failure, then anything unexpected.
#![deny(clippy::print_stdout, clippy::print_stderr)]

use std::io::{self, IsTerminal, Write};
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use bitrot_sanitation::adapters::{
    GhCli, GitCli, SystemClock, SystemDigest, SystemFs, SystemLiveness, filesystem_type, host_facts,
};
use bitrot_sanitation::asset_output::SystemAssetOutput;
use bitrot_sanitation::clean_env::{EnvCheckpoints, SystemTokens, clean_env};
use bitrot_sanitation::dbio::ExportFiles;
use bitrot_sanitation::fs::SystemFsAt;
use bitrot_sanitation::git_run::GitRunner;
use bitrot_sanitation::harness_config::HarnessConfigFiles;
use bitrot_sanitation::locks::FileLocks;
use bitrot_sanitation::mounts::SystemMounts;
use bitrot_sanitation::paths::Dirs;
use bitrot_sanitation::refresh::DeadlineForge;
use bitrot_sanitation::skill_install::SystemSkillInstall;
use bitrot_sanitation::sqlite::{BUSY_TIMEOUT, SqliteStore, Unmigrated, latest_version};
use bitrot_sanitation::trash::MacTrash;
use bitrot_sanitation::{BUILD_INFO, config, crash, database_path, logging};
use bitrot_sanitation_cli::{
    AutoPurgeSpawner, AutoReconcileSpawner, CallEnv, CliError, DatabaseFacts, OutputFormat,
    Runtime, UnmigratedStore, render_failure, write_notice, write_warning,
};
use bitrot_sanitation_core::clean::CleanEnv;
use bitrot_sanitation_core::ports::{CleanPorts, SignalDeferral, SignalPort};
use bitrot_sanitation_core::service::CleanAnswer;
use bitrot_sanitation_core::service::HostFacts;
use bitrot_sanitation_core::store::{Store, StoreRead, StoreResult, StoreTx};
use bitrot_sanitation_core::types::{TypeRegistry, register_builtin_types};
use bitrot_sanitation_core::{BrotError, ErrorCode};

/// Cooperative cancellation flags: handlers only store a flag (R67), so
/// destructors run and streams flush on every path. The store polls them
/// while it waits, and [`Guarded`] checks them before each commit, except
/// while a deferral is held (design §9.1 "Signals"; plan risk 1): then the
/// clean pipeline checks [`SignalPort::pending`] at its own points.
#[derive(Clone)]
struct Signals {
    interrupt: Arc<AtomicBool>,
    terminate: Arc<AtomicBool>,
    hangup: Arc<AtomicBool>,
    deferred: Arc<AtomicUsize>,
}

/// A held deferral; dropping it ends it.
struct Deferral(Arc<AtomicUsize>);

impl SignalDeferral for Deferral {}

impl Drop for Deferral {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl SignalPort for Signals {
    fn pending(&self) -> Option<ErrorCode> {
        Signals::pending(self)
    }

    fn defer(&self) -> Box<dyn SignalDeferral> {
        self.deferred.fetch_add(1, Ordering::SeqCst);
        Box::new(Deferral(Arc::clone(&self.deferred)))
    }
}

impl Signals {
    fn install() -> Self {
        let signals = Self {
            interrupt: Arc::new(AtomicBool::new(false)),
            terminate: Arc::new(AtomicBool::new(false)),
            hangup: Arc::new(AtomicBool::new(false)),
            deferred: Arc::new(AtomicUsize::new(0)),
        };
        #[cfg(unix)]
        {
            use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
            // Registration failure leaves the default disposition in place.
            let _ = signal_hook::flag::register(SIGINT, Arc::clone(&signals.interrupt));
            let _ = signal_hook::flag::register(SIGTERM, Arc::clone(&signals.terminate));
            // SIGHUP is handled like SIGTERM (P06 review F5): a check
            // command's group is killed and its run recorded.
            let _ = signal_hook::flag::register(SIGHUP, Arc::clone(&signals.hangup));
        }
        signals
    }

    /// The pending signal, unless a deferral is held: what fails a commit
    /// and ends a busy wait.
    fn blocking(&self) -> Option<ErrorCode> {
        if self.deferred.load(Ordering::SeqCst) > 0 {
            None
        } else {
            self.pending()
        }
    }

    fn pending(&self) -> Option<ErrorCode> {
        if self.interrupt.load(Ordering::Relaxed) {
            Some(ErrorCode::Interrupted)
        } else if self.terminate.load(Ordering::Relaxed) {
            Some(ErrorCode::Terminated)
        } else if self.hangup.load(Ordering::Relaxed) {
            Some(ErrorCode::HangUp)
        } else {
            None
        }
    }
}

/// A [`Store`] that refuses to commit once a signal is pending, so the
/// write rolls back, and that records whether any write committed.
struct Guarded {
    inner: Arc<dyn Store>,
    signals: Signals,
    committed: Arc<AtomicBool>,
}

impl Store for Guarded {
    fn read(&self, f: &mut dyn FnMut(&dyn StoreRead) -> StoreResult<()>) -> StoreResult<()> {
        self.inner.read(f)
    }

    fn write(&self, f: &mut dyn FnMut(&mut dyn StoreTx) -> StoreResult<()>) -> StoreResult<()> {
        self.inner.write(&mut |tx| {
            f(tx)?;
            match self.signals.blocking() {
                // Review pass 4 (R4-N1): after an earlier write of this
                // command committed, "nothing was written" would be false.
                Some(code) if self.committed.load(Ordering::SeqCst) => Err(BrotError::new(
                    code,
                    "interrupted; this command's earlier writes were committed and this one \
                     was not; run it again to finish",
                )),
                Some(code) => Err(BrotError::new(code, "interrupted; nothing was written")),
                None => Ok(()),
            }
        })?;
        self.committed.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Commits even with a signal pending, and is not the command's
    /// committed write (see [`Store::write_record`]).
    fn write_record(
        &self,
        f: &mut dyn FnMut(&mut dyn StoreTx) -> StoreResult<()>,
    ) -> StoreResult<()> {
        self.inner.write(f)
    }
}

/// The signal exit status to use in place of the command's own, if any:
/// only for a command that failed before any write committed.
fn signal_exit(pending: Option<ErrorCode>, succeeded: bool, committed: bool) -> Option<ErrorCode> {
    if succeeded || committed {
        None
    } else {
        pending
    }
}

fn exit_for(code: ErrorCode) -> ExitCode {
    ExitCode::from(code.exit().code())
}

fn fail(error: &BrotError, format: OutputFormat) -> ExitCode {
    // A broken stderr keeps the original status.
    let _ = render_failure(error, format, &mut io::stderr().lock());
    exit_for(error.code)
}

/// Stage 9's prompt as the runtime takes it.
type Prompt<T> = dyn Fn(&str) -> Result<T, BrotError>;

/// The production adapters (design §1.1: constructed only here).
struct Parts {
    env: CallEnv,
    forge: DeadlineForge,
    /// `None` for the session-start refresh child: it runs no check
    /// command (design §11, FR-CLOUD-7d).
    command: Option<bitrot_sanitation::command::SystemProcess>,
    refresh_child: bool,
    auto_purge_child: bool,
    reconcile_child: bool,
    types: TypeRegistry,
    host: HostFacts,
    open: Box<dyn Fn() -> Result<Arc<dyn Store>, BrotError>>,
    open_unmigrated: Box<dyn Fn() -> Result<UnmigratedStore, BrotError>>,
    database_facts: Box<dyn Fn() -> DatabaseFacts>,
    files: ExportFiles,
    harness_config: HarnessConfigFiles,
    skill_install: SystemSkillInstall,
    asset_output: SystemAssetOutput,
    liveness: SystemLiveness,
    open_read_only: Box<dyn Fn() -> Result<UnmigratedStore, BrotError>>,
    signals: Signals,
    fs_at: SystemFsAt,
    locks: FileLocks,
    checkpoints: EnvCheckpoints,
    /// The clean environment, or why it could not be resolved: then every
    /// P05 command fails with that error (`Runtime::clean_error`).
    clean_env: Result<CleanEnv, BrotError>,
    /// Stands in for `clean_env` in the ports when it failed; never used,
    /// because the commands that read it refuse first.
    no_clean_env: CleanEnv,
    /// Stage 9's prompt, ended by a signal.
    prompt: Box<Prompt<bool>>,
    clean_prompt: Box<Prompt<CleanAnswer>>,
    /// Opportunistic detached auto-purge spawner (P29).
    spawn_auto_purge: Box<AutoPurgeSpawner>,
    /// Opportunistic detached background reconcile spawner.
    spawn_auto_reconcile: Box<AutoReconcileSpawner>,
}

fn var(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

// Keep all machine formats and terminal prompts independent of stdout styling.
fn clean_color() -> bool {
    if !io::stdout().is_terminal() || std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    let Some(term) = var("TERM") else {
        return false;
    };
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .find_map(var)
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(
        term.split('-').next(),
        Some("xterm" | "screen" | "tmux" | "rxvt" | "alacritty" | "wezterm" | "foot")
    ) && (locale.ends_with("utf-8") || locale.ends_with("utf8"))
}

// Query each output descriptor independently. A pipe has no column budget,
// even when stdin or the other output descriptor is a terminal.
fn columns(fd: impl std::os::fd::AsFd) -> Option<usize> {
    rustix::termios::tcgetwinsize(fd)
        .ok()
        .map(|s| usize::from(s.ws_col))
        .filter(|&n| n > 0)
}

fn runtime_parts(
    signals: &Signals,
    committed: &Arc<AtomicBool>,
    expired: &Arc<AtomicBool>,
    refresh_child: bool,
    auto_purge_child: bool,
    reconcile_child: bool,
) -> Parts {
    let mut types = TypeRegistry::new();
    register_builtin_types(&mut types);
    let stdin_tty = io::stdin().is_terminal();
    let env = CallEnv {
        brot_session: var("BROT_SESSION"),
        harness_env: bitrot_sanitation_core::session_env::calling_sessions(var, stdin_tty),
        stdin_tty,
        stderr_tty: io::stderr().is_terminal(),
        clean_color: clean_color(),
        clean_columns: columns(io::stdout()),
        prompt_columns: columns(io::stderr()),
        cwd: std::env::current_dir().ok(),
        // `var_os`: a path need not be UTF-8; empty still means unset.
        brot_config: std::env::var_os("BROT_CONFIG")
            .filter(|v| !v.is_empty())
            .map(Into::into),
    };
    let db_path = || -> Result<std::path::PathBuf, BrotError> {
        let dirs = Dirs::from_process_env().map_err(|e| {
            BrotError::new(ErrorCode::Io, format!("finding the home directory: {e}"))
        })?;
        Ok(database_path(&dirs, std::env::var_os("BROT_DB")))
    };
    let guard = {
        let (signals, committed) = (signals.clone(), Arc::clone(committed));
        move |inner: Arc<dyn Store>| -> Arc<dyn Store> {
            Arc::new(Guarded {
                inner,
                signals: signals.clone(),
                committed: Arc::clone(&committed),
            })
        }
    };
    let cancelled = {
        let signals = signals.clone();
        move || -> bitrot_sanitation::sqlite::Cancelled {
            let watch = signals.clone();
            Arc::new(move || watch.blocking())
        }
    };
    let open = {
        let (guard, cancelled) = (guard.clone(), cancelled.clone());
        let no_create = auto_purge_child || reconcile_child;
        Box::new(move || -> Result<Arc<dyn Store>, BrotError> {
            let path = db_path()?;
            if no_create {
                // Background children never create or migrate a database, even if
                // it disappears after `child_may_run()`.
                return match SqliteStore::open_unmigrated(&path, BUSY_TIMEOUT, cancelled())? {
                    Unmigrated::Current(inner) => Ok(guard(Arc::new(inner))),
                    Unmigrated::Missing => Err(BrotError::new(
                        ErrorCode::NotFound,
                        "no database at target path",
                    )),
                    Unmigrated::Behind(v) => Err(BrotError::new(
                        ErrorCode::SchemaTooNew,
                        format!(
                            "database schema is behind (v{v} -> v{}); run 'brot doctor --fix'",
                            latest_version()
                        ),
                    )),
                };
            }
            let inner = SqliteStore::open_interruptible(&path, BUSY_TIMEOUT, cancelled())?;
            Ok(guard(Arc::new(inner)))
        })
    };
    let open_read_only = {
        let (guard, cancelled) = (guard.clone(), cancelled.clone());
        Box::new(move || -> Result<UnmigratedStore, BrotError> {
            Ok(
                match SqliteStore::open_read_only(&db_path()?, BUSY_TIMEOUT, cancelled())? {
                    Unmigrated::Current(s) => UnmigratedStore::Current(guard(Arc::new(s))),
                    Unmigrated::Behind(v) => UnmigratedStore::Behind(v),
                    Unmigrated::Missing => UnmigratedStore::Missing,
                },
            )
        })
    };
    let open_unmigrated = Box::new(move || -> Result<UnmigratedStore, BrotError> {
        Ok(
            match SqliteStore::open_unmigrated(&db_path()?, BUSY_TIMEOUT, cancelled())? {
                Unmigrated::Current(s) => UnmigratedStore::Current(guard(Arc::new(s))),
                Unmigrated::Behind(v) => UnmigratedStore::Behind(v),
                Unmigrated::Missing => UnmigratedStore::Missing,
            },
        )
    });
    let database_facts = Box::new(move || {
        let path = db_path().unwrap_or_default();
        DatabaseFacts {
            path: path.display().to_string(),
            filesystem: filesystem_type(&path),
            latest: i64::try_from(latest_version()).unwrap_or(i64::MAX),
        }
    });
    let db = Dirs::from_process_env()
        .ok()
        .map(|dirs| database_path(&dirs, std::env::var_os("BROT_DB")));
    let clean_env = Dirs::from_process_env()
        .map_err(|e| e.to_string())
        .and_then(|dirs| {
            let db = database_path(&dirs, std::env::var_os("BROT_DB"));
            let home = std::env::var_os("HOME").map(Into::into).unwrap_or_default();
            clean_env(&dirs, &db, home).map_err(|e| format!("{}: {e}", db.display()))
        })
        .map_err(|e| {
            BrotError::new(
                ErrorCode::Io,
                format!("resolving the database directory: {e}"),
            )
        });
    // NEW-H3: resolve the Git workspace root once so harness discovery and
    // skill installation inspect and write against the exact same root.
    let resolved_workspace = env
        .cwd
        .as_deref()
        .map(bitrot_sanitation::skill_install::resolve_workspace_root);
    let harness_config = HarnessConfigFiles::from_env(|k| std::env::var_os(k))
        .with_workspace(resolved_workspace.clone());
    let skill_install = SystemSkillInstall::from_env(|k| std::env::var_os(k), resolved_workspace);
    let liveness = SystemLiveness::from_env();
    Parts {
        env,
        // `gh` is killed by a signal or by the refresh deadline; only the
        // signal discards results (design §5).
        forge: DeadlineForge {
            inner: GhCli::default().with_cancel({
                let (watch, expired) = (signals.clone(), Arc::clone(expired));
                Arc::new(move || watch.pending().is_some() || expired.load(Ordering::SeqCst))
            }),
            signalled: {
                let watch = signals.clone();
                Arc::new(move || watch.pending())
            },
            expired: Arc::clone(expired),
        },
        command: (!refresh_child && !reconcile_child).then(|| {
            let watch = signals.clone();
            bitrot_sanitation::command::SystemProcess::with_signal(Arc::new(move || {
                watch.pending()
            }))
        }),
        refresh_child,
        auto_purge_child,
        reconcile_child,
        types,
        host: host_facts(BUILD_INFO.version),
        open,
        open_unmigrated,
        database_facts,
        files: ExportFiles::new(db.as_deref()),
        harness_config,
        skill_install,
        asset_output: SystemAssetOutput,
        liveness,
        open_read_only,
        signals: signals.clone(),
        fs_at: SystemFsAt::new(),
        locks: FileLocks {
            dir: clean_env
                .as_ref()
                .map(CleanEnv::locks_dir)
                .unwrap_or_default(),
        },
        checkpoints: EnvCheckpoints::from_env(),
        clean_env,
        no_clean_env: CleanEnv::default(),
        prompt: {
            let signals = signals.clone();
            Box::new(move |q: &str| prompt(q, &signals).map(|line| consents(&line)))
        },
        clean_prompt: {
            let signals = signals.clone();
            Box::new(move |q: &str| prompt(q, &signals).map(|line| clean_answer(&line)))
        },
        spawn_auto_purge: if refresh_child || auto_purge_child || reconcile_child {
            Box::new(|_| {})
        } else {
            let db = db.clone();
            Box::new(move |explicit: Option<&std::path::Path>| {
                if let Some(db_path) = db.as_deref() {
                    let _ = bitrot_sanitation::auto_purge::spawn(db_path, explicit);
                }
            })
        },
        spawn_auto_reconcile: if refresh_child || auto_purge_child || reconcile_child {
            Box::new(|_| {})
        } else {
            let db = db.clone();
            Box::new(move |explicit: Option<&std::path::Path>| {
                if let Some(db_path) = db.as_deref() {
                    let _ = bitrot_sanitation::reconcile::spawn(db_path, explicit);
                }
            })
        },
    }
}

/// Stage 9's prompt (design §9.1; R8.1): the question on stderr, one line
/// from stdin; only `y` or `yes` consents. A SIGINT, SIGTERM or SIGHUP ends it at
/// once (review 2, R2-N4): `read_line` restarts after a signal, so the line
/// is read on a helper thread and the wait for it checks the signal flag in
/// short slices. The thread stays blocked on stdin; the process exits soon.
fn prompt(question: &str, signals: &Signals) -> Result<String, BrotError> {
    read_answer(
        question,
        &mut io::stderr().lock(),
        || {
            let mut answer = String::new();
            io::stdin().read_line(&mut answer).map(|_| answer)
        },
        &|| signals.pending(),
    )
}

/// How long one wait for the answer lasts before the signal flag is read
/// again.
const PROMPT_SLICE: std::time::Duration = std::time::Duration::from_millis(50);

/// Whether `line`, as `read_line` returned it, consents: a whole line (it
/// ends with a newline) that is `y` or `yes`. Text cut off by the end of
/// input (`y` then Ctrl-D) is not an answer, so it never consents.
fn consents(line: &str) -> bool {
    line.ends_with('\n') && matches!(line.trim(), "y" | "Y" | "yes" | "YES" | "Yes")
}

fn clean_answer(line: &str) -> CleanAnswer {
    if consents(line) {
        CleanAnswer::Yes
    } else if line.ends_with('\n') && line.trim() == "d" {
        CleanAnswer::Details
    } else {
        CleanAnswer::No
    }
}

/// [`prompt`] with its stream, its reader and its signal check given.
fn read_answer(
    question: &str,
    err: &mut dyn Write,
    read: impl FnOnce() -> io::Result<String> + Send + 'static,
    pending: &dyn Fn() -> Option<ErrorCode>,
) -> Result<String, BrotError> {
    let interrupted =
        |code: ErrorCode| BrotError::new(code, "interrupted at the prompt; nothing was cleaned");
    if let Some(code) = pending() {
        return Err(interrupted(code));
    }
    // The plan lines show stored values (P09 review M2): each line goes
    // through the table rows' replacement, and only the line breaks stay.
    let question = question
        .split('\n')
        .map(bitrot_sanitation_cli::render::safe_text)
        .collect::<Vec<_>>()
        .join("\n");
    write!(err, "{question} [y/N] ")
        .and_then(|()| err.flush())
        .map_err(|e| BrotError::new(ErrorCode::Io, format!("writing the prompt: {e}")))?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read());
    });
    loop {
        if let Some(code) = pending() {
            // A newline, so the shell's next prompt starts on its own line.
            let _ = writeln!(err);
            return Err(interrupted(code));
        }
        match rx.recv_timeout(PROMPT_SLICE) {
            Ok(Ok(answer)) => {
                if let Some(code) = pending() {
                    return Err(interrupted(code));
                }
                return Ok(answer);
            }
            // Fail closed: no answer is never consent (BROT205, design §14:
            // "a required answer not given").
            Ok(Err(e)) => {
                return Err(BrotError::new(
                    ErrorCode::ConsentUnavailable,
                    format!("the answer could not be read ({e}); nothing was cleaned"),
                ));
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            // The reader ended without an answer: no consent.
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                return Err(BrotError::new(
                    ErrorCode::ConsentUnavailable,
                    "the prompt ended without an answer; nothing was cleaned",
                ));
            }
        }
    }
}

/// Load the configuration layers (design §13) from the process environment.
fn load_config(
    explicit: Option<&std::path::Path>,
    cwd: Option<&std::path::Path>,
) -> Result<bitrot_sanitation_core::config::Config, BrotError> {
    let dirs = Dirs::from_process_env()
        .map_err(|e| BrotError::new(ErrorCode::Io, format!("finding the home directory: {e}")))?;
    let system = config::system_files(std::env::var_os("XDG_CONFIG_DIRS"));
    config::load(&dirs, &system, explicit, cwd)
}

static MOUNTS: SystemMounts = SystemMounts;
static GIT_RUNNER: GitRunner = GitRunner;
static TRASH: MacTrash = MacTrash;
static TOKENS: SystemTokens = SystemTokens;
static DIGEST: SystemDigest = SystemDigest;

impl Parts {
    fn clean_ports(&self) -> CleanPorts<'_> {
        CleanPorts {
            at: &self.fs_at,
            fs: &self.fs_at,
            mounts: &MOUNTS,
            git: &GIT_RUNNER,
            forge: &self.forge.inner,
            trash: &TRASH,
            locks: &self.locks,
            signals: &self.signals,
            tokens: &TOKENS,
            checkpoints: &self.checkpoints,
            digest: &DIGEST,
            env: self.clean_env.as_ref().unwrap_or(&self.no_clean_env),
        }
    }

    fn runtime<'a>(&'a self, clean: &'a CleanPorts<'a>) -> Runtime<'a> {
        Runtime {
            info: &BUILD_INFO,
            env: &self.env,
            types: &self.types,
            fs: &SystemFs,
            git: &GitCli,
            clock: &SystemClock,
            host: &self.host,
            open_store: self.open.as_ref(),
            init_logging: &logging::init,
            forge: &self.forge,
            watch_host: self
                .command
                .as_ref()
                .map(|c| c as &dyn bitrot_sanitation_core::service::watch::WatchHost),
            command: self
                .command
                .as_ref()
                .map(|c| c as &dyn bitrot_sanitation_core::ports::CommandPort),
            warn: if self.refresh_child {
                // The refresh child's stderr is null: its warnings (no
                // paths) go to `hook.log`, and to stderr too for a run by
                // hand (P08-T02).
                &|w| {
                    bitrot_sanitation::refresh::log_line(w);
                    let _ = write_warning(&mut io::stderr().lock(), w);
                }
            } else {
                &|w| {
                    // A broken stderr does not fail the command.
                    let _ = write_warning(&mut io::stderr().lock(), w);
                }
            },
            notice: if self.refresh_child || self.auto_purge_child || self.reconcile_child {
                None
            } else {
                Some(&|line| {
                    let _ = write_notice(&mut io::stderr().lock(), line);
                })
            },
            spawn_auto_purge: if self.refresh_child || self.auto_purge_child || self.reconcile_child
            {
                None
            } else {
                Some(self.spawn_auto_purge.as_ref())
            },
            spawn_auto_reconcile: if self.refresh_child
                || self.auto_purge_child
                || self.reconcile_child
            {
                None
            } else {
                Some(self.spawn_auto_reconcile.as_ref())
            },
            load_config: &load_config,
            dump_files: &self.files,
            liveness: &self.liveness,
            open_unmigrated: self.open_unmigrated.as_ref(),
            database_facts: self.database_facts.as_ref(),
            harness_config: &self.harness_config,
            skill_install: &self.skill_install,
            asset_output: &self.asset_output,
            clean,
            prompt: self.prompt.as_ref(),
            clean_prompt: Some(self.clean_prompt.as_ref()),
            open_read_only: self.open_read_only.as_ref(),
            clean_error: self.clean_env.as_ref().err(),
        }
    }
}

/// Whether this is the detached session-start refresh child:
/// `--trigger session-start` (or `--trigger=session-start`) anywhere after
/// the program name. Only `blocker evaluate` accepts the flag, so any other
/// command with it fails to parse long before the deadline.
fn is_refresh_child(args: &[std::ffi::OsString]) -> bool {
    args.windows(2)
        .any(|w| w[0] == "--trigger" && w[1] == "session-start")
        || args.iter().any(|a| a == "--trigger=session-start")
}

fn main() -> ExitCode {
    // `brot hook` is fail-open (FR-HOOK-8): it runs before anything below
    // that could fail, print, or install a handler.
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if bitrot_sanitation::hook::is_invocation(&args) {
        return bitrot_sanitation::hook::run(&args);
    }
    let signals = Signals::install();
    let committed = Arc::new(AtomicBool::new(false));
    let refresh_child = is_refresh_child(&args);
    let auto_purge_child = bitrot_sanitation::auto_purge::is_child();
    let reconcile_child = bitrot_sanitation::reconcile::is_child();
    let expired = Arc::new(AtomicBool::new(false));
    if refresh_child && !bitrot_sanitation::refresh::child_may_run() {
        return ExitCode::SUCCESS;
    }
    if auto_purge_child && !bitrot_sanitation::auto_purge::child_may_run() {
        return ExitCode::SUCCESS;
    }
    if reconcile_child && !bitrot_sanitation::reconcile::child_may_run() {
        return ExitCode::SUCCESS;
    }
    if refresh_child {
        // The session-start refresh (design §5) is bounded in time. At its
        // deadline the watchdog sets the expiry flag, which is not an
        // interrupt: the `gh` call in flight is killed, no further check
        // starts, the results gathered so far are recorded, and the
        // command exits 0. Should it still run after the grace period, the
        // process exits anyway.
        let expired = Arc::clone(&expired);
        let deadline = bitrot_sanitation::refresh::deadline();
        std::thread::spawn(move || {
            std::thread::sleep(deadline);
            expired.store(true, Ordering::SeqCst);
            bitrot_sanitation::refresh::log_line("background refresh reached its deadline");
            std::thread::sleep(bitrot_sanitation::refresh::REFRESH_GRACE);
            std::process::exit(i32::from(ErrorCode::Terminated.exit().code()));
        });
    }
    if auto_purge_child {
        // The background auto-purge child (design §5, §9.5; P29) is bounded
        // in time. At its deadline, setting `signals.terminate` stops cleanly
        // between quarantine items (an in-flight row finishes under its
        // deferral guard), and after grace the process exits anyway.
        let terminate = Arc::clone(&signals.terminate);
        let deadline = bitrot_sanitation::auto_purge::deadline();
        std::thread::spawn(move || {
            std::thread::sleep(deadline);
            terminate.store(true, Ordering::SeqCst);
            bitrot_sanitation::auto_purge::log_line("background auto-purge reached its deadline");
            std::thread::sleep(bitrot_sanitation::auto_purge::AUTO_PURGE_GRACE);
            std::process::exit(i32::from(ErrorCode::Terminated.exit().code()));
        });
    }
    if reconcile_child {
        // The background reconcile child is bounded in time. At its deadline
        // the watchdog sets `expired`, which stops further probes cleanly so
        // gathered results still commit and exit 0; after grace it exits.
        let expired = Arc::clone(&expired);
        let deadline = bitrot_sanitation::reconcile::deadline();
        std::thread::spawn(move || {
            std::thread::sleep(deadline);
            expired.store(true, Ordering::SeqCst);
            bitrot_sanitation::reconcile::log_line("background reconcile reached its deadline");
            std::thread::sleep(bitrot_sanitation::reconcile::RECONCILE_GRACE);
            std::process::exit(i32::from(ErrorCode::Terminated.exit().code()));
        });
    }

    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
        let mut out = io::stdout().lock();
        let parts = runtime_parts(
            &signals,
            &committed,
            &expired,
            refresh_child,
            auto_purge_child,
            reconcile_child,
        );
        let clean = parts.clean_ports();
        bitrot_sanitation_cli::run(args, &parts.runtime(&clean), &mut out)
            .and_then(|()| out.flush().map_err(CliError::Stdout))
    }));

    let succeeded = matches!(outcome, Ok(Ok(())));
    if let Some(code) = signal_exit(
        signals.pending(),
        succeeded,
        committed.load(Ordering::SeqCst),
    ) {
        return exit_for(code);
    }

    match outcome {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(CliError::Stdout(e))) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Ok(Err(CliError::Stdout(e))) => fail(
            &BrotError::new(ErrorCode::Io, format!("writing output: {e}")),
            OutputFormat::Table,
        ),
        Ok(Err(CliError::Failure { error, format })) => {
            if refresh_child {
                bitrot_sanitation::refresh::log_failure(error.code);
            }
            if auto_purge_child {
                bitrot_sanitation::auto_purge::log_failure(error.code);
            }
            if reconcile_child {
                bitrot_sanitation::reconcile::log_failure(error.code);
            }
            fail(&error, format)
        }
        // The results were printed; emit stderr diagnostic when stdout omitted
        // failed items (R6.3 `-o name` partial failure), then return exit code.
        Ok(Err(CliError::Reported {
            error,
            format,
            exit,
            emit_stderr,
        })) => {
            if emit_stderr {
                let _ = render_failure(&error, format, &mut io::stderr().lock());
            }
            if auto_purge_child {
                bitrot_sanitation::auto_purge::log_failure(error.code);
            }
            if reconcile_child {
                bitrot_sanitation::reconcile::log_failure(error.code);
            }
            exit.map_or_else(|| exit_for(error.code), ExitCode::from)
        }
        Ok(Err(CliError::MissingSubcommand {
            error,
            format,
            help,
        })) => {
            let status = fail(&error, format);
            if !format.is_machine() {
                let mut err = io::stderr().lock();
                let _ = writeln!(err).and_then(|()| write!(err, "{help}"));
            }
            status
        }
        Err(payload) => {
            let cause = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".to_owned());
            let mut error = BrotError::new(ErrorCode::Unexpected, "unexpected failure");
            if let Ok(dirs) = Dirs::from_process_env() {
                let path = dirs.crash_log();
                crash::record(&path, BUILD_INFO.version, BUILD_INFO.commit, &[cause]);
                error =
                    error.with_hint(format!("a crash record was written to {}", path.display()));
            }
            fail(&error, OutputFormat::Table)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitrot_sanitation_core::model::{Harness, StartSource};
    use bitrot_sanitation_core::store::InMemoryStore;

    fn signals() -> Signals {
        Signals {
            interrupt: Arc::new(AtomicBool::new(false)),
            terminate: Arc::new(AtomicBool::new(false)),
            hangup: Arc::new(AtomicBool::new(false)),
            deferred: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn ask(
        question: &str,
        err: &mut dyn Write,
        read: impl FnOnce() -> io::Result<String> + Send + 'static,
        pending: &dyn Fn() -> Option<ErrorCode>,
    ) -> Result<bool, BrotError> {
        read_answer(question, err, read, pending).map(|line| consents(&line))
    }

    #[test]
    fn details_are_never_consent() {
        for line in ["d\n", " d \r\n"] {
            assert_eq!(clean_answer(line), CleanAnswer::Details);
            assert!(!consents(line));
        }
        for line in ["d", "dy\n", "y", "yes", "", "YEs\n", "\n"] {
            assert_eq!(clean_answer(line), CleanAnswer::No);
        }
        for line in ["y\n", "YES\n", " Yes \r\n"] {
            assert_eq!(clean_answer(line), CleanAnswer::Yes);
        }
    }

    /// Review 2, R2-N4: a signal ends the prompt at once, while the read
    /// still blocks, with the signal's code and no consent; an answer read
    /// before any signal decides as before.
    #[test]
    fn a_signal_ends_the_prompt_while_the_read_blocks() {
        for code in [
            ErrorCode::Interrupted,
            ErrorCode::Terminated,
            ErrorCode::HangUp,
        ] {
            let flag = Arc::new(AtomicBool::new(false));
            let (f2, mut err) = (Arc::clone(&flag), Vec::new());
            let raise = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(120));
                f2.store(true, Ordering::SeqCst);
            });
            let started = std::time::Instant::now();
            let r = ask(
                "clean obj_1?",
                &mut err,
                // A person who never presses Enter.
                || {
                    std::thread::sleep(std::time::Duration::from_secs(600));
                    Ok("y\n".to_owned())
                },
                &|| flag.load(Ordering::SeqCst).then_some(code),
            );
            raise.join().unwrap();
            assert_eq!(r.unwrap_err().code, code);
            assert!(started.elapsed() < std::time::Duration::from_secs(5));
            assert!(String::from_utf8_lossy(&err).starts_with("clean obj_1? [y/N] "));
        }
        let none = || None;
        for (answer, yes) in [
            ("y\n", true),
            ("yes\n", true),
            ("\n", false),
            ("n\n", false),
        ] {
            let a = answer.to_owned();
            assert_eq!(
                ask("q", &mut Vec::new(), move || Ok(a), &none),
                Ok(yes),
                "{answer:?}"
            );
        }
        // End of input: no consent.
        let eof = || Ok(String::new());
        assert_eq!(ask("q", &mut Vec::new(), eof, &none), Ok(false));
        // A signal already pending: not even asked.
        let mut err = Vec::new();
        let r = ask("q", &mut err, || Ok("y\n".to_owned()), &|| {
            Some(ErrorCode::Interrupted)
        });
        assert_eq!(r.unwrap_err().code, ErrorCode::Interrupted);
        assert!(err.is_empty());
    }

    /// P09 review M2: the prompt shows stored paths, so each of its lines
    /// goes through `render::safe_text`; an ESC in a registered path cannot
    /// rewrite the plan lines above it. The line breaks stay.
    #[test]
    fn the_prompt_replaces_control_characters_and_keeps_its_lines() {
        let mut err = Vec::new();
        let question = "clean obj_1:\n  remove /w/a\u{1b}[1A\u{1b}[2Kb\rc\nproceed?";
        let r = ask(question, &mut err, || Ok("n\n".to_owned()), &|| None);
        assert_eq!(r, Ok(false));
        let shown = String::from_utf8(err).unwrap();
        assert_eq!(
            shown,
            "clean obj_1:\n  remove /w/a?[1A?[2Kb?c\nproceed? [y/N] "
        );
    }

    /// Review 3, "Tests" item 6: an answer that is not a whole `y` or
    /// `yes` line never consents: end of input at once, text cut off by the
    /// end of input (`ye`, and `y` or `yes` with no newline), an empty line,
    /// a blank line, a line that is no answer.
    #[test]
    fn an_answer_cut_off_or_not_yes_is_no_consent() {
        let none = || None;
        for cut in ["", "y", "yes", "ye", "\n", "maybe\n", "  \n"] {
            let a = cut.to_owned();
            assert_eq!(
                ask("q", &mut Vec::new(), move || Ok(a), &none),
                Ok(false),
                "{cut:?}"
            );
        }
    }

    /// Review 3: a read error is no consent; it refuses with `BROT205`.
    #[test]
    fn a_read_error_is_no_consent() {
        let failed = || Err(io::Error::other("input/output error"));
        let e = ask("q", &mut Vec::new(), failed, &|| None).unwrap_err();
        assert_eq!(e.code, ErrorCode::ConsentUnavailable, "{}", e.message);
    }

    /// Review 3: a reader that ends without sending an answer is no
    /// consent; it refuses with `BROT205` (the `Disconnected` arm).
    #[test]
    fn a_reader_that_ends_without_an_answer_is_no_consent() {
        let died = || -> io::Result<String> { panic!("the reader died") };
        let e = ask("q", &mut Vec::new(), died, &|| None).unwrap_err();
        assert_eq!(e.code, ErrorCode::ConsentUnavailable, "{}", e.message);
    }

    #[test]
    fn signal_exit_only_replaces_an_uncommitted_failure() {
        let int = Some(ErrorCode::Interrupted);
        let term = Some(ErrorCode::Terminated);
        let hup = Some(ErrorCode::HangUp);
        // Interrupted before any commit: the signal's status.
        assert_eq!(signal_exit(int, false, false), int);
        assert_eq!(signal_exit(term, false, false), term);
        assert_eq!(signal_exit(hup, false, false), hup);
        // After a commit, or when the command succeeded: ignored.
        assert_eq!(signal_exit(int, false, true), None);
        assert_eq!(signal_exit(int, true, true), None);
        assert_eq!(signal_exit(term, true, false), None);
        assert_eq!(signal_exit(hup, false, true), None);
        assert_eq!(signal_exit(hup, true, false), None);
        // No signal: the command's own status.
        assert_eq!(signal_exit(None, false, false), None);
    }

    fn guarded(s: &Signals) -> (Guarded, Arc<AtomicBool>) {
        let committed = Arc::new(AtomicBool::new(false));
        let store = Guarded {
            inner: Arc::new(InMemoryStore::new()),
            signals: s.clone(),
            committed: Arc::clone(&committed),
        };
        (store, committed)
    }

    fn sessions(store: &dyn Store) -> usize {
        let mut n = 0;
        store
            .read(&mut |r| {
                n = r.sessions()?.len();
                Ok(())
            })
            .unwrap();
        n
    }

    fn add_session(tx: &mut dyn StoreTx) -> StoreResult<()> {
        tx.insert_session(
            &Harness::Codex.slug(),
            "t1",
            StartSource::Unknown,
            "2026-11-13T00:00:00Z",
        )
        .map(drop)
    }

    #[test]
    fn guarded_write_commits_without_a_signal() {
        let s = signals();
        let (store, committed) = guarded(&s);
        store.write(&mut add_session).unwrap();
        assert!(committed.load(Ordering::SeqCst));
        assert_eq!(sessions(&store), 1);
    }

    #[test]
    fn guarded_write_rolls_back_once_a_signal_is_pending() {
        for (flag, code) in [
            (0, ErrorCode::Interrupted),
            (1, ErrorCode::Terminated),
            (2, ErrorCode::HangUp),
        ] {
            let s = signals();
            let (store, committed) = guarded(&s);
            let err = store
                .write(&mut |tx| {
                    let flag = match flag {
                        0 => &s.interrupt,
                        1 => &s.terminate,
                        _ => &s.hangup,
                    };
                    flag.store(true, Ordering::SeqCst);
                    add_session(tx)
                })
                .unwrap_err();
            assert_eq!(err.code, code);
            assert!(!committed.load(Ordering::SeqCst));
            assert_eq!(sessions(&store), 0, "the write must have rolled back");
        }
    }

    /// Review pass 4 (R4-N1): a signal after an earlier write committed
    /// does not claim that nothing was written.
    #[test]
    fn guarded_write_after_a_commit_does_not_say_nothing_was_written() {
        for (flag, code) in [(0, ErrorCode::Terminated), (1, ErrorCode::HangUp)] {
            let s = signals();
            guarded_write_after_a_commit(
                &s,
                if flag == 0 { &s.terminate } else { &s.hangup },
                code,
            );
        }
    }

    fn guarded_write_after_a_commit(s: &Signals, flag: &AtomicBool, code: ErrorCode) {
        let (store, committed) = guarded(s);
        store.write(&mut add_session).unwrap();
        flag.store(true, Ordering::SeqCst);
        let err = store
            .write(&mut |tx| {
                tx.insert_session(
                    &Harness::Codex.slug(),
                    "t2",
                    StartSource::Unknown,
                    "2026-11-13T00:00:00Z",
                )
                .map(drop)
            })
            .unwrap_err();
        assert_eq!(err.code, code);
        assert!(committed.load(Ordering::SeqCst));
        assert!(
            !err.message.contains("nothing was written"),
            "{}",
            err.message
        );
        assert!(
            err.message.contains("earlier writes were committed"),
            "{}",
            err.message
        );
        assert_eq!(sessions(&store), 1, "only the first write stays");
    }

    /// Plan risk 1: while a deferral is held, a pending signal does not
    /// roll a write back; the pipeline checks it at its own points.
    #[test]
    fn guarded_write_commits_while_a_deferral_is_held() {
        for (flag, code) in [(0, ErrorCode::Interrupted), (1, ErrorCode::HangUp)] {
            let s = signals();
            deferral_holds(&s, if flag == 0 { &s.interrupt } else { &s.hangup }, code);
        }
    }

    /// P06 review m3: the forge and the command port `main` builds report
    /// the pending signal's own code, so a stopped operation exits 130, 143
    /// or 129 even after an earlier commit.
    #[test]
    fn the_built_ports_report_which_signal_is_pending() {
        use bitrot_sanitation_core::ports::{CommandPort, ForgePort};
        for (pick, code) in [
            (0, ErrorCode::Interrupted),
            (1, ErrorCode::Terminated),
            (2, ErrorCode::HangUp),
        ] {
            let s = signals();
            let parts = runtime_parts(
                &s,
                &Arc::new(AtomicBool::new(false)),
                &Arc::new(AtomicBool::new(false)),
                false,
                false,
                false,
            );
            assert_eq!(parts.forge.signal(), None);
            [&s.interrupt, &s.terminate, &s.hangup][pick].store(true, Ordering::SeqCst);
            assert_eq!(parts.forge.signal(), Some(code));
            assert_eq!(parts.command.as_ref().unwrap().signal(), Some(code));
        }
    }

    fn deferral_holds(s: &Signals, flag: &AtomicBool, code: ErrorCode) {
        let (store, committed) = guarded(s);
        flag.store(true, Ordering::SeqCst);
        let deferral = SignalPort::defer(s);
        store.write(&mut add_session).unwrap();
        assert!(committed.load(Ordering::SeqCst));
        assert_eq!(SignalPort::pending(s), Some(code));
        drop(deferral);
        assert_eq!(s.deferred.load(Ordering::SeqCst), 0);
        assert!(
            store.write(&mut add_session).is_err(),
            "after the deferral, as before"
        );
    }
}
