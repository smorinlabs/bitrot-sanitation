//! End-to-end tests for `brot skill view|list|status|install|uninstall`
//! running the real `brot` binary against isolated temp directories.

use std::fs;
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::time::Duration;

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use bitrot_sanitation_core::skill::catalog::{
    OPENCODE_BROT_JS_CLI, OPENCODE_BROT_JS_PLUGIN, THIN_STUB_CLI_MD, THIN_STUB_PLUGIN_MD, TOPICS,
};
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
fn skill_view_is_fail_open_sanitizes_broken_config_and_never_creates_db() {
    let tmp = crate::support::temp_dir("skill-view");
    let bad_cfg = tmp.join("bad.toml");
    // M1: untrusted value containing newline, Markdown heading, and ANSI escape.
    fs::write(
        &bad_cfg,
        "[clean]\npolicy = \"bad\\n# Injected Heading\\u001b[31m\"\n",
    )
    .unwrap();

    // JSON output succeeds fail-open with fixed code-only diagnostic (never echoes raw TOML).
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
    let warning = doc["environment"]["config_warning"].as_str().unwrap();
    assert!(warning.contains("BROT203"), "{warning}");
    assert!(!warning.contains("Injected Heading"), "{warning}");
    assert!(!warning.contains('\x1b'), "{warning}");
    assert_eq!(doc["environment"]["db_status"], "missing");
    assert!(
        !tmp.join("db/brot.db").exists(),
        "brot skill view must never create brot.db"
    );

    // Table/markdown view also never contains injected headings or ANSI escapes.
    let md = String::from_utf8(
        brot_in(&tmp, &tmp)
            .args([
                "--config",
                bad_cfg.to_str().unwrap(),
                "skill",
                "view",
                "-o",
                "table",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(!md.contains("Injected Heading"), "{md}");
    assert!(!md.contains('\x1b'), "{md}");
    assert!(md.contains("BROT203"), "{md}");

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

    // `brot skill list -o name` prints every canonical slug, and `-o json` includes when_to_read.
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

    let list_json: Value = serde_json::from_slice(
        &brot_in(&tmp, &tmp)
            .args(["skill", "list", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    for item in list_json["topics"].as_array().unwrap() {
        assert!(
            item["when_to_read"].as_str().is_some_and(|s| !s.is_empty()),
            "missing when_to_read in {item}"
        );
    }
}

#[test]
fn skill_view_is_strictly_read_only_on_wal_db_and_rejects_version_only_db() {
    let tmp = crate::support::temp_dir("skill-wal-readonly");
    let db_path = tmp.join("db/brot.db");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    // Initialize a real DB via `brot doctor --fix`, then open a writer with WAL
    // frames held uncheckpointed by an active reader transaction.
    brot_in(&tmp, &tmp)
        .args(["doctor", "--fix"])
        .assert()
        .success();

    let writer = rusqlite::Connection::open(&db_path).unwrap();
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    writer
        .pragma_update(None, "wal_autocheckpoint", 0i64)
        .unwrap();
    writer
        .execute(
            "INSERT INTO meta (key, value) VALUES ('wal_probe', 'pending_frame')",
            [],
        )
        .unwrap();
    drop(writer);

    let wal_path = tmp.join("db/brot.db-wal");
    let db_bytes_before = fs::read(&db_path).unwrap();
    let wal_len_before = fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);

    let doc: Value = serde_json::from_slice(
        &brot_in(&tmp, &tmp)
            .args(["skill", "view", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(doc["environment"]["db_status"], "ready");

    // Main DB bytes and pending WAL frames must NOT have been checkpointed/modified.
    assert_eq!(
        fs::read(&db_path).unwrap(),
        db_bytes_before,
        "brot skill view must not checkpoint or mutate brot.db"
    );
    let wal_len_after = fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
    assert_eq!(
        wal_len_after, wal_len_before,
        "brot skill view must not truncate/checkpoint -wal"
    );

    // Version-only SQLite DB (user_version == latest, zero tables) must NOT report ready (H8).
    let hollow_db = tmp.join("db/hollow.db");
    let conn = rusqlite::Connection::open(&hollow_db).unwrap();
    let latest = i64::try_from(bitrot_sanitation::sqlite::latest_version()).unwrap();
    conn.pragma_update(None, "user_version", latest).unwrap();
    drop(conn);

    let hollow_doc: Value = serde_json::from_slice(
        &brot_in(&tmp, &tmp)
            .env("BROT_DB", &hollow_db)
            .args(["skill", "view", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(hollow_doc["environment"]["db_status"], "unreadable");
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

    // Seed pre-existing user settings AND Muse managed_hooks_path to verify preservation.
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
    let muse_managed = home.join(".config/muse/managed-hooks.json");
    let muse_managed_bytes = br#"{"orca_owned":true,"hooks":[]}"#;
    fs::write(&muse_managed, muse_managed_bytes).unwrap();
    let muse_cfg = home.join(".config/muse/config.toml");
    let muse_cfg_text = format!("managed_hooks_path = \"{}\"\n", muse_managed.display());
    fs::write(&muse_cfg, &muse_cfg_text).unwrap();

    // Dry run writes nothing and table output has no leading '?' before headings (N1).
    let dry_table = String::from_utf8(
        brot_in(home, home)
            .args(["skill", "install", "--dry-run", "-o", "table"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(!dry_table.contains("?Next steps:"), "{dry_table}");
    assert!(!dry_table.contains("?Codex"), "{dry_table}");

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

    // Real install (also verify -o jsonl metadata envelope — M5).
    let inst_jsonl = String::from_utf8(
        brot_in(home, home)
            .args(["skill", "install", "-o", "jsonl"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    let lines: Vec<Value> = inst_jsonl
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        lines
            .iter()
            .any(|l| l["kind"] == "action" && l["operation"] == "install")
    );
    let steps_line = lines
        .iter()
        .find(|l| l["kind"] == "next-steps")
        .expect("expected next-steps JSONL line");
    assert_eq!(steps_line["operation"], "install");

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
        OPENCODE_BROT_JS_CLI
    );
    let claude_settings: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert_eq!(claude_settings["theme"], "solarized");
    assert_eq!(
        claude_settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
        "echo keep-me"
    );
    assert_eq!(
        claude_settings["hooks"]["PreToolUse"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let agy_hooks: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap())
            .unwrap();
    assert!(agy_hooks.get("other").is_some());
    assert!(agy_hooks.get("brot").is_some());

    // Muse config and Orca-owned managed_hooks_path untouched byte-for-byte.
    assert_eq!(fs::read(&muse_managed).unwrap(), muse_managed_bytes);
    assert_eq!(fs::read_to_string(&muse_cfg).unwrap(), muse_cfg_text);

    // Next steps instruct Muse plugin install and Codex /hooks trust.
    let steps = steps_line["next_steps"].as_array().unwrap();
    assert!(
        steps
            .iter()
            .any(|s| s.as_str().unwrap().contains("muse plugins install"))
    );
    assert!(steps.iter().any(|s| s.as_str().unwrap().contains("Codex")));

    // Status table has clean headings (N1) and JSON reports current everywhere except Muse hooks.
    let st_table = String::from_utf8(
        brot_in(home, home)
            .args(["skill", "status", "-o", "table"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(!st_table.contains("?Codex"), "{st_table}");
    assert!(!st_table.contains("?Muse"), "{st_table}");

    let st_doc: Value = serde_json::from_slice(
        &brot_in(home, home)
            .args(["skill", "status", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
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

    // Re-running install is idempotent and `-o name` emits zero paths when nothing mutated (M5).
    let inst2_names = String::from_utf8(
        brot_in(home, home)
            .args(["skill", "install", "-o", "name"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(
        inst2_names.trim().is_empty(),
        "expected empty -o name on idempotent install, got: {inst2_names:?}"
    );

    // Destructive uninstall in non-TTY without --yes exits 2 (BROT205) and mutates nothing (H4).
    brot_in(home, home)
        .args(["skill", "uninstall", "--no-input"])
        .assert()
        .code(2)
        .stdout("");
    assert!(home.join(".claude/skills/brot/SKILL.md").exists());

    // Uninstall with --yes removes only CLI-owned entries and preserves user settings & Muse.
    brot_in(home, home)
        .args(["skill", "uninstall", "--yes", "--no-input"])
        .assert()
        .success();
    assert!(!home.join(".claude/skills/brot/SKILL.md").exists());
    assert!(!home.join(".agents/skills/brot/SKILL.md").exists());
    assert!(!home.join(".config/opencode/plugins/brot.js").exists());
    assert!(!home.join(".codex/hooks.json").exists());
    assert_eq!(fs::read(&muse_managed).unwrap(), muse_managed_bytes);
    assert_eq!(fs::read_to_string(&muse_cfg).unwrap(), muse_cfg_text);

    // No-op uninstall under --no-input without --yes exits 0 (nothing to confirm).
    brot_in(home, home)
        .args(["skill", "uninstall", "--no-input"])
        .assert()
        .success();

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

#[cfg(unix)]
#[test]
fn mode_c_symlinks_and_plugin_stubs_are_never_mutated_or_deleted() {
    let tmp = crate::support::temp_dir("skill-mode-c-symlink");
    let home = tmp.join("home");
    let checkout = tmp.join("checkout/plugins/brot/skills/brot");
    fs::create_dir_all(&checkout).unwrap();
    fs::write(checkout.join("SKILL.md"), THIN_STUB_PLUGIN_MD).unwrap();
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(home.join(".agents/skills")).unwrap();
    // Mode C directory symlink (`~/.agents/skills/brot` -> checkout).
    symlink(&checkout, home.join(".agents/skills/brot")).unwrap();

    // Install skips symlinked plugin stub cleanly without touching checkout file (C1).
    let inst_plugin: Value = serde_json::from_slice(
        &brot_in(&home, &home)
            .args([
                "skill",
                "install",
                "--harness",
                "codex",
                "--skill-only",
                "-o",
                "json",
            ])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(inst_plugin["actions"][0]["outcome"], "skipped");
    assert!(
        fs::symlink_metadata(home.join(".agents/skills/brot"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(checkout.join("SKILL.md")).unwrap(),
        THIN_STUB_PLUGIN_MD
    );

    // Even `--force --yes` never edits through a symlink (H1).
    brot_in(&home, &home)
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
        fs::read_to_string(checkout.join("SKILL.md")).unwrap(),
        THIN_STUB_PLUGIN_MD
    );

    // And a symlink to a FOREIGN (non-plugin) file is refused with BROT503 even with --force --yes.
    let foreign_dir = tmp.join("foreign-skill");
    fs::create_dir_all(&foreign_dir).unwrap();
    fs::write(foreign_dir.join("SKILL.md"), "# foreign skill\n").unwrap();
    fs::create_dir_all(home.join(".claude/skills")).unwrap();
    symlink(&foreign_dir, home.join(".claude/skills/brot")).unwrap();
    brot_in(&home, &home)
        .args([
            "skill",
            "install",
            "--harness",
            "claude-code",
            "--skill-only",
            "--force",
            "--yes",
            "--no-input",
        ])
        .assert()
        .code(5)
        .stdout("");
    assert_eq!(
        fs::read_to_string(foreign_dir.join("SKILL.md")).unwrap(),
        "# foreign skill\n"
    );

    // Uninstall leaves BOTH symlink and checkout file completely untouched (C1).
    brot_in(&home, &home)
        .args([
            "skill",
            "uninstall",
            "--harness",
            "codex",
            "--yes",
            "--no-input",
        ])
        .assert()
        .success();
    assert!(
        fs::symlink_metadata(home.join(".agents/skills/brot"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        fs::read_to_string(checkout.join("SKILL.md")).unwrap(),
        THIN_STUB_PLUGIN_MD
    );

    // Also verify a regular copied plugin stub is never deleted by uninstall (C1).
    fs::create_dir_all(home.join(".claude/skills/brot")).unwrap();
    fs::write(
        home.join(".claude/skills/brot/SKILL.md"),
        THIN_STUB_PLUGIN_MD,
    )
    .unwrap();
    brot_in(&home, &home)
        .args([
            "skill",
            "uninstall",
            "--harness",
            "claude-code",
            "--yes",
            "--no-input",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(home.join(".claude/skills/brot/SKILL.md")).unwrap(),
        THIN_STUB_PLUGIN_MD
    );
}

#[cfg(unix)]
#[test]
fn symlinked_settings_file_is_refused_even_with_force_and_permissions_are_preserved() {
    let tmp = crate::support::temp_dir("skill-symlink-settings");
    let home = tmp.join("home");
    let repo = tmp.join("repo");
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join(".claude")).unwrap();
    let user_settings = home.join(".claude/settings.json");
    let original = r#"{"secret":"keep"}"#;
    fs::write(&user_settings, original).unwrap();
    fs::set_permissions(&user_settings, fs::Permissions::from_mode(0o600)).unwrap();

    // Project `.claude/settings.json` -> user `~/.claude/settings.json`.
    let proj_settings = repo.join(".claude/settings.json");
    symlink(&user_settings, &proj_settings).unwrap();

    // Project install must refuse symlink even with `--force --yes` (H1), and must
    // not half-install the skill (H13).
    brot_in(&home, &repo)
        .args([
            "skill",
            "install",
            "--project",
            "--harness",
            "claude-code",
            "--force",
            "--yes",
            "--no-input",
        ])
        .assert()
        .code(5)
        .stdout("");
    assert!(
        fs::symlink_metadata(&proj_settings)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read_to_string(&user_settings).unwrap(), original);
    assert!(!repo.join(".claude/skills/brot/SKILL.md").exists());

    // User-scope install on the `0600` regular file preserves `0600` on install & uninstall (H6).
    brot_in(&home, &home)
        .args(["skill", "install", "--harness", "claude-code"])
        .assert()
        .success();
    assert_eq!(
        fs::metadata(&user_settings).unwrap().permissions().mode() & 0o777,
        0o600
    );

    brot_in(&home, &home)
        .args([
            "skill",
            "uninstall",
            "--harness",
            "claude-code",
            "--yes",
            "--no-input",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::metadata(&user_settings).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn custom_brot_hooks_empty_arrays_and_antigravity_disabled_group_are_preserved() {
    let home = crate::support::temp_dir("skill-hook-fidelity");
    let home = home.as_path();
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(home.join(".gemini/config")).unwrap();

    // H2: Custom brot hook + pre-existing empty array blocks duplicate install.
    let custom_claude = r#"{
  "hooks": {
    "Notification": [],
    "SessionStart": [
      {
        "hooks": [
          {"type": "command", "command": "echo must-keep; brot hook claude-code session-start"}
        ]
      }
    ]
  }
}"#;
    fs::write(home.join(".claude/settings.json"), custom_claude).unwrap();
    brot_in(home, home)
        .args(["skill", "install", "--harness", "claude-code"])
        .assert()
        .code(5)
        .stdout("");
    assert_eq!(
        fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
        custom_claude
    );

    // H2: Uninstall removes ONLY exact CLI-owned handlers, preserving custom brot handler & empty array.
    let mixed_claude = r#"{
  "hooks": {
    "Notification": [],
    "SessionStart": [
      {
        "hooks": [
          {"type": "command", "command": "echo must-keep; brot hook claude-code session-start"},
          {"type": "command", "command": "if command -v brot >/dev/null 2>&1; then brot hook claude-code session-start; fi"}
        ]
      }
    ]
  }
}"#;
    fs::write(home.join(".claude/settings.json"), mixed_claude).unwrap();
    brot_in(home, home)
        .args([
            "skill",
            "uninstall",
            "--harness",
            "claude-code",
            "--yes",
            "--no-input",
        ])
        .assert()
        .success();
    let after_claude: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert_eq!(after_claude["hooks"]["Notification"], serde_json::json!([]));
    assert_eq!(
        after_claude["hooks"]["SessionStart"][0]["hooks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        after_claude["hooks"]["SessionStart"][0]["hooks"][0]["command"],
        "echo must-keep; brot hook claude-code session-start"
    );

    // H3: A foreign `"brot"` group containing zero brot handlers is refused without --force.
    fs::write(
        home.join(".gemini/config/hooks.json"),
        r#"{
  "brot": {
    "enabled": false,
    "Stop": [{"type": "command", "command": "echo foreign-group"}]
  }
}"#,
    )
    .unwrap();
    brot_in(home, home)
        .args(["skill", "install", "--harness", "antigravity"])
        .assert()
        .code(5)
        .stdout("");

    // H3: An existing brot `"brot"` group where the user set `"enabled": false` and added
    // a sibling handler preserves both across install reconciliation and uninstall.
    fs::write(
        home.join(".gemini/config/hooks.json"),
        r#"{
  "brot": {
    "enabled": false,
    "SessionStart": [{"type": "command", "command": "if command -v brot >/dev/null 2>&1; then brot hook antigravity session-start; else printf '{}\\n'; fi"}],
    "Stop": [{"type": "command", "command": "echo keep-my-stop"}]
  }
}"#,
    )
    .unwrap();
    brot_in(home, home)
        .args(["skill", "install", "--harness", "antigravity"])
        .assert()
        .success();
    let agy_inst: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap())
            .unwrap();
    assert_eq!(agy_inst["brot"]["enabled"], false);
    assert_eq!(agy_inst["brot"]["Stop"][0]["command"], "echo keep-my-stop");
    assert_eq!(agy_inst["brot"]["Stop"].as_array().unwrap().len(), 2);

    brot_in(home, home)
        .args([
            "skill",
            "uninstall",
            "--harness",
            "antigravity",
            "--yes",
            "--no-input",
        ])
        .assert()
        .success();
    let agy_after: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap())
            .unwrap();
    assert_eq!(agy_after["brot"]["enabled"], false);
    assert_eq!(agy_after["brot"]["Stop"].as_array().unwrap().len(), 1);
    assert_eq!(agy_after["brot"]["Stop"][0]["command"], "echo keep-my-stop");

    // H3: Sibling Antigravity group containing a brot hook blocks duplicate install.
    fs::write(
        home.join(".gemini/config/hooks.json"),
        r#"{"custom":{"SessionStart":[{"type":"command","command":"brot hook antigravity session-start"}]}}"#,
    )
    .unwrap();
    brot_in(home, home)
        .args(["skill", "install", "--harness", "antigravity"])
        .assert()
        .code(5)
        .stdout("");
}

#[test]
fn hand_edited_files_filtered_uninstall_and_json_integrity_guards() {
    let home = crate::support::temp_dir("skill-ownership-json");
    let home = home.as_path();
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::create_dir_all(home.join(".config/muse")).unwrap();
    fs::create_dir_all(home.join(".config/opencode/plugins")).unwrap();

    // H4: Hand-edited CLI stub & hand-edited brot.js (keeping markers) are treated as foreign.
    let edited_stub = format!("{THIN_STUB_CLI_MD}\n# Local user addition\n");
    fs::create_dir_all(home.join(".claude/skills/brot")).unwrap();
    fs::write(home.join(".claude/skills/brot/SKILL.md"), &edited_stub).unwrap();
    let edited_js = format!("{OPENCODE_BROT_JS_CLI}\n// local user tweak\n");
    fs::write(home.join(".config/opencode/plugins/brot.js"), &edited_js).unwrap();

    brot_in(home, home)
        .args([
            "skill",
            "install",
            "--harness",
            "claude-code",
            "--skill-only",
        ])
        .assert()
        .code(5)
        .stdout("");
    brot_in(home, home)
        .args(["skill", "install", "--harness", "opencode"])
        .assert()
        .code(5)
        .stdout("");

    // Uninstall never deletes hand-edited files.
    brot_in(home, home)
        .args([
            "skill",
            "uninstall",
            "--harness",
            "claude-code",
            "--harness",
            "opencode",
            "--yes",
            "--no-input",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(home.join(".claude/skills/brot/SKILL.md")).unwrap(),
        edited_stub
    );
    assert_eq!(
        fs::read_to_string(home.join(".config/opencode/plugins/brot.js")).unwrap(),
        edited_js
    );

    // H7: Install for both Codex and Muse, then filtered uninstall for Muse preserves shared skill.
    brot_in(home, home)
        .args([
            "skill",
            "install",
            "--harness",
            "codex",
            "--harness",
            "muse",
        ])
        .assert()
        .success();
    assert!(home.join(".agents/skills/brot/SKILL.md").exists());

    brot_in(home, home)
        .args([
            "skill",
            "uninstall",
            "--harness",
            "muse",
            "--yes",
            "--no-input",
        ])
        .assert()
        .success();
    assert!(
        home.join(".agents/skills/brot/SKILL.md").exists(),
        "filtered uninstall for Muse must preserve shared skill while Codex uses it"
    );

    // Uninstalling Codex too STILL preserves shared skill because OpenCode is detected in home.
    brot_in(home, home)
        .args([
            "skill",
            "uninstall",
            "--harness",
            "codex",
            "--yes",
            "--no-input",
        ])
        .assert()
        .success();
    assert!(
        home.join(".agents/skills/brot/SKILL.md").exists(),
        "shared skill remains while OpenCode is still detected"
    );

    // Uninstalling all remaining consumers removes the shared skill cleanly.
    brot_in(home, home)
        .args([
            "skill",
            "uninstall",
            "--harness",
            "codex",
            "--harness",
            "muse",
            "--harness",
            "opencode",
            "--yes",
            "--no-input",
        ])
        .assert()
        .success();
    assert!(!home.join(".agents/skills/brot/SKILL.md").exists());

    // M6 & H13: Duplicate keys, lossy >64-bit integer, and malformed group refuse cleanly
    // without corrupting settings.json or installing Claude skill.
    fs::remove_file(home.join(".claude/skills/brot/SKILL.md")).unwrap();
    for bad_json in [
        r#"{"hooks":{},"hooks":{}}"#,
        r#"{"big":999999999999999999999,"hooks":{}}"#,
        r#"{"hooks":{"SessionStart":[{}]}}"#,
    ] {
        fs::write(home.join(".claude/settings.json"), bad_json).unwrap();
        brot_in(home, home)
            .args(["skill", "install", "--harness", "claude-code"])
            .assert()
            .code(5)
            .stdout("");
        assert_eq!(
            fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
            bad_json
        );
        assert!(
            !home.join(".claude/skills/brot/SKILL.md").exists(),
            "whole-harness preflight must not install skill when hooks conflict"
        );
    }
}

#[test]
fn plugin_scope_precedence_inline_codex_hooks_and_error_envelopes() {
    let tmp = crate::support::temp_dir("skill-scope-errors");
    let home = tmp.join("home");
    let repo = tmp.join("repo");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();

    // User-scope Claude plugin suppresses `--project` duplicate install (H10).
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

    let proj_inst: Value = serde_json::from_slice(
        &brot_in(&home, &repo)
            .args([
                "skill",
                "install",
                "--project",
                "--harness",
                "claude-code",
                "-o",
                "json",
            ])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    for a in proj_inst["actions"].as_array().unwrap() {
        assert_eq!(a["outcome"], "skipped", "{a}");
    }
    assert!(!repo.join(".claude/settings.json").exists());
    assert!(!repo.join(".claude/skills/brot/SKILL.md").exists());

    // H11: Inline Codex config.toml [hooks] prevents duplicate hooks.json write.
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::write(
        home.join(".codex/config.toml"),
        "[hooks.session_start]\ncommand = \"brot hook codex session-start\"\n",
    )
    .unwrap();
    brot_in(&home, &home)
        .args(["skill", "install", "--harness", "codex"])
        .assert()
        .code(5)
        .stdout("");
    assert!(!home.join(".codex/hooks.json").exists());

    // H12: Single-target conflict across json, jsonl, name, and table emits EMPTY stdout
    // and structured stderr error (exit 5).
    for fmt in ["json", "jsonl", "name", "table"] {
        let out = brot_in(&home, &home)
            .args(["skill", "install", "--harness", "codex", "-o", fmt])
            .assert()
            .code(5)
            .stdout("")
            .get_output()
            .stderr
            .clone();
        let stderr = String::from_utf8(out).unwrap();
        assert!(stderr.contains("BROT503"), "fmt={fmt}: {stderr}");
    }

    // H12: Multi-harness batch with 1 success (antigravity) + 1 conflict (codex) exits 1.
    fs::create_dir_all(home.join(".gemini/config")).unwrap();
    brot_in(&home, &home)
        .args([
            "skill",
            "install",
            "--harness",
            "codex",
            "--harness",
            "antigravity",
        ])
        .assert()
        .code(1);

    // H13: Directory at `.codex/hooks.json` fails BROT101 (exit 1) on BOTH install and uninstall.
    fs::remove_file(home.join(".codex/config.toml")).unwrap();
    fs::create_dir_all(home.join(".codex/hooks.json")).unwrap();
    brot_in(&home, &home)
        .args(["skill", "install", "--harness", "codex"])
        .assert()
        .code(1)
        .stdout("");
    brot_in(&home, &home)
        .args([
            "skill",
            "uninstall",
            "--harness",
            "codex",
            "--yes",
            "--no-input",
        ])
        .assert()
        .code(1)
        .stdout("");
    fs::remove_dir(home.join(".codex/hooks.json")).unwrap();

    // H13: Unset HOME + CODEX_HOME errors cleanly on uninstall (not silent exit 0).
    let mut no_home = cargo_bin_cmd!("brot");
    no_home
        .timeout(Duration::from_secs(10))
        .current_dir(&home)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .args([
            "skill",
            "uninstall",
            "--harness",
            "codex",
            "--yes",
            "--no-input",
        ])
        .assert()
        .code(1)
        .stdout("");
}

#[cfg(unix)]
#[test]
fn opencode_hook_only_ambiguity_project_root_and_non_utf8_paths() {
    let tmp = crate::support::temp_dir("skill-opencode-project");
    let home = tmp.join("home");
    let repo = tmp.join("repo");
    let sub = repo.join("sub/nested");
    let checkout = tmp.join("checkout/plugins/brot/opencode");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(&sub).unwrap();
    fs::create_dir_all(&checkout).unwrap();
    fs::write(checkout.join("brot.js"), OPENCODE_BROT_JS_PLUGIN).unwrap();

    // M2: OpenCode hooks-only symlink does NOT hide missing skill.
    fs::create_dir_all(home.join(".config/opencode/plugins")).unwrap();
    symlink(
        checkout.join("brot.js"),
        home.join(".config/opencode/plugins/brot.js"),
    )
    .unwrap();

    let st: Value = serde_json::from_slice(
        &brot_in(&home, &home)
            .args(["skill", "status", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    let oc = st["harnesses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["harness"] == "opencode")
        .unwrap();
    assert_eq!(oc["hook_status"], "plugin");
    assert_eq!(oc["skill_status"], "missing");

    brot_in(&home, &home)
        .args(["skill", "install", "--harness", "opencode", "--skill-only"])
        .assert()
        .success();
    assert!(home.join(".agents/skills/brot/SKILL.md").exists());

    // M2: Ambiguous sibling OpenCode plugin (`const tool = "brot"`) blocks duplicate brot.js.
    fs::remove_file(home.join(".config/opencode/plugins/brot.js")).unwrap();
    fs::write(
        home.join(".config/opencode/plugins/custom.js"),
        "export const plugin = () => { const tool = 'brot'; return tool; };\n",
    )
    .unwrap();
    brot_in(&home, &home)
        .args(["skill", "install", "--harness", "opencode"])
        .assert()
        .code(5)
        .stdout("");

    // M4: Running `--project` from nested subdir writes into `.git` root, and a repeat
    // auto-detect `--project` install does NOT falsely detect Antigravity from `.agents/` alone.
    brot_in(&home, &sub)
        .args(["skill", "install", "--project", "--harness", "codex"])
        .assert()
        .success();
    assert!(repo.join(".agents/skills/brot/SKILL.md").exists());
    assert!(repo.join(".codex/hooks.json").exists());
    assert!(!sub.join(".agents/skills/brot/SKILL.md").exists());

    brot_in(&home, &sub)
        .args(["skill", "install", "--project"])
        .assert()
        .success();
    assert!(
        !repo.join(".agents/hooks.json").exists(),
        "repeat --project must not falsely detect Antigravity from shared .agents/ dir"
    );

    // M7: Non-UTF-8 CLAUDE_CONFIG_DIR writes into exact OS path (no U+FFFD sibling)
    // on filesystems that allow non-UTF-8 filenames (APFS rejects invalid UTF-8 with EILSEQ;
    // SystemSkillInstall unit tests also assert OsString byte preservation unconditionally).
    let mut raw = tmp.as_os_str().as_encoded_bytes().to_vec();
    raw.extend_from_slice(b"/claude-\xff-dir");
    let non_utf8_dir = std::path::PathBuf::from(std::ffi::OsString::from_vec(raw));
    if fs::create_dir_all(&non_utf8_dir).is_ok() {
        brot_in(&home, &home)
            .env("CLAUDE_CONFIG_DIR", &non_utf8_dir)
            .args([
                "skill",
                "install",
                "--harness",
                "claude-code",
                "--skill-only",
            ])
            .assert()
            .success();
        assert!(non_utf8_dir.join("skills/brot/SKILL.md").exists());
        assert!(!tmp.join("claude-\u{FFFD}-dir").exists());
    }
}

#[test]
fn project_scope_and_version_capabilities_and_guide_runtime_workflow() {
    let tmp = crate::support::temp_dir("skill-project-workflow");
    let home = tmp.join("home");
    let repo = tmp.join("repo");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();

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

    // M11: Representative runtime execution of the guide's canonical command flow:
    // doctor --fix -> register 2 objects -> object-cleaned blocker on distinct objects ->
    // blocker resolve -> object clean --dry-run -o json -> object clean -> object restore.
    brot_in(&home, &home)
        .args(["doctor", "--fix"])
        .assert()
        .success();
    let scratch = home.join("scratch-artifact.txt");
    let prereq = home.join("prereq-artifact.txt");
    fs::write(&scratch, "temp\n").unwrap();
    fs::write(&prereq, "prereq\n").unwrap();

    let obj_id = String::from_utf8(
        brot_in(&home, &home)
            .env("BROT_SESSION", "claude-code:guide-workflow-ses")
            .args([
                "object",
                "register",
                "--type",
                "file",
                scratch.to_str().unwrap(),
                "--note",
                "temp artifact",
                "-o",
                "name",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap()
    .trim()
    .to_owned();
    let prereq_id = String::from_utf8(
        brot_in(&home, &home)
            .env("BROT_SESSION", "claude-code:guide-workflow-ses")
            .args([
                "object",
                "register",
                "--type",
                "file",
                prereq.to_str().unwrap(),
                "--note",
                "prereq artifact",
                "-o",
                "name",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap()
    .trim()
    .to_owned();

    let blk_id = String::from_utf8(
        brot_in(&home, &home)
            .env("BROT_SESSION", "claude-code:guide-workflow-ses")
            .args([
                "blocker",
                "add",
                &obj_id,
                "--condition",
                "object-cleaned",
                "--ref",
                &prereq_id,
                "-o",
                "name",
            ])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap()
    .trim()
    .to_owned();

    brot_in(&home, &home)
        .env("BROT_SESSION", "claude-code:guide-workflow-ses")
        .args([
            "blocker",
            "resolve",
            &blk_id,
            "--note",
            "cleared in workflow check",
        ])
        .assert()
        .success();

    let plan: Value = serde_json::from_slice(
        &brot_in(&home, &home)
            .env("BROT_SESSION", "claude-code:guide-workflow-ses")
            .args(["object", "clean", &obj_id, "--dry-run", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert!(plan["clean"]["objects"][0]["plan"].is_object(), "{plan}");
    assert!(scratch.exists(), "dry-run must not remove file");

    brot_in(&home, &home)
        .env("BROT_SESSION", "claude-code:guide-workflow-ses")
        .args(["object", "clean", &obj_id, "--yes", "--no-input"])
        .assert()
        .success();
    assert!(!scratch.exists());

    brot_in(&home, &home)
        .env("BROT_SESSION", "claude-code:guide-workflow-ses")
        .args(["object", "restore", &obj_id])
        .assert()
        .success();
    assert!(scratch.exists());
}
