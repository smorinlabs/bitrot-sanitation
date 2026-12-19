//! End-to-end tests for `brot skill view|list|status|install|uninstall`
//! running the real `brot` binary against isolated temp directories.

use std::fs;
use std::path::Path;
use std::time::Duration;

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use bitrot_sanitation_core::skill::catalog::{OPENCODE_BROT_JS, THIN_STUB_CLI_MD, TOPICS};
use serde_json::Value;

fn brot_in(home: &Path, cwd: &Path) -> Command {
    let mut cmd = cargo_bin_cmd!("brot");
    cmd.timeout(Duration::from_secs(10))
        .current_dir(cwd)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CONFIG_DIRS", home.join(".etc-xdg"))
        .env("BROT_DB", home.join("db/brot.db"))
        .env_remove("BROT_OUTPUT")
        .env_remove("BROT_CONFIG")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CODEX_HOME")
        .env_remove("OPENCODE_CONFIG_DIR")
        .env_remove("BROT_SESSION")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("MUSE_SESSION_ID")
        .env_remove("OPENCODE_SESSION_ID")
        .env_remove("ANTIGRAVITY_CONVERSATION_ID");
    cmd
}

#[test]
fn bare_brot_skill_exits_2_with_subcommand_help_on_stderr() {
    let tmp = crate::support::temp_dir("skill-bare");
    let out = brot_in(&tmp, &tmp)
        .arg("skill")
        .assert()
        .code(2)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8(out).unwrap();
    assert!(stderr.contains("requires a subcommand"), "{stderr}");
    assert!(stderr.contains("brot skill"), "{stderr}");
}

