//! Pure plugin-aware reconciliation and JSON/file patching for `brot skill
//! status`, `brot skill install`, and `brot skill uninstall`.
//!
//! No OS I/O happens here: filesystem operations go through
//! [`SkillInstallPort`] and plugin/trust discovery goes through
//! [`HarnessConfigPort`].

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::error::{BrotError, ErrorCode};
use crate::harness_config::{
    CommandMatch, HookConfig, SourceMatch, Trust, command_match, opencode_plugin_match,
};
use crate::model::Harness;
use crate::ports::HarnessConfigPort;
use crate::skill::catalog::{
    ANTIGRAVITY_HOOKS_JSON, CLAUDE_HOOKS_JSON, CODEX_HOOKS_JSON, OPENCODE_BROT_JS, STUB_VERSION,
    THIN_STUB_CLI_MD,
};

/// Canonical order of harnesses managed by `brot skill`.
pub const MANAGED_HARNESSES: &[Harness] = &[
    Harness::ClaudeCode,
    Harness::Codex,
    Harness::Muse,
    Harness::OpenCode,
    Harness::Antigravity,
];

/// Ownership prefix stamped on line 1 of CLI-managed OpenCode `brot.js`.
pub const OPENCODE_MANAGED_PREFIX: &str = "// brot-managed: v";

/// Outcome of reading a single path through [`SkillInstallPort`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileState {
    /// File does not exist.
    Missing,
    /// Regular UTF-8 file with its contents.
    File(String),
    /// Path exists as a symlink to a managed or external target, with contents
    /// if readable. Used to recognize manually symlinked plugin files (such as
    /// OpenCode `brot.js` symlinked from `bitrot-sanitation-skill`).
    Symlink {
        /// Contents if readable.
        content: Option<String>,
    },
    /// File could not be read safely (permission denied, non-regular, too
    /// large, invalid UTF-8). Fixed message only; never quotes file content.
    Unreadable(String),
}

/// Resolved per-harness target paths for user or project scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessTargetPaths {
    /// Whether this harness appears installed/configured on this machine
    /// (for example `~/.claude` exists, or `--project` workspace exists).
    pub detected: bool,
    /// Direct skill file path (for example `~/.claude/skills/brot/SKILL.md`
    /// or `~/.agents/skills/brot/SKILL.md`).
    pub skill_path: Option<String>,
    /// Direct hook file path when the harness supports clean direct hook
    /// writes in this scope; `None` for Muse (plugin-only) or unsupported
    /// project scope.
    pub hook_path: Option<String>,
    /// Fixed explanation when `hook_path` is `None`.
    pub hook_unavailable_reason: Option<String>,
}

/// Port abstracting filesystem access for `brot skill status|install|uninstall`.
pub trait SkillInstallPort {
    /// Resolve target paths and detection status for `harness`.
    fn harness_paths(&self, harness: Harness, project: bool) -> HarnessTargetPaths;
    /// Shared fallback skill path (`~/.agents/skills/brot/SKILL.md` or
    /// `<cwd>/.agents/skills/brot/SKILL.md`) when no harness is detected.
    fn shared_skill_path(&self, project: bool) -> Option<String>;
    /// Read a regular file with bounded size and redacted errors.
    fn read_file(&self, path: &str) -> FileState;
    /// Atomically write UTF-8 `content` to `path`, creating parent dirs.
    fn write_file(&self, path: &str, content: &str) -> Result<(), BrotError>;
    /// Remove `path` (and clean up an empty parent `brot/` skill directory if
    /// applicable).
    fn remove_file(&self, path: &str) -> Result<(), BrotError>;
}

/// State of a single item (skill stub or hooks) for one harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ItemStatus {
    /// Managed by an installed harness plugin bundle (CLI leaves it alone).
    Plugin,
    /// Installed directly by `brot skill install` and matches this binary.
    Current,
    /// Installed directly by an older `brot` or modified since install.
    Outdated,
    /// Not installed.
    Missing,
    /// Present on disk but not owned by `brot` (requires `--force` to replace).
    Foreign,
    /// Installed both via a harness plugin AND directly on disk.
    Duplicate,
    /// File could not be read or parsed as valid JSON.
    Unreadable,
    /// Not supported in this scope (for example OpenCode hooks under `--project`).
    Unsupported,
    /// Harness requires native plugin installation for hooks (Muse).
    ManualPluginRequired,
}

impl ItemStatus {
    /// Canonical lowercase kebab-case label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plugin => "plugin",
            Self::Current => "current",
            Self::Outdated => "outdated",
            Self::Missing => "missing",
            Self::Foreign => "foreign",
            Self::Duplicate => "duplicate",
            Self::Unreadable => "unreadable",
            Self::Unsupported => "unsupported",
            Self::ManualPluginRequired => "manual-plugin-required",
        }
    }
}

/// Dominant installation channel for one harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstallChannel {
    /// Managed by a marketplace/harness plugin bundle.
    Plugin,
    /// Managed directly by `brot skill install`.
    Direct,
    /// Both plugin and direct artifacts are present.
    Mixed,
    /// Not installed.
    None,
}

/// Per-harness inspection record returned by `brot skill status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HarnessSkillStatus {
    /// Harness slug (`claude-code`, `codex`, `muse`, `opencode`, `antigravity`).
    pub harness: &'static str,
    /// Human-readable harness name.
    pub display_name: &'static str,
    /// Whether the harness was detected on this machine (or targeted).
    pub detected: bool,
    /// Dominant install channel.
    pub channel: InstallChannel,
    /// Skill stub state.
    pub skill_status: ItemStatus,
    /// Skill path inspected (when applicable).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skill_path: Option<String>,
    /// Hook state.
    pub hook_status: ItemStatus,
    /// Hook path inspected (when applicable).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hook_path: Option<String>,
    /// Plugin path or identifier when a plugin was detected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_source: Option<String>,
    /// Advisory notes (trust prompts, disabled hooks, conflicts).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Suggested manual follow-up commands (e.g. Codex `/hooks`, Muse plugin).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub next_steps: Vec<String>,
}

/// Full report for `brot skill status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillStatusReport {
    /// `"user"` or `"project"`.
    pub scope: &'static str,
    /// Per-harness rows.
    pub harnesses: Vec<HarnessSkillStatus>,
}

/// What one planned or applied step did to a file or harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActionOutcome {
    /// Created a new file or added hooks.
    Installed,
    /// Updated an outdated `brot`-owned file or hook set.
    Updated,
    /// Replaced a foreign file under `--force`.
    Replaced,
    /// Removed a `brot`-owned file or hook set.
    Removed,
    /// Already up to date; nothing written.
    Unchanged,
    /// Intentionally skipped (for example plugin-managed, `--skill-only`, or not detected).
    Skipped,
    /// Requires manual plugin command (for example Muse hooks or plugin uninstall).
    ManualRequired,
    /// Refused due to conflict (foreign file without `--force` or invalid JSON).
    Conflict,
    /// Failed with an I/O error.
    Failed,
}

/// One planned or executed step in `brot skill install` or `uninstall`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillAction {
    /// Harness slug (or `"shared"` for the fallback `~/.agents/skills/brot`).
    pub harness: &'static str,
    /// `"skill"` or `"hooks"`.
    pub target: &'static str,
    /// Target path, when a filesystem path is involved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Result (or planned result under `--dry-run`).
    pub outcome: ActionOutcome,
    /// Human-readable explanation.
    pub detail: String,
    /// Error code when `outcome` is `Conflict` or `Failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<&'static str>,
}

/// Options for `brot skill install`.
#[derive(Debug, Clone, Default)]
pub struct InstallOptions {
    /// Specific harnesses requested (`empty` = auto-detect installed harnesses).
    pub harnesses: Vec<Harness>,
    /// Target repository workspace instead of user account directories.
    pub project: bool,
    /// Install thin `SKILL.md` stubs only; skip hooks.
    pub skill_only: bool,
    /// Preview planned changes without writing anything.
    pub dry_run: bool,
    /// Allow replacing a `foreign` skill stub or `foreign` OpenCode `brot.js` /
    /// Antigravity `"brot"` hook group.
    pub force: bool,
}

/// Options for `brot skill uninstall`.
#[derive(Debug, Clone, Default)]
pub struct UninstallOptions {
    /// Specific harnesses requested (`empty` = every managed harness, even if
    /// the harness itself is no longer installed).
    pub harnesses: Vec<Harness>,
    /// Remove from repository workspace instead of user account directories.
    pub project: bool,
    /// Remove thin `SKILL.md` stubs only; leave hooks untouched.
    pub skill_only: bool,
    /// Preview planned removals without modifying anything.
    pub dry_run: bool,
}

