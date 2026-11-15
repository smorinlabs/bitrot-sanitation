//! `brot object clean` and `brot object restore` (design §9.1, §9.5).
//! Lane D owns `object_clean`; lane B owns `object_restore`'s body.
//!
//! `object_clean` runs every object through the pipeline on its own
//! ([`pipeline`]), with the step-10 host in [`host`].

mod host;
mod pipeline;
#[cfg(test)]
mod tests;

use serde::Serialize;

use super::Services;
use crate::clean::plan_view::PlanView;
use crate::clean::{AreaKind, RefusalKey};
use crate::config::{Config, DeleteMode};
use crate::context::Caller;
use crate::error::{BrotError, ErrorCode};
use crate::model::{ObjectId, QuarantineItemId};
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
    fn new(id: ObjectId, outcome: &str, plan: Option<PlanView>, error: Option<BrotError>) -> Self {
        Self {
            id,
            outcome: outcome.to_owned(),
            code: error.as_ref().map(|e| e.code.as_str()),
            message: error.as_ref().map(|e| match &e.hint {
                Some(h) => format!("{} ({h})", e.message),
                None => e.message.clone(),
            }),
            plan,
            error,
        }
    }

    fn refused(id: ObjectId, error: BrotError) -> Self {
        Self::new(id, "refused", None, Some(error))
    }
}

/// The result of one `object clean` run.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct CleanReport {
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
        if let Some(signal) = failed
            .iter()
            .find(|e| matches!(e.code, ErrorCode::Interrupted | ErrorCode::Terminated))
        {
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
        let signalled =
            failed().any(|e| matches!(e.code, ErrorCode::Interrupted | ErrorCode::Terminated));
        (self.batch && !self.fail_fast && !signalled && failed().next().is_some()).then_some(1)
    }
}

/// The result of `object restore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Restored {
    /// The object.
    pub id: ObjectId,
    /// The row that was restored.
    pub item: QuarantineItemId,
    /// Where the item is again.
    pub original_path: String,
    /// The area it came from.
    pub area: AreaKind,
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
        let batch = req.ids.len() > 1;
        let mut report = CleanReport {
            objects: Vec::new(),
            batch,
            fail_fast: req.fail_fast,
        };
        let mut seen = Vec::new();
        for &id in req.ids {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            let run = pipeline::Run {
                svc: self,
                caller,
                req,
                ports,
                flags,
            };
            let result = match run.clean_one(id) {
                Ok(r) => r,
                Err(e) if !batch => return Err(e),
                Err(e) => CleanResult::refused(id, e),
            };
            let stop = result.error.as_ref().is_some_and(|e| {
                req.fail_fast || matches!(e.code, ErrorCode::Interrupted | ErrorCode::Terminated)
            });
            report.objects.push(result);
            if stop {
                break;
            }
            if let Some(code) = ports.signals.pending() {
                if let Some(next) = req.ids.iter().find(|i| !seen.contains(i)) {
                    report.objects.push(CleanResult::refused(
                        *next,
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
