//! Ignored and reversible nested-repository engine (P25, design §6.2, §9.1, §9.6).
//!
//! Provides:
//! - component-wise, exact-case gitignore ancestor matching (`enclosing_ignored_dir`);
//! - structural hazard checks on candidate nested repositories and their
//!   initialized nested submodules (`worktrees/`, paused operations, hardened
//!   `reftable/` pseudo-ref queries via `BoundedGit`, and unaccounted `modules/`);
//! - bounded `O_NOFOLLOW` scanning of surviving sibling worktrees for
//!   `objects/info/alternates` borrowers;
//! - borrower-first topological ordering for multi-worktree clean batches.

use std::collections::{BTreeSet, HashSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};

use super::stale_entry;
use super::worktree_checks::{
    OPERATION_REFS, dir_identity, list_worktrees, operation_names, operations_in_progress,
    stat_path,
};
use crate::clean::deny::{Key, key, normalize};
use crate::error::BrotError;
use crate::ports::{FileId, FileKind, FsAtPort, FsPort, GitCall, GitClass, GitEnd, OpenDir};
use crate::types::CheckPorts;

/// Maximum `objects/info/alternates` file size brot reads before failing closed.
const ALTERNATES_MAX: usize = 256 * 1024;

/// Maximum `.git` gitfile size brot reads when resolving sibling git directories.
const GIT_FILE_MAX: usize = 4096;

/// Maximum directory depth when scanning a sibling peer for `objects/info/alternates`.
const MAX_SCAN_DEPTH: usize = 64;

fn is_absent(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// Match a nested repository's relative path `rel` against lossless valid-UTF-8
/// ignored entries from `git status --porcelain=v2 -z --ignored=matching`.
///
/// Lifting-protection invariant (§9.1): comparison is component-wise and exact
/// case. Any non-UTF-8 path, `U+FFFD` replacement character, empty path,
/// leading slash, or `.`/`..` component fails closed (`None`). Only ignored
/// directory entries (ending in `/`) can enclose a repository.
///
/// Returns the longest matching ignored directory entry (including its trailing `/`).
#[must_use]
pub(crate) fn enclosing_ignored_dir(rel: &Path, ignored_exact: &[Vec<u8>]) -> Option<String> {
    let rel_str = rel.to_str()?;
    if rel_str.is_empty() || rel_str.contains('\u{FFFD}') {
        return None;
    }
    let mut rel_parts: Vec<&str> = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(s) => {
                let s = s.to_str()?;
                if s.is_empty() || s.contains('\u{FFFD}') {
                    return None;
                }
                rel_parts.push(s);
            }
            _ => return None,
        }
    }
    if rel_parts.is_empty() {
        return None;
    }

    let mut best: Option<(usize, &str)> = None;
    for raw in ignored_exact {
        let Ok(entry) = std::str::from_utf8(raw) else {
            continue;
        };
        if entry.contains('\u{FFFD}') || entry.starts_with('/') {
            continue;
        }
        let Some(trimmed) = entry.strip_suffix('/') else {
            // An ignored plain file (no trailing `/`) never encloses a directory.
            continue;
        };
        if trimmed.is_empty() {
            continue;
        }
        let ig_parts: Vec<&str> = trimmed.split('/').collect();
        if ig_parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == "..")
        {
            continue;
        }
        if rel_parts.len() >= ig_parts.len() && rel_parts[..ig_parts.len()] == ig_parts[..] {
            let depth = ig_parts.len();
            if best.is_none_or(|(d, _)| depth > d) {
                best = Some((depth, entry));
            }
        }
    }
    best.map(|(_, entry)| entry.to_owned())
}

/// A deferred linked worktree candidate inside a gitignored directory of a
/// live worktree plan, awaiting mutual verification against a candidate
/// repository in the same enclosing ignored directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeferredLinkedWorktree {
    /// Path relative to the outer plan root.
    pub rel: PathBuf,
    /// Absolute path to the linked worktree root `W`.
    pub abs: PathBuf,
    /// Longest matching enclosing gitignored directory (e.g. `target/`).
    pub ignored_dir: String,
    /// Directory identity of `W`.
    pub wt_id: FileId,
    /// Directory identity of the administrative entry `real_T`.
    pub entry_id: FileId,
    /// Directory identity of the common git directory `real_C`.
    pub common_id: FileId,
}

/// One deferred linked worktree matched to a candidate nested repository,
/// passed to [`check_repo_hazards`] for mutual verification against
/// `<repo_git_dir>/worktrees/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AccountedWorktree {
    /// Path relative to the outer plan root.
    pub rel: PathBuf,
    /// Absolute path to the linked worktree root `W`.
    pub abs: PathBuf,
    /// Directory identity of `W`.
    pub wt_id: FileId,
    /// Directory identity of the administrative entry `real_T`.
    pub entry_id: FileId,
}

/// Outcome of [`check_repo_hazards`].
#[derive(Debug, Default)]
pub(crate) struct RepoHazards {
    /// Hard safety hazards (`DenialKind::RepositoryHazard`).
    pub hazards: Vec<String>,
    /// Accounted worktrees whose entry under `<repo_git_dir>/worktrees/` validly
    /// resolved back to `W`.
    pub matched_worktrees: Vec<AccountedWorktree>,
    /// Subset of `matched_worktrees` whose administrative entry passed every
    /// lock, paused-operation, reftable, and `modules/` check.
    pub verified_worktrees: Vec<AccountedWorktree>,
}

/// Safely resolve a linked worktree `W` inside a gitignored directory of a
/// live worktree plan to `(wt_id, entry_id, common_id)`. Returns `None` on
/// any error, symlink, oversized file, non-UTF-8 content, target mismatch,
/// or structural anomaly so callers fail closed with `DenialKind::LinkedWorktree`.
pub(crate) fn resolve_deferred_linked_worktree(
    at: &dyn FsAtPort,
    fs: &dyn FsPort,
    rel_dir: &Path,
    dir: &Path,
    classified_target: &Path,
    ignored_dir: String,
) -> Option<DeferredLinkedWorktree> {
    // 1. Open W with O_NOFOLLOW and read W/.git (must be a regular File).
    let open_w = OpenDir::open(at, dir).ok()?;
    let wt_id = at.stat_dir(open_w.id()).ok()?.id;
    let dot_git_stat = at.stat_at(open_w.id(), OsStr::new(".git")).ok()??;
    if dot_git_stat.kind != FileKind::File {
        return None;
    }
    let bytes = at
        .read_file_at(open_w.id(), OsStr::new(".git"), GIT_FILE_MAX + 1)
        .ok()?;
    if bytes.len() > GIT_FILE_MAX {
        return None;
    }
    let text = std::str::from_utf8(&bytes).ok()?;
    let trimmed = text.trim_end_matches(['\r', '\n']);
    if trimmed.contains(['\r', '\n', '\0']) {
        return None;
    }
    let rest = trimmed.strip_prefix("gitdir:")?;
    let gitdir_str = rest.trim();
    if gitdir_str.is_empty() {
        return None;
    }

    // 2. Resolve gitdir target relative to W without collapsing `..` before
    //    `realpath`, and verify it agrees with `classify_git_file`'s target.
    let gitdir_p = Path::new(gitdir_str);
    let raw_t = if gitdir_p.is_absolute() {
        gitdir_p.to_path_buf()
    } else {
        dir.join(gitdir_p)
    };
    let real_t = fs.realpath(&raw_t).ok()?;
    let real_classified = fs.realpath(classified_target).ok()?;
    if real_t != real_classified {
        return None;
    }

    // 3. Open real_T with O_NOFOLLOW, verify `commondir` is a regular File
    //    (not a symlink), read bounded, parse trimmed non-empty UTF-8 path,
    //    and resolve relative to real_T without collapsing `..` before realpath.
    let open_t = OpenDir::open(at, &real_t).ok()?;
    let entry_id = at.stat_dir(open_t.id()).ok()?.id;
    let commondir_stat = at.stat_at(open_t.id(), OsStr::new("commondir")).ok()??;
    if commondir_stat.kind != FileKind::File {
        return None;
    }
    let cbytes = at
        .read_file_at(open_t.id(), OsStr::new("commondir"), GIT_FILE_MAX + 1)
        .ok()?;
    if cbytes.len() > GIT_FILE_MAX {
        return None;
    }
    let ctext = std::str::from_utf8(&cbytes).ok()?;
    let ctrimmed = ctext.trim_end_matches(['\r', '\n']);
    if ctrimmed.is_empty() || ctrimmed.contains(['\r', '\n', '\0']) {
        return None;
    }
    let cpath = Path::new(ctrimmed);
    let raw_c = if cpath.is_absolute() {
        cpath.to_path_buf()
    } else {
        real_t.join(cpath)
    };
    let real_c = fs.realpath(&raw_c).ok()?;

    // 4. Verify real_T sits directly inside real_C/worktrees (real_C,
    //    worktrees/, and the entry must all be regular directories opened
    //    O_NOFOLLOW, and stat_at identity under real_C/worktrees matches entry_id).
    let worktrees_dir = real_c.join("worktrees");
    if real_t.parent() != Some(worktrees_dir.as_path()) {
        return None;
    }
    let entry_name = real_t.file_name()?;
    let open_c = OpenDir::open(at, &real_c).ok()?;
    let common_id = at.stat_dir(open_c.id()).ok()?.id;
    let wts_stat = at.stat_at(open_c.id(), OsStr::new("worktrees")).ok()??;
    if wts_stat.kind != FileKind::Dir {
        return None;
    }
    let open_wts = open_c.open_at(OsStr::new("worktrees")).ok()?;
    let entry_stat = at.stat_at(open_wts.id(), entry_name).ok()??;
    if entry_stat.kind != FileKind::Dir || entry_stat.id != entry_id {
        return None;
    }

    Some(DeferredLinkedWorktree {
        rel: rel_dir.to_path_buf(),
        abs: dir.to_path_buf(),
        ignored_dir,
        wt_id,
        entry_id,
        common_id,
    })
}

fn check_reftable_operations(
    ports: &CheckPorts<'_>,
    git_dir: &Path,
    prefix: &str,
    hazards: &mut Vec<String>,
) {
    let has_reftable = !matches!(stat_path(ports.at, &git_dir.join("reftable")), Ok(None));
    if !has_reftable {
        return;
    }
    for pseudo in OPERATION_REFS {
        let call = GitCall {
            cwd: git_dir,
            git_dir: Some(git_dir),
            config: &[("core.hooksPath", "/dev/null")],
            args: &["show-ref", "--exists", pseudo],
            stdin: None,
            class: GitClass::Read,
        };
        match ports.git.run(&call) {
            Ok(out) => match out.end {
                GitEnd::Exit(2) => {}
                GitEnd::Exit(0) => {
                    hazards.push(format!(
                        "{prefix}operation in progress ({pseudo} in reftable)"
                    ));
                }
                other => {
                    let stderr = String::from_utf8_lossy(&out.stderr);
                    let stderr = stderr.trim();
                    let detail = if stderr.is_empty() {
                        format!("{other:?}")
                    } else {
                        format!("{other:?}: {stderr}")
                    };
                    hazards.push(format!(
                        "{prefix}could not verify reftable pseudo-ref {pseudo} ({detail})"
                    ));
                }
            },
            Err(e) => {
                hazards.push(format!(
                    "{prefix}could not run git to verify reftable pseudo-ref {pseudo} ({e})"
                ));
            }
        }
    }
}

/// Strictly resolve `<entry>/gitdir`: regular file (not a symlink), bounded,
/// valid single-line UTF-8 ending in `/.git`, resolved relative to `entry_path`
/// without pre-collapsing `..` before `realpath`, pointing to an existing
/// directory on disk.
fn resolve_worktree_entry_gitdir(
    at: &dyn FsAtPort,
    fs: &dyn FsPort,
    open_entry: &OpenDir<'_>,
    entry_path: &Path,
) -> Result<(PathBuf, FileId), String> {
    let stat = at
        .stat_at(open_entry.id(), OsStr::new("gitdir"))
        .map_err(|e| format!("cannot stat gitdir ({e})"))?
        .ok_or_else(|| "missing gitdir file".to_owned())?;
    if stat.kind != FileKind::File {
        return Err("gitdir is not a regular file".to_owned());
    }
    let bytes = at
        .read_file_at(open_entry.id(), OsStr::new("gitdir"), GIT_FILE_MAX + 1)
        .map_err(|e| format!("cannot read gitdir ({e})"))?;
    if bytes.len() > GIT_FILE_MAX {
        return Err(format!("gitdir exceeds {GIT_FILE_MAX} bytes"));
    }
    let text =
        std::str::from_utf8(&bytes).map_err(|_| "gitdir contains non-UTF-8 bytes".to_owned())?;
    let trimmed = text.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() || trimmed.contains(['\r', '\n', '\0']) {
        return Err("gitdir is empty or multi-line".to_owned());
    }
    let wt_str = trimmed
        .strip_suffix("/.git")
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("gitdir does not end in '/.git': {trimmed}"))?;
    let wt_p = Path::new(wt_str);
    let raw_w = if wt_p.is_absolute() {
        wt_p.to_path_buf()
    } else {
        entry_path.join(wt_p)
    };
    let real_w = fs.realpath(&raw_w).map_err(|e| {
        format!(
            "worktree target {} cannot be resolved ({e})",
            raw_w.display()
        )
    })?;
    let wt_id = dir_identity(at, &real_w)
        .map_err(|e| format!("cannot inspect worktree {} ({e})", real_w.display()))?
        .ok_or_else(|| {
            format!(
                "worktree {} does not exist or is not a directory",
                real_w.display()
            )
        })?;
    Ok((real_w, wt_id))
}

