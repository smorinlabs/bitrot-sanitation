//! P05-TS22: for each refusal code of each stage of `object clean`, the
//! difference of the whole database (`brot db export` before and after)
//! equals the "May write" column of design §9.1:
//! - stages 1 and 3 to 9: nothing;
//! - stage 2: the correction (the object's status and reason, and one
//!   `update` action with `source` `clean-stage-2`), nothing else;
//! - step 10b and an effect failure: the `override` action step 10a
//!   wrote, the quarantine row left `abandoned`, and the release (the
//!   prior status back, one `clean` action with `outcome` `released`);
//!   no claim row is left.
//!
//! The difference is taken per table and per row ID, so an unexpected
//! write names its table and row.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::p05_support as p05;
use crate::support;

use std::collections::BTreeMap;

use p05::{Lab, Out};
use serde_json::Value;

/// What changed in one table: rows added, removed, and changed (by `id`,
/// or by the whole row for a table without one).
#[derive(Debug, Default, PartialEq)]
struct TableDiff {
    added: Vec<Value>,
    removed: Vec<Value>,
    changed: Vec<(Value, Value)>,
}

fn key(row: &Value) -> String {
    row.get("id")
        .map_or_else(|| row.to_string(), ToString::to_string)
}

/// The per-table difference of two exports; unchanged tables are left out.
fn diff(before: &Value, after: &Value) -> BTreeMap<String, TableDiff> {
    let mut out = BTreeMap::new();
    let empty = Vec::new();
    for (table, rows_a) in after.as_object().unwrap() {
        let rows_b = before[table].as_array().unwrap_or(&empty);
        let rows_a = rows_a.as_array().unwrap_or(&empty);
        let index = |rows: &[Value]| -> BTreeMap<String, Value> {
            rows.iter().map(|r| (key(r), r.clone())).collect()
        };
        let (b, a) = (index(rows_b), index(rows_a));
        let mut d = TableDiff::default();
        for (k, r) in &a {
            match b.get(k) {
                None => d.added.push(r.clone()),
                Some(old) if old != r => d.changed.push((old.clone(), r.clone())),
                Some(_) => {}
            }
        }
        for (k, r) in &b {
            if !a.contains_key(k) {
                d.removed.push(r.clone());
            }
        }
        if d != TableDiff::default() {
            out.insert(table.clone(), d);
        }
    }
    out
}

fn export(lab: &Lab) -> Value {
    lab.snapshot().tables
}

/// Run `args`; it must exit `code` with `needle`; return the difference.
fn refused(
    lab: &Lab,
    args: &[&str],
    code: i32,
    needle: &str,
) -> (Out, BTreeMap<String, TableDiff>) {
    let before = export(lab);
    let o = lab.run(args);
    o.assert_code(code, needle);
    (o, diff(&before, &export(lab)))
}

/// A refusal that may write nothing at all.
fn writes_nothing(lab: &Lab, args: &[&str], code: i32, needle: &str) {
    let (o, d) = refused(lab, args, code, needle);
    assert!(d.is_empty(), "brot {args:?} wrote {d:#?}\n{}", o.text());
}

