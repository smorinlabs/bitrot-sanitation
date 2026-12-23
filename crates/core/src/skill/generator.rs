//! Single-source one-way asset generator for `bitrot-sanitation-skill` and
//! direct CLI setup assets (ADR-0001 §3.2, #6).
//!
//! `bitrot-sanitation` is the sole canonical source of truth for:
//! - Layer 0 thin `SKILL.md` stubs (both plugin and CLI ownership variants),
//! - Deterministic capability contracts (`compat.toml` using `guide-v1`,
//!   `hook-v1`, `hook-v2` without hard semver upper-caps),
//! - Declarative harness hook JSON and TOML declarations (`claude-code`,
//!   `codex`, `antigravity`, `borg1`, `muse`),
//! - Canonical adapter plugins and `"v": 2` thin-shim reference templates
//!   (`opencode`, `pi`, `deepseek-harness`).
//!
//! All generation logic is pure and side-effect-free; writing to disk or
//! checking drift runs strictly through [`AssetOutputPort`].

use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;

use super::capabilities::{
    COMPAT_TOML_SCHEMA_VERSION, OPTIONAL_PLUGIN_CAPABILITIES, REQUIRED_PLUGIN_CAPABILITIES,
};
use super::catalog::{OPENCODE_BROT_JS_CLI, OPENCODE_BROT_JS_PLUGIN, STUB_VERSION};
use crate::error::{BrotError, ErrorCode};
use crate::model::Harness;

/// JSON contract schema version for `brot skill generate -o json`.
pub const GENERATE_JSON_SCHEMA_V1: u8 = 1;

/// Ownership variant for a generated Layer 0 thin `SKILL.md` stub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StubOwner {
    /// Written directly by `brot skill install`.
    Cli,
    /// Shipped by `smorinlabs/bitrot-sanitation-skill`.
    Plugin,
}

/// Target bundle layout for [`generate_assets`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AssetTarget {
    /// Companion `smorinlabs/bitrot-sanitation-skill/plugins/brot/` layout.
    #[default]
    Plugin,
    /// Direct CLI installation templates (`crates/core/src/skill/templates/`).
    Cli,
    /// Canonical `"v": 2` thin-shim starter templates for in-process harnesses
    /// (`opencode`, `pi`, `deepseek-harness`).
    AdapterTemplates,
}

impl AssetTarget {
    /// Canonical kebab-case identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plugin => "plugin",
            Self::Cli => "cli",
            Self::AdapterTemplates => "adapter-templates",
        }
    }
}

/// Asset category filter for [`generate_assets`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AssetGroup {
    /// Layer 0 thin `SKILL.md` stub.
    Skill,
    /// Deterministic capability contract (`compat.toml`).
    Compat,
    /// Declarative hook JSON and TOML files.
    Hooks,
    /// In-process JS/TS harness adapter files and templates.
    Adapters,
}

impl AssetGroup {
    /// Canonical lowercase label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Skill => "skill",
            Self::Compat => "compat",
            Self::Hooks => "hooks",
            Self::Adapters => "adapters",
        }
    }
}

/// One deterministically generated asset in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedAsset {
    /// Safe relative POSIX path beneath the target output directory.
    pub rel_path: &'static str,
    /// Asset category.
    pub group: AssetGroup,
    /// Associated harness slug, or `None` for cross-harness shared assets.
    pub harness: Option<&'static str>,
    /// Content format (`"markdown"`, `"toml"`, `"json"`, `"javascript"`, `"typescript"`).
    pub format: &'static str,
    /// Exact UTF-8 file contents.
    pub content: String,
}

/// Existing state of a generated asset path on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssetFileState {
    /// File does not exist.
    Missing,
    /// Non-symlink regular UTF-8 file.
    File(String),
    /// Symlink at destination or an intermediate directory under the output root.
    Symlink,
    /// Non-regular file or unreadable entry.
    NotAFile(String),
}

/// Filesystem boundary for writing and drift-checking generated assets.
pub trait AssetOutputPort {
    /// Read the existing state of `rel_path` beneath `root`, refusing symlinks.
    ///
    /// # Errors
    /// `BROT101` / `BROT201` on invalid path or I/O failure.
    fn read_asset(&self, root: &Path, rel_path: &str) -> Result<AssetFileState, BrotError>;

    /// Atomically write UTF-8 `content` to `rel_path` beneath `root`, creating
    /// parent directories as needed and refusing symlinks.
    ///
    /// # Errors
    /// `BROT101` / `BROT201` on invalid path, symlink refusal, or I/O failure.
    fn write_asset(&self, root: &Path, rel_path: &str, content: &str) -> Result<(), BrotError>;
}

/// Per-asset outcome emitted in [`GenerateReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AssetSyncStatus {
    /// Rendered to stdout without touching disk.
    Printed,
    /// Created as a new file under `--out`.
    Created,
    /// Replaced drifted file contents under `--out`.
    Updated,
    /// Existing file already matched generated bytes byte-for-byte.
    Unchanged,
    /// Existing file differed from generated bytes (`--check`).
    Drifted,
    /// Expected generated file was absent (`--check`).
    Missing,
}

impl AssetSyncStatus {
    /// Canonical lowercase label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Printed => "printed",
            Self::Created => "created",
            Self::Updated => "updated",
            Self::Unchanged => "unchanged",
            Self::Drifted => "drifted",
            Self::Missing => "missing",
        }
    }
}

