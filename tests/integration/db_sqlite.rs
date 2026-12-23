//! P03-TS05 (SQLite half): export and import round-trip every table and
//! column, and `prune_objects` lifts the append-only trigger only for its
//! own transaction.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use bitrot_sanitation::sqlite::SqliteStore;
use bitrot_sanitation_core::dbio::{PRUNE_IN_PROGRESS, TABLES, Tables};
use bitrot_sanitation_core::model::ObjectId;
use bitrot_sanitation_core::store::{self, Store};
use bitrot_sanitation_core::{BrotError, ErrorCode};
use rusqlite::Connection;

/// One row in every table, every column set, including the ones no service
/// writes yet (`harness_pid`, `delete_command`, quarantine, backup_refs, hook events).
const SEED: &str = r#"
INSERT INTO sessions (id, harness, harness_session_id, instance_id, start_cwd, start_source, transcript_path, harness_pid, harness_pid_started, liveness, liveness_checked_at, end_reason, started_at, ended_at, last_event_at, last_fyi_at) VALUES (1,'claude-code','s-1','inst-1','/w','startup','/t.jsonl',4242,'2026-11-01T00:00:00.000Z','active','2026-11-01T00:00:01.000Z',NULL,'2026-11-01T00:00:00.000Z',NULL,'2026-11-01T00:00:02.000Z','2026-11-01T00:00:03.000Z');
INSERT INTO sessions (id, harness, harness_session_id, instance_id, start_cwd, start_source, transcript_path, harness_pid, harness_pid_started, liveness, liveness_checked_at, end_reason, started_at, ended_at, last_event_at, last_fyi_at) VALUES (2,'codex','t-2',NULL,NULL,'fork',NULL,NULL,NULL,'presumed-dead',NULL,'gone','2026-11-01T00:00:00.000Z','2026-11-02T00:00:00.000Z',NULL,NULL);
INSERT INTO session_links VALUES (2,1,'forked_from','hook','codex.session_meta.forked_from_id','2026-11-01T00:00:00.000Z');
INSERT INTO objects (id, type, subtype, locator_key, locator_json, status, orphaned, needs_validation, status_checked_at, status_reason, delete_command, check_command, check_timeout_ms, created_at, updated_at, close_verified, close_rule, close_prior_status, close_bypass, revision, lifetime, validation_reason, creation_sha, repo_common_dir, creation_proving, intent, observed_state, observed_confidence, observed_fingerprint, observed_reason, observed_at, ledger_state) VALUES (1,'file',NULL,'/w/a','{"path":"/w/a"}','cleaned',0,0,'2026-11-01T00:00:00.000Z','marked cleaned',NULL,NULL,NULL,'2026-11-01T00:00:00.000Z','2026-11-01T00:00:00.000Z','verified','X301','keep',1,0,1,NULL,NULL,'/w/.git',0,'ephemeral','absent','verified',NULL,'marked cleaned','2026-11-01T00:00:00.000Z','disposed');
INSERT INTO objects (id, type, subtype, locator_key, locator_json, status, orphaned, needs_validation, status_checked_at, status_reason, delete_command, check_command, check_timeout_ms, created_at, updated_at, close_verified, close_rule, close_prior_status, close_bypass, revision, lifetime, validation_reason, creation_sha, repo_common_dir, creation_proving, intent, observed_state, observed_confidence, observed_fingerprint, observed_reason, observed_at, ledger_state) VALUES (2,'cloud','run.service','gcp/p/r/s','{}','cleaning',1,1,'2026-11-01T00:00:00.000Z','registered','["gcloud","run","services","delete","s"]','["gcloud","run","services","describe","s"]',30000,'2026-11-01T00:00:00.000Z','2026-11-01T00:00:00.000Z',NULL,NULL,NULL,0,0,0,'hook-capture','1111111111111111111111111111111111111111','/w/.git',1,'ephemeral','unknown',NULL,'fp-2','registered','2026-11-01T00:00:00.000Z','claiming');
INSERT INTO registrations VALUES (1,1,1,'agent','argv:brot object register a','2026-11-01T00:00:00.000Z',1,NULL,0);
INSERT INTO notes VALUES (7,1,1,'a note','2026-11-01T00:00:00.000Z');
INSERT INTO object_links VALUES (2,1,'depends_on','2026-11-01T00:00:00.000Z');
INSERT INTO blockers VALUES (1,2,'checked','object-cleaned','obj_1',NULL,'satisfied','true','2026-11-01T00:00:00.000Z',1,NULL,NULL,'2026-11-01T00:00:00.000Z',NULL);
INSERT INTO quarantine_items (id, object_id, original_path, quarantine_path, method, state, created_at, moved_at, closed_at, attempt_token, area_id, capture_started_at, verified_at, destroy_started_at, restore_started_at, size_bytes) VALUES (1,1,'/w/a','/q/a','rename','purged','2026-11-01T00:00:00.000Z','2026-11-01T00:00:01.000Z','2026-11-02T00:00:00.000Z','tok-1','area-1','2026-11-01T00:00:00.500Z','2026-11-01T00:00:00.900Z','2026-11-01T00:00:01.500Z',NULL,4096);
INSERT INTO backup_refs (id, object_id, quarantine_item_id, repo_common_dir, ref_name, sha, created_at, state, closed_at, restore_started_at) VALUES (1,1,1,'/w/.git','refs/brot/backup/1/1','aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','2026-11-01T00:00:00.600Z','purged','2026-11-02T00:00:00.000Z','2026-11-01T00:00:01.200Z');
INSERT INTO backup_refs (id, object_id, quarantine_item_id, repo_common_dir, ref_name, sha, created_at, state, closed_at, restore_started_at) VALUES (2,2,NULL,'/w/.git','refs/brot/backup/2/1','bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','2026-11-01T00:00:00.700Z','held',NULL,NULL);
INSERT INTO clean_claims VALUES (2,2,'active','registered',1,'quarantine','refs/brot/backup/2/1','2026-11-01T00:00:00.700Z','2026-11-01T00:00:00.000Z');
INSERT INTO hook_events VALUES (1,1,'claude-code','SessionStart','ok','0.4.0','2026-11-01T00:00:00.000Z',NULL);
INSERT INTO action_log VALUES (1,'2026-11-01T00:00:00.000Z','register',1,1,'claude-code','agent','h','m','u','0.3.0','{"x":1.5}');
INSERT INTO action_log VALUES (2,'2026-11-01T00:00:00.000Z','doctor',NULL,NULL,NULL,'human','h','m','u','0.3.0','{}');
"#;

