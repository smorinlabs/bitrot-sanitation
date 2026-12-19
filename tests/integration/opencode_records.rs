//! P04 hardening: the OpenCode fork reader (`HarnessRecords`, design §10.3)
//! must never create, remove, or modify a file in OpenCode's data
//! directory. Each case records every file's name, size, mtime and bytes
//! before and after one read.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use bitrot_sanitation::adapters::HarnessRecords;
use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::ports::HarnessRecordsPort;
use rusqlite::Connection;

const FORK: &str = "ses_FORK2000000000000000000000";
const ORIG: &str = "ses_ORIG1000000000000000000000";

type Listing = BTreeMap<String, (u64, SystemTime, Vec<u8>)>;

fn listing(dir: &Path) -> Listing {
    support::files_in(dir)
        .into_iter()
        .map(|p| {
            let meta = std::fs::metadata(&p).unwrap();
            let bytes = std::fs::read(&p).unwrap();
            (
                p.file_name().unwrap().to_string_lossy().into_owned(),
                (meta.len(), meta.modified().unwrap(), bytes),
            )
        })
        .collect()
}

/// A WAL-mode OpenCode database with one fork row. The returned
/// connection keeps it open (OpenCode running); drop it to close.
fn opencode_db(dir: &Path) -> (PathBuf, Connection) {
    let db = dir.join("opencode.db");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(&format!(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, fork_session_id TEXT);
         INSERT INTO session_v2 VALUES ('{ORIG}', NULL, NULL);
         INSERT INTO session_v2 VALUES ('{FORK}', NULL, '{ORIG}');"
    ))
    .unwrap();
    (db, conn)
}

fn read_fork(db: &Path) -> Option<String> {
    HarnessRecords {
        opencode_db: Some(db.to_path_buf()),
        ..HarnessRecords::default()
    }
    .forked_from(Harness::OpenCode, FORK)
    .unwrap()
}

/// Per file: name, size, and whether the bytes or mtime differ from `b`.
fn delta(a: &Listing, b: &Listing) -> Vec<String> {
    let mut out = Vec::new();
    for (k, v) in b {
        match a.get(k) {
            None => out.push(format!("{k}: created ({} bytes)", v.0)),
            Some(old) if old != v => out.push(format!(
                "{k}: changed ({} -> {} bytes, mtime {}, bytes {})",
                old.0,
                v.0,
                if old.1 == v.1 { "same" } else { "moved" },
                if old.2 == v.2 { "same" } else { "differ" }
            )),
            Some(_) => {}
        }
    }
    for k in a.keys().filter(|k| !b.contains_key(*k)) {
        out.push(format!("{k}: removed"));
    }
    out
}

fn names(l: &Listing) -> Vec<&str> {
    l.keys().map(String::as_str).collect()
}

#[test]
fn a_path_with_uri_characters_is_read() {
    let dir = support::temp_dir("opencode-uri").join("a?b#c%d");
    std::fs::create_dir_all(&dir).unwrap();
    let (db, conn) = opencode_db(&dir);
    drop(conn);
    assert_eq!(read_fork(&db).as_deref(), Some(ORIG));
    assert_eq!(names(&listing(&dir)), ["opencode.db"]);
}

#[test]
fn a_closed_wal_database_is_read_and_left_byte_identical() {
    let dir = support::temp_dir("opencode-closed");
    let (db, conn) = opencode_db(&dir);
    drop(conn);
    let before = listing(&dir);
    assert_eq!(names(&before), ["opencode.db"], "no side files when closed");
    assert_eq!(read_fork(&db).as_deref(), Some(ORIG));
    let d = delta(&before, &listing(&dir));
    assert!(d.is_empty(), "{d:?}");
}

#[test]
fn a_database_open_in_opencode_is_left_byte_identical() {
    let dir = support::temp_dir("opencode-live");
    let (db, live) = opencode_db(&dir);
    let before = listing(&dir);
    assert_eq!(
        names(&before),
        ["opencode.db", "opencode.db-shm", "opencode.db-wal"]
    );
    let got = read_fork(&db);
    let after = listing(&dir);
    drop(live);
    let d = delta(&before, &after);
    assert!(d.is_empty(), "{d:?}");
    assert_eq!(got, None, "skipped: reading the WAL would write -shm");
}

#[test]
fn stale_side_files_are_left_byte_identical() {
    let dir = support::temp_dir("opencode-stale");
    let (db, live) = opencode_db(&dir);
    // Copy the three files while OpenCode holds them, as a crash leaves
    // them: side files present and no process using them.
    let stale = support::temp_dir("opencode-stale-copy");
    for name in ["opencode.db", "opencode.db-wal", "opencode.db-shm"] {
        std::fs::copy(dir.join(name), stale.join(name)).unwrap();
    }
    drop(live);
    let _ = db;
    let db = stale.join("opencode.db");
    let before = listing(&stale);
    assert_eq!(
        names(&before),
        ["opencode.db", "opencode.db-shm", "opencode.db-wal"]
    );
    let got = read_fork(&db);
    let d = delta(&before, &listing(&stale));
    assert!(d.is_empty(), "{d:?}");
    assert_eq!(got, None, "skipped: reading the WAL would write -shm");
}

/// E3: SQLite keeps the side files beside the resolved file, so a symlink
/// to a live WAL database must be checked there, not beside the link.
#[test]
fn a_symlink_to_a_live_database_is_skipped() {
    let dir = support::temp_dir("opencode-symlink");
    let real = dir.join("real");
    std::fs::create_dir_all(&real).unwrap();
    let (db, live) = opencode_db(&real);
    let link = dir.join("opencode.db");
    std::os::unix::fs::symlink(&db, &link).unwrap();
    let before = listing(&real);
    let got = read_fork(&link);
    let after = listing(&real);
    drop(live);
    assert_eq!(
        got, None,
        "the WAL beside the target means OpenCode is running"
    );
    let d = delta(&before, &after);
    assert!(d.is_empty(), "{d:?}");
    // Closed, the same link is read through to the target.
    assert_eq!(read_fork(&link).as_deref(), Some(ORIG));
}
