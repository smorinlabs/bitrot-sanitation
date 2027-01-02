//! `brot object clean` and `brot object restore` (design §9.1, §9.5).
//! Lane D owns `object_clean`; lane B owns `object_restore`'s body.
//!
//! `object_clean` runs every object through the pipeline on its own
//! ([`pipeline`]), with the step-10 host in [`host`].

mod access;
pub(super) mod deferred;
mod host;
mod pipeline;
mod preserve;
#[cfg(test)]
mod tests;

pub(super) use pipeline::stage1;

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::Services;
use crate::clean::git::nested::batch_worktree_order;
use crate::clean::ignored::IgnoredLossReport;
use crate::clean::plan_view::PlanView;
use crate::clean::policy::{self, CanonicalTarget, PlanFingerprintInput};
use crate::clean::{AreaKind, PreGateRefusal, RefusalKey, RiskClass};
use crate::config::{CleanPolicy, Config, DeleteMode};
use crate::context::Caller;
use crate::error::{BrotError, ErrorCode, ErrorDetails};
use crate::model::{ObjectId, QuarantineItemId, Source, Status};
use crate::ports::{CleanPorts, ForgePort, LivenessPort};
use crate::store;

/// One `object clean` command line (design §9, §12.1a).
#[derive(Clone, Copy)]
pub struct CleanRequest<'a> {
    /// The objects, in command-line order.
    pub ids: &'a [ObjectId],
    /// `--mode`.
    pub mode: Option<DeleteMode>,
    /// `--dry-run`.
    pub dry_run: bool,
    /// `--force` (a human at a TTY).
    pub force: bool,
    /// `--force-agent`.
    pub force_agent: bool,
    /// Every `--override <key>`.
    pub overrides: &'a [RefusalKey],
    /// `--reason`.
    pub reason: Option<&'a str>,
    /// `--yes`.
    pub yes: bool,
    /// `--expect-plan <fp>`: canonical `plan_fingerprint` from `--dry-run`
    /// required by `Q3.B` for non-TTY confirmation policies and plan-drift
    /// verification (`BROT509` on mismatch).
    pub expect_plan: Option<&'a str>,
    /// `--fail-fast`.
    pub fail_fast: bool,
    /// `--no-input`.
    pub no_input: bool,
    /// Whether stdin is a terminal.
    pub stdin_tty: bool,
    /// The effective configuration.
    pub config: &'a Config,
    /// Stage 9: show the plan on stderr and read a yes or no; `Ok(false)`
    /// for a declined or empty answer.
    pub confirm: &'a dyn Fn(&str) -> Result<bool, BrotError>,
    /// Blocker evaluation in step 2c (the only network use of stage 2).
    pub forge: &'a dyn ForgePort,
    /// Session liveness, step 2f.
    pub liveness: &'a dyn LivenessPort,
    /// Caller's current working directory; any target equal to or containing
    /// `caller_cwd` is refused as hard-stop `BROT505` (`P36` Q2).
    pub caller_cwd: Option<&'a Path>,
    /// True when invoked from `brot sweep`, enforcing `B1` gitignored worktree
    /// checks and Q2 local-merge GitHub open-PR / `creation_sha` checks even on
    /// validated objects and on Step 10b re-verification (`P36`).
    pub from_sweep: bool,
    /// Sweep-level canonical `plan_fingerprint` forwarded by `brot sweep` so
    /// `action_log.detail["plan_fingerprint"]` records the approved sweep plan.
    pub sweep_plan_fingerprint: Option<&'a str>,
    /// Per-target canonical footprint approved when `brot sweep` computed and
    /// verified `plan_fingerprint`; `object_clean` compares its freshly planned
    /// target against this before Stage 10 claiming and refuses `BROT509` on
    /// mid-sweep drift (`Q3.B`).
    pub expected_sweep_target: Option<&'a crate::clean::policy::CanonicalTarget>,
    /// True when a human at a TTY targeted an explicit `--session <id>` in
    /// `brot sweep`, granting disposal authority over that session's verified
    /// continuations alongside non-live owners (`P36` Q3).
    pub human_tty_session_target: bool,
}

/// Answers to the human object-clean prompt. Details never grant consent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanAnswer {
    /// A complete affirmative line.
    Yes,
    /// Decline, empty, incomplete or unrecognized input.
    No,
    /// Inspect the same staged plans and ask again.
    Details,
}

/// Read one answer to an interactive object clean prompt.
pub type CleanReader<'a> = dyn Fn(&str) -> Result<CleanAnswer, BrotError> + 'a;

/// Presentation only. Other callers keep their ordinary yes/no callback.
#[derive(Clone, Copy, Default)]
pub struct CleanDisplay<'a> {
    /// Start with the full plan.
    pub details: bool,
    /// Check a proposed heading against the terminal's display width.
    pub fits: Option<&'a dyn Fn(&str) -> bool>,
    /// Installed only for interactive human table output.
    pub ask: Option<&'a CleanReader<'a>>,
}

