//! The printed plan of stages 8 and 9 (design §9.1, §9.3): what a dry run
//! prints, what the confirmation prompt lists, and what a real run reports.
//! A dry run's view equals the executed one except for the quarantine
//! `<n>`, which it prints as `<n>`.

mod human;

pub(crate) use human::preview;
pub(crate) use human::receipt;

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Value, json};

use super::ignored::IgnoredLossReport;
use super::model::{CleanPlan, Effect, NestedRepo, Refusal, RefusalKey, RiskClass, WalkManifest};
use super::overrides::Gate;
use super::policy;
use crate::config::CleanPolicy;
use crate::model::{ObjectId, QuarantineItemId};

/// One refusal as printed: its key, risk class, and whether an `--override`
/// cleared it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefusalView {
    /// `<code>:<reason>`.
    pub key: RefusalKey,
    /// `soft-risk` (overridable) or `hard-stop` (never overridable).
    pub risk_class: RiskClass,
    /// One line for a person.
    pub message: String,
    /// What was found.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    /// Whether a given `--override` clears it.
    pub cleared: bool,
}

impl RefusalView {
    /// A named key can match even though a stale worktree makes it a hard stop.
    #[must_use]
    pub fn overridden(&self) -> bool {
        self.cleared && self.risk_class != RiskClass::HardStop
    }
}

/// A planned capture as printed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaptureView {
    /// The root that is moved.
    pub root: String,
    /// `central` or `beside-item`.
    pub area: super::model::AreaKind,
    /// The item path; `<n>` until step 10a assigns the row.
    pub item_path: String,
}

/// The plan of one object, as printed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanView {
    /// The delete mode, or `not applicable` (P05-TS19).
    pub mode: String,
    /// The effective cleanup policy in force (`[clean] policy`, P22).
    pub effective_policy: CleanPolicy,
    /// The overall risk class of this plan (`low`, `soft-risk`, `hard-stop`, P22).
    pub risk_class: RiskClass,
    /// The effects, in order, each with its fields.
    pub effects: Vec<Value>,
    /// The filesystem roots.
    pub roots: Vec<String>,
    /// The resolved paths of step 6a (gitignored worktree directories are
    /// collapsed to one summary entry each).
    pub paths: Vec<String>,
    /// Where each captured root goes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub captures: Vec<CaptureView>,
    /// The backup refs, `name -> target`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub backup_refs: Vec<String>,
    /// Files git ignores that the removal deletes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ignored: Vec<String>,
    /// Structured `B1` `.env`/ignored-loss classification for live worktrees
    /// (L2-CLEAN-PLAN).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignored_loss: Option<IgnoredLossReport>,
    /// Modified and untracked files the removal deletes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dirty: Vec<String>,
    /// Staged paths (stale entry).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub staged: Vec<String>,
    /// Submodule commits on no remote-tracking branch.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub submodule_commits: Vec<String>,
    /// Eligible nested repositories found in step 6d (P25).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nested_repositories: Vec<NestedRepo>,
    /// How to undo it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restore_command: Option<String>,
    /// Remote head branch preserved by PR `close` mode (P23).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preserved_branch: Option<String>,
    /// Every collected refusal (stages 4 and 6b).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refusals: Vec<RefusalView>,
    /// Given `--override` keys that matched no refusal.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unused_overrides: Vec<RefusalKey>,
    /// Whether the object's sessions read as orphaned (step 2f).
    pub orphaned: bool,
    /// Who set the printed command (a cloud object's delete command,
    /// design §11); absent for every other plan.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_source: Option<CommandSource>,
    /// The blockers step 2c did not evaluate, because evaluating them
    /// would run a check command, which `object clean` never does (design
    /// §9.3, §11): their stored state stands.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub not_evaluated: Vec<NotEvaluated>,
    /// Facts a person should see before consenting, one line each
    /// ([`unloaded_project_configs`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// A note for each `.brot/brot_config.toml` in the walk that is not the
/// project file this run loaded (`loaded`): it is an ordinary file of the
/// object and is cleaned with it (review m2, owner decision 2026-11-15:
/// no rule change, only the note).
#[must_use]
pub fn unloaded_project_configs(
    manifests: &[(PathBuf, Option<WalkManifest>)],
    loaded: Option<&Path>,
) -> Vec<String> {
    manifests
        .iter()
        .filter_map(|(root, m)| Some((root, m.as_ref()?)))
        .flat_map(|(root, m)| m.entries.iter().map(move |e| root.join(&e.rel)))
        .filter(|p| {
            p.file_name().is_some_and(|n| n == "brot_config.toml")
                && p.parent()
                    .and_then(Path::file_name)
                    .is_some_and(|n| n == ".brot")
                && Some(p.as_path()) != loaded
        })
        .map(|p| {
            format!(
                "{} is a brot project config this run did not load; it will be cleaned with \
                 the object",
                p.display()
            )
        })
        .collect()
}

/// Who set a printed command, from the action log (design §11, P06 review
/// F3, F4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandSource {
    /// The setter of the current command; `null` when not recorded.
    pub set_by: Option<crate::service::SetBy>,
    /// When the current setter is not a human: the newest earlier `human`
    /// setter of this object's command, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earlier_human_set_by: Option<crate::service::SetBy>,
}

/// A blocker step 2c left as it was (design §9.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NotEvaluated {
    /// The blocker.
    pub blocker: crate::model::BlockerId,
    /// Its condition and reference, as `blocker list` shows them.
    pub condition: String,
    /// Its stored state, which stands.
    pub state: crate::model::BlockerState,
    /// When it was last evaluated (`null`: never, for example a state set
    /// by hand or by an import).
    pub last_evaluated_at: Option<String>,
    /// That evaluation's result (`true`, `false`, `unknown`).
    pub last_result: Option<String>,
    /// Why it was not evaluated.
    pub reason: String,
}

/// Why a printed command has no `run:` line (P06 review F1, round 2).
pub const UNSHOWABLE: &str = "cannot be shown on one line (an argument holds a character \
     outside printable ASCII); the exact argument vector is `argv` in -o json";