fn check_worktrees_dir(
    ports: &CheckPorts<'_>,
    git_dir: &Path,
    prefix: &str,
    accounted_worktrees: &[AccountedWorktree],
    hazards: &mut Vec<String>,
) -> (Vec<AccountedWorktree>, Vec<AccountedWorktree>) {
    let mut matched_all = Vec::new();
    let mut verified_all = Vec::new();
    let wts_path = git_dir.join("worktrees");
    let open_git = match OpenDir::open(ports.at, git_dir) {
        Ok(d) => d,
        Err(e) => {
            hazards.push(format!("{prefix}cannot inspect worktrees/ ({e})"));
            return (matched_all, verified_all);
        }
    };
    let open_wts = match ports.at.stat_at(open_git.id(), OsStr::new("worktrees")) {
        Ok(None) => return (matched_all, verified_all),
        Ok(Some(s)) if s.kind == FileKind::Dir => match open_git.open_at(OsStr::new("worktrees")) {
            Ok(d) => d,
            Err(e) => {
                hazards.push(format!("{prefix}cannot open worktrees/ ({e})"));
                return (matched_all, verified_all);
            }
        },
        Ok(Some(_)) => {
            hazards.push(format!(
                "{prefix}repository has non-directory worktrees/ entry ({})",
                wts_path.display()
            ));
            return (matched_all, verified_all);
        }
        Err(e) => {
            hazards.push(format!("{prefix}cannot inspect worktrees/ ({e})"));
            return (matched_all, verified_all);
        }
    };
    let mut names = match ports.at.list(open_wts.id()) {
        Ok(n) => n,
        Err(e) => {
            hazards.push(format!("{prefix}cannot list worktrees/ ({e})"));
            return (matched_all, verified_all);
        }
    };
    names.sort();
    if names.is_empty() {
        return (matched_all, verified_all);
    }
    if accounted_worktrees.is_empty() {
        let mut labels = Vec::with_capacity(names.len());
        for name in &names {
            let entry_path = wts_path.join(name);
            let label = open_wts
                .open_at(name)
                .ok()
                .and_then(|d| {
                    resolve_worktree_entry_gitdir(ports.at, ports.local.fs, &d, &entry_path)
                        .ok()
                        .map(|(w, _)| w)
                })
                .or_else(|| {
                    open_wts.open_at(name).ok().and_then(|d| {
                        read_worktree_entry_gitdir(ports.at, ports.local.fs, &d, &entry_path)
                    })
                })
                .unwrap_or(entry_path);
            labels.push(label.display().to_string());
        }
        hazards.push(format!(
            "{prefix}repository has linked worktree(s): {}",
            labels.join(", ")
        ));
        return (matched_all, verified_all);
    }

    for name in names {
        let entry_path = wts_path.join(&name);
        let entry_stat = match ports.at.stat_at(open_wts.id(), &name) {
            Ok(Some(s)) if s.kind == FileKind::Dir => s,
            Ok(Some(_)) => {
                hazards.push(format!(
                    "{prefix}linked worktree entry {} is not a directory",
                    entry_path.display()
                ));
                continue;
            }
            Ok(None) => {
                hazards.push(format!(
                    "{prefix}linked worktree entry {} disappeared during inspection",
                    entry_path.display()
                ));
                continue;
            }
            Err(e) => {
                hazards.push(format!(
                    "{prefix}cannot inspect linked worktree entry {} ({e})",
                    entry_path.display()
                ));
                continue;
            }
        };
        let entry_id = entry_stat.id;
        let open_e = match open_wts.open_at(&name) {
            Ok(d) => d,
            Err(e) => {
                hazards.push(format!(
                    "{prefix}cannot open linked worktree entry {} ({e})",
                    entry_path.display()
                ));
                continue;
            }
        };

        let matched =
            match resolve_worktree_entry_gitdir(ports.at, ports.local.fs, &open_e, &entry_path) {
                Ok((real_w, wt_id)) => {
                    if let Some(aw) = accounted_worktrees
                        .iter()
                        .find(|aw| aw.wt_id == wt_id && aw.entry_id == entry_id)
                    {
                        Some(aw.clone())
                    } else {
                        hazards.push(format!(
                            "{prefix}repository has unaccounted linked worktree {} ({})",
                            real_w.display(),
                            entry_path.display()
                        ));
                        None
                    }
                }
                Err(reason) => {
                    hazards.push(format!(
                        "{prefix}repository has unverifiable linked worktree entry {} ({reason})",
                        entry_path.display()
                    ));
                    None
                }
            };

        let Some(aw) = matched else {
            continue;
        };
        let wt_label = aw.abs.display().to_string();
        let mut entry_ok = true;

        // 1. Not locked.
        match ports.at.stat_at(open_e.id(), OsStr::new("locked")) {
            Ok(None) => {}
            Ok(Some(_)) => {
                entry_ok = false;
                hazards.push(format!("{prefix}linked worktree {wt_label} is locked"));
            }
            Err(e) => {
                entry_ok = false;
                hazards.push(format!(
                    "{prefix}cannot inspect lock on linked worktree {wt_label} ({e})"
                ));
            }
        }

        // 2. No paused git operations.
        match operations_in_progress(ports.at, &entry_path) {
            Ok(ops) if !ops.is_empty() => {
                entry_ok = false;
                let what = operation_names(ports.at, &entry_path, &ops)
                    .unwrap_or_else(|_| "a paused git operation".to_owned());
                hazards.push(format!(
                    "{prefix}linked worktree {wt_label} has operation in progress ({what})"
                ));
            }
            Ok(_) => {}
            Err(e) => {
                entry_ok = false;
                hazards.push(format!(
                    "{prefix}cannot inspect paused operations on linked worktree {wt_label} ({})",
                    e.message
                ));
            }
        }

        // 3. Hardened `reftable/` pseudo-ref checks if E/reftable exists.
        let wt_prefix = format!("{prefix}linked worktree {wt_label}: ");
        let before = hazards.len();
        check_reftable_operations(ports, &entry_path, &wt_prefix, hazards);
        if hazards.len() > before {
            entry_ok = false;
        }

        // 4. No unaccounted `modules/` in the linked worktree entry.
        match stale_entry::unaccounted_modules(ports.at, &entry_path, &[]) {
            Ok(None) => {}
            Ok(Some(what)) => {
                entry_ok = false;
                hazards.push(format!(
                    "{prefix}linked worktree {wt_label} has unaccounted repository in modules/: {what}"
                ));
            }
            Err(e) => {
                entry_ok = false;
                hazards.push(format!(
                    "{prefix}cannot inspect modules/ on linked worktree {wt_label} ({})",
                    e.message
                ));
            }
        }

        matched_all.push(aw.clone());
        if entry_ok {
            verified_all.push(aw);
        }
    }
    (matched_all, verified_all)
}

/// Hard safety hazards on a candidate nested repository and all of its
/// initialized nested submodules (P25):
/// - unaccounted repositories under `<repo_git_dir>/modules/`;
/// - `<git_dir>/worktrees/` entries on the repo not mutually accounted for by
///   `accounted_worktrees` (or any entry that is locked, paused, reftable-paused,
///   unverifiable, symlinked, or holds `modules/`), and ANY non-empty
///   `<sub_git_dir>/worktrees/` on any nested submodule;
/// - paused operation markers (`rebase-merge`, `MERGE_HEAD`, etc.) on the repo
///   or any nested submodule;
/// - paused or unreadable `reftable/` pseudo-refs (`CHERRY_PICK_HEAD`,
///   `REVERT_HEAD`, `MERGE_AUTOSTASH`), queried via hardened `BoundedGit`
///   (`-c core.hooksPath=/dev/null`, `GitClass::Read`), failing closed on any
///   present pseudo-ref or git error.
///
/// # Errors
/// `BROT101` only when basic filesystem inspection fails unexpectedly.
pub(crate) fn check_repo_hazards(
    ports: &CheckPorts<'_>,
    repo_git_dir: &Path,
    accounted_module_ids: &[FileId],
    sub_git_dirs: &[(String, PathBuf)],
    accounted_worktrees: &[AccountedWorktree],
) -> Result<RepoHazards, BrotError> {
    let mut hazards = Vec::new();
    if let Some(what) =
        stale_entry::unaccounted_modules(ports.at, repo_git_dir, accounted_module_ids)?
    {
        hazards.push(format!("unaccounted repository in modules/: {what}"));
    }

    let mut matched_worktrees = Vec::new();
    let mut verified_worktrees = Vec::new();

    // Check the repository itself and every initialized nested submodule git dir.
    let mut targets: Vec<(Option<&str>, &Path)> = vec![(None, repo_git_dir)];
    for (sub_rel, sub_dir) in sub_git_dirs {
        targets.push((Some(sub_rel.as_str()), sub_dir.as_path()));
    }
    for (label, git_dir) in targets {
        let prefix = label.map_or_else(String::new, |s| format!("nested submodule {s}: "));

        // 1. Inspect worktrees/: only the primary repo may have accounted
        //    self-contained linked worktrees; nested submodules always use `&[]`.
        let allowed: &[AccountedWorktree] = if label.is_none() {
            accounted_worktrees
        } else {
            &[]
        };
        let (matched, verified) =
            check_worktrees_dir(ports, git_dir, &prefix, allowed, &mut hazards);
        if label.is_none() {
            matched_worktrees = matched;
            verified_worktrees = verified;
        }

        // 2. Filesystem paused-operation markers.
        match operations_in_progress(ports.at, git_dir) {
            Ok(ops) if !ops.is_empty() => {
                let what = operation_names(ports.at, git_dir, &ops)
                    .unwrap_or_else(|_| "a paused git operation".to_owned());
                hazards.push(format!("{prefix}operation in progress ({what})"));
            }
            Ok(_) => {}
            Err(e) => {
                hazards.push(format!(
                    "{prefix}cannot inspect paused operations ({})",
                    e.message
                ));
            }
        }

        // 3. Hardened `reftable/` pseudo-ref check (fail closed to BROT505 hazard).
        check_reftable_operations(ports, git_dir, &prefix, &mut hazards);
    }
    Ok(RepoHazards {
        hazards,
        matched_worktrees,
        verified_worktrees,
    })
}

/// One parsed `objects/info/alternates` entry found inside a peer directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AlternateEntry {
    /// Path to the `objects/info/alternates` file itself.
    pub alternates_file: PathBuf,
    /// Raw target object directory (preserving `..` components so symlink
    /// resolution runs before lexical collapsing).
    pub target: PathBuf,
}

/// Parse the contents of a Git `objects/info/alternates` file per
/// `gitrepository-layout(5)`:
/// - blank lines and `#` comment lines are skipped;
/// - lines starting with `"` are parsed as Git C-quoted paths;
/// - relative paths are joined onto `objects_dir` without collapsing `..` so
///   callers resolve symlinks before lexical normalization.
///
/// Fails closed with `Err(reason)` on malformed quotes, bad escapes, or
/// non-UTF-8 bytes.
pub(crate) fn parse_alternates(bytes: &[u8], objects_dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    for raw_line in bytes.split(|&b| b == b'\n') {
        let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        let decoded = if line[0] == b'"' {
            unescape_c_quoted(line)?
        } else {
            std::str::from_utf8(line)
                .map_err(|_| "non-UTF-8 entry in objects/info/alternates".to_owned())?
                .to_owned()
        };
        if decoded.is_empty() {
            continue;
        }
        let p = Path::new(&decoded);
        let raw = if p.is_absolute() {
            p.to_path_buf()
        } else {
            objects_dir.join(p)
        };
        out.push(raw);
    }
    Ok(out)
}

