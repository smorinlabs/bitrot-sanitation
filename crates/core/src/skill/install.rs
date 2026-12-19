//! Pure plugin-aware planning and reconciliation for `brot skill status`,
//! `brot skill install`, and `brot skill uninstall`.
//!
//! Architecture:
//! 1. Discovery inspects each harness once through [`SkillInstallPort`] and
//!    [`HarnessConfigPort`].
//! 2. Planning builds one immutable [`SkillPlan`] keyed by physical [`PathBuf`]
//!    destination, containing ownership evidence, consumer harnesses, exact
//!    prior snapshots ([`ExpectedPrior`]), private proposed content, and
//!    required consent.
//! 3. `--dry-run`, consent prompts, and execution all consume the same
//!    [`SkillPlan`]. Execution checks [`SignalPort`] before each mutation and
//!    revalidates [`ExpectedPrior`] under a lock inside [`SkillInstallPort`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::{BrotError, ErrorCode};
use crate::harness_config::{
    Declaration, HookConfig, SourceMatch, SourceScope, Trust, opencode_plugin_match,
};
use crate::model::Harness;
use crate::ports::{HarnessConfigPort, SignalPort};
use crate::skill::catalog::{
    OPENCODE_BROT_JS_CLI, STUB_VERSION, THIN_STUB_CLI_MD, THIN_STUB_PLUGIN_MD,
};
use crate::skill::json_hooks::{
    JsonHookState, JsonPatchResult, classify_antigravity_hooks, classify_settings_hooks,
    plan_antigravity_hook_merge, plan_antigravity_hook_remove, plan_settings_hook_merge,
    plan_settings_hook_remove,
};

/// Canonical order of harnesses managed by `brot skill`.
pub const MANAGED_HARNESSES: &[Harness] = &[
    Harness::ClaudeCode,
    Harness::Codex,
    Harness::Muse,
    Harness::OpenCode,
    Harness::Antigravity,
    Harness::Borg1,
];

/// Ownership prefix stamped on line 1 of CLI-managed OpenCode `brot.js`.
pub const OPENCODE_MANAGED_PREFIX: &str = "// brot-managed: v";

/// Exact historical CLI-owned `SKILL.md` templates eligible for automatic
/// update or removal (`H4`). Any hand-edited copy is preserved as foreign.
const KNOWN_CLI_STUBS: &[&str] = &[THIN_STUB_CLI_MD];

/// Exact plugin-owned `SKILL.md` templates (external; never overwritten or
/// deleted by `brot skill install|uninstall` — `C1`).
const KNOWN_PLUGIN_STUBS: &[&str] = &[THIN_STUB_PLUGIN_MD];

/// Exact historical CLI-owned OpenCode `brot.js` templates (`H4`).
const KNOWN_CLI_OPENCODE_JS: &[&str] = &[OPENCODE_BROT_JS_CLI];

/// Outcome of reading a single path through [`SkillInstallPort`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileState {
    /// Path does not exist.
    Missing,
    /// Regular UTF-8 file verified non-symlink at every managed component.
    File(String),
    /// Symlink at the final component or a managed ancestor directory (such as
    /// Mode C `~/.agents/skills/brot` -> checkout). Never mutated (`C1`, `H1`).
    Symlink {
        /// True when a managed parent directory is a symlink.
        via_parent: bool,
        /// Bounded regular target content, if readable.
        content: Option<String>,
    },
    /// Non-regular entry (directory/FIFO) or read error (permission denied,
    /// > 1 MiB, invalid UTF-8). Fixed message only; never quotes file content.
    Unreadable(String),
}

/// Precondition verified under lock right before committing a write or removal
/// (`H5`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectedPrior {
    /// Target path must still be absent at commit time (exclusive create).
    Missing,
    /// Target path must still be a non-symlink regular file with these exact
    /// UTF-8 contents.
    ExactContent(String),
}

/// Resolved per-harness target paths for user or project scope (`M7`: uses
/// [`PathBuf`] throughout OS discovery and mutation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessTargetPaths {
    /// Whether this harness was detected on this machine / workspace.
    pub detected: bool,
    /// Direct skill file path (`~/.claude/skills/brot/SKILL.md` or shared
    /// `~/.agents/skills/brot/SKILL.md`, or workspace equivalent).
    pub skill_path: Option<PathBuf>,
    /// Direct hook file path when the harness supports clean direct hook
    /// writes in this scope; `None` for Muse or unsupported project scope.
    pub hook_path: Option<PathBuf>,
    /// Fixed explanation when `hook_path` is `None`.
    pub hook_unavailable_reason: Option<String>,
}

/// Port abstracting OS filesystem operations for `brot skill`.
pub trait SkillInstallPort {
    /// Resolve target paths and detection status for `harness`.
    fn harness_paths(&self, harness: Harness, project: bool) -> HarnessTargetPaths;
    /// Shared fallback skill path (`~/.agents/skills/brot/SKILL.md` or
    /// `<workspace>/.agents/skills/brot/SKILL.md`).
    fn shared_skill_path(&self, project: bool) -> Option<PathBuf>;
    /// Legacy OpenCode skill path (`~/.config/opencode/skills/brot/SKILL.md`
    /// in user scope), inspected so OpenCode skill status does not miss
    /// manual symlinks (`M2`).
    fn opencode_legacy_skill_path(&self, project: bool) -> Option<PathBuf>;
    /// Resolved workspace root (used to distinguish workspace-scoped plugins
    /// from user-scoped plugins — `H10`).
    fn workspace_root(&self) -> Option<PathBuf>;
    /// Inspect `path`, checking managed parent directories and final component
    /// for symlinks and enforcing bounded non-blocking UTF-8 reads.
    fn read_file(&self, path: &Path) -> FileState;
    /// Atomically write UTF-8 `content` to `path` under lock after revalidating
    /// that `path` is not a symlink (nor under a symlinked managed dir) and
    /// still matches `expected`, polling `signals` before lock and before commit
    /// (`H1`, `H5`, `H6`, `H14`).
    fn commit_write(
        &self,
        path: &Path,
        expected: &ExpectedPrior,
        content: &str,
        is_settings_json: bool,
        signals: &dyn SignalPort,
    ) -> Result<(), BrotError>;
    /// Remove `path` under lock after revalidating that `path` is not a symlink
    /// (nor under a symlinked managed dir) and still matches `expected`,
    /// polling `signals` before lock and before commit (`C1`, `H5`, `H14`).
    fn commit_remove(
        &self,
        path: &Path,
        expected: &ExpectedPrior,
        signals: &dyn SignalPort,
    ) -> Result<(), BrotError>;
}

/// State of a single item (skill stub or hooks) for one harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ItemStatus {
    /// Managed by an installed harness plugin bundle or external plugin copy.
    Plugin,
    /// Installed directly by `brot skill install` and matches this binary.
    Current,
    /// Installed directly by an older known `brot` template.
    Outdated,
    /// Not installed.
    Missing,
    /// Present on disk but not an exact known CLI-owned template (including
    /// hand-edited files or symlinks).
    Foreign,
    /// Installed both via a harness plugin AND directly on disk.
    Duplicate,
    /// File could not be read or parsed losslessly.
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
    /// Whether the harness was detected on this machine / workspace.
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
    /// Plugin path or identifier when an effective plugin was detected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_source: Option<String>,
    /// Advisory notes (trust prompts, disabled hooks, conflicts).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Suggested manual follow-up commands.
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

/// What one planned or executed action did to a target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActionOutcome {
    /// Created a new file or added hooks.
    Installed,
    /// Updated an outdated CLI-owned file or hook set.
    Updated,
    /// Replaced a foreign file under `--force`.
    Replaced,
    /// Removed a CLI-owned file or hook set.
    Removed,
    /// Already up to date; nothing written.
    Unchanged,
    /// Intentionally skipped (plugin-managed, `--skill-only`, shared consumer
    /// remaining, or harness skipped due to sibling conflict).
    Skipped,
    /// Requires manual plugin command (Muse hooks or native plugin removal).
    ManualRequired,
    /// Refused due to conflict (foreign/modified file, symlink target,
    /// malformed JSON, custom brot hook, or drift during commit).
    Conflict,
    /// Failed with a runtime I/O error.
    Failed,
}

/// One planned or executed per-destination action record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillAction {
    /// Primary harness slug (or `"shared"` for the fallback skill stub).
    pub harness: &'static str,
    /// All harnesses sharing this physical destination (`H7`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub harnesses: Vec<&'static str>,
    /// `"skill"` or `"hooks"`.
    pub target: &'static str,
    /// Target path for display, when a filesystem path is involved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Planned or executed outcome.
    pub outcome: ActionOutcome,
    /// Human-readable explanation.
    pub detail: String,
    /// Stable `BROTxxx` error code when `outcome` is `Conflict` or `Failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<&'static str>,
    /// Whether this target required explicit user consent (`R8.1`).
    #[serde(skip_serializing_if = "is_false")]
    pub requires_consent: bool,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if signature"
)]
const fn is_false(b: &bool) -> bool {
    !*b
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
    /// Allow replacing a `foreign` skill stub, `foreign` OpenCode `brot.js`,
    /// or foreign Antigravity `"brot"` hook group (requires consent).
    pub force: bool,
}

/// Options for `brot skill uninstall`.
#[derive(Debug, Clone, Default)]
pub struct UninstallOptions {
    /// Specific harnesses requested (`empty` = all managed harnesses).
    pub harnesses: Vec<Harness>,
    /// Remove from repository workspace instead of user account directories.
    pub project: bool,
    /// Remove thin `SKILL.md` stubs only; leave hooks untouched.
    pub skill_only: bool,
    /// Preview planned removals without modifying anything.
    pub dry_run: bool,
}

#[derive(Debug, Clone)]
enum ExecutionSpec {
    Write {
        path: PathBuf,
        expected: ExpectedPrior,
        content: String,
        is_settings_json: bool,
    },
    Remove {
        path: PathBuf,
        expected: ExpectedPrior,
    },
}

/// One physical target inside an immutable [`SkillPlan`].
#[derive(Debug, Clone)]
pub struct PlannedTarget {
    /// Publicly renderable action summary (never holds private file contents).
    pub action: SkillAction,
    /// Exact error code (for `Conflict` or `Failed`) preserved for exit mapping.
    pub error_code: Option<ErrorCode>,
    /// Cause-specific hint attached only when applicable (`H13`).
    pub error_hint: Option<String>,
    execution: Option<ExecutionSpec>,
}

/// Immutable per-destination installation/removal plan (`H5`, `M5`).
///
/// Dry-run, consent prompts, and execution all consume this exact plan so
/// preview, approval, and mutation can never diverge.
#[derive(Debug, Clone)]
pub struct SkillPlan {
    /// `"install"` or `"uninstall"`.
    pub operation: &'static str,
    /// `"user"` or `"project"`.
    pub scope: &'static str,
    /// Deduplicated per-destination planned targets.
    pub targets: Vec<PlannedTarget>,
    /// Manual follow-up commands.
    pub next_steps: Vec<String>,
}

/// One path requiring user consent before executing [`SkillPlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentItem {
    /// Display path.
    pub path: String,
    /// Short description of the destructive change.
    pub detail: String,
}

impl SkillPlan {
    /// All planned targets requiring consent before mutation (`R8.1`, `H4`, `H5`).
    #[must_use]
    pub fn consent_items(&self) -> Vec<ConsentItem> {
        self.targets
            .iter()
            .filter(|t| t.action.requires_consent && t.execution.is_some())
            .map(|t| ConsentItem {
                path: t
                    .action
                    .path
                    .clone()
                    .unwrap_or_else(|| format!("{} {}", t.action.harness, t.action.target)),
                detail: t.action.detail.clone(),
            })
            .collect()
    }

    /// Whether executing this plan replaces a foreign file under `--force`.
    #[must_use]
    pub fn has_foreign_replacement(&self) -> bool {
        self.targets
            .iter()
            .any(|t| t.action.outcome == ActionOutcome::Replaced && t.execution.is_some())
    }

