//! The `GitBackupRefs` effect (design §6.2 "Backup refs" and "Ref
//! transactions"; "Worktree removal" item 1). Lane C2: only worktree plans
//! use it.
//!
//! `Effect::GitBackupRefs.common_dir` holds the directory the transaction
//! runs in, not the common git directory: the worktree for a live
//! worktree, `<common-dir>/worktrees/<entry>` for a stale entry, so that
//! `HEAD` and the private refs are that worktree's own.

use std::collections::BTreeSet;

use super::Step;
use crate::clean::Checkpoint;
use crate::clean::git::refs::{RefUpdate, transaction};
use crate::clean::git::worktree_checks::private_refs;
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
    // The private refs, listed again where the transaction runs: one
    // created after the plan would get no backup ref and go with the
    // worktree (review B2). The `verify` lines cover changed values.
    let now: BTreeSet<String> = private_refs(cx.ports.git, common_dir)
        .map_err(ExecFailure::release)?
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let planned: BTreeSet<String> = refs
        .iter()
        .filter_map(|r| r.source_ref.clone())
        .filter(|r| r != "HEAD")
        .collect();
    if now != planned {
        let added: Vec<&String> = now.difference(&planned).collect();
        let gone: Vec<&String> = planned.difference(&now).collect();
        return Err(ExecFailure::release(BrotError::new(
            ErrorCode::TargetChanged,
            format!(
                "the worktree's private refs changed since the plan (new: {added:?}, gone: \
                 {gone:?}); nothing was changed"
            ),
        )));
    }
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
