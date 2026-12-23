//! Strictly read-only `brot skill install --print` artifact generation
//! (ADR-0001 §3.2 / Q6.B).
//!
//! Renders the canonical thin `SKILL.md` stub and direct hook templates (or
//! manual hook installation steps for plugin/TOML/extension harnesses) to
//! stdout without writing files, taking locks, or prompting for consent.

use std::collections::BTreeMap;
use std::path::PathBuf;

use bitrot_sanitation_core::harness_spec::{HARNESS_SPECS, find_spec};
use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::skill::catalog::THIN_STUB_CLI_MD;
use serde::Serialize;

use crate::install::SkillInstallPort;

/// JSON contract schema version for `brot skill install --print -o json`.
pub const PRINT_JSON_SCHEMA_V1: u8 = 1;

/// One printable setup artifact emitted by `brot skill install --print`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrintableArtifact {
    /// Primary harness slug (or `"shared"` for the shared fallback stub).
    pub harness: &'static str,
    /// All harnesses sharing this physical destination.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub harnesses: Vec<&'static str>,
    /// `"skill"` or `"hooks"`.
    pub target: &'static str,
    /// Destination path where this artifact would live, when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Content format (`"markdown"`, `"json"`, `"javascript"`, or `"instructions"`).
    pub format: &'static str,
    /// Exact canonical file content or manual setup instructions.
    pub content: String,
}

/// Complete read-only report for `brot skill install --print`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillPrintReport {
    /// JSON contract schema version (`1`).
    pub v: u8,
    /// `"user"` or `"project"`.
    pub scope: &'static str,
    /// Deduplicated printable artifacts in deterministic order.
    pub artifacts: Vec<PrintableArtifact>,
}

