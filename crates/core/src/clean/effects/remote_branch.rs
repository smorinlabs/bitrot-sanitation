//! The `GitBranchDeleteRemote` and `GitTrackingRefPrune` effects (P31,
//! FR-DEL-7): fetch exact remote tip `S` into a local backup ref (in
//! `backup-ref` mode), mark `effect_started_at`, run a leased remote delete
//! (`git push --force-with-lease=refs/heads/<name>:<S> -- <remote>
//! :refs/heads/<name>`), and prune the local tracking ref best effort.

use std::path::Path;

use super::Step;
use crate::clean::Checkpoint;
use crate::clean::git::call;
use crate::clean::git::refs::{self, RefUpdate};
use crate::clean::git::remote::{classify_remote_git_error, probe_remote_ref};
use crate::clean::model::{Effect, ExecFailure, PhaseMarker};
use crate::error::{BrotError, ErrorCode};
use crate::ports::{GitCall, GitClass, GitEnd, GitRunPort};
use crate::types::ExecCx;

/// Best-effort compare-and-delete of a newly fetched backup ref when the remote
/// delete did not happen (move/race/interrupt/refusal before deletion).
fn cleanup_unpushed_backup(
    common_dir: &Path,
    backup_ref: Option<&str>,
    sha: &str,
    git: &dyn GitRunPort,
) {
    if let Some(backup) = backup_ref {
        let _ = refs::transaction_outcome(
            common_dir,
            &[RefUpdate::Delete {
                name: backup.to_owned(),
                old: sha.to_owned(),
            }],
            git,
        );
    }
}

/// Whether `git push --force-with-lease` stderr reports a stale lease / moved
/// remote ref (or concurrent remote deletion).
fn is_lease_rejected(stderr: &[u8]) -> bool {
    let lower = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    lower.contains("stale info")
        || (lower.contains("[rejected]") && lower.contains("force-with-lease"))
}

/// Whether `git fetch` stderr reports that the remote ref no longer exists.
fn is_remote_ref_missing(stderr: &[u8]) -> bool {
    let lower = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    lower.contains("couldn't find remote ref") || lower.contains("no such ref")
}

/// Best-effort prune of a local tracking ref (`refs/remotes/<remote>/<name>`).
fn prune_tracking_best_effort(
    common_dir: &Path,
    tracking_ref: &str,
    expected_sha: Option<&str>,
    git: &dyn GitRunPort,
) -> serde_json::Value {
    let current = match refs::read_ref(common_dir, tracking_ref, git) {
        Ok(Some(sha)) => sha,
        Ok(None) => return serde_json::json!("absent"),
        Err(e) => return serde_json::json!({ "failed": e.message }),
    };
    if let Some(want) = expected_sha
        && current != want
    {
        return serde_json::json!("moved");
    }
    match refs::transaction_outcome(
        common_dir,
        &[RefUpdate::Delete {
            name: tracking_ref.to_owned(),
            old: current,
        }],
        git,
    ) {
        refs::TxOutcome::Committed => serde_json::json!("pruned"),
        refs::TxOutcome::Aborted(e) | refs::TxOutcome::Uncertain(e) => {
            serde_json::json!({ "failed": e.message })
        }
    }
}

