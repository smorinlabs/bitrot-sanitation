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
use std::ffi::{OsStr, OsString};

use crate::ports::{DirId, EntryStat, FsAtPort, GitRunPort};

/// What `git worktree list` says about one worktree path.
#[derive(Debug)]
pub enum Listing {
    /// An entry names the path (by text, by identity, or by the deepest
    /// existing ancestor of both spellings).
    Listed,
    /// Proven absent: the listing parsed, starts with the primary
    /// worktree, and no entry matches.
    NotListed,
    /// Anything else: git failed or printed something unexpected, the
    /// listing lacks the primary worktree, a path could not be read, or an
    /// entry differs from the path only in letter case. Callers treat it
    /// as "the repository cannot be read": reported, nothing changes.
    CannotTell(BrotError),
}

/// Whether git lists the worktree at `path`, under the one matcher the
/// check, the plan and the effect use (`worktree_checks::same_worktree`).
/// For recovery (§8.3 "Other claims") and stage 1. Lane C2.
pub fn worktree_listing(
    common_dir: &Path,
    path: &Path,
    git: &dyn GitRunPort,
    at: &dyn FsAtPort,
) -> Listing {
    let list = match worktree_checks::list_worktrees(git, common_dir) {
        Ok(l) => l,
        Err(e) => return Listing::CannotTell(e),
    };
    // An exact text match is proof by itself.
    if list.iter().any(|l| Path::new(&l.path) == path) {
        return Listing::Listed;
    }
    let cannot = |what: String| {
        Listing::CannotTell(BrotError::new(crate::error::ErrorCode::ExternalTool, what))
    };
    match worktree_checks::primary_first(at, &list, common_dir) {
        Ok(true) => {}
        Ok(false) => {
            return cannot(format!(
                "git worktree list for {} does not start with the primary worktree",
                common_dir.display()
            ));
        }
        Err(e) => return cannot(format!("matching the worktree list: {e}")),
    }
    for l in &list {
        match worktree_checks::same_worktree(at, &l.path, path) {
            Ok(worktree_checks::Match::Yes) => return Listing::Listed,
            Ok(worktree_checks::Match::No) => {}
            Ok(worktree_checks::Match::Unsure) => {
                return cannot(format!(
                    "git lists {}, which differs from {} only in letter case",
                    l.path,
                    path.display()
                ));
            }
            Err(e) => return cannot(format!("matching the worktree list: {e}")),
        }
    }
    Listing::NotListed
}

/// Whether git still lists the worktree at `path`. Kept until lanes D and
/// E call [`worktree_listing`]; it has no file-system port, so it can
/// prove "not listed" only when nothing but text needs comparing, and
/// answers an error ("cannot tell") otherwise. Lane C2.
///
/// # Errors
/// `BROT103` when git fails or the answer cannot be told.
pub fn worktree_listed(
    common_dir: &Path,
    path: &Path,
    git: &dyn GitRunPort,
) -> Result<bool, BrotError> {
    match worktree_listing(common_dir, path, git, &NoFs) {
        Listing::Listed => Ok(true),
        Listing::NotListed => Ok(false),
        Listing::CannotTell(e) => Err(e),
    }
}

/// An `FsAtPort` that can read nothing: every identity is unknown, so
/// only an exact text match decides.
struct NoFs;

fn no_fs() -> std::io::Error {
    std::io::Error::other("no file-system port for this read")
}

impl FsAtPort for NoFs {
    fn open_dir(&self, _: &Path) -> std::io::Result<DirId> {
        Err(no_fs())
    }
    fn open_dir_at(&self, _: DirId, _: &OsStr) -> std::io::Result<DirId> {
        Err(no_fs())
    }
    fn close(&self, _: DirId) {}
    fn stat_dir(&self, _: DirId) -> std::io::Result<EntryStat> {
        Err(no_fs())
    }
    fn stat_at(&self, _: DirId, _: &OsStr) -> std::io::Result<Option<EntryStat>> {
        Err(no_fs())
    }
    fn list(&self, _: DirId) -> std::io::Result<Vec<OsString>> {
        Err(no_fs())
    }
    fn read_link_at(&self, _: DirId, _: &OsStr) -> std::io::Result<OsString> {
        Err(no_fs())
    }
    fn read_file_at(&self, _: DirId, _: &OsStr, _: usize) -> std::io::Result<Vec<u8>> {
        Err(no_fs())
    }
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
