//! Pure, lossless JSON validation and exact-ownership hook reconciliation for
//! Claude Code (`settings.json`), Codex (`hooks.json`), and Antigravity
//! (`hooks.json`).
//!
//! Guarantees:
//! - Rejects duplicate JSON keys and lossy >64-bit integer literals (`M6`).
//! - Rejects malformed event-group shapes that `src/harness_config.rs` rejects (`M6`).
//! - Enforces the 1 MiB reader bound on serialized output (`M6`).
//! - Separates broad `brot` hook detection from exact owned-handler matching (`H2`).
//! - Preserves Antigravity `enabled`, unknown fields, and sibling handlers (`H3`).

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use bitrot_sanitation_core::harness_config::{CommandMatch, argv_match, command_match};
use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::skill::catalog::{
    ANTIGRAVITY_HOOKS_JSON, CLAUDE_HOOKS_JSON, CODEX_HOOKS_JSON,
};

/// Maximum file size `brot` will read or write for a hook settings file (1 MiB).
pub const MAX_SETTINGS_BYTES: usize = 1024 * 1024;

/// Classification of a direct JSON hooks file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonHookState {
    /// File does not exist or has no `brot` hooks.
    Missing,
    /// Every canonical `brot` hook is present with exact owned handlers and no
    /// unowned/stale `brot` entries exist.
    Current,
    /// Only exact owned `brot` handlers are present, but events/commands are
    /// outdated or incomplete (safe to update automatically).
    Outdated,
    /// Contains unmanaged/hand-edited `brot` hook entries (or a foreign
    /// `"brot"` group on Antigravity) that must not be silently overwritten or
    /// erased.
    Conflict(&'static str),
    /// Malformed JSON, duplicate keys, lossy large integer, or invalid hook
    /// schema.
    Invalid(&'static str),
}

/// Outcome of computing a hook merge or removal on a JSON settings file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsonPatchResult {
    /// Nothing needed to change.
    Unchanged,
    /// Write `content` to the file.
    Write(String),
    /// Remove the file (only when removing owned entries emptied the entire
    /// dedicated hooks file).
    RemoveFile,
    /// Unmanaged/hand-edited entries or foreign group conflict.
    Conflict(&'static str),
    /// Invalid/lossy JSON or output exceeds 1 MiB bound.
    Invalid(&'static str),
}

fn canonical_template(harness: Harness) -> Option<&'static str> {
    match harness {
        Harness::ClaudeCode => Some(CLAUDE_HOOKS_JSON),
        Harness::Codex => Some(CODEX_HOOKS_JSON),
        Harness::Antigravity => Some(ANTIGRAVITY_HOOKS_JSON),
        _ => None,
    }
}

/// Exact canonical command strings managed by `brot skill install` for each
/// `(harness, event)`. Only handlers matching one of these exact objects
/// (`{"type": "command", "command": <exact>}` with no extra keys) are owned for
/// automatic update/removal (`H2`).
fn canonical_event_command(harness: Harness, event: &str) -> Option<&'static str> {
    match (harness, event) {
        (Harness::ClaudeCode, "SessionStart") => {
            Some("if command -v brot >/dev/null 2>&1; then brot hook claude-code session-start; fi")
        }
        (Harness::ClaudeCode, "SessionEnd") => {
            Some("if command -v brot >/dev/null 2>&1; then brot hook claude-code session-end; fi")
        }
        (Harness::ClaudeCode, "PreToolUse") => {
            Some("if command -v brot >/dev/null 2>&1; then brot hook claude-code pre-tool; fi")
        }
        (Harness::ClaudeCode, "PostToolUse") => {
            Some("if command -v brot >/dev/null 2>&1; then brot hook claude-code post-tool-use; fi")
        }
        (Harness::ClaudeCode, "PostToolUseFailure") => Some(
            "if command -v brot >/dev/null 2>&1; then brot hook claude-code post-tool-use-failure; fi",
        ),
        (Harness::ClaudeCode, "SubagentStart") => Some(
            "if command -v brot >/dev/null 2>&1; then brot hook claude-code subagent-start; fi",
        ),
        (Harness::ClaudeCode, "SubagentStop") => {
            Some("if command -v brot >/dev/null 2>&1; then brot hook claude-code subagent-stop; fi")
        }
        (Harness::ClaudeCode, "PostCompact") => {
            Some("if command -v brot >/dev/null 2>&1; then brot hook claude-code post-compact; fi")
        }
        (Harness::Codex, "SessionStart") => {
            Some("if command -v brot >/dev/null 2>&1; then brot hook codex session-start; fi")
        }
        (Harness::Codex, "SessionEnd") => {
            Some("if command -v brot >/dev/null 2>&1; then brot hook codex session-end; fi")
        }
        (Harness::Codex, "PreToolUse") => {
            Some("if command -v brot >/dev/null 2>&1; then brot hook codex pre-tool; fi")
        }
        (Harness::Codex, "PostToolUse") => {
            Some("if command -v brot >/dev/null 2>&1; then brot hook codex post-tool-use; fi")
        }
        (Harness::Codex, "SubagentStart") => {
            Some("if command -v brot >/dev/null 2>&1; then brot hook codex subagent-start; fi")
        }
        (Harness::Codex, "SubagentStop") => {
            Some("if command -v brot >/dev/null 2>&1; then brot hook codex subagent-stop; fi")
        }
        (Harness::Codex, "PostCompact") => {
            Some("if command -v brot >/dev/null 2>&1; then brot hook codex post-compact; fi")
        }
        (Harness::Antigravity, "SessionStart") => Some(
            "if command -v brot >/dev/null 2>&1; then brot hook antigravity session-start; else printf '{}\\n'; fi",
        ),
        (Harness::Antigravity, "PreToolUse") => Some(
            "if command -v brot >/dev/null 2>&1; then brot hook antigravity pre-tool; else printf '{}\\n'; fi",
        ),
        (Harness::Antigravity, "PostToolUse") => Some(
            "if command -v brot >/dev/null 2>&1; then brot hook antigravity post-tool-use; else printf '{}\\n'; fi",
        ),
        (Harness::Antigravity, "Stop") => Some(
            "if command -v brot >/dev/null 2>&1; then brot hook antigravity stop; else printf '{}\\n'; fi",
        ),
        _ => None,
    }
}