fn seeded(label: &str) -> (support::TempDb, SqliteStore) {
    let db = support::fresh_db(label);
    let store = SqliteStore::open(&db).unwrap();
    Connection::open(&db).unwrap().execute_batch(SEED).unwrap();
    (db, store)
}

/// `SELECT *` of every table but `meta`, as text, in key order.
fn dump_sql(db: &std::path::Path) -> Vec<(String, Vec<String>)> {
    let conn = Connection::open(db).unwrap();
    TABLES
        .iter()
        .filter(|t| **t != "meta")
        .map(|t| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT quote(t.rowid), * FROM {t} AS t ORDER BY t.rowid"
                ))
                .unwrap();
            let n = stmt.column_count();
            let rows = stmt
                .query_map([], |r| {
                    let mut cells = Vec::new();
                    for i in 1..n {
                        cells.push(format!("{:?}", r.get_ref(i)?));
                    }
                    Ok(cells.join("|"))
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            ((*t).to_owned(), rows)
        })
        .collect()
}

#[test]
fn snapshot_covers_exactly_the_schema_tables() {
    let (db, store) = seeded("snap-tables");
    let conn = Connection::open(&db).unwrap();
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
        .unwrap();
    let schema: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let snap = store::read(&store, |r| r.snapshot()).unwrap();
    assert_eq!(snap.tables.keys().cloned().collect::<Vec<_>>(), schema);
    assert_eq!(snap.schema_version, 16);
    let s = &snap.tables["sessions"][0];
    assert_eq!(s["harness_pid"], 4242);
    assert_eq!(s["instance_id"], "inst-1");
    assert_eq!(
        snap.tables["backup_refs"][0]["restore_started_at"],
        "2026-11-01T00:00:01.200Z"
    );
    assert_eq!(snap.tables["objects"][1]["check_timeout_ms"], 30000);
    assert_eq!(
        snap.tables["objects"][1]["delete_command"],
        r#"["gcloud","run","services","delete","s"]"#
    );
    assert_eq!(
        snap.tables["action_log"][0]["detail"], r#"{"x":1.5}"#,
        "JSON text stays text"
    );
}

