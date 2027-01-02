//! The `GitBranchDeleteLocal` effect (design §6.2): one `update-ref
//! --stdin` transaction that creates the backup ref and deletes exactly
//! `refs/heads/<name>` at the planned SHA, without following a symbolic
//! ref; then `git config --remove-section branch.<name>`, best effort. No
//! marker: the backup ref the transaction creates is the record, and its
//! commit is the point of no return. When git's answer leaves the commit
//! uncertain, the backup ref decides (present at the planned commit:
//! finish; proven absent: release; unreadable: keep the claim for `doctor
//! --fix`). Lane C1.

use super::Step;
use crate::clean::Checkpoint;
use crate::clean::git::call;
use crate::clean::git::refs::{self, RefUpdate, TxOutcome};
use crate::clean::model::{CleanOutcome, Effect, End, ExecFailure, PhaseMarker};
use crate::error::{BrotError, ErrorCode};
use crate::ports::{GitClass, GitEnd};
use crate::types::ExecCx;

pub(super) fn run(effect: &Effect, cx: &ExecCx<'_>) -> Result<Step, ExecFailure> {
    let Effect::GitBranchDeleteLocal {
        common_dir,
        branch_ref,
        sha,
        backup_ref,
    } = effect
    else {
        return Err(ExecFailure::release(BrotError::new(
            ErrorCode::Unexpected,
            "the branch effect was given another effect",
        )));
    };
    let git = cx.ports.git;
    let mut updates = Vec::with_capacity(2);
    if let Some(backup) = backup_ref {
        updates.push(RefUpdate::Create {
            name: backup.clone(),
            new: sha.clone(),
        });
    } else {
        // Hard mode writes no backup ref; mark EffectStarted so crash recovery
        // knows deletion was attempted and checks whether the branch is gone.
        cx.host
            .mark(PhaseMarker::EffectStarted)
            .map_err(ExecFailure::release)?;
        cx.host.checkpoint(Checkpoint::AfterEffectStarted);
    }
    updates.push(RefUpdate::Delete {
        name: branch_ref.clone(),
        old: sha.clone(),
    });
    cx.host.before_ref_update().map_err(ExecFailure::release)?;
    let outcome = refs::transaction_outcome(common_dir, &updates, git);
    // The point of no return is the commit of the transaction. When git's
    // answer does not prove either way, the repository decides: with a backup
    // ref, its presence at `sha` proves the atomic tx committed; in `hard`
    // mode, absence of `branch_ref` proves deletion committed.
    let late_error = match outcome {
        TxOutcome::Committed => None,
        TxOutcome::Aborted(e) => return Err(ExecFailure::release(e)),
        TxOutcome::Uncertain(e) => match backup_ref {
            Some(backup) => match refs::read_ref(common_dir, backup, git) {
                Ok(Some(value)) if value == *sha => Some(e),
                Ok(_) => return Err(ExecFailure::release(e)),
                Err(read) => {
                    return Err(ExecFailure {
                        error: BrotError::new(
                            ErrorCode::ExternalTool,
                            format!(
                                "brot cannot tell whether {backup} was created and {branch_ref} \
                                 deleted ({}); reading the backup ref failed: {}",
                                e.message, read.message
                            ),
                        )
                        .with_hint(format!(
                            "run 'brot doctor --fix --object {}' once git can read the repository",
                            cx.object
                        )),
                        keep_claim: true,
                    });
                }
            },
            None => match refs::read_ref(common_dir, branch_ref, git) {
                Ok(None) => Some(e),
                Ok(Some(_)) => return Err(ExecFailure::release(e)),
                Err(read) => {
                    return Err(ExecFailure {
                        error: BrotError::new(
                            ErrorCode::ExternalTool,
                            format!(
                                "brot cannot tell whether {branch_ref} was deleted ({}); reading \
                                 the branch ref failed: {}",
                                e.message, read.message
                            ),
                        )
                        .with_hint(format!(
                            "run 'brot doctor --fix --object {}' once git can read the repository",
                            cx.object
                        )),
                        keep_claim: true,
                    });
                }
            },
        },
    };
    cx.host.checkpoint(Checkpoint::AfterRefTransaction);

    // Past the point of no return: a failure here is recorded, not raised.
    let name = branch_ref.strip_prefix("refs/heads/").unwrap_or(branch_ref);
    let section = format!("branch.{name}");
    let args = ["config", "--remove-section", &section];
    let c = call::plain(common_dir, GitClass::Write, &args);
    let config = match git.run(&c) {
        Ok(out) if out.success() => serde_json::json!("removed"),
        Ok(out)
            if out.end == GitEnd::Exit(128)
                && String::from_utf8_lossy(&out.stderr).contains("no such section") =>
        {
            serde_json::json!("absent")
        }
        Ok(out) => serde_json::json!({ "failed": call::failure(&c, &out).message }),
        Err(e) => serde_json::json!({ "failed": call::start_error(&c, &e).message }),
    };
    let detail = serde_json::json!({
        "branch_ref": branch_ref,
        "sha": sha,
        "backup_ref": backup_ref,
        "config_section": section,
        "config": config,
    });
    match late_error {
        None => Ok(Step::Done(detail)),
        // Committed, but git's answer was not whole: finish as cleaned and
        // exit with the error.
        Some(e) => Ok(Step::Ended(CleanOutcome {
            end: Some(End::Cleaned),
            exit: Some(e),
            detail: serde_json::json!({
                "effects": [{ "effect": effect.name(), "detail": detail }],
            }),
        })),
    }
}