/// Stage 1 (`BROT301`, `BROT503`, `BROT508`), stage 3 (`BROT503`), stage
/// 4 (`BROT504`), stage 6 (`BROT505`, `BROT506`, `BROT503` for a
/// registered child), stage 7 (`BROT201`, `BROT402`), stage 8 (a dry run
/// with an uncleared refusal) and stage 9 (`BROT205`): nothing written.
#[test]
fn ts22_refusals_of_stages_1_and_3_to_9_write_nothing() {
    let lab = Lab::new("wr-nothing");
    lab.ok(&["db", "init"]);
    // Stage 1.
    writes_nothing(&lab, &["object", "clean", "obj_999"], 3, "BROT301");
    let keep = lab.file("keep", "k");
    let keep = lab.register_path(&keep, "file");
    lab.ok(&["object", "update", &keep, "--status", "keep"]);
    writes_nothing(&lab, &["object", "clean", &keep], 5, "BROT503");
    let c = lab.file("c", "c");
    let c = lab.register_path(&c, "file");
    lab.crash(&["object", "clean", &c], "after-claim");
    writes_nothing(&lab, &["object", "clean", &c], 5, "BROT508");
    // Stage 3: needs validation, an open blocker.
    // An unattributed registration needs validation.
    let nv = lab.file("nv", "n");
    let o = lab.run_plain(&[
        "object",
        "register",
        nv.to_str().unwrap(),
        "--type",
        "file",
        "-o",
        "name",
    ]);
    assert_eq!(o.code, Some(0), "{}", o.text());
    let nv = o.stdout.trim().to_owned();
    assert!(lab.needs_validation(&nv));
    writes_nothing(&lab, &["object", "clean", &nv], 5, "needs validation");
    let bl = lab.file("bl", "b");
    let bl = lab.register_path(&bl, "file");
    lab.ok(&["blocker", "add", &bl, "--text", "wait"]);
    writes_nothing(&lab, &["object", "clean", &bl], 5, "BROT503");
    // Stage 4.
    let job = lab.register("job", "custom", &["--subtype", "job"]);
    writes_nothing(&lab, &["object", "clean", &job], 5, "BROT504");
    // Stage 6: a primary repository root (deny list), an escaping link,
    // a registered child.
    let repo = support::repo::Repo::init("wr-repo");
    let root = lab.register_path(&repo.path, "directory");
    writes_nothing(&lab, &["object", "clean", &root], 5, "BROT505");
    let ln = lab.dir("ln");
    std::os::unix::fs::symlink(&repo.path, ln.join("out")).unwrap();
    let ln = lab.register_path(&ln, "directory");
    writes_nothing(&lab, &["object", "clean", &ln], 5, "BROT506");
    let parent = lab.dir("parent");
    let child = lab.file("parent/child", "c");
    let parent = lab.register_path(&parent, "directory");
    lab.register_path(&child, "file");
    writes_nothing(&lab, &["object", "clean", &parent], 5, "BROT503");
    // Stage 7.
    writes_nothing(
        &lab,
        &["object", "clean", &job, "--override", "BROT504:no-check"],
        2,
        "BROT201",
    );
    writes_nothing(
        &lab,
        &[
            "object",
            "clean",
            &job,
            "--force",
            "--override",
            "BROT504:no-check",
        ],
        4,
        "BROT402",
    );
    writes_nothing(
        &lab,
        &[
            "object",
            "clean",
            &job,
            "--force-agent",
            "--override",
            "BROT504:locked",
            "--reason",
            "r",
        ],
        2,
        "BROT201",
    );
    // Stage 8: a dry run with an uncleared refusal, and one that would
    // proceed (exit 0).
    writes_nothing(&lab, &["object", "clean", &job, "--dry-run"], 5, "BROT504");
    let ok = lab.file("ok", "o");
    let ok = lab.register_path(&ok, "file");
    let before = export(&lab);
    lab.ok(&["object", "clean", &ok, "--dry-run"]);
    assert!(diff(&before, &export(&lab)).is_empty());
    // Stage 9: --no-input without --yes.
    let o = lab.run(&["object", "clean", &ok, "--no-input"]);
    if o.code == Some(2) {
        writes_nothing(&lab, &["object", "clean", &ok, "--no-input"], 2, "BROT205");
    } else {
        panic!(
            "--no-input without --yes did not refuse with BROT205\n{}",
            o.text()
        );
    }
}

