//! The worktree plan: `GitBackupRefs`, then `GitWorktreeRemove` (design
//! §6.2 "Worktree removal" and "Stale entry"). Lane C2.

use std::path::Path;

use super::stale_entry;
use super::worktree_checks::{Target, private_refs, read_head, status, submodules};
use crate::clean::model::{
    AreaKind, BackupRef, CleanPlan, Effect, GitFootprint, PlanLists, PlannedCapture, Root,
};
use crate::config::DeleteMode;
use crate::error::BrotError;
use crate::model::ObjectId;
use crate::ports::GitRunPort;
use crate::types::{ObjectView, PlanPorts};

/// `refs::next_backup_ref`, passed in so the plan can be tested alone.
pub(crate) type NextRef = fn(&Path, ObjectId, &dyn GitRunPort) -> Result<String, BrotError>;

/// The default worktree plan: `archive` for a live linked worktree, falling
/// back cleanly to `backup-ref` for a stale entry whose directory is missing
/// (P28).
///
/// # Errors
/// As `ObjectType::plan_clean`.
pub fn plan_clean(obj: &ObjectView<'_>, ports: &PlanPorts<'_>) -> Result<CleanPlan, BrotError> {
    plan_with_mode(
        obj,
        Some(DeleteMode::Archive),
        ports,
        super::refs::next_backup_ref,
    )
}

/// The worktree plan for a selectable delete mode (`Archive`, `BackupRef`, or
/// `Hard`; `None` resolves as `Archive` for a live worktree and `BackupRef`
/// for a stale entry; P23, P28).
///
/// # Errors
/// As `ObjectType::plan_clean`.
pub fn plan_clean_with_mode(
    obj: &ObjectView<'_>,
    mode: Option<DeleteMode>,
    ports: &PlanPorts<'_>,
) -> Result<CleanPlan, BrotError> {
    plan_with_mode(obj, mode, ports, super::refs::next_backup_ref)
}

/// [`plan_clean`] with the backup-ref numbering given (defaults to
/// `BackupRef` so P05 worktree-removal tests exercise ref-only removal;
/// see [`plan_with_mode`] for `Archive` and `Hard`).
#[cfg(test)]
pub(crate) fn plan_with(
    obj: &ObjectView<'_>,
    ports: &PlanPorts<'_>,
    next_ref: NextRef,
) -> Result<CleanPlan, BrotError> {
    plan_with_mode(obj, Some(DeleteMode::BackupRef), ports, next_ref)
}

/// [`plan_clean_with_mode`] with the backup-ref numbering given.
pub(crate) fn plan_with_mode(
    obj: &ObjectView<'_>,
    mode: Option<DeleteMode>,
    ports: &PlanPorts<'_>,
    next_ref: NextRef,
) -> Result<CleanPlan, BrotError> {
    let cp = &ports.check;
    let t = Target::resolve(obj, cp)?;
    let head = read_head(cp.git, &t.git_cwd)?;

    // Resolve the effective mode: `Archive` on a stale entry whose directory
    // is already missing falls back cleanly to `BackupRef` (explicit
    // `--mode archive` on a stale entry is refused earlier in the clean
    // pipeline with `BROT503`).
    let effective_mode = match (mode, t.live) {
        (Some(DeleteMode::Hard), _) => DeleteMode::Hard,
        (Some(DeleteMode::BackupRef), _) => DeleteMode::BackupRef,
        (Some(DeleteMode::Archive) | None, true) => DeleteMode::Archive,
        (Some(DeleteMode::Archive) | None, false) => DeleteMode::BackupRef,
        (Some(_), true) => DeleteMode::Archive,
        (Some(_), false) => DeleteMode::BackupRef,
    };

    let mut lists = PlanLists::default();
    let mut ignored_exact = None;
    if t.live {
        let st = status(cp.git, &t.path, true)?;
        lists.ignored = st.ignored;
        lists.dirty = st.dirty;
        ignored_exact = Some(st.ignored_exact);
        lists.submodule_commits = submodules(cp, &t.path)?.unpushed;
    } else if head.is_some() {
        lists.staged = stale_entry::staged(cp, &t.entry)?;
    }

    if effective_mode == DeleteMode::Hard {
        return Ok(CleanPlan {
            effects: vec![Effect::GitWorktreeRemove {
                common_dir: t.common.clone(),
                path: t.path.clone(),
                force: false,
                stale_entry: !t.live,
            }],
            roots: vec![Root {
                path: t.path.clone(),
                must_be_absent: !t.live,
            }],
            captures: Vec::new(),
            git: Some(GitFootprint {
                common_dir: t.common.clone(),
                refs: Vec::new(),
                worktree_dir: t.live.then(|| t.path.clone()),
                admin_entry: Some(t.entry.clone()),
                config_sections: Vec::new(),
            }),
            backup_refs: Vec::new(),
            lists,
            mode: Some(DeleteMode::Hard),
            ignored_exact,
        });
    }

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

    let mut effects = vec![Effect::GitBackupRefs {
        // The transaction runs where HEAD and the private refs
        // are this worktree's own (design §6.2 "Ref transactions").
        common_dir: t.git_cwd.clone(),
        refs: refs.clone(),
    }];
    let captures = if effective_mode == DeleteMode::Archive {
        effects.push(Effect::GitWorktreeArchive {
            common_dir: t.common.clone(),
            path: t.path.clone(),
            head,
            branch: t.listed.branch.clone(),
            backup_refs: refs.clone(),
        });
        lists.restore_command = Some(format!("brot object restore {}", obj.id));
        vec![PlannedCapture {
            root: t.path.clone(),
            area: AreaKind::Central,
            area_dir: cp.env.central_area(),
            machine_id: ports.machine_id.to_owned(),
        }]
    } else {
        lists.restore_command = Some(restore_command(&t, &base, &private));
        Vec::new()
    };
    effects.push(Effect::GitWorktreeRemove {
        common_dir: t.common.clone(),
        path: t.path.clone(),
        force: false,
        stale_entry: !t.live,
    });

    Ok(CleanPlan {
        effects,
        roots: vec![Root {
            path: t.path.clone(),
            must_be_absent: !t.live,
        }],
        captures,
        git: Some(GitFootprint {
            common_dir: t.common.clone(),
            refs: refs.iter().map(|r| r.name.clone()).collect(),
            worktree_dir: t.live.then(|| t.path.clone()),
            admin_entry: Some(t.entry.clone()),
            config_sections: Vec::new(),
        }),
        backup_refs: refs,
        lists,
        mode: Some(effective_mode),
        ignored_exact,
    })
}

