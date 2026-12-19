//! Embedded progressive-disclosure guide catalog and canonical templates.

use serde::Serialize;

/// Ownership stub version stamped into `SKILL.md` frontmatter
/// (`metadata.brot-stub`).
pub const STUB_VERSION: &str = "1";

/// Maximum allowed line count for Layer 0 thin `SKILL.md` stubs.
pub const MAX_STUB_LINES: usize = 25;

/// Maximum allowed line count for the Layer 1 static overview (`overview.md`).
pub const MAX_OVERVIEW_LINES: usize = 100;

/// Layer 0 thin `SKILL.md` stub written by `brot skill install`.
pub const THIN_STUB_CLI_MD: &str = include_str!("templates/skill_stub_cli.md");

/// Layer 0 thin `SKILL.md` stub shipped by `smorinlabs/bitrot-sanitation-skill`.
pub const THIN_STUB_PLUGIN_MD: &str = include_str!("templates/skill_stub_plugin.md");

/// Canonical OpenCode V2 plugin JavaScript with `// brot-managed: v1` header.
pub const OPENCODE_BROT_JS: &str = include_str!("templates/opencode_brot.js");

/// Canonical Claude Code hook declarations (`hooks/hooks.json`).
pub const CLAUDE_HOOKS_JSON: &str = include_str!("templates/claude_hooks.json");

/// Canonical Codex hook declarations (`hooks/codex-hooks.json`).
pub const CODEX_HOOKS_JSON: &str = include_str!("templates/codex_hooks.json");

/// Canonical Antigravity hook declarations (`hooks/antigravity-hooks.json`).
pub const ANTIGRAVITY_HOOKS_JSON: &str = include_str!("templates/antigravity_hooks.json");

/// Layer 1 overview markdown (`brot skill view --static`).
pub const OVERVIEW_MD: &str = include_str!("topics/overview.md");

/// One static Layer 2 topic compiled into the `brot` binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopicSpec {
    /// Kebab-case slug accepted by `brot skill view <slug>`.
    pub slug: &'static str,
    /// Human-readable title.
    pub title: &'static str,
    /// One-line description for `brot skill list`.
    pub summary: &'static str,
    /// Trigger cue explaining when an agent should load this topic.
    pub when_to_read: &'static str,
    /// Search/suggestion keywords.
    pub keywords: &'static [&'static str],
    /// Markdown body compiled into the binary.
    pub body: &'static str,
}

/// Machine-readable topic summary emitted in `brot skill list` and
/// `brot skill view -o json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TopicSummary {
    /// Kebab-case slug.
    pub slug: &'static str,
    /// Human-readable title.
    pub title: &'static str,
    /// One-line summary.
    pub summary: &'static str,
    /// Trigger cue explaining when to read this topic.
    pub when_to_read: &'static str,
}

impl From<&TopicSpec> for TopicSummary {
    fn from(spec: &TopicSpec) -> Self {
        Self {
            slug: spec.slug,
            title: spec.title,
            summary: spec.summary,
            when_to_read: spec.when_to_read,
        }
    }
}

/// Every Layer 2 topic in canonical deterministic display order (R7.11).
pub const TOPICS: &[TopicSpec] = &[
    TopicSpec {
        slug: "registration",
        title: "Registration and status",
        summary: "Manual object registration, needs_validation, status queries, and session linking",
        when_to_read: "Registering objects hooks missed, checking needs_validation, inspecting status, or linking sessions",
        keywords: &["register", "status", "validate", "session", "link"],
        body: include_str!("topics/registration.md"),
    },
    TopicSpec {
        slug: "blockers",
        title: "Blockers",
        summary: "Checked blockers, free-text agent blockers, evaluation, and resolution",
        when_to_read: "Recording what must happen before cleanup, evaluating checked blockers, or resolving agent blockers",
        keywords: &["blocker", "blocked", "evaluate", "resolve", "condition"],
        body: include_str!("topics/blockers.md"),
    },
    TopicSpec {
        slug: "cleanup",
        title: "Cleanup, policy, refusals, restore, and adoption",
        summary: "Dry-run plans, [clean] policy, delete modes, refusals (BROT502-BROT505), restore, adopt, and purge",
        when_to_read: "Planning or running brot object clean, applying [clean] policy, handling refusals, restoring, adopting orphans, or purging",
        keywords: &[
            "clean",
            "policy",
            "refusal",
            "override",
            "restore",
            "adopt",
            "purge",
            "quarantine",
            "worktree",
            "branch",
        ],
        body: include_str!("topics/cleanup.md"),
    },
    TopicSpec {
        slug: "degraded-modes",
        title: "Degraded modes and hook diagnostics",
        summary: "Handling missing brot, uninitialized DB, hook failures, and degraded operation",
        when_to_read: "Diagnosing missing brot, uninitialized or outdated DB, non-firing hooks, or registration errors",
        keywords: &[
            "degraded", "doctor", "hooks", "missing", "database", "broken",
        ],
        body: include_str!("topics/degraded_modes.md"),
    },
    TopicSpec {
        slug: "end-report",
        title: "End-of-session report",
        summary: "Checklist for outstanding objects, orphaned items, and held quarantine items",
        when_to_read: "Wrapping up a session, writing a handoff, or reporting outstanding tracked objects",
        keywords: &["end", "report", "handoff", "wrap", "summary", "orphan"],
        body: include_str!("topics/end_report.md"),
    },
    TopicSpec {
        slug: "rules",
        title: "Hook capture, guard, and parse rules",
        summary: "Inspecting and explaining built-in and custom capture/guard hook rules",
        when_to_read: "Checking why a command was auto-captured or blocked by [guard], or inspecting custom rules",
        keywords: &["rule", "rules", "guard", "capture", "custom", "explain"],
        body: include_str!("topics/rules.md"),
    },
    TopicSpec {
        slug: "cloud",
        title: "Cloud resources",
        summary: "Registering, print-cleaning, checking, and marking cleaned cloud resources",
        when_to_read: "Tracking cloud resources with --delete-command, --check-command, or brot object mark-cleaned",
        keywords: &["cloud", "gcp", "aws", "delete-command", "check-command"],
        body: include_str!("topics/cloud.md"),
    },
];