/// One asset row inside [`GenerateReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GeneratedAssetEntry {
    /// Relative POSIX path under the target bundle root.
    pub path: &'static str,
    /// Asset category (`skill`, `compat`, `hooks`, `adapters`).
    pub group: &'static str,
    /// Harness slug when harness-specific.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<&'static str>,
    /// File format label.
    pub format: &'static str,
    /// Outcome (`printed`, `created`, `updated`, `unchanged`, `drifted`, `missing`).
    pub status: AssetSyncStatus,
    /// Byte length of the canonical generated content.
    pub bytes: usize,
    /// Full content (populated in `print` mode; omitted in `write`/`check` JSON).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

/// Machine-readable report for `brot skill generate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GenerateReport {
    /// JSON contract schema version (`1`).
    pub v: u8,
    /// Selected target layout (`plugin`, `cli`, `adapter-templates`).
    pub target: &'static str,
    /// Execution mode (`print`, `write`, `check`).
    pub mode: &'static str,
    /// Output directory path when `--out` was supplied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out_dir: Option<String>,
    /// `true` when all assets are in sync (or written/printed cleanly).
    pub in_sync: bool,
    /// Required capability tokens emitted into `compat.toml`.
    pub required_capabilities: Vec<&'static str>,
    /// Optional capability tokens emitted into `compat.toml`.
    pub optional_capabilities: Vec<&'static str>,
    /// Generated assets in canonical deterministic order.
    pub assets: Vec<GeneratedAssetEntry>,
}

// ---------------------------------------------------------------------------
// Single-source renderers
// ---------------------------------------------------------------------------

const SKILL_DESCRIPTION: &str = "Track what this session creates (worktrees, branches, PRs, out-of-repo scratch files, cloud resources) in the brot registry and clean it up safely through brot checks instead of raw git worktree remove, git branch -D, or gh pr close. Use whenever removing or cleaning up a git worktree, branch, PR, cloud resource, or session-created scratch file (including post-merge worktree/branch cleanup), verifying hook tracking, recording blockers, checking cleanup policy, restoring soft-deleted objects, adopting orphans, or writing the end-of-session report of outstanding artifacts. Not for removing ordinary in-repo build/cache outputs (dist/, target/, node_modules/), routine code edits, or general session loose ends such as unpushed commits or zombie jobs (session-loose-ends).";

const SKILL_INVARIANT: &str = "\
> **NEVER RAW-DELETE A TRACKED OBJECT.** Use `brot object clean` (for cloud
> objects, run only the user-approved printed delete command, then
> `brot object mark-cleaned`). Register untracked items first.";

const SKILL_FALLBACK: &str = "\
If `brot` is missing, tell the user to run
`cargo install --git https://github.com/smorinlabs/bitrot-sanitation.git --locked`
and stop registering (never keep a substitute registry in notes). If
`brot skill view -o table` fails, inspect `brot --version -o json` and
`brot --help`: you may run read-only checks and register, but withhold cleanup,
`--force-agent`, and `brot quarantine purge` until actual guidance loads.";

/// Render the canonical Layer 0 thin `SKILL.md` stub for `owner` from a single
/// authoritative source.
#[must_use]
pub fn render_skill_stub(owner: StubOwner) -> String {
    let (managed_by, origin_comment, bootstrap) = match owner {
        StubOwner::Cli => (
            "cli",
            r#"<!-- Installed by "brot skill install". Remove with "brot skill uninstall". -->"#,
            "Run `brot skill view -o table` and follow the guide and topic routing table it\n\
prints. Require actual loaded guide content before running cleanup,\n\
`--force-agent`, or `brot quarantine purge`.",
        ),
        StubOwner::Plugin => (
            "plugin",
            "<!-- Shipped by smorinlabs/bitrot-sanitation-skill. Manage via your harness plugin manager. -->",
            "Run `brot skill view -o table` and follow its guide and topic routing table.\n\
Once per session, verify `guide-v1` and `hook-v1` via\n\
`brot skill compat -o json` (or `brot --version -o json`); if a required\n\
capability is missing, report it. Require actual loaded guide content before\n\
running cleanup, `--force-agent`, or `brot quarantine purge`.",
        ),
    };
    format!(
        concat!(
            "---\n",
            "name: brot\n",
            "description: \"{desc}\"\n",
            "metadata:\n",
            "  brot-stub: \"{ver}\"\n",
            "  brot-managed-by: \"{managed_by}\"\n",
            "---\n",
            "{origin_comment}\n",
            "\n",
            "{invariant}\n",
            "\n",
            "{bootstrap}\n",
            "\n",
            "{fallback}\n",
        ),
        desc = SKILL_DESCRIPTION,
        ver = STUB_VERSION,
        managed_by = managed_by,
        origin_comment = origin_comment,
        invariant = SKILL_INVARIANT,
        bootstrap = bootstrap,
        fallback = SKILL_FALLBACK,
    )
}

/// Render the deterministic capability-based `compat.toml` (replacing hard
/// `<0.12.0` / `<0.13.0` semver caps with `guide-v1`, `hook-v1`, `hook-v2`).
#[must_use]
pub fn render_compat_toml() -> String {
    let format_list = |items: &[&str]| -> String {
        items
            .iter()
            .map(|s| format!("\"{s}\""))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "# Generated by `brot skill generate` — do not edit by hand.\n\
# Deterministic capability contract (no hard semver upper-cap).\n\
\n\
schema_version = {COMPAT_TOML_SCHEMA_VERSION}\n\
required_capabilities = [{}]\n\
optional_capabilities = [{}]\n",
        format_list(REQUIRED_PLUGIN_CAPABILITIES),
        format_list(OPTIONAL_PLUGIN_CAPABILITIES),
    )
}

struct DeclarativeHook {
    native_event: &'static str,
    cli_event: &'static str,
    matcher: Option<&'static str>,
}

