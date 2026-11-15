//! The identity check (design §9.5): a row's quarantine directory proves it
//! is the one the row means. Lane B.

use crate::error::BrotError;
use crate::model::QuarantineRow;
use crate::ports::CleanPorts;

/// What the identity check found for one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Evidence {
    /// The area's `area.json` does not hold the row's `area_id`, or the
    /// attempt's `record.json` holds another token: nothing may change.
    Unavailable(String),
    /// The area is the row's, and the attempt directory does not exist or
    /// holds neither an item nor a record.
    Absent,
    /// The attempt directory is the row's and holds its record but no item.
    RecordOnly,
    /// The attempt directory is the row's and its item is in place.
    ItemPresent,
}

/// Check `row` against its area and attempt directory.
///
/// # Errors
/// `BROT101` for an I/O error other than a missing entry.
pub fn check(_row: &QuarantineRow, _ports: &CleanPorts<'_>) -> Result<Evidence, BrotError> {
    Err(crate::clean::not_built("the quarantine identity check"))
}
