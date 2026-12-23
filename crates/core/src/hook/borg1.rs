//! Borg One (`borg1`) adapter (Shared Borg One Hook Contract v1).
//!
//! Event names: `session-start`, `session-end`, `pre-tool`, `post-tool-use`,
//! `post-tool-use-failure`. Any other name is ignored unread.
//!
//! Borg One hooks run with `format = "claude"`, sending snake_case JSON on
//! stdin (`session_id`, `transcript_path`, `cwd`, `permission_mode`,
//! `hook_event_name`) plus optional additive fields (`parent_session_id`,
//! `is_subagent`, `forked_from`, `cleared_from`, `tool_ok`, `tool_stdout`,
//! `tool_stderr`, `file_created`):
//!
//! - `SessionStart`: creates/reopens the session (`startup`, `resume`, `fork`,
//!   `clear`, `compact`). When `is_subagent` is `true` and `parent_session_id`
//!   names another session, maps to [`EventKind::SubagentStart`] so `parent`
//!   links `spawned` `child` (`rule = payload.parent_session_id`) without
//!   emitting parent context to the child. When `source == "compact"`, the
//!   dispatcher renders `post_compact_fyi` into the `SessionStart`
//!   `additionalContext` slot without starting a background refresh.
//! - `SessionEnd`: ends the session with `reason` (reusing the unstarted
//!   session ignore rule). For subagents (`is_subagent == true` or
//!   `reason == "subagent_complete"`) with `parent_session_id` or legacy
//!   `parent`, normalizes `(parent, Some(child))` so the `spawned` link is
//!   also recorded when an older `borg1` omitted `parent_session_id` at start.
//! - `PreToolUse`: checks `Bash` and `Monitor` (`tool_input.command`).
//! - `PostToolUse` (and `PostToolUseFailure`):
//!   - `Bash`: prefers `tool_ok` for failure detection, falling back to legacy
//!     `tool_response` suffixes (`[exit code N]`, `[timed out …]`, `[aborted]`,
//!     `failed to start bash: `), and prefers `tool_stdout` for stdout,
//!     falling back to `tool_response` split before `\n[stderr]\n` (treating
//!     `(no output)` as empty).
//!   - `Write`: ignores failed writes (`tool_ok == false`); maps `file_created`
//!     (`true` → `Created`, `false` → `Modified`, absent → `Unknown`).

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
    "post-tool-use-failure",
];

