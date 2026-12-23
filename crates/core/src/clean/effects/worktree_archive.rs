//! Worktree `archive` mode capture and restore (design §6.2, §9.5; P23).
//!
//! Captures HEAD backup ref metadata, uncommitted staged and unstaged diff
//! patches, and untracked non-ignored files into a brot-managed archive bundle
//! inside the central quarantine area:
//! ```text
//! <central>/<machine_id>/<obj-id>/<n>/item/<wt_basename>/
//!   manifest.json
//!   staged.patch       (when non-empty)
//!   unstaged.patch     (when non-empty)
//!   untracked/<rel>    (regular untracked files; symlinks recorded in manifest)
//! ```
//! `brot object restore <id>` reads `manifest.json`, refuses `BROT507` when the
//! original worktree path is occupied, recreates the worktree via
//! `git worktree add`, restores private refs, reapplies `staged.patch` and
//! `unstaged.patch`, and restores untracked files and symlinks.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::Step;
use crate::clean::git::worktree_checks::list_worktrees;
use crate::clean::git::{call, refs};
use crate::clean::model::{ApprovedPlan, BackupRef, Effect, ExecFailure, PhaseMarker};
use crate::clean::quarantine::capture::{self, Attempt};
use crate::clean::quarantine::delete::{Hooks, delete_attempt};
use crate::clean::quarantine::layout::{self, Place, changed, io_err};
use crate::error::{BrotError, ErrorCode};
use crate::ports::{
    CleanPorts, FileKind, FsAtPort, FsMutPort, GitCall, GitClass, GitRunPort, OpenDir,
};
use crate::types::ExecCx;

const MANIFEST_FILE: &str = "manifest.json";
const STAGED_PATCH_FILE: &str = "staged.patch";
const UNSTAGED_PATCH_FILE: &str = "unstaged.patch";
const UNTRACKED_DIR: &str = "untracked";
const ARCHIVE_FORMAT_V1: u32 = 1;

/// Bound on `manifest.json` size (4 MiB).
const MAX_MANIFEST_BYTES: usize = 4 * 1024 * 1024;
/// Bound on any single archived patch or untracked file (64 MiB).
const MAX_PAYLOAD_FILE_BYTES: usize = 64 * 1024 * 1024;

/// One archived private worktree ref.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ArchivedPrivateRef {
    pub source_ref: String,
    pub backup_ref: String,
    pub target: String,
}

/// One archived untracked non-ignored entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub(crate) enum ArchivedUntracked {
    File { rel: String, mode: u32 },
    Symlink { rel: String, target: String },
}

/// `manifest.json` stored inside `<attempt>/item/<wt_basename>/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WorktreeArchiveManifest {
    pub format: u32,
    pub common_dir: String,
    pub worktree_path: String,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub backup_ref: Option<String>,
    pub private_refs: Vec<ArchivedPrivateRef>,
    pub has_staged_patch: bool,
    pub has_unstaged_patch: bool,
    pub untracked: Vec<ArchivedUntracked>,
}

/// How `git worktree add` should recreate the worktree during restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RestoreBranchMode {
    /// Existing local branch at exact archived HEAD and not checked out elsewhere.
    Existing(String),
    /// Recreate the missing local branch at `start_point`.
    Create { name: String, start_point: String },
    /// Detached checkout at `start_point`.
    Detach(String),
    /// Unborn branch (`head == None`).
    Orphan(String),
}

/// Validated state ready to recreate a worktree archive.
#[derive(Debug, Clone)]
pub(crate) struct PreparedRestore {
    pub manifest: WorktreeArchiveManifest,
    pub common_dir: PathBuf,
    pub worktree_path: PathBuf,
    pub branch_mode: RestoreBranchMode,
}

fn release(e: BrotError) -> ExecFailure {
    ExecFailure::release(e)
}

/// Split a forward-slash relative path into safe single-component segments.
fn validate_rel_components(rel: &str) -> Result<Vec<&str>, BrotError> {
    if rel.is_empty() || rel.starts_with('/') || rel.ends_with('/') || rel.contains('\0') {
        return Err(changed(format!("invalid archive relative path {rel:?}")));
    }
    let parts: Vec<&str> = rel.split('/').collect();
    if parts
        .iter()
        .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return Err(changed(format!("invalid archive relative path {rel:?}")));
    }
    Ok(parts)
}

