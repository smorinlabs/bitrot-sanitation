//! Human summaries only. The complete view stays available for inspection,
//! including the same refusals, notes and selected effect variants.
use super::{ObjectId, PlanView, RefusalKey, Value, context, lines, list};
use crate::clean::sanity::SanityReport;
use std::path::Path;

// Shorten only typed display values, never commands, refs or arbitrary text.
fn display_path(path: &str, home: &Path) -> String {
    if home.is_absolute()
        && home.parent().is_some()
        && let Some(prefix) = home.to_str()
        && !prefix.contains(char::is_control)
        && let Some(rest) = path.strip_prefix(prefix)
        && (rest.is_empty() || rest.starts_with('/'))
        && !path
            .split('/')
            .skip(1)
            .any(|part| matches!(part, "." | ".." | ""))
    {
        return format!("~{rest}");
    }
    path.to_owned()
}

fn short_commit<'a>(p: &PlanView, sha: &'a str) -> &'a str {
    if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return sha;
    }
    let prefix = &sha[..12];
    let ambiguous = p
        .backup_refs
        .iter()
        .filter_map(|r| r.split_once(" -> ").map(|(_, target)| target))
        .chain(
            p.effects
                .iter()
                .flat_map(|e| [e["head"].as_str(), e["sha"].as_str()])
                .flatten(),
        )
        .any(|other| other != sha && other.starts_with(prefix));
    if ambiguous { sha } else { prefix }
}

fn backup_label(p: &PlanView, backup: &str) -> String {
    backup.split_once(" -> ").map_or_else(
        || backup.to_owned(),
        |(name, sha)| format!("{name} -> {}", short_commit(p, sha)),
    )
}

fn effect<'a>(p: &'a PlanView, name: &str) -> Option<&'a Value> {
    p.effects.iter().find(|e| e["effect"] == name)
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The number of listed paths already includes each collapsed directory.
/// Count the entries hidden below them from the walk, never from display text.
fn scope(p: &PlanView, sanity: &SanityReport, out: &mut Vec<String>) {
    let listed = count(p.paths.len(), "listed path", "listed paths");
    out.push(format!("  Scope: {listed}"));
    if p.ignored.is_empty() {
        return;
    }
    let ignored = count(p.ignored.len(), "ignored path", "ignored paths");
    out.push(format!(
        "  Permanent loss: {ignored} and their contents. No backup."
    ));
    let dirs = p.ignored.iter().filter(|s| s.ends_with('/')).count();
    if dirs > 0 {
        let walked: usize = sanity
            .manifests
            .iter()
            .filter_map(|(_, m)| m.as_ref())
            .map(|m| m.entries.len())
            .sum();
        let nested = count(
            walked.saturating_sub(p.paths.len()),
            "nested entry",
            "nested entries",
        );
        let directories = count(dirs, "directory", "directories");
        let other = count(p.ignored.len() - dirs, "other path", "other paths");
        out.push(format!("    Listed: {directories} and {other}"));
        out.push(format!(
            "    Inside those directories: {nested} beyond the list"
        ));
    }
}