#[test]
fn every_table_and_column_round_trips() {
    let (from_db, from) = seeded("rt-from");
    let snap = store::read(&from, |r| r.snapshot()).unwrap();
    let json = serde_json::to_vec(&snap.tables).unwrap();
    let mut tables: Tables = serde_json::from_slice(&json).unwrap();
    tables.remove("meta");
    let to_db = support::fresh_db("rt-to");
    let to = SqliteStore::open(&to_db).unwrap();
    store::write(&to, |tx| tx.import_tables(&tables)).unwrap();
    assert_eq!(dump_sql(&from_db), dump_sql(&to_db));
}

#[test]
fn import_refuses_unknown_columns_without_running_their_sql() {
    let to_db = support::fresh_db("rt-inject");
    let to = SqliteStore::open(&to_db).unwrap();
    let mut tables = Tables::new();
    let row = serde_json::json!({ "id\") VALUES (1); DROP TABLE objects; --": 1 });
    tables.insert("objects".to_owned(), vec![row.as_object().unwrap().clone()]);
    let e = store::write(&to, |tx| tx.import_tables(&tables)).unwrap_err();
    assert_eq!(
        e.code,
        ErrorCode::Usage,
        "a bad file is a usage error, like a bad header"
    );
    assert!(e.message.contains("no column"), "{}", e.message);
    assert!(store::read(&to, |r| r.objects(None)).unwrap().is_empty());
    let mut meta = Tables::new();
    meta.insert(
        "meta".to_owned(),
        vec![
            serde_json::json!({"key": "machine_id", "value": "v"})
                .as_object()
                .unwrap()
                .clone(),
        ],
    );
    assert!(
        store::write(&to, |tx| tx.import_tables(&meta)).is_err(),
        "only id_floor.* meta keys are imported"
    );
}

#[test]
fn prune_lifts_the_trigger_only_inside_its_transaction() {
    let (db, store) = seeded("prune-trigger");
    store::write(&store, |tx| tx.prune_objects(&[ObjectId(2)])).unwrap();
    let conn = Connection::open(&db).unwrap();
    let key: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [PRUNE_IN_PROGRESS],
            |r| r.get(0),
        )
        .ok();
    assert_eq!(key, None, "the key is removed after a prune");
    let delete = conn.execute("DELETE FROM action_log", []);
    assert!(
        delete.unwrap_err().to_string().contains("append-only"),
        "outside a prune the log is append-only again"
    );
    let objects: i64 = conn
        .query_row("SELECT count(*) FROM objects", [], |r| r.get(0))
        .unwrap();
    assert_eq!(objects, 1);
}