/// Ensure nested subdirectories `parents` exist inside `root` without following
/// symlinks, returning an open handle to the deepest directory.
fn ensure_rel_dirs<'a>(
    fs: &'a dyn FsMutPort,
    root: &OpenDir<'a>,
    base_path: &Path,
    parents: &[&str],
    dir_mode: u32,
) -> Result<OpenDir<'a>, BrotError> {
    let at: &'a dyn FsAtPort = fs;
    let mut cur_path = base_path.to_path_buf();
    let mut cur: Option<OpenDir<'a>> = None;
    for &seg in parents {
        let holder = cur.as_ref().unwrap_or(root);
        cur_path.push(seg);
        match fs.mkdir_at(holder.id(), OsStr::new(seg), dir_mode) {
            Ok(()) => {
                fs.sync_dir(holder.id())
                    .map_err(|e| io_err(&cur_path, &e))?;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_err(&cur_path, &e)),
        }
        let next = OpenDir::open_at(holder, OsStr::new(seg)).map_err(|e| io_err(&cur_path, &e))?;
        let st = at.stat_dir(next.id()).map_err(|e| io_err(&cur_path, &e))?;
        if st.kind != FileKind::Dir {
            return Err(changed(format!(
                "{} is not a directory",
                cur_path.display()
            )));
        }
        cur = Some(next);
    }
    match cur {
        Some(d) => Ok(d),
        None => OpenDir::open(at, base_path).map_err(|e| io_err(base_path, &e)),
    }
}

/// Open an existing nested subdirectory chain inside `root` without following symlinks.
fn open_rel_parent<'a>(
    root: &OpenDir<'a>,
    base_path: &Path,
    parents: &[&str],
) -> Result<Option<OpenDir<'a>>, BrotError> {
    let mut cur_path = base_path.to_path_buf();
    let mut cur: Option<OpenDir<'a>> = None;
    for &seg in parents {
        let holder = cur.as_ref().unwrap_or(root);
        cur_path.push(seg);
        let next = holder
            .open_at(OsStr::new(seg))
            .map_err(|e| io_err(&cur_path, &e))?;
        cur = Some(next);
    }
    Ok(cur)
}

/// Best-effort cleanup of the archive attempt directory when a subsequent
/// `GitWorktreeRemove` releases the claim before removing the worktree.
pub(crate) fn discard_archive(plan: &ApprovedPlan, cx: &ExecCx<'_>) {
    let (Some(capture), Some(item)) = (plan.plan().captures.first(), cx.item) else {
        return;
    };
    let place = Place::new(
        capture.area_dir.clone(),
        capture.area,
        &capture.machine_id,
        cx.object,
        item.id,
        capture.root.file_name().unwrap_or_default(),
    );
    let at: &dyn FsAtPort = cx.ports.fs;
    let Ok(object_dir) = OpenDir::open(at, &place.object_dir()) else {
        return;
    };
    let n_name = place.n.0.to_string();
    let Ok(attempt) = object_dir.open_at(OsStr::new(&n_name)) else {
        return;
    };
    let checkpoint = |_| {};
    let interrupted = || None;
    let _ = delete_attempt(
        cx.ports.fs,
        cx.ports.mounts,
        &object_dir,
        attempt,
        &place.attempt_dir(),
        &place.basename,
        &Hooks {
            checkpoint: &checkpoint,
            interrupted: &interrupted,
        },
    );
}

/// Remove an initialized attempt directory best-effort on archive capture failure.
fn cleanup_attempt(attempt: Attempt<'_>, cx: &ExecCx<'_>) {
    let Attempt {
        place,
        object_dir,
        attempt,
        item_dir,
        ..
    } = attempt;
    drop(item_dir);
    let checkpoint = |_| {};
    let interrupted = || None;
    let _ = delete_attempt(
        cx.ports.fs,
        cx.ports.mounts,
        &object_dir,
        attempt,
        &place.attempt_dir(),
        &place.basename,
        &Hooks {
            checkpoint: &checkpoint,
            interrupted: &interrupted,
        },
    );
}

