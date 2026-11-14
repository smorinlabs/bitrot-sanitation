//! P06 through the built binary: cloud registration, `object clean`
//! (prints, runs nothing), the check command run by `object mark-cleaned`,
//! the session-start refresh that runs none, and `db import` dropping
//! check commands. Check and delete "commands" are stub scripts under the
//! test's temp directory; nothing touches a cloud or the network.
//!
//! A binary test has no terminal, so it is never `human` and cannot set a
//! check command through the CLI (P06-TS01 checks exactly that). Where a
//! test needs one, it is written into the database directly, as a human
//! would have set it.
#![cfg(unix)]
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
mod support;

use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use assert_cmd::cargo::cargo_bin_cmd;
use rusqlite::Connection;

const API: &str = "gcp/my-proj/us-central1/run.service/api";

struct Env {
    dir: PathBuf,
    db: PathBuf,
}

fn stub(dir: &Path, name: &str, body: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.to_str().unwrap().to_owned()
}

impl Env {
    fn new(label: &str) -> Self {
        let dir = support::temp_dir(label);
        Self {
            db: dir.join("data/brot/brot.db"),
            dir,
        }
    }

    fn cmd(&self) -> assert_cmd::Command {
        let mut cmd = cargo_bin_cmd!("brot");
        cmd.timeout(Duration::from_secs(30))
            .current_dir(support::isolated_cwd())
            .env("BROT_DB", &self.db)
            .env("HOME", &self.dir)
            .env("XDG_STATE_HOME", self.dir.join("state"))
            .env("XDG_DATA_HOME", self.dir.join("data"))
            .envs(support::config_env())
            .env_remove("BROT_OUTPUT")
            .env_remove("BROT_CONFIG")
            .env_remove("BROT_LOG_LEVEL");
        for key in support::SESSION_ENV {
            cmd.env_remove(key);
        }
        cmd
    }

    /// Run as session `S1` (an agent: no terminal).
    fn agent(&self, args: &[&str]) -> Output {
        self.cmd()
            .env("BROT_SESSION", "claude-code:S1")
            .args(args)
            .output()
            .unwrap()
    }

    fn marker(&self, name: &str) -> PathBuf {
        self.dir.join(format!("{name}.ran"))
    }

    /// A stub that leaves a marker when it runs, prints to both streams,
    /// and exits `code`.
    fn tracer(&self, name: &str, code: i32) -> String {
        stub(
            &self.dir,
            name,
            &format!(
                "touch '{}'\necho SECRET-STDOUT-{name}\necho SECRET-STDERR-{name} >&2\nexit {code}",
                self.marker(name).display()
            ),
        )
    }

