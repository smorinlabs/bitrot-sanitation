//! P01-TS01 + L5-SETUP-LIBBROT: the 4-crate package DAG, core/setup external
//! dependency allow-lists, and internal `engine -> integrations` source-import
//! boundary guard (R02; design §1.1; ADR-0001 §3.2).
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const FACADE: &str = "bitrot-sanitation";
const CORE: &str = "bitrot-sanitation-core";
const SETUP: &str = "bitrot-sanitation-setup";
const CLI: &str = "bitrot-sanitation-cli";

/// External crates `bitrot-sanitation-core` may depend on (design §1.1; strictly `sha2`-free).
const CORE_ALLOW: &[&str] = &["jiff", "serde", "serde_json", "shell-words", "thiserror"];

/// External crates `bitrot-sanitation-setup` may depend on (ADR-0001 §3.2 / Q6.B).
const SETUP_ALLOW: &[&str] = &[
    "jiff",
    "serde",
    "serde_json",
    "sha2",
    "shell-words",
    "thiserror",
];

/// Top-level modules inside `crates/core/src/` that belong to the `integrations`
/// plane and may never be imported or referenced by `engine` modules.
const INTEGRATION_ROOT_MODULES: &[&str] = &[
    "harness_spec",
    "session_env",
    "hook",
    "recognize",
    "rules",
    "harness_config",
    "skill",
];

/// Submodules under `crates/core/src/service/` that belong to `integrations`.
const INTEGRATION_SERVICE_MODULES: &[&str] = &["hook", "guard", "close", "doctor_hooks"];

/// Integration / setup port, fake, and re-exported service symbols forbidden in engine code.
const FORBIDDEN_ENGINE_SYMBOLS: &[&str] = &[
    "HarnessConfigPort",
    "FakeHarnessConfig",
    "SkillInstallPort",
    "FakeSkillInstall",
    "FakeSkillInstallPort",
    // Integration items re-exported through the `service.rs` composition root
    "DoctorReport",
    "HooksSection",
    "AttributionSection",
    "HarnessHooks",
    "HarnessAttribution",
    "Attribution",
    "LastEvent",
    "hooks_without_store",
    "sections_for_store",
    "ATTRIBUTION_WINDOW",
    "FIRING_WINDOW",
    "MACHINE_WIDE_NOTE",
    "HookHandler",
    "HookPorts",
];

