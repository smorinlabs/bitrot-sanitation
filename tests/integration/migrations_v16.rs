//! Migration 16 (`016_three_plane_and_harness_text.sql` + `migrate_v16_sqlite`)
//! and version-aware `db import` three-way parity suites covering every step of
//! ADR-0001 §2.4 across SQLite v15 -> v16 migration, SQLite v15 `db_import`,
//! and `InMemoryStore` v15 `db_import`.
#![allow(clippy::unwrap_used, reason = "test fixtures panic on setup failure")]

use std::path::PathBuf;

use bitrot_sanitation::sqlite::SqliteStore;
use bitrot_sanitation_core::clean::CleanEnv;
use bitrot_sanitation_core::context::{Caller, SessionRef};
use bitrot_sanitation_core::dbio::{Dump, REKEY_V14_META_KEY};
use bitrot_sanitation_core::fakes::{
    FakeCheckpoints, FakeForge, FakeForgeEffects, FakeFs, FakeGit, FakeGitRun, FakeLocks,
    FakeSignals, FakeTrash, FixedClock, FixedTokens,
};
use bitrot_sanitation_core::fs_contract::FsFixture;
use bitrot_sanitation_core::model::{
    Action, BackupRefState, BlockerState, Intent, LedgerState, ObjectId, ObservedConfidence,
    ObservedState, SessionId, Source, Status, ValidationReason,
};
use bitrot_sanitation_core::ports::{CleanPorts, Ports};
use bitrot_sanitation_core::service::{
    Checks, HostFacts, ListQuery, PurgeRequest, RegisterRequest, Scope, Services,
};
use bitrot_sanitation_core::store::{InMemoryStore, Store, read, write};
use bitrot_sanitation_core::types::RawLocator;
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::support;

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

fn fresh_v15_db(label: &str) -> support::TempDb {
    let db = support::fresh_db(label);
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(UNDO_V16).unwrap();
    conn.execute_batch("PRAGMA user_version = 15;").unwrap();
    db
}

