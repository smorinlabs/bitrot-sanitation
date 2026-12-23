//! P28-TS03 & P28-TS04 end-to-end tests:
//! - Worktree defaults to `archive` mode, records `backup_refs`, lists in
//!   `brot quarantine list` (table + JSON), restores cleanly (marking
//!   `backup_refs` `restored` and removing the Git ref), and purges archive
//!   bundle + linked `refs/brot/backup/…` ref(s) together.
//! - Explicit `--mode backup-ref` on a worktree and stale-entry fallback
//!   record standalone `backup_refs` rows, list in `quarantine list`, restore,
//!   and purge cleanly.
//! - Local-branch `backup-ref` cleans record `backup_refs`, appear in
//!   `quarantine list`, restore cleanly, and purge past retention / by `<id>`
//!   while handling missing/moved repos, already-absent refs, and SHA
//!   mismatches gracefully without aborting the rest of the purge.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::p05_support as p05;
use crate::support;

use std::path::{Path, PathBuf};

use p05::Lab;
use support::repo::git;

struct GitFixture {
    _root: support::TempDirGuard,
    repo: PathBuf,
}

fn init_repo(label: &str) -> GitFixture {
    const PLACEHOLDER: &str = "__BROT_P28_ORIGIN__";
    let template = support::acquire_template_dir("p28-backup-repo-v1", |staging| {
        git(
            staging,
            &["init", "-q", "--bare", "-b", "main", "origin.git"],
        );
        git(staging, &["clone", "-q", "origin.git", "repo"]);
        let repo = staging.join("repo");
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        git(&repo, &["push", "-q", "origin", "HEAD:main"]);
        git(&repo, &["remote", "set-url", "origin", PLACEHOLDER]);
    });
    let root = support::temp_dir(label);
    let origin = root.join("origin.git");
    let repo = root.join("repo");
    support::copy_dir_all(&template.join("origin.git"), &origin);
    support::copy_dir_all(&template.join("repo"), &repo);
    support::retarget_git_config_placeholder(
        &repo.join(".git/config"),
        PLACEHOLDER,
        origin.to_str().unwrap(),
    );
    GitFixture { _root: root, repo }
}

fn ref_exists(repo: &Path, full_ref: &str) -> bool {
    support::repo::git_cmd(repo)
        .args(["show-ref", "--verify", "--quiet", full_ref])
        .status()
        .unwrap()
        .success()
}