impl CleanDisplay<'_> {
    fn confirm(
        self,
        req: &CleanRequest<'_>,
        render: impl Fn(bool) -> String,
    ) -> Result<bool, BrotError> {
        let Some(ask) = self.ask else {
            return (req.confirm)(&render(self.details));
        };
        let mut text = render(self.details);
        loop {
            match ask(&text)? {
                CleanAnswer::Yes => return Ok(true),
                CleanAnswer::No => return Ok(false),
                CleanAnswer::Details => {
                    text = render(true);
                    text.insert(0, '\n');
                }
            }
        }
    }
}

/// How one object's clean ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CleanResult {
    /// The object.
    pub id: ObjectId,
    /// `cleaned`, `quarantined`, `already-gone`, `planned` (a dry run),
    /// `printed` (a print-only plan), or `refused`.
    pub outcome: String,
    /// Effective cleanup policy in force (`[clean] policy`, P22).
    pub effective_policy: CleanPolicy,
    /// Risk class for this object's clean plan or refusal (`low`, `soft-risk`,
    /// `hard-stop`, P22).
    pub risk_class: RiskClass,
    /// The error code this object exits with, if it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
    /// The message that goes with it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Structured diagnostic details when the failure carries them (P25).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<ErrorDetails>,
    /// All pre-gate refusals collected across Stages 1–6, B1, and eligibility
    /// during unified `--dry-run` inspection (L2-CLEAN-PLAN).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pre_gate_refusals: Vec<PreGateRefusal>,
    /// Structured `B1` `.env`/ignored-loss report for live worktrees
    /// (L2-CLEAN-PLAN).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignored_loss: Option<IgnoredLossReport>,
    /// The plan, once stage 5 made one and stage 7 decided it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanView>,
    /// Evidence, authorization and recovery for an explicit local archive.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preservation: Option<serde_json::Value>,
    /// Human result built at completion, separate from the approved plan.
    #[serde(skip)]
    pub receipt: Option<Vec<String>>,
    /// The failure itself, for the exit status (R6.3).
    #[serde(skip)]
    pub error: Option<BrotError>,
}

impl CleanResult {
    fn new(
        id: ObjectId,
        outcome: &str,
        effective_policy: CleanPolicy,
        risk_class: RiskClass,
        plan: Option<PlanView>,
        error: Option<BrotError>,
    ) -> Self {
        let ignored_loss = plan.as_ref().and_then(|p| p.ignored_loss.clone());
        Self {
            id,
            preservation: None,
            receipt: None,
            outcome: outcome.to_owned(),
            effective_policy,
            risk_class,
            code: error.as_ref().map(|e| e.code.as_str()),
            message: error.as_ref().map(|e| match &e.hint {
                Some(h) => format!("{} ({h})", e.message),
                None => e.message.clone(),
            }),
            details: error.as_ref().and_then(|e| e.details.as_deref().cloned()),
            pre_gate_refusals: Vec::new(),
            ignored_loss,
            plan,
            error,
        }
    }

    fn refused(id: ObjectId, effective_policy: CleanPolicy, error: BrotError) -> Self {
        let risk = RiskClass::for_error(error.code);
        Self::new(id, "refused", effective_policy, risk, None, Some(error))
    }

    fn refused_with_risk(
        id: ObjectId,
        effective_policy: CleanPolicy,
        risk_class: RiskClass,
        error: BrotError,
    ) -> Self {
        Self::new(
            id,
            "refused",
            effective_policy,
            risk_class,
            None,
            Some(error),
        )
    }
}

/// The result of one `object clean` run.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct CleanReport {
    /// Effective cleanup policy in force (`[clean] policy`, P22).
    pub effective_policy: CleanPolicy,
    /// Canonical SHA-256 fingerprint of the planned target set, effects,
    /// content-hashed filesystem manifests, Git SHAs, ignored-loss report,
    /// policy, refusals, and overrides (ADR-0001 §3.2 item 4, `Q3.B`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_fingerprint: Option<String>,
    /// One entry per object handled, in order.
    pub objects: Vec<CleanResult>,
    /// When a multi-worktree batch was topologically reordered borrowers-first,
    /// the resulting execution order (P25; omitted when unchanged).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reordered: Option<Vec<ObjectId>>,
    /// Unique IDs in batch order, including those never reached. Labels come
    /// from the existing read for worktree ordering, before any changes.
    #[serde(skip)]
    pub batch_targets: Vec<(ObjectId, Option<String>)>,
    /// The command line named more than one object (R6.3).
    #[serde(skip)]
    pub batch: bool,
    /// `--fail-fast`.
    #[serde(skip)]
    pub fail_fast: bool,
}

