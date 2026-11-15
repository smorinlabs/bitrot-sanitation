//! `brot object clean` and `brot object restore` (design §9.1, §9.5).
//! Lane D owns `object_clean`; lane B owns `object_restore`'s body.

use serde::Serialize;

use super::Services;
use crate::clean::{AreaKind, RefusalKey, not_built};
use crate::config::{Config, DeleteMode};
use crate::context::Caller;
use crate::error::BrotError;
use crate::model::{ObjectId, QuarantineItemId};
use crate::ports::CleanPorts;

/// One `object clean` command line (design §9, §12.1a).
pub struct CleanRequest<'a> {
    /// The objects, in command-line order.
    pub ids: &'a [ObjectId],
    /// `--mode`.
    pub mode: Option<DeleteMode>,
    /// `--dry-run`.
    pub dry_run: bool,
    /// `--force` (a human at a TTY).
    pub force: bool,
    /// `--force-agent`.
    pub force_agent: bool,
    /// Every `--override <key>`.
    pub overrides: &'a [RefusalKey],
    /// `--reason`.
    pub reason: Option<&'a str>,
    /// `--yes`.
    pub yes: bool,
    /// `--fail-fast`.
    pub fail_fast: bool,
    /// `--no-input`.
    pub no_input: bool,
    /// Whether stdin is a terminal.
    pub stdin_tty: bool,
    /// The effective configuration.
    pub config: &'a Config,
    /// Stage 9: show the plan on stderr and read a yes or no; `Ok(false)`
    /// for a declined or empty answer.
    pub confirm: &'a dyn Fn(&str) -> Result<bool, BrotError>,
}

/// How one object's clean ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CleanResult {
    /// The object.
    pub id: ObjectId,
    /// `cleaned`, `quarantined`, `released`, `planned` (a dry run), or
    /// `printed` (a print-only plan).
    pub outcome: String,
    /// The error code this object exits with, if it failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
    /// The message that goes with it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// The result of one `object clean` run.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct CleanReport {
    /// One entry per object handled, in order.
    pub objects: Vec<CleanResult>,
}

/// The result of `object restore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Restored {
    /// The object.
    pub id: ObjectId,
    /// The row that was restored.
    pub item: QuarantineItemId,
    /// Where the item is again.
    pub original_path: String,
    /// The area it came from.
    pub area: AreaKind,
}

impl Services<'_> {
    /// The pipeline of design §9.1 for each object.
    ///
    /// # Errors
    /// The failing object's code (one ID, or `--fail-fast`).
    pub fn object_clean(
        &self,
        _caller: &Caller,
        _req: &CleanRequest<'_>,
        _ports: &CleanPorts<'_>,
    ) -> Result<CleanReport, BrotError> {
        Err(not_built("brot object clean"))
    }

    /// Restore the object's `held` row, or end a crashed clean (§9.5).
    ///
    /// # Errors
    /// The codes of design §9.4's `object restore` row.
    pub fn object_restore(
        &self,
        _caller: &Caller,
        _id: ObjectId,
        _ports: &CleanPorts<'_>,
    ) -> Result<Restored, BrotError> {
        Err(not_built("brot object restore"))
    }
}