/// The command that brings the worktree back: `git worktree add <path>
/// <branch>`, or `--detach` at the HEAD backup ref; then each private ref
/// put back from its backup.
fn restore_command(t: &Target, base: &str, private: &[(String, String)]) -> String {
    let branch = t
        .listed
        .branch
        .as_deref()
        .and_then(|b| b.strip_prefix("refs/heads/"));
    undo_line(
        &t.common.display().to_string(),
        &t.path.display().to_string(),
        branch,
        base,
        private,
    )
}

/// [`restore_command`]'s line, each command quoted as every other paste
/// line is (`cloud::display_command`); the whole line is withheld by the
/// same rule when any argument cannot be shown (P09-T11).
fn undo_line(
    common: &str,
    path: &str,
    branch: Option<&str>,
    base: &str,
    private: &[(String, String)],
) -> String {
    let words = |w: &[&str]| w.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    let mut commands = vec![match branch {
        Some(branch) => words(&["git", "-C", common, "worktree", "add", path, branch]),
        None => words(&[
            "git", "-C", common, "worktree", "add", "--detach", path, base,
        ]),
    }];
    for (name, _) in private {
        let rest = name.strip_prefix("refs/").unwrap_or(name);
        let backup = format!("{base}.private/{rest}");
        commands.push(words(&["git", "-C", path, "update-ref", name, &backup]));
    }
    let lines: Option<Vec<String>> = commands
        .iter()
        .map(|argv| crate::cloud::display_command(argv))
        .collect();
    lines.map_or_else(
        || format!("git worktree add from {base} ({})", crate::cloud::WITHHELD),
        |l| l.join(" && "),
    )
}

#[cfg(test)]
mod tests {
    use super::undo_line;

    /// P09-T11: the `undo:` line is quoted as `run:` is, and withheld as a
    /// whole when any argument is outside printable ASCII.
    #[test]
    fn the_undo_line_uses_the_paste_line_quoting() {
        let base = "refs/brot/backup/2/1";
        let private = [("refs/worktree/a b".to_owned(), "x".to_owned())];
        assert_eq!(
            undo_line("/r/.git", "/w/my tree", Some("it's"), base, &private),
            "git -C /r/.git worktree add '/w/my tree' 'it'\\''s' && git -C '/w/my tree' \
             update-ref 'refs/worktree/a b' 'refs/brot/backup/2/1.private/worktree/a b'"
        );
        assert_eq!(
            undo_line("/r/.git", "/w/t", None, base, &[]),
            "git -C /r/.git worktree add --detach /w/t refs/brot/backup/2/1"
        );
        let withheld = format!(
            "git worktree add from refs/brot/backup/2/1 ({})",
            crate::cloud::WITHHELD
        );
        assert_eq!(
            undo_line("/r/.git", "/w/caf\u{e9}", None, base, &[]),
            withheld
        );
        let odd = [("refs/worktree/a\nb".to_owned(), "x".to_owned())];
        assert_eq!(
            undo_line("/r/.git", "/w/t", Some("main"), base, &odd),
            withheld
        );
    }
}