const CLAUDE_HOOK_SPECS: &[DeclarativeHook] = &[
    DeclarativeHook {
        native_event: "SessionStart",
        cli_event: "session-start",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "SessionEnd",
        cli_event: "session-end",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "PreToolUse",
        cli_event: "pre-tool",
        matcher: Some("Bash|ExitWorktree"),
    },
    DeclarativeHook {
        native_event: "PostToolUse",
        cli_event: "post-tool-use",
        matcher: Some("Bash|Write|EnterWorktree|ExitWorktree"),
    },
    DeclarativeHook {
        native_event: "PostToolUseFailure",
        cli_event: "post-tool-use-failure",
        matcher: Some("Bash|Write|EnterWorktree|ExitWorktree"),
    },
    DeclarativeHook {
        native_event: "SubagentStart",
        cli_event: "subagent-start",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "SubagentStop",
        cli_event: "subagent-stop",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "PostCompact",
        cli_event: "post-compact",
        matcher: None,
    },
];

const CODEX_HOOK_SPECS: &[DeclarativeHook] = &[
    DeclarativeHook {
        native_event: "SessionStart",
        cli_event: "session-start",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "SessionEnd",
        cli_event: "session-end",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "PreToolUse",
        cli_event: "pre-tool",
        matcher: Some("Bash|apply_patch|mcp__codex_apps__github_update_pull_request"),
    },
    DeclarativeHook {
        native_event: "PostToolUse",
        cli_event: "post-tool-use",
        matcher: Some(
            "Bash|apply_patch|mcp__codex_apps__github_create_pull_request|mcp__codex_apps__github_update_pull_request",
        ),
    },
    DeclarativeHook {
        native_event: "SubagentStart",
        cli_event: "subagent-start",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "SubagentStop",
        cli_event: "subagent-stop",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "PostCompact",
        cli_event: "post-compact",
        matcher: None,
    },
];

const ANTIGRAVITY_HOOK_SPECS: &[DeclarativeHook] = &[
    DeclarativeHook {
        native_event: "SessionStart",
        cli_event: "session-start",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "PreToolUse",
        cli_event: "pre-tool",
        matcher: Some("run_command"),
    },
    DeclarativeHook {
        native_event: "PostToolUse",
        cli_event: "post-tool-use",
        matcher: Some("run_command|write_file|write_to_file"),
    },
    DeclarativeHook {
        native_event: "Stop",
        cli_event: "stop",
        matcher: None,
    },
];

const BORG1_HOOK_SPECS: &[DeclarativeHook] = &[
    DeclarativeHook {
        native_event: "SessionStart",
        cli_event: "session-start",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "SessionEnd",
        cli_event: "session-end",
        matcher: Some("*"),
    },
    DeclarativeHook {
        native_event: "PreToolUse",
        cli_event: "pre-tool",
        matcher: Some("Bash|Monitor"),
    },
    DeclarativeHook {
        native_event: "PostToolUse",
        cli_event: "post-tool-use",
        matcher: Some("Bash|Write"),
    },
];

const MUSE_HOOK_SPECS: &[DeclarativeHook] = &[
    DeclarativeHook {
        native_event: "SessionStart",
        cli_event: "session-start",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "SessionEnd",
        cli_event: "session-end",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "PreToolUse",
        cli_event: "pre-tool",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "PostToolUse",
        cli_event: "post-tool-use",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "PostToolUseFailure",
        cli_event: "post-tool-use-failure",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "SubagentStart",
        cli_event: "subagent-start",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "SubagentStop",
        cli_event: "subagent-stop",
        matcher: None,
    },
    DeclarativeHook {
        native_event: "PostCompact",
        cli_event: "post-compact",
        matcher: None,
    },
];

fn render_settings_hooks_json(harness_slug: &str, specs: &[DeclarativeHook]) -> String {
    let mut out = String::from("{\n  \"hooks\": {\n");
    for (idx, h) in specs.iter().enumerate() {
        let comma = if idx + 1 < specs.len() { "," } else { "" };
        let cmd = format!(
            "if command -v brot >/dev/null 2>&1; then brot hook {harness_slug} {}; fi",
            h.cli_event
        );
        let _ = writeln!(out, "    \"{}\": [", h.native_event);
        out.push_str("      {\n");
        if let Some(m) = h.matcher {
            let _ = writeln!(out, "        \"matcher\": \"{m}\",");
        }
        out.push_str("        \"hooks\": [\n");
        out.push_str("          {\n");
        out.push_str("            \"type\": \"command\",\n");
        let _ = writeln!(out, "            \"command\": \"{cmd}\"");
        out.push_str("          }\n");
        out.push_str("        ]\n");
        out.push_str("      }\n");
        let _ = writeln!(out, "    ]{comma}");
    }
    out.push_str("  }\n}\n");
    out
}

/// Render canonical Claude Code `hooks/hooks.json`.
#[must_use]
pub fn render_claude_hooks_json() -> String {
    render_settings_hooks_json("claude-code", CLAUDE_HOOK_SPECS)
}

/// Render canonical Codex `hooks/codex-hooks.json`.
#[must_use]
pub fn render_codex_hooks_json() -> String {
    render_settings_hooks_json("codex", CODEX_HOOK_SPECS)
}

