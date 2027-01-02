//! The worktree type check, in the order of design §6.2. Lane C2.
//!
//! Also the reads the worktree plan and the `GitWorktreeRemove` effect
//! share with the check: the git calls, the `git worktree list` parser and
//! the one matcher that finds the object's entry in that list.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use super::{branch, call, stale_entry};
use crate::clean::model::{EndOfLifeProof, Refusal, RefusalKey, TypeCheck};
use crate::error::{BrotError, ErrorCode};
use crate::ports::{
    EntryStat, FileId, FileKind, FsAtPort, GitCall, GitClass, GitEnd, GitOutput, GitRunPort,
    OpenDir,
};
use crate::types::{CheckPorts, ObjectView};

/// The completeness check of design §6.2 (`completeness::check`), passed
/// in so the checks of this file can be tested on their own.
pub(crate) type Completeness =
    fn(&Path, &[&str], &CheckPorts<'_>) -> Result<Option<Refusal>, BrotError>;

/// The type check (live worktree or stale entry).
///
/// # Errors
/// As `ObjectType::check`.
pub fn check(obj: &ObjectView<'_>, ports: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
    check_with(obj, ports, super::completeness::check)
}

/// [`check`] with the completeness check given.
pub(crate) fn check_with(
    obj: &ObjectView<'_>,
    ports: &CheckPorts<'_>,
    completeness: Completeness,
) -> Result<TypeCheck, BrotError> {
    let target = Target::resolve(obj, ports)?;
    let git = ports.git;
    let mut refusals = Vec::new();

    let head = read_head(git, &target.git_cwd)?;
    let private = private_refs(git, &target.git_cwd)?;

    // 1. partial-clone: the history the backup refs will hold. With no
    //    commit at all there is nothing to walk; `unborn-head` refuses.
    let mut shas: Vec<&str> = private.iter().map(|(_, sha)| sha.as_str()).collect();
    if let Some(h) = &head {
        shas.insert(0, h.as_str());
    }
    if !shas.is_empty()
        && let Some(r) = completeness(&target.common, &shas, ports)?
    {
        refusals.push(r);
    }
    // 2. unborn-head.
    if head.is_none() {
        refusals.push(Refusal::new(
            RefusalKey::UnbornHead,
            format!(
                "the worktree {} has no commit on HEAD",
                target.path.display()
            ),
        ));
    }
    // 3. locked.
    if let Some(reason) = &target.listed.locked {
        let mut r = Refusal::new(
            RefusalKey::Locked,
            format!(
                "the worktree {} is locked; run `git worktree unlock` first",
                target.path.display()
            ),
        );
        if !reason.is_empty() {
            r.evidence.push(reason.clone());
        }
        refusals.push(r);
    }
    // 4. operation-in-progress, in the worktree's git directory.
    let ops = operations(ports, &target.entry)?;
    if !ops.is_empty() {
        refusals.push(Refusal {
            key: RefusalKey::OperationInProgress,
            message: format!(
                "an operation is in progress in {}; finish, abort or quit it first",
                target.path.display()
            ),
            evidence: ops,
        });
    }

    let mut notes = Vec::new();
    let mut proof = None;
    let mut forge_unknown = None;
    let mut rate_limited = false;
    if target.live {
        let outcome = live_checks(&target, head.as_deref(), ports, &mut refusals)?;
        if let Some(first) = outcome.unclearable {
            return Err(unclearable(first, &refusals));
        }
        notes = outcome.notes;
        proof = outcome.proof;
        forge_unknown = outcome.forge_unknown;
        rate_limited = outcome.rate_limited;
    } else {
        stale_entry::checks(&target, head.as_deref(), ports, &mut refusals)?;
    }
    Ok(TypeCheck {
        refusals,
        stale_entry: !target.live,
        notes,
        proof,
        forge_unknown,
        rate_limited,
    })
}

/// `BROT504` for a live worktree that `git worktree remove --force` would
/// strip of a submodule repository nothing lists: `first` says why. It is
/// an error, not a refusal, so no override can clear it: the frozen
/// `TypeCheck` cannot mark a live worktree's `submodules` as unclearable
/// the way stage 4 does for the stale-entry plan (lane C2 hand-back). The
/// message lists every other refusal found, as stage 4 does.
fn unclearable(first: String, refusals: &[Refusal]) -> BrotError {
    let mut found = vec![first];
    found.extend(refusals.iter().map(|r| format!("{}: {}", r.key, r.message)));
    BrotError::new(
        ErrorCode::TypeCheckRefused,
        format!("refused: {}", found.join("; ")),
    )
}

/// The first line of [`unclearable`] for an entry holding submodule
/// repositories that no checked-out submodule accounts for.
fn hidden_modules(target: &Target, what: &str) -> String {
    format!(
        "{}: the entry of the worktree {} holds submodule repositories that no checked-out \
         submodule accounts for ({what}); no override clears this. Look at what {} holds; \
         check the submodules out again (`git submodule update --init`), or remove the \
         worktree with git yourself",
        RefusalKey::Submodules,
        target.path.display(),
        target.entry.join("modules").display()
    )
}

/// The first line of [`unclearable`] for submodule repositories that have
/// linked worktrees of their own (P15 review M1): `--force` deletes the
/// repository, and those worktrees with whatever they hold, unlisted.
/// `None` when no submodule repository has one.
///
/// # Errors
/// `BROT101` or `BROT103` when a worktree's state cannot be read.
fn submodule_worktrees(
    ports: &CheckPorts<'_>,
    p: &Path,
    git_dirs: &[(String, PathBuf)],
) -> Result<Option<String>, BrotError> {
    let read = |e: io::Error| io_err("checking a submodule's worktree", &e);
    let mut found = Vec::new();
    for (name, git_dir) in git_dirs {
        let sub = p.join(name);
        for (entry, work_tree) in linked_worktrees(ports.at, git_dir)? {
            let shown = work_tree
                .as_ref()
                .map_or_else(|| entry.display().to_string(), |w| w.display().to_string());
            let mut line = format!("{shown}, a worktree of the submodule {name}");
            if stat_path(ports.at, &entry)
                .map_err(read)?
                .is_some_and(|s| s.kind == FileKind::Dir)
            {
                let ops = operations(ports, &entry)?;
                if !ops.is_empty() {
                    line = format!(
                        "{line}, paused in {}",
                        operation_names(ports.at, &entry, &ops)?
                    );
                }
            }
            // A stale entry (its directory gone, or no `gitdir` to name
            // one): `worktree remove` cannot drop it; `prune` can (P15
            // confirmation n2).
            let present = match &work_tree {
                Some(w) => stat_path(ports.at, w).map_err(read)?.is_some(),
                None => false,
            };
            if present {
                line = format!(
                    "{line}: remove it with `git -C {} worktree remove {shown}`",
                    sub.display()
                );
            } else {
                line = format!(
                    "{line}: its directory is gone; drop the entry with `git -C {} worktree \
                     prune`, which also discards any paused operation and autostash recorded in \
                     that entry",
                    sub.display()
                );
            }
            found.push(line);
        }
    }
    if found.is_empty() {
        return Ok(None);
    }
    Ok(Some(format!(
        "{}: a submodule repository of the worktree {} has linked worktrees, and `git worktree \
         remove --force` would delete the repository they depend on, so no override clears \
         this: {}. Do that first, or remove the worktree with git yourself",
        RefusalKey::Submodules,
        p.display(),
        found.join("; ")
    )))
}

/// The linked worktrees of the repository whose git directory is
/// `git_dir`: each entry of `<git_dir>/worktrees/` with the work tree its
/// `gitdir` file names (`None` when that cannot be read). Anything there
/// counts; an absent or empty `worktrees/` is none.
///
/// # Errors
/// `BROT101` when `worktrees/` exists and cannot be listed.
pub(crate) fn linked_worktrees(
    at: &dyn FsAtPort,
    git_dir: &Path,
) -> Result<Vec<(PathBuf, Option<PathBuf>)>, BrotError> {
    let path = git_dir.join("worktrees");
    let read = |e: io::Error| io_err("listing a submodule's worktrees", &e);
    match stat_path(at, &path).map_err(read)?.map(|s| s.kind) {
        None => return Ok(Vec::new()),
        Some(FileKind::Dir) => {}
        Some(_) => return Ok(vec![(path, None)]),
    }
    let dir = OpenDir::open(at, &path).map_err(read)?;
    let mut names = at.list(dir.id()).map_err(read)?;
    names.sort();
    let mut all = Vec::new();
    for name in names {
        let entry = path.join(&name);
        let named = dir
            .open_at(&name)
            .ok()
            .and_then(|d| {
                at.read_file_at(d.id(), OsStr::new("gitdir"), GIT_FILE_MAX)
                    .ok()
            })
            .map(|t| {
                String::from_utf8_lossy(&t)
                    .trim_end_matches(['\n', '\r'])
                    .to_owned()
            })
            .filter(|t| !t.is_empty())
            .map(|t| PathBuf::from(t.strip_suffix("/.git").unwrap_or(&t)));
        all.push((entry, named));
    }
    Ok(all)
}

#[derive(Default)]
struct LiveOutcome {
    unclearable: Option<String>,
    notes: Vec<String>,
    proof: Option<EndOfLifeProof>,
    forge_unknown: Option<String>,
    rate_limited: bool,
}

/// The checks of design §6.2 that read the worktree's directory, extended for
/// `P36` Q2 (Pushed != Done: end-of-life & open-PR checks on worktree HEAD).
fn live_checks(
    target: &Target,
    head: Option<&str>,
    ports: &CheckPorts<'_>,
    refusals: &mut Vec<Refusal>,
) -> Result<LiveOutcome, BrotError> {
    let git = ports.git;
    let p = &target.path;
    let mut outcome = LiveOutcome::default();
    // Where a submodule's `operation-in-progress` goes: at step 4, after
    // the worktree's own (every refusal so far is from steps 1 to 4).
    let step_4 = refusals.len();
    let st = status(git, p, false)?;
    if !st.dirty.is_empty() {
        refusals.push(Refusal {
            key: RefusalKey::DirtyTree,
            message: format!(
                "the worktree {} has modified or untracked files",
                p.display()
            ),
            evidence: st.dirty,
        });
    }
    let hidden = hidden_changes(ports, p)?;
    if !hidden.is_empty() {
        refusals.push(Refusal {
            key: RefusalKey::HiddenChanges,
            message: format!(
                "the worktree {} has index entries hidden from status (assume-unchanged, or \
                 skip-worktree on a path that exists); clear the bits first",
                p.display()
            ),
            evidence: hidden,
        });
    }
    let subs = submodules(ports, p)?;
    // Repositories under the entry's `modules/` that no checked-out
    // submodule accounts for are deleted by `git worktree remove --force`
    // with nothing listed: never cleanable here (review B1/M2, P12).
    if let Some(what) = stale_entry::unaccounted_modules(ports.at, &target.entry, &subs.accounted)?
    {
        outcome.unclearable = Some(hidden_modules(target, &what));
        return Ok(outcome);
    }
    // A submodule repository paused in an operation: `git worktree remove
    // --force` under a cleared `submodules` would delete that state and
    // its autostash, unlisted (P15).
    let mut paused = Vec::new();
    for (name, git_dir) in &subs.git_dirs {
        let ops = operations(ports, git_dir)?;
        if !ops.is_empty() {
            paused.push(Refusal {
                key: RefusalKey::OperationInProgress,
                message: format!(
                    "the submodule {name} of {} is paused in {}; finish, abort or quit it in {name} first",
                    p.display(),
                    operation_names(ports.at, git_dir, &ops)?
                ),
                evidence: ops,
            });
        }
    }
    refusals.splice(step_4..step_4, paused);
    if !subs.initialized.is_empty() {
        refusals.push(Refusal {
            key: RefusalKey::Submodules,
            message: format!("the worktree {} has initialized submodules", p.display()),
            evidence: subs.initialized,
        });
    }
    if !subs.unpushed.is_empty() {
        refusals.push(Refusal {
            key: RefusalKey::SubmoduleUnpushedCommits,
            message: format!(
                "a submodule of {} holds commits on no remote-tracking branch",
                p.display()
            ),
            evidence: subs.unpushed,
        });
    }
    if let Some(head_sha) = head {
        if let Some(full_ref) = target.listed.branch.as_deref() {
            match branch::check_branch_eol(&target.common, full_ref, head_sha, ports)? {
                branch::UnmergedResult::MergedLocally { base } => {
                    outcome.proof = Some(EndOfLifeProof::LocalAncestor {
                        base,
                        tip_sha: head_sha.to_owned(),
                    });
                }
                branch::UnmergedResult::MergedViaPr {
                    pr,
                    exact_sha_match,
                } => {
                    outcome
                        .notes
                        .push(format!("merged via PR #{} ({})", pr.number, pr.url));
                    outcome.proof = Some(EndOfLifeProof::MergedPr {
                        number: pr.number,
                        url: pr.url,
                        head_ref_oid: pr.head_ref_oid,
                        tip_sha: head_sha.to_owned(),
                        exact_sha_match,
                    });
                }
                branch::UnmergedResult::Refused {
                    refusal,
                    forge_unknown,
                    rate_limited,
                } => {
                    outcome.forge_unknown = forge_unknown;
                    outcome.rate_limited = rate_limited;
                    if refusal.key == RefusalKey::PrOpen {
                        refusals.push(refusal);
                    } else {
                        // Distinguish unpushed local commits from pushed-but-unmerged commits:
                        // keep `BROT504:unpushed-commits` when commits are not on any remote,
                        // and raise `BROT504:unmerged` when pushed commits are still unmerged.
                        let out =
                            run_ok(git, p, None, &["rev-list", "HEAD", "--not", "--remotes"])?;
                        let commits = lines(&out.stdout);
                        if !commits.is_empty() {
                            refusals.push(Refusal {
                                key: RefusalKey::UnpushedCommits,
                                message: format!(
                                    "HEAD of {} has commits on no local remote-tracking ref. {}",
                                    p.display(),
                                    refusal.message
                                ),
                                evidence: commits,
                            });
                        } else {
                            refusals.push(refusal);
                        }
                    }
                }
            }
        } else {
            // Detached HEAD: unpushed commits refuse with `UnpushedCommits`; pushed
            // commits not merged into primary HEAD refuse with `Unmerged` (Pushed != Done).
            let out = run_ok(git, p, None, &["rev-list", "HEAD", "--not", "--remotes"])?;
            let commits = lines(&out.stdout);
            if !commits.is_empty() {
                refusals.push(Refusal {
                    key: RefusalKey::UnpushedCommits,
                    message: format!(
                        "HEAD of {} has commits on no remote-tracking ref",
                        p.display()
                    ),
                    evidence: commits,
                });
            } else if let Some(base) = branch::is_symbolic(&target.common, "HEAD", git)? {
                let args = ["merge-base", "--is-ancestor", head_sha, &base];
                let c = call::plain(&target.common, GitClass::Read, &args);
                let anc = call::finished(git, &c)?;
                match anc.end {
                    GitEnd::Exit(0) => {}
                    GitEnd::Exit(1) => {
                        refusals.push(Refusal {
                            key: RefusalKey::Unmerged,
                            message: format!(
                                "detached HEAD of {} at {head_sha} is not merged into {base}",
                                p.display()
                            ),
                            evidence: vec![head_sha.to_owned()],
                        });
                    }
                    _ => return Err(call::failure(&c, &anc)),
                }
            } else {
                refusals.push(Refusal {
                    key: RefusalKey::Unmerged,
                    message: format!(
                        "detached HEAD of {} at {head_sha} cannot be verified merged (primary repository HEAD is also detached)",
                        p.display()
                    ),
                    evidence: vec![head_sha.to_owned()],
                });
            }
        }
    }
    // A submodule repository with linked worktrees of its own (P15 review
    // M1): stopped after every refusal is found, so the message lists them.
    outcome.unclearable = submodule_worktrees(ports, p, &subs.git_dirs)?;
    Ok(outcome)
}

/// Read-only listing of gitignored entries in `worktree` (`--ignored=matching`),
/// for `B1` (`crates/core/src/clean/ignored.rs`). Uses `GitClass::Read`
/// (`GIT_OPTIONAL_LOCKS=0`), never modifying the Git index.
///
/// # Errors
/// `BROT103` when git status fails.
pub(crate) fn list_ignored_entries(
    git: &dyn GitRunPort,
    worktree: &Path,
) -> Result<Vec<String>, BrotError> {
    let st = status(git, worktree, true)?;
    Ok(st.ignored)
}

// ---------------------------------------------------------------------------
// The target: which worktree, where its git directory is, how git lists it.
// ---------------------------------------------------------------------------

/// One block of `git worktree list --porcelain -z`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Listed {
    /// The `worktree` line, exactly as git printed it.
    pub path: String,
    /// `HEAD <sha>`.
    pub head: Option<String>,
    /// `branch <full ref>`.
    pub branch: Option<String>,
    /// `bare`.
    pub bare: bool,
    /// `locked [reason]`: the reason, possibly empty.
    pub locked: Option<String>,
    /// `prunable [reason]`.
    pub prunable: bool,
}

