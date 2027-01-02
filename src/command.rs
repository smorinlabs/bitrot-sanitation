//! `SystemProcess`, the production [`CommandPort`] (design §1.2, §11;
//! FR-CLOUD-7): runs a user-supplied check command as an argument vector,
//! never through a shell.
//!
//! - stdin is null, so the command cannot prompt;
//! - the working directory is [`CHECK_CWD`] (`/`), whatever the caller's;
//! - stdout and stderr are drained on their own threads and only the first
//!   [`CHECK_OUTPUT_LIMIT`] bytes of each are kept, for the action log;
//! - on Unix the command leads a new process group, and at the timeout (or
//!   on SIGINT, SIGTERM or SIGHUP) the whole group is sent SIGKILL with `kill -KILL --
//!   -<pgid>`, then the child itself is killed. `unsafe` is forbidden, so
//!   the group signal goes through the system `kill` program; if that
//!   program cannot run, only the child is killed, and a grandchild that
//!   left the group or ignores the pipes may outlive it.
//!
//! The adapter is constructed only by `main` for ordinary commands, never
//! for `brot hook` or the session-start refresh child (FR-CLOUD-7d).

mod callback;

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use bitrot_sanitation_core::ports::{CHECK_OUTPUT_LIMIT, CommandExit, CommandPort, CommandRun};
use bitrot_sanitation_core::service::watch::WatchHost;
use bitrot_sanitation_core::{BrotError, ErrorCode};
use std::path::Path;

use crate::adapters::Cancel;

/// The working directory every check command runs in (P09-T04): fixed, so
/// a relative script argument (`["/bin/sh", "./check.sh"]`) never
/// resolves against the caller's directory. `PATH` and the rest of the
/// environment stay the caller's (design §11).
pub const CHECK_CWD: &str = "/";

/// After the command exits, how long the pipe readers get to finish: a
/// background grandchild may hold the pipes open much longer.
const DRAIN_GRACE: Duration = Duration::from_millis(200);

/// The production check-command runner.
#[derive(Clone)]
pub struct SystemProcess {
    cancel: Option<Cancel>,
    signal: Option<SignalCode>,
    kill_programs: Vec<std::path::PathBuf>,
}

/// The pending signal's code, if any (`BROT901` to `BROT903`).
pub type SignalCode = Arc<dyn Fn() -> Option<ErrorCode> + Send + Sync>;

impl Default for SystemProcess {
    fn default() -> Self {
        Self {
            cancel: None,
            signal: None,
            kill_programs: vec!["/bin/kill".into(), "/usr/bin/kill".into()],
        }
    }
}

/// How long to wait for the child to be reaped after SIGKILL.
const REAP_WAIT: Duration = Duration::from_secs(2);

impl std::fmt::Debug for SystemProcess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystemProcess")
            .field("cancellable", &self.cancel.is_some())
            .finish()
    }
}

impl SystemProcess {
    /// Kill the command once `cancel` returns true (a pending signal).
    #[must_use]
    pub fn with_cancel(cancel: Cancel) -> Self {
        Self {
            cancel: Some(cancel),
            ..Self::default()
        }
    }

    /// Kill the command once `signal` reports a pending signal, and report
    /// that signal's code ([`CommandPort::signal`], P06 review m3).
    #[must_use]
    pub fn with_signal(signal: SignalCode) -> Self {
        let pending = Arc::clone(&signal);
        Self {
            cancel: Some(Arc::new(move || pending().is_some())),
            signal: Some(signal),
            ..Self::default()
        }
    }

    /// Use these `kill` programs, in order, for the process-group kill
    /// (tests use a failing one).
    #[must_use]
    pub fn with_kill_programs(mut self, programs: Vec<std::path::PathBuf>) -> Self {
        self.kill_programs = programs;
        self
    }

    fn cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|c| c())
    }
}

/// The first [`CHECK_OUTPUT_LIMIT`] bytes of a stream, and whether there
/// were more.
#[derive(Default)]
struct Bounded {
    bytes: Vec<u8>,
    more: bool,
    complete: bool,
}

type Sink = Arc<Mutex<Bounded>>;

