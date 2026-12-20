//! One object through the stages of design §9.1: resolve (1), fresh status
//! (2, lane E), cleanable (3), type check (4), plan (5), sanity (6, lane
//! A's seams), override gate (7), dry run (8), confirm (9), and lock,
//! claim, verify, execute, finish (10).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::{Value, json};

use super::CleanResult;
use super::host::PipelineHost;
use crate::clean::contained::{self, Contained};
use crate::clean::deny::DenyList;
use crate::clean::eligibility::{self, AutoValidatedProof, EligibilityDecision, EligibilityInput};
use crate::clean::git::nested::RegisteredPeer;
use crate::clean::overrides::{self, Gate, OverrideFlags};
use crate::clean::plan_view::{self, NotEvaluated, PlanView, ViewInput};
use crate::clean::policy::{self, PolicyContext, PolicyDecision};
use crate::clean::quarantine::sweep::{self, SweepScope};
use crate::clean::sanity::{self, SanityContext, SanityReport};
use crate::clean::{
    ApprovedPlan, Checkpoint, Effect, End, Refusal, RefusalKey, RiskClass, TypeCheck, mode,
};
use crate::config::DeleteMode;
use crate::context::Caller;
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    BlockerId, BlockerState, NewBackupRef, NewQuarantineItem, ObjectId, ObjectRow,
    QuarantineItemId, QuarantineState, Source, Status, ValidationReason,
};
use crate::ports::{
    BranchPrInfo, BranchProtection, CleanPorts, EvalPorts, ForgeEffects, ForgeFailure, FsAtPort,
    GitCall, GitClass, GitOutput, GitRunPort, LockMode, LockName, PrInfo, PrState,
};
use crate::service::clean_tx::ClaimSpec;
use crate::service::{CleanRequest, Fresh, FreshDeps, Services, require_object};
use crate::store::{self, StoreRead};
use crate::types::{CheckPorts, ClaimedItem, ExecCx, Locator, ObjectType, ObjectView, PlanPorts};

/// The stage-7 flags of one command.
pub(super) fn flags<'a>(caller: &Caller, req: &CleanRequest<'a>) -> OverrideFlags<'a> {
    OverrideFlags {
        force: req.force,
        force_agent: req.force_agent,
        overrides: req.overrides,
        reason: req.reason,
        stdin_tty: req.stdin_tty,
        human: caller.source == Source::Human,
    }
}

fn not_cleanable(message: String) -> BrotError {
    BrotError::new(ErrorCode::NotCleanable, message)
}

/// Stage 3: one refusal naming every gate that applies, so a user does not
/// discover them one at a time. Hook-captured Git artifacts and PRs that may
/// satisfy the shared P36 Q1 auto-eligibility / auto-reconciliation rules are
/// deferred past Stage 4–6 so `eligibility::evaluate` decides on live proof.
fn gate_refusal(
    id: ObjectId,
    row: &ObjectRow,
    validation_reason: Option<ValidationReason>,
    fresh: &Fresh,
) -> Option<BrotError> {
    if fresh.status == Status::Blocked {
        // An open blocker step 2c left out (design §9.3) is named, so a
        // dry run says it was not evaluated even though no plan exists.
        let skipped: Vec<String> = fresh
            .not_evaluated
            .iter()
            .filter(|b| b.state == BlockerState::Open)
            .map(|b| format!("{} ({})", b.blocker, b.condition))
            .collect();
        let mut e = not_cleanable(format!(
            "{id} has an unresolved blocker; resolve it or wait for it"
        ));
        if !skipped.is_empty() {
            e.message.push_str(&format!(
                "; not evaluated: {}: {}",
                skipped.join(", "),
                crate::service::CLEAN_SKIPS_CHECKS
            ));
        }
        if fresh.needs_validation {
            e.message.push_str(&format!(
                "; it also needs validation: run 'brot object validate {id}'"
            ));
        }
        return Some(e);
    }
    if fresh.status == Status::Keep {
        return Some(not_cleanable(format!("{id} is pinned keep")));
    }
    if fresh.needs_validation
        && !eligibility::may_auto_qualify(row, validation_reason, fresh.status == Status::Gone)
    {
        return Some(not_cleanable(format!(
            "{id} needs validation; run 'brot object validate {id}' first"
        )));
    }
    None
}

fn claim_refused(message: String) -> BrotError {
    BrotError::new(ErrorCode::CleanClaimRefused, message)
}

pub(super) fn signal(code: ErrorCode, what: &str) -> BrotError {
    BrotError::new(code, format!("interrupted; {what}"))
}

/// Stage 1's decision (§9.4): whether the pipeline takes `row` in its
/// stored status. Stage 2 asks it of a `gone` correction too, so the two
/// can never disagree about what a second clean would do (P26 U1).
pub(in crate::service) fn stage1(
    row: &ObjectRow,
    t: &dyn ObjectType,
    stored: &Locator,
    git: &dyn GitRunPort,
    at: &dyn FsAtPort,
) -> Result<(), BrotError> {
    let id = row.id;
    match row.status {
        Status::Active | Status::Blocked | Status::Ready => Ok(()),
        Status::Cleaning => Err(claim_refused(format!(
            "{id} is being cleaned, or a clean of it stopped; run 'brot doctor --fix --object {id}'"
        ))),
        Status::Gone if t.key() == "worktree" => {
            let field = |k: &str| stored.fields.get(k).map(Path::new);
            let (Some(repo), Some(path)) = (field("repo"), field("path")) else {
                return Err(not_cleanable(format!("{id} is gone")));
            };
            // One matcher for every caller; "cannot tell" refuses with
            // its own error and is never read as "not listed".
            match crate::clean::git::worktree_listing(repo, path, git, at) {
                crate::clean::git::Listing::Listed => Ok(()),
                crate::clean::git::Listing::NotListed => Err(not_cleanable(format!(
                    "{id} is gone and git no longer lists it"
                ))),
                crate::clean::git::Listing::CannotTell(e) => Err(e),
            }
        }
        // A way out for one wrongly marked gone (P09-T10).
        Status::Gone if crate::service::cloud::has_check(row) => {
            Err(not_cleanable(format!("{id} is gone")).with_hint(format!(
                "if it still exists, run 'brot object mark-cleaned {id}': it runs the check \
                 command again, and an answer of exists makes it active again"
            )))
        }
        Status::Quarantined => Err(not_cleanable(format!(
            "{id} is quarantined; restore it ('brot object restore {id}') or purge it"
        ))),
        Status::Gone => Err(
            not_cleanable(format!("{id} is recorded as gone; nothing to clean"))
                .with_hint("if it is back on disk, register it again"),
        ),
        other => Err(not_cleanable(format!(
            "{id} is {other} and cannot be cleaned"
        ))),
    }
}

/// One object's run, with everything the stages share.
pub(super) struct Run<'r, 'a> {
    pub svc: &'r Services<'a>,
    pub caller: &'r Caller,
    pub req: &'r CleanRequest<'r>,
    pub ports: &'r CleanPorts<'r>,
    pub flags: OverrideFlags<'r>,
    /// Earlier batch roots assumed removed ONLY during `--dry-run` previews.
    /// Always empty on real runs and Step 10b revalidation.
    pub dry_run_assumed_removed: &'r [PathBuf],
    /// Optional note shown when a multi-worktree batch was reordered borrowers-first.
    pub batch_order_note: Option<&'r str>,
}

/// Failure from cleaning one object, carrying the computed risk class.
pub(super) struct CleanOneErr {
    pub risk: RiskClass,
    pub error: BrotError,
}

