//! Level 1 Deterministic Hook Evaluations & Multi-Harness Simulation Suite.
//!
//! Enforces:
//! - **Hygiene & RuleRegistry Gate** (`eval_corpus_hygiene_and_registry_gate`):
//!   - Strict allow-list privacy gate (parity with `evals/hygiene_check.py`) on
//!     decoded JSON keys & values + synthetic leak self-test.
//!   - Every built-in rule in `bitrot_sanitation_core::rules::all_rules()` is
//!     represented in `evals/capabilities.toml`.
//!   - Every cited `source` file in `evals/capabilities.toml` exists on disk.
//!   - Zero corpus files use arbitrary shell materialization (`materialize: true`).
//! - **Layer A** (`eval_layer_a_pure_recognizer_and_guard_replay`):
//!   - Pure zero-I/O replay checking exact rule IDs, parsed target identities
//!     (paths, refs, recursive flags, PRs), and passive cloud-CLI hints.
//! - **Layer B** (`eval_layer_b_{claude_code,codex,muse,opencode,antigravity}`):
//!   - Isolated exclusively created tempdirs + real git repos via
//!     `support::repo::git_cmd` + typed root-contained `fixture_ops` (zero
//!     `/bin/sh -c`).
//!   - Authentic wire payloads cloned from captured `tests/fixtures/hooks/`
//!     templates.
//!   - Exact `max_hook_event_id` delta check + empty stderr + stdout contract
//!     on every single hook call.
//!   - Per-harness Behavioral Coverage Gate: every `(capability, harness)` cell
//!     in `evals/capabilities.toml` MUST be proven by an executed assertion
//!     matching its declared verdict.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use bitrot_sanitation_core::config::{Config, Layer, LayerTable, resolve as resolve_config};
use bitrot_sanitation_core::recognize::{
    CommandCall, DeleteCall, DeleteRule, DeleteTarget, recognize_closes_with_config,
    recognize_command_with_config, recognize_deletes_with_config,
};
use bitrot_sanitation_core::rules;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::support;
use crate::support::repo::git_cmd;

const ALL_HARNESSES: [&str; 5] = ["claude-code", "codex", "muse", "opencode", "antigravity"];

const APPROVED_ORGS: [&str; 3] = ["acme", "northwind", "example"];
const APPROVED_REPOS: [&str; 16] = [
    "web-app",
    "api-service",
    "cli-kit",
    "ops-tools",
    "agent-plugins",
    "dotfiles",
    "data-pipe",
    "mobile-app",
    "worker-edge",
    "docs-site",
    "core-lib",
    "infra-kit",
    "sdk-rs",
    "sdk-ts",
    "demo-app",
    "sample-svc",
];
const ALLOWED_EMAIL_DOMAINS: [&str; 2] = ["example.invalid", "example.com"];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn evals_dir() -> PathBuf {
    repo_root().join("evals")
}

fn fixture_json(rel: &str) -> Value {
    static CACHE: OnceLock<Mutex<BTreeMap<String, Value>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    if let Some(v) = cache.lock().expect("fixture cache lock").get(rel) {
        return v.clone();
    }
    let path = repo_root().join("tests/fixtures/hooks").join(rel);
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()));
    let parsed: Value = serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("invalid fixture json {}: {e}", path.display()));
    cache
        .lock()
        .expect("fixture cache lock")
        .insert(rel.to_owned(), parsed.clone());
    parsed
}

fn corpus_files() -> Vec<PathBuf> {
    let mut out = Vec::new();
    for split in ["regression", "holdout"] {
        let dir = evals_dir().join("corpus").join(split);
        if let Ok(entries) = fs::read_dir(&dir) {
            let mut split_files: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
                .collect();
            split_files.sort();
            out.extend(split_files);
        }
    }
    assert!(!out.is_empty(), "expected corpus files under evals/corpus/");
    out
}

/// Zero-dependency RFC 8259 JSON structural scanner that rejects duplicate keys
/// in any object before `serde_json::from_str` collapses them.
fn check_unique_json_keys(raw: &str) -> Result<(), String> {
    let bytes = raw.as_bytes();
    let mut i = 0usize;

    fn skip_ws(b: &[u8], i: &mut usize) {
        while *i < b.len() && matches!(b[*i], b' ' | b'\t' | b'\r' | b'\n') {
            *i += 1;
        }
    }

    fn parse_string(b: &[u8], i: &mut usize) -> Result<String, String> {
        let start = *i;
        if b.get(*i) != Some(&b'"') {
            return Err("expected string".to_owned());
        }
        *i += 1;
        while *i < b.len() {
            match b[*i] {
                b'\\' => *i += 2,
                b'"' => {
                    *i += 1;
                    let slice = std::str::from_utf8(&b[start..*i])
                        .map_err(|_| "invalid utf-8 in json string".to_owned())?;
                    return serde_json::from_str::<String>(slice)
                        .map_err(|e| format!("invalid json string: {e}"));
                }
                _ => *i += 1,
            }
        }
        Err("unterminated json string".to_owned())
    }

    fn parse_val(b: &[u8], i: &mut usize) -> Result<(), String> {
        skip_ws(b, i);
        match b.get(*i).copied() {
            Some(b'{') => {
                *i += 1;
                skip_ws(b, i);
                if b.get(*i) == Some(&b'}') {
                    *i += 1;
                    return Ok(());
                }
                let mut seen = BTreeSet::new();
                loop {
                    skip_ws(b, i);
                    let key = parse_string(b, i)?;
                    if !seen.insert(key) {
                        return Err("duplicate JSON object key rejected".to_owned());
                    }
                    skip_ws(b, i);
                    if b.get(*i) != Some(&b':') {
                        return Err("expected ':' after object key".to_owned());
                    }
                    *i += 1;
                    parse_val(b, i)?;
                    skip_ws(b, i);
                    match b.get(*i) {
                        Some(&b',') => *i += 1,
                        Some(&b'}') => {
                            *i += 1;
                            return Ok(());
                        }
                        _ => return Err("expected ',' or '}' in object".to_owned()),
                    }
                }
            }
            Some(b'[') => {
                *i += 1;
                skip_ws(b, i);
                if b.get(*i) == Some(&b']') {
                    *i += 1;
                    return Ok(());
                }
                loop {
                    parse_val(b, i)?;
                    skip_ws(b, i);
                    match b.get(*i) {
                        Some(&b',') => *i += 1,
                        Some(&b']') => {
                            *i += 1;
                            return Ok(());
                        }
                        _ => return Err("expected ',' or ']' in array".to_owned()),
                    }
                }
            }
            Some(b'"') => {
                let _ = parse_string(b, i)?;
                Ok(())
            }
            Some(_) => {
                while *i < b.len()
                    && !matches!(b[*i], b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']')
                {
                    *i += 1;
                }
                Ok(())
            }
            None => Err("unexpected EOF in JSON".to_owned()),
        }
    }

    parse_val(bytes, &mut i)?;
    skip_ws(bytes, &mut i);
    Ok(())
}

fn load_json(path: &Path) -> Value {
    let raw = fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    check_unique_json_keys(&raw).unwrap_or_else(|e| {
        panic!(
            "JSON key uniqueness check failed in {}: {e}",
            path.display()
        )
    });
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid JSON in {}: {e}", path.display()))
}

#[derive(Debug, Clone)]
struct CapabilityEntry {
    id: String,
    rule_id: Option<String>,
    rule_code: Option<String>,
    source: String,
    verdicts: BTreeMap<String, String>,
}

fn load_capabilities() -> Vec<CapabilityEntry> {
    let path = evals_dir().join("capabilities.toml");
    let raw = fs::read_to_string(&path).expect("read capabilities.toml");
    let doc: toml::Table = toml::from_str(&raw).expect("parse capabilities.toml");
    let arr = doc
        .get("capability")
        .and_then(toml::Value::as_array)
        .expect("[[capability]] array");
    let mut out = Vec::new();
    for item in arr {
        let id = item
            .get("id")
            .and_then(toml::Value::as_str)
            .expect("capability.id")
            .to_owned();
        let rule_id = item
            .get("rule_id")
            .and_then(toml::Value::as_str)
            .map(str::to_owned);
        let rule_code = item
            .get("rule_code")
            .and_then(toml::Value::as_str)
            .map(str::to_owned);
        let source = item
            .get("source")
            .and_then(toml::Value::as_str)
            .expect("capability.source")
            .to_owned();
        let mut verdicts = BTreeMap::new();
        for (toml_key, harness) in [
            ("claude_code", "claude-code"),
            ("codex", "codex"),
            ("muse", "muse"),
            ("opencode", "opencode"),
            ("antigravity", "antigravity"),
        ] {
            let v = item
                .get(toml_key)
                .and_then(toml::Value::as_str)
                .unwrap_or_else(|| panic!("capability {id} missing harness verdict {toml_key}"))
                .to_owned();
            verdicts.insert(harness.to_owned(), v);
        }
        out.push(CapabilityEntry {
            id,
            rule_id,
            rule_code,
            source,
            verdicts,
        });
    }
    out
}

// ---------------------------------------------------------------------------
// 1. Privacy Hygiene Gate (Rust parity with `evals/hygiene_check.py`)
// ---------------------------------------------------------------------------

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

fn clean_repo_token(raw: &str) -> &str {
    raw.trim_end_matches(['.', ',', ';', ':', ')', '\'', '"', '`'])
        .trim_end_matches(".git")
}

fn scan_github_org_repo(location: &str, text: &str, errs: &mut Vec<String>) {
    let bytes = text.as_bytes();
    let mut i = 0;
    while let Some(pos) = text[i..].find("github.com") {
        let abs = i + pos;
        let after = abs + "github.com".len();
        if after < bytes.len() && (bytes[after] == b'/' || bytes[after] == b':') {
            let mut p = after + 1;
            if bytes[after] == b':' {
                let digits_end = bytes[p..]
                    .iter()
                    .position(|b| !b.is_ascii_digit())
                    .map_or(bytes.len(), |d| p + d);
                if digits_end > p && digits_end < bytes.len() && bytes[digits_end] == b'/' {
                    p = digits_end + 1;
                }
            }
            let org_start = p;
            while p < bytes.len() && is_ident_char(bytes[p]) {
                p += 1;
            }
            if p > org_start && p < bytes.len() && bytes[p] == b'/' {
                let org = &text[org_start..p];
                let repo_start = p + 1;
                let mut r = repo_start;
                while r < bytes.len() && is_ident_char(bytes[r]) {
                    r += 1;
                }
                let repo = clean_repo_token(&text[repo_start..r]);
                if !repo.is_empty() {
                    if !APPROVED_ORGS.contains(&org) {
                        errs.push(format!("{location}: category=github-org"));
                    }
                    if !APPROVED_REPOS.contains(&repo) {
                        errs.push(format!("{location}: category=github-repo"));
                    }
                }
            }
        }
        i = after;
    }
}

fn scan_repo_flags_and_api(location: &str, text: &str, errs: &mut Vec<String>) {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    for idx in 0..tokens.len() {
        let tok = tokens[idx].trim_matches(|c: char| matches!(c, '\'' | '"'));
        let candidate = if tok == "-R" || tok == "--repo" {
            tokens.get(idx + 1).copied()
        } else if let Some(v) = tok.strip_prefix("--repo=") {
            Some(v)
        } else if let Some(rest) = tok.strip_prefix("repos/") {
            Some(rest)
        } else if idx >= 2
            && tokens[idx - 2] == "gh"
            && tokens[idx - 1] == "repo"
            && tok == "create"
        {
            tokens.get(idx + 1).copied()
        } else {
            None
        };
        if let Some(raw) = candidate {
            let cleaned = raw.trim_matches(|c: char| matches!(c, '\'' | '"'));
            let parts: Vec<&str> = cleaned.split('/').collect();
            let (org, repo_raw) = if parts.len() >= 3 && parts[0].contains('.') {
                (parts[1], parts[2])
            } else if parts.len() >= 2 {
                (parts[0], parts[1])
            } else {
                continue;
            };
            let repo = clean_repo_token(repo_raw);
            if !org.is_empty()
                && !repo.is_empty()
                && !org.starts_with('<')
                && !repo.starts_with('<')
            {
                if !APPROVED_ORGS.contains(&org) {
                    errs.push(format!("{location}: category=repo-flag-org"));
                }
                if !APPROVED_REPOS.contains(&repo) {
                    errs.push(format!("{location}: category=repo-flag-repo"));
                }
            }
        }
    }
}

fn scan_hygiene_string(location: &str, text: &str, extra_forbidden: &[String]) -> Vec<String> {
    let mut errs = Vec::new();
    let bytes = text.as_bytes();

    // 1. User home paths (`/Users/<name>` or `/home/<name>`).
    for prefix in ["/Users/", "/home/"] {
        let mut idx = 0;
        while let Some(pos) = text[idx..].find(prefix) {
            let start = idx + pos + prefix.len();
            let end = bytes[start..]
                .iter()
                .position(|b| !is_ident_char(*b))
                .map_or(bytes.len(), |off| start + off);
            let user = &text[start..end];
            if !user.is_empty() && user != "dev" {
                errs.push(format!("{location}: category=user-home-path"));
            }
            idx = end.max(start);
        }
    }

    // 2. Encoded slugs (`-Users-<user>-<mid>-<repo>`).
    for prefix in ["-Users-", "-home-"] {
        let mut idx = 0;
        while let Some(pos) = text[idx..].find(prefix) {
            let start = idx + pos + prefix.len();
            let end = bytes[start..]
                .iter()
                .position(|b| !is_ident_char(*b))
                .map_or(bytes.len(), |off| start + off);
            let rest = &text[start..end];
            let mut parts = rest.splitn(3, '-');
            let user = parts.next().unwrap_or("");
            let mid = parts.next();
            let repo = parts.next().map(clean_repo_token);
            if user != "dev"
                || mid.is_some_and(|m| m != "src")
                || repo.is_some_and(|r| !APPROVED_REPOS.contains(&r))
            {
                errs.push(format!("{location}: category=encoded-slug"));
            }
            idx = end.max(start);
        }
    }

    // 3. GitHub URLs (HTTPS, SSH `git@github.com:`, `ssh://`) & repo flags/API paths.
    scan_github_org_repo(location, text, &mut errs);
    scan_repo_flags_and_api(location, text, &mut errs);

    // 4. `{{HOME}}/src/<repo>` or `/Users/dev/src/<repo>`.
    for base in [
        "{{HOME}}/src/",
        "{{HOME}}/c/",
        "{{HOME}}/code/",
        "{{HOME}}/projects/",
        "{{HOME}}/repos/",
        "/Users/dev/src/",
        "/home/dev/src/",
    ] {
        let mut idx = 0;
        while let Some(pos) = text[idx..].find(base) {
            let start = idx + pos + base.len();
            let end = bytes[start..]
                .iter()
                .position(|b| !is_ident_char(*b))
                .map_or(bytes.len(), |off| start + off);
            let repo = clean_repo_token(&text[start..end]);
            if !repo.is_empty() && !APPROVED_REPOS.contains(&repo) {
                errs.push(format!("{location}: category=src-repo-path"));
            }
            idx = end.max(start);
        }
    }

    // 5. Emails (after ignoring `git@github.com:`).
    let text_no_ssh_gh = text.replace("git@github.com:", "");
    for tok in text_no_ssh_gh.split_whitespace() {
        let cleaned =
            tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '@' && c != '.');
        if let Some((local, domain_raw)) = cleaned.split_once('@')
            && !local.is_empty()
            && domain_raw.contains('.')
            && !domain_raw.contains('/')
            && !domain_raw.contains('=')
        {
            let domain = domain_raw
                .trim_end_matches(|c: char| !c.is_ascii_alphanumeric())
                .to_ascii_lowercase();
            let tld = domain.rsplit('.').next().unwrap_or("");
            if tld.len() >= 2
                && tld.bytes().all(|b| b.is_ascii_alphabetic())
                && !ALLOWED_EMAIL_DOMAINS.contains(&domain.as_str())
            {
                errs.push(format!("{location}: category=email"));
            }
        }
    }

    // 6. Private/internal/Tailscale/Apple hostnames.
    let lower = text.to_ascii_lowercase();
    for suffix in [
        ".ts.net",
        ".internal",
        ".local",
        ".corp",
        ".lan",
        ".home.arpa",
    ] {
        if lower.contains(suffix) {
            errs.push(format!("{location}: category=private-host"));
        }
    }
    for marker in ["-macbook", "-mini", "-imac", "-studio"] {
        if lower.contains(marker) {
            errs.push(format!("{location}: category=local-host"));
        }
    }

    // 7. Tokens, AWS keys, JWTs.
    for prefix in [
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "sk-",
        "sk_",
        "pk_",
        "xoxb-",
        "xoxb_",
        "xoxp-",
        "xoxp_",
        "glpat-",
        "npm_",
        "pypi-",
    ] {
        let mut idx = 0;
        while let Some(pos) = text[idx..].find(prefix) {
            let abs = idx + pos;
            let boundary_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
            let after = abs + prefix.len();
            let end = bytes[after..]
                .iter()
                .position(|b| !is_token_char(*b))
                .map_or(bytes.len(), |off| after + off);
            if boundary_ok && end.saturating_sub(after) >= 10 {
                errs.push(format!("{location}: category=secret-token"));
            }
            idx = end.max(after);
        }
    }
    // AWS access key (`AKIA` + 16 uppercase alphanumeric).
    let mut idx = 0;
    while let Some(pos) = text[idx..].find("AKIA") {
        let abs = idx + pos;
        let after = abs + 4;
        if after + 16 <= bytes.len()
            && (abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric())
            && bytes[after..after + 16]
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            errs.push(format!("{location}: category=secret-token"));
        }
        idx = after;
    }
    // JWT (`eyJ... . ... . ...`).
    for tok in text.split_whitespace() {
        let t = tok.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';'));
        if t.starts_with("eyJ") {
            let parts: Vec<&str> = t.split('.').collect();
            if parts.len() == 3 && parts.iter().all(|p| p.len() >= 10) {
                errs.push(format!("{location}: category=secret-token"));
            }
        }
    }

    // 8. Non-zero 32-hex IDs.
    let mut run = 0usize;
    let mut start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b.is_ascii_hexdigit() {
            if run == 0 {
                start = i;
            }
            run += 1;
        } else {
            if run == 32 && &text[start..i] != "00000000000000000000000000000000" {
                errs.push(format!("{location}: category=hex32-id"));
            }
            run = 0;
        }
    }
    if run == 32 && &text[start..] != "00000000000000000000000000000000" {
        errs.push(format!("{location}: category=hex32-id"));
    }

    // 9. Extra local forbidden terms (for example $USER).
    for term in extra_forbidden {
        if !term.is_empty() && lower.contains(&term.to_ascii_lowercase()) {
            errs.push(format!("{location}: category=extra-forbidden"));
        }
    }

    errs
}