/// Export raw SQLite tables from a v15 DB as a `schema_version = 15` `Dump`,
/// matching what an older `brot` v0.11 binary would write.
fn export_v15_dump(db: &std::path::Path) -> Dump {
    let conn = Connection::open(db).unwrap();
    let machine_id: String = conn
        .query_row("SELECT value FROM meta WHERE key = 'machine_id'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let table_names = [
        "sessions",
        "session_links",
        "objects",
        "registrations",
        "notes",
        "object_links",
        "blockers",
        "quarantine_items",
        "clean_claims",
        "backup_refs",
        "hook_events",
        "action_log",
        "meta",
    ];
    let mut tables = serde_json::Map::new();
    for table in table_names {
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .unwrap();
        let cols: Vec<String> = stmt.column_names().map(str::to_owned).collect();
        let rows: Vec<Value> = stmt
            .query_map([], |r| {
                let mut m = serde_json::Map::new();
                for (i, col) in cols.iter().enumerate() {
                    let v = match r.get_ref(i)? {
                        rusqlite::types::ValueRef::Null => Value::Null,
                        rusqlite::types::ValueRef::Integer(n) => Value::from(n),
                        rusqlite::types::ValueRef::Real(f) => Value::from(f),
                        rusqlite::types::ValueRef::Text(b) => {
                            Value::String(String::from_utf8_lossy(b).into_owned())
                        }
                        rusqlite::types::ValueRef::Blob(_) => Value::Null,
                    };
                    m.insert(col.clone(), v);
                }
                Ok(Value::Object(m))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        tables.insert(table.to_owned(), Value::Array(rows));
    }
    let payload = json!({
        "format": "brot-export",
        "format_version": 1,
        "schema_version": 15,
        "brot_version": "0.11.0",
        "exported_at": "2026-12-19T12:00:00.000Z",
        "machine_id": machine_id,
        "tables": tables,
    });
    Dump::from_json(payload.to_string().as_bytes()).unwrap()
}

fn import_dump_into(store: &dyn Store, dump: &Dump) {
    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::new("2026-12-20T00:00:00.000Z".parse().unwrap());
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
        store,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    }
    .db_import(&human, dump)
    .unwrap();
}

/// All 12 Step 1 backfill priority rules + Step 4 derived status recomputation
/// produce identical plane tuples and statuses across SQLite v15 -> v16
/// migration, SQLite v15 `db_import`, and `InMemoryStore` v15 `db_import`.
#[test]
fn v16_step1_all_twelve_backfill_priorities_and_step4_derived_status_parity() {
    let db_mig = fresh_v15_db("v16-step1-mig");
    {
        let conn = Connection::open(&db_mig).unwrap();
        let mid: String = conn
            .query_row("SELECT value FROM meta WHERE key = 'machine_id'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let sql = format!(
            "INSERT INTO sessions (id, harness, harness_session_id, start_source, started_at)
               VALUES (1, 'claude-code', 's1', 'startup', '2026-12-01T00:00:00.000Z');
             -- 1: Priority 1 (held quarantine_item with restore_started_at -> Restoring -> Cleaning)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at)
               VALUES (1, 'file', 'file:/w/p1', '{{\"path\":\"/w/p1\"}}', 'quarantined', '2026-12-01T00:00:00.000Z', 'quarantined', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');
             INSERT INTO quarantine_items (id, object_id, original_path, quarantine_path, method, state, created_at, moved_at, verified_at, restore_started_at)
               VALUES (1, 1, '/w/p1', '/q/1', 'rename', 'held', '2026-12-01T00:00:00.000Z', '2026-12-01T00:01:00.000Z', '2026-12-01T00:00:30.000Z', '2026-12-01T00:02:00.000Z');
             -- 2: Priority 2 (cleaning with clean_claims.prior_status = 'gone' -> absent/verified/claiming)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at)
               VALUES (2, 'file', 'file:/w/p2', '{{\"path\":\"/w/p2\"}}', 'cleaning', '2026-12-01T00:00:00.000Z', 'cleaning', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');
             INSERT INTO clean_claims (object_id, leader_id, prior_status, prior_reason, created_at)
               VALUES (2, 2, 'gone', 'missing', '2026-12-01T00:00:00.000Z');
             -- 3: Priority 3a (cleaning with prior_status = 'active' -> unknown/None/claiming)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at)
               VALUES (3, 'file', 'file:/w/p3a', '{{\"path\":\"/w/p3a\"}}', 'cleaning', '2026-12-01T00:00:00.000Z', 'cleaning', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');
             INSERT INTO clean_claims (object_id, leader_id, prior_status, prior_reason, created_at)
               VALUES (3, 3, 'active', 'registered', '2026-12-01T00:00:00.000Z');
             -- 4: Priority 3b (pre-v4 orphaned cleaning without claim row -> unknown/None/claiming)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at)
               VALUES (4, 'file', 'file:/w/p3b', '{{\"path\":\"/w/p3b\"}}', 'cleaning', '2026-12-01T00:00:00.000Z', 'cleaning', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');
             -- 5: Priority 4 (quarantined without restore_started_at -> absent/verified/quarantined)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at)
               VALUES (5, 'file', 'file:/w/p4', '{{\"path\":\"/w/p4\"}}', 'quarantined', '2026-12-01T00:00:00.000Z', 'quarantined', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');
             INSERT INTO quarantine_items (id, object_id, original_path, quarantine_path, method, state, created_at, moved_at, verified_at)
               VALUES (5, 5, '/w/p4', '/q/5', 'rename', 'held', '2026-12-01T00:00:00.000Z', '2026-12-01T00:01:00.000Z', '2026-12-01T00:00:30.000Z');
             -- 6: Priority 5 (keep -> pinned/unknown/None/none)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at)
               VALUES (6, 'file', 'file:/w/p5', '{{\"path\":\"/w/p5\"}}', 'keep', '2026-12-01T00:00:00.000Z', 'pinned', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');
             -- 7: Priority 6a (cleaned+unverified + newer disposing clean-manual -> unknown/None/disposed)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at, close_verified, close_rule, close_prior_status)
               VALUES (7, 'file', 'file:/w/p6a', '{{\"path\":\"/w/p6a\"}}', 'cleaned', '2026-12-01T00:00:00.000Z', 'marked cleaned', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', 'unverified', 'X101', 'active');
             INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version, detail)
               VALUES (10, '2026-12-01T00:01:00.000Z', 'clean-hook', 7, 1, 'claude-code', 'hook', 'h', '{mid}', 'u', '0.11.0', '{{}}'),
                      (11, '2026-12-01T00:02:00.000Z', 'clean-manual', 7, 1, 'claude-code', 'human', 'h', '{mid}', 'u', '0.11.0', '{{\"verified\":\"gone\"}}');
             -- 8: Priority 6b refusal -> stays Priority 7 (newer clean-manual with verified='exists' is a refused BROT503 probe!)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at, close_verified, close_rule, close_prior_status)
               VALUES (8, 'file', 'file:/w/p6b', '{{\"path\":\"/w/p6b\"}}', 'cleaned', '2026-12-01T00:00:00.000Z', 'auto-closed', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', 'unverified', 'X101', 'active');
             INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version, detail)
               VALUES (12, '2026-12-01T00:01:00.000Z', 'clean-hook', 8, 1, 'claude-code', 'hook', 'h', '{mid}', 'u', '0.11.0', '{{\"prior_needs_validation\":false}}'),
                      (13, '2026-12-01T00:02:00.000Z', 'clean-manual', 8, 1, 'claude-code', 'human', 'h', '{mid}', 'u', '0.11.0', '{{\"verified\":\"exists\"}}');
             -- 9: Priority 6c (cleaned+unverified + newer non-released Action::Clean -> unknown/None/disposed)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at, close_verified, close_rule, close_prior_status)
               VALUES (9, 'file', 'file:/w/p6c', '{{\"path\":\"/w/p6c\"}}', 'cleaned', '2026-12-01T00:00:00.000Z', 'cleaned', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', 'unverified', 'X101', 'active');
             INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version, detail)
               VALUES (14, '2026-12-01T00:01:00.000Z', 'clean-hook', 9, 1, 'claude-code', 'hook', 'h', '{mid}', 'u', '0.11.0', '{{}}'),
                      (15, '2026-12-01T00:02:00.000Z', 'clean', 9, 1, 'claude-code', 'human', 'h', '{mid}', 'u', '0.11.0', '{{\"mode\":\"close\"}}');
             -- 10: Priority 7a (hook-only unverified close with close_prior_status='keep' -> pinned/absent/unverified/none)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at, close_verified, close_rule, close_prior_status)
               VALUES (10, 'file', 'file:/w/p7a', '{{\"path\":\"/w/p7a\"}}', 'cleaned', '2026-12-01T00:00:00.000Z', 'auto-closed', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', 'unverified', 'X101', 'keep');
             INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version, detail)
               VALUES (16, '2026-12-01T00:01:00.000Z', 'clean-hook', 10, 1, 'claude-code', 'hook', 'h', '{mid}', 'u', '0.11.0', '{{\"prior_needs_validation\":false}}');
             -- 11: Priority 8 (cleaned + close_verified = 'verified' -> ephemeral/absent/verified/disposed)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at, close_verified, close_rule, close_prior_status)
               VALUES (11, 'file', 'file:/w/p8', '{{\"path\":\"/w/p8\"}}', 'cleaned', '2026-12-01T00:00:00.000Z', 'verified close', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', 'verified', 'X101', 'active');
             -- 12: Priority 9 (cleaned + close_verified IS NULL -> ephemeral/unknown/None/disposed)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at)
               VALUES (12, 'file', 'file:/w/p9', '{{\"path\":\"/w/p9\"}}', 'cleaned', '2026-12-01T00:00:00.000Z', 'cleaned', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');
             -- 13: Priority 10a (gone + single doctor-fix assume_lost -> ephemeral/unknown/None/abandoned)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at)
               VALUES (13, 'file', 'file:/w/p10a', '{{\"path\":\"/w/p10a\"}}', 'gone', '2026-12-01T00:00:00.000Z', 'assumed lost', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');
             INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version, detail)
               VALUES (17, '2026-12-01T00:03:00.000Z', 'doctor-fix', 13, NULL, NULL, 'human', 'h', '{mid}', 'u', '0.11.0', '{{\"assume_lost\":true}}');
             -- 14: Priority 10b (gone + group doctor-fix assume_lost via detail.members[] -> ephemeral/unknown/None/abandoned)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at)
               VALUES (14, 'file', 'file:/w/p10b', '{{\"path\":\"/w/p10b\"}}', 'gone', '2026-12-01T00:00:00.000Z', 'assumed lost', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');
             INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version, detail)
               VALUES (18, '2026-12-01T00:03:00.000Z', 'doctor-fix', 13, NULL, NULL, 'human', 'h', '{mid}', 'u', '0.11.0', '{{\"assume_lost\":true,\"members\":[\"obj_13\",\"obj_14\"]}}');
             -- 15: Priority 10c -> stays Priority 11 (gone with abandoned quarantine_item from released claim, NO assume_lost -> absent/verified/none)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at)
               VALUES (15, 'file', 'file:/w/p10c', '{{\"path\":\"/w/p10c\"}}', 'gone', '2026-12-01T00:00:00.000Z', 'missing', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');
             INSERT INTO quarantine_items (id, object_id, original_path, quarantine_path, method, state, created_at, closed_at)
               VALUES (15, 15, '/w/p10c', '/q/15', 'rename', 'abandoned', '2026-12-01T00:00:00.000Z', '2026-12-01T00:01:00.000Z');
             -- 16: Priority 12a (legacy 'ready' with zero blockers -> Active)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at)
               VALUES (16, 'file', 'file:/w/p12a', '{{\"path\":\"/w/p12a\"}}', 'ready', '2026-12-01T00:00:00.000Z', 'ready', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');
             -- 17: Priority 12b (legacy 'active' WITH open blocker -> Step 4 derives Blocked)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at)
               VALUES (17, 'file', 'file:/w/p12b', '{{\"path\":\"/w/p12b\"}}', 'active', '2026-12-01T00:00:00.000Z', 'registered', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');
             INSERT INTO blockers (id, object_id, kind, text, state, created_at)
               VALUES (1, 17, 'agent', 'hold', 'open', '2026-12-01T00:00:00.000Z');
             -- 18: Priority 12c (legacy 'blocked' with ZERO open blockers -> Step 4 derives Active)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at)
               VALUES (18, 'file', 'file:/w/p12c', '{{\"path\":\"/w/p12c\"}}', 'blocked', '2026-12-01T00:00:00.000Z', 'was blocked', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');"
        );
        conn.execute_batch(&sql).unwrap();
    }

    let dump = export_v15_dump(&db_mig);
    let store_mig = SqliteStore::open(&db_mig).unwrap();
    let store_sql = SqliteStore::open(&support::fresh_db("v16-step1-sqlimp")).unwrap();
    import_dump_into(&store_sql, &dump);
    let store_mem = InMemoryStore::new();
    import_dump_into(&store_mem, &dump);

    type PlaneExpectation = (
        i64,
        Status,
        Intent,
        ObservedState,
        Option<ObservedConfidence>,
        LedgerState,
    );
    let expected: &[PlaneExpectation] = &[
        (
            1,
            Status::Cleaning,
            Intent::Ephemeral,
            ObservedState::Unknown,
            None,
            LedgerState::Restoring,
        ),
        (
            2,
            Status::Cleaning,
            Intent::Ephemeral,
            ObservedState::Absent,
            Some(ObservedConfidence::Verified),
            LedgerState::Claiming,
        ),
        (
            3,
            Status::Cleaning,
            Intent::Ephemeral,
            ObservedState::Unknown,
            None,
            LedgerState::Claiming,
        ),
        (
            4,
            Status::Cleaning,
            Intent::Ephemeral,
            ObservedState::Unknown,
            None,
            LedgerState::Claiming,
        ),
        (
            5,
            Status::Quarantined,
            Intent::Ephemeral,
            ObservedState::Absent,
            Some(ObservedConfidence::Verified),
            LedgerState::Quarantined,
        ),
        (
            6,
            Status::Keep,
            Intent::Pinned,
            ObservedState::Unknown,
            None,
            LedgerState::None,
        ),
        (
            7,
            Status::Cleaned,
            Intent::Ephemeral,
            ObservedState::Unknown,
            None,
            LedgerState::Disposed,
        ),
        (
            8,
            Status::Active,
            Intent::Ephemeral,
            ObservedState::Absent,
            Some(ObservedConfidence::Unverified),
            LedgerState::None,
        ),
        (
            9,
            Status::Cleaned,
            Intent::Ephemeral,
            ObservedState::Unknown,
            None,
            LedgerState::Disposed,
        ),
        (
            10,
            Status::Keep,
            Intent::Pinned,
            ObservedState::Absent,
            Some(ObservedConfidence::Unverified),
            LedgerState::None,
        ),
        (
            11,
            Status::Cleaned,
            Intent::Ephemeral,
            ObservedState::Absent,
            Some(ObservedConfidence::Verified),
            LedgerState::Disposed,
        ),
        (
            12,
            Status::Cleaned,
            Intent::Ephemeral,
            ObservedState::Unknown,
            None,
            LedgerState::Disposed,
        ),
        (
            13,
            Status::Gone,
            Intent::Ephemeral,
            ObservedState::Unknown,
            None,
            LedgerState::Abandoned,
        ),
        (
            14,
            Status::Gone,
            Intent::Ephemeral,
            ObservedState::Unknown,
            None,
            LedgerState::Abandoned,
        ),
        (
            15,
            Status::Gone,
            Intent::Ephemeral,
            ObservedState::Absent,
            Some(ObservedConfidence::Verified),
            LedgerState::None,
        ),
        (
            16,
            Status::Active,
            Intent::Ephemeral,
            ObservedState::Unknown,
            None,
            LedgerState::None,
        ),
        (
            17,
            Status::Blocked,
            Intent::Ephemeral,
            ObservedState::Unknown,
            None,
            LedgerState::None,
        ),
        (
            18,
            Status::Active,
            Intent::Ephemeral,
            ObservedState::Unknown,
            None,
            LedgerState::None,
        ),
    ];

    for (label, store) in [
        ("sqlite-mig", &store_mig as &dyn Store),
        ("sqlite-imp", &store_sql as &dyn Store),
        ("mem-imp", &store_mem as &dyn Store),
    ] {
        for &(id, st, intent, obs, conf, ledger) in expected {
            let o = read(store, |r| r.object(ObjectId(id))).unwrap().unwrap();
            assert_eq!(
                (
                    o.status,
                    o.planes.intent,
                    o.planes.observed_state,
                    o.planes.observed_confidence,
                    o.planes.ledger_state,
                ),
                (st, intent, obs, conf, ledger),
                "{label} obj_{id}"
            );
        }
    }

    // Export the migrated v16 DB (which includes `obj_4`, a pre-v4 orphaned
    // `cleaning` row with zero `clean_claims`, AND `obj_1`, a `restoring` row)
    // and re-import into BOTH fresh SQLite and InMemoryStore (proving
    // `validate_v16_semantic_integrity` accepts every state Migration 16 creates!).
    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::new("2026-12-20T00:00:00.000Z".parse().unwrap());
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.12.0".to_owned(),
    };
    let migrated_export = Services {
        store: &store_mig,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    }
    .db_export()
    .unwrap();
    assert_eq!(migrated_export.schema_version, 16);
    let rt_sql = SqliteStore::open(&support::fresh_db("v16-step1-rt-sql")).unwrap();
    import_dump_into(&rt_sql, &migrated_export);
    let rt_mem = InMemoryStore::new();
    import_dump_into(&rt_mem, &migrated_export);
    assert_eq!(
        read(&rt_sql, |r| r.object(ObjectId(4)))
            .unwrap()
            .unwrap()
            .planes
            .ledger_state,
        LedgerState::Claiming
    );
    assert_eq!(
        read(&rt_mem, |r| r.object(ObjectId(4)))
            .unwrap()
            .unwrap()
            .planes
            .ledger_state,
        LedgerState::Claiming
    );

    // SQLite `sessions.harness` CHECK rejects leading/trailing whitespace just
    // like Rust `HarnessSlug::try_new`.
    let conn = Connection::open(&db_mig).unwrap();
    assert!(
        conn.execute(
            "INSERT INTO sessions (harness, harness_session_id, started_at) VALUES (' claude-code ', 'ws-bad', '2026-12-20T00:00:00.000Z')",
            []
        )
        .is_err(),
        "sessions.harness CHECK must reject leading/trailing whitespace"
    );
}