/// Render canonical Antigravity `hooks/antigravity-hooks.json` (and root `hooks.json`).
#[must_use]
pub fn render_antigravity_hooks_json() -> String {
    let mut out = String::from("{\n  \"brot\": {\n");
    for (idx, h) in ANTIGRAVITY_HOOK_SPECS.iter().enumerate() {
        let comma = if idx + 1 < ANTIGRAVITY_HOOK_SPECS.len() {
            ","
        } else {
            ""
        };
        let cmd = format!(
            "if command -v brot >/dev/null 2>&1; then brot hook antigravity {}; else printf '{{}}\\\\n'; fi",
            h.cli_event
        );
        let _ = writeln!(out, "    \"{}\": [", h.native_event);
        if let Some(m) = h.matcher {
            out.push_str("      {\n");
            let _ = writeln!(out, "        \"matcher\": \"{m}\",");
            out.push_str("        \"hooks\": [\n");
            out.push_str("          {\n");
            out.push_str("            \"type\": \"command\",\n");
            let _ = writeln!(out, "            \"command\": \"{cmd}\"");
            out.push_str("          }\n");
            out.push_str("        ]\n");
            out.push_str("      }\n");
        } else {
            out.push_str("      {\n");
            out.push_str("        \"type\": \"command\",\n");
            let _ = writeln!(out, "        \"command\": \"{cmd}\"");
            out.push_str("      }\n");
        }
        let _ = writeln!(out, "    ]{comma}");
    }
    out.push_str("  }\n}\n");
    out
}

/// Render canonical Borg One `hooks/borg1-hooks.toml`.
#[must_use]
pub fn render_borg1_hooks_toml() -> String {
    let mut out = String::from(
        "# Borg One (borg1) hooks for brot.\n\
# Merge these tables into ~/.borg1/config.toml (user hooks, always loaded)\n\
# or <repo>/.borg1/config.toml (project hooks, loaded when the repo is trusted).\n\
#\n\
# All hooks use format = \"claude\" and fail open (exit 0 with empty stdout)\n\
# when brot is not on PATH.\n",
    );
    for h in BORG1_HOOK_SPECS {
        out.push('\n');
        if h.native_event == "SessionEnd" {
            out.push_str("# matcher = \"*\" ensures subagent_complete also fires SessionEnd.\n");
        }
        let _ = writeln!(out, "[[hooks.{}]]", h.native_event);
        let _ = writeln!(out, "name = \"brot-{}\"", h.cli_event);
        if let Some(m) = h.matcher {
            let _ = writeln!(out, "matcher = \"{m}\"");
        }
        out.push_str("format = \"claude\"\n");
        let _ = writeln!(
            out,
            "command = \"if command -v brot >/dev/null 2>&1; then brot hook borg1 {}; fi\"",
            h.cli_event
        );
    }
    out
}

/// Render canonical Muse `hooks/muse-hooks.json` — the declarative
/// `capabilities.hooks` fragment consumed by the companion plugin repo when
/// projecting hooks into `.muse-plugin/plugin.json` without overwriting
/// plugin-owned release version metadata from `plugin.meta.toml`.
#[must_use]
pub fn render_muse_hooks_json() -> String {
    let mut out = String::from("{\n  \"hooks\": [\n");
    for (idx, h) in MUSE_HOOK_SPECS.iter().enumerate() {
        let comma = if idx + 1 < MUSE_HOOK_SPECS.len() {
            ","
        } else {
            ""
        };
        out.push_str("    {\n");
        let _ = writeln!(out, "      \"id\": \"brot-{}\",", h.cli_event);
        let _ = writeln!(out, "      \"event\": \"{}\",", h.native_event);
        out.push_str("      \"command\": [\n");
        out.push_str("        \"brot\",\n");
        out.push_str("        \"hook\",\n");
        out.push_str("        \"muse\",\n");
        let _ = writeln!(out, "        \"{}\"", h.cli_event);
        out.push_str("      ],\n");
        out.push_str("      \"timeoutMs\": 5000\n");
        let _ = writeln!(out, "    }}{comma}");
    }
    out.push_str("  ]\n}\n");
    out
}

/// Canonical `"v": 2` thin-shim reference template for OpenCode (zero JS-side
/// `clearedFrom` or multi-instance ownership maps; delegates state to SQLite
/// via `sessions.instance_id`, allocating one `instanceId` per `setup()` call
/// and requiring explicit scope on shutdown).
#[must_use]
pub fn render_opencode_v2_template() -> String {
    r#"// Generated by `brot skill generate --target adapter-templates` — canonical OpenCode v2 thin-shim template.
// Sends structured `"v": 2` envelopes with a per-`setup()` `instance_id` so SQLite owns
// multi-instance deduplication, `clearedFrom` lineage (`sessions_instance_cwd`), and
// explicit-scope instance/directory shutdown.

import { randomUUID } from "node:crypto";
import { spawn } from "node:child_process";
import path from "node:path";

export function createBrotHookV2(instanceId = randomUUID()) {
  function sendHookV2(event, envelope, wait = false) {
    const payload = JSON.stringify({
      v: 2,
      event,
      instance_id: instanceId,
      pid: process.pid,
      ...envelope,
    });
    return new Promise((resolve) => {
      try {
        const p = spawn("brot", ["hook", "opencode", event], {
          stdio: ["pipe", wait ? "pipe" : "ignore", "ignore"],
        });
        let out = "";
        p.on("error", () => resolve(""));
        if (wait && p.stdout) p.stdout.on("data", (d) => (out += d));
        p.on("close", () => resolve(wait ? out : ""));
        p.stdin?.on("error", () => {});
        p.stdin?.end(payload);
      } catch {
        resolve("");
      }
    });
  }

  function buildSessionCreatedV2(session, cwd, synthetic = false) {
    return {
      v: 2,
      session,
      instance_id: instanceId,
      cwd,
      pid: process.pid,
      event: "session-created",
      evidence: { source: "startup", synthetic },
      harness_fields: {},
    };
  }

  function buildShutdownV2(scope, cwd) {
    if (scope === "directory") {
      if (typeof cwd !== "string" || !path.isAbsolute(cwd)) {
        throw new Error("directory shutdown requires an absolute cwd");
      }
      return {
        v: 2,
        instance_id: instanceId,
        cwd,
        pid: process.pid,
        event: "location-shutdown",
        evidence: { scope: "directory", reason: "shutdown" },
        harness_fields: {},
      };
    }
    if (scope === "instance") {
      return {
        v: 2,
        instance_id: instanceId,
        pid: process.pid,
        event: "location-shutdown",
        evidence: { scope: "instance", reason: "shutdown" },
        harness_fields: {},
      };
    }
    throw new Error(`unsupported shutdown scope: ${String(scope)}`);
  }

  return { instanceId, sendHookV2, buildSessionCreatedV2, buildShutdownV2 };
}
"#
    .to_owned()
}