    /// Register the cloud object `obj_1` as the agent, with `delete` as
    /// its delete command.
    fn register(&self, delete: &str) {
        let delete = format!(r#"["{delete}","run","services","delete","api"]"#);
        let out = self.agent(&[
            "object",
            "register",
            "--type",
            "cloud",
            "--provider",
            "gcp",
            "--account",
            "my-proj",
            "--region",
            "us-central1",
            "--resource-type",
            "run.service",
            "--resource-id",
            "api",
            "--delete-command",
            &delete,
        ]);
        assert!(out.status.success(), "{out:?}");
    }

    /// Set `obj_<id>`'s check command, as a human would have.
    fn set_check(&self, id: i64, argv: &[&str]) {
        let json = serde_json::to_string(argv).unwrap();
        let n = Connection::open(&self.db)
            .unwrap()
            .execute(
                "UPDATE objects SET check_command = ?1 WHERE id = ?2",
                rusqlite::params![json, id],
            )
            .unwrap();
        assert_eq!(n, 1);
    }

    fn check_runs(&self) -> Vec<serde_json::Value> {
        let conn = Connection::open(&self.db).unwrap();
        let mut stmt = conn
            .prepare("SELECT detail FROM action_log WHERE action = 'check-run' ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|d| serde_json::from_str(&d.unwrap()).unwrap())
            .collect()
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8(b.to_vec()).unwrap()
}

/// P06-TS04: `object clean` prints the delete command and executes
/// nothing: neither the delete stub nor the check stub runs, and the
/// object stays `active`.
#[test]
fn object_clean_prints_the_delete_command_and_runs_nothing() {
    let env = Env::new("cloud-clean");
    let delete = env.tracer("delete", 0);
    env.register(&delete);
    let check = env.tracer("check", 1);
    env.set_check(1, &[&check]);
    let out = env.agent(&["object", "clean", "obj_1"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        text(&out.stdout),
        format!(
            "obj_1 is a cloud resource; brot does not delete it. Run:\n  \
             {delete} run services delete api\nthen: brot object mark-cleaned obj_1\n"
        )
    );
    assert!(out.stderr.is_empty(), "{out:?}");
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        !env.marker("delete").exists(),
        "the delete command never runs"
    );
    assert!(!env.marker("check").exists(), "clean runs no check command");
    assert!(env.check_runs().is_empty());
    let status: String = Connection::open(&env.db)
        .unwrap()
        .query_row("SELECT status FROM objects WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(status, "active");
}

/// P06-TS01 through the binary: without a terminal no caller is `human`,
/// so setting a check command exits 4 with `BROT402` and writes nothing.
#[test]
fn a_caller_without_a_terminal_cannot_set_a_check_command() {
    let env = Env::new("cloud-trust");
    let check = r#"["check","api"]"#;
    let delete = r#"["gcloud","delete","api"]"#;
    let base = [
        "object",
        "register",
        API,
        "--type",
        "cloud",
        "--delete-command",
        delete,
    ];
    for extra in [&["--session", "claude-code:S1"][..], &[], &["--as-human"]] {
        let out = env
            .cmd()
            .args(base)
            .args(["--check-command", check])
            .args(extra)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(4), "{extra:?}: {out:?}");
        assert!(text(&out.stderr).contains("BROT402"), "{out:?}");
    }
    let list = env.agent(&["object", "list", "--all", "-o", "name"]);
    assert_eq!(text(&list.stdout), "", "nothing was registered");
}

/// `object mark-cleaned` runs the check command first (FR-CLOUD-6, 7):
/// exit 1 is verified gone. Its output goes to the action log only, never
/// to brot's own stdout or stderr, nor to `hook.log`.
#[test]
fn mark_cleaned_runs_the_check_and_keeps_its_output_off_the_terminal() {
    let env = Env::new("cloud-mark");
    env.register("gcloud");
    let gone = env.tracer("gone", 1);
    env.set_check(1, &[&gone, "a b;c"]);
    let out = env.agent(&["object", "mark-cleaned", "obj_1"]);
    assert!(out.status.success(), "{out:?}");
    assert!(text(&out.stdout).ends_with("[verified gone]\n"), "{out:?}");
    for stream in [&out.stdout, &out.stderr] {
        assert!(!text(stream).contains("SECRET"), "{out:?}");
    }
    assert!(env.marker("gone").exists());
    let runs = env.check_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["argv"], serde_json::json!([gone, "a b;c"]));
    assert_eq!(runs[0]["exit"], 1);
    assert_eq!(runs[0]["stdout"], "SECRET-STDOUT-gone\n");
    assert_eq!(runs[0]["stderr"], "SECRET-STDERR-gone\n");
    assert_eq!(runs[0]["program"], gone, "the program that ran");
    assert_eq!(
        runs[0]["cwd"],
        support::isolated_cwd().display().to_string(),
        "where it ran"
    );
    let log = std::fs::read_to_string(env.dir.join("state/brot/hook.log")).unwrap_or_default();
    assert!(!log.contains("SECRET"));

    // Exit 0: still exists; refused, the run recorded, the status kept.
    let exists = env.tracer("exists", 0);
    let out = env.agent(&[
        "object",
        "register",
        "gcp/p/r/t/two",
        "--type",
        "cloud",
        "--delete-command",
        r#"["gcloud","delete","two"]"#,
    ]);
    assert!(out.status.success(), "{out:?}");
    env.set_check(2, &[&exists]);
    let out = env.agent(&["object", "mark-cleaned", "obj_2"]);
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    assert!(text(&out.stderr).contains("BROT503"));
    assert!(!text(&out.stderr).contains("SECRET"));
    assert_eq!(env.check_runs().len(), 2);
}

/// FR-CLOUD-6, 7d: the session-start refresh, whether started by the hook
/// or run by hand with `--trigger session-start`, runs no check command;
/// an on-demand `blocker evaluate` does.
#[test]
fn the_session_start_refresh_runs_no_check_command() {
    let env = Env::new("cloud-refresh");
    env.register("gcloud");
    let check = env.tracer("refresh-check", 1);
    env.set_check(1, &[&check]);
    let out = env.agent(&[
        "blocker",
        "add",
        "obj_1",
        "--condition",
        "cloud-gone",
        "--ref",
        API,
    ]);
    assert!(out.status.success(), "{out:?}");

    let payload = format!(
        r#"{{"session_id":"S1","source":"resume","cwd":"{}"}}"#,
        env.dir.display()
    );
    let out = env
        .cmd()
        .args(["hook", "claude-code", "session-start"])
        .write_stdin(payload)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let out = env.agent(&["blocker", "evaluate", "--trigger", "session-start"]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        text(&out.stdout),
        "no checked blockers to evaluate in scope\n"
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        assert!(
            !env.marker("refresh-check").exists(),
            "a refresh ran the check"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(env.check_runs().is_empty());

    let out = env.agent(&["blocker", "evaluate"]);
    assert!(out.status.success(), "{out:?}");
    assert!(text(&out.stdout).contains("cloud-gone"), "{out:?}");
    assert!(env.marker("refresh-check").exists(), "on demand, it runs");
    assert_eq!(env.check_runs()[0]["purpose"], "blocker-evaluate");
}

/// `db import` drops check commands and says so; the export keeps them.
#[test]
fn import_drops_check_commands_and_says_so() {
    let env = Env::new("cloud-import");
    env.register("gcloud");
    env.set_check(1, &["check", "api"]);
    let export = env.dir.join("export.json");
    let out = env.agent(&["db", "export", "--output-file", export.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        std::fs::read_to_string(&export)
            .unwrap()
            .contains(r#"[\"check\",\"api\"]"#)
    );

    let target = env.dir.join("target.db");
    let out = env
        .cmd()
        .env("BROT_DB", &target)
        .env("BROT_SESSION", "claude-code:S1")
        .args(["db", "import", "--file", export.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        text(&out.stdout).contains("dropped the check command of obj_1"),
        "{out:?}"
    );
    let (check, delete): (Option<String>, Option<String>) = Connection::open(&target)
        .unwrap()
        .query_row(
            "SELECT check_command, delete_command FROM objects WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(check, None);
    assert!(delete.unwrap().contains("gcloud"));
}