fn drain(pipe: Option<impl Read + Send + 'static>) -> (Sink, JoinHandle<()>) {
    let sink: Sink = Arc::default();
    let into = Arc::clone(&sink);
    let handle = std::thread::spawn(move || {
        let Some(mut p) = pipe else { return };
        let mut chunk = [0_u8; 8192];
        while let Ok(n) = p.read(&mut chunk) {
            if n == 0 {
                if let Ok(mut b) = into.lock() {
                    b.complete = true;
                }
                break;
            }
            if let Ok(mut b) = into.lock() {
                let room = CHECK_OUTPUT_LIMIT.saturating_sub(b.bytes.len());
                b.bytes.extend_from_slice(&chunk[..n.min(room)]);
                b.more |= n > room;
            }
        }
    });
    (sink, handle)
}

fn take(sink: &Sink) -> (String, bool) {
    sink.lock().map_or_else(
        |_| (String::new(), true),
        |b| {
            (
                String::from_utf8_lossy(&b.bytes).into_owned(),
                b.more || !b.complete,
            )
        },
    )
}

/// SIGKILL the process group `pgid` leads, through the system `kill`
/// (`unsafe_code` is forbidden, so `kill(2)` cannot be called directly).
/// Whether a `kill` program ran and exited 0 (P06 review F16).
#[cfg(unix)]
fn kill_group(pgid: u32, programs: &[std::path::PathBuf]) -> bool {
    let target = format!("-{pgid}");
    programs.iter().any(|program| {
        Command::new(program)
            .args(["-KILL", "--", &target])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

#[cfg(not(unix))]
fn kill_group(_pgid: u32, _programs: &[std::path::PathBuf]) -> bool {
    false
}

/// Wait at most [`REAP_WAIT`] for the killed child; whether it was reaped.
fn reap(child: &mut std::process::Child) -> bool {
    let until = Instant::now() + REAP_WAIT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            _ => return false,
        }
    }
}

#[cfg(unix)]
fn signal_of(status: std::process::ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.signal()
}

#[cfg(not(unix))]
fn signal_of(_status: std::process::ExitStatus) -> Option<i32> {
    None
}

impl SystemProcess {
    fn execute(
        &self,
        argv: &[String],
        timeout: Duration,
        isolated: bool,
        directory: &std::path::Path,
        event: Option<String>,
        pinned: Option<&callback::Pinned>,
    ) -> CommandRun {
        let start = Instant::now();
        let cwd = Some(directory.display().to_string());
        let resolved = argv.first().map(|p| {
            if pinned.is_some() {
                return p.clone();
            }
            std::fs::canonicalize(p).map_or_else(|_| p.clone(), |r| r.display().to_string())
        });
        let not_started = |why: String| CommandRun {
            exit: CommandExit::NotStarted(why),
            duration: start.elapsed(),
            stdout: String::new(),
            stderr: String::new(),
            truncated: false,
            cwd: cwd.clone(),
            program: resolved.clone(),
        };
        let Some((program, args)) = argv.split_first() else {
            return not_started("the argument vector is empty".to_owned());
        };
        // A signal already pending: start nothing (round 2, N7).
        if self.cancelled() {
            return CommandRun {
                exit: CommandExit::Cancelled,
                ..not_started(String::new())
            };
        }
        let mut cmd =
            Command::new(pinned.map_or_else(|| Path::new(program), |pins| pins.program.as_path()));
        #[cfg(unix)]
        if pinned.is_some() {
            std::os::unix::process::CommandExt::arg0(&mut cmd, program);
        }
        if isolated {
            cmd.env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("LC_ALL", "C");
        }
        cmd.args(args)
            .current_dir(pinned.map_or(directory, |pins| &pins.cwd))
            .stdin(if event.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return not_started(e.to_string()),
        };
        if let (Some(mut input), Some(event)) = (child.stdin.take(), event) {
            std::thread::spawn(move || {
                use std::io::Write;
                let _ = input.write_all(event.as_bytes());
            });
        }
        let (stdout, out_thread) = drain(child.stdout.take());
        let (stderr, err_thread) = drain(child.stderr.take());
        let deadline = start + timeout;
        let exit = loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    break match status.code() {
                        Some(code) => CommandExit::Code(code),
                        None => CommandExit::Signal(signal_of(status)),
                    };
                }
                Ok(None) => {}
                Err(e) => break CommandExit::NotStarted(format!("waiting for it: {e}")),
            }
            let stop = if self.cancelled() {
                Some(CommandExit::Interrupted)
            } else if Instant::now() >= deadline {
                Some(CommandExit::TimedOut)
            } else {
                None
            };
            if let Some(exit) = stop {
                let group = kill_group(child.id(), &self.kill_programs);
                let _ = child.kill();
                let reaped = reap(&mut child);
                // An interrupt stays an interrupt: it must abort the
                // operation whatever the kill did.
                break if exit == CommandExit::Interrupted || (group && reaped) {
                    exit
                } else if group {
                    CommandExit::KillFailed("it was not reaped within 2 s of SIGKILL".to_owned())
                } else {
                    CommandExit::KillFailed(
                        "its process group could not be killed (the kill program failed)"
                            .to_owned(),
                    )
                };
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let grace = Instant::now() + DRAIN_GRACE;
        while !(out_thread.is_finished() && err_thread.is_finished()) && Instant::now() < grace {
            std::thread::sleep(Duration::from_millis(5));
        }
        let (stdout, more_out) = take(&stdout);
        let (stderr, more_err) = take(&stderr);
        CommandRun {
            exit,
            duration: start.elapsed(),
            stdout,
            stderr,
            truncated: more_out || more_err,
            cwd,
            program: resolved,
        }
    }
}

