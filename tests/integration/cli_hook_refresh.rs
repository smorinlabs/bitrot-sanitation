//! P04-T04 / P04-TS07 through the built binary: the session-start hook
//! starts the detached background refresh (FR-STAT-6, design §5) and does
//! not wait for it, starts none when `evaluate.triggers` leaves
//! `session-start` out, and starts only one per session at a time. `gh` is
//! a slow stub on `PATH`; no real harness or network is involved.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use std::path::PathBuf;
use std::process::Output;
use std::time::{Duration, Instant};

use assert_cmd::cargo::cargo_bin_cmd;
use rusqlite::Connection;

const PR: &str = "https://github.com/o/x/pull/12";
const GH_DELAY_S: u64 = 3;

struct Env {
    dir: support::TempDirGuard,
    db: PathBuf,
    config_home: PathBuf,
}

impl Env {
    /// Instant `gh` stub (0 s delay) for tests that verify paths, configs, or
    /// error handling rather than async overlap or deadlines.
    fn new(label: &str) -> Self {
        Self::with_gh_script(label, "")
    }

    /// Deterministically gated `gh` stub: creates `gh.started` and waits until
    /// `release_gh()` creates `gh.release` (bounded at 10 s so a broken test
    /// never hangs).
    fn new_gated(label: &str) -> Self {
        let script = r#"touch "$BROT_GH_STARTED"
i=0
while [ ! -f "$BROT_GH_RELEASE" ] && [ "$i" -lt 500 ]; do
  sleep 0.02
  i=$((i + 1))
done
"#;
        Self::with_gh_script(label, script)
    }

    /// Slow `gh` stub (`GH_DELAY_S` s on non-`pull/11` calls) for tests that
    /// exercise the real refresh deadline.
    fn new_slow(label: &str) -> Self {
        let script = format!("case \"$*\" in *pull/11*) ;; *) sleep {GH_DELAY_S} ;; esac\n");
        Self::with_gh_script(label, &script)
    }

