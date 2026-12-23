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
fn skill_view_is_pure_static_and_session_current_is_fail_open_sanitizing_broken_config() {
    let tmp = crate::support::temp_dir("skill-view");
    let bad_cfg = tmp.join("bad.toml");
    // M1: untrusted value containing newline, Markdown heading, and ANSI escape.
    fs::write(
        &bad_cfg,
        "[clean]\npolicy = \"bad\\n# Injected Heading\\u001b[31m\"\n",
    )
    .unwrap();

    // `brot skill view` is 100% pure static: pinned `"v": 1`, zero `environment`
    // probing, identical under broken config & missing DB, never creates brot.db,
    // and line 1 literally points to `brot session current -o json` & `brot status -o json`.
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
    assert_eq!(doc["v"], 1);
    assert_eq!(doc["mode"], "overview");
    assert!(
        doc.get("environment").is_none(),
        "pure static skill view must not probe environment: {doc}"
    );
    let content = doc["content"].as_str().unwrap();
    let first_line = content.lines().next().unwrap_or_default();
    assert!(
        first_line.contains("brot session current -o json")
            && first_line.contains("brot status -o json"),
        "line 1 must point to session current and status: {first_line:?}"
    );
    assert!(!content.contains("Injected Heading"));
    assert!(!content.contains('\x1b'));
    assert!(
        !tmp.join("db/brot.db").exists(),
        "brot skill view must never create brot.db"
    );

    // Table/markdown view is identical with or without broken config and never probes live state.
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
    let md_clean = String::from_utf8(
        brot_in(&tmp, &tmp)
            .args(["skill", "view", "-o", "table"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert_eq!(md, md_clean, "skill view must be 100% pure static");

    // Live fail-open broken-config sanitization lives on `brot session current`.
    let cur_out = brot_in(&tmp, &tmp)
        .args([
            "--config",
            bad_cfg.to_str().unwrap(),
            "session",
            "current",
            "-o",
            "json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let cur: Value = serde_json::from_slice(&cur_out).unwrap();
    assert_eq!(cur["v"], 1);
    assert_eq!(cur["config"]["status"], "invalid");
    let warning = cur["config"]["warning"].as_str().unwrap();
    assert!(warning.contains("BROT203"), "{warning}");
    assert!(!warning.contains("Injected Heading"), "{warning}");
    assert!(!warning.contains('\x1b'), "{warning}");
    assert_eq!(cur["database"]["status"], "missing");
    assert!(
        !tmp.join("db/brot.db").exists(),
        "brot session current must never create brot.db"
    );

    let cur_table = String::from_utf8(
        brot_in(&tmp, &tmp)
            .args([
                "--config",
                bad_cfg.to_str().unwrap(),
                "session",
                "current",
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
    assert!(!cur_table.contains("Injected Heading"), "{cur_table}");
    assert!(!cur_table.contains('\x1b'), "{cur_table}");
    assert!(cur_table.contains("BROT203"), "{cur_table}");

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
fn session_current_and_skill_view_are_strictly_read_only_on_wal_db_and_reject_hollow_db() {
    let tmp = crate::support::temp_dir("skill-wal-readonly");
    let db_path = tmp.join("db/brot.db");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    // Initialize a real DB via `brot doctor --fix`, then keep a writer open with
    // uncheckpointed WAL frames (`NEW-L2`: writer stays open so WAL is guaranteed non-empty).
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

    let wal_path = tmp.join("db/brot.db-wal");
    let db_bytes_before = fs::read(&db_path).unwrap();
    let wal_bytes_before = fs::read(&wal_path).expect("expected non-empty -wal file");
    assert!(
        !wal_bytes_before.is_empty(),
        "WAL file must hold pending frames before brot skill view / session current"
    );

    // Pure static `skill view` touches neither DB nor WAL.
    let sv: Value = serde_json::from_slice(
        &brot_in(&tmp, &tmp)
            .args(["skill", "view", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(sv["v"], 1);
    assert!(sv.get("environment").is_none());

    // Live read-only `session current` reads WAL DB without checkpointing or mutating.
    let doc: Value = serde_json::from_slice(
        &brot_in(&tmp, &tmp)
            .args(["session", "current", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(doc["database"]["status"], "ready");

    // Main DB bytes and pending WAL frames must remain byte-for-byte identical.
    assert_eq!(
        fs::read(&db_path).unwrap(),
        db_bytes_before,
        "brot skill view / session current must not checkpoint or mutate brot.db"
    );
    assert_eq!(
        fs::read(&wal_path).unwrap(),
        wal_bytes_before,
        "brot skill view / session current must not truncate/checkpoint -wal"
    );
    drop(writer);

    // H8: A database missing a core table (e.g. `blockers` dropped) must NOT report ready.
    let missing_table_db = tmp.join("db/missing_blockers.db");
    fs::copy(&db_path, &missing_table_db).unwrap();
    {
        let conn = rusqlite::Connection::open(&missing_table_db).unwrap();
        conn.execute("DROP TABLE blockers", []).unwrap();
    }
    let missing_doc: Value = serde_json::from_slice(
        &brot_in(&tmp, &tmp)
            .env("BROT_DB", &missing_table_db)
            .args(["session", "current", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(missing_doc["database"]["status"], "unreadable");

    // Version-only SQLite DB (user_version == latest, zero tables) must NOT report ready (H8).
    let hollow_db = tmp.join("db/hollow.db");
    let conn = rusqlite::Connection::open(&hollow_db).unwrap();
    let latest = i64::try_from(bitrot_sanitation::sqlite::latest_version()).unwrap();
    conn.pragma_update(None, "user_version", latest).unwrap();
    drop(conn);

    let hollow_doc: Value = serde_json::from_slice(
        &brot_in(&tmp, &tmp)
            .env("BROT_DB", &hollow_db)
            .args(["session", "current", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(hollow_doc["database"]["status"], "unreadable");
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

    // Unfiltered uninstall (omitting --harness) removes the shared skill cleanly
    // while leaving hand-edited Claude SKILL.md and edited OpenCode brot.js untouched.
    brot_in(home, home)
        .args(["skill", "uninstall", "--yes", "--no-input"])
        .assert()
        .success();
    assert!(!home.join(".agents/skills/brot/SKILL.md").exists());
    assert!(home.join(".claude/skills/brot/SKILL.md").exists());
    assert!(home.join(".config/opencode/plugins/brot.js").exists());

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

    // H11: Valid inline Codex config.toml [[hooks.SessionStart]] cleanly skips
    // duplicate hooks.json creation (exit 0, outcome=skipped).
    fs::create_dir_all(home.join(".codex")).unwrap();
    fs::write(
        home.join(".codex/config.toml"),
        "[[hooks.SessionStart]]\nhooks = [{ type = \"command\", command = \"brot hook codex session-start\" }]\n",
    )
    .unwrap();
    let inline_codex: Value = serde_json::from_slice(
        &brot_in(&home, &home)
            .args(["skill", "install", "--harness", "codex", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    let hook_act = inline_codex["actions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["target"] == "hooks")
        .unwrap();
    assert_eq!(hook_act["outcome"], "skipped", "{hook_act}");
    assert!(!home.join(".codex/hooks.json").exists());

    // H11: Malformed inline Codex config.toml [hooks] fails safely with BROT503 (exit 5).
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

    // H13: Codex + Antigravity share `~/.agents/skills/brot/SKILL.md`, so malformed
    // Codex hooks block the shared group (exit 5, zero half-installed Antigravity hooks).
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
        .code(5)
        .stdout("");
    assert!(!home.join(".gemini/config/hooks.json").exists());

    // H12: Multi-harness batch across independent skill groups — 1 clean success
    // (claude-code in a home without a Claude plugin) + 1 conflict (codex) — exits 1.
    let batch_home = tmp.join("batch-home");
    fs::create_dir_all(batch_home.join(".claude")).unwrap();
    fs::create_dir_all(batch_home.join(".codex")).unwrap();
    fs::write(
        batch_home.join(".codex/config.toml"),
        "[hooks.session_start]\ncommand = \"brot hook codex session-start\"\n",
    )
    .unwrap();
    brot_in(&batch_home, &batch_home)
        .args([
            "skill",
            "install",
            "--harness",
            "codex",
            "--harness",
            "claude-code",
        ])
        .assert()
        .code(1);
    assert!(batch_home.join(".claude/settings.json").exists());
    assert!(batch_home.join(".claude/skills/brot/SKILL.md").exists());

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

#[cfg(unix)]
#[test]
fn codex_confirm_h1_h2_h3_h7_h10_h11_h12_h13_new_findings_end_to_end() {
    let tmp = crate::support::temp_dir("skill-codex-confirm-e2e");
    let home = tmp.join("home");
    let repo = tmp.join("repo");
    let sub = repo.join("nested/sub");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(&sub).unwrap();

    // H1: External CLAUDE_CONFIG_DIR pointing to a symlink refuses even with --force --yes.
    let real_claude = tmp.join("real-claude");
    let link_claude = tmp.join("link-claude");
    fs::create_dir_all(&real_claude).unwrap();
    symlink(&real_claude, &link_claude).unwrap();
    brot_in(&home, &repo)
        .env("CLAUDE_CONFIG_DIR", &link_claude)
        .args([
            "skill",
            "install",
            "--harness",
            "claude-code",
            "--force",
            "--yes",
        ])
        .assert()
        .code(5)
        .stdout("");
    assert!(!real_claude.join("settings.json").exists());
    assert!(!real_claude.join("skills/brot/SKILL.md").exists());

    // H2: Custom matcher on a canonical Claude brot hook is NOT owned (refused on install, preserved on uninstall).
    fs::create_dir_all(home.join(".claude")).unwrap();
    let custom_matcher_settings = r#"{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Custom",
        "hooks": [
          {
            "type": "command",
            "command": "if command -v brot >/dev/null 2>&1; then brot hook claude-code pre-tool-use; else printf '{}\\n'; fi"
          }
        ]
      }
    ]
  }
}"#;
    fs::write(home.join(".claude/settings.json"), custom_matcher_settings).unwrap();
    brot_in(&home, &repo)
        .args(["skill", "install", "--harness", "claude-code"])
        .assert()
        .code(5)
        .stdout("");
    assert_eq!(
        fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
        custom_matcher_settings
    );
    brot_in(&home, &repo)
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
    let still_custom: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert_eq!(still_custom["hooks"]["PreToolUse"][0]["matcher"], "Custom");
    fs::remove_file(home.join(".claude/settings.json")).unwrap();

    // H3 + NEW-M1: Antigravity `$schema` + disabled-only `{"brot":{"enabled":false}}`
    // survives install -> uninstall -> reinstall, while malformed nested groups fail BROT503.
    fs::create_dir_all(home.join(".gemini/config")).unwrap();
    fs::write(
        home.join(".gemini/config/hooks.json"),
        r#"{
  "$schema": "https://example.invalid/hooks.schema.json",
  "brot": {
    "enabled": false
  }
}"#,
    )
    .unwrap();
    brot_in(&home, &repo)
        .args(["skill", "install", "--harness", "antigravity"])
        .assert()
        .success();
    let agy_inst: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap())
            .unwrap();
    assert_eq!(
        agy_inst["$schema"],
        "https://example.invalid/hooks.schema.json"
    );
    assert_eq!(agy_inst["brot"]["enabled"], false);
    assert!(agy_inst["brot"]["SessionStart"].is_array());

    brot_in(&home, &repo)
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
    let agy_uninst: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap())
            .unwrap();
    assert_eq!(
        agy_uninst["$schema"],
        "https://example.invalid/hooks.schema.json"
    );
    assert_eq!(agy_uninst["brot"]["enabled"], false);
    assert!(agy_uninst["brot"].get("SessionStart").is_none());

    // Reinstall preserves disabled state again.
    brot_in(&home, &repo)
        .args(["skill", "install", "--harness", "antigravity"])
        .assert()
        .success();
    let agy_reinst: Value =
        serde_json::from_str(&fs::read_to_string(home.join(".gemini/config/hooks.json")).unwrap())
            .unwrap();
    assert_eq!(agy_reinst["brot"]["enabled"], false);

    // NEW-M1: Malformed nested Antigravity group (missing `"hooks"`) rejected with BROT503.
    fs::write(
        home.join(".gemini/config/hooks.json"),
        r#"{"other":{"PreToolUse":[{"matcher":"Bash"}]}}"#,
    )
    .unwrap();
    brot_in(&home, &repo)
        .args(["skill", "install", "--harness", "antigravity"])
        .assert()
        .code(5)
        .stdout("");
    fs::remove_file(home.join(".gemini/config/hooks.json")).unwrap();

    // H7: Empty home — `install --harness codex --skill-only` followed by `uninstall --harness muse --yes`
    // must keep the shared stub because Muse is not detected; unfiltered uninstall removes it.
    let empty_home = tmp.join("empty-home");
    fs::create_dir_all(&empty_home).unwrap();
    brot_in(&empty_home, &empty_home)
        .args(["skill", "install", "--harness", "codex", "--skill-only"])
        .assert()
        .success();
    assert!(empty_home.join(".agents/skills/brot/SKILL.md").exists());
    brot_in(&empty_home, &empty_home)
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
        empty_home.join(".agents/skills/brot/SKILL.md").exists(),
        "filtered uninstall for undetected Muse must not delete shared Codex stub"
    );
    brot_in(&empty_home, &empty_home)
        .args(["skill", "uninstall", "--yes", "--no-input"])
        .assert()
        .success();
    assert!(!empty_home.join(".agents/skills/brot/SKILL.md").exists());

    // H10 + H11: Project-first Codex install updates live `skill view` AND prevents
    // duplicate user-scope ~/.codex/hooks.json; project .codex/config.toml also prevents duplicate.
    let proj_home = tmp.join("proj-home");
    let proj_repo = tmp.join("proj-repo");
    fs::create_dir_all(&proj_home).unwrap();
    fs::create_dir_all(proj_repo.join(".git")).unwrap();
    brot_in(&proj_home, &proj_repo)
        .args(["skill", "install", "--project", "--harness", "codex"])
        .assert()
        .success();
    assert!(proj_repo.join(".codex/hooks.json").exists());
    let live_codex: Value = serde_json::from_slice(
        &brot_in(&proj_home, &proj_repo)
            .env("CODEX_THREAD_ID", "thread-1")
            .args(["session", "current", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert!(
        live_codex["integration"]["summary"]
            .as_str()
            .unwrap()
            .starts_with("declared"),
        "expected declared hooks for project Codex install, got {}",
        live_codex["integration"]
    );
    brot_in(&proj_home, &proj_repo)
        .args(["skill", "install", "--harness", "codex"])
        .assert()
        .success();
    assert!(
        !proj_home.join(".codex/hooks.json").exists(),
        "user install must not create duplicate ~/.codex/hooks.json when project .codex/hooks.json exists"
    );

    // H11: Project .codex/config.toml inline hooks block duplicate project .codex/hooks.json.
    fs::remove_file(proj_repo.join(".codex/hooks.json")).unwrap();
    fs::write(
        proj_repo.join(".codex/config.toml"),
        "[[hooks.SessionStart]]\nhooks = [{ type = \"command\", command = \"brot hook codex session-start\" }]\n",
    )
    .unwrap();
    brot_in(&proj_home, &proj_repo)
        .args(["skill", "install", "--project", "--harness", "codex"])
        .assert()
        .success();
    assert!(!proj_repo.join(".codex/hooks.json").exists());

    // NEW-H2 + M8: Running FROM `$HOME` with enabled user Claude plugin (`special@my-mkt`)
    // skips direct targets AND uninstall hint names `special@my-mkt`.
    let home_plug = tmp.join("home-plug");
    let plug_root = home_plug.join("plugins/special");
    fs::create_dir_all(home_plug.join(".claude/plugins")).unwrap();
    fs::create_dir_all(plug_root.join("hooks")).unwrap();
    fs::write(
        plug_root.join("hooks/hooks.json"),
        bitrot_sanitation_core::skill::catalog::CLAUDE_HOOKS_JSON,
    )
    .unwrap();
    fs::write(
        home_plug.join(".claude/plugins/installed_plugins.json"),
        serde_json::json!({
            "version": 2,
            "plugins": {
                "special@my-mkt": [{
                    "scope": "user",
                    "installPath": plug_root.to_string_lossy(),
                    "version": "1.0.0"
                }]
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        home_plug.join(".claude/settings.json"),
        r#"{"enabledPlugins":{"special@my-mkt":true}}"#,
    )
    .unwrap();
    brot_in(&home_plug, &home_plug)
        .args(["skill", "install", "--harness", "claude-code"])
        .assert()
        .success();
    assert!(!home_plug.join(".claude/skills/brot/SKILL.md").exists());
    let uninst_hint: Value = serde_json::from_slice(
        &brot_in(&home_plug, &home_plug)
            .args([
                "skill",
                "uninstall",
                "--harness",
                "claude-code",
                "--yes",
                "--no-input",
                "-o",
                "json",
            ])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert!(
        uninst_hint["next_steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str().unwrap().contains("special@my-mkt")),
        "expected actual plugin ID in uninstall next_steps: {uninst_hint}"
    );

    // NEW-H3: Running `--project` from nested `<repo>/nested/sub` discovers workspace
    // Antigravity plugin at `<repo>/.agents/plugins/alt/hooks.json` and skips duplicate hooks.
    fs::create_dir_all(repo.join(".agents/plugins/alt")).unwrap();
    fs::write(
        repo.join(".agents/plugins/alt/hooks.json"),
        bitrot_sanitation_core::skill::catalog::ANTIGRAVITY_HOOKS_JSON,
    )
    .unwrap();
    brot_in(&home, &sub)
        .args(["skill", "install", "--project", "--harness", "antigravity"])
        .assert()
        .success();
    assert!(
        !repo.join(".agents/hooks.json").exists(),
        "nested --project must discover workspace plugin at repo root"
    );

    // NEW-H1: Renamed OpenCode plugin `plugins/renamed.js` suppresses duplicate `brot.js`
    // while STILL installing the shared skill.
    let oc_home = tmp.join("oc-home");
    fs::create_dir_all(oc_home.join(".config/opencode/plugins")).unwrap();
    fs::write(
        oc_home.join(".config/opencode/plugins/renamed.js"),
        OPENCODE_BROT_JS_PLUGIN,
    )
    .unwrap();
    brot_in(&oc_home, &oc_home)
        .args(["skill", "install", "--harness", "opencode"])
        .assert()
        .success();
    assert!(!oc_home.join(".config/opencode/plugins/brot.js").exists());
    assert!(oc_home.join(".agents/skills/brot/SKILL.md").exists());

    // NEW-M3: Dangling symlink at `~/.config/opencode/skills/brot/SKILL.md` fails (not exit 0).
    let oc_broken = tmp.join("oc-broken");
    fs::create_dir_all(oc_broken.join(".config/opencode/skills/brot")).unwrap();
    symlink(
        oc_broken.join("nonexistent-target.md"),
        oc_broken.join(".config/opencode/skills/brot/SKILL.md"),
    )
    .unwrap();
    brot_in(&oc_broken, &oc_broken)
        .args(["skill", "install", "--harness", "opencode", "--skill-only"])
        .assert()
        .code(1)
        .stdout("");

    // NEW-L1: Valid Codex inline TOML under a directory literally named `uncertain` skips cleanly (exit 0).
    let unc_dir = tmp.join("uncertain");
    fs::create_dir_all(&unc_dir).unwrap();
    fs::write(
        unc_dir.join("config.toml"),
        "[[hooks.SessionStart]]\nhooks = [{ type = \"command\", command = \"brot hook codex session-start\" }]\n",
    )
    .unwrap();
    brot_in(&empty_home, &empty_home)
        .env("CODEX_HOME", &unc_dir)
        .args(["skill", "install", "--harness", "codex"])
        .assert()
        .success();
    assert!(!unc_dir.join("hooks.json").exists());

    // H12: Mixed-code zero-success batch (foreign Claude skill BROT503 + dir at Codex skill BROT101)
    // emits EMPTY stdout and structured stderr across all 4 formats.
    let mix_home = tmp.join("mix-home");
    fs::create_dir_all(mix_home.join(".claude/skills/brot")).unwrap();
    fs::write(
        mix_home.join(".claude/skills/brot/SKILL.md"),
        "# custom foreign skill\n",
    )
    .unwrap();
    fs::create_dir_all(mix_home.join(".agents/skills/brot/SKILL.md")).unwrap();
    for fmt in ["json", "jsonl", "name", "table"] {
        let out = brot_in(&mix_home, &mix_home)
            .args([
                "skill",
                "install",
                "--harness",
                "claude-code",
                "--harness",
                "codex",
                "--skill-only",
                "-o",
                fmt,
            ])
            .assert()
            .failure()
            .stdout("")
            .get_output()
            .stderr
            .clone();
        let stderr = String::from_utf8(out).unwrap();
        assert!(
            !stderr.trim().is_empty(),
            "fmt={fmt}: expected stderr error"
        );
    }

    // H13: Symmetric preflight on BOTH install (foreign skill suppresses hooks)
    // AND uninstall (malformed settings suppresses skill deletion).
    let sym_home = tmp.join("sym-home");
    fs::create_dir_all(sym_home.join(".claude/skills/brot")).unwrap();
    fs::write(
        sym_home.join(".claude/skills/brot/SKILL.md"),
        "# foreign skill\n",
    )
    .unwrap();
    brot_in(&sym_home, &sym_home)
        .args(["skill", "install", "--harness", "claude-code"])
        .assert()
        .code(5)
        .stdout("");
    assert!(
        !sym_home.join(".claude/settings.json").exists(),
        "foreign skill must suppress installing Claude hooks"
    );
    fs::write(
        sym_home.join(".claude/skills/brot/SKILL.md"),
        THIN_STUB_CLI_MD,
    )
    .unwrap();
    fs::write(sym_home.join(".claude/settings.json"), "{invalid json").unwrap();
    brot_in(&sym_home, &sym_home)
        .args([
            "skill",
            "uninstall",
            "--harness",
            "claude-code",
            "--yes",
            "--no-input",
        ])
        .assert()
        .code(5)
        .stdout("");
    assert!(
        sym_home.join(".claude/skills/brot/SKILL.md").exists(),
        "malformed settings.json must suppress deleting Claude skill"
    );

    // M6 + NEW-M2: Lossy floats and deeply nested JSON (>64) are rejected with BROT503.
    let json_home = tmp.join("json-home");
    fs::create_dir_all(json_home.join(".claude")).unwrap();
    for bad in [
        r#"{"n": 9007199254740993.0}"#.to_owned(),
        r#"{"n": 1e-999}"#.to_owned(),
        format!(r#"{{"deep": {}{}}}"#, "[".repeat(80), "]".repeat(80)),
    ] {
        fs::write(json_home.join(".claude/settings.json"), &bad).unwrap();
        brot_in(&json_home, &json_home)
            .args(["skill", "install", "--harness", "claude-code"])
            .assert()
            .code(5)
            .stdout("");
        assert_eq!(
            fs::read_to_string(json_home.join(".claude/settings.json")).unwrap(),
            bad
        );
    }

    // M1: Markdown link delimiters inside disabled-hook path are escaped in live overview.
    let md_home = tmp.join("md-home");
    let tricky_claude = md_home.join("[help](other.md)");
    fs::create_dir_all(&tricky_claude).unwrap();
    fs::write(
        tricky_claude.join("settings.json"),
        r#"{"disableAllHooks": true}"#,
    )
    .unwrap();
    let live_md = String::from_utf8(
        brot_in(&md_home, &md_home)
            .env("CLAUDE_CONFIG_DIR", &tricky_claude)
            .env("CLAUDE_CODE_SESSION_ID", "ses-md")
            .args(["skill", "view", "-o", "table"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(
        !live_md.contains("[help](other.md)"),
        "raw Markdown link must be escaped in live overview:\n{live_md}"
    );

    // Borg1: status + install creates shared skill and reports manual-plugin-required for hooks.
    let borg_home = tmp.join("borg-home");
    fs::create_dir_all(borg_home.join(".borg1")).unwrap();
    let borg_inst: Value = serde_json::from_slice(
        &brot_in(&borg_home, &borg_home)
            .args(["skill", "install", "--harness", "borg1", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert!(borg_home.join(".agents/skills/brot/SKILL.md").exists());
    assert!(
        borg_inst["next_steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str().unwrap().contains("config.toml")),
        "expected Borg One config.toml guidance: {borg_inst}"
    );
}

#[cfg(unix)]
#[test]
fn skill_install_signals_during_lock_wait_exit_cleanly_without_writing() {
    let tmp = crate::support::temp_dir("skill-signals-lock");
    let home = tmp.join("home");
    let state = tmp.join("state");
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::create_dir_all(state.join("brot/locks")).unwrap();

    // Warm binary launch so startup is fast and deterministic.
    brot_in(&home, &home).args(["--version"]).assert().success();

    // Hold skill.lock exclusively in parent process so child blocks in acquire_skill_lock.
    let lock_path = state.join("brot/locks/skill.lock");
    let lock_file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    rustix::fs::flock(&lock_file, rustix::fs::FlockOperation::LockExclusive).unwrap();

    let bin = assert_cmd::cargo::cargo_bin!("brot");
    for (sig, expected_code) in [
        (rustix::process::Signal::INT, 130),
        (rustix::process::Signal::TERM, 143),
        (rustix::process::Signal::HUP, 129),
    ] {
        let child = std::process::Command::new(bin)
            .current_dir(&home)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", &state)
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("BROT_DB", home.join("db/brot.db"))
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("OPENCODE_CONFIG_DIR")
            .args(["skill", "install", "--harness", "claude-code"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();

        // Ample startup window (matching tests/integration/cli.rs) so signal
        // handlers are installed and child is polling on skill.lock.
        std::thread::sleep(Duration::from_millis(700));

        let pid = rustix::process::Pid::from_raw(child.id() as i32).unwrap();
        rustix::process::kill_process(pid, sig).unwrap();
        let out = child.wait_with_output().unwrap();

        assert_eq!(
            out.status.code(),
            Some(expected_code),
            "expected exit {expected_code} on {sig:?} during lock wait, got {:?}\nstderr: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !home.join(".claude/skills/brot/SKILL.md").exists(),
            "{sig:?} during lock wait must not write SKILL.md"
        );
        assert!(
            !home.join(".claude/settings.json").exists(),
            "{sig:?} during lock wait must not write settings.json"
        );
    }
    drop(lock_file);
}

#[cfg(unix)]
#[test]
fn codex_final_regressions_cover_panic_precision_ownership_r63_r75_and_pi() {
    let tmp = crate::support::temp_dir("skill-codex-final");

    // 1. NEW2-H2 + M6: 0e-2147483648 never panics; 1e-23 and 1e-30 are refused
    // cleanly with BROT503 instead of corrupting precision; ordinary 0.1/1.5 round-trip.
    let num_home = tmp.join("num-home");
    fs::create_dir_all(num_home.join(".claude")).unwrap();
    fs::write(
        num_home.join(".claude/settings.json"),
        r#"{"zero": 0e-2147483648, "ok": 0.1, "half": 1.5}"#,
    )
    .unwrap();
    brot_in(&num_home, &num_home)
        .args(["skill", "install", "--harness", "claude-code", "-o", "json"])
        .assert()
        .success();
    // Re-install and uninstall must remain idempotent (R8.3).
    brot_in(&num_home, &num_home)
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

    for lossy in [r#"{"n": 1e-23}"#, r#"{"n": 1e-30}"#] {
        fs::write(num_home.join(".claude/settings.json"), lossy).unwrap();
        brot_in(&num_home, &num_home)
            .args(["skill", "install", "--harness", "claude-code", "-o", "json"])
            .assert()
            .code(5)
            .stdout("");
        assert_eq!(
            fs::read_to_string(num_home.join(".claude/settings.json")).unwrap(),
            lossy
        );
    }

    // 2. H8: Dropping `backup_refs` table makes `session current` report `unreadable`.
    let db_home = tmp.join("db-home");
    fs::create_dir_all(&db_home).unwrap();
    brot_in(&db_home, &db_home)
        .args(["doctor", "--fix"])
        .assert()
        .success();
    let db_path = db_home.join("db/brot.db");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute("DROP TABLE backup_refs", []).unwrap();
    }
    let db_doc: Value = serde_json::from_slice(
        &brot_in(&db_home, &db_home)
            .args(["session", "current", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert_eq!(db_doc["database"]["status"], "unreadable");

    // 3. H7 + H13: Empty ~/.config/muse must NOT let filtered Muse uninstall delete
    // a Codex --skill-only shared stub; and unfiltered uninstall with malformed Codex
    // hooks.json must NOT delete the shared stub either.
    let own_home = tmp.join("own-home");
    fs::create_dir_all(own_home.join(".config/muse")).unwrap();
    brot_in(&own_home, &own_home)
        .args(["skill", "install", "--harness", "codex", "--skill-only"])
        .assert()
        .success();
    brot_in(&own_home, &own_home)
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
        own_home.join(".agents/skills/brot/SKILL.md").exists(),
        "empty ~/.config/muse must not claim ownership of Codex skill-only shared stub"
    );

    fs::create_dir_all(own_home.join(".codex")).unwrap();
    fs::write(own_home.join(".codex/hooks.json"), "{bad json").unwrap();
    brot_in(&own_home, &own_home)
        .args(["skill", "uninstall", "--yes", "--no-input"])
        .assert()
        .code(5);
    assert!(
        own_home.join(".agents/skills/brot/SKILL.md").exists(),
        "unfiltered uninstall must keep shared stub when Codex hooks preflight fails"
    );

    // 4. NEW2-H1: Foreign OpenCode legacy skill + malformed opencode.json + --force --yes
    // suppresses mutating legacy skill; CLI-owned legacy skill IS removed by uninstall.
    let oc_leg = tmp.join("oc-leg");
    fs::create_dir_all(oc_leg.join(".config/opencode/skills/brot")).unwrap();
    fs::write(
        oc_leg.join(".config/opencode/skills/brot/SKILL.md"),
        "# foreign legacy skill\n",
    )
    .unwrap();
    fs::write(oc_leg.join(".config/opencode/opencode.json"), "{broken").unwrap();
    brot_in(&oc_leg, &oc_leg)
        .args([
            "skill",
            "install",
            "--harness",
            "opencode",
            "--force",
            "--yes",
            "--no-input",
        ])
        .assert()
        .code(5)
        .stdout("");
    assert_eq!(
        fs::read_to_string(oc_leg.join(".config/opencode/skills/brot/SKILL.md")).unwrap(),
        "# foreign legacy skill\n",
        "hook conflict must suppress replacing legacy OpenCode skill"
    );
    fs::remove_file(oc_leg.join(".config/opencode/opencode.json")).unwrap();
    fs::write(
        oc_leg.join(".config/opencode/skills/brot/SKILL.md"),
        THIN_STUB_CLI_MD,
    )
    .unwrap();
    brot_in(&oc_leg, &oc_leg)
        .args([
            "skill",
            "uninstall",
            "--harness",
            "opencode",
            "--yes",
            "--no-input",
        ])
        .assert()
        .success();
    assert!(
        !oc_leg
            .join(".config/opencode/skills/brot/SKILL.md")
            .exists(),
        "CLI-owned legacy OpenCode skill must be cleaned up on uninstall"
    );

    // 5. M2 + NEW2-M2: Native Borg One (~/.borg1/skills/brot) and OpenCode (~/.opencode/skills/brot)
    // symlinks are discovered by status and prevent duplicate ~/.agents/skills/brot creation.
    let alt_home = tmp.join("alt-home");
    let src_skill = tmp.join("plugin-src/skills/brot");
    fs::create_dir_all(&src_skill).unwrap();
    fs::write(
        src_skill.join("SKILL.md"),
        bitrot_sanitation_core::skill::catalog::THIN_STUB_PLUGIN_MD,
    )
    .unwrap();
    fs::create_dir_all(alt_home.join(".borg1/skills")).unwrap();
    fs::create_dir_all(alt_home.join(".opencode/skills")).unwrap();
    symlink(&src_skill, alt_home.join(".borg1/skills/brot")).unwrap();
    symlink(&src_skill, alt_home.join(".opencode/skills/brot")).unwrap();

    brot_in(&alt_home, &alt_home)
        .args([
            "skill",
            "install",
            "--harness",
            "borg1",
            "--harness",
            "opencode",
            "--skill-only",
        ])
        .assert()
        .success();
    assert!(
        !alt_home.join(".agents/skills/brot/SKILL.md").exists(),
        "existing native Borg One / ~/.opencode/skills symlinks must prevent duplicate shared stub"
    );

    // 6. H10: Claude project plugin installed for repo A does NOT suppress project install in repo B.
    let pp_home = tmp.join("pp-home");
    let repo_a = tmp.join("repo-a");
    let repo_b = tmp.join("repo-b");
    let plug_root = tmp.join("claude-plug");
    fs::create_dir_all(pp_home.join(".claude/plugins")).unwrap();
    fs::create_dir_all(repo_a.join(".git")).unwrap();
    fs::create_dir_all(repo_b.join(".git")).unwrap();
    fs::create_dir_all(plug_root.join("hooks")).unwrap();
    fs::write(
        plug_root.join("hooks/hooks.json"),
        bitrot_sanitation_core::skill::catalog::CLAUDE_HOOKS_JSON,
    )
    .unwrap();
    fs::write(
        pp_home.join(".claude/plugins/installed_plugins.json"),
        serde_json::json!({
            "version": 2,
            "plugins": {
                "brot@bitrot-sanitation-skill": [{
                    "scope": "project",
                    "projectPath": repo_a.to_string_lossy(),
                    "installPath": plug_root.to_string_lossy(),
                    "version": "0.4.0"
                }]
            }
        })
        .to_string(),
    )
    .unwrap();
    brot_in(&pp_home, &repo_b)
        .args(["skill", "install", "--project", "--harness", "claude-code"])
        .assert()
        .success();
    assert!(
        repo_b.join(".claude/settings.json").exists(),
        "Claude project plugin scoped to repo A must not suppress project install in repo B"
    );

    // 7. M1: Pure static `skill view` never echoes `CLAUDE_CONFIG_DIR` paths at all;
    // `session current` reports the disabled settings path cleanly without control chars.
    let esc_home = std::env::temp_dir().join(format!(
        "brot-esc-{}-{}",
        std::process::id(),
        jiff::Timestamp::now().as_nanosecond()
    ));
    let _esc_guard = crate::support::TempDirGuard::new(esc_home.clone());
    let tricky = esc_home.join(r"dir\[test\](foo.md)");
    fs::create_dir_all(&tricky).unwrap();
    fs::write(tricky.join("settings.json"), r#"{"disableAllHooks": true}"#).unwrap();
    let esc_md = String::from_utf8(
        brot_in(&esc_home, &esc_home)
            .env("CLAUDE_CONFIG_DIR", &tricky)
            .env("CLAUDE_CODE_SESSION_ID", "ses-esc")
            .args(["skill", "view", "-o", "table"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(
        !esc_md.contains("foo.md"),
        "pure static skill view must never echo ambient paths:\n{esc_md}"
    );
    let esc_cur: Value = serde_json::from_slice(
        &brot_in(&esc_home, &esc_home)
            .env("CLAUDE_CONFIG_DIR", &tricky)
            .env("CLAUDE_CODE_SESSION_ID", "ses-esc")
            .args(["session", "current", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert!(
        esc_cur["integration"]["hooks_disabled"]
            .as_str()
            .is_some_and(|s| s.contains("settings.json")),
        "session current must report disabled Claude hooks: {esc_cur}"
    );

    // 8. M8: `session current` recommends actual discovered Muse plugin ID (`brother`), not hardcoded `brot`.
    let muse_home = tmp.join("muse-home");
    let muse_plug = muse_home.join(".local/share/muse/plugins/brother/.muse-plugin");
    fs::create_dir_all(&muse_plug).unwrap();
    fs::create_dir_all(muse_home.join(".config/muse")).unwrap();
    fs::write(
        muse_home.join(".local/share/muse/plugins/installed.json"),
        serde_json::json!({
            "plugins": {
                "brother": {
                    "cache_path": "plugins/brother"
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        muse_plug.join("plugin.json"),
        serde_json::json!({
            "name": "brother",
            "version": "0.4.0",
            "capabilities": {
                "hooks": [
                    { "id": "brot-session-start", "command": ["brot", "hook", "muse", "session-start"] }
                ]
            }
        })
        .to_string(),
    )
    .unwrap();
    let muse_live: Value = serde_json::from_slice(
        &brot_in(&muse_home, &muse_home)
            .env("MUSE_SESSION_ID", "muse-ses-1")
            .args(["session", "current", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert!(
        muse_live["integration"]["summary"]
            .as_str()
            .unwrap()
            .contains("muse plugins approve brother"),
        "expected actual plugin ID 'brother' in session current: {}",
        muse_live["integration"]
    );

    // 9. NEW2-M3 (R6.3) + H12: Partial failure under `-o name` emits successful
    // path(s) on stdout AND JSON error envelope with `details.denials` on stderr, exit 1.
    let r63_home = tmp.join("r63-home");
    fs::create_dir_all(r63_home.join(".claude/skills/brot")).unwrap();
    fs::create_dir_all(r63_home.join(".codex")).unwrap();
    fs::write(
        r63_home.join(".claude/skills/brot/SKILL.md"),
        "# custom foreign claude skill\n",
    )
    .unwrap();
    let r63_out = brot_in(&r63_home, &r63_home)
        .args([
            "skill",
            "install",
            "--harness",
            "codex",
            "--harness",
            "claude-code",
            "-o",
            "name",
        ])
        .assert()
        .code(1)
        .get_output()
        .clone();
    let r63_stdout = String::from_utf8(r63_out.stdout).unwrap();
    let r63_stderr = String::from_utf8(r63_out.stderr).unwrap();
    assert!(
        r63_stdout.contains(".codex/hooks.json"),
        "expected successful Codex path on stdout: {r63_stdout}"
    );
    let r63_err_json: Value = serde_json::from_str(&r63_stderr)
        .unwrap_or_else(|e| panic!("expected JSON error envelope on stderr ({e}): {r63_stderr}"));
    assert!(
        r63_err_json["error"]["details"]["denials"]
            .as_array()
            .is_some_and(|d| !d.is_empty()),
        "expected structured failure details on stderr: {r63_err_json}"
    );

    // 10. R7.5: All 5 `brot skill <subcmd> --help` outputs include `Examples:`.
    for sub in ["view", "list", "status", "install", "uninstall"] {
        let help = String::from_utf8(
            brot_in(&tmp, &tmp)
                .args(["skill", sub, "--help"])
                .assert()
                .success()
                .get_output()
                .stdout
                .clone(),
        )
        .unwrap();
        assert!(
            help.contains("Examples:"),
            "brot skill {sub} --help must include Examples: (R7.5)\n{help}"
        );
    }

    // 11. Pi harness support: `brot skill install --harness pi` writes shared skill
    // and reports manual Pi extension guidance.
    let pi_home = tmp.join("pi-home");
    fs::create_dir_all(pi_home.join(".pi/agent")).unwrap();
    let pi_inst: Value = serde_json::from_slice(
        &brot_in(&pi_home, &pi_home)
            .args(["skill", "install", "--harness", "pi", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert!(pi_home.join(".agents/skills/brot/SKILL.md").exists());
    assert!(
        pi_inst["next_steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s.as_str().unwrap().contains("pi install")),
        "expected Pi extension guidance: {pi_inst}"
    );
}

#[test]
fn skill_p32_v3_final_polish_regressions() {
    let tmp = crate::support::temp_dir("skill-v3-polish");

    // 1. H7: Shared-skill uninstall ownership is scoped strictly to consumers of
    // `~/.agents/skills/brot/SKILL.md`. Do NOT create `.codex` so the earlier
    // unselected-detected guard is inactive and execution reaches the exact
    // `consumer_owns_brot_hooks` branch: Claude Code's separate hooks must NEVER
    // authorize deleting the shared stub when `--harness muse --harness claude-code`
    // is passed.
    let h7_home = tmp.join("h7-home");
    fs::create_dir_all(h7_home.join(".claude")).unwrap();
    fs::create_dir_all(h7_home.join(".config/muse")).unwrap();
    brot_in(&h7_home, &h7_home)
        .args(["skill", "install", "--harness", "claude-code", "-o", "json"])
        .assert()
        .success();
    brot_in(&h7_home, &h7_home)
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
        .success();
    assert!(!h7_home.join(".codex").exists());
    assert!(h7_home.join(".agents/skills/brot/SKILL.md").exists());
    let h7_un: Value = serde_json::from_slice(
        &brot_in(&h7_home, &h7_home)
            .args([
                "skill",
                "uninstall",
                "--harness",
                "muse",
                "--harness",
                "claude-code",
                "--yes",
                "-o",
                "json",
            ])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    assert!(
        !h7_home.join(".claude/skills/brot/SKILL.md").exists(),
        "Claude Code's own skill stub should be removed"
    );
    assert!(
        h7_home.join(".agents/skills/brot/SKILL.md").exists(),
        "H7: shared stub must survive uninstall --harness muse --harness claude-code"
    );
    assert!(
        h7_un["actions"].as_array().unwrap().iter().any(|a| {
            a["detail"]
                .as_str()
                .is_some_and(|d| d.contains("shared skill ownership is ambiguous"))
        }),
        "H7 test must exercise the consumer_owns_brot_hooks ambiguity branch: {h7_un}"
    );

    // 2. H13: Symmetric preflight across shared-skill consumer groups:
    // (a) malformed Codex hooks + Muse + foreign shared skill + `--force --yes`
    // suppresses replacing the foreign shared skill (exit 5);
    // (b) malformed Codex hooks + OpenCode WITHOUT `--force` (both when shared
    // skill is foreign AND when absent) suppresses OpenCode `brot.js` (exit 5);
    // (c) malformed Codex hooks + OpenCode on uninstall suppresses removing
    // OpenCode `brot.js` as well as the shared skill (exit 5).
    let h13_home = tmp.join("h13-home");
    fs::create_dir_all(h13_home.join(".codex")).unwrap();
    fs::create_dir_all(h13_home.join(".config/muse")).unwrap();
    fs::create_dir_all(h13_home.join(".agents/skills/brot")).unwrap();
    fs::write(h13_home.join(".codex/hooks.json"), "{ invalid json").unwrap();
    fs::write(
        h13_home.join(".agents/skills/brot/SKILL.md"),
        "# foreign shared skill\n",
    )
    .unwrap();
    brot_in(&h13_home, &h13_home)
        .args([
            "skill",
            "install",
            "--harness",
            "codex",
            "--harness",
            "muse",
            "--force",
            "--yes",
            "-o",
            "json",
        ])
        .assert()
        .code(5);
    assert_eq!(
        fs::read_to_string(h13_home.join(".agents/skills/brot/SKILL.md")).unwrap(),
        "# foreign shared skill\n",
        "H13: malformed Codex hooks must suppress replacing shared SKILL.md"
    );

    // H13(b1): malformed Codex hooks + OpenCode + foreign shared skill (no --force) -> exit 5, no brot.js.
    let h13_oc_foreign = tmp.join("h13-oc-foreign");
    fs::create_dir_all(h13_oc_foreign.join(".codex")).unwrap();
    fs::create_dir_all(h13_oc_foreign.join(".config/opencode")).unwrap();
    fs::create_dir_all(h13_oc_foreign.join(".agents/skills/brot")).unwrap();
    fs::write(h13_oc_foreign.join(".codex/hooks.json"), "{ invalid json").unwrap();
    fs::write(
        h13_oc_foreign.join(".agents/skills/brot/SKILL.md"),
        "# foreign shared skill\n",
    )
    .unwrap();
    brot_in(&h13_oc_foreign, &h13_oc_foreign)
        .args([
            "skill",
            "install",
            "--harness",
            "codex",
            "--harness",
            "opencode",
            "-o",
            "json",
        ])
        .assert()
        .code(5);
    assert!(
        !h13_oc_foreign
            .join(".config/opencode/plugins/brot.js")
            .exists(),
        "H13: OpenCode brot.js must not be half-installed when shared group is blocked by Codex hooks"
    );
    assert_eq!(
        fs::read_to_string(h13_oc_foreign.join(".agents/skills/brot/SKILL.md")).unwrap(),
        "# foreign shared skill\n"
    );

    // H13(b2): malformed Codex hooks + OpenCode + absent shared skill -> exit 5, no brot.js.
    let h13_oc_absent = tmp.join("h13-oc-absent");
    fs::create_dir_all(h13_oc_absent.join(".codex")).unwrap();
    fs::create_dir_all(h13_oc_absent.join(".config/opencode")).unwrap();
    fs::write(h13_oc_absent.join(".codex/hooks.json"), "{ invalid json").unwrap();
    brot_in(&h13_oc_absent, &h13_oc_absent)
        .args([
            "skill",
            "install",
            "--harness",
            "codex",
            "--harness",
            "opencode",
            "-o",
            "json",
        ])
        .assert()
        .code(5);
    assert!(
        !h13_oc_absent
            .join(".config/opencode/plugins/brot.js")
            .exists(),
        "H13: OpenCode brot.js must not be installed when shared skill is absent and blocked by Codex hooks"
    );
    assert!(!h13_oc_absent.join(".agents/skills/brot/SKILL.md").exists());

    // H13(c): uninstall symmetry — Codex + OpenCode installed, then Codex hooks break ->
    // `uninstall --harness codex --harness opencode --yes` exits 5 and leaves BOTH
    // shared skill AND OpenCode brot.js intact.
    let h13_un = tmp.join("h13-oc-uninstall");
    fs::create_dir_all(h13_un.join(".codex")).unwrap();
    fs::create_dir_all(h13_un.join(".config/opencode")).unwrap();
    brot_in(&h13_un, &h13_un)
        .args([
            "skill",
            "install",
            "--harness",
            "codex",
            "--harness",
            "opencode",
            "-o",
            "json",
        ])
        .assert()
        .success();
    fs::write(h13_un.join(".codex/hooks.json"), "{ invalid json").unwrap();
    brot_in(&h13_un, &h13_un)
        .args([
            "skill",
            "uninstall",
            "--harness",
            "codex",
            "--harness",
            "opencode",
            "--yes",
            "-o",
            "json",
        ])
        .assert()
        .code(5);
    assert!(h13_un.join(".agents/skills/brot/SKILL.md").exists());
    assert!(
        h13_un.join(".config/opencode/plugins/brot.js").exists(),
        "H13: uninstall must keep OpenCode brot.js intact when shared group is blocked by Codex hooks"
    );

    // 3. M6: Second-pass decimal drift (`1.0e-23`, `10e-31`) must be rejected
    // cleanly with BROT503 before writing an un-uninstallable settings.json.
    for literal in ["1.0e-23", "10e-31"] {
        let m6_home = tmp.join(format!("m6-{literal}"));
        fs::create_dir_all(m6_home.join(".claude")).unwrap();
        let raw = format!("{{\"x\": {literal}}}\n");
        fs::write(m6_home.join(".claude/settings.json"), &raw).unwrap();
        let err_out = brot_in(&m6_home, &m6_home)
            .args(["skill", "install", "--harness", "claude-code", "-o", "json"])
            .assert()
            .code(5)
            .get_output()
            .stderr
            .clone();
        let err_s = String::from_utf8(err_out).unwrap();
        assert!(
            err_s.contains("BROT503"),
            "expected BROT503 for {literal}, got: {err_s}"
        );
        assert_eq!(
            fs::read_to_string(m6_home.join(".claude/settings.json")).unwrap(),
            raw,
            "settings.json with {literal} must remain untouched"
        );
    }

    // 4. H10: A malformed Claude Code plugin hooks.json scoped to `repo_a` must
    // NOT block `brot skill install --harness claude-code --project` in `repo_b`.
    let h10_home = tmp.join("h10-home");
    let repo_a = tmp.join("h10-repo-a");
    let repo_b = tmp.join("h10-repo-b");
    let plugin_a = h10_home.join(".claude/plugins/cache/mkt/brot/0.1.0");
    fs::create_dir_all(plugin_a.join("hooks")).unwrap();
    fs::create_dir_all(h10_home.join(".claude/plugins")).unwrap();
    fs::create_dir_all(repo_a.join(".git")).unwrap();
    fs::create_dir_all(repo_a.join(".claude")).unwrap();
    fs::create_dir_all(repo_b.join(".git")).unwrap();
    fs::create_dir_all(repo_b.join(".claude")).unwrap();
    fs::write(plugin_a.join("hooks/hooks.json"), "{ malformed json").unwrap();
    let repo_a_canon = fs::canonicalize(&repo_a).unwrap();
    fs::write(
        h10_home.join(".claude/plugins/installed_plugins.json"),
        serde_json::json!({
            "version": 2,
            "plugins": {
                "brot@mkt": [{
                    "scope": "project",
                    "projectPath": repo_a_canon.to_string_lossy(),
                    "installPath": plugin_a.to_string_lossy(),
                    "version": "0.1.0"
                }]
            }
        })
        .to_string(),
    )
    .unwrap();
    brot_in(&h10_home, &repo_b)
        .args([
            "skill",
            "install",
            "--harness",
            "claude-code",
            "--project",
            "-o",
            "json",
        ])
        .assert()
        .success();
    assert!(repo_b.join(".claude/settings.json").exists());
    assert!(repo_b.join(".claude/skills/brot/SKILL.md").exists());

    // 5. NEW2-M1: Historical `a694b3a` CLI stub upgrades cleanly without `--force`
    // and uninstalls cleanly.
    let hist_home = tmp.join("hist-home");
    fs::create_dir_all(hist_home.join(".claude/skills/brot")).unwrap();
    let historical_a694b3a_stub = concat!(
        "---\n",
        "name: brot\n",
        "description: \"Track what this session creates (worktrees, branches, PRs, files, cloud resources) in the brot registry and clean it up safely through brot's checks. Use when registering an object, recording what blocks its cleanup, checking status or cleanup policy, cleaning up, restoring soft-deleted objects, writing the end-of-session report of outstanding objects, adopting orphaned objects, or linking sessions. Not for general session loose ends such as unpushed commits or zombie jobs (session-loose-ends).\"\n",
        "metadata:\n",
        "  brot-stub: \"1\"\n",
        "---\n",
        "<!-- Installed by \"brot skill install\". Remove with \"brot skill uninstall\". -->\n",
        "\n",
        "> **NEVER DELETE A TRACKED OBJECT EXCEPT THROUGH `brot object clean`.** No raw\n",
        "> `rm`, `git worktree remove`, `git branch -D`, `gh pr close`, or cloud delete\n",
        "> for anything `brot` tracks; register untracked items first, then clean through\n",
        "> `brot`.\n",
        "\n",
        "Run `brot skill view` and follow the guide and topic routing table it prints.\n",
        "The guide ships inside the installed `brot` binary, so it always matches that\n",
        "version's commands, cleanup policies, and refusals.\n",
        "\n",
        "If `brot` is missing, tell the user to install it and stop registering (do not\n",
        "keep a substitute registry in notes or files). If `brot skill view` fails, the\n",
        "installed `brot` predates the built-in guide: start with `brot --version -o json`,\n",
        "`brot config view --show-origin -o json`, and `brot --help`.\n",
    );
    fs::write(
        hist_home.join(".claude/skills/brot/SKILL.md"),
        historical_a694b3a_stub,
    )
    .unwrap();
    brot_in(&hist_home, &hist_home)
        .args([
            "skill",
            "install",
            "--harness",
            "claude-code",
            "--skill-only",
            "-o",
            "json",
        ])
        .assert()
        .success();
    let upgraded = fs::read_to_string(hist_home.join(".claude/skills/brot/SKILL.md")).unwrap();
    assert!(
        upgraded.contains("brot-managed-by: \"cli\""),
        "expected a694b3a stub to upgrade to current CLI stub: {upgraded}"
    );
    brot_in(&hist_home, &hist_home)
        .args([
            "skill",
            "uninstall",
            "--harness",
            "claude-code",
            "--yes",
            "-o",
            "json",
        ])
        .assert()
        .success();
    assert!(!hist_home.join(".claude/skills/brot/SKILL.md").exists());

    // 6. Pi disabled global extension guidance: when a global Pi extension is
    // disabled in `~/.pi/agent/settings.json`, status and view report
    // `disabled in settings.json` instead of `trust this project folder in Pi`.
    let pi_dis_home = tmp.join("pi-disabled-home");
    fs::create_dir_all(pi_dis_home.join(".pi/agent/extensions")).unwrap();
    fs::write(
        pi_dis_home.join(".pi/agent/extensions/brot.ts"),
        "export default function(pi) { pi.exec('brot', ['hook', 'pi', 'session-start']); }\n",
    )
    .unwrap();
    fs::write(
        pi_dis_home.join(".pi/agent/settings.json"),
        "{\"extensions\": [\"!extensions/brot.ts\"]}\n",
    )
    .unwrap();
    let pi_status: Value = serde_json::from_slice(
        &brot_in(&pi_dis_home, &pi_dis_home)
            .args(["skill", "status", "--harness", "pi", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    )
    .unwrap();
    let pi_row = &pi_status["harnesses"][0];
    let pi_steps: Vec<&str> = pi_row["next_steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let pi_notes: Vec<&str> = pi_row["notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        pi_steps
            .iter()
            .any(|s| s.contains("re-enable the brot extension in settings.json"))
            && pi_notes
                .iter()
                .any(|n| n.contains("disabled in settings.json")),
        "expected Pi disabled guidance in status next_steps/notes, got: {pi_row}"
    );
    assert!(
        !pi_steps
            .iter()
            .chain(pi_notes.iter())
            .any(|s| s.contains("trust this project folder")),
        "disabled global Pi extension must not tell user to trust project folder: {pi_row}"
    );
    let pi_view = String::from_utf8(
        brot_in(&pi_dis_home, &pi_dis_home)
            .env("PI_SESSION_ID", "pi-test-session")
            .env("PI_CODING_AGENT_DIR", pi_dis_home.join(".pi/agent"))
            .args(["session", "current", "-o", "table"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(
        pi_view.contains("disabled in settings.json") && !pi_view.contains("trust project in Pi"),
        "expected Pi disabled guidance in session current table:\n{pi_view}"
    );
}

/// The CLI stub every `brot skill install` user has on disk from `v0.11.0`
/// (byte-exact copy of that release's `skill_stub_cli.md`).
const V0_11_0_CLI_STUB: &str = include_str!("../fixtures/skill/skill_stub_cli_v0.11.0.md");

#[test]
fn skill_install_upgrades_the_v0_11_0_cli_stub_without_force() {
    // A template change must keep the previous release's unmodified CLI stub
    // recognized as brot-owned (`Outdated`), so `install` replaces it without
    // `--force` instead of preserving it as a foreign hand-edited file.
    assert_ne!(
        V0_11_0_CLI_STUB, THIN_STUB_CLI_MD,
        "the v0.11.0 fixture must differ from the current CLI stub"
    );
    let home = crate::support::temp_dir("skill-v0110-upgrade");
    let skill = home.join(".claude/skills/brot/SKILL.md");
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    fs::write(&skill, V0_11_0_CLI_STUB).unwrap();
    brot_in(&home, &home)
        .args([
            "skill",
            "install",
            "--harness",
            "claude-code",
            "--skill-only",
            "-o",
            "json",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(&skill).unwrap(),
        THIN_STUB_CLI_MD,
        "expected the v0.11.0 CLI stub to upgrade to the current CLI stub"
    );
}

#[test]
fn skill_install_receipts_support_future_upgrades_edit_protection_and_uninstall() {
    use bitrot_sanitation_setup::receipts::{
        InstallReceipt, RECEIPTS_SUBDIR, ReceiptKind, receipt_filename,
    };

    let home = crate::support::temp_dir("skill-receipts-e2e");
    let state_home = home.join(".local/state");
    let claude_dir = home.join(".claude");
    fs::create_dir_all(&claude_dir).unwrap();

    // 1. Fresh install writes target files AND per-entry receipts under `$XDG_STATE_HOME/brot/install-receipts/`.
    brot_in(&home, &home)
        .env("XDG_STATE_HOME", &state_home)
        .args(["skill", "install", "--harness", "claude-code", "-o", "json"])
        .assert()
        .success();

    let skill_path = claude_dir.join("skills/brot/SKILL.md");
    let hooks_path = claude_dir.join("settings.json");
    let receipts_dir = state_home.join("brot").join(RECEIPTS_SUBDIR);
    let skill_receipt_path = receipts_dir.join(receipt_filename(&skill_path));
    let hooks_receipt_path = receipts_dir.join(receipt_filename(&hooks_path));
    assert!(
        skill_receipt_path.is_file(),
        "expected skill receipt at {}",
        skill_receipt_path.display()
    );
    assert!(
        hooks_receipt_path.is_file(),
        "expected hooks receipt at {}",
        hooks_receipt_path.display()
    );

    // 2. Simulate an arbitrary future-version stub whose digest matches its per-entry receipt:
    //    `brot skill install` recognizes ownership via receipt and upgrades cleanly WITHOUT `--force`.
    let future_stub = "---\nname: brot\nbrot-stub-version: \"99\"\nbrot-managed-by: \"cli\"\n---\n# Simulated prior CLI release\n";
    fs::write(&skill_path, future_stub).unwrap();
    let future_receipt =
        InstallReceipt::for_content(ReceiptKind::SkillStub, &skill_path, future_stub);
    fs::write(
        &skill_receipt_path,
        future_receipt.to_json_pretty().unwrap(),
    )
    .unwrap();

    let upgrade_out: Value = serde_json::from_slice(
        &brot_in(&home, &home)
            .env("XDG_STATE_HOME", &state_home)
            .args([
                "skill",
                "install",
                "--harness",
                "claude-code",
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
    assert_eq!(upgrade_out["actions"][0]["outcome"], "updated");
    assert_eq!(fs::read_to_string(&skill_path).unwrap(), THIN_STUB_CLI_MD);

    // 3. Hand-editing the stub breaks its receipt digest -> preserved as foreign (exit 5 / BROT503).
    let edited = format!("{THIN_STUB_CLI_MD}\n# local user customization\n");
    fs::write(&skill_path, &edited).unwrap();
    brot_in(&home, &home)
        .env("XDG_STATE_HOME", &state_home)
        .args([
            "skill",
            "install",
            "--harness",
            "claude-code",
            "--skill-only",
            "-o",
            "json",
        ])
        .assert()
        .code(5);
    assert_eq!(fs::read_to_string(&skill_path).unwrap(), edited);

    // Restore canonical stub (which matches the receipt written during step 2), then uninstall -> receipts removed.
    fs::write(&skill_path, THIN_STUB_CLI_MD).unwrap();
    brot_in(&home, &home)
        .env("XDG_STATE_HOME", &state_home)
        .args([
            "skill",
            "uninstall",
            "--harness",
            "claude-code",
            "--yes",
            "-o",
            "json",
        ])
        .assert()
        .success();
    assert!(!skill_path.exists());
    assert!(
        !skill_receipt_path.exists(),
        "uninstall must remove skill receipt"
    );
    assert!(
        !hooks_receipt_path.exists(),
        "uninstall must remove hooks receipt"
    );
}

#[test]
fn skill_install_print_writes_nothing_and_refuses_symlinked_receipt_dir_on_real_install() {
    use bitrot_sanitation_setup::receipts::RECEIPTS_SUBDIR;

    let home = crate::support::temp_dir("skill-print-and-symlink-receipts");
    let state_home = home.join(".local/state");
    fs::create_dir_all(home.join(".claude")).unwrap();

    // 1. `brot skill install --print` is strictly read-only across table and JSON outputs.
    let print_json: Value = serde_json::from_slice(
        &brot_in(&home, &home)
            .env("XDG_STATE_HOME", &state_home)
            .args([
                "skill",
                "install",
                "--print",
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
    assert_eq!(print_json["v"], 1);
    assert_eq!(print_json["scope"], "user");
    assert_eq!(print_json["artifacts"].as_array().unwrap().len(), 2);
    assert!(!home.join(".claude/skills/brot/SKILL.md").exists());
    assert!(!home.join(".claude/settings.json").exists());
    assert!(!state_home.join("brot").join(RECEIPTS_SUBDIR).exists());

    // 2. Symlinked `$XDG_STATE_HOME/brot/install-receipts` fails closed before mutating targets.
    #[cfg(unix)]
    {
        let decoy = home.join("decoy-receipts");
        fs::create_dir_all(&decoy).unwrap();
        fs::create_dir_all(state_home.join("brot")).unwrap();
        std::os::unix::fs::symlink(&decoy, state_home.join("brot").join(RECEIPTS_SUBDIR)).unwrap();

        brot_in(&home, &home)
            .env("XDG_STATE_HOME", &state_home)
            .args([
                "skill",
                "install",
                "--harness",
                "claude-code",
                "--skill-only",
                "-o",
                "json",
            ])
            .assert()
            .code(5);
        assert!(
            !home.join(".claude/skills/brot/SKILL.md").exists(),
            "symlinked receipts directory must abort before creating SKILL.md"
        );
    }
}