/// Parse `git worktree list --porcelain -z`: NUL-terminated lines, an
/// empty line after each worktree.
pub(crate) fn parse_worktree_list(out: &[u8]) -> Result<Vec<Listed>, BrotError> {
    let text = std::str::from_utf8(out).map_err(|_| {
        BrotError::new(
            ErrorCode::ExternalTool,
            "git worktree list printed a path that is not UTF-8",
        )
    })?;
    let mut all = Vec::new();
    let mut cur: Option<Listed> = None;
    for line in text.split('\0') {
        if line.is_empty() {
            all.extend(cur.take());
            continue;
        }
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        if word == "worktree" {
            all.extend(cur.take());
            cur = Some(Listed {
                path: rest.to_owned(),
                ..Listed::default()
            });
            continue;
        }
        let Some(l) = cur.as_mut() else {
            return Err(BrotError::new(
                ErrorCode::ExternalTool,
                format!("git worktree list printed '{line}' before any worktree"),
            ));
        };
        match word {
            "HEAD" => l.head = Some(rest.to_owned()),
            "branch" => l.branch = Some(rest.to_owned()),
            "bare" => l.bare = true,
            "locked" => l.locked = Some(rest.to_owned()),
            "prunable" => l.prunable = true,
            // `detached`, and any attribute a later git adds.
            _ => {}
        }
    }
    all.extend(cur);
    Ok(all)
}

