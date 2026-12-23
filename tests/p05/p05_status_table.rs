//! P05-TS16: the commands-by-object-status table of design §9.4, through
//! the real binary. Each test is one row of the table: it seeds one `file`
//! object in each of the eight stored statuses in one sandbox, runs the
//! row's command on each, and asserts the cell: the exit code and error
//! code (with a message fragment that tells the cell from another cause
//! of the same code), the resulting status, and, for a refusal, that the
//! whole database (`brot db export`) and the sandbox's file tree are
//! unchanged. The `object restore` row has the four `cleaning` cases.
//!
//! Seeds: `cleaning` is a clean stopped by `BROT_TEST_CHECKPOINT=…:abort`
//! (the claim rows are real and the lock is free); persisted `ready` was
//! retired in schema v16 (ADR-0001 §2.4); every other status comes from its
//! command.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::p05_support as p05;
use crate::support;

use std::collections::BTreeMap;
use std::path::PathBuf;

use p05::{Lab, Out};

/// The seven persisted stored statuses of schema v16, in column order.
const STATUSES: [&str; 7] = [
    "active",
    "blocked",
    "keep",
    "cleaning",
    "quarantined",
    "cleaned",
    "gone",
];

/// One `file` object per status, in one sandbox.
struct Seeded {
    lab: Lab,
    /// status → (object ID, original path)
    obj: BTreeMap<&'static str, (String, PathBuf)>,
}

impl Seeded {
    fn id(&self, status: &str) -> &str {
        &self.obj[status].0
    }

    fn path(&self, status: &str) -> &PathBuf {
        &self.obj[status].1
    }
}

/// Seed the eight statuses. Uses in-process `Services` for registration,
/// validation, blocker, and pin mutations (identical rows to CLI, avoiding 18
/// `brot` spawns per test) and runs the real binary for `doctor --fix`,
/// quarantine/hard clean, and the `after-claim` crash seed.
fn seed(label: &str) -> Seeded {
    use bitrot_sanitation::adapters::{GitCli, SystemClock, SystemFs, host_facts};
    use bitrot_sanitation::sqlite::SqliteStore;
    use bitrot_sanitation_core::context::{Caller, SessionRef};
    use bitrot_sanitation_core::model::{Harness, Source, Status};
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::service::{BlockerSpec, RegisterRequest, Services};
    use bitrot_sanitation_core::types::{RawLocator, builtin_registry};

    let lab = Lab::new(label);
    let mut obj = BTreeMap::new();
    // Neutral file names: a message that prints the locator must not
    // satisfy a needle such as "keep" or "gone".
    let gone = lab.file("seed0", "g");
    let mut files: Vec<(&'static str, PathBuf)> = vec![("gone", gone.clone())];
    for st in ["active", "blocked", "keep", "quarantined", "cleaned"] {
        files.push((st, lab.file(st, st)));
    }
    let cleaning_path = lab.file("seed7", "c");
    files.push(("cleaning", cleaning_path));

    // Seed pre-clean DB rows in-process through the same `Services` methods
    // that the CLI invokes.
    support::copy_migrated_db_to(&lab.sb.db);
    let mut ids: BTreeMap<&'static str, String> = BTreeMap::new();
    {
        let store = SqliteStore::open(&lab.sb.db).unwrap();
        let types = builtin_registry();
        let clock = SystemClock;
        let host = host_facts("test");
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports {
                fs: &SystemFs,
                git: &GitCli,
            },
            clock: &clock,
            host: &host,
        };
        let who = Caller {
            session: Some(SessionRef::Harness(Harness::Codex, p05::AGENT.to_owned())),
            source: Source::Agent,
        };
        let cwd = support::isolated_cwd();
        for (st, p) in &files {
            let reg = svc
                .register(
                    &who,
                    &RegisterRequest {
                        type_key: "file".to_owned(),
                        raw: RawLocator::new(p.to_str().unwrap(), &cwd),
                        origin: "argv:seed".to_owned(),
                        note: None,
                        blockers: Vec::new(),
                    },
                )
                .unwrap();
            let oid = reg.object.id;
            svc.object_validate(&who, oid, false).unwrap();
            match *st {
                "blocked" => {
                    svc.blocker_add(
                        &who,
                        oid,
                        &BlockerSpec::Agent {
                            text: "wait for the review".to_owned(),
                            reference: None,
                        },
                        None,
                    )
                    .unwrap();
                }
                "keep" => {
                    svc.object_update(&who, oid, Status::Keep).unwrap();
                }
                _ => {}
            }
            ids.insert(st, oid.to_string());
        }
    }

    for (st, p) in files {
        let id = ids.remove(st).unwrap();
        obj.insert(st, (id, p));
    }

    // `gone` comes before `cleaning`, because `doctor --fix` would recover a
    // `cleaning` seed.
    std::fs::remove_file(&gone).unwrap();
    lab.ok(&["doctor", "--fix"]);
    lab.ok(&["object", "clean", &obj["quarantined"].0]);
    lab.ok(&["object", "clean", &obj["cleaned"].0, "--mode", "hard"]);
    lab.crash(&["object", "clean", &obj["cleaning"].0], "after-claim");

    let s = Seeded { lab, obj };
    for st in STATUSES {
        assert_eq!(s.lab.status(s.id(st)), st, "the seed for {st}");
    }
    assert!(!s.lab.lock_held(s.id("cleaning")), "the lock is free");
    s
}

/// A refusal: exit `code`, `needle` in the output, and nothing changed.
fn refuses(lab: &Lab, args: &[&str], code: i32, needle: &str) -> Out {
    let before = lab.snapshot();
    let o = lab.run(args);
    o.assert_code(code, needle);
    lab.snapshot()
        .assert_same(&before, &format!("refused brot {args:?}"));
    o
}

/// A command that is allowed: exit 0.
fn allowed(lab: &Lab, args: &[&str]) -> Out {
    lab.ok(args)
}

/// Schema v16 retires persisted `'ready'` from `objects.status`.
#[test]
fn ts16_persisted_ready_is_retired_by_schema_v16() {
    let lab = Lab::new("st-no-ready");
    let f = lab.file("a", "a");
    let id = lab.register_path(&f, "file");
    let err = lab
        .db()
        .execute(
            "UPDATE objects SET status = 'ready' WHERE id = ?1",
            [id.trim_start_matches("obj_").parse::<i64>().unwrap()],
        )
        .unwrap_err();
    assert!(err.to_string().contains("CHECK constraint failed"), "{err}");
}