/// Canonical `"v": 2` thin-shim reference template for Pi (`@earendil-works/pi`).
#[must_use]
pub fn render_pi_v2_template() -> String {
    r#"// Generated by `brot skill generate --target adapter-templates` — canonical Pi v2 thin-shim template.
// Emits structured `"v": 2` envelopes to `brot hook pi <event>` with explicit `evidence` and `harness_fields`.

import { randomUUID } from "node:crypto";
import { spawn } from "node:child_process";

const INSTANCE_ID = randomUUID();

export interface HookEnvelopeV2 {
  v: 2;
  session?: string;
  instance_id?: string;
  call_id?: string;
  cwd?: string;
  pid?: number;
  event: string;
  evidence?: Record<string, unknown>;
  harness_fields?: Record<string, unknown>;
}

export function buildEnvelopeV2(
  event: string,
  fields: Omit<HookEnvelopeV2, "v" | "event" | "instance_id" | "pid">,
): HookEnvelopeV2 {
  return {
    v: 2,
    event,
    instance_id: INSTANCE_ID,
    pid: process.pid,
    ...fields,
  };
}

export function runPiHookV2(envelope: HookEnvelopeV2, wait: boolean): Promise<string> {
  const input = JSON.stringify(envelope);
  return new Promise((resolve) => {
    try {
      const p = spawn("brot", ["hook", "pi", envelope.event], {
        stdio: ["pipe", wait ? "pipe" : "ignore", "ignore"],
      });
      let out = "";
      p.on("error", () => resolve(""));
      if (wait && p.stdout) p.stdout.on("data", (d) => (out += d.toString()));
      p.on("close", () => resolve(wait ? out : ""));
      p.stdin?.on("error", () => {});
      p.stdin?.end(input);
    } catch {
      resolve("");
    }
  });
}
"#
    .to_owned()
}

/// Canonical `"v": 2` thin-shim reference template for DeepSeek Harness (`dsh`).
#[must_use]
pub fn render_deepseek_v2_template() -> String {
    r#"// Generated by `brot skill generate --target adapter-templates` — canonical DeepSeek Harness v2 thin-shim template.
// Emits structured `"v": 2` envelopes to `brot hook deepseek-harness <event>` outside the workspace sandbox.

import { randomUUID } from "node:crypto";
import { spawn } from "node:child_process";

const INSTANCE_ID = randomUUID();

export function buildDshEnvelopeV2(event, fields) {
  return {
    v: 2,
    event,
    instance_id: INSTANCE_ID,
    pid: process.pid,
    ...fields,
  };
}

export function runDshHookV2(envelope, wait = false) {
  const input = JSON.stringify(envelope);
  return new Promise((resolve) => {
    try {
      const p = spawn("brot", ["hook", "deepseek-harness", envelope.event], {
        stdio: ["pipe", wait ? "pipe" : "ignore", "ignore"],
      });
      let out = "";
      p.on("error", () => resolve(""));
      if (wait && p.stdout) p.stdout.on("data", (d) => (out += d));
      p.on("close", () => resolve(wait ? out : ""));
      p.stdin?.on("error", () => {});
      p.stdin?.end(input);
    } catch {
      resolve("");
    }
  });
}
"#
    .to_owned()
}

