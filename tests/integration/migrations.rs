//! P02-TS03: migrations (design §4): fresh database, backup-before-step,
//! racing migrators, a newer schema, and the `sqlite_schema` snapshot.
use crate::support;

use std::process::Command;

use bitrot_sanitation::sqlite::{SqliteStore, latest_version};
use bitrot_sanitation_core::ErrorCode;
use rusqlite::Connection;

/// What migration 16 changes, taken away again: turns a fresh v16 database
/// into a v15 one (restoring `sessions` without `instance_id` and with the v13
/// harness CHECK, dropping `backup_refs.restore_started_at`, and restoring
/// `objects` with table-wide `UNIQUE(type, locator_key)`, `'ready'` in
/// `status`, and without the 7 three-plane columns/indexes).
const UNDO_V16: &str = "PRAGMA foreign_keys = OFF; \
     DROP INDEX sessions_instance_cwd; \
     CREATE TABLE sessions_v15 (\
       id INTEGER PRIMARY KEY, \
       harness TEXT NOT NULL CHECK (harness IN ('claude-code','codex','opencode','muse','antigravity','borg1','pi','deepseek-harness','other')), \
       harness_session_id TEXT NOT NULL, \
       start_cwd TEXT, \
       start_source TEXT CHECK (start_source IN ('startup','resume','clear','compact','fork','subagent','unknown')), \
       transcript_path TEXT, \
       harness_pid INTEGER, \
       harness_pid_started TEXT, \
       liveness TEXT NOT NULL DEFAULT 'active' CHECK (liveness IN ('active','ended','presumed-dead')), \
       liveness_checked_at TEXT, \
       end_reason TEXT, \
       started_at TEXT NOT NULL, \
       ended_at TEXT, \
       last_event_at TEXT, \
       last_fyi_at TEXT, \
       UNIQUE (harness, harness_session_id)\
     ) STRICT; \
     INSERT INTO sessions_v15 SELECT id, harness, harness_session_id, start_cwd, start_source, transcript_path, harness_pid, harness_pid_started, liveness, liveness_checked_at, end_reason, started_at, ended_at, last_event_at, last_fyi_at FROM sessions; \
     DROP TABLE sessions; \
     ALTER TABLE sessions_v15 RENAME TO sessions; \
     ALTER TABLE backup_refs DROP COLUMN restore_started_at; \
     DROP INDEX objects_live_locator; \
     DROP INDEX objects_locator_history; \
     DROP INDEX objects_unverified_absent; \
     DROP INDEX objects_live_status; \
     CREATE TABLE objects_v15 (\
       id INTEGER PRIMARY KEY, \
       type TEXT NOT NULL, \
       subtype TEXT, \
       locator_key TEXT NOT NULL, \
       locator_json TEXT NOT NULL, \
       status TEXT NOT NULL CHECK (status IN ('active','blocked','ready','cleaning','quarantined','cleaned','gone','keep')), \
       orphaned INTEGER NOT NULL DEFAULT 0 CHECK (orphaned IN (0,1)), \
       needs_validation INTEGER NOT NULL DEFAULT 0 CHECK (needs_validation IN (0,1)), \
       status_checked_at TEXT NOT NULL, \
       status_reason TEXT NOT NULL, \
       delete_command TEXT, \
       check_command TEXT, \
       check_timeout_ms INTEGER, \
       created_at TEXT NOT NULL, \
       updated_at TEXT NOT NULL, \
       close_verified TEXT CHECK (close_verified IN ('verified','unverified')), \
       close_rule TEXT, \
       close_prior_status TEXT CHECK (close_prior_status IN ('active','blocked','ready','cleaning','quarantined','cleaned','gone','keep')), \
       close_bypass INTEGER NOT NULL DEFAULT 0 CHECK (close_bypass IN (0,1)), \
       revision INTEGER NOT NULL DEFAULT 0 CHECK (typeof(revision) = 'integer' AND revision >= 0), \
       lifetime INTEGER NOT NULL DEFAULT 0 CHECK (typeof(lifetime) = 'integer' AND lifetime >= 0), \
       validation_reason TEXT CHECK (validation_reason IN ('hook-capture','unattributed','imported','recovered','revived')), \
       creation_sha TEXT, \
       repo_common_dir TEXT, \
       creation_proving INTEGER NOT NULL DEFAULT 0 CHECK (creation_proving IN (0,1)), \
       UNIQUE (type, locator_key)\
     ) STRICT; \
     INSERT INTO objects_v15 SELECT id, type, subtype, locator_key, locator_json, status, orphaned, needs_validation, status_checked_at, status_reason, delete_command, check_command, check_timeout_ms, created_at, updated_at, close_verified, close_rule, close_prior_status, close_bypass, revision, lifetime, validation_reason, creation_sha, repo_common_dir, creation_proving FROM objects; \
     DROP TABLE objects; \
     ALTER TABLE objects_v15 RENAME TO objects; \
     CREATE INDEX objects_status ON objects(status); \
     CREATE INDEX objects_close_unverified ON objects(status, close_verified, updated_at); \
     CREATE INDEX objects_close_bypass ON objects(close_bypass, updated_at); \
     CREATE INDEX objects_repo_common_dir ON objects(repo_common_dir); \
     PRAGMA foreign_keys = ON;";

/// What migration 15 adds, taken away again: turns a fresh v15 database into a
/// v14 one (without provenance columns and `objects_repo_common_dir`).
const UNDO_V15: &str = "DROP INDEX objects_repo_common_dir; \
     ALTER TABLE objects DROP COLUMN validation_reason; \
     ALTER TABLE objects DROP COLUMN creation_sha; \
     ALTER TABLE objects DROP COLUMN repo_common_dir; \
     ALTER TABLE objects DROP COLUMN creation_proving;";

/// What migration 14 adds, taken away again: turns a v14 database into a
/// v13 one (without `objects.revision`, `objects.lifetime`,
/// `registrations.seen_count`, `registrations.last_seen_at`,
/// `registrations.lifetime`, `hook_events.delivery_key`, and
/// `hook_events_delivery_key`).
const UNDO_V14: &str = "DROP INDEX hook_events_delivery_key; \
     ALTER TABLE hook_events DROP COLUMN delivery_key; \
     ALTER TABLE registrations DROP COLUMN lifetime; \
     ALTER TABLE registrations DROP COLUMN last_seen_at; \
     ALTER TABLE registrations DROP COLUMN seen_count; \
     ALTER TABLE objects DROP COLUMN lifetime; \
     ALTER TABLE objects DROP COLUMN revision;";

/// What migration 13 changes, taken away again: turns a v13 database into a
/// v12 one (without `'deepseek-harness'` in `sessions.harness`, keeping
/// `'borg1'` and `'pi'`).
const UNDO_V13: &str = "PRAGMA foreign_keys = OFF; \
     CREATE TABLE sessions_v12 (\
       id INTEGER PRIMARY KEY, \
       harness TEXT NOT NULL CHECK (harness IN ('claude-code','codex','opencode','muse','antigravity','borg1','pi','other')), \
       harness_session_id TEXT NOT NULL, \
       start_cwd TEXT, \
       start_source TEXT CHECK (start_source IN ('startup','resume','clear','compact','fork','subagent','unknown')), \
       transcript_path TEXT, \
       harness_pid INTEGER, \
       harness_pid_started TEXT, \
       liveness TEXT NOT NULL DEFAULT 'active' CHECK (liveness IN ('active','ended','presumed-dead')), \
       liveness_checked_at TEXT, \
       end_reason TEXT, \
       started_at TEXT NOT NULL, \
       ended_at TEXT, \
       last_event_at TEXT, \
       last_fyi_at TEXT, \
       UNIQUE (harness, harness_session_id)\
     ) STRICT; \
     INSERT INTO sessions_v12 SELECT * FROM sessions; \
     DROP TABLE sessions; \
     ALTER TABLE sessions_v12 RENAME TO sessions; \
     PRAGMA foreign_keys = ON;";

/// What migration 12 changes, taken away again: turns a v12 database into a
/// v11 one (without `'pi'` in `sessions.harness`, keeping `'borg1'`).
const UNDO_V12: &str = "PRAGMA foreign_keys = OFF; \
     CREATE TABLE sessions_v11 (\
       id INTEGER PRIMARY KEY, \
       harness TEXT NOT NULL CHECK (harness IN ('claude-code','codex','opencode','muse','antigravity','borg1','other')), \
       harness_session_id TEXT NOT NULL, \
       start_cwd TEXT, \
       start_source TEXT CHECK (start_source IN ('startup','resume','clear','compact','fork','subagent','unknown')), \
       transcript_path TEXT, \
       harness_pid INTEGER, \
       harness_pid_started TEXT, \
       liveness TEXT NOT NULL DEFAULT 'active' CHECK (liveness IN ('active','ended','presumed-dead')), \
       liveness_checked_at TEXT, \
       end_reason TEXT, \
       started_at TEXT NOT NULL, \
       ended_at TEXT, \
       last_event_at TEXT, \
       last_fyi_at TEXT, \
       UNIQUE (harness, harness_session_id)\
     ) STRICT; \
     INSERT INTO sessions_v11 SELECT * FROM sessions; \
     DROP TABLE sessions; \
     ALTER TABLE sessions_v11 RENAME TO sessions; \
     PRAGMA foreign_keys = ON;";

/// What migration 11 changes, taken away again: turns a v11 database into a
/// v10 one (without `'borg1'` in `sessions.harness`).
const UNDO_V11: &str = "PRAGMA foreign_keys = OFF; \
     CREATE TABLE sessions_v10 (\
       id INTEGER PRIMARY KEY, \
       harness TEXT NOT NULL CHECK (harness IN ('claude-code','codex','opencode','muse','antigravity','other')), \
       harness_session_id TEXT NOT NULL, \
       start_cwd TEXT, \
       start_source TEXT CHECK (start_source IN ('startup','resume','clear','compact','fork','subagent','unknown')), \
       transcript_path TEXT, \
       harness_pid INTEGER, \
       harness_pid_started TEXT, \
       liveness TEXT NOT NULL DEFAULT 'active' CHECK (liveness IN ('active','ended','presumed-dead')), \
       liveness_checked_at TEXT, \
       end_reason TEXT, \
       started_at TEXT NOT NULL, \
       ended_at TEXT, \
       last_event_at TEXT, \
       last_fyi_at TEXT, \
       UNIQUE (harness, harness_session_id)\
     ) STRICT; \
     INSERT INTO sessions_v10 SELECT * FROM sessions; \
     DROP TABLE sessions; \
     ALTER TABLE sessions_v10 RENAME TO sessions; \
     PRAGMA foreign_keys = ON;";

/// What migration 10 adds, taken away again: turns a v10 database into a v9
/// one (without `objects.close_*` columns/indexes and without the widened
/// `action_log.action` CHECK constraint).
const UNDO_V10: &str = "PRAGMA foreign_keys = OFF; \
     DROP INDEX objects_close_unverified; \
     DROP INDEX objects_close_bypass; \
     ALTER TABLE objects DROP COLUMN close_verified; \
     ALTER TABLE objects DROP COLUMN close_rule; \
     ALTER TABLE objects DROP COLUMN close_prior_status; \
     ALTER TABLE objects DROP COLUMN close_bypass; \
     CREATE TABLE action_log_v9 (\
       id INTEGER PRIMARY KEY, \
       ts TEXT NOT NULL, \
       action TEXT NOT NULL CHECK (action IN (\
         'register','update','link','note','blocker-add','blocker-resolve','blocker-evaluate',\
         'validate','clean','clean-manual','restore','purge','adopt','override',\
         'check-run','doctor','doctor-fix','import','prune')), \
       object_id INTEGER REFERENCES objects(id), \
       session_id INTEGER REFERENCES sessions(id), \
       harness TEXT, \
       trust TEXT NOT NULL, \
       hostname TEXT NOT NULL, \
       machine_id TEXT NOT NULL, \
       os_user TEXT NOT NULL, \
       brot_version TEXT NOT NULL, \
       detail TEXT NOT NULL DEFAULT '{}'\
     ) STRICT; \
     INSERT INTO action_log_v9 SELECT * FROM action_log; \
     DROP TABLE action_log; \
     ALTER TABLE action_log_v9 RENAME TO action_log; \
     CREATE TRIGGER action_log_no_update BEFORE UPDATE ON action_log \
       BEGIN SELECT RAISE(ABORT, 'action_log is append-only'); END; \
     CREATE TRIGGER action_log_no_delete BEFORE DELETE ON action_log \
       WHEN (SELECT value FROM meta WHERE key = 'prune_in_progress') IS NULL \
       BEGIN SELECT RAISE(ABORT, 'action_log is append-only'); END; \
     CREATE TRIGGER action_log_no_replace BEFORE INSERT ON action_log \
       WHEN NEW.id > 0 AND EXISTS (SELECT 1 FROM action_log WHERE id = NEW.id) \
       BEGIN SELECT RAISE(ABORT, 'action_log is append-only'); END; \
     CREATE INDEX action_log_session_object ON action_log(session_id, object_id); \
     CREATE INDEX action_log_object_ts ON action_log(object_id, ts); \
     CREATE INDEX action_log_action_id ON action_log(action, id); \
     PRAGMA foreign_keys = ON;";

/// What migration 9 adds, taken away again: turns a v9 database into a v8
/// one (without `quarantine_items.size_bytes` and `quarantine_items_state_moved`).
const UNDO_V9: &str =
    "DROP INDEX quarantine_items_state_moved; ALTER TABLE quarantine_items DROP COLUMN size_bytes;";

/// What migration 8 adds, taken away again: turns a v8 database into a v7
/// one (without `backup_refs` and its indexes).
const UNDO_V8: &str = "DROP TABLE backup_refs;";
/// What migration 7 changes, taken away again: turns a fresh database into a
/// v6 one (without `'archive'`, `'backup-ref'`, `'close'` in `clean_claims.mode`).
const UNDO_V7: &str = "PRAGMA foreign_keys = OFF; \
     CREATE TABLE clean_claims_v6 (\
       object_id INTEGER PRIMARY KEY REFERENCES objects(id), \
       leader_id INTEGER NOT NULL REFERENCES objects(id), \
       prior_status TEXT NOT NULL CHECK (prior_status IN ('active','ready','gone')), \
       prior_reason TEXT NOT NULL, \
       session_id INTEGER REFERENCES sessions(id), \
       mode TEXT CHECK (mode IN ('quarantine','trash','hard')), \
       backup_ref TEXT, \
       effect_started_at TEXT, \
       created_at TEXT NOT NULL\
     ) STRICT; \
     INSERT INTO clean_claims_v6 SELECT * FROM clean_claims; \
     DROP TABLE clean_claims; \
     ALTER TABLE clean_claims_v6 RENAME TO clean_claims; \
     PRAGMA foreign_keys = ON;";

/// What migration 6 changes, taken away again: turns a fresh database into a
/// v5 one (without `'antigravity'` in `sessions.harness`).
const UNDO_V6: &str = "PRAGMA foreign_keys = OFF; \
     CREATE TABLE sessions_v5 (\
       id INTEGER PRIMARY KEY, \
       harness TEXT NOT NULL CHECK (harness IN ('claude-code','codex','opencode','muse','other')), \
       harness_session_id TEXT NOT NULL, \
       start_cwd TEXT, \
       start_source TEXT CHECK (start_source IN ('startup','resume','clear','compact','fork','subagent','unknown')), \
       transcript_path TEXT, \
       harness_pid INTEGER, \
       harness_pid_started TEXT, \
       liveness TEXT NOT NULL DEFAULT 'active' CHECK (liveness IN ('active','ended','presumed-dead')), \
       liveness_checked_at TEXT, \
       end_reason TEXT, \
       started_at TEXT NOT NULL, \
       ended_at TEXT, \
       last_event_at TEXT, \
       last_fyi_at TEXT, \
       UNIQUE (harness, harness_session_id)\
     ) STRICT; \
     INSERT INTO sessions_v5 SELECT * FROM sessions; \
     DROP TABLE sessions; \
     ALTER TABLE sessions_v5 RENAME TO sessions; \
     PRAGMA foreign_keys = ON;";

/// What migration 5 adds, taken away again: turns a v5 database into a
/// v4 one (design §3.2 "Migration 5").
const UNDO_V5: &str = "DROP INDEX action_log_action_id;";

/// What migration 4 adds, taken away again: turns a fresh database into a
/// v3 one (design §3.2 "Migration 4").
const UNDO_V4: &str = "DROP INDEX quarantine_items_one_live; DROP TABLE clean_claims; \
     ALTER TABLE quarantine_items DROP COLUMN attempt_token; \
     ALTER TABLE quarantine_items DROP COLUMN area_id; \
     ALTER TABLE quarantine_items DROP COLUMN capture_started_at; \
     ALTER TABLE quarantine_items DROP COLUMN verified_at; \
     ALTER TABLE quarantine_items DROP COLUMN destroy_started_at; \
     ALTER TABLE quarantine_items DROP COLUMN restore_started_at;";

fn user_version(db: &std::path::Path) -> i64 {
    Connection::open(db)
        .expect("open database")
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .expect("read user_version")
}

#[test]
fn fresh_database_reaches_latest_with_a_backup_taken_first() {
    let db = support::fresh_db("fresh");
    drop(SqliteStore::open(&db).unwrap());
    assert_eq!(user_version(&db), i64::try_from(latest_version()).unwrap());

    let backups = support::files_in(&db.parent().unwrap().join("backups"));
    assert_eq!(backups.len(), 1, "{backups:?}");
    let name = backups[0].file_name().unwrap().to_str().unwrap();
    assert!(
        name.starts_with("brot-v0-") && name.ends_with(&format!("-{}.db", std::process::id())),
        "{name}"
    );
    assert_eq!(
        user_version(&backups[0]),
        0,
        "the backup is the pre-migration database"
    );

    drop(SqliteStore::open(&db).unwrap());
    let again = support::files_in(&db.parent().unwrap().join("backups"));
    assert_eq!(
        again.len(),
        1,
        "an up-to-date database is not backed up again"
    );
}

/// A v1 database (as released in 0.2.0) gains migration 2's
/// `action_log_no_replace` trigger, with a v1 backup taken first.
#[test]
fn a_v1_database_upgrades_to_latest() {
    let db = support::fresh_db("v1");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(UNDO_V14).unwrap();
    conn.execute_batch(UNDO_V13).unwrap();
    conn.execute_batch(UNDO_V12).unwrap();
    conn.execute_batch(UNDO_V11).unwrap();
    conn.execute_batch(UNDO_V10).unwrap();
    conn.execute_batch(UNDO_V9).unwrap();
    conn.execute_batch(UNDO_V8).unwrap();
    conn.execute_batch(UNDO_V7).unwrap();
    conn.execute_batch(UNDO_V6).unwrap();
    conn.execute_batch(UNDO_V5).unwrap();
    conn.execute_batch(UNDO_V4).unwrap();
    conn.execute_batch(
        "DROP TRIGGER action_log_no_replace; DROP INDEX notes_object_id; \
         DROP INDEX object_links_dst; DROP INDEX quarantine_items_object_id; \
         PRAGMA user_version = 1;",
    )
    .unwrap();
    drop(conn);

    drop(SqliteStore::open(&db).unwrap());
    assert_eq!(user_version(&db), i64::try_from(latest_version()).unwrap());
    let has_trigger: i64 = Connection::open(&db)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'trigger' \
             AND name = 'action_log_no_replace'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(has_trigger, 1);
    let backups = support::files_in(&db.parent().unwrap().join("backups"));
    assert!(
        backups.iter().any(|b| b
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("brot-v1-")),
        "{backups:?}"
    );
}

/// A v2 database (as released before 0.3.0) gains migration 3's foreign-key
/// indexes, with a v2 backup taken first.
#[test]
fn a_v2_database_upgrades_to_v3_with_a_backup() {
    let db = support::fresh_db("v2");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(UNDO_V14).unwrap();
    conn.execute_batch(UNDO_V13).unwrap();
    conn.execute_batch(UNDO_V12).unwrap();
    conn.execute_batch(UNDO_V11).unwrap();
    conn.execute_batch(UNDO_V10).unwrap();
    conn.execute_batch(UNDO_V9).unwrap();
    conn.execute_batch(UNDO_V8).unwrap();
    conn.execute_batch(UNDO_V7).unwrap();
    conn.execute_batch(UNDO_V6).unwrap();
    conn.execute_batch(UNDO_V5).unwrap();
    conn.execute_batch(UNDO_V4).unwrap();
    conn.execute_batch(
        "DROP INDEX IF EXISTS notes_object_id; DROP INDEX IF EXISTS object_links_dst; \
         DROP INDEX IF EXISTS quarantine_items_object_id; PRAGMA user_version = 2;",
    )
    .unwrap();
    drop(conn);

    drop(SqliteStore::open(&db).unwrap());
    assert_eq!(user_version(&db), i64::try_from(latest_version()).unwrap());
    let indexes: Vec<String> = {
        let conn = Connection::open(&db).unwrap();
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_schema WHERE type = 'index' AND sql IS NOT NULL ORDER BY name")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    for name in [
        "notes_object_id",
        "object_links_dst",
        "quarantine_items_object_id",
    ] {
        assert!(
            indexes.iter().any(|i| i == name),
            "{name} missing from {indexes:?}"
        );
    }
    let backups = support::files_in(&db.parent().unwrap().join("backups"));
    assert!(
        backups.iter().any(|b| b
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("brot-v2-")),
        "{backups:?}"
    );
}

#[test]
fn a_newer_schema_is_refused_with_brot501() {
    let db = support::fresh_db("too-new");
    drop(SqliteStore::open(&db).unwrap());
    Connection::open(&db)
        .unwrap()
        .pragma_update(None, "user_version", 99)
        .unwrap();
    let err = SqliteStore::open(&db).unwrap_err();
    assert_eq!(err.code, ErrorCode::SchemaTooNew);
    assert!(err.message.contains("v99"), "{}", err.message);

    let out = Command::new(env!("CARGO_BIN_EXE_brot"))
        .args(["object", "list", "--json"])
        .env("BROT_DB", &db)
        .envs(support::config_env())
        .env_remove("BROT_CONFIG")
        .current_dir(support::isolated_cwd())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(5));
    let envelope: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    assert_eq!(envelope["error"]["code"], "BROT501");
    assert!(out.stdout.is_empty());
    assert_eq!(user_version(&db), 99, "downgrades are never attempted");
}

