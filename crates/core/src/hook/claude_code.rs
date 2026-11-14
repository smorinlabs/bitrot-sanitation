//! Claude Code adapter (captured from 2.1.325; P04-TS01).
//!
//! Event names (FR-HOOK-19): `session-start`, `session-end`,
//! `post-tool-use`, `post-tool-use-failure`, `subagent-start`,
//! `subagent-stop`, `post-compact`. Any other name is ignored unread.
//!
//! - `session_id` is the parent on every event; a tool inside a subagent
//!   adds `agent_id` (the child), as do the subagent events (D13).
//! - `Bash`: `tool_input.command`, `tool_response.stdout`. Failure is its
//!   own event (`PostToolUseFailure`, no `tool_response`).
//! - `Write`: `tool_input.file_path` (absolute), `tool_response.type` is
//!   `create` or `update` (V3 closed, D5).
//! - `SessionStart` carries only `session_id`, `transcript_path`, `cwd`,
//!   `hook_event_name`, `source` (D14): nothing else is required.

use serde_json::Value;

use super::event::{EventKind, FileChange, HookEvent, IgnoreReason, Ignored, Parsed, ToolUse};
use super::json::{self, path_at, required, str_at};
use crate::error::BrotError;
use crate::model::Harness;

/// The event names this adapter (and Codex's) handles.
pub const EVENTS: &[&str] = &[
    "session-start",
    "session-end",
    "post-tool-use",
    "post-tool-use-failure",
    "subagent-start",
    "subagent-stop",
    "post-compact",
];

/// Parse one Claude Code payload.
///
/// # Errors
/// `BROT201` for invalid JSON or a missing required field.
pub fn parse(event: &str, payload: &[u8]) -> Result<Parsed, BrotError> {
    parse_shaped(Harness::ClaudeCode, event, payload, tool)
}

/// How one harness maps a successful-or-failed tool payload.
pub(super) type ToolMap = fn(&Value, bool) -> Result<Result<ToolUse, IgnoreReason>, BrotError>;

/// The Claude-shaped payload both Claude Code and Codex send.
pub(super) fn parse_shaped(
    harness: Harness,
    event: &str,
    payload: &[u8],
    tool_map: ToolMap,
) -> Result<Parsed, BrotError> {
    if !EVENTS.contains(&event) {
        return Ok(Ignored::parsed(IgnoreReason::UnknownEvent));
    }
    let v = json::object(payload)?;
    let session = required(&v, "/session_id")?.to_owned();
    let agent = str_at(&v, "/agent_id").map(str::to_owned);
    let kind = match event {
        "session-start" => EventKind::SessionStart {
            source: json::start_source(str_at(&v, "/source")),
            forked_from: None,
        },
        "session-end" => EventKind::SessionEnd {
            reason: json::reason(str_at(&v, "/reason")),
        },
        "subagent-start" => EventKind::SubagentStart {
            child: required(&v, "/agent_id")?.to_owned(),
            agent_type: str_at(&v, "/agent_type").map(str::to_owned),
        },
        "subagent-stop" => EventKind::SubagentStop {
            child: required(&v, "/agent_id")?.to_owned(),
        },
        "post-compact" => EventKind::Compacted,
        _ => match tool_map(&v, event == "post-tool-use-failure")? {
            Ok(tool) => EventKind::ToolUsed { tool },
            Err(reason) => return Ok(Ignored::parsed(reason)),
        },
    };
    let subagent = match kind {
        EventKind::SubagentStart { .. } | EventKind::SubagentStop { .. } => None,
        _ => agent,
    };
    Ok(Parsed::Event(HookEvent {
        harness,
        session,
        subagent,
        cwd: path_at(&v, "/cwd"),
        transcript: path_at(&v, "/transcript_path"),
        kind,
    }))
}

fn tool(v: &Value, failed: bool) -> Result<Result<ToolUse, IgnoreReason>, BrotError> {
    let name = required(v, "/tool_name")?;
    Ok(match name {
        "Bash" => Ok(ToolUse::Shell {
            command: required(v, "/tool_input/command")?.to_owned(),
            cwd: path_at(v, "/cwd"),
            failed: failed || v.pointer("/tool_response/interrupted") == Some(&Value::Bool(true)),
            output: str_at(v, "/tool_response/stdout").map(str::to_owned),
        }),
        "Write" if failed => Err(IgnoreReason::FailedFileWrite),
        "Write" => {
            let cwd = path_at(v, "/cwd");
            Ok(ToolUse::FileWrite {
                path: json::write_path(required(v, "/tool_input/file_path")?, cwd.as_deref()),
                change: match str_at(v, "/tool_response/type") {
                    Some("create") => FileChange::Created,
                    Some("update") => FileChange::Modified,
                    _ => FileChange::Unknown,
                },
            })
        }
        other => Err(IgnoreReason::UntrackedTool(super::bounded(
            other,
            super::MAX_NAME,
        ))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_events_are_ignored_without_reading_the_payload() {
        let p = parse("pre-tool", b"not json").unwrap();
        assert_eq!(p, Ignored::parsed(IgnoreReason::UnknownEvent));
    }

    #[test]
    fn malformed_payloads_are_errors() {
        assert!(parse("session-start", b"{").is_err());
        assert!(parse("session-start", b"[]").is_err());
        assert!(parse("session-start", br#"{"source":"startup"}"#).is_err());
        assert!(parse("post-tool-use", br#"{"session_id":"s","tool_name":"Bash"}"#).is_err());
    }

    #[test]
    fn an_unknown_source_is_unknown() {
        let p = parse(
            "session-start",
            br#"{"session_id":"s","source":"teleport"}"#,
        )
        .unwrap();
        assert!(matches!(
            p,
            Parsed::Event(HookEvent {
                kind: EventKind::SessionStart {
                    source: crate::model::StartSource::Unknown,
                    forked_from: None,
                },
                ..
            })
        ));
    }

    #[test]
    fn a_failed_write_registers_nothing() {
        let p = parse(
            "post-tool-use-failure",
            br#"{"session_id":"s","tool_name":"Write","tool_input":{"file_path":"/a"}}"#,
        )
        .unwrap();
        assert_eq!(p, Ignored::parsed(IgnoreReason::FailedFileWrite));
    }
}
