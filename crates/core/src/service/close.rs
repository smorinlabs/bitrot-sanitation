//! Post-tool non-blocking auto-close capture and bypass eval telemetry.
//!
//! Splits work across [`HookDispatcher`](crate::hook::dispatch::HookDispatcher)'s
//! two phases so heavy git queries run outside any SQLite transaction and zero
//! network calls ever run inside a hook (`NFR-2`):
//! 1. [`prepare`] (in `gather`): resolves [`DeleteTarget`]s recognized from a
//!    succeeded `PostToolUse` tool call, verifies local targets absent on disk
//!    or in git (`CloseVerification::Verified`), and applies a conservative
//!    output error guard on harnesses without explicit exit codes (Codex) for
//!    remote/PR targets (`CloseVerification::Unverified`).
//! 2. [`apply_closes`] (in `apply`): updates matching already-tracked objects
//!    to [`Status::Cleaned`], records [`CloseMetadata`] (`verified`, `rule`,
//!    `prior_status`, `bypass`), releases stale claims or tampered quarantine
//!    rows, and appends `Action::CleanHook` with structured eval detail.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::json;

use super::guard::{
    normalize_authority_host, parse_remote_repo_url, path_forms, push_unique, resolve_pr_number,
    stored_object_path, stored_worktree_repo,
};
use super::pr_alias::live_pr_aliases;
use super::{Actor, Services};
use crate::clean::deny;
use crate::config::Config;
use crate::model::{
    Action, BlockerState, CloseMetadata, CloseVerification, Intent, LedgerState, ObjectId,
    ObjectPlanes, ObjectRow, ObservedConfidence, ObservedState, QuarantineState, Status,
    StatusUpdate,
};
use crate::ports::Ports;
use crate::recognize::{DeleteRule, DeleteTarget};
use crate::rules::CloseRuleAction;
use crate::status::{StatusFacts, derive_status};
use crate::store::{Store, StoreResult, StoreTx};
use crate::types::{
    RawLocator, TypeRegistry, canonical_pr_url, local_branch_locator_key, pr_locator_key,
    remote_branch_locator_key,
};

/// A resolved filesystem target whose deletion may close tracked `file`,
/// `directory`, `worktree`, or tampered `quarantined` rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedClosePath {
    /// Normalized written and parent-canonicalized path forms.
    pub forms: Vec<PathBuf>,
    /// Whether descendant matching applies (`rm -r`, `trash`, `find -delete`, `shutil.rmtree`).
    pub recursive: bool,
    /// Optional required object type (`"file"` or `"directory"`) enforced on
    /// exact-path matches for custom close rules (descendant matches remain unrestricted).
    pub required_type: Option<String>,
    /// Permanent fixed code (`X301`..`X305`, `UX001`..`UX999`).
    pub rule_code: String,
    /// Full rule ID (`close.rm`, `close.custom.<name>`, ...).
    pub rule_id: String,
}

/// Result of verifying linked-worktree absence against Git outside any write tx.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeGitVerification {
    /// No affirmative Git listing confirmed removal; `apply_closes` fails closed.
    Unverified,
    /// Confirmed absent by the hook `cwd` repository (covers matching rows at `forms`).
    VerifiedCwd,
    /// Confirmed absent per tracked worktree row against its own stored owning
    /// repository when `cwd` was absent or unresolvable.
    VerifiedObjects(std::collections::BTreeSet<ObjectId>),
}

impl WorktreeGitVerification {
    /// Whether `object_id` was affirmatively confirmed absent in Git.
    #[must_use]
    pub fn covers(&self, object_id: ObjectId) -> bool {
        match self {
            Self::Unverified => false,
            Self::VerifiedCwd => true,
            Self::VerifiedObjects(ids) => ids.contains(&object_id),
        }
    }
}

/// A resolved worktree target (`git worktree remove`, `ExitWorktree(remove)`, or custom).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedCloseWorktree {
    /// Normalized written and parent-canonicalized path forms.
    pub forms: Vec<PathBuf>,
    /// Git verification scope established outside any write transaction;
    /// [`WorktreeGitVerification::Unverified`] fails closed in `apply_closes`
    /// with zero git calls inside the write tx.
    pub verification: WorktreeGitVerification,
    /// Permanent fixed code (`X101`, `X106`, `UX001`..`UX999`).
    pub rule_code: String,
    /// Full rule ID (`close.git-worktree-remove`, `close.harness-worktree-remove`, ...).
    pub rule_id: String,
}

/// A resolved `git worktree prune` targeting one repository (`X103`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedWorktreePrune {
    /// Canonical repository common directory.
    pub repo_dir: PathBuf,
    /// Normalized/canonical roots of linked worktrees still registered in git.
    pub still_linked: Vec<PathBuf>,
    /// Permanent fixed code (`X103`).
    pub rule_code: String,
    /// Full rule ID (`close.git-worktree-prune`).
    pub rule_id: String,
}

/// A resolved canonical locator key (`branch`, `pr`, `cloud`, `custom`) to close.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedCloseKey {
    /// `brot` object type (`branch`, `pr`, `cloud`, `custom`).
    pub type_key: String,
    /// Canonical locator key (`branch:...`, `pr:...`, etc.).
    pub key: String,
    /// Permanent fixed code (`X102`, `X104`, `X201`, `X202`, `UX101`, ...).
    pub rule_code: String,
    /// Full rule ID.
    pub rule_id: String,
    /// `Verified` when locally confirmed absent (at hook gather time for git refs,
    /// and confirmed via `lstat` in `apply_closes` for local paths), `Unverified`
    /// for zero-network remote/PR closes.
    pub verified: CloseVerification,
    /// Pre-probe `(object_id, revision)` snapshot for locally verified keyed
    /// closes (`branch`): `apply_closes` refuses to mark the object `Cleaned`
    /// unless the same object ID is still at this exact revision (MA06).
    pub expected_object: Option<(ObjectId, i64)>,
}

/// All close candidates prepared outside the SQLite transaction during `gather`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PreparedClose {
    /// Filesystem path closes (`rm`, `rmdir`, `unlink`, `trash`, `find -delete`, scripts, `apply_patch`, custom path).
    pub paths: Vec<PreparedClosePath>,
    /// Explicit linked-worktree removals (`git worktree remove`, `ExitWorktree(remove)`).
    pub worktrees: Vec<PreparedCloseWorktree>,
    /// Repository-wide worktree prunes (`git worktree prune`).
    pub worktree_prunes: Vec<PreparedWorktreePrune>,
    /// Canonical keyed closes (`branch`, remote `branch`, `pr`, custom locator).
    pub keys: Vec<PreparedCloseKey>,
    /// Pre-probe `(object_id -> revision)` snapshot of tracked worktrees taken
    /// before `linked_worktrees` probes so stale git-verified worktree closes
    /// cannot overwrite concurrently re-registered rows (MA06).
    pub observed_worktrees: Option<BTreeMap<ObjectId, i64>>,
}

impl PreparedClose {
    /// Whether no close candidates survived rule filtering and local verification.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
            && self.worktrees.is_empty()
            && self.worktree_prunes.is_empty()
            && self.keys.is_empty()
    }
}

/// Summary of one object closed by [`apply_closes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedObject {
    /// Closed object ID.
    pub id: ObjectId,
    /// Rule code that closed it.
    pub rule_code: String,
    /// Status before auto-close.
    pub prior_status: Status,
    /// Verification level recorded on the close.
    pub verified: CloseVerification,
    /// Whether this close bypassed `keep`, open blockers, `cleaning`, or tampered `quarantined`.
    pub bypass: bool,
}

/// Conservative output error check used only when a harness does not report an
/// explicit command exit code (Codex plain-string `tool_response`, Muse
/// `background_running`) before trusting an unverified remote/PR close.
#[must_use]
pub fn codex_output_looks_failed(output: Option<&str>) -> bool {
    let Some(raw) = output else {
        return false;
    };
    let trimmed = raw.trim();
    if trimmed.starts_with('{')
        && let Ok(serde_json::Value::Object(map)) =
            serde_json::from_str::<serde_json::Value>(trimmed)
        && (map.get("isError").and_then(serde_json::Value::as_bool) == Some(true)
            || map.get("is_error").and_then(serde_json::Value::as_bool) == Some(true))
    {
        return true;
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("\"iserror\":true") || lower.contains("\"is_error\":true") {
        return true;
    }
    for line in lower.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if t.starts_with("error:")
            || t.starts_with("fatal:")
            || t.starts_with("graphql:")
            || t.starts_with("remote: error")
            || t.starts_with("! [rejected]")
            || t.starts_with("! [remote rejected]")
            || t.starts_with("http 4")
            || t.starts_with("http 5")
            || t.contains("is not mergeable")
            || t.contains("could not merge")
            || t.contains("merge failed")
            || t.contains("failed to merge")
            || t.contains("failed to close")
            || t.contains("failed to delete")
            || t.contains("command failed")
            || t.contains("(http 40")
            || t.contains("(http 50")
            || t.contains("authentication failed")
            || t.contains("permission denied")
            || t.contains("not authorized")
            || t.contains("pull request is already")
        {
            return true;
        }
    }
    false
}

/// True when `gh pr merge` stdout indicates the PR was queued for auto-merge
/// or a merge queue rather than merged immediately. Checked regardless of
/// whether the harness provides an explicit exit code.
#[must_use]
pub fn output_indicates_queued_merge(output: Option<&str>) -> bool {
    let Some(raw) = output else {
        return false;
    };
    let lower = raw.to_ascii_lowercase();
    lower.contains("will be automatically merged")
        || lower.contains("to merge queue")
        || lower.contains("to the merge queue")
        || lower.contains("added to the merge queue")
        || lower.contains("enabled auto-merge")
        || lower.contains("auto-merge enabled")
}

/// Build normalized + parent-canonicalized path forms for a path that may
/// already have been deleted from disk (so macOS `/tmp` -> `/private/tmp`
/// still matches stored canonical locators).
fn absent_path_forms(
    written: &Path,
    cwd: Option<&Path>,
    types: &TypeRegistry,
    ports: &Ports<'_>,
) -> Vec<PathBuf> {
    let mut forms = path_forms(written, cwd, types, ports);
    // Walk up to the nearest existing ancestor so symlinked prefixes
    // (`/tmp`, `/var`, symlinked workspace dirs) canonicalize cleanly even
    // when the deleted leaf or parent chain is already gone.
    let mut cur = written.parent();
    let mut tail: Vec<std::ffi::OsString> = written
        .file_name()
        .map(|n| vec![n.to_os_string()])
        .unwrap_or_default();
    while let Some(ancestor) = cur {
        if let Ok(real_anc) = ports.fs.realpath(ancestor) {
            let mut joined = real_anc;
            for part in tail.iter().rev() {
                joined.push(part);
            }
            push_unique(&mut forms, deny::normalize(&joined));
            break;
        }
        if let Some(name) = ancestor.file_name() {
            tail.push(name.to_os_string());
            cur = ancestor.parent();
        } else {
            break;
        }
    }
    forms
}

/// True when `path` is confirmed absent on disk (`lstat == Ok(None)`).
fn path_is_absent(forms: &[PathBuf], ports: &Ports<'_>) -> bool {
    forms.iter().all(|p| matches!(ports.fs.lstat(p), Ok(None)))
}

/// Returns `Some(true)` when `ports.git.linked_worktrees(dir)` succeeds and does
/// not list any path in `forms`, `Some(false)` if still listed, or `None` when
/// `linked_worktrees` fails (e.g. `cwd` was the deleted worktree itself).
fn worktree_absent_in_git(dir: &Path, forms: &[PathBuf], ports: &Ports<'_>) -> Option<bool> {
    let list = ports.git.linked_worktrees(dir).ok()?;
    let still_listed = list.iter().any(|wt| {
        let w_norm = deny::normalize(wt);
        let w_real = ports.fs.realpath(wt).ok();
        forms
            .iter()
            .any(|f| *f == w_norm || w_real.as_ref().is_some_and(|r| r == f))
    });
    Some(!still_listed)
}

/// Resolve post-tool close [`DeleteTarget`]s outside the SQLite transaction
/// (local FS/git verification only; zero network calls).
///
/// For local git branch refs (`X102`, `X105`, custom `branch`), `Verified` means
/// confirmed absent at hook gather time (keeping git subprocesses outside the
/// SQLite write transaction). Local filesystem paths are additionally re-checked
/// with `lstat` inside [`apply_closes`].
#[must_use]
pub fn prepare(
    targets: &[DeleteTarget],
    config: &Config,
    exit_known: bool,
    pending: bool,
    output: Option<&str>,
    types: &TypeRegistry,
    ports: &Ports<'_>,
) -> PreparedClose {
    prepare_with_store(
        targets, config, exit_known, pending, output, types, ports, None,
    )
    .expect("store-less prepare cannot fail")
}