fn unescape_c_quoted(line: &[u8]) -> Result<String, String> {
    if line.len() < 2 || line[0] != b'"' || line[line.len() - 1] != b'"' {
        return Err("malformed quoted line in objects/info/alternates".to_owned());
    }
    let inner = &line[1..line.len() - 1];
    let mut out = Vec::with_capacity(inner.len());
    let mut i = 0;
    while i < inner.len() {
        let b = inner[i];
        if b == b'"' {
            return Err("unescaped quote inside quoted objects/info/alternates entry".to_owned());
        }
        if b != b'\\' {
            out.push(b);
            i += 1;
            continue;
        }
        i += 1;
        if i >= inner.len() {
            return Err("trailing backslash in objects/info/alternates entry".to_owned());
        }
        match inner[i] {
            b'\\' => {
                out.push(b'\\');
                i += 1;
            }
            b'"' => {
                out.push(b'"');
                i += 1;
            }
            b'n' => {
                out.push(b'\n');
                i += 1;
            }
            b'r' => {
                out.push(b'\r');
                i += 1;
            }
            b't' => {
                out.push(b'\t');
                i += 1;
            }
            b'a' => {
                out.push(0x07);
                i += 1;
            }
            b'b' => {
                out.push(0x08);
                i += 1;
            }
            b'f' => {
                out.push(0x0c);
                i += 1;
            }
            b'v' => {
                out.push(0x0b);
                i += 1;
            }
            d @ b'0'..=b'7' => {
                if i + 2 >= inner.len() {
                    return Err("truncated octal escape in objects/info/alternates".to_owned());
                }
                let d1 = inner[i + 1];
                let d2 = inner[i + 2];
                if !(b'0'..=b'7').contains(&d1) || !(b'0'..=b'7').contains(&d2) {
                    return Err("invalid octal escape in objects/info/alternates".to_owned());
                }
                let val =
                    u16::from(d - b'0') * 64 + u16::from(d1 - b'0') * 8 + u16::from(d2 - b'0');
                let byte = u8::try_from(val).map_err(|_| {
                    "octal escape out of byte range in objects/info/alternates".to_owned()
                })?;
                out.push(byte);
                i += 3;
            }
            _ => {
                return Err("unknown escape sequence in objects/info/alternates".to_owned());
            }
        }
    }
    String::from_utf8(out)
        .map_err(|_| "non-UTF-8 quoted entry in objects/info/alternates".to_owned())
}

/// Scan `peer_root` using `O_NOFOLLOW`, staying on one filesystem (`st_dev`),
/// for every `objects/info/alternates` file, skipping `skip_ids` / `skip_path`,
/// following `.git` gitfiles (`gitdir: ...`) to their effective Git directories
/// (bounded by `visited` and `MAX_SCAN_DEPTH`), and pruning Git-internal leaf
/// subtrees (`objects/pack`, `objects/00..ff`, `.git/{refs,logs,hooks,rr-cache,
/// branches,reftable}`).
///
/// Missing `peer_root` (`NotFound` / `NotADirectory`) returns `Ok(vec![])`.
/// Any unreadable `peer_root`, symlinked Git object storage, unreadable
/// `alternates` file, or malformed `alternates` entry returns `Err(reason)` so
/// callers fail closed.
pub(crate) fn scan_alternates(
    at: &dyn FsAtPort,
    fs: &dyn FsPort,
    peer_root: &Path,
    skip_ids: &[FileId],
    skip_path: Option<&Path>,
) -> Result<Vec<AlternateEntry>, String> {
    scan_alternates_inner(at, fs, peer_root, None, skip_ids, skip_path, false)
}

fn scan_alternates_inner(
    at: &dyn FsAtPort,
    fs: &dyn FsPort,
    peer_root: &Path,
    logical_root: Option<&Path>,
    skip_ids: &[FileId],
    skip_path: Option<&Path>,
    force_in_git: bool,
) -> Result<Vec<AlternateEntry>, String> {
    let root_stat = match stat_path(at, peer_root) {
        Ok(Some(s)) if s.kind == FileKind::Dir => s,
        Ok(None) => return Ok(Vec::new()),
        Ok(Some(_)) => return Ok(Vec::new()),
        Err(e) if is_absent(&e) => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!("cannot stat sibling {} ({e})", peer_root.display()));
        }
    };
    if skip_ids.contains(&root_stat.id) || skip_path.is_some_and(|p| p == peer_root) {
        return Ok(Vec::new());
    }
    let dir = match OpenDir::open(at, peer_root) {
        Ok(d) => d,
        Err(e) if is_absent(&e) => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!("cannot open sibling {} ({e})", peer_root.display()));
        }
    };
    let mut entries = Vec::new();
    let mut visited = HashSet::new();
    visited.insert(root_stat.id);
    let in_git = force_in_git
        || peer_root
            .file_name()
            .is_some_and(|n| n.as_encoded_bytes().eq_ignore_ascii_case(b".git"));
    let logical = logical_root.unwrap_or(peer_root);
    scan_dir(
        at,
        fs,
        &dir,
        peer_root,
        logical,
        root_stat.id.dev,
        skip_ids,
        skip_path,
        &mut visited,
        in_git,
        0,
        &mut entries,
    )?;
    Ok(entries)
}

fn parse_gitfile_target(bytes: &[u8], file_path: &Path) -> Result<Option<PathBuf>, String> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| {
        format!(
            "{} contains non-UTF-8 bytes (failing closed)",
            file_path.display()
        )
    })?;
    let trimmed = text.trim_end_matches(['\r', '\n']);
    let Some(rest) = trimmed.strip_prefix("gitdir:") else {
        return Ok(None);
    };
    let target = rest.trim();
    if target.is_empty() {
        return Err(format!(
            "{} has an empty gitdir target (failing closed)",
            file_path.display()
        ));
    }
    Ok(Some(PathBuf::from(target)))
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal recursive scan helper threads walk bounds, logical root, and cycle guard directly"
)]
fn scan_dir(
    at: &dyn FsAtPort,
    fs: &dyn FsPort,
    dir: &OpenDir<'_>,
    path: &Path,
    logical_path: &Path,
    root_dev: u64,
    skip_ids: &[FileId],
    skip_path: Option<&Path>,
    visited: &mut HashSet<FileId>,
    in_git_dir: bool,
    depth: usize,
    out: &mut Vec<AlternateEntry>,
) -> Result<(), String> {
    if depth > MAX_SCAN_DEPTH {
        return Err(format!(
            "directory nesting exceeded {MAX_SCAN_DEPTH} while scanning {} for objects/info/alternates",
            path.display()
        ));
    }
    let names = at
        .list(dir.id())
        .map_err(|e| format!("cannot list {} ({e})", path.display()))?;
    let looks_like_git_dir = in_git_dir
        || (names.iter().any(|n| n == "HEAD")
            && (names.iter().any(|n| n == "refs") || names.iter().any(|n| n == "reftable")));

    for name in &names {
        let bytes = name.as_encoded_bytes();
        if looks_like_git_dir
            && matches!(
                bytes,
                b"refs" | b"logs" | b"hooks" | b"rr-cache" | b"branches" | b"reftable" | b"info"
            )
        {
            continue;
        }
        let stat = match at.stat_at(dir.id(), name) {
            Ok(Some(s)) => s,
            Ok(None) => continue,
            Err(e) => {
                return Err(format!("cannot stat {} ({e})", path.join(name).display()));
            }
        };
        let child_path = path.join(name);
        let child_logical = logical_path.join(name);

        // Safely inspect symlinked object storage (non-recursively) or fail
        // closed when it cannot be verified: Git follows `objects` symlinks
        // when reading loose/packed objects and `objects/info/alternates`.
        if looks_like_git_dir && bytes == b"objects" {
            if stat.kind == FileKind::Symlink {
                read_symlinked_objects_alternates(at, fs, &child_path, &child_logical, out)?;
                continue;
            }
            if stat.kind != FileKind::Dir || stat.id.dev != root_dev {
                return Err(format!(
                    "{} is not a same-filesystem directory (cannot inspect alternates safely)",
                    child_path.display()
                ));
            }
            if skip_ids.contains(&stat.id) || skip_path.is_some_and(|p| p == child_path) {
                continue;
            }
            let child = match dir.open_at(name) {
                Ok(c) => c,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(format!("cannot open {} ({e})", child_path.display()));
                }
            };
            read_objects_alternates(at, fs, &child, &child_path, &child_logical, root_dev, out)?;
            continue;
        }

        let is_dot_git = bytes.eq_ignore_ascii_case(b".git");
        if is_dot_git && stat.kind == FileKind::Symlink {
            return Err(format!(
                "{} is a symlink (cannot inspect alternates safely)",
                child_path.display()
            ));
        }
        if is_dot_git && stat.kind == FileKind::File {
            let file_bytes = at
                .read_file_at(dir.id(), name, GIT_FILE_MAX + 1)
                .map_err(|e| format!("cannot read {} ({e})", child_path.display()))?;
            if file_bytes.len() > GIT_FILE_MAX {
                return Err(format!(
                    "{} exceeds the {} byte read limit (failing closed)",
                    child_path.display(),
                    GIT_FILE_MAX
                ));
            }
            if let Some(target) = parse_gitfile_target(&file_bytes, &child_path)? {
                let raw_gitdir = if target.is_absolute() {
                    target.clone()
                } else {
                    path.join(&target)
                };
                let resolved_gitdir = match fs.realpath(&raw_gitdir) {
                    Ok(real) => Some(real),
                    Err(e) if is_absent(&e) => {
                        if !target.is_absolute() && logical_path != path {
                            let logical_raw = logical_path.join(&target);
                            match fs.realpath(&logical_raw) {
                                Ok(r) => Some(r),
                                Err(e2) if is_absent(&e2) => {
                                    match fs.realpath(&normalize(&logical_raw)) {
                                        Ok(r) => Some(r),
                                        Err(e3) if is_absent(&e3) => None,
                                        Err(e3) => {
                                            return Err(format!(
                                                "cannot resolve gitdir {} from {} ({e3})",
                                                logical_raw.display(),
                                                child_path.display()
                                            ));
                                        }
                                    }
                                }
                                Err(e2) => {
                                    return Err(format!(
                                        "cannot resolve gitdir {} from {} ({e2})",
                                        logical_raw.display(),
                                        child_path.display()
                                    ));
                                }
                            }
                        } else {
                            None
                        }
                    }
                    Err(e) => {
                        return Err(format!(
                            "cannot resolve gitdir {} from {} ({e})",
                            raw_gitdir.display(),
                            child_path.display()
                        ));
                    }
                };
                if let Some(real_gitdir) = resolved_gitdir {
                    let gstat = match stat_path(at, &real_gitdir) {
                        Ok(Some(s)) if s.kind == FileKind::Dir => s,
                        Ok(None) => continue,
                        Ok(Some(_)) => {
                            return Err(format!(
                                "gitdir {} referenced by {} is not a directory (failing closed)",
                                real_gitdir.display(),
                                child_path.display()
                            ));
                        }
                        Err(e) if is_absent(&e) => continue,
                        Err(e) => {
                            return Err(format!(
                                "cannot stat gitdir {} referenced by {} ({e})",
                                real_gitdir.display(),
                                child_path.display()
                            ));
                        }
                    };
                    if skip_ids.contains(&gstat.id)
                        || skip_path.is_some_and(|p| p == real_gitdir)
                        || !visited.insert(gstat.id)
                    {
                        continue;
                    }
                    let gdir = OpenDir::open(at, &real_gitdir).map_err(|e| {
                        format!(
                            "cannot open gitdir {} referenced by {} ({e})",
                            real_gitdir.display(),
                            child_path.display()
                        )
                    })?;
                    // If `real_gitdir` lies inside a quarantined directory copy, map its
                    // logical path back to the restored location so relative alternates
                    // inside nested submodules still resolve accurately.
                    let gitdir_logical = if logical_path != path
                        && let Ok(rel) = real_gitdir.strip_prefix(path)
                    {
                        logical_path.join(rel)
                    } else {
                        real_gitdir.clone()
                    };
                    scan_dir(
                        at,
                        fs,
                        &gdir,
                        &real_gitdir,
                        &gitdir_logical,
                        gstat.id.dev,
                        skip_ids,
                        skip_path,
                        visited,
                        true,
                        depth + 1,
                        out,
                    )?;
                }
            }
            continue;
        }

        if is_dot_git && stat.kind == FileKind::Dir && stat.id.dev != root_dev {
            return Err(format!(
                "{} is on another filesystem (cannot inspect alternates safely)",
                child_path.display()
            ));
        }
        if stat.kind != FileKind::Dir || stat.id.dev != root_dev {
            continue;
        }
        if skip_ids.contains(&stat.id)
            || skip_path.is_some_and(|p| p == child_path)
            || !visited.insert(stat.id)
        {
            continue;
        }
        let child = match dir.open_at(name) {
            Ok(c) => c,
            Err(e) if is_absent(&e) => continue,
            Err(e) => {
                return Err(format!("cannot open {} ({e})", child_path.display()));
            }
        };
        scan_dir(
            at,
            fs,
            &child,
            &child_path,
            &child_logical,
            root_dev,
            skip_ids,
            skip_path,
            visited,
            is_dot_git,
            depth + 1,
            out,
        )?;
    }
    Ok(())
}