/// Report returned by `brot skill install` and `brot skill uninstall`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillMutationReport {
    /// `"install"` or `"uninstall"`.
    pub operation: &'static str,
    /// `"user"` or `"project"`.
    pub scope: &'static str,
    /// Whether `--dry-run` was set.
    pub dry_run: bool,
    /// Ordered list of per-target actions.
    pub actions: Vec<SkillAction>,
    /// Follow-up commands the user should run (Codex `/hooks`, Muse plugin,
    /// native plugin uninstall).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub next_steps: Vec<String>,
}

impl SkillMutationReport {
    /// First fatal error (if any) for process exit status (R6.1, R6.3).
    #[must_use]
    pub fn first_error(&self) -> Option<BrotError> {
        let mut errors = self
            .actions
            .iter()
            .filter(|a| matches!(a.outcome, ActionOutcome::Conflict | ActionOutcome::Failed));
        let first = errors.next()?;
        let multiple = errors.next().is_some();
        let code = if multiple {
            // R6.3: partial/multiple failures collapse to exit 1.
            ErrorCode::Io
        } else {
            match first.outcome {
                ActionOutcome::Conflict => ErrorCode::NotCleanable,
                _ => ErrorCode::Io,
            }
        };
        let mut err = BrotError::new(
            code,
            format!("{} {}: {}", first.harness, first.target, first.detail),
        );
        if first.outcome == ActionOutcome::Conflict {
            err = err.with_hint("pass --force --yes to replace a foreign file");
        }
        Some(err)
    }
}

/// Human-readable display name for each managed harness.
#[must_use]
pub const fn harness_display_name(harness: Harness) -> &'static str {
    match harness {
        Harness::ClaudeCode => "Claude Code",
        Harness::Codex => "Codex",
        Harness::Muse => "Muse",
        Harness::OpenCode => "OpenCode",
        Harness::Antigravity => "Antigravity",
        Harness::Other => "Other",
    }
}

/// Classify a `SKILL.md` file read from disk.
#[must_use]
pub fn classify_skill_stub(state: &FileState) -> ItemStatus {
    match state {
        FileState::Missing => ItemStatus::Missing,
        FileState::Unreadable(_) => ItemStatus::Unreadable,
        FileState::Symlink { content: None } => ItemStatus::Unreadable,
        FileState::File(text)
        | FileState::Symlink {
            content: Some(text),
        } => {
            if text == THIN_STUB_CLI_MD {
                return ItemStatus::Current;
            }
            if has_brot_stub_frontmatter(text) {
                ItemStatus::Outdated
            } else {
                ItemStatus::Foreign
            }
        }
    }
}

/// Whether `text` starts with YAML frontmatter declaring `brot-stub:`.
#[must_use]
pub fn has_brot_stub_frontmatter(text: &str) -> bool {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return false;
    }
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            return false;
        }
        if trimmed.starts_with("brot-stub:") {
            return true;
        }
    }
    false
}

/// Classify a standalone OpenCode `brot.js` file.
#[must_use]
pub fn classify_opencode_plugin_file(state: &FileState) -> ItemStatus {
    match state {
        FileState::Missing => ItemStatus::Missing,
        FileState::Unreadable(_) => ItemStatus::Unreadable,
        FileState::Symlink { content } => match content {
            Some(text) if matches!(opencode_plugin_match(text), SourceMatch::Declares) => {
                ItemStatus::Plugin
            }
            Some(_) => ItemStatus::Foreign,
            None => ItemStatus::Unreadable,
        },
        FileState::File(text) => {
            if text == OPENCODE_BROT_JS {
                ItemStatus::Current
            } else if text.starts_with(OPENCODE_MANAGED_PREFIX) {
                ItemStatus::Outdated
            } else if matches!(opencode_plugin_match(text), SourceMatch::Declares) {
                ItemStatus::Plugin
            } else {
                ItemStatus::Foreign
            }
        }
    }
}

/// Inspect the current skill and hook installation status across harnesses.
#[must_use]
pub fn status(
    install_port: &dyn SkillInstallPort,
    hook_port: &dyn HarnessConfigPort,
    filter: &[Harness],
    project: bool,
) -> SkillStatusReport {
    let targets = selected_harnesses(filter);
    let mut rows = Vec::with_capacity(targets.len());
    for harness in targets {
        rows.push(inspect_harness(install_port, hook_port, harness, project));
    }
    SkillStatusReport {
        scope: if project { "project" } else { "user" },
        harnesses: rows,
    }
}

/// Check whether `install` would overwrite any `foreign` file under `--force`.
/// Returns the list of foreign paths that require consent on a TTY / `--yes`
/// under `--no-input` (R8.1, R8.2).
#[must_use]
pub fn foreign_paths_requiring_consent(
    install_port: &dyn SkillInstallPort,
    hook_port: &dyn HarnessConfigPort,
    opts: &InstallOptions,
) -> Vec<String> {
    if !opts.force {
        return Vec::new();
    }
    let mut paths = BTreeSet::new();
    let targets = resolve_install_targets(install_port, &opts.harnesses, opts.project);
    for harness in targets {
        let st = inspect_harness(install_port, hook_port, harness, opts.project);
        if st.plugin_source.is_some() {
            continue;
        }
        if st.skill_status == ItemStatus::Foreign
            && let Some(p) = st.skill_path
        {
            paths.insert(p);
        }
        if !opts.skill_only
            && st.hook_status == ItemStatus::Foreign
            && let Some(p) = st.hook_path
        {
            paths.insert(p);
        }
    }
    if opts.harnesses.is_empty()
        && paths.is_empty()
        && let Some(shared) = install_port.shared_skill_path(opts.project)
        && classify_skill_stub(&install_port.read_file(&shared)) == ItemStatus::Foreign
    {
        paths.insert(shared);
    }
    paths.into_iter().collect()
}

