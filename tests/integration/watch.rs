//! P47. Every watch runs against an isolated database and disposable resources.
use crate::support::brot::Sandbox;
use serde_json::Value;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn watch(s: &Sandbox, args: &[&str]) -> Value {
    let output = s.cmd(&["watch"]).args(args).args(["-o", "json"]).assert();
    let v: Value = serde_json::from_slice(&output.get_output().stdout)
        .unwrap_or_else(|_| panic!("{output:?}"));
    let row = v.get("watch").unwrap_or(&v);
    let expected = if args[0] == "run"
        && matches!(
            row["state"].as_str(),
            Some("held" | "expired" | "uncertain")
        ) {
        5
    } else {
        0
    };
    output.code(expected);
    row.clone()
}

const ONCE: &[&str] = &["run", "watch_1", "--once"];
const VIEW: &[&str] = &["view", "watch_1"];

#[test]
fn watch_help_and_skill_route_active_worktrees_to_guarded_cleanup() {
    let s = Sandbox::new("watch-guide");
    for (args, cues) in [
        (
            &["watch", "create", "--help"][..],
            &[
                "--path-unused",
                "--session-ended",
                "--blocker-cleared",
                "--handoff-completed",
                "--pr-merged",
                "brot reconcile",
                "--action clean",
                "--dry-run",
            ][..],
        ),
        (
            &["skill", "view", "-o", "table"],
            &["brot watch", "brot skill view cleanup"],
        ),
        (&["skill", "list", "-o", "json"], &["brot watch"]),
        (
            &["skill", "view", "cleanup", "-o", "table"],
            &[
                "brot watch create --session-ended",
                "--path-unused",
                "--expect-plan",
                "--detach",
                "K305",
                "brot watch history",
                "brot watch inspect",
                "brot watch wait",
                "--object-unused",
                "--unused-for",
                "--handoff-completed",
                "--pr-merged",
                "--blocker-cleared",
            ],
        ),
        (
            &["skill", "view", "end-report", "-o", "table"],
            &[
                "brot watch list",
                "brot watch history",
                "partial",
                "brot watch explain",
                "result.receipt",
                "124",
            ],
        ),
    ] {
        let output = s.cmd(args).assert().success();
        let body = String::from_utf8_lossy(&output.get_output().stdout);
        for cue in cues {
            assert!(body.contains(cue), "{args:?} missing {cue}");
        }
    }
    assert!(!s.db.exists());
}

#[test]
fn watch_inspect_path_does_not_initialize_store() {
    let s = Sandbox::new("watch-usage");
    let dir = s.dir.join("idle");
    std::fs::create_dir(&dir).expect("directory");
    let report = watch(&s, &["inspect", "--path", dir.to_str().expect("path")]);
    assert_eq!(report["usage"]["status"], "clear", "{report}");
    assert!(!s.db.exists());
}

#[test]
fn watch_one_inventory_per_id_even_with_multiple_runners() {
    let s = Sandbox::new("watch-lock");
    let dir = s.dir.join("tree");
    std::fs::create_dir(&dir).expect("mkdir");
    let saved = watch(
        &s,
        &[
            "create",
            "--path-unused",
            dir.to_str().expect("path"),
            "--no-start",
        ],
    );
    let locks = s.db.parent().expect("db-dir").join("locks");
    std::fs::create_dir_all(&locks).expect("locks");
    let lock = std::fs::File::create(locks.join("watch_1.lock")).expect("lock");
    lock.try_lock().expect("another runner scanning");
    assert_eq!(watch(&s, ONCE), saved);
    drop(lock);
    assert_eq!(watch(&s, ONCE)["state"], "completed");
}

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
            "create",
            "--no-start",
            "--path-unused",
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
    assert_eq!(result["state"], "completed", "{result}");
    assert_eq!(
        result["history"]
            .as_array()
            .expect("history")
            .iter()
            .filter(|e| e["state"] == "running")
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
            "create",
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
    while watch(&s, VIEW)["state"] != "completed" {
        assert!(Instant::now() < until, "worker did not deliver");
        std::thread::sleep(Duration::from_millis(80));
    }
}

#[test]
fn watch_restart_after_claim_does_not_repeat_effect() {
    let s = Sandbox::new("watch-restart");
    let path = s.dir.join("empty");
    std::fs::create_dir(&path).expect("empty");
    watch(
        &s,
        &[
            "create",
            "--no-start",
            "--path-unused",
            path.to_str().expect("path"),
        ],
    );
    let db = rusqlite::Connection::open(&s.db).expect("db");
    assert_eq!(
        db.execute(
            "UPDATE meta SET value=json_set(value,'$.state','running') WHERE key='watch.v1.1'",
            []
        )
        .expect("claim"),
        1
    );
    assert_eq!(watch(&s, ONCE)["state"], "uncertain");
    assert_eq!(
        watch(&s, VIEW)["history"]
            .as_array()
            .expect("history")
            .len(),
        2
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
    watch(&s, &["create", "--no-start", "--session-ended", "ses_1"]);
    assert_eq!(watch(&s, ONCE)["state"], "waiting");
    hook("session-end");
    assert_eq!(watch(&s, VIEW)["state"], "waiting");
    assert_eq!(watch(&s, ONCE)["state"], "completed");
}

fn prepare<'a>(
    host: &'a bitrot_sanitation::command::SystemProcess,
    argv: &'a [String],
    cwd: &'a std::path::Path,
) -> impl FnOnce(Duration, Option<String>) -> bitrot_sanitation_core::ports::CommandRun + 'a {
    use bitrot_sanitation_core::ports::FileId;
    use bitrot_sanitation_core::service::watch::WatchHost;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;
    let meta = cwd.metadata().expect("approved directory");
    let digest = Sha256::digest(std::fs::read(&argv[0]).expect("approved image")).into();
    host.prepare_callback(
        argv,
        digest,
        cwd,
        FileId {
            dev: meta.dev(),
            ino: meta.ino(),
        },
    )
    .expect("prepare")
}

