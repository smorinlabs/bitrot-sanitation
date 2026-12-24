//! Pi (`@earendil-works/pi`) adapter (verified against Pi 1.10.0; see
//! `docs/research/pi.md`).
//!
//! Pi has no declarative command hooks: the companion TypeScript extension
//! subscribes to in-process lifecycle events (`session_start`,
//! `session_shutdown`, `session_compact`, `tool_call`, `tool_result`) and
//! spawns `brot hook pi <event>` with a JSON object on stdin:
//!
//! | Event | Pi event (`type`) | Maps to |
//! |---|---|---|
//! | `session-start` | `session_start` | session start (`startup`, `fork`, `clear` for `new`, `resume` for `resume`/`reload`); carries optional `forkedFrom` and `clearedFrom` read from the parent/previous JSONL header |
//! | `session-end` | `session_shutdown` | `reason: "reload"` maps to [`EventKind::ExecutionEnded`] so the session stays `active`; all other reasons map to [`EventKind::SessionEnd`] |
//! | `pre-tool` | `tool_call` | `bash` commands for the raw-delete guard (`[guard] mode`); other tools (including `powershell`) are ignored (`untracked-tool`) |
//! | `post-tool-use` | `tool_result` | `bash` and `write` tool uses (`write` maps to [`FileChange::Unknown`] per D5); other tools (including `powershell`) are ignored |
//! | `post-compact` | `session_compact` | [`EventKind::Compacted`] (re-injects bounded context via `{"context": …}`) |
//!
//! Any other event name is ignored unread.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::event::{EventKind, FileChange, HookEvent, IgnoreReason, Ignored, Parsed, ToolUse};
use super::json::{self, path_at, required, str_at};
use crate::error::BrotError;
use crate::model::{Harness, StartSource};

/// The event names this adapter handles.
pub const EVENTS: &[&str] = &[
    "session-start",
    "session-end",
    "pre-tool",
    "post-tool-use",
    "post-compact",
];

/// Parse one payload forwarded by the Pi extension.
///
/// # Errors
/// `BROT201` for invalid JSON, a mismatched `type`, or a missing required
/// field.
pub fn parse(event: &str, payload: &[u8]) -> Result<Parsed, BrotError> {
    if !EVENTS.contains(&event) {
        return Ok(Ignored::parsed(IgnoreReason::UnknownEvent));
    }
    let v = json::object(payload)?;
    check_event_type(&v, event)?;
    let session = json::required_id(&v, "/sessionId")?;
    let cwd = path_at(&v, "/cwd");
    let transcript = path_at(&v, "/sessionFile");
    let kind = match event {
        "session-start" => {
            let forked_from = json::opt_id(&v, "/forkedFrom")?;
            let cleared_from = json::opt_id(&v, "/clearedFrom")?;
            let source = start_source(str_at(&v, "/reason"), forked_from.is_some());
            EventKind::SessionStart {
                source,
                forked_from,
                cleared_from,
                synthetic: false,
            }
        }
        "session-end" => match str_at(&v, "/reason") {
            Some("reload") => EventKind::ExecutionEnded {
                reason: "reload".to_owned(),
            },
            other => EventKind::SessionEnd {
                reason: json::reason(other),
            },
        },
        "post-compact" => EventKind::Compacted,
        "pre-tool" => match pre_tool(&v, cwd.as_deref()) {
            Ok((command, tool_cwd)) => EventKind::PreToolUse {
                command,
                cwd: tool_cwd,
            },
            Err(reason) => return Ok(Ignored::parsed(reason)),
        },
        _ => match tool(&v, cwd.as_deref())? {
            Ok(tool) => EventKind::ToolUsed { tool },
            Err(reason) => return Ok(Ignored::parsed(reason)),
        },
    };
    let call_id = matches!(kind, EventKind::ToolUsed { .. })
        .then(|| json::opt_call_id(&v, "/toolCallId").or_else(|| json::opt_call_id(&v, "/call_id")))
        .flatten();
    Ok(Parsed::Event(HookEvent {
        harness: Harness::Pi,
        session,
        subagent: None,
        cwd,
        transcript,
        call_id,
        instance_id: None,
        pid: None,
        kind,
    }))
}

/// Validate Pi's native `type` field when present without quoting it (H1).
fn check_event_type(v: &Value, event: &str) -> Result<(), BrotError> {
    let want = match event {
        "session-start" => "session_start",
        "session-end" => "session_shutdown",
        "pre-tool" => "tool_call",
        "post-tool-use" => "tool_result",
        "post-compact" => "session_compact",
        _ => return Ok(()),
    };
    match v.get("type").and_then(Value::as_str) {
        Some(ty) if ty != want => Err(json::bad("payload type does not match the event")),
        _ => Ok(()),
    }
}

