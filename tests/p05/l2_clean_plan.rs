//! L2-CLEAN-PLAN real-binary end-to-end integration tests:
//! 1. Shared canonical `plan_fingerprint` determinism & drift detection (`BROT509`)
//!    and empty `--expect-plan` validation (`BROT201`) across `object clean` and `sweep`.
//! 2. `Q3.B` confirmation enforcement across all 5 `[clean] policy` levels (`Q4.A`),
//!    `--on-behalf-of user` audit hint demotion (never weakens policy), and
//!    `action_log.detail` recording `plan_fingerprint` + `caller` + optional `on_behalf_of`.
//! 3. `brot sweep` Pass 3 newly-unblocked branch deferral under `--expect-plan` +
//!    empty-ready-set `BROT509` drift refusal.
//! 4. Unified single-target & multi-target `object clean --dry-run` reporting all
//!    `pre_gate_refusals` and structured `B1` `.env`/ignored-loss JSON (`ignored_loss`).
//! 5. Dedicated `already-gone` convergence (Entry Path A & Entry Path B) and all
//!    exclusions (abandoned, cloud `--check-command`, stale listed worktree, reappeared).
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::Value;

use crate::p05_support as p05;
use crate::support;
use crate::support::repo::git;
use p05::Lab;

fn write_config(lab: &Lab, toml: &str) {
    let p = lab.sb.dir.join("config/brot/brot_config.toml");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, toml).unwrap();
}