/// Like [`prepare`], capturing pre-probe `(ObjectId, revision)` snapshots from
/// `store` BEFORE running external git probes (`ref_exists`, `linked_worktrees`)
/// so [`apply_closes`] can reject stale verified closes via CAS (MA06).
///
/// # Errors
/// Propagates any storage read error from the pre-probe snapshot queries so the
/// hook dispatcher marks the delivery failed rather than silently dropping a
/// close and persisting a duplicate-delivery receipt.
#[expect(
    clippy::too_many_arguments,
    reason = "pure gather helper with optional store snapshot"
)]
#[expect(clippy::too_many_lines, reason = "one arm per DeleteTarget variant")]
pub fn prepare_with_store(
    targets: &[DeleteTarget],
    config: &Config,
    exit_known: bool,
    pending: bool,
    output: Option<&str>,
    types: &TypeRegistry,
    ports: &Ports<'_>,
    store: Option<&dyn Store>,
) -> StoreResult<PreparedClose> {
    let mut out = PreparedClose::default();
    if !config.close.is_active() || targets.is_empty() {
        return Ok(out);
    }

    // Snapshot tracked worktree revisions BEFORE any `linked_worktrees` probe
    // (only when this event actually targets a worktree or worktree prune).
    let needs_worktree_snapshot = targets.iter().any(|t| {
        matches!(
            t,
            DeleteTarget::Worktree { .. } | DeleteTarget::WorktreePrune { .. }
        ) || matches!(
            t,
            DeleteTarget::CustomClose { object_type, .. } if object_type == "worktree"
        )
    });
    let live_worktrees: Vec<ObjectRow> = if let (true, Some(st)) = (needs_worktree_snapshot, store)
    {
        let rows = crate::store::read(st, |r| r.live_objects(&["worktree"]))?;
        out.observed_worktrees = Some(rows.iter().map(|o| (o.id, o.revision)).collect());
        rows
    } else {
        Vec::new()
    };

    let verify_worktree_absent =
        |cwd: Option<&Path>, forms: &[PathBuf]| -> Option<WorktreeGitVerification> {
            if let Some(res) = cwd.and_then(|d| worktree_absent_in_git(d, forms, ports)) {
                return res.then_some(WorktreeGitVerification::VerifiedCwd);
            }
            // Fallback when `cwd` is absent or was the deleted worktree itself:
            // verify each matching live worktree row against its own stored owning
            // repository here, OUTSIDE any SQLite `BEGIN IMMEDIATE` write tx (#2).
            let mut repo_cache: BTreeMap<&str, Option<bool>> = BTreeMap::new();
            let mut verified_ids = std::collections::BTreeSet::new();
            let mut any_still_linked = false;
            for o in &live_worktrees {
                let Some(obj_path) = stored_object_path(o).map(Path::new) else {
                    continue;
                };
                if !forms.iter().any(|f| f == obj_path) {
                    continue;
                }
                let Some(stored_repo) = stored_worktree_repo(o) else {
                    continue;
                };
                let absent = *repo_cache.entry(stored_repo).or_insert_with(|| {
                    worktree_absent_in_git(Path::new(stored_repo), forms, ports)
                });
                match absent {
                    Some(true) => {
                        verified_ids.insert(o.id);
                    }
                    Some(false) => any_still_linked = true,
                    None => {}
                }
            }
            if !verified_ids.is_empty() {
                Some(WorktreeGitVerification::VerifiedObjects(verified_ids))
            } else if any_still_linked {
                None
            } else {
                Some(WorktreeGitVerification::Unverified)
            }
        };

    // Pending background runs (Muse `background_running`) have not exited yet:
    // skip unverified remote/custom closes while still letting verified local
    // disk/git absence close targets that have already disappeared.
    let remote_output_failed = pending || (!exit_known && codex_output_looks_failed(output));
    let queued_merge_output = output_indicates_queued_merge(output);

    let mut common_cache: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let mut common_for = |dir: &Path| -> Option<PathBuf> {
        if let Some((_, cached)) = common_cache.iter().find(|(k, _)| k == dir) {
            return cached.clone();
        }
        let resolved = ports
            .git
            .common_dir(dir)
            .ok()
            .and_then(|c| ports.fs.realpath(&c).ok().or(Some(c)));
        common_cache.push((dir.to_path_buf(), resolved.clone()));
        resolved
    };

    for target in targets {
        match target {
            DeleteTarget::CustomPath { .. } | DeleteTarget::CustomCommand { .. } => {}
            DeleteTarget::Path {
                path,
                cwd,
                recursive,
                rule,
            } => {
                if !path.is_absolute()
                    || config.close.effective_rule(rule.close_config_key()) != CloseRuleAction::On
                {
                    continue;
                }
                let written = deny::normalize(path);
                let forms = absent_path_forms(&written, cwd.as_deref(), types, ports);
                let is_find = *rule == DeleteRule::FindDelete;
                // For `rm`/`rmdir`/`unlink`/`trash`/`script`/`apply_patch`, if the
                // target path is still present on disk, the command did not delete it
                // (for example partial failure or Codex failure without exit code).
                // For `find <dir> -name ... -delete`, `<dir>` normally remains while
                // matching files inside it are deleted, so verify each matched tracked
                // object individually in `apply_closes`.
                if !is_find && !path_is_absent(&forms, ports) {
                    continue;
                }
                out.paths.push(PreparedClosePath {
                    forms,
                    recursive: *recursive,
                    required_type: None,
                    rule_code: rule.close_code().to_owned(),
                    rule_id: rule.close_rule_id().to_owned(),
                });
            }
            DeleteTarget::Worktree { path, cwd, rule } => {
                if !path.is_absolute()
                    || config.close.effective_rule(rule.close_config_key()) != CloseRuleAction::On
                {
                    continue;
                }
                let written = deny::normalize(path);
                let forms = absent_path_forms(&written, cwd.as_deref(), types, ports);
                if !path_is_absent(&forms, ports) {
                    continue;
                }
                // Affirmatively check `linked_worktrees` outside any SQLite
                // write transaction (via `cwd`, falling back per matching row
                // to its stored owning repo when `cwd` is absent/deleted).
                let Some(verification) = verify_worktree_absent(cwd.as_deref(), &forms) else {
                    continue;
                };
                out.worktrees.push(PreparedCloseWorktree {
                    forms,
                    verification,
                    rule_code: rule.close_code().to_owned(),
                    rule_id: rule.close_rule_id().to_owned(),
                });
            }
            DeleteTarget::WorktreePrune { repo_dir } => {
                let rule = DeleteRule::GitWorktreePrune;
                if config.close.effective_rule(rule.close_config_key()) != CloseRuleAction::On {
                    continue;
                }
                let Some(dir) = repo_dir.as_deref() else {
                    continue;
                };
                let Some(common) = common_for(dir) else {
                    continue;
                };
                let Ok(linked) = ports.git.linked_worktrees(dir) else {
                    continue;
                };
                let mut still_linked = Vec::new();
                for wt in linked {
                    let norm = deny::normalize(&wt);
                    push_unique(&mut still_linked, norm);
                    if let Ok(real) = ports.fs.realpath(&wt) {
                        push_unique(&mut still_linked, real);
                    }
                }
                out.worktree_prunes.push(PreparedWorktreePrune {
                    repo_dir: common,
                    still_linked,
                    rule_code: rule.close_code().to_owned(),
                    rule_id: rule.close_rule_id().to_owned(),
                });
            }
            DeleteTarget::Branch {
                ref_name,
                repo_dir,
                rule,
                ..
            } => {
                if config.close.effective_rule(rule.close_config_key()) != CloseRuleAction::On {
                    continue;
                }
                let Some(dir) = repo_dir.as_deref() else {
                    continue;
                };
                let Some(common) = common_for(dir) else {
                    continue;
                };
                let Some(common_str) = common.to_str() else {
                    continue;
                };
                let key = local_branch_locator_key(common_str, ref_name);
                // Capture observed `(id, revision)` BEFORE running `git.ref_exists`
                // so a branch concurrently created or re-registered before
                // `apply_closes` is never falsely marked `Cleaned (Verified)` (MA06).
                let expected_object = if let Some(st) = store {
                    match crate::store::read(st, |r| r.object_by_locator("branch", &key))? {
                        Some(o)
                            if !matches!(
                                o.status,
                                Status::Cleaned | Status::Gone | Status::Quarantined
                            ) =>
                        {
                            Some((o.id, o.revision))
                        }
                        _ => continue,
                    }
                } else {
                    None
                };
                // Local verification: only close if the local ref is confirmed absent.
                if !matches!(ports.git.ref_exists(&common, ref_name), Ok(false)) {
                    continue;
                }
                push_close_key(
                    &mut out.keys,
                    PreparedCloseKey {
                        type_key: "branch".to_owned(),
                        key,
                        rule_code: rule.close_code().to_owned(),
                        rule_id: rule.close_rule_id().to_owned(),
                        verified: CloseVerification::Verified,
                        expected_object,
                    },
                );
            }
            DeleteTarget::RemoteBranch {
                remote,
                ref_name,
                repo_dir,
                ..
            } => {
                let rule = DeleteRule::GitPushDelete;
                if remote_output_failed
                    || config.close.effective_rule(rule.close_config_key()) != CloseRuleAction::On
                {
                    continue;
                }
                let Some(dir) = repo_dir.as_deref() else {
                    continue;
                };
                if let Some(common) = common_for(dir)
                    && let Ok(remote_url) = ports.git.remote_url(&common, remote)
                    && let Some(common_str) = common.to_str()
                {
                    push_close_key(
                        &mut out.keys,
                        PreparedCloseKey {
                            type_key: "branch".to_owned(),
                            key: remote_branch_locator_key(
                                common_str,
                                ref_name,
                                remote,
                                &remote_url,
                            ),
                            rule_code: rule.close_code().to_owned(),
                            rule_id: rule.close_rule_id().to_owned(),
                            verified: CloseVerification::Unverified,
                            expected_object: None,
                        },
                    );
                }
            }
            DeleteTarget::Pr {
                url,
                number,
                repo,
                cwd,
                rule,
            } => {
                if remote_output_failed
                    || (queued_merge_output
                        && matches!(
                            rule,
                            DeleteRule::GhPrMerge | DeleteRule::GhPrMergeDeleteBranch
                        ))
                    || config.close.effective_rule(rule.close_config_key()) != CloseRuleAction::On
                {
                    continue;
                }
                let resolved = if let Some(u) = url {
                    canonical_pr_url(u).ok()
                } else if let Some(n) = *number {
                    resolve_pr_number(n, repo.as_deref(), cwd.as_deref(), &mut common_for, ports)
                } else {
                    None
                };
                if let Some(u) = resolved {
                    push_close_key(
                        &mut out.keys,
                        PreparedCloseKey {
                            type_key: "pr".to_owned(),
                            key: pr_locator_key(&u),
                            rule_code: rule.close_code().to_owned(),
                            rule_id: rule.close_rule_id().to_owned(),
                            verified: CloseVerification::Unverified,
                            expected_object: None,
                        },
                    );
                }
            }
            DeleteTarget::ApiRemoteRef {
                hostname,
                owner_repo,
                ref_name,
                cwd,
            } => {
                let rule = DeleteRule::GhApiDeleteRef;
                if remote_output_failed
                    || config.close.effective_rule(rule.close_config_key()) != CloseRuleAction::On
                {
                    continue;
                }
                let Some(dir) = cwd.as_deref() else {
                    continue;
                };
                let Some(target_host) = (match hostname.as_deref() {
                    Some(h) => normalize_authority_host("https", h),
                    None => Some("github.com".to_owned()),
                }) else {
                    continue;
                };
                if let Some(common) = common_for(dir)
                    && let Ok(remote_url) = ports.git.remote_url(&common, "origin")
                    && let Some((origin_host, owner, repo)) = parse_remote_repo_url(&remote_url)
                    && origin_host.eq_ignore_ascii_case(&target_host)
                    && format!("{owner}/{repo}").eq_ignore_ascii_case(owner_repo)
                    && let Some(common_str) = common.to_str()
                {
                    push_close_key(
                        &mut out.keys,
                        PreparedCloseKey {
                            type_key: "branch".to_owned(),
                            key: remote_branch_locator_key(
                                common_str,
                                ref_name,
                                "origin",
                                &remote_url,
                            ),
                            rule_code: rule.close_code().to_owned(),
                            rule_id: rule.close_rule_id().to_owned(),
                            verified: CloseVerification::Unverified,
                            expected_object: None,
                        },
                    );
                }
            }
            DeleteTarget::CustomClose {
                object_type,
                subtype,
                locator,
                cwd,
                recursive,
                rule_code,
                rule_id,
                config_key,
            } => {
                if config.close.effective_custom_rule(config_key) != CloseRuleAction::On {
                    continue;
                }
                match object_type.as_str() {
                    "file" | "directory" | "worktree" => {
                        let raw_path = Path::new(locator);
                        let abs = if raw_path.is_absolute() {
                            Some(deny::normalize(raw_path))
                        } else {
                            cwd.as_deref().map(|d| deny::normalize(&d.join(raw_path)))
                        };
                        let Some(written) = abs else {
                            continue;
                        };
                        let forms = absent_path_forms(&written, cwd.as_deref(), types, ports);
                        if !path_is_absent(&forms, ports) {
                            continue;
                        }
                        if object_type == "worktree" {
                            let Some(verification) = verify_worktree_absent(cwd.as_deref(), &forms)
                            else {
                                continue;
                            };
                            out.worktrees.push(PreparedCloseWorktree {
                                forms,
                                verification,
                                rule_code: rule_code.clone(),
                                rule_id: rule_id.clone(),
                            });
                        } else {
                            out.paths.push(PreparedClosePath {
                                forms,
                                recursive: *recursive,
                                required_type: Some(object_type.clone()),
                                rule_code: rule_code.clone(),
                                rule_id: rule_id.clone(),
                            });
                        }
                    }
                    "branch" => {
                        let Some(dir) = cwd.as_deref() else {
                            continue;
                        };
                        let Some(common) = common_for(dir) else {
                            continue;
                        };
                        let ref_name = if locator.starts_with("refs/heads/") {
                            locator.clone()
                        } else {
                            format!("refs/heads/{locator}")
                        };
                        let Some(common_str) = common.to_str() else {
                            continue;
                        };
                        let key = local_branch_locator_key(common_str, &ref_name);
                        let expected_object = if let Some(st) = store {
                            match crate::store::read(st, |r| r.object_by_locator("branch", &key))? {
                                Some(o)
                                    if !matches!(
                                        o.status,
                                        Status::Cleaned | Status::Gone | Status::Quarantined
                                    ) =>
                                {
                                    Some((o.id, o.revision))
                                }
                                _ => continue,
                            }
                        } else {
                            None
                        };
                        if !matches!(ports.git.ref_exists(&common, &ref_name), Ok(false)) {
                            continue;
                        }
                        push_close_key(
                            &mut out.keys,
                            PreparedCloseKey {
                                type_key: "branch".to_owned(),
                                key,
                                rule_code: rule_code.clone(),
                                rule_id: rule_id.clone(),
                                verified: CloseVerification::Verified,
                                expected_object,
                            },
                        );
                    }
                    other => {
                        if remote_output_failed {
                            continue;
                        }
                        let mut raw = RawLocator::with_cwd(locator.clone(), cwd.clone());
                        raw.subtype = subtype.clone();
                        if let Ok(t) = types.get(other)
                            && let Ok(loc) = t.canonicalize(&raw, ports)
                        {
                            push_close_key(
                                &mut out.keys,
                                PreparedCloseKey {
                                    type_key: other.to_owned(),
                                    key: loc.key,
                                    rule_code: rule_code.clone(),
                                    rule_id: rule_id.clone(),
                                    verified: CloseVerification::Unverified,
                                    expected_object: None,
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    Ok(out)
}

fn push_close_key(list: &mut Vec<PreparedCloseKey>, item: PreparedCloseKey) {
    if !list
        .iter()
        .any(|existing| existing.type_key == item.type_key && existing.key == item.key)
    {
        list.push(item);
    }
}

/// Apply prepared post-tool closes inside one SQLite write transaction.
///
/// Only updates already-tracked objects (never creates new rows). Reality wins
/// on status (`Active`, `Ready`, `Blocked`, `Keep`, `Cleaning`, and tampered
/// `Quarantined`), while recording structured out-of-band bypass telemetry.
///
/// # Errors
/// Storage read or write failure.
pub(super) fn apply_closes(
    svc: &Services<'_>,
    tx: &mut dyn StoreTx,
    actor: &Actor,
    prepared: &PreparedClose,
    event_name: &str,
    now: &str,
) -> StoreResult<Vec<ClosedObject>> {
    if prepared.is_empty() {
        return Ok(Vec::new());
    }

    struct MatchSpec {
        obj: ObjectRow,
        rule_code: String,
        rule_id: String,
        verified: CloseVerification,
        tampered_quarantine_id: Option<crate::model::QuarantineItemId>,
    }

    let mut matched: Vec<MatchSpec> = Vec::new();

    // 1. Path, worktree, worktree-prune, and tampered-quarantine matches.
    if !prepared.paths.is_empty()
        || !prepared.worktrees.is_empty()
        || !prepared.worktree_prunes.is_empty()
    {
        // 1a. Tampered held quarantine artifacts (O(held items), zero full-table scan).
        // Safeguard for `Status::Quarantined`: never match on the old original
        // path that `brot` already moved into quarantine; only match if a path
        // close targeted a `Held` quarantine artifact path and it is now absent.
        if !prepared.paths.is_empty() {
            for q in tx.quarantine_items(&[QuarantineState::Held])? {
                let q_path = Path::new(&q.quarantine_path);
                let hit = prepared.paths.iter().find(|p| {
                    p.forms.iter().any(|f| {
                        f == q_path
                            || (p.recursive && q_path.starts_with(f))
                            || f.starts_with(q_path)
                    })
                });
                if let Some(hit) = hit
                    && matches!(svc.ports.fs.lstat(q_path), Ok(None))
                    && let Some(obj) = tx.object(q.object_id)?
                    && obj.status == Status::Quarantined
                {
                    matched.push(MatchSpec {
                        obj,
                        rule_code: hit.rule_code.clone(),
                        rule_id: hit.rule_id.clone(),
                        verified: CloseVerification::Verified,
                        tampered_quarantine_id: Some(q.id),
                    });
                }
            }
        }

        // 1b. Live path-bearing / worktree candidates via `objects_live_status`
        // partial index (zero full-table `objects(None)` scan, zero git calls).
        let live_types: &[&str] = if !prepared.paths.is_empty() {
            &["file", "directory", "worktree"]
        } else {
            &["worktree"]
        };
        for obj in tx.live_objects(live_types)? {
            let Some(obj_path_str) = stored_object_path(&obj) else {
                continue;
            };
            let obj_path = Path::new(obj_path_str);

            if let Some(hit) = prepared.paths.iter().find(|p| {
                p.forms.iter().any(|f| {
                    let exact = f == obj_path
                        && p.required_type.as_deref().is_none_or(|t| t == obj.type_key);
                    exact || (p.recursive && f != obj_path && obj_path.starts_with(f))
                })
            }) {
                // Always verify the exact tracked object path is still absent via `lstat`
                // inside `apply_closes` so a concurrent recreation is never marked closed.
                if matches!(svc.ports.fs.lstat(obj_path), Ok(None)) {
                    matched.push(MatchSpec {
                        obj,
                        rule_code: hit.rule_code.clone(),
                        rule_id: hit.rule_id.clone(),
                        verified: CloseVerification::Verified,
                        tampered_quarantine_id: None,
                    });
                    continue;
                }
            }

            if obj.type_key == "worktree" {
                let wt_revision_ok = prepared
                    .observed_worktrees
                    .as_ref()
                    .is_none_or(|obs| obs.get(&obj.id) == Some(&obj.revision));
                if let Some(w) = prepared.worktrees.iter().find(|w| {
                    w.verification.covers(obj.id) && w.forms.iter().any(|f| f == obj_path)
                }) && wt_revision_ok
                    && matches!(svc.ports.fs.lstat(obj_path), Ok(None))
                {
                    matched.push(MatchSpec {
                        obj,
                        rule_code: w.rule_code.clone(),
                        rule_id: w.rule_id.clone(),
                        verified: CloseVerification::Verified,
                        tampered_quarantine_id: None,
                    });
                    continue;
                }
                let stored_repo = stored_worktree_repo(&obj).map(Path::new);
                if wt_revision_ok
                    && let Some(prune) = prepared.worktree_prunes.iter().find(|pr| {
                        stored_repo.is_some_and(|r| r == pr.repo_dir.as_path())
                            && !pr.still_linked.iter().any(|live| live == obj_path)
                    })
                    && matches!(svc.ports.fs.lstat(obj_path), Ok(None))
                {
                    matched.push(MatchSpec {
                        obj,
                        rule_code: prune.rule_code.clone(),
                        rule_id: prune.rule_id.clone(),
                        verified: CloseVerification::Verified,
                        tampered_quarantine_id: None,
                    });
                }
            }
        }
    }

    // 2. Direct keyed matches (`branch`, remote `branch`, `pr`, custom).
    for entry in &prepared.keys {
        let obj = if entry.type_key == "pr" {
            // Filter out terminal/quarantined aliases BEFORE checking ambiguity
            // so marking a duplicate alias `cleaned` unblocks auto-close (MJ1).
            let live_matches: Vec<ObjectRow> = live_pr_aliases(tx, &entry.key)?;
            // If a protected PR collision from v14 still has multiple live rows,
            // defer auto-close rather than closing one alias inconsistently (F04).
            if live_matches.len() > 1 {
                continue;
            }
            live_matches.into_iter().next()
        } else {
            tx.object_by_locator(&entry.type_key, &entry.key)?
        };
        if let Some(obj) = obj {
            if matches!(
                obj.status,
                Status::Cleaned | Status::Gone | Status::Quarantined
            ) {
                continue;
            }
            // CAS guard for locally verified keyed closes (local branches):
            // if the object changed revision or was newly registered after the
            // external git probe ran, skip the stale close (MA06).
            if entry.verified == CloseVerification::Verified
                && entry.expected_object != Some((obj.id, obj.revision))
            {
                continue;
            }
            if matched.iter().any(|m| m.obj.id == obj.id) {
                continue;
            }
            matched.push(MatchSpec {
                obj,
                rule_code: entry.rule_code.clone(),
                rule_id: entry.rule_id.clone(),
                verified: entry.verified,
                tampered_quarantine_id: None,
            });
        }
    }

    matched.sort_by_key(|m| m.obj.id);
    // Load active clean_claims once if any matched object is in `Cleaning`.
    // Hooks run without object advisory locks and must NEVER delete a live or
    // multi-object claim row out from under `brot object clean` or `doctor --fix`
    // recovery. Only an unclaimed (orphaned) `Cleaning` row may be auto-closed.
    let claimed_ids: std::collections::BTreeSet<ObjectId> =
        if matched.iter().any(|m| m.obj.status == Status::Cleaning) {
            tx.claims(None)?
                .into_iter()
                .flat_map(|c| [c.object_id, c.leader_id])
                .collect()
        } else {
            std::collections::BTreeSet::new()
        };
    let mut closed = Vec::with_capacity(matched.len());

    for m in matched {
        let prior = m.obj.status;
        if m.obj.planes.ledger_state == LedgerState::Restoring
            || (prior == Status::Cleaning && claimed_ids.contains(&m.obj.id))
        {
            continue;
        }
        let open_blockers = tx
            .blockers(Some(m.obj.id))?
            .into_iter()
            .filter(|b| b.state == BlockerState::Open)
            .count();
        let bypass = matches!(prior, Status::Keep | Status::Cleaning | Status::Quarantined)
            || open_blockers > 0;

        if let Some(qid) = m.tampered_quarantine_id {
            tx.set_quarantine_state(qid, QuarantineState::Abandoned, now)?;
            svc.detach_held_backup_refs_tx(tx, actor, &m.obj, now)?;
        }

        let reason = if bypass {
            if open_blockers > 0 {
                format!(
                    "auto-closed by hook ({}); bypassed {} ({open_blockers} open blocker(s))",
                    m.rule_code,
                    prior.as_str()
                )
            } else {
                format!(
                    "auto-closed by hook ({}); bypassed {}",
                    m.rule_code,
                    prior.as_str()
                )
            }
        } else {
            format!("auto-closed by hook ({})", m.rule_code)
        };

        let import = tx.newest_action(Action::Import)?;
        let prior_validation_reason =
            super::scope::effective_validation_reason(tx, &m.obj, import.as_ref())?;
        // ADR-0001 §2.2 item 2 (CF-2): verified hook closes dispose the object
        // (`Cleaned`); unverified hook closes record `absent(unverified)` with
        // `ledger_state = 'none'`, preserving `intent`, `needs_validation`, and
        // `validation_reason` so derived status stays `active`/`blocked`/`keep`
        // until verified.
        let (planes, next_status, next_reason, next_needs_validation) = match m.verified {
            CloseVerification::Verified => {
                let planes = ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Absent,
                    observed_confidence: Some(ObservedConfidence::Verified),
                    observed_fingerprint: m.obj.planes.observed_fingerprint.clone(),
                    observed_reason: Some(reason.clone()),
                    observed_at: Some(now.to_owned()),
                    ledger_state: LedgerState::Disposed,
                };
                (planes, Status::Cleaned, reason, false)
            }
            CloseVerification::Unverified => {
                let planes = ObjectPlanes {
                    intent: m.obj.planes.intent,
                    observed_state: ObservedState::Absent,
                    observed_confidence: Some(ObservedConfidence::Unverified),
                    observed_fingerprint: m.obj.planes.observed_fingerprint.clone(),
                    observed_reason: Some(reason.clone()),
                    observed_at: Some(now.to_owned()),
                    ledger_state: LedgerState::None,
                };
                let (derived_status, derived_reason) = derive_status(&StatusFacts {
                    planes: &planes,
                    current: m.obj.status,
                    current_reason: &m.obj.status_reason,
                    requested_reason: Some(&reason),
                    open_blockers,
                });
                (
                    planes,
                    derived_status,
                    derived_reason,
                    m.obj.needs_validation,
                )
            }
        };
        tx.set_status(
            m.obj.id,
            &StatusUpdate {
                status: next_status,
                reason: next_reason,
                needs_validation: next_needs_validation,
                checked_at: now.to_owned(),
                now: now.to_owned(),
                planes,
            },
        )?;
        tx.set_close_metadata(
            m.obj.id,
            &CloseMetadata {
                verified: Some(m.verified),
                rule: Some(m.rule_code.clone()),
                prior_status: Some(prior),
                bypass,
            },
        )?;
        let mut detail = json!({
            "rule_code": m.rule_code,
            "rule_id": m.rule_id,
            "verified": m.verified.as_str(),
            "prior_status": prior.as_str(),
            "prior_needs_validation": m.obj.needs_validation,
            "prior_validation_reason": prior_validation_reason.map(crate::model::ValidationReason::as_str),
            "open_blockers": open_blockers,
            "bypass": bypass,
            "event": event_name,
        });
        if let Some(qid) = m.tampered_quarantine_id {
            detail["tampered_quarantine_item"] = json!(qid.to_string());
        }
        svc.log(tx, actor, Action::CleanHook, Some(m.obj.id), &detail, now)?;

        closed.push(ClosedObject {
            id: m.obj.id,
            rule_code: m.rule_code,
            prior_status: prior,
            verified: m.verified,
            bypass,
        });
    }

    Ok(closed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_output_error_guard_distinguishes_success_and_failure() {
        assert!(!codex_output_looks_failed(None));
        assert!(!codex_output_looks_failed(Some("")));
        assert!(!codex_output_looks_failed(Some(
            "✓ Merged pull request #42 (Add feature)\n"
        )));
        assert!(!codex_output_looks_failed(Some(
            "To https://github.com/acme/app.git\n - [deleted] feat/done\n"
        )));
        assert!(codex_output_looks_failed(Some(
            "GraphQL: Pull request #42 is not mergeable"
        )));
        assert!(codex_output_looks_failed(Some(
            "fatal: couldn't find remote ref feat/missing"
        )));
        assert!(codex_output_looks_failed(Some(
            "! [remote rejected] feat/main (protected branch hook declined)"
        )));
        assert!(codex_output_looks_failed(Some(
            "{\"isError\":true,\"content\":\"404 Not Found\"}"
        )));
    }

    #[test]
    fn tampered_quarantined_and_cleaning_bypasses_record_telemetry_and_safeguard_original_path() {
        use crate::fakes::{FakeFs, FakeGit, FixedClock};
        use crate::model::{
            ClaimRow, Harness, NewObject, NewQuarantineItem, QuarantineMarker, Source, StartSource,
        };
        use crate::service::HostFacts;
        use crate::store::{self, InMemoryStore};
        use crate::types::builtin_registry;

        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let now = "2026-12-19T00:00:00Z";
        let clock = FixedClock::new(now.parse().unwrap());
        let host = HostFacts {
            hostname: "host-a".to_owned(),
            os_user: "dev".to_owned(),
            brot_version: "0.11.0".to_owned(),
        };
        let types = builtin_registry();
        let ports = Ports { fs: &fs, git: &git };
        let svc = Services {
            store: &store,
            types: &types,
            ports,
            clock: &clock,
            host: &host,
        };

        let orig_q = PathBuf::from("/Users/dev/outside/quarantined.txt");
        let held_q =
            PathBuf::from("/Users/dev/.local/share/brot/quarantine/item-1/quarantined.txt");
        let claimed_cleaning_p = PathBuf::from("/Users/dev/outside/cleaning-claimed.txt");
        let unclaimed_cleaning_p = PathBuf::from("/Users/dev/outside/cleaning-orphaned.txt");

        let (sid, q_obj_id, q_item_id, claimed_id, unclaimed_id) = store::write(&store, |tx| {
            let sid =
                tx.insert_session(&Harness::ClaudeCode.slug(), "s1", StartSource::Startup, now)?;
            let q_id = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: format!("file:{}", orig_q.display()),
                locator_json: json!({ "path": orig_q.display().to_string() }).to_string(),
                status: Status::Quarantined,
                needs_validation: false,
                status_reason: "quarantined".to_owned(),
                now: now.to_owned(),
                planes: ObjectPlanes::for_initial_status(Status::Quarantined, now),
            })?;
            tx.insert_registration(q_id, Some(sid), Source::Agent, "cli", now)?;
            let qid = tx.insert_quarantine_item(&NewQuarantineItem {
                object_id: q_id,
                original_path: orig_q.display().to_string(),
                quarantine_path: held_q.display().to_string(),
                attempt_token: "tok-q1".to_owned(),
                now: now.to_owned(),
            })?;
            tx.set_quarantine_marker(qid, QuarantineMarker::Verified, Some(now))?;
            tx.set_quarantine_state(qid, QuarantineState::Held, now)?;

            // Claimed `Cleaning` object (active/unrecovered clean group): hook must NOT delete its claim.
            let claimed_id = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: format!("file:{}", claimed_cleaning_p.display()),
                locator_json: json!({ "path": claimed_cleaning_p.display().to_string() })
                    .to_string(),
                status: Status::Cleaning,
                needs_validation: false,
                status_reason: "cleaning".to_owned(),
                now: now.to_owned(),
                planes: ObjectPlanes::for_initial_status(Status::Cleaning, now),
            })?;
            tx.insert_registration(claimed_id, Some(sid), Source::Agent, "cli", now)?;
            tx.insert_claim(&ClaimRow {
                object_id: claimed_id,
                leader_id: claimed_id,
                prior_status: Status::Active,
                prior_reason: "registered".to_owned(),
                session_id: Some(sid),
                mode: None,
                backup_ref: None,
                effect_started_at: None,
                created_at: now.to_owned(),
            })?;

            // Unclaimed `Cleaning` object (no claim row): safe to auto-close with `bypass = true`.
            let unclaimed_id = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: format!("file:{}", unclaimed_cleaning_p.display()),
                locator_json: json!({ "path": unclaimed_cleaning_p.display().to_string() })
                    .to_string(),
                status: Status::Cleaning,
                needs_validation: false,
                status_reason: "cleaning".to_owned(),
                now: now.to_owned(),
                planes: ObjectPlanes::for_initial_status(Status::Cleaning, now),
            })?;
            tx.insert_registration(unclaimed_id, Some(sid), Source::Agent, "cli", now)?;

            Ok((sid, q_id, qid, claimed_id, unclaimed_id))
        })
        .unwrap();

        let actor = Actor {
            session: Some((sid, Harness::ClaudeCode.slug())),
            source: Source::Hook,
        };
        let cfg = Config::default();

        // 1. Targeting the already-absent ORIGINAL path of a `Quarantined` object must NOT touch it!
        fs.file(&held_q);
        let prep_orig = prepare(
            &[DeleteTarget::Path {
                path: orig_q.clone(),
                cwd: None,
                recursive: false,
                rule: DeleteRule::Rm,
            }],
            &cfg,
            true,
            false,
            None,
            &types,
            &ports,
        );
        let closed_orig = store::write(&store, |tx| {
            apply_closes(&svc, tx, &actor, &prep_orig, "post-tool-use", now)
        })
        .unwrap();
        assert!(
            closed_orig.is_empty(),
            "original path must not close quarantined item"
        );

        // 2. Removing the LIVE `Held` quarantine artifact closes `Quarantined -> Cleaned`;
        //    removing unclaimed `Cleaning` closes with `bypass = true`;
        //    claimed `Cleaning` stays untouched so `clean_claims` / `doctor --fix` recovery stays intact.
        let fs2 = FakeFs::new();
        let ports2 = Ports {
            fs: &fs2,
            git: &git,
        };
        let svc2 = Services {
            store: &store,
            types: &types,
            ports: ports2,
            clock: &clock,
            host: &host,
        };
        let prep_tamper = prepare(
            &[
                DeleteTarget::Path {
                    path: held_q.clone(),
                    cwd: None,
                    recursive: false,
                    rule: DeleteRule::Rm,
                },
                DeleteTarget::Path {
                    path: claimed_cleaning_p.clone(),
                    cwd: None,
                    recursive: false,
                    rule: DeleteRule::Rm,
                },
                DeleteTarget::Path {
                    path: unclaimed_cleaning_p.clone(),
                    cwd: None,
                    recursive: false,
                    rule: DeleteRule::Rm,
                },
            ],
            &cfg,
            true,
            false,
            None,
            &types,
            &ports2,
        );
        let closed = store::write(&store, |tx| {
            apply_closes(&svc2, tx, &actor, &prep_tamper, "post-tool-use", now)
        })
        .unwrap();
        assert_eq!(closed.len(), 2);

        store::read(&store, |tx| {
            let q_row = tx.object(q_obj_id)?.unwrap();
            assert_eq!(q_row.status, Status::Cleaned);
            assert_eq!(q_row.close.verified, Some(CloseVerification::Verified));
            assert_eq!(q_row.close.rule.as_deref(), Some("X301"));
            assert_eq!(q_row.close.prior_status, Some(Status::Quarantined));
            assert!(q_row.close.bypass);
            let q_item = tx.quarantine_item(q_item_id)?.unwrap();
            assert_eq!(q_item.state, QuarantineState::Abandoned);

            let claimed_row = tx.object(claimed_id)?.unwrap();
            assert_eq!(
                claimed_row.status,
                Status::Cleaning,
                "claimed cleaning object must not be closed by hook"
            );
            assert!(
                tx.claim(claimed_id)?.is_some(),
                "active clean_claims row must remain intact"
            );

            let unclaimed_row = tx.object(unclaimed_id)?.unwrap();
            assert_eq!(unclaimed_row.status, Status::Cleaned);
            assert_eq!(unclaimed_row.close.prior_status, Some(Status::Cleaning));
            assert!(unclaimed_row.close.bypass);
            Ok(())
        })
        .unwrap();

        // 3. `gh pr merge` output indicating merge-queue / auto-merge must NOT close the PR
        //    even when `exit_known == true`.
        let prep_queued = prepare(
            &[DeleteTarget::Pr {
                url: Some("https://github.com/acme/web-app/pull/88".to_owned()),
                number: Some(88),
                repo: None,
                cwd: None,
                rule: DeleteRule::GhPrMerge,
            }],
            &cfg,
            true,
            false,
            Some("✓ Added pull request #88 to the merge queue\n"),
            &types,
            &ports2,
        );
        assert!(
            prep_queued.is_empty(),
            "merge-queue output must not produce an auto-close candidate"
        );
    }

    #[test]
    fn unverified_pr_close_does_not_satisfy_object_cleaned_or_prune() {
        use crate::fakes::{FakeFs, FakeGit, FixedClock};
        use crate::model::{NewObject, Source};
        use crate::service::HostFacts;
        use crate::store::{self, InMemoryStore};
        use crate::types::builtin_registry;

        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let now = "2026-12-19T00:00:00Z";
        let clock = FixedClock::new(now.parse().unwrap());
        let host = HostFacts {
            hostname: "host-a".to_owned(),
            os_user: "dev".to_owned(),
            brot_version: "0.11.0".to_owned(),
        };
        let types = builtin_registry();
        let ports = Ports { fs: &fs, git: &git };
        let svc = Services {
            store: &store,
            types: &types,
            ports,
            clock: &clock,
            host: &host,
        };

        let pr_id = store::write(&store, |tx| {
            let id = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: "pr:https://github.com/acme/app/pull/55".to_owned(),
                locator_json: json!({ "url": "https://github.com/acme/app/pull/55" }).to_string(),
                status: Status::Active,
                needs_validation: true,
                status_reason: "hook".to_owned(),
                now: "2020-01-01T00:00:00.000Z".to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            tx.set_status(
                id,
                &StatusUpdate {
                    status: Status::Cleaned,
                    reason: "auto-closed by hook (X201)".to_owned(),
                    needs_validation: false,
                    checked_at: "2020-01-02T00:00:00.000Z".to_owned(),
                    now: "2020-01-02T00:00:00.000Z".to_owned(),
                    planes: ObjectPlanes {
                        intent: Intent::Ephemeral,
                        observed_state: ObservedState::Absent,
                        observed_confidence: Some(ObservedConfidence::Unverified),
                        observed_fingerprint: None,
                        observed_reason: Some("auto-closed by hook (X201)".to_owned()),
                        observed_at: Some("2020-01-02T00:00:00.000Z".to_owned()),
                        ledger_state: LedgerState::Disposed,
                    },
                },
            )?;
            tx.set_close_metadata(
                id,
                &CloseMetadata {
                    verified: Some(CloseVerification::Unverified),
                    rule: Some("X201".to_owned()),
                    prior_status: Some(Status::Active),
                    bypass: false,
                },
            )?;
            svc.log(
                tx,
                &Actor {
                    session: None,
                    source: Source::Hook,
                },
                Action::CleanHook,
                Some(id),
                &json!({ "rule_code": "X201", "prior_needs_validation": true }),
                "2020-01-02T00:00:00.000Z",
            )?;
            Ok(id)
        })
        .unwrap();

        // 1. `object-cleaned` checked blocker returns FalseBecause (not True or Unknown!)
        //    for an unverified close so previously satisfied blockers reopen, pointing to
        //    `brot reconcile --verify-only`.
        store::read(&store, |r| {
            let tri = super::super::evaluate::object_cleaned(r, Some(&pr_id.to_string()))?;
            match &tri {
                crate::types::Tri::FalseBecause(msg) => {
                    assert!(
                        msg.contains("brot reconcile --verify-only --all")
                            && msg.contains("--network"),
                        "unverified close blocker message should hint --all and --network: {msg}"
                    );
                }
                other => {
                    panic!("unverified close must not satisfy object-cleaned blocker: {other:?}")
                }
            }
            // 2. `db prune` must not prune an unverified close even past cutoff.
            let snap = r.snapshot()?;
            let plan = crate::dbio::prune_plan(&snap.tables, "2026-01-01T00:00:00.000Z");
            assert!(
                !plan.prune.contains(&pr_id),
                "unverified close must not be pruned before verification"
            );
            Ok(())
        })
        .unwrap();

        // 3. `mark-cleaned` returning `Unverifiable` on an already-`Cleaned` + `Unverified` PR
        //    must preserve `CloseVerification::Unverified`.
        let mc = svc
            .object_mark_cleaned(
                &crate::service::Caller {
                    session: None,
                    source: Source::Human,
                },
                pr_id,
                None,
                crate::service::Checks::Skip("offline"),
            )
            .unwrap();
        assert_eq!(mc.verified, crate::service::Verified::Unverifiable);
        assert_eq!(
            mc.object.close.verified,
            Some(CloseVerification::Unverified),
            "unverifiable mark-cleaned must preserve unverified close guard"
        );
    }

    #[test]
    fn pr70_review_regressions_pending_json_worktree_type_lstat_and_meta() {
        use crate::fakes::{FakeFs, FakeGit, FakeRepo, FixedClock};
        use crate::model::{Harness, NewObject, Source, StartSource};
        use crate::service::HostFacts;
        use crate::store::{self, InMemoryStore};
        use crate::types::builtin_registry;

        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let now = "2026-12-19T00:00:00Z";
        let clock = FixedClock::new(now.parse().unwrap());
        let host = HostFacts {
            hostname: "host-a".to_owned(),
            os_user: "dev".to_owned(),
            brot_version: "0.11.0".to_owned(),
        };
        let types = builtin_registry();
        let cfg = Config::default();

        // 1. Pretty-printed JSON `{"isError": true}` is recognized as failed output.
        assert!(codex_output_looks_failed(Some(
            r#"{"isError": true, "message": "Validation failed"}"#
        )));
        assert!(codex_output_looks_failed(Some(
            r#"{"is_error": true, "detail": "boom"}"#
        )));

        // 2. Pending background runs (Muse `background_running`) skip unverified PR closes.
        let ports = Ports { fs: &fs, git: &git };
        let prep_pending = prepare(
            &[DeleteTarget::Pr {
                url: Some("https://github.com/acme/app/pull/99".to_owned()),
                number: Some(99),
                repo: None,
                cwd: None,
                rule: DeleteRule::GhPrClose,
            }],
            &cfg,
            false,
            true,
            None,
            &types,
            &ports,
        );
        assert!(
            prep_pending.is_empty(),
            "pending background shell call must not mark PR closed"
        );

        // 3. Worktree close requires affirmative `linked_worktrees` exclusion (failing git
        //    leaves worktree open; valid owning repo without worktree closes it).
        let (wt_id, file_id, recreated_id, sid) = store::write(&store, |tx| {
            let sid = tx.insert_session(
                &Harness::ClaudeCode.slug(),
                "s-wt",
                StartSource::Startup,
                now,
            )?;
            let wt_id = tx.insert_object(&NewObject {
                type_key: "worktree".to_owned(),
                subtype: None,
                locator_key: "worktree:/wt/gone?repo=/repo/.git".to_owned(),
                locator_json: json!({ "path": "/wt/gone", "repo": "/repo/.git" }).to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "test".to_owned(),
                now: now.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            let file_id = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/tmp/typed-item".to_owned(),
                locator_json: json!({ "path": "/tmp/typed-item" }).to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "test".to_owned(),
                now: now.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            let recreated_id = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/tmp/recreated".to_owned(),
                locator_json: json!({ "path": "/tmp/recreated" }).to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "test".to_owned(),
                now: now.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            Ok((wt_id, file_id, recreated_id, sid))
        })
        .unwrap();

        let actor = Actor {
            session: Some((sid, Harness::ClaudeCode.slug())),
            source: Source::Hook,
        };
        let svc = Services {
            store: &store,
            types: &types,
            ports,
            clock: &clock,
            host: &host,
        };

        // Without repo registered in FakeGit, `linked_worktrees` fails -> worktree NOT closed.
        let wt_targets = [DeleteTarget::Worktree {
            path: PathBuf::from("/wt/gone"),
            cwd: None,
            rule: DeleteRule::HarnessWorktreeRemove,
        }];
        let prep_wt = prepare_with_store(
            &wt_targets,
            &cfg,
            true,
            false,
            None,
            &types,
            &ports,
            Some(&store),
        )
        .unwrap();
        let closed_no_git = store::write(&store, |tx| {
            apply_closes(&svc, tx, &actor, &prep_wt, "post-tool-use", now)
        })
        .unwrap();
        assert!(
            closed_no_git.is_empty(),
            "worktree must not close without affirmative linked_worktrees check"
        );

        // Once `/repo/.git` is known to FakeGit without `/wt/gone`, fallback
        // verification runs in `prepare_with_store` (OUTSIDE the write tx) and
        // `apply_closes` succeeds without invoking git inside the write tx.
        git.repo(FakeRepo {
            common_dir: PathBuf::from("/repo/.git"),
            worktrees: vec![PathBuf::from("/repo")],
            ..FakeRepo::default()
        });
        let prep_wt_verified = prepare_with_store(
            &wt_targets,
            &cfg,
            true,
            false,
            None,
            &types,
            &ports,
            Some(&store),
        )
        .unwrap();
        assert!(prep_wt_verified.worktrees[0].verification.covers(wt_id));
        let closed_with_git = store::write(&store, |tx| {
            apply_closes(&svc, tx, &actor, &prep_wt_verified, "post-tool-use", now)
        })
        .unwrap();
        assert_eq!(closed_with_git.len(), 1);
        assert_eq!(closed_with_git[0].id, wt_id);
        assert_eq!(
            store.whole_object_reads(),
            0,
            "close prepare_with_store and apply_closes must never call objects(None)"
        );

        // 4. Custom `directory` close rule must not close an exact tracked `file` at same path.
        let dir_cfg = crate::rules::resolve_config(&[crate::config::LayerTable {
            layer: crate::config::Layer::User,
            origin: "/u/brot_config.toml".to_owned(),
            table: json!({
                "close": {
                    "custom-rules": [{
                        "name": "rmdir-wrap",
                        "code": "UX109",
                        "argv-prefix": ["rmdir-wrap"],
                        "object-type": "directory",
                        "locator-from": "last-arg"
                    }]
                }
            }),
        }])
        .unwrap();
        let prep_dir = prepare(
            &[DeleteTarget::CustomClose {
                object_type: "directory".to_owned(),
                subtype: None,
                locator: "/tmp/typed-item".to_owned(),
                cwd: None,
                recursive: false,
                rule_code: "UX109".to_owned(),
                rule_id: "close.custom.rmdir-wrap".to_owned(),
                config_key: "custom.rmdir-wrap".to_owned(),
            }],
            &dir_cfg,
            true,
            false,
            None,
            &types,
            &ports,
        );
        let closed_wrong_type = store::write(&store, |tx| {
            apply_closes(&svc, tx, &actor, &prep_dir, "post-tool-use", now)
        })
        .unwrap();
        assert!(
            closed_wrong_type.is_empty(),
            "custom directory rule must not close exact file row {file_id}"
        );

        // 5. File recreated between `prepare` and `apply_closes` is NOT closed.
        let prep_recreated = prepare(
            &[DeleteTarget::Path {
                path: PathBuf::from("/tmp/recreated"),
                cwd: None,
                recursive: false,
                rule: DeleteRule::Rm,
            }],
            &cfg,
            true,
            false,
            None,
            &types,
            &ports,
        );
        assert_eq!(prep_recreated.paths.len(), 1);
        fs.file("/tmp/recreated");
        let closed_recreated = store::write(&store, |tx| {
            apply_closes(&svc, tx, &actor, &prep_recreated, "post-tool-use", now)
        })
        .unwrap();
        assert!(
            closed_recreated.is_empty(),
            "file {recreated_id} recreated before apply_closes must not close"
        );

        // 6. `InMemoryStore::meta_set` / `meta_get` keep reserved `machine_id` and `id_floor.*` consistent.
        store::write(&store, |tx| {
            tx.meta_set("machine_id", "mach-updated")?;
            tx.meta_set("id_floor.objects", "42")?;
            assert_eq!(tx.meta_get("machine_id")?.as_deref(), Some("mach-updated"));
            assert_eq!(tx.meta_get("id_floor.objects")?.as_deref(), Some("42"));
            Ok(())
        })
        .unwrap();
    }

    /// MA06: Hook-driven local branch close captures `(id, revision)` BEFORE
    /// `git.ref_exists` and refuses to apply a stale `Verified` close when the
    /// branch is concurrently recreated/re-registered or newly registered
    /// between `prepare_with_store` and `apply_closes`.
    #[test]
    fn local_branch_close_rejects_stale_verified_probe_on_concurrent_mutation() {
        use crate::fakes::{FakeFs, FakeGit, FakeRepo, FixedClock};
        use crate::model::{Harness, NewObject, Source, StartSource, StatusUpdate};
        use crate::service::HostFacts;
        use crate::store::{self, InMemoryStore};
        use crate::types::builtin_registry;

        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        git.repo(FakeRepo {
            common_dir: PathBuf::from("/repo/.git"),
            worktrees: vec![PathBuf::from("/repo")],
            remotes: [(
                "origin".to_owned(),
                "https://ghe.corp/Acme/Demo.git".to_owned(),
            )]
            .into(),
            ..FakeRepo::default()
        });
        let now = "2026-12-19T00:00:00Z";
        let clock = FixedClock::new(now.parse().unwrap());
        let host = HostFacts {
            hostname: "host-a".to_owned(),
            os_user: "dev".to_owned(),
            brot_version: "0.12.0".to_owned(),
        };
        let types = builtin_registry();
        let ports = Ports { fs: &fs, git: &git };
        let svc = Services {
            store: &store,
            types: &types,
            ports,
            clock: &clock,
            host: &host,
        };
        let cfg = Config::default();

        let (sid, branch_a, branch_b) = store::write(&store, |tx| {
            let sid = tx.insert_session(
                &Harness::ClaudeCode.slug(),
                "s-br",
                StartSource::Startup,
                now,
            )?;
            let a = tx.insert_object(&NewObject {
                type_key: "branch".to_owned(),
                subtype: None,
                locator_key: local_branch_locator_key("/repo/.git", "refs/heads/topic-a"),
                locator_json: json!({ "repo": "/repo/.git", "ref": "refs/heads/topic-a" })
                    .to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "test".to_owned(),
                now: now.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            let b = tx.insert_object(&NewObject {
                type_key: "branch".to_owned(),
                subtype: None,
                locator_key: local_branch_locator_key("/repo/.git", "refs/heads/topic-b"),
                locator_json: json!({ "repo": "/repo/.git", "ref": "refs/heads/topic-b" })
                    .to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "test".to_owned(),
                now: now.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            Ok((sid, a, b))
        })
        .unwrap();

        let actor = Actor {
            session: Some((sid, Harness::ClaudeCode.slug())),
            source: Source::Hook,
        };

        // Gather probes while topic-a, topic-b, and untracked topic-c are absent in git.
        let prep = prepare_with_store(
            &[
                DeleteTarget::Branch {
                    ref_name: "refs/heads/topic-a".to_owned(),
                    short_name: "topic-a".to_owned(),
                    repo_dir: Some(PathBuf::from("/repo")),
                    rule: DeleteRule::GitBranchDelete,
                },
                DeleteTarget::Branch {
                    ref_name: "refs/heads/topic-b".to_owned(),
                    short_name: "topic-b".to_owned(),
                    repo_dir: Some(PathBuf::from("/repo")),
                    rule: DeleteRule::GitBranchDelete,
                },
                DeleteTarget::Branch {
                    ref_name: "refs/heads/topic-c".to_owned(),
                    short_name: "topic-c".to_owned(),
                    repo_dir: Some(PathBuf::from("/repo")),
                    rule: DeleteRule::GitBranchDelete,
                },
                // MI06: `--hostname ghe.corp:443` normalizes to match `origin_host = ghe.corp`.
                DeleteTarget::ApiRemoteRef {
                    hostname: Some("ghe.corp:443".to_owned()),
                    owner_repo: "acme/demo".to_owned(),
                    ref_name: "refs/heads/remote-feat".to_owned(),
                    cwd: Some(PathBuf::from("/repo")),
                },
            ],
            &cfg,
            true,
            false,
            None,
            &types,
            &ports,
            Some(&store),
        )
        .unwrap();
        // topic-c was absent from registry at gather time -> skipped completely.
        assert_eq!(prep.keys.len(), 3, "{:?}", prep.keys);

        // Interleave BEFORE `apply_closes`:
        // 1) topic-a is concurrently re-registered (revision increments);
        // 2) topic-c is concurrently registered for the first time.
        let branch_c = store::write(&store, |tx| {
            tx.set_status(
                branch_a,
                &StatusUpdate {
                    status: Status::Active,
                    reason: "recreated".to_owned(),
                    needs_validation: false,
                    checked_at: now.to_owned(),
                    now: now.to_owned(),
                    planes: ObjectPlanes::ephemeral_unknown(),
                },
            )?;
            let c = tx.insert_object(&NewObject {
                type_key: "branch".to_owned(),
                subtype: None,
                locator_key: local_branch_locator_key("/repo/.git", "refs/heads/topic-c"),
                locator_json: json!({ "repo": "/repo/.git", "ref": "refs/heads/topic-c" })
                    .to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "brand-new".to_owned(),
                now: now.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            Ok(c)
        })
        .unwrap();

        let closed = store::write(&store, |tx| {
            apply_closes(&svc, tx, &actor, &prep, "post-tool-use", now)
        })
        .unwrap();
        // Only unchanged `branch_b` closes; concurrently mutated `branch_a` and
        // newly registered `branch_c` stay Active!
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].id, branch_b);
        assert_eq!(closed[0].verified, CloseVerification::Verified);

        let (ra, rb, rc) = store::read(&store, |r| {
            Ok((
                r.object(branch_a)?.unwrap(),
                r.object(branch_b)?.unwrap(),
                r.object(branch_c)?.unwrap(),
            ))
        })
        .unwrap();
        assert_eq!(ra.status, Status::Active, "mutated branch must not close");
        assert_eq!(rb.status, Status::Cleaned, "unchanged branch closes");
        assert_eq!(
            rc.status,
            Status::Active,
            "newly registered branch must not close"
        );
    }

    /// T11: snapshot read failures in `prepare_with_store` must propagate as
    /// errors (not empty/skipped closes) so hook dispatch never persists an
    /// `ok` `delivery_key` receipt on transient read failure.
    #[test]
    fn prepare_with_store_propagates_snapshot_read_errors() {
        use crate::error::{BrotError, ErrorCode};
        use crate::fakes::{FakeFs, FakeGit, FakeRepo};
        use crate::store::{Store, StoreRead, StoreResult, StoreTx};
        use crate::types::builtin_registry;

        struct FailingReadStore;
        impl Store for FailingReadStore {
            fn read(
                &self,
                _f: &mut dyn FnMut(&dyn StoreRead) -> StoreResult<()>,
            ) -> StoreResult<()> {
                Err(BrotError::new(ErrorCode::Io, "database locked"))
            }
            fn write(
                &self,
                _f: &mut dyn FnMut(&mut dyn StoreTx) -> StoreResult<()>,
            ) -> StoreResult<()> {
                Err(BrotError::new(ErrorCode::Io, "database locked"))
            }
        }

        let types = builtin_registry();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        git.repo(FakeRepo {
            common_dir: PathBuf::from("/repo/.git"),
            worktrees: vec![PathBuf::from("/repo")],
            ..FakeRepo::default()
        });
        let ports = Ports { fs: &fs, git: &git };
        let mut cfg = Config::default();
        cfg.close.enabled = true;

        let branch_err = prepare_with_store(
            &[DeleteTarget::Branch {
                ref_name: "refs/heads/topic".to_owned(),
                short_name: "topic".to_owned(),
                repo_dir: Some(PathBuf::from("/repo")),
                rule: DeleteRule::GitBranchDelete,
            }],
            &cfg,
            true,
            false,
            None,
            &types,
            &ports,
            Some(&FailingReadStore),
        )
        .expect_err("branch snapshot read error must propagate");
        assert_eq!(branch_err.code, ErrorCode::Io);

        let wt_err = prepare_with_store(
            &[DeleteTarget::Worktree {
                path: PathBuf::from("/repo-wt"),
                cwd: Some(PathBuf::from("/repo")),
                rule: DeleteRule::GitWorktreeRemove,
            }],
            &cfg,
            true,
            false,
            None,
            &types,
            &ports,
            Some(&FailingReadStore),
        )
        .expect_err("worktree snapshot read error must propagate");
        assert_eq!(wt_err.code, ErrorCode::Io);
    }

    #[test]
    fn v16_unverified_close_and_restoring_regressions() {
        use crate::clean::End;
        use crate::config::DeleteMode;
        use crate::fakes::{FakeFs, FakeGit, FixedClock};
        use crate::model::{
            BlockerState, CloseMetadata, CloseVerification, Intent, LedgerState, NewObject,
            NewQuarantineItem, ObjectPlanes, ObservedConfidence, ObservedState, QuarantineMarker,
            QuarantineState, Source, Status,
        };
        use crate::service::{ClaimSpec, HostFacts, Services};
        use crate::store::{self, InMemoryStore};
        use crate::types::builtin_registry;

        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let types = builtin_registry();
        let clock = FixedClock::new("2026-12-20T00:00:00Z".parse().unwrap());
        let host = HostFacts {
            hostname: "h".to_owned(),
            os_user: "u".to_owned(),
            brot_version: "0.12.0".to_owned(),
        };
        let ports = Ports { fs: &fs, git: &git };
        let svc = Services {
            store: &store,
            types: &types,
            ports,
            clock: &clock,
            host: &host,
        };
        let now = "2026-12-20T00:00:00Z";

        // 1. Hook close skips `LedgerState::Restoring` (even with no clean_claims row),
        //    while still auto-closing an unclaimed orphaned `LedgerState::Claiming` row.
        let (restoring_id, orphan_claiming_id) = store::write(&store, |tx| {
            let r_id = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/w/restoring".to_owned(),
                locator_json: r#"{"path":"/w/restoring"}"#.to_owned(),
                status: Status::Cleaning,
                status_reason: "restoring".to_owned(),
                needs_validation: false,
                now: now.to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Unknown,
                    observed_confidence: None,
                    observed_fingerprint: None,
                    observed_reason: None,
                    observed_at: None,
                    ledger_state: LedgerState::Restoring,
                },
            })?;
            let qid = tx.insert_quarantine_item(&NewQuarantineItem {
                object_id: r_id,
                original_path: "/w/restoring".to_owned(),
                quarantine_path: "/q/restoring".to_owned(),
                attempt_token: "tok-r".to_owned(),
                now: now.to_owned(),
            })?;
            tx.set_quarantine_marker(qid, QuarantineMarker::Verified, Some(now))?;
            tx.set_quarantine_state(qid, QuarantineState::Held, now)?;
            tx.set_quarantine_marker(qid, QuarantineMarker::RestoreStarted, Some(now))?;
            let c_id = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/w/orphan-claiming".to_owned(),
                locator_json: r#"{"path":"/w/orphan-claiming"}"#.to_owned(),
                status: Status::Cleaning,
                status_reason: "orphaned".to_owned(),
                needs_validation: false,
                now: now.to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Unknown,
                    observed_confidence: None,
                    observed_fingerprint: None,
                    observed_reason: None,
                    observed_at: None,
                    ledger_state: LedgerState::Claiming,
                },
            })?;
            Ok((r_id, c_id))
        })
        .unwrap();

        let mut cfg = Config::default();
        cfg.close.enabled = true;
        let prep = prepare_with_store(
            &[
                DeleteTarget::Path {
                    path: PathBuf::from("/w/restoring"),
                    cwd: Some(PathBuf::from("/w")),
                    recursive: false,
                    rule: DeleteRule::Rm,
                },
                DeleteTarget::Path {
                    path: PathBuf::from("/w/orphan-claiming"),
                    cwd: Some(PathBuf::from("/w")),
                    recursive: false,
                    rule: DeleteRule::Rm,
                },
            ],
            &cfg,
            true,
            false,
            None,
            &types,
            &ports,
            Some(&store),
        )
        .unwrap();
        let actor = Actor {
            session: None,
            source: Source::Hook,
        };
        let closed = store::write(&store, |tx| {
            apply_closes(&svc, tx, &actor, &prep, "post-tool", now)
        })
        .unwrap();
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].id, orphan_claiming_id);
        let restoring_after = store::read(&store, |r| r.object(restoring_id))
            .unwrap()
            .unwrap();
        assert_eq!(restoring_after.status, Status::Cleaning);
        assert_eq!(
            restoring_after.planes.ledger_state,
            LedgerState::Restoring,
            "hook close must leave Restoring reservation untouched"
        );

        // 2. Live pending unverified close (`Active`, `Absent/Unverified/None`,
        //    `close.verified = Unverified`):
        //    (a) `object_cleaned` returns `Tri::FalseBecause` so a previously
        //        `Satisfied` blocker reopens to `Open`;
        //    (b) `mark-cleaned` with `Checks::Skip` (`Unverifiable`) preserves
        //        `close.verified == Unverified` and sets `observed_state = Unknown`;
        //    (c) `claim_tx` + `finish_tx(End::Cleaned)` (`MarkOnly`) preserves
        //        `close.verified == Unverified` across `Claiming` -> `Disposed`.
        let (pending_mark, pending_claim) = store::write(&store, |tx| {
            let make_pending = |tx: &mut dyn StoreTx, key: &str, url: &str| {
                let id = tx.insert_object(&NewObject {
                    type_key: "pr".to_owned(),
                    subtype: None,
                    locator_key: key.to_owned(),
                    locator_json: format!(r#"{{"url":"{url}"}}"#),
                    status: Status::Active,
                    status_reason: "auto-closed by hook (X201)".to_owned(),
                    needs_validation: true,
                    now: now.to_owned(),
                    planes: ObjectPlanes {
                        intent: Intent::Ephemeral,
                        observed_state: ObservedState::Absent,
                        observed_confidence: Some(ObservedConfidence::Unverified),
                        observed_fingerprint: None,
                        observed_reason: Some("auto-closed by hook (X201)".to_owned()),
                        observed_at: Some(now.to_owned()),
                        ledger_state: LedgerState::None,
                    },
                })?;
                tx.set_close_metadata(
                    id,
                    &CloseMetadata {
                        verified: Some(CloseVerification::Unverified),
                        rule: Some("X201".to_owned()),
                        prior_status: Some(Status::Active),
                        bypass: false,
                    },
                )?;
                Ok(id)
            };
            let p1 = make_pending(
                tx,
                "pr:https://github.com/o/r/pull/501",
                "https://github.com/o/r/pull/501",
            )?;
            let p2 = make_pending(
                tx,
                "pr:https://github.com/o/r/pull/502",
                "https://github.com/o/r/pull/502",
            )?;
            Ok((p1, p2))
        })
        .unwrap();

        // (a) `object_cleaned` reopens a previously `Satisfied` blocker.
        store::read(&store, |r| {
            let tri = super::super::evaluate::object_cleaned(r, Some(&pending_mark.to_string()))?;
            assert!(
                matches!(tri, crate::types::Tri::FalseBecause(_)),
                "expected FalseBecause, got {tri:?}"
            );
            assert_eq!(
                super::super::evaluate::next_state(&tri, BlockerState::Satisfied),
                BlockerState::Open
            );
            Ok(())
        })
        .unwrap();

        // (b) `mark-cleaned` with `Checks::Skip` (`Unverifiable`) preserves unverified close guard.
        let mc = svc
            .object_mark_cleaned(
                &crate::service::Caller {
                    session: None,
                    source: Source::Human,
                },
                pending_mark,
                None,
                crate::service::Checks::Skip("offline"),
            )
            .unwrap();
        assert_eq!(mc.verified, crate::service::Verified::Unverifiable);
        let mark_row = store::read(&store, |r| r.object(pending_mark))
            .unwrap()
            .unwrap();
        assert_eq!(mark_row.status, Status::Cleaned);
        assert_eq!(mark_row.planes.ledger_state, LedgerState::Disposed);
        assert_eq!(mark_row.planes.observed_state, ObservedState::Unknown);
        assert_eq!(mark_row.planes.observed_confidence, None);
        assert_eq!(
            mark_row.close.verified,
            Some(CloseVerification::Unverified),
            "unverifiable mark-cleaned on live pending close must preserve unverified guard"
        );
        assert!(mark_row.needs_close_verification());

        // (c) `claim_tx` + `finish_tx(End::Cleaned)` (`MarkOnly`) preserves unverified close guard.
        let human_actor = Actor {
            session: None,
            source: Source::Human,
        };
        store::write(&store, |tx| {
            svc.claim_tx(
                tx,
                &human_actor,
                &ClaimSpec {
                    leader: pending_claim,
                    members: &[],
                    mode: Some(DeleteMode::Quarantine),
                    backup_ref: None,
                    quarantine: None,
                    override_detail: None,
                },
                now,
            )?;
            let claimed = tx.object(pending_claim)?.unwrap();
            assert_eq!(claimed.planes.ledger_state, LedgerState::Claiming);
            assert_eq!(
                claimed.close.verified,
                Some(CloseVerification::Unverified),
                "claim_tx must preserve unverified close metadata"
            );
            svc.finish_tx(
                tx,
                &human_actor,
                pending_claim,
                End::Cleaned,
                crate::service::clean_tx::FinishCloseMode::PreserveUnverified,
                &json!({"mode": "mark-only"}),
                &[],
                now,
            )?;
            Ok(())
        })
        .unwrap();
        let finished = store::read(&store, |r| r.object(pending_claim))
            .unwrap()
            .unwrap();
        assert_eq!(finished.status, Status::Cleaned);
        assert_eq!(finished.planes.ledger_state, LedgerState::Disposed);
        assert_eq!(finished.planes.observed_state, ObservedState::Unknown);
        assert_eq!(finished.planes.observed_confidence, None);
        assert_eq!(
            finished.close.verified,
            Some(CloseVerification::Unverified),
            "unverified MarkOnly finish_tx must retain unverified close guard"
        );
        assert!(finished.needs_close_verification());

        // (d) Brot-performed disposals (`End::Purged`, non-mark-only `End::Cleaned`,
        //     and non-leader members) MUST clear `close.verified = Unverified` so
        //     `needs_close_verification()` becomes false and `object-cleaned` returns True!
        let (pending_purge_leader, pending_purge_member, pending_forge_clean) =
            store::write(&store, |tx| {
                let make = |tx: &mut dyn StoreTx, t: &str, key: &str, loc: &str| {
                    let id = tx.insert_object(&NewObject {
                        type_key: t.to_owned(),
                        subtype: None,
                        locator_key: key.to_owned(),
                        locator_json: loc.to_owned(),
                        status: Status::Active,
                        status_reason: "auto-closed by hook (X201)".to_owned(),
                        needs_validation: false,
                        now: now.to_owned(),
                        planes: ObjectPlanes {
                            intent: Intent::Ephemeral,
                            observed_state: ObservedState::Absent,
                            observed_confidence: Some(ObservedConfidence::Unverified),
                            observed_fingerprint: None,
                            observed_reason: Some("auto-closed by hook (X201)".to_owned()),
                            observed_at: Some(now.to_owned()),
                            ledger_state: LedgerState::None,
                        },
                    })?;
                    tx.set_close_metadata(
                        id,
                        &CloseMetadata {
                            verified: Some(CloseVerification::Unverified),
                            rule: Some("X201".to_owned()),
                            prior_status: Some(Status::Active),
                            bypass: false,
                        },
                    )?;
                    Ok(id)
                };
                let l = make(tx, "directory", "directory:/w/dir", r#"{"path":"/w/dir"}"#)?;
                let m = make(
                    tx,
                    "file",
                    "file:/w/dir/child",
                    r#"{"path":"/w/dir/child"}"#,
                )?;
                let f = make(
                    tx,
                    "pr",
                    "pr:https://github.com/o/r/pull/503",
                    r#"{"url":"https://github.com/o/r/pull/503"}"#,
                )?;
                Ok((l, m, f))
            })
            .unwrap();
        store::write(&store, |tx| {
            let pending_q = NewQuarantineItem {
                object_id: pending_purge_leader,
                original_path: "/w/dir".to_owned(),
                quarantine_path: "/q/dir".to_owned(),
                attempt_token: "tok-p".to_owned(),
                now: now.to_owned(),
            };
            svc.claim_tx(
                tx,
                &human_actor,
                &ClaimSpec {
                    leader: pending_purge_leader,
                    members: &[pending_purge_member],
                    mode: Some(DeleteMode::Hard),
                    backup_ref: None,
                    quarantine: Some(&pending_q),
                    override_detail: None,
                },
                now,
            )?;
            svc.finish_tx(
                tx,
                &human_actor,
                pending_purge_leader,
                End::Purged,
                crate::service::clean_tx::FinishCloseMode::BrotDisposed,
                &json!({"mode": "hard"}),
                &[],
                now,
            )?;
            svc.claim_tx(
                tx,
                &human_actor,
                &ClaimSpec {
                    leader: pending_forge_clean,
                    members: &[],
                    mode: None,
                    backup_ref: None,
                    quarantine: None,
                    override_detail: None,
                },
                now,
            )?;
            svc.finish_tx(
                tx,
                &human_actor,
                pending_forge_clean,
                End::Cleaned,
                crate::service::clean_tx::FinishCloseMode::BrotDisposed,
                &json!({"effect": "GhPrClose"}),
                &[],
                now,
            )?;
            Ok(())
        })
        .unwrap();
        for id in [
            pending_purge_leader,
            pending_purge_member,
            pending_forge_clean,
        ] {
            let row = store::read(&store, |r| r.object(id)).unwrap().unwrap();
            assert_eq!(row.status, Status::Cleaned, "{id}");
            assert_eq!(row.planes.ledger_state, LedgerState::Disposed, "{id}");
            assert!(
                row.close.is_empty(),
                "{id}: brot-performed clean must clear unverified close metadata"
            );
            assert!(
                !row.needs_close_verification(),
                "{id}: brot-performed clean must not require close verification"
            );
            let tri = store::read(&store, |r| {
                super::super::evaluate::object_cleaned(r, Some(&id.to_string()))
            })
            .unwrap();
            assert_eq!(tri, crate::types::Tri::True, "{id}");
        }
    }

    /// ADR-0001 §2.2 items 2 & 4 (CF-2): unverified hook closes write
    /// `Absent/Unverified/None`, preserve `intent`, `needs_validation`, and
    /// `validation_reason`, reopen previously `Satisfied` `object-cleaned`
    /// blockers via `Tri::FalseBecause`, prevent `scope::cleanup_state` from
    /// reporting `Clean`, skip objects with active claims or `Restoring`
    /// while closing unclaimed orphaned `Claiming` rows, and keep
    /// `close_verified = unverified` when `mark-cleaned` disposes an
    /// unverifiable `cloud`/`custom` pending close.
    #[test]
    fn l1b_unverified_hook_close_planes_blockers_exclusions_and_unverifiable_mark_cleaned() {
        use crate::fakes::{FakeFs, FakeGit, FixedClock};
        use crate::model::{
            BlockerKind, BlockerState, ConditionKind, Harness, NewBlocker, NewObject,
            ObjectProvenance, Source, StartSource, ValidationReason,
        };
        use crate::service::clean_tx::ClaimSpec;
        use crate::service::{Caller, HostFacts};
        use crate::store::{self, InMemoryStore};
        use crate::types::builtin_registry;

        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let now = "2026-12-20T00:00:00Z";
        let clock = FixedClock::new(now.parse().unwrap());
        let host = HostFacts {
            hostname: "host-a".to_owned(),
            os_user: "dev".to_owned(),
            brot_version: "0.12.0".to_owned(),
        };
        let types = builtin_registry();
        let ports = Ports { fs: &fs, git: &git };
        let svc = Services {
            store: &store,
            types: &types,
            ports,
            clock: &clock,
            host: &host,
        };
        let cfg = Config::default();

        let (sid, pr_pinned, dep_obj, claimed_pr, restoring_pr, orphan_pr, cloud_obj) =
            store::write(&store, |tx| {
                let sid = tx.insert_session(
                    &Harness::ClaudeCode.slug(),
                    "s-l1b-close",
                    StartSource::Startup,
                    now,
                )?;
                let actor = Actor {
                    session: Some((sid, Harness::ClaudeCode.slug())),
                    source: Source::Hook,
                };
                // 1. Pinned PR with needs_validation=true + HookCapture validation_reason.
                let pr_pinned = tx.insert_object(&NewObject {
                    type_key: "pr".to_owned(),
                    subtype: None,
                    locator_key: "pr:https://github.com/acme/app/pull/101".to_owned(),
                    locator_json: json!({"url": "https://github.com/acme/app/pull/101"})
                        .to_string(),
                    status: Status::Keep,
                    needs_validation: true,
                    status_reason: "pinned by user".to_owned(),
                    now: now.to_owned(),
                    planes: ObjectPlanes {
                        intent: Intent::Pinned,
                        ..ObjectPlanes::ephemeral_unknown()
                    },
                })?;
                tx.set_provenance(
                    pr_pinned,
                    &ObjectProvenance {
                        validation_reason: Some(ValidationReason::HookCapture),
                        ..ObjectProvenance::NONE
                    },
                )?;
                tx.insert_registration(pr_pinned, Some(sid), Source::Hook, "hook", now)?;
                svc.log(
                    tx,
                    &actor,
                    Action::Register,
                    Some(pr_pinned),
                    &json!({}),
                    now,
                )?;

                // Dependent object whose `object-cleaned` blocker starts `Satisfied`.
                let dep_obj = tx.insert_object(&NewObject {
                    type_key: "file".to_owned(),
                    subtype: None,
                    locator_key: "file:/w/dep.txt".to_owned(),
                    locator_json: json!({"path": "/w/dep.txt"}).to_string(),
                    status: Status::Active,
                    needs_validation: false,
                    status_reason: "registered".to_owned(),
                    now: now.to_owned(),
                    planes: ObjectPlanes::ephemeral_unknown(),
                })?;
                let bid = tx.insert_blocker(
                    dep_obj,
                    &NewBlocker {
                        kind: BlockerKind::Checked,
                        condition: Some(ConditionKind::ObjectCleaned),
                        reference: Some(pr_pinned.to_string()),
                        text: None,
                    },
                    None,
                    now,
                )?;
                tx.record_evaluation(bid, "true", BlockerState::Satisfied, now)?;

                // 2. PR with an active claim row -> hook close MUST skip.
                let claimed_pr = tx.insert_object(&NewObject {
                    type_key: "pr".to_owned(),
                    subtype: None,
                    locator_key: "pr:https://github.com/acme/app/pull/102".to_owned(),
                    locator_json: json!({"url": "https://github.com/acme/app/pull/102"})
                        .to_string(),
                    status: Status::Active,
                    needs_validation: false,
                    status_reason: "registered".to_owned(),
                    now: now.to_owned(),
                    planes: ObjectPlanes::ephemeral_unknown(),
                })?;
                svc.claim_tx(
                    tx,
                    &actor,
                    &ClaimSpec {
                        leader: claimed_pr,
                        members: &[],
                        mode: None,
                        backup_ref: None,
                        quarantine: None,
                        override_detail: None,
                    },
                    now,
                )?;

                // 3. PR in `LedgerState::Restoring` (no claim row) -> hook close MUST skip.
                let restoring_pr = tx.insert_object(&NewObject {
                    type_key: "pr".to_owned(),
                    subtype: None,
                    locator_key: "pr:https://github.com/acme/app/pull/103".to_owned(),
                    locator_json: json!({"url": "https://github.com/acme/app/pull/103"})
                        .to_string(),
                    status: Status::Cleaning,
                    needs_validation: false,
                    status_reason: "restoring".to_owned(),
                    now: now.to_owned(),
                    planes: ObjectPlanes {
                        ledger_state: LedgerState::Restoring,
                        ..ObjectPlanes::ephemeral_unknown()
                    },
                })?;

                // 4. Unclaimed orphaned `Claiming` PR (no claim row) -> hook close clears
                //    `ledger_state` to `None` so `is_pending_unverified_close()` holds.
                let orphan_pr = tx.insert_object(&NewObject {
                    type_key: "pr".to_owned(),
                    subtype: None,
                    locator_key: "pr:https://github.com/acme/app/pull/104".to_owned(),
                    locator_json: json!({"url": "https://github.com/acme/app/pull/104"})
                        .to_string(),
                    status: Status::Cleaning,
                    needs_validation: false,
                    status_reason: "orphan cleaning".to_owned(),
                    now: now.to_owned(),
                    planes: ObjectPlanes {
                        ledger_state: LedgerState::Claiming,
                        ..ObjectPlanes::ephemeral_unknown()
                    },
                })?;

                // 5. Unverifiable cloud object with pending unverified close.
                let cloud_obj = tx.insert_object(&NewObject {
                    type_key: "cloud".to_owned(),
                    subtype: None,
                    locator_key: "cloud:gcp/proj/us/bucket/tmp".to_owned(),
                    locator_json: json!({"resource": "gcp/proj/us/bucket/tmp"}).to_string(),
                    status: Status::Active,
                    needs_validation: false,
                    status_reason: "registered".to_owned(),
                    now: now.to_owned(),
                    planes: ObjectPlanes {
                        intent: Intent::Ephemeral,
                        observed_state: ObservedState::Absent,
                        observed_confidence: Some(ObservedConfidence::Unverified),
                        observed_fingerprint: None,
                        observed_reason: Some("custom hook close".to_owned()),
                        observed_at: Some(now.to_owned()),
                        ledger_state: LedgerState::None,
                    },
                })?;
                tx.set_close_metadata(
                    cloud_obj,
                    &CloseMetadata {
                        verified: Some(CloseVerification::Unverified),
                        rule: Some("UX101".to_owned()),
                        prior_status: Some(Status::Active),
                        bypass: false,
                    },
                )?;

                Ok((
                    sid,
                    pr_pinned,
                    dep_obj,
                    claimed_pr,
                    restoring_pr,
                    orphan_pr,
                    cloud_obj,
                ))
            })
            .unwrap();

        let targets = [101u64, 102, 103, 104]
            .into_iter()
            .map(|n| DeleteTarget::Pr {
                url: Some(format!("https://github.com/acme/app/pull/{n}")),
                number: Some(n),
                repo: None,
                cwd: None,
                rule: DeleteRule::GhPrClose,
            })
            .collect::<Vec<_>>();
        let prep = prepare(&targets, &cfg, true, false, None, &types, &ports);
        let closed = store::write(&store, |tx| {
            let actor = Actor {
                session: Some((sid, Harness::ClaudeCode.slug())),
                source: Source::Hook,
            };
            apply_closes(&svc, tx, &actor, &prep, "post-tool-use", now)
        })
        .unwrap();
        assert_eq!(closed.len(), 2, "only pr_pinned and orphan_pr should close");

        // 1. Pinned PR stays Keep (intent=Pinned), preserves needs_validation +
        //    validation_reason, sets Absent/Unverified/None, prevents Clean session,
        //    and reopens Satisfied `object-cleaned` blocker via Tri::FalseBecause!
        store::read(&store, |r| {
            let p = r.object(pr_pinned)?.unwrap();
            assert_eq!(p.status, Status::Keep);
            assert_eq!(p.planes.intent, Intent::Pinned);
            assert_eq!(p.planes.observed_state, ObservedState::Absent);
            assert_eq!(
                p.planes.observed_confidence,
                Some(ObservedConfidence::Unverified)
            );
            assert_eq!(p.planes.ledger_state, LedgerState::None);
            assert!(p.is_pending_unverified_close());
            assert!(p.needs_validation);
            assert_eq!(
                p.provenance.validation_reason,
                Some(ValidationReason::HookCapture)
            );
            assert_eq!(p.close.verified, Some(CloseVerification::Unverified));
            assert!(p.close.bypass);

            // Session cleanup_state MUST NOT report Clean.
            let cs = super::super::scope::cleanup_state(r, sid)?;
            assert_ne!(cs, crate::service::CleanupState::Clean);

            // `evaluate::object_cleaned` returns Tri::FalseBecause and reopens Satisfied!
            let tri = super::super::evaluate::object_cleaned(r, Some(&pr_pinned.to_string()))?;
            assert!(
                matches!(tri, crate::types::Tri::FalseBecause(_)),
                "expected FalseBecause, got {tri:?}"
            );
            assert_eq!(
                super::super::evaluate::next_state(&tri, BlockerState::Satisfied),
                BlockerState::Open,
                "previously Satisfied object-cleaned blocker MUST reopen to Open"
            );

            // Claimed & Restoring PRs were skipped untouched.
            let c = r.object(claimed_pr)?.unwrap();
            assert_eq!(c.status, Status::Cleaning);
            assert_eq!(c.planes.ledger_state, LedgerState::Claiming);
            assert!(c.close.is_empty());

            let rs = r.object(restoring_pr)?.unwrap();
            assert_eq!(rs.status, Status::Cleaning);
            assert_eq!(rs.planes.ledger_state, LedgerState::Restoring);
            assert!(rs.close.is_empty());

            // Unclaimed orphaned Claiming PR cleared ledger_state to None -> pending close!
            let orph = r.object(orphan_pr)?.unwrap();
            assert_eq!(orph.status, Status::Active);
            assert_eq!(orph.planes.ledger_state, LedgerState::None);
            assert!(orph.is_pending_unverified_close());
            assert!(orph.close.bypass);
            let _ = dep_obj;
            Ok(())
        })
        .unwrap();

        // 5. Unverifiable cloud pending close -> explicit mark-cleaned disposes
        //    while strictly preserving close_verified = Unverified and Unknown.
        let mc = svc
            .object_mark_cleaned(
                &Caller {
                    session: None,
                    source: Source::Human,
                },
                cloud_obj,
                None,
                crate::service::NO_CHECKS,
            )
            .unwrap();
        assert_eq!(mc.object.status, Status::Cleaned);
        let cloud_after = store::read(&store, |r| r.object(cloud_obj))
            .unwrap()
            .unwrap();
        assert_eq!(cloud_after.planes.ledger_state, LedgerState::Disposed);
        assert_eq!(cloud_after.planes.observed_state, ObservedState::Unknown);
        assert_eq!(cloud_after.planes.observed_confidence, None);
        assert_eq!(
            cloud_after.close.verified,
            Some(CloseVerification::Unverified)
        );
        assert!(cloud_after.needs_close_verification());
        let cloud_tri = store::read(&store, |r| {
            super::super::evaluate::object_cleaned(r, Some(&cloud_obj.to_string()))
        })
        .unwrap();
        assert!(matches!(cloud_tri, crate::types::Tri::FalseBecause(_)));
    }

    #[test]
    fn fallback_worktree_verification_runs_outside_write_tx_and_never_scans_all_objects() {
        use crate::fakes::{FakeFs, FakeGit, FakeRepo, FixedClock};
        use crate::model::{Harness, NewObject, Source, StartSource};
        use crate::ports::GitPort;
        use crate::service::HostFacts;
        use crate::store::{self, InMemoryStore};

        struct PanickingGit;
        impl GitPort for PanickingGit {
            fn common_dir(&self, _: &Path) -> std::io::Result<PathBuf> {
                panic!("GitPort::common_dir called inside SQLite write tx")
            }
            fn toplevel(&self, _: &Path) -> std::io::Result<PathBuf> {
                panic!("GitPort::toplevel called inside SQLite write tx")
            }
            fn remote_url(&self, _: &Path, _: &str) -> std::io::Result<String> {
                panic!("GitPort::remote_url called inside SQLite write tx")
            }
            fn ref_exists(&self, _: &Path, _: &str) -> std::io::Result<bool> {
                panic!("GitPort::ref_exists called inside SQLite write tx")
            }
            fn is_ancestor(&self, _: &Path, _: &str, _: &str) -> std::io::Result<bool> {
                panic!("GitPort::is_ancestor called inside SQLite write tx")
            }
            fn symbolic_ref(&self, _: &Path, _: &str) -> std::io::Result<Option<String>> {
                panic!("GitPort::symbolic_ref called inside SQLite write tx")
            }
            fn rev_parse(&self, _: &Path, _: &str) -> std::io::Result<Option<String>> {
                panic!("GitPort::rev_parse called inside SQLite write tx")
            }
            fn linked_worktrees(&self, _: &Path) -> std::io::Result<Vec<PathBuf>> {
                panic!("GitPort::linked_worktrees called inside SQLite write tx")
            }
            fn local_branches(&self, _: &Path) -> std::io::Result<Vec<String>> {
                panic!("GitPort::local_branches called inside SQLite write tx")
            }
            fn patches_in_base(&self, _: &Path, _: &str, _: &str) -> std::io::Result<bool> {
                panic!("GitPort::patches_in_base called inside SQLite write tx")
            }
            fn commit_exists(&self, _: &Path, _: &str) -> std::io::Result<bool> {
                panic!("GitPort::commit_exists called inside SQLite write tx")
            }
            fn first_parent_commits(
                &self,
                _: &Path,
                _: &str,
                _: &str,
            ) -> std::io::Result<Vec<String>> {
                panic!("GitPort::first_parent_commits called inside SQLite write tx")
            }
        }

        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        git.repo(FakeRepo {
            common_dir: PathBuf::from("/repo/.git"),
            worktrees: vec![PathBuf::from("/repo")],
            ..FakeRepo::default()
        });
        let types = crate::types::builtin_registry();
        let clock = FixedClock::default_start();
        let host = HostFacts {
            hostname: "h".into(),
            os_user: "u".into(),
            brot_version: "0.12.0".into(),
        };
        let now = "2026-12-20T00:00:00.000Z";
        let (missing_repo_wt_id, wt_id, sid) = store::write(&store, |tx| {
            let sid =
                tx.insert_session(&Harness::ClaudeCode.slug(), "s1", StartSource::Startup, now)?;
            // Row 1 shares the same path with an unresolvable/missing repo so
            // fallback verification MUST still check Row 2's repo AND only
            // close Row 2 (never Row 1).
            let missing_repo_wt_id = tx.insert_object(&NewObject {
                type_key: "worktree".to_owned(),
                subtype: None,
                locator_key: "worktree:/wt/removed?repo=/missing-repo/.git".to_owned(),
                locator_json: json!({ "path": "/wt/removed", "repo": "/missing-repo/.git" })
                    .to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "test".to_owned(),
                now: now.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            let wt_id = tx.insert_object(&NewObject {
                type_key: "worktree".to_owned(),
                subtype: None,
                locator_key: "worktree:/wt/removed?repo=/repo/.git".to_owned(),
                locator_json: json!({ "path": "/wt/removed", "repo": "/repo/.git" }).to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "test".to_owned(),
                now: now.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            Ok((missing_repo_wt_id, wt_id, sid))
        })
        .unwrap();

        let cfg = Config::default();
        let prep_ports = Ports { fs: &fs, git: &git };
        // `cwd: Some("/wt/removed")` mimics a hook whose cwd was the deleted worktree itself.
        let prep = prepare_with_store(
            &[DeleteTarget::Worktree {
                path: PathBuf::from("/wt/removed"),
                cwd: Some(PathBuf::from("/wt/removed")),
                rule: DeleteRule::GitWorktreeRemove,
            }],
            &cfg,
            true,
            false,
            None,
            &types,
            &prep_ports,
            Some(&store),
        )
        .unwrap();
        assert_eq!(prep.worktrees.len(), 1);
        assert!(prep.worktrees[0].verification.covers(wt_id));
        assert!(!prep.worktrees[0].verification.covers(missing_repo_wt_id));

        let actor = Actor {
            session: Some((sid, Harness::ClaudeCode.slug())),
            source: Source::Hook,
        };
        // Pass PanickingGit into `apply_closes` to prove ZERO git calls run in the write tx!
        let tx_svc = Services {
            store: &store,
            types: &types,
            ports: Ports {
                fs: &fs,
                git: &PanickingGit,
            },
            clock: &clock,
            host: &host,
        };
        let closed = store::write(&store, |tx| {
            apply_closes(&tx_svc, tx, &actor, &prep, "post-tool-use", now)
        })
        .unwrap();
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].id, wt_id);
        let row1 = store::read(&store, |r| r.object(missing_repo_wt_id))
            .unwrap()
            .unwrap();
        assert_eq!(
            row1.status,
            Status::Active,
            "row belonging to unverified repo must stay Active"
        );

        // Even if someone passes an unverified `PreparedCloseWorktree`, `apply_closes`
        // fails closed without calling git inside the write tx.
        let unverified = PreparedClose {
            worktrees: vec![PreparedCloseWorktree {
                forms: vec![PathBuf::from("/wt/removed")],
                verification: WorktreeGitVerification::Unverified,
                rule_code: "X101".to_owned(),
                rule_id: "close.git-worktree-remove".to_owned(),
            }],
            ..PreparedClose::default()
        };
        let none_closed = store::write(&store, |tx| {
            apply_closes(&tx_svc, tx, &actor, &unverified, "post-tool-use", now)
        })
        .unwrap();
        assert!(none_closed.is_empty());
        assert_eq!(store.whole_object_reads(), 0);
    }

    /// CF-4 path 1: when hook-close abandons a tampered quarantined worktree
    /// archive that still has held linked `backup_refs`, those refs are
    /// detached onto a historical `disposed` ObjectId (`quarantine_item_id =
    /// NULL`) so `db export -> db import` passes `validate_v16_semantic_integrity`.
    #[test]
    fn r1_cf4_tampered_quarantine_hook_close_detaches_backup_refs_for_db_roundtrip() {
        use crate::fakes::{FakeFs, FakeGit, FixedClock};
        use crate::model::{Harness, NewObject, NewQuarantineItem, Source, StartSource};
        use crate::service::HostFacts;
        use crate::store::{self, InMemoryStore};

        let store = InMemoryStore::new();
        let types = crate::types::builtin_registry();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let clock = FixedClock::new(
            "2026-12-20T00:00:00Z"
                .parse::<jiff::Timestamp>()
                .expect("ts"),
        );
        let host = HostFacts {
            hostname: "host".to_owned(),
            os_user: "user".to_owned(),
            brot_version: "0.12.0".to_owned(),
        };
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        let now = "2026-12-20T00:00:00Z";
        let q_path = "/q/mach/obj_1/att-1/item";

        let (sid, wt_id, qid, bid) = store::write(&store, |tx| {
            let sid = tx.insert_session(
                &Harness::ClaudeCode.slug(),
                "s-cf4-close",
                StartSource::Startup,
                now,
            )?;
            let wt_id = tx.insert_object(&NewObject {
                type_key: "worktree".to_owned(),
                subtype: None,
                locator_key: "worktree:/wt/archived?repo=/repo/.git".to_owned(),
                locator_json: r#"{"path":"/wt/archived","repo":"/repo/.git"}"#.to_owned(),
                status: Status::Quarantined,
                needs_validation: false,
                status_reason: "quarantined by brot".to_owned(),
                now: now.to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Absent,
                    observed_confidence: Some(ObservedConfidence::Verified),
                    observed_fingerprint: None,
                    observed_reason: Some("quarantined by brot".to_owned()),
                    observed_at: Some(now.to_owned()),
                    ledger_state: LedgerState::Quarantined,
                },
            })?;
            let qid = tx.insert_quarantine_item(&NewQuarantineItem {
                object_id: wt_id,
                original_path: "/wt/archived".to_owned(),
                quarantine_path: q_path.to_owned(),
                attempt_token: "att-1".to_owned(),
                now: now.to_owned(),
            })?;
            tx.set_quarantine_marker(qid, crate::model::QuarantineMarker::Verified, Some(now))?;
            tx.set_quarantine_state(qid, QuarantineState::Held, now)?;
            let bid = tx.insert_backup_ref(&crate::model::NewBackupRef {
                object_id: wt_id,
                quarantine_item_id: Some(qid),
                repo_common_dir: "/repo/.git".to_owned(),
                ref_name: "refs/brot/backup/1/1".to_owned(),
                sha: "1111111111111111111111111111111111111111".to_owned(),
                now: now.to_owned(),
            })?;
            Ok((sid, wt_id, qid, bid))
        })
        .unwrap();

        // Tampered payload: `q_path` is absent on disk; hook reports `rm -rf <q_path>`.
        let prep = PreparedClose {
            paths: vec![PreparedClosePath {
                forms: vec![PathBuf::from(q_path)],
                recursive: true,
                required_type: None,
                rule_code: "X101".to_owned(),
                rule_id: "close.rm".to_owned(),
            }],
            ..PreparedClose::default()
        };
        let actor = Actor {
            session: Some((sid, Harness::ClaudeCode.slug())),
            source: Source::Hook,
        };
        let closed = store::write(&store, |tx| {
            apply_closes(&svc, tx, &actor, &prep, "post-tool-use", now)
        })
        .unwrap();
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].id, wt_id);

        let q_after = store::read(&store, |r| r.quarantine_item(qid))
            .unwrap()
            .unwrap();
        assert_eq!(q_after.state, QuarantineState::Abandoned);
        let b_after = store::read(&store, |r| r.backup_ref(bid)).unwrap().unwrap();
        assert_ne!(b_after.object_id, wt_id, "backup_ref must detach off wt_id");
        assert_eq!(b_after.quarantine_item_id, None);
        let hist = store::read(&store, |r| r.object(b_after.object_id))
            .unwrap()
            .unwrap();
        assert_eq!(hist.planes.ledger_state, LedgerState::Disposed);

        // Export -> import into fresh store MUST pass `validate_v16_semantic_integrity`.
        let exported = svc.db_export().unwrap();
        let target_store = InMemoryStore::new();
        let target_svc = Services {
            store: &target_store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        target_svc
            .db_import(
                &crate::context::Caller {
                    session: None,
                    source: Source::Human,
                },
                &exported,
            )
            .expect("db export -> db import must pass validate_v16_semantic_integrity");
    }

    /// R1-ADVERSARIAL: `pr_hook_non_revival` inserting `req.blockers` on a live
    /// `is_pending_unverified_close()` PR must recompute `status` (`Active ->
    /// Blocked`) so `db export -> db import` passes `validate_v16_semantic_integrity`.
    #[test]
    fn r1_pr_hook_non_revival_with_blockers_recomputes_status_for_v16_integrity() {
        use crate::fakes::{FakeFs, FakeGit, FixedClock};
        use crate::model::{Harness, NewObject, Source};
        use crate::service::HostFacts;
        use crate::store::{self, InMemoryStore};

        let store = InMemoryStore::new();
        let types = crate::types::builtin_registry();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let clock = FixedClock::new(
            "2026-12-20T00:00:00Z"
                .parse::<jiff::Timestamp>()
                .expect("ts"),
        );
        let host = HostFacts {
            hostname: "host".to_owned(),
            os_user: "user".to_owned(),
            brot_version: "0.12.0".to_owned(),
        };
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        let now = "2026-12-20T00:00:00Z";
        let url = "https://github.com/o/r/pull/99";
        let pr_id = store::write(&store, |tx| {
            let id = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: format!("pr:{url}"),
                locator_json: serde_json::json!({"url": url}).to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "auto-closed by hook (X201)".to_owned(),
                now: now.to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Absent,
                    observed_confidence: Some(ObservedConfidence::Unverified),
                    observed_fingerprint: None,
                    observed_reason: Some("auto-closed by hook (X201)".to_owned()),
                    observed_at: Some(now.to_owned()),
                    ledger_state: LedgerState::None,
                },
            })?;
            tx.set_close_metadata(
                id,
                &CloseMetadata {
                    verified: Some(CloseVerification::Unverified),
                    rule: Some("X201".to_owned()),
                    prior_status: Some(Status::Active),
                    bypass: false,
                },
            )?;
            Ok(id)
        })
        .unwrap();

        let hook_caller = crate::context::Caller {
            session: Some(crate::context::SessionRef::Harness(
                Harness::ClaudeCode.slug(),
                "s-pr-blk".to_owned(),
            )),
            source: Source::Hook,
        };
        let reg = svc
            .register(
                &hook_caller,
                &crate::service::RegisterRequest {
                    type_key: "pr".to_owned(),
                    raw: crate::types::RawLocator::new(url, "/w"),
                    origin: "hook:pr-comment".to_owned(),
                    note: None,
                    blockers: vec![crate::service::BlockerSpec::Agent {
                        text: "wait for review".to_owned(),
                        reference: None,
                    }],
                },
            )
            .unwrap();
        assert_eq!(reg.object.id, pr_id);
        assert_eq!(reg.object.status, Status::Blocked);

        let exported = svc.db_export().unwrap();
        let target_store = InMemoryStore::new();
        let target_svc = Services {
            store: &target_store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        target_svc
            .db_import(
                &crate::context::Caller {
                    session: None,
                    source: Source::Human,
                },
                &exported,
            )
            .expect("db export -> db import must pass validate_v16_semantic_integrity");
    }
}
