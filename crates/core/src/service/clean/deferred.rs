//! A deferred pair uses the targeted clean planner, including policy,
//! override gates, claims, re-verification and the ordinary recovery ledger.
//! The branch's post-archive footprint is projected for comparison only.
//! No executable plan is ever created by clearing a checked-out refusal.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::pipeline::{self, Planned, Run};
use super::{CleanRequest, Services};
use crate::clean::policy::{self, CanonicalTarget, PlanFingerprintInput};
use crate::clean::{Effect, EndOfLifeProof, RefusalKey, RiskClass, TypeCheck};
use crate::config::{Config, DeleteMode};
use crate::context::Caller;
use crate::model::{Liveness, ObjectId, Status};
use crate::service::watch::{Directory, Runner, WatchHost, changed};
use crate::service::{require_object, scope};
use crate::store::{self, StoreRead};
use crate::{BrotError, ErrorCode};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Target {
    id: String,
    lifetime: i64,
    revision: i64,
    owners: Vec<i64>,
}

impl Target {
    fn read(r: &dyn StoreRead, id: ObjectId, kind: &str) -> Result<Self, BrotError> {
        let row = require_object(r, id)?;
        let fields: Value = serde_json::from_str(&row.locator_json).map_err(changed)?;
        if row.type_key != kind
            || fields.get("remote").is_some()
            || row.needs_validation
            || !row.is_live_locator()
        {
            return Err(changed(format!(
                "{id} must be a live validated local {kind}"
            )));
        }
        let owners = scope::object_owners(r, id)?
            .into_iter()
            .map(|s| s.0)
            .collect();
        Ok(Self {
            id: id.to_string(),
            lifetime: row.lifetime,
            revision: row.revision,
            owners,
        })
    }

    fn id(&self) -> Result<ObjectId, BrotError> {
        self.id.parse().map_err(changed)
    }
}

/// Immutable preview. Identical Git content at a different location, or a
/// later generation of the same registration, is not the approved target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::service) struct Pair {
    worktree: Target,
    branch: Target,
    pub(in crate::service) directory: Directory,
    common: Directory,
    admin: Directory,
    origin: Directory,
    config: Option<PathBuf>,
    branch_ref: String,
    tip: String,
    archive_plan: String,
    branch_plan: String,
    effects: Value,
    machine: String,
}

fn request<'a>(
    runner: &'a Runner<'_>,
    config: &'a Config,
    cwd: &'a Path,
    ids: &'a [ObjectId],
    mode: DeleteMode,
) -> CleanRequest<'a> {
    CleanRequest {
        ids,
        mode: Some(mode),
        dry_run: true,
        force: false,
        force_agent: false,
        overrides: &[],
        reason: None,
        yes: true,
        expect_plan: None,
        fail_fast: true,
        no_input: true,
        stdin_tty: false,
        config,
        confirm: &|_| Ok(false),
        forge: runner.forge,
        liveness: runner.live,
        caller_cwd: Some(cwd),
        from_sweep: false,
        sweep_plan_fingerprint: None,
        expected_sweep_target: None,
        human_tty_session_target: false,
    }
}

fn run<'r, 'a>(
    svc: &'r Services<'a>,
    runner: &'r Runner<'_>,
    caller: &'r Caller,
    req: &'r CleanRequest<'r>,
) -> Run<'r, 'a> {
    Run {
        svc,
        caller,
        req,
        ports: runner.clean,
        flags: pipeline::flags(caller, req),
        dry_run_assumed_removed: &[],
        batch_order_note: None,
        watch: None,
    }
}

fn fingerprint(target: &CanonicalTarget, runner: &Runner<'_>) -> String {
    policy::compute_plan_fingerprint(
        &PlanFingerprintInput {
            command: "object-clean",
            effective_policy: target.effective_policy,
            overrides: &[],
            targets: vec![target.clone()],
        },
        runner.clean.digest,
    )
}

fn acceptable(p: &Planned) -> Result<(), BrotError> {
    if let Some(e) = p.gate.error() {
        return Err(e);
    }
    if !p.contained.joining.is_empty()
        || p.stale_entry
        || p.already_gone
        || p.is_zero_deletion
        || p.canonical_target.risk_class != RiskClass::Low
        || p.access.handoff.is_some()
    {
        return Err(changed(
            "deferred cleanup requires a low-risk, single-owner-scope live plan without overrides or additional targets",
        ));
    }
    if !p.view.ignored.is_empty()
        || p.ignored_loss
            .as_ref()
            .is_some_and(|loss| loss.status != "clean" || loss.allowlisted_verified != 0)
    {
        return Err(changed(
            "ignored files or incomplete ignored-file checks prevent deferred archive",
        ));
    }
    Ok(())
}

