//! Explicit, plan-bound local preservation. This path has no sweep, remote,
//! hard-delete, override, ownership-transfer or multi-object variant.
mod history;

use super::pipeline::{self, Planned, Run};
use super::{CleanReport, CleanRequest, CleanResult, Services};
use crate::clean::{
    RefusalKey, TypeCheck,
    policy::{self, CanonicalGitSha, PlanFingerprintInput},
};
use crate::config::{DeleteMode, Ownership};
use crate::context::Caller;
use crate::model::{Liveness, ObjectId, SessionId, Source};
use crate::ports::CleanPorts;
use crate::service::watch::{
    Directory,
    usage::{Footprint, Sessions},
};
use crate::service::{
    require_object, scope,
    watch::{WatchHost, changed},
};
use crate::store::{self, StoreRead, StoreTx};
use crate::{BrotError, ErrorCode};
use history::Evidence;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::cell::{OnceCell, RefCell};
use std::path::PathBuf;

fn refused(reason: impl ToString) -> BrotError {
    BrotError::new(ErrorCode::TypeCheckRefused, reason.to_string())
}

fn usage(reason: &str) -> BrotError {
    BrotError::new(ErrorCode::Usage, reason)
}

fn grant_key(id: ObjectId) -> String {
    format!("preserve.grant.{id}")
}

#[derive(Serialize, Deserialize)]
struct Grant {
    worker: String,
    fingerprint: String,
    expires: i64,
}

struct Bound {
    evidence: Evidence,
    bundle: Option<PathBuf>,
    fingerprint: String,
}

pub(super) struct Guard<'a> {
    host: Option<&'a dyn WatchHost>,
    id: ObjectId,
    generation: (i64, i64),
    worker: Option<SessionId>,
    grant: Option<(String, Grant)>,
    bound: OnceCell<Bound>,
    users: RefCell<Option<(Directory, Directory, Sessions)>>,
}

impl Guard<'_> {
    pub(super) fn delegated(&self, id: ObjectId) -> bool {
        self.id == id && self.grant.is_some()
    }

    pub(super) fn adjust(&self, check: &mut TypeCheck) -> Result<(), BrotError> {
        if check.stale_entry || check.forge_unknown.is_some() || check.rate_limited {
            return Err(refused(
                "stale checkout or unknown forge state. Refresh the preview before parking",
            ));
        }
        for r in &check.refusals {
            if matches!(r.key, RefusalKey::Unmerged | RefusalKey::UnpushedCommits) {
                check.notes.push(format!(
                    "{} {}. Local preservation requested",
                    r.key, r.message
                ));
            }
        }
        check
            .refusals
            .retain(|r| !matches!(r.key, RefusalKey::Unmerged | RefusalKey::UnpushedCommits));
        Ok(())
    }

    fn bound(&self) -> Result<&Bound, BrotError> {
        self.bound
            .get()
            .ok_or_else(|| changed("missing recovery plan"))
    }

    pub(super) fn stored(
        &self,
        run: &Run<'_, '_>,
        r: &dyn StoreRead,
        claimed: bool,
    ) -> Result<(), BrotError> {
        let row = require_object(r, self.id)?;
        if row.lifetime != self.generation.0
            || Some(row.revision) != self.generation.1.checked_add(i64::from(claimed))
            || row.needs_validation
        {
            return Err(changed("target generation or validation changed"));
        }
        if let Some((directory, admin, snapshot)) = self.users.borrow().as_ref() {
            let usage = Footprint {
                directory,
                admin: Some(admin),
                objects: vec![],
                session: None,
            };
            if usage.read(r)? != *snapshot {
                return Err(changed("session use changed. Preview this worktree again"));
            }
        }
        let current = scope::ownership(r, self.id)?;
        let caller = scope::caller_session(r, run.caller)?;
        if let Some(worker) = self.worker {
            if !current.terminal
                || !current.owners.is_empty()
                || current.adopted
                || run.req.config.clean.ownership == Ownership::Strict
                || !r
                    .session(worker)?
                    .is_some_and(|s| s.liveness == Liveness::Active)
            {
                return Err(scope::outside(self.id));
            }
            if let Some((raw, grant)) = &self.grant {
                let expected = if claimed {
                    format!("claimed:{}", grant.fingerprint)
                } else {
                    raw.clone()
                };
                if caller != Some(worker)
                    || grant.worker != worker.to_string()
                    || r.meta_get(&grant_key(self.id))?.as_deref() != Some(&expected)
                    || run.svc.clock.now().as_second() >= grant.expires
                {
                    return Err(scope::outside(self.id));
                }
            }
        } else {
            let owners = scope::verified_successors(r, current.owners)?;
            for owner in &owners {
                if Some(*owner) != caller
                    && !r
                        .session(*owner)?
                        .is_some_and(|s| s.liveness == Liveness::Ended)
                {
                    return Err(refused(format!(
                        "{owner} has not ended. Wait for the owner to release this object"
                    )));
                }
            }
            if run.caller.source != Source::Human && !caller.is_some_and(|c| owners.contains(&c)) {
                return Err(scope::outside(self.id));
            }
        }
        Ok(())
    }

    pub(super) fn audit(&self) -> Option<serde_json::Value> {
        let b = self.bound.get()?;
        Some(json!({"evidence":b.evidence,"bundle":b.bundle,"worker":self.worker,"verified":true}))
    }

    pub(super) fn claim(
        &self,
        run: &Run<'_, '_>,
        tx: &mut dyn StoreTx,
        p: &Planned,
    ) -> Result<(), BrotError> {
        self.stored(run, tx, false)?;
        let bound = self.bound()?;
        if self.grant.is_some() {
            tx.meta_set(
                &grant_key(self.id),
                &format!("claimed:{}", bound.fingerprint),
            )?;
        }
        for reference in &p.preview_plan.backup_refs {
            tx.meta_set(
                &format!("preserve.hold.{}", reference.name),
                bound
                    .bundle
                    .as_deref()
                    .and_then(|b| b.to_str())
                    .unwrap_or(""),
            )?;
        }
        Ok(())
    }

    pub(super) fn recheck(&self, run: &Run<'_, '_>, p: &Planned) -> Result<(), BrotError> {
        store::read(run.svc.store, |r| self.stored(run, r, true))?;
        if history::observe(run, p)? != self.bound()?.evidence {
            return Err(changed(
                "publication or checkout changed. Preview this object again",
            ));
        }
        Ok(())
    }

    pub(super) fn bundle(&self, run: &Run<'_, '_>, create: bool) -> Result<(), BrotError> {
        let b = self.bound()?;
        if let Some(path) = &b.bundle {
            run.ports
                .git
                .preserve_bundle(&b.evidence.cwd, path, &b.evidence.refs, create)
                .map_err(|e| {
                    refused(format!(
                        "cannot verify independent recovery at {}. Original retained. {e}",
                        path.display()
                    ))
                })?;
        }
        Ok(())
    }
}