fn worktree(
    id: ObjectId,
    p: &PlanView,
    remove: &Value,
    sanity: &SanityReport,
    home: &Path,
    fits: Option<&dyn Fn(&str) -> bool>,
) -> Vec<String> {
    let archive = effect(p, "GitWorktreeArchive");
    let stale = remove["stale_entry"] == true;
    let action = if archive.is_some() {
        "Archive and remove worktree"
    } else if stale {
        "Remove stale worktree entry"
    } else {
        "Remove worktree"
    };
    let header = format!(
        "{action} {id} (risk: {}, policy: {})",
        p.risk_class, p.effective_policy
    );
    let mut out = if fits.is_some_and(|fits| !fits(&header)) {
        stacked_header(id, p, action)
    } else {
        vec![header]
    };
    out.push(format!(
        "  Root: {}",
        display_path(remove["path"].as_str().unwrap_or_default(), home)
    ));
    if let Some(a) = archive {
        if let Some(branch) = a["branch"].as_str() {
            out.push(format!("  Branch: {branch}"));
        } else {
            out.push("  Detached HEAD".into());
        }
        out.push(
            "  Save HEAD, staged and unstaged patches, and non-ignored untracked files.".into(),
        );
    } else if p.mode == "hard" {
        out.push("  Hard deletion: no backup or restore.".into());
    } else if p.backup_refs.is_empty() {
        out.push("  No Git refs to back up. No files saved.".into());
    } else {
        out.push("  Back up Git refs only. Staged and uncommitted changes will be lost.".into());
    }
    if remove["force"] == true {
        out.push("  Planned Git command: git worktree remove --force".into());
    }
    for backup in &p.backup_refs {
        out.push(format!("  Backup ref: {}", backup_label(p, backup)));
    }
    if let Some(cmd) = &p.restore_command
        && !p.backup_refs.is_empty()
    {
        out.push(format!("  Restore before purge: {cmd}"));
    }
    if !stale {
        scope(p, sanity, &mut out);
    }
    out
}

fn stacked_header(id: ObjectId, p: &PlanView, action: &str) -> Vec<String> {
    vec![
        format!("{id}: {action}"),
        format!("  Risk: {}", p.risk_class),
        format!("  Policy: {}", p.effective_policy),
    ]
}

fn branch(
    id: ObjectId,
    p: &PlanView,
    e: &Value,
    home: &Path,
    fits: Option<&dyn Fn(&str) -> bool>,
) -> Vec<String> {
    let name = e["ref"].as_str().unwrap_or_default();
    let repo = display_path(e["common_dir"].as_str().unwrap_or_default(), home);
    let header = format!(
        "Delete local branch {name} ({id}, risk: {}, policy: {})",
        p.risk_class, p.effective_policy
    );
    let mut out = if fits.is_some_and(|fits| !fits(&header)) {
        let mut lines = stacked_header(id, p, "Delete local branch");
        lines.push(format!("  Branch: {name}"));
        lines
    } else {
        vec![header]
    };
    out.push(format!("  Repository: {repo}"));
    let tip = short_commit(p, e["sha"].as_str().unwrap_or_default());
    if let Some(backup) = e["backup_ref"].as_str() {
        out.push(format!("  Save tip {tip} until purge"));
        out.push(format!("  Backup ref: {backup} (branch settings excluded)"));
    } else {
        out.push(format!("  Tip: {tip}"));
        out.push("  Hard deletion: no backup or restore.".into());
    }
    out
}

fn exceptions(p: &PlanView, sanity: &SanityReport, out: &mut Vec<String>) {
    for r in &p.refusals {
        let state = if r.overridden() {
            "Overridden by brot (risk remains)"
        } else {
            "Blocked"
        };
        out.push(format!("  {state}: {}", r.key));
        match r.key {
            RefusalKey::StatefulFile => {
                let files = count(
                    sanity.stateful_files.len(),
                    "stateful path",
                    "stateful paths",
                );
                out.push(format!("    At risk of permanent loss: {files}"));
            }
            RefusalKey::IgnoredRepository => {
                out.push(
                    "    Unchecked nested repositories will be lost, including local work.".into(),
                );
            }
            _ => out.push(format!("    {}", r.message)),
        }
        for entry in &r.evidence {
            out.push(format!("    {}", super::relative(&p.roots, entry)));
        }
    }
    // Stage 4 evidence and stage 5 lists come from separate reads. Show
    // additional paths if they differ, without repeating the common case.
    let shown: std::collections::BTreeSet<_> = p
        .refusals
        .iter()
        .filter(|r| {
            matches!(
                r.key,
                RefusalKey::DirtyTree | RefusalKey::SubmoduleUnpushedCommits
            )
        })
        .flat_map(|r| &r.evidence)
        .collect();
    for (label, items) in [
        ("Modified or untracked", &p.dirty),
        ("Staged", &p.staged),
        ("Unpushed submodule commit", &p.submodule_commits),
    ] {
        for item in items.iter().filter(|item| !shown.contains(item)) {
            out.push(format!("  {label}: {item}"));
        }
    }
    if let Some(loss) = &p.ignored_loss {
        // The recursive ignored-file check can find additional paths. Stage
        // 6 already supplied the complete count and capped evidence above.
        for path in &loss.stateful_files {
            if sanity.stateful_files.binary_search(path).is_err() {
                out.push(format!("  Ignored stateful file: {path}"));
            }
        }
        list(out, "Ignored outside the allowlist", &loss.not_allowlisted);
        for path in &loss.nested_git_repos {
            if !p
                .nested_repositories
                .iter()
                .any(|repo| path.strip_suffix("/.git") == Some(&repo.rel_path))
            {
                out.push(format!("  Ignored nested Git repository: {path}"));
            }
        }
        if let Some(reason) = &loss.unknown_reason {
            out.push(format!("  Could not verify ignored files: {reason}"));
        }
    }
    if !p.submodule_commits.is_empty() {
        out.push("  Submodule commits listed above will be lost.".into());
    }
}

