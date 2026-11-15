//! The `GhPrClose` effect (design §6.2, §9.1 "Network"). Lane C1.

use super::Step;
use crate::clean::model::ExecFailure;
use crate::types::ExecCx;

pub(super) fn run(_url: &str, _cx: &ExecCx<'_>) -> Result<Step, ExecFailure> {
    Err(super::lane("the GhPrClose effect"))
}
