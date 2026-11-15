//! The `partial-clone` refusal: the repository holds the complete history
//! of the commits the backup refs will hold (design §6.2). Lane C1.

use std::path::Path;

use crate::clean::model::Refusal;
use crate::error::BrotError;
use crate::types::CheckPorts;

/// `Ok(Some(refusal))` when any of the four tests fails.
///
/// # Errors
/// `BROT103` when git cannot run at all.
pub fn check(
    _common_dir: &Path,
    _shas: &[&str],
    _ports: &CheckPorts<'_>,
) -> Result<Option<Refusal>, BrotError> {
    Err(crate::clean::not_built("the completeness check"))
}
