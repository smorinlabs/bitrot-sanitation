//! The `GhPrClose` effect (design §6.2, §9.1 "Network"): no marker; the
//! point of no return is `gh pr close` exiting 0. Lane C1.

use super::Step;
use crate::clean::Checkpoint;
use crate::clean::forge::forge_error;
use crate::clean::model::ExecFailure;
use crate::types::ExecCx;

pub(super) fn run(url: &str, cx: &ExecCx<'_>) -> Result<Step, ExecFailure> {
    cx.ports
        .forge
        .pr_close(url)
        .map_err(|f| ExecFailure::release(forge_error(&format!("closing {url}"), &f)))?;
    cx.host.checkpoint(Checkpoint::AfterPrClose);
    Ok(Step::Done(serde_json::json!({ "closed": url })))
}
