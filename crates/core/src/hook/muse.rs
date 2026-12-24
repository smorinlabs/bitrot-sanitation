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
use crate::model::{Harness, StartSource};

/// Parse one Muse payload.
///
/// # Errors
/// `BROT201` for invalid JSON or a missing required field.
pub fn parse(event: &str, payload: &[u8], env: &HookEnv) -> Result<Parsed, BrotError> {
    if !EVENTS.contains(&event) && event != "session-fork" {
        return Ok(Ignored::parsed(IgnoreReason::UnknownEvent));
    }
    let v = json::object(payload)?;
    if event != "session-fork" {
        json::check_event_name(&v, event)?;
    }
    let own = json::required_id(&v, "/session_id")?;
    // The environment is not the payload: an unusable value is absent.
    let root = env
        .muse_session_id
        .clone()
        .filter(|s| !s.is_empty() && json::valid_id(s));
    let cwd = path_at(&v, "/cwd");
    let (session, subagent, kind) = match event {
        "session-start" => (
            own,
            None,
            EventKind::SessionStart {
                source: json::start_source(str_at(&v, "/source")),
                forked_from: json::opt_id(&v, "/fork_source_session_id")?
                    .or(json::opt_id(&v, "/parent_session_id")?),
                cleared_from: None,
                synthetic: false,
            },
        ),
        "session-fork" => (
            own,
            None,
            EventKind::SessionStart {
                source: StartSource::Fork,
                forked_from: json::opt_id(&v, "/source_session_id")?
                    .or(json::opt_id(&v, "/parent_session_id")?)
                    .or(json::opt_id(&v, "/fork_source_session_id")?),
                cleared_from: None,
                synthetic: false,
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
        "pre-tool" => {
            let (command, tool_cwd) = match pre_tool(&v, cwd.as_deref()) {
                Ok(pair) => pair,
                Err(reason) => return Ok(Ignored::parsed(reason)),
            };
            let kind = EventKind::PreToolUse {
                command,
                cwd: tool_cwd,
            };
            match root.filter(|r| *r != own) {
                Some(parent) => (parent, Some(own), kind),
                None => (own, None, kind),
            }
        }
        "subagent-start" | "subagent-stop" => {
            let id = str_at(&v, "/subagent_id").unwrap_or_default();
            let is_reminder = id.ends_with("-reminder")
                || str_at(&v, "/subagent_type").is_some_and(|t| t.eq_ignore_ascii_case("reminder"))
                || v.pointer("/is_reminder") == Some(&Value::Bool(true));
            if is_reminder {
                return Ok(Ignored::parsed(IgnoreReason::ReminderObserver(bounded(
                    if id.is_empty() { "reminder" } else { id },
                    MAX_NAME,
                ))));
            }
            let child = json::opt_id(&v, "/child_session_id")?.unwrap_or(own);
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
    let call_id = matches!(kind, EventKind::ToolUsed { .. })
        .then(|| {
            json::opt_call_id(&v, "/tool_use_id").or_else(|| json::opt_call_id(&v, "/call_id"))
        })
        .flatten();
    Ok(Parsed::Event(HookEvent {
        harness: Harness::Muse,
        session,
        subagent,
        cwd,
        transcript: path_at(&v, "/transcript_path"),
        call_id,
        instance_id: None,
        pid: None,
        kind,
    }))
}

fn pre_tool(
    v: &Value,
    cwd: Option<&Path>,
) -> Result<(String, Option<std::path::PathBuf>), IgnoreReason> {
    let name = json::tool_name(v, "/tool_name")?;
    if !matches!(name.as_str(), "bash" | "shell") {
        return Err(IgnoreReason::UntrackedTool(name));
    }
    let command = json::command(v, "/tool_input/command")?;
    let tool_cwd = match str_at(v, "/tool_input/workdir") {
        Some(_) => path_at(v, "/tool_input/workdir"),
        None => cwd.map(Path::to_path_buf),
    };
    Ok((command, tool_cwd))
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
        "bash" | "shell" => {
            let command = match json::command(v, "/tool_input/command") {
                Ok(c) => c,
                Err(reason) => return Ok(Err(reason)),
            };
            let result = json::decoded(v.get(if failed { "error" } else { "tool_response" }));
            let exit = result
                .as_ref()
                .and_then(|r| r.get("exit_code"))
                .and_then(Value::as_i64);
            // Muse managed-bash yields `execution_state: "background_running"`
            // without an `exit_code` yet; treat as non-failed so disk verification
            // in `filter_candidates` decides cleanly.
            let bg_running = !failed
                && exit.is_none()
                && result.as_ref().and_then(|r| str_at(r, "/execution_state"))
                    == Some("background_running");
            Ok(ToolUse::Shell {
                command,
                // A relative `workdir` is unknown (design §10.3), never the
                // session directory; only an absent one falls back to it.
                cwd: match str_at(v, "/tool_input/workdir") {
                    Some(_) => path_at(v, "/tool_input/workdir"),
                    None => cwd.map(Path::to_path_buf),
                },
                failed: failed || (!bg_running && exit != Some(0)),
                exit_known: failed || exit.is_some(),
                pending: bg_running,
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
        _ => Err(IgnoreReason::UntrackedTool(name)),
    })
}
