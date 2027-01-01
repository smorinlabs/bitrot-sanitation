//! Real worktree-use probes need the Linux integration job's private PID
//! namespace. An unrelated same-UID runner process can deny procfs access.
//! Production must still refuse when use cannot be determined.
#![allow(clippy::unwrap_used, reason = "test setup and assertions")]
use crate::p05_support::Lab;
use crate::support::repo::{Repo, git};
use serde_json::{Value, json};
use std::path::Path;

fn preview(lab: &Lab, id: &str) -> Value {
    lab.ok(&[
        "object",
        "clean",
        id,
        "--preserve-local",
        "--dry-run",
        "-o",
        "json",
    ])
    .json()["clean"]
        .clone()
}
fn apply(lab: &Lab, id: &str, p: &Value) -> Value {
    lab.ok(&[
        "object",
        "clean",
        id,
        "--preserve-local",
        "--yes",
        "--expect-plan",
        p["plan_fingerprint"].as_str().unwrap(),
        "-o",
        "json",
    ])
    .json()["clean"]
        .clone()
}
fn branch(lab: &Lab, repo: &Repo) -> String {
    lab.register("topic", "branch", &["--repo", repo.path.to_str().unwrap()])
}

#[test]
fn protect_unpublished_and_restore_both_originals() {
    let lab = Lab::new("park");
    let repo = Repo::init("park-repo");
    let wt = repo.add_worktree("linked", "topic");
    std::fs::write(wt.join("a"), "draft").unwrap();
    git(&wt, &["add", "a"]);
    git(&wt, &["commit", "-qm", "draft"]);
    let tip = git(&wt, &["rev-parse", "HEAD"]);
    let w = lab.register_path(&wt, "worktree");
    let b = branch(&lab, &repo);
    let blocked = lab.run(&["object", "clean", &b, "--preserve-local", "--dry-run"]);
    blocked.assert_code(5, "checked-out");
    let p = preview(&lab, &w);
    assert_eq!(
        p["objects"][0]["preservation"]["retention"], "protected",
        "{p}"
    );
    let file = Path::new(p["objects"][0]["preservation"]["bundle"].as_str().unwrap());
    assert!(!file.exists());
    let done = apply(&lab, &w, &p);
    assert_eq!(done["objects"][0]["preservation"]["verified"], true);
    assert!(file.is_file());
    assert!(!wt.exists());
    assert_eq!(repo.git(&["rev-parse", "topic"]), tip);
    let q = preview(&lab, &b);
    assert_eq!(q["objects"][0]["preservation"]["retention"], "protected");
    apply(&lab, &b, &q);
    let new = Repo::init("empty-recovery");
    new.git(&["fetch", file.to_str().unwrap(), "HEAD"]);
    assert_eq!(new.git(&["rev-parse", "FETCH_HEAD"]), tip);
    let list = lab.ok(&["quarantine", "list", "-o", "json"]).json();
    assert_eq!(list["backup_refs"].as_array().unwrap().len(), 2);
    for r in list["backup_refs"].as_array().unwrap() {
        assert!(r["protected_bundle"].is_string());
    }
    let config = lab.sb.dir.join("config/brot/brot_config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(config, "[delete]\nquarantine-max-size = \"1B\"\n").unwrap();
    lab.db()
        .execute("UPDATE quarantine_items SET size_bytes=4096", [])
        .unwrap();
    let eviction = lab
        .ok(&["quarantine", "purge", "--dry-run", "-o", "json"])
        .json();
    assert_eq!(eviction["purge"]["purged"], json!([]));
    lab.db().execute_batch("UPDATE quarantine_items SET moved_at='2001-01-01T00:00:00.000Z'; UPDATE backup_refs SET created_at='2001-01-01T00:00:00.000Z';").unwrap();
    lab.run(&["quarantine", "purge", "--yes", &w])
        .assert_code(4, "BROT402");
    let purge = lab
        .ok(&[
            "quarantine",
            "purge",
            "--older-than",
            "1s",
            "--dry-run",
            "-o",
            "json",
        ])
        .json();
    assert_eq!(purge["purge"]["purged_backup_refs"], json!([]));
    assert_eq!(purge["purge"]["purged"], json!([]));
    lab.ok(&["object", "restore", &b]);
    lab.ok(&["object", "restore", &w]);
    assert_eq!(git(&wt, &["rev-parse", "HEAD"]), tip);
    assert_eq!(std::fs::read_to_string(wt.join("a")).unwrap(), "draft");
}