#[test]
fn racing_migrators_write_one_backup_and_both_succeed() {
    for round in 0..5 {
        let db = support::fresh_db("race");
        let go = db.with_file_name("go");
        let spawn = || {
            Command::new("/bin/sh")
                .args([
                    "-c",
                    "while [ ! -e \"$GO\" ]; do :; done; exec \"$BROT\" object list --all",
                ])
                .env("GO", &go)
                .env("BROT", env!("CARGO_BIN_EXE_brot"))
                .env("BROT_DB", &db)
                .envs(support::config_env())
                .env_remove("BROT_CONFIG")
                .current_dir(support::isolated_cwd())
                .output()
        };
        let (a, b) = std::thread::scope(|s| {
            let a = s.spawn(spawn);
            let b = s.spawn(spawn);
            std::thread::sleep(std::time::Duration::from_millis(50));
            std::fs::write(&go, "").unwrap();
            (a.join().unwrap().unwrap(), b.join().unwrap().unwrap())
        });
        for out in [&a, &b] {
            assert!(
                out.status.success(),
                "round {round}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let backups = support::files_in(&db.parent().unwrap().join("backups"));
        assert_eq!(backups.len(), 1, "round {round}: {backups:?}");
        assert_eq!(user_version(&db), i64::try_from(latest_version()).unwrap());
    }
}

/// P05-TS24: a v3 database (as released in 0.4.x) gains migration 4: the
/// `clean_claims` table, the six `quarantine_items` columns and the
/// one-live index, with a v3 backup taken first; its rows are kept.
#[test]
fn a_v3_database_upgrades_to_v4_with_a_backup() {
    let db = support::fresh_db("v3");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(UNDO_V14).unwrap();
    conn.execute_batch(UNDO_V13).unwrap();
    conn.execute_batch(UNDO_V12).unwrap();
    conn.execute_batch(UNDO_V11).unwrap();
    conn.execute_batch(UNDO_V10).unwrap();
    conn.execute_batch(UNDO_V9).unwrap();
    conn.execute_batch(UNDO_V8).unwrap();
    conn.execute_batch(UNDO_V7).unwrap();
    conn.execute_batch(UNDO_V6).unwrap();
    conn.execute_batch(UNDO_V5).unwrap();
    conn.execute_batch(UNDO_V4).unwrap();
    conn.execute_batch(
        "INSERT INTO objects VALUES (1,'file',NULL,'file:/w/a','{\"path\":\"/w/a\"}','cleaned',\
         0,0,'2026-11-01T00:00:00.000Z','marked cleaned',NULL,NULL,NULL,\
         '2026-11-01T00:00:00.000Z','2026-11-01T00:00:00.000Z'); \
         INSERT INTO quarantine_items VALUES (1,1,'/w/a','/q/a','rename','purged',\
         '2026-11-01T00:00:00.000Z','2026-11-01T00:00:01.000Z','2026-11-02T00:00:00.000Z'); \
         PRAGMA user_version = 3;",
    )
    .unwrap();
    drop(conn);

    drop(SqliteStore::open(&db).unwrap());
    assert_eq!(user_version(&db), i64::try_from(latest_version()).unwrap());
    let conn = Connection::open(&db).unwrap();
    let columns = |table: &str| -> Vec<String> {
        let mut stmt = conn
            .prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")
            .unwrap();
        stmt.query_map([table], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(
        columns("clean_claims"),
        [
            "object_id",
            "leader_id",
            "prior_status",
            "prior_reason",
            "session_id",
            "mode",
            "backup_ref",
            "effect_started_at",
            "created_at",
        ]
    );
    assert_eq!(
        columns("quarantine_items")[9..15],
        [
            "attempt_token",
            "area_id",
            "capture_started_at",
            "verified_at",
            "destroy_started_at",
            "restore_started_at",
        ]
    );
    let index: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'index' \
             AND name = 'quarantine_items_one_live'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(index, 1);
    let kept: (String, Option<String>) = conn
        .query_row(
            "SELECT state, attempt_token FROM quarantine_items WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(kept, ("purged".to_owned(), None));
    let backups = support::files_in(&db.parent().unwrap().join("backups"));
    assert!(
        backups.iter().any(|b| b
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("brot-v3-")),
        "{backups:?}"
    );
}

/// The plan of the query `newest_action` runs (src/sqlite.rs), joined.
fn newest_action_plan(conn: &Connection) -> String {
    conn.prepare(
        "EXPLAIN QUERY PLAN SELECT * FROM action_log \
         WHERE action = 'import' ORDER BY id DESC LIMIT 1",
    )
    .expect("prepare the plan")
    .query_map([], |r| r.get::<_, String>(3))
    .expect("run the plan")
    .collect::<Result<Vec<_>, _>>()
    .expect("read the plan")
    .join("; ")
}

/// P09 review m1: a v4 database (as released in 0.6.0) gains migration 5,
/// the `action_log_action_id` index, with a v4 backup taken first; the
/// newest action of a kind is then a seek, not a scan of the action log.
#[test]
fn a_v4_database_upgrades_to_v5_with_a_backup() {
    let db = support::fresh_db("v4");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(UNDO_V14).unwrap();
    conn.execute_batch(UNDO_V13).unwrap();
    conn.execute_batch(UNDO_V12).unwrap();
    conn.execute_batch(UNDO_V11).unwrap();
    conn.execute_batch(UNDO_V10).unwrap();
    conn.execute_batch(UNDO_V9).unwrap();
    conn.execute_batch(UNDO_V8).unwrap();
    conn.execute_batch(UNDO_V7).unwrap();
    conn.execute_batch(UNDO_V6).unwrap();
    conn.execute_batch(UNDO_V5).unwrap();
    conn.execute_batch("PRAGMA user_version = 4;").unwrap();
    assert_eq!(newest_action_plan(&conn), "SCAN action_log");
    drop(conn);

    drop(SqliteStore::open(&db).unwrap());
    assert_eq!(user_version(&db), i64::try_from(latest_version()).unwrap());
    let conn = Connection::open(&db).unwrap();
    assert_eq!(
        newest_action_plan(&conn),
        "SEARCH action_log USING INDEX action_log_action_id (action=?)"
    );
    let backups = support::files_in(&db.parent().unwrap().join("backups"));
    assert!(
        backups.iter().any(|b| b
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("brot-v4-")),
        "{backups:?}"
    );
}

/// Migration 6: a v5 database rebuilds `sessions` to allow `antigravity` while
/// preserving every referencing table and foreign-key enforcement, with a v5
/// backup taken first.
#[test]
fn a_v5_database_upgrades_to_v6_preserving_foreign_keys_and_allowing_antigravity() {
    use bitrot_sanitation_core::model::{Harness, StartSource};
    use bitrot_sanitation_core::store::{self, Store};

    let db = support::fresh_db("v5");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(UNDO_V14).unwrap();
    conn.execute_batch(UNDO_V13).unwrap();
    conn.execute_batch(UNDO_V12).unwrap();
    conn.execute_batch(UNDO_V11).unwrap();
    conn.execute_batch(UNDO_V10).unwrap();
    conn.execute_batch(UNDO_V9).unwrap();
    conn.execute_batch(UNDO_V8).unwrap();
    conn.execute_batch(UNDO_V7).unwrap();
    conn.execute_batch(UNDO_V6).unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         INSERT INTO sessions (id, harness, harness_session_id, start_source, started_at)
           VALUES (1, 'claude-code', 's1', 'startup', '2026-11-01T00:00:00.000Z'),
                  (2, 'codex', 's2', 'startup', '2026-11-01T00:01:00.000Z');
         INSERT INTO session_links VALUES (2, 1, 'continues', 'human', 'manual', '2026-11-01T00:02:00.000Z');
         INSERT INTO objects VALUES (1,'file',NULL,'file:/w/a','{\"path\":\"/w/a\"}','active',
           0,0,'2026-11-01T00:00:00.000Z','registered',NULL,NULL,NULL,
           '2026-11-01T00:00:00.000Z','2026-11-01T00:00:00.000Z');
         INSERT INTO registrations VALUES (1, 1, 1, 'agent', 'argv:brot', '2026-11-01T00:00:00.000Z');
         INSERT INTO notes VALUES (1, 1, 1, 'keep', '2026-11-01T00:00:00.000Z');
         INSERT INTO blockers (id, object_id, kind, text, created_by_session, created_at)
           VALUES (1, 1, 'agent', 'wait', 1, '2026-11-01T00:00:00.000Z');
         INSERT INTO hook_events VALUES (1, 1, 'claude-code', 'session-start', 'ok', NULL, '2026-11-01T00:00:00.000Z');
         INSERT INTO action_log (ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version)
           VALUES ('2026-11-01T00:00:00.000Z', 'register', 1, 1, 'claude-code', 'agent', 'h',
                   (SELECT value FROM meta WHERE key = 'machine_id'), 'u', '0.8.0');
         INSERT INTO clean_claims (object_id, leader_id, prior_status, prior_reason, session_id, created_at)
           VALUES (1, 1, 'active', 'r', 1, '2026-11-01T00:00:00.000Z');
         PRAGMA user_version = 5;",
    )
    .unwrap();
    // Before migration 6, 'antigravity' is rejected by the CHECK constraint.
    assert!(
        conn.execute(
            "INSERT INTO sessions (harness, harness_session_id, started_at) VALUES ('antigravity', 'a1', 't')",
            [],
        )
        .is_err()
    );
    drop(conn);

    let store = SqliteStore::open(&db).unwrap();
    assert_eq!(user_version(&db), i64::try_from(latest_version()).unwrap());
    // After migration 6, inserting an Antigravity session through the store works.
    let agy_id = store::write(&store as &dyn Store, |tx| {
        tx.insert_session(
            &Harness::Antigravity.slug(),
            "ec33ebf9-0cba-4100-8142-c61503f6c587",
            StartSource::Startup,
            "2026-11-02T00:00:00.000Z",
        )
    })
    .unwrap();
    let sessions = store::read(&store as &dyn Store, |r| r.sessions()).unwrap();
    assert_eq!(sessions.len(), 3);
    assert!(
        sessions
            .iter()
            .any(|s| s.id == agy_id && s.harness == Harness::Antigravity)
    );
    // Foreign keys must stay enabled on the migrated store connection.
    let bad_fk = store::write(&store as &dyn Store, |tx| {
        tx.insert_session_link(
            &bitrot_sanitation_core::model::SessionLinkRow {
                src: agy_id,
                dst: bitrot_sanitation_core::model::SessionId(9999),
                kind: "continues".to_owned(),
                link_source: "human".to_owned(),
                rule: "manual".to_owned(),
            },
            "2026-11-02T00:00:00.000Z",
        )
    });
    assert!(
        bad_fk.is_err(),
        "PRAGMA foreign_keys must remain ON after migration 6"
    );
    drop(store);

    let conn = Connection::open(&db).unwrap();
    let fk_errors: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(fk_errors, 0);
    for table in [
        "session_links",
        "registrations",
        "notes",
        "blockers",
        "hook_events",
        "action_log",
        "clean_claims",
    ] {
        let n: i64 = conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "{table} row preserved");
    }
    let backups = support::files_in(&db.parent().unwrap().join("backups"));
    assert!(
        backups.iter().any(|b| b
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("brot-v5-")),
        "{backups:?}"
    );
}

/// Migration 7 (P23): a v6 database rebuilds `clean_claims` to allow
/// `'archive'`, `'backup-ref'`, and `'close'` in `clean_claims.mode`, while
/// preserving existing claim rows and foreign-key enforcement, with a v6
/// backup taken first.
#[test]
fn a_v6_database_upgrades_to_v7_allowing_soft_delete_modes() {
    use bitrot_sanitation_core::config::DeleteMode;
    use bitrot_sanitation_core::model::{ClaimRow, ObjectId, Status};
    use bitrot_sanitation_core::store::{self, Store};

    let db = support::fresh_db("v6");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(UNDO_V14).unwrap();
    conn.execute_batch(UNDO_V13).unwrap();
    conn.execute_batch(UNDO_V12).unwrap();
    conn.execute_batch(UNDO_V11).unwrap();
    conn.execute_batch(UNDO_V10).unwrap();
    conn.execute_batch(UNDO_V9).unwrap();
    conn.execute_batch(UNDO_V8).unwrap();
    conn.execute_batch(UNDO_V7).unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         INSERT INTO objects VALUES (1,'file',NULL,'file:/w/a','{\"path\":\"/w/a\"}','cleaning',
           0,0,'2026-11-01T00:00:00.000Z','cleaning',NULL,NULL,NULL,
           '2026-11-01T00:00:00.000Z','2026-11-01T00:00:00.000Z');
         INSERT INTO objects VALUES (2,'worktree',NULL,'wt:/w/wt','{\"path\":\"/w/wt\"}','active',
           0,0,'2026-11-01T00:00:00.000Z','registered',NULL,NULL,NULL,
           '2026-11-01T00:00:00.000Z','2026-11-01T00:00:00.000Z');
         INSERT INTO clean_claims (object_id, leader_id, prior_status, prior_reason, mode, created_at)
           VALUES (1, 1, 'active', 'r', 'quarantine', '2026-11-01T00:00:00.000Z');
         PRAGMA user_version = 6;",
    )
    .unwrap();
    // Before migration 7, 'archive', 'backup-ref', and 'close' are rejected.
    for mode in ["archive", "backup-ref", "close"] {
        assert!(
            conn.execute(
                "INSERT INTO clean_claims (object_id, leader_id, prior_status, prior_reason, mode, created_at) \
                 VALUES (2, 2, 'active', 'r', ?1, '2026-11-01T00:00:00.000Z')",
                [mode],
            )
            .is_err(),
            "v6 must reject mode {mode}"
        );
    }
    drop(conn);

    let store = SqliteStore::open(&db).unwrap();
    assert_eq!(user_version(&db), i64::try_from(latest_version()).unwrap());
    let preserved = store::read(&store as &dyn Store, |r| r.claim(ObjectId(1)))
        .unwrap()
        .expect("v6 claim preserved");
    assert_eq!(preserved.mode, Some(DeleteMode::Quarantine));

    for mode in [
        DeleteMode::Archive,
        DeleteMode::BackupRef,
        DeleteMode::Close,
    ] {
        store::write(&store as &dyn Store, |tx| {
            tx.insert_claim(&ClaimRow {
                object_id: ObjectId(2),
                leader_id: ObjectId(2),
                prior_status: Status::Active,
                prior_reason: "r".to_owned(),
                session_id: None,
                mode: Some(mode),
                backup_ref: None,
                effect_started_at: None,
                created_at: "2026-11-02T00:00:00.000Z".to_owned(),
            })
        })
        .unwrap();
        let got = store::read(&store as &dyn Store, |r| r.claim(ObjectId(2)))
            .unwrap()
            .unwrap();
        assert_eq!(got.mode, Some(mode));
        store::write(&store as &dyn Store, |tx| tx.delete_claims(ObjectId(2))).unwrap();
    }
    drop(store);

    let backups = support::files_in(&db.parent().unwrap().join("backups"));
    assert!(
        backups.iter().any(|b| b
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("brot-v6-")),
        "{backups:?}"
    );
}

/// Migration 8 (P28): a v7 database gains the `backup_refs` table and its
/// indexes while preserving existing rows and foreign-key enforcement, with
/// a v7 backup taken first.
#[test]
fn a_v7_database_upgrades_to_v8_adding_backup_refs() {
    let db = support::fresh_db("v7");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(UNDO_V14).unwrap();
    conn.execute_batch(UNDO_V13).unwrap();
    conn.execute_batch(UNDO_V12).unwrap();
    conn.execute_batch(UNDO_V11).unwrap();
    conn.execute_batch(UNDO_V10).unwrap();
    conn.execute_batch(UNDO_V9).unwrap();
    conn.execute_batch(
        "DROP TABLE IF EXISTS backup_refs;
         INSERT INTO objects VALUES (1,'branch',NULL,'branch:/r/.git#refs/heads/t','{\"repo\":\"/r/.git\",\"ref\":\"refs/heads/t\"}','cleaned',
           0,0,'2026-11-01T00:00:00.000Z','cleaned by brot',NULL,NULL,NULL,
           '2026-11-01T00:00:00.000Z','2026-11-01T00:00:00.000Z');
         PRAGMA user_version = 7;",
    )
    .unwrap();
    drop(conn);

    drop(SqliteStore::open(&db).unwrap());
    assert_eq!(user_version(&db), i64::try_from(latest_version()).unwrap());
    let conn = Connection::open(&db).unwrap();
    let columns: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT name FROM pragma_table_info('backup_refs') ORDER BY cid")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(
        columns,
        [
            "id",
            "object_id",
            "quarantine_item_id",
            "repo_common_dir",
            "ref_name",
            "sha",
            "created_at",
            "state",
            "closed_at",
            "restore_started_at",
        ]
    );
    // CHECK constraint enforces state IN ('held','restored','purged').
    conn.execute(
        "INSERT INTO backup_refs (object_id, quarantine_item_id, repo_common_dir, ref_name, sha, created_at) \
         VALUES (1, NULL, '/r/.git', 'refs/brot/backup/1/1', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', '2026-12-17T00:00:00.000Z')",
        [],
    )
    .unwrap();
    let bad_state = conn
        .execute(
            "INSERT INTO backup_refs (object_id, quarantine_item_id, repo_common_dir, ref_name, sha, created_at, state) \
             VALUES (1, NULL, '/r/.git', 'refs/brot/backup/1/2', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', '2026-12-17T00:00:00.000Z', 'unknown')",
            [],
        )
        .unwrap_err()
        .to_string();
    assert!(bad_state.contains("CHECK"), "{bad_state}");
    let backups = support::files_in(&db.parent().unwrap().join("backups"));
    assert!(
        backups.iter().any(|b| b
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("brot-v7-")),
        "{backups:?}"
    );
}

/// P29-TS02: Migration 9 adds nullable `size_bytes INTEGER` on
/// `quarantine_items` and index `quarantine_items_state_moved(state, moved_at)`,
/// preserving existing v8 rows with `size_bytes IS NULL` and taking a v8
/// backup first.
#[test]
fn a_v8_database_upgrades_to_v9_adding_size_bytes() {
    let db = support::fresh_db("v8");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(UNDO_V14).unwrap();
    conn.execute_batch(UNDO_V13).unwrap();
    conn.execute_batch(UNDO_V12).unwrap();
    conn.execute_batch(UNDO_V11).unwrap();
    conn.execute_batch(UNDO_V10).unwrap();
    conn.execute_batch(UNDO_V9).unwrap();
    conn.execute_batch(
        "INSERT INTO objects VALUES (1,'file',NULL,'file:/w/a','{\"path\":\"/w/a\"}','quarantined',
           0,0,'2026-11-01T00:00:00.000Z','quarantined by brot',NULL,NULL,NULL,
           '2026-11-01T00:00:00.000Z','2026-11-01T00:00:00.000Z');
         INSERT INTO quarantine_items (
           id, object_id, original_path, quarantine_path, method, state, created_at, moved_at,
           attempt_token, area_id, capture_started_at, verified_at
         ) VALUES (
           1, 1, '/w/a', '/q/a', 'rename', 'held', '2026-11-01T00:00:00.000Z',
           '2026-11-01T00:00:01.000Z', 'tok-1', 'area-1', '2026-11-01T00:00:00.100Z',
           '2026-11-01T00:00:00.500Z'
         );
         PRAGMA user_version = 8;",
    )
    .unwrap();
    drop(conn);

    drop(SqliteStore::open(&db).unwrap());
    assert_eq!(user_version(&db), i64::try_from(latest_version()).unwrap());
    assert_eq!(latest_version(), 16);
    let conn = Connection::open(&db).unwrap();
    let columns: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT name FROM pragma_table_info('quarantine_items') ORDER BY cid")
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(columns.last().map(String::as_str), Some("size_bytes"));
    let legacy_size: Option<i64> = conn
        .query_row(
            "SELECT size_bytes FROM quarantine_items WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(legacy_size, None, "legacy v8 row stays NULL");
    let has_index: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'index' \
             AND name = 'quarantine_items_state_moved'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(has_index, 1);
    let plan: String = conn
        .prepare("EXPLAIN QUERY PLAN SELECT COUNT(*) FROM quarantine_items WHERE state = 'held'")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
        .join("; ");
    assert!(
        plan.contains("quarantine_items_state_moved"),
        "expected index scan, got: {plan}"
    );
    let backups = support::files_in(&db.parent().unwrap().join("backups"));
    assert!(
        backups.iter().any(|b| b
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("brot-v8-")),
        "{backups:?}"
    );
}

/// Migration 10: a v9 database gains `objects.close_*` columns/indexes and the
/// widened `action_log.action` CHECK constraint (`clean-hook`, `reconcile`,
/// `reconcile-verify`, `reconcile-reopen`), preserving existing v9 rows and
/// append-only triggers with a v9 backup taken first.
#[test]
fn a_v9_database_upgrades_to_v10_adding_auto_close_metadata() {
    let db = support::fresh_db("v9");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(UNDO_V14).unwrap();
    conn.execute_batch(UNDO_V13).unwrap();
    conn.execute_batch(UNDO_V12).unwrap();
    conn.execute_batch(UNDO_V11).unwrap();
    conn.execute_batch(UNDO_V10).unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         INSERT INTO objects VALUES (1,'file',NULL,'file:/w/a','{\"path\":\"/w/a\"}','active',
           0,0,'2026-11-01T00:00:00.000Z','registered',NULL,NULL,NULL,
           '2026-11-01T00:00:00.000Z','2026-11-01T00:00:00.000Z');
         INSERT INTO action_log (ts, action, object_id, trust, hostname, machine_id, os_user, brot_version)
           VALUES ('2026-11-01T00:00:00.000Z', 'register', 1, 'agent', 'h',
                   (SELECT value FROM meta WHERE key = 'machine_id'), 'u', '0.10.0');
         PRAGMA user_version = 9;",
    )
    .unwrap();
    // Before migration 10, `clean-hook` is rejected by action_log CHECK.
    assert!(
        conn.execute(
            "INSERT INTO action_log (ts, action, object_id, trust, hostname, machine_id, os_user, brot_version) \
             VALUES ('2026-11-01T00:00:01.000Z', 'clean-hook', 1, 'hook', 'h', \
                     (SELECT value FROM meta WHERE key = 'machine_id'), 'u', '0.10.0')",
            [],
        )
        .is_err()
    );
    drop(conn);

    drop(SqliteStore::open(&db).unwrap());
    assert_eq!(user_version(&db), i64::try_from(latest_version()).unwrap());
    let conn = Connection::open(&db).unwrap();
    // Legacy v9 object row defaults to NULL close metadata and close_bypass = 0.
    let legacy: (Option<String>, Option<String>, Option<String>, i64) = conn
        .query_row(
            "SELECT close_verified, close_rule, close_prior_status, close_bypass FROM objects WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(legacy, (None, None, None, 0));
    // All four new action_log actions succeed and append-only triggers remain active.
    for action in [
        "clean-hook",
        "reconcile",
        "reconcile-verify",
        "reconcile-reopen",
    ] {
        conn.execute(
            "INSERT INTO action_log (ts, action, object_id, trust, hostname, machine_id, os_user, brot_version) \
             VALUES ('2026-11-02T00:00:00.000Z', ?1, 1, 'hook', 'h', \
                     (SELECT value FROM meta WHERE key = 'machine_id'), 'u', '0.11.0')",
            [action],
        )
        .unwrap();
    }
    assert!(
        conn.execute("UPDATE action_log SET detail = '{}' WHERE id = 1", [])
            .is_err(),
        "action_log_no_update trigger must survive rebuild"
    );
    assert!(
        conn.execute("DELETE FROM action_log WHERE id = 1", [])
            .is_err(),
        "action_log_no_delete trigger must survive rebuild"
    );
    let backups = support::files_in(&db.parent().unwrap().join("backups"));
    assert!(
        backups.iter().any(|b| b
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("brot-v9-")),
        "{backups:?}"
    );
}

/// Migration 11: a v10 database rebuilds `sessions` to allow `borg1` while
/// preserving every referencing table, v8–v10 tables/columns, and foreign-key
/// enforcement, with a v10 backup taken first.
#[test]
fn a_v10_database_upgrades_to_v11_preserving_foreign_keys_and_allowing_borg1() {
    use bitrot_sanitation_core::model::{Harness, StartSource};
    use bitrot_sanitation_core::store::{self, Store};

    let db = support::fresh_db("v10");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(UNDO_V14).unwrap();
    conn.execute_batch(UNDO_V13).unwrap();
    conn.execute_batch(UNDO_V12).unwrap();
    conn.execute_batch(UNDO_V11).unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         INSERT INTO sessions (id, harness, harness_session_id, start_source, started_at)
           VALUES (1, 'claude-code', 's1', 'startup', '2026-11-01T00:00:00.000Z'),
                  (2, 'antigravity', 'a1', 'startup', '2026-11-01T00:01:00.000Z');
         INSERT INTO session_links VALUES (2, 1, 'continues', 'human', 'manual', '2026-11-01T00:02:00.000Z');
         INSERT INTO objects (
           id, type, subtype, locator_key, locator_json, status, orphaned,
           needs_validation, status_checked_at, status_reason, delete_command,
           check_command, check_timeout_ms, created_at, updated_at,
           close_verified, close_rule, close_prior_status, close_bypass
         ) VALUES (
           1, 'file', NULL, 'file:/w/a', '{\"path\":\"/w/a\"}', 'active', 0,
           0, '2026-11-01T00:00:00.000Z', 'registered', NULL,
           NULL, NULL, '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z',
           'verified', 'close.rm', 'active', 0
         );
         INSERT INTO registrations VALUES (1, 1, 1, 'agent', 'argv:brot', '2026-11-01T00:00:00.000Z');
         INSERT INTO notes VALUES (1, 1, 1, 'keep', '2026-11-01T00:00:00.000Z');
         INSERT INTO blockers (id, object_id, kind, text, created_by_session, created_at)
           VALUES (1, 1, 'agent', 'wait', 1, '2026-11-01T00:00:00.000Z');
         INSERT INTO hook_events VALUES (1, 1, 'claude-code', 'session-start', 'ok', NULL, '2026-11-01T00:00:00.000Z');
         INSERT INTO action_log (ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version)
           VALUES ('2026-11-01T00:00:00.000Z', 'clean-hook', 1, 1, 'claude-code', 'hook', 'h',
                   (SELECT value FROM meta WHERE key = 'machine_id'), 'u', '0.11.0');
         INSERT INTO clean_claims (object_id, leader_id, prior_status, prior_reason, session_id, mode, created_at)
           VALUES (1, 1, 'active', 'r', 1, 'archive', '2026-11-01T00:00:00.000Z');
         INSERT INTO backup_refs (object_id, quarantine_item_id, repo_common_dir, ref_name, sha, created_at)
           VALUES (1, NULL, '/r/.git', 'refs/brot/backup/1/1', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', '2026-11-01T00:00:00.000Z');
         PRAGMA user_version = 10;",
    )
    .unwrap();
    // Before migration 11, 'borg1' is rejected by the CHECK constraint.
    assert!(
        conn.execute(
            "INSERT INTO sessions (harness, harness_session_id, started_at) VALUES ('borg1', 'b1', 't')",
            [],
        )
        .is_err()
    );
    drop(conn);

    let store = SqliteStore::open(&db).unwrap();
    assert_eq!(user_version(&db), i64::try_from(latest_version()).unwrap());
    // After migration 11, inserting a Borg One session through the store works.
    let borg_id = store::write(&store as &dyn Store, |tx| {
        tx.insert_session(
            &Harness::Borg1.slug(),
            "20261217-160000-abcdef12",
            StartSource::Startup,
            "2026-12-17T16:00:00.000Z",
        )
    })
    .unwrap();
    let sessions = store::read(&store as &dyn Store, |r| r.sessions()).unwrap();
    assert_eq!(sessions.len(), 3);
    assert!(
        sessions
            .iter()
            .any(|s| s.id == borg_id && s.harness == Harness::Borg1)
    );
    // Foreign keys must stay enabled on the migrated store connection.
    let bad_fk = store::write(&store as &dyn Store, |tx| {
        tx.insert_session_link(
            &bitrot_sanitation_core::model::SessionLinkRow {
                src: borg_id,
                dst: bitrot_sanitation_core::model::SessionId(9999),
                kind: "continues".to_owned(),
                link_source: "human".to_owned(),
                rule: "manual".to_owned(),
            },
            "2026-12-17T16:00:00.000Z",
        )
    });
    assert!(
        bad_fk.is_err(),
        "PRAGMA foreign_keys must remain ON after migration 11"
    );
    drop(store);

    let conn = Connection::open(&db).unwrap();
    let fk_errors: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(fk_errors, 0);
    for table in [
        "session_links",
        "registrations",
        "notes",
        "blockers",
        "hook_events",
        "clean_claims",
        "backup_refs",
    ] {
        let n: i64 = conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "{table} row preserved");
    }
    let seeded_actions: i64 = conn
        .query_row(
            "SELECT count(*) FROM action_log WHERE action = 'clean-hook'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(seeded_actions, 1, "seeded action_log row preserved");
    let detached_actions: i64 = conn
        .query_row(
            "SELECT count(*) FROM action_log WHERE action = 'doctor-fix'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        detached_actions, 1,
        "migration 16 Step 3b records backup_ref_detached audit entry"
    );
    let close_meta: (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT close_verified, close_rule FROM objects WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        close_meta,
        (Some("verified".to_owned()), Some("close.rm".to_owned()))
    );
    let backups = support::files_in(&db.parent().unwrap().join("backups"));
    assert!(
        backups.iter().any(|b| b
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("brot-v10-")),
        "{backups:?}"
    );
}

/// Migration 12: a v11 database rebuilds `sessions` to allow `pi` while
/// preserving existing `'borg1'` rows, every referencing table, v8–v11
/// tables/columns, and foreign-key enforcement, with a v11 backup taken first.
#[test]
fn a_v11_database_upgrades_to_v12_preserving_foreign_keys_and_allowing_pi() {
    use bitrot_sanitation_core::model::{Harness, StartSource};
    use bitrot_sanitation_core::store::{self, Store};

    let db = support::fresh_db("v11");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(UNDO_V14).unwrap();
    conn.execute_batch(UNDO_V13).unwrap();
    conn.execute_batch(UNDO_V12).unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         INSERT INTO sessions (id, harness, harness_session_id, start_source, started_at)
           VALUES (1, 'claude-code', 's1', 'startup', '2026-11-01T00:00:00.000Z'),
                  (2, 'borg1', '20261217-160000-abcdef12', 'startup', '2026-12-17T16:00:00.000Z');
         INSERT INTO session_links VALUES (2, 1, 'continues', 'human', 'manual', '2026-12-17T16:01:00.000Z');
         INSERT INTO objects (
           id, type, subtype, locator_key, locator_json, status, orphaned,
           needs_validation, status_checked_at, status_reason, delete_command,
           check_command, check_timeout_ms, created_at, updated_at,
           close_verified, close_rule, close_prior_status, close_bypass
         ) VALUES (
           1, 'file', NULL, 'file:/w/a', '{\"path\":\"/w/a\"}', 'active', 0,
           0, '2026-11-01T00:00:00.000Z', 'registered', NULL,
           NULL, NULL, '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z',
           'verified', 'close.rm', 'active', 0
         );
         INSERT INTO registrations VALUES (1, 1, 2, 'agent', 'argv:brot', '2026-12-17T16:00:00.000Z');
         INSERT INTO notes VALUES (1, 1, 2, 'keep', '2026-12-17T16:00:00.000Z');
         INSERT INTO blockers (id, object_id, kind, text, created_by_session, created_at)
           VALUES (1, 1, 'agent', 'wait', 2, '2026-12-17T16:00:00.000Z');
         INSERT INTO hook_events VALUES (1, 2, 'borg1', 'session-start', 'ok', NULL, '2026-12-17T16:00:00.000Z');
         INSERT INTO action_log (ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version)
           VALUES ('2026-12-17T16:00:00.000Z', 'clean-hook', 1, 2, 'borg1', 'hook', 'h',
                   (SELECT value FROM meta WHERE key = 'machine_id'), 'u', '0.11.0');
         INSERT INTO clean_claims (object_id, leader_id, prior_status, prior_reason, session_id, mode, created_at)
           VALUES (1, 1, 'active', 'r', 2, 'archive', '2026-12-17T16:00:00.000Z');
         INSERT INTO backup_refs (object_id, quarantine_item_id, repo_common_dir, ref_name, sha, created_at)
           VALUES (1, NULL, '/r/.git', 'refs/brot/backup/1/1', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', '2026-12-17T16:00:00.000Z');
         INSERT INTO quarantine_items (
           id, object_id, original_path, quarantine_path, method, state, created_at, moved_at,
           attempt_token, area_id, capture_started_at, verified_at, size_bytes
         ) VALUES (
           1, 1, '/w/a', '/q/a', 'rename', 'held', '2026-12-17T16:00:00.000Z',
           '2026-12-17T16:00:01.000Z', 'tok-1', 'area-1', '2026-12-17T16:00:00.100Z',
           '2026-12-17T16:00:00.500Z', 4096
         );
         PRAGMA user_version = 11;",
    )
    .unwrap();
    // Before migration 12, 'pi' is rejected by the CHECK constraint.
    assert!(
        conn.execute(
            "INSERT INTO sessions (harness, harness_session_id, started_at) VALUES ('pi', 'p1', 't')",
            [],
        )
        .is_err()
    );
    drop(conn);

    let store = SqliteStore::open(&db).unwrap();
    assert_eq!(user_version(&db), i64::try_from(latest_version()).unwrap());
    // After migration 12, inserting a Pi session through the store works and
    // existing Borg One sessions survive unchanged.
    let pi_id = store::write(&store as &dyn Store, |tx| {
        tx.insert_session(
            &Harness::Pi.slug(),
            "11111111-1111-4111-8111-111111111111",
            StartSource::Startup,
            "2026-12-17T17:00:00.000Z",
        )
    })
    .unwrap();
    let sessions = store::read(&store as &dyn Store, |r| r.sessions()).unwrap();
    assert_eq!(sessions.len(), 3);
    assert!(
        sessions
            .iter()
            .any(|s| s.harness == Harness::Borg1
                && s.harness_session_id == "20261217-160000-abcdef12")
    );
    assert!(
        sessions
            .iter()
            .any(|s| s.id == pi_id && s.harness == Harness::Pi)
    );
    // Foreign keys must stay enabled on the migrated store connection.
    let bad_fk = store::write(&store as &dyn Store, |tx| {
        tx.insert_session_link(
            &bitrot_sanitation_core::model::SessionLinkRow {
                src: pi_id,
                dst: bitrot_sanitation_core::model::SessionId(9999),
                kind: "continues".to_owned(),
                link_source: "human".to_owned(),
                rule: "manual".to_owned(),
            },
            "2026-12-17T17:00:00.000Z",
        )
    });
    assert!(
        bad_fk.is_err(),
        "PRAGMA foreign_keys must remain ON after migration 12"
    );
    drop(store);

    let conn = Connection::open(&db).unwrap();
    let fk_errors: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(fk_errors, 0);
    for table in [
        "session_links",
        "registrations",
        "notes",
        "blockers",
        "hook_events",
        "clean_claims",
        "backup_refs",
        "quarantine_items",
    ] {
        let n: i64 = conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "{table} row preserved");
    }
    let seeded_actions: i64 = conn
        .query_row(
            "SELECT count(*) FROM action_log WHERE action = 'clean-hook'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(seeded_actions, 1, "seeded action_log row preserved");
    let detached_actions: i64 = conn
        .query_row(
            "SELECT count(*) FROM action_log WHERE action = 'doctor-fix'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        detached_actions, 1,
        "migration 16 Step 3b records backup_ref_detached audit entry"
    );
    let close_meta: (Option<String>, Option<String>, Option<i64>) = conn
        .query_row(
            "SELECT o.close_verified, o.close_rule, q.size_bytes \
             FROM objects o JOIN quarantine_items q ON q.object_id = o.id WHERE o.id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        close_meta,
        (
            Some("verified".to_owned()),
            Some("close.rm".to_owned()),
            Some(4096)
        )
    );
    let backups = support::files_in(&db.parent().unwrap().join("backups"));
    assert!(
        backups.iter().any(|b| b
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("brot-v11-")),
        "{backups:?}"
    );
}

/// Migration 13 (P32): a v12 database rebuilds `sessions` to allow
/// `deepseek-harness` while preserving existing `'borg1'` and `'pi'` rows,
/// every referencing table, v8–v12 tables/columns, and foreign-key
/// enforcement, with a v12 backup taken first.
#[test]
fn a_v12_database_upgrades_to_v13_preserving_foreign_keys_and_allowing_deepseek_harness() {
    use bitrot_sanitation_core::model::{Harness, StartSource};
    use bitrot_sanitation_core::store::{self, Store};

    let db = support::fresh_db("v12");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(UNDO_V14).unwrap();
    conn.execute_batch(UNDO_V13).unwrap();
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         INSERT INTO sessions (id, harness, harness_session_id, start_source, started_at)
           VALUES (1, 'claude-code', 's1', 'startup', '2026-11-01T00:00:00.000Z'),
                  (2, 'borg1', 'b1', 'startup', '2026-11-01T00:01:00.000Z'),
                  (3, 'pi', 'p1', 'startup', '2026-11-01T00:02:00.000Z');
         INSERT INTO session_links VALUES (3, 1, 'continues', 'human', 'manual', '2026-11-01T00:03:00.000Z');
         INSERT INTO objects (
           id, type, subtype, locator_key, locator_json, status, orphaned,
           needs_validation, status_checked_at, status_reason, delete_command,
           check_command, check_timeout_ms, created_at, updated_at,
           close_verified, close_rule, close_prior_status, close_bypass
         ) VALUES (
           1, 'file', NULL, 'file:/w/a', '{\"path\":\"/w/a\"}', 'active', 0,
           0, '2026-11-01T00:00:00.000Z', 'registered', NULL,
           NULL, NULL, '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z',
           'verified', 'close.rm', 'active', 0
         );
         INSERT INTO registrations VALUES (1, 1, 3, 'agent', 'argv:brot', '2026-11-01T00:02:00.000Z');
         INSERT INTO notes VALUES (1, 1, 3, 'keep', '2026-11-01T00:02:00.000Z');
         INSERT INTO blockers (id, object_id, kind, text, created_by_session, created_at)
           VALUES (1, 1, 'agent', 'wait', 3, '2026-11-01T00:02:00.000Z');
         INSERT INTO hook_events VALUES (1, 3, 'pi', 'session-start', 'ok', NULL, '2026-11-01T00:02:00.000Z');
         INSERT INTO action_log (ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version)
           VALUES ('2026-11-01T00:02:00.000Z', 'clean-hook', 1, 3, 'pi', 'hook', 'h',
                   (SELECT value FROM meta WHERE key = 'machine_id'), 'u', '0.11.0');
         INSERT INTO clean_claims (object_id, leader_id, prior_status, prior_reason, session_id, mode, created_at)
           VALUES (1, 1, 'active', 'r', 3, 'archive', '2026-11-01T00:02:00.000Z');
         INSERT INTO backup_refs (object_id, quarantine_item_id, repo_common_dir, ref_name, sha, created_at)
           VALUES (1, NULL, '/r/.git', 'refs/brot/backup/1/1', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', '2026-11-01T00:02:00.000Z');
         INSERT INTO quarantine_items (
           id, object_id, original_path, quarantine_path, method, state, created_at, moved_at,
           attempt_token, area_id, capture_started_at, verified_at, size_bytes
         ) VALUES (
           1, 1, '/w/a', '/q/a', 'rename', 'held', '2026-11-01T00:02:00.000Z',
           '2026-11-01T00:02:01.000Z', 'tok-1', 'area-1', '2026-11-01T00:02:00.100Z',
           '2026-11-01T00:02:00.500Z', 4096
         );
         PRAGMA user_version = 12;",
    )
    .unwrap();
    // Before migration 13, 'deepseek-harness' is rejected by the CHECK constraint.
    assert!(
        conn.execute(
            "INSERT INTO sessions (harness, harness_session_id, started_at) VALUES ('deepseek-harness', 'd1', 't')",
            [],
        )
        .is_err()
    );
    drop(conn);

    let store = SqliteStore::open(&db).unwrap();
    assert_eq!(user_version(&db), i64::try_from(latest_version()).unwrap());
    assert_eq!(latest_version(), 16);
    let dsh_id = store::write(&store as &dyn Store, |tx| {
        tx.insert_session(
            &Harness::DeepSeekHarness.slug(),
            "00000000-0000-4000-8000-000000000001",
            StartSource::Startup,
            "2026-12-19T00:00:00.000Z",
        )
    })
    .unwrap();
    let sessions = store::read(&store as &dyn Store, |r| r.sessions()).unwrap();
    assert_eq!(sessions.len(), 4);
    assert!(
        sessions
            .iter()
            .any(|s| s.harness == Harness::Pi && s.harness_session_id == "p1")
    );
    assert!(
        sessions
            .iter()
            .any(|s| s.id == dsh_id && s.harness == Harness::DeepSeekHarness)
    );
    let bad_fk = store::write(&store as &dyn Store, |tx| {
        tx.insert_session_link(
            &bitrot_sanitation_core::model::SessionLinkRow {
                src: dsh_id,
                dst: bitrot_sanitation_core::model::SessionId(9999),
                kind: "continues".to_owned(),
                link_source: "human".to_owned(),
                rule: "manual".to_owned(),
            },
            "2026-12-19T00:00:00.000Z",
        )
    });
    assert!(
        bad_fk.is_err(),
        "PRAGMA foreign_keys must remain ON after migration 13"
    );
    drop(store);

    let conn = Connection::open(&db).unwrap();
    let fk_errors: i64 = conn
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(fk_errors, 0);
    for table in [
        "session_links",
        "registrations",
        "notes",
        "blockers",
        "hook_events",
        "clean_claims",
        "backup_refs",
        "quarantine_items",
    ] {
        let n: i64 = conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "{table} row preserved");
    }
    let seeded_actions: i64 = conn
        .query_row(
            "SELECT count(*) FROM action_log WHERE action = 'clean-hook'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(seeded_actions, 1, "seeded action_log row preserved");
    let detached_actions: i64 = conn
        .query_row(
            "SELECT count(*) FROM action_log WHERE action = 'doctor-fix'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        detached_actions, 1,
        "migration 16 Step 3b records backup_ref_detached audit entry"
    );
    let close_meta: (Option<String>, Option<String>, Option<i64>) = conn
        .query_row(
            "SELECT o.close_verified, o.close_rule, q.size_bytes \
             FROM objects o JOIN quarantine_items q ON q.object_id = o.id WHERE o.id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        close_meta,
        (
            Some("verified".to_owned()),
            Some("close.rm".to_owned()),
            Some(4096)
        )
    );
    let backups = support::files_in(&db.parent().unwrap().join("backups"));
    assert!(
        backups.iter().any(|b| b
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("brot-v12-")),
        "{backups:?}"
    );
}

/// Migration 15 (P36): a v14 database gains `objects.validation_reason`,
/// `creation_sha`, `repo_common_dir`, `creation_proving`, and index
/// `objects_repo_common_dir`, preserving legacy rows with NULL/0 defaults
/// and taking a v14 backup first.
#[test]
fn a_v14_database_upgrades_to_v15_adding_provenance_columns() {
    let db = support::fresh_db("v14-p36");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(
        "INSERT INTO objects (
           id, type, subtype, locator_key, locator_json, status, orphaned,
           needs_validation, status_checked_at, status_reason, delete_command,
           check_command, check_timeout_ms, created_at, updated_at,
           close_verified, close_rule, close_prior_status, close_bypass,
           revision, lifetime
         ) VALUES (
           1, 'branch', NULL, 'branch:/r/.git#refs/heads/feat',
           '{\"repo\":\"/r/.git\",\"ref\":\"refs/heads/feat\"}', 'active', 0,
           1, '2026-12-19T00:00:00.000Z', 'registered', NULL,
           NULL, NULL, '2026-12-19T00:00:00.000Z', '2026-12-19T00:00:00.000Z',
           NULL, NULL, NULL, 0,
           0, 1
         );
         PRAGMA user_version = 14;",
    )
    .unwrap();
    drop(conn);

    drop(SqliteStore::open(&db).unwrap());
    assert_eq!(user_version(&db), 16);
    assert_eq!(latest_version(), 16);
    let conn = Connection::open(&db).unwrap();
    let legacy: (Option<String>, Option<String>, Option<String>, i64) = conn
        .query_row(
            "SELECT validation_reason, creation_sha, repo_common_dir, creation_proving \
             FROM objects WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(legacy, (None, None, None, 0));
    // CHECK constraint enforces valid validation_reason values and 0/1 creation_proving.
    assert!(
        conn.execute(
            "UPDATE objects SET validation_reason = 'bogus' WHERE id = 1",
            []
        )
        .is_err()
    );
    assert!(
        conn.execute("UPDATE objects SET creation_proving = 2 WHERE id = 1", [])
            .is_err()
    );
    conn.execute(
        "UPDATE objects SET validation_reason = 'hook-capture', creation_sha = 'abc', \
         repo_common_dir = '/r/.git', creation_proving = 1 WHERE id = 1",
        [],
    )
    .unwrap();
    let has_index: i64 = conn
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE type = 'index' \
             AND name = 'objects_repo_common_dir'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(has_index, 1);
    let backups = support::files_in(&db.parent().unwrap().join("backups"));
    assert!(
        backups.iter().any(|b| b
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("brot-v14-")),
        "{backups:?}"
    );
}
/// P05-TS24: the one-live index refuses a second `pending` or `held` row
/// for one object at the SQL level, and allows any number of ended ones.
#[test]
fn a_second_live_quarantine_row_is_refused_by_the_schema() {
    let db = support::fresh_db("one-live");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(
        "INSERT INTO objects (id, type, subtype, locator_key, locator_json, status, orphaned, \
         needs_validation, status_checked_at, status_reason, delete_command, check_command, \
         check_timeout_ms, created_at, updated_at) VALUES (1,'file',NULL,'file:/w/a','{}',\
         'cleaning',0,0,'t','cleaning',NULL,NULL,NULL,'t','t');",
    )
    .unwrap();
    let row = |state: &str| {
        conn.execute(
            "INSERT INTO quarantine_items (object_id, original_path, quarantine_path, method, \
             state, created_at) VALUES (1, '/w/a', '/q/a', 'rename', ?1, 't')",
            [state],
        )
    };
    for ended in ["abandoned", "restored", "purged", "abandoned"] {
        row(ended).unwrap();
    }
    row("pending").unwrap();
    for live in ["pending", "held"] {
        let err = row(live).unwrap_err().to_string();
        assert!(err.contains("UNIQUE"), "{live}: {err}");
    }
    let err = conn
        .execute(
            "INSERT INTO clean_claims (object_id, leader_id, prior_status, prior_reason, \
             created_at) VALUES (1, 1, 'blocked', 'r', 't')",
            [],
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("CHECK"), "{err}");
}

/// The dry-run open (design §9.3): nothing is created, a schema behind is
/// reported, and every write fails.
#[test]
fn the_read_only_open_never_creates_migrates_or_writes() {
    use bitrot_sanitation::sqlite::{Cancelled, Unmigrated};
    use bitrot_sanitation_core::store::{self, Store};
    use std::sync::Arc;
    use std::time::Duration;
    let never: Cancelled = Arc::new(|| None);
    let open = |db: &std::path::Path| {
        SqliteStore::open_read_only(db, Duration::from_millis(100), Arc::clone(&never))
    };
    let db = support::fresh_db("read-only");
    assert!(matches!(open(&db), Ok(Unmigrated::Missing)));
    assert!(!db.exists() && !db.parent().unwrap().join("backups").exists());
    drop(SqliteStore::open(&db).unwrap());
    let Ok(Unmigrated::Current(store)) = open(&db) else {
        panic!("a current database opens");
    };
    assert!(store::read(&store, |r| r.machine_id()).is_ok());
    let write = store.write(&mut |tx| {
        tx.insert_session(
            &bitrot_sanitation_core::model::Harness::Codex.slug(),
            "t",
            bitrot_sanitation_core::model::StartSource::Unknown,
            "t",
        )
        .map(drop)
    });
    assert!(write.is_err(), "a read-only store refuses writes");
    drop(store);
    Connection::open(&db)
        .unwrap()
        .execute_batch("PRAGMA user_version = 3;")
        .unwrap();
    assert!(matches!(open(&db), Ok(Unmigrated::Behind(3))));
    assert_eq!(user_version(&db), 3, "nothing migrated");
}

/// The migration fixture snapshot of `sqlite_schema` (P02 automated
/// verification). Any schema change shows up in review.
#[test]
fn sqlite_schema_snapshot() {
    let db = support::fresh_db("schema");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT type, name, sql FROM sqlite_schema \
             WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name",
        )
        .unwrap();
    let rows: Vec<String> = stmt
        .query_map([], |r| {
            Ok(format!(
                "-- {} {}\n{};",
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?.unwrap_or_default()
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    insta::assert_snapshot!(rows.join("\n\n"));
}

/// The report-only `doctor` open (P03-T04): a missing file stays missing,
/// a v1 file is reported behind and left alone, a newer one is refused.
#[test]
fn the_unmigrated_open_never_creates_or_migrates() {
    use bitrot_sanitation::sqlite::{Cancelled, Unmigrated};
    use std::sync::Arc;
    use std::time::Duration;
    let never: Cancelled = Arc::new(|| None);
    let open = |db: &std::path::Path| {
        SqliteStore::open_unmigrated(db, Duration::from_millis(100), Arc::clone(&never))
    };
    let db = support::fresh_db("unmigrated");
    assert!(matches!(open(&db), Ok(Unmigrated::Missing)));
    assert!(!db.exists());

    drop(SqliteStore::open(&db).unwrap());
    assert!(matches!(open(&db), Ok(Unmigrated::Current(_))));
    Connection::open(&db)
        .unwrap()
        .execute_batch("PRAGMA user_version = 1;")
        .unwrap();
    assert!(matches!(open(&db), Ok(Unmigrated::Behind(1))));
    assert_eq!(user_version(&db), 1, "not migrated");
    Connection::open(&db)
        .unwrap()
        .execute_batch("PRAGMA user_version = 99;")
        .unwrap();
    let e = open(&db).unwrap_err();
    assert_eq!(e.code, ErrorCode::SchemaTooNew);
    assert_eq!(
        side_files(&db),
        Vec::<String>::new(),
        "no side file is left behind"
    );
}

/// The `-wal` and `-shm` files beside `db` that exist now.
fn side_files(db: &std::path::Path) -> Vec<String> {
    ["-wal", "-shm"]
        .into_iter()
        .filter(|s| {
            let mut p = db.as_os_str().to_owned();
            p.push(s);
            std::path::Path::new(&p).exists()
        })
        .map(str::to_owned)
        .collect()
}

/// A dangling symlink at the database path reads as "no database".
#[cfg(unix)]
#[test]
fn the_unmigrated_open_treats_a_dangling_symlink_as_missing() {
    use bitrot_sanitation::sqlite::{Cancelled, Unmigrated};
    let never: Cancelled = std::sync::Arc::new(|| None);
    let dir = support::temp_dir("unmigrated-link");
    let db = dir.join("brot.db");
    std::os::unix::fs::symlink(dir.join("nowhere.db"), &db).unwrap();
    let got = SqliteStore::open_unmigrated(&db, std::time::Duration::from_millis(100), never);
    assert!(matches!(got, Ok(Unmigrated::Missing)), "{:?}", got.err());
    assert!(!dir.join("nowhere.db").exists());
}

/// Side files that exist before the report-only open are never removed,
/// whether the schema is current or behind. (With none beforehand they may
/// appear while the store is open and are gone after it closes.)
#[test]
fn the_unmigrated_open_never_removes_existing_side_files() {
    use bitrot_sanitation::sqlite::{Cancelled, Unmigrated};
    use bitrot_sanitation_core::store::{self, Store};
    let never: Cancelled = std::sync::Arc::new(|| None);
    for behind in [false, true] {
        let db = support::fresh_db("unmigrated-side");
        drop(SqliteStore::open(&db).unwrap());
        if behind {
            Connection::open(&db)
                .unwrap()
                .execute_batch("PRAGMA user_version = 1;")
                .unwrap();
        }
        assert_eq!(side_files(&db), Vec::<String>::new());
        // Another process keeps the database open, so its side files exist.
        let other = Connection::open(&db).unwrap();
        other.execute_batch("SELECT count(*) FROM meta;").unwrap();
        let before = side_files(&db);
        assert_eq!(before, ["-wal", "-shm"], "the other connection made them");
        match SqliteStore::open_unmigrated(
            &db,
            std::time::Duration::from_millis(100),
            std::sync::Arc::clone(&never),
        )
        .unwrap()
        {
            Unmigrated::Current(s) => {
                assert!(!behind);
                store::read(&s as &dyn Store, |r| r.machine_id()).unwrap();
                drop(s);
            }
            Unmigrated::Behind(_) => assert!(behind),
            Unmigrated::Missing => panic!("the database exists"),
        }
        assert_eq!(
            side_files(&db),
            before,
            "behind={behind}: none removed while shared"
        );
        // The other process exits without cleaning up (as after a crash):
        // persist its WAL so the files outlive it, then open again.
        let mut persist: std::ffi::c_int = 1;
        other
            .file_control(
                Some(rusqlite::MAIN_DB),
                rusqlite::FileControl::PersistWal(&mut persist),
            )
            .unwrap();
        drop(other);
        assert_eq!(
            side_files(&db),
            ["-wal", "-shm"],
            "left behind by the other process"
        );
        match SqliteStore::open_unmigrated(
            &db,
            std::time::Duration::from_millis(100),
            std::sync::Arc::clone(&never),
        )
        .unwrap()
        {
            Unmigrated::Current(s) => drop(s),
            Unmigrated::Behind(_) => {}
            Unmigrated::Missing => panic!("the database exists"),
        }
        assert_eq!(
            side_files(&db),
            ["-wal", "-shm"],
            "behind={behind}: leftovers kept"
        );
    }
}

/// A schema-behind database whose WAL still holds frames: the report-only
/// open must not checkpoint them into the database file on close, so the
/// file stays byte-identical (the WAL keeps them).
#[test]
fn the_unmigrated_open_does_not_checkpoint_on_close() {
    use bitrot_sanitation::sqlite::{Cancelled, Unmigrated};
    let never: Cancelled = std::sync::Arc::new(|| None);
    let db = support::fresh_db("unmigrated-ckpt");
    drop(SqliteStore::open(&db).unwrap());
    // Another process writes and exits without checkpointing.
    let other = Connection::open(&db).unwrap();
    other
        .set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE,
            true,
        )
        .unwrap();
    other
        .execute_batch(
            "PRAGMA wal_autocheckpoint = 0; \
             INSERT INTO meta (key, value) VALUES ('note', 'in the wal'); \
             PRAGMA user_version = 1;",
        )
        .unwrap();
    drop(other);
    let wal = {
        let mut p = db.as_os_str().to_owned();
        p.push("-wal");
        std::path::PathBuf::from(p)
    };
    assert!(
        std::fs::metadata(&wal).unwrap().len() > 0,
        "the WAL holds frames"
    );
    let before = std::fs::read(&db).unwrap();
    let got = SqliteStore::open_unmigrated(&db, std::time::Duration::from_millis(100), never);
    assert!(matches!(got, Ok(Unmigrated::Behind(1))), "{:?}", got.err());
    assert!(
        std::fs::read(&db).unwrap() == before,
        "brot.db is byte-identical"
    );
}

/// When the database path is a symlink, side files beside the real database
/// count as existing beforehand, and are kept.
#[cfg(unix)]
#[test]
fn the_unmigrated_open_finds_side_files_through_a_symlink() {
    use bitrot_sanitation::sqlite::{Cancelled, Unmigrated};
    let never: Cancelled = std::sync::Arc::new(|| None);
    let real = support::fresh_db("unmigrated-real");
    drop(SqliteStore::open(&real).unwrap());
    // Leftovers beside the real file, as a crashed process leaves them.
    let other = Connection::open(&real).unwrap();
    let mut persist: std::ffi::c_int = 1;
    other
        .file_control(
            Some(rusqlite::MAIN_DB),
            rusqlite::FileControl::PersistWal(&mut persist),
        )
        .unwrap();
    other.execute_batch("SELECT count(*) FROM meta;").unwrap();
    drop(other);
    assert_eq!(side_files(&real), ["-wal", "-shm"]);
    let link_dir = support::temp_dir("unmigrated-link-dir");
    let link = link_dir.join("brot.db");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    match SqliteStore::open_unmigrated(&link, std::time::Duration::from_millis(100), never).unwrap()
    {
        Unmigrated::Current(s) => drop(s),
        other => panic!(
            "expected a current schema, got {}",
            matches!(other, Unmigrated::Behind(_))
        ),
    }
    assert_eq!(
        side_files(&real),
        ["-wal", "-shm"],
        "leftovers beside the real file are kept"
    );
}

/// Schema v13 migration: unambiguous legacy PRs + `pr-merged-or-closed`
/// blockers are rekeyed in place; safe colliding PRs merge into the lowest ID
/// even when the loser already owns the canonical key; child rows,
/// `action_log`, and `object_links` are repointed cleanly, `id_floor.objects`
/// retires deleted loser IDs, `action_log_no_update` remains enforced, and
/// claimed collisions are skipped safely and reported by `doctor`.
#[test]
fn a_v12_database_upgrades_to_v13_rekeying_and_merging_prs() {
    let db = support::fresh_db("v12-rekey");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(UNDO_V14).unwrap();
    conn.execute_batch(UNDO_V13).unwrap();
    conn.execute_batch(
        "INSERT INTO sessions (id, harness, harness_session_id, start_source, started_at) \
           VALUES (1, 'claude-code', 's-1', 'startup', '2026-11-01T00:00:00.000Z');
         INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned, \
           needs_validation, status_checked_at, status_reason, created_at, updated_at) \
           VALUES (1, 'pr', 'pr:HTTPS://WWW.GitHub.com:443/Acme/Solo/pull/0009/files', \
           '{\"url\":\"HTTPS://WWW.GitHub.com:443/Acme/Solo/pull/0009/files\"}', 'active', \
           0, 1, '2026-11-01T00:00:00.000Z', 'registered', '2026-11-01T00:00:00.000Z', \
           '2026-11-01T00:00:00.000Z');
         INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned, \
           needs_validation, status_checked_at, status_reason, created_at, updated_at) \
           VALUES (2, 'pr', 'pr:https://github.com/Acme/Dup/pull/7', \
           '{\"url\":\"https://github.com/Acme/Dup/pull/7\"}', 'active', 0, 1, \
           '2026-11-01T00:00:00.000Z', 'registered', '2026-11-01T00:00:00.000Z', \
           '2026-11-01T00:00:00.000Z');
         INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned, \
           needs_validation, status_checked_at, status_reason, created_at, updated_at) \
           VALUES (3, 'pr', 'pr:https://github.com/acme/dup/pull/7', \
           '{\"url\":\"https://github.com/acme/dup/pull/7\"}', 'keep', 0, 0, \
           '2026-11-02T00:00:00.000Z', 'updated: keep', '2026-10-31T00:00:00.000Z', \
           '2026-11-02T00:00:00.000Z');
         INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned, \
           needs_validation, status_checked_at, status_reason, created_at, updated_at) \
           VALUES (4, 'pr', 'pr:https://github.com/Acme/Busy/pull/5', \
           '{\"url\":\"https://github.com/Acme/Busy/pull/5\"}', 'cleaning', 0, 0, \
           '2026-11-01T00:00:00.000Z', 'cleaning', '2026-11-01T00:00:00.000Z', \
           '2026-11-01T00:00:00.000Z');
         INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned, \
           needs_validation, status_checked_at, status_reason, created_at, updated_at) \
           VALUES (5, 'pr', 'pr:https://github.com/acme/busy/pull/5', \
           '{\"url\":\"https://github.com/acme/busy/pull/5\"}', 'active', 0, 0, \
           '2026-11-01T00:00:00.000Z', 'registered', '2026-11-01T00:00:00.000Z', \
           '2026-11-01T00:00:00.000Z');
         INSERT INTO clean_claims (object_id, leader_id, prior_status, prior_reason, \
           session_id, mode, created_at) \
           VALUES (4, 4, 'active', 'registered', 1, 'close', '2026-11-01T00:00:00.000Z');
         INSERT INTO registrations (id, object_id, session_id, source, origin, created_at) \
           VALUES (1, 2, 1, 'hook', 'post-tool-use:gh-pr-create', '2026-11-01T00:00:00.000Z');
         INSERT INTO registrations (id, object_id, session_id, source, origin, created_at) \
           VALUES (2, 3, 1, 'human', 'argv:brot object register', '2026-11-02T00:00:00.000Z');
         INSERT INTO notes (id, object_id, session_id, body, created_at) \
           VALUES (1, 3, 1, 'loser note', '2026-11-02T00:00:00.000Z');
         INSERT INTO object_links (src, dst, kind, created_at) \
           VALUES (2, 3, 'depends_on', '2026-11-01T00:00:00.000Z');
         INSERT INTO object_links (src, dst, kind, created_at) \
           VALUES (1, 2, 'depends_on', '2026-11-01T00:00:00.000Z');
         INSERT INTO object_links (src, dst, kind, created_at) \
           VALUES (1, 3, 'depends_on', '2026-11-02T00:00:00.000Z');
         INSERT INTO blockers (id, object_id, kind, condition, reference, state, created_at) \
           VALUES (1, 1, 'checked', 'pr-merged-or-closed', \
           'HTTPS://GitHub.com/Acme/Solo/pull/0009/files', 'open', '2026-11-01T00:00:00.000Z');
         INSERT INTO blockers (id, object_id, kind, condition, reference, state, created_at) \
           VALUES (2, 2, 'checked', 'object-cleaned', 'obj_3', 'open', '2026-11-01T00:00:00.000Z');
         INSERT INTO blockers (id, object_id, kind, condition, reference, state, created_at) \
           VALUES (3, 1, 'checked', 'object-cleaned', 'obj_3', 'open', '2026-11-01T00:00:00.000Z');
         INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust, \
           hostname, machine_id, os_user, brot_version, detail) \
           VALUES (1, '2026-11-01T00:00:00.000Z', 'register', 3, 1, 'claude-code', 'human', \
           'h', 'm', 'u', '0.10.0', '{}');
         PRAGMA user_version = 12;",
    )
    .unwrap();
    drop(conn);

    // Opening runs migrations 13–16 atomically with automatic v12 backup and FK check.
    let store = SqliteStore::open(&db).unwrap();
    assert_eq!(user_version(&db), 16);
    let backups = support::files_in(&db.parent().unwrap().join("backups"));
    assert!(
        backups.iter().any(|b| b
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("brot-v12-")),
        "{backups:?}"
    );

    let conn = Connection::open(&db).unwrap();
    // Group A rekeyed in place.
    let (k1, j1): (String, String) = conn
        .query_row(
            "SELECT locator_key, locator_json FROM objects WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(k1, "pr:https://github.com/acme/solo/pull/9");
    assert_eq!(j1, r#"{"url":"https://github.com/acme/solo/pull/9"}"#);

    // Group B merged into obj_2 (lowest id); obj_3 deleted; earliest created_at,
    // keep status, and cleared needs_validation preserved.
    let obj3_exists: i64 = conn
        .query_row("SELECT count(*) FROM objects WHERE id = 3", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(obj3_exists, 0);
    let (k2, st2, nv2, cr2): (String, String, i64, String) = conn
        .query_row(
            "SELECT locator_key, status, needs_validation, created_at FROM objects WHERE id = 2",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(k2, "pr:https://github.com/acme/dup/pull/7");
    assert_eq!(st2, "keep");
    assert_eq!(nv2, 0);
    assert_eq!(cr2, "2026-10-31T00:00:00.000Z");

    // Child rows repointed, self-link and self-blocker dropped, duplicate link deduped.
    let regs_on_2: i64 = conn
        .query_row(
            "SELECT count(*) FROM registrations WHERE object_id = 2",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(regs_on_2, 2);
    let notes_on_2: i64 = conn
        .query_row("SELECT count(*) FROM notes WHERE object_id = 2", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(notes_on_2, 1);
    let links: Vec<(i64, i64, String)> = {
        let mut s = conn
            .prepare("SELECT src, dst, created_at FROM object_links ORDER BY src, dst")
            .unwrap();
        s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(links, vec![(1, 2, "2026-11-01T00:00:00.000Z".to_owned())]);
    let pr_blk_ref: String = conn
        .query_row("SELECT reference FROM blockers WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(pr_blk_ref, "https://github.com/acme/solo/pull/9");
    let self_blk: i64 = conn
        .query_row("SELECT count(*) FROM blockers WHERE id = 2", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(self_blk, 0, "self-blocking object-cleaned row dropped");
    let repointed_blk_ref: String = conn
        .query_row("SELECT reference FROM blockers WHERE id = 3", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(repointed_blk_ref, "obj_2");
    let act_oid: i64 = conn
        .query_row("SELECT object_id FROM action_log WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(act_oid, 2);

    // `action_log_no_update` trigger was restored and still blocks raw updates.
    assert!(
        conn.execute("UPDATE action_log SET detail = '{}' WHERE id = 1", [])
            .is_err()
    );

    // Group C (claimed collision) stayed untouched.
    let k4: String = conn
        .query_row("SELECT locator_key FROM objects WHERE id = 4", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(k4, "pr:https://github.com/Acme/Busy/pull/5");

    // `meta['rekey.v14']` summary recorded, and `id_floor.objects >= 3`.
    let summary: serde_json::Value = serde_json::from_str(
        &conn
            .query_row("SELECT value FROM meta WHERE key = 'rekey.v14'", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        summary,
        serde_json::json!({
            "rekeyed": 1,
            "merged": 1,
            "skipped_collisions": 1,
            "blockers_updated": 1,
        })
    );
    let floor: i64 = conn
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'id_floor.objects'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(floor >= 3, "floor={floor}");

    // Doctor reports the skipped claimed collision's non-canonical PR key.
    let types = bitrot_sanitation_core::types::builtin_registry();
    let fs = bitrot_sanitation_core::fakes::FakeFs::new();
    let git = bitrot_sanitation_core::fakes::FakeGit::new();
    let clock = bitrot_sanitation_core::fakes::FixedClock::default_start();
    let host = bitrot_sanitation_core::service::HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.10.0".to_owned(),
    };
    let svc = bitrot_sanitation_core::service::Services {
        store: &store,
        types: &types,
        ports: bitrot_sanitation_core::ports::Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    };
    let forge = bitrot_sanitation_core::fakes::FakeForge::new();
    let liveness = bitrot_sanitation_core::fakes::FakeLiveness::new();
    let hc = bitrot_sanitation_core::fakes::FakeHarnessConfig::new();
    let doc = svc
        .doctor(
            &bitrot_sanitation_core::context::Caller {
                session: None,
                source: bitrot_sanitation_core::model::Source::Human,
            },
            &bitrot_sanitation_core::service::DoctorRequest {
                checks: bitrot_sanitation_core::service::NO_CHECKS,
                scope: bitrot_sanitation_core::service::Scope::All,
                object: None,
                types: Vec::new(),
                fix: false,
                discover: false,
                evaluate: false,
                stale_after: bitrot_sanitation_core::service::DEFAULT_STALE_AFTER,
                forge: &forge,
                liveness: &liveness,
                warn: &|_| {},
                database: bitrot_sanitation_core::service::DatabaseCheck::new(
                    db.display().to_string(),
                    None,
                    bitrot_sanitation_core::service::SchemaCheck {
                        found: 13,
                        latest: 13,
                        state: bitrot_sanitation_core::service::SchemaState::Current,
                    },
                ),
                harness_config: &hc,
                scoped: false,
                clean: None,
                assume_lost: None,
                reconcile: None,
            },
        )
        .unwrap();
    let obj4 = doc
        .objects
        .iter()
        .find(|o| o.id == bitrot_sanitation_core::model::ObjectId(4))
        .unwrap();
    assert!(
        obj4.notes
            .iter()
            .any(|n| n.contains("non-canonical PR locator key")),
        "{:?}",
        obj4.notes
    );
}

/// Legacy v12 export with mixed-case / colliding PRs imports cleanly into a
/// fresh v13 database, rekeying and merging duplicates before insert.
#[test]
fn importing_a_v12_export_rekeys_and_merges_legacy_prs() {
    let to_db = support::fresh_db("v12-import-rekey");
    let store = SqliteStore::open(&to_db).unwrap();
    let types = bitrot_sanitation_core::types::builtin_registry();
    let fs = bitrot_sanitation_core::fakes::FakeFs::new();
    let git = bitrot_sanitation_core::fakes::FakeGit::new();
    let clock = bitrot_sanitation_core::fakes::FixedClock::default_start();
    let host = bitrot_sanitation_core::service::HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.10.0".to_owned(),
    };
    let svc = bitrot_sanitation_core::service::Services {
        store: &store,
        types: &types,
        ports: bitrot_sanitation_core::ports::Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    };
    let dump = bitrot_sanitation_core::dbio::Dump::from_json(
        serde_json::json!({
            "format": "brot-export",
            "format_version": 1,
            "schema_version": 12,
            "brot_version": "0.10.0",
            "exported_at": "2026-11-12T00:00:00.000Z",
            "machine_id": "old-machine",
            "tables": {
                "meta": [],
                "sessions": [{
                    "id": 1,
                    "harness": "claude-code",
                    "harness_session_id": "s-1",
                    "start_source": "startup",
                    "liveness": "active",
                    "started_at": "2026-11-01T00:00:00.000Z"
                }],
                "objects": [
                    {
                        "id": 1,
                        "type": "pr",
                        "subtype": null,
                        "locator_key": "pr:HTTPS://GitHub.com/Acme/App/pull/0042/files",
                        "locator_json": "{\"url\":\"HTTPS://GitHub.com/Acme/App/pull/0042/files\"}",
                        "status": "active",
                        "orphaned": 0,
                        "needs_validation": 1,
                        "status_checked_at": "2026-11-01T00:00:00.000Z",
                        "status_reason": "registered",
                        "created_at": "2026-11-01T00:00:00.000Z",
                        "updated_at": "2026-11-01T00:00:00.000Z"
                    },
                    {
                        "id": 2,
                        "type": "pr",
                        "subtype": null,
                        "locator_key": "pr:https://github.com/acme/app/pull/42",
                        "locator_json": "{\"url\":\"https://github.com/acme/app/pull/42\"}",
                        "status": "active",
                        "orphaned": 0,
                        "needs_validation": 0,
                        "status_checked_at": "2026-11-02T00:00:00.000Z",
                        "status_reason": "registered",
                        "created_at": "2026-11-02T00:00:00.000Z",
                        "updated_at": "2026-11-02T00:00:00.000Z"
                    }
                ],
                "registrations": [
                    {
                        "id": 1,
                        "object_id": 1,
                        "session_id": 1,
                        "source": "hook",
                        "origin": "post-tool-use:gh-pr-create",
                        "created_at": "2026-11-01T00:00:00.000Z"
                    },
                    {
                        "id": 2,
                        "object_id": 2,
                        "session_id": 1,
                        "source": "human",
                        "origin": "argv:brot object register",
                        "created_at": "2026-11-02T00:00:00.000Z"
                    }
                ]
            }
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();

    let report = svc
        .db_import(
            &bitrot_sanitation_core::context::Caller {
                session: None,
                source: bitrot_sanitation_core::model::Source::Human,
            },
            &dump,
        )
        .unwrap();
    assert_eq!(report.rows["objects"], 1, "merged into one PR object");
    assert_eq!(report.rows["registrations"], 2, "both registrations kept");

    let objs = bitrot_sanitation_core::store::read(&store, |r| r.objects(None)).unwrap();
    assert_eq!(objs.len(), 1);
    assert_eq!(objs[0].id, bitrot_sanitation_core::model::ObjectId(1));
    assert_eq!(
        objs[0].locator_key,
        "pr:https://github.com/acme/app/pull/42"
    );
    assert!(!objs[0].needs_validation);

    // Imported hook registration must NOT be coalesced with a local hook repeat
    // (provenance boundary: imported vs local).
    let hook_caller = bitrot_sanitation_core::context::Caller {
        session: Some(bitrot_sanitation_core::context::SessionRef::Harness(
            bitrot_sanitation_core::model::Harness::ClaudeCode,
            "s-1".to_owned(),
        )),
        source: bitrot_sanitation_core::model::Source::Hook,
    };
    let pr_req = bitrot_sanitation_core::service::RegisterRequest {
        type_key: "pr".to_owned(),
        raw: bitrot_sanitation_core::types::RawLocator::new(
            "https://github.com/acme/app/pull/42",
            std::path::PathBuf::from("/"),
        ),
        origin: "post-tool-use:gh-pr-create".to_owned(),
        note: None,
        blockers: Vec::new(),
    };
    let local1 = svc.register(&hook_caller, &pr_req).unwrap();
    assert!(
        !local1.deduplicated,
        "must not coalesce into imported hook registration"
    );
    assert_eq!(local1.object.registrations, 3);
    let local2 = svc.register(&hook_caller, &pr_req).unwrap();
    assert!(
        local2.deduplicated,
        "second local repeat coalesces into the local hook registration"
    );
    assert_eq!(local2.registration, local1.registration);
    assert_eq!(local2.object.registrations, 3);
}

/// Helper: seed a v12 database from fresh v14 schema minus `UNDO_V14` + `UNDO_V13`.
fn fresh_v12_db(label: &str) -> support::TempDb {
    let db = support::fresh_db(label);
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(UNDO_V14).unwrap();
    conn.execute_batch(UNDO_V13).unwrap();
    conn.execute_batch("PRAGMA user_version = 12;").unwrap();
    db
}

/// Helper: seed a v13 (DeepSeek Harness) database from fresh v14 schema minus `UNDO_V14`.
fn fresh_v13_db(label: &str) -> support::TempDb {
    let db = support::fresh_db(label);
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch(UNDO_V15).unwrap();
    conn.execute_batch(UNDO_V14).unwrap();
    conn.execute_batch("PRAGMA user_version = 13;").unwrap();
    db
}

/// F01 (Blocker): colliding PR merge MUST NOT clear `needs_validation` on a
/// live hook-only alias simply because a terminal auto-closed hook-only alias
/// had `needs_validation = 0`. Tested in BOTH winner-ID orderings across
/// SQLite upgrade, SQLite `db_import`, and `InMemoryStore` `db_import`.
#[test]
fn v13_collision_merge_never_drops_mandatory_hook_validation() {
    use bitrot_sanitation_core::context::Caller;
    use bitrot_sanitation_core::dbio::Dump;
    use bitrot_sanitation_core::fakes::{FakeFs, FakeGit, FixedClock};
    use bitrot_sanitation_core::model::{ObjectId, Source, Status};
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::service::{HostFacts, Services};
    use bitrot_sanitation_core::store::{InMemoryStore, read};

    for (label, live_id, term_id) in [
        ("live-wins-id", 1_i64, 2_i64),
        ("term-wins-id", 2_i64, 1_i64),
    ] {
        // 1. SQLite v12 -> v13 migration upgrade path.
        let db = fresh_v12_db(&format!("v13-f01-mig-{label}"));
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(&format!(
                "INSERT INTO sessions (id, harness, harness_session_id, liveness, started_at) \
                 VALUES (1, 'claude-code', 's-1', 'active', '2026-11-01T00:00:00.000Z');
                 INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned, \
                   needs_validation, status_checked_at, status_reason, created_at, updated_at) \
                 VALUES ({live_id}, 'pr', 'pr:https://github.com/Acme/Repo/pull/7', \
                   '{{\"url\":\"https://github.com/Acme/Repo/pull/7\"}}', 'active', 0, 1, \
                   '2026-11-01T00:00:00.000Z', 'registered', \
                   '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z');
                 INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned, \
                   needs_validation, status_checked_at, status_reason, created_at, updated_at, \
                   close_verified, close_rule, close_prior_status, close_bypass) \
                 VALUES ({term_id}, 'pr', 'pr:https://github.com/acme/repo/pull/7', \
                   '{{\"url\":\"https://github.com/acme/repo/pull/7\"}}', 'cleaned', 0, 0, \
                   '2026-11-02T00:00:00.000Z', 'auto-closed by hook (X201)', \
                   '2026-11-02T00:00:00.000Z', '2026-11-02T00:00:00.000Z', \
                   'unverified', 'X201', 'active', 0);
                 INSERT INTO registrations (id, object_id, session_id, source, origin, created_at) \
                 VALUES (1, {live_id}, 1, 'hook', 'post-tool-use:gh-pr-create', '2026-11-01T00:00:00.000Z');
                 INSERT INTO registrations (id, object_id, session_id, source, origin, created_at) \
                 VALUES (2, {term_id}, 1, 'hook', 'post-tool-use:gh-pr-create', '2026-11-02T00:00:00.000Z');"
            ))
            .unwrap();
        }
        let store = SqliteStore::open(&db).unwrap();
        let objs = read(&store, |r| r.objects(None)).unwrap();
        assert_eq!(objs.len(), 1, "{label}");
        assert_eq!(objs[0].id, ObjectId(1), "{label}");
        assert_eq!(objs[0].status, Status::Active, "{label}");
        assert!(
            objs[0].needs_validation,
            "{label}: terminal hook auto-close MUST NOT clear needs_validation on live hook-only PR"
        );
        assert!(objs[0].close.is_empty(), "{label}");

        // 2. Equivalent v12 export imported into BOTH SqliteStore and InMemoryStore.
        let dump = Dump::from_json(
            serde_json::json!({
                "format": "brot-export",
                "format_version": 1,
                "schema_version": 12,
                "brot_version": "0.9.0",
                "exported_at": "2026-11-03T00:00:00.000Z",
                "machine_id": "src-m",
                "tables": {
                    "sessions": [{
                        "id": 1, "harness": "claude-code", "harness_session_id": "s-1",
                        "liveness": "active", "started_at": "2026-11-01T00:00:00.000Z"
                    }],
                    "objects": [
                        {
                            "id": live_id, "type": "pr", "subtype": null,
                            "locator_key": "pr:https://github.com/Acme/Repo/pull/7",
                            "locator_json": "{\"url\":\"https://github.com/Acme/Repo/pull/7\"}",
                            "status": "active", "orphaned": 0, "needs_validation": 1,
                            "status_checked_at": "2026-11-01T00:00:00.000Z",
                            "status_reason": "registered",
                            "created_at": "2026-11-01T00:00:00.000Z",
                            "updated_at": "2026-11-01T00:00:00.000Z"
                        },
                        {
                            "id": term_id, "type": "pr", "subtype": null,
                            "locator_key": "pr:https://github.com/acme/repo/pull/7",
                            "locator_json": "{\"url\":\"https://github.com/acme/repo/pull/7\"}",
                            "status": "cleaned", "orphaned": 0, "needs_validation": 0,
                            "status_checked_at": "2026-11-02T00:00:00.000Z",
                            "status_reason": "auto-closed by hook (X201)",
                            "created_at": "2026-11-02T00:00:00.000Z",
                            "updated_at": "2026-11-02T00:00:00.000Z",
                            "close_verified": "unverified", "close_rule": "X201",
                            "close_prior_status": "active", "close_bypass": 0
                        }
                    ],
                    "registrations": [
                        {
                            "id": 1, "object_id": live_id, "session_id": 1,
                            "source": "hook", "origin": "post-tool-use:gh-pr-create",
                            "created_at": "2026-11-01T00:00:00.000Z"
                        },
                        {
                            "id": 2, "object_id": term_id, "session_id": 1,
                            "source": "hook", "origin": "post-tool-use:gh-pr-create",
                            "created_at": "2026-11-02T00:00:00.000Z"
                        }
                    ]
                }
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();

        let fs = FakeFs::new();
        let git = FakeGit::new();
        let clock = FixedClock::default_start();
        let types = bitrot_sanitation_core::types::builtin_registry();
        let host = HostFacts {
            hostname: "h".to_owned(),
            os_user: "u".to_owned(),
            brot_version: "0.10.0".to_owned(),
        };
        let human = Caller {
            session: None,
            source: Source::Human,
        };

        // Import into SQLiteStore.
        let sql_imp_db = support::fresh_db(&format!("v13-f01-sqlimp-{label}"));
        let sql_imp = SqliteStore::open(&sql_imp_db).unwrap();
        let mut dump_sql = dump.clone();
        dump_sql.schema_version = 12;
        let svc_sql = Services {
            store: &sql_imp,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        svc_sql.db_import(&human, &dump_sql).unwrap();
        let sql_objs = read(&sql_imp, |r| r.objects(None)).unwrap();
        assert_eq!(sql_objs.len(), 1);
        assert!(
            sql_objs[0].needs_validation,
            "SQLite import {label}: needs_validation must remain true"
        );

        // Import into InMemoryStore (reports current schema v16).
        let mem = InMemoryStore::new();
        let dump_mem = dump;
        let svc_mem = Services {
            store: &mem,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        svc_mem.db_import(&human, &dump_mem).unwrap();
        let mem_objs = read(&mem, |r| r.objects(None)).unwrap();
        assert_eq!(mem_objs.len(), 1);
        assert!(
            mem_objs[0].needs_validation,
            "InMemoryStore import {label}: needs_validation must remain true"
        );
        // Cleanup check: `object_validate` is required while `needs_validation` is true.
        assert_eq!(mem_objs[0].status, Status::Active);
    }
}

/// F02 + F03: self-blocking `object-cleaned` blocker with highest ID raises
/// `id_floor.blockers`; bare numeric `"2"` reference is parsed via
/// `ObjectId::from_str`; and a previously `satisfied` `object-cleaned` blocker
/// pointing at a merged PR whose winner becomes `active` (or `cleaned unverified`)
/// is reopened to `open` and flips its `active`/`ready` dependent to `blocked`.
#[test]
fn v13_collision_merge_retires_blocker_floor_and_reopens_stale_satisfied_blockers() {
    use bitrot_sanitation_core::context::Caller;
    use bitrot_sanitation_core::dbio::Dump;
    use bitrot_sanitation_core::fakes::{FakeFs, FakeGit, FixedClock};
    use bitrot_sanitation_core::model::{
        BlockerId, BlockerKind, BlockerState, NewBlocker, ObjectId, Source, Status,
    };
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::service::{HostFacts, Services};
    use bitrot_sanitation_core::store::{InMemoryStore, read, write};

    // Seed v12 DB:
    // - obj_1: PR Acme/Repo/pull/7 (active)
    // - obj_2: PR acme/repo/pull/7 (cleaned, verified)
    // - obj_3: file /w/dep (active), blocked by blk_1 (`object-cleaned`, bare ref `"2"`, `satisfied`)
    // - blk_5 (highest blocker ID!): obj_1 blocked by `object-cleaned` bare ref `"2"` (becomes self-blocker!)
    let db = fresh_v12_db("v13-f02-f03-mig");
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned, \
               needs_validation, status_checked_at, status_reason, created_at, updated_at) \
             VALUES (1, 'pr', 'pr:https://github.com/Acme/Repo/pull/7', \
               '{\"url\":\"https://github.com/Acme/Repo/pull/7\"}', 'active', 0, 0, \
               '2026-11-01T00:00:00.000Z', 'registered', \
               '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z');
             INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned, \
               needs_validation, status_checked_at, status_reason, created_at, updated_at) \
             VALUES (2, 'pr', 'pr:https://github.com/acme/repo/pull/7', \
               '{\"url\":\"https://github.com/acme/repo/pull/7\"}', 'cleaned', 0, 0, \
               '2026-11-02T00:00:00.000Z', 'marked cleaned', \
               '2026-11-02T00:00:00.000Z', '2026-11-02T00:00:00.000Z');
             INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned, \
               needs_validation, status_checked_at, status_reason, created_at, updated_at) \
             VALUES (3, 'file', 'file:/w/dep', '{\"path\":\"/w/dep\"}', 'active', 0, 0, \
               '2026-11-02T00:00:00.000Z', 'blocker satisfied', \
               '2026-11-01T00:00:00.000Z', '2026-11-02T00:00:00.000Z');
             INSERT INTO blockers (id, object_id, kind, condition, reference, state, \
               last_result, last_evaluated_at, created_at) \
             VALUES (1, 3, 'checked', 'object-cleaned', '2', 'satisfied', 'true', \
               '2026-11-02T00:00:00.000Z', '2026-11-01T00:00:00.000Z');
             INSERT INTO blockers (id, object_id, kind, condition, reference, state, created_at) \
             VALUES (5, 1, 'checked', 'object-cleaned', '2', 'open', '2026-11-01T00:00:00.000Z');",
        )
        .unwrap();
    }

    let store = SqliteStore::open(&db).unwrap();
    // F02: self-blocker blk_5 was deleted and id_floor.blockers >= 5.
    assert_eq!(
        read(&store, |r| r.meta_get("id_floor.blockers"))
            .unwrap()
            .as_deref(),
        Some("5")
    );
    let next_blk = write(&store, |tx| {
        tx.insert_blocker(
            ObjectId(3),
            &NewBlocker {
                kind: BlockerKind::Agent,
                condition: None,
                reference: None,
                text: Some("after merge".to_owned()),
            },
            None,
            "2026-11-03T00:00:00.000Z",
        )
    })
    .unwrap();
    assert_eq!(next_blk, BlockerId(6), "deleted blk_5 must never be reused");

    // F03: blk_1 remapped from bare `"2"` to `"obj_1"`, reopened to `open`,
    // last_result cleared, and obj_3 flipped from `active` to `blocked`!
    let blk1 = read(&store, |r| r.blocker(BlockerId(1))).unwrap().unwrap();
    assert_eq!(blk1.reference.as_deref(), Some("obj_1"));
    assert_eq!(blk1.state, BlockerState::Open);
    assert_eq!(blk1.last_result, None);
    assert_eq!(blk1.last_evaluated_at, None);
    let obj3 = read(&store, |r| r.object(ObjectId(3))).unwrap().unwrap();
    assert_eq!(obj3.status, Status::Blocked);
    assert!(obj3.revision >= 1);

    // Verify identical behavior through `db_import` into InMemoryStore (including
    // `id_floor.blockers` survival on export -> import).
    let dump = Dump::from_json(
        serde_json::json!({
            "format": "brot-export",
            "format_version": 1,
            "schema_version": 12,
            "brot_version": "0.9.0",
            "exported_at": "2026-11-03T00:00:00.000Z",
            "machine_id": "src-m",
            "tables": {
                "objects": [
                    {
                        "id": 1, "type": "pr", "subtype": null,
                        "locator_key": "pr:https://github.com/Acme/Repo/pull/7",
                        "locator_json": "{\"url\":\"https://github.com/Acme/Repo/pull/7\"}",
                        "status": "active", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-01T00:00:00.000Z",
                        "status_reason": "registered",
                        "created_at": "2026-11-01T00:00:00.000Z",
                        "updated_at": "2026-11-01T00:00:00.000Z"
                    },
                    {
                        "id": 2, "type": "pr", "subtype": null,
                        "locator_key": "pr:https://github.com/acme/repo/pull/7",
                        "locator_json": "{\"url\":\"https://github.com/acme/repo/pull/7\"}",
                        "status": "cleaned", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-02T00:00:00.000Z",
                        "status_reason": "marked cleaned",
                        "created_at": "2026-11-02T00:00:00.000Z",
                        "updated_at": "2026-11-02T00:00:00.000Z"
                    },
                    {
                        "id": 3, "type": "file", "subtype": null,
                        "locator_key": "file:/w/dep", "locator_json": "{\"path\":\"/w/dep\"}",
                        "status": "ready", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-02T00:00:00.000Z",
                        "status_reason": "ready",
                        "created_at": "2026-11-01T00:00:00.000Z",
                        "updated_at": "2026-11-02T00:00:00.000Z"
                    }
                ],
                "blockers": [
                    {
                        "id": 1, "object_id": 3, "kind": "checked",
                        "condition": "object-cleaned", "reference": "2",
                        "state": "satisfied", "last_result": "true",
                        "last_evaluated_at": "2026-11-02T00:00:00.000Z",
                        "created_at": "2026-11-01T00:00:00.000Z"
                    },
                    {
                        "id": 5, "object_id": 1, "kind": "checked",
                        "condition": "object-cleaned", "reference": "2",
                        "state": "open", "created_at": "2026-11-01T00:00:00.000Z"
                    }
                ]
            }
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    let mem = InMemoryStore::new();
    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::default_start();
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.10.0".to_owned(),
    };
    let svc = Services {
        store: &mem,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    };
    svc.db_import(
        &Caller {
            session: None,
            source: Source::Human,
        },
        &dump,
    )
    .unwrap();
    let m_blk1 = read(&mem, |r| r.blocker(BlockerId(1))).unwrap().unwrap();
    assert_eq!(m_blk1.reference.as_deref(), Some("obj_1"));
    assert_eq!(m_blk1.state, BlockerState::Open);
    assert_eq!(
        read(&mem, |r| r.object(ObjectId(3)))
            .unwrap()
            .unwrap()
            .status,
        Status::Blocked
    );
    let m_next = write(&mem, |tx| {
        tx.insert_blocker(
            ObjectId(3),
            &NewBlocker {
                kind: BlockerKind::Agent,
                condition: None,
                reference: None,
                text: Some("after import".to_owned()),
            },
            None,
            "2026-11-03T00:00:00.000Z",
        )
    })
    .unwrap();
    assert_eq!(m_next, BlockerId(6));
}

/// F04: when migration v13 skips a protected PR collision where NEITHER alias
/// holds the canonical lowercase key, runtime `register` refuses creating a
/// 3rd alias (`BROT508`), `guard::match_store` protects both aliases, and
/// `doctor` reports actionable remediation.
#[test]
fn v13_protected_collision_without_canonical_sibling_stays_safe_at_runtime() {
    use bitrot_sanitation_core::config::Config;
    use bitrot_sanitation_core::context::Caller;
    use bitrot_sanitation_core::fakes::{FakeForge, FakeFs, FakeGit, FixedClock};
    use bitrot_sanitation_core::model::{ObjectId, Source};
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::recognize::{DeleteCall, recognize_deletes_with_config};
    use bitrot_sanitation_core::service::{
        DoctorRequest, HostFacts, RegisterRequest, Scope, Services,
    };
    use bitrot_sanitation_core::store::read;
    use bitrot_sanitation_core::types::RawLocator;

    let db = fresh_v12_db("v13-f04-protected");
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned, \
               needs_validation, status_checked_at, status_reason, created_at, updated_at) \
             VALUES (1, 'pr', 'pr:https://github.com/Acme/Repo/pull/7', \
               '{\"url\":\"https://github.com/Acme/Repo/pull/7\"}', 'cleaning', 0, 0, \
               '2026-11-01T00:00:00.000Z', 'claiming', \
               '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z');
             INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned, \
               needs_validation, status_checked_at, status_reason, created_at, updated_at) \
             VALUES (2, 'pr', 'pr:https://github.com/ACME/REPO/pull/7', \
               '{\"url\":\"https://github.com/ACME/REPO/pull/7\"}', 'active', 0, 0, \
               '2026-11-02T00:00:00.000Z', 'registered', \
               '2026-11-02T00:00:00.000Z', '2026-11-02T00:00:00.000Z');
             INSERT INTO clean_claims (object_id, leader_id, prior_status, prior_reason, created_at) \
             VALUES (1, 1, 'active', 'registered', '2026-11-01T00:00:00.000Z');",
        )
        .unwrap();
    }

    let store = SqliteStore::open(&db).unwrap();
    let objs = read(&store, |r| r.objects(None)).unwrap();
    assert_eq!(objs.len(), 2, "protected collision was skipped");

    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::default_start();
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.10.0".to_owned(),
    };
    let svc = Services {
        store: &store,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    };

    // 1. Registering the canonical URL MUST be refused (BROT508), never creating obj_3!
    let err = svc
        .register(
            &Caller {
                session: None,
                source: Source::Human,
            },
            &RegisterRequest {
                type_key: "pr".to_owned(),
                raw: RawLocator::new(
                    "https://github.com/acme/repo/pull/7",
                    std::path::PathBuf::from("/"),
                ),
                origin: "argv:test".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
        )
        .expect_err("must refuse registering over skipped protected collision");
    assert_eq!(err.code, ErrorCode::CleanClaimRefused);
    assert_eq!(
        read(&store, |r| r.objects(None)).unwrap().len(),
        2,
        "must NOT create a 3rd object"
    );

    // 2. Guard protects BOTH non-canonical aliases when closing the canonical PR!
    let mut cfg = Config::default();
    cfg.guard.mode = bitrot_sanitation_core::config::GuardMode::Block;
    let targets = recognize_deletes_with_config(
        &DeleteCall {
            command: "gh pr close https://github.com/acme/repo/pull/7",
            cwd: Some(std::path::Path::new("/")),
            home: None,
            git_env: false,
        },
        &cfg,
    );
    let prepared = bitrot_sanitation_core::service::guard::prepare(
        &targets,
        &cfg,
        None,
        &types,
        &Ports { fs: &fs, git: &git },
    );
    let matched = read(&store, |r| {
        bitrot_sanitation_core::service::guard::match_store(r, &prepared)
    })
    .unwrap();
    let matched_ids: Vec<ObjectId> = matched.objects.iter().map(|o| o.id).collect();
    assert_eq!(
        matched_ids,
        vec![ObjectId(1), ObjectId(2)],
        "guard must protect every colliding non-canonical alias"
    );

    // 3. Doctor reports the non-canonical PR keys with concrete remediation guidance.
    let forge = FakeForge::default();
    let liveness = bitrot_sanitation_core::fakes::FakeLiveness::new();
    let hc = bitrot_sanitation_core::fakes::FakeHarnessConfig::new();
    let report = svc
        .doctor(
            &Caller {
                session: None,
                source: Source::Human,
            },
            &DoctorRequest {
                checks: bitrot_sanitation_core::service::NO_CHECKS,
                scope: Scope::All,
                object: None,
                types: Vec::new(),
                fix: false,
                evaluate: false,
                discover: false,
                stale_after: bitrot_sanitation_core::service::DEFAULT_STALE_AFTER,
                assume_lost: None,
                database: bitrot_sanitation_core::service::DatabaseCheck::new(
                    db.display().to_string(),
                    None,
                    bitrot_sanitation_core::service::SchemaCheck {
                        found: 13,
                        latest: 13,
                        state: bitrot_sanitation_core::service::SchemaState::Current,
                    },
                ),
                forge: &forge,
                liveness: &liveness,
                clean: None,
                harness_config: &hc,
                reconcile: None,
                scoped: false,
                warn: &|_| {},
            },
        )
        .unwrap();
    assert!(
        report.objects.iter().any(|o| {
            o.notes.iter().any(|n| {
                n.contains("non-canonical PR locator key")
                    && n.contains("brot doctor --fix")
                    && n.contains("brot db export --output-file")
                    && n.contains("brot db import --file")
            })
        }),
        "doctor notes must include runnable remediation: {:?}",
        report.objects
    );

    // T09 + T12: cleaning an already-Cleaned legacy alias returns the normal
    // terminal-status refusal (`BROT503`), not a live collision refusal (`BROT508`);
    // and doctor uses `pr_url_from_row_v14` (JSON fallback) when key is `pr:legacy`.
    let cleaned_store = bitrot_sanitation_core::store::InMemoryStore::new();
    let (live_id, cleaned_id) = bitrot_sanitation_core::store::write(&cleaned_store, |tx| {
        tx.meta_set(
            bitrot_sanitation_core::dbio::REKEY_V14_META_KEY,
            r#"{"rekeyed":0,"merged":0,"skipped_collisions":1,"blockers_updated":0}"#,
        )?;
        let live = tx.insert_object(&bitrot_sanitation_core::model::NewObject {
            type_key: "pr".to_owned(),
            subtype: None,
            locator_key: "pr:legacy".to_owned(),
            locator_json: r#"{"url":"https://github.com/acme/repo/pull/7"}"#.to_owned(),
            status: bitrot_sanitation_core::model::Status::Active,
            needs_validation: false,
            status_reason: "live".to_owned(),
            now: "2026-11-01T00:00:00.000Z".to_owned(),
            planes: bitrot_sanitation_core::model::ObjectPlanes::ephemeral_unknown(),
        })?;
        let cleaned = tx.insert_object(&bitrot_sanitation_core::model::NewObject {
            type_key: "pr".to_owned(),
            subtype: None,
            locator_key: "pr:https://github.com/Acme/Repo/pull/7".to_owned(),
            locator_json: r#"{"url":"https://github.com/Acme/Repo/pull/7"}"#.to_owned(),
            status: bitrot_sanitation_core::model::Status::Cleaned,
            needs_validation: false,
            status_reason: "already cleaned".to_owned(),
            now: "2026-11-02T00:00:00.000Z".to_owned(),
            planes: bitrot_sanitation_core::model::ObjectPlanes::for_initial_status(
                bitrot_sanitation_core::model::Status::Cleaned,
                "2026-11-02T00:00:00.000Z",
            ),
        })?;
        Ok((live, cleaned))
    })
    .unwrap();

    let svc2 = Services {
        store: &cleaned_store,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    };
    let human = Caller {
        session: None,
        source: Source::Human,
    };
    let doc2 = svc2
        .doctor(
            &human,
            &DoctorRequest {
                checks: bitrot_sanitation_core::service::NO_CHECKS,
                scope: Scope::All,
                object: None,
                types: Vec::new(),
                fix: false,
                evaluate: false,
                discover: false,
                stale_after: bitrot_sanitation_core::service::DEFAULT_STALE_AFTER,
                assume_lost: None,
                database: bitrot_sanitation_core::service::DatabaseCheck::new(
                    db.display().to_string(),
                    None,
                    bitrot_sanitation_core::service::SchemaCheck {
                        found: 14,
                        latest: 14,
                        state: bitrot_sanitation_core::service::SchemaState::Current,
                    },
                ),
                forge: &forge,
                liveness: &liveness,
                clean: None,
                harness_config: &hc,
                reconcile: None,
                scoped: false,
                warn: &|_| {},
            },
        )
        .unwrap();
    let live_chk = doc2.objects.iter().find(|o| o.id == live_id).unwrap();
    assert!(
        live_chk
            .notes
            .iter()
            .any(|n| n.contains("non-canonical PR locator key")),
        "T12: pr:legacy with valid URL in locator_json must get collision guidance: {:?}",
        live_chk.notes
    );
    assert!(
        !live_chk
            .notes
            .iter()
            .any(|n| n.contains("malformed PR locator key")),
        "T12: valid locator_json URL must not be reported malformed: {:?}",
        live_chk.notes
    );

    let env_clean = bitrot_sanitation_core::clean::CleanEnv {
        db_dir: std::path::PathBuf::from("/data"),
        db_file: std::path::PathBuf::from("/data/brot.db"),
        uid: 501,
        home: std::path::PathBuf::from("/home/u"),
        data_dir: std::path::PathBuf::from("/data"),
        config_paths: Vec::new(),
    };
    let forge_fx = bitrot_sanitation_core::fakes::FakeForgeEffects::new();
    let git_run = bitrot_sanitation_core::fakes::FakeGitRun::new();
    let locks = bitrot_sanitation_core::fakes::FakeLocks::new();
    let trash = bitrot_sanitation_core::fakes::FakeTrash::new();
    let signals = bitrot_sanitation_core::fakes::FakeSignals::new();
    let tokens = bitrot_sanitation_core::fakes::FixedTokens::new();
    let checkpoints = bitrot_sanitation_core::fakes::FakeCheckpoints::new();
    let clean_ports = bitrot_sanitation_core::ports::CleanPorts {
        at: &fs,
        fs: &fs,
        mounts: &fs,
        git: &git_run,
        forge: &forge_fx,
        trash: &trash,
        locks: &locks,
        signals: &signals,
        tokens: &tokens,
        checkpoints: &checkpoints,
        digest: &bitrot_sanitation_core::fakes::FakeDigest,
        env: &env_clean,
    };
    let confirm = |_: &str| Ok(true);
    let report = svc2
        .object_clean(
            &human,
            &bitrot_sanitation_core::service::CleanRequest {
                ids: &[cleaned_id],
                mode: None,
                dry_run: true,
                force: false,
                force_agent: false,
                overrides: &[],
                reason: None,
                yes: true,
                expect_plan: None,
                fail_fast: false,
                no_input: true,
                stdin_tty: false,
                config: &cfg,
                confirm: &confirm,
                forge: &forge,
                liveness: &liveness,
                caller_cwd: None,
                from_sweep: false,
                sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                human_tty_session_target: false,
            },
            &clean_ports,
        )
        .expect("unified dry-run returns Ok(CleanReport)");
    let err = report
        .exit_error()
        .expect("cleaning already-cleaned PR alias must refuse");
    assert_eq!(
        err.code,
        ErrorCode::NotCleanable,
        "T09: must keep terminal-status refusal (BROT503), not BROT508: {err:?}"
    );
}

/// F05 + F12: `db_import` rejects duplicate PKs and malformed `object_links`
/// with `BROT201` (leaving target DB empty), and terminal-only PR collisions
/// prefer verified close evidence over unverified, preserving its metadata
/// atomically.
#[test]
fn v13_import_rejects_malformed_exports_and_terminal_merge_prefers_verified() {
    use bitrot_sanitation_core::context::Caller;
    use bitrot_sanitation_core::dbio::Dump;
    use bitrot_sanitation_core::fakes::{FakeFs, FakeGit, FixedClock};
    use bitrot_sanitation_core::model::{CloseVerification, Source, Status};
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::service::{HostFacts, Services};
    use bitrot_sanitation_core::store::{InMemoryStore, read};

    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::default_start();
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.10.0".to_owned(),
    };
    let human = Caller {
        session: None,
        source: Source::Human,
    };

    // 1. F05: duplicate objects.id = 7 must fail BROT201 leaving target empty.
    let dup_pk_dump = Dump::from_json(
        serde_json::json!({
            "format": "brot-export",
            "format_version": 1,
            "schema_version": 12,
            "brot_version": "0.9.0",
            "exported_at": "2026-11-03T00:00:00.000Z",
            "machine_id": "src-m",
            "tables": {
                "objects": [
                    {
                        "id": 7, "type": "pr", "subtype": null,
                        "locator_key": "pr:https://github.com/Acme/Repo/pull/7",
                        "locator_json": "{\"url\":\"https://github.com/Acme/Repo/pull/7\"}",
                        "status": "active", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-01T00:00:00.000Z",
                        "status_reason": "registered",
                        "created_at": "2026-11-01T00:00:00.000Z",
                        "updated_at": "2026-11-01T00:00:00.000Z"
                    },
                    {
                        "id": 7, "type": "pr", "subtype": null,
                        "locator_key": "pr:https://github.com/acme/repo/pull/7",
                        "locator_json": "{\"url\":\"https://github.com/acme/repo/pull/7\"}",
                        "status": "active", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-02T00:00:00.000Z",
                        "status_reason": "registered",
                        "created_at": "2026-11-02T00:00:00.000Z",
                        "updated_at": "2026-11-02T00:00:00.000Z"
                    }
                ]
            }
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    let mem = InMemoryStore::new();
    let svc = Services {
        store: &mem,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    };
    let err = svc.db_import(&human, &dup_pk_dump).expect_err("dup pk");
    assert_eq!(err.code, ErrorCode::Usage);
    assert!(read(&mem, |r| r.snapshot()).unwrap().is_empty());

    // 2. F12: terminal-only collision prefers verified close over newer unverified close,
    // keeping verified member's `status_checked_at` and `close_*` atomically.
    let term_dump = Dump::from_json(
        serde_json::json!({
            "format": "brot-export",
            "format_version": 1,
            "schema_version": 12,
            "brot_version": "0.9.0",
            "exported_at": "2026-11-05T00:00:00.000Z",
            "machine_id": "src-m",
            "tables": {
                "objects": [
                    {
                        "id": 1, "type": "pr", "subtype": null,
                        "locator_key": "pr:https://github.com/Acme/Repo/pull/9",
                        "locator_json": "{\"url\":\"https://github.com/Acme/Repo/pull/9\"}",
                        "status": "cleaned", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-01T10:00:00.000Z",
                        "status_reason": "reconciled: PR merged",
                        "created_at": "2026-11-01T00:00:00.000Z",
                        "updated_at": "2026-11-01T10:00:00.000Z",
                        "close_verified": "verified", "close_rule": "X202",
                        "close_prior_status": "active", "close_bypass": 0
                    },
                    {
                        "id": 2, "type": "pr", "subtype": null,
                        "locator_key": "pr:https://github.com/acme/repo/pull/9",
                        "locator_json": "{\"url\":\"https://github.com/acme/repo/pull/9\"}",
                        "status": "cleaned", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-04T10:00:00.000Z",
                        "status_reason": "auto-closed by hook (X201)",
                        "created_at": "2026-11-02T00:00:00.000Z",
                        "updated_at": "2026-11-04T10:00:00.000Z",
                        "close_verified": "unverified", "close_rule": "X201",
                        "close_prior_status": "keep", "close_bypass": 1
                    }
                ]
            }
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    let mem2 = InMemoryStore::new();
    let svc2 = Services {
        store: &mem2,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    };
    svc2.db_import(&human, &term_dump).unwrap();
    let merged = &read(&mem2, |r| r.objects(None)).unwrap()[0];
    assert_eq!(merged.status, Status::Cleaned);
    assert_eq!(merged.close.verified, Some(CloseVerification::Verified));
    assert_eq!(merged.close.rule.as_deref(), Some("X202"));
    assert!(!merged.close.bypass);
    assert_eq!(
        merged.status_checked_at, "2026-11-01T10:00:00.000Z",
        "must keep chosen verified member's status_checked_at atomically"
    );
}

/// P0 parity: identical rich v12 dataset produces identical normalized state
/// across SQLite migration, SQLite `db_import`, and `InMemoryStore` `db_import`.
#[test]
fn v13_migration_and_import_produce_identical_normalized_state() {
    use bitrot_sanitation_core::context::Caller;
    use bitrot_sanitation_core::dbio::{Dump, REKEY_V14_META_KEY};
    use bitrot_sanitation_core::fakes::{FakeFs, FakeGit, FixedClock};
    use bitrot_sanitation_core::model::Source;
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::service::{HostFacts, Services};
    use bitrot_sanitation_core::store::{InMemoryStore, read};

    let seed_sql = "
        INSERT INTO sessions (id, harness, harness_session_id, liveness, started_at)
          VALUES (1, 'claude-code', 's-1', 'active', '2026-11-01T00:00:00.000Z');
        INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
          needs_validation, status_checked_at, status_reason, created_at, updated_at)
          VALUES (1, 'pr', 'pr:https://github.com/Acme/Parity/pull/0042/files',
            '{\"url\":\"https://github.com/Acme/Parity/pull/0042/files\"}', 'active', 0, 1,
            '2026-11-01T00:00:00.000Z', 'registered',
            '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z');
        INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
          needs_validation, status_checked_at, status_reason, created_at, updated_at)
          VALUES (2, 'pr', 'pr:http://www.github.com:443/acme/parity/pull/42',
            '{\"url\":\"http://www.github.com:443/acme/parity/pull/42\"}', 'cleaned', 0, 0,
            '2026-11-02T00:00:00.000Z', 'auto-closed',
            '2026-11-02T00:00:00.000Z', '2026-11-02T00:00:00.000Z');
        INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
          needs_validation, status_checked_at, status_reason, created_at, updated_at)
          VALUES (3, 'file', 'file:/w/other', '{\"path\":\"/w/other\"}', 'cleaned', 0, 0,
            '2026-11-02T00:00:00.000Z', 'cleaned',
            '2026-11-01T00:00:00.000Z', '2026-11-02T00:00:00.000Z');
        INSERT INTO registrations (id, object_id, session_id, source, origin, created_at)
          VALUES (1, 1, 1, 'hook', 'post-tool-use:gh-pr-create', '2026-11-01T00:00:00.000Z');
        INSERT INTO registrations (id, object_id, session_id, source, origin, created_at)
          VALUES (2, 2, 1, 'hook', 'post-tool-use:gh-pr-create', '2026-11-02T00:00:00.000Z');
        INSERT INTO blockers (id, object_id, kind, condition, reference, state, created_at)
          VALUES (4, 3, 'checked', 'pr-merged-or-closed',
            'http://www.github.com:80/Acme/Parity/pull/0042/files', 'open', '2026-11-01T00:00:00.000Z');
    ";

    // Path A: SQLite v12 -> v13 migration.
    let db_mig = fresh_v12_db("v13-parity-mig");
    Connection::open(&db_mig)
        .unwrap()
        .execute_batch(seed_sql)
        .unwrap();
    let store_mig = SqliteStore::open(&db_mig).unwrap();

    // Build equivalent v12 Dump for Path B (SQLite import) & Path C (InMemoryStore import).
    let base_dump = Dump::from_json(
        serde_json::json!({
            "format": "brot-export",
            "format_version": 1,
            "schema_version": 12,
            "brot_version": "0.9.0",
            "exported_at": "2026-11-03T00:00:00.000Z",
            "machine_id": "src-m",
            "tables": {
                "sessions": [{
                    "id": 1, "harness": "claude-code", "harness_session_id": "s-1",
                    "liveness": "active", "started_at": "2026-11-01T00:00:00.000Z"
                }],
                "objects": [
                    {
                        "id": 1, "type": "pr", "subtype": null,
                        "locator_key": "pr:https://github.com/Acme/Parity/pull/0042/files",
                        "locator_json": "{\"url\":\"https://github.com/Acme/Parity/pull/0042/files\"}",
                        "status": "active", "orphaned": 0, "needs_validation": 1,
                        "status_checked_at": "2026-11-01T00:00:00.000Z",
                        "status_reason": "registered",
                        "created_at": "2026-11-01T00:00:00.000Z",
                        "updated_at": "2026-11-01T00:00:00.000Z"
                    },
                    {
                        "id": 2, "type": "pr", "subtype": null,
                        "locator_key": "pr:http://www.github.com:443/acme/parity/pull/42",
                        "locator_json": "{\"url\":\"http://www.github.com:443/acme/parity/pull/42\"}",
                        "status": "cleaned", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-02T00:00:00.000Z",
                        "status_reason": "auto-closed",
                        "created_at": "2026-11-02T00:00:00.000Z",
                        "updated_at": "2026-11-02T00:00:00.000Z"
                    },
                    {
                        "id": 3, "type": "file", "subtype": null,
                        "locator_key": "file:/w/other", "locator_json": "{\"path\":\"/w/other\"}",
                        "status": "cleaned", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-02T00:00:00.000Z",
                        "status_reason": "cleaned",
                        "created_at": "2026-11-01T00:00:00.000Z",
                        "updated_at": "2026-11-02T00:00:00.000Z"
                    }
                ],
                "registrations": [
                    {
                        "id": 1, "object_id": 1, "session_id": 1,
                        "source": "hook", "origin": "post-tool-use:gh-pr-create",
                        "created_at": "2026-11-01T00:00:00.000Z"
                    },
                    {
                        "id": 2, "object_id": 2, "session_id": 1,
                        "source": "hook", "origin": "post-tool-use:gh-pr-create",
                        "created_at": "2026-11-02T00:00:00.000Z"
                    }
                ],
                "blockers": [{
                    "id": 4, "object_id": 3, "kind": "checked",
                    "condition": "pr-merged-or-closed",
                    "reference": "http://www.github.com:80/Acme/Parity/pull/0042/files",
                    "state": "open", "created_at": "2026-11-01T00:00:00.000Z"
                }]
            }
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();

    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::default_start();
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.10.0".to_owned(),
    };
    let human = Caller {
        session: None,
        source: Source::Human,
    };

    // Path B: SQLite db_import.
    let db_imp = support::fresh_db("v13-parity-sqlimp");
    let store_sqlimp = SqliteStore::open(&db_imp).unwrap();
    Services {
        store: &store_sqlimp,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    }
    .db_import(&human, &base_dump)
    .unwrap();

    // Path C: InMemoryStore db_import.
    let mem_dump = base_dump;
    let store_mem = InMemoryStore::new();
    Services {
        store: &store_mem,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    }
    .db_import(&human, &mem_dump)
    .unwrap();

    let extract = |s: &dyn bitrot_sanitation_core::store::Store| {
        read(s, |r| {
            let objs = r.objects(None)?;
            let regs: Vec<_> = objs
                .iter()
                .flat_map(|o| r.registrations(o.id).unwrap())
                .collect();
            let blks = r.blockers(None)?;
            let floor = r.meta_get("id_floor.objects")?;
            let rekey = r.meta_get(REKEY_V14_META_KEY)?;
            Ok((objs, regs, blks, floor, rekey))
        })
        .unwrap()
    };

    let mut a = extract(&store_mig);
    let b = extract(&store_sqlimp);
    let c = extract(&store_mem);
    // ADR-0001 §2.4 item 5 Step 5: `db_import` stamps `ValidationReason::Imported`
    // on imported rows with `needs_validation = true`, whereas local in-place
    // SQLite migration leaves local pre-v15 `validation_reason = None`.
    assert_eq!(b, c, "SQLite import vs InMemoryStore import parity");
    assert_eq!(a.0[0].provenance.validation_reason, None);
    assert_eq!(
        b.0[0].provenance.validation_reason,
        Some(bitrot_sanitation_core::model::ValidationReason::Imported)
    );
    a.0[0].provenance.validation_reason =
        Some(bitrot_sanitation_core::model::ValidationReason::Imported);
    assert_eq!(a, b, "SQLite migration vs SQLite import parity");
    assert_eq!(a, c, "SQLite migration vs InMemoryStore import parity");
}

/// B01: upgrading a v13 (DeepSeek Harness) database to v14 preserves existing
/// DeepSeek sessions, adds v14 idempotency columns, sets legacy objects to
/// `lifetime = 1` (MA05), and rekeys/merges legacy PRs cleanly.
#[test]
fn a_v13_deepseek_database_upgrades_to_v14_preserving_sessions_and_rekeying_prs() {
    use bitrot_sanitation_core::model::{Harness, ObjectId};
    use bitrot_sanitation_core::store::read;

    let db = fresh_v13_db("v13-to-v14-dsh");
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "INSERT INTO sessions (id, harness, harness_session_id, start_source, started_at)
               VALUES (1, 'deepseek-harness', 'dsh-s1', 'startup', '2026-12-01T00:00:00.000Z');
             INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
               needs_validation, status_checked_at, status_reason, created_at, updated_at)
               VALUES (1, 'pr', 'pr:https://WWW.GitHub.com:443/Acme/Dsh/pull/0007/files',
                 '{\"url\":\"https://WWW.GitHub.com:443/Acme/Dsh/pull/0007/files\"}',
                 'active', 0, 1, '2026-12-01T00:00:00.000Z', 'registered',
                 '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');
             INSERT INTO registrations (id, object_id, session_id, source, origin, created_at)
               VALUES (1, 1, 1, 'hook', 'tool-after:shell.gh-pr-create', '2026-12-01T00:00:00.000Z');",
        )
        .unwrap();
    }

    let store = SqliteStore::open(&db).unwrap();
    assert_eq!(user_version(&db), 16);
    let (sessions, obj, regs) = read(&store, |r| {
        Ok((
            r.sessions()?,
            r.object(ObjectId(1))?.unwrap(),
            r.registrations(ObjectId(1))?,
        ))
    })
    .unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].harness, Harness::DeepSeekHarness);
    assert_eq!(obj.locator_key, "pr:https://github.com/acme/dsh/pull/7");
    assert_eq!(
        obj.lifetime, 1,
        "MA05: legacy pre-v14 objects start at lifetime 1"
    );
    assert_eq!(regs.len(), 1);
    assert_eq!(
        regs[0].lifetime, 0,
        "MA05: legacy pre-v14 registrations stay at lifetime 0"
    );
    assert_eq!(regs[0].seen_count, 1);
}

/// B02: Terminal alias with affirmative `human` registration + `validate`
/// action MUST NOT clear `needs_validation` on a live hook-only alias, AND
/// `object_clean` ACTUALLY REFUSES (`BROT503`) until `object_validate` runs!
#[test]
fn v14_b02_terminal_human_evidence_never_clears_live_validation_and_clean_refuses_until_validate() {
    use bitrot_sanitation_core::clean::CleanEnv;
    use bitrot_sanitation_core::config::Config;
    use bitrot_sanitation_core::context::Caller;
    use bitrot_sanitation_core::fakes::{
        FakeCheckpoints, FakeForge, FakeForgeEffects, FakeFs, FakeGit, FakeGitRun, FakeLiveness,
        FakeLocks, FakeSignals, FakeTrash, FixedClock, FixedTokens,
    };
    use bitrot_sanitation_core::model::{ObjectId, Source};
    use bitrot_sanitation_core::ports::{CleanPorts, Ports, PrState};
    use bitrot_sanitation_core::service::{CleanRequest, HostFacts, Services};
    use bitrot_sanitation_core::store::read;

    let db = fresh_v13_db("v14-b02-clean");
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "INSERT INTO sessions (id, harness, harness_session_id, start_source, started_at)
               VALUES (1, 'claude-code', 's-b02', 'startup', '2026-11-01T00:00:00.000Z');
             INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
               needs_validation, status_checked_at, status_reason, created_at, updated_at)
               VALUES (1, 'pr', 'pr:https://github.com/Acme/B02/pull/9',
                 '{\"url\":\"https://github.com/Acme/B02/pull/9\"}', 'active', 0, 1,
                 '2026-11-01T00:00:00.000Z', 'registered',
                 '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z');
             INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
               needs_validation, status_checked_at, status_reason, created_at, updated_at)
               VALUES (2, 'pr', 'pr:https://github.com/acme/b02/pull/9',
                 '{\"url\":\"https://github.com/acme/b02/pull/9\"}', 'cleaned', 0, 0,
                 '2026-11-02T00:00:00.000Z', 'cleaned',
                 '2026-11-02T00:00:00.000Z', '2026-11-02T00:00:00.000Z');
             INSERT INTO registrations (id, object_id, session_id, source, origin, created_at)
               VALUES (1, 1, 1, 'hook', 'post-tool-use:gh-pr-create', '2026-11-01T00:00:00.000Z');
             INSERT INTO registrations (id, object_id, session_id, source, origin, created_at)
               VALUES (2, 2, 1, 'human', 'argv:brot object register', '2026-11-02T00:00:00.000Z');
             INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust,
               hostname, machine_id, os_user, brot_version, detail)
               VALUES (1, '2026-11-02T00:00:00.000Z', 'validate', 2, 1, 'claude-code', 'human',
                 'h', 'm', 'u', '0.11.0', '{}');",
        )
        .unwrap();
    }

    let store = SqliteStore::open(&db).unwrap();
    let winner = read(&store, |r| r.object(ObjectId(1))).unwrap().unwrap();
    assert!(
        winner.needs_validation,
        "B02: terminal human + validate evidence MUST NOT clear needs_validation on live hook alias"
    );

    let fs = FakeFs::new();
    fs.dir(db.parent().unwrap()).file(&db);
    let git = FakeGit::new();
    let clock = FixedClock::default_start();
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.12.0".to_owned(),
    };
    let svc = Services {
        store: &store,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    };
    // P36 Q1 allows zero-deletion auto-reconciliation for already-closed/merged PRs,
    // while an OPEN PR (destructive `gh pr close`) MUST still refuse with BROT503
    // while `needs_validation` is true — even with `BROT504:pr-open` overridden!
    let forge = FakeForge::default();
    forge.pr("https://github.com/acme/b02/pull/9", PrState::Open);
    let forge_fx = FakeForgeEffects::new();
    forge_fx.pr("https://github.com/acme/b02/pull/9", PrState::Open);
    let git_run = FakeGitRun::new();
    let trash = FakeTrash::new();
    let locks = FakeLocks::new();
    let signals = FakeSignals::new();
    let tokens = FixedTokens::new();
    let checkpoints = FakeCheckpoints::new();
    let env = CleanEnv {
        db_dir: db.parent().unwrap().to_path_buf(),
        db_file: db.to_path_buf(),
        uid: 501,
        home: std::path::PathBuf::from("/Users/dev"),
        data_dir: db.parent().unwrap().to_path_buf(),
        config_paths: Vec::new(),
    };
    let clean_ports = CleanPorts {
        at: &fs,
        fs: &fs,
        mounts: &fs,
        git: &git_run,
        forge: &forge_fx,
        trash: &trash,
        locks: &locks,
        signals: &signals,
        tokens: &tokens,
        checkpoints: &checkpoints,
        digest: &bitrot_sanitation_core::fakes::FakeDigest,
        env: &env,
    };
    let cfg = Config::default();
    let liveness = FakeLiveness::new();
    let human = Caller {
        session: None,
        source: Source::Human,
    };
    let confirm = |_: &str| Ok(true);
    let pr_open_override = [bitrot_sanitation_core::clean::RefusalKey::PrOpen];

    // `object_clean` MUST refuse with BROT503 (NotCleanable) while `needs_validation` is true!
    let err = svc
        .object_clean(
            &human,
            &CleanRequest {
                ids: &[ObjectId(1)],
                mode: None,
                dry_run: false,
                force: true,
                force_agent: false,
                overrides: &pr_open_override,
                reason: None,
                yes: true,
                expect_plan: None,
                fail_fast: false,
                no_input: true,
                stdin_tty: true,
                config: &cfg,
                confirm: &confirm,
                forge: &forge,
                liveness: &liveness,
                caller_cwd: None,
                from_sweep: false,
                sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                human_tty_session_target: false,
            },
            &clean_ports,
        )
        .expect_err("clean must refuse unvalidated open PR");
    assert_eq!(
        err.code,
        ErrorCode::NotCleanable,
        "clean must refuse unvalidated open PR: {err:?}"
    );

    // After `object_validate`, `object_clean` succeeds cleanly!
    svc.object_validate(&human, ObjectId(1), false).unwrap();
    let report_ok = svc
        .object_clean(
            &human,
            &CleanRequest {
                ids: &[ObjectId(1)],
                mode: None,
                dry_run: false,
                force: true,
                force_agent: false,
                overrides: &pr_open_override,
                reason: None,
                yes: true,
                expect_plan: None,
                fail_fast: false,
                no_input: true,
                stdin_tty: true,
                config: &cfg,
                confirm: &confirm,
                forge: &forge,
                liveness: &liveness,
                caller_cwd: None,
                from_sweep: false,
                sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                human_tty_session_target: false,
            },
            &clean_ports,
        )
        .unwrap();
    assert_eq!(
        report_ok.objects[0].outcome, "cleaned",
        "clean succeeds after validate: {:?}",
        report_ok.objects[0]
    );
}

/// MA01: Merging two unverified auto-closed PR aliases with inverted
/// `CleanHook` action IDs vs timestamps keeps `objects.close_*` coherent with
/// `reconcile::latest_clean_hook`, verified through an actual `reconcile` pass
/// on BOTH SQLite migration and `db_import`.
#[test]
fn v14_ma01_unverified_terminal_merge_coheres_with_reconcile_reopen() {
    use bitrot_sanitation_core::config::ReconcileConfig;
    use bitrot_sanitation_core::context::Caller;
    use bitrot_sanitation_core::dbio::Dump;
    use bitrot_sanitation_core::fakes::{FakeForge, FakeFs, FakeGit, FixedClock};
    use bitrot_sanitation_core::model::{ObjectId, Source, Status};
    use bitrot_sanitation_core::ports::{Ports, PrState};
    use bitrot_sanitation_core::service::{HostFacts, ReconcileRequest, Scope, Services};
    use bitrot_sanitation_core::store::read;

    // Alias 1: newer `status_checked_at` (Nov 09), LOWER `CleanHook` action id (10),
    // `close_rule = X201`, `close_prior_status = active`, `prior_needs_validation = false`.
    // Alias 2: older `status_checked_at` (Nov 02), HIGHER `CleanHook` action id (20),
    // `close_rule = X202`, `close_prior_status = ready`, `prior_needs_validation = true`.
    // Because action id 20 is the highest `CleanHook` in the merged history,
    // `merge_pr_members_v14` MUST pick Alias 2 so `reconcile` reopens with
    // Alias 2's rule (`X202`), prior status (`ready`), AND `prior_needs_validation = true`.
    let db = fresh_v13_db("v14-ma01-mig");
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "INSERT INTO sessions (id, harness, harness_session_id, start_source, started_at)
               VALUES (1, 'claude-code', 's-ma01', 'startup', '2026-11-01T00:00:00.000Z');
             INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
               needs_validation, status_checked_at, status_reason, created_at, updated_at,
               close_verified, close_rule, close_prior_status, close_bypass)
               VALUES (1, 'pr', 'pr:https://github.com/Acme/Ma01/pull/1',
                 '{\"url\":\"https://github.com/Acme/Ma01/pull/1\"}', 'cleaned', 0, 0,
                 '2026-11-09T00:00:00.000Z', 'auto-closed (X201)',
                 '2026-11-01T00:00:00.000Z', '2026-11-09T00:00:00.000Z',
                 'unverified', 'X201', 'active', 0);
             INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
               needs_validation, status_checked_at, status_reason, created_at, updated_at,
               close_verified, close_rule, close_prior_status, close_bypass)
               VALUES (2, 'pr', 'pr:https://github.com/acme/ma01/pull/1',
                 '{\"url\":\"https://github.com/acme/ma01/pull/1\"}', 'cleaned', 0, 0,
                 '2026-11-02T00:00:00.000Z', 'auto-closed (X202)',
                 '2026-11-01T00:00:00.000Z', '2026-11-02T00:00:00.000Z',
                 'unverified', 'X202', 'ready', 0);
             INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust,
               hostname, machine_id, os_user, brot_version, detail)
               VALUES (10, '2026-11-09T00:00:00.000Z', 'clean-hook', 1, 1, 'claude-code', 'hook',
                 'h', 'm', 'u', '0.11.0', '{\"prior_needs_validation\":false}');
             INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust,
               hostname, machine_id, os_user, brot_version, detail)
               VALUES (20, '2026-11-02T00:00:00.000Z', 'clean-hook', 2, 1, 'claude-code', 'hook',
                 'h', 'm', 'u', '0.11.0', '{\"prior_needs_validation\":true}');",
        )
        .unwrap();
    }

    let store_mig = SqliteStore::open(&db).unwrap();

    // Equivalent v13 dump for SQLite `db_import`.
    let dump = Dump::from_json(
        serde_json::json!({
            "format": "brot-export",
            "format_version": 1,
            "schema_version": 13,
            "brot_version": "0.11.0",
            "exported_at": "2026-11-10T00:00:00.000Z",
            "machine_id": "src-m",
            "tables": {
                "sessions": [{
                    "id": 1, "harness": "claude-code", "harness_session_id": "s-ma01",
                    "start_source": "startup", "liveness": "active",
                    "started_at": "2026-11-01T00:00:00.000Z"
                }],
                "objects": [
                    {
                        "id": 1, "type": "pr", "subtype": null,
                        "locator_key": "pr:https://github.com/Acme/Ma01/pull/1",
                        "locator_json": "{\"url\":\"https://github.com/Acme/Ma01/pull/1\"}",
                        "status": "cleaned", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-09T00:00:00.000Z",
                        "status_reason": "auto-closed (X201)",
                        "created_at": "2026-11-01T00:00:00.000Z",
                        "updated_at": "2026-11-09T00:00:00.000Z",
                        "close_verified": "unverified", "close_rule": "X201",
                        "close_prior_status": "active", "close_bypass": 0
                    },
                    {
                        "id": 2, "type": "pr", "subtype": null,
                        "locator_key": "pr:https://github.com/acme/ma01/pull/1",
                        "locator_json": "{\"url\":\"https://github.com/acme/ma01/pull/1\"}",
                        "status": "cleaned", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-02T00:00:00.000Z",
                        "status_reason": "auto-closed (X202)",
                        "created_at": "2026-11-01T00:00:00.000Z",
                        "updated_at": "2026-11-02T00:00:00.000Z",
                        "close_verified": "unverified", "close_rule": "X202",
                        "close_prior_status": "ready", "close_bypass": 0
                    }
                ],
                "action_log": [
                    {
                        "id": 10, "ts": "2026-11-09T00:00:00.000Z", "action": "clean-hook",
                        "object_id": 1, "session_id": 1, "harness": "claude-code",
                        "trust": "hook", "hostname": "h", "machine_id": "m",
                        "os_user": "u", "brot_version": "0.11.0",
                        "detail": "{\"prior_needs_validation\":false}"
                    },
                    {
                        "id": 20, "ts": "2026-11-02T00:00:00.000Z", "action": "clean-hook",
                        "object_id": 2, "session_id": 1, "harness": "claude-code",
                        "trust": "hook", "hostname": "h", "machine_id": "m",
                        "os_user": "u", "brot_version": "0.11.0",
                        "detail": "{\"prior_needs_validation\":true}"
                    }
                ]
            }
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();
    let db_imp = support::fresh_db("v14-ma01-imp");
    let store_imp = SqliteStore::open(&db_imp).unwrap();
    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::new("2026-11-03T00:00:00.000Z".parse().unwrap());
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.12.0".to_owned(),
    };
    let human = Caller {
        session: None,
        source: Source::Human,
    };
    Services {
        store: &store_imp,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    }
    .db_import(&human, &dump)
    .unwrap();

    for (label, store) in [("migration", &store_mig), ("import", &store_imp)] {
        let before = read(store, |r| r.object(ObjectId(1))).unwrap().unwrap();
        assert_eq!(before.close.rule.as_deref(), Some("X202"), "{label}");
        assert_eq!(before.close.prior_status, Some(Status::Ready), "{label}");
        assert_eq!(
            before.status_checked_at, "2026-11-02T00:00:00.000Z",
            "{label}"
        );

        // Run real reconcile pass where PR is still Open -> reopens atomically from Alias 2!
        let forge = FakeForge::default();
        forge.pr("https://github.com/acme/ma01/pull/1", PrState::Open);
        let cfg = ReconcileConfig {
            network: true,
            ..ReconcileConfig::default()
        };
        let report = Services {
            store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        }
        .reconcile(
            &human,
            &ReconcileRequest {
                scope: Scope::All,
                dry_run: false,
                network_override: Some(true),
                verify_only: true,
                open_only: false,
                older_than: None,
                past_sla_only: false,
                background: false,
                config: &cfg,
                forge: &forge,
                git_run: None,
                locks: None,
            },
        )
        .unwrap();
        assert_eq!(report.reopened_closes.len(), 1, "{label}");
        assert_eq!(
            report.reopened_closes[0].rule.as_deref(),
            Some("X202"),
            "{label}"
        );
        assert_eq!(
            report.reopened_closes[0].restored_status,
            Status::Active,
            "{label}"
        );
        let after = read(store, |r| r.object(ObjectId(1))).unwrap().unwrap();
        assert_eq!(after.status, Status::Active, "{label}");
        assert!(
            after.needs_validation,
            "{label}: reopened PR must carry Alias 2's prior_needs_validation=true"
        );
    }
}

/// MA03 + MJ1 + m4:
/// 1. Protected collision (`obj_1` Cleaning + `obj_2` canonical Active) AND
///    live non-Cleaning collision (`obj_3` non-canonical Active + `obj_4`
///    canonical Active, protected via quarantine row) refuse BOTH `register`
///    (`BROT508`) and direct `object_clean` (`BROT508`), and defer auto-close.
/// 2. After `doctor --fix` (recovers `obj_1`) + `mark-cleaned obj_1`:
///    - `register` attaches to surviving `obj_2`
///    - auto-close closes surviving `obj_2`
/// 3. Marking canonical `obj_4` cleaned lets direct `object_clean` succeed on
///    surviving non-canonical `obj_3` (`clean_fresh::locator_form` allows it!).
/// 4. Once zero non-canonical PR rows remain (`db_export` -> `db_import` or
///    pruning), `doctor --fix` clears `skipped_collisions = 0` in `rekey.v14`.
#[test]
fn v14_ma03_mj1_m4_protected_collision_refuses_direct_clean_and_recovers_end_to_end() {
    use bitrot_sanitation_core::clean::CleanEnv;
    use bitrot_sanitation_core::config::Config;
    use bitrot_sanitation_core::context::Caller;
    use bitrot_sanitation_core::dbio::REKEY_V14_META_KEY;
    use bitrot_sanitation_core::fakes::{
        FakeCheckpoints, FakeForge, FakeForgeEffects, FakeFs, FakeGit, FakeGitRun,
        FakeHarnessRecords, FakeLiveness, FakeLocks, FakeProcesses, FakeRefresh, FakeSignals,
        FakeTrash, FixedClock, FixedTokens,
    };
    use bitrot_sanitation_core::hook::HookEnv;
    use bitrot_sanitation_core::hook::dispatch::{HookRequest, handle};
    use bitrot_sanitation_core::model::{Harness, ObjectId, Source, Status};
    use bitrot_sanitation_core::ports::{CleanPorts, Ports, PrState};
    use bitrot_sanitation_core::service::hook::{HookHandler, HookPorts};
    use bitrot_sanitation_core::service::{
        CleanRequest, DoctorRequest, HostFacts, RegisterRequest, Scope, Services,
    };
    use bitrot_sanitation_core::store::read;
    use bitrot_sanitation_core::types::RawLocator;

    let db = fresh_v13_db("v14-ma03-recovery");
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "INSERT INTO sessions (id, harness, harness_session_id, start_source, started_at)
               VALUES (1, 'claude-code', 's-rec', 'startup', '2026-11-01T00:00:00.000Z');
             -- Group 1: obj_1 (non-canonical, Cleaning w/ claim) + obj_2 (canonical, Active)
             INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
               needs_validation, status_checked_at, status_reason, created_at, updated_at)
               VALUES (1, 'pr', 'pr:https://github.com/Acme/Rec/pull/1',
                 '{\"url\":\"https://github.com/Acme/Rec/pull/1\"}', 'cleaning', 0, 0,
                 '2026-11-01T00:00:00.000Z', 'cleaning',
                 '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z');
             INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
               needs_validation, status_checked_at, status_reason, created_at, updated_at)
               VALUES (2, 'pr', 'pr:https://github.com/acme/rec/pull/1',
                 '{\"url\":\"https://github.com/acme/rec/pull/1\"}', 'active', 0, 0,
                 '2026-11-02T00:00:00.000Z', 'registered',
                 '2026-11-02T00:00:00.000Z', '2026-11-02T00:00:00.000Z');
             INSERT INTO clean_claims (object_id, leader_id, prior_status, prior_reason, created_at)
               VALUES (1, 1, 'active', 'registered', '2026-11-01T00:00:00.000Z');
             -- Group 2: obj_3 (non-canonical, Active) + obj_4 (canonical, Active),
             -- skipped due to historical purged quarantine row (exercises non-Cleaning `live.len() > 1`!)
             INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
               needs_validation, status_checked_at, status_reason, created_at, updated_at)
               VALUES (3, 'pr', 'pr:https://github.com/Acme/Rec/pull/2',
                 '{\"url\":\"https://github.com/Acme/Rec/pull/2\"}', 'active', 0, 0,
                 '2026-11-01T00:00:00.000Z', 'registered',
                 '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z');
             INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
               needs_validation, status_checked_at, status_reason, created_at, updated_at)
               VALUES (4, 'pr', 'pr:https://github.com/acme/rec/pull/2',
                 '{\"url\":\"https://github.com/acme/rec/pull/2\"}', 'active', 0, 0,
                 '2026-11-02T00:00:00.000Z', 'registered',
                 '2026-11-02T00:00:00.000Z', '2026-11-02T00:00:00.000Z');
             INSERT INTO quarantine_items (id, object_id, original_path, quarantine_path, method,
               state, created_at)
               VALUES (1, 3, '/p', '/q', 'rename', 'purged', '2026-11-01T00:00:00.000Z');",
        )
        .unwrap();
    }

    let store = SqliteStore::open(&db).unwrap();
    let fs = FakeFs::new();
    fs.dir(db.parent().unwrap()).file(&db);
    let git = FakeGit::new();
    let clock = FixedClock::default_start();
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.12.0".to_owned(),
    };
    let svc = Services {
        store: &store,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    };
    let forge = FakeForge::default();
    forge.pr("https://github.com/acme/rec/pull/1", PrState::Closed);
    forge.pr("https://github.com/acme/rec/pull/2", PrState::Closed);
    forge.pr("https://github.com/Acme/Rec/pull/2", PrState::Closed);
    let forge_fx = FakeForgeEffects::new();
    for url in [
        "https://github.com/acme/rec/pull/1",
        "https://github.com/acme/rec/pull/2",
        "https://github.com/Acme/Rec/pull/2",
    ] {
        forge_fx.pr(url, PrState::Closed);
    }
    let git_run = FakeGitRun::new();
    let trash = FakeTrash::new();
    let locks = FakeLocks::new();
    let signals = FakeSignals::new();
    let tokens = FixedTokens::new();
    let checkpoints = FakeCheckpoints::new();
    let env = CleanEnv {
        db_dir: db.parent().unwrap().to_path_buf(),
        db_file: db.to_path_buf(),
        uid: 501,
        home: std::path::PathBuf::from("/Users/dev"),
        data_dir: db.parent().unwrap().to_path_buf(),
        config_paths: Vec::new(),
    };
    let clean_ports = CleanPorts {
        at: &fs,
        fs: &fs,
        mounts: &fs,
        git: &git_run,
        forge: &forge_fx,
        trash: &trash,
        locks: &locks,
        signals: &signals,
        tokens: &tokens,
        checkpoints: &checkpoints,
        digest: &bitrot_sanitation_core::fakes::FakeDigest,
        env: &env,
    };
    let cfg = Config::default();
    let liveness = FakeLiveness::new();
    let hc = bitrot_sanitation_core::fakes::FakeHarnessConfig::new();
    let human = Caller {
        session: None,
        source: Source::Human,
    };
    let confirm = |_: &str| Ok(true);

    // 1a. Group 2 (`live.len() > 1`, neither Cleaning) refuses register via `live.len() > 1` branch!
    let err_g2 = svc
        .register(
            &human,
            &RegisterRequest {
                type_key: "pr".to_owned(),
                raw: RawLocator::new(
                    "https://github.com/acme/rec/pull/2",
                    std::path::PathBuf::from("/"),
                ),
                origin: "argv:test".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
        )
        .expect_err("live.len() > 1 must refuse");
    assert_eq!(err_g2.code, ErrorCode::CleanClaimRefused);
    assert!(
        err_g2.message.contains("colliding live legacy entries"),
        "must hit live.len() > 1 branch, not Cleaning: {}",
        err_g2.message
    );

    // 1b. Direct `object_clean` on canonical sibling `obj_2` MUST refuse (BROT508) while `obj_1` is live!
    let clean_blocked = svc
        .object_clean(
            &human,
            &CleanRequest {
                ids: &[ObjectId(2)],
                mode: None,
                dry_run: false,
                force: false,
                force_agent: false,
                overrides: &[],
                reason: None,
                yes: true,
                expect_plan: None,
                fail_fast: false,
                no_input: true,
                stdin_tty: false,
                config: &cfg,
                confirm: &confirm,
                forge: &forge,
                liveness: &liveness,
                caller_cwd: None,
                from_sweep: false,
                sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                human_tty_session_target: false,
            },
            &clean_ports,
        )
        .expect_err("direct clean on canonical sibling must refuse while colliding alias is live");
    assert_eq!(
        clean_blocked.code,
        ErrorCode::CleanClaimRefused,
        "direct clean on canonical sibling must refuse while colliding alias is live"
    );

    // 1c. Auto-close via real `HookHandler` defers while 2 live aliases exist for Group 2.
    let hook_env = HookEnv::default();
    let procs = FakeProcesses::new();
    let records = FakeHarnessRecords::new();
    let refresh = FakeRefresh::new();
    let hook_dispatch = |call_id: &str, cmd: &str| {
        let payload = serde_json::json!({
            "session_id": "s-rec",
            "tool_use_id": call_id,
            "cwd": "/",
            "tool_name": "Bash",
            "tool_input": { "command": cmd },
            "tool_response": { "stdout": "Closed\n", "stderr": "", "interrupted": false }
        })
        .to_string();
        let rec_cfg = cfg.recognize.clone();
        let full_cfg = cfg.clone();
        let rec_loader = move |_: Option<&std::path::Path>| Ok(rec_cfg.clone());
        let cfg_loader = move |_: Option<&std::path::Path>| Ok(full_cfg.clone());
        let clean_env_loader = || None;
        let trigger_loader = |_: Option<&std::path::Path>| false;
        let handler = HookHandler {
            svc: Services {
                store: &store,
                types: &types,
                ports: Ports { fs: &fs, git: &git },
                clock: &clock,
                host: &host,
            },
            ports: HookPorts {
                processes: &procs,
                liveness: &liveness,
                records: &records,
            },
            event_name: "post-tool-use",
            home: None,
            git_env: false,
            recognize: &rec_loader,
            guard_config: &cfg_loader,
            clean_env: &clean_env_loader,
            session_start_trigger: &trigger_loader,
            refresh: &refresh,
        };
        handle(
            Some(&store),
            &handler,
            &HookRequest {
                harness: Harness::ClaudeCode,
                event: "post-tool-use",
                payload: payload.as_bytes(),
                env: &hook_env,
                plugin_version: None,
                received_at: "2026-11-14T00:00:00.000Z".to_owned(),
            },
        );
    };
    hook_dispatch(
        "toolu_rec_g2_defer",
        "gh pr close https://github.com/acme/rec/pull/2",
    );
    assert_eq!(
        read(&store, |r| r.object(ObjectId(3)))
            .unwrap()
            .unwrap()
            .status,
        Status::Active,
        "auto-close must defer with 2 live aliases (obj_3)"
    );
    assert_eq!(
        read(&store, |r| r.object(ObjectId(4)))
            .unwrap()
            .unwrap()
            .status,
        Status::Active,
        "auto-close must defer with 2 live aliases (obj_4)"
    );

    // 2. Recover Group 1 (`doctor --fix`) then `mark-cleaned obj_1`!
    svc.doctor(
        &human,
        &DoctorRequest {
            checks: bitrot_sanitation_core::service::NO_CHECKS,
            scope: Scope::All,
            object: None,
            types: Vec::new(),
            fix: true,
            evaluate: false,
            discover: false,
            stale_after: bitrot_sanitation_core::service::DEFAULT_STALE_AFTER,
            assume_lost: None,
            database: bitrot_sanitation_core::service::DatabaseCheck::new(
                db.display().to_string(),
                None,
                bitrot_sanitation_core::service::SchemaCheck {
                    found: 14,
                    latest: 14,
                    state: bitrot_sanitation_core::service::SchemaState::Current,
                },
            ),
            forge: &forge,
            liveness: &liveness,
            clean: Some(&clean_ports),
            harness_config: &hc,
            reconcile: None,
            scoped: false,
            warn: &|_| {},
        },
    )
    .unwrap();
    svc.object_mark_cleaned(
        &human,
        ObjectId(1),
        None,
        bitrot_sanitation_core::service::NO_CHECKS,
    )
    .unwrap();

    // MJ1: Now only 1 live alias (`obj_2`) remains -> `register` attaches cleanly to `obj_2`!
    let reg_after = svc
        .register(
            &human,
            &RegisterRequest {
                type_key: "pr".to_owned(),
                raw: RawLocator::new(
                    "https://github.com/acme/rec/pull/1",
                    std::path::PathBuf::from("/"),
                ),
                origin: "argv:test".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
        )
        .expect("register succeeds once duplicate is marked cleaned");
    assert_eq!(reg_after.object.id, ObjectId(2));

    // MJ1: Auto-close via real `HookHandler` now records a pending unverified
    // close on surviving `obj_2` cleanly (ADR-0001 §2.2 item 1 / CF-2)!
    hook_dispatch(
        "toolu_rec_g1_close",
        "gh pr close https://github.com/acme/rec/pull/1",
    );
    let obj2_after = read(&store, |r| r.object(ObjectId(2))).unwrap().unwrap();
    assert_eq!(
        obj2_after.status,
        Status::Active,
        "unverified PR auto-close keeps surviving alias live until verified"
    );
    assert!(
        obj2_after.is_pending_unverified_close(),
        "auto-close must record pending unverified close once only one live alias remains"
    );

    // 3. MA03: In Group 2, mark canonical `obj_4` cleaned -> direct `object_clean`
    // on surviving non-canonical `obj_3` succeeds (`locator_form` allows it)!
    svc.object_mark_cleaned(
        &human,
        ObjectId(4),
        None,
        bitrot_sanitation_core::service::NO_CHECKS,
    )
    .unwrap();
    let clean_noncanon = svc
        .object_clean(
            &human,
            &CleanRequest {
                ids: &[ObjectId(3)],
                mode: None,
                dry_run: false,
                force: false,
                force_agent: false,
                overrides: &[],
                reason: None,
                yes: true,
                expect_plan: None,
                fail_fast: false,
                no_input: true,
                stdin_tty: false,
                config: &cfg,
                confirm: &confirm,
                forge: &forge,
                liveness: &liveness,
                caller_cwd: None,
                from_sweep: false,
                sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                human_tty_session_target: false,
            },
            &clean_ports,
        )
        .unwrap();
    assert_eq!(
        clean_noncanon.objects[0].outcome, "cleaned",
        "surviving non-canonical PR alias must be directly cleanable after duplicate is cleaned: {:?}",
        clean_noncanon.objects[0]
    );
    assert_eq!(
        read(&store, |r| r.object(ObjectId(3)))
            .unwrap()
            .unwrap()
            .status,
        Status::Cleaned
    );

    // 4. m4: Once zero non-canonical PR rows remain (e.g. after pruning legacy
    // non-canonical rows), `doctor --fix` clears `skipped_collisions` to 0!
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('prune_in_progress', 'test');
             DELETE FROM action_log WHERE object_id IN (1, 3);
             DELETE FROM registrations WHERE object_id IN (1, 3);
             DELETE FROM quarantine_items WHERE object_id IN (1, 3);
             DELETE FROM objects WHERE id IN (1, 3);
             DELETE FROM meta WHERE key = 'prune_in_progress';",
        )
        .unwrap();
    }
    svc.doctor(
        &human,
        &DoctorRequest {
            checks: bitrot_sanitation_core::service::NO_CHECKS,
            scope: Scope::All,
            object: None,
            types: Vec::new(),
            fix: true,
            evaluate: false,
            discover: false,
            stale_after: bitrot_sanitation_core::service::DEFAULT_STALE_AFTER,
            assume_lost: None,
            database: bitrot_sanitation_core::service::DatabaseCheck::new(
                db.display().to_string(),
                None,
                bitrot_sanitation_core::service::SchemaCheck {
                    found: 14,
                    latest: 14,
                    state: bitrot_sanitation_core::service::SchemaState::Current,
                },
            ),
            forge: &forge,
            liveness: &liveness,
            clean: Some(&clean_ports),
            harness_config: &hc,
            reconcile: None,
            scoped: false,
            warn: &|_| {},
        },
    )
    .unwrap();
    let rekey_after = read(&store, |r| r.meta_get(REKEY_V14_META_KEY))
        .unwrap()
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&rekey_after).unwrap();
    assert_eq!(
        parsed["skipped_collisions"], 0,
        "doctor --fix must turn off fallback once zero non-canonical PRs remain"
    );
}

