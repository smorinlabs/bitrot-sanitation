//! P06 review F5 through the built binary: a SIGINT, SIGTERM or SIGHUP
//! that arrives while a check command runs, during `object mark-cleaned`
//! or `doctor --fix`, kills the command's process group, writes exactly
//! one `check-run` row (marked interrupted), changes no status, and ends
//! brot with the signal's exit status. Also: the session-start refresh
//! child stops on SIGHUP and writes nothing, as it did when SIGHUP killed
//! it. Stub scripts only; only process IDs this test started are signalled.
#![cfg(unix)]
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
mod support;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rusqlite::Connection;

const API: &str = "gcp/my-proj/us-central1/run.service/api";

struct Env {
    dir: PathBuf,
    db: PathBuf,
}

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_brot"))
}

fn stub(dir: &Path, name: &str, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_str().unwrap().to_owned()
}

fn alive(pid: &str) -> bool {
    Command::new("/bin/kill")
        .args(["-0", pid])
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn wait_for(path: &Path, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !path.exists() {
        assert!(Instant::now() < deadline, "{what} never appeared");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(100));
}

impl Env {
    fn new(label: &str) -> Self {
        let dir = support::temp_dir(label);
        Self {
            db: dir.join("data/brot/brot.db"),
            dir,
        }
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(bin());
        cmd.current_dir(support::isolated_cwd())
            .env("BROT_DB", &self.db)
            .env("HOME", &self.dir)
            .env("XDG_STATE_HOME", self.dir.join("state"))
            .env("XDG_DATA_HOME", self.dir.join("data"))
            .envs(support::config_env())
            .env("BROT_SESSION", "claude-code:S1")
            .env_remove("BROT_OUTPUT")
            .env_remove("BROT_CONFIG")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for key in &support::SESSION_ENV[1..] {
            cmd.env_remove(key);
        }
        cmd
    }

    fn ok(&self, args: &[&str]) {
        let out = self.cmd().args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
    }

    /// `obj_1` with a check command that records its PID and its
    /// background child's PID, then waits.
    fn slow_cloud(&self) {
        self.ok(&[
            "object",
            "register",
            API,
            "--type",
            "cloud",
            "--delete-command",
            r#"["gcloud","delete"]"#,
        ]);
        let check = stub(
            &self.dir,
            "slow-check",
            &format!(
                "sleep 30 &\necho $! > '{d}/child.pid'\necho $$ > '{d}/check.pid'\nwait",
                d = self.dir.display()
            ),
        );
        let n = Connection::open(&self.db)
            .unwrap()
            .execute(
                "UPDATE objects SET check_command = ?1 WHERE id = 1",
                [serde_json::to_string(&[check]).unwrap()],
            )
            .unwrap();
        assert_eq!(n, 1);
    }

    fn query<T: rusqlite::types::FromSql>(&self, sql: &str) -> T {
        Connection::open(&self.db)
            .unwrap()
            .query_row(sql, [], |r| r.get(0))
            .unwrap()
    }

    fn pid(&self, name: &str) -> String {
        std::fs::read_to_string(self.dir.join(name))
            .unwrap()
            .trim()
            .to_owned()
    }
}

fn signal(child: &Child, name: &str) {
    let status = Command::new("/bin/kill")
        .args(["-s", name, &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}

fn finish(mut child: Child) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("brot did not exit after the signal");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_signal_during_a_check_run_records_it_once_and_changes_nothing() {
    for (name, code) in [("INT", 130), ("TERM", 143), ("HUP", 129)] {
        for op in [
            &["object", "mark-cleaned", "obj_1"][..],
            &["doctor", "--fix", "--all"],
        ] {
            let env = Env::new(&format!("sig-{name}"));
            env.slow_cloud();
            let child = env.cmd().args(op).spawn().unwrap();
            wait_for(&env.dir.join("check.pid"), "the check command");
            signal(&child, name);
            let status = finish(child);
            assert_eq!(status.code(), Some(code), "SIG{name} {op:?}: {status:?}");
            let rows: i64 = env.query("SELECT count(*) FROM action_log WHERE action = 'check-run'");
            assert_eq!(rows, 1, "SIG{name} {op:?}: one check-run row");
            let detail: String =
                env.query("SELECT detail FROM action_log WHERE action = 'check-run'");
            let detail: serde_json::Value = serde_json::from_str(&detail).unwrap();
            assert_eq!(detail["exit"], "interrupted", "SIG{name} {op:?}");
            let status: String = env.query("SELECT status FROM objects WHERE id = 1");
            assert_eq!(status, "active", "SIG{name} {op:?}: status unchanged");
            let others: i64 = env.query(
                "SELECT count(*) FROM action_log WHERE action IN \
                 ('clean-manual', 'doctor', 'doctor-fix')",
            );
            assert_eq!(others, 0, "SIG{name} {op:?}: the operation stopped");
            let deadline = Instant::now() + Duration::from_secs(3);
            let (check, sleeper) = (env.pid("check.pid"), env.pid("child.pid"));
            while (alive(&check) || alive(&sleeper)) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert!(!alive(&check), "SIG{name} {op:?}: the check command died");
            assert!(!alive(&sleeper), "SIG{name} {op:?}: its process group died");
        }
    }
}

/// The session-start refresh child (run here directly, as the hook runs
/// it) under SIGHUP: it stops and writes nothing, as when SIGHUP killed it
/// before. `brot hook` itself installs no signal handler (it returns
/// before `Signals::install`), so it is unchanged.
#[test]
fn the_refresh_child_stops_on_sighup_and_writes_nothing() {
    let env = Env::new("sig-refresh");
    let bin_dir = env.dir.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    stub(
        &bin_dir,
        "gh",
        &format!(
            "touch '{}'\nsleep 20\necho '{{\"state\":\"MERGED\"}}'",
            env.dir.join("gh.ran").display()
        ),
    );
    let pr = "https://github.com/o/x/pull/12";
    env.ok(&["object", "register", pr, "--type", "pr"]);
    env.ok(&[
        "blocker",
        "add",
        "obj_1",
        "--condition",
        "pr-merged-or-closed",
        "--ref",
        pr,
    ]);
    let path = format!(
        "{}:{}",
        bin_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let child = env
        .cmd()
        .env("PATH", path)
        .args(["blocker", "evaluate", "--trigger", "session-start"])
        .spawn()
        .unwrap();
    wait_for(&env.dir.join("gh.ran"), "the gh call");
    signal(&child, "HUP");
    let status = finish(child);
    assert_ne!(status.code(), Some(0), "{status:?}");
    let state: String = env.query("SELECT state FROM blockers WHERE id = 1");
    assert_eq!(state, "open");
    let evaluated: Option<String> =
        env.query("SELECT last_evaluated_at FROM blockers WHERE id = 1");
    assert_eq!(evaluated, None, "nothing was written");
}
