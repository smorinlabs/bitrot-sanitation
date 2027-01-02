//! The pipeline's side of `execute` (plan choice O2): phase markers in
//! their own transactions, step 10b and its repeat, signals, checkpoints.

use std::path::Path;

use super::pipeline::{LsRemoteCache, Planned, Run};
use crate::clean::walk::{MountTable, diff, walk};
use crate::clean::{ApprovedPlan, Checkpoint, PhaseMarker, RefusalKey, TypeCheck};
use crate::error::{BrotError, ErrorCode};
use crate::model::{ObjectId, QuarantineItemId, QuarantineMarker};
use crate::ports::OpenDir;
use crate::store;
use crate::types::{ExecHost, ObjectType, ObjectView, PlanPorts};

/// What a claimed run verifies against.
struct Claimed<'p> {
    t: &'p dyn ObjectType,
    view: ObjectView<'p>,
    plan: &'p Planned,
    approved: &'p ApprovedPlan,
    item: Option<QuarantineItemId>,
}

/// The [`ExecHost`] of one object's run.
pub(super) struct PipelineHost<'h, 'r, 'a> {
    run: &'h Run<'r, 'a>,
    claimed: Option<Claimed<'h>>,
}

fn changed(message: String) -> BrotError {
    BrotError::new(ErrorCode::TargetChanged, message)
}

impl<'h, 'r, 'a> PipelineHost<'h, 'r, 'a> {
    /// For a plan without a claim: no marker may be written.
    pub(super) fn print_only(run: &'h Run<'r, 'a>) -> Self {
        Self { run, claimed: None }
    }

    /// For a claimed run.
    pub(super) fn claimed(
        run: &'h Run<'r, 'a>,
        t: &'h dyn ObjectType,
        view: ObjectView<'h>,
        plan: &'h Planned,
        approved: &'h ApprovedPlan,
        item: Option<QuarantineItemId>,
    ) -> Self {
        Self {
            run,
            claimed: Some(Claimed {
                t,
                view,
                plan,
                approved,
                item,
            }),
        }
    }

    fn id(&self) -> ObjectId {
        self.claimed.as_ref().map_or(ObjectId(0), |c| c.view.id)
    }

