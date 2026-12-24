//! `brot hook <harness> <event>` (design §10; FR-HOOK-1, 8, 10).
//!
//! - [`event`]: the harness-neutral model every adapter produces.
//! - [`antigravity`], [`borg1`], [`claude_code`], [`codex`],
//!   [`deepseek_harness`], [`muse`], [`opencode`], [`pi`]: one pure adapter per
//!   harness, from (event name, payload bytes, [`HookEnv`]) to [`Parsed`]. They
//!   do no I/O.
//! - [`output`]: what the hook prints on stdout, per harness.
//! - [`dispatch`]: the [`dispatch::HookDispatcher`] extension point and
//!   [`dispatch::handle`], which records every event in `hook_events`.
//!
//! The process boundary (stdin cap, `hook.log`, opening the store, panics,
//! the exit status) is the facade's (`src/hook.rs`).

pub mod antigravity;
pub mod borg1;
pub mod claude_code;
pub mod codex;
pub mod contract;
pub mod deepseek_harness;
pub mod dispatch;
pub mod event;
mod json;
pub mod muse;
pub mod opencode;
pub mod output;
pub mod pi;
pub mod v2;

pub use event::{
    EventKind, FileChange, HookEvent, IgnoreReason, Ignored, Parsed, PreToolTarget, ToolUse,
    WritePath,
};

use crate::error::BrotError;
use crate::harness_spec::find_spec;
use crate::model::Harness;

/// The most payload bytes a hook reads (design §10.1: 1 MiB).
pub const MAX_PAYLOAD: usize = 1024 * 1024;

/// The longest event name or end reason stored (`hook_events.event`).
pub const MAX_NAME: usize = 64;

/// The longest session or subagent ID accepted from a payload. A longer
/// one, or one holding a control character, is an `error` result (E4).
pub const MAX_ID: usize = 256;

/// Whether the adapter for `harness` handles `event`, and so reads the
/// payload. The facade does not read stdin for any other event (E1).
#[must_use]
pub fn reads_payload(harness: Harness, event: &str) -> bool {
    find_spec(harness).is_some_and(|spec| spec.hook_events.contains(&event))
}

/// The small view of the hook process's environment an adapter may read.
/// Inside `brot hook` the payload's session ID is authoritative (§10.2);
/// the one exception is Muse's parent session, which only the environment
/// carries (D2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookEnv {
    /// `MUSE_SESSION_ID`: the root Muse session, also inside a subagent.
    pub muse_session_id: Option<String>,
}

/// Parse one payload with the adapter for `harness`.
///
/// Supports both the versioned `"v": 2` structured JSON envelope ([`v2`]) and
/// legacy `v1` (omitted `"v"` or `"v": 1`) harness payloads. Events not handled
/// by `harness` are ignored unread (`IgnoreReason::UnknownEvent`).
///
/// # Errors
/// `BROT201` for a payload the adapter cannot read: invalid JSON, an
/// unsupported `"v"` envelope version, a missing session ID, or a missing field
/// the event needs; also for `other`, which has no adapter.
pub fn parse(
    harness: Harness,
    event: &str,
    payload: &[u8],
    env: &HookEnv,
) -> Result<Parsed, BrotError> {
    if harness == Harness::Other {
        return Err(json::bad("the harness 'other' has no hook adapter"));
    }
    if !reads_payload(harness, event) {
        return Ok(Ignored::parsed(IgnoreReason::UnknownEvent));
    }
    let obj = json::object(payload)?;
    match obj.get("v") {
        Some(v) if !v.is_null() => match v.as_u64() {
            Some(v2::ENVELOPE_V2) => return v2::parse(harness, event, &obj, env),
            Some(v2::ENVELOPE_V1) => {}
            _ => return Err(json::bad("unsupported hook envelope version")),
        },
        _ => {}
    }
    match harness {
        Harness::ClaudeCode => claude_code::parse(event, payload),
        Harness::Codex => codex::parse(event, payload),
        Harness::Muse => muse::parse(event, payload, env),
        Harness::OpenCode => opencode::parse(event, payload),
        Harness::Antigravity => antigravity::parse(event, payload),
        Harness::Borg1 => borg1::parse(event, payload),
        Harness::Pi => pi::parse(event, payload),
        Harness::DeepSeekHarness => deepseek_harness::parse(event, payload),
        Harness::Other => Err(json::bad("the harness 'other' has no hook adapter")),
    }
}

/// `s` cut to at most `max` bytes on a character boundary.
#[must_use]
pub fn bounded(s: &str, max: usize) -> String {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}
