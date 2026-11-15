//! Stage 2 of the clean pipeline, fresh status (design §9.1 steps 2a–2g;
//! FR-OBJ-4c). Lane E.

use super::Services;
use crate::clean::{TypeCheck, not_built};
use crate::config::Config;
use crate::error::BrotError;
use crate::model::{ObjectRow, Status};
use crate::ports::{EvalPorts, LivenessPort};
use crate::types::CheckPorts;

/// What stage 2 reads.
#[derive(Clone, Copy)]
pub struct FreshDeps<'a> {
    /// Blocker evaluation (step 2c).
    pub eval: EvalPorts<'a>,
    /// The type check (step 2e).
    pub check: CheckPorts<'a>,
    /// Session liveness (step 2f).
    pub liveness: &'a dyn LivenessPort,
    /// The effective configuration.
    pub config: &'a Config,
}

/// The fresh facts of one object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fresh {
    /// The fresh status (step 2g).
    pub status: Status,
    /// Its reason.
    pub reason: String,
    /// The recomputed `needs_validation` (step 2d).
    pub needs_validation: bool,
    /// The step-2e check result, which stage 4 acts on.
    pub check: TypeCheck,
    /// Whether the object's sessions read as orphaned (step 2f).
    pub orphaned: bool,
}

impl Services<'_> {
    /// Steps 2a to 2g; writes the correction (and refuses with `BROT502`)
    /// unless `dry_run`.
    ///
    /// # Errors
    /// `BROT509` (locator form changed), `BROT502` (stale or unconfirmable).
    #[expect(dead_code, reason = "lane D's pipeline calls it once lane E builds it")]
    pub(super) fn fresh_status(
        &self,
        _row: &ObjectRow,
        _deps: &FreshDeps<'_>,
        _dry_run: bool,
    ) -> Result<Fresh, BrotError> {
        Err(not_built("stage 2 (fresh status)"))
    }
}
