//! `check` and `plan_clean` of a remote `branch` (design §6.2; P05 print-only
//! fallback, extended in P31 with PR-aware `backup-ref` and `hard` deletion,
//! default-branch hard stop, already-absent `MarkOnly`, and `object restore`).
//! Lane C1.

use std::path::{Path, PathBuf};

use super::branch::{is_symbolic, parse_github_slug, tip};
use super::{call, completeness, refs};
use crate::clean::model::{
    BackupRef, CleanPlan, Effect, EndOfLifeProof, GitFootprint, PlanLists, Refusal, RefusalKey,
    TypeCheck,
};
use crate::config::{CheckPrMerge, DeleteMode, SweepConfig};
use crate::error::{BrotError, ErrorCode};
use crate::model::ObjectId;
use crate::ports::{
    BranchPrInfo, BranchProtection, ForgeEffects, ForgeFailure, GitCall, GitClass, GitEnd,
    GitOutput, GitRunPort, PrState,
};
use crate::types::{CheckPorts, Locator, ObjectView, PlanPorts};

// Why a paste line is not printed. Every paste line of this plan is
// quoted as `run:` is, by `cloud::display_command`, and withheld by the
// same rule (design §11; P06 review m1).
use crate::cloud::WITHHELD;

/// The remote branch an object names.
struct RemoteBranch {
    common_dir: PathBuf,
    remote: String,
    name: String,
    url: String,
}

impl RemoteBranch {
    fn of(obj: &ObjectView<'_>) -> Result<Self, BrotError> {
        Self::of_locator(obj.locator)
    }

    fn of_locator(locator: &Locator) -> Result<Self, BrotError> {
        let field = |k: &str| locator.fields.get(k).cloned();
        let bad = || {
            BrotError::new(
                ErrorCode::Unexpected,
                format!("{} is not a remote branch locator", locator.display()),
            )
        };
        let name = field("ref")
            .as_deref()
            .and_then(|r| r.strip_prefix("refs/heads/"))
            .filter(|n| !n.is_empty())
            .ok_or_else(bad)?
            .to_owned();
        Ok(Self {
            common_dir: PathBuf::from(field("repo").ok_or_else(bad)?),
            remote: field("remote").filter(|r| !r.is_empty()).ok_or_else(bad)?,
            name,
            url: field("url").unwrap_or_default(),
        })
    }

    fn full_ref(&self) -> String {
        format!("refs/heads/{}", self.name)
    }

    fn tracking(&self) -> String {
        format!("refs/remotes/{}/{}", self.remote, self.name)
    }

    fn remote_head_tracking(&self) -> String {
        format!("refs/remotes/{}/HEAD", self.remote)
    }

    fn github_slug(&self) -> Option<String> {
        parse_github_slug(&self.url)
    }

    /// The hint for a missing tracking ref: the fetch that creates it, on
    /// a paste line quoted by `cloud::display_command`, or `mark-cleaned`
    /// when the remote has no such branch.
    fn fetch_hint(&self, id: ObjectId) -> String {
        format!(
            "run: {fetch}; if the remote has no such branch, it is already deleted there: \
             run brot object mark-cleaned {id}",
            fetch = crate::cloud::display_command(&[
                "git".to_owned(),
                "-C".to_owned(),
                self.common_dir.display().to_string(),
                "fetch".to_owned(),
                self.remote.clone(),
                format!(
                    "refs/heads/{n}:refs/remotes/{r}/{n}",
                    n = self.name,
                    r = self.remote
                ),
            ])
            .unwrap_or_else(|| format!("git fetch of the branch from its remote ({WITHHELD})")),
        )
    }
}

/// Whether `locator` names a remote branch whose stored remote URL targets
/// `github.com` (`P31`).
#[must_use]
pub(crate) fn is_github_remote(locator: &Locator) -> bool {
    locator
        .fields
        .get("url")
        .is_some_and(|u| parse_github_slug(u).is_some())
}

/// The effective remote-branch delete mode for `locator`: explicit `BackupRef`,
/// `Hard`, or `Print` if provided, otherwise `BackupRef` for GitHub remotes and
/// `Print` for non-GitHub remotes (`P31`).
#[must_use]
pub(crate) fn effective_mode(locator: &Locator, mode: Option<DeleteMode>) -> DeleteMode {
    match mode {
        Some(m @ (DeleteMode::BackupRef | DeleteMode::Hard | DeleteMode::Print)) => m,
        _ => {
            if is_github_remote(locator) {
                DeleteMode::BackupRef
            } else {
                DeleteMode::Print
            }
        }
    }
}

/// The hint for a remote branch whose tracking ref is missing (stage 2b
/// and stage 5 give the same one; P14 loose end 2); `None` for any other
/// locator.
#[must_use]
pub fn missing_tracking_hint(locator: &Locator, id: ObjectId) -> Option<String> {
    RemoteBranch::of_locator(locator)
        .ok()
        .map(|b| b.fetch_hint(id))
}

/// What `git ls-remote --symref -- <remote> HEAD <full_ref>` returned (`P31`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct RemoteProbe {
    /// Target of remote `HEAD` symref (e.g. `refs/heads/main`), if advertised.
    pub default_branch: Option<String>,
    /// Target if `full_ref` is itself a symbolic ref on the remote.
    pub target_symref: Option<String>,
    /// Exact commit OID of `full_ref` on the remote, or `None` when absent.
    pub sha: Option<String>,
}

/// Classify a failed network-facing `git` call (`ls-remote`, `fetch`, `push`):
/// timeouts and transport/network/auth errors map to `BROT102`, other git
/// failures to `BROT103`.
#[must_use]
pub(crate) fn classify_remote_git_error(call: &GitCall<'_>, out: &GitOutput) -> BrotError {
    let base = call::failure(call, out);
    if out.end == GitEnd::TimedOut {
        return BrotError::new(ErrorCode::Transport, base.message);
    }
    let lower = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
    const TRANSPORT_HINTS: [&str; 14] = [
        "could not resolve host",
        "unable to access",
        "could not read from remote repository",
        "connection refused",
        "connection reset",
        "timed out",
        "network is unreachable",
        "no route to host",
        "permission denied",
        "authentication failed",
        "repository not found",
        "ssl",
        "tls",
        "ssh:",
    ];
    if TRANSPORT_HINTS.iter().any(|h| lower.contains(h)) {
        BrotError::new(ErrorCode::Transport, base.message)
    } else {
        base
    }
}

/// Parse `git ls-remote --symref` output for `HEAD` and `full_ref`.
fn parse_ls_remote(stdout: &str, full_ref: &str) -> Result<RemoteProbe, BrotError> {
    let mut probe = RemoteProbe::default();
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let Some((lhs, rhs)) = line.split_once('\t') else {
            continue;
        };
        if let Some(target) = lhs.strip_prefix("ref: ") {
            let target = target.trim();
            if rhs == "HEAD" && !target.is_empty() {
                probe.default_branch = Some(target.to_owned());
            } else if rhs == full_ref && !target.is_empty() {
                probe.target_symref = Some(target.to_owned());
            }
        } else if rhs == full_ref {
            let oid = lhs.trim();
            if !call::is_object_name(oid) {
                return Err(BrotError::new(
                    ErrorCode::ExternalTool,
                    format!("git ls-remote printed {oid:?} for {full_ref}, not an object name"),
                ));
            }
            probe.sha = Some(oid.to_owned());
        }
    }
    Ok(probe)
}

