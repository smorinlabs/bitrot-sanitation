//! Antigravity (`agy`) adapter (from Antigravity CLI 1.5.22+ / App 2.38.0+ and
//! official lifecycle hook documentation; backward-compatible with 1.5.16).
//!
//! Event names: `session-start`, `pre-tool`, `post-tool-use`, `stop`. Any
//! other name is ignored unread.
//!
//! - All payload keys use camelCase (protojson encoding): `conversationId`,
//!   `rootConversationId`, `cwd`, `workspacePaths`, `transcriptPath`,
//!   `hookEventName`, `toolCall`, `result`, `error`.
//! - When `rootConversationId` is present and differs from `conversationId`,
//!   the event came from inside a subagent: `HookEvent::session` is
//!   `rootConversationId` (the parent) and `HookEvent::subagent` is
//!   `Some(conversationId)` (the child). When absent or equal, `subagent` is
//!   `None`.
//! - `cwd` is preferred when present; if absent, the first absolute path in
//!   `workspacePaths` is used. A relative `cwd` counts as unknown and does not
//!   fall back to `workspacePaths`.
//! - `SessionStart` maps to [`EventKind::SessionStart`] (`subagent` when
//!   `rootConversationId != conversationId`, else `startup` or payload
//!   `source`).
//! - `PostToolUse` reports runtime failure via a non-empty top-level `error`
//!   string (there is no `PostToolUseFailure` event); for `run_command`, a
//!   non-zero exit code in `result` (`"Command exited with code <N>."`) also
//!   marks the command failed, and the command output (after
//!   `"Command output:\n"` when present, or raw `result` otherwise) is
//!   extracted so `gh pr create` PR URLs are auto-detected.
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
    let own = json::required_id(&v, "/conversationId")?;
    let root = json::opt_id(&v, "/rootConversationId")?;
    let (session, subagent) = match root.filter(|r| *r != own) {
        Some(parent) => (parent, Some(own)),
        None => (own, None),
    };
    let cwd = session_cwd(&v);
    let kind = match event {
        "session-start" => EventKind::SessionStart {
            source: if subagent.is_some() {
                StartSource::Subagent
            } else {
                str_at(&v, "/source").map_or(StartSource::Startup, |s| json::start_source(Some(s)))
            },
            forked_from: None,
            cleared_from: None,
            synthetic: false,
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
    let call_id = matches!(kind, EventKind::ToolUsed { .. })
        .then(|| json::opt_call_id(&v, "/toolCall/id"))
        .flatten();
    Ok(Parsed::Event(HookEvent {
        harness: Harness::Antigravity,
        session,
        subagent,
        cwd,
        transcript: path_at(&v, "/transcriptPath"),
        call_id,
        instance_id: None,
        pid: None,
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

/// Parse `PostToolUse.result` for `run_command` (Antigravity CLI v1.5.22+ /
/// App v2.38.0+): returns `(non_zero_exit, output)`.
fn run_command_result(v: &Value) -> (bool, Option<String>) {
    let Some(result) = str_at(v, "/result") else {
        return (false, None);
    };
    let exit_code = result_exit_code(result);
    let exit_failed = exit_code.is_some_and(|code| code != 0);
    let output = extract_command_output(result, exit_code.is_some());
    (exit_failed, output)
}

/// Exit status from Antigravity's `"Command exited with code <N>."` header.
fn result_exit_code(result: &str) -> Option<i64> {
    let first = result.lines().next()?.trim();
    let rest = first.strip_prefix("Command exited with code ")?;
    let code = rest.strip_suffix('.').unwrap_or(rest);
    code.parse::<i64>().ok()
}

/// Extract clean command output after a `"Command output:"` header line when
/// present, or raw `result` otherwise (returning `None` for wrapper-only
/// status lines or empty output).
fn extract_command_output(result: &str, has_exit_header: bool) -> Option<String> {
    let body = if let Some(after) = split_command_output(result) {
        after
    } else if has_exit_header && result.lines().filter(|l| !l.trim().is_empty()).count() == 1 {
        return None;
    } else {
        result
    };
    (!body.is_empty()).then(|| body.to_owned())
}

fn split_command_output(result: &str) -> Option<&str> {
    const HEADER: &str = "Command output:";
    let mut pos = 0;
    for line in result.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        pos += line.len();
        if trimmed == HEADER {
            return Some(&result[pos..]);
        }
    }
    None
}

fn tool(v: &Value, cwd: Option<&Path>) -> Result<Result<ToolUse, IgnoreReason>, BrotError> {
    let name = match json::tool_name(v, "/toolCall/name") {
        Ok(n) => n,
        Err(reason) => return Ok(Err(reason)),
    };
    let failed = is_failed(v);
    Ok(match name.as_str() {
        "run_command" => {
            let (result_failed, output) = run_command_result(v);
            json::command(v, "/toolCall/args/CommandLine").map(|command| ToolUse::Shell {
                command,
                // A relative `Cwd` is unknown (design §10.3), never the session
                // directory; only an absent one falls back to it.
                cwd: match str_at(v, "/toolCall/args/Cwd") {
                    Some(_) => path_at(v, "/toolCall/args/Cwd"),
                    None => cwd.map(Path::to_path_buf),
                },
                failed: failed || result_failed,
                exit_known: true,
                pending: false,
                output,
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
                call_id: Some("t1".to_owned()),
                instance_id: None,
                pid: None,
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
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::ExecutionEnded {
                    reason: "NO_TOOL_CALL".to_owned(),
                },
            })
        );
    }

    #[test]
    fn post_tool_use_parses_result_output_and_exit_code() {
        let parse_shell = |payload: &[u8]| -> (bool, Option<String>) {
            let Parsed::Event(ev) = parse("post-tool-use", payload).expect("parse") else {
                panic!("expected event");
            };
            match ev.kind {
                EventKind::ToolUsed {
                    tool: ToolUse::Shell { failed, output, .. },
                } => (failed, output),
                other => panic!("unexpected kind: {other:?}"),
            }
        };

        // Wrapped exit 0 with output extracts clean output after "Command output:\n".
        assert_eq!(
            parse_shell(
                br#"{"conversationId":"c-1","cwd":"/w","error":"","result":"Command exited with code 0.\n\nCommand output:\nhttps://github.com/acme/demo/pull/42\n","toolCall":{"name":"run_command","args":{"CommandLine":"gh pr create"}}}"#
            ),
            (false, Some("https://github.com/acme/demo/pull/42\n".to_owned()))
        );

        // CRLF wrapper is handled cleanly.
        assert_eq!(
            parse_shell(
                br#"{"conversationId":"c-1","cwd":"/w","error":"","result":"Command exited with code 0.\r\n\r\nCommand output:\r\nhttps://github.com/acme/demo/pull/42\r\n","toolCall":{"name":"run_command","args":{"CommandLine":"gh pr create"}}}"#
            ),
            (false, Some("https://github.com/acme/demo/pull/42\r\n".to_owned()))
        );

        // Non-zero exit code in `result` marks failed even when `error` is empty.
        assert_eq!(
            parse_shell(
                br#"{"conversationId":"c-1","cwd":"/w","error":"","result":"Command exited with code 1.\n\nCommand output:\nfatal: bad ref\n","toolCall":{"name":"run_command","args":{"CommandLine":"git branch x"}}}"#
            ),
            (true, Some("fatal: bad ref\n".to_owned()))
        );

        // Wrapper-only status line with no output section.
        assert_eq!(
            parse_shell(
                br#"{"conversationId":"c-1","cwd":"/w","error":"","result":"Command exited with code 1.","toolCall":{"name":"run_command","args":{"CommandLine":"false"}}}"#
            ),
            (true, None)
        );
        assert_eq!(
            parse_shell(
                br#"{"conversationId":"c-1","cwd":"/w","error":"","result":"Command exited with code 0.","toolCall":{"name":"run_command","args":{"CommandLine":"true"}}}"#
            ),
            (false, None)
        );
        assert_eq!(
            parse_shell(
                br#"{"conversationId":"c-1","cwd":"/w","error":"","result":"Command exited with code 0.\n\nCommand output:\n","toolCall":{"name":"run_command","args":{"CommandLine":"true"}}}"#
            ),
            (false, None)
        );

        // Raw `result` without wrapper is passed through as output.
        assert_eq!(
            parse_shell(
                br#"{"conversationId":"c-1","cwd":"/w","error":"","result":"https://github.com/acme/demo/pull/42\n","toolCall":{"name":"run_command","args":{"CommandLine":"gh pr create"}}}"#
            ),
            (false, Some("https://github.com/acme/demo/pull/42\n".to_owned()))
        );

        // Non-empty `error` still forces `failed: true` even if result says exit 0.
        assert_eq!(
            parse_shell(
                br#"{"conversationId":"c-1","cwd":"/w","error":"timeout","result":"Command exited with code 0.\n\nCommand output:\nok\n","toolCall":{"name":"run_command","args":{"CommandLine":"gh pr create"}}}"#
            ),
            (true, Some("ok\n".to_owned()))
        );
    }

    #[test]
    fn root_conversation_id_links_subagent_and_ignores_self() {
        // Subagent events put parent in `session` and child in `subagent`.
        for (ev, payload) in [
            (
                "session-start",
                br#"{"conversationId":"child-1","rootConversationId":"root-1","cwd":"/w","transcriptPath":"/t/child.jsonl","hookEventName":"SessionStart"}"#.as_slice(),
            ),
            (
                "pre-tool",
                br#"{"conversationId":"child-1","rootConversationId":"root-1","cwd":"/w","hookEventName":"PreToolUse","toolCall":{"name":"run_command","args":{"CommandLine":"ls"}}}"#,
            ),
            (
                "post-tool-use",
                br#"{"conversationId":"child-1","rootConversationId":"root-1","cwd":"/w","hookEventName":"PostToolUse","toolCall":{"name":"run_command","args":{"CommandLine":"ls"}}}"#,
            ),
            (
                "stop",
                br#"{"conversationId":"child-1","rootConversationId":"root-1","cwd":"/w","hookEventName":"Stop","terminationReason":"NO_TOOL_CALL"}"#,
            ),
        ] {
            let Parsed::Event(parsed) = parse(ev, payload).expect(ev) else {
                panic!("expected event for {ev}");
            };
            assert_eq!(parsed.session, "root-1", "{ev}");
            assert_eq!(parsed.subagent.as_deref(), Some("child-1"), "{ev}");
            if ev == "session-start" {
                assert_eq!(
                    parsed.kind,
                    EventKind::SessionStart {
                        source: StartSource::Subagent,
                        forked_from: None,
                        cleared_from: None,
                        synthetic: false,
                    }
                );
            }
        }

        // Top-level conversation (`rootConversationId == conversationId`) has no subagent.
        for (ev, payload) in [
            (
                "session-start",
                br#"{"conversationId":"root-1","rootConversationId":"root-1","cwd":"/w","hookEventName":"SessionStart"}"#.as_slice(),
            ),
            (
                "post-tool-use",
                br#"{"conversationId":"root-1","rootConversationId":"root-1","cwd":"/w","hookEventName":"PostToolUse","toolCall":{"name":"run_command","args":{"CommandLine":"ls"}}}"#,
            ),
            (
                "stop",
                br#"{"conversationId":"root-1","rootConversationId":"root-1","cwd":"/w","hookEventName":"Stop"}"#,
            ),
        ] {
            let Parsed::Event(parsed) = parse(ev, payload).expect(ev) else {
                panic!("expected event for {ev}");
            };
            assert_eq!(parsed.session, "root-1", "{ev}");
            assert_eq!(parsed.subagent, None, "{ev}");
        }

        // Invalid `rootConversationId` (control char or over 256 bytes) is an error.
        let long = "r".repeat(257);
        for bad in [long.as_str(), "root\n1", "root\0id"] {
            let payload = serde_json::json!({
                "conversationId": "child-1",
                "rootConversationId": bad,
                "hookEventName": "SessionStart",
            });
            assert!(parse("session-start", payload.to_string().as_bytes()).is_err());
        }
    }
}
