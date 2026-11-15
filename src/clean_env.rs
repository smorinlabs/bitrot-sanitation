//! What the facade resolves once for the clean pipeline (design §9
//! "Identifiers", step 6d): the `CleanEnv`, random tokens, and the test
//! checkpoints. Lane D owns it after the foundation.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};

use bitrot_sanitation_core::clean::{Checkpoint, CleanEnv};
use bitrot_sanitation_core::ports::{CheckpointPort, TokenPort};

use crate::paths::Dirs;

/// Build the `CleanEnv` for the database at `db`. `project_file` is the
/// project `brot_config.toml` this run loads ([`crate::config::project_file`]);
/// its `.brot/` directory is protected, and no other directory named
/// `.brot` is (owner decision 2026-11-15, P14).
///
/// # Errors
/// `<db-dir>` cannot be resolved.
pub fn clean_env(
    dirs: &Dirs,
    db: &Path,
    home: PathBuf,
    xdg_config_dirs: Option<OsString>,
    brot_config: Option<&Path>,
    project_file: Option<&Path>,
) -> std::io::Result<CleanEnv> {
    let db_dir = crate::paths::db_dir(db)?;
    // The resolved file when it exists (a link may have another name than
    // its target); before the first open, the name as given.
    let name = std::fs::canonicalize(db)
        .ok()
        .and_then(|real| real.file_name().map(OsString::from))
        .or_else(|| db.file_name().map(OsString::from))
        .unwrap_or_else(|| "brot.db".into());
    let mut config_paths = vec![dirs.config_dir().to_path_buf()];
    config_paths.extend(crate::config::system_files(xdg_config_dirs));
    config_paths.extend(brot_config.map(Path::to_path_buf));
    config_paths.extend(project_file.and_then(Path::parent).map(Path::to_path_buf));
    Ok(CleanEnv {
        db_file: db_dir.join(name),
        db_dir,
        uid: rustix::process::getuid().as_raw(),
        home,
        data_dir: dirs.data_dir().to_path_buf(),
        config_paths,
    })
}

/// Random tokens: 16 bytes from `/dev/urandom` as 32 hexadecimal digits
/// (plan choice O5; `rustix::rand::getrandom` is Linux-only).
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemTokens;

impl TokenPort for SystemTokens {
    fn token(&self) -> String {
        let mut bytes = [0u8; 16];
        let read = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
        if let Err(e) = read {
            // A token that is not random would break the identity check of
            // design §9.5; the process cannot go on safely.
            panic!("reading /dev/urandom failed: {e}");
        }
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// What a debug build does at a checkpoint named by
/// `BROT_TEST_CHECKPOINT=<name>:abort|pause|sigint|sigterm|sighup|wait`
/// (P05-TS10 kill tests, P05-TS14 signal tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AtCheckpoint {
    /// End the process at once, as `kill -9` does: SIGKILL to itself. (Not
    /// `std::process::abort()`: SIGABRT makes the operating system write a
    /// crash report for every test run.)
    Abort,
    /// Sleep until killed.
    Pause,
    /// Send SIGINT to this process and go on: the handler records it, as
    /// for a Ctrl-C that arrives at exactly this point. The signal is
    /// delivered before `kill` returns only while the process has a single
    /// thread; at a checkpoint reached with other threads running, the
    /// flag may be set a moment later.
    Sigint,
    /// The same with SIGTERM.
    Sigterm,
    /// The same with SIGHUP.
    Sighup,
    /// Wait until the file named by `BROT_TEST_CHECKPOINT_RESUME` exists,
    /// then go on (at most 60 s, then abort): a test changes the world at
    /// exactly this point and lets the run continue.
    Wait,
}

/// Test checkpoints from `BROT_TEST_CHECKPOINT`, read in debug builds only
/// (as `BROT_HOOK_TEST_PANIC` is); a release build never stops.
#[derive(Debug, Default, Clone)]
pub struct EnvCheckpoints {
    target: Option<(Checkpoint, AtCheckpoint)>,
    /// `BROT_TEST_CHECKPOINT_RESUME`, for `wait`.
    resume: Option<PathBuf>,
}

impl EnvCheckpoints {
    /// Read `BROT_TEST_CHECKPOINT` (debug builds only).
    #[must_use]
    pub fn from_env() -> Self {
        #[cfg(debug_assertions)]
        {
            let mut e = Self::parse(std::env::var("BROT_TEST_CHECKPOINT").ok().as_deref());
            e.resume = std::env::var_os("BROT_TEST_CHECKPOINT_RESUME").map(PathBuf::from);
            e
        }
        #[cfg(not(debug_assertions))]
        {
            Self::parse(None)
        }
    }

