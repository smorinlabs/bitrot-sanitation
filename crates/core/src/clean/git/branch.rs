//! `check` and `plan_clean` of a local `branch` (design §6.2). Lane C1.
//!
//! The check, each a refusal key: the repository holds its own complete
//! history (`partial-clone`); `refs/heads/<name>` is not symbolic
//! (`symbolic-ref`); no worktree has it checked out and no worktree's
//! `rebase-merge/head-name`, `rebase-apply/head-name` or `BISECT_START`
//! names it (`checked-out`); its tip is merged into the base or on a remote
//! (`unmerged`). The plan is one `GitBranchDeleteLocal`.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use super::{call, completeness, refs, worktree_checks};
use crate::clean::model::{
    BackupRef, CleanPlan, Effect, EndOfLifeProof, GitFootprint, PlanLists, Refusal, RefusalKey,
    TypeCheck,
};
use crate::config::CheckPrMerge;
use crate::error::{BrotError, ErrorCode};
use crate::ports::{BranchPrInfo, ForgeFailure, FsAtPort, GitClass, GitEnd, GitRunPort, PrState};
use crate::types::{CheckPorts, ObjectView, PlanPorts};

/// The local branch an object names.
#[derive(Debug, Clone)]
pub(crate) struct LocalBranch {
    /// The common git directory.
    pub common_dir: PathBuf,
    /// `refs/heads/<name>`.
    pub full_ref: String,
    /// `<name>`.
    pub name: String,
}

impl LocalBranch {
    pub(crate) fn of(obj: &ObjectView<'_>) -> Result<Self, BrotError> {
        let field = |k: &str| obj.locator.fields.get(k).cloned();
        let bad = || {
            BrotError::new(
                ErrorCode::Unexpected,
                format!("{} is not a local branch locator", obj.locator.display()),
            )
        };
        let repo = field("repo").ok_or_else(bad)?;
        let full_ref = field("ref").ok_or_else(bad)?;
        let name = full_ref
            .strip_prefix("refs/heads/")
            .filter(|n| !n.is_empty())
            .ok_or_else(bad)?
            .to_owned();
        Ok(Self {
            common_dir: PathBuf::from(repo),
            full_ref,
            name,
        })
    }
}

/// The target of the symbolic ref `full_ref` (`git symbolic-ref -q`: exit
/// 0 is symbolic, exit 1 is not, anything else is `BROT103`).
pub(crate) fn is_symbolic(
    dir: &Path,
    full_ref: &str,
    git: &dyn GitRunPort,
) -> Result<Option<String>, BrotError> {
    let args = ["symbolic-ref", "-q", full_ref];
    let c = call::plain(dir, GitClass::Read, &args);
    let out = call::finished(git, &c)?;
    match out.end {
        GitEnd::Exit(0) => Ok(Some(String::from_utf8_lossy(&out.stdout).trim().to_owned())),
        GitEnd::Exit(1) => Ok(None),
        _ => Err(call::failure(&c, &out)),
    }
}

/// The commit `full_ref` points at; `None` when the ref is absent.
pub(crate) fn tip(
    dir: &Path,
    full_ref: &str,
    git: &dyn GitRunPort,
) -> Result<Option<String>, BrotError> {
    let spec = format!("{full_ref}^{{commit}}");
    let args = ["rev-parse", "--verify", "--quiet", &spec];
    let c = call::plain(dir, GitClass::Read, &args);
    let out = call::finished(git, &c)?;
    match out.end {
        GitEnd::Exit(0) => {
            let sha = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            if call::is_object_name(&sha) {
                Ok(Some(sha))
            } else {
                Err(BrotError::new(
                    ErrorCode::ExternalTool,
                    format!("git rev-parse {spec} printed {sha:?}, not an object name"),
                ))
            }
        }
        GitEnd::Exit(1) => Ok(None),
        _ => Err(call::failure(&c, &out)),
    }
}

fn gone(b: &LocalBranch) -> BrotError {
    BrotError::new(
        ErrorCode::TargetChanged,
        format!(
            "{} no longer exists in {}",
            b.full_ref,
            b.common_dir.display()
        ),
    )
}

/// The type check.
///
/// # Errors
/// `BROT103` when git fails; `BROT101` when the repository cannot be read;
/// `BROT509` when the branch no longer exists.
pub fn check(obj: &ObjectView<'_>, ports: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
    let b = LocalBranch::of(obj)?;
    let git = ports.git;
    if let Some(target) = is_symbolic(&b.common_dir, &b.full_ref, git)? {
        return Ok(TypeCheck {
            refusals: vec![Refusal {
                key: RefusalKey::SymbolicRef,
                message: format!(
                    "{} is a symbolic ref to {target}; brot deletes only a branch itself",
                    b.full_ref
                ),
                evidence: vec![target],
            }],
            ..TypeCheck::default()
        });
    }
    let sha = tip(&b.common_dir, &b.full_ref, git)?.ok_or_else(|| gone(&b))?;
    let mut refusals = Vec::new();
    let mut notes = Vec::new();
    let mut proof = None;
    let mut forge_unknown = None;
    let mut rate_limited = false;
    if let Some(message) = is_default_branch(&b.common_dir, &b.full_ref, git)? {
        refusals.push(Refusal {
            key: RefusalKey::DefaultBranch,
            message,
            evidence: vec![b.full_ref.clone()],
        });
    }
    if let Some(r) = completeness::check(&b.common_dir, &[&sha], ports)? {
        refusals.push(r);
    }
    if let Some(r) = checked_out(&b, ports)? {
        refusals.push(r);
    }
    match unmerged(&b, &sha, ports)? {
        UnmergedResult::MergedLocally { base } => {
            proof = Some(EndOfLifeProof::LocalAncestor {
                base,
                tip_sha: sha.clone(),
            });
        }
        UnmergedResult::MergedViaPr {
            pr,
            exact_sha_match,
        } => {
            notes.push(format!("merged via PR #{} ({})", pr.number, pr.url));
            proof = Some(EndOfLifeProof::MergedPr {
                number: pr.number,
                url: pr.url,
                head_ref_oid: pr.head_ref_oid,
                tip_sha: sha.clone(),
                exact_sha_match,
            });
        }
        UnmergedResult::Refused {
            refusal,
            forge_unknown: fu,
            rate_limited: rl,
        } => {
            refusals.push(refusal);
            forge_unknown = fu;
            rate_limited = rl;
        }
    }
    Ok(TypeCheck {
        refusals,
        stale_entry: false,
        notes,
        proof,
        forge_unknown,
        rate_limited,
    })
}

fn in_use(message: String, evidence: String) -> Option<Refusal> {
    Some(Refusal {
        key: RefusalKey::CheckedOut,
        message,
        evidence: vec![evidence],
    })
}

/// `checked-out`: a worktree has the branch out, or a paused rebase or a
/// bisect in any worktree's git directory names it.
fn checked_out(b: &LocalBranch, ports: &CheckPorts<'_>) -> Result<Option<Refusal>, BrotError> {
    // Lane C2's listing (an empty answer is `BROT103`) and its identity
    // proof: only a listing that starts with this repository's primary
    // worktree can show that the branch is checked out nowhere.
    let list = worktree_checks::list_worktrees(ports.git, &b.common_dir)?;
    let primary = worktree_checks::primary_first(ports.at, &list, &b.common_dir).map_err(|e| {
        BrotError::new(
            ErrorCode::Io,
            format!("reading the worktrees of {}: {e}", b.common_dir.display()),
        )
    })?;
    if !primary {
        return Err(BrotError::new(
            ErrorCode::ExternalTool,
            format!(
                "git worktree list for {} does not start with this repository's primary \
                 worktree, so brot cannot tell where {} is checked out",
                b.common_dir.display(),
                b.full_ref
            ),
        ));
    }
    for r in &list {
        if r.branch.as_deref() == Some(b.full_ref.as_str()) {
            return Ok(in_use(
                format!("{} is checked out in {}", b.full_ref, r.path),
                r.path.clone(),
            ));
        }
    }
    let mut git_dirs = vec![b.common_dir.clone()];
    git_dirs.extend(linked_git_dirs(ports.at, &b.common_dir)?);
    for dir in git_dirs {
        for (sub, file) in [
            (Some("rebase-merge"), "head-name"),
            (Some("rebase-apply"), "head-name"),
            (None, "BISECT_START"),
        ] {
            let path = sub.map_or_else(|| dir.join(file), |s| dir.join(s).join(file));
            let shown = path.display().to_string();
            match read_small(ports.at, &dir, sub, file) {
                Ok(None) => {}
                Ok(Some(text)) => {
                    let named = text.trim();
                    if named == b.full_ref || named == b.name {
                        return Ok(in_use(
                            format!(
                                "{} is in use: {shown} names it (a paused rebase or a bisect)",
                                b.full_ref
                            ),
                            shown,
                        ));
                    }
                }
                Err(e) => {
                    return Ok(in_use(
                        format!(
                            "brot cannot read {shown}, so it cannot tell whether a rebase or \
                             a bisect uses {}: {e}",
                            b.full_ref
                        ),
                        shown,
                    ));
                }
            }
        }
    }
    Ok(None)
}