    fn require(&self) -> Result<&Claimed<'h>, BrotError> {
        self.claimed.as_ref().ok_or_else(|| {
            BrotError::new(
                ErrorCode::CleanClaimRefused,
                "a plan without a claim writes no phase marker",
            )
        })
    }

    fn item(&self) -> Result<QuarantineItemId, BrotError> {
        self.require()?.item.ok_or_else(|| {
            BrotError::new(
                ErrorCode::CleanClaimRefused,
                format!("{} has no pending quarantine row", self.id()),
            )
        })
    }

    /// Step 10b (and its repeat, design §6.2 "Worktree removal" item 2):
    /// the type check again, every refusal key cleared by stage 7, and
    /// every root walked again and compared with step 6a.
    ///
    /// # Errors
    /// `BROT509` for an uncleared key or any walk difference; the check's
    /// own error when it cannot run.
    pub(super) fn verify(&self) -> Result<TypeCheck, BrotError> {
        self.verify_at(false)
    }

    /// [`Self::verify`]; `repeat` is the repeat inside an effect, after
    /// the plan's own backup-ref transaction may have run.
    fn verify_at(&self, repeat: bool) -> Result<TypeCheck, BrotError> {
        let c = self.require()?;
        // Fresh, single-shot ls-remote cache for this step-10b verification so
        // `check` and `same_plan` share one live remote probe without ever
        // reusing stage-2/5 data.
        let live_git_cache = LsRemoteCache::new(self.run.ports.git);
        let remote_branch = c.t.key() == "branch" && c.view.locator.fields.contains_key("remote");
        let verify_git: &dyn crate::ports::GitRunPort = if remote_branch {
            &live_git_cache
        } else {
            self.run.ports.git
        };
        let cports =
            self.run
                .check_ports_with(verify_git, self.run.ports.forge, Some(c.plan.plan_mode));
        let mut check = c.t.check(&c.view, &cports)?;
        if let Some(guard) = self.run.preserve {
            guard.adjust(&mut check)?;
            guard.recheck(self.run, c.plan)?;
        }
        self.run.require_sweep_tip(&check)?;
        let cleared = c.approved.cleared();
        let new: Vec<RefusalKey> = check
            .keys()
            .into_iter()
            .filter(|k| !cleared.contains(k))
            .collect();
        if !new.is_empty() {
            let keys: Vec<&str> = new.iter().map(|k| k.as_str()).collect();
            return Err(changed(format!(
                "{} changed since it was checked: {}; the claim was released",
                c.view.id,
                keys.join(", ")
            )));
        }
        // P36 Q2 Step 10b re-verification of local-only merge GitHub open-PR /
        // offline and `tip != creation_sha` checks when invoked from `sweep` or
        // auto-qualifying a `needs_validation` row.
        let effective_proof = if (self.run.req.from_sweep
            || c.plan.access.handoff.is_some()
            || c.plan.auto_validated_proof.is_some())
            && matches!(
                check.proof,
                Some(crate::clean::EndOfLifeProof::LocalAncestor { .. })
            ) {
            super::pipeline::verify_local_merge_q2(
                &c.plan.row,
                c.view.locator,
                check.proof.as_ref(),
                &cports,
                self.run.svc.ports.fs,
                c.plan.access.handoff.is_some(),
            )
            .map_err(|e| {
                changed(format!(
                    "{} changed since it was checked: {}; the claim was released",
                    c.view.id, e.message
                ))
            })?
        } else {
            check.proof.clone()
        };

        c.plan.access.verify_live(self.run)?;
        c.plan
            .access
            .verify_git(
                self.run,
                c.view.locator,
                c.approved.plan(),
                &check,
                effective_proof.as_ref(),
            )
            .map_err(|e| changed(e.message))?;

        // P36 Rung 4 Step 10b re-verification for live remote-branch deletion
        // under `brot sweep`: re-confirm protected globs, <=1 merged PR reuse,
        // zero open stacked PRs targeting this branch, and no branch protection
        // or active rulesets immediately before pushing.
        if self.run.req.from_sweep && remote_branch && !c.plan.is_zero_deletion {
            let full_ref = c.view.locator.fields.get("ref").map_or("", String::as_str);
            let branch_name = full_ref.strip_prefix("refs/heads/").unwrap_or(full_ref);
            let url = c.view.locator.fields.get("url").map_or("", String::as_str);
            if let Some(glob) = self
                .run
                .req
                .config
                .sweep
                .matched_protected_glob(branch_name)
            {
                return Err(changed(format!(
                    "{} matches protected branch pattern '{glob}' on Step 10b recheck; the claim was released",
                    c.view.id
                )));
            }
            let Some(slug) = crate::clean::git::branch::parse_github_slug(url) else {
                return Err(changed(format!(
                    "{} is not a GitHub remote on Step 10b recheck; the claim was released",
                    c.view.id
                )));
            };
            let prs = self
                .run
                .ports
                .forge
                .prs_for_branch(&slug, branch_name)
                .map_err(|f| {
                    changed(format!(
                        "{} Rung 4 PR check unavailable on Step 10b recheck ({}); the claim was released",
                        c.view.id,
                        f.message()
                    ))
                })?;
            let same_repo: Vec<_> = prs.into_iter().filter(|p| p.is_same_repo(&slug)).collect();
            let audit = crate::clean::git::remote::audit_rung4_guards(
                &slug,
                branch_name,
                &same_repo,
                &self.run.req.config.sweep,
                self.run.ports.forge,
            );
            if audit.same_repo_merged_pr_count > 1 {
                return Err(changed(format!(
                    "{} branch name reused across {} merged PRs on Step 10b recheck; the claim was released",
                    c.view.id, audit.same_repo_merged_pr_count
                )));
            }
            match audit.stacked_open_prs {
                Ok(stacked) if stacked.is_empty() => {}
                Ok(stacked) => {
                    return Err(changed(format!(
                        "{} gained {} open stacked PR(s) (first #{}) before push; the claim was released",
                        c.view.id,
                        stacked.len(),
                        stacked[0].number
                    )));
                }
                Err(f) => {
                    return Err(changed(format!(
                        "{} stacked-PR check failed on Step 10b recheck ({}); the claim was released",
                        c.view.id,
                        f.message()
                    )));
                }
            }
            match audit.branch_protection {
                Ok(prot) if !prot.is_protected() => {}
                Ok(_) => {
                    return Err(changed(format!(
                        "{} gained GitHub branch protection or active ruleset before push; the claim was released",
                        c.view.id
                    )));
                }
                Err(f) => {
                    return Err(changed(format!(
                        "{} branch-protection check failed on Step 10b recheck ({}); the claim was released",
                        c.view.id,
                        f.message()
                    )));
                }
            }
        }

        // P36 Q1 Step 10b re-verification: when a `needs_validation` row was
        // admitted via shared auto-eligibility, confirm the live re-check still
        // satisfies every gate (disposal authority, exact merged PR SHA / local
        // merge / low risk).
        if c.plan.auto_validated_proof.is_some() {
            let has_disposal_authority = c.plan.access.handoff.is_some()
                || crate::service::scope::caller_has_disposal_authority(
                    self.run.svc,
                    self.run.caller,
                    self.run.req.human_tty_session_target,
                    c.view.id,
                    self.run.req.liveness,
                    self.run.req.config,
                )?;
            let reversible_effect = c.plan.is_zero_deletion
                || !matches!(
                    c.approved.plan().mode,
                    Some(crate::config::DeleteMode::Hard)
                );
            let live_decision =
                crate::clean::eligibility::evaluate(&crate::clean::eligibility::EligibilityInput {
                    row: &c.plan.row,
                    validation_reason: c.plan.validation_reason,
                    is_zero_deletion_reconcile: c.plan.is_zero_deletion,
                    has_disposal_authority,
                    proof: effective_proof.as_ref(),
                    all_checks_low_risk: check.passes()
                        && check.forge_unknown.is_none()
                        && !check.rate_limited,
                    reversible_effect,
                });
            if !live_decision.is_eligible() {
                return Err(changed(format!(
                    "{} no longer satisfies auto-eligibility proof on Step 10b recheck; the claim was released",
                    c.view.id
                )));
            }
        }
        // P36 B1 Step 10b re-verification: close TOCTOU windows where `.env` or
        // unknown gitignored files are written to a worktree between planning
        // and removal (applies to `brot sweep` and auto-qualified worktrees).
        if c.t.key() == "worktree"
            && !c.plan.stale_entry
            && (self.run.preserve.is_some()
                || self.run.req.from_sweep
                || c.plan.access.handoff.is_some()
                || c.plan.auto_validated_proof.is_some())
            && let Err(reason) = super::pipeline::verify_worktree_b1_ignored(
                c.view.locator,
                self.run.req.config,
                verify_git,
                self.run.ports.at,
            )
        {
            return Err(changed(format!(
                "{} changed since it was checked: {reason}; the claim was released",
                c.view.id
            )));
        }
        let at = self.run.ports.at;
        let mounts = MountTable::read(self.run.ports.mounts);
        let manifests = &c.plan.sanity.manifests;
        // Fail closed: every root of the plan must have been walked in
        // step 6a, or there is nothing to compare it with.
        if let Some(r) = c
            .approved
            .plan()
            .roots
            .iter()
            .find(|r| !manifests.iter().any(|(p, _)| *p == r.path))
        {
            return Err(changed(format!(
                "{}: no step-6a record of this root; the claim was released",
                r.path.display()
            )));
        }
        let mut fresh_manifests = Vec::with_capacity(manifests.len());
        for (root, before) in manifests {
            let gone =
                |why: String| changed(format!("{}: {why}; the claim was released", root.display()));
            let Some(before) = before else {
                // A root the plan requires to be absent (the stale entry):
                // the same proof as step 6a, so the two cannot disagree.
                match crate::clean::sanity::prove_absent(at, root) {
                    Ok(()) => {
                        fresh_manifests.push((root.clone(), None));
                        continue;
                    }
                    Err(e) => return Err(gone(e.message)),
                }
            };
            let Some(parent) = root.parent() else {
                return Err(gone("no parent directory".to_owned()));
            };
            let dir =
                OpenDir::open(at, parent).map_err(|e| gone(format!("opening its parent: {e}")))?;
            let now = walk(at, &dir, root, &mounts).map_err(|e| match e.code {
                ErrorCode::DenyList => e,
                _ => gone(e.message),
            })?;
            let d = diff(before, &now, false);
            if let Some(first) = d.first() {
                return Err(gone(format!(
                    "{} difference(s) since step 6a, first {first:?}",
                    d.len()
                )));
            }
            fresh_manifests.push((root.clone(), Some(now)));
        }
        self.same_plan(c, verify_git, repeat)?;
        if let Some(guard) = self.run.watch {
            guard.proof(&check)?;
            for (root, manifest) in &fresh_manifests {
                let hashed = crate::clean::policy::hash_walk_manifest(at, root, manifest.as_ref())?;
                if !c.plan.canonical_target.manifests.contains(&hashed) {
                    return Err(changed("content changed since watch approval".into()));
                }
            }
        }
        // P25: revalidate nested-repository inventory, hazards, and live
        // sibling `objects/info/alternates` borrowers (never assuming batch
        // predecessors removed). Any drift releases the claim with `BROT509`.
        let has_nested = !c.plan.sanity.nested_repos.is_empty()
            || cleared.contains(&RefusalKey::IgnoredRepository)
            || cleared.contains(&RefusalKey::NestedRepository);
        if has_nested {
            let deny =
                crate::clean::deny::DenyList::build(self.run.ports.env, self.run.req.config)?;
            let ctx = crate::clean::sanity::SanityContext {
                registered_peers: self.run.registered_peers()?,
                dry_run_assumed_removed: Vec::new(),
                caller_cwd: self.run.req.caller_cwd.map(Path::to_path_buf),
            };
            let now_sanity = crate::clean::sanity::reverify_with_manifests(
                c.approved.plan(),
                &fresh_manifests,
                &cports,
                &deny,
                &ctx,
            )
            .map_err(|e| {
                changed(format!(
                    "{} changed since step 6: {}; the claim was released",
                    c.view.id, e.message
                ))
            })?;
            if now_sanity.nested_repos != c.plan.sanity.nested_repos {
                return Err(changed(format!(
                    "{} changed since step 6: nested repository inventory changed; the claim was \
                     released",
                    c.view.id
                )));
            }
            if let Some(r) = now_sanity
                .refusals
                .iter()
                .find(|r| !cleared.contains(&r.key))
            {
                return Err(changed(format!(
                    "{} changed since step 6: uncleared refusal {}; the claim was released",
                    c.view.id, r.key
                )));
            }
        }
        Ok(check)
    }

    /// For a plan with a git footprint (worktree, local branch, remote branch):
    /// plan again and require the plan the caller approved. A ref created,
    /// moved or deleted, or a file listed, since the plan was shown refuses
    /// with `BROT509` (review finding B2). Not for `pr` (a second `gh` call)
    /// and not for path plans, which the walk comparison covers.
    fn same_plan(
        &self,
        c: &Claimed<'_>,
        verify_git: &dyn crate::ports::GitRunPort,
        repeat: bool,
    ) -> Result<(), BrotError> {
        let before = &c.plan.stage5;
        if before.git.is_none() {
            return Ok(());
        }
        let now = c.t.plan_clean(
            &c.view,
            c.plan.plan_mode,
            &PlanPorts {
                check: self.run.check_ports_with(
                    verify_git,
                    self.run.ports.forge,
                    Some(c.plan.plan_mode),
                ),
                forge: self.run.ports.forge,
                machine_id: &c.plan.machine_id,
            },
        )?;
        let mut before = before.clone();
        if repeat {
            // After this clean's own backup-ref transaction the next free
            // `<k>` is one higher: brot's numbering, not a change of the
            // world. Everything else must still be equal.
            crate::clean::plan_view::renumber_backups(&mut before, &now);
        }
        match crate::clean::plan_view::first_difference(&before, &now) {
            None => Ok(()),
            Some(why) => Err(changed(format!(
                "{}: {why}; nothing was changed by this step and the claim was released",
                c.view.id
            ))
            .with_hint("look at the change, then run the clean again")),
        }
    }

    // Stage 10 defers cancellation inside child processes. Verification can
    // take time, so poll once more before committing a removal.
    fn verify_preservation(&self, repeat: bool) -> Result<(), BrotError> {
        if let Some(guard) = self.run.preserve {
            guard.bundle(self.run, false)?;
            self.verify_at(repeat)?;
            if let Some(code) = self.interrupted() {
                return Err(super::pipeline::signal(code, "original retained"));
            }
        }
        Ok(())
    }

    fn write(
        &self,
        f: impl Fn(&mut dyn store::StoreTx, &str) -> store::StoreResult<()>,
    ) -> Result<(), BrotError> {
        let now = self.run.svc.now();
        store::write(self.run.svc.store, |tx| f(tx, &now))
    }
}