fn run_git_read(cwd: &Path, args: &[&str], git: &dyn GitRunPort) -> Result<Vec<u8>, BrotError> {
    let c = call::plain(cwd, GitClass::Read, args);
    let out = call::finished(git, &c)?;
    if !out.success() {
        return Err(call::failure(&c, &out));
    }
    Ok(out.stdout)
}

/// Execute `Effect::GitWorktreeArchive`: write archive bundle into central
/// quarantine and commit `PhaseMarker::Verified`.
pub(super) fn run(
    effect: &Effect,
    plan: &ApprovedPlan,
    cx: &ExecCx<'_>,
) -> Result<Step, ExecFailure> {
    let Effect::GitWorktreeArchive {
        common_dir,
        path,
        head,
        branch,
        backup_refs,
    } = effect
    else {
        return Err(release(BrotError::new(
            ErrorCode::Unexpected,
            "the worktree archive effect was given another effect",
        )));
    };
    let machine_id = plan
        .plan()
        .captures
        .first()
        .map(|c| c.machine_id.as_str())
        .ok_or_else(|| {
            release(BrotError::new(
                ErrorCode::Unexpected,
                "worktree archive plan has no planned capture",
            ))
        })?;

    let attempt = capture::begin_central_attempt(path, machine_id, cx).map_err(release)?;
    if let Some(code) = cx.host.interrupted() {
        cleanup_attempt(attempt, cx);
        return Err(release(BrotError::new(
            code,
            "interrupted before worktree archive; nothing was removed",
        )));
    }

    let written = write_bundle(&attempt, common_dir, path, head, branch, backup_refs, cx);
    let (manifest, size_bytes) = match written {
        Ok(m) => m,
        Err(e) => {
            cleanup_attempt(attempt, cx);
            return Err(release(e));
        }
    };

    if let Err(e) = cx.host.set_quarantine_size(size_bytes) {
        cleanup_attempt(attempt, cx);
        return Err(release(e));
    }

    if let Err(e) = cx.host.mark(PhaseMarker::Verified) {
        cleanup_attempt(attempt, cx);
        return Err(release(e));
    }
    cx.host.checkpoint(crate::clean::Checkpoint::AfterVerified);

    let bundle_path = attempt.place.item_path();
    Ok(Step::Done(json!({
        "bundle": bundle_path.display().to_string(),
        "backup_ref": manifest.backup_ref,
        "has_staged_patch": manifest.has_staged_patch,
        "has_unstaged_patch": manifest.has_unstaged_patch,
        "untracked_count": manifest.untracked.len(),
    })))
}

