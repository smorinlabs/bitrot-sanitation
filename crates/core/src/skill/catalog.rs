//! Embedded progressive-disclosure guide catalog and canonical templates.

use serde::Serialize;

/// Ownership stub version stamped into `SKILL.md` frontmatter
/// (`metadata.brot-stub`).
pub const STUB_VERSION: &str = "1";

/// Maximum allowed line count for Layer 0 thin `SKILL.md` stubs.
pub const MAX_STUB_LINES: usize = 25;

/// Maximum allowed line count for the Layer 1 static overview (`overview.md`).
pub const MAX_OVERVIEW_LINES: usize = 100;

/// Maximum allowed line count for the Layer 1 overview including the compact
/// live environment snapshot (`NEW-N1` — matches the approved 100-line budget).
pub const MAX_LIVE_OVERVIEW_LINES: usize = 100;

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
        title: "Cleanup, policy, auto-close, reconcile, refusals, and restore",
        summary: "Front-door brot status/sweep/check, dry-run plans, [clean] policy, [close] auto-close, brot reconcile, delete modes, refusals (BROT502-BROT505), restore, adopt, and purge",
        when_to_read: "Running brot status or brot sweep, inspecting brot check list, planning or running brot object clean, applying [clean] policy, reconciling auto-closes, handling refusals, restoring, adopting orphans, or purging",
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

/// Replace control characters, newlines, bidi/invisible characters, and inline
/// Markdown link/code delimiters (`\``, `[`, `]`, `<`, `>`, `\r`, `\n`) so
/// dynamic values cannot inject lines, links, or control sequences into the
/// rendered guide (`M1`).
#[must_use]
pub fn sanitize_inline_markdown(s: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max_chars));
    for (count, c) in s.chars().enumerate() {
        if count >= max_chars {
            out.push_str("...");
            break;
        }
        let unsafe_char = c.is_control()
            || matches!(
                c,
                '\u{00AD}'
                    | '\u{200B}'..='\u{200F}'
                    | '\u{2028}'..='\u{202F}'
                    | '\u{2060}'..='\u{206F}'
                    | '\u{FEFF}'
                    | '\u{3164}'
                    | '\u{FE00}'..='\u{FE0F}'
                    | '\u{E0000}'..='\u{E007F}'
            );
        if unsafe_char {
            out.push('?');
        } else if c == '`' {
            out.push('\'');
        } else if matches!(c, '\\' | '[' | ']' | '(' | ')' | '<' | '>') {
            out.push('\\');
            out.push(c);
        } else {
            out.push(c);
        }
    }
    out
}