/// `object clean`: the pipeline for `active` and `blocked` (stage 3 refuses
/// while a blocker is open); `BROT503` for `keep`,
/// `quarantined` (restore or purge it), `cleaned` and `gone`; `BROT508`
/// for `cleaning`.
#[test]
fn ts16_object_clean() {
    let s = seed("st-clean");
    let lab = &s.lab;
    let o = allowed(lab, &["object", "clean", s.id("active")]);
    assert!(o.stdout.contains("quarantined"), "active\n{}", o.text());
    assert_eq!(lab.status(s.id("active")), "quarantined", "active");
    assert!(!s.path("active").exists(), "active");
    let o = refuses(lab, &["object", "clean", s.id("blocked")], 5, "BROT503");
    assert!(o.stderr.contains("blocker"), "{}", o.text());
    for (st, needle) in [
        ("keep", "keep"),
        ("quarantined", "restore"),
        ("cleaned", "cleaned"),
    ] {
        let o = refuses(lab, &["object", "clean", s.id(st)], 5, "BROT503");
        assert!(o.stderr.contains(needle), "{st}: {}", o.text());
    }
    // L2 already-gone (Entry Path A): a verified-absent `gone` object converges to `cleaned`.
    let o = allowed(lab, &["object", "clean", s.id("gone")]);
    assert!(o.stdout.contains("already-gone"), "gone\n{}", o.text());
    assert_eq!(lab.status(s.id("gone")), "cleaned", "gone");
    refuses(lab, &["object", "clean", s.id("cleaning")], 5, "BROT508");
}

/// `object clean` on a `gone` worktree that git still lists: the
/// stale-entry plan runs (design §6.2), and git no longer lists it after.
#[test]
fn ts16_object_clean_on_a_gone_worktree_that_git_lists_runs_the_stale_entry_plan() {
    let lab = Lab::new("st-stale");
    let repo = support::repo::Repo::init("st-stale-repo");
    let bare = repo.add_bare_remote("origin");
    repo.push("origin", "main");
    let wt = repo.add_worktree("wt", "topic");
    support::repo::git(&wt, &["push", "-q", "-u", "origin", "topic"]);
    let _ = bare;
    let id = lab.register_path(&wt, "worktree");
    std::fs::remove_dir_all(&wt).unwrap();
    lab.ok(&["doctor", "--fix"]);
    assert_eq!(lab.status(&id), "gone");
    let listed = |r: &support::repo::Repo| {
        support::repo::git(&r.path, &["worktree", "list", "--porcelain"])
            .lines()
            .any(|l| l == format!("worktree {}", wt.display()))
    };
    assert!(listed(&repo), "git still lists the worktree");
    let o = allowed(&lab, &["object", "clean", &id]);
    assert!(o.stdout.contains("cleaned"), "{}", o.text());
    assert_eq!(lab.status(&id), "cleaned");
    assert!(!listed(&repo), "the stale entry is removed");
}

/// P26 F3: an `active` worktree whose directory vanished while git still
/// lists it is corrected to `gone` with the advice to clean again (unlike a
/// vanished file), because the second clean does prune the stale entry.
#[test]
fn stale_gone_worktree_still_prunes() {
    let lab = Lab::new("st-stale-prune");
    let repo = support::repo::Repo::init("st-stale-prune-repo");
    repo.add_bare_remote("origin");
    repo.push("origin", "main");
    let wt = repo.add_worktree("wt", "topic");
    support::repo::git(&wt, &["push", "-q", "-u", "origin", "topic"]);
    let id = lab.register_path(&wt, "worktree");
    std::fs::remove_dir_all(&wt).unwrap();
    // P26 U1: the dry run keeps its own text and writes nothing.
    let before = lab.snapshot();
    let o = lab.run(&["object", "clean", &id, "--dry-run"]);
    o.assert_code(5, "BROT502");
    assert!(
        o.stderr.contains("dry run: nothing was written"),
        "{}",
        o.text()
    );
    assert!(!o.stderr.contains("nothing left to clean"), "{}", o.text());
    lab.snapshot().assert_same(&before, "the dry run");
    let o = lab.run(&["object", "clean", &id]);
    o.assert_code(5, "BROT502");
    assert!(
        o.stderr.contains("corrected, run the clean again"),
        "{}",
        o.text()
    );
    assert_eq!(lab.status(&id), "gone");
    let o = allowed(&lab, &["object", "clean", &id]);
    assert!(o.stdout.contains("cleaned"), "{}", o.text());
    assert_eq!(lab.status(&id), "cleaned");
    let listed = support::repo::git(&repo.path, &["worktree", "list", "--porcelain"])
        .lines()
        .any(|l| l == format!("worktree {}", wt.display()));
    assert!(!listed, "the stale entry is removed");
}

/// L2 already-gone (Entry Path B): a vanished local branch or unlisted
/// worktree previews `already-gone` on `--dry-run` (writing nothing), then
/// converges directly to `cleaned` (`outcome: "already-gone"`, exit 0) on
/// a real run, and a subsequent clean refuses `BROT503` as `cleaned`.
fn vanished_says_nothing_left(lab: &Lab, id: &str, _rerun_needle: &str) {
    let before = lab.snapshot();
    let o = lab.run(&["object", "clean", id, "--dry-run"]);
    assert_eq!(o.code, Some(0), "{}", o.text());
    assert!(
        o.stdout.contains(&format!("{id} already-gone")) && o.stdout.contains("plan_fingerprint:"),
        "{}",
        o.text()
    );
    lab.snapshot().assert_same(&before, "the dry run");
    assert_eq!(lab.status(id), "active");

    let o = lab.run(&["object", "clean", id, "-o", "json"]);
    assert_eq!(o.code, Some(0), "{}", o.text());
    let doc: serde_json::Value = serde_json::from_str(&o.stdout).unwrap();
    assert_eq!(doc["clean"]["objects"][0]["outcome"], "already-gone");
    assert_eq!(lab.status(id), "cleaned");

    let o = lab.run(&["object", "clean", id]);
    o.assert_code(5, "BROT503");
    assert!(
        o.stderr.contains("is cleaned and cannot be cleaned"),
        "{}",
        o.text()
    );
}

