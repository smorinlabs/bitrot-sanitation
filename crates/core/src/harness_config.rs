//! What `doctor` learns from a harness's own configuration about the brot
//! hook (design §10.5; FR-HOOK-9, 17), and the pure rule that recognizes a
//! brot hook declaration (`docs/hook-contract.md` §8).
//!
//! The facts come from [`crate::ports::HarnessConfigPort`]. The adapter
//! reads files and nothing else; this module holds only what it reports and
//! the matcher, so every harness uses one rule.

use serde::Serialize;

use crate::model::Harness;

/// Whether a brot hook is declared in the configuration brot reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Declaration {
    /// At least one brot hook declaration was found.
    Declared,
    /// Every file brot reads for this harness was read and understood, and
    /// none declares a brot hook.
    NotDeclared,
    /// A file brot reads is unreadable or in an unexpected format, and no
    /// declaration was found elsewhere: brot cannot tell.
    Unknown,
}

/// Whether the harness will run a declared hook, where it has a consent
/// step: Claude Code enables plugins, Codex trusts hook definitions, Muse
/// approves plugin hooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Trust {
    /// Consent is recorded for every brot hook of this declaration.
    Trusted,
    /// Consent is recorded for some of its brot hooks, not all.
    PartlyTrusted,
    /// No consent is recorded.
    NotTrusted,
    /// The harness runs this kind of declaration without a consent step.
    NotApplicable,
    /// brot cannot tell.
    Unknown,
}

impl Trust {
    /// The rule for a declaration with `trusted` of `total` brot hooks
    /// consented to.
    #[must_use]
    pub const fn of(trusted: usize, total: usize) -> Self {
        if total > 0 && trusted == total {
            Self::Trusted
        } else if trusted > 0 {
            Self::PartlyTrusted
        } else {
            Self::NotTrusted
        }
    }
}

/// One place that declares a brot hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookSource {
    /// The file holding the declaration.
    pub path: String,
    /// The plugin that ships it, when it comes from a plugin.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin: Option<String>,
    /// That plugin's version, as the harness's plugin registry records it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The brot events declared (`session-start`, …), sorted, without
    /// repeats; empty when the declaration does not name them.
    pub events: Vec<String>,
    /// Consent for this declaration.
    pub trust: Trust,
    /// Where that consent was read from, or why it is not known: fixed
    /// text, never file content.
    pub trust_reason: String,
}

/// What the adapter found for one harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookConfig {
    /// Whether a brot hook is declared.
    pub declaration: Declaration,
    /// Why, for `not-declared` and `unknown`: fixed text and paths, never
    /// file content.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Every declaration found.
    pub sources: Vec<HookSource>,
    /// The fixed configuration files brot read, or tried to, in order.
    pub read: Vec<String>,
    /// How many plugin files found through a plugin registry were read
    /// besides; their paths are not reported, because they would list what
    /// else is installed. A brot declaration's own path is in `sources`.
    #[serde(skip_serializing_if = "is_zero")]
    pub plugin_files_read: usize,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if signature"
)]
const fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl HookConfig {
    /// A result with no declaration found.
    #[must_use]
    pub fn not_declared(reason: impl Into<String>, read: Vec<String>) -> Self {
        Self {
            declaration: Declaration::NotDeclared,
            reason: Some(reason.into()),
            sources: Vec::new(),
            read,
            plugin_files_read: 0,
        }
    }

    /// A result brot cannot judge.
    #[must_use]
    pub fn unknown(reason: impl Into<String>, read: Vec<String>) -> Self {
        Self {
            declaration: Declaration::Unknown,
            reason: Some(reason.into()),
            sources: Vec::new(),
            read,
            plugin_files_read: 0,
        }
    }

    /// The harness-level consent: absent when nothing is declared. The hook
    /// runs when any declaration may run, so `trusted` and `not-applicable`
    /// win, then `partly-trusted`, then `unknown`, then `not-trusted`.
    #[must_use]
    pub fn trust(&self) -> Option<Trust> {
        let has = |t: Trust| self.sources.iter().any(|s| s.trust == t);
        if self.sources.is_empty() {
            None
        } else if has(Trust::Trusted) {
            Some(Trust::Trusted)
        } else if has(Trust::NotApplicable) {
            Some(Trust::NotApplicable)
        } else if has(Trust::PartlyTrusted) {
            Some(Trust::PartlyTrusted)
        } else if has(Trust::Unknown) {
            Some(Trust::Unknown)
        } else {
            Some(Trust::NotTrusted)
        }
    }
}

