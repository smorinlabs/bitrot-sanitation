//! P01-TS01: the package graph and core's dependency allow-list (R02;
//! design §1.1). Reads `cargo metadata`; no build-time dependency.
use std::collections::BTreeSet;
use std::process::Command;

use serde_json::Value;

const FACADE: &str = "bitrot-sanitation";
const CORE: &str = "bitrot-sanitation-core";
const CLI: &str = "bitrot-sanitation-cli";

/// External crates core may depend on (design §1.1).
const CORE_ALLOW: &[&str] = &["jiff", "serde", "serde_json", "shell-words", "thiserror"];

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

fn workspace_names() -> BTreeSet<String> {
    [FACADE, CORE, CLI]
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

/// Core's dependencies that are outside the allow-list.
fn disallowed(deps: &BTreeSet<String>) -> Vec<String> {
    deps.iter()
        .filter(|d| !CORE_ALLOW.contains(&d.as_str()))
        .cloned()
        .collect()
}

#[test]
fn intra_workspace_edges_are_exact() {
    let meta = metadata();
    let ws = workspace_names();
    let edges =
        |pkg| -> BTreeSet<String> { normal_deps(&meta, pkg).intersection(&ws).cloned().collect() };
    let set = |xs: &[&str]| -> BTreeSet<String> { xs.iter().map(|s| (*s).to_owned()).collect() };
    assert_eq!(edges(FACADE), set(&[CORE, CLI]), "facade → core, cli");
    assert_eq!(edges(CLI), set(&[CORE]), "cli → core only");
    assert_eq!(edges(CORE), set(&[]), "core → nothing in the workspace");
}

#[test]
fn core_external_deps_are_allow_listed() {
    let deps = normal_deps(&metadata(), CORE);
    assert_eq!(disallowed(&deps), Vec::<String>::new());
}

#[test]
fn allow_list_check_rejects_a_framework() {
    let deps: BTreeSet<String> = ["serde", "tokio", "clap"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    assert_eq!(
        disallowed(&deps),
        vec!["clap".to_owned(), "tokio".to_owned()]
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
