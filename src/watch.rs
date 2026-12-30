//! OS boundary of an explicitly requested one-shot watch.
use std::path::Path;
use std::process::{Command, Stdio};

use bitrot_sanitation_core::ports::CommandRun;
use bitrot_sanitation_core::service::watch::ProcessUse;
use bitrot_sanitation_core::{BrotError, ErrorCode};

fn probe_error(e: impl ToString) -> BrotError {
    BrotError::new(
        ErrorCode::Io,
        format!("cannot establish directory use: {}", e.to_string()),
    )
}

pub(crate) fn user(
    path: &Path,
    probe: impl FnOnce(&[String]) -> CommandRun,
) -> Result<Vec<ProcessUse>, BrotError> {
    if std::env::current_dir()
        .map_err(probe_error)?
        .starts_with(path)
    {
        return Ok(vec![ProcessUse {
            pid: std::process::id(),
            kind: "cwd",
        }]);
    }
    users(probe, path)
}

pub(crate) fn detach(id: &str, db: &Path) -> Result<(), BrotError> {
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
    spawn().map_err(|e| BrotError::new(ErrorCode::Io, format!("{id} saved but runner failed: {e}")))
}
// Ask for this runner as a positive control alongside the directory tree.
// lsof returns 1 when the directory selection alone has no match. Missing
// control, warnings, timeout or incomplete output never prove absence.
#[cfg(target_os = "macos")]
fn users(
    probe: impl FnOnce(&[String]) -> CommandRun,
    path: &Path,
) -> Result<Vec<ProcessUse>, BrotError> {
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
    let r = probe(&argv);
    if !matches!(r.exit, CommandExit::Code(0 | 1)) || !r.stderr.is_empty() {
        return Err(probe_error(format!("lsof {:?} {}", r.exit, r.stderr)));
    }
    let mut control = false;
    let mut current = None;
    let mut found = Vec::new();
    for line in r.stdout.lines() {
        if let Some(pid) = line.strip_prefix('p') {
            let pid = pid.parse::<u32>().map_err(probe_error)?;
            control |= pid == me;
            current = None;
            if pid != me {
                current = Some(found.len());
                found.push(ProcessUse {
                    pid,
                    kind: "open-resource",
                });
            }
        } else if let Some(field) = line.strip_prefix('f') {
            if let Some(index) = current
                && field == "cwd"
            {
                found[index].kind = "cwd";
            }
        } else {
            return Err(probe_error("unexpected lsof output"));
        }
    }
    if !control || r.truncated {
        return Err(probe_error("incomplete lsof output"));
    }
    Ok(found)
}

/// A zombie still has a PID and a start time. Ask the kernel about
/// the entire thread group. A permission error or a failed poll is
/// never itself evidence of exit.
#[cfg(target_os = "linux")]
pub(crate) fn exited(pid: i64, timeout: std::time::Duration) -> bool {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::process::{Pid, PidfdFlags, pidfd_open};
    let Some(pid) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
        return false;
    };
    let Ok(fd) = pidfd_open(pid, PidfdFlags::empty()) else {
        return false;
    };
    let mut fds = [PollFd::new(&fd, PollFlags::IN)];
    let Ok(limit) = Timespec::try_from(timeout) else {
        return false;
    };
    matches!(poll(&mut fds, Some(&limit)), Ok(1)) && fds[0].revents().contains(PollFlags::IN)
}

#[cfg(target_os = "linux")]
fn users(
    _: impl FnOnce(&[String]) -> CommandRun,
    path: &Path,
) -> Result<Vec<ProcessUse>, BrotError> {
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    let mut found = Vec::new();
    let uid = rustix::process::getuid().as_raw();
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
        let dir = entry.path();
        match linux_use(&dir, path) {
            Ok(Some(kind)) => found.push(ProcessUse { pid, kind }),
            Ok(None) => {}
            // An unreaped process can return EACCES for its now absent
            // descriptor table. It must have exited or vanished to skip it.
            // During exit, Linux can close the fd table just before the
            // pidfd becomes readable. Allow a brief wait for positive proof.
            Err(_)
                if exited(pid.into(), std::time::Duration::from_millis(250))
                    || matches!(dir.try_exists(), Ok(false)) => {}
            Err(e) => return Err(probe_error(format!("PID {pid}: {e}"))),
        }
    }
    Ok(found)
}

