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

/// Whether `event` is a post-compaction event for `harness` with a context
/// output slot (P21, T4 `SL-04`).
#[must_use]
pub fn is_post_compact(harness: Harness, event: &str) -> bool {
    matches!(
        harness,
        Harness::ClaudeCode | Harness::Codex | Harness::Muse | Harness::OpenCode
    ) && event == "post-compact"
}

/// The exact stdout for `output`, or `None` to print nothing.
///
/// - Claude Code, Codex, Muse:
///   - `session-start`: `{"hookSpecificOutput":{"hookEventName":
///     "SessionStart","additionalContext":…}}`
///   - `post-compact`: `{"hookSpecificOutput":{"hookEventName":
///     "PostCompact","additionalContext":…}}`
/// - OpenCode: `{"context":…}` on `session-created`, `session-forked`, and
///   `post-compact`, which the T4 plugin passes to `session.hook("context")`.
/// - Antigravity: `{"injectSteps":[{"systemMessage":{"systemMessage":…}}]}` on
///   `session-start` when context is present, and `{}` for handled events
///   (`session-start`, `post-tool-use`, `stop`) when there is nothing to
///   inject (Antigravity's hook contract expects a JSON object on stdout).
///   Unhandled events print nothing.
#[must_use]
pub fn render(harness: Harness, event: &str, output: &HookOutput) -> Option<String> {
    if harness == Harness::Antigravity {
        if !super::antigravity::EVENTS.contains(&event) {
            return None;
        }
        if let HookOutput::SessionContext(text) = output
            && is_session_start(harness, event)
        {
            return Some(
                json!({
                    "injectSteps": [{
                        "systemMessage": {
                            "systemMessage": text,
                        }
                    }]
                })
                .to_string(),
            );
        }
        return Some("{}".to_owned());
    }
    let (hook_event_name, text) = match output {
        HookOutput::SessionContext(text) if is_session_start(harness, event) => {
            ("SessionStart", text)
        }
        HookOutput::PostCompactContext(text) if is_post_compact(harness, event) => {
            ("PostCompact", text)
        }
        _ => return None,
    };
    let v = match harness {
        Harness::OpenCode => json!({ "context": text }),
        Harness::Other => return None,
        _ => json!({
            "hookSpecificOutput": {
                "hookEventName": hook_event_name,
                "additionalContext": text,
            }
        }),
    };
    Some(v.to_string())
}
