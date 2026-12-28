//! P05-TS08 and the dry-run side of P05-T12, through the real binary:
//! `object clean --dry-run` opens the database read-only and changes
//! nothing (design §9.3).
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use std::path::{Path, PathBuf};

use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;
use rusqlite::Connection;
use serde_json::Value;
use support::brot::Sandbox;

fn cmd(s: &Sandbox, args: &[&str]) -> assert_cmd::Command {
    let mut c = s.cmd(args);
    c.env("CODEX_THREAD_ID", "lane-d-dry");
    c
}

/// Register `value` as `type_`, validate it, and return its ID.
fn register(s: &Sandbox, value: &str, type_: &str) -> String {
    let mut args = vec!["object", "register", value, "--type", type_, "-o", "json"];
    if type_ == "custom" {
        args.extend(["--subtype", "job"]);
    }
    let out = cmd(s, &args).assert().success().get_output().stdout.clone();
    let v: Value = serde_json::from_slice(&out).unwrap();
    let id = v["object"]["id"]
        .as_str()
        .or_else(|| v["id"].as_str())
        .unwrap()
        .to_owned();
    cmd(s, &["object", "validate", &id]).assert().success();
    id
}

/// Every table's rows, by query, in key order: the logical content.
fn content(db: &Path) -> Vec<(String, Vec<String>)> {
    let c = Connection::open(db).unwrap();
    let mut st = c
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    let tables: Vec<String> = st
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    tables
        .into_iter()
        .map(|t| {
            let mut q = c
                .prepare(&format!("SELECT * FROM \"{t}\" ORDER BY rowid"))
                .or_else(|_| c.prepare(&format!("SELECT * FROM \"{t}\"")))
                .unwrap();
            let n = q.column_count();
            let rows: Vec<String> = q
                .query_map([], |r| {
                    let mut cells = Vec::new();
                    for i in 0..n {
                        let v: rusqlite::types::Value = r.get(i)?;
                        cells.push(format!("{v:?}"));
                    }
                    Ok(cells.join("|"))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            (t, rows)
        })
        .collect()
}

fn backups(s: &Sandbox) -> Vec<PathBuf> {
    support::files_in(&s.db.parent().unwrap().join("backups"))
}

fn hook_log(s: &Sandbox) -> Option<Vec<u8>> {
    std::fs::read(s.dir.join("state/brot/hook.log")).ok()
}

/// With no database file at all, every ID is `BROT301`, exit 3, and no
/// file or directory is created.
#[test]
fn ts08_with_no_database_every_id_is_brot301_and_nothing_is_created() {
    let s = Sandbox::new("dry-none");
    for ids in [&["obj_1"][..], &["obj_1", "obj_2"]] {
        let mut args = vec!["object", "clean", "--dry-run"];
        args.extend(ids);
        cmd(&s, &args).assert().code(3).stderr(contains("BROT301"));
    }
    assert!(!s.db.exists());
    assert!(!s.db.parent().unwrap().exists(), "no directory is created");
}

/// A database behind the binary's schema is `BROT501`, exit 5: the dry
/// run never migrates and writes no backup.
#[test]
fn ts08_a_pending_migration_is_brot501_and_writes_no_backup() {
    let s = Sandbox::new("dry-behind");
    let id = register(&s, "job-behind", "custom");
    Connection::open(&s.db)
        .unwrap()
        .execute_batch("PRAGMA user_version = 3;")
        .unwrap();
    let (before, saved) = (content(&s.db), backups(&s));
    cmd(&s, &["object", "clean", &id, "--dry-run"])
        .assert()
        .code(5)
        .stderr(contains("BROT501").and(contains("doctor --fix")));
    assert_eq!(backups(&s), saved);
    assert_eq!(content(&s.db), before);
}

/// A stale stored status, an override, an unknown calling session: the
/// logical database content, the backups directory and `hook.log` are
/// unchanged afterwards (SQLite's `-wal`/`-shm` files are not counted).
#[test]
fn ts08_a_dry_run_changes_nothing() {
    let s = Sandbox::new("dry-nothing");
    let work = s.dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let stale = work.join("stale.txt");
    std::fs::write(&stale, b"x").unwrap();
    let stale_id = register(&s, stale.to_str().unwrap(), "file");
    let job = register(&s, "job-dry", "custom");
    std::fs::remove_file(&stale).unwrap();
    let (before, saved, log) = (content(&s.db), backups(&s), hook_log(&s));

    // L2 already-gone: a vanished file previews `already-gone` (exit 0) and writes nothing.
    cmd(&s, &["object", "clean", &stale_id, "--dry-run"])
        .assert()
        .success()
        .stdout(contains(format!("{stale_id} already-gone")).and(contains("plan_fingerprint:")));
    cmd(
        &s,
        &[
            "object",
            "clean",
            &job,
            "--dry-run",
            "--force-agent",
            "--override",
            "BROT504:no-check",
            "--reason",
            "done",
        ],
    )
    .assert()
    .success()
    .stdout(contains(format!("{job} planned")));
    // An unknown session cannot take over the job, even with an override.
    // Refusing it must not create a session or mutate any other state.
    cmd(
        &s,
        &[
            "object",
            "clean",
            &job,
            "--dry-run",
            "--force-agent",
            "--override",
            "BROT504:no-check",
            "--reason",
            "done",
        ],
    )
    .env("CODEX_THREAD_ID", "a-session-never-seen")
    .assert()
    .code(4)
    .stderr(contains("BROT402"));

    assert_eq!(content(&s.db), before);
    assert_eq!(backups(&s), saved);
    assert_eq!(hook_log(&s), log);
    assert!(!s.db.parent().unwrap().join("locks").exists());
    assert!(!s.db.parent().unwrap().join("quarantine").exists());
}

/// The dry run of a real `file` prints the capture into the central area
/// with `<n>`, and the full path set; the real run then quarantines it at
/// that path with `<n>` the row ID.
#[test]
fn ts08_the_dry_run_plan_matches_the_real_run_of_a_file() {
    let s = Sandbox::new("dry-file");
    let work = s.dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let f = work.join("notes.txt");
    std::fs::write(&f, b"keep me").unwrap();
    let id = register(&s, f.to_str().unwrap(), "file");
    let n = id.trim_start_matches("obj_");
    let out = cmd(&s, &["object", "clean", &id, "--dry-run", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let dry: Value = serde_json::from_slice(&out).unwrap();
    let plan = &dry["clean"]["objects"][0]["plan"];
    assert_eq!(plan["mode"], "quarantine");
    assert_eq!(plan["paths"], serde_json::json!([f.to_str().unwrap()]));
    assert_eq!(plan["captures"][0]["area"], "central");
    let placeholder = plan["captures"][0]["item_path"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        placeholder.ends_with(&format!("/{n}/<n>/item/notes.txt")),
        "{placeholder}"
    );
    assert!(f.exists(), "the dry run moved nothing");

    let out = cmd(&s, &["object", "clean", &id, "--yes", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let real: Value = serde_json::from_slice(&out).unwrap();
    let o = &real["clean"]["objects"][0];
    assert_eq!(o["outcome"], "quarantined");
    let item = o["plan"]["captures"][0]["item_path"].as_str().unwrap();
    assert_eq!(item, placeholder.replace("<n>", "1"));
    assert!(!f.exists());
    assert_eq!(std::fs::read(item).unwrap(), b"keep me");
    let mut real_plan = o["plan"].clone();
    real_plan["captures"][0]["item_path"] = Value::String(placeholder);
    assert_eq!(&real_plan, plan, "equal but for <n>");
    // The `clean` action: the pipeline's keys beside the effect's own.
    let detail: String = Connection::open(&s.db)
        .unwrap()
        .query_row(
            "SELECT detail FROM action_log WHERE action = 'clean'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let detail: Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(detail["mode"], "quarantine", "{detail}");
    assert_eq!(detail["cleared"], serde_json::json!([]), "{detail}");
    assert!(detail["backup_refs"].is_array(), "{detail}");
    assert!(
        detail.as_object().unwrap().len() > 3,
        "the effect's record: {detail}"
    );
}