/// Step 2 validation provenance recovery on unverified closes + Step 5
/// post-Step-3 `ValidationReason::Imported` ordering on `db_import`.
#[test]
fn v16_step2_unverified_close_validation_provenance_and_step5_import_order() {
    let db_mig = fresh_v15_db("v16-step2-mig");
    {
        let conn = Connection::open(&db_mig).unwrap();
        let mid: String = conn
            .query_row("SELECT value FROM meta WHERE key = 'machine_id'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let sql = format!(
            "INSERT INTO sessions (id, harness, harness_session_id, start_source, started_at)
               VALUES (1, 'claude-code', 's1', 'startup', '2026-12-01T00:00:00.000Z');
             -- 1: explicit prior_needs_validation=true, prior_validation_reason='hook-capture'
             INSERT INTO objects (id, type, locator_key, locator_json, status, needs_validation, status_checked_at, status_reason, created_at, updated_at, close_verified, close_rule, close_prior_status, creation_proving)
               VALUES (1, 'file', 'file:/w/s2-1', '{{\"path\":\"/w/s2-1\"}}', 'cleaned', 0, '2026-12-01T00:00:00.000Z', 'auto-closed', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', 'unverified', 'X101', 'active', 1);
             INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version, detail)
               VALUES (1, '2026-12-01T00:01:00.000Z', 'clean-hook', 1, 1, 'claude-code', 'hook', 'h', '{mid}', 'u', '0.11.0', '{{\"prior_needs_validation\":true,\"prior_validation_reason\":\"hook-capture\"}}');
             -- 2: explicit prior_needs_validation=false
             INSERT INTO objects (id, type, locator_key, locator_json, status, needs_validation, status_checked_at, status_reason, created_at, updated_at, close_verified, close_rule, close_prior_status)
               VALUES (2, 'file', 'file:/w/s2-2', '{{\"path\":\"/w/s2-2\"}}', 'cleaned', 0, '2026-12-01T00:00:00.000Z', 'auto-closed', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', 'unverified', 'X101', 'active');
             INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version, detail)
               VALUES (2, '2026-12-01T00:01:00.000Z', 'clean-hook', 2, 1, 'claude-code', 'hook', 'h', '{mid}', 'u', '0.11.0', '{{\"prior_needs_validation\":false}}');
             -- 3: absent prior_needs_validation on hook-only unvalidated row -> conservatively gated true
             INSERT INTO objects (id, type, locator_key, locator_json, status, needs_validation, status_checked_at, status_reason, created_at, updated_at, close_verified, close_rule, close_prior_status)
               VALUES (3, 'file', 'file:/w/s2-3', '{{\"path\":\"/w/s2-3\"}}', 'cleaned', 0, '2026-12-01T00:00:00.000Z', 'auto-closed', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', 'unverified', 'X101', 'active');
             INSERT INTO registrations (id, object_id, session_id, source, origin, created_at)
               VALUES (3, 3, 1, 'hook', 'post-tool-use:write', '2026-12-01T00:00:00.000Z');
             INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version, detail)
               VALUES (3, '2026-12-01T00:01:00.000Z', 'clean-hook', 3, 1, 'claude-code', 'hook', 'h', '{mid}', 'u', '0.11.0', '{{}}');
             -- 4: absent prior_needs_validation on human-registered row -> false
             INSERT INTO objects (id, type, locator_key, locator_json, status, needs_validation, status_checked_at, status_reason, created_at, updated_at, close_verified, close_rule, close_prior_status)
               VALUES (4, 'file', 'file:/w/s2-4', '{{\"path\":\"/w/s2-4\"}}', 'cleaned', 0, '2026-12-01T00:00:00.000Z', 'auto-closed', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', 'unverified', 'X101', 'active');
             INSERT INTO registrations (id, object_id, session_id, source, origin, created_at)
               VALUES (4, 4, 1, 'human', 'argv:brot', '2026-12-01T00:00:00.000Z');
             INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version, detail)
               VALUES (4, '2026-12-01T00:01:00.000Z', 'clean-hook', 4, 1, 'claude-code', 'hook', 'h', '{mid}', 'u', '0.11.0', '{{}}');"
        );
        conn.execute_batch(&sql).unwrap();
    }

    let dump = export_v15_dump(&db_mig);
    let store_mig = SqliteStore::open(&db_mig).unwrap();
    let store_sql = SqliteStore::open(&support::fresh_db("v16-step2-sqlimp")).unwrap();
    import_dump_into(&store_sql, &dump);
    let store_mem = InMemoryStore::new();
    import_dump_into(&store_mem, &dump);

    // Local migration preserves HookCapture on obj_1.
    let m1 = read(&store_mig, |r| r.object(ObjectId(1)))
        .unwrap()
        .unwrap();
    assert!(m1.needs_validation);
    assert_eq!(
        m1.provenance.validation_reason,
        Some(ValidationReason::HookCapture)
    );
    assert!(
        !read(&store_mig, |r| r.object(ObjectId(2)))
            .unwrap()
            .unwrap()
            .needs_validation
    );
    assert!(
        read(&store_mig, |r| r.object(ObjectId(3)))
            .unwrap()
            .unwrap()
            .needs_validation
    );
    assert!(
        !read(&store_mig, |r| r.object(ObjectId(4)))
            .unwrap()
            .unwrap()
            .needs_validation
    );

    // Both `db_import` targets run Step 5 AFTER Step 3 so obj_1 & obj_3 are
    // stamped `ValidationReason::Imported` and `creation_proving = false`.
    for (label, store) in [
        ("sqlite-imp", &store_sql as &dyn Store),
        ("mem-imp", &store_mem as &dyn Store),
    ] {
        let o1 = read(store, |r| r.object(ObjectId(1))).unwrap().unwrap();
        assert!(o1.needs_validation, "{label}");
        assert_eq!(
            o1.provenance.validation_reason,
            Some(ValidationReason::Imported),
            "{label}: Step 5 must override Step 2 hook-capture with Imported"
        );
        assert!(!o1.provenance.creation_proving, "{label}");
        assert!(
            !read(store, |r| r.object(ObjectId(2)))
                .unwrap()
                .unwrap()
                .needs_validation,
            "{label}"
        );
        let o3 = read(store, |r| r.object(ObjectId(3))).unwrap().unwrap();
        assert!(o3.needs_validation, "{label}");
        assert_eq!(
            o3.provenance.validation_reason,
            Some(ValidationReason::Imported),
            "{label}"
        );
        // On db_import, absent `prior_needs_validation` has no local registrations
        // on the target machine, so Step 2 + Step 5 conservatively gate it as Imported!
        let o4 = read(store, |r| r.object(ObjectId(4))).unwrap().unwrap();
        assert!(
            o4.needs_validation,
            "{label}: foreign human reg with absent prior_nv is gated"
        );
        assert_eq!(
            o4.provenance.validation_reason,
            Some(ValidationReason::Imported),
            "{label}"
        );
    }
}

