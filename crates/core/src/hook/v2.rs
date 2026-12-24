//! Versioned structured stdin JSON hook envelope `"v": 2` (ADR-0001 §3.2, #9).
//!
//! Thin harness shims (OpenCode, Pi, DeepSeek Harness, or future harnesses) may
//! emit a self-describing `"v": 2` JSON envelope on stdin to
//! `brot hook <harness> <event>`:
//!
//! ```json
//! {
//!   "v": 2,
//!   "session": "ses-1",
//!   "instance_id": "opencode-inst-1",
//!   "call_id": "call-42",
//!   "cwd": "/work/repo",
//!   "pid": 12345,
//!   "event": "tool-after",
//!   "evidence": {
//!     "kind": "shell",
//!     "command": "git worktree add ../wt -b feat",
//!     "exit_code": 0,
//!     "output": "Preparing worktree"
//!   },
//!   "harness_fields": {
//!     "tool_name": "shell"
//!   }
//! }
//! ```
//!
//! When `"v"` is absent, `null`, or `1`, [`super::parse`] falls back to the
//! harness's legacy `v1` adapter unchanged.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::event::{
    EventKind, FileChange, HookEvent, IgnoreReason, Ignored, Parsed, PreToolTarget, ToolUse,
    WritePath,
};
use super::json::{self, path_at, str_at};
use super::{HookEnv, MAX_NAME, bounded};
use crate::error::BrotError;
use crate::model::{Harness, StartSource};

/// Supported structured hook envelope version (`"v": 2`).
pub const ENVELOPE_V2: u64 = 2;

/// Legacy hook envelope version (`"v": 1` or omitted `"v"`).
pub const ENVELOPE_V1: u64 = 1;