/// Every `<common>/worktrees/<entry>` directory.
fn linked_git_dirs(at: &dyn FsAtPort, common: &Path) -> Result<Vec<PathBuf>, BrotError> {
    let worktrees = common.join("worktrees");
    let io_err = |e: &io::Error| {
        BrotError::new(
            ErrorCode::Io,
            format!("reading {}: {e}", worktrees.display()),
        )
    };
    let root = at.open_dir(common).map_err(|e| io_err(&e))?;
    let entries = match at.open_dir_at(root, OsStr::new("worktrees")) {
        Ok(dir) => {
            let names = at.list(dir);
            at.close(dir);
            names
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    };
    at.close(root);
    Ok(entries
        .map_err(|e| io_err(&e))?
        .into_iter()
        .map(|n| worktrees.join(n))
        .collect())
}

/// The small file `dir[/sub]/file`, opened without following links;
/// `Ok(None)` when it, `sub` or `dir` is absent.
fn read_small(
    at: &dyn FsAtPort,
    dir: &Path,
    sub: Option<&str>,
    file: &str,
) -> io::Result<Option<String>> {
    let root = match at.open_dir(dir) {
        Ok(d) => d,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let inner = match sub {
        None => Ok(root),
        Some(s) => at.open_dir_at(root, OsStr::new(s)),
    };
    let result = match inner {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
        Ok(d) => {
            let read = at.read_file_at(d, OsStr::new(file), 64 * 1024);
            if sub.is_some() {
                at.close(d);
            }
            match read {
                Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        }
    };
    at.close(root);
    result
}

/// Parse a GitHub `<owner>/<repo>` slug from a git remote URL (`P30`, `P31`).
///
/// Accepts `https://`, `http://`, `ssh://`, and `git://` URLs targeting
/// `github.com` (case-insensitive, with optional userinfo and numeric port) as
/// well as scp-style `[user@]github.com:<owner>/<repo>[.git]`. Returns `None`
/// for non-GitHub hosts, local paths, or malformed paths.
#[must_use]
pub fn parse_github_slug(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = if let Some((scheme, rest)) = trimmed.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if !matches!(scheme.as_str(), "https" | "http" | "ssh" | "git") {
            return None;
        }
        let (authority, path) = rest.split_once('/')?;
        if authority.chars().any(char::is_whitespace) {
            return None;
        }
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        let host = host_port.split_once(':').map_or(host_port, |(h, port)| {
            if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
                h
            } else {
                ""
            }
        });
        if !host.eq_ignore_ascii_case("github.com") {
            return None;
        }
        path
    } else {
        // scp-like: `[user@]github.com:owner/repo[.git]`.
        let (host_part, path) = trimmed.split_once(':')?;
        if host_part.contains('/') || host_part.chars().any(char::is_whitespace) {
            return None;
        }
        let host = host_part.rsplit_once('@').map_or(host_part, |(_, h)| h);
        if !host.eq_ignore_ascii_case("github.com") {
            return None;
        }
        path.strip_prefix('/').unwrap_or(path)
    };
    let path = path.trim_end_matches('/');
    let (owner, raw_repo) = path.split_once('/')?;
    if raw_repo.contains('/') {
        return None;
    }
    let repo = raw_repo.strip_suffix(".git").unwrap_or(raw_repo);
    if !is_valid_github_segment(owner) || !is_valid_github_segment(repo) {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

fn is_valid_github_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The branch's configured upstream remote (`branch.<name>.remote`), if any and
/// not `.` (local-repo upstream).
fn upstream_remote(b: &LocalBranch, git: &dyn GitRunPort) -> Result<Option<String>, BrotError> {
    let key = format!("branch.{}.remote", b.name);
    let args = ["config", "--get", &key];
    let c = call::plain(&b.common_dir, GitClass::Read, &args);
    let out = call::finished(git, &c)?;
    let remote = match out.end {
        GitEnd::Exit(0) => Some(String::from_utf8_lossy(&out.stdout).trim().to_owned()),
        GitEnd::Exit(1) => None,
        _ => return Err(call::failure(&c, &out)),
    };
    Ok(remote.filter(|r| !r.is_empty() && r != "."))
}

/// The configured URL of `remote`, or `None` when the remote does not exist.
fn remote_url(dir: &Path, remote: &str, git: &dyn GitRunPort) -> Result<Option<String>, BrotError> {
    let args = ["remote", "get-url", "--", remote];
    let c = call::plain(dir, GitClass::Read, &args);
    let out = call::finished(git, &c)?;
    match out.end {
        GitEnd::Exit(0) => {
            let url = String::from_utf8_lossy(&out.stdout)
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_owned();
            Ok((!url.is_empty()).then_some(url))
        }
        GitEnd::Exit(1 | 2) => Ok(None),
        _ => Err(call::failure(&c, &out)),
    }
}

/// Configured `init.defaultBranch` (short branch name without `refs/heads/`), if set.
fn init_default_branch(dir: &Path, git: &dyn GitRunPort) -> Result<Option<String>, BrotError> {
    let args = ["config", "--get", "init.defaultBranch"];
    let c = call::plain(dir, GitClass::Read, &args);
    let out = call::finished(git, &c)?;
    match out.end {
        GitEnd::Exit(0) => {
            let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            let short = raw.strip_prefix("refs/heads/").unwrap_or(&raw).trim();
            Ok((!short.is_empty()).then(|| short.to_owned()))
        }
        GitEnd::Exit(1) => Ok(None),
        _ => Err(call::failure(&c, &out)),
    }
}

/// Whether local branch `full_ref` (`refs/heads/<name>`) is the repository's
/// default branch (`P36` `K106`).
///
/// Resolution order:
/// 1. `refs/remotes/<upstream>/HEAD` or `refs/remotes/origin/HEAD` when any
///    remote HEAD symref exists (authoritative — never mislabels a checked-out
///    feature branch in the primary worktree as the default branch).
/// 2. Only when no remote HEAD symref exists: `init.defaultBranch` or the
///    conventional `main` / `master` names. Checked-out feature branches in
///    the primary worktree are protected by `K103` (`BROT504:checked-out`).
pub(crate) fn is_default_branch(
    common_dir: &Path,
    full_ref: &str,
    git: &dyn GitRunPort,
) -> Result<Option<String>, BrotError> {
    let Some(name) = full_ref.strip_prefix("refs/heads/") else {
        return Ok(None);
    };
    let b = LocalBranch {
        common_dir: common_dir.to_path_buf(),
        full_ref: full_ref.to_owned(),
        name: name.to_owned(),
    };
    let upstream = upstream_remote(&b, git)?;
    let mut remotes: Vec<&str> = Vec::new();
    if let Some(r) = upstream.as_deref() {
        remotes.push(r);
    }
    if !remotes.contains(&"origin") {
        remotes.push("origin");
    }
    let mut saw_remote_head = false;
    for remote in remotes {
        let remote_head = format!("refs/remotes/{remote}/HEAD");
        let tracking = format!("refs/remotes/{remote}/{name}");
        if let Some(target) = is_symbolic(common_dir, &remote_head, git)? {
            saw_remote_head = true;
            if target == tracking {
                return Ok(Some(format!(
                    "remote default branch ({remote_head} -> {target})"
                )));
            }
        }
    }
    if saw_remote_head {
        return Ok(None);
    }
    if let Some(configured) = init_default_branch(common_dir, git)?
        && configured == name
    {
        return Ok(Some(format!(
            "default branch (init.defaultBranch = {configured})"
        )));
    }
    if matches!(name, "main" | "master") {
        return Ok(Some(format!("default branch ({full_ref})")));
    }
    Ok(None)
}

/// Resolve the GitHub `<owner>/<repo>` slug for local branch `full_ref`
/// (`refs/heads/<name>`) in `common_dir`.
pub(crate) fn github_slug_for_ref(
    common_dir: &Path,
    full_ref: &str,
    git: &dyn GitRunPort,
) -> Result<Option<String>, BrotError> {
    let Some(name) = full_ref.strip_prefix("refs/heads/") else {
        return Ok(None);
    };
    let b = LocalBranch {
        common_dir: common_dir.to_path_buf(),
        full_ref: full_ref.to_owned(),
        name: name.to_owned(),
    };
    let remote = upstream_remote(&b, git)?;
    github_slug(&b, remote.as_deref(), git)
}

/// Resolve the GitHub `<owner>/<repo>` slug from `upstream` (falling back to
/// `origin` when the branch has no upstream remote or the upstream remote no
/// longer exists). An explicit upstream remote pointing to a non-GitHub host
/// returns `None` without falling back.
fn github_slug(
    b: &LocalBranch,
    upstream: Option<&str>,
    git: &dyn GitRunPort,
) -> Result<Option<String>, BrotError> {
    if let Some(r) = upstream {
        if let Some(url) = remote_url(&b.common_dir, r, git)? {
            return Ok(parse_github_slug(&url));
        }
        if r == "origin" {
            return Ok(None);
        }
    }
    Ok(remote_url(&b.common_dir, "origin", git)?.and_then(|u| parse_github_slug(&u)))
}

fn base_with_remote(
    b: &LocalBranch,
    remote: Option<&str>,
    git: &dyn GitRunPort,
) -> Result<Option<String>, BrotError> {
    if let Some(remote) = remote {
        let head = format!("refs/remotes/{remote}/HEAD");
        if let Some(target) = is_symbolic(&b.common_dir, &head, git)? {
            return Ok(Some(target).filter(|t| *t != b.full_ref));
        }
    }
    Ok(is_symbolic(&b.common_dir, "HEAD", git)?.filter(|t| *t != b.full_ref))
}

/// The base of design §6.2: the target of `refs/remotes/<upstream
/// remote>/HEAD` when the branch has an upstream remote and that ref
/// exists, else the primary worktree's HEAD branch; `None` when neither
/// resolves (or the only candidate is the branch itself).
#[cfg(test)]
pub(crate) fn base(b: &LocalBranch, git: &dyn GitRunPort) -> Result<Option<String>, BrotError> {
    let remote = upstream_remote(b, git)?;
    base_with_remote(b, remote.as_deref(), git)
}

pub(crate) enum UnmergedResult {
    MergedLocally {
        base: String,
    },
    MergedViaPr {
        pr: BranchPrInfo,
        exact_sha_match: bool,
    },
    Refused {
        refusal: Refusal,
        forge_unknown: Option<String>,
        rate_limited: bool,
    },
}

/// Shared end-of-life check for a named branch (`refs/heads/<name>`) checked
/// out in a linked worktree (`P36` Q2: Pushed != Done).
pub(crate) fn check_branch_eol(
    common_dir: &Path,
    full_ref: &str,
    sha: &str,
    ports: &CheckPorts<'_>,
) -> Result<UnmergedResult, BrotError> {
    let Some(name) = full_ref.strip_prefix("refs/heads/") else {
        return Ok(UnmergedResult::Refused {
            refusal: Refusal {
                key: RefusalKey::Unmerged,
                message: format!("{full_ref} at {sha} is not a local branch ref"),
                evidence: vec![sha.to_owned()],
            },
            forge_unknown: None,
            rate_limited: false,
        });
    };
    let b = LocalBranch {
        common_dir: common_dir.to_path_buf(),
        full_ref: full_ref.to_owned(),
        name: name.to_owned(),
    };
    unmerged(&b, sha, ports)
}

/// Whether `local_sha` deterministically matches a merged PR's head commit:
/// returns `Some(true)` on exact SHA equality (`local_sha == pr.head_ref_oid`),
/// `Some(false)` when `pr.head_ref_oid` exists locally and contains `local_sha`,
/// or `None` when it does not match (`P30`, `P36`).
fn matches_merged_pr(
    common_dir: &Path,
    local_sha: &str,
    pr: &BranchPrInfo,
    git: &dyn GitRunPort,
) -> Result<Option<bool>, BrotError> {
    let pr_sha = pr.head_ref_oid.to_ascii_lowercase();
    if !call::is_object_name(&pr_sha) {
        return Ok(None);
    }
    if local_sha == pr_sha {
        return Ok(Some(true));
    }
    if tip(common_dir, &pr_sha, git)?.is_none() {
        return Ok(None);
    }
    let args = ["merge-base", "--is-ancestor", local_sha, &pr_sha];
    let c = call::plain(common_dir, GitClass::Read, &args);
    let out = call::finished(git, &c)?;
    match out.end {
        GitEnd::Exit(0) => Ok(Some(false)),
        GitEnd::Exit(1) => Ok(None),
        _ => Err(call::failure(&c, &out)),
    }
}

/// `unmerged` / `pr-open` (`P30`, `P36` Q2 — Pushed != Done):
/// - Locally merged into `base` passes with `MergedLocally { base }`.
/// - Pushed commits on a remote-tracking ref NO LONGER bypass the merge check:
///   pushed != done.
/// - On GitHub repos with `[clean] check-pr-merge = "auto"`, queries same-repo
///   PRs: an OPEN PR refuses with `BROT504:pr-open`, a matching MERGED PR
///   passes with `MergedViaPr`, and offline/auth/rate-limit failures fail closed
///   with `forge_unknown` set.
fn unmerged(
    b: &LocalBranch,
    sha: &str,
    ports: &CheckPorts<'_>,
) -> Result<UnmergedResult, BrotError> {
    let git = ports.git;
    let remote = upstream_remote(b, git)?;
    let base = base_with_remote(b, remote.as_deref(), git)?;
    if let Some(base) = &base {
        let args = ["merge-base", "--is-ancestor", sha, base];
        let c = call::plain(&b.common_dir, GitClass::Read, &args);
        let out = call::finished(git, &c)?;
        match out.end {
            GitEnd::Exit(0) => {
                return Ok(UnmergedResult::MergedLocally { base: base.clone() });
            }
            GitEnd::Exit(1) => {}
            _ => return Err(call::failure(&c, &out)),
        }
    }
    let into = base.map_or_else(
        || "merged into no base (no upstream remote HEAD and no primary HEAD branch)".to_owned(),
        |b| format!("not merged into {b}"),
    );
    let base_message = format!(
        "{} at {sha} is {into}. To park the work locally, preview object clean --preserve-local --dry-run",
        b.full_ref
    );
    let plain_refusal = || UnmergedResult::Refused {
        refusal: Refusal {
            key: RefusalKey::Unmerged,
            message: base_message.clone(),
            evidence: vec![sha.to_owned()],
        },
        forge_unknown: None,
        rate_limited: false,
    };
    if ports.check_pr_merge == CheckPrMerge::Never {
        return Ok(plain_refusal());
    }
    let Some(slug) = github_slug(b, remote.as_deref(), git)? else {
        return Ok(plain_refusal());
    };
    match ports.forge.prs_for_branch(&slug, &b.name) {
        Err(failure) => {
            let rate_limited = failure.is_rate_limited();
            let detail = failure.message().to_owned();
            let hint = match &failure {
                ForgeFailure::Unauthenticated(m) => format!(
                    "GitHub PR merge check skipped ({m}); run 'gh auth login', or pass \
                     --override BROT504:unmerged"
                ),
                ForgeFailure::RateLimited(m) => format!(
                    "GitHub PR merge check rate-limited ({m}); retry later, or pass \
                     --override BROT504:unmerged"
                ),
                ForgeFailure::Network(m) => format!(
                    "GitHub PR merge check unavailable ({m}); retry when online, or pass \
                     --override BROT504:unmerged"
                ),
                ForgeFailure::Tool(m) => format!(
                    "GitHub PR merge check failed ({m}); verify the PR, or pass \
                     --override BROT504:unmerged"
                ),
            };
            Ok(UnmergedResult::Refused {
                refusal: Refusal {
                    key: RefusalKey::Unmerged,
                    message: format!("{base_message}; {hint}"),
                    evidence: vec![sha.to_owned()],
                },
                forge_unknown: Some(detail),
                rate_limited,
            })
        }
        Ok(prs) => {
            let same_repo: Vec<BranchPrInfo> =
                prs.into_iter().filter(|p| p.is_same_repo(&slug)).collect();
            // 1. Open PR always blocks with `BROT504:pr-open` (Pushed != Done).
            let mut open: Vec<&BranchPrInfo> = same_repo
                .iter()
                .filter(|p| p.state == PrState::Open)
                .collect();
            open.sort_by_key(|p| std::cmp::Reverse(p.number));
            if let Some(pr) = open.first() {
                return Ok(UnmergedResult::Refused {
                    refusal: Refusal {
                        key: RefusalKey::PrOpen,
                        message: format!(
                            "{} at {sha} has open PR #{} ({}); merge or close the PR first, or \
                             pass --override BROT504:pr-open",
                            b.full_ref, pr.number, pr.url
                        ),
                        evidence: vec![
                            sha.to_owned(),
                            format!("PR #{} ({}) state=open", pr.number, pr.url),
                        ],
                    },
                    forge_unknown: None,
                    rate_limited: false,
                });
            }
            // 2. Same-repo merged PR matching local SHA passes with positive proof.
            let mut merged: Vec<BranchPrInfo> = same_repo
                .into_iter()
                .filter(|p| p.state == PrState::Merged)
                .collect();
            merged.sort_by(|a, b| {
                b.merged_at
                    .cmp(&a.merged_at)
                    .then_with(|| b.number.cmp(&a.number))
            });
            let mut ancestor_match: Option<BranchPrInfo> = None;
            for pr in &merged {
                if let Some(exact_sha_match) = matches_merged_pr(&b.common_dir, sha, pr, git)? {
                    if exact_sha_match {
                        return Ok(UnmergedResult::MergedViaPr {
                            pr: pr.clone(),
                            exact_sha_match: true,
                        });
                    }
                    if ancestor_match.is_none() {
                        ancestor_match = Some(pr.clone());
                    }
                }
            }
            if let Some(pr) = ancestor_match {
                return Ok(UnmergedResult::MergedViaPr {
                    pr,
                    exact_sha_match: false,
                });
            }
            if let Some(pr) = merged.first() {
                let pr_sha = if pr.head_ref_oid.is_empty() {
                    "<unknown>"
                } else {
                    pr.head_ref_oid.as_str()
                };
                return Ok(UnmergedResult::Refused {
                    refusal: Refusal {
                        key: RefusalKey::Unmerged,
                        message: format!(
                            "{base_message}; merged PR #{} ({}) had head {pr_sha}, which brot could not verify \
                             contains local tip {sha}",
                            pr.number, pr.url
                        ),
                        evidence: vec![
                            sha.to_owned(),
                            format!("PR #{} ({}) head {pr_sha}", pr.number, pr.url),
                        ],
                    },
                    forge_unknown: None,
                    rate_limited: false,
                });
            }
            Ok(plain_refusal())
        }
    }
}

/// The plan for a local branch with the selected delete mode (`backup-ref`
/// by default; `hard` skips the backup ref, P23).
///
/// # Errors
/// `BROT103` when git fails; `BROT509` when the branch no longer exists.
pub fn plan_clean(obj: &ObjectView<'_>, ports: &PlanPorts<'_>) -> Result<CleanPlan, BrotError> {
    plan_clean_with_mode(obj, crate::config::DeleteMode::BackupRef, ports)
}

/// [`plan_clean`] for a specific [`DeleteMode`](crate::config::DeleteMode).
///
/// # Errors
/// `BROT103` when git fails; `BROT509` when the branch no longer exists.
pub fn plan_clean_with_mode(
    obj: &ObjectView<'_>,
    mode: crate::config::DeleteMode,
    ports: &PlanPorts<'_>,
) -> Result<CleanPlan, BrotError> {
    let b = LocalBranch::of(obj)?;
    let git = ports.check.git;
    let sha = tip(&b.common_dir, &b.full_ref, git)?.ok_or_else(|| gone(&b))?;
    if mode == crate::config::DeleteMode::Hard {
        return Ok(CleanPlan {
            effects: vec![Effect::GitBranchDeleteLocal {
                common_dir: b.common_dir.clone(),
                branch_ref: b.full_ref.clone(),
                sha,
                backup_ref: None,
            }],
            roots: Vec::new(),
            captures: Vec::new(),
            git: Some(GitFootprint {
                common_dir: b.common_dir.clone(),
                refs: vec![b.full_ref],
                worktree_dir: None,
                admin_entry: None,
                config_sections: vec![format!("branch.{}", b.name)],
            }),
            backup_refs: Vec::new(),
            lists: PlanLists::default(),
            mode: Some(crate::config::DeleteMode::Hard),
            ignored_exact: None,
        });
    }
    let backup = refs::next_backup_ref(&b.common_dir, obj.id, git)?;
    let restore = format!("brot object restore {}", obj.id);
    Ok(CleanPlan {
        effects: vec![Effect::GitBranchDeleteLocal {
            common_dir: b.common_dir.clone(),
            branch_ref: b.full_ref.clone(),
            sha: sha.clone(),
            backup_ref: Some(backup.clone()),
        }],
        roots: Vec::new(),
        captures: Vec::new(),
        git: Some(GitFootprint {
            common_dir: b.common_dir.clone(),
            refs: vec![backup.clone(), b.full_ref.clone()],
            worktree_dir: None,
            admin_entry: None,
            config_sections: vec![format!("branch.{}", b.name)],
        }),
        backup_refs: vec![BackupRef {
            name: backup,
            target: sha,
            source_ref: None,
        }],
        lists: PlanLists {
            restore_command: Some(restore),
            ..PlanLists::default()
        },
        mode: Some(crate::config::DeleteMode::BackupRef),
        ignored_exact: None,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::clean::model::{End, RefusalKey};
    use crate::fakes::{HostCall, RecordingHost};
    use crate::model::{ObjectId, Status};
    use crate::ports::GitOutput;
    use crate::types::contract::ContractWorld;
    use crate::types::{ExecCx, Locator};

    const COMMON: &str = "/r/.git";
    const REF: &str = "refs/heads/topic";

    /// P23: local branch `hard` mode plans deletion without a backup ref and
    /// without a restore command.
    #[test]
    fn hard_mode_plans_branch_deletion_without_backup_ref() {
        let w = merged_world();
        let loc = locator();
        let obj = ObjectView {
            id: ObjectId(1),
            locator: &loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        };
        let plan =
            plan_clean_with_mode(&obj, crate::config::DeleteMode::Hard, &w.plan_ports()).unwrap();
        assert_eq!(plan.mode, Some(crate::config::DeleteMode::Hard));
        assert!(plan.backup_refs.is_empty());
        assert_eq!(plan.lists.restore_command, None);
        assert_eq!(
            plan.effects,
            [Effect::GitBranchDeleteLocal {
                common_dir: COMMON.into(),
                branch_ref: REF.into(),
                sha: sha('a'),
                backup_ref: None,
            }]
        );
    }

    fn sha(c: char) -> String {
        c.to_string().repeat(40)
    }

    fn exit(code: i32) -> GitOutput {
        GitOutput {
            end: GitEnd::Exit(code),
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }

    fn locator() -> Locator {
        Locator {
            type_key: "branch",
            subtype: None,
            key: format!("branch:{COMMON}#{REF}"),
            fields: BTreeMap::from([
                ("repo".to_owned(), COMMON.to_owned()),
                ("ref".to_owned(), REF.to_owned()),
            ]),
        }
    }

    fn default_checks(g: &crate::fakes::FakeGitRun) {
        g.on(&["symbolic-ref", "-q", "refs/remotes/origin/HEAD"], exit(1));
        g.on(&["config", "--get", "init.defaultBranch"], exit(1));
    }

    /// Scripts every call of a passing check up to the base: a complete
    /// repository, `topic` at `a…a`, checked out nowhere, no upstream,
    /// primary HEAD on `main`. The merge test is left to the caller.
    fn base_world() -> ContractWorld {
        let w = ContractWorld::default();
        w.fs.dir("/r/.git/objects");
        let g = &w.git_run;
        g.on(&["symbolic-ref", "-q", REF], exit(1));
        default_checks(g);
        g.on(
            &["rev-parse", "--verify", "--quiet"],
            GitOutput::ok(format!("{}\n", sha('a'))),
        );
        g.on(&["config", "--get", "extensions.partialclone"], exit(1));
        g.on(&["config", "--type=bool"], exit(1));
        g.on(
            &["rev-parse", "--is-shallow-repository"],
            GitOutput::ok("false\n"),
        );
        g.on(&["rev-list"], GitOutput::ok(""));
        g.on(
            &["worktree", "list"],
            GitOutput::ok("worktree /r\0HEAD x\0branch refs/heads/main\0\0"),
        );
        g.on(&["config", "--get", "branch.topic.remote"], exit(1));
        g.on(
            &["symbolic-ref", "-q", "HEAD"],
            GitOutput::ok("refs/heads/main\n"),
        );
        g.on(
            &["for-each-ref", "--format=%(refname)", "refs/brot/backup/1/"],
            GitOutput::ok(""),
        );
        g.repo(COMMON, &[(REF, &sha('a'))]);
        w
    }

    fn merged_world() -> ContractWorld {
        let w = base_world();
        w.git_run.on(&["merge-base", "--is-ancestor"], exit(0));
        w
    }

    fn run_check(w: &ContractWorld) -> TypeCheck {
        let loc = locator();
        let obj = ObjectView {
            id: ObjectId(1),
            locator: &loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        };
        check(&obj, &w.check_ports()).unwrap()
    }

    fn run_plan(w: &ContractWorld) -> CleanPlan {
        let loc = locator();
        let obj = ObjectView {
            id: ObjectId(1),
            locator: &loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        };
        plan_clean(&obj, &w.plan_ports()).unwrap()
    }

    fn execute(
        w: &ContractWorld,
        plan: CleanPlan,
        host: &RecordingHost,
    ) -> Result<crate::clean::CleanOutcome, crate::clean::ExecFailure> {
        let ports = w.clean_ports();
        let cx = ExecCx {
            ports: &ports,
            host,
            object: ObjectId(1),
            type_key: "branch",
            item: None,
            clock: &w.clock,
            brot_version: "0.5.0",
            manifests: &[],
        };
        crate::clean::effects::run(&plan.approve(&[]), &cx)
    }

    #[test]
    fn a_merged_branch_passes_and_its_plan_is_exact() {
        let w = merged_world();
        assert!(run_check(&w).passes());
        let plan = run_plan(&w);
        assert_eq!(
            plan.effects,
            [Effect::GitBranchDeleteLocal {
                common_dir: COMMON.into(),
                branch_ref: REF.into(),
                sha: sha('a'),
                backup_ref: Some("refs/brot/backup/1/1".into()),
            }]
        );
        let git = plan.git.as_ref().unwrap();
        assert_eq!(git.refs, ["refs/brot/backup/1/1", REF]);
        assert_eq!(git.config_sections, ["branch.topic"]);
        assert_eq!(plan.backup_refs[0].target, sha('a'));
        assert_eq!(plan.mode, Some(crate::config::DeleteMode::BackupRef));
        assert_eq!(
            plan.lists.restore_command.as_deref(),
            Some("brot object restore obj_1")
        );
        let merge = w
            .git_run
            .calls()
            .into_iter()
            .find(|c| c.args[0] == "merge-base")
            .unwrap();
        assert_eq!(
            merge.args,
            ["merge-base", "--is-ancestor", &sha('a'), "refs/heads/main"]
        );
        for c in w.git_run.calls() {
            assert!(
                matches!(c.class, GitClass::Read | GitClass::Completeness),
                "{c:?}"
            );
            assert!(!["fetch", "push"].contains(&c.args[0].as_str()));
        }
    }

    /// P05-TS17: the transaction creates the backup ref and deletes the
    /// branch; the config section is removed, and a failure to remove it is
    /// recorded, not raised.
    #[test]
    fn ts17_execute_deletes_with_a_backup_ref_and_drops_the_config_section() {
        let w = merged_world();
        w.git_run.on(&["config", "--remove-section"], exit(0));
        let host = RecordingHost::new();
        let out = execute(&w, run_plan(&w), &host).unwrap();
        assert_eq!(out.end, Some(End::Cleaned));
        let refs = w.git_run.refs(COMMON);
        assert_eq!(refs.get("refs/brot/backup/1/1"), Some(&sha('a')));
        assert!(!refs.contains_key(REF));
        assert!(host.calls().contains(&HostCall::Checkpoint(
            crate::clean::Checkpoint::AfterRefTransaction
        )));
        let tx = w
            .git_run
            .calls()
            .into_iter()
            .find(|c| c.args[0] == "update-ref")
            .unwrap();
        assert_eq!(tx.class, GitClass::Write);
        let text = String::from_utf8(tx.stdin.unwrap()).unwrap();
        assert!(text.contains(&format!("option no-deref\ndelete {REF} {}\n", sha('a'))));
        let detail = out.detail.to_string();
        assert!(detail.contains("\"config\":\"removed\""), "{detail}");

        let w = merged_world();
        w.git_run.on(
            &["config", "--remove-section"],
            GitOutput {
                end: GitEnd::Exit(5),
                stdout: Vec::new(),
                stderr: b"error: could not lock config file".to_vec(),
            },
        );
        let out = execute(&w, run_plan(&w), &RecordingHost::new()).unwrap();
        assert_eq!(out.end, Some(End::Cleaned));
        assert!(
            out.detail
                .to_string()
                .contains("could not lock config file")
        );
    }

    /// P05-TS17: the branch moved after the plan: the transaction fails,
    /// creates no backup ref, deletes nothing, and releases with `BROT509`.
    #[test]
    fn ts17_a_moved_branch_releases_with_brot509() {
        let w = merged_world();
        let plan = run_plan(&w);
        w.git_run.repo(COMMON, &[(REF, &sha('b'))]);
        let e = execute(&w, plan, &RecordingHost::new()).unwrap_err();
        assert_eq!(e.error.code, ErrorCode::TargetChanged);
        assert!(!e.keep_claim);
        assert_eq!(w.git_run.refs(COMMON).len(), 1);
        assert!(
            w.git_run
                .calls()
                .iter()
                .all(|c| c.args[0] != "config" || c.args[1] != "--remove-section")
        );
    }

    /// P05-TS17: a symbolic `refs/heads/<name>` refuses with
    /// `symbolic-ref` and nothing else runs.
    #[test]
    fn ts17_a_symbolic_branch_refuses() {
        let w = ContractWorld::default();
        w.git_run.on(
            &["symbolic-ref", "-q", REF],
            GitOutput::ok("refs/heads/valuable\n"),
        );
        let c = run_check(&w);
        assert_eq!(c.keys(), [RefusalKey::SymbolicRef]);
        assert_eq!(w.git_run.calls().len(), 1);
    }

    /// P05-TS17: checked out in a worktree, or named by a paused rebase or
    /// a bisect in any worktree, refuses with `checked-out`.
    #[test]
    fn ts17_a_branch_in_use_refuses_checked_out() {
        let w = ContractWorld::default();
        w.fs.dir("/r/.git/objects");
        let g = &w.git_run;
        default_checks(g);
        for (p, o) in [
            (vec!["symbolic-ref", "-q", REF], exit(1)),
            (
                vec!["rev-parse", "--verify", "--quiet"],
                GitOutput::ok(sha('a')),
            ),
            (vec!["config", "--get", "extensions.partialclone"], exit(1)),
            (vec!["config", "--type=bool"], exit(1)),
            (
                vec!["rev-parse", "--is-shallow-repository"],
                GitOutput::ok("false"),
            ),
            (vec!["rev-list"], GitOutput::ok("")),
            (
                vec!["worktree", "list"],
                GitOutput::ok(format!(
                    "worktree /r\0HEAD x\0branch refs/heads/main\0\0worktree /w\0HEAD y\0branch {REF}\0\0"
                )),
            ),
            (vec!["config", "--get", "branch.topic.remote"], exit(1)),
            (
                vec!["symbolic-ref", "-q", "HEAD"],
                GitOutput::ok("refs/heads/main"),
            ),
            (vec!["merge-base"], exit(0)),
        ] {
            g.on(&p, o);
        }
        let c = run_check(&w);
        assert_eq!(c.keys(), [RefusalKey::CheckedOut]);
        assert!(c.refusals[0].message.contains("/w"));

        for (file, content) in [
            ("/r/.git/worktrees/w/rebase-merge/head-name", REF),
            ("/r/.git/worktrees/w/rebase-apply/head-name", REF),
            ("/r/.git/BISECT_START", "topic"),
        ] {
            let w = merged_world();
            w.fs.write(file, format!("{content}\n").as_bytes());
            let c = run_check(&w);
            assert_eq!(c.keys(), [RefusalKey::CheckedOut], "{file}");
            assert!(c.refusals[0].message.contains(file), "{file}");
        }
        let w = merged_world();
        w.fs.write(
            "/r/.git/worktrees/w/rebase-merge/head-name",
            b"refs/heads/other\n",
        );
        assert!(run_check(&w).passes());
    }

    /// P05-TS17 + P36 Q2 (Pushed != Done): not merged refuses with `unmerged`
    /// even when pushed to a remote-tracking ref; an open PR refuses `pr-open`.
    #[test]
    fn ts17_unmerged_unless_on_a_remote() {
        let w = base_world();
        w.git_run.on(&["merge-base", "--is-ancestor"], exit(1));
        w.git_run.on(&["remote", "get-url"], exit(2));
        assert_eq!(run_check(&w).keys(), [RefusalKey::Unmerged]);

        // Even when pushed to refs/remotes/origin/topic, Pushed != Done: still refuses `unmerged`.
        let w = base_world();
        w.git_run.on(&["merge-base", "--is-ancestor"], exit(1));
        w.git_run.on(&["remote", "get-url"], exit(2));
        assert_eq!(run_check(&w).keys(), [RefusalKey::Unmerged]);
        assert!(
            w.forge_effects.calls().is_empty(),
            "non-GitHub remote makes zero gh calls"
        );
    }

    /// P05-TS17: the base is the upstream remote's `HEAD` target when
    /// present, else the primary worktree's HEAD; with neither, only the
    /// "on a remote" test runs.
    #[test]
    fn ts17_the_base() {
        let w = ContractWorld::default();
        w.git_run.on(
            &["config", "--get", "branch.topic.remote"],
            GitOutput::ok("up\n"),
        );
        w.git_run.on(
            &["symbolic-ref", "-q", "refs/remotes/up/HEAD"],
            GitOutput::ok("refs/remotes/up/trunk\n"),
        );
        let b = LocalBranch::of(&ObjectView {
            id: ObjectId(1),
            locator: &locator(),
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        })
        .unwrap();
        assert_eq!(
            base(&b, &w.git_run).unwrap().as_deref(),
            Some("refs/remotes/up/trunk")
        );

        let w = ContractWorld::default();
        w.git_run.on(
            &["config", "--get", "branch.topic.remote"],
            GitOutput::ok("up\n"),
        );
        w.git_run
            .on(&["symbolic-ref", "-q", "refs/remotes/up/HEAD"], exit(1));
        w.git_run.on(
            &["symbolic-ref", "-q", "HEAD"],
            GitOutput::ok("refs/heads/main\n"),
        );
        assert_eq!(
            base(&b, &w.git_run).unwrap().as_deref(),
            Some("refs/heads/main")
        );

        let w = ContractWorld::default();
        w.git_run
            .on(&["config", "--get", "branch.topic.remote"], exit(1));
        w.git_run.on(&["symbolic-ref", "-q", "HEAD"], exit(1));
        assert_eq!(base(&b, &w.git_run).unwrap(), None);

        // With no base, a branch on no remote is unmerged without any
        // merge-base call.
        let w = ContractWorld::default();
        w.fs.dir("/r/.git/objects");
        let g = &w.git_run;
        g.on(&["symbolic-ref", "-q", REF], exit(1));
        default_checks(g);
        g.on(
            &["rev-parse", "--verify", "--quiet"],
            GitOutput::ok(sha('a')),
        );
        g.on(&["config", "--get", "extensions.partialclone"], exit(1));
        g.on(&["config", "--type=bool"], exit(1));
        g.on(
            &["rev-parse", "--is-shallow-repository"],
            GitOutput::ok("false"),
        );
        g.on(&["rev-list"], GitOutput::ok(""));
        g.on(
            &["worktree", "list"],
            GitOutput::ok("worktree /r\0HEAD x\0branch refs/heads/main\0\0"),
        );
        g.on(&["config", "--get", "branch.topic.remote"], exit(1));
        g.on(&["symbolic-ref", "-q", "HEAD"], exit(1));
        g.on(&["for-each-ref"], GitOutput::ok(""));
        g.on(&["remote", "get-url"], exit(2));
        let c = run_check(&w);
        assert_eq!(c.keys(), [RefusalKey::Unmerged]);
        assert!(g.calls().iter().all(|c| c.args[0] != "merge-base"));
    }

    /// P05-TS17: the completeness rule applies to a local branch: a
    /// shallow repository refuses, and no ref changes.
    #[test]
    fn ts17_completeness_applies() {
        let w = ContractWorld::default();
        w.fs.dir("/r/.git/objects");
        let g = &w.git_run;
        g.on(&["symbolic-ref", "-q", REF], exit(1));
        default_checks(g);
        g.on(
            &["rev-parse", "--verify", "--quiet"],
            GitOutput::ok(sha('a')),
        );
        g.on(&["config", "--get", "extensions.partialclone"], exit(1));
        g.on(&["config", "--type=bool"], exit(1));
        g.on(
            &["rev-parse", "--is-shallow-repository"],
            GitOutput::ok("true"),
        );
        g.on(
            &["worktree", "list"],
            GitOutput::ok("worktree /r\0HEAD x\0branch refs/heads/main\0\0"),
        );
        g.on(&["config", "--get", "branch.topic.remote"], exit(1));
        g.on(
            &["symbolic-ref", "-q", "HEAD"],
            GitOutput::ok("refs/heads/main"),
        );
        g.on(&["merge-base"], exit(0));
        let c = run_check(&w);
        assert_eq!(c.keys(), [RefusalKey::PartialClone]);
        assert!(c.refusals[0].message.contains("shallow"));
    }

    #[test]
    fn a_branch_that_is_gone_is_brot509() {
        let w = ContractWorld::default();
        w.git_run.on(&["symbolic-ref", "-q", REF], exit(1));
        w.git_run.on(&["rev-parse", "--verify", "--quiet"], exit(1));
        let loc = locator();
        let obj = ObjectView {
            id: ObjectId(1),
            locator: &loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        };
        let e = check(&obj, &w.check_ports()).unwrap_err();
        assert_eq!(e.code, ErrorCode::TargetChanged);
    }

    /// A git whose `update-ref --stdin` answers in a way that does not
    /// show whether it committed: it applies the transaction to the inner
    /// fake first (or not), then answers `answer` (`None`: a read error).
    struct Uncertain<'a> {
        inner: &'a crate::fakes::FakeGitRun,
        applies: bool,
        answer: Option<GitOutput>,
    }

    impl<'a> Uncertain<'a> {
        fn read_error(inner: &'a crate::fakes::FakeGitRun, applies: bool) -> Self {
            Self {
                inner,
                applies,
                answer: None,
            }
        }
    }

    impl crate::ports::GitRunPort for Uncertain<'_> {
        fn run(&self, call: &crate::ports::GitCall<'_>) -> std::io::Result<GitOutput> {
            if call.args.first() == Some(&"update-ref") {
                if self.applies {
                    self.inner.run(call)?;
                }
                return self
                    .answer
                    .clone()
                    .ok_or_else(|| std::io::Error::other("reading the child's stdout failed"));
            }
            self.inner.run(call)
        }

        fn alternates_env_set(&self) -> bool {
            false
        }
    }

    const BACKUP_READ: [&str; 2] = ["for-each-ref", "--format=%(refname) %(objectname)"];

    fn execute_with(
        w: &ContractWorld,
        plan: CleanPlan,
        git: &dyn crate::ports::GitRunPort,
    ) -> Result<crate::clean::CleanOutcome, crate::clean::ExecFailure> {
        let mut ports = w.clean_ports();
        ports.git = git;
        let host = RecordingHost::new();
        let cx = ExecCx {
            ports: &ports,
            host: &host,
            object: ObjectId(1),
            type_key: "branch",
            item: None,
            clock: &w.clock,
            brot_version: "0.5.0",
            manifests: &[],
        };
        crate::clean::effects::run(&plan.approve(&[]), &cx)
    }

    /// An uncertain transaction whose backup ref exists at the planned
    /// commit committed: the clean finishes as cleaned, records the backup
    /// ref, and exits with the original error.
    #[test]
    fn an_uncertain_transaction_that_committed_finishes() {
        let w = merged_world();
        w.git_run.on(&["config", "--remove-section"], exit(0));
        w.git_run.on(
            &BACKUP_READ,
            GitOutput::ok(format!("refs/brot/backup/1/1 {}\n", sha('a'))),
        );
        let plan = run_plan(&w);
        let git = Uncertain::read_error(&w.git_run, true);
        let out = execute_with(&w, plan, &git).unwrap();
        assert_eq!(out.end, Some(End::Cleaned));
        assert_eq!(out.exit.unwrap().code, ErrorCode::ExternalTool);
        assert!(out.detail.to_string().contains("refs/brot/backup/1/1"));
        assert!(!w.git_run.refs(COMMON).contains_key(REF));
    }

    /// An uncertain transaction whose backup ref is proven absent did not
    /// commit: release.
    #[test]
    fn an_uncertain_transaction_with_no_backup_ref_releases() {
        let w = merged_world();
        w.git_run.on(&BACKUP_READ, GitOutput::ok(""));
        let plan = run_plan(&w);
        let git = Uncertain::read_error(&w.git_run, false);
        let e = execute_with(&w, plan, &git).unwrap_err();
        assert!(!e.keep_claim);
        assert!(w.git_run.refs(COMMON).contains_key(REF));
        // A backup ref at another commit is not this attempt's either.
        let w = merged_world();
        w.git_run.on(
            &BACKUP_READ,
            GitOutput::ok(format!("refs/brot/backup/1/1 {}\n", sha('f'))),
        );
        let plan = run_plan(&w);
        let git = Uncertain::read_error(&w.git_run, false);
        assert!(!execute_with(&w, plan, &git).unwrap_err().keep_claim);
    }

    /// An uncertain transaction whose backup ref cannot be read keeps the
    /// claim, with `BROT103`, for `brot doctor --fix --object <id>`.
    #[test]
    fn an_uncertain_transaction_with_an_unreadable_repository_keeps_the_claim() {
        let w = merged_world();
        w.git_run.on(&BACKUP_READ, exit(128));
        let plan = run_plan(&w);
        let git = Uncertain::read_error(&w.git_run, true);
        let e = execute_with(&w, plan, &git).unwrap_err();
        assert!(e.keep_claim);
        assert_eq!(e.error.code, ErrorCode::ExternalTool);
        assert!(
            e.error
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("brot doctor --fix --object obj_1")),
            "{:?}",
            e.error.hint
        );
    }

    /// A plain non-zero exit proves nothing committed: release, and the
    /// backup ref is not read.
    #[test]
    fn a_non_zero_transaction_releases_without_a_read() {
        let w = merged_world();
        let plan = run_plan(&w);
        w.git_run.repo(COMMON, &[(REF, &sha('b'))]);
        let e = execute(&w, plan, &RecordingHost::new()).unwrap_err();
        assert!(!e.keep_claim);
        assert!(
            w.git_run
                .calls()
                .iter()
                .all(|c| c.args.get(..2) != Some(&BACKUP_READ.map(str::to_owned)[..]))
        );
    }

    /// git always lists the primary worktree: an empty `worktree list`
    /// answer is `BROT103`, never "checked out nowhere", and no ref
    /// transaction runs.
    #[test]
    fn an_empty_worktree_listing_is_an_error_not_a_pass() {
        let w = ContractWorld::default();
        w.fs.dir("/r/.git/objects");
        let g = &w.git_run;
        g.on(&["symbolic-ref", "-q", REF], exit(1));
        default_checks(g);
        g.on(
            &["rev-parse", "--verify", "--quiet"],
            GitOutput::ok(sha('a')),
        );
        g.on(&["config", "--get", "extensions.partialclone"], exit(1));
        g.on(&["config", "--type=bool"], exit(1));
        g.on(
            &["rev-parse", "--is-shallow-repository"],
            GitOutput::ok("false"),
        );
        g.on(&["rev-list"], GitOutput::ok(""));
        g.on(&["worktree", "list"], GitOutput::ok(""));
        g.on(&["config", "--get", "branch.topic.remote"], exit(1));
        g.on(
            &["symbolic-ref", "-q", "HEAD"],
            GitOutput::ok("refs/heads/main"),
        );
        g.on(&["merge-base"], exit(0));
        let loc = locator();
        let obj = ObjectView {
            id: ObjectId(1),
            locator: &loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        };
        let e = check(&obj, &w.check_ports()).unwrap_err();
        assert_eq!(e.code, ErrorCode::ExternalTool);
        assert!(e.message.contains("printed no worktree"), "{}", e.message);
        assert!(g.calls().iter().all(|c| c.args[0] != "update-ref"));
    }

    /// A listing whose first record is not this repository's primary
    /// worktree (lane C2's identity proof) is `BROT103`, not "checked out
    /// nowhere", and no ref transaction runs.
    #[test]
    fn a_listing_that_starts_elsewhere_is_an_error() {
        let w2 = ContractWorld::default();
        w2.fs.dir("/r/.git/objects").dir("/elsewhere");
        let g = &w2.git_run;
        g.on(&["config", "--get", "branch.topic.remote"], exit(1));
        g.on(&["symbolic-ref", "-q", REF], exit(1));
        default_checks(g);
        g.on(
            &["rev-parse", "--verify", "--quiet"],
            GitOutput::ok(sha('a')),
        );
        g.on(&["config", "--get", "extensions.partialclone"], exit(1));
        g.on(&["config", "--type=bool"], exit(1));
        g.on(
            &["rev-parse", "--is-shallow-repository"],
            GitOutput::ok("false"),
        );
        g.on(&["rev-list"], GitOutput::ok(""));
        g.on(
            &["worktree", "list"],
            GitOutput::ok("worktree /elsewhere\0HEAD x\0branch refs/heads/main\0\0"),
        );
        let loc = locator();
        let obj = ObjectView {
            id: ObjectId(1),
            locator: &loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        };
        let e = check(&obj, &w2.check_ports()).unwrap_err();
        assert_eq!(e.code, ErrorCode::ExternalTool);
        assert!(e.message.contains("primary worktree"), "{}", e.message);
        assert!(g.calls().iter().all(|c| c.args[0] != "update-ref"));
    }

    fn timed_out() -> GitOutput {
        GitOutput {
            end: GitEnd::TimedOut,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }

    /// Each answer that does not prove an abort (a stop at the time limit,
    /// exit 0 without the three reports, a death by signal 9) is settled by
    /// the backup ref: present at the planned commit finishes as cleaned,
    /// proven absent releases, unreadable keeps the claim.
    #[test]
    fn uncertain_answers_are_settled_by_the_backup_ref() {
        let answers = [
            ("timed out", timed_out()),
            ("exit 0, no reports", GitOutput::ok("start: ok\n")),
            ("killed by signal 9", exit(128 + 9)),
        ];
        for (label, answer) in answers {
            // Present: the transaction committed.
            let w = merged_world();
            w.git_run.on(&["config", "--remove-section"], exit(0));
            w.git_run.on(
                &BACKUP_READ,
                GitOutput::ok(format!("refs/brot/backup/1/1 {}\n", sha('a'))),
            );
            let plan = run_plan(&w);
            let git = Uncertain {
                inner: &w.git_run,
                applies: true,
                answer: Some(answer.clone()),
            };
            let out = execute_with(&w, plan, &git).unwrap();
            assert_eq!(out.end, Some(End::Cleaned), "{label}");
            assert!(out.exit.is_some(), "{label}");

            // Absent: it did not.
            let w = merged_world();
            w.git_run.on(&BACKUP_READ, GitOutput::ok(""));
            let plan = run_plan(&w);
            let git = Uncertain {
                inner: &w.git_run,
                applies: false,
                answer: Some(answer.clone()),
            };
            let e = execute_with(&w, plan, &git).unwrap_err();
            assert!(!e.keep_claim, "{label}");

            // Unreadable: keep the claim.
            let w = merged_world();
            w.git_run.on(&BACKUP_READ, exit(128));
            let plan = run_plan(&w);
            let git = Uncertain {
                inner: &w.git_run,
                applies: true,
                answer: Some(answer),
            };
            let e = execute_with(&w, plan, &git).unwrap_err();
            assert!(e.keep_claim, "{label}");
            assert_eq!(e.error.code, ErrorCode::ExternalTool, "{label}");
        }
    }

    /// git's own refusal (exit 128, as `die` gives) proves the abort: release
    /// without reading the backup ref.
    #[test]
    fn git_own_refusal_releases_without_a_read() {
        let w = merged_world();
        let plan = run_plan(&w);
        let git = Uncertain {
            inner: &w.git_run,
            applies: false,
            answer: Some(GitOutput {
                end: GitEnd::Exit(128),
                stdout: b"start: ok\n".to_vec(),
                stderr: b"fatal: unable to write new index".to_vec(),
            }),
        };
        let e = execute_with(&w, plan, &git).unwrap_err();
        assert!(!e.keep_claim);
        assert!(
            w.git_run
                .calls()
                .iter()
                .all(|c| c.args.get(..2) != Some(&BACKUP_READ.map(str::to_owned)[..]))
        );
    }

    /// P30-TS02: GitHub URL parser handles HTTPS, SSH, and SCP URLs (with or
    /// without `.git`) and rejects non-GitHub hosts and malformed inputs.
    #[test]
    fn p30_ts02_parse_github_slug() {
        for (url, want) in [
            ("https://github.com/o/r", Some("o/r")),
            ("https://github.com/o/r.git", Some("o/r")),
            ("https://github.com/o/r.git/", Some("o/r")),
            ("https://github.com/o/r/", Some("o/r")),
            ("https://token@github.com/o/r.git", Some("o/r")),
            ("https://user:pass@github.com/o/r.git", Some("o/r")),
            ("https://github.com:443/o/r.git", Some("o/r")),
            ("http://github.com/o/r.git", Some("o/r")),
            ("git://github.com/o/r.git", Some("o/r")),
            ("ssh://git@github.com/o/r", Some("o/r")),
            ("ssh://git@github.com/o/r.git", Some("o/r")),
            ("ssh://git@github.com:22/o/r.git", Some("o/r")),
            ("git@github.com:o/r", Some("o/r")),
            ("git@github.com:o/r.git", Some("o/r")),
            ("git@github.com:/o/r.git", Some("o/r")),
            (
                "git@GitHub.COM:SmorinLabs/bitrot.sanitation_1.git",
                Some("SmorinLabs/bitrot.sanitation_1"),
            ),
            ("github.com:o/r.git", Some("o/r")),
            // Non-GitHub or malformed: must return None.
            ("https://gitlab.com/o/r.git", None),
            ("git@gitlab.com:o/r.git", None),
            ("ssh://git@bitbucket.org/o/r.git", None),
            ("https://github.com.evil.com/o/r.git", None),
            ("https://github.enterprise.local/o/r.git", None),
            ("https://github.com/o/r/pull/42", None),
            ("https://github.com/only-owner", None),
            ("https://github.com/o/.git", None),
            ("https://github.com/-bad/r.git", None),
            ("https://github.com/o/-bad.git", None),
            ("https://github.com/o/r?x=1", None),
            ("file:///tmp/origin.git", None),
            ("/tmp/github.com:o/r.git", None),
            ("", None),
        ] {
            assert_eq!(parse_github_slug(url).as_deref(), want, "url={url:?}");
        }
    }

    /// Scripts an unmerged local branch (`topic` at `local_sha`) with optional
    /// upstream remote and `origin` URL.
    fn unmerged_world(
        local_sha: &str,
        upstream: Option<(&str, Option<&str>)>,
        origin_url: Option<&str>,
    ) -> ContractWorld {
        let w = ContractWorld::default();
        w.fs.dir("/r/.git/objects");
        let g = &w.git_run;
        g.on(&["symbolic-ref", "-q", REF], exit(1));
        default_checks(g);
        g.on(
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{REF}^{{commit}}"),
            ],
            GitOutput::ok(format!("{local_sha}\n")),
        );
        g.on(&["config", "--get", "extensions.partialclone"], exit(1));
        g.on(&["config", "--type=bool"], exit(1));
        g.on(
            &["rev-parse", "--is-shallow-repository"],
            GitOutput::ok("false\n"),
        );
        g.on(&["rev-list"], GitOutput::ok(""));
        g.on(
            &["worktree", "list"],
            GitOutput::ok("worktree /r\0HEAD x\0branch refs/heads/main\0\0"),
        );
        match upstream {
            Some((name, url)) => {
                g.on(
                    &["config", "--get", "branch.topic.remote"],
                    GitOutput::ok(format!("{name}\n")),
                );
                g.on(
                    &["symbolic-ref", "-q", &format!("refs/remotes/{name}/HEAD")],
                    exit(1),
                );
                match url {
                    Some(u) => g.on(
                        &["remote", "get-url", "--", name],
                        GitOutput::ok(format!("{u}\n")),
                    ),
                    None => g.on(&["remote", "get-url", "--", name], exit(2)),
                };
            }
            None => {
                g.on(&["config", "--get", "branch.topic.remote"], exit(1));
            }
        }
        g.on(
            &["symbolic-ref", "-q", "HEAD"],
            GitOutput::ok("refs/heads/main\n"),
        );
        g.on(
            &["merge-base", "--is-ancestor", local_sha, "refs/heads/main"],
            exit(1),
        );
        g.on(
            &["for-each-ref", "--format=%(refname)", "--contains"],
            GitOutput::ok(""),
        );
        match origin_url {
            Some(u) => g.on(
                &["remote", "get-url", "--", "origin"],
                GitOutput::ok(format!("{u}\n")),
            ),
            None => g.on(&["remote", "get-url", "--", "origin"], exit(2)),
        };
        g.repo(COMMON, &[(REF, local_sha)]);
        w
    }

    fn merged_pr(number: u64, head_ref_oid: String) -> BranchPrInfo {
        BranchPrInfo {
            number,
            url: format!("https://github.com/o/r/pull/{number}"),
            state: PrState::Merged,
            head_ref_oid,
            merged_at: Some("2026-12-17T10:00:00Z".to_owned()),
            is_cross_repository: Some(false),
            head_repo_owner: Some("o".to_owned()),
        }
    }

    /// P30-TS03: exact `headRefOid` match passes with `merged via PR #<n> (<url>)`;
    /// local ancestor of a locally present `headRefOid` passes; post-merge extra
    /// commit refuses naming both SHAs and the PR URL; open/closed PRs refuse;
    /// offline/`gh` failures keep `BROT504:unmerged` with a hint; `never`, local
    /// merges, and non-GitHub remotes make zero `gh` calls; upstream remote wins
    /// over `origin`.
    #[test]
    fn p30_ts03_deterministic_pr_merge_check_matrix() {
        // 1. Exact `headRefOid` match passes and records the plan note.
        let w = unmerged_world(&sha('a'), None, Some("https://github.com/o/r.git"));
        w.forge_effects
            .add_branch_pr("o/r", "topic", merged_pr(42, sha('a')));
        let c = run_check(&w);
        assert!(c.passes(), "{c:?}");
        assert_eq!(
            c.notes,
            ["merged via PR #42 (https://github.com/o/r/pull/42)"]
        );
        assert_eq!(
            w.forge_effects.calls(),
            [("list-branch-prs".to_owned(), "o/r:topic".to_owned())]
        );

        // 2. Ancestor match (`local_sha` is an ancestor of local `headRefOid`) passes.
        let w = unmerged_world(&sha('a'), None, Some("git@github.com:o/r.git"));
        w.git_run.on(
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{}^{{commit}}", sha('b')),
            ],
            GitOutput::ok(format!("{}\n", sha('b'))),
        );
        w.git_run.on(
            &["merge-base", "--is-ancestor", &sha('a'), &sha('b')],
            exit(0),
        );
        w.forge_effects
            .add_branch_pr("o/r", "topic", merged_pr(77, sha('b')));
        let c = run_check(&w);
        assert!(c.passes(), "{c:?}");
        assert_eq!(
            c.notes,
            ["merged via PR #77 (https://github.com/o/r/pull/77)"]
        );

        // 3. Post-merge extra commit: `local_sha` NOT ancestor of `headRefOid` -> refuses
        //    with `BROT504:unmerged` naming both SHAs and the PR URL.
        let w = unmerged_world(&sha('c'), None, Some("ssh://git@github.com/o/r.git"));
        w.git_run.on(
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{}^{{commit}}", sha('b')),
            ],
            GitOutput::ok(format!("{}\n", sha('b'))),
        );
        w.git_run.on(
            &["merge-base", "--is-ancestor", &sha('c'), &sha('b')],
            exit(1),
        );
        w.forge_effects
            .add_branch_pr("o/r", "topic", merged_pr(42, sha('b')));
        let c = run_check(&w);
        assert_eq!(c.keys(), [RefusalKey::Unmerged]);
        assert!(c.notes.is_empty());
        let msg = &c.refusals[0].message;
        assert!(msg.contains(&sha('c')), "{msg}");
        assert!(msg.contains(&sha('b')), "{msg}");
        assert!(msg.contains("https://github.com/o/r/pull/42"), "{msg}");

        // 4. Merged PR `headRefOid` missing locally -> refuses naming both SHAs and PR URL.
        let w = unmerged_world(&sha('c'), None, Some("https://github.com/o/r"));
        w.git_run.on(
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{}^{{commit}}", sha('d')),
            ],
            exit(1),
        );
        w.forge_effects
            .add_branch_pr("o/r", "topic", merged_pr(42, sha('d')));
        let c = run_check(&w);
        assert_eq!(c.keys(), [RefusalKey::Unmerged]);
        assert!(c.refusals[0].message.contains(&sha('d')));
        assert!(
            c.refusals[0]
                .message
                .contains("https://github.com/o/r/pull/42")
        );

        // 5. Open PR refuses `BROT504:pr-open` (P36 Q2); Closed (unmerged) PR refuses `BROT504:unmerged`.
        for (state, expected_key) in [
            (PrState::Open, RefusalKey::PrOpen),
            (PrState::Closed, RefusalKey::Unmerged),
        ] {
            let w = unmerged_world(&sha('a'), None, Some("https://github.com/o/r.git"));
            w.forge_effects.add_branch_pr(
                "o/r",
                "topic",
                BranchPrInfo {
                    number: 11,
                    url: "https://github.com/o/r/pull/11".to_owned(),
                    state,
                    head_ref_oid: sha('a'),
                    merged_at: None,
                    is_cross_repository: Some(false),
                    head_repo_owner: Some("o".to_owned()),
                },
            );
            let c = run_check(&w);
            assert_eq!(c.keys(), [expected_key], "state={state:?}");
        }

        // 6. Offline / unauthenticated / missing `gh` -> fails SAFE with `BROT504:unmerged` + hint.
        for (failure, expected_hint) in [
            (
                ForgeFailure::Unauthenticated("not logged in".into()),
                "gh auth login",
            ),
            (
                ForgeFailure::Network("error connecting to api.github.com".into()),
                "online",
            ),
            (ForgeFailure::Tool("gh: not found".into()), "verify the PR"),
        ] {
            let w = unmerged_world(&sha('a'), None, Some("https://github.com/o/r.git"));
            w.forge_effects.fail(failure);
            let c = run_check(&w);
            assert_eq!(c.keys(), [RefusalKey::Unmerged]);
            assert!(
                c.refusals[0].message.contains(expected_hint),
                "{}",
                c.refusals[0].message
            );
        }

        // 7. `check-pr-merge = "never"` -> zero `gh` calls and refuses `BROT504:unmerged`.
        let mut w = unmerged_world(&sha('a'), None, Some("https://github.com/o/r.git"));
        w.check_pr_merge = CheckPrMerge::Never;
        w.forge_effects
            .add_branch_pr("o/r", "topic", merged_pr(42, sha('a')));
        let c = run_check(&w);
        assert_eq!(c.keys(), [RefusalKey::Unmerged]);
        assert!(w.forge_effects.calls().is_empty());

        // 8. Locally merged branch -> zero `gh` calls.
        let w = merged_world();
        assert!(run_check(&w).passes());
        assert!(w.forge_effects.calls().is_empty());

        // 9. Non-GitHub remote -> zero `gh` calls.
        let w = unmerged_world(&sha('a'), None, Some("https://gitlab.com/o/r.git"));
        let c = run_check(&w);
        assert_eq!(c.keys(), [RefusalKey::Unmerged]);
        assert!(w.forge_effects.calls().is_empty());

        // 10. Upstream remote takes precedence over `origin`; explicit non-GitHub
        //     upstream does not fall back to GitHub `origin`.
        let w = unmerged_world(
            &sha('a'),
            Some(("upstream", Some("git@github.com:org/upstream-repo.git"))),
            Some("https://github.com/o/r.git"),
        );
        w.forge_effects.add_branch_pr(
            "org/upstream-repo",
            "topic",
            BranchPrInfo {
                number: 88,
                url: "https://github.com/org/upstream-repo/pull/88".to_owned(),
                state: PrState::Merged,
                head_ref_oid: sha('a'),
                merged_at: Some("2026-12-17T10:00:00Z".to_owned()),
                is_cross_repository: Some(false),
                head_repo_owner: Some("org".to_owned()),
            },
        );
        let c = run_check(&w);
        assert!(c.passes(), "{c:?}");
        assert_eq!(
            w.forge_effects.calls(),
            [(
                "list-branch-prs".to_owned(),
                "org/upstream-repo:topic".to_owned()
            )]
        );

        let w = unmerged_world(
            &sha('a'),
            Some(("gitlab", Some("https://gitlab.com/org/repo.git"))),
            Some("https://github.com/o/r.git"),
        );
        let c = run_check(&w);
        assert_eq!(c.keys(), [RefusalKey::Unmerged]);
        assert!(w.forge_effects.calls().is_empty());

        // 11. Reused branch name with multiple merged PRs: matches the PR whose
        //     `headRefOid` matches `local_sha` even if another merged PR does not.
        let w = unmerged_world(&sha('e'), None, Some("https://github.com/o/r.git"));
        w.git_run.on(
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{}^{{commit}}", sha('f')),
            ],
            exit(1),
        );
        w.forge_effects.branch_prs(
            "o/r",
            "topic",
            vec![
                BranchPrInfo {
                    number: 10,
                    url: "https://github.com/o/r/pull/10".to_owned(),
                    state: PrState::Merged,
                    head_ref_oid: sha('e'),
                    merged_at: Some("2026-11-01T10:00:00Z".to_owned()),
                    is_cross_repository: Some(false),
                    head_repo_owner: Some("o".to_owned()),
                },
                BranchPrInfo {
                    number: 50,
                    url: "https://github.com/o/r/pull/50".to_owned(),
                    state: PrState::Merged,
                    head_ref_oid: sha('f'),
                    merged_at: Some("2026-12-17T10:00:00Z".to_owned()),
                    is_cross_repository: Some(false),
                    head_repo_owner: Some("o".to_owned()),
                },
            ],
        );
        let c = run_check(&w);
        assert!(c.passes(), "{c:?}");
        assert_eq!(
            c.notes,
            ["merged via PR #10 (https://github.com/o/r/pull/10)"]
        );
    }

    #[test]
    fn k106_is_default_branch_never_mislabels_checked_out_feature_branch() {
        // 1. Primary HEAD is on `feat/p04-embedded-liquid-runtime`, while `origin/HEAD`
        //    points to `refs/remotes/origin/main`: the feature branch MUST NOT be labeled
        //    default branch (`K106`), while `main` MUST be.
        let w = ContractWorld::default();
        w.git_run.on(
            &[
                "config",
                "--get",
                "branch.feat/p04-embedded-liquid-runtime.remote",
            ],
            GitOutput::ok("origin\n"),
        );
        w.git_run
            .on(&["config", "--get", "branch.main.remote"], exit(1));
        w.git_run.on(
            &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"],
            GitOutput::ok("refs/remotes/origin/main\n"),
        );
        assert_eq!(
            is_default_branch(
                Path::new(COMMON),
                "refs/heads/feat/p04-embedded-liquid-runtime",
                &w.git_run,
            )
            .unwrap(),
            None
        );
        assert!(
            is_default_branch(Path::new(COMMON), "refs/heads/main", &w.git_run)
                .unwrap()
                .is_some()
        );

        // 2. No remote HEAD exists: arbitrary feature/docs branches MUST NOT be labeled
        //    default branch even if checked out on primary HEAD, while `init.defaultBranch`,
        //    `main`, and `master` ARE detected.
        let w2 = ContractWorld::default();
        w2.git_run.on(
            &[
                "config",
                "--get",
                "branch.docs/p37-p34-deferred-followups.remote",
            ],
            exit(1),
        );
        w2.git_run
            .on(&["config", "--get", "branch.trunk.remote"], exit(1));
        w2.git_run
            .on(&["config", "--get", "branch.main.remote"], exit(1));
        w2.git_run
            .on(&["config", "--get", "branch.master.remote"], exit(1));
        w2.git_run
            .on(&["symbolic-ref", "-q", "refs/remotes/origin/HEAD"], exit(1));
        w2.git_run.on(
            &["config", "--get", "init.defaultBranch"],
            GitOutput::ok("trunk\n"),
        );
        assert_eq!(
            is_default_branch(
                Path::new(COMMON),
                "refs/heads/docs/p37-p34-deferred-followups",
                &w2.git_run,
            )
            .unwrap(),
            None
        );
        assert!(
            is_default_branch(Path::new(COMMON), "refs/heads/trunk", &w2.git_run)
                .unwrap()
                .is_some_and(|m| m.contains("init.defaultBranch"))
        );
        assert!(
            is_default_branch(Path::new(COMMON), "refs/heads/main", &w2.git_run)
                .unwrap()
                .is_some()
        );
        assert!(
            is_default_branch(Path::new(COMMON), "refs/heads/master", &w2.git_run)
                .unwrap()
                .is_some()
        );
    }
}
