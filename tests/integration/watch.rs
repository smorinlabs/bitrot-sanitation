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