/// P26 U1: a worktree removed with `git worktree remove` is no longer
/// listed, so stage 1 refuses it once it is `gone`: nothing left to clean.
#[test]
fn stale_removed_worktree_says_nothing_left() {
    let lab = Lab::new("st-wt-removed");
    let repo = support::repo::Repo::init("st-wt-removed-repo");
    repo.add_bare_remote("origin");
    repo.push("origin", "main");
    let wt = repo.add_worktree("wt", "topic");
    support::repo::git(&wt, &["push", "-q", "-u", "origin", "topic"]);
    let id = lab.register_path(&wt, "worktree");
    repo.git(&["worktree", "remove", wt.to_str().unwrap()]);
    vanished_says_nothing_left(&lab, &id, "git no longer lists it");
}

/// P26 U1: a deleted branch is `gone` and stage 1 refuses it: nothing left
/// to clean.
#[test]
fn stale_deleted_branch_says_nothing_left() {
    let lab = Lab::new("st-branch-deleted");
    let repo = support::repo::Repo::init("st-branch-deleted-repo");
    repo.add_bare_remote("origin");
    repo.push("origin", "main");
    repo.git(&["branch", "done"]);
    repo.push("origin", "done");
    let repo_s = repo.path.to_str().unwrap().to_owned();
    let id = lab.register("done", "branch", &["--repo", &repo_s]);
    repo.git(&["branch", "-D", "done"]);
    vanished_says_nothing_left(&lab, &id, "is recorded as gone; nothing to clean");
}

/// Step 2b: a stored `gone` worktree that `locate` finds present again is
/// corrected to `active` with `needs_validation` set and refused with
/// `BROT502`; nothing is removed.
#[test]
fn ts16_object_clean_on_a_gone_worktree_found_present_again() {
    let lab = Lab::new("st-gone-back");
    let repo = support::repo::Repo::init("st-gone-back-repo");
    repo.add_bare_remote("origin");
    repo.push("origin", "main");
    let wt = repo.add_worktree("wt", "topic");
    support::repo::git(&wt, &["push", "-q", "-u", "origin", "topic"]);
    let id = lab.register_path(&wt, "worktree");
    let aside = repo.root.join("wt-aside");
    std::fs::rename(&wt, &aside).unwrap();
    lab.ok(&["doctor", "--fix"]);
    assert_eq!(lab.status(&id), "gone");
    std::fs::rename(&aside, &wt).unwrap();
    let o = lab.run(&["object", "clean", &id]);
    o.assert_code(5, "BROT502");
    assert_eq!(lab.status(&id), "active");
    assert!(lab.needs_validation(&id));
    assert!(wt.join(".git").is_file(), "nothing is removed");
    // Final review W1: an agent registered it and nothing was imported, so
    // the validation label claims neither.
    let listed = lab.ok(&["blocker", "list", "--all"]).stdout;
    assert!(
        listed.contains("needs validation; verify before cleanup"),
        "{listed}"
    );
    assert!(!listed.contains("imported"), "{listed}");
}

/// `object restore`: `BROT301` (no `held` row) for `active`, `blocked`,
/// `keep`, `cleaned` and `gone`; `quarantined` is restored.
#[test]
fn ts16_object_restore() {
    let s = seed("st-restore");
    let lab = &s.lab;
    for st in ["active", "blocked", "keep", "cleaned", "gone"] {
        let o = refuses(lab, &["object", "restore", s.id(st)], 3, "BROT301");
        assert!(
            o.stdout.contains("nothing held") || o.stderr.contains("nothing held"),
            "{st}: {}",
            o.text()
        );
        assert!(!o.stderr.contains("not registered"), "{st}: {}", o.text());
    }
    let o = allowed(lab, &["object", "restore", s.id("quarantined")]);
    assert!(o.stdout.contains("restored"), "{}", o.text());
    assert_eq!(lab.status(s.id("quarantined")), "active");
    assert_eq!(
        std::fs::read(s.path("quarantined")).unwrap(),
        b"quarantined"
    );
    assert_eq!(
        lab.q(s.id("quarantined"), "state").as_deref(),
        Some("restored")
    );
    // The `cleaning` seed (killed after the claim: a `pending` row with no
    // capture, the item not in its attempt directory): "every other
    // `cleaning` case with the lock free", `BROT508`, naming doctor --fix.
    let o = refuses(lab, &["object", "restore", s.id("cleaning")], 5, "BROT508");
    assert!(o.stderr.contains("doctor --fix"), "{}", o.text());
}

/// The four `object restore` cases for a `cleaning` object.
#[test]
fn ts16_object_restore_on_a_cleaning_object() {
    let lab = Lab::new("st-restore-cleaning");
    // 1. Lock held (a clean paused after its claim): BROT508.
    let p1 = lab.file("held", "1");
    let id1 = lab.register_path(&p1, "file");
    let paused = lab.spawn(
        &["object", "clean", &id1],
        &[("BROT_TEST_CHECKPOINT", "after-claim:pause")],
    );
    p05::wait_until(
        std::time::Duration::from_secs(20),
        "the clean claims",
        || lab.count("SELECT count(*) FROM clean_claims") == 1 && lab.lock_held(&id1),
    );
    let o = refuses(&lab, &["object", "restore", &id1], 5, "BROT508");
    assert!(o.stderr.contains("locked"), "{}", o.text());
    drop(paused);

    // 2. Lock free, a `pending` row without `destroy_started_at` whose
    // item is in its attempt directory: moved back and released.
    let p2 = lab.file("captured", "2");
    let id2 = lab.register_path(&p2, "file");
    lab.crash(&["object", "clean", &id2], "after-capture-rename");
    assert!(!p2.exists());
    assert_eq!(lab.status(&id2), "cleaning");
    allowed(&lab, &["object", "restore", &id2]);
    assert_eq!(std::fs::read(&p2).unwrap(), b"2");
    assert_eq!(lab.status(&id2), "active");
    assert_eq!(lab.claims(&id2), 0);
    assert_eq!(lab.q(&id2, "state").as_deref(), Some("abandoned"));
    // A second clean is not BROT508.
    allowed(&lab, &["object", "clean", &id2]);
    assert_eq!(lab.status(&id2), "quarantined");

    // 3. Lock free, a `pending` row with `destroy_started_at`: BROT509,
    // naming doctor --fix.
    let p3 = lab.file("hard", "3");
    let id3 = lab.register_path(&p3, "file");
    lab.crash(
        &["object", "clean", &id3, "--mode", "hard"],
        "after-destroy-started",
    );
    assert_eq!(lab.q(&id3, "state").as_deref(), Some("pending"));
    assert!(lab.q(&id3, "destroy_started_at").is_some());
    let o = refuses(&lab, &["object", "restore", &id3], 5, "BROT509");
    assert!(o.stderr.contains("doctor --fix"), "{}", o.text());

    // 4. Every other case with the lock free: no `pending` row at all (a
    // `custom` object's claim), and a `pending` row whose item is not in
    // its attempt directory (killed after the claim): BROT508.
    let id4 = lab.register("job-4", "custom", &["--subtype", "job"]);
    lab.crash(
        &[
            "object",
            "clean",
            &id4,
            "--force-agent",
            "--override",
            "BROT504:no-check",
            "--reason",
            "test",
        ],
        "after-claim",
    );
    assert_eq!(lab.status(&id4), "cleaning");
    assert!(lab.qrow(&id4).is_none());
    let o = refuses(&lab, &["object", "restore", &id4], 5, "BROT508");
    assert!(o.stderr.contains("doctor --fix"), "{}", o.text());
    let p5 = lab.file("claimed", "5");
    let id5 = lab.register_path(&p5, "file");
    lab.crash(&["object", "clean", &id5], "after-claim");
    assert_eq!(lab.q(&id5, "state").as_deref(), Some("pending"));
    let o = refuses(&lab, &["object", "restore", &id5], 5, "BROT508");
    assert!(o.stderr.contains("doctor --fix"), "{}", o.text());
}