    /// Convert this plan directly into a `--dry-run` report without writing
    /// anything (`R8.6`, `M5`).
    #[must_use]
    pub fn into_dry_run_report(self) -> SkillMutationReport {
        let mut errors = Vec::new();
        let mut actions = Vec::with_capacity(self.targets.len());
        for t in self.targets {
            if let Some(code) = t.error_code {
                errors.push(build_target_error(&t.action, code, t.error_hint));
            }
            actions.push(t.action);
        }
        SkillMutationReport {
            operation: self.operation,
            scope: self.scope,
            dry_run: true,
            validation: "local-only",
            actions,
            next_steps: self.next_steps,
            errors,
            interrupted: None,
        }
    }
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
    /// Validation scope (`"local-only"` per R8.6).
    pub validation: &'static str,
    /// Deduplicated per-destination action results.
    pub actions: Vec<SkillAction>,
    /// Follow-up commands the user should run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub next_steps: Vec<String>,
    /// Preserved exact errors for exit/stderr classification (not serialized
    /// redundantly inside stdout JSON).
    #[serde(skip)]
    pub errors: Vec<BrotError>,
    /// Pending termination signal that halted execution (`H14`, R9.6).
    #[serde(skip)]
    pub interrupted: Option<ErrorCode>,
}

/// How the CLI front end should emit errors and choose the process exit status
/// (`H12`, `H13`, `H14`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExitDecision {
    /// Exit 0 after printing results to stdout.
    Success,
    /// Signal arrived; stop immediately and exit with signal status (`130`/`143`/`129`).
    Interrupted(ErrorCode),
    /// Single-target failure with zero committed mutations: do NOT print a
    /// success report on stdout; emit standard error envelope on stderr (`R7.1`, `R7.8`).
    SingleFailure(BrotError),
    /// Multi-target partial or multi-failure batch: print per-item results on
    /// stdout and exit 1 (`R6.3`).
    BatchFailure {
        /// Representative first error.
        error: BrotError,
        /// Exit code (`1` for partial/multi-item batch).
        status: u8,
    },
}

impl SkillMutationReport {
    /// Determine the exact R6.1 / R6.3 / R7.8 / R9.6 exit behavior (`H12`–`H14`).
    #[must_use]
    pub fn exit_decision(&self) -> ExitDecision {
        if let Some(sig) = self.interrupted {
            return ExitDecision::Interrupted(sig);
        }
        if self.errors.is_empty() {
            return ExitDecision::Success;
        }
        let any_succeeded = self.actions.iter().any(|a| {
            matches!(
                a.outcome,
                ActionOutcome::Installed
                    | ActionOutcome::Updated
                    | ActionOutcome::Replaced
                    | ActionOutcome::Removed
            )
        });
        if !any_succeeded {
            if self.errors.len() == 1 {
                return ExitDecision::SingleFailure(self.errors[0].clone());
            }
            let first_code = self.errors[0].code;
            let code = if self.errors.iter().all(|e| e.code == first_code) {
                first_code
            } else {
                // H12: mixed-code zero-success batches still route through the
                // standard stderr error envelope (empty stdout) with exit 1.
                ErrorCode::Io
            };
            let msg = self
                .errors
                .iter()
                .map(|e| format!("[{}] {}", e.code.as_str(), e.message))
                .collect::<Vec<_>>()
                .join("; ");
            let mut err = BrotError::new(code, msg);
            if let Some(hint) = self.errors.iter().find_map(|e| e.hint.clone()) {
                err = err.with_hint(hint);
            }
            return ExitDecision::SingleFailure(err);
        }
        ExitDecision::BatchFailure {
            error: self.errors[0].clone(),
            status: 1,
        }
    }
}

fn build_target_error(action: &SkillAction, code: ErrorCode, hint: Option<String>) -> BrotError {
    let mut err = BrotError::new(
        code,
        format!("{} {}: {}", action.harness, action.target, action.detail),
    );
    if let Some(h) = hint {
        err = err.with_hint(h);
    }
    err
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
        Harness::Borg1 => "Borg One",
        Harness::Other => "Other",
    }
}

/// Extract the value of `key:` inside closed YAML frontmatter (`---` ... `---`).
fn frontmatter_field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut found: Option<&'a str> = None;
    for line in lines {
        let trimmed = line.trim();
        if trimmed == "---" {
            return found;
        }
        if let Some(rest) = trimmed.strip_prefix(key) {
            found = Some(rest.trim().trim_matches('"').trim_matches('\''));
        }
    }
    None // unclosed frontmatter is never trusted (`H4`)
}

fn is_plugin_stub(text: &str) -> bool {
    KNOWN_PLUGIN_STUBS.contains(&text)
        || frontmatter_field(text, "brot-managed-by:") == Some("plugin")
}

/// Classify a `SKILL.md` file with strict CLI-vs-plugin ownership and exact
/// template matching (`C1`, `H4`).
#[must_use]
pub fn classify_skill_stub(state: &FileState) -> ItemStatus {
    match state {
        FileState::Missing => ItemStatus::Missing,
        FileState::Unreadable(_) => ItemStatus::Unreadable,
        FileState::Symlink { content, .. } => match content.as_deref() {
            Some(text) if is_plugin_stub(text) => ItemStatus::Plugin,
            Some(_) => ItemStatus::Foreign,
            None => ItemStatus::Unreadable,
        },
        FileState::File(text) => {
            if text == THIN_STUB_CLI_MD {
                ItemStatus::Current
            } else if KNOWN_CLI_STUBS.contains(&text.as_str()) {
                ItemStatus::Outdated
            } else if is_plugin_stub(text) {
                ItemStatus::Plugin
            } else {
                ItemStatus::Foreign
            }
        }
    }
}

