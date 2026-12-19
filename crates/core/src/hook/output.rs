//! What `brot hook` prints on stdout (design §10.1, §10.3 "Context out").
//!
//! Most events print nothing. A harness reads plain stdout from some
//! events as context (Claude Code's `SessionStart` does), so stray output
//! is never written. Session-start context uses [`HookOutput::SessionContext`]
//! and post-compaction context (P21, T4 `SL-04`) uses
//! [`HookOutput::PostCompactContext`].

use serde_json::json;

use crate::model::Harness;

/// What a handler asks the hook to print.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum HookOutput {
    /// Print nothing.
    #[default]
    Nothing,
    /// The session-start context (FR-STAT-7): plain text the harness adds
    /// to the agent's context.
    SessionContext(String),
    /// The post-compaction context (P21, T4 `SL-04`): plain text the harness
    /// re-injects after context compaction.
    PostCompactContext(String),
    /// Pre-tool raw-delete guard warning (`[guard] mode = "warn"`, P24):
    /// non-blocking advisory naming matched tracked objects or protected paths.
    PreToolWarn(String),
    /// Pre-tool raw-delete guard block (`[guard] mode = "block"`, P24):
    /// harness-native deny decision naming matched tracked objects or protected paths.
    PreToolBlock(String),
}

/// Whether `event` starts a session for `harness` and carries a session-start
/// output slot.
#[must_use]
pub fn is_session_start(harness: Harness, event: &str) -> bool {
    match harness {
        Harness::OpenCode => matches!(event, "session-created" | "session-forked"),
        _ => event == "session-start",
    }
}

/// Whether `event` carries the post-compaction context output slot for
/// `harness` (P21, T4 `SL-04`).
///
/// Claude Code and Borg One deliver post-compaction context on `SessionStart`
/// (`source = "compact"`), so their post-compaction output slot is
/// `session-start` (Claude Code discards `PostCompact` stdout; Borg One has no
/// `PostCompact` event). Codex, Muse, OpenCode, Pi, and DeepSeek Harness emit
/// on `post-compact`.
#[must_use]
pub fn is_post_compact(harness: Harness, event: &str) -> bool {
    match harness {
        Harness::ClaudeCode | Harness::Borg1 => event == "session-start",
        Harness::Codex
        | Harness::Muse
        | Harness::OpenCode
        | Harness::Pi
        | Harness::DeepSeekHarness => event == "post-compact",
        Harness::Antigravity | Harness::Other => false,
    }
}

/// Whether `event` is a pre-tool guard event for `harness` (P24).
#[must_use]
pub fn is_pre_tool(harness: Harness, event: &str) -> bool {
    matches!(
        harness,
        Harness::ClaudeCode
            | Harness::Codex
            | Harness::Muse
            | Harness::OpenCode
            | Harness::Antigravity
            | Harness::Borg1
            | Harness::Pi
            | Harness::DeepSeekHarness
    ) && event == "pre-tool"
}

