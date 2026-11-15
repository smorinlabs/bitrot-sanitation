//! The stale-entry plan of a `gone` worktree git still lists (design §6.2
//! "Stale entry"). Lane C2.
//!
//! Every row of the design's table is answered from the administrative
//! entry `<common-dir>/worktrees/<entry>` alone. brot makes no git call
//! inside the entry's `modules/` directory; cleaning an entry that holds
//! submodule repositories is deferred to project P12 and refuses.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use super::worktree_checks::{Target, io_err, run_ok};
use crate::clean::model::{Refusal, RefusalKey};
use crate::error::{BrotError, ErrorCode};
use crate::ports::{FileId, FileKind, FsAtPort, OpenDir};
use crate::types::CheckPorts;

/// The largest `gitdir` file brot reads.
const GITDIR_MAX: usize = 64 * 1024;

/// The entry under `<common>/worktrees/` whose `gitdir` file names
/// `<listed>/.git`, where `listed` is the path exactly as `git worktree
/// list` printed it (git derives that path from the same file).
///
/// # Errors
/// `BROT101` when the entries cannot be read; `BROT103` when no entry, or
/// more than one, names the worktree.
pub(crate) fn find_entry(
    at: &dyn FsAtPort,
    common: &Path,
    listed: &str,
) -> Result<PathBuf, BrotError> {
    let root = common.join("worktrees");
    let dir = OpenDir::open(at, &root).map_err(|e| io_err("opening the worktree entries", &e))?;
    let want = format!("{listed}/.git");
    let mut found = Vec::new();
    for name in at
        .list(dir.id())
        .map_err(|e| io_err("listing the worktree entries", &e))?
    {
        let entry = match dir.open_at(&name) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotADirectory => continue,
            Err(e) => return Err(io_err("opening a worktree entry", &e)),
        };
        let text = match at.read_file_at(entry.id(), OsStr::new("gitdir"), GITDIR_MAX) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(io_err("reading a worktree entry's gitdir file", &e)),
        };
        let text = String::from_utf8_lossy(&text);
        if text.trim_end_matches(['\n', '\r']) == want {
            found.push(root.join(name));
        }
    }
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(BrotError::new(
            ErrorCode::ExternalTool,
            format!("no entry under {} names {listed}", root.display()),
        )),
        _ => Err(BrotError::new(
            ErrorCode::ExternalTool,
            format!(
                "more than one entry under {} names {listed}",
                root.display()
            ),
        )),
    }
}

/// The rows of the stale-entry table that the shared checks do not cover:
/// staged changes in the entry's index (`dirty-tree`) and a `modules/`
/// directory that is not empty (`submodules`, not clearable here).
pub(crate) fn checks(
    target: &Target,
    head: Option<&str>,
    ports: &CheckPorts<'_>,
    refusals: &mut Vec<Refusal>,
) -> Result<(), BrotError> {
    if head.is_some() {
        let staged = staged(ports, &target.entry)?;
        if !staged.is_empty() {
            refusals.push(Refusal {
                key: RefusalKey::DirtyTree,
                message: format!(
                    "the entry of the removed worktree {} holds staged changes that no commit \
                     holds",
                    target.path.display()
                ),
                evidence: staged,
            });
        }
    }
    // Not a row of the design's stale-entry table; raised as for a live
    // worktree, the reading that deletes less (lane C2 hand-back). It reads
    // the repository, not the directory.
    if head.is_some() {
        let out = run_ok(
            ports.git,
            &target.entry,
            None,
            &["rev-list", "HEAD", "--not", "--remotes"],
        )?;
        let commits = super::worktree_checks::lines(&out.stdout);
        if !commits.is_empty() {
            refusals.push(Refusal {
                key: RefusalKey::UnpushedCommits,
                message: format!(
                    "HEAD of the removed worktree {} has commits on no remote-tracking ref",
                    target.path.display()
                ),
                evidence: commits,
            });
        }
    }
    if let Some(what) = modules_not_empty(ports.at, &target.entry)? {
        let p = target.path.display();
        refusals.push(Refusal {
            key: RefusalKey::Submodules,
            message: format!(
                "the entry of the removed worktree {p} holds submodule repositories ({what}); \
                 no override clears this for a stale entry. Look at what {} holds, then drop the \
                 entry with git: `git worktree remove {p}`, or `git worktree prune` (which drops \
                 every stale entry of the repository)",
                target.entry.join("modules").display()
            ),
            evidence: vec![target.entry.join("modules").display().to_string()],
        });
    }
    Ok(())
}