impl WatchHost for SystemProcess {
    #[cfg(target_os = "linux")]
    fn exited(&self, pid: i64) -> bool {
        crate::watch::exited(pid, Duration::ZERO)
    }

    fn subscribe(
        &self,
        pids: &[i64],
    ) -> Option<Box<dyn bitrot_sanitation_core::service::watch::ExitNotifications>> {
        crate::watch::subscribe(pids)
    }
    fn runner_pid(&self) -> Option<i64> {
        Some(std::process::id().into())
    }
    fn prepare_callback<'a>(
        &'a self,
        argv: &'a [String],
        digest: [u8; 32],
        cwd: &'a Path,
        identity: bitrot_sanitation_core::ports::FileId,
    ) -> Result<bitrot_sanitation_core::service::watch::PreparedCallback<'a>, BrotError> {
        let program = argv
            .first()
            .ok_or_else(|| BrotError::new(ErrorCode::Usage, "missing executable"))?;
        let pins = callback::pin(Path::new(program), digest, cwd, identity).map_err(|e| {
            BrotError::new(
                ErrorCode::TargetChanged,
                format!("cannot pin callback: {e}"),
            )
        })?;
        Ok(Box::new(move |timeout, event| {
            self.execute(argv, timeout, true, cwd, event, Some(&pins))
        }))
    }

    fn users(
        &self,
        path: &Path,
    ) -> Result<Vec<bitrot_sanitation_core::service::watch::ProcessUse>, BrotError> {
        crate::watch::user(path, |argv| {
            self.execute(
                argv,
                Duration::from_secs(15),
                true,
                Path::new("/"),
                None,
                None,
            )
        })
    }

    fn detach(&self, id: &str, db: &Path) -> Result<(), BrotError> {
        crate::watch::detach(id, db)
    }
}
impl CommandPort for SystemProcess {
    fn run(&self, argv: &[String], timeout: Duration) -> CommandRun {
        self.execute(
            argv,
            timeout,
            false,
            std::path::Path::new(CHECK_CWD),
            None,
            None,
        )
    }

    fn signal(&self) -> Option<ErrorCode> {
        self.signal.as_ref().and_then(|s| s())
    }
}

#[cfg(test)]
mod watch_probe_tests {
    #[test]
    fn watch_safety_interrupted_inventory_is_incomplete() {
        struct Broken;
        impl std::io::Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("read failed"))
            }
        }
        let (sink, reader) = super::drain(Some(Broken));
        reader.join().expect("reader");
        assert!(super::take(&sink).1);
    }
}
