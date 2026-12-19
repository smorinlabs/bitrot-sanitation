//! Antigravity (`agy`) adapter (from Antigravity CLI 1.5.16 and official
//! lifecycle hook documentation).
//!
//! Event names: `session-start`, `pre-tool`, `post-tool-use`, `stop`. Any
//! other name is ignored unread.
//!
//! - All payload keys use camelCase (protojson encoding): `conversationId`,
//!   `cwd`, `workspacePaths`, `transcriptPath`, `hookEventName`, `toolCall`.
//! - `cwd` is preferred when present; if absent, the first absolute path in
//!   `workspacePaths` is used. A relative `cwd` counts as unknown and does not
//!   fall back to `workspacePaths`.
//! - `SessionStart` maps to [`EventKind::SessionStart`] (`startup`).
//! - `PostToolUse` reports runtime failure via a non-empty top-level `error`
//!   string (there is no `PostToolUseFailure` event and no tool stdout/output).
//!   - `run_command`: `toolCall.args.CommandLine` and optional
//!     `toolCall.args.Cwd` (a relative `Cwd` is unknown; an absent one falls
//!     back to the session directory).
//!   - `write_file` (CLI tool): `toolCall.args.Path`. Creates a new file and
//!     fails if it already exists unless `Overwrite: true` or `Append: true`;
//!     therefore a successful call with neither flag set maps to
//!     [`FileChange::Created`], and one with either flag set maps to
//!     [`FileChange::Unknown`].
//!   - `write_to_file` (App/IDE tool): `toolCall.args.TargetFile`. Same
//!     creation semantics for `Overwrite`.
//!   - All other tools (`read_file`, `view_file`, `edit_file`,
//!     `replace_file_content`, etc.) are ignored (`untracked-tool`).
//! - `Stop` fires when an execution loop/turn terminates (`terminationReason`,
//!   `fullyIdle`), not necessarily when the conversation is closed. It maps to
//!   [`EventKind::ExecutionEnded`] so active sessions are stamped without being
//!   falsely marked `ended`.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::event::{EventKind, FileChange, HookEvent, IgnoreReason, Ignored, Parsed, ToolUse};
use super::json::{self, path_at, required, str_at};
use crate::error::BrotError;
use crate::model::{Harness, StartSource};

/// The event names this adapter handles.
pub const EVENTS: &[&str] = &["session-start", "pre-tool", "post-tool-use", "stop"];

/// Parse one Antigravity hook payload.
///
/// # Errors
/// `BROT201` for invalid JSON, a mismatched `hookEventName`, or a missing
/// required field.
pub fn parse(event: &str, payload: &[u8]) -> Result<Parsed, BrotError> {
    if !EVENTS.contains(&event) {
        return Ok(Ignored::parsed(IgnoreReason::UnknownEvent));
    }
    let v = json::object(payload)?;
    json::check_camel_event_name(&v, event)?;
    let session = json::required_id(&v, "/conversationId")?;
    let cwd = session_cwd(&v);
    let kind = match event {
        "session-start" => EventKind::SessionStart {
            source: str_at(&v, "/source")
                .map_or(StartSource::Startup, |s| json::start_source(Some(s))),
            forked_from: None,
            cleared_from: None,
        },
        "stop" => EventKind::ExecutionEnded {
            reason: json::reason(str_at(&v, "/terminationReason")),
        },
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
    Ok(Parsed::Event(HookEvent {
        harness: Harness::Antigravity,
        session,
        subagent: None,
        cwd,
        transcript: path_at(&v, "/transcriptPath"),
        kind,
    }))
}

/// The session directory: `cwd` when present (only if absolute), else the first
/// absolute path in `workspacePaths`.
fn session_cwd(v: &Value) -> Option<PathBuf> {
    if str_at(v, "/cwd").is_some() {
        return path_at(v, "/cwd");
    }
    v.get("workspacePaths")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .find(|p| p.is_absolute())
}

/// Whether `PostToolUse` reported a runtime tool failure via `error`.
fn is_failed(v: &Value) -> bool {
    match v.get("error") {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Bool(b)) => *b,
        Some(_) => true,
    }
}

