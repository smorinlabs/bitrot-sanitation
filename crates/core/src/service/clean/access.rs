//! Disposal checks shared by targeted previews, staged plans and execution.
//! Live liveness probes run outside the writer. The writer compares stored
//! facts again before it acquires a claim, and before an effect starts.

use std::collections::BTreeMap;

use super::pipeline::Run;
use crate::clean::{CleanPlan, EndOfLifeProof, TypeCheck};
use crate::config::{DeleteMode, SweepRemoteBranches};
use crate::error::{BrotError, ErrorCode};
use crate::model::{Liveness, ObjectId, ObjectRow, SessionId, Source, Status};
use crate::service::{RecoveryProbe, liveness::SessionChecks};
use crate::service::{handoff, require_object, scope};
use crate::store::{self, StoreRead};
use crate::types::Locator;

#[derive(Debug)]
struct Member {
    id: ObjectId,
    lifetime: i64,
    revision: i64,
    locator: String,
    owners: BTreeMap<SessionId, Liveness>,
}

fn owners(
    r: &dyn StoreRead,
    id: ObjectId,
    run: &Run<'_, '_>,
) -> Result<BTreeMap<SessionId, Liveness>, BrotError> {
    let caller = scope::caller_session(r, run.caller)?;
    let current = scope::ownership(r, id)?;
    let owners = current.owners;
    if owners.is_empty()
        && run.caller.source != Source::Human
        && current.terminal
        && !run.preserve.is_some_and(|g| g.delegated(id))
    {
        return Err(scope::outside(id));
    }
    // Snapshot verified continuations too. A newly resumed co-owner
    // invalidates the plan even if no registration changed.
    scope::verified_successors(r, owners)?
        .into_iter()
        .map(|sid| {
            let live = r.session(sid)?.map_or(Liveness::Active, |s| s.liveness);
            // A missed resume hook is repaired by actor() inside claim.
            // Keep checking identity, co-owner liveness and explicit ends.
            let live = if Some(sid) == caller && live == Liveness::PresumedDead {
                Liveness::Active
            } else {
                live
            };
            Ok((sid, live))
        })
        .collect()
}

fn changed(id: ObjectId) -> BrotError {
    BrotError::new(
        ErrorCode::TargetChanged,
        format!("ownership, handoff or target {id} changed since planning"),
    )
}

#[derive(Debug, Default)]
pub(super) struct Access {
    members: Vec<Member>,
    pub(super) handoff: Option<handoff::Binding>,
    observed: SessionChecks,
}

impl Run<'_, '_> {
    fn prior_owners(&self, id: ObjectId) -> Result<SessionChecks, BrotError> {
        let probe = RecoveryProbe {
            port: self.req.liveness,
            stale_after: self.req.config.liveness.stale_after.duration,
        };
        self.svc.probe_owners(self.caller, Some(probe), &[id])
    }

    pub(super) fn access(&self, row: &ObjectRow) -> Result<Access, BrotError> {
        let mut access = Access::default();
        access.include(self, row, true)?;
        Ok(access)
    }
}

impl Access {
    fn include(
        &mut self,
        run: &Run<'_, '_>,
        row: &ObjectRow,
        leader: bool,
    ) -> Result<(), BrotError> {
        // Cloud clean is only a print operation. It never runs the command.
        if !run.req.from_sweep
            && (run.caller.source == Source::Human || (leader && row.type_key == "cloud"))
        {
            return Ok(());
        }
        let id = row.id;
        let owner_map = store::read(run.svc.store, |r| owners(r, id, run))?;
        if (run.req.from_sweep || !owner_map.is_empty()) && !ordinary(run, id)? {
            if run.req.from_sweep {
                return Err(BrotError::new(
                    ErrorCode::TargetChanged,
                    format!("{id} is outside caller disposal authority during sweep"),
                ));
            }
            if !leader {
                return Err(scope::outside(id));
            }
            self.observed = run.prior_owners(id)?;
            let claim = store::read(run.svc.store, |r| {
                handoff::binding(
                    r,
                    row,
                    run.caller,
                    run.req.config.clean.ownership,
                    &self.observed,
                )
            })?
            .ok_or_else(|| scope::outside(id))?;
            self.handoff = Some(claim);
        }
        self.members.push(Member {
            id,
            lifetime: row.lifetime,
            revision: row.revision,
            locator: row.locator_key.clone(),
            owners: owner_map,
        });
        Ok(())
    }

    pub(super) fn include_peers(
        &mut self,
        run: &Run<'_, '_>,
        peers: &[ObjectId],
    ) -> Result<(), BrotError> {
        for &id in peers {
            let row = store::read(run.svc.store, |r| require_object(r, id))?;
            self.include(run, &row, false)?;
        }
        Ok(())
    }

