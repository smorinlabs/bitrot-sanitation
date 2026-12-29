//! P47. Every watch runs against an isolated database and disposable resources.
use crate::support::brot::Sandbox;
use serde_json::Value;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn watch(s: &Sandbox, args: &[&str]) -> Value {
    let output = s
        .cmd(&["watch"])
        .args(args)
        .args(["-o", "json"])
        .assert()
        .success();
    serde_json::from_slice(&output.get_output().stdout).expect("json")
}

const ONCE: &[&str] = &["run", "watch_1", "--once"];
const VIEW: &[&str] = &["view", "watch_1"];

#[test]
fn watch_waits_for_another_shell_in_subdirectory_then_delivers_once() {
    let s = Sandbox::new("watch-shell");
    assert_eq!(watch(&s, &["list"])["watches"], serde_json::json!([]));
    assert!(!s.db.exists());
    let root = s.dir.join("target");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).expect("subdir");
    let mut shell = Command::new("/bin/sh")
        .current_dir(&sub)
        .args(["-c", "read line"])
        .stdin(Stdio::piped())
        .spawn()
        .expect("shell");
    let mut child = Command::new("/bin/sh")
        .args(["-c", "read line; exit 7"])
        .stdin(Stdio::piped())
        .spawn()
        .expect("process");
    watch(
        &s,
        &[
            "add",
            "--unused",
            root.to_str().expect("path"),
            "--pid",
            &child.id().to_string(),
        ],
    );
    drop(child.stdin.take());
    assert_eq!(child.wait().expect("exit").code(), Some(7));
    assert_eq!(watch(&s, ONCE)["state"], "waiting");
    drop(shell.stdin.take());
    shell.wait().expect("reap");
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| watch(&s, ONCE));
        }
    });
    let result = watch(&s, VIEW);
    assert_eq!(result["state"], "done", "{result}");
    assert_eq!(
        result["history"]
            .as_array()
            .expect("history")
            .iter()
            .filter(|e| e["state"] == "claimed")
            .count(),
        1
    );
    assert_eq!(watch(&s, ONCE), result);
}

#[test]
fn watch_detached_worker_survives_parent_and_observes_exit() {
    let s = Sandbox::new("watch-detach");
    let mut child = Command::new("/bin/sh")
        .args(["-c", "read line"])
        .stdin(Stdio::piped())
        .spawn()
        .expect("shell");
    watch(
        &s,
        &[
            "add",
            "--pid",
            &child.id().to_string(),
            "--expires-in",
            "12",
            "--detach",
        ],
    );
    drop(child.stdin.take());
    child.wait().expect("reap");
    let until = Instant::now() + Duration::from_secs(8);
    while watch(&s, VIEW)["state"] != "done" {
        assert!(Instant::now() < until, "worker did not deliver");
        std::thread::sleep(Duration::from_millis(80));
    }
}

#[test]
fn watch_restart_after_claim_does_not_repeat_effect() {
    let s = Sandbox::new("watch-restart");
    let path = s.dir.join("empty");
    std::fs::create_dir(&path).expect("empty");
    watch(&s, &["add", "--unused", path.to_str().expect("path")]);
    let db = rusqlite::Connection::open(&s.db).expect("db");
    assert_eq!(
        db.execute(
            "UPDATE meta SET value=json_set(value,'$.state','claimed') WHERE key='watch.v1.1'",
            []
        )
        .expect("claim"),
        1
    );
    assert_eq!(watch(&s, ONCE)["state"], "claimed");
    assert_eq!(
        watch(&s, VIEW)["history"]
            .as_array()
            .expect("history")
            .len(),
        1
    );
}

