//! A deferred pair uses the targeted clean planner, including policy,
//! override gates, claims, re-verification and the ordinary recovery ledger.
//! The branch's post-archive footprint is projected for comparison only.
//! No executable plan is ever created by clearing a checked-out refusal.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::pipeline::{self, Planned, Run};
use super::{CleanRequest, Services};
use crate::clean::overrides::{self, OverrideFlags};
use crate::clean::policy::{self, CanonicalTarget, PlanFingerprintInput};
use crate::clean::{Effect, EndOfLifeProof, RefusalKey, RiskClass, TypeCheck};
use crate::config::{Config, DeleteMode};
use crate::context::Caller;
use crate::model::{ObjectId, SessionId, Status};
use crate::service::watch::usage::{Footprint, Sessions};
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
    branch: Option<Target>,
    exception: Option<Exception>,
    objections: Value,
    // The plan note caps its examples. When any link points outside the
    // tree, review needs every path and exact target of the hashed plan.
    links: Vec<Value>,
    pub(in crate::service) directory: Directory,
    common: Directory,
    admin: Directory,
    origin: Directory,
    config: Option<PathBuf>,
    branch_ref: String,
    tip: String,
    archive_plan: String,
    branch_plan: Option<String>,
    effects: Value,
    machine: String,
}

/// Consent was validated in the original context. The runner never claims a TTY.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(in crate::service) struct Exception {
    key: String,
    reason: String,
    agent: bool,
}

impl Exception {
    pub(in crate::service) fn authorize(
        flags: &OverrideFlags<'_>,
    ) -> Result<Option<Self>, BrotError> {
        overrides::validate(flags)?;
        if !flags.forced() && flags.reason.is_none() {
            return Ok(None);
        }
        if flags.overrides != [RefusalKey::EscapingSymlink]
            || flags.reason.is_none_or(|r| r.trim().is_empty())
            || flags.force_agent == flags.human
        {
            return Err(crate::service::usage(
                "watch accepts only BROT506:escaping-symlink with the caller's force flag and a nonempty --reason",
            ));
        }
        Ok(Some(Self {
            key: RefusalKey::EscapingSymlink.to_string(),
            agent: flags.force_agent,
            reason: flags.reason.unwrap_or_default().to_owned(),
        }))
    }
    fn apply<'a>(&'a self, req: &mut CleanRequest<'a>) {
        req.overrides = &[RefusalKey::EscapingSymlink];
        req.force_agent = self.agent;
        req.force = !self.agent;
        req.reason = Some(&self.reason);
    }
}

pub(in crate::service) struct Review<'a> {
    pub ids: &'a [ObjectId],
    pub cwd: &'a Path,
    pub config: Option<&'a Path>,
    pub exception: Option<Exception>,
    pub check: bool,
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
        preserve: None,
    }
}

fn fingerprint(target: &CanonicalTarget, runner: &Runner<'_>, overrides: &[RefusalKey]) -> String {
    policy::compute_plan_fingerprint(
        &PlanFingerprintInput {
            command: "object-clean",
            effective_policy: target.effective_policy,
            overrides,
            targets: vec![target.clone()],
        },
        runner.clean.digest,
    )
}

