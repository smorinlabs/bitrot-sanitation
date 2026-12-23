//! P02-TS01 (SQLite half) and P02-TS04: `SqliteStore` against the store
//! contract, the append-only triggers, connection setup, and concurrency.
use crate::support;

use bitrot_sanitation::sqlite::SqliteStore;
use bitrot_sanitation_core::store::contract::assert_store_contract;
use bitrot_sanitation_core::store::{self, Store, StoreRead, StoreResult, StoreTx};
use rusqlite::Connection;

struct GuardedStore {
    inner: SqliteStore,
    _db: support::TempDb,
}

impl Store for GuardedStore {
    fn read(&self, f: &mut dyn FnMut(&dyn StoreRead) -> StoreResult<()>) -> StoreResult<()> {
        self.inner.read(f)
    }

    fn write(&self, f: &mut dyn FnMut(&mut dyn StoreTx) -> StoreResult<()>) -> StoreResult<()> {
        self.inner.write(f)
    }

    fn write_record(
        &self,
        f: &mut dyn FnMut(&mut dyn StoreTx) -> StoreResult<()>,
    ) -> StoreResult<()> {
        self.inner.write_record(f)
    }
}

/// P02-TS01: the shared contract, one fresh pre-migrated database file per case.
#[test]
fn sqlite_store_meets_the_store_contract() {
    assert_store_contract(|| {
        let db = support::fresh_migrated_db("contract");
        let inner = SqliteStore::open(&db).unwrap();
        GuardedStore { inner, _db: db }
    });
}

/// P02-TS01: the triggers refuse raw UPDATE and DELETE on `action_log`
/// (design §3.6); only an active prune may delete.
#[test]
fn action_log_triggers_refuse_update_and_delete() {
    let db = support::fresh_db("triggers");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute(
        "INSERT INTO action_log (ts, action, trust, hostname, machine_id, os_user, brot_version) \
         VALUES ('2026-11-12T09:00:00.000Z', 'doctor', 'human', 'h', 'm', 'u', '0.2.0')",
        [],
    )
    .unwrap();

    let update = conn.execute("UPDATE action_log SET hostname = 'x'", []);
    assert!(
        update
            .unwrap_err()
            .to_string()
            .contains("action_log is append-only"),
        "UPDATE must be refused"
    );
    let delete = conn.execute("DELETE FROM action_log", []);
    assert!(
        delete
            .unwrap_err()
            .to_string()
            .contains("action_log is append-only"),
        "DELETE must be refused"
    );
    let count: i64 = conn
        .query_row("SELECT count(*) FROM action_log", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);

    conn.execute("INSERT INTO meta VALUES ('prune_in_progress', '1')", [])
        .unwrap();
    assert_eq!(conn.execute("DELETE FROM action_log", []).unwrap(), 1);
}

/// L3-HOOK-PERF-MAINT (#2): `live_objects` queries MUST use SQLite's
/// `objects_live_status` partial index rather than scanning the full `objects`
/// table (which grows monotonically with historical `cleaned`/`gone` rows).
#[test]
fn live_objects_uses_objects_live_status_partial_index() {
    let db = support::fresh_db("live-index-plan");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();

    let explain = |sql: &str, params: &[&dyn rusqlite::ToSql]| -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .expect("prepare explain");
        stmt.query_map(params, |r| r.get::<_, String>(3))
            .expect("query explain")
            .map(|r| r.expect("plan row"))
            .collect()
    };

    let all_live_plan = explain(
        "SELECT id FROM objects INDEXED BY objects_live_status \
         WHERE status NOT IN ('cleaned', 'gone', 'quarantined') \
         ORDER BY id",
        &[],
    );
    assert!(
        all_live_plan
            .iter()
            .any(|line| line.contains("objects_live_status")),
        "expected objects_live_status partial index in plan: {all_live_plan:?}"
    );

    let typed_live_plan = explain(
        "SELECT id FROM objects INDEXED BY objects_live_status \
         WHERE status NOT IN ('cleaned', 'gone', 'quarantined') \
           AND status IN ('active', 'blocked', 'cleaning', 'keep') \
           AND type IN (SELECT value FROM json_each(?1)) \
         ORDER BY id",
        &[&r#"["file","directory","worktree"]"#],
    );
    assert!(
        typed_live_plan
            .iter()
            .any(|line| line.contains("objects_live_status") && line.contains("SEARCH")),
        "expected objects_live_status index seek in typed plan: {typed_live_plan:?}"
    );
}

