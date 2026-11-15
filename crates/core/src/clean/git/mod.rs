//! The git types' clean code (design §6.2). C1 owns `call`, `parse`,
//! `completeness`, `refs`, `branch`, `remote`; C2 owns `worktree_checks`,
//! `stale_entry`, `removal`.

pub mod branch;
pub mod call;
pub mod completeness;
pub mod parse;
pub mod refs;
pub mod remote;
pub mod removal;
pub mod stale_entry;
pub mod worktree_checks;

use std::path::Path;

use crate::error::BrotError;
use crate::ports::GitRunPort;

/// Whether git still lists the worktree at `path` (`git worktree list
/// --porcelain`), for recovery (§8.3 "Other claims"). Lane C.
///
/// # Errors
/// `BROT103` when git fails; `BROT101` when the repository cannot be read.
pub fn worktree_listed(
    _common_dir: &Path,
    _path: &Path,
    _git: &dyn GitRunPort,
) -> Result<bool, BrotError> {
    Err(super::not_built("git::worktree_listed"))
}

/// Whether the full ref exists, for recovery of a local-branch claim
/// (§8.3). Lane C.
///
/// # Errors
/// `BROT103` when git fails; `BROT101` when the repository cannot be read.
pub fn ref_exists(
    _common_dir: &Path,
    _full_ref: &str,
    _git: &dyn GitRunPort,
) -> Result<bool, BrotError> {
    Err(super::not_built("git::ref_exists"))
}
