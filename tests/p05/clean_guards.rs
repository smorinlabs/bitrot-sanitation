//! P05-TS09 guard lines and the P05-T10 registration checks through the
//! built binary (design §9.4): against a `cleaning` object every guarded
//! writer refuses with `BROT508`; the same registrations through `brot
//! hook` record nothing, log `outcome=error` and exit 0.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use std::path::{Path, PathBuf};

use bitrot_sanitation::sqlite::SqliteStore;
use bitrot_sanitation_core::model::{ClaimRow, ObjectId, Status, StatusUpdate};
use bitrot_sanitation_core::store::{self, StoreTx};
use rusqlite::Connection;
use support::brot::Sandbox;

const T: &str = "2026-11-14T08:00:00.000Z";

/// Run `brot` and return (exit code, stdout, stderr).
fn run(sb: &Sandbox, args: &[&str]) -> (i32, String, String) {
    // An agent caller, so that no trust rule answers before the guard.
    let out = sb
        .cmd(args)
        .env("CLAUDE_CODE_SESSION_ID", "s-agent")
        .output()
        .unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn register(sb: &Sandbox, path: &Path, type_key: &str) -> (i32, String, String) {
    run(
        sb,
        &[
            "object",
            "register",
            path.to_str().unwrap(),
            "--type",
            type_key,
        ],
    )
}

/// Put object `id` in `cleaning` with its claim row, as step 10a does.
fn claim(db: &Path, id: i64) {
    let store = SqliteStore::open(db).unwrap();
    let id = ObjectId(id);
    store::write(&store, |tx: &mut dyn StoreTx| {
        tx.insert_claim(&ClaimRow {
            object_id: id,
            leader_id: id,
            prior_status: Status::Active,
            prior_reason: "registered".to_owned(),
            session_id: None,
            mode: None,
            backup_ref: None,
            effect_started_at: None,
            created_at: T.to_owned(),
        })?;
        tx.set_status(
            id,
            &StatusUpdate {
                status: Status::Cleaning,
                reason: "claimed".to_owned(),
                needs_validation: false,
                checked_at: T.to_owned(),
                now: T.to_owned(),
                planes: bitrot_sanitation_core::model::ObjectPlanes::for_initial_status(
                    Status::Cleaning,
                    T,
                ),
            },
        )
    })
    .unwrap();
}

fn count(db: &Path, sql: &str) -> i64 {
    Connection::open(db)
        .unwrap()
        .query_row(sql, [], |r| r.get(0))
        .unwrap()
}

/// A sandbox holding a registered directory `job/` (obj_1) in `cleaning`.
fn cleaning_dir(label: &str) -> (Sandbox, PathBuf) {
    let sb = Sandbox::new(label);
    let job = sb.dir.join("work/job");
    std::fs::create_dir_all(&job).unwrap();
    std::fs::write(job.join("a.txt"), b"a").unwrap();
    let (code, out, err) = register(&sb, &job, "directory");
    assert_eq!(code, 0, "{out}{err}");
    claim(&sb.db, 1);
    (sb, job)
}

fn assert_508(r: &(i32, String, String), what: &str) {
    assert_eq!(r.0, 5, "{what}: {} {}", r.1, r.2);
    assert!(
        r.2.contains("BROT508") || r.1.contains("BROT508"),
        "{what}: {}",
        r.2
    );
}

/// P05-TS09: each writer refuses with `BROT508` against a `cleaning`
/// object, and nothing is written.
#[test]
fn ts09_every_guarded_writer_refuses_a_cleaning_object() {
    let (sb, job) = cleaning_dir("guards-writers");
    let actions = count(&sb.db, "SELECT count(*) FROM action_log");
    let job_s = job.to_str().unwrap();
    let cases: Vec<(&str, Vec<&str>)> = vec![
        (
            "blocker add",
            vec!["blocker", "add", "obj_1", "--text", "wait"],
        ),
        ("validate", vec!["object", "validate", "obj_1"]),
        (
            "validate --keep",
            vec!["object", "validate", "obj_1", "--keep"],
        ),
        (
            "update keep",
            vec!["object", "update", "obj_1", "--status", "keep"],
        ),
        (
            "update active",
            vec!["object", "update", "obj_1", "--status", "active"],
        ),
        ("mark-cleaned", vec!["object", "mark-cleaned", "obj_1"]),
        (
            "register",
            vec!["object", "register", job_s, "--type", "directory"],
        ),
        (
            "register --blocked-by-path",
            vec![
                "object",
                "register",
                job_s,
                "--type",
                "directory",
                "--blocked-by-path",
                "/nowhere",
            ],
        ),
    ];
    for (what, args) in cases {
        assert_508(&run(&sb, &args), what);
    }
    // A new path inside the cleaning object's roots.
    std::fs::write(job.join("new.txt"), b"n").unwrap();
    assert_508(
        &register(&sb, &job.join("new.txt"), "file"),
        "new path inside",
    );
    assert_eq!(count(&sb.db, "SELECT count(*) FROM objects"), 1);
    assert_eq!(count(&sb.db, "SELECT count(*) FROM blockers"), 0);
    assert_eq!(count(&sb.db, "SELECT count(*) FROM action_log"), actions);
    // A path outside is registered as usual.
    let outside = sb.dir.join("work/other.txt");
    std::fs::write(&outside, b"o").unwrap();
    assert_eq!(register(&sb, &outside, "file").0, 0);
}

/// A fresh directory outside every git work tree: the hook registers no
/// file inside one (FR-OBJ-9a), and the test sandbox is one. The test
/// creates it and removes it again when the guard drops; nothing else in
/// it is moved or deleted.
struct OutsideRepo(PathBuf);

impl OutsideRepo {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "brot-lane-a-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(std::fs::canonicalize(&dir).unwrap())
    }
}