/// An effect's printed form: its name and fields.
#[must_use]
pub fn effect_view(e: &Effect) -> Value {
    let p = |p: &Path| p.display().to_string();
    match e {
        Effect::Quarantine { root } | Effect::Unlink { root } | Effect::Trash { root } => {
            json!({ "effect": e.name(), "root": p(root) })
        }
        Effect::GitBackupRefs { common_dir, refs } => json!({
            "effect": e.name(),
            "common_dir": p(common_dir),
            "refs": refs.iter().map(|r| format!("{} -> {}", r.name, r.target)).collect::<Vec<_>>(),
        }),
        Effect::GitWorktreeArchive {
            common_dir,
            path,
            head,
            branch,
            backup_refs,
        } => json!({
            "effect": e.name(),
            "common_dir": p(common_dir),
            "path": p(path),
            "head": head,
            "branch": branch,
            "backup_refs": backup_refs.iter().map(|r| format!("{} -> {}", r.name, r.target)).collect::<Vec<_>>(),
        }),
        Effect::GitWorktreeRemove {
            common_dir,
            path,
            force,
            stale_entry,
        } => json!({
            "effect": e.name(),
            "common_dir": p(common_dir),
            "path": p(path),
            "force": force,
            "stale_entry": stale_entry,
        }),
        Effect::GitBranchDeleteLocal {
            common_dir,
            branch_ref,
            sha,
            backup_ref,
        } => json!({
            "effect": e.name(),
            "common_dir": p(common_dir),
            "ref": branch_ref,
            "sha": sha,
            "backup_ref": backup_ref,
        }),
        Effect::GitBranchDeleteRemote {
            common_dir,
            remote,
            branch_ref,
            sha,
            backup_ref,
            tracking_ref,
        } => json!({
            "effect": e.name(),
            "common_dir": p(common_dir),
            "remote": remote,
            "ref": branch_ref,
            "sha": sha,
            "backup_ref": backup_ref,
            "tracking_ref": tracking_ref,
        }),
        Effect::GitTrackingRefPrune {
            common_dir,
            tracking_ref,
            sha,
        } => json!({
            "effect": e.name(),
            "common_dir": p(common_dir),
            "tracking_ref": tracking_ref,
            "sha": sha,
        }),
        Effect::GhPrClose {
            url,
            preserved_branch,
        } => match preserved_branch {
            Some(branch) => json!({
                "effect": e.name(),
                "url": url,
                "keep_branch": true,
                "preserved_branch": branch,
            }),
            None => json!({ "effect": e.name(), "url": url, "keep_branch": true }),
        },
        Effect::MarkOnly => json!({ "effect": e.name() }),
        // One line that, pasted into sh, bash or zsh, runs exactly `argv`;
        // `null` when no such line can show it (design §11).
        Effect::PrintCommand { argv, then } => json!({
            "effect": e.name(),
            "command": crate::cloud::display_command(argv),
            "argv": argv,
            "then": then,
        }),
    }
}

/// What the view is built from.
#[derive(Clone, Copy)]
pub struct ViewInput<'a> {
    /// The object.
    pub object: ObjectId,
    /// The plan stage 5 produced; when approved, with its selected variants.
    pub plan: &'a CleanPlan,
    /// Step 6a's manifests.
    pub manifests: &'a [(PathBuf, Option<WalkManifest>)],
    /// Every collected refusal.
    pub collected: &'a [Refusal],
    /// Stage 7's decision.
    pub gate: &'a Gate,
    /// Step 2f.
    pub orphaned: bool,
    /// The row step 10a wrote; `None` prints `<n>`.
    pub item: Option<QuarantineItemId>,
    /// The effective `[clean] policy` in force (P22).
    pub effective_policy: CleanPolicy,
    /// Whether the worktree check took the stale-entry plan (affects
    /// `BROT504:submodules` risk class).
    pub stale_entry: bool,
}

/// Project a root's walked manifest into `PlanView.paths`, collapsing
/// descendants of gitignored directories (`ignored_dirs`, relative to `root`)
/// into a single summary line per directory so large build/virtualenv trees do
/// not flood the printed plan. `WalkManifest` itself is unchanged.
fn summarized_paths(root: &Path, manifest: &WalkManifest, ignored_dirs: &[&Path]) -> Vec<String> {
    let d = |p: &Path| p.display().to_string();
    if ignored_dirs.is_empty() {
        return manifest
            .entries
            .iter()
            .map(|e| {
                if e.rel.as_os_str().is_empty() {
                    d(root)
                } else {
                    d(&root.join(&e.rel))
                }
            })
            .collect();
    }
    let mut top: Vec<&Path> = ignored_dirs.to_vec();
    top.sort();
    top.dedup();
    let mut dirs: Vec<&Path> = Vec::with_capacity(top.len());
    for dir in top {
        if !dirs.iter().any(|outer| dir.starts_with(outer)) {
            dirs.push(dir);
        }
    }
    let mut counts: std::collections::BTreeMap<&Path, usize> =
        dirs.iter().map(|&dir| (dir, 0)).collect();
    for e in &manifest.entries {
        if e.rel.as_os_str().is_empty() {
            continue;
        }
        if let Some(&outer) = dirs
            .iter()
            .find(|&&dir| e.rel.as_path() != dir && e.rel.starts_with(dir))
        {
            *counts.entry(outer).or_insert(0) += 1;
        }
    }
    let mut out = Vec::new();
    for e in &manifest.entries {
        if e.rel.as_os_str().is_empty() {
            out.push(d(root));
            continue;
        }
        if let Some(&outer) = dirs.iter().find(|&&dir| e.rel.starts_with(dir)) {
            if e.rel.as_path() == outer {
                let n = counts.get(outer).copied().unwrap_or(0);
                let noun = if n == 1 { "entry" } else { "entries" };
                out.push(format!("{}/ (ignored, {n} {noun})", d(&root.join(&e.rel))));
            }
            continue;
        }
        out.push(d(&root.join(&e.rel)));
    }
    out
}

