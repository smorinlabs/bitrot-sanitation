//! Compiled metadata table for built-in coding-agent harnesses (ADR-0001 §3.2, #8).
//!
//! Unknown future harnesses round-trip through SQLite and calling context via
//! [`crate::model::HarnessSlug`]; [`HARNESS_SPECS`] centralizes the compiled
//! facts for the built-in harnesses so hook parsing, configuration inspection,
//! attribution diagnostics, calling-context environment scanning, and
//! `crates/setup` installation share one authoritative source of truth.

use crate::context::HarnessEnvEntry;
use crate::hook::{antigravity, borg1, claude_code, deepseek_harness, opencode, pi};
use crate::model::Harness;
use crate::skill::catalog::{
    ANTIGRAVITY_HOOKS_JSON, CLAUDE_HOOKS_JSON, CODEX_HOOKS_JSON, OPENCODE_BROT_JS_CLI,
};

/// How `brot skill install` manages hooks for a built-in harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookInstallStrategy {
    /// Merge canonical `"hooks"` entries into a JSON settings/hooks file
    /// (Claude Code `settings.json`, Codex `hooks.json`).
    JsonSettings,
    /// Merge canonical `"brot"` group into Antigravity `hooks.json`.
    JsonAntigravity,
    /// Write the CLI-managed OpenCode `plugins/brot.js` module.
    OpenCodeJs,
    /// Hooks require a native verified plugin (Muse).
    ManualPlugin,
    /// Hooks live in TOML config and are not edited automatically (Borg One).
    ManualConfigToml,
    /// Extensions are installed via the harness's extension directory/CLI (Pi).
    ManualExtension,
    /// Cordis plugins are installed via the harness's plugin CLI/patch file (DeepSeek Harness).
    ManualCordisPlugin,
}

/// What a native harness plugin covers for a built-in harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginCoverageKind {
    /// Native plugin bundle covers both hooks and the `SKILL.md` stub.
    SkillAndHooks,
    /// Native plugin covers hooks only; the skill stub is still installed separately.
    HooksOnly,
    /// No unified plugin bundle detection applies.
    None,
}

/// Compiled metadata for one built-in coding-agent harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessSpec {
    /// Compiled enum variant.
    pub harness: Harness,
    /// Canonical lowercase kebab-case slug (`sessions.harness`).
    pub slug: &'static str,
    /// Human-readable display name.
    pub display_name: &'static str,
    /// Shell environment variable carrying the harness's session ID.
    pub session_env_var: &'static str,
    /// Optional environment variable overriding the harness's config directory.
    pub config_dir_env_var: Option<&'static str>,
    /// Hook event names handled by `brot hook <slug> <event>`.
    pub hook_events: &'static [&'static str],
    /// How direct hook installation works for this harness.
    pub hook_install: HookInstallStrategy,
    /// Whether direct hook installation supports `--project` workspace scope.
    pub supports_project_hooks: bool,
    /// Whether an installed native plugin covers hooks, skill, or neither.
    pub plugin_coverage: PluginCoverageKind,
    /// Whether the direct skill stub uses the shared `.agents/skills/brot/SKILL.md` path.
    pub uses_shared_skill: bool,
    /// Canonical direct hook template embedded in `crates/core`, when applicable.
    pub hook_template: Option<&'static str>,
    /// Format label for `hook_template` (`"json"` or `"javascript"`).
    pub hook_format: Option<&'static str>,
    /// Fixed explanation when user-scoped direct hooks are unavailable.
    pub hook_unavailable_user: Option<&'static str>,
    /// Fixed explanation when project-scoped direct hooks are unavailable.
    pub hook_unavailable_project: Option<&'static str>,
    /// Manual setup instructions for harnesses whose hooks are not written directly.
    pub manual_hook_steps: &'static [&'static str],
    /// Diagnostic suffix used by `doctor` attribution when a harness is `suspect`.
    pub attribution_suspect_detail: &'static str,
}

/// Muse hook events: Claude Code events plus `session-fork`.
const MUSE_EVENTS: &[&str] = &[
    "session-start",
    "session-end",
    "pre-tool",
    "post-tool-use",
    "post-tool-use-failure",
    "subagent-start",
    "subagent-stop",
    "post-compact",
    "session-fork",
];