/// Resolve `git remote get-url -- <remote>`, verify that its credential-stripped
/// URL matches `expected_url` (when non-empty), and return the exact raw URL so
/// subsequent `git ls-remote` probes target the validated URL rather than the
/// mutable remote name. Never log or report the returned raw URL directly.
pub(crate) fn resolve_verified_remote_url(
    common_dir: &Path,
    remote: &str,
    expected_url: &str,
    git: &dyn GitRunPort,
) -> Result<String, BrotError> {
    let args = ["remote", "get-url", "--", remote];
    let c = call::plain(common_dir, GitClass::Read, &args);
    let out = git.run(&c).map_err(|e| call::start_error(&c, &e))?;
    if !out.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.to_ascii_lowercase().contains("no such remote") {
            return Err(BrotError::new(
                ErrorCode::TargetMoved,
                format!(
                    "remote {remote} no longer exists in {}; expected {expected_url}",
                    common_dir.display()
                ),
            ));
        }
        return Err(call::failure(&c, &out));
    }
    let actual_raw = String::from_utf8(out.stdout).map_err(|_| {
        BrotError::new(
            ErrorCode::ExternalTool,
            format!("git remote get-url {remote} printed output that is not UTF-8"),
        )
    })?;
    let trimmed = actual_raw.trim();
    if !expected_url.is_empty() {
        let actual = crate::types::strip_credentials(trimmed);
        if actual != expected_url {
            return Err(BrotError::new(
                ErrorCode::TargetMoved,
                format!(
                    "remote {remote} now points to {actual}, not {expected_url}; refusing to act on \
                     a different remote"
                ),
            ));
        }
    }
    Ok(trimmed.to_owned())
}

/// Verify `git remote get-url --push --all -- <remote>`: must yield exactly
/// one push URL whose credential-stripped value matches `expected_url` (`P36`
/// Rung 4 hardening #5). Multi-pushurl remotes and drifted push URLs are
/// refused with `BROT507`.
pub(crate) fn verify_push_url(
    common_dir: &Path,
    remote: &str,
    expected_url: &str,
    git: &dyn GitRunPort,
) -> Result<(), BrotError> {
    let args = ["remote", "get-url", "--push", "--all", "--", remote];
    let c = call::plain(common_dir, GitClass::Read, &args);
    let out = git.run(&c).map_err(|e| call::start_error(&c, &e))?;
    if !out.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.to_ascii_lowercase().contains("no such remote") {
            return Err(BrotError::new(
                ErrorCode::TargetMoved,
                format!(
                    "remote {remote} no longer exists in {}; expected {expected_url}",
                    common_dir.display()
                ),
            ));
        }
        return Err(call::failure(&c, &out));
    }
    let raw = String::from_utf8(out.stdout).map_err(|_| {
        BrotError::new(
            ErrorCode::ExternalTool,
            format!("git remote get-url --push --all {remote} printed non-UTF-8 output"),
        )
    })?;
    let urls: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if urls.len() != 1 {
        return Err(BrotError::new(
            ErrorCode::TargetMoved,
            format!(
                "remote {remote} has {} push URL(s); refusing remote-branch deletion on \
                 multi-pushurl or empty-pushurl remote",
                urls.len()
            ),
        ));
    }
    if !expected_url.is_empty() {
        let actual = crate::types::strip_credentials(urls[0]);
        if actual != expected_url {
            return Err(BrotError::new(
                ErrorCode::TargetMoved,
                format!(
                    "remote {remote} pushurl points to {actual}, not {expected_url}; refusing to \
                     push to a different destination"
                ),
            ));
        }
    }
    Ok(())
}

/// Run a single non-interactive `git fetch --no-prune --no-tags --no-write-fetch-head`
/// in `common_dir`, strictly updating `refs/remotes/*` only (never writing
/// `refs/tags/*`, `FETCH_HEAD`, or any local `refs/heads/*` branch even if a
/// custom `remote.<name>.fetch` refspec maps outside `refs/remotes/`; `P36`
/// `brot sweep --fetch`).
///
/// # Errors
/// `BROT102` on transport/timeout failure, `BROT103` on other git errors.
pub(crate) fn fetch_no_prune(common_dir: &Path, git: &dyn GitRunPort) -> Result<(), BrotError> {
    // Identify target remote (`origin` if configured, else single remote).
    let rem_c = call::plain(common_dir, GitClass::Read, &["remote"]);
    let rem_out = call::finished(git, &rem_c)?;
    let remotes: Vec<String> = if rem_out.success() {
        String::from_utf8_lossy(&rem_out.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    } else {
        Vec::new()
    };
    let target_remote = if remotes.iter().any(|r| r == "origin") {
        Some("origin".to_owned())
    } else if remotes.len() == 1 {
        remotes.into_iter().next()
    } else {
        None
    };

    // Inspect configured `remote.<name>.fetch` refspecs: if every configured
    // refspec writes strictly under `refs/remotes/`, preserve them (keeping
    // single-branch / partial mappings intact); if any refspec targets outside
    // `refs/remotes/` (for example `refs/heads/*`), override with an explicit
    // remote-tracking refspec so local branches can never move.
    let explicit_refspec = if let Some(ref remote) = target_remote {
        let key = format!("remote.{remote}.fetch");
        let cfg_args = ["config", "--get-all", "--", &key];
        let cfg_c = call::plain(common_dir, GitClass::Read, &cfg_args);
        let cfg_out = call::finished(git, &cfg_c)?;
        let unsafe_dest = cfg_out.success()
            && String::from_utf8_lossy(&cfg_out.stdout)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .any(|spec| {
                    let dst = spec.split_once(':').map_or("", |(_, d)| d);
                    !dst.starts_with("refs/remotes/")
                });
        unsafe_dest.then(|| format!("+refs/heads/*:refs/remotes/{remote}/*"))
    } else {
        None
    };

    let mut args: Vec<&str> = vec!["fetch", "--no-prune", "--no-tags", "--no-write-fetch-head"];
    if let (Some(remote), Some(refspec)) = (target_remote.as_deref(), explicit_refspec.as_deref()) {
        // `--refmap=` disables configured `remote.<r>.fetch` opportunistic ref
        // updates so only the explicit `refs/remotes/<r>/*` refspec applies.
        args.push("--refmap=");
        args.push("--");
        args.push(remote);
        args.push(refspec);
    } else if let Some(remote) = target_remote.as_deref() {
        args.push("--");
        args.push(remote);
    }
    let c = call::plain(common_dir, GitClass::Write, &args);
    let out = git.run(&c).map_err(|e| call::start_error(&c, &e))?;
    if !out.success() {
        return Err(classify_remote_git_error(&c, &out));
    }
    Ok(())
}

/// Rung 4 additional safety check results for live remote-branch deletion
/// (`P36` Q2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Rung4Audit {
    /// Matched protected-branch glob (`K107`), if any.
    pub protected_glob: Option<String>,
    /// Number of same-repo merged PRs ever associated with this branch name (`K205`: `> 1` blocks).
    pub same_repo_merged_pr_count: usize,
    /// Open stacked PRs targeting this branch as base (`K204`).
    pub stacked_open_prs: Result<Vec<BranchPrInfo>, ForgeFailure>,
    /// GitHub branch protection / repository ruleset verdict (`K206`).
    pub branch_protection: Result<BranchProtection, ForgeFailure>,
}

