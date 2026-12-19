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

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::claude_code::parse_shaped_with_pre;
use super::event::{EventKind, IgnoreReason, Parsed, PreToolTarget, ToolUse, WritePath};
use super::json::{self, path_at, str_at};
use crate::error::BrotError;
use crate::model::Harness;

/// Parse one Codex payload.
///
/// # Errors
/// `BROT201` for invalid JSON or a missing required field.
pub fn parse(event: &str, payload: &[u8]) -> Result<Parsed, BrotError> {
    parse_shaped_with_pre(Harness::Codex, event, payload, pre_tool_codex, tool)
}

fn pre_tool_codex(v: &Value) -> Result<EventKind, IgnoreReason> {
    let name = json::tool_name(v, "/tool_name")?;
    let cwd = path_at(v, "/cwd");
    match name.as_str() {
        "Bash" => {
            let command = json::command(v, "/tool_input/command")?;
            Ok(EventKind::PreToolUse { command, cwd })
        }
        "apply_patch" => {
            let patch = patch_text(v).ok_or_else(|| IgnoreReason::UntrackedTool(name.clone()))?;
            let targets: Vec<PreToolTarget> = patch_headers(patch, "*** Delete File:")
                .into_iter()
                .filter_map(|raw| resolve_patch_path(raw, cwd.as_deref()))
                .map(|path| PreToolTarget::PatchDelete {
                    path,
                    cwd: cwd.clone(),
                })
                .collect();
            if targets.is_empty() {
                Err(IgnoreReason::UntrackedTool(name))
            } else {
                Ok(EventKind::PreToolTargets { targets })
            }
        }
        "mcp__codex_apps__github_update_pull_request" => {
            let is_close =
                str_at(v, "/tool_input/state").is_some_and(|s| s.eq_ignore_ascii_case("closed"));
            if !is_close {
                return Err(IgnoreReason::UntrackedTool(name));
            }
            let owner = str_at(v, "/tool_input/owner");
            let repo_name = str_at(v, "/tool_input/repo");
            let number = v
                .pointer("/tool_input/pull_number")
                .or_else(|| v.pointer("/tool_input/pullNumber"))
                .or_else(|| v.pointer("/tool_input/number"))
                .and_then(|n| {
                    n.as_u64()
                        .or_else(|| n.as_str().and_then(|s| s.parse::<u64>().ok()))
                });
            let (url, repo) = match (
                str_at(v, "/tool_input/url").and_then(|u| crate::types::canonical_pr_url(u).ok()),
                owner,
                repo_name,
                number,
            ) {
                (Some(u), _, _, _) => (Some(u), None),
                (None, Some(o), Some(r), Some(n)) if !o.is_empty() && !r.is_empty() && n > 0 => {
                    let slug = format!("{o}/{r}").to_ascii_lowercase();
                    (
                        Some(format!("https://github.com/{slug}/pull/{n}")),
                        Some(slug),
                    )
                }
                (None, Some(o), Some(r), _) if !o.is_empty() && !r.is_empty() => {
                    (None, Some(format!("{o}/{r}").to_ascii_lowercase()))
                }
                _ => (None, None),
            };
            if url.is_none() && number.is_none() {
                return Err(IgnoreReason::UntrackedTool(name));
            }
            Ok(EventKind::PreToolTargets {
                targets: vec![PreToolTarget::McpPrClose {
                    url,
                    number,
                    repo,
                    cwd,
                }],
            })
        }
        _ => Err(IgnoreReason::UntrackedTool(name)),
    }
}

