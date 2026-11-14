//! Production adapters for the local ports (design §1.2).

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::ports::{Clock, FileId, FileKind, FsPort, GitPort, LivenessPort};
use bitrot_sanitation_core::service::HostFacts;

/// The real filesystem.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemFs;

impl FsPort for SystemFs {
    fn realpath(&self, path: &Path) -> io::Result<PathBuf> {
        std::fs::canonicalize(path)
    }

    fn lstat(&self, path: &Path) -> io::Result<Option<FileKind>> {
        match std::fs::symlink_metadata(path) {
            Ok(m) => {
                let t = m.file_type();
                Ok(Some(if t.is_symlink() {
                    FileKind::Symlink
                } else if t.is_dir() {
                    FileKind::Dir
                } else if t.is_file() {
                    FileKind::File
                } else {
                    FileKind::Other
                }))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn file_id(&self, path: &Path) -> io::Result<Option<FileId>> {
        use std::os::unix::fs::MetadataExt;
        match std::fs::symlink_metadata(path) {
            Ok(m) => Ok(Some(FileId {
                dev: m.dev(),
                ino: m.ino(),
            })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn dir_entries(&self, dir: &Path) -> io::Result<Vec<(OsString, u64)>> {
        use std::os::unix::fs::DirEntryExt;
        std::fs::read_dir(dir)?
            .map(|e| e.map(|e| (e.file_name(), e.ino())))
            .collect()
    }
}

/// The user's `git`, spawned with `-C <path>` and an argument vector, never
/// a shell. Repository-selecting environment variables are cleared so the
/// path alone decides the repository.
#[derive(Debug, Default, Clone, Copy)]
pub struct GitCli;

impl GitCli {
    fn run(dir: &Path, args: &[&str]) -> io::Result<std::process::Output> {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_INDEX_FILE")
            .stdin(std::process::Stdio::null())
            .output()
    }

    fn stdout_line(dir: &Path, args: &[&str]) -> io::Result<String> {
        let out = Self::run(dir, args)?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(io::Error::other(
                err.lines().next().unwrap_or("git failed").to_owned(),
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
    }
}

impl GitPort for GitCli {
    fn common_dir(&self, path: &Path) -> io::Result<PathBuf> {
        Self::stdout_line(
            path,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )
        .map(PathBuf::from)
    }

    fn toplevel(&self, path: &Path) -> io::Result<PathBuf> {
        Self::stdout_line(path, &["rev-parse", "--show-toplevel"]).map(PathBuf::from)
    }

    fn remote_url(&self, repo: &Path, remote: &str) -> io::Result<String> {
        Self::stdout_line(repo, &["remote", "get-url", "--", remote])
    }

    fn ref_exists(&self, repo: &Path, full_ref: &str) -> io::Result<bool> {
        let out = Self::run(repo, &["show-ref", "--verify", "--quiet", "--", full_ref])?;
        match out.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(io::Error::other(
                String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            )),
        }
    }
}

/// The system clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> jiff::Timestamp {
        jiff::Timestamp::now()
    }
}

/// Hostname, OS user, and version for the action log (FR-OBJ-11, 5b).
#[must_use]
pub fn host_facts(version: &str) -> HostFacts {
    let user = ["USER", "LOGNAME"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "unknown".to_owned());
    HostFacts {
        hostname: gethostname::gethostname().to_string_lossy().into_owned(),
        os_user: user,
        brot_version: version.to_owned(),
    }
}

/// Liveness facts from `ps` and the filesystem (design §10.4).
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemLiveness;

impl LivenessPort for SystemLiveness {
    /// `ps -o lstart= -p <pid>` with a fixed locale and time zone, so the
    /// text compares equal across runs.
    fn process_started(&self, pid: i64) -> io::Result<Option<String>> {
        if pid <= 0 {
            return Err(io::Error::other(format!("invalid PID {pid}")));
        }
        let out = Command::new("ps")
            .args(["-o", "lstart=", "-p", &pid.to_string()])
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .stdin(std::process::Stdio::null())
            .output()?;
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        match (out.status.success(), text.is_empty()) {
            (true, false) => Ok(Some(text)),
            // `ps` exits 1 with no output when no process matches.
            (false, true) if out.status.code() == Some(1) => Ok(None),
            _ => Err(io::Error::other(format!(
                "ps failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))),
        }
    }

    fn modified(&self, path: &Path) -> io::Result<Option<jiff::Timestamp>> {
        match std::fs::metadata(path) {
            Ok(m) => jiff::Timestamp::try_from(m.modified()?)
                .map(Some)
                .map_err(io::Error::other),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Muse (`muse sessions --json`) and OpenCode (`session_v2`) have native
    /// lists whose formats are not yet verified (design §10.3 ❓), so they
    /// report an error, which keeps their sessions alive.
    fn natively_listed(&self, harness: Harness, _id: &str) -> io::Result<Option<bool>> {
        match harness {
            Harness::Muse | Harness::OpenCode => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "native session list not read in this version",
            )),
            Harness::ClaudeCode | Harness::Codex | Harness::Other => Ok(None),
        }
    }
}