/// MA05: A legacy pre-v14 object that was hook-registered, cleaned, and then
/// human-revived BEFORE upgrading to v14 starts at `lifetime = 1` while its
/// historical pre-clean hook registration stays at `lifetime = 0`, so a
/// post-upgrade hook observation in the same session starts a fresh
/// registration in lifetime 1 instead of coalescing into the pre-clean row!
#[test]
fn v14_ma05_pre_upgrade_revived_object_does_not_coalesce_across_v14_boundary() {
    use bitrot_sanitation_core::context::{Caller, SessionRef};
    use bitrot_sanitation_core::fakes::{FakeFs, FakeGit, FixedClock};
    use bitrot_sanitation_core::model::{Harness, ObjectId, Source};
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::service::{HostFacts, RegisterRequest, Services};
    use bitrot_sanitation_core::store::read;
    use bitrot_sanitation_core::types::RawLocator;

    let db = fresh_v13_db("v14-ma05-revived");
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "INSERT INTO sessions (id, harness, harness_session_id, start_source, started_at)
               VALUES (1, 'claude-code', 'ses-ma05', 'startup', '2026-11-01T00:00:00.000Z');
             INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
               needs_validation, status_checked_at, status_reason, created_at, updated_at)
               VALUES (1, 'file', 'file:/w/revived.txt', '{\"path\":\"/w/revived.txt\"}',
                 'active', 0, 0, '2026-11-03T00:00:00.000Z', 'human revived',
                 '2026-11-01T00:00:00.000Z', '2026-11-03T00:00:00.000Z');
             INSERT INTO registrations (id, object_id, session_id, source, origin, created_at)
               VALUES (1, 1, 1, 'hook', 'post-tool-use:file.write', '2026-11-01T00:00:00.000Z');
             INSERT INTO registrations (id, object_id, session_id, source, origin, created_at)
               VALUES (2, 1, NULL, 'human', 'argv:brot object register', '2026-11-03T00:00:00.000Z');",
        )
        .unwrap();
    }

    let store = SqliteStore::open(&db).unwrap();
    let fs = FakeFs::new();
    fs.dir("/w").file("/w/revived.txt");
    let git = FakeGit::new();
    let clock = FixedClock::default_start();
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.12.0".to_owned(),
    };
    let svc = Services {
        store: &store,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    };
    let hook_caller = Caller {
        session: Some(SessionRef::Harness(
            Harness::ClaudeCode,
            "ses-ma05".to_owned(),
        )),
        source: Source::Hook,
    };
    let reg = svc
        .register(
            &hook_caller,
            &RegisterRequest {
                type_key: "file".to_owned(),
                raw: RawLocator::new("/w/revived.txt", std::path::PathBuf::from("/w")),
                origin: "post-tool-use:file.write".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
        )
        .unwrap();
    assert!(
        !reg.deduplicated,
        "MA05: post-upgrade hook MUST NOT coalesce into pre-upgrade lifetime-0 registration"
    );
    let regs = read(&store, |r| r.registrations(ObjectId(1))).unwrap();
    assert_eq!(regs.len(), 3);
    assert_eq!(regs[0].lifetime, 0);
    assert_eq!(regs[0].seen_count, 1);
    assert_eq!(regs[2].lifetime, 1);
}