#[cfg(target_os = "linux")]
fn linux_use(dir: &Path, path: &Path) -> std::io::Result<Option<&'static str>> {
    use std::fs;
    let points_inside = |link: &Path| match fs::read_link(link) {
        Ok(p) => Ok(p.starts_with(path)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    };
    if points_inside(&dir.join("cwd"))? {
        return Ok(Some("cwd"));
    }
    if points_inside(&dir.join("exe"))? {
        return Ok(Some("executable"));
    }
    for fd in fs::read_dir(dir.join("fd"))? {
        if points_inside(&fd?.path())? {
            return Ok(Some("open-resource"));
        }
    }
    Ok(None)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn users(_: impl FnOnce(&[String]) -> CommandRun, _: &Path) -> Result<Vec<ProcessUse>, BrotError> {
    Err(probe_error("unsupported platform"))
}

use bitrot_sanitation_core::service::watch::ExitNotifications;

#[cfg(target_os = "macos")]
pub(crate) fn subscribe(pids: &[i64]) -> Option<Box<dyn ExitNotifications>> {
    use nix::sys::event::{EvFlags, EventFilter, FilterFlag, KEvent, Kqueue};
    struct Exits(Kqueue, KEvent);
    impl ExitNotifications for Exits {
        fn wait(&mut self, timeout: std::time::Duration) -> std::io::Result<bool> {
            let ts = libc::timespec {
                tv_sec: timeout.as_secs() as libc::time_t,
                tv_nsec: timeout.subsec_nanos().into(),
            };
            Ok(self.0.kevent(&[], &mut [self.1], Some(ts))? > 0)
        }
    }
    let queue = Kqueue::new().ok()?;
    let changes = pids
        .iter()
        .map(|pid| {
            KEvent::new(
                *pid as usize,
                EventFilter::EVFILT_PROC,
                EvFlags::EV_ADD | EvFlags::EV_ONESHOT,
                FilterFlag::NOTE_EXIT,
                0,
                0,
            )
        })
        .collect::<Vec<_>>();
    queue.kevent(&changes, &mut [], None).ok()?;
    Some(Box::new(Exits(queue, *changes.first()?)))
}

#[cfg(target_os = "linux")]
pub(crate) fn subscribe(pids: &[i64]) -> Option<Box<dyn ExitNotifications>> {
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::process::{Pid, PidfdFlags, pidfd_open};
    struct Exits(Vec<std::os::fd::OwnedFd>);
    impl ExitNotifications for Exits {
        fn wait(&mut self, timeout: std::time::Duration) -> std::io::Result<bool> {
            let mut fds = self
                .0
                .iter()
                .map(|fd| PollFd::new(fd, PollFlags::IN))
                .collect::<Vec<_>>();
            let ts = Timespec::try_from(timeout).map_err(std::io::Error::other)?;
            Ok(poll(&mut fds, Some(&ts))? > 0)
        }
    }
    let fds = pids
        .iter()
        .map(|&pid| {
            pidfd_open(
                Pid::from_raw(i32::try_from(pid).ok()?)?,
                PidfdFlags::empty(),
            )
            .ok()
        })
        .collect::<Option<Vec<_>>>()?;
    Some(Box::new(Exits(fds)))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn subscribe(_: &[i64]) -> Option<Box<dyn ExitNotifications>> {
    None
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[test]
fn watch_kernel_notification_for_disposable_process() {
    use std::time::Duration;
    let mut child = Command::new("/bin/sh")
        .args(["-c", "read line"])
        .current_dir("/")
        .env_clear()
        .stdin(Stdio::piped())
        .spawn()
        .expect("shell");
    let mut notification = subscribe(&[i64::from(child.id())]).expect("subscribe");
    assert!(
        !notification
            .wait(Duration::from_millis(25))
            .expect("still alive")
    );
    drop(child.stdin.take());
    assert!(notification.wait(Duration::from_secs(3)).expect("exit"));
    child.wait().expect("reap");
}
