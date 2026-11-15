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
/// --porcelain`), for recovery (§8.3 "Other claims"). Lane C2.
///
/// The listed text is compared with `path` as a path, with no file-system
/// read (this seam has no file-system port); brot's own plans store the
/// `realpath`, and git lists the path it recorded at `worktree add`.
///
/// # Errors
/// `BROT103` when git fails; `BROT101` when the repository cannot be read.
pub fn worktree_listed(
    common_dir: &Path,
    path: &Path,
    git: &dyn GitRunPort,
) -> Result<bool, BrotError> {
    Ok(worktree_checks::list_worktrees(git, common_dir)?
        .iter()
        .any(|l| Path::new(&l.path) == path))
}

/// Whether the full ref exists, for recovery of a local-branch claim
/// (§8.3). Lane C2. `git for-each-ref` exits 0 either way; the ref exists
/// when it prints exactly that name.
///
/// # Errors
/// `BROT103` when git fails; `BROT101` when the repository cannot be read.
pub fn ref_exists(
    common_dir: &Path,
    full_ref: &str,
    git: &dyn GitRunPort,
) -> Result<bool, BrotError> {
    let out = worktree_checks::run_ok(
        git,
        common_dir,
        None,
        &["for-each-ref", "--format=%(refname)", full_ref],
    )?;
    Ok(worktree_checks::lines(&out.stdout)
        .iter()
        .any(|l| l == full_ref))
}
