//! `brot quarantine list|purge` and `brot object restore` on the real
//! filesystem (P05-TS05): through the core service with a real SQLite
//! store, and through the binary in a `support::brot::Sandbox`. Items are
//! put in place by `support::volumes::Real`, which plays step 10 with the
//! store primitives.
mod support;

use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use bitrot_sanitation_core::config::DeleteMode;
use bitrot_sanitation_core::error::ErrorCode;
use bitrot_sanitation_core::model::{QuarantineState, Status};
use support::brot::Sandbox;
use support::volumes::{Real, purge, restore};

/// P05-TS05: a same-volume restore puts the same inode back, ends the row
/// `restored`, and removes the emptied directories; the central area stays.
#[test]
fn ts05_restore_on_the_real_filesystem() {
    let base = support::temp_dir("q-restore");
    std::fs::create_dir_all(base.join("w/job/sub")).unwrap();
    std::fs::write(base.join("w/job/sub/x"), b"x").unwrap();
    let ino = std::fs::metadata(base.join("w/job")).unwrap().ino();
    let w = Real::new(&base);
    let (id, out) = w.clean(&base.join("w/job"), "directory", DeleteMode::Quarantine);
    out.unwrap();
    let n = w.live(id).unwrap().id;
    let r = restore(&w, id).unwrap();
    assert_eq!(PathBuf::from(r.original_path), base.join("w/job"));
    assert_eq!(std::fs::metadata(base.join("w/job")).unwrap().ino(), ino);
    assert_eq!(std::fs::read(base.join("w/job/sub/x")).unwrap(), b"x");
    assert!(w.live(id).is_none());
    assert_eq!(w.status(id), Status::Active);
    let q = base.join("db/quarantine");
    assert!(q.is_dir());
    assert_eq!(
        std::fs::read_dir(&q).unwrap().count(),
        0,
        "nothing of row {n} is left"
    );
}

/// P05-TS05: restore never replaces an occupant (a dangling symlink too).
#[test]
fn ts05_restore_refuses_an_occupied_path_on_the_real_filesystem() {
    let base = support::temp_dir("q-occupied");
    std::fs::create_dir_all(base.join("w")).unwrap();
    let f = base.join("w/f");
    std::fs::write(&f, b"x").unwrap();
    let w = Real::new(&base);
    let (id, out) = w.clean(&f, "file", DeleteMode::Quarantine);
    out.unwrap();
    std::os::unix::fs::symlink("/nonexistent-target", &f).unwrap();
    assert_eq!(restore(&w, id).unwrap_err().code, ErrorCode::TargetMoved);
    assert_eq!(
        std::fs::read_link(&f).unwrap(),
        PathBuf::from("/nonexistent-target")
    );
    let row = w.live(id).unwrap();
    assert_eq!(row.state, QuarantineState::Held);
    assert!(row.restore_started_at.is_none());
}

/// P05-TS05: purge deletes the payload, the record and the directories,
/// and the object becomes `cleaned`.
#[test]
fn ts05_purge_on_the_real_filesystem() {
    let base = support::temp_dir("q-purge");
    std::fs::create_dir_all(base.join("w/job")).unwrap();
    std::fs::write(base.join("w/job/a"), b"a").unwrap();
    let w = Real::new(&base);
    let (id, out) = w.clean(&base.join("w/job"), "directory", DeleteMode::Quarantine);
    out.unwrap();
    let item = PathBuf::from(w.live(id).unwrap().quarantine_path);
    let r = purge(&w, &[]);
    assert_eq!(r.purged.len(), 1, "{r:?}");
    assert!(!item.exists());
    assert_eq!(w.status(id), Status::Cleaned);
    assert_eq!(
        std::fs::read_dir(base.join("db/quarantine"))
            .unwrap()
            .count(),
        0
    );
}

fn sandboxed_item(label: &str) -> (Sandbox, Real, bitrot_sanitation_core::model::ObjectId) {
    let sb = Sandbox::new(label);
    let w = Real::new(&sb.dir);
    std::fs::create_dir_all(sb.dir.join("w")).unwrap();
    let f = sb.dir.join("w/f");
    std::fs::write(&f, b"x").unwrap();
    let (id, out) = w.clean(&f, "file", DeleteMode::Quarantine);
    out.unwrap();
    (sb, w, id)
}

/// P05-TS05 through the binary: `quarantine list` names the item and its
/// area; `quarantine purge --dry-run` lists it and changes nothing;
/// `quarantine purge <id>` of an object with no held row is `BROT301`.
#[test]
fn ts05_list_and_dry_run_through_the_binary() {
    let (sb, w, id) = sandboxed_item("q-bin");
    let db = w.env.db_file.clone();
    let out = sb
        .cmd(&["quarantine", "list"])
        .env("BROT_DB", &db)
        .assert()
        .success();
    let text = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(
        text.contains(&id.to_string()) && text.contains("central area"),
        "{text}"
    );
    let item = PathBuf::from(w.live(id).unwrap().quarantine_path);
    let out = sb
        .cmd(&["quarantine", "purge", "--dry-run", "--older-than", "1s"])
        .env("BROT_DB", &db)
        .assert()
        .success();
    let text = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(text.contains("would purge"), "{text}");
    assert!(item.exists());
    let other = w.register("file", &sb.dir.join("w/none"));
    sb.cmd(&["quarantine", "purge", "--yes", &other.to_string()])
        .env("BROT_DB", &db)
        .assert()
        .code(3);
    assert_eq!(w.live(id).unwrap().state, QuarantineState::Held);
}

/// P05-TS05 through the binary: `object restore` and `quarantine purge
/// <id>`. Waits for lane D's `FileLocks` (`src/locks.rs` is a stub that
/// fails every lock, so both refuse with `BROT101` today).
#[test]
#[ignore = "waits for lane D's FileLocks (src/locks.rs)"]
fn ts05_restore_and_purge_through_the_binary() {
    let (sb, w, id) = sandboxed_item("q-bin2");
    let db = w.env.db_file.clone();
    sb.cmd(&["object", "restore", &id.to_string()])
        .env("BROT_DB", &db)
        .assert()
        .success();
    assert!(sb.dir.join("w/f").exists());
    let (sb, w, id) = sandboxed_item("q-bin3");
    let db = w.env.db_file.clone();
    sb.cmd(&["quarantine", "purge", "--yes", &id.to_string()])
        .env("BROT_DB", &db)
        .assert()
        .success();
    assert_eq!(w.status(id), Status::Cleaned);
}