pub(super) fn run_delete(effect: &Effect, cx: &ExecCx<'_>) -> Result<Step, ExecFailure> {
    let Effect::GitBranchDeleteRemote {
        common_dir,
        remote,
        branch_ref,
        sha,
        backup_ref,
        tracking_ref,
    } = effect
    else {
        return Err(ExecFailure::release(BrotError::new(
            ErrorCode::Unexpected,
            "the remote-branch delete effect was given another effect",
        )));
    };
    let git = cx.ports.git;

    // 1. In `backup-ref` mode, fetch the exact remote branch ref into
    //    `refs/brot/backup/<obj-id>/<k>` and verify it points at `sha`.
    if let Some(backup) = backup_ref {
        match refs::read_ref(common_dir, backup, git) {
            Ok(None) => {}
            Ok(Some(existing)) => {
                return Err(ExecFailure::release(BrotError::new(
                    ErrorCode::TargetChanged,
                    format!(
                        "backup ref {backup} already exists at {existing}; nothing was deleted \
                         on remote {remote}"
                    ),
                )));
            }
            Err(e) => return Err(ExecFailure::release(e)),
        }
        let refspec = format!("{branch_ref}:{backup}");
        let fetch_args = [
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--",
            remote.as_str(),
            &refspec,
        ];
        let fetch_call = call::plain(common_dir, GitClass::Write, &fetch_args);
        let out = git
            .run(&fetch_call)
            .map_err(|e| ExecFailure::release(call::start_error(&fetch_call, &e)))?;
        if !out.success() {
            if let Ok(Some(found)) = refs::read_ref(common_dir, backup, git) {
                cleanup_unpushed_backup(common_dir, Some(backup), &found, git);
            }
            let err = if is_remote_ref_missing(&out.stderr) {
                BrotError::new(
                    ErrorCode::TargetChanged,
                    format!(
                        "{branch_ref} on remote {remote} disappeared before backup could be \
                         fetched; run the clean again to mark it cleaned"
                    ),
                )
            } else {
                classify_remote_git_error(&fetch_call, &out)
            };
            return Err(ExecFailure::release(err));
        }
        match refs::read_ref(common_dir, backup, git) {
            Ok(Some(found)) if found == *sha => {}
            Ok(Some(found)) => {
                cleanup_unpushed_backup(common_dir, Some(backup), &found, git);
                return Err(ExecFailure::release(BrotError::new(
                    ErrorCode::TargetChanged,
                    format!(
                        "{branch_ref} on remote {remote} moved from {sha} to {found} before \
                         backup completed; nothing was deleted on the remote"
                    ),
                )));
            }
            Ok(None) => {
                return Err(ExecFailure::release(BrotError::new(
                    ErrorCode::ExternalTool,
                    format!(
                        "git fetch succeeded but backup ref {backup} was not created in {}",
                        common_dir.display()
                    ),
                )));
            }
            Err(e) => return Err(ExecFailure::release(e)),
        }
        // Verify every object reachable from the fetched backup ref exists in
        // this repository (catches filtered clones with stripped config or
        // missing promisor objects before deleting anything on the remote).
        let walk_args = ["rev-list", "--objects", "--missing=error", sha.as_str()];
        let walk_call = GitCall {
            config: &[("core.commitGraph", "false")],
            ..call::plain(common_dir, GitClass::Completeness, &walk_args)
        };
        let walk_out = git.run(&walk_call).map_err(|e| {
            cleanup_unpushed_backup(common_dir, Some(backup), sha, git);
            ExecFailure::release(call::start_error(&walk_call, &e))
        })?;
        if !walk_out.success() {
            cleanup_unpushed_backup(common_dir, Some(backup), sha, git);
            return Err(ExecFailure::release(BrotError::new(
                ErrorCode::TypeCheckRefused,
                format!(
                    "fetched backup ref {backup} ({sha}) does not hold a complete local history \
                     ({}); nothing was deleted on remote {remote}",
                    call::first_line(&walk_out.stderr, "history walk failed")
                ),
            )));
        }
    }

    // 2. Check signals, commit `effect_started_at`, and reach the checkpoint
    //    before mutating the remote.
    if let Some(code) = cx.host.interrupted() {
        cleanup_unpushed_backup(common_dir, backup_ref.as_deref(), sha, git);
        return Err(ExecFailure::release(BrotError::new(
            code,
            "interrupted before remote push; nothing was deleted on the remote",
        )));
    }
    cx.host.mark(PhaseMarker::EffectStarted).map_err(|e| {
        cleanup_unpushed_backup(common_dir, backup_ref.as_deref(), sha, git);
        ExecFailure::release(e)
    })?;
    cx.host.checkpoint(Checkpoint::AfterEffectStarted);

    // 3. Leased delete of the exact branch ref at `sha`.
    let lease = format!("--force-with-lease={branch_ref}:{sha}");
    let delete_spec = format!(":{branch_ref}");
    let push_args = ["push", &lease, "--", remote.as_str(), &delete_spec];
    let push_call = call::plain(common_dir, GitClass::Write, &push_args);
    let out = match git.run(&push_call) {
        Ok(out) => out,
        Err(e) => {
            cleanup_unpushed_backup(common_dir, backup_ref.as_deref(), sha, git);
            return Err(ExecFailure::release(call::start_error(&push_call, &e)));
        }
    };
    match out.end {
        GitEnd::Exit(0) => {
            // Past the point of no return: the remote branch has been deleted.
            cx.host.checkpoint(Checkpoint::AfterEffect);
            let tracking = prune_tracking_best_effort(common_dir, tracking_ref, None, git);
            Ok(Step::Done(serde_json::json!({
                "remote": remote,
                "branch_ref": branch_ref,
                "sha": sha,
                "backup_ref": backup_ref,
                "tracking_ref": tracking_ref,
                "tracking": tracking,
            })))
        }
        GitEnd::TimedOut => {
            // The push timed out: the server may or may not have applied the
            // delete. Keep the claim and backup ref for `doctor --fix` to probe
            // `ls-remote` and settle cleanly.
            Err(ExecFailure {
                error: classify_remote_git_error(&push_call, &out).with_hint(format!(
                    "the remote delete timed out; run 'brot doctor --fix --object {}' to check \
                     the remote state and settle the claim",
                    cx.object
                )),
                keep_claim: true,
            })
        }
        GitEnd::Exit(_) if is_lease_rejected(&out.stderr) => {
            cleanup_unpushed_backup(common_dir, backup_ref.as_deref(), sha, git);
            let msg = match probe_remote_ref(common_dir, remote, branch_ref, git) {
                Ok(Some(new_sha)) => format!(
                    "{branch_ref} on remote {remote} moved from {sha} to {new_sha}; lease \
                     rejected and nothing was deleted"
                ),
                Ok(None) => format!(
                    "{branch_ref} on remote {remote} was already deleted elsewhere before push; \
                     run the clean again to mark it cleaned"
                ),
                Err(_) => format!(
                    "{branch_ref} on remote {remote} changed since it was checked (lease for \
                     {sha} rejected); nothing was deleted"
                ),
            };
            Err(ExecFailure::release(BrotError::new(
                ErrorCode::TargetChanged,
                msg,
            )))
        }
        GitEnd::Exit(_) => {
            cleanup_unpushed_backup(common_dir, backup_ref.as_deref(), sha, git);
            Err(ExecFailure::release(classify_remote_git_error(
                &push_call, &out,
            )))
        }
    }
}

pub(super) fn run_prune_tracking(effect: &Effect, cx: &ExecCx<'_>) -> Result<Step, ExecFailure> {
    let Effect::GitTrackingRefPrune {
        common_dir,
        tracking_ref,
        sha,
    } = effect
    else {
        return Err(ExecFailure::release(BrotError::new(
            ErrorCode::Unexpected,
            "the tracking-ref prune effect was given another effect",
        )));
    };
    let status = prune_tracking_best_effort(common_dir, tracking_ref, Some(sha), cx.ports.git);
    Ok(Step::Done(serde_json::json!({
        "tracking_ref": tracking_ref,
        "sha": sha,
        "status": status,
    })))
}