/// Plan and (unless `opts.dry_run`) execute `brot skill install`.
#[must_use]
pub fn install(
    install_port: &dyn SkillInstallPort,
    hook_port: &dyn HarnessConfigPort,
    opts: &InstallOptions,
) -> SkillMutationReport {
    let targets = resolve_install_targets(install_port, &opts.harnesses, opts.project);
    let mut actions = Vec::new();
    let mut next_steps = Vec::new();
    let mut written_skills: BTreeSet<String> = BTreeSet::new();

    if targets.is_empty() {
        // Rex parity: when no harness is detected on the machine and no
        // `--harness` was passed, write the shared `~/.agents/skills/brot/SKILL.md`.
        if let Some(shared) = install_port.shared_skill_path(opts.project) {
            actions.push(apply_skill_install(
                install_port,
                "shared",
                &shared,
                opts.dry_run,
                opts.force,
            ));
        } else {
            actions.push(SkillAction {
                harness: "shared",
                target: "skill",
                path: None,
                outcome: ActionOutcome::Failed,
                detail: "cannot resolve skill directory (HOME is not set)".to_owned(),
                error_code: Some(ErrorCode::Io.as_str()),
            });
        }
        return SkillMutationReport {
            operation: "install",
            scope: if opts.project { "project" } else { "user" },
            dry_run: opts.dry_run,
            actions,
            next_steps,
        };
    }

    for harness in targets {
        let st = inspect_harness(install_port, hook_port, harness, opts.project);
        let slug = harness.as_str();

        // Plugin-wins rule: never double-install over a harness plugin.
        if let Some(plugin) = &st.plugin_source {
            actions.push(SkillAction {
                harness: slug,
                target: "skill",
                path: st.skill_path.clone(),
                outcome: ActionOutcome::Skipped,
                detail: format!("already managed by plugin ({plugin})"),
                error_code: None,
            });
            if !opts.skill_only {
                actions.push(SkillAction {
                    harness: slug,
                    target: "hooks",
                    path: st.hook_path.clone(),
                    outcome: ActionOutcome::Skipped,
                    detail: format!("already managed by plugin ({plugin})"),
                    error_code: None,
                });
            }
            for step in st.next_steps {
                push_unique(&mut next_steps, step);
            }
            continue;
        }

        // 1. Skill stub (deduplicated across harnesses sharing ~/.agents/skills/brot).
        if let Some(skill_path) = &st.skill_path {
            if written_skills.contains(skill_path) {
                actions.push(SkillAction {
                    harness: slug,
                    target: "skill",
                    path: Some(skill_path.clone()),
                    outcome: ActionOutcome::Unchanged,
                    detail: "shared skill stub already handled in this run".to_owned(),
                    error_code: None,
                });
            } else {
                let action =
                    apply_skill_install(install_port, slug, skill_path, opts.dry_run, opts.force);
                if matches!(
                    action.outcome,
                    ActionOutcome::Installed
                        | ActionOutcome::Updated
                        | ActionOutcome::Replaced
                        | ActionOutcome::Unchanged
                ) {
                    written_skills.insert(skill_path.clone());
                }
                actions.push(action);
            }
        } else {
            actions.push(SkillAction {
                harness: slug,
                target: "skill",
                path: None,
                outcome: ActionOutcome::Failed,
                detail: "cannot resolve skill directory".to_owned(),
                error_code: Some(ErrorCode::Io.as_str()),
            });
        }

        // 2. Hooks (unless `--skill-only`).
        if opts.skill_only {
            actions.push(SkillAction {
                harness: slug,
                target: "hooks",
                path: st.hook_path.clone(),
                outcome: ActionOutcome::Skipped,
                detail: "skipped (--skill-only)".to_owned(),
                error_code: None,
            });
            continue;
        }

        match harness {
            Harness::Muse => {
                actions.push(SkillAction {
                    harness: slug,
                    target: "hooks",
                    path: None,
                    outcome: ActionOutcome::ManualRequired,
                    detail: "Muse requires a native verified plugin for hooks (managed_hooks_path is not edited)".to_owned(),
                    error_code: None,
                });
                for step in muse_plugin_install_steps() {
                    push_unique(&mut next_steps, step);
                }
            }
            Harness::OpenCode if opts.project => {
                actions.push(SkillAction {
                    harness: slug,
                    target: "hooks",
                    path: None,
                    outcome: ActionOutcome::Skipped,
                    detail: "OpenCode plugin files are user-scoped (~/.config/opencode/plugins/); run without --project".to_owned(),
                    error_code: None,
                });
            }
            Harness::OpenCode => {
                if let Some(hook_path) = &st.hook_path {
                    actions.push(apply_opencode_hook_install(
                        install_port,
                        slug,
                        hook_path,
                        opts.dry_run,
                        opts.force,
                    ));
                } else {
                    actions.push(SkillAction {
                        harness: slug,
                        target: "hooks",
                        path: None,
                        outcome: ActionOutcome::Failed,
                        detail: "cannot resolve OpenCode plugin directory".to_owned(),
                        error_code: Some(ErrorCode::Io.as_str()),
                    });
                }
            }
            Harness::ClaudeCode | Harness::Codex | Harness::Antigravity => {
                if let Some(hook_path) = &st.hook_path {
                    let action = apply_json_hook_install(
                        install_port,
                        harness,
                        hook_path,
                        opts.dry_run,
                        opts.force,
                    );
                    let mut_happened = matches!(
                        action.outcome,
                        ActionOutcome::Installed | ActionOutcome::Updated | ActionOutcome::Replaced
                    );
                    if harness == Harness::Codex && mut_happened {
                        push_unique(
                            &mut next_steps,
                            "Codex: open /hooks in Codex and trust the brot hooks".to_owned(),
                        );
                    }
                    actions.push(action);
                } else {
                    actions.push(SkillAction {
                        harness: slug,
                        target: "hooks",
                        path: None,
                        outcome: ActionOutcome::Failed,
                        detail: "cannot resolve hook configuration path".to_owned(),
                        error_code: Some(ErrorCode::Io.as_str()),
                    });
                }
            }
            Harness::Other => {}
        }
    }

    SkillMutationReport {
        operation: "install",
        scope: if opts.project { "project" } else { "user" },
        dry_run: opts.dry_run,
        actions,
        next_steps,
    }
}

/// Plan and (unless `opts.dry_run`) execute `brot skill uninstall`.
///
/// Only removes files and hook entries owned by `brot`. Plugin-managed
/// installs are left untouched and reported with their native plugin uninstall
/// command.
#[must_use]
pub fn uninstall(
    install_port: &dyn SkillInstallPort,
    hook_port: &dyn HarnessConfigPort,
    opts: &UninstallOptions,
) -> SkillMutationReport {
    let targets = selected_harnesses(&opts.harnesses);
    let mut actions = Vec::new();
    let mut next_steps = Vec::new();
    let mut handled_skills: BTreeSet<String> = BTreeSet::new();

    for harness in targets {
        let st = inspect_harness(install_port, hook_port, harness, opts.project);
        let slug = harness.as_str();

        if let Some(plugin) = &st.plugin_source {
            push_unique(
                &mut next_steps,
                native_plugin_uninstall_hint(harness, plugin),
            );
        }

        // 1. Direct skill stub (even if plugin is also present — clears duplicates).
        if let Some(skill_path) = &st.skill_path {
            if handled_skills.contains(skill_path) {
                actions.push(SkillAction {
                    harness: slug,
                    target: "skill",
                    path: Some(skill_path.clone()),
                    outcome: ActionOutcome::Unchanged,
                    detail: "shared skill stub already handled in this run".to_owned(),
                    error_code: None,
                });
            } else {
                let action = apply_skill_uninstall(install_port, slug, skill_path, opts.dry_run);
                handled_skills.insert(skill_path.clone());
                actions.push(action);
            }
        }

        // 2. Direct hooks (unless `--skill-only`).
        if opts.skill_only {
            actions.push(SkillAction {
                harness: slug,
                target: "hooks",
                path: st.hook_path.clone(),
                outcome: ActionOutcome::Skipped,
                detail: "skipped (--skill-only)".to_owned(),
                error_code: None,
            });
            continue;
        }

        match harness {
            Harness::Muse => {
                actions.push(SkillAction {
                    harness: slug,
                    target: "hooks",
                    path: None,
                    outcome: if st.plugin_source.is_some() {
                        ActionOutcome::ManualRequired
                    } else {
                        ActionOutcome::Unchanged
                    },
                    detail: if st.plugin_source.is_some() {
                        "Muse hooks are plugin-managed; uninstall with muse plugins".to_owned()
                    } else {
                        "no direct Muse hooks installed".to_owned()
                    },
                    error_code: None,
                });
            }
            Harness::OpenCode if opts.project => {
                actions.push(SkillAction {
                    harness: slug,
                    target: "hooks",
                    path: None,
                    outcome: ActionOutcome::Skipped,
                    detail: "OpenCode hooks are user-scoped".to_owned(),
                    error_code: None,
                });
            }
            Harness::OpenCode => {
                if let Some(hook_path) = &st.hook_path {
                    actions.push(apply_opencode_hook_uninstall(
                        install_port,
                        slug,
                        hook_path,
                        opts.dry_run,
                    ));
                }
            }
            Harness::ClaudeCode | Harness::Codex | Harness::Antigravity => {
                if let Some(hook_path) = &st.hook_path {
                    actions.push(apply_json_hook_uninstall(
                        install_port,
                        harness,
                        hook_path,
                        opts.dry_run,
                    ));
                }
            }
            Harness::Other => {}
        }
    }

    SkillMutationReport {
        operation: "uninstall",
        scope: if opts.project { "project" } else { "user" },
        dry_run: opts.dry_run,
        actions,
        next_steps,
    }
}

fn selected_harnesses(filter: &[Harness]) -> Vec<Harness> {
    if filter.is_empty() {
        return MANAGED_HARNESSES.to_vec();
    }
    let mut out = Vec::new();
    for &h in MANAGED_HARNESSES {
        if filter.contains(&h) {
            out.push(h);
        }
    }
    out
}

fn resolve_install_targets(
    install_port: &dyn SkillInstallPort,
    filter: &[Harness],
    project: bool,
) -> Vec<Harness> {
    if !filter.is_empty() {
        return selected_harnesses(filter);
    }
    MANAGED_HARNESSES
        .iter()
        .copied()
        .filter(|&h| install_port.harness_paths(h, project).detected)
        .collect()
}

