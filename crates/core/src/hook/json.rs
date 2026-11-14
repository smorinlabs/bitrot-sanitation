//! Small readers over a payload's JSON, shared by the adapters.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::event::WritePath;
use super::{MAX_NAME, MAX_PAYLOAD, bounded};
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
        .map_err(|e| bad(format!("payload is not valid JSON: {e}")))?;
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
    str_at(v, path).ok_or_else(|| bad(format!("payload has no {path}")))
}

pub(super) fn path_at(v: &Value, path: &str) -> Option<PathBuf> {
    str_at(v, path).map(PathBuf::from)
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