/// Present the stage-9 decision. All other effects retain their specific
/// disclosures (including command provenance, blockers and preserved refs).
pub(crate) fn preview(
    id: ObjectId,
    p: &PlanView,
    sanity: &SanityReport,
    home: &Path,
    fits: Option<&dyn Fn(&str) -> bool>,
) -> Vec<String> {
    let mut out = if let Some(remove) = effect(p, "GitWorktreeRemove") {
        worktree(id, p, remove, sanity, home, fits)
    } else if let Some(local) = effect(p, "GitBranchDeleteLocal") {
        branch(id, p, local, home, fits)
    } else if p.effects.iter().any(|e| e["root"].is_string()) {
        let header = format!(
            "Clean {id} (mode: {}, risk: {}, policy: {})",
            p.mode, p.risk_class, p.effective_policy
        );
        let mut out = if fits.is_some_and(|fits| !fits(&header)) {
            stacked_header(id, p, &format!("Clean (mode: {})", p.mode))
        } else {
            vec![header]
        };
        for e in &p.effects {
            let name = e["effect"].as_str().unwrap_or_default();
            let action = super::effect_phrase(name).unwrap_or(name);
            out.push(format!("  Action: {action}"));
            if let Some(path) = e["root"].as_str() {
                out.push(format!("  Root: {}", display_path(path, home)));
            }
        }
        if p.mode == "trash" {
            out.push("  Recover from the Trash. Brot cannot restore this item.".into());
        }
        scope(p, sanity, &mut out);
        if p.mode == "hard" {
            out.push("  Hard deletion: no backup or restore.".into());
        } else {
            for c in &p.captures {
                out.push(format!(
                    "  Planned destination: {}",
                    display_path(&c.item_path, home)
                ));
            }
            if let Some(cmd) = &p.restore_command {
                out.push(format!("  Restore before purge: {cmd}"));
            }
        }
        out
    } else {
        let mut full = vec![format!("clean {id}:")];
        full.extend(lines(p));
        return full;
    };
    exceptions(p, sanity, &mut out);
    context(p, &mut out, "  ");
    for note in &p.notes {
        if let [root] = p.roots.as_slice()
            && sanity.notes.contains(note)
            && let Some((links, sample)) = note.split_once(
                " inside gitignored worktree directories will be unlinked (targets untouched): ",
            )
            && let Some(first) = sample.strip_prefix(&format!("{root}/"))
        {
            // Stage 6 already caps this sample. Keep its total and "(+ N more)".
            out.push(format!("  Remove {links}. Link targets stay intact."));
            // Only detach a suffix supplied by the three-link sample cap.
            // A real target can itself end in "(+ N more)".
            let more = links
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<usize>().ok())
                .filter(|&n| n > 3)
                .map(|n| format!("(+ {} more)", n - 3));
            let sample = more
                .as_ref()
                .and_then(|suffix| first.strip_suffix(&format!(", {suffix}")));
            for entry in sample.unwrap_or(first).split(&format!(", {root}/")) {
                out.push(format!("    {entry}"));
            }
            if let (Some(_), Some(more)) = (sample, more) {
                out.push(format!("    {more}"));
            }
        } else {
            out.push(format!("  note: {note}"));
        }
    }
    out
}

