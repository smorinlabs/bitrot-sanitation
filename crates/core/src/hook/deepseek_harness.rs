//! DeepSeek Harness (`dsh`) adapter (source-verified against
//! `deepseek-ai/deepseek-harness` commit `9e7a0955` / `@deepseek-ai/dsh`
//! `0.3.0-rc.4`; see `docs/research/deepseek-harness.md`).
//!
//! DeepSeek Harness runs plugins in-process via `@deepseek-ai/cordis`. The
//! companion T4 Cordis plugin (`plugins/brot/deepseek-harness/brot.mjs`)
//! listens to Cordis lifecycle/tool events and pipes JSON on stdin to
//! `brot hook deepseek-harness <event>`:
//!
//! | Event | Cordis source | Maps to |
//! |---|---|---|
//! | `session-start` | `agent/created` | `origin == "subagent"` with `parentSession`: `SubagentStart`; else `SessionStart` (`startup`/`resume`/`clear`/`compact`/`fork`) |
//! | `session-end` | `agent/disposed` | `SessionEnd` |
//! | `pre-tool` | `tools/pre-execute` | `PreToolUse` for local `bash`/`pwsh` |
//! | `tool-after` | `tools/result` | `ToolUsed` for local `bash`/`pwsh`, `write`, and `str_replace_editor` (`command: "create"`) |
//! | `subagent-start` | `subagent/start` | `SubagentStart` (`parentSessionId` -> `id`) |
//! | `subagent-stop` | `subagent/end` | `SubagentStop` (`parentSessionId` -> `id`) |
//! | `post-compact` | `session/event` (`compaction/end`) | `Compacted` (emits `{"context": …}` when non-empty) |
//!
//! Remote execution-host tool calls (payload `host` present and non-null) are
//! ignored (`remote-host`) so remote paths are never registered locally.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::event::{EventKind, FileChange, HookEvent, IgnoreReason, Ignored, Parsed, ToolUse};
use super::json::{self, path_at, required, str_at};
use super::{MAX_NAME, bounded};
use crate::error::BrotError;
use crate::model::{Harness, StartSource};

/// The event names this adapter handles.
pub const EVENTS: &[&str] = &[
    "session-start",
    "session-end",
    "pre-tool",
    "tool-after",
    "subagent-start",
    "subagent-stop",
    "post-compact",
];

