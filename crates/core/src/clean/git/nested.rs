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
    OPERATION_REFS, dir_identity, linked_worktrees, list_worktrees, operation_names,
    operations_in_progress, stat_path,
};
use crate::clean::deny::{Key, key, normalize};
use crate::error::BrotError;
use crate::ports::{FileId, FileKind, FsAtPort, FsPort, GitCall, GitClass, GitEnd, OpenDir};
use crate::types::CheckPorts;

/// Maximum `objects/info/alternates` file size brot reads before failing closed.
const ALTERNATES_MAX: usize = 256 * 1024;

/// Maximum directory depth when scanning a sibling peer for `objects/info/alternates`.
const MAX_SCAN_DEPTH: usize = 64;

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

/// Hard safety hazards on a candidate nested repository and all of its
/// initialized nested submodules (P25):
/// - unaccounted repositories under `<repo_git_dir>/modules/`;
/// - non-empty `<git_dir>/worktrees/` on the repo or any nested submodule;
/// - paused operation markers (`rebase-merge`, `MERGE_HEAD`, etc.) on the repo
///   or any nested submodule;
/// - paused or unreadable `reftable/` pseudo-refs (`CHERRY_PICK_HEAD`,
///   `REVERT_HEAD`, `MERGE_AUTOSTASH`), queried via hardened `BoundedGit`
///   (`-c core.hooksPath=/dev/null`, `GitClass::Read`), failing closed on any
///   present pseudo-ref or git error.
///
/// Returns human-readable hazard descriptions; empty means hazard-free.
///
/// # Errors
/// `BROT101` only when basic filesystem inspection fails unexpectedly.
pub(crate) fn check_repo_hazards(
    ports: &CheckPorts<'_>,
    repo_git_dir: &Path,
    accounted_module_ids: &[FileId],
    sub_git_dirs: &[(String, PathBuf)],
) -> Result<Vec<String>, BrotError> {
    let mut hazards = Vec::new();
    if let Some(what) =
        stale_entry::unaccounted_modules(ports.at, repo_git_dir, accounted_module_ids)?
    {
        hazards.push(format!("unaccounted repository in modules/: {what}"));
    }

    // Check the repository itself and every initialized nested submodule git dir.
    let mut targets: Vec<(Option<&str>, &Path)> = vec![(None, repo_git_dir)];
    for (sub_rel, sub_dir) in sub_git_dirs {
        targets.push((Some(sub_rel.as_str()), sub_dir.as_path()));
    }
    for (label, git_dir) in targets {
        let prefix = label.map_or_else(String::new, |s| format!("nested submodule {s}: "));

        // 1. Non-empty worktrees/.
        match linked_worktrees(ports.at, git_dir) {
            Ok(wts) if !wts.is_empty() => {
                let names: Vec<String> = wts
                    .iter()
                    .map(|(entry, wt)| wt.as_ref().unwrap_or(entry).display().to_string())
                    .collect();
                hazards.push(format!(
                    "{prefix}repository has linked worktree(s): {}",
                    names.join(", ")
                ));
            }
            Ok(_) => {}
            Err(e) => {
                hazards.push(format!("{prefix}cannot inspect worktrees/ ({})", e.message));
            }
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
        let has_reftable = !matches!(stat_path(ports.at, &git_dir.join("reftable")), Ok(None));
        if has_reftable {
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
    }
    Ok(hazards)
}

/// One parsed `objects/info/alternates` entry found inside a peer directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AlternateEntry {
    /// Path to the `objects/info/alternates` file itself.
    pub alternates_file: PathBuf,
    /// Resolved target object directory (normalized lexically).
    pub target: PathBuf,
}

/// Parse the contents of a Git `objects/info/alternates` file per
/// `gitrepository-layout(5)`:
/// - blank lines and `#` comment lines are skipped;
/// - lines starting with `"` are parsed as Git C-quoted paths;
/// - relative paths are resolved against `objects_dir`.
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
        let resolved = if p.is_absolute() {
            normalize(p)
        } else {
            normalize(&objects_dir.join(p))
        };
        out.push(resolved);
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
/// for every `objects/info/alternates` file, skipping `skip_ids` / `skip_path`
/// and pruning Git-internal leaf subtrees (`objects/pack`, `objects/00..ff`,
/// `.git/{refs,logs,hooks,rr-cache,branches,reftable}`).
///
/// Missing `peer_root` (`NotFound` / `NotADirectory`) returns `Ok(vec![])`.
/// Any unreadable `peer_root`, unreadable `alternates` file, or malformed
/// `alternates` entry returns `Err(reason)` so callers fail closed.
pub(crate) fn scan_alternates(
    at: &dyn FsAtPort,
    peer_root: &Path,
    skip_ids: &[FileId],
    skip_path: Option<&Path>,
) -> Result<Vec<AlternateEntry>, String> {
    let root_stat = match stat_path(at, peer_root) {
        Ok(Some(s)) if s.kind == FileKind::Dir => s,
        Ok(None) => return Ok(Vec::new()),
        Ok(Some(_)) => return Ok(Vec::new()),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(Vec::new());
        }
        Err(e) => {
            return Err(format!("cannot stat sibling {} ({e})", peer_root.display()));
        }
    };
    if skip_ids.contains(&root_stat.id) || skip_path.is_some_and(|p| p == peer_root) {
        return Ok(Vec::new());
    }
    let dir = match OpenDir::open(at, peer_root) {
        Ok(d) => d,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(Vec::new());
        }
        Err(e) => {
            return Err(format!("cannot open sibling {} ({e})", peer_root.display()));
        }
    };
    let mut entries = Vec::new();
    let in_git = peer_root
        .file_name()
        .is_some_and(|n| n.as_encoded_bytes().eq_ignore_ascii_case(b".git"));
    scan_dir(
        at,
        &dir,
        peer_root,
        root_stat.id.dev,
        skip_ids,
        skip_path,
        in_git,
        0,
        &mut entries,
    )?;
    Ok(entries)
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal recursive scan helper threads walk bounds and skip filters directly"
)]
fn scan_dir(
    at: &dyn FsAtPort,
    dir: &OpenDir<'_>,
    path: &Path,
    root_dev: u64,
    skip_ids: &[FileId],
    skip_path: Option<&Path>,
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
    let looks_like_git_dir =
        in_git_dir || (names.iter().any(|n| n == "HEAD") && names.iter().any(|n| n == "refs"));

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
        if stat.kind != FileKind::Dir || stat.id.dev != root_dev {
            continue;
        }
        let child_path = path.join(name);
        if skip_ids.contains(&stat.id) || skip_path.is_some_and(|p| p == child_path) {
            continue;
        }
        let child = match dir.open_at(name) {
            Ok(c) => c,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(e) => {
                return Err(format!("cannot open {} ({e})", child_path.display()));
            }
        };
        if looks_like_git_dir && bytes == b"objects" {
            read_objects_alternates(at, &child, &child_path, root_dev, out)?;
            continue;
        }
        let child_in_git = bytes.eq_ignore_ascii_case(b".git");
        scan_dir(
            at,
            &child,
            &child_path,
            root_dev,
            skip_ids,
            skip_path,
            child_in_git,
            depth + 1,
            out,
        )?;
    }
    Ok(())
}