fn merge(target: &CanonicalTarget, tip: &str) -> Result<(), BrotError> {
    if target.git_shas.iter().any(|s| {
        (s.kind == "tip" && s.value == tip)
            || (s.kind == "pr-head" && s.value == format!("{tip}:{tip}"))
    }) {
        Ok(())
    } else {
        Err(changed("no exact merged-tip proof"))
    }
}

impl Pair {
    pub(in crate::service) fn preview(
        svc: &Services<'_>,
        runner: &Runner<'_>,
        caller: &Caller,
        ids: [ObjectId; 2],
        cwd: &Path,
        explicit: Option<&Path>,
    ) -> Result<Self, BrotError> {
        let [wt, br] = ids;
        let (worktree, branch, machine) = store::read(svc.store, |r| {
            Ok((
                Target::read(r, wt, "worktree")?,
                Target::read(r, br, "branch")?,
                r.machine_id()?,
            ))
        })?;
        let origin = Directory::bind(svc.ports.fs, cwd)?;
        let config = (runner.load_config)(explicit, Some(cwd))?;
        let wt_req = request(runner, &config, cwd, &ids[..1], DeleteMode::Archive);
        let p = run(svc, runner, caller, &wt_req).plan(wt)?;
        acceptable(&p)?;
        let Some((path, common_dir, branch_ref, tip)) =
            p.preview_plan.effects.iter().find_map(|e| match e {
                Effect::GitWorktreeArchive {
                    path,
                    common_dir,
                    branch: Some(name),
                    head: Some(tip),
                    ..
                } => Some((path, common_dir, name, tip)),
                _ => None,
            })
        else {
            return Err(changed("expected an attached linked worktree archive"));
        };
        let directory = Directory::bind(svc.ports.fs, path)?;
        if cwd.starts_with(path) {
            return Err(BrotError::new(
                ErrorCode::DenyList,
                "K305: run from outside the target worktree",
            ));
        }
        let common = Directory::bind(svc.ports.fs, common_dir)?;
        let admin = Directory::bind(svc.ports.fs, &svc.ports.git.git_dir(path).map_err(changed)?)?;
        merge(&p.canonical_target, tip)?;
        let br_req = request(runner, &config, cwd, &ids[1..], DeleteMode::BackupRef);
        let (report, mut projected) = run(svc, runner, caller, &br_req).inspect_for_dry_run(br)?;
        // Require exactly this checkout as the sole refusal, with no
        // validation, ownership, blocker or other pre-gate failures.
        if !matches!(projected.pre_gate_refusals.as_slice(),[r] if r.key==Some(RefusalKey::CheckedOut))
            || !matches!(projected.refusals.as_slice(),[r] if r.key==RefusalKey::CheckedOut && r.evidence==[path.display().to_string()])
            || projected.handoff.is_some()
        {
            return Err(report.error.unwrap_or_else(|| {
                changed("branch must be checked out only in the specified worktree")
            }));
        }
        if !matches!(projected.effects.as_slice(),[e] if e.fields["ref"]==*branch_ref &&
            e.fields["sha"]==*tip && e.fields["common_dir"]==common_dir.display().to_string() &&
            e.fields["backup_ref"].is_string())
        {
            return Err(changed(
                "local branch, common Git directory or tip does not match this worktree",
            ));
        }
        merge(&projected, tip)?;
        projected.pre_gate_refusals.clear();
        projected.refusals.clear();
        projected.risk_class = RiskClass::Low;
        projected.outcome_kind = "clean".into();
        Ok(Self {
            worktree,
            branch,
            directory,
            common,
            admin,
            origin,
            config: config.sources.explicit,
            branch_ref: branch_ref.clone(),
            tip: tip.clone(),
            machine,
            archive_plan: fingerprint(&p.canonical_target, runner),
            branch_plan: fingerprint(&projected, runner),
            effects: json!([p.view.effects, projected.effects]),
        })
    }

    pub(in crate::service) fn busy(&self, r: &dyn StoreRead) -> Result<Option<String>, BrotError> {
        let mut owners = scope::object_owners(r, self.worktree.id()?)?;
        owners.extend(scope::object_owners(r, self.branch.id()?)?);
        let users = scope::verified_successors(r, owners)?;
        for s in r.sessions()? {
            if s.liveness != Liveness::Ended
                && (users.contains(&s.id)
                    || s.start_cwd
                        .as_ref()
                        .is_some_and(|cwd| Path::new(cwd).starts_with(&self.directory.path)))
            {
                return Ok(Some(format!("{} has not explicitly ended", s.id)));
            }
        }
        Ok(None)
    }