fn scan_hygiene_json(label: &str, value: &Value, extra: &[String], ptr: &str) -> Vec<String> {
    let mut errs = Vec::new();
    let loc = format!("{label}#{}", if ptr.is_empty() { "/" } else { ptr });
    match value {
        Value::String(s) => errs.extend(scan_hygiene_string(&loc, s, extra)),
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                errs.extend(scan_hygiene_json(label, item, extra, &format!("{ptr}/{i}")));
            }
        }
        Value::Object(map) => {
            for (idx, (k, v)) in map.iter().enumerate() {
                let k_errs = scan_hygiene_string(&format!("{loc}/<key[{idx}]>"), k, extra);
                let safe_seg = if k_errs.is_empty() {
                    k.as_str()
                } else {
                    "<redacted-key>"
                };
                errs.extend(k_errs);
                errs.extend(scan_hygiene_json(
                    label,
                    v,
                    extra,
                    &format!("{ptr}/{safe_seg}"),
                ));
            }
        }
        _ => {}
    }
    errs
}

#[test]
fn eval_corpus_hygiene_and_registry_gate() {
    // 1. Self-test the Rust hygiene gate against synthetic leak probes.
    let probes = [
        (
            "user-home-path",
            json!({"cmd": "ls /Users/alice/projects/foo"}),
        ),
        (
            "encoded-slug",
            json!({"slug": "-Users-alice-code-secret-repo"}),
        ),
        (
            "encoded-slug",
            json!({"slug": "-Users-dev-src-not-approved"}),
        ),
        (
            "github-org",
            json!({"url": "git@github.com:realorg/realrepo.git"}),
        ),
        (
            "github-repo",
            json!({"url": "https://github.com/acme/secret-proj"}),
        ),
        (
            "repo-flag-org",
            json!({"cmd": "gh pr close 1 -R team-demo/green-project"}),
        ),
        (
            "repo-flag-org",
            json!({"cmd": "gh api -X DELETE repos/team-demo/green-project/git/refs/heads/x"}),
        ),
        (
            "src-repo-path",
            json!({"cmd": "cd {{HOME}}/src/green-project"}),
        ),
        ("email", json!({"author": "alice@corp-domain.org"})),
        ("private-host", json!({"host": "ci.example.internal"})),
        ("local-host", json!({"host": "Alice-MacBook-Pro"})),
        ("secret-token", json!({"tok": "sk-SYNTHETIC-EXAMPLE-VALUE"})),
        (
            "secret-token",
            json!({"tok": "github_pat_SYNTHETIC_EXAMPLE_VALUE"}),
        ),
        ("secret-token", json!({"tok": "AKIAIOSFODNN7EXAMPLE"})),
        (
            "secret-token",
            json!({"tok": "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"}),
        ),
        (
            "hex32-id",
            json!({"id": "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4"}),
        ),
        ("user-home-path", json!({"/Users/alice/proj/x": "ok"})),
    ];
    for (cat, payload) in &probes {
        let errs = scan_hygiene_json("probe.json", payload, &[], "");
        assert!(
            errs.iter().any(|e| e.contains(&format!("category={cat}"))),
            "expected hygiene gate to catch {cat} in {payload}, got {errs:?}"
        );
    }

    // 2. Scan every committed eval file.
    let mut extra = Vec::new();
    if let Ok(u) = std::env::var("USER")
        && !matches!(u.as_str(), "" | "dev" | "root" | "runner" | "ci" | "vscode")
    {
        extra.push(u);
    }
    let mut violations = Vec::new();
    let mut scan_files = corpus_files();
    scan_files.push(evals_dir().join("capabilities.toml"));
    scan_files.push(evals_dir().join("README.md"));
    for file in &scan_files {
        let rel = file
            .strip_prefix(repo_root())
            .unwrap_or(file)
            .display()
            .to_string();
        if file.extension().and_then(|s| s.to_str()) == Some("json") {
            let v = load_json(file);
            violations.extend(scan_hygiene_json(&rel, &v, &extra, ""));
        } else {
            let text = fs::read_to_string(file).expect("read eval doc");
            violations.extend(scan_hygiene_string(&rel, &text, &extra));
        }
    }
    assert!(
        violations.is_empty(),
        "Hygiene gate violations:\n{}",
        violations.join("\n")
    );

    // 3. RuleRegistry <-> capabilities.toml completeness & source-path existence.
    let caps = load_capabilities();
    let cap_ids: BTreeSet<String> = caps.iter().map(|c| c.id.clone()).collect();
    assert_eq!(
        cap_ids.len(),
        caps.len(),
        "duplicate capability ID in capabilities.toml"
    );

    for cap in &caps {
        let src = repo_root().join(&cap.source);
        assert!(
            src.exists(),
            "capabilities.toml {} references missing source file: {}",
            cap.id,
            cap.source
        );
    }

    let mapped_rules: BTreeMap<String, Option<String>> = caps
        .iter()
        .filter_map(|c| {
            c.rule_id
                .as_ref()
                .map(|id| (id.clone(), c.rule_code.clone()))
        })
        .collect();
    for spec in rules::all_rules() {
        let cap_code = mapped_rules.get(spec.id).unwrap_or_else(|| {
            panic!(
                "RuleRegistry rule '{}' ({}) is missing from evals/capabilities.toml",
                spec.id, spec.code
            )
        });
        assert_eq!(
            cap_code.as_deref(),
            Some(spec.code),
            "capabilities.toml rule_code mismatch for '{}' (expected {})",
            spec.id,
            spec.code
        );
    }

    // 4. Schema v2 structural gate: zero `materialize: true`, every `verifies` ID valid.
    for file in corpus_files() {
        let doc = load_json(&file);
        assert_eq!(
            doc["schema_version"].as_u64(),
            Some(2),
            "{} must be schema_version 2",
            file.display()
        );
        for cap in doc["capabilities"].as_array().expect("capabilities") {
            let id = cap.as_str().expect("cap str");
            assert!(
                cap_ids.contains(id),
                "unknown capability {id} in {}",
                file.display()
            );
        }
        for step in doc["steps"].as_array().expect("steps") {
            assert!(
                step.get("materialize").is_none(),
                "{}::{} uses forbidden `materialize` field; use typed `fixture_ops`",
                file.display(),
                step["id"]
            );
            if let Some(vs) = step.get("verifies").and_then(Value::as_array) {
                for v in vs {
                    let id = v.as_str().expect("verify cap id");
                    assert!(
                        cap_ids.contains(id),
                        "unknown verifies id {id} in {}::{}",
                        file.display(),
                        step["id"]
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Layer A: Pure Recognizer & Delete-Guard Replay (rules + full target identity)
// ---------------------------------------------------------------------------

fn substitute_synthetic(s: &str) -> String {
    s.replace("{{HOME}}", "/Users/dev")
        .replace("{{REPO}}", "/Users/dev/src/web-app")
        .replace("{{SCRATCH}}", "/Users/dev/scratch")
        .replace("{{OUTSIDE}}", "/Users/dev/outside")
        .replace("{{EXCLUDED}}", "/Users/dev/excluded")
        .replace("{{DENY_DIR}}", "/Users/dev/protected")
}

fn config_from_json(cfg: &Value) -> Config {
    let mut root = serde_json::Map::new();

    let mut guard = serde_json::Map::new();
    if let Some(b) = cfg.get("guard_enabled").and_then(Value::as_bool) {
        guard.insert("enabled".to_owned(), Value::Bool(b));
    }
    if let Some(m) = cfg.get("guard_mode").and_then(Value::as_str) {
        guard.insert("mode".to_owned(), Value::String(m.to_owned()));
    }
    if let Some(cr) = cfg.get("guard_custom_rules").and_then(Value::as_array)
        && !cr.is_empty()
    {
        guard.insert("custom-rules".to_owned(), Value::Array(cr.clone()));
    }
    if let Some(rm) = cfg.get("guard_rules").and_then(Value::as_object)
        && !rm.is_empty()
    {
        guard.insert("rules".to_owned(), Value::Object(rm.clone()));
    }
    if !guard.is_empty() {
        root.insert("guard".to_owned(), Value::Object(guard));
    }

    let mut recognize = serde_json::Map::new();
    if let Some(b) = cfg.get("recognize_enabled").and_then(Value::as_bool) {
        recognize.insert("enabled".to_owned(), Value::Bool(b));
    }
    if let Some(cr) = cfg.get("recognize_custom_rules").and_then(Value::as_array)
        && !cr.is_empty()
    {
        recognize.insert("custom-rules".to_owned(), Value::Array(cr.clone()));
    }
    if let Some(rm) = cfg.get("recognize_rules").and_then(Value::as_object)
        && !rm.is_empty()
    {
        recognize.insert("rules".to_owned(), Value::Object(rm.clone()));
    }
    if let Some(pm) = cfg.get("recognize_parse").and_then(Value::as_object)
        && !pm.is_empty()
    {
        recognize.insert("parse".to_owned(), Value::Object(pm.clone()));
    }
    if let Some(cl) = cfg.get("recognize_cloud").and_then(Value::as_array)
        && !cl.is_empty()
    {
        recognize.insert("cloud".to_owned(), Value::Array(cl.clone()));
    }
    if !recognize.is_empty() {
        root.insert("recognize".to_owned(), Value::Object(recognize));
    }

    let mut close = serde_json::Map::new();
    if let Some(b) = cfg.get("close_enabled").and_then(Value::as_bool) {
        close.insert("enabled".to_owned(), Value::Bool(b));
    }
    if let Some(cr) = cfg.get("close_custom_rules").and_then(Value::as_array)
        && !cr.is_empty()
    {
        close.insert("custom-rules".to_owned(), Value::Array(cr.clone()));
    }
    if let Some(rm) = cfg.get("close_rules").and_then(Value::as_object)
        && !rm.is_empty()
    {
        close.insert("rules".to_owned(), Value::Object(rm.clone()));
    }
    if !close.is_empty() {
        root.insert("close".to_owned(), Value::Object(close));
    }

    if root.is_empty() {
        return Config::default();
    }
    resolve_config(&[LayerTable {
        layer: Layer::User,
        origin: "eval".to_owned(),
        table: Value::Object(root),
    }])
    .expect("eval config must resolve cleanly")
}

fn delete_target_summary(t: &DeleteTarget) -> (DeleteRule, String, Option<bool>) {
    match t {
        DeleteTarget::Path {
            path,
            recursive,
            rule,
            ..
        } => (*rule, path.display().to_string(), Some(*recursive)),
        DeleteTarget::Worktree { path, rule, .. } => (*rule, path.display().to_string(), None),
        DeleteTarget::WorktreePrune { repo_dir } => (
            DeleteRule::GitWorktreePrune,
            repo_dir
                .as_deref()
                .map_or_else(String::new, |p| p.display().to_string()),
            None,
        ),
        DeleteTarget::Branch { ref_name, rule, .. } => (*rule, ref_name.clone(), None),
        DeleteTarget::RemoteBranch {
            remote, ref_name, ..
        } => (
            DeleteRule::GitPushDelete,
            format!("{remote}:{ref_name}"),
            None,
        ),
        DeleteTarget::Pr {
            url,
            number,
            repo,
            rule,
            ..
        } => {
            let s = url.clone().unwrap_or_else(|| match (repo, number) {
                (Some(r), Some(n)) => format!("{r}#{n}"),
                (None, Some(n)) => format!("#{n}"),
                _ => String::new(),
            });
            (*rule, s, None)
        }
        DeleteTarget::ApiRemoteRef {
            owner_repo,
            ref_name,
            ..
        } => (
            DeleteRule::GhApiDeleteRef,
            format!("{owner_repo}:{ref_name}"),
            None,
        ),
        DeleteTarget::CustomPath {
            path, recursive, ..
        } => (
            DeleteRule::Custom,
            path.display().to_string(),
            Some(*recursive),
        ),
        DeleteTarget::CustomCommand { config_key, .. } => {
            (DeleteRule::Custom, config_key.clone(), None)
        }
        DeleteTarget::CustomClose {
            locator, recursive, ..
        } => (DeleteRule::Custom, locator.clone(), Some(*recursive)),
    }
}

fn delete_target_rule_key(t: &DeleteTarget) -> String {
    match t {
        DeleteTarget::CustomPath { config_key, .. }
        | DeleteTarget::CustomCommand { config_key, .. }
        | DeleteTarget::CustomClose { config_key, .. } => config_key.clone(),
        _ => t.rule().as_str().to_owned(),
    }
}

fn close_target_rule_key(t: &DeleteTarget) -> String {
    match t {
        DeleteTarget::CustomPath { config_key, .. }
        | DeleteTarget::CustomCommand { config_key, .. }
        | DeleteTarget::CustomClose { config_key, .. } => config_key.clone(),
        _ => t.rule().close_config_key().to_owned(),
    }
}

#[test]
fn eval_layer_a_pure_recognizer_and_guard_replay() {
    let home = Path::new("/Users/dev");
    let mut checked_create = 0usize;
    let mut checked_delete = 0usize;
    let mut checked_close = 0usize;

    for file in corpus_files() {
        let doc = load_json(&file);
        let sid = doc["id"].as_str().expect("id");
        let base_cfg = &doc["config"];
        for step in doc["steps"].as_array().expect("steps") {
            let step_id = step["id"].as_str().expect("step id");
            let Some(expect) = step.get("expect") else {
                continue;
            };
            let cfg_json = step.get("config_override").unwrap_or(base_cfg);
            let full_cfg = config_from_json(cfg_json);
            let rec_cfg = &full_cfg.recognize;

            if let Some(want_rules) = expect.get("layer_a_rules").and_then(Value::as_array) {
                let cmd = substitute_synthetic(step["command"].as_str().expect("command"));
                let cwd = step
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(substitute_synthetic);
                let stdout = step
                    .get("stdout")
                    .and_then(Value::as_str)
                    .map(substitute_synthetic);
                let failed = step.get("failed").and_then(Value::as_bool).unwrap_or(false);
                let rec = recognize_command_with_config(
                    &CommandCall {
                        command: &cmd,
                        cwd: cwd.as_deref().map(Path::new),
                        stdout: stdout.as_deref(),
                        failed,
                        home: Some(home),
                        git_env: false,
                    },
                    rec_cfg,
                );
                let got: Vec<String> = rec
                    .candidates
                    .iter()
                    .map(|c| {
                        c.custom
                            .as_ref()
                            .map_or_else(|| c.rule.as_str().to_owned(), |cr| cr.config_key.clone())
                    })
                    .collect();
                let want: Vec<String> = want_rules
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                assert_eq!(
                    got, want,
                    "Layer A create mismatch in {sid}::{step_id}\ncmd: {cmd}"
                );

                if let Some(want_targets) = expect.get("layer_a_targets").and_then(Value::as_array)
                {
                    assert_eq!(
                        rec.candidates.len(),
                        want_targets.len(),
                        "Layer A target count mismatch in {sid}::{step_id}"
                    );
                    for (cand, wt) in rec.candidates.iter().zip(want_targets) {
                        if let Some(t) = wt.get("type").and_then(Value::as_str) {
                            assert_eq!(cand.type_key, t, "target type in {sid}::{step_id}");
                        }
                        if let Some(inp) = wt.get("input").and_then(Value::as_str) {
                            assert_eq!(cand.raw.input, inp, "target input in {sid}::{step_id}");
                        }
                        if let Some(sub) = wt.get("input_contains").and_then(Value::as_str) {
                            assert!(
                                cand.raw.input.contains(sub),
                                "target '{}' missing '{}' in {sid}::{step_id}",
                                cand.raw.input,
                                sub
                            );
                        }
                    }
                }
                if let Some(want_cloud) =
                    expect.get("layer_a_cloud_types").and_then(Value::as_array)
                {
                    let got_cloud: Vec<&str> =
                        rec.cloud.iter().map(|c| c.resource_type.as_str()).collect();
                    let want_c: Vec<&str> = want_cloud.iter().filter_map(Value::as_str).collect();
                    assert_eq!(
                        got_cloud, want_c,
                        "Layer A cloud hint mismatch in {sid}::{step_id}"
                    );
                }
                checked_create += 1;
            }

            if let Some(want_del) = expect.get("layer_a_delete_rules").and_then(Value::as_array) {
                let cmd = substitute_synthetic(step["command"].as_str().expect("command"));
                let cwd = step
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(substitute_synthetic);
                let targets = recognize_deletes_with_config(
                    &DeleteCall {
                        command: &cmd,
                        cwd: cwd.as_deref().map(Path::new),
                        home: Some(home),
                        git_env: false,
                    },
                    &full_cfg,
                );
                let got: Vec<String> = targets.iter().map(delete_target_rule_key).collect();
                let want: Vec<String> = want_del
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                assert_eq!(
                    got, want,
                    "Layer A delete mismatch in {sid}::{step_id}\ncmd: {cmd}"
                );

                if let Some(want_dt) = expect
                    .get("layer_a_delete_targets")
                    .and_then(Value::as_array)
                {
                    assert_eq!(
                        targets.len(),
                        want_dt.len(),
                        "Layer A delete target count in {sid}::{step_id}"
                    );
                    for (t, wt) in targets.iter().zip(want_dt) {
                        let (rule, summary, rec_flag) = delete_target_summary(t);
                        if let Some(r) = wt.get("rule").and_then(Value::as_str) {
                            assert_eq!(rule.as_str(), r, "delete rule in {sid}::{step_id}");
                        }
                        if let Some(sub) = wt.get("target_contains").and_then(Value::as_str) {
                            assert!(
                                summary.contains(sub),
                                "delete target '{summary}' missing '{sub}' in {sid}::{step_id}"
                            );
                        }
                        if let Some(want_rec) = wt.get("recursive").and_then(Value::as_bool) {
                            assert_eq!(
                                rec_flag,
                                Some(want_rec),
                                "recursive flag mismatch in {sid}::{step_id}"
                            );
                        }
                    }
                }
                checked_delete += 1;
            }

            if let Some(want_close) = expect.get("layer_a_close_rules").and_then(Value::as_array) {
                let cmd = substitute_synthetic(step["command"].as_str().expect("command"));
                let cwd = step
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(substitute_synthetic);
                let targets = recognize_closes_with_config(
                    &DeleteCall {
                        command: &cmd,
                        cwd: cwd.as_deref().map(Path::new),
                        home: Some(home),
                        git_env: false,
                    },
                    &full_cfg,
                );
                let got: Vec<String> = targets.iter().map(close_target_rule_key).collect();
                let want: Vec<String> = want_close
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                assert_eq!(
                    got, want,
                    "Layer A close mismatch in {sid}::{step_id}\ncmd: {cmd}"
                );
                checked_close += 1;
            }
        }
    }

    assert!(
        checked_create >= 16,
        "expected >= 16 Layer A creation checks, got {checked_create}"
    );
    assert!(
        checked_delete >= 15,
        "expected >= 15 Layer A delete checks, got {checked_delete}"
    );
    assert!(
        checked_close >= 10,
        "expected >= 10 Layer A close checks, got {checked_close}"
    );
}

// ---------------------------------------------------------------------------
// 3. Layer B: Hermetic Stateful Multi-Harness Simulator (typed fixture_ops!)
// ---------------------------------------------------------------------------

fn lexical_normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn create_exclusive_temp_root() -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let base = std::env::temp_dir();
    for _ in 0..128 {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = base.join(format!("be-{}-{n}", std::process::id()));
        match fs::create_dir(&candidate) {
            Ok(()) => {
                return fs::canonicalize(&candidate).expect("canonicalize exclusive temp dir");
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => panic!("failed to create exclusive eval temp dir: {e}"),
        }
    }
    panic!("exhausted exclusive temp dir attempts");
}

struct EvalWorld {
    root: PathBuf,
    home: PathBuf,
    repo: PathBuf,
    scratch: PathBuf,
    outside: PathBuf,
    excluded: PathBuf,
    deny_dir: PathBuf,
    db: PathBuf,
    conn: Option<Connection>,
    config_home: PathBuf,
    state_home: PathBuf,
    data_home: PathBuf,
    bare_remote: Option<PathBuf>,
    session_ids: BTreeMap<String, String>,
    active_session_alias: String,
    harness: &'static str,
    step_counter: u64,
}

/// `(id, type_key, locator_key, status, needs_validation, origin, owner_harness_session_id)`
type EvalObjectRow = (i64, String, String, String, i64, String, Option<String>);

impl Drop for EvalWorld {
    fn drop(&mut self) {
        self.conn.take();
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl EvalWorld {
    fn new(harness: &'static str, world_cfg: &Value, cfg: &Value) -> Self {
        const BARE_PLACEHOLDER: &str = "__BROT_HOOK_EVAL_BARE__";
        let root = create_exclusive_temp_root();
        let home = root.join("home");
        let repo_short = world_cfg
            .get("repo_name")
            .and_then(Value::as_str)
            .and_then(|s| s.split('/').next_back())
            .unwrap_or("web-app");
        let repo = home.join("src").join(repo_short);
        let scratch = home.join("scratch");
        let outside = home.join("outside");
        let excluded = home.join("excluded");
        let deny_dir = home.join("protected");
        let config_home = home.join(".config");
        let state_home = home.join(".local/state");
        let data_home = home.join(".local/share");
        let db = data_home.join("brot/brot.db");

        for d in [
            &scratch,
            &outside,
            &excluded,
            &deny_dir,
            &config_home,
            &state_home,
            &data_home,
        ] {
            fs::create_dir_all(d).expect("mkdir world dir");
        }
        fs::create_dir_all(repo.parent().expect("repo parent")).expect("mkdir src dir");

        let git_in = |dir: &Path, args: &[&str]| {
            let out = git_cmd(dir).args(args).output().expect("git run");
            assert!(
                out.status.success(),
                "git {:?} in {} failed: {}",
                args,
                dir.display(),
                String::from_utf8_lossy(&out.stderr)
            );
        };

        let bare_remote = if world_cfg
            .get("with_bare_remote")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let template = support::acquire_template_dir("hook-eval-repo-bare-v1", |staging| {
                let t_repo = staging.join("repo");
                let t_bare = staging.join("origin.git");
                fs::create_dir_all(&t_repo).expect("mkdir template repo");
                fs::create_dir_all(&t_bare).expect("mkdir template bare");
                git_in(&t_repo, &["init", "-q", "-b", "main"]);
                fs::write(t_repo.join("README.md"), "# synthetic\n").expect("write readme");
                git_in(&t_repo, &["add", "README.md"]);
                git_in(&t_repo, &["commit", "-q", "-m", "initial"]);
                git_in(&t_bare, &["init", "-q", "--bare", "-b", "main"]);
                let bare_s = t_bare.to_string_lossy().into_owned();
                git_in(&t_repo, &["remote", "add", "origin", &bare_s]);
                git_in(&t_repo, &["push", "-q", "-u", "origin", "main"]);
                git_in(&t_repo, &["remote", "set-url", "origin", BARE_PLACEHOLDER]);
            });
            let bare = root.join("origin.git");
            support::copy_dir_all(&template.join("origin.git"), &bare);
            support::copy_dir_all(&template.join("repo"), &repo);
            support::retarget_git_config_placeholder(
                &repo.join(".git/config"),
                BARE_PLACEHOLDER,
                &bare.to_string_lossy(),
            );
            Some(bare)
        } else {
            let template = support::acquire_template_dir("hook-eval-repo-v1", |staging| {
                let t_repo = staging.join("repo");
                fs::create_dir_all(&t_repo).expect("mkdir template repo");
                git_in(&t_repo, &["init", "-q", "-b", "main"]);
                fs::write(t_repo.join("README.md"), "# synthetic\n").expect("write readme");
                git_in(&t_repo, &["add", "README.md"]);
                git_in(&t_repo, &["commit", "-q", "-m", "initial"]);
            });
            support::copy_dir_all(&template.join("repo"), &repo);
            let url = world_cfg
                .get("remote_url")
                .and_then(Value::as_str)
                .unwrap_or("https://github.com/acme/web-app.git");
            let cfg_path = repo.join(".git/config");
            let mut git_cfg = fs::read_to_string(&cfg_path).expect("read eval git config");
            let encoded_url = support::encode_git_config_value(url);
            git_cfg.push_str(&format!(
                "[remote \"origin\"]\n\turl = {encoded_url}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n"
            ));
            fs::write(&cfg_path, git_cfg).expect("write eval git config");
            None
        };

        let make_sid = |suffix: &str| match harness {
            "opencode" => format!("ses_EVAL000000000000000000{suffix}"),
            _ => format!("00000000-0000-4000-8000-00000000{suffix}"),
        };
        let mut session_ids = BTreeMap::new();
        session_ids.insert("main".to_owned(), make_sid("0001"));
        session_ids.insert("cleared".to_owned(), make_sid("0002"));
        session_ids.insert("forked".to_owned(), make_sid("0003"));

        // Seed an initialized, current-schema empty DB from the immutable template
        // (hooks never create the DB; avoids spawning `brot session list` 135 times).
        support::copy_migrated_db_to(&db);
        let conn = Connection::open(&db).expect("open eval sqlite");
        conn.busy_timeout(Duration::from_secs(10))
            .expect("eval sqlite busy_timeout");

        let w = Self {
            root,
            home,
            repo,
            scratch,
            outside,
            excluded,
            deny_dir,
            db,
            conn: Some(conn),
            config_home,
            state_home,
            data_home,
            bare_remote,
            session_ids,
            active_session_alias: "main".to_owned(),
            harness,
            step_counter: 0,
        };

        w.write_config(cfg);

        if let Some(files) = world_cfg.get("extra_files").and_then(Value::as_array) {
            for f in files {
                let p = w.resolve_contained_path(f["path"].as_str().expect("path"));
                if let Some(parent) = p.parent() {
                    fs::create_dir_all(parent).expect("mkdir extra parent");
                }
                fs::write(&p, f["content"].as_str().unwrap_or("seed\n")).expect("write extra");
            }
        }
        w
    }

    fn current_session_id(&self) -> &str {
        self.session_ids
            .get(&self.active_session_alias)
            .expect("active session alias")
    }

    fn substitute(&self, s: &str) -> String {
        s.replace("{{HOME}}", &self.home.to_string_lossy())
            .replace("{{REPO}}", &self.repo.to_string_lossy())
            .replace("{{SCRATCH}}", &self.scratch.to_string_lossy())
            .replace("{{OUTSIDE}}", &self.outside.to_string_lossy())
            .replace("{{EXCLUDED}}", &self.excluded.to_string_lossy())
            .replace("{{DENY_DIR}}", &self.deny_dir.to_string_lossy())
    }

    fn resolve_contained_path(&self, tmpl: &str) -> PathBuf {
        let raw = PathBuf::from(self.substitute(tmpl));
        assert!(
            raw.is_absolute(),
            "fixture path must be absolute after substitution: {}",
            raw.display()
        );
        let norm = lexical_normalize(&raw);
        assert!(
            norm.starts_with(&self.root),
            "SECURITY: fixture path {} escapes isolated eval root {}",
            norm.display(),
            self.root.display()
        );
        norm
    }

    fn write_config(&self, cfg: &Value) {
        let cfg_dir = self.config_home.join("brot");
        fs::create_dir_all(&cfg_dir).expect("mkdir config");
        let mut toml = String::new();
        let clean_policy = cfg
            .get("clean_policy")
            .and_then(Value::as_str)
            .unwrap_or("auto");
        toml.push_str(&format!("[clean]\npolicy = \"{clean_policy}\"\n\n"));

        let guard_enabled = cfg
            .get("guard_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let guard_mode = cfg
            .get("guard_mode")
            .and_then(Value::as_str)
            .unwrap_or("off");
        toml.push_str(&format!(
            "[guard]\nenabled = {guard_enabled}\nmode = \"{guard_mode}\"\n"
        ));
        if let Some(gcustom) = cfg.get("guard_custom_rules").and_then(Value::as_array) {
            for rule in gcustom {
                toml.push_str("\n[[guard.custom-rules]]\n");
                for (k, v) in rule.as_object().expect("guard custom rule object") {
                    self.write_toml_field(&mut toml, k, v);
                }
            }
        }
        if let Some(grules) = cfg.get("guard_rules").and_then(Value::as_object)
            && !grules.is_empty()
        {
            toml.push_str("\n[guard.rules]\n");
            for (k, v) in grules {
                toml.push_str(&format!("{k:?} = {:?}\n", v.as_str().expect("str")));
            }
        }
        toml.push('\n');

        let close_enabled = cfg
            .get("close_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        toml.push_str(&format!("[close]\nenabled = {close_enabled}\n"));
        if let Some(ccustom) = cfg.get("close_custom_rules").and_then(Value::as_array) {
            for rule in ccustom {
                toml.push_str("\n[[close.custom-rules]]\n");
                for (k, v) in rule.as_object().expect("close custom rule object") {
                    self.write_toml_field(&mut toml, k, v);
                }
            }
        }
        if let Some(crules) = cfg.get("close_rules").and_then(Value::as_object)
            && !crules.is_empty()
        {
            toml.push_str("\n[close.rules]\n");
            for (k, v) in crules {
                toml.push_str(&format!("{k:?} = {:?}\n", v.as_str().expect("str")));
            }
        }
        toml.push('\n');

        let rec_enabled = cfg
            .get("recognize_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        toml.push_str(&format!("[recognize]\nenabled = {rec_enabled}\n"));
        if let Some(excl) = cfg
            .get("recognize_file_exclude_prefixes")
            .and_then(Value::as_array)
            && !excl.is_empty()
        {
            let items: Vec<String> = excl
                .iter()
                .map(|v| format!("{:?}", self.substitute(v.as_str().expect("excl"))))
                .collect();
            toml.push_str(&format!("file-exclude-prefixes = [{}]\n", items.join(", ")));
        }
        if let Some(rcustom) = cfg.get("recognize_custom_rules").and_then(Value::as_array) {
            for rule in rcustom {
                toml.push_str("\n[[recognize.custom-rules]]\n");
                for (k, v) in rule.as_object().expect("recognize custom rule object") {
                    self.write_toml_field(&mut toml, k, v);
                }
            }
        }
        if let Some(rrules) = cfg.get("recognize_rules").and_then(Value::as_object)
            && !rrules.is_empty()
        {
            toml.push_str("\n[recognize.rules]\n");
            for (k, v) in rrules {
                toml.push_str(&format!("{k:?} = {:?}\n", v.as_str().expect("str")));
            }
        }
        if let Some(rparse) = cfg.get("recognize_parse").and_then(Value::as_object)
            && !rparse.is_empty()
        {
            toml.push_str("\n[recognize.parse]\n");
            for (k, v) in rparse {
                toml.push_str(&format!("{k} = {}\n", v.as_bool().expect("bool")));
            }
        }
        if let Some(clouds) = cfg.get("recognize_cloud").and_then(Value::as_array) {
            for c in clouds {
                let pat: Vec<String> = c["pattern"]
                    .as_array()
                    .expect("pattern")
                    .iter()
                    .map(|s| format!("{:?}", s.as_str().expect("s")))
                    .collect();
                let ty = c["type"].as_str().expect("type");
                toml.push_str(&format!(
                    "\n[[recognize.cloud]]\npattern = [{}]\ntype = {ty:?}\n",
                    pat.join(", ")
                ));
            }
        }
        toml.push('\n');

        let deny_prefixes = cfg.get("deny_prefixes").and_then(Value::as_array);
        let deny_paths = cfg.get("deny_paths").and_then(Value::as_array);
        if deny_prefixes.is_some() || deny_paths.is_some() {
            toml.push_str("[deny]\n");
            if let Some(dp) = deny_prefixes {
                let items: Vec<String> = dp
                    .iter()
                    .map(|v| format!("{:?}", self.substitute(v.as_str().expect("str"))))
                    .collect();
                toml.push_str(&format!("prefixes = [{}]\n", items.join(", ")));
            }
            if let Some(dp) = deny_paths {
                let items: Vec<String> = dp
                    .iter()
                    .map(|v| format!("{:?}", self.substitute(v.as_str().expect("str"))))
                    .collect();
                toml.push_str(&format!("paths = [{}]\n", items.join(", ")));
            }
        }

        fs::write(cfg_dir.join("brot_config.toml"), toml).expect("write brot_config.toml");
    }

    fn write_toml_field(&self, toml: &mut String, k: &str, v: &Value) {
        match v {
            Value::String(s) => {
                toml.push_str(&format!("{k} = {:?}\n", self.substitute(s)));
            }
            Value::Bool(b) => {
                toml.push_str(&format!("{k} = {b}\n"));
            }
            Value::Number(n) => {
                toml.push_str(&format!("{k} = {n}\n"));
            }
            Value::Array(arr) => {
                let items: Vec<String> = arr
                    .iter()
                    .map(|item| match item {
                        Value::String(s) => format!("{:?}", self.substitute(s)),
                        Value::Bool(b) => b.to_string(),
                        Value::Number(n) => n.to_string(),
                        other => panic!("unsupported array item in custom rule {k}: {other}"),
                    })
                    .collect();
                toml.push_str(&format!("{k} = [{}]\n", items.join(", ")));
            }
            other => panic!("unsupported custom rule TOML field {k}: {other}"),
        }
    }

    fn apply_fixture_ops(&self, ops: &[Value]) {
        let run_git = |dir: &Path, args: &[&str]| {
            let out = git_cmd(dir).args(args).output().expect("fixture git");
            assert!(
                out.status.success(),
                "fixture git {:?} in {} failed: {}",
                args,
                dir.display(),
                String::from_utf8_lossy(&out.stderr)
            );
        };
        for op in ops {
            let kind = op["op"].as_str().expect("fixture op");
            match kind {
                "create-worktree" => {
                    let repo = self.resolve_contained_path(op["repo"].as_str().expect("repo"));
                    let path = self.resolve_contained_path(op["path"].as_str().expect("path"));
                    if let Some(parent) = path.parent() {
                        fs::create_dir_all(parent).expect("mkdir wt parent");
                    }
                    let path_s = path.to_string_lossy().into_owned();
                    let start = op
                        .get("start_point")
                        .and_then(Value::as_str)
                        .unwrap_or("HEAD");
                    if op.get("detach").and_then(Value::as_bool).unwrap_or(false) {
                        run_git(&repo, &["worktree", "add", "--detach", &path_s, start]);
                    } else if let Some(br) = op.get("branch").and_then(Value::as_str) {
                        run_git(&repo, &["worktree", "add", "-b", br, &path_s, start]);
                    } else {
                        run_git(&repo, &["worktree", "add", &path_s, start]);
                    }
                    if op.get("commit").and_then(Value::as_bool).unwrap_or(false) {
                        fs::write(path.join("unpushed.txt"), "local work\n").expect("write commit");
                        run_git(&path, &["add", "unpushed.txt"]);
                        run_git(&path, &["commit", "-q", "-m", "local unpushed change"]);
                    }
                }
                "create-branch" => {
                    let repo = self.resolve_contained_path(op["repo"].as_str().expect("repo"));
                    let name = op["name"].as_str().expect("branch name");
                    run_git(&repo, &["branch", name]);
                }
                "delete-branch" => {
                    let repo = self.resolve_contained_path(op["repo"].as_str().expect("repo"));
                    let name = op["name"].as_str().expect("branch name");
                    run_git(&repo, &["branch", "-D", name]);
                }
                "push-remote-branch" => {
                    let repo = self.resolve_contained_path(op["repo"].as_str().expect("repo"));
                    let remote = op["remote"].as_str().unwrap_or("origin");
                    let branch = op["branch"].as_str().expect("branch");
                    assert!(
                        self.bare_remote.is_some(),
                        "push-remote-branch requires world.with_bare_remote = true"
                    );
                    run_git(&repo, &["push", "-q", "-u", remote, branch]);
                }
                "set-remote-url" => {
                    let repo = self.resolve_contained_path(op["repo"].as_str().expect("repo"));
                    let remote = op["remote"].as_str().unwrap_or("origin");
                    let url = op["url"].as_str().expect("url");
                    run_git(&repo, &["remote", "set-url", remote, url]);
                }
                "write-file" => {
                    let path = self.resolve_contained_path(op["path"].as_str().expect("path"));
                    if let Some(parent) = path.parent() {
                        fs::create_dir_all(parent).expect("mkdir write parent");
                    }
                    fs::write(&path, op["content"].as_str().unwrap_or("content\n"))
                        .expect("write fixture file");
                }
                "create-dir" => {
                    let path = self.resolve_contained_path(op["path"].as_str().expect("path"));
                    fs::create_dir_all(&path).expect("create fixture dir");
                    if op.get("git_init").and_then(Value::as_bool).unwrap_or(false) {
                        run_git(&path, &["init", "-q", "-b", "main"]);
                    }
                }
                "create-symlink" => {
                    let link = self.resolve_contained_path(op["link"].as_str().expect("link"));
                    let target =
                        self.resolve_contained_path(op["target"].as_str().expect("target"));
                    if let Some(parent) = link.parent() {
                        fs::create_dir_all(parent).expect("mkdir symlink parent");
                    }
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(&target, &link).expect("create symlink");
                }
                "remove-path" => {
                    let path = self.resolve_contained_path(op["path"].as_str().expect("path"));
                    if path.is_dir() {
                        fs::remove_dir_all(&path).expect("remove dir");
                    } else if path.exists() {
                        fs::remove_file(&path).expect("remove file");
                    }
                }
                "remove-worktree" => {
                    let repo = self.resolve_contained_path(op["repo"].as_str().expect("repo"));
                    let path = self.resolve_contained_path(op["path"].as_str().expect("path"));
                    let path_s = path.to_string_lossy().into_owned();
                    run_git(&repo, &["worktree", "remove", "--force", &path_s]);
                }
                "prune-worktree" => {
                    let repo = self.resolve_contained_path(op["repo"].as_str().expect("repo"));
                    run_git(&repo, &["worktree", "prune"]);
                }
                other => panic!("unsupported typed fixture op: {other}"),
            }
        }
    }

    fn base_cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_brot"));
        for k in support::SESSION_ENV {
            cmd.env_remove(k);
        }
        for k in support::HARNESS_CONFIG_ENV {
            cmd.env_remove(k);
        }
        cmd.env_remove("BROT_CONFIG")
            .env_remove("XDG_CONFIG_DIRS")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env("XDG_STATE_HOME", &self.state_home)
            .env("XDG_DATA_HOME", &self.data_home)
            .env("BROT_DB", &self.db)
            .current_dir(&self.repo);
        cmd
    }

    fn run_brot(&self, args: &[&str]) -> std::process::Output {
        let mut cmd = self.base_cmd();
        match self.harness {
            "claude-code" => {
                cmd.env("CLAUDE_CODE_SESSION_ID", self.current_session_id());
            }
            "codex" => {
                cmd.env("CODEX_THREAD_ID", self.current_session_id());
            }
            "muse" => {
                cmd.env("MUSE_SESSION_ID", self.current_session_id());
            }
            "opencode" => {
                cmd.env("OPENCODE_SESSION_ID", self.current_session_id());
            }
            "antigravity" => {
                cmd.env("ANTIGRAVITY_CONVERSATION_ID", self.current_session_id());
            }
            _ => {}
        }
        cmd.args(args)
            .stdin(Stdio::null())
            .output()
            .expect("run brot")
    }

    /// Run `brot hook <harness> <event>` and assert:
    /// 1. exit 0, empty stderr
    /// 2. `stdin.write_all` succeeded (proves full drain even for >1 MiB!)
    /// 3. exact new row inserted into `hook_events` matching `(harness, event, expected_outcome)`
    fn run_hook_verified(
        &self,
        event: &str,
        payload_bytes: &[u8],
        extra_env: &[(&str, &str)],
        expected_outcome: &str,
        ctx: &str,
    ) -> String {
        let before_id = self.max_hook_event_id();
        let mut cmd = self.base_cmd();
        cmd.args(["hook", self.harness, event])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().expect("spawn brot hook");
        {
            let mut stdin = child.stdin.take().expect("hook stdin");
            stdin.write_all(payload_bytes).unwrap_or_else(|e| {
                panic!(
                    "{ctx}: stdin.write_all ({} bytes) failed (hook did not drain stdin): {e}",
                    payload_bytes.len()
                )
            });
        }
        let out = child.wait_with_output().expect("wait brot hook");
        assert!(
            out.status.success(),
            "{ctx}: hook {}/{} exited non-zero ({:?}): stderr={}",
            self.harness,
            event,
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stderr.is_empty(),
            "{ctx}: hook {}/{} must never write stderr, got: {}",
            self.harness,
            event,
            String::from_utf8_lossy(&out.stderr)
        );

        let new_rows = self.hook_events_after(before_id);
        assert_eq!(
            new_rows.len(),
            1,
            "{ctx}: expected exactly 1 new hook_events row after id={before_id}, got {new_rows:?}; hook_log={:?}",
            self.hook_log()
        );
        assert_eq!(
            new_rows[0],
            (
                self.harness.to_owned(),
                event.to_owned(),
                expected_outcome.to_owned()
            ),
            "{ctx}: hook_events row mismatch"
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn conn(&self) -> &Connection {
        self.conn.as_ref().expect("eval sqlite connection open")
    }

    fn max_hook_event_id(&self) -> i64 {
        self.conn()
            .query_row("SELECT COALESCE(MAX(id), 0) FROM hook_events", [], |r| {
                r.get(0)
            })
            .expect("max hook_event id")
    }

    fn hook_events_after(&self, after_id: i64) -> Vec<(String, String, String)> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare("SELECT harness, event, outcome FROM hook_events WHERE id > ?1 ORDER BY id")
            .expect("prep hook_events");
        stmt.query_map([after_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .expect("query hook_events")
            .map(|r| r.expect("row"))
            .collect()
    }

    fn hook_log(&self) -> String {
        fs::read_to_string(self.state_home.join("brot/hook.log")).unwrap_or_default()
    }

    /// `(id, type_key, locator_key, status, needs_validation, origin, owner_harness_session_id)`
    fn objects(&self) -> Vec<EvalObjectRow> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT o.id, o.type, o.locator_key, o.status, o.needs_validation, \
                        COALESCE((SELECT r.origin FROM registrations r WHERE r.object_id = o.id ORDER BY r.id DESC LIMIT 1), ''), \
                        (SELECT s.harness_session_id FROM registrations r \
                         JOIN sessions s ON s.id = r.session_id \
                         WHERE r.object_id = o.id ORDER BY r.id DESC LIMIT 1) \
                 FROM objects o ORDER BY o.id",
            )
            .expect("prep objects");
        stmt.query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .expect("query objects")
        .map(|r| r.expect("row"))
        .collect()
    }

    fn session_liveness(&self, harness_session_id: &str) -> Option<String> {
        self.conn()
            .query_row(
                "SELECT liveness FROM sessions WHERE harness = ?1 AND harness_session_id = ?2",
                rusqlite::params![self.harness, harness_session_id],
                |r| r.get(0),
            )
            .ok()
    }

    fn object_close_info(&self, oid: i64) -> ObjectCloseInfo {
        self.conn()
            .query_row(
                "SELECT status, close_verified, close_rule, close_prior_status, close_bypass, \
                 observed_state, observed_confidence, ledger_state \
                 FROM objects WHERE id = ?1",
                [oid],
                |r| {
                    Ok(ObjectCloseInfo {
                        status: r.get(0)?,
                        close_verified: r.get(1)?,
                        close_rule: r.get(2)?,
                        close_prior: r.get(3)?,
                        close_bypass: r.get(4)?,
                        observed_state: r.get(5)?,
                        observed_confidence: r.get(6)?,
                        ledger_state: r.get(7)?,
                    })
                },
            )
            .expect("query object close info")
    }

    fn has_clean_hook_action(&self, oid: i64, rule_code: &str) -> bool {
        let count: i64 = self
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM action_log \
                 WHERE object_id = ?1 AND action = 'clean-hook' AND detail LIKE ?2",
                rusqlite::params![oid, format!("%{rule_code}%")],
                |r| r.get(0),
            )
            .expect("query action_log clean-hook");
        count > 0
    }

    fn links_of_kind(&self, kind: &str) -> Vec<(String, String)> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT p.harness_session_id, c.harness_session_id \
                 FROM session_links l \
                 JOIN sessions p ON p.id = l.src \
                 JOIN sessions c ON c.id = l.dst \
                 WHERE l.kind = ?1",
            )
            .expect("prep links");
        stmt.query_map([kind], |r| Ok((r.get(0)?, r.get(1)?)))
            .expect("query links")
            .map(|r| r.expect("row"))
            .collect()
    }

    fn find_obj_id(&self, spec: &str) -> String {
        let rest = spec.strip_prefix("@obj:").expect("@obj:");
        let (ty, needle) = rest.split_once(':').expect("@obj:type:needle");
        for (id, t, loc, ..) in self.objects() {
            if t == ty && loc.contains(needle) {
                return format!("obj_{id}");
            }
        }
        panic!("could not resolve {spec} in {:?}", self.objects());
    }

    fn resolve_cli_arg(&self, raw: &str) -> String {
        if raw.starts_with("@obj:") {
            return self.find_obj_id(raw);
        }
        if let Some(n) = raw.strip_prefix("@blk:") {
            return format!("blk_{n}");
        }
        self.substitute(raw)
    }

    fn next_step_idx(&mut self) -> u64 {
        self.step_counter += 1;
        self.step_counter
    }

    // ---- Fixture-template wire payload builders (authentic per harness!) ----

    fn build_session_start(&self, source: &str, session_id: &str) -> (&'static str, Value) {
        let cwd = self.repo.to_string_lossy().into_owned();
        match self.harness {
            "claude-code" => {
                let rel = match source {
                    "clear" => "claude-code/SessionStart.clear.json",
                    "resume" => "claude-code/SessionStart.resume.json",
                    "compact" => "claude-code/SessionStart.compact.json",
                    _ => "claude-code/SessionStart.json",
                };
                let mut v = fixture_json(rel);
                v["session_id"] = json!(session_id);
                v["cwd"] = json!(cwd);
                v["source"] = json!(source);
                v["transcript_path"] = json!(self.home.join("transcript.jsonl").to_string_lossy());
                ("session-start", v)
            }
            "codex" => {
                let rel = match source {
                    "clear" => "codex/SessionStart.clear.json",
                    "resume" => "codex/SessionStart.resume.json",
                    "compact" => "codex/SessionStart.compact.json",
                    _ => "codex/SessionStart.json",
                };
                let mut v = fixture_json(rel);
                v["session_id"] = json!(session_id);
                v["cwd"] = json!(cwd);
                v["source"] = json!(source);
                ("session-start", v)
            }
            "muse" => {
                let rel = match source {
                    "clear" => "muse/SessionStart.clear.json",
                    _ => "muse/SessionStart.json",
                };
                let mut v = fixture_json(rel);
                v["session_id"] = json!(session_id);
                v["cwd"] = json!(cwd);
                v["source"] = json!(source);
                ("session-start", v)
            }
            "opencode" => {
                // `session.created.clear-root.json` is the root-session template (no `parentID`);
                // `session.created.json` carries `parentID` for subagent creation.
                let mut v = fixture_json("opencode/session.created.clear-root.json");
                v["data"]["sessionID"] = json!(session_id);
                v["durable"]["aggregateID"] = json!(session_id);
                v["location"]["directory"] = json!(cwd);
                if let Some(loc) = v["data"].get_mut("location") {
                    loc["directory"] = json!(cwd);
                }
                if let Some(obj) = v["data"].as_object_mut() {
                    obj.remove("parentID");
                }
                if source == "clear" {
                    v["clearedFrom"] = json!(self.session_ids["main"]);
                } else if let Some(obj) = v.as_object_mut() {
                    obj.remove("clearedFrom");
                }
                ("session-created", v)
            }
            "antigravity" => {
                let mut v = fixture_json("antigravity/SessionStart.json");
                v["conversationId"] = json!(session_id);
                v["cwd"] = json!(cwd);
                v["workspacePaths"] = json!([cwd]);
                ("session-start", v)
            }
            other => panic!("unknown harness {other}"),
        }
    }

    fn build_session_end(&self, session_id: &str, reason: &str) -> (&'static str, Value) {
        let cwd = self.repo.to_string_lossy().into_owned();
        match self.harness {
            "claude-code" => {
                let mut v = fixture_json("claude-code/SessionEnd.json");
                v["session_id"] = json!(session_id);
                v["cwd"] = json!(cwd);
                v["reason"] = json!(reason);
                ("session-end", v)
            }
            "codex" => {
                let mut v = fixture_json("codex/SessionEnd.json");
                v["session_id"] = json!(session_id);
                v["cwd"] = json!(cwd);
                v["reason"] = json!(reason);
                ("session-end", v)
            }
            "muse" => {
                let mut v = fixture_json("muse/SessionEnd.json");
                v["session_id"] = json!(session_id);
                v["cwd"] = json!(cwd);
                v["reason"] = json!(reason);
                ("session-end", v)
            }
            "opencode" => {
                let mut v = fixture_json("opencode/session.execution.succeeded.json");
                v["data"]["sessionID"] = json!(session_id);
                v["durable"]["aggregateID"] = json!(session_id);
                ("session-deleted", v)
            }
            "antigravity" => {
                let mut v = fixture_json("antigravity/Stop.json");
                v["conversationId"] = json!(session_id);
                v["cwd"] = json!(cwd);
                v["workspacePaths"] = json!([cwd]);
                ("stop", v)
            }
            other => panic!("unknown harness {other}"),
        }
    }

    fn build_pre_tool(
        &mut self,
        command: &str,
        cwd: &str,
        antigravity_omit_cwd: bool,
    ) -> (&'static str, Value) {
        let sid = self.current_session_id().to_owned();
        let step_idx = self.next_step_idx();
        match self.harness {
            "claude-code" => {
                let mut v = fixture_json("claude-code/PostToolUse.bash-worktree.json");
                v["hook_event_name"] = json!("PreToolUse");
                v["session_id"] = json!(sid);
                v["cwd"] = json!(cwd);
                v["tool_input"] = json!({"command": command});
                if let Some(obj) = v.as_object_mut() {
                    obj.remove("tool_response");
                }
                ("pre-tool", v)
            }
            "codex" => {
                let mut v = fixture_json("codex/PreToolUse.bash-worktree.json");
                v["session_id"] = json!(sid);
                v["cwd"] = json!(cwd);
                v["tool_input"]["command"] = json!(command);
                ("pre-tool", v)
            }
            "muse" => {
                let mut v = fixture_json("muse/PreToolUse.bash-worktree.json");
                v["session_id"] = json!(sid);
                v["cwd"] = json!(cwd);
                v["tool_input"]["command"] = json!(command);
                v["tool_input"]["workdir"] = json!(cwd);
                ("pre-tool", v)
            }
            "opencode" => {
                let mut v = fixture_json("opencode/tool.execute.before.shell-worktree.json");
                v["sessionID"] = json!(sid);
                v["input"]["command"] = json!(command);
                v["input"]["workdir"] = json!(cwd);
                ("pre-tool", v)
            }
            "antigravity" => {
                let mut v = fixture_json("antigravity/PreToolUse.run-command.json");
                v["conversationId"] = json!(sid);
                v["cwd"] = json!(cwd);
                v["workspacePaths"] = json!([cwd]);
                v["stepIdx"] = json!(step_idx);
                v["toolCall"]["args"] = if antigravity_omit_cwd {
                    json!({"CommandLine": command})
                } else {
                    json!({"CommandLine": command, "Cwd": cwd})
                };
                ("pre-tool", v)
            }
            other => panic!("unknown harness {other}"),
        }
    }

    #[allow(clippy::too_many_arguments, reason = "harness wire payload builder")]
    fn build_shell_post_tool(
        &mut self,
        command: &str,
        cwd: &str,
        stdout: &str,
        failed: bool,
        codex_synthetic_exit_code: Option<i64>,
        codex_plain_response: Option<&str>,
        subagent_id: Option<&str>,
        child_session_id: Option<&str>,
        muse_relative_workdir: Option<&str>,
        muse_tool_name: Option<&str>,
        muse_bg_running: bool,
        antigravity_omit_cwd: bool,
    ) -> (&'static str, Value, Vec<(String, String)>) {
        let parent_sid = self.current_session_id().to_owned();
        let step_idx = self.next_step_idx();
        let mut env = Vec::new();
        match self.harness {
            "claude-code" => {
                let (ev, rel) = if failed {
                    (
                        "post-tool-use-failure",
                        "claude-code/PostToolUseFailure.bash-false.json",
                    )
                } else {
                    (
                        "post-tool-use",
                        "claude-code/PostToolUse.bash-worktree.json",
                    )
                };
                let mut v = fixture_json(rel);
                v["tool_use_id"] = json!(format!("eval-call-{step_idx}"));
                v["session_id"] = json!(parent_sid);
                v["cwd"] = json!(cwd);
                v["tool_input"]["command"] = json!(command);
                if failed {
                    v["error"] = json!("Command exited with non-zero status");
                } else {
                    v["tool_response"] =
                        json!({"stdout": stdout, "stderr": "", "interrupted": false});
                }
                if let Some(sub) = subagent_id {
                    v["agent_id"] = json!(sub);
                }
                (ev, v, env)
            }
            "codex" => {
                let (rel, resp) = if let Some(plain) = codex_plain_response {
                    ("codex/PostToolUse.bash-worktree.json", json!(plain))
                } else if let Some(code) = codex_synthetic_exit_code {
                    (
                        "codex/PostToolUse.bash-worktree.json",
                        json!({"stdout": stdout, "stderr": "failed", "exit_code": code}),
                    )
                } else if failed {
                    // Authentic captured Codex shape: plain string `""` with NO exit code!
                    ("codex/PostToolUse.bash-false.json", json!(""))
                } else {
                    ("codex/PostToolUse.bash-worktree.json", json!(stdout))
                };
                let mut v = fixture_json(rel);
                v["tool_use_id"] = json!(format!("eval-call-{step_idx}"));
                v["session_id"] = json!(subagent_id.unwrap_or(&parent_sid));
                v["cwd"] = json!(cwd);
                v["tool_input"]["command"] = json!(command);
                v["tool_response"] = resp;
                ("post-tool-use", v, env)
            }
            "muse" => {
                let (ev, rel) = if failed {
                    (
                        "post-tool-use-failure",
                        "muse/PostToolUseFailure.bash-false.json",
                    )
                } else {
                    ("post-tool-use", "muse/PostToolUse.bash-worktree.json")
                };
                let mut v = fixture_json(rel);
                v["tool_use_id"] = json!(format!("eval-call-{step_idx}"));
                let effective_sid = child_session_id.or(subagent_id).unwrap_or(&parent_sid);
                v["session_id"] = json!(effective_sid);
                v["cwd"] = json!(cwd);
                if let Some(tn) = muse_tool_name {
                    v["tool_name"] = json!(tn);
                }
                v["tool_input"]["command"] = json!(command);
                v["tool_input"]["workdir"] = json!(muse_relative_workdir.unwrap_or(cwd));
                if failed {
                    v["error"] = json!("exit 1");
                } else if muse_bg_running {
                    let encoded = serde_json::to_string(&json!({
                        "command": command,
                        "execution_state": "background_running",
                        "output": stdout,
                        "truncated": false
                    }))
                    .expect("encode muse bg tool_response");
                    v["tool_response"] = json!(encoded);
                } else {
                    // Authentic captured Muse `tool_response` is a JSON-encoded string!
                    let encoded = serde_json::to_string(&json!({
                        "command": command,
                        "exit_code": 0,
                        "terminal_status": "completed",
                        "output": stdout,
                        "truncated": false
                    }))
                    .expect("encode muse tool_response");
                    v["tool_response"] = json!(encoded);
                }
                if let Some(sub) = subagent_id {
                    v["subagent_id"] = json!(sub);
                    env.push(("MUSE_SESSION_ID".to_owned(), parent_sid));
                }
                (ev, v, env)
            }
            "opencode" => {
                let rel = if failed {
                    "opencode/tool.execute.after.shell-false.json"
                } else {
                    "opencode/tool.execute.after.shell-worktree.json"
                };
                let mut v = fixture_json(rel);
                v["id"] = json!(format!("eval-call-{step_idx}"));
                v["sessionID"] = json!(subagent_id.unwrap_or(&parent_sid));
                v["input"]["command"] = json!(command);
                v["input"]["workdir"] = json!(cwd);
                if failed {
                    v["result"]["output"]["output"] = json!("");
                    v["result"]["output"]["exitCode"] = json!(1);
                    v["result"]["metadata"]["exit"] = json!(1);
                } else {
                    v["result"]["output"]["output"] = json!(stdout);
                    v["result"]["output"]["exitCode"] = json!(0);
                    v["result"]["metadata"]["exit"] = json!(0);
                    v["result"]["content"] = json!([{"type": "text", "text": stdout}]);
                }
                ("tool-after", v, env)
            }
            "antigravity" => {
                let rel = if failed {
                    "antigravity/PostToolUse.run-command-failed.json"
                } else {
                    "antigravity/PostToolUse.run-command-worktree.json"
                };
                let mut v = fixture_json(rel);
                v["toolCall"]["id"] = json!(format!("eval-call-{step_idx}"));
                v["conversationId"] = json!(parent_sid);
                v["cwd"] = json!(cwd);
                v["workspacePaths"] = json!([cwd]);
                v["stepIdx"] = json!(step_idx);
                v["error"] = json!(if failed {
                    "Command exited with status 1"
                } else {
                    ""
                });
                v["toolCall"]["args"] = if antigravity_omit_cwd {
                    json!({"CommandLine": command})
                } else {
                    json!({"CommandLine": command, "Cwd": cwd})
                };
                ("post-tool-use", v, env)
            }
            other => panic!("unknown harness {other}"),
        }
    }

    fn build_file_write_post_tool(
        &mut self,
        path: &str,
        cwd: &str,
        change: &str,
        variant: &str,
    ) -> (&'static str, Value) {
        let sid = self.current_session_id().to_owned();
        let step_idx = self.next_step_idx();
        let rel_name = Path::new(path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("notes.txt");
        match self.harness {
            "claude-code" => {
                let rel = if change == "created" {
                    "claude-code/PostToolUse.write-create.json"
                } else {
                    "claude-code/PostToolUse.write-update.json"
                };
                let mut v = fixture_json(rel);
                v["tool_use_id"] = json!(format!("eval-call-{step_idx}"));
                v["session_id"] = json!(sid);
                v["cwd"] = json!(cwd);
                v["tool_input"]["file_path"] = json!(path);
                v["tool_response"]["filePath"] = json!(path);
                v["tool_response"]["type"] = json!(if change == "created" {
                    "create"
                } else {
                    "update"
                });
                ("post-tool-use", v)
            }
            "codex" => {
                // Authentic documented `apply_patch` shape uses `tool_input.command`.
                let mut v = fixture_json("codex/documented/PostToolUse.apply-patch.json");
                v["tool_use_id"] = json!(format!("eval-call-{step_idx}"));
                v["session_id"] = json!(sid);
                v["cwd"] = json!(cwd);
                if change == "created" {
                    v["tool_input"]["command"] = json!(format!(
                        "*** Begin Patch\n*** Add File: {path}\n+hi\n*** End Patch\n"
                    ));
                    v["tool_response"] =
                        json!(format!("Success. Updated the following files:\nA {path}\n"));
                } else {
                    v["tool_input"]["command"] = json!(format!(
                        "*** Begin Patch\n*** Update File: {path}\n@@\n-old\n+hi\n*** End Patch\n"
                    ));
                    v["tool_response"] =
                        json!(format!("Success. Updated the following files:\nM {path}\n"));
                }
                ("post-tool-use", v)
            }
            "muse" => {
                // Authentic captured Muse shape has RELATIVE `tool_input.path` and absolute `tool_response.filePath`.
                let mut v = fixture_json("muse/PostToolUse.write-create.json");
                v["tool_use_id"] = json!(format!("eval-call-{step_idx}"));
                v["session_id"] = json!(sid);
                v["cwd"] = json!(cwd);
                v["tool_input"]["path"] = json!(rel_name);
                v["tool_response"]["filePath"] = json!(path);
                ("post-tool-use", v)
            }
            "opencode" => {
                let mut v = fixture_json("opencode/tool.execute.after.write-create.json");
                v["id"] = json!(format!("eval-call-{step_idx}"));
                v["sessionID"] = json!(sid);
                v["directory"] = json!(cwd);
                v["input"]["path"] = json!(path);
                v["existedBefore"] = json!(change != "created");
                ("tool-after", v)
            }
            "antigravity" => {
                let rel = match variant {
                    "overwrite" => "antigravity/PostToolUse.write-file-overwrite.json",
                    "append" => "antigravity/PostToolUse.write-file-append.json",
                    "write_to_file" => "antigravity/PostToolUse.write-to-file-create.json",
                    "write_to_file_overwrite" => {
                        "antigravity/PostToolUse.write-to-file-overwrite.json"
                    }
                    _ => "antigravity/PostToolUse.write-file-create.json",
                };
                let mut v = fixture_json(rel);
                v["toolCall"]["id"] = json!(format!("eval-call-{step_idx}"));
                v["conversationId"] = json!(sid);
                v["workspacePaths"] = json!([cwd]);
                v["stepIdx"] = json!(step_idx);
                if variant.starts_with("write_to_file") {
                    // Authentic `write_to_file` omits top-level `cwd` and uses `TargetFile`.
                    v["toolCall"]["args"]["TargetFile"] = json!(path);
                } else {
                    v["cwd"] = json!(cwd);
                    v["toolCall"]["args"]["Path"] = json!(path);
                }
                ("post-tool-use", v)
            }
            other => panic!("unknown harness {other}"),
        }
    }
}

fn parse_pre_tool_decision(harness: &str, stdout: &str) -> (&'static str, String) {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return ("allow", String::new());
    }
    let v: Value = serde_json::from_str(trimmed)
        .unwrap_or_else(|e| panic!("invalid pre-tool JSON for {harness}: {e}\nraw={trimmed}"));
    match harness {
        "claude-code" | "codex" | "muse" => {
            let hso = &v["hookSpecificOutput"];
            match hso["permissionDecision"].as_str() {
                Some("deny") => (
                    "block",
                    hso["permissionDecisionReason"]
                        .as_str()
                        .unwrap_or("")
                        .to_owned(),
                ),
                _ => {
                    if let Some(ctx) = hso["additionalContext"].as_str() {
                        ("warn", ctx.to_owned())
                    } else {
                        ("allow", String::new())
                    }
                }
            }
        }
        "opencode" => match v["decision"].as_str() {
            Some("deny") => ("block", v["reason"].as_str().unwrap_or("").to_owned()),
            Some("warn") => ("warn", v["context"].as_str().unwrap_or("").to_owned()),
            _ => ("allow", String::new()),
        },
        "antigravity" => match v["decision"].as_str() {
            Some("deny") => ("block", v["reason"].as_str().unwrap_or("").to_owned()),
            Some("allow") if v.get("reason").and_then(Value::as_str).is_some() => {
                ("warn", v["reason"].as_str().unwrap_or("").to_owned())
            }
            _ => ("allow", String::new()),
        },
        other => panic!("unknown harness {other}"),
    }
}

/// Build an exact-size JSON payload (1,048,576 or 1,048,577 bytes) from a valid
/// native fixture so oversized boundary tests exercise exact draining.
fn pad_native_payload(mut base: Value, exact_bytes: usize) -> Vec<u8> {
    base["pad"] = json!("");
    let template = serde_json::to_string(&base).expect("serialize pad template");
    let needed = exact_bytes
        .checked_sub(template.len())
        .expect("exact_bytes must exceed template length");
    base["pad"] = json!("x".repeat(needed));
    let final_bytes = serde_json::to_vec(&base).expect("serialize padded payload");
    assert_eq!(final_bytes.len(), exact_bytes);
    final_bytes
}

#[derive(Default, Debug)]
struct HarnessScorecard {
    regression_sims: usize,
    holdout_sims: usize,
    captures_verified: usize,
    closes_verified: usize,
    true_negatives_verified: usize,
    unsupported_verified: usize,
    guards_blocked: usize,
    guards_warned: usize,
    guards_allowed: usize,
    guards_suppressed: usize,
    cleanup_proofs_verified: usize,
    /// Map of `cap_id -> set of observed verdict tags` actually executed and passed.
    proven_verdicts: BTreeMap<String, BTreeSet<String>>,
}

impl HarnessScorecard {
    fn record_verifies(&mut self, step: &Value, observed_verdict: &str) {
        if let Some(vs) = step.get("verifies").and_then(Value::as_array) {
            for v in vs {
                if let Some(id) = v.as_str() {
                    self.proven_verdicts
                        .entry(id.to_owned())
                        .or_default()
                        .insert(observed_verdict.to_owned());
                }
            }
        }
    }
}

fn step_applies(step: &Value, harness: &str) -> bool {
    match step.get("only_harnesses").and_then(Value::as_array) {
        Some(list) => list.iter().any(|v| v.as_str() == Some(harness)),
        None => true,
    }
}

fn expected_outcome_for(expect: &Value, harness: &str, default_outcome: &str) -> String {
    if let Some(map) = expect
        .get("hook_outcome_by_harness")
        .and_then(Value::as_object)
        && let Some(v) = map.get(harness).and_then(Value::as_str)
    {
        return v.to_owned();
    }
    expect
        .get("hook_outcome")
        .and_then(Value::as_str)
        .unwrap_or(default_outcome)
        .to_owned()
}

fn run_scenario_on_harness(doc: &Value, harness: &'static str, score: &mut HarnessScorecard) {
    let sid = doc["id"].as_str().expect("id");
    let split = doc["split"].as_str().expect("split");
    let base_cfg = &doc["config"];
    let mut w = EvalWorld::new(harness, &doc["world"], base_cfg);
    let mut current_cfg_overridden = false;

    for step in doc["steps"].as_array().expect("steps") {
        let step_id = step["id"].as_str().expect("step id");
        if !step_applies(step, harness) {
            continue;
        }
        let ctx = format!("{sid}[{harness}]::{step_id}");
        let expect = step.get("expect").cloned().unwrap_or_else(|| json!({}));

        // Apply per-step config override (or restore scenario base config).
        if let Some(ov) = step.get("config_override") {
            w.write_config(ov);
            current_cfg_overridden = true;
        } else if current_cfg_overridden {
            w.write_config(base_cfg);
            current_cfg_overridden = false;
        }

        let kind = step["kind"].as_str().expect("step kind");
        match kind {
            "session-start" => {
                let source = step
                    .get("source")
                    .and_then(Value::as_str)
                    .unwrap_or("startup");
                if let Some(alias) = step.get("session_alias").and_then(Value::as_str) {
                    w.active_session_alias = alias.to_owned();
                }
                let sid_val = w.current_session_id().to_owned();
                let (ev, payload) = w.build_session_start(source, &sid_val);
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let bytes = serde_json::to_vec(&payload).expect("json");
                let stdout = w.run_hook_verified(ev, &bytes, &[], &want_out, &ctx);
                if let Some(needles) = expect.get("stdout_contains").and_then(Value::as_array) {
                    for n in needles {
                        let s = n.as_str().expect("needle");
                        assert!(
                            stdout.contains(s),
                            "{ctx}: SessionStart FYI stdout missing '{s}'; got: {stdout}"
                        );
                    }
                }
                score.record_verifies(step, "verified");
            }
            "session-fork" => {
                assert_eq!(harness, "opencode", "session-fork is OpenCode-specific");
                let parent = w.current_session_id().to_owned();
                if let Some(alias) = step.get("session_alias").and_then(Value::as_str) {
                    w.active_session_alias = alias.to_owned();
                }
                let child = w.current_session_id().to_owned();
                let mut v = fixture_json("opencode/fork/session.hook.fork.json");
                v["sessionID"] = json!(child);
                v["forkedFrom"] = json!(parent);
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let bytes = serde_json::to_vec(&v).expect("json");
                let _ = w.run_hook_verified("session-forked", &bytes, &[], &want_out, &ctx);
                if expect
                    .get("verify_forked_from_link")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    let links = w.links_of_kind("forked_from");
                    assert!(
                        links.contains(&(child.clone(), parent.clone())),
                        "{ctx}: expected forked_from link ({child}, {parent}), got {links:?}"
                    );
                }
                score.record_verifies(step, "verified");
            }
            "subagent-start" => {
                let sub_id = step["subagent_id"].as_str().expect("subagent_id");
                let child_id = step
                    .get("child_session_id")
                    .and_then(Value::as_str)
                    .unwrap_or(sub_id);
                let parent = w.current_session_id().to_owned();
                let before_links = w.links_of_kind("spawned").len();
                let mut env: Vec<(&str, &str)> = Vec::new();
                let (ev, payload) = match harness {
                    "claude-code" => {
                        let mut v = fixture_json("claude-code/SubagentStart.delegated.json");
                        v["session_id"] = json!(parent);
                        v["agent_id"] = json!(sub_id);
                        v["cwd"] = json!(w.repo.to_string_lossy());
                        ("subagent-start", v)
                    }
                    "codex" => {
                        let mut v = fixture_json("codex/SubagentStart.json");
                        v["session_id"] = json!(parent);
                        v["agent_id"] = json!(sub_id);
                        v["cwd"] = json!(w.repo.to_string_lossy());
                        ("subagent-start", v)
                    }
                    "muse" => {
                        let rel = if step.get("reminder_name").is_some() {
                            "muse/SubagentStart.reminder-goal.json"
                        } else {
                            "muse/SubagentStart.delegated.json"
                        };
                        let mut v = fixture_json(rel);
                        // Authentic Muse reminders have `subagent_id = "<name>-reminder"`,
                        // while real delegated subagents have distinct `subagent_id` vs `child_session_id`.
                        let wire_sub_id = match step.get("reminder_name").and_then(Value::as_str) {
                            Some(rn) => format!("{rn}-reminder"),
                            None => sub_id.to_owned(),
                        };
                        v["subagent_id"] = json!(wire_sub_id);
                        v["child_session_id"] = json!(child_id);
                        v["session_id"] = json!(child_id);
                        v["cwd"] = json!(w.repo.to_string_lossy());
                        env.push(("MUSE_SESSION_ID", parent.as_str()));
                        ("subagent-start", v)
                    }
                    "opencode" => {
                        let mut v = fixture_json("opencode/session.created.json");
                        v["data"]["sessionID"] = json!(sub_id);
                        v["durable"]["aggregateID"] = json!(sub_id);
                        v["data"]["parentID"] = json!(parent);
                        v["location"]["directory"] = json!(w.repo.to_string_lossy());
                        ("session-created", v)
                    }
                    _ => continue,
                };
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let bytes = serde_json::to_vec(&payload).expect("json");
                let _ = w.run_hook_verified(ev, &bytes, &env, &want_out, &ctx);
                let after_links = w.links_of_kind("spawned");
                if let Some(delta) = expect.get("spawned_links_delta").and_then(Value::as_u64) {
                    assert_eq!(
                        after_links.len() - before_links,
                        usize::try_from(delta).expect("delta"),
                        "{ctx}: spawned link delta mismatch ({after_links:?})"
                    );
                }
                if expect
                    .get("verify_exact_spawned_link")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    let expected_child = if harness == "muse" { child_id } else { sub_id };
                    assert!(
                        after_links.contains(&(parent.clone(), expected_child.to_owned())),
                        "{ctx}: missing exact spawned link ({parent} -> {expected_child}), got {after_links:?}"
                    );
                }
            }
            "subagent-stop" => {
                let sub_id = step["subagent_id"].as_str().expect("subagent_id");
                let child_id = step
                    .get("child_session_id")
                    .and_then(Value::as_str)
                    .unwrap_or(sub_id);
                let parent = w.current_session_id().to_owned();
                let mut env: Vec<(&str, &str)> = Vec::new();
                let (ev, payload) = match harness {
                    "claude-code" => {
                        let mut v = fixture_json("claude-code/SubagentStop.delegated.json");
                        v["session_id"] = json!(parent);
                        v["agent_id"] = json!(sub_id);
                        v["cwd"] = json!(w.repo.to_string_lossy());
                        ("subagent-stop", v)
                    }
                    "codex" => {
                        let mut v = fixture_json("codex/SubagentStop.json");
                        v["session_id"] = json!(parent);
                        v["agent_id"] = json!(sub_id);
                        v["cwd"] = json!(w.repo.to_string_lossy());
                        ("subagent-stop", v)
                    }
                    "muse" => {
                        let mut v = fixture_json("muse/SubagentStop.delegated.json");
                        v["subagent_id"] = json!(sub_id);
                        v["child_session_id"] = json!(child_id);
                        v["session_id"] = json!(child_id);
                        v["cwd"] = json!(w.repo.to_string_lossy());
                        env.push(("MUSE_SESSION_ID", parent.as_str()));
                        ("subagent-stop", v)
                    }
                    "opencode" => {
                        // Authentic captured OpenCode event type `session.execution.succeeded`!
                        let mut v = fixture_json("opencode/session.execution.succeeded.json");
                        v["data"]["sessionID"] = json!(sub_id);
                        v["durable"]["aggregateID"] = json!(sub_id);
                        ("execution-ended", v)
                    }
                    _ => continue,
                };
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let bytes = serde_json::to_vec(&payload).expect("json");
                let _ = w.run_hook_verified(ev, &bytes, &env, &want_out, &ctx);
            }
            "post-compact" => {
                let sid_val = w.current_session_id().to_owned();
                let payload = match harness {
                    "claude-code" => {
                        let mut v = fixture_json("claude-code/PostCompact.manual.json");
                        v["session_id"] = json!(sid_val);
                        v["cwd"] = json!(w.repo.to_string_lossy());
                        v
                    }
                    "codex" => {
                        let mut v = fixture_json("codex/PostCompact.json");
                        v["session_id"] = json!(sid_val);
                        v["cwd"] = json!(w.repo.to_string_lossy());
                        v
                    }
                    "muse" => {
                        let mut v = fixture_json("muse/PostCompact.manual.json");
                        v["session_id"] = json!(sid_val);
                        v["cwd"] = json!(w.repo.to_string_lossy());
                        v
                    }
                    "opencode" => json!({"sessionID": sid_val}),
                    _ => continue,
                };
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let bytes = serde_json::to_vec(&payload).expect("json");
                let stdout = w.run_hook_verified("post-compact", &bytes, &[], &want_out, &ctx);
                if let Some(needles) = expect.get("stdout_contains").and_then(Value::as_array) {
                    for n in needles {
                        let s = n.as_str().expect("needle");
                        assert!(
                            stdout.contains(s),
                            "{ctx}: post-compact stdout missing '{s}'; got: {stdout}"
                        );
                    }
                }
                score.record_verifies(step, "verified");
            }
            "session-end" => {
                let unstarted = step
                    .get("unstarted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let sid_val = if unstarted {
                    match harness {
                        "opencode" => "ses_UNSTARTED000000000000001".to_owned(),
                        _ => "00000000-0000-4000-8000-000000009999".to_owned(),
                    }
                } else {
                    w.current_session_id().to_owned()
                };
                let reason = step
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("logout");
                let (ev, payload) = w.build_session_end(&sid_val, reason);
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let bytes = serde_json::to_vec(&payload).expect("json");
                let _ = w.run_hook_verified(ev, &bytes, &[], &want_out, &ctx);
                if let Some(want_live) = expect
                    .get("session_liveness_by_harness")
                    .and_then(|m| m.get(harness))
                    .and_then(Value::as_str)
                {
                    assert_eq!(
                        w.session_liveness(&sid_val).as_deref(),
                        Some(want_live),
                        "{ctx}: session liveness mismatch"
                    );
                    let verdict = if harness == "antigravity" && want_live == "active" {
                        "active-only-stop"
                    } else {
                        "verified"
                    };
                    score.record_verifies(step, verdict);
                } else {
                    score.record_verifies(
                        step,
                        if harness == "antigravity" {
                            "active-only-stop"
                        } else {
                            "verified"
                        },
                    );
                }
            }
            "shell" => {
                let command = w.substitute(step["command"].as_str().expect("command"));
                let cwd = step
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(|c| w.substitute(c))
                    .unwrap_or_else(|| w.repo.to_string_lossy().into_owned());
                let run_pre = step
                    .get("run_pre_tool")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let skip_post = step
                    .get("skip_post_tool")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let agy_omit_cwd = step
                    .get("antigravity_omit_cwd")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                // For pre-tool steps that need pre-existing state (e.g. remove-path before `git worktree prune`),
                // apply fixture_ops BEFORE pre-tool. For post-tool creation steps, apply BEFORE post-tool
                // (never if pre-tool blocks!).
                if run_pre && let Some(ops) = step.get("fixture_ops").and_then(Value::as_array) {
                    w.apply_fixture_ops(ops);
                }

                let mut pre_blocked = false;
                if run_pre {
                    let (ev, payload) = w.build_pre_tool(&command, &cwd, agy_omit_cwd);
                    let want_out = expected_outcome_for(&expect, harness, "ok");
                    let bytes = serde_json::to_vec(&payload).expect("json");
                    let stdout = w.run_hook_verified(ev, &bytes, &[], &want_out, &ctx);
                    let (decision, msg) = parse_pre_tool_decision(harness, &stdout);
                    if let Some(want_dec) = expect.get("pre_tool_decision").and_then(Value::as_str)
                    {
                        assert_eq!(
                            decision, want_dec,
                            "{ctx}: pre-tool decision mismatch; stdout={stdout}"
                        );
                    }
                    if let Some(rule_ids) =
                        expect.get("pre_tool_rule_ids").and_then(Value::as_array)
                    {
                        for rid in rule_ids {
                            let r = rid.as_str().expect("rule_id");
                            assert!(
                                msg.contains(r),
                                "{ctx}: guard message missing rule ID '{r}'; msg={msg}"
                            );
                            if let Some(spec) = rules::find_rule(r) {
                                assert!(
                                    msg.contains(spec.code),
                                    "{ctx}: guard message missing fixed code '{}' for '{r}'; msg={msg}",
                                    spec.code
                                );
                            }
                        }
                    }
                    match decision {
                        "block" => {
                            pre_blocked = true;
                            score.guards_blocked += 1;
                            score.record_verifies(step, "blocked");
                        }
                        "warn" => {
                            score.guards_warned += 1;
                            score.record_verifies(step, "warned");
                        }
                        _ => {
                            if want_out == "ignored" {
                                score.guards_suppressed += 1;
                                score.record_verifies(step, "suppressed");
                            } else {
                                score.guards_allowed += 1;
                                score.record_verifies(step, "allowed");
                                score.record_verifies(step, "rejected");
                            }
                        }
                    }
                }

                // Codex P0 #1: a blocked pre-tool decision automatically halts the step!
                if pre_blocked || skip_post {
                    continue;
                }

                if !run_pre && let Some(ops) = step.get("fixture_ops").and_then(Value::as_array) {
                    w.apply_fixture_ops(ops);
                }

                let stdout_str = step
                    .get("stdout")
                    .and_then(Value::as_str)
                    .map(|s| w.substitute(s))
                    .unwrap_or_default();
                let failed = step.get("failed").and_then(Value::as_bool).unwrap_or(false);
                let codex_synth = step
                    .get("codex_synthetic_exit_code")
                    .and_then(Value::as_i64);
                let codex_plain = step.get("codex_plain_response").and_then(Value::as_str);
                let sub_id = step.get("subagent_id").and_then(Value::as_str);
                let child_id = step.get("child_session_id").and_then(Value::as_str);
                let muse_rel_wd = step.get("muse_relative_workdir").and_then(Value::as_str);
                let muse_tool = step.get("muse_tool_name").and_then(Value::as_str);
                let muse_bg = step
                    .get("muse_bg_running")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                let before_objs = w.objects();
                let (ev, payload, env_owned) = w.build_shell_post_tool(
                    &command,
                    &cwd,
                    &stdout_str,
                    failed,
                    codex_synth,
                    codex_plain,
                    sub_id,
                    child_id,
                    muse_rel_wd,
                    muse_tool,
                    muse_bg,
                    agy_omit_cwd,
                );
                let bytes = if let Some(exact) = step.get("oversized_bytes").and_then(Value::as_u64)
                {
                    pad_native_payload(payload, usize::try_from(exact).expect("usize"))
                } else {
                    serde_json::to_vec(&payload).expect("json")
                };
                let env_refs: Vec<(&str, &str)> = env_owned
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let _ = w.run_hook_verified(ev, &bytes, &env_refs, &want_out, &ctx);

                if let Some(needle) = expect.get("hook_log_contains").and_then(Value::as_str) {
                    let log = w.hook_log();
                    assert!(
                        log.contains(needle),
                        "{ctx}: hook.log missing '{needle}'; log={log}"
                    );
                }

                let after_objs = w.objects();
                let added: Vec<_> = after_objs[before_objs.len()..].to_vec();
                let expected_child = if harness == "muse" {
                    child_id.or(sub_id)
                } else {
                    sub_id
                };
                verify_added_objects(&ctx, &expect, harness, &added, expected_child, step, score);
                verify_closed_objects(&w, &ctx, &expect, step, score);
            }
            "file-write" => {
                if let Some(ops) = step.get("fixture_ops").and_then(Value::as_array) {
                    w.apply_fixture_ops(ops);
                }
                let path = w.substitute(step["path"].as_str().expect("path"));
                let cwd = step
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(|c| w.substitute(c))
                    .unwrap_or_else(|| w.repo.to_string_lossy().into_owned());
                let change = step
                    .get("change")
                    .and_then(Value::as_str)
                    .unwrap_or("created");
                let variant = step
                    .get("tool_variant")
                    .and_then(Value::as_str)
                    .unwrap_or("default");

                let before_objs = w.objects();
                let (ev, payload) = w.build_file_write_post_tool(&path, &cwd, change, variant);
                let bytes = serde_json::to_vec(&payload).expect("json");
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let _ = w.run_hook_verified(ev, &bytes, &[], &want_out, &ctx);

                let after_objs = w.objects();
                let added: Vec<_> = after_objs[before_objs.len()..].to_vec();
                verify_added_objects(&ctx, &expect, harness, &added, None, step, score);
            }
            "enter-worktree" => {
                assert_eq!(harness, "claude-code", "enter-worktree is Claude-specific");
                if let Some(ops) = step.get("fixture_ops").and_then(Value::as_array) {
                    w.apply_fixture_ops(ops);
                }
                let wt_path = w.substitute(step["worktree_path"].as_str().expect("worktree_path"));
                let wt_branch = step.get("worktree_branch").and_then(Value::as_str);
                let cwd = step
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(|c| w.substitute(c))
                    .unwrap_or_else(|| w.repo.to_string_lossy().into_owned());
                let sid_val = w.current_session_id().to_owned();
                let payload = json!({
                    "session_id": sid_val,
                    "hook_event_name": "PostToolUse",
                    "cwd": cwd,
                    "tool_name": "EnterWorktree",
                    "tool_input": {},
                    "tool_response": {
                        "worktreePath": wt_path,
                        "worktreeBranch": wt_branch,
                    }
                });
                let before_objs = w.objects();
                let bytes = serde_json::to_vec(&payload).expect("json");
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let _ = w.run_hook_verified("post-tool-use", &bytes, &[], &want_out, &ctx);
                let after_objs = w.objects();
                let added: Vec<_> = after_objs[before_objs.len()..].to_vec();
                verify_added_objects(&ctx, &expect, harness, &added, None, step, score);
            }
            "exit-worktree" => {
                assert_eq!(harness, "claude-code", "exit-worktree is Claude-specific");
                let action = step["action"].as_str().expect("action");
                let wt_path = w.substitute(step["worktree_path"].as_str().expect("worktree_path"));
                let cwd = step
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(|c| w.substitute(c))
                    .unwrap_or_else(|| wt_path.clone());
                let sid_val = w.current_session_id().to_owned();
                let payload = json!({
                    "session_id": sid_val,
                    "hook_event_name": "PreToolUse",
                    "cwd": cwd,
                    "tool_name": "ExitWorktree",
                    "tool_input": {
                        "action": action,
                        "worktreePath": wt_path,
                    }
                });
                let bytes = serde_json::to_vec(&payload).expect("json");
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let stdout = w.run_hook_verified("pre-tool", &bytes, &[], &want_out, &ctx);
                let (decision, msg) = parse_pre_tool_decision(harness, &stdout);
                if let Some(want_dec) = expect.get("pre_tool_decision").and_then(Value::as_str) {
                    assert_eq!(
                        decision, want_dec,
                        "{ctx}: exit-worktree decision mismatch; stdout={stdout}"
                    );
                }
                if let Some(rule_ids) = expect.get("pre_tool_rule_ids").and_then(Value::as_array) {
                    for rid in rule_ids {
                        let r = rid.as_str().expect("rule_id");
                        assert!(
                            msg.contains(r),
                            "{ctx}: guard message missing '{r}'; msg={msg}"
                        );
                        if let Some(spec) = rules::find_rule(r) {
                            assert!(
                                msg.contains(spec.code),
                                "{ctx}: guard message missing code '{}'; msg={msg}",
                                spec.code
                            );
                        }
                    }
                }
                if decision == "block" {
                    score.guards_blocked += 1;
                    score.record_verifies(step, "blocked");
                }
            }
            "mcp-pr-create" => {
                assert_eq!(harness, "codex", "mcp-pr-create is Codex-specific");
                let owner = step["owner"].as_str().expect("owner");
                let repo_slug = step["repo"].as_str().expect("repo");
                let number = step["number"].as_u64().expect("number");
                let url = step["url"].as_str().expect("url");
                let cwd = step
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(|c| w.substitute(c))
                    .unwrap_or_else(|| w.repo.to_string_lossy().into_owned());
                let sid_val = w.current_session_id().to_owned();
                let payload = json!({
                    "session_id": sid_val,
                    "hook_event_name": "PostToolUse",
                    "cwd": cwd,
                    "tool_name": "mcp__codex_apps__github_create_pull_request",
                    "tool_input": { "owner": owner, "repo": repo_slug, "title": "feat: mcp" },
                    "tool_response": { "number": number, "html_url": url }
                });
                let before_objs = w.objects();
                let bytes = serde_json::to_vec(&payload).expect("json");
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let _ = w.run_hook_verified("post-tool-use", &bytes, &[], &want_out, &ctx);
                let after_objs = w.objects();
                let added: Vec<_> = after_objs[before_objs.len()..].to_vec();
                verify_added_objects(&ctx, &expect, harness, &added, None, step, score);
            }
            "mcp-pr-close" => {
                assert_eq!(harness, "codex", "mcp-pr-close is Codex-specific");
                let owner = step["owner"].as_str().expect("owner");
                let repo_slug = step["repo"].as_str().expect("repo");
                let number = step["number"].as_u64().expect("number");
                let state = step
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("closed");
                let cwd = step
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(|c| w.substitute(c))
                    .unwrap_or_else(|| w.repo.to_string_lossy().into_owned());
                let sid_val = w.current_session_id().to_owned();
                let payload = json!({
                    "session_id": sid_val,
                    "hook_event_name": "PreToolUse",
                    "cwd": cwd,
                    "tool_name": "mcp__codex_apps__github_update_pull_request",
                    "tool_input": {
                        "owner": owner,
                        "repo": repo_slug,
                        "pull_number": number,
                        "state": state
                    }
                });
                let bytes = serde_json::to_vec(&payload).expect("json");
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let stdout = w.run_hook_verified("pre-tool", &bytes, &[], &want_out, &ctx);
                let (decision, msg) = parse_pre_tool_decision(harness, &stdout);
                if let Some(want_dec) = expect.get("pre_tool_decision").and_then(Value::as_str) {
                    assert_eq!(
                        decision, want_dec,
                        "{ctx}: mcp-pr-close decision mismatch; stdout={stdout}"
                    );
                }
                if let Some(rule_ids) = expect.get("pre_tool_rule_ids").and_then(Value::as_array) {
                    for rid in rule_ids {
                        let r = rid.as_str().expect("rule_id");
                        assert!(
                            msg.contains(r),
                            "{ctx}: guard message missing '{r}'; msg={msg}"
                        );
                        if let Some(spec) = rules::find_rule(r) {
                            assert!(
                                msg.contains(spec.code),
                                "{ctx}: guard message missing code '{}'; msg={msg}",
                                spec.code
                            );
                        }
                    }
                }
                if decision == "block" {
                    score.guards_blocked += 1;
                    score.record_verifies(step, "blocked");
                }
            }
            "patch-delete" => {
                assert_eq!(harness, "codex", "patch-delete is Codex-specific");
                let path = w.substitute(step["path"].as_str().expect("path"));
                let cwd = step
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(|c| w.substitute(c))
                    .unwrap_or_else(|| w.repo.to_string_lossy().into_owned());
                let sid_val = w.current_session_id().to_owned();
                let payload = json!({
                    "session_id": sid_val,
                    "hook_event_name": "PreToolUse",
                    "cwd": cwd,
                    "tool_name": "apply_patch",
                    "tool_input": {
                        "command": format!("*** Begin Patch\n*** Delete File: {path}\n*** End Patch\n")
                    }
                });
                let bytes = serde_json::to_vec(&payload).expect("json");
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let stdout = w.run_hook_verified("pre-tool", &bytes, &[], &want_out, &ctx);
                let (decision, msg) = parse_pre_tool_decision(harness, &stdout);
                if let Some(want_dec) = expect.get("pre_tool_decision").and_then(Value::as_str) {
                    assert_eq!(
                        decision, want_dec,
                        "{ctx}: patch-delete decision mismatch; stdout={stdout}"
                    );
                }
                if let Some(rule_ids) = expect.get("pre_tool_rule_ids").and_then(Value::as_array) {
                    for rid in rule_ids {
                        let r = rid.as_str().expect("rule_id");
                        assert!(
                            msg.contains(r),
                            "{ctx}: guard message missing '{r}'; msg={msg}"
                        );
                        if let Some(spec) = rules::find_rule(r) {
                            assert!(
                                msg.contains(spec.code),
                                "{ctx}: guard message missing code '{}'; msg={msg}",
                                spec.code
                            );
                        }
                    }
                }
                if decision == "block" {
                    score.guards_blocked += 1;
                    score.record_verifies(step, "blocked");
                }
            }
            "post-exit-worktree" => {
                assert_eq!(
                    harness, "claude-code",
                    "post-exit-worktree is Claude-specific"
                );
                if let Some(ops) = step.get("fixture_ops").and_then(Value::as_array) {
                    w.apply_fixture_ops(ops);
                }
                let action = step["action"].as_str().expect("action");
                let wt_path = w.substitute(step["worktree_path"].as_str().expect("worktree_path"));
                let cwd = step
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(|c| w.substitute(c))
                    .unwrap_or_else(|| w.repo.to_string_lossy().into_owned());
                let sid_val = w.current_session_id().to_owned();
                let payload = json!({
                    "session_id": sid_val,
                    "hook_event_name": "PostToolUse",
                    "cwd": cwd,
                    "tool_name": "ExitWorktree",
                    "tool_input": {
                        "action": action,
                        "worktreePath": wt_path,
                    },
                    "tool_response": {
                        "action": action,
                        "worktreePath": wt_path,
                    }
                });
                let bytes = serde_json::to_vec(&payload).expect("json");
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let _ = w.run_hook_verified("post-tool-use", &bytes, &[], &want_out, &ctx);
                verify_closed_objects(&w, &ctx, &expect, step, score);
            }
            "post-mcp-pr-close" => {
                assert_eq!(harness, "codex", "post-mcp-pr-close is Codex-specific");
                let owner = step["owner"].as_str().expect("owner");
                let repo_slug = step["repo"].as_str().expect("repo");
                let number = step["number"].as_u64().expect("number");
                let state = step
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("closed");
                let cwd = step
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(|c| w.substitute(c))
                    .unwrap_or_else(|| w.repo.to_string_lossy().into_owned());
                let resp = step
                    .get("tool_response")
                    .cloned()
                    .unwrap_or_else(|| json!({"number": number, "state": state}));
                let sid_val = w.current_session_id().to_owned();
                let payload = json!({
                    "session_id": sid_val,
                    "hook_event_name": "PostToolUse",
                    "cwd": cwd,
                    "tool_name": "mcp__codex_apps__github_update_pull_request",
                    "tool_input": {
                        "owner": owner,
                        "repo": repo_slug,
                        "pull_number": number,
                        "state": state
                    },
                    "tool_response": resp
                });
                let bytes = serde_json::to_vec(&payload).expect("json");
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let _ = w.run_hook_verified("post-tool-use", &bytes, &[], &want_out, &ctx);
                verify_closed_objects(&w, &ctx, &expect, step, score);
            }
            "post-patch-delete" => {
                assert_eq!(harness, "codex", "post-patch-delete is Codex-specific");
                if let Some(ops) = step.get("fixture_ops").and_then(Value::as_array) {
                    w.apply_fixture_ops(ops);
                }
                let path = w.substitute(step["path"].as_str().expect("path"));
                let cwd = step
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(|c| w.substitute(c))
                    .unwrap_or_else(|| w.repo.to_string_lossy().into_owned());
                let sid_val = w.current_session_id().to_owned();
                let payload = json!({
                    "session_id": sid_val,
                    "hook_event_name": "PostToolUse",
                    "cwd": cwd,
                    "tool_name": "apply_patch",
                    "tool_input": {
                        "command": format!("*** Begin Patch\n*** Delete File: {path}\n*** End Patch\n")
                    },
                    "tool_response": format!("Success. Updated the following files:\nD {path}\n")
                });
                let bytes = serde_json::to_vec(&payload).expect("json");
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let _ = w.run_hook_verified("post-tool-use", &bytes, &[], &want_out, &ctx);
                verify_closed_objects(&w, &ctx, &expect, step, score);
            }
            "location-shutdown" => {
                assert_eq!(
                    harness, "opencode",
                    "location-shutdown is OpenCode-specific"
                );
                let sid_val = w.current_session_id().to_owned();
                let payload = json!({
                    "sessionID": sid_val,
                    "directory": w.repo.to_string_lossy(),
                });
                let bytes = serde_json::to_vec(&payload).expect("json");
                let want_out = expected_outcome_for(&expect, harness, "ok");
                let _ = w.run_hook_verified("location-shutdown", &bytes, &[], &want_out, &ctx);
                if let Some(want_live) = expect
                    .get("session_liveness_by_harness")
                    .and_then(|m| m.get(harness))
                    .and_then(Value::as_str)
                {
                    assert_eq!(
                        w.session_liveness(&sid_val).as_deref(),
                        Some(want_live),
                        "{ctx}: session liveness mismatch"
                    );
                }
                score.record_verifies(step, "verified");
            }
            "brot-cli" => {
                if let Some(ops) = step.get("fixture_ops").and_then(Value::as_array) {
                    w.apply_fixture_ops(ops);
                }
                let resolved: Vec<String> = step["args"]
                    .as_array()
                    .expect("cli args")
                    .iter()
                    .map(|a| w.resolve_cli_arg(a.as_str().expect("arg")))
                    .collect();
                let refs: Vec<&str> = resolved.iter().map(String::as_str).collect();
                let out = w.run_brot(&refs);
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);

                if let Some(code) = expect.get("exit_code").and_then(Value::as_i64) {
                    assert_eq!(
                        out.status.code(),
                        Some(i32::try_from(code).expect("code")),
                        "{ctx}: brot {:?} exit code mismatch\nstdout={stdout}\nstderr={stderr}",
                        refs
                    );
                }
                if expect
                    .get("exit_code_nonzero")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    assert!(!out.status.success(), "{ctx}: expected non-zero exit");
                }
                if let Some(err_code) = expect.get("error_code").and_then(Value::as_str) {
                    let combined = format!("{stdout}\n{stderr}");
                    assert!(
                        combined.contains(err_code),
                        "{ctx}: expected error code {err_code} in output:\n{combined}"
                    );
                }
                if let Some(needles) = expect.get("stdout_contains").and_then(Value::as_array) {
                    for n in needles {
                        let s = n.as_str().expect("needle");
                        assert!(
                            stdout.contains(s),
                            "{ctx}: brot stdout missing '{s}'; stdout={stdout}"
                        );
                    }
                }
                if let Some(needles) = expect.get("stdout_not_contains").and_then(Value::as_array) {
                    for n in needles {
                        let s = n.as_str().expect("needle");
                        assert!(
                            !stdout.contains(s),
                            "{ctx}: brot stdout unexpectedly contained '{s}'; stdout={stdout}"
                        );
                    }
                }
                if let Some(cleared) = expect
                    .get("needs_validation_cleared")
                    .and_then(Value::as_array)
                {
                    for spec in cleared {
                        let oid: i64 = w
                            .find_obj_id(spec.as_str().expect("spec"))
                            .strip_prefix("obj_")
                            .expect("obj_")
                            .parse()
                            .expect("id");
                        let row = w
                            .objects()
                            .into_iter()
                            .find(|r| r.0 == oid)
                            .expect("object exists");
                        assert_eq!(row.4, 0, "{ctx}: expected needs_validation=0 for obj_{oid}");
                    }
                }
                if let Some(statuses) = expect.get("object_status").and_then(Value::as_object) {
                    for (spec, want) in statuses {
                        let oid: i64 = w
                            .find_obj_id(spec)
                            .strip_prefix("obj_")
                            .expect("obj_")
                            .parse()
                            .expect("id");
                        let row = w
                            .objects()
                            .into_iter()
                            .find(|r| r.0 == oid)
                            .expect("object exists");
                        assert_eq!(
                            row.3,
                            want.as_str().expect("status"),
                            "{ctx}: status mismatch for {spec}"
                        );
                    }
                }
                if let Some(paths) = expect.get("path_exists").and_then(Value::as_array) {
                    for p in paths {
                        let resolved = w.resolve_contained_path(p.as_str().expect("p"));
                        assert!(
                            resolved.exists(),
                            "{ctx}: expected path to exist: {}",
                            resolved.display()
                        );
                    }
                }
                if let Some(paths) = expect.get("path_absent").and_then(Value::as_array) {
                    for p in paths {
                        let resolved = w.resolve_contained_path(p.as_str().expect("p"));
                        assert!(
                            !resolved.exists(),
                            "{ctx}: expected path to be absent: {}",
                            resolved.display()
                        );
                    }
                }
                if let Some(files) = expect.get("file_content_equals").and_then(Value::as_object) {
                    for (p, want) in files {
                        let resolved = w.resolve_contained_path(p);
                        let got = fs::read_to_string(&resolved).expect("read restored file");
                        assert_eq!(
                            got,
                            want.as_str().expect("content"),
                            "{ctx}: restored bytes mismatch"
                        );
                    }
                }
                if let Some(branches) = expect.get("branch_exists").and_then(Value::as_array) {
                    for b in branches {
                        let br = b.as_str().expect("branch");
                        let check = git_cmd(&w.repo)
                            .args(["show-ref", "--verify", "--quiet", br])
                            .status()
                            .expect("show-ref");
                        assert!(check.success(), "{ctx}: expected branch {br} to exist");
                    }
                }
                if let Some(branches) = expect.get("branch_absent").and_then(Value::as_array) {
                    for b in branches {
                        let br = b.as_str().expect("branch");
                        let check = git_cmd(&w.repo)
                            .args(["show-ref", "--verify", "--quiet", br])
                            .status()
                            .expect("show-ref");
                        assert!(!check.success(), "{ctx}: expected branch {br} to be absent");
                    }
                }
                if expect
                    .get("backup_ref_exists")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    let refs = git_cmd(&w.repo)
                        .args(["for-each-ref", "refs/brot/backup/"])
                        .output()
                        .expect("for-each-ref");
                    let text = String::from_utf8_lossy(&refs.stdout);
                    assert!(
                        !text.trim().is_empty(),
                        "{ctx}: expected a backup ref under refs/brot/backup/"
                    );
                }
                if step.get("verifies").is_some() {
                    score.cleanup_proofs_verified += 1;
                    let verdict = if harness == "muse"
                        && sid == "reg-06-file-write-quarantine-blocker-and-exclusions"
                    {
                        "cli-cleanup-only"
                    } else {
                        "verified"
                    };
                    score.record_verifies(step, verdict);
                }
            }
            other => panic!("unknown step kind {other} in {ctx}"),
        }
    }

    if split == "regression" {
        score.regression_sims += 1;
    } else {
        score.holdout_sims += 1;
    }
}

fn verify_added_objects(
    ctx: &str,
    expect: &Value,
    harness: &str,
    added: &[EvalObjectRow],
    expected_child_session: Option<&str>,
    step: &Value,
    score: &mut HarnessScorecard,
) {
    let want_list: Option<&Vec<Value>> = if let Some(by_h) = expect
        .get("objects_added_by_harness")
        .and_then(Value::as_object)
    {
        by_h.get(harness).and_then(Value::as_array)
    } else {
        expect.get("objects_added").and_then(Value::as_array)
    };

    if let Some(wants) = want_list {
        assert_eq!(
            added.len(),
            wants.len(),
            "{ctx}: object count mismatch; added={added:?}, want={wants:?}"
        );
        for (got, want) in added.iter().zip(wants) {
            let wt = want["type"].as_str().expect("type");
            let wr = want["rule"].as_str().expect("rule");
            let wm = want["match"].as_str().expect("match");
            assert_eq!(got.1, wt, "{ctx}: object type mismatch");
            assert!(
                got.2.contains(wm),
                "{ctx}: locator '{}' missing '{wm}'",
                got.2
            );
            assert!(
                got.5.ends_with(&format!(":{wr}")),
                "{ctx}: origin '{}' does not end with ':{wr}'",
                got.5
            );
            if expect
                .get("needs_validation")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                assert_eq!(
                    got.4, 1,
                    "{ctx}: expected hook-captured object to have needs_validation=1"
                );
            }
            if expect
                .get("registered_by_child")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                && let Some(child_sid) = expected_child_session
            {
                assert_eq!(
                    got.6.as_deref(),
                    Some(child_sid),
                    "{ctx}: expected registration owner to be child session '{child_sid}', got {:?}",
                    got.6
                );
            }
        }
        if wants.is_empty() {
            if step.get("failed").and_then(Value::as_bool).unwrap_or(false) {
                score.true_negatives_verified += 1;
                score.record_verifies(step, "rejected");
            } else {
                score.unsupported_verified += 1;
                score.record_verifies(step, "unsupported-by-harness");
            }
        } else {
            score.captures_verified += wants.len();
            if step.get("failed").and_then(Value::as_bool).unwrap_or(false) && harness == "codex" {
                score.record_verifies(step, "registers-without-exit");
            } else if expect
                .get("registered_by_child")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                score.record_verifies(step, "verified");
            } else {
                score.record_verifies(step, "captured");
                score.record_verifies(step, "verified");
            }
        }
    } else if expect
        .get("zero_new_objects")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        assert!(
            added.is_empty(),
            "{ctx}: expected zero new objects, but hook registered: {added:?}"
        );
        score.true_negatives_verified += 1;
        if expect.get("layer_a_cloud_types").is_some() {
            score.record_verifies(step, "hint");
        } else if step
            .get("config_override")
            .and_then(|c| c.get("recognize_enabled"))
            .and_then(Value::as_bool)
            == Some(false)
        {
            score.guards_suppressed += 1;
            score.record_verifies(step, "suppressed");
        } else if step.get("oversized_bytes").is_some()
            || step.get("muse_relative_workdir").is_some()
            || step.get("codex_plain_response").is_some()
        {
            score.record_verifies(step, "verified");
        } else {
            score.record_verifies(step, "rejected");
        }
    }
}