/// Generate the canonical deterministic asset bundle for `target`, optionally
/// filtered by `groups` and `harnesses` (empty slices select all).
#[must_use]
pub fn generate_assets(
    target: AssetTarget,
    groups: &[AssetGroup],
    harnesses: &[Harness],
) -> Vec<GeneratedAsset> {
    let all = match target {
        AssetTarget::Plugin => vec![
            GeneratedAsset {
                rel_path: "skills/brot/SKILL.md",
                group: AssetGroup::Skill,
                harness: None,
                format: "markdown",
                content: render_skill_stub(StubOwner::Plugin),
            },
            GeneratedAsset {
                rel_path: "compat.toml",
                group: AssetGroup::Compat,
                harness: None,
                format: "toml",
                content: render_compat_toml(),
            },
            GeneratedAsset {
                rel_path: "hooks/hooks.json",
                group: AssetGroup::Hooks,
                harness: Some("claude-code"),
                format: "json",
                content: render_claude_hooks_json(),
            },
            GeneratedAsset {
                rel_path: "hooks/codex-hooks.json",
                group: AssetGroup::Hooks,
                harness: Some("codex"),
                format: "json",
                content: render_codex_hooks_json(),
            },
            GeneratedAsset {
                rel_path: "hooks/antigravity-hooks.json",
                group: AssetGroup::Hooks,
                harness: Some("antigravity"),
                format: "json",
                content: render_antigravity_hooks_json(),
            },
            GeneratedAsset {
                rel_path: "hooks.json",
                group: AssetGroup::Hooks,
                harness: Some("antigravity"),
                format: "json",
                content: render_antigravity_hooks_json(),
            },
            GeneratedAsset {
                rel_path: "hooks/borg1-hooks.toml",
                group: AssetGroup::Hooks,
                harness: Some("borg1"),
                format: "toml",
                content: render_borg1_hooks_toml(),
            },
            GeneratedAsset {
                rel_path: "hooks/muse-hooks.json",
                group: AssetGroup::Hooks,
                harness: Some("muse"),
                format: "json",
                content: render_muse_hooks_json(),
            },
            GeneratedAsset {
                rel_path: "opencode/brot.js",
                group: AssetGroup::Adapters,
                harness: Some("opencode"),
                format: "javascript",
                content: OPENCODE_BROT_JS_PLUGIN.to_owned(),
            },
        ],
        AssetTarget::Cli => vec![
            GeneratedAsset {
                rel_path: "skills/brot/SKILL.md",
                group: AssetGroup::Skill,
                harness: None,
                format: "markdown",
                content: render_skill_stub(StubOwner::Cli),
            },
            GeneratedAsset {
                rel_path: "hooks/claude_hooks.json",
                group: AssetGroup::Hooks,
                harness: Some("claude-code"),
                format: "json",
                content: render_claude_hooks_json(),
            },
            GeneratedAsset {
                rel_path: "hooks/codex_hooks.json",
                group: AssetGroup::Hooks,
                harness: Some("codex"),
                format: "json",
                content: render_codex_hooks_json(),
            },
            GeneratedAsset {
                rel_path: "hooks/antigravity_hooks.json",
                group: AssetGroup::Hooks,
                harness: Some("antigravity"),
                format: "json",
                content: render_antigravity_hooks_json(),
            },
            GeneratedAsset {
                rel_path: "opencode/brot.js",
                group: AssetGroup::Adapters,
                harness: Some("opencode"),
                format: "javascript",
                content: OPENCODE_BROT_JS_CLI.to_owned(),
            },
        ],
        AssetTarget::AdapterTemplates => vec![
            GeneratedAsset {
                rel_path: "opencode/brot.v2.template.js",
                group: AssetGroup::Adapters,
                harness: Some("opencode"),
                format: "javascript",
                content: render_opencode_v2_template(),
            },
            GeneratedAsset {
                rel_path: "pi/brot.v2.template.ts",
                group: AssetGroup::Adapters,
                harness: Some("pi"),
                format: "typescript",
                content: render_pi_v2_template(),
            },
            GeneratedAsset {
                rel_path: "deepseek-harness/brot.v2.template.mjs",
                group: AssetGroup::Adapters,
                harness: Some("deepseek-harness"),
                format: "javascript",
                content: render_deepseek_v2_template(),
            },
        ],
    };

    all.into_iter()
        .filter(|a| groups.is_empty() || groups.contains(&a.group))
        .filter(|a| {
            harnesses.is_empty()
                || a.harness
                    .is_none_or(|slug| harnesses.iter().any(|h| h.as_str() == slug))
        })
        .collect()
}

/// Validate that a relative generated asset path is strictly contained beneath
/// the target root (no leading slash, no `..` or `.`, no backslashes, no
/// control characters).
///
/// # Errors
/// `BROT201` if `rel_path` violates containment rules.
pub fn validate_rel_path(rel_path: &str) -> Result<(), BrotError> {
    if rel_path.is_empty()
        || rel_path.starts_with('/')
        || rel_path.ends_with('/')
        || rel_path.contains('\\')
        || rel_path.chars().any(char::is_control)
    {
        return Err(BrotError::new(
            ErrorCode::Usage,
            format!("invalid generated asset path '{rel_path}'"),
        ));
    }
    for segment in rel_path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(BrotError::new(
                ErrorCode::Usage,
                format!("generated asset path '{rel_path}' contains forbidden segment"),
            ));
        }
    }
    Ok(())
}

/// Build a read-only stdout preview [`GenerateReport`] (`mode = "print"`).
#[must_use]
pub fn run_generate_print(
    target: AssetTarget,
    groups: &[AssetGroup],
    harnesses: &[Harness],
) -> GenerateReport {
    let assets = generate_assets(target, groups, harnesses)
        .into_iter()
        .map(|a| GeneratedAssetEntry {
            path: a.rel_path,
            group: a.group.as_str(),
            harness: a.harness,
            format: a.format,
            status: AssetSyncStatus::Printed,
            bytes: a.content.len(),
            content: Some(a.content),
        })
        .collect();
    GenerateReport {
        v: GENERATE_JSON_SCHEMA_V1,
        target: target.as_str(),
        mode: "print",
        out_dir: None,
        in_sync: true,
        required_capabilities: REQUIRED_PLUGIN_CAPABILITIES.to_vec(),
        optional_capabilities: OPTIONAL_PLUGIN_CAPABILITIES.to_vec(),
        assets,
    }
}