    pub(in crate::service) fn deliver(
        &self,
        svc: &Services<'_>,
        runner: &Runner<'_>,
        caller: &Caller,
        expires: jiff::Timestamp,
    ) -> Result<Value, BrotError> {
        let ids = [self.worktree.id()?, self.branch.id()?];
        let current = Self::preview(
            svc,
            runner,
            caller,
            ids,
            &self.origin.path,
            self.config.as_deref(),
        )?;
        if current != *self {
            return Err(changed(
                "cleanup plan, identity, tip or ownership drifted since approval",
            ));
        }
        let config = (runner.load_config)(self.config.as_deref(), Some(&self.origin.path))?;
        let guard = Guard {
            pair: self,
            host: runner.host.ok_or_else(|| changed("missing use probe"))?,
            expires,
        };
        let mut results = Vec::new();
        for (i, (mode, expected)) in [
            (DeleteMode::Archive, &self.archive_plan),
            (DeleteMode::BackupRef, &self.branch_plan),
        ]
        .into_iter()
        .enumerate()
        {
            let id = ids[i];
            guard.check(svc, id)?;
            let mut req = request(runner, &config, &self.origin.path, &ids[i..=i], mode);
            req.expect_plan = Some(expected);
            // The real branch must now pass every check, including checked-out.
            let p = run(svc, runner, caller, &req).plan(id)?;
            acceptable(&p)?;
            policy::verify_expected_plan(expected, &fingerprint(&p.canonical_target, runner))?;
            req.dry_run = false;
            let mut exec = run(svc, runner, caller, &req);
            exec.watch = Some(&guard);
            let result = exec.execute_plan_bound(id, p, false, expected)?;
            if let Some(e) = result.error {
                return Err(e);
            }
            let expected_outcome = if i == 0 { "quarantined" } else { "cleaned" };
            if result.outcome != expected_outcome {
                return Err(changed(format!(
                    "{id} returned {}, expected {expected_outcome}",
                    result.outcome
                )));
            }
            results.push(json!({"id":id,"outcome":result.outcome,"plan_fingerprint":expected}));
        }
        Ok(json!({"clean":results}))
    }
}

pub(super) struct Guard<'a> {
    pair: &'a Pair,
    host: &'a dyn WatchHost,
    expires: jiff::Timestamp,
}

impl Guard<'_> {
    pub(super) fn stored(&self, r: &dyn StoreRead, id: ObjectId) -> Result<(), BrotError> {
        if let Some(reason) = self.pair.busy(r)? {
            return Err(changed(reason));
        }
        let wt = self.pair.worktree.id()?;
        if id != wt && require_object(r, wt)?.status != Status::Quarantined {
            return Err(changed("worktree archive is not held"));
        }
        Ok(())
    }

    pub(super) fn check(&self, svc: &Services<'_>, id: ObjectId) -> Result<(), BrotError> {
        let p = self.pair;
        let fs = svc.ports.fs;
        if svc.clock.now() >= self.expires {
            return Err(changed("deadline passed before cleanup"));
        }
        if Directory::bind(fs, &p.common.path)? != p.common {
            return Err(changed("repository identity changed"));
        }
        if id == p.worktree.id()? {
            if Directory::bind(fs, &p.admin.path)? != p.admin {
                return Err(changed("worktree registration changed"));
            }
            if let Some(reason) = p.directory.check(fs, self.host)? {
                return Err(changed(reason));
            }
        } else if fs.lstat(&p.directory.path).map_err(changed)?.is_some() {
            return Err(changed("worktree path still occupied"));
        }
        store::read(svc.store, |r| self.stored(r, id))
    }

    pub(super) fn proof(&self, check: &TypeCheck) -> Result<(), BrotError> {
        let exact = match &check.proof {
            Some(EndOfLifeProof::LocalAncestor { tip_sha, .. }) => tip_sha == &self.pair.tip,
            Some(EndOfLifeProof::MergedPr {
                tip_sha,
                head_ref_oid,
                exact_sha_match: true,
                ..
            }) => tip_sha == &self.pair.tip && tip_sha == head_ref_oid,
            _ => false,
        };
        if !exact || check.rate_limited || check.forge_unknown.is_some() {
            return Err(changed("merged tip no longer verified"));
        }
        Ok(())
    }
}