impl CleanOneErr {
    fn from_error(error: BrotError) -> Self {
        Self {
            risk: RiskClass::for_error(error.code),
            error,
        }
    }
}

/// What stages 1 to 7 produced for one object.
pub(super) struct Planned {
    pub row: ObjectRow,
    pub stored: Locator,
    pub approved: ApprovedPlan,
    pub sanity: SanityReport,
    pub contained: Contained,
    pub gate: Gate,
    pub view: PlanView,
    pub collected_view: Vec<crate::clean::Refusal>,
    pub orphaned: bool,
    /// Whether the worktree check took the stale-entry plan.
    pub stale_entry: bool,
    /// The plan as stage 5 returned it (before `approve`), which step 10b
    /// compares a new plan with for a plan with a git footprint.
    pub stage5: crate::clean::CleanPlan,
    /// The mode stage 5 planned with.
    pub plan_mode: DeleteMode,
    /// The registry's `machine_id`.
    pub machine_id: String,
    /// The blockers whose stale answer stage 7's override of
    /// `unevaluated-blocker` cleared, as the `override` action records
    /// them; step 10b honours the override for these only (P09 review m5).
    pub cleared_unevaluated: Vec<BlockerId>,
    /// Effective provenance reason resolved for `row` (`P36` Q1).
    pub validation_reason: Option<ValidationReason>,
    /// Exact proof recorded in `action_log` when a `needs_validation` row
    /// passed via P36 Q1 shared auto-eligibility / zero-deletion auto-reconcile
    /// (without flipping `objects.needs_validation` on the row).
    pub auto_validated_proof: Option<AutoValidatedProof>,
    /// Whether the planned clean performs zero deletion (reconcile only).
    pub is_zero_deletion: bool,
}

/// Shares one `pr_info` read between stage 2 (`check`) and stage 5
/// (`plan_clean`) within a single `Run::plan` call so cleaning a PR does not
/// run `gh pr view` twice back-to-back and stage 2 / stage 5 cannot disagree
/// on the PR's state during `--dry-run`. Never used in stage 10: step 10b
/// reads live state directly from `self.ports.forge`.
struct PlanForgeCache<'a> {
    inner: &'a dyn ForgeEffects,
    info: Mutex<BTreeMap<String, PrInfo>>,
}

impl<'a> PlanForgeCache<'a> {
    fn new(inner: &'a dyn ForgeEffects) -> Self {
        Self {
            inner,
            info: Mutex::new(BTreeMap::new()),
        }
    }
}

impl ForgeEffects for PlanForgeCache<'_> {
    fn pr_view(&self, url: &str) -> Result<PrState, ForgeFailure> {
        if let Some(cached) = self
            .info
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(url)
        {
            return Ok(cached.state);
        }
        self.inner.pr_view(url)
    }

    fn pr_info(&self, url: &str) -> Result<PrInfo, ForgeFailure> {
        if let Some(cached) = self
            .info
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(url)
            .cloned()
        {
            return Ok(cached);
        }
        let info = self.inner.pr_info(url)?;
        self.info
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(url.to_owned(), info.clone());
        Ok(info)
    }

    fn prs_for_branch(
        &self,
        repo_slug: &str,
        branch: &str,
    ) -> Result<Vec<BranchPrInfo>, ForgeFailure> {
        self.inner.prs_for_branch(repo_slug, branch)
    }

    fn open_prs_by_base(
        &self,
        repo_slug: &str,
        base_branch: &str,
    ) -> Result<Vec<BranchPrInfo>, ForgeFailure> {
        self.inner.open_prs_by_base(repo_slug, base_branch)
    }

    fn branch_protection(
        &self,
        repo_slug: &str,
        branch: &str,
    ) -> Result<BranchProtection, ForgeFailure> {
        self.inner.branch_protection(repo_slug, branch)
    }

    fn pr_close(&self, url: &str) -> Result<(), ForgeFailure> {
        self.inner.pr_close(url)
    }
}

/// Shares read-only `git ls-remote` answers between stage 2 (`check`) and
/// stage 5 (`plan_clean`) within one `Run::plan` (or one step-10b `verify_at`)
/// so the two stages see one consistent remote ref snapshot and do not double
/// remote round-trips (`P31`). Never shared across planning and stage 10.
pub(super) struct LsRemoteCache<'a> {
    inner: &'a dyn GitRunPort,
    cache: Mutex<BTreeMap<(std::path::PathBuf, Vec<String>), GitOutput>>,
}

impl<'a> LsRemoteCache<'a> {
    pub(super) fn new(inner: &'a dyn GitRunPort) -> Self {
        Self {
            inner,
            cache: Mutex::new(BTreeMap::new()),
        }
    }
}

impl GitRunPort for LsRemoteCache<'_> {
    fn run(&self, call: &GitCall<'_>) -> std::io::Result<GitOutput> {
        let cacheable = call.class == GitClass::Read
            && call.stdin.is_none()
            && call.git_dir.is_none()
            && call.config.is_empty()
            && call.args.first() == Some(&"ls-remote");
        if !cacheable {
            return self.inner.run(call);
        }
        let key = (
            call.cwd.to_path_buf(),
            call.args.iter().map(|s| (*s).to_owned()).collect(),
        );
        if let Some(hit) = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned()
        {
            return Ok(hit);
        }
        let out = self.inner.run(call)?;
        if out.success() {
            self.cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(key, out.clone());
        }
        Ok(out)
    }

    fn alternates_env_set(&self) -> bool {
        self.inner.alternates_env_set()
    }
}