    /// No calls to the filesystem, Git, the forge or a nested store read.
    pub(super) fn recheck(
        &self,
        run: &Run<'_, '_>,
        r: &dyn StoreRead,
        claimed: bool,
    ) -> Result<(), BrotError> {
        for m in &self.members {
            let row = require_object(r, m.id)?;
            if row.lifetime != m.lifetime
                || row.locator_key != m.locator
                || owners(r, m.id, run)? != m.owners
                || (claimed && row.status != Status::Cleaning)
                || (self.handoff.is_some()
                    && Some(row.revision) != m.revision.checked_add(i64::from(claimed)))
            {
                return Err(changed(m.id));
            }
        }
        if let (Some(bound), Some(m)) = (&self.handoff, self.members.first()) {
            let row = require_object(r, m.id)?;
            if handoff::binding(
                r,
                &row,
                run.caller,
                run.req.config.clean.ownership,
                &self.observed,
            )?
            .as_ref()
                != Some(bound)
            {
                return Err(changed(m.id));
            }
        }
        Ok(())
    }

    pub(super) fn verify_live(&self, run: &Run<'_, '_>) -> Result<(), BrotError> {
        for (index, m) in self.members.iter().enumerate() {
            if index == 0 && self.handoff.is_some() {
                if !self.observed.is_empty()
                    && !self.observed.same_decisions(&run.prior_owners(m.id)?)
                {
                    return Err(changed(m.id));
                }
                continue;
            }
            if (run.req.from_sweep || !m.owners.is_empty()) && !ordinary(run, m.id)? {
                return Err(changed(m.id));
            }
        }
        store::read(run.svc.store, |r| self.recheck(run, r, true))
    }

    pub(super) fn verify_git(
        &self,
        run: &Run<'_, '_>,
        stored: &Locator,
        plan: &CleanPlan,
        check: &TypeCheck,
        proof: Option<&EndOfLifeProof>,
    ) -> Result<(), BrotError> {
        let Some(binding) = &self.handoff else {
            return Ok(());
        };
        let remote = stored.fields.contains_key("remote");
        let reversible = if stored.type_key == "worktree" {
            plan.mode == Some(DeleteMode::Archive)
        } else {
            plan.mode == Some(DeleteMode::BackupRef)
                && (!remote || run.req.config.sweep.remote_branches != SweepRemoteBranches::Off)
        };
        let tip_matches = match proof {
            Some(EndOfLifeProof::MergedPr {
                head_ref_oid,
                tip_sha,
                exact_sha_match: true,
                ..
            }) => {
                head_ref_oid.eq_ignore_ascii_case(&binding.head)
                    && tip_sha.eq_ignore_ascii_case(&binding.head)
            }
            Some(EndOfLifeProof::LocalAncestor { tip_sha, .. }) => {
                !remote && tip_sha.eq_ignore_ascii_case(&binding.head)
            }
            _ => false,
        };
        if !reversible
            || !tip_matches
            || !plan.claims()
            || self.members.len() != 1
            || run.req.force
            || run.req.force_agent
            || !run.req.overrides.is_empty()
            || !check.passes()
            || check.stale_entry
            || check.forge_unknown.is_some()
            || check.rate_limited
        {
            return Err(BrotError::new(ErrorCode::TrustRefused,
                format!("{} requires reversible Git cleanup at the reported merged tip, with no overrides, shared paths or unknown checks", binding.claim))
                .with_hint("keep the object and use 'brot handoff complete' if it needs owner review"));
        }
        if remote {
            verify_remote(run, stored)?;
        }
        Ok(())
    }
}

fn ordinary(run: &Run<'_, '_>, id: ObjectId) -> Result<bool, BrotError> {
    scope::caller_has_disposal_authority(
        run.svc,
        run.caller,
        run.req.human_tty_session_target,
        id,
        run.req.liveness,
        run.req.config,
    )
}

/// Same remote restrictions as sweep. A remote deletion must have exactly
/// one same-repository merge and a working protection and stacked-PR check.
fn verify_remote(run: &Run<'_, '_>, stored: &Locator) -> Result<(), BrotError> {
    let denied = || {
        BrotError::new(
            ErrorCode::TrustRefused,
            "remote handoff needs a single same-repository merge, no open or stacked PRs, and verified absence of branch protection",
        )
    };
    let url = stored.fields.get("url").ok_or_else(denied)?;
    let slug = crate::clean::git::branch::parse_github_slug(url).ok_or_else(denied)?;
    let branch = stored
        .fields
        .get("ref")
        .and_then(|s| s.strip_prefix("refs/heads/"))
        .ok_or_else(denied)?;
    let forge = run.ports.forge;
    let prs: Vec<_> = forge
        .prs_for_branch(&slug, branch)
        .map_err(|_| denied())?
        .into_iter()
        .filter(|pr| pr.is_same_repo(&slug))
        .collect();
    let guards = crate::clean::git::remote::audit_rung4_guards(
        &slug,
        branch,
        &prs,
        &run.req.config.sweep,
        forge,
    );
    if guards.protected_glob.is_some()
        || guards.same_repo_merged_pr_count != 1
        || prs.iter().any(|pr| pr.state == crate::ports::PrState::Open)
        || !guards.stacked_open_prs.is_ok_and(|v| v.is_empty())
        || !guards.branch_protection.is_ok_and(|p| !p.is_protected())
    {
        return Err(denied());
    }
    Ok(())
}