fn write_bundle(
    attempt: &Attempt<'_>,
    common_dir: &Path,
    worktree_path: &Path,
    head: &Option<String>,
    branch: &Option<String>,
    backup_refs: &[BackupRef],
    cx: &ExecCx<'_>,
) -> Result<(WorktreeArchiveManifest, i64), BrotError> {
    let fs = cx.ports.fs;
    let at: &dyn FsAtPort = fs;
    let git = cx.ports.git;
    let uid = cx.ports.env.uid;
    let mut size_bytes: u64 = 0;

    let bundle_path = attempt.place.item_path();
    fs.mkdir_at(attempt.item_dir.id(), &attempt.place.basename, 0o700)
        .map_err(|e| io_err(&bundle_path, &e))?;
    let bundle = layout::open_component(
        &attempt.item_dir,
        &attempt.place.basename,
        &bundle_path,
        uid,
    )?
    .ok_or_else(|| changed(format!("{} vanished", bundle_path.display())))?;

    // 1. Staged diff patch (`HEAD -> INDEX`).
    let staged_args: &[&str] = if head.is_some() {
        &["diff", "--cached", "--binary", "HEAD"]
    } else {
        &["diff", "--cached", "--binary"]
    };
    let staged_patch = run_git_read(worktree_path, staged_args, git)?;
    let has_staged_patch = !staged_patch.is_empty();
    if has_staged_patch {
        if staged_patch.len() > MAX_PAYLOAD_FILE_BYTES {
            return Err(BrotError::new(
                ErrorCode::Io,
                format!(
                    "staged diff of {} exceeds {} bytes archive limit",
                    worktree_path.display(),
                    MAX_PAYLOAD_FILE_BYTES
                ),
            ));
        }
        fs.create_file_at(bundle.id(), OsStr::new(STAGED_PATCH_FILE), &staged_patch)
            .map_err(|e| io_err(&bundle_path.join(STAGED_PATCH_FILE), &e))?;
        size_bytes = size_bytes.saturating_add(staged_patch.len() as u64);
    }

    // 2. Unstaged diff patch (`INDEX -> WORKTREE`).
    let unstaged_patch = run_git_read(worktree_path, &["diff", "--binary"], git)?;
    let has_unstaged_patch = !unstaged_patch.is_empty();
    if has_unstaged_patch {
        if unstaged_patch.len() > MAX_PAYLOAD_FILE_BYTES {
            return Err(BrotError::new(
                ErrorCode::Io,
                format!(
                    "unstaged diff of {} exceeds {} bytes archive limit",
                    worktree_path.display(),
                    MAX_PAYLOAD_FILE_BYTES
                ),
            ));
        }
        fs.create_file_at(
            bundle.id(),
            OsStr::new(UNSTAGED_PATCH_FILE),
            &unstaged_patch,
        )
        .map_err(|e| io_err(&bundle_path.join(UNSTAGED_PATCH_FILE), &e))?;
        size_bytes = size_bytes.saturating_add(unstaged_patch.len() as u64);
    }

    // 3. Untracked non-ignored files (`git ls-files --others --exclude-standard -z`).
    let untracked_raw = run_git_read(
        worktree_path,
        &["ls-files", "--others", "--exclude-standard", "-z"],
        git,
    )?;
    let wt_root = OpenDir::open(at, worktree_path).map_err(|e| io_err(worktree_path, &e))?;
    let untracked_base = bundle_path.join(UNTRACKED_DIR);
    let mut untracked_dir: Option<OpenDir<'_>> = None;
    let mut untracked = Vec::new();

    for entry in untracked_raw.split(|b| *b == 0) {
        if entry.is_empty() {
            continue;
        }
        let rel = std::str::from_utf8(entry).map_err(|_| {
            BrotError::new(
                ErrorCode::Io,
                format!(
                    "untracked path in {} is not valid UTF-8",
                    worktree_path.display()
                ),
            )
        })?;
        // Skip nested repository entries printed with trailing slash.
        if rel.ends_with('/') {
            continue;
        }
        let parts = validate_rel_components(rel)?;
        let (leaf, parents) = parts
            .split_last()
            .ok_or_else(|| changed(format!("empty archive relative path {rel:?}")))?;
        let src_parent_guard = open_rel_parent(&wt_root, worktree_path, parents)?;
        let src_parent = src_parent_guard.as_ref().unwrap_or(&wt_root);
        let src_path = worktree_path.join(rel);
        let Some(st) = at
            .stat_at(src_parent.id(), OsStr::new(leaf))
            .map_err(|e| io_err(&src_path, &e))?
        else {
            continue;
        };
        match st.kind {
            FileKind::File => {
                let bytes = at
                    .read_file_at(src_parent.id(), OsStr::new(leaf), MAX_PAYLOAD_FILE_BYTES)
                    .map_err(|e| io_err(&src_path, &e))?;
                if untracked_dir.is_none() {
                    fs.mkdir_at(bundle.id(), OsStr::new(UNTRACKED_DIR), 0o700)
                        .map_err(|e| io_err(&untracked_base, &e))?;
                    let d = layout::open_component(
                        &bundle,
                        OsStr::new(UNTRACKED_DIR),
                        &untracked_base,
                        uid,
                    )?
                    .ok_or_else(|| changed(format!("{} vanished", untracked_base.display())))?;
                    untracked_dir = Some(d);
                }
                let uroot = untracked_dir.as_ref().ok_or_else(|| {
                    BrotError::new(ErrorCode::Unexpected, "untracked dir missing")
                })?;
                let dst_parent_guard = if parents.is_empty() {
                    None
                } else {
                    Some(ensure_rel_dirs(fs, uroot, &untracked_base, parents, 0o700)?)
                };
                let dst_parent = dst_parent_guard.as_ref().unwrap_or(uroot);
                let mode = st.mode & 0o777;
                fs.create_file_mode_at(dst_parent.id(), OsStr::new(leaf), &bytes, mode)
                    .map_err(|e| io_err(&untracked_base.join(rel), &e))?;
                size_bytes = size_bytes.saturating_add(bytes.len() as u64);
                fs.sync_dir(dst_parent.id())
                    .map_err(|e| io_err(&untracked_base, &e))?;
                untracked.push(ArchivedUntracked::File {
                    rel: rel.to_owned(),
                    mode,
                });
            }
            FileKind::Symlink => {
                let target_os = at
                    .read_link_at(src_parent.id(), OsStr::new(leaf))
                    .map_err(|e| io_err(&src_path, &e))?;
                let target = target_os.to_str().ok_or_else(|| {
                    BrotError::new(
                        ErrorCode::Io,
                        format!(
                            "symlink target of {} is not valid UTF-8",
                            src_path.display()
                        ),
                    )
                })?;
                untracked.push(ArchivedUntracked::Symlink {
                    rel: rel.to_owned(),
                    target: target.to_owned(),
                });
            }
            _ => {}
        }
    }

    // 4. Write `manifest.json` and flush.
    let head_backup = backup_refs
        .iter()
        .find(|r| r.source_ref.as_deref() == Some("HEAD"))
        .map(|r| r.name.clone());
    let private_refs = backup_refs
        .iter()
        .filter_map(|r| {
            let src = r.source_ref.as_deref()?;
            (src != "HEAD").then(|| ArchivedPrivateRef {
                source_ref: src.to_owned(),
                backup_ref: r.name.clone(),
                target: r.target.clone(),
            })
        })
        .collect();
    let manifest = WorktreeArchiveManifest {
        format: ARCHIVE_FORMAT_V1,
        common_dir: common_dir.display().to_string(),
        worktree_path: worktree_path.display().to_string(),
        head: head.clone(),
        branch: branch.clone(),
        backup_ref: head_backup,
        private_refs,
        has_staged_patch,
        has_unstaged_patch,
        untracked,
    };
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| {
        BrotError::new(
            ErrorCode::Unexpected,
            format!("serializing worktree archive manifest: {e}"),
        )
    })?;
    fs.create_file_at(bundle.id(), OsStr::new(MANIFEST_FILE), &manifest_bytes)
        .map_err(|e| io_err(&bundle_path.join(MANIFEST_FILE), &e))?;
    size_bytes = size_bytes.saturating_add(manifest_bytes.len() as u64);
    fs.sync_dir(bundle.id())
        .map_err(|e| io_err(&bundle_path, &e))?;
    fs.sync_dir(attempt.item_dir.id())
        .map_err(|e| io_err(&attempt.place.item_dir(), &e))?;
    Ok((manifest, i64::try_from(size_bytes).unwrap_or(i64::MAX)))
}