/// Build the printed plan.
#[must_use]
pub fn build(v: &ViewInput<'_>) -> PlanView {
    let d = |p: &Path| p.display().to_string();
    let ignored_dirs: Vec<&Path> = v
        .plan
        .lists
        .ignored
        .iter()
        .filter_map(|s| s.strip_suffix('/').filter(|p| !p.is_empty()).map(Path::new))
        .collect();
    let worktree_roots: Vec<&Path> = v
        .plan
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::GitWorktreeRemove { path, .. } => Some(path.as_path()),
            _ => None,
        })
        .collect();
    let paths = v
        .manifests
        .iter()
        .flat_map(|(root, m)| match m {
            Some(m) => {
                let apply_ignored = !ignored_dirs.is_empty()
                    && (worktree_roots.is_empty() || worktree_roots.contains(&root.as_path()));
                summarized_paths(root, m, if apply_ignored { &ignored_dirs } else { &[] })
            }
            None => vec![format!("{} (must be absent)", d(root))],
        })
        .collect();
    let lists = &v.plan.lists;
    let risk_class = policy::classify_plan(v.plan, v.collected, v.stale_entry);
    PlanView {
        mode: v
            .plan
            .mode
            .map_or_else(|| "not applicable".to_owned(), |m| m.as_str().to_owned()),
        effective_policy: v.effective_policy,
        risk_class,
        effects: v.plan.effects.iter().map(effect_view).collect(),
        roots: v.plan.roots.iter().map(|r| d(&r.path)).collect(),
        paths,
        captures: v
            .plan
            .captures
            .iter()
            .map(|c| CaptureView {
                root: d(&c.root),
                area: c.area,
                item_path: d(&v.item.map_or_else(
                    || c.item_path_placeholder(v.object),
                    |n| c.item_path(v.object, n),
                )),
            })
            .collect(),
        backup_refs: v
            .plan
            .backup_refs
            .iter()
            .map(|r| format!("{} -> {}", r.name, r.target))
            .collect(),
        ignored: lists.ignored.clone(),
        ignored_loss: None,
        dirty: lists.dirty.clone(),
        staged: lists.staged.clone(),
        submodule_commits: lists.submodule_commits.clone(),
        nested_repositories: Vec::new(),
        restore_command: lists.restore_command.clone(),
        preserved_branch: lists.preserved_branch.clone(),
        refusals: v
            .collected
            .iter()
            .map(|r| RefusalView {
                key: r.key,
                risk_class: r.key.risk_class(v.stale_entry),
                message: r.message.clone(),
                evidence: r.evidence.clone(),
                cleared: v.gate.cleared.contains(&r.key),
            })
            .collect(),
        unused_overrides: v.gate.unused.clone(),
        orphaned: v.orphaned,
        command_source: None,
        not_evaluated: Vec::new(),
        notes: Vec::new(),
    }
}

/// The plain-language phrase for an effect name, or `None` when unknown
/// (`PrintCommand` has its own `run:` rendering).
#[must_use]
fn effect_phrase(name: &str) -> Option<&'static str> {
    Some(match name {
        "Quarantine" => "move to quarantine",
        "Unlink" => "delete permanently after a verified capture",
        "Trash" => "move to the macOS Trash",
        "GitBackupRefs" => "save the Git references listed below",
        "GitWorktreeArchive" => "archive HEAD, patches and non-ignored untracked files",
        "GitWorktreeRemove" => "remove the worktree",
        "GitBranchDeleteLocal" => "delete the local branch",
        "GitBranchDeleteRemote" => "delete the remote branch",
        "GitTrackingRefPrune" => "prune the stale local tracking ref",
        "GhPrClose" => "close the pull request (its head branch is kept)",
        "MarkOnly" => "record as cleaned without changing files",
        _ => return None,
    })
}

fn effects(p: &PlanView, out: &mut Vec<String>) {
    for e in &p.effects {
        let name = e["effect"].as_str().unwrap_or_default();
        if name == "PrintCommand" {
            // brot runs nothing: the quoted command, who set it, then what
            // to do after it, one line each (the `then` text may hold
            // several).
            match e["command"].as_str() {
                Some(c) => out.push(format!("  run: {c}")),
                None => out.push(format!("  run: {UNSHOWABLE}")),
            }
            if let Some(src) = &p.command_source {
                match &src.set_by {
                    Some(s) => out.push(format!("  set by: {}", s.describe())),
                    None => out.push("  set by: not recorded".to_owned()),
                }
                if let Some(h) = &src.earlier_human_set_by {
                    out.push(format!(
                        "  note: a human set an earlier delete command ({}); it was changed since",
                        h.describe()
                    ));
                }
            }
            for l in e["then"].as_str().unwrap_or_default().lines() {
                out.push(format!("  then: {l}"));
            }
            continue;
        }
        let phrase = if name == "GitWorktreeRemove" && e["stale_entry"] == true {
            "remove the stale worktree entry"
        } else {
            effect_phrase(name).unwrap_or(name)
        };
        out.push(format!("  - {phrase}"));
        if effect_phrase(name).is_none() {
            // Preserve fields on unfamiliar effects without guessing their meaning.
            for (key, value) in e
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(k, _)| *k != "effect")
            {
                out.push(format!("    {key}: {value}"));
            }
            continue;
        }
        for (key, label) in [
            (
                "common_dir",
                if name == "GitBackupRefs" {
                    "Git directory"
                } else {
                    "Repository"
                },
            ),
            ("path", "Worktree"),
            ("root", "Target"),
            ("remote", "Remote"),
            ("ref", "Branch"),
            ("branch", "Branch"),
            ("head", "HEAD"),
            ("sha", "Tip"),
            ("tracking_ref", "Tracking ref"),
            ("url", "Pull request"),
        ] {
            if let Some(value) = e[key].as_str() {
                if matches!(key, "root" | "path" | "common_dir") && p.roots.as_slice() == [value] {
                    continue;
                }
                let line = format!("    {label}: {value}");
                if !out.contains(&line) {
                    out.push(line);
                }
            }
        }
        match name {
            "GitWorktreeRemove" => {
                let force = if e["force"] == true { "yes" } else { "no" };
                out.push(format!("    Git worktree remove uses --force: {force}"));
            }
            "GitWorktreeArchive" if e["branch"].is_null() => out.push("    Detached HEAD".into()),
            "GitBranchDeleteRemote" => {
                out.push("    Delete only if the remote tip still matches.".into())
            }
            "GitBranchDeleteLocal" => out.push("    Branch settings are not backed up.".into()),
            _ => {}
        }
    }
}

fn group(out: &mut Vec<String>, label: &str, items: &[String]) {
    if !items.is_empty() {
        out.push(format!("  {label} ({})", items.len()));
        out.extend(items.iter().map(|i| format!("    {i}")));
    }
}

/// Only abbreviate an exact, single root. Keep unrelated paths absolute,
/// including targets with a common string prefix but a different component.
fn relative<'a>(roots: &[String], path: &'a str) -> &'a str {
    if let [root] = roots
        && root.starts_with('/')
        && !root.contains(char::is_control)
    {
        if path == root {
            return ".";
        }
        if let Some(rest) = path.strip_prefix(root).and_then(|s| s.strip_prefix('/'))
            && !rest.split('/').any(|c| matches!(c, "" | ".." | "."))
        {
            return rest;
        }
    }
    path
}

fn inventory(p: &PlanView, out: &mut Vec<String>) {
    group(
        out,
        "Permanent loss: ignored paths and contents",
        &p.ignored,
    );
    if let Some(loss) = &p.ignored_loss {
        out.extend(ignored_lines(loss));
    }
    group(out, "Modified or untracked", &p.dirty);
    group(out, "Staged", &p.staged);
    group(out, "Unpushed submodule commits lost", &p.submodule_commits);
    for r in &p.nested_repositories {
        out.push(format!("  nested repository: {}", r.summary()));
    }
}

