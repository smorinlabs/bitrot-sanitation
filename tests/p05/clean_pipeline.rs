//! `brot object clean` through the real binary (P05-T03; lane D's first
//! milestone): a `custom` object cleaned with `MarkOnly` after its
//! `no-check` refusal is cleared by name, with the `Runtime` wiring, the
//! lock file, the claim and finish transactions, the override record, the
//! signal deferral, `CliError::Reported` and the exit codes.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use std::path::Path;

use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;
use rusqlite::Connection;
use serde_json::Value;
use support::brot::Sandbox;

/// Tests that take an object lock in this process and drop it run alone:
/// while another test's `spawn` is between `fork` and `exec`, the child
/// briefly shares every open lock description of this process, so a lock
/// just dropped could still read as held to the next `brot` (spike S9).
/// Every other test holds the shared side for its whole run.
static LOCKING: std::sync::RwLock<()> = std::sync::RwLock::new(());

fn shared() -> std::sync::RwLockReadGuard<'static, ()> {
    LOCKING
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn exclusive() -> std::sync::RwLockWriteGuard<'static, ()> {
    LOCKING
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

const CLEAR: [&str; 5] = [
    "--force-agent",
    "--override",
    "BROT504:no-check",
    "--reason",
    "the job finished",
];

/// `brot <args>` as an agent session (the caller `--force-agent` is for).
fn cmd(s: &Sandbox, args: &[&str]) -> assert_cmd::Command {
    let mut c = s.cmd(args);
    c.env("CODEX_THREAD_ID", "lane-d-test");
    c
}