/// Classify an OpenCode `brot.js` file (`H1` skill, `H4`).
#[must_use]
pub fn classify_opencode_plugin_file(state: &FileState) -> ItemStatus {
    match state {
        FileState::Missing => ItemStatus::Missing,
        FileState::Unreadable(_) => ItemStatus::Unreadable,
        FileState::Symlink { content, .. } => match content.as_deref() {
            Some(text) if matches!(opencode_plugin_match(text), SourceMatch::Declares) => {
                ItemStatus::Plugin
            }
            Some(_) => ItemStatus::Foreign,
            None => ItemStatus::Unreadable,
        },
        FileState::File(text) => {
            if text == OPENCODE_BROT_JS_CLI {
                ItemStatus::Current
            } else if KNOWN_CLI_OPENCODE_JS.contains(&text.as_str()) {
                ItemStatus::Outdated
            } else if text.starts_with(OPENCODE_MANAGED_PREFIX) {
                // Hand-edited CLI file: preserve as foreign (`H4`).
                ItemStatus::Foreign
            } else if matches!(opencode_plugin_match(text), SourceMatch::Declares) {
                // Manually copied plugin file without CLI header (`H1` skill).
                ItemStatus::Plugin
            } else {
                ItemStatus::Foreign
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Inspection (`brot skill status`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PluginCoverage {
    /// Raw plugin identifier reported by the harness registry (for native
    /// uninstall hints — `M8`).
    id: Option<String>,
    /// Human-readable description for status/skip details.
    display: String,
}

#[derive(Debug, Clone)]
enum ExternalHookBlocker {
    /// Confirmed brot hook declaration in another active config file (skip
    /// duplicate install cleanly — `NEW-L1`, `H10`, `H11`).
    Confirmed(String),
    /// Scanner could not verify existing hook files (refuse with `BROT503` — `NEW-L1`).
    Uncertain(String),
}

impl ExternalHookBlocker {
    fn message(&self) -> &str {
        match self {
            Self::Confirmed(m) | Self::Uncertain(m) => m,
        }
    }
}

struct HarnessInspection {
    status: HarnessSkillStatus,
    paths: HarnessTargetPaths,
    /// Plugin covering hooks for this harness (for OpenCode, ANY external
    /// OpenCode plugin covers hooks even though it does not cover the skill — `NEW-H1`).
    plugin_covers_hooks: Option<PluginCoverage>,
    /// Plugin covering the skill stub for this harness (`None` for OpenCode — `NEW-H1`).
    plugin_covers_skill: Option<PluginCoverage>,
    /// Typed external non-plugin hook blocker or uncertain scan (`NEW-L1`).
    external_hook_blocker: Option<ExternalHookBlocker>,
    /// Legacy OpenCode skill file (`~/.config/opencode/skills/brot/SKILL.md`)
    /// and its classified status (`NEW-M3`).
    opencode_legacy_skill: Option<(PathBuf, ItemStatus)>,
}

/// Inspect skill and hook installation status across harnesses.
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
        rows.push(inspect_harness(install_port, hook_port, harness, project).status);
    }
    SkillStatusReport {
        scope: if project { "project" } else { "user" },
        harnesses: rows,
    }
}

fn inspect_harness(
    install_port: &dyn SkillInstallPort,
    hook_port: &dyn HarnessConfigPort,
    harness: Harness,
    project: bool,
) -> HarnessInspection {
    let paths = install_port.harness_paths(harness, project);
    let hook_cfg = hook_port.hook_config(harness);

    let mut notes = Vec::new();
    let mut next_steps = Vec::new();

    let (plugin_covers_hooks, plugin_covers_skill) =
        detect_effective_plugin(harness, &paths, &hook_cfg, install_port, project);

    // Inspect OpenCode legacy skill location (`~/.config/opencode/skills/brot/SKILL.md`)
    // independently from `brot.js`, preserving unreadable/foreign states (`M2`, `NEW-M3`).
    let mut opencode_legacy_skill = None;
    let raw_skill_state = paths
        .skill_path
        .as_deref()
        .map(|p| install_port.read_file(p));
    let mut raw_skill = match &raw_skill_state {
        Some(st) => classify_skill_stub(st),
        None => ItemStatus::Unreadable,
    };
    let mut reported_skill_path = paths.skill_path.as_ref().map(|p| p.display().to_string());

    if harness == Harness::OpenCode
        && raw_skill == ItemStatus::Missing
        && let Some(legacy_path) = install_port.opencode_legacy_skill_path(project)
    {
        let legacy_status = classify_skill_stub(&install_port.read_file(&legacy_path));
        if legacy_status != ItemStatus::Missing {
            raw_skill = legacy_status;
            reported_skill_path = Some(legacy_path.display().to_string());
            opencode_legacy_skill = Some((legacy_path, legacy_status));
        }
    }

    // Check for non-plugin hooks elsewhere or uncertain scanner state (`H10`, `H11`, `M2`).
    let external_hook_blocker = detect_external_hook_blocker(
        harness,
        &paths,
        &hook_cfg,
        plugin_covers_hooks.is_some(),
        project,
    );

    let raw_hook = inspect_direct_hooks(harness, &paths, &hook_cfg, install_port, project);

    let skill_status = match (plugin_covers_skill.is_some(), raw_skill) {
        (true, ItemStatus::Current | ItemStatus::Outdated) => {
            if harness == Harness::ClaudeCode {
                notes.push(
                    "direct skill stub exists alongside the installed plugin; run 'brot skill uninstall --harness claude-code --skill-only' to remove the duplicate".to_owned(),
                );
                ItemStatus::Duplicate
            } else {
                notes.push(
                    "shared skill stub also exists alongside the installed plugin".to_owned(),
                );
                ItemStatus::Plugin
            }
        }
        (true, ItemStatus::Missing) => ItemStatus::Plugin,
        (_, other) => other,
    };

    let hook_status = match (&plugin_covers_hooks, raw_hook) {
        (Some(_), ItemStatus::Current | ItemStatus::Outdated) => {
            notes.push(format!(
                "direct hooks exist alongside the installed plugin; run 'brot skill uninstall --harness {}' to remove the duplicate",
                harness.as_str()
            ));
            ItemStatus::Duplicate
        }
        (Some(_), _) => ItemStatus::Plugin,
        (None, ItemStatus::Missing) if external_hook_blocker.is_some() => ItemStatus::Foreign,
        (None, other) => other,
    };

    if let Some(blocker) = &external_hook_blocker {
        notes.push(blocker.message().to_owned());
    }
    if let Some(disabled_path) = &hook_cfg.hooks_disabled {
        notes.push(format!("all hooks disabled in {disabled_path}"));
    }
    if let Some(trust) = hook_cfg.trust() {
        match (harness, trust) {
            (Harness::ClaudeCode, Trust::NotTrusted | Trust::PartlyTrusted) => {
                notes.push("Claude Code plugin is installed but disabled".to_owned());
                let pid = plugin_covers_hooks
                    .as_ref()
                    .and_then(|p| p.id.as_deref())
                    .unwrap_or("brot@bitrot-sanitation-skill");
                next_steps.push(format!("Claude Code: enable {pid}"));
            }
            (Harness::Codex, Trust::NotTrusted | Trust::PartlyTrusted) => {
                notes.push("Codex hooks are not fully trusted".to_owned());
                next_steps.push("Codex: open /hooks in Codex and trust the brot hooks".to_owned());
            }
            (Harness::Muse, Trust::NotTrusted | Trust::PartlyTrusted) => {
                notes.push("Muse plugin hooks are not approved".to_owned());
                let pid = bare_plugin_id(
                    plugin_covers_hooks
                        .as_ref()
                        .and_then(|p| p.id.as_deref())
                        .unwrap_or("brot"),
                );
                next_steps.push(format!("muse plugins approve {pid}"));
            }
            (Harness::OpenCode, Trust::NotTrusted | Trust::PartlyTrusted) => {
                notes.push(
                    "OpenCode plugin is disabled in opencode.json / opencode.jsonc".to_owned(),
                );
            }
            (Harness::Antigravity, Trust::NotTrusted | Trust::PartlyTrusted) => {
                notes.push("Antigravity brot hooks are disabled".to_owned());
            }
            (Harness::Borg1, Trust::NotTrusted | Trust::PartlyTrusted) => {
                notes.push("Borg One project hooks require repository trust".to_owned());
                next_steps.push("Borg One: trust this repository (borg1 trust allow)".to_owned());
            }
            _ => {}
        }
    }
    if hook_status == ItemStatus::ManualPluginRequired {
        if harness == Harness::Muse {
            notes.push(
                "Muse hooks require a native verified plugin (managed_hooks_path is not edited)"
                    .to_owned(),
            );
            next_steps.extend(muse_plugin_install_steps());
        } else if harness == Harness::Borg1 {
            notes.push(
                "Borg One hooks live in ~/.borg1/config.toml (TOML config is not edited automatically)"
                    .to_owned(),
            );
            next_steps.extend(borg1_manual_hook_steps());
        }
    }

    let channel = match (
        plugin_covers_hooks.is_some()
            || plugin_covers_skill.is_some()
            || skill_status == ItemStatus::Plugin,
        matches!(skill_status, ItemStatus::Current | ItemStatus::Outdated)
            || matches!(hook_status, ItemStatus::Current | ItemStatus::Outdated),
        skill_status == ItemStatus::Duplicate || hook_status == ItemStatus::Duplicate,
    ) {
        (_, _, true) | (true, true, _) => InstallChannel::Mixed,
        (true, false, false) => InstallChannel::Plugin,
        (false, true, false) => InstallChannel::Direct,
        (false, false, false) => InstallChannel::None,
    };

    let plugin_source_display = plugin_covers_hooks
        .as_ref()
        .or(plugin_covers_skill.as_ref())
        .map(|p| p.display.clone());

    let status = HarnessSkillStatus {
        harness: harness.as_str(),
        display_name: harness_display_name(harness),
        detected: paths.detected || plugin_covers_hooks.is_some() || plugin_covers_skill.is_some(),
        channel,
        skill_status,
        skill_path: reported_skill_path,
        hook_status,
        hook_path: paths.hook_path.as_ref().map(|p| p.display().to_string()),
        plugin_source: plugin_source_display,
        notes,
        next_steps,
    };

    HarnessInspection {
        status,
        paths,
        plugin_covers_hooks,
        plugin_covers_skill,
        external_hook_blocker,
        opencode_legacy_skill,
    }
}

/// Resolve effective plugin coverage separately for hooks and skill (`NEW-H1`,
/// `NEW-H2`, `H10`, `M7`, `M8`). Uses explicit [`SourceScope`] and raw OS paths
/// (`effective_path()`), never string path-prefix heuristics.
fn detect_effective_plugin(
    harness: Harness,
    paths: &HarnessTargetPaths,
    hook_cfg: &HookConfig,
    install_port: &dyn SkillInstallPort,
    project: bool,
) -> (Option<PluginCoverage>, Option<PluginCoverage>) {
    match harness {
        Harness::OpenCode => {
            if project {
                return (None, None);
            }
            for src in &hook_cfg.sources {
                if src.scope != SourceScope::User {
                    continue;
                }
                let src_path = src.effective_path();
                let is_direct_target = paths.hook_path.as_deref() == Some(src_path);
                if !is_direct_target
                    || classify_opencode_plugin_file(&install_port.read_file(src_path))
                        == ItemStatus::Plugin
                {
                    let display = match (&src.plugin, &src.version) {
                        (Some(name), Some(ver)) => format!("{name}@{ver} ({})", src.path),
                        (Some(name), None) => format!("{name} ({})", src.path),
                        (None, _) => src.path.clone(),
                    };
                    // OpenCode JS plugins cover hooks ONLY, never the skill (`NEW-H1`, `M2`).
                    return (
                        Some(PluginCoverage {
                            id: src.plugin.clone(),
                            display,
                        }),
                        None,
                    );
                }
            }
            (None, None)
        }
        Harness::ClaudeCode | Harness::Codex | Harness::Muse | Harness::Antigravity => {
            // Explicit SourceScope (`NEW-H2`, `H10`):
            // - User scope: only SourceScope::User plugins cover user-wide setup
            //   (running from `$HOME` never hides user plugins, and a workspace
            //   Antigravity plugin never suppresses user-wide setup).
            // - Project scope: BOTH SourceScope::User and SourceScope::Workspace
            //   plugins cover the project.
            let found = hook_cfg
                .sources
                .iter()
                .find(|src| src.plugin.is_some() && (project || src.scope == SourceScope::User))
                .map(|src| {
                    let display = match (&src.plugin, &src.version) {
                        (Some(name), Some(ver)) => format!("{name}@{ver} ({})", src.path),
                        (Some(name), None) => format!("{name} ({})", src.path),
                        (None, _) => src.path.clone(),
                    };
                    PluginCoverage {
                        id: src.plugin.clone(),
                        display,
                    }
                });
            (found.clone(), found)
        }
        Harness::Borg1 | Harness::Other => (None, None),
    }
}

/// Detect existing non-plugin declarations outside the target hook path (such
/// as Codex inline `config.toml` hooks or cross-scope `hooks.json`) or an
/// ambiguous/incomplete scanner state (`H10`, `H11`, `M2`, `M7`, `NEW-L1`).
fn detect_external_hook_blocker(
    harness: Harness,
    paths: &HarnessTargetPaths,
    hook_cfg: &HookConfig,
    has_hook_plugin: bool,
    project: bool,
) -> Option<ExternalHookBlocker> {
    if has_hook_plugin || matches!(harness, Harness::Muse | Harness::Borg1) {
        return None;
    }
    if hook_cfg.declaration == Declaration::Unknown {
        let why = hook_cfg
            .reason
            .as_deref()
            .unwrap_or("existing hook configuration could not be verified");
        return Some(ExternalHookBlocker::Uncertain(format!(
            "existing hook configuration could not be verified ({why}); refusing to risk duplicates"
        )));
    }
    if hook_cfg.declaration == Declaration::Declared {
        for src in &hook_cfg.sources {
            // In user scope, a workspace-scoped Antigravity plugin does not
            // suppress user-wide setup (`H10`).
            if !project
                && harness == Harness::Antigravity
                && src.plugin.is_some()
                && src.scope == SourceScope::Workspace
            {
                continue;
            }
            if paths.hook_path.as_deref() != Some(src.effective_path()) {
                return Some(ExternalHookBlocker::Confirmed(format!(
                    "brot hooks are already declared in {}; skipping duplicate install",
                    src.path
                )));
            }
        }
    }
    None
}

fn inspect_direct_hooks(
    harness: Harness,
    paths: &HarnessTargetPaths,
    hook_cfg: &HookConfig,
    install_port: &dyn SkillInstallPort,
    project: bool,
) -> ItemStatus {
    match harness {
        Harness::Muse => ItemStatus::ManualPluginRequired,
        Harness::Borg1 => match hook_cfg.declaration {
            Declaration::Declared => ItemStatus::Current,
            Declaration::Unknown => ItemStatus::Unreadable,
            Declaration::NotDeclared => ItemStatus::ManualPluginRequired,
        },
        Harness::OpenCode if project => ItemStatus::Unsupported,
        Harness::OpenCode => match paths.hook_path.as_deref() {
            Some(p) => classify_opencode_plugin_file(&install_port.read_file(p)),
            None => ItemStatus::Unsupported,
        },
        Harness::ClaudeCode | Harness::Codex => match paths.hook_path.as_deref() {
            Some(p) => match install_port.read_file(p) {
                FileState::Missing => ItemStatus::Missing,
                FileState::Unreadable(_) => ItemStatus::Unreadable,
                FileState::Symlink { .. } => ItemStatus::Foreign,
                FileState::File(text) => match classify_settings_hooks(harness, &text) {
                    JsonHookState::Missing => ItemStatus::Missing,
                    JsonHookState::Current => ItemStatus::Current,
                    JsonHookState::Outdated => ItemStatus::Outdated,
                    JsonHookState::Conflict(_) => ItemStatus::Foreign,
                    JsonHookState::Invalid(_) => ItemStatus::Unreadable,
                },
            },
            None => ItemStatus::Unsupported,
        },
        Harness::Antigravity => match paths.hook_path.as_deref() {
            Some(p) => match install_port.read_file(p) {
                FileState::Missing => ItemStatus::Missing,
                FileState::Unreadable(_) => ItemStatus::Unreadable,
                FileState::Symlink { .. } => ItemStatus::Foreign,
                FileState::File(text) => match classify_antigravity_hooks(&text) {
                    JsonHookState::Missing => ItemStatus::Missing,
                    JsonHookState::Current => ItemStatus::Current,
                    JsonHookState::Outdated => ItemStatus::Outdated,
                    JsonHookState::Conflict(_) => ItemStatus::Foreign,
                    JsonHookState::Invalid(_) => ItemStatus::Unreadable,
                },
            },
            None => ItemStatus::Unsupported,
        },
        Harness::Other => ItemStatus::Unsupported,
    }
}

// ---------------------------------------------------------------------------
// Immutable Plan Construction (`plan_install`, `plan_uninstall`)
// ---------------------------------------------------------------------------

/// Build one immutable per-destination plan for `brot skill install` (`H5`).
#[must_use]
pub fn plan_install(
    install_port: &dyn SkillInstallPort,
    hook_port: &dyn HarnessConfigPort,
    opts: &InstallOptions,
) -> SkillPlan {
    let targets_list = resolve_install_targets(install_port, &opts.harnesses, opts.project);
    let scope = if opts.project { "project" } else { "user" };
    let mut next_steps = Vec::new();

    if targets_list.is_empty() {
        let target = match install_port.shared_skill_path(opts.project) {
            Some(shared) => {
                plan_skill_file_install(install_port, vec!["shared"], &shared, opts.force)
            }
            None => error_target(
                vec!["shared"],
                "skill",
                None,
                ErrorCode::Io,
                "cannot resolve skill directory (HOME is not set)".to_owned(),
                None,
            ),
        };
        return SkillPlan {
            operation: "install",
            scope,
            targets: vec![target],
            next_steps,
        };
    }

    // Step 1: Inspect every targeted harness.
    let inspections: Vec<(Harness, HarnessInspection)> = targets_list
        .into_iter()
        .map(|h| (h, inspect_harness(install_port, hook_port, h, opts.project)))
        .collect();

    // Step 2: Plan hooks per harness first, separating hook plugin coverage
    // from skill plugin coverage (`NEW-H1`, `H13`).
    let mut hook_targets: Vec<PlannedTarget> = Vec::new();
    let mut harness_hook_failed: BTreeSet<&'static str> = BTreeSet::new();
    // Deduplicate physical skill destinations across harnesses (`H7`, `H13`).
    let mut skill_consumers: BTreeMap<PathBuf, Vec<&'static str>> = BTreeMap::new();
    let mut extra_skill_targets: Vec<PlannedTarget> = Vec::new();

    for (harness, insp) in &inspections {
        let slug = harness.as_str();
        // Marketplace plugin covers BOTH skill and hooks (Claude/Codex/Muse/Antigravity).
        if let Some(plugin) = &insp.plugin_covers_skill {
            extra_skill_targets.push(skipped_target(
                vec![slug],
                "skill",
                insp.paths.skill_path.as_deref(),
                format!("already managed by plugin ({})", plugin.display),
            ));
            if !opts.skill_only {
                let hook_plugin = insp.plugin_covers_hooks.as_ref().unwrap_or(plugin);
                hook_targets.push(skipped_target(
                    vec![slug],
                    "hooks",
                    insp.paths.hook_path.as_deref(),
                    format!("already managed by plugin ({})", hook_plugin.display),
                ));
            }
            for step in &insp.status.next_steps {
                push_unique(&mut next_steps, step.clone());
            }
            continue;
        }

        // Plan hooks for this harness (`NEW-H1`: external OpenCode plugin skips
        // hook write while still allowing independent skill planning).
        if opts.skill_only {
            hook_targets.push(skipped_target(
                vec![slug],
                "hooks",
                insp.paths.hook_path.as_deref(),
                "skipped (--skill-only)".to_owned(),
            ));
        } else if let Some(hook_plugin) = &insp.plugin_covers_hooks {
            hook_targets.push(skipped_target(
                vec![slug],
                "hooks",
                insp.paths.hook_path.as_deref(),
                format!(
                    "already managed by external plugin ({})",
                    hook_plugin.display
                ),
            ));
            for step in &insp.status.next_steps {
                push_unique(&mut next_steps, step.clone());
            }
        } else {
            let ht = plan_harness_hook_install(install_port, *harness, insp, opts, &mut next_steps);
            if matches!(
                ht.action.outcome,
                ActionOutcome::Conflict | ActionOutcome::Failed
            ) {
                harness_hook_failed.insert(slug);
            }
            hook_targets.push(ht);
        }

        // Queue skill target (`NEW-M3`: OpenCode legacy skill suppresses shared
        // install ONLY when verified readable/current/plugin, never when broken!).
        if *harness == Harness::OpenCode
            && let Some((legacy, legacy_status)) = &insp.opencode_legacy_skill
        {
            match legacy_status {
                ItemStatus::Current | ItemStatus::Plugin => {
                    extra_skill_targets.push(skipped_target(
                        vec![slug],
                        "skill",
                        Some(legacy.as_path()),
                        "already installed in OpenCode legacy skill directory".to_owned(),
                    ));
                    continue;
                }
                ItemStatus::Unreadable => {
                    extra_skill_targets.push(error_target(
                        vec![slug],
                        "skill",
                        Some(legacy.as_path()),
                        ErrorCode::Io,
                        "OpenCode legacy skill path is unreadable or a broken symlink".to_owned(),
                        Some("remove or repair ~/.config/opencode/skills/brot/SKILL.md".to_owned()),
                    ));
                    continue;
                }
                _ => {
                    extra_skill_targets.push(plan_skill_file_install(
                        install_port,
                        vec![slug],
                        legacy,
                        opts.force,
                    ));
                    continue;
                }
            }
        }

        if let Some(skill_path) = &insp.paths.skill_path {
            skill_consumers
                .entry(skill_path.clone())
                .or_default()
                .push(slug);
        } else {
            extra_skill_targets.push(error_target(
                vec![slug],
                "skill",
                None,
                ErrorCode::Io,
                "cannot resolve skill directory".to_owned(),
                None,
            ));
        }
    }

    // Step 3: Build deduplicated skill targets & track any harness whose skill
    // target failed/conflicted so preflight is symmetric (`H13`).
    let mut planned_skills: Vec<PlannedTarget> = Vec::new();
    let mut harness_skill_failed: BTreeSet<&'static str> = BTreeSet::new();

    for t in &extra_skill_targets {
        if matches!(
            t.action.outcome,
            ActionOutcome::Conflict | ActionOutcome::Failed
        ) {
            for h in &t.action.harnesses {
                harness_skill_failed.insert(*h);
            }
        }
    }

    for (path, consumers) in skill_consumers {
        let all_hooks_failed =
            !consumers.is_empty() && consumers.iter().all(|h| harness_hook_failed.contains(h));
        if all_hooks_failed {
            planned_skills.push(skipped_target(
                consumers,
                "skill",
                Some(&path),
                "skipped because hooks target has a conflict or error".to_owned(),
            ));
        } else {
            let st = plan_skill_file_install(install_port, consumers, &path, opts.force);
            if matches!(
                st.action.outcome,
                ActionOutcome::Conflict | ActionOutcome::Failed
            ) {
                for h in &st.action.harnesses {
                    harness_skill_failed.insert(*h);
                }
            }
            planned_skills.push(st);
        }
    }

    // H13 symmetric preflight: if a harness's skill target failed/conflicted,
    // suppress mutating its hooks target so it is never left half-installed.
    let final_hooks: Vec<PlannedTarget> = hook_targets
        .into_iter()
        .map(|ht| {
            if ht.execution.is_some() && harness_skill_failed.contains(ht.action.harness) {
                skipped_target(
                    ht.action.harnesses,
                    ht.action.target,
                    ht.action.path.as_deref().map(Path::new),
                    "skipped because skill target has a conflict or error".to_owned(),
                )
            } else {
                ht
            }
        })
        .collect();

    let mut planned = planned_skills;
    planned.extend(extra_skill_targets);
    planned.extend(final_hooks);

    SkillPlan {
        operation: "install",
        scope,
        targets: planned,
        next_steps,
    }
}

/// Build one immutable per-destination plan for `brot skill uninstall` (`H4`, `H5`, `H7`, `H13`).
#[must_use]
pub fn plan_uninstall(
    install_port: &dyn SkillInstallPort,
    hook_port: &dyn HarnessConfigPort,
    opts: &UninstallOptions,
) -> SkillPlan {
    let selected = selected_harnesses(&opts.harnesses);
    let filtered = !opts.harnesses.is_empty();
    let scope = if opts.project { "project" } else { "user" };
    let mut next_steps = Vec::new();

    // Inspect ALL managed harnesses so filtered uninstall knows whether
    // unselected harnesses share a skill stub (`H7`).
    let all_inspections: Vec<(Harness, HarnessInspection)> = MANAGED_HARNESSES
        .iter()
        .copied()
        .map(|h| (h, inspect_harness(install_port, hook_port, h, opts.project)))
        .collect();

    let mut skill_consumers: BTreeMap<PathBuf, Vec<&'static str>> = BTreeMap::new();
    let mut extra_skill_targets: Vec<PlannedTarget> = Vec::new();
    let mut hook_targets: Vec<PlannedTarget> = Vec::new();
    let mut harness_hook_failed: BTreeSet<&'static str> = BTreeSet::new();

    for harness in &selected {
        let Some((_, insp)) = all_inspections.iter().find(|(h, _)| h == harness) else {
            continue;
        };
        let slug = harness.as_str();

        if let Some(plugin) = insp
            .plugin_covers_hooks
            .as_ref()
            .or(insp.plugin_covers_skill.as_ref())
        {
            push_unique(
                &mut next_steps,
                native_plugin_uninstall_hint(*harness, plugin.id.as_deref(), &plugin.display),
            );
        }

        // Skill target.
        if let Some(skill_path) = &insp.paths.skill_path {
            skill_consumers
                .entry(skill_path.clone())
                .or_default()
                .push(slug);
        } else {
            extra_skill_targets.push(error_target(
                vec![slug],
                "skill",
                None,
                ErrorCode::Io,
                "cannot resolve skill directory".to_owned(),
                None,
            ));
        }

        // Hook target.
        if opts.skill_only {
            hook_targets.push(skipped_target(
                vec![slug],
                "hooks",
                insp.paths.hook_path.as_deref(),
                "skipped (--skill-only)".to_owned(),
            ));
        } else {
            let ht = plan_harness_hook_uninstall(install_port, *harness, insp, opts.project);
            if matches!(
                ht.action.outcome,
                ActionOutcome::Conflict | ActionOutcome::Failed
            ) {
                harness_hook_failed.insert(slug);
            }
            hook_targets.push(ht);
        }
    }

    let mut planned_skills: Vec<PlannedTarget> = Vec::new();
    let mut harness_skill_failed: BTreeSet<&'static str> = BTreeSet::new();

    for t in &extra_skill_targets {
        if matches!(
            t.action.outcome,
            ActionOutcome::Conflict | ActionOutcome::Failed
        ) {
            for h in &t.action.harnesses {
                harness_skill_failed.insert(*h);
            }
        }
    }

    let shared_path = install_port.shared_skill_path(opts.project);

    for (path, consumers) in skill_consumers {
        // H13 symmetric preflight on uninstall: if every consumer of this skill
        // path failed its hooks preflight, do not delete the skill either.
        let all_hooks_failed =
            !consumers.is_empty() && consumers.iter().all(|h| harness_hook_failed.contains(h));
        if all_hooks_failed {
            planned_skills.push(skipped_target(
                consumers,
                "skill",
                Some(&path),
                "skipped because hooks target has a conflict or error".to_owned(),
            ));
            continue;
        }

        // H7: On a filtered uninstall of an existing CLI-managed shared stub,
        // keep it whenever any unselected sharing harness relies on it OR when
        // ownership is ambiguous (none of the selected harnesses have detected
        // dirs/hooks while other unselected harnesses share this path).
        let existing_stub_managed = matches!(
            classify_skill_stub(&install_port.read_file(&path)),
            ItemStatus::Current | ItemStatus::Outdated
        );
        if filtered && existing_stub_managed {
            let unselected_sharing: Vec<&(Harness, HarnessInspection)> = all_inspections
                .iter()
                .filter(|(h, insp)| {
                    !selected.contains(h)
                        && insp.paths.skill_path.as_deref() == Some(path.as_path())
                })
                .collect();
            if !unselected_sharing.is_empty() {
                let remaining: Vec<&'static str> = unselected_sharing
                    .iter()
                    .filter(|(h, insp)| harness_relies_on_shared_skill(*h, insp))
                    .map(|(h, _)| h.as_str())
                    .collect();
                if !remaining.is_empty() {
                    planned_skills.push(skipped_target(
                        consumers,
                        "skill",
                        Some(&path),
                        format!(
                            "kept because shared skill is still used by: {} (omit --harness to uninstall all)",
                            remaining.join(", ")
                        ),
                    ));
                    continue;
                }
                let is_shared_stub = shared_path.as_deref() == Some(path.as_path());
                let selected_has_evidence = selected.iter().any(|h| {
                    all_inspections
                        .iter()
                        .find(|(ih, _)| ih == h)
                        .is_some_and(|(_, insp)| harness_relies_on_shared_skill(*h, insp))
                });
                if is_shared_stub && !selected_has_evidence {
                    planned_skills.push(skipped_target(
                        consumers,
                        "skill",
                        Some(&path),
                        "kept because shared skill ownership is ambiguous (none of the selected harness(es) are detected; omit --harness to remove the shared stub)".to_owned(),
                    ));
                    continue;
                }
            }
        }
        let st = plan_skill_file_uninstall(install_port, consumers, &path);
        if matches!(
            st.action.outcome,
            ActionOutcome::Conflict | ActionOutcome::Failed
        ) {
            for h in &st.action.harnesses {
                harness_skill_failed.insert(*h);
            }
        }
        planned_skills.push(st);
    }

    // H13 symmetric preflight on uninstall: suppress hook mutations when the
    // harness's skill target failed/conflicted.
    let final_hooks: Vec<PlannedTarget> = hook_targets
        .into_iter()
        .map(|ht| {
            if ht.execution.is_some() && harness_skill_failed.contains(ht.action.harness) {
                skipped_target(
                    ht.action.harnesses,
                    ht.action.target,
                    ht.action.path.as_deref().map(Path::new),
                    "skipped because skill target has a conflict or error".to_owned(),
                )
            } else {
                ht
            }
        })
        .collect();

    let mut planned = planned_skills;
    planned.extend(extra_skill_targets);
    planned.extend(final_hooks);

    SkillPlan {
        operation: "uninstall",
        scope,
        targets: planned,
        next_steps,
    }
}

/// Whether a harness has concrete evidence (detected directory or hooks) of
/// relying on the shared `SKILL.md` (`H7`).
fn harness_relies_on_shared_skill(harness: Harness, insp: &HarnessInspection) -> bool {
    if insp.plugin_covers_skill.is_some() {
        return false;
    }
    let _ = harness;
    insp.status.detected
        || matches!(
            insp.status.hook_status,
            ItemStatus::Current | ItemStatus::Outdated | ItemStatus::Plugin
        )
}

fn plan_skill_file_install(
    install_port: &dyn SkillInstallPort,
    harnesses: Vec<&'static str>,
    path: &Path,
    force: bool,
) -> PlannedTarget {
    let state = install_port.read_file(path);
    match &state {
        FileState::Symlink { via_parent, .. } => {
            if classify_skill_stub(&state) == ItemStatus::Plugin {
                return skipped_target(
                    harnesses,
                    "skill",
                    Some(path),
                    "managed via external plugin symlink (never modified by CLI)".to_owned(),
                );
            }
            let why = if *via_parent {
                "skill directory is a symlink; refusing to write through a symlink"
            } else {
                "SKILL.md is a symlink; refusing to overwrite a symlink"
            };
            conflict_target(harnesses, "skill", Some(path), why.to_owned(), None)
        }
        FileState::Unreadable(msg) => error_target(
            harnesses,
            "skill",
            Some(path),
            ErrorCode::Io,
            msg.clone(),
            None,
        ),
        FileState::Missing => PlannedTarget {
            action: SkillAction {
                harness: harnesses[0],
                harnesses,
                target: "skill",
                path: Some(path.display().to_string()),
                outcome: ActionOutcome::Installed,
                detail: format!("thin skill stub (v{STUB_VERSION})"),
                error_code: None,
                requires_consent: false,
            },
            error_code: None,
            error_hint: None,
            execution: Some(ExecutionSpec::Write {
                path: path.to_path_buf(),
                expected: ExpectedPrior::Missing,
                content: THIN_STUB_CLI_MD.to_owned(),
                is_settings_json: false,
            }),
        },
        FileState::File(existing) => match classify_skill_stub(&state) {
            ItemStatus::Current => unchanged_target(
                harnesses,
                "skill",
                Some(path),
                format!("thin skill stub (v{STUB_VERSION}) is already up to date"),
            ),
            ItemStatus::Outdated => PlannedTarget {
                action: SkillAction {
                    harness: harnesses[0],
                    harnesses,
                    target: "skill",
                    path: Some(path.display().to_string()),
                    outcome: ActionOutcome::Updated,
                    detail: format!("update brot skill stub to v{STUB_VERSION}"),
                    error_code: None,
                    requires_consent: false,
                },
                error_code: None,
                error_hint: None,
                execution: Some(ExecutionSpec::Write {
                    path: path.to_path_buf(),
                    expected: ExpectedPrior::ExactContent(existing.clone()),
                    content: THIN_STUB_CLI_MD.to_owned(),
                    is_settings_json: false,
                }),
            },
            ItemStatus::Plugin => skipped_target(
                harnesses,
                "skill",
                Some(path),
                "existing SKILL.md is plugin-owned (leaving untouched)".to_owned(),
            ),
            ItemStatus::Foreign => {
                if !force {
                    return conflict_target(
                        harnesses,
                        "skill",
                        Some(path),
                        "existing SKILL.md is foreign or hand-edited; pass --force to replace"
                            .to_owned(),
                        Some(
                            "pass --force --yes to replace a foreign or hand-edited file"
                                .to_owned(),
                        ),
                    );
                }
                PlannedTarget {
                    action: SkillAction {
                        harness: harnesses[0],
                        harnesses,
                        target: "skill",
                        path: Some(path.display().to_string()),
                        outcome: ActionOutcome::Replaced,
                        detail: format!("replace foreign SKILL.md with brot stub v{STUB_VERSION}"),
                        error_code: None,
                        requires_consent: true,
                    },
                    error_code: None,
                    error_hint: None,
                    execution: Some(ExecutionSpec::Write {
                        path: path.to_path_buf(),
                        expected: ExpectedPrior::ExactContent(existing.clone()),
                        content: THIN_STUB_CLI_MD.to_owned(),
                        is_settings_json: false,
                    }),
                }
            }
            _ => error_target(
                harnesses,
                "skill",
                Some(path),
                ErrorCode::Io,
                "skill path is unreadable".to_owned(),
                None,
            ),
        },
    }
}

fn plan_skill_file_uninstall(
    install_port: &dyn SkillInstallPort,
    harnesses: Vec<&'static str>,
    path: &Path,
) -> PlannedTarget {
    let state = install_port.read_file(path);
    match &state {
        FileState::Missing => unchanged_target(
            harnesses,
            "skill",
            Some(path),
            "no direct brot skill stub installed".to_owned(),
        ),
        FileState::Symlink { .. } => skipped_target(
            harnesses,
            "skill",
            Some(path),
            "left untouched (symlinked / externally managed)".to_owned(),
        ),
        FileState::Unreadable(msg) => error_target(
            harnesses,
            "skill",
            Some(path),
            ErrorCode::Io,
            msg.clone(),
            None,
        ),
        FileState::File(existing) => match classify_skill_stub(&state) {
            ItemStatus::Current | ItemStatus::Outdated => PlannedTarget {
                action: SkillAction {
                    harness: harnesses[0],
                    harnesses,
                    target: "skill",
                    path: Some(path.display().to_string()),
                    outcome: ActionOutcome::Removed,
                    detail: "remove CLI-installed brot skill stub".to_owned(),
                    error_code: None,
                    requires_consent: true,
                },
                error_code: None,
                error_hint: None,
                execution: Some(ExecutionSpec::Remove {
                    path: path.to_path_buf(),
                    expected: ExpectedPrior::ExactContent(existing.clone()),
                }),
            },
            ItemStatus::Plugin => skipped_target(
                harnesses,
                "skill",
                Some(path),
                "left untouched (plugin-owned SKILL.md)".to_owned(),
            ),
            ItemStatus::Foreign => skipped_target(
                harnesses,
                "skill",
                Some(path),
                "left untouched (foreign or hand-edited SKILL.md)".to_owned(),
            ),
            _ => error_target(
                harnesses,
                "skill",
                Some(path),
                ErrorCode::Io,
                "skill path is unreadable".to_owned(),
                None,
            ),
        },
    }
}

fn plan_harness_hook_install(
    install_port: &dyn SkillInstallPort,
    harness: Harness,
    insp: &HarnessInspection,
    opts: &InstallOptions,
    next_steps: &mut Vec<String>,
) -> PlannedTarget {
    let slug = harness.as_str();
    if harness == Harness::OpenCode && opts.project {
        return skipped_target(
            vec![slug],
            "hooks",
            None,
            "OpenCode plugin files are user-scoped (~/.config/opencode/plugins/); run without --project".to_owned(),
        );
    }
    if let Some(path) = insp.paths.hook_path.as_deref()
        && let FileState::Unreadable(msg) = install_port.read_file(path)
    {
        return error_target(vec![slug], "hooks", Some(path), ErrorCode::Io, msg, None);
    }
    if let Some(blocker) = &insp.external_hook_blocker {
        return match blocker {
            ExternalHookBlocker::Uncertain(msg) => conflict_target(
                vec![slug],
                "hooks",
                insp.paths.hook_path.as_deref(),
                msg.clone(),
                Some("run 'brot doctor' to inspect existing hook files".to_owned()),
            ),
            ExternalHookBlocker::Confirmed(msg) => skipped_target(
                vec![slug],
                "hooks",
                insp.paths.hook_path.as_deref(),
                msg.clone(),
            ),
        };
    }

    match harness {
        Harness::Muse => {
            for step in muse_plugin_install_steps() {
                push_unique(next_steps, step);
            }
            PlannedTarget {
                action: SkillAction {
                    harness: slug,
                    harnesses: vec![slug],
                    target: "hooks",
                    path: None,
                    outcome: ActionOutcome::ManualRequired,
                    detail: "Muse requires a native verified plugin for hooks (managed_hooks_path is not edited)".to_owned(),
                    error_code: None,
                    requires_consent: false,
                },
                error_code: None,
                error_hint: None,
                execution: None,
            }
        }
        Harness::Borg1 => {
            if insp.status.hook_status == ItemStatus::Current {
                return unchanged_target(
                    vec![slug],
                    "hooks",
                    None,
                    "Borg One hooks are already declared in config.toml".to_owned(),
                );
            }
            for step in borg1_manual_hook_steps() {
                push_unique(next_steps, step);
            }
            PlannedTarget {
                action: SkillAction {
                    harness: slug,
                    harnesses: vec![slug],
                    target: "hooks",
                    path: None,
                    outcome: ActionOutcome::ManualRequired,
                    detail: "Borg One hooks live in config.toml (TOML config is not edited automatically)".to_owned(),
                    error_code: None,
                    requires_consent: false,
                },
                error_code: None,
                error_hint: None,
                execution: None,
            }
        }
        Harness::OpenCode => {
            let Some(path) = insp.paths.hook_path.as_deref() else {
                return error_target(
                    vec![slug],
                    "hooks",
                    None,
                    ErrorCode::Io,
                    "cannot resolve OpenCode plugin directory".to_owned(),
                    None,
                );
            };
            plan_opencode_hook_install(install_port, slug, path, opts.force)
        }
        Harness::ClaudeCode | Harness::Codex | Harness::Antigravity => {
            let Some(path) = insp.paths.hook_path.as_deref() else {
                return error_target(
                    vec![slug],
                    "hooks",
                    None,
                    ErrorCode::Io,
                    "cannot resolve hook configuration path".to_owned(),
                    None,
                );
            };
            let target = plan_json_hook_install(install_port, harness, path, opts.force);
            if harness == Harness::Codex
                && matches!(
                    target.action.outcome,
                    ActionOutcome::Installed | ActionOutcome::Updated | ActionOutcome::Replaced
                )
            {
                push_unique(
                    next_steps,
                    "Codex: open /hooks in Codex and trust the brot hooks".to_owned(),
                );
            }
            target
        }
        Harness::Other => {
            skipped_target(vec![slug], "hooks", None, "unsupported harness".to_owned())
        }
    }
}

fn plan_opencode_hook_install(
    install_port: &dyn SkillInstallPort,
    slug: &'static str,
    path: &Path,
    force: bool,
) -> PlannedTarget {
    let state = install_port.read_file(path);
    match &state {
        FileState::Symlink { .. } => {
            if classify_opencode_plugin_file(&state) == ItemStatus::Plugin {
                return skipped_target(
                    vec![slug],
                    "hooks",
                    Some(path),
                    "already installed via external symlink".to_owned(),
                );
            }
            conflict_target(
                vec![slug],
                "hooks",
                Some(path),
                "OpenCode brot.js path is a symlink; refusing to write through a symlink"
                    .to_owned(),
                None,
            )
        }
        FileState::Unreadable(msg) => error_target(
            vec![slug],
            "hooks",
            Some(path),
            ErrorCode::Io,
            msg.clone(),
            None,
        ),
        FileState::Missing => PlannedTarget {
            action: SkillAction {
                harness: slug,
                harnesses: vec![slug],
                target: "hooks",
                path: Some(path.display().to_string()),
                outcome: ActionOutcome::Installed,
                detail: "write managed OpenCode brot.js plugin".to_owned(),
                error_code: None,
                requires_consent: false,
            },
            error_code: None,
            error_hint: None,
            execution: Some(ExecutionSpec::Write {
                path: path.to_path_buf(),
                expected: ExpectedPrior::Missing,
                content: OPENCODE_BROT_JS_CLI.to_owned(),
                is_settings_json: false,
            }),
        },
        FileState::File(existing) => match classify_opencode_plugin_file(&state) {
            ItemStatus::Current => unchanged_target(
                vec![slug],
                "hooks",
                Some(path),
                "OpenCode brot.js plugin is already up to date".to_owned(),
            ),
            ItemStatus::Plugin => skipped_target(
                vec![slug],
                "hooks",
                Some(path),
                "already installed externally (unmanaged brot.js)".to_owned(),
            ),
            ItemStatus::Outdated => PlannedTarget {
                action: SkillAction {
                    harness: slug,
                    harnesses: vec![slug],
                    target: "hooks",
                    path: Some(path.display().to_string()),
                    outcome: ActionOutcome::Updated,
                    detail: "update managed OpenCode brot.js plugin".to_owned(),
                    error_code: None,
                    requires_consent: false,
                },
                error_code: None,
                error_hint: None,
                execution: Some(ExecutionSpec::Write {
                    path: path.to_path_buf(),
                    expected: ExpectedPrior::ExactContent(existing.clone()),
                    content: OPENCODE_BROT_JS_CLI.to_owned(),
                    is_settings_json: false,
                }),
            },
            ItemStatus::Foreign => {
                if !force {
                    return conflict_target(
                        vec![slug],
                        "hooks",
                        Some(path),
                        "existing brot.js is foreign or hand-edited; pass --force to replace"
                            .to_owned(),
                        Some("pass --force --yes to replace foreign brot.js".to_owned()),
                    );
                }
                PlannedTarget {
                    action: SkillAction {
                        harness: slug,
                        harnesses: vec![slug],
                        target: "hooks",
                        path: Some(path.display().to_string()),
                        outcome: ActionOutcome::Replaced,
                        detail: "replace foreign brot.js with managed OpenCode plugin".to_owned(),
                        error_code: None,
                        requires_consent: true,
                    },
                    error_code: None,
                    error_hint: None,
                    execution: Some(ExecutionSpec::Write {
                        path: path.to_path_buf(),
                        expected: ExpectedPrior::ExactContent(existing.clone()),
                        content: OPENCODE_BROT_JS_CLI.to_owned(),
                        is_settings_json: false,
                    }),
                }
            }
            _ => error_target(
                vec![slug],
                "hooks",
                Some(path),
                ErrorCode::Io,
                "OpenCode plugin path is unreadable".to_owned(),
                None,
            ),
        },
    }
}

fn plan_json_hook_install(
    install_port: &dyn SkillInstallPort,
    harness: Harness,
    path: &Path,
    force: bool,
) -> PlannedTarget {
    let slug = harness.as_str();
    let state = install_port.read_file(path);
    match &state {
        FileState::Symlink { .. } => conflict_target(
            vec![slug],
            "hooks",
            Some(path),
            "hook configuration path (or its parent directory) is a symlink; refusing to mutate through a symlink".to_owned(),
            None,
        ),
        FileState::Unreadable(msg) => {
            error_target(vec![slug], "hooks", Some(path), ErrorCode::Io, msg.clone(), None)
        }
        FileState::Missing | FileState::File(_) => {
            let (existing_opt, expected) = match &state {
                FileState::Missing => (None, ExpectedPrior::Missing),
                FileState::File(text) => (Some(text.as_str()), ExpectedPrior::ExactContent(text.clone())),
                _ => return error_target(vec![slug], "hooks", Some(path), ErrorCode::Io, "unreadable".to_owned(), None),
            };
            let prior_state = match (harness, existing_opt) {
                (_, None) => JsonHookState::Missing,
                (Harness::Antigravity, Some(t)) => classify_antigravity_hooks(t),
                (_, Some(t)) => classify_settings_hooks(harness, t),
            };
            let patch = if harness == Harness::Antigravity {
                plan_antigravity_hook_merge(existing_opt, force)
            } else {
                plan_settings_hook_merge(existing_opt, harness)
            };
            match patch {
                JsonPatchResult::Unchanged => unchanged_target(
                    vec![slug],
                    "hooks",
                    Some(path),
                    "direct hooks are already up to date".to_owned(),
                ),
                JsonPatchResult::Write(rendered) => {
                    let (outcome, detail, requires_consent) = match prior_state {
                        JsonHookState::Missing => {
                            (ActionOutcome::Installed, "merge brot hooks".to_owned(), false)
                        }
                        JsonHookState::Outdated => {
                            (ActionOutcome::Updated, "update brot hooks".to_owned(), false)
                        }
                        JsonHookState::Conflict(_) => (
                            ActionOutcome::Replaced,
                            "replace foreign 'brot' hook group".to_owned(),
                            true,
                        ),
                        _ => (ActionOutcome::Installed, "merge brot hooks".to_owned(), false),
                    };
                    PlannedTarget {
                        action: SkillAction {
                            harness: slug,
                            harnesses: vec![slug],
                            target: "hooks",
                            path: Some(path.display().to_string()),
                            outcome,
                            detail,
                            error_code: None,
                            requires_consent,
                        },
                        error_code: None,
                        error_hint: None,
                        execution: Some(ExecutionSpec::Write {
                            path: path.to_path_buf(),
                            expected,
                            content: rendered,
                            is_settings_json: true,
                        }),
                    }
                }
                JsonPatchResult::RemoveFile => unchanged_target(
                    vec![slug],
                    "hooks",
                    Some(path),
                    "no changes".to_owned(),
                ),
                JsonPatchResult::Conflict(msg) => {
                    let hint = if msg.contains("was not installed by brot") {
                        Some("pass --force --yes to replace the foreign 'brot' hook group".to_owned())
                    } else {
                        Some("edit the existing hook configuration manually or remove custom brot hooks first".to_owned())
                    };
                    conflict_target(vec![slug], "hooks", Some(path), msg.to_owned(), hint)
                }
                JsonPatchResult::Invalid(msg) => conflict_target(
                    vec![slug],
                    "hooks",
                    Some(path),
                    msg.to_owned(),
                    Some("fix the settings JSON manually before running 'brot skill install'".to_owned()),
                ),
            }
        }
    }
}

fn plan_harness_hook_uninstall(
    install_port: &dyn SkillInstallPort,
    harness: Harness,
    insp: &HarnessInspection,
    project: bool,
) -> PlannedTarget {
    let slug = harness.as_str();
    match harness {
        Harness::Muse => {
            let has_plugin = insp.plugin_covers_hooks.is_some();
            let pid = bare_plugin_id(
                insp.plugin_covers_hooks
                    .as_ref()
                    .and_then(|p| p.id.as_deref())
                    .unwrap_or("brot"),
            );
            PlannedTarget {
                action: SkillAction {
                    harness: slug,
                    harnesses: vec![slug],
                    target: "hooks",
                    path: None,
                    outcome: if has_plugin {
                        ActionOutcome::ManualRequired
                    } else {
                        ActionOutcome::Unchanged
                    },
                    detail: if has_plugin {
                        format!(
                            "Muse hooks are plugin-managed; run 'muse plugins remove {pid}' if desired"
                        )
                    } else {
                        "no direct Muse hooks installed".to_owned()
                    },
                    error_code: None,
                    requires_consent: false,
                },
                error_code: None,
                error_hint: None,
                execution: None,
            }
        }
        Harness::Borg1 => PlannedTarget {
            action: SkillAction {
                harness: slug,
                harnesses: vec![slug],
                target: "hooks",
                path: None,
                outcome: if insp.status.hook_status == ItemStatus::Current {
                    ActionOutcome::ManualRequired
                } else {
                    ActionOutcome::Unchanged
                },
                detail: if insp.status.hook_status == ItemStatus::Current {
                    "Borg One hooks live in config.toml; remove brot [[hooks.*]] entries manually if desired".to_owned()
                } else {
                    "no Borg One hooks managed by CLI".to_owned()
                },
                error_code: None,
                requires_consent: false,
            },
            error_code: None,
            error_hint: None,
            execution: None,
        },
        Harness::OpenCode if project => skipped_target(
            vec![slug],
            "hooks",
            None,
            "OpenCode hooks are user-scoped".to_owned(),
        ),
        Harness::OpenCode => {
            let Some(path) = insp.paths.hook_path.as_deref() else {
                return error_target(
                    vec![slug],
                    "hooks",
                    None,
                    ErrorCode::Io,
                    "cannot resolve OpenCode plugin directory".to_owned(),
                    None,
                );
            };
            plan_opencode_hook_uninstall(install_port, slug, path)
        }
        Harness::ClaudeCode | Harness::Codex | Harness::Antigravity => {
            let Some(path) = insp.paths.hook_path.as_deref() else {
                return error_target(
                    vec![slug],
                    "hooks",
                    None,
                    ErrorCode::Io,
                    "cannot resolve hook configuration path".to_owned(),
                    None,
                );
            };
            plan_json_hook_uninstall(install_port, harness, path)
        }
        Harness::Other => {
            skipped_target(vec![slug], "hooks", None, "unsupported harness".to_owned())
        }
    }
}

fn plan_opencode_hook_uninstall(
    install_port: &dyn SkillInstallPort,
    slug: &'static str,
    path: &Path,
) -> PlannedTarget {
    let state = install_port.read_file(path);
    match &state {
        FileState::Missing => unchanged_target(
            vec![slug],
            "hooks",
            Some(path),
            "no managed OpenCode brot.js plugin installed".to_owned(),
        ),
        FileState::Symlink { .. } => skipped_target(
            vec![slug],
            "hooks",
            Some(path),
            "left untouched (symlinked / externally managed)".to_owned(),
        ),
        FileState::Unreadable(msg) => error_target(
            vec![slug],
            "hooks",
            Some(path),
            ErrorCode::Io,
            msg.clone(),
            None,
        ),
        FileState::File(existing) => match classify_opencode_plugin_file(&state) {
            ItemStatus::Current | ItemStatus::Outdated => PlannedTarget {
                action: SkillAction {
                    harness: slug,
                    harnesses: vec![slug],
                    target: "hooks",
                    path: Some(path.display().to_string()),
                    outcome: ActionOutcome::Removed,
                    detail: "remove managed OpenCode brot.js plugin".to_owned(),
                    error_code: None,
                    requires_consent: true,
                },
                error_code: None,
                error_hint: None,
                execution: Some(ExecutionSpec::Remove {
                    path: path.to_path_buf(),
                    expected: ExpectedPrior::ExactContent(existing.clone()),
                }),
            },
            ItemStatus::Plugin | ItemStatus::Foreign => skipped_target(
                vec![slug],
                "hooks",
                Some(path),
                "left untouched (externally managed or hand-edited brot.js)".to_owned(),
            ),
            _ => error_target(
                vec![slug],
                "hooks",
                Some(path),
                ErrorCode::Io,
                "OpenCode plugin path is unreadable".to_owned(),
                None,
            ),
        },
    }
}

fn plan_json_hook_uninstall(
    install_port: &dyn SkillInstallPort,
    harness: Harness,
    path: &Path,
) -> PlannedTarget {
    let slug = harness.as_str();
    let state = install_port.read_file(path);
    match &state {
        FileState::Missing => unchanged_target(
            vec![slug],
            "hooks",
            Some(path),
            "no direct hooks file present".to_owned(),
        ),
        FileState::Symlink { .. } => skipped_target(
            vec![slug],
            "hooks",
            Some(path),
            "left untouched (hook file or parent directory is a symlink)".to_owned(),
        ),
        FileState::Unreadable(msg) => error_target(
            vec![slug],
            "hooks",
            Some(path),
            ErrorCode::Io,
            msg.clone(),
            None,
        ),
        FileState::File(existing) => {
            let patch = if harness == Harness::Antigravity {
                plan_antigravity_hook_remove(existing)
            } else {
                plan_settings_hook_remove(existing, harness)
            };
            match patch {
                JsonPatchResult::Unchanged => unchanged_target(
                    vec![slug],
                    "hooks",
                    Some(path),
                    "no CLI-owned brot hooks present".to_owned(),
                ),
                JsonPatchResult::Write(updated) => PlannedTarget {
                    action: SkillAction {
                        harness: slug,
                        harnesses: vec![slug],
                        target: "hooks",
                        path: Some(path.display().to_string()),
                        outcome: ActionOutcome::Removed,
                        detail: "remove CLI-owned brot hooks (preserving other settings)"
                            .to_owned(),
                        error_code: None,
                        requires_consent: true,
                    },
                    error_code: None,
                    error_hint: None,
                    execution: Some(ExecutionSpec::Write {
                        path: path.to_path_buf(),
                        expected: ExpectedPrior::ExactContent(existing.clone()),
                        content: updated,
                        is_settings_json: true,
                    }),
                },
                JsonPatchResult::RemoveFile => PlannedTarget {
                    action: SkillAction {
                        harness: slug,
                        harnesses: vec![slug],
                        target: "hooks",
                        path: Some(path.display().to_string()),
                        outcome: ActionOutcome::Removed,
                        detail: "remove empty hooks file".to_owned(),
                        error_code: None,
                        requires_consent: true,
                    },
                    error_code: None,
                    error_hint: None,
                    execution: Some(ExecutionSpec::Remove {
                        path: path.to_path_buf(),
                        expected: ExpectedPrior::ExactContent(existing.clone()),
                    }),
                },
                JsonPatchResult::Conflict(msg) | JsonPatchResult::Invalid(msg) => conflict_target(
                    vec![slug],
                    "hooks",
                    Some(path),
                    msg.to_owned(),
                    Some("fix or edit the settings JSON manually before removing hooks".to_owned()),
                ),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Plan Execution (`execute_plan`)
// ---------------------------------------------------------------------------

/// Execute a previously constructed (and, if needed, confirmed) [`SkillPlan`],
/// checking [`SignalPort`] before every write/remove and revalidating each
/// [`ExpectedPrior`] under lock (`H5`, `H14`).
#[must_use]
pub fn execute_plan(
    plan: SkillPlan,
    install_port: &dyn SkillInstallPort,
    signals: &dyn SignalPort,
) -> SkillMutationReport {
    let mut actions = Vec::with_capacity(plan.targets.len());
    let mut errors = Vec::new();
    let mut interrupted: Option<ErrorCode> = None;

    for target in plan.targets {
        let Some(exec) = target.execution else {
            if let Some(code) = target.error_code {
                errors.push(build_target_error(&target.action, code, target.error_hint));
            }
            actions.push(target.action);
            continue;
        };

        // Check for pending SIGINT/SIGTERM/SIGHUP before each mutation (`H14`).
        if let Some(sig) = interrupted.or_else(|| signals.pending()) {
            interrupted = Some(sig);
            let mut skipped = target.action;
            skipped.outcome = ActionOutcome::Skipped;
            skipped.detail = "skipped (interrupted by signal)".to_owned();
            actions.push(skipped);
            continue;
        }

        let res = match &exec {
            ExecutionSpec::Write {
                path,
                expected,
                content,
                is_settings_json,
            } => install_port.commit_write(path, expected, content, *is_settings_json, signals),
            ExecutionSpec::Remove { path, expected } => {
                install_port.commit_remove(path, expected, signals)
            }
        };

        match res {
            Ok(()) => actions.push(target.action),
            Err(err)
                if matches!(
                    err.code,
                    ErrorCode::Interrupted | ErrorCode::Terminated | ErrorCode::HangUp
                ) =>
            {
                interrupted = Some(err.code);
                let mut skipped = target.action;
                skipped.outcome = ActionOutcome::Skipped;
                skipped.detail = "skipped (interrupted by signal)".to_owned();
                actions.push(skipped);
            }
            Err(err) => {
                let mut failed = target.action;
                failed.outcome = if matches!(
                    err.code,
                    ErrorCode::NotCleanable | ErrorCode::TargetChanged | ErrorCode::TargetMoved
                ) {
                    ActionOutcome::Conflict
                } else {
                    ActionOutcome::Failed
                };
                failed.detail = err.message.clone();
                failed.error_code = Some(err.code.as_str());
                errors.push(err);
                actions.push(failed);
            }
        }
    }

    // H14: preserve signal precedence if a signal arrived during the final commit.
    if interrupted.is_none() {
        interrupted = signals.pending();
    }

    SkillMutationReport {
        operation: plan.operation,
        scope: plan.scope,
        dry_run: false,
        validation: "local-only",
        actions,
        next_steps: plan.next_steps,
        errors,
        interrupted,
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn selected_harnesses(filter: &[Harness]) -> Vec<Harness> {
    if filter.is_empty() {
        return MANAGED_HARNESSES.to_vec();
    }
    MANAGED_HARNESSES
        .iter()
        .copied()
        .filter(|h| filter.contains(h))
        .collect()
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

fn unchanged_target(
    harnesses: Vec<&'static str>,
    target: &'static str,
    path: Option<&Path>,
    detail: String,
) -> PlannedTarget {
    PlannedTarget {
        action: SkillAction {
            harness: harnesses[0],
            harnesses,
            target,
            path: path.map(|p| p.display().to_string()),
            outcome: ActionOutcome::Unchanged,
            detail,
            error_code: None,
            requires_consent: false,
        },
        error_code: None,
        error_hint: None,
        execution: None,
    }
}

fn skipped_target(
    harnesses: Vec<&'static str>,
    target: &'static str,
    path: Option<&Path>,
    detail: String,
) -> PlannedTarget {
    PlannedTarget {
        action: SkillAction {
            harness: harnesses[0],
            harnesses,
            target,
            path: path.map(|p| p.display().to_string()),
            outcome: ActionOutcome::Skipped,
            detail,
            error_code: None,
            requires_consent: false,
        },
        error_code: None,
        error_hint: None,
        execution: None,
    }
}

fn conflict_target(
    harnesses: Vec<&'static str>,
    target: &'static str,
    path: Option<&Path>,
    detail: String,
    hint: Option<String>,
) -> PlannedTarget {
    PlannedTarget {
        action: SkillAction {
            harness: harnesses[0],
            harnesses,
            target,
            path: path.map(|p| p.display().to_string()),
            outcome: ActionOutcome::Conflict,
            detail,
            error_code: Some(ErrorCode::NotCleanable.as_str()),
            requires_consent: false,
        },
        error_code: Some(ErrorCode::NotCleanable),
        error_hint: hint,
        execution: None,
    }
}

fn error_target(
    harnesses: Vec<&'static str>,
    target: &'static str,
    path: Option<&Path>,
    code: ErrorCode,
    detail: String,
    hint: Option<String>,
) -> PlannedTarget {
    PlannedTarget {
        action: SkillAction {
            harness: harnesses[0],
            harnesses,
            target,
            path: path.map(|p| p.display().to_string()),
            outcome: ActionOutcome::Failed,
            detail,
            error_code: Some(code.as_str()),
            requires_consent: false,
        },
        error_code: Some(code),
        error_hint: hint,
        execution: None,
    }
}

fn muse_plugin_install_steps() -> Vec<String> {
    vec![
        "muse plugins marketplace add bitrot-sanitation-skill https://github.com/smorinlabs/bitrot-sanitation-skill.git".to_owned(),
        "muse plugins install brot@bitrot-sanitation-skill".to_owned(),
        "muse plugins approve brot".to_owned(),
    ]
}

fn borg1_manual_hook_steps() -> Vec<String> {
    vec![
        "Borg One: merge plugins/brot/hooks/borg1-hooks.toml from smorinlabs/bitrot-sanitation-skill into ~/.borg1/config.toml (or <repo>/.borg1/config.toml + 'borg1 trust allow')".to_owned(),
    ]
}

fn bare_plugin_id(plugin_id: &str) -> &str {
    plugin_id.split('@').next().unwrap_or(plugin_id)
}

/// Native plugin removal hints using verified harness CLI verbs and the actual
/// discovered plugin ID (`M8`).
fn native_plugin_uninstall_hint(
    harness: Harness,
    plugin_id: Option<&str>,
    display: &str,
) -> String {
    let full_id = plugin_id.unwrap_or("brot@bitrot-sanitation-skill");
    let bare = bare_plugin_id(plugin_id.unwrap_or("brot"));
    match harness {
        Harness::ClaudeCode => format!(
            "Claude Code plugin ({display}) is optional to remove separately: run 'claude plugin uninstall {full_id}'"
        ),
        Harness::Codex => format!(
            "Codex plugin ({display}) is optional to remove separately: run 'codex plugin remove {full_id}'"
        ),
        Harness::Muse => format!(
            "Muse plugin ({display}) is optional to remove separately: run 'muse plugins remove {bare}'"
        ),
        Harness::Antigravity => format!(
            "Antigravity plugin ({display}) is optional to remove separately: run 'agy plugin uninstall {bare}'"
        ),
        Harness::OpenCode => {
            format!(
                "OpenCode external plugin ({display}): remove the symlink/file or opencode.json entry manually if desired"
            )
        }
        Harness::Borg1 => {
            "Borg One hooks live in ~/.borg1/config.toml; remove brot [[hooks.*]] entries manually if desired"
                .to_owned()
        }
        Harness::Other => format!("plugin ({display}): uninstall via harness"),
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
    use crate::fakes::{FakeSignals, FakeSkillInstall};
    use crate::harness_config::{Declaration, HookSource};
    use crate::skill::catalog::{CLAUDE_HOOKS_JSON, OPENCODE_BROT_JS_PLUGIN};

    #[test]
    fn mode_c_symlinked_plugin_stub_is_never_overwritten_or_deleted() {
        let fake = FakeSkillInstall::with_detected(&[Harness::Codex]);
        fake.seed_symlink(
            "/home/.agents/skills/brot/SKILL.md",
            true,
            Some(THIN_STUB_PLUGIN_MD.to_owned()),
        );
        let sig = FakeSignals::new();

        // Install leaves plugin symlink untouched.
        let p_inst = plan_install(&fake, &fake, &InstallOptions::default());
        let r_inst = execute_plan(p_inst, &fake, &sig);
        assert_eq!(r_inst.exit_decision(), ExitDecision::Success);
        assert!(
            r_inst
                .actions
                .iter()
                .any(|a| { a.target == "skill" && a.outcome == ActionOutcome::Skipped })
        );

        // Uninstall also leaves plugin symlink untouched (C1 regression!).
        let p_un = plan_uninstall(
            &fake,
            &fake,
            &UninstallOptions {
                harnesses: vec![Harness::Codex],
                skill_only: true,
                ..Default::default()
            },
        );
        assert!(p_un.consent_items().is_empty());
        let r_un = execute_plan(p_un, &fake, &sig);
        assert_eq!(r_un.exit_decision(), ExitDecision::Success);
        assert!(matches!(
            fake.read_file(Path::new("/home/.agents/skills/brot/SKILL.md")),
            FileState::Symlink { .. }
        ));
    }

    #[test]
    fn filtered_uninstall_preserves_shared_skill_when_other_harness_relies_on_it() {
        let fake = FakeSkillInstall::with_detected(&[Harness::Codex, Harness::Muse]);
        let sig = FakeSignals::new();

        let r_inst = execute_plan(
            plan_install(&fake, &fake, &InstallOptions::default()),
            &fake,
            &sig,
        );
        assert_eq!(r_inst.exit_decision(), ExitDecision::Success);
        assert!(
            fake.file_text("/home/.agents/skills/brot/SKILL.md")
                .is_some()
        );

        // Uninstall Muse only -> shared skill MUST remain for Codex (H7!).
        let r_muse = execute_plan(
            plan_uninstall(
                &fake,
                &fake,
                &UninstallOptions {
                    harnesses: vec![Harness::Muse],
                    ..Default::default()
                },
            ),
            &fake,
            &sig,
        );
        assert_eq!(r_muse.exit_decision(), ExitDecision::Success);
        assert!(
            fake.file_text("/home/.agents/skills/brot/SKILL.md")
                .is_some(),
            "shared skill must be preserved while Codex still uses it"
        );
    }

    #[test]
    fn hand_edited_cli_stub_is_preserved_as_foreign_on_install_and_uninstall() {
        let fake = FakeSkillInstall::with_detected(&[Harness::ClaudeCode]);
        let edited = format!("{THIN_STUB_CLI_MD}\n# custom team note\n");
        fake.seed_file("/home/.claude/skills/brot/SKILL.md", edited.clone());
        let sig = FakeSignals::new();

        // Install refuses without --force (H4).
        let p_inst = plan_install(
            &fake,
            &fake,
            &InstallOptions {
                skill_only: true,
                ..Default::default()
            },
        );
        let r_inst = execute_plan(p_inst, &fake, &sig);
        assert!(matches!(
            r_inst.exit_decision(),
            ExitDecision::SingleFailure(_)
        ));
        assert_eq!(
            fake.file_text("/home/.claude/skills/brot/SKILL.md")
                .as_deref(),
            Some(edited.as_str())
        );

        // Uninstall preserves hand-edited file (H4).
        let p_un = plan_uninstall(
            &fake,
            &fake,
            &UninstallOptions {
                harnesses: vec![Harness::ClaudeCode],
                skill_only: true,
                ..Default::default()
            },
        );
        assert!(p_un.consent_items().is_empty());
        let r_un = execute_plan(p_un, &fake, &sig);
        assert_eq!(r_un.exit_decision(), ExitDecision::Success);
        assert_eq!(
            fake.file_text("/home/.claude/skills/brot/SKILL.md")
                .as_deref(),
            Some(edited.as_str())
        );
    }

    #[test]
    fn user_plugin_prevents_project_duplicate_and_inline_toml_hooks_prevent_duplicate() {
        let fake = FakeSkillInstall::with_detected(&[Harness::ClaudeCode, Harness::Codex]);
        // User-level Claude plugin.
        fake.seed_hook_config(
            Harness::ClaudeCode,
            HookConfig {
                declaration: Declaration::Declared,
                reason: None,
                sources: vec![HookSource {
                    path: "/home/.claude/plugins/cache/brot/hooks/hooks.json".to_owned(),
                    raw_path: PathBuf::from("/home/.claude/plugins/cache/brot/hooks/hooks.json"),
                    scope: SourceScope::User,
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
        // Inline Codex hooks in config.toml.
        fake.seed_hook_config(
            Harness::Codex,
            HookConfig {
                declaration: Declaration::Declared,
                reason: None,
                sources: vec![HookSource {
                    path: "/home/.codex/config.toml".to_owned(),
                    raw_path: PathBuf::from("/home/.codex/config.toml"),
                    scope: SourceScope::User,
                    plugin: None,
                    version: None,
                    events: vec!["session-start".to_owned()],
                    trust: Trust::NotTrusted,
                    trust_reason: "untrusted".to_owned(),
                }],
                read: Vec::new(),
                plugin_files_read: 0,
                hooks_disabled: None,
            },
        );
        let sig = FakeSignals::new();

        // --project install skips Claude (covered by user plugin, H10) and skips
        // Codex hooks (already declared in config.toml, H11).
        let plan = plan_install(
            &fake,
            &fake,
            &InstallOptions {
                project: true,
                ..Default::default()
            },
        );
        let rep = execute_plan(plan, &fake, &sig);
        assert_eq!(rep.exit_decision(), ExitDecision::Success);
        assert!(fake.file_text("/repo/.claude/settings.json").is_none());
        assert!(fake.file_text("/repo/.codex/hooks.json").is_none());
    }

    #[test]
    fn signal_stops_subsequent_mutations_and_takes_exit_precedence() {
        let fake = FakeSkillInstall::with_detected(&[Harness::ClaudeCode, Harness::Codex]);
        let sig = FakeSignals::new();
        sig.raise(ErrorCode::Terminated);

        let plan = plan_install(&fake, &fake, &InstallOptions::default());
        let rep = execute_plan(plan, &fake, &sig);
        assert_eq!(
            rep.exit_decision(),
            ExitDecision::Interrupted(ErrorCode::Terminated)
        );
        assert!(
            fake.file_text("/home/.claude/skills/brot/SKILL.md")
                .is_none()
        );
        assert!(fake.file_text("/home/.codex/hooks.json").is_none());
    }

    #[test]
    fn opencode_hook_only_does_not_hide_missing_skill_and_manual_copy_is_preserved() {
        let fake = FakeSkillInstall::with_detected(&[Harness::OpenCode]);
        fake.seed_file(
            "/home/.config/opencode/plugins/brot.js",
            OPENCODE_BROT_JS_PLUGIN,
        );
        let sig = FakeSignals::new();

        let st = status(&fake, &fake, &[Harness::OpenCode], false);
        assert_eq!(st.harnesses[0].hook_status, ItemStatus::Plugin);
        assert_eq!(st.harnesses[0].skill_status, ItemStatus::Missing);

        // `install --skill-only` still installs the missing shared skill (M2!).
        let r = execute_plan(
            plan_install(
                &fake,
                &fake,
                &InstallOptions {
                    harnesses: vec![Harness::OpenCode],
                    skill_only: true,
                    ..Default::default()
                },
            ),
            &fake,
            &sig,
        );
        assert_eq!(r.exit_decision(), ExitDecision::Success);
        assert_eq!(
            fake.file_text("/home/.agents/skills/brot/SKILL.md")
                .as_deref(),
            Some(THIN_STUB_CLI_MD)
        );
        // Manual copy of plugin brot.js is untouched by uninstall.
        let ru = execute_plan(
            plan_uninstall(
                &fake,
                &fake,
                &UninstallOptions {
                    harnesses: vec![Harness::OpenCode],
                    ..Default::default()
                },
            ),
            &fake,
            &sig,
        );
        assert_eq!(ru.exit_decision(), ExitDecision::Success);
        assert_eq!(
            fake.file_text("/home/.config/opencode/plugins/brot.js")
                .as_deref(),
            Some(OPENCODE_BROT_JS_PLUGIN)
        );
    }

    #[test]
    fn partial_failure_across_harnesses_exits_1_and_muse_agy_verbs_are_valid() {
        let fake = FakeSkillInstall::with_detected(&[Harness::ClaudeCode, Harness::Codex]);
        fake.seed_file("/home/.agents/skills/brot/SKILL.md", "# foreign\n");
        let sig = FakeSignals::new();

        let r = execute_plan(
            plan_install(
                &fake,
                &fake,
                &InstallOptions {
                    skill_only: true,
                    ..Default::default()
                },
            ),
            &fake,
            &sig,
        );
        assert!(matches!(
            r.exit_decision(),
            ExitDecision::BatchFailure { status: 1, .. }
        ));
        assert!(
            fake.file_text("/home/.claude/skills/brot/SKILL.md")
                .is_some()
        );

        // Verify native uninstall hints use valid Muse/Antigravity verbs and actual plugin IDs (M8).
        assert!(
            native_plugin_uninstall_hint(Harness::Muse, Some("brother"), "brother")
                .contains("muse plugins remove brother")
        );
        assert!(
            native_plugin_uninstall_hint(Harness::Antigravity, Some("special"), "special")
                .contains("agy plugin uninstall special")
        );
        // Verify malformed hooks block exclusive skill install for that harness (H13).
        let fake2 = FakeSkillInstall::with_detected(&[Harness::ClaudeCode]);
        fake2.seed_file("/home/.claude/settings.json", "{not valid json");
        let p2 = plan_install(&fake2, &fake2, &InstallOptions::default());
        let r2 = execute_plan(p2, &fake2, &sig);
        assert!(matches!(r2.exit_decision(), ExitDecision::SingleFailure(_)));
        assert!(
            fake2
                .file_text("/home/.claude/skills/brot/SKILL.md")
                .is_none()
        );
        // Verify symmetric preflight: foreign Claude skill blocks hooks install (H13).
        let fake3 = FakeSkillInstall::with_detected(&[Harness::ClaudeCode]);
        fake3.seed_file("/home/.claude/skills/brot/SKILL.md", "# foreign\n");
        let r3 = execute_plan(
            plan_install(&fake3, &fake3, &InstallOptions::default()),
            &fake3,
            &sig,
        );
        assert!(matches!(r3.exit_decision(), ExitDecision::SingleFailure(_)));
        assert!(fake3.file_text("/home/.claude/settings.json").is_none());

        // Verify NEW-H1: renamed external OpenCode plugin skips duplicate brot.js while installing skill.
        let fake4 = FakeSkillInstall::with_detected(&[Harness::OpenCode]);
        fake4.seed_hook_config(
            Harness::OpenCode,
            HookConfig {
                declaration: Declaration::Declared,
                reason: None,
                sources: vec![HookSource {
                    path: "/home/.config/opencode/plugins/renamed.js".to_owned(),
                    raw_path: PathBuf::from("/home/.config/opencode/plugins/renamed.js"),
                    scope: SourceScope::User,
                    plugin: Some("renamed".to_owned()),
                    version: None,
                    events: Vec::new(),
                    trust: Trust::NotApplicable,
                    trust_reason: "OpenCode loads plugins".to_owned(),
                }],
                read: Vec::new(),
                plugin_files_read: 1,
                hooks_disabled: None,
            },
        );
        let r4 = execute_plan(
            plan_install(
                &fake4,
                &fake4,
                &InstallOptions {
                    harnesses: vec![Harness::OpenCode],
                    ..Default::default()
                },
            ),
            &fake4,
            &sig,
        );
        assert_eq!(r4.exit_decision(), ExitDecision::Success);
        assert!(
            fake4
                .file_text("/home/.agents/skills/brot/SKILL.md")
                .is_some(),
            "missing skill must still be installed"
        );
        assert!(
            fake4
                .file_text("/home/.config/opencode/plugins/brot.js")
                .is_none(),
            "renamed external OpenCode plugin must prevent duplicate brot.js (NEW-H1)"
        );

        // Verify NEW-M3: unreadable legacy OpenCode skill returns failure instead of silent skip.
        let fake5 = FakeSkillInstall::with_detected(&[Harness::OpenCode]);
        fake5.seed_unreadable(
            "/home/.config/opencode/skills/brot/SKILL.md",
            "dangling symlink",
        );
        let r5 = execute_plan(
            plan_install(
                &fake5,
                &fake5,
                &InstallOptions {
                    harnesses: vec![Harness::OpenCode],
                    skill_only: true,
                    ..Default::default()
                },
            ),
            &fake5,
            &sig,
        );
        assert!(matches!(r5.exit_decision(), ExitDecision::SingleFailure(_)));

        // Verify H7: empty home + filtered Muse uninstall preserves shared stub installed for Codex.
        let fake6 = FakeSkillInstall::with_detected(&[]);
        fake6.seed_file("/home/.agents/skills/brot/SKILL.md", THIN_STUB_CLI_MD);
        let r6 = execute_plan(
            plan_uninstall(
                &fake6,
                &fake6,
                &UninstallOptions {
                    harnesses: vec![Harness::Muse],
                    ..Default::default()
                },
            ),
            &fake6,
            &sig,
        );
        assert_eq!(r6.exit_decision(), ExitDecision::Success);
        assert!(
            fake6
                .file_text("/home/.agents/skills/brot/SKILL.md")
                .is_some(),
            "ambiguous filtered uninstall in empty home must keep shared stub (H7)"
        );

        // Verify H12: mixed-code zero-success failure routes to SingleFailure (stderr envelope).
        let fake7 = FakeSkillInstall::with_detected(&[Harness::ClaudeCode, Harness::Codex]);
        fake7.seed_file("/home/.claude/skills/brot/SKILL.md", "# foreign\n");
        fake7.seed_unreadable("/home/.agents/skills/brot/SKILL.md", "is a directory");
        let r7 = execute_plan(
            plan_install(
                &fake7,
                &fake7,
                &InstallOptions {
                    skill_only: true,
                    ..Default::default()
                },
            ),
            &fake7,
            &sig,
        );
        assert!(matches!(r7.exit_decision(), ExitDecision::SingleFailure(_)));

        // Verify NEW-L1: directory named `uncertain` does not misclassify confirmed external hook as conflict.
        let fake8 = FakeSkillInstall::with_detected(&[Harness::Codex]);
        fake8.seed_hook_config(
            Harness::Codex,
            HookConfig {
                declaration: Declaration::Declared,
                reason: None,
                sources: vec![HookSource {
                    path: "/tmp/uncertain/.codex/config.toml".to_owned(),
                    raw_path: PathBuf::from("/tmp/uncertain/.codex/config.toml"),
                    scope: SourceScope::User,
                    plugin: None,
                    version: None,
                    events: vec!["session-start".to_owned()],
                    trust: Trust::NotTrusted,
                    trust_reason: "untrusted".to_owned(),
                }],
                read: Vec::new(),
                plugin_files_read: 0,
                hooks_disabled: None,
            },
        );
        let r8 = execute_plan(
            plan_install(
                &fake8,
                &fake8,
                &InstallOptions {
                    harnesses: vec![Harness::Codex],
                    ..Default::default()
                },
            ),
            &fake8,
            &sig,
        );
        assert_eq!(r8.exit_decision(), ExitDecision::Success);
        assert!(fake8.file_text("/home/.codex/hooks.json").is_none());

        let _ = CLAUDE_HOOKS_JSON;
    }
}