/// Map Pi's `session_start` `reason` (and CLI `--fork` `forkedFrom`) to
/// [`StartSource`].
///
/// CLI `pi --fork <file>` emits `reason: "startup"` alongside a session header
/// containing `parentSession` (forwarded as `forkedFrom`), so `startup` (or an
/// omitted reason) with `forkedFrom` maps to [`StartSource::Fork`].
fn start_source(reason: Option<&str>, has_forked_from: bool) -> StartSource {
    match reason {
        Some("fork") => StartSource::Fork,
        Some("startup") | None if has_forked_from => StartSource::Fork,
        Some("startup") | None => StartSource::Startup,
        Some("new") => StartSource::Clear,
        Some("resume" | "reload") => StartSource::Resume,
        Some(_) => StartSource::Unknown,
    }
}

fn pre_tool(v: &Value, cwd: Option<&Path>) -> Result<(String, Option<PathBuf>), IgnoreReason> {
    let name = json::tool_name(v, "/toolName")?;
    if name != "bash" {
        return Err(IgnoreReason::UntrackedTool(name));
    }
    let command = json::command(v, "/input/command")?;
    Ok((command, cwd.map(Path::to_path_buf)))
}

fn bash_status(v: &Value) -> (bool, bool) {
    let is_error = v.pointer("/isError").and_then(Value::as_bool);
    let exit_code = v
        .pointer("/exitCode")
        .or_else(|| v.pointer("/structuredContent/exit_code"))
        .and_then(Value::as_i64);
    let failed = match (is_error, exit_code) {
        (Some(true), _) => true,
        (_, Some(code)) => code != 0,
        (Some(false), None) => false,
        (None, None) => true,
    };
    let exit_known = is_error.is_some() || exit_code.is_some();
    (failed, exit_known)
}

