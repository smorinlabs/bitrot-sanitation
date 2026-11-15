//! Step 6e, registered objects inside the set, and its re-read in step 10a
//! item 1 (design §9.1). Lane A.

use std::path::PathBuf;

use super::model::CleanPlan;
use super::sanity::SanityReport;
use crate::error::BrotError;
use crate::model::ObjectId;
use crate::ports::Ports;
use crate::store::StoreRead;
use crate::types::TypeRegistry;

/// What step 6e approved, for the step-10a re-read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Contained {
    /// Every registered object found inside the set, with its status text.
    pub inside: Vec<(ObjectId, String)>,
    /// The `quarantined` children that passed exception 1, with their
    /// row's `moved_at`.
    pub passed_quarantined: Vec<(ObjectId, String)>,
    /// The same-path objects of another type that exception 2 lets join
    /// the claim group.
    pub joining: Vec<ObjectId>,
}

/// Step 6e for the object `object` and its plan.
///
/// # Errors
/// `BROT503` for a live child, `BROT508` for a child in `cleaning`.
pub fn find(
    _read: &dyn StoreRead,
    _object: ObjectId,
    _plan: &CleanPlan,
    _sanity: &SanityReport,
    _types: &TypeRegistry,
    _ports: &Ports<'_>,
) -> Result<Contained, BrotError> {
    Err(super::not_built("the contained-object check (step 6e)"))
}

/// Step 10a item 1: refuse with `BROT508` if what [`find`] approved
/// changed, inside the claim transaction.
///
/// # Errors
/// `BROT508` when anything changed.
pub fn recheck(
    _read: &dyn StoreRead,
    _object: ObjectId,
    _plan: &CleanPlan,
    _before: &Contained,
) -> Result<(), BrotError> {
    Err(super::not_built("the step-10a re-read"))
}

/// The roots of every object in `cleaning`, for step 10a item 2 and the
/// "registration inside a cleaning object's roots" guard (§9.4).
///
/// # Errors
/// Storage failure.
pub fn cleaning_roots(_read: &dyn StoreRead) -> Result<Vec<(ObjectId, PathBuf)>, BrotError> {
    Err(super::not_built("the cleaning-roots read"))
}