fn read_objects_alternates(
    at: &dyn FsAtPort,
    objects_dir: &OpenDir<'_>,
    objects_path: &Path,
    root_dev: u64,
    out: &mut Vec<AlternateEntry>,
) -> Result<(), String> {
    let info_stat = match at.stat_at(objects_dir.id(), OsStr::new("info")) {
        Ok(Some(s)) if s.kind == FileKind::Dir && s.id.dev == root_dev => s,
        Ok(None) | Ok(Some(_)) => return Ok(()),
        Err(e) => {
            return Err(format!(
                "cannot stat {} ({e})",
                objects_path.join("info").display()
            ));
        }
    };
    let _ = info_stat;
    let info_dir = match objects_dir.open_at(OsStr::new("info")) {
        Ok(d) => d,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(());
        }
        Err(e) => {
            return Err(format!(
                "cannot open {} ({e})",
                objects_path.join("info").display()
            ));
        }
    };
    let alt_path = objects_path.join("info").join("alternates");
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
            let targets = parse_alternates(&bytes, objects_path)
                .map_err(|why| format!("{}: {why}", alt_path.display()))?;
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

    fn matches(&self, target: &Path, fs: &dyn FsPort, at: &dyn FsAtPort) -> bool {
        let tk = key(target);
        if self.keys.iter().any(|pk| tk.starts_with(pk)) {
            return true;
        }
        if let Ok(real) = fs.realpath(target) {
            let rk = key(&real);
            if self.keys.iter().any(|pk| rk.starts_with(pk)) {
                return true;
            }
        }
        if let Ok(Some(id)) = dir_identity(at, target)
            && self.ids.contains(&id)
        {
            return true;
        }
        false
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
    /// Canonical path of the peer worktree or directory.
    pub path: PathBuf,
    /// Common git directory when this peer is a `worktree` object.
    pub repo: Option<PathBuf>,
}

