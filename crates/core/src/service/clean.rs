//! `brot object clean` and `brot object restore` (design §9.1, §9.5).
//! Lane D owns `object_clean`; lane B owns `object_restore`'s body.
//!
//! `object_clean` runs every object through the pipeline on its own
//! ([`pipeline`]), with the step-10 host in [`host`].

mod host;
mod pipeline;
#[cfg(test)]
mod tests;

pub(super) use pipeline::stage1;

use serde::Serialize;

use super::Services;
use crate::clean::plan_view::{self, PlanView};
use crate::clean::{AreaKind, RefusalKey, RiskClass};
use crate::config::{CleanPolicy, Config, DeleteMode};
use crate::context::Caller;
use crate::error::{BrotError, ErrorCode};
use crate::model::{ObjectId, QuarantineItemId, Source};
use crate::ports::{CleanPorts, ForgePort, LivenessPort};

/// One `object clean` command line (design §9, §12.1a).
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
}

/// How one object's clean ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CleanResult {
    /// The object.
    pub id: ObjectId,
    /// `cleaned`, `quarantined`, `planned` (a dry run), `printed` (a
    /// print-only plan), or `refused` (in a batch; a released attempt is
    /// `refused` with the code it stopped with).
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
    /// The plan, once stage 5 made one and stage 7 decided it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<PlanView>,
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
        Self {
            id,
            outcome: outcome.to_owned(),
            effective_policy,
            risk_class,
            code: error.as_ref().map(|e| e.code.as_str()),
            message: error.as_ref().map(|e| match &e.hint {
                Some(h) => format!("{} ({h})", e.message),
                None => e.message.clone(),
            }),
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
    /// One entry per object handled, in order.
    pub objects: Vec<CleanResult>,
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
        let flags = pipeline::flags(caller, req);
        crate::clean::overrides::validate(&flags)?;
        let policy = req.config.clean.policy;
        let batch = req.ids.len() > 1;
        let mut unique_ids = Vec::new();
        for &id in req.ids {
            if !unique_ids.contains(&id) {
                unique_ids.push(id);
            }
        }
        let multi_object = unique_ids.len() > 1;
        let interactive_confirm_batch = !req.dry_run
            && policy == CleanPolicy::ConfirmBatch
            && multi_object
            && !req.yes
            && !req.no_input
            && req.stdin_tty
            && matches!(caller.source, Source::Human | Source::AgentRequested);
        if interactive_confirm_batch {
            return self.clean_confirm_batch(caller, req, ports, flags, &unique_ids, batch);
        }
        let mut report = CleanReport {
            effective_policy: policy,
            objects: Vec::new(),
            batch,
            fail_fast: req.fail_fast,
        };
        let mut seen = Vec::new();
        for &id in &unique_ids {
            seen.push(id);
            let run = pipeline::Run {
                svc: self,
                caller,
                req,
                ports,
                flags,
            };
            let result = match run.clean_one(id, multi_object) {
                Ok(r) => r,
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
                if let Some(next) = unique_ids.iter().find(|i| !seen.contains(i)) {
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

    /// `clean.policy = "confirm-batch"` on an interactive multi-object batch:
    /// plan all objects first (stages 1–7), ask ONCE for the whole batch of
    /// claiming plans, and then execute each approved object through stage 10.
    fn clean_confirm_batch(
        &self,
        caller: &Caller,
        req: &CleanRequest<'_>,
        ports: &CleanPorts<'_>,
        flags: crate::clean::overrides::OverrideFlags<'_>,
        unique_ids: &[ObjectId],
        batch: bool,
    ) -> Result<CleanReport, BrotError> {
        enum Staged {
            Done(Box<CleanResult>),
            PrintOnly(ObjectId, Box<pipeline::Planned>),
            Claim(ObjectId, Box<pipeline::Planned>),
        }

        let policy = req.config.clean.policy;
        let run = pipeline::Run {
            svc: self,
            caller,
            req,
            ports,
            flags,
        };
        let mut staged = Vec::new();
        let mut stopped_early = false;
        let mut seen = Vec::new();
        for &id in unique_ids {
            seen.push(id);
            match run.plan(id) {
                Ok(p) => {
                    if let Some(e) = p.gate.error() {
                        let stop = req.fail_fast || e.code.is_signal();
                        staged.push(Staged::Done(Box::new(CleanResult::refused_with_risk(
                            id,
                            policy,
                            p.view.risk_class,
                            e,
                        ))));
                        if stop {
                            stopped_early = true;
                            break;
                        }
                    } else if !p.approved.plan.claims() {
                        staged.push(Staged::PrintOnly(id, Box::new(p)));
                    } else {
                        staged.push(Staged::Claim(id, Box::new(p)));
                    }
                }
                Err(e) => {
                    let stop = req.fail_fast || e.code.is_signal();
                    staged.push(Staged::Done(Box::new(CleanResult::refused(id, policy, e))));
                    if stop {
                        stopped_early = true;
                        break;
                    }
                }
            }
            if let Some(code) = ports.signals.pending() {
                if let Some(next) = unique_ids.iter().find(|i| !seen.contains(i)) {
                    staged.push(Staged::Done(Box::new(CleanResult::refused(
                        *next,
                        policy,
                        BrotError::new(code, "interrupted; the remaining objects were not cleaned"),
                    ))));
                }
                stopped_early = true;
                break;
            }
        }

        let mut report = CleanReport {
            effective_policy: policy,
            objects: Vec::new(),
            batch,
            fail_fast: req.fail_fast,
        };
        if stopped_early {
            for item in staged {
                if let Staged::Done(r) = item {
                    report.objects.push(*r);
                }
            }
            return Ok(report);
        }

        let claim_count = staged
            .iter()
            .filter(|s| matches!(s, Staged::Claim(_, _)))
            .count();
        let mut batch_approved = true;
        let mut prompt_err: Option<BrotError> = None;
        if claim_count > 0 {
            let noun = if claim_count == 1 {
                "object"
            } else {
                "objects"
            };
            let mut text = format!(
                "clean {claim_count} {noun} (policy: {}):\n",
                policy.as_str()
            );
            for item in &staged {
                if let Staged::Claim(id, p) = item {
                    text.push_str(&format!("{id}:\n"));
                    for l in plan_view::lines(&p.view) {
                        text.push_str(&l);
                        text.push('\n');
                    }
                }
            }
            if claim_count == 1 {
                text.push_str("proceed?");
            } else {
                text.push_str(&format!("proceed with all {claim_count} objects?"));
            }
            match (req.confirm)(&text) {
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
                Staged::Done(r) => {
                    executed.push(r.id);
                    *r
                }
                Staged::PrintOnly(id, p) => {
                    executed.push(id);
                    if let Some(err) = prompt_err.as_ref().filter(|_| prompt_signalled) {
                        CleanResult::refused_with_risk(id, policy, p.view.risk_class, err.clone())
                    } else {
                        match run.execute_print_only(id, &p) {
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
                        match run.execute_claimed(id, *p) {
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
                if let Some(next) = unique_ids.iter().find(|i| !executed.contains(i)) {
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
        self.restore(caller, id, ports)
    }
}
