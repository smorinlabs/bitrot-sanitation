//! P29 end-to-end tests (`P29-TS02`–`P29-TS05`):
//! - Real file, directory (with hard-link dedup), and worktree archive capture
//!   record exact `size_bytes` in SQLite and `quarantine list -o json`.
//! - Manual `quarantine purge` enforces oldest-first size-cap eviction
//!   (evicting worktree archive + linked `refs/brot/backup/…` together while
//!   leaving standalone `backup_refs` to expire on retention) and lets
//!   `--older-than` override to age-only selection.
//! - Opportunistic detached background auto-purge runs on normal CLI commands,
//!   leaves stdout/stderr clean, deduplicates via `<db-dir>/locks/auto-purge.lock`,
//!   honors `BROT_AUTO_PURGE_CHILD=1`, never creates a missing DB, logs error
//!   codes only (no paths) to `auto-purge.log`, and stays idle under `off`.
//! - `notify` mode prints one concise line to `stderr` only (respecting
//!   `notify-when-non-tty` and `--quiet`), stays silent on `quarantine purge`,
//!   and `brot hook` tool paths emit zero `stderr` and trigger zero purges.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::p05_support as p05;
use crate::support;

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use p05::Lab;
use rusqlite::Connection;
use support::repo::git;

fn write_user_config(lab: &Lab, body: &str) {
    let path = lab.sb.dir.join("config/brot/brot_config.toml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn auto_purge_lock_path(lab: &Lab) -> PathBuf {
    lab.sb
        .db
        .parent()
        .unwrap()
        .join("locks")
        .join("auto-purge.lock")
}

fn auto_purge_log_path(lab: &Lab) -> PathBuf {
    lab.sb.dir.join("state/brot/auto-purge.log")
}

fn ref_exists(repo: &Path, full_ref: &str) -> bool {
    support::repo::git_cmd(repo)
        .args(["show-ref", "--verify", "--quiet", full_ref])
        .status()
        .unwrap()
        .success()
}

fn init_repo(label: &str) -> (support::TempDirGuard, PathBuf) {
    const PLACEHOLDER: &str = "__BROT_P29_ORIGIN__";
    let template = support::acquire_template_dir("p29-auto-purge-repo-v1", |staging| {
        git(
            staging,
            &["init", "-q", "--bare", "-b", "main", "origin.git"],
        );
        git(staging, &["clone", "-q", "origin.git", "repo"]);
        let repo = staging.join("repo");
        fs::write(repo.join("base.txt"), "base\n").unwrap();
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
    (root, repo)
}

fn held_objects(lab: &Lab) -> Vec<i64> {
    let conn = Connection::open(&lab.sb.db).unwrap();
    let mut stmt = conn
        .prepare("SELECT object_id FROM quarantine_items WHERE state = 'held' ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn held_backup_ref_objects(lab: &Lab) -> Vec<i64> {
    let conn = Connection::open(&lab.sb.db).unwrap();
    let mut stmt = conn
        .prepare("SELECT object_id FROM backup_refs WHERE state = 'held' ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The sessions that purges of `id` are credited to.
fn purge_sessions(lab: &Lab, id: &str) -> Vec<Option<i64>> {
    let conn = Connection::open(&lab.sb.db).unwrap();
    let mut stmt = conn
        .prepare("SELECT session_id FROM action_log WHERE action = 'purge' AND object_id = ?1")
        .unwrap();
    stmt.query_map([p05::num(id)], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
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

/// Wait until the background auto-purge lock is released (so no detached child
/// keeps touching the temp sandbox after the test exits).
fn wait_for_auto_purge_idle(lab: &Lab) {
    let lock_path = auto_purge_lock_path(lab);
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

/// P29-TS02: real file, directory (with hard link), and worktree archive cleans
/// record exact `size_bytes` in SQLite and `brot quarantine list -o json`.
#[test]
fn p29_ts02_real_file_dir_and_worktree_archive_record_size_bytes() {
    let lab = Lab::new("p29-ts02-size");
    write_user_config(&lab, "[delete]\nauto-purge = \"off\"\n");

    // 1. Single file: 321 bytes.
    let f = lab.w.join("f.bin");
    fs::write(&f, vec![b'a'; 321]).unwrap();
    let f_id = lab.register_path(&f, "file");
    lab.ok(&["object", "clean", &f_id, "--yes"]);

    // 2. Directory with two files and one hard link: deduplicated size = 400 + 150 = 550 bytes.
    let d = lab.w.join("tree");
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("a.bin"), vec![b'b'; 400]).unwrap();
    fs::write(d.join("b.bin"), vec![b'c'; 150]).unwrap();
    fs::hard_link(d.join("a.bin"), d.join("a-link.bin")).unwrap();
    let d_id = lab.register_path(&d, "directory");
    lab.ok(&["object", "clean", &d_id, "--yes"]);

    // 3. Linked worktree (default `archive` mode): bundle size > 0 matches manifest.json bytes.
    let (_root, repo) = init_repo("p29-ts02-wt");
    let wt = lab.w.join("wt-clean");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat-size",
            wt.to_str().unwrap(),
            "origin/main",
        ],
    );
    let wt_id = lab.register_path(&wt, "worktree");
    lab.ok(&["object", "clean", &wt_id, "--yes"]);

    let list = lab.ok(&["quarantine", "list", "-o", "json"]).json();
    let held = list["held"].as_array().unwrap();
    assert_eq!(held.len(), 3, "{list}");

    let size_of = |id: &str| {
        held.iter()
            .find(|h| h["object"] == id)
            .and_then(|h| h["size_bytes"].as_i64())
    };
    assert_eq!(size_of(&f_id), Some(321));
    assert_eq!(size_of(&d_id), Some(550));
    let wt_size = size_of(&wt_id).expect("worktree archive size_bytes recorded");
    assert!(
        wt_size > 0,
        "worktree archive bundle must have positive size_bytes"
    );

    // Confirm exact match with manifest.json on disk for the clean worktree archive.
    let wt_qpath = held.iter().find(|h| h["object"] == wt_id).unwrap()["quarantine_path"]
        .as_str()
        .unwrap();
    let manifest_len = fs::metadata(Path::new(wt_qpath).join("manifest.json"))
        .unwrap()
        .len();
    assert_eq!(wt_size as u64, manifest_len);
}

/// P29-TS03: manual `quarantine purge` enforces `delete.quarantine-max-size`
/// oldest-first (removing worktree archive + linked backup ref together while
/// sparing standalone backup refs until retention), and `--older-than`
/// overrides to age-only selection.
#[test]
fn p29_ts03_manual_purge_evicts_oldest_first_and_respects_older_than() {
    let lab = Lab::new("p29-ts03-evict");
    write_user_config(
        &lab,
        "[delete]\nauto-purge = \"off\"\nquarantine-max-size = \"500B\"\n",
    );

    let (_root, repo) = init_repo("p29-ts03-git");
    let repo_s = repo.to_str().unwrap();

    // 1. Standalone local branch backup ref (fresh -> must NOT be evicted by size cap).
    git(&repo, &["branch", "feat-keep", "main"]);
    let br_id = lab.register("feat-keep", "branch", &["--repo", repo_s]);
    let br_ref = format!("refs/brot/backup/{}/1", p05::num(&br_id));
    lab.ok(&["object", "clean", &br_id, "--yes"]);
    assert!(ref_exists(&repo, &br_ref));

    // 2. Worktree archive (oldest held quarantine item) + 2 files of 300B each.
    let wt = lab.w.join("wt-evict");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat-wt",
            wt.to_str().unwrap(),
            "origin/main",
        ],
    );
    let wt_id = lab.register_path(&wt, "worktree");
    let wt_ref = format!("refs/brot/backup/{}/1", p05::num(&wt_id));
    lab.ok(&["object", "clean", &wt_id, "--yes"]);
    assert!(ref_exists(&repo, &wt_ref));

    let f1 = lab.w.join("f1.bin");
    let f2 = lab.w.join("f2.bin");
    fs::write(&f1, vec![b'1'; 300]).unwrap();
    fs::write(&f2, vec![b'2'; 300]).unwrap();
    let id1 = lab.register_path(&f1, "file");
    let id2 = lab.register_path(&f2, "file");
    lab.ok(&["object", "clean", &id1, "--yes"]);
    lab.ok(&["object", "clean", &id2, "--yes"]);

    // Order moved_at deterministically: wt < f1 < f2 (all within 14d retention).
    let conn = Connection::open(&lab.sb.db).unwrap();
    conn.execute(
        "UPDATE quarantine_items SET moved_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-3 hours') WHERE object_id = ?1",
        [p05::num(&wt_id)],
    )
    .unwrap();
    conn.execute(
        "UPDATE quarantine_items SET moved_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 hours') WHERE object_id = ?1",
        [p05::num(&id1)],
    )
    .unwrap();
    conn.execute(
        "UPDATE quarantine_items SET moved_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 hour') WHERE object_id = ?1",
        [p05::num(&id2)],
    )
    .unwrap();
    drop(conn);

    // Explicit `--older-than 14d --dry-run` overrides size-cap eviction -> nothing selected.
    let age_only = lab
        .ok(&[
            "quarantine",
            "purge",
            "--older-than",
            "14d",
            "--dry-run",
            "-o",
            "json",
        ])
        .json();
    assert!(
        age_only["purge"]["purged"].as_array().unwrap().is_empty(),
        "{age_only}"
    );

    // Default `quarantine purge --dry-run` uses 500B cap:
    // total = wt(>0) + 300 + 300 > 500 -> evicts wt AND id1, leaving id2 (300B <= 500B).
    let dry = lab
        .ok(&["quarantine", "purge", "--dry-run", "-o", "json"])
        .json();
    let dry_ids: Vec<&str> = dry["purge"]["purged"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["object"].as_str().unwrap())
        .collect();
    assert_eq!(dry_ids, [wt_id.as_str(), id1.as_str()], "{dry}");

    // Real purge removes wt (and its linked backup ref!) + id1, keeping id2 and br_ref.
    lab.ok(&["quarantine", "purge", "--yes"]);
    assert_eq!(held_objects(&lab), [p05::num(&id2)]);
    assert!(
        !ref_exists(&repo, &wt_ref),
        "linked worktree backup ref must be removed with evicted archive"
    );
    assert!(
        ref_exists(&repo, &br_ref),
        "standalone fresh backup ref must stay until retention expires"
    );
    assert_eq!(held_backup_ref_objects(&lab), [p05::num(&br_id)]);
}

/// P29-TS04: opportunistic detached background auto-purge clears expired and
/// over-cap quarantine items on a normal CLI command without altering stdout
/// or stderr.
#[test]
fn p29_ts04_background_auto_purge_clears_over_cap_and_expired_without_blocking() {
    let lab = Lab::new("p29-ts04-bg");
    // Seed with auto-purge off first so we control exact starting state.
    write_user_config(
        &lab,
        "[delete]\nauto-purge = \"off\"\nquarantine-max-size = \"250B\"\n",
    );

    let f_exp = lab.w.join("expired.bin");
    let f_old = lab.w.join("old.bin");
    let f_new = lab.w.join("new.bin");
    fs::write(&f_exp, vec![b'e'; 100]).unwrap();
    fs::write(&f_old, vec![b'o'; 200]).unwrap();
    fs::write(&f_new, vec![b'n'; 200]).unwrap();
    let id_exp = lab.register_path(&f_exp, "file");
    let id_old = lab.register_path(&f_old, "file");
    let id_new = lab.register_path(&f_new, "file");
    lab.ok(&["object", "clean", &id_exp, "--yes"]);
    lab.ok(&["object", "clean", &id_old, "--yes"]);
    lab.ok(&["object", "clean", &id_new, "--yes"]);

    let conn = Connection::open(&lab.sb.db).unwrap();
    conn.execute(
        "UPDATE quarantine_items SET moved_at = '2020-01-01T00:00:00.000Z' WHERE object_id = ?1",
        [p05::num(&id_exp)],
    )
    .unwrap();
    conn.execute(
        "UPDATE quarantine_items SET moved_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-2 hours') WHERE object_id = ?1",
        [p05::num(&id_old)],
    )
    .unwrap();
    conn.execute(
        "UPDATE quarantine_items SET moved_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now', '-1 hour') WHERE object_id = ?1",
        [p05::num(&id_new)],
    )
    .unwrap();
    drop(conn);

    // Enable opt-in `on-write` (via legacy alias `background`) auto-purge with
    // 250B cap: read-only commands must NEVER spawn background work, while an
    // explicit write command spawns the detached purge.
    write_user_config(
        &lab,
        "[delete]\nauto-purge = \"background\"\nquarantine-max-size = \"250B\"\n",
    );
    let ro = lab.ok(&["object", "list", "--all", "--json"]);
    assert!(
        ro.stderr.is_empty(),
        "read-only command must keep stderr empty: {}",
        ro.text()
    );
    let _ = ro.json();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        held_objects(&lab),
        [p05::num(&id_exp), p05::num(&id_old), p05::num(&id_new)],
        "read-only object list must never spawn background auto-purge"
    );

    let out = lab.ok(&[
        "object",
        "note",
        &id_new,
        "--text",
        "trigger-purge",
        "--json",
    ]);
    assert!(
        out.stderr.is_empty(),
        "on-write auto-purge must keep stderr empty: {}",
        out.text()
    );
    // stdout must be clean valid JSON.
    let _ = out.json();

    let done = wait_until(Duration::from_secs(10), || {
        held_objects(&lab) == [p05::num(&id_new)]
    });
    wait_for_auto_purge_idle(&lab);
    assert!(
        done,
        "expected on-write auto-purge to leave only {id_new}, held={:?}",
        held_objects(&lab)
    );
    assert_eq!(
        purge_sessions(&lab, &id_old),
        [None],
        "the background child must not act for the session that started it"
    );
}

/// P29-TS04: `<db-dir>/locks/auto-purge.lock` prevents concurrent pile-up,
/// `BROT_AUTO_PURGE_CHILD=1` prevents recursion / never creates a missing DB /
/// logs error codes only (no paths) to `auto-purge.log`, and `off` spawns nothing.
#[test]
fn p29_ts04_lock_prevents_pileup_recursion_guard_missing_db_and_off_mode() {
    let lab = Lab::new("p29-ts04-lock");
    write_user_config(&lab, "[delete]\nauto-purge = \"off\"\n");

    let f = lab.w.join("old.bin");
    fs::write(&f, vec![b'x'; 100]).unwrap();
    let id = lab.register_path(&f, "file");
    lab.ok(&["object", "clean", &id, "--yes"]);
    let conn = Connection::open(&lab.sb.db).unwrap();
    conn.execute(
        "UPDATE quarantine_items SET moved_at = '2020-01-01T00:00:00.000Z' WHERE object_id = ?1",
        [p05::num(&id)],
    )
    .unwrap();
    drop(conn);

    // 1. With `auto-purge = "off"`, a write command never purges.
    lab.ok(&["object", "note", &id, "--text", "off-check"]);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(held_objects(&lab), [p05::num(&id)]);

    // 2. Enable `on-write` (via `background` alias), but hold
    //    `<db-dir>/locks/auto-purge.lock` exclusively.
    write_user_config(&lab, "[delete]\nauto-purge = \"background\"\n");
    let lock_path = auto_purge_lock_path(&lab);
    fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
    let held_lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .unwrap();
    held_lock.try_lock().unwrap();

    lab.ok(&["object", "note", &id, "--text", "locked-check"]);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        held_objects(&lab),
        [p05::num(&id)],
        "no child may spawn while auto-purge.lock is held"
    );

    // 3. Recursion guard: `BROT_AUTO_PURGE_CHILD=1` on a write command never spawns,
    //    and a read-only command never spawns even without the guard.
    drop(held_lock);
    let out = lab.run_env(
        &["object", "note", &id, "--text", "child-guard-check"],
        &[("BROT_AUTO_PURGE_CHILD", "1")],
    );
    assert_eq!(out.code, Some(0), "{}", out.text());
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        held_objects(&lab),
        [p05::num(&id)],
        "BROT_AUTO_PURGE_CHILD=1 must suppress background spawn"
    );

    lab.ok(&["object", "list", "--all"]);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        held_objects(&lab),
        [p05::num(&id)],
        "read-only object list must never spawn background auto-purge"
    );

    // 4. Now without lock or child guard, an eligible write command spawns purge.
    lab.ok(&["object", "note", &id, "--text", "trigger-check"]);
    let done = wait_until(Duration::from_secs(10), || held_objects(&lab).is_empty());
    wait_for_auto_purge_idle(&lab);
    assert!(done, "expected on-write purge after lock release");

    // 5. Child invoked with a missing DB exits 0, never creates the DB, and logs
    //    no path to `auto-purge.log`.
    let missing_db = lab.sb.dir.join("never-created/missing.db");
    let out = lab.run_env(
        &["quarantine", "purge", "--yes"],
        &[
            ("BROT_AUTO_PURGE_CHILD", "1"),
            ("BROT_DB", missing_db.to_str().unwrap()),
        ],
    );
    assert_eq!(out.code, Some(0), "{}", out.text());
    assert!(
        !missing_db.exists(),
        "auto-purge child must never create a DB"
    );
    let log_text = fs::read_to_string(auto_purge_log_path(&lab)).unwrap();
    assert!(
        log_text.contains("background auto-purge skipped"),
        "{log_text}"
    );
    assert!(
        !log_text.contains("never-created") && !log_text.contains("missing.db"),
        "auto-purge.log must never leak paths: {log_text}"
    );

    // 6. Child hitting a config error logs only error code (`BROT203`), no paths.
    let bad_cfg = lab.sb.dir.join("secret-dir-name/bad.toml");
    fs::create_dir_all(bad_cfg.parent().unwrap()).unwrap();
    fs::write(&bad_cfg, "[delete]\nauto-purge = \"invalid-mode\"\n").unwrap();
    let out = lab.run_env(
        &["quarantine", "purge", "--yes"],
        &[
            ("BROT_AUTO_PURGE_CHILD", "1"),
            ("BROT_CONFIG", bad_cfg.to_str().unwrap()),
        ],
    );
    assert_eq!(out.code, Some(2), "{}", out.text());
    let log_text = fs::read_to_string(auto_purge_log_path(&lab)).unwrap();
    assert!(
        log_text.contains("background auto-purge failed: BROT203"),
        "{log_text}"
    );
    assert!(
        !log_text.contains("secret-dir-name"),
        "auto-purge.log must log code only, no config path: {log_text}"
    );
}

