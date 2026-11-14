//! What `brot hook` prints on stdout (design §10.1, §10.3 "Context out").
//!
//! Most events print nothing. A harness reads plain stdout from some
//! events as context (Claude Code's `SessionStart` does), so stray output
//! is never written. The only output is the session-start context, which a
//! later lane fills (P04-T04); [`HookOutput::SessionContext`] is its slot.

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
}

/// Whether `event` starts a session for `harness`, the only events with an
/// output slot.
#[must_use]
pub fn is_session_start(harness: Harness, event: &str) -> bool {
    match harness {
        Harness::OpenCode => matches!(event, "session-created" | "session-forked"),
        _ => event == "session-start",
    }
}

/// The exact stdout for `output`, or `None` to print nothing.
///
/// - Claude Code, Codex, Muse: `{"hookSpecificOutput":{"hookEventName":
///   "SessionStart","additionalContext":…}}` (Claude Code and Muse
///   documented; Codex documented, not captured).
/// - OpenCode: `{"context":…}`, which the T4 plugin passes to
///   `session.hook("context")` (a contract this lane defines).
#[must_use]
pub fn render(harness: Harness, event: &str, output: &HookOutput) -> Option<String> {
    let HookOutput::SessionContext(text) = output else {
        return None;
    };
    if !is_session_start(harness, event) {
        return None;
    }
    let v = match harness {
        Harness::OpenCode => json!({ "context": text }),
        Harness::Other => return None,
        _ => json!({
            "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": text,
            }
        }),
    };
    Some(v.to_string())
}