/// Validate a held worktree archive bundle before setting `RestoreStarted`.
///
/// Refuses `BROT507` if the target worktree path is occupied or its parent is
/// missing, and `BROT509` if the manifest, repository, or archived commit is
/// missing or corrupt.
pub(crate) fn prepare_restore<'a>(
    place: &Place,
    item_dir: &OpenDir<'a>,
    ports: &CleanPorts<'a>,
) -> Result<(OpenDir<'a>, PreparedRestore), BrotError> {
    let at: &dyn FsAtPort = ports.fs;
    let git = ports.git;
    let bundle_path = place.item_path();
    let bundle = item_dir
        .open_at(&place.basename)
        .map_err(|e| io_err(&bundle_path, &e))?;
    let raw = at
        .read_file_at(bundle.id(), OsStr::new(MANIFEST_FILE), MAX_MANIFEST_BYTES)
        .map_err(|e| {
            changed(format!(
                "cannot read worktree archive manifest {}: {e}",
                bundle_path.join(MANIFEST_FILE).display()
            ))
        })?;
    let manifest: WorktreeArchiveManifest = serde_json::from_slice(&raw).map_err(|e| {
        changed(format!(
            "corrupt worktree archive manifest {}: {e}",
            bundle_path.join(MANIFEST_FILE).display()
        ))
    })?;
    if manifest.format != ARCHIVE_FORMAT_V1 {
        return Err(changed(format!(
            "unsupported worktree archive format {} in {}",
            manifest.format,
            bundle_path.join(MANIFEST_FILE).display()
        )));
    }

    // Validate all untracked relative paths up front before touching anything.
    for u in &manifest.untracked {
        let rel = match u {
            ArchivedUntracked::File { rel, .. } | ArchivedUntracked::Symlink { rel, .. } => rel,
        };
        validate_rel_components(rel)?;
    }

    let worktree_path = PathBuf::from(&manifest.worktree_path);
    let (Some(parent_path), Some(leaf)) = (worktree_path.parent(), worktree_path.file_name())
    else {
        return Err(changed(format!(
            "{} has no parent directory",
            worktree_path.display()
        )));
    };
    let parent = match OpenDir::open(at, parent_path) {
        Ok(p) => p,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Err(BrotError::new(
                ErrorCode::TargetMoved,
                format!(
                    "{} does not exist; nothing was restored",
                    parent_path.display()
                ),
            ));
        }
        Err(e) => return Err(io_err(parent_path, &e)),
    };
    if at
        .stat_at(parent.id(), leaf)
        .map_err(|e| io_err(&worktree_path, &e))?
        .is_some()
    {
        return Err(BrotError::new(
            ErrorCode::TargetMoved,
            format!(
                "{} is occupied; nothing was restored",
                worktree_path.display()
            ),
        ));
    }

    let common_dir = PathBuf::from(&manifest.common_dir);
    OpenDir::open(at, &common_dir).map_err(|e| {
        changed(format!(
            "repository {} is not accessible: {e}",
            common_dir.display()
        ))
    })?;

    let branch_mode = choose_branch_mode(&manifest, &common_dir, git)?;

    Ok((
        bundle,
        PreparedRestore {
            manifest,
            common_dir,
            worktree_path,
            branch_mode,
        },
    ))
}

