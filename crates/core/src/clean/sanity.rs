//! Stage 6, the sanity pass (design §9.1 steps 6a–6d). Lane A.
//!
//! For each root of the plan, in order:
//! - 6a: open the parent and walk the root ([`walk`]), or, for a root the
//!   plan requires to be absent, check that nothing is there;
//! - 6c: the walk refuses a mount point, another device or another mount;
//! - 6d: the root and every walked entry against the deny list, and every
//!   linked-worktree root in the tree (the root itself only in a worktree
//!   plan for it);
//! - 6b: every symlink of a recursive root whose target lies outside the
//!   root is listed in a note. It never refuses: only the link is removed
//!   or moved, and no step follows it.
//!
//! Only the roots are deletion sources. The quarantine destinations and
//! the git footprint are not checked here (design §9.1 stage 6).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::deny::{
    Denial, DenialKind, DenyList, GitFile, Resolved, classify_git_file, is_git_dir, normalize,
};
use super::git::nested::{
    AccountedWorktree, DeferredLinkedWorktree, ProviderTarget, RegisteredPeer,
    check_external_borrowers, check_repo_hazards, enclosing_ignored_dir,
    resolve_deferred_linked_worktree,
};
use super::git::worktree_checks::dir_identity;
use super::ignored::stateful_prefix;
use super::model::{
    CleanPlan, Effect, NestedRepo, NestedRepoKind, Refusal, RefusalKey, Root, WalkManifest,
};
use super::walk::{MountTable, walk};
use crate::config::DeleteMode;
use crate::error::{BrotError, DenialDetail, ErrorCode, ErrorDetails};
use crate::ports::{FileId, FileKind, FsAtPort, OpenDir};
use crate::types::CheckPorts;

/// Maximum number of individual Stage 6d denials formatted into the message
/// and `ErrorDetails.denials` before appending `"and N more"`.
pub(crate) const MAX_DENIAL_ITEMS: usize = 20;

/// Additional context passed to Stage 6d for nested-repository and
/// sibling-`alternates` checks (P25).
#[derive(Debug, Clone, Default)]
pub struct SanityContext {
    /// Brot-registered peer worktrees and directories for external
    /// `objects/info/alternates` borrower scanning (owner decision D-H).
    pub(crate) registered_peers: Vec<RegisteredPeer>,
    /// Earlier batch roots assumed removed ONLY during `--dry-run` previews.
    /// MUST stay empty on real runs and in Step 10b revalidation.
    pub(crate) dry_run_assumed_removed: Vec<PathBuf>,
    /// Caller's current working directory; any plan root equal to or containing
    /// `caller_cwd` is refused as hard-stop `BROT505` (`P36` Q2).
    pub caller_cwd: Option<PathBuf>,
}

/// Maximum number of escaping symlinks named in the stage-6 note and in the
/// `K303` evidence before appending `(+ N more)`.
const MAX_ESCAPING_EVIDENCE: usize = 10;

/// Maximum number of paths kept in `BROT506:stateful-file` refusal evidence
/// before appending `(+ N more)`; the message carries the full count (P41).
const MAX_STATEFUL_EVIDENCE: usize = 20;

/// Maximum number of nested repositories named in the message of
/// `BROT506:ignored-repository`; the evidence always lists all of them.
const MAX_NESTED_IN_MESSAGE: usize = 10;

/// What steps 6a–6d found for one plan.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SanityReport {
    /// Each root with its walk manifest; `None` for a root the plan
    /// requires to be absent (step 6a found nothing there).
    pub manifests: Vec<(PathBuf, Option<WalkManifest>)>,
    /// The overridable refusals found (`BROT506:*`), collected for stage 7.
    pub refusals: Vec<Refusal>,
    /// Eligible nested repositories discovered in Stage 6d (P25), sorted by path.
    pub nested_repos: Vec<NestedRepo>,
    /// Earlier batch worktrees whose `objects/info/alternates` borrow from
    /// nested repos here, assumed removed during a `--dry-run` batch preview.
    pub assumed_batch_borrowers: Vec<PathBuf>,
    /// Informational notes from stage 6 (for example, escaping symlinks,
    /// whose targets are untouched).
    pub notes: Vec<String>,
    /// Every symlink whose target lies outside its root, as
    /// `<link> -> <target>`, untruncated.
    pub escaping_symlinks: Vec<String>,
    /// Full sorted untruncated list of gitignored stateful paths found in
    /// Stage 6 (P41 / L2 `IgnoredLossReport`).
    pub stateful_files: Vec<String>,
}

/// One independent Stage 6d denial collected before grouping/formatting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FoundDenial {
    /// The path to report for this denial.
    pub path: PathBuf,
    /// Structured reason category.
    pub kind: DenialKind,
    /// Concise human-readable reason phrase.
    pub why: String,
    /// Context for tailoring repository-root hints.
    pub hint_context: RepoHintContext,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum RepoHintContext {
    #[default]
    Generic,
    WorktreeNonIgnored,
    HardModeNested,
}

fn io(path: &Path, e: &std::io::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("{}: {e}", path.display()))
}

fn single_item_text(d: &FoundDenial, include_no_override: bool) -> String {
    let suffix = if include_no_override {
        "; no override clears it"
    } else {
        ""
    };
    match &d.kind {
        DenialKind::LinkedWorktree { is_root, worktree } => {
            let what = if *is_root {
                "it is a linked worktree; a linked worktree is cleaned only as a worktree object"
            } else {
                "a linked worktree lies inside it; clean that worktree first"
            };
            format!(
                "{}: {what} ({}){suffix}",
                d.path.display(),
                worktree.display()
            )
        }
        DenialKind::UnconfirmedGitFile { is_root, dir } => {
            let what = if *is_root {
                "it has an unconfirmed .git file; a linked worktree is cleaned only as a worktree object"
            } else {
                "an unconfirmed .git file lies inside it; inspect or fix it first"
            };
            format!("{}: {what} ({}){suffix}", d.path.display(), dir.display())
        }
        DenialKind::RepositoryHazard { repo, hazard } => {
            format!(
                "{}: nested repository cannot be overridden ({hazard}){suffix}",
                repo.display()
            )
        }
        DenialKind::AlternatesBorrower {
            provider,
            borrower,
            detail,
        } => {
            format!(
                "{}: object store is borrowed via objects/info/alternates by surviving {} ({detail}){suffix}",
                provider.display(),
                borrower.display()
            )
        }
        DenialKind::CallerCwd { root, cwd } => {
            format!(
                "{}: contains the caller's current working directory ({}){suffix}",
                root.display(),
                cwd.display()
            )
        }
        _ => {
            if include_no_override {
                format!(
                    "{}: protected by the deny list ({}){suffix}",
                    d.path.display(),
                    d.why
                )
            } else {
                format!("{} ({})", d.path.display(), d.why)
            }
        }
    }
}

fn category_hint(d: &FoundDenial) -> Option<&'static str> {
    match &d.kind {
        DenialKind::ProjectConfig(_) => Some(
            "run it from outside this project directory (its .brot/ is this run's project config)",
        ),
        DenialKind::AlternatesBorrower { .. } => Some(
            "clean or remove the borrowing worktree(s) first, or pass borrowers and provider together in one 'brot object clean' batch",
        ),
        DenialKind::RepositoryHazard { .. } => Some(
            "resolve the repository hazard (remove nested worktrees, finish or abort paused git operations, or reconcile unaccounted modules) before cleaning",
        ),
        DenialKind::LinkedWorktree { .. } => {
            Some("clean the linked worktree as a 'worktree' object first")
        }
        DenialKind::UnconfirmedGitFile { .. } => {
            Some("inspect or repair the .git entry before cleaning")
        }
        DenialKind::PrimaryRepository(_)
        | DenialKind::BareRepository(_)
        | DenialKind::SeparateGitDirectory { .. }
        | DenialKind::RepositoryMetadata(_) => Some(match d.hint_context {
            RepoHintContext::HardModeNested => {
                "use a reversible mode ('quarantine' or 'trash') for nested repositories, or add the exact repository root to deny.unprotect in user/system config"
            }
            RepoHintContext::WorktreeNonIgnored => {
                "add the path to .gitignore if it is disposable cache, move or remove the repository, or add its exact root to deny.unprotect in user/system config"
            }
            RepoHintContext::Generic => {
                "move or remove the repository yourself, or add its exact root to deny.unprotect in user/system config"
            }
        }),
        DenialKind::ConfiguredPath(_) => Some(
            "remove the entry from deny.paths or add the exact path to deny.unprotect in user/system config",
        ),
        DenialKind::CallerCwd { .. } => {
            Some("change directory outside the target before cleaning it")
        }
        DenialKind::ProtectedPrefix(_) | DenialKind::FixedPath(_) | DenialKind::QuarantineArea => {
            None
        }
    }
}

/// Format all collected Stage 6d denials into one `BROT505` error with
/// structured `ErrorDetails` and category-specific hints (never emitting
/// `--force-agent` or `--override`).
pub(crate) fn format_denials(denials: &[FoundDenial]) -> BrotError {
    debug_assert!(!denials.is_empty());
    let total = denials.len();
    let mut reasons = Vec::new();
    let mut hints = Vec::new();
    for d in denials {
        let tag = d.kind.reason_tag().to_owned();
        if !reasons.contains(&tag) {
            reasons.push(tag);
        }
        if let Some(h) = category_hint(d)
            && !hints.contains(&h)
        {
            hints.push(h);
        }
    }
    let detail_items: Vec<DenialDetail> = denials
        .iter()
        .take(MAX_DENIAL_ITEMS)
        .map(|d| DenialDetail {
            reason: d.kind.reason_tag().to_owned(),
            path: match &d.kind {
                DenialKind::LinkedWorktree { worktree, .. } => worktree.display().to_string(),
                DenialKind::UnconfirmedGitFile { dir, .. } => dir.display().to_string(),
                DenialKind::RepositoryHazard { repo, .. } => repo.display().to_string(),
                DenialKind::AlternatesBorrower { provider, .. } => provider.display().to_string(),
                DenialKind::CallerCwd { root, .. } => root.display().to_string(),
                _ => d.path.display().to_string(),
            },
            detail: d.why.clone(),
        })
        .collect();
    let message = if total == 1 {
        single_item_text(&denials[0], true)
    } else {
        let mut shown: Vec<String> = denials
            .iter()
            .take(MAX_DENIAL_ITEMS)
            .map(|d| single_item_text(d, false))
            .collect();
        if total > MAX_DENIAL_ITEMS {
            shown.push(format!("and {} more", total - MAX_DENIAL_ITEMS));
        }
        format!(
            "protected by the deny list ({total} items; no override clears them): {}",
            shown.join("; ")
        )
    };
    let mut err = BrotError::new(ErrorCode::DenyList, message).with_details(ErrorDetails {
        reasons,
        total,
        denials: detail_items,
    });
    if !hints.is_empty() {
        err = err.with_hint(hints.join("; "));
    }
    err
}

fn push_unique_denial(denials: &mut Vec<FoundDenial>, item: FoundDenial) {
    // Collapse descendants matching the same prefix / project-config / quarantine-area /
    // repo-metadata entry onto the shallowest hit.
    let duplicate = denials
        .iter()
        .any(|existing| match (&existing.kind, &item.kind) {
            (DenialKind::ProtectedPrefix(a), DenialKind::ProtectedPrefix(b)) => {
                a == b && item.path.starts_with(&existing.path)
            }
            (DenialKind::ProjectConfig(a), DenialKind::ProjectConfig(b)) => {
                a == b && item.path.starts_with(&existing.path)
            }
            (DenialKind::QuarantineArea, DenialKind::QuarantineArea) => {
                item.path.starts_with(&existing.path)
            }
            (DenialKind::RepositoryMetadata(a), DenialKind::RepositoryMetadata(b)) => a == b,
            (DenialKind::PrimaryRepository(a), DenialKind::RepositoryMetadata(b)) => a == b,
            (DenialKind::RepositoryHazard { repo: a, .. }, DenialKind::RepositoryMetadata(b)) => {
                a == b
            }
            (
                DenialKind::AlternatesBorrower { provider: a, .. },
                DenialKind::RepositoryMetadata(b),
            ) => a == b,
            _ => existing.kind == item.kind && existing.path == item.path,
        });
    if !duplicate {
        denials.push(item);
    }
}

/// Run steps 6a to 6d over every root of `plan` with default context.
///
/// # Errors
/// `BROT505` (deny list, mount point, unreadable mount table, nested
/// linked worktree, brot-owned path, nested-repo hazard, surviving alternates
/// borrower); `BROT509` when a root the plan requires to be absent exists;
/// `BROT101` for I/O.
pub fn run(
    plan: &CleanPlan,
    ports: &CheckPorts<'_>,
    deny: &DenyList,
) -> Result<SanityReport, BrotError> {
    run_with_context(plan, ports, deny, &SanityContext::default())
}

/// Run steps 6a to 6d over every root of `plan` with explicit sibling-peer and
/// dry-run batch context (P25).
///
/// # Errors
/// As [`run`].
pub fn run_with_context(
    plan: &CleanPlan,
    ports: &CheckPorts<'_>,
    deny: &DenyList,
    ctx: &SanityContext,
) -> Result<SanityReport, BrotError> {
    let fs = ports.local.fs;
    let resolved = deny.resolve(fs)?;
    let mounts = MountTable::read(ports.mounts);
    let mut manifests = Vec::with_capacity(plan.roots.len());
    let mut denials = Vec::new();
    for root in &plan.roots {
        let mut caller_cwd_denied = false;
        if let Some(cwd) = ctx.caller_cwd.as_deref()
            && path_contains_cwd(&root.path, cwd, fs)
        {
            caller_cwd_denied = true;
            push_unique_denial(
                &mut denials,
                FoundDenial {
                    path: root.path.clone(),
                    kind: DenialKind::CallerCwd {
                        root: root.path.clone(),
                        cwd: cwd.to_path_buf(),
                    },
                    why: format!("caller cwd {} is inside target", cwd.display()),
                    hint_context: RepoHintContext::Generic,
                },
            );
        }
        if let Some(d) = resolved.matches(&root.path, fs)? {
            push_unique_denial(
                &mut denials,
                FoundDenial {
                    path: root.path.clone(),
                    kind: d.kind,
                    why: d.why,
                    hint_context: RepoHintContext::Generic,
                },
            );
            continue;
        }
        // When `caller_cwd_denied` is already recorded, attempt expansion
        // best-effort so child deny-list entries (such as a loaded `.brot/`
        // config under `cwd`) are still reported alongside `caller-cwd`, while
        // any unreadable child I/O error never masks the guaranteed `BROT505`
        // `caller-cwd` refusal.
        match expand(root, ports, &mounts) {
            Ok(manifest) => manifests.push((root.path.clone(), manifest)),
            Err(_) if caller_cwd_denied => continue,
            Err(e) => return Err(e),
        }
    }
    evaluate_manifests(plan, manifests, ports, &resolved, ctx, denials)
}