/// Check sibling worktrees (from `git worktree list` and `registered_peers`) for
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
    let self_id = dir_identity(at, &self_norm).ok().flatten();
    let mut skip_ids = Vec::new();
    if let Some(id) = self_id {
        skip_ids.push(id);
    }

    let mut peers: Vec<PathBuf> = Vec::new();
    let mut seen_keys: HashSet<Key> = HashSet::new();
    let mut seen_ids: HashSet<FileId> = HashSet::new();
    let mut push_peer = |p: PathBuf| {
        let norm = normalize(&p);
        let k = key(&norm);
        if k == key(&self_norm) {
            return;
        }
        let pid = dir_identity(at, &norm).ok().flatten();
        if let Some(id) = pid
            && (self_id == Some(id) || !seen_ids.insert(id))
        {
            return;
        }
        if seen_keys.insert(k) {
            peers.push(norm);
        }
    };

    let mut hits = Vec::new();
    if let Some(common) = outer_common {
        match list_worktrees(ports.git, common) {
            Ok(list) => {
                for l in list {
                    let p = PathBuf::from(l.path);
                    if p.is_absolute() {
                        push_peer(p);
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
        // Also check the outer common git directory itself for an alternates file.
        let common_norm = normalize(common);
        if key(&common_norm) != key(&self_norm)
            && !self_norm.starts_with(&common_norm)
            && let Ok(open_common) = OpenDir::open(at, &common_norm)
            && let Ok(Some(obj_stat)) = at.stat_at(open_common.id(), OsStr::new("objects"))
            && obj_stat.kind == FileKind::Dir
            && let Ok(obj_dir) = open_common.open_at(OsStr::new("objects"))
        {
            let mut common_alts = Vec::new();
            match read_objects_alternates(
                at,
                &obj_dir,
                &common_norm.join("objects"),
                obj_stat.id.dev,
                &mut common_alts,
            ) {
                Ok(()) => {
                    for alt in common_alts {
                        for prov in providers {
                            if prov.matches(&alt.target, fs, at) {
                                hits.push(BorrowerHit {
                                    provider: prov.repo_root.clone(),
                                    borrower: common_norm.clone(),
                                    detail: alt.alternates_file.display().to_string(),
                                    assumed_in_dry_run: false,
                                });
                            }
                        }
                    }
                }
                Err(why) => {
                    hits.push(BorrowerHit {
                        provider: providers[0].repo_root.clone(),
                        borrower: common_norm.clone(),
                        detail: why,
                        assumed_in_dry_run: false,
                    });
                }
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
        let relevant = match (&rp.repo, outer_common) {
            (Some(repo), Some(_)) => {
                let rk = key(&normalize(repo));
                common_keys.contains(&rk)
                    || fs
                        .realpath(repo)
                        .ok()
                        .is_some_and(|r| common_keys.contains(&key(&r)))
            }
            (_, None) => rp
                .path
                .parent()
                .map(|p| key(&normalize(p)))
                .is_some_and(|pk| self_parent.as_ref() == Some(&pk)),
            _ => false,
        };
        if relevant {
            push_peer(rp.path.clone());
        }
    }

    let assumed_keys: Vec<Key> = dry_run_assumed_removed
        .iter()
        .flat_map(|p| {
            let n = normalize(p);
            let mut ks = vec![key(&n)];
            if let Ok(r) = fs.realpath(&n) {
                let rk = key(&r);
                if !ks.contains(&rk) {
                    ks.push(rk);
                }
            }
            ks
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
        let pk = key(peer);
        if assumed_keys.contains(&pk) {
            return true;
        }
        if let Ok(r) = fs.realpath(peer)
            && assumed_keys.contains(&key(&r))
        {
            return true;
        }
        dir_identity(at, peer)
            .ok()
            .flatten()
            .is_some_and(|id| assumed_ids.contains(&id))
    };

    for peer in peers {
        let assumed = is_assumed_removed(&peer);
        match scan_alternates(at, &peer, &skip_ids, Some(&self_norm)) {
            Ok(alts) => {
                for alt in alts {
                    for prov in providers {
                        if prov.matches(&alt.target, fs, at) {
                            let hit = BorrowerHit {
                                provider: prov.repo_root.clone(),
                                borrower: peer.clone(),
                                detail: alt.alternates_file.display().to_string(),
                                assumed_in_dry_run: assumed,
                            };
                            if !hits.contains(&hit) {
                                hits.push(hit);
                            }
                        }
                    }
                }
            }
            Err(why) => {
                // Fail closed if a surviving sibling cannot be inspected.
                if !assumed {
                    hits.push(BorrowerHit {
                        provider: providers[0].repo_root.clone(),
                        borrower: peer.clone(),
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
        let Ok(alts) = scan_alternates(at, b_path, &[], None) else {
            continue;
        };
        for alt in &alts {
            let tk = key(&alt.target);
            let real_tk = fs.realpath(&alt.target).ok().map(|r| key(&r));
            let target_id = dir_identity(at, &alt.target).ok().flatten();
            for (p_idx, _, p_keys, p_id) in &live {
                if p_idx == b_idx {
                    continue;
                }
                let matched = p_keys.iter().any(|pk| {
                    tk.starts_with(pk) || real_tk.as_ref().is_some_and(|rk| rk.starts_with(pk))
                }) || (target_id.is_some() && target_id == *p_id);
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
                PathBuf::from("/w/wt1/rel/objects"),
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
        let hazards = check_repo_hazards(&cp, git_dir, &[], &[]).unwrap();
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
        let hazards = check_repo_hazards(&cp, git_dir, &[], &[]).unwrap();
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
        let hazards = check_repo_hazards(&cp, git_dir, &[], &[]).unwrap();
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
            check_repo_hazards(&cp2, git_dir, &[], &[])
                .unwrap()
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
}