/// Migration 2: REPLACE's implicit delete fires no delete trigger, so a
/// BEFORE INSERT trigger refuses any insert onto an existing `action_log`
/// ID (`INSERT OR REPLACE`, `REPLACE INTO`, and UPSERT alike).
#[test]
fn action_log_refuses_replace_and_upsert_of_an_existing_entry() {
    let db = support::fresh_db("replace");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    conn.execute(
        "INSERT INTO action_log (ts, action, trust, hostname, machine_id, os_user, brot_version) \
         VALUES ('2026-11-12T09:00:00.000Z', 'doctor', 'human', 'h', 'm', 'u', '0.2.0')",
        [],
    )
    .unwrap();
    let row = |c: &Connection| -> (i64, String, String) {
        c.query_row(
            "SELECT count(*), group_concat(hostname), group_concat(action) FROM action_log",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
    };
    let original = row(&conn);
    assert_eq!(original, (1, "h".to_owned(), "doctor".to_owned()));

    let cols = "(id, ts, action, trust, hostname, machine_id, os_user, brot_version)";
    let vals = "(1, '2027-01-01T00:00:00.000Z', 'import', 'human', 'forged', 'm', 'u', '0.2.0')";
    for (label, sql) in [
        (
            "INSERT OR REPLACE",
            format!("INSERT OR REPLACE INTO action_log {cols} VALUES {vals}"),
        ),
        (
            "REPLACE INTO",
            format!("REPLACE INTO action_log {cols} VALUES {vals}"),
        ),
        (
            "UPSERT",
            format!(
                "INSERT INTO action_log {cols} VALUES {vals} \
                 ON CONFLICT(id) DO UPDATE SET hostname = excluded.hostname"
            ),
        ),
    ] {
        let err = conn
            .execute(&sql, [])
            .expect_err(&format!("{label} must be refused"));
        assert!(
            err.to_string().contains("action_log is append-only"),
            "{label}: {err}"
        );
        assert_eq!(row(&conn), original, "{label} left the entry unchanged");
    }

    conn.execute(
        "INSERT INTO action_log (ts, action, trust, hostname, machine_id, os_user, brot_version) \
         VALUES ('2026-11-12T09:00:01.000Z', 'doctor', 'human', 'h2', 'm', 'u', '0.2.0')",
        [],
    )
    .expect("a plain append still works");
    conn.execute(
        "INSERT INTO action_log (id, ts, action, trust, hostname, machine_id, os_user, \
         brot_version) VALUES (10, '2026-11-12T09:00:02.000Z', 'doctor', 'human', 'h3', 'm', \
         'u', '0.2.0')",
        [],
    )
    .expect("an append with a fresh explicit ID still works");
    assert_eq!(row(&conn).0, 3);
}

/// A raw row with a non-positive ID must not block normal appends (an
/// auto-assigned ID is -1 inside a BEFORE INSERT trigger), and REPLACE onto
/// a positive existing ID stays refused.
#[test]
fn a_raw_negative_id_does_not_block_appends() {
    let db = support::fresh_db("negative-id");
    drop(SqliteStore::open(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    let insert = |id: &str, host: &str| {
        conn.execute(
            &format!(
                "INSERT INTO action_log (id, ts, action, trust, hostname, machine_id, os_user, \
                 brot_version) VALUES ({id}, '2026-11-12T09:00:00.000Z', 'doctor', 'human', \
                 '{host}', 'm', 'u', '0.2.0')"
            ),
            [],
        )
    };
    insert("NULL", "first").expect("a normal append");
    insert("-1", "neg").expect("raw row with id -1");
    insert("NULL", "a").expect("an auto-ID append still works");
    insert("NULL", "b").expect("a second auto-ID append still works");
    let positive: i64 = conn
        .query_row("SELECT id FROM action_log WHERE hostname = 'a'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(positive > 0, "{positive}");

    let err = conn
        .execute(
            &format!(
                "INSERT OR REPLACE INTO action_log (id, ts, action, trust, hostname, machine_id, \
                 os_user, brot_version) VALUES ({positive}, '2027-01-01T00:00:00.000Z', \
                 'import', 'human', 'forged', 'm', 'u', '0.2.0')"
            ),
            [],
        )
        .expect_err("REPLACE onto a positive existing ID must be refused");
    assert!(
        err.to_string().contains("action_log is append-only"),
        "{err}"
    );
    let host: String = conn
        .query_row(
            "SELECT hostname FROM action_log WHERE id = ?1",
            [positive],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(host, "a", "the entry is unchanged");
    let count: i64 = conn
        .query_row("SELECT count(*) FROM action_log", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 4);
}

/// Design §3.1 pragmas and the `meta` rows written by migration 1.
#[test]
fn connection_setup_and_meta() {
    let db = support::fresh_db("meta");
    let s = SqliteStore::open(&db).unwrap();
    let id = store::read(&s, |r| r.machine_id()).unwrap();
    let b = id.as_bytes();
    assert_eq!(id.len(), 36, "{id}");
    assert_eq!(
        [b[8], b[13], b[14], b[18], b[23]],
        [b'-', b'-', b'4', b'-', b'-'],
        "UUIDv4 shape: {id}"
    );
    assert!(b"89ab".contains(&b[19]), "variant nibble: {id}");
    assert!(id.bytes().all(|c| c == b'-' || c.is_ascii_hexdigit()));
    drop(s);

    let again = SqliteStore::open(&db).unwrap();
    assert_eq!(
        store::read(&again, |r| r.machine_id()).unwrap(),
        id,
        "stable"
    );

    let conn = Connection::open(&db).unwrap();
    let mode: String = conn
        .pragma_query_value(None, "journal_mode", |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    let version: String = conn
        .query_row(
            "SELECT value FROM meta WHERE key = 'created_by_version'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
    let created: String = conn
        .query_row("SELECT value FROM meta WHERE key = 'created_at'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(created.len() == 24 && created.ends_with('Z'), "{created}");
}

/// A deferred read does not block on, or see, an uncommitted write.
#[test]
fn readers_do_not_block_on_writers() {
    let db = support::fresh_db("wal");
    let s = SqliteStore::open(&db).unwrap();
    let writer = Connection::open(&db).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    writer
        .execute(
            "INSERT INTO sessions (harness, harness_session_id, started_at) \
             VALUES ('codex', 'x', 'now')",
            [],
        )
        .unwrap();
    let seen = store::read(&s, |r| r.sessions()).unwrap();
    assert!(seen.is_empty(), "uncommitted rows are invisible");
    writer.execute_batch("COMMIT").unwrap();
    assert_eq!(store::read(&s, |r| r.sessions()).unwrap().len(), 1);
    let _: &dyn Store = &s;
}

mod slow {
    use std::process::Command;

    use bitrot_sanitation::adapters::{GitCli, SystemClock, SystemFs};
    use bitrot_sanitation::sqlite::SqliteStore;
    use bitrot_sanitation_core::context::Caller;
    use bitrot_sanitation_core::model::Source;
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::service::{HostFacts, RegisterRequest, Services};
    use bitrot_sanitation_core::types::{RawLocator, builtin_registry};
    use rusqlite::Connection;

    const WORKERS: usize = 16;
    const EACH: usize = 200;
    const CHILD: &str = "BROT_TS04_CHILD";
    const DB: &str = "BROT_TS04_DB";

    fn child(worker: &str, db: &str) {
        let store = SqliteStore::open(db.as_ref()).expect("child opens the store");
        let types = builtin_registry();
        let host = HostFacts {
            hostname: "ts04".into(),
            os_user: "ts04".into(),
            brot_version: "0.2.0".into(),
        };
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports {
                fs: &SystemFs,
                git: &GitCli,
            },
            clock: &SystemClock,
            host: &host,
        };
        let caller = Caller {
            session: None,
            source: Source::Human,
        };
        for i in 0..EACH {
            let mut raw = RawLocator::new(format!("w{worker}-{i}"), "/");
            raw.subtype = Some("ts04".into());
            svc.register(
                &caller,
                &RegisterRequest {
                    type_key: "custom".into(),
                    raw,
                    origin: "ts04".into(),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .unwrap_or_else(|e| panic!("worker {worker} registration {i}: {e:?}"));
        }
    }

    /// P02-TS04 (design §5): 16 processes × 200 registrations, no lost
    /// writes, no `SQLITE_BUSY` surfaced. Each child is this test binary,
    /// re-run with `BROT_TS04_CHILD` set.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn concurrent_registrations() {
        if let (Ok(w), Ok(db)) = (std::env::var(CHILD), std::env::var(DB)) {
            child(&w, &db);
            return;
        }
        let db = super::support::fresh_db("ts04");
        drop(SqliteStore::open(&db).unwrap());
        let exe = std::env::current_exe().unwrap();
        let children: Vec<_> = (0..WORKERS)
            .map(|w| {
                Command::new(&exe)
                    .args([
                        "sqlite_store::slow::concurrent_registrations",
                        "--exact",
                        "--ignored",
                        "--nocapture",
                    ])
                    .env(CHILD, w.to_string())
                    .env(DB, &db)
                    .spawn()
                    .unwrap()
            })
            .collect();
        for (w, c) in children.into_iter().enumerate() {
            let out = c.wait_with_output().unwrap();
            assert!(out.status.success(), "worker {w} failed: {:?}", out.status);
        }
        let conn = Connection::open(&db).unwrap();
        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        let total = i64::try_from(WORKERS * EACH).unwrap();
        assert_eq!(
            count("SELECT count(*) FROM objects"),
            total,
            "no lost objects"
        );
        assert_eq!(count("SELECT count(*) FROM registrations"), total);
        assert_eq!(
            count("SELECT count(*) FROM action_log WHERE action = 'register'"),
            total
        );
    }
}