/// Parse one already-decoded JSON object whose `"v"` equals [`ENVELOPE_V2`].
///
/// # Errors
/// `BROT201` for a missing or invalid required field, an event mismatch, or a
/// malformed structured field. Error messages never quote payload text (H1).
pub(super) fn parse(
    harness: Harness,
    cli_event: &str,
    v: &Value,
    env: &HookEnv,
) -> Result<Parsed, BrotError> {
    let payload_event = json::required(v, "/event")?;
    if !event_matches(payload_event, cli_event) {
        return Err(json::bad("payload event does not match the event"));
    }

    let instance_id = opt_checked_string_id(v, "instance_id", "/instance_id")?;
    let cwd = opt_checked_abs_path(v, "cwd", "/cwd")?;
    let pid = opt_positive_pid(v)?;
    let raw_call_id = opt_checked_call_id(v)?;
    let evidence = object_field(v, "evidence")?;
    let _harness_fields = object_field(v, "harness_fields")?;
    let ev_val = Value::Object(evidence.clone());

    let transcript = opt_checked_abs_path(&ev_val, "evidence.transcript", "/transcript")?;
    let ev_subagent = opt_checked_string_id(&ev_val, "evidence.subagent", "/subagent")?;
    let opt_session = opt_checked_string_id(v, "session", "/session")?;

    let (session, subagent, kind) = match cli_event {
        "session-start" | "session-created" | "session-forked" | "session-fork" => {
            let own = require_session(opt_session)?;
            let parent =
                opt_checked_string_id(&ev_val, "evidence.parent_session", "/parent_session")?.or(
                    opt_checked_string_id(&ev_val, "evidence.parent", "/parent")?,
                );
            let is_subagent = opt_bool(&ev_val, "evidence.is_subagent", "is_subagent")?
                .unwrap_or(false)
                || (cli_event == "session-created" && parent.is_some());
            if is_subagent && let Some(parent) = parent.filter(|p| *p != own) {
                let agent_type = str_at(&ev_val, "/agent_type").map(|s| bounded(s, MAX_NAME));
                (
                    parent,
                    None,
                    EventKind::SubagentStart {
                        child: own,
                        agent_type,
                    },
                )
            } else {
                let forked_from =
                    opt_checked_string_id(&ev_val, "evidence.forked_from", "/forked_from")?;
                let cleared_from =
                    opt_checked_string_id(&ev_val, "evidence.cleared_from", "/cleared_from")?;
                let synthetic =
                    opt_bool(&ev_val, "evidence.synthetic", "synthetic")?.unwrap_or(false);
                let raw_source = str_at(&ev_val, "/source");
                let source = if matches!(cli_event, "session-forked" | "session-fork") {
                    StartSource::Fork
                } else if is_subagent {
                    StartSource::Subagent
                } else if let Some(s) = raw_source {
                    let parsed = json::start_source(Some(s));
                    if parsed == StartSource::Startup && forked_from.is_some() {
                        StartSource::Fork
                    } else {
                        parsed
                    }
                } else if forked_from.is_some() {
                    StartSource::Fork
                } else if cleared_from.is_some() {
                    StartSource::Clear
                } else {
                    StartSource::Startup
                };
                match ev_subagent.filter(|c| *c != own) {
                    Some(child) => (
                        own,
                        Some(child),
                        EventKind::SessionStart {
                            source: StartSource::Subagent,
                            forked_from,
                            cleared_from,
                            synthetic,
                        },
                    ),
                    None => (
                        own,
                        None,
                        EventKind::SessionStart {
                            source,
                            forked_from,
                            cleared_from,
                            synthetic,
                        },
                    ),
                }
            }
        }
        "session-end" | "session-deleted" | "location-shutdown" => {
            let default_reason = match cli_event {
                "session-deleted" => "deleted",
                "location-shutdown" => "shutdown",
                _ => "unknown",
            };
            let reason = json::reason(str_at(&ev_val, "/reason").or(Some(default_reason)));
            let scope = str_at(&ev_val, "/scope");
            if cli_event != "session-deleted" && opt_session.is_none() {
                if instance_id.is_none() {
                    return Err(json::bad(
                        "payload has no session (and no instance_id for instance shutdown)",
                    ));
                }
                let scope_cwd = match scope {
                    Some("instance") => None,
                    Some("directory") => {
                        if cwd.is_none() {
                            return Err(json::bad(
                                "payload directory shutdown requires absolute cwd",
                            ));
                        }
                        cwd.clone()
                    }
                    Some(_) => {
                        return Err(json::bad("payload evidence.scope is not supported"));
                    }
                    None => {
                        return Err(json::bad(
                            "payload instance shutdown requires explicit evidence.scope",
                        ));
                    }
                };
                (
                    String::new(),
                    None,
                    EventKind::InstanceShutdown { scope_cwd, reason },
                )
            } else {
                let own = require_session(opt_session)?;
                let keep_alive = opt_bool(&ev_val, "evidence.keep_alive", "keep_alive")?
                    .unwrap_or(false)
                    || (harness == Harness::Pi && reason == "reload");
                let kind = if keep_alive {
                    EventKind::ExecutionEnded { reason }
                } else {
                    EventKind::SessionEnd { reason }
                };
                (own, ev_subagent, kind)
            }
        }
        "subagent-start" | "subagent-stop" => {
            if opt_bool(&ev_val, "evidence.is_reminder", "is_reminder")?.unwrap_or(false) {
                let label = str_at(&ev_val, "/agent_type")
                    .or_else(|| str_at(&ev_val, "/child"))
                    .unwrap_or("reminder");
                return Ok(Ignored::parsed(IgnoreReason::ReminderObserver(bounded(
                    label, MAX_NAME,
                ))));
            }
            let own = require_session(opt_session)?;
            let ev_child = opt_checked_string_id(&ev_val, "evidence.child", "/child")?;
            let ev_parent =
                opt_checked_string_id(&ev_val, "evidence.parent_session", "/parent_session")?.or(
                    opt_checked_string_id(&ev_val, "evidence.parent", "/parent")?,
                );
            let (parent, child) = if let Some(child) = ev_child {
                (own, child)
            } else if let Some(parent) = ev_parent {
                (parent, own)
            } else if harness == Harness::Muse {
                let Some(root) = env
                    .muse_session_id
                    .as_deref()
                    .filter(|id| json::valid_id(id))
                else {
                    return Ok(Ignored::parsed(IgnoreReason::NoParentSession));
                };
                if root == own {
                    return Ok(Ignored::parsed(IgnoreReason::NoParentSession));
                }
                (root.to_owned(), own)
            } else {
                return Err(json::bad("payload has no evidence.child"));
            };
            let kind = if cli_event == "subagent-start" {
                EventKind::SubagentStart {
                    child,
                    agent_type: str_at(&ev_val, "/agent_type").map(|s| bounded(s, MAX_NAME)),
                }
            } else {
                EventKind::SubagentStop { child }
            };
            (parent, None, kind)
        }
        "post-compact" => (
            require_session(opt_session)?,
            ev_subagent,
            EventKind::Compacted,
        ),
        "execution-ended" | "stop" => {
            let own = require_session(opt_session)?;
            let reason = json::reason(str_at(&ev_val, "/reason"));
            let is_shutdown = opt_bool(&ev_val, "evidence.shutdown", "shutdown")?.unwrap_or(false)
                || (cli_event == "execution-ended" && reason == "shutdown");
            let kind = if is_shutdown {
                EventKind::SessionEnd {
                    reason: "shutdown".to_owned(),
                }
            } else {
                EventKind::ExecutionEnded { reason }
            };
            (own, ev_subagent, kind)
        }
        "pre-tool" => {
            let own = require_session(opt_session)?;
            if is_remote_host(&ev_val) {
                return Ok(Ignored::parsed(IgnoreReason::RemoteHost));
            }
            match parse_pre_tool(&ev_val, cwd.as_deref())? {
                Ok(kind) => (own, ev_subagent, kind),
                Err(reason) => return Ok(Ignored::parsed(reason)),
            }
        }
        "post-tool-use" | "post-tool-use-failure" | "tool-after" => {
            let own = require_session(opt_session)?;
            if is_remote_host(&ev_val) {
                return Ok(Ignored::parsed(IgnoreReason::RemoteHost));
            }
            let event_failed = cli_event == "post-tool-use-failure";
            match parse_tool_used(&ev_val, cwd.as_deref(), event_failed)? {
                Ok(tool) => (own, ev_subagent, EventKind::ToolUsed { tool }),
                Err(reason) => return Ok(Ignored::parsed(reason)),
            }
        }
        _ => return Ok(Ignored::parsed(IgnoreReason::UnknownEvent)),
    };

    let call_id = matches!(kind, EventKind::ToolUsed { .. })
        .then_some(raw_call_id)
        .flatten();
    let subagent = subagent.filter(|c| c != &session);

    Ok(Parsed::Event(HookEvent {
        harness,
        session,
        subagent,
        cwd,
        transcript,
        call_id,
        instance_id,
        pid,
        kind,
    }))
}

