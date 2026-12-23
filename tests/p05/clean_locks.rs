//! Spike S9 and P05-T06: the per-object and area-marker locks under
//! `<db-dir>/locks/` (design §9.1 step 10a, §9.5), on the real file system.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use std::process::{Command, Stdio};

use bitrot_sanitation::locks::FileLocks;
use bitrot_sanitation_core::model::ObjectId;
use bitrot_sanitation_core::ports::{LockMode, LockName, LockPort};

/// Serializes the tests of this binary: while one test's `spawn` is between
/// `fork` and `exec`, the child shares every open lock description of the
/// process (they close at `exec`, `O_CLOEXEC`), so a lock another test just
/// dropped would still read as held for that moment.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct GuardedLocks {
    _dir: support::TempDirGuard,
    locks: FileLocks,
}

impl std::ops::Deref for GuardedLocks {
    type Target = FileLocks;

    fn deref(&self) -> &FileLocks {
        &self.locks
    }
}

fn locks(label: &str) -> GuardedLocks {
    let dir = support::temp_dir(label);
    let locks = FileLocks {
        dir: dir.join("locks"),
    };
    GuardedLocks { _dir: dir, locks }
}

/// Bounded post-drop retry: under plain parallel `cargo test`, another
/// module's `Command::spawn` in the same process can briefly inherit an open
/// lock fd between `fork` and `exec` (before `O_CLOEXEC` closes it).
fn wait_lock(
    l: &FileLocks,
    name: LockName,
    mode: LockMode,
) -> Option<Box<dyn bitrot_sanitation_core::ports::LockGuard>> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match l.try_lock(name, mode).unwrap() {
            Some(g) => return Some(g),
            None if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            None => return None,
        }
    }
}

fn wait_free(l: &FileLocks, name: LockName) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if !l.held_elsewhere(name).unwrap() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

/// P05-TS15: an exclusive object lock excludes a second holder (another
/// open file description, as another process has) until it is dropped; the
/// lock file stays.
#[test]
fn ts15_an_object_lock_excludes_until_dropped_and_its_file_stays() {
    let _serial = serial();
    let l = locks("lock-excl");
    let a = LockName::Object(ObjectId(9));
    let g = l.try_lock(a, LockMode::Exclusive).unwrap();
    assert!(g.is_some());
    assert!(l.dir.join("obj_9.lock").is_file());
    assert!(l.try_lock(a, LockMode::Exclusive).unwrap().is_none());
    assert!(l.try_lock(a, LockMode::Shared).unwrap().is_none());
    assert!(
        l.try_lock(LockName::Object(ObjectId(10)), LockMode::Exclusive)
            .unwrap()
            .is_some(),
        "another object's lock is its own file"
    );
    drop(g);
    assert!(l.dir.join("obj_9.lock").is_file(), "never unlinked");
    assert!(wait_lock(&l, a, LockMode::Exclusive).is_some());
}

/// A report-only command tests a lock without creating anything: no lock
/// directory and no lock file appear, a missing file means nobody holds
/// the lock, and the test leaves nothing held.
#[test]
fn held_elsewhere_reports_without_creating_the_lock_file() {
    let _serial = serial();
    let l = locks("lock-probe");
    let a = LockName::Object(ObjectId(7));
    assert!(!l.held_elsewhere(a).unwrap(), "no file: nobody holds it");
    assert!(!l.dir.exists(), "the probe created the lock directory");
    let g = l.try_lock(a, LockMode::Exclusive).unwrap();
    assert!(g.is_some());
    assert!(l.held_elsewhere(a).unwrap(), "held by another description");
    drop(g);
    assert!(wait_free(&l, a), "free again");
    assert!(
        wait_lock(&l, a, LockMode::Exclusive).is_some(),
        "the probe left nothing held"
    );
    let relative = FileLocks {
        dir: "locks".into(),
    };
    assert!(relative.held_elsewhere(a).is_err());
}