/// `git worktree list --porcelain -z`, run in the common directory.
///
/// # Errors
/// `BROT103` when git fails or prints something unexpected.
pub(crate) fn list_worktrees(
    git: &dyn GitRunPort,
    common: &Path,
) -> Result<Vec<Listed>, BrotError> {
    let out = run_ok(
        git,
        common,
        None,
        &["worktree", "list", "--porcelain", "-z"],
    )?;
    let list = parse_worktree_list(&out.stdout)?;
    // git always lists the primary worktree first: an empty answer with
    // exit 0 is not "nothing is listed" (review N2).
    if list.is_empty() {
        return Err(BrotError::new(
            ErrorCode::ExternalTool,
            format!(
                "git worktree list printed no worktree for {}",
                common.display()
            ),
        ));
    }
    Ok(list)
}

/// `fstatat` of an absolute path without following its final component;
/// `None` when it, or its parent, is absent.
pub(crate) fn stat_path(at: &dyn FsAtPort, path: &Path) -> io::Result<Option<EntryStat>> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} has no parent", path.display()),
        ));
    };
    let dir = match OpenDir::open(at, parent) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    at.stat_at(dir.id(), name)
}

/// The identity of the directory `path` names; `None` when absent or not
/// a directory.
pub(crate) fn dir_identity(at: &dyn FsAtPort, path: &Path) -> io::Result<Option<FileId>> {
    match OpenDir::open(at, path) {
        Ok(d) => Ok(Some(at.stat_dir(d.id())?.id)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// The deepest existing directory on `path` (itself included) and the
/// components below it that do not exist.
fn anchor(at: &dyn FsAtPort, path: &Path) -> io::Result<(Option<FileId>, Vec<std::ffi::OsString>)> {
    let mut rest = Vec::new();
    let mut cur = path;
    loop {
        if let Some(id) = dir_identity(at, cur)? {
            rest.reverse();
            return Ok((Some(id), rest));
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                cur = parent;
            }
            _ => return Ok((None, rest)),
        }
    }
}

/// What the matcher concluded for one listed entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Match {
    /// The entry names the object's worktree.
    Yes,
    /// It does not.
    No,
    /// The spellings differ only in letter case below an existing
    /// directory: whether they name one path depends on the volume.
    Unsure,
}

/// The one matcher of a `git worktree list` entry to a path `p` (brot
/// stores the `realpath`; git keeps the spelling it was given). Every
/// caller uses it: the check, the plan, the effect and recovery.
///
/// Each spelling is reduced to its deepest existing directory and the
/// components below it that do not exist. The entry matches when the text
/// is `p`, or when both reduce to the same directory (`(st_dev, st_ino)`)
/// with equal remaining components. Remaining components that differ only
/// in letter case are [`Match::Unsure`]. Any I/O error other than
/// not-found is an error: no answer is a stop.
///
/// # Errors
/// An I/O error other than not-found.
pub(crate) fn same_worktree(at: &dyn FsAtPort, listed: &str, p: &Path) -> io::Result<Match> {
    let l = Path::new(listed);
    if l == p {
        return Ok(Match::Yes);
    }
    if !l.is_absolute() {
        return Ok(Match::No);
    }
    let (la, lrest) = anchor(at, l)?;
    let (pa, prest) = anchor(at, p)?;
    if la.is_none() || la != pa {
        return Ok(Match::No);
    }
    if lrest == prest {
        return Ok(Match::Yes);
    }
    let folded = |v: &[std::ffi::OsString]| -> Vec<String> {
        v.iter()
            .map(|c| c.to_string_lossy().to_lowercase())
            .collect()
    };
    Ok(if folded(&lrest) == folded(&prest) {
        Match::Unsure
    } else {
        Match::No
    })
}

/// The index of the entry of `list` that names `p`. The primary worktree
/// (the first entry) and a bare entry are an error, never a match; so is
/// an entry the matcher cannot decide.
///
/// # Errors
/// `BROT101` when the matcher cannot read; `BROT103` for the primary or
/// an undecided entry.
pub(crate) fn find_listed(
    at: &dyn FsAtPort,
    list: &[Listed],
    p: &Path,
) -> Result<Option<usize>, BrotError> {
    for (i, l) in list.iter().enumerate() {
        match same_worktree(at, &l.path, p).map_err(|e| io_err("matching the worktree list", &e))? {
            Match::No => {}
            Match::Unsure => {
                return Err(BrotError::new(
                    ErrorCode::ExternalTool,
                    format!(
                        "git lists {}, which may or may not be {} (they differ only in letter \
                         case); brot cannot tell",
                        l.path,
                        p.display()
                    ),
                ));
            }
            Match::Yes if i == 0 || l.bare => {
                return Err(BrotError::new(
                    ErrorCode::ExternalTool,
                    format!(
                        "{} is the primary worktree of its repository; brot cleans only \
                         linked worktrees",
                        p.display()
                    ),
                ));
            }
            Match::Yes => return Ok(Some(i)),
        }
    }
    Ok(None)
}

/// Whether the first entry of `list` is the primary worktree of `common`,
/// proven by identity, never by a directory's name: the entry's path is
/// `common` itself (a bare repository, and a repository made with
/// `--separate-git-dir`, which git lists by its git directory; observed on
/// Apple git 2.54.0), or the entry's `.git` is `common` (a directory) or
/// names it (a `gitdir:` file). A foreign directory cannot pass: its path,
/// or what its `.git` names, would have to be the same inode as `common`.
/// Removing a linked worktree changes none of these inputs, so the proof
/// after a removal is never stricter than the one at check time.
///
/// # Errors
/// An I/O error other than not-found.
pub(crate) fn primary_first(at: &dyn FsAtPort, list: &[Listed], common: &Path) -> io::Result<bool> {
    let Some(first) = list.first() else {
        return Ok(false);
    };
    let path = Path::new(&first.path);
    if !path.is_absolute() {
        return Ok(false);
    }
    let Some(want) = dir_identity(at, common)? else {
        return Ok(false);
    };
    if dir_identity(at, path)? == Some(want) {
        return Ok(true);
    }
    Ok(git_dir_of(at, path)? == Some(want))
}

/// The identity of the git directory that `dir/.git` is (a directory) or
/// names (a `gitdir: <path>` file, relative to `dir`); `None` when there is
/// no `.git` or it names nothing that exists.
///
/// # Errors
/// An I/O error other than not-found.
fn git_dir_of(at: &dyn FsAtPort, dir: &Path) -> io::Result<Option<FileId>> {
    let open = match OpenDir::open(at, dir) {
        Ok(d) => d,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    let dotgit = OsStr::new(".git");
    match at.stat_at(open.id(), dotgit)?.map(|s| (s.kind, s.id)) {
        None => Ok(None),
        Some((FileKind::Dir, id)) => Ok(Some(id)),
        Some((FileKind::File, _)) => match gitdir_named(at, &open, dir)? {
            Some(named) => dir_identity(at, &named),
            None => Ok(None),
        },
        Some(_) => Ok(None),
    }
}

/// The path a `gitdir: <path>` file `dir/.git` names (relative to `dir`,
/// resolved by text); `None` when the file says anything else.
fn gitdir_named(at: &dyn FsAtPort, open: &OpenDir<'_>, dir: &Path) -> io::Result<Option<PathBuf>> {
    let text = at.read_file_at(open.id(), OsStr::new(".git"), GIT_FILE_MAX)?;
    let text = String::from_utf8_lossy(&text);
    Ok(text
        .trim_end_matches(['\n', '\r'])
        .strip_prefix("gitdir: ")
        .map(|named| lexical(&dir.join(named))))
}

/// `path` with `.` and `..` resolved by text.
fn lexical(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            std::path::Component::CurDir => {}
            other => resolved.push(other),
        }
    }
    resolved
}