#[test]
fn skill_view_is_fail_open_on_broken_config_and_never_creates_db() {
    let tmp = crate::support::temp_dir("skill-view");
    let bad_cfg = tmp.join("bad.toml");
    fs::write(&bad_cfg, "[clean]\npolicy = \"not-a-real-policy\"\n").unwrap();

    // Even with a broken explicit config and no DB, `brot skill view` succeeds fail-open.
    let out = brot_in(&tmp, &tmp)
        .args([
            "--config",
            bad_cfg.to_str().unwrap(),
            "skill",
            "view",
            "-o",
            "json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let doc: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(doc["mode"], "overview");
    assert_eq!(doc["environment"]["config_status"], "invalid");
    assert_eq!(doc["environment"]["db_status"], "missing");
    assert!(
        !tmp.join("db/brot.db").exists(),
        "brot skill view must never create brot.db"
    );

    // Unknown topic exits 3 (BROT301) with JSON error envelope and suggestion.
    let err_out = brot_in(&tmp, &tmp)
        .args(["skill", "view", "clenaup", "--json"])
        .assert()
        .code(3)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    let err_doc: Value = serde_json::from_slice(&err_out).unwrap();
    assert_eq!(err_doc["error"]["code"], "BROT301");
    assert!(
        err_doc["error"]["hint"]
            .as_str()
            .unwrap()
            .contains("cleanup")
    );

    // `brot skill list -o name` prints every canonical slug.
    let list_out = brot_in(&tmp, &tmp)
        .args(["skill", "list", "-o", "name"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let list_str = String::from_utf8(list_out).unwrap();
    let slugs: Vec<&str> = list_str.lines().collect();
    let expected: Vec<&str> = TOPICS.iter().map(|t| t.slug).collect();
    assert_eq!(slugs, expected);
}

#[test]
fn skill_install_status_uninstall_across_all_five_harnesses() {
    let home = crate::support::temp_dir("skill-all-harnesses");
    let home = home.as_path();

    // Create directories for all 5 harnesses so auto-detection finds them.
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(home.join(".config/muse")).unwrap();
    fs::create_dir_all(home.join(".config/opencode")).unwrap();
    fs::create_dir_all(home.join(".gemini/config")).unwrap();

    // Seed pre-existing user settings to verify preservation.
    fs::write(
        home.join(".claude/settings.json"),
        r#"{"theme":"solarized","hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"echo keep-me"}]}]}}"#,
    )
    .unwrap();
    fs::write(
        home.join(".gemini/config/hooks.json"),
        r#"{"other":{"Stop":[{"type":"command","command":"echo keep-sibling"}]}}"#,
    )
    .unwrap();

    // Dry run writes nothing.
    let dry_out = brot_in(home, home)
        .args(["skill", "install", "--dry-run", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let dry_doc: Value = serde_json::from_slice(&dry_out).unwrap();
    assert_eq!(dry_doc["dry_run"], true);
    assert!(!home.join(".claude/skills/brot/SKILL.md").exists());
    assert!(!home.join(".agents/skills/brot/SKILL.md").exists());
    assert!(!home.join(".config/opencode/plugins/brot.js").exists());

    // Real install.
    let inst_out = brot_in(home, home)
        .args(["skill", "install", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let inst_doc: Value = serde_json::from_slice(&inst_out).unwrap();
    assert_eq!(inst_doc["operation"], "install");

    // Verify files written.
    assert_eq!(
        fs::read_to_string(home.join(".claude/skills/brot/SKILL.md")).unwrap(),
        THIN_STUB_CLI_MD
    );
    assert_eq!(
        fs::read_to_string(home.join(".agents/skills/brot/SKILL.md")).unwrap(),
        THIN_STUB_CLI_MD
    );
    assert_eq!(
        fs::read_to_string(home.join(".config/opencode/plugins/brot.js")).unwrap(),
        OPENCODE_BROT_JS
    );
    let claude_settings: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert_eq!(claude_settings["theme"], "solarized");
    assert_eq!(
        claude_settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        "echo keep-me"
    );
    assert!(
        claude_settings["hooks"]["PreToolUse"]
            .as_array()
            .unwrap()
            .len()
            == 2
    );

    let agy_hooks: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap())
            .unwrap();
    assert!(agy_hooks.get("other").is_some());
    assert!(agy_hooks.get("brot").is_some());

    // Muse hooks were NOT written to any settings file; next_steps instructs plugin install.
    let steps = inst_doc["next_steps"].as_array().unwrap();
    assert!(
        steps
            .iter()
            .any(|s| s.as_str().unwrap().contains("muse plugins install"))
    );
    assert!(steps.iter().any(|s| s.as_str().unwrap().contains("Codex")));

    // Status reports current everywhere except Muse hooks (manual-plugin-required).
    let st_out = brot_in(home, home)
        .args(["skill", "status", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let st_doc: Value = serde_json::from_slice(&st_out).unwrap();
    let by_name = |name: &str| {
        st_doc["harnesses"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["harness"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(by_name("claude-code")["skill_status"], "current");
    assert_eq!(by_name("claude-code")["hook_status"], "current");
    assert_eq!(by_name("codex")["skill_status"], "current");
    assert_eq!(by_name("codex")["hook_status"], "current");
    assert_eq!(by_name("opencode")["skill_status"], "current");
    assert_eq!(by_name("opencode")["hook_status"], "current");
    assert_eq!(by_name("antigravity")["skill_status"], "current");
    assert_eq!(by_name("antigravity")["hook_status"], "current");
    assert_eq!(by_name("muse")["skill_status"], "current");
    assert_eq!(by_name("muse")["hook_status"], "manual-plugin-required");

    // Re-running install is idempotent.
    let inst2: Value = serde_json::from_slice(
        &brot_in(home, home)
            .args(["skill", "install", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    for action in inst2["actions"].as_array().unwrap() {
        let outcome = action["outcome"].as_str().unwrap();
        assert!(
            matches!(outcome, "unchanged" | "manual-required"),
            "expected idempotent outcome, got {action}"
        );
    }

    // Uninstall removes only brot-owned entries and preserves user settings.
    brot_in(home, home)
        .args(["skill", "uninstall"])
        .assert()
        .success();
    assert!(!home.join(".claude/skills/brot/SKILL.md").exists());
    assert!(!home.join(".agents/skills/brot/SKILL.md").exists());
    assert!(!home.join(".config/opencode/plugins/brot.js").exists());
    assert!(!home.join(".codex/hooks.json").exists());

    let claude_after: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert_eq!(claude_after["theme"], "solarized");
    assert_eq!(
        claude_after["hooks"]["PreToolUse"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        claude_after["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        "echo keep-me"
    );

    let agy_after: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap())
            .unwrap();
    assert!(agy_after.get("other").is_some());
    assert!(agy_after.get("brot").is_none());
}

#[test]
fn plugin_installed_harness_is_skipped_and_foreign_skill_requires_force_yes() {
    let home = crate::support::temp_dir("skill-plugin-foreign");
    let home = home.as_path();

    // Simulate a Claude Code plugin install in ~/.claude/plugins/installed_plugins.json.
    let plugin_root = home.join("plugins/brot");
    fs::create_dir_all(plugin_root.join("hooks")).unwrap();
    fs::write(
        plugin_root.join("hooks/hooks.json"),
        bitrot_sanitation_core::skill::CLAUDE_HOOKS_JSON,
    )
    .unwrap();
    fs::create_dir_all(home.join(".claude/plugins")).unwrap();
    fs::write(
        home.join(".claude/plugins/installed_plugins.json"),
        serde_json::json!({
            "version": 2,
            "plugins": {
                "brot@bitrot-sanitation-skill": [{
                    "scope": "user",
                    "installPath": plugin_root.to_str().unwrap(),
                    "version": "0.4.0"
                }]
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        home.join(".claude/settings.json"),
        r#"{"enabledPlugins":{"brot@bitrot-sanitation-skill":true}}"#,
    )
    .unwrap();

    // `brot skill install --harness claude-code` skips because plugin manages it.
    let inst: Value = serde_json::from_slice(
        &brot_in(home, home)
            .args(["skill", "install", "--harness", "claude-code", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    for a in inst["actions"].as_array().unwrap() {
        assert_eq!(a["outcome"], "skipped", "{a}");
    }
    assert!(!home.join(".claude/skills/brot/SKILL.md").exists());

    // Foreign skill file in ~/.agents/skills/brot/SKILL.md blocks without --force (exit 5).
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(home.join(".agents/skills/brot")).unwrap();
    fs::write(
        home.join(".agents/skills/brot/SKILL.md"),
        "# custom user skill\n",
    )
    .unwrap();

    brot_in(home, home)
        .args(["skill", "install", "--harness", "codex", "--skill-only"])
        .assert()
        .code(5);

    // --force without --yes under --no-input exits 2 (BROT205).
    brot_in(home, home)
        .args([
            "skill",
            "install",
            "--harness",
            "codex",
            "--skill-only",
            "--force",
            "--no-input",
        ])
        .assert()
        .code(2);

    // --force --yes replaces the foreign file cleanly.
    brot_in(home, home)
        .args([
            "skill",
            "install",
            "--harness",
            "codex",
            "--skill-only",
            "--force",
            "--yes",
            "--no-input",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(home.join(".agents/skills/brot/SKILL.md")).unwrap(),
        THIN_STUB_CLI_MD
    );
}

#[test]
fn project_scope_installs_into_workspace_and_version_advertises_capabilities() {
    let tmp = crate::support::temp_dir("skill-project");
    let home = tmp.join("home");
    let repo = tmp.join("repo");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&repo).unwrap();

    brot_in(&home, &repo)
        .args(["skill", "install", "--project", "--harness", "antigravity"])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(repo.join(".agents/skills/brot/SKILL.md")).unwrap(),
        THIN_STUB_CLI_MD
    );
    assert!(repo.join(".agents/hooks.json").exists());
    assert!(!home.join(".agents/skills/brot/SKILL.md").exists());

    let ver: Value = serde_json::from_slice(
        &brot_in(&home, &repo)
            .args(["--version", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    let caps: Vec<&str> = ver["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(caps.contains(&"cli-skill-guide"), "{caps:?}");
    assert!(caps.contains(&"skill-setup"), "{caps:?}");
}