fn event_matches(payload_event: &str, cli_event: &str) -> bool {
    if payload_event == cli_event {
        return true;
    }
    cli_event == "pre-tool" && payload_event == "pre-tool-use"
}

fn require_session(session: Option<String>) -> Result<String, BrotError> {
    session.ok_or_else(|| json::bad("payload has no session"))
}

fn object_field<'a>(v: &'a Value, key: &str) -> Result<&'a Map<String, Value>, BrotError> {
    static EMPTY: std::sync::LazyLock<Map<String, Value>> = std::sync::LazyLock::new(Map::new);
    match v.get(key) {
        None | Some(Value::Null) => Ok(&EMPTY),
        Some(Value::Object(map)) => Ok(map),
        Some(_) => Err(json::bad(format!("payload {key} must be a JSON object"))),
    }
}

fn opt_checked_string_id(v: &Value, field: &str, ptr: &str) -> Result<Option<String>, BrotError> {
    let key = ptr.trim_start_matches('/');
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(_)) => json::opt_id(v, ptr),
        Some(_) => Err(json::bad(format!("payload {field} must be a string"))),
    }
}

fn opt_checked_abs_path(v: &Value, field: &str, ptr: &str) -> Result<Option<PathBuf>, BrotError> {
    let key = ptr.trim_start_matches('/');
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(_)) => Ok(path_at(v, ptr)),
        Some(_) => Err(json::bad(format!("payload {field} must be a string"))),
    }
}

fn opt_checked_call_id(v: &Value) -> Result<Option<String>, BrotError> {
    match v.get("call_id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(_)) => Ok(json::opt_call_id(v, "/call_id")),
        Some(_) => Err(json::bad("payload call_id must be a string")),
    }
}

fn opt_positive_pid(v: &Value) -> Result<Option<i64>, BrotError> {
    match v.get("pid") {
        None | Some(Value::Null) => Ok(None),
        Some(val) => match val.as_i64() {
            Some(pid) if pid > 0 => Ok(Some(pid)),
            _ => Err(json::bad("payload pid must be a positive integer")),
        },
    }
}

fn opt_bool(v: &Value, field: &str, key: &str) -> Result<Option<bool>, BrotError> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(json::bad(format!("payload {field} must be a boolean"))),
    }
}