fn acceptable(p: &Planned, check: bool) -> Result<(), BrotError> {
    let scoped = !p.canonical_target.refusals.is_empty()
        && p.canonical_target
            .refusals
            .iter()
            .all(|r| r.key == RefusalKey::EscapingSymlink);
    // The retired link override matches nothing, and command lines that still
    // pass it must keep working.
    if p.gate
        .unused
        .iter()
        .any(|k| *k != RefusalKey::EscapingSymlink)
    {
        return Err(changed(
            "the override has no matching evidence in this worktree",
        ));
    }
    if let Some(e) = p.gate.error()
        && (check || !scoped)
    {
        let hint = if scoped {
            "inspect all link paths and targets with --dry-run --no-check-on-create before using --override BROT506:escaping-symlink with --reason and the appropriate force flag"
        } else {
            "resolve the refusal before scheduling cleanup"
        };
        return Err(e.with_hint(hint));
    }
    if !p.contained.joining.is_empty()
        || p.stale_entry
        || p.already_gone
        || p.is_zero_deletion
        || !(p.canonical_target.risk_class == RiskClass::Low
            || (scoped && p.canonical_target.risk_class == RiskClass::SoftRisk))
        || p.access.handoff.is_some()
    {
        return Err(changed(
            "deferred cleanup requires a live, scoped plan without additional targets or unapproved risks",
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
        review: Review<'_>,
    ) -> Result<Self, BrotError> {
        let Review {
            ids,
            cwd,
            config: explicit,
            exception,
            check,
        } = review;
        let [wt, rest @ ..] = ids else {
            return Err(changed("missing worktree"));
        };
        let wt = *wt;
        if rest.len() > 1 {
            return Err(crate::service::usage(
                "supply one worktree and at most one local branch",
            ));
        }
        let br = rest.first().copied();
        let (worktree, branch, machine) = store::read(svc.store, |r| {
            Ok((
                Target::read(r, wt, "worktree")?,
                br.map(|id| Target::read(r, id, "branch")).transpose()?,
                r.machine_id()?,
            ))
        })?;
        let origin = Directory::bind(svc.ports.fs, cwd)?;
        let config = (runner.load_config)(explicit, Some(cwd))?;
        let mut wt_req = request(runner, &config, cwd, &ids[..1], DeleteMode::Archive);
        if let Some(e) = &exception {
            e.apply(&mut wt_req);
        }
        let p = run(svc, runner, caller, &wt_req).plan(wt)?;
        acceptable(&p, check)?;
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
        if origin.path.starts_with(&directory.path) {
            return Err(BrotError::new(
                ErrorCode::DenyList,
                "K305: run from outside the target worktree",
            ));
        }
        let common = Directory::bind(svc.ports.fs, common_dir)?;
        let admin = Directory::bind(svc.ports.fs, &svc.ports.git.git_dir(path).map_err(changed)?)?;
        merge(&p.canonical_target, tip)?;
        let mut effects = vec![json!(p.view.effects)];
        let branch_plan = if let Some(br) = br {
            let br_req = request(runner, &config, cwd, &ids[1..], DeleteMode::BackupRef);
            let (report, mut projected) =
                run(svc, runner, caller, &br_req).inspect_for_dry_run(br)?;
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
            effects.push(json!(projected.effects));
            Some(fingerprint(&projected, runner, &[]))
        } else {
            None
        };
        let links = if p.sanity.escaping_symlinks.is_empty() {
            Vec::new()
        } else {
            let entries: Vec<_> = p
                .canonical_target
                .manifests
                .iter()
                .flat_map(|m| &m.entries)
                .filter(|e| e.kind == "symlink")
                .map(|e| json!(e))
                .collect();
            if entries.is_empty() || entries.iter().any(|e| e["link_target_hex"].is_null()) {
                return Err(changed("incomplete symlink evidence"));
            }
            entries
        };
        let archive_plan = fingerprint(&p.canonical_target, runner, wt_req.overrides);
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
            archive_plan,
            branch_plan,
            objections: json!(p.canonical_target.refusals),
            links,
            exception,
            effects: json!(effects),
        })
    }

    pub(in crate::service) fn footprint(
        &self,
        session: Option<SessionId>,
    ) -> Result<Footprint<'_>, BrotError> {
        Ok(Footprint {
            directory: &self.directory,
            admin: Some(&self.admin),
            objects: self.ids()?,
            session,
        })
    }

    pub(in crate::service) fn targets(&self) -> Vec<String> {
        std::iter::once(&self.worktree)
            .chain(self.branch.iter())
            .map(|t| t.id.clone())
            .collect()
    }

    fn ids(&self) -> Result<Vec<ObjectId>, BrotError> {
        std::iter::once(&self.worktree)
            .chain(self.branch.iter())
            .map(Target::id)
            .collect()
    }

    pub(in crate::service) fn inspect(
        &self,
        svc: &Services<'_>,
        runner: &Runner<'_>,
        caller: &Caller,
    ) -> Result<Self, BrotError> {
        let current = Self::preview(
            svc,
            runner,
            caller,
            Review {
                ids: &self.ids()?,
                cwd: &self.origin.path,
                config: self.config.as_deref(),
                exception: self.exception.clone(),
                check: true,
            },
        )?;
        if current.machine != self.machine
            || current.worktree.lifetime != self.worktree.lifetime
            || current.branch.as_ref().map(|t| t.lifetime)
                != self.branch.as_ref().map(|t| t.lifetime)
            || current.directory != self.directory
            || current.admin != self.admin
            || current.common != self.common
            || current.origin != self.origin
        {
            return Err(changed("target identity changed. Create a new watch"));
        }
        Ok(current)
    }

    pub(in crate::service) fn revalidate(
        &self,
        svc: &Services<'_>,
        runner: &Runner<'_>,
        caller: &Caller,
    ) -> Result<(), BrotError> {
        let current = self.inspect(svc, runner, caller)?;
        if current != *self {
            return Err(changed(
                "cleanup plan, identity, tip or ownership drifted since approval",
            ));
        }
        Ok(())
    }

    pub(in crate::service) fn deliver(
        &self,
        svc: &Services<'_>,
        runner: &Runner<'_>,
        caller: &Caller,
        expires: jiff::Timestamp,
        (watch_id, session): (&str, Option<SessionId>),
        mut record: impl FnMut(Value) -> Result<(), BrotError>,
    ) -> Result<(), BrotError> {
        self.revalidate(svc, runner, caller)?;
        let ids = self.ids()?;
        let guard = Guard {
            pair: self,
            watch_id,
            session,
            snapshot: std::cell::RefCell::default(),
            host: runner.host.ok_or_else(|| changed("missing use probe"))?,
            expires,
        };
        for (i, &id) in ids.iter().enumerate() {
            let (mode, expected) = if i == 0 {
                (DeleteMode::Archive, &self.archive_plan)
            } else {
                (
                    DeleteMode::BackupRef,
                    self.branch_plan
                        .as_ref()
                        .ok_or_else(|| changed("branch approval missing"))?,
                )
            };
            guard.check(svc, id, false)?;
            let config = (runner.load_config)(self.config.as_deref(), Some(&self.origin.path))?;
            let mut req = request(runner, &config, &self.origin.path, &ids[i..=i], mode);
            if i == 0
                && let Some(e) = &self.exception
            {
                e.apply(&mut req);
            }
            req.expect_plan = Some(expected);
            // The real branch must now pass every check, including checked-out.
            let p = run(svc, runner, caller, &req).plan(id)?;
            acceptable(&p, true)?;
            policy::verify_expected_plan(
                expected,
                &fingerprint(&p.canonical_target, runner, req.overrides),
            )?;
            req.dry_run = false;
            let mut exec = run(svc, runner, caller, &req);
            exec.watch = Some(&guard);
            let result =
                exec.execute_plan_bound(id, p, false, expected, super::CleanDisplay::default())?;
            let expected_outcome = if i == 0 { "quarantined" } else { "cleaned" };
            // A signal after finish_tx can accompany a committed effect.
            if result.outcome == expected_outcome {
                record(json!({"id":id,"outcome":result.outcome,"plan_fingerprint":expected}))?;
            }
            if let Some(e) = result.error {
                return Err(e);
            }
            if result.outcome != expected_outcome {
                return Err(changed(format!(
                    "{id} returned {}, expected {expected_outcome}",
                    result.outcome
                )));
            }
        }
        Ok(())
    }
}