impl ExecHost for PipelineHost<'_, '_, '_> {
    fn before_ref_update(&self) -> Result<(), BrotError> {
        self.verify_preservation(false)?;
        if let Some(guard) = self.run.watch {
            guard.check(self.run.svc, self.require()?.view.id, true)?;
        }
        Ok(())
    }

    fn mark(&self, marker: PhaseMarker) -> Result<(), BrotError> {
        let id = self.require()?.view.id;
        if matches!(marker, PhaseMarker::EffectStarted)
            && let Some(guard) = self.run.watch
        {
            // Archive creation may be slow. Recheck after backup and before
            // the destructive marker, with no SQLite writer held.
            self.verify_at(true)?;
            guard.check(self.run.svc, id, true)?;
        }
        if matches!(marker, PhaseMarker::EffectStarted) {
            self.verify_preservation(true)?;
        }
        match marker {
            PhaseMarker::EffectStarted => self.write(|tx, now| {
                if let Some(guard) = self.run.watch {
                    guard.stored(tx, id, true)?;
                    guard.deadline(self.run.svc)?;
                }
                if let Some(guard) = self.run.preserve {
                    guard.stored(self.run, tx, true)?;
                }
                self.require()?.plan.access.recheck(self.run, tx, true)?;
                tx.set_effect_started(id, now)
            }),
            PhaseMarker::Verified | PhaseMarker::DestroyStarted => {
                let item = self.item()?;
                let m = if marker == PhaseMarker::Verified {
                    QuarantineMarker::Verified
                } else {
                    QuarantineMarker::DestroyStarted
                };
                self.write(|tx, now| tx.set_quarantine_marker(item, m, Some(now)))
            }
        }
    }

    fn capture_started(&self, area_id: &str, item_path: &Path) -> Result<(), BrotError> {
        let item = self.item()?;
        let path = item_path.display().to_string();
        self.write(|tx, now| {
            tx.set_quarantine_place(item, area_id, &path)?;
            tx.set_quarantine_marker(item, QuarantineMarker::CaptureStarted, Some(now))
        })
    }

    fn set_quarantine_size(&self, size_bytes: i64) -> Result<(), BrotError> {
        let item = self.item()?;
        self.write(|tx, _| tx.set_quarantine_size(item, size_bytes))
    }

    fn reverify(&self) -> Result<TypeCheck, BrotError> {
        self.verify_at(true)
    }

    fn interrupted(&self) -> Option<ErrorCode> {
        self.run.ports.signals.pending()
    }

    fn checkpoint(&self, at: Checkpoint) {
        self.run.ports.checkpoints.reach(at);
    }
}