/// Step 3a: post-hold quarantine split allocates strictly above `id_floor.objects`,
/// moves post-hold registrations/notes/blockers, repoints ONLY post-hold inbound
/// `object-cleaned` blockers & `added: true` `object_links`, stamps local vs
/// `"imported-migration-16"` `machine_id`, isolates `scope::object_owners` &
/// `scope::inferred_only`, and keeps post-hold dependents blocked after purging `old_id`.
#[test]
fn v16_step3a_post_hold_quarantine_split_deps_purge_and_scope() {
    let db_mig = fresh_v15_db("v16-step3a-mig");
    let local_mid: String;
    {
        let conn = Connection::open(&db_mig).unwrap();
        local_mid = conn
            .query_row("SELECT value FROM meta WHERE key = 'machine_id'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let sql = format!(
            "INSERT INTO meta (key, value) VALUES ('id_floor.objects', '50');
             INSERT INTO sessions (id, harness, harness_session_id, start_source, started_at)
               VALUES (1, 'claude-code', 's-pre', 'startup', '2026-12-01T00:00:00.000Z'),
                      (2, 'codex', 's-post', 'startup', '2026-12-02T00:00:00.000Z');
             -- obj 1: quarantined with post-hold local registration + notes + blockers + inbound deps
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at, lifetime)
               VALUES (1, 'file', 'file:/w/recreated', '{{\"path\":\"/w/recreated\"}}', 'quarantined', '2026-12-01T02:00:00.000Z', 'quarantined', '2026-12-01T00:00:00.000Z', '2026-12-02T00:00:00.000Z', 1);
             -- obj 2: dep_pre (depends on obj_1 BEFORE hold, plus no-op duplicate link added=false AFTER hold)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at)
               VALUES (2, 'file', 'file:/w/dep-pre', '{{\"path\":\"/w/dep-pre\"}}', 'blocked', '2026-12-01T00:00:00.000Z', '1 open blocker', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z');
             -- obj 3: dep_post (depends on obj_1 AFTER hold with added=true)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at)
               VALUES (3, 'file', 'file:/w/dep-post', '{{\"path\":\"/w/dep-post\"}}', 'blocked', '2026-12-02T00:00:00.000Z', '1 open blocker', '2026-12-02T00:00:00.000Z', '2026-12-02T00:00:00.000Z');
             -- obj 4: quarantined with a FOREIGN-machine post-hold registration (must get 'imported-migration-16')
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at, lifetime)
               VALUES (4, 'file', 'file:/w/foreign-recreated', '{{\"path\":\"/w/foreign-recreated\"}}', 'quarantined', '2026-12-01T02:00:00.000Z', 'quarantined', '2026-12-01T00:00:00.000Z', '2026-12-02T00:00:00.000Z', 1);

             INSERT INTO quarantine_items (id, object_id, original_path, quarantine_path, method, state, created_at, moved_at, attempt_token, area_id, verified_at)
               VALUES (1, 1, '/w/recreated', '/data/quarantine/{local_mid}/1/1/item/recreated', 'rename', 'held', '2026-12-01T01:00:00.000Z', '2026-12-01T02:00:00.000Z', 'tok-1', 'area-1', '2026-12-01T01:30:00.000Z'),
                      (2, 4, '/w/foreign-recreated', '/data/quarantine/{local_mid}/4/2/item/foreign', 'rename', 'held', '2026-12-01T01:00:00.000Z', '2026-12-01T02:00:00.000Z', 'tok-4', 'area-1', '2026-12-01T01:30:00.000Z');

             INSERT INTO registrations (id, object_id, session_id, source, origin, created_at, lifetime)
               VALUES (1, 1, 1, 'agent', 'argv:pre', '2026-12-01T00:00:00.000Z', 0),
                      (2, 1, 2, 'agent', 'argv:post', '2026-12-02T00:00:00.000Z', 0),
                      (3, 4, 2, 'agent', 'argv:foreign', '2026-12-02T00:00:00.000Z', 0);

             -- Note 1: pre-hold; Note 2: after hold AND sharing the EXACT SAME timestamp
             -- as post-hold reg_2 (action 13 < action 20 — MUST stay on old_id!);
             -- Note 3: after post-hold reg_2 with the same timestamp (action 21 > action 20 — MUST move to new_id!).
             INSERT INTO notes (id, object_id, session_id, body, created_at)
               VALUES (1, 1, 1, 'pre-note', '2026-12-01T00:10:00.000Z'),
                      (2, 1, 1, 'between-hold-and-rereg-note', '2026-12-02T00:00:00.000Z'),
                      (3, 1, 2, 'post-note', '2026-12-02T00:00:00.000Z');

             INSERT INTO object_links (src, dst, kind, created_at)
               VALUES (2, 1, 'depends_on', '2026-12-01T00:20:00.000Z'),
                      (3, 1, 'depends_on', '2026-12-02T00:20:00.000Z');

             INSERT INTO blockers (id, object_id, kind, condition, reference, text, state, created_at)
               VALUES (1, 1, 'agent', NULL, NULL, 'pre-own-blk', 'open', '2026-12-01T00:15:00.000Z'),
                      (2, 2, 'checked', 'object-cleaned', 'obj_1', NULL, 'open', '2026-12-01T00:20:00.000Z'),
                      (3, 1, 'agent', NULL, NULL, 'post-own-blk', 'open', '2026-12-02T00:15:00.000Z'),
                      (4, 3, 'checked', 'object-cleaned', 'obj_1', NULL, 'open', '2026-12-02T00:20:00.000Z');

             INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version, detail)
               VALUES
                 -- Pre-hold on obj 1
                 (1, '2026-12-01T00:00:00.000Z', 'register', 1, 1, 'claude-code', 'agent', 'h', '{local_mid}', 'u', '0.11.0', '{{\"registration\":\"reg_1\"}}'),
                 (2, '2026-12-01T00:10:00.000Z', 'note', 1, 1, 'claude-code', 'agent', 'h', '{local_mid}', 'u', '0.11.0', '{{}}'),
                 (3, '2026-12-01T00:15:00.000Z', 'blocker-add', 1, 1, 'claude-code', 'agent', 'h', '{local_mid}', 'u', '0.11.0', '{{\"blocker\":\"blk_1\"}}'),
                 (4, '2026-12-01T00:20:00.000Z', 'blocker-add', 2, 1, 'claude-code', 'agent', 'h', '{local_mid}', 'u', '0.11.0', '{{\"blocker\":\"blk_2\"}}'),
                 (5, '2026-12-01T00:20:00.000Z', 'link', 2, 1, 'claude-code', 'agent', 'h', '{local_mid}', 'u', '0.11.0', '{{\"depends_on\":\"obj_1\",\"added\":true}}'),
                 -- Hold watermarks
                 (10, '2026-12-01T02:00:00.000Z', 'clean', 1, 1, 'claude-code', 'agent', 'h', '{local_mid}', 'u', '0.11.0', '{{}}'),
                 (11, '2026-12-01T02:00:00.000Z', 'clean', 4, 1, 'claude-code', 'agent', 'h', '{local_mid}', 'u', '0.11.0', '{{}}'),
                 -- Note written after hold but BEFORE post-hold registration, sharing the
                 -- EXACT SAME timestamp as action 20 (reg_2): action-log order MUST win
                 -- so this note stays on old_id!
                 (13, '2026-12-02T00:00:00.000Z', 'note', 1, 1, 'claude-code', 'agent', 'h', '{local_mid}', 'u', '0.11.0', '{{}}'),
                 -- Pre-import post-hold registration on obj 4 (even with local_mid!) BEFORE Action::Import (id=15):
                 -- MUST receive sentinel 'imported-migration-16' and NEVER be promoted to local!
                 (12, '2026-12-01T03:00:00.000Z', 'register', 4, 2, 'codex', 'agent', 'h', '{local_mid}', 'u', '0.11.0', '{{\"registration\":\"reg_3\"}}'),
                 (15, '2026-12-01T12:00:00.000Z', 'import', NULL, NULL, NULL, 'human', 'h', '{local_mid}', 'u', '0.11.0', '{{}}'),
                 -- Post-import local post-hold registration + notes + blockers + links on obj 1
                 (20, '2026-12-02T00:00:00.000Z', 'register', 1, 2, 'codex', 'agent', 'h', '{local_mid}', 'u', '0.11.0', '{{\"registration\":\"reg_2\"}}'),
                 (21, '2026-12-02T00:00:00.000Z', 'note', 1, 2, 'codex', 'agent', 'h', '{local_mid}', 'u', '0.11.0', '{{}}'),
                 (22, '2026-12-02T00:15:00.000Z', 'blocker-add', 1, 2, 'codex', 'agent', 'h', '{local_mid}', 'u', '0.11.0', '{{\"blocker\":\"blk_3\"}}'),
                 (23, '2026-12-02T00:20:00.000Z', 'blocker-add', 3, 2, 'codex', 'agent', 'h', '{local_mid}', 'u', '0.11.0', '{{\"blocker\":\"blk_4\"}}'),
                 (24, '2026-12-02T00:20:00.000Z', 'link', 3, 2, 'codex', 'agent', 'h', '{local_mid}', 'u', '0.11.0', '{{\"depends_on\":\"obj_1\",\"added\":true}}'),
                 -- Duplicate no-op link from dep_pre with added=false MUST NOT repoint dep_pre!
                 (25, '2026-12-02T00:25:00.000Z', 'link', 2, 2, 'codex', 'agent', 'h', '{local_mid}', 'u', '0.11.0', '{{\"depends_on\":\"obj_1\",\"added\":false}}');"
        );
        conn.execute_batch(&sql).unwrap();
    }

    let dump = export_v15_dump(&db_mig);
    let store_mig = SqliteStore::open(&db_mig).unwrap();
    let store_sql = SqliteStore::open(&support::fresh_db("v16-step3a-sqlimp")).unwrap();
    import_dump_into(&store_sql, &dump);
    let store_mem = InMemoryStore::new();
    import_dump_into(&store_mem, &dump);

    for (label, is_local_mig, store) in [
        ("sqlite-mig", true, &store_mig as &dyn Store),
        ("sqlite-imp", false, &store_sql as &dyn Store),
        ("mem-imp", false, &store_mem as &dyn Store),
    ] {
        // old_id (1) stays strictly quarantined.
        let old = read(store, |r| r.object(ObjectId(1))).unwrap().unwrap();
        assert_eq!(old.status, Status::Quarantined, "{label}");
        assert_eq!(old.planes.ledger_state, LedgerState::Quarantined, "{label}");

        // Live row at `file:/w/recreated` is newly allocated strictly above id_floor=50!
        let new_live = read(store, |r| r.object_by_locator("file", "file:/w/recreated"))
            .unwrap()
            .unwrap();
        assert!(new_live.id.0 > 50, "{label}: {} must be > 50", new_live.id);
        assert_eq!(
            new_live.status,
            Status::Blocked,
            "{label}: post-hold blocker moved"
        );
        assert_eq!(new_live.planes.ledger_state, LedgerState::None, "{label}");

        // Registrations moved & lifetime aligned.
        let old_regs = read(store, |r| r.registrations(ObjectId(1))).unwrap();
        assert_eq!(old_regs.len(), 1, "{label}");
        assert_eq!(old_regs[0].session_id, Some(SessionId(1)), "{label}");
        let new_regs = read(store, |r| r.registrations(new_live.id)).unwrap();
        assert_eq!(new_regs.len(), 1, "{label}");
        assert_eq!(new_regs[0].session_id, Some(SessionId(2)), "{label}");
        assert_eq!(new_regs[0].lifetime, new_live.lifetime, "{label}");

        // Notes split cleanly: pre-hold AND between-hold-and-rereg notes stay on old_id;
        // ONLY notes at/after post-hold registration move to new_live!
        let old_notes = read(store, |r| r.notes(ObjectId(1))).unwrap();
        assert_eq!(old_notes.len(), 2, "{label}: {old_notes:?}");
        assert_eq!(old_notes[0].body, "pre-note", "{label}");
        assert_eq!(old_notes[1].body, "between-hold-and-rereg-note", "{label}");
        let new_notes = read(store, |r| r.notes(new_live.id)).unwrap();
        assert_eq!(new_notes.len(), 1, "{label}");
        assert_eq!(new_notes[0].body, "post-note", "{label}");

        // Owned blockers split cleanly.
        let old_blks = read(store, |r| r.blockers(Some(ObjectId(1)))).unwrap();
        assert_eq!(old_blks.len(), 1, "{label}");
        assert_eq!(old_blks[0].text.as_deref(), Some("pre-own-blk"), "{label}");
        let new_blks = read(store, |r| r.blockers(Some(new_live.id))).unwrap();
        assert_eq!(new_blks.len(), 1, "{label}");
        assert_eq!(new_blks[0].text.as_deref(), Some("post-own-blk"), "{label}");

        // Inbound dependencies: dep_pre stays on obj_1 (despite added=false), dep_post repoints to new_live!
        let dep_pre_links = read(store, |r| r.object_links(ObjectId(2))).unwrap();
        assert_eq!(dep_pre_links.len(), 1, "{label}");
        assert_eq!(
            dep_pre_links[0].dst,
            ObjectId(1),
            "{label}: added=false must not repoint dep_pre"
        );
        let dep_post_links = read(store, |r| r.object_links(ObjectId(3))).unwrap();
        assert_eq!(dep_post_links.len(), 1, "{label}");
        assert_eq!(dep_post_links[0].dst, new_live.id, "{label}");

        let dep_pre_blk = &read(store, |r| r.blockers(Some(ObjectId(2)))).unwrap()[0];
        assert_eq!(dep_pre_blk.reference.as_deref(), Some("obj_1"), "{label}");
        let dep_post_blk = &read(store, |r| r.blockers(Some(ObjectId(3)))).unwrap()[0];
        assert_eq!(
            dep_post_blk.reference.as_deref(),
            Some(new_live.id.to_string().as_str()),
            "{label}"
        );

        // Synthetic Action::Register machine_id check (local vs foreign vs db_import).
        let new_acts = read(store, |r| r.actions(Some(new_live.id))).unwrap();
        assert_eq!(new_acts.len(), 1, "{label}");
        assert_eq!(new_acts[0].action, Action::Register, "{label}");
        if is_local_mig {
            assert_eq!(new_acts[0].machine_id, local_mid, "{label}");
        } else {
            assert_eq!(new_acts[0].machine_id, "imported-migration-16", "{label}");
        }
        let foreign_live = read(store, |r| {
            r.object_by_locator("file", "file:/w/foreign-recreated")
        })
        .unwrap()
        .unwrap();
        let foreign_acts = read(store, |r| r.actions(Some(foreign_live.id))).unwrap();
        assert_eq!(
            foreign_acts[0].machine_id, "imported-migration-16",
            "{label}: foreign registration must never be promoted to local machine_id"
        );

        // Scope attribution via `Services::object_list` (which invokes both
        // `scope::object_owners` and `scope::inferred_only`): session 1 owns
        // `old_id` (and NOT `new_live`), while session 2 owns `new_live` (and
        // NOT `old_id`)!
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let forge = FakeForge::default();
        let clock = FixedClock::new("2026-12-20T02:00:00.000Z".parse().unwrap());
        let types = bitrot_sanitation_core::types::builtin_registry();
        let host = HostFacts {
            hostname: "h".to_owned(),
            os_user: "u".to_owned(),
            brot_version: "0.12.0".to_owned(),
        };
        let svc = Services {
            store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        let all_statuses = vec![
            Status::Active,
            Status::Blocked,
            Status::Keep,
            Status::Cleaning,
            Status::Quarantined,
            Status::Cleaned,
            Status::Gone,
        ];
        let s1_caller = Caller {
            session: Some(SessionRef::Id(SessionId(1))),
            source: Source::Agent,
        };
        let s2_caller = Caller {
            session: Some(SessionRef::Id(SessionId(2))),
            source: Source::Agent,
        };
        let s1_list: Vec<ObjectId> = svc
            .object_list(
                &s1_caller,
                &ListQuery {
                    scope: Scope::default(),
                    statuses: all_statuses.clone(),
                    ..ListQuery::default()
                },
            )
            .unwrap()
            .into_iter()
            .map(|o| o.id)
            .collect();
        assert!(
            s1_list.contains(&ObjectId(1)) && !s1_list.contains(&new_live.id),
            "{label}: session 1 must see old_id and NOT new_live: {s1_list:?}"
        );
        let s2_list: Vec<ObjectId> = svc
            .object_list(
                &s2_caller,
                &ListQuery {
                    scope: Scope::default(),
                    statuses: all_statuses,
                    ..ListQuery::default()
                },
            )
            .unwrap()
            .into_iter()
            .map(|o| o.id)
            .collect();
        // Session 2's D-21 scope (`related_objects`) includes `new_live` via
        // the synthetic `Action::Register` appended by Step 3a.4! (Strict live
        // ownership isolation of `old_id` vs `new_live` in `scope::object_owners`
        // and `scope::inferred_only` is verified directly in `scope::tests`.)
        assert!(
            s2_list.contains(&new_live.id),
            "{label}: session 2 must see new_live via synthetic register action: {s2_list:?}"
        );

        // Mandatory regression: REAL `Services::quarantine_purge` on `old_id`
        // (through `delete_payload` -> `purged_tx` -> `contained::recorded_after_hold`)
        // MUST cleanly purge `old_id` to `Status::Cleaned` (`LedgerState::Disposed`)
        // without colliding with `new_live` on `objects_live_locator`, satisfy
        // `dep_pre`, and keep `dep_post` blocked on `new_live`!
        let area_root = format!("/data/quarantine/{local_mid}");
        let attempt_dir = format!("{area_root}/1/1");
        let item_path = format!("{attempt_dir}/item/recreated");
        fs.dir("/db")
            .dir(format!("{attempt_dir}/item"))
            .write(
                format!("{area_root}/area.json"),
                br#"{"format":1,"area_id":"area-1"}"#,
            )
            .write(
                format!("{attempt_dir}/record.json"),
                br#"{"format":1,"attempt_token":"tok-1"}"#,
            )
            .write(&item_path, b"old-payload");
        let git_run = FakeGitRun::new();
        let forge_effects = FakeForgeEffects::new();
        let trash = FakeTrash::new();
        let locks = FakeLocks::new();
        let signals = FakeSignals::new();
        let tokens = FixedTokens::new();
        let checkpoints = FakeCheckpoints::new();
        let clean_env = CleanEnv {
            db_dir: PathBuf::from("/data"),
            db_file: PathBuf::from("/data/brot.db"),
            uid: FakeFs::UID,
            home: PathBuf::from("/home/u"),
            data_dir: PathBuf::from("/data"),
            config_paths: Vec::new(),
        };
        let clean_ports = CleanPorts {
            at: &fs,
            fs: &fs,
            mounts: &fs,
            git: &git_run,
            forge: &forge_effects,
            trash: &trash,
            locks: &locks,
            signals: &signals,
            tokens: &tokens,
            checkpoints: &checkpoints,
            digest: &bitrot_sanitation_core::fakes::FakeDigest,
            env: &clean_env,
        };
        let human = Caller {
            session: None,
            source: Source::Human,
        };
        let confirm = |_: &str| Ok(true);
        let purge_report = svc
            .quarantine_purge(
                &human,
                &PurgeRequest {
                    older_than: None,
                    dry_run: false,
                    yes: true,
                    no_input: true,
                    stdin_tty: false,
                    ids: &[ObjectId(1)],
                    retention: jiff::SignedDuration::from_hours(24 * 7),
                    max_size_bytes: None,
                    confirm: &confirm,
                },
                &clean_ports,
            )
            .unwrap();
        assert_eq!(purge_report.purged.len(), 1, "{label}: {purge_report:?}");
        assert!(purge_report.skipped.is_empty(), "{label}: {purge_report:?}");
        let old_after = read(store, |r| r.object(ObjectId(1))).unwrap().unwrap();
        assert_eq!(old_after.status, Status::Cleaned, "{label}");
        assert_eq!(
            old_after.planes.ledger_state,
            LedgerState::Disposed,
            "{label}"
        );
        assert!(
            !fs.exists(std::path::Path::new(&item_path)),
            "{label}: payload deleted cleanly during real purge"
        );
        svc.blocker_evaluate(&human, Scope::All, &forge, Checks::Skip("test"))
            .unwrap();
        let dep_pre_after = &read(store, |r| r.blockers(Some(ObjectId(2)))).unwrap()[0];
        assert_eq!(
            dep_pre_after.state,
            BlockerState::Satisfied,
            "{label}: dep_pre unblocks when old_id purged"
        );
        let dep_post_after = &read(store, |r| r.blockers(Some(ObjectId(3)))).unwrap()[0];
        assert_eq!(
            dep_post_after.state,
            BlockerState::Open,
            "{label}: dep_post MUST stay blocked on new_live"
        );
    }
}

