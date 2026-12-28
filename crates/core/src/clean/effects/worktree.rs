//! The `GitWorktreeRemove` effect (design §6.2 "Worktree removal", items 2
//! to 5; §9.1 step 10c). Lane C2.
//!
//! The backup refs (item 1) are the `GitBackupRefs` effect before this
//! one. The outcome is read from `git worktree list`, never from which
//! paths exist.

use super::Step;
use crate::clean::Checkpoint;
use crate::clean::git::worktree_checks::{
    Match, failed, find_listed, list_worktrees, primary_first, same_worktree, stat_path,
};
use crate::clean::model::{
    ApprovedPlan, CleanOutcome, Effect, End, ExecFailure, PhaseMarker, RefusalKey, TypeCheck,
};
use crate::error::{BrotError, ErrorCode};
use crate::ports::{GitCall, GitClass, GitEnd};
use crate::types::ExecCx;

pub(super) fn run(
    effect: &Effect,
    plan: &ApprovedPlan,
    cx: &ExecCx<'_>,
) -> Result<Step, ExecFailure> {
    let release = |e: BrotError| {
        if plan.plan().mode == Some(crate::config::DeleteMode::Archive) {
            super::worktree_archive::discard_archive(plan, cx);
        }
        ExecFailure::release(e)
    };
    let changed = |msg: String| release(BrotError::new(ErrorCode::TargetChanged, msg));
    let Effect::GitWorktreeRemove {
        common_dir,
        path,
        force,
        stale_entry,
    } = effect
    else {
        return Err(release(BrotError::new(
            ErrorCode::Unexpected,
            "the worktree effect was given another effect",
        )));
    };
    let git = cx.ports.git;
    let at = cx.ports.at;

    // The entry git lists now; the outcome is read against the same text.
    let before = list_worktrees(git, common_dir).map_err(release)?;
    let Some(i) = find_listed(at, &before, path).map_err(release)? else {
        return Err(changed(format!(
            "git no longer lists {} as a worktree; nothing was removed",
            path.display()
        )));
    };
    let listed = before[i].path.clone();
    // The after-removal read needs this proof; make it before anything is
    // removed (the check made it too).
    if !primary_first(at, &before, common_dir).map_err(|e| {
        release(BrotError::new(
            ErrorCode::Io,
            format!("finding the primary worktree: {e}"),
        ))
    })? {
        return Err(changed(
            "git's listing no longer starts with the primary worktree; nothing was removed"
                .to_owned(),
        ));
    }

    // Item 2: repeat step 10b in full before `effect_started_at` under `--force`
    // OR whenever `BROT506:ignored-repository` was cleared (plain `git worktree
    // remove` deletes gitignored nested repositories without `--force`, P25).
    let mut force = *force && !*stale_entry;
    let cleared_ignored_repo =
        !*stale_entry && plan.cleared().contains(&RefusalKey::IgnoredRepository);
    // The archive can take time. Repeat the existing live check after backup
    // for both forms of the ignored preferences entry before starting removal.
    let has_merge_prefs = !*stale_entry
        && plan
            .plan()
            .lists
            .ignored
            .iter()
            .any(|path| path == crate::config::MERGE_FLOW_PREFS || path == ".claude/");
    if force || cleared_ignored_repo || has_merge_prefs {
        let again = cx.host.reverify().map_err(release)?;
        if force {
            force = force_after_repeat(&again, plan).map_err(release)?;
        }
    }
    if let Some(code) = cx.host.interrupted() {
        return Err(release(BrotError::new(
            code,
            "interrupted before git worktree remove; nothing was removed",
        )));
    }

    // Item 3: the marker.
    cx.host.mark(PhaseMarker::EffectStarted).map_err(release)?;
    cx.host.checkpoint(Checkpoint::AfterEffectStarted);

    // A stale entry's path must still be absent, immediately before.
    if *stale_entry {
        match stat_path(at, path) {
            Ok(None) => {}
            Ok(Some(_)) => {
                return Err(changed(format!(
                    "something is at {} again; the stale entry was not removed",
                    path.display()
                )));
            }
            Err(e) => {
                return Err(release(BrotError::new(
                    ErrorCode::Io,
                    format!("checking that {} is absent: {e}", path.display()),
                )));
            }
        }
    }

    // Item 4: the command.
    let path_text = path.display().to_string();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&path_text);
    let ran = git.run(&GitCall {
        cwd: common_dir,
        git_dir: None,
        config: &[("status.showUntrackedFiles", "all")],
        args: &args,
        stdin: None,
        class: GitClass::WorktreeRemove,
    });
    cx.host.checkpoint(Checkpoint::AfterEffect);

    // Item 5: the outcome, from git's own records.
    let unknown = |e: String| ExecFailure {
        error: BrotError::new(
            ErrorCode::ExternalTool,
            format!(
                "git worktree remove ran, and whether git still lists {} cannot be read ({e}); \
                 run 'brot doctor --fix --object {}'",
                path.display(),
                cx.object
            ),
        ),
        keep_claim: true,
    };
    let after = list_worktrees(git, common_dir).map_err(|e| unknown(e.message))?;
    // "Not listed" must be proven: the primary worktree is the first entry
    // (review N2) and no entry matches, by text or by the one matcher.
    if !primary_first(at, &after, common_dir).map_err(|e| unknown(e.to_string()))? {
        return Err(unknown(
            "the listing does not start with the primary worktree".to_owned(),
        ));
    }
    let mut still = false;
    for l in &after {
        let m = if l.path == listed {
            Match::Yes
        } else {
            same_worktree(at, &l.path, path).map_err(|e| unknown(e.to_string()))?
        };
        match m {
            Match::Yes => still = true,
            Match::Unsure => {
                return Err(unknown(format!(
                    "git lists {}, which differs from it only in letter case",
                    l.path
                )));
            }
            Match::No => {}
        }
    }
    let error = match &ran {
        Ok(out) if out.success() => None,
        Ok(out) => {
            let mut e = failed("git worktree remove", out);
            if out.end == GitEnd::TimedOut {
                e.message.push_str("; files may already be deleted");
            }
            Some(e)
        }
        Err(e) => Some(BrotError::new(
            ErrorCode::ExternalTool,
            format!("git worktree remove could not start: {e}"),
        )),
    };
    if still {
        return Err(release(error.unwrap_or_else(|| {
            BrotError::new(
                ErrorCode::ExternalTool,
                format!(
                    "git worktree remove exited 0 and git still lists {}",
                    path.display()
                ),
            )
        })));
    }
    let leftover = match stat_path(at, path) {
        Ok(found) => found.is_some(),
        Err(_) => true,
    };
    let detail = serde_json::json!({
        "path": path_text,
        "force": force,
        "stale_entry": stale_entry,
        "left_over": leftover.then_some(&path_text),
        "error": error.as_ref().map(|e| e.message.clone()),
    });
    match error {
        None => Ok(Step::Done(detail)),
        Some(mut e) => {
            if leftover {
                e.message
                    .push_str(&format!("; the directory {path_text} is left over"));
            }
            let end = if plan.plan().mode == Some(crate::config::DeleteMode::Archive) {
                End::Quarantined
            } else {
                End::Cleaned
            };
            Ok(Step::Ended(CleanOutcome {
                end: Some(end),
                exit: Some(e),
                // `Ended` replaces the interpreter's record of the earlier
                // effects, so the backup refs (§9.1 step 10d) are kept here.
                detail: serde_json::json!({
                    "effects": [
                        {
                            "effect": "GitBackupRefs",
                            "detail": { "backup_refs": plan
                                .plan()
                                .backup_refs
                                .iter()
                                .map(|r| serde_json::json!({ "ref": r.name, "sha": r.target }))
                                .collect::<Vec<_>>() },
                        },
                        { "effect": effect.name(), "detail": detail },
                    ]
                }),
            }))
        }
    }
}

