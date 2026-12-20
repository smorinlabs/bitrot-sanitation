//! Small readers over a payload's JSON, shared by the adapters.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::event::{IgnoreReason, WritePath};
use super::{MAX_ID, MAX_NAME, MAX_PAYLOAD, bounded};
use crate::error::{BrotError, ErrorCode};
use crate::model::StartSource;

pub(super) fn bad(message: impl Into<String>) -> BrotError {
    BrotError::new(ErrorCode::Usage, message)
}

/// Decode the payload: at most [`MAX_PAYLOAD`] bytes of one JSON object.
pub(super) fn object(payload: &[u8]) -> Result<Value, BrotError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(bad(format!(
            "payload larger than {MAX_PAYLOAD} bytes; not read"
        )));
    }
    let v: Value = serde_json::from_slice(payload)
        // The parser's message can quote payload text; it is not kept (H1).
        .map_err(|_| bad("payload is not valid JSON"))?;
    if v.is_object() {
        Ok(v)
    } else {
        Err(bad("payload is not a JSON object"))
    }
}

/// A non-empty string at `path` (a JSON pointer).
pub(super) fn str_at<'v>(v: &'v Value, path: &str) -> Option<&'v str> {
    v.pointer(path)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

/// A required non-empty string.
pub(super) fn required<'v>(v: &'v Value, path: &str) -> Result<&'v str, BrotError> {
    str_at(v, path).ok_or_else(|| bad(format!("payload has no {}", field(path))))
}

/// An absolute path at `path`; a relative one counts as absent (E4): it
/// would be resolved against the hook process's own directory.
pub(super) fn path_at(v: &Value, path: &str) -> Option<PathBuf> {
    str_at(v, path)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// Whether `id` is usable as a session or subagent ID: at most
/// [`MAX_ID`] bytes and no control character (E4).
pub(super) fn valid_id(id: &str) -> bool {
    id.len() <= MAX_ID && !id.chars().any(char::is_control)
}

fn checked(id: &str, path: &str) -> Result<String, BrotError> {
    if valid_id(id) {
        Ok(id.to_owned())
    } else {
        Err(bad(format!(
            "payload {} is longer than {MAX_ID} bytes or holds a control character",
            field(path)
        )))
    }
}

/// A required session or subagent ID, checked whole: never cut, since a
/// cut ID would name another session.
pub(super) fn required_id(v: &Value, path: &str) -> Result<String, BrotError> {
    checked(required(v, path)?, path)
}

/// An optional session or subagent ID, checked whole.
pub(super) fn opt_id(v: &Value, path: &str) -> Result<Option<String>, BrotError> {
    str_at(v, path).map(|id| checked(id, path)).transpose()
}

/// An optional tool-call identifier for exact-once hook delivery deduplication.
/// Unlike session IDs, an unusable or overlong value is dropped (`None`) rather
/// than failing the event, so unexpected harness call-ID formats degrade safely.
pub(super) fn opt_call_id(v: &Value, path: &str) -> Option<String> {
    str_at(v, path).filter(|id| valid_id(id)).map(str::to_owned)
}

/// A JSON pointer from this crate's code (`/tool_input/command`) as a
/// field name for a message (`tool_input.command`): fixed text, no slash.
fn field(path: &str) -> String {
    path.trim_start_matches('/').replace('/', ".")
}

/// Whether the payload's `hook_event_name`, when it has one, names `event`
/// exactly (`PostToolUse` for `post-tool-use`; E5): for Claude Code and
/// Muse, whose payloads were captured.
pub(super) fn check_event_name(v: &Value, event: &str) -> Result<(), BrotError> {
    check_event_name_field(v, "hook_event_name", event)
}

/// Whether the payload's `hookEventName` (camelCase, Antigravity), when it has
/// one, names `event` exactly (`PostToolUse` for `post-tool-use`).
pub(super) fn check_camel_event_name(v: &Value, event: &str) -> Result<(), BrotError> {
    check_event_name_field(v, "hookEventName", event)
}

/// The kebab-case hook event name expected in payloads for CLI `event`
/// (`PreToolUse` -> `pre-tool-use` for CLI `pre-tool`).
fn expected_event_name(event: &str) -> &str {
    match event {
        "pre-tool" => "pre-tool-use",
        other => other,
    }
}

fn check_event_name_field(v: &Value, key: &str, event: &str) -> Result<(), BrotError> {
    let want = expected_event_name(event);
    match v.get(key).and_then(Value::as_str) {
        Some(name) if kebab(name) != want => Err(bad(
            // Which field disagreed, never what it held (H1).
            format!("payload {key} does not match the event"),
        )),
        _ => Ok(()),
    }
}

/// Whether the payload's `hook_event_name`, when it has one, names `event`
/// ignoring case and separators (`session_start`, `SESSION-START`): for
/// Codex, documented but not captured (H5).
pub(super) fn event_name_matches_leniently(v: &Value, event: &str) -> bool {
    let fold = |s: &str| -> String {
        s.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect()
    };
    let want = expected_event_name(event);
    v.get("hook_event_name")
        .and_then(Value::as_str)
        .is_none_or(|name| {
            let folded = fold(name);
            folded == fold(want) || folded == fold(event)
        })
}

fn kebab(name: &str) -> String {
    let mut kebab = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                kebab.push('-');
            }
            kebab.push(c.to_ascii_lowercase());
        } else {
            kebab.push(c);
        }
    }
    kebab
}

/// A shell command line: a string at `path`. Anything else (absent, an
/// argument array) is not a command the recognizers can read (E7).
pub(super) fn command(v: &Value, path: &str) -> Result<String, IgnoreReason> {
    str_at(v, path)
        .map(str::to_owned)
        .ok_or(IgnoreReason::UnreadableCommand)
}

/// The tool name, or ignored when the payload has none (E7).
pub(super) fn tool_name(v: &Value, path: &str) -> Result<String, IgnoreReason> {
    str_at(v, path)
        .map(|n| bounded(n, MAX_NAME))
        .ok_or(IgnoreReason::NoToolName)
}

/// A harness `source` value; anything unrecognized is `unknown`.
pub(super) fn start_source(value: Option<&str>) -> StartSource {
    match value {
        Some("startup") => StartSource::Startup,
        Some("resume") => StartSource::Resume,
        Some("clear") => StartSource::Clear,
        Some("compact") => StartSource::Compact,
        Some("fork") => StartSource::Fork,
        _ => StartSource::Unknown,
    }
}

/// An end reason, bounded; `unknown` when absent.
pub(super) fn reason(value: Option<&str>) -> String {
    bounded(value.unwrap_or("unknown"), MAX_NAME)
}

/// A written path: absolute as given, relative joined to an absolute
/// `base`, else relative with its base unknown.
pub(super) fn write_path(path: &str, base: Option<&Path>) -> WritePath {
    let p = PathBuf::from(path);
    if p.is_absolute() {
        WritePath::Absolute(p)
    } else if let Some(base) = base.filter(|b| b.is_absolute()) {
        WritePath::Absolute(base.join(p))
    } else {
        WritePath::Relative(p)
    }
}

/// A value that may be a JSON-encoded string (Muse, D4): decoded if so.
pub(super) fn decoded(v: Option<&Value>) -> Option<Value> {
    match v? {
        Value::String(s) => serde_json::from_str(s).ok(),
        other => Some(other.clone()),
    }
}
