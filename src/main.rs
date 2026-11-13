//! `brot` entry point: the process boundary (R67; design §1.3, §14).
//!
//! Precedence when deciding the exit status: a pending signal, then a
//! broken result pipe, then a classified failure, then anything unexpected.
#![deny(clippy::print_stdout, clippy::print_stderr)]

use std::io::{self, Write};
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bitrot_sanitation::paths::Dirs;
use bitrot_sanitation::{BUILD_INFO, crash};
use bitrot_sanitation_cli::{CliError, OutputFormat, render_failure};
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

fn main() -> ExitCode {
    let signals = Signals::install();

    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
        let mut out = io::stdout().lock();
        bitrot_sanitation_cli::run(std::env::args_os(), &BUILD_INFO, &mut out)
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