impl Run<'_, '_> {
    pub(super) fn check_ports(&self) -> CheckPorts<'_> {
        self.check_ports_with(self.ports.git, self.ports.forge, None)
    }

    pub(super) fn check_ports_with<'p>(
        &'p self,
        git: &'p dyn GitRunPort,
        forge: &'p dyn ForgeEffects,
        delete_mode: Option<DeleteMode>,
    ) -> CheckPorts<'p> {
        CheckPorts {
            local: self.svc.ports,
            at: self.ports.at,
            mounts: self.ports.mounts,
            git,
            forge,
            check_pr_merge: self.req.config.clean.check_pr_merge,
            delete_mode,
            env: self.ports.env,
        }
    }

    /// Brot-registered live and held-quarantine peer `worktree` and `directory`
    /// objects for Stage 6d / Step 10b `objects/info/alternates` borrower
    /// scanning (D-H).
    ///
    /// A `Quarantined` `worktree` (archive mode) already removed its working
    /// tree and does not archive gitignored nested repositories (D-B), so it is
    /// skipped. A `Quarantined` `directory` retains its intact payload at
    /// `quarantine_items.quarantine_path` until purged, so its held payload is
    /// resolved and scanned (failing closed if missing/unreadable).
    pub(super) fn registered_peers(&self) -> Result<Vec<RegisteredPeer>, BrotError> {
        store::read(self.svc.store, |r| {
            let rows = r.objects(None)?;
            let mut peers = Vec::new();
            for row in rows {
                if matches!(row.status, Status::Cleaned | Status::Gone) {
                    continue;
                }
                if !matches!(row.type_key.as_str(), "worktree" | "directory") {
                    continue;
                }
                if row.status == Status::Quarantined && row.type_key == "worktree" {
                    continue;
                }
                let Ok(fields) = serde_json::from_str::<std::collections::BTreeMap<String, String>>(
                    &row.locator_json,
                ) else {
                    continue;
                };
                let Some(path) = fields.get("path").map(PathBuf::from) else {
                    continue;
                };
                if !path.is_absolute() {
                    continue;
                }
                let repo = fields.get("repo").map(PathBuf::from);
                if row.status == Status::Quarantined {
                    let quarantine_path = r
                        .live_quarantine_item(row.id)?
                        .filter(|q| q.state == QuarantineState::Held)
                        .map(|q| PathBuf::from(q.quarantine_path))
                        .filter(|p| p.is_absolute());
                    peers.push(RegisteredPeer {
                        path,
                        repo,
                        quarantine_path,
                        quarantined: true,
                    });
                } else {
                    peers.push(RegisteredPeer {
                        path,
                        repo,
                        quarantine_path: None,
                        quarantined: false,
                    });
                }
            }
            Ok(peers)
        })
    }

    /// Every stage for object `id`. `Ok` carries a result that may still
    /// hold a failure: a dry run's uncleared refusal, or an error the clean
    /// exits with after step 10d.
    pub(super) fn clean_one(&self, id: ObjectId, batch: bool) -> Result<CleanResult, CleanOneErr> {
        let p = self.plan(id).map_err(CleanOneErr::from_error)?;
        let policy = self.req.config.clean.policy;
        let risk = p.view.risk_class;
        let dry = self.req.dry_run;
        // Stage 8.
        if dry {
            return Ok(CleanResult::new(
                id,
                "planned",
                policy,
                risk,
                Some(p.view),
                p.gate.error(),
            ));
        }
        if let Some(error) = p.gate.error() {
            return Err(CleanOneErr { risk, error });
        }
        let t = self
            .svc
            .types
            .get(&p.row.type_key)
            .map_err(|error| CleanOneErr { risk, error })?;
        if !p.approved.plan.claims() {
            return self
                .print_only(id, t, &p)
                .map_err(|error| CleanOneErr { risk, error });
        }
        // Stage 9.
        self.confirm(id, &p.view, batch)
            .map_err(|error| CleanOneErr { risk, error })?;
        self.stage10(id, t, p)
            .map_err(|error| CleanOneErr { risk, error })
    }

    /// Execute a staged print-only plan (used by `confirm-batch`).
    pub(super) fn execute_print_only(
        &self,
        id: ObjectId,
        p: &Planned,
    ) -> Result<CleanResult, BrotError> {
        let t = self.svc.types.get(&p.row.type_key)?;
        self.print_only(id, t, p)
    }

    /// Execute a staged claiming plan after batch confirmation succeeded.
    pub(super) fn execute_claimed(
        &self,
        id: ObjectId,
        p: Planned,
    ) -> Result<CleanResult, BrotError> {
        let t = self.svc.types.get(&p.row.type_key)?;
        self.stage10(id, t, p)
    }

    /// Stages 1 to 7.
    pub(super) fn plan(&self, id: ObjectId) -> Result<Planned, BrotError> {
        let svc = self.svc;
        // Stage 1.
        let (row, colliding_pr_siblings) = store::read(svc.store, |r| {
            let row = r.object(id)?;
            let siblings = match &row {
                Some(o)
                    if o.type_key == "pr"
                        && o.is_live_locator()
                        && super::super::pr_alias::has_skipped_v14_pr_collisions(r)? =>
                {
                    let canon_key =
                        crate::dbio::pr_url_from_row_v14(&o.locator_key, &o.locator_json)
                            .map_or_else(
                                || o.locator_key.clone(),
                                |u| crate::types::pr_locator_key(&u),
                            );
                    super::super::pr_alias::live_pr_aliases(r, &canon_key)?
                        .into_iter()
                        .filter(|other| other.id != o.id)
                        .map(|other| other.id)
                        .collect()
                }
                _ => Vec::new(),
            };
            Ok((row, siblings))
        })?;
        let row = row.ok_or_else(|| {
            BrotError::new(
                ErrorCode::NotFound,
                format!("object {id} is not registered"),
            )
        })?;
        if !colliding_pr_siblings.is_empty() {
            let ids = colliding_pr_siblings
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(BrotError::new(
                ErrorCode::CleanClaimRefused,
                format!(
                    "{id} shares a canonical PR identity with another live legacy entry ({ids}) \
                     from a skipped migration v14 merge; nothing was cleaned"
                ),
            )
            .with_hint(
                "finish or recover cleaning/quarantine with 'brot doctor --fix', then mark the \
                 duplicate alias cleaned with 'brot object mark-cleaned <id>'",
            ));
        }
        let t = svc.types.get(&row.type_key)?;
        let stored = Locator::from_stored(
            t.key(),
            row.subtype.clone(),
            &row.locator_key,
            &row.locator_json,
        )?;
        self.resolve(&row, t, &stored)?;

        // Validate the delete mode for this object type before stage 2 so an
        // invalid `--mode` (`BROT201`) or unsupported mode (`BROT203`) fails
        // before any network call or stage-2 status check.
        let remote_branch = t.key() == "branch" && stored.fields.contains_key("remote");
        let github_remote = remote_branch && crate::clean::git::remote::is_github_remote(&stored);
        let mode = mode::resolve(
            self.req.mode,
            t.key(),
            remote_branch,
            github_remote,
            self.req.config,
            self.ports.trash.supported(),
        )?;

        // Stage 2.
        // Share one `pr_info` read (for `pr`) and one `ls-remote` read (for
        // remote `branch`) between stage 2 (`check`) and stage 5 (`plan_clean`)
        // so `--dry-run` stays consistent and avoids duplicate round trips;
        // step 10b always reads live state without this cache.
        let forge_cache = PlanForgeCache::new(self.ports.forge);
        let plan_forge: &dyn ForgeEffects = if row.type_key == "pr" {
            &forge_cache
        } else {
            self.ports.forge
        };
        let git_cache = LsRemoteCache::new(self.ports.git);
        let plan_git: &dyn GitRunPort = if remote_branch {
            &git_cache
        } else {
            self.ports.git
        };
        let deps = FreshDeps {
            caller: self.caller,
            eval: EvalPorts {
                local: svc.ports,
                forge: self.req.forge,
            },
            check: self.check_ports_with(plan_git, plan_forge, mode),
            liveness: self.req.liveness,
            config: self.req.config,
            locks: self.ports.locks,
        };
        let fresh = svc.fresh_status(&row, &deps, self.req.dry_run)?;
        let validation_reason = store::read(svc.store, |r| {
            let import = r.newest_action(crate::model::Action::Import)?;
            crate::service::scope::effective_validation_reason(r, &row, import.as_ref())
        })?;

        // Stage 3.
        if let Some(e) = gate_refusal(id, &row, validation_reason, &fresh) {
            return Err(e);
        }

        // Stage 4.
        stage4(&fresh.check)?;

        // Stage 5.
        let view = ObjectView {
            id,
            locator: &stored,
            stored: row.status,
            commands: &row.commands,
        };
        let machine_id = store::read(svc.store, |r| r.machine_id())?;
        // Explicit `--mode archive` on a stale worktree entry refuses `BROT503`:
        // there is no directory on disk to archive. Default or configured
        // `archive` falls back cleanly to `backup-ref` in `removal`.
        if self.req.mode == Some(DeleteMode::Archive)
            && t.key() == "worktree"
            && fresh.check.stale_entry
        {
            let path = stored
                .fields
                .get("path")
                .map_or(stored.key.as_str(), String::as_str);
            return Err(not_cleanable(format!(
                "cannot archive {path}: the worktree directory is missing"
            ))
            .with_hint(format!(
                "clean without --mode archive (or with --mode backup-ref) to remove the stale entry: brot object clean {id}"
            )));
        }
        let plan = t.plan_clean(
            &view,
            mode.unwrap_or(DeleteMode::Quarantine),
            &PlanPorts {
                check: self.check_ports_with(plan_git, plan_forge, mode),
                forge: plan_forge,
                machine_id: &machine_id,
            },
        )?;

        // Stage 6, over the plan's roots; a plan without roots (`MarkOnly`,
        // a print, a PR close, a branch delete) has nothing to walk.
        let (sanity, contained) = if plan.roots.is_empty() && plan.captures.is_empty() {
            (SanityReport::default(), Contained::default())
        } else {
            let deny = DenyList::build(self.ports.env, self.req.config)?;
            let ctx = SanityContext {
                registered_peers: self.registered_peers()?,
                // Non-empty only during `--dry-run` or `confirm-batch` pre-execution
                // staging; Step 10b (`PipelineHost::verify_at`) ALWAYS uses `Vec::new()`.
                dry_run_assumed_removed: self.dry_run_assumed_removed.to_vec(),
                caller_cwd: self.req.caller_cwd.map(Path::to_path_buf),
            };
            let sanity = sanity::run_with_context(&plan, &self.check_ports(), &deny, &ctx)?;
            let contained = store::read(svc.store, |r| {
                contained::find(r, id, &plan, &sanity, svc.types, &svc.ports)
            })?;
            (sanity, contained)
        };

        // Stage 7.
        let mut collected = fresh.check.refusals.clone();
        collected.extend(sanity.refusals.iter().cloned());
        // Stage 3's rule for what step 2c left out (P06 review M1), raised
        // here because only stage 5 says whether the plan claims: a print
        // changes nothing, so it trusts a stored answer of any age.
        let stale = if plan.claims() {
            stale_unevaluated(&fresh.not_evaluated, svc.clock.now())
        } else {
            Vec::new()
        };
        collected.extend(unevaluated_refusal(&stale));
        let gate = overrides::gate(&collected, self.req.overrides);
        let stage5 = plan.clone();
        let approved = plan.approve(&gate.cleared);
        let cleared_unevaluated = if approved.cleared.contains(&RefusalKey::UnevaluatedBlocker) {
            stale.iter().map(|(b, _)| *b).collect()
        } else {
            Vec::new()
        };
        let stale_entry = fresh.check.stale_entry;
        // P36 B1: enforce fail-closed recursive gitignored worktree verification
        // whenever invoked from `brot sweep` OR when auto-qualifying a
        // `needs_validation` worktree (closing TOCTOU windows and matching
        // `status`/`sweep` identically).
        if t.key() == "worktree"
            && !stale_entry
            && (self.req.from_sweep || fresh.needs_validation)
            && let Err(reason) =
                verify_worktree_b1_ignored(&stored, self.req.config, self.ports.git, self.ports.at)
        {
            return Err(BrotError::new(ErrorCode::SanityRefused, reason));
        }

        // P36 Q2: when invoked from `brot sweep` OR auto-qualifying a
        // `needs_validation` branch/worktree, verify local-only merges against
        // GitHub open-PR / offline rules and `tip != creation_sha`.
        let effective_proof = if (self.req.from_sweep || fresh.needs_validation)
            && matches!(
                fresh.check.proof,
                Some(crate::clean::EndOfLifeProof::LocalAncestor { .. })
            ) {
            verify_local_merge_q2(
                &row,
                &stored,
                fresh.check.proof.as_ref(),
                &self.check_ports_with(plan_git, plan_forge, mode),
                svc.ports.fs,
            )?
        } else {
            fresh.check.proof.clone()
        };

        // P36 Q3: when invoked from `brot sweep`, verify caller disposal
        // authority over the leader AND every same-path claim-group member
        // (even for validated objects) so sweep never sweeps a co-owned or
        // same-path object outside the caller's authority.
        if self.req.from_sweep {
            for member_id in std::iter::once(id).chain(contained.joining.iter().copied()) {
                if !crate::service::scope::caller_has_disposal_authority(
                    svc,
                    self.caller,
                    self.req.human_tty_session_target,
                    member_id,
                    self.req.liveness,
                    self.req.config,
                )? {
                    return Err(BrotError::new(
                        ErrorCode::TargetChanged,
                        format!("{member_id} is outside caller disposal authority during sweep"),
                    ));
                }
            }
        }

        let is_zero_deletion = approved
            .plan
            .effects
            .iter()
            .all(|e| matches!(e, Effect::MarkOnly | Effect::GitTrackingRefPrune { .. }));
        let reversible_effect =
            is_zero_deletion || !matches!(approved.plan.mode, Some(DeleteMode::Hard));
        // Shared P36 Q1 auto-eligibility gate for rows that still carry `needs_validation`:
        // enforces all 5 gates (creation-proving hook Git artifact, positive end-of-life proof,
        // disposal authority, low-risk checks with no unknown/overrides, reversible mode) or
        // zero-deletion auto-reconcile.
        let auto_validated_proof = if fresh.needs_validation {
            let has_disposal_authority = crate::service::scope::caller_has_disposal_authority(
                svc,
                self.caller,
                self.req.human_tty_session_target,
                id,
                self.req.liveness,
                self.req.config,
            )?;
            let all_checks_low_risk = collected.is_empty()
                && fresh.check.forge_unknown.is_none()
                && !fresh.check.rate_limited;
            match eligibility::evaluate(&EligibilityInput {
                row: &row,
                validation_reason,
                is_zero_deletion_reconcile: is_zero_deletion,
                has_disposal_authority,
                proof: effective_proof.as_ref(),
                all_checks_low_risk,
                reversible_effect,
            }) {
                EligibilityDecision::Validated => None,
                EligibilityDecision::AutoReconcile { proof }
                | EligibilityDecision::HookGitAutoEligible { proof } => Some(proof),
                EligibilityDecision::Gated { reason } => {
                    return Err(not_cleanable(format!(
                        "{id} needs validation ({reason}); run 'brot object validate {id}' first"
                    )));
                }
            }
        } else {
            None
        };
        let mut view = plan_view::build(&ViewInput {
            object: id,
            plan: &approved.plan,
            manifests: &sanity.manifests,
            collected: &collected,
            gate: &gate,
            orphaned: fresh.orphaned,
            item: None,
            effective_policy: self.req.config.clean.policy,
            stale_entry,
        });
        view.nested_repositories = sanity.nested_repos.clone();
        view.not_evaluated = fresh.not_evaluated;
        view.notes = fresh.check.notes;
        view.notes.extend(sanity.notes.iter().cloned());
        view.notes.extend(plan_view::unloaded_project_configs(
            &sanity.manifests,
            self.req.config.sources.project.as_deref(),
        ));
        if let Some(note) = self.batch_order_note {
            view.notes.push(note.to_owned());
        }
        if !sanity.assumed_batch_borrowers.is_empty() {
            let borrowers: Vec<String> = sanity
                .assumed_batch_borrowers
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            view.notes.push(format!(
                "object store is borrowed by earlier batch worktree(s): {}; in a real run this \
                 object cleans only after those borrowers are removed",
                borrowers.join(", ")
            ));
        }
        // A cloud object's printed delete command says who set it (design
        // §11), in a dry run too.
        if row.type_key == "cloud" && !approved.plan.claims() {
            view.command_source = Some(store::read(svc.store, |r| {
                crate::service::cloud::delete_command_source(r, &row)
            })?);
        }
        Ok(Planned {
            row,
            stored,
            approved,
            sanity,
            contained,
            gate,
            view,
            collected_view: collected,
            orphaned: fresh.orphaned,
            stale_entry,
            stage5,
            plan_mode: mode.unwrap_or(DeleteMode::Quarantine),
            machine_id,
            cleared_unevaluated,
            validation_reason,
            auto_validated_proof,
            is_zero_deletion,
        })
    }

    /// Stage 1: a registered object in a status the pipeline takes (§9.4).
    fn resolve(
        &self,
        row: &ObjectRow,
        t: &dyn ObjectType,
        stored: &Locator,
    ) -> Result<(), BrotError> {
        stage1(row, t, stored, self.ports.git, self.ports.at)
    }

    /// Stage 9 (R8.1, P22): enforce the effective `[clean] policy` for the
    /// calling trust level and plan risk class; prompt interactively when the
    /// policy requires it.
    fn confirm(&self, id: ObjectId, view: &PlanView, batch: bool) -> Result<(), BrotError> {
        let decision = policy::evaluate(
            id,
            PolicyContext {
                policy: self.req.config.clean.policy,
                source: self.caller.source,
                risk: view.risk_class,
                batch,
                yes: self.req.yes,
                no_input: self.req.no_input,
                stdin_tty: self.req.stdin_tty,
            },
        );
        match decision {
            PolicyDecision::Proceed => Ok(()),
            PolicyDecision::Refuse(e) => Err(e),
            PolicyDecision::PromptObject | PolicyDecision::PromptBatch => {
                let mut text = format!("clean {id}:\n");
                for l in plan_view::lines(view) {
                    text.push_str(&l);
                    text.push('\n');
                }
                text.push_str("proceed?");
                if (self.req.confirm)(&text)? {
                    Ok(())
                } else {
                    Err(BrotError::new(
                        ErrorCode::ConsentUnavailable,
                        format!("{id} was not cleaned: the prompt was declined"),
                    )
                    .with_hint("pass --yes to consent without a prompt"))
                }
            }
        }
    }

    /// A plan that takes no claim (`PrintCommand`, design §6.2): no lock,
    /// no claim row, no status change; the effect returns what to print.
    fn print_only(
        &self,
        id: ObjectId,
        t: &dyn ObjectType,
        p: &Planned,
    ) -> Result<CleanResult, BrotError> {
        let host = PipelineHost::print_only(self);
        let cx = ExecCx {
            ports: self.ports,
            host: &host,
            object: id,
            type_key: t.key(),
            item: None,
            clock: self.svc.clock,
            brot_version: &self.svc.host.brot_version,
            manifests: &p.sanity.manifests,
        };
        t.execute(&p.approved, &cx).map_err(|f| f.error)?;
        Ok(CleanResult::new(
            id,
            "printed",
            self.req.config.clean.policy,
            p.view.risk_class,
            Some(p.view.clone()),
            None,
        ))
    }

    /// Stage 10: lock, claim, verify, execute, finish or release, unlock.
    fn stage10(
        &self,
        id: ObjectId,
        t: &dyn ObjectType,
        p: Planned,
    ) -> Result<CleanResult, BrotError> {
        let ports = self.ports;
        // Plan risk 1: from step 10a to step 10e, a signal neither fails a
        // commit nor ends a busy wait; this run checks it at its own points.
        let _deferral = ports.signals.defer();
        self.lock_dir_is_resolved(id)?;
        let lock = match ports
            .locks
            .try_lock(LockName::Object(id), LockMode::Exclusive)
        {
            Ok(Some(g)) => g,
            Ok(None) => {
                return Err(claim_refused(format!(
                    "{id} is locked by another brot process"
                )));
            }
            Err(e) => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!("taking the lock of {id}: {e}"),
                ));
            }
        };
        ports.checkpoints.reach(Checkpoint::AfterLock);
        if let Some(code) = ports.signals.pending() {
            return Err(signal(code, "nothing was claimed"));
        }
        let item = self.claim(id, &p)?;
        ports.checkpoints.reach(Checkpoint::AfterClaim);
        let result = self.after_claim(id, t, &p, item.as_ref());
        // Step 10e.
        if !p.approved.plan.captures.is_empty() {
            // Both areas a capture of this plan may have touched: the
            // central one and the one beside each root (lane B's sweep).
            let mut areas = vec![ports.env.central_area()];
            for c in &p.approved.plan.captures {
                for a in [
                    c.area_dir.clone(),
                    c.root
                        .parent()
                        .map(|d| d.join(ports.env.beside_area_name()))
                        .unwrap_or_default(),
                ] {
                    if !a.as_os_str().is_empty() && !areas.contains(&a) {
                        areas.push(a);
                    }
                }
            }
            let scope = SweepScope {
                object: Some(id),
                areas,
            };
            // Best effort: what is left is swept again by `doctor --fix`,
            // and the clean's own outcome is already decided.
            let _ = store::read(self.svc.store, |r| sweep::run(&scope, ports, r));
        }
        drop(lock);
        result
    }

    /// `<db-dir>` was resolved when the process started, possibly before
    /// the database existed. The store is open now, so the database file
    /// exists: prove that `<db-dir>` is still the directory of its
    /// `realpath`, so two processes never take one object's lock in two
    /// directories (design §9 "Identifiers"). Fail closed otherwise.
    fn lock_dir_is_resolved(&self, id: ObjectId) -> Result<(), BrotError> {
        let env = self.ports.env;
        let fs = self.svc.ports.fs;
        let dir = fs.realpath(&env.db_dir);
        let file = fs.realpath(&env.db_file);
        match (&dir, &file) {
            (Ok(d), Ok(f)) if *d == env.db_dir && f.parent() == Some(env.db_dir.as_path()) => {
                Ok(())
            }
            _ => Err(claim_refused(format!(
                "{id} was not locked: the database directory {} is not the directory of \
                 the resolved database {}; nothing was claimed",
                env.db_dir.display(),
                env.db_file.display()
            ))
            .with_hint("run the command again")),
        }
    }

    /// Step 10a: the re-reads (items 1 and 2) and the claim (item 3), in
    /// one transaction.
    fn claim(
        &self,
        id: ObjectId,
        p: &Planned,
    ) -> Result<Option<(QuarantineItemId, String)>, BrotError> {
        let svc = self.svc;
        let plan = &p.approved.plan;
        let now = svc.now();
        let token = (!plan.captures.is_empty()).then(|| self.ports.tokens.token());
        let new_item =
            plan.captures
                .first()
                .zip(token.as_ref())
                .map(|(c, token)| NewQuarantineItem {
                    object_id: id,
                    original_path: c.root.display().to_string(),
                    quarantine_path: c.item_path_placeholder(id).display().to_string(),
                    attempt_token: token.clone(),
                    now: now.clone(),
                });
        let has_roots = !(plan.roots.is_empty() && plan.captures.is_empty());
        let item = store::write(svc.store, |tx| {
            // Item 1: what stages 3 and 6e approved.
            let cur = require_object(tx, id)?;
            let open = tx
                .blockers(Some(id))?
                .iter()
                .filter(|b| b.state == BlockerState::Open)
                .count();
            let validation_disallowed = if cur.needs_validation {
                match &p.auto_validated_proof {
                    None => true,
                    Some(_) => {
                        let import = tx.newest_action(crate::model::Action::Import)?;
                        let cur_reason = crate::service::scope::effective_validation_reason(
                            tx,
                            &cur,
                            import.as_ref(),
                        )?;
                        cur_reason != Some(ValidationReason::HookCapture)
                            || cur.provenance.creation_proving != p.row.provenance.creation_proving
                            || cur.provenance.creation_sha != p.row.provenance.creation_sha
                    }
                }
            } else {
                false
            };
            if cur.status != p.row.status
                || validation_disallowed
                || cur.status == Status::Keep
                || open > 0
            {
                return Err(claim_refused(format!(
                    "{id} changed since it was checked (now {}, {open} open blockers); \
                     nothing was claimed",
                    cur.status
                )));
            }
            if cur.type_key == "pr" && super::super::pr_alias::has_skipped_v14_pr_collisions(tx)? {
                let canon_key =
                    crate::dbio::pr_url_from_row_v14(&cur.locator_key, &cur.locator_json)
                        .map_or_else(
                            || cur.locator_key.clone(),
                            |u| crate::types::pr_locator_key(&u),
                        );
                let live_siblings: Vec<ObjectId> =
                    super::super::pr_alias::live_pr_aliases(tx, &canon_key)?
                        .into_iter()
                        .filter(|other| other.id != id)
                        .map(|other| other.id)
                        .collect();
                if !live_siblings.is_empty() {
                    let ids = live_siblings
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(claim_refused(format!(
                        "{id} shares a canonical PR identity with live legacy entry ({ids}); \
                         nothing was claimed"
                    )));
                }
            }
            if has_roots {
                contained::recheck(tx, id, plan, &p.contained)?;
                self.reserved(tx, id, p)?;
            }
            let actor = svc.actor(tx, self.caller, &now)?;
            let detail: Option<Value> = (!p.gate.cleared.is_empty()).then(|| {
                let mut d = overrides::detail(
                    &p.approved,
                    &self.flags,
                    actor.session_id().map(|s| s.to_string()),
                    self.caller.source.as_str(),
                );
                // Which blockers `unevaluated-blocker` cleared (P09 review m5).
                if let (false, Some(m)) = (p.cleared_unevaluated.is_empty(), d.as_object_mut()) {
                    let ids: Vec<String> = p
                        .cleared_unevaluated
                        .iter()
                        .map(ToString::to_string)
                        .collect();
                    m.insert("unevaluated_blockers".to_owned(), json!(ids));
                }
                // Which nested repositories `ignored-repository` / `nested-repository`
                // cleared (P25, owner decision D-G).
                let cleared_nested = p.approved.cleared.contains(&RefusalKey::IgnoredRepository)
                    || p.approved.cleared.contains(&RefusalKey::NestedRepository);
                if cleared_nested
                    && !p.sanity.nested_repos.is_empty()
                    && let Some(m) = d.as_object_mut()
                {
                    m.insert(
                        "nested_repositories".to_owned(),
                        json!(&p.sanity.nested_repos),
                    );
                }
                d
            });
            let backup_ref = plan.backup_refs.first().map(|r| r.name.as_str());
            svc.claim_tx(
                tx,
                &actor,
                &ClaimSpec {
                    leader: id,
                    members: &p.contained.joining,
                    mode: plan.mode,
                    backup_ref,
                    quarantine: new_item.as_ref(),
                    override_detail: detail.as_ref(),
                },
                &now,
            )
        })?;
        Ok(item.zip(token))
    }

    /// Step 10a item 2: no other `cleaning` object overlaps a root, and no
    /// restore in progress puts its item back under one.
    fn reserved(&self, r: &dyn StoreRead, id: ObjectId, p: &Planned) -> Result<(), BrotError> {
        let roots: Vec<&Path> = p
            .approved
            .plan
            .roots
            .iter()
            .map(|r| r.path.as_path())
            .collect();
        let group: Vec<ObjectId> = std::iter::once(id)
            .chain(p.contained.joining.iter().copied())
            .collect();
        for (other, path) in contained::cleaning_roots(r)? {
            let one = [(other, path.clone())];
            let overlap = roots.iter().any(|root| {
                contained::lies_under(root, &one).is_some()
                    || contained::lies_under(&path, &[(other, root.to_path_buf())]).is_some()
            });
            if !group.contains(&other) && overlap {
                return Err(claim_refused(format!(
                    "{other} is being cleaned and overlaps {}; nothing was claimed",
                    path.display()
                )));
            }
        }
        for row in r.quarantine_items(&[QuarantineState::Held])? {
            let original = Path::new(&row.original_path);
            if row.restore_started_at.is_some()
                && roots.iter().any(|root| original.starts_with(root))
            {
                return Err(claim_refused(format!(
                    "a restore of {} into {} is in progress; nothing was claimed",
                    row.object_id, row.original_path
                )));
            }
        }
        Ok(())
    }

    /// Step 10b's stale unevaluated blockers: each blocker step 2c left out,
    /// with its state and last evaluation read from the store now, not from
    /// the stage-2 snapshot, less those stage 7's override cleared (P09
    /// review m5).
    fn unevaluated_now(
        &self,
        id: ObjectId,
        p: &Planned,
    ) -> Result<Vec<(BlockerId, String)>, BrotError> {
        let rows = store::read(self.svc.store, |r| r.blockers(Some(id)))?;
        let now: Vec<NotEvaluated> = p
            .view
            .not_evaluated
            .iter()
            .filter_map(|b| {
                let row = rows.iter().find(|r| r.id == b.blocker)?;
                Some(NotEvaluated {
                    state: row.state,
                    last_evaluated_at: row.last_evaluated_at.clone(),
                    last_result: row.last_result.clone(),
                    ..b.clone()
                })
            })
            .collect();
        let mut stale = stale_unevaluated(&now, self.svc.clock.now());
        stale.retain(|(b, _)| !p.cleared_unevaluated.contains(b));
        Ok(stale)
    }

    /// Steps 10b to 10d, with the release path on every failure before a
    /// point of no return.
    fn after_claim(
        &self,
        id: ObjectId,
        t: &dyn ObjectType,
        p: &Planned,
        item: Option<&(QuarantineItemId, String)>,
    ) -> Result<CleanResult, BrotError> {
        let ports = self.ports;
        let view = ObjectView {
            id,
            locator: &p.stored,
            stored: p.row.status,
            commands: &p.row.commands,
        };
        let host = PipelineHost::claimed(self, t, view, p, item.map(|i| i.0));
        if let Some(code) = ports.signals.pending() {
            return Err(self.release(id, signal(code, "the claim was released")));
        }
        // Step 10b.
        if let Err(e) = host.verify() {
            return Err(self.release(id, e));
        }
        // Stage 7's freshness rule for what step 2c left out, judged again
        // now, on each blocker's state and evaluation as stored now: a
        // prompt left open can make a fresh answer stale (P09-T13). Stage
        // 7's override clears only the blockers it recorded; a rerun raises
        // the key at stage 7 for any other (P09 review m5).
        let stale = match self.unevaluated_now(id, p) {
            Ok(stale) => stale,
            Err(e) => return Err(self.release(id, e)),
        };
        if let Some(r) = unevaluated_refusal(&stale) {
            let mut e = BrotError::new(
                ErrorCode::TargetChanged,
                format!(
                    "{id} changed since it was checked: {}: {}; the claim was released",
                    r.key, r.message
                ),
            );
            // The override was given but stage 7 did not need it, so it was
            // not recorded; the rerun raises the key there (P09 review m6).
            if self.req.overrides.contains(&RefusalKey::UnevaluatedBlocker) {
                e = e.with_hint(
                    "run the same command again: the override is recorded when it is needed",
                );
            }
            return Err(self.release(id, e));
        }
        ports.checkpoints.reach(Checkpoint::AfterReverify);
        // Step 10c.
        let cx = ExecCx {
            ports,
            host: &host,
            object: id,
            type_key: t.key(),
            item: item.map(|(n, token)| ClaimedItem {
                id: *n,
                attempt_token: token,
            }),
            clock: self.svc.clock,
            brot_version: &self.svc.host.brot_version,
            manifests: &p.sanity.manifests,
        };
        let outcome = match t.execute(&p.approved, &cx) {
            Ok(o) => o,
            Err(f) if f.keep_claim => return Err(f.error),
            Err(f) => return Err(self.release(id, f.error)),
        };
        // Step 10d.
        let end = outcome.end.unwrap_or(End::Cleaned);
        // The effects' own record at the top level (the shared interpreter
        // gives `{"effects": [...]}`; an effect that ends the clean gives
        // its own keys). The pipeline's `mode` and `cleared` win; an
        // effect's own `backup_refs` (with the SHAs it wrote) is kept.
        let mut detail = match outcome.detail {
            Value::Object(d) => d,
            other => {
                let mut d = serde_json::Map::new();
                d.insert("effects".to_owned(), other);
                d
            }
        };
        detail.insert(
            "mode".to_owned(),
            json!(p.approved.plan.mode.map(DeleteMode::as_str)),
        );
        detail.insert("policy".to_owned(), json!(self.req.config.clean.policy));
        detail.insert("risk_class".to_owned(), json!(p.view.risk_class));
        detail.insert("cleared".to_owned(), json!(p.approved.cleared));
        if let Some(branch) = &p.approved.plan.lists.preserved_branch {
            detail.insert("preserved_branch".to_owned(), json!(branch));
        }
        if let Some(proof) = &p.auto_validated_proof {
            detail.insert("auto_validated_proof".to_owned(), json!(proof));
        }
        detail.entry("backup_refs").or_insert_with(|| {
            json!(
                p.approved
                    .plan
                    .backup_refs
                    .iter()
                    .map(|r| json!({ "name": r.name, "sha": r.target }))
                    .collect::<Vec<_>>()
            )
        });
        let detail = Value::Object(detail);
        ports.checkpoints.reach(Checkpoint::BeforeFinish);
        let now = self.svc.now();
        let new_backup_refs: Vec<NewBackupRef> = p
            .approved
            .plan
            .git
            .as_ref()
            .map(|g| {
                let common = g.common_dir.display().to_string();
                p.approved
                    .plan
                    .backup_refs
                    .iter()
                    .map(|r| NewBackupRef {
                        object_id: id,
                        quarantine_item_id: None,
                        repo_common_dir: common.clone(),
                        ref_name: r.name.clone(),
                        sha: r.target.clone(),
                        now: now.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let preserve_unverified_close = end == End::Cleaned
            && p.approved
                .plan
                .effects
                .iter()
                .all(|e| matches!(e, Effect::MarkOnly))
            && (t.key() == "custom" || !p.approved.cleared.is_empty());
        store::write(self.svc.store, |tx| {
            let actor = self.svc.actor(tx, self.caller, &now)?;
            self.svc.finish_tx(
                tx,
                &actor,
                id,
                end,
                preserve_unverified_close,
                &detail,
                &new_backup_refs,
                &now,
            )
        })?;
        ports.checkpoints.reach(Checkpoint::AfterFinish);
        let exit = outcome.exit.or_else(|| {
            ports
                .signals
                .pending()
                .map(|code| signal(code, "the clean had finished"))
        });
        let mut view = plan_view::build(&ViewInput {
            object: id,
            plan: &p.approved.plan,
            manifests: &p.sanity.manifests,
            collected: &p.collected_view,
            gate: &p.gate,
            orphaned: p.orphaned,
            item: item.map(|i| i.0),
            effective_policy: self.req.config.clean.policy,
            stale_entry: p.stale_entry,
        });
        view.nested_repositories
            .clone_from(&p.view.nested_repositories);
        view.unused_overrides.clone_from(&p.view.unused_overrides);
        view.not_evaluated.clone_from(&p.view.not_evaluated);
        view.notes.clone_from(&p.view.notes);
        let outcome = match end {
            End::Quarantined => "quarantined",
            End::Cleaned | End::Purged => "cleaned",
        };
        let risk = view.risk_class;
        Ok(CleanResult::new(
            id,
            outcome,
            self.req.config.clean.policy,
            risk,
            Some(view),
            exit,
        ))
    }

    /// The one release path (design §9.1 "Release"); returns the error the
    /// clean stops with: `why`, or the release's own failure when it could
    /// not commit (the state a kill leaves, for `doctor --fix`).
    pub(super) fn release(&self, id: ObjectId, why: BrotError) -> BrotError {
        self.ports.checkpoints.reach(Checkpoint::BeforeRelease);
        let now = self.svc.now();
        let released = store::write(self.svc.store, |tx| {
            let actor = self.svc.actor(tx, self.caller, &now)?;
            self.svc.release_tx(tx, &actor, id, why.code, &now)
        });
        match released {
            Ok(()) => {
                self.ports.checkpoints.reach(Checkpoint::AfterRelease);
                why
            }
            Err(e) => e.with_hint(format!(
                "the clean stopped ({}: {}) and its release could not be written; \
                 run 'brot doctor --fix --object {id}'",
                why.code, why.message
            )),
        }
    }
}

/// How long `object clean` trusts the stored `satisfied` of a blocker it
/// does not evaluate (a `cloud-gone` one, design §9.1 step 2c): it runs no
/// check command, and the resource may exist again by now. A fixed window,
/// not a setting (P06 review M1, owner decision A).
pub const UNEVALUATED_FRESH_FOR: jiff::SignedDuration = jiff::SignedDuration::from_secs(600);

/// Every `satisfied` blocker of `skipped` whose last evaluation is not an
/// answer (`true`) within [`UNEVALUATED_FRESH_FOR`] of `now`: never
/// evaluated, one that gave no answer (an `unknown` keeps the state but
/// proves nothing), older, unreadable, or in the future (fail closed). Each
/// with its line for [`unevaluated_refusal`].
fn stale_unevaluated(skipped: &[NotEvaluated], now: jiff::Timestamp) -> Vec<(BlockerId, String)> {
    skipped
        .iter()
        .filter(|b| b.state == BlockerState::Satisfied)
        .filter_map(|b| {
            let when = match b.last_evaluated_at.as_deref() {
                None => "never evaluated".to_owned(),
                Some(at) => match at.parse::<jiff::Timestamp>() {
                    Err(_) => format!("its evaluation time '{at}' cannot be read"),
                    Ok(t) if t > now => format!("evaluated at {at}, in the future"),
                    Ok(t) => {
                        let age = now.duration_since(t);
                        let answered = b.last_result.as_deref() == Some("true");
                        if age < UNEVALUATED_FRESH_FOR && answered {
                            return None;
                        }
                        let result = b.last_result.as_deref().unwrap_or("none");
                        if answered {
                            format!("evaluated {} at {at}", ago(age))
                        } else {
                            format!(
                                "evaluated {} at {at} with no answer (result {result})",
                                ago(age)
                            )
                        }
                    }
                },
            };
            Some((
                b.blocker,
                format!("{} ({}, {}, {when})", b.blocker, b.condition, b.state),
            ))
        })
        .collect()
}

/// `BROT503:unevaluated-blocker` naming every blocker of `stale`; `None`
/// when there is none.
fn unevaluated_refusal(stale: &[(BlockerId, String)]) -> Option<Refusal> {
    (!stale.is_empty()).then(|| {
        let stale: Vec<&str> = stale.iter().map(|(_, line)| line.as_str()).collect();
        Refusal::new(
            RefusalKey::UnevaluatedBlocker,
            format!(
                "not evaluated, and its stored answer is not fresh: {}; object clean runs no \
                 check command, and a clean trusts an answer for {} minutes",
                stale.join(", "),
                UNEVALUATED_FRESH_FOR.as_secs() / 60
            ),
        )
    })
}

/// `age` for a person: `40 s ago`, `11 min ago`, `2 h ago`, `3 d ago`.
fn ago(age: jiff::SignedDuration) -> String {
    let s = age.as_secs();
    match s {
        ..60 => format!("{s} s ago"),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        _ => format!("{} d ago", s / 86_400),
    }
}

/// Stage 4: a never-overridable key, or `submodules` in the stale-entry
/// plan, stops the run at once, listing every key found.
fn stage4(check: &TypeCheck) -> Result<(), BrotError> {
    let stops = check.refusals.iter().any(|r| {
        r.key.never_overridable() || (check.stale_entry && r.key == RefusalKey::Submodules)
    });
    if !stops {
        return Ok(());
    }
    let found: Vec<String> = check
        .refusals
        .iter()
        .map(|r| format!("{}: {}", r.key, r.message))
        .collect();
    Err(BrotError::new(
        ErrorCode::TypeCheckRefused,
        format!("refused: {}", found.join("; ")),
    ))
}

/// Fail-closed `B1` gitignored worktree verification shared between Stage 6
/// (`pipeline.rs`) and Step 10b (`host.rs`) when invoked from `brot sweep` or
/// when auto-qualifying a `needs_validation` worktree (`P36`).
pub(super) fn verify_worktree_b1_ignored(
    stored: &Locator,
    config: &crate::config::Config,
    git: &dyn GitRunPort,
    at: &dyn FsAtPort,
) -> Result<(), String> {
    let Some(path_str) = stored.fields.get("path") else {
        return Err("missing worktree path for B1 ignored-file verification".to_owned());
    };
    let wt_path = Path::new(path_str);
    let entries = crate::clean::git::worktree_checks::list_ignored_entries(git, wt_path)
        .map_err(|e| format!("could not list gitignored files: {}", e.message))?;
    match crate::clean::ignored::verify_worktree_ignored(
        wt_path,
        &entries,
        &config.sweep.ignored_allowlist,
        at,
    ) {
        crate::clean::ignored::IgnoredVerdict::Clean { .. } => Ok(()),
        crate::clean::ignored::IgnoredVerdict::Blocked { findings } => Err(format!(
            "worktree {} has ignored file(s) at risk: {}",
            wt_path.display(),
            findings[0].describe()
        )),
        crate::clean::ignored::IgnoredVerdict::Unknown { reason } => Err(format!(
            "worktree {} ignored files could not be verified: {reason}",
            wt_path.display()
        )),
    }
}

/// Fail-closed `P36` Q2 local-only merge verification shared between Stage 6
/// (`pipeline.rs`) and Step 10b (`host.rs`) when invoked from `brot sweep` or
/// when auto-qualifying a `needs_validation` branch/worktree:
/// 1. On GitHub remotes, verifies zero same-repo open PRs (failing closed when
///    offline / `check-pr-merge = never` / forge errors) and upgrades to
///    `MergedPr` when an exact merged PR exists.
/// 2. When still `LocalAncestor`, requires `creation_sha` recorded and
///    `tip_sha != creation_sha`.
pub(super) fn verify_local_merge_q2(
    row: &ObjectRow,
    stored: &Locator,
    proof: Option<&crate::clean::EndOfLifeProof>,
    check_ports: &CheckPorts<'_>,
    fs: &dyn crate::ports::FsPort,
) -> Result<Option<crate::clean::EndOfLifeProof>, BrotError> {
    let Some(crate::clean::EndOfLifeProof::LocalAncestor { base, tip_sha }) = proof else {
        return Ok(proof.cloned());
    };
    let Some(repo_str) = stored.fields.get("repo") else {
        return Err(BrotError::new(
            ErrorCode::TypeCheckRefused,
            "missing repository path for local-merge verification",
        ));
    };
    let common = Path::new(repo_str);
    let full_ref: Option<String> = if row.type_key == "branch" {
        stored.fields.get("ref").cloned()
    } else if row.type_key == "worktree" {
        let wt_path = Path::new(stored.fields.get("path").map_or("", String::as_str));
        let norm_wt = crate::clean::deny::normalize(wt_path);
        let real_wt = fs.realpath(wt_path).ok();
        let list = crate::clean::git::worktree_checks::list_worktrees(check_ports.git, common)?;
        list.into_iter()
            .find(|l| {
                let lp = Path::new(&l.path);
                crate::clean::deny::normalize(lp) == norm_wt
                    || real_wt
                        .as_deref()
                        .is_some_and(|rw| fs.realpath(lp).ok().as_deref() == Some(rw))
            })
            .and_then(|l| l.branch)
    } else {
        None
    };

    if let Some(full_ref) = full_ref.as_deref()
        && let Some(slug) =
            crate::clean::git::branch::github_slug_for_ref(common, full_ref, check_ports.git)?
    {
        if check_ports.check_pr_merge == crate::config::CheckPrMerge::Never {
            return Err(BrotError::new(
                ErrorCode::TypeCheckRefused,
                "GitHub open-PR check disabled (check-pr-merge = never); failing closed on local merge",
            ));
        }
        let branch_name = full_ref.strip_prefix("refs/heads/").unwrap_or(full_ref);
        let prs = check_ports
            .forge
            .prs_for_branch(&slug, branch_name)
            .map_err(|f| {
                BrotError::new(
                    ErrorCode::TypeCheckRefused,
                    format!("GitHub open-PR check unavailable: {}", f.message()),
                )
            })?;
        let same_repo: Vec<BranchPrInfo> =
            prs.into_iter().filter(|p| p.is_same_repo(&slug)).collect();
        if let Some(open_pr) = same_repo.iter().find(|p| p.state == PrState::Open) {
            return Err(BrotError::new(
                ErrorCode::TypeCheckRefused,
                format!(
                    "BROT504:pr-open: open PR #{} ({}) blocks local-merge cleanup",
                    open_pr.number, open_pr.url
                ),
            ));
        }
        if let Some(m) = same_repo
            .iter()
            .find(|p| p.state == PrState::Merged && p.head_ref_oid.eq_ignore_ascii_case(tip_sha))
        {
            return Ok(Some(crate::clean::EndOfLifeProof::MergedPr {
                number: m.number,
                url: m.url.clone(),
                head_ref_oid: m.head_ref_oid.clone(),
                tip_sha: tip_sha.clone(),
                exact_sha_match: true,
            }));
        }
    }

    // Local-only merge qualifies ONLY when `creation_sha` is present and
    // `tip_sha != creation_sha` (Q2).
    match row.provenance.creation_sha.as_deref() {
        Some(created) if !created.is_empty() && created != tip_sha.as_str() => {
            Ok(Some(crate::clean::EndOfLifeProof::LocalAncestor {
                base: base.clone(),
                tip_sha: tip_sha.clone(),
            }))
        }
        Some(_) => Err(BrotError::new(
            ErrorCode::TypeCheckRefused,
            format!(
                "branch tip {tip_sha} has not advanced past creation_sha; run 'brot object validate {}'",
                row.id
            ),
        )),
        None => Err(BrotError::new(
            ErrorCode::TypeCheckRefused,
            format!(
                "local-only merge has no creation_sha recorded (legacy branch fails safe to review); run 'brot object validate {}'",
                row.id
            ),
        )),
    }
}