/// Register a `custom` object and return its ID.
fn register(s: &Sandbox, value: &str) -> String {
    let out = s
        .cmd(&[
            "object",
            "register",
            value,
            "--type",
            "custom",
            "--subtype",
            "job",
            "-o",
            "json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let v: Value = serde_json::from_slice(&out).expect("register json");
    let id = v["object"]["id"]
        .as_str()
        .or_else(|| v["id"].as_str())
        .unwrap_or_else(|| panic!("no id in {v}"))
        .to_owned();
    // A registration by this caller needs validation (stage 3 refuses it).
    cmd(s, &["object", "validate", &id]).assert().success();
    id
}

fn db(s: &Sandbox) -> Connection {
    Connection::open(&s.db).expect("open db")
}

fn status(s: &Sandbox, id: &str) -> String {
    let n: i64 = id.trim_start_matches("obj_").parse().unwrap();
    db(s)
        .query_row("SELECT status FROM objects WHERE id = ?1", [n], |r| {
            r.get(0)
        })
        .unwrap()
}

fn count(s: &Sandbox, sql: &str) -> i64 {
    db(s).query_row(sql, [], |r| r.get(0)).unwrap()
}

fn actions(s: &Sandbox, kind: &str) -> Vec<Value> {
    let c = db(s);
    let mut st = c
        .prepare("SELECT detail FROM action_log WHERE action = ?1 ORDER BY id")
        .unwrap();
    st.query_map([kind], |r| r.get::<_, String>(0))
        .unwrap()
        .map(|d| serde_json::from_str(&d.unwrap()).unwrap())
        .collect()
}

fn lock_file(s: &Sandbox, id: &str) -> std::path::PathBuf {
    s.db.parent()
        .unwrap()
        .join("locks")
        .join(format!("{id}.lock"))
}

/// The milestone: a clean of a `custom` object, cleared by name, ends
/// `cleaned`, writes the claim and finish (no claim row is left), the
/// `override` action and the `clean` action, and creates the lock file.
#[test]
fn t03_a_custom_object_is_cleaned_with_its_refusal_cleared_by_name() {
    let _serial = shared();
    let s = Sandbox::new("clean-custom");
    let id = register(&s, "job-42");
    let mut args = vec!["object", "clean", id.as_str()];
    args.extend(CLEAR);
    cmd(&s, &args)
        .assert()
        .success()
        .stdout(contains(format!("{id} cleaned")).and(contains("effect: record as cleaned")));
    assert_eq!(status(&s, &id), "cleaned");
    assert_eq!(count(&s, "SELECT count(*) FROM clean_claims"), 0);
    assert!(lock_file(&s, &id).is_file(), "the lock file stays");
    let o = actions(&s, "override");
    assert_eq!(o.len(), 1, "{o:?}");
    assert_eq!(o[0]["reason"], "the job finished");
    assert_eq!(o[0]["flag"], "--force-agent");
    assert_eq!(o[0]["cleared"], serde_json::json!(["BROT504:no-check"]));
    assert_eq!(o[0]["variant"], serde_json::json!(["MarkOnly"]));
    let c = actions(&s, "clean");
    assert_eq!(c.len(), 1, "{c:?}");
    assert_eq!(c[0]["cleared"], serde_json::json!(["BROT504:no-check"]));
    assert_eq!(c[0]["effects"][0]["effect"], "MarkOnly", "{}", c[0]);
    // `! overridden` while the override action exists (P05-TS07).
    s.cmd(&["object", "list", "--all", "--status", "cleaned"])
        .assert()
        .stdout(contains("overridden"));
    // A second clean refuses at stage 1.
    cmd(&s, &args).assert().code(5).stderr(contains("BROT503"));
}

/// P05-TS07 and P05-TS20: without the override the type check's
/// `no-check` refusal stops the clean (`BROT504`, exit 5) and nothing is
/// written; flag errors are `BROT201`, exit 2.
#[test]
fn ts07_without_the_override_the_refusal_stops_and_writes_nothing() {
    let _serial = shared();
    let s = Sandbox::new("clean-refused");
    let id = register(&s, "job-1");
    let before = count(&s, "SELECT count(*) FROM action_log");
    cmd(&s, &["object", "clean", &id])
        .assert()
        .code(5)
        .stderr(contains("BROT504").and(contains("BROT504:no-check")));
    cmd(
        &s,
        &[
            "object",
            "clean",
            &id,
            "--force-agent",
            "--override",
            "BROT504:no-check",
        ],
    )
    .assert()
    .code(2)
    .stderr(contains("BROT201").and(contains("--reason")));
    cmd(
        &s,
        &["object", "clean", &id, "--override", "BROT504:no-check"],
    )
    .assert()
    .code(2)
    .stderr(contains("BROT201"));
    cmd(
        &s,
        &[
            "object",
            "clean",
            &id,
            "--force",
            "--override",
            "BROT504:no-check",
        ],
    )
    .assert()
    .code(4)
    .stderr(contains("BROT402"));
    assert_eq!(status(&s, &id), "active");
    assert_eq!(count(&s, "SELECT count(*) FROM action_log"), before);
    assert!(
        !lock_file(&s, &id).exists(),
        "no lock is taken before stage 10"
    );
}

/// P05-TS20: an unregistered ID is `BROT301`, exit 3; with several IDs the
/// command goes past a failed object, prints every result and exits 1;
/// `--fail-fast` stops at the first failure with its code.
#[test]
fn ts20_batches_continue_past_a_failure_and_exit_1() {
    let _serial = shared();
    let s = Sandbox::new("clean-batch");
    let a = register(&s, "job-a");
    let b = register(&s, "job-b");
    cmd(&s, &["object", "clean", "obj_999"])
        .assert()
        .code(3)
        .stderr(contains("BROT301"));
    let mut args = vec!["object", "clean", "obj_999", a.as_str()];
    args.extend(CLEAR);
    cmd(&s, &args)
        .assert()
        .code(1)
        .stdout(contains("obj_999 refused BROT301").and(contains(format!("{a} cleaned"))));
    assert_eq!(status(&s, &a), "cleaned");
    // The batch's exit 1 carries no code of its own: nothing printed names
    // BROT000 (stdout holds each object's code, stderr stays empty).
    let c = register(&s, "job-c");
    let mut args = vec!["object", "clean", "obj_997", c.as_str(), "-o", "json"];
    args.extend(CLEAR);
    let out = cmd(&s, &args).assert().code(1).get_output().clone();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(
        stdout.contains("BROT301") && !stdout.contains("BROT000"),
        "{stdout}"
    );
    assert!(stderr.is_empty(), "{stderr}");
    let mut args = vec!["object", "clean", "--fail-fast", "obj_998", b.as_str()];
    args.extend(CLEAR);
    cmd(&s, &args)
        .assert()
        .code(3)
        .stdout(contains("obj_998 refused BROT301").and(contains(b.as_str()).not()));
    assert_eq!(status(&s, &b), "active");
}

/// P05-TS08 and P05-TS30 (pipeline side): a dry run prints the plan, exits
/// 0, and writes nothing: no claim, no lock file, no action, no status
/// change. With the refusal left uncleared it prints the refusal with its
/// key and exits with its code.
#[test]
fn ts08_a_dry_run_prints_the_plan_and_writes_nothing() {
    let _serial = shared();
    let s = Sandbox::new("clean-dry");
    let id = register(&s, "job-dry");
    let before = count(&s, "SELECT count(*) FROM action_log");
    let mut args = vec!["object", "clean", id.as_str(), "--dry-run"];
    args.extend(CLEAR);
    cmd(&s, &args).assert().success().stdout(
        contains(format!("{id} planned"))
            .and(contains("mode: not applicable"))
            .and(contains("refusal: BROT504:no-check (cleared)")),
    );
    let out = s
        .cmd(&["object", "clean", &id, "--dry-run", "-o", "json"])
        .assert()
        .code(5)
        .get_output()
        .stdout
        .clone();
    let v: Value = serde_json::from_slice(&out).unwrap();
    let o = &v["clean"]["objects"][0];
    assert_eq!(o["code"], "BROT504");
    assert_eq!(o["plan"]["refusals"][0]["key"], "BROT504:no-check");
    assert_eq!(o["plan"]["refusals"][0]["cleared"], false);
    assert_eq!(status(&s, &id), "active");
    assert_eq!(count(&s, "SELECT count(*) FROM action_log"), before);
    assert!(!lock_file(&s, &id).exists());
    assert!(!s.db.parent().unwrap().join("locks").exists());
    // An unknown calling session is not inserted by a dry run (§9.3).
    let sessions = count(&s, "SELECT count(*) FROM sessions");
    let mut args = vec!["object", "clean", id.as_str(), "--dry-run"];
    args.extend(CLEAR);
    s.cmd(&args)
        .env("CODEX_THREAD_ID", "never-seen-before")
        .assert()
        .success();
    assert_eq!(count(&s, "SELECT count(*) FROM sessions"), sessions);
    assert_eq!(count(&s, "SELECT count(*) FROM action_log"), before);
}

/// P05-TS14 and plan risk 1, through the binary: SIGINT before the claim
/// (`after-lock`) writes nothing and exits 130.
#[test]
fn ts14_sigint_before_the_claim_writes_nothing() {
    let _serial = shared();
    // P06 review m4: SIGHUP too (`BROT903`, exit 129). A signal's exit
    // prints no error line; the status is the code's.
    for (signal, code) in [("sigint", 130), ("sighup", 129)] {
        let s = Sandbox::new("clean-sig-lock");
        let id = register(&s, "job-s1");
        let before = count(&s, "SELECT count(*) FROM action_log");
        let mut args = vec!["object", "clean", id.as_str()];
        args.extend(CLEAR);
        cmd(&s, &args)
            .env("BROT_TEST_CHECKPOINT", format!("after-lock:{signal}"))
            .assert()
            .code(code);
        assert_eq!(status(&s, &id), "active", "{signal}");
        assert_eq!(count(&s, "SELECT count(*) FROM clean_claims"), 0);
        assert_eq!(count(&s, "SELECT count(*) FROM action_log"), before);
    }
}

/// P05-TS14: SIGINT (and SIGTERM, SIGHUP) after the claim, before the
/// point of no return, releases the claim and exits 130 (143, 129); the `override` action
/// stays; a second clean is not `BROT508` and succeeds.
#[test]
fn ts14_a_signal_after_the_claim_releases() {
    let _serial = shared();
    for (signal, code) in [("sigint", 130), ("sigterm", 143), ("sighup", 129)] {
        let s = Sandbox::new("clean-sig-claim");
        let id = register(&s, "job-s2");
        let mut args = vec!["object", "clean", id.as_str()];
        args.extend(CLEAR);
        cmd(&s, &args)
            .env("BROT_TEST_CHECKPOINT", format!("after-claim:{signal}"))
            .assert()
            .code(code);
        assert_eq!(status(&s, &id), "active", "{signal}");
        assert_eq!(count(&s, "SELECT count(*) FROM clean_claims"), 0);
        let released = actions(&s, "clean");
        assert_eq!(released.len(), 1, "{released:?}");
        assert_eq!(released[0]["outcome"], "released");
        assert_eq!(actions(&s, "override").len(), 1, "the override is kept");
        cmd(&s, &args).assert().success();
        assert_eq!(status(&s, &id), "cleaned");
    }
}

/// P05-TS14: SIGINT after the point of no return (`before-finish`) still
/// finishes step 10d and then exits 130.
#[test]
fn ts14_sigint_after_the_point_of_no_return_finishes_then_exits_130() {
    let _serial = shared();
    let s = Sandbox::new("clean-sig-finish");
    let id = register(&s, "job-s3");
    let mut args = vec!["object", "clean", id.as_str()];
    args.extend(CLEAR);
    cmd(&s, &args)
        .env("BROT_TEST_CHECKPOINT", "before-finish:sigint")
        .assert()
        .code(130)
        .stdout(contains(format!("{id} cleaned")));
    assert_eq!(status(&s, &id), "cleaned");
    assert_eq!(count(&s, "SELECT count(*) FROM clean_claims"), 0);
}

/// P05-TS15: a second process that holds the object's lock (here this test,
/// through the same lock file) makes the clean refuse with `BROT508`,
/// writing nothing.
#[test]
fn ts15_a_held_lock_refuses_with_brot508() {
    let _serial = exclusive();
    use bitrot_sanitation::locks::FileLocks;
    use bitrot_sanitation_core::model::ObjectId;
    use bitrot_sanitation_core::ports::{LockMode, LockName, LockPort};
    let s = Sandbox::new("clean-locked");
    let id = register(&s, "job-l");
    let n: i64 = id.trim_start_matches("obj_").parse().unwrap();
    let locks = FileLocks {
        dir: s.db.parent().unwrap().join("locks"),
    };
    let held = locks
        .try_lock(LockName::Object(ObjectId(n)), LockMode::Exclusive)
        .unwrap()
        .expect("free");
    let mut args = vec!["object", "clean", id.as_str()];
    args.extend(CLEAR);
    cmd(&s, &args).assert().code(5).stderr(contains("BROT508"));
    assert_eq!(status(&s, &id), "active");
    assert_eq!(count(&s, "SELECT count(*) FROM clean_claims"), 0);
    drop(held);
    // Under plain parallel `cargo test`, a sibling test's `fork`/`exec` can
    // briefly hold the fd before `O_CLOEXEC` closes it; wait until free.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while locks.held_elsewhere(LockName::Object(ObjectId(n))).unwrap()
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    cmd(&s, &args).assert().success();
}

/// P05-TS15: the lock file is under `<db-dir>`, the resolved database
/// directory, when `BROT_DB` names the database through a symlink.
#[test]
fn ts15_the_lock_follows_the_resolved_database_path() {
    let _serial = shared();
    let s = Sandbox::new("clean-link");
    let id = register(&s, "job-link");
    let links = s.dir.join("links");
    std::fs::create_dir_all(&links).unwrap();
    let link = links.join("registry-link.db");
    std::os::unix::fs::symlink(&s.db, &link).unwrap();
    let mut args = vec!["object", "clean", id.as_str()];
    args.extend(CLEAR);
    cmd(&s, &args).env("BROT_DB", &link).assert().success();
    assert!(lock_file(&s, &id).is_file());
    assert!(!Path::new(&links).join("locks").exists());
}

/// P05-TS15: while a clean is paused between steps 10a and 10c (another
/// process, holding the lock and the claim), a second `object clean`,
/// `object restore` and `quarantine purge` change nothing: the clean and
/// the restore refuse with `BROT508`, the purge has nothing to do.
#[test]
fn ts15_a_paused_clean_holds_off_the_other_commands() {
    let _serial = shared();
    let s = Sandbox::new("clean-paused");
    let id = register(&s, "job-p");
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_brot"))
        .args(["object", "clean", &id])
        .args(CLEAR)
        .env("HOME", &s.dir)
        .env("XDG_CONFIG_HOME", s.dir.join("config"))
        .env("XDG_CONFIG_DIRS", s.dir.join("config-dirs"))
        .env("XDG_DATA_HOME", s.dir.join("xdg-data"))
        .env("XDG_STATE_HOME", s.dir.join("state"))
        .env("XDG_CACHE_HOME", s.dir.join("cache"))
        .env("BROT_DB", &s.db)
        .env_remove("BROT_CONFIG")
        .env_remove("BROT_OUTPUT")
        .env_remove("BROT_SESSION")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env_remove("MUSE_SESSION_ID")
        .env_remove("OPENCODE_SESSION_ID")
        .env_remove("ANTIGRAVITY_CONVERSATION_ID")
        .env_remove("BORG1_SESSION_ID")
        .env_remove("PI_SESSION_ID")
        .env_remove("DSH_SESSION_ID")
        .env("CODEX_THREAD_ID", "lane-d-test")
        .env("BROT_TEST_CHECKPOINT", "after-claim:pause")
        .current_dir(&s.dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("start brot");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    while count(&s, "SELECT count(*) FROM clean_claims") == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "the clean never claimed"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let checks = || {
        let mut args = vec!["object", "clean", id.as_str()];
        args.extend(CLEAR);
        cmd(&s, &args).assert().code(5).stderr(contains("BROT508"));
        cmd(&s, &["object", "restore", &id])
            .assert()
            .code(5)
            .stderr(contains("BROT508"));
        cmd(&s, &["quarantine", "purge", "--yes"])
            .assert()
            .success();
    };
    let before = count(&s, "SELECT count(*) FROM action_log");
    checks();
    let after = count(&s, "SELECT count(*) FROM action_log");
    let still = status(&s, &id);
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(after, before, "nothing was written");
    assert_eq!(still, "cleaning");
}

mod slow {
    use super::{CLEAR, Sandbox, count, register, shared, status};

    /// Run `brot <args>` on a pseudo-terminal, wait for the stage-9
    /// prompt, send SIGINT without pressing Enter, and report how it ended.
    const PTY: &str = r#"
import os, pty, select, signal, sys, time
pid, fd = pty.fork()
if pid == 0:
    os.execvp(sys.argv[1], sys.argv[1:])
buf = b""
end = time.time() + 20
while b"[y/N]" not in buf and time.time() < end:
    r, _, _ = select.select([fd], [], [], 0.1)
    if r:
        try:
            buf += os.read(fd, 4096)
        except OSError:
            break
prompted = b"[y/N]" in buf
send = os.environ.get("PTY_SEND_HEX")
if send is None:
    os.kill(pid, signal.SIGINT)
else:
    os.write(fd, bytes.fromhex(send))
end = time.time() + 5
while True:
    p, st = os.waitpid(pid, os.WNOHANG)
    if p:
        break
    if time.time() > end:
        os.kill(pid, signal.SIGKILL)
        os.waitpid(pid, 0)
        print("HUNG", prompted)
        sys.exit(0)
    r, _, _ = select.select([fd], [], [], 0.05)
    if r:
        try:
            buf += os.read(fd, 4096)
        except OSError:
            pass
while True:
    r, _, _ = select.select([fd], [], [], 0.05)
    if not r:
        break
    try:
        chunk = os.read(fd, 4096)
    except OSError:
        break
    if not chunk:
        break
    buf += chunk
code = os.WEXITSTATUS(st) if os.WIFEXITED(st) else 128 + os.WTERMSIG(st)
print("EXIT", code, prompted, "BROT205" if b"BROT205" in buf else "-")
"#;

    /// `brot object clean` of a fresh object at a pseudo-terminal: `send`
    /// is typed at the prompt (`None`: SIGINT instead). The report line, and
    /// whether anything was written (status, claims, actions unchanged).
    fn at_prompt(label: &str, send: Option<&[u8]>) -> Option<(String, bool)> {
        if std::process::Command::new("python3")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: python3 is not available for the pseudo-terminal");
            return None;
        }
        let s = Sandbox::new(label);
        let id = register(&s, "job-pty");
        let before = count(&s, "SELECT count(*) FROM action_log");
        let mut args = vec![
            env!("CARGO_BIN_EXE_brot").to_owned(),
            "object".to_owned(),
            "clean".to_owned(),
            id.clone(),
        ];
        args.extend(CLEAR.iter().map(|a| (*a).to_owned()));
        let mut cmd = std::process::Command::new("python3");
        cmd.arg("-c")
            .arg(PTY)
            .args(&args)
            .env("HOME", &s.dir)
            .env("XDG_CONFIG_HOME", s.dir.join("config"))
            .env("XDG_CONFIG_DIRS", s.dir.join("config-dirs"))
            .env("XDG_DATA_HOME", s.dir.join("xdg-data"))
            .env("XDG_STATE_HOME", s.dir.join("state"))
            .env("XDG_CACHE_HOME", s.dir.join("cache"))
            .env("BROT_DB", &s.db)
            .env_remove("BROT_CONFIG")
            .env_remove("BROT_OUTPUT")
            .env_remove("BROT_SESSION")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("MUSE_SESSION_ID")
            .env_remove("OPENCODE_SESSION_ID")
            .env_remove("ANTIGRAVITY_CONVERSATION_ID")
            .env_remove("BORG1_SESSION_ID")
            .env_remove("PI_SESSION_ID")
            .env_remove("DSH_SESSION_ID")
            .env("CODEX_THREAD_ID", "lane-d-test")
            .current_dir(&s.dir);
        match send {
            Some(bytes) => {
                let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
                cmd.env("PTY_SEND_HEX", hex);
            }
            None => {
                cmd.env_remove("PTY_SEND_HEX");
            }
        }
        let out = cmd.output().expect("run python3");
        let report = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let unchanged = status(&s, &id) == "active"
            && count(&s, "SELECT count(*) FROM clean_claims") == 0
            && count(&s, "SELECT count(*) FROM action_log") == before;
        Some((report, unchanged))
    }

    /// Review 2, R2-N4: Ctrl-C at the confirmation prompt ends the command
    /// at once (exit 130) with nothing written, without Enter.
    #[test]
    #[ignore = "slow: a pseudo-terminal through python3"]
    fn r2n4_sigint_at_the_prompt_exits_130_at_once() {
        let _serial = shared();
        let Some((report, unchanged)) = at_prompt("clean-pty", None) else {
            return;
        };
        assert_eq!(report, "EXIT 130 True -", "{report}");
        assert!(unchanged, "nothing was written");
    }

    /// Review 3, "Tests" item 6: every way the person's answer can end
    /// without a yes is a declined confirmation (`BROT205`, exit 2), with
    /// nothing written. Ctrl-D (`0x04`) is the end of input at a terminal:
    /// at once, after `ye`, and after a `y` with no newline (an answer is a
    /// whole line); also an empty line and a line that is no answer.
    #[test]
    #[ignore = "slow: a pseudo-terminal through python3"]
    fn r3_an_answer_that_is_not_yes_is_declined_and_writes_nothing() {
        let _serial = shared();
        for (label, send) in [
            ("eof", &b"\x04"[..]),
            ("ye-eof", b"ye\x04\x04"),
            ("y-eof", b"y\x04\x04"),
            ("empty", b"\n"),
            ("maybe", b"maybe\n"),
        ] {
            let Some((report, unchanged)) = at_prompt(&format!("clean-pty-{label}"), Some(send))
            else {
                return;
            };
            assert_eq!(report, "EXIT 2 True BROT205", "{label}: {report}");
            assert!(unchanged, "{label}: nothing was written");
        }
        // And a whole `y` line consents: the harness can tell the two apart.
        let Some((report, _)) = at_prompt("clean-pty-yes", Some(b"y\n")) else {
            return;
        };
        assert_eq!(report, "EXIT 0 True -", "{report}");
    }
}
