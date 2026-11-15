//! The `Quarantine` effect (design §9.5). Lane B.

use std::path::Path;

use super::Step;
use crate::clean::model::{ApprovedPlan, ExecFailure};
use crate::types::ExecCx;

pub(super) fn run(
    _root: &Path,
    _plan: &ApprovedPlan,
    _cx: &ExecCx<'_>,
) -> Result<Step, ExecFailure> {
    Err(super::lane("the quarantine effect"))
}
