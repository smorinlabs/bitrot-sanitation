//! `SqliteStore`'s waits on a busy database and on `migrate.lock`: the
//! busy timeout still expires, and a cancellation check ends either wait
//! early (design §14, R67).
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bitrot_sanitation::sqlite::{Cancelled, SqliteStore};
use bitrot_sanitation_core::ErrorCode;
use bitrot_sanitation_core::store::Store;
use rusqlite::Connection;

fn flag() -> (Arc<AtomicBool>, Cancelled) {
    let flag = Arc::new(AtomicBool::new(false));
    let watch = Arc::clone(&flag);
    (flag, Arc::new(move || watch.load(Ordering::SeqCst)))
}

/// A write (`BEGIN IMMEDIATE`) against a held write lock, returning how
/// long it waited before being refused.
fn blocked_write(store: &SqliteStore) -> Duration {
    let start = Instant::now();
    let result = store.write(&mut |_| Ok(()));
    assert!(
        result.is_err(),
        "the write should have been refused as busy"
    );
    start.elapsed()
}

#[test]
fn busy_timeout_still_expires() {
    let db = support::fresh_db("busy-timeout");
    drop(SqliteStore::open(&db).unwrap());
    let holder = Connection::open(&db).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let store = SqliteStore::open_with_timeout(&db, Duration::from_millis(250)).unwrap();
    let waited = blocked_write(&store);
    assert!(
        waited >= Duration::from_millis(240) && waited < Duration::from_secs(3),
        "waited {waited:?}"
    );
}

#[test]
fn cancellation_ends_the_busy_wait() {
    let db = support::fresh_db("busy-cancel");
    drop(SqliteStore::open(&db).unwrap());
    let holder = Connection::open(&db).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (flag, cancelled) = flag();
    let store = SqliteStore::open_interruptible(&db, Duration::from_secs(30), cancelled).unwrap();
    let raise = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        flag.store(true, Ordering::SeqCst);
    });
    let waited = blocked_write(&store);
    raise.join().unwrap();
    assert!(waited < Duration::from_secs(3), "waited {waited:?}");
}

#[test]
fn cancellation_ends_the_migrate_lock_wait() {
    let db = support::fresh_db("lock-cancel");
    let lock = std::fs::File::create(db.with_file_name("migrate.lock")).unwrap();
    lock.lock().unwrap();
    let (flag, cancelled) = flag();
    let raise = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        flag.store(true, Ordering::SeqCst);
    });
    let start = Instant::now();
    let err = SqliteStore::open_interruptible(&db, Duration::from_secs(30), cancelled).unwrap_err();
    raise.join().unwrap();
    assert_eq!(err.code, ErrorCode::Interrupted);
    assert!(start.elapsed() < Duration::from_secs(3));
}