fn inspect_harness(
    install_port: &dyn SkillInstallPort,
    hook_port: &dyn HarnessConfigPort,
    harness: Harness,
    project: bool,
) -> HarnessSkillStatus {
    let paths = install_port.harness_paths(harness, project);
    let hook_cfg = hook_port.hook_config(harness);

    let mut notes = Vec::new();
    let mut next_steps = Vec::new();

    // Determine whether a real plugin bundle manages this harness.
    let plugin_source = detect_plugin_source(harness, &paths, &hook_cfg, install_port, project);

    // Direct skill stub state.
    let raw_skill = match &paths.skill_path {
        Some(p) => classify_skill_stub(&install_port.read_file(p)),
        None => ItemStatus::Unreadable,
    };

    // Direct hook state.
    let raw_hook = inspect_direct_hooks(harness, &paths, install_port, project);

    let skill_status = match (&plugin_source, raw_skill) {
        (Some(_), ItemStatus::Current | ItemStatus::Outdated) => {
            if harness == Harness::ClaudeCode {
                notes.push(
                    "direct skill stub exists alongside the installed plugin; run 'brot skill uninstall --harness claude-code --skill-only' to remove the duplicate".to_owned(),
                );
                ItemStatus::Duplicate
            } else {
                // Shared ~/.agents/skills/brot may intentionally serve another
                // non-plugin harness, so report plugin-managed with a note.
                notes.push(
                    "shared skill stub also exists at ~/.agents/skills/brot/SKILL.md".to_owned(),
                );
                ItemStatus::Plugin
            }
        }
        (Some(_), ItemStatus::Missing) => ItemStatus::Plugin,
        (_, other) => other,
    };

    let hook_status = match (&plugin_source, raw_hook) {
        (Some(_), ItemStatus::Current | ItemStatus::Outdated) => {
            notes.push(format!(
                "direct hooks exist alongside the installed plugin; run 'brot skill uninstall --harness {}' to remove the duplicate",
                harness.as_str()
            ));
            ItemStatus::Duplicate
        }
        (Some(_), _) => ItemStatus::Plugin,
        (None, other) => other,
    };

    // Surface trust / disabled diagnostics from HarnessConfigPort.
    if let Some(disabled_path) = &hook_cfg.hooks_disabled {
        notes.push(format!("all hooks disabled in {disabled_path}"));
    }
    if let Some(trust) = hook_cfg.trust() {
        match (harness, trust) {
            (Harness::Codex, Trust::NotTrusted | Trust::PartlyTrusted) => {
                notes.push("Codex hooks are not fully trusted".to_owned());
                next_steps.push("Codex: open /hooks in Codex and trust the brot hooks".to_owned());
            }
            (Harness::Muse, Trust::NotTrusted | Trust::PartlyTrusted) => {
                notes.push("Muse plugin hooks are not approved".to_owned());
                next_steps.push("muse plugins approve brot".to_owned());
            }
            (Harness::Antigravity, Trust::NotTrusted | Trust::PartlyTrusted) => {
                notes.push("Antigravity brot hooks are disabled".to_owned());
            }
            _ => {}
        }
    }
    if hook_status == ItemStatus::ManualPluginRequired {
        notes.push(
            "Muse hooks require a native verified plugin (managed_hooks_path is not edited)"
                .to_owned(),
        );
        next_steps.extend(muse_plugin_install_steps());
    }

    let channel = match (
        plugin_source.is_some(),
        matches!(skill_status, ItemStatus::Current | ItemStatus::Outdated)
            || matches!(hook_status, ItemStatus::Current | ItemStatus::Outdated),
        skill_status == ItemStatus::Duplicate || hook_status == ItemStatus::Duplicate,
    ) {
        (_, _, true) | (true, true, _) => InstallChannel::Mixed,
        (true, false, false) => InstallChannel::Plugin,
        (false, true, false) => InstallChannel::Direct,
        (false, false, false) => InstallChannel::None,
    };

    HarnessSkillStatus {
        harness: harness.as_str(),
        display_name: harness_display_name(harness),
        detected: paths.detected || plugin_source.is_some(),
        channel,
        skill_status,
        skill_path: paths.skill_path,
        hook_status,
        hook_path: paths.hook_path,
        plugin_source,
        notes,
        next_steps,
    }
}

fn detect_plugin_source(
    harness: Harness,
    paths: &HarnessTargetPaths,
    hook_cfg: &HookConfig,
    install_port: &dyn SkillInstallPort,
    project: bool,
) -> Option<String> {
    match harness {
        Harness::OpenCode => {
            if project {
                return None;
            }
            // For OpenCode, HarnessConfigPort sets `source.plugin = Some("brot")`
            // for every file in `~/.config/opencode/plugins/`. Distinguish a
            // CLI-managed `brot.js` from an external/symlinked plugin file.
            for src in &hook_cfg.sources {
                let is_direct_target = paths.hook_path.as_deref() == Some(src.path.as_str());
                if !is_direct_target {
                    return Some(src.path.clone());
                }
                if classify_opencode_plugin_file(&install_port.read_file(&src.path))
                    == ItemStatus::Plugin
                {
                    return Some(src.path.clone());
                }
            }
            None
        }
        Harness::ClaudeCode | Harness::Codex | Harness::Muse | Harness::Antigravity => {
            // In `--project` mode, only treat workspace-level Antigravity
            // plugins (under `.agents/plugins/`) as project-scoped plugins;
            // user-level plugins are reported in user scope.
            hook_cfg
                .sources
                .iter()
                .find(|src| {
                    src.plugin.is_some() && (!project || src.path.contains(".agents/plugins/"))
                })
                .map(|src| match (&src.plugin, &src.version) {
                    (Some(name), Some(ver)) => format!("{name}@{ver} ({})", src.path),
                    (Some(name), None) => format!("{name} ({})", src.path),
                    (None, _) => src.path.clone(),
                })
        }
        Harness::Other => None,
    }
}

fn inspect_direct_hooks(
    harness: Harness,
    paths: &HarnessTargetPaths,
    install_port: &dyn SkillInstallPort,
    project: bool,
) -> ItemStatus {
    match harness {
        Harness::Muse => ItemStatus::ManualPluginRequired,
        Harness::OpenCode if project => ItemStatus::Unsupported,
        Harness::OpenCode => match &paths.hook_path {
            Some(p) => classify_opencode_plugin_file(&install_port.read_file(p)),
            None => ItemStatus::Unsupported,
        },
        Harness::ClaudeCode | Harness::Codex => match &paths.hook_path {
            Some(p) => classify_settings_hooks(harness, &install_port.read_file(p)),
            None => ItemStatus::Unsupported,
        },
        Harness::Antigravity => match &paths.hook_path {
            Some(p) => classify_antigravity_hooks(&install_port.read_file(p)),
            None => ItemStatus::Unsupported,
        },
        Harness::Other => ItemStatus::Unsupported,
    }
}

fn apply_skill_install(
    install_port: &dyn SkillInstallPort,
    harness: &'static str,
    path: &str,
    dry_run: bool,
    force: bool,
) -> SkillAction {
    let state = install_port.read_file(path);
    match classify_skill_stub(&state) {
        ItemStatus::Current => SkillAction {
            harness,
            target: "skill",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Unchanged,
            detail: format!("thin skill stub (v{STUB_VERSION}) is already up to date"),
            error_code: None,
        },
        ItemStatus::Missing => {
            if dry_run {
                return SkillAction {
                    harness,
                    target: "skill",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Installed,
                    detail: format!("would write thin skill stub (v{STUB_VERSION})"),
                    error_code: None,
                };
            }
            match install_port.write_file(path, THIN_STUB_CLI_MD) {
                Ok(()) => SkillAction {
                    harness,
                    target: "skill",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Installed,
                    detail: format!("wrote thin skill stub (v{STUB_VERSION})"),
                    error_code: None,
                },
                Err(e) => SkillAction {
                    harness,
                    target: "skill",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Failed,
                    detail: e.message,
                    error_code: Some(e.code.as_str()),
                },
            }
        }
        ItemStatus::Outdated => {
            if dry_run {
                return SkillAction {
                    harness,
                    target: "skill",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Updated,
                    detail: format!("would update brot skill stub to v{STUB_VERSION}"),
                    error_code: None,
                };
            }
            match install_port.write_file(path, THIN_STUB_CLI_MD) {
                Ok(()) => SkillAction {
                    harness,
                    target: "skill",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Updated,
                    detail: format!("updated brot skill stub to v{STUB_VERSION}"),
                    error_code: None,
                },
                Err(e) => SkillAction {
                    harness,
                    target: "skill",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Failed,
                    detail: e.message,
                    error_code: Some(e.code.as_str()),
                },
            }
        }
        ItemStatus::Foreign => {
            if !force {
                return SkillAction {
                    harness,
                    target: "skill",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Conflict,
                    detail: "existing SKILL.md was not installed by brot; pass --force to replace"
                        .to_owned(),
                    error_code: Some(ErrorCode::NotCleanable.as_str()),
                };
            }
            if dry_run {
                return SkillAction {
                    harness,
                    target: "skill",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Replaced,
                    detail: format!(
                        "would replace foreign SKILL.md with brot stub v{STUB_VERSION}"
                    ),
                    error_code: None,
                };
            }
            match install_port.write_file(path, THIN_STUB_CLI_MD) {
                Ok(()) => SkillAction {
                    harness,
                    target: "skill",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Replaced,
                    detail: format!("replaced foreign SKILL.md with brot stub v{STUB_VERSION}"),
                    error_code: None,
                },
                Err(e) => SkillAction {
                    harness,
                    target: "skill",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Failed,
                    detail: e.message,
                    error_code: Some(e.code.as_str()),
                },
            }
        }
        _ => SkillAction {
            harness,
            target: "skill",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Failed,
            detail: match state {
                FileState::Unreadable(msg) => msg,
                _ => "skill path is unreadable".to_owned(),
            },
            error_code: Some(ErrorCode::Io.as_str()),
        },
    }
}