/// Maximum allowed JSON nesting depth (`NEW-M2`).
const MAX_JSON_DEPTH: usize = 64;

/// Known canonical `matcher` values shipped by `brot` for each harness event
/// (`H2`, `H3`). Any other matcher (e.g. a user-edited `"Custom"`) is treated
/// as user-owned so neither install nor uninstall modifies or deletes it.
fn known_canonical_matchers(harness: Harness, event: &str) -> Option<&'static [&'static str]> {
    match (harness, event) {
        (Harness::ClaudeCode, "PreToolUse") => Some(&["Bash|ExitWorktree", "Bash"]),
        (Harness::ClaudeCode, "PostToolUse" | "PostToolUseFailure") => Some(&[
            "Bash|Write|EnterWorktree|ExitWorktree",
            "Bash|Write|EnterWorktree",
            "Bash|Write",
        ]),
        (Harness::Codex, "PreToolUse") => Some(&[
            "Bash|apply_patch|mcp__codex_apps__github_update_pull_request",
            "Bash",
        ]),
        (Harness::Codex, "PostToolUse") => Some(&[
            "Bash|apply_patch|mcp__codex_apps__github_create_pull_request|mcp__codex_apps__github_update_pull_request",
            "Bash|apply_patch|mcp__codex_apps__github_create_pull_request",
        ]),
        (Harness::Antigravity, "PreToolUse") => Some(&["run_command"]),
        (Harness::Antigravity, "PostToolUse") => Some(&["run_command|write_file|write_to_file"]),
        _ => None,
    }
}

/// Whether a hook wrapper group's `matcher` matches a known canonical brot
/// matcher (or has no `matcher` when the canonical event has none — `H2`, `H3`).
fn group_has_owned_matcher(group: &Map<String, Value>, harness: Harness, event: &str) -> bool {
    match (
        known_canonical_matchers(harness, event),
        group.get("matcher"),
    ) {
        (Some(allowed), Some(Value::String(m))) => allowed.contains(&m.as_str()),
        (None, None) => true,
        _ => false,
    }
}

/// Exact ownership check for one handler object (`H2`): must contain ONLY
/// `"type": "command"` and `"command": <exact canonical cmd>` for that event.
fn is_exact_owned_handler(handler: &Value, harness: Harness, event: &str) -> bool {
    let Some(expected_cmd) = canonical_event_command(harness, event) else {
        return false;
    };
    let Some(obj) = handler.as_object() else {
        return false;
    };
    obj.len() == 2
        && obj.get("type").and_then(Value::as_str) == Some("command")
        && obj.get("command").and_then(Value::as_str) == Some(expected_cmd)
}

/// Broad check for any handler that invokes `brot` (string command OR
/// argument-array command — `H2`, `H11`).
fn is_broad_brot_handler(handler: &Value, harness: Harness) -> bool {
    let Some(obj) = handler.as_object() else {
        return false;
    };
    if obj
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t != "command")
    {
        return false;
    }
    match obj.get("command") {
        Some(Value::String(cmd)) => !matches!(command_match(cmd, harness), CommandMatch::NoHook),
        Some(Value::Array(arr)) => {
            let argv: Option<Vec<&str>> = arr.iter().map(Value::as_str).collect();
            argv.is_some_and(|v| !matches!(argv_match(&v, harness), CommandMatch::NoHook))
        }
        _ => false,
    }
}

/// Parse a JSON object while rejecting duplicate object keys and integer
/// literals that lose precision through `serde_json::Value` (`M6`).
pub fn parse_lossless_json_object(text: &str) -> Result<Map<String, Value>, &'static str> {
    check_json_integrity(text)?;
    let v: Value = serde_json::from_str(text).map_err(|_| "file is not valid JSON")?;
    v.as_object()
        .cloned()
        .ok_or("file root must be a JSON object")
}

/// Lightweight RFC 8259 scanner verifying bounded nesting (`NEW-M2`), no
/// duplicate keys in any object, and no integer/float literal that loses
/// precision through `serde_json::Value` (`M6`).
fn check_json_integrity(text: &str) -> Result<(), &'static str> {
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    skip_ws(bytes, &mut pos);
    scan_value(bytes, &mut pos, 0)?;
    skip_ws(bytes, &mut pos);
    if pos != bytes.len() {
        return Err("file is not valid JSON");
    }
    Ok(())
}

fn skip_ws(b: &[u8], pos: &mut usize) {
    while *pos < b.len() && matches!(b[*pos], b' ' | b'\t' | b'\r' | b'\n') {
        *pos += 1;
    }
}

fn scan_value(b: &[u8], pos: &mut usize, depth: usize) -> Result<(), &'static str> {
    if depth > MAX_JSON_DEPTH {
        return Err("settings JSON exceeds maximum nesting depth; refusing to rewrite");
    }
    skip_ws(b, pos);
    let &ch = b.get(*pos).ok_or("file is not valid JSON")?;
    match ch {
        b'{' => scan_object(b, pos, depth + 1),
        b'[' => scan_array(b, pos, depth + 1),
        b'"' => {
            let _ = scan_string(b, pos)?;
            Ok(())
        }
        b't' => scan_literal(b, pos, b"true"),
        b'f' => scan_literal(b, pos, b"false"),
        b'n' => scan_literal(b, pos, b"null"),
        b'-' | b'0'..=b'9' => scan_number(b, pos),
        _ => Err("file is not valid JSON"),
    }
}

fn scan_object(b: &[u8], pos: &mut usize, depth: usize) -> Result<(), &'static str> {
    if depth > MAX_JSON_DEPTH {
        return Err("settings JSON exceeds maximum nesting depth; refusing to rewrite");
    }
    *pos += 1; // '{'
    skip_ws(b, pos);
    if b.get(*pos) == Some(&b'}') {
        *pos += 1;
        return Ok(());
    }
    let mut keys = BTreeSet::new();
    loop {
        skip_ws(b, pos);
        if b.get(*pos) != Some(&b'"') {
            return Err("file is not valid JSON");
        }
        let key = scan_string(b, pos)?;
        if !keys.insert(key) {
            return Err("settings JSON contains duplicate keys; refusing to rewrite");
        }
        skip_ws(b, pos);
        if b.get(*pos) != Some(&b':') {
            return Err("file is not valid JSON");
        }
        *pos += 1;
        scan_value(b, pos, depth)?;
        skip_ws(b, pos);
        match b.get(*pos) {
            Some(&b',') => *pos += 1,
            Some(&b'}') => {
                *pos += 1;
                return Ok(());
            }
            _ => return Err("file is not valid JSON"),
        }
    }
}