#[test]
fn watch_session_end_is_observed_only_by_explicit_runner() {
    let s = Sandbox::new("watch-session");
    s.cmd(&["db", "init"]).assert().success();
    let hook = |event: &str| {
        s.cmd(&["hook", "claude-code", event])
            .write_stdin(r#"{"session_id":"s-1","source":"startup","reason":"other"}"#)
            .assert()
            .success();
    };
    hook("session-start");
    watch(&s, &["add", "--session-ended", "ses_1"]);
    assert_eq!(watch(&s, ONCE)["state"], "waiting");
    hook("session-end");
    assert_eq!(watch(&s, VIEW)["state"], "waiting");
    assert_eq!(watch(&s, ONCE)["state"], "done");
}

#[test]
fn watch_callback_adapter_isolates_environment_cwd_and_kills_timeout() {
    use bitrot_sanitation::command::SystemProcess;
    use bitrot_sanitation_core::ports::CommandExit;
    use bitrot_sanitation_core::service::watch::WatchHost;
    let host = SystemProcess::default();
    let result=host.callback(&["/bin/sh", "-c", r#"test -z "${HOME+x}" && test "$PWD" = / && test "$PATH" = /usr/bin:/bin && printf '%s' "$1""#,"helper","$PID"].map(str::to_owned),Duration::from_secs(5));
    assert_eq!(result.exit, CommandExit::Code(0));
    assert_eq!(result.stdout, "$PID");
    let result = host.callback(
        &["/bin/sleep".into(), "10".into()],
        Duration::from_millis(60),
    );
    assert_eq!(result.exit, CommandExit::TimedOut);
}

mod cleanup {
    use super::*;
    use crate::support::repo::Repo;
    use std::fs;
    use std::path::PathBuf;

    const PAIR: &[&str] = &["watch", "add", "--clean", "obj_1", "obj_2"];
    struct Case {
        s: Sandbox,
        repo: Repo,
        wt: PathBuf,
    }

    impl Case {
        fn new() -> Self {
            let s = Sandbox::new("watch-state");
            let repo = Repo::init("watch-pair");
            repo.commit(".gitignore", "ignored/\n", "ignore");
            let wt = repo.add_worktree("linked", "topic");
            let linked = Repo::at(&repo.root, &wt);
            fs::create_dir(wt.join("sub")).expect("sub");
            linked.commit("sub/file", "tracked", "work");
            repo.git(&["merge", "--ff-only", "topic"]);
            let c = Self { s, repo, wt };
            c.cmd()
                .args([
                    "object",
                    "register",
                    c.wt.to_str().expect("path"),
                    "--type",
                    "worktree",
                ])
                .assert()
                .success();
            c.cmd()
                .args([
                    "object",
                    "register",
                    "topic",
                    "--type",
                    "branch",
                    "--repo",
                    c.repo.path.to_str().expect("repo"),
                ])
                .assert()
                .success();
            c
        }
        fn cmd(&self) -> assert_cmd::Command {
            let mut cmd = self.s.cmd_in(Some(&self.repo.path));
            cmd.env("BROT_SESSION", "claude-code:watch-owner");
            cmd
        }
        fn preview(&self) -> String {
            let out = self
                .cmd()
                .args(PAIR)
                .args(["--dry-run", "-o", "json"])
                .assert()
                .success();
            let plan: Value = serde_json::from_slice(&out.get_output().stdout).expect("preview");
            plan["plan_fingerprint"]
                .as_str()
                .expect("fingerprint")
                .to_owned()
        }
        fn arm(&self) {
            let fp = self.preview();
            self.cmd()
                .args(PAIR)
                .args(["--yes", "--expect-plan", &fp])
                .assert()
                .success();
        }
        fn end(&self) {
            self.s
                .cmd(&["hook", "claude-code", "session-end"])
                .write_stdin(r#"{"session_id":"watch-owner","reason":"other"}"#)
                .assert()
                .success();
        }
        fn intact(&self) {
            assert!(self.wt.join("sub/file").exists());
            assert!(!self.repo.git(&["branch", "--list", "topic"]).is_empty());
        }
    }

    #[test]
    fn watch_archives_only_after_owner_and_parent_shell_exit_then_backs_up_branch() {
        let c = Case::new();
        c.arm();
        let wait = watch(&c.s, ONCE);
        assert_eq!(wait["state"], "waiting", "{wait}");
        assert!(wait["reason"].as_str().expect("reason").contains("ses_1"));
        c.end();
        let mut shell = Command::new("/bin/sh")
            .current_dir(c.wt.join("sub"))
            .args(["-c", "read line"])
            .stdin(Stdio::piped())
            .spawn()
            .expect("parent");
        let wait = watch(&c.s, ONCE);
        drop(shell.stdin.take());
        shell.wait().expect("reap");
        assert_eq!(wait["state"], "waiting", "{wait}");
        c.intact();
        let done = watch(&c.s, ONCE);
        assert_eq!(done["state"], "done", "{done}");
        assert!(!c.wt.exists());
        assert!(c.repo.git(&["branch", "--list", "topic"]).is_empty());
        for id in ["obj_1", "obj_2"] {
            let backup = c.repo.git(&[
                "for-each-ref",
                "--format=%(objectname)",
                &format!("refs/brot/backup/{id}/"),
            ]);
            assert_eq!(backup.trim(), c.repo.head().trim());
        }
        let db = rusqlite::Connection::open(&c.s.db).expect("db");
        let actions:String=db.query_row("SELECT group_concat(object_id,',') FROM (SELECT object_id FROM action_log WHERE action='clean' AND session_id=1 ORDER BY id)",[],|r|r.get(0)).expect("clean actions");
        assert_eq!(actions, "1,2");
        assert_eq!(watch(&c.s, ONCE), done);
    }

    #[test]
    fn watch_approval_is_exact_and_never_bypasses_caller_cwd() {
        let c = Case::new();
        c.cmd().args(PAIR).arg("--yes").assert().failure();
        c.cmd()
            .args(PAIR)
            .args(["--yes", "--expect-plan", "wrong"])
            .assert()
            .failure();
        c.cmd()
            .current_dir(c.wt.join("sub"))
            .args(PAIR)
            .arg("--dry-run")
            .assert()
            .failure();
        c.cmd()
            .env("BROT_SESSION", "codex:stranger")
            .args(PAIR)
            .arg("--dry-run")
            .assert()
            .failure();
        assert_eq!(watch(&c.s, &["list"])["watches"], serde_json::json!([]));
        c.intact();
    }

    #[test]
    fn watch_holds_on_new_ignored_contents_or_changed_tip() {
        for ignored in [true, false] {
            let c = Case::new();
            c.arm();
            c.end();
            if ignored {
                fs::create_dir(c.wt.join("ignored")).expect("ignored");
                fs::write(c.wt.join("ignored/local"), "never lose this").expect("ignored data");
            } else {
                Repo::at(&c.repo.root, &c.wt).commit("sub/file", "new", "new work");
                c.repo.git(&["merge", "--ff-only", "topic"]);
            }
            let held = watch(&c.s, ONCE);
            assert_eq!(held["state"], "held", "{held}");
            c.intact();
        }
    }
}
