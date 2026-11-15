//! The `GitBranchDeleteLocal` effect (design §6.2): one `update-ref
//! --stdin` transaction that creates the backup ref and deletes exactly
//! `refs/heads/<name>` at the planned SHA, without following a symbolic
//! ref; then `git config --remove-section branch.<name>`, best effort. No
//! marker: the backup ref the transaction creates is the record, and its
//! commit is the point of no return. Lane C1.

use super::Step;
use crate::clean::Checkpoint;
use crate::clean::git::call;
use crate::clean::git::refs::{self, RefUpdate};
use crate::clean::model::{Effect, ExecFailure};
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
    refs::transaction(
        common_dir,
        &[
            RefUpdate::Create {
                name: backup_ref.clone(),
                new: sha.clone(),
            },
            RefUpdate::Delete {
                name: branch_ref.clone(),
                old: sha.clone(),
            },
        ],
        git,
    )
    .map_err(ExecFailure::release)?;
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
    Ok(Step::Done(serde_json::json!({
        "branch_ref": branch_ref,
        "sha": sha,
        "backup_ref": backup_ref,
        "config_section": section,
        "config": config,
    })))
}