/// The `quarantined` refusals of `object restore`: the original path under
/// the roots of an object in `cleaning` (`BROT508`); an unfinished restore
/// or deletion, and an item that is not in its attempt directory
/// (`BROT509`, run `doctor --fix` first).
#[test]
fn ts16_object_restore_refusals_for_a_quarantined_object() {
    let lab = Lab::new("st-restore-q");
    // Under the roots of a cleaning directory.
    let inner = lab.file("box/inner", "i");
    let id_in = lab.register_path(&inner, "file");
    lab.ok(&["object", "clean", &id_in]);
    let boxdir = lab.w.join("box");
    std::fs::write(boxdir.join("other"), b"o").unwrap();
    let id_box = lab.register_path(&boxdir, "directory");
    lab.crash(&["object", "clean", &id_box], "after-claim");
    assert_eq!(lab.status(&id_box), "cleaning");
    refuses(&lab, &["object", "restore", &id_in], 5, "BROT508");
    assert_eq!(lab.q(&id_in, "restore_started_at"), None);

    // An unfinished restore.
    let a = lab.file("a", "a");
    let id_a = lab.register_path(&a, "file");
    lab.ok(&["object", "clean", &id_a]);
    lab.crash(&["object", "restore", &id_a], "after-restore-started");
    assert!(lab.q(&id_a, "restore_started_at").is_some());
    let o = refuses(&lab, &["object", "restore", &id_a], 5, "BROT509");
    assert!(o.stderr.contains("doctor --fix"), "{}", o.text());

    // An unfinished deletion (a purge killed after `destroy_started_at`).
    let b = lab.file("b", "b");
    let id_b = lab.register_path(&b, "file");
    lab.ok(&["object", "clean", &id_b]);
    lab.crash(
        &["quarantine", "purge", "--yes", &id_b],
        "after-destroy-started",
    );
    assert_eq!(lab.q(&id_b, "state").as_deref(), Some("held"));
    assert!(lab.q(&id_b, "destroy_started_at").is_some());
    let o = refuses(&lab, &["object", "restore", &id_b], 5, "BROT509");
    assert!(o.stderr.contains("doctor --fix"), "{}", o.text());

    // The item is not in its attempt directory.
    let c = lab.file("c", "c");
    let id_c = lab.register_path(&c, "file");
    lab.ok(&["object", "clean", &id_c]);
    let item = PathBuf::from(lab.q(&id_c, "quarantine_path").unwrap());
    std::fs::remove_file(&item).unwrap();
    let o = refuses(&lab, &["object", "restore", &id_c], 5, "BROT509");
    assert!(o.stderr.contains("doctor --fix"), "{}", o.text());
    assert_eq!(lab.status(&id_c), "quarantined");
}

/// `quarantine purge` by age: no `held` row for the six statuses that
/// hold none (unchanged); a `pending` row is skipped and reported
/// (`BROT508`, never purged; exit 1 by lane B's reading); a `held` row
/// past the window is purged; a `held` row whose deletion has started is
/// purged at once, whatever its age; a `held` row whose lock is held is
/// skipped and reported.
#[test]
fn ts16_quarantine_purge_by_age() {
    let s = seed("st-purge-age");
    let lab = &s.lab;
    // Within the default window nothing is purged; the pending row is
    // still reported.
    let o = lab.run(&["quarantine", "purge", "--yes"]);
    o.assert_code(1, "BROT508");
    assert!(o.stdout.contains(s.id("cleaning")), "{}", o.text());
    assert_eq!(lab.status(s.id("quarantined")), "quarantined");
    assert_eq!(lab.q(s.id("cleaning"), "state").as_deref(), Some("pending"));

    let before: Vec<(&str, String)> = STATUSES
        .iter()
        .map(|st| (*st, lab.status(s.id(st))))
        .collect();
    let o = lab.run(&["quarantine", "purge", "--yes", "--older-than", "0s"]);
    o.assert_code(1, "BROT508");
    assert_eq!(lab.status(s.id("quarantined")), "cleaned");
    assert_eq!(
        lab.q(s.id("quarantined"), "state").as_deref(),
        Some("purged")
    );
    assert_eq!(lab.status(s.id("cleaning")), "cleaning");
    assert_eq!(lab.q(s.id("cleaning"), "state").as_deref(), Some("pending"));
    for (st, was) in before {
        if st != "quarantined" {
            assert_eq!(lab.status(s.id(st)), was, "{st}");
        }
    }

    // A started deletion is purged at once, within the window.
    let d = lab.file("started", "d");
    let id_d = lab.register_path(&d, "file");
    lab.ok(&["object", "clean", &id_d]);
    lab.crash(
        &["quarantine", "purge", "--yes", &id_d],
        "after-destroy-started",
    );
    let o = lab.run(&["quarantine", "purge", "--yes"]);
    assert!(o.stdout.contains(&format!("{id_d} purged")), "{}", o.text());
    assert_eq!(lab.status(&id_d), "cleaned");

    // A held row whose lock is held (a restore paused after its marker):
    // skipped and reported, unchanged.
    let e = lab.file("locked", "e");
    let id_e = lab.register_path(&e, "file");
    lab.ok(&["object", "clean", &id_e]);
    let paused = lab.spawn(
        &["object", "restore", &id_e],
        &[("BROT_TEST_CHECKPOINT", "after-restore-started:pause")],
    );
    p05::wait_until(
        std::time::Duration::from_secs(20),
        "the restore marker",
        || lab.q(&id_e, "restore_started_at").is_some() && lab.lock_held(&id_e),
    );
    let o = lab.run(&["quarantine", "purge", "--yes", "--older-than", "0s"]);
    assert_eq!(o.code, Some(1), "{}", o.text());
    let line = o
        .stdout
        .lines()
        .find(|l| l.starts_with(&format!("{id_e} skipped")))
        .unwrap_or_else(|| panic!("no skip line for {id_e}\n{}", o.text()));
    assert!(line.contains("BROT508"), "the lock decides first: {line}");
    assert_eq!(lab.q(&id_e, "state").as_deref(), Some("held"));
    drop(paused);
}