/// Evaluate Rung 4 long-lived and stacked-PR guards for a live remote branch
/// on GitHub (`P36` Q2).
pub(crate) fn audit_rung4_guards(
    slug: &str,
    branch_name: &str,
    same_repo_prs: &[BranchPrInfo],
    sweep_cfg: &SweepConfig,
    forge: &dyn ForgeEffects,
) -> Rung4Audit {
    let protected_glob = sweep_cfg
        .matched_protected_glob(branch_name)
        .map(str::to_owned);
    let same_repo_merged_pr_count = same_repo_prs
        .iter()
        .filter(|p| p.state == PrState::Merged)
        .count();
    let stacked_open_prs = forge.open_prs_by_base(slug, branch_name);
    let branch_protection = forge.branch_protection(slug, branch_name);
    Rung4Audit {
        protected_glob,
        same_repo_merged_pr_count,
        stacked_open_prs,
        branch_protection,
    }
}

/// Verify that `git remote get-url -- <remote>` and its push URL still match
/// the stored credential-stripped locator URL before touching the network
/// (`P31`, `P36`). Refuses with `BROT507` if the remote was removed, repointed,
/// or configured with multiple push URLs.
pub(crate) fn verify_remote_url(
    common_dir: &Path,
    remote: &str,
    expected_url: &str,
    git: &dyn GitRunPort,
) -> Result<(), BrotError> {
    if expected_url.is_empty() {
        return Ok(());
    }
    resolve_verified_remote_url(common_dir, remote, expected_url, git)?;
    verify_push_url(common_dir, remote, expected_url, git)
}

/// Probe remote `HEAD` symref and `full_ref` in one `git ls-remote --symref` call.
pub(crate) fn probe_remote(
    common_dir: &Path,
    remote: &str,
    full_ref: &str,
    git: &dyn GitRunPort,
) -> Result<RemoteProbe, BrotError> {
    let args = ["ls-remote", "--symref", "--", remote, "HEAD", full_ref];
    let c = call::plain(common_dir, GitClass::Read, &args);
    let out = git.run(&c).map_err(|e| call::start_error(&c, &e))?;
    if !out.success() {
        return Err(classify_remote_git_error(&c, &out));
    }
    let text = String::from_utf8(out.stdout).map_err(|_| {
        BrotError::new(
            ErrorCode::ExternalTool,
            format!("git ls-remote {remote} printed output that is not UTF-8"),
        )
    })?;
    parse_ls_remote(&text, full_ref)
}

/// Probe only whether `full_ref` exists on `remote` (`git ls-remote --heads`),
/// returning its exact OID or `None` when absent. Used by crash recovery,
/// restore pre-checks, and lease-rejection reporting (`P31`).
pub(crate) fn probe_remote_ref(
    common_dir: &Path,
    remote: &str,
    full_ref: &str,
    git: &dyn GitRunPort,
) -> Result<Option<String>, BrotError> {
    let args = ["ls-remote", "--heads", "--", remote, full_ref];
    let c = call::plain(common_dir, GitClass::Read, &args);
    let out = git.run(&c).map_err(|e| call::start_error(&c, &e))?;
    if !out.success() {
        return Err(classify_remote_git_error(&c, &out));
    }
    let text = String::from_utf8(out.stdout).map_err(|_| {
        BrotError::new(
            ErrorCode::ExternalTool,
            format!("git ls-remote {remote} printed output that is not UTF-8"),
        )
    })?;
    Ok(parse_ls_remote(&text, full_ref)?.sha)
}

/// Evaluate GitHub PRs associated with `b` at exact remote commit `sha` (`P31`, `P36`).
/// Cross-repository fork PRs are filtered out using `slug`.
fn classify_remote_prs(
    b: &RemoteBranch,
    slug: &str,
    sha: &str,
    prs: Vec<BranchPrInfo>,
) -> TypeCheck {
    let full_ref = b.full_ref();
    let prs: Vec<BranchPrInfo> = prs.into_iter().filter(|p| p.is_same_repo(slug)).collect();

    // 1. Any open PR always blocks deletion (`BROT504:pr-open`), even if an
    //    older PR with the same branch name was merged previously.
    let mut open: Vec<BranchPrInfo> = prs
        .iter()
        .filter(|p| p.state == PrState::Open)
        .cloned()
        .collect();
    open.sort_by_key(|a| std::cmp::Reverse(a.number));
    if let Some(pr) = open.first() {
        return TypeCheck {
            refusals: vec![Refusal {
                key: RefusalKey::PrOpen,
                message: format!(
                    "{full_ref} at {sha} on remote {} has open PR #{} ({}); close or merge the \
                     PR first, or override to delete the remote branch anyway",
                    b.remote, pr.number, pr.url
                ),
                evidence: vec![
                    sha.to_owned(),
                    format!("PR #{} ({}) state=open", pr.number, pr.url),
                ],
            }],
            ..TypeCheck::default()
        };
    }

    // 2. Merged PR whose `head_ref_oid` matches exact remote SHA `sha`: pass!
    let mut merged: Vec<BranchPrInfo> = prs
        .iter()
        .filter(|p| p.state == PrState::Merged)
        .cloned()
        .collect();
    merged.sort_by(|a, b| {
        b.merged_at
            .cmp(&a.merged_at)
            .then_with(|| b.number.cmp(&a.number))
    });
    for pr in &merged {
        let pr_sha = pr.head_ref_oid.to_ascii_lowercase();
        if call::is_object_name(&pr_sha) && pr_sha == sha {
            return TypeCheck {
                refusals: Vec::new(),
                stale_entry: false,
                notes: vec![format!("merged via PR #{} ({})", pr.number, pr.url)],
                proof: Some(EndOfLifeProof::MergedPr {
                    number: pr.number,
                    url: pr.url.clone(),
                    head_ref_oid: pr.head_ref_oid.clone(),
                    tip_sha: sha.to_owned(),
                    exact_sha_match: true,
                }),
                forge_unknown: None,
                rate_limited: false,
            };
        }
    }

    // 3. Closed (unmerged) PRs: check whether a closed PR matches `sha`, or is
    //    the newest PR (no newer merged PR supersedes it).
    let mut closed: Vec<BranchPrInfo> = prs
        .into_iter()
        .filter(|p| p.state == PrState::Closed)
        .collect();
    closed.sort_by_key(|a| std::cmp::Reverse(a.number));
    let newest_merged_num = merged.first().map(|p| p.number);
    let matching_closed = closed
        .iter()
        .find(|p| p.head_ref_oid.eq_ignore_ascii_case(sha))
        .or_else(|| {
            closed
                .first()
                .filter(|c| newest_merged_num.is_none_or(|m| c.number > m))
        });
    if let Some(pr) = matching_closed {
        return TypeCheck {
            refusals: vec![Refusal {
                key: RefusalKey::PrClosedUnmerged,
                message: format!(
                    "{full_ref} at {sha} on remote {} is associated with closed unmerged PR #{} \
                     ({}); override to delete unmerged remote work",
                    b.remote, pr.number, pr.url
                ),
                evidence: vec![
                    sha.to_owned(),
                    format!("PR #{} ({}) state=closed", pr.number, pr.url),
                ],
            }],
            ..TypeCheck::default()
        };
    }

    // 4. Merged PR existed for the branch name, but remote SHA `sha` does not
    //    match `pr.head_ref_oid` (e.g. commits were pushed after merge).
    if let Some(pr) = merged.first() {
        let pr_sha = if pr.head_ref_oid.is_empty() {
            "<unknown>"
        } else {
            pr.head_ref_oid.as_str()
        };
        return TypeCheck {
            refusals: vec![Refusal {
                key: RefusalKey::Unmerged,
                message: format!(
                    "{full_ref} at {sha} on remote {} does not match merged PR #{} ({}) head \
                     {pr_sha}; commits may have been pushed after merge",
                    b.remote, pr.number, pr.url
                ),
                evidence: vec![
                    sha.to_owned(),
                    format!("PR #{} ({}) head {pr_sha}", pr.number, pr.url),
                ],
            }],
            ..TypeCheck::default()
        };
    }

    // 5. No PR found for this branch name: fail safe.
    TypeCheck {
        refusals: vec![Refusal {
            key: RefusalKey::Unmerged,
            message: format!(
                "{full_ref} at {sha} on remote {} has no associated GitHub PR; verify before \
                 deleting, use --mode print, or pass --override BROT504:unmerged",
                b.remote
            ),
            evidence: vec![sha.to_owned()],
        }],
        ..TypeCheck::default()
    }
}