fn scan_array(b: &[u8], pos: &mut usize, depth: usize) -> Result<(), &'static str> {
    if depth > MAX_JSON_DEPTH {
        return Err("settings JSON exceeds maximum nesting depth; refusing to rewrite");
    }
    *pos += 1; // '['
    skip_ws(b, pos);
    if b.get(*pos) == Some(&b']') {
        *pos += 1;
        return Ok(());
    }
    loop {
        scan_value(b, pos, depth)?;
        skip_ws(b, pos);
        match b.get(*pos) {
            Some(&b',') => *pos += 1,
            Some(&b']') => {
                *pos += 1;
                return Ok(());
            }
            _ => return Err("file is not valid JSON"),
        }
    }
}

fn scan_string(b: &[u8], pos: &mut usize) -> Result<String, &'static str> {
    let start = *pos;
    *pos += 1; // '"'
    while *pos < b.len() {
        match b[*pos] {
            b'\\' => {
                *pos += 1;
                if *pos >= b.len() {
                    return Err("file is not valid JSON");
                }
                *pos += 1;
            }
            b'"' => {
                *pos += 1;
                let slice =
                    std::str::from_utf8(&b[start..*pos]).map_err(|_| "file is not valid JSON")?;
                return serde_json::from_str::<String>(slice).map_err(|_| "file is not valid JSON");
            }
            0x00..=0x1f => return Err("file is not valid JSON"),
            _ => *pos += 1,
        }
    }
    Err("file is not valid JSON")
}

fn scan_literal(b: &[u8], pos: &mut usize, lit: &[u8]) -> Result<(), &'static str> {
    if b.get(*pos..*pos + lit.len()) == Some(lit) {
        *pos += lit.len();
        Ok(())
    } else {
        Err("file is not valid JSON")
    }
}

fn scan_number(b: &[u8], pos: &mut usize) -> Result<(), &'static str> {
    let start = *pos;
    let negative = b.get(*pos) == Some(&b'-');
    if negative {
        *pos += 1;
    }
    let digits_start = *pos;
    while *pos < b.len() && b[*pos].is_ascii_digit() {
        *pos += 1;
    }
    if *pos == digits_start {
        return Err("file is not valid JSON");
    }
    let mut is_float = false;
    if b.get(*pos) == Some(&b'.') {
        is_float = true;
        *pos += 1;
        let frac = *pos;
        while *pos < b.len() && b[*pos].is_ascii_digit() {
            *pos += 1;
        }
        if *pos == frac {
            return Err("file is not valid JSON");
        }
    }
    if matches!(b.get(*pos), Some(b'e' | b'E')) {
        is_float = true;
        *pos += 1;
        if matches!(b.get(*pos), Some(b'+' | b'-')) {
            *pos += 1;
        }
        let exp = *pos;
        while *pos < b.len() && b[*pos].is_ascii_digit() {
            *pos += 1;
        }
        if *pos == exp {
            return Err("file is not valid JSON");
        }
    }
    let raw = std::str::from_utf8(&b[start..*pos]).map_err(|_| "file is not valid JSON")?;
    if !is_float {
        let fits = if negative {
            raw.parse::<i64>().is_ok()
        } else {
            raw.parse::<u64>().is_ok()
        };
        if !fits {
            return Err(
                "settings JSON contains an integer outside 64-bit precision; refusing lossy rewrite",
            );
        }
    } else {
        // M6 + NEW2-H2: verify exact decimal value preservation across TWO
        // serde_json parse + serialize passes using checked i128 math (no
        // overflow panic on extreme exponents like `0e-2147483648`; rejects
        // single-pass drift like `1e-23`, `1e-30`, `9007199254740993.0`,
        // `1e-999`, AND second-pass drift like `1.0e-23` -> `1e-23` ->
        // `1.0000000000000001e-23` or `10e-31` that would otherwise write a
        // file rejected on subsequent uninstall/re-install).
        let val1: Value = serde_json::from_str(raw)
            .map_err(|_| "settings JSON contains an out-of-range float; refusing lossy rewrite")?;
        let rendered1 = serde_json::to_string(&val1).map_err(
            |_| "settings JSON contains an unserializable float; refusing lossy rewrite",
        )?;
        let val2: Value = serde_json::from_str(&rendered1)
            .map_err(|_| "settings JSON float fails second-pass parse; refusing lossy rewrite")?;
        let rendered2 = serde_json::to_string(&val2)
            .map_err(|_| "settings JSON float fails second-pass encode; refusing lossy rewrite")?;
        let orig = canonical_decimal(raw)
            .ok_or("settings JSON contains an extreme exponent; refusing lossy rewrite")?;
        let rt1 = canonical_decimal(&rendered1)
            .ok_or("settings JSON float changed value on round-trip; refusing lossy rewrite")?;
        let rt2 = canonical_decimal(&rendered2).ok_or(
            "settings JSON float changed value on second round-trip; refusing lossy rewrite",
        )?;
        if orig != rt1 || orig != rt2 {
            return Err(
                "settings JSON contains a float that changes decimal value on round-trip; refusing lossy rewrite",
            );
        }
    }
    Ok(())
}