/// What the check, the plan and the effect need to know about one
/// worktree object.
#[derive(Debug, Clone)]
pub(crate) struct Target {
    /// The worktree path (the locator's `path`).
    pub path: PathBuf,
    /// The common git directory (the locator's `repo`).
    pub common: PathBuf,
    /// Its entry in `git worktree list`.
    pub listed: Listed,
    /// The directory is there (`false`: the stale-entry plan).
    pub live: bool,
    /// `<common-dir>/worktrees/<entry>`, the administrative entry.
    pub entry: PathBuf,
    /// Where the worktree's own git calls run: the worktree (live) or the
    /// entry (stale), so that `HEAD` and the private refs are its own.
    pub git_cwd: PathBuf,
}

impl Target {
    /// Resolve the object: its presence, its list entry and its entry.
    pub(crate) fn resolve(obj: &ObjectView<'_>, ports: &CheckPorts<'_>) -> Result<Self, BrotError> {
        let field = |k: &str| {
            obj.locator.fields.get(k).map(PathBuf::from).ok_or_else(|| {
                BrotError::new(
                    ErrorCode::Unexpected,
                    format!("the worktree locator has no '{k}' field"),
                )
            })
        };
        let path = field("path")?;
        let common = field("repo")?;
        let live =
            match stat_path(ports.at, &path).map_err(|e| io_err("checking the worktree", &e))? {
                None => false,
                Some(s) if s.kind == FileKind::Dir => true,
                Some(_) => {
                    return Err(BrotError::new(
                        ErrorCode::TargetChanged,
                        format!("{} is no longer a directory", path.display()),
                    ));
                }
            };
        let list = list_worktrees(ports.git, &common)?;
        // The proof the effect makes after the removal, made here first, so
        // a layout brot cannot prove refuses before anything is written.
        if !primary_first(ports.at, &list, &common)
            .map_err(|e| io_err("finding the primary worktree", &e))?
        {
            return Err(BrotError::new(
                ErrorCode::ExternalTool,
                format!(
                    "unsupported repository layout: brot cannot prove that {} is the primary \
                     worktree of {} (neither it nor its .git is that git directory), so it \
                     could not read the outcome of a removal",
                    list[0].path,
                    common.display()
                ),
            ));
        }
        let Some(i) = find_listed(ports.at, &list, &path)? else {
            return Err(BrotError::new(
                ErrorCode::ExternalTool,
                format!(
                    "git does not list {} as a worktree of {}",
                    path.display(),
                    common.display()
                ),
            ));
        };
        let listed = list[i].clone();
        let entry = if live {
            live_entry(ports.git, &path)?
        } else {
            stale_entry::find_entry(ports.at, &common, &listed.path)?
        };
        let git_cwd = if live { path.clone() } else { entry.clone() };
        Ok(Self {
            path,
            common,
            listed,
            live,
            entry,
            git_cwd,
        })
    }
}