#[test]
fn watch_callback_uses_verified_image_and_directory_after_replacement() {
    use bitrot_sanitation::command::SystemProcess;
    use bitrot_sanitation_core::ports::CommandExit;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    let s = Sandbox::new("watch-pinned");
    let cwd = s.dir.join("approved");
    let program = s.dir.join("notify");
    fs::create_dir(&cwd).expect("fixture");
    fs::write(cwd.join("marker"), b"approved").expect("fixture");
    fs::write(
        &program,
        b"#!/bin/sh\nprintf 'original:'\n/bin/cat marker\n",
    )
    .expect("fixture");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).expect("fixture");
    let host = SystemProcess::default();
    let argv = [program.display().to_string()];
    let run = prepare(&host, &argv, &cwd);
    fs::rename(&cwd, s.dir.join("moved")).expect("fixture");
    fs::create_dir(&cwd).expect("fixture");
    fs::write(cwd.join("marker"), b"substitute").expect("fixture");
    fs::write(&program, b"#!/bin/sh\nprintf 'overwritten'\n").expect("fixture");
    fs::rename(&program, s.dir.join("old")).expect("fixture");
    fs::write(&program, b"#!/bin/sh\nprintf 'replacement'\n").expect("fixture");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).expect("fixture");
    let result = run(Duration::from_secs(5), None);
    assert_eq!(result.exit, CommandExit::Code(0), "{result:?}");
    assert_eq!(result.stdout, "original:approved");
}

#[test]
fn watch_callback_adapter_isolates_environment_cwd_and_kills_timeout() {
    use bitrot_sanitation::command::SystemProcess;
    use bitrot_sanitation_core::ports::CommandExit;
    let host = SystemProcess::default();
    let callback = |args: &[String], timeout, cwd: &std::path::Path, event| {
        let mut argv = args.to_owned();
        argv[0] = std::fs::canonicalize(&argv[0])
            .expect("program")
            .display()
            .to_string();
        prepare(&host, &argv, cwd)(timeout, event)
    };
    let result=callback(&["/bin/sh", "-c", r#"test -z "${HOME+x}" && test "$PWD" = / && test "$PATH" = /usr/bin:/bin && printf '%s' "$1""#,"helper","$PID"].map(str::to_owned),Duration::from_secs(5),std::path::Path::new("/"),None);
    assert_eq!(result.exit, CommandExit::Code(0));
    assert_eq!(result.stdout, "$PID");
    let result = callback(
        &["/bin/sleep".into(), "10".into()],
        Duration::from_millis(60),
        std::path::Path::new("/"),
        None,
    );
    assert_eq!(result.exit, CommandExit::TimedOut);
    let s = Sandbox::new("watch-callback-cwd");
    let event = r#"{"v":1,"event":"$(exit 1)"}"#;
    let result = callback(
        &["/bin/cat".into()],
        Duration::from_secs(5),
        &s.dir,
        Some(event.into()),
    );
    assert_eq!(result.stdout, event);
    assert_eq!(result.cwd, Some(s.dir.display().to_string()));
}

#[test]
fn watch_combined_trigger_and_strict_timeout() {
    let s = Sandbox::new("combined");
    s.cmd(&["db", "init"]).assert().success();
    let hook = |name: &str| {
        s.cmd(&["hook", "claude-code", name])
            .write_stdin(r#"{"session_id":"agent","source":"startup","reason":"other"}"#)
            .assert()
            .success();
    };
    hook("session-start");
    let mut child = Command::new("/bin/sh")
        .args(["-c", "read x"])
        .stdin(Stdio::piped())
        .current_dir(&s.dir)
        .spawn()
        .expect("child");
    let pid = child.id().to_string();
    let args = [
        "create",
        "--pid",
        &pid,
        "--session-ended",
        "ses_1",
        "--no-start",
    ];
    s.cmd(&["watch"])
        .args(args)
        .args(["--trigger-timeout", "10s", "--on-timeout", "evaluate"])
        .assert()
        .failure();
    watch(&s, &args);
    hook("session-end");
    assert_eq!(watch(&s, ONCE)["state"], "waiting");
    drop(child.stdin.take());
    child.wait().expect("exit");
    let done = watch(&s, ONCE);
    assert_eq!(done["state"], "completed");
    assert!(done["event"].as_str().expect("event").contains("ses_1"));
    assert!(done["event"].as_str().expect("event").contains(&pid));
}

#[test]
fn watch_duplicate_key_is_atomic_and_terminal_even_after_pid_exit() {
    let s = Sandbox::new("duplicate");
    s.cmd(&["db", "init"]).assert().success();
    let mut child = Command::new("/bin/sh")
        .args(["-c", "read x"])
        .stdin(Stdio::piped())
        .current_dir(&s.dir)
        .spawn()
        .expect("child");
    let pid = child.id().to_string();
    let args = [
        "create",
        "--pid",
        &pid,
        "--idempotency-key",
        "req-42",
        "--no-start",
    ];
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| assert_eq!(watch(&s, &args)["id"], "watch_1"));
        }
    });
    drop(child.stdin.take());
    child.wait().expect("exit");
    let done = watch(&s, ONCE);
    assert_eq!(watch(&s, &args)["history"], done["history"]);
    s.cmd(&["watch"])
        .args(args)
        .args(["--expires-in", "2h"])
        .assert()
        .failure();
    assert_eq!(
        watch(&s, &["list", "--all"])["watches"]
            .as_array()
            .expect("list")
            .len(),
        1
    );
}

#[test]
fn watch_quiet_interval_and_wait_are_independent() {
    let s = Sandbox::new("quiet");
    let dir = s.dir.join("tree");
    std::fs::create_dir(&dir).expect("mkdir");
    let args = [
        "create",
        "--path-unused",
        dir.to_str().expect("path"),
        "--unused-for",
        "1s",
        "--no-start",
    ];
    watch(&s, &args);
    let first = watch(&s, ONCE);
    assert_eq!(first["state"], "waiting");
    let timeout = s
        .cmd(&["watch", "wait", "watch_1", "--timeout", "1s", "-o", "json"])
        .assert()
        .code(124);
    let receipt: Value = serde_json::from_slice(&timeout.get_output().stdout).expect("timeout");
    assert_eq!(receipt["wait"]["outcome"], "timed-out");
    assert_eq!(watch(&s, VIEW), first);
    assert_eq!(
        watch(&s, ONCE)["state"],
        "waiting",
        "a new runner must sample a fresh interval"
    );
    watch(&s, &["run", "watch_1", "--detach"]);
    let out = watch(&s, &["wait", "watch_1", "--timeout", "15s"]);
    assert_eq!(out["state"], "completed");
    assert!(dir.exists());
}

#[test]
fn watch_wait_never_dispatches_and_reports_cancellation() {
    let s = Sandbox::new("saved");
    let dir = s.dir.join("tree");
    std::fs::create_dir(&dir).expect("mkdir");
    watch(
        &s,
        &[
            "create",
            "--path-unused",
            dir.to_str().expect("path"),
            "--no-start",
        ],
    );
    watch(&s, &["cancel", "watch_1"]);
    s.cmd(&["watch", "wait", "watch_1", "--timeout", "5s"])
        .assert()
        .code(5);
    assert_eq!(watch(&s, VIEW)["state"], "cancelled");
}