fn metadata() -> Value {
    let out = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("cargo metadata runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("cargo metadata is JSON")
}

/// Normal (non-dev, non-build) dependency names of one package.
fn normal_deps(meta: &Value, package: &str) -> BTreeSet<String> {
    let pkg = meta["packages"]
        .as_array()
        .expect("packages array")
        .iter()
        .find(|p| p["name"] == package)
        .unwrap_or_else(|| panic!("package {package} not in workspace"));
    pkg["dependencies"]
        .as_array()
        .expect("dependencies array")
        .iter()
        .filter(|d| d["kind"].is_null())
        .map(|d| d["name"].as_str().expect("dependency name").to_owned())
        .collect()
}

/// Dynamically derive every workspace member package name from `cargo metadata`.
fn workspace_names(meta: &Value) -> BTreeSet<String> {
    let id_to_name: BTreeMap<&str, &str> = meta["packages"]
        .as_array()
        .expect("packages array")
        .iter()
        .map(|p| {
            (
                p["id"].as_str().expect("package id"),
                p["name"].as_str().expect("package name"),
            )
        })
        .collect();
    meta["workspace_members"]
        .as_array()
        .expect("workspace_members array")
        .iter()
        .map(|id| {
            let id = id.as_str().expect("member id");
            (*id_to_name
                .get(id)
                .unwrap_or_else(|| panic!("workspace member {id} not found in packages")))
            .to_owned()
        })
        .collect()
}

/// Dependencies outside `allow` (excluding internal workspace crates when requested).
fn disallowed(deps: &BTreeSet<String>, allow: &[&str]) -> Vec<String> {
    deps.iter()
        .filter(|d| !allow.contains(&d.as_str()))
        .cloned()
        .collect()
}

#[test]
fn intra_workspace_edges_are_exact() {
    let meta = metadata();
    let ws = workspace_names(&meta);
    let set = |xs: &[&str]| -> BTreeSet<String> { xs.iter().map(|s| (*s).to_owned()).collect() };
    assert_eq!(
        ws,
        set(&[FACADE, CORE, SETUP, CLI]),
        "workspace members must match the exact 4-crate DAG"
    );
    let edges =
        |pkg| -> BTreeSet<String> { normal_deps(&meta, pkg).intersection(&ws).cloned().collect() };
    assert_eq!(
        edges(FACADE),
        set(&[CORE, SETUP, CLI]),
        "facade → core, setup, cli"
    );
    assert_eq!(edges(CLI), set(&[CORE, SETUP]), "cli → core, setup");
    assert_eq!(edges(SETUP), set(&[CORE]), "setup → core only");
    assert_eq!(edges(CORE), set(&[]), "core → nothing in the workspace");
}

#[test]
fn core_and_setup_external_deps_are_allow_listed() {
    let meta = metadata();
    let ws = workspace_names(&meta);

    let core_deps = normal_deps(&meta, CORE);
    assert_eq!(
        disallowed(&core_deps, CORE_ALLOW),
        Vec::<String>::new(),
        "crates/core must remain within its 5-crate allow-list (sha2-free)"
    );
    assert!(
        !core_deps.contains("sha2"),
        "crates/core must stay strictly sha2-free"
    );

    let setup_external: BTreeSet<String> =
        normal_deps(&meta, SETUP).difference(&ws).cloned().collect();
    assert_eq!(
        disallowed(&setup_external, SETUP_ALLOW),
        Vec::<String>::new(),
        "crates/setup external dependencies must stay within its allow-list"
    );
}

#[test]
fn allow_list_check_rejects_a_framework() {
    let deps: BTreeSet<String> = ["serde", "tokio", "clap"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    assert_eq!(
        disallowed(&deps, CORE_ALLOW),
        vec!["clap".to_owned(), "tokio".to_owned()]
    );
}

/// Classification of a `.rs` file inside `crates/core/src/` (relative POSIX path).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoreLayer {
    /// Composition roots (`lib.rs`, `service.rs`) exempt from engine -> integrations guard.
    CompositionRoot,
    /// Harness integrations plane (`harness_spec`, `session_env`, `hook`, `recognize`, `rules`, `harness_config`, `skill`, `service/{hook,guard,close,doctor_hooks}`).
    Integrations,
    /// Pure engine plane (`libbrot` candidate): zero imports/references to `Integrations`.
    Engine,
}

fn classify_core_src(rel: &str) -> CoreLayer {
    if matches!(rel, "lib.rs" | "service.rs") {
        return CoreLayer::CompositionRoot;
    }
    for m in INTEGRATION_ROOT_MODULES {
        if rel == format!("{m}.rs") || rel.starts_with(&format!("{m}/")) {
            return CoreLayer::Integrations;
        }
    }
    for m in INTEGRATION_SERVICE_MODULES {
        if rel == format!("service/{m}.rs") || rel.starts_with(&format!("service/{m}/")) {
            return CoreLayer::Integrations;
        }
    }
    CoreLayer::Engine
}

fn collect_rs_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .map(|e| e.expect("dir entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_rs_files(root, &path, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
            let rel = path
                .strip_prefix(root)
                .expect("relative to core/src")
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
}

/// Strip Rust `//` line comments and nested `/* ... */` block comments while
/// preserving string literals (standard & raw) and newline positions.
fn strip_rust_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    while i < len {
        // Line comment (`//...` including `///` and `//!`).
        if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Nested block comment (`/* ... */`).
        if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let mut depth = 1usize;
            i += 2;
            while i < len && depth > 0 {
                if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            out.push(' ');
            continue;
        }
        // Raw string literal (`r"..."`, `r#"..."#`, `br#"..."#`, `cr#"..."#`).
        if (bytes[i] == b'r'
            || ((bytes[i] == b'b' || bytes[i] == b'c') && i + 1 < len && bytes[i + 1] == b'r'))
            && (i == 0 || !is_ident_byte(bytes[i - 1]))
        {
            let start = i;
            let r_pos = if bytes[i] == b'r' { i } else { i + 1 };
            let mut j = r_pos + 1;
            while j < len && bytes[j] == b'#' {
                j += 1;
            }
            if j < len && bytes[j] == b'"' {
                let hashes = j - (r_pos + 1);
                j += 1;
                while j < len {
                    if bytes[j] == b'"' {
                        let mut k = j + 1;
                        while k < len && k - (j + 1) < hashes && bytes[k] == b'#' {
                            k += 1;
                        }
                        if k - (j + 1) == hashes {
                            out.push_str(&src[start..k]);
                            i = k;
                            break;
                        }
                    }
                    j += 1;
                }
                if i > start {
                    continue;
                }
            }
        }
        // Standard string literal (`"..."` / `b"..."`).
        if bytes[i] == b'"' {
            let start = i;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push_str(&src[start..i]);
            continue;
        }
        // Character literal (`'a'`, `'\''`, `'\u{...}'`), avoiding lifetimes (`'a`).
        if bytes[i] == b'\'' {
            if i + 2 < len && bytes[i + 1] == b'\\' {
                let start = i;
                i += 2;
                while i < len && bytes[i] != b'\'' && bytes[i] != b'\n' {
                    i += 1;
                }
                if i < len && bytes[i] == b'\'' {
                    i += 1;
                }
                out.push_str(&src[start..i]);
                continue;
            } else if i + 2 < len && bytes[i + 2] == b'\'' && bytes[i + 1] != b'\n' {
                out.push_str(&src[i..i + 3]);
                i += 3;
                continue;
            }
        }
        let ch = src[i..].chars().next().expect("valid UTF-8 char");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Expand a Rust `use` tree (`foo::{a, b::{c, d}}`) into flattened paths.
fn expand_use_tree(prefix: &str, tree: &str, out: &mut Vec<String>) {
    let trimmed = tree.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some(open) = trimmed.find('{')
        && let Some(close) = trimmed.rfind('}')
        && close > open
    {
        let head = trimmed[..open].trim().trim_end_matches("::").trim();
        let next_prefix = match (prefix.is_empty(), head.is_empty()) {
            (true, _) => head.to_owned(),
            (false, true) => prefix.to_owned(),
            (false, false) => format!("{prefix}::{head}"),
        };
        let inner = &trimmed[open + 1..close];
        let mut depth = 0usize;
        let mut start = 0usize;
        for (idx, ch) in inner.char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => depth = depth.saturating_sub(1),
                ',' if depth == 0 => {
                    expand_use_tree(&next_prefix, &inner[start..idx], out);
                    start = idx + 1;
                }
                _ => {}
            }
        }
        expand_use_tree(&next_prefix, &inner[start..], out);
        return;
    }
    let clean = trimmed
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_end_matches("::");
    if clean.is_empty() {
        return;
    }
    let full = if prefix.is_empty() {
        clean.to_owned()
    } else if clean == "self" {
        prefix.to_owned()
    } else {
        format!("{prefix}::{clean}")
    };
    out.push(full);
}

fn has_bounded_prefix(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let nlen = needle.len();
    let needle_ends_ident = needle.as_bytes().last().is_some_and(|b| is_ident_byte(*b));
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let before_ok = abs == 0 || !is_ident_byte(bytes[abs - 1]);
        let after_ok = if needle_ends_ident {
            abs + nlen >= bytes.len() || !is_ident_byte(bytes[abs + nlen])
        } else {
            true
        };
        if before_ok && after_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn path_matches_forbidden(path: &str, forbidden: &str) -> bool {
    path == forbidden || path.starts_with(&format!("{forbidden}::"))
}

/// Inspect a single engine source file (relative path under `crates/core/src/`)
/// and return any forbidden `engine -> integrations` import or reference.
fn scan_engine_source(rel: &str, raw_src: &str) -> Vec<String> {
    let stripped = strip_rust_comments(raw_src);
    let depth = rel.matches('/').count();
    let in_service_dir = rel.starts_with("service/");
    let mut forbidden_paths: Vec<String> = INTEGRATION_ROOT_MODULES
        .iter()
        .map(|m| format!("crate::{m}"))
        .chain(
            INTEGRATION_SERVICE_MODULES
                .iter()
                .map(|m| format!("crate::service::{m}")),
        )
        .collect();
    // Cover relative `super::` chains both at file scope and inside nested `#[cfg(test)] mod tests`.
    for hops in 1..=(depth + 2) {
        let ups = "super::".repeat(hops);
        for m in INTEGRATION_ROOT_MODULES {
            forbidden_paths.push(format!("{ups}{m}"));
        }
        for m in INTEGRATION_SERVICE_MODULES {
            forbidden_paths.push(format!("{ups}service::{m}"));
        }
    }
    if in_service_dir {
        for hops in 1..=(depth + 1) {
            let ups = "super::".repeat(hops);
            for m in INTEGRATION_SERVICE_MODULES {
                forbidden_paths.push(format!("{ups}{m}"));
            }
        }
    }

    let mut violations = Vec::new();

    // 1. Expand every `use ...;` statement (including multiline grouped imports).
    let mut rest = stripped.as_str();
    while let Some(pos) = rest.find("use") {
        let bytes = rest.as_bytes();
        let before_ok = pos == 0 || !is_ident_byte(bytes[pos - 1]);
        let after_ok = pos + 3 < bytes.len() && bytes[pos + 3].is_ascii_whitespace();
        let after = &rest[pos + 3..];
        if !before_ok || !after_ok {
            rest = after;
            continue;
        }
        let Some(semi) = after.find(';') else {
            break;
        };
        let stmt = &after[..semi];
        // Ignore prose/non-path snippets while expanding every valid `use` tree.
        if stmt.contains("::") || stmt.contains('{') {
            let mut expanded = Vec::new();
            expand_use_tree("", stmt, &mut expanded);
            for path in expanded {
                if let Some(hit) = forbidden_paths
                    .iter()
                    .find(|f| path_matches_forbidden(&path, f))
                {
                    violations.push(format!("{rel}: forbidden use `{path}` (matches `{hit}`)"));
                }
            }
        }
        rest = &after[semi + 1..];
    }

    // 2. Scan inline qualified paths (`crate::rules::...`, `super::doctor_hooks::...`, etc.).
    for prefix in &forbidden_paths {
        let qualified = format!("{prefix}::");
        if has_bounded_prefix(&stripped, &qualified) {
            violations.push(format!(
                "{rel}: forbidden qualified reference `{qualified}`"
            ));
        }
    }

    // 3. Scan forbidden integration/setup port & fake identifiers.
    for sym in FORBIDDEN_ENGINE_SYMBOLS {
        if has_bounded_prefix(&stripped, sym) {
            violations.push(format!("{rel}: forbidden integration/setup symbol `{sym}`"));
        }
    }

    violations.sort();
    violations.dedup();
    violations
}

#[test]
fn core_engine_has_zero_integration_imports() {
    let core_src = Path::new(env!("CARGO_MANIFEST_DIR")).join("crates/core/src");
    let mut files = Vec::new();
    collect_rs_files(&core_src, &core_src, &mut files);

    let mut engine_files = BTreeSet::new();
    let mut violations = Vec::new();
    for (rel, path) in &files {
        if classify_core_src(rel) != CoreLayer::Engine {
            continue;
        }
        engine_files.insert(rel.clone());
        let src = std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        violations.extend(scan_engine_source(rel, &src));
    }

    // Guard against misconfigured path classification silently skipping engine files.
    for must_scan in [
        "config.rs",
        "config/rule_types.rs",
        "context.rs",
        "ports.rs",
        "fakes.rs",
        "store/contract.rs",
        "store/contract/doctor.rs",
        "service/doctor_core.rs",
    ] {
        assert!(
            engine_files.contains(must_scan),
            "expected engine file {must_scan} to be scanned; scanned={engine_files:?}"
        );
    }

    assert!(
        violations.is_empty(),
        "engine -> integrations boundary violations in crates/core/src/:\n{}",
        violations.join("\n")
    );
}

#[test]
fn engine_import_guard_catches_single_inline_multiline_and_ignores_comments() {
    // 1. Single-line `use`
    let v1 = scan_engine_source("config.rs", "use crate::rules::resolve_config;\n");
    assert!(!v1.is_empty(), "must catch single-line use");

    // 2. Inline qualified call
    let v2 = scan_engine_source(
        "context.rs",
        "fn f() { let _ = crate::harness_spec::HARNESS_SPECS; }\n",
    );
    assert!(!v2.is_empty(), "must catch inline qualified reference");

    // 3. Multiline grouped import
    let v3 = scan_engine_source(
        "service/doctor_core.rs",
        "use crate::service::{\n    Scope,\n    doctor_hooks::sections_for_store,\n};\n",
    );
    assert!(!v3.is_empty(), "must catch multiline grouped import");

    // 4. Relative `super::doctor_hooks` inside `service/`
    let v4 = scan_engine_source(
        "service/doctor_core.rs",
        "use super::doctor_hooks::DoctorReport;\n",
    );
    assert!(
        !v4.is_empty(),
        "must catch relative super:: integration import"
    );

    // 5. Forbidden port/fake symbol and integration items re-exported via `service.rs`
    let v5 = scan_engine_source("ports.rs", "pub trait HarnessConfigPort {}\n");
    assert!(!v5.is_empty(), "must catch HarnessConfigPort in engine");
    let v5b = scan_engine_source(
        "service/doctor_core.rs",
        "use crate::service::{DoctorReport, sections_for_store};\n",
    );
    assert!(
        !v5b.is_empty(),
        "must catch integration items re-exported via service.rs"
    );

    // 6. Comments and legitimate engine paths must NOT trigger false positives.
    let ok = scan_engine_source(
        "config/rule_types.rs",
        "//! Runtime registry lives in `crate::rules` and `crate::service::doctor_hooks`.\n\
         /* crate::harness_config::HarnessConfigPort */\n\
         use crate::config::rule_types::RuleCatalog;\n\
         use crate::service::doctor_core::DoctorCoreReport;\n",
    );
    assert!(
        ok.is_empty(),
        "comments and valid engine paths must pass: {ok:?}"
    );
}

#[test]
fn every_consolidated_test_file_is_declared_in_its_main_rs() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for rel in [
        "tests/integration",
        "tests/hook_evals",
        "tests/p05",
        "crates/core/tests/integration",
    ] {
        let dir = root.join(rel);
        let main_rs = std::fs::read_to_string(dir.join("main.rs"))
            .unwrap_or_else(|e| panic!("read {rel}/main.rs: {e}"));
        let mut declared = BTreeSet::new();
        for line in main_rs.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("mod ")
                && let Some(name) = rest.strip_suffix(';')
            {
                declared.insert(name.to_owned());
            }
        }
        let mut undeclared = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("read_dir {rel}: {e}")) {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|s| s.to_str()) != Some("rs") {
                continue;
            }
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .expect("utf-8 file stem");
            if stem == "main" {
                continue;
            }
            if !declared.contains(stem) {
                undeclared.push(format!("{rel}/{stem}.rs"));
            }
        }
        assert!(
            undeclared.is_empty(),
            "test files missing `mod <name>;` in {rel}/main.rs: {undeclared:?}"
        );
    }
}

