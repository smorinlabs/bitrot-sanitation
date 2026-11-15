//! The `Unlink` effect (design §9.5): `hard` captures and verifies as
//! `quarantine` does, commits `destroy_started_at`, and deletes the payload
//! from its item path, never from the original path. Lane B.

use std::path::Path;

use super::Step;
use crate::clean::Checkpoint;
use crate::clean::End;
use crate::clean::model::{ApprovedPlan, CleanOutcome, ExecFailure, PhaseMarker};
use crate::clean::quarantine::delete::{Hooks, delete_attempt};
use crate::types::ExecCx;

pub(super) fn run(root: &Path, plan: &ApprovedPlan, cx: &ExecCx<'_>) -> Result<Step, ExecFailure> {
    let c = super::quarantine::capture_root(root, plan, cx)?;
    let mut detail = super::quarantine::detail(&c);
    // Past `verified_at`: every failure from here ends as `quarantined`
    // with the row `held` (nothing is released).
    let held = |error, detail: serde_json::Value| {
        Ok(Step::Ended(CleanOutcome {
            end: Some(End::Quarantined),
            exit: Some(error),
            detail: serde_json::json!({ "effects": [{ "effect": "Unlink", "detail": detail }] }),
        }))
    };
    // A signal before the point of no return (`destroy_started_at`
    // committed) stops the effect: the verified capture ends `held` and
    // `quarantined`, nothing deleted and restorable (design §9.1 "Signals").
    if let Some(code) = cx.host.interrupted() {
        detail["deleted"] = false.into();
        return held(
            crate::BrotError::new(
                code,
                format!(
                    "interrupted before the deletion; the item is held in quarantine, nothing was \
                     deleted, and 'brot object restore {}' brings it back",
                    cx.object
                ),
            ),
            detail,
        );
    }
    if let Err(e) = cx.host.mark(PhaseMarker::DestroyStarted) {
        detail["deleted"] = false.into();
        return held(e, detail);
    }
    cx.host.checkpoint(Checkpoint::AfterDestroyStarted);
    let checkpoint = |at| cx.host.checkpoint(at);
    let interrupted = || cx.host.interrupted();
    let attempt_path = c.place.attempt_dir();
    let crate::clean::quarantine::capture::Captured {
        place,
        object_dir,
        attempt,
        item_dir,
        ..
    } = c;
    drop(item_dir);
    match delete_attempt(
        cx.ports.fs,
        cx.ports.mounts,
        &object_dir,
        attempt,
        &attempt_path,
        &place.basename,
        &Hooks {
            checkpoint: &checkpoint,
            interrupted: &interrupted,
        },
    ) {
        Ok(report) => {
            detail["deleted"] = true.into();
            if !report.left.is_empty() {
                detail["left"] = report
                    .left
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .into();
            }
            Ok(Step::Done(detail))
        }
        Err(e) => {
            detail["deleted"] = false.into();
            detail["stopped"] = e.message.clone().into();
            held(e, detail)
        }
    }
}