/// Step 3b: universal held `backup_refs` separation by recovery generation
/// across ALL ledger states (`none` live/`gone`, `claiming`, `quarantined`,
/// `restoring`, `disposed` with grouped worktree primary+`.private/`, `abandoned`),
/// clearing `quarantine_item_id`, appending `backup_ref_detached` `DoctorFix`,
/// passing v16 export->import validation, and surviving `prune_objects` cleanly.
#[test]
fn v16_step3b_universal_backup_refs_separation_roundtrip_and_prune_safety() {
    let db_mig = fresh_v15_db("v16-step3b-mig");
    {
        let conn = Connection::open(&db_mig).unwrap();
        let mid: String = conn
            .query_row("SELECT value FROM meta WHERE key = 'machine_id'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let sql = format!(
            "INSERT INTO meta (key, value) VALUES ('id_floor.objects', '20');
             -- 1: none (live active) with unlinked held backup_ref -> detached
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at, repo_common_dir)
               VALUES (1, 'branch', 'branch:/r/.git#refs/heads/b1', '{{\"repo\":\"/r/.git\",\"ref\":\"refs/heads/b1\"}}', 'active', '2026-12-01T00:00:00.000Z', 'registered', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', '/r/.git');
             INSERT INTO backup_refs (id, object_id, quarantine_item_id, repo_common_dir, ref_name, sha, created_at, state)
               VALUES (1, 1, NULL, '/r/.git', 'refs/brot/backup/1/1', '1111111111111111111111111111111111111111', '2026-12-01T00:01:00.000Z', 'held');
             -- 2: none (gone) with unlinked held backup_ref -> detached
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at, repo_common_dir)
               VALUES (2, 'branch', 'branch:/r/.git#refs/heads/b2', '{{\"repo\":\"/r/.git\",\"ref\":\"refs/heads/b2\"}}', 'gone', '2026-12-01T00:00:00.000Z', 'missing', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', '/r/.git');
             INSERT INTO backup_refs (id, object_id, quarantine_item_id, repo_common_dir, ref_name, sha, created_at, state)
               VALUES (2, 2, NULL, '/r/.git', 'refs/brot/backup/2/1', '2222222222222222222222222222222222222222', '2026-12-01T00:01:00.000Z', 'held');
             -- 3: claiming with unlinked held backup_ref -> detached
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at, repo_common_dir)
               VALUES (3, 'branch', 'branch:/r/.git#refs/heads/b3', '{{\"repo\":\"/r/.git\",\"ref\":\"refs/heads/b3\"}}', 'cleaning', '2026-12-01T00:00:00.000Z', 'cleaning', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', '/r/.git');
             INSERT INTO clean_claims (object_id, leader_id, prior_status, prior_reason, created_at)
               VALUES (3, 3, 'active', 'registered', '2026-12-01T00:00:00.000Z');
             INSERT INTO backup_refs (id, object_id, quarantine_item_id, repo_common_dir, ref_name, sha, created_at, state)
               VALUES (3, 3, NULL, '/r/.git', 'refs/brot/backup/3/1', '3333333333333333333333333333333333333333', '2026-12-01T00:01:00.000Z', 'held');
             -- 4: quarantined with 1 archive-linked (kept!) + 1 older unlinked (detached!)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at, repo_common_dir)
               VALUES (4, 'worktree', 'worktree:/r/.git#/w/wt4', '{{\"repo\":\"/r/.git\",\"path\":\"/w/wt4\"}}', 'quarantined', '2026-12-01T00:00:00.000Z', 'quarantined', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', '/r/.git');
             INSERT INTO quarantine_items (id, object_id, original_path, quarantine_path, method, state, created_at, moved_at, verified_at)
               VALUES (4, 4, '/w/wt4', '/q/4', 'rename', 'held', '2026-12-01T00:02:00.000Z', '2026-12-01T00:03:00.000Z', '2026-12-01T00:02:30.000Z');
             INSERT INTO backup_refs (id, object_id, quarantine_item_id, repo_common_dir, ref_name, sha, created_at, state)
               VALUES (4, 4, 4, '/r/.git', 'refs/brot/backup/4/2', '4444444444444444444444444444444444444444', '2026-12-01T00:02:00.000Z', 'held'),
                      (5, 4, NULL, '/r/.git', 'refs/brot/backup/4/1', '4555555555555555555555555555555555555555', '2026-12-01T00:01:00.000Z', 'held');
             -- 5: restoring with 1 archive-linked (kept!) + 1 older unlinked (detached!)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at, repo_common_dir)
               VALUES (5, 'worktree', 'worktree:/r/.git#/w/wt5', '{{\"repo\":\"/r/.git\",\"path\":\"/w/wt5\"}}', 'quarantined', '2026-12-01T00:00:00.000Z', 'quarantined', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', '/r/.git');
             INSERT INTO quarantine_items (id, object_id, original_path, quarantine_path, method, state, created_at, moved_at, verified_at, restore_started_at)
               VALUES (5, 5, '/w/wt5', '/q/5', 'rename', 'held', '2026-12-01T00:02:00.000Z', '2026-12-01T00:03:00.000Z', '2026-12-01T00:02:30.000Z', '2026-12-01T00:04:00.000Z');
             INSERT INTO backup_refs (id, object_id, quarantine_item_id, repo_common_dir, ref_name, sha, created_at, state)
               VALUES (6, 5, 5, '/r/.git', 'refs/brot/backup/5/2', '5555555555555555555555555555555555555555', '2026-12-01T00:02:00.000Z', 'held'),
                      (7, 5, NULL, '/r/.git', 'refs/brot/backup/5/1', '5666666666666666666666666666666666666666', '2026-12-01T00:01:00.000Z', 'held');
             -- 6: disposed with 2 worktree generations (gen1 primary+.private moved TOGETHER to 1 hist_id; gen2 kept with stale non-held qid cleared!)
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at, repo_common_dir)
               VALUES (6, 'worktree', 'worktree:/r/.git#/w/wt6', '{{\"repo\":\"/r/.git\",\"path\":\"/w/wt6\"}}', 'cleaned', '2026-12-01T00:05:00.000Z', 'cleaned', '2026-12-01T00:00:00.000Z', '2026-12-01T00:05:00.000Z', '/r/.git');
             INSERT INTO quarantine_items (id, object_id, original_path, quarantine_path, method, state, created_at, closed_at)
               VALUES (6, 6, '/w/wt6', '/q/6', 'rename', 'purged', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:30.000Z');
             INSERT INTO backup_refs (id, object_id, quarantine_item_id, repo_common_dir, ref_name, sha, created_at, state)
               VALUES (8, 6, 6, '/r/.git', 'refs/brot/backup/6/1', '6111111111111111111111111111111111111111', '2026-12-01T00:01:00.000Z', 'held'),
                      (9, 6, 6, '/r/.git', 'refs/brot/backup/6/1.private/sub', '6112222222222222222222222222222222222222', '2026-12-01T00:01:01.000Z', 'held'),
                      (10, 6, 6, '/r/.git', 'refs/brot/backup/6/2', '6222222222222222222222222222222222222222', '2026-12-01T00:04:00.000Z', 'held'),
                      (11, 6, 6, '/r/.git', 'refs/brot/backup/6/2.private/sub', '6223333333333333333333333333333333333333', '2026-12-01T00:04:01.000Z', 'held');
             -- 7: abandoned (gone + --assume-lost) with unlinked held backup_ref -> detached
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, status_reason, created_at, updated_at, repo_common_dir)
               VALUES (7, 'branch', 'branch:/r/.git#refs/heads/b7', '{{\"repo\":\"/r/.git\",\"ref\":\"refs/heads/b7\"}}', 'gone', '2026-12-01T00:00:00.000Z', 'assumed lost', '2026-12-01T00:00:00.000Z', '2026-12-01T00:00:00.000Z', '/r/.git');
             INSERT INTO action_log (id, ts, action, object_id, session_id, harness, trust, hostname, machine_id, os_user, brot_version, detail)
               VALUES (1, '2026-12-01T00:02:00.000Z', 'doctor-fix', 7, NULL, NULL, 'human', 'h', '{mid}', 'u', '0.11.0', '{{\"assume_lost\":true}}');
             INSERT INTO backup_refs (id, object_id, quarantine_item_id, repo_common_dir, ref_name, sha, created_at, state)
               VALUES (12, 7, NULL, '/r/.git', 'refs/brot/backup/7/1', '7777777777777777777777777777777777777777', '2026-12-01T00:01:00.000Z', 'held');"
        );
        conn.execute_batch(&sql).unwrap();
    }

    let dump = export_v15_dump(&db_mig);
    let store_mig = SqliteStore::open(&db_mig).unwrap();
    let store_sql = SqliteStore::open(&support::fresh_db("v16-step3b-sqlimp")).unwrap();
    import_dump_into(&store_sql, &dump);
    let store_mem = InMemoryStore::new();
    import_dump_into(&store_mem, &dump);

    for (label, store) in [
        ("sqlite-mig", &store_mig as &dyn Store),
        ("sqlite-imp", &store_sql as &dyn Store),
        ("mem-imp", &store_mem as &dyn Store),
    ] {
        // 1, 2, 3, 7 now hold ZERO held backup_refs on src_id.
        for src in [1_i64, 2, 3, 7] {
            let held = read(store, |r| {
                r.backup_refs_for_object(ObjectId(src), &[BackupRefState::Held])
            })
            .unwrap();
            assert!(
                held.is_empty(),
                "{label} obj_{src} must have detached all held backup_refs"
            );
            let acts = read(store, |r| r.actions(Some(ObjectId(src)))).unwrap();
            assert!(
                acts.iter().any(|a| {
                    a.action == Action::DoctorFix
                        && serde_json::from_str::<Value>(&a.detail)
                            .ok()
                            .and_then(|v| v.get("backup_ref_detached")?.as_bool())
                            == Some(true)
                }),
                "{label} obj_{src} must have backup_ref_detached doctor-fix audit row"
            );
        }

        // 4 (quarantined) and 5 (restoring) keep ONLY their archive-linked backup_ref.
        let b4 = read(store, |r| {
            r.backup_refs_for_object(ObjectId(4), &[BackupRefState::Held])
        })
        .unwrap();
        assert_eq!(b4.len(), 1, "{label}");
        assert_eq!(b4[0].ref_name, "refs/brot/backup/4/2", "{label}");
        let b5 = read(store, |r| {
            r.backup_refs_for_object(ObjectId(5), &[BackupRefState::Held])
        })
        .unwrap();
        assert_eq!(b5.len(), 1, "{label}");
        assert_eq!(b5[0].ref_name, "refs/brot/backup/5/2", "{label}");

        // 6 (disposed) keeps gen2 (primary + .private) with stale quarantine_item_id cleared to NULL,
        // and gen1 (primary + .private) moved TOGETHER onto ONE dedicated hist_id > 20!
        let b6 = read(store, |r| {
            r.backup_refs_for_object(ObjectId(6), &[BackupRefState::Held])
        })
        .unwrap();
        assert_eq!(b6.len(), 2, "{label}");
        assert!(
            b6.iter()
                .all(|r| r.ref_name.starts_with("refs/brot/backup/6/2")),
            "{label}"
        );
        assert!(
            b6.iter().all(|r| r.quarantine_item_id.is_none()),
            "{label}: stale qid cleared"
        );

        let all_wt6 = read(store, |r| {
            r.objects_by_locator_all("worktree", "worktree:/r/.git#/w/wt6")
        })
        .unwrap();
        assert_eq!(
            all_wt6.len(),
            2,
            "{label}: src obj_6 + 1 grouped hist_id for gen1"
        );
        let hist_wt6 = all_wt6.iter().find(|o| o.id != ObjectId(6)).unwrap();
        assert!(hist_wt6.id.0 > 20, "{label}: allocated above id_floor=20");
        assert_eq!(hist_wt6.status, Status::Cleaned, "{label}");
        assert_eq!(
            hist_wt6.planes.ledger_state,
            LedgerState::Disposed,
            "{label}"
        );
        let hist_brefs = read(store, |r| {
            r.backup_refs_for_object(hist_wt6.id, &[BackupRefState::Held])
        })
        .unwrap();
        assert_eq!(
            hist_brefs.len(),
            2,
            "{label}: primary + .private moved together"
        );
        assert!(
            hist_brefs.iter().all(|r| r.quarantine_item_id.is_none()),
            "{label}: qid cleared"
        );
    }

    // Export migrated v16 SQLite DB -> re-import into fresh SQLite AND InMemoryStore
    // (proving Step 3b output passes strict v16 semantic integrity!).
    let fs = FakeFs::new();
    let git = FakeGit::new();
    let clock = FixedClock::new("2026-12-20T00:00:00.000Z".parse().unwrap());
    let types = bitrot_sanitation_core::types::builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.12.0".to_owned(),
    };
    let exported = Services {
        store: &store_mig,
        types: &types,
        ports: Ports { fs: &fs, git: &git },
        clock: &clock,
        host: &host,
    }
    .db_export()
    .unwrap();
    assert_eq!(exported.schema_version, 16);
    let rt_sql = SqliteStore::open(&support::fresh_db("v16-step3b-rt-sql")).unwrap();
    import_dump_into(&rt_sql, &exported);
    let rt_mem = InMemoryStore::new();
    import_dump_into(&rt_mem, &exported);

    // Pruning a detached hist_id succeeds with zero FK violations, retires
    // `id_floor.backup_refs`, and keeps `backup_ref_detached` on `src_id`!
    let all_b1 = read(&store_mig, |r| {
        r.objects_by_locator_all("branch", "branch:/r/.git#refs/heads/b1")
    })
    .unwrap();
    let hist_b1 = all_b1.iter().find(|o| o.id != ObjectId(1)).unwrap().id;
    write(&store_mig, |tx| tx.prune_objects(&[hist_b1])).unwrap();
    let fk_errors: i64 = Connection::open(&db_mig)
        .unwrap()
        .query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(fk_errors, 0);
    let acts_1 = read(&store_mig, |r| r.actions(Some(ObjectId(1)))).unwrap();
    assert!(
        acts_1.iter().any(|a| a.action == Action::DoctorFix),
        "detachment audit row on src_id survives pruning hist_id"
    );
}

