//! `check` and `plan_clean` of a remote `branch` (print only) (design §6.2). Lane C1.

use crate::clean::model::{CleanPlan, TypeCheck};
use crate::error::BrotError;
use crate::types::{CheckPorts, ObjectView, PlanPorts};

/// The type check.
///
/// # Errors
/// As `ObjectType::check`.
pub fn check(_obj: &ObjectView<'_>, _ports: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
    Err(crate::clean::not_built("the remote type check"))
}

/// The plan.
///
/// # Errors
/// As `ObjectType::plan_clean`.
pub fn plan_clean(_obj: &ObjectView<'_>, _ports: &PlanPorts<'_>) -> Result<CleanPlan, BrotError> {
    Err(crate::clean::not_built("the remote plan"))
}