/// Ignored-file inspection is available even when planning stopped early.
#[must_use]
pub fn ignored_lines(loss: &IgnoredLossReport) -> Vec<String> {
    let mut out = Vec::new();
    if loss.status != "clean" || loss.allowlisted_verified > 0 {
        out.push(format!("  Sweep check for ignored files: {}", loss.status));
    }
    group(&mut out, "Ignored stateful files", &loss.stateful_files);
    group(
        &mut out,
        "Outside the sweep allowlist",
        &loss.not_allowlisted,
    );
    group(
        &mut out,
        "Ignored nested Git repositories",
        &loss.nested_git_repos,
    );
    group(
        &mut out,
        "Allowed by sweep, still excluded from backup",
        &loss.allowlisted_entries,
    );
    if let Some(reason) = &loss.unknown_reason {
        out.push(format!("  Could not verify ignored files: {reason}"));
    }
    out
}

/// Full inspection for dry runs, detailed confirmations and print-only commands.
#[must_use]
pub fn lines(p: &PlanView) -> Vec<String> {
    let mut out = vec![
        format!("  mode: {}", p.mode),
        format!("  policy: {}", p.effective_policy),
        format!("  risk: {}", p.risk_class),
    ];
    if p.effects.iter().any(|e| e["effect"] != "PrintCommand") {
        out.push("  Actions".into());
    }
    effects(p, &mut out);
    if let [root] = p.roots.as_slice() {
        out.push(format!("  Root for relative paths: {root}"));
    } else {
        list(&mut out, "Root", &p.roots);
    }
    for c in &p.captures {
        let area = match c.area {
            super::model::AreaKind::Central => "central area",
            super::model::AreaKind::BesideItem => "beside-item area",
        };
        let label = if p.mode == "hard" {
            "Temporary capture"
        } else {
            "Planned destination"
        };
        if p.roots.as_slice() != [c.root.as_str()] {
            out.push(format!("  Capture from: {}", c.root));
        }
        out.push(format!("  {label} ({area})"));
        out.push(format!("    {}", c.item_path));
    }
    for backup in &p.backup_refs {
        if let Some((name, target)) = backup.split_once(" -> ") {
            out.push(format!("  backup ref: {name}"));
            out.push(format!("    Commit: {target}"));
        } else {
            out.push(format!("  backup ref: {backup}"));
        }
    }
    match p.mode.as_str() {
        _ if p.effects.iter().any(|e| e["effect"] == "MarkOnly") => {}
        "hard" => out.push("  Hard deletion: no backup or restore.".into()),
        "trash" => out.push("  Recover from the Trash. Brot cannot restore this item.".into()),
        "backup-ref" if p.backup_refs.is_empty() => {
            out.push("  No Git refs to back up. No files saved.".into());
        }
        "backup-ref" if p.effects.iter().any(|e| e["effect"] == "GitWorktreeRemove") => {
            out.push("  Git refs only. Staged and uncommitted changes will be lost.".into());
        }
        _ => {}
    }
    if let Some(r) = &p.restore_command
        && p.mode != "hard"
        && (p.mode != "backup-ref" || !p.backup_refs.is_empty())
    {
        out.push(format!("  Restore before purge: {r}"));
    }
    if let Some(b) = &p.preserved_branch {
        out.push(format!("  preserved branch: {b}"));
    }
    for r in &p.refusals {
        let state = if r.overridden() {
            "overridden"
        } else {
            "blocked"
        };
        out.push(format!("  refusal: {} ({state}) [{}]", r.key, r.risk_class));
        if r.key == RefusalKey::StatefulFile {
            out.push("    These ignored files will be lost. Save a copy before cleaning.".into());
            out.push("    Check covers .env*, *.pem, *.db and *.sqlite* files.".into());
        } else {
            out.push(format!("    {}", r.message));
        }
        if !r.overridden() {
            match r.key {
                RefusalKey::UnevaluatedBlocker => {
                    out.push("    Recheck with brot blocker evaluate --all".into())
                }
                RefusalKey::DirtyTree => {
                    out.push("    Save local changes outside this worktree before retrying.".into())
                }
                RefusalKey::UnpushedCommits | RefusalKey::SubmoduleUnpushedCommits => {
                    out.push("    Keep a separate copy of these commits before retrying.".into());
                }
                _ => {}
            }
        }
        for e in &r.evidence {
            out.push(format!("    {}", relative(&p.roots, e)));
        }
    }
    if p.refusals.iter().any(RefusalView::overridden) {
        out.push("  A brot override bypasses a check. The risk remains.".into());
    }
    context(p, &mut out, "  ");
    for n in &p.notes {
        out.push(format!("  note: {n}"));
    }
    inventory(p, &mut out);
    if !p.paths.is_empty() {
        out.push(format!("  Paths ({})", p.paths.len()));
        out.extend(
            p.paths
                .iter()
                .map(|s| format!("    {}", relative(&p.roots, s))),
        );
    }
    out
}

fn list(out: &mut Vec<String>, label: &str, items: &[String]) {
    for i in items {
        out.push(format!("  {label}: {i}"));
    }
}

fn context(p: &PlanView, out: &mut Vec<String>, indent: &str) {
    for k in &p.unused_overrides {
        out.push(format!("{indent}unused override: {k}"));
    }
    for b in &p.not_evaluated {
        out.push(format!(
            "{indent}blocker {} ({}, {}): not evaluated: {}",
            b.blocker, b.condition, b.state, b.reason
        ));
    }
    if p.orphaned {
        out.push(format!("{indent}sessions: orphaned"));
    }
}

