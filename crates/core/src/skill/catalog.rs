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

/// Canonical OpenCode V2 plugin JavaScript (unmanaged/plugin copy, byte-identical
/// to `bitrot-sanitation-skill/plugins/brot/opencode/brot.js`).
pub const OPENCODE_BROT_JS_PLUGIN: &str = include_str!("templates/opencode_brot.js");

/// Canonical OpenCode V2 plugin JavaScript written by `brot skill install`,
/// prefixed with `// brot-managed: v1` to distinguish CLI-owned copies from
/// manually copied or symlinked plugin files.
pub const OPENCODE_BROT_JS_CLI: &str = concat!(
    "// brot-managed: v1\n",
    include_str!("templates/opencode_brot.js")
);

/// Canonical Claude Code hook declarations (`hooks/hooks.json`).
pub const CLAUDE_HOOKS_JSON: &str = include_str!("templates/claude_hooks.json");

/// Canonical Codex hook declarations (`hooks/codex-hooks.json`).
pub const CODEX_HOOKS_JSON: &str = include_str!("templates/codex_hooks.json");

/// Canonical Antigravity hook declarations (`hooks/antigravity-hooks.json`).
pub const ANTIGRAVITY_HOOKS_JSON: &str = include_str!("templates/antigravity_hooks.json");

/// Layer 1 static overview markdown (`brot skill view`).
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
        summary: "Checked blockers, free-text agent blockers, evaluation, resolution and watching clearance",
        when_to_read: "Recording what must happen before cleanup, evaluating checked blockers, or resolving agent blockers",
        keywords: &[
            "blocker",
            "blocked",
            "evaluate",
            "resolve",
            "condition",
            "blocker-cleared",
        ],
        body: include_str!("topics/blockers.md"),
    },
    TopicSpec {
        slug: "cleanup",
        title: "Cleanup, policy, auto-close, reconcile, refusals, and restore",
        summary: "Front-door brot status/sweep/check, brot watch for deferred cleanup, handoffs and verified merges, dry-run plans, [clean] policy, [close] auto-close, brot reconcile, delete modes, refusals (BROT502-BROT505), restore, adopt, and purge",
        when_to_read: "Deferring cleanup of an active worktree, running brot status or brot sweep, inspecting brot check list, planning or running brot object clean, applying [clean] policy, reconciling auto-closes, handling refusals, restoring, adopting orphans, or purging",
        keywords: &[
            "status",
            "sweep",
            "check",
            "clean",
            "policy",
            "close",
            "reconcile",
            "refusal",
            "override",
            "restore",
            "adopt",
            "purge",
            "quarantine",
            "worktree",
            "watch",
            "handoff-completed",
            "pr-merged",
            "defer",
            "branch",
        ],
        body: include_str!("topics/cleanup.md"),
    },
    TopicSpec {
        slug: "degraded-modes",
        title: "Degraded modes and hook diagnostics",
        summary: "Zero-probe whoami (brot session current), missing brot, uninitialized DB, hook failures, and unresolved-attribution",
        when_to_read: "Checking attribution or hook status via brot session current, or diagnosing missing brot, uninitialized/outdated DB, or non-firing hooks",
        keywords: &[
            "degraded",
            "doctor",
            "hooks",
            "missing",
            "database",
            "broken",
            "attribution",
            "whoami",
            "current",
        ],
        body: include_str!("topics/degraded_modes.md"),
    },
    TopicSpec {
        slug: "end-report",
        title: "End-of-session report",
        summary: "Single-call brot session report checklist for outstanding objects, blockers, orphans, and held quarantine items",
        when_to_read: "Wrapping up a session, writing a handoff, or running brot session report for outstanding tracked objects",
        keywords: &["end", "report", "handoff", "wrap", "summary", "orphan"],
        body: include_str!("topics/end_report.md"),
    },
    TopicSpec {
        slug: "rules",
        title: "Hook capture, close, guard, and parse rules",
        summary: "Inspecting and explaining built-in and custom capture, close, and guard hook rules",
        when_to_read: "Checking why a command was auto-captured, auto-closed, or blocked by [guard], or inspecting custom rules",
        keywords: &[
            "rule", "rules", "guard", "capture", "close", "custom", "explain",
        ],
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
    fn thin_stubs_stay_within_line_budget_and_distinguish_origin() {
        for (name, stub, expected_owner) in [
            ("cli", THIN_STUB_CLI_MD, "brot-managed-by: \"cli\""),
            ("plugin", THIN_STUB_PLUGIN_MD, "brot-managed-by: \"plugin\""),
        ] {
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
                stub.contains(expected_owner),
                "{name} stub missing {expected_owner}"
            );
            assert!(
                stub.contains("brot skill view -o table"),
                "{name} stub must invoke `brot skill view -o table` (immune to BROT_OUTPUT)"
            );
            assert!(
                stub.contains("brot object clean"),
                "{name} stub missing hard clean invariant"
            );
        }
        assert_ne!(THIN_STUB_CLI_MD, THIN_STUB_PLUGIN_MD);
    }

    #[test]
    fn overview_stays_within_line_budget_points_to_live_commands_on_line_1_and_routes_every_topic()
    {
        let static_lines = OVERVIEW_MD.lines().count();
        assert!(
            static_lines <= MAX_OVERVIEW_LINES,
            "overview.md has {static_lines} lines (budget <= {MAX_OVERVIEW_LINES})"
        );
        let first_line = OVERVIEW_MD.lines().next().unwrap_or_default();
        assert!(
            first_line.contains("brot session current -o json")
                && first_line.contains("brot status -o json"),
            "overview.md line 1 must point to `brot session current -o json` and `brot status -o json`, got: {first_line}"
        );
        for topic in TOPICS {
            let cmd = format!("`brot skill view {} -o table`", topic.slug);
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
    fn canonical_hook_templates_are_valid_json_and_opencode_header_only_on_cli() {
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
        assert!(!OPENCODE_BROT_JS_PLUGIN.starts_with("// brot-managed:"));
        assert!(OPENCODE_BROT_JS_CLI.starts_with("// brot-managed: v1\n"));
        assert_eq!(
            OPENCODE_BROT_JS_CLI.strip_prefix("// brot-managed: v1\n"),
            Some(OPENCODE_BROT_JS_PLUGIN)
        );
    }
}
