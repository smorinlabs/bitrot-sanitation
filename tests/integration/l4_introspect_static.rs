//! End-to-end tests for `L4-INTROSPECT-STATIC` (`#4`) against the real
//! compiled `brot` binary, real SQLite, real Git, and real filesystem:
//! - Fast zero-probe `brot session current` (`whoami`) with lazy `IntegrationReport`
//! - Single-call read-only `brot session report` built on `brot status` core
//! - Missing-attribution guard (`unresolved-attribution`, never global widening)
//! - 100% pure static `brot skill view`
//! - Pinned `"v": 1` on all agent-facing `-o json` contracts
#![allow(clippy::unwrap_used, reason = "test fixtures panic on setup failure")]

use std::fs;
use std::path::Path;

use rusqlite::Connection;
use serde_json::Value;

use crate::support::brot::Sandbox;
use crate::support::repo::Repo;

fn parse_json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes)
        .unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", String::from_utf8_lossy(bytes)))
}

fn create_v1_db(path: &Path) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "user_version", 1i64).unwrap();
}

#[test]
fn l4_e2e_session_current_whoami_zero_probe_and_schema_contracts() {
    let sb = Sandbox::new("l4-session-current");
    let empty_bin = sb.dir.join("empty-path");
    fs::create_dir_all(&empty_bin).unwrap();

    // 1. Missing DB: exit 0, creates no DB, zero external probes (empty PATH).
    let out = sb
        .cmd(&["session", "current", "-o", "json"])
        .env("PATH", &empty_bin)
        .env("CLAUDE_CODE_SESSION_ID", "cc-whoami-1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let doc = parse_json(&out);
    assert_eq!(doc["v"], 1);
    assert_eq!(doc["caller"]["source"], "agent");
    assert_eq!(doc["caller"]["via"], "CLAUDE_CODE_SESSION_ID");
    assert_eq!(doc["caller"]["attributed"], true);
    assert_eq!(doc["session"]["registered"], false);
    assert_eq!(doc["session"]["start_hook_verified"], false);
    assert_eq!(doc["session"]["harness"], "claude-code");
    assert_eq!(doc["session"]["harness_session_id"], "cc-whoami-1");
    assert_eq!(doc["database"]["status"], "missing");
    assert!(
        doc["database"].get("schema_version").is_none(),
        "missing DB must not claim a verified schema_version: {doc}"
    );
    assert_eq!(doc["config"]["status"], "ok");
    assert_eq!(doc["integration"]["harness"], "claude-code");
    assert_eq!(doc["integration"]["declaration"], "not-declared");
    assert!(
        !sb.db.exists(),
        "brot session current must never create brot.db"
    );

    // 2. Initialize DB, fire Claude Code session-start hook, and declare Claude hook.
    sb.cmd(&["db", "init"]).assert().success();
    let hook_payload = serde_json::json!({
        "session_id": "cc-whoami-1",
        "source": "startup",
        "cwd": sb.dir.to_str().unwrap(),
    })
    .to_string();
    sb.cmd(&["hook", "claude-code", "session-start"])
        .write_stdin(hook_payload)
        .assert()
        .success();

    fs::create_dir_all(sb.dir.join(".claude")).unwrap();
    fs::write(
        sb.dir.join(".claude/settings.json"),
        serde_json::json!({
            "hooks": {
                "SessionStart": [{
                    "hooks": [{
                        "type": "command",
                        "command": "brot hook claude-code session-start"
                    }]
                }]
            }
        })
        .to_string(),
    )
    .unwrap();

    // Still works with empty PATH (zero git/gh/ps subprocess probes).
    let ready_out = sb
        .cmd(&["session", "current", "-o", "json"])
        .env("PATH", &empty_bin)
        .env("CLAUDE_CODE_SESSION_ID", "cc-whoami-1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let ready = parse_json(&ready_out);
    assert_eq!(ready["v"], 1);
    assert_eq!(ready["database"]["status"], "ready");
    assert_eq!(
        ready["database"]["schema_version"],
        i64::try_from(bitrot_sanitation::sqlite::latest_version()).unwrap()
    );
    assert_eq!(ready["session"]["id"], "ses_1");
    assert_eq!(ready["session"]["registered"], true);
    assert_eq!(ready["session"]["start_source"], "startup");
    assert_eq!(ready["session"]["start_hook_verified"], true);
    assert_eq!(ready["integration"]["harness"], "claude-code");
    assert_eq!(ready["integration"]["declaration"], "declared");

    let name_out = sb
        .cmd(&["session", "current", "-o", "name"])
        .env("CLAUDE_CODE_SESSION_ID", "cc-whoami-1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(String::from_utf8(name_out).unwrap(), "ses_1\n");

    let table_out = sb
        .cmd(&["session", "current", "-o", "table"])
        .env("CLAUDE_CODE_SESSION_ID", "cc-whoami-1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let table_str = String::from_utf8(table_out).unwrap();
    assert!(table_str.contains("ses_1"), "{table_str}");
    assert!(table_str.contains("hook_verified=yes"), "{table_str}");
    assert!(
        table_str.contains("integration (claude-code):"),
        "{table_str}"
    );

    // 3. Broken config fails open with code-only warning (never echoes raw TOML).
    let bad_cfg = sb.dir.join("broken.toml");
    fs::write(
        &bad_cfg,
        "[clean]\npolicy = \"secret_raw_token\\u001b[31m\"\n",
    )
    .unwrap();
    let bad_out = sb
        .cmd(&[
            "--config",
            bad_cfg.to_str().unwrap(),
            "session",
            "current",
            "-o",
            "json",
        ])
        .env("CLAUDE_CODE_SESSION_ID", "cc-whoami-1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let bad_doc = parse_json(&bad_out);
    assert_eq!(bad_doc["config"]["status"], "invalid");
    let warning = bad_doc["config"]["warning"].as_str().unwrap();
    assert!(warning.contains("BROT203"), "{warning}");
    assert!(!warning.contains("secret_raw_token"), "{warning}");
    assert!(!warning.contains('\x1b'), "{warning}");

    // 4. Behind-schema DB fails closed with BROT501 (exit 5) and zero mutation.
    let v1_db = sb.dir.join("v1/brot.db");
    create_v1_db(&v1_db);
    let bytes_before = fs::read(&v1_db).unwrap();
    let err_out = sb
        .cmd(&["session", "current", "-o", "json"])
        .env("BROT_DB", &v1_db)
        .assert()
        .code(5)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    let err_doc = parse_json(&err_out);
    assert_eq!(err_doc["error"]["code"], "BROT501");
    assert_eq!(fs::read(&v1_db).unwrap(), bytes_before);
}

#[test]
fn l4_e2e_session_report_single_call_readonly_and_wal_invariance() {
    let sb = Sandbox::new("l4-session-report");
    let repo = Repo::init("l4-report-repo");
    repo.add_bare_remote("origin");
    repo.push("origin", "main");
    let repo_str = repo.path.to_str().unwrap().to_owned();

    // 1. Missing DB: `session report -o json` exits 0, `v: 1`, `registered: false`, creates no DB.
    let missing_out = sb
        .cmd_in(Some(&repo.path))
        .env("CLAUDE_CODE_SESSION_ID", "cc-rep-1")
        .args(["session", "report", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let missing = parse_json(&missing_out);
    assert_eq!(missing["v"], 1);
    assert_eq!(missing["registered"], false);
    assert_eq!(missing["objects"], serde_json::json!([]));
    assert!(!sb.db.exists(), "session report must never create brot.db");

    // 2. Seed rich session state: ready file, blocked file + agent blocker,
    //    quarantined file, held backup ref, and a same-repo orphaned file from a dead peer.
    let ready_file = repo.path.join("scratch-ready.txt");
    let blocked_file = repo.path.join("scratch-blocked.txt");
    let q_file = repo.path.join("scratch-quarantine.txt");
    let orphan_file = repo.path.join("peer-orphan.txt");
    fs::write(&ready_file, "ready").unwrap();
    fs::write(&blocked_file, "blocked").unwrap();
    fs::write(&q_file, "hold-me").unwrap();
    fs::write(&orphan_file, "orphan").unwrap();

    sb.cmd_in(Some(&repo.path))
        .env("CLAUDE_CODE_SESSION_ID", "cc-rep-1")
        .args([
            "object",
            "register",
            ready_file.to_str().unwrap(),
            "--type",
            "file",
        ])
        .assert()
        .success();
    sb.cmd_in(Some(&repo.path))
        .env("CLAUDE_CODE_SESSION_ID", "cc-rep-1")
        .args([
            "object",
            "register",
            blocked_file.to_str().unwrap(),
            "--type",
            "file",
        ])
        .assert()
        .success();
    sb.cmd_in(Some(&repo.path))
        .env("CLAUDE_CODE_SESSION_ID", "cc-rep-1")
        .args(["blocker", "add", "obj_2", "--text", "awaiting QA"])
        .assert()
        .success();
    sb.cmd_in(Some(&repo.path))
        .env("CLAUDE_CODE_SESSION_ID", "cc-rep-1")
        .args([
            "object",
            "register",
            q_file.to_str().unwrap(),
            "--type",
            "file",
        ])
        .assert()
        .success();
    sb.cmd_in(Some(&repo.path))
        .env("CLAUDE_CODE_SESSION_ID", "cc-rep-1")
        .args(["object", "clean", "obj_3", "--yes"])
        .assert()
        .success();

    // Branch cleaned via backup-ref -> held backup_ref row.
    repo.git(&["branch", "feat/report-backup"]);
    repo.push("origin", "feat/report-backup");
    sb.cmd_in(Some(&repo.path))
        .env("CLAUDE_CODE_SESSION_ID", "cc-rep-1")
        .args([
            "object",
            "register",
            "feat/report-backup",
            "--type",
            "branch",
            "--repo",
            &repo_str,
        ])
        .assert()
        .success();
    sb.cmd_in(Some(&repo.path))
        .env("CLAUDE_CODE_SESSION_ID", "cc-rep-1")
        .args(["object", "clean", "obj_4", "--mode", "backup-ref", "--yes"])
        .assert()
        .success();

    // Dead peer session owns a file in the same repo -> workspace orphan!
    sb.cmd_in(Some(&repo.path))
        .env("CODEX_THREAD_ID", "codex-dead-peer")
        .args([
            "object",
            "register",
            orphan_file.to_str().unwrap(),
            "--type",
            "file",
        ])
        .assert()
        .success();
    let end_payload = serde_json::json!({
        "session_id": "codex-dead-peer",
        "reason": "logout",
    })
    .to_string();
    sb.cmd_in(Some(&repo.path))
        .args(["hook", "codex", "session-end"])
        .write_stdin(end_payload)
        .assert()
        .success();

    // Keep an active WAL writer with pending frames to prove zero-write read-only purity.
    let writer = Connection::open(&sb.db).unwrap();
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    writer
        .pragma_update(None, "wal_autocheckpoint", 0i64)
        .unwrap();
    writer
        .execute(
            "INSERT INTO meta (key, value) VALUES ('l4_wal_probe', 'pending')",
            [],
        )
        .unwrap();
    let wal_path = sb.db.with_extension("db-wal");
    let db_bytes_before = fs::read(&sb.db).unwrap();
    let wal_bytes_before = fs::read(&wal_path).expect("non-empty -wal file");
    assert!(!wal_bytes_before.is_empty());

    // Single-call `brot session report -o json`.
    let rep_out = sb
        .cmd_in(Some(&repo.path))
        .env("CLAUDE_CODE_SESSION_ID", "cc-rep-1")
        .args(["session", "report", "--offline", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let rep = parse_json(&rep_out);
    assert_eq!(rep["v"], 1);
    assert_eq!(rep["registered"], true);
    assert_eq!(rep["caller"]["attributed"], true);
    assert_eq!(rep["session"]["id"], "ses_1");
    assert_eq!(rep["status"]["summary"]["ready"], 1, "{rep}");
    assert_eq!(rep["status"]["summary"]["blocked"], 1, "{rep}");
    assert_eq!(rep["status"]["summary"]["quarantined"], 1, "{rep}");
    assert_eq!(rep["blockers"].as_array().unwrap().len(), 1, "{rep}");
    assert_eq!(rep["blockers"][0]["id"], "blk_1");
    assert_eq!(
        rep["workspace_orphans"].as_array().unwrap().len(),
        1,
        "{rep}"
    );
    assert_eq!(rep["workspace_orphans"][0]["id"], "obj_5");
    assert_eq!(rep["quarantine"]["held"].as_array().unwrap().len(), 1);
    assert_eq!(
        rep["quarantine"]["backup_refs"].as_array().unwrap().len(),
        1
    );

    // Table, JSONL, and Name formats all succeed without touching the DB/WAL.
    let table_out = sb
        .cmd_in(Some(&repo.path))
        .env("CLAUDE_CODE_SESSION_ID", "cc-rep-1")
        .args(["session", "report", "--offline", "-o", "table"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let table_str = String::from_utf8(table_out).unwrap();
    assert!(table_str.contains("Open blockers (1):"), "{table_str}");
    assert!(table_str.contains("Workspace orphans (1):"), "{table_str}");
    assert!(
        table_str.contains("Quarantine (1 held item, 1 backup ref):"),
        "{table_str}"
    );

    let jsonl_out = sb
        .cmd_in(Some(&repo.path))
        .env("CLAUDE_CODE_SESSION_ID", "cc-rep-1")
        .args(["session", "report", "--offline", "-o", "jsonl"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let jsonl_lines: Vec<Value> = String::from_utf8(jsonl_out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        jsonl_lines
            .iter()
            .any(|l| l["kind"] == "summary" && l["v"] == 1),
        "{jsonl_lines:?}"
    );
    assert!(
        jsonl_lines.iter().any(|l| l["kind"] == "workspace-orphan"),
        "{jsonl_lines:?}"
    );

    assert_eq!(
        fs::read(&sb.db).unwrap(),
        db_bytes_before,
        "brot session report must not mutate brot.db"
    );
    assert_eq!(
        fs::read(&wal_path).unwrap(),
        wal_bytes_before,
        "brot session report must not checkpoint -wal"
    );
    drop(writer);

    // Unregistered ambient session with `--all` must report top-level `registered: false`.
    let unreg_all = parse_json(
        &sb.cmd_in(Some(&repo.path))
            .env("CLAUDE_CODE_SESSION_ID", "cc-unregistered-fresh")
            .args(["session", "report", "--all", "--offline", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(unreg_all["registered"], false, "{unreg_all}");
    assert!(unreg_all.get("session").is_none());

    // 3. Behind-schema DB fails closed with BROT501 (exit 5).
    let v1_db = sb.dir.join("v1/brot.db");
    create_v1_db(&v1_db);
    let err_out = sb
        .cmd_in(Some(&repo.path))
        .env("BROT_DB", &v1_db)
        .env("CLAUDE_CODE_SESSION_ID", "cc-rep-1")
        .args(["session", "report", "-o", "json"])
        .assert()
        .code(5)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    assert_eq!(parse_json(&err_out)["error"]["code"], "BROT501");
}

#[test]
fn l4_e2e_missing_attribution_blocks_global_widening_and_returns_explicit_scope() {
    let sb = Sandbox::new("l4-unattr-guard");
    let gone_file = sb.dir.join("vanished.txt");
    let flag_file = sb.dir.join("flag.txt");
    fs::write(&gone_file, "x").unwrap();
    fs::write(&flag_file, "y").unwrap();

    // Register owned object + agent blocker + checked path-absent blocker under an agent session.
    sb.cmd(&[
        "object",
        "register",
        gone_file.to_str().unwrap(),
        "--type",
        "file",
    ])
    .env("CLAUDE_CODE_SESSION_ID", "cc-owner-1")
    .assert()
    .success();
    sb.cmd(&["blocker", "add", "obj_1", "--text", "owned blocker"])
        .env("CLAUDE_CODE_SESSION_ID", "cc-owner-1")
        .assert()
        .success();
    sb.cmd(&[
        "blocker",
        "add",
        "obj_1",
        "--condition",
        "path-absent",
        "--ref",
        flag_file.to_str().unwrap(),
    ])
    .env("CLAUDE_CODE_SESSION_ID", "cc-owner-1")
    .assert()
    .success();

    // Delete both files so `doctor --fix` and `blocker evaluate` WOULD mutate rows if widened.
    fs::remove_file(&gone_file).unwrap();
    fs::remove_file(&flag_file).unwrap();

    // Unattributed non-TTY calls (`sb.cmd` strips all session env vars and pipes stdin).
    let obj_doc = parse_json(
        &sb.cmd(&["object", "list", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(obj_doc["objects"], serde_json::json!([]));
    assert_eq!(obj_doc["scope"], "unresolved-attribution");
    assert_eq!(obj_doc["hints"][0]["kind"], "unresolved-attribution");

    let obj_table = String::from_utf8(
        sb.cmd(&["object", "list", "-o", "table"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(obj_table.contains("unresolved-attribution"), "{obj_table}");
    assert!(!obj_table.contains("no objects in scope"), "{obj_table}");
    assert!(!obj_table.contains("obj_1"), "{obj_table}");

    let blk_doc = parse_json(
        &sb.cmd(&["blocker", "list", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(blk_doc["blockers"], serde_json::json!([]));
    assert_eq!(blk_doc["scope"], "unresolved-attribution");
    assert_eq!(blk_doc["hints"][0]["kind"], "unresolved-attribution");

    let eval_doc = parse_json(
        &sb.cmd(&["blocker", "evaluate", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(eval_doc["evaluations"], serde_json::json!([]));
    assert_eq!(eval_doc["scope"], "unresolved-attribution");
    assert_eq!(eval_doc["hints"][0]["kind"], "unresolved-attribution");

    let rec_doc = parse_json(
        &sb.cmd(&["reconcile", "--dry-run", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(rec_doc["reconcile"]["open_checked"], 0);
    assert_eq!(rec_doc["scope"], "unresolved-attribution");
    assert_eq!(rec_doc["hints"][0]["kind"], "unresolved-attribution");
    let rec_table = String::from_utf8(
        sb.cmd(&["reconcile", "--dry-run", "-o", "table"])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone(),
    )
    .unwrap();
    assert!(
        rec_table.contains("unresolved-attribution")
            && !rec_table.contains("unverified closes remaining: 0"),
        "{rec_table}"
    );

    let doc_ro = parse_json(
        &sb.cmd(&["doctor", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(doc_ro["doctor"]["objects"], serde_json::json!([]));
    assert_eq!(doc_ro["doctor"]["scope"], "unresolved-attribution");
    assert_eq!(
        doc_ro["doctor"]["hints"][0]["kind"],
        "unresolved-attribution"
    );

    // Even `doctor --fix` without `--all` refuses global widening and does NOT mutate obj_1.
    let doc_fix = parse_json(
        &sb.cmd(&["doctor", "--fix", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(doc_fix["doctor"]["objects"], serde_json::json!([]));
    assert_eq!(doc_fix["doctor"]["scope"], "unresolved-attribution");

    // Verify obj_1 is STILL blocked (neither `blocker evaluate` nor `doctor --fix` touched it!).
    let view = parse_json(
        &sb.cmd(&["object", "view", "obj_1", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(view["object"]["status"], "blocked", "{view}");

    // Explicit `--all` or `--session ses_1` succeeds and sees obj_1.
    let all_list = parse_json(
        &sb.cmd(&["object", "list", "--all", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(all_list["objects"].as_array().unwrap().len(), 1);
    assert_eq!(all_list["objects"][0]["id"], "obj_1");

    let ses_list = parse_json(
        &sb.cmd(&["--session", "ses_1", "object", "list", "-o", "json"])
            .assert()
            .success()
            .get_output()
            .stdout,
    );
    assert_eq!(ses_list["objects"].as_array().unwrap().len(), 1);
    assert_eq!(ses_list["objects"][0]["id"], "obj_1");
}

#[test]
fn l4_e2e_skill_view_is_byte_identical_static_and_all_agent_json_outputs_pin_v1() {
    let sb = Sandbox::new("l4-static-v1");
    let bad_cfg = sb.dir.join("bad.toml");
    fs::write(&bad_cfg, "not valid toml [[[").unwrap();
    let v1_db = sb.dir.join("v1/brot.db");
    create_v1_db(&v1_db);

    // `brot skill view` produces byte-identical output across missing DB, broken
    // config, behind-schema DB, and live initialized DB.
    let baseline_json = sb
        .cmd(&["skill", "view", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let baseline_table = sb
        .cmd(&["skill", "view", "-o", "table"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let with_bad_cfg = sb
        .cmd(&[
            "--config",
            bad_cfg.to_str().unwrap(),
            "skill",
            "view",
            "-o",
            "json",
        ])
        .env("CLAUDE_CODE_SESSION_ID", "cc-static")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(with_bad_cfg, baseline_json);

    let with_v1_db = sb
        .cmd(&["skill", "view", "-o", "table"])
        .env("BROT_DB", &v1_db)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(with_v1_db, baseline_table);

    // Seed a real object and verify `"v": 1` on every agent-facing `-o json` command.
    let sample = sb.dir.join("sample.txt");
    fs::write(&sample, "hello").unwrap();
    sb.cmd(&[
        "object",
        "register",
        sample.to_str().unwrap(),
        "--type",
        "file",
    ])
    .env("CLAUDE_CODE_SESSION_ID", "cc-v1")
    .assert()
    .success();

    let with_live_db = sb
        .cmd(&["skill", "view", "-o", "json"])
        .env("CLAUDE_CODE_SESSION_ID", "cc-v1")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(with_live_db, baseline_json);

    let v1_commands: &[&[&str]] = &[
        &["status", "-o", "json"],
        &["sweep", "--dry-run", "-o", "json"],
        &["check", "list", "-o", "json"],
        &["check", "view", "K101", "-o", "json"],
        &["session", "current", "-o", "json"],
        &["session", "report", "--offline", "-o", "json"],
        &["object", "clean", "obj_1", "--dry-run", "-o", "json"],
        &["skill", "view", "-o", "json"],
    ];
    for args in v1_commands {
        let out = sb
            .cmd(args)
            .env("CLAUDE_CODE_SESSION_ID", "cc-v1")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let doc = parse_json(&out);
        assert_eq!(doc["v"], 1, "missing pinned v=1 on {args:?}: {doc}");
    }
}
