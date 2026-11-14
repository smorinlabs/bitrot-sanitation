//! OpenCode adapter (captured plugin inputs from OpenCode 2.3.0; P04-TS01).
//!
//! OpenCode has no command hooks: the T4 plugin receives in-process objects
//! and shells out to `brot`. **The contract this adapter defines** (design
//! §10.3; T4 implements it): the plugin pipes the object it received,
//! verbatim, as JSON on stdin, under one of these event names:
//!
//! | Event | Object | Maps to |
//! |---|---|---|
//! | `session-created` | the `session.created` event | `parentID` set: subagent start from the parent; else session start, `startup` (FR-HOOK-11) |
//! | `session-forked` | the `session.hook("fork")` input, `{sessionID}` (the new session), plus an optional top-level `forkedFrom` the plugin adds | session start, `fork`; the original is not in OpenCode's input (D16), so the plugin sends it as `forkedFrom` when it can ask OpenCode for it |
//! | `execution-ended` | a `session.execution.*` event other than `started` | `interrupted` with `reason: "shutdown"`: session end; else one execution ended (FR-HOOK-12, 13) |
//! | `session-deleted` | the `session.deleted` event (not captured) | session end, `deleted` |
//! | `tool-after` | the `tool.execute.after` input | `shell` and `write` tool uses |
//!
//! The plugin may add a top-level `directory` (its `ctx.location.directory`)
//! to a `tool-after` object; a relative `write` path is joined to it, and
//! stays relative without it. Any other event name is ignored unread.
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
    "tool-after",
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
            let id = required(&v, "/data/sessionID")?.to_owned();
            match str_at(&v, "/data/parentID") {
                Some(parent) => (
                    parent.to_owned(),
                    EventKind::SubagentStart {
                        child: id,
                        agent_type: str_at(&v, "/data/agent").map(|a| bounded(a, MAX_NAME)),
                    },
                ),
                None => (
                    id,
                    EventKind::SessionStart {
                        source: StartSource::Startup,
                        forked_from: None,
                    },
                ),
            }
        }
        "session-forked" => (
            required(&v, "/sessionID")?.to_owned(),
            EventKind::SessionStart {
                source: StartSource::Fork,
                // Used whole: a cut ID would name another session.
                forked_from: str_at(&v, "/forkedFrom")
                    .filter(|p| !p.is_empty())
                    .map(str::to_owned),
            },
        ),
        "session-deleted" => (
            str_at(&v, "/data/sessionID")
                .or_else(|| str_at(&v, "/data/info/id"))
                .ok_or_else(|| json::bad("payload has no /data/sessionID"))?
                .to_owned(),
            EventKind::SessionEnd {
                reason: "deleted".to_owned(),
            },
        ),
        "execution-ended" => {
            let session = required(&v, "/data/sessionID")?.to_owned();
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
        _ => {
            let session = required(&v, "/sessionID")?.to_owned();
            match tool(&v, directory.as_ref())? {
                Ok(tool) => (session, EventKind::ToolUsed { tool }),
                Err(reason) => return Ok(Ignored::parsed(reason)),
            }
        }
    };
    Ok(Parsed::Event(HookEvent {
        harness: Harness::OpenCode,
        session,
        subagent: None,
        cwd: directory,
        transcript: None,
        kind,
    }))
}

fn tool(
    v: &Value,
    directory: Option<&PathBuf>,
) -> Result<Result<ToolUse, IgnoreReason>, BrotError> {
    let name = required(v, "/tool")?;
    let completed = str_at(v, "/status") == Some("completed");
    Ok(match name {
        "shell" => {
            let exit = v
                .pointer("/result/output/exitCode")
                .or_else(|| v.pointer("/result/metadata/exit"))
                .and_then(Value::as_i64);
            Ok(ToolUse::Shell {
                command: required(v, "/input/command")?.to_owned(),
                cwd: path_at(v, "/input/workdir").or_else(|| directory.cloned()),
                failed: !completed || exit != Some(0),
                output: str_at(v, "/result/output/output").map(str::to_owned),
            })
        }
        "write" if !completed => Err(IgnoreReason::FailedFileWrite),
        "write" => Ok(ToolUse::FileWrite {
            path: json::write_path(required(v, "/input/path")?, directory.map(PathBuf::as_path)),
            change: FileChange::Unknown,
        }),
        other => Err(IgnoreReason::UntrackedTool(bounded(other, MAX_NAME))),
    })
}
