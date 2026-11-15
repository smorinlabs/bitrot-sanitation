//! "Empty directories" (design §9.5): the sweep of step 10e, of every
//! restore and purge, and of `doctor --fix`. Lane B.

use std::path::PathBuf;

use crate::error::BrotError;
use crate::model::ObjectId;
use crate::ports::CleanPorts;
use crate::store::StoreRead;

/// Where a sweep looks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepScope {
    /// The object whose `<obj-id>/` directories may be removed (its lock
    /// is held).
    pub object: Option<ObjectId>,
    /// The areas (`<area>` directories) to look in.
    pub areas: Vec<PathBuf>,
}

/// What a sweep removed and what it left for a person.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SweepReport {
    /// Directories and records removed.
    pub removed: Vec<PathBuf>,
    /// Brot-owned directories that are not empty and that no live row
    /// needs.
    pub left: Vec<PathBuf>,
}

/// Remove the emptied quarantine directories in `scope`.
///
/// # Errors
/// `BROT101` for an I/O error.
pub fn run(
    _scope: &SweepScope,
    _ports: &CleanPorts<'_>,
    _read: &dyn StoreRead,
) -> Result<SweepReport, BrotError> {
    Err(crate::clean::not_built("the quarantine sweep"))
}
