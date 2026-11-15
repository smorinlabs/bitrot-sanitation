//! Claim recovery and `--assume-lost` of `doctor --fix` (design §8.3).
//! Lane E.

use serde::Serialize;

use super::Services;
use crate::clean::not_built;
use crate::error::BrotError;
use crate::model::ObjectId;
use crate::ports::CleanPorts;

/// What recovery did, or reports, for one claim group or `held` row.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Recovered {
    /// The leader (or the object of a `held` row).
    pub leader: ObjectId,
    /// What was done: a row of the §8.3 tables.
    pub action: String,
    /// The `doctor-fix` action's `detail`.
    pub detail: serde_json::Value,
}

impl Services<'_> {
    /// Recover one claim group or `held` row under its lock; with
    /// `assume_lost` (the reason), end what normal recovery cannot.
    ///
    /// # Errors
    /// `BROT508` (lock held), `BROT503` (normal recovery applies).
    #[expect(dead_code, reason = "doctor --fix calls it once lane E builds it")]
    pub(super) fn recover(
        &self,
        _leader: ObjectId,
        _ports: &CleanPorts<'_>,
        _assume_lost: Option<&str>,
    ) -> Result<Recovered, BrotError> {
        Err(not_built("claim recovery"))
    }
}