/// Inspect a symlinked `objects` entry inside a recognized Git directory
/// without following arbitrary directory trees:
/// - records the resolved target itself (so a direct symlink `objects -> <provider>/objects`
///   is detected as a borrower), and
/// - inspects the single `info/alternates` file under the resolved target;
/// - fails closed if the target cannot be resolved/opened/read or is not a directory.
fn read_symlinked_objects_alternates(
    at: &dyn FsAtPort,
    fs: &dyn FsPort,
    objects_link: &Path,
    logical_objects_path: &Path,
    out: &mut Vec<AlternateEntry>,
) -> Result<(), String> {
    let real_objects = match fs.realpath(objects_link) {
        Ok(r) => r,
        Err(e) if is_absent(&e) => return Ok(()),
        Err(e) => {
            return Err(format!(
                "cannot resolve symlinked {} ({e})",
                objects_link.display()
            ));
        }
    };
    let obj_stat = match stat_path(at, &real_objects) {
        Ok(Some(s)) if s.kind == FileKind::Dir => s,
        Ok(None) => return Ok(()),
        Ok(Some(_)) => {
            return Err(format!(
                "symlinked {} target {} is not a directory (failing closed)",
                objects_link.display(),
                real_objects.display()
            ));
        }
        Err(e) if is_absent(&e) => return Ok(()),
        Err(e) => {
            return Err(format!(
                "cannot stat symlinked {} target {} ({e})",
                objects_link.display(),
                real_objects.display()
            ));
        }
    };
    // Direct symlink into a provider's object store borrows its objects even
    // without an `info/alternates` file.
    out.push(AlternateEntry {
        alternates_file: objects_link.to_path_buf(),
        target: real_objects.clone(),
    });
    let obj_dir = OpenDir::open(at, &real_objects).map_err(|e| {
        format!(
            "cannot open symlinked {} target {} ({e})",
            objects_link.display(),
            real_objects.display()
        )
    })?;
    read_objects_alternates(
        at,
        fs,
        &obj_dir,
        &real_objects,
        logical_objects_path,
        obj_stat.id.dev,
        out,
    )
}

fn read_objects_alternates(
    at: &dyn FsAtPort,
    fs: &dyn FsPort,
    objects_dir: &OpenDir<'_>,
    objects_path: &Path,
    logical_objects_path: &Path,
    root_dev: u64,
    out: &mut Vec<AlternateEntry>,
) -> Result<(), String> {
    let info_entry_path = objects_path.join("info");
    let (info_dir, info_display_path) = match at.stat_at(objects_dir.id(), OsStr::new("info")) {
        Ok(None) => return Ok(()),
        Ok(Some(s)) if s.kind == FileKind::Dir && s.id.dev == root_dev => {
            let d = match objects_dir.open_at(OsStr::new("info")) {
                Ok(d) => d,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => {
                    return Err(format!("cannot open {} ({e})", info_entry_path.display()));
                }
            };
            (d, info_entry_path)
        }
        Ok(Some(s)) if s.kind == FileKind::Symlink => {
            // Git follows a symlinked `objects/info` directory when reading
            // `alternates`: resolve and inspect that single directory without
            // recursing, failing closed if it cannot be verified safely.
            let real_info = match fs.realpath(&info_entry_path) {
                Ok(r) => r,
                Err(e) if is_absent(&e) => return Ok(()),
                Err(e) => {
                    return Err(format!(
                        "cannot resolve symlinked {} ({e})",
                        info_entry_path.display()
                    ));
                }
            };
            match stat_path(at, &real_info) {
                Ok(Some(rs)) if rs.kind == FileKind::Dir => {}
                Ok(None) => return Ok(()),
                Ok(Some(_)) => {
                    return Err(format!(
                        "symlinked {} target {} is not a directory (failing closed)",
                        info_entry_path.display(),
                        real_info.display()
                    ));
                }
                Err(e) if is_absent(&e) => return Ok(()),
                Err(e) => {
                    return Err(format!(
                        "cannot stat symlinked {} target {} ({e})",
                        info_entry_path.display(),
                        real_info.display()
                    ));
                }
            }
            let d = OpenDir::open(at, &real_info).map_err(|e| {
                format!(
                    "cannot open symlinked {} target {} ({e})",
                    info_entry_path.display(),
                    real_info.display()
                )
            })?;
            (d, info_entry_path)
        }
        Ok(Some(_)) => {
            return Err(format!(
                "{} is not a same-filesystem directory (failing closed)",
                info_entry_path.display()
            ));
        }
        Err(e) => {
            return Err(format!("cannot stat {} ({e})", info_entry_path.display()));
        }
    };
    let alt_path = info_display_path.join("alternates");
    match at.stat_at(info_dir.id(), OsStr::new("alternates")) {
        Ok(None) => Ok(()),
        Ok(Some(s)) if s.kind == FileKind::File => {
            let bytes = at
                .read_file_at(info_dir.id(), OsStr::new("alternates"), ALTERNATES_MAX + 1)
                .map_err(|e| format!("cannot read {} ({e})", alt_path.display()))?;
            if bytes.len() > ALTERNATES_MAX {
                return Err(format!(
                    "{} exceeds the {} byte read limit",
                    alt_path.display(),
                    ALTERNATES_MAX
                ));
            }
            let mut targets = parse_alternates(&bytes, logical_objects_path)
                .map_err(|why| format!("{}: {why}", alt_path.display()))?;
            if logical_objects_path != objects_path {
                for phys in parse_alternates(&bytes, objects_path)
                    .map_err(|why| format!("{}: {why}", alt_path.display()))?
                {
                    if !targets.contains(&phys) {
                        targets.push(phys);
                    }
                }
            }
            for target in targets {
                out.push(AlternateEntry {
                    alternates_file: alt_path.clone(),
                    target,
                });
            }
            Ok(())
        }
        Ok(Some(_)) => Err(format!(
            "{} is not a regular file (failing closed)",
            alt_path.display()
        )),
        Err(e) => Err(format!("cannot stat {} ({e})", alt_path.display())),
    }
}

/// One provider repository inside the deletion root that may be referenced by
/// an external `objects/info/alternates` file.
#[derive(Debug, Clone)]
pub(crate) struct ProviderTarget {
    /// Absolute path to the repository root inside the deletion root.
    pub repo_root: PathBuf,
    /// Normalized & realpath ASCII-lowercased keys of `repo_root`.
    pub keys: Vec<Key>,
    /// Relevant directory identities (`repo_root`, `git_dir`, `objects`, and
    /// nested submodule `objects` dirs).
    pub ids: Vec<FileId>,
}

impl ProviderTarget {
    pub(crate) fn new(
        repo_root: PathBuf,
        git_dir: &Path,
        sub_git_dirs: &[(String, PathBuf)],
        fs: &dyn FsPort,
        at: &dyn FsAtPort,
    ) -> Self {
        let norm = normalize(&repo_root);
        let mut keys = vec![key(&norm)];
        if let Ok(real) = fs.realpath(&norm) {
            let rk = key(&real);
            if !keys.contains(&rk) {
                keys.push(rk);
            }
        }
        let mut ids = Vec::new();
        let mut add_id = |p: &Path| {
            if let Ok(Some(id)) = dir_identity(at, p)
                && !ids.contains(&id)
            {
                ids.push(id);
            }
        };
        add_id(&norm);
        add_id(git_dir);
        add_id(&git_dir.join("objects"));
        for (_, sub_git) in sub_git_dirs {
            add_id(sub_git);
            add_id(&sub_git.join("objects"));
        }
        Self {
            repo_root: norm,
            keys,
            ids,
        }
    }

