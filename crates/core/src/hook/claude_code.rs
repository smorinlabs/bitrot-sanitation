//! Claude Code adapter (captured from 2.1.325; P04-TS01).
//!
//! Event names (FR-HOOK-19, P24): `session-start`, `session-end`,
//! `pre-tool`, `post-tool-use`, `post-tool-use-failure`, `subagent-start`,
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

use super::event::{
    EventKind, FileChange, HookEvent, IgnoreReason, Ignored, Parsed, PreToolTarget, ToolUse,
};
use super::json::{self, path_at, required, str_at};
use crate::error::BrotError;
use crate::model::Harness;

/// The event names this adapter (and Codex's / Muse's) handles.
pub const EVENTS: &[&str] = &[
    "session-start",
    "session-end",
    "pre-tool",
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
    parse_shaped_with_pre(Harness::ClaudeCode, event, payload, pre_tool_claude, tool)
}

/// How one harness maps a successful-or-failed tool payload.
pub(super) type ToolMap = fn(&Value, bool) -> Result<Result<ToolUse, IgnoreReason>, BrotError>;

/// How one harness maps a pre-tool payload into either shell `PreToolUse` or
/// structured `PreToolTargets`.
pub(super) type PreToolMap = fn(&Value) -> Result<EventKind, IgnoreReason>;

/// The Claude-shaped payload both Claude Code and Codex send.
pub(super) fn parse_shaped_with_pre(
    harness: Harness,
    event: &str,
    payload: &[u8],
    pre_map: PreToolMap,
    tool_map: ToolMap,
) -> Result<Parsed, BrotError> {
    if !EVENTS.contains(&event) {
        return Ok(Ignored::parsed(IgnoreReason::UnknownEvent));
    }
    let v = json::object(payload)?;
    if harness == Harness::Codex {
        if !json::event_name_matches_leniently(&v, event) {
            return Ok(Ignored::parsed(IgnoreReason::EventNameMismatch));
        }
    } else {
        json::check_event_name(&v, event)?;
    }
    let session = json::required_id(&v, "/session_id")?;
    let agent = json::opt_id(&v, "/agent_id")?;
    let kind = match event {
        "session-start" => EventKind::SessionStart {
            source: json::start_source(str_at(&v, "/source")),
            forked_from: None,
            cleared_from: None,
            synthetic: false,
        },
        "session-end" => EventKind::SessionEnd {
            reason: json::reason(str_at(&v, "/reason")),
        },
        "subagent-start" => EventKind::SubagentStart {
            child: json::required_id(&v, "/agent_id")?,
            agent_type: str_at(&v, "/agent_type").map(str::to_owned),
        },
        "subagent-stop" => EventKind::SubagentStop {
            child: json::required_id(&v, "/agent_id")?,
        },
        "post-compact" => EventKind::Compacted,
        "pre-tool" => match pre_map(&v) {
            Ok(kind) => kind,
            Err(reason) => return Ok(Ignored::parsed(reason)),
        },
        _ => match tool_map(&v, event == "post-tool-use-failure")? {
            Ok(tool) => EventKind::ToolUsed { tool },
            Err(reason) => return Ok(Ignored::parsed(reason)),
        },
    };
    let call_id = matches!(kind, EventKind::ToolUsed { .. })
        .then(|| {
            json::opt_call_id(&v, "/tool_use_id").or_else(|| json::opt_call_id(&v, "/call_id"))
        })
        .flatten();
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
        call_id,
        instance_id: None,
        pid: None,
        kind,
    }))
}

fn pre_tool_claude(v: &Value) -> Result<EventKind, IgnoreReason> {
    let name = json::tool_name(v, "/tool_name")?;
    match name.as_str() {
        "Bash" => {
            let command = json::command(v, "/tool_input/command")?;
            Ok(EventKind::PreToolUse {
                command,
                cwd: path_at(v, "/cwd"),
            })
        }
        "ExitWorktree" => {
            if str_at(v, "/tool_input/action") != Some("remove") {
                return Err(IgnoreReason::UntrackedTool(name));
            }
            let cwd = path_at(v, "/cwd");
            let path = path_at(v, "/tool_input/worktreePath")
                .or_else(|| path_at(v, "/tool_input/path"))
                .or_else(|| cwd.clone())
                .ok_or(IgnoreReason::UntrackedTool(name))?;
            Ok(EventKind::PreToolTargets {
                targets: vec![PreToolTarget::HarnessWorktreeRemove { path, cwd }],
            })
        }
        _ => Err(IgnoreReason::UntrackedTool(name)),
    }
}

fn tool(v: &Value, failed: bool) -> Result<Result<ToolUse, IgnoreReason>, BrotError> {
    let name = match json::tool_name(v, "/tool_name") {
        Ok(n) => n,
        Err(reason) => return Ok(Err(reason)),
    };
    // A success carries a `tool_response` object; without one the exit
    // status is unknown, which counts as failed (E5).
    let responded = v.get("tool_response").is_some_and(Value::is_object);
    Ok(match name.as_str() {
        "Bash" => json::command(v, "/tool_input/command").map(|command| ToolUse::Shell {
            command,
            cwd: path_at(v, "/cwd"),
            failed: failed
                || !responded
                || v.pointer("/tool_response/interrupted") == Some(&Value::Bool(true)),
            exit_known: true,
            pending: false,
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
        "EnterWorktree" if !failed && responded => {
            if let Some(path) = path_at(v, "/tool_response/worktreePath") {
                Ok(ToolUse::WorktreeCreated {
                    path,
                    branch: str_at(v, "/tool_response/worktreeBranch").map(str::to_owned),
                    cwd: path_at(v, "/cwd"),
                })
            } else {
                Err(IgnoreReason::UntrackedTool(name))
            }
        }
        "ExitWorktree" if !failed && responded => {
            if str_at(v, "/tool_input/action") != Some("remove") {
                return Ok(Err(IgnoreReason::UntrackedTool(name)));
            }
            let cwd = path_at(v, "/cwd");
            let path = path_at(v, "/tool_response/worktreePath")
                .or_else(|| path_at(v, "/tool_input/worktreePath"))
                .or_else(|| path_at(v, "/tool_input/path"))
                .or_else(|| cwd.clone());
            match path {
                Some(path) => Ok(ToolUse::CloseTargets {
                    targets: vec![PreToolTarget::HarnessWorktreeRemove { path, cwd }],
                    output: None,
                }),
                None => Err(IgnoreReason::UntrackedTool(name)),
            }
        }
        _ => Err(IgnoreReason::UntrackedTool(name)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_events_are_ignored_without_reading_the_payload() {
        let p = parse("user-prompt-submit", b"not json").unwrap();
        assert_eq!(p, Ignored::parsed(IgnoreReason::UnknownEvent));
    }

    #[test]
    fn malformed_payloads_are_errors() {
        assert!(parse("session-start", b"{").is_err());
        assert!(parse("session-start", b"[]").is_err());
        assert!(parse("session-start", br#"{"source":"startup"}"#).is_err());
        // A command that is not a string is ignored, not an error (E7).
        assert_eq!(
            parse("post-tool-use", br#"{"session_id":"s","tool_name":"Bash"}"#).unwrap(),
            Ignored::parsed(IgnoreReason::UnreadableCommand)
        );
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
                    cleared_from: None,
                    synthetic: false,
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
