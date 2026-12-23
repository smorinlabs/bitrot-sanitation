//! L3-HOOK-PERF-MAINT end-to-end binary verification for:
//! - Proposal #5: explicit idempotent `brot db init`
//! - ADR-0001 §3.2 / Q5.A: strict read-only open across all read commands
//!   (missing DB -> zero creation, behind DB -> `BROT501` exit 5, zero writes,
//!   zero background spawns even under opt-in `on-write`)
//! - Q5.A: `maintenance_due: true` JSON hints and explicit `brot maintain`.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]

use std::fs;
use std::path::Path;
use std::time::Duration;

use crate::p05_support as p05;
use p05::Lab;
use rusqlite::Connection;

fn write_user_config(lab: &Lab, body: &str) {
    let path = lab.sb.dir.join("config/brot/brot_config.toml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn object_status(lab: &Lab, id: &str) -> String {
    let conn = Connection::open(&lab.sb.db).unwrap();
    conn.query_row(
        "SELECT status FROM objects WHERE id = ?1",
        [p05::num(id)],
        |r| r.get(0),
    )
    .unwrap()
}

fn held_count(lab: &Lab) -> i64 {
    let conn = Connection::open(&lab.sb.db).unwrap();
    conn.query_row(
        "SELECT COUNT(*) FROM quarantine_items WHERE state = 'held'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

fn machine_id(db: &Path) -> String {
    let conn = Connection::open(db).unwrap();
    conn.query_row("SELECT value FROM meta WHERE key = 'machine_id'", [], |r| {
        r.get(0)
    })
    .unwrap()
}

#[test]
fn db_init_creates_idempotent_migrates_behind_and_refuses_newer() {
    let lab = Lab::new("l3-db-init");
    assert!(!lab.sb.db.exists());

    // 1. Fresh create.
    let first = lab.ok(&["db", "init", "-o", "json"]);
    assert!(first.stderr.is_empty(), "{}", first.text());
    let v = first.json();
    assert_eq!(v["init"]["created"], true, "{v}");
    assert!(v["init"].get("migrated_from").is_none(), "{v}");
    assert_eq!(v["init"]["schema_version"], 16, "{v}");
    assert!(lab.sb.db.exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&lab.sb.db).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "db init must preserve 0600 file permissions");
    }

    let mid = machine_id(&lab.sb.db);
    let f = lab.file("keep-me.txt", "hello");
    let obj_id = lab.register_path(&f, "file");

    // 2. Idempotent repeat: no-op, preserves machine_id and rows.
    let second = lab.ok(&["db", "init", "-o", "json"]);
    assert!(second.stderr.is_empty(), "{}", second.text());
    let v2 = second.json();
    assert_eq!(v2["init"]["created"], false, "{v2}");
    assert!(v2["init"].get("migrated_from").is_none(), "{v2}");
    assert_eq!(v2["init"]["schema_version"], 16, "{v2}");
    assert_eq!(machine_id(&lab.sb.db), mid);
    assert_eq!(object_status(&lab, &obj_id), "active");

    // Table, jsonl, and name formats succeed cleanly.
    let tbl = lab.ok(&["db", "init"]);
    assert!(
        tbl.stdout.contains("already initialized") && tbl.stdout.contains("schema v16"),
        "{}",
        tbl.text()
    );
    let jl = lab.ok(&["db", "init", "-o", "jsonl"]);
    let jl_val: serde_json::Value = serde_json::from_str(jl.stdout.trim()).unwrap();
    assert_eq!(jl_val["init"]["schema_version"], 16);
    let nm = lab.ok(&["db", "init", "-o", "name"]);
    assert!(nm.stdout.is_empty(), "{}", nm.text());

    // 3. Behind-schema DB (empty schema-v0 file) is migrated by `db init`.
    let behind_lab = Lab::new("l3-db-init-behind");
    fs::create_dir_all(behind_lab.sb.db.parent().unwrap()).unwrap();
    fs::File::create(&behind_lab.sb.db).unwrap();
    let mig = behind_lab.ok(&["db", "init", "-o", "json"]);
    let mv = mig.json();
    assert_eq!(mv["init"]["created"], false, "{mv}");
    assert_eq!(mv["init"]["migrated_from"], 0, "{mv}");
    assert_eq!(mv["init"]["schema_version"], 16, "{mv}");
    let tbl_mig = behind_lab.ok(&["db", "init"]);
    assert!(tbl_mig.stdout.contains("already initialized"));

    // 4. Newer-schema DB fails closed with BROT501 (exit 5) and leaves bytes untouched.
    Connection::open(&lab.sb.db)
        .unwrap()
        .pragma_update(None, "user_version", 999)
        .unwrap();
    let before_bytes = fs::read(&lab.sb.db).unwrap();
    let newer = lab.run(&["db", "init", "-o", "json"]);
    newer.assert_code(5, "BROT501");
    assert!(newer.stdout.is_empty(), "{}", newer.text());
    assert_eq!(fs::read(&lab.sb.db).unwrap(), before_bytes);
}

#[test]
fn read_only_commands_on_missing_db_create_nothing_and_return_expected_codes() {
    let lab = Lab::new("l3-ro-missing");
    let db_dir = lab.sb.db.parent().unwrap();
    assert!(!db_dir.exists());

    // List, status, doctor, maintain, and dry-run commands exit 0 and create nothing.
    let zero_cases: &[&[&str]] = &[
        &["object", "list"],
        &["object", "list", "--all", "-o", "json"],
        &["blocker", "list"],
        &["blocker", "list", "--all", "-o", "json"],
        &["session", "list"],
        &["session", "list", "-o", "json"],
        &["quarantine", "list"],
        &["quarantine", "list", "-o", "json"],
        &["quarantine", "purge", "--dry-run", "-o", "json"],
        &[
            "db",
            "prune",
            "--cleaned-before",
            "2026-01-01",
            "--dry-run",
            "-o",
            "json",
        ],
        &["status", "--all", "--local-only", "-o", "json"],
        &["sweep", "--all", "--local-only", "--dry-run", "-o", "json"],
        &[
            "reconcile",
            "--all",
            "--local-only",
            "--dry-run",
            "-o",
            "json",
        ],
        &["doctor"],
        &["doctor", "-o", "json"],
        &["maintain", "--local-only", "--dry-run", "-o", "json"],
        &["maintain", "--local-only", "-o", "json"],
    ];
    for args in zero_cases {
        let out = lab.ok(args);
        assert!(
            !lab.sb.db.exists() && !db_dir.exists(),
            "brot {args:?} must not create DB or parent dir\n{}",
            out.text()
        );
    }

    // Single-item lookups, clean --dry-run <id>, and raw export exit 3 (BROT301) and create nothing.
    let not_found_cases: &[&[&str]] = &[
        &["object", "view", "obj_1", "-o", "json"],
        &["session", "view", "ses_1", "-o", "json"],
        &["quarantine", "purge", "obj_1", "--dry-run", "-o", "json"],
        &["object", "clean", "obj_1", "--dry-run", "-o", "json"],
        &["db", "export", "-o", "json"],
    ];
    for args in not_found_cases {
        let out = lab.run(args);
        out.assert_code(3, "BROT301");
        assert!(out.stdout.is_empty(), "brot {args:?}: {}", out.text());
        assert!(
            !lab.sb.db.exists() && !db_dir.exists(),
            "brot {args:?} must not create DB or parent dir"
        );
    }

    // Flag/argument validation still fails with BROT201 (exit 2) before missing-DB short-circuit.
    let invalid_cases: &[&[&str]] = &[
        &[
            "object",
            "list",
            "--older-than",
            "not-a-duration",
            "-o",
            "json",
        ],
        &["session", "view", "not-a-session-ref", "-o", "json"],
        &[
            "db",
            "prune",
            "--cleaned-before",
            "not-a-cutoff",
            "--dry-run",
            "-o",
            "json",
        ],
    ];
    for args in invalid_cases {
        let out = lab.run(args);
        out.assert_code(2, "BROT201");
        assert!(!lab.sb.db.exists() && !db_dir.exists());
    }
}

#[test]
fn read_only_commands_on_behind_schema_fail_closed_with_brot501_and_write_nothing() {
    let lab = Lab::new("l3-ro-behind");
    let db_dir = lab.sb.db.parent().unwrap();
    fs::create_dir_all(db_dir).unwrap();
    fs::File::create(&lab.sb.db).unwrap();
    let before_bytes = fs::read(&lab.sb.db).unwrap();

    let cases: &[&[&str]] = &[
        &["object", "list", "-o", "json"],
        &["object", "view", "obj_1", "-o", "json"],
        &["blocker", "list", "-o", "json"],
        &["session", "list", "-o", "json"],
        &["session", "view", "ses_1", "-o", "json"],
        &["quarantine", "list", "-o", "json"],
        &["quarantine", "purge", "--dry-run", "-o", "json"],
        &["db", "export", "-o", "json"],
        &[
            "db",
            "prune",
            "--cleaned-before",
            "2026-01-01",
            "--dry-run",
            "-o",
            "json",
        ],
        &["status", "--all", "--local-only", "-o", "json"],
        &["sweep", "--all", "--local-only", "--dry-run", "-o", "json"],
        &[
            "reconcile",
            "--all",
            "--local-only",
            "--dry-run",
            "-o",
            "json",
        ],
        &["doctor", "-o", "json"],
        &["maintain", "--local-only", "--dry-run", "-o", "json"],
        &["maintain", "--local-only", "-o", "json"],
    ];
    for args in cases {
        let out = lab.run(args);
        out.assert_code(5, "BROT501");
        assert!(out.stdout.is_empty(), "brot {args:?}: {}", out.text());
        assert_eq!(
            fs::read(&lab.sb.db).unwrap(),
            before_bytes,
            "brot {args:?} modified behind DB"
        );
        assert!(
            !db_dir.join("backups").exists() && !db_dir.join("migrate.lock").exists(),
            "brot {args:?} created migration artifacts"
        );
    }
}

#[test]
fn read_only_commands_write_zero_rows_and_spawn_zero_workers_under_on_write_mode() {
    let lab = Lab::new("l3-ro-zero-writes");
    write_user_config(
        &lab,
        "[delete]\nauto-purge = \"off\"\n[reconcile]\nmode = \"off\"\nnetwork = false\n",
    );

    let expired = lab.file("expired.bin", "payload");
    let expired_id = lab.register_path(&expired, "file");
    lab.ok(&["object", "clean", &expired_id, "--yes"]);

    let stale = lab.file("stale.txt", "stale");
    let stale_id = lab.register_path(&stale, "file");
    fs::remove_file(&stale).unwrap();

    // Backdate both so both auto-purge and reconcile have due work.
    let conn = Connection::open(&lab.sb.db).unwrap();
    conn.execute(
        "UPDATE quarantine_items SET moved_at = '2020-01-01T00:00:00.000Z' WHERE object_id = ?1",
        [p05::num(&expired_id)],
    )
    .unwrap();
    conn.execute(
        "UPDATE objects SET created_at = '2020-01-01T00:00:00.000Z', status_checked_at = '2020-01-01T00:00:00.000Z' WHERE id = ?1",
        [p05::num(&stale_id)],
    )
    .unwrap();
    drop(conn);

    // Enable opt-in `on-write` for both subsystems.
    write_user_config(
        &lab,
        "[delete]\nauto-purge = \"on-write\"\n[reconcile]\nmode = \"on-write\"\nnetwork = false\n",
    );

    let locks_dir = lab.sb.db.parent().unwrap().join("locks");
    let _ = fs::remove_file(locks_dir.join("auto-purge.lock"));
    let _ = fs::remove_file(locks_dir.join("reconcile.lock"));

    let before = lab.snapshot().tables;
    let ro_cases: &[&[&str]] = &[
        &["object", "list", "--all", "-o", "json"],
        &["object", "view", &stale_id, "-o", "json"],
        &["blocker", "list", "--all", "-o", "json"],
        &["session", "list", "-o", "json"],
        &["quarantine", "list", "-o", "json"],
        &["quarantine", "purge", "--dry-run", "-o", "json"],
        &["db", "export"],
        &[
            "db",
            "prune",
            "--cleaned-before",
            "2026-01-01",
            "--dry-run",
            "-o",
            "json",
        ],
        &["status", "--all", "--local-only", "-o", "json"],
        &["sweep", "--all", "--local-only", "--dry-run", "-o", "json"],
        &[
            "reconcile",
            "--all",
            "--local-only",
            "--dry-run",
            "-o",
            "json",
        ],
        &["doctor", "--all", "-o", "json"],
        &["maintain", "--local-only", "--dry-run", "-o", "json"],
    ];
    for args in ro_cases {
        let out = lab.ok(args);
        assert!(
            out.stderr.is_empty(),
            "read-only brot {args:?} wrote stderr: {}",
            out.text()
        );
    }

    std::thread::sleep(Duration::from_millis(250));
    assert_eq!(
        lab.snapshot().tables,
        before,
        "read-only commands must perform zero DB writes (including action_log and meta)"
    );
    assert!(
        !locks_dir.join("auto-purge.lock").exists(),
        "read-only commands must never spawn auto-purge"
    );
    assert!(
        !locks_dir.join("reconcile.lock").exists(),
        "read-only commands must never spawn reconcile"
    );
    assert_eq!(held_count(&lab), 1);
    assert_eq!(object_status(&lab, &stale_id), "active");
}

#[test]
fn maintenance_due_json_hints_and_explicit_brot_maintain_lifecycle() {
    let lab = Lab::new("l3-maintain-lifecycle");

    // 1. Default config (`notify` for both): clean DB emits NO `maintenance_due`.
    let fresh = lab.file("fresh.txt", "ok");
    let _fresh_id = lab.register_path(&fresh, "file");

    let hint_cmds: &[&[&str]] = &[
        &["status", "--all", "--local-only", "-o", "json"],
        &["doctor", "--all", "-o", "json"],
        &["object", "list", "--all", "-o", "json"],
        &["quarantine", "list", "-o", "json"],
    ];
    for args in hint_cmds {
        let v = lab.ok(args).json();
        assert!(
            v.get("maintenance_due").is_none(),
            "clean DB must not emit maintenance_due for {args:?}: {v}"
        );
    }

    // 2. Seed an expired quarantine item and a past-SLA vanished object.
    let exp = lab.file("exp.bin", "data");
    let exp_id = lab.register_path(&exp, "file");
    lab.ok(&["object", "clean", &exp_id, "--yes"]);

    let stale = lab.file("vanished.txt", "gone");
    let stale_id = lab.register_path(&stale, "file");
    fs::remove_file(&stale).unwrap();

    let conn = Connection::open(&lab.sb.db).unwrap();
    conn.execute(
        "UPDATE quarantine_items SET moved_at = '2020-01-01T00:00:00.000Z' WHERE object_id = ?1",
        [p05::num(&exp_id)],
    )
    .unwrap();
    conn.execute(
        "UPDATE objects SET created_at = '2020-01-01T00:00:00.000Z', status_checked_at = '2020-01-01T00:00:00.000Z' WHERE id = ?1",
        [p05::num(&stale_id)],
    )
    .unwrap();
    drop(conn);

    // Every hint-eligible JSON read emits `"maintenance_due": true`.
    for args in hint_cmds {
        let v = lab.ok(args).json();
        assert_eq!(
            v.get("maintenance_due"),
            Some(&serde_json::json!(true)),
            "expected maintenance_due: true for {args:?}: {v}"
        );
    }

    // Setting both modes to `off` suppresses `maintenance_due`.
    write_user_config(
        &lab,
        "[delete]\nauto-purge = \"off\"\n[reconcile]\nmode = \"off\"\n",
    );
    for args in hint_cmds {
        let v = lab.ok(args).json();
        assert!(
            v.get("maintenance_due").is_none(),
            "off modes must suppress maintenance_due for {args:?}: {v}"
        );
    }
    fs::remove_file(lab.sb.dir.join("config/brot/brot_config.toml")).unwrap();

    // 3. `brot maintain --dry-run` previews both phases without mutating DB.
    let before = lab.snapshot().tables;
    let dry = lab.ok(&["maintain", "--local-only", "--dry-run", "-o", "json"]);
    let dv = dry.json();
    assert_eq!(dv["maintain"]["dry_run"], true, "{dv}");
    assert_eq!(
        dv["maintain"]["reconcile"]["reconciled_open"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{dv}"
    );
    assert_eq!(
        dv["maintain"]["purge"]["purged"].as_array().unwrap().len(),
        1,
        "{dv}"
    );
    assert_eq!(
        lab.snapshot().tables,
        before,
        "maintain --dry-run must write nothing"
    );

    // 4. `brot maintain --no-input` without `--yes` fails closed BEFORE mutating reconcile.
    let refused = lab.run(&["maintain", "--local-only", "--no-input", "-o", "json"]);
    refused.assert_code(2, "BROT205");
    assert_eq!(
        object_status(&lab, &stale_id),
        "active",
        "reconcile must not run when --no-input refuses purge"
    );
    assert_eq!(held_count(&lab), 1);

    // 5. `brot maintain --skip-purge` reconciles only; `maintenance_due` still true for purge.
    let rec_only = lab.ok(&["maintain", "--local-only", "--skip-purge", "-o", "json"]);
    let rv = rec_only.json();
    assert!(rv["maintain"]["reconcile"].is_object(), "{rv}");
    assert!(rv["maintain"].get("purge").is_none(), "{rv}");
    assert_eq!(object_status(&lab, &stale_id), "gone");
    assert_eq!(held_count(&lab), 1);
    assert_eq!(
        lab.ok(&["status", "--all", "--local-only", "-o", "json"])
            .json()
            .get("maintenance_due"),
        Some(&serde_json::json!(true))
    );

    // 6. `brot maintain --skip-reconcile --yes` purges expired quarantine item.
    let purge_only = lab.ok(&[
        "maintain",
        "--local-only",
        "--skip-reconcile",
        "--yes",
        "-o",
        "json",
    ]);
    let pv = purge_only.json();
    assert!(pv["maintain"].get("reconcile").is_none(), "{pv}");
    assert_eq!(
        pv["maintain"]["purge"]["purged"].as_array().unwrap().len(),
        1,
        "{pv}"
    );
    assert_eq!(held_count(&lab), 0);

    // 7. After maintenance completes, `maintenance_due` is absent everywhere.
    for args in hint_cmds {
        let v = lab.ok(args).json();
        assert!(
            v.get("maintenance_due").is_none(),
            "after maintain, maintenance_due must clear for {args:?}: {v}"
        );
    }

    // 8. Exercise table, jsonl, and name renderers on `brot maintain`.
    let tbl = lab.ok(&["maintain", "--local-only", "--yes"]);
    assert!(
        tbl.stdout.contains("maintain:") && tbl.stdout.contains("quarantine purge:"),
        "{}",
        tbl.text()
    );
    let jl = lab.ok(&["maintain", "--local-only", "--yes", "-o", "jsonl"]);
    let last_line: serde_json::Value =
        serde_json::from_str(jl.stdout.lines().last().unwrap()).unwrap();
    assert_eq!(last_line["kind"], "summary", "{last_line}");
    let nm = lab.ok(&["maintain", "--local-only", "--yes", "-o", "name"]);
    assert!(nm.stdout.is_empty(), "{}", nm.text());
}