    /// Resolve `target` (preserving `..` before symlink resolution) and test
    /// whether it points into this provider. Fails closed (`Err`) when
    /// resolution fails for any reason other than `NotFound`/`NotADirectory`,
    /// or when a `..` component cannot be resolved against the filesystem on a
    /// non-quarantined path.
    fn matches(&self, target: &Path, fs: &dyn FsPort, at: &dyn FsAtPort) -> Result<bool, String> {
        match fs.realpath(target) {
            Ok(real) => {
                let rk = key(&real);
                if self.keys.iter().any(|pk| rk.starts_with(pk)) {
                    return Ok(true);
                }
                if let Ok(Some(id)) = dir_identity(at, &real)
                    && self.ids.contains(&id)
                {
                    return Ok(true);
                }
                Ok(false)
            }
            Err(e) if is_absent(&e) => {
                let norm = normalize(target);
                let tk = key(&norm);
                if self.keys.iter().any(|pk| tk.starts_with(pk)) {
                    return Ok(true);
                }
                if let Ok(real_norm) = fs.realpath(&norm) {
                    let rk = key(&real_norm);
                    if self.keys.iter().any(|pk| rk.starts_with(pk)) {
                        return Ok(true);
                    }
                    if let Ok(Some(id)) = dir_identity(at, &real_norm)
                        && self.ids.contains(&id)
                    {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            Err(e) => Err(format!(
                "cannot resolve alternate target {} ({e})",
                target.display()
            )),
        }
    }
}

/// A surviving borrower (or unreadable peer) found by [`check_external_borrowers`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BorrowerHit {
    /// Provider repository root inside the deletion root.
    pub provider: PathBuf,
    /// Surviving peer worktree/directory path.
    pub borrower: PathBuf,
    /// `objects/info/alternates` path or failure detail.
    pub detail: String,
    /// Whether this borrower was assumed removed in a `--dry-run` batch preview.
    pub assumed_in_dry_run: bool,
}

/// A brot-registered peer path that may borrow objects from a candidate repo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RegisteredPeer {
    /// Canonical original locator path of the peer worktree or directory.
    pub path: PathBuf,
    /// Common git directory when this peer is a `worktree` object.
    pub repo: Option<PathBuf>,
    /// Held quarantine payload path when this peer is a `Quarantined`
    /// `directory` object.
    pub quarantine_path: Option<PathBuf>,
    /// Whether this peer is a `Quarantined` `directory` object (missing or
    /// unreadable payload fails closed).
    pub quarantined: bool,
}

struct PeerTarget {
    display_path: PathBuf,
    scan_path: PathBuf,
    logical_root: Option<PathBuf>,
    quarantined: bool,
}

fn read_self_worktree_entry_id(
    at: &dyn FsAtPort,
    fs: &dyn FsPort,
    root_norm: &Path,
) -> Option<FileId> {
    let dir = OpenDir::open(at, root_norm).ok()?;
    let stat = at.stat_at(dir.id(), OsStr::new(".git")).ok()??;
    if stat.kind != FileKind::File {
        return None;
    }
    let bytes = at
        .read_file_at(dir.id(), OsStr::new(".git"), GIT_FILE_MAX + 1)
        .ok()?;
    if bytes.len() > GIT_FILE_MAX {
        return None;
    }
    let target = parse_gitfile_target(&bytes, &root_norm.join(".git")).ok()??;
    let raw = if target.is_absolute() {
        target
    } else {
        root_norm.join(target)
    };
    let real = fs.realpath(&raw).ok()?;
    dir_identity(at, &real).ok().flatten()
}

fn read_worktree_entry_gitdir(
    at: &dyn FsAtPort,
    fs: &dyn FsPort,
    entry_dir: &OpenDir<'_>,
    entry_path: &Path,
) -> Option<PathBuf> {
    let bytes = at
        .read_file_at(entry_dir.id(), OsStr::new("gitdir"), GIT_FILE_MAX)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let trimmed = text.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed.strip_suffix("/.git").unwrap_or(trimmed);
    let p = Path::new(stripped);
    if p.is_absolute() {
        Some(p.to_path_buf())
    } else {
        let joined = entry_path.join(p);
        Some(fs.realpath(&joined).unwrap_or_else(|_| normalize(&joined)))
    }
}

fn record_alt_matches(
    ports: &CheckPorts<'_>,
    alts: &[AlternateEntry],
    providers: &[ProviderTarget],
    borrower: &Path,
    detail_suffix: &str,
    assumed: bool,
    hits: &mut Vec<BorrowerHit>,
) {
    let fs = ports.local.fs;
    let at = ports.at;
    for alt in alts {
        for prov in providers {
            match prov.matches(&alt.target, fs, at) {
                Ok(true) => {
                    let detail = if detail_suffix.is_empty() {
                        alt.alternates_file.display().to_string()
                    } else {
                        format!("{}{detail_suffix}", alt.alternates_file.display())
                    };
                    let hit = BorrowerHit {
                        provider: prov.repo_root.clone(),
                        borrower: borrower.to_path_buf(),
                        detail,
                        assumed_in_dry_run: assumed,
                    };
                    if !hits.contains(&hit) {
                        hits.push(hit);
                    }
                }
                Ok(false) => {}
                Err(why) => {
                    if !assumed {
                        let hit = BorrowerHit {
                            provider: prov.repo_root.clone(),
                            borrower: borrower.to_path_buf(),
                            detail: format!("{}: {why}", alt.alternates_file.display()),
                            assumed_in_dry_run: false,
                        };
                        if !hits.contains(&hit) {
                            hits.push(hit);
                        }
                    }
                }
            }
        }
    }
}

/// Check sibling worktrees (from `git worktree list`, the outer common Git
/// directory including its `modules/` and sibling `worktrees/`, and
/// `registered_peers` including held quarantined sibling directories) for
/// `objects/info/alternates` pointing into any `providers`.
///
/// `dry_run_assumed_removed` MUST be empty on every real run and in Step 10b;
/// only `--dry-run` batches pass earlier planned batch peers here so the dry-run
/// preview can show the reordered plan while still recording a clear note.
pub(crate) fn check_external_borrowers(
    ports: &CheckPorts<'_>,
    root_path: &Path,
    outer_common: Option<&Path>,
    providers: &[ProviderTarget],
    registered_peers: &[RegisteredPeer],
    dry_run_assumed_removed: &[PathBuf],
) -> Vec<BorrowerHit> {
    if providers.is_empty() {
        return Vec::new();
    }
    let fs = ports.local.fs;
    let at = ports.at;
    let self_norm = normalize(root_path);
    let self_real = fs.realpath(&self_norm).ok();
    let self_id = dir_identity(at, &self_norm).ok().flatten();
    let self_entry_id = read_self_worktree_entry_id(at, fs, &self_norm);

    let mut skip_ids = Vec::new();
    if let Some(id) = self_id {
        skip_ids.push(id);
    }
    if let Some(id) = self_entry_id
        && !skip_ids.contains(&id)
    {
        skip_ids.push(id);
    }

    let is_self_path = |p: &Path, pid: Option<FileId>, preal: Option<&Path>| -> bool {
        if let (Some(sid), Some(id)) = (self_id, pid) {
            return sid == id;
        }
        p == self_norm || preal.is_some_and(|r| self_real.as_deref() == Some(r))
    };

    // Exact canonical paths and verified FileIds for dry-run assumed-removed
    // peers: lifting a refusal must never ignore case (design §9.1).
    let assumed_paths: Vec<PathBuf> = dry_run_assumed_removed
        .iter()
        .flat_map(|p| {
            let n = normalize(p);
            let mut ps = vec![n.clone()];
            if let Ok(r) = fs.realpath(&n)
                && !ps.contains(&r)
            {
                ps.push(r);
            }
            ps
        })
        .collect();
    let assumed_ids: Vec<FileId> = dry_run_assumed_removed
        .iter()
        .filter_map(|p| dir_identity(at, p).ok().flatten())
        .collect();
    let is_assumed_removed = |peer: &Path| -> bool {
        if dry_run_assumed_removed.is_empty() {
            return false;
        }
        if let Ok(Some(id)) = dir_identity(at, peer)
            && assumed_ids.contains(&id)
        {
            return true;
        }
        let norm = normalize(peer);
        if assumed_paths.contains(&norm) {
            return true;
        }
        fs.realpath(&norm)
            .ok()
            .is_some_and(|r| assumed_paths.contains(&r))
    };

    let mut peers: Vec<PeerTarget> = Vec::new();
    let mut seen_ids: HashSet<FileId> = HashSet::new();
    let mut seen_exact_paths: HashSet<PathBuf> = HashSet::new();
    let push_live_peer = |p: PathBuf,
                          peers: &mut Vec<PeerTarget>,
                          seen_ids: &mut HashSet<FileId>,
                          seen_exact_paths: &mut HashSet<PathBuf>| {
        let norm = normalize(&p);
        let real = fs.realpath(&norm).ok();
        let pid = dir_identity(at, &norm).ok().flatten();
        if is_self_path(&norm, pid, real.as_deref()) {
            return;
        }
        if let Some(id) = pid {
            if !seen_ids.insert(id) {
                return;
            }
        } else {
            let exact = real.unwrap_or_else(|| norm.clone());
            if !seen_exact_paths.insert(exact) {
                return;
            }
        }
        peers.push(PeerTarget {
            display_path: norm.clone(),
            scan_path: norm,
            logical_root: None,
            quarantined: false,
        });
    };

    let mut hits = Vec::new();
    if let Some(common) = outer_common {
        match list_worktrees(ports.git, common) {
            Ok(list) => {
                for l in list {
                    let p = PathBuf::from(l.path);
                    if p.is_absolute() {
                        push_live_peer(p, &mut peers, &mut seen_ids, &mut seen_exact_paths);
                    }
                }
            }
            Err(e) => {
                // Fail closed: if sibling worktrees of a live worktree's repo
                // cannot be listed, we cannot prove no sibling borrows objects.
                hits.push(BorrowerHit {
                    provider: providers[0].repo_root.clone(),
                    borrower: common.to_path_buf(),
                    detail: format!("cannot list sibling worktrees ({})", e.message),
                    assumed_in_dry_run: false,
                });
                return hits;
            }
        }

        // Inspect the outer common git directory: its own `objects/`, its
        // primary-checkout `modules/`, and every sibling worktree's
        // administrative entry under `worktrees/` (excluding `self`'s own entry).
        let common_norm = normalize(common);
        let common_real = fs.realpath(&common_norm).ok();
        let common_id = dir_identity(at, &common_norm).ok().flatten();
        if !is_self_path(&common_norm, common_id, common_real.as_deref())
            && !self_norm.starts_with(&common_norm)
        {
            match OpenDir::open(at, &common_norm) {
                Ok(open_common) => {
                    let common_dev = at.stat_dir(open_common.id()).map(|s| s.id.dev);
                    match common_dev {
                        Ok(cdev) => {
                            // 1. `<common>/objects/info/alternates` (safely verify symlinked objects,
                            //    failing closed if uninspectable or borrowing).
                            let common_obj_path = common_norm.join("objects");
                            match at.stat_at(open_common.id(), OsStr::new("objects")) {
                                Ok(None) => {}
                                Ok(Some(s)) if s.kind == FileKind::Symlink => {
                                    let mut common_alts = Vec::new();
                                    match read_symlinked_objects_alternates(
                                        at,
                                        fs,
                                        &common_obj_path,
                                        &common_obj_path,
                                        &mut common_alts,
                                    ) {
                                        Ok(()) => record_alt_matches(
                                            ports,
                                            &common_alts,
                                            providers,
                                            &common_norm,
                                            "",
                                            false,
                                            &mut hits,
                                        ),
                                        Err(why) => hits.push(BorrowerHit {
                                            provider: providers[0].repo_root.clone(),
                                            borrower: common_norm.clone(),
                                            detail: why,
                                            assumed_in_dry_run: false,
                                        }),
                                    }
                                }
                                Ok(Some(s)) if s.kind == FileKind::Dir && s.id.dev == cdev => {
                                    match open_common.open_at(OsStr::new("objects")) {
                                        Ok(obj_dir) => {
                                            let mut common_alts = Vec::new();
                                            match read_objects_alternates(
                                                at,
                                                fs,
                                                &obj_dir,
                                                &common_obj_path,
                                                &common_obj_path,
                                                cdev,
                                                &mut common_alts,
                                            ) {
                                                Ok(()) => record_alt_matches(
                                                    ports,
                                                    &common_alts,
                                                    providers,
                                                    &common_norm,
                                                    "",
                                                    false,
                                                    &mut hits,
                                                ),
                                                Err(why) => hits.push(BorrowerHit {
                                                    provider: providers[0].repo_root.clone(),
                                                    borrower: common_norm.clone(),
                                                    detail: why,
                                                    assumed_in_dry_run: false,
                                                }),
                                            }
                                        }
                                        Err(e) => hits.push(BorrowerHit {
                                            provider: providers[0].repo_root.clone(),
                                            borrower: common_norm.clone(),
                                            detail: format!(
                                                "cannot open {} ({e})",
                                                common_obj_path.display()
                                            ),
                                            assumed_in_dry_run: false,
                                        }),
                                    }
                                }
                                Ok(Some(_)) => hits.push(BorrowerHit {
                                    provider: providers[0].repo_root.clone(),
                                    borrower: common_norm.clone(),
                                    detail: format!(
                                        "{} is not a same-filesystem directory (cannot inspect alternates safely)",
                                        common_obj_path.display()
                                    ),
                                    assumed_in_dry_run: false,
                                }),
                                Err(e) => hits.push(BorrowerHit {
                                    provider: providers[0].repo_root.clone(),
                                    borrower: common_norm.clone(),
                                    detail: format!(
                                        "cannot stat {} ({e})",
                                        common_obj_path.display()
                                    ),
                                    assumed_in_dry_run: false,
                                }),
                            }

                            // 2. `<common>/modules/` (primary-checkout submodules).
                            let modules_path = common_norm.join("modules");
                            match at.stat_at(open_common.id(), OsStr::new("modules")) {
                                Ok(None) => {}
                                Ok(Some(s)) if s.kind == FileKind::Dir && s.id.dev == cdev => {
                                    match scan_alternates_inner(
                                        at,
                                        fs,
                                        &modules_path,
                                        None,
                                        &skip_ids,
                                        Some(&self_norm),
                                        false,
                                    ) {
                                        Ok(alts) => record_alt_matches(
                                            ports,
                                            &alts,
                                            providers,
                                            &common_norm,
                                            "",
                                            false,
                                            &mut hits,
                                        ),
                                        Err(why) => hits.push(BorrowerHit {
                                            provider: providers[0].repo_root.clone(),
                                            borrower: common_norm.clone(),
                                            detail: why,
                                            assumed_in_dry_run: false,
                                        }),
                                    }
                                }
                                Ok(Some(_)) => hits.push(BorrowerHit {
                                    provider: providers[0].repo_root.clone(),
                                    borrower: common_norm.clone(),
                                    detail: format!(
                                        "{} is not a same-filesystem directory (failing closed)",
                                        modules_path.display()
                                    ),
                                    assumed_in_dry_run: false,
                                }),
                                Err(e) => hits.push(BorrowerHit {
                                    provider: providers[0].repo_root.clone(),
                                    borrower: common_norm.clone(),
                                    detail: format!("cannot stat {} ({e})", modules_path.display()),
                                    assumed_in_dry_run: false,
                                }),
                            }

                            // 3. `<common>/worktrees/<entry>/` (sibling linked-worktree
                            //    submodules, excluding `self`'s own entry).
                            let wts_path = common_norm.join("worktrees");
                            match at.stat_at(open_common.id(), OsStr::new("worktrees")) {
                                Ok(None) => {}
                                Ok(Some(s)) if s.kind == FileKind::Dir && s.id.dev == cdev => {
                                    match open_common.open_at(OsStr::new("worktrees")) {
                                        Ok(wts_dir) => match at.list(wts_dir.id()) {
                                            Ok(entry_names) => {
                                                for name in entry_names {
                                                    let entry_path = wts_path.join(&name);
                                                    let estat = match at
                                                        .stat_at(wts_dir.id(), &name)
                                                    {
                                                        Ok(Some(s)) if s.kind == FileKind::Dir => s,
                                                        Ok(None) => continue,
                                                        Ok(Some(_)) => {
                                                            hits.push(BorrowerHit {
                                                                provider: providers[0]
                                                                    .repo_root
                                                                    .clone(),
                                                                borrower: entry_path,
                                                                detail: "worktree admin entry is not a directory (failing closed)".to_owned(),
                                                                assumed_in_dry_run: false,
                                                            });
                                                            continue;
                                                        }
                                                        Err(e) => {
                                                            hits.push(BorrowerHit {
                                                                provider: providers[0]
                                                                    .repo_root
                                                                    .clone(),
                                                                borrower: entry_path.clone(),
                                                                detail: format!(
                                                                    "cannot stat {} ({e})",
                                                                    entry_path.display()
                                                                ),
                                                                assumed_in_dry_run: false,
                                                            });
                                                            continue;
                                                        }
                                                    };
                                                    if skip_ids.contains(&estat.id) {
                                                        continue;
                                                    }
                                                    let entry_wt =
                                                        wts_dir.open_at(&name).ok().and_then(|d| {
                                                            read_worktree_entry_gitdir(
                                                                at,
                                                                fs,
                                                                &d,
                                                                &entry_path,
                                                            )
                                                        });
                                                    if let Some(wt_p) = &entry_wt {
                                                        let wt_norm = normalize(wt_p);
                                                        let wt_real = fs.realpath(&wt_norm).ok();
                                                        let wt_id = dir_identity(at, &wt_norm)
                                                            .ok()
                                                            .flatten();
                                                        if is_self_path(
                                                            &wt_norm,
                                                            wt_id,
                                                            wt_real.as_deref(),
                                                        ) {
                                                            skip_ids.push(estat.id);
                                                            continue;
                                                        }
                                                    }
                                                    let borrower_label = entry_wt
                                                        .as_deref()
                                                        .map(normalize)
                                                        .unwrap_or_else(|| entry_path.clone());
                                                    let assumed = entry_wt
                                                        .as_deref()
                                                        .is_some_and(&is_assumed_removed);
                                                    match scan_alternates_inner(
                                                        at,
                                                        fs,
                                                        &entry_path,
                                                        None,
                                                        &skip_ids,
                                                        Some(&self_norm),
                                                        false,
                                                    ) {
                                                        Ok(alts) => record_alt_matches(
                                                            ports,
                                                            &alts,
                                                            providers,
                                                            &borrower_label,
                                                            "",
                                                            assumed,
                                                            &mut hits,
                                                        ),
                                                        Err(why) => {
                                                            if !assumed {
                                                                hits.push(BorrowerHit {
                                                                    provider: providers[0]
                                                                        .repo_root
                                                                        .clone(),
                                                                    borrower: borrower_label,
                                                                    detail: why,
                                                                    assumed_in_dry_run: false,
                                                                });
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            Err(e) => hits.push(BorrowerHit {
                                                provider: providers[0].repo_root.clone(),
                                                borrower: common_norm.clone(),
                                                detail: format!(
                                                    "cannot list {} ({e})",
                                                    wts_path.display()
                                                ),
                                                assumed_in_dry_run: false,
                                            }),
                                        },
                                        Err(e) => hits.push(BorrowerHit {
                                            provider: providers[0].repo_root.clone(),
                                            borrower: common_norm.clone(),
                                            detail: format!(
                                                "cannot open {} ({e})",
                                                wts_path.display()
                                            ),
                                            assumed_in_dry_run: false,
                                        }),
                                    }
                                }
                                Ok(Some(_)) => hits.push(BorrowerHit {
                                    provider: providers[0].repo_root.clone(),
                                    borrower: common_norm.clone(),
                                    detail: format!(
                                        "{} is not a same-filesystem directory (failing closed)",
                                        wts_path.display()
                                    ),
                                    assumed_in_dry_run: false,
                                }),
                                Err(e) => hits.push(BorrowerHit {
                                    provider: providers[0].repo_root.clone(),
                                    borrower: common_norm.clone(),
                                    detail: format!("cannot stat {} ({e})", wts_path.display()),
                                    assumed_in_dry_run: false,
                                }),
                            }
                        }
                        Err(e) => hits.push(BorrowerHit {
                            provider: providers[0].repo_root.clone(),
                            borrower: common_norm.clone(),
                            detail: format!("cannot stat {} ({e})", common_norm.display()),
                            assumed_in_dry_run: false,
                        }),
                    }
                    // Already inspected `common_norm` directly with self-exclusion
                    // and per-worktree attribution; skip it during peer walks.
                    if let Some(cid) = common_id
                        && !skip_ids.contains(&cid)
                    {
                        skip_ids.push(cid);
                    }
                }
                Err(e) if is_absent(&e) => {}
                Err(e) => hits.push(BorrowerHit {
                    provider: providers[0].repo_root.clone(),
                    borrower: common_norm,
                    detail: format!("cannot open outer git common directory ({e})"),
                    assumed_in_dry_run: false,
                }),
            }
        }
    }

    let common_keys: Vec<Key> = outer_common.map_or_else(Vec::new, |c| {
        let mut ks = vec![key(&normalize(c))];
        if let Ok(r) = fs.realpath(c) {
            let rk = key(&r);
            if !ks.contains(&rk) {
                ks.push(rk);
            }
        }
        ks
    });
    let self_parent = self_norm.parent().map(key);
    for rp in registered_peers {
        let same_parent = rp
            .path
            .parent()
            .map(|p| key(&normalize(p)))
            .is_some_and(|pk| self_parent.as_ref() == Some(&pk));
        let relevant = match (&rp.repo, outer_common) {
            (Some(repo), Some(_)) => {
                let rk = key(&normalize(repo));
                common_keys.contains(&rk)
                    || fs
                        .realpath(repo)
                        .ok()
                        .is_some_and(|r| common_keys.contains(&key(&r)))
            }
            (_, None) => same_parent,
            (None, Some(_)) => same_parent,
        };
        if !relevant {
            continue;
        }
        if rp.quarantined {
            let orig_norm = normalize(&rp.path);
            let orig_real = fs.realpath(&orig_norm).ok();
            let orig_id = dir_identity(at, &orig_norm).ok().flatten();
            if is_self_path(&orig_norm, orig_id, orig_real.as_deref()) {
                continue;
            }
            let Some(qpath) = &rp.quarantine_path else {
                hits.push(BorrowerHit {
                    provider: providers[0].repo_root.clone(),
                    borrower: orig_norm,
                    detail: "quarantined peer has no held quarantine payload (failing closed)"
                        .to_owned(),
                    assumed_in_dry_run: false,
                });
                continue;
            };
            let qnorm = normalize(qpath);
            let qid = match stat_path(at, &qnorm) {
                Ok(Some(s)) if s.kind == FileKind::Dir => s.id,
                Ok(None) => {
                    hits.push(BorrowerHit {
                        provider: providers[0].repo_root.clone(),
                        borrower: orig_norm,
                        detail: format!(
                            "quarantined peer payload {} is missing (failing closed)",
                            qnorm.display()
                        ),
                        assumed_in_dry_run: false,
                    });
                    continue;
                }
                Ok(Some(_)) => {
                    hits.push(BorrowerHit {
                        provider: providers[0].repo_root.clone(),
                        borrower: orig_norm,
                        detail: format!(
                            "quarantined peer payload {} is not a directory (failing closed)",
                            qnorm.display()
                        ),
                        assumed_in_dry_run: false,
                    });
                    continue;
                }
                Err(e) => {
                    hits.push(BorrowerHit {
                        provider: providers[0].repo_root.clone(),
                        borrower: orig_norm,
                        detail: format!(
                            "cannot stat quarantined peer payload {} ({e})",
                            qnorm.display()
                        ),
                        assumed_in_dry_run: false,
                    });
                    continue;
                }
            };
            if self_id == Some(qid) || !seen_ids.insert(qid) {
                continue;
            }
            peers.push(PeerTarget {
                display_path: orig_norm.clone(),
                scan_path: qnorm,
                logical_root: Some(orig_norm),
                quarantined: true,
            });
        } else {
            push_live_peer(
                rp.path.clone(),
                &mut peers,
                &mut seen_ids,
                &mut seen_exact_paths,
            );
        }
    }

    for peer in peers {
        let assumed = !peer.quarantined && is_assumed_removed(&peer.display_path);
        let suffix = if peer.quarantined {
            " (held in quarantine)"
        } else {
            ""
        };
        match scan_alternates_inner(
            at,
            fs,
            &peer.scan_path,
            peer.logical_root.as_deref(),
            &skip_ids,
            Some(&self_norm),
            false,
        ) {
            Ok(alts) => record_alt_matches(
                ports,
                &alts,
                providers,
                &peer.display_path,
                suffix,
                assumed,
                &mut hits,
            ),
            Err(why) => {
                // Fail closed if a surviving sibling cannot be inspected.
                if !assumed {
                    hits.push(BorrowerHit {
                        provider: providers[0].repo_root.clone(),
                        borrower: peer.display_path,
                        detail: why,
                        assumed_in_dry_run: false,
                    });
                }
            }
        }
    }
    hits
}

/// Deterministic borrower-first topological sort (Kahn's algorithm with
/// lowest-original-index tie-breaking).
///
/// Each edge `(borrower, provider)` requires `borrower` to run before
/// `provider`. Nodes participating in a cycle keep their original relative
/// order at the end (and live Stage 6 fails closed on both).
#[must_use]
pub(crate) fn batch_toposort(len: usize, edges: &[(usize, usize)]) -> Vec<usize> {
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); len];
    let mut indeg: Vec<usize> = vec![0; len];
    let mut seen_edges: HashSet<(usize, usize)> = HashSet::new();
    for &(from, to) in edges {
        if from < len && to < len && from != to && seen_edges.insert((from, to)) {
            adj[from].push(to);
            indeg[to] += 1;
        }
    }
    let mut ready: BTreeSet<usize> = (0..len).filter(|&i| indeg[i] == 0).collect();
    let mut order = Vec::with_capacity(len);
    let mut placed = vec![false; len];
    while let Some(u) = ready.pop_first() {
        order.push(u);
        placed[u] = true;
        for &v in &adj[u] {
            indeg[v] -= 1;
            if indeg[v] == 0 {
                ready.insert(v);
            }
        }
    }
    // Any remaining nodes are part of or blocked by a cycle: preserve input order.
    for (i, is_placed) in placed.into_iter().enumerate() {
        if !is_placed {
            order.push(i);
        }
    }
    order
}

/// Inspect live worktree paths in a batch and compute borrower-first ordering
/// indices (`(borrower_idx, provider_idx)` edges where `borrower` has an
/// `objects/info/alternates` entry pointing into `provider`).
pub(crate) fn batch_worktree_order(
    at: &dyn FsAtPort,
    fs: &dyn FsPort,
    items: &[Option<PathBuf>],
) -> Vec<usize> {
    let live: Vec<(usize, PathBuf, Vec<Key>, Option<FileId>)> = items
        .iter()
        .enumerate()
        .filter_map(|(idx, p)| {
            let p = p.as_ref()?;
            let norm = normalize(p);
            let mut ks = vec![key(&norm)];
            if let Ok(r) = fs.realpath(&norm) {
                let rk = key(&r);
                if !ks.contains(&rk) {
                    ks.push(rk);
                }
            }
            let id = dir_identity(at, &norm).ok().flatten();
            Some((idx, norm, ks, id))
        })
        .collect();
    if live.len() < 2 {
        return (0..items.len()).collect();
    }

    let mut edges = Vec::new();
    for (b_idx, b_path, _, _) in &live {
        let Ok(alts) = scan_alternates(at, fs, b_path, &[], None) else {
            continue;
        };
        for alt in &alts {
            let resolved_target = match fs.realpath(&alt.target) {
                Ok(real) => (Some(key(&real)), dir_identity(at, &real).ok().flatten()),
                Err(e) if is_absent(&e) => {
                    let norm = normalize(&alt.target);
                    let rk = fs.realpath(&norm).ok();
                    let k = rk.as_deref().map_or_else(|| key(&norm), key);
                    let id = dir_identity(at, rk.as_deref().unwrap_or(&norm))
                        .ok()
                        .flatten();
                    (Some(k), id)
                }
                Err(_) => (None, None),
            };
            let (target_key, target_id) = resolved_target;
            for (p_idx, _, p_keys, p_id) in &live {
                if p_idx == b_idx {
                    continue;
                }
                let matched = target_key
                    .as_ref()
                    .is_some_and(|tk| p_keys.iter().any(|pk| tk.starts_with(pk)))
                    || (target_id.is_some() && target_id == *p_id);
                if matched {
                    edges.push((*b_idx, *p_idx));
                }
            }
        }
    }
    batch_toposort(items.len(), &edges)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clean::CleanEnv;
    use crate::fakes::{FakeFs, FakeGit, FakeGitRun};
    use crate::ports::{GitOutput, Ports};

    #[test]
    fn p25_ts03_enclosing_ignored_dir_is_component_wise_exact_case_and_lossless() {
        let ignored = vec![
            b".build/".to_vec(),
            b"cache/dep/".to_vec(),
            b"exactrepo/".to_vec(),
            b"plainfile".to_vec(),
            b"bad/\xff/".to_vec(),
            "bad/\u{FFFD}/".as_bytes().to_vec(),
        ];
        assert_eq!(
            enclosing_ignored_dir(Path::new(".build/SourcePackages/checkouts/GRDB"), &ignored),
            Some(".build/".to_owned())
        );
        assert_eq!(
            enclosing_ignored_dir(Path::new("cache/dep/sub"), &ignored),
            Some("cache/dep/".to_owned())
        );
        // Exact repo dir itself ignored (`! exactrepo/`).
        assert_eq!(
            enclosing_ignored_dir(Path::new("exactrepo"), &ignored),
            Some("exactrepo/".to_owned())
        );
        // Component boundary: `exactrepo-other` must NOT match `exactrepo/`.
        assert_eq!(
            enclosing_ignored_dir(Path::new("exactrepo-other"), &ignored),
            None
        );
        // Exact case (lifting-protection invariant §9.1): `.BUILD/` does NOT match `.build/`.
        assert_eq!(
            enclosing_ignored_dir(Path::new(".BUILD/SourcePackages/GRDB"), &ignored),
            None
        );
        // Plain file ignore entry (no trailing `/`) never encloses a directory.
        assert_eq!(
            enclosing_ignored_dir(Path::new("plainfile/repo"), &ignored),
            None
        );
        // Non-UTF-8 and U+FFFD entries fail closed.
        assert_eq!(
            enclosing_ignored_dir(Path::new("bad/\u{FFFD}/repo"), &ignored),
            None
        );
        // Empty or parent traversal fails closed.
        assert_eq!(enclosing_ignored_dir(Path::new(""), &ignored), None);
        assert_eq!(
            enclosing_ignored_dir(Path::new(".build/../outside"), &ignored),
            None
        );
    }

    #[test]
    fn p25_ts03_parse_alternates_handles_comments_relative_and_c_quoted_paths() {
        let objects = Path::new("/w/wt2/.build/SourcePackages/checkouts/pkg/.git/objects");
        let content = concat!(
            "# comment line\n",
            "\n",
            "/w/wt1/.build/SourcePackages/repositories/pkg/objects\n",
            "../../../../../../../wt1/rel/objects\r\n",
            "\"/w/wt1/dir with spaces/\\160kg/objects\"\n",
        );
        let got = parse_alternates(content.as_bytes(), objects).unwrap();
        assert_eq!(
            got,
            vec![
                PathBuf::from("/w/wt1/.build/SourcePackages/repositories/pkg/objects"),
                objects.join("../../../../../../../wt1/rel/objects"),
                PathBuf::from("/w/wt1/dir with spaces/pkg/objects"),
            ]
        );
        // Malformed quotes or invalid escapes fail closed.
        assert!(parse_alternates(b"\"/unclosed\n", objects).is_err());
        assert!(parse_alternates(b"\"/bad\\q\"\n", objects).is_err());
        assert!(parse_alternates(b"/raw/\xff/objects\n", objects).is_err());
    }

    #[test]
    fn p25_ts03_reftable_check_uses_hardened_git_and_fails_closed() {
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let forge = crate::fakes::FakeForgeEffects::new();
        let env = crate::clean::deny::tests::env();
        let git_dir = Path::new("/w/wt/.build/repo/.git");
        fs.dir(git_dir).dir(git_dir.join("reftable"));

        // 1. Clean reftable (exit 2 for all 3 pseudo-refs) passes with `-c core.hooksPath=/dev/null`.
        let run = FakeGitRun::new();
        run.on(
            &["show-ref", "--exists"],
            GitOutput {
                end: GitEnd::Exit(2),
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
        );
        let cp = CheckPorts {
            local: Ports { fs: &fs, git: &git },
            at: &fs,
            mounts: &fs,
            git: &run,
            forge: &forge,
            check_pr_merge: crate::config::CheckPrMerge::Auto,
            delete_mode: None,
            env: &env,
        };
        let hazards = check_repo_hazards(&cp, git_dir, &[], &[], &[])
            .unwrap()
            .hazards;
        assert!(hazards.is_empty(), "{hazards:?}");
        let calls = run.calls();
        assert_eq!(calls.len(), 3);
        for c in &calls {
            assert_eq!(c.class, GitClass::Read);
            assert_eq!(c.git_dir.as_deref(), Some(git_dir));
            assert!(
                c.config
                    .contains(&("core.hooksPath".to_owned(), "/dev/null".to_owned())),
                "must disable repo hooks: {:?}",
                c.config
            );
        }

        // 2. Paused CHERRY_PICK_HEAD (exit 0) -> hard hazard.
        let run = FakeGitRun::new();
        run.on(
            &["show-ref", "--exists", "CHERRY_PICK_HEAD"],
            GitOutput::ok(""),
        );
        run.on(
            &["show-ref", "--exists"],
            GitOutput {
                end: GitEnd::Exit(2),
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
        );
        let cp = CheckPorts {
            local: Ports { fs: &fs, git: &git },
            at: &fs,
            mounts: &fs,
            git: &run,
            forge: &forge,
            check_pr_merge: crate::config::CheckPrMerge::Auto,
            delete_mode: None,
            env: &env,
        };
        let hazards = check_repo_hazards(&cp, git_dir, &[], &[], &[])
            .unwrap()
            .hazards;
        assert!(
            hazards.iter().any(|h| h.contains("CHERRY_PICK_HEAD")),
            "{hazards:?}"
        );

        // 3. Git error (exit 128) -> fails closed as hazard.
        let run = FakeGitRun::new();
        run.on(
            &["show-ref", "--exists"],
            GitOutput {
                end: GitEnd::Exit(128),
                stdout: Vec::new(),
                stderr: b"fatal: corrupt reftable".to_vec(),
            },
        );
        let cp = CheckPorts {
            local: Ports { fs: &fs, git: &git },
            at: &fs,
            mounts: &fs,
            git: &run,
            forge: &forge,
            check_pr_merge: crate::config::CheckPrMerge::Auto,
            delete_mode: None,
            env: &env,
        };
        let hazards = check_repo_hazards(&cp, git_dir, &[], &[], &[])
            .unwrap()
            .hazards;
        assert!(!hazards.is_empty());
        assert!(
            hazards
                .iter()
                .any(|h| h.contains("could not verify reftable")),
            "{hazards:?}"
        );

        // 4. Without `reftable/`, zero git calls are made.
        let fs2 = FakeFs::new();
        fs2.dir(git_dir);
        let run2 = FakeGitRun::new(); // panics if any git call runs!
        let cp2 = CheckPorts {
            local: Ports {
                fs: &fs2,
                git: &git,
            },
            at: &fs2,
            mounts: &fs2,
            git: &run2,
            forge: &forge,
            check_pr_merge: crate::config::CheckPrMerge::Auto,
            delete_mode: None,
            env: &CleanEnv { ..env },
        };
        assert!(
            check_repo_hazards(&cp2, git_dir, &[], &[], &[])
                .unwrap()
                .hazards
                .is_empty()
        );
        assert!(run2.calls().is_empty());
    }

    #[test]
    fn p25_ts06_batch_toposort_orders_borrowers_first_and_handles_cycles() {
        // Provider at 0, borrowers at 1 and 2 -> [1, 2, 0].
        assert_eq!(batch_toposort(3, &[(1, 0), (2, 0)]), vec![1, 2, 0]);
        // Independent item at 0, provider at 1, borrower at 2 -> [0, 2, 1].
        assert_eq!(batch_toposort(3, &[(2, 1)]), vec![0, 2, 1]);
        // Chain 2 -> 1 -> 0 -> [2, 1, 0].
        assert_eq!(batch_toposort(3, &[(2, 1), (1, 0)]), vec![2, 1, 0]);
        // Cycle 0 <-> 1 with independent 2 -> 2 first, cycle preserves input order [2, 0, 1].
        assert_eq!(batch_toposort(3, &[(0, 1), (1, 0)]), vec![2, 0, 1]);
    }

    fn make_ports<'a>(
        fs: &'a FakeFs,
        git: &'a FakeGit,
        run: &'a FakeGitRun,
        forge: &'a crate::fakes::FakeForgeEffects,
        env: &'a CleanEnv,
    ) -> CheckPorts<'a> {
        CheckPorts {
            local: Ports { fs, git },
            at: fs,
            mounts: fs,
            git: run,
            forge,
            check_pr_merge: crate::config::CheckPrMerge::Auto,
            delete_mode: None,
            env,
        }
    }

    #[test]
    fn p25_review_alternates_resolve_symlinks_before_parent_dir_and_fail_closed() {
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let run = FakeGitRun::new();
        let forge = crate::fakes::FakeForgeEffects::new();
        let env = crate::clean::deny::tests::env();

        // Provider lives at `/w/wt1/.build/links/store`; `/w/wt1/.build/links/deep`
        // is targeted by symlink `/w/wt2/link`, so `/w/wt2/link/../store` resolves
        // via POSIX/Git to `/w/wt1/.build/links/store` (NOT `/w/wt2/store`).
        let provider_repo = PathBuf::from("/w/wt1/.build/links/store");
        fs.dir("/r/.git/objects")
            .write(provider_repo.join("HEAD"), b"ref: refs/heads/main\n")
            .dir(provider_repo.join("objects"))
            .dir(provider_repo.join("refs"))
            .dir("/w/wt1/.build/links/deep")
            .dir("/w/wt2/.build/pkg/.git/objects/info")
            .dir("/w/wt2/.build/pkg/.git/refs")
            .write("/w/wt2/.build/pkg/.git/HEAD", b"ref: refs/heads/main\n")
            .symlink("/w/wt2/link", "/w/wt1/.build/links/deep")
            .write(
                "/w/wt2/.build/pkg/.git/objects/info/alternates",
                b"/w/wt2/link/../store/objects\n",
            );

        run.on(
            &["worktree", "list"],
            GitOutput::ok(
                "worktree /r\0HEAD 1111111111111111111111111111111111111111\0\0\
                 worktree /w/wt1\0HEAD 1111111111111111111111111111111111111111\0\0\
                 worktree /w/wt2\0HEAD 1111111111111111111111111111111111111111\0\0",
            ),
        );

        let cp = make_ports(&fs, &git, &run, &forge, &env);
        let prov = ProviderTarget::new(provider_repo.clone(), &provider_repo, &[], &fs, &fs);
        let hits = check_external_borrowers(
            &cp,
            Path::new("/w/wt1"),
            Some(Path::new("/r/.git")),
            std::slice::from_ref(&prov),
            &[],
            &[],
        );
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].borrower, PathBuf::from("/w/wt2"));
        assert!(!hits[0].assumed_in_dry_run);

        // Batch ordering must also resolve symlinks before `..` and order wt2 before wt1.
        let order = batch_worktree_order(
            &fs,
            &fs,
            &[Some(PathBuf::from("/w/wt1")), Some(PathBuf::from("/w/wt2"))],
        );
        assert_eq!(order, vec![1, 0]);

        // If resolution fails with PermissionDenied (unsearchable intermediate dir),
        // fail closed instead of treating the rewritten path as proof of no borrower.
        fs.unsearchable("/w/wt1/.build/links");
        let hits = check_external_borrowers(
            &cp,
            Path::new("/w/wt1"),
            Some(Path::new("/r/.git")),
            &[prov],
            &[],
            &[],
        );
        assert_eq!(
            hits.len(),
            1,
            "unresolvable alternate must fail closed: {hits:?}"
        );
        assert!(
            hits[0].detail.contains("cannot resolve alternate target"),
            "{hits:?}"
        );
    }

    #[test]
    fn p25_review_symlinked_object_storage_fails_closed() {
        let git = FakeGit::new();
        let forge = crate::fakes::FakeForgeEffects::new();
        let env = crate::clean::deny::tests::env();

        let provider_repo = PathBuf::from("/w/wt1/.build/mirror");
        let wt_list = GitOutput::ok(
            "worktree /r\0HEAD 1111111111111111111111111111111111111111\0\0\
             worktree /w/wt1\0HEAD 1111111111111111111111111111111111111111\0\0\
             worktree /w/wt2\0HEAD 1111111111111111111111111111111111111111\0\0",
        );

        // 1. Symlinked `objects/info` in sibling repo -> fail closed.
        let fs = FakeFs::new();
        let run = FakeGitRun::new();
        run.on(&["worktree", "list"], wt_list.clone());
        fs.dir("/r/.git/objects")
            .write(provider_repo.join("HEAD"), b"ref\n")
            .dir(provider_repo.join("objects"))
            .dir(provider_repo.join("refs"))
            .dir("/w/external_info")
            .write(
                "/w/external_info/alternates",
                format!("{}/objects\n", provider_repo.display()).as_bytes(),
            )
            .write("/w/wt2/.build/pkg/.git/HEAD", b"ref\n")
            .dir("/w/wt2/.build/pkg/.git/refs")
            .dir("/w/wt2/.build/pkg/.git/objects")
            .symlink("/w/wt2/.build/pkg/.git/objects/info", "/w/external_info");
        let cp = make_ports(&fs, &git, &run, &forge, &env);
        let prov = ProviderTarget::new(provider_repo.clone(), &provider_repo, &[], &fs, &fs);
        let hits = check_external_borrowers(
            &cp,
            Path::new("/w/wt1"),
            Some(Path::new("/r/.git")),
            &[prov],
            &[],
            &[],
        );
        assert_eq!(
            hits.len(),
            1,
            "symlinked objects/info must fail closed: {hits:?}"
        );
        assert!(hits[0].detail.contains("objects/info"), "{hits:?}");

        // 2. Symlinked `objects` directory pointing to a dir with borrowing
        //    `info/alternates` -> blocks; unrelated clean symlinked `objects`
        //    -> safely verified; direct symlink `objects -> provider/objects`
        //    -> blocks; unreadable symlinked `<common>/objects` -> fails closed.
        let fs = FakeFs::new();
        let run = FakeGitRun::new();
        run.on(&["worktree", "list"], wt_list.clone());
        fs.dir("/r/.git/objects")
            .write(provider_repo.join("HEAD"), b"ref\n")
            .dir(provider_repo.join("objects"))
            .dir(provider_repo.join("refs"))
            .dir("/w/external_objects/info")
            .write(
                "/w/external_objects/info/alternates",
                format!("{}/objects\n", provider_repo.display()).as_bytes(),
            )
            .write("/w/wt2/.build/pkg/.git/HEAD", b"ref\n")
            .dir("/w/wt2/.build/pkg/.git/refs")
            .symlink("/w/wt2/.build/pkg/.git/objects", "/w/external_objects");
        let cp = make_ports(&fs, &git, &run, &forge, &env);
        let prov = ProviderTarget::new(provider_repo.clone(), &provider_repo, &[], &fs, &fs);
        let hits = check_external_borrowers(
            &cp,
            Path::new("/w/wt1"),
            Some(Path::new("/r/.git")),
            std::slice::from_ref(&prov),
            &[],
            &[],
        );
        assert_eq!(
            hits.len(),
            1,
            "symlinked objects dir with borrowing alternates must block: {hits:?}"
        );
        assert!(hits[0].detail.contains("alternates"), "{hits:?}");

        // Removing the alternates file leaves a clean unrelated symlinked objects dir -> passes.
        fs.remove("/w/external_objects/info/alternates");
        let hits = check_external_borrowers(
            &cp,
            Path::new("/w/wt1"),
            Some(Path::new("/r/.git")),
            std::slice::from_ref(&prov),
            &[],
            &[],
        );
        assert!(
            hits.is_empty(),
            "unrelated clean symlinked objects dir should pass once verified: {hits:?}"
        );

        // Direct symlink `objects -> provider/objects` (no alternates file) blocks.
        let fs = FakeFs::new();
        let run = FakeGitRun::new();
        run.on(&["worktree", "list"], wt_list.clone());
        fs.dir("/r/.git/objects")
            .write(provider_repo.join("HEAD"), b"ref\n")
            .dir(provider_repo.join("objects"))
            .dir(provider_repo.join("refs"))
            .write("/w/wt2/.build/pkg/.git/HEAD", b"ref\n")
            .dir("/w/wt2/.build/pkg/.git/refs")
            .symlink(
                "/w/wt2/.build/pkg/.git/objects",
                provider_repo.join("objects"),
            );
        let cp = make_ports(&fs, &git, &run, &forge, &env);
        let prov = ProviderTarget::new(provider_repo.clone(), &provider_repo, &[], &fs, &fs);
        let hits = check_external_borrowers(
            &cp,
            Path::new("/w/wt1"),
            Some(Path::new("/r/.git")),
            &[prov],
            &[],
            &[],
        );
        assert_eq!(
            hits.len(),
            1,
            "direct symlinked objects -> provider/objects must block: {hits:?}"
        );
        assert!(hits[0].detail.contains("objects"), "{hits:?}");

        // 3. Unreadable / unresolvable symlinked `<common>/objects` -> fails closed.
        let fs = FakeFs::new();
        let run = FakeGitRun::new();
        run.on(&["worktree", "list"], wt_list);
        fs.dir("/r/.git")
            .dir("/w/unreadable_dir/objects/info")
            .unsearchable("/w/unreadable_dir")
            .symlink("/r/.git/objects", "/w/unreadable_dir/objects")
            .write(provider_repo.join("HEAD"), b"ref\n")
            .dir(provider_repo.join("objects"))
            .dir(provider_repo.join("refs"))
            .dir("/w/wt2");
        let cp = make_ports(&fs, &git, &run, &forge, &env);
        let prov = ProviderTarget::new(provider_repo.clone(), &provider_repo, &[], &fs, &fs);
        let hits = check_external_borrowers(
            &cp,
            Path::new("/w/wt1"),
            Some(Path::new("/r/.git")),
            &[prov],
            &[],
            &[],
        );
        assert_eq!(
            hits.len(),
            1,
            "unreadable symlinked common/objects must fail closed: {hits:?}"
        );
        assert!(hits[0].detail.contains("/r/.git/objects"), "{hits:?}");
    }

    #[test]
    fn p25_review_distinct_case_peers_and_dry_run_assumed_require_exact_identity() {
        let fs = FakeFs::new(); // case-sensitive
        let git = FakeGit::new();
        let run = FakeGitRun::new();
        let forge = crate::fakes::FakeForgeEffects::new();
        let env = crate::clean::deny::tests::env();

        let provider_repo = PathBuf::from("/w/wt1/.build/mirror");
        fs.dir("/r/.git/objects")
            .write(provider_repo.join("HEAD"), b"ref\n")
            .dir(provider_repo.join("objects"))
            .dir(provider_repo.join("refs"))
            // `/w/PEER` is listed BEFORE `/w/peer`, and only `/w/peer` borrows!
            .dir("/w/PEER")
            .write("/w/peer/.build/pkg/.git/HEAD", b"ref\n")
            .dir("/w/peer/.build/pkg/.git/refs")
            .write(
                "/w/peer/.build/pkg/.git/objects/info/alternates",
                format!("{}/objects\n", provider_repo.display()).as_bytes(),
            )
            // `/w/WT1` differs only in case from self `/w/wt1` and also borrows!
            .write("/w/WT1/.build/pkg/.git/HEAD", b"ref\n")
            .dir("/w/WT1/.build/pkg/.git/refs")
            .write(
                "/w/WT1/.build/pkg/.git/objects/info/alternates",
                format!("{}/objects\n", provider_repo.display()).as_bytes(),
            );

        run.on(
            &["worktree", "list"],
            GitOutput::ok(
                "worktree /r\0HEAD 1111111111111111111111111111111111111111\0\0\
                 worktree /w/wt1\0HEAD 1111111111111111111111111111111111111111\0\0\
                 worktree /w/PEER\0HEAD 1111111111111111111111111111111111111111\0\0\
                 worktree /w/peer\0HEAD 1111111111111111111111111111111111111111\0\0\
                 worktree /w/WT1\0HEAD 1111111111111111111111111111111111111111\0\0",
            ),
        );

        let cp = make_ports(&fs, &git, &run, &forge, &env);
        let prov = ProviderTarget::new(provider_repo.clone(), &provider_repo, &[], &fs, &fs);

        // Passing non-borrowing `/w/PEER` as assumed-removed must NOT mark
        // borrowing `/w/peer` as assumed-removed, nor drop `/w/peer` or `/w/WT1`.
        let hits = check_external_borrowers(
            &cp,
            Path::new("/w/wt1"),
            Some(Path::new("/r/.git")),
            std::slice::from_ref(&prov),
            &[],
            &[PathBuf::from("/w/PEER")],
        );
        let borrowers: Vec<(&Path, bool)> = hits
            .iter()
            .map(|h| (h.borrower.as_path(), h.assumed_in_dry_run))
            .collect();
        assert!(
            borrowers.contains(&(Path::new("/w/peer"), false)),
            "must detect /w/peer without assuming it removed: {hits:?}"
        );
        assert!(
            borrowers.contains(&(Path::new("/w/WT1"), false)),
            "must NOT self-skip distinct-case /w/WT1: {hits:?}"
        );

        // Passing the exact `/w/peer` DOES mark `/w/peer` assumed_in_dry_run == true.
        let hits2 = check_external_borrowers(
            &cp,
            Path::new("/w/wt1"),
            Some(Path::new("/r/.git")),
            &[prov],
            &[],
            &[PathBuf::from("/w/peer")],
        );
        assert!(
            hits2
                .iter()
                .any(|h| h.borrower == Path::new("/w/peer") && h.assumed_in_dry_run),
            "{hits2:?}"
        );
    }

    #[test]
    fn p25_review_sibling_worktree_submodule_in_admin_dir_is_detected() {
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let run = FakeGitRun::new();
        let forge = crate::fakes::FakeForgeEffects::new();
        let env = crate::clean::deny::tests::env();

        // Outer repo uses a separate git dir (`/var/git/r.git`) so walking `/r`
        // alone never visits `worktrees/wt2/modules/sub`.
        let provider_repo = PathBuf::from("/w/wt1/.build/mirror");
        fs.dir("/r")
            .write("/r/.git", b"gitdir: /var/git/r.git\n")
            .dir("/var/git/r.git/objects")
            .write("/var/git/r.git/worktrees/wt1/gitdir", b"/w/wt1/.git\n")
            .write("/var/git/r.git/worktrees/wt1/commondir", b"../..\n")
            // wt1's OWN submodule borrowing from wt1's mirror must NOT self-block.
            .write("/var/git/r.git/worktrees/wt1/modules/own/HEAD", b"ref\n")
            .dir("/var/git/r.git/worktrees/wt1/modules/own/refs")
            .write(
                "/var/git/r.git/worktrees/wt1/modules/own/objects/info/alternates",
                format!("{}/objects\n", provider_repo.display()).as_bytes(),
            )
            // wt2's initialized submodule in worktree admin dir borrows from wt1!
            .write("/var/git/r.git/worktrees/wt2/gitdir", b"/w/wt2/.git\n")
            .write("/var/git/r.git/worktrees/wt2/commondir", b"../..\n")
            .write("/var/git/r.git/worktrees/wt2/modules/sub/HEAD", b"ref\n")
            .dir("/var/git/r.git/worktrees/wt2/modules/sub/refs")
            .write(
                "/var/git/r.git/worktrees/wt2/modules/sub/objects/info/alternates",
                format!("{}/objects\n", provider_repo.display()).as_bytes(),
            )
            .write(provider_repo.join("HEAD"), b"ref\n")
            .dir(provider_repo.join("objects"))
            .dir(provider_repo.join("refs"))
            .write("/w/wt1/.git", b"gitdir: /var/git/r.git/worktrees/wt1\n")
            .write("/w/wt2/.git", b"gitdir: /var/git/r.git/worktrees/wt2\n")
            .write(
                "/w/wt2/sub/.git",
                b"gitdir: /var/git/r.git/worktrees/wt2/modules/sub\n",
            );

        run.on(
            &["worktree", "list"],
            GitOutput::ok(
                "worktree /r\0HEAD 1111111111111111111111111111111111111111\0\0\
                 worktree /w/wt1\0HEAD 1111111111111111111111111111111111111111\0\0\
                 worktree /w/wt2\0HEAD 1111111111111111111111111111111111111111\0\0",
            ),
        );

        let cp = make_ports(&fs, &git, &run, &forge, &env);
        let prov = ProviderTarget::new(provider_repo.clone(), &provider_repo, &[], &fs, &fs);
        let hits = check_external_borrowers(
            &cp,
            Path::new("/w/wt1"),
            Some(Path::new("/var/git/r.git")),
            std::slice::from_ref(&prov),
            &[],
            &[],
        );
        assert_eq!(
            hits.len(),
            1,
            "must detect wt2 submodule and ignore wt1 own: {hits:?}"
        );
        assert_eq!(hits[0].borrower, PathBuf::from("/w/wt2"));
        assert!(
            hits[0].detail.contains("worktrees/wt2/modules/sub"),
            "{hits:?}"
        );
        assert!(!hits[0].assumed_in_dry_run);

        // Batch ordering also follows `.git` gitfiles and orders wt2 before wt1.
        let order = batch_worktree_order(
            &fs,
            &fs,
            &[Some(PathBuf::from("/w/wt1")), Some(PathBuf::from("/w/wt2"))],
        );
        assert_eq!(order, vec![1, 0]);

        // In dry-run batch with wt2 assumed removed, the hit is attributed to wt2.
        let dry_hits = check_external_borrowers(
            &cp,
            Path::new("/w/wt1"),
            Some(Path::new("/var/git/r.git")),
            &[prov],
            &[],
            &[PathBuf::from("/w/wt2")],
        );
        assert_eq!(dry_hits.len(), 1, "{dry_hits:?}");
        assert!(dry_hits[0].assumed_in_dry_run);
    }

    #[test]
    fn p25_review_quarantined_directory_peer_payload_is_scanned() {
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let run = FakeGitRun::new();
        let forge = crate::fakes::FakeForgeEffects::new();
        let env = crate::clean::deny::tests::env();

        // Provider lives at `/w/provider/mirror`. Borrower originally lived at
        // `/w/borrower` (now absent) and is held at `/db/quarantine/m1/2/1/item/borrower`
        // with a relative alternate back to `/w/provider/mirror/objects`.
        let provider_repo = PathBuf::from("/w/provider/mirror");
        let qpath = PathBuf::from("/db/quarantine/m1/2/1/item/borrower");
        fs.write(provider_repo.join("HEAD"), b"ref\n")
            .dir(provider_repo.join("objects"))
            .dir(provider_repo.join("refs"))
            .write(qpath.join("sub/.git/HEAD"), b"ref\n")
            .dir(qpath.join("sub/.git/refs"))
            .write(
                qpath.join("sub/.git/objects/info/alternates"),
                b"../../../../provider/mirror/objects\n",
            );

        let cp = make_ports(&fs, &git, &run, &forge, &env);
        let prov = ProviderTarget::new(provider_repo.clone(), &provider_repo, &[], &fs, &fs);
        let hits = check_external_borrowers(
            &cp,
            Path::new("/w/provider"),
            None,
            std::slice::from_ref(&prov),
            &[RegisteredPeer {
                path: PathBuf::from("/w/borrower"),
                repo: None,
                quarantine_path: Some(qpath),
                quarantined: true,
            }],
            &[],
        );
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].borrower, PathBuf::from("/w/borrower"));
        assert!(hits[0].detail.contains("held in quarantine"), "{hits:?}");
        assert!(!hits[0].assumed_in_dry_run);

        // Missing quarantined payload fails closed.
        let missing_hits = check_external_borrowers(
            &cp,
            Path::new("/w/provider"),
            None,
            &[prov],
            &[RegisteredPeer {
                path: PathBuf::from("/w/borrower"),
                repo: None,
                quarantine_path: None,
                quarantined: true,
            }],
            &[],
        );
        assert_eq!(missing_hits.len(), 1, "{missing_hits:?}");
        assert!(
            missing_hits[0]
                .detail
                .contains("no held quarantine payload"),
            "{missing_hits:?}"
        );
    }
}