/// Step 6 of `db import`: `meta['rekey.v14']` (`skipped_collisions > 0`) is
/// reconstructed on EVERY import (`v14`, `v15`, AND `v16`) when any non-canonical
/// PR row exists, keeping engine `pr_alias::live_pr_aliases` armed.
#[test]
fn v16_rekey_v14_reconstruction_on_v14_v15_v16_import_and_engine_pr_alias() {
    for schema_version in [14_u32, 15, 16] {
        let mut obj = json!({
            "id": 1, "type": "pr", "subtype": null,
            "locator_key": "pr:https://github.com/Acme/Repo/pull/0042/files",
            "locator_json": "{\"url\":\"https://github.com/Acme/Repo/pull/0042/files\"}",
            "status": "active", "orphaned": 0, "needs_validation": 0,
            "status_checked_at": "2026-12-19T00:00:00.000Z", "status_reason": "registered",
            "created_at": "2026-12-19T00:00:00.000Z", "updated_at": "2026-12-19T00:00:00.000Z",
            "revision": 0, "lifetime": 1
        });
        if schema_version >= 15 {
            let m = obj.as_object_mut().unwrap();
            m.insert("validation_reason".to_owned(), Value::Null);
            m.insert("creation_sha".to_owned(), Value::Null);
            m.insert("repo_common_dir".to_owned(), Value::Null);
            m.insert("creation_proving".to_owned(), Value::from(0));
        }
        if schema_version >= 16 {
            let m = obj.as_object_mut().unwrap();
            m.insert("intent".to_owned(), Value::from("ephemeral"));
            m.insert("observed_state".to_owned(), Value::from("unknown"));
            m.insert("observed_confidence".to_owned(), Value::Null);
            m.insert("observed_fingerprint".to_owned(), Value::Null);
            m.insert("observed_reason".to_owned(), Value::Null);
            m.insert("observed_at".to_owned(), Value::Null);
            m.insert("ledger_state".to_owned(), Value::from("none"));
        }
        let payload = json!({
            "format": "brot-export",
            "format_version": 1,
            "schema_version": schema_version,
            "brot_version": "0.12.0",
            "exported_at": "2026-12-20T00:00:00.000Z",
            "machine_id": "src-rekey",
            "tables": { "objects": [obj] }
        });
        let dump = Dump::from_json(payload.to_string().as_bytes()).unwrap();

        let sql =
            SqliteStore::open(&support::fresh_db(&format!("rekey-v{schema_version}"))).unwrap();
        let mem = InMemoryStore::new();
        for (label, store) in [("sqlite", &sql as &dyn Store), ("mem", &mem as &dyn Store)] {
            import_dump_into(store, &dump);
            let meta_val = read(store, |r| r.meta_get(REKEY_V14_META_KEY))
                .unwrap()
                .expect("rekey.v14 must be reconstructed");
            let parsed: Value = serde_json::from_str(&meta_val).unwrap();
            assert_eq!(
                parsed["skipped_collisions"], 1,
                "{label} v{schema_version}: {parsed}"
            );
            // Registering the canonical PR URL resolves through engine `pr_alias`
            // and attaches to the surviving non-canonical row `obj_1` instead of
            // creating a duplicate object!
            let fs = FakeFs::new();
            let git = FakeGit::new();
            let clock = FixedClock::new("2026-12-20T02:00:00.000Z".parse().unwrap());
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
            let reg = Services {
                store,
                types: &types,
                ports: Ports { fs: &fs, git: &git },
                clock: &clock,
                host: &host,
            }
            .register(
                &human,
                &RegisterRequest {
                    type_key: "pr".to_owned(),
                    raw: RawLocator::new("https://github.com/acme/repo/pull/42", "/w"),
                    origin: "argv:test".to_owned(),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .unwrap();
            assert_eq!(reg.object.id, ObjectId(1), "{label} v{schema_version}");
            assert_eq!(
                read(store, |r| r.objects(None)).unwrap().len(),
                1,
                "{label} v{schema_version}: alias protection prevented duplicate PR row"
            );
        }
    }
}