impl CleanReport {
    /// The failure the command ends with after its results were printed
    /// (R6.3; design §9 head): a signal outranks everything; one object, or
    /// `--fail-fast`, ends with that object's error; several end with the
    /// first failed object's error. `None` when every object succeeded.
    /// The exit status is [`CleanReport::exit_status`]'s when that is set,
    /// otherwise the error's own.
    #[must_use]
    pub fn exit_error(&self) -> Option<BrotError> {
        let failed: Vec<&BrotError> = self
            .objects
            .iter()
            .filter_map(|o| o.error.as_ref())
            .collect();
        if let Some(signal) = failed.iter().find(|e| e.code.is_signal()) {
            return Some((*signal).clone());
        }
        let last = failed.last()?;
        if !self.batch || self.fail_fast {
            return Some((*last).clone());
        }
        failed.first().map(|e| (*e).clone())
    }

    /// The exit status that replaces the error's own: 1 for a batch in
    /// which any object failed (design §9 head: "exits 1 if any failed"),
    /// unless a signal ended it or `--fail-fast` stopped at one object.
    #[must_use]
    pub fn exit_status(&self) -> Option<u8> {
        let failed = || self.objects.iter().filter_map(|o| o.error.as_ref());
        let signalled = failed().any(|e| e.code.is_signal());
        (self.batch && !self.fail_fast && !signalled && failed().next().is_some()).then_some(1)
    }
}

/// The result of `object restore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Restored {
    /// The object.
    pub id: ObjectId,
    /// The quarantine row that was restored (`None` for local-branch `backup-ref` restore).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<QuarantineItemId>,
    /// Where the item (or branch ref) is again.
    pub original_path: String,
    /// The quarantine area it came from (`None` for local-branch `backup-ref` restore).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area: Option<AreaKind>,
    /// The retained git backup ref used to restore a worktree archive or local branch (`P23`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_ref: Option<String>,
}