/// Write generated assets one-way into `out_dir` through `port` (`mode = "write"`).
///
/// # Errors
/// `BROT101` / `BROT201` if any destination is a symlink, non-regular file, or
/// fails to write.
pub fn run_generate_write(
    port: &dyn AssetOutputPort,
    out_dir: &Path,
    target: AssetTarget,
    groups: &[AssetGroup],
    harnesses: &[Harness],
) -> Result<GenerateReport, BrotError> {
    let generated = generate_assets(target, groups, harnesses);
    let mut entries = Vec::with_capacity(generated.len());
    for asset in generated {
        validate_rel_path(asset.rel_path)?;
        let status = match port.read_asset(out_dir, asset.rel_path)? {
            AssetFileState::Missing => {
                port.write_asset(out_dir, asset.rel_path, &asset.content)?;
                AssetSyncStatus::Created
            }
            AssetFileState::File(existing) if existing == asset.content => {
                AssetSyncStatus::Unchanged
            }
            AssetFileState::File(_) => {
                port.write_asset(out_dir, asset.rel_path, &asset.content)?;
                AssetSyncStatus::Updated
            }
            AssetFileState::Symlink => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!(
                        "refusing to write generated asset '{}' through a symlink",
                        asset.rel_path
                    ),
                ));
            }
            AssetFileState::NotAFile(why) => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!(
                        "refusing to write generated asset '{}': {why}",
                        asset.rel_path
                    ),
                ));
            }
        };
        entries.push(GeneratedAssetEntry {
            path: asset.rel_path,
            group: asset.group.as_str(),
            harness: asset.harness,
            format: asset.format,
            status,
            bytes: asset.content.len(),
            content: None,
        });
    }
    Ok(GenerateReport {
        v: GENERATE_JSON_SCHEMA_V1,
        target: target.as_str(),
        mode: "write",
        out_dir: Some(out_dir.display().to_string()),
        in_sync: true,
        required_capabilities: REQUIRED_PLUGIN_CAPABILITIES.to_vec(),
        optional_capabilities: OPTIONAL_PLUGIN_CAPABILITIES.to_vec(),
        assets: entries,
    })
}