/// Whether an optional boolean flag at `pointer` is explicitly false or absent
/// (fail-closed against unexpected types).
fn is_false_or_absent(v: &Value, pointer: &str) -> bool {
    matches!(
        v.pointer(pointer),
        None | Some(Value::Null | Value::Bool(false))
    )
}

fn pre_tool(v: &Value, cwd: Option<&Path>) -> Result<(String, Option<PathBuf>), IgnoreReason> {
    let name = json::tool_name(v, "/toolCall/name")?;
    if name != "run_command" {
        return Err(IgnoreReason::UntrackedTool(name));
    }
    let command = json::command(v, "/toolCall/args/CommandLine")?;
    let tool_cwd = match str_at(v, "/toolCall/args/Cwd") {
        Some(_) => path_at(v, "/toolCall/args/Cwd"),
        None => cwd.map(Path::to_path_buf),
    };
    Ok((command, tool_cwd))
}

fn tool(v: &Value, cwd: Option<&Path>) -> Result<Result<ToolUse, IgnoreReason>, BrotError> {
    let name = match json::tool_name(v, "/toolCall/name") {
        Ok(n) => n,
        Err(reason) => return Ok(Err(reason)),
    };
    let failed = is_failed(v);
    Ok(match name.as_str() {
        "run_command" => {
            json::command(v, "/toolCall/args/CommandLine").map(|command| ToolUse::Shell {
                command,
                // A relative `Cwd` is unknown (design §10.3), never the session
                // directory; only an absent one falls back to it.
                cwd: match str_at(v, "/toolCall/args/Cwd") {
                    Some(_) => path_at(v, "/toolCall/args/Cwd"),
                    None => cwd.map(Path::to_path_buf),
                },
                failed,
                exit_known: true,
                pending: false,
                // Antigravity PostToolUse does not carry tool output.
                output: None,
            })
        }
        "write_file" if failed => Err(IgnoreReason::FailedFileWrite),
        "write_file" => {
            let path = required(v, "/toolCall/args/Path")?;
            let change = if is_false_or_absent(v, "/toolCall/args/Overwrite")
                && is_false_or_absent(v, "/toolCall/args/Append")
            {
                FileChange::Created
            } else {
                FileChange::Unknown
            };
            Ok(ToolUse::FileWrite {
                path: json::write_path(path, cwd),
                change,
            })
        }
        "write_to_file" if failed => Err(IgnoreReason::FailedFileWrite),
        "write_to_file" => {
            let path = required(v, "/toolCall/args/TargetFile")?;
            let change = if is_false_or_absent(v, "/toolCall/args/Overwrite") {
                FileChange::Created
            } else {
                FileChange::Unknown
            };
            Ok(ToolUse::FileWrite {
                path: json::write_path(path, cwd),
                change,
            })
        }
        _ => Err(IgnoreReason::UntrackedTool(name)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hook::WritePath;

    #[test]
    fn unknown_events_are_ignored_without_reading_the_payload() {
        for ev in ["pre-tool-use", "pre-invocation", "post-invocation"] {
            let p = parse(ev, b"not json").expect("unknown event ignores unread");
            assert_eq!(p, Ignored::parsed(IgnoreReason::UnknownEvent), "{ev}");
        }
    }

    #[test]
    fn malformed_or_mismatched_payloads_are_errors() {
        assert!(parse("session-start", b"{").is_err());
        assert!(parse("session-start", b"[]").is_err());
        assert!(parse("session-start", br#"{"workspacePaths":["/w"]}"#).is_err());
        assert!(
            parse(
                "session-start",
                br#"{"conversationId":"c-1","hookEventName":"Stop"}"#
            )
            .is_err()
        );
        assert!(
            parse(
                "post-tool-use",
                br#"{"conversationId":"c-1","hookEventName":"PreToolUse","toolCall":{"name":"run_command","args":{"CommandLine":"ls"}}}"#
            )
            .is_err()
        );
    }

    #[test]
    fn session_start_reads_cwd_or_falls_back_to_workspace_paths() {
        let with_cwd = parse(
            "session-start",
            br#"{"conversationId":"c-1","cwd":"/w/cwd","workspacePaths":["/w/ws"],"transcriptPath":"/t/log.jsonl","hookEventName":"SessionStart"}"#,
        )
        .expect("parse with cwd");
        assert_eq!(
            with_cwd,
            Parsed::Event(HookEvent {
                harness: Harness::Antigravity,
                session: "c-1".to_owned(),
                subagent: None,
                cwd: Some(PathBuf::from("/w/cwd")),
                transcript: Some(PathBuf::from("/t/log.jsonl")),
                kind: EventKind::SessionStart {
                    source: StartSource::Startup,
                    forked_from: None,
                    cleared_from: None,
                },
            })
        );

        let fallback = parse(
            "session-start",
            br#"{"conversationId":"c-1","workspacePaths":["rel","/w/ws","/w/other"]}"#,
        )
        .expect("parse with workspacePaths");
        let Parsed::Event(ev) = fallback else {
            panic!("expected event");
        };
        assert_eq!(ev.cwd, Some(PathBuf::from("/w/ws")));

        // Explicit relative cwd is unknown and does not fall back to workspacePaths.
        let rel = parse(
            "session-start",
            br#"{"conversationId":"c-1","cwd":"rel/dir","workspacePaths":["/w/ws"]}"#,
        )
        .expect("parse with relative cwd");
        let Parsed::Event(ev) = rel else {
            panic!("expected event");
        };
        assert_eq!(ev.cwd, None);
    }

    #[test]
    fn post_tool_use_handles_run_command_success_failure_and_cwd() {
        let ok = parse(
            "post-tool-use",
            br#"{"conversationId":"c-1","workspacePaths":["/w/ws"],"error":"","toolCall":{"id":"t1","name":"run_command","args":{"CommandLine":"git branch feat","Cwd":"/w/sub"}}}"#,
        )
        .expect("run_command ok");
        assert_eq!(
            ok,
            Parsed::Event(HookEvent {
                harness: Harness::Antigravity,
                session: "c-1".to_owned(),
                subagent: None,
                cwd: Some(PathBuf::from("/w/ws")),
                transcript: None,
                kind: EventKind::ToolUsed {
                    tool: ToolUse::Shell {
                        command: "git branch feat".to_owned(),
                        cwd: Some(PathBuf::from("/w/sub")),
                        failed: false,
                        exit_known: true,
                        pending: false,
                        output: None,
                    },
                },
            })
        );

        let failed = parse(
            "post-tool-use",
            br#"{"conversationId":"c-1","cwd":"/w/ws","error":"exit status 1","toolCall":{"name":"run_command","args":{"CommandLine":"git branch feat"}}}"#,
        )
        .expect("run_command failed");
        let Parsed::Event(ev) = failed else {
            panic!("expected event");
        };
        assert_eq!(
            ev.kind,
            EventKind::ToolUsed {
                tool: ToolUse::Shell {
                    command: "git branch feat".to_owned(),
                    cwd: Some(PathBuf::from("/w/ws")),
                    failed: true,
                    exit_known: true,
                    pending: false,
                    output: None,
                },
            }
        );

        // Relative tool Cwd stays unknown rather than falling back to session cwd.
        let rel_cwd = parse(
            "post-tool-use",
            br#"{"conversationId":"c-1","cwd":"/w/ws","toolCall":{"name":"run_command","args":{"CommandLine":"git branch feat","Cwd":"sub"}}}"#,
        )
        .expect("run_command relative cwd");
        let Parsed::Event(ev) = rel_cwd else {
            panic!("expected event");
        };
        assert!(matches!(
            ev.kind,
            EventKind::ToolUsed {
                tool: ToolUse::Shell { cwd: None, .. }
            }
        ));
    }

    #[test]
    fn post_tool_use_handles_write_file_and_write_to_file_semantics() {
        for (payload, want_path, want_change) in [
            (
                br#"{"conversationId":"c-1","cwd":"/w","toolCall":{"name":"write_file","args":{"Path":"/w/new.txt"}}}"#
                    .as_slice(),
                WritePath::Absolute(PathBuf::from("/w/new.txt")),
                FileChange::Created,
            ),
            (
                br#"{"conversationId":"c-1","cwd":"/w","toolCall":{"name":"write_file","args":{"Path":"/w/new.txt","Overwrite":false,"Append":false}}}"#,
                WritePath::Absolute(PathBuf::from("/w/new.txt")),
                FileChange::Created,
            ),
            (
                br#"{"conversationId":"c-1","cwd":"/w","toolCall":{"name":"write_file","args":{"Path":"/w/old.txt","Overwrite":true}}}"#,
                WritePath::Absolute(PathBuf::from("/w/old.txt")),
                FileChange::Unknown,
            ),
            (
                br#"{"conversationId":"c-1","cwd":"/w","toolCall":{"name":"write_file","args":{"Path":"/w/old.txt","Append":true}}}"#,
                WritePath::Absolute(PathBuf::from("/w/old.txt")),
                FileChange::Unknown,
            ),
            (
                br#"{"conversationId":"c-1","cwd":"/w","toolCall":{"name":"write_to_file","args":{"TargetFile":"/w/app.txt","Overwrite":false}}}"#,
                WritePath::Absolute(PathBuf::from("/w/app.txt")),
                FileChange::Created,
            ),
            (
                br#"{"conversationId":"c-1","cwd":"/w","toolCall":{"name":"write_to_file","args":{"TargetFile":"/w/app.txt","Overwrite":true}}}"#,
                WritePath::Absolute(PathBuf::from("/w/app.txt")),
                FileChange::Unknown,
            ),
        ] {
            let Parsed::Event(ev) = parse("post-tool-use", payload).expect("write parse") else {
                panic!("expected event");
            };
            assert_eq!(
                ev.kind,
                EventKind::ToolUsed {
                    tool: ToolUse::FileWrite {
                        path: want_path,
                        change: want_change,
                    }
                }
            );
        }

        // Failed file writes register nothing (ignored).
        for tool in ["write_file", "write_to_file"] {
            let p = format!(
                r#"{{"conversationId":"c-1","error":"file exists","toolCall":{{"name":"{tool}","args":{{"Path":"/a","TargetFile":"/a"}}}}}}"#
            );
            assert_eq!(
                parse("post-tool-use", p.as_bytes()).expect("failed write"),
                Ignored::parsed(IgnoreReason::FailedFileWrite)
            );
        }
    }

    #[test]
    fn untracked_tools_and_stop_are_handled_cleanly() {
        for tool in [
            "read_file",
            "view_file",
            "edit_file",
            "replace_file_content",
        ] {
            let p =
                format!(r#"{{"conversationId":"c-1","toolCall":{{"name":"{tool}","args":{{}}}}}}"#);
            assert_eq!(
                parse("post-tool-use", p.as_bytes()).expect("untracked tool"),
                Ignored::parsed(IgnoreReason::UntrackedTool(tool.to_owned()))
            );
        }

        let stop = parse(
            "stop",
            br#"{"conversationId":"c-1","hookEventName":"Stop","terminationReason":"NO_TOOL_CALL","fullyIdle":true,"workspacePaths":["/w"]}"#,
        )
        .expect("stop");
        assert_eq!(
            stop,
            Parsed::Event(HookEvent {
                harness: Harness::Antigravity,
                session: "c-1".to_owned(),
                subagent: None,
                cwd: Some(PathBuf::from("/w")),
                transcript: None,
                kind: EventKind::ExecutionEnded {
                    reason: "NO_TOOL_CALL".to_owned(),
                },
            })
        );
    }
}