/// After the repeat of step 10b under `--force`: whether `--force` stays.
///
/// Every key the repeat raises must be one stage 7 cleared, otherwise
/// `BROT509` (the host already refuses that; the effect checks again). The
/// files and submodule commits `--force` would delete must be exactly the
/// ones the plan listed: a file created after the plan was shown is a
/// difference, `BROT509`. When the repeat raises no key that selects
/// `--force`, `--force` is dropped and git's own check of the working tree
/// applies (§6.2 item 2).
fn force_after_repeat(again: &TypeCheck, plan: &ApprovedPlan) -> Result<bool, BrotError> {
    let keys = again.keys();
    let uncleared: Vec<String> = keys
        .iter()
        .filter(|k| !plan.cleared().contains(k))
        .map(ToString::to_string)
        .collect();
    if !uncleared.is_empty() {
        return Err(BrotError::new(
            ErrorCode::TargetChanged,
            format!(
                "the repeat of the checks before git worktree remove --force raised {}, which \
                 no override cleared; nothing was removed",
                uncleared.join(", ")
            ),
        ));
    }
    let lists = &plan.plan().lists;
    for r in &again.refusals {
        let listed = match r.key {
            RefusalKey::DirtyTree => &lists.dirty,
            RefusalKey::SubmoduleUnpushedCommits => &lists.submodule_commits,
            _ => continue,
        };
        if &r.evidence != listed {
            return Err(BrotError::new(
                ErrorCode::TargetChanged,
                format!(
                    "{} changed since the plan was shown ({}); nothing was removed",
                    r.key,
                    r.evidence.join(", ")
                ),
            ));
        }
    }
    Ok(keys.iter().any(|k| k.selects_force()))
}