/// Canonical exact decimal representation `(negative, significant_digits, exp10)`
/// where `value = (-1)^negative * int(significant_digits) * 10^exp10` and zero
/// normalizes to `(negative, "", 0)` regardless of exponent (`M6`, `NEW2-H2`).
fn canonical_decimal(raw: &str) -> Option<(bool, String, i128)> {
    let (neg, unsigned) = match raw.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, raw),
    };
    let (mantissa, exp_part) = unsigned
        .split_once(['e', 'E'])
        .map_or((unsigned, None), |(m, e)| (m, Some(e)));
    let (int_part, frac_part) = mantissa
        .split_once('.')
        .map_or((mantissa, ""), |(i, f)| (i, f));

    let mut digits = String::with_capacity(int_part.len() + frac_part.len());
    digits.push_str(int_part);
    digits.push_str(frac_part);
    let trimmed_leading = digits.trim_start_matches('0');
    let sig = trimmed_leading.trim_end_matches('0');
    if sig.is_empty() {
        // Zero has exact value 0 (or -0) regardless of arbitrarily large exponent
        // (e.g. `0e-2147483648` does not overflow).
        return Some((neg, String::new(), 0));
    }

    let trailing_zeros = i128::try_from(trimmed_leading.len() - sig.len()).ok()?;
    let frac_len = i128::try_from(frac_part.len()).ok()?;
    let exp_val: i128 = match exp_part {
        Some(e) => e.parse::<i128>().ok()?,
        None => 0,
    };
    let norm_exp = exp_val.checked_sub(frac_len)?.checked_add(trailing_zeros)?;
    Some((neg, sig.to_owned(), norm_exp))
}

/// Validate Claude Code / Codex `"hooks"` schema matches `src/harness_config.rs`
/// (`M6`: reject `{"hooks":{"SessionStart":[{}]}}` cleanly before writing).
fn validate_settings_hooks_shape(hooks_obj: &Map<String, Value>) -> Result<(), &'static str> {
    for arr_val in hooks_obj.values() {
        let arr = arr_val
            .as_array()
            .ok_or("existing 'hooks' event entry is not a JSON array")?;
        for group in arr {
            let obj = group
                .as_object()
                .ok_or("existing hook group is not a JSON object")?;
            let handlers = obj
                .get("hooks")
                .and_then(Value::as_array)
                .ok_or("existing hook group is missing a 'hooks' array")?;
            for h in handlers {
                if !h.is_object() {
                    return Err("existing hook handler is not a JSON object");
                }
            }
        }
    }
    Ok(())
}

fn validate_antigravity_root_shape(root: &Map<String, Value>) -> Result<(), &'static str> {
    const GROUPED: [&str; 2] = ["PreToolUse", "PostToolUse"];
    const FLAT: [&str; 4] = ["SessionStart", "PreInvocation", "PostInvocation", "Stop"];
    for (name, group_val) in root {
        // NEW-M1: preserve top-level `"$schema": "..."` metadata matching `src/harness_config.rs`.
        if name == "$schema" {
            if !group_val.is_string() {
                return Err("Antigravity '$schema' field is not a string");
            }
            continue;
        }
        let Some(group) = group_val.as_object() else {
            return Err("existing Antigravity hook group is not a JSON object");
        };
        if let Some(enabled) = group.get("enabled")
            && !enabled.is_boolean()
        {
            return Err("Antigravity group 'enabled' field is not a boolean");
        }
        for event in FLAT {
            let Some(val) = group.get(event) else {
                continue;
            };
            let arr = val
                .as_array()
                .ok_or("existing Antigravity event entry is not a JSON array")?;
            for entry in arr {
                if !entry.is_object() {
                    return Err("existing Antigravity hook entry is not a JSON object");
                }
            }
        }
        for event in GROUPED {
            let Some(val) = group.get(event) else {
                continue;
            };
            let arr = val
                .as_array()
                .ok_or("existing Antigravity event entry is not a JSON array")?;
            // NEW-M1: match `src/harness_config.rs` nested group schema validation.
            for entry in arr {
                let Some(obj) = entry.as_object() else {
                    return Err("existing Antigravity hook entry is not a JSON object");
                };
                let handlers = obj
                    .get("hooks")
                    .and_then(Value::as_array)
                    .ok_or("existing Antigravity hook group is missing a 'hooks' array")?;
                for h in handlers {
                    if !h.is_object() {
                        return Err("existing Antigravity hook handler is not a JSON object");
                    }
                }
            }
        }
    }
    Ok(())
}

fn encode_bounded_json(root: &Map<String, Value>) -> Result<String, &'static str> {
    let mut out = serde_json::to_string_pretty(&Value::Object(root.clone()))
        .map_err(|_| "JSON encode failed")?;
    out.push('\n');
    if out.len() > MAX_SETTINGS_BYTES {
        return Err("merged settings JSON would exceed brot's 1 MiB read limit; refusing to write");
    }
    // M6: verify the emitted document also passes our strict reader integrity
    // checks so install can never write a file rejected by subsequent runs.
    check_json_integrity(&out)?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// Claude Code & Codex (`{"hooks": { "<Event>": [ { "matcher"?, "hooks": [...] } ] }}`)
// ---------------------------------------------------------------------------

