//! The `GitBackupRefs` effect (design §6.2 "Backup refs" and "Ref
//! transactions"; "Worktree removal" item 1). Lane C2: only worktree plans
//! use it.
//!
//! `Effect::GitBackupRefs.common_dir` holds the directory the transaction
//! runs in, not the common git directory: the worktree for a live
//! worktree, `<common-dir>/worktrees/<entry>` for a stale entry, so that
//! `HEAD` and the private refs are that worktree's own.

use super::Step;
use crate::clean::Checkpoint;
use crate::clean::git::refs::{RefUpdate, transaction};
use crate::clean::model::{Effect, ExecFailure};
use crate::error::{BrotError, ErrorCode};
use crate::types::ExecCx;

pub(super) fn run(effect: &Effect, cx: &ExecCx<'_>) -> Result<Step, ExecFailure> {
    let Effect::GitBackupRefs { common_dir, refs } = effect else {
        return Err(ExecFailure::release(BrotError::new(
            ErrorCode::Unexpected,
            "the backup-ref effect was given another effect",
        )));
    };
    // Every source still has the value that was walked, then each backup
    // is created only if absent; one atomic transaction (BROT509 when a
    // condition fails, and nothing is created).
    let mut updates: Vec<RefUpdate> = refs
        .iter()
        .filter_map(|r| {
            r.source_ref.as_ref().map(|src| RefUpdate::Verify {
                name: src.clone(),
                old: r.target.clone(),
            })
        })
        .collect();
    updates.extend(refs.iter().map(|r| RefUpdate::Create {
        name: r.name.clone(),
        new: r.target.clone(),
    }));
    transaction(common_dir, &updates, cx.ports.git).map_err(ExecFailure::release)?;
    cx.host.checkpoint(Checkpoint::AfterRefTransaction);
    Ok(Step::Done(serde_json::json!({
        "backup_refs": refs
            .iter()
            .map(|r| serde_json::json!({ "ref": r.name, "sha": r.target }))
            .collect::<Vec<_>>(),
    })))
}