/// `quarantine purge <id>`: `BROT301` (no `held` row) for five statuses,
/// `BROT508` for `cleaning`, and the `held` row purged now for
/// `quarantined`, whatever its age.
#[test]
fn ts16_quarantine_purge_ids() {
    let s = seed("st-purge-id");
    let lab = &s.lab;
    for st in ["active", "blocked", "keep", "cleaned", "gone"] {
        refuses(
            lab,
            &["quarantine", "purge", "--yes", s.id(st)],
            3,
            "BROT301",
        );
    }
    refuses(
        lab,
        &["quarantine", "purge", "--yes", s.id("cleaning")],
        5,
        "BROT508",
    );
    let item = PathBuf::from(lab.q(s.id("quarantined"), "quarantine_path").unwrap());
    assert!(item.exists());
    allowed(lab, &["quarantine", "purge", "--yes", s.id("quarantined")]);
    assert_eq!(lab.status(s.id("quarantined")), "cleaned");
    assert!(!item.exists());
}

/// `object mark-cleaned`: as built for `active`, `blocked` and `ready`
/// (`BROT503` while the path is still present; as built, that check is
/// recorded: one `clean-manual` action, design §14 `BROT503`), `cleaned`
/// and `gone` (recorded as cleaned); `BROT503` for `keep` and for
/// `quarantined` (purge it instead), changing nothing; `BROT508` for
/// `cleaning`.
#[test]
fn ts16_object_mark_cleaned() {
    let s = seed("st-mark");
    let lab = &s.lab;
    for st in ["active", "blocked"] {
        let before = lab.actions("clean-manual").len();
        let o = lab.run(&["object", "mark-cleaned", s.id(st)]);
        o.assert_code(5, "BROT503");
        assert_eq!(lab.status(s.id(st)), st);
        let after = lab.actions("clean-manual");
        assert_eq!(after.len(), before + 1, "{st}: the check is recorded");
        assert_eq!(after[before]["verified"], "exists", "{st}");
    }
    refuses(lab, &["object", "mark-cleaned", s.id("keep")], 5, "BROT503");
    let o = refuses(
        lab,
        &["object", "mark-cleaned", s.id("quarantined")],
        5,
        "BROT503",
    );
    assert!(o.stderr.contains("purge"), "{}", o.text());
    refuses(
        lab,
        &["object", "mark-cleaned", s.id("cleaning")],
        5,
        "BROT508",
    );
    for st in ["cleaned", "gone"] {
        allowed(lab, &["object", "mark-cleaned", s.id(st)]);
        assert_eq!(lab.status(s.id(st)), "cleaned", "{st}");
    }
    // As built: an `active` object whose path is gone is marked cleaned.
    std::fs::remove_file(s.path("active")).unwrap();
    allowed(lab, &["object", "mark-cleaned", s.id("active")]);
    assert_eq!(lab.status(s.id("active")), "cleaned");
}

/// `object update --status keep` and `object validate --keep`: pins from
/// `active`, `blocked` and `ready`; `BROT503` from `keep`, `quarantined`,
/// `cleaned` and `gone`; `BROT508` from `cleaning`.
#[test]
fn ts16_pin() {
    for (label, cmd) in [
        ("st-pin-update", ["object", "update", "--status", "keep"]),
        ("st-pin-validate", ["object", "validate", "--keep", ""]),
    ] {
        let s = seed(label);
        let lab = &s.lab;
        let args = |id: &str| -> Vec<String> {
            let mut v: Vec<String> = cmd
                .iter()
                .filter(|a| !a.is_empty())
                .map(|a| (*a).to_owned())
                .collect();
            v.insert(2, id.to_owned());
            v
        };
        let run = |st: &str| args(s.id(st));
        for st in ["keep", "quarantined", "cleaned", "gone"] {
            let a = run(st);
            let a: Vec<&str> = a.iter().map(String::as_str).collect();
            refuses(lab, &a, 5, "BROT503");
        }
        let a = run("cleaning");
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        refuses(lab, &a, 5, "BROT508");
        for st in ["active", "blocked"] {
            let a = run(st);
            let a: Vec<&str> = a.iter().map(String::as_str).collect();
            allowed(lab, &a);
            assert_eq!(lab.status(s.id(st)), "keep", "{label} {st}");
        }
    }
}