/// `git rev-parse --git-dir` in the worktree: its administrative entry.
fn live_entry(git: &dyn GitRunPort, p: &Path) -> Result<PathBuf, BrotError> {
    let out = run_ok(git, p, None, &["rev-parse", "--git-dir"])?;
    let text = String::from_utf8_lossy(&out.stdout);
    let dir = text.trim_end_matches(['\n', '\r']);
    if dir.is_empty() {
        return Err(BrotError::new(
            ErrorCode::ExternalTool,
            "git rev-parse --git-dir printed nothing",
        ));
    }
    let dir = Path::new(dir);
    Ok(if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        p.join(dir)
    })
}

// ---------------------------------------------------------------------------
// The reads.
// ---------------------------------------------------------------------------

/// The names in a git directory that mean an operation is in progress
/// (design §6.2).
pub(crate) const OPERATION_FILES: &[&str] = &[
    "rebase-merge",
    "rebase-apply",
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "BISECT_LOG",
    "sequencer",
    "MERGE_AUTOSTASH",
];

/// What the operation files `found` (paths in `git_dir`, from
/// [`operations_in_progress`]) say is in progress, for a person: "a
/// rebase with an autostash", "a merge", …
///
/// # Errors
/// `BROT101` when an autostash cannot be checked.
pub(crate) fn operation_names(
    at: &dyn FsAtPort,
    git_dir: &Path,
    found: &[String],
) -> Result<String, BrotError> {
    let mut names: Vec<&str> = Vec::new();
    for name in OPERATION_FILES {
        if !found.contains(&git_dir.join(name).display().to_string()) {
            continue;
        }
        let what = match *name {
            "rebase-merge" | "rebase-apply" => {
                if stat_path(at, &git_dir.join(name).join("autostash"))
                    .map_err(|e| io_err("checking for an autostash", &e))?
                    .is_some()
                {
                    "a rebase with an autostash"
                } else {
                    "a rebase"
                }
            }
            "MERGE_HEAD" => "a merge",
            "CHERRY_PICK_HEAD" => "a cherry-pick",
            "REVERT_HEAD" => "a revert",
            "BISECT_LOG" => "a bisect",
            "sequencer" => "a sequencer operation",
            "MERGE_AUTOSTASH" => "a merge with an autostash",
            _ => "an operation",
        };
        if !names.contains(&what) {
            names.push(what);
        }
    }
    Ok(names.join(" and "))
}