/// Type check for a remote branch:
/// - In `print` mode: local only (no network), verifying the tracking ref is
///   not symbolic.
/// - In `backup-ref` / `hard` mode: hard-refuses the default branch
///   (`BROT504:default-branch`, never overridable), probes `ls-remote --symref`,
///   passes (`low` risk) when already absent or when a merged GitHub PR matches
///   exact remote SHA `S`, and refuses `BROT504:pr-open`,
///   `BROT504:pr-closed-unmerged`, or `BROT504:unmerged` otherwise.
///
/// # Errors
/// `BROT102` on git remote transport failure; `BROT103` when git fails.
pub fn check(obj: &ObjectView<'_>, ports: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
    let b = RemoteBranch::of(obj)?;
    let tracking = b.tracking();
    if let Some(target) = is_symbolic(&b.common_dir, &tracking, ports.git)? {
        return Ok(TypeCheck {
            refusals: vec![Refusal {
                key: RefusalKey::SymbolicRef,
                message: format!(
                    "the tracking ref {tracking} is a symbolic ref to {target}; brot refuses \
                     to clean a symbolic remote branch"
                ),
                evidence: vec![target],
            }],
            ..TypeCheck::default()
        });
    }

    let mode = effective_mode(obj.locator, ports.delete_mode);
    if mode == DeleteMode::Print {
        return Ok(TypeCheck::pass());
    }

    let full_ref = b.full_ref();
    verify_remote_url(&b.common_dir, &b.remote, &b.url, ports.git)?;
    // Local default-branch hard stop before touching the network.
    let remote_head = b.remote_head_tracking();
    if let Some(target) = is_symbolic(&b.common_dir, &remote_head, ports.git)?
        && target == tracking
    {
        return Ok(TypeCheck {
            refusals: vec![Refusal {
                key: RefusalKey::DefaultBranch,
                message: format!(
                    "cannot delete default branch {full_ref} on remote {} ({remote_head} -> \
                     {target})",
                    b.remote
                ),
                evidence: vec![format!("{remote_head} -> {target}")],
            }],
            ..TypeCheck::default()
        });
    }

    // Remote default-branch hard stop + exact remote SHA probe.
    let probe = probe_remote(&b.common_dir, &b.remote, &full_ref, ports.git)?;
    if probe.default_branch.as_deref() == Some(full_ref.as_str()) {
        return Ok(TypeCheck {
            refusals: vec![Refusal {
                key: RefusalKey::DefaultBranch,
                message: format!(
                    "cannot delete default branch {full_ref} on remote {} (remote HEAD -> \
                     {full_ref})",
                    b.remote
                ),
                evidence: vec![format!("HEAD -> {full_ref}")],
            }],
            ..TypeCheck::default()
        });
    }
    if let Some(sym) = probe.target_symref {
        return Ok(TypeCheck {
            refusals: vec![Refusal {
                key: RefusalKey::SymbolicRef,
                message: format!(
                    "{full_ref} on remote {} is a symbolic ref to {sym}; brot deletes only a \
                     branch itself",
                    b.remote
                ),
                evidence: vec![sym],
            }],
            ..TypeCheck::default()
        });
    }

    let Some(sha) = probe.sha else {
        return Ok(TypeCheck {
            refusals: Vec::new(),
            stale_entry: false,
            notes: vec![format!(
                "{full_ref} is already absent on remote {}; will mark cleaned",
                b.remote
            )],
            proof: Some(EndOfLifeProof::RemoteAbsent),
            forge_unknown: None,
            rate_limited: false,
        });
    };

    // In `backup-ref` mode the local repo must hold its own complete history so
    // the fetched backup ref can actually restore the deleted remote branch.
    if mode == DeleteMode::BackupRef
        && let Some(r) = completeness::check(&b.common_dir, &[], ports)?
    {
        return Ok(TypeCheck {
            refusals: vec![r],
            ..TypeCheck::default()
        });
    }

    let Some(slug) = b.github_slug() else {
        return Ok(TypeCheck {
            refusals: vec![Refusal {
                key: RefusalKey::Unmerged,
                message: format!(
                    "{full_ref} at {sha} on non-GitHub remote {} cannot be verified against a \
                     merged PR; use --mode print or pass --override BROT504:unmerged",
                    b.remote
                ),
                evidence: vec![sha],
            }],
            ..TypeCheck::default()
        });
    };

    if ports.check_pr_merge == CheckPrMerge::Never {
        return Ok(TypeCheck {
            refusals: vec![Refusal {
                key: RefusalKey::Unmerged,
                message: format!(
                    "{full_ref} at {sha} on remote {}: GitHub PR check is disabled \
                     (clean.check-pr-merge = never); use --mode print or pass --override \
                     BROT504:unmerged",
                    b.remote
                ),
                evidence: vec![sha],
            }],
            ..TypeCheck::default()
        });
    }

    match ports.forge.prs_for_branch(&slug, &b.name) {
        Ok(prs) => Ok(classify_remote_prs(&b, &slug, &sha, prs)),
        Err(failure) => {
            let rate_limited = failure.is_rate_limited();
            let detail = failure.message().to_owned();
            let hint = match &failure {
                ForgeFailure::Unauthenticated(m) => format!(
                    "GitHub PR check skipped ({m}); run 'gh auth login', use --mode print, or \
                     pass --override BROT504:unmerged"
                ),
                ForgeFailure::RateLimited(m) => format!(
                    "GitHub PR check rate-limited ({m}); retry later, use --mode print, or \
                     pass --override BROT504:unmerged"
                ),
                ForgeFailure::Network(m) => format!(
                    "GitHub PR check unavailable ({m}); retry when online, use --mode print, or \
                     pass --override BROT504:unmerged"
                ),
                ForgeFailure::Tool(m) => format!(
                    "GitHub PR check failed ({m}); verify the PR, use --mode print, or pass \
                     --override BROT504:unmerged"
                ),
            };
            Ok(TypeCheck {
                refusals: vec![Refusal {
                    key: RefusalKey::Unmerged,
                    message: format!("{full_ref} at {sha} on remote {}: {hint}", b.remote),
                    evidence: vec![sha],
                }],
                stale_entry: false,
                notes: Vec::new(),
                proof: None,
                forge_unknown: Some(detail),
                rate_limited,
            })
        }
    }
}

/// Plan remote-branch cleanup using the locator's default mode (`backup-ref`
/// for GitHub remotes, `print` for non-GitHub remotes).
///
/// # Errors
/// `BROT502` in `print` mode when the tracking ref is absent; `BROT102`/`BROT103`
/// when git fails.
pub fn plan_clean(obj: &ObjectView<'_>, ports: &PlanPorts<'_>) -> Result<CleanPlan, BrotError> {
    let mode = effective_mode(obj.locator, ports.check.delete_mode);
    plan_clean_with_mode(obj, mode, ports)
}

