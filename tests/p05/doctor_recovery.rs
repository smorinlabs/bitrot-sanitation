//! `brot doctor --fix` claim recovery through the real binary (P05-TS10,
//! the `doctor` lines of P05-TS15), on the real filesystem with a real
//! SQLite store. A clean is stopped at a boundary by a panic from a
//! checkpoint hook (what a kill leaves: the claim and its markers, the
//! lock freed), then the binary recovers it in a `support::brot::Sandbox`.
use crate::support;

use std::fs::File;
use std::path::Path;

use bitrot_sanitation_core::clean::Checkpoint;
use bitrot_sanitation_core::config::DeleteMode;
use bitrot_sanitation_core::model::{ObjectId, QuarantineState, Status};
use support::brot::Sandbox;
use support::volumes::Real;

/// A directory object whose clean was killed at `at`.
fn crashed(label: &str, at: Checkpoint, mode: DeleteMode) -> (Sandbox, Real, ObjectId) {
    let sb = Sandbox::new(label);
    let w = Real::new(&sb.dir);
    std::fs::create_dir_all(sb.dir.join("w/job")).expect("test step");
    std::fs::write(sb.dir.join("w/job/a"), b"a").expect("test step");
    w.on(at, || panic!("killed"));
    let job = sb.dir.join("w/job");
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        w.clean(&job, "directory", mode)
    }));
    assert!(r.is_err(), "the clean was not stopped at {at}");
    let id = ObjectId(1);
    claim(&w, id, mode);
    assert_eq!(w.status(id), Status::Cleaning);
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

fn stdout(out: &assert_cmd::assert::Assert) -> String {
    String::from_utf8(out.get_output().stdout.clone()).expect("utf-8")
}

/// TS10 through the binary: killed after the capture rename, report-only
/// `doctor` shows the recovery and moves nothing; `doctor --fix` moves the
/// item back and releases the claim.
#[test]
fn ts10_doctor_fix_moves_back_a_crashed_capture() {
    let (sb, w, id) = crashed(
        "dr-moveback",
        Checkpoint::AfterCaptureRename,
        DeleteMode::Quarantine,
    );
    let db = w.env.db_file.clone();
    assert!(!sb.dir.join("w/job").exists());
    let out = sb.cmd(&["doctor"]).env("BROT_DB", &db).assert().success();
    let text = stdout(&out);
    assert!(
        text.contains(&format!(
            "{id}  recovery: moved-back-and-released  fix recommended"
        )),
        "{text}"
    );
    assert!(!sb.dir.join("w/job").exists(), "report-only moves nothing");
    assert_eq!(w.status(id), Status::Cleaning);

    let out = sb
        .cmd(&["doctor", "--fix"])
        .env("BROT_DB", &db)
        .assert()
        .success();
    let text = stdout(&out);
    assert!(text.contains("moved-back-and-released  fixed"), "{text}");
    assert_eq!(
        std::fs::read(sb.dir.join("w/job/a")).expect("test step"),
        b"a"
    );
    assert_eq!(w.status(id), Status::Active);
    assert!(w.live(id).is_none());
}

/// TS10 through the binary: `verified_at` without step 10d ends `held`
/// and `quarantined`; the JSON output carries the recovery.
#[test]
fn ts10_doctor_fix_finishes_a_verified_capture() {
    let (sb, w, id) = crashed(
        "dr-verified",
        Checkpoint::AfterVerified,
        DeleteMode::Quarantine,
    );
    let db = w.env.db_file.clone();
    let out = sb
        .cmd(&["doctor", "--fix", "-o", "json"])
        .env("BROT_DB", &db)
        .assert()
        .success();
    let v: serde_json::Value = serde_json::from_str(&stdout(&out)).expect("json");
    assert_eq!(
        v["doctor"]["recovery"][0]["action"], "finished-as-quarantined",
        "{v}"
    );
    assert_eq!(w.status(id), Status::Quarantined);
    assert_eq!(w.live(id).expect("test step").state, QuarantineState::Held);
}

fn lock_file(db: &Path, id: ObjectId) -> File {
    let dir = db.parent().expect("db dir").join("locks");
    std::fs::create_dir_all(&dir).expect("test step");
    File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(format!("obj_{}.lock", id.0)))
        .expect("lock file")
}