/// P29-TS05: `auto-purge = "notify"` emits one concise line on `stderr` only
/// when TTY or `notify-when-non-tty = true`, suppresses under `--quiet` and on
/// `quarantine purge`, and `brot hook` tool paths keep zero `stderr` and zero
/// purges.
#[test]
fn p29_ts05_notify_mode_stderr_quiet_and_hook_silence() {
    let lab = Lab::new("p29-ts05-notify");
    write_user_config(&lab, "[delete]\nauto-purge = \"off\"\n");

    let f = lab.w.join("old.bin");
    fs::write(&f, vec![b'k'; 2048]).unwrap();
    let id = lab.register_path(&f, "file");
    lab.ok(&["object", "clean", &id, "--yes"]);
    let conn = Connection::open(&lab.sb.db).unwrap();
    conn.execute(
        "UPDATE quarantine_items SET moved_at = '2020-01-01T00:00:00.000Z' WHERE object_id = ?1",
        [p05::num(&id)],
    )
    .unwrap();
    drop(conn);

    // 1. `notify` with default `notify-when-non-tty = false`: piped non-TTY stays silent.
    write_user_config(&lab, "[delete]\nauto-purge = \"notify\"\n");
    let out = lab.ok(&["object", "list", "--all", "--json"]);
    assert!(
        out.stderr.is_empty(),
        "default non-TTY must keep stderr silent: {}",
        out.text()
    );
    let _ = out.json();

    // 2. `notify` with `notify-when-non-tty = true`: clean JSON stdout + 1 line on stderr.
    write_user_config(
        &lab,
        "[delete]\nauto-purge = \"notify\"\nnotify-when-non-tty = true\n",
    );
    let out = lab.ok(&["object", "list", "--all", "--json"]);
    let _ = out.json();
    let lines: Vec<&str> = out.stderr.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "expected exactly 1 stderr line:\n{}",
        out.text()
    );
    assert!(
        lines[0].starts_with("brot: quarantine has 1 item(s) ready to purge")
            && lines[0].contains("past 14d retention")
            && lines[0].contains("2 KiB held")
            && lines[0].contains("brot quarantine purge --dry-run"),
        "{}",
        lines[0]
    );
    // Notify mode never purges on its own.
    assert_eq!(held_objects(&lab), [p05::num(&id)]);

    // 3. `--quiet` suppresses the notice even with `notify-when-non-tty = true`.
    let quiet = lab.ok(&["-q", "object", "list", "--all", "--json"]);
    assert!(quiet.stderr.is_empty(), "{}", quiet.text());

    // 4. `brot quarantine purge --dry-run` never emits the notice.
    let dry = lab.ok(&["quarantine", "purge", "--dry-run"]);
    assert!(dry.stderr.is_empty(), "{}", dry.text());

    // 5. `brot hook` tool paths (`post-tool` and `pre-tool`) emit zero stderr
    //    and never trigger auto-purge (tested under both `notify` and `background`).
    let payload = r#"{"session_id":"p29-hook-s1","cwd":"/tmp","tool_name":"Bash","tool_input":{"command":"ls"}}"#;
    for cfg_body in [
        "[delete]\nauto-purge = \"notify\"\nnotify-when-non-tty = true\n",
        "[delete]\nauto-purge = \"background\"\n",
    ] {
        write_user_config(&lab, cfg_body);
        for event in ["pre-tool", "post-tool"] {
            let out = lab
                .sb
                .cmd(&["hook", "claude-code", event])
                .write_stdin(payload)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "hook {event} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert!(
                out.stderr.is_empty(),
                "hook {event} must write zero stderr: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(
            held_objects(&lab),
            [p05::num(&id)],
            "tool hooks must never spawn auto-purge ({cfg_body})"
        );
    }
}