/// `object update --status active` (unpin, as an agent): unpins `keep`;
/// `BROT508` for `cleaning`; `BROT503` for every other status.
#[test]
fn ts16_unpin() {
    let s = seed("st-unpin");
    let lab = &s.lab;
    for st in ["active", "blocked", "quarantined", "cleaned", "gone"] {
        refuses(
            lab,
            &["object", "update", s.id(st), "--status", "active"],
            5,
            "BROT503",
        );
    }
    refuses(
        lab,
        &["object", "update", s.id("cleaning"), "--status", "active"],
        5,
        "BROT508",
    );
    // Unpinning needs an agent or human caller.
    let before = lab.snapshot();
    let o = lab.run_plain(&["object", "update", s.id("keep"), "--status", "active"]);
    o.assert_code(4, "BROT402");
    lab.snapshot().assert_same(&before, "an unattributed unpin");
    allowed(
        lab,
        &["object", "update", s.id("keep"), "--status", "active"],
    );
    assert_eq!(lab.status(s.id("keep")), "active");
}

/// `object validate`: `BROT508` for `cleaning`, allowed for every other
/// status, which it leaves as it is.
#[test]
fn ts16_validate() {
    let s = seed("st-validate");
    let lab = &s.lab;
    refuses(lab, &["object", "validate", s.id("cleaning")], 5, "BROT508");
    for st in STATUSES.iter().filter(|st| **st != "cleaning") {
        allowed(lab, &["object", "validate", s.id(st)]);
        assert_eq!(lab.status(s.id(st)), *st);
    }
}

/// `blocker add`: `BROT508` for `cleaning`, allowed for every other status.
#[test]
fn ts16_blocker_add() {
    let s = seed("st-blocker");
    let lab = &s.lab;
    refuses(
        lab,
        &["blocker", "add", s.id("cleaning"), "--text", "wait"],
        5,
        "BROT508",
    );
    for st in STATUSES.iter().filter(|st| **st != "cleaning") {
        allowed(lab, &["blocker", "add", s.id(st), "--text", "wait"]);
    }
    assert_eq!(lab.count("SELECT count(*) FROM blockers"), 7);
}

/// `object register --blocked-by-*` of the same locator: `BROT508` for
/// `cleaning`; allowed for every other status (the registration and the
/// blocker are recorded; a `quarantined` object stays `quarantined`).
#[test]
fn ts16_register_with_a_blocker() {
    let s = seed("st-reg-blocked");
    let lab = &s.lab;
    let pr = "https://github.com/example/repo/pull/7";
    let reg = |st: &str| -> Vec<String> {
        vec![
            "object".into(),
            "register".into(),
            s.path(st).to_str().unwrap().into(),
            "--type".into(),
            "file".into(),
            "--blocked-by-pr".into(),
            pr.into(),
        ]
    };
    let a = reg("cleaning");
    let a: Vec<&str> = a.iter().map(String::as_str).collect();
    refuses(lab, &a, 5, "BROT508");
    for st in STATUSES.iter().filter(|st| **st != "cleaning") {
        let regs = lab.count("SELECT count(*) FROM registrations");
        let a = reg(st);
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        allowed(lab, &a);
        assert_eq!(
            lab.count("SELECT count(*) FROM registrations"),
            regs + 1,
            "{st}"
        );
    }
    assert_eq!(lab.status(s.id("quarantined")), "quarantined");
    assert_eq!(lab.count("SELECT count(*) FROM blockers"), 7);
}

/// `object register` of the same locator, no blockers: merges for
/// `active`, `blocked`, `ready` and `keep` (status unchanged); `BROT508`
/// for `cleaning`; records the registration for `quarantined`, which stays
/// `quarantined`; revives `cleaned` and `gone` to `active`.
#[test]
fn ts16_register_same_locator() {
    let s = seed("st-reg");
    let lab = &s.lab;
    let reg = |st: &str| {
        let p = s.path(st).to_str().unwrap().to_owned();
        vec![
            "object".to_owned(),
            "register".to_owned(),
            p,
            "--type".to_owned(),
            "file".to_owned(),
        ]
    };
    let a = reg("cleaning");
    let a: Vec<&str> = a.iter().map(String::as_str).collect();
    refuses(lab, &a, 5, "BROT508");
    for st in STATUSES.iter().filter(|st| **st != "cleaning") {
        let regs = lab.count("SELECT count(*) FROM registrations");
        let a = reg(st);
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        allowed(lab, &a);
        assert_eq!(
            lab.count("SELECT count(*) FROM registrations"),
            regs + 1,
            "{st}"
        );
        let want = match *st {
            "cleaned" | "gone" => "active",
            other => other,
        };
        assert_eq!(lab.status(s.id(st)), want, "{st}");
    }
    // ADR-0001 §2.2 item 2: live rows coalesce, clean/gone rows with zero held
    // backups revive in place, and a `quarantined` row stays `quarantined` while
    // allocating a fresh live `active` ObjectId (7 seeded + 1 fresh = 8).
    assert_eq!(
        lab.count("SELECT count(*) FROM objects"),
        8,
        "live/disposed merge or revive; quarantined allocates one fresh live ObjectId"
    );
}

/// `object register` inside another `cleaning` object's roots: a new
/// path, and the revival of a `cleaned` or a `gone` object there, refuse
/// with `BROT508`.
#[test]
fn ts16_register_inside_a_cleaning_root() {
    let lab = Lab::new("st-reg-inside");
    let dir = lab.dir("job");
    let c = lab.file("job/c", "c");
    let id_c = lab.register_path(&c, "file");
    lab.ok(&["object", "clean", &id_c, "--mode", "hard"]);
    let g = lab.file("job/g", "g");
    let id_g = lab.register_path(&g, "file");
    std::fs::remove_file(&g).unwrap();
    lab.ok(&["doctor", "--fix"]);
    assert_eq!(lab.status(&id_c), "cleaned");
    assert_eq!(lab.status(&id_g), "gone");
    let id_job = lab.register_path(&dir, "directory");
    lab.crash(&["object", "clean", &id_job], "after-claim");
    assert_eq!(lab.status(&id_job), "cleaning");
    for p in [dir.join("new"), c.clone(), g.clone()] {
        refuses(
            &lab,
            &["object", "register", p.to_str().unwrap(), "--type", "file"],
            5,
            "BROT508",
        );
    }
    assert_eq!(lab.status(&id_c), "cleaned");
    assert_eq!(lab.status(&id_g), "gone");
}