fn apply_skill_uninstall(
    install_port: &dyn SkillInstallPort,
    harness: &'static str,
    path: &str,
    dry_run: bool,
) -> SkillAction {
    let state = install_port.read_file(path);
    match classify_skill_stub(&state) {
        ItemStatus::Missing => SkillAction {
            harness,
            target: "skill",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Unchanged,
            detail: "no direct brot skill stub installed".to_owned(),
            error_code: None,
        },
        ItemStatus::Current | ItemStatus::Outdated => {
            if dry_run {
                return SkillAction {
                    harness,
                    target: "skill",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Removed,
                    detail: "would remove brot skill stub".to_owned(),
                    error_code: None,
                };
            }
            match install_port.remove_file(path) {
                Ok(()) => SkillAction {
                    harness,
                    target: "skill",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Removed,
                    detail: "removed brot skill stub".to_owned(),
                    error_code: None,
                },
                Err(e) => SkillAction {
                    harness,
                    target: "skill",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Failed,
                    detail: e.message,
                    error_code: Some(e.code.as_str()),
                },
            }
        }
        ItemStatus::Foreign => SkillAction {
            harness,
            target: "skill",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Skipped,
            detail: "left untouched (not installed by brot)".to_owned(),
            error_code: None,
        },
        _ => SkillAction {
            harness,
            target: "skill",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Failed,
            detail: match state {
                FileState::Unreadable(msg) => msg,
                _ => "skill path is unreadable".to_owned(),
            },
            error_code: Some(ErrorCode::Io.as_str()),
        },
    }
}

fn apply_opencode_hook_install(
    install_port: &dyn SkillInstallPort,
    harness: &'static str,
    path: &str,
    dry_run: bool,
    force: bool,
) -> SkillAction {
    let state = install_port.read_file(path);
    match classify_opencode_plugin_file(&state) {
        ItemStatus::Current => SkillAction {
            harness,
            target: "hooks",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Unchanged,
            detail: "OpenCode brot.js plugin is already up to date".to_owned(),
            error_code: None,
        },
        ItemStatus::Plugin => SkillAction {
            harness,
            target: "hooks",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Skipped,
            detail: "already installed externally (symlink or unmanaged brot.js)".to_owned(),
            error_code: None,
        },
        ItemStatus::Missing | ItemStatus::Outdated => {
            let is_new = matches!(state, FileState::Missing);
            let outcome = if is_new {
                ActionOutcome::Installed
            } else {
                ActionOutcome::Updated
            };
            if dry_run {
                return SkillAction {
                    harness,
                    target: "hooks",
                    path: Some(path.to_owned()),
                    outcome,
                    detail: if is_new {
                        "would write OpenCode brot.js plugin".to_owned()
                    } else {
                        "would update OpenCode brot.js plugin".to_owned()
                    },
                    error_code: None,
                };
            }
            match install_port.write_file(path, OPENCODE_BROT_JS) {
                Ok(()) => SkillAction {
                    harness,
                    target: "hooks",
                    path: Some(path.to_owned()),
                    outcome,
                    detail: if is_new {
                        "wrote OpenCode brot.js plugin".to_owned()
                    } else {
                        "updated OpenCode brot.js plugin".to_owned()
                    },
                    error_code: None,
                },
                Err(e) => SkillAction {
                    harness,
                    target: "hooks",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Failed,
                    detail: e.message,
                    error_code: Some(e.code.as_str()),
                },
            }
        }
        ItemStatus::Foreign => {
            if !force {
                return SkillAction {
                    harness,
                    target: "hooks",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Conflict,
                    detail: "existing brot.js was not installed by brot; pass --force to replace"
                        .to_owned(),
                    error_code: Some(ErrorCode::NotCleanable.as_str()),
                };
            }
            if dry_run {
                return SkillAction {
                    harness,
                    target: "hooks",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Replaced,
                    detail: "would replace foreign brot.js with managed OpenCode plugin".to_owned(),
                    error_code: None,
                };
            }
            match install_port.write_file(path, OPENCODE_BROT_JS) {
                Ok(()) => SkillAction {
                    harness,
                    target: "hooks",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Replaced,
                    detail: "replaced foreign brot.js with managed OpenCode plugin".to_owned(),
                    error_code: None,
                },
                Err(e) => SkillAction {
                    harness,
                    target: "hooks",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Failed,
                    detail: e.message,
                    error_code: Some(e.code.as_str()),
                },
            }
        }
        _ => SkillAction {
            harness,
            target: "hooks",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Failed,
            detail: match state {
                FileState::Unreadable(msg) => msg,
                _ => "OpenCode plugin path is unreadable".to_owned(),
            },
            error_code: Some(ErrorCode::Io.as_str()),
        },
    }
}

fn apply_opencode_hook_uninstall(
    install_port: &dyn SkillInstallPort,
    harness: &'static str,
    path: &str,
    dry_run: bool,
) -> SkillAction {
    let state = install_port.read_file(path);
    match classify_opencode_plugin_file(&state) {
        ItemStatus::Missing => SkillAction {
            harness,
            target: "hooks",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Unchanged,
            detail: "no managed OpenCode brot.js plugin installed".to_owned(),
            error_code: None,
        },
        ItemStatus::Current | ItemStatus::Outdated => {
            if dry_run {
                return SkillAction {
                    harness,
                    target: "hooks",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Removed,
                    detail: "would remove managed OpenCode brot.js plugin".to_owned(),
                    error_code: None,
                };
            }
            match install_port.remove_file(path) {
                Ok(()) => SkillAction {
                    harness,
                    target: "hooks",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Removed,
                    detail: "removed managed OpenCode brot.js plugin".to_owned(),
                    error_code: None,
                },
                Err(e) => SkillAction {
                    harness,
                    target: "hooks",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Failed,
                    detail: e.message,
                    error_code: Some(e.code.as_str()),
                },
            }
        }
        ItemStatus::Plugin | ItemStatus::Foreign => SkillAction {
            harness,
            target: "hooks",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Skipped,
            detail: "left untouched (not installed by brot skill install)".to_owned(),
            error_code: None,
        },
        _ => SkillAction {
            harness,
            target: "hooks",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Failed,
            detail: match state {
                FileState::Unreadable(msg) => msg,
                _ => "OpenCode plugin path is unreadable".to_owned(),
            },
            error_code: Some(ErrorCode::Io.as_str()),
        },
    }
}

// ---------------------------------------------------------------------------
// Pure JSON hook classification, merging, and removal
// ---------------------------------------------------------------------------

fn canonical_hooks_template(harness: Harness) -> Option<&'static str> {
    match harness {
        Harness::ClaudeCode => Some(CLAUDE_HOOKS_JSON),
        Harness::Codex => Some(CODEX_HOOKS_JSON),
        Harness::Antigravity => Some(ANTIGRAVITY_HOOKS_JSON),
        _ => None,
    }
}

fn parse_json_object(text: &str) -> Result<Map<String, Value>, &'static str> {
    let v: Value = serde_json::from_str(text).map_err(|_| "file is not valid JSON")?;
    v.as_object()
        .cloned()
        .ok_or("file root must be a JSON object")
}

fn is_brot_command_handler(handler: &Value, harness: Harness) -> bool {
    let Some(obj) = handler.as_object() else {
        return false;
    };
    if obj
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t != "command")
    {
        return false;
    }
    obj.get("command")
        .and_then(Value::as_str)
        .is_some_and(|cmd| matches!(command_match(cmd, harness), CommandMatch::Hook(_)))
}

fn group_contains_brot(group: &Value, harness: Harness) -> bool {
    group
        .as_object()
        .and_then(|o| o.get("hooks"))
        .and_then(Value::as_array)
        .is_some_and(|arr| arr.iter().any(|h| is_brot_command_handler(h, harness)))
}