/// The detection rule (`docs/hook-contract.md` §8), over an argument
/// vector: three consecutive arguments `brot hook <harness>`, where the
/// first's last path component is `brot`. Returns the event (the next
/// argument, empty when there is none), or `None` when the vector declares
/// no brot hook for `harness`.
#[must_use]
pub fn brot_hook_event<S: AsRef<str>>(argv: &[S], harness: Harness) -> Option<String> {
    argv.windows(3).enumerate().find_map(|(i, w)| {
        let program = w[0].as_ref().rsplit('/').next().unwrap_or_default();
        (program == "brot" && w[1].as_ref() == "hook" && w[2].as_ref() == harness.as_str()).then(
            || {
                argv.get(i + 3)
                    .map(|e| e.as_ref().to_owned())
                    .unwrap_or_default()
            },
        )
    })
}

/// The detection rule over a shell command string (Claude Code, Codex and
/// Muse settings hooks): split as a POSIX shell would, then
/// [`brot_hook_event`]. A string that does not split (an unclosed quote)
/// declares nothing.
#[must_use]
pub fn command_hook_event(command: &str, harness: Harness) -> Option<String> {
    let words = shell_words::split(command).ok()?;
    brot_hook_event(&words, harness)
}

/// The detection rule over an OpenCode plugin's source text: the plugin
/// runs `brot` itself, so it declares the hook when its text holds the
/// literal `brot hook opencode`, or three consecutive string literals
/// (`'…'`, `"…"` or `` `…` ``) `brot`, `hook`, `opencode`, as in
/// `spawn("brot", ["hook", "opencode", event])`.
#[must_use]
pub fn opencode_plugin_declares(text: &str) -> bool {
    if text.contains("brot hook opencode") {
        return true;
    }
    let literals = string_literals(text);
    brot_hook_event(&literals, Harness::OpenCode).is_some()
}

