//! Codex adapter: **documented, not captured** (codex-cli 0.169.0; D15).
//!
//! Written from Codex's hooks documentation (`docs/research/codex.md`) and
//! tested against hand-built fixtures in
//! `tests/fixtures/hooks/codex/documented/`. Replace both once a capture
//! exists (P04-TS01 owner steps).
//!
//! - Same event names and the same Claude-shaped payload as Claude Code:
//!   `session_id` (the parent in subagent events), `transcript_path`
//!   (nullable), `cwd`, `source`, `reason` (always `other`), `agent_id`,
//!   `agent_type`.
//! - `Bash`: `tool_input.command`. The `tool_response` shape is not
//!   documented, so the output is taken from a string response or an
//!   object's `stdout` / `output`. The documentation does not say that
//!   `PostToolUse` fires only for a zero exit (OpenCode's equivalent does
//!   not, D10), so the command counts as failed unless the response gives
//!   `exit_code: 0`: a recognizer then registers nothing from Codex until a
//!   capture shows where the exit status is.
//! - `apply_patch` is ignored: one patch can add, change, and delete several
//!   files, and its response is undocumented, so no single file write can
//!   be reported without guessing.

use serde_json::Value;

use super::claude_code::parse_shaped;
use super::event::{IgnoreReason, Parsed, ToolUse};
use super::json::{path_at, str_at};
use crate::error::BrotError;
use crate::model::Harness;

/// Parse one Codex payload.
///
/// # Errors
/// `BROT201` for invalid JSON or a missing required field.
pub fn parse(event: &str, payload: &[u8]) -> Result<Parsed, BrotError> {
    parse_shaped(Harness::Codex, event, payload, tool)
}

fn tool(v: &Value, failed: bool) -> Result<Result<ToolUse, IgnoreReason>, BrotError> {
    let name = match super::json::tool_name(v, "/tool_name") {
        Ok(n) => n,
        Err(reason) => return Ok(Err(reason)),
    };
    if name != "Bash" {
        return Ok(Err(IgnoreReason::UntrackedTool(name)));
    }
    let command = match super::json::command(v, "/tool_input/command") {
        Ok(c) => c,
        Err(reason) => return Ok(Err(reason)),
    };
    let response = v.get("tool_response");
    let output = match response {
        Some(Value::String(s)) => Some(s.clone()),
        Some(r) => str_at(r, "/stdout")
            .or_else(|| str_at(r, "/output"))
            .map(str::to_owned),
        None => None,
    };
    let exit = response
        .and_then(|r| r.get("exit_code"))
        .and_then(Value::as_i64);
    Ok(Ok(ToolUse::Shell {
        command,
        cwd: path_at(v, "/cwd"),
        failed: failed || exit != Some(0),
        output,
    }))
}