/// The staged paths: `git --git-dir=<entry> diff-index --cached
/// --name-status -z HEAD`, as `<status> <path>`.
///
/// # Errors
/// `BROT103`: a call that fails stops the clean and never passes.
pub(crate) fn staged(ports: &CheckPorts<'_>, entry: &Path) -> Result<Vec<String>, BrotError> {
    let out = run_ok(
        ports.git,
        entry,
        Some(entry),
        &["diff-index", "--cached", "--name-status", "-z", "HEAD"],
    )?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut fields = text.split('\0').filter(|f| !f.is_empty());
    let mut paths = Vec::new();
    while let Some(status) = fields.next() {
        let renamed = status.starts_with('R') || status.starts_with('C');
        let Some(path) = fields.next() else {
            return Err(BrotError::new(
                ErrorCode::ExternalTool,
                format!("git diff-index printed '{status}' without a path"),
            ));
        };
        let path = if renamed {
            fields.next().unwrap_or(path)
        } else {
            path
        };
        paths.push(format!("{status} {path}"));
    }
    Ok(paths)
}

/// Whether `<entry>/modules` holds anything: `None` when it is absent or
/// an empty directory; otherwise what it is. A file, a symbolic link, a
/// directory with an entry and a directory that cannot be listed all count.
/// The stale-entry plan: no submodule is checked out, so nothing there is
/// accounted for.
///
/// # Errors
/// `BROT101` when the entry itself cannot be read.
pub(crate) fn modules_not_empty(
    at: &dyn FsAtPort,
    entry: &Path,
) -> Result<Option<String>, BrotError> {
    unaccounted_modules(at, entry, &[])
}

/// The deepest `modules/` nesting brot reads before it refuses.
const MODULES_DEPTH: usize = 32;

/// What in `<entry>/modules` no checked-out, initialized submodule accounts
/// for, under the rules of [`modules_not_empty`]. `accounted` holds the
/// identities of the git directories that the `.git` files of the live
/// worktree's initialized submodules name. Such a repository is accepted,
/// and so is its own `modules/` when everything there is accounted for
/// too; a directory that only leads to accepted repositories (a submodule
/// named `a/b`) is accepted. Everything else counts: another repository,
/// an empty directory, a file, a symbolic link, anything unreadable.
///
/// # Errors
/// `BROT101` when the entry itself cannot be read.
pub(crate) fn unaccounted_modules(
    at: &dyn FsAtPort,
    entry: &Path,
    accounted: &[FileId],
) -> Result<Option<String>, BrotError> {
    let dir = OpenDir::open(at, entry).map_err(|e| io_err("opening the worktree's entry", &e))?;
    Ok(modules_in(at, &dir, &entry.join("modules"), accounted, 0))
}

/// The `modules` entry of the open git directory `parent`, whose path is
/// `path`: `None` when absent, an empty directory, or fully accounted for.
fn modules_in(
    at: &dyn FsAtPort,
    parent: &OpenDir<'_>,
    path: &Path,
    accounted: &[FileId],
    depth: usize,
) -> Option<String> {
    let name = OsStr::new("modules");
    let shown = path.display();
    let stat = match at.stat_at(parent.id(), name) {
        Ok(s) => s,
        Err(_) => return Some(format!("{shown} cannot be read")),
    };
    match stat.map(|s| s.kind) {
        None => None,
        Some(FileKind::Dir) => match parent.open_at(name) {
            Ok(m) => match at.list(m.id()) {
                Ok(names) if names.is_empty() => None,
                Ok(names) => names
                    .iter()
                    .find_map(|n| repository_in(at, &m, &path.join(n), n, accounted, depth)),
                Err(_) => Some(format!("{shown} cannot be listed")),
            },
            Err(_) => Some(format!("{shown} cannot be listed")),
        },
        Some(FileKind::Symlink) => Some(format!("{shown} is a symbolic link")),
        Some(_) => Some(format!("{shown} is not a directory")),
    }
}

/// One entry under a `modules/` directory: `None` when it is an accepted
/// repository (see [`unaccounted_modules`]) or leads only to accepted ones.
fn repository_in(
    at: &dyn FsAtPort,
    dir: &OpenDir<'_>,
    path: &Path,
    name: &OsStr,
    accounted: &[FileId],
    depth: usize,
) -> Option<String> {
    let shown = path.display();
    if depth >= MODULES_DEPTH {
        return Some(format!("{shown} is nested too deep to read"));
    }
    let stat = match at.stat_at(dir.id(), name) {
        Ok(Some(s)) => s,
        Ok(None) => return Some(format!("{shown} changed while it was read")),
        Err(_) => return Some(format!("{shown} cannot be read")),
    };
    if stat.kind != FileKind::Dir {
        return Some(format!("{shown} is not a repository directory"));
    }
    let Ok(child) = dir.open_at(name) else {
        return Some(format!("{shown} cannot be opened"));
    };
    if accounted.contains(&stat.id) {
        return modules_in(at, &child, &path.join("modules"), accounted, depth + 1);
    }
    let names = match at.list(child.id()) {
        Ok(n) => n,
        Err(_) => return Some(format!("{shown} cannot be listed")),
    };
    if names.is_empty() || names.iter().any(|n| n == "HEAD") {
        return Some(format!(
            "{shown} holds a repository, or is empty, and no checked-out submodule accounts for it"
        ));
    }
    names
        .iter()
        .find_map(|n| repository_in(at, &child, &path.join(n), n, accounted, depth + 1))
}
