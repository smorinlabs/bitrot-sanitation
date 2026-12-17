//! `SqliteStore`'s waits on a busy database and on `migrate.lock`: the
//! busy timeout still expires, and a cancellation check ends either wait
//! early (design §14, R67).
use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bitrot_sanitation::sqlite::{Cancelled, SqliteStore};
use bitrot_sanitation_core::store::Store;
use bitrot_sanitation_core::{BrotError, ErrorCode};
use rusqlite::Connection;

fn flag() -> (Arc<AtomicBool>, Cancelled) {
    flag_with(ErrorCode::Interrupted)
}

/// A flag that, once raised, reports the signal `code`.
fn flag_with(code: ErrorCode) -> (Arc<AtomicBool>, Cancelled) {
    let flag = Arc::new(AtomicBool::new(false));
    let watch = Arc::clone(&flag);
    (
        flag,
        Arc::new(move || watch.load(Ordering::SeqCst).then_some(code)),
    )
}

/// A write (`BEGIN IMMEDIATE`) against a held write lock, returning how
/// long it waited and the busy error that refused it.
fn blocked_write(store: &SqliteStore) -> (Duration, BrotError) {
    let start = Instant::now();
    let err = store
        .write(&mut |_| Ok(()))
        .expect_err("the write should have been refused as busy");
    let waited = start.elapsed();
    assert_eq!(err.code, ErrorCode::Io, "{err:?}");
    assert!(err.message.contains("database is locked"), "{err:?}");
    (waited, err)
}

#[test]
fn busy_timeout_still_expires() {
    let db = support::fresh_db("busy-timeout");
    drop(SqliteStore::open(&db).unwrap());
    let holder = Connection::open(&db).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let store = SqliteStore::open_with_timeout(&db, Duration::from_millis(250)).unwrap();
    let (waited, _) = blocked_write(&store);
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
    let (waited, _) = blocked_write(&store);
    raise.join().unwrap();
    // The flag rises after 100 ms: an earlier refusal is not the
    // cancellation ending the wait.
    assert!(
        waited >= Duration::from_millis(90) && waited < Duration::from_secs(3),
        "waited {waited:?}"
    );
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

/// P09-T12: the wait on `migrate.lock` ends with the pending signal's own
/// code, not `BROT901` for every signal.
#[test]
fn the_migrate_lock_wait_ends_with_the_pending_signals_code() {
    for code in [ErrorCode::Terminated, ErrorCode::HangUp] {
        let db = support::fresh_db(&format!("lock-code-{}", code.as_str()));
        let lock = std::fs::File::create(db.with_file_name("migrate.lock")).unwrap();
        lock.lock().unwrap();
        let (flag, cancelled) = flag_with(code);
        flag.store(true, Ordering::SeqCst);
        let err =
            SqliteStore::open_interruptible(&db, Duration::from_secs(30), cancelled).unwrap_err();
        assert_eq!(err.code, code, "{err:?}");
    }
}