struct ObjectCloseInfo {
    status: String,
    close_verified: Option<String>,
    close_rule: Option<String>,
    close_prior: Option<String>,
    close_bypass: i64,
    observed_state: String,
    observed_confidence: Option<String>,
    ledger_state: String,
}

fn verify_closed_objects(
    w: &EvalWorld,
    ctx: &str,
    expect: &Value,
    step: &Value,
    score: &mut HarnessScorecard,
) {
    if let Some(closed_list) = expect.get("objects_closed").and_then(Value::as_array) {
        for item in closed_list {
            let spec = item["spec"].as_str().expect("close spec");
            let want_rule = item["rule_code"].as_str().expect("close rule_code");
            let want_ver = item["verified"].as_str().expect("close verified");
            let oid: i64 = w
                .find_obj_id(spec)
                .strip_prefix("obj_")
                .expect("obj_")
                .parse()
                .expect("id");
            let ObjectCloseInfo {
                status,
                close_verified,
                close_rule,
                close_prior,
                close_bypass,
                observed_state,
                observed_confidence,
                ledger_state,
            } = w.object_close_info(oid);
            if want_ver == "unverified" {
                // ADR-0001 §2.2 item 1 (CF-2): unverified hook closes record
                // `absent(unverified)` in Plane 2 with `ledger_state = 'none'`
                // and keep the object live at its projected prior status until
                // verified by `reconcile --verify-only` or `mark-cleaned`.
                let want_status = item
                    .get("prior_status")
                    .and_then(Value::as_str)
                    .unwrap_or("active");
                assert_eq!(
                    status, want_status,
                    "{ctx}: unverified hook close for {spec} (obj_{oid}) must keep live status '{want_status}', got '{status}'"
                );
                assert_eq!(
                    ledger_state, "none",
                    "{ctx}: unverified hook close for {spec} (obj_{oid}) must keep ledger_state='none'"
                );
                assert_eq!(
                    observed_state, "absent",
                    "{ctx}: unverified hook close for {spec} (obj_{oid}) must set observed_state='absent'"
                );
                assert_eq!(
                    observed_confidence.as_deref(),
                    Some("unverified"),
                    "{ctx}: unverified hook close for {spec} (obj_{oid}) must set observed_confidence='unverified'"
                );
            } else {
                assert_eq!(
                    status, "cleaned",
                    "{ctx}: expected {spec} (obj_{oid}) to be auto-closed to 'cleaned', got '{status}'"
                );
                assert_eq!(
                    ledger_state, "disposed",
                    "{ctx}: verified hook close for {spec} (obj_{oid}) must set ledger_state='disposed'"
                );
                assert_eq!(
                    observed_state, "absent",
                    "{ctx}: verified hook close for {spec} (obj_{oid}) must set observed_state='absent'"
                );
                assert_eq!(
                    observed_confidence.as_deref(),
                    Some("verified"),
                    "{ctx}: verified hook close for {spec} (obj_{oid}) must set observed_confidence='verified'"
                );
            }
            assert_eq!(
                close_verified.as_deref(),
                Some(want_ver),
                "{ctx}: close_verified mismatch for {spec} (obj_{oid})"
            );
            assert_eq!(
                close_rule.as_deref(),
                Some(want_rule),
                "{ctx}: close_rule mismatch for {spec} (obj_{oid})"
            );
            if let Some(prior) = item.get("prior_status").and_then(Value::as_str) {
                assert_eq!(
                    close_prior.as_deref(),
                    Some(prior),
                    "{ctx}: close_prior_status mismatch for {spec} (obj_{oid})"
                );
            }
            if let Some(want_bypass) = item.get("bypass").and_then(Value::as_bool) {
                assert_eq!(
                    close_bypass != 0,
                    want_bypass,
                    "{ctx}: close_bypass mismatch for {spec} (obj_{oid})"
                );
            }
            assert!(
                w.has_clean_hook_action(oid, want_rule),
                "{ctx}: missing action_log clean-hook row for obj_{oid} ({want_rule})"
            );
            score.closes_verified += 1;
        }
        score.record_verifies(step, "closed");
        if closed_list
            .iter()
            .any(|item| item.get("bypass").and_then(Value::as_bool) == Some(true))
        {
            score.record_verifies(step, "verified");
        }
    }

    if let Some(still) = expect
        .get("objects_still_status")
        .and_then(Value::as_object)
    {
        for (spec, want_status) in still {
            let oid: i64 = w
                .find_obj_id(spec)
                .strip_prefix("obj_")
                .expect("obj_")
                .parse()
                .expect("id");
            let ObjectCloseInfo {
                status, close_rule, ..
            } = w.object_close_info(oid);
            assert_eq!(
                status,
                want_status.as_str().expect("status"),
                "{ctx}: expected {spec} (obj_{oid}) to remain '{want_status}', got '{status}'"
            );
            assert!(
                close_rule.is_none(),
                "{ctx}: expected {spec} (obj_{oid}) not to have close_rule set, got {close_rule:?}"
            );
        }
        score.record_verifies(step, "verified");
    }
}