const MUSE_MANUAL_STEPS: &[&str] = &[
    "muse plugins marketplace add bitrot-sanitation-skill https://github.com/smorinlabs/bitrot-sanitation-skill.git",
    "muse plugins install brot@bitrot-sanitation-skill",
    "muse plugins approve brot",
];

const BORG1_MANUAL_STEPS: &[&str] = &[
    "Borg One: merge plugins/brot/hooks/borg1-hooks.toml from smorinlabs/bitrot-sanitation-skill into ~/.borg1/config.toml (or <repo>/.borg1/config.toml + 'borg1 trust allow')",
];

const PI_MANUAL_STEPS: &[&str] = &[
    "Pi: install the brot package from smorinlabs/bitrot-sanitation-skill via 'pi install <checkout>/plugins/brot' or symlink plugins/brot/pi/brot.ts into ~/.pi/agent/extensions/brot.ts",
];

const DSH_MANUAL_STEPS: &[&str] = &[
    "DeepSeek Harness: install the brot Cordis plugin from smorinlabs/bitrot-sanitation-skill via 'dsh plugin --profile <name> add <checkout>/plugins/brot/deepseek-harness' or add it to ~/.dsh/cordis.patch.yml",
];

/// Every compiled built-in harness in canonical priority and report order.
pub const HARNESS_SPECS: &[HarnessSpec] = &[
    HarnessSpec {
        harness: Harness::ClaudeCode,
        slug: "claude-code",
        display_name: "Claude Code",
        session_env_var: "CLAUDE_CODE_SESSION_ID",
        config_dir_env_var: Some("CLAUDE_CONFIG_DIR"),
        hook_events: claude_code::EVENTS,
        hook_install: HookInstallStrategy::JsonSettings,
        supports_project_hooks: true,
        plugin_coverage: PluginCoverageKind::SkillAndHooks,
        uses_shared_skill: false,
        hook_template: Some(CLAUDE_HOOKS_JSON),
        hook_format: Some("json"),
        hook_unavailable_user: None,
        hook_unavailable_project: None,
        manual_hook_steps: &[],
        attribution_suspect_detail: "CLAUDE_CODE_SESSION_ID may not reach the shell",
    },
    HarnessSpec {
        harness: Harness::Codex,
        slug: "codex",
        display_name: "Codex",
        session_env_var: "CODEX_THREAD_ID",
        config_dir_env_var: Some("CODEX_HOME"),
        hook_events: claude_code::EVENTS,
        hook_install: HookInstallStrategy::JsonSettings,
        supports_project_hooks: true,
        plugin_coverage: PluginCoverageKind::SkillAndHooks,
        uses_shared_skill: true,
        hook_template: Some(CODEX_HOOKS_JSON),
        hook_format: Some("json"),
        hook_unavailable_user: None,
        hook_unavailable_project: None,
        manual_hook_steps: &[],
        attribution_suspect_detail: "CODEX_THREAD_ID may not reach the shell; check Codex's shell_environment_policy",
    },
    HarnessSpec {
        harness: Harness::Muse,
        slug: "muse",
        display_name: "Muse",
        session_env_var: "MUSE_SESSION_ID",
        config_dir_env_var: None,
        hook_events: MUSE_EVENTS,
        hook_install: HookInstallStrategy::ManualPlugin,
        supports_project_hooks: false,
        plugin_coverage: PluginCoverageKind::SkillAndHooks,
        uses_shared_skill: true,
        hook_template: None,
        hook_format: None,
        hook_unavailable_user: Some("Muse hooks require a native verified plugin"),
        hook_unavailable_project: Some("Muse hooks require a native verified plugin"),
        manual_hook_steps: MUSE_MANUAL_STEPS,
        attribution_suspect_detail: "MUSE_SESSION_ID may not reach the shell",
    },
    HarnessSpec {
        harness: Harness::OpenCode,
        slug: "opencode",
        display_name: "OpenCode",
        session_env_var: "OPENCODE_SESSION_ID",
        config_dir_env_var: Some("OPENCODE_CONFIG_DIR"),
        hook_events: opencode::EVENTS,
        hook_install: HookInstallStrategy::OpenCodeJs,
        supports_project_hooks: false,
        plugin_coverage: PluginCoverageKind::HooksOnly,
        uses_shared_skill: true,
        hook_template: Some(OPENCODE_BROT_JS_CLI),
        hook_format: Some("javascript"),
        hook_unavailable_user: None,
        hook_unavailable_project: Some("OpenCode plugin files are user-scoped"),
        manual_hook_steps: &[],
        attribution_suspect_detail: "OPENCODE_SESSION_ID may not reach the shell (OpenCode sets it from 2.3.0); otherwise the plugin must prefix each shell command with BROT_SESSION=opencode:<id> (design §10.2, docs/hook-contract.md §2)",
    },
    HarnessSpec {
        harness: Harness::Antigravity,
        slug: "antigravity",
        display_name: "Antigravity",
        session_env_var: "ANTIGRAVITY_CONVERSATION_ID",
        config_dir_env_var: None,
        hook_events: antigravity::EVENTS,
        hook_install: HookInstallStrategy::JsonAntigravity,
        supports_project_hooks: true,
        plugin_coverage: PluginCoverageKind::SkillAndHooks,
        uses_shared_skill: true,
        hook_template: Some(ANTIGRAVITY_HOOKS_JSON),
        hook_format: Some("json"),
        hook_unavailable_user: None,
        hook_unavailable_project: None,
        manual_hook_steps: &[],
        attribution_suspect_detail: "ANTIGRAVITY_CONVERSATION_ID may not reach the shell",
    },
    HarnessSpec {
        harness: Harness::Borg1,
        slug: "borg1",
        display_name: "Borg One",
        session_env_var: "BORG1_SESSION_ID",
        config_dir_env_var: None,
        hook_events: borg1::EVENTS,
        hook_install: HookInstallStrategy::ManualConfigToml,
        supports_project_hooks: false,
        plugin_coverage: PluginCoverageKind::None,
        uses_shared_skill: true,
        hook_template: None,
        hook_format: None,
        hook_unavailable_user: Some("Borg One hooks live in config.toml"),
        hook_unavailable_project: Some("Borg One hooks live in config.toml"),
        manual_hook_steps: BORG1_MANUAL_STEPS,
        attribution_suspect_detail: "BORG1_SESSION_ID may not reach the shell",
    },
    HarnessSpec {
        harness: Harness::Pi,
        slug: "pi",
        display_name: "Pi",
        session_env_var: "PI_SESSION_ID",
        config_dir_env_var: Some("PI_CODING_AGENT_DIR"),
        hook_events: pi::EVENTS,
        hook_install: HookInstallStrategy::ManualExtension,
        supports_project_hooks: false,
        plugin_coverage: PluginCoverageKind::None,
        uses_shared_skill: true,
        hook_template: None,
        hook_format: None,
        hook_unavailable_user: Some(
            "Pi extensions are managed via pi install or ~/.pi/agent/extensions/",
        ),
        hook_unavailable_project: Some(
            "Pi extensions are managed via pi install or .pi/extensions/",
        ),
        manual_hook_steps: PI_MANUAL_STEPS,
        attribution_suspect_detail: "PI_SESSION_ID may not reach the shell",
    },
    HarnessSpec {
        harness: Harness::DeepSeekHarness,
        slug: "deepseek-harness",
        display_name: "DeepSeek Harness",
        session_env_var: "DSH_SESSION_ID",
        config_dir_env_var: Some("DSH_HOME"),
        hook_events: deepseek_harness::EVENTS,
        hook_install: HookInstallStrategy::ManualCordisPlugin,
        supports_project_hooks: false,
        plugin_coverage: PluginCoverageKind::None,
        uses_shared_skill: true,
        hook_template: None,
        hook_format: None,
        hook_unavailable_user: Some(
            "DeepSeek Harness Cordis plugins are managed via dsh plugin or ~/.dsh/cordis.patch.yml",
        ),
        hook_unavailable_project: Some(
            "DeepSeek Harness Cordis plugins are managed via dsh plugin or ~/.dsh/cordis.patch.yml",
        ),
        manual_hook_steps: DSH_MANUAL_STEPS,
        attribution_suspect_detail: "DSH_SESSION_ID may not reach the shell",
    },
];

