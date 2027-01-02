//! Binary E2E tests for `brot reconcile`, `brot object list --older-than/--past-sla`,
//! `brot doctor` reconcile summaries, `[reconcile]` layering, and detached background
//! reconciliation (`reconcile.mode = background | notify | off`, lock contention,
//! `BROT_RECONCILE_CHILD=1`, and code-only `reconcile.log`).
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]

use std::fs::{self, OpenOptions};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::p05_support as p05;
use crate::support;
use p05::Lab;
use rusqlite::Connection;
use support::repo::git;

fn write_user_config(lab: &Lab, body: &str) {
    let path = lab.sb.dir.join("config/brot/brot_config.toml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn reconcile_lock_path(lab: &Lab) -> PathBuf {
    lab.sb
        .db
        .parent()
        .unwrap()
        .join("locks")
        .join("reconcile.lock")
}

fn reconcile_log_path(lab: &Lab) -> PathBuf {
    lab.sb.dir.join("state/brot/reconcile.log")
}

fn object_status(lab: &Lab, id: &str) -> String {
    let conn = Connection::open(&lab.sb.db).unwrap();
    conn.query_row(
        "SELECT status FROM objects WHERE id = ?1",
        [p05::num(id)],
        |r| r.get(0),
    )
    .unwrap()
}

fn meta_value(lab: &Lab, key: &str) -> Option<String> {
    let conn = Connection::open(&lab.sb.db).unwrap();
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .ok()
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    pred()
}

fn wait_for_reconcile_idle(lab: &Lab) {
    let lock_path = reconcile_lock_path(lab);
    let _ = wait_until(Duration::from_secs(10), || {
        if !lock_path.exists() {
            return true;
        }
        OpenOptions::new()
            .write(true)
            .open(&lock_path)
            .ok()
            .and_then(|f| f.try_lock().ok().map(|()| drop(f)))
            .is_some()
    });
}

#[test]
fn reconcile_cli_dry_run_vs_apply_sla_filters_and_doctor_summary() {
    let lab = Lab::new("reconcile-cli-sla");
    write_user_config(
        &lab,
        "[delete]\nauto-purge = \"off\"\n[reconcile]\nmode = \"off\"\nnetwork = false\n",
    );

    let alive = lab.w.join("alive.txt");
    let gone = lab.w.join("gone.txt");
    fs::write(&alive, "keep me").unwrap();
    fs::write(&gone, "delete me").unwrap();
    let alive_id = lab.register_path(&alive, "file");
    let gone_id = lab.register_path(&gone, "file");
    fs::remove_file(&gone).unwrap();

    // Age `alive` well past the default 14d SLA.
    let conn = Connection::open(&lab.sb.db).unwrap();
    conn.execute(
        "UPDATE objects SET created_at = '2020-01-01T00:00:00.000Z', updated_at = '2020-01-01T00:00:00.000Z' WHERE id = ?1",
        [p05::num(&alive_id)],
    )
    .unwrap();
    drop(conn);

    // 1. Dry-run previews vanished -> gone and alive past SLA, writing nothing.
    let dry = lab
        .ok(&[
            "reconcile",
            "--all",
            "--local-only",
            "--dry-run",
            "-o",
            "json",
        ])
        .json();
    assert_eq!(dry["reconcile"]["dry_run"], true, "{dry}");
    assert_eq!(
        dry["reconcile"]["reconciled_open"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{dry}"
    );
    assert_eq!(
        dry["reconcile"]["reconciled_open"][0]["id"], gone_id,
        "{dry}"
    );
    assert_eq!(dry["reconcile"]["past_sla"], 1, "{dry}");
    assert_eq!(object_status(&lab, &gone_id), "active");
    assert!(meta_value(&lab, "last_reconcile_local_at").is_none());

    // 2. Real run transitions vanished -> gone, keeps alive active, and stamps throttle meta.
    let real = lab
        .ok(&["reconcile", "--all", "--local-only", "-o", "json"])
        .json();
    assert_eq!(real["reconcile"]["dry_run"], false, "{real}");
    assert_eq!(real["reconcile"]["reconciled_open"][0]["id"], gone_id);
    assert_eq!(
        real["reconcile"]["reconciled_open"][0]["new_status"],
        "gone"
    );
    assert_eq!(
        real["reconcile"]["reconciled_open"][0]["missed_hook_candidate"],
        true
    );
    assert_eq!(real["reconcile"]["open_confirmed_alive"], 1);
    assert_eq!(real["reconcile"]["past_sla"], 1);
    assert_eq!(object_status(&lab, &gone_id), "gone");
    assert_eq!(object_status(&lab, &alive_id), "active");
    assert!(meta_value(&lab, "last_reconcile_local_at").is_some());
    assert!(meta_value(&lab, "last_reconcile_network_at").is_none());

    // 3. `brot object list --older-than` and `--past-sla` return the aged item.
    assert_eq!(
        lab.ok(&[
            "object",
            "list",
            "--all",
            "--older-than",
            "30d",
            "-o",
            "name"
        ])
        .stdout
        .trim(),
        alive_id
    );
    assert_eq!(
        lab.ok(&["object", "list", "--all", "--past-sla", "-o", "name"])
            .stdout
            .trim(),
        alive_id
    );
    assert_eq!(
        lab.ok(&[
            "object",
            "list",
            "--all",
            "--older-than",
            "99999d",
            "-o",
            "name"
        ])
        .stdout
        .trim(),
        ""
    );

    // 4. `brot doctor` reports reconcile summary in JSON and table without network calls.
    let doc_json = lab.ok(&["doctor", "--all", "-o", "json"]).json();
    assert_eq!(doc_json["doctor"]["reconcile"]["past_sla"], 1, "{doc_json}");
    assert!(
        doc_json["doctor"]["reconcile"]["last_local_reconcile_at"].is_string(),
        "{doc_json}"
    );
    let doc_table = lab.ok(&["doctor", "--all"]);
    assert!(
        doc_table
            .stdout
            .contains("reconcile (machine-wide): 1 past SLA"),
        "{}",
        doc_table.stdout
    );
    assert!(
        doc_table.stdout.contains(
            "to do: run 'brot reconcile --all' to verify closes and inspect past-SLA objects"
        ),
        "{}",
        doc_table.stdout
    );

    // 5. `brot reconcile --dry-run` against a missing DB creates NO database file,
    //    and invalid `--older-than` fails BROT201 without creating a DB either.
    let missing_db = lab.sb.dir.join("dry-run-no-create/brot.db");
    let dry_missing = lab.run_env(
        &[
            "reconcile",
            "--all",
            "--local-only",
            "--dry-run",
            "-o",
            "json",
        ],
        &[("BROT_DB", missing_db.to_str().unwrap())],
    );
    assert_eq!(dry_missing.code, Some(0), "{}", dry_missing.text());
    assert!(
        !missing_db.exists(),
        "reconcile --dry-run must never create a missing database"
    );
    let bad_dur = lab.run_env(
        &["reconcile", "--older-than", "not-a-dur"],
        &[("BROT_DB", missing_db.to_str().unwrap())],
    );
    assert_eq!(bad_dur.code, Some(2), "{}", bad_dur.text());
    assert!(
        !missing_db.exists(),
        "invalid --older-than must fail before creating a database"
    );

    // 6. `brot doctor --fix --all` recomputes `doctor.reconcile.past_sla` AFTER applying fixes.
    let gone2 = lab.w.join("gone2.txt");
    fs::write(&gone2, "bye").unwrap();
    let gone2_id = lab.register_path(&gone2, "file");
    fs::remove_file(&gone2).unwrap();
    let conn = Connection::open(&lab.sb.db).unwrap();
    conn.execute(
        "UPDATE objects SET created_at = '2020-01-01T00:00:00.000Z' WHERE id = ?1",
        [p05::num(&gone2_id)],
    )
    .unwrap();
    drop(conn);
    let fix_doc = lab.ok(&["doctor", "--fix", "--all", "-o", "json"]).json();
    assert_eq!(
        fix_doc["doctor"]["reconcile"]["past_sla"], 1,
        "doctor --fix must report post-fix past_sla count (1, not pre-fix 2): {fix_doc}"
    );
}

#[test]
fn background_reconcile_modes_locks_notify_hooks_and_child_guards() {
    let lab = Lab::new("reconcile-bg-modes");
    write_user_config(
        &lab,
        "[delete]\nauto-purge = \"off\"\n[reconcile]\nmode = \"off\"\nnetwork = false\n",
    );

    let stale = lab.w.join("stale.txt");
    fs::write(&stale, "stale").unwrap();
    let id = lab.register_path(&stale, "file");
    fs::remove_file(&stale).unwrap();

    // Backdate creation + status_checked_at so it is both stale and past SLA.
    let conn = Connection::open(&lab.sb.db).unwrap();
    conn.execute(
        "UPDATE objects SET created_at = '2020-01-01T00:00:00.000Z', status_checked_at = '2020-01-01T00:00:00.000Z' WHERE id = ?1",
        [p05::num(&id)],
    )
    .unwrap();
    drop(conn);

    // 1. `off` mode does nothing.
    let off = lab.ok(&["object", "list", "--all", "--json"]);
    assert!(off.stderr.is_empty(), "{}", off.text());
    assert_eq!(object_status(&lab, &id), "active");
    assert!(!reconcile_lock_path(&lab).exists());

    // 2. `notify` with default `notify-when-non-tty = false` stays silent when piped.
    write_user_config(
        &lab,
        "[delete]\nauto-purge = \"off\"\n[reconcile]\nmode = \"notify\"\nnetwork = false\n",
    );
    let silent = lab.ok(&["object", "list", "--all", "--json"]);
    assert!(silent.stderr.is_empty(), "{}", silent.text());
    let _ = silent.json();

    // 3. `notify` with `notify-when-non-tty = true` prints valid JSON on stdout + 1 stderr line.
    write_user_config(
        &lab,
        "[delete]\nauto-purge = \"off\"\n[reconcile]\nmode = \"notify\"\nnotify-when-non-tty = true\nnetwork = false\n",
    );
    let notified = lab.ok(&["object", "list", "--all", "--json"]);
    let _ = notified.json();
    let lines: Vec<&str> = notified.stderr.lines().collect();
    assert_eq!(lines.len(), 1, "{}", notified.text());
    assert!(
        lines[0].contains("note: reconcile has 1 open object past SLA")
            && lines[0].contains("brot reconcile --all"),
        "{}",
        lines[0]
    );
    assert_eq!(object_status(&lab, &id), "active");

    // 4. `--quiet` and `brot reconcile --dry-run` suppress the notify line.
    let quiet = lab.ok(&["-q", "object", "list", "--all", "--json"]);
    assert!(quiet.stderr.is_empty(), "{}", quiet.text());
    let dry = lab.ok(&["reconcile", "--all", "--local-only", "--dry-run"]);
    assert!(dry.stderr.is_empty(), "{}", dry.text());

    // 5. `brot hook` tool paths emit zero stderr and never spawn background reconcile.
    let payload = r#"{"session_id":"rec-hook-s1","cwd":"/tmp","tool_name":"Bash","tool_input":{"command":"ls"}}"#;
    for cfg in [
        "[delete]\nauto-purge = \"off\"\n[reconcile]\nmode = \"notify\"\nnotify-when-non-tty = true\nnetwork = false\n",
        "[delete]\nauto-purge = \"off\"\n[reconcile]\nmode = \"background\"\nnetwork = false\n",
    ] {
        write_user_config(&lab, cfg);
        for event in ["pre-tool", "post-tool-use"] {
            let out = lab
                .sb
                .cmd(&["hook", "claude-code", event])
                .write_stdin(payload)
                .output()
                .unwrap();
            assert!(out.status.success());
            assert!(
                out.stderr.is_empty(),
                "hook {event} wrote stderr: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(object_status(&lab, &id), "active");
    }

    // 6. Lock contention skips pile-up in `on-write` (alias `background`) mode,
    //    and read-only commands never spawn background reconcile even unlocked.
    write_user_config(
        &lab,
        "[delete]\nauto-purge = \"off\"\n[reconcile]\nmode = \"background\"\nnetwork = false\n",
    );
    let lock_path = reconcile_lock_path(&lab);
    fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
    let held_lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .unwrap();
    held_lock.try_lock().unwrap();
    let locked_out = lab.ok(&[
        "object",
        "note",
        &id,
        "--text",
        "locked-reconcile",
        "--json",
    ]);
    assert!(locked_out.stderr.is_empty(), "{}", locked_out.text());
    let _ = locked_out.json();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        object_status(&lab, &id),
        "active",
        "lock contention must prevent spawning a second background reconcile"
    );
    drop(held_lock);

    let ro = lab.ok(&["object", "list", "--all", "--json"]);
    assert!(ro.stderr.is_empty(), "{}", ro.text());
    let _ = ro.json();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        object_status(&lab, &id),
        "active",
        "read-only object list must never spawn background reconcile"
    );

    // 7. Releasing lock lets an eligible write CLI command spawn detached reconcile and sync DB.
    let trigger = lab.ok(&[
        "object",
        "note",
        &id,
        "--text",
        "trigger-reconcile",
        "--json",
    ]);
    assert!(trigger.stderr.is_empty(), "{}", trigger.text());
    let _ = trigger.json();
    let reconciled = wait_until(Duration::from_secs(10), || {
        object_status(&lab, &id) == "gone" && meta_value(&lab, "last_reconcile_local_at").is_some()
    });
    wait_for_reconcile_idle(&lab);
    assert!(reconciled, "on-write reconcile should mark stale.txt gone");
    let credited: Option<i64> = Connection::open(&lab.sb.db)
        .unwrap()
        .query_row(
            "SELECT session_id FROM action_log WHERE object_id = ?1 ORDER BY id DESC LIMIT 1",
            [p05::num(&id)],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        credited, None,
        "the background child must not act for the session that started it"
    );

    // 8. Child with missing DB creates nothing and logs path-free line to reconcile.log.
    let missing_db = lab.sb.dir.join("never-created/missing.db");
    let out = lab.run_env(
        &["reconcile", "--background", "--all"],
        &[
            ("BROT_RECONCILE_CHILD", "1"),
            ("BROT_DB", missing_db.to_str().unwrap()),
        ],
    );
    assert_eq!(out.code, Some(0), "{}", out.text());
    assert!(!missing_db.exists(), "child must never create missing DB");
    let log_text = fs::read_to_string(reconcile_log_path(&lab)).unwrap();
    assert!(
        log_text.contains("background reconcile skipped: no database at the target path"),
        "{log_text}"
    );
    assert!(
        !log_text.contains("never-created") && !log_text.contains("missing.db"),
        "reconcile.log must never leak paths: {log_text}"
    );

    // 9. Child hitting config error logs only error code (`BROT203`), no paths.
    let bad_cfg = lab.sb.dir.join("secret-reconcile-dir/bad.toml");
    fs::create_dir_all(bad_cfg.parent().unwrap()).unwrap();
    fs::write(&bad_cfg, "[reconcile]\nmode = \"bogus\"\n").unwrap();
    let out = lab.run_env(
        &["reconcile", "--background", "--all"],
        &[
            ("BROT_RECONCILE_CHILD", "1"),
            ("BROT_CONFIG", bad_cfg.to_str().unwrap()),
        ],
    );
    assert_eq!(out.code, Some(2), "{}", out.text());
    let log_text = fs::read_to_string(reconcile_log_path(&lab)).unwrap();
    assert!(
        log_text.contains("background reconcile failed: BROT203"),
        "{log_text}"
    );
    assert!(
        !log_text.contains("secret-reconcile-dir"),
        "reconcile.log must log code only, no config path: {log_text}"
    );
}

#[test]
fn project_config_reconcile_layering_and_sla_tightening() {
    let lab = Lab::new("reconcile-layering");
    write_user_config(
        &lab,
        "[delete]\nauto-purge = \"off\"\n[reconcile]\nmode = \"off\"\nsla = \"14d\"\n",
    );

    let repo = lab.w.join("proj-repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    let proj_cfg = repo.join(".brot/brot_config.toml");
    fs::create_dir_all(proj_cfg.parent().unwrap()).unwrap();

    // Tightening global SLA and per-type SLA is allowed.
    fs::write(
        &proj_cfg,
        "[reconcile]\nsla = \"7d\"\n[reconcile.sla-by-type]\nworktree = \"2d\"\n",
    )
    .unwrap();
    let out = lab
        .sb
        .cmd(&["config", "view", "--show-origin", "-o", "json"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "tightening SLA in project config must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["config"]["reconcile"]["sla"], "7d", "{doc}");
    assert_eq!(
        doc["config"]["reconcile"]["sla_by_type"]["worktree"], "2d",
        "{doc}"
    );
    assert_eq!(
        doc["config"]["origins"]["reconcile.sla"]["layer"], "project",
        "{doc}"
    );
    assert_eq!(
        doc["config"]["origins"]["reconcile.sla-by-type.worktree"]["layer"], "project",
        "{doc}"
    );

    // Loosening SLA or setting runner/network knobs in project config fails with BROT203.
    for bad in [
        "[reconcile]\nsla = \"30d\"\n",
        "[reconcile]\nsla = \"off\"\n",
        "[reconcile]\nnetwork = false\n",
        "[reconcile]\nmode = \"off\"\n",
        "[reconcile]\nlocal-interval = \"1h\"\n",
    ] {
        fs::write(&proj_cfg, bad).unwrap();
        let out = lab
            .sb
            .cmd(&["config", "validate", "-o", "json"])
            .current_dir(&repo)
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(2),
            "project config should refuse `{bad}` with exit 2: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("BROT203"),
            "expected BROT203 for `{bad}`: {err}"
        );
    }
}