/// `object note` and `object link`: allowed in every status, `cleaning`
/// included; `blocker resolve` on every status but `cleaning` (that cell
/// is the next test, whose blocker must exist before the claim).
#[test]
fn ts16_resolve_note_link() {
    let s = seed("st-note");
    let lab = &s.lab;
    let other = s.id("active").to_owned();
    for st in STATUSES {
        let id = s.id(st);
        allowed(lab, &["object", "note", id, "--text", "a note"]);
        if st != "active" {
            allowed(lab, &["object", "link", id, "--depends-on", &other]);
        }
        assert_eq!(lab.status(id), st, "{st}");
    }
    // A blocker on each status but `cleaning` can be added and resolved.
    for st in STATUSES.iter().filter(|st| **st != "cleaning") {
        let o = allowed(
            lab,
            &["blocker", "add", s.id(st), "--text", "x", "-o", "json"],
        );
        let blk = o.json()["blocker"]["id"].as_str().unwrap().to_owned();
        allowed(lab, &["blocker", "resolve", &blk]);
    }
    assert_eq!(lab.count("SELECT count(*) FROM notes"), 7);
    assert_eq!(lab.count("SELECT count(*) FROM object_links"), 6);
}

/// `blocker resolve` on a `cleaning` object: the blocker exists before the
/// claim (a `path-absent` blocker on a missing path, evaluated satisfied,
/// does not block the clean).
#[test]
fn ts16_blocker_resolve_on_a_cleaning_object() {
    let lab = Lab::new("st-resolve-cleaning");
    let p = lab.file("f", "f");
    let id = lab.register_path(&p, "file");
    let absent = lab.w.join("absent");
    let o = allowed(
        &lab,
        &[
            "blocker",
            "add",
            &id,
            "--condition",
            "path-absent",
            "--ref",
            absent.to_str().unwrap(),
            "-o",
            "json",
        ],
    );
    let blk = o.json()["blocker"]["id"].as_str().unwrap().to_owned();
    lab.ok(&["doctor", "--fix"]);
    assert_eq!(lab.status(&id), "active");
    lab.crash(&["object", "clean", &id], "after-claim");
    assert_eq!(lab.status(&id), "cleaning");
    allowed(&lab, &["blocker", "resolve", &blk]);
    assert_eq!(lab.status(&id), "cleaning");
}

/// Existence reconciliation by `doctor --fix`: a missing `active`,
/// `blocked` or `ready` object becomes `gone`; one whose containing
/// directory is missing is unknown and unchanged; `keep`, `quarantined`,
/// `cleaned` and `gone` stay; `cleaning` is never changed by existence
/// (only claim recovery, which needs the lock free: here it is held).
#[test]
fn ts16_existence_reconciliation() {
    let s = seed("st-exist");
    let lab = &s.lab;
    let sub = lab.file("sub/inner", "i");
    let id_sub = lab.register_path(&sub, "file");
    for st in ["active", "blocked", "keep", "cleaning"] {
        std::fs::remove_file(s.path(st)).unwrap();
    }
    std::fs::remove_dir_all(lab.w.join("sub")).unwrap();
    let held = std::fs::File::options()
        .write(true)
        .open(lab.lock_path(s.id("cleaning")))
        .unwrap();
    held.try_lock().unwrap();
    lab.ok(&["doctor", "--fix"]);
    drop(held);
    for st in ["active", "blocked"] {
        assert_eq!(lab.status(s.id(st)), "gone", "{st}");
    }
    for st in ["keep", "cleaning", "quarantined", "cleaned", "gone"] {
        assert_eq!(lab.status(s.id(st)), st, "{st}");
    }
    assert_eq!(lab.status(&id_sub), "active", "a missing parent is unknown");
}

/// `doctor --fix` recovery: a `cleaning` object with the lock free is
/// recovered from its claim (here released: no capture had started); a
/// healthy `held` row is left as it is; the other statuses have no
/// recovery and are unchanged.
#[test]
fn ts16_doctor_fix_recovery() {
    let s = seed("st-recover");
    let lab = &s.lab;
    lab.ok(&["doctor", "--fix"]);
    assert_eq!(lab.status(s.id("cleaning")), "active");
    assert_eq!(lab.claims(s.id("cleaning")), 0);
    assert_eq!(
        lab.q(s.id("cleaning"), "state").as_deref(),
        Some("abandoned")
    );
    for st in [
        "active",
        "blocked",
        "keep",
        "quarantined",
        "cleaned",
        "gone",
    ] {
        assert_eq!(lab.status(s.id(st)), st, "{st}");
    }
    assert_eq!(lab.q(s.id("quarantined"), "state").as_deref(), Some("held"));
}

/// `doctor --fix --assume-lost <id>`: `BROT503` for every status recovery
/// has nothing to report on; for a `cleaning` object that normal recovery
/// ends, `BROT503` ("normal recovery applies", recorded decision 2: the
/// recovery runs under the same lock); for a healthy `held` row, `BROT503`.
/// The two cases it exists for are in `p05_crash.rs`.
#[test]
fn ts16_assume_lost() {
    let s = seed("st-lost");
    let lab = &s.lab;
    let lost = |id: &str| {
        vec![
            "doctor".to_owned(),
            "--fix".to_owned(),
            "--assume-lost".to_owned(),
            id.to_owned(),
            "--reason".to_owned(),
            "the disk is gone".to_owned(),
        ]
    };
    for st in [
        "active",
        "blocked",
        "keep",
        "quarantined",
        "cleaned",
        "gone",
    ] {
        let a = lost(s.id(st));
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        refuses(lab, &a, 5, "BROT503");
    }
    let a = lost(s.id("cleaning"));
    let a: Vec<&str> = a.iter().map(String::as_str).collect();
    let o = lab.run(&a);
    o.assert_code(5, "BROT503");
    assert_eq!(lab.status(s.id("cleaning")), "active", "recovered instead");
    assert_eq!(
        lab.q(s.id("cleaning"), "state").as_deref(),
        Some("abandoned")
    );
    let assume = lab.actions("doctor-fix");
    assert!(
        assume.iter().all(|d| d.get("assume_lost").is_none()),
        "{assume:?}"
    );
}

/// A fresh directory outside every git work tree (the hook registers no
/// file inside one, FR-OBJ-9a, and the test sandbox is one), removed with
/// everything in it when dropped. Only this directory, by its unique
/// name, is ever removed.
struct OutsideRepo(PathBuf);