/// Stage 2: a stale stored status. A linked worktree whose directory is gone
/// while git still lists it is NOT zero-effect `already-gone`, so Stage 2
/// writes ONLY the correction (status `gone`, its reason) and one `update`
/// action with `source` `clean-stage-2`, nothing else; then `BROT502`.
/// A changed locator form (`BROT509`) writes nothing.
#[test]
fn ts22_stage_2_writes_only_the_correction() {
    let lab = Lab::new("wr-stage2");
    let repo = support::repo::Repo::init("wr-stage2-repo");
    repo.add_bare_remote("origin");
    repo.push("origin", "main");
    let wt = repo.add_worktree("wt", "topic");
    support::repo::git(&wt, &["push", "-q", "-u", "origin", "topic"]);
    let id = lab.register_path(&wt, "worktree");
    std::fs::remove_dir_all(&wt).unwrap();
    let (o, d) = refused(&lab, &["object", "clean", &id], 5, "BROT502");
    let tables: Vec<&String> = d.keys().collect();
    assert_eq!(tables, ["action_log", "objects"], "{d:#?}\n{}", o.text());
    let log = &d["action_log"];
    assert!(log.removed.is_empty() && log.changed.is_empty(), "{log:#?}");
    assert_eq!(log.added.len(), 1, "{log:#?}");
    assert_eq!(log.added[0]["action"], "update");
    let detail: Value = serde_json::from_str(log.added[0]["detail"].as_str().unwrap()).unwrap();
    assert_eq!(detail["source"], "clean-stage-2", "{detail}");
    let objs = &d["objects"];
    assert!(
        objs.added.is_empty() && objs.removed.is_empty(),
        "{objs:#?}"
    );
    assert_eq!(objs.changed.len(), 1);
    assert_eq!(objs.changed[0].1["status"], "gone");
    assert_eq!(objs.changed[0].1["id"], p05::num(&id));

    // A parent directory replaced by a symlink: the locator form changed.
    let g = lab.file("sub/g", "g");
    let gid = lab.register_path(&g, "file");
    let moved = lab.w.join("sub-real");
    std::fs::rename(lab.w.join("sub"), &moved).unwrap();
    std::os::unix::fs::symlink(&moved, lab.w.join("sub")).unwrap();
    writes_nothing(&lab, &["object", "clean", &gid], 5, "BROT509");
}

mod slow {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::{Lab, diff, export, p05};

    const BOUND: Duration = Duration::from_secs(30);

    /// The rows a release may leave: the `override` action of step 10a,
    /// one `clean` action with `outcome` `released`, the quarantine row
    /// `abandoned` (for a capture), and the object back at its prior
    /// status; no claim row, nothing in any other table.
    fn assert_only_the_release(
        d: &std::collections::BTreeMap<String, super::TableDiff>,
        id: &str,
        with_override: bool,
        with_row: bool,
    ) {
        let allowed: &[&str] = &["action_log", "objects", "quarantine_items"];
        for t in d.keys() {
            assert!(
                allowed.contains(&t.as_str()),
                "table {t} was written: {d:#?}"
            );
        }
        let log = &d["action_log"];
        assert!(log.removed.is_empty() && log.changed.is_empty(), "{log:#?}");
        let mut kinds: Vec<&str> = log
            .added
            .iter()
            .map(|r| r["action"].as_str().unwrap())
            .collect();
        kinds.sort_unstable();
        let want: &[&str] = if with_override {
            &["clean", "override"]
        } else {
            &["clean"]
        };
        assert_eq!(kinds, want, "{log:#?}");
        let clean = log.added.iter().find(|r| r["action"] == "clean").unwrap();
        let detail: serde_json::Value =
            serde_json::from_str(clean["detail"].as_str().unwrap()).unwrap();
        assert_eq!(detail["outcome"], "released", "{detail}");
        if let Some(objs) = d.get("objects") {
            assert!(
                objs.added.is_empty() && objs.removed.is_empty(),
                "{objs:#?}"
            );
            for (old, new) in &objs.changed {
                assert_eq!(new["id"], p05::num(id), "only the object itself: {objs:#?}");
                assert_eq!(old["status"], new["status"], "the prior status is back");
            }
        }
        match d.get("quarantine_items") {
            Some(q) if with_row => {
                assert_eq!(q.added.len(), 1, "{q:#?}");
                assert!(q.removed.is_empty() && q.changed.is_empty());
                assert_eq!(q.added[0]["state"], "abandoned", "{q:#?}");
            }
            None if !with_row => {}
            other => panic!("quarantine_items: {other:#?}"),
        }
    }