/// Spike S9: `areas.lock` is shared between holders and excludes an
/// exclusive one.
#[test]
fn s9_the_area_lock_is_shared() {
    let _serial = serial();
    let l = locks("lock-shared");
    let s1 = l.try_lock(LockName::Areas, LockMode::Shared).unwrap();
    let s2 = l.try_lock(LockName::Areas, LockMode::Shared).unwrap();
    assert!(s1.is_some() && s2.is_some());
    assert!(l.dir.join("areas.lock").is_file());
    assert!(
        l.try_lock(LockName::Areas, LockMode::Exclusive)
            .unwrap()
            .is_none()
    );
    drop(s1);
    assert!(
        l.try_lock(LockName::Areas, LockMode::Exclusive)
            .unwrap()
            .is_none(),
        "one shared holder is left"
    );
    drop(s2);
    let x = wait_lock(&l, LockName::Areas, LockMode::Exclusive);
    assert!(x.is_some());
    assert!(
        l.try_lock(LockName::Areas, LockMode::Shared)
            .unwrap()
            .is_none()
    );
}

/// Spike S9, P05-TS15 and P05-TS23 ("no child inherits the lock file's
/// descriptor"): a child started while the lock is held, and still running
/// after the guard drops, does not keep the lock.
///
/// The retake polls for up to 5 s, far less than the child's 30 s. On
/// macOS, `posix_spawnp` can return before the kernel has finished closing
/// the child's `O_CLOEXEC` descriptors, so under load the lock can read as
/// held for a few milliseconds after the drop; an inherited lock would stay
/// held for the child's whole life.
#[test]
fn s9_no_child_inherits_the_lock() {
    let _serial = serial();
    let l = locks("lock-child");
    let a = LockName::Object(ObjectId(3));
    let g = l.try_lock(a, LockMode::Exclusive).unwrap().unwrap();
    let mut child = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start sleep");
    drop(g);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let again = loop {
        match l.try_lock(a, LockMode::Exclusive) {
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            other => break other,
        }
    };
    let alive = child.try_wait().expect("child status").is_none();
    let _ = child.kill();
    let _ = child.wait();
    assert!(alive, "the child must still run while the lock is retaken");
    assert!(again.unwrap().is_some(), "the child must not hold the lock");
}

/// A relative or empty lock directory is refused, never resolved against
/// the working directory.
#[test]
fn a_relative_lock_directory_is_refused() {
    for dir in ["", "locks"] {
        let l = FileLocks { dir: dir.into() };
        let e = l
            .try_lock(LockName::Areas, LockMode::Shared)
            .err()
            .expect("refused");
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput, "{dir:?}");
    }
}

/// P05-T06 and P05-TS15: a database reached through a symlink keeps its
/// `migrate.lock`, its migration backups and its pre-prune exports in
/// `<db-dir>`, the directory of the resolved path, not beside the link.
#[test]
fn t06_migrate_lock_and_backups_follow_the_resolved_database_path() {
    use bitrot_sanitation::dbio::ExportFiles;
    use bitrot_sanitation::sqlite::SqliteStore;
    use bitrot_sanitation_core::ports::DumpFiles;

    let real = support::temp_dir("t06-real");
    let links = support::temp_dir("t06-link");
    std::fs::write(real.join("brot.db"), b"").unwrap();
    let link = links.join("brot.db");
    std::os::unix::fs::symlink(real.join("brot.db"), &link).unwrap();

    drop(SqliteStore::open(&link).unwrap());
    assert!(real.join("migrate.lock").is_file());
    assert_eq!(support::files_in(&real.join("backups")).len(), 1);
    let saved = ExportFiles::new(Some(&link)).save_backup(b"{}").unwrap();
    assert_eq!(saved.parent(), Some(real.join("backups").as_path()));
    assert_eq!(
        support::files_in(&links),
        vec![link.clone()],
        "nothing is created beside the link"
    );
}

/// Two spellings of one lock directory, one through a symlinked ancestor,
/// lock the same file: a `<db-dir>` resolved before and after its parent
/// existed can never split an object's lock.
#[test]
fn t06_a_lock_spelled_through_a_symlinked_ancestor_is_the_same_lock() {
    let _serial = serial();
    let real = support::temp_dir("lock-real");
    let link_dir = support::temp_dir("lock-link");
    let link = link_dir.join("via");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let a = FileLocks {
        dir: real.join("data/locks"),
    };
    let b = FileLocks {
        dir: link.join("data/locks"),
    };
    let name = LockName::Object(ObjectId(5));
    let held = a.try_lock(name, LockMode::Exclusive).unwrap();
    assert!(held.is_some());
    assert!(b.try_lock(name, LockMode::Exclusive).unwrap().is_none());
    drop(held);
    assert!(wait_lock(&b, name, LockMode::Exclusive).is_some());
}
