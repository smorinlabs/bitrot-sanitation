//! Delete-mode resolution (design §9.5, FR-DEL-10). Lane B.

use crate::config::{Config, DeleteMode};
use crate::error::BrotError;

/// The mode for one object: the `--mode` flag, then the per-type key,
/// then the global key, then `quarantine`. `Ok(None)` for every type but
/// `file` and `directory` (`mode: not applicable`).
///
/// # Errors
/// `BROT203` for `trash` where the Trash is not supported.
pub fn resolve(
    _flag: Option<DeleteMode>,
    _type_key: &str,
    _config: &Config,
    _trash_supported: bool,
) -> Result<Option<DeleteMode>, BrotError> {
    Err(super::not_built("delete-mode resolution"))
}