/// `s` with every occurrence of `old` that is not followed by a digit
/// replaced by `new` (`refs/brot/backup/9/1` never matches inside
/// `refs/brot/backup/9/10`).
fn swap(s: &str, old: &str, new: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(old) {
        let after = &rest[i + old.len()..];
        out.push_str(&rest[..i]);
        if after.starts_with(|c: char| c.is_ascii_digit()) {
            out.push_str(old);
        } else {
            out.push_str(new);
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The plan's backup-ref attempt, `refs/brot/backup/<obj-id>/<k>`.
fn backup_base(plan: &CleanPlan) -> Option<String> {
    let first = plan
        .backup_refs
        .first()
        .map(|r| r.name.as_str())
        .or_else(|| {
            plan.effects.iter().find_map(|e| match e {
                Effect::GitBranchDeleteLocal {
                    backup_ref: Some(r),
                    ..
                }
                | Effect::GitBranchDeleteRemote {
                    backup_ref: Some(r),
                    ..
                } => Some(r.as_str()),
                _ => None,
            })
        })?;
    Some(first.split(".private/").next().unwrap_or(first).to_owned())
}

/// Give `before` the backup-ref attempt number `now` uses, when the two
/// differ only in `<k>` for the same object: the step-10b repeat inside an
/// effect runs after this clean's own backup-ref transaction, which makes
/// the next free `<k>` one higher. Names only; every target, ref and list
/// is still compared.
pub fn renumber_backups(before: &mut CleanPlan, now: &CleanPlan) {
    let (Some(old), Some(new)) = (backup_base(before), backup_base(now)) else {
        return;
    };
    let object = |b: &str| b.rsplit_once('/').map(|(o, _)| o.to_owned());
    if old == new || object(&old) != object(&new) {
        return;
    }
    let f = |s: &mut String| *s = swap(s, &old, &new);
    for r in &mut before.backup_refs {
        f(&mut r.name);
    }
    for e in &mut before.effects {
        match e {
            Effect::GitBackupRefs { refs, .. } => refs.iter_mut().for_each(|r| f(&mut r.name)),
            Effect::GitWorktreeArchive { backup_refs, .. } => {
                backup_refs.iter_mut().for_each(|r| f(&mut r.name));
            }
            Effect::GitBranchDeleteLocal {
                backup_ref: Some(r),
                ..
            }
            | Effect::GitBranchDeleteRemote {
                backup_ref: Some(r),
                ..
            } => f(r),
            _ => {}
        }
    }
    if let Some(g) = &mut before.git {
        g.refs.iter_mut().for_each(f);
    }
    if let Some(c) = &mut before.lists.restore_command {
        f(c);
    }
}

/// The first way `now` differs from the plan that was shown (`before`), in
/// words a person can act on; `None` when the two are equal.
#[must_use]
pub fn first_difference(before: &CleanPlan, now: &CleanPlan) -> Option<String> {
    if before == now {
        return None;
    }
    let key = |r: &super::model::BackupRef| r.source_ref.clone().unwrap_or_else(|| r.name.clone());
    let what = |k: &str| {
        if k == "HEAD" {
            "HEAD".to_owned()
        } else {
            format!("the ref {k}")
        }
    };
    for r in &now.backup_refs {
        match before.backup_refs.iter().find(|b| key(b) == key(r)) {
            None => {
                return Some(format!(
                    "a private ref was created since the plan was shown: {} at {}",
                    key(r),
                    r.target
                ));
            }
            Some(b) if b.target != r.target => {
                return Some(format!(
                    "{} moved since the plan was shown: {} -> {}",
                    what(&key(r)),
                    b.target,
                    r.target
                ));
            }
            Some(_) => {}
        }
    }
    if let Some(b) = before
        .backup_refs
        .iter()
        .find(|b| !now.backup_refs.iter().any(|r| key(r) == key(b)))
    {
        return Some(format!(
            "{} was deleted since the plan was shown",
            what(&key(b))
        ));
    }
    for (e0, e1) in before.effects.iter().zip(&now.effects) {
        if let (
            Effect::GitBranchDeleteLocal {
                branch_ref, sha: a, ..
            },
            Effect::GitBranchDeleteLocal { sha: b, .. },
        ) = (e0, e1)
            && a != b
        {
            return Some(format!(
                "{branch_ref} moved since the plan was shown: {a} -> {b}"
            ));
        }
        if let (
            Effect::GitBranchDeleteRemote {
                remote,
                branch_ref,
                sha: a,
                ..
            },
            Effect::GitBranchDeleteRemote { sha: b, .. },
        ) = (e0, e1)
            && a != b
        {
            return Some(format!(
                "{branch_ref} on remote {remote} moved since the plan was shown: {a} -> {b}"
            ));
        }
    }
    let lists: [(&[String], &[String], &str, &str); 4] = [
        (
            &before.lists.dirty,
            &now.lists.dirty,
            "a file was modified or created since the plan was shown",
            "a file the plan listed as modified or untracked is not any more",
        ),
        (
            &before.lists.staged,
            &now.lists.staged,
            "a path was staged since the plan was shown",
            "a path the plan listed as staged is not any more",
        ),
        (
            &before.lists.submodule_commits,
            &now.lists.submodule_commits,
            "a submodule commit on no remote appeared since the plan was shown",
            "a submodule commit the plan listed is no longer unpushed",
        ),
        (
            &before.lists.ignored,
            &now.lists.ignored,
            "a file git ignores was created since the plan was shown",
            "a file git ignores that the plan listed is gone",
        ),
    ];
    for (b, n, added, removed) in lists {
        if let Some(x) = n.iter().find(|x| !b.contains(x)) {
            return Some(format!("{added}: {x}"));
        }
        if let Some(x) = b.iter().find(|x| !n.contains(x)) {
            return Some(format!("{removed}: {x}"));
        }
    }
    if before.lists.restore_command != now.lists.restore_command {
        return Some(format!(
            "the command that brings it back changed: {}",
            now.lists.restore_command.as_deref().unwrap_or("none")
        ));
    }
    let names = |p: &CleanPlan| {
        p.backup_refs
            .iter()
            .map(|r| r.name.clone())
            .collect::<Vec<_>>()
    };
    if names(before) != names(now) {
        return Some(format!(
            "the backup refs would be named differently: {} instead of {}",
            names(now).join(", "),
            names(before).join(", ")
        ));
    }
    let field = if before.effects != now.effects {
        "effects"
    } else if before.roots != now.roots {
        "roots"
    } else if before.captures != now.captures {
        "captures"
    } else if before.git != now.git {
        "git footprint"
    } else if before.mode != now.mode {
        "mode"
    } else if before.ignored_exact != now.ignored_exact {
        "gitignored paths"
    } else {
        "order of its lists"
    };
    Some(format!(
        "the plan's {field} changed since the plan was shown"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clean::model::{AreaKind, PlannedCapture, Root};
    use crate::clean::model::{BackupRef, GitFootprint};
    use crate::clean::overrides::gate;
    use crate::config::DeleteMode;

    fn wt_plan(k: u32, private: &[(&str, &str)], dirty: &[&str]) -> CleanPlan {
        let base = format!("refs/brot/backup/9/{k}");
        let mut refs = vec![BackupRef {
            name: base.clone(),
            target: "aaa".into(),
            source_ref: Some("HEAD".into()),
        }];
        for (n, sha) in private {
            refs.push(BackupRef {
                name: format!("{base}.private/{}", n.trim_start_matches("refs/")),
                target: (*sha).into(),
                source_ref: Some((*n).into()),
            });
        }
        let mut p = CleanPlan::only(Effect::GitBackupRefs {
            common_dir: PathBuf::from("/r/wt"),
            refs: refs.clone(),
        });
        p.backup_refs = refs;
        p.git = Some(GitFootprint {
            common_dir: PathBuf::from("/r/.git"),
            refs: p.backup_refs.iter().map(|r| r.name.clone()).collect(),
            ..GitFootprint::default()
        });
        p.lists.dirty = dirty.iter().map(|d| (*d).to_owned()).collect();
        p.lists.restore_command = Some(format!("git worktree add /r/wt {base}"));
        p
    }

    /// Review finding B2: every difference is named in words; the
    /// renumbering after this clean's own transaction is not a difference,
    /// but a changed target still is.
    #[test]
    fn b2_plan_differences_are_named_and_renumbering_is_not_one() {
        let shown = wt_plan(1, &[], &[]);
        assert_eq!(first_difference(&shown, &shown.clone()), None);
        let late = wt_plan(1, &[("refs/worktree/late", "bbb")], &[]);
        assert_eq!(
            first_difference(&shown, &late).unwrap(),
            "a private ref was created since the plan was shown: refs/worktree/late at bbb"
        );
        assert!(
            first_difference(&late, &shown)
                .unwrap()
                .contains("refs/worktree/late was deleted")
        );
        let mut moved = shown.clone();
        moved.backup_refs[0].target = "ccc".into();
        assert_eq!(
            first_difference(&shown, &moved).unwrap(),
            "HEAD moved since the plan was shown: aaa -> ccc"
        );
        let dirty = wt_plan(1, &[], &["new.txt"]);
        assert_eq!(
            first_difference(&shown, &dirty).unwrap(),
            "a file was modified or created since the plan was shown: new.txt"
        );
        // The next attempt number, and only that: equal after renumbering.
        let next = wt_plan(2, &[], &[]);
        assert!(first_difference(&shown, &next).is_some());
        let mut before = shown.clone();
        renumber_backups(&mut before, &next);
        assert_eq!(first_difference(&before, &next), None);
        let mut before = shown.clone();
        let next_moved = {
            let mut p = wt_plan(2, &[], &[]);
            p.backup_refs[0].target = "ddd".into();
            p
        };
        renumber_backups(&mut before, &next_moved);
        assert!(
            first_difference(&before, &next_moved)
                .unwrap()
                .contains("HEAD moved")
        );
        assert_eq!(
            swap("refs/brot/backup/9/10 x", "refs/brot/backup/9/1", "R"),
            "refs/brot/backup/9/10 x"
        );
    }

    /// P05-TS08 and P05-TS19: the dry run's view equals the executed one
    /// except for the quarantine `<n>`; a type without a mode prints `mode:
    /// not applicable`.
    #[test]
    fn ts08_the_dry_run_view_differs_only_in_n() {
        let plan = CleanPlan {
            effects: vec![Effect::Quarantine {
                root: PathBuf::from("/w/job"),
            }],
            roots: vec![Root {
                path: PathBuf::from("/w/job"),
                must_be_absent: false,
            }],
            captures: vec![PlannedCapture {
                root: PathBuf::from("/w/job"),
                area: AreaKind::Central,
                area_dir: PathBuf::from("/db/quarantine"),
                machine_id: "m".into(),
            }],
            mode: Some(DeleteMode::Quarantine),
            ..CleanPlan::default()
        };
        let g = gate(&[], &[]);
        let input = ViewInput {
            object: ObjectId(4),
            plan: &plan,
            manifests: &[],
            collected: &[],
            gate: &g,
            orphaned: false,
            item: None,
            effective_policy: CleanPolicy::Auto,
            stale_entry: false,
        };
        let dry = build(&input);
        let real = build(&ViewInput {
            item: Some(QuarantineItemId(7)),
            ..input
        });
        assert_eq!(dry.captures[0].item_path, "/db/quarantine/m/4/<n>/item/job");
        assert_eq!(real.captures[0].item_path, "/db/quarantine/m/4/7/item/job");
        let mut fixed = real.clone();
        fixed.captures[0].item_path = dry.captures[0].item_path.clone();
        assert_eq!(fixed, dry);
        assert_eq!(dry.mode, "quarantine");
        assert_eq!(dry.effective_policy, CleanPolicy::Auto);
        assert_eq!(dry.risk_class, RiskClass::Low);

        let mark = CleanPlan::only(Effect::MarkOnly);
        let v = build(&ViewInput {
            plan: &mark,
            ..input
        });
        assert_eq!(v.mode, "not applicable");
        assert!(lines(&v).contains(&"  mode: not applicable".to_owned()));
        assert!(lines(&v).contains(&"  policy: auto".to_owned()));
        assert!(lines(&v).contains(&"  risk: low".to_owned()));
    }

    /// P22-TS02: `PlanView` and its text lines report `effective_policy` and
    /// `risk_class` for `low`, `soft-risk`, and `hard-stop` plans and refusals.
    #[test]
    fn p22_ts02_plan_view_reports_policy_and_risk_classes() {
        let plan = CleanPlan::only(Effect::MarkOnly);
        let soft = [Refusal::new(RefusalKey::DirtyTree, "modified file")];
        let g = gate(&soft, &[]);
        let v = build(&ViewInput {
            object: ObjectId(1),
            plan: &plan,
            manifests: &[],
            collected: &soft,
            gate: &g,
            orphaned: false,
            item: None,
            effective_policy: CleanPolicy::AutoLowRisk,
            stale_entry: false,
        });
        assert_eq!(v.effective_policy, CleanPolicy::AutoLowRisk);
        assert_eq!(v.risk_class, RiskClass::SoftRisk);
        assert_eq!(v.refusals[0].risk_class, RiskClass::SoftRisk);
        let text = lines(&v);
        assert!(
            text.contains(&"  policy: auto-low-risk".to_owned()),
            "{text:?}"
        );
        assert!(text.contains(&"  risk: soft-risk".to_owned()), "{text:?}");
        assert!(
            text.iter()
                .any(|l| l.contains("BROT504:dirty-tree (blocked) [soft-risk]")),
            "{text:?}"
        );

        let hard = [Refusal::new(RefusalKey::Locked, "worktree is locked")];
        let g = gate(&hard, &[]);
        let v = build(&ViewInput {
            object: ObjectId(2),
            plan: &plan,
            manifests: &[],
            collected: &hard,
            gate: &g,
            orphaned: false,
            item: None,
            effective_policy: CleanPolicy::Direct,
            stale_entry: false,
        });
        assert_eq!(v.risk_class, RiskClass::HardStop);
        assert_eq!(v.refusals[0].risk_class, RiskClass::HardStop);
        assert!(lines(&v).contains(&"  risk: hard-stop".to_owned()));
    }
    fn view_of(effects: Vec<Value>) -> PlanView {
        let plan = CleanPlan::only(Effect::MarkOnly);
        let g = gate(&[], &[]);
        let mut v = build(&ViewInput {
            object: ObjectId(1),
            plan: &plan,
            manifests: &[],
            collected: &[],
            gate: &g,
            orphaned: false,
            item: None,
            effective_policy: CleanPolicy::Auto,
            stale_entry: false,
        });
        v.effects = effects;
        v
    }

    #[test]
    fn path_groups_and_compact_ids_are_unambiguous() {
        let mut p = view_of(vec![
            json!({"effect":"GitWorktreeRemove", "path":"/home/user1/w"}),
        ]);
        p.roots = vec!["/home/user1/w".into()];
        p.paths = vec![
            "/home/user1/w/a".into(),
            "/home/user1/w2/b".into(),
            "/home/user1/w/../other".into(),
        ];
        let ids = ["a".repeat(40), format!("{}b", "a".repeat(39))];
        p.backup_refs = vec![
            format!("first -> {}", ids[0]),
            format!("second -> {}", ids[1]),
        ];
        p.restore_command = Some(format!("git -C /home/user1/w show {}", ids[0]));
        let compact = preview(
            ObjectId(1),
            &p,
            &Default::default(),
            Path::new("/home/user"),
            None,
        )
        .join("\n");
        assert!(compact.contains("Root: /home/user1/w"));
        assert!(ids.iter().all(|id| compact.contains(id)));
        assert!(compact.contains(p.restore_command.as_ref().unwrap()));
        let detailed = lines(&p);
        for row in [
            "    a",
            "    /home/user1/w2/b",
            "    /home/user1/w/../other",
        ] {
            assert!(detailed.iter().any(|l| l == row));
        }
        p.roots.push("/home/user1/w2".into());
        assert!(lines(&p).contains(&"    /home/user1/w/a".into()));
    }

    #[test]
    fn stale_submodules_stay_blocked_when_the_override_key_matches() {
        let mut p = view_of(vec![
            json!({"effect":"GitWorktreeRemove", "stale_entry":true}),
        ]);
        p.refusals.push(RefusalView {
            key: RefusalKey::Submodules,
            risk_class: RiskClass::HardStop,
            message: "submodule repositories remain".into(),
            evidence: vec!["modules/lib".into()],
            cleared: true,
        });
        let text = lines(&p).join("\n");
        assert!(
            text.contains("BROT504:submodules (blocked) [hard-stop]"),
            "{text}"
        );
        assert!(text.contains("modules/lib") && !text.contains("overridden"));
    }

    #[test]
    fn marking_an_absent_remote_branch_never_claims_deletion() {
        let mut p = view_of(vec![
            json!({"effect":"MarkOnly"}),
            json!({"effect":"GitTrackingRefPrune", "tracking_ref":"refs/remotes/origin/topic"}),
        ]);
        for mode in ["hard", "backup-ref"] {
            p.mode = mode.into();
            let text = lines(&p).join("\n");
            assert!(
                text.contains("record as cleaned") && text.contains("refs/remotes/origin/topic")
            );
            assert!(
                !text.contains("Hard deletion") && !text.contains("No Git refs"),
                "{text}"
            );
        }
    }

    #[test]
    fn partial_and_stale_worktree_results_do_not_claim_file_deletion() {
        let mut p = view_of(vec![json!({
            "effect": "GitWorktreeRemove", "path": "/w", "stale_entry": false
        })]);
        p.mode = "archive".into();
        p.ignored.push("local/".into());
        p.captures.push(CaptureView {
            root: "/w".into(),
            area: AreaKind::Central,
            item_path: "/saved/7/item/w".into(),
        });
        p.restore_command = Some("brot object restore obj_1".into());
        let partial = receipt(&p, true, true, &Value::Null).join("\n");
        assert!(partial.contains("Archive: /saved/7/item/w"));
        assert!(partial.contains("Restore: brot object restore obj_1"));
        assert!(!partial.contains("Removed"));
        p.mode = "backup-ref".into();
        p.captures.clear();
        p.ignored.clear();
        p.effects[0]["stale_entry"] = json!(true);
        p.restore_command = Some("git worktree add /w topic".into());
        p.backup_refs = vec!["refs/brot/backup/1/2 -> abc".into()];
        assert_eq!(
            receipt(&p, false, false, &Value::Null),
            [
                "Removed stale worktree entry /w",
                "Backup ref: refs/brot/backup/1/2 -> abc",
                "Restore: git worktree add /w topic",
            ]
        );
    }

    #[test]
    fn late_errors_still_report_recovery_limits() {
        let mut p = view_of(vec![json!({"effect":"GitWorktreeRemove","path":"/w"})]);
        p.mode = "hard".into();
        assert_eq!(
            receipt(&p, false, true, &Value::Null),
            ["Hard deletion: no backup or restore."]
        );
        p.mode = "backup-ref".into();
        p.dirty.push("data".into());
        let result = receipt(&p, false, true, &Value::Null).join("\n");
        assert!(result.contains("Uncommitted changes were not saved."));
        assert!(!result.contains("Removed"));
    }

    #[test]
    fn escaping_link_overflow_is_separate_from_the_last_target() {
        let mut p = view_of(vec![json!({"effect":"GitWorktreeRemove","path":"/w"})]);
        p.roots.push("/w".into());
        p.notes.push("5 escaping symlinks inside gitignored worktree directories will be unlinked (targets untouched): /w/a -> /x, /w/b -> /y, /w/c -> /z, (+ 2 more)".into());
        let sanity = crate::clean::sanity::SanityReport {
            notes: p.notes.clone(),
            ..Default::default()
        };
        let lines = preview(ObjectId(1), &p, &sanity, Path::new(""), None);
        assert!(lines.contains(&"    c -> /z".to_owned()));
        assert!(lines.contains(&"    (+ 2 more)".to_owned()));
    }

    #[test]
    fn capped_evidence_and_loss_report_do_not_repeat_stateful_paths() {
        let mut p = view_of(vec![json!({"effect":"GitWorktreeRemove","path":"/w"})]);
        p.roots.push("/w".into());
        let files: Vec<_> = (0..22).map(|i| format!("cache/{i:02}.pem")).collect();
        let mut evidence = files[..20].to_vec();
        evidence.push("(+ 2 more)".into());
        p.ignored_loss = Some(IgnoredLossReport::unknown("unreadable", &files));
        p.refusals.push(RefusalView {
            key: RefusalKey::StatefulFile,
            risk_class: RiskClass::SoftRisk,
            message: "stateful".into(),
            evidence,
            cleared: true,
        });
        let sanity = crate::clean::sanity::SanityReport {
            stateful_files: files,
            ..Default::default()
        };
        let prompt = preview(ObjectId(1), &p, &sanity, Path::new(""), None).join("\n");
        assert_eq!(prompt.matches(".pem").count(), 20);
        assert!(prompt.contains("22 stateful paths"));
        assert!(prompt.contains("(+ 2 more)"));
        assert!(prompt.contains("unreadable"));
    }

    #[test]
    fn quarantine_effect_reads_in_plain_language() {
        let v = view_of(vec![
            serde_json::json!({"effect": "Quarantine", "root": "/p"}),
        ]);
        assert!(lines(&v).contains(&"  - move to quarantine".to_owned()));
    }

    #[test]
    fn every_effect_variant_has_a_phrase() {
        for n in [
            "Quarantine",
            "Unlink",
            "Trash",
            "GitBackupRefs",
            "GitWorktreeArchive",
            "GitWorktreeRemove",
            "GitBranchDeleteLocal",
            "GhPrClose",
            "MarkOnly",
        ] {
            assert!(effect_phrase(n).is_some(), "{n}");
        }
        assert!(effect_phrase("PrintCommand").is_none());
    }

    /// Final review W7: the archive keeps untracked files but not ignored
    /// ones, so the effect says so.
    #[test]
    fn archive_effect_says_ignored_files_are_not_kept() {
        assert_eq!(
            effect_phrase("GitWorktreeArchive"),
            Some("archive HEAD, patches and non-ignored untracked files")
        );
    }

    /// P26 U4: keep backup references in their own section and in JSON.
    #[test]
    fn archive_effect_line_does_not_repeat_backup_refs() {
        let archive = serde_json::json!({
            "effect": "GitWorktreeArchive",
            "common_dir": "/c",
            "path": "/w",
            "head": "aaa",
            "branch": "refs/heads/topic",
            "backup_refs": ["refs/brot/backup/1/1 -> aaa"],
        });
        let v = view_of(vec![archive.clone()]);
        let text = lines(&v).join("\n");
        for item in [
            "Worktree: /w",
            "Branch: refs/heads/topic",
            "HEAD: aaa",
            "Repository: /c",
        ] {
            assert!(text.contains(item), "{text}");
        }
        assert!(!text.contains("refs/brot/backup/"));
        assert_eq!(v.effects[0]["backup_refs"], archive["backup_refs"]);
    }

    #[test]
    fn unknown_effect_keeps_generic_line() {
        let v = view_of(vec![serde_json::json!({"effect": "Mystery", "k": "v"})]);
        assert!(lines(&v).join("\n").contains("  - Mystery\n    k: \"v\""));
    }

    #[test]
    fn worktree_effect_distinguishes_git_force_from_a_brot_override() {
        let v = view_of(vec![serde_json::json!(
            {"effect": "GitWorktreeRemove", "common_dir": "/c", "path": "/w", "force": true}
        )]);
        let text = lines(&v).join("\n");
        assert!(text.contains("Git worktree remove uses --force: yes"));
        assert!(text.contains("Repository: /c"));
        assert!(text.contains("Worktree: /w"));
        assert!(!text.contains("common_dir="));
    }

    /// Dogfood fix: gitignored worktree directories collapse to one summary
    /// entry in `PlanView.paths`, while ignored files and non-ignored siblings
    /// remain listed individually.
    #[test]
    fn ignored_worktree_dirs_collapse_in_plan_view_paths() {
        use crate::clean::model::{Root, WalkEntry};
        use crate::ports::{EntryStat, FileId, FileKind};

        let stat = |kind: FileKind, ino: u64| EntryStat {
            kind,
            id: FileId { dev: 1, ino },
            mount_id: None,
            size: 0,
            mtime_ns: 0,
            ctime_ns: 0,
            mode: 0o644,
            uid: 0,
            nlink: 1,
            flags: 0,
        };
        let entry = |rel: &str, kind: FileKind, ino: u64| WalkEntry {
            rel: PathBuf::from(rel),
            stat: stat(kind, ino),
            link_target: None,
        };
        let manifest = WalkManifest {
            parent: stat(FileKind::Dir, 0),
            entries: vec![
                entry("", FileKind::Dir, 1),
                entry(".env", FileKind::File, 2),
                entry(".venv", FileKind::Dir, 3),
                entry(".venv/bin", FileKind::Dir, 4),
                entry(".venv/bin/python", FileKind::Symlink, 5),
                entry(".venv/pyvenv.cfg", FileKind::File, 6),
                entry("README.md", FileKind::File, 7),
                entry("target", FileKind::Dir, 8),
                entry("target/out", FileKind::File, 9),
                entry("target_extra", FileKind::Dir, 10),
                entry("target_extra/keep.txt", FileKind::File, 11),
                entry("empty-ignored", FileKind::Dir, 12),
            ],
        };
        let mut plan = CleanPlan {
            effects: vec![Effect::GitWorktreeRemove {
                common_dir: PathBuf::from("/c"),
                path: PathBuf::from("/wt"),
                force: false,
                stale_entry: false,
            }],
            roots: vec![Root {
                path: PathBuf::from("/wt"),
                must_be_absent: false,
            }],
            ..CleanPlan::default()
        };
        plan.lists.ignored = vec![
            ".env".to_owned(),
            ".venv/".to_owned(),
            ".venv/bin/".to_owned(),
            "target/".to_owned(),
            "empty-ignored/".to_owned(),
        ];
        let g = gate(&[], &[]);
        let manifests = vec![(PathBuf::from("/wt"), Some(manifest))];
        let v = build(&ViewInput {
            object: ObjectId(1),
            plan: &plan,
            manifests: &manifests,
            collected: &[],
            gate: &g,
            orphaned: false,
            item: None,
            effective_policy: CleanPolicy::Auto,
            stale_entry: false,
        });
        assert_eq!(
            v.paths,
            vec![
                "/wt",
                "/wt/.env",
                "/wt/.venv/ (ignored, 3 entries)",
                "/wt/README.md",
                "/wt/target/ (ignored, 1 entry)",
                "/wt/target_extra",
                "/wt/target_extra/keep.txt",
                "/wt/empty-ignored/ (ignored, 0 entries)",
            ]
        );
    }
}