fn classify_settings_hooks(harness: Harness, state: &FileState) -> ItemStatus {
    let text = match state {
        FileState::Missing => return ItemStatus::Missing,
        FileState::Unreadable(_) | FileState::Symlink { content: None } => {
            return ItemStatus::Unreadable;
        }
        FileState::File(t) | FileState::Symlink { content: Some(t) } => t,
    };
    let Ok(root) = parse_json_object(text) else {
        return ItemStatus::Unreadable;
    };
    let Some(hooks_val) = root.get("hooks") else {
        return ItemStatus::Missing;
    };
    let Some(hooks_obj) = hooks_val.as_object() else {
        return ItemStatus::Unreadable;
    };
    let Some(tpl_str) = canonical_hooks_template(harness) else {
        return ItemStatus::Unsupported;
    };
    let Ok(tpl_root) = parse_json_object(tpl_str) else {
        return ItemStatus::Unreadable;
    };
    let Some(tpl_hooks) = tpl_root.get("hooks").and_then(Value::as_object) else {
        return ItemStatus::Unreadable;
    };

    let mut any_brot = false;
    let mut all_match = true;

    // Check every existing event array for brot entries.
    for (event, arr_val) in hooks_obj {
        let Some(arr) = arr_val.as_array() else {
            continue;
        };
        let brot_entries: Vec<&Value> = arr
            .iter()
            .filter(|g| group_contains_brot(g, harness))
            .collect();
        if !brot_entries.is_empty() {
            any_brot = true;
            match tpl_hooks.get(event).and_then(Value::as_array) {
                Some(expected) if expected.len() == brot_entries.len() => {
                    if !expected
                        .iter()
                        .zip(brot_entries.iter())
                        .all(|(e, a)| e == *a)
                    {
                        all_match = false;
                    }
                }
                _ => all_match = false,
            }
        }
    }

    // Ensure every canonical event is present.
    for (event, expected_val) in tpl_hooks {
        let Some(expected) = expected_val.as_array() else {
            continue;
        };
        let actual = hooks_obj
            .get(event)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter(|g| group_contains_brot(g, harness))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if actual.len() != expected.len()
            || !expected.iter().zip(actual.iter()).all(|(e, a)| e == *a)
        {
            all_match = false;
        }
    }

    if !any_brot {
        ItemStatus::Missing
    } else if all_match {
        ItemStatus::Current
    } else {
        ItemStatus::Outdated
    }
}

fn merge_settings_hooks(existing: Option<&str>, harness: Harness) -> Result<String, &'static str> {
    let mut root = match existing {
        Some(text) => parse_json_object(text)?,
        None => Map::new(),
    };
    let tpl_str = canonical_hooks_template(harness).ok_or("unsupported harness")?;
    let tpl_root = parse_json_object(tpl_str)?;
    let tpl_hooks = tpl_root
        .get("hooks")
        .and_then(Value::as_object)
        .ok_or("invalid hook template")?;

    let hooks_entry = root
        .entry("hooks".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    let hooks_obj = hooks_entry
        .as_object_mut()
        .ok_or("existing 'hooks' key is not a JSON object")?;

    // Strip any existing brot hook handlers across every event array,
    // preserving unrelated hook handlers and unrelated groups intact.
    strip_brot_from_settings_hooks(hooks_obj, harness);

    // Append canonical brot entries per event.
    for (event, expected_val) in tpl_hooks {
        let Some(expected_arr) = expected_val.as_array() else {
            continue;
        };
        let event_entry = hooks_obj
            .entry(event.clone())
            .or_insert_with(|| Value::Array(Vec::new()));
        let event_arr = event_entry
            .as_array_mut()
            .ok_or("existing hook event entry is not a JSON array")?;
        for item in expected_arr {
            event_arr.push(item.clone());
        }
    }

    let mut out =
        serde_json::to_string_pretty(&Value::Object(root)).map_err(|_| "JSON encode failed")?;
    out.push('\n');
    Ok(out)
}

fn strip_brot_from_settings_hooks(hooks_obj: &mut Map<String, Value>, harness: Harness) -> bool {
    let mut removed_any = false;
    let mut empty_events = Vec::new();
    for (event, arr_val) in hooks_obj.iter_mut() {
        let Some(arr) = arr_val.as_array_mut() else {
            continue;
        };
        let mut kept_groups = Vec::with_capacity(arr.len());
        for mut group in arr.drain(..) {
            if let Some(obj) = group.as_object_mut()
                && let Some(Value::Array(handlers)) = obj.get_mut("hooks")
            {
                let before = handlers.len();
                handlers.retain(|h| !is_brot_command_handler(h, harness));
                if handlers.len() != before {
                    removed_any = true;
                }
                if handlers.is_empty() && before > 0 {
                    // Drop the now-empty wrapper group.
                    continue;
                }
            }
            kept_groups.push(group);
        }
        *arr = kept_groups;
        if arr.is_empty() {
            empty_events.push(event.clone());
        }
    }
    for ev in empty_events {
        hooks_obj.remove(&ev);
    }
    removed_any
}

fn remove_settings_hooks(
    existing: &str,
    harness: Harness,
) -> Result<(bool, Option<String>), &'static str> {
    let mut root = parse_json_object(existing)?;
    let Some(hooks_val) = root.get_mut("hooks") else {
        return Ok((false, None));
    };
    let hooks_obj = hooks_val
        .as_object_mut()
        .ok_or("existing 'hooks' key is not a JSON object")?;
    let removed = strip_brot_from_settings_hooks(hooks_obj, harness);
    if !removed {
        return Ok((false, None));
    }
    if hooks_obj.is_empty() {
        root.remove("hooks");
    }
    // For Codex hooks.json, remove the whole file if it became empty; for
    // Claude settings.json keep `{}\n` if empty only when other keys existed,
    // or remove if the file is now completely empty.
    if root.is_empty() && harness == Harness::Codex {
        return Ok((true, None));
    }
    let mut out =
        serde_json::to_string_pretty(&Value::Object(root)).map_err(|_| "JSON encode failed")?;
    out.push('\n');
    Ok((true, Some(out)))
}

fn antigravity_group_has_brot(group: &Value) -> bool {
    let Some(obj) = group.as_object() else {
        return false;
    };
    for (event, val) in obj {
        if event == "enabled" {
            continue;
        }
        let Some(arr) = val.as_array() else {
            continue;
        };
        for item in arr {
            if is_brot_command_handler(item, Harness::Antigravity)
                || group_contains_brot(item, Harness::Antigravity)
            {
                return true;
            }
        }
    }
    false
}

fn classify_antigravity_hooks(state: &FileState) -> ItemStatus {
    let text = match state {
        FileState::Missing => return ItemStatus::Missing,
        FileState::Unreadable(_) | FileState::Symlink { content: None } => {
            return ItemStatus::Unreadable;
        }
        FileState::File(t) | FileState::Symlink { content: Some(t) } => t,
    };
    let Ok(root) = parse_json_object(text) else {
        return ItemStatus::Unreadable;
    };
    let Some(group) = root.get("brot") else {
        return ItemStatus::Missing;
    };
    let Ok(tpl_root) = parse_json_object(ANTIGRAVITY_HOOKS_JSON) else {
        return ItemStatus::Unreadable;
    };
    let Some(expected) = tpl_root.get("brot") else {
        return ItemStatus::Unreadable;
    };
    if group == expected {
        ItemStatus::Current
    } else if antigravity_group_has_brot(group) {
        ItemStatus::Outdated
    } else {
        ItemStatus::Foreign
    }
}

fn merge_antigravity_hooks(existing: Option<&str>) -> Result<String, &'static str> {
    let mut root = match existing {
        Some(text) => parse_json_object(text)?,
        None => Map::new(),
    };
    let tpl_root = parse_json_object(ANTIGRAVITY_HOOKS_JSON)?;
    let expected = tpl_root
        .get("brot")
        .cloned()
        .ok_or("invalid Antigravity hook template")?;
    root.insert("brot".to_owned(), expected);
    let mut out =
        serde_json::to_string_pretty(&Value::Object(root)).map_err(|_| "JSON encode failed")?;
    out.push('\n');
    Ok(out)
}

fn remove_antigravity_hooks(existing: &str) -> Result<(bool, Option<String>), &'static str> {
    let mut root = parse_json_object(existing)?;
    let Some(group) = root.get("brot") else {
        return Ok((false, None));
    };
    if !antigravity_group_has_brot(group) {
        return Ok((false, None));
    }
    root.remove("brot");
    if root.is_empty() {
        return Ok((true, None));
    }
    let mut out =
        serde_json::to_string_pretty(&Value::Object(root)).map_err(|_| "JSON encode failed")?;
    out.push('\n');
    Ok((true, Some(out)))
}