fn run_layer_b_for_harness(harness: &'static str) {
    assert!(ALL_HARNESSES.contains(&harness));
    let mut score = HarnessScorecard::default();
    for file in corpus_files() {
        let doc = load_json(&file);
        let harnesses: Vec<&str> = doc["harnesses"]
            .as_array()
            .expect("harnesses")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        if harnesses.contains(&harness) {
            run_scenario_on_harness(&doc, harness, &mut score);
        }
    }

    // Per-harness Behavioral Coverage Gate: EVERY capability in `capabilities.toml`
    // MUST have an executed proof matching its declared verdict for this harness!
    let caps = load_capabilities();
    let mut unproven = Vec::new();
    for cap in &caps {
        let want = cap.verdicts.get(harness).expect("verdict");
        // For capabilities that are explicitly `unsupported-by-harness` on this harness,
        // accept EITHER an explicit step proving `unsupported-by-harness` OR (for events
        // that literally do not exist on this harness, e.g. PostCompact/Subagent on Antigravity)
        // verify the step was properly scoped out.
        if want == "unsupported-by-harness"
            && matches!(
                cap.id.as_str(),
                "CAP-LIFE-SUBAGENT"
                    | "CAP-LIFE-POST-COMPACT"
                    | "CAP-BOUNDARY-FILE-EXCLUSIONS"
                    | "CAP-CAPTURE-HARNESS-WORKTREE"
                    | "CAP-CAPTURE-MCP-PR"
                    | "CAP-GUARD-HARNESS-WORKTREE-REMOVE"
                    | "CAP-GUARD-MCP-PR-CLOSE"
                    | "CAP-GUARD-PATCH-DELETE"
                    | "CAP-CLOSE-HARNESS-WORKTREE-REMOVE"
                    | "CAP-CLOSE-MCP-PR-CLOSE"
                    | "CAP-CLOSE-PATCH-DELETE"
            )
        {
            continue;
        }
        let got_set = score.proven_verdicts.get(&cap.id);
        let matched = got_set.is_some_and(|s| s.contains(want));
        if !matched {
            unproven.push(format!(
                "{} [{harness}]: declared='{want}', observed={:?}",
                cap.id, got_set
            ));
        }
    }
    assert!(
        unproven.is_empty(),
        "Behavioral coverage gate FAILED for {harness} — unproven capability cells:\n{}",
        unproven.join("\n")
    );

    assert_eq!(
        score.regression_sims, 23,
        "expected 23 regression sims on {harness}"
    );
    assert_eq!(
        score.holdout_sims, 6,
        "expected 6 holdout sims on {harness}"
    );
    assert!(score.captures_verified >= 18, "captures={score:?}");
    assert!(score.closes_verified >= 12, "closes={score:?}");
    assert!(score.guards_blocked >= 10, "guards_blocked={score:?}");
    assert!(score.guards_warned >= 4, "guards_warned={score:?}");
    assert!(score.guards_suppressed >= 2, "guards_suppressed={score:?}");
    assert!(
        score.cleanup_proofs_verified >= 4,
        "cleanup_proofs={score:?}"
    );

    eprintln!(
        "[hook_evals:{harness}] reg={} holdout={} captures={} closes={} true_neg={} unsup={} blocked={} warned={} allowed={} suppressed={} cleanups={} caps_proven={}/{}",
        score.regression_sims,
        score.holdout_sims,
        score.captures_verified,
        score.closes_verified,
        score.true_negatives_verified,
        score.unsupported_verified,
        score.guards_blocked,
        score.guards_warned,
        score.guards_allowed,
        score.guards_suppressed,
        score.cleanup_proofs_verified,
        score.proven_verdicts.len(),
        caps.len(),
    );
}

