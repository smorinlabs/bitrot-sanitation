//! `FileLocks`: the advisory locks under `<db-dir>/locks/` (design §9.1
//! step 10a, §9.5), held by the brot process only. Lane D builds it (spike
//! S9).

use std::io;
use std::path::PathBuf;

use bitrot_sanitation_core::ports::{LockGuard, LockMode, LockName, LockPort};

/// Lock files under one `<db-dir>/locks/`.
#[derive(Debug, Clone)]
pub struct FileLocks {
    /// `<db-dir>/locks/`.
    pub dir: PathBuf,
}

impl LockPort for FileLocks {
    fn try_lock(&self, _name: LockName, _mode: LockMode) -> io::Result<Option<Box<dyn LockGuard>>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "clean locks are not built yet (P05)",
        ))
    }
}