/// Re-run Stage 6d & 6b over freshly walked Step 10b manifests without
/// re-walking the filesystem (P25 Step 10b / post-backup revalidation).
///
/// # Errors
/// As [`run`].
pub fn reverify_with_manifests(
    plan: &CleanPlan,
    manifests: &[(PathBuf, Option<WalkManifest>)],
    ports: &CheckPorts<'_>,
    deny: &DenyList,
    ctx: &SanityContext,
) -> Result<SanityReport, BrotError> {
    let fs = ports.local.fs;
    let resolved = deny.resolve(fs)?;
    let mut denials = Vec::new();
    let mut denied_roots: HashSet<&Path> = HashSet::new();
    for root in &plan.roots {
        if let Some(cwd) = ctx.caller_cwd.as_deref()
            && path_contains_cwd(&root.path, cwd, fs)
        {
            denied_roots.insert(root.path.as_path());
            push_unique_denial(
                &mut denials,
                FoundDenial {
                    path: root.path.clone(),
                    kind: DenialKind::CallerCwd {
                        root: root.path.clone(),
                        cwd: cwd.to_path_buf(),
                    },
                    why: format!("caller cwd {} is inside target", cwd.display()),
                    hint_context: RepoHintContext::Generic,
                },
            );
        }
        if let Some(d) = resolved.matches(&root.path, fs)? {
            denied_roots.insert(root.path.as_path());
            push_unique_denial(
                &mut denials,
                FoundDenial {
                    path: root.path.clone(),
                    kind: d.kind,
                    why: d.why,
                    hint_context: RepoHintContext::Generic,
                },
            );
        }
    }
    let remaining: Vec<(PathBuf, Option<WalkManifest>)> = manifests
        .iter()
        .filter(|(p, _)| !denied_roots.contains(p.as_path()))
        .cloned()
        .collect();
    evaluate_manifests(plan, remaining, ports, &resolved, ctx, denials)
}

/// Whether `root` equals or is an ancestor directory of `cwd`, checking both
/// normalized paths, canonicalized `realpath`s, and `(dev, ino)` identities so
/// symlinks (such as `/var` -> `/private/var` on macOS) cannot disguise `cwd`.
pub fn path_contains_cwd(root: &Path, cwd: &Path, fs: &dyn crate::ports::FsPort) -> bool {
    let norm_root = normalize(root);
    let norm_cwd = normalize(cwd);
    if norm_cwd == norm_root || norm_cwd.starts_with(&norm_root) {
        return true;
    }
    let real_root = fs.realpath(&norm_root).ok();
    let real_cwd = fs.realpath(&norm_cwd).ok();
    if let (Some(rr), Some(rc)) = (real_root.as_deref(), real_cwd.as_deref())
        && (rc == rr || rc.starts_with(rr))
    {
        return true;
    }
    if let Ok(Some(root_id)) = fs.file_id(&norm_root) {
        let mut cur = Some(real_cwd.as_deref().unwrap_or(&norm_cwd));
        while let Some(dir) = cur {
            if let Ok(Some(cid)) = fs.file_id(dir)
                && cid == root_id
            {
                return true;
            }
            cur = dir.parent();
        }
    }
    false
}

#[derive(Debug, Clone)]
enum RootEligibility<'a> {
    LiveWorktree {
        common_dir: &'a Path,
        ignored_exact: &'a [Vec<u8>],
    },
    ReversibleDirectory,
    None,
}

#[derive(Debug, Clone)]
struct CandidateRepo {
    rel: PathBuf,
    abs: PathBuf,
    git_dir: PathBuf,
    kind: NestedRepoKind,
    id: FileId,
    git_dir_id: Option<FileId>,
    ignored_dir: Option<String>,
    refusal_key: RefusalKey,
}

fn push_linked_worktree_denial(
    denials: &mut Vec<FoundDenial>,
    root_path: &Path,
    is_root: bool,
    dir: &Path,
) {
    push_unique_denial(
        denials,
        FoundDenial {
            path: root_path.to_path_buf(),
            kind: DenialKind::LinkedWorktree {
                is_root,
                worktree: dir.to_path_buf(),
            },
            why: if is_root {
                "it is a linked worktree; a linked worktree is cleaned only as a worktree object"
                    .to_owned()
            } else {
                format!("a linked worktree lies inside it ({})", dir.display())
            },
            hint_context: RepoHintContext::Generic,
        },
    );
}

fn evaluate_manifests(
    plan: &CleanPlan,
    manifests: Vec<(PathBuf, Option<WalkManifest>)>,
    ports: &CheckPorts<'_>,
    resolved: &Resolved,
    ctx: &SanityContext,
    mut denials: Vec<FoundDenial>,
) -> Result<SanityReport, BrotError> {
    let worktree_roots: Vec<&Path> = plan
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::GitWorktreeRemove { path, .. } => Some(path.as_path()),
            _ => None,
        })
        .collect();
    let mut report = SanityReport::default();
    let mut escaping = Vec::new();
    let mut ignored_escaping = Vec::new();
    let mut ignored_repos: Vec<NestedRepo> = Vec::new();
    let mut dir_nested_repos: Vec<NestedRepo> = Vec::new();
    let mut stateful: BTreeSet<String> = BTreeSet::new();
    let mut realpath_cache: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();

    for (root_path, manifest) in manifests {
        let Some(root) = plan.roots.iter().find(|r| r.path == root_path) else {
            report.manifests.push((root_path, manifest));
            continue;
        };
        if let Some(m) = &manifest {
            let live_wt_common = plan.effects.iter().find_map(|e| match e {
                Effect::GitWorktreeRemove {
                    common_dir,
                    path,
                    stale_entry: false,
                    ..
                } if path == &root.path => Some(common_dir.as_path()),
                _ => None,
            });
            let is_reversible_dir = plan.mode != Some(DeleteMode::Hard)
                && m.root().map(|r| r.stat.kind) == Some(FileKind::Dir)
                && plan.effects.iter().any(|e| {
                    matches!(
                        e,
                        Effect::Quarantine { root: r } | Effect::Trash { root: r } if r == &root.path
                    )
                });
            let eligibility = if let Some(common_dir) = live_wt_common {
                RootEligibility::LiveWorktree {
                    common_dir,
                    ignored_exact: plan.ignored_exact.as_deref().unwrap_or(&[]),
                }
            } else if is_reversible_dir {
                RootEligibility::ReversibleDirectory
            } else {
                RootEligibility::None
            };
            let hint_ctx = if worktree_roots.contains(&root.path.as_path()) {
                RepoHintContext::WorktreeNonIgnored
            } else if plan.mode == Some(DeleteMode::Hard)
                || plan
                    .effects
                    .iter()
                    .any(|e| matches!(e, Effect::Unlink { root: r } if r == &root.path))
            {
                RepoHintContext::HardModeNested
            } else {
                RepoHintContext::Generic
            };
            let (root_nested, assumed_borrowers) = check_entries(
                root,
                m,
                ports,
                resolved,
                &worktree_roots,
                &eligibility,
                hint_ctx,
                ctx,
                &mut realpath_cache,
                &mut denials,
            )?;
            for (key, repo) in root_nested {
                match key {
                    RefusalKey::IgnoredRepository => ignored_repos.push(repo),
                    RefusalKey::NestedRepository => dir_nested_repos.push(repo),
                    _ => {}
                }
            }
            for b in assumed_borrowers {
                if !report.assumed_batch_borrowers.contains(&b) {
                    report.assumed_batch_borrowers.push(b);
                }
            }
            let ignored_exact = match &eligibility {
                RootEligibility::LiveWorktree { ignored_exact, .. } => Some(*ignored_exact),
                RootEligibility::ReversibleDirectory | RootEligibility::None => None,
            };
            let (root_escaping, root_ignored_escaping) =
                escaping_links(root, m, ports, ignored_exact)?;
            escaping.extend(root_escaping);
            ignored_escaping.extend(root_ignored_escaping);
            if let Some(ignored_exact) = ignored_exact {
                stateful.extend(ignored_stateful_paths(m, ignored_exact));
            }
        }
        report.manifests.push((root_path, manifest));
    }

    if !denials.is_empty() {
        return Err(format_denials(&denials));
    }
    if !ignored_escaping.is_empty() {
        let n = ignored_escaping.len();
        let shown: Vec<&str> = ignored_escaping
            .iter()
            .take(3)
            .map(String::as_str)
            .collect();
        let extra = n.saturating_sub(shown.len());
        let sample = if extra > 0 {
            format!("{}, (+ {extra} more)", shown.join(", "))
        } else {
            shown.join(", ")
        };
        let noun = if n == 1 {
            "escaping symlink"
        } else {
            "escaping symlinks"
        };
        report.notes.push(format!(
            "{n} {noun} inside gitignored worktree directories will be unlinked \
             (targets untouched): {sample}"
        ));
    }
    if !escaping.is_empty() {
        report.notes.push(format!(
            "{}: {}",
            escaping_summary(escaping.len()),
            cap_evidence(escaping.clone(), MAX_ESCAPING_EVIDENCE).join(", ")
        ));
    }
    report.escaping_symlinks = ignored_escaping;
    report.escaping_symlinks.extend(escaping);
    ignored_repos.sort_by(|a, b| a.rel_path.cmp(&b.rel_path).then(a.path.cmp(&b.path)));
    dir_nested_repos.sort_by(|a, b| a.rel_path.cmp(&b.rel_path).then(a.path.cmp(&b.path)));
    if !ignored_repos.is_empty() {
        let found: Vec<String> = ignored_repos.iter().map(NestedRepo::summary).collect();
        let mut r = Refusal::new(
            RefusalKey::IgnoredRepository,
            format!(
                "{} gitignored nested repository/repositories will be deleted with the worktree: \
                 {}. They were not checked for uncommitted or unpushed work, which cannot be \
                 restored",
                found.len(),
                cap_evidence(found.clone(), MAX_NESTED_IN_MESSAGE).join("; ")
            ),
        );
        r.evidence = found;
        report.refusals.push(r);
    }
    if !dir_nested_repos.is_empty() {
        let mut r = Refusal::new(
            RefusalKey::NestedRepository,
            format!(
                "{} nested repository/repositories inside this directory will be moved in reversible mode",
                dir_nested_repos.len()
            ),
        );
        r.evidence = dir_nested_repos.iter().map(NestedRepo::summary).collect();
        report.refusals.push(r);
    }
    if !stateful.is_empty() {
        let all_stateful: Vec<String> = stateful.into_iter().collect();
        let mut r = Refusal::new(
            RefusalKey::StatefulFile,
            format!(
                "{} gitignored stateful file(s) (.env*, *.pem, *.db, *.sqlite*) will be deleted \
                 with the worktree",
                all_stateful.len()
            ),
        );
        r.evidence = cap_evidence(all_stateful.clone(), MAX_STATEFUL_EVIDENCE);
        report.stateful_files = all_stateful;
        report.refusals.push(r);
    }
    report.nested_repos.extend(ignored_repos);
    report.nested_repos.extend(dir_nested_repos);
    report
        .nested_repos
        .sort_by(|a, b| a.rel_path.cmp(&b.rel_path).then(a.path.cmp(&b.path)));
    Ok(report)
}

/// Step 6 for a live worktree plan (P41): every entry of the step-6a walk
/// that git ignores, or that lies under a directory git ignores, and has a
/// hard-forbidden stateful component (`K301`'s rule), as the path up to that
/// component, with a trailing `/` when that component is a directory. A
/// symlink is skipped: brot unlinks the link and never touches its target.
/// A non-UTF-8 path is skipped, as `enclosing_ignored_dir` cannot place it.
fn ignored_stateful_paths(manifest: &WalkManifest, ignored_exact: &[Vec<u8>]) -> Vec<String> {
    let mut out = Vec::new();
    for e in &manifest.entries {
        if e.stat.kind == FileKind::Symlink {
            continue;
        }
        let Some(rel) = e.rel.to_str() else {
            continue;
        };
        let Some(prefix) = stateful_prefix(rel) else {
            continue;
        };
        let ignored = enclosing_ignored_dir(&e.rel, ignored_exact).is_some()
            || ignored_exact
                .iter()
                .any(|raw| raw.as_slice() == rel.as_bytes());
        if !ignored {
            continue;
        }
        if prefix.len() < rel.len() || e.stat.kind == FileKind::Dir {
            out.push(format!("{prefix}/"));
        } else {
            out.push(prefix);
        }
    }
    out
}

/// Step 6a for one root.
fn expand(
    root: &Root,
    ports: &CheckPorts<'_>,
    mounts: &MountTable,
) -> Result<Option<WalkManifest>, BrotError> {
    let parent_path = root.path.parent().ok_or_else(|| {
        BrotError::new(
            ErrorCode::DenyList,
            format!("{}: a root without a parent", root.path.display()),
        )
    })?;
    if root.must_be_absent {
        prove_absent(ports.at, &root.path)?;
        return Ok(None);
    }
    let parent = OpenDir::open(ports.at, parent_path).map_err(|e| io(parent_path, &e))?;
    walk(ports.at, &parent, &root.path, mounts).map(Some)
}