impl Drop for OutsideRepo {
    fn drop(&mut self) {
        // Only the directory this test made, by its unique name.
        if self
            .0
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("brot-lane-a-"))
        {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn hook(sb: &Sandbox, file: &Path) {
    let payload = serde_json::json!({
        "session_id": "s-guard",
        "cwd": file.parent().unwrap(),
        "tool_name": "Write",
        "tool_input": {"file_path": file},
        "tool_response": {"type": "create"},
    });
    let out = sb
        .cmd(&["hook", "claude-code", "post-tool-use"])
        .write_stdin(payload.to_string())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "hook must exit 0: {out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
}

fn hook_log(sb: &Sandbox) -> String {
    std::fs::read_to_string(sb.dir.join("state/brot/hook.log")).unwrap_or_default()
}

/// P05-TS09 (hook line): the same registration through `brot hook`
/// records no object, logs `BROT508` to `hook.log`, and exits 0. Since
/// P14 only that candidate is dropped: the event is `ok` and its session
/// writes stay (design §9.4).
#[test]
fn ts09_a_hook_registration_inside_a_cleaning_root_records_nothing() {
    let sb = Sandbox::new("guards-hook");
    let guard = OutsideRepo::new("hook");
    let base = guard.0.clone();
    let job = base.join("job");
    std::fs::create_dir_all(&job).unwrap();
    assert_eq!(register(&sb, &job, "directory").0, 0);
    claim(&sb.db, 1);
    // Control: a write outside the cleaning root registers.
    let outside = base.join("outside.txt");
    std::fs::write(&outside, b"o").unwrap();
    hook(&sb, &outside);
    assert_eq!(
        count(&sb.db, "SELECT count(*) FROM objects"),
        2,
        "{}",
        hook_log(&sb)
    );
    let sessions = count(&sb.db, "SELECT count(*) FROM sessions");
    let file = job.join("written.txt");
    std::fs::write(&file, b"w").unwrap();
    hook(&sb, &file);
    assert_eq!(count(&sb.db, "SELECT count(*) FROM objects"), 2);
    assert_eq!(count(&sb.db, "SELECT count(*) FROM sessions"), sessions);
    assert_eq!(
        count(
            &sb.db,
            "SELECT count(*) FROM hook_events WHERE outcome = 'error'"
        ),
        0
    );
    assert!(hook_log(&sb).contains("BROT508"), "{}", hook_log(&sb));
}

/// P05-TS12 / T10: from P05 the type on disk is checked at registration,
/// on the CLI (`BROT201`) and through the hook (records nothing).
#[test]
fn ts12_registration_checks_the_type_on_disk() {
    let sb = Sandbox::new("guards-type");
    let dir = sb.dir.join("work/d");
    let file = sb.dir.join("work/f.txt");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&file, b"f").unwrap();
    let r = register(&sb, &dir, "file");
    assert_eq!(r.0, 2, "{r:?}");
    assert!(r.2.contains("BROT201"), "{r:?}");
    assert_eq!(register(&sb, &file, "directory").0, 2);
    assert_eq!(register(&sb, &sb.dir.join("work/later"), "directory").0, 0);
    // Through the hook: a file write whose path is a directory.
    let guard = OutsideRepo::new("type");
    let base = guard.0.clone();
    hook(&sb, &base);
    assert_eq!(count(&sb.db, "SELECT count(*) FROM objects"), 1);
    assert!(hook_log(&sb).contains("BROT201"), "{}", hook_log(&sb));
}