fn choose_branch_mode(
    manifest: &WorktreeArchiveManifest,
    common_dir: &Path,
    git: &dyn GitRunPort,
) -> Result<RestoreBranchMode, BrotError> {
    let branch_name = manifest
        .branch
        .as_deref()
        .and_then(|b| b.strip_prefix("refs/heads/"));
    let Some(head) = manifest.head.as_deref() else {
        let name = branch_name.ok_or_else(|| {
            changed("worktree archive has neither HEAD commit nor branch name".to_owned())
        })?;
        return Ok(RestoreBranchMode::Orphan(name.to_owned()));
    };

    // Resolve the start point: prefer backup_ref if it points at `head`, else verify `head`.
    let start_point = if let Some(backup) = manifest.backup_ref.as_deref() {
        match refs::read_ref(common_dir, backup, git)? {
            Some(sha) if sha == head => backup.to_owned(),
            _ => {
                verify_commit(common_dir, head, git)?;
                head.to_owned()
            }
        }
    } else {
        verify_commit(common_dir, head, git)?;
        head.to_owned()
    };

    let Some(name) = branch_name else {
        return Ok(RestoreBranchMode::Detach(start_point));
    };
    let full_ref = format!("refs/heads/{name}");
    let checked_out_elsewhere = list_worktrees(git, common_dir)?
        .iter()
        .any(|w| w.branch.as_deref() == Some(full_ref.as_str()));
    match refs::read_ref(common_dir, &full_ref, git)? {
        Some(cur) if cur == head && !checked_out_elsewhere => {
            Ok(RestoreBranchMode::Existing(name.to_owned()))
        }
        None => Ok(RestoreBranchMode::Create {
            name: name.to_owned(),
            start_point,
        }),
        Some(_) => Ok(RestoreBranchMode::Detach(start_point)),
    }
}