/// Prove that nothing is at the absolute path `path` (step 6a for a root
/// the plan requires to be absent, and its step-10b repeat). The deepest
/// existing ancestor is opened, climbing only past ancestors that are
/// `NotFound`, and the next component must then be absent by `fstatat`
/// (no symlink followed). So a missing parent or grandparent proves the
/// root absent, while every other error (permission denied, a file where a
/// directory should be, a symlink loop, a dangling symlink component) is
/// an error: absence is proven, never assumed.
///
/// # Errors
/// `BROT509` when something is at `path`, or at the first missing-looking
/// component; `BROT101` for any other I/O error.
pub fn prove_absent(at: &dyn FsAtPort, path: &Path) -> Result<(), BrotError> {
    let present = |p: &Path| {
        BrotError::new(
            ErrorCode::TargetChanged,
            format!(
                "{}: the plan requires {} to be absent, and {} exists",
                path.display(),
                path.display(),
                p.display()
            ),
        )
    };
    let mut child = path;
    loop {
        let Some(dir) = child.parent() else {
            return Err(present(child));
        };
        match OpenDir::open(at, dir) {
            Ok(open) => {
                let name = child.file_name().unwrap_or_default();
                return match at.stat_at(open.id(), name).map_err(|e| io(child, &e))? {
                    None => Ok(()),
                    Some(_) => Err(present(child)),
                };
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => child = dir,
            Err(e) => return Err(io(dir, &e)),
        }
    }
}

/// Whether `rel` has an ancestor (or is itself) a walked directory whose name
/// matches `.git` ASCII case-insensitively.
fn in_walked_dot_git(rel: &Path, dot_git_dirs: &HashSet<&Path>) -> bool {
    rel.ancestors()
        .any(|a| !a.as_os_str().is_empty() && dot_git_dirs.contains(a))
}

/// Step 6d for every entry below the root, the linked-worktree rule, and
/// nested-repository inspection (P25).
#[allow(
    clippy::too_many_arguments,
    clippy::type_complexity,
    reason = "internal Stage 6d pass threads resolved deny list, eligibility, caches, and accumulators"
)]
fn check_entries(
    root: &Root,
    manifest: &WalkManifest,
    ports: &CheckPorts<'_>,
    resolved: &Resolved,
    worktree_roots: &[&Path],
    eligibility: &RootEligibility<'_>,
    hint_ctx: RepoHintContext,
    ctx: &SanityContext,
    realpath_cache: &mut HashMap<PathBuf, Option<PathBuf>>,
    denials: &mut Vec<FoundDenial>,
) -> Result<(Vec<(RefusalKey, NestedRepo)>, Vec<PathBuf>), BrotError> {
    let fs = ports.local.fs;
    // Pre-index walked `.git` directories and potential bare repositories in one O(N) pass.
    let mut dot_git_dirs: HashSet<&Path> = HashSet::new();
    let mut dot_git_parents: HashMap<&Path, Vec<&Path>> = HashMap::new();
    let mut bare_masks: HashMap<&Path, u8> = HashMap::new();
    for e in manifest
        .entries
        .iter()
        .filter(|e| !e.rel.as_os_str().is_empty())
    {
        let Some(name) = e.rel.file_name() else {
            continue;
        };
        let parent = e.rel.parent().unwrap_or(Path::new(""));
        let bytes = name.as_encoded_bytes();
        if bytes.eq_ignore_ascii_case(b".git") && e.stat.kind == FileKind::Dir {
            dot_git_dirs.insert(e.rel.as_path());
            dot_git_parents
                .entry(parent)
                .or_default()
                .push(e.rel.as_path());
        }
        let bit = if bytes.eq_ignore_ascii_case(b"HEAD") && e.stat.kind == FileKind::File {
            1
        } else if bytes.eq_ignore_ascii_case(b"objects") && e.stat.kind == FileKind::Dir {
            2
        } else if bytes.eq_ignore_ascii_case(b"refs") && e.stat.kind == FileKind::Dir {
            4
        } else {
            0
        };
        if bit != 0 {
            *bare_masks.entry(parent).or_insert(0) |= bit;
        }
    }
    // Only treat `.git` directories with git directory structure (`HEAD` file,
    // `objects/` dir, `refs/` dir) as repository roots/metadata, matching
    // `deny::is_git_dir` and bare-repo checks. Empty `.git` marker directories
    // (for example `target/tmp/sandbox/.git` test ceilings) are plain dirs.
    let mut real_dot_git = HashSet::new();
    for &d in &dot_git_dirs {
        if bare_masks.get(d).copied() == Some(7) && is_git_dir(fs, &root.path.join(d))? {
            real_dot_git.insert(d);
        }
    }
    dot_git_dirs = real_dot_git;
    dot_git_parents.retain(|_, children| {
        children.retain(|d| dot_git_dirs.contains(d));
        !children.is_empty()
    });

    // 1. Non-repository deny rules on EVERY walked entry (even inside `.git/**`
    //    or nested repos), so independent `deny.prefixes`, `deny.paths`, loaded
    //    project `.brot/`, and `.brot-quarantine-*` are never shadowed.
    for e in manifest
        .entries
        .iter()
        .filter(|e| !e.rel.as_os_str().is_empty())
    {
        let path = root.path.join(&e.rel);
        if let Some(Denial { kind, why, .. }) =
            resolved.matches_non_repo(&path, fs, realpath_cache)?
        {
            push_unique_denial(
                denials,
                FoundDenial {
                    path,
                    kind,
                    why,
                    hint_context: RepoHintContext::Generic,
                },
            );
        }
    }

    // 2. `.git` file/symlink entries (ASCII case-insensitive, matching `deny.rs`).
    //    Collect submodule checkouts so nested submodules inside candidate nested
    //    repositories can be accounted for and hazard-checked, and defer linked
    //    worktrees strictly inside gitignored directories of a live worktree
    //    plan for mutual verification against their owning candidate repo.
    let mut discovered_submodules: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut deferred_worktrees: Vec<DeferredLinkedWorktree> = Vec::new();
    for e in &manifest.entries {
        let is_git_file = e
            .rel
            .file_name()
            .is_some_and(|n| n.as_encoded_bytes().eq_ignore_ascii_case(b".git"))
            && matches!(e.stat.kind, FileKind::File | FileKind::Symlink);
        if !is_git_file {
            continue;
        }
        let exact_name = e.rel.file_name() == Some(OsStr::new(".git"));
        let rel_dir = e.rel.parent().unwrap_or(Path::new(""));
        let dir = root.path.join(rel_dir);
        let is_root = rel_dir.as_os_str().is_empty();
        if is_root && exact_name && worktree_roots.contains(&root.path.as_path()) {
            continue;
        }
        match classify_git_file(&ports.local, &dir)? {
            GitFile::LinkedWorktree(classified_target) => {
                if let RootEligibility::LiveWorktree { ignored_exact, .. } = eligibility
                    && !is_root
                    && exact_name
                    && e.stat.kind == FileKind::File
                    && let Some(ig_w) = enclosing_ignored_dir(rel_dir, ignored_exact)
                    && let Some(deferred) = resolve_deferred_linked_worktree(
                        ports.at,
                        fs,
                        rel_dir,
                        &dir,
                        &classified_target,
                        ig_w,
                    )
                {
                    deferred_worktrees.push(deferred);
                } else {
                    push_linked_worktree_denial(denials, &root.path, is_root, &dir);
                }
            }
            GitFile::Unconfirmed | GitFile::NotAGitFile => {
                push_unique_denial(
                    denials,
                    FoundDenial {
                        path: root.path.clone(),
                        kind: DenialKind::UnconfirmedGitFile {
                            is_root,
                            dir: dir.clone(),
                        },
                        why: format!(
                            "unconfirmed .git file at {}",
                            root.path.join(&e.rel).display()
                        ),
                        hint_context: RepoHintContext::Generic,
                    },
                );
            }
            GitFile::OwnRepository(git_dir) => {
                if !resolved.unprotects(&dir, fs)? {
                    push_unique_denial(
                        denials,
                        FoundDenial {
                            path: dir.clone(),
                            kind: DenialKind::SeparateGitDirectory {
                                root: dir.clone(),
                                git_dir: git_dir.clone(),
                            },
                            why: format!(
                                "a primary repository root, with its git directory at {}",
                                git_dir.display()
                            ),
                            hint_context: RepoHintContext::Generic,
                        },
                    );
                }
            }
            GitFile::Submodule(target_git_dir) => {
                // On a case-sensitive filesystem where both `.git` (submodule) and
                // `.GIT` exist, fail closed on the non-lowercase `.GIT` file.
                if !exact_name {
                    let same = fs
                        .file_id(&dir.join(".git"))
                        .ok()
                        .flatten()
                        .is_some_and(|id| id == e.stat.id);
                    if !same {
                        push_unique_denial(
                            denials,
                            FoundDenial {
                                path: root.path.clone(),
                                kind: DenialKind::UnconfirmedGitFile {
                                    is_root,
                                    dir: dir.clone(),
                                },
                                why: format!(
                                    "unconfirmed .git file at {}",
                                    root.path.join(&e.rel).display()
                                ),
                                hint_context: RepoHintContext::Generic,
                            },
                        );
                        continue;
                    }
                }
                if !is_root {
                    discovered_submodules.push((rel_dir.to_path_buf(), target_git_dir));
                }
            }
        }
    }

    // 3. Repository-root and bare-repository rules on the root's indexed `.git`
    //    variants and on walked directories below the root.
    //    Root-level `.git` directory variants (e.g. uppercase `.GIT` on a
    //    case-sensitive filesystem, missed by literal `lstat(root/.git)`) stay
    //    hard `BROT505` unless the root itself is explicitly in `deny.unprotect`;
    //    the reversible nested-repository exception applies only strictly below
    //    the plan root.
    if let Some(root_git_children) = dot_git_parents.get(Path::new(""))
        && !resolved.unprotects(&root.path, fs)?
    {
        for git_rel in root_git_children {
            let git_path = root.path.join(git_rel);
            push_unique_denial(
                denials,
                FoundDenial {
                    path: git_path,
                    kind: DenialKind::RepositoryMetadata(root.path.clone()),
                    why: format!(
                        "the git directory of the repository {}",
                        root.path.display()
                    ),
                    hint_context: RepoHintContext::Generic,
                },
            );
        }
    }

    let mut candidates: Vec<CandidateRepo> = Vec::new();
    for e in manifest
        .entries
        .iter()
        .filter(|e| !e.rel.as_os_str().is_empty() && e.stat.kind == FileKind::Dir)
    {
        if in_walked_dot_git(&e.rel, &dot_git_dirs) {
            continue;
        }
        let dir = root.path.join(&e.rel);
        if let Some(git_children) = dot_git_parents.get(e.rel.as_path()) {
            if !resolved.unprotects(&dir, fs)? {
                let exact_dot_git = fs
                    .lstat(&dir.join(".git"))
                    .map_err(|err| io(&dir.join(".git"), &err))?
                    == Some(FileKind::Dir)
                    && is_git_dir(fs, &dir.join(".git"))?;
                let unambiguous_exact = exact_dot_git
                    && git_children.len() == 1
                    && git_children[0].file_name() == Some(OsStr::new(".git"));
                if unambiguous_exact {
                    match eligibility {
                        RootEligibility::LiveWorktree { ignored_exact, .. } => {
                            if let Some(ig) = enclosing_ignored_dir(&e.rel, ignored_exact) {
                                candidates.push(CandidateRepo {
                                    rel: e.rel.clone(),
                                    abs: dir.clone(),
                                    git_dir: dir.join(".git"),
                                    kind: NestedRepoKind::Checkout,
                                    id: e.stat.id,
                                    git_dir_id: None,
                                    ignored_dir: Some(ig),
                                    refusal_key: RefusalKey::IgnoredRepository,
                                });
                            } else {
                                push_unique_denial(
                                    denials,
                                    FoundDenial {
                                        path: dir.clone(),
                                        kind: DenialKind::PrimaryRepository(dir),
                                        why: "a primary repository root".to_owned(),
                                        hint_context: hint_ctx,
                                    },
                                );
                            }
                        }
                        RootEligibility::ReversibleDirectory => {
                            candidates.push(CandidateRepo {
                                rel: e.rel.clone(),
                                abs: dir.clone(),
                                git_dir: dir.join(".git"),
                                kind: NestedRepoKind::Checkout,
                                id: e.stat.id,
                                git_dir_id: None,
                                ignored_dir: None,
                                refusal_key: RefusalKey::NestedRepository,
                            });
                        }
                        RootEligibility::None => {
                            push_unique_denial(
                                denials,
                                FoundDenial {
                                    path: dir.clone(),
                                    kind: DenialKind::PrimaryRepository(dir),
                                    why: "a primary repository root".to_owned(),
                                    hint_context: hint_ctx,
                                },
                            );
                        }
                    }
                } else if exact_dot_git {
                    push_unique_denial(
                        denials,
                        FoundDenial {
                            path: dir.clone(),
                            kind: DenialKind::PrimaryRepository(dir),
                            why: "a primary repository root".to_owned(),
                            hint_context: hint_ctx,
                        },
                    );
                } else {
                    for git_rel in git_children {
                        let git_path = root.path.join(git_rel);
                        push_unique_denial(
                            denials,
                            FoundDenial {
                                path: git_path,
                                kind: DenialKind::RepositoryMetadata(dir.clone()),
                                why: format!(
                                    "the git directory of the repository {}",
                                    dir.display()
                                ),
                                hint_context: hint_ctx,
                            },
                        );
                    }
                }
            }
            continue;
        }
        if bare_masks.get(e.rel.as_path()).copied() == Some(7)
            && is_git_dir(fs, &dir)?
            && !resolved.unprotects(&dir, fs)?
        {
            match eligibility {
                RootEligibility::LiveWorktree { ignored_exact, .. } => {
                    if let Some(ig) = enclosing_ignored_dir(&e.rel, ignored_exact) {
                        candidates.push(CandidateRepo {
                            rel: e.rel.clone(),
                            abs: dir.clone(),
                            git_dir: dir,
                            kind: NestedRepoKind::Bare,
                            id: e.stat.id,
                            git_dir_id: None,
                            ignored_dir: Some(ig),
                            refusal_key: RefusalKey::IgnoredRepository,
                        });
                    } else {
                        push_unique_denial(
                            denials,
                            FoundDenial {
                                path: dir.clone(),
                                kind: DenialKind::BareRepository(dir),
                                why: "a bare repository".to_owned(),
                                hint_context: hint_ctx,
                            },
                        );
                    }
                }
                RootEligibility::ReversibleDirectory => {
                    candidates.push(CandidateRepo {
                        rel: e.rel.clone(),
                        abs: dir.clone(),
                        git_dir: dir,
                        kind: NestedRepoKind::Bare,
                        id: e.stat.id,
                        git_dir_id: None,
                        ignored_dir: None,
                        refusal_key: RefusalKey::NestedRepository,
                    });
                }
                RootEligibility::None => {
                    push_unique_denial(
                        denials,
                        FoundDenial {
                            path: dir.clone(),
                            kind: DenialKind::BareRepository(dir),
                            why: "a bare repository".to_owned(),
                            hint_context: hint_ctx,
                        },
                    );
                }
            }
        }
    }

    // Resolve each candidate's git_dir identity and match deferred self-contained
    // linked worktrees by BOTH `git_dir_id == Some(common_id)` AND identical
    // `enclosing_ignored_dir`. Unmatched deferred linked worktrees MUST emit
    // `DenialKind::LinkedWorktree` (`BROT505`), including when `candidates` is empty.
    for cand in &mut candidates {
        cand.git_dir_id = dir_identity(ports.at, &cand.git_dir).ok().flatten();
    }
    let mut cand_worktrees: Vec<Vec<AccountedWorktree>> = vec![Vec::new(); candidates.len()];
    for dw in deferred_worktrees {
        let matched_idx = candidates.iter().position(|c| {
            c.git_dir_id == Some(dw.common_id)
                && c.ignored_dir.as_deref() == Some(dw.ignored_dir.as_str())
        });
        if let Some(idx) = matched_idx {
            cand_worktrees[idx].push(AccountedWorktree {
                rel: dw.rel,
                abs: dw.abs,
                wt_id: dw.wt_id,
                entry_id: dw.entry_id,
            });
        } else {
            push_linked_worktree_denial(denials, &root.path, false, &dw.abs);
        }
    }

    if candidates.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }

    // 4. Inspect eligible candidate nested repositories: attach nested submodules
    //    and self-contained linked worktrees, run structural/reftable hazard
    //    checks, and scan sibling worktrees for `objects/info/alternates` borrowers.
    let mut providers: Vec<ProviderTarget> = Vec::with_capacity(candidates.len());
    let mut nested_out: Vec<(RefusalKey, NestedRepo)> = Vec::with_capacity(candidates.len());

    for (cand, cand_wts) in candidates.iter().zip(cand_worktrees.iter()) {
        let modules_root = normalize(&cand.git_dir.join("modules"));
        let modules_real = fs.realpath(&modules_root).ok();
        let mut accounted_ids: Vec<FileId> = Vec::new();
        let mut sub_git_dirs: Vec<(String, PathBuf)> = Vec::new();
        let mut sub_names: Vec<String> = Vec::new();

        for (sub_rel, target) in &discovered_submodules {
            let Ok(rel_in_repo) = sub_rel.strip_prefix(&cand.rel) else {
                continue;
            };
            if rel_in_repo.as_os_str().is_empty() {
                continue;
            }
            let norm_target = normalize(target);
            let real_target = fs.realpath(&norm_target).ok();
            let belongs = norm_target.starts_with(&modules_root)
                || modules_real.as_ref().is_some_and(|mr| {
                    norm_target.starts_with(mr)
                        || real_target.as_ref().is_some_and(|rt| rt.starts_with(mr))
                })
                || real_target
                    .as_ref()
                    .is_some_and(|rt| rt.starts_with(&modules_root));
            if !belongs {
                continue;
            }
            let sub_label = rel_in_repo.display().to_string();
            if !sub_names.contains(&sub_label) {
                sub_names.push(sub_label.clone());
            }
            if let Ok(Some(id)) = dir_identity(ports.at, &norm_target)
                && !accounted_ids.contains(&id)
            {
                accounted_ids.push(id);
            }
            sub_git_dirs.push((sub_label, norm_target));
        }
        sub_names.sort();
        sub_git_dirs.sort();

        let allowed_wts: &[AccountedWorktree] = match eligibility {
            RootEligibility::LiveWorktree { .. } => cand_wts.as_slice(),
            RootEligibility::ReversibleDirectory | RootEligibility::None => &[],
        };
        let repo_hazards = check_repo_hazards(
            ports,
            &cand.git_dir,
            &accounted_ids,
            &sub_git_dirs,
            allowed_wts,
        )?;
        for hazard in repo_hazards.hazards {
            push_unique_denial(
                denials,
                FoundDenial {
                    path: cand.abs.clone(),
                    kind: DenialKind::RepositoryHazard {
                        repo: cand.abs.clone(),
                        hazard: hazard.clone(),
                    },
                    why: hazard,
                    hint_context: RepoHintContext::Generic,
                },
            );
        }
        // Reverse check: every deferred worktree matched to `cand` MUST be
        // mutually validated under `<cand.git_dir>/worktrees/` by `(wt_id, entry_id)`.
        for aw in cand_wts {
            let validated = repo_hazards
                .matched_worktrees
                .iter()
                .any(|m| m.wt_id == aw.wt_id && m.entry_id == aw.entry_id);
            if !validated {
                push_linked_worktree_denial(denials, &root.path, false, &aw.abs);
            }
        }

        let mut wt_names: Vec<String> = repo_hazards
            .verified_worktrees
            .iter()
            .map(|w| w.rel.display().to_string())
            .collect();
        wt_names.sort();
        wt_names.dedup();
        let mut wt_ids: Vec<FileId> = Vec::with_capacity(repo_hazards.verified_worktrees.len() * 2);
        for w in &repo_hazards.verified_worktrees {
            wt_ids.push(w.wt_id);
            wt_ids.push(w.entry_id);
        }
        wt_ids.sort_by_key(|id| (id.dev, id.ino));
        wt_ids.dedup();

        providers.push(ProviderTarget::new(
            cand.abs.clone(),
            &cand.git_dir,
            &sub_git_dirs,
            fs,
            ports.at,
        ));
        nested_out.push((
            cand.refusal_key,
            NestedRepo {
                rel_path: cand.rel.display().to_string(),
                path: cand.abs.display().to_string(),
                kind: cand.kind,
                ignored_dir: cand.ignored_dir.clone(),
                submodules: sub_names,
                worktrees: wt_names,
                id: Some(cand.id),
                git_dir_id: cand.git_dir_id,
                worktree_ids: wt_ids,
            },
        ));
    }

    let outer_common: Option<PathBuf> = match eligibility {
        RootEligibility::LiveWorktree { common_dir, .. } => Some(common_dir.to_path_buf()),
        RootEligibility::ReversibleDirectory => ports
            .local
            .git
            .common_dir(&root.path)
            .ok()
            .filter(|c| !normalize(c).starts_with(normalize(&root.path))),
        RootEligibility::None => None,
    };

    let mut assumed_borrowers = Vec::new();
    for hit in check_external_borrowers(
        ports,
        &root.path,
        outer_common.as_deref(),
        &providers,
        &ctx.registered_peers,
        &ctx.dry_run_assumed_removed,
    ) {
        if hit.assumed_in_dry_run {
            if !assumed_borrowers.contains(&hit.borrower) {
                assumed_borrowers.push(hit.borrower);
            }
        } else {
            push_unique_denial(
                denials,
                FoundDenial {
                    path: hit.provider.clone(),
                    kind: DenialKind::AlternatesBorrower {
                        provider: hit.provider,
                        borrower: hit.borrower.clone(),
                        detail: hit.detail.clone(),
                    },
                    why: format!(
                        "object store is borrowed via objects/info/alternates by {} ({})",
                        hit.borrower.display(),
                        hit.detail
                    ),
                    hint_context: RepoHintContext::Generic,
                },
            );
        }
    }

    Ok((nested_out, assumed_borrowers))
}

