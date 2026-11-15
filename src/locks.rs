//! `FileLocks`: the advisory locks under `<db-dir>/locks/` (design §9.1
//! step 10a, §9.5), held by the brot process only (spike S9).
//!
//! Each lock is `File::try_lock` (exclusive) or `File::try_lock_shared` on
//! a file the lock creates and never removes: removing a lock file while
//! another process holds a descriptor on it would let two processes hold
//! "the same" lock on two inodes. std opens every file with `O_CLOEXEC`, so
//! no child process inherits the descriptor or the lock;
//! `tests/clean_locks.rs` proves it with a child that outlives the guard.

use std::fs::{File, TryLockError};
use std::io;
use std::path::PathBuf;

use bitrot_sanitation_core::ports::{LockGuard, LockMode, LockName, LockPort};

/// Lock files under one `<db-dir>/locks/`.
#[derive(Debug, Clone)]
pub struct FileLocks {
    /// `<db-dir>/locks/`.
    pub dir: PathBuf,
}

/// A held lock: the open file. Dropping it closes the descriptor, which
/// releases the lock.
struct FileGuard {
    _file: File,
}

impl LockGuard for FileGuard {}

impl LockPort for FileLocks {
    fn try_lock(&self, name: LockName, mode: LockMode) -> io::Result<Option<Box<dyn LockGuard>>> {
        if !self.dir.is_absolute() {
            // Fail closed: a relative lock directory follows the working
            // directory, so two processes could miss each other's locks.
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the lock directory '{}' is not absolute",
                    self.dir.display()
                ),
            ));
        }
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", self.dir.display())))?;
        let path = self.dir.join(name.file_name());
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        let taken = match mode {
            LockMode::Exclusive => file.try_lock(),
            LockMode::Shared => file.try_lock_shared(),
        };
        match taken {
            Ok(()) => Ok(Some(Box::new(FileGuard { _file: file }))),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(io::Error::new(
                e.kind(),
                format!("locking {}: {e}", path.display()),
            )),
        }
    }

    fn held_elsewhere(&self, name: LockName) -> io::Result<bool> {
        if !self.dir.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the lock directory '{}' is not absolute",
                    self.dir.display()
                ),
            ));
        }
        let path = self.dir.join(name.file_name());
        // Opened for reading and never created: a report writes nothing.
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
        };
        // The test lock is dropped with `file` at the end of this call.
        match file.try_lock() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(e)) => Err(io::Error::new(
                e.kind(),
                format!("testing the lock {}: {e}", path.display()),
            )),
        }
    }
}
