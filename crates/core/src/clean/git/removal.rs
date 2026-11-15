//! The worktree plan: `GitBackupRefs`, then `GitWorktreeRemove` (design
//! §6.2 "Worktree removal" and "Stale entry"). Lane C2.

use std::path::Path;

use super::stale_entry;
use super::worktree_checks::{Target, private_refs, read_head, status, submodules};
use crate::clean::model::{BackupRef, CleanPlan, Effect, GitFootprint, PlanLists, Root};
use crate::error::BrotError;
use crate::model::ObjectId;
use crate::ports::GitRunPort;
use crate::types::{ObjectView, PlanPorts};

/// `refs::next_backup_ref`, passed in so the plan can be tested alone.
pub(crate) type NextRef = fn(&Path, ObjectId, &dyn GitRunPort) -> Result<String, BrotError>;

/// The plan.
///
/// # Errors
/// As `ObjectType::plan_clean`.
pub fn plan_clean(obj: &ObjectView<'_>, ports: &PlanPorts<'_>) -> Result<CleanPlan, BrotError> {
    plan_with(obj, ports, super::refs::next_backup_ref)
}

/// [`plan_clean`] with the backup-ref numbering given.
pub(crate) fn plan_with(
    obj: &ObjectView<'_>,
    ports: &PlanPorts<'_>,
    next_ref: NextRef,
) -> Result<CleanPlan, BrotError> {
    let cp = &ports.check;
    let t = Target::resolve(obj, cp)?;
    let head = read_head(cp.git, &t.git_cwd)?;
    let private = private_refs(cp.git, &t.git_cwd)?;
    let base = next_ref(&t.common, obj.id, cp.git)?;

    let mut refs = Vec::new();
    if let Some(h) = &head {
        refs.push(BackupRef {
            name: base.clone(),
            target: h.clone(),
            source_ref: Some("HEAD".to_owned()),
        });
    }
    for (name, sha) in &private {
        let rest = name.strip_prefix("refs/").unwrap_or(name);
        refs.push(BackupRef {
            name: format!("{base}.private/{rest}"),
            target: sha.clone(),
            source_ref: Some(name.clone()),
        });
    }

    let mut lists = PlanLists::default();
    if t.live {
        let st = status(cp.git, &t.path, true)?;
        lists.ignored = st.ignored;
        lists.dirty = st.dirty;
        lists.submodule_commits = submodules(cp, &t.path)?.unpushed;
    } else if head.is_some() {
        lists.staged = stale_entry::staged(cp, &t.entry)?;
    }
    lists.restore_command = Some(restore_command(&t, &base, &private));

    Ok(CleanPlan {
        effects: vec![
            Effect::GitBackupRefs {
                // The transaction runs where HEAD and the private refs
                // are this worktree's own (design §6.2 "Ref transactions").
                common_dir: t.git_cwd.clone(),
                refs: refs.clone(),
            },
            Effect::GitWorktreeRemove {
                common_dir: t.common.clone(),
                path: t.path.clone(),
                force: false,
                stale_entry: !t.live,
            },
        ],
        roots: vec![Root {
            path: t.path.clone(),
            must_be_absent: !t.live,
        }],
        captures: Vec::new(),
        git: Some(GitFootprint {
            common_dir: t.common.clone(),
            refs: refs.iter().map(|r| r.name.clone()).collect(),
            worktree_dir: t.live.then(|| t.path.clone()),
            admin_entry: Some(t.entry.clone()),
            config_sections: Vec::new(),
        }),
        backup_refs: refs,
        lists,
        mode: None,
    })
}

/// The command that brings the worktree back: `git worktree add <path>
/// <branch>`, or `--detach` at the HEAD backup ref; then each private ref
/// put back from its backup.
fn restore_command(t: &Target, base: &str, private: &[(String, String)]) -> String {
    let common = t.common.display().to_string();
    let path = t.path.display().to_string();
    let mut cmd = match t
        .listed
        .branch
        .as_deref()
        .and_then(|b| b.strip_prefix("refs/heads/"))
    {
        Some(branch) => shell_words::join(["git", "-C", &common, "worktree", "add", &path, branch]),
        None => shell_words::join([
            "git", "-C", &common, "worktree", "add", "--detach", &path, base,
        ]),
    };
    for (name, _) in private {
        let rest = name.strip_prefix("refs/").unwrap_or(name);
        let backup = format!("{base}.private/{rest}");
        cmd.push_str(" && ");
        cmd.push_str(&shell_words::join([
            "git",
            "-C",
            &path,
            "update-ref",
            name,
            &backup,
        ]));
    }
    cmd
}