/// TS15: while another process holds the object's lock, `doctor --fix`
/// reports a live operation and changes nothing; once it is free (the OS
/// frees it when that process dies), `doctor --fix` recovers.
#[test]
fn ts15_doctor_fix_leaves_a_locked_object_alone() {
    let (sb, w, id) = crashed(
        "dr-locked",
        Checkpoint::AfterCaptureRename,
        DeleteMode::Quarantine,
    );
    let db = w.env.db_file.clone();
    let held = lock_file(&db, id);
    held.try_lock().expect("the test holds the lock");
    let out = sb
        .cmd(&["doctor", "--fix"])
        .env("BROT_DB", &db)
        .assert()
        .success();
    let text = stdout(&out);
    assert!(text.contains("recovery: lock-held  reported"), "{text}");
    assert_eq!(w.status(id), Status::Cleaning);
    assert!(!sb.dir.join("w/job").exists());
    drop(held);
    sb.cmd(&["doctor", "--fix"])
        .env("BROT_DB", &db)
        .assert()
        .success();
    assert_eq!(w.status(id), Status::Active);
    assert!(sb.dir.join("w/job/a").exists());
}

/// FR-STAT-9: a report-only `doctor` over a registry with a `cleaning`
/// object and a `held` row writes nothing to `<db-dir>/locks/`: absent
/// stays absent. `--fix` then takes the locks.
#[test]
fn report_only_doctor_creates_no_lock_file() {
    let sb = Sandbox::new("dr-nolock");
    let w = Real::new(&sb.dir);
    std::fs::create_dir_all(sb.dir.join("w/job")).expect("test step");
    std::fs::write(sb.dir.join("w/job/a"), b"a").expect("test step");
    std::fs::write(sb.dir.join("w/held"), b"h").expect("test step");
    // The held row first: a hook's panic below poisons the world's hooks.
    let (held, out) = w.clean(&sb.dir.join("w/held"), "file", DeleteMode::Quarantine);
    out.expect("test step");
    assert_eq!(w.status(held), Status::Quarantined);
    w.on(Checkpoint::AfterCaptureRename, || panic!("killed"));
    let job = sb.dir.join("w/job");
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        w.clean(&job, "directory", DeleteMode::Quarantine)
    }));
    assert!(r.is_err());
    let id = ObjectId(2);
    claim(&w, id, DeleteMode::Quarantine);
    let locks = w.env.db_dir.join("locks");
    assert!(!locks.exists());
    let db = w.env.db_file.clone();
    let out = sb.cmd(&["doctor"]).env("BROT_DB", &db).assert().success();
    assert!(stdout(&out).contains("moved-back-and-released"));
    assert!(
        !locks.exists(),
        "report-only doctor created {}",
        locks.display()
    );
    assert_eq!(w.status(id), Status::Cleaning);
    sb.cmd(&["doctor", "--fix"])
        .env("BROT_DB", &db)
        .assert()
        .success();
    assert!(locks.exists());
    assert_eq!(w.status(id), Status::Active);
    assert_eq!(w.status(held), Status::Quarantined);
}

/// Review item 4: a `doctor --fix` whose recovery of an object ends in
/// `error` prints its report, then exits with that error's code; a
/// report-only `doctor` over the same state exits 0; a state recovery
/// reports and leaves (a `held` item missing) keeps exit 0.
#[test]
fn doctor_fix_exits_with_a_failed_recoverys_code() {
    use std::os::unix::fs::PermissionsExt;
    let sb = Sandbox::new("dr-exit");
    let w = Real::new(&sb.dir);
    std::fs::create_dir_all(sb.dir.join("w/job")).expect("test step");
    std::fs::write(sb.dir.join("w/job/a"), b"a").expect("test step");
    let (id, out) = w.clean(&sb.dir.join("w/job"), "directory", DeleteMode::Quarantine);
    out.expect("test step");
    let db = w.env.db_file.clone();
    let mid = {
        use bitrot_sanitation_core::store;
        store::read(&w.store, |r| r.machine_id()).expect("machine id")
    };
    let area_json = w.env.db_dir.join("quarantine").join(mid).join("area.json");
    let set = |mode| {
        std::fs::set_permissions(&area_json, std::fs::Permissions::from_mode(mode))
            .expect("test step");
    };
    set(0o000);
    let report = sb.cmd(&["doctor"]).env("BROT_DB", &db).assert().success();
    assert!(stdout(&report).contains("recovery: error"));
    let fixed = sb
        .cmd(&["doctor", "--fix"])
        .env("BROT_DB", &db)
        .assert()
        .code(1);
    let text = stdout(&fixed);
    set(0o644);
    assert!(text.contains(&format!("{id}  recovery: error")), "{text}");
    assert!(text.contains("BROT101"), "{text}");

    let row = w.live(id).expect("test step");
    std::fs::remove_dir_all(&row.quarantine_path).expect("test step");
    let left = sb
        .cmd(&["doctor", "--fix"])
        .env("BROT_DB", &db)
        .assert()
        .success();
    assert!(stdout(&left).contains("held-item-missing"));
}