/// The exact stdout for `output`, or `None` to print nothing.
///
/// - Claude Code, Borg One:
///   - `session-start` (`SessionContext` or `PostCompactContext` on
///     `source = "compact"`): `{"hookSpecificOutput":{"hookEventName":
///     "SessionStart","additionalContext":…}}`
///   - `post-compact`: always `None` (Claude Code discards `PostCompact`
///     stdout; Borg One has no `PostCompact` event)
///   - `pre-tool` (`PreToolWarn`): `{"hookSpecificOutput":{"hookEventName":
///     "PreToolUse","additionalContext":…}}`
///   - `pre-tool` (`PreToolBlock`): `{"hookSpecificOutput":{"hookEventName":
///     "PreToolUse","permissionDecision":"deny","permissionDecisionReason":…}}`
/// - Codex, Muse:
///   - `session-start`: `{"hookSpecificOutput":{"hookEventName":
///     "SessionStart","additionalContext":…}}`
///   - `post-compact`: `{"hookSpecificOutput":{"hookEventName":
///     "PostCompact","additionalContext":…}}`
///   - `pre-tool` (`PreToolWarn`): `{"hookSpecificOutput":{"hookEventName":
///     "PreToolUse","additionalContext":…}}`
///   - `pre-tool` (`PreToolBlock`): `{"hookSpecificOutput":{"hookEventName":
///     "PreToolUse","permissionDecision":"deny","permissionDecisionReason":…}}`
/// - OpenCode, Pi, DeepSeek Harness (in-process JS/TS/Cordis plugins):
///   - `session-created` / `session-forked` (OpenCode), `session-start`
///     (Pi, DeepSeek Harness), `post-compact`: `{"context":…}`
///   - `pre-tool` (`PreToolWarn`): `{"context":…,"decision":"warn","reason":…}`
///   - `pre-tool` (`PreToolBlock`): `{"decision":"deny","reason":…}`
/// - Antigravity:
///   - `session-start`: `{"injectSteps":[{"systemMessage":{"systemMessage":…}}]}`
///   - `pre-tool` (`PreToolWarn`): `{"decision":"allow","reason":…}`
///   - `pre-tool` (`PreToolBlock`): `{"decision":"deny","reason":…}`
///   - Other handled events (`session-start`, `pre-tool`, `post-tool-use`,
///     `stop`) with nothing to emit: `{}` (Antigravity expects a JSON object on
///     stdout). Unhandled events print nothing.
#[must_use]
pub fn render(harness: Harness, event: &str, output: &HookOutput) -> Option<String> {
    if harness == Harness::Antigravity {
        if !super::antigravity::EVENTS.contains(&event) {
            return None;
        }
        return Some(match output {
            HookOutput::SessionContext(text) if is_session_start(harness, event) => json!({
                "injectSteps": [{
                    "systemMessage": {
                        "systemMessage": text,
                    }
                }]
            })
            .to_string(),
            HookOutput::PreToolWarn(reason) if is_pre_tool(harness, event) => json!({
                "decision": "allow",
                "reason": reason,
            })
            .to_string(),
            HookOutput::PreToolBlock(reason) if is_pre_tool(harness, event) => json!({
                "decision": "deny",
                "reason": reason,
            })
            .to_string(),
            _ => "{}".to_owned(),
        });
    }
    if harness == Harness::Other {
        return None;
    }
    match output {
        HookOutput::SessionContext(text) if is_session_start(harness, event) => {
            Some(context_envelope(harness, "SessionStart", text))
        }
        HookOutput::PostCompactContext(text) if is_post_compact(harness, event) => {
            let hook_event_name = if matches!(harness, Harness::ClaudeCode | Harness::Borg1) {
                "SessionStart"
            } else {
                "PostCompact"
            };
            Some(context_envelope(harness, hook_event_name, text))
        }
        HookOutput::PreToolWarn(text) if is_pre_tool(harness, event) => {
            let v = match harness {
                Harness::OpenCode | Harness::Pi | Harness::DeepSeekHarness => json!({
                    "decision": "warn",
                    "reason": text,
                    "context": text,
                }),
                _ => json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PreToolUse",
                        "additionalContext": text,
                    }
                }),
            };
            Some(v.to_string())
        }
        HookOutput::PreToolBlock(text) if is_pre_tool(harness, event) => {
            let v = match harness {
                Harness::OpenCode | Harness::Pi | Harness::DeepSeekHarness => json!({
                    "decision": "deny",
                    "reason": text,
                }),
                _ => json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PreToolUse",
                        "permissionDecision": "deny",
                        "permissionDecisionReason": text,
                    }
                }),
            };
            Some(v.to_string())
        }
        _ => None,
    }
}

fn context_envelope(harness: Harness, hook_event_name: &str, text: &str) -> String {
    match harness {
        Harness::OpenCode | Harness::Pi | Harness::DeepSeekHarness => {
            json!({ "context": text }).to_string()
        }
        _ => json!({
            "hookSpecificOutput": {
                "hookEventName": hook_event_name,
                "additionalContext": text,
            }
        })
        .to_string(),
    }
}
