//! `check` and `plan_clean` of `file` and `directory` (design §6.2). Lane B.

use super::model::{CleanPlan, TypeCheck};
use crate::config::DeleteMode;
use crate::error::BrotError;
use crate::types::{CheckPorts, ObjectView, PlanPorts};

/// The type check of a path object (the sanity pass does the work).
///
/// # Errors
/// As `ObjectType::check`.
pub fn check(_obj: &ObjectView<'_>, _ports: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
    Err(super::not_built("the file/directory type check"))
}

/// `Quarantine`, `Trash` or `Unlink` of the root, per mode.
///
/// # Errors
/// As `ObjectType::plan_clean`.
pub fn plan_clean(
    _obj: &ObjectView<'_>,
    _mode: DeleteMode,
    _ports: &PlanPorts<'_>,
) -> Result<CleanPlan, BrotError> {
    Err(super::not_built("the file/directory plan"))
}