fn tool_output(v: &Value) -> Option<String> {
    if let Some(s) = str_at(v, "/output") {
        return Some(s.to_owned());
    }
    if let Some(s) = str_at(v, "/structuredContent/output") {
        return Some(s.to_owned());
    }
    let parts: Vec<&str> = v
        .pointer("/content")
        .and_then(Value::as_array)?
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .filter(|text| !text.is_empty())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

fn tool(v: &Value, cwd: Option<&Path>) -> Result<Result<ToolUse, IgnoreReason>, BrotError> {
    let name = match json::tool_name(v, "/toolName") {
        Ok(n) => n,
        Err(reason) => return Ok(Err(reason)),
    };
    let is_error = v.pointer("/isError").and_then(Value::as_bool) == Some(true);
    Ok(match name.as_str() {
        "bash" => json::command(v, "/input/command").map(|command| {
            let (failed, exit_known) = bash_status(v);
            ToolUse::Shell {
                command,
                cwd: cwd.map(Path::to_path_buf),
                failed,
                exit_known,
                pending: false,
                output: tool_output(v),
            }
        }),
        "write" if is_error => Err(IgnoreReason::FailedFileWrite),
        "write" => Ok(ToolUse::FileWrite {
            path: json::write_path(required(v, "/input/path")?, cwd),
            change: FileChange::Unknown,
        }),
        _ => Err(IgnoreReason::UntrackedTool(name)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hook::WritePath;

    #[test]
    fn unknown_events_are_ignored_without_reading_the_payload() {
        for ev in ["turn-end", "agent-end", "context", "before-agent-start"] {
            let p = parse(ev, b"not json").expect("unknown event ignores unread");
            assert_eq!(p, Ignored::parsed(IgnoreReason::UnknownEvent), "{ev}");
        }
    }

    #[test]
    fn session_start_maps_reasons_and_lineage_ids() {
        let startup = br#"{
            "type": "session_start",
            "reason": "startup",
            "sessionId": "11111111-1111-4111-8111-111111111111",
            "cwd": "/work/repo",
            "sessionFile": "/Users/USER/.pi/agent/sessions/--work-repo--/2026-12-17_11111111.jsonl"
        }"#;
        assert_eq!(
            parse("session-start", startup).unwrap(),
            Parsed::Event(HookEvent {
                harness: Harness::Pi,
                session: "11111111-1111-4111-8111-111111111111".to_owned(),
                subagent: None,
                cwd: Some(PathBuf::from("/work/repo")),
                transcript: Some(PathBuf::from(
                    "/Users/USER/.pi/agent/sessions/--work-repo--/2026-12-17_11111111.jsonl"
                )),
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::SessionStart {
                    source: StartSource::Startup,
                    forked_from: None,
                    cleared_from: None,
                    synthetic: false,
                },
            })
        );

        let cli_fork = br#"{
            "type": "session_start",
            "reason": "startup",
            "sessionId": "22222222-2222-4222-8222-222222222222",
            "forkedFrom": "11111111-1111-4111-8111-111111111111"
        }"#;
        assert_eq!(
            parse("session-start", cli_fork).unwrap(),
            Parsed::Event(HookEvent {
                harness: Harness::Pi,
                session: "22222222-2222-4222-8222-222222222222".to_owned(),
                subagent: None,
                cwd: None,
                transcript: None,
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::SessionStart {
                    source: StartSource::Fork,
                    forked_from: Some("11111111-1111-4111-8111-111111111111".to_owned()),
                    cleared_from: None,
                    synthetic: false,
                },
            })
        );

        let new_session = br#"{
            "type": "session_start",
            "reason": "new",
            "sessionId": "33333333-3333-4333-8333-333333333333",
            "clearedFrom": "11111111-1111-4111-8111-111111111111"
        }"#;
        assert_eq!(
            parse("session-start", new_session).unwrap(),
            Parsed::Event(HookEvent {
                harness: Harness::Pi,
                session: "33333333-3333-4333-8333-333333333333".to_owned(),
                subagent: None,
                cwd: None,
                transcript: None,
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::SessionStart {
                    source: StartSource::Clear,
                    forked_from: None,
                    cleared_from: Some("11111111-1111-4111-8111-111111111111".to_owned()),
                    synthetic: false,
                },
            })
        );

        for reason in ["resume", "reload"] {
            let payload =
                format!(r#"{{"type":"session_start","reason":"{reason}","sessionId":"s1"}}"#);
            let Parsed::Event(ev) = parse("session-start", payload.as_bytes()).unwrap() else {
                panic!("expected event");
            };
            assert_eq!(
                ev.kind,
                EventKind::SessionStart {
                    source: StartSource::Resume,
                    forked_from: None,
                    cleared_from: None,
                    synthetic: false,
                },
                "{reason}"
            );
        }
    }

    #[test]
    fn session_end_treats_reload_as_execution_ended_and_other_reasons_as_ended() {
        let reload = br#"{"type":"session_shutdown","reason":"reload","sessionId":"s1"}"#;
        let Parsed::Event(ev) = parse("session-end", reload).unwrap() else {
            panic!("expected event");
        };
        assert_eq!(
            ev.kind,
            EventKind::ExecutionEnded {
                reason: "reload".to_owned(),
            }
        );

        for reason in ["quit", "new", "fork", "resume"] {
            let payload =
                format!(r#"{{"type":"session_shutdown","reason":"{reason}","sessionId":"s1"}}"#);
            let Parsed::Event(ev) = parse("session-end", payload.as_bytes()).unwrap() else {
                panic!("expected event");
            };
            assert_eq!(
                ev.kind,
                EventKind::SessionEnd {
                    reason: reason.to_owned(),
                }
            );
        }
    }

    #[test]
    fn post_tool_bash_checks_error_exit_code_and_output_sources() {
        let structured = br#"{
            "type": "tool_result",
            "sessionId": "s1",
            "cwd": "/work/repo",
            "toolName": "bash",
            "input": {"command": "gh pr create --fill"},
            "isError": false,
            "structuredContent": {
                "output": "https://github.com/org/repo/pull/42\n",
                "exit_code": 0
            }
        }"#;
        let Parsed::Event(ev) = parse("post-tool-use", structured).unwrap() else {
            panic!("expected event");
        };
        assert_eq!(
            ev.kind,
            EventKind::ToolUsed {
                tool: ToolUse::Shell {
                    command: "gh pr create --fill".to_owned(),
                    cwd: Some(PathBuf::from("/work/repo")),
                    failed: false,
                    exit_known: true,
                    pending: false,
                    output: Some("https://github.com/org/repo/pull/42\n".to_owned()),
                }
            }
        );

        let content_only = br#"{
            "type": "tool_result",
            "sessionId": "s1",
            "toolName": "bash",
            "input": {"command": "git worktree add ../wt -b feat"},
            "isError": false,
            "content": [
                {"type": "text", "text": "Preparing worktree"},
                {"type": "text", "text": "HEAD is now at abc"}
            ]
        }"#;
        let Parsed::Event(ev) = parse("post-tool-use", content_only).unwrap() else {
            panic!("expected event");
        };
        assert_eq!(
            ev.kind,
            EventKind::ToolUsed {
                tool: ToolUse::Shell {
                    command: "git worktree add ../wt -b feat".to_owned(),
                    cwd: None,
                    failed: false,
                    exit_known: true,
                    pending: false,
                    output: Some("Preparing worktree\nHEAD is now at abc".to_owned()),
                }
            }
        );

        // Missing both isError and exitCode fails closed (failed = true, exit_known = false).
        let unknown_status = br#"{
            "type": "tool_result",
            "sessionId": "s1",
            "toolName": "bash",
            "input": {"command": "git branch feat"}
        }"#;
        let Parsed::Event(ev) = parse("post-tool-use", unknown_status).unwrap() else {
            panic!("expected event");
        };
        assert!(matches!(
            ev.kind,
            EventKind::ToolUsed {
                tool: ToolUse::Shell {
                    failed: true,
                    exit_known: false,
                    pending: false,
                    ..
                }
            }
        ));

        // Non-zero exitCode fails even if isError is false.
        let nonzero = br#"{
            "type": "tool_result",
            "sessionId": "s1",
            "toolName": "bash",
            "input": {"command": "git worktree add ../wt"},
            "isError": false,
            "exitCode": 128
        }"#;
        let Parsed::Event(ev) = parse("post-tool-use", nonzero).unwrap() else {
            panic!("expected event");
        };
        assert!(matches!(
            ev.kind,
            EventKind::ToolUsed {
                tool: ToolUse::Shell {
                    failed: true,
                    exit_known: true,
                    pending: false,
                    ..
                }
            }
        ));
    }

    #[test]
    fn write_maps_to_unknown_and_powershell_is_untracked() {
        let write_ok = br#"{
            "type": "tool_result",
            "sessionId": "s1",
            "cwd": "/work/repo",
            "toolName": "write",
            "input": {"path": "notes/scratch.md"},
            "isError": false
        }"#;
        let Parsed::Event(ev) = parse("post-tool-use", write_ok).unwrap() else {
            panic!("expected event");
        };
        assert_eq!(
            ev.kind,
            EventKind::ToolUsed {
                tool: ToolUse::FileWrite {
                    path: WritePath::Absolute(PathBuf::from("/work/repo/notes/scratch.md")),
                    change: FileChange::Unknown,
                }
            }
        );

        let write_err = br#"{
            "type": "tool_result",
            "sessionId": "s1",
            "toolName": "write",
            "input": {"path": "/work/repo/nope.md"},
            "isError": true
        }"#;
        assert_eq!(
            parse("post-tool-use", write_err).unwrap(),
            Ignored::parsed(IgnoreReason::FailedFileWrite)
        );

        let powershell = br#"{
            "type": "tool_result",
            "sessionId": "s1",
            "toolName": "powershell",
            "input": {"command": "Remove-Item foo"},
            "isError": false
        }"#;
        assert_eq!(
            parse("post-tool-use", powershell).unwrap(),
            Ignored::parsed(IgnoreReason::UntrackedTool("powershell".to_owned()))
        );
        let pre_ps = br#"{
            "type": "tool_call",
            "sessionId": "s1",
            "toolName": "powershell",
            "input": {"command": "Remove-Item foo"}
        }"#;
        assert_eq!(
            parse("pre-tool", pre_ps).unwrap(),
            Ignored::parsed(IgnoreReason::UntrackedTool("powershell".to_owned()))
        );
    }

    #[test]
    fn mismatched_type_and_relative_paths_are_rejected_or_dropped() {
        let mismatched = br#"{"type":"tool_result","sessionId":"s1"}"#;
        let err = parse("session-start", mismatched).unwrap_err();
        assert!(err.message.contains("type"), "{}", err.message);
        assert!(!err.message.contains("tool_result"), "{}", err.message);

        let relative = br#"{
            "type": "session_start",
            "sessionId": "s1",
            "cwd": "relative/dir",
            "sessionFile": "relative.jsonl"
        }"#;
        let Parsed::Event(ev) = parse("session-start", relative).unwrap() else {
            panic!("expected event");
        };
        assert_eq!(ev.cwd, None);
        assert_eq!(ev.transcript, None);
    }
}
