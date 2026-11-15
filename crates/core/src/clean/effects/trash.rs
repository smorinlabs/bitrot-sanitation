//! The `Trash` effect (design §9.5): no capture; `effect_started_at`, then
//! the platform Trash. Lane B.

use std::path::Path;

use super::Step;
use crate::clean::Checkpoint;
use crate::clean::model::{ApprovedPlan, ExecFailure, PhaseMarker};
use crate::error::{BrotError, ErrorCode};
use crate::types::ExecCx;

pub(super) fn run(root: &Path, _plan: &ApprovedPlan, cx: &ExecCx<'_>) -> Result<Step, ExecFailure> {
    if !cx.ports.trash.supported() {
        return Err(ExecFailure::release(BrotError::new(
            ErrorCode::ConfigInvalid,
            "trash mode is supported on macOS only",
        )));
    }
    cx.host
        .mark(PhaseMarker::EffectStarted)
        .map_err(ExecFailure::release)?;
    cx.host.checkpoint(Checkpoint::AfterEffectStarted);
    cx.ports.trash.trash(root).map_err(|e| {
        ExecFailure::release(BrotError::new(
            ErrorCode::Io,
            format!("{}: moving it to the Trash failed: {e}", root.display()),
        ))
    })?;
    cx.host.checkpoint(Checkpoint::AfterEffect);
    Ok(Step::Done(
        serde_json::json!({ "trashed": root.to_string_lossy() }),
    ))
}
