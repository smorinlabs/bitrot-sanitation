//! OpenCode adapter (captured plugin inputs from OpenCode 2.3.0 and 2.5.1;
//! P04-TS01 and OpenCode v2.5.1 parity capture).
//!
//! OpenCode has no command hooks: the T4 plugin receives in-process objects
//! and shells out to `brot`. **The contract this adapter defines** (design
//! §10.3; T4 implements it): the plugin pipes the object it received,
//! verbatim, as JSON on stdin, under one of these event names:
//!
//! | Event | Object | Maps to |
//! |---|---|---|
//! | `session-created` | the `session.created` event | `parentID` set: subagent start from the parent; else session start, `startup` (or `clear` when `clearedFrom` is set; FR-HOOK-11) |
//! | `session-forked` | the `session.hook("fork")` input `{sessionID}` (plus optional `forkedFrom` and `directory` from `ctx.session.get`) or a `session.forked` event | session start, `fork`; the plugin resolves `fork.sessionID` via `ctx.session.get` and sends it as `forkedFrom` |
//! | `execution-ended` | a `session.execution.*` event other than `started` | `interrupted` with `reason: "shutdown"`: session end; else one execution ended (FR-HOOK-12, 13) |
//! | `session-deleted` | the `session.deleted` event (`data.sessionID`) | session end, `deleted` |
//! | `pre-tool` | the `tool.execute.before` input (plus optional `directory`) | pre-tool raw-delete guard for `shell` (P24) |
//! | `tool-after` | the `tool.execute.after` input (plus optional `directory`) | `shell` and `write` tool uses |
//! | `post-compact` | a compaction event (`data.sessionID`) or hook input (`sessionID`) | compacted (re-injects bounded context via `{"context": …}`, P21) |
//!
//! The plugin may add a top-level `directory` (the session's directory or
//! `ctx.location.directory`) to `pre-tool`, `tool-after`, `session-created`,
//! or `session-forked`; OpenCode 2.5.1 omits `input.workdir` on default-cwd
//! `shell` calls, so `directory` supplies the working directory, and a
//! relative `write` path is joined to it (staying relative without it). Any
//! other event name is ignored unread.
//!
//! - The shell tool is `shell`; a non-zero exit is still `status:
//!   "completed"`, so failure comes from `result.output.exitCode` (D10).
//! - `write` reports creation only in its result text; that is not taken as
//!   evidence (D5), so writes are `unknown`.
//! - A tool inside a child session carries only the child's `sessionID`.

use std::path::PathBuf;

use serde_json::Value;

use super::event::{EventKind, FileChange, HookEvent, IgnoreReason, Ignored, Parsed, ToolUse};
use super::json::{self, path_at, required, str_at};
use super::{MAX_NAME, bounded};
use crate::error::BrotError;
use crate::model::{Harness, StartSource};

/// The event names this adapter handles.
pub const EVENTS: &[&str] = &[
    "session-created",
    "session-forked",
    "execution-ended",
    "session-deleted",
    "location-shutdown",
    "pre-tool",
    "tool-after",
    "post-compact",
];

