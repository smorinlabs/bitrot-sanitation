//! `brot quarantine list` and `brot quarantine purge` (design §9.5
//! "Restore and purge"). Lane B.

use serde::Serialize;

use super::Services;
use crate::clean::{AreaKind, not_built};
use crate::context::Caller;
use crate::error::BrotError;
use crate::model::{ObjectId, QuarantineItemId};
use crate::ports::CleanPorts;

/// One `held` row, as `quarantine list` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeldItem {
    /// The object.
    pub object: ObjectId,
    /// The row.
    pub item: QuarantineItemId,
    /// Where it came from.
    pub original_path: String,
    /// Where it is.
    pub quarantine_path: String,
    /// Which area holds it.
    pub area: AreaKind,
    /// When it was captured.
    pub moved_at: Option<String>,
}

/// One `quarantine purge` command line.
pub struct PurgeRequest<'a> {
    /// `--older-than`; `None` is the retention window.
    pub older_than: Option<jiff::SignedDuration>,
    /// `--dry-run`.
    pub dry_run: bool,
    /// `--yes`.
    pub yes: bool,
    /// `--no-input`.
    pub no_input: bool,
    /// Whether stdin is a terminal.
    pub stdin_tty: bool,
    /// `<id>…`: purge these objects' rows now, whatever their age.
    pub ids: &'a [ObjectId],
    /// The retention window (`delete.quarantine-retention`).
    pub retention: jiff::SignedDuration,
    /// Show what will be purged on stderr and read a yes or no.
    pub confirm: &'a dyn Fn(&str) -> Result<bool, BrotError>,
}

/// The result of one purge.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct PurgeReport {
    /// Rows purged (or, under `--dry-run`, that would be).
    pub purged: Vec<HeldItem>,
    /// Rows skipped, with the code and the reason (the command exits 1).
    pub skipped: Vec<(ObjectId, &'static str, String)>,
}

impl Services<'_> {
    /// Every `held` row.
    ///
    /// # Errors
    /// Storage failure.
    pub fn quarantine_list(&self, _ports: &CleanPorts<'_>) -> Result<Vec<HeldItem>, BrotError> {
        Err(not_built("brot quarantine list"))
    }

    /// Purge rows past the window, rows whose deletion started, or the
    /// named objects' rows.
    ///
    /// # Errors
    /// `BROT301` for an ID with no `held` row, `BROT508` for a locked one,
    /// `BROT205` without consent.
    pub fn quarantine_purge(
        &self,
        _caller: &Caller,
        _req: &PurgeRequest<'_>,
        _ports: &CleanPorts<'_>,
    ) -> Result<PurgeReport, BrotError> {
        Err(not_built("brot quarantine purge"))
    }
}
