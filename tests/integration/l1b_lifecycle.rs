//! L1B-LIFECYCLE end-to-end integration fixtures against real SQLite, real Git,
//! real filesystem, and the real `brot` binary (ADR-0001 §2.2–§2.3).
#![allow(clippy::unwrap_used, reason = "test fixtures panic on setup failure")]

use rusqlite::Connection;
use serde_json::Value;

use crate::support::brot::Sandbox;
use crate::support::repo::Repo;

fn agent_cmd(sb: &Sandbox, args: &[&str]) -> assert_cmd::Command {
    let mut c = sb.cmd(args);
    c.env("CODEX_THREAD_ID", "l1b-test-agent");
    c
}

fn run_json(sb: &Sandbox, args: &[&str]) -> Value {
    let mut all = args.to_vec();
    all.extend(["-o", "json"]);
    let out = agent_cmd(sb, &all).assert().success();
    serde_json::from_slice(&out.get_output().stdout).expect("valid JSON output")
}

/// ADR-0001 §2.2 item 2 & §2.3.3: full E2E `quarantine -> recreate -> clean -> restore`
/// lifecycle through the real binary, proving:
/// - Recreating a quarantined file and re-registering allocates a fresh live `ObjectId`
///   (`obj_2`) while `obj_1` remains `quarantined`.
/// - `brot object restore obj_1` while `obj_2` owns the live slot refuses with `BROT507`
///   explicitly naming `obj_2`, leaving `obj_1` cleanly `quarantined` (no stale `restoring`).
/// - Hard-cleaning `obj_2` frees the live slot; `brot object restore obj_1` then succeeds
///   and restores `obj_1`'s exact original bytes while `obj_2` remains `cleaned`.
#[test]
fn l1b_e2e_quarantine_recreate_clean_restore_and_live_slot_brot507() {
    let sb = Sandbox::new("l1b-e2e-q-recreate");
    let f = sb.dir.join("artifact.txt");
    let f_str = f.to_str().unwrap();
    std::fs::write(&f, b"original-v1").unwrap();

    let r1 = run_json(&sb, &["object", "register", "--type", "file", f_str]);
    let id1 = r1["object"]["id"].as_str().unwrap().to_owned();
    assert_eq!(id1, "obj_1");

    // An anonymous process cannot consume the live agent's registration.
    sb.cmd(&["object", "clean", &id1, "--yes"]).assert().code(4);
    assert!(f.exists());
    agent_cmd(&sb, &["object", "clean", &id1, "--yes"])
        .assert()
        .success();
    assert!(!f.exists(), "file moved into quarantine");

    // Recreate at the same path and re-register -> fresh live ObjectId `obj_2`.
    std::fs::write(&f, b"recreated-v2").unwrap();
    let r2 = run_json(&sb, &["object", "register", "--type", "file", f_str]);
    let id2 = r2["object"]["id"].as_str().unwrap().to_owned();
    assert_eq!(id2, "obj_2");
    assert_eq!(r2["object"]["status"], "active");

    // Restoring `obj_1` while `obj_2` holds the live slot refuses BROT507 naming `obj_2`!
    let refused = agent_cmd(&sb, &["object", "restore", &id1])
        .assert()
        .code(5);
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr);
    assert!(
        stderr.contains("BROT507") && stderr.contains(&id2),
        "expected BROT507 naming {id2}, got: {stderr}"
    );
    assert_eq!(std::fs::read(&f).unwrap(), b"recreated-v2");
    let i1 = run_json(&sb, &["object", "view", &id1]);
    assert_eq!(i1["object"]["status"], "quarantined");

    // Hard-clean `obj_2` -> frees live slot!
    agent_cmd(&sb, &["object", "clean", &id2, "--mode", "hard", "--yes"])
        .assert()
        .success();
    assert!(!f.exists());

    // Now `brot object restore obj_1` succeeds and restores `original-v1`!
    agent_cmd(&sb, &["object", "restore", &id1])
        .assert()
        .success();
    assert_eq!(std::fs::read(&f).unwrap(), b"original-v1");
    let i1_after = run_json(&sb, &["object", "view", &id1]);
    assert_eq!(i1_after["object"]["status"], "active");
    let i2_after = run_json(&sb, &["object", "view", &id2]);
    assert_eq!(i2_after["object"]["status"], "cleaned");
}

