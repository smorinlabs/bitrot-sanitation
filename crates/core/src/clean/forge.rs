//! `check` and `plan_clean` of `pr` (design §6.2): stage 5 reads the state
//! with `ForgeEffects::pr_view`. Lane C1.

use super::model::{CleanPlan, TypeCheck};
use crate::error::BrotError;
use crate::types::{CheckPorts, ObjectView, PlanPorts};

/// The type check of a PR (none: closing is reversible).
///
/// # Errors
/// As `ObjectType::check`.
pub fn check(_obj: &ObjectView<'_>, _ports: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
    Err(super::not_built("the pr type check"))
}

/// `GhPrClose` for an open PR, `MarkOnly` for a merged or closed one.
///
/// # Errors
/// `BROT102`, `BROT103` or `BROT401` from the state read.
pub fn plan_clean(_obj: &ObjectView<'_>, _ports: &PlanPorts<'_>) -> Result<CleanPlan, BrotError> {
    Err(super::not_built("the pr plan"))
}