/// Look up the compiled [`HarnessSpec`] for a known [`Harness`]. Returns `None`
/// for [`Harness::Other`].
#[must_use]
pub fn find_spec(harness: Harness) -> Option<&'static HarnessSpec> {
    HARNESS_SPECS.iter().find(|s| s.harness == harness)
}

/// Look up the compiled [`HarnessSpec`] by stored harness slug (`sessions.harness`).
/// Returns `None` for unknown future slugs or `"other"`.
#[must_use]
pub fn find_spec_by_slug(slug: &str) -> Option<&'static HarnessSpec> {
    HARNESS_SPECS.iter().find(|s| s.slug == slug)
}

/// Human-readable display name for `harness` (`"Other"` for [`Harness::Other`]).
#[must_use]
pub fn display_name(harness: Harness) -> &'static str {
    find_spec(harness).map_or("Other", |s| s.display_name)
}

/// Human-readable display name used in `doctor` prose (`"the harness"` for
/// [`Harness::Other`]).
#[must_use]
pub fn doctor_display_name(harness: Harness) -> &'static str {
    find_spec(harness).map_or("the harness", |s| s.display_name)
}

/// Gather non-empty harness session environment variables in canonical
/// [`HARNESS_SPECS`] priority order for [`crate::context::ContextInputs`].
#[must_use]
pub fn collect_session_env(var: impl Fn(&str) -> Option<String>) -> Vec<HarnessEnvEntry> {
    let mut out = Vec::new();
    for spec in HARNESS_SPECS {
        if let Some(value) = var(spec.session_env_var).filter(|v| !v.is_empty()) {
            out.push(HarnessEnvEntry {
                env_var: spec.session_env_var,
                harness: spec.harness.slug(),
                session_id: value,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::model::HarnessSlug;

    #[test]
    fn specs_cover_every_builtin_harness_without_duplicates() {
        let mut slugs = BTreeSet::new();
        let mut env_vars = BTreeSet::new();
        let mut harnesses = Vec::new();
        for spec in HARNESS_SPECS {
            assert_eq!(spec.slug, spec.harness.as_str());
            assert!(slugs.insert(spec.slug), "duplicate slug {}", spec.slug);
            assert!(
                env_vars.insert(spec.session_env_var),
                "duplicate env var {}",
                spec.session_env_var
            );
            assert!(!spec.display_name.is_empty());
            assert!(!spec.hook_events.is_empty());
            assert_eq!(find_spec(spec.harness), Some(spec));
            assert_eq!(find_spec_by_slug(spec.slug), Some(spec));
            harnesses.push(spec.harness);
        }
        assert_eq!(harnesses, crate::harness_config::KNOWN_HARNESSES);
        for &h in Harness::ALL {
            if h == Harness::Other {
                assert!(find_spec(h).is_none());
            } else {
                assert!(find_spec(h).is_some(), "missing HarnessSpec for {h}");
            }
        }
        // Unknown future harness slugs remain valid HarnessSlugs without a spec.
        let future = HarnessSlug::try_new("acme-future-harness").expect("valid slug");
        assert!(find_spec_by_slug(future.as_str()).is_none());
    }

    #[test]
    fn muse_events_are_strict_superset_of_claude_events() {
        let muse = find_spec(Harness::Muse).expect("muse spec");
        for ev in claude_code::EVENTS {
            assert!(
                muse.hook_events.contains(ev),
                "Muse spec missing Claude event {ev}"
            );
        }
        assert!(muse.hook_events.contains(&"session-fork"));
    }

    #[test]
    fn collect_session_env_preserves_canonical_priority_order() {
        let entries = collect_session_env(|k| match k {
            "CODEX_THREAD_ID" => Some("codex-1".to_owned()),
            "DSH_SESSION_ID" => Some("dsh-1".to_owned()),
            "MUSE_SESSION_ID" => Some(String::new()),
            _ => None,
        });
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].env_var, "CODEX_THREAD_ID");
        assert_eq!(entries[0].harness, Harness::Codex);
        assert_eq!(entries[0].session_id, "codex-1");
        assert_eq!(entries[1].env_var, "DSH_SESSION_ID");
        assert_eq!(entries[1].harness, Harness::DeepSeekHarness);
    }
}