/// Plan remote-branch cleanup for a specific [`DeleteMode`] (`backup-ref`,
/// `print`, or `hard`; any non-remote-branch mode falls back to the locator's
/// default mode).
///
/// # Errors
/// `BROT502` in `print` mode when the tracking ref is absent; `BROT102`/`BROT103`
/// when git fails.
pub fn plan_clean_with_mode(
    obj: &ObjectView<'_>,
    mode: DeleteMode,
    ports: &PlanPorts<'_>,
) -> Result<CleanPlan, BrotError> {
    let b = RemoteBranch::of(obj)?;
    let mode = effective_mode(obj.locator, Some(mode));
    if mode == DeleteMode::Print {
        return plan_print(obj, &b, ports);
    }

    let git = ports.check.git;
    let full_ref = b.full_ref();
    let tracking = b.tracking();
    verify_remote_url(&b.common_dir, &b.remote, &b.url, git)?;
    let probe = probe_remote(&b.common_dir, &b.remote, &full_ref, git)?;
    let Some(sha) = probe.sha else {
        // Already absent on the remote: mark cleaned (`low` risk) and prune any
        // stale local tracking ref best effort.
        if let Some(tracking_sha) = tip(&b.common_dir, &tracking, git)? {
            return Ok(CleanPlan {
                effects: vec![
                    Effect::MarkOnly,
                    Effect::GitTrackingRefPrune {
                        common_dir: b.common_dir.clone(),
                        tracking_ref: tracking.clone(),
                        sha: tracking_sha,
                    },
                ],
                roots: Vec::new(),
                captures: Vec::new(),
                git: Some(GitFootprint {
                    common_dir: b.common_dir,
                    refs: vec![tracking],
                    worktree_dir: None,
                    admin_entry: None,
                    config_sections: Vec::new(),
                }),
                backup_refs: Vec::new(),
                lists: PlanLists::default(),
                mode: Some(mode),
                ignored_exact: None,
            });
        }
        return Ok(CleanPlan {
            effects: vec![Effect::MarkOnly],
            mode: Some(mode),
            ..CleanPlan::default()
        });
    };

    if mode == DeleteMode::Hard {
        return Ok(CleanPlan {
            effects: vec![Effect::GitBranchDeleteRemote {
                common_dir: b.common_dir.clone(),
                remote: b.remote.clone(),
                branch_ref: full_ref.clone(),
                sha,
                backup_ref: None,
                tracking_ref: tracking.clone(),
            }],
            roots: Vec::new(),
            captures: Vec::new(),
            git: Some(GitFootprint {
                common_dir: b.common_dir,
                refs: vec![full_ref, tracking],
                worktree_dir: None,
                admin_entry: None,
                config_sections: Vec::new(),
            }),
            backup_refs: Vec::new(),
            lists: PlanLists::default(),
            mode: Some(DeleteMode::Hard),
            ignored_exact: None,
        });
    }

    let backup = refs::next_backup_ref(&b.common_dir, obj.id, git)?;
    let restore = format!("brot object restore {}", obj.id);
    Ok(CleanPlan {
        effects: vec![Effect::GitBranchDeleteRemote {
            common_dir: b.common_dir.clone(),
            remote: b.remote.clone(),
            branch_ref: full_ref.clone(),
            sha: sha.clone(),
            backup_ref: Some(backup.clone()),
            tracking_ref: tracking.clone(),
        }],
        roots: Vec::new(),
        captures: Vec::new(),
        git: Some(GitFootprint {
            common_dir: b.common_dir,
            refs: vec![backup.clone(), full_ref.clone(), tracking],
            worktree_dir: None,
            admin_entry: None,
            config_sections: Vec::new(),
        }),
        backup_refs: vec![BackupRef {
            name: backup,
            target: sha,
            source_ref: Some(full_ref),
        }],
        lists: PlanLists {
            restore_command: Some(restore),
            ..PlanLists::default()
        },
        mode: Some(DeleteMode::BackupRef),
        ignored_exact: None,
    })
}