/// The string literals of JavaScript-like text, in order, without escape
/// processing; `//` and `/* */` comments are skipped. A literal or comment
/// that is never closed ends the scan.
fn string_literals(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(['\'', '"', '`', '/']) {
        if rest[start..].starts_with("//") {
            let Some(end) = rest[start..].find('\n') else {
                break;
            };
            rest = &rest[start + end..];
            continue;
        }
        if rest[start..].starts_with("/*") {
            let Some(end) = rest[start + 2..].find("*/") else {
                break;
            };
            rest = &rest[start + 2 + end + 2..];
            continue;
        }
        if rest[start..].starts_with('/') {
            rest = &rest[start + 1..];
            continue;
        }
        let quote = rest[start..].chars().next().unwrap_or('"');
        let body = &rest[start + 1..];
        let mut end = None;
        let mut escaped = false;
        for (i, c) in body.char_indices() {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, '\\') => escaped = true,
                (false, c) if c == quote => {
                    end = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        out.push(&body[..end]);
        rest = &body[end + 1..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_argv_rule_needs_brot_hook_and_the_harness_in_a_row() {
        let ok: &[(&[&str], &str)] = &[
            (&["brot", "hook", "muse", "session-start"], "session-start"),
            (
                &["/opt/homebrew/bin/brot", "hook", "muse", "post-tool-use"],
                "post-tool-use",
            ),
            (&["env", "X=1", "brot", "hook", "muse", "x"], "x"),
            (&["brot", "hook", "muse"], ""),
        ];
        for (argv, event) in ok {
            assert_eq!(
                brot_hook_event(argv, Harness::Muse).as_deref(),
                Some(*event),
                "{argv:?}"
            );
        }
        let no: &[&[&str]] = &[
            &["brot", "hook", "codex", "session-start"],
            &["brotx", "hook", "muse", "x"],
            &["echo", "brot hook muse"],
            &["brot", "object", "hook", "muse"],
            &["python3", "capture.py", "muse", "SessionStart"],
            &[],
        ];
        for argv in no {
            assert_eq!(brot_hook_event(argv, Harness::Muse), None, "{argv:?}");
        }
    }

    #[test]
    fn the_command_rule_splits_like_a_shell() {
        assert_eq!(
            command_hook_event("brot hook claude-code session-start", Harness::ClaudeCode)
                .as_deref(),
            Some("session-start")
        );
        assert_eq!(
            command_hook_event(
                "'/Users/s/.cargo/bin/brot' hook claude-code post-tool-use 2>/dev/null",
                Harness::ClaudeCode
            )
            .as_deref(),
            Some("post-tool-use")
        );
        assert_eq!(
            command_hook_event("echo 'brot hook claude-code x'", Harness::ClaudeCode),
            None,
            "quoted text is one word"
        );
        assert_eq!(
            command_hook_event("brot hook claude-code 'x", Harness::ClaudeCode),
            None,
            "an unclosed quote declares nothing"
        );
    }

    #[test]
    fn the_opencode_rule_reads_literals_or_the_plain_command() {
        assert!(opencode_plugin_declares(
            "await $`brot hook opencode tool-after`"
        ));
        assert!(opencode_plugin_declares(
            "const p = Bun.spawn(['brot', 'hook', 'opencode', name], {stdin: 'pipe'})"
        ));
        assert!(opencode_plugin_declares(
            r#"spawn("/usr/local/bin/brot", ["hook", "opencode", "session-created"])"#
        ));
        assert!(!opencode_plugin_declares(
            "export default { id: 'other', async setup(ctx) { log('hook', 'opencode') } }"
        ));
        assert!(!opencode_plugin_declares(
            r#"spawn("brot", ["hook", "codex"])"#
        ));
        assert!(!opencode_plugin_declares("const s = 'it\\'s brot"));
        assert!(
            opencode_plugin_declares(
                "// the plugin's shape\n/* it's */ run(\"brot\", [\"hook\", \"opencode\", e])"
            ),
            "an apostrophe in a comment opens no literal"
        );
    }

    fn source(trust: Trust) -> HookSource {
        HookSource {
            path: "/p".to_owned(),
            plugin: None,
            version: None,
            events: Vec::new(),
            trust,
            trust_reason: String::new(),
        }
    }

    #[test]
    fn harness_trust_rolls_up_to_whether_any_declaration_may_run() {
        let config = |sources: Vec<HookSource>| HookConfig {
            declaration: Declaration::Declared,
            reason: None,
            sources,
            read: Vec::new(),
            plugin_files_read: 0,
        };
        assert_eq!(config(Vec::new()).trust(), None);
        let cases = [
            (vec![Trust::NotTrusted, Trust::Trusted], Trust::Trusted),
            (
                vec![Trust::Unknown, Trust::NotApplicable],
                Trust::NotApplicable,
            ),
            (
                vec![Trust::NotTrusted, Trust::PartlyTrusted],
                Trust::PartlyTrusted,
            ),
            (vec![Trust::NotTrusted, Trust::Unknown], Trust::Unknown),
            (vec![Trust::NotTrusted], Trust::NotTrusted),
        ];
        for (sources, want) in cases {
            let got = config(sources.iter().copied().map(source).collect()).trust();
            assert_eq!(got, Some(want), "{sources:?}");
        }
        assert_eq!(Trust::of(2, 2), Trust::Trusted);
        assert_eq!(Trust::of(1, 2), Trust::PartlyTrusted);
        assert_eq!(Trust::of(0, 2), Trust::NotTrusted);
        assert_eq!(Trust::of(0, 0), Trust::NotTrusted);
    }
}