/// Cap evidence lists to `limit` items, appending `(+ N more)` when truncated.
fn cap_evidence(mut items: Vec<String>, limit: usize) -> Vec<String> {
    if items.len() > limit {
        let extra = items.len() - limit;
        items.truncate(limit);
        items.push(format!("(+ {extra} more)"));
    }
    items
}

/// `3 escaping symlinks; …`, for the stage-6 note and `K303`.
fn escaping_summary(n: usize) -> String {
    let noun = if n == 1 { "symlink" } else { "symlinks" };
    format!("{n} escaping {noun}; only the links are removed or moved, never their targets")
}

impl SanityReport {
    /// The detail and capped evidence of a passing `K303` when links point
    /// outside the root; `None` when no link does.
    pub(crate) fn escaping_check(&self) -> Option<(String, Vec<String>)> {
        (!self.escaping_symlinks.is_empty()).then(|| {
            (
                escaping_summary(self.escaping_symlinks.len()),
                cap_evidence(self.escaping_symlinks.clone(), MAX_ESCAPING_EVIDENCE),
            )
        })
    }
}

/// Step 6b: the symlinks of a recursive root whose targets lie outside it.
///
/// For live worktrees (`ignored_exact.is_some()`), escaping symlinks whose
/// parent directory lies inside a gitignored directory (for example
/// `.venv/bin/python -> /usr/bin/python3`) are returned in the second vector,
/// which has its own note. All other links are in the first vector.
fn escaping_links(
    root: &Root,
    manifest: &WalkManifest,
    ports: &CheckPorts<'_>,
    ignored_exact: Option<&[Vec<u8>]>,
) -> Result<(Vec<String>, Vec<String>), BrotError> {
    if manifest.root().map(|r| r.stat.kind) != Some(FileKind::Dir) {
        return Ok((Vec::new(), Vec::new()));
    }
    let fs = ports.local.fs;
    // "Inside the root's tree" is decided exactly, because "inside" lets
    // a link through: by exact path, or by the resolved target's identity
    // against the walk (a directory, or a file with one link, so the
    // identity names that very entry). Case is never ignored here.
    let mut inside = vec![root.path.clone()];
    if let Ok(real) = fs.realpath(&root.path) {
        inside.push(real);
    }
    let ids: std::collections::BTreeSet<(u64, u64)> = manifest
        .entries
        .iter()
        .filter(|e| e.stat.kind == FileKind::Dir || e.stat.nlink == 1)
        .map(|e| (e.stat.id.dev, e.stat.id.ino))
        .collect();
    let under = |p: &Path| inside.iter().any(|i| p.starts_with(i));
    let mut out = Vec::new();
    let mut ignored_out = Vec::new();
    for e in &manifest.entries {
        let Some(target) = &e.link_target else {
            continue;
        };
        let link = root.path.join(&e.rel);
        let within = match fs.realpath(&link) {
            Ok(r) => {
                under(&r)
                    || matches!(fs.file_id(&r), Ok(Some(id)) if ids.contains(&(id.dev, id.ino)))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => under(&normalize(
                &link.parent().unwrap_or(&root.path).join(target),
            )),
            // A target that cannot be told is treated as escaping.
            Err(_) => false,
        };
        if !within {
            let entry = format!("{} -> {}", link.display(), Path::new(target).display());
            let in_ignored_dir = ignored_exact.is_some_and(|ig| {
                e.rel
                    .parent()
                    .and_then(|parent| enclosing_ignored_dir(parent, ig))
                    .is_some()
            });
            if in_ignored_dir {
                ignored_out.push(entry);
            } else {
                out.push(entry);
            }
        }
    }
    Ok((out, ignored_out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clean::CleanEnv;
    use crate::config::Config;
    use crate::fakes::FakeGitRun;
    use crate::fakes::{FakeForgeEffects, FakeFs, FakeGit, FakeRepo};
    use crate::ports::Ports;

    struct World {
        fs: FakeFs,
        git: FakeGit,
        run: FakeGitRun,
        forge: FakeForgeEffects,
        env: CleanEnv,
    }

    impl World {
        fn new() -> Self {
            let fs = FakeFs::new();
            fs.dir("/Users/s/tmp").dir("/Users/s/.local/share/brot");
            Self {
                fs,
                git: FakeGit::new(),
                run: FakeGitRun::new(),
                forge: FakeForgeEffects::new(),
                env: crate::clean::deny::tests::env(),
            }
        }

        fn ports(&self) -> CheckPorts<'_> {
            CheckPorts {
                local: Ports {
                    fs: &self.fs,
                    git: &self.git,
                },
                at: &self.fs,
                mounts: &self.fs,
                git: &self.run,
                forge: &self.forge,
                check_pr_merge: crate::config::CheckPrMerge::Auto,
                delete_mode: None,
                env: &self.env,
            }
        }

        fn run_with(&self, plan: &CleanPlan, config: &Config) -> Result<SanityReport, BrotError> {
            let deny = DenyList::build(&self.env, config).unwrap();
            run(plan, &self.ports(), &deny)
        }

        fn fs_realpath_kind(&self, p: &str) -> Option<std::io::ErrorKind> {
            use crate::ports::FsPort;
            self.fs.realpath(Path::new(p)).err().map(|e| e.kind())
        }

        fn run(&self, plan: &CleanPlan) -> Result<SanityReport, BrotError> {
            self.run_with(plan, &Config::default())
        }
    }

    fn plan(roots: &[&str]) -> CleanPlan {
        CleanPlan {
            effects: roots
                .iter()
                .map(|r| Effect::Quarantine {
                    root: PathBuf::from(r),
                })
                .collect(),
            roots: roots
                .iter()
                .map(|r| Root {
                    path: PathBuf::from(r),
                    must_be_absent: false,
                })
                .collect(),
            ..CleanPlan::default()
        }
    }

    fn hard_plan(roots: &[&str]) -> CleanPlan {
        CleanPlan {
            effects: roots
                .iter()
                .map(|r| Effect::Unlink {
                    root: PathBuf::from(r),
                })
                .collect(),
            roots: roots
                .iter()
                .map(|r| Root {
                    path: PathBuf::from(r),
                    must_be_absent: false,
                })
                .collect(),
            mode: Some(DeleteMode::Hard),
            ..CleanPlan::default()
        }
    }

    fn trash_plan(roots: &[&str]) -> CleanPlan {
        CleanPlan {
            effects: roots
                .iter()
                .map(|r| Effect::Trash {
                    root: PathBuf::from(r),
                })
                .collect(),
            roots: roots
                .iter()
                .map(|r| Root {
                    path: PathBuf::from(r),
                    must_be_absent: false,
                })
                .collect(),
            mode: Some(DeleteMode::Trash),
            ..CleanPlan::default()
        }
    }

    fn worktree_plan(path: &str) -> CleanPlan {
        CleanPlan {
            effects: vec![Effect::GitWorktreeRemove {
                common_dir: PathBuf::from("/Users/s/c/app/.git"),
                path: PathBuf::from(path),
                force: false,
                stale_entry: false,
            }],
            roots: vec![Root {
                path: PathBuf::from(path),
                must_be_absent: false,
            }],
            ..CleanPlan::default()
        }
    }

    fn code(r: Result<SanityReport, BrotError>) -> ErrorCode {
        r.unwrap_err().code
    }

    /// P05-TS03 / TS13: step 6a records one manifest per root, in order,
    /// and `None` for a root that must be absent.
    #[test]
    fn ts03_manifests_follow_the_roots() {
        let w = World::new();
        w.fs.write("/Users/s/tmp/a/f", b"x").dir("/Users/s/tmp/b");
        let mut p = plan(&["/Users/s/tmp/a", "/Users/s/tmp/b"]);
        p.roots.push(Root {
            path: PathBuf::from("/Users/s/tmp/gone"),
            must_be_absent: true,
        });
        let r = w.run(&p).unwrap();
        let roots: Vec<_> = r.manifests.iter().map(|(p, _)| p.clone()).collect();
        assert_eq!(
            roots,
            ["/Users/s/tmp/a", "/Users/s/tmp/b", "/Users/s/tmp/gone"].map(PathBuf::from)
        );
        assert_eq!(r.manifests[0].1.as_ref().unwrap().entries.len(), 2);
        assert!(r.manifests[2].1.is_none());
        assert!(r.refusals.is_empty());
        // A root that must be absent but exists is a change: BROT509.
        w.fs.dir("/Users/s/tmp/gone");
        assert_eq!(code(w.run(&p)), ErrorCode::TargetChanged);
    }

    fn absent_plan(path: &str) -> CleanPlan {
        CleanPlan {
            roots: vec![Root {
                path: PathBuf::from(path),
                must_be_absent: true,
            }],
            ..CleanPlan::default()
        }
    }

    /// Review finding 1: a root that must be absent is absent when its
    /// parent or grandparent is missing; an unreadable parent, a file in
    /// place of the parent, and a present root still refuse.
    #[test]
    fn a_missing_ancestor_proves_a_root_absent() {
        let w = World::new();
        for p in [
            "/Users/s/tmp/gone",
            "/Users/s/tmp/batch/wt",
            "/Users/s/tmp/a/batch/wt",
        ] {
            let r = w.run(&absent_plan(p)).unwrap();
            assert_eq!(r.manifests, vec![(PathBuf::from(p), None)], "{p}");
        }
        w.fs.dir("/Users/s/tmp/locked")
            .unsearchable("/Users/s/tmp/locked");
        assert_eq!(
            code(w.run(&absent_plan("/Users/s/tmp/locked/wt"))),
            ErrorCode::Io
        );
        w.fs.file("/Users/s/tmp/plain");
        assert_eq!(
            code(w.run(&absent_plan("/Users/s/tmp/plain/wt"))),
            ErrorCode::Io
        );
        w.fs.dir("/Users/s/tmp/here/wt");
        assert_eq!(
            code(w.run(&absent_plan("/Users/s/tmp/here/wt"))),
            ErrorCode::TargetChanged
        );
        // A dangling symlink in place of the parent is not proof.
        w.fs.symlink("/Users/s/tmp/dangling", "/nowhere");
        assert!(w.run(&absent_plan("/Users/s/tmp/dangling/wt")).is_err());
    }

    /// P05-TS03: an escaping symlink is listed and refuses nothing; a link
    /// to a denied area is listed the same way, not `BROT505`.
    #[test]
    fn ts03_escaping_symlinks_are_collected() {
        let w = World::new();
        w.fs.dir("/Users/s/tmp/job/in")
            .file("/Users/s/tmp/job/in/f")
            .file("/Users/s/tmp/other")
            .dir("/usr/bin")
            .file("/usr/bin/python3")
            .symlink("/Users/s/tmp/job/ok", "in/f")
            .symlink("/Users/s/tmp/job/out", "../other")
            .symlink("/Users/s/tmp/job/py", "/usr/bin/python3")
            .symlink("/Users/s/tmp/job/dangling-in", "in/missing")
            .symlink("/Users/s/tmp/job/dangling-out", "/nowhere");
        let r = w.run(&plan(&["/Users/s/tmp/job"])).unwrap();
        assert!(r.refusals.is_empty(), "{:?}", r.refusals);
        assert_eq!(r.notes.len(), 1);
        assert!(r.notes[0].starts_with("3 escaping symlinks"), "{r:?}");
        let ev = r.notes[0].clone();
        assert_eq!(r.escaping_symlinks.len(), 3);
        for name in ["out", "py", "dangling-out"] {
            assert!(ev.contains(&format!("/job/{name} ->")), "{name}: {ev}");
        }
        for name in ["/job/ok ", "dangling-in"] {
            assert!(!ev.contains(name), "{name}: {ev}");
        }
        // A symlink root is not recursive: nothing is collected.
        w.fs.symlink("/Users/s/tmp/link", "/usr/bin/python3");
        let r = w.run(&plan(&["/Users/s/tmp/link"])).unwrap();
        assert!(r.escaping_symlinks.is_empty() && r.notes.is_empty());
    }

    /// Review N4: "inside the tree" is exact. On a case-sensitive volume a
    /// link to `../JOB/secret` escapes `job/`; on a case-insensitive one
    /// the same spelling resolves into the tree and does not.
    #[test]
    fn n4_escaping_is_decided_exactly() {
        let w = World::new();
        w.fs.write("/Users/s/tmp/job/secret", b"s")
            .write("/Users/s/tmp/JOB/secret", b"other")
            .symlink("/Users/s/tmp/job/l", "../JOB/secret")
            .symlink("/Users/s/tmp/job/gone", "../JOB/missing");
        let r = w.run(&plan(&["/Users/s/tmp/job"])).unwrap();
        let ev = r.escaping_symlinks.join("\n");
        assert!(ev.contains("/job/l ->"), "{ev}");
        assert!(ev.contains("/job/gone ->"), "{ev}");

        let mut w = World::new();
        w.fs = FakeFs::case_insensitive();
        w.fs.dir("/Users/s/.local/share/brot")
            .write("/Users/s/tmp/job/secret", b"s")
            .symlink("/Users/s/tmp/job/l", "../JOB/secret");
        let r = w.run(&plan(&["/Users/s/tmp/job"])).unwrap();
        assert!(r.refusals.is_empty(), "{r:?}");
    }

    /// Review 2, item 2: a link whose target cannot be resolved for a
    /// reason other than "missing" (here a symlink loop inside the tree,
    /// whose lexical targets lie inside it) counts as escaping.
    #[test]
    fn an_unresolvable_link_target_counts_as_escaping() {
        let w = World::new();
        w.fs.dir("/Users/s/tmp/job")
            .symlink("/Users/s/tmp/job/a", "b")
            .symlink("/Users/s/tmp/job/b", "a");
        let e = std::io::Error::from(std::io::ErrorKind::NotFound).kind();
        let got = w.fs_realpath_kind("/Users/s/tmp/job/a");
        assert_ne!(got, Some(e), "the loop must not read as missing");
        let r = w.run(&plan(&["/Users/s/tmp/job"])).unwrap();
        assert!(r.refusals.is_empty(), "{r:?}");
        assert_eq!(r.escaping_symlinks.len(), 2, "{r:?}");
    }

    /// Coordinator's decision: the work tree of a `--separate-git-dir`
    /// repository is a primary repository root, as a root and inside a
    /// tree; unprotecting it by exact path lets it through.
    #[test]
    fn a_separate_git_dir_work_tree_is_a_repository_root() {
        let w = World::new();
        w.fs.write("/Users/s/gitdata/HEAD", b"ref: refs/heads/main")
            .dir("/Users/s/gitdata/objects")
            .dir("/Users/s/gitdata/refs")
            .write("/Users/s/tmp/holder/repo/.git", b"gitdir: /Users/s/gitdata")
            .file("/Users/s/tmp/holder/repo/README");
        w.git.repo(FakeRepo {
            common_dir: PathBuf::from("/Users/s/gitdata"),
            worktrees: vec![PathBuf::from("/Users/s/tmp/holder/repo")],
            ..FakeRepo::default()
        });
        for root in ["/Users/s/tmp/holder", "/Users/s/tmp/holder/repo"] {
            let e = w.run(&plan(&[root])).unwrap_err();
            assert_eq!(e.code, ErrorCode::DenyList, "{root}");
            assert!(e.message.contains("primary repository root"), "{e:?}");
        }
        let mut c = Config::default();
        c.deny.unprotect = vec!["/Users/s/tmp/holder/repo".into()];
        assert!(w.run_with(&plan(&["/Users/s/tmp/holder"]), &c).is_ok());
    }

    /// Bare repositories: as the root itself or in `--mode hard` they stay
    /// hard `BROT505`; strictly below a reversible (`quarantine`/`trash`)
    /// directory root they raise `BROT506:nested-repository` (P25, D-F),
    /// and exact `deny.unprotect` lifts the rule completely.
    #[test]
    fn bare_repositories_refuse() {
        let w = World::new();
        w.fs.write(
            "/Users/s/tmp/holder/project.git/HEAD",
            b"ref: refs/heads/main",
        )
        .dir("/Users/s/tmp/holder/project.git/objects/ab")
        .dir("/Users/s/tmp/holder/project.git/refs/heads")
        .write("/Users/s/tmp/notes/HEAD", b"just a file")
        .dir("/Users/s/tmp/notes/refs");
        // Root IS the bare repo -> hard BROT505 in every mode.
        for p in [
            plan(&["/Users/s/tmp/holder/project.git"]),
            hard_plan(&["/Users/s/tmp/holder/project.git"]),
        ] {
            let e = w.run(&p).unwrap_err();
            assert_eq!(e.code, ErrorCode::DenyList);
            assert!(e.message.contains("bare repository"), "{e:?}");
        }
        // Nested bare repo in `--mode hard` -> hard BROT505.
        let e = w.run(&hard_plan(&["/Users/s/tmp/holder"])).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(e.message.contains("bare repository"), "{e:?}");
        // Nested bare repo in reversible `quarantine` / `trash` -> BROT506:nested-repository.
        for p in [
            plan(&["/Users/s/tmp/holder"]),
            trash_plan(&["/Users/s/tmp/holder"]),
        ] {
            let r = w.run(&p).unwrap();
            assert_eq!(r.refusals.len(), 1, "{r:?}");
            assert_eq!(r.refusals[0].key, RefusalKey::NestedRepository);
            assert_eq!(r.nested_repos.len(), 1);
            assert_eq!(r.nested_repos[0].kind, NestedRepoKind::Bare);
        }
        assert!(w.run(&plan(&["/Users/s/tmp/notes"])).is_ok());
        let mut c = Config::default();
        c.deny.unprotect = vec!["/Users/s/tmp/holder/project.git".into()];
        let r = w.run_with(&plan(&["/Users/s/tmp/holder"]), &c).unwrap();
        assert!(
            r.refusals.is_empty(),
            "exact unprotect lifts even BROT506: {r:?}"
        );
        assert!(w.run_with(&hard_plan(&["/Users/s/tmp/holder"]), &c).is_ok());
        // Unprotect is exact: another case lifts nothing.
        c.deny.unprotect = vec!["/Users/s/tmp/holder/Project.git".into()];
        assert_eq!(
            code(w.run_with(&hard_plan(&["/Users/s/tmp/holder"]), &c)),
            ErrorCode::DenyList
        );
        let r = w.run_with(&plan(&["/Users/s/tmp/holder"]), &c).unwrap();
        assert_eq!(r.refusals[0].key, RefusalKey::NestedRepository);
    }

    /// P05-TS03 (updated for P25 D-F): deny-list entries refuse at the root and
    /// inside the tree; strictly nested checkouts refuse with `BROT505` in hard
    /// mode and raise `BROT506:nested-repository` in reversible `quarantine` mode.
    #[test]
    fn ts03_deny_entries_refuse_roots_and_entries() {
        let w = World::new();
        w.fs.file("/Users/s/c/app/.git/HEAD")
            .dir("/Users/s/c/app/.git/objects")
            .dir("/Users/s/c/app/.git/refs")
            .dir("/Users/s/tmp/job/.brot")
            .dir("/Users/s/tmp/q/.brot-quarantine-501")
            .file("/Users/s/tmp/holds/app/.git/HEAD")
            .dir("/Users/s/tmp/holds/app/.git/objects")
            .dir("/Users/s/tmp/holds/app/.git/refs");
        for root in [
            "/Users/s",
            "/Users/s/c/app",
            "/Users/s/c/app/.git",
            "/Users/s/c/app/.git/objects",
            "/Users/s/.local/share/brot",
            "/Users/s/tmp/q",
        ] {
            assert_eq!(code(w.run(&plan(&[root]))), ErrorCode::DenyList, "{root}");
        }
        // Strictly nested repo: hard mode -> BROT505, reversible quarantine -> BROT506:nested-repository.
        assert_eq!(
            code(w.run(&hard_plan(&["/Users/s/tmp/holds"]))),
            ErrorCode::DenyList
        );
        let r = w.run(&plan(&["/Users/s/tmp/holds"])).unwrap();
        assert_eq!(r.refusals.len(), 1);
        assert_eq!(r.refusals[0].key, RefusalKey::NestedRepository);
        // A `.brot` directory inside the tree is an ordinary directory
        // unless this run loaded its config (owner decision 2026-11-15,
        // P14); the loaded one refuses at any letter case.
        assert!(w.run(&plan(&["/Users/s/tmp/job"])).is_ok());
        let mut w = w;
        w.env
            .config_paths
            .push(PathBuf::from("/Users/s/TMP/job/.BROT"));
        assert_eq!(
            code(w.run(&plan(&["/Users/s/tmp/job"]))),
            ErrorCode::DenyList
        );
    }

    /// P14 loose end 1: a walk that reaches the `.brot/` of the project
    /// config this run loaded refuses saying so, with the hint to run from
    /// elsewhere; any other deny prefix gives no such hint.
    #[test]
    fn the_loaded_project_config_refusal_says_why_and_how_out() {
        let w = World::new();
        w.fs.dir("/Users/s/tmp/job/.brot")
            .file("/Users/s/tmp/job/.brot/brot_config.toml");
        let mut c = Config::default();
        c.sources.project = Some(PathBuf::from("/Users/s/tmp/job/.brot/brot_config.toml"));
        let e = w.run_with(&plan(&["/Users/s/tmp/job"]), &c).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(
            e.message.contains("this run's project config"),
            "{}",
            e.message
        );
        assert_eq!(
            e.hint.as_deref(),
            Some(
                "run it from outside this project directory (its .brot/ is this run's project config)"
            )
        );
        let mut c = Config::default();
        c.deny.prefixes = vec!["/Users/s/tmp/job/.brot".to_owned()];
        let e = w.run_with(&plan(&["/Users/s/tmp/job"]), &c).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert_eq!(e.hint, None, "{}", e.message);
    }

    /// P05-TS03: a quarantine destination is not a deletion source, so a
    /// default-mode clean whose capture goes to `<db-dir>/quarantine/`
    /// passes.
    #[test]
    fn ts03_the_quarantine_destination_is_not_checked() {
        let w = World::new();
        w.fs.file("/Users/s/tmp/out.csv");
        let mut p = plan(&["/Users/s/tmp/out.csv"]);
        p.captures.push(crate::clean::PlannedCapture {
            root: PathBuf::from("/Users/s/tmp/out.csv"),
            area: crate::clean::AreaKind::Central,
            area_dir: w.env.central_area(),
            machine_id: "m".into(),
        });
        assert!(w.run(&p).is_ok());
    }

    /// P05-TS03: `deny.unprotect` of a primary repository root lets a clean
    /// of that root through, its git directory included.
    #[test]
    fn ts03_unprotecting_a_repository_root_lets_its_clean_through() {
        let w = World::new();
        w.fs.write("/Users/s/c/old-clone/.git/HEAD", b"ref")
            .dir("/Users/s/c/old-clone/.git/objects")
            .dir("/Users/s/c/old-clone/.git/refs")
            .file("/Users/s/c/old-clone/README");
        let p = plan(&["/Users/s/c/old-clone"]);
        assert_eq!(code(w.run(&p)), ErrorCode::DenyList);
        let mut c = Config::default();
        c.deny.unprotect = vec!["/Users/s/c/old-clone".into()];
        let r = w.run_with(&p, &c).unwrap();
        assert_eq!(r.manifests[0].1.as_ref().unwrap().entries.len(), 6);
    }

    /// P05-TS03: a root that is a mount point, a tree with a mounted
    /// descendant, a same-device bind mount (directory or file, by the
    /// table and by the mount ID), and an unreadable table for a recursive
    /// root each refuse with `BROT505`.
    #[test]
    fn ts03_mounts_refuse() {
        let w = World::new();
        w.fs.dir("/Users/s/tmp/vol").volume("/Users/s/tmp/vol", 77);
        assert_eq!(
            code(w.run(&plan(&["/Users/s/tmp/vol"]))),
            ErrorCode::DenyList
        );
        w.fs.dir("/Users/s/tmp/tree/m")
            .volume("/Users/s/tmp/tree/m", 78);
        assert_eq!(
            code(w.run(&plan(&["/Users/s/tmp/tree"]))),
            ErrorCode::DenyList
        );
        w.fs.dir("/Users/s/tmp/bd/d")
            .bind_mount("/Users/s/tmp/bd/d");
        w.fs.write("/Users/s/tmp/bf/f", b"x")
            .bind_mount("/Users/s/tmp/bf/f");
        for root in ["/Users/s/tmp/bd", "/Users/s/tmp/bf", "/Users/s/tmp/bf/f"] {
            assert_eq!(code(w.run(&plan(&[root]))), ErrorCode::DenyList, "{root}");
        }

        let w = World::new();
        w.fs.linux_mount_ids()
            .write("/Users/s/tmp/bf/f", b"x")
            .bind_mount("/Users/s/tmp/bf/f")
            .mount_table_unreadable();
        // A file root needs no table, but its mount ID differs from its
        // parent's, so the bind mount is still caught.
        assert_eq!(
            code(w.run(&plan(&["/Users/s/tmp/bf/f"]))),
            ErrorCode::DenyList
        );
        w.fs.write("/Users/s/tmp/plain", b"x")
            .dir("/Users/s/tmp/dir");
        assert!(w.run(&plan(&["/Users/s/tmp/plain"])).is_ok());
        assert_eq!(
            code(w.run(&plan(&["/Users/s/tmp/dir"]))),
            ErrorCode::DenyList
        );
    }

    fn repo(w: &World) {
        w.fs.dir("/Users/s/c/app/.git/worktrees/wt")
            .file("/Users/s/c/app/.git/worktrees/wt/commondir")
            .dir("/Users/s/c/app/.git/worktrees/nested")
            .file("/Users/s/c/app/.git/worktrees/nested/commondir")
            .dir("/Users/s/c/app/.git/modules/sub")
            .dir("/Users/s/tmp/wt")
            .file("/Users/s/tmp/wt/.git")
            .dir("/Users/s/tmp/wt/.claude/worktrees/nested")
            .file("/Users/s/tmp/wt/.claude/worktrees/nested/.git")
            .dir("/Users/s/tmp/holder/sub")
            .file("/Users/s/tmp/holder/sub/.git");
        w.git.repo(FakeRepo {
            common_dir: PathBuf::from("/Users/s/c/app/.git"),
            worktrees: vec![
                PathBuf::from("/Users/s/c/app"),
                PathBuf::from("/Users/s/tmp/wt"),
                PathBuf::from("/Users/s/tmp/wt/.claude/worktrees/nested"),
            ],
            ..FakeRepo::default()
        });
        // `holder/sub` is a submodule: git names a git dir without
        // `commondir` for it.
        w.git.repo(FakeRepo {
            common_dir: PathBuf::from("/Users/s/c/app/.git/modules/sub"),
            worktrees: vec![PathBuf::from("/Users/s/tmp/holder/sub")],
            ..FakeRepo::default()
        });
    }

    /// P05-TS03: a directory object that is itself a linked worktree, one
    /// contained in a directory plan, and one nested below a worktree
    /// plan's root refuse with `BROT505`; the worktree plan's own root and
    /// a submodule do not.
    #[test]
    fn ts03_linked_worktrees_refuse_outside_their_own_plan() {
        let w = World::new();
        repo(&w);
        // The worktree itself, as a directory object.
        let e = w
            .run(&plan(&["/Users/s/tmp/wt/.claude/worktrees/nested"]))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(e.message.contains("only as a worktree object"), "{e:?}");
        // Inside a directory plan.
        let e = w.run(&plan(&["/Users/s/tmp"])).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        // Nested below a worktree plan's root.
        let e = w.run(&worktree_plan("/Users/s/tmp/wt")).unwrap_err();
        assert!(e.message.contains("lies inside it"), "{e:?}");
        assert!(e.message.contains("nested"), "{e:?}");
        // Without the nested one, the worktree plan passes.
        w.fs.remove("/Users/s/tmp/wt/.claude");
        assert!(w.run(&worktree_plan("/Users/s/tmp/wt")).is_ok());
        // A submodule below a root is not a linked worktree.
        assert!(w.run(&plan(&["/Users/s/tmp/holder"])).is_ok());
    }

    /// P25-TS02: Stage 6d collects all independent denials, collapses `.git/**`
    /// descendants onto their owning repo root, preserves independent denials
    /// inside the same subtree, caps at 20 + "and N more", attaches structured
    /// JSON `details`, and never emits `--force-agent`/`--override` hints.
    #[test]
    fn p25_ts02_grouped_denials_collapse_dot_git_and_preserve_independent_denials() {
        let w = World::new();
        // Two non-ignored primary repos inside a worktree, each with many `.git/` files,
        // plus an independent deny.prefixes entry and a quarantine area inside the first repo.
        w.fs.dir("/Users/s/c/app/.git/worktrees/wt")
            .file("/Users/s/c/app/.git/worktrees/wt/commondir")
            .dir("/Users/s/tmp/wt")
            .file("/Users/s/tmp/wt/.git")
            .dir("/Users/s/tmp/wt/repo-a/.git/objects/ab")
            .file("/Users/s/tmp/wt/repo-a/.git/HEAD")
            .file("/Users/s/tmp/wt/repo-a/.git/objects/ab/deadbeef")
            .file("/Users/s/tmp/wt/repo-a/.git/refs/heads/main")
            .dir("/Users/s/tmp/wt/repo-a/secret")
            .file("/Users/s/tmp/wt/repo-a/secret/key")
            .dir("/Users/s/tmp/wt/repo-a/.brot-quarantine-501/item")
            .dir("/Users/s/tmp/wt/repo-b/.git/objects")
            .dir("/Users/s/tmp/wt/repo-b/.git/refs")
            .file("/Users/s/tmp/wt/repo-b/.git/HEAD");
        w.git.repo(FakeRepo {
            common_dir: PathBuf::from("/Users/s/c/app/.git"),
            worktrees: vec![
                PathBuf::from("/Users/s/c/app"),
                PathBuf::from("/Users/s/tmp/wt"),
            ],
            ..FakeRepo::default()
        });
        let mut c = Config::default();
        c.deny.prefixes = vec!["/Users/s/tmp/wt/repo-a/secret".to_owned()];

        let e = w
            .run_with(&worktree_plan("/Users/s/tmp/wt"), &c)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        // Must report BOTH repos and BOTH independent non-repo denials (4 items total),
        // without flooding `.git/HEAD`, `.git/objects/ab/deadbeef`, etc.
        let details = e.details.as_ref().expect("grouped BROT505 carries details");
        assert_eq!(details.total, 4, "{details:?}\nmsg: {}", e.message);
        assert_eq!(details.denials.len(), 4, "{details:?}");
        assert!(
            e.message.contains("/Users/s/tmp/wt/repo-a"),
            "{}",
            e.message
        );
        assert!(
            e.message.contains("/Users/s/tmp/wt/repo-b"),
            "{}",
            e.message
        );
        assert!(
            e.message.contains("/Users/s/tmp/wt/repo-a/secret"),
            "{}",
            e.message
        );
        assert!(e.message.contains(".brot-quarantine-501"), "{}", e.message);
        assert!(
            !e.message.contains("deadbeef"),
            "must collapse .git/** onto owning repo: {}",
            e.message
        );
        assert!(details.reasons.contains(&"primary-repository".to_owned()));
        assert!(details.reasons.contains(&"protected-prefix".to_owned()));
        assert!(details.reasons.contains(&"quarantine-area".to_owned()));
        if let Some(h) = &e.hint {
            assert!(
                !h.contains("--force-agent"),
                "no override hint on BROT505: {h}"
            );
            assert!(
                !h.contains("--override"),
                "no override hint on BROT505: {h}"
            );
        }
    }

    /// P25-TS02: more than 20 independent denials cap display at 20 + "and N more"
    /// while recording the exact total in `details.total`.
    #[test]
    fn p25_ts02_grouped_denials_cap_at_twenty() {
        let w = World::new();
        w.fs.dir("/Users/s/c/app/.git/worktrees/wt")
            .file("/Users/s/c/app/.git/worktrees/wt/commondir")
            .dir("/Users/s/tmp/wt")
            .file("/Users/s/tmp/wt/.git");
        for i in 0..25 {
            w.fs.dir(format!("/Users/s/tmp/wt/r{i:02}/.git/objects"))
                .dir(format!("/Users/s/tmp/wt/r{i:02}/.git/refs"))
                .file(format!("/Users/s/tmp/wt/r{i:02}/.git/HEAD"));
        }
        w.git.repo(FakeRepo {
            common_dir: PathBuf::from("/Users/s/c/app/.git"),
            worktrees: vec![
                PathBuf::from("/Users/s/c/app"),
                PathBuf::from("/Users/s/tmp/wt"),
            ],
            ..FakeRepo::default()
        });
        let e = w.run(&worktree_plan("/Users/s/tmp/wt")).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        let details = e.details.as_ref().expect("details present");
        assert_eq!(details.total, 25);
        assert_eq!(details.denials.len(), 20);
        assert!(
            e.message.contains("and 5 more"),
            "expected cap suffix: {}",
            e.message
        );
    }

    /// P25-TS02: `.GIT` (uppercase) file inside a tree is matched ASCII
    /// case-insensitively and refused with `BROT505` on both case-sensitive
    /// and case-insensitive filesystems (fixes `sanity.rs:195` latent bug).
    #[test]
    fn p25_ts02_uppercase_git_file_is_detected_case_insensitively() {
        // Case-sensitive filesystem: `.GIT` cannot be confirmed by git -> fail closed BROT505.
        let w = World::new();
        w.fs.dir("/Users/s/tmp/holder/nested")
            .write("/Users/s/tmp/holder/nested/.GIT", b"gitdir: /elsewhere");
        let e = w.run(&plan(&["/Users/s/tmp/holder"])).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList, "{e:?}");
        let details = e.details.as_ref().expect("details");
        assert!(
            details.reasons.contains(&"unconfirmed-git-file".to_owned()),
            "{details:?}"
        );

        // Case-insensitive filesystem: `.GIT` resolves as a linked worktree -> BROT505.
        let mut w = World::new();
        w.fs = FakeFs::case_insensitive();
        w.fs.dir("/Users/s/.local/share/brot")
            .dir("/Users/s/c/app/.git/worktrees/nested")
            .file("/Users/s/c/app/.git/worktrees/nested/commondir")
            .dir("/Users/s/tmp/holder/nested")
            .write(
                "/Users/s/tmp/holder/nested/.GIT",
                b"gitdir: /Users/s/c/app/.git/worktrees/nested",
            );
        w.git.repo(FakeRepo {
            common_dir: PathBuf::from("/Users/s/c/app/.git"),
            worktrees: vec![
                PathBuf::from("/Users/s/c/app"),
                PathBuf::from("/Users/s/tmp/holder/nested"),
            ],
            ..FakeRepo::default()
        });
        let e = w.run(&plan(&["/Users/s/tmp/holder"])).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList, "{e:?}");
        let details = e.details.as_ref().expect("details");
        assert!(
            details.reasons.contains(&"linked-worktree".to_owned()),
            "{details:?}"
        );
    }

    /// Helper: build a live worktree plan with explicit `ignored_exact` entries.
    fn ignored_worktree_plan(path: &str, ignored: &[&[u8]]) -> CleanPlan {
        let mut p = worktree_plan(path);
        p.ignored_exact = Some(ignored.iter().map(|s| (*s).to_vec()).collect());
        p
    }

    /// Helper: seed a SwiftPM-like outer repo + live worktree with optional
    /// sibling worktrees and inner repos (registered first for `FakeGit`).
    fn swiftpm_world(siblings: &[&str], inner_repos: &[FakeRepo]) -> World {
        let w = World::new();
        for r in inner_repos {
            w.git.repo(r.clone());
        }
        w.fs.dir("/Users/s/c/app/.git/worktrees/wt1")
            .file("/Users/s/c/app/.git/worktrees/wt1/commondir")
            .dir("/Users/s/tmp/wt1")
            .file("/Users/s/tmp/wt1/.git");
        let mut listing = String::from(
            "worktree /Users/s/c/app\0HEAD 1111111111111111111111111111111111111111\0\0",
        );
        listing.push_str(
            "worktree /Users/s/tmp/wt1\0HEAD 1111111111111111111111111111111111111111\0\0",
        );
        let mut wts = vec![
            PathBuf::from("/Users/s/c/app"),
            PathBuf::from("/Users/s/tmp/wt1"),
        ];
        for s in siblings {
            listing.push_str(&format!(
                "worktree {s}\0HEAD 1111111111111111111111111111111111111111\0\0"
            ));
            wts.push(PathBuf::from(s));
        }
        w.run
            .on(&["worktree", "list"], crate::ports::GitOutput::ok(listing));
        w.git.repo(FakeRepo {
            common_dir: PathBuf::from("/Users/s/c/app/.git"),
            worktrees: wts,
            ..FakeRepo::default()
        });
        w
    }

    /// P25-TS03: gitignored checkout + nested submodule + bare mirror inside a
    /// live worktree raise `BROT506:ignored-repository` with structured
    /// inventory, while independent `deny.prefixes` or `.brot-quarantine-*`
    /// inside that ignored repo still refuse with hard `BROT505`.
    #[test]
    fn p25_ts03_ignored_checkout_bare_and_nested_submodule_raise_ignored_repository() {
        let w = swiftpm_world(
            &[],
            &[FakeRepo {
                common_dir: PathBuf::from(
                    "/Users/s/tmp/wt1/.build/SourcePackages/checkouts/GRDB/.git/modules/SQLiteCustom/src",
                ),
                worktrees: vec![PathBuf::from(
                    "/Users/s/tmp/wt1/.build/SourcePackages/checkouts/GRDB/SQLiteCustom/src",
                )],
                ..FakeRepo::default()
            }],
        );
        // Checkout + nested submodule.
        w.fs.write(
            "/Users/s/tmp/wt1/.build/SourcePackages/checkouts/GRDB/.git/HEAD",
            b"ref: refs/heads/main",
        )
        .dir("/Users/s/tmp/wt1/.build/SourcePackages/checkouts/GRDB/.git/objects")
        .dir("/Users/s/tmp/wt1/.build/SourcePackages/checkouts/GRDB/.git/refs")
        .write(
            "/Users/s/tmp/wt1/.build/SourcePackages/checkouts/GRDB/.git/modules/SQLiteCustom/src/HEAD",
            b"ref: refs/heads/main",
        )
        .dir("/Users/s/tmp/wt1/.build/SourcePackages/checkouts/GRDB/.git/modules/SQLiteCustom/src/objects")
        .dir("/Users/s/tmp/wt1/.build/SourcePackages/checkouts/GRDB/.git/modules/SQLiteCustom/src/refs")
        .write(
            "/Users/s/tmp/wt1/.build/SourcePackages/checkouts/GRDB/SQLiteCustom/src/.git",
            b"gitdir: ../../.git/modules/SQLiteCustom/src\n",
        )
        // Internal self-contained alternates pointing to sibling mirror in SAME worktree: allowed!
        .write(
            "/Users/s/tmp/wt1/.build/SourcePackages/checkouts/GRDB/.git/objects/info/alternates",
            b"/Users/s/tmp/wt1/.build/SourcePackages/repositories/GRDB-abc/objects\n",
        )
        // Bare mirror.
        .write(
            "/Users/s/tmp/wt1/.build/SourcePackages/repositories/GRDB-abc/HEAD",
            b"ref: refs/heads/main",
        )
        .dir("/Users/s/tmp/wt1/.build/SourcePackages/repositories/GRDB-abc/objects")
        .dir("/Users/s/tmp/wt1/.build/SourcePackages/repositories/GRDB-abc/refs");

        let p = ignored_worktree_plan("/Users/s/tmp/wt1", &[b".build/"]);
        let r = w.run(&p).unwrap();
        assert_eq!(r.refusals.len(), 1, "{r:?}");
        assert_eq!(r.refusals[0].key, RefusalKey::IgnoredRepository);
        assert_eq!(r.nested_repos.len(), 2, "{:#?}", r.nested_repos);
        assert_eq!(
            r.nested_repos[0].rel_path,
            ".build/SourcePackages/checkouts/GRDB"
        );
        assert_eq!(r.nested_repos[0].kind, NestedRepoKind::Checkout);
        assert_eq!(r.nested_repos[0].ignored_dir.as_deref(), Some(".build/"));
        assert_eq!(r.nested_repos[0].submodules, vec!["SQLiteCustom/src"]);
        assert_eq!(
            r.nested_repos[1].rel_path,
            ".build/SourcePackages/repositories/GRDB-abc"
        );
        assert_eq!(r.nested_repos[1].kind, NestedRepoKind::Bare);

        // An independent `deny.prefixes` inside the ignored repo STILL hard-blocks BROT505.
        w.fs.file("/Users/s/tmp/wt1/.build/SourcePackages/checkouts/GRDB/secret/key");
        let mut c = Config::default();
        c.deny.prefixes =
            vec!["/Users/s/tmp/wt1/.build/SourcePackages/checkouts/GRDB/secret".to_owned()];
        let e = w.run_with(&p, &c).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList, "{e:?}");
        assert!(e.message.contains("secret"), "{}", e.message);

        // A `.brot-quarantine-501` inside the ignored repo STILL hard-blocks BROT505.
        w.fs.dir("/Users/s/tmp/wt1/.build/SourcePackages/checkouts/GRDB/.brot-quarantine-501");
        let e = w.run(&p).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList, "{e:?}");
        assert!(e.message.contains(".brot-quarantine-501"), "{}", e.message);
    }

    /// P25-TS03: every hard hazard stays `BROT505` (wrong-case ignore,
    /// non-ignored repo, non-empty `worktrees/`, paused operation, paused or
    /// erroring `reftable/`, unaccounted `modules/`, `--separate-git-dir`,
    /// nested linked worktree).
    #[test]
    fn p25_ts03_nested_repo_hazards_stay_hard_brot505() {
        // 1. Non-ignored and wrong-case ignore stay hard BROT505.
        let w = swiftpm_world(&[], &[]);
        w.fs.write("/Users/s/tmp/wt1/.BUILD/pkg/.git/HEAD", b"ref")
            .dir("/Users/s/tmp/wt1/.BUILD/pkg/.git/objects")
            .dir("/Users/s/tmp/wt1/.BUILD/pkg/.git/refs");
        let e = w
            .run(&ignored_worktree_plan("/Users/s/tmp/wt1", &[b".build/"]))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(
            e.details
                .as_ref()
                .unwrap()
                .reasons
                .contains(&"primary-repository".to_owned())
        );

        // 2. Non-empty `worktrees/` inside ignored repo -> hard BROT505 hazard.
        let w = swiftpm_world(&[], &[]);
        w.fs.write("/Users/s/tmp/wt1/.build/pkg/.git/HEAD", b"ref")
            .dir("/Users/s/tmp/wt1/.build/pkg/.git/objects")
            .dir("/Users/s/tmp/wt1/.build/pkg/.git/refs")
            .write(
                "/Users/s/tmp/wt1/.build/pkg/.git/worktrees/other/gitdir",
                b"/elsewhere/.git\n",
            );
        let e = w
            .run(&ignored_worktree_plan("/Users/s/tmp/wt1", &[b".build/"]))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(e.message.contains("linked worktree"), "{}", e.message);
        assert!(
            e.details
                .as_ref()
                .unwrap()
                .reasons
                .contains(&"repository-hazard".to_owned())
        );

        // 3. Paused MERGE_HEAD inside ignored repo -> hard BROT505 hazard.
        let w = swiftpm_world(&[], &[]);
        w.fs.write("/Users/s/tmp/wt1/.build/pkg/.git/HEAD", b"ref")
            .dir("/Users/s/tmp/wt1/.build/pkg/.git/objects")
            .dir("/Users/s/tmp/wt1/.build/pkg/.git/refs")
            .file("/Users/s/tmp/wt1/.build/pkg/.git/MERGE_HEAD");
        let e = w
            .run(&ignored_worktree_plan("/Users/s/tmp/wt1", &[b".build/"]))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(e.message.contains("merge"), "{}", e.message);

        // 4. Unaccounted repository inside `.git/modules/orphan` -> hard BROT505 hazard.
        let w = swiftpm_world(&[], &[]);
        w.fs.write("/Users/s/tmp/wt1/.build/pkg/.git/HEAD", b"ref")
            .dir("/Users/s/tmp/wt1/.build/pkg/.git/objects")
            .dir("/Users/s/tmp/wt1/.build/pkg/.git/refs")
            .write(
                "/Users/s/tmp/wt1/.build/pkg/.git/modules/orphan/HEAD",
                b"ref",
            );
        let e = w
            .run(&ignored_worktree_plan("/Users/s/tmp/wt1", &[b".build/"]))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(e.message.contains("unaccounted"), "{}", e.message);

        // 5. Paused reftable pseudo-ref -> hard BROT505 hazard; clean reftable -> BROT506.
        let w = swiftpm_world(&[], &[]);
        w.fs.write("/Users/s/tmp/wt1/.build/pkg/.git/HEAD", b"ref")
            .dir("/Users/s/tmp/wt1/.build/pkg/.git/objects")
            .dir("/Users/s/tmp/wt1/.build/pkg/.git/refs")
            .dir("/Users/s/tmp/wt1/.build/pkg/.git/reftable");
        w.run.on(
            &["show-ref", "--exists", "REVERT_HEAD"],
            crate::ports::GitOutput::ok(""),
        );
        w.run.on(
            &["show-ref", "--exists"],
            crate::ports::GitOutput {
                end: crate::ports::GitEnd::Exit(2),
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
        );
        let e = w
            .run(&ignored_worktree_plan("/Users/s/tmp/wt1", &[b".build/"]))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(e.message.contains("REVERT_HEAD"), "{}", e.message);

        let w = swiftpm_world(&[], &[]);
        w.fs.write("/Users/s/tmp/wt1/.build/pkg/.git/HEAD", b"ref")
            .dir("/Users/s/tmp/wt1/.build/pkg/.git/objects")
            .dir("/Users/s/tmp/wt1/.build/pkg/.git/refs")
            .dir("/Users/s/tmp/wt1/.build/pkg/.git/reftable");
        w.run.on(
            &["show-ref", "--exists"],
            crate::ports::GitOutput {
                end: crate::ports::GitEnd::Exit(2),
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
        );
        let r = w
            .run(&ignored_worktree_plan("/Users/s/tmp/wt1", &[b".build/"]))
            .unwrap();
        assert_eq!(r.refusals[0].key, RefusalKey::IgnoredRepository);

        // 6. `--separate-git-dir` inside `.build/` stays hard BROT505.
        let w = swiftpm_world(
            &[],
            &[FakeRepo {
                common_dir: PathBuf::from("/Users/s/sepdata"),
                worktrees: vec![PathBuf::from("/Users/s/tmp/wt1/.build/sep")],
                ..FakeRepo::default()
            }],
        );
        w.fs.write("/Users/s/sepdata/HEAD", b"ref")
            .dir("/Users/s/sepdata/objects")
            .dir("/Users/s/sepdata/refs")
            .write(
                "/Users/s/tmp/wt1/.build/sep/.git",
                b"gitdir: /Users/s/sepdata\n",
            );
        let e = w
            .run(&ignored_worktree_plan("/Users/s/tmp/wt1", &[b".build/"]))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(
            e.details
                .as_ref()
                .unwrap()
                .reasons
                .contains(&"separate-git-dir".to_owned())
        );
    }

    /// P25-TS03: a surviving sibling worktree whose `objects/info/alternates`
    /// borrows from a nested repository refuses with hard `BROT505` naming the
    /// borrower and giving an actionable hint (never `--force-agent`/`--override`).
    #[test]
    fn p25_ts03_surviving_sibling_alternates_borrower_refuses_hard_brot505() {
        let w = swiftpm_world(&["/Users/s/tmp/wt2"], &[]);
        w.fs.write(
            "/Users/s/tmp/wt1/.build/SourcePackages/repositories/GRDB-abc/HEAD",
            b"ref: refs/heads/main",
        )
        .dir("/Users/s/tmp/wt1/.build/SourcePackages/repositories/GRDB-abc/objects")
        .dir("/Users/s/tmp/wt1/.build/SourcePackages/repositories/GRDB-abc/refs")
        // Surviving sibling wt2 borrows from wt1's bare mirror!
        .dir("/Users/s/tmp/wt2/.build/SourcePackages/checkouts/GRDB/.git/objects/info")
        .write(
            "/Users/s/tmp/wt2/.build/SourcePackages/checkouts/GRDB/.git/objects/info/alternates",
            b"/Users/s/tmp/wt1/.build/SourcePackages/repositories/GRDB-abc/objects\n",
        );
        let p = ignored_worktree_plan("/Users/s/tmp/wt1", &[b".build/"]);
        let e = w.run(&p).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList, "{e:?}");
        assert!(e.message.contains("/Users/s/tmp/wt2"), "{}", e.message);
        assert!(e.message.contains("alternates"), "{}", e.message);
        let details = e.details.as_ref().expect("details");
        assert!(details.reasons.contains(&"alternates-borrower".to_owned()));
        let hint = e.hint.as_deref().expect("borrower hint");
        assert!(hint.contains("batch") || hint.contains("first"), "{hint}");
        assert!(!hint.contains("--override"), "{hint}");
        assert!(!hint.contains("--force-agent"), "{hint}");

        // When wt2 is assumed removed in a `--dry-run` batch, wt1 reaches BROT506
        // and records wt2 in `assumed_batch_borrowers`.
        let deny = DenyList::build(&w.env, &Config::default()).unwrap();
        let ctx = SanityContext {
            registered_peers: Vec::new(),
            dry_run_assumed_removed: vec![PathBuf::from("/Users/s/tmp/wt2")],
            caller_cwd: None,
        };
        let r = run_with_context(&p, &w.ports(), &deny, &ctx).unwrap();
        assert_eq!(r.refusals[0].key, RefusalKey::IgnoredRepository);
        assert_eq!(
            r.assumed_batch_borrowers,
            vec![PathBuf::from("/Users/s/tmp/wt2")]
        );
    }

    /// P25-TS04: reversible directory plans (`quarantine`/`trash`) raise
    /// `BROT506:nested-repository` ONLY for strictly nested clean repos; hazards
    /// and root-is-repo and `--mode hard` stay hard `BROT505`.
    #[test]
    fn p25_ts04_directory_nested_repo_hazards_and_hard_mode_stay_brot505() {
        let w = World::new();
        w.fs.write("/Users/s/tmp/dir/nested/.git/HEAD", b"ref")
            .dir("/Users/s/tmp/dir/nested/.git/objects")
            .dir("/Users/s/tmp/dir/nested/.git/refs");
        // Clean nested repo in quarantine/trash -> BROT506:nested-repository.
        for p in [
            plan(&["/Users/s/tmp/dir"]),
            trash_plan(&["/Users/s/tmp/dir"]),
        ] {
            let r = w.run(&p).unwrap();
            assert_eq!(r.refusals.len(), 1);
            assert_eq!(r.refusals[0].key, RefusalKey::NestedRepository);
        }
        // `--mode hard` -> hard BROT505.
        assert_eq!(
            code(w.run(&hard_plan(&["/Users/s/tmp/dir"]))),
            ErrorCode::DenyList
        );
        // Root IS the repo -> hard BROT505 even in quarantine/trash.
        assert_eq!(
            code(w.run(&plan(&["/Users/s/tmp/dir/nested"]))),
            ErrorCode::DenyList
        );
        assert_eq!(
            code(w.run(&trash_plan(&["/Users/s/tmp/dir/nested"]))),
            ErrorCode::DenyList
        );
        // Add a paused merge hazard -> hard BROT505 even in quarantine!
        w.fs.file("/Users/s/tmp/dir/nested/.git/MERGE_HEAD");
        let e = w.run(&plan(&["/Users/s/tmp/dir"])).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(e.message.contains("merge"), "{}", e.message);
    }

    /// Review Thread 5: uppercase `.GIT` directory at the plan root must stay a
    /// hard `BROT505` on a case-sensitive filesystem (never skipped as a metadata
    /// descendant or converted to `BROT506:nested-repository`), while exact
    /// `deny.unprotect` on the root still lifts it.
    #[test]
    fn p25_review_uppercase_dot_git_at_plan_root_stays_hard_brot505() {
        let w = World::new(); // case-sensitive FakeFs
        w.fs.write("/Users/s/tmp/repo/.GIT/HEAD", b"ref: refs/heads/main\n")
            .dir("/Users/s/tmp/repo/.GIT/objects")
            .dir("/Users/s/tmp/repo/.GIT/refs");
        for p in [
            plan(&["/Users/s/tmp/repo"]),
            trash_plan(&["/Users/s/tmp/repo"]),
        ] {
            let e = w.run(&p).unwrap_err();
            assert_eq!(e.code, ErrorCode::DenyList, "{e:?}");
            let details = e.details.as_ref().expect("details present");
            assert!(
                details.reasons.contains(&"repository-metadata".to_owned()),
                "{details:?}"
            );
            assert!(
                e.message.contains("/Users/s/tmp/repo/.GIT"),
                "{}",
                e.message
            );
        }

        // Exact `deny.unprotect` on the root lifts the root `.GIT` metadata rule,
        // matching `deny.rs`.
        let mut c = Config::default();
        c.deny.unprotect = vec!["/Users/s/tmp/repo".to_owned()];
        assert!(w.run_with(&plan(&["/Users/s/tmp/repo"]), &c).is_ok());
    }

    /// Review Additional Comment #1: in a multi-root plan where root 1 matches
    /// `deny.paths` and root 2 contains a `deny.prefixes` entry, both
    /// `run_with_context` and `reverify_with_manifests` combine root and entry
    /// denials instead of returning early after root 1.
    #[test]
    fn p25_review_multi_root_combines_root_and_entry_denials() {
        let w = World::new();
        w.fs.dir("/Users/s/tmp/r1")
            .file("/Users/s/tmp/r1/a.txt")
            .dir("/Users/s/tmp/r2/secret")
            .file("/Users/s/tmp/r2/secret/k");
        let mut c = Config::default();
        c.deny.paths = vec!["/Users/s/tmp/r1".to_owned()];
        c.deny.prefixes = vec!["/Users/s/tmp/r2/secret".to_owned()];
        let p = plan(&["/Users/s/tmp/r1", "/Users/s/tmp/r2"]);
        let e = w.run_with(&p, &c).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList, "{e:?}");
        let details = e.details.as_ref().expect("details");
        assert_eq!(details.total, 2, "{details:?}\nmsg: {}", e.message);
        assert!(details.reasons.contains(&"configured-path".to_owned()));
        assert!(details.reasons.contains(&"protected-prefix".to_owned()));

        // Same combination for `reverify_with_manifests`.
        let clean_r2 = w.run(&plan(&["/Users/s/tmp/r2"])).unwrap();
        let deny = DenyList::build(&w.env, &c).unwrap();
        let e2 = reverify_with_manifests(
            &p,
            &clean_r2.manifests,
            &w.ports(),
            &deny,
            &SanityContext::default(),
        )
        .unwrap_err();
        assert_eq!(e2.code, ErrorCode::DenyList, "{e2:?}");
        let details2 = e2.details.as_ref().expect("details2");
        assert_eq!(details2.total, 2, "{details2:?}\nmsg: {}", e2.message);
        assert!(details2.reasons.contains(&"configured-path".to_owned()));
        assert!(details2.reasons.contains(&"protected-prefix".to_owned()));
    }

    /// Empty or partial `.git/` marker directories (such as a test-sandbox
    /// ceiling `target/tmp/sandbox/.git`) are not real git directories and
    /// must not trigger `BROT505` or `BROT506:*`.
    #[test]
    fn empty_dot_git_marker_dir_is_not_treated_as_a_repository() {
        let w = World::new();
        w.fs.dir("/Users/s/tmp/tree/target/tmp/sandbox/.git")
            .dir("/Users/s/tmp/tree/partial/.git/objects")
            .file("/Users/s/tmp/tree/README.md");
        let r = w.run(&plan(&["/Users/s/tmp/tree"])).unwrap();
        assert!(r.refusals.is_empty(), "{r:?}");
        assert!(r.nested_repos.is_empty(), "{r:?}");
        assert!(w.run(&hard_plan(&["/Users/s/tmp/tree"])).is_ok());

        // Real git directory inside the empty `.git/` marker is still caught.
        w.fs.file("/Users/s/tmp/tree/target/tmp/sandbox/.git/inner/.git/HEAD")
            .dir("/Users/s/tmp/tree/target/tmp/sandbox/.git/inner/.git/objects")
            .dir("/Users/s/tmp/tree/target/tmp/sandbox/.git/inner/.git/refs");
        assert_eq!(
            code(w.run(&hard_plan(&["/Users/s/tmp/tree"]))),
            ErrorCode::DenyList
        );
    }

    /// Option 2: escaping symlinks strictly inside gitignored directories of a
    /// live worktree (e.g. `.venv/bin/python -> /usr/bin/python3`) have their
    /// own note. Non-ignored worktree symlinks, symlinks at the ignored name
    /// itself and links of directory plans share the other (capped at 10).
    #[test]
    fn escaping_symlinks_are_noted_not_refused() {
        let w = World::new();
        w.fs.file("/usr/bin/python3")
            .dir("/Users/s/c/app/.git/worktrees/wt")
            .file("/Users/s/c/app/.git/worktrees/wt/commondir")
            .dir("/Users/s/tmp/wt")
            .file("/Users/s/tmp/wt/.git")
            .dir("/Users/s/tmp/wt/.venv/bin")
            .symlink("/Users/s/tmp/wt/.venv/bin/python", "/usr/bin/python3")
            .symlink("/Users/s/tmp/wt/.venv/bin/python3", "python")
            .symlink("/Users/s/tmp/wt/.venv/bin/python3.12", "python")
            .symlink("/Users/s/tmp/wt/.venv/bin/py", "python");
        w.git.repo(FakeRepo {
            common_dir: PathBuf::from("/Users/s/c/app/.git"),
            worktrees: vec![
                PathBuf::from("/Users/s/c/app"),
                PathBuf::from("/Users/s/tmp/wt"),
            ],
            ..FakeRepo::default()
        });

        // 1. Live worktree with `.venv/` ignored: zero refusals, one summary note.
        let p = ignored_worktree_plan("/Users/s/tmp/wt", &[b".venv/"]);
        let r = w.run(&p).unwrap();
        assert!(r.refusals.is_empty(), "{:?}", r.refusals);
        assert_eq!(r.notes.len(), 1, "{:?}", r.notes);
        assert!(r.notes[0].contains("4 escaping symlinks"), "{}", r.notes[0]);
        assert!(r.notes[0].contains("(+ 1 more)"), "{}", r.notes[0]);

        // 2. A directory plan notes its links too.
        w.fs.dir("/Users/s/tmp/plain/.venv/bin")
            .symlink("/Users/s/tmp/plain/.venv/bin/python", "/usr/bin/python3");
        let dir_r = w.run(&plan(&["/Users/s/tmp/plain"])).unwrap();
        assert!(dir_r.refusals.is_empty(), "{:?}", dir_r.refusals);
        assert_eq!(dir_r.notes.len(), 1);
        assert!(dir_r.notes[0].starts_with("1 escaping symlink;"));

        // 3. A non-ignored link and a link at an ignored name itself (not
        //    inside it) get the second note.
        w.fs.symlink("/Users/s/tmp/wt/tracked-link", "/usr/bin/python3")
            .symlink("/Users/s/tmp/wt/top-ignored", "/usr/bin/python3");
        let p2 = ignored_worktree_plan("/Users/s/tmp/wt", &[b".venv/", b"top-ignored/"]);
        let r2 = w.run(&p2).unwrap();
        assert!(r2.refusals.is_empty(), "{:?}", r2.refusals);
        assert_eq!(r2.notes.len(), 2);
        assert_eq!(r2.notes[0], r.notes[0]);
        assert!(r2.notes[1].starts_with("2 escaping symlinks;"));
        assert_eq!(r2.escaping_symlinks.len(), 6);

        // 4. The note and the K303 evidence cap; the full list does not.
        for i in 0..12 {
            w.fs.symlink(format!("/Users/s/tmp/wt/link-{i:02}"), "/usr/bin/python3");
        }
        let r3 = w.run(&p2).unwrap();
        assert!(r3.notes[1].ends_with(", (+ 4 more)"), "{}", r3.notes[1]);
        assert_eq!(r3.notes[1].matches(" -> ").count(), MAX_ESCAPING_EVIDENCE);
        assert_eq!(r3.escaping_symlinks.len(), 18);
        let (detail, evidence) = r3.escaping_check().unwrap();
        assert!(detail.starts_with("18 escaping symlinks"), "{detail}");
        assert_eq!(evidence.len(), MAX_ESCAPING_EVIDENCE + 1);
    }

    /// Helper: build a live worktree `/Users/s/tmp/wt1` with a self-contained
    /// gitignored repository and linked worktree under `target/sandbox/`.
    fn self_contained_worktree_world(relative_paths: bool, siblings: &[&str]) -> World {
        let repo_root = "/Users/s/tmp/wt1/target/sandbox/repo";
        let wt_root = "/Users/s/tmp/wt1/target/sandbox/linked";
        let repo_git = format!("{repo_root}/.git");
        let entry = format!("{repo_git}/worktrees/linked");
        let w = swiftpm_world(
            siblings,
            &[FakeRepo {
                common_dir: PathBuf::from(&repo_git),
                worktrees: vec![PathBuf::from(repo_root), PathBuf::from(wt_root)],
                ..FakeRepo::default()
            }],
        );
        let wt_gitfile = if relative_paths {
            "gitdir: ../repo/.git/worktrees/linked\n".to_owned()
        } else {
            format!("gitdir: {entry}\n")
        };
        let entry_gitdir = if relative_paths {
            "../../../../linked/.git\n".to_owned()
        } else {
            format!("{wt_root}/.git\n")
        };
        w.fs.write(format!("{repo_git}/HEAD"), b"ref: refs/heads/main\n")
            .dir(format!("{repo_git}/objects"))
            .dir(format!("{repo_git}/refs"))
            .write(format!("{entry}/HEAD"), b"ref: refs/heads/feat\n")
            .write(format!("{entry}/commondir"), b"../..\n")
            .write(format!("{entry}/gitdir"), entry_gitdir.as_bytes())
            .write(format!("{wt_root}/.git"), wt_gitfile.as_bytes());
        w
    }

    #[test]
    fn self_contained_ignored_linked_worktree_raises_ignored_repository() {
        for relative in [false, true] {
            let w = self_contained_worktree_world(relative, &[]);
            let p = ignored_worktree_plan("/Users/s/tmp/wt1", &[b"target/"]);
            let r = w.run(&p).unwrap();
            assert_eq!(r.refusals.len(), 1, "relative={relative}: {r:?}");
            assert_eq!(r.refusals[0].key, RefusalKey::IgnoredRepository);
            assert_eq!(r.nested_repos.len(), 1);
            assert_eq!(r.nested_repos[0].rel_path, "target/sandbox/repo");
            assert_eq!(r.nested_repos[0].worktrees, vec!["target/sandbox/linked"]);
            assert_eq!(r.nested_repos[0].worktree_ids.len(), 2);
            assert!(
                r.nested_repos[0]
                    .summary()
                    .contains("worktrees: target/sandbox/linked"),
                "{}",
                r.nested_repos[0].summary()
            );
            assert!(
                r.refusals[0]
                    .evidence
                    .iter()
                    .any(|e| e.contains("worktrees: target/sandbox/linked")),
                "{:?}",
                r.refusals[0].evidence
            );
        }

        // Bare repo + self-contained linked worktree in the same ignored dir also passes.
        let bare = "/Users/s/tmp/wt1/target/sandbox/repo.git";
        let wt = "/Users/s/tmp/wt1/target/sandbox/linked";
        let entry = format!("{bare}/worktrees/linked");
        let w = swiftpm_world(
            &[],
            &[FakeRepo {
                common_dir: PathBuf::from(bare),
                worktrees: vec![PathBuf::from(bare), PathBuf::from(wt)],
                ..FakeRepo::default()
            }],
        );
        w.fs.write(format!("{bare}/HEAD"), b"ref: refs/heads/main\n")
            .dir(format!("{bare}/objects"))
            .dir(format!("{bare}/refs"))
            .write(format!("{entry}/HEAD"), b"ref: refs/heads/feat\n")
            .write(format!("{entry}/commondir"), b"../..\n")
            .write(format!("{entry}/gitdir"), format!("{wt}/.git\n").as_bytes())
            .write(
                format!("{wt}/.git"),
                format!("gitdir: {entry}\n").as_bytes(),
            );
        let r = w
            .run(&ignored_worktree_plan("/Users/s/tmp/wt1", &[b"target/"]))
            .unwrap();
        assert_eq!(r.refusals[0].key, RefusalKey::IgnoredRepository);
        assert_eq!(r.nested_repos[0].kind, NestedRepoKind::Bare);
        assert_eq!(r.nested_repos[0].worktrees, vec!["target/sandbox/linked"]);
    }

    #[test]
    fn self_contained_linked_worktree_external_outer_or_different_ignored_dir_stays_brot505() {
        // 1. Linked worktree in target/ pointing to an external repo (candidates empty!).
        let w = swiftpm_world(
            &[],
            &[FakeRepo {
                common_dir: PathBuf::from("/Users/s/ext/.git"),
                worktrees: vec![
                    PathBuf::from("/Users/s/ext"),
                    PathBuf::from("/Users/s/tmp/wt1/target/ext-wt"),
                ],
                ..FakeRepo::default()
            }],
        );
        w.fs.write("/Users/s/ext/.git/HEAD", b"ref: refs/heads/main\n")
            .dir("/Users/s/ext/.git/objects")
            .dir("/Users/s/ext/.git/refs")
            .write("/Users/s/ext/.git/worktrees/ext-wt/commondir", b"../..\n")
            .write(
                "/Users/s/ext/.git/worktrees/ext-wt/gitdir",
                b"/Users/s/tmp/wt1/target/ext-wt/.git\n",
            )
            .write(
                "/Users/s/tmp/wt1/target/ext-wt/.git",
                b"gitdir: /Users/s/ext/.git/worktrees/ext-wt\n",
            );
        let e = w
            .run(&ignored_worktree_plan("/Users/s/tmp/wt1", &[b"target/"]))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList, "{e:?}");
        assert!(
            e.details
                .as_ref()
                .unwrap()
                .reasons
                .contains(&"linked-worktree".to_owned()),
            "{e:?}"
        );

        // 2. Linked worktree in target/ pointing to the outer repo -> BROT505.
        let w = swiftpm_world(&["/Users/s/tmp/wt1/target/outer-wt"], &[]);
        w.fs.write(
            "/Users/s/c/app/.git/worktrees/outer-wt/commondir",
            b"../..\n",
        )
        .write(
            "/Users/s/c/app/.git/worktrees/outer-wt/gitdir",
            b"/Users/s/tmp/wt1/target/outer-wt/.git\n",
        )
        .write(
            "/Users/s/tmp/wt1/target/outer-wt/.git",
            b"gitdir: /Users/s/c/app/.git/worktrees/outer-wt\n",
        );
        let e = w
            .run(&ignored_worktree_plan("/Users/s/tmp/wt1", &[b"target/"]))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList, "{e:?}");
        assert!(
            e.details
                .as_ref()
                .unwrap()
                .reasons
                .contains(&"linked-worktree".to_owned()),
            "{e:?}"
        );

        // 3. Repo and linked worktree in DIFFERENT ignored directories -> BROT505.
        let w = self_contained_worktree_world(false, &[]);
        let e = w
            .run(&ignored_worktree_plan(
                "/Users/s/tmp/wt1",
                &[b"target/sandbox/repo/", b"target/sandbox/linked/"],
            ))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList, "{e:?}");
        assert!(
            e.details
                .as_ref()
                .unwrap()
                .reasons
                .contains(&"linked-worktree".to_owned()),
            "{e:?}"
        );

        // 4. Ignored repo with one internal + one external worktree -> BROT505 hazard.
        let w = self_contained_worktree_world(false, &[]);
        w.fs.dir("/Users/s/outside-wt")
            .write(
                "/Users/s/outside-wt/.git",
                b"gitdir: /Users/s/tmp/wt1/target/sandbox/repo/.git/worktrees/outside-wt\n",
            )
            .write(
                "/Users/s/tmp/wt1/target/sandbox/repo/.git/worktrees/outside-wt/commondir",
                b"../..\n",
            )
            .write(
                "/Users/s/tmp/wt1/target/sandbox/repo/.git/worktrees/outside-wt/gitdir",
                b"/Users/s/outside-wt/.git\n",
            );
        let e = w
            .run(&ignored_worktree_plan("/Users/s/tmp/wt1", &[b"target/"]))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList, "{e:?}");
        assert!(
            e.details
                .as_ref()
                .unwrap()
                .reasons
                .contains(&"repository-hazard".to_owned()),
            "{e:?}"
        );
    }

    #[test]
    fn self_contained_linked_worktree_hazards_and_escapes_stay_brot505() {
        let p = ignored_worktree_plan("/Users/s/tmp/wt1", &[b"target/"]);
        let entry = "/Users/s/tmp/wt1/target/sandbox/repo/.git/worktrees/linked";

        // 1. Locked worktree -> BROT505.
        let w = self_contained_worktree_world(false, &[]);
        w.fs.write(format!("{entry}/locked"), b"hold\n");
        let e = w.run(&p).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(e.message.contains("locked"), "{}", e.message);

        // 2. Stale/missing worktree entry -> BROT505.
        let w = self_contained_worktree_world(false, &[]);
        w.fs.write(
            "/Users/s/tmp/wt1/target/sandbox/repo/.git/worktrees/stale/commondir",
            b"../..\n",
        )
        .write(
            "/Users/s/tmp/wt1/target/sandbox/repo/.git/worktrees/stale/gitdir",
            b"/Users/s/tmp/wt1/target/sandbox/deleted-wt/.git\n",
        );
        let e = w.run(&p).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(
            e.details
                .as_ref()
                .unwrap()
                .reasons
                .contains(&"repository-hazard".to_owned())
        );

        // 3. Paused rebase in linked worktree entry -> BROT505.
        let w = self_contained_worktree_world(false, &[]);
        w.fs.dir(format!("{entry}/rebase-merge"));
        let e = w.run(&p).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(e.message.contains("rebase"), "{}", e.message);

        // 4. Paused reftable pseudo-ref in linked worktree entry -> BROT505.
        let w = self_contained_worktree_world(false, &[]);
        w.fs.dir(format!("{entry}/reftable"));
        w.run.on(
            &["show-ref", "--exists", "CHERRY_PICK_HEAD"],
            crate::ports::GitOutput::ok(""),
        );
        w.run.on(
            &["show-ref", "--exists"],
            crate::ports::GitOutput {
                end: crate::ports::GitEnd::Exit(2),
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
        );
        let e = w.run(&p).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(e.message.contains("CHERRY_PICK_HEAD"), "{}", e.message);

        // 5. Unaccounted `modules/` in linked worktree entry -> BROT505.
        let w = self_contained_worktree_world(false, &[]);
        w.fs.write(format!("{entry}/modules/sub/HEAD"), b"ref\n");
        let e = w.run(&p).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(e.message.contains("modules/"), "{}", e.message);

        // 6. Symlinked `.git` file on linked worktree -> BROT505.
        let w = self_contained_worktree_world(false, &[]);
        w.fs.write(
            "/Users/s/tmp/wt1/target/sandbox/real-gitfile",
            format!("gitdir: {entry}\n").as_bytes(),
        )
        .remove("/Users/s/tmp/wt1/target/sandbox/linked/.git")
        .symlink(
            "/Users/s/tmp/wt1/target/sandbox/linked/.git",
            "../real-gitfile",
        );
        let e = w.run(&p).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(
            e.details
                .as_ref()
                .unwrap()
                .reasons
                .contains(&"linked-worktree".to_owned()),
            "{e:?}"
        );

        // 7. Symlinked `commondir` file -> BROT505.
        let w = self_contained_worktree_world(false, &[]);
        w.fs.write("/Users/s/tmp/wt1/target/sandbox/real-commondir", b"../..\n")
            .remove(format!("{entry}/commondir"))
            .symlink(
                format!("{entry}/commondir"),
                "/Users/s/tmp/wt1/target/sandbox/real-commondir",
            );
        let e = w.run(&p).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(
            e.details
                .as_ref()
                .unwrap()
                .reasons
                .contains(&"linked-worktree".to_owned()),
            "{e:?}"
        );

        // 8. Symlink-escaped `commondir` path -> BROT505.
        let w = self_contained_worktree_world(false, &[]);
        w.fs.write("/Users/s/ext/.git/HEAD", b"ref\n")
            .dir("/Users/s/ext/.git/objects")
            .dir("/Users/s/ext/.git/refs")
            .symlink(format!("{entry}/escape"), "/Users/s/ext")
            .write(format!("{entry}/commondir"), b"escape/.git\n");
        let e = w.run(&p).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(
            e.details
                .as_ref()
                .unwrap()
                .reasons
                .contains(&"linked-worktree".to_owned()),
            "{e:?}"
        );

        // 9. Mismatched `E/gitdir` (reverse check) -> BROT505.
        let w = self_contained_worktree_world(false, &[]);
        w.fs.dir("/Users/s/tmp/wt1/target/sandbox/other").write(
            format!("{entry}/gitdir"),
            b"/Users/s/tmp/wt1/target/sandbox/other/.git\n",
        );
        let e = w.run(&p).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(
            e.details
                .as_ref()
                .unwrap()
                .reasons
                .contains(&"linked-worktree".to_owned()),
            "{e:?}"
        );

        // 10. ReversibleDirectory plan (quarantine & trash) STILL refuses BROT505.
        let w = self_contained_worktree_world(false, &[]);
        for dp in [
            plan(&["/Users/s/tmp/wt1/target"]),
            trash_plan(&["/Users/s/tmp/wt1/target"]),
        ] {
            let e = w.run(&dp).unwrap_err();
            assert_eq!(e.code, ErrorCode::DenyList, "{e:?}");
            assert!(
                e.details
                    .as_ref()
                    .unwrap()
                    .reasons
                    .contains(&"linked-worktree".to_owned()),
                "{e:?}"
            );
        }

        // 11. Surviving external sibling borrowing objects from the repo with
        //     a self-contained linked worktree STILL refuses BROT505.
        let w = self_contained_worktree_world(false, &["/Users/s/tmp/wt2"]);
        w.fs.dir("/Users/s/tmp/wt2/.build/pkg/.git/objects/info")
            .write(
                "/Users/s/tmp/wt2/.build/pkg/.git/objects/info/alternates",
                b"/Users/s/tmp/wt1/target/sandbox/repo/.git/objects\n",
            );
        let e = w.run(&p).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList, "{e:?}");
        assert!(
            e.details
                .as_ref()
                .unwrap()
                .reasons
                .contains(&"alternates-borrower".to_owned()),
            "{e:?}"
        );
    }

    #[test]
    fn self_contained_linked_worktree_inode_swap_changes_nested_repo_inventory() {
        let w = self_contained_worktree_world(false, &[]);
        let p = ignored_worktree_plan("/Users/s/tmp/wt1", &[b"target/"]);
        let before = w.run(&p).unwrap();
        assert_eq!(before.nested_repos.len(), 1);
        assert_eq!(
            before.nested_repos[0].worktrees,
            vec!["target/sandbox/linked"]
        );

        // Swap the linked worktree directory at the same path with a fresh inode.
        let entry = "/Users/s/tmp/wt1/target/sandbox/repo/.git/worktrees/linked";
        w.fs.remove("/Users/s/tmp/wt1/target/sandbox/linked").write(
            "/Users/s/tmp/wt1/target/sandbox/linked/.git",
            format!("gitdir: {entry}\n").as_bytes(),
        );
        let after = w.run(&p).unwrap();
        assert_ne!(
            before.nested_repos, after.nested_repos,
            "Step 10b compares nested_repos including worktree_ids"
        );
    }
}