/// Build the read-only [`SkillPrintReport`] for `harnesses` (or auto-detected
/// harnesses when `harnesses` is empty, falling back to the shared `SKILL.md`
/// stub when none are detected).
#[must_use]
pub fn build_print_report(
    install_port: &dyn SkillInstallPort,
    harnesses: &[Harness],
    project: bool,
    skill_only: bool,
) -> SkillPrintReport {
    let scope = if project { "project" } else { "user" };
    let selected: Vec<Harness> = if !harnesses.is_empty() {
        HARNESS_SPECS
            .iter()
            .map(|s| s.harness)
            .filter(|h| harnesses.contains(h))
            .collect()
    } else {
        HARNESS_SPECS
            .iter()
            .map(|s| s.harness)
            .filter(|&h| install_port.harness_paths(h, project).detected)
            .collect()
    };

    if selected.is_empty() {
        let path = install_port
            .shared_skill_path(project)
            .map(|p| p.display().to_string());
        return SkillPrintReport {
            v: PRINT_JSON_SCHEMA_V1,
            scope,
            artifacts: vec![PrintableArtifact {
                harness: "shared",
                harnesses: vec!["shared"],
                target: "skill",
                path,
                format: "markdown",
                content: THIN_STUB_CLI_MD.to_owned(),
            }],
        };
    }

    let mut skill_groups: BTreeMap<Option<PathBuf>, Vec<&'static str>> = BTreeMap::new();
    let mut hook_artifacts = Vec::new();

    for harness in selected {
        let paths = install_port.harness_paths(harness, project);
        let slug = harness.as_str();
        skill_groups
            .entry(paths.skill_path.clone())
            .or_default()
            .push(slug);

        if skill_only {
            continue;
        }
        let Some(spec) = find_spec(harness) else {
            continue;
        };
        if let Some(template) = spec.hook_template
            && (!project || spec.supports_project_hooks)
        {
            hook_artifacts.push(PrintableArtifact {
                harness: slug,
                harnesses: vec![slug],
                target: "hooks",
                path: paths.hook_path.map(|p| p.display().to_string()),
                format: spec.hook_format.unwrap_or("text"),
                content: template.to_owned(),
            });
        } else {
            let content = if !spec.manual_hook_steps.is_empty() {
                let mut text = spec.manual_hook_steps.join("\n");
                text.push('\n');
                text
            } else if let Some(reason) = paths.hook_unavailable_reason.as_deref().or(if project {
                spec.hook_unavailable_project
            } else {
                spec.hook_unavailable_user
            }) {
                format!("{reason}\n")
            } else {
                format!("No direct hook template for {}.\n", spec.display_name)
            };
            hook_artifacts.push(PrintableArtifact {
                harness: slug,
                harnesses: vec![slug],
                target: "hooks",
                path: None,
                format: "instructions",
                content,
            });
        }
    }

    let mut artifacts = Vec::with_capacity(skill_groups.len() + hook_artifacts.len());
    for (path, consumers) in skill_groups {
        artifacts.push(PrintableArtifact {
            harness: consumers[0],
            harnesses: consumers,
            target: "skill",
            path: path.map(|p| p.display().to_string()),
            format: "markdown",
            content: THIN_STUB_CLI_MD.to_owned(),
        });
    }
    artifacts.extend(hook_artifacts);

    SkillPrintReport {
        v: PRINT_JSON_SCHEMA_V1,
        scope,
        artifacts,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use bitrot_sanitation_core::skill::catalog::{
        CLAUDE_HOOKS_JSON, CODEX_HOOKS_JSON, OPENCODE_BROT_JS_CLI,
    };

    use super::*;
    use crate::fake::FakeSkillInstall;
    use crate::install::FileState;

    #[test]
    fn print_report_deduplicates_shared_skill_and_writes_nothing() {
        let fake = FakeSkillInstall::with_detected(&[Harness::Codex, Harness::OpenCode]);
        let report = build_print_report(&fake, &[], false, false);
        assert_eq!(report.v, 1);
        assert_eq!(report.scope, "user");
        // Shared skill printed once for both codex and opencode, plus 2 hook templates.
        assert_eq!(report.artifacts.len(), 3);
        assert_eq!(report.artifacts[0].target, "skill");
        assert_eq!(report.artifacts[0].harnesses, vec!["codex", "opencode"]);
        assert_eq!(report.artifacts[0].content, THIN_STUB_CLI_MD);
        assert_eq!(report.artifacts[1].harness, "codex");
        assert_eq!(report.artifacts[1].format, "json");
        assert_eq!(report.artifacts[1].content, CODEX_HOOKS_JSON);
        assert_eq!(report.artifacts[2].harness, "opencode");
        assert_eq!(report.artifacts[2].format, "javascript");
        assert_eq!(report.artifacts[2].content, OPENCODE_BROT_JS_CLI);

        // Strictly read-only: zero files or receipts created.
        assert_eq!(
            fake.read_file(Path::new("/home/.agents/skills/brot/SKILL.md")),
            FileState::Missing
        );
        assert_eq!(
            fake.read_file(Path::new("/home/.codex/hooks.json")),
            FileState::Missing
        );
    }

    #[test]
    fn print_report_respects_skill_only_project_and_manual_harnesses() {
        let fake = FakeSkillInstall::with_detected(&[]);
        let claude_only = build_print_report(&fake, &[Harness::ClaudeCode], true, false);
        assert_eq!(claude_only.scope, "project");
        assert_eq!(claude_only.artifacts.len(), 2);
        assert_eq!(
            claude_only.artifacts[0].path.as_deref(),
            Some("/repo/.claude/skills/brot/SKILL.md")
        );
        assert_eq!(claude_only.artifacts[1].content, CLAUDE_HOOKS_JSON);

        let skill_only = build_print_report(&fake, &[Harness::ClaudeCode], false, true);
        assert_eq!(skill_only.artifacts.len(), 1);
        assert_eq!(skill_only.artifacts[0].target, "skill");

        let muse = build_print_report(&fake, &[Harness::Muse], false, false);
        assert_eq!(muse.artifacts.len(), 2);
        assert_eq!(muse.artifacts[1].format, "instructions");
        assert!(muse.artifacts[1].content.contains("muse plugins install"));

        // Fallback to shared stub when no harnesses are detected or requested.
        let empty = build_print_report(&fake, &[], false, false);
        assert_eq!(empty.artifacts.len(), 1);
        assert_eq!(empty.artifacts[0].harness, "shared");
        assert_eq!(empty.artifacts[0].content, THIN_STUB_CLI_MD);
    }
}