/// P28-TS04: Local-branch `backup-ref` lifecycle — record, list (table + JSON),
/// restore (marks restored + cleans Git ref), re-clean, and purge by retention
/// and explicit `<id>`.
#[test]
fn p28_ts04_local_branch_backup_ref_list_restore_and_purge() {
    let f = init_repo("p28-ts04-br");
    let lab = Lab::new("p28-ts04-lab");
    let repo_s = f.repo.to_str().unwrap();

    git(&f.repo, &["branch", "feat-a", "main"]);
    git(&f.repo, &["branch", "feat-b", "main"]);
    let sha_a = git(&f.repo, &["rev-parse", "refs/heads/feat-a"]);
    let sha_b = git(&f.repo, &["rev-parse", "refs/heads/feat-b"]);

    let id_a = lab.register("feat-a", "branch", &["--repo", repo_s]);
    let id_b = lab.register("feat-b", "branch", &["--repo", repo_s]);
    let n_a = p05::num(&id_a);
    let n_b = p05::num(&id_b);
    let bref_a = format!("refs/brot/backup/{n_a}/1");
    let bref_b = format!("refs/brot/backup/{n_b}/1");

    // Clean both branches (default mode: `backup-ref`).
    lab.ok(&["object", "clean", &id_a, "-o", "json"]);
    lab.ok(&["object", "clean", &id_b, "-o", "json"]);
    assert!(!ref_exists(&f.repo, "refs/heads/feat-a"));
    assert!(ref_exists(&f.repo, &bref_a));
    assert!(ref_exists(&f.repo, &bref_b));

    // `quarantine list` JSON preserves `held` array and adds `backup_refs`.
    let list_json = lab.ok(&["quarantine", "list", "-o", "json"]).json();
    assert!(
        list_json["held"].as_array().unwrap().is_empty(),
        "{list_json}"
    );
    let brefs = list_json["backup_refs"].as_array().unwrap();
    assert_eq!(brefs.len(), 2, "{list_json}");
    assert_eq!(brefs[0]["object"], id_a);
    assert_eq!(brefs[0]["ref_name"], bref_a);
    assert_eq!(brefs[0]["sha"], sha_a);
    assert_eq!(
        brefs[0]["restore_command"],
        format!("brot object restore {id_a}")
    );
    assert!(brefs[0]["age"].as_str().is_some_and(|s| !s.is_empty()));

    // Table output surfaces object ID, repo, ref name, SHA, age, and restore command.
    let list_table = lab.ok(&["quarantine", "list"]);
    for needle in [
        id_a.as_str(),
        bref_a.as_str(),
        sha_a.as_str(),
        &format!("brot object restore {id_a}"),
    ] {
        assert!(
            list_table.stdout.contains(needle),
            "missing {needle:?} in:\n{}",
            list_table.stdout
        );
    }

    // Restoring `feat-a` recreates the branch, marks its `backup_refs` row
    // `restored`, removes it from `quarantine list`, and cleans up the Git ref.
    lab.ok(&["object", "restore", &id_a, "-o", "json"]);
    assert!(ref_exists(&f.repo, "refs/heads/feat-a"));
    assert_eq!(git(&f.repo, &["rev-parse", "refs/heads/feat-a"]), sha_a);
    assert!(
        !ref_exists(&f.repo, &bref_a),
        "restoring should remove the consumed backup ref from Git"
    );
    let state_a: String = lab.one("SELECT state FROM backup_refs WHERE object_id = ?1", [n_a]);
    assert_eq!(state_a, "restored");

    // Only `feat-b` remains in `quarantine list`.
    let list_after_restore = lab.ok(&["quarantine", "list", "-o", "json"]).json();
    assert_eq!(
        list_after_restore["backup_refs"].as_array().unwrap().len(),
        1,
        "{list_after_restore}"
    );
    assert_eq!(list_after_restore["backup_refs"][0]["object"], id_b);

    // Dry-run purge reports `feat-b`'s backup ref without deleting it.
    let dry = lab
        .ok(&[
            "quarantine",
            "purge",
            "--dry-run",
            "--older-than",
            "0s",
            "-o",
            "json",
        ])
        .json();
    assert_eq!(dry["purge"]["dry_run"], true);
    assert_eq!(
        dry["purge"]["purged_backup_refs"].as_array().unwrap().len(),
        1,
        "{dry}"
    );
    assert_eq!(dry["purge"]["purged_backup_refs"][0]["ref_name"], bref_b);
    assert!(ref_exists(&f.repo, &bref_b), "dry-run must not delete ref");

    // Purge with default 14d window keeps fresh backup ref.
    let fresh_purge = lab
        .ok(&["quarantine", "purge", "--yes", "-o", "json"])
        .json();
    assert!(
        fresh_purge["purge"]["purged_backup_refs"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{fresh_purge}"
    );
    assert!(ref_exists(&f.repo, &bref_b));

    // Explicit `quarantine purge <id>` deletes `refs/brot/backup/…` immediately.
    let purged = lab
        .ok(&["quarantine", "purge", "--yes", &id_b, "-o", "json"])
        .json();
    assert_eq!(
        purged["purge"]["purged_backup_refs"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{purged}"
    );
    assert_eq!(purged["purge"]["purged_backup_refs"][0]["sha"], sha_b);
    assert!(!ref_exists(&f.repo, &bref_b), "backup ref must be deleted");
    let state_b: String = lab.one("SELECT state FROM backup_refs WHERE object_id = ?1", [n_b]);
    assert_eq!(state_b, "purged");

    // Once purged, `object restore` and second `quarantine purge <id>` refuse `BROT301`.
    lab.run(&["object", "restore", &id_b, "-o", "json"])
        .assert_code(3, "BROT301");
    lab.run(&["quarantine", "purge", "--yes", &id_b, "-o", "json"])
        .assert_code(3, "BROT301");
}

/// P28-TS04: Graceful purge handling for missing/moved repo, already-deleted
/// ref, and SHA mismatch — never aborts purging other eligible backup refs.
#[test]
fn p28_ts04_backup_ref_purge_handles_missing_repo_absent_ref_and_sha_mismatch() {
    let f_gone = init_repo("p28-ts04-gone");
    let f_live = init_repo("p28-ts04-live");
    let lab = Lab::new("p28-ts04-edge");

    // 1. Branch in a repo that will be deleted before purge.
    git(&f_gone.repo, &["branch", "b-gone", "main"]);
    let id_gone = lab.register(
        "b-gone",
        "branch",
        &["--repo", f_gone.repo.to_str().unwrap()],
    );
    lab.ok(&["object", "clean", &id_gone]);
    std::fs::remove_dir_all(&f_gone.repo).unwrap();

    // 2. Branch whose backup ref is manually deleted before purge.
    git(&f_live.repo, &["branch", "b-absent", "main"]);
    let id_absent = lab.register(
        "b-absent",
        "branch",
        &["--repo", f_live.repo.to_str().unwrap()],
    );
    lab.ok(&["object", "clean", &id_absent]);
    let bref_absent = format!("refs/brot/backup/{}/1", p05::num(&id_absent));
    git(&f_live.repo, &["update-ref", "-d", &bref_absent]);

    // 3. Branch whose backup ref is repointed to a different commit (SHA mismatch -> skip).
    git(&f_live.repo, &["branch", "b-mismatch", "main"]);
    let id_mismatch = lab.register(
        "b-mismatch",
        "branch",
        &["--repo", f_live.repo.to_str().unwrap()],
    );
    lab.ok(&["object", "clean", &id_mismatch]);
    let bref_mismatch = format!("refs/brot/backup/{}/1", p05::num(&id_mismatch));
    std::fs::write(f_live.repo.join("other.txt"), "other\n").unwrap();
    git(&f_live.repo, &["add", "other.txt"]);
    git(&f_live.repo, &["commit", "-q", "-m", "other"]);
    let other_sha = git(&f_live.repo, &["rev-parse", "HEAD"]);
    git(&f_live.repo, &["update-ref", &bref_mismatch, &other_sha]);

    // 4. Normal branch whose backup ref still matches and should be deleted.
    git(&f_live.repo, &["branch", "b-ok", "main"]);
    let id_ok = lab.register("b-ok", "branch", &["--repo", f_live.repo.to_str().unwrap()]);
    lab.ok(&["object", "clean", &id_ok]);
    let bref_ok = format!("refs/brot/backup/{}/1", p05::num(&id_ok));

    // Purge by age: must purge `gone`, `absent`, and `ok`, while skipping
    // `mismatch` with BROT509 (exit 1 for partial failure) and leaving the
    // repointed ref untouched.
    let out = lab.run(&[
        "quarantine",
        "purge",
        "--yes",
        "--older-than",
        "0s",
        "-o",
        "json",
    ]);
    assert_eq!(out.code, Some(1), "{}", out.text());
    let v = out.json();
    let purged_refs = v["purge"]["purged_backup_refs"].as_array().unwrap();
    assert_eq!(purged_refs.len(), 3, "{v}");
    assert!(
        purged_refs
            .iter()
            .any(|r| r["object"] == id_gone && r["note"].is_string())
    );
    assert!(
        purged_refs
            .iter()
            .any(|r| r["object"] == id_absent && r["note"].is_string())
    );
    assert!(
        purged_refs
            .iter()
            .any(|r| r["object"] == id_ok && r["note"].is_null())
    );

    let skipped = v["purge"]["skipped"].as_array().unwrap();
    assert_eq!(skipped.len(), 1, "{v}");
    assert_eq!(skipped[0][0], id_mismatch);
    assert_eq!(skipped[0][1], "BROT509");

    assert!(!ref_exists(&f_live.repo, &bref_ok));
    assert!(
        ref_exists(&f_live.repo, &bref_mismatch),
        "repointed backup ref must not be deleted"
    );
    let mismatch_state: String = lab.one(
        "SELECT state FROM backup_refs WHERE object_id = ?1",
        [p05::num(&id_mismatch)],
    );
    assert_eq!(mismatch_state, "held");
}

mod slow {
    use super::*;

    /// P28-TS03: Worktree clean WITHOUT `--mode` defaults to `archive`, creates
    /// central archive + `backup_refs` rows (including private refs), appears in
    /// `quarantine list`, restores cleanly, re-cleans cleanly, and purges both
    /// archive bundle and `refs/brot/backup/…` together.
    #[test]
    #[ignore = "slow: real git worktree default archive and backup-ref lifecycle"]
    fn p28_ts03_worktree_default_archive_restore_and_unified_purge() {
        let f = init_repo("p28-ts03-wt");
        let lab = Lab::new("p28-ts03-lab");
        let wt = f.repo.parent().unwrap().join("repo-wt-default");
        git(
            &f.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat-default",
                wt.to_str().unwrap(),
            ],
        );
        std::fs::write(wt.join("work.txt"), "hello\n").unwrap();
        git(&wt, &["add", "work.txt"]);
        git(&wt, &["commit", "-q", "-m", "work"]);
        git(&wt, &["push", "-q", "-u", "origin", "feat-default"]);
        git(
            &f.repo,
            &[
                "merge",
                "-q",
                "--no-ff",
                "-m",
                "merge feat-default",
                "feat-default",
            ],
        );
        git(&f.repo, &["push", "-q", "origin", "main"]);
        let head = git(&wt, &["rev-parse", "HEAD"]);
        // Also attach a private worktree ref to verify `.private/...` tracking.
        git(&wt, &["update-ref", "refs/worktree/saved", &head]);

        let id = lab.register_path(&wt, "worktree");
        let n = p05::num(&id);
        let bref = format!("refs/brot/backup/{n}/1");
        let bref_priv = format!("refs/brot/backup/{n}/1.private/worktree/saved");

        // Dry-run WITHOUT `--mode` selects `archive` by default.
        let dry = lab
            .ok(&["object", "clean", &id, "--dry-run", "-o", "json"])
            .json();
        assert_eq!(
            dry["clean"]["objects"][0]["plan"]["mode"], "archive",
            "{dry}"
        );
        assert_eq!(
            dry["clean"]["objects"][0]["plan"]["restore_command"],
            format!("brot object restore {id}"),
            "{dry}"
        );

        // Real clean WITHOUT `--mode` archives into quarantine + records both backup refs.
        let cleaned = lab.ok(&["object", "clean", &id, "-o", "json"]).json();
        assert_eq!(
            cleaned["clean"]["objects"][0]["outcome"], "quarantined",
            "{cleaned}"
        );
        assert_eq!(lab.status(&id), "quarantined");
        assert!(!wt.exists());
        assert!(ref_exists(&f.repo, &bref));
        assert!(ref_exists(&f.repo, &bref_priv));
        let qpath = PathBuf::from(lab.q(&id, "quarantine_path").unwrap());
        assert!(qpath.join("manifest.json").is_file());

        // `quarantine list` shows both the held archive and both linked backup refs.
        let listed = lab.ok(&["quarantine", "list", "-o", "json"]).json();
        assert_eq!(listed["held"].as_array().unwrap().len(), 1, "{listed}");
        assert_eq!(
            listed["backup_refs"].as_array().unwrap().len(),
            2,
            "{listed}"
        );
        assert!(
            listed["backup_refs"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r["quarantine_item"].is_number()),
            "{listed}"
        );

        // Restore once: worktree + private ref are back, backup refs marked `restored` and deleted from Git.
        lab.ok(&["object", "restore", &id, "-o", "json"]);
        assert!(wt.is_dir());
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(&wt, &["rev-parse", "refs/worktree/saved"]), head);
        assert!(!ref_exists(&f.repo, &bref));
        assert!(!ref_exists(&f.repo, &bref_priv));
        let listed_empty = lab.ok(&["quarantine", "list", "-o", "json"]).json();
        assert!(listed_empty["held"].as_array().unwrap().is_empty());
        assert!(listed_empty["backup_refs"].as_array().unwrap().is_empty());

        // Clean again, then purge with `--older-than 0s`: both archive bundle and refs removed together.
        lab.ok(&["object", "clean", &id, "-o", "json"]);
        let qpath2 = PathBuf::from(lab.q(&id, "quarantine_path").unwrap());
        assert!(qpath2.join("manifest.json").is_file());
        let listed2 = lab.ok(&["quarantine", "list", "-o", "json"]).json();
        let ref_names: Vec<String> = listed2["backup_refs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["ref_name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(ref_names.len(), 2, "{listed2}");
        for r in &ref_names {
            assert!(ref_exists(&f.repo, r), "{r} must exist before purge");
        }

        let purged = lab
            .ok(&[
                "quarantine",
                "purge",
                "--yes",
                "--older-than",
                "0s",
                "-o",
                "json",
            ])
            .json();
        assert_eq!(
            purged["purge"]["purged"].as_array().unwrap().len(),
            1,
            "{purged}"
        );
        assert_eq!(
            purged["purge"]["purged_backup_refs"]
                .as_array()
                .unwrap()
                .len(),
            2,
            "{purged}"
        );
        assert!(!qpath2.exists(), "archive bundle must be removed");
        for r in &ref_names {
            assert!(
                !ref_exists(&f.repo, r),
                "{r} must be removed with archive purge"
            );
        }
        assert_eq!(lab.status(&id), "cleaned");
    }

    /// P28-TS01 / P28-TS04: Explicit `--mode backup-ref` on a live worktree
    /// skips the archive bundle, records a standalone `backup_refs` row, and
    /// restores/purges cleanly; a stale worktree entry falls back cleanly from
    /// default `archive` to `backup-ref`.
    #[test]
    #[ignore = "slow: real git worktree backup-ref mode and stale fallback"]
    fn p28_worktree_backup_ref_mode_and_stale_entry_fallback() {
        let f = init_repo("p28-wt-bref");
        let lab = Lab::new("p28-wt-bref-lab");

        // 1. Live worktree with `--mode backup-ref`.
        let wt = f.repo.parent().unwrap().join("repo-wt-bref");
        git(
            &f.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat-bref",
                wt.to_str().unwrap(),
            ],
        );
        git(&wt, &["push", "-q", "-u", "origin", "feat-bref"]);
        let head = git(&wt, &["rev-parse", "HEAD"]);
        let id = lab.register_path(&wt, "worktree");
        let n = p05::num(&id);
        let bref = format!("refs/brot/backup/{n}/1");

        let cleaned = lab
            .ok(&["object", "clean", &id, "--mode", "backup-ref", "-o", "json"])
            .json();
        assert_eq!(
            cleaned["clean"]["objects"][0]["outcome"], "cleaned",
            "{cleaned}"
        );
        assert_eq!(
            cleaned["clean"]["objects"][0]["plan"]["mode"], "backup-ref",
            "{cleaned}"
        );
        assert!(lab.qrow(&id).is_none(), "backup-ref creates no archive row");
        assert!(ref_exists(&f.repo, &bref));

        let listed = lab.ok(&["quarantine", "list", "-o", "json"]).json();
        assert!(listed["held"].as_array().unwrap().is_empty());
        assert_eq!(listed["backup_refs"].as_array().unwrap().len(), 1);
        assert!(listed["backup_refs"][0]["quarantine_item"].is_null());

        // Restoring a `backup-ref` worktree recreates it at the backed-up commit.
        lab.ok(&["object", "restore", &id, "-o", "json"]);
        assert!(wt.is_dir());
        assert_eq!(git(&wt, &["rev-parse", "HEAD"]), head);
        assert!(!ref_exists(&f.repo, &bref));

        // 2. Stale worktree entry: directory removed by hand; default clean
        //    (without `--mode`) falls back cleanly to `backup-ref` instead of failing.
        let wt_stale = f.repo.parent().unwrap().join("repo-wt-stale");
        git(
            &f.repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat-stale",
                wt_stale.to_str().unwrap(),
            ],
        );
        git(&wt_stale, &["push", "-q", "-u", "origin", "feat-stale"]);
        let stale_id = lab.register_path(&wt_stale, "worktree");
        std::fs::remove_dir_all(&wt_stale).unwrap();
        // Refresh stored status from `active` -> `gone` so stale-entry planning runs.
        lab.ok(&["doctor", "--fix"]);

        // Explicit `--mode archive` on a stale entry refuses with BROT503.
        lab.run(&[
            "object", "clean", &stale_id, "--mode", "archive", "-o", "json",
        ])
        .assert_code(5, "BROT503");

        // Default clean (no `--mode`) falls back cleanly to `backup-ref`.
        let stale_clean = lab.ok(&["object", "clean", &stale_id, "-o", "json"]).json();
        assert_eq!(
            stale_clean["clean"]["objects"][0]["outcome"], "cleaned",
            "{stale_clean}"
        );
        assert_eq!(
            stale_clean["clean"]["objects"][0]["plan"]["mode"], "backup-ref",
            "{stale_clean}"
        );
        assert_eq!(lab.status(&stale_id), "cleaned");
        let stale_bref = format!("refs/brot/backup/{}/1", p05::num(&stale_id));
        assert!(ref_exists(&f.repo, &stale_bref));

        // Purge cleans up the stale worktree's backup ref too.
        lab.ok(&["quarantine", "purge", "--yes", &stale_id, "-o", "json"]);
        assert!(!ref_exists(&f.repo, &stale_bref));
    }
}