impl Services<'_> {
    /// Preview, authorize, or execute one reversible local Git plan.
    ///
    /// # Errors
    /// Fails closed on missing authority, unsupported effects, stale evidence,
    /// unsafe use, blockers, unavailable Git data or failed recovery checks.
    pub fn preserve_local(
        &self,
        caller: &Caller,
        req: &CleanRequest<'_>,
        ports: &CleanPorts<'_>,
        host: Option<&dyn WatchHost>,
        delegate: Option<&str>,
        revoke: bool,
    ) -> Result<CleanReport, BrotError> {
        let &[id] = req.ids else {
            return Err(usage(
                "preserve one object at a time. Archive the worktree before previewing its branch",
            ));
        };
        if req.from_sweep
            || req.force
            || req.force_agent
            || !req.overrides.is_empty()
            || req.mode.is_some()
            || req.reason.is_some()
            || req.human_tty_session_target
        {
            return Err(usage(
                "--preserve-local selects reversible modes and accepts no overrides",
            ));
        }
        let human = caller.source == Source::Human && req.stdin_tty && caller.session.is_none();
        if !human && (delegate.is_some() || revoke || caller.source != Source::Agent) {
            return Err(scope::outside(id));
        }
        let mut report = CleanReport {
            effective_policy: req.config.clean.policy,
            ..CleanReport::default()
        };
        if revoke {
            if req.dry_run || !req.yes || req.expect_plan.is_some() || delegate.is_some() {
                return Err(usage("revoke separately with --yes"));
            }
            store::write(self.store, |tx| {
                require_object(tx, id)?;
                tx.meta_set(&grant_key(id), "revoked")?;
                Ok(())
            })?;
            report.objects.push(CleanResult::new(
                id,
                "revoked",
                report.effective_policy,
                crate::clean::RiskClass::Low,
                None,
                None,
            ));
            return Ok(report);
        }
        policy::validate_expected_plan_flag(req.expect_plan)?;
        let mut worker = delegate
            .map(|s| {
                s.parse::<SessionId>()
                    .map_err(|_| usage("expected ses_<n>"))
            })
            .transpose()?;
        let (row, grant) = store::read(self.store, |r| {
            let row = require_object(r, id)?;
            let grant = if !human && scope::ownership(r, id)?.terminal {
                worker = Some(scope::caller_session(r, caller)?.ok_or_else(|| scope::outside(id))?);
                let raw = r
                    .meta_get(&grant_key(id))?
                    .ok_or_else(|| scope::outside(id))?;
                let grant = serde_json::from_str::<Grant>(&raw).map_err(|_| scope::outside(id))?;
                Some((raw, grant))
            } else {
                None
            };
            Ok((row, grant))
        })?;
        let fields: serde_json::Value = serde_json::from_str(&row.locator_json).map_err(changed)?;
        if fields.get("remote").is_some() {
            return Err(usage(
                "remote branches cannot be preserved locally with this command",
            ));
        }
        let mut stage = *req;
        stage.mode = Some(match row.type_key.as_str() {
            "worktree" => DeleteMode::Archive,
            "branch" => DeleteMode::BackupRef,
            _ => {
                return Err(usage(
                    "--preserve-local accepts only a worktree or local branch",
                ));
            }
        });
        stage.dry_run = true;
        let guard = Guard {
            host,
            id,
            generation: (row.lifetime, row.revision),
            worker,
            grant,
            bound: OnceCell::new(),
            users: RefCell::default(),
        };
        let run = Run {
            svc: self,
            caller,
            req: &stage,
            ports,
            flags: pipeline::flags(caller, &stage),
            watch: None,
            preserve: Some(&guard),
            dry_run_assumed_removed: &[],
            batch_order_note: None,
        };
        store::read(self.store, |r| guard.stored(&run, r, false))?;
        let p = run.plan(id)?;
        if let Some(e) = p.gate.error() {
            return Err(e.with_hint("Resolve these blockers and preview again. For a checked-out branch, archive its worktree first"));
        }
        if p.is_zero_deletion
            || p.already_gone
            || p.stale_entry
            || !p.contained.joining.is_empty()
            || p.access.handoff.is_some()
            || p.preview_plan.mode != stage.mode
        {
            return Err(refused(
                "requires one verified live object with direct authority or a scoped terminal grant",
            ));
        }
        let evidence = history::observe(&run, &p)?;
        let mut target = p.canonical_target.clone();
        target.git_shas.push(CanonicalGitSha {
            kind: "local-preservation".into(),
            name: p.machine_id.clone(),
            value: serde_json::to_string(&(guard.generation, worker, &evidence, &ports.env.db_dir))
                .map_err(changed)?,
        });
        let fp = policy::compute_plan_fingerprint(
            &PlanFingerprintInput {
                command: "preserve-local",
                effective_policy: report.effective_policy,
                overrides: &[],
                targets: vec![target],
            },
            ports.digest,
        );
        if let Some((_, grant)) = &guard.grant {
            policy::verify_expected_plan(&grant.fingerprint, &fp)?;
        }
        if evidence.protected {
            let parent = self.ports.fs.realpath(&ports.env.db_dir).map_err(changed)?;
            if parent.to_str().is_none()
                || parent.starts_with(&evidence.cwd)
                || p.preview_plan
                    .git
                    .as_ref()
                    .is_some_and(|g| parent.starts_with(&g.common_dir))
            {
                return Err(refused(
                    "recovery storage must be outside the target checkout and Git directory",
                ));
            }
        }
        let bundle = evidence.protected.then(|| {
            ports
                .env
                .db_dir
                .join("preserved")
                .join(format!("{id}-{}.bundle", fp.trim_start_matches("sha256:")))
        });
        let mut receipt = json!({"evidence":evidence,"bundle":bundle,"worker":worker,
            "retention":if evidence.protected {"protected"}else{"normal"},
            "next": if evidence.protected {"Keep an off-machine copy of unique work. This bundle protects only local recovery"}else{"Use normal retention"},
            "restore":format!("brot object restore {id}")});
        guard
            .bound
            .set(Bound {
                evidence,
                bundle,
                fingerprint: fp.clone(),
            })
            .map_err(|_| changed("duplicate binding"))?;
        report.plan_fingerprint = Some(fp.clone());
        let mut result = if req.dry_run {
            CleanResult::new(
                id,
                "planned",
                report.effective_policy,
                p.view.risk_class,
                Some(p.view),
                None,
            )
        } else {
            if !req.yes {
                return Err(usage(
                    "preview with --dry-run, then supply --yes --expect-plan",
                ));
            }
            policy::verify_expected_plan(
                req.expect_plan
                    .ok_or_else(|| usage("--expect-plan from --dry-run is required"))?,
                &fp,
            )?;
            if delegate.is_some() {
                let grant = Grant {
                    worker: worker.ok_or_else(|| scope::outside(id))?.to_string(),
                    fingerprint: fp,
                    expires: self.clock.now().as_second() + 900,
                };
                let raw = serde_json::to_string(&grant).map_err(changed)?;
                store::write(self.store, |tx| {
                    guard.stored(&run, tx, false)?;
                    tx.meta_set(&grant_key(id), &raw)?;
                    Ok(())
                })?;
                receipt["expires_unix_seconds"] = json!(grant.expires);
                CleanResult::new(
                    id,
                    "delegated",
                    report.effective_policy,
                    p.view.risk_class,
                    Some(p.view),
                    None,
                )
            } else {
                let mut execute = stage;
                execute.dry_run = false;
                let exec = Run {
                    req: &execute,
                    ..run
                };
                exec.execute_plan_bound(id, p, false, &fp)?
            }
        };
        receipt["verified"] = json!(matches!(result.outcome.as_str(), "quarantined" | "cleaned"));
        result.preservation = Some(receipt);
        report.objects.push(result);
        Ok(report)
    }
}