/// Classify existing Claude Code or Codex direct hooks JSON.
#[must_use]
pub fn classify_settings_hooks(harness: Harness, text: &str) -> JsonHookState {
    let root = match parse_lossless_json_object(text) {
        Ok(r) => r,
        Err(e) => return JsonHookState::Invalid(e),
    };
    let Some(hooks_val) = root.get("hooks") else {
        return JsonHookState::Missing;
    };
    let Some(hooks_obj) = hooks_val.as_object() else {
        return JsonHookState::Invalid("existing 'hooks' key is not a JSON object");
    };
    if let Err(e) = validate_settings_hooks_shape(hooks_obj) {
        return JsonHookState::Invalid(e);
    }
    let Some(tpl_str) = canonical_template(harness) else {
        return JsonHookState::Invalid("unsupported harness");
    };
    let Ok(tpl_root) = parse_lossless_json_object(tpl_str) else {
        return JsonHookState::Invalid("invalid hook template");
    };
    let Some(tpl_hooks) = tpl_root.get("hooks").and_then(Value::as_object) else {
        return JsonHookState::Invalid("invalid hook template");
    };

    let mut any_owned = false;
    let mut any_unowned = false;
    let mut all_canonical_exact = true;

    for (event, arr_val) in hooks_obj {
        let Some(arr) = arr_val.as_array() else {
            continue;
        };
        let mut owned_groups = Vec::new();
        for group in arr {
            let Some(group_obj) = group.as_object() else {
                continue;
            };
            let Some(handlers) = group_obj.get("hooks").and_then(Value::as_array) else {
                continue;
            };
            let matcher_owned = group_has_owned_matcher(group_obj, harness, event);
            let mut group_has_owned = false;
            for h in handlers {
                if matcher_owned && is_exact_owned_handler(h, harness, event) {
                    any_owned = true;
                    group_has_owned = true;
                } else if is_broad_brot_handler(h, harness) {
                    any_unowned = true;
                }
            }
            if group_has_owned {
                owned_groups.push(group);
            }
        }
        if !owned_groups.is_empty() {
            match tpl_hooks.get(event).and_then(Value::as_array) {
                Some(expected)
                    if expected.len() == owned_groups.len()
                        && expected
                            .iter()
                            .zip(owned_groups.iter())
                            .all(|(e, a)| e == *a) => {}
                _ => all_canonical_exact = false,
            }
        }
    }

    if any_unowned {
        return JsonHookState::Conflict(
            "existing custom or hand-edited brot hook entry found; refusing to overwrite or erase",
        );
    }

    for (event, expected_val) in tpl_hooks {
        let Some(expected) = expected_val.as_array() else {
            continue;
        };
        let owned_groups: Vec<&Value> = hooks_obj
            .get(event)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter(|g| {
                        g.as_object().is_some_and(|obj| {
                            group_has_owned_matcher(obj, harness, event)
                                && obj
                                    .get("hooks")
                                    .and_then(Value::as_array)
                                    .is_some_and(|hs| {
                                        hs.iter().any(|h| is_exact_owned_handler(h, harness, event))
                                    })
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        if owned_groups.len() != expected.len()
            || !expected
                .iter()
                .zip(owned_groups.iter())
                .all(|(e, a)| e == *a)
        {
            all_canonical_exact = false;
        }
    }

    if !any_owned {
        JsonHookState::Missing
    } else if all_canonical_exact {
        JsonHookState::Current
    } else {
        JsonHookState::Outdated
    }
}

/// Merge canonical Claude Code or Codex hooks without touching unrelated keys,
/// unrelated handlers, pre-existing empty event arrays, or unmanaged `brot`
/// handlers (`H2`, `M6`).
#[must_use]
pub fn plan_settings_hook_merge(existing: Option<&str>, harness: Harness) -> JsonPatchResult {
    let mut root = match existing {
        Some(text) => match classify_settings_hooks(harness, text) {
            JsonHookState::Current => return JsonPatchResult::Unchanged,
            JsonHookState::Conflict(msg) => return JsonPatchResult::Conflict(msg),
            JsonHookState::Invalid(msg) => return JsonPatchResult::Invalid(msg),
            JsonHookState::Missing | JsonHookState::Outdated => {
                match parse_lossless_json_object(text) {
                    Ok(r) => r,
                    Err(e) => return JsonPatchResult::Invalid(e),
                }
            }
        },
        None => Map::new(),
    };

    let Some(tpl_str) = canonical_template(harness) else {
        return JsonPatchResult::Invalid("unsupported harness");
    };
    let Ok(tpl_root) = parse_lossless_json_object(tpl_str) else {
        return JsonPatchResult::Invalid("invalid hook template");
    };
    let Some(tpl_hooks) = tpl_root.get("hooks").and_then(Value::as_object) else {
        return JsonPatchResult::Invalid("invalid hook template");
    };

    let hooks_entry = root
        .entry("hooks".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(hooks_obj) = hooks_entry.as_object_mut() else {
        return JsonPatchResult::Invalid("existing 'hooks' key is not a JSON object");
    };

    let _ = strip_exact_owned_settings_hooks(hooks_obj, harness);

    for (event, expected_val) in tpl_hooks {
        let Some(expected_arr) = expected_val.as_array() else {
            continue;
        };
        let event_entry = hooks_obj
            .entry(event.clone())
            .or_insert_with(|| Value::Array(Vec::new()));
        let Some(event_arr) = event_entry.as_array_mut() else {
            return JsonPatchResult::Invalid("existing 'hooks' event entry is not a JSON array");
        };
        for item in expected_arr {
            event_arr.push(item.clone());
        }
    }

    match encode_bounded_json(&root) {
        Ok(rendered) => JsonPatchResult::Write(rendered),
        Err(msg) => JsonPatchResult::Invalid(msg),
    }
}

/// Remove only exact owned `brot` hook handlers from Claude Code or Codex JSON
/// (`H2`). Preserves all unrelated settings, handlers, and pre-existing empty
/// event arrays.
#[must_use]
pub fn plan_settings_hook_remove(existing: &str, harness: Harness) -> JsonPatchResult {
    let mut root = match parse_lossless_json_object(existing) {
        Ok(r) => r,
        Err(e) => return JsonPatchResult::Invalid(e),
    };
    let Some(hooks_val) = root.get_mut("hooks") else {
        return JsonPatchResult::Unchanged;
    };
    let Some(hooks_obj) = hooks_val.as_object_mut() else {
        return JsonPatchResult::Invalid("existing 'hooks' key is not a JSON object");
    };
    if let Err(e) = validate_settings_hooks_shape(hooks_obj) {
        return JsonPatchResult::Invalid(e);
    }

    let removed = strip_exact_owned_settings_hooks(hooks_obj, harness);
    if !removed {
        return JsonPatchResult::Unchanged;
    }
    if hooks_obj.is_empty() {
        root.remove("hooks");
    }
    if root.is_empty() && harness == Harness::Codex {
        return JsonPatchResult::RemoveFile;
    }
    match encode_bounded_json(&root) {
        Ok(rendered) => JsonPatchResult::Write(rendered),
        Err(msg) => JsonPatchResult::Invalid(msg),
    }
}

/// Strip ONLY exact owned `brot` handlers; drop a wrapper only if stripping an
/// owned handler emptied it and it has no unknown keys; drop an event array
/// only if stripping an owned handler emptied THAT event (`H2`).
fn strip_exact_owned_settings_hooks(hooks_obj: &mut Map<String, Value>, harness: Harness) -> bool {
    let mut removed_any = false;
    let mut emptied_events = Vec::new();
    for (event, arr_val) in hooks_obj.iter_mut() {
        let Some(arr) = arr_val.as_array_mut() else {
            continue;
        };
        let mut removed_in_event = false;
        let mut kept_groups = Vec::with_capacity(arr.len());
        for mut group in arr.drain(..) {
            if let Some(obj) = group.as_object_mut()
                && group_has_owned_matcher(obj, harness, event)
                && let Some(Value::Array(handlers)) = obj.get_mut("hooks")
            {
                let before = handlers.len();
                handlers.retain(|h| !is_exact_owned_handler(h, harness, event));
                let dropped_here = handlers.len() < before;
                let now_empty = handlers.is_empty();
                if dropped_here {
                    removed_any = true;
                    removed_in_event = true;
                }
                let only_standard_keys = obj.keys().all(|k| k == "hooks" || k == "matcher");
                if dropped_here && now_empty && only_standard_keys {
                    continue;
                }
            }
            kept_groups.push(group);
        }
        *arr = kept_groups;
        if removed_in_event && arr.is_empty() {
            emptied_events.push(event.clone());
        }
    }
    for ev in emptied_events {
        hooks_obj.remove(&ev);
    }
    removed_any
}

// ---------------------------------------------------------------------------
// Antigravity (`{"brot": { "enabled"?: bool, "SessionStart": [...], ... }}`)
// ---------------------------------------------------------------------------

fn antigravity_is_flat_event(event: &str) -> bool {
    matches!(
        event,
        "SessionStart" | "PreInvocation" | "PostInvocation" | "Stop"
    )
}

/// Inspect an Antigravity `hooks.json` group for exact owned vs unowned `brot`
/// handlers across all events (`H3`).
fn scan_antigravity_group(group: &Map<String, Value>) -> (bool, bool) {
    let mut any_owned = false;
    let mut any_unowned = false;
    for (event, val) in group {
        if event == "enabled" {
            continue;
        }
        let Some(arr) = val.as_array() else {
            continue;
        };
        if antigravity_is_flat_event(event) {
            for h in arr {
                if is_exact_owned_handler(h, Harness::Antigravity, event) {
                    any_owned = true;
                } else if is_broad_brot_handler(h, Harness::Antigravity) {
                    any_unowned = true;
                }
            }
        } else {
            for entry in arr {
                let Some(entry_obj) = entry.as_object() else {
                    continue;
                };
                let Some(handlers) = entry_obj.get("hooks").and_then(Value::as_array) else {
                    continue;
                };
                let matcher_owned = group_has_owned_matcher(entry_obj, Harness::Antigravity, event);
                for h in handlers {
                    if matcher_owned && is_exact_owned_handler(h, Harness::Antigravity, event) {
                        any_owned = true;
                    } else if is_broad_brot_handler(h, Harness::Antigravity) {
                        any_unowned = true;
                    }
                }
            }
        }
    }
    (any_owned, any_unowned)
}

/// Classify Antigravity `hooks.json` while inspecting sibling groups and
/// preserving `"enabled"` and custom handlers (`H3`).
#[must_use]
pub fn classify_antigravity_hooks(text: &str) -> JsonHookState {
    let root = match parse_lossless_json_object(text) {
        Ok(r) => r,
        Err(e) => return JsonHookState::Invalid(e),
    };
    if let Err(e) = validate_antigravity_root_shape(&root) {
        return JsonHookState::Invalid(e);
    }

    // Check sibling groups for any existing brot declarations (`H3`).
    for (name, val) in &root {
        if name == "brot" || name == "$schema" {
            continue;
        }
        if let Some(obj) = val.as_object() {
            let (owned, unowned) = scan_antigravity_group(obj);
            if owned || unowned {
                return JsonHookState::Conflict(
                    "a non-'brot' Antigravity hook group already declares brot hooks; refusing to duplicate",
                );
            }
        }
    }

    let Some(group_val) = root.get("brot") else {
        return JsonHookState::Missing;
    };
    let Some(group) = group_val.as_object() else {
        return JsonHookState::Invalid("Antigravity 'brot' hook group is not a JSON object");
    };
    let (any_owned, any_unowned) = scan_antigravity_group(group);
    if any_unowned {
        return JsonHookState::Conflict(
            "Antigravity 'brot' group has custom/hand-edited brot hooks; refusing to overwrite or erase",
        );
    }
    if !any_owned {
        // A bare `{"enabled": false}` (left behind after uninstalling a
        // disabled brot group) is an explicit disable preference, not a foreign
        // group (`H3`): allow reinstalling brot hooks while preserving it.
        if group.len() == 1 && group.get("enabled").and_then(Value::as_bool) == Some(false) {
            return JsonHookState::Missing;
        }
        // Group named "brot" exists with zero brot commands: foreign group!
        return JsonHookState::Conflict(
            "existing 'brot' Antigravity hook group was not installed by brot",
        );
    }

    let Ok(tpl_root) = parse_lossless_json_object(ANTIGRAVITY_HOOKS_JSON) else {
        return JsonHookState::Invalid("invalid Antigravity hook template");
    };
    let Some(expected_group) = tpl_root.get("brot").and_then(Value::as_object) else {
        return JsonHookState::Invalid("invalid Antigravity hook template");
    };

    // Check every canonical event has its exact owned handler/wrapper present.
    for (event, expected_val) in expected_group {
        let Some(expected_arr) = expected_val.as_array() else {
            continue;
        };
        let actual_arr = group.get(event).and_then(Value::as_array);
        let matches = match actual_arr {
            Some(arr) if antigravity_is_flat_event(event) => {
                let owned: Vec<&Value> = arr
                    .iter()
                    .filter(|h| is_exact_owned_handler(h, Harness::Antigravity, event))
                    .collect();
                owned.len() == expected_arr.len()
                    && expected_arr.iter().zip(owned.iter()).all(|(e, a)| e == *a)
            }
            Some(arr) => {
                let owned: Vec<&Value> = arr
                    .iter()
                    .filter(|g| {
                        g.as_object().is_some_and(|obj| {
                            group_has_owned_matcher(obj, Harness::Antigravity, event)
                                && obj
                                    .get("hooks")
                                    .and_then(Value::as_array)
                                    .is_some_and(|hs| {
                                        hs.iter().any(|h| {
                                            is_exact_owned_handler(h, Harness::Antigravity, event)
                                        })
                                    })
                        })
                    })
                    .collect();
                owned.len() == expected_arr.len()
                    && expected_arr.iter().zip(owned.iter()).all(|(e, a)| e == *a)
            }
            None => false,
        };
        if !matches {
            return JsonHookState::Outdated;
        }
    }

    JsonHookState::Current
}

/// Merge canonical Antigravity handlers into `"brot"` while preserving
/// `"enabled"`, unknown fields, and all unrelated handlers (`H3`, `M6`).
#[must_use]
pub fn plan_antigravity_hook_merge(existing: Option<&str>, force: bool) -> JsonPatchResult {
    let mut root = match existing {
        Some(text) => match classify_antigravity_hooks(text) {
            JsonHookState::Current => return JsonPatchResult::Unchanged,
            JsonHookState::Invalid(msg) => return JsonPatchResult::Invalid(msg),
            JsonHookState::Conflict(msg) => {
                // Only `--force` may replace a completely foreign `"brot"` group;
                // sibling-group duplicates or mixed custom brot commands stay refused.
                let is_foreign_brot_group = msg.contains("was not installed by brot");
                if !(force && is_foreign_brot_group) {
                    return JsonPatchResult::Conflict(msg);
                }
                match parse_lossless_json_object(text) {
                    Ok(mut r) => {
                        r.remove("brot");
                        r
                    }
                    Err(e) => return JsonPatchResult::Invalid(e),
                }
            }
            JsonHookState::Missing | JsonHookState::Outdated => {
                match parse_lossless_json_object(text) {
                    Ok(r) => r,
                    Err(e) => return JsonPatchResult::Invalid(e),
                }
            }
        },
        None => Map::new(),
    };

    let Ok(tpl_root) = parse_lossless_json_object(ANTIGRAVITY_HOOKS_JSON) else {
        return JsonPatchResult::Invalid("invalid Antigravity hook template");
    };
    let Some(expected_group) = tpl_root.get("brot").and_then(Value::as_object) else {
        return JsonPatchResult::Invalid("invalid Antigravity hook template");
    };

    let brot_entry = root
        .entry("brot".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(brot_obj) = brot_entry.as_object_mut() else {
        return JsonPatchResult::Invalid("Antigravity 'brot' hook group is not a JSON object");
    };

    // Strip only exact owned brot handlers (preserving `enabled`, custom fields,
    // and unrelated handlers inside `"brot"`!).
    let _ = strip_exact_owned_antigravity_hooks(brot_obj);

    for (event, expected_val) in expected_group {
        let Some(expected_arr) = expected_val.as_array() else {
            continue;
        };
        let ev_entry = brot_obj
            .entry(event.clone())
            .or_insert_with(|| Value::Array(Vec::new()));
        let Some(ev_arr) = ev_entry.as_array_mut() else {
            return JsonPatchResult::Invalid("Antigravity event entry is not a JSON array");
        };
        for item in expected_arr {
            ev_arr.push(item.clone());
        }
    }

    match encode_bounded_json(&root) {
        Ok(rendered) => JsonPatchResult::Write(rendered),
        Err(msg) => JsonPatchResult::Invalid(msg),
    }
}

/// Remove only exact owned `brot` handlers from Antigravity `hooks.json` (`H3`).
/// Preserves sibling groups, unrelated handlers inside `"brot"`, and custom
/// keys; drops `"brot"` only if no other handlers or custom fields remain.
#[must_use]
pub fn plan_antigravity_hook_remove(existing: &str) -> JsonPatchResult {
    let mut root = match parse_lossless_json_object(existing) {
        Ok(r) => r,
        Err(e) => return JsonPatchResult::Invalid(e),
    };
    if let Err(e) = validate_antigravity_root_shape(&root) {
        return JsonPatchResult::Invalid(e);
    }
    let Some(group_val) = root.get_mut("brot") else {
        return JsonPatchResult::Unchanged;
    };
    let Some(group) = group_val.as_object_mut() else {
        return JsonPatchResult::Invalid("Antigravity 'brot' hook group is not a JSON object");
    };

    let removed = strip_exact_owned_antigravity_hooks(group);
    if !removed {
        return JsonPatchResult::Unchanged;
    }

    // H3: preserve `"brot"` when `"enabled": false` is set so uninstalling
    // never drops the user's disable preference (a later reinstall would
    // silently re-enable hooks otherwise). Drop `"brot"` only if completely
    // empty or if its sole key is default `"enabled": true`.
    let keep_disabled = group.get("enabled").and_then(Value::as_bool) == Some(false);
    let only_enabled_or_empty = group.keys().all(|k| k == "enabled");
    if only_enabled_or_empty && !keep_disabled {
        root.remove("brot");
    }
    if root.is_empty() {
        return JsonPatchResult::RemoveFile;
    }
    match encode_bounded_json(&root) {
        Ok(rendered) => JsonPatchResult::Write(rendered),
        Err(msg) => JsonPatchResult::Invalid(msg),
    }
}

fn strip_exact_owned_antigravity_hooks(group: &mut Map<String, Value>) -> bool {
    let mut removed_any = false;
    let mut emptied_events = Vec::new();
    for (event, val) in group.iter_mut() {
        if event == "enabled" {
            continue;
        }
        let Some(arr) = val.as_array_mut() else {
            continue;
        };
        let mut removed_in_event = false;
        if antigravity_is_flat_event(event) {
            let before = arr.len();
            arr.retain(|h| !is_exact_owned_handler(h, Harness::Antigravity, event));
            if arr.len() < before {
                removed_any = true;
                removed_in_event = true;
            }
        } else {
            let mut kept = Vec::with_capacity(arr.len());
            for mut entry in arr.drain(..) {
                if let Some(obj) = entry.as_object_mut()
                    && group_has_owned_matcher(obj, Harness::Antigravity, event)
                    && let Some(Value::Array(handlers)) = obj.get_mut("hooks")
                {
                    let before = handlers.len();
                    handlers.retain(|h| !is_exact_owned_handler(h, Harness::Antigravity, event));
                    let dropped = handlers.len() < before;
                    let now_empty = handlers.is_empty();
                    if dropped {
                        removed_any = true;
                        removed_in_event = true;
                    }
                    let only_standard = obj.keys().all(|k| k == "hooks" || k == "matcher");
                    if dropped && now_empty && only_standard {
                        continue;
                    }
                }
                kept.push(entry);
            }
            *arr = kept;
        }
        if removed_in_event && arr.is_empty() {
            emptied_events.push(event.clone());
        }
    }
    for ev in emptied_events {
        group.remove(&ev);
    }
    removed_any
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_duplicate_keys_and_lossy_integers_and_malformed_groups() {
        let dup = r#"{"a":1,"a":2}"#;
        assert!(matches!(
            parse_lossless_json_object(dup),
            Err(m) if m.contains("duplicate")
        ));

        let big = r#"{"id":18446744073709551617}"#;
        assert!(matches!(
            parse_lossless_json_object(big),
            Err(m) if m.contains("64-bit")
        ));

        let bad_group = r#"{"hooks":{"SessionStart":[{}]}}"#;
        assert!(matches!(
            classify_settings_hooks(Harness::ClaudeCode, bad_group),
            JsonHookState::Invalid(_)
        ));
    }

    #[test]
    fn preserves_custom_brot_handler_and_preexisting_empty_event_array() {
        let custom = r#"{
            "hooks": {
                "SessionStart": [{"hooks":[{"type":"command","command":"echo must-keep; brot hook claude-code session-start"}]}],
                "EmptyEvent": []
            }
        }"#;
        assert!(matches!(
            classify_settings_hooks(Harness::ClaudeCode, custom),
            JsonHookState::Conflict(_)
        ));
        assert_eq!(
            plan_settings_hook_remove(custom, Harness::ClaudeCode),
            JsonPatchResult::Unchanged
        );
    }

    #[test]
    fn antigravity_preserves_enabled_false_and_sibling_handlers() {
        let mixed = r#"{
            "brot": {
                "enabled": false,
                "SessionStart": [
                    {"type":"command","command":"echo custom-start"},
                    {"type":"command","command":"if command -v brot >/dev/null 2>&1; then brot hook antigravity session-start; else printf '{}\\n'; fi"}
                ]
            }
        }"#;
        assert_eq!(classify_antigravity_hooks(mixed), JsonHookState::Outdated);

        let JsonPatchResult::Write(merged) = plan_antigravity_hook_merge(Some(mixed), false) else {
            panic!("expected Write");
        };
        let v: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(v["brot"]["enabled"], false);
        let starts = v["brot"]["SessionStart"].as_array().unwrap();
        assert_eq!(starts.len(), 2);
        assert_eq!(starts[0]["command"], "echo custom-start");

        // Uninstall preserves `echo custom-start` and `enabled: false`.
        let JsonPatchResult::Write(removed) = plan_antigravity_hook_remove(&merged) else {
            panic!("expected Write preserving custom handler");
        };
        let v2: Value = serde_json::from_str(&removed).unwrap();
        assert_eq!(v2["brot"]["enabled"], false);
        assert_eq!(v2["brot"]["SessionStart"].as_array().unwrap().len(), 1);
        assert_eq!(
            v2["brot"]["SessionStart"][0]["command"],
            "echo custom-start"
        );
    }

    #[test]
    fn enforces_depth_bound_float_precision_schema_key_matcher_ownership_and_disabled_stub() {
        // NEW-M2: deep nesting rejected safely without stack overflow.
        let deep = format!("{}{}", "[".repeat(80), "]".repeat(80));
        assert!(parse_lossless_json_object(&deep).is_err());

        // M6: fractional/exponent precision loss, second-pass drift, & underflow rejected;
        // normal floats and zero with extreme exponent (`NEW2-H2`) accepted.
        assert!(parse_lossless_json_object(r#"{"x":9007199254740993.0}"#).is_err());
        assert!(parse_lossless_json_object(r#"{"x":1e-999}"#).is_err());
        assert!(parse_lossless_json_object(r#"{"x":1.0e-23}"#).is_err());
        assert!(parse_lossless_json_object(r#"{"x":10e-31}"#).is_err());
        assert!(parse_lossless_json_object(r#"{"x":0e-2147483648}"#).is_ok());
        assert!(parse_lossless_json_object(r#"{"x":0.5,"y":1.25,"z":0.0}"#).is_ok());

        // H2: custom matcher on canonical command is treated as unowned (conflict on install,
        // preserved on uninstall).
        let custom_matcher = r#"{
            "hooks": {
                "PreToolUse": [{
                    "matcher": "Custom",
                    "hooks": [{"type": "command", "command": "if command -v brot >/dev/null 2>&1; then brot hook claude-code pre-tool; fi"}]
                }]
            }
        }"#;
        assert!(matches!(
            classify_settings_hooks(Harness::ClaudeCode, custom_matcher),
            JsonHookState::Conflict(_)
        ));
        assert_eq!(
            plan_settings_hook_remove(custom_matcher, Harness::ClaudeCode),
            JsonPatchResult::Unchanged
        );

        // NEW-M1 + H3: Antigravity `$schema` accepted & preserved; uninstalling a disabled
        // canonical group preserves `{"brot": {"enabled": false}}` across reinstall.
        let schema_disabled = r#"{
            "$schema": "https://antigravity.google/schemas/v1/hooks.json",
            "brot": {
                "enabled": false,
                "SessionStart": [
                    {"type": "command", "command": "if command -v brot >/dev/null 2>&1; then brot hook antigravity session-start; else printf '{}\\n'; fi"}
                ]
            }
        }"#;
        let JsonPatchResult::Write(after_un) = plan_antigravity_hook_remove(schema_disabled) else {
            panic!("expected Write preserving $schema and enabled:false");
        };
        let v_un: Value = serde_json::from_str(&after_un).unwrap();
        assert_eq!(
            v_un["$schema"],
            "https://antigravity.google/schemas/v1/hooks.json"
        );
        assert_eq!(v_un["brot"], serde_json::json!({"enabled": false}));

        // Re-installing into the preserved disabled stub keeps `enabled: false` and `$schema`.
        let JsonPatchResult::Write(after_re) = plan_antigravity_hook_merge(Some(&after_un), false)
        else {
            panic!("expected Write merging into disabled brot stub");
        };
        let v_re: Value = serde_json::from_str(&after_re).unwrap();
        assert_eq!(v_re["brot"]["enabled"], false);
        assert_eq!(
            v_re["$schema"],
            "https://antigravity.google/schemas/v1/hooks.json"
        );

        // NEW-M1: malformed nested Antigravity group (missing `hooks` array) rejected.
        let bad_agy = r#"{"other":{"PreToolUse":[{}]}}"#;
        assert!(matches!(
            classify_antigravity_hooks(bad_agy),
            JsonHookState::Invalid(_)
        ));
    }
}
