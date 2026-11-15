//! The `GitWorktreeRemove` effect (design §6.2 "Worktree removal"). Lane C2.

use super::Step;
use crate::clean::model::{Effect, ExecFailure};
use crate::types::ExecCx;

pub(super) fn run(_effect: &Effect, _cx: &ExecCx<'_>) -> Result<Step, ExecFailure> {
    Err(super::lane("the GitWorktreeRemove effect"))
}