fn apply_json_hook_install(
    install_port: &dyn SkillInstallPort,
    harness: Harness,
    path: &str,
    dry_run: bool,
    force: bool,
) -> SkillAction {
    let slug = harness.as_str();
    let state = install_port.read_file(path);
    let status = if harness == Harness::Antigravity {
        classify_antigravity_hooks(&state)
    } else {
        classify_settings_hooks(harness, &state)
    };

    match status {
        ItemStatus::Current => SkillAction {
            harness: slug,
            target: "hooks",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Unchanged,
            detail: "direct hooks are already up to date".to_owned(),
            error_code: None,
        },
        ItemStatus::Foreign if !force => SkillAction {
            harness: slug,
            target: "hooks",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Conflict,
            detail: "existing 'brot' hook group was not installed by brot; pass --force to replace"
                .to_owned(),
            error_code: Some(ErrorCode::NotCleanable.as_str()),
        },
        ItemStatus::Unreadable => SkillAction {
            harness: slug,
            target: "hooks",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Conflict,
            detail: match state {
                FileState::Unreadable(msg) => msg,
                _ => "existing hook file is not valid JSON; refusing to overwrite".to_owned(),
            },
            error_code: Some(ErrorCode::NotCleanable.as_str()),
        },
        ItemStatus::Missing | ItemStatus::Outdated | ItemStatus::Foreign => {
            let existing = match &state {
                FileState::Missing => None,
                FileState::File(t) | FileState::Symlink { content: Some(t) } => Some(t.as_str()),
                _ => None,
            };
            let merged = if harness == Harness::Antigravity {
                merge_antigravity_hooks(existing)
            } else {
                merge_settings_hooks(existing, harness)
            };
            let rendered = match merged {
                Ok(s) => s,
                Err(msg) => {
                    return SkillAction {
                        harness: slug,
                        target: "hooks",
                        path: Some(path.to_owned()),
                        outcome: ActionOutcome::Conflict,
                        detail: msg.to_owned(),
                        error_code: Some(ErrorCode::NotCleanable.as_str()),
                    };
                }
            };
            let outcome = match status {
                ItemStatus::Missing => ActionOutcome::Installed,
                ItemStatus::Outdated => ActionOutcome::Updated,
                ItemStatus::Foreign => ActionOutcome::Replaced,
                _ => ActionOutcome::Installed,
            };
            if dry_run {
                return SkillAction {
                    harness: slug,
                    target: "hooks",
                    path: Some(path.to_owned()),
                    outcome,
                    detail: match outcome {
                        ActionOutcome::Installed => "would merge brot hooks".to_owned(),
                        ActionOutcome::Updated => "would update brot hooks".to_owned(),
                        ActionOutcome::Replaced => {
                            "would replace foreign 'brot' hook group".to_owned()
                        }
                        _ => "would write brot hooks".to_owned(),
                    },
                    error_code: None,
                };
            }
            match install_port.write_file(path, &rendered) {
                Ok(()) => SkillAction {
                    harness: slug,
                    target: "hooks",
                    path: Some(path.to_owned()),
                    outcome,
                    detail: match outcome {
                        ActionOutcome::Installed => "merged brot hooks".to_owned(),
                        ActionOutcome::Updated => "updated brot hooks".to_owned(),
                        ActionOutcome::Replaced => "replaced foreign 'brot' hook group".to_owned(),
                        _ => "wrote brot hooks".to_owned(),
                    },
                    error_code: None,
                },
                Err(e) => SkillAction {
                    harness: slug,
                    target: "hooks",
                    path: Some(path.to_owned()),
                    outcome: ActionOutcome::Failed,
                    detail: e.message,
                    error_code: Some(e.code.as_str()),
                },
            }
        }
        _ => SkillAction {
            harness: slug,
            target: "hooks",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Skipped,
            detail: "unsupported".to_owned(),
            error_code: None,
        },
    }
}

fn apply_json_hook_uninstall(
    install_port: &dyn SkillInstallPort,
    harness: Harness,
    path: &str,
    dry_run: bool,
) -> SkillAction {
    let slug = harness.as_str();
    let state = install_port.read_file(path);
    let text = match &state {
        FileState::Missing => {
            return SkillAction {
                harness: slug,
                target: "hooks",
                path: Some(path.to_owned()),
                outcome: ActionOutcome::Unchanged,
                detail: "no direct hooks file present".to_owned(),
                error_code: None,
            };
        }
        FileState::File(t) | FileState::Symlink { content: Some(t) } => t.as_str(),
        FileState::Unreadable(msg) => {
            return SkillAction {
                harness: slug,
                target: "hooks",
                path: Some(path.to_owned()),
                outcome: ActionOutcome::Failed,
                detail: msg.clone(),
                error_code: Some(ErrorCode::Io.as_str()),
            };
        }
        FileState::Symlink { content: None } => {
            return SkillAction {
                harness: slug,
                target: "hooks",
                path: Some(path.to_owned()),
                outcome: ActionOutcome::Failed,
                detail: "hook file symlink is unreadable".to_owned(),
                error_code: Some(ErrorCode::Io.as_str()),
            };
        }
    };

    let result = if harness == Harness::Antigravity {
        remove_antigravity_hooks(text)
    } else {
        remove_settings_hooks(text, harness)
    };
    let (removed, remaining) = match result {
        Ok(pair) => pair,
        Err(msg) => {
            return SkillAction {
                harness: slug,
                target: "hooks",
                path: Some(path.to_owned()),
                outcome: ActionOutcome::Conflict,
                detail: msg.to_owned(),
                error_code: Some(ErrorCode::NotCleanable.as_str()),
            };
        }
    };
    if !removed {
        return SkillAction {
            harness: slug,
            target: "hooks",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Unchanged,
            detail: "no direct brot hooks present".to_owned(),
            error_code: None,
        };
    }
    if dry_run {
        return SkillAction {
            harness: slug,
            target: "hooks",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Removed,
            detail: if remaining.is_some() {
                "would remove brot hooks (preserving other settings)".to_owned()
            } else {
                "would remove empty hooks file".to_owned()
            },
            error_code: None,
        };
    }
    let op = match remaining {
        Some(updated) => install_port.write_file(path, &updated),
        None => install_port.remove_file(path),
    };
    match op {
        Ok(()) => SkillAction {
            harness: slug,
            target: "hooks",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Removed,
            detail: "removed direct brot hooks".to_owned(),
            error_code: None,
        },
        Err(e) => SkillAction {
            harness: slug,
            target: "hooks",
            path: Some(path.to_owned()),
            outcome: ActionOutcome::Failed,
            detail: e.message,
            error_code: Some(e.code.as_str()),
        },
    }
}

fn muse_plugin_install_steps() -> Vec<String> {
    vec![
        "muse plugins marketplace add bitrot-sanitation-skill https://github.com/smorinlabs/bitrot-sanitation-skill.git".to_owned(),
        "muse plugins install brot@bitrot-sanitation-skill".to_owned(),
        "muse plugins approve brot".to_owned(),
    ]
}

fn native_plugin_uninstall_hint(harness: Harness, plugin: &str) -> String {
    match harness {
        Harness::ClaudeCode => format!(
            "Claude Code plugin ({plugin}): run 'claude plugin uninstall brot@bitrot-sanitation-skill'"
        ),
        Harness::Codex => format!(
            "Codex plugin ({plugin}): run 'codex plugin remove brot@bitrot-sanitation-skill'"
        ),
        Harness::Muse => format!(
            "Muse plugin ({plugin}): run 'muse plugins uninstall brot@bitrot-sanitation-skill'"
        ),
        Harness::Antigravity => {
            format!("Antigravity plugin ({plugin}): run 'agy plugin remove brot'")
        }
        Harness::OpenCode => {
            format!("OpenCode external plugin ({plugin}): remove the symlink/file manually")
        }
        Harness::Other => format!("plugin ({plugin}): uninstall via harness"),
    }
}