#[test]
fn a_failing_prune_leaves_no_key_and_deletes_nothing() {
    let (db, store) = seeded("prune-fail");
    let before = dump_sql(&db);
    // Object 1 still has a quarantine row the primitive deletes, so the
    // failure comes after some deletes have run inside the transaction.
    let err = store
        .write(&mut |tx| {
            tx.prune_objects(&[ObjectId(1)])?;
            Err(BrotError::new(ErrorCode::Io, "injected after the deletes"))
        })
        .unwrap_err();
    assert_eq!(err.message, "injected after the deletes");
    assert_eq!(dump_sql(&db), before);
    let conn = Connection::open(&db).unwrap();
    let keys: i64 = conn
        .query_row(
            "SELECT count(*) FROM meta WHERE key = ?1",
            [PRUNE_IN_PROGRESS],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(keys, 0);
    assert!(conn.execute("DELETE FROM action_log", []).is_err());
}

#[test]
fn prune_removes_every_row_that_refers_to_the_object() {
    let (db, store) = seeded("prune-rows");
    store::write(&store, |tx| tx.prune_objects(&[ObjectId(1)])).unwrap();
    let conn = Connection::open(&db).unwrap();
    for (table, col) in [
        ("registrations", "object_id"),
        ("notes", "object_id"),
        ("object_links", "dst"),
        ("quarantine_items", "object_id"),
        ("backup_refs", "object_id"),
        ("action_log", "object_id"),
        ("objects", "id"),
    ] {
        let n: i64 = conn
            .query_row(
                &format!("SELECT count(*) FROM {table} WHERE {col} = 1"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }
    let log: i64 = conn
        .query_row("SELECT count(*) FROM action_log", [], |r| r.get(0))
        .unwrap();
    assert_eq!(log, 1, "entries of other objects stay");
}

#[test]
fn a_pruned_id_stays_retired_after_reopening() {
    let (db, store) = seeded("floor-reopen");
    // Object 2 and blocker 1 hold the highest IDs.
    store::write(&store, |tx| tx.prune_objects(&[ObjectId(2)])).unwrap();
    drop(store);
    let store = SqliteStore::open(&db).unwrap();
    let id = store::write(&store, |tx| {
        tx.insert_object(&bitrot_sanitation_core::model::NewObject {
            type_key: "file".to_owned(),
            subtype: None,
            locator_key: "/w/new".to_owned(),
            locator_json: "{}".to_owned(),
            status: bitrot_sanitation_core::model::Status::Active,
            needs_validation: false,
            status_reason: "registered".to_owned(),
            now: "2026-11-14T00:00:00.000Z".to_owned(),
            planes: bitrot_sanitation_core::model::ObjectPlanes::ephemeral_unknown(),
        })
    })
    .unwrap();
    assert_eq!(id, ObjectId(3), "obj_2 is never assigned again");
    let blk = store::write(&store, |tx| {
        tx.insert_blocker(
            id,
            &bitrot_sanitation_core::model::NewBlocker {
                kind: bitrot_sanitation_core::model::BlockerKind::Agent,
                condition: None,
                reference: None,
                text: Some("wait".to_owned()),
            },
            None,
            "2026-11-14T00:00:00.000Z",
        )
    })
    .unwrap();
    assert_eq!(blk.0, 2, "blk_1 is never assigned again");
    let bref = store::write(&store, |tx| {
        tx.insert_backup_ref(&bitrot_sanitation_core::model::NewBackupRef {
            object_id: id,
            quarantine_item_id: None,
            repo_common_dir: "/w/.git".to_owned(),
            ref_name: "refs/brot/backup/3/1".to_owned(),
            sha: "cccccccccccccccccccccccccccccccccccccccc".to_owned(),
            now: "2026-11-14T00:00:00.000Z".to_owned(),
        })
    })
    .unwrap();
    assert_eq!(bref.0, 3, "backup_ref 2 is never assigned again");
}

#[test]
fn import_carries_the_floors_and_accepts_an_export_without_them() {
    let (_, from) = seeded("floor-from");
    store::write(&from, |tx| tx.prune_objects(&[ObjectId(2)])).unwrap();
    let mut tables = store::read(&from, |r| r.snapshot()).unwrap().tables;
    let floors: Vec<_> = tables["meta"]
        .iter()
        .filter(|m| m["key"].as_str().unwrap().starts_with("id_floor."))
        .cloned()
        .collect();
    assert!(!floors.is_empty());
    // An export that predates floors: no meta rows at all.
    let mut old = tables.clone();
    old.remove("meta");
    let plain_db = support::fresh_db("floor-old");
    let plain = SqliteStore::open(&plain_db).unwrap();
    store::write(&plain, |tx| tx.import_tables(&old)).unwrap();
    // With the floors: the pruned ID stays retired in the new database.
    tables.insert("meta".to_owned(), floors);
    let to_db = support::fresh_db("floor-to");
    let to = SqliteStore::open(&to_db).unwrap();
    store::write(&to, |tx| tx.import_tables(&tables)).unwrap();
    let floor: String = Connection::open(&to_db)
        .unwrap()
        .query_row(
            "SELECT value FROM meta WHERE key = 'id_floor.objects'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(floor, "2");
}

mod slow {
    use std::time::Duration;

    use rusqlite::{Connection, TransactionBehavior};

    const N: i64 = 3000;

    /// The review's shape: `N` cleaned objects and `N` active survivors,
    /// each with a registration, a note, and two actions; links within each
    /// half; and on every survivor an open agent blocker and a purged
    /// quarantine item. Every child table then holds rows that stay, so a
    /// foreign-key check that scans a child table makes the delete
    /// quadratic.
    fn seed(db: &std::path::Path) {
        let mut conn = Connection::open(db).unwrap();
        let tx = conn.transaction().unwrap();
        let ts = "2026-10-01T00:00:00.000Z";
        tx.execute(
            "INSERT INTO sessions (id, harness, harness_session_id, start_source, started_at) \
             VALUES (1, 'claude-code', 'bench', 'startup', ?1)",
            [ts],
        )
        .unwrap();
        for k in 1..=2 * N {
            let live = k > N;
            let status = if live { "active" } else { "cleaned" };
            tx.execute(
                "INSERT INTO objects (id, type, locator_key, locator_json, status, \
                 status_checked_at, status_reason, created_at, updated_at) \
                 VALUES (?1, 'file', ?2, '{}', ?3, ?4, 'r', ?4, ?4)",
                rusqlite::params![k, format!("/w/f{k}"), status, ts],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO registrations (object_id, session_id, source, origin, created_at) \
                 VALUES (?1, 1, 'agent', 'argv:x', ?2)",
                rusqlite::params![k, ts],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO notes (object_id, session_id, body, created_at) \
                 VALUES (?1, 1, 'n', ?2)",
                rusqlite::params![k, ts],
            )
            .unwrap();
            if k > 1 && (k - 1 > N) == live {
                tx.execute(
                    "INSERT INTO object_links (src, dst, kind, created_at) \
                     VALUES (?1, ?2, 'depends_on', ?3)",
                    rusqlite::params![k, k - 1, ts],
                )
                .unwrap();
            }
            for action in ["register", "clean-manual"] {
                tx.execute(
                    "INSERT INTO action_log (ts, action, object_id, session_id, harness, trust, \
                     hostname, machine_id, os_user, brot_version) \
                     VALUES (?1, ?2, ?3, 1, 'claude-code', 'agent', 'h', 'm', 'u', '0.3.0')",
                    rusqlite::params![ts, action, k],
                )
                .unwrap();
            }
            if live {
                tx.execute(
                    "INSERT INTO blockers (object_id, kind, text, state, created_at) \
                     VALUES (?1, 'agent', 'wait', 'open', ?2)",
                    rusqlite::params![k, ts],
                )
                .unwrap();
                tx.execute(
                    "INSERT INTO quarantine_items (object_id, original_path, quarantine_path, \
                     method, state, created_at) VALUES (?1, '/o', '/q', 'rename', 'purged', ?2)",
                    rusqlite::params![k, ts],
                )
                .unwrap();
            }
        }
        tx.commit().unwrap();
    }

    /// R1: a prune of thousands of objects finishes, and the write lock is
    /// free afterwards (no timing assertion; the linear-work test in core
    /// guards the algorithm).
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn prune_of_thousands_finishes_and_frees_the_lock() {
        let dir = super::support::temp_dir("prune-slow");
        let db = dir.join("brot.db");
        drop(bitrot_sanitation::sqlite::SqliteStore::open(&db).unwrap());
        seed(&db);
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_brot"));
        for key in super::support::SESSION_ENV {
            cmd.env_remove(key);
        }
        let started = std::time::Instant::now();
        let out = cmd
            .args([
                "db",
                "prune",
                "--cleaned-before",
                "2999-01-01",
                "--yes",
                "-o",
                "name",
            ])
            .current_dir(&dir)
            .env("BROT_DB", &db)
            .env("CLAUDE_CODE_SESSION_ID", "bench")
            .envs(super::support::config_env())
            .env_remove("BROT_CONFIG")
            .env_remove("BROT_OUTPUT")
            .output()
            .unwrap();
        eprintln!("pruned {N} objects in {:?}", started.elapsed());
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let pruned = String::from_utf8(out.stdout).unwrap().lines().count();
        assert_eq!(pruned as i64, N);
        let mut conn = Connection::open(&db).unwrap();
        conn.busy_timeout(Duration::ZERO).unwrap();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .expect("the write lock is free after the prune");
        let left: i64 = tx
            .query_row("SELECT count(*) FROM objects", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, N, "every survivor stays");
    }
}

#[test]
fn an_exhausted_id_space_fails_clearly() {
    let db = support::fresh_db("floor-max");
    let store = SqliteStore::open(&db).unwrap();
    Connection::open(&db)
        .unwrap()
        .execute(
            "INSERT INTO meta (key, value) VALUES ('id_floor.objects', '9007199254740992')",
            [],
        )
        .unwrap();
    let e = store::write(&store, |tx| {
        tx.insert_object(&bitrot_sanitation_core::model::NewObject {
            type_key: "file".to_owned(),
            subtype: None,
            locator_key: "/w/x".to_owned(),
            locator_json: "{}".to_owned(),
            status: bitrot_sanitation_core::model::Status::Active,
            needs_validation: false,
            status_reason: "registered".to_owned(),
            now: "2026-11-14T00:00:00.000Z".to_owned(),
            planes: bitrot_sanitation_core::model::ObjectPlanes::ephemeral_unknown(),
        })
    })
    .unwrap_err();
    assert!(!e.message.contains("datatype mismatch"), "{}", e.message);
    let hint = e.hint.clone().unwrap_or_default();
    assert!(
        !hint.contains("import"),
        "an export carries the floor, so re-importing cannot help: {hint}"
    );
    assert!(
        e.message.contains("objects") && e.message.contains("exhausted"),
        "{}",
        e.message
    );
}

/// Prune deletes rows of `objects`; SQLite then checks every foreign key
/// that points at `objects`, once per deleted row. Each such child column
/// must be found by an index, or the check scans the child table and prune
/// turns quadratic. This lists the columns from the schema itself, so a
/// new child column without an index fails here.
#[test]
fn every_foreign_key_into_a_pruned_table_is_indexed() {
    let db = support::fresh_db("fk-index");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    // Every table prune deletes rows from (src/dbio.rs PRUNE_SQL).
    let pruned_parents = [
        "action_log",
        "registrations",
        "notes",
        "object_links",
        "blockers",
        "backup_refs",
        "quarantine_items",
        "clean_claims",
        "objects",
    ];
    let mut checked = Vec::new();
    for table in TABLES {
        let mut stmt = conn
            .prepare("SELECT \"table\", \"from\" FROM pragma_foreign_key_list(?1)")
            .unwrap();
        let fks: Vec<(String, String)> = stmt
            .query_map([table], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for (parent, col) in fks {
            if !pruned_parents.contains(&parent.as_str()) {
                continue;
            }
            // Migration 4 is fixed by the design and indexes only
            // `clean_claims.object_id` (its primary key). `leader_id` is
            // scanned, but the table holds a row only while its object is
            // `cleaning`, and prune never takes such an object, so the scan
            // reads a handful of rows and cannot make prune quadratic.
            if (table, col.as_str()) == ("clean_claims", "leader_id") {
                checked.push(format!("{table}.{col}: scan of a claims-only table"));
                continue;
            }
            let plan: String = conn
                .prepare(&format!(
                    "EXPLAIN QUERY PLAN SELECT 1 FROM {table} WHERE {col} = 1"
                ))
                .unwrap()
                .query_map([], |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
                .join("; ");
            checked.push(format!("{table}.{col}: {plan}"));
            assert!(
                !plan.starts_with("SCAN"),
                "{table}.{col} -> {parent} is checked by a scan: {plan}"
            );
        }
    }
    assert_eq!(checked.len(), 11, "{checked:#?}");
}