impl Services<'_> {
    /// The pipeline of design §9.1 for each object, in order. With several
    /// objects it continues past a failed one (R6.3) unless `--fail-fast`;
    /// a signal stops the run. Each object's result is in the report, and
    /// [`CleanReport::exit_error`] gives the exit status.
    ///
    /// # Errors
    /// The flag rules of stage 7 (`BROT201`, `BROT402`), checked before any
    /// object; with one ID, that object's failure when it stopped before
    /// stage 8 (a dry run that reaches stage 8 is reported, refusals and
    /// all).
    pub fn object_clean(
        &self,
        caller: &Caller,
        req: &CleanRequest<'_>,
        ports: &CleanPorts<'_>,
    ) -> Result<CleanReport, BrotError> {
        self.object_clean_with_details(caller, req, ports, false)
    }

    /// Like [`Self::object_clean`], with an optional full confirmation preview.
    /// This display preference never enters the approved plan or its fingerprint.
    ///
    /// # Errors
    /// The same failures as [`Self::object_clean`].
    pub fn object_clean_with_details(
        &self,
        caller: &Caller,
        req: &CleanRequest<'_>,
        ports: &CleanPorts<'_>,
        details: bool,
    ) -> Result<CleanReport, BrotError> {
        self.object_clean_with_display(
            caller,
            req,
            ports,
            CleanDisplay {
                details,
                ..CleanDisplay::default()
            },
        )
    }

    /// Run object clean with a command-specific confirmation display.
    ///
    /// # Errors
    /// The same failures as [`Self::object_clean`].
    pub fn object_clean_with_display(
        &self,
        caller: &Caller,
        req: &CleanRequest<'_>,
        ports: &CleanPorts<'_>,
        display: CleanDisplay<'_>,
    ) -> Result<CleanReport, BrotError> {
        policy::validate_expected_plan_flag(req.expect_plan)?;
        let flags = pipeline::flags(caller, req);
        crate::clean::overrides::validate(&flags)?;
        let policy = req.config.clean.policy;
        let batch = req.ids.len() > 1;
        let mut unique_ids: Vec<ObjectId> = Vec::new();
        for &id in req.ids {
            if !unique_ids.contains(&id) {
                unique_ids.push(id);
            }
        }
        let mut labels = std::collections::BTreeMap::new();
        let ordered_ids = if batch {
            let wt_paths = store::read(self.store, |r| {
                let mut paths = Vec::with_capacity(unique_ids.len());
                for &id in &unique_ids {
                    let wt_path = r.object(id)?.and_then(|row| {
                        if let Some(name) = target_label(&row) {
                            labels.insert(id, name);
                        }
                        if row.type_key != "worktree"
                            || matches!(row.status, Status::Cleaned | Status::Gone)
                        {
                            return None;
                        }
                        let fields: std::collections::BTreeMap<String, String> =
                            serde_json::from_str(&row.locator_json).ok()?;
                        let p = PathBuf::from(fields.get("path")?);
                        p.is_absolute().then_some(p)
                    });
                    paths.push(wt_path);
                }
                Ok(paths)
            })
            .unwrap_or_else(|_| vec![None; unique_ids.len()]);
            let perm = batch_worktree_order(ports.at, self.ports.fs, &wt_paths);
            perm.into_iter().map(|i| unique_ids[i]).collect()
        } else {
            unique_ids.clone()
        };
        let reordered = (ordered_ids != unique_ids).then(|| ordered_ids.clone());
        let batch_order_note = reordered.as_ref().map(|order| {
            let names: Vec<String> = order.iter().map(ToString::to_string).collect();
            format!("batch reordered borrowers-first: {}", names.join(", "))
        });
        let multi_object = ordered_ids.len() > 1;

        let mut report = CleanReport {
            effective_policy: policy,
            batch_targets: if batch {
                ordered_ids
                    .iter()
                    .map(|&id| (id, labels.remove(&id)))
                    .collect()
            } else {
                Vec::new()
            },
            reordered,
            batch,
            fail_fast: req.fail_fast,
            ..CleanReport::default()
        };

        // Unified single-target & multi-target `--dry-run`: always returns
        // `Ok(CleanReport)` with `plan_fingerprint`, ALL pre-gate refusals,
        // and structured `B1` `.env`/ignored-loss JSON.
        if req.dry_run {
            return self.clean_dry_run(
                caller,
                req,
                ports,
                flags,
                &ordered_ids,
                report,
                batch_order_note.as_deref(),
            );
        }

        // Plan-bound execution (`--expect-plan <fp>`): stage ALL targets up
        // front, compute canonical `plan_fingerprint`, and verify BEFORE any
        // object is claimed or mutated (`BROT509` on drift).
        if let Some(expected_fp) = req.expect_plan {
            return self.clean_expect_plan(
                display,
                caller,
                req,
                ports,
                flags,
                &ordered_ids,
                report,
                batch_order_note.as_deref(),
                multi_object,
                expected_fp,
            );
        }

        // Interactive human `confirm-batch` (`Q3.B`: `--on-behalf-of user`
        // `Source::AgentRequested` is NEVER treated as an interactive human).
        let interactive_confirm_batch = policy == CleanPolicy::ConfirmBatch
            && multi_object
            && !req.yes
            && !req.no_input
            && req.stdin_tty
            && caller.source == Source::Human;
        if interactive_confirm_batch {
            return self.clean_confirm_batch(
                display,
                caller,
                req,
                ports,
                flags,
                &ordered_ids,
                report,
                batch_order_note.as_deref(),
            );
        }

        let mut seen = Vec::new();
        for &id in &ordered_ids {
            seen.push(id);
            let run = pipeline::Run {
                watch: None,
                preserve: None,
                svc: self,
                caller,
                req,
                ports,
                flags,
                dry_run_assumed_removed: &[],
                batch_order_note: batch_order_note.as_deref(),
            };
            let result = match run.clean_one(id, multi_object, display) {
                Ok((r, _target)) => r,
                Err(e) if !batch => return Err(e.error),
                Err(e) => CleanResult::refused_with_risk(id, policy, e.risk, e.error),
            };
            let stop = result
                .error
                .as_ref()
                .is_some_and(|e| req.fail_fast || e.code.is_signal());
            report.objects.push(result);
            if stop {
                break;
            }
            if let Some(code) = ports.signals.pending() {
                if let Some(next) = ordered_ids.iter().find(|i| !seen.contains(i)) {
                    report.objects.push(CleanResult::refused(
                        *next,
                        policy,
                        BrotError::new(code, "interrupted; the remaining objects were not cleaned"),
                    ));
                }
                break;
            }
        }
        Ok(report)
    }

    /// Unified single-target & multi-target `--dry-run` (L2-CLEAN-PLAN).
    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper forwarding batch order metadata from object_clean"
    )]
    fn clean_dry_run(
        &self,
        caller: &Caller,
        req: &CleanRequest<'_>,
        ports: &CleanPorts<'_>,
        flags: crate::clean::overrides::OverrideFlags<'_>,
        ordered_ids: &[ObjectId],
        mut report: CleanReport,
        batch_order_note: Option<&str>,
    ) -> Result<CleanReport, BrotError> {
        let policy_cfg = req.config.clean.policy;
        let mut seen = Vec::new();
        let mut dry_run_assumed_removed: Vec<PathBuf> = Vec::new();
        let mut targets: Vec<CanonicalTarget> = Vec::new();
        for &id in ordered_ids {
            seen.push(id);
            let run = pipeline::Run {
                watch: None,
                preserve: None,
                svc: self,
                caller,
                req,
                ports,
                flags,
                dry_run_assumed_removed: &dry_run_assumed_removed,
                batch_order_note,
            };
            let (result, target) = run.inspect_for_dry_run(id)?;
            targets.push(target);
            if result.outcome == "planned"
                && result.error.is_none()
                && let Some(plan) = &result.plan
                && plan.mode != "quarantine"
            {
                for root in &plan.roots {
                    let p = PathBuf::from(root);
                    if !dry_run_assumed_removed.contains(&p) {
                        dry_run_assumed_removed.push(p);
                    }
                }
            }
            let stop = result
                .error
                .as_ref()
                .is_some_and(|e| req.fail_fast || e.code.is_signal());
            report.objects.push(result);
            if stop {
                break;
            }
            if let Some(code) = ports.signals.pending() {
                if let Some(next) = ordered_ids.iter().find(|i| !seen.contains(i)) {
                    report.objects.push(CleanResult::refused(
                        *next,
                        policy_cfg,
                        BrotError::new(code, "interrupted; the remaining objects were not cleaned"),
                    ));
                }
                break;
            }
        }
        let fp = policy::compute_plan_fingerprint(
            &PlanFingerprintInput {
                command: "object-clean",
                effective_policy: policy_cfg,
                overrides: req.overrides,
                targets,
            },
            ports.digest,
        );
        if let Some(expected_fp) = req.expect_plan {
            policy::verify_expected_plan(expected_fp, &fp)?;
        }
        report.plan_fingerprint = Some(fp);
        Ok(report)
    }

    /// Staged `--expect-plan <fp>` execution (`Q3.B`): plans all targets up
    /// front using the exact same canonical serializer as `--dry-run`, verifies
    /// `expected_fp == actual_fp` BEFORE any mutation (`BROT509` on drift),
    /// and executes with `plan_bound: true`.
    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper forwarding batch order metadata and expected fingerprint"
    )]
    fn clean_expect_plan(
        &self,
        display: CleanDisplay<'_>,
        caller: &Caller,
        req: &CleanRequest<'_>,
        ports: &CleanPorts<'_>,
        flags: crate::clean::overrides::OverrideFlags<'_>,
        ordered_ids: &[ObjectId],
        mut report: CleanReport,
        batch_order_note: Option<&str>,
        multi_object: bool,
        expected_fp: &str,
    ) -> Result<CleanReport, BrotError> {
        let policy_cfg = req.config.clean.policy;
        let mut staged = Vec::new();
        let mut targets: Vec<CanonicalTarget> = Vec::new();
        let mut staged_assumed_removed: Vec<PathBuf> = Vec::new();
        let mut seen = Vec::new();

        // Stage every target strictly read-only (`dry_run: true`) BEFORE
        // `verify_expected_plan` so a `BROT509` drift refusal writes zero
        // database mutations (not even Stage 2 status/blocker corrections).
        let mut stage_req = *req;
        stage_req.dry_run = true;

        for &id in ordered_ids {
            seen.push(id);
            let plan_run = pipeline::Run {
                watch: None,
                preserve: None,
                svc: self,
                caller,
                req: &stage_req,
                ports,
                flags,
                dry_run_assumed_removed: &staged_assumed_removed,
                batch_order_note,
            };
            match plan_run.plan(id) {
                Ok(p) => {
                    targets.push(p.canonical_target.clone());
                    if let Some(e) = p.gate.error() {
                        let stop = req.fail_fast || e.code.is_signal();
                        staged.push(Staged::Refused(Box::new(CleanResult::refused_with_risk(
                            id,
                            policy_cfg,
                            p.view.risk_class,
                            e,
                        ))));
                        if stop {
                            break;
                        }
                    } else if !p.already_gone && !p.preview_plan.claims() {
                        staged.push(Staged::PrintOnly(id, Box::new(p)));
                    } else {
                        if !p.already_gone && p.preview_plan.mode != Some(DeleteMode::Quarantine) {
                            for root in &p.preview_plan.roots {
                                if !staged_assumed_removed.contains(&root.path) {
                                    staged_assumed_removed.push(root.path.clone());
                                }
                            }
                        }
                        staged.push(Staged::Claim(id, Box::new(p)));
                    }
                }
                Err(e) => {
                    // Stage a read-only dry-run canonical target so drift vs.
                    // refusal is computed consistently before deciding error.
                    if let Ok((refused_res, target)) = plan_run.inspect_for_dry_run(id) {
                        targets.push(target);
                        let stop = req.fail_fast || e.code.is_signal();
                        let res = CleanResult {
                            error: Some(e),
                            ..refused_res
                        };
                        staged.push(Staged::Refused(Box::new(res)));
                        if stop {
                            break;
                        }
                    } else {
                        let stop = req.fail_fast || e.code.is_signal();
                        staged.push(Staged::Refused(Box::new(CleanResult::refused(
                            id, policy_cfg, e,
                        ))));
                        if stop {
                            break;
                        }
                    }
                }
            }
            if let Some(code) = ports.signals.pending() {
                return Err(BrotError::new(
                    code,
                    "interrupted before plan verification; nothing was cleaned",
                ));
            }
        }

        let actual_fp = policy::compute_plan_fingerprint(
            &PlanFingerprintInput {
                command: "object-clean",
                effective_policy: policy_cfg,
                overrides: req.overrides,
                targets,
            },
            ports.digest,
        );
        // Atomic drift gate: verify BEFORE any target executes or mutates state.
        policy::verify_expected_plan(expected_fp, &actual_fp)?;

        report.plan_fingerprint = Some(actual_fp.clone());
        let batch = report.batch;
        let exec_run = pipeline::Run {
            watch: None,
            preserve: None,
            svc: self,
            caller,
            req,
            ports,
            flags,
            dry_run_assumed_removed: &[],
            batch_order_note,
        };
        // When a human at a TTY invokes `confirm-batch` with `--expect-plan`
        // without `--yes` on multiple objects, prompt ONCE for the entire batch
        // before executing any claiming target (never partial approval).
        let use_batch_prompt = multi_object
            && policy_cfg == CleanPolicy::ConfirmBatch
            && caller.source == Source::Human
            && req.stdin_tty
            && !req.yes
            && !req.no_input;
        let mut batch_approved = true;
        let mut prompt_err: Option<BrotError> = None;
        if use_batch_prompt {
            match prompt_batch_plans(&report, &staged, req, display, &ports.env.home) {
                Ok(yes) => batch_approved = yes,
                Err(e) => {
                    batch_approved = false;
                    prompt_err = Some(e);
                }
            }
        }
        let prompt_signalled = prompt_err.as_ref().is_some_and(|e| e.code.is_signal());

        let mut executed = Vec::new();
        for item in staged {
            let result = match item {
                Staged::Refused(mut r) => {
                    executed.push(r.id);
                    if let Some(err) = r.error.take() {
                        let err = if err.code == ErrorCode::StaleStatus {
                            err.with_hint(format!(
                                "stored status is stale and --expect-plan never mutates before \
                                 verification; run 'brot reconcile' or 'brot object clean {}' \
                                 without --expect-plan to refresh status first",
                                r.id
                            ))
                        } else {
                            err
                        };
                        if !batch {
                            return Err(err);
                        }
                        r.message = Some(match &err.hint {
                            Some(h) => format!("{} ({h})", err.message),
                            None => err.message.clone(),
                        });
                        r.error = Some(err);
                    } else if !batch {
                        return Err(BrotError::new(ErrorCode::Unexpected, "clean refused"));
                    }
                    *r
                }
                Staged::PrintOnly(id, p) => {
                    executed.push(id);
                    if let Some(err) = prompt_err.as_ref().filter(|_| prompt_signalled) {
                        CleanResult::refused_with_risk(
                            id,
                            policy_cfg,
                            p.view.risk_class,
                            err.clone(),
                        )
                    } else {
                        match exec_run.execute_print_only(id, &p) {
                            Ok(r) => r,
                            Err(e) if !batch => return Err(e),
                            Err(e) => {
                                CleanResult::refused_with_risk(id, policy_cfg, p.view.risk_class, e)
                            }
                        }
                    }
                }
                Staged::Claim(id, p) => {
                    executed.push(id);
                    let risk = p.view.risk_class;
                    if use_batch_prompt {
                        if let Some(err) = &prompt_err {
                            CleanResult::refused_with_risk(id, policy_cfg, risk, err.clone())
                        } else if !batch_approved {
                            let err = BrotError::new(
                                ErrorCode::ConsentUnavailable,
                                format!("{id} was not cleaned: the prompt was declined"),
                            )
                            .with_hint("pass --yes to consent without a prompt");
                            CleanResult::refused_with_risk(id, policy_cfg, risk, err)
                        } else {
                            match exec_run.execute_batch_confirmed(id, *p, &actual_fp) {
                                Ok(r) => r,
                                Err(e) if !batch => return Err(e),
                                Err(e) => CleanResult::refused_with_risk(id, policy_cfg, risk, e),
                            }
                        }
                    } else {
                        match exec_run.execute_plan_bound(id, *p, multi_object, &actual_fp, display)
                        {
                            Ok(r) => r,
                            Err(e) if !batch => return Err(e),
                            Err(e) => CleanResult::refused_with_risk(id, policy_cfg, risk, e),
                        }
                    }
                }
            };
            let stop = result
                .error
                .as_ref()
                .is_some_and(|e| req.fail_fast || e.code.is_signal());
            report.objects.push(result);
            if stop {
                break;
            }
            if let Some(code) = ports.signals.pending() {
                if let Some(next) = ordered_ids.iter().find(|i| !executed.contains(i)) {
                    report.objects.push(CleanResult::refused(
                        *next,
                        policy_cfg,
                        BrotError::new(code, "interrupted; the remaining objects were not cleaned"),
                    ));
                }
                break;
            }
        }
        Ok(report)
    }

    /// `clean.policy = "confirm-batch"` on an interactive multi-object batch:
    /// plan all objects first (stages 1–7), ask ONCE for the whole batch of
    /// claiming plans, and then execute each approved object through stage 10.
    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper forwarding batch order metadata from object_clean"
    )]
    fn clean_confirm_batch(
        &self,
        display: CleanDisplay<'_>,
        caller: &Caller,
        req: &CleanRequest<'_>,
        ports: &CleanPorts<'_>,
        flags: crate::clean::overrides::OverrideFlags<'_>,
        ordered_ids: &[ObjectId],
        mut report: CleanReport,
        batch_order_note: Option<&str>,
    ) -> Result<CleanReport, BrotError> {
        let policy = req.config.clean.policy;
        let mut staged = Vec::new();
        let mut targets: Vec<CanonicalTarget> = Vec::new();
        let mut stopped_early = false;
        let mut seen = Vec::new();
        let mut staged_assumed_removed: Vec<PathBuf> = Vec::new();
        for &id in ordered_ids {
            seen.push(id);
            let plan_run = pipeline::Run {
                watch: None,
                preserve: None,
                svc: self,
                caller,
                req,
                ports,
                flags,
                dry_run_assumed_removed: &staged_assumed_removed,
                batch_order_note,
            };
            match plan_run.plan(id) {
                Ok(p) => {
                    targets.push(p.canonical_target.clone());
                    if let Some(e) = p.gate.error() {
                        let stop = req.fail_fast || e.code.is_signal();
                        staged.push(Staged::Refused(Box::new(CleanResult::refused_with_risk(
                            id,
                            policy,
                            p.view.risk_class,
                            e,
                        ))));
                        if stop {
                            stopped_early = true;
                            break;
                        }
                    } else if !p.already_gone && !p.preview_plan.claims() {
                        staged.push(Staged::PrintOnly(id, Box::new(p)));
                    } else {
                        if !p.already_gone && p.preview_plan.mode != Some(DeleteMode::Quarantine) {
                            for root in &p.preview_plan.roots {
                                if !staged_assumed_removed.contains(&root.path) {
                                    staged_assumed_removed.push(root.path.clone());
                                }
                            }
                        }
                        staged.push(Staged::Claim(id, Box::new(p)));
                    }
                }
                Err(e) => {
                    let stop = req.fail_fast || e.code.is_signal();
                    staged.push(Staged::Refused(Box::new(CleanResult::refused(
                        id, policy, e,
                    ))));
                    if stop {
                        stopped_early = true;
                        break;
                    }
                }
            }
            if let Some(code) = ports.signals.pending() {
                if let Some(next) = ordered_ids.iter().find(|i| !seen.contains(i)) {
                    staged.push(Staged::Refused(Box::new(CleanResult::refused(
                        *next,
                        policy,
                        BrotError::new(code, "interrupted; the remaining objects were not cleaned"),
                    ))));
                }
                stopped_early = true;
                break;
            }
        }

        let batch_fp = (!targets.is_empty()).then(|| {
            policy::compute_plan_fingerprint(
                &PlanFingerprintInput {
                    command: "object-clean",
                    effective_policy: policy,
                    overrides: req.overrides,
                    targets,
                },
                ports.digest,
            )
        });
        if stopped_early {
            for item in staged {
                if let Staged::Refused(r) = item {
                    report.objects.push(*r);
                }
            }
            return Ok(report);
        }

        let (batch_approved, prompt_err) =
            match prompt_batch_plans(&report, &staged, req, display, &ports.env.home) {
                Ok(yes) => (yes, None),
                Err(e) => (false, Some(e)),
            };

        let exec_run = pipeline::Run {
            watch: None,
            preserve: None,
            svc: self,
            caller,
            req,
            ports,
            flags,
            dry_run_assumed_removed: &[],
            batch_order_note,
        };
        let prompt_signalled = prompt_err.as_ref().is_some_and(|e| e.code.is_signal());
        let fp_ref = batch_fp.as_deref().unwrap_or("");
        let mut executed = Vec::new();
        for item in staged {
            let result = match item {
                Staged::Refused(r) => {
                    executed.push(r.id);
                    *r
                }
                Staged::PrintOnly(id, p) => {
                    executed.push(id);
                    if let Some(err) = prompt_err.as_ref().filter(|_| prompt_signalled) {
                        CleanResult::refused_with_risk(id, policy, p.view.risk_class, err.clone())
                    } else {
                        match exec_run.execute_print_only(id, &p) {
                            Ok(r) => r,
                            Err(e) => {
                                CleanResult::refused_with_risk(id, policy, p.view.risk_class, e)
                            }
                        }
                    }
                }
                Staged::Claim(id, p) => {
                    executed.push(id);
                    let risk = p.view.risk_class;
                    if let Some(err) = &prompt_err {
                        CleanResult::refused_with_risk(id, policy, risk, err.clone())
                    } else if !batch_approved {
                        let err = BrotError::new(
                            ErrorCode::ConsentUnavailable,
                            format!("{id} was not cleaned: the prompt was declined"),
                        )
                        .with_hint("pass --yes to consent without a prompt");
                        CleanResult::refused_with_risk(id, policy, risk, err)
                    } else {
                        match exec_run.execute_batch_confirmed(id, *p, fp_ref) {
                            Ok(r) => r,
                            Err(e) => CleanResult::refused_with_risk(id, policy, risk, e),
                        }
                    }
                }
            };
            let stop = result
                .error
                .as_ref()
                .is_some_and(|e| req.fail_fast || e.code.is_signal());
            report.objects.push(result);
            if stop {
                break;
            }
            if let Some(code) = ports.signals.pending() {
                if let Some(next) = ordered_ids.iter().find(|i| !executed.contains(i)) {
                    report.objects.push(CleanResult::refused(
                        *next,
                        policy,
                        BrotError::new(code, "interrupted; the remaining objects were not cleaned"),
                    ));
                }
                break;
            }
        }
        Ok(report)
    }

    /// Restore the object's `held` row, or end a crashed clean (§9.5).
    ///
    /// # Errors
    /// The codes of design §9.4's `object restore` row.
    pub fn object_restore(
        &self,
        caller: &Caller,
        id: ObjectId,
        ports: &CleanPorts<'_>,
    ) -> Result<Restored, BrotError> {
        self.object_restore_checked(caller, id, ports, None)
    }
}

