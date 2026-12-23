//! The shared effect interpreter (design §9.1 step 10c): the default body
//! of `ObjectType::execute`. It runs the plan's effects in order (C4); each
//! effect lives in its own file, owned by one lane.

mod branch;
mod git_refs;
mod mark;
mod pr;
mod print;
mod quarantine;
mod remote_branch;
mod trash;
mod unlink;
mod worktree;
pub(crate) mod worktree_archive;

use super::model::{ApprovedPlan, CleanOutcome, Effect, ExecFailure};
use crate::types::ExecCx;

/// What one effect did.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// The effect ran; the clean goes on to the next one.
    Done(serde_json::Value),
    /// The effect ran past its point of no return and ends the clean as
    /// this outcome (no later effect runs).
    Ended(CleanOutcome),
}

/// Run `plan`'s effects in order and return how step 10d ends the claim.
///
/// # Errors
/// The first effect that fails before its point of no return.
pub fn run(plan: &ApprovedPlan, cx: &ExecCx<'_>) -> Result<CleanOutcome, ExecFailure> {
    let mut details = Vec::new();
    let mut end = None;
    for effect in &plan.plan().effects {
        if let Some(code) = cx.host.interrupted() {
            return Err(ExecFailure::release(crate::BrotError::new(
                code,
                "interrupted before an effect; nothing more was done",
            )));
        }
        let step = match effect {
            Effect::MarkOnly => mark::run(cx)?,
            Effect::PrintCommand { argv, then } => print::run(argv, then),
            Effect::Quarantine { root } => quarantine::run(root, plan, cx)?,
            Effect::Unlink { root } => unlink::run(root, plan, cx)?,
            Effect::Trash { root } => trash::run(root, plan, cx)?,
            Effect::GitBackupRefs { .. } => git_refs::run(effect, cx)?,
            Effect::GitWorktreeArchive { .. } => worktree_archive::run(effect, plan, cx)?,
            Effect::GitWorktreeRemove { .. } => worktree::run(effect, plan, cx)?,
            Effect::GitBranchDeleteLocal { .. } => branch::run(effect, cx)?,
            Effect::GitBranchDeleteRemote { .. } => remote_branch::run_delete(effect, cx)?,
            Effect::GitTrackingRefPrune { .. } => remote_branch::run_prune_tracking(effect, cx)?,
            Effect::GhPrClose {
                url,
                preserved_branch,
            } => pr::run(url, preserved_branch.as_deref(), cx)?,
        };
        match step {
            Step::Done(detail) => {
                details.push(serde_json::json!({ "effect": effect.name(), "detail": detail }));
                end = end.or(effect_end(effect));
            }
            Step::Ended(outcome) => return Ok(outcome),
        }
    }
    Ok(CleanOutcome {
        end,
        exit: None,
        detail: serde_json::json!({ "effects": details }),
    })
}

/// How a plan whose effects include `effect` ends, when it ran in full.
const fn effect_end(effect: &Effect) -> Option<super::End> {
    match effect {
        Effect::PrintCommand { .. }
        | Effect::GitBackupRefs { .. }
        | Effect::GitTrackingRefPrune { .. } => None,
        Effect::Quarantine { .. } | Effect::GitWorktreeArchive { .. } => {
            Some(super::End::Quarantined)
        }
        Effect::Unlink { .. } => Some(super::End::Purged),
        _ => Some(super::End::Cleaned),
    }
}