fn verify_commit(common_dir: &Path, sha: &str, git: &dyn GitRunPort) -> Result<(), BrotError> {
    let spec = format!("{sha}^{{commit}}");
    let args = ["rev-parse", "--verify", "--quiet", &spec];
    let c = call::plain(common_dir, GitClass::Read, &args);
    let out = call::finished(git, &c)?;
    if !out.success() {
        return Err(changed(format!(
            "archived commit {sha} is no longer present in {}",
            common_dir.display()
        )));
    }
    Ok(())
}

/// Recreate the worktree and reapply all archived state (patches, private refs,
/// untracked files & symlinks).
///
/// Returns `Err((worktree_created, err))` so the caller knows whether to clear
/// `RestoreStarted` (`!worktree_created`).
pub(crate) fn apply_restore(
    prep: &PreparedRestore,
    bundle: &OpenDir<'_>,
    bundle_path: &Path,
    ports: &CleanPorts<'_>,
) -> Result<(), (bool, BrotError)> {
    let fs = ports.fs;
    let at: &dyn FsAtPort = fs;
    let git = ports.git;
    let wt_str = prep.worktree_path.display().to_string();

    // 1. Recreate the worktree at its original path.
    let add_args: Vec<String> = match &prep.branch_mode {
        RestoreBranchMode::Existing(name) => {
            vec![
                "worktree".into(),
                "add".into(),
                wt_str.clone(),
                name.clone(),
            ]
        }
        RestoreBranchMode::Create { name, start_point } => vec![
            "worktree".into(),
            "add".into(),
            "-b".into(),
            name.clone(),
            wt_str.clone(),
            start_point.clone(),
        ],
        RestoreBranchMode::Detach(start_point) => vec![
            "worktree".into(),
            "add".into(),
            "--detach".into(),
            wt_str.clone(),
            start_point.clone(),
        ],
        RestoreBranchMode::Orphan(name) => vec![
            "worktree".into(),
            "add".into(),
            "--orphan".into(),
            "-b".into(),
            name.clone(),
            wt_str.clone(),
        ],
    };
    let arg_refs: Vec<&str> = add_args.iter().map(String::as_str).collect();
    let c = call::plain(&prep.common_dir, GitClass::Write, &arg_refs);
    let out = call::finished(git, &c).map_err(|e| (false, e))?;
    if !out.success() {
        // Double-check whether the target became occupied in a race.
        let occupied = prep
            .worktree_path
            .parent()
            .zip(prep.worktree_path.file_name())
            .and_then(|(p, n)| {
                OpenDir::open(at, p)
                    .ok()
                    .and_then(|d| at.stat_at(d.id(), n).ok())
            })
            .flatten()
            .is_some();
        if occupied {
            return Err((
                false,
                BrotError::new(
                    ErrorCode::TargetMoved,
                    format!(
                        "{} is occupied; nothing was restored",
                        prep.worktree_path.display()
                    ),
                ),
            ));
        }
        return Err((false, call::failure(&c, &out)));
    }

    // Past worktree creation: any failure below reports `worktree_created = true`.
    // 2. Restore private refs.
    for pref in &prep.manifest.private_refs {
        let args = ["update-ref", pref.source_ref.as_str(), pref.target.as_str()];
        let c = call::plain(&prep.worktree_path, GitClass::Write, &args);
        let out = call::finished(git, &c).map_err(|e| (true, e))?;
        if !out.success() {
            return Err((true, call::failure(&c, &out)));
        }
    }

    // 3. Reapply staged diff patch into index + working tree.
    if prep.manifest.has_staged_patch {
        let bytes = at
            .read_file_at(
                bundle.id(),
                OsStr::new(STAGED_PATCH_FILE),
                MAX_PAYLOAD_FILE_BYTES,
            )
            .map_err(|e| (true, io_err(&bundle_path.join(STAGED_PATCH_FILE), &e)))?;
        let c = GitCall {
            cwd: &prep.worktree_path,
            git_dir: None,
            config: &[],
            args: &["apply", "--index", "--binary"],
            stdin: Some(&bytes),
            class: GitClass::Write,
        };
        let out = call::finished(git, &c).map_err(|e| (true, e))?;
        if !out.success() {
            return Err((true, call::failure(&c, &out)));
        }
    }

    // 4. Reapply unstaged diff patch into working tree.
    if prep.manifest.has_unstaged_patch {
        let bytes = at
            .read_file_at(
                bundle.id(),
                OsStr::new(UNSTAGED_PATCH_FILE),
                MAX_PAYLOAD_FILE_BYTES,
            )
            .map_err(|e| (true, io_err(&bundle_path.join(UNSTAGED_PATCH_FILE), &e)))?;
        let c = GitCall {
            cwd: &prep.worktree_path,
            git_dir: None,
            config: &[],
            args: &["apply", "--binary"],
            stdin: Some(&bytes),
            class: GitClass::Write,
        };
        let out = call::finished(git, &c).map_err(|e| (true, e))?;
        if !out.success() {
            return Err((true, call::failure(&c, &out)));
        }
    }

    // 5. Reapply untracked files and symlinks.
    if !prep.manifest.untracked.is_empty() {
        let wt_root = OpenDir::open(at, &prep.worktree_path)
            .map_err(|e| (true, io_err(&prep.worktree_path, &e)))?;
        let untracked_base = bundle_path.join(UNTRACKED_DIR);
        let mut untracked_src: Option<OpenDir<'_>> = None;
        for entry in &prep.manifest.untracked {
            match entry {
                ArchivedUntracked::File { rel, mode } => {
                    if untracked_src.is_none() {
                        let d = bundle
                            .open_at(OsStr::new(UNTRACKED_DIR))
                            .map_err(|e| (true, io_err(&untracked_base, &e)))?;
                        untracked_src = Some(d);
                    }
                    let uroot = untracked_src.as_ref().ok_or_else(|| {
                        (
                            true,
                            BrotError::new(ErrorCode::Unexpected, "untracked dir missing"),
                        )
                    })?;
                    let parts = validate_rel_components(rel).map_err(|e| (true, e))?;
                    let (leaf, parents) = parts.split_last().ok_or_else(|| {
                        (
                            true,
                            changed(format!("empty archive relative path {rel:?}")),
                        )
                    })?;
                    let src_parent_guard =
                        open_rel_parent(uroot, &untracked_base, parents).map_err(|e| (true, e))?;
                    let src_parent = src_parent_guard.as_ref().unwrap_or(uroot);
                    let bytes = at
                        .read_file_at(src_parent.id(), OsStr::new(leaf), MAX_PAYLOAD_FILE_BYTES)
                        .map_err(|e| (true, io_err(&untracked_base.join(rel), &e)))?;
                    let dst_parent_guard = if parents.is_empty() {
                        None
                    } else {
                        Some(
                            ensure_rel_dirs(fs, &wt_root, &prep.worktree_path, parents, 0o755)
                                .map_err(|e| (true, e))?,
                        )
                    };
                    let dst_parent = dst_parent_guard.as_ref().unwrap_or(&wt_root);
                    fs.create_file_mode_at(dst_parent.id(), OsStr::new(leaf), &bytes, *mode)
                        .map_err(|e| (true, io_err(&prep.worktree_path.join(rel), &e)))?;
                    let _ = fs.sync_dir(dst_parent.id());
                }
                ArchivedUntracked::Symlink { rel, target } => {
                    let parts = validate_rel_components(rel).map_err(|e| (true, e))?;
                    let (leaf, parents) = parts.split_last().ok_or_else(|| {
                        (
                            true,
                            changed(format!("empty archive relative path {rel:?}")),
                        )
                    })?;
                    let dst_parent_guard = if parents.is_empty() {
                        None
                    } else {
                        Some(
                            ensure_rel_dirs(fs, &wt_root, &prep.worktree_path, parents, 0o755)
                                .map_err(|e| (true, e))?,
                        )
                    };
                    let dst_parent = dst_parent_guard.as_ref().unwrap_or(&wt_root);
                    fs.symlink_at(dst_parent.id(), OsStr::new(leaf), OsStr::new(target))
                        .map_err(|e| (true, io_err(&prep.worktree_path.join(rel), &e)))?;
                    let _ = fs.sync_dir(dst_parent.id());
                }
            }
        }
        let _ = fs.sync_dir(wt_root.id());
    }

    Ok(())
}