// A Git locator key may include a repository query or a remote URL.
// Use the stored fields so that identical branch names remain distinct.
fn target_label(row: &crate::model::ObjectRow) -> Option<String> {
    if !matches!(row.type_key.as_str(), "branch" | "worktree") {
        return Some(crate::types::display_locator(&row.locator_key).to_owned());
    }
    let fields: serde_json::Value = serde_json::from_str(&row.locator_json).ok()?;
    if row.type_key == "worktree" {
        return Some(fields["path"].as_str()?.to_owned());
    }
    let name = fields["ref"].as_str()?;
    let repo = fields["repo"].as_str()?;
    Some(match fields["remote"].as_str() {
        Some(remote) => format!("{name} on {remote} in {repo}"),
        None => format!("{name} in {repo}"),
    })
}

/// Both staging routes present only Claim entries for approval.
enum Staged {
    Refused(Box<CleanResult>),
    PrintOnly(ObjectId, Box<pipeline::Planned>),
    Claim(ObjectId, Box<pipeline::Planned>),
}

/// One decision for the claiming plans only. Inspection borrows the same
/// plans and does not rerun checks, rehash, or advance the execution loop.
fn prompt_batch_plans(
    report: &CleanReport,
    items: &[Staged],
    req: &CleanRequest<'_>,
    display: CleanDisplay<'_>,
    home: &Path,
) -> Result<bool, BrotError> {
    let n = items
        .iter()
        .filter(|item| matches!(item, Staged::Claim(..)))
        .count();
    if n == 0 {
        return Ok(true);
    }
    let noun = if n == 1 { "object" } else { "objects" };
    display.confirm(req, |details| {
        let mut text = format!("clean {n} {noun} (policy: {})\n", report.effective_policy);
        let show_target = |text: &mut String, index: usize| {
            if let Some((_, Some(name))) = report.batch_targets.get(index) {
                text.push_str(&format!("  Target: {}\n", name.replace(['\n', '\r'], "?")));
            }
        };
        for (index, item) in items.iter().enumerate() {
            match item {
                Staged::Claim(id, p) => {
                    text.push_str(&p.prompt(*id, details, home, display));
                }
                Staged::PrintOnly(id, p) => {
                    text.push_str(&format!(
                        "{id}: print only (risk: {})\n  No approval needed.\n",
                        p.view.risk_class
                    ));
                }
                Staged::Refused(r) => {
                    text.push_str(&format!(
                        "{}: blocked {} (risk: {})\n",
                        r.id,
                        r.code.unwrap_or_default(),
                        r.risk_class
                    ));
                    if let Some(reason) = &r.message {
                        text.push_str(&format!("  {}\n", reason.replace(['\n', '\r'], "?")));
                    }
                }
            }
            if !matches!(item, Staged::Claim(..)) {
                show_target(&mut text, index);
            }
        }
        // A bound, fail-fast preview can stop staging after a refusal.
        for (index, (id, _)) in report.batch_targets.iter().enumerate().skip(items.len()) {
            text.push_str(&format!("{id}: not planned (outside approval)\n"));
            show_target(&mut text, index);
        }
        text.push_str(&format!("Approve {n} {noun}?"));
        text
    })
}