/// MA02 + MI03 + MI04: `db_import` rejects malformed losing rows (bogus status,
/// unknown column), duplicate original `object_links`, original self-links,
/// string-encoded integers (`"seen_count": "2"`), and `delivery_key` on
/// non-`ok` `hook_events` with `BROT201` on BOTH SQLite and `InMemoryStore`
/// (leaving both empty), while valid imported `delivery_key` receipts travel
/// cleanly across `db_export`/`db_import`.
#[test]
fn v14_ma02_mi03_mi04_malformed_imports_rejected_on_both_stores_and_receipts_travel() {
    use bitrot_sanitation_core::context::Caller;
    use bitrot_sanitation_core::dbio::Dump;
    use bitrot_sanitation_core::fakes::{FakeFs, FakeGit, FixedClock};
    use bitrot_sanitation_core::model::Source;
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::service::{HostFacts, Services};
    use bitrot_sanitation_core::store::{InMemoryStore, read};

    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::default_start();
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.12.0".to_owned(),
    };
    let human = Caller {
        session: None,
        source: Source::Human,
    };

    let valid_pr1 = serde_json::json!({
        "id": 1, "type": "pr", "subtype": null,
        "locator_key": "pr:https://github.com/Acme/Bad/pull/1",
        "locator_json": "{\"url\":\"https://github.com/Acme/Bad/pull/1\"}",
        "status": "active", "orphaned": 0, "needs_validation": 0,
        "status_checked_at": "2026-11-01T00:00:00.000Z", "status_reason": "reg",
        "created_at": "2026-11-01T00:00:00.000Z", "updated_at": "2026-11-01T00:00:00.000Z"
    });
    let valid_pr2 = serde_json::json!({
        "id": 2, "type": "pr", "subtype": null,
        "locator_key": "pr:https://github.com/acme/bad/pull/1",
        "locator_json": "{\"url\":\"https://github.com/acme/bad/pull/1\"}",
        "status": "active", "orphaned": 0, "needs_validation": 0,
        "status_checked_at": "2026-11-01T00:00:00.000Z", "status_reason": "reg",
        "created_at": "2026-11-01T00:00:00.000Z", "updated_at": "2026-11-01T00:00:00.000Z"
    });

    let bad_cases: [(&str, serde_json::Value); 6] = [
        (
            "losing PR bogus status (MA02)",
            serde_json::json!({
                "objects": [valid_pr1, {
                    "id": 2, "type": "pr", "subtype": null,
                    "locator_key": "pr:https://github.com/acme/bad/pull/1",
                    "locator_json": "{\"url\":\"https://github.com/acme/bad/pull/1\"}",
                    "status": "bogus", "orphaned": 0, "needs_validation": 0,
                    "status_checked_at": "2026-11-01T00:00:00.000Z", "status_reason": "reg",
                    "created_at": "2026-11-01T00:00:00.000Z", "updated_at": "2026-11-01T00:00:00.000Z"
                }]
            }),
        ),
        (
            "losing PR unknown column (MA02)",
            serde_json::json!({
                "objects": [valid_pr1, {
                    "id": 2, "type": "pr", "subtype": null,
                    "locator_key": "pr:https://github.com/acme/bad/pull/1",
                    "locator_json": "{\"url\":\"https://github.com/acme/bad/pull/1\"}",
                    "status": "active", "orphaned": 0, "needs_validation": 0,
                    "status_checked_at": "2026-11-01T00:00:00.000Z", "status_reason": "reg",
                    "created_at": "2026-11-01T00:00:00.000Z", "updated_at": "2026-11-01T00:00:00.000Z",
                    "extra_unknown_col": 1
                }]
            }),
        ),
        (
            "duplicate original object_links PK (MA02)",
            serde_json::json!({
                "objects": [valid_pr1, valid_pr2],
                "object_links": [
                    { "src": 1, "dst": 2, "kind": "depends_on", "created_at": "2026-11-01T00:00:00.000Z" },
                    { "src": 1, "dst": 2, "kind": "depends_on", "created_at": "2026-11-02T00:00:00.000Z" }
                ]
            }),
        ),
        (
            "original object_links self-link (MA02)",
            serde_json::json!({
                "objects": [valid_pr1, valid_pr2],
                "object_links": [
                    { "src": 1, "dst": 1, "kind": "depends_on", "created_at": "2026-11-01T00:00:00.000Z" }
                ]
            }),
        ),
        (
            "string-encoded integer seen_count (MI03)",
            serde_json::json!({
                "objects": [valid_pr1],
                "registrations": [{
                    "id": 1, "object_id": 1, "session_id": null,
                    "source": "hook", "origin": "post-tool-use:gh-pr-create",
                    "created_at": "2026-11-01T00:00:00.000Z", "seen_count": "2"
                }]
            }),
        ),
        (
            "delivery_key on non-ok hook_event (MI04)",
            serde_json::json!({
                "hook_events": [{
                    "id": 1, "session_id": null, "harness": "claude-code",
                    "event": "post-tool-use", "outcome": "error",
                    "plugin_version": null, "received_at": "2026-11-01T00:00:00.000Z",
                    "delivery_key": "[\"claude-code\",\"s1\",\"post-tool-use\",\"c1\",\"0000000000000000\"]"
                }]
            }),
        ),
    ];

    for (idx, (label, tables)) in bad_cases.into_iter().enumerate() {
        let dump_sql = Dump::from_json(
            serde_json::json!({
                "format": "brot-export", "format_version": 1, "schema_version": 14,
                "brot_version": "0.12.0", "exported_at": "2026-11-03T00:00:00.000Z",
                "machine_id": "src-m", "tables": tables
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        let db = support::fresh_db(&format!("v14-bad-imp-{idx}"));
        let sq = SqliteStore::open(&db).unwrap();
        let e_sq = Services {
            store: &sq,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        }
        .db_import(&human, &dump_sql)
        .expect_err(label);
        assert_eq!(e_sq.code, ErrorCode::Usage, "sqlite: {label}");
        assert!(
            read(&sq, |r| r.snapshot()).unwrap().is_empty(),
            "sqlite empty: {label}"
        );

        let dump_mem = dump_sql;
        let mem = InMemoryStore::new();
        let e_mem = Services {
            store: &mem,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        }
        .db_import(&human, &dump_mem)
        .expect_err(label);
        assert_eq!(e_mem.code, ErrorCode::Usage, "mem: {label}");
        assert!(
            read(&mem, |r| r.snapshot()).unwrap().is_empty(),
            "mem empty: {label}"
        );
    }

    // MI04: Valid committed `delivery_key` receipts (`outcome = 'ok'`) travel
    // across `db_export` -> `db_import`: replaying the exact same tool call is
    // deduplicated (`DuplicateDelivery`), while a new `call_id` records fresh
    // local provenance!
    let db_a = support::fresh_db("v14-mi04-src");
    let st_a = SqliteStore::open(&db_a).unwrap();
    let svc_a = Services {
        store: &st_a,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    };
    let cfg = bitrot_sanitation_core::config::Config::default();
    let liveness = bitrot_sanitation_core::fakes::FakeLiveness::new();
    let hook_env = bitrot_sanitation_core::hook::HookEnv::default();
    let p_orig = serde_json::json!({
        "session_id": "s-mi04",
        "tool_use_id": "toolu_mi04_1",
        "cwd": "/",
        "tool_name": "Bash",
        "tool_input": { "command": "gh pr create --fill" },
        "tool_response": { "stdout": "https://github.com/acme/mi04/pull/1\n" }
    })
    .to_string();
    let p_new = serde_json::json!({
        "session_id": "s-mi04",
        "tool_use_id": "toolu_mi04_2",
        "cwd": "/",
        "tool_name": "Bash",
        "tool_input": { "command": "gh pr create --fill" },
        "tool_response": { "stdout": "https://github.com/acme/mi04/pull/1\n" }
    })
    .to_string();
    let procs = bitrot_sanitation_core::fakes::FakeProcesses::new();
    let records = bitrot_sanitation_core::fakes::FakeHarnessRecords::new();
    let refresh = bitrot_sanitation_core::fakes::FakeRefresh::new();
    let run_hook = |st: &SqliteStore, body: &str| {
        let rec_cfg = cfg.recognize.clone();
        let full_cfg = cfg.clone();
        let rec_loader = move |_: Option<&std::path::Path>| Ok(rec_cfg.clone());
        let cfg_loader = move |_: Option<&std::path::Path>| Ok(full_cfg.clone());
        let clean_env_loader = || None;
        let trigger_loader = |_: Option<&std::path::Path>| false;
        let h = bitrot_sanitation_core::service::hook::HookHandler {
            svc: Services {
                store: st,
                types: &types,
                ports: Ports { fs: &fs, git: &git },
                clock: &clock,
                host: &host,
            },
            ports: bitrot_sanitation_core::service::hook::HookPorts {
                processes: &procs,
                liveness: &liveness,
                records: &records,
            },
            event_name: "post-tool-use",
            home: None,
            git_env: false,
            recognize: &rec_loader,
            guard_config: &cfg_loader,
            clean_env: &clean_env_loader,
            session_start_trigger: &trigger_loader,
            refresh: &refresh,
        };
        bitrot_sanitation_core::hook::dispatch::handle(
            Some(st),
            &h,
            &bitrot_sanitation_core::hook::dispatch::HookRequest {
                harness: bitrot_sanitation_core::model::Harness::ClaudeCode,
                event: "post-tool-use",
                payload: body.as_bytes(),
                env: &hook_env,
                plugin_version: None,
                received_at: "2026-11-14T00:00:00.000Z".to_owned(),
            },
        )
    };
    assert_eq!(
        run_hook(&st_a, &p_orig).outcome,
        bitrot_sanitation_core::model::HookOutcome::Ok
    );
    let dumped = svc_a.db_export().unwrap();
    let db_b = support::fresh_db("v14-mi04-dst");
    let st_b = SqliteStore::open(&db_b).unwrap();
    let svc_b = Services {
        store: &st_b,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    };
    svc_b.db_import(&human, &dumped).unwrap();
    // Exact replay after import is deduplicated (`DuplicateDelivery`).
    let replay = run_hook(&st_b, &p_orig);
    assert_eq!(
        replay.ignored,
        Some(bitrot_sanitation_core::hook::IgnoreReason::DuplicateDelivery)
    );
    // Distinct `call_id` after import creates a fresh local registration (not coalesced into imported reg).
    let fresh = run_hook(&st_b, &p_new);
    assert_eq!(
        fresh.outcome,
        bitrot_sanitation_core::model::HookOutcome::Ok
    );
    let regs_b = read(&st_b, |r| {
        r.registrations(bitrot_sanitation_core::model::ObjectId(1))
    })
    .unwrap();
    assert_eq!(
        regs_b.len(),
        2,
        "distinct call_id records fresh local registration"
    );
}

/// Full 3-way migration vs SQLite `db_import` vs `InMemoryStore` `db_import`
/// parity including `object_links` insertion order (MI02), omitted blocker
/// state (MI01), `notes`, `action_log`, `object-cleaned` reopening (F03),
/// `id_floor.blockers` (F02), validation evidence, terminal-only group, AND a
/// real `db_export` -> `db_import` round trip!
#[test]
fn v14_full_three_way_parity_and_real_export_import_blocker_floor_roundtrip() {
    use bitrot_sanitation_core::context::Caller;
    use bitrot_sanitation_core::dbio::{Dump, REKEY_V14_META_KEY};
    use bitrot_sanitation_core::fakes::{FakeFs, FakeGit, FixedClock};
    use bitrot_sanitation_core::model::{BlockerId, Source};
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::service::{HostFacts, Services};
    use bitrot_sanitation_core::store::{InMemoryStore, read};

    // Object 1 (PR A active, hook-only) + Object 2 (PR A cleaned, human reg — B02 must NOT validate 1)
    // Object 3 (file dependent with satisfied object-cleaned blocker on obj_2 -> must reopen + flip to blocked!)
    // Object 4 (file untouched)
    // Object 5 (PR B verified cleaned) + Object 6 (PR B gone -> verified cleaned wins per n4!)
    // Links in exact rowid order: (3 -> 2), (3 -> 4), (4 -> 2), (1 -> 2 self-dropped)
    // Expected surviving link order in ALL 3 paths (MI02): (3 -> 1), (3 -> 4), (4 -> 1)!
    let seed_sql = "
        INSERT INTO sessions (id, harness, harness_session_id, liveness, started_at)
          VALUES (1, 'claude-code', 's-par', 'active', '2026-11-01T00:00:00.000Z');
        INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
          needs_validation, status_checked_at, status_reason, created_at, updated_at)
          VALUES (1, 'pr', 'pr:https://github.com/Acme/Full/pull/0042/files',
            '{\"url\":\"https://github.com/Acme/Full/pull/0042/files\"}', 'active', 0, 1,
            '2026-11-01T00:00:00.000Z', 'registered',
            '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z');
        INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
          needs_validation, status_checked_at, status_reason, created_at, updated_at)
          VALUES (2, 'pr', 'pr:http://www.github.com:443/acme/full/pull/42',
            '{\"url\":\"http://www.github.com:443/acme/full/pull/42\"}', 'cleaned', 0, 0,
            '2026-11-02T00:00:00.000Z', 'cleaned',
            '2026-11-02T00:00:00.000Z', '2026-11-02T00:00:00.000Z');
        INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
          needs_validation, status_checked_at, status_reason, created_at, updated_at)
          VALUES (3, 'file', 'file:/w/dep', '{\"path\":\"/w/dep\"}', 'ready', 0, 0,
            '2026-11-02T00:00:00.000Z', 'ready',
            '2026-11-01T00:00:00.000Z', '2026-11-02T00:00:00.000Z');
        INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
          needs_validation, status_checked_at, status_reason, created_at, updated_at)
          VALUES (4, 'file', 'file:/w/other', '{\"path\":\"/w/other\"}', 'active', 0, 0,
            '2026-11-01T00:00:00.000Z', 'registered',
            '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z');
        INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
          needs_validation, status_checked_at, status_reason, created_at, updated_at,
          close_verified, close_rule, close_prior_status, close_bypass)
          VALUES (5, 'pr', 'pr:https://github.com/Acme/Term/pull/9',
            '{\"url\":\"https://github.com/Acme/Term/pull/9\"}', 'cleaned', 0, 0,
            '2026-11-01T00:00:00.000Z', 'verified close',
            '2026-11-01T00:00:00.000Z', '2026-11-01T00:00:00.000Z',
            'verified', 'X202', 'active', 0);
        INSERT INTO objects (id, type, locator_key, locator_json, status, orphaned,
          needs_validation, status_checked_at, status_reason, created_at, updated_at)
          VALUES (6, 'pr', 'pr:https://github.com/acme/term/pull/9',
            '{\"url\":\"https://github.com/acme/term/pull/9\"}', 'gone', 0, 0,
            '2026-11-05T00:00:00.000Z', 'gone later',
            '2026-11-02T00:00:00.000Z', '2026-11-05T00:00:00.000Z');
        INSERT INTO registrations (id, object_id, session_id, source, origin, created_at)
          VALUES (1, 1, 1, 'hook', 'post-tool-use:gh-pr-create', '2026-11-01T00:00:00.000Z'),
                 (2, 2, 1, 'human', 'argv:brot', '2026-11-02T00:00:00.000Z');
        INSERT INTO notes (id, object_id, session_id, body, created_at)
          VALUES (1, 2, 1, 'note from loser', '2026-11-02T00:00:00.000Z');
        INSERT INTO object_links (src, dst, kind, created_at)
          VALUES (3, 2, 'depends_on', '2026-11-01T00:00:00.000Z'),
                 (3, 4, 'depends_on', '2026-11-02T00:00:00.000Z'),
                 (4, 2, 'depends_on', '2026-11-03T00:00:00.000Z'),
                 (1, 2, 'depends_on', '2026-11-01T00:00:00.000Z');
        -- Blocker 7: self-blocker (1 blocked on obj_2) -> dropped, raises id_floor.blockers >= 7!
        -- Blocker 8: satisfied object-cleaned on obj_2 (bare id '2') -> reopened, flips obj_3 to blocked!
        -- Blocker 9: open agent blocker on obj_1 with omitted state in JSON dump (MI01)!
        INSERT INTO blockers (id, object_id, kind, condition, reference, state, last_result,
          last_evaluated_at, created_at)
          VALUES (7, 1, 'checked', 'object-cleaned', 'obj_2', 'open', NULL, NULL, '2026-11-01T00:00:00.000Z'),
                 (8, 3, 'checked', 'object-cleaned', '2', 'satisfied', 'true', '2026-11-02T00:00:00.000Z', '2026-11-01T00:00:00.000Z');
        INSERT INTO blockers (id, object_id, kind, text, state, created_at)
          VALUES (9, 1, 'agent', 'hold', 'open', '2026-11-01T00:00:00.000Z');
        INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust,
          hostname, machine_id, os_user, brot_version, detail)
          VALUES (1, '2026-11-02T00:00:00.000Z', 'register', 2, 1, 'claude-code', 'human',
            'h', 'm', 'u', '0.11.0', '{}');
    ";

    // Path A: SQLite v13 -> v14 migration.
    let db_mig = fresh_v13_db("v14-full-parity-mig");
    Connection::open(&db_mig)
        .unwrap()
        .execute_batch(seed_sql)
        .unwrap();
    let store_mig = SqliteStore::open(&db_mig).unwrap();

    // Equivalent v13 dump (omitting `state` on blocker 9 to exercise MI01!).
    let base_dump = Dump::from_json(
        serde_json::json!({
            "format": "brot-export", "format_version": 1, "schema_version": 13,
            "brot_version": "0.11.0", "exported_at": "2026-11-06T00:00:00.000Z",
            "machine_id": "src-m",
            "tables": {
                "sessions": [{
                    "id": 1, "harness": "claude-code", "harness_session_id": "s-par",
                    "liveness": "active", "started_at": "2026-11-01T00:00:00.000Z"
                }],
                "objects": [
                    {
                        "id": 1, "type": "pr", "subtype": null,
                        "locator_key": "pr:https://github.com/Acme/Full/pull/0042/files",
                        "locator_json": "{\"url\":\"https://github.com/Acme/Full/pull/0042/files\"}",
                        "status": "active", "orphaned": 0, "needs_validation": 1,
                        "status_checked_at": "2026-11-01T00:00:00.000Z", "status_reason": "registered",
                        "created_at": "2026-11-01T00:00:00.000Z", "updated_at": "2026-11-01T00:00:00.000Z"
                    },
                    {
                        "id": 2, "type": "pr", "subtype": null,
                        "locator_key": "pr:http://www.github.com:443/acme/full/pull/42",
                        "locator_json": "{\"url\":\"http://www.github.com:443/acme/full/pull/42\"}",
                        "status": "cleaned", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-02T00:00:00.000Z", "status_reason": "cleaned",
                        "created_at": "2026-11-02T00:00:00.000Z", "updated_at": "2026-11-02T00:00:00.000Z"
                    },
                    {
                        "id": 3, "type": "file", "subtype": null,
                        "locator_key": "file:/w/dep", "locator_json": "{\"path\":\"/w/dep\"}",
                        "status": "ready", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-02T00:00:00.000Z", "status_reason": "ready",
                        "created_at": "2026-11-01T00:00:00.000Z", "updated_at": "2026-11-02T00:00:00.000Z"
                    },
                    {
                        "id": 4, "type": "file", "subtype": null,
                        "locator_key": "file:/w/other", "locator_json": "{\"path\":\"/w/other\"}",
                        "status": "active", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-01T00:00:00.000Z", "status_reason": "registered",
                        "created_at": "2026-11-01T00:00:00.000Z", "updated_at": "2026-11-01T00:00:00.000Z"
                    },
                    {
                        "id": 5, "type": "pr", "subtype": null,
                        "locator_key": "pr:https://github.com/Acme/Term/pull/9",
                        "locator_json": "{\"url\":\"https://github.com/Acme/Term/pull/9\"}",
                        "status": "cleaned", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-01T00:00:00.000Z", "status_reason": "verified close",
                        "created_at": "2026-11-01T00:00:00.000Z", "updated_at": "2026-11-01T00:00:00.000Z",
                        "close_verified": "verified", "close_rule": "X202",
                        "close_prior_status": "active", "close_bypass": 0
                    },
                    {
                        "id": 6, "type": "pr", "subtype": null,
                        "locator_key": "pr:https://github.com/acme/term/pull/9",
                        "locator_json": "{\"url\":\"https://github.com/acme/term/pull/9\"}",
                        "status": "gone", "orphaned": 0, "needs_validation": 0,
                        "status_checked_at": "2026-11-05T00:00:00.000Z", "status_reason": "gone later",
                        "created_at": "2026-11-02T00:00:00.000Z", "updated_at": "2026-11-05T00:00:00.000Z"
                    }
                ],
                "registrations": [
                    {
                        "id": 1, "object_id": 1, "session_id": 1,
                        "source": "hook", "origin": "post-tool-use:gh-pr-create",
                        "created_at": "2026-11-01T00:00:00.000Z"
                    },
                    {
                        "id": 2, "object_id": 2, "session_id": 1,
                        "source": "human", "origin": "argv:brot",
                        "created_at": "2026-11-02T00:00:00.000Z"
                    }
                ],
                "notes": [{
                    "object_id": 2, "session_id": 1,
                    "body": "note from loser", "created_at": "2026-11-02T00:00:00.000Z"
                }],
                "object_links": [
                    { "src": 3, "dst": 2, "kind": "depends_on", "created_at": "2026-11-01T00:00:00.000Z" },
                    { "src": 3, "dst": 4, "kind": "depends_on", "created_at": "2026-11-02T00:00:00.000Z" },
                    { "src": 4, "dst": 2, "kind": "depends_on", "created_at": "2026-11-03T00:00:00.000Z" },
                    { "src": 1, "dst": 2, "kind": "depends_on", "created_at": "2026-11-01T00:00:00.000Z" }
                ],
                "blockers": [
                    {
                        "id": 7, "object_id": 1, "kind": "checked",
                        "condition": "object-cleaned", "reference": "obj_2",
                        "state": "open", "created_at": "2026-11-01T00:00:00.000Z"
                    },
                    {
                        "id": 8, "object_id": 3, "kind": "checked",
                        "condition": "object-cleaned", "reference": "2",
                        "state": "satisfied", "last_result": "true",
                        "last_evaluated_at": "2026-11-02T00:00:00.000Z",
                        "created_at": "2026-11-01T00:00:00.000Z"
                    },
                    {
                        "id": 9, "object_id": 1, "kind": "agent",
                        "text": "hold", "created_at": "2026-11-01T00:00:00.000Z"
                    }
                ],
                "action_log": [{
                    "id": 1, "ts": "2026-11-02T00:00:00.000Z", "action": "register",
                    "object_id": 2, "session_id": 1, "harness": "claude-code",
                    "trust": "human", "hostname": "h", "machine_id": "m",
                    "os_user": "u", "brot_version": "0.11.0", "detail": "{}"
                }]
            }
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap();

    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::default_start();
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.12.0".to_owned(),
    };
    let human = Caller {
        session: None,
        source: Source::Human,
    };

    // Path B: SQLite db_import.
    let db_imp = support::fresh_db("v14-full-parity-sqlimp");
    let store_sqlimp = SqliteStore::open(&db_imp).unwrap();
    Services {
        store: &store_sqlimp,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    }
    .db_import(&human, &base_dump)
    .unwrap();

    // Path C: InMemoryStore db_import.
    let mem_dump = base_dump;
    let store_mem = InMemoryStore::new();
    Services {
        store: &store_mem,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    }
    .db_import(&human, &mem_dump)
    .unwrap();

    let extract = |s: &dyn bitrot_sanitation_core::store::Store| {
        read(s, |r| {
            let objs = r.objects(None)?;
            let regs: Vec<_> = objs
                .iter()
                .flat_map(|o| r.registrations(o.id).unwrap())
                .collect();
            let notes: Vec<_> = objs.iter().flat_map(|o| r.notes(o.id).unwrap()).collect();
            let links_3 = r.object_links(bitrot_sanitation_core::model::ObjectId(3))?;
            let blks = r.blockers(None)?;
            let actions_1 = r.actions(Some(bitrot_sanitation_core::model::ObjectId(1)))?;
            let floor_o = r.meta_get("id_floor.objects")?;
            let floor_b = r.meta_get("id_floor.blockers")?;
            let rekey = r.meta_get(REKEY_V14_META_KEY)?;
            Ok((
                objs, regs, notes, links_3, blks, actions_1, floor_o, floor_b, rekey,
            ))
        })
        .unwrap()
    };

    let mut a = extract(&store_mig);
    let b = extract(&store_sqlimp);
    let c = extract(&store_mem);
    // ADR-0001 §2.4 item 5 Step 5: `db_import` stamps `ValidationReason::Imported`
    // on imported rows with `needs_validation = true`, whereas local in-place
    // SQLite migration leaves local pre-v15 `validation_reason = None`.
    assert_eq!(b, c, "SQLite import vs InMemoryStore import full parity");
    assert_eq!(a.0[0].provenance.validation_reason, None);
    assert_eq!(
        b.0[0].provenance.validation_reason,
        Some(bitrot_sanitation_core::model::ValidationReason::Imported)
    );
    a.0[0].provenance.validation_reason =
        Some(bitrot_sanitation_core::model::ValidationReason::Imported);
    assert_eq!(a, b, "SQLite migration vs SQLite import full parity");
    assert_eq!(a, c, "SQLite migration vs InMemoryStore import full parity");
    // Verify MI02 link order for obj_3: (3->1) BEFORE (3->4)!
    assert_eq!(a.3.len(), 2);
    assert_eq!(a.3[0].dst, bitrot_sanitation_core::model::ObjectId(1));
    assert_eq!(a.3[1].dst, bitrot_sanitation_core::model::ObjectId(4));
    // Verify MI01 omitted state on blocker 9 kept obj_1 in Blocked!
    assert_eq!(
        a.0[0].status,
        bitrot_sanitation_core::model::Status::Blocked
    );
    // Verify n4: verified cleaned obj_5 beat gone obj_6!
    assert_eq!(
        a.0[3].status,
        bitrot_sanitation_core::model::Status::Cleaned
    );

    // Real F02 round trip: `db_export` from migrated SQLite -> `db_import` into fresh SQLite!
    let exported = Services {
        store: &store_mig,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    }
    .db_export()
    .unwrap();
    let db_rt = support::fresh_db("v14-full-parity-rt");
    let store_rt = SqliteStore::open(&db_rt).unwrap();
    Services {
        store: &store_rt,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    }
    .db_import(&human, &exported)
    .unwrap();
    assert_eq!(
        read(&store_rt, |r| r.meta_get("id_floor.blockers"))
            .unwrap()
            .as_deref(),
        Some("7"),
        "F02: id_floor.blockers survives real db_export -> db_import round trip"
    );
    let next_blk = bitrot_sanitation_core::store::write(&store_rt, |tx| {
        tx.insert_blocker(
            bitrot_sanitation_core::model::ObjectId(4),
            &bitrot_sanitation_core::model::NewBlocker {
                kind: bitrot_sanitation_core::model::BlockerKind::Agent,
                condition: None,
                reference: None,
                text: Some("after rt".to_owned()),
            },
            None,
            "2026-11-06T00:00:00.000Z",
        )
    })
    .unwrap();
    assert_eq!(next_blk, BlockerId(10));
}