/// Parse one Borg One hook payload.
///
/// # Errors
/// `BROT201` for invalid JSON, a mismatched `hook_event_name`, an invalid
/// session/parent ID, or a missing required field.
pub fn parse(event: &str, payload: &[u8]) -> Result<Parsed, BrotError> {
    if !EVENTS.contains(&event) {
        return Ok(Ignored::parsed(IgnoreReason::UnknownEvent));
    }
    let v = json::object(payload)?;
    json::check_event_name(&v, event)?;
    let own = json::required_id(&v, "/session_id")?;
    let is_subagent = v
        .get("is_subagent")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let parent_session_id = json::opt_id(&v, "/parent_session_id")?;
    let cwd = if str_at(&v, "/cwd").is_some() {
        path_at(&v, "/cwd")
    } else if event == "session-end" {
        path_at(&v, "/repo_root")
    } else {
        None
    };
    let transcript = if str_at(&v, "/transcript_path").is_some() {
        path_at(&v, "/transcript_path")
    } else if event == "session-end" {
        path_at(&v, "/log_path")
    } else {
        None
    };
    let (session, subagent, kind) = match event {
        "session-start" => {
            let source = json::start_source(str_at(&v, "/source"));
            if is_subagent {
                match parent_session_id.filter(|p| *p != own) {
                    Some(parent) => (
                        parent,
                        None,
                        EventKind::SubagentStart {
                            child: own,
                            agent_type: None,
                        },
                    ),
                    None => (
                        own,
                        None,
                        EventKind::SessionStart {
                            source: StartSource::Subagent,
                            forked_from: None,
                            cleared_from: None,
                            synthetic: false,
                        },
                    ),
                }
            } else {
                let forked_from = json::opt_id(&v, "/forked_from")?.or_else(|| {
                    (source == StartSource::Fork)
                        .then_some(parent_session_id)
                        .flatten()
                });
                let cleared_from = json::opt_id(&v, "/cleared_from")?;
                (
                    own,
                    None,
                    EventKind::SessionStart {
                        source,
                        forked_from,
                        cleared_from,
                        synthetic: false,
                    },
                )
            }
        }
        "session-end" => {
            let reason = json::reason(str_at(&v, "/reason"));
            let legacy_parent = json::opt_id(&v, "/parent")?;
            let parent = parent_session_id.or(legacy_parent);
            let kind = EventKind::SessionEnd {
                reason: reason.clone(),
            };
            if is_subagent || reason == "subagent_complete" {
                subagent_split(own, true, parent, kind)
            } else {
                (own, None, kind)
            }
        }
        "pre-tool" => {
            let (command, tool_cwd) = match pre_tool(&v, cwd.as_deref()) {
                Ok(pair) => pair,
                Err(reason) => return Ok(Ignored::parsed(reason)),
            };
            subagent_split(
                own,
                is_subagent,
                parent_session_id,
                EventKind::PreToolUse {
                    command,
                    cwd: tool_cwd,
                },
            )
        }
        _ => {
            let tool = match tool(&v, event == "post-tool-use-failure", cwd.as_deref())? {
                Ok(t) => t,
                Err(reason) => return Ok(Ignored::parsed(reason)),
            };
            subagent_split(
                own,
                is_subagent,
                parent_session_id,
                EventKind::ToolUsed { tool },
            )
        }
    };
    let call_id = matches!(kind, EventKind::ToolUsed { .. })
        .then(|| {
            json::opt_call_id(&v, "/tool_use_id").or_else(|| json::opt_call_id(&v, "/call_id"))
        })
        .flatten();
    Ok(Parsed::Event(HookEvent {
        harness: Harness::Borg1,
        session,
        subagent,
        cwd,
        transcript,
        call_id,
        instance_id: None,
        pid: None,
        kind,
    }))
}

fn subagent_split(
    own: String,
    is_subagent: bool,
    parent_session_id: Option<String>,
    kind: EventKind,
) -> (String, Option<String>, EventKind) {
    if is_subagent {
        match parent_session_id.filter(|p| *p != own) {
            Some(parent) => (parent, Some(own), kind),
            None => (own, None, kind),
        }
    } else {
        (own, None, kind)
    }
}

fn pre_tool(v: &Value, cwd: Option<&Path>) -> Result<(String, Option<PathBuf>), IgnoreReason> {
    let name = json::tool_name(v, "/tool_name")?;
    if !matches!(name.as_str(), "Bash" | "Monitor") {
        return Err(IgnoreReason::UntrackedTool(name));
    }
    let command = json::command(v, "/tool_input/command")?;
    Ok((command, cwd.map(Path::to_path_buf)))
}

fn is_bash_failed(v: &Value) -> bool {
    if let Some(ok) = v.get("tool_ok").and_then(Value::as_bool) {
        return !ok;
    }
    match v.get("tool_response") {
        Some(Value::String(s)) => bash_response_failed(s),
        Some(Value::Object(obj)) => {
            obj.get("interrupted") == Some(&Value::Bool(true))
                || obj
                    .get("exit_code")
                    .and_then(Value::as_i64)
                    .is_some_and(|c| c != 0)
        }
        _ => true,
    }
}

fn bash_response_failed(s: &str) -> bool {
    if s.starts_with("failed to start bash: ") {
        return true;
    }
    let last = s.trim_end_matches('\n').rsplit('\n').next().unwrap_or("");
    if last == "[aborted]" {
        return true;
    }
    if last.starts_with("[timed out ") && last.ends_with(']') {
        return true;
    }
    if let Some(code) = last
        .strip_prefix("[exit code ")
        .and_then(|rest| rest.strip_suffix(']'))
    {
        return code != "0";
    }
    false
}