fn write_file(path: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn action_details(lab: &Lab, id: &str, action: &str) -> Vec<Value> {
    let n: i64 = id.trim_start_matches("obj_").parse().unwrap();
    let conn = Connection::open(&lab.sb.db).unwrap();
    let mut stmt = conn
        .prepare("SELECT detail FROM action_log WHERE object_id = ?1 AND action = ?2 ORDER BY id")
        .unwrap();
    stmt.query_map(rusqlite::params![n, action], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|s| serde_json::from_str(&s.unwrap()).unwrap())
        .collect()
}

fn ledger_state(lab: &Lab, id: &str) -> String {
    let n: i64 = id.trim_start_matches("obj_").parse().unwrap();
    Connection::open(&lab.sb.db)
        .unwrap()
        .query_row("SELECT ledger_state FROM objects WHERE id = ?1", [n], |r| {
            r.get(0)
        })
        .unwrap()
}

fn git_branch_exists(repo: &Path, branch: &str) -> bool {
    let out = git(repo, &["branch", "--list", branch]);
    !out.trim().is_empty()
}

/// Bare origin + clone `x` + merged worktree `x-feat` on branch `feat`.
struct GitFixture {
    _root: support::TempDirGuard,
    x: PathBuf,
    wt: PathBuf,
}

fn git_fixture(label: &str, branch: &str) -> GitFixture {
    let root = support::temp_dir(label);
    git(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
    git(&root, &["clone", "-q", "origin.git", "x"]);
    let x = root.join("x");
    write_file(
        &x.join(".gitignore"),
        b".env\nsecret.log\nnode_modules/\nlocal/\n",
    );
    write_file(&x.join("base.txt"), b"base\n");
    git(&x, &["add", "-A"]);
    git(&x, &["commit", "-q", "-m", "base"]);
    git(&x, &["push", "-q", "origin", "HEAD:main"]);
    let wt = root.join("x-feat");
    git(
        &x,
        &["worktree", "add", "-q", "-b", branch, wt.to_str().unwrap()],
    );
    write_file(&wt.join("work.txt"), b"work\n");
    git(&wt, &["add", "-A"]);
    git(&wt, &["commit", "-q", "-m", "work"]);
    git(&wt, &["push", "-q", "-u", "origin", branch]);
    git(&x, &["merge", "-q", "--no-ff", "-m", "merge work", branch]);
    git(&x, &["push", "-q", "origin", "main"]);
    GitFixture { _root: root, x, wt }
}

/// L2-CLEAN-PLAN (object clean): canonical `plan_fingerprint` catches every
/// drift vector (in-place same-length byte edit, symlink target edit, dir
/// file add/remove, Git commit SHA change incl. `--mode hard` empty commit,
/// `.env`/ignored file change, `--mode` change, `--override` change, policy
/// change, target set change) with `BROT509` (exit 5) and zero mutation;
/// empty/whitespace `--expect-plan` fails with `BROT201` (exit 2).
#[test]
fn l2_object_clean_plan_fingerprint_drift_and_empty_flag() {
    let lab = Lab::new("l2-clean-fp");
    write_config(&lab, "[clean]\npolicy = \"confirm-batch\"\n");

    // 1. Standalone file: empty `--expect-plan` -> BROT201, in-place same-length edit -> BROT509.
    let f1 = lab.w.join("same-len.txt");
    write_file(&f1, b"hello world\n");
    let id1 = lab.register_path(&f1, "file");
    let f2 = lab.w.join("other.txt");
    write_file(&f2, b"second\n");
    let id2 = lab.register_path(&f2, "file");

    let empty = lab.run(&["object", "clean", &id1, "--expect-plan", "", "--yes"]);
    empty.assert_code(2, "BROT201");
    let ws = lab.run(&["object", "clean", &id1, "--expect-plan", "   ", "--yes"]);
    ws.assert_code(2, "BROT201");

    let dry1 = lab.ok(&["object", "clean", &id1, "--dry-run", "-o", "json"]);
    let fp1 = dry1.json()["clean"]["plan_fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(fp1.starts_with("sha256:") && fp1.len() == 71, "{fp1}");

    // Same 12-byte length, different contents -> FsAtPort::file_digest catches it!
    write_file(&f1, b"HELLO WORLD\n");
    let drift_content = lab.run(&["object", "clean", &id1, "--expect-plan", &fp1, "--yes"]);
    drift_content.assert_code(5, "BROT509");
    assert!(f1.is_file());
    assert_eq!(lab.status(&id1), "active");
    write_file(&f1, b"hello world\n");

    // `--mode` change -> BROT509.
    let drift_mode = lab.run(&[
        "object",
        "clean",
        &id1,
        "--mode",
        "hard",
        "--expect-plan",
        &fp1,
        "--yes",
    ]);
    drift_mode.assert_code(5, "BROT509");
    assert!(f1.is_file());

    // `--override` change -> BROT509.
    let drift_override = lab.run(&[
        "object",
        "clean",
        &id1,
        "--force-agent",
        "--override",
        "BROT504:no-check",
        "--reason",
        "test",
        "--expect-plan",
        &fp1,
        "--yes",
    ]);
    drift_override.assert_code(5, "BROT509");
    assert!(f1.is_file());

    // Target set change (`id1` vs `id1 id2`) -> BROT509.
    let drift_targets = lab.run(&[
        "object",
        "clean",
        &id1,
        &id2,
        "--expect-plan",
        &fp1,
        "--yes",
    ]);
    drift_targets.assert_code(5, "BROT509");
    assert!(f1.is_file() && f2.is_file());

    // Policy change -> BROT509.
    write_config(&lab, "[clean]\npolicy = \"auto-low-risk\"\n");
    let drift_policy = lab.run(&["object", "clean", &id1, "--expect-plan", &fp1, "--yes"]);
    drift_policy.assert_code(5, "BROT509");
    assert!(f1.is_file());
    write_config(&lab, "[clean]\npolicy = \"confirm-batch\"\n");

    // Matching plan cleans cleanly!
    lab.ok(&["object", "clean", &id1, "--expect-plan", &fp1, "--yes"]);
    assert!(!f1.exists());
    assert_eq!(lab.status(&id1), "quarantined");

    // 2. Directory: symlink target edit (same length!) and file add/remove -> BROT509.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let dir = lab.w.join("dir-fp");
        write_file(&dir.join("a.txt"), b"alpha\n");
        write_file(&dir.join("target_a"), b"t1\n");
        write_file(&dir.join("target_b"), b"t2\n");
        symlink("target_a", dir.join("link")).unwrap();
        let dir_id = lab.register_path(&dir, "directory");

        let dry_dir = lab.ok(&["object", "clean", &dir_id, "--dry-run", "-o", "json"]);
        let fp_dir = dry_dir.json()["clean"]["plan_fingerprint"]
            .as_str()
            .unwrap()
            .to_owned();

        // Re-point symlink to same-length target_b -> BROT509.
        std::fs::remove_file(dir.join("link")).unwrap();
        symlink("target_b", dir.join("link")).unwrap();
        let drift_sym = lab.run(&[
            "object",
            "clean",
            &dir_id,
            "--expect-plan",
            &fp_dir,
            "--yes",
        ]);
        drift_sym.assert_code(5, "BROT509");
        assert!(dir.is_dir());
        std::fs::remove_file(dir.join("link")).unwrap();
        symlink("target_a", dir.join("link")).unwrap();

        // Add new file inside directory -> BROT509.
        write_file(&dir.join("extra.txt"), b"x\n");
        let drift_add = lab.run(&[
            "object",
            "clean",
            &dir_id,
            "--expect-plan",
            &fp_dir,
            "--yes",
        ]);
        drift_add.assert_code(5, "BROT509");
        assert!(dir.is_dir());
        std::fs::remove_file(dir.join("extra.txt")).unwrap();

        // Remove file inside directory -> BROT509.
        std::fs::remove_file(dir.join("a.txt")).unwrap();
        let drift_rm = lab.run(&[
            "object",
            "clean",
            &dir_id,
            "--expect-plan",
            &fp_dir,
            "--yes",
        ]);
        drift_rm.assert_code(5, "BROT509");
        assert!(dir.is_dir());
    }

    // 3. Git branch `--mode hard` commit SHA drift (even an empty commit) & worktree `.env` drift.
    let gf = git_fixture("l2-git-drift", "feat/fp-branch");
    // Separate standalone branch (not checked out in worktree) for `--mode hard` test.
    git(&gf.x, &["switch", "-q", "-c", "feat/hard-sha"]);
    write_file(&gf.x.join("h.txt"), b"h\n");
    git(&gf.x, &["add", "-A"]);
    git(&gf.x, &["commit", "-q", "-m", "hard work"]);
    git(&gf.x, &["switch", "-q", "main"]);
    git(
        &gf.x,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge hard",
            "feat/hard-sha",
        ],
    );
    git(&gf.x, &["push", "-q", "origin", "main"]);

    let br_out = lab.ok(&[
        "object",
        "register",
        "feat/hard-sha",
        "--type",
        "branch",
        "--repo",
        gf.x.to_str().unwrap(),
        "-o",
        "json",
    ]);
    let br_id = br_out.json()["object"]["id"].as_str().unwrap().to_owned();
    lab.ok(&["object", "validate", &br_id]);

    let dry_br = lab.ok(&[
        "object",
        "clean",
        &br_id,
        "--mode",
        "hard",
        "--dry-run",
        "-o",
        "json",
    ]);
    let fp_br = dry_br.json()["clean"]["plan_fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();

    // Advance branch tip with an empty commit and merge so it stays merged -> SHA changed -> BROT509.
    git(&gf.x, &["switch", "-q", "feat/hard-sha"]);
    git(
        &gf.x,
        &["commit", "-q", "--allow-empty", "-m", "empty bump"],
    );
    git(&gf.x, &["switch", "-q", "main"]);
    git(
        &gf.x,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge bump",
            "feat/hard-sha",
        ],
    );
    let drift_sha = lab.run(&[
        "object",
        "clean",
        &br_id,
        "--mode",
        "hard",
        "--expect-plan",
        &fp_br,
        "--yes",
    ]);
    drift_sha.assert_code(5, "BROT509");
    assert!(git_branch_exists(&gf.x, "feat/hard-sha"));

    // Worktree with `.env`: overriding `BROT506:stateful-file` captures `.env` in fingerprint;
    // editing `.env` in-place -> BROT509!
    write_file(&gf.wt.join(".env"), b"KEY=1111\n");
    let wt_id = lab.register_path(&gf.wt, "worktree");
    let dry_wt = lab.ok(&[
        "object",
        "clean",
        &wt_id,
        "--force-agent",
        "--override",
        "BROT506:stateful-file",
        "--reason",
        "tested",
        "--dry-run",
        "-o",
        "json",
    ]);
    let fp_wt = dry_wt.json()["clean"]["plan_fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    write_file(&gf.wt.join(".env"), b"KEY=2222\n");
    let drift_env = lab.run(&[
        "object",
        "clean",
        &wt_id,
        "--force-agent",
        "--override",
        "BROT506:stateful-file",
        "--reason",
        "tested",
        "--expect-plan",
        &fp_wt,
        "--yes",
    ]);
    drift_env.assert_code(5, "BROT509");
    assert!(gf.wt.join(".env").is_file());
}

/// L2-CLEAN-PLAN (`Q3.B` + `Q4.A` + audit log): enforces all 5 `[clean] policy`
/// levels, proves `--on-behalf-of user` NEVER weakens confirmation policy, and
/// checks `action_log.detail` carries `plan_fingerprint`, `caller`, and
/// optional `on_behalf_of`.
#[test]
fn l2_q3b_confirmation_matrix_and_audit_log_object_clean() {
    let lab = Lab::new("l2-q3b-matrix");

    // 1. `confirm-each`: bare --yes, --on-behalf-of user --yes, --expect-plan without --yes,
    // and multi-target batch with --expect-plan --yes all refuse BROT205; single-target succeeds.
    write_config(&lab, "[clean]\npolicy = \"confirm-each\"\n");
    let f1 = lab.w.join("ce-1.txt");
    let f2 = lab.w.join("ce-2.txt");
    write_file(&f1, b"one\n");
    write_file(&f2, b"two\n");
    let id1 = lab.register_path(&f1, "file");
    let id2 = lab.register_path(&f2, "file");

    lab.run(&["object", "clean", &id1, "--yes"])
        .assert_code(2, "BROT205");
    lab.run(&["object", "clean", &id1, "--on-behalf-of", "user", "--yes"])
        .assert_code(2, "BROT205");

    let fp_single = lab
        .ok(&["object", "clean", &id1, "--dry-run", "-o", "json"])
        .json()["clean"]["plan_fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    lab.run(&["object", "clean", &id1, "--expect-plan", &fp_single])
        .assert_code(2, "BROT205");

    let fp_batch = lab
        .ok(&["object", "clean", &id1, &id2, "--dry-run", "-o", "json"])
        .json()["clean"]["plan_fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    // Multi-target batch refused under `confirm-each` even with `--expect-plan --yes`!
    // Multi-object batch exits 1 (R6.3) while reporting BROT205 on each object.
    lab.run(&[
        "object",
        "clean",
        &id1,
        &id2,
        "--expect-plan",
        &fp_batch,
        "--yes",
    ])
    .assert_code(1, "BROT205");
    assert!(f1.is_file() && f2.is_file());

    // Single-target with `--on-behalf-of user --expect-plan <fp> --yes` succeeds & logs hint.
    lab.ok(&[
        "object",
        "clean",
        &id1,
        "--on-behalf-of",
        "user",
        "--expect-plan",
        &fp_single,
        "--yes",
    ]);
    assert!(!f1.exists());
    let logs1 = action_details(&lab, &id1, "clean");
    assert_eq!(logs1.len(), 1);
    assert_eq!(logs1[0]["caller"], "agent");
    assert_eq!(logs1[0]["on_behalf_of"], "user");
    assert_eq!(logs1[0]["plan_fingerprint"], fp_single);

    // 2. `confirm-batch`: multi-target batch with `--expect-plan --yes` succeeds & omits `on_behalf_of`.
    write_config(&lab, "[clean]\npolicy = \"confirm-batch\"\n");
    let f3 = lab.w.join("cb-3.txt");
    write_file(&f3, b"three\n");
    let id3 = lab.register_path(&f3, "file");
    let fp_cb = lab
        .ok(&["object", "clean", &id2, &id3, "--dry-run", "-o", "json"])
        .json()["clean"]["plan_fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    lab.ok(&[
        "object",
        "clean",
        &id2,
        &id3,
        "--expect-plan",
        &fp_cb,
        "--yes",
    ]);
    assert!(!f2.exists() && !f3.exists());
    let logs2 = action_details(&lab, &id2, "clean");
    assert_eq!(logs2[0]["caller"], "agent");
    assert!(logs2[0].get("on_behalf_of").is_none(), "{:?}", logs2[0]);
    assert_eq!(logs2[0]["plan_fingerprint"], fp_cb);

    // 3. `auto-low-risk`: low-risk passes without `--expect-plan`; soft-risk (`--mode hard`) needs `--expect-plan --yes`.
    write_config(&lab, "[clean]\npolicy = \"auto-low-risk\"\n");
    let f4 = lab.w.join("alr-low.txt");
    let f5 = lab.w.join("alr-hard.txt");
    write_file(&f4, b"low\n");
    write_file(&f5, b"hard\n");
    let id4 = lab.register_path(&f4, "file");
    let id5 = lab.register_path(&f5, "file");
    lab.ok(&["object", "clean", &id4]);
    assert!(!f4.exists());
    let logs4 = action_details(&lab, &id4, "clean");
    assert_eq!(logs4[0]["caller"], "agent");
    assert!(
        logs4[0]["plan_fingerprint"]
            .as_str()
            .is_some_and(|s| s.starts_with("sha256:")),
        "{:?}",
        logs4[0]
    );

    lab.run(&["object", "clean", &id5, "--mode", "hard", "--yes"])
        .assert_code(2, "BROT205");
    let fp_hard = lab
        .ok(&[
            "object",
            "clean",
            &id5,
            "--mode",
            "hard",
            "--dry-run",
            "-o",
            "json",
        ])
        .json()["clean"]["plan_fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    lab.ok(&[
        "object",
        "clean",
        &id5,
        "--mode",
        "hard",
        "--expect-plan",
        &fp_hard,
        "--yes",
    ]);
    assert!(!f5.exists());

    // 4. `auto`: soft-risk (`--mode hard`) passes without `--expect-plan`, while hard-stop still refuses.
    write_config(&lab, "[clean]\npolicy = \"auto\"\n");
    let f6 = lab.w.join("auto-hard.txt");
    write_file(&f6, b"auto\n");
    let id6 = lab.register_path(&f6, "file");
    lab.ok(&["object", "clean", &id6, "--mode", "hard"]);
    assert!(!f6.exists());
    let logs6 = action_details(&lab, &id6, "clean");
    assert!(
        logs6[0]["plan_fingerprint"]
            .as_str()
            .is_some_and(|s| s.starts_with("sha256:"))
    );

    // 5. `direct`: soft-risk succeeds without `--expect-plan` and still logs `plan_fingerprint`.
    write_config(&lab, "[clean]\npolicy = \"direct\"\n");
    let f7 = lab.w.join("direct.txt");
    write_file(&f7, b"direct\n");
    let id7 = lab.register_path(&f7, "file");
    lab.ok(&["object", "clean", &id7, "--mode", "hard"]);
    assert!(!f7.exists());
    let logs7 = action_details(&lab, &id7, "clean");
    assert!(
        logs7[0]["plan_fingerprint"]
            .as_str()
            .is_some_and(|s| s.starts_with("sha256:"))
    );
}

/// L2-CLEAN-PLAN (`brot sweep`): enforces `--expect-plan` (`BROT201` on empty,
/// `BROT205` on bare/--on-behalf-of `--yes`, `BROT509` on in-place file edit,
/// allowlisted ignored file edit, Git SHA change, policy change, and when all
/// ready items disappear), defers newly unblocked Pass 3 branches under
/// `--expect-plan --yes` with the exact `outcome_note`, and logs `plan_fingerprint`
/// + `caller` + `on_behalf_of`.
#[test]
fn l2_sweep_plan_fingerprint_drift_q3b_and_pass3_deferral() {
    // Build repo + worktree, register worktree & branch at creation BEFORE making
    // and merging the feature commit so `tip_sha != creation_sha` (Q2 local merge).
    let root = support::temp_dir("l2-sweep-defer");
    git(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
    git(&root, &["clone", "-q", "origin.git", "x"]);
    let x = root.join("x");
    write_file(
        &x.join(".gitignore"),
        b".env\nsecret.log\nnode_modules/\nlocal/\n",
    );
    write_file(&x.join("base.txt"), b"base\n");
    git(&x, &["add", "-A"]);
    git(&x, &["commit", "-q", "-m", "base"]);
    git(&x, &["push", "-q", "origin", "HEAD:main"]);
    let wt = root.join("x-feat");
    git(
        &x,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/wt-defer",
            wt.to_str().unwrap(),
        ],
    );
    let gf = GitFixture { _root: root, x, wt };
    let lab = Lab::new("l2-sweep-defer");
    write_config(&lab, "[clean]\npolicy = \"confirm-batch\"\n");

    let wt_id = lab.register_path(&gf.wt, "worktree");
    let br_out = lab.ok(&[
        "object",
        "register",
        "feat/wt-defer",
        "--type",
        "branch",
        "--repo",
        gf.x.to_str().unwrap(),
        "-o",
        "json",
    ]);
    let br_id = br_out.json()["object"]["id"].as_str().unwrap().to_owned();
    lab.ok(&["object", "validate", &br_id]);

    // Now advance the branch with real work and merge it into main!
    write_file(&gf.wt.join("work.txt"), b"work\n");
    git(&gf.wt, &["add", "-A"]);
    git(&gf.wt, &["commit", "-q", "-m", "work"]);
    git(&gf.wt, &["push", "-q", "-u", "origin", "feat/wt-defer"]);
    git(
        &gf.x,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge work",
            "feat/wt-defer",
        ],
    );
    git(&gf.x, &["push", "-q", "origin", "main"]);

    // Allowlisted ignored file inside worktree + standalone validated file.
    let ignored_file = gf.wt.join("node_modules/pkg.txt");
    write_file(&ignored_file, b"aaaa\n");
    let scratch = lab.w.join("sweep-scratch.txt");
    write_file(&scratch, b"12345\n");
    let file_id = lab.register_path(&scratch, "file");

    // Empty `--expect-plan` -> BROT201 (exit 2).
    lab.run_in(&gf.x, &["sweep", "--expect-plan", "", "--yes"])
        .assert_code(2, "BROT201");
    // Bare `--yes` and `--on-behalf-of user --yes` -> BROT205 (exit 2).
    lab.run_in(&gf.x, &["sweep", "--yes"])
        .assert_code(2, "BROT205");
    lab.run_in(&gf.x, &["sweep", "--on-behalf-of", "user", "--yes"])
        .assert_code(2, "BROT205");

    // Dry-run captures `fp1`: worktree + scratch file ready; branch blocked by worktree!
    let dry1 = lab.run_in(&gf.x, &["sweep", "--dry-run", "-o", "json"]);
    assert_eq!(dry1.code, Some(0), "{}", dry1.text());
    let v1 = dry1.json();
    let fp1 = v1["plan_fingerprint"]
        .as_str()
        .unwrap_or_else(|| panic!("missing plan_fingerprint: {v1}"))
        .to_owned();
    assert!(fp1.starts_with("sha256:") && fp1.len() == 71, "{fp1}");

    // Drift 1: in-place same-length byte edit on standalone file -> BROT509, nothing cleaned.
    write_file(&scratch, b"99999\n");
    let d1 = lab.run_in(
        &gf.x,
        &["sweep", "--expect-plan", &fp1, "--yes", "-o", "json"],
    );
    d1.assert_code(5, "BROT509");
    assert!(scratch.is_file() && gf.wt.is_dir());
    write_file(&scratch, b"12345\n");

    // Drift 2: in-place same-length byte edit on allowlisted ignored file inside worktree -> BROT509.
    write_file(&ignored_file, b"bbbb\n");
    let d2 = lab.run_in(
        &gf.x,
        &["sweep", "--expect-plan", &fp1, "--yes", "-o", "json"],
    );
    d2.assert_code(5, "BROT509");
    assert!(scratch.is_file() && gf.wt.is_dir());
    write_file(&ignored_file, b"aaaa\n");

    // Drift 3: policy change -> BROT509.
    write_config(&lab, "[clean]\npolicy = \"auto-low-risk\"\n");
    let d3 = lab.run_in(
        &gf.x,
        &["sweep", "--expect-plan", &fp1, "--yes", "-o", "json"],
    );
    d3.assert_code(5, "BROT509");
    assert!(scratch.is_file() && gf.wt.is_dir());
    write_config(&lab, "[clean]\npolicy = \"confirm-batch\"\n");

    // Approve `fp1` with `--on-behalf-of user`: cleans worktree + scratch file,
    // DEFERS newly unblocked Pass 3 branch `feat/wt-defer`!
    let run1 = lab.run_in(
        &gf.x,
        &[
            "sweep",
            "--on-behalf-of",
            "user",
            "--expect-plan",
            &fp1,
            "--yes",
            "-o",
            "json",
        ],
    );
    assert_eq!(run1.code, Some(0), "{}", run1.text());
    let r1 = run1.json();
    let items1 = r1["items"].as_array().unwrap();
    let wt_item = items1.iter().find(|i| i["id"] == wt_id).unwrap();
    let file_item = items1.iter().find(|i| i["id"] == file_id).unwrap();
    let br_item = items1.iter().find(|i| i["id"] == br_id).unwrap();
    assert_eq!(wt_item["verdict"], "swept", "{wt_item}");
    assert_eq!(file_item["verdict"], "swept", "{file_item}");
    assert_eq!(br_item["verdict"], "skipped", "{br_item}");
    assert_eq!(
        br_item["outcome_note"],
        "newly unblocked after worktree cleanup; re-run 'brot sweep --dry-run' and approve updated plan",
        "{br_item}"
    );
    assert!(
        git_branch_exists(&gf.x, "feat/wt-defer"),
        "deferred Pass 3 branch must NOT be deleted outside approved plan"
    );

    // Audit log carries `caller: "agent"`, `on_behalf_of: "user"`, and sweep `plan_fingerprint`.
    for id in [&wt_id, &file_id] {
        let logs = action_details(&lab, id, "clean");
        assert_eq!(logs.len(), 1, "{id}: {logs:?}");
        assert_eq!(logs[0]["caller"], "agent");
        assert_eq!(logs[0]["on_behalf_of"], "user");
        assert_eq!(logs[0]["plan_fingerprint"], fp1);
    }

    // Round 2: `--dry-run` now shows `feat/wt-defer` ready with a new fingerprint `fp2`.
    let dry2 = lab.run_in(&gf.x, &["sweep", "--dry-run", "-o", "json"]);
    assert_eq!(dry2.code, Some(0), "{}", dry2.text());
    let v2 = dry2.json();
    let fp2 = v2["plan_fingerprint"].as_str().unwrap().to_owned();
    assert_ne!(fp2, fp1);
    let br_ready = v2["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == br_id)
        .unwrap();
    assert_eq!(br_ready["bucket"], "ready", "{br_ready}");

    // Git commit SHA drift on the ready branch -> BROT509, branch survives!
    git(&gf.x, &["switch", "-q", "feat/wt-defer"]);
    git(
        &gf.x,
        &["commit", "-q", "--allow-empty", "-m", "sweep sha bump"],
    );
    git(&gf.x, &["switch", "-q", "main"]);
    git(
        &gf.x,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge sweep bump",
            "feat/wt-defer",
        ],
    );
    let d_sha = lab.run_in(
        &gf.x,
        &["sweep", "--expect-plan", &fp2, "--yes", "-o", "json"],
    );
    d_sha.assert_code(5, "BROT509");
    assert!(git_branch_exists(&gf.x, "feat/wt-defer"));

    // Fresh `--dry-run` -> `fp3`, then approve `fp3` -> branch cleaned!
    let fp3 = lab
        .run_in(&gf.x, &["sweep", "--dry-run", "-o", "json"])
        .json()["plan_fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    let run3 = lab.run_in(
        &gf.x,
        &["sweep", "--expect-plan", &fp3, "--yes", "-o", "json"],
    );
    assert_eq!(run3.code, Some(0), "{}", run3.text());
    assert!(!git_branch_exists(&gf.x, "feat/wt-defer"));

    // Empty-ready-set drift guard: all ready items are now gone (`ready_count == 0`),
    // re-running with stale `fp3` MUST STILL refuse `BROT509` (exit 5)!
    let empty_drift = lab.run_in(
        &gf.x,
        &["sweep", "--expect-plan", &fp3, "--yes", "-o", "json"],
    );
    empty_drift.assert_code(5, "BROT509");
}

/// L2-CLEAN-PLAN (unified dry-run + structured `B1` JSON): a single-target
/// `object clean --dry-run -o json` with multiple simultaneous pre-gate
/// refusals (`Keep`, open blocker, `needs_validation`, and `B1` `.env`/ignored
/// loss) emits valid stdout JSON with ALL `pre_gate_refusals`, `plan_fingerprint`,
/// `risk_class: "hard-stop"`, AND full `ignored_loss` breakdown while also
/// emitting stderr error details and exiting `5`.
#[test]
fn l2_unified_dry_run_all_pre_gate_refusals_and_b1_json() {
    let gf = git_fixture("l2-unified-dry", "feat/b1-multi");
    let lab = Lab::new("l2-unified-dry");

    // Populate stateful `.env`, unallowlisted `secret.log`, and allowlisted `node_modules/x.txt`.
    write_file(&gf.wt.join(".env"), b"API_KEY=secret\n");
    write_file(&gf.wt.join("secret.log"), b"private\n");
    write_file(&gf.wt.join("node_modules/x.txt"), b"ok\n");

    // Register worktree, mark it unvalidated (`needs_validation = 1`, e.g. from import/hook),
    // pin `keep`, and add an open blocker!
    let reg = lab.ok(&[
        "object",
        "register",
        gf.wt.to_str().unwrap(),
        "--type",
        "worktree",
        "-o",
        "json",
    ]);
    let wt_id = reg.json()["object"]["id"].as_str().unwrap().to_owned();
    {
        let n: i64 = wt_id.trim_start_matches("obj_").parse().unwrap();
        Connection::open(&lab.sb.db)
            .unwrap()
            .execute("UPDATE objects SET needs_validation = 1 WHERE id = ?1", [n])
            .unwrap();
    }
    lab.ok(&["object", "update", &wt_id, "--status", "keep"]);
    lab.ok(&[
        "blocker",
        "add",
        &wt_id,
        "--text",
        "waiting on manual verification",
    ]);

    let dry = lab.run(&["object", "clean", &wt_id, "--dry-run", "-o", "json"]);
    assert_eq!(dry.code, Some(5), "{}", dry.text());
    assert!(
        !dry.stderr.trim().is_empty(),
        "single-target dry-run pre-gate refusal must also emit stderr error envelope"
    );
    let v = dry.json();
    assert!(
        v["clean"]["plan_fingerprint"]
            .as_str()
            .is_some_and(|s| s.starts_with("sha256:")),
        "{v}"
    );
    let o = &v["clean"]["objects"][0];
    assert_eq!(o["risk_class"], "hard-stop", "{o}");
    let pre = o["pre_gate_refusals"].as_array().unwrap();
    let stages: Vec<&str> = pre.iter().map(|r| r["stage"].as_str().unwrap()).collect();
    assert!(
        stages.contains(&"stage-1")
            && stages.contains(&"stage-3")
            && stages.contains(&"b1-ignored"),
        "expected stage-1 (keep), stage-3 (blocker + needs_validation), and b1-ignored all collected in one pass: {pre:?}"
    );
    let msgs: Vec<&str> = pre.iter().map(|r| r["message"].as_str().unwrap()).collect();
    assert!(
        msgs.iter().any(|m| m.contains("keep")),
        "missing keep refusal: {msgs:?}"
    );
    assert!(
        msgs.iter().any(|m| m.contains("blocker")),
        "missing blocker refusal: {msgs:?}"
    );
    assert!(
        msgs.iter().any(|m| m.contains("needs validation")),
        "missing needs_validation refusal: {msgs:?}"
    );

    // Structured `B1` `.env`/ignored-loss JSON is attached on both object and plan!
    let loss = &o["ignored_loss"];
    assert_eq!(loss["status"], "blocked", "{loss}");
    assert_eq!(
        loss["stateful_files"],
        serde_json::json!([".env"]),
        "{loss}"
    );
    assert_eq!(
        loss["not_allowlisted"],
        serde_json::json!(["secret.log"]),
        "{loss}"
    );
    assert_eq!(
        loss["allowlisted_entries"],
        serde_json::json!(["node_modules/"]),
        "{loss}"
    );
    assert!(
        !loss["findings"].as_array().unwrap().is_empty(),
        "expected structured B1 findings: {loss}"
    );
    assert_eq!(&o["plan"]["ignored_loss"], loss);
}

/// L2-CLEAN-PLAN (`already-gone` E2E): Entry Path A (verified `Gone`) and
/// Entry Path B (vanished `Active` file, local branch, unlisted worktree)
/// converge cleanly to `cleaned` (`disposed`), while exclusions (abandoned,
/// cloud with `--check-command`, stale listed worktree, reappeared `Gone` file)
/// preserve their exact semantics.
#[test]
fn l2_already_gone_e2e_paths_and_exclusions() {
    let lab = Lab::new("l2-already-gone");
    write_config(&lab, "[clean]\npolicy = \"confirm-batch\"\n");

    // 1. Entry Path A: file vanished + recorded as verified `Gone` (`Absent(Verified)`, `None`).
    let f_gone = lab.w.join("entry-a.txt");
    write_file(&f_gone, b"bye\n");
    let id_a = lab.register_path(&f_gone, "file");
    std::fs::remove_file(&f_gone).unwrap();
    lab.ok(&["reconcile"]);
    assert_eq!(lab.status(&id_a), "gone");
    assert_eq!(ledger_state(&lab, &id_a), "none");

    let dry_a = lab.ok(&["object", "clean", &id_a, "--dry-run", "-o", "json"]);
    let va = dry_a.json();
    assert_eq!(va["clean"]["objects"][0]["outcome"], "already-gone");
    assert_eq!(lab.status(&id_a), "gone", "dry-run must be read-only");
    let fp_a = va["clean"]["plan_fingerprint"].as_str().unwrap().to_owned();
    let res_a = lab.ok(&[
        "object",
        "clean",
        &id_a,
        "--expect-plan",
        &fp_a,
        "--yes",
        "-o",
        "json",
    ]);
    assert_eq!(
        res_a.json()["clean"]["objects"][0]["outcome"],
        "already-gone"
    );
    assert_eq!(lab.status(&id_a), "cleaned");
    assert_eq!(ledger_state(&lab, &id_a), "disposed");
    let logs_a = action_details(&lab, &id_a, "clean");
    assert_eq!(logs_a[0]["outcome"], "already-gone");
    assert_eq!(logs_a[0]["plan_fingerprint"], fp_a);

    // 2. Entry Path B: vanished `Active` file, local branch, and unlisted worktree.
    let f_b = lab.w.join("entry-b.txt");
    write_file(&f_b, b"gone-live\n");
    let id_b_file = lab.register_path(&f_b, "file");
    std::fs::remove_file(&f_b).unwrap();

    let gf = git_fixture("l2-ag-git", "feat/ag-wt");
    let wt_unlisted_id = lab.register_path(&gf.wt, "worktree");
    // Remove AND prune the worktree so git no longer lists it (unlisted worktree).
    std::fs::remove_dir_all(&gf.wt).unwrap();
    git(&gf.x, &["worktree", "prune"]);

    let br_out = lab.ok(&[
        "object",
        "register",
        "feat/ag-wt",
        "--type",
        "branch",
        "--repo",
        gf.x.to_str().unwrap(),
        "-o",
        "json",
    ]);
    let id_b_br = br_out.json()["object"]["id"].as_str().unwrap().to_owned();
    lab.ok(&["object", "validate", &id_b_br]);
    git(&gf.x, &["branch", "-D", "feat/ag-wt"]);

    let dry_b = lab.ok(&[
        "object",
        "clean",
        &id_b_file,
        &wt_unlisted_id,
        &id_b_br,
        "--dry-run",
        "-o",
        "json",
    ]);
    let vb = dry_b.json();
    for obj in vb["clean"]["objects"].as_array().unwrap() {
        assert_eq!(obj["outcome"], "already-gone", "{obj}");
    }
    assert_eq!(
        lab.status(&id_b_file),
        "active",
        "dry-run must be read-only"
    );
    let fp_b = vb["clean"]["plan_fingerprint"].as_str().unwrap().to_owned();
    let res_b = lab.ok(&[
        "object",
        "clean",
        &id_b_file,
        &wt_unlisted_id,
        &id_b_br,
        "--expect-plan",
        &fp_b,
        "--yes",
        "-o",
        "json",
    ]);
    for obj in res_b.json()["clean"]["objects"].as_array().unwrap() {
        assert_eq!(obj["outcome"], "already-gone", "{obj}");
    }
    for id in [&id_b_file, &wt_unlisted_id, &id_b_br] {
        assert_eq!(lab.status(id), "cleaned");
        assert_eq!(ledger_state(&lab, id), "disposed");
    }

    // 3. Exclusion: `Abandoned` (`ledger_state = 'abandoned'`) refuses `BROT503`.
    let f_ab = lab.w.join("abandoned.txt");
    write_file(&f_ab, b"ab\n");
    let id_ab = lab.register_path(&f_ab, "file");
    std::fs::remove_file(&f_ab).unwrap();
    {
        let n: i64 = id_ab.trim_start_matches("obj_").parse().unwrap();
        Connection::open(&lab.sb.db)
            .unwrap()
            .execute(
                "UPDATE objects SET status = 'gone', observed_state = 'unknown', \
                 observed_confidence = NULL, ledger_state = 'abandoned' WHERE id = ?1",
                [n],
            )
            .unwrap();
    }
    lab.run(&["object", "clean", &id_ab])
        .assert_code(5, "abandoned");

    // 4. Exclusion: `cloud` with `--check-command` marked `gone` refuses `BROT503` with `mark-cleaned` hint.
    let cloud_out = lab.ok(&[
        "object",
        "register",
        "gcp/proj/us/vm/test-gone",
        "--type",
        "cloud",
        "--delete-command",
        "[\"echo\",\"delete\"]",
        "-o",
        "json",
    ]);
    let id_cloud = cloud_out.json()["object"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    lab.ok(&["object", "validate", &id_cloud]);
    {
        let n: i64 = id_cloud.trim_start_matches("obj_").parse().unwrap();
        Connection::open(&lab.sb.db)
            .unwrap()
            .execute(
                "UPDATE objects SET status = 'gone', observed_state = 'absent', \
                 observed_confidence = 'verified', ledger_state = 'none', \
                 check_command = '[\"false\"]' WHERE id = ?1",
                [n],
            )
            .unwrap();
    }
    let cloud_refused = lab.run(&["object", "clean", &id_cloud]);
    cloud_refused.assert_code(5, "mark-cleaned");

    // 5. Exclusion: stale **listed** worktree (status `gone`, still listed by git)
    // runs real stale pruning (`planned` -> `cleaned`, NOT `already-gone`).
    let gf_stale = git_fixture("l2-ag-stale", "feat/stale-listed");
    let id_stale = lab.register_path(&gf_stale.wt, "worktree");
    std::fs::remove_dir_all(&gf_stale.wt).unwrap();
    // Do NOT run `git worktree prune`: git still lists `gf_stale.wt`!
    lab.ok(&["reconcile"]);
    assert_eq!(lab.status(&id_stale), "gone");
    let dry_stale = lab.ok(&["object", "clean", &id_stale, "--dry-run", "-o", "json"]);
    let vs = dry_stale.json();
    assert_eq!(vs["clean"]["objects"][0]["outcome"], "planned", "{vs}");
    let fp_s = vs["clean"]["plan_fingerprint"].as_str().unwrap().to_owned();
    let res_stale = lab.ok(&[
        "object",
        "clean",
        &id_stale,
        "--expect-plan",
        &fp_s,
        "--yes",
        "-o",
        "json",
    ]);
    assert_eq!(
        res_stale.json()["clean"]["objects"][0]["outcome"],
        "cleaned"
    );
    assert_eq!(lab.status(&id_stale), "cleaned");
    let list_after = git(&gf_stale.x, &["worktree", "list", "--porcelain"]);
    assert!(
        !list_after.contains(gf_stale.wt.file_name().unwrap().to_str().unwrap()),
        "git worktree entry must be pruned: {list_after}"
    );

    // 6. Exclusion: `Gone` file that reappeared on disk refuses `BROT502` and revives to `active`.
    let f_back = lab.w.join("reappeared.txt");
    write_file(&f_back, b"v1\n");
    let id_back = lab.register_path(&f_back, "file");
    std::fs::remove_file(&f_back).unwrap();
    lab.ok(&["reconcile"]);
    assert_eq!(lab.status(&id_back), "gone");
    write_file(&f_back, b"v2-back\n");
    lab.run(&["object", "clean", &id_back])
        .assert_code(5, "BROT502");
    assert_eq!(lab.status(&id_back), "active");
}

/// L2-CLEAN-PLAN (Review R1 Important #3 & Minor #5):
/// 1. One directory containing an unreadable `chmod 000` file MUST fail closed
///    on THAT item only without aborting unrelated targets in multi-target
///    `object clean --dry-run` or `brot sweep` / `brot sweep --dry-run`.
/// 2. Passing `--expect-plan` with a `BROT502`-refused fingerprint reports the
///    helpful refresh hint because `--expect-plan` stages read-only.
#[cfg(unix)]
#[test]
fn l2_unreadable_file_isolates_per_target_in_sweep_and_batch_dry_run() {
    use std::os::unix::fs::PermissionsExt;

    struct RestorePerm(PathBuf);
    impl Drop for RestorePerm {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o644));
        }
    }

    let lab = Lab::new("l2-unreadable-isolate");
    write_config(&lab, "[clean]\npolicy = \"confirm-batch\"\n");

    let dir_bad = lab.w.join("dir-bad");
    let secret = dir_bad.join("unreadable.txt");
    write_file(&secret, b"locked\n");
    let dir_good = lab.w.join("dir-good");
    write_file(&dir_good.join("ok.txt"), b"readable\n");

    let id_bad = lab.register_path(&dir_bad, "directory");
    let id_good = lab.register_path(&dir_good, "directory");

    // Make one file inside `dir_bad` unreadable (mode 000) so Stage 6 stat succeeds
    // while `FsAtPort::file_digest` fails with `EACCES` (`BROT101`).
    std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o000)).unwrap();
    let _restore = RestorePerm(secret.clone());

    // 1. Multi-target `object clean --dry-run` reports BOTH targets instead of aborting.
    let dry_batch = lab.run(&[
        "object",
        "clean",
        &id_bad,
        &id_good,
        "--dry-run",
        "-o",
        "json",
    ]);
    assert_eq!(dry_batch.code, Some(1), "{}", dry_batch.text());
    let vb = dry_batch.json();
    let objs = vb["clean"]["objects"].as_array().unwrap();
    assert_eq!(objs.len(), 2, "{vb}");
    assert_eq!(objs[0]["id"], id_bad);
    assert_eq!(objs[0]["outcome"], "refused", "{}", objs[0]);
    assert_eq!(objs[0]["code"], "BROT101", "{}", objs[0]);
    assert_eq!(objs[1]["id"], id_good);
    assert_eq!(objs[1]["outcome"], "planned", "{}", objs[1]);

    // 2. `brot sweep --dry-run` does NOT abort: isolates `dir_bad` as `unknown`/`skipped`
    // and keeps `dir_good` as `ready` with a valid `plan_fingerprint`.
    let sw_dry = lab.run(&["sweep", "--dry-run", "-o", "json"]);
    assert_eq!(sw_dry.code, Some(0), "{}", sw_dry.text());
    let vs = sw_dry.json();
    let fp = vs["plan_fingerprint"].as_str().unwrap().to_owned();
    assert!(fp.starts_with("sha256:"), "{vs}");
    let items = vs["items"].as_array().unwrap();
    let bad_item = items.iter().find(|i| i["id"] == id_bad).unwrap();
    let good_item = items.iter().find(|i| i["id"] == id_good).unwrap();
    assert_eq!(bad_item["bucket"], "unknown", "{bad_item}");
    assert_eq!(bad_item["verdict"], "skipped", "{bad_item}");
    assert_eq!(bad_item["error_code"], "BROT101", "{bad_item}");
    assert_eq!(good_item["bucket"], "ready", "{good_item}");

    // 3. `brot sweep --expect-plan <fp> --yes` sweeps `dir_good` and leaves `dir_bad` untouched!
    let sw_run = lab.ok(&["sweep", "--expect-plan", &fp, "--yes", "-o", "json"]);
    let vr = sw_run.json();
    let run_items = vr["items"].as_array().unwrap();
    assert_eq!(
        run_items.iter().find(|i| i["id"] == id_good).unwrap()["verdict"],
        "swept"
    );
    assert_eq!(
        run_items.iter().find(|i| i["id"] == id_bad).unwrap()["verdict"],
        "skipped"
    );
    assert!(!dir_good.exists());
    assert!(dir_bad.is_dir());

    // 4. Minor #5: `--expect-plan` on a `BROT502` target prints the refresh hint.
    let f_stale = lab.w.join("stale-hint.txt");
    write_file(&f_stale, b"v1\n");
    let id_stale = lab.register_path(&f_stale, "file");
    std::fs::remove_file(&f_stale).unwrap();
    lab.ok(&["reconcile"]);
    assert_eq!(lab.status(&id_stale), "gone");
    write_file(&f_stale, b"v2\n");
    let dry_stale = lab.run(&["object", "clean", &id_stale, "--dry-run", "-o", "json"]);
    dry_stale.assert_code(5, "BROT502");
    let fp_stale = dry_stale.json()["clean"]["plan_fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    let exec_stale = lab.run(&[
        "object",
        "clean",
        &id_stale,
        "--expect-plan",
        &fp_stale,
        "--yes",
    ]);
    exec_stale.assert_code(5, "without --expect-plan");
}
