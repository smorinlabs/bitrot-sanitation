//! The `GhPrClose` effect (design §6.2, §9.1 "Network"): no marker; the
//! point of no return is `gh pr close` exiting 0. Lane C1.
//!
//! A failure of `gh pr close` does not prove that the pull request stayed
//! open (a stop at the time limit, a connection lost after the request, an
//! output that could not be read). Only a login request proves nothing ran.
//! For every other failure the state is read again: closed or merged
//! finishes the clean and exits with the error; open releases; a state that
//! cannot be read releases too, since recovery would do the same and the
//! next `brot object clean` reads the state first.

use super::Step;
use crate::clean::Checkpoint;
use crate::clean::forge::forge_error;
use crate::clean::model::{CleanOutcome, End, ExecFailure};
use crate::ports::{ForgeFailure, PrState};
use crate::types::ExecCx;

pub(super) fn run(
    url: &str,
    preserved_branch: Option<&str>,
    cx: &ExecCx<'_>,
) -> Result<Step, ExecFailure> {
    let detail_json = || match preserved_branch {
        Some(branch) => serde_json::json!({
            "closed": url,
            "keep_branch": true,
            "preserved_branch": branch,
        }),
        None => serde_json::json!({
            "closed": url,
            "keep_branch": true,
        }),
    };
    let forge = cx.ports.forge;
    let failure = match forge.pr_close(url) {
        Ok(()) => {
            cx.host.checkpoint(Checkpoint::AfterPrClose);
            return Ok(Step::Done(detail_json()));
        }
        Err(f) => f,
    };
    let error = forge_error(&format!("closing {url}"), &failure);
    if matches!(failure, ForgeFailure::Unauthenticated(_)) {
        return Err(ExecFailure::release(error));
    }
    match forge.pr_view(url) {
        Ok(PrState::Open) => Err(ExecFailure::release(error)),
        Ok(PrState::Closed | PrState::Merged) => Ok(Step::Ended(CleanOutcome {
            end: Some(End::Cleaned),
            exit: Some(error),
            detail: serde_json::json!({
                "effects": [{ "effect": "GhPrClose", "detail": detail_json() }],
            }),
        })),
        // Recovery would only release too (design §8.3: the next clean
        // reads the state and marks only a closed PR), so the claim is
        // released now.
        Err(view) => {
            let e = forge_error(
                &format!(
                    "closing {url} failed ({}), and its state cannot be read, so it may or \
                     may not be closed",
                    failure.message()
                ),
                &view,
            )
            .with_hint(format!(
                "run 'brot object clean {}' again: it reads the state first and only \
                 marks a closed pull request",
                cx.object
            ));
            Err(ExecFailure::release(e))
        }
    }
}
