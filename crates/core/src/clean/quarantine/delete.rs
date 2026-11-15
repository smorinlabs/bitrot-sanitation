//! Deleting inside an attempt directory (design §9.5): `hard`, purge and
//! the deletions recovery finishes. Lane B.

use std::path::PathBuf;

use crate::error::BrotError;
use crate::model::QuarantineRow;
use crate::ports::CleanPorts;

/// What a deletion left.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeleteReport {
    /// Entries left in place because something blocks their deletion.
    pub left: Vec<PathBuf>,
}

/// Delete the row's payload, then its record, then the directories.
///
/// # Errors
/// `BROT505` at a mount; `BROT101` when an entry cannot be deleted.
pub fn delete_payload(
    _row: &QuarantineRow,
    _ports: &CleanPorts<'_>,
) -> Result<DeleteReport, BrotError> {
    Err(crate::clean::not_built("the payload deletion"))
}
