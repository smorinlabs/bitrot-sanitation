//! The worktree type check, in the order of design §6.2. Lane C2.

use crate::clean::model::TypeCheck;
use crate::error::BrotError;
use crate::types::{CheckPorts, ObjectView};

/// The type check (live worktree or stale entry).
///
/// # Errors
/// As `ObjectType::check`.
pub fn check(_obj: &ObjectView<'_>, _ports: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
    Err(crate::clean::not_built("the worktree type check"))
}
