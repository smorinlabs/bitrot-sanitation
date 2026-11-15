//! `MarkOnly`: a recorded clean with no effect on anything (design §9.1
//! step 10c; `custom`, a merged or closed `pr`).

use super::Step;
use crate::clean::model::ExecFailure;
use crate::types::ExecCx;

pub(super) fn run(_cx: &ExecCx<'_>) -> Result<Step, ExecFailure> {
    Ok(Step::Done(serde_json::json!({ "marked": true })))
}