/// Exact topic lookup by slug (R3.10: no automatic prefix abbreviation).
#[must_use]
pub fn find_topic(slug: &str) -> Option<&'static TopicSpec> {
    TOPICS.iter().find(|topic| topic.slug == slug)
}

/// Suggest the closest valid topic slug for an unrecognized input (R7.9).
#[must_use]
pub fn suggest_topic(input: &str) -> Option<&'static str> {
    let needle = input.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }

    // 1. Exact keyword or case-insensitive slug match.
    for topic in TOPICS {
        if topic.slug.eq_ignore_ascii_case(&needle)
            || topic
                .keywords
                .iter()
                .any(|kw| kw.eq_ignore_ascii_case(&needle))
        {
            return Some(topic.slug);
        }
    }

    // 2. Nearest slug by Levenshtein edit distance (bounded by 3).
    let mut best: Option<(&'static str, usize)> = None;
    for topic in TOPICS {
        let dist = levenshtein(&needle, topic.slug);
        if dist <= 3 && best.is_none_or(|(_, d)| dist < d) {
            best = Some((topic.slug, dist));
        }
    }
    if let Some((slug, _)) = best {
        return Some(slug);
    }

    // 3. Substring match on slug for phrases like "degraded" -> "degraded-modes".
    TOPICS
        .iter()
        .find(|topic| topic.slug.contains(&needle))
        .map(|topic| topic.slug)
}

fn levenshtein(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let n = b_chars.len();
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0; n + 1];
    for (i, ac) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        for (j, bc) in b_chars.iter().enumerate() {
            let cost = usize::from(ac != bc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

/// Compact read-only live environment snapshot prepended to the Layer 1
/// overview (omitted under `--static`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveEnvironmentSummary {
    /// Installed `brot` version.
    pub version: String,
    /// `ok` or `invalid` (fail-open when config fails to parse/validate).
    pub config_status: String,
    /// Config diagnostic when `config_status != "ok"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_warning: Option<String>,
    /// Effective `[clean] policy` when config loaded cleanly.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clean_policy: Option<String>,
    /// Effective default delete mode (`[delete] mode`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delete_mode: Option<String>,
    /// Effective `[guard] mode` (or `"disabled"` when `guard.enabled = false`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guard_mode: Option<String>,
    /// Local DB state (`ready`, `missing`, `unreadable`).
    pub db_status: String,
    /// Actionable hint when `db_status != "ready"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub db_note: Option<String>,
    /// Current detected harness when invoked inside an agent session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Compact hook summary for the detected harness.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hooks: Option<String>,
}

impl LiveEnvironmentSummary {
    /// Render the compact ~6-line markdown environment block.
    #[must_use]
    pub fn render_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("## Environment snapshot\n\n");
        out.push_str(&format!("- **brot:** `{}`\n", self.version));
        if self.config_status == "ok" {
            let policy = self.clean_policy.as_deref().unwrap_or("auto");
            let delete_mode = self.delete_mode.as_deref().unwrap_or("quarantine");
            let guard = self.guard_mode.as_deref().unwrap_or("off");
            out.push_str(&format!(
                "- **Policy & modes:** `[clean] policy = {policy}` · default `[delete] mode = {delete_mode}` · `[guard] = {guard}`\n"
            ));
        } else {
            let warn = self
                .config_warning
                .as_deref()
                .unwrap_or("run 'brot config validate'");
            out.push_str(&format!(
                "- **Config:** `{}` ({warn})\n",
                self.config_status
            ));
        }
        if let Some(note) = &self.db_note {
            out.push_str(&format!("- **Database:** `{}` ({note})\n", self.db_status));
        } else {
            out.push_str(&format!("- **Database:** `{}`\n", self.db_status));
        }
        if let (Some(harness), Some(hooks)) = (&self.harness, &self.hooks) {
            out.push_str(&format!("- **Harness hooks (`{harness}`):** {hooks}\n"));
        }
        out.push_str(
            "- *Snapshot as of this call; always run `brot object clean <obj> --dry-run` before mutating.*\n",
        );
        out
    }
}