/// `PrintCommand` with the leased push, its SHA read from the tracking ref
/// now (stage 5). No claim, no backup ref, no status change.
fn plan_print(
    obj: &ObjectView<'_>,
    b: &RemoteBranch,
    ports: &PlanPorts<'_>,
) -> Result<CleanPlan, BrotError> {
    let tracking = b.tracking();
    let Some(sha) = tip(&b.common_dir, &tracking, ports.check.git)? else {
        return Err(BrotError::new(
            ErrorCode::StaleStatus,
            format!(
                "{} has no tracking ref {tracking}, so brot cannot print a leased push",
                obj.id
            ),
        )
        .with_hint(b.fetch_hint(obj.id)));
    };
    let argv = vec![
        "git".to_owned(),
        "push".to_owned(),
        format!("--force-with-lease=refs/heads/{}:{sha}", b.name),
        b.remote.clone(),
        format!(":refs/heads/{}", b.name),
    ];
    let repo = b.common_dir.display().to_string();
    let drop_tracking = crate::cloud::display_command(&[
        "git".to_owned(),
        "-C".to_owned(),
        repo.clone(),
        "update-ref".to_owned(),
        "-d".to_owned(),
        tracking,
        sha,
    ])
    .unwrap_or_else(|| format!("git update-ref -d of the tracking ref ({WITHHELD})"));
    let quoted = crate::cloud::display_command(std::slice::from_ref(&repo)).unwrap_or_else(|| {
        "the repository brot registered (its path cannot be shown on one line)".to_owned()
    });
    let then = format!(
        "brot object mark-cleaned {id}\n\
         brot writes no backup ref for a remote branch and keeps nothing of its commits. \
         Run the push in {quoted}. In a --single-branch clone the tracking ref stays after \
         the push; remove it with: {drop_tracking}",
        id = obj.id,
    );
    Ok(CleanPlan {
        effects: vec![Effect::PrintCommand { argv, then }],
        mode: Some(DeleteMode::Print),
        ..CleanPlan::default()
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::fakes::RecordingHost;
    use crate::model::{ObjectId, Status};
    use crate::ports::{BranchPrInfo, ForgeFailure, GitEnd, GitOutput, PrState};
    use crate::types::contract::ContractWorld;
    use crate::types::{ExecCx, Locator};

    fn sha(c: char) -> String {
        c.to_string().repeat(40)
    }

    fn locator() -> Locator {
        Locator {
            type_key: "branch",
            subtype: None,
            key: "branch:/r/.git#refs/heads/fix@origin=https://example.invalid/o/r".to_owned(),
            fields: BTreeMap::from([
                ("repo".to_owned(), "/r/.git".to_owned()),
                ("ref".to_owned(), "refs/heads/fix".to_owned()),
                ("remote".to_owned(), "origin".to_owned()),
                ("url".to_owned(), "https://example.invalid/o/r".to_owned()),
            ]),
        }
    }

    fn github_locator(name: &str) -> Locator {
        Locator {
            type_key: "branch",
            subtype: None,
            key: format!("branch:/r/.git#refs/heads/{name}@origin=https://github.com/o/r.git"),
            fields: BTreeMap::from([
                ("repo".to_owned(), "/r/.git".to_owned()),
                ("ref".to_owned(), format!("refs/heads/{name}")),
                ("remote".to_owned(), "origin".to_owned()),
                ("url".to_owned(), "https://github.com/o/r.git".to_owned()),
            ]),
        }
    }

    fn view(loc: &Locator) -> ObjectView<'_> {
        ObjectView {
            id: ObjectId(14),
            locator: loc,
            stored: Status::Active,
            commands: &crate::model::ObjectCommands::NONE,
        }
    }

    fn exit1() -> GitOutput {
        GitOutput {
            end: GitEnd::Exit(1),
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }

    fn gh_world(branch: &str, ls_remote_stdout: &str) -> ContractWorld {
        let w = ContractWorld::default();
        w.fs.dir("/r/.git/objects");
        w.git_run.on(
            &["remote", "get-url", "--push", "--all", "--", "origin"],
            GitOutput::ok("https://github.com/o/r.git\n"),
        );
        w.git_run.on(
            &["remote", "get-url", "--", "origin"],
            GitOutput::ok("https://github.com/o/r.git\n"),
        );
        w.git_run
            .on(&["config", "--get", "extensions.partialclone"], exit1());
        w.git_run.on(&["config", "--type=bool"], exit1());
        w.git_run.on(
            &["rev-parse", "--is-shallow-repository"],
            GitOutput::ok("false\n"),
        );
        w.git_run.on(&["rev-list"], GitOutput::ok(""));
        w.git_run.on(
            &[
                "symbolic-ref",
                "-q",
                &format!("refs/remotes/origin/{branch}"),
            ],
            exit1(),
        );
        w.git_run
            .on(&["symbolic-ref", "-q", "refs/remotes/origin/HEAD"], exit1());
        w.git_run
            .on(&["ls-remote", "--symref"], GitOutput::ok(ls_remote_stdout));
        w
    }

    /// P05-TS30: the plan prints the leased push with the tracking ref's
    /// SHA and the full ref names, then `mark-cleaned`; it takes no claim,
    /// and nothing but local reads runs.
    #[test]
    fn ts30_the_plan_prints_the_leased_push() {
        let w = ContractWorld::default();
        let s = sha('c');
        w.git_run
            .on(&["symbolic-ref", "-q", "refs/remotes/origin/fix"], exit1());
        w.git_run.on(
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "refs/remotes/origin/fix^{commit}",
            ],
            GitOutput::ok(format!("{s}\n")),
        );
        let loc = locator();
        assert!(check(&view(&loc), &w.check_ports()).unwrap().passes());
        let plan = plan_clean(&view(&loc), &w.plan_ports()).unwrap();
        assert!(!plan.claims());
        assert_eq!(plan.mode, Some(DeleteMode::Print));
        assert!(plan.git.is_none() && plan.backup_refs.is_empty());
        let Effect::PrintCommand { argv, then } = &plan.effects[0] else {
            panic!("{plan:?}");
        };
        assert_eq!(
            argv.join(" "),
            format!("git push --force-with-lease=refs/heads/fix:{s} origin :refs/heads/fix")
        );
        assert!(
            then.starts_with("brot object mark-cleaned obj_14\n"),
            "{then}"
        );
        assert!(then.contains("writes no backup ref"), "{then}");
        assert!(then.contains(&format!(
            "git -C /r/.git update-ref -d refs/remotes/origin/fix {s}"
        )));
        for c in w.git_run.calls() {
            assert_eq!(c.class, crate::ports::GitClass::Read);
            assert!(!["fetch", "push", "update-ref", "ls-remote"].contains(&c.args[0].as_str()));
        }
    }

    /// P05-TS30: a symbolic tracking ref refuses at stage 4.
    #[test]
    fn ts30_a_symbolic_tracking_ref_refuses() {
        let w = ContractWorld::default();
        w.git_run.on(
            &["symbolic-ref", "-q", "refs/remotes/origin/fix"],
            GitOutput::ok("refs/remotes/origin/main\n"),
        );
        let loc = locator();
        let c = check(&view(&loc), &w.check_ports()).unwrap();
        assert_eq!(c.keys(), [RefusalKey::SymbolicRef]);
    }

    /// P05-TS30: no tracking ref, no command: `BROT502` with the fetch
    /// that creates it.
    #[test]
    fn ts30_no_tracking_ref_no_command() {
        let w = ContractWorld::default();
        w.git_run.on(&["rev-parse", "--verify", "--quiet"], exit1());
        let loc = locator();
        let e = plan_clean(&view(&loc), &w.plan_ports()).unwrap_err();
        assert_eq!(e.code, ErrorCode::StaleStatus);
        assert!(
            e.hint
                .unwrap()
                .contains("git -C /r/.git fetch origin refs/heads/fix:refs/remotes/origin/fix")
        );
    }

    fn named(name: &str) -> Locator {
        let mut loc = locator();
        loc.fields
            .insert("ref".to_owned(), format!("refs/heads/{name}"));
        loc
    }

    /// P06 review m1: every paste line of a remote branch's plan (the
    /// `then:` update-ref line and the fetch hint, beside `run:`) uses the
    /// quoting of `cloud::display_command`, and is withheld, as `run:` is,
    /// when an argument holds a character outside printable ASCII.
    #[test]
    fn every_paste_line_uses_one_quoting_and_one_withholding_rule() {
        let s = sha('c');
        let w = ContractWorld::default();
        w.git_run.on(&["symbolic-ref", "-q"], exit1());
        w.git_run.on(
            &["rev-parse", "--verify", "--quiet"],
            GitOutput::ok(format!("{s}\n")),
        );
        let loc = named("we!rd");
        let plan = plan_clean(&view(&loc), &w.plan_ports()).unwrap();
        let Effect::PrintCommand { then, .. } = &plan.effects[0] else {
            panic!("{plan:?}");
        };
        assert!(
            then.contains(&format!(
                "remove it with: git -C /r/.git update-ref -d 'refs/remotes/origin/we!rd' {s}"
            )),
            "{then}"
        );

        let loc = named("caf\u{e9}");
        let plan = plan_clean(&view(&loc), &w.plan_ports()).unwrap();
        let Effect::PrintCommand { argv, then } = &plan.effects[0] else {
            panic!("{plan:?}");
        };
        assert_eq!(
            crate::cloud::display_command(argv),
            None,
            "run: is withheld"
        );
        assert!(then.is_ascii(), "{then}");
        assert!(!then.contains("update-ref -d refs"), "{then}");
        assert!(then.contains("cannot be shown on one line"), "{then}");

        let w = ContractWorld::default();
        w.git_run.on(&["rev-parse", "--verify", "--quiet"], exit1());
        let hint = |name: &str| {
            plan_clean(&view(&named(name)), &w.plan_ports())
                .unwrap_err()
                .hint
                .unwrap()
        };
        let h = hint("we!rd");
        assert!(
            h.contains("git -C /r/.git fetch origin 'refs/heads/we!rd:refs/remotes/origin/we!rd'"),
            "{h}"
        );
        let h = hint("caf\u{e9}");
        assert!(h.is_ascii(), "{h}");
        assert!(h.contains("cannot be shown on one line"), "{h}");
    }

    /// P31-TS02: default branch hard stop (both local `refs/remotes/origin/HEAD`
    /// and remote `ls-remote --symref HEAD`).
    #[test]
    fn p31_ts02_default_branch_hard_stop() {
        // Local tracking HEAD catches default branch before network.
        let w = ContractWorld::default();
        w.git_run.on(
            &["remote", "get-url", "--push", "--all", "--", "origin"],
            GitOutput::ok("https://github.com/o/r.git\n"),
        );
        w.git_run.on(
            &["remote", "get-url", "--", "origin"],
            GitOutput::ok("https://github.com/o/r.git\n"),
        );
        w.git_run
            .on(&["symbolic-ref", "-q", "refs/remotes/origin/main"], exit1());
        w.git_run.on(
            &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"],
            GitOutput::ok("refs/remotes/origin/main\n"),
        );
        let loc = github_locator("main");
        let c = check(&view(&loc), &w.check_ports()).unwrap();
        assert_eq!(c.keys(), [RefusalKey::DefaultBranch]);
        assert!(
            w.git_run.calls().iter().all(|c| c.args[0] != "ls-remote"),
            "local HEAD check avoids unnecessary ls-remote"
        );

        // Remote ls-remote --symref catches default branch when local HEAD is absent.
        let main_sha = sha('1');
        let w = gh_world(
            "main",
            &format!("ref: refs/heads/main\tHEAD\n{main_sha}\tHEAD\n{main_sha}\trefs/heads/main\n"),
        );
        let c = check(&view(&loc), &w.check_ports()).unwrap();
        assert_eq!(c.keys(), [RefusalKey::DefaultBranch]);
        assert!(w.forge_effects.calls().is_empty());
    }

    /// P31-TS02: already-absent remote branch passes with `MarkOnly` (and
    /// optional `GitTrackingRefPrune` when a stale local tracking ref exists).
    #[test]
    fn p31_ts02_already_absent_remote_plans_mark_only_and_prunes_tracking() {
        let main_sha = sha('1');
        let ls = format!("ref: refs/heads/main\tHEAD\n{main_sha}\tHEAD\n");
        let loc = github_locator("gone");

        // No local tracking ref: pure MarkOnly.
        let w = gh_world("gone", &ls);
        w.git_run.on(&["rev-parse", "--verify", "--quiet"], exit1());
        let c = check(&view(&loc), &w.check_ports()).unwrap();
        assert!(c.passes());
        assert!(c.notes[0].contains("already absent"), "{c:?}");
        assert!(w.forge_effects.calls().is_empty());
        let plan = plan_clean(&view(&loc), &w.plan_ports()).unwrap();
        assert_eq!(plan.effects, [Effect::MarkOnly]);
        assert!(plan.git.is_none());

        // Stale local tracking ref present: MarkOnly + GitTrackingRefPrune.
        let w = gh_world("gone", &ls);
        w.git_run.on(
            &["rev-parse", "--verify", "--quiet"],
            GitOutput::ok(format!("{}\n", sha('9'))),
        );
        let plan = plan_clean(&view(&loc), &w.plan_ports()).unwrap();
        assert_eq!(
            plan.effects,
            [
                Effect::MarkOnly,
                Effect::GitTrackingRefPrune {
                    common_dir: "/r/.git".into(),
                    tracking_ref: "refs/remotes/origin/gone".into(),
                    sha: sha('9'),
                }
            ]
        );
        assert!(plan.git.is_some());
    }

    /// P31-TS02: PR state classification (merged matching SHA, post-merge SHA
    /// mismatch, open PR taking precedence over merged PR, closed-unmerged PR,
    /// no PR, offline/unauthenticated `gh`, and `check-pr-merge = never`).
    #[test]
    fn p31_ts02_pr_state_classification_matrix() {
        let tip_sha = sha('a');
        let other_sha = sha('b');
        let ls = format!(
            "ref: refs/heads/main\tHEAD\n{}\tHEAD\n{tip_sha}\trefs/heads/fix\n",
            sha('1')
        );
        let loc = github_locator("fix");

        // 1. Merged PR matching exact remote SHA passes with note.
        let w = gh_world("fix", &ls);
        w.forge_effects.branch_prs(
            "o/r",
            "fix",
            vec![BranchPrInfo {
                number: 42,
                url: "https://github.com/o/r/pull/42".into(),
                state: PrState::Merged,
                head_ref_oid: tip_sha.clone(),
                merged_at: Some("2026-12-17T00:00:00Z".into()),
                is_cross_repository: Some(false),
                head_repo_owner: Some("o".into()),
            }],
        );
        let c = check(&view(&loc), &w.check_ports()).unwrap();
        assert!(c.passes());
        assert_eq!(
            c.notes,
            ["merged via PR #42 (https://github.com/o/r/pull/42)"]
        );

        // 2. Post-merge commit on remote (SHA mismatch) refuses `unmerged`.
        let w = gh_world("fix", &ls);
        w.forge_effects.branch_prs(
            "o/r",
            "fix",
            vec![BranchPrInfo {
                number: 42,
                url: "https://github.com/o/r/pull/42".into(),
                state: PrState::Merged,
                head_ref_oid: other_sha.clone(),
                merged_at: Some("2026-12-17T00:00:00Z".into()),
                is_cross_repository: Some(false),
                head_repo_owner: Some("o".into()),
            }],
        );
        let c = check(&view(&loc), &w.check_ports()).unwrap();
        assert_eq!(c.keys(), [RefusalKey::Unmerged]);
        assert!(c.refusals[0].message.contains(&tip_sha));
        assert!(c.refusals[0].message.contains(&other_sha));

        // 3. Open PR takes precedence over an older merged PR -> `pr-open`.
        let w = gh_world("fix", &ls);
        w.forge_effects.branch_prs(
            "o/r",
            "fix",
            vec![
                BranchPrInfo {
                    number: 10,
                    url: "https://github.com/o/r/pull/10".into(),
                    state: PrState::Merged,
                    head_ref_oid: tip_sha.clone(),
                    merged_at: Some("2026-12-01T00:00:00Z".into()),
                    is_cross_repository: Some(false),
                    head_repo_owner: Some("o".into()),
                },
                BranchPrInfo {
                    number: 77,
                    url: "https://github.com/o/r/pull/77".into(),
                    state: PrState::Open,
                    head_ref_oid: tip_sha.clone(),
                    merged_at: None,
                    is_cross_repository: Some(false),
                    head_repo_owner: Some("o".into()),
                },
            ],
        );
        let c = check(&view(&loc), &w.check_ports()).unwrap();
        assert_eq!(c.keys(), [RefusalKey::PrOpen]);

        // 4. Closed unmerged PR -> `pr-closed-unmerged`.
        let w = gh_world("fix", &ls);
        w.forge_effects.branch_prs(
            "o/r",
            "fix",
            vec![BranchPrInfo {
                number: 55,
                url: "https://github.com/o/r/pull/55".into(),
                state: PrState::Closed,
                head_ref_oid: tip_sha.clone(),
                merged_at: None,
                is_cross_repository: Some(false),
                head_repo_owner: Some("o".into()),
            }],
        );
        let c = check(&view(&loc), &w.check_ports()).unwrap();
        assert_eq!(c.keys(), [RefusalKey::PrClosedUnmerged]);

        // 5. Empty PR list -> `unmerged`.
        let w = gh_world("fix", &ls);
        w.forge_effects.branch_prs("o/r", "fix", vec![]);
        let c = check(&view(&loc), &w.check_ports()).unwrap();
        assert_eq!(c.keys(), [RefusalKey::Unmerged]);

        // 6. Offline / unauthenticated `gh` -> fail-safe `unmerged` with hint.
        let w = gh_world("fix", &ls);
        w.forge_effects
            .fail(ForgeFailure::Unauthenticated("not logged in".into()));
        let c = check(&view(&loc), &w.check_ports()).unwrap();
        assert_eq!(c.keys(), [RefusalKey::Unmerged]);
        assert!(c.refusals[0].message.contains("gh auth login"));

        // 7. `check-pr-merge = never` skips `gh` and refuses `unmerged`.
        let mut w = gh_world("fix", &ls);
        w.check_pr_merge = CheckPrMerge::Never;
        let c = check(&view(&loc), &w.check_ports()).unwrap();
        assert_eq!(c.keys(), [RefusalKey::Unmerged]);
        assert!(w.forge_effects.calls().is_empty());
    }

    /// P31-TS02: execution fetches backup ref, verifies exact SHA, marks
    /// `EffectStarted`, pushes leased delete, and rejects moved remote SHAs
    /// with `BROT509` without leaving an orphan backup ref.
    #[test]
    fn p31_ts02_execute_verifies_backup_sha_and_cleans_up_on_move() {
        let s1 = sha('a');
        let s2 = sha('b');
        let ls = format!(
            "ref: refs/heads/main\tHEAD\n{}\tHEAD\n{s1}\trefs/heads/fix\n",
            sha('1')
        );
        let loc = github_locator("fix");
        let w = gh_world("fix", &ls);
        w.git_run.on(
            &[
                "for-each-ref",
                "--format=%(refname)",
                "refs/brot/backup/14/",
            ],
            GitOutput::ok(""),
        );
        // Simulate remote moved to `s2` by the time `fetch` writes backup ref.
        w.git_run.on_seq(
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/brot/backup/14/1",
            ],
            vec![
                GitOutput::ok(""),
                GitOutput::ok(format!("refs/brot/backup/14/1 {s2}\n")),
            ],
        );
        w.git_run.on(&["fetch"], GitOutput::ok(""));
        w.git_run.repo("/r/.git", &[("refs/brot/backup/14/1", &s2)]);

        let plan = plan_clean(&view(&loc), &w.plan_ports()).unwrap();
        assert_eq!(plan.mode, Some(DeleteMode::BackupRef));
        assert_eq!(plan.backup_refs.len(), 1);
        assert_eq!(
            plan.lists.restore_command.as_deref(),
            Some("brot object restore obj_14")
        );

        let approved = plan.approve(&[]);
        let host = RecordingHost::new();
        let ports = w.clean_ports();
        let cx = ExecCx {
            ports: &ports,
            host: &host,
            object: ObjectId(14),
            type_key: "branch",
            item: None,
            clock: &w.clock,
            brot_version: "0.10.0",
            manifests: &[],
        };
        let err = crate::clean::effects::run(&approved, &cx).unwrap_err();
        assert!(!err.keep_claim);
        assert_eq!(err.error.code, ErrorCode::TargetChanged);
        assert!(err.error.message.contains(&s2), "{}", err.error.message);
        assert!(
            !w.git_run
                .refs("/r/.git")
                .contains_key("refs/brot/backup/14/1"),
            "mismatched backup ref must be deleted"
        );
        assert!(
            w.git_run.calls().iter().all(|c| c.args[0] != "push"),
            "push must not run when fetched SHA mismatches"
        );
    }

    #[test]
    fn p31_ts02_repointed_remote_url_refuses_brot507() {
        let loc = github_locator("fix");
        let w = ContractWorld::default();
        w.git_run
            .on(&["symbolic-ref", "-q", "refs/remotes/origin/fix"], exit1());
        w.git_run.on(
            &["remote", "get-url", "--", "origin"],
            GitOutput::ok("https://github.com/other/repo.git\n"),
        );
        let err = check(&view(&loc), &w.check_ports()).unwrap_err();
        assert_eq!(err.code, ErrorCode::TargetMoved);
        assert!(err.message.contains("other/repo.git"), "{}", err.message);
        assert!(w.git_run.calls().iter().all(|c| c.args[0] != "ls-remote"));

        // Credential rotation on the same URL still matches after stripping.
        let w2 = ContractWorld::default();
        w2.git_run.on(
            &["remote", "get-url", "--push", "--all", "--", "origin"],
            GitOutput::ok("https://tok:x@github.com/o/r.git\n"),
        );
        w2.git_run.on(
            &["remote", "get-url", "--", "origin"],
            GitOutput::ok("https://tok:x@github.com/o/r.git\n"),
        );
        verify_remote_url(
            Path::new("/r/.git"),
            "origin",
            "https://github.com/o/r.git",
            &w2.git_run,
        )
        .unwrap();

        // Multi-pushurl remote is refused with BROT507 (P36 Rung 4).
        let w3 = ContractWorld::default();
        w3.git_run.on(
            &["remote", "get-url", "--push", "--all", "--", "origin"],
            GitOutput::ok("https://github.com/o/r.git\nhttps://mirror.example/o/r.git\n"),
        );
        w3.git_run.on(
            &["remote", "get-url", "--", "origin"],
            GitOutput::ok("https://github.com/o/r.git\n"),
        );
        let multi_err = verify_remote_url(
            Path::new("/r/.git"),
            "origin",
            "https://github.com/o/r.git",
            &w3.git_run,
        )
        .unwrap_err();
        assert_eq!(multi_err.code, ErrorCode::TargetMoved);
    }

    #[test]
    fn p31_ts02_shallow_clone_refuses_partial_clone_in_backup_ref_mode_only() {
        let tip = sha('c');
        let ls = format!(
            "ref: refs/heads/main\tHEAD\n{}\tHEAD\n{tip}\trefs/heads/fix\n",
            sha('1')
        );
        let loc = github_locator("fix");
        let w = ContractWorld::default();
        w.fs.dir("/r/.git/objects");
        w.git_run.on(
            &["remote", "get-url", "--push", "--all", "--", "origin"],
            GitOutput::ok("https://github.com/o/r.git\n"),
        );
        w.git_run.on(
            &["remote", "get-url", "--", "origin"],
            GitOutput::ok("https://github.com/o/r.git\n"),
        );
        w.git_run
            .on(&["config", "--get", "extensions.partialclone"], exit1());
        w.git_run.on(&["config", "--type=bool"], exit1());
        w.git_run.on(
            &["rev-parse", "--is-shallow-repository"],
            GitOutput::ok("true\n"),
        );
        w.git_run
            .on(&["symbolic-ref", "-q", "refs/remotes/origin/fix"], exit1());
        w.git_run
            .on(&["symbolic-ref", "-q", "refs/remotes/origin/HEAD"], exit1());
        w.git_run
            .on(&["ls-remote", "--symref"], GitOutput::ok(ls.as_str()));
        w.forge_effects.branch_prs(
            "o/r",
            "fix",
            vec![BranchPrInfo {
                number: 42,
                url: "https://github.com/o/r/pull/42".into(),
                state: PrState::Merged,
                head_ref_oid: tip,
                merged_at: Some("2026-12-17T00:00:00Z".into()),
                is_cross_repository: Some(false),
                head_repo_owner: Some("o".into()),
            }],
        );
        // `backup-ref` refuses `partial-clone` (never overridable) before calling gh.
        let c = check(&view(&loc), &w.check_ports()).unwrap();
        assert_eq!(c.keys(), [RefusalKey::PartialClone]);
        assert!(w.forge_effects.calls().is_empty());

        // `hard` mode does not promise a backup ref, so shallow check is skipped.
        let mut ports = w.check_ports();
        ports.delete_mode = Some(DeleteMode::Hard);
        let c_hard = check(&view(&loc), &ports).unwrap();
        assert!(c_hard.passes());

        // `print` mode stays local and passes.
        ports.delete_mode = Some(DeleteMode::Print);
        let c_print = check(&view(&loc), &ports).unwrap();
        assert!(c_print.passes());
    }
}
