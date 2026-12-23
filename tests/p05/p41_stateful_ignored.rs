//! P41: an explicit `brot object clean` of a live worktree refuses with the
//! overridable `BROT506:stateful-file` when a gitignored stateful file
//! (`.env*`, `*.pem`, `*.db`, `*.sqlite*`, the `K301` names) would be deleted
//! with the worktree. Ordinary ignored files still go with the worktree
//! (owner decision D-B), and a stateful file written after the plan still
//! stops the clean at step 10b.
//!
//! Real git and the real binary; the worktree is registered and validated,
//! so the `P36` `B1` gate (which runs only for `brot sweep` and for
//! auto-qualified `needs_validation` objects) never sees it.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::p05_support as p05;
use crate::support;
use crate::support::repo::git;
use p05::Lab;

const KEY: &str = "BROT506:stateful-file";

/// A bare `origin`, a clone `x` whose `.gitignore` names `.env`, `local/`,
/// `dist/` and `node_modules/`, and a linked worktree `x-fix` on branch
/// `fix` with one commit pushed and merged into `main`. No ignored file
/// exists yet: each test writes its own.
struct Fixture {
    _root: support::TempDirGuard,
    x: PathBuf,
    wt: PathBuf,
}

fn fixture(label: &str) -> Fixture {
    let root = support::temp_dir(label);
    git(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
    git(&root, &["clone", "-q", "origin.git", "x"]);
    let x = root.join("x");
    std::fs::write(x.join(".gitignore"), ".env\nlocal/\ndist/\nnode_modules/\n").unwrap();
    std::fs::write(x.join("a.txt"), "a\n").unwrap();
    git(&x, &["add", "-A"]);
    git(&x, &["commit", "-q", "-m", "base"]);
    git(&x, &["push", "-q", "origin", "HEAD:main"]);
    let wt = root.join("x-fix");
    git(
        &x,
        &["worktree", "add", "-q", "-b", "fix", wt.to_str().unwrap()],
    );
    std::fs::write(wt.join("fix.txt"), "fix\n").unwrap();
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "fix"]);
    git(&wt, &["push", "-q", "-u", "origin", "fix"]);
    git(&x, &["merge", "-q", "--no-ff", "-m", "merge fix", "fix"]);
    git(&x, &["push", "-q", "origin", "main"]);
    Fixture { _root: root, x, wt }
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// The plan's refusal with `key`, from a `--dry-run -o json` object.
fn refusal<'a>(object: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    object["plan"]["refusals"]
        .as_array()?
        .iter()
        .find(|r| r["key"] == key)
}