fn tool(v: &Value, failed: bool) -> Result<Result<ToolUse, IgnoreReason>, BrotError> {
    let name = match json::tool_name(v, "/tool_name") {
        Ok(n) => n,
        Err(reason) => return Ok(Err(reason)),
    };
    let cwd = path_at(v, "/cwd");
    let response = v.get("tool_response");
    match name.as_str() {
        "Bash" => {
            let command = match json::command(v, "/tool_input/command") {
                Ok(c) => c,
                Err(reason) => return Ok(Err(reason)),
            };
            let output = match response {
                Some(Value::String(s)) => Some(s.clone()),
                Some(r) => str_at(r, "/stdout")
                    .or_else(|| str_at(r, "/output"))
                    .map(str::to_owned),
                None => None,
            };
            let exit = response
                .and_then(|r| r.get("exit_code"))
                .and_then(Value::as_i64)
                .or_else(|| output.as_deref().and_then(parse_plain_exit_code));
            Ok(Ok(ToolUse::Shell {
                command,
                cwd,
                failed: failed || exit.is_some_and(|e| e != 0),
                output,
            }))
        }
        "apply_patch" => {
            if failed {
                return Ok(Err(IgnoreReason::FailedFileWrite));
            }
            let mut added: Vec<String> = Vec::new();
            if let Some(patch) = patch_text(v) {
                for p in patch_headers(patch, "*** Add File:") {
                    if !added.iter().any(|x| x == p) {
                        added.push(p.to_owned());
                    }
                }
            }
            if let Some(resp_str) = response.and_then(Value::as_str) {
                for p in parse_apply_patch_response_added(resp_str) {
                    if !added.iter().any(|x| x == p) {
                        added.push(p.to_owned());
                    }
                }
            }
            let writes: Vec<WritePath> = added
                .into_iter()
                .map(|p| json::write_path(&p, cwd.as_deref()))
                .collect();
            if writes.is_empty() {
                Ok(Err(IgnoreReason::UntrackedTool(name)))
            } else {
                Ok(Ok(ToolUse::FileWrites { writes }))
            }
        }
        "mcp__codex_apps__github_create_pull_request" => {
            if failed {
                return Ok(Err(IgnoreReason::UntrackedTool(name)));
            }
            if let Some(url) = extract_mcp_pr_url(response, v) {
                Ok(Ok(ToolUse::PrCreated { url, cwd }))
            } else {
                Ok(Err(IgnoreReason::UntrackedTool(name)))
            }
        }
        _ => Ok(Err(IgnoreReason::UntrackedTool(name))),
    }
}

/// Parse `"Process exited with code <N>"` lines emitted in Codex plain-string
/// `tool_response` payloads.
fn parse_plain_exit_code(output: &str) -> Option<i64> {
    for line in output.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Process exited with code ") {
            let num_str = rest.split_whitespace().next()?;
            if let Ok(code) = num_str.parse::<i64>() {
                return Some(code);
            }
        }
    }
    None
}

fn patch_text(v: &Value) -> Option<&str> {
    str_at(v, "/tool_input/command")
        .or_else(|| str_at(v, "/tool_input/patch"))
        .or_else(|| str_at(v, "/tool_input/input"))
        .or_else(|| v.get("tool_input").and_then(Value::as_str))
}

fn patch_headers<'a>(patch: &'a str, prefix: &str) -> Vec<&'a str> {
    patch
        .lines()
        .filter_map(|l| l.trim().strip_prefix(prefix))
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect()
}

fn parse_apply_patch_response_added(resp: &str) -> Vec<&str> {
    let mut in_list = false;
    let mut out = Vec::new();
    for line in resp.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Success. Updated the following files:") {
            in_list = true;
            continue;
        }
        if in_list && let Some(path) = trimmed.strip_prefix("A ") {
            let p = path.trim();
            if !p.is_empty() {
                out.push(p);
            }
        }
    }
    out
}

fn resolve_patch_path(raw: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    let p = Path::new(raw);
    if p.is_absolute() {
        Some(p.to_path_buf())
    } else {
        cwd.map(|d| d.join(p))
    }
}

fn extract_mcp_pr_url(response: Option<&Value>, payload: &Value) -> Option<String> {
    let decoded = json::decoded(response);
    let obj = decoded.as_ref().or(response);
    if let Some(val) = obj {
        for ptr in [
            "/html_url",
            "/url",
            "/pull_request/html_url",
            "/data/html_url",
            "/result/html_url",
        ] {
            if let Some(u) = str_at(val, ptr)
                && crate::types::canonical_pr_url(u).is_ok()
            {
                return Some(u.to_owned());
            }
        }
        // Fallback: owner + repo + number from response or input.
        let number = val
            .get("number")
            .or_else(|| val.pointer("/pull_request/number"))
            .and_then(Value::as_u64);
        if let Some(n) = number
            && n > 0
            && let (Some(o), Some(r)) = (
                str_at(payload, "/tool_input/owner"),
                str_at(payload, "/tool_input/repo"),
            )
            && !o.is_empty()
            && !r.is_empty()
        {
            return Some(format!(
                "https://github.com/{}/{}/pull/{n}",
                o.to_ascii_lowercase(),
                r.to_ascii_lowercase()
            ));
        }
    }
    // Plain-text fallback: scan for a canonical PR URL token in string response.
    if let Some(text) = response.and_then(Value::as_str) {
        for tok in
            text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ')' | '}'))
        {
            if crate::types::canonical_pr_url(tok).is_ok() {
                return Some(tok.to_owned());
            }
        }
    }
    None
}