fn push_unique(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeSkillInstall;
    use crate::harness_config::{Declaration, HookSource};

    #[test]
    fn install_merges_claude_and_codex_preserving_existing_settings_and_is_idempotent() {
        let fake = FakeSkillInstall::with_detected(&[Harness::ClaudeCode, Harness::Codex]);
        fake.seed_file(
            "/home/.claude/settings.json",
            r#"{"theme":"dark","hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"echo other"}]}]}}"#,
        );

        let r1 = install(&fake, &fake, &InstallOptions::default());
        assert!(r1.first_error().is_none(), "{r1:?}");
        assert!(
            r1.next_steps
                .iter()
                .any(|s| s.contains("/hooks") && s.contains("Codex"))
        );

        // Claude settings still contains "theme":"dark" and "echo other" hook.
        let claude_json = fake.file_text("/home/.claude/settings.json").unwrap();
        let claude_val: Value = serde_json::from_str(&claude_json).unwrap();
        assert_eq!(claude_val["theme"], "dark");
        let pre = claude_val["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2);
        assert_eq!(pre[0]["hooks"][0]["command"], "echo other");

        // Re-running install is completely idempotent.
        let r2 = install(&fake, &fake, &InstallOptions::default());
        assert!(r2.first_error().is_none());
        assert!(
            r2.actions
                .iter()
                .all(|a| a.outcome == ActionOutcome::Unchanged),
            "{:?}",
            r2.actions
        );

        // Uninstall removes brot hooks while preserving "theme":"dark" and "echo other".
        let ru = uninstall(&fake, &fake, &UninstallOptions::default());
        assert!(ru.first_error().is_none());
        let after = fake.file_text("/home/.claude/settings.json").unwrap();
        let after_val: Value = serde_json::from_str(&after).unwrap();
        assert_eq!(after_val["theme"], "dark");
        let pre_after = after_val["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre_after.len(), 1);
        assert_eq!(pre_after[0]["hooks"][0]["command"], "echo other");
        assert!(
            fake.file_text("/home/.claude/skills/brot/SKILL.md")
                .is_none()
        );
        // Codex hooks.json became empty and was removed cleanly.
        assert!(fake.file_text("/home/.codex/hooks.json").is_none());
    }

    #[test]
    fn plugin_wins_never_double_installs_and_status_flags_duplicates() {
        let fake = FakeSkillInstall::with_detected(&[Harness::ClaudeCode]);
        fake.seed_hook_config(
            Harness::ClaudeCode,
            HookConfig {
                declaration: Declaration::Declared,
                reason: None,
                sources: vec![HookSource {
                    path: "/plugins/brot/hooks/hooks.json".to_owned(),
                    plugin: Some("brot".to_owned()),
                    version: Some("0.4.0".to_owned()),
                    events: vec!["session-start".to_owned()],
                    trust: Trust::Trusted,
                    trust_reason: "enabled".to_owned(),
                }],
                read: Vec::new(),
                plugin_files_read: 1,
                hooks_disabled: None,
            },
        );

        let r = install(&fake, &fake, &InstallOptions::default());
        assert!(r.first_error().is_none());
        assert!(
            r.actions
                .iter()
                .all(|a| a.outcome == ActionOutcome::Skipped)
        );
        assert!(
            fake.file_text("/home/.claude/skills/brot/SKILL.md")
                .is_none()
        );
        assert!(fake.file_text("/home/.claude/settings.json").is_none());

        // If a direct stub and direct hooks ALSO exist, status reports Duplicate.
        fake.seed_file("/home/.claude/skills/brot/SKILL.md", THIN_STUB_CLI_MD);
        fake.seed_file("/home/.claude/settings.json", CLAUDE_HOOKS_JSON);
        let st = status(&fake, &fake, &[Harness::ClaudeCode], false);
        assert_eq!(st.harnesses[0].skill_status, ItemStatus::Duplicate);
        assert_eq!(st.harnesses[0].hook_status, ItemStatus::Duplicate);
        assert_eq!(st.harnesses[0].channel, InstallChannel::Mixed);
    }

    #[test]
    fn foreign_skill_conflicts_without_force_and_replaces_with_force() {
        let fake = FakeSkillInstall::with_detected(&[Harness::ClaudeCode]);
        fake.seed_file("/home/.claude/skills/brot/SKILL.md", "# my custom skill\n");

        let r1 = install(&fake, &fake, &InstallOptions::default());
        let err = r1.first_error().expect("conflict expected");
        assert_eq!(err.code, ErrorCode::NotCleanable);
        assert_eq!(
            fake.file_text("/home/.claude/skills/brot/SKILL.md")
                .as_deref(),
            Some("# my custom skill\n")
        );

        let foreign = foreign_paths_requiring_consent(
            &fake,
            &fake,
            &InstallOptions {
                force: true,
                ..Default::default()
            },
        );
        assert_eq!(foreign, vec!["/home/.claude/skills/brot/SKILL.md"]);

        let r2 = install(
            &fake,
            &fake,
            &InstallOptions {
                force: true,
                ..Default::default()
            },
        );
        assert!(r2.first_error().is_none());
        assert_eq!(
            fake.file_text("/home/.claude/skills/brot/SKILL.md")
                .as_deref(),
            Some(THIN_STUB_CLI_MD)
        );
    }

    #[test]
    fn muse_never_writes_hooks_and_hands_off_to_native_plugin() {
        let fake = FakeSkillInstall::with_detected(&[Harness::Muse]);
        let r = install(&fake, &fake, &InstallOptions::default());
        assert!(r.first_error().is_none());
        assert_eq!(
            fake.file_text("/home/.agents/skills/brot/SKILL.md")
                .as_deref(),
            Some(THIN_STUB_CLI_MD)
        );
        assert!(r.actions.iter().any(|a| {
            a.harness == "muse" && a.target == "hooks" && a.outcome == ActionOutcome::ManualRequired
        }));
        assert!(
            r.next_steps
                .iter()
                .any(|s| s.contains("muse plugins install"))
        );
    }

    #[test]
    fn antigravity_upserts_and_removes_brot_group_preserving_siblings() {
        let fake = FakeSkillInstall::with_detected(&[Harness::Antigravity]);
        fake.seed_file(
            "/home/.gemini/config/hooks.json",
            r#"{"other-tool":{"Stop":[{"type":"command","command":"echo hi"}]}}"#,
        );

        let r = install(&fake, &fake, &InstallOptions::default());
        assert!(r.first_error().is_none());
        let text = fake.file_text("/home/.gemini/config/hooks.json").unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        assert!(v.get("other-tool").is_some());
        assert!(v.get("brot").is_some());

        let ru = uninstall(&fake, &fake, &UninstallOptions::default());
        assert!(ru.first_error().is_none());
        let after = fake.file_text("/home/.gemini/config/hooks.json").unwrap();
        let v2: Value = serde_json::from_str(&after).unwrap();
        assert!(v2.get("other-tool").is_some());
        assert!(v2.get("brot").is_none());
    }

    #[test]
    fn opencode_managed_install_and_uninstall_and_symlink_skip() {
        let fake = FakeSkillInstall::with_detected(&[Harness::OpenCode]);
        let r = install(&fake, &fake, &InstallOptions::default());
        assert!(r.first_error().is_none());
        assert_eq!(
            fake.file_text("/home/.config/opencode/plugins/brot.js")
                .as_deref(),
            Some(OPENCODE_BROT_JS)
        );

        let ru = uninstall(&fake, &fake, &UninstallOptions::default());
        assert!(ru.first_error().is_none());
        assert!(
            fake.file_text("/home/.config/opencode/plugins/brot.js")
                .is_none()
        );

        // Symlinked external plugin is treated as Plugin and left untouched.
        fake.seed_symlink(
            "/home/.config/opencode/plugins/brot.js",
            Some(OPENCODE_BROT_JS.to_owned()),
        );
        let r2 = install(&fake, &fake, &InstallOptions::default());
        assert!(r2.first_error().is_none());
        assert!(
            r2.actions
                .iter()
                .any(|a| a.target == "hooks" && a.outcome == ActionOutcome::Skipped)
        );
    }

    #[test]
    fn dry_run_and_fallback_shared_install_when_no_harness_detected() {
        let fake = FakeSkillInstall::with_detected(&[]);
        let dry = install(
            &fake,
            &fake,
            &InstallOptions {
                dry_run: true,
                ..Default::default()
            },
        );
        assert!(dry.first_error().is_none());
        assert_eq!(dry.actions.len(), 1);
        assert_eq!(dry.actions[0].harness, "shared");
        assert_eq!(dry.actions[0].outcome, ActionOutcome::Installed);
        assert!(
            fake.file_text("/home/.agents/skills/brot/SKILL.md")
                .is_none()
        );

        let real = install(&fake, &fake, &InstallOptions::default());
        assert!(real.first_error().is_none());
        assert_eq!(
            fake.file_text("/home/.agents/skills/brot/SKILL.md")
                .as_deref(),
            Some(THIN_STUB_CLI_MD)
        );
    }
}