fn is_remote_host(ev: &Value) -> bool {
    match ev.get("remote_host") {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn resolve_tool_cwd(ev: &Value, envelope_cwd: Option<&Path>) -> Result<Option<PathBuf>, BrotError> {
    match ev.get("cwd") {
        None | Some(Value::Null) => Ok(envelope_cwd.map(Path::to_path_buf)),
        Some(Value::String(_)) => Ok(path_at(ev, "/cwd")),
        Some(_) => Err(json::bad("payload evidence.cwd must be a string")),
    }
}

fn parse_pre_tool(
    ev: &Value,
    envelope_cwd: Option<&Path>,
) -> Result<Result<EventKind, IgnoreReason>, BrotError> {
    let kind = str_at(ev, "/kind");
    let tool_cwd = resolve_tool_cwd(ev, envelope_cwd)?;
    match kind {
        Some("shell") => {
            let command = match json::command(ev, "/command") {
                Ok(c) => c,
                Err(reason) => return Ok(Err(reason)),
            };
            Ok(Ok(EventKind::PreToolUse {
                command,
                cwd: tool_cwd,
            }))
        }
        Some("targets") => {
            let targets = parse_targets(ev, "targets", tool_cwd.as_deref())?;
            if targets.is_empty() {
                let name = str_at(ev, "/tool").unwrap_or("targets");
                return Ok(Err(IgnoreReason::UntrackedTool(bounded(name, MAX_NAME))));
            }
            Ok(Ok(EventKind::PreToolTargets { targets }))
        }
        Some("untracked") => {
            let name = str_at(ev, "/tool").unwrap_or("unknown");
            Ok(Err(IgnoreReason::UntrackedTool(bounded(name, MAX_NAME))))
        }
        Some(other) => Ok(Err(IgnoreReason::UntrackedTool(bounded(other, MAX_NAME)))),
        None => {
            if let Some(cmd) = str_at(ev, "/command") {
                Ok(Ok(EventKind::PreToolUse {
                    command: cmd.to_owned(),
                    cwd: tool_cwd,
                }))
            } else if let Some(name) = str_at(ev, "/tool") {
                Ok(Err(IgnoreReason::UntrackedTool(bounded(name, MAX_NAME))))
            } else {
                Ok(Err(IgnoreReason::NoToolName))
            }
        }
    }
}

fn parse_tool_used(
    ev: &Value,
    envelope_cwd: Option<&Path>,
    event_failed: bool,
) -> Result<Result<ToolUse, IgnoreReason>, BrotError> {
    let kind = str_at(ev, "/kind");
    let tool_cwd = resolve_tool_cwd(ev, envelope_cwd)?;
    let explicit_failed = opt_bool(ev, "evidence.failed", "failed")?;
    let explicit_exit_known = opt_bool(ev, "evidence.exit_known", "exit_known")?;
    let pending = opt_bool(ev, "evidence.pending", "pending")?.unwrap_or(false);

    match kind {
        Some("shell") => {
            let command = match json::command(ev, "/command") {
                Ok(c) => c,
                Err(reason) => return Ok(Err(reason)),
            };
            let exit_code = match ev.get("exit_code") {
                None | Some(Value::Null) => None,
                Some(n) => match n.as_i64() {
                    Some(code) => Some(code),
                    None => {
                        return Err(json::bad("payload evidence.exit_code must be an integer"));
                    }
                },
            };
            let failed = if event_failed {
                true
            } else if let Some(f) = explicit_failed {
                f || exit_code.is_some_and(|c| c != 0)
            } else if pending {
                // Fail closed when `pending: true` omits an explicit `failed`
                // flag (DeepSeek background/promoted), while honoring explicit
                // `failed: false` (Muse `background_running`).
                true
            } else if let Some(code) = exit_code {
                code != 0
            } else {
                // Fail closed when neither `failed` nor `exit_code` is provided.
                true
            };
            let exit_known = if pending {
                false
            } else if let Some(ek) = explicit_exit_known {
                ek
            } else {
                event_failed || explicit_failed.is_some() || exit_code.is_some()
            };
            let output = str_at(ev, "/output").map(str::to_owned);
            Ok(Ok(ToolUse::Shell {
                command,
                cwd: tool_cwd,
                failed,
                exit_known,
                pending,
                output,
            }))
        }
        Some("file-write") => {
            if event_failed || explicit_failed == Some(true) {
                return Ok(Err(IgnoreReason::FailedFileWrite));
            }
            let raw_path = json::required(ev, "/path")?;
            let change = match str_at(ev, "/change") {
                Some("created") => FileChange::Created,
                Some("modified") => FileChange::Modified,
                Some("unknown") => FileChange::Unknown,
                Some(_) => return Err(json::bad("payload evidence.change is not supported")),
                None => match opt_bool(ev, "evidence.existed_before", "existed_before")? {
                    Some(false) => FileChange::Created,
                    Some(true) => FileChange::Modified,
                    None => FileChange::Unknown,
                },
            };
            Ok(Ok(ToolUse::FileWrite {
                path: json::write_path(raw_path, tool_cwd.as_deref()),
                change,
            }))
        }
        Some("file-writes") => {
            if event_failed || explicit_failed == Some(true) {
                return Ok(Err(IgnoreReason::FailedFileWrite));
            }
            let writes = parse_write_paths(ev, "paths", tool_cwd.as_deref())?;
            if writes.is_empty() {
                return Ok(Err(IgnoreReason::UntrackedTool("file-writes".to_owned())));
            }
            Ok(Ok(ToolUse::FileWrites { writes }))
        }
        Some("patch") => {
            if event_failed || explicit_failed == Some(true) {
                return Ok(Err(IgnoreReason::FailedFileWrite));
            }
            let writes = parse_write_paths(ev, "paths", tool_cwd.as_deref())?;
            let deletes = parse_targets(ev, "deletes", tool_cwd.as_deref())?;
            if writes.is_empty() && deletes.is_empty() {
                return Ok(Err(IgnoreReason::UntrackedTool("patch".to_owned())));
            }
            if deletes.is_empty() {
                Ok(Ok(ToolUse::FileWrites { writes }))
            } else if writes.is_empty() {
                Ok(Ok(ToolUse::CloseTargets {
                    targets: deletes,
                    output: str_at(ev, "/output").map(str::to_owned),
                }))
            } else {
                Ok(Ok(ToolUse::Patch { writes, deletes }))
            }
        }
        Some("worktree-created") => {
            if event_failed || explicit_failed == Some(true) {
                return Ok(Err(IgnoreReason::FailedFileWrite));
            }
            let path = path_at(ev, "/path")
                .ok_or_else(|| json::bad("payload evidence.path must be an absolute path"))?;
            let branch = str_at(ev, "/branch").map(str::to_owned);
            Ok(Ok(ToolUse::WorktreeCreated {
                path,
                branch,
                cwd: tool_cwd,
            }))
        }
        Some("pr-created") => {
            if event_failed || explicit_failed == Some(true) {
                return Ok(Err(IgnoreReason::FailedFileWrite));
            }
            let url = json::required(ev, "/url")?.to_owned();
            Ok(Ok(ToolUse::PrCreated { url, cwd: tool_cwd }))
        }
        Some("close-targets") => {
            if event_failed || explicit_failed == Some(true) {
                return Ok(Err(IgnoreReason::FailedFileWrite));
            }
            let targets = parse_targets(ev, "targets", tool_cwd.as_deref())?;
            if targets.is_empty() {
                return Ok(Err(IgnoreReason::UntrackedTool("close-targets".to_owned())));
            }
            Ok(Ok(ToolUse::CloseTargets {
                targets,
                output: str_at(ev, "/output").map(str::to_owned),
            }))
        }
        Some("untracked") => {
            let name = str_at(ev, "/tool").unwrap_or("unknown");
            Ok(Err(IgnoreReason::UntrackedTool(bounded(name, MAX_NAME))))
        }
        Some(other) => Ok(Err(IgnoreReason::UntrackedTool(bounded(other, MAX_NAME)))),
        None => {
            if let Some(name) = str_at(ev, "/tool") {
                Ok(Err(IgnoreReason::UntrackedTool(bounded(name, MAX_NAME))))
            } else {
                Ok(Err(IgnoreReason::NoToolName))
            }
        }
    }
}

fn parse_write_paths(
    ev: &Value,
    key: &str,
    base: Option<&Path>,
) -> Result<Vec<WritePath>, BrotError> {
    let Some(arr) = ev.get(key) else {
        return Ok(Vec::new());
    };
    let Some(items) = arr.as_array() else {
        return Err(json::bad(format!(
            "payload evidence.{key} must be an array"
        )));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(p) = item.as_str().filter(|s| !s.is_empty()) else {
            return Err(json::bad(format!(
                "payload evidence.{key} entries must be non-empty strings"
            )));
        };
        out.push(json::write_path(p, base));
    }
    Ok(out)
}

fn parse_targets(
    ev: &Value,
    key: &str,
    default_cwd: Option<&Path>,
) -> Result<Vec<PreToolTarget>, BrotError> {
    let Some(arr) = ev.get(key) else {
        return Ok(Vec::new());
    };
    let Some(items) = arr.as_array() else {
        return Err(json::bad(format!(
            "payload evidence.{key} must be an array"
        )));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(obj) = item.as_object() else {
            return Err(json::bad(format!(
                "payload evidence.{key} entries must be JSON objects"
            )));
        };
        let target_cwd = match obj.get("cwd") {
            None | Some(Value::Null) => default_cwd.map(Path::to_path_buf),
            Some(Value::String(_)) => path_at(item, "/cwd"),
            Some(_) => return Err(json::bad("payload target cwd must be a string")),
        };
        match str_at(item, "/kind") {
            Some("harness-worktree-remove") => {
                let path = path_at(item, "/path")
                    .ok_or_else(|| json::bad("payload target path must be an absolute path"))?;
                out.push(PreToolTarget::HarnessWorktreeRemove {
                    path,
                    cwd: target_cwd,
                });
            }
            Some("mcp-pr-close") => {
                let url = str_at(item, "/url").map(str::to_owned);
                let number = obj.get("number").and_then(Value::as_u64);
                let repo = str_at(item, "/repo").map(str::to_owned);
                out.push(PreToolTarget::McpPrClose {
                    url,
                    number,
                    repo,
                    cwd: target_cwd,
                });
            }
            Some("patch-delete") => {
                let path = path_at(item, "/path")
                    .ok_or_else(|| json::bad("payload target path must be an absolute path"))?;
                out.push(PreToolTarget::PatchDelete {
                    path,
                    cwd: target_cwd,
                });
            }
            _ => return Err(json::bad("payload target kind is missing or unsupported")),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hook::parse as parse_hook;

    #[test]
    fn v2_session_start_and_instance_fields_parse_cleanly() {
        let raw = br#"{
            "v": 2,
            "session": "oc-root-2",
            "instance_id": "opencode-inst-7",
            "cwd": "/work/repo",
            "pid": 4242,
            "event": "session-created",
            "evidence": {
                "source": "startup",
                "synthetic": true,
                "transcript": "/work/transcript.jsonl"
            },
            "harness_fields": {
                "plugin_version": "0.6.0"
            }
        }"#;
        let parsed = parse_hook(
            Harness::OpenCode,
            "session-created",
            raw,
            &HookEnv::default(),
        )
        .expect("v2 session-created parses");
        assert_eq!(
            parsed,
            Parsed::Event(HookEvent {
                harness: Harness::OpenCode,
                session: "oc-root-2".to_owned(),
                subagent: None,
                cwd: Some(PathBuf::from("/work/repo")),
                transcript: Some(PathBuf::from("/work/transcript.jsonl")),
                call_id: None,
                instance_id: Some("opencode-inst-7".to_owned()),
                pid: Some(4242),
                kind: EventKind::SessionStart {
                    source: StartSource::Startup,
                    forked_from: None,
                    cleared_from: None,
                    synthetic: true,
                },
            })
        );
    }

    #[test]
    fn v2_tool_after_shell_and_file_write_parse_and_fail_closed() {
        let shell_ok = br#"{
            "v": 2,
            "session": "s-1",
            "instance_id": "inst-1",
            "call_id": "call-1",
            "cwd": "/work/repo",
            "event": "tool-after",
            "evidence": {
                "kind": "shell",
                "command": "gh pr create --fill",
                "exit_code": 0,
                "output": "https://github.com/o/r/pull/9\n"
            },
            "harness_fields": { "tool": "shell" }
        }"#;
        let Parsed::Event(ev) = parse_hook(
            Harness::OpenCode,
            "tool-after",
            shell_ok,
            &HookEnv::default(),
        )
        .unwrap() else {
            panic!("expected event");
        };
        assert_eq!(ev.call_id.as_deref(), Some("call-1"));
        assert_eq!(ev.instance_id.as_deref(), Some("inst-1"));
        assert_eq!(
            ev.kind,
            EventKind::ToolUsed {
                tool: ToolUse::Shell {
                    command: "gh pr create --fill".to_owned(),
                    cwd: Some(PathBuf::from("/work/repo")),
                    failed: false,
                    exit_known: true,
                    pending: false,
                    output: Some("https://github.com/o/r/pull/9\n".to_owned()),
                }
            }
        );

        // Missing exit_code and failed -> fails closed (`failed: true, exit_known: false`).
        let shell_unknown = br#"{
            "v": 2,
            "session": "s-1",
            "event": "tool-after",
            "evidence": { "kind": "shell", "command": "git branch feat" }
        }"#;
        let Parsed::Event(ev) = parse_hook(
            Harness::OpenCode,
            "tool-after",
            shell_unknown,
            &HookEnv::default(),
        )
        .unwrap() else {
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

        // Relative tool cwd stays unknown (never falls back to envelope cwd).
        let rel_cwd = br#"{
            "v": 2,
            "session": "s-1",
            "cwd": "/work/repo",
            "event": "tool-after",
            "evidence": {
                "kind": "shell",
                "command": "echo hi",
                "cwd": "relative/sub",
                "exit_code": 0
            }
        }"#;
        let Parsed::Event(ev) = parse_hook(
            Harness::OpenCode,
            "tool-after",
            rel_cwd,
            &HookEnv::default(),
        )
        .unwrap() else {
            panic!("expected event");
        };
        assert!(matches!(
            ev.kind,
            EventKind::ToolUsed {
                tool: ToolUse::Shell { cwd: None, .. }
            }
        ));

        // File write with existed_before: false -> Created.
        let write_ev = br#"{
            "v": 2,
            "session": "s-1",
            "cwd": "/work/repo",
            "call_id": "call-w1",
            "event": "tool-after",
            "evidence": {
                "kind": "file-write",
                "path": "notes.txt",
                "existed_before": false
            }
        }"#;
        let Parsed::Event(ev) = parse_hook(
            Harness::OpenCode,
            "tool-after",
            write_ev,
            &HookEnv::default(),
        )
        .unwrap() else {
            panic!("expected event");
        };
        assert_eq!(
            ev.kind,
            EventKind::ToolUsed {
                tool: ToolUse::FileWrite {
                    path: WritePath::Absolute(PathBuf::from("/work/repo/notes.txt")),
                    change: FileChange::Created,
                }
            }
        );
    }

    #[test]
    fn v2_instance_shutdown_and_validation_reject_malformed_envelopes() {
        let inst_shutdown = br#"{
            "v": 2,
            "instance_id": "inst-9",
            "cwd": "/work/repo",
            "event": "location-shutdown",
            "evidence": { "scope": "instance", "reason": "shutdown" }
        }"#;
        let Parsed::Event(ev) = parse_hook(
            Harness::OpenCode,
            "location-shutdown",
            inst_shutdown,
            &HookEnv::default(),
        )
        .unwrap() else {
            panic!("expected instance shutdown");
        };
        assert_eq!(ev.instance_id.as_deref(), Some("inst-9"));
        assert_eq!(
            ev.kind,
            EventKind::InstanceShutdown {
                scope_cwd: None,
                reason: "shutdown".to_owned(),
            }
        );

        // Unsupported version fails cleanly without quoting payload text.
        let bad_v = parse_hook(
            Harness::OpenCode,
            "session-created",
            br#"{"v":3,"session":"secret","event":"session-created"}"#,
            &HookEnv::default(),
        )
        .unwrap_err();
        assert_eq!(bad_v.code, crate::ErrorCode::Usage);
        assert!(!bad_v.message.contains("secret"));

        // Mismatched event fails cleanly without quoting payload text.
        let bad_ev = parse_hook(
            Harness::OpenCode,
            "session-created",
            br#"{"v":2,"session":"s1","event":"tool-after"}"#,
            &HookEnv::default(),
        )
        .unwrap_err();
        assert_eq!(bad_ev.code, crate::ErrorCode::Usage);
        assert!(!bad_ev.message.contains("tool-after"));

        // Non-positive PID rejected.
        let bad_pid = parse_hook(
            Harness::OpenCode,
            "session-created",
            br#"{"v":2,"session":"s1","pid":0,"event":"session-created"}"#,
            &HookEnv::default(),
        )
        .unwrap_err();
        assert_eq!(bad_pid.code, crate::ErrorCode::Usage);

        // Explicit `"v": 1` falls back cleanly to legacy v1 adapter.
        let v1_fb = parse_hook(
            Harness::ClaudeCode,
            "session-start",
            br#"{"v":1,"session_id":"cc-1","source":"startup"}"#,
            &HookEnv::default(),
        )
        .unwrap();
        assert!(matches!(
            v1_fb,
            Parsed::Event(HookEvent {
                harness: Harness::ClaudeCode,
                ..
            })
        ));
    }

    #[test]
    fn v2_shutdown_never_widens_silently_and_parentless_subagent_and_pending_match_v1() {
        // `session-deleted` without `session` MUST fail closed (even with instance_id + scope).
        let del_missing = parse_hook(
            Harness::OpenCode,
            "session-deleted",
            br#"{
                "v": 2,
                "instance_id": "inst-9",
                "event": "session-deleted",
                "evidence": { "scope": "instance" }
            }"#,
            &HookEnv::default(),
        )
        .unwrap_err();
        assert_eq!(del_missing.code, crate::ErrorCode::Usage);

        // `session-end` without `session` and without explicit `scope` MUST fail closed.
        let end_missing_scope = parse_hook(
            Harness::Pi,
            "session-end",
            br#"{
                "v": 2,
                "instance_id": "inst-9",
                "event": "session-end",
                "evidence": {}
            }"#,
            &HookEnv::default(),
        )
        .unwrap_err();
        assert_eq!(end_missing_scope.code, crate::ErrorCode::Usage);

        // `location-shutdown` without explicit `scope` or with relative `cwd` MUST fail closed.
        for bad in [
            br#"{"v":2,"instance_id":"inst-9","cwd":"/work/repo","event":"location-shutdown","evidence":{}}"#.as_slice(),
            br#"{"v":2,"instance_id":"inst-9","cwd":"relative/dir","event":"location-shutdown","evidence":{"scope":"directory"}}"#.as_slice(),
            br#"{"v":2,"instance_id":"inst-9","event":"location-shutdown","evidence":{"scope":"directory"}}"#.as_slice(),
        ] {
            let err = parse_hook(Harness::OpenCode, "location-shutdown", bad, &HookEnv::default())
                .unwrap_err();
            assert_eq!(err.code, crate::ErrorCode::Usage);
        }

        // Parentless subagent start with `is_subagent: true` + `source: "startup"` stays Subagent.
        let Parsed::Event(sub_ev) = parse_hook(
            Harness::Borg1,
            "session-start",
            br#"{
                "v": 2,
                "session": "sub-orphan",
                "instance_id": "inst-1",
                "event": "session-start",
                "evidence": { "is_subagent": true, "source": "startup" }
            }"#,
            &HookEnv::default(),
        )
        .unwrap() else {
            panic!("expected subagent start");
        };
        assert_eq!(
            sub_ev.kind,
            EventKind::SessionStart {
                source: StartSource::Subagent,
                forked_from: None,
                cleared_from: None,
                synthetic: false,
            }
        );

        // `pending: true` honors explicit `failed: false` (Muse background_running)
        // while still failing closed when `failed` is omitted (DeepSeek).
        let Parsed::Event(muse_bg) = parse_hook(
            Harness::Muse,
            "post-tool-use",
            br#"{
                "v": 2,
                "session": "m-1",
                "call_id": "call-bg",
                "event": "post-tool-use",
                "evidence": {
                    "kind": "shell",
                    "command": "git worktree add ../wt -b feat",
                    "pending": true,
                    "failed": false
                }
            }"#,
            &HookEnv::default(),
        )
        .unwrap() else {
            panic!("expected muse pending shell");
        };
        assert!(matches!(
            muse_bg.kind,
            EventKind::ToolUsed {
                tool: ToolUse::Shell {
                    failed: false,
                    exit_known: false,
                    pending: true,
                    ..
                }
            }
        ));

        let Parsed::Event(dsh_bg) = parse_hook(
            Harness::DeepSeekHarness,
            "tool-after",
            br#"{
                "v": 2,
                "session": "d-1",
                "call_id": "call-bg",
                "event": "tool-after",
                "evidence": {
                    "kind": "shell",
                    "command": "git branch feat",
                    "pending": true
                }
            }"#,
            &HookEnv::default(),
        )
        .unwrap() else {
            panic!("expected deepseek pending shell");
        };
        assert!(matches!(
            dsh_bg.kind,
            EventKind::ToolUsed {
                tool: ToolUse::Shell {
                    failed: true,
                    exit_known: false,
                    pending: true,
                    ..
                }
            }
        ));
    }

    #[test]
    fn r1_v2_malformed_is_subagent_fails_closed() {
        let err = parse_hook(
            Harness::Borg1,
            "session-start",
            br#"{
                "v": 2,
                "session": "s-1",
                "event": "session-start",
                "evidence": { "is_subagent": "true" }
            }"#,
            &HookEnv::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, crate::ErrorCode::Usage);
    }
}
