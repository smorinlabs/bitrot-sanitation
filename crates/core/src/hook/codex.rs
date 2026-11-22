//! Codex adapter, from a capture (codex-cli 0.169.0, 2026-11-18; P04-TS01).
//!
//! Fixtures: `tests/fixtures/hooks/codex/` (captured) and
//! `tests/fixtures/hooks/codex/documented/` (hand-written from the docs for
//! the events the capture did not reach: subagents, compaction,
//! `apply_patch`).
//!
//! - Same event names and the same Claude-shaped payload as Claude Code:
//!   `session_id` (the parent in subagent events), `transcript_path`
//!   (null in the capture), `cwd` (the directory from before the command),
//!   `source`, `reason` (`other`), `agent_id`, `agent_type`.
//! - `Bash`: `tool_input.command`; `tool_response` is the command's output
//!   as a plain string, with no exit status. A failing command (`false`)
//!   arrives as an ordinary `PostToolUse` and no `PostToolUseFailure`
//!   fires, so a Codex command counts as succeeded unless the response
//!   gives a non-zero `exit_code` (owner decision, option A). A failed
//!   command can therefore register an object; it shows as needing
//!   validation, as with Claude Code's masked failures.
//! - `apply_patch` is ignored: one patch can add, change, and delete several
//!   files, and its response is undocumented, so no single file write can
//!   be reported without guessing. In the capture, file writes went through
//!   `Bash`.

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
        failed: failed || exit.is_some_and(|e| e != 0),
        output,
    }))
}
