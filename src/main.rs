//! `brot` entry point: the process boundary (R67; design §1.3, §14).
//!
//! Precedence when deciding the exit status: a pending signal, then a
//! broken result pipe, then a classified failure, then anything unexpected.
#![deny(clippy::print_stdout, clippy::print_stderr)]

use std::io::{self, IsTerminal, Write};
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bitrot_sanitation::adapters::{GitCli, SystemClock, SystemFs, host_facts};
use bitrot_sanitation::paths::Dirs;
use bitrot_sanitation::sqlite::SqliteStore;
use bitrot_sanitation::{BUILD_INFO, crash, database_path, logging};
use bitrot_sanitation_cli::{CallEnv, CliError, OutputFormat, Runtime, render_failure};
use bitrot_sanitation_core::service::HostFacts;
use bitrot_sanitation_core::store::Store;
use bitrot_sanitation_core::types::{TypeRegistry, register_builtin_types};
use bitrot_sanitation_core::{BrotError, ErrorCode};

/// Cooperative cancellation flags: handlers only store a flag (R67), so
/// destructors run and streams flush on every path.
struct Signals {
    interrupt: Arc<AtomicBool>,
    terminate: Arc<AtomicBool>,
}

impl Signals {
    fn install() -> Self {
        let signals = Self {
            interrupt: Arc::new(AtomicBool::new(false)),
            terminate: Arc::new(AtomicBool::new(false)),
        };
        #[cfg(unix)]
        {
            use signal_hook::consts::{SIGINT, SIGTERM};
            // Registration failure leaves the default disposition in place.
            let _ = signal_hook::flag::register(SIGINT, Arc::clone(&signals.interrupt));
            let _ = signal_hook::flag::register(SIGTERM, Arc::clone(&signals.terminate));
        }
        signals
    }

    fn pending(&self) -> Option<ErrorCode> {
        if self.interrupt.load(Ordering::Relaxed) {
            Some(ErrorCode::Interrupted)
        } else if self.terminate.load(Ordering::Relaxed) {
            Some(ErrorCode::Terminated)
        } else {
            None
        }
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

/// The production adapters (design §1.1: constructed only here).
struct Parts {
    env: CallEnv,
    types: TypeRegistry,
    host: HostFacts,
    open: Box<dyn Fn() -> Result<Arc<dyn Store>, BrotError>>,
}

fn var(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|v| !v.is_empty())
}

fn runtime_parts() -> Parts {
    let mut types = TypeRegistry::new();
    register_builtin_types(&mut types);
    let env = CallEnv {
        brot_session: var("BROT_SESSION"),
        claude_code_session_id: var("CLAUDE_CODE_SESSION_ID"),
        codex_thread_id: var("CODEX_THREAD_ID"),
        muse_session_id: var("MUSE_SESSION_ID"),
        stdin_tty: io::stdin().is_terminal(),
        cwd: std::env::current_dir().unwrap_or_else(|_| "/".into()),
    };
    let open = Box::new(|| -> Result<Arc<dyn Store>, BrotError> {
        let dirs = Dirs::from_process_env().map_err(|e| {
            BrotError::new(ErrorCode::Io, format!("finding the home directory: {e}"))
        })?;
        let path = database_path(&dirs, std::env::var_os("BROT_DB"));
        Ok(Arc::new(SqliteStore::open(&path)?))
    });
    Parts {
        env,
        types,
        host: host_facts(BUILD_INFO.version),
        open,
    }
}

impl Parts {
    fn runtime(&self) -> Runtime<'_> {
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
        }
    }
}

fn main() -> ExitCode {
    let signals = Signals::install();

    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
        let mut out = io::stdout().lock();
        bitrot_sanitation_cli::run(std::env::args_os(), &runtime_parts().runtime(), &mut out)
            .and_then(|()| out.flush().map_err(CliError::Stdout))
    }));

    if let Some(code) = signals.pending() {
        return exit_for(code);
    }

    match outcome {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(CliError::Stdout(e))) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Ok(Err(CliError::Stdout(e))) => fail(
            &BrotError::new(ErrorCode::Io, format!("writing output: {e}")),
            OutputFormat::Table,
        ),
        Ok(Err(CliError::Failure { error, format })) => fail(&error, format),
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
