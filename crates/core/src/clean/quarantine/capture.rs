//! Capture, then verify, and the move back (design §9.5, §9.1 step 10c).
//! Lane B.

use crate::error::BrotError;
use crate::model::QuarantineRow;
use crate::ports::CleanPorts;

/// Move the row's item back to its original path with the exclusive
/// rename (step 10c "Move back"; recovery; `object restore` of a crashed
/// clean).
///
/// # Errors
/// `BROT509` when the original path is occupied or its parent is gone, or
/// the evidence is unavailable; `BROT101` for an I/O error.
pub fn move_back(_row: &QuarantineRow, _ports: &CleanPorts<'_>) -> Result<(), BrotError> {
    Err(crate::clean::not_built("the move back"))
}