mod cleanup {
    use super::*;
    use crate::support::repo::Repo;
    use std::fs;
    use std::path::PathBuf;

    const PAIR: &[&str] = &[
        "watch",
        "create",
        "--no-start",
        "--action",
        "clean",
        "--object",
        "obj_1",
        "--object",
        "obj_2",
    ];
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
            plan["watch"]["plan_fingerprint"]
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

    fn session(c: &Case, event: &str, cwd: &std::path::Path) {
        let name = if event == "end" {
            "session-end"
        } else {
            "session-start"
        };
        c.s.cmd(&["hook", "claude-code", name])
            .write_stdin(
                serde_json::json!({
                    "session_id":"guest","source":event,"reason":"other","cwd":cwd
                })
                .to_string(),
            )
            .assert()
            .success();
    }

    fn authorize(c: &Case, extra: &[&str]) -> Value {
        let invoke = |args: &[&str]| {
            let o = c
                .cmd()
                .args(PAIR)
                .args(extra)
                .args(args)
                .args(["-o", "json"])
                .assert()
                .success();
            serde_json::from_slice::<Value>(&o.get_output().stdout).expect("fixture")["watch"]
                .clone()
        };
        let preview = invoke(&["--dry-run"]);
        invoke(&[
            "--yes",
            "--expect-plan",
            preview["plan_fingerprint"].as_str().expect("fixture"),
        ])
    }

    #[test]
    fn watch_object_unused_is_observation_only() {
        let c = Case::new();
        let w = watch(&c.s, &["create", "--object-unused", "obj_1", "--no-start"]);
        assert_eq!(w["action"]["kind"], "record");
        assert_eq!(watch(&c.s, ONCE)["state"], "waiting");
        c.end();
        assert_eq!(watch(&c.s, ONCE)["state"], "completed");
        assert_eq!(
            watch(&c.s, &["list", "--all", "--object", "obj_1"])["watches"][0]["id"],
            "watch_1"
        );
        c.intact();
    }

    #[test]
    fn watch_inspect_registered_use_and_explain_without_dispatch() {
        let c = Case::new();
        c.arm();
        let saved = watch(&c.s, VIEW);
        let mut p = Command::new("/bin/sh")
            .current_dir(c.wt.join("sub"))
            .args(["-c", "read line"])
            .stdin(Stdio::piped())
            .spawn()
            .expect("shell");
        for args in [
            &["inspect", "--object", "obj_1"][..],
            &["explain", "watch_1"],
        ] {
            let report = watch(&c.s, args);
            assert_eq!(report["usage"]["status"], "busy", "{report}");
            let users = &report["usage"]["users"];
            assert!(users.to_string().contains("ses_1"));
            assert!(users.to_string().contains(&p.id().to_string()));
            assert!(users.to_string().contains("cwd"));
        }
        drop(p.stdin.take());
        p.wait().expect("reap");
        c.end();
        let report = watch(&c.s, &["explain", "watch_1"]);
        assert_eq!(report["usage"]["status"], "clear", "{report}");
        assert_eq!(watch(&c.s, VIEW), saved);
        c.intact();
    }

    #[test]
    fn watch_safety_session_alias_and_retargeted_alias() {
        let c = Case::new();
        let alias = c.s.dir.join("shortcut");
        std::os::unix::fs::symlink(c.wt.join("sub"), &alias).expect("fixture");
        session(&c, "startup", &alias);
        c.arm();
        c.end();
        assert_eq!(watch(&c.s, ONCE)["state"], "waiting");
        fs::remove_file(&alias).expect("fixture");
        std::os::unix::fs::symlink(&c.repo.path, &alias).expect("fixture");
        assert_eq!(watch(&c.s, ONCE)["state"], "waiting");
        c.intact();
    }

    #[test]
    fn watch_safety_private_git_directory_blocks_even_after_owner_exit() {
        let c = Case::new();
        let admin = crate::support::repo::git(&c.wt, &["rev-parse", "--absolute-git-dir"]);
        let mut p = Command::new("/bin/sh")
            .current_dir(&admin)
            .args(["-c", "read line"])
            .stdin(Stdio::piped())
            .spawn()
            .expect("fixture");
        c.arm();
        c.end();
        let w = watch(&c.s, ONCE);
        drop(p.stdin.take());
        p.wait().expect("fixture");
        assert_eq!(w["state"], "waiting");
        assert!(
            w["reason"]
                .as_str()
                .expect("fixture")
                .contains(&p.id().to_string())
        );
        c.intact();
        assert_eq!(watch(&c.s, ONCE)["state"], "completed");
    }

    #[test]
    fn watch_safety_named_session_resume_invalidates_delivery() {
        let c = Case::new();
        session(&c, "startup", &c.repo.path);
        authorize(&c, &["--session-ended", "ses_2"]);
        session(&c, "end", &c.repo.path);
        assert_eq!(watch(&c.s, ONCE)["state"], "waiting");
        session(&c, "resume", &c.repo.path);
        c.end();
        let wait = watch(&c.s, ONCE);
        assert_eq!(wait["state"], "waiting");
        assert!(wait["reason"].as_str().expect("fixture").contains("ses_2"));
        c.intact();
    }

