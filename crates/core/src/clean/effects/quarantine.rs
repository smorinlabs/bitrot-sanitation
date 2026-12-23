//! The `Quarantine` effect (design §9.5). Lane B.

use std::path::Path;

use super::Step;
use crate::clean::model::{ApprovedPlan, ExecFailure, PlannedCapture};
use crate::clean::quarantine::capture::{self, Captured};
use crate::clean::quarantine::layout::changed;
use crate::types::ExecCx;

pub(super) fn run(root: &Path, plan: &ApprovedPlan, cx: &ExecCx<'_>) -> Result<Step, ExecFailure> {
    let c = capture_root(root, plan, cx)?;
    Ok(Step::Done(detail(&c)))
}

/// The plan's capture of `root`, captured and verified.
pub(super) fn capture_root<'a>(
    root: &Path,
    plan: &ApprovedPlan,
    cx: &ExecCx<'a>,
) -> Result<Captured<'a>, ExecFailure> {
    let planned: &PlannedCapture = plan
        .plan()
        .captures
        .iter()
        .find(|c| c.root == root)
        .ok_or_else(|| {
            ExecFailure::release(changed(format!(
                "{}: the plan has no capture for this root; nothing was moved",
                root.display()
            )))
        })?;
    capture::capture(root, &planned.machine_id, cx)
}

/// What the `clean` action and the result record about a capture: the
/// area that holds the item (design §9.5: the result names a beside-item
/// area) and the item path.
pub(super) fn detail(c: &Captured<'_>) -> serde_json::Value {
    serde_json::json!({
        "area": c.place.kind,
        "area_dir": c.place.area.to_string_lossy(),
        "area_id": c.area_id,
        "item_path": c.place.item_path().to_string_lossy(),
    })
}