/// Parse one payload forwarded by the DeepSeek Harness Cordis plugin.
///
/// # Errors
/// `BROT201` for invalid JSON or a missing required field.
pub fn parse(event: &str, payload: &[u8]) -> Result<Parsed, BrotError> {
    if !EVENTS.contains(&event) {
        return Ok(Ignored::parsed(IgnoreReason::UnknownEvent));
    }
    let v = json::object(payload)?;
    let cwd = path_at(&v, "/cwd");
    let transcript = path_at(&v, "/transcriptPath");
    let (session, kind) = match event {
        "session-start" => {
            let id = json::required_id(&v, "/sessionId")?;
            let parent = json::opt_id(&v, "/parentSession")?;
            let origin = str_at(&v, "/origin");
            if origin == Some("subagent")
                && let Some(parent) = parent
            {
                (
                    parent,
                    EventKind::SubagentStart {
                        child: id,
                        agent_type: Some("subagent".to_owned()),
                    },
                )
            } else {
                let raw_source = str_at(&v, "/source");
                let is_seeded = v.get("isSeeded").and_then(Value::as_bool) == Some(true);
                let source = if matches!(origin, Some("side" | "rewind"))
                    || (is_seeded && raw_source != Some("resume"))
                {
                    StartSource::Fork
                } else {
                    raw_source.map_or(StartSource::Startup, |s| json::start_source(Some(s)))
                };
                (
                    id,
                    EventKind::SessionStart {
                        source,
                        forked_from: parent,
                        cleared_from: json::opt_id(&v, "/clearedFrom")?,
                        synthetic: false,
                    },
                )
            }
        }
        "session-end" => (
            json::required_id(&v, "/sessionId")?,
            EventKind::SessionEnd {
                reason: json::reason(str_at(&v, "/reason")),
            },
        ),
        "subagent-start" => (
            json::required_id(&v, "/parentSessionId")?,
            EventKind::SubagentStart {
                child: json::required_id(&v, "/id")?,
                agent_type: str_at(&v, "/provider").map(|p| bounded(p, MAX_NAME)),
            },
        ),
        "subagent-stop" => (
            json::required_id(&v, "/parentSessionId")?,
            EventKind::SubagentStop {
                child: json::required_id(&v, "/id")?,
            },
        ),
        "post-compact" => (json::required_id(&v, "/sessionId")?, EventKind::Compacted),
        "pre-tool" => {
            let session = json::required_id(&v, "/sessionId")?;
            if is_remote_host(&v) {
                return Ok(Ignored::parsed(IgnoreReason::RemoteHost));
            }
            match pre_tool(&v, cwd.as_deref()) {
                Ok((command, tool_cwd)) => (
                    session,
                    EventKind::PreToolUse {
                        command,
                        cwd: tool_cwd,
                    },
                ),
                Err(reason) => return Ok(Ignored::parsed(reason)),
            }
        }
        _ => {
            let session = json::required_id(&v, "/sessionId")?;
            if is_remote_host(&v) {
                return Ok(Ignored::parsed(IgnoreReason::RemoteHost));
            }
            match tool(&v, cwd.as_deref())? {
                Ok(tool) => (session, EventKind::ToolUsed { tool }),
                Err(reason) => return Ok(Ignored::parsed(reason)),
            }
        }
    };
    let call_id = matches!(kind, EventKind::ToolUsed { .. })
        .then(|| json::opt_call_id(&v, "/callId").or_else(|| json::opt_call_id(&v, "/call_id")))
        .flatten();
    Ok(Parsed::Event(HookEvent {
        harness: Harness::DeepSeekHarness,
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

/// Whether the tool call targeted a remote execution host (`exec.host` set).
fn is_remote_host(v: &Value) -> bool {
    match v.get("host") {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn pre_tool(v: &Value, cwd: Option<&Path>) -> Result<(String, Option<PathBuf>), IgnoreReason> {
    let name = json::tool_name(v, "/tool")?;
    if !matches!(name.as_str(), "bash" | "pwsh") {
        return Err(IgnoreReason::UntrackedTool(name));
    }
    let command = json::command(v, "/input/command")?;
    let tool_cwd = match str_at(v, "/input/workdir") {
        Some(_) => path_at(v, "/input/workdir"),
        None => cwd.map(Path::to_path_buf),
    };
    Ok((command, tool_cwd))
}

fn tool(v: &Value, cwd: Option<&Path>) -> Result<Result<ToolUse, IgnoreReason>, BrotError> {
    let name = match json::tool_name(v, "/tool") {
        Ok(n) => n,
        Err(reason) => return Ok(Err(reason)),
    };
    let succeeded = v.pointer("/result/isError").and_then(Value::as_bool) == Some(false);
    Ok(match name.as_str() {
        "bash" | "pwsh" => {
            let command = match json::command(v, "/input/command") {
                Ok(c) => c,
                Err(reason) => return Ok(Err(reason)),
            };
            // A relative `input.workdir` stays unknown unless `dsh` supplied
            // the resolved execution directory in `result.value.cwd` /
            // `result.meta.cwd`; it never falls back to the session directory.
            let tool_cwd = match str_at(v, "/input/workdir") {
                Some(_) => path_at(v, "/input/workdir")
                    .or_else(|| path_at(v, "/result/value/cwd"))
                    .or_else(|| path_at(v, "/result/meta/cwd")),
                None => path_at(v, "/result/value/cwd")
                    .or_else(|| path_at(v, "/result/meta/cwd"))
                    .or_else(|| cwd.map(Path::to_path_buf)),
            };
            let value = v.pointer("/result/value");
            let is_background = matches!(
                value
                    .and_then(|val| val.get("kind"))
                    .and_then(Value::as_str),
                Some("background" | "promoted")
            );
            let has_exit_status = match value {
                Some(Value::Object(obj)) => obj.get("exitCode").and_then(Value::as_i64).is_some(),
                Some(Value::String(_)) => true,
                _ => false,
            };
            let failed = !succeeded || shell_value_failed(value);
            let exit_known = !is_background && (!succeeded || has_exit_status);
            let output = shell_output(v);
            Ok(ToolUse::Shell {
                command,
                cwd: tool_cwd,
                failed,
                exit_known,
                pending: is_background,
                output,
            })
        }
        "write" if !succeeded => Err(IgnoreReason::FailedFileWrite),
        "write" => {
            let path = str_at(v, "/result/value/path")
                .or_else(|| str_at(v, "/result/meta/path"))
                .or_else(|| str_at(v, "/input/file_path"))
                .ok_or_else(|| json::bad("payload has no input.file_path"))?;
            let change = match str_at(v, "/result/value/operation")
                .or_else(|| str_at(v, "/result/meta/operation"))
            {
                Some("create") => FileChange::Created,
                Some("update") => FileChange::Modified,
                _ => FileChange::Unknown,
            };
            Ok(ToolUse::FileWrite {
                path: json::write_path(path, cwd),
                change,
            })
        }
        "str_replace_editor" if str_at(v, "/input/command") != Some("create") => {
            Err(IgnoreReason::UntrackedTool(name))
        }
        "str_replace_editor" if !succeeded => Err(IgnoreReason::FailedFileWrite),
        "str_replace_editor" => {
            let path = required(v, "/input/path")?;
            Ok(ToolUse::FileWrite {
                path: json::write_path(path, cwd),
                change: FileChange::Created,
            })
        }
        _ => Err(IgnoreReason::UntrackedTool(name)),
    })
}

/// Whether `result.value` from `bash`/`pwsh` indicates a failed or incomplete
/// shell execution (fail-closed on missing or background/promoted values).
fn shell_value_failed(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Object(obj)) => {
            let kind = obj.get("kind").and_then(Value::as_str);
            if matches!(kind, Some("background" | "promoted")) {
                return true;
            }
            if kind.is_some() && kind != Some("foreground") {
                return true;
            }
            let exit_ok = obj.get("exitCode").and_then(Value::as_i64) == Some(0);
            let no_signal = obj
                .get("signal")
                .is_none_or(|s| s.is_null() || s.as_str() == Some(""));
            let not_timed_out = obj.get("timedOut").and_then(Value::as_bool) != Some(true);
            let not_aborted = obj.get("aborted").and_then(Value::as_bool) != Some(true);
            let not_sandbox_denied = obj
                .get("sandbox")
                .and_then(|s| s.get("denied"))
                .and_then(Value::as_bool)
                != Some(true);
            !(exit_ok && no_signal && not_timed_out && not_aborted && not_sandbox_denied)
        }
        Some(Value::String(s)) => persistent_pty_failed(s),
        _ => true,
    }
}

/// Failure trailers appended by `dsh-tool-bash-persistent` and
/// `dsh-tool-pwsh-persistent` on non-zero exit, timeout, or signal.
fn persistent_pty_failed(output: &str) -> bool {
    let Some(last) = output.lines().rev().find(|l| !l.trim().is_empty()) else {
        return false;
    };
    let line = last.trim();
    if line == "[Command timed out or OOM]"
        || line.starts_with("[shell killed by signal:")
        || line.starts_with("[shell exited:")
    {
        return true;
    }
    for prefix in ["[Command finished with exit code ", "[exit code: "] {
        if let Some(rest) = line.strip_prefix(prefix)
            && let Some(code) = rest.strip_suffix(']')
            && let Ok(n) = code.trim().parse::<i64>()
        {
            return n != 0;
        }
    }
    false
}

/// Extract command stdout from structured `result.value.stdout.text`,
/// persistent string `result.value`, or `result.content` text blocks.
fn shell_output(v: &Value) -> Option<String> {
    if let Some(text) = str_at(v, "/result/value/stdout/text") {
        return Some(text.to_owned());
    }
    if let Some(text) = v.pointer("/result/value").and_then(Value::as_str)
        && !text.is_empty()
    {
        return Some(text.to_owned());
    }
    let blocks = v.pointer("/result/content").and_then(Value::as_array)?;
    let mut out = String::new();
    for b in blocks {
        if b.get("type").and_then(Value::as_str) == Some("text")
            && let Some(t) = b.get("text").and_then(Value::as_str)
        {
            out.push_str(t);
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hook::WritePath;

    #[test]
    fn unknown_events_are_ignored_without_reading_payload() {
        for ev in ["turn-end", "user-prompt-submit", "unknown"] {
            let p = parse(ev, b"not json").expect("unknown event ignores unread");
            assert_eq!(p, Ignored::parsed(IgnoreReason::UnknownEvent), "{ev}");
        }
    }

    #[test]
    fn malformed_or_missing_session_id_is_error() {
        assert!(parse("session-start", b"{").is_err());
        assert!(parse("session-start", b"[]").is_err());
        assert!(parse("session-start", br#"{"cwd":"/w"}"#).is_err());
        assert!(parse("subagent-start", br#"{"parentSessionId":"p1"}"#).is_err());
        assert!(parse("subagent-stop", br#"{"id":"c1"}"#).is_err());
    }

    #[test]
    fn session_start_handles_startup_resume_fork_and_subagent_origin() {
        let startup = parse(
            "session-start",
            br#"{"sessionId":"s-1","source":"startup","cwd":"/w/proj","transcriptPath":"/h/.dsh/sessions/--w-proj--/s-1/session.v4.jsonl.zstd"}"#,
        )
        .expect("startup");
        assert_eq!(
            startup,
            Parsed::Event(HookEvent {
                harness: Harness::DeepSeekHarness,
                session: "s-1".to_owned(),
                subagent: None,
                cwd: Some(PathBuf::from("/w/proj")),
                transcript: Some(PathBuf::from(
                    "/h/.dsh/sessions/--w-proj--/s-1/session.v4.jsonl.zstd"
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

        let rewind = parse(
            "session-start",
            br#"{"sessionId":"s-2","source":"startup","parentSession":"s-1","origin":"rewind","isSeeded":true}"#,
        )
        .expect("rewind fork");
        let Parsed::Event(ev) = rewind else {
            panic!("expected event");
        };
        assert_eq!(
            ev.kind,
            EventKind::SessionStart {
                source: StartSource::Fork,
                forked_from: Some("s-1".to_owned()),
                cleared_from: None,
                synthetic: false,
            }
        );

        // Subagent origin with parentSession maps to SubagentStart (no FYI).
        let sub = parse(
            "session-start",
            br#"{"sessionId":"child-1","source":"startup","parentSession":"parent-1","origin":"subagent","cwd":"/w"}"#,
        )
        .expect("subagent origin");
        assert_eq!(
            sub,
            Parsed::Event(HookEvent {
                harness: Harness::DeepSeekHarness,
                session: "parent-1".to_owned(),
                subagent: None,
                cwd: Some(PathBuf::from("/w")),
                transcript: None,
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::SubagentStart {
                    child: "child-1".to_owned(),
                    agent_type: Some("subagent".to_owned()),
                },
            })
        );
    }

    #[test]
    fn tool_after_handles_bash_pwsh_persistent_and_remote_host() {
        let ok = parse(
            "tool-after",
            br#"{"sessionId":"s-1","callId":"call_003","cwd":"/w","tool":"bash","input":{"command":"gh pr create","workdir":"/w/sub"},"result":{"isError":false,"value":{"kind":"foreground","cwd":"/w/sub","exitCode":0,"signal":null,"timedOut":false,"aborted":false,"stdout":{"text":"https://github.com/o/r/pull/42\n","truncated":false}}}}"#,
        )
        .expect("bash ok");
        assert_eq!(
            ok,
            Parsed::Event(HookEvent {
                harness: Harness::DeepSeekHarness,
                session: "s-1".to_owned(),
                subagent: None,
                cwd: Some(PathBuf::from("/w")),
                transcript: None,
                call_id: Some("call_003".to_owned()),
                instance_id: None,
                pid: None,
                kind: EventKind::ToolUsed {
                    tool: ToolUse::Shell {
                        command: "gh pr create".to_owned(),
                        cwd: Some(PathBuf::from("/w/sub")),
                        failed: false,
                        exit_known: true,
                        pending: false,
                        output: Some("https://github.com/o/r/pull/42\n".to_owned()),
                    },
                },
            })
        );

        // Non-zero exit code is failed even though `isError` is false.
        let nonzero = parse(
            "tool-after",
            br#"{"sessionId":"s-1","cwd":"/w","tool":"pwsh","input":{"command":"git branch x"},"result":{"isError":false,"value":{"kind":"foreground","cwd":"/w","exitCode":1,"signal":null,"timedOut":false,"aborted":false,"stdout":{"text":"","truncated":false}}}}"#,
        )
        .expect("pwsh nonzero");
        assert!(matches!(
            nonzero,
            Parsed::Event(HookEvent {
                kind: EventKind::ToolUsed {
                    tool: ToolUse::Shell { failed: true, .. }
                },
                ..
            })
        ));

        // Background job is incomplete, so failed = true (no optimistic registration).
        let bg = parse(
            "tool-after",
            br#"{"sessionId":"s-1","cwd":"/w","tool":"bash","input":{"command":"git worktree add ../wt"},"result":{"isError":false,"value":{"kind":"background","jobId":"j1","cwd":"/w"}}}"#,
        )
        .expect("background");
        assert!(matches!(
            bg,
            Parsed::Event(HookEvent {
                kind: EventKind::ToolUsed {
                    tool: ToolUse::Shell { failed: true, .. }
                },
                ..
            })
        ));

        // Persistent PTY bash: ok vs non-zero trailer.
        let pty_ok = parse(
            "tool-after",
            br#"{"sessionId":"s-1","cwd":"/w","tool":"bash","input":{"command":"git branch feat"},"result":{"isError":false,"value":"Switched to branch\n"}}"#,
        )
        .expect("pty ok");
        assert!(matches!(
            pty_ok,
            Parsed::Event(HookEvent {
                kind: EventKind::ToolUsed {
                    tool: ToolUse::Shell { failed: false, .. }
                },
                ..
            })
        ));
        let pty_fail = parse(
            "tool-after",
            br#"{"sessionId":"s-1","cwd":"/w","tool":"bash","input":{"command":"git branch feat"},"result":{"isError":false,"value":"fatal: exists\n[Command finished with exit code 128]\n"}}"#,
        )
        .expect("pty fail");
        assert!(matches!(
            pty_fail,
            Parsed::Event(HookEvent {
                kind: EventKind::ToolUsed {
                    tool: ToolUse::Shell { failed: true, .. }
                },
                ..
            })
        ));

        // Remote execution host is ignored on both pre-tool and tool-after.
        for ev in ["pre-tool", "tool-after"] {
            let remote = parse(
                ev,
                br#"{"sessionId":"s-1","cwd":"/w","host":{"id":"ssh-prod"},"tool":"bash","input":{"command":"rm -rf /tmp/x"},"result":{"isError":false,"value":{"kind":"foreground","cwd":"/tmp","exitCode":0}}}"#,
            )
            .expect("remote host");
            assert_eq!(remote, Ignored::parsed(IgnoreReason::RemoteHost), "{ev}");
        }
    }

    #[test]
    fn tool_after_handles_write_and_str_replace_editor_creation_semantics() {
        let create = parse(
            "tool-after",
            br#"{"sessionId":"s-1","cwd":"/w","tool":"write","input":{"file_path":"out.txt","content":"hi"},"result":{"isError":false,"value":{"path":"/w/out.txt","operation":"create"}}}"#,
        )
        .expect("write create");
        assert_eq!(
            create,
            Parsed::Event(HookEvent {
                harness: Harness::DeepSeekHarness,
                session: "s-1".to_owned(),
                subagent: None,
                cwd: Some(PathBuf::from("/w")),
                transcript: None,
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::ToolUsed {
                    tool: ToolUse::FileWrite {
                        path: WritePath::Absolute(PathBuf::from("/w/out.txt")),
                        change: FileChange::Created,
                    },
                },
            })
        );

        let update = parse(
            "tool-after",
            br#"{"sessionId":"s-1","cwd":"/w","tool":"write","input":{"file_path":"/w/old.txt","content":"hi"},"result":{"isError":false,"meta":{"path":"/w/old.txt","operation":"update"}}}"#,
        )
        .expect("write update");
        assert!(matches!(
            update,
            Parsed::Event(HookEvent {
                kind: EventKind::ToolUsed {
                    tool: ToolUse::FileWrite {
                        change: FileChange::Modified,
                        ..
                    }
                },
                ..
            })
        ));

        let failed = parse(
            "tool-after",
            br#"{"sessionId":"s-1","cwd":"/w","tool":"write","input":{"file_path":"/w/out.txt"},"result":{"isError":true}}"#,
        )
        .expect("write failed");
        assert_eq!(failed, Ignored::parsed(IgnoreReason::FailedFileWrite));

        let editor_create = parse(
            "tool-after",
            br#"{"sessionId":"s-1","cwd":"/w","tool":"str_replace_editor","input":{"command":"create","path":"notes.md","file_text":"hi"},"result":{"isError":false,"value":"ok"}}"#,
        )
        .expect("str_replace_editor create");
        assert_eq!(
            editor_create,
            Parsed::Event(HookEvent {
                harness: Harness::DeepSeekHarness,
                session: "s-1".to_owned(),
                subagent: None,
                cwd: Some(PathBuf::from("/w")),
                transcript: None,
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::ToolUsed {
                    tool: ToolUse::FileWrite {
                        path: WritePath::Absolute(PathBuf::from("/w/notes.md")),
                        change: FileChange::Created,
                    },
                },
            })
        );

        let editor_view = parse(
            "tool-after",
            br#"{"sessionId":"s-1","cwd":"/w","tool":"str_replace_editor","input":{"command":"view","path":"notes.md"},"result":{"isError":false,"value":"hi"}}"#,
        )
        .expect("str_replace_editor view");
        assert_eq!(
            editor_view,
            Ignored::parsed(IgnoreReason::UntrackedTool("str_replace_editor".to_owned()))
        );
    }

    #[test]
    fn subagent_and_post_compact_and_session_end_parse_cleanly() {
        let start = parse(
            "subagent-start",
            br#"{"parentSessionId":"p-1","id":"c-1","provider":"spawn","runId":"r-1","cwd":"/w"}"#,
        )
        .expect("subagent-start");
        assert_eq!(
            start,
            Parsed::Event(HookEvent {
                harness: Harness::DeepSeekHarness,
                session: "p-1".to_owned(),
                subagent: None,
                cwd: Some(PathBuf::from("/w")),
                transcript: None,
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::SubagentStart {
                    child: "c-1".to_owned(),
                    agent_type: Some("spawn".to_owned()),
                },
            })
        );

        let stop = parse(
            "subagent-stop",
            br#"{"parentSessionId":"p-1","id":"c-1","stopReason":"completed"}"#,
        )
        .expect("subagent-stop");
        assert_eq!(
            stop,
            Parsed::Event(HookEvent {
                harness: Harness::DeepSeekHarness,
                session: "p-1".to_owned(),
                subagent: None,
                cwd: None,
                transcript: None,
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::SubagentStop {
                    child: "c-1".to_owned(),
                },
            })
        );

        let compact =
            parse("post-compact", br#"{"sessionId":"s-1","cwd":"/w"}"#).expect("post-compact");
        assert_eq!(
            compact,
            Parsed::Event(HookEvent {
                harness: Harness::DeepSeekHarness,
                session: "s-1".to_owned(),
                subagent: None,
                cwd: Some(PathBuf::from("/w")),
                transcript: None,
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::Compacted,
            })
        );

        let end = parse("session-end", br#"{"sessionId":"s-1","reason":"disposed"}"#)
            .expect("session-end");
        assert_eq!(
            end,
            Parsed::Event(HookEvent {
                harness: Harness::DeepSeekHarness,
                session: "s-1".to_owned(),
                subagent: None,
                cwd: None,
                transcript: None,
                call_id: None,
                instance_id: None,
                pid: None,
                kind: EventKind::SessionEnd {
                    reason: "disposed".to_owned(),
                },
            })
        );
    }
}