    fn with_gh_script(label: &str, middle: &str) -> Self {
        let dir = support::temp_dir(label);
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let gh = bin.join("gh");
        let log = dir.join("gh.log");
        let started = dir.join("gh.started");
        let release = dir.join("gh.release");
        std::fs::write(
            &gh,
            format!(
                "#!/bin/sh\nBROT_GH_STARTED='{}'\nBROT_GH_RELEASE='{}'\necho \"$*\" >> '{}'\n{middle}echo '{{\"state\":\"MERGED\"}}'\n",
                started.display(),
                release.display(),
                log.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&gh).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(&gh, perms).unwrap();
        Self {
            db: dir.join("data/brot/brot.db"),
            config_home: dir.join("config"),
            dir,
        }
    }

    fn wait_for_gh_started(&self) {
        let started = self.dir.join("gh.started");
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if started.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the gh stub did not start");
    }

    fn release_gh(&self) {
        std::fs::write(self.dir.join("gh.release"), b"go\n").unwrap();
    }

    fn cmd(&self) -> assert_cmd::Command {
        let mut cmd = cargo_bin_cmd!("brot");
        let path = format!(
            "{}:{}",
            self.dir.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        cmd.timeout(Duration::from_secs(30))
            .current_dir(support::isolated_cwd())
            .env("PATH", path)
            .env("BROT_DB", &self.db)
            .env("HOME", &self.dir)
            .env("XDG_STATE_HOME", self.dir.join("state"))
            .env("XDG_DATA_HOME", self.dir.join("data"))
            .envs(support::config_env())
            .env("XDG_CONFIG_HOME", &self.config_home)
            .env_remove("BROT_OUTPUT")
            .env_remove("BROT_CONFIG")
            .env_remove("BROT_LOG_LEVEL")
            .env_remove("OPENCODE_DB");
        for key in support::SESSION_ENV {
            cmd.env_remove(key);
        }
        cmd
    }

    /// Session `S1` registers the PR and blocks it on its own merge.
    fn with_pr_blocker(self) -> Self {
        let run = |args: &[&str]| {
            self.cmd()
                .env("BROT_SESSION", "claude-code:S1")
                .args(args)
                .assert()
                .success();
        };
        run(&["object", "register", PR, "--type", "pr"]);
        run(&[
            "blocker",
            "add",
            "obj_1",
            "--condition",
            "pr-merged-or-closed",
            "--ref",
            PR,
        ]);
        self
    }

    fn triggers(&self, triggers: &str) {
        let dir = self.config_home.join("brot");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("brot_config.toml"),
            format!("[evaluate]\ntriggers = {triggers}\n"),
        )
        .unwrap();
    }

    /// One session start for `S1`, timed.
    fn start(&self) -> (Output, Duration) {
        let payload = format!(
            r#"{{"session_id":"S1","source":"resume","cwd":"{}"}}"#,
            self.dir.display()
        );
        let t = Instant::now();
        let out = self
            .cmd()
            .args(["hook", "claude-code", "session-start"])
            .write_stdin(payload)
            .output()
            .unwrap();
        let took = t.elapsed();
        assert_eq!(out.status.code(), Some(0));
        assert!(out.stderr.is_empty(), "{out:?}");
        (out, took)
    }

    fn gh_calls(&self) -> usize {
        std::fs::read_to_string(self.dir.join("gh.log"))
            .map(|t| t.lines().count())
            .unwrap_or(0)
    }

    fn blocker_state(&self) -> String {
        Connection::open(&self.db)
            .unwrap()
            .query_row("SELECT state FROM blockers WHERE id = 1", [], |r| r.get(0))
            .unwrap()
    }

    /// Wait (bounded) until the namespaced refresh lock is free again: the
    /// child has exited.
    fn wait_for_refresh(&self) {
        let lock = bitrot_sanitation::refresh::lock_path(
            &self.dir.join("state/brot/refresh"),
            &self.db,
            bitrot_sanitation_core::model::SessionId(1),
        );
        let deadline = Instant::now() + Duration::from_secs(25);
        while Instant::now() < deadline {
            if let Ok(f) = std::fs::File::open(&lock)
                && f.try_lock().is_ok()
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("the refresh did not finish ({})", lock.display());
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

#[test]
fn detached_refresh_uses_the_event_session_even_in_a_nested_shell() {
    for (label, parent) in [
        ("refresh-parent", &[("CODEX_THREAD_ID", "outer")][..]),
        (
            "refresh-selector",
            &[("BROT_SESSION", "claude-code:outer")][..],
        ),
        ("refresh-no-hooks", &[("CURSOR_CONVERSATION_ID", "outer")]),
        (
            "refresh-goose",
            &[("GOOSE_TERMINAL", "1"), ("AGENT_SESSION_ID", "outer")],
        ),
        (
            "refresh-declared",
            &[
                ("PROGRAM_LINEAGE_APP", "codex"),
                ("PROGRAM_LINEAGE_ID", "outer"),
            ],
        ),
    ] {
        let env = Env::new(label).with_pr_blocker();
        // A regular CLI call still cannot override the parent's identity.
        env.cmd()
            .envs(parent.iter().copied())
            .args(["blocker", "evaluate", "--session", "ses_1"])
            .assert()
            .code(4);
        assert_eq!(env.gh_calls(), 0);
        let payload = serde_json::json!({
            "session_id": "S1", "source": "resume", "cwd": env.dir.display().to_string()
        });
        env.cmd()
            .envs(parent.iter().copied())
            .args(["hook", "claude-code", "session-start"])
            .write_stdin(payload.to_string())
            .assert()
            .success();
        env.wait_for_refresh();
        assert_eq!(env.gh_calls(), 1, "missed event session in {label}");
        assert_eq!(env.blocker_state(), "satisfied");
    }
}

#[test]
fn the_hook_returns_before_a_slow_refresh_finishes() {
    let env = Env::new_gated("refresh-detached").with_pr_blocker();
    let (out, took) = env.start();
    assert!(
        took < Duration::from_secs(GH_DELAY_S),
        "the hook waited for the refresh: {took:?}"
    );
    eprintln!("session-start hook with a refresh: {took:?}");
    assert_eq!(stdout(&out), "", "an open checked blocker is not listed");
    assert_eq!(env.blocker_state(), "open", "not evaluated yet");

    env.wait_for_gh_started();
    assert_eq!(
        env.blocker_state(),
        "open",
        "still open while gh is blocked"
    );
    env.release_gh();
    env.wait_for_refresh();
    assert_eq!(env.gh_calls(), 1);
    assert_eq!(env.blocker_state(), "satisfied", "the child evaluated it");

    // The next start reports it as cleared, once.
    let (out, _) = env.start();
    let text = stdout(&out);
    let v: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
    let context = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        context.contains("- blk_1 pr-merged-or-closed ") && context.contains(" · on obj_1 pr "),
        "{context}"
    );
    assert!(context.contains("satisfied"), "{context}");
    env.wait_for_refresh();
}

#[test]
fn a_second_start_while_a_refresh_runs_starts_none() {
    let env = Env::new_gated("refresh-pileup").with_pr_blocker();
    env.start();
    env.wait_for_gh_started();
    env.start();
    env.start();
    env.release_gh();
    env.wait_for_refresh();
    assert_eq!(env.gh_calls(), 1, "one refresh, not three");
}

#[test]
fn no_refresh_without_the_session_start_trigger() {
    let env = Env::new("refresh-off").with_pr_blocker();
    env.triggers(r#"["on-demand"]"#);
    env.start();
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        env.gh_calls(),
        0,
        "no network call the config did not ask for"
    );
    assert!(!env.dir.join("state/brot/refresh").exists());
    assert_eq!(env.blocker_state(), "open");
}

#[test]
fn no_refresh_on_session_start_compact() {
    // Even with the default `session-start` trigger enabled and an open
    // checked PR blocker, Claude Code's compaction sequence (`PostCompact`
    // then `SessionStart(source="compact")`) emits post-compaction context
    // and never spawns a background refresh (NFR-2).
    let env = Env::new("refresh-compact").with_pr_blocker();
    let pc_payload = format!(
        r#"{{"session_id":"S1","hook_event_name":"PostCompact","trigger":"manual","cwd":"{}"}}"#,
        env.dir.display()
    );
    let pc = env
        .cmd()
        .args(["hook", "claude-code", "post-compact"])
        .write_stdin(pc_payload)
        .output()
        .unwrap();
    assert_eq!(pc.status.code(), Some(0));
    assert!(pc.stderr.is_empty(), "{pc:?}");
    assert_eq!(stdout(&pc), "", "PostCompact prints nothing");

    let ss_payload = format!(
        r#"{{"session_id":"S1","hook_event_name":"SessionStart","source":"compact","cwd":"{}"}}"#,
        env.dir.display()
    );
    let ss = env
        .cmd()
        .args(["hook", "claude-code", "session-start"])
        .write_stdin(ss_payload)
        .output()
        .unwrap();
    assert_eq!(ss.status.code(), Some(0));
    assert!(ss.stderr.is_empty(), "{ss:?}");
    let doc: serde_json::Value = serde_json::from_str(stdout(&ss).trim()).unwrap();
    assert_eq!(doc["hookSpecificOutput"]["hookEventName"], "SessionStart");
    let ctx = doc["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(ctx.contains("obj_1"), "{ctx}");
    assert!(ctx.contains("blk_1"), "{ctx}");

    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(env.gh_calls(), 0, "compaction must never call gh (NFR-2)");
    assert!(!env.dir.join("state/brot/refresh").exists());
    assert_eq!(env.blocker_state(), "open");
}

#[test]
fn the_child_answers_only_to_the_session_start_trigger() {
    let env = Env::new("refresh-cli").with_pr_blocker();
    env.triggers(r#"["on-demand"]"#);
    let out = env
        .cmd()
        .args([
            "blocker",
            "evaluate",
            "--session",
            "ses_1",
            "--trigger",
            "session-start",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("BROT203"));
    assert_eq!(env.gh_calls(), 0);
}

#[test]
fn a_failed_refresh_logs_its_code_and_no_path() {
    let env = Env::new("refresh-badcfg").with_pr_blocker();
    let dir = env.config_home.join("brot");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("brot_config.toml"), "not = [valid").unwrap();
    env.cmd()
        .env("BROT_HOOK_REFRESH", "1")
        .args([
            "blocker",
            "evaluate",
            "--session",
            "ses_1",
            "--trigger",
            "session-start",
        ])
        .assert()
        .code(2);
    let log = std::fs::read_to_string(env.dir.join("state/brot/hook.log")).unwrap();
    assert!(log.contains("background refresh failed: BROT202"), "{log}");
    assert!(!log.contains("brot_config.toml"), "no path: {log}");
    assert_eq!(env.gh_calls(), 0);
}

/// Review X2: the deadline is not an interrupt. A fast check before it is
/// recorded; the slow one it cuts is left for the next refresh; the child
/// exits 0 and says how many were left.
#[test]
fn the_deadline_records_what_was_checked_and_stops_the_rest() {
    let env = Env::new_slow("refresh-deadline");
    let run = |args: &[&str]| {
        env.cmd()
            .env("BROT_SESSION", "claude-code:S1")
            .args(args)
            .assert()
            .success();
    };
    run(&["object", "register", PR, "--type", "pr"]);
    for pr in ["https://github.com/o/x/pull/11", PR] {
        run(&[
            "blocker",
            "add",
            "obj_1",
            "--condition",
            "pr-merged-or-closed",
            "--ref",
            pr,
        ]);
    }
    let t = Instant::now();
    let out = env
        .cmd()
        .env("BROT_HOOK_REFRESH", "1")
        .env("BROT_REFRESH_TEST_DEADLINE_MS", "1000")
        .args([
            "blocker",
            "evaluate",
            "--session",
            "ses_1",
            "--trigger",
            "session-start",
        ])
        .output()
        .unwrap();
    let took = t.elapsed();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        took < Duration::from_secs(GH_DELAY_S),
        "the slow gh was not waited for: {took:?}"
    );
    let conn = Connection::open(&env.db).unwrap();
    let state = |id: i64| -> (String, Option<String>) {
        conn.query_row(
            "SELECT state, last_evaluated_at FROM blockers WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };
    let (s1, t1) = state(1);
    assert_eq!(
        s1, "satisfied",
        "the fast check before the deadline is kept"
    );
    assert!(t1.is_some());
    assert_eq!(state(2), ("open".to_owned(), None), "cut, not recorded");
    let log = std::fs::read_to_string(env.dir.join("state/brot/hook.log")).unwrap();
    assert!(
        log.contains("background refresh reached its deadline"),
        "{log}"
    );
    assert!(log.contains("1 checked, 1 left"), "{log}");
    // P08-T02: a run by hand also sees its warnings.
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("warning: ") && err.contains("1 left"), "{err}");
}

/// Review X1: the child runs in a neutral directory, so a broken project
/// configuration in the hook's directory does not stop it.
#[test]
fn the_child_does_not_read_the_hooks_directory() {
    let env = Env::new("refresh-cwd").with_pr_blocker();
    let bad = env.dir.join("badrepo");
    std::fs::create_dir_all(bad.join(".git")).unwrap();
    std::fs::create_dir_all(bad.join(".brot")).unwrap();
    std::fs::write(bad.join(".brot/brot_config.toml"), "not = [valid").unwrap();
    let payload = format!(
        r#"{{"session_id":"S1","source":"resume","cwd":"{}"}}"#,
        env.dir.display()
    );
    let out = env
        .cmd()
        .current_dir(&bad)
        .args(["hook", "claude-code", "session-start"])
        .write_stdin(payload)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    env.wait_for_refresh();
    assert_eq!(env.gh_calls(), 1, "the child evaluated");
    assert_eq!(env.blocker_state(), "satisfied");
    let log = std::fs::read_to_string(env.dir.join("state/brot/hook.log")).unwrap_or_default();
    assert!(!log.contains("BROT202"), "{log}");
}

/// The OpenCode plugin's own minimal `session-created` for a root
/// session (docs/hook-contract.md): repeated while a refresh runs, it
/// starts no second one.
#[test]
fn a_repeated_opencode_session_created_starts_one_refresh() {
    let env = Env::new_gated("refresh-opencode");
    let run = |args: &[&str]| {
        env.cmd()
            .env("BROT_SESSION", "opencode:ses_R")
            .args(args)
            .assert()
            .success();
    };
    run(&["object", "register", PR, "--type", "pr"]);
    run(&[
        "blocker",
        "add",
        "obj_1",
        "--condition",
        "pr-merged-or-closed",
        "--ref",
        PR,
    ]);
    for i in 0..3 {
        let out = env
            .cmd()
            .args(["hook", "opencode", "session-created"])
            .write_stdin(r#"{"data":{"sessionID":"ses_R"}}"#)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0));
        assert!(out.stderr.is_empty() && out.stdout.is_empty(), "{out:?}");
        if i == 0 {
            env.wait_for_gh_started();
        }
    }
    env.release_gh();
    env.wait_for_refresh();
    assert_eq!(env.gh_calls(), 1, "one refresh, not three");
    let n: i64 = Connection::open(&env.db)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM sessions WHERE harness = 'opencode'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

/// Review X5: relative `BROT_DB` and `BROT_CONFIG` mean what they meant to
/// the hook, although the child runs in `/`: it evaluates the hook's
/// database with the hook's configuration and creates no other database.
#[test]
fn relative_database_and_config_paths_follow_the_hook() {
    let env = Env::new("refresh-relative").with_pr_blocker();
    let cfg = env.dir.join("cfg/brot_config.toml");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, "[evaluate]\ntriggers = [\"session-start\"]\n").unwrap();
    let payload = format!(
        r#"{{"session_id":"S1","source":"resume","cwd":"{}"}}"#,
        env.dir.display()
    );
    let out = env
        .cmd()
        .current_dir(&env.dir)
        .env("BROT_DB", "data/brot/brot.db")
        .env("BROT_CONFIG", "cfg/brot_config.toml")
        .args(["hook", "claude-code", "session-start"])
        .write_stdin(payload)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    env.wait_for_refresh();
    let log = std::fs::read_to_string(env.dir.join("state/brot/hook.log")).unwrap_or_default();
    assert!(!log.contains("BROT"), "the child failed: {log}");
    assert_eq!(env.gh_calls(), 1, "the child evaluated");
    assert_eq!(env.blocker_state(), "satisfied", "in the hook's database");
    assert!(!std::path::Path::new("/data/brot/brot.db").exists());
    let dbs: Vec<_> = walk(&env.dir)
        .into_iter()
        .filter(|p| p.file_name().is_some_and(|n| n == "brot.db"))
        .collect();
    assert_eq!(dbs, std::slice::from_ref(&env.db), "no second database");
}

/// Review X5: the child never creates a database. Started for a database
/// that is gone, it logs and exits without creating one.
#[test]
fn the_child_never_creates_a_database() {
    let env = Env::new("refresh-nodb");
    let missing = env.dir.join("gone/brot.db");
    let out = env
        .cmd()
        .env("BROT_HOOK_REFRESH", "1")
        .env("BROT_DB", &missing)
        .args([
            "blocker",
            "evaluate",
            "--session",
            "ses_1",
            "--trigger",
            "session-start",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(!missing.exists(), "no database created");
    assert!(!missing.parent().unwrap().exists(), "no directory created");
    let log = std::fs::read_to_string(env.dir.join("state/brot/hook.log")).unwrap();
    assert!(
        log.contains("background refresh skipped: no database"),
        "{log}"
    );
}

/// P08-T01: a relative `BROT_CONFIG` is read against the payload `cwd` by
/// the hook, and the child is given the file the hook loaded, wherever the
/// hook process itself runs.
#[test]
fn a_relative_config_reaches_the_child_as_the_file_the_hook_loaded() {
    let env = Env::new("refresh-relcfg").with_pr_blocker();
    let project = env.dir.join("proj");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join("cfg.toml"),
        "[evaluate]\ntriggers = [\"session-start\"]\n",
    )
    .unwrap();
    let payload = format!(
        r#"{{"session_id":"S1","source":"resume","cwd":"{}"}}"#,
        project.display()
    );
    let out = env
        .cmd()
        .env("BROT_CONFIG", "cfg.toml")
        .args(["hook", "claude-code", "session-start"])
        .write_stdin(payload)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    env.wait_for_refresh();
    let log = std::fs::read_to_string(env.dir.join("state/brot/hook.log")).unwrap_or_default();
    assert!(!log.contains("BROT"), "the child failed: {log}");
    assert_eq!(env.gh_calls(), 1, "the child evaluated");
    assert_eq!(env.blocker_state(), "satisfied");
}

/// P08-T02: run by hand without `BROT_DB`, the refresh command evaluates
/// the default database and prints its results.
#[test]
fn by_hand_without_brot_db_the_default_database_is_evaluated() {
    let env = Env::new("refresh-default-db").with_pr_blocker();
    let out = env
        .cmd()
        .env_remove("BROT_DB")
        .args([
            "blocker",
            "evaluate",
            "--session",
            "ses_1",
            "--trigger",
            "session-start",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let text = stdout(&out);
    assert!(
        text.contains("blk_1") && text.contains("satisfied"),
        "{text}"
    );
    assert_eq!(env.gh_calls(), 1);
    assert_eq!(env.blocker_state(), "satisfied");
}

/// P08-T02: with no database at the default path, it says so and exits 0,
/// as report-only `doctor` does for a missing database, and creates none.
#[test]
fn by_hand_without_a_database_it_says_so_and_creates_none() {
    let env = Env::new("refresh-default-nodb");
    let out = env
        .cmd()
        .env_remove("BROT_DB")
        .args(["blocker", "evaluate", "--trigger", "session-start"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&format!("no database at {}", env.db.display())),
        "{err}"
    );
    assert!(!env.db.exists(), "no database created");
    assert!(!env.dir.join("data/brot").exists(), "no directory created");
    // Not started by a hook: nothing in `hook.log`, no state directory.
    assert!(
        !env.dir.join("state").exists(),
        "no state directory created"
    );
}

/// The real hook marks the child it starts (`BROT_HOOK_REFRESH=1`, set by
/// `SpawnRefresh::start`), so the child's own lines reach `hook.log`. The
/// test does not set the marker: a deadline cut by the slow `gh` must be
/// logged by the detached child.
#[test]
fn the_child_the_hook_starts_logs_to_hook_log() {
    let env = Env::new_slow("refresh-marker").with_pr_blocker();
    let payload = format!(
        r#"{{"session_id":"S1","source":"resume","cwd":"{}"}}"#,
        env.dir.display()
    );
    let out = env
        .cmd()
        .env_remove("BROT_HOOK_REFRESH")
        .env("BROT_REFRESH_TEST_DEADLINE_MS", "500")
        .args(["hook", "claude-code", "session-start"])
        .write_stdin(payload)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let log_path = env.dir.join("state/brot/hook.log");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut log = String::new();
    while Instant::now() < deadline {
        log = std::fs::read_to_string(&log_path).unwrap_or_default();
        if log.contains("background refresh reached its deadline") {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        log.contains("background refresh reached its deadline"),
        "the child logged nothing: {log}"
    );
    env.wait_for_refresh();
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

/// L3-HOOK-PERF-MAINT (#2): two distinct databases sharing `$XDG_STATE_HOME`
/// both have `ses_1` and get separate namespaced refresh locks, so an in-flight
/// refresh on DB A never blocks DB B; meanwhile a symlinked spelling of DB A
/// shares DB A's lock and prevents pile-up.
#[test]
fn refresh_locks_are_namespaced_per_database_and_deduplicate_symlinks() {
    let env_a = Env::new_gated("refresh-ns-a").with_pr_blocker();
    let shared_state = env_a.dir.join("state");
    let db_b = env_a.dir.join("data-b/brot.db");
    let link_a = env_a.dir.join("link-a.db");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&env_a.db, &link_a).unwrap();

    // Seed DB B (also session `ses_1`) with its own PR blocker.
    for args in [
        &["object", "register", PR, "--type", "pr"][..],
        &[
            "blocker",
            "add",
            "obj_1",
            "--condition",
            "pr-merged-or-closed",
            "--ref",
            PR,
        ][..],
    ] {
        env_a
            .cmd()
            .env("BROT_DB", &db_b)
            .env("BROT_SESSION", "claude-code:S1")
            .args(args)
            .assert()
            .success();
    }

    // Start gated refresh on DB A (`ses_1`) and wait until its `gh` stub is running.
    env_a.start();
    env_a.wait_for_gh_started();

    // A second start via symlink to DB A must collide on the SAME namespaced lock.
    #[cfg(unix)]
    {
        let payload = format!(
            r#"{{"session_id":"S1","source":"resume","cwd":"{}"}}"#,
            env_a.dir.display()
        );
        let out = env_a
            .cmd()
            .env("BROT_DB", &link_a)
            .args(["hook", "claude-code", "session-start"])
            .write_stdin(payload)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0));
    }

    // Start refresh on DB B (also `ses_1`, sharing the SAME `$XDG_STATE_HOME`)
    // while DB A's lock is still held — it MUST spawn independently!
    let payload_b = format!(
        r#"{{"session_id":"S1","source":"resume","cwd":"{}"}}"#,
        env_a.dir.display()
    );
    let out_b = env_a
        .cmd()
        .env("BROT_DB", &db_b)
        .env("XDG_STATE_HOME", &shared_state)
        .args(["hook", "claude-code", "session-start"])
        .write_stdin(payload_b)
        .output()
        .unwrap();
    assert_eq!(out_b.status.code(), Some(0));

    // Wait for both `gh` calls to appear in `gh.log` BEFORE releasing the gate.
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && env_a.gh_calls() < 2 {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        env_a.gh_calls(),
        2,
        "DB B must run concurrently with DB A while symlinked DB A deduplicated"
    );

    env_a.release_gh();
    env_a.wait_for_refresh();
    // Wait for DB B's namespaced lock as well.
    let lock_b = bitrot_sanitation::refresh::lock_path(
        &shared_state.join("brot/refresh"),
        &db_b,
        bitrot_sanitation_core::model::SessionId(1),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(f) = std::fs::File::open(&lock_b)
            && f.try_lock().is_ok()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let state_b: String = Connection::open(&db_b)
        .unwrap()
        .query_row("SELECT state FROM blockers WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(state_b, "satisfied");
    assert!(
        !shared_state.join("brot/refresh/ses_1.lock").exists(),
        "bare ses_1.lock must never be created"
    );
}
