//! Backup refs and the `update-ref --stdin` transaction (design §6.2).
//! Lane C1.

use std::path::Path;

use crate::error::BrotError;
use crate::model::ObjectId;
use crate::ports::GitRunPort;

/// One line of an `update-ref --stdin` transaction (`option no-deref`
/// precedes every one).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefUpdate {
    /// `verify <ref> <old>`.
    Verify {
        /// The full ref.
        name: String,
        /// The value it must hold.
        old: String,
    },
    /// `create <ref> <new>`: only if absent.
    Create {
        /// The full ref.
        name: String,
        /// The value.
        new: String,
    },
    /// `delete <ref> <old>`.
    Delete {
        /// The full ref.
        name: String,
        /// The value it must hold.
        old: String,
    },
}

/// The next free `refs/brot/backup/<obj-id>/<k>`.
///
/// # Errors
/// `BROT103` when git fails.
pub fn next_backup_ref(
    _common_dir: &Path,
    _object: ObjectId,
    _git: &dyn GitRunPort,
) -> Result<String, BrotError> {
    Err(crate::clean::not_built("refs::next_backup_ref"))
}

/// Run one atomic transaction.
///
/// # Errors
/// `BROT509` when a `verify`, `create` or `delete` fails its condition;
/// `BROT103` for another git failure.
pub fn transaction(
    _common_dir: &Path,
    _updates: &[RefUpdate],
    _git: &dyn GitRunPort,
) -> Result<(), BrotError> {
    Err(crate::clean::not_built("refs::transaction"))
}