/// ADR-0001 §2.3.3 & §2.3.4:
/// 1. Two-part pre-v8 fallback guard:
///    - After a branch's backup ref is detached onto `hist_id` (`backup_ref_detached = true`)
///      and `old_id` is marked cleaned, `brot object restore <old_id>` refuses `BROT301`.
///    - After `hist_id` is purged AND pruned via `brot db prune`, `brot object restore <old_id>`
///      STILL refuses `BROT301` because the `backup_ref_detached` action survives `hist_id` prune.
/// 2. `backup_refs` ABA ID-floor non-reuse: after detach -> purge -> `db prune`, the next
///    `backup-ref` clean allocates a strictly greater `backup_refs.id` (`> id_floor.backup_refs`).
/// 3. `db prune` pre-v8 backup protection: a genuine pre-v8 local branch backup (zero
///    `backup_refs` rows, unpurged `Action::Clean` backup_ref) is protected from `db prune`,
///    and `brot object restore` materializes a `backup_refs` row and restores the branch.
#[test]
fn l1b_e2e_two_part_pre_v8_guard_db_prune_protection_and_backup_id_floor_aba() {
    let sb = Sandbox::new("l1b-e2e-prev8-aba");
    let repo = Repo::init("l1b-prev8-repo");
    repo.add_bare_remote("origin");
    repo.push("origin", "main");
    let repo_str = repo.path.to_str().unwrap().to_owned();
    let common_dir = repo.path.join(".git").canonicalize().unwrap();
    let common_str = common_dir.to_str().unwrap().to_owned();

    // --- Part 1 & 2: detach -> mark-cleaned -> restore refuses BROT301 -> purge + prune hist ->
    //                 restore STILL refuses BROT301 + fresh backup_refs.id > id_floor.backup_refs ---
    repo.git(&["branch", "feat/detach-guard"]);
    repo.push("origin", "feat/detach-guard");
    let reg = run_json(
        &sb,
        &[
            "object",
            "register",
            "feat/detach-guard",
            "--type",
            "branch",
            "--repo",
            &repo_str,
        ],
    );
    let old_id = reg["object"]["id"].as_str().unwrap().to_owned();
    agent_cmd(
        &sb,
        &["object", "clean", &old_id, "--mode", "backup-ref", "--yes"],
    )
    .assert()
    .success();

    // Read the backup ref details and simulate Step 3b / runtime detachment onto a historical
    // disposed `hist_id`, logging `backup_ref_detached = true` on `old_id`.
    let (bref_id, bref_name, bref_sha, hist_id) = {
        let conn = Connection::open(&sb.db).unwrap();
        let (bid, rname, rsha): (i64, String, String) = conn
            .query_row(
                "SELECT id, ref_name, sha FROM backup_refs WHERE object_id = 1 AND state = 'held'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        let (lkey, ljson): (String, String) = conn
            .query_row(
                "SELECT locator_key, locator_json FROM objects WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let mid: String = conn
            .query_row("SELECT value FROM meta WHERE key = 'machine_id'", [], |r| {
                r.get(0)
            })
            .unwrap();
        conn.execute(
            "INSERT INTO objects (type, locator_key, locator_json, status, orphaned, \
               needs_validation, status_checked_at, status_reason, created_at, updated_at, \
               repo_common_dir, intent, observed_state, observed_confidence, ledger_state) \
             VALUES ('branch', ?1, ?2, 'cleaned', 0, 0, '2026-01-01T00:00:00.000Z', \
               'detached backup ref', '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', \
               ?3, 'ephemeral', 'unknown', NULL, 'disposed')",
            rusqlite::params![lkey, ljson, common_str],
        )
        .unwrap();
        let hist_num = conn.last_insert_rowid();
        conn.execute(
            "UPDATE backup_refs SET object_id = ?1, quarantine_item_id = NULL WHERE id = ?2",
            rusqlite::params![hist_num, bid],
        )
        .unwrap();
        let detail = serde_json::json!({
            "backup_ref_detached": true,
            "repo_common_dir": common_str,
            "ref_name": rname,
            "to": format!("obj_{hist_num}"),
        })
        .to_string();
        conn.execute(
            "INSERT INTO action_log (ts, action, object_id, session_id, harness, trust, \
               hostname, machine_id, os_user, brot_version, detail) \
             VALUES ('2095-01-01T00:00:01.000Z', 'doctor-fix', 1, NULL, NULL, 'human', \
               'h', ?1, 'u', '0.12.0', ?2)",
            rusqlite::params![mid, detail],
        )
        .unwrap();
        (bid, rname, rsha, format!("obj_{hist_num}"))
    };
    let _ = (&bref_name, &bref_sha);

    // (a) While `hist_id` exists, `restore old_id` MUST refuse BROT301.
    let err_a = agent_cmd(&sb, &["object", "restore", &old_id])
        .assert()
        .code(3);
    assert!(
        String::from_utf8_lossy(&err_a.get_output().stderr).contains("BROT301"),
        "{:?}",
        err_a.get_output()
    );

    // Purge `hist_id`'s backup ref, then `db prune` `hist_id` completely (while `old_id`
    // has its `2095` doctor-fix action newer than the `2090` cutoff so ONLY `hist_id` prunes).
    agent_cmd(&sb, &["quarantine", "purge", "--yes", &hist_id])
        .assert()
        .success();
    let pruned = run_json(
        &sb,
        &["db", "prune", "--cleaned-before", "2090-01-01", "--yes"],
    );
    let pruned_ids: Vec<&str> = pruned["prune"]["objects"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["id"].as_str())
        .collect();
    assert_eq!(pruned_ids, vec![hist_id.as_str()]);

    // (b) Even AFTER `hist_id` is purged & pruned, `restore old_id` MUST STILL refuse BROT301!
    let err_b = agent_cmd(&sb, &["object", "restore", &old_id])
        .assert()
        .code(3);
    assert!(
        String::from_utf8_lossy(&err_b.get_output().stderr).contains("BROT301"),
        "pre-v8 fallback must stay blocked after hist_id prune: {:?}",
        err_b.get_output()
    );

    // (c) ABA non-reuse: cleaning a fresh branch in `backup-ref` mode MUST allocate
    //     `backup_refs.id > bref_id` (strictly above `id_floor.backup_refs`).
    repo.git(&["branch", "feat/fresh-aba"]);
    repo.push("origin", "feat/fresh-aba");
    let reg_aba = run_json(
        &sb,
        &[
            "object",
            "register",
            "feat/fresh-aba",
            "--type",
            "branch",
            "--repo",
            &repo_str,
        ],
    );
    let aba_id = reg_aba["object"]["id"].as_str().unwrap().to_owned();
    agent_cmd(
        &sb,
        &["object", "clean", &aba_id, "--mode", "backup-ref", "--yes"],
    )
    .assert()
    .success();
    {
        let conn = Connection::open(&sb.db).unwrap();
        let new_bid: i64 = conn
            .query_row("SELECT MAX(id) FROM backup_refs", [], |r| r.get(0))
            .unwrap();
        assert!(
            new_bid > bref_id,
            "new backup_refs.id ({new_bid}) must exceed retired floor ({bref_id})"
        );
    }

    // --- Part 3: Genuine pre-v8 branch backup is protected by `db prune` and restorable! ---
    let sb2 = Sandbox::new("l1b-e2e-prev8-prune");
    repo.git(&["branch", "feat/prev8-live"]);
    repo.push("origin", "feat/prev8-live");
    let head_sha = repo.git(&["rev-parse", "refs/heads/feat/prev8-live"]);
    let reg2 = run_json(
        &sb2,
        &[
            "object",
            "register",
            "feat/prev8-live",
            "--type",
            "branch",
            "--repo",
            &repo_str,
        ],
    );
    let prev8_id = reg2["object"]["id"].as_str().unwrap().to_owned();
    // Create the Git backup ref and delete the local branch directly to simulate a pre-v8 clean.
    let prev8_backup = "refs/brot/backup/1/1";
    repo.git(&["update-ref", prev8_backup, &head_sha]);
    repo.git(&["branch", "-D", "feat/prev8-live"]);
    {
        let conn = Connection::open(&sb2.db).unwrap();
        let mid: String = conn
            .query_row("SELECT value FROM meta WHERE key = 'machine_id'", [], |r| {
                r.get(0)
            })
            .unwrap();
        conn.execute(
            "UPDATE objects SET status = 'cleaned', ledger_state = 'disposed', \
               observed_state = 'absent', observed_confidence = 'verified', \
               updated_at = '2020-01-01T00:00:00.000Z' WHERE id = 1",
            [],
        )
        .unwrap();
        let detail = serde_json::json!({
            "mode": "backup-ref",
            "effects": [{
                "effect": "GitBranchDeleteLocal",
                "detail": {
                    "backup_ref": prev8_backup,
                    "sha": head_sha,
                }
            }]
        })
        .to_string();
        conn.execute(
            "INSERT INTO action_log (ts, action, object_id, session_id, harness, trust, \
               hostname, machine_id, os_user, brot_version, detail) \
             VALUES ('2020-01-01T00:00:00.000Z', 'clean', 1, NULL, NULL, 'human', \
               'h', ?1, 'u', '0.7.0', ?2)",
            rusqlite::params![mid, detail],
        )
        .unwrap();
    }
    // `db prune` MUST protect the genuine pre-v8 branch backup!
    let prune2 = run_json(
        &sb2,
        &["db", "prune", "--cleaned-before", "2999-01-01", "--yes"],
    );
    assert!(
        prune2["prune"]["objects"].as_array().unwrap().is_empty(),
        "db prune must protect unpurged pre-v8 branch backup: {prune2}"
    );
    // And `object restore` materializes a backup_refs row and restores the branch in Git!
    agent_cmd(&sb2, &["object", "restore", &prev8_id])
        .assert()
        .success();
    assert_eq!(
        repo.git(&["rev-parse", "refs/heads/feat/prev8-live"]),
        head_sha
    );
    let conn2 = Connection::open(&sb2.db).unwrap();
    let materialized: i64 = conn2
        .query_row(
            "SELECT COUNT(*) FROM backup_refs WHERE object_id = 1 AND state = 'restored'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(materialized, 1, "Phase R1 must materialize backup_refs row");
}

/// ADR-0001 §2.3.2: `doctor --discover` uses live `object_by_locator`, so a
/// recreated branch (whose prior `ObjectId` is `cleaned`) and a recreated
/// worktree (whose prior `ObjectId` is `quarantined`) are both cleanly
/// discovered as untracked candidates.
#[test]
fn l1b_e2e_doctor_discover_recreated_branch_and_worktree_after_quarantine_or_clean() {
    let sb = Sandbox::new("l1b-e2e-discover");
    let repo = Repo::init("l1b-discover-repo");
    repo.add_bare_remote("origin");
    repo.push("origin", "main");
    let repo_str = repo.path.to_str().unwrap().to_owned();

    // 1. Register and clean branch `feat/disc-b` (`backup-ref` -> `cleaned`).
    repo.git(&["branch", "feat/disc-b"]);
    repo.push("origin", "feat/disc-b");
    let rb = run_json(
        &sb,
        &[
            "object",
            "register",
            "feat/disc-b",
            "--type",
            "branch",
            "--repo",
            &repo_str,
        ],
    );
    let bid = rb["object"]["id"].as_str().unwrap().to_owned();
    agent_cmd(
        &sb,
        &["object", "clean", &bid, "--mode", "backup-ref", "--yes"],
    )
    .assert()
    .success();

    // 2. Register and archive worktree `wt-disc` (`archive` -> `quarantined`).
    let wt_path = sb.dir.join("wt-disc");
    let wt_str = wt_path.to_str().unwrap().to_owned();
    repo.git(&["worktree", "add", "--detach", &wt_str, "HEAD"]);
    let rwt = run_json(
        &sb,
        &[
            "object", "register", &wt_str, "--type", "worktree", "--repo", &repo_str,
        ],
    );
    let wtid = rwt["object"]["id"].as_str().unwrap().to_owned();
    agent_cmd(
        &sb,
        &["object", "clean", &wtid, "--mode", "archive", "--yes"],
    )
    .assert()
    .success();
    assert!(!wt_path.exists());

    // 3. Recreate BOTH the branch and the worktree at their original locators!
    repo.git(&["branch", "feat/disc-b"]);
    repo.git(&["worktree", "add", "--detach", &wt_str, "HEAD"]);

    // 4. `brot doctor --discover` inside the repo discovers BOTH recreated candidates!
    let out = sb
        .cmd_in(Some(&repo.path))
        .env("CODEX_THREAD_ID", "l1b-test-agent")
        .args(["doctor", "--discover", "-o", "json"])
        .assert()
        .success();
    let disc: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    let text = serde_json::to_string(&disc).unwrap();
    assert!(
        text.contains("feat/disc-b"),
        "doctor --discover must discover recreated branch whose prior row is cleaned: {text}"
    );
    assert!(
        text.contains("wt-disc"),
        "doctor --discover must discover recreated worktree whose prior row is quarantined: {text}"
    );
}

/// ADR-0001 §2.3.3: Real-Git crash recovery via `brot doctor --fix` for:
/// - Worktree archive restoring: intact archive + absent wt -> rollback to `quarantined`
///   without bumping `lifetime`; partial wt present -> fail closed (`interrupted-restore`).
/// - Worktree backup-ref restoring: absent wt -> rollback to `disposed`; complete wt +
///   private ref at exact SHAs -> complete (`backup-ref-restore-completed`).
/// - Local branch restoring: absent branch + intact backup -> rollback to `disposed`;
///   branch at exact SHA -> complete; divergent SHA -> fail closed (`interrupted-restore`).
#[test]
fn l1b_e2e_git_restoring_crash_recovery_variants() {
    let sb = Sandbox::new("l1b-e2e-git-rec");
    let repo = Repo::init("l1b-git-rec-repo");
    repo.add_bare_remote("origin");
    repo.push("origin", "main");
    let repo_str = repo.path.to_str().unwrap().to_owned();

    // --- A. Local branch restoring: rollback -> complete -> divergent fail-closed ---
    repo.git(&["branch", "feat/rec-branch"]);
    repo.push("origin", "feat/rec-branch");
    let branch_sha = repo.git(&["rev-parse", "refs/heads/feat/rec-branch"]);
    let rb = run_json(
        &sb,
        &[
            "object",
            "register",
            "feat/rec-branch",
            "--type",
            "branch",
            "--repo",
            &repo_str,
        ],
    );
    let bid = rb["object"]["id"].as_str().unwrap().to_owned();
    let bnum: i64 = bid.strip_prefix("obj_").unwrap().parse().unwrap();
    agent_cmd(
        &sb,
        &["object", "clean", &bid, "--mode", "backup-ref", "--yes"],
    )
    .assert()
    .success();

    let set_restoring_bref = |db: &std::path::Path, obj_num: i64| {
        let conn = Connection::open(db).unwrap();
        conn.execute(
            "UPDATE backup_refs SET restore_started_at = '2026-12-20T00:00:00.000Z' \
             WHERE object_id = ?1 AND state = 'held'",
            [obj_num],
        )
        .unwrap();
        conn.execute(
            "UPDATE objects SET ledger_state = 'restoring', status = 'cleaning', \
               observed_state = 'unknown', observed_confidence = NULL WHERE id = ?1",
            [obj_num],
        )
        .unwrap();
    };
    let get_lifetime = |db: &std::path::Path, obj_num: i64| -> i64 {
        Connection::open(db)
            .unwrap()
            .query_row(
                "SELECT lifetime FROM objects WHERE id = ?1",
                [obj_num],
                |r| r.get(0),
            )
            .unwrap()
    };

    // A1: branch absent, backup intact -> rollback to disposed without bumping lifetime.
    let life_b = get_lifetime(&sb.db, bnum);
    set_restoring_bref(&sb.db, bnum);
    // Calling `object restore` while restoring MUST refuse BROT509 naming doctor --fix.
    let r_refused = agent_cmd(&sb, &["object", "restore", &bid])
        .assert()
        .code(5);
    let r_err = String::from_utf8_lossy(&r_refused.get_output().stderr);
    assert!(
        r_err.contains("BROT509") && r_err.contains("doctor --fix"),
        "{r_err}"
    );
    let doc_rb = run_json(&sb, &["doctor", "--fix", "--object", &bid]);
    assert_eq!(
        doc_rb["doctor"]["recovery"][0]["action"],
        "backup-ref-restore-rolled-back"
    );
    assert_eq!(get_lifetime(&sb.db, bnum), life_b);
    assert_eq!(
        run_json(&sb, &["object", "view", &bid])["object"]["status"],
        "cleaned"
    );

    // A2: divergent branch SHA -> fail closed (`interrupted-restore`)!
    std::fs::write(repo.path.join("diverge.txt"), b"x").unwrap();
    repo.git(&["add", "diverge.txt"]);
    repo.git(&["commit", "-m", "diverge"]);
    let other_sha = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["branch", "feat/rec-branch", &other_sha]);
    set_restoring_bref(&sb.db, bnum);
    let doc_div = run_json(&sb, &["doctor", "--fix", "--object", &bid]);
    assert_eq!(
        doc_div["doctor"]["recovery"][0]["action"],
        "interrupted-restore"
    );
    assert_eq!(
        run_json(&sb, &["object", "view", &bid])["object"]["status"],
        "cleaning"
    );

    // A3: branch at exact recorded SHA -> completes restore (`backup-ref-restore-completed`)!
    repo.git(&["branch", "-f", "feat/rec-branch", &branch_sha]);
    let doc_done = run_json(&sb, &["doctor", "--fix", "--object", &bid]);
    assert_eq!(
        doc_done["doctor"]["recovery"][0]["action"],
        "backup-ref-restore-completed"
    );
    assert_eq!(
        run_json(&sb, &["object", "view", &bid])["object"]["status"],
        "active"
    );

    // --- B. Worktree archive restoring: rollback when absent, fail-closed when partial ---
    let wt_arch = sb.dir.join("wt-arch-rec");
    let wt_arch_str = wt_arch.to_str().unwrap().to_owned();
    repo.git(&["worktree", "add", "--detach", &wt_arch_str, &branch_sha]);
    let rwa = run_json(
        &sb,
        &[
            "object",
            "register",
            &wt_arch_str,
            "--type",
            "worktree",
            "--repo",
            &repo_str,
        ],
    );
    let waid = rwa["object"]["id"].as_str().unwrap().to_owned();
    let wanum: i64 = waid.strip_prefix("obj_").unwrap().parse().unwrap();
    agent_cmd(
        &sb,
        &["object", "clean", &waid, "--mode", "archive", "--yes"],
    )
    .assert()
    .success();

    let life_wa = get_lifetime(&sb.db, wanum);
    {
        let conn = Connection::open(&sb.db).unwrap();
        conn.execute(
            "UPDATE quarantine_items SET restore_started_at = '2026-12-20T00:00:00.000Z' \
             WHERE object_id = ?1 AND state = 'held'",
            [wanum],
        )
        .unwrap();
        conn.execute(
            "UPDATE objects SET ledger_state = 'restoring', status = 'cleaning', \
               observed_state = 'unknown', observed_confidence = NULL WHERE id = ?1",
            [wanum],
        )
        .unwrap();
    }
    // B1: partial worktree exists at wt_arch -> MUST fail closed (never auto-finalize on HEAD!).
    repo.git(&["worktree", "add", "--detach", &wt_arch_str, &branch_sha]);
    let doc_wa_stuck = run_json(&sb, &["doctor", "--fix", "--object", &waid]);
    assert_eq!(
        doc_wa_stuck["doctor"]["recovery"][0]["action"],
        "interrupted-restore"
    );
    // B2: operator removes partial worktree -> `doctor --fix` rolls back to `quarantined`!
    repo.git(&["worktree", "remove", "--force", &wt_arch_str]);
    let doc_wa_rb = run_json(&sb, &["doctor", "--fix", "--object", &waid]);
    assert_eq!(
        doc_wa_rb["doctor"]["recovery"][0]["action"],
        "restore-marker-cleared"
    );
    assert_eq!(get_lifetime(&sb.db, wanum), life_wa);
    assert_eq!(
        run_json(&sb, &["object", "view", &waid])["object"]["status"],
        "quarantined"
    );
    // Retry `object restore` succeeds!
    agent_cmd(&sb, &["object", "restore", &waid])
        .assert()
        .success();
    assert!(wt_arch.exists());

    // --- C. Worktree backup-ref restoring: rollback when absent, complete when checkout matches ---
    let wt_bref = sb.dir.join("wt-bref-rec");
    let wt_bref_str = wt_bref.to_str().unwrap().to_owned();
    repo.git(&["worktree", "add", "--detach", &wt_bref_str, &branch_sha]);
    let rwb = run_json(
        &sb,
        &[
            "object",
            "register",
            &wt_bref_str,
            "--type",
            "worktree",
            "--repo",
            &repo_str,
        ],
    );
    let wbid = rwb["object"]["id"].as_str().unwrap().to_owned();
    let wbnum: i64 = wbid.strip_prefix("obj_").unwrap().parse().unwrap();
    agent_cmd(
        &sb,
        &["object", "clean", &wbid, "--mode", "backup-ref", "--yes"],
    )
    .assert()
    .success();

    let life_wb = get_lifetime(&sb.db, wbnum);
    set_restoring_bref(&sb.db, wbnum);
    let doc_wb_rb = run_json(&sb, &["doctor", "--fix", "--object", &wbid]);
    assert_eq!(
        doc_wb_rb["doctor"]["recovery"][0]["action"],
        "backup-ref-restore-rolled-back"
    );
    assert_eq!(get_lifetime(&sb.db, wbnum), life_wb);

    // Simulate interrupted restore AFTER `git worktree add` created clean checkout at exact SHA.
    repo.git(&["worktree", "add", "--detach", &wt_bref_str, &branch_sha]);
    set_restoring_bref(&sb.db, wbnum);
    let doc_wb_done = run_json(&sb, &["doctor", "--fix", "--object", &wbid]);
    assert_eq!(
        doc_wb_done["doctor"]["recovery"][0]["action"],
        "backup-ref-restore-completed"
    );
    assert_eq!(
        run_json(&sb, &["object", "view", &wbid])["object"]["status"],
        "active"
    );
}
