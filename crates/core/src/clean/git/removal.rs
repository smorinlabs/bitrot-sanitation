//! The worktree plan: `GitBackupRefs`, then `GitWorktreeRemove` (design
//! §6.2 "Worktree removal"). Lane C2.

use crate::clean::model::CleanPlan;
use crate::error::BrotError;
use crate::types::{ObjectView, PlanPorts};

/// The plan.
///
/// # Errors
/// As `ObjectType::plan_clean`.
pub fn plan_clean(_obj: &ObjectView<'_>, _ports: &PlanPorts<'_>) -> Result<CleanPlan, BrotError> {
    Err(crate::clean::not_built("the worktree plan"))
}