/// Compact read-only live environment snapshot prepended to the Layer 1
/// overview (omitted under `--static`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveEnvironmentSummary {
    /// Installed `brot` version.
    pub version: String,
    /// Machine-readable capabilities advertised by this binary (`L1`).
    pub capabilities: Vec<String>,
    /// `ok` or `invalid` (fail-open when config fails to parse/validate).
    pub config_status: String,
    /// Fixed/sanitized config diagnostic when `config_status != "ok"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_warning: Option<String>,
    /// Effective `[clean] policy` when config loaded cleanly.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clean_policy: Option<String>,
    /// Effective default delete mode (`[delete] mode`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delete_mode: Option<String>,
    /// Effective `[delete.mode-by-type]` overrides (`L1`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub delete_mode_by_type: Vec<(String, String)>,
    /// Effective `[guard] mode` (or `"disabled"` when `guard.enabled = false`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guard_mode: Option<String>,
    /// Local DB state (`ready`, `missing`, `behind`, `unreadable`).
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
    /// Render the compact, single-line-per-bullet markdown environment block
    /// with every dynamic field sanitized against control-char or newline
    /// injection (`M1`).
    #[must_use]
    pub fn render_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("## Environment snapshot\n\n");
        let ver = sanitize_inline_markdown(&self.version, 64);
        let caps = sanitize_inline_markdown(&self.capabilities.join(", "), 240);
        out.push_str(&format!("- **brot:** `{ver}` (capabilities: `{caps}`)\n"));
        if self.config_status == "ok" {
            let policy =
                sanitize_inline_markdown(self.clean_policy.as_deref().unwrap_or("auto"), 64);
            let delete_mode =
                sanitize_inline_markdown(self.delete_mode.as_deref().unwrap_or("quarantine"), 64);
            let guard = sanitize_inline_markdown(self.guard_mode.as_deref().unwrap_or("off"), 64);
            let overrides = if self.delete_mode_by_type.is_empty() {
                String::new()
            } else {
                let pairs: Vec<String> = self
                    .delete_mode_by_type
                    .iter()
                    .map(|(k, v)| {
                        format!(
                            "{}={}",
                            sanitize_inline_markdown(k, 32),
                            sanitize_inline_markdown(v, 32)
                        )
                    })
                    .collect();
                format!(" · per-type: {}", pairs.join(", "))
            };
            out.push_str(&format!(
                "- **Policy & modes:** `[clean] policy = {policy}` · default `[delete] mode = {delete_mode}`{overrides} · `[guard] = {guard}`\n"
            ));
        } else {
            let status = sanitize_inline_markdown(&self.config_status, 32);
            let warn = sanitize_inline_markdown(
                self.config_warning
                    .as_deref()
                    .unwrap_or("run 'brot config validate'"),
                160,
            );
            out.push_str(&format!("- **Config:** `{status}` ({warn})\n"));
        }
        let db_status = sanitize_inline_markdown(&self.db_status, 32);
        if let Some(note) = &self.db_note {
            let safe_note = sanitize_inline_markdown(note, 160);
            out.push_str(&format!("- **Database:** `{db_status}` ({safe_note})\n"));
        } else {
            out.push_str(&format!("- **Database:** `{db_status}`\n"));
        }
        if let (Some(harness), Some(hooks)) = (&self.harness, &self.hooks) {
            let safe_h = sanitize_inline_markdown(harness, 32);
            let safe_hooks = sanitize_inline_markdown(hooks, 180);
            out.push_str(&format!("- **Harness hooks (`{safe_h}`):** {safe_hooks}\n"));
        }
        out.push_str(
            "- *Snapshot as of this call; always run `brot object clean <obj> --dry-run -o json` before mutating.*\n",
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
    fn overview_and_live_overview_stay_within_line_budgets_and_route_every_topic() {
        let static_lines = OVERVIEW_MD.lines().count();
        assert!(
            static_lines <= MAX_OVERVIEW_LINES,
            "overview.md has {static_lines} lines (budget <= {MAX_OVERVIEW_LINES})"
        );
        for topic in TOPICS {
            let cmd = format!("`brot skill view {} -o table`", topic.slug);
            assert!(
                OVERVIEW_MD.contains(&cmd),
                "overview.md must route to {cmd}"
            );
        }

        let live = render_overview_with_live_header(&LiveEnvironmentSummary {
            version: "0.11.0".to_owned(),
            capabilities: vec![
                "post-compact-context".to_owned(),
                "cleanup-policy".to_owned(),
                "cli-skill-guide".to_owned(),
            ],
            config_status: "ok".to_owned(),
            config_warning: None,
            clean_policy: Some("auto".to_owned()),
            delete_mode: Some("quarantine".to_owned()),
            delete_mode_by_type: vec![
                ("worktree".to_owned(), "archive".to_owned()),
                ("file".to_owned(), "trash".to_owned()),
            ],
            guard_mode: Some("warn".to_owned()),
            db_status: "ready".to_owned(),
            db_note: None,
            harness: Some("claude-code".to_owned()),
            hooks: Some("declared (active)".to_owned()),
        });
        assert!(
            live.lines().count() <= MAX_LIVE_OVERVIEW_LINES,
            "live overview has {} lines (budget <= {MAX_LIVE_OVERVIEW_LINES})",
            live.lines().count()
        );
    }

    #[test]
    fn live_markdown_sanitizes_newlines_control_chars_and_backticks() {
        let env = LiveEnvironmentSummary {
            version: "0.11.0".to_owned(),
            capabilities: vec!["cli-skill-guide".to_owned()],
            config_status: "invalid".to_owned(),
            config_warning: Some("bad\n# Injected Heading\x1b[31m `cmd`".to_owned()),
            clean_policy: None,
            delete_mode: None,
            delete_mode_by_type: Vec::new(),
            guard_mode: None,
            db_status: "unreadable".to_owned(),
            db_note: Some("err\nsecond line".to_owned()),
            harness: Some("claude-code".to_owned()),
            hooks: Some("disabled in /tmp/[help](other.md)\nb".to_owned()),
        };
        let md = env.render_markdown();
        assert!(!md.lines().any(|l| l.trim_start().starts_with("# Injected")));
        assert!(!md.contains('\x1b'));
        assert!(!md.contains("`cmd`"));
        assert!(!md.contains("[help](other.md)"));
        assert!(md.contains("\\[help\\]\\(other.md\\)"));
        assert_eq!(
            sanitize_inline_markdown(r"\[test\](foo.md)", 100),
            r"\\\[test\\\]\(foo.md\)"
        );
        assert!(!md.lines().any(|l| l.trim_start() == "second line"));
        assert!(!md.lines().any(|l| l.trim_start() == "b"));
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