    fn parse(value: Option<&str>) -> Self {
        let target = value.and_then(|v| {
            let (name, action) = v.split_once(':')?;
            let action = match action {
                "abort" => AtCheckpoint::Abort,
                "pause" => AtCheckpoint::Pause,
                "sigint" => AtCheckpoint::Sigint,
                "sigterm" => AtCheckpoint::Sigterm,
                "sighup" => AtCheckpoint::Sighup,
                "wait" => AtCheckpoint::Wait,
                _ => return None,
            };
            Some((name.parse().ok()?, action))
        });
        Self {
            target,
            resume: None,
        }
    }
}

impl CheckpointPort for EnvCheckpoints {
    fn reach(&self, at: Checkpoint) {
        match self.target {
            Some((point, AtCheckpoint::Abort)) if point == at => die(),
            Some((point, AtCheckpoint::Pause)) if point == at => loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            },
            Some((
                point,
                action @ (AtCheckpoint::Sigint | AtCheckpoint::Sigterm | AtCheckpoint::Sighup),
            )) if point == at => {
                let sig = match action {
                    AtCheckpoint::Sigint => rustix::process::Signal::INT,
                    AtCheckpoint::Sigterm => rustix::process::Signal::TERM,
                    _ => rustix::process::Signal::HUP,
                };
                let sent = rustix::process::kill_process(rustix::process::getpid(), sig);
                assert!(sent.is_ok(), "sending {sig:?} to this process failed");
            }
            Some((point, AtCheckpoint::Wait)) if point == at => {
                let started = std::time::Instant::now();
                while !self.resume.as_deref().is_some_and(Path::exists) {
                    if started.elapsed() > std::time::Duration::from_secs(60) {
                        die();
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
            _ => {}
        }
    }
}

/// End this process at once with SIGKILL: no destructor, no handler and no
/// crash report. `abort()` is only the fallback if the signal cannot be
/// sent.
fn die() -> ! {
    let _ = rustix::process::kill_process(rustix::process::getpid(), rustix::process::Signal::KILL);
    std::process::abort()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_random_hex() {
        let (a, b) = (SystemTokens.token(), SystemTokens.token());
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn checkpoints_parse_and_ignore_anything_else() {
        let e = EnvCheckpoints::parse(Some("after-claim:abort"));
        assert_eq!(
            e.target,
            Some((Checkpoint::AfterClaim, AtCheckpoint::Abort))
        );
        let e = EnvCheckpoints::parse(Some("after-verified:pause"));
        assert_eq!(
            e.target,
            Some((Checkpoint::AfterVerified, AtCheckpoint::Pause))
        );
        let e = EnvCheckpoints::parse(Some("before-finish:sigterm"));
        assert_eq!(
            e.target,
            Some((Checkpoint::BeforeFinish, AtCheckpoint::Sigterm))
        );
        let e = EnvCheckpoints::parse(Some("after-lock:sighup"));
        assert_eq!(
            e.target,
            Some((Checkpoint::AfterLock, AtCheckpoint::Sighup))
        );
        for bad in [
            None,
            Some("after-claim"),
            Some("nope:abort"),
            Some("after-claim:stop"),
        ] {
            assert_eq!(EnvCheckpoints::parse(bad).target, None, "{bad:?}");
        }
        EnvCheckpoints::parse(Some("after-claim:abort")).reach(Checkpoint::AfterFinish);
    }
}