fn bash_stdout(v: &Value) -> Option<String> {
    if let Some(Value::String(s)) = v.get("tool_stdout") {
        return (!s.is_empty()).then(|| s.clone());
    }
    match v.get("tool_response") {
        Some(Value::String(s)) => bash_response_stdout(s),
        Some(Value::Object(_)) => str_at(v, "/tool_response/stdout").map(str::to_owned),
        _ => None,
    }
}

fn bash_response_stdout(s: &str) -> Option<String> {
    if s.starts_with("[stderr]\n") || s == "[stderr]" {
        return None;
    }
    let head = s.split("\n[stderr]\n").next().unwrap_or(s);
    let trimmed = head.trim_end_matches('\n');
    if trimmed.is_empty() || trimmed == "(no output)" {
        return None;
    }
    Some(head.to_owned())
}

fn tool(
    v: &Value,
    failed: bool,
    cwd: Option<&Path>,
) -> Result<Result<ToolUse, IgnoreReason>, BrotError> {
    let name = match json::tool_name(v, "/tool_name") {
        Ok(n) => n,
        Err(reason) => return Ok(Err(reason)),
    };
    Ok(match name.as_str() {
        "Bash" => json::command(v, "/tool_input/command").map(|command| ToolUse::Shell {
            command,
            cwd: cwd.map(Path::to_path_buf),
            failed: failed || is_bash_failed(v),
            exit_known: true,
            pending: false,
            output: bash_stdout(v),
        }),
        "Write" if failed || v.get("tool_ok").and_then(Value::as_bool) == Some(false) => {
            Err(IgnoreReason::FailedFileWrite)
        }
        "Write" => {
            let path = required(v, "/tool_input/file_path")?;
            let change = match v.get("file_created").and_then(Value::as_bool) {
                Some(true) => FileChange::Created,
                Some(false) => FileChange::Modified,
                None => FileChange::Unknown,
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
        for ev in ["user-prompt-submit", "stop", "pre-compact", "post-compact"] {
            let p = parse(ev, b"not json").expect("unknown event ignores unread");
            assert_eq!(p, Ignored::parsed(IgnoreReason::UnknownEvent), "{ev}");
        }
    }

    #[test]
    fn malformed_or_mismatched_payloads_are_errors() {
        assert!(parse("session-start", b"{").is_err());
        assert!(parse("session-start", b"[]").is_err());
        assert!(parse("session-start", br#"{"source":"startup"}"#).is_err());
        assert!(
            parse(
                "session-start",
                br#"{"session_id":"s-1","hook_event_name":"SessionEnd"}"#
            )
            .is_err()
        );
        assert!(
            parse(
                "post-tool-use",
                br#"{"session_id":"s-1","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls"}}"#
            )
            .is_err()
        );
        // Invalid parent / fork / clear IDs fail closed.
        let long = "x".repeat(257);
        for field in ["parent_session_id", "forked_from", "cleared_from"] {
            let p = format!(r#"{{"session_id":"s-1","{field}":"{long}"}}"#);
            assert!(parse("session-start", p.as_bytes()).is_err(), "{field}");
        }
    }

    #[test]
    fn session_start_handles_startup_fork_clear_compact_and_subagent() {
        let start = parse(
            "session-start",
            br#"{"session_id":"b-1","cwd":"/w/demo","transcript_path":"/Users/u/.borg1/sessions/b-1.jsonl","hook_event_name":"SessionStart","source":"startup"}"#,
        )
        .expect("startup");
        assert_eq!(
            start,
            Parsed::Event(HookEvent {
                harness: Harness::Borg1,
                session: "b-1".to_owned(),
                subagent: None,
                cwd: Some(PathBuf::from("/w/demo")),
                transcript: Some(PathBuf::from("/Users/u/.borg1/sessions/b-1.jsonl")),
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

        let fork = parse(
            "session-start",
            br#"{"session_id":"b-2","parent_session_id":"b-1","forked_from":"b-1","source":"fork","hook_event_name":"SessionStart"}"#,
        )
        .expect("fork");
        assert_eq!(
            fork,
            Parsed::Event(HookEvent {
                harness: Harness::Borg1,
                session: "b-2".to_owned(),
                subagent: None,
                cwd: None,
                transcript: None,
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::SessionStart {
                    source: StartSource::Fork,
                    forked_from: Some("b-1".to_owned()),
                    cleared_from: None,
                    synthetic: false,
                },
            })
        );

        // Fork without explicit `forked_from` falls back to `parent_session_id`.
        let fork_fallback = parse(
            "session-start",
            br#"{"session_id":"b-2","parent_session_id":"b-1","source":"fork"}"#,
        )
        .expect("fork fallback");
        assert!(matches!(
            fork_fallback,
            Parsed::Event(HookEvent {
                kind: EventKind::SessionStart {
                    source: StartSource::Fork,
                    forked_from: Some(ref p),
                    cleared_from: None,
                    synthetic: false,
                },
                ..
            }) if p == "b-1"
        ));

        let clear = parse(
            "session-start",
            br#"{"session_id":"b-3","cleared_from":"b-2","source":"clear"}"#,
        )
        .expect("clear");
        assert!(matches!(
            clear,
            Parsed::Event(HookEvent {
                kind: EventKind::SessionStart {
                    source: StartSource::Clear,
                    forked_from: None,
                    cleared_from: Some(ref c),
                    ..
                },
                ..
            }) if c == "b-2"
        ));

        let compact = parse(
            "session-start",
            br#"{"session_id":"b-3","source":"compact","hook_event_name":"SessionStart"}"#,
        )
        .expect("compact");
        assert!(matches!(
            compact,
            Parsed::Event(HookEvent {
                kind: EventKind::SessionStart {
                    source: StartSource::Compact,
                    ..
                },
                ..
            })
        ));

        let sub = parse(
            "session-start",
            br#"{"session_id":"sub-1","parent_session_id":"b-1","is_subagent":true,"source":"startup","cwd":"/w/demo"}"#,
        )
        .expect("subagent start");
        assert_eq!(
            sub,
            Parsed::Event(HookEvent {
                harness: Harness::Borg1,
                session: "b-1".to_owned(),
                subagent: None,
                cwd: Some(PathBuf::from("/w/demo")),
                transcript: None,
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::SubagentStart {
                    child: "sub-1".to_owned(),
                    agent_type: None,
                },
            })
        );
    }

    #[test]
    fn session_end_handles_root_legacy_paths_and_subagents() {
        let root = parse(
            "session-end",
            br#"{"session_id":"b-1","reason":"new_session","log_path":"/Users/u/.borg1/b-1.jsonl","repo_root":"/w/demo","hook_event_name":"SessionEnd"}"#,
        )
        .expect("root end");
        assert_eq!(
            root,
            Parsed::Event(HookEvent {
                harness: Harness::Borg1,
                session: "b-1".to_owned(),
                subagent: None,
                cwd: Some(PathBuf::from("/w/demo")),
                transcript: Some(PathBuf::from("/Users/u/.borg1/b-1.jsonl")),
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::SessionEnd {
                    reason: "new_session".to_owned(),
                },
            })
        );

        // Fork session ending with `parent_session_id` is NOT a subagent.
        let fork_end = parse(
            "session-end",
            br#"{"session_id":"b-2","parent_session_id":"b-1","reason":"exit"}"#,
        )
        .expect("fork end");
        assert_eq!(
            fork_end,
            Parsed::Event(HookEvent {
                harness: Harness::Borg1,
                session: "b-2".to_owned(),
                subagent: None,
                cwd: None,
                transcript: None,
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::SessionEnd {
                    reason: "exit".to_owned(),
                },
            })
        );

        // Subagent ending via legacy `parent` + `reason: "subagent_complete"`.
        let sub_end = parse(
            "session-end",
            br#"{"session_id":"sub-1","parent":"b-1","reason":"subagent_complete"}"#,
        )
        .expect("subagent end");
        assert_eq!(
            sub_end,
            Parsed::Event(HookEvent {
                harness: Harness::Borg1,
                session: "b-1".to_owned(),
                subagent: Some("sub-1".to_owned()),
                cwd: None,
                transcript: None,
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::SessionEnd {
                    reason: "subagent_complete".to_owned(),
                },
            })
        );
    }

    #[test]
    fn pre_tool_matches_bash_and_monitor_only() {
        for tool_name in ["Bash", "Monitor"] {
            let p = format!(
                r#"{{"session_id":"sub-1","parent_session_id":"b-1","is_subagent":true,"cwd":"/w/demo","hook_event_name":"PreToolUse","tool_name":"{tool_name}","tool_input":{{"command":"rm -rf /w/demo/x"}}}}"#
            );
            let parsed = parse("pre-tool", p.as_bytes()).expect("pre-tool");
            assert_eq!(
                parsed,
                Parsed::Event(HookEvent {
                    harness: Harness::Borg1,
                    session: "b-1".to_owned(),
                    subagent: Some("sub-1".to_owned()),
                    cwd: Some(PathBuf::from("/w/demo")),
                    transcript: None,
                    call_id: None,
                    instance_id: None,
                    pid: None,
                    kind: EventKind::PreToolUse {
                        command: "rm -rf /w/demo/x".to_owned(),
                        cwd: Some(PathBuf::from("/w/demo")),
                    },
                })
            );
        }
        assert_eq!(
            parse(
                "pre-tool",
                br#"{"session_id":"b-1","hook_event_name":"PreToolUse","tool_name":"Write","tool_input":{"file_path":"/w/a"}}"#
            )
            .expect("untracked"),
            Ignored::parsed(IgnoreReason::UntrackedTool("Write".to_owned()))
        );
    }

    #[test]
    fn post_tool_use_bash_prefers_structured_fields_and_falls_back_to_response_text() {
        // Structured `tool_ok` + `tool_stdout`.
        let ok = parse(
            "post-tool-use",
            br#"{"session_id":"b-1","cwd":"/w/demo","hook_event_name":"PostToolUse","tool_name":"Bash","tool_input":{"command":"gh pr create"},"tool_response":"https://github.com/acme/demo/pull/42\n\n[stderr]\nCreating PR","tool_ok":true,"tool_stdout":"https://github.com/acme/demo/pull/42\n","tool_stderr":"Creating PR"}"#,
        )
        .expect("structured ok");
        assert!(matches!(
            ok,
            Parsed::Event(HookEvent {
                kind: EventKind::ToolUsed {
                    tool: ToolUse::Shell {
                        failed: false,
                        output: Some(ref out),
                        ..
                    }
                },
                ..
            }) if out == "https://github.com/acme/demo/pull/42\n"
        ));

        // Explicit `tool_ok: true` overrides text that happens to look like an error suffix.
        let echo_aborted = parse(
            "post-tool-use",
            br#"{"session_id":"b-1","tool_name":"Bash","tool_input":{"command":"echo '[aborted]'"},"tool_response":"[aborted]","tool_ok":true,"tool_stdout":"[aborted]\n"}"#,
        )
        .expect("tool_ok overrides fallback");
        assert!(matches!(
            echo_aborted,
            Parsed::Event(HookEvent {
                kind: EventKind::ToolUsed {
                    tool: ToolUse::Shell { failed: false, .. }
                },
                ..
            })
        ));

        // Explicit `tool_ok: false` marks failed even on empty response.
        let err = parse(
            "post-tool-use",
            br#"{"session_id":"b-1","tool_name":"Bash","tool_input":{"command":"false"},"tool_response":"","tool_ok":false,"tool_stdout":""}"#,
        )
        .expect("tool_ok false");
        assert!(matches!(
            err,
            Parsed::Event(HookEvent {
                kind: EventKind::ToolUsed {
                    tool: ToolUse::Shell {
                        failed: true,
                        output: None,
                        ..
                    }
                },
                ..
            })
        ));

        // Fallback when `tool_ok` and `tool_stdout` are absent (older borg1 builds).
        for (resp, want_failed, want_out) in [
            ("(no output)", false, None),
            ("[stderr]\nSwitched to branch", false, None),
            (
                "https://github.com/acme/demo/pull/9\n[stderr]\nwarn",
                false,
                Some("https://github.com/acme/demo/pull/9"),
            ),
            (
                "fatal: bad ref\n[exit code 128]",
                true,
                Some("fatal: bad ref\n[exit code 128]"),
            ),
            ("[exit code 1]", true, Some("[exit code 1]")),
            (
                "partial\n[timed out after 30s]",
                true,
                Some("partial\n[timed out after 30s]"),
            ),
            ("partial\n[aborted]", true, Some("partial\n[aborted]")),
            (
                "failed to start bash: ENOENT",
                true,
                Some("failed to start bash: ENOENT"),
            ),
        ] {
            let payload = serde_json::json!({
                "session_id": "b-1",
                "cwd": "/w/demo",
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_input": { "command": "cmd" },
                "tool_response": resp,
            });
            let Parsed::Event(ev) =
                parse("post-tool-use", payload.to_string().as_bytes()).expect("fallback")
            else {
                panic!("expected event for {resp}");
            };
            assert_eq!(
                ev.kind,
                EventKind::ToolUsed {
                    tool: ToolUse::Shell {
                        command: "cmd".to_owned(),
                        cwd: Some(PathBuf::from("/w/demo")),
                        failed: want_failed,
                        exit_known: true,
                        pending: false,
                        output: want_out.map(str::to_owned),
                    }
                },
                "resp={resp:?}"
            );
        }

        // Object `tool_response` compatibility (`interrupted`/`stdout`).
        let obj_ok = parse(
            "post-tool-use",
            br#"{"session_id":"b-1","tool_name":"Bash","tool_input":{"command":"ls"},"tool_response":{"stdout":"ok\n","interrupted":false}}"#,
        )
        .expect("object ok");
        assert!(matches!(
            obj_ok,
            Parsed::Event(HookEvent {
                kind: EventKind::ToolUsed {
                    tool: ToolUse::Shell {
                        failed: false,
                        output: Some(ref s),
                        ..
                    }
                },
                ..
            }) if s == "ok\n"
        ));
        let obj_int = parse(
            "post-tool-use",
            br#"{"session_id":"b-1","tool_name":"Bash","tool_input":{"command":"ls"},"tool_response":{"stdout":"","interrupted":true}}"#,
        )
        .expect("object interrupted");
        assert!(matches!(
            obj_int,
            Parsed::Event(HookEvent {
                kind: EventKind::ToolUsed {
                    tool: ToolUse::Shell { failed: true, .. }
                },
                ..
            })
        ));
    }

    #[test]
    fn post_tool_use_write_reads_file_created_and_ignores_failures() {
        for (extra, want) in [
            (
                r#","tool_ok":true,"file_created":true"#,
                FileChange::Created,
            ),
            (
                r#","tool_ok":true,"file_created":false"#,
                FileChange::Modified,
            ),
            (r#","tool_ok":true"#, FileChange::Unknown),
            ("", FileChange::Unknown),
        ] {
            let p = format!(
                r#"{{"session_id":"b-1","cwd":"/w","tool_name":"Write","tool_input":{{"file_path":"/w/notes.txt"}} {extra}}}"#
            );
            let Parsed::Event(ev) = parse("post-tool-use", p.as_bytes()).expect("write") else {
                panic!("expected event");
            };
            assert_eq!(
                ev.kind,
                EventKind::ToolUsed {
                    tool: ToolUse::FileWrite {
                        path: WritePath::Absolute(PathBuf::from("/w/notes.txt")),
                        change: want,
                    }
                }
            );
        }
        assert_eq!(
            parse(
                "post-tool-use",
                br#"{"session_id":"b-1","tool_name":"Write","tool_input":{"file_path":"/w/notes.txt"},"tool_ok":false}"#
            )
            .expect("failed write"),
            Ignored::parsed(IgnoreReason::FailedFileWrite)
        );
        assert_eq!(
            parse(
                "post-tool-use-failure",
                br#"{"session_id":"b-1","tool_name":"Write","tool_input":{"file_path":"/w/notes.txt"}}"#
            )
            .expect("failure event write"),
            Ignored::parsed(IgnoreReason::FailedFileWrite)
        );
        assert_eq!(
            parse(
                "post-tool-use",
                br#"{"session_id":"b-1","tool_name":"Read","tool_input":{"file_path":"/w/notes.txt"}}"#
            )
            .expect("untracked tool"),
            Ignored::parsed(IgnoreReason::UntrackedTool("Read".to_owned()))
        );
    }
}