pub(super) struct Guard<'a> {
    pair: &'a Pair,
    pub(super) watch_id: &'a str,
    session: Option<SessionId>,
    snapshot: std::cell::RefCell<Option<Sessions>>,
    host: &'a dyn WatchHost,
    expires: jiff::Timestamp,
}

impl Guard<'_> {
    pub(super) fn stored(
        &self,
        r: &dyn StoreRead,
        id: ObjectId,
        claimed: bool,
    ) -> Result<(), BrotError> {
        if Some(&self.pair.footprint(self.session)?.read(r)?) != self.snapshot.borrow().as_ref() {
            return Err(changed("session use changed since final check"));
        }
        let wt = self.pair.worktree.id()?;
        if r.machine_id()? != self.pair.machine {
            return Err(changed("watch belongs to another machine"));
        }
        // The ordinary cleanup claim changes the ledger to Cleaning and
        // increments exactly one object revision. No other drift is allowed.
        let verify = |target: &Target, kind: &str| -> Result<(), BrotError> {
            let mut expected = target.clone();
            let object = target.id()?;
            if claimed && object == id {
                if require_object(r, id)?.status != Status::Cleaning || r.claim(id)?.is_none() {
                    return Err(changed("native claim is missing"));
                }
                expected.revision = expected
                    .revision
                    .checked_add(1)
                    .ok_or_else(|| changed("revision overflow"))?;
            }
            if Target::read(r, object, kind)? != expected {
                return Err(changed(format!("{object} ownership or revision changed")));
            }
            Ok(())
        };
        if let Some(b) = &self.pair.branch {
            verify(b, "branch")?;
        }
        if id == wt {
            verify(&self.pair.worktree, "worktree")?;
        }
        if id != wt && require_object(r, wt)?.status != Status::Quarantined {
            return Err(changed("worktree archive is not held"));
        }
        Ok(())
    }

    pub(super) fn check(
        &self,
        svc: &Services<'_>,
        id: ObjectId,
        claimed: bool,
    ) -> Result<(), BrotError> {
        let p = self.pair;
        let fs = svc.ports.fs;
        if svc.clock.now() >= self.expires {
            return Err(changed("deadline passed before cleanup"));
        }
        if Directory::bind(fs, &p.common.path)? != p.common {
            return Err(changed("repository identity changed"));
        }
        let footprint = p.footprint(self.session)?;
        let snapshot = if id == p.worktree.id()? {
            let (snapshot, observation) = footprint.check(svc, self.host)?;
            if let Some(reason) = observation.reason {
                return Err(changed(reason));
            }
            snapshot
        } else {
            if fs.lstat(&p.directory.path).map_err(changed)?.is_some()
                || fs.lstat(&p.admin.path).map_err(changed)?.is_some()
            {
                return Err(changed("worktree or private Git path still occupied"));
            }
            let snapshot = store::read(svc.store, |r| footprint.read(r))?;
            if !footprint.session_users(fs, &snapshot)?.is_empty() {
                return Err(changed("worktree session active again"));
            }
            snapshot
        };
        self.snapshot.replace(Some(snapshot));
        store::read(svc.store, |r| self.stored(r, id, claimed))?;
        self.deadline(svc)
    }

    pub(super) fn deadline(&self, svc: &Services<'_>) -> Result<(), BrotError> {
        if svc.clock.now() >= self.expires {
            return Err(changed("deadline passed before cleanup"));
        }
        Ok(())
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