/// Strictly read-only drift check comparing generated assets against `out_dir`
/// (`mode = "check"`). Sets `in_sync = false` when any asset is missing or
/// drifted.
///
/// # Errors
/// `BROT101` / `BROT201` if a destination is a symlink or unreadable non-file.
pub fn run_generate_check(
    port: &dyn AssetOutputPort,
    out_dir: &Path,
    target: AssetTarget,
    groups: &[AssetGroup],
    harnesses: &[Harness],
) -> Result<GenerateReport, BrotError> {
    let generated = generate_assets(target, groups, harnesses);
    let mut entries = Vec::with_capacity(generated.len());
    let mut in_sync = true;
    for asset in generated {
        validate_rel_path(asset.rel_path)?;
        let status = match port.read_asset(out_dir, asset.rel_path)? {
            AssetFileState::Missing => {
                in_sync = false;
                AssetSyncStatus::Missing
            }
            AssetFileState::File(existing) if existing == asset.content => {
                AssetSyncStatus::Unchanged
            }
            AssetFileState::File(_) => {
                in_sync = false;
                AssetSyncStatus::Drifted
            }
            AssetFileState::Symlink => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!(
                        "refusing to inspect generated asset '{}' through a symlink",
                        asset.rel_path
                    ),
                ));
            }
            AssetFileState::NotAFile(why) => {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!("cannot inspect generated asset '{}': {why}", asset.rel_path),
                ));
            }
        };
        entries.push(GeneratedAssetEntry {
            path: asset.rel_path,
            group: asset.group.as_str(),
            harness: asset.harness,
            format: asset.format,
            status,
            bytes: asset.content.len(),
            content: None,
        });
    }
    Ok(GenerateReport {
        v: GENERATE_JSON_SCHEMA_V1,
        target: target.as_str(),
        mode: "check",
        out_dir: Some(out_dir.display().to_string()),
        in_sync,
        required_capabilities: REQUIRED_PLUGIN_CAPABILITIES.to_vec(),
        optional_capabilities: OPTIONAL_PLUGIN_CAPABILITIES.to_vec(),
        assets: entries,
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use super::*;
    use crate::skill::catalog::{
        ANTIGRAVITY_HOOKS_JSON, CLAUDE_HOOKS_JSON, CODEX_HOOKS_JSON, MAX_STUB_LINES,
        THIN_STUB_CLI_MD, THIN_STUB_PLUGIN_MD,
    };

    #[derive(Default)]
    struct MemAssetPort {
        files: RefCell<BTreeMap<String, AssetFileState>>,
    }

    impl AssetOutputPort for MemAssetPort {
        fn read_asset(&self, _root: &Path, rel_path: &str) -> Result<AssetFileState, BrotError> {
            Ok(self
                .files
                .borrow()
                .get(rel_path)
                .cloned()
                .unwrap_or(AssetFileState::Missing))
        }

        fn write_asset(
            &self,
            _root: &Path,
            rel_path: &str,
            content: &str,
        ) -> Result<(), BrotError> {
            self.files.borrow_mut().insert(
                rel_path.to_owned(),
                AssetFileState::File(content.to_owned()),
            );
            Ok(())
        }
    }

    #[test]
    fn generated_stubs_and_hook_jsons_match_embedded_catalog_byte_for_byte() {
        assert_eq!(render_skill_stub(StubOwner::Cli), THIN_STUB_CLI_MD);
        assert_eq!(render_skill_stub(StubOwner::Plugin), THIN_STUB_PLUGIN_MD);
        assert!(render_skill_stub(StubOwner::Plugin).lines().count() <= MAX_STUB_LINES);
        assert!(
            !THIN_STUB_PLUGIN_MD.contains("../../compat.toml"),
            "plugin stub must replace LLM semver check against ../../compat.toml"
        );
        assert!(
            THIN_STUB_PLUGIN_MD.contains("guide-v1")
                && THIN_STUB_PLUGIN_MD.contains("hook-v1")
                && THIN_STUB_PLUGIN_MD.contains("brot skill compat -o json")
        );

        assert_eq!(render_claude_hooks_json(), CLAUDE_HOOKS_JSON);
        assert_eq!(render_codex_hooks_json(), CODEX_HOOKS_JSON);
        assert_eq!(render_antigravity_hooks_json(), ANTIGRAVITY_HOOKS_JSON);
    }

    #[test]
    fn generated_compat_toml_borg1_toml_and_muse_json_are_valid_and_cap_free() {
        let compat = render_compat_toml();
        assert!(compat.contains("schema_version = 1"));
        assert!(compat.contains("required_capabilities = [\"guide-v1\", \"hook-v1\"]"));
        assert!(compat.contains("optional_capabilities = [\"hook-v2\"]"));
        assert!(!compat.contains("<0.12.0") && !compat.contains("<0.13.0"));

        let borg = render_borg1_hooks_toml();
        assert!(borg.contains("[[hooks.SessionStart]]"));
        assert!(borg.contains("[[hooks.SessionEnd]]"));
        assert!(borg.contains("matcher = \"*\""));
        assert!(borg.contains("matcher = \"Bash|Monitor\""));
        assert!(borg.contains("matcher = \"Bash|Write\""));

        let muse: serde_json::Value =
            serde_json::from_str(&render_muse_hooks_json()).expect("valid Muse hooks JSON");
        let hooks = muse["hooks"].as_array().expect("hooks array");
        assert_eq!(hooks.len(), 8);
        assert_eq!(hooks[0]["id"], "brot-session-start");
        assert_eq!(hooks[0]["event"], "SessionStart");
        assert_eq!(hooks[0]["timeoutMs"], 5000);
    }

    #[test]
    fn write_and_check_round_trip_detects_missing_unchanged_and_drifted() {
        let port = MemAssetPort::default();
        let root = Path::new("/tmp/fake-plugin");

        // Initial check sees every asset missing.
        let before = run_generate_check(&port, root, AssetTarget::Plugin, &[], &[]).unwrap();
        assert!(!before.in_sync);
        assert!(
            before
                .assets
                .iter()
                .all(|a| a.status == AssetSyncStatus::Missing)
        );

        // Write creates all assets.
        let written = run_generate_write(&port, root, AssetTarget::Plugin, &[], &[]).unwrap();
        assert!(written.in_sync);
        assert!(
            written
                .assets
                .iter()
                .all(|a| a.status == AssetSyncStatus::Created)
        );

        // Second write is idempotent (unchanged).
        let second = run_generate_write(&port, root, AssetTarget::Plugin, &[], &[]).unwrap();
        assert!(second.in_sync);
        assert!(
            second
                .assets
                .iter()
                .all(|a| a.status == AssetSyncStatus::Unchanged)
        );

        // Check now passes in_sync.
        let clean = run_generate_check(&port, root, AssetTarget::Plugin, &[], &[]).unwrap();
        assert!(clean.in_sync);
        assert!(
            clean
                .assets
                .iter()
                .all(|a| a.status == AssetSyncStatus::Unchanged)
        );

        // Drift one file -> check reports drifted and in_sync = false without mutating.
        port.files.borrow_mut().insert(
            "compat.toml".to_owned(),
            AssetFileState::File("brot = \">=0.12.0, <0.13.0\"\n".to_owned()),
        );
        let drifted = run_generate_check(&port, root, AssetTarget::Plugin, &[], &[]).unwrap();
        assert!(!drifted.in_sync);
        let compat_row = drifted
            .assets
            .iter()
            .find(|a| a.path == "compat.toml")
            .expect("compat row");
        assert_eq!(compat_row.status, AssetSyncStatus::Drifted);

        // Re-running write repairs only compat.toml.
        let repaired = run_generate_write(&port, root, AssetTarget::Plugin, &[], &[]).unwrap();
        assert_eq!(
            repaired
                .assets
                .iter()
                .find(|a| a.path == "compat.toml")
                .unwrap()
                .status,
            AssetSyncStatus::Updated
        );
    }

    #[test]
    fn validate_rel_path_rejects_traversal_and_symlinks_fail_closed() {
        for bad in [
            "",
            "/abs",
            "../escape",
            "a/../b",
            "a\\b",
            "a/\0b",
            "a/./b",
            "a/",
        ] {
            assert!(
                validate_rel_path(bad).is_err(),
                "expected reject for {bad:?}"
            );
        }
        assert!(validate_rel_path("skills/brot/SKILL.md").is_ok());

        let port = MemAssetPort::default();
        port.files
            .borrow_mut()
            .insert("compat.toml".to_owned(), AssetFileState::Symlink);
        assert!(
            run_generate_write(&port, Path::new("/tmp/p"), AssetTarget::Plugin, &[], &[]).is_err()
        );
        assert!(
            run_generate_check(&port, Path::new("/tmp/p"), AssetTarget::Plugin, &[], &[]).is_err()
        );
    }

    #[test]
    fn adapter_templates_target_emits_v2_templates_for_in_process_harnesses() {
        let report = run_generate_print(AssetTarget::AdapterTemplates, &[], &[]);
        assert_eq!(report.v, 1);
        assert_eq!(report.target, "adapter-templates");
        assert_eq!(report.assets.len(), 3);
        let paths: Vec<&str> = report.assets.iter().map(|a| a.path).collect();
        assert_eq!(
            paths,
            vec![
                "opencode/brot.v2.template.js",
                "pi/brot.v2.template.ts",
                "deepseek-harness/brot.v2.template.mjs",
            ]
        );
        for a in &report.assets {
            let content = a.content.as_deref().expect("print includes content");
            assert!(content.contains("v: 2"), "{}", a.path);
            assert!(content.contains("instance_id"), "{}", a.path);
        }
        let oc = report
            .assets
            .iter()
            .find(|a| a.path == "opencode/brot.v2.template.js")
            .unwrap()
            .content
            .as_deref()
            .unwrap();
        assert!(oc.contains("createBrotHookV2(instanceId = randomUUID())"));
        assert!(!oc.contains("const INSTANCE_ID = randomUUID()"));
        assert!(oc.contains("buildShutdownV2(scope, cwd)"));
        assert!(oc.contains("path.isAbsolute(cwd)"));
    }
}