/// Completed effects only. A late error can coexist with a recorded status
/// (for example a worktree directory left behind). Never infer success from
/// the mere presence of a plan, or from a temporary hard-delete capture.
#[must_use]
pub(crate) fn receipt(
    p: &PlanView,
    quarantined: bool,
    failed: bool,
    detail: &Value,
) -> Vec<String> {
    let mut out = Vec::new();
    if p.mode == "already-gone" {
        out.push("verified absent, nothing deleted".into());
    }
    if !failed {
        for e in &p.effects {
            let field = |key: &str| e[key].as_str().unwrap_or_default();
            let action = match field("effect") {
                "GitWorktreeRemove" if e["stale_entry"] == true => {
                    format!("Removed stale worktree entry {}", field("path"))
                }
                "GitWorktreeRemove" => format!("Removed worktree {}", field("path")),
                "GitBranchDeleteLocal" => format!("Deleted local branch {}", field("ref")),
                "GitBranchDeleteRemote" => format!(
                    "Deleted remote branch {} on {}",
                    field("ref"),
                    field("remote")
                ),
                "GhPrClose" => format!("Closed pull request {}", field("url")),
                "GitTrackingRefPrune" => format!("Attempted to prune {}", field("tracking_ref")),
                "MarkOnly" => "recorded only".to_owned(),
                "Quarantine" => format!("Moved {} to quarantine", field("root")),
                "Trash" => format!("Moved {} to the Trash", field("root")),
                "Unlink" => format!("Permanently deleted {}", field("root")),
                _ => continue,
            };
            out.push(action);
        }
    }
    if quarantined {
        let label = match p.mode.as_str() {
            "archive" => "Archive",
            "hard" => "Quarantine path for any remaining data",
            _ => "Quarantine",
        };
        // A capture may retry beside the item after a cross-device rename.
        // Only archives have a fixed destination, including when a late Git
        // error replaces the archive effect's detail.
        let path = detail["effects"].as_array().and_then(|effects| {
            effects.iter().find_map(|e| {
                e["detail"]["item_path"]
                    .as_str()
                    .or_else(|| e["detail"]["bundle"].as_str())
            })
        });
        if let Some(path) = path {
            out.push(format!("{label}: {path}"));
        } else if p.mode == "archive" {
            for c in &p.captures {
                out.push(format!("{label}: {}", c.item_path));
            }
        }
    }
    for backup in &p.backup_refs {
        out.push(format!("Backup ref: {backup}"));
    }
    if let Some(cmd) = &p.restore_command
        && p.mode != "hard"
        && (quarantined || !p.backup_refs.is_empty())
    {
        out.push(format!("Restore: {cmd}"));
    } else if p.mode == "hard" && !quarantined && effect(p, "MarkOnly").is_none() {
        out.push("Hard deletion: no backup or restore.".into());
    }
    if p.mode == "trash" {
        out.push("Recover from the Trash. Brot cannot restore this item.".into());
    }
    if !p.ignored.is_empty() {
        let ignored = count(p.ignored.len(), "ignored path", "ignored paths");
        out.push(format!(
            "Not recoverable from brot: {ignored} and their contents."
        ));
    }
    if p.mode == "backup-ref" && (!p.dirty.is_empty() || !p.staged.is_empty()) {
        out.push("Git refs only. Uncommitted changes were not saved.".into());
    }
    if !p.submodule_commits.is_empty() {
        out.push("Unpushed submodule commits were not saved.".into());
    }
    if let Some(branch) = &p.preserved_branch {
        out.push(format!("Preserved branch: {branch}"));
    }
    if effect(p, "GitBranchDeleteLocal").is_some() {
        out.extend(p.notes.iter().map(|n| format!("note: {n}")));
    }
    context(p, &mut out, "");
    out
}