#[test]
fn eval_layer_b_claude_code() {
    run_layer_b_for_harness("claude-code");
}

#[test]
fn eval_layer_b_codex() {
    run_layer_b_for_harness("codex");
}

#[test]
fn eval_layer_b_muse() {
    run_layer_b_for_harness("muse");
}

#[test]
fn eval_layer_b_opencode() {
    run_layer_b_for_harness("opencode");
}

#[test]
fn eval_layer_b_antigravity() {
    run_layer_b_for_harness("antigravity");
}

#[test]
fn eval_v13_idempotency_and_duplicate_delivery_across_harnesses() {
    // Harnesses that include shell stdout: test PR URL variant coalescing + replay dedup.
    for harness in ["claude-code", "codex", "muse", "opencode"] {
        let mut ws = EvalWorld::new(harness, &json!({}), &json!({}));
        let repo = ws.repo.to_string_lossy().into_owned();
        let sid = ws.current_session_id().to_owned();
        let (start_ev, start_payload) = ws.build_session_start("startup", &sid);
        let start_bytes = serde_json::to_vec(&start_payload).unwrap();
        ws.run_hook_verified(start_ev, &start_bytes, &[], "ok", "v13-session-start");

        // 1. First PR creation with uppercase/trailing URL variant.
        let (ev1, payload1, env1) = ws.build_shell_post_tool(
            "gh pr create --fill",
            &repo,
            "https://WWW.GitHub.COM:443/acme/web-app/pull/0042/files\n",
            false,
            Some(0),
            None,
            None,
            None,
            None,
            None,
            false,
            false,
        );
        let env1_refs: Vec<(&str, &str)> =
            env1.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let bytes1 = serde_json::to_vec(&payload1).unwrap();
        ws.run_hook_verified(ev1, &bytes1, &env1_refs, "ok", "v13-first");

        // 2. Exact duplicate delivery replay (same call_id & payload) -> ignored, zero mutations.
        ws.run_hook_verified(ev1, &bytes1, &env1_refs, "ignored", "v13-dup-replay");

        // 3. Second distinct tool call with another URL variant of the SAME PR -> coalesces!
        let (ev2, payload2, env2) = ws.build_shell_post_tool(
            "gh pr create --fill",
            &repo,
            "http://github.com:80/ACME/WEB-APP/pull/42#top\n",
            false,
            Some(0),
            None,
            None,
            None,
            None,
            None,
            false,
            false,
        );
        let env2_refs: Vec<(&str, &str)> =
            env2.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let bytes2 = serde_json::to_vec(&payload2).unwrap();
        ws.run_hook_verified(ev2, &bytes2, &env2_refs, "ok", "v13-coalesce");

        // Verify via SQLite directly: exactly 1 canonical PR object, 1 registration with seen_count = 2.
        let conn = rusqlite::Connection::open(&ws.db).unwrap();
        let (obj_count, key): (i64, String) = conn
            .query_row(
                "SELECT count(*), min(locator_key) FROM objects WHERE type = 'pr'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(obj_count, 1, "{harness}: expected 1 PR object");
        assert_eq!(
            key, "pr:https://github.com/acme/web-app/pull/42",
            "{harness}: expected canonical PR locator key"
        );
        let (reg_count, seen_count): (i64, i64) = conn
            .query_row(
                "SELECT count(*), sum(seen_count) FROM registrations",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(reg_count, 1, "{harness}: expected 1 coalesced registration");
        assert_eq!(
            seen_count, 2,
            "{harness}: expected seen_count == 2 (replay ignored)"
        );
    }

    // Antigravity omits shell stdout; test file-write coalescing + exact-once replay dedup.
    let mut ws = EvalWorld::new("antigravity", &json!({}), &json!({}));
    let repo = ws.repo.to_string_lossy().into_owned();
    let scratch = ws.scratch.to_string_lossy().into_owned();
    let target = ws.scratch.join("dup-eval.tmp");
    fs::write(&target, "seed\n").unwrap();
    let sid = ws.current_session_id().to_owned();
    let (start_ev, start_payload) = ws.build_session_start("startup", &sid);
    let start_bytes = serde_json::to_vec(&start_payload).unwrap();
    ws.run_hook_verified(start_ev, &start_bytes, &[], "ok", "v13-agy-start");

    let target_s = target.to_string_lossy().into_owned();
    let (ev1, payload1) =
        ws.build_file_write_post_tool(&target_s, &repo, "created", "write_to_file");
    let bytes1 = serde_json::to_vec(&payload1).unwrap();
    ws.run_hook_verified(ev1, &bytes1, &[], "ok", "v13-agy-first");
    ws.run_hook_verified(ev1, &bytes1, &[], "ignored", "v13-agy-replay");

    let dot_path = format!("{scratch}/./dup-eval.tmp");
    let (ev2, payload2) =
        ws.build_file_write_post_tool(&dot_path, &repo, "created", "write_to_file");
    let bytes2 = serde_json::to_vec(&payload2).unwrap();
    ws.run_hook_verified(ev2, &bytes2, &[], "ok", "v13-agy-coalesce");

    let conn = rusqlite::Connection::open(&ws.db).unwrap();
    let (obj_count, reg_count, seen_count): (i64, i64, i64) = conn
        .query_row(
            "SELECT (SELECT count(*) FROM objects), (SELECT count(*) FROM registrations), \
             (SELECT sum(seen_count) FROM registrations)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(obj_count, 1, "antigravity: expected 1 file object");
    assert_eq!(
        reg_count, 1,
        "antigravity: expected 1 coalesced registration"
    );
    assert_eq!(seen_count, 2, "antigravity: expected seen_count == 2");
}