fn evidence(r: &serde_json::Value) -> Vec<String> {
    r["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e.as_str().unwrap().to_owned())
        .collect()
}

/// P41-TS01: a validated worktree holding a gitignored `.env` plans the
/// overridable `BROT506:stateful-file` refusal (soft-risk, evidence `.env`);
/// the clean refuses with exit 5 and leaves the worktree and `.env` alone.
#[test]
fn p41_ts01_an_ignored_env_refuses_and_stays_on_disk() {
    let f = fixture("p41-ts01");
    let lab = Lab::new("p41-ts01");
    write(&f.wt.join(".env"), "SECRET=1\n");
    let id = lab.register_path(&f.wt, "worktree");

    let dry = lab.run(&["object", "clean", &id, "--dry-run", "-o", "json"]);
    assert_eq!(dry.code, Some(5), "{}", dry.text());
    let v = dry.json();
    let o = &v["clean"]["objects"][0];
    let r = refusal(o, KEY).unwrap_or_else(|| panic!("no {KEY} refusal: {o}"));
    assert_eq!(r["cleared"], false, "{r}");
    assert_eq!(r["risk_class"], "soft-risk", "{r}");
    assert_eq!(evidence(r), [".env"], "{r}");
    assert_eq!(o["risk_class"], "soft-risk", "{o}");

    let out = lab.run(&["object", "clean", &id]);
    out.assert_code(5, KEY);
    assert!(f.wt.join(".env").is_file(), "the .env is still on disk");
    assert!(
        f.wt.join("fix.txt").is_file(),
        "the worktree is still there"
    );
    assert_eq!(lab.status(&id), "active");
}

/// P41-TS02: a stateful file inside an ignored directory that is not on
/// `[sweep] ignored-allowlist` (git reports only `local/`) is found too, and
/// the evidence lists every stateful path, not only the first.
#[test]
fn p41_ts02_a_stateful_file_inside_an_unlisted_ignored_directory_refuses() {
    let f = fixture("p41-ts02");
    let lab = Lab::new("p41-ts02");
    write(&f.wt.join(".env"), "SECRET=1\n");
    write(&f.wt.join("local/.env.production"), "SECRET=2\n");
    write(
        &f.wt.join("local/certs/server.pem"),
        "-----BEGIN PRIVATE KEY-----\n",
    );
    write(&f.wt.join("local/notes.txt"), "not stateful\n");
    let id = lab.register_path(&f.wt, "worktree");

    let dry = lab.run(&["object", "clean", &id, "--dry-run", "-o", "json"]);
    assert_eq!(dry.code, Some(5), "{}", dry.text());
    let v = dry.json();
    let o = &v["clean"]["objects"][0];
    let r = refusal(o, KEY).unwrap_or_else(|| panic!("no {KEY} refusal: {o}"));
    assert_eq!(
        evidence(r),
        [".env", "local/.env.production", "local/certs/server.pem"],
        "{r}"
    );
    assert!(f.wt.join("local/.env.production").is_file());
}

/// P41-TS03: the key is a real override key: `--force-agent --override
/// BROT506:stateful-file --reason ...` clears it and the clean removes the
/// worktree, recording the override.
#[test]
fn p41_ts03_the_stateful_file_key_overrides() {
    let f = fixture("p41-ts03");
    let lab = Lab::new("p41-ts03");
    write(&f.wt.join(".env"), "SECRET=1\n");
    let id = lab.register_path(&f.wt, "worktree");

    let out = lab.run(&[
        "object",
        "clean",
        &id,
        "--force-agent",
        "--override",
        KEY,
        "--reason",
        "the owner asked to delete this worktree's .env",
        "-o",
        "json",
    ]);
    assert_eq!(out.code, Some(0), "{}", out.text());
    let v = out.json();
    let o = &v["clean"]["objects"][0];
    assert_eq!(o["outcome"], "quarantined", "{o}");
    assert_eq!(refusal(o, KEY).unwrap()["cleared"], true, "{o}");
    assert!(!f.wt.exists(), "the worktree is removed");
    assert_eq!(lab.status(&id), "quarantined");
    let _ = &f.x;
}

/// P41-TS04: owner decision D-B still holds for ordinary ignored files:
/// unlisted (`dist/`) and allow-listed (`node_modules/`) ignored files raise
/// no refusal and are deleted with the worktree.
#[test]
fn p41_ts04_ordinary_ignored_files_still_go_with_the_worktree() {
    let f = fixture("p41-ts04");
    let lab = Lab::new("p41-ts04");
    write(&f.wt.join("dist/out.js"), "built\n");
    write(&f.wt.join("node_modules/pkg/index.js"), "dep\n");
    let id = lab.register_path(&f.wt, "worktree");

    let dry = lab.run(&["object", "clean", &id, "--dry-run", "-o", "json"]);
    assert_eq!(dry.code, Some(0), "{}", dry.text());
    let v = dry.json();
    let o = &v["clean"]["objects"][0];
    assert!(refusal(o, KEY).is_none(), "{o}");
    assert_eq!(o["risk_class"], "low", "{o}");

    let out = lab.run(&["object", "clean", &id, "-o", "json"]);
    assert_eq!(out.code, Some(0), "{}", out.text());
    assert!(
        !f.wt.exists(),
        "the worktree and its ignored files are deleted"
    );
}

/// P41-TS05: a stateful file written after the plan was approved (between
/// the claim and the removal) stops the clean at step 10b with `BROT509`;
/// the file stays on disk and the object goes back to `active`.
#[test]
fn p41_ts05_a_stateful_file_written_after_the_plan_stops_the_clean() {
    let f = fixture("p41-ts05");
    let lab = Lab::new("p41-ts05");
    let id = lab.register_path(&f.wt, "worktree");
    let resume = lab.sb.dir.join("resume-ts05");
    let run = lab.spawn(
        &["object", "clean", &id],
        &[
            ("BROT_TEST_CHECKPOINT", "after-claim:wait"),
            ("BROT_TEST_CHECKPOINT_RESUME", resume.to_str().unwrap()),
        ],
    );
    p05::wait_until(
        Duration::from_secs(30),
        "the after-claim checkpoint",
        || lab.status(&id) == "cleaning" && lab.lock_held(&id),
    );
    write(&f.wt.join(".env"), "SECRET=late\n");
    std::fs::write(&resume, b"").unwrap();
    let out = run.wait(Duration::from_secs(30));
    assert_ne!(out.code, Some(0), "{}", out.text());
    assert!(out.text().contains("BROT509"), "{}", out.text());
    assert!(
        f.wt.join(".env").is_file(),
        "the late .env is still on disk"
    );
    assert_eq!(lab.status(&id), "active");
}