/// The pseudo-refs of [`OPERATION_FILES`] that the reftable backend keeps
/// in its ref store instead of as files (P15 review m1).
pub(crate) const OPERATION_REFS: &[&str] = &["CHERRY_PICK_HEAD", "REVERT_HEAD", "MERGE_AUTOSTASH"];

/// [`operations_in_progress`], and in a git directory that has a
/// `reftable/` (the reftable backend; a linked worktree's entry has its
/// own), each of [`OPERATION_REFS`] that `git --git-dir=<git_dir> show-ref
/// --exists` finds, shown as `<git_dir>/<name>`. That command matches the
/// name exactly (exit 0 present, 2 absent); `rev-parse` would expand it to
/// a branch of that name (P15 confirmation n1). A directory whose
/// `reftable` cannot be checked is asked too.
///
/// # Errors
/// `BROT101` when the directory cannot be read; `BROT103` when git gives
/// any answer other than "present" or "absent" (cannot tell).
pub(crate) fn operations(ports: &CheckPorts<'_>, git_dir: &Path) -> Result<Vec<String>, BrotError> {
    let mut found = operations_in_progress(ports.at, git_dir)?;
    let reftable = !matches!(stat_path(ports.at, &git_dir.join("reftable")), Ok(None));
    if !reftable {
        return Ok(found);
    }
    for name in OPERATION_REFS {
        let shown = git_dir.join(name).display().to_string();
        if found.contains(&shown) {
            continue;
        }
        let args = ["show-ref", "--exists", name];
        let out = run(ports.git, git_dir, Some(git_dir), &args, GitClass::Read)?;
        match out.end {
            GitEnd::Exit(0) => found.push(shown),
            GitEnd::Exit(2) => {}
            _ => return Err(failed(&format!("git {}", args.join(" ")), &out)),
        }
    }
    found.sort_by_key(|f| {
        OPERATION_FILES
            .iter()
            .position(|n| git_dir.join(n).display().to_string() == *f)
    });
    Ok(found)
}

/// The paths of [`OPERATION_FILES`] present in `git_dir`, any file type.
///
/// # Errors
/// `BROT101` when the directory cannot be read.
pub(crate) fn operations_in_progress(
    at: &dyn FsAtPort,
    git_dir: &Path,
) -> Result<Vec<String>, BrotError> {
    let dir = OpenDir::open(at, git_dir)
        .map_err(|e| io_err("opening the worktree's git directory", &e))?;
    let mut found = Vec::new();
    for name in OPERATION_FILES {
        if at
            .stat_at(dir.id(), OsStr::new(name))
            .map_err(|e| io_err("checking for an operation in progress", &e))?
            .is_some()
        {
            found.push(git_dir.join(name).display().to_string());
        }
    }
    Ok(found)
}

/// `git rev-parse --verify --quiet HEAD`: `None` for an unborn HEAD (exit
/// 1, nothing printed). Any other answer that is not one object name is an
/// error, never a pass.
///
/// # Errors
/// `BROT103`.
pub(crate) fn read_head(git: &dyn GitRunPort, cwd: &Path) -> Result<Option<String>, BrotError> {
    let out = run(
        git,
        cwd,
        None,
        &["rev-parse", "--verify", "--quiet", "HEAD"],
        GitClass::Read,
    )?;
    match out.end {
        GitEnd::Exit(0) => {
            let sha = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if is_object_name(&sha) {
                Ok(Some(sha))
            } else {
                Err(BrotError::new(
                    ErrorCode::ExternalTool,
                    format!("git rev-parse HEAD printed '{sha}'"),
                ))
            }
        }
        GitEnd::Exit(1) if out.stdout.is_empty() => Ok(None),
        _ => Err(failed("git rev-parse --verify HEAD", &out)),
    }
}

