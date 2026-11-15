//! Stage 6, the sanity pass (design §9.1 steps 6a–6d). Lane A.

use std::path::PathBuf;

use super::deny::DenyList;
use super::model::{CleanPlan, Refusal, WalkManifest};
use crate::error::BrotError;
use crate::types::CheckPorts;

/// What steps 6a–6d found for one plan.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SanityReport {
    /// Each root with its walk manifest; `None` for a root the plan
    /// requires to be absent (step 6a found nothing there).
    pub manifests: Vec<(PathBuf, Option<WalkManifest>)>,
    /// The overridable refusals found (`BROT506:escaping-symlink`),
    /// collected for stage 7.
    pub refusals: Vec<Refusal>,
}

/// Run steps 6a to 6d over every root of `plan`.
///
/// # Errors
/// `BROT505` (deny list, mount point, unreadable mount table, nested
/// linked worktree, brot-owned path); `BROT101` for I/O.
pub fn run(
    _plan: &CleanPlan,
    _ports: &CheckPorts<'_>,
    _deny: &DenyList,
) -> Result<SanityReport, BrotError> {
    Err(super::not_built("the sanity pass (stage 6)"))
}