    #[test]
    fn watch_safety_audits_wait_changes_once() {
        let c = Case::new();
        session(&c, "startup", &c.wt);
        c.arm();
        watch(&c.s, ONCE);
        c.end();
        watch(&c.s, ONCE);
        let w = watch(&c.s, ONCE);
        assert_eq!(
            w["history"]
                .as_array()
                .expect("fixture")
                .iter()
                .filter(|e| e["reason"].as_str().expect("fixture").contains("ses_2"))
                .count(),
            1
        );
        c.intact();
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
        assert_eq!(done["state"], "completed", "{done}");
        assert!(!c.wt.exists());
        assert!(c.repo.git(&["branch", "--list", "topic"]).is_empty());
        for id in ["1", "2"] {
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

    #[test]
    fn watch_trigger_timeout_records_evaluation_and_still_waits_for_users() {
        let c = Case::new();
        let extra = [
            "--session-ended",
            "ses_1",
            "--trigger-timeout",
            "1s",
            "--on-timeout",
            "evaluate",
        ];
        let preview = c
            .cmd()
            .args(PAIR)
            .args(extra)
            .args(["--dry-run", "-o", "json"])
            .assert()
            .success();
        let v: Value = serde_json::from_slice(&preview.get_output().stdout).expect("preview");
        c.cmd()
            .args(PAIR)
            .args(extra)
            .args([
                "--yes",
                "--expect-plan",
                v["watch"]["plan_fingerprint"].as_str().expect("fp"),
            ])
            .assert()
            .success();
        std::thread::sleep(Duration::from_millis(1150));
        let wait = watch(&c.s, ONCE);
        assert_eq!(wait["state"], "waiting");
        c.intact();
        c.end();
        let done = watch(&c.s, ONCE);
        assert_eq!(done["state"], "completed", "{done}");
        assert!(done["history"].to_string().contains("trigger timeout"));
        assert_eq!(done["result"]["clean"].as_array().expect("steps").len(), 2);
        assert!(
            watch(&c.s, &["history", "watch_1", "--object", "obj_1"])
                .to_string()
                .contains("quarantined")
        );
    }

    #[test]
    fn watch_lists_outside_links_and_still_accepts_the_retired_override() {
        let c = Case::new();
        let link = c.wt.join("link");
        std::os::unix::fs::symlink("../outside", &link).expect("link");
        let linked = Repo::at(&c.repo.root, &c.wt);
        linked.git(&["add", "link"]);
        linked.git(&["commit", "-m", "link"]);
        c.repo.git(&["merge", "--ff-only", "topic"]);
        let plain = c
            .cmd()
            .args(PAIR)
            .args(["--dry-run", "-o", "json"])
            .assert()
            .success();
        let v: Value = serde_json::from_slice(&plain.get_output().stdout).expect("preview");
        assert_eq!(
            v["watch"]["action"]["pair"]["links"]
                .as_array()
                .expect("links")
                .len(),
            1,
            "{v}"
        );
        c.cmd()
            .args(PAIR)
            .args([
                "--dry-run",
                "--force-agent",
                "--override",
                "BROT504:dirty-tree",
                "--reason",
                "any",
            ])
            .assert()
            .failure();
        let over = [
            "--force-agent",
            "--override",
            "BROT506:escaping-symlink",
            "--reason",
            "reviewed outside link",
        ];
        let preview = c
            .cmd()
            .args(PAIR)
            .args(over)
            .args(["--dry-run", "-o", "json"])
            .assert()
            .success();
        let v: Value = serde_json::from_slice(&preview.get_output().stdout).expect("preview");
        c.cmd()
            .args(PAIR)
            .args(over)
            .args([
                "--yes",
                "--expect-plan",
                v["watch"]["plan_fingerprint"].as_str().expect("fp"),
            ])
            .assert()
            .success();
        c.end();
        let done = watch(&c.s, ONCE);
        assert_eq!(done["state"], "completed", "{done}");
        let db = rusqlite::Connection::open(&c.s.db).expect("db");
        let n:i64=db.query_row("SELECT count(*) FROM action_log WHERE action='override' AND object_id=1 AND session_id=1",[],|r|r.get(0)).expect("override action");
        assert_eq!(n, 0, "the retired key clears nothing");
    }

    #[test]
    fn watch_disabling_both_prechecks_does_not_disable_cleanup_safety() {
        let c = Case::new();
        let single = &PAIR[..7];
        let preview = c
            .cmd()
            .args(single)
            .args(["--check-at", "never", "--dry-run", "-o", "json"])
            .assert()
            .success();
        let v: Value = serde_json::from_slice(&preview.get_output().stdout).expect("preview");
        c.cmd()
            .args(single)
            .args([
                "--no-check-on-create",
                "--no-check-on-trigger",
                "--yes",
                "--expect-plan",
                v["watch"]["plan_fingerprint"].as_str().expect("fp"),
            ])
            .assert()
            .success();
        c.end();
        fs::write(c.wt.join("local"), "untracked").expect("new file");
        let held = watch(&c.s, ONCE);
        assert_eq!(held["state"], "held", "{held}");
        c.intact();
        c.cmd()
            .args([
                "watch",
                "approve",
                "watch_1",
                "--yes",
                "--expect-plan",
                "wrong",
            ])
            .assert()
            .failure();
    }

    #[test]
    fn watch_review_binds_new_plan_only_before_dispatch_and_reports_objects() {
        let c = Case::new();
        c.arm();
        for cmd in [&["object", "view", "obj_1"][..], &["status", "--offline"]] {
            c.cmd()
                .args(cmd)
                .args(["-o", "json"])
                .assert()
                .success()
                .stdout(predicates::str::contains("watch_1"));
        }
        c.end();
        Repo::at(&c.repo.root, &c.wt).commit("sub/file", "new", "also merged");
        c.repo.git(&["merge", "--ff-only", "topic"]);
        assert_eq!(watch(&c.s, ONCE)["state"], "held");
        let review = watch(&c.s, &["review", "watch_1"]);
        assert_eq!(review["revision"], 2);
        assert_eq!(watch(&c.s, VIEW)["revision"], 1);
        let fp = review["plan_fingerprint"].as_str().expect("fingerprint");
        let approve = ["watch", "approve", "watch_1", "--yes", "--expect-plan", fp];
        c.cmd()
            .env("BROT_SESSION", "codex:stranger")
            .args(approve)
            .assert()
            .failure();
        c.cmd()
            .args([
                "watch",
                "approve",
                "watch_1",
                "--yes",
                "--expect-plan",
                "wrong",
            ])
            .assert()
            .failure();
        c.cmd().args(approve).assert().success();
        let done = watch(&c.s, ONCE);
        assert_eq!(done["state"], "completed", "{done}");
        assert_eq!(done["revision"], 2);
        c.cmd().args(approve).assert().failure();
        for (id, status) in [("obj_1", "quarantined"), ("obj_2", "cleaned")] {
            let view = c
                .cmd()
                .args(["object", "view", id, "-o", "json"])
                .assert()
                .success();
            let output = String::from_utf8_lossy(&view.get_output().stdout);
            assert!(output.contains("watch_1") && output.contains(status));
        }
    }

    #[test]
    fn watch_approval_of_worktree_alone_preserves_the_branch() {
        let c = Case::new();
        let single = &PAIR[..7];
        let preview = c
            .cmd()
            .args(single)
            .args(["--dry-run", "-o", "json"])
            .assert()
            .success();
        let v: Value = serde_json::from_slice(&preview.get_output().stdout).expect("preview");
        c.cmd()
            .args(single)
            .args([
                "--yes",
                "--expect-plan",
                v["watch"]["plan_fingerprint"].as_str().expect("fp"),
            ])
            .assert()
            .success();
        c.end();
        let done = watch(&c.s, ONCE);
        assert_eq!(done["state"], "completed", "{done}");
        assert!(!c.wt.exists());
        assert!(!c.repo.git(&["branch", "--list", "topic"]).is_empty());
    }

    #[test]
    fn watch_stale_session_ancestor_is_a_file() {
        let c = Case::new();
        let stale = c.s.dir.join("old");
        fs::create_dir_all(stale.join("child")).expect("old cwd");
        session(&c, "startup", &stale.join("child"));
        fs::remove_dir(stale.join("child")).expect("remove child");
        fs::remove_dir(&stale).expect("remove old");
        fs::write(&stale, b"replaced").expect("ordinary file");
        c.end();
        let w = watch(&c.s, &["inspect", "--object", "obj_1"]);
        assert_eq!(w["usage"]["status"], "clear", "{w}");
        c.intact();
    }

    #[test]
    #[cfg(debug_assertions)]
    fn watch_late_interrupt_preserves_archive_receipt() {
        let c = Case::new();
        c.arm();
        c.end();
        let out =
            c.s.cmd(&["watch", "run", "watch_1", "--once"])
                .env("BROT_TEST_CHECKPOINT", "after-finish:sigterm")
                .assert();
        assert!(!out.get_output().status.success());
        let saved = watch(&c.s, VIEW);
        assert_eq!(saved["state"], "partial", "{saved}");
        assert_eq!(saved["result"]["clean"][0]["outcome"], "quarantined");
        assert!(!c.wt.exists());
        assert!(!c.repo.git(&["branch", "--list", "topic"]).is_empty());
    }

    #[test]
    #[cfg(debug_assertions)]
    fn watch_foreground_waits_for_branch_policy_recheck() {
        let c = Case::new();
        c.arm();
        c.end();
        let release = c.s.dir.join("release");
        let mut first = c.s.cmd(&["watch", "run", "watch_1"]);
        first
            .timeout(Duration::from_secs(45))
            .env("BROT_TEST_CHECKPOINT", "after-finish:wait")
            .env("BROT_TEST_CHECKPOINT_RESUME", &release);
        let mut second = c.s.cmd(&["watch", "run", "watch_1"]);
        second.timeout(Duration::from_secs(45));
        std::thread::scope(|scope| {
            let first = scope.spawn(move || first.output().expect("run").status.code());
            let deadline = Instant::now() + Duration::from_secs(30);
            while c.wt.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            let archived = !c.wt.exists();
            let second = scope.spawn(move || second.output().expect("second run").status.code());
            let policy = c.s.dir.join("config/brot/brot_config.toml");
            fs::create_dir_all(policy.parent().expect("config")).expect("mkdir");
            fs::write(policy, "[clean]\npolicy = \"confirm-each\"\n").expect("stricter policy");
            std::thread::sleep(Duration::from_millis(500));
            let early = second.is_finished();
            fs::write(&release, b"go").expect("resume");
            assert!(archived, "worktree was not archived before deadline");
            assert!(!early, "concurrent foreground run returned during delivery");
            assert_eq!(first.join().expect("delivery"), Some(1));
            assert_eq!(second.join().expect("wait"), Some(1));
        });
        let row = watch(&c.s, VIEW);
        assert_eq!(row["state"], "partial", "{row}");
        assert_eq!(row["result"]["clean"][0]["outcome"], "quarantined");
        assert!(!c.repo.git(&["branch", "--list", "topic"]).is_empty());
    }

    #[test]
    fn watch_named_session_resumes_during_branch_claim() {
        let c = Case::new();
        session(&c, "startup", &c.repo.path);
        authorize(&c, &["--session-ended", "ses_2"]);
        session(&c, "end", &c.repo.path);
        c.end();
        let db = rusqlite::Connection::open(&c.s.db).expect("db");
        db.execute_batch(
            "CREATE TRIGGER resume_session AFTER INSERT ON clean_claims
            WHEN NEW.object_id = 2 BEGIN
            UPDATE sessions SET liveness='active', ended_at=NULL, end_reason=NULL WHERE id=2;
            END;",
        )
        .expect("inject late session activity");
        c.s.cmd(&["watch", "run", "watch_1", "--once"])
            .assert()
            .code(1);
        let w = watch(&c.s, VIEW);
        assert_eq!(w["state"], "partial", "{w}");
        assert!(
            w["reason"].as_str().expect("reason").contains("session"),
            "{w}"
        );
        assert_eq!(w["result"]["clean"][0]["outcome"], "quarantined");
        assert!(!c.wt.exists());
        assert!(!c.repo.git(&["branch", "--list", "topic"]).is_empty());
    }

    #[test]
    fn watch_partial_archive_receipt_survives_a_failed_branch_claim() {
        let c = Case::new();
        c.arm();
        c.end();
        let db = rusqlite::Connection::open(&c.s.db).expect("db");
        db.execute_batch(
            "CREATE TRIGGER stop_branch BEFORE INSERT ON clean_claims
            WHEN NEW.object_id = 2 BEGIN SELECT RAISE(ABORT,'injected claim failure'); END;",
        )
        .expect("inject");
        c.s.cmd(&["watch", "run", "watch_1", "--once"])
            .assert()
            .code(1);
        let w = watch(&c.s, VIEW);
        assert_eq!(w["state"], "partial", "{w}");
        assert_eq!(w["result"]["clean"][0]["outcome"], "quarantined");
        assert!(!c.wt.exists());
        db.execute_batch("DROP TRIGGER stop_branch")
            .expect("restore");
        c.s.cmd(&["watch", "run", "watch_1", "--once"])
            .assert()
            .code(1);
        c.cmd()
            .args(["watch", "review", "watch_1"])
            .assert()
            .failure();
        assert_eq!(watch(&c.s, VIEW), w);
        assert!(!c.repo.git(&["branch", "--list", "topic"]).is_empty());
    }

    #[test]
    fn watch_lists_every_outside_link_and_cleans_without_an_override() {
        let c = Case::new();
        let linked = Repo::at(&c.repo.root, &c.wt);
        for n in 0..11 {
            std::os::unix::fs::symlink(format!("../outside-{n}"), c.wt.join(format!("link-{n}")))
                .expect("link");
        }
        linked.git(&["add", "."]);
        linked.git(&["commit", "-m", "links"]);
        c.repo.git(&["merge", "--ff-only", "topic"]);
        let preview = c
            .cmd()
            .args(PAIR)
            .args(["--check-at", "trigger", "--dry-run", "-o", "json"])
            .assert()
            .success();
        let v: Value = serde_json::from_slice(&preview.get_output().stdout).expect("preview");
        let w = &v["watch"];
        assert_eq!(
            w["action"]["pair"]["links"]
                .as_array()
                .expect("complete evidence")
                .len(),
            11
        );
        c.cmd()
            .args(PAIR)
            .args([
                "--check-at",
                "trigger",
                "--yes",
                "--expect-plan",
                w["plan_fingerprint"].as_str().expect("fp"),
            ])
            .assert()
            .success();
        c.end();
        let done = watch(&c.s, ONCE);
        assert_eq!(done["state"], "completed", "{done}");
        assert!(!c.wt.exists());
    }
}

#[test]
fn watch_cancel_wakes_process_runner_while_child_lives() {
    let s = Sandbox::new("watch-kernel");
    let mut child = Command::new("/bin/sh")
        .args(["-c", "read line"])
        .current_dir(&s.dir)
        .env_clear()
        .stdin(Stdio::piped())
        .spawn()
        .expect("live child");
    watch(
        &s,
        &[
            "create",
            "--pid",
            &child.id().to_string(),
            "--expires-in",
            "30s",
            "--no-start",
        ],
    );
    std::thread::scope(|scope| {
        let runner = scope.spawn(|| {
            s.cmd(&["watch", "run", "watch_1"])
                .timeout(Duration::from_secs(10))
                .assert()
                .success();
        });
        let until = Instant::now() + Duration::from_secs(6);
        while watch(&s, VIEW)["state"] != "waiting" {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(200));
        watch(&s, &["cancel", "watch_1"]);
        runner.join().expect("cancelled");
    });
    assert!(child.try_wait().expect("live").is_none());
    drop(child.stdin.take());
    child.wait().expect("reap");
    assert_eq!(watch(&s, VIEW)["state"], "cancelled");
}

/// Linux retains the PID until wait(2). In that interval the child no
/// longer holds the directory, but reading /proc/<pid>/fd can return EACCES.
#[cfg(target_os = "linux")]
#[test]
fn watch_exited_unreaped_process_releases_directory() {
    let s = Sandbox::new("watch-unreaped");
    let tree = s.dir.join("tree");
    std::fs::create_dir(&tree).expect("directory");
    let mut child = Command::new("/bin/sh")
        .args(["-c", "read line; exit 7"])
        .current_dir(&tree)
        .stdin(Stdio::piped())
        .spawn()
        .expect("child");
    let pid = child.id().to_string();
    let args = [
        "create",
        "--pid",
        &pid,
        "--path-unused",
        tree.to_str().expect("path"),
        "--no-start",
    ];
    watch(&s, &args);
    drop(child.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .expect("child state")
        .contains(") Z ")
    {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    use rustix::process::{Pid, PidfdFlags, pidfd_open};
    // Without pidfd evidence an unreadable fd table must keep holding.
    // In that case observe the first poll after the parent reaps the PID.
    if pidfd_open(Pid::from_child(&child), PidfdFlags::empty()).is_ok() {
        let report = watch(&s, &["inspect", "--path", tree.to_str().expect("path")]);
        assert_eq!(report["usage"]["status"], "clear", "{report}");
        assert_eq!(watch(&s, ONCE)["state"], "completed");
        s.cmd(&["watch"]).args(args).assert().failure();
    }
    assert_eq!(child.wait().expect("reap").code(), Some(7));
    let outcome = watch(&s, ONCE);
    assert_eq!(outcome["state"], "completed", "{outcome}");
    assert!(
        outcome["event"]
            .as_str()
            .expect("event")
            .contains("exit status unknown")
    );
    assert!(tree.exists());
}

mod lifecycle {
    use super::*;
    use std::path::PathBuf;

    fn as_session(s: &Sandbox, session: &str, args: &[&str]) -> Value {
        let out = s
            .cmd(args)
            .env("BROT_SESSION", format!("claude-code:{session}"))
            .args(["-o", "json"])
            .assert()
            .success();
        serde_json::from_slice(&out.get_output().stdout).expect("JSON")
    }

    const HANDOFF: &[&str] = &[
        "create",
        "--handoff-completed",
        "obj_1",
        "--worker",
        "ses_2",
        "--no-start",
    ];
    const COMPLETE: &[&str] = &["handoff", "complete", "obj_1", "--reason", "done"];
    const ASSIGN: &[&str] = &[
        "handoff", "assign", "obj_1", "--to", "ses_2", "--reason", "finish",
    ];
    const REVOKE: &[&str] = &["handoff", "revoke", "obj_1", "--reason", "pause"];

    fn team(s: &Sandbox) {
        file(s);
        s.cmd(&["hook", "claude-code", "session-start"])
            .write_stdin(r#"{"session_id":"worker","source":"startup"}"#)
            .assert()
            .success();
    }

    #[test]
    fn watch_handoff_only_accepts_new_reports_on_this_assignment() {
        let s = Sandbox::new("watch-team");
        team(&s);
        s.cmd(&["watch"]).args(HANDOFF).assert().failure();
        let assigned = as_session(&s, "owner", ASSIGN);
        s.cmd(&[
            "watch",
            "create",
            "--handoff-completed",
            "obj_1",
            "--worker",
            "ses_1",
            "--no-start",
        ])
        .assert()
        .failure();
        let w = watch(&s, HANDOFF);
        assert_eq!(
            w["trigger"]["assignment"],
            assigned["objects"][0]["recorded"]
        );
        as_session(&s, "other", COMPLETE);
        assert_eq!(watch(&s, ONCE)["state"], "waiting");
        let report = as_session(&s, "worker", COMPLETE);
        let done = watch(&s, ONCE);
        assert_eq!(done["state"], "completed", "{done}");
        assert_eq!(done["result"]["worker"], "ses_2");
        assert_eq!(done["result"]["receipt"], report["objects"][0]["recorded"]);
        assert_eq!(watch(&s, ONCE), done);
        s.cmd(&["watch"]).args(HANDOFF).assert().failure();
        as_session(&s, "owner", REVOKE);
        as_session(&s, "owner", ASSIGN);
        let next = watch(
            &s,
            &[
                "create",
                "--handoff-completed",
                "obj_1",
                "--worker",
                "ses_2",
                "--detach",
                "--expires-in",
                "30s",
            ],
        );
        let fresh = as_session(&s, "worker", COMPLETE);
        assert_ne!(fresh["objects"][0]["recorded"], done["result"]["receipt"]);
        assert_eq!(
            as_session(&s, "worker", COMPLETE)["objects"][0]["recorded"],
            fresh["objects"][0]["recorded"]
        );
        let waited = watch(
            &s,
            &["wait", next["id"].as_str().expect("id"), "--timeout", "15s"],
        );
        assert_eq!(waited["result"]["receipt"], fresh["objects"][0]["recorded"]);
    }

    #[test]
    fn watch_handoff_holds_on_revocation_even_if_reassigned_to_same_worker() {
        for again in [false, true] {
            let s = Sandbox::new("watch-revoke");
            team(&s);
            as_session(&s, "owner", ASSIGN);
            watch(&s, HANDOFF);
            as_session(&s, "worker", COMPLETE);
            as_session(&s, "owner", REVOKE);
            if again {
                as_session(&s, "owner", ASSIGN);
            }
            assert_eq!(watch(&s, ONCE)["state"], "held");
        }
    }

    const PR: &str = "https://github.com/org/app/pull/42";
    const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const MERGE: &[&str] = &[
        "create",
        "--pr-merged",
        "obj_1",
        "--head",
        HEAD,
        "--no-start",
    ];

    fn pull_request(s: &Sandbox) {
        use std::os::unix::fs::PermissionsExt;
        as_session(s, "owner", &["object", "register", "--type", "pr", PR]);
        let gh = s.dir.join("gh");
        std::fs::write(
            &gh,
            r#"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/calls"
test -e "$HOME/answer" || exit 1
/bin/cat "$HOME/answer"
"#,
        )
        .expect("fake gh");
        std::fs::set_permissions(gh, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    fn reconcile(s: &Sandbox, answer: &Value, dry: bool) {
        if !answer.is_null() {
            std::fs::write(s.dir.join("answer"), answer.to_string()).expect("fake response");
        }
        let mut cmd = s.cmd(&["reconcile", "--open-only", "--network"]);
        if dry {
            cmd.arg("--dry-run");
        }
        cmd.env("PATH", &s.dir)
            .env("BROT_SESSION", "claude-code:owner")
            .assert()
            .success();
        let calls = std::fs::read_to_string(s.dir.join("calls")).expect("authorized forge probe");
        assert!(
            calls
                .lines()
                .all(|c| c.contains("headRefOid") && c.contains("mergedAt") && c.ends_with(PR)),
            "{calls}"
        );
    }

    fn merged() -> Value {
        serde_json::json!({"state":"MERGED","url":PR,"headRefOid":HEAD,"mergedAt":jiff::Timestamp::now().to_string()})
    }

    #[test]
    fn watch_merge_requires_a_committed_forge_observation_of_the_reviewed_head() {
        let s = Sandbox::new("watch-merge");
        pull_request(&s);
        for invalid in ["HEAD", "abcd", "0000000000000000000000000000000000000000"] {
            s.cmd(&[
                "watch",
                "create",
                "--pr-merged",
                "obj_1",
                "--head",
                invalid,
                "--no-start",
            ])
            .assert()
            .failure();
        }
        watch(&s, MERGE);
        let waiting = watch(&s, ONCE);
        assert_eq!(waiting["state"], "waiting");
        assert!(!s.dir.join("calls").exists());
        reconcile(&s, &merged(), true);
        assert_eq!(watch(&s, ONCE), waiting);
        reconcile(
            &s,
            &serde_json::json!({"state":"OPEN","url":PR,"headRefOid":HEAD,"mergedAt":null}),
            false,
        );
        assert_eq!(watch(&s, ONCE)["state"], "waiting");
        reconcile(&s, &merged(), false);
        assert_eq!(watch(&s, VIEW)["state"], "waiting");
        let done = watch(&s, ONCE);
        assert_eq!(done["state"], "completed", "{done}");
        assert_eq!(done["result"]["url"], PR);
        assert_eq!(done["result"]["head"], HEAD);
        assert_eq!(done["result"]["event"], "pr-merged");
        assert_eq!(watch(&s, ONCE), done);
        s.cmd(&["watch"]).args(MERGE).assert().failure();
        assert_eq!(
            std::fs::read_to_string(s.dir.join("calls"))
                .expect("calls")
                .lines()
                .count(),
            3
        );
    }

    #[test]
    fn watch_merge_never_accepts_closure_drift_or_an_old_or_missing_merge_time() {
        for (key, value) in [
            ("state", Value::from("CLOSED")),
            ("headRefOid", Value::from("b".repeat(40))),
            ("mergedAt", Value::Null),
            ("mergedAt", Value::from("2001-01-01T00:00:00Z")),
            ("url", Value::from("https://github.com/org/other/pull/42")),
        ] {
            let s = Sandbox::new("watch-closed");
            pull_request(&s);
            watch(&s, MERGE);
            let mut answer = merged();
            answer[key] = value;
            reconcile(&s, &answer, false);
            let held = watch(&s, ONCE);
            assert_eq!(held["state"], "held", "{answer} {held}");
        }
    }

    #[test]
    fn watch_merge_waits_on_unavailable_forge_and_holds_on_open_head_drift() {
        for missing in [true, false] {
            let s = Sandbox::new("watch-pr-drift");
            pull_request(&s);
            watch(&s, MERGE);
            let answer = if missing {
                Value::Null
            } else {
                serde_json::json!({"state":"OPEN","url":PR,"headRefOid":"b".repeat(40)})
            };
            reconcile(&s, &answer, false);
            let row = watch(&s, ONCE);
            assert_eq!(
                row["state"],
                if missing { "waiting" } else { "held" },
                "{row}"
            );
        }
    }

    #[test]
    fn watch_merge_waits_for_verification_after_a_hook_close() {
        let s = Sandbox::new("watch-hook-close");
        pull_request(&s);
        watch(&s, MERGE);
        let payload = serde_json::json!({
            "session_id":"owner","tool_use_id":"merge","cwd":s.dir,
            "tool_name":"Bash","tool_input":{"command":format!("gh pr merge {PR} --merge")},
            "tool_response":{"stdout":"Merged","stderr":"","interrupted":false}
        });
        s.cmd(&["hook", "claude-code", "post-tool-use"])
            .env("PATH", &s.dir)
            .write_stdin(payload.to_string())
            .assert()
            .success();
        let verified: String = rusqlite::Connection::open(&s.db)
            .expect("db")
            .query_row("SELECT close_verified FROM objects WHERE id=1", [], |r| {
                r.get(0)
            })
            .expect("hook close");
        assert_eq!(verified, "unverified");
        assert_eq!(watch(&s, ONCE)["state"], "waiting");
        assert!(!s.dir.join("calls").exists());
        std::fs::write(s.dir.join("answer"), merged().to_string()).expect("response");
        s.cmd(&["reconcile", "--verify-only", "--network"])
            .env("PATH", &s.dir)
            .env("BROT_SESSION", "claude-code:owner")
            .assert()
            .success();
        let result = watch(&s, ONCE);
        assert_eq!(result["state"], "completed", "{result}");
    }

    #[test]
    fn watch_blocker_stops_if_the_latest_check_is_unknown() {
        let s = Sandbox::new("watch-check-again");
        file(&s);
        let sentinel = s.dir.join("absent");
        as_session(
            &s,
            "owner",
            &[
                "blocker",
                "add",
                "obj_1",
                "--condition",
                "path-absent",
                "--ref",
                sentinel.to_str().expect("path"),
            ],
        );
        watch(&s, &["create", "--blocker-cleared", "blk_1", "--no-start"]);
        as_session(&s, "owner", &["blocker", "evaluate", "--object", "obj_1"]);
        // An unknown recheck preserves the previous state (see next_state).
        let n = rusqlite::Connection::open(&s.db)
            .expect("db")
            .execute(
                "UPDATE blockers SET last_result='unknown' WHERE state='satisfied'",
                [],
            )
            .expect("unknown probe");
        assert_eq!(n, 1);
        assert_eq!(watch(&s, ONCE)["state"], "held");
    }

    #[test]
    fn watch_cancel_and_expiry_precede_late_lifecycle_events() {
        let s = Sandbox::new("watch-late");
        file(&s);
        as_session(&s, "owner", &["blocker", "add", "obj_1", "--text", "QA"]);
        for _ in 0..2 {
            watch(
                &s,
                &[
                    "create",
                    "--blocker-cleared",
                    "blk_1",
                    "--expires-in",
                    "1s",
                    "--no-start",
                ],
            );
        }
        watch(&s, &["cancel", "watch_1"]);
        as_session(&s, "owner", &["blocker", "resolve", "blk_1"]);
        std::thread::sleep(Duration::from_millis(1100));
        assert_eq!(watch(&s, ONCE)["state"], "cancelled");
        let expired = watch(&s, &["run", "watch_2", "--once"]);
        assert_eq!(expired["state"], "expired");
        assert!(expired["result"].is_null());
    }

    fn file(s: &Sandbox) -> PathBuf {
        let path = s.dir.join("report.txt");
        std::fs::write(&path, "keep").expect("file");
        as_session(
            s,
            "owner",
            &[
                "object",
                "register",
                "--type",
                "file",
                path.to_str().expect("path"),
            ],
        );
        path
    }

    #[test]
    fn watch_blocker_records_exact_resolution_and_never_evaluates_from_queries() {
        let s = Sandbox::new("watch-blocker");
        let path = file(&s);
        for text in ["QA", "release"] {
            as_session(&s, "owner", &["blocker", "add", "obj_1", "--text", text]);
        }
        let create = [
            "create",
            "--blocker-cleared",
            "blk_1",
            "--idempotency-key",
            "qa",
            "--no-start",
        ];
        let w = watch(&s, &create);
        assert_eq!(w["trigger"]["event"], "blocker-cleared");
        assert_eq!(w["trigger"]["object"], "obj_1");
        assert_eq!(
            watch(&s, &["list", "--object", "obj_1"])["watches"][0]["id"],
            "watch_1"
        );
        as_session(&s, "owner", &["blocker", "resolve", "blk_2"]);
        let waiting = watch(&s, ONCE);
        assert_eq!(waiting["state"], "waiting");
        as_session(
            &s,
            "owner",
            &["blocker", "resolve", "blk_1", "--note", "QA approved"],
        );
        assert!(
            watch(&s, &["explain", "watch_1"])["trigger"]
                .as_str()
                .expect("trigger")
                .contains("resolved")
        );
        assert_eq!(watch(&s, VIEW), waiting);
        let done = watch(&s, ONCE);
        assert_eq!(done["state"], "completed");
        assert_eq!(done["result"]["state"], "resolved");
        assert_eq!(done["result"]["blocker"], "blk_1");
        assert!(
            done["result"]["receipt"]
                .as_str()
                .expect("id")
                .starts_with("act_")
        );
        assert_eq!(watch(&s, ONCE), done);
        assert_eq!(watch(&s, &create)["replayed"], true);
        s.cmd(&[
            "watch",
            "create",
            "--blocker-cleared",
            "blk_1",
            "--no-start",
        ])
        .assert()
        .failure();
        assert!(path.exists());
    }

    #[test]
    fn watch_blocker_checks_fresh_satisfaction_and_history_gaps() {
        for gap in [false, true] {
            let s = Sandbox::new("watch-check");
            let path = file(&s);
            let sentinel = s.dir.join("pending");
            std::fs::write(&sentinel, "busy").expect("fixture");
            as_session(
                &s,
                "owner",
                &[
                    "blocker",
                    "add",
                    "obj_1",
                    "--condition",
                    "path-absent",
                    "--ref",
                    sentinel.to_str().expect("path"),
                ],
            );
            watch(&s, &["create", "--blocker-cleared", "blk_1", "--no-start"]);
            std::fs::remove_file(sentinel).expect("release");
            assert_eq!(
                watch(&s, ONCE)["state"],
                "waiting",
                "watch cannot evaluate a blocker"
            );
            if gap {
                rusqlite::Connection::open(&s.db)
                    .expect("db")
                    .execute(
                        "UPDATE blockers SET state='satisfied', last_result='true' WHERE id=1",
                        [],
                    )
                    .expect("state drift without a receipt");
                assert_eq!(watch(&s, ONCE)["state"], "held");
            } else {
                as_session(&s, "owner", &["blocker", "evaluate", "--object", "obj_1"]);
                let done = watch(&s, ONCE);
                assert_eq!(done["result"]["state"], "satisfied", "{done}");
                assert_eq!(
                    done["history"]
                        .as_array()
                        .expect("events")
                        .last()
                        .expect("receipt")["result"],
                    done["result"]
                );
            }
            assert!(path.exists());
        }
    }

    #[test]
    fn watch_lifecycle_registration_is_record_only_and_standalone() {
        let s = Sandbox::new("watch-reject");
        file(&s);
        as_session(&s, "owner", &["blocker", "add", "obj_1", "--text", "QA"]);
        for extra in [
            &["--exec", "/bin/true", "--yes"][..],
            &["--path-unused", "."],
            &["--action", "clean", "--object", "obj_1"],
            &["--pid", "123456"],
        ] {
            s.cmd(&[
                "watch",
                "create",
                "--blocker-cleared",
                "blk_1",
                "--no-start",
            ])
            .args(extra)
            .assert()
            .failure();
        }
        assert_eq!(
            watch(&s, &["list", "--all"])["watches"],
            serde_json::json!([])
        );
    }
}