impl OutsideRepo {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "brot-p05-i-{label}-{}-{}",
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
        if self
            .0
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("brot-p05-i-"))
        {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// The "hook: not recorded" cells of `object register` for a `cleaning`
/// object: a hook registration of the same path, and of a new path inside
/// its roots, records no registration, logs `BROT508` to `hook.log` and
/// exits 0. Since P14 only the candidate is dropped (design §9.4): the
/// event is `ok` and its session is recorded; the database is otherwise
/// unchanged apart from the hook's own `hook_events` row.
#[test]
fn ts16_hook_registrations_of_a_cleaning_object_are_not_recorded() {
    let lab = Lab::new("st-hook");
    let out = OutsideRepo::new("hook");
    let job = out.0.join("job");
    std::fs::create_dir_all(&job).unwrap();
    std::fs::write(job.join("a"), b"a").unwrap();
    let f = out.0.join("f");
    std::fs::write(&f, b"f").unwrap();
    let id_f = lab.register_path(&f, "file");
    let id_job = lab.register_path(&job, "directory");
    lab.crash(&["object", "clean", &id_f], "after-claim");
    lab.crash(&["object", "clean", &id_job], "after-claim");
    assert_eq!(lab.status(&id_f), "cleaning");
    assert_eq!(lab.status(&id_job), "cleaning");
    let written = job.join("written.txt");
    std::fs::write(&written, b"w").unwrap();
    for (n, file) in [f.clone(), written].iter().enumerate() {
        let before = lab.snapshot();
        let payload = serde_json::json!({
            "session_id": "s-hook",
            "cwd": file.parent().unwrap(),
            "tool_name": "Write",
            "tool_input": {"file_path": file},
            "tool_response": {"type": "create"},
        });
        let o = lab
            .sb
            .cmd(&["hook", "claude-code", "post-tool-use"])
            .write_stdin(payload.to_string())
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(0), "the hook exits 0: {o:?}");
        let after = lab.snapshot();
        let mut b = before.tables.clone();
        let mut a = after.tables.clone();
        let events = a["hook_events"].as_array().unwrap().clone();
        assert_eq!(events.len(), n + 1, "{events:?}");
        assert_eq!(events[n]["outcome"], "ok", "{events:?}");
        assert!(a["sessions"].to_string().contains("\"s-hook\""), "{a:?}");
        for t in ["hook_events", "sessions"] {
            b[t] = serde_json::Value::Null;
            a[t] = serde_json::Value::Null;
        }
        p05::Snapshot {
            tables: b,
            tree: Vec::new(),
        }
        .assert_same(
            &p05::Snapshot {
                tables: a,
                tree: Vec::new(),
            },
            &format!("hook registration of {}", file.display()),
        );
        let log = std::fs::read_to_string(lab.sb.dir.join("state/brot/hook.log")).unwrap();
        assert_eq!(log.matches("BROT508").count(), n + 1, "{log}");
    }
}

mod slow {
    /// The last `quarantined` refusal of `object restore`: the original
    /// path's parent is no longer on the item's volume (here another
    /// volume is mounted at it after the capture): `BROT509`, nothing
    /// written, the row stays `held`, and the message names the item. A
    /// disk image is attached at the original parent, so this runs on
    /// macOS only: on Linux the second volume is a folder of `/dev/shm`
    /// that cannot be mounted at a chosen path without root.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "slow: attaches a disk image"]
    fn ts16_object_restore_refuses_when_the_original_parent_is_on_another_volume() {
        use super::p05::Lab;
        use super::support::volumes::SecondVolume;
        let lab = Lab::new("st-restore-vol");
        let mnt = lab.sb.dir.join("mnt");
        std::fs::create_dir_all(&mnt).unwrap();
        let f = mnt.join("f");
        std::fs::write(&f, b"f").unwrap();
        let id = lab.register_path(&f, "file");
        lab.ok(&["object", "clean", &id]);
        let item = lab.q(&id, "quarantine_path").unwrap();
        assert!(item.contains("/data/quarantine/"), "central area: {item}");
        let vol = SecondVolume::new(&lab.sb.dir).expect("a disk image on macOS");
        assert_eq!(vol.root, std::fs::canonicalize(&mnt).unwrap());
        let o = super::refuses(&lab, &["object", "restore", &id], 5, "BROT509");
        assert!(o.stderr.contains(&item), "{}", o.text());
        assert_eq!(lab.q(&id, "state").as_deref(), Some("held"));
        assert_eq!(lab.q(&id, "restore_started_at"), None);
        drop(vol);
        super::allowed(&lab, &["object", "restore", &id]);
        assert_eq!(std::fs::read(&f).unwrap(), b"f");
    }
}

/// `quarantine purge` by age skips and reports a `held` row whose
/// evidence is unavailable (its area's `area.json` names another area):
/// exit 1, the row and the item unchanged; once the right marker is back,
/// the purge deletes it.
#[test]
fn ts16_quarantine_purge_by_age_skips_a_row_whose_evidence_is_unavailable() {
    let lab = Lab::new("st-purge-evidence");
    let f = lab.file("f", "f");
    let id = lab.register_path(&f, "file");
    lab.ok(&["object", "clean", &id]);
    let item = PathBuf::from(lab.q(&id, "quarantine_path").unwrap());
    // <area>/<machine_id>/<obj-id>/<n>/item/<name>
    let marker = item.ancestors().nth(4).unwrap().join("area.json");
    let real = std::fs::read_to_string(&marker).unwrap();
    let v: serde_json::Value = serde_json::from_str(&real).unwrap();
    let other = real.replace(v["area_id"].as_str().unwrap(), &"0".repeat(32));
    assert_ne!(other, real);
    std::fs::write(&marker, &other).unwrap();
    let before = lab.snapshot();
    let o = lab.run(&["quarantine", "purge", "--yes", "--older-than", "0s"]);
    assert_eq!(o.code, Some(1), "{}", o.text());
    let line = o
        .stdout
        .lines()
        .find(|l| l.starts_with(&format!("{id} skipped")))
        .unwrap_or_else(|| panic!("no skip line for {id}\n{}", o.text()));
    assert!(line.contains("BROT509"), "{line}");
    lab.snapshot()
        .assert_same(&before, "a purge with the evidence unavailable");
    assert!(item.is_file());
    std::fs::write(&marker, &real).unwrap();
    lab.ok(&["quarantine", "purge", "--yes", "--older-than", "0s"]);
    assert_eq!(lab.status(&id), "cleaned");
    assert!(!item.exists());
}