/// Insert the compact live environment block cleanly beneath the `# brot`
/// title of [`OVERVIEW_MD`].
#[must_use]
pub fn render_overview_with_live_header(env: &LiveEnvironmentSummary) -> String {
    let header = env.render_markdown();
    if let Some((first, rest)) = OVERVIEW_MD.split_once("\n\n") {
        format!("{first}\n\n{header}\n{rest}")
    } else {
        format!("{header}\n{OVERVIEW_MD}")
    }
}

/// Render the full static guide (Layer 1 overview followed by every Layer 2
/// topic in canonical order) for `brot skill view --all`.
#[must_use]
pub fn render_all_static() -> String {
    let mut out = String::from(OVERVIEW_MD.trim_end());
    for topic in TOPICS {
        out.push_str("\n\n---\n\n");
        out.push_str(topic.body.trim_end());
    }
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn thin_stubs_stay_within_line_budget_and_share_body() {
        for (name, stub) in [("cli", THIN_STUB_CLI_MD), ("plugin", THIN_STUB_PLUGIN_MD)] {
            let lines = stub.lines().count();
            assert!(
                lines <= MAX_STUB_LINES,
                "{name} stub has {lines} lines (budget <= {MAX_STUB_LINES})"
            );
            assert!(
                stub.contains(&format!("brot-stub: \"{STUB_VERSION}\"")),
                "{name} stub missing brot-stub marker"
            );
            assert!(
                stub.contains("brot skill view"),
                "{name} stub missing brot skill view instruction"
            );
            assert!(
                stub.contains("brot object clean"),
                "{name} stub missing hard clean invariant"
            );
        }

        // Frontmatter and body after the single origin comment line must be identical.
        let cli_lines: Vec<&str> = THIN_STUB_CLI_MD.lines().collect();
        let plugin_lines: Vec<&str> = THIN_STUB_PLUGIN_MD.lines().collect();
        assert_eq!(cli_lines.len(), plugin_lines.len());
        let diffs: Vec<usize> = cli_lines
            .iter()
            .zip(plugin_lines.iter())
            .enumerate()
            .filter_map(|(idx, (a, b))| (a != b).then_some(idx))
            .collect();
        assert_eq!(
            diffs,
            vec![6],
            "only the single origin HTML comment line should differ between CLI and plugin stubs"
        );
    }

    #[test]
    fn overview_stays_within_line_budget_and_routes_every_topic() {
        let lines = OVERVIEW_MD.lines().count();
        assert!(
            lines <= MAX_OVERVIEW_LINES,
            "overview.md has {lines} lines (budget <= {MAX_OVERVIEW_LINES})"
        );
        for topic in TOPICS {
            let cmd = format!("`brot skill view {}`", topic.slug);
            assert!(
                OVERVIEW_MD.contains(&cmd),
                "overview.md must route to {cmd}"
            );
        }
    }

    #[test]
    fn topics_have_unique_kebab_slugs_and_nonempty_fields() {
        let mut seen = BTreeSet::new();
        for topic in TOPICS {
            assert!(
                seen.insert(topic.slug),
                "duplicate topic slug '{}'",
                topic.slug
            );
            assert!(
                topic
                    .slug
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "slug '{}' must be lowercase kebab-case",
                topic.slug
            );
            assert!(!topic.title.is_empty());
            assert!(!topic.summary.is_empty());
            assert!(!topic.when_to_read.is_empty());
            assert!(!topic.body.trim().is_empty());
        }
    }

    #[test]
    fn find_topic_is_exact_only_no_prefix_abbreviation() {
        assert!(find_topic("cleanup").is_some());
        assert!(find_topic("clean").is_none());
        assert!(find_topic("reg").is_none());
        assert!(find_topic("Cleanup").is_none());
    }

    #[test]
    fn suggest_topic_finds_typos_and_keywords() {
        assert_eq!(suggest_topic("clenaup"), Some("cleanup"));
        assert_eq!(suggest_topic("blocker"), Some("blockers"));
        assert_eq!(suggest_topic("degraded"), Some("degraded-modes"));
        assert_eq!(suggest_topic("CLEANUP"), Some("cleanup"));
        assert_eq!(suggest_topic("zzzzzzzzzz"), None);
    }

    #[test]
    fn canonical_hook_templates_are_valid_json() {
        for (name, raw) in [
            ("claude", CLAUDE_HOOKS_JSON),
            ("codex", CODEX_HOOKS_JSON),
            ("antigravity", ANTIGRAVITY_HOOKS_JSON),
        ] {
            let parsed: serde_json::Value = serde_json::from_str(raw)
                .unwrap_or_else(|e| panic!("{name} hook template invalid JSON: {e}"));
            assert!(
                parsed.is_object(),
                "{name} hook template must be a JSON object"
            );
        }
        assert!(OPENCODE_BROT_JS.starts_with("// brot-managed: v1\n"));
    }
}