/// The private refs (`refs/worktree`, `refs/bisect`, `refs/rewritten`) as
/// `(full ref, object name)`, sorted by ref.
///
/// # Errors
/// `BROT103`.
pub(crate) fn private_refs(
    git: &dyn GitRunPort,
    cwd: &Path,
) -> Result<Vec<(String, String)>, BrotError> {
    let out = run_ok(
        git,
        cwd,
        None,
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/worktree",
            "refs/bisect",
            "refs/rewritten",
        ],
    )?;
    let mut refs = Vec::new();
    for line in lines(&out.stdout) {
        match line.split_once(' ') {
            Some((sha, name)) if is_object_name(sha) && name.starts_with("refs/") => {
                refs.push((name.to_owned(), sha.to_owned()));
            }
            _ => {
                return Err(BrotError::new(
                    ErrorCode::ExternalTool,
                    format!("git for-each-ref printed '{line}'"),
                ));
            }
        }
    }
    refs.sort();
    Ok(refs)
}

/// What `git status --porcelain=v2` lists.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Status {
    /// Modified, staged, unmerged and untracked paths.
    pub dirty: Vec<String>,
    /// Ignored paths (`--ignored=matching`; a directory ends in `/`), for display.
    pub ignored: Vec<String>,
    /// Exact lossless raw bytes of valid UTF-8 ignored paths (excluding any
    /// non-UTF-8 bytes or literal U+FFFD so ignore matching fails closed, P25).
    pub ignored_exact: Vec<Vec<u8>>,
}

/// `git status --porcelain=v2 -z --untracked-files=all
/// --ignore-submodules=none`, plus `--ignored=matching` when `ignored`.
pub(crate) fn status_args(ignored: bool) -> Vec<&'static str> {
    let mut args = vec![
        "status",
        "--porcelain=v2",
        "-z",
        "--untracked-files=all",
        "--ignore-submodules=none",
    ];
    if ignored {
        args.push("--ignored=matching");
    }
    args
}

/// What `git status` with [`status_args`] lists.
///
/// # Errors
/// `BROT103`.
pub(crate) fn status(git: &dyn GitRunPort, p: &Path, ignored: bool) -> Result<Status, BrotError> {
    let args = status_args(ignored);
    let out = run_ok(git, p, None, &args)?;
    parse_status(&out.stdout)
}

/// Parse `git status --porcelain=v2 -z` directly on raw NUL-delimited bytes
/// so non-UTF-8 bytes are never conflated via lossy decoding (P25).
pub(crate) fn parse_status(out: &[u8]) -> Result<Status, BrotError> {
    let mut st = Status::default();
    let mut fields = out.split(|&b| b == 0);
    while let Some(rec) = fields.next() {
        let path: Option<&[u8]> = match rec.first() {
            None | Some(b'#') => continue,
            Some(b'1') => rec.splitn(9, |&b| b == b' ').nth(8),
            Some(b'2') => {
                // A rename or copy: its original path is the next field.
                let _ = fields.next();
                rec.splitn(10, |&b| b == b' ').nth(9)
            }
            Some(b'u') => rec.splitn(11, |&b| b == b' ').nth(10),
            Some(b'?' | b'!') => (rec.get(1) == Some(&b' ')).then(|| &rec[2..]),
            Some(_) => None,
        };
        let Some(path) = path.filter(|p| !p.is_empty()) else {
            return Err(BrotError::new(
                ErrorCode::ExternalTool,
                format!("git status printed '{}'", String::from_utf8_lossy(rec)),
            ));
        };
        if rec.first() == Some(&b'!') {
            st.ignored.push(String::from_utf8_lossy(path).into_owned());
            if let Ok(s) = std::str::from_utf8(path)
                && !s.contains('\u{FFFD}')
            {
                st.ignored_exact.push(path.to_vec());
            }
        } else {
            st.dirty.push(String::from_utf8_lossy(path).into_owned());
        }
    }
    Ok(st)
}

/// `assume-unchanged` entries (a lowercase tag), and `skip-worktree`
/// entries (tag `S`) whose path exists on disk (`git ls-files -v -z`).
fn hidden_changes(ports: &CheckPorts<'_>, p: &Path) -> Result<Vec<String>, BrotError> {
    let out = run_ok(ports.git, p, None, &["ls-files", "-v", "-z"])?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut hidden = Vec::new();
    for rec in text.split('\0').filter(|r| !r.is_empty()) {
        let Some((tag, path)) = rec.split_once(' ') else {
            return Err(BrotError::new(
                ErrorCode::ExternalTool,
                format!("git ls-files -v printed '{rec}'"),
            ));
        };
        let assume_unchanged = tag.chars().any(|c| c.is_ascii_lowercase());
        let present_skip = tag == "S"
            && ports
                .local
                .fs
                .lstat(&p.join(path))
                .map_err(|e| io_err("checking a skip-worktree path", &e))?
                .is_some();
        if assume_unchanged || present_skip {
            hidden.push(format!("{tag} {path}"));
        }
    }
    Ok(hidden)
}

/// The initialized submodules of a worktree, nested ones included, and
/// the commits each holds on no remote-tracking branch.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Submodules {
    /// Paths relative to the worktree.
    pub initialized: Vec<String>,
    /// `<path>: <commit>` lines.
    pub unpushed: Vec<String>,
    /// The identities of the git directories their `.git` files name.
    pub accounted: Vec<FileId>,
    /// Each one's name and its git directory: the `.git` directory inside
    /// it, or the existing directory its `.git` file names.
    pub git_dirs: Vec<(String, PathBuf)>,
}

