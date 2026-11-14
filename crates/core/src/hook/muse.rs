//! Muse adapter (captured from Muse Code 1.4.20; P04-TS01).
//!
//! Same event names as Claude Code, but not the same mapping:
//! - Inside a subagent, `session_id` is the **child**; the parent is only in
//!   the hook process's `MUSE_SESSION_ID` (D2, D12). Events are normalized
//!   to parent plus child. Without `MUSE_SESSION_ID` a subagent event is
//!   ignored (no parent is guessed) and a tool event keeps the payload's
//!   session.
//! - Built-in reminder observers (`subagent_id` ending in `-reminder`) start
//!   and stop on every turn and are ignored (D3). Stops repeat per child, so
//!   handlers treat a second stop as done.
//! - Tools are `bash` and `write_file` (D4). The `bash` response and the
//!   failure `error` are JSON-encoded strings holding `exit_code` and
//!   `output`. `write_file` `tool_input.path` is relative;
//!   `tool_response.filePath` is absolute.
//! - There is no create flag. A patch with `oldLines: 0` is not taken as
//!   one (an empty existing file looks the same; D5), so writes are
//!   `unknown`.
//! - `transcript_path` is `null` (D6). Resume keeps the session ID (D17).

use std::path::Path;

use serde_json::Value;

use super::claude_code::EVENTS;
use super::event::{EventKind, FileChange, HookEvent, IgnoreReason, Ignored, Parsed, ToolUse};
use super::json::{self, path_at, required, str_at};
use super::{HookEnv, MAX_NAME, bounded};
use crate::error::BrotError;
use crate::model::Harness;

/// Parse one Muse payload.
///
/// # Errors
/// `BROT201` for invalid JSON or a missing required field.
pub fn parse(event: &str, payload: &[u8], env: &HookEnv) -> Result<Parsed, BrotError> {
    if !EVENTS.contains(&event) {
        return Ok(Ignored::parsed(IgnoreReason::UnknownEvent));
    }
    let v = json::object(payload)?;
    let own = required(&v, "/session_id")?.to_owned();
    let root = env.muse_session_id.clone().filter(|s| !s.is_empty());
    let cwd = path_at(&v, "/cwd");
    let (session, subagent, kind) = match event {
        "session-start" => (
            own,
            None,
            EventKind::SessionStart {
                source: json::start_source(str_at(&v, "/source")),
                forked_from: None,
            },
        ),
        "session-end" => (
            own,
            None,
            EventKind::SessionEnd {
                reason: json::reason(str_at(&v, "/reason")),
            },
        ),
        "post-compact" => (own, None, EventKind::Compacted),
        "subagent-start" | "subagent-stop" => {
            let id = str_at(&v, "/subagent_id").unwrap_or_default();
            if id.ends_with("-reminder") {
                return Ok(Ignored::parsed(IgnoreReason::ReminderObserver(bounded(
                    id, MAX_NAME,
                ))));
            }
            let child = str_at(&v, "/child_session_id").map_or(own, str::to_owned);
            let Some(parent) = root.filter(|r| *r != child) else {
                return Ok(Ignored::parsed(IgnoreReason::NoParentSession));
            };
            let kind = if event == "subagent-start" {
                EventKind::SubagentStart {
                    child,
                    agent_type: None,
                }
            } else {
                EventKind::SubagentStop { child }
            };
            (parent, None, kind)
        }
        _ => {
            let tool = match tool(&v, event == "post-tool-use-failure", cwd.as_deref())? {
                Ok(t) => t,
                Err(reason) => return Ok(Ignored::parsed(reason)),
            };
            let kind = EventKind::ToolUsed { tool };
            match root.filter(|r| *r != own) {
                Some(parent) => (parent, Some(own), kind),
                None => (own, None, kind),
            }
        }
    };
    Ok(Parsed::Event(HookEvent {
        harness: Harness::Muse,
        session,
        subagent,
        cwd,
        transcript: path_at(&v, "/transcript_path"),
        kind,
    }))
}

fn tool(
    v: &Value,
    failed: bool,
    cwd: Option<&Path>,
) -> Result<Result<ToolUse, IgnoreReason>, BrotError> {
    let name = required(v, "/tool_name")?;
    Ok(match name {
        "bash" => {
            let result = json::decoded(v.get(if failed { "error" } else { "tool_response" }));
            let exit = result
                .as_ref()
                .and_then(|r| r.get("exit_code"))
                .and_then(Value::as_i64);
            Ok(ToolUse::Shell {
                command: required(v, "/tool_input/command")?.to_owned(),
                cwd: path_at(v, "/tool_input/workdir").or_else(|| cwd.map(Path::to_path_buf)),
                failed: failed || exit != Some(0),
                output: result
                    .as_ref()
                    .and_then(|r| str_at(r, "/output"))
                    .map(str::to_owned),
            })
        }
        "write_file" if failed => Err(IgnoreReason::FailedFileWrite),
        "write_file" => {
            let path = match str_at(v, "/tool_response/filePath") {
                Some(abs) => abs,
                None => required(v, "/tool_input/path")?,
            };
            Ok(ToolUse::FileWrite {
                path: json::write_path(path, cwd),
                change: FileChange::Unknown,
            })
        }
        other => Err(IgnoreReason::UntrackedTool(bounded(other, MAX_NAME))),
    })
}