#[test]
fn macos_ci_shards_cover_all_workspace_integration_binaries() {
    let m = metadata();
    let mut binaries = BTreeSet::new();
    for pkg in m["packages"].as_array().expect("packages") {
        let pkg_name = pkg["name"].as_str().expect("package name");
        for target in pkg["targets"].as_array().expect("targets") {
            let kinds = target["kind"].as_array().expect("target kinds");
            if kinds.iter().any(|k| k.as_str() == Some("test")) {
                let name = target["name"].as_str().expect("target name");
                binaries.insert(format!("{pkg_name}::{name}"));
            }
        }
    }
    let expected: BTreeSet<String> = [
        format!("{FACADE}::integration"),
        format!("{FACADE}::hook_evals"),
        format!("{FACADE}::p05"),
        format!("{CORE}::integration"),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        binaries, expected,
        "integration test binaries changed; update consolidated main.rs or .github/workflows/ci.yml test-linux / test-macos shard flags"
    );
}

/// P43-TS01: everyday builds carry no debug info, and `--profile debugging`
/// has full debug info for this workspace's crates only.
#[test]
fn dev_profile_is_light_and_debugging_profile_is_full() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
    let text = std::fs::read_to_string(path).expect("root Cargo.toml reads");
    let manifest: toml::Table = text.parse().expect("root Cargo.toml parses");
    let profile = |name: &str| manifest.get("profile").and_then(|p| p.get(name)).cloned();
    let expected = |text: &str| {
        let table: toml::Table = text.parse().expect("expected profile parses");
        Some(toml::Value::Table(table))
    };
    assert_eq!(profile("dev"), expected("debug = 0"));
    assert_eq!(
        profile("debugging"),
        expected(
            r#"
            inherits = "dev"
            debug = "full"
            split-debuginfo = "packed"
            package."*".debug = false
            "#
        )
    );
    assert_eq!(
        profile("profiling"),
        expected(
            r#"
            inherits = "release"
            debug = "line-tables-only"
            split-debuginfo = "packed"
            "#
        )
    );
}