/// Every initialized submodule (a mode-`160000` entry of `git ls-files
/// --stage` whose path holds a `.git`), recursively, and the commits of
/// each that `rev-list --all --not --remotes` prints.
///
/// # Errors
/// `BROT103` when a call fails; `BROT101` when a path cannot be checked.
pub(crate) fn submodules(ports: &CheckPorts<'_>, p: &Path) -> Result<Submodules, BrotError> {
    let git = ports.git;
    let mut found = Submodules::default();
    let mut todo: Vec<PathBuf> = vec![PathBuf::new()];
    while let Some(rel) = todo.pop() {
        let out = run_ok(git, &p.join(&rel), None, &["ls-files", "--stage", "-z"])?;
        let text = String::from_utf8_lossy(&out.stdout);
        for rec in text.split('\0').filter(|r| !r.is_empty()) {
            let Some((meta, path)) = rec.split_once('\t') else {
                return Err(BrotError::new(
                    ErrorCode::ExternalTool,
                    format!("git ls-files --stage printed '{rec}'"),
                ));
            };
            if !meta.starts_with("160000 ") {
                continue;
            }
            let sub_rel = rel.join(path);
            let sub = p.join(&sub_rel);
            if ports
                .local
                .fs
                .lstat(&sub.join(".git"))
                .map_err(|e| io_err("checking a submodule", &e))?
                .is_none()
            {
                continue;
            }
            let name = sub_rel.display().to_string();
            if let Some(id) = named_git_dir(ports.at, &sub)? {
                found.accounted.push(id);
            }
            if let Some(dir) = submodule_git_dir(ports.at, &sub)? {
                found.git_dirs.push((name.clone(), dir));
            }
            let out = run_ok(
                git,
                &sub,
                None,
                &["rev-list", "--all", "--not", "--remotes"],
            )?;
            for c in lines(&out.stdout) {
                found.unpushed.push(format!("{name}: {c}"));
            }
            found.initialized.push(name);
            todo.push(sub_rel);
        }
    }
    found.initialized.sort();
    found.unpushed.sort();
    found.git_dirs.sort();
    Ok(found)
}

/// The largest `.git` file brot reads.
const GIT_FILE_MAX: usize = 64 * 1024;

/// The identity of the git directory a submodule's `.git` file names
/// (`gitdir: <path>`, relative to the submodule); `None` when `.git` is a
/// directory or names nothing that exists.
///
/// # Errors
/// `BROT101` when the file cannot be read.
fn named_git_dir(at: &dyn FsAtPort, sub: &Path) -> Result<Option<FileId>, BrotError> {
    let dir = OpenDir::open(at, sub).map_err(|e| io_err("opening a submodule", &e))?;
    // A `.git` directory: the repository is inside the work tree, not
    // under the entry's `modules/`.
    let kind = at
        .stat_at(dir.id(), OsStr::new(".git"))
        .map_err(|e| io_err("reading a submodule's .git", &e))?
        .map(|s| s.kind);
    if kind != Some(FileKind::File) {
        return Ok(None);
    }
    git_dir_of(at, sub).map_err(|e| io_err("finding a submodule's git directory", &e))
}

/// The git directory of the submodule checked out at `sub`: its `.git`
/// when that is a directory, or the existing directory its `.git` file
/// names; `None` otherwise (git's own calls in `sub` then fail).
///
/// # Errors
/// `BROT101` when `sub` or its `.git` cannot be read.
fn submodule_git_dir(at: &dyn FsAtPort, sub: &Path) -> Result<Option<PathBuf>, BrotError> {
    let read = |e: io::Error| io_err("finding a submodule's git directory", &e);
    let dir = OpenDir::open(at, sub).map_err(read)?;
    match at
        .stat_at(dir.id(), OsStr::new(".git"))
        .map_err(read)?
        .map(|s| s.kind)
    {
        Some(FileKind::Dir) => Ok(Some(sub.join(".git"))),
        Some(FileKind::File) => match gitdir_named(at, &dir, sub).map_err(read)? {
            Some(named) if dir_identity(at, &named).map_err(read)?.is_some() => Ok(Some(named)),
            _ => Ok(None),
        },
        _ => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// Running git.
// ---------------------------------------------------------------------------

/// Run one git child; one that cannot start is `BROT103`.
///
/// # Errors
/// `BROT103`.
pub(crate) fn run(
    git: &dyn GitRunPort,
    cwd: &Path,
    git_dir: Option<&Path>,
    args: &[&str],
    class: GitClass,
) -> Result<GitOutput, BrotError> {
    git.run(&GitCall {
        cwd,
        git_dir,
        config: &[],
        args,
        stdin: None,
        class,
    })
    .map_err(|e| {
        BrotError::new(
            ErrorCode::ExternalTool,
            format!("git {}: {e}", args.join(" ")),
        )
    })
}

/// A read-only call that must exit 0.
///
/// # Errors
/// `BROT103`.
pub(crate) fn run_ok(
    git: &dyn GitRunPort,
    cwd: &Path,
    git_dir: Option<&Path>,
    args: &[&str],
) -> Result<GitOutput, BrotError> {
    let out = run(git, cwd, git_dir, args, GitClass::Read)?;
    if out.success() {
        Ok(out)
    } else {
        Err(failed(&format!("git {}", args.join(" ")), &out))
    }
}

/// `BROT103` for a call that did not exit 0, quoting git's first line.
pub(crate) fn failed(what: &str, out: &GitOutput) -> BrotError {
    let msg = match out.end {
        GitEnd::TimedOut => format!("{what} did not finish within its time limit"),
        GitEnd::Exit(code) => format!("{what} exited {code}: {}", first_line(&out.stderr)),
    };
    BrotError::new(ErrorCode::ExternalTool, msg)
}

/// The first non-empty line of `bytes`.
pub(crate) fn first_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_owned()
}

/// The non-empty lines of `bytes`.
pub(crate) fn lines(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A full SHA-1 or SHA-256 object name.
pub(crate) fn is_object_name(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `BROT101` for an I/O failure.
pub(crate) fn io_err(what: &str, e: &io::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("{what}: {e}"))
}

#[cfg(test)]
mod tests;