/// P29-TS04: watchdog deadline (`BROT_AUTO_PURGE_TEST_DEADLINE_MS`) logs to
/// `auto-purge.log`, lets the in-flight item finish under its signal deferral,
/// and stops cleanly before starting the next item.
#[test]
fn p29_ts04_watchdog_deadline_stops_cleanly_between_items() {
    let lab = Lab::new("p29-ts04-watchdog");
    write_user_config(&lab, "[delete]\nauto-purge = \"off\"\n");

    let f1 = lab.w.join("w1.bin");
    let f2 = lab.w.join("w2.bin");
    fs::write(&f1, vec![b'1'; 100]).unwrap();
    fs::write(&f2, vec![b'2'; 100]).unwrap();
    let id1 = lab.register_path(&f1, "file");
    let id2 = lab.register_path(&f2, "file");
    lab.ok(&["object", "clean", &id1, "--yes"]);
    lab.ok(&["object", "clean", &id2, "--yes"]);

    let conn = Connection::open(&lab.sb.db).unwrap();
    conn.execute(
        "UPDATE quarantine_items SET moved_at = '2020-01-01T00:00:00.000Z'",
        [],
    )
    .unwrap();
    drop(conn);

    let resume = lab.sb.dir.join("resume-watchdog");
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_brot"));
    for key in support::SESSION_ENV {
        cmd.env_remove(key);
    }
    let child = cmd
        .args(["quarantine", "purge", "--yes"])
        .env("HOME", &lab.sb.dir)
        .env("XDG_CONFIG_HOME", lab.sb.dir.join("config"))
        .env("XDG_CONFIG_DIRS", lab.sb.dir.join("config-dirs"))
        .env("XDG_DATA_HOME", lab.sb.dir.join("xdg-data"))
        .env("XDG_STATE_HOME", lab.sb.dir.join("state"))
        .env("XDG_CACHE_HOME", lab.sb.dir.join("cache"))
        .env("BROT_DB", &lab.sb.db)
        .env("BROT_AUTO_PURGE_CHILD", "1")
        .env("BROT_AUTO_PURGE_TEST_DEADLINE_MS", "150")
        .env("BROT_TEST_CHECKPOINT", "after-destroy-started:wait")
        .env("BROT_TEST_CHECKPOINT_RESUME", &resume)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    // Wait until the watchdog logs the deadline while item 1 is paused.
    let log_path = auto_purge_log_path(&lab);
    let logged = wait_until(Duration::from_secs(5), || {
        fs::read_to_string(&log_path)
            .is_ok_and(|s| s.contains("background auto-purge reached its deadline"))
    });
    assert!(logged, "watchdog should log deadline while paused");

    // Release item 1: deletion stops cleanly with BROT902 and item 2 is never started.
    fs::write(&resume, b"go").unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&format!("{id1} skipped BROT902"))
            && stdout.contains(&format!("{id2} skipped BROT902")),
        "stdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(held_objects(&lab), [p05::num(&id1), p05::num(&id2)]);
    let log_text = fs::read_to_string(&log_path).unwrap();
    assert!(
        log_text.contains("background auto-purge failed: BROT902"),
        "{log_text}"
    );
    assert!(
        !log_text.contains("w1.bin") && !log_text.contains("quarantine/"),
        "auto-purge.log must never leak paths: {log_text}"
    );

    // A subsequent purge cleanly retries the started deletion and finishes both rows.
    lab.ok(&["quarantine", "purge", "--yes"]);
    assert!(held_objects(&lab).is_empty());
}
