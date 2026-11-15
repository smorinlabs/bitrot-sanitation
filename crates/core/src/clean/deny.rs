//! The effective deny list (design §9.1 step 6d, §13). Lane A.

use std::path::{Path, PathBuf};

use super::env::CleanEnv;
use crate::config::Config;
use crate::error::BrotError;
use crate::ports::FsPort;

/// The built-in list plus every layer's `deny.paths`/`deny.prefixes`,
/// minus the user or system `deny.unprotect` entries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DenyList {
    /// Entries matched exactly.
    pub exact: Vec<PathBuf>,
    /// Entries matched as themselves or anything under them.
    pub prefixes: Vec<PathBuf>,
}

impl DenyList {
    /// Build the effective list for one run.
    ///
    /// # Errors
    /// An entry cannot be expanded.
    pub fn build(_env: &CleanEnv, _config: &Config) -> Result<Self, BrotError> {
        Err(super::not_built("the deny list"))
    }

    /// The entry `path` matches, as walked and as its `realpath`, against
    /// both forms of every entry; `None` when it matches none.
    ///
    /// # Errors
    /// `BROT101` when `realpath` fails for a reason other than not-found.
    pub fn matches(&self, _path: &Path, _fs: &dyn FsPort) -> Result<Option<String>, BrotError> {
        Err(super::not_built("the deny list"))
    }
}
