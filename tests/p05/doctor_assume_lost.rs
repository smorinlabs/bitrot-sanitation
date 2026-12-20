//! `brot doctor --fix --assume-lost <id> --reason <text>` through the real
//! binary (P05-TS26, P05-TS27 line 6), on the real filesystem with a real
//! SQLite store, in a `support::brot::Sandbox`.
use crate::support;

use std::fs::File;
use std::path::PathBuf;

use bitrot_sanitation_core::clean::Checkpoint;
use bitrot_sanitation_core::config::DeleteMode;
use bitrot_sanitation_core::model::{ObjectId, QuarantineState, Status};
use support::brot::Sandbox;
use support::volumes::Real;

const AGENT: &str = "claude-code:assume-lost-test";

/// A quarantined directory object.
fn quarantined(label: &str) -> (Sandbox, Real, ObjectId) {
    let sb = Sandbox::new(label);
    let w = Real::new(&sb.dir);
    std::fs::create_dir_all(sb.dir.join("w/job")).expect("test step");
    std::fs::write(sb.dir.join("w/job/a"), b"a").expect("test step");
    let (id, out) = w.clean(&sb.dir.join("w/job"), "directory", DeleteMode::Quarantine);
    out.expect("test step");
    assert_eq!(w.status(id), Status::Quarantined);
    (sb, w, id)
}

/// Write the claim row step 10a would have written: `support::volumes`
/// plays step 10 with the store primitives and takes no claim.
fn claim(w: &Real, id: ObjectId, mode: DeleteMode) {
    use bitrot_sanitation_core::model::{ClaimRow, StatusUpdate};
    use bitrot_sanitation_core::store;
    store::write(&w.store, |tx| {
        tx.insert_claim(&ClaimRow {
            object_id: id,
            leader_id: id,
            prior_status: Status::Active,
            prior_reason: "registered".into(),
            session_id: None,
            mode: Some(mode),
            backup_ref: None,
            effect_started_at: None,
            created_at: "2026-01-01T00:00:00Z".into(),
        })?;
        tx.set_status(
            id,
            &StatusUpdate {
                status: Status::Cleaning,
                reason: "cleaning".into(),
                needs_validation: false,
                checked_at: "2026-01-01T00:00:00Z".into(),
                now: "2026-01-01T00:00:00Z".into(),
                planes: bitrot_sanitation_core::model::ObjectPlanes::for_initial_status(
                    Status::Cleaning,
                    "2026-01-01T00:00:00Z",
                ),
            },
        )
    })
    .expect("claim");
}

fn assume(sb: &Sandbox, w: &Real, id: ObjectId) -> assert_cmd::assert::Assert {
    sb.cmd(&[
        "doctor",
        "--fix",
        "--assume-lost",
        &id.to_string(),
        "--reason",
        "the disk died",
    ])
    .env("BROT_DB", &w.env.db_file)
    .env("BROT_SESSION", AGENT)
    .assert()
}

/// TS26: a `held` row whose item is missing (no marker explains it) is
/// ended: the row `abandoned`, the object `gone` (nothing at the path), a
/// `doctor-fix` action with `assume_lost`.
#[test]
fn ts26_assume_lost_ends_a_held_row_whose_item_is_missing() {
    let (sb, w, id) = quarantined("al-missing");
    let row = w.live(id).expect("test step");
    std::fs::remove_dir_all(&row.quarantine_path).expect("test step");
    let out = assume(&sb, &w, id).success();
    let text = String::from_utf8(out.get_output().stdout.clone()).expect("utf-8");
    assert!(text.contains("recovery: assumed-lost  fixed"), "{text}");
    assert!(w.live(id).is_none());
    assert_eq!(w.status(id), Status::Gone);
}

/// TS26: refused for an `unattributed` caller (`BROT402`, exit 4) and
/// without `--reason` (exit 2); nothing changes.
#[test]
fn ts26_assume_lost_needs_an_agent_or_human_and_a_reason() {
    let (sb, w, id) = quarantined("al-caller");
    let row = w.live(id).expect("test step");
    std::fs::remove_dir_all(&row.quarantine_path).expect("test step");
    sb.cmd(&[
        "doctor",
        "--fix",
        "--assume-lost",
        &id.to_string(),
        "--reason",
        "x",
    ])
    .env("BROT_DB", &w.env.db_file)
    .assert()
    .code(4);
    sb.cmd(&["doctor", "--fix", "--assume-lost", &id.to_string()])
        .env("BROT_DB", &w.env.db_file)
        .env("BROT_SESSION", AGENT)
        .assert()
        .code(2);
    assert_eq!(w.status(id), Status::Quarantined);
    assert_eq!(w.live(id).expect("test step").state, QuarantineState::Held);
}

/// TS26: refused with `BROT503` (exit 5) for a healthy `held` row, and
/// with `BROT508` (exit 5) while the lock is held.
#[test]
fn ts26_assume_lost_refuses_a_healthy_row_and_a_held_lock() {
    let (sb, w, id) = quarantined("al-healthy");
    let out = assume(&sb, &w, id).code(5);
    let err = String::from_utf8(out.get_output().stderr.clone()).expect("utf-8");
    assert!(err.contains("BROT503"), "{err}");
    assert_eq!(w.status(id), Status::Quarantined);

    let row = w.live(id).expect("test step");
    std::fs::remove_dir_all(&row.quarantine_path).expect("test step");
    let dir = w.env.db_dir.join("locks");
    std::fs::create_dir_all(&dir).expect("test step");
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("obj_{}.lock", id.0)))
        .expect("test step");
    lock.try_lock().expect("the test holds the lock");
    let out = assume(&sb, &w, id).code(5);
    let err = String::from_utf8(out.get_output().stderr.clone()).expect("utf-8");
    assert!(err.contains("BROT508"), "{err}");
    assert_eq!(w.status(id), Status::Quarantined);
}

/// TS26: "an item it leaves in a quarantine directory still has its
/// `record.json`": a capture that cannot be moved back (the original path
/// is occupied) is ended, and nothing in quarantine is moved or deleted.
#[test]
fn ts26_an_item_left_in_quarantine_keeps_its_record() {
    let sb = Sandbox::new("al-record");
    let w = Real::new(&sb.dir);
    std::fs::create_dir_all(sb.dir.join("w/job")).expect("test step");
    std::fs::write(sb.dir.join("w/job/a"), b"a").expect("test step");
    w.on(Checkpoint::AfterCaptureRename, || panic!("killed"));
    let job = sb.dir.join("w/job");
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        w.clean(&job, "directory", DeleteMode::Quarantine)
    }));
    assert!(r.is_err());
    let id = ObjectId(1);
    claim(&w, id, DeleteMode::Quarantine);
    let row = w.live(id).expect("test step");
    std::fs::create_dir_all(&job).expect("the original path is occupied");
    let out = assume(&sb, &w, id).success();
    let text = String::from_utf8(out.get_output().stdout.clone()).expect("utf-8");
    assert!(text.contains("record.json"), "{text}");
    let item = PathBuf::from(&row.quarantine_path);
    assert_eq!(std::fs::read(item.join("a")).expect("test step"), b"a");
    let record = item
        .parent()
        .and_then(std::path::Path::parent)
        .expect("attempt dir")
        .join("record.json");
    assert!(record.exists(), "{}", record.display());
    assert_eq!(w.status(id), Status::Active, "something is at the path");
    assert!(w.live(id).is_none());
}