/// Parse one object forwarded by the OpenCode plugin.
///
/// # Errors
/// `BROT201` for invalid JSON or a missing required field.
pub fn parse(event: &str, payload: &[u8]) -> Result<Parsed, BrotError> {
    if !EVENTS.contains(&event) {
        return Ok(Ignored::parsed(IgnoreReason::UnknownEvent));
    }
    let v = json::object(payload)?;
    let directory = path_at(&v, "/data/location/directory")
        .or_else(|| path_at(&v, "/location/directory"))
        .or_else(|| path_at(&v, "/directory"));
    let (session, kind) = match event {
        "session-created" => {
            let id = json::required_id(&v, "/data/sessionID")?;
            match json::opt_id(&v, "/data/parentID")? {
                Some(parent) => (
                    parent,
                    EventKind::SubagentStart {
                        child: id,
                        agent_type: str_at(&v, "/data/agent").map(|a| bounded(a, MAX_NAME)),
                    },
                ),
                None => {
                    // Used whole: a cut ID would name another session.
                    let cleared_from = json::opt_id(&v, "/clearedFrom")?;
                    (
                        id,
                        EventKind::SessionStart {
                            source: if cleared_from.is_some() {
                                StartSource::Clear
                            } else {
                                StartSource::Startup
                            },
                            forked_from: None,
                            cleared_from,
                            synthetic: false,
                        },
                    )
                }
            }
        }
        "session-forked" => (
            match json::opt_id(&v, "/sessionID")? {
                Some(id) => id,
                None => json::required_id(&v, "/data/sessionID")?,
            },
            EventKind::SessionStart {
                source: StartSource::Fork,
                // Used whole: a cut ID would name another session.
                forked_from: match json::opt_id(&v, "/forkedFrom")? {
                    Some(parent) => Some(parent),
                    None => json::opt_id(&v, "/data/parentID")?,
                },
                cleared_from: None,
                synthetic: false,
            },
        ),
        "session-deleted" => (
            match json::opt_id(&v, "/data/sessionID")? {
                Some(id) => id,
                None => json::required_id(&v, "/data/info/id")?,
            },
            EventKind::SessionEnd {
                reason: "deleted".to_owned(),
            },
        ),
        "location-shutdown" => (
            match json::opt_id(&v, "/sessionID")? {
                Some(id) => id,
                None => json::required_id(&v, "/data/sessionID")?,
            },
            EventKind::SessionEnd {
                reason: "shutdown".to_owned(),
            },
        ),
        "execution-ended" => {
            let session = json::required_id(&v, "/data/sessionID")?;
            let ty = str_at(&v, "/type").unwrap_or_default();
            let suffix = ty.strip_prefix("session.execution.").unwrap_or(ty);
            let reason = str_at(&v, "/data/reason");
            let kind = if suffix == "interrupted" && reason == Some("shutdown") {
                EventKind::SessionEnd {
                    reason: "shutdown".to_owned(),
                }
            } else {
                EventKind::ExecutionEnded {
                    reason: json::reason(reason.or(Some(suffix).filter(|s| !s.is_empty()))),
                }
            };
            (session, kind)
        }
        "post-compact" => (
            match json::opt_id(&v, "/data/sessionID")? {
                Some(id) => id,
                None => json::required_id(&v, "/sessionID")?,
            },
            EventKind::Compacted,
        ),
        "pre-tool" => {
            let session = json::required_id(&v, "/sessionID")?;
            match pre_tool(&v, directory.as_ref()) {
                Ok((command, cwd)) => (session, EventKind::PreToolUse { command, cwd }),
                Err(reason) => return Ok(Ignored::parsed(reason)),
            }
        }
        _ => {
            let session = json::required_id(&v, "/sessionID")?;
            match tool(&v, directory.as_ref())? {
                Ok(tool) => (session, EventKind::ToolUsed { tool }),
                Err(reason) => return Ok(Ignored::parsed(reason)),
            }
        }
    };
    let call_id = matches!(kind, EventKind::ToolUsed { .. })
        .then(|| {
            json::opt_call_id(&v, "/id")
                .or_else(|| json::opt_call_id(&v, "/callID"))
                .or_else(|| json::opt_call_id(&v, "/call_id"))
        })
        .flatten();
    Ok(Parsed::Event(HookEvent {
        harness: Harness::OpenCode,
        session,
        subagent: None,
        cwd: directory,
        transcript: None,
        call_id,
        instance_id: None,
        pid: None,
        kind,
    }))
}

fn pre_tool(
    v: &Value,
    directory: Option<&PathBuf>,
) -> Result<(String, Option<PathBuf>), IgnoreReason> {
    let name = json::tool_name(v, "/tool")?;
    if name != "shell" {
        return Err(IgnoreReason::UntrackedTool(name));
    }
    let command = json::command(v, "/input/command")?;
    let cwd = match str_at(v, "/input/workdir") {
        Some(_) => path_at(v, "/input/workdir"),
        None => directory.cloned(),
    };
    Ok((command, cwd))
}

fn tool(
    v: &Value,
    directory: Option<&PathBuf>,
) -> Result<Result<ToolUse, IgnoreReason>, BrotError> {
    let name = match json::tool_name(v, "/tool") {
        Ok(n) => n,
        Err(reason) => return Ok(Err(reason)),
    };
    let completed = str_at(v, "/status") == Some("completed");
    Ok(match name.as_str() {
        "shell" => {
            let command = match json::command(v, "/input/command") {
                Ok(c) => c,
                Err(reason) => return Ok(Err(reason)),
            };
            let exit = v
                .pointer("/result/output/exitCode")
                .or_else(|| v.pointer("/result/metadata/exit"))
                .and_then(Value::as_i64);
            Ok(ToolUse::Shell {
                command,
                // A relative `workdir` is unknown (design §10.3), never the
                // session directory; only an absent one falls back to it.
                cwd: match str_at(v, "/input/workdir") {
                    Some(_) => path_at(v, "/input/workdir"),
                    None => directory.cloned(),
                },
                failed: !completed || exit != Some(0),
                exit_known: !completed || exit.is_some(),
                pending: false,
                output: str_at(v, "/result/output/output")
                    .or_else(|| str_at(v, "/result/content/0/text"))
                    .map(str::to_owned),
            })
        }
        "write" if !completed => Err(IgnoreReason::FailedFileWrite),
        "write" => Ok(ToolUse::FileWrite {
            path: json::write_path(required(v, "/input/path")?, directory.map(PathBuf::as_path)),
            change: match v.get("existedBefore").and_then(Value::as_bool) {
                Some(false) => FileChange::Created,
                Some(true) => FileChange::Modified,
                None => FileChange::Unknown,
            },
        }),
        _ => Err(IgnoreReason::UntrackedTool(name)),
    })
}