    /// Step 10b: a file added to the tree after the claim (the clean held
    /// at `after-claim`) refuses with `BROT509` and releases; the database
    /// keeps exactly the `override` action, the `abandoned` row and the
    /// release.
    #[test]
    #[ignore = "slow: two processes"]
    fn ts22_a_step_10b_refusal_keeps_the_override_the_row_and_the_release() {
        let lab = Lab::new("wr-10b");
        let target = support_target(&lab);
        let d = lab.dir("d");
        std::os::unix::fs::symlink(&target, d.join("out")).unwrap();
        let id = lab.register_path(&d, "directory");
        let before = export(&lab);
        let resume = lab.sb.dir.join("resume");
        let run = lab.spawn(
            &[
                "object",
                "clean",
                &id,
                "--force-agent",
                "--override",
                "BROT506:escaping-symlink",
                "--reason",
                "the link is harmless",
            ],
            &[
                ("BROT_TEST_CHECKPOINT", "after-claim:wait"),
                ("BROT_TEST_CHECKPOINT_RESUME", resume.to_str().unwrap()),
            ],
        );
        p05::wait_until(BOUND, "the claim", || lab.status(&id) == "cleaning");
        std::fs::write(d.join("late"), b"late").unwrap();
        std::fs::write(&resume, b"").unwrap();
        let o = run.wait(BOUND);
        o.assert_code(5, "BROT509");
        let dd = diff(&before, &export(&lab));
        assert_only_the_release(&dd, &id, true, true);
        assert!(d.join("late").is_file() && d.join("a").is_file());
    }

    fn support_target(lab: &Lab) -> PathBuf {
        let t = lab.sb.dir.join("elsewhere");
        std::fs::create_dir_all(&t).unwrap();
        t
    }

    /// An effect failure before its point of no return: `git worktree
    /// remove` exits non-zero and git still lists the worktree (a wrapper
    /// `git` refuses it): `BROT103`, released; only the release is
    /// written.
    #[test]
    #[ignore = "slow: real git"]
    fn ts22_an_effect_failure_writes_only_the_release() {
        let lab = Lab::new("wr-effect");
        let repo = super::support::repo::Repo::init("wr-effect-repo");
        repo.add_bare_remote("origin");
        repo.push("origin", "main");
        let wt = repo.add_worktree("wt", "topic");
        super::support::repo::git(&wt, &["push", "-q", "-u", "origin", "topic"]);
        let id = lab.register_path(&wt, "worktree");
        let bin = super::support::temp_dir("wr-effect-bin");
        let script = format!(
            "#!/bin/sh\ncase \" $* \" in\n  *' worktree remove '*) echo 'fatal: refused by the test' >&2; exit 1;;\nesac\nexec '{}' \"$@\"\n",
            p05::real_git()
        );
        std::fs::write(bin.join("git"), script).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(bin.join("git"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let before = export(&lab);
        let path = p05::path_with(&bin);
        let o = lab.run_env(
            &["object", "clean", &id],
            &[("PATH", path.to_str().unwrap())],
        );
        o.assert_code(1, "BROT103");
        let dd = diff(&before, &export(&lab));
        // Default worktree `archive` mode writes a pending quarantine row and
        // abandons it cleanly when `git worktree remove` fails.
        assert_only_the_release(&dd, &id, false, true);
        assert_eq!(lab.status(&id), "active");
        assert!(wt.is_dir());
    }
}
