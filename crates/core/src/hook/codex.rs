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
        "mcp__codex_apps__github_update_pull_request" => match parse_mcp_pr_close_target(v, cwd) {
            Some(target) => Ok(EventKind::PreToolTargets {
                targets: vec![target],
            }),
            None => Err(IgnoreReason::UntrackedTool(name)),
        },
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
                exit_known: failed || exit.is_some(),
                pending: false,
                output,
            }))
        }
        "apply_patch" => {
            if failed {
                return Ok(Err(IgnoreReason::FailedFileWrite));
            }
            let mut added: Vec<String> = Vec::new();
            let mut deleted: Vec<String> = Vec::new();
            if let Some(patch) = patch_text(v) {
                for p in patch_headers(patch, "*** Add File:") {
                    if !added.iter().any(|x| x == p) {
                        added.push(p.to_owned());
                    }
                }
                for p in patch_headers(patch, "*** Delete File:") {
                    if !deleted.iter().any(|x| x == p) {
                        deleted.push(p.to_owned());
                    }
                }
            }
            if let Some(resp_str) = response.and_then(Value::as_str) {
                for p in parse_apply_patch_response_status(resp_str, "A ") {
                    if !added.iter().any(|x| x == p) {
                        added.push(p.to_owned());
                    }
                }
                for p in parse_apply_patch_response_status(resp_str, "D ") {
                    if !deleted.iter().any(|x| x == p) {
                        deleted.push(p.to_owned());
                    }
                }
            }
            let writes: Vec<WritePath> = added
                .into_iter()
                .map(|p| json::write_path(&p, cwd.as_deref()))
                .collect();
            let deletes: Vec<PreToolTarget> = deleted
                .into_iter()
                .filter_map(|raw| resolve_patch_path(&raw, cwd.as_deref()))
                .map(|path| PreToolTarget::PatchDelete {
                    path,
                    cwd: cwd.clone(),
                })
                .collect();
            match (writes.is_empty(), deletes.is_empty()) {
                (true, true) => Ok(Err(IgnoreReason::UntrackedTool(name))),
                (false, true) => Ok(Ok(ToolUse::FileWrites { writes })),
                (true, false) => Ok(Ok(ToolUse::CloseTargets {
                    targets: deletes,
                    output: response.and_then(Value::as_str).map(str::to_owned),
                })),
                (false, false) => Ok(Ok(ToolUse::Patch { writes, deletes })),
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
        "mcp__codex_apps__github_update_pull_request" => {
            if failed {
                return Ok(Err(IgnoreReason::UntrackedTool(name)));
            }
            let Some(target) = parse_mcp_pr_close_target(v, cwd) else {
                return Ok(Err(IgnoreReason::UntrackedTool(name)));
            };
            let output = response.map(|r| match r {
                Value::String(s) => s.clone(),
                _ => r.to_string(),
            });
            Ok(Ok(ToolUse::CloseTargets {
                targets: vec![target],
                output,
            }))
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

fn parse_mcp_pr_close_target(v: &Value, cwd: Option<PathBuf>) -> Option<PreToolTarget> {
    let is_close = str_at(v, "/tool_input/state").is_some_and(|s| s.eq_ignore_ascii_case("closed"));
    if !is_close {
        return None;
    }
    let full_name_pair = str_at(v, "/tool_input/repository_full_name")
        .or_else(|| str_at(v, "/tool_input/repository"))
        .and_then(|s| s.split_once('/'))
        .filter(|(o, r)| !o.is_empty() && !r.is_empty() && !r.contains('/'));
    let owner = str_at(v, "/tool_input/owner").or_else(|| full_name_pair.map(|(o, _)| o));
    let repo_name = str_at(v, "/tool_input/repo").or_else(|| full_name_pair.map(|(_, r)| r));
    let number = v
        .pointer("/tool_input/pr_number")
        .or_else(|| v.pointer("/tool_input/pull_number"))
        .or_else(|| v.pointer("/tool_input/pullNumber"))
        .or_else(|| v.pointer("/tool_input/number"))
        .and_then(|n| {
            n.as_u64().filter(|&num| num > 0).or_else(|| {
                n.as_str()
                    .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|&num| num > 0)
            })
        });
    // If an explicit `url` field is supplied and cannot be canonicalized,
    // preserve it as unresolved rather than falling back to bare `number` +
    // `origin` (MI06).
    let raw_url = v.pointer("/tool_input/url").filter(|u| !u.is_null());
    let parsed_url = match raw_url {
        Some(u) => {
            let s = u.as_str()?;
            Some(crate::types::canonical_pr_url_or_api(s).ok()?)
        }
        None => None,
    };
    let (url, repo) = match (parsed_url, owner, repo_name, number) {
        (Some(u), _, _, _) => (Some(u), None),
        (None, Some(o), Some(r), Some(n)) if !o.is_empty() && !r.is_empty() && n > 0 => {
            let slug = format!("{o}/{r}").to_ascii_lowercase();
            let built =
                crate::types::canonical_pr_url(&format!("https://github.com/{slug}/pull/{n}")).ok();
            (built, Some(slug))
        }
        (None, Some(o), Some(r), _) if !o.is_empty() && !r.is_empty() => {
            (None, Some(format!("{o}/{r}").to_ascii_lowercase()))
        }
        _ => (None, None),
    };
    if url.is_none() && number.is_none() {
        return None;
    }
    Some(PreToolTarget::McpPrClose {
        url,
        number,
        repo,
        cwd,
    })
}

fn parse_apply_patch_response_status<'a>(resp: &'a str, prefix: &str) -> Vec<&'a str> {
    let mut in_list = false;
    let mut out = Vec::new();
    for line in resp.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Success. Updated the following files:") {
            in_list = true;
            continue;
        }
        if in_list && let Some(path) = trimmed.strip_prefix(prefix) {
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
            "/pull_request/url",
            "/data/html_url",
            "/data/url",
            "/result/html_url",
            "/result/url",
        ] {
            if let Some(u) = str_at(val, ptr)
                && let Ok(canon) = crate::types::canonical_pr_url_or_api(u)
            {
                return Some(canon);
            }
        }
        // Fallback: owner + repo (or repository_full_name) + number from response or input.
        let number = val
            .get("number")
            .or_else(|| val.pointer("/pull_request/number"))
            .and_then(Value::as_u64);
        let full_pair = str_at(payload, "/tool_input/repository_full_name")
            .or_else(|| str_at(payload, "/tool_input/repository"))
            .and_then(|s| s.split_once('/'))
            .filter(|(o, r)| !o.is_empty() && !r.is_empty() && !r.contains('/'));
        let owner = str_at(payload, "/tool_input/owner").or_else(|| full_pair.map(|(o, _)| o));
        let repo = str_at(payload, "/tool_input/repo").or_else(|| full_pair.map(|(_, r)| r));
        if let Some(n) = number
            && n > 0
            && let (Some(o), Some(r)) = (owner, repo)
            && !o.is_empty()
            && !r.is_empty()
            && let Ok(canon) =
                crate::types::canonical_pr_url(&format!("https://github.com/{o}/{r}/pull/{n}"))
        {
            return Some(canon);
        }
    }
    // Plain-text fallback: scan for a canonical PR URL token in string response.
    if let Some(text) = response.and_then(Value::as_str) {
        for tok in
            text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ')' | '}'))
        {
            if let Ok(canon) = crate::types::canonical_pr_url(tok) {
                return Some(canon);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_pr_update_supports_real_codex_connector_and_legacy_schemas() {
        let real_payload = serde_json::json!({
            "session_id": "cx-1",
            "cwd": "/tmp",
            "tool_name": "mcp__codex_apps__github_update_pull_request",
            "tool_input": {
                "repository_full_name": "acme/ops-tools",
                "pr_number": 91,
                "state": "closed"
            },
            "tool_response": "{\"state\":\"closed\"}"
        });
        let post = parse("post-tool-use", real_payload.to_string().as_bytes()).unwrap();
        match post {
            Parsed::Event(ev) => match ev.kind {
                EventKind::ToolUsed {
                    tool: ToolUse::CloseTargets { targets, .. },
                } => {
                    assert_eq!(targets.len(), 1);
                    match &targets[0] {
                        PreToolTarget::McpPrClose {
                            url, number, repo, ..
                        } => {
                            assert_eq!(
                                url.as_deref(),
                                Some("https://github.com/acme/ops-tools/pull/91")
                            );
                            assert_eq!(*number, Some(91));
                            assert_eq!(repo.as_deref(), Some("acme/ops-tools"));
                        }
                        other => panic!("unexpected target: {other:?}"),
                    }
                }
                other => panic!("expected CloseTargets, got {other:?}"),
            },
            other => panic!("expected Parsed::Event, got {other:?}"),
        }

        let pre = parse("pre-tool", real_payload.to_string().as_bytes()).unwrap();
        assert!(matches!(
            pre,
            Parsed::Event(ref ev)
                if matches!(
                    &ev.kind,
                    EventKind::PreToolTargets { targets }
                        if matches!(
                            targets.as_slice(),
                            [PreToolTarget::McpPrClose { url: Some(u), .. }]
                                if u == "https://github.com/acme/ops-tools/pull/91"
                        )
                )
        ));

        // MI06: reject signed `"+42"` PR number strings.
        let signed = serde_json::json!({
            "session_id": "cx-1",
            "cwd": "/tmp",
            "tool_name": "mcp__codex_apps__github_update_pull_request",
            "tool_input": {
                "repository_full_name": "acme/ops-tools",
                "pr_number": "+42",
                "state": "closed"
            },
            "tool_response": "{}"
        });
        assert!(matches!(
            parse("pre-tool", signed.to_string().as_bytes()).unwrap(),
            Parsed::Ignored(_)
        ));

        // MI06: invalid explicit `url` stays unresolved instead of falling back
        // to bare `number` + `origin`.
        let bad_url_with_num = serde_json::json!({
            "session_id": "cx-1",
            "cwd": "/tmp",
            "tool_name": "mcp__codex_apps__github_update_pull_request",
            "tool_input": {
                "url": "https://not-a-valid-pr-url.example/oops",
                "pr_number": 91,
                "state": "closed"
            },
            "tool_response": "{}"
        });
        assert!(matches!(
            parse("pre-tool", bad_url_with_num.to_string().as_bytes()).unwrap(),
            Parsed::Ignored(_)
        ));
    }
}
