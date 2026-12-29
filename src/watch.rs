//! OS boundary of an explicitly requested one-shot watch.
use std::path::Path;
use std::process::{Command, Stdio};

use bitrot_sanitation_core::service::watch::WatchHost;
use bitrot_sanitation_core::{BrotError, ErrorCode};

use crate::command::SystemProcess;

fn probe_error(e: impl ToString) -> BrotError {
    BrotError::new(
        ErrorCode::Io,
        format!("cannot establish directory use: {}", e.to_string()),
    )
}

impl WatchHost for SystemProcess {
    fn runner_pid(&self) -> Option<i64> {
        Some(std::process::id().into())
    }
    fn callback(
        &self,
        argv: &[String],
        timeout: std::time::Duration,
        cwd: &Path,
        event: Option<String>,
    ) -> bitrot_sanitation_core::ports::CommandRun {
        self.execute(argv, timeout, true, cwd, event)
    }

    fn user(&self, path: &Path) -> Result<Option<String>, BrotError> {
        if std::env::current_dir()
            .map_err(probe_error)?
            .starts_with(path)
        {
            return Ok(Some("runner is inside the watched directory".into()));
        }
        users(self, path)
    }

    fn detach(&self, id: &str, db: &Path) -> Result<(), BrotError> {
        let spawn = || -> std::io::Result<()> {
            let mut child = Command::new(std::env::current_exe()?);
            child
                .args(["watch", "run", id])
                .env("BROT_DB", db)
                .env_remove("BROT_SESSION")
                .env_remove("BROT_CONFIG")
                .current_dir("/")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            for spec in bitrot_sanitation_core::harness_spec::HARNESS_SPECS {
                child.env_remove(spec.session_env_var);
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                child.process_group(0);
            }
            child.spawn().map(|_| ())
        };
        spawn().map_err(|e| {
            BrotError::new(ErrorCode::Io, format!("{id} saved but runner failed: {e}"))
        })
    }
}

// Ask for this runner as a positive control alongside the directory tree.
// lsof returns 1 when the directory selection alone has no match. Missing
// control, warnings, timeout or incomplete output never prove absence.
#[cfg(target_os = "macos")]
fn users(process: &SystemProcess, path: &Path) -> Result<Option<String>, BrotError> {
    use bitrot_sanitation_core::ports::CommandExit;
    let me = std::process::id();
    let argv = [
        "/usr/sbin/lsof",
        "-nP",
        "-Fpf",
        "-p",
        &me.to_string(),
        "+D",
        path.to_str().ok_or_else(|| probe_error("non-UTF-8 path"))?,
    ]
    .map(str::to_owned);
    let r = process.execute(
        &argv,
        std::time::Duration::from_secs(15),
        true,
        Path::new("/"),
        None,
    );
    if !matches!(r.exit, CommandExit::Code(0 | 1)) || !r.stderr.is_empty() {
        return Err(probe_error(format!("lsof {:?} {}", r.exit, r.stderr)));
    }
    let mut control = false;
    for line in r.stdout.lines() {
        if let Some(pid) = line.strip_prefix('p') {
            let pid = pid.parse::<u32>().map_err(probe_error)?;
            if pid != me {
                return Ok(Some(format!("directory in use by PID {pid}")));
            }
            control = true;
        } else if !line.starts_with('f') {
            return Err(probe_error("unexpected lsof output"));
        }
    }
    if !control || r.truncated {
        return Err(probe_error("incomplete lsof output"));
    }
    Ok(None)
}

#[cfg(target_os = "linux")]
fn users(_: &SystemProcess, path: &Path) -> Result<Option<String>, BrotError> {
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    let uid = rustix::process::getuid().as_raw();
    let points_inside = |link: &Path| match fs::read_link(link) {
        Ok(p) => Ok(p.starts_with(path)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(probe_error(e)),
    };
    for entry in fs::read_dir("/proc").map_err(probe_error)? {
        let entry = entry.map_err(probe_error)?;
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        match entry.metadata() {
            Ok(m) if m.uid() != uid => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(probe_error(e)),
            _ => {}
        }
        let used = || Some(format!("directory in use by PID {pid}"));
        if points_inside(&entry.path().join("cwd"))? || points_inside(&entry.path().join("exe"))? {
            return Ok(used());
        }
        let fds = match fs::read_dir(entry.path().join("fd")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            other => other.map_err(probe_error)?,
        };
        for fd in fds {
            if points_inside(&fd.map_err(probe_error)?.path())? {
                return Ok(used());
            }
        }
    }
    Ok(None)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn users(_: &SystemProcess, _: &Path) -> Result<Option<String>, BrotError> {
    Err(probe_error("unsupported platform"))
}
