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
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use assert_cmd::cargo::cargo_bin_cmd;
use rusqlite::Connection;

const API: &str = "gcp/my-proj/us-central1/run.service/api";

struct Env {
    dir: support::TempDirGuard,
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
        support::set_check_as_human(&self.db, id, &serde_json::to_string(argv).unwrap());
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

/// Design §9.3 through the binary (P05 could not test it before P06):
/// `object clean`, in a dry run and in a real run, runs no check command.
/// A `cloud-gone` blocker whose cloud object has a real check command is
/// listed as `not evaluated` and keeps its state, no `check-run` row is
/// written, and the cloud object's own clean runs none at step 2b either.
#[test]
fn object_clean_runs_no_check_command_and_says_not_evaluated() {
    let env = Env::new("cloud-not-evaluated");
    let delete = env.tracer("delete", 0);
    env.register(&delete);
    let check = env.tracer("check", 0);
    env.set_check(1, &[&check]);
    let out = env.agent(&[
        "object",
        "register",
        "--type",
        "cloud",
        "gcp/my-proj/us-central1/run.service/b",
        "--delete-command",
        &format!(r#"["{delete}","b"]"#),
    ]);
    assert!(out.status.success(), "{out:?}");
    let out = env.agent(&[
        "blocker",
        "add",
        "obj_2",
        "--condition",
        "cloud-gone",
        "--ref",
        API,
    ]);
    assert!(out.status.success(), "{out:?}");
    for dry in [true, false] {
        let mut args = vec!["object", "clean", "obj_2"];
        if dry {
            args.push("--dry-run");
        }
        let out = env.agent(&args);
        assert_eq!(out.status.code(), Some(5), "{dry}: an open blocker refuses");
        let stderr = text(&out.stderr);
        assert!(stderr.contains("BROT503"), "{stderr}");
        assert!(
            stderr.contains(&format!(
                "not evaluated: blk_1 (cloud-gone {API}): object clean runs no check command"
            )),
            "{dry}: {stderr}"
        );
    }
    // Satisfy the blocker by hand, as an on-demand evaluation would have.
    let conn = Connection::open(&env.db).unwrap();
    conn.execute("UPDATE blockers SET state = 'satisfied' WHERE id = 1", [])
        .unwrap();
    conn.execute("UPDATE objects SET status = 'active' WHERE id = 2", [])
        .unwrap();
    drop(conn);
    for dry in [true, false] {
        let mut args = vec!["object", "clean", "obj_2"];
        if dry {
            args.push("--dry-run");
        }
        let out = env.agent(&args);
        assert!(out.status.success(), "{out:?}");
        let stdout = text(&out.stdout);
        assert!(
            stdout.contains(&format!(
                "  blocker blk_1 (cloud-gone {API}, satisfied): not evaluated: object clean runs \
                 no check command"
            )),
            "{stdout}"
        );
        args[2] = "obj_1";
        let out = env.agent(&args);
        assert!(out.status.success(), "{out:?}");
    }
    std::thread::sleep(Duration::from_millis(200));
    assert!(!env.marker("check").exists(), "no check command ran");
    assert!(!env.marker("delete").exists(), "no delete command ran");
    assert!(env.check_runs().is_empty(), "no check-run action");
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
    let stdout = text(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    // Through the P05 pipeline: a print-only plan.
    assert_eq!(
        (lines[0], lines[1], lines[2], lines[3], lines[4], lines[6]),
        (
            "obj_1 printed",
            "  mode: not applicable",
            "  policy: auto",
            "  risk: low",
            format!("  run: {delete} run services delete api").as_str(),
            "  then: brot object mark-cleaned obj_1"
        ),
        "{stdout}"
    );
    assert!(
        lines[5].starts_with("  set by: agent, session ses_1, at "),
        "{stdout}"
    );
    assert_eq!(lines.len(), 7);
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

/// Contract case C6 (design §6.3) for `cloud`, through the binary: its
/// check raises no refusal, so an override that names another type's
/// overridable key clears nothing (it is listed as unused) and the delete
/// command is printed; a never-overridable key is `BROT201`, exit 2, with
/// nothing written. A cloud object has no path, so no deny entry applies.
#[test]
fn c6_cloud_has_no_refusal_to_clear_and_a_never_overridable_key_is_a_usage_error() {
    let env = Env::new("cloud-c6");
    let delete = env.tracer("delete", 0);
    env.register(&delete);
    let out = env.agent(&[
        "object",
        "clean",
        "obj_1",
        "--force-agent",
        "--override",
        "BROT504:dirty-tree",
        "--reason",
        "C6",
    ]);
    assert!(out.status.success(), "{out:?}");
    let stdout = text(&out.stdout);
    assert!(stdout.starts_with("obj_1 printed\n"), "{stdout}");
    assert!(
        stdout.contains("  unused override: BROT504:dirty-tree"),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("  run: {delete} run services delete api")),
        "{stdout}"
    );
    let actions = |conn: &Connection| -> i64 {
        conn.query_row("SELECT count(*) FROM action_log", [], |r| r.get(0))
            .unwrap()
    };
    let before = actions(&Connection::open(&env.db).unwrap());
    let out = env.agent(&[
        "object",
        "clean",
        "obj_1",
        "--force-agent",
        "--override",
        "BROT504:locked",
        "--reason",
        "C6",
    ]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(text(&out.stderr).contains("BROT201"), "{out:?}");
    assert_eq!(actions(&Connection::open(&env.db).unwrap()), before);
    std::thread::sleep(Duration::from_millis(200));
    assert!(!env.marker("delete").exists(), "nothing runs");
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
        runs[0]["cwd"], "/",
        "where it ran: always the root directory (P09-T04)"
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
    // A blocker the refresh does evaluate, so the hook really starts one
    // (review F6): a cloud-gone blocker alone starts none.
    let absent = env.dir.join("absent-file");
    let out = env.agent(&[
        "blocker",
        "add",
        "obj_1",
        "--condition",
        "path-absent",
        "--ref",
        absent.to_str().unwrap(),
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
    // The child ran: its namespaced lock file exists and it recorded the
    // path-absent result; then it exited (the lock is free again).
    let lock = bitrot_sanitation::refresh::lock_path(
        &env.dir.join("state/brot/refresh"),
        &env.db,
        bitrot_sanitation_core::model::SessionId(1),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let evaluated: i64 = Connection::open(&env.db)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM action_log WHERE action = 'blocker-evaluate'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let free = std::fs::File::open(&lock).is_ok_and(|f| f.try_lock().is_ok());
        if evaluated > 0 && free {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the hook started no refresh that evaluated (lock exists: {})",
            lock.exists()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(lock.exists());
    assert!(
        !env.marker("refresh-check").exists(),
        "the hook-started refresh ran the check"
    );
    assert!(env.check_runs().is_empty());
    let out = env.agent(&["blocker", "evaluate", "--trigger", "session-start"]);
    assert!(out.status.success(), "{out:?}");
    assert!(
        !text(&out.stdout).contains("cloud-gone"),
        "the refresh leaves cloud-gone out: {out:?}"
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

/// Review F7: the check command's stdin is null, even when brot's own
/// stdin carries data (under `cargo nextest` a test's stdin is already
/// null, so this pipes data in on purpose).
#[test]
fn the_check_command_reads_nothing_from_brots_stdin() {
    let env = Env::new("cloud-stdin");
    env.register("gcloud");
    let read = env.dir.join("read.txt");
    let check = stub(
        &env.dir,
        "reader",
        &format!("cat > '{}'\nexit 1", read.display()),
    );
    env.set_check(1, &[&check]);
    let out = env
        .cmd()
        .env("BROT_SESSION", "claude-code:S1")
        .args(["object", "mark-cleaned", "obj_1"])
        .write_stdin("DATA-ON-BROTS-STDIN\n")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        std::fs::read_to_string(&read).unwrap(),
        "",
        "it read nothing"
    );
}

/// Review F8: a cloud locator holding a newline and an escape sequence
/// forges no table row and sends no control character, in `object view`
/// and `object list` (the shared row writer, merged from P08).
#[test]
fn a_hostile_resource_id_forges_no_table_row() {
    let env = Env::new("cloud-forge");
    let id = "x\n  delete command: FORGED\u{1b}[8m";
    let out = env.agent(&[
        "object",
        "register",
        "--type",
        "cloud",
        "--provider",
        "gcp",
        "--account",
        "p",
        "--region",
        "r",
        "--resource-type",
        "t",
        "--resource-id",
        id,
        "--delete-command",
        r#"["gcloud","delete","x"]"#,
    ]);
    assert!(out.status.success(), "{out:?}");
    for args in [
        &["object", "view", "obj_1"][..],
        &["object", "list", "--all"],
    ] {
        let out = env.agent(args);
        assert!(out.status.success(), "{out:?}");
        let table = text(&out.stdout);
        assert!(
            !table.chars().any(|c| c.is_control() && c != '\n'),
            "{args:?}: {table:?}"
        );
        assert!(
            !table
                .lines()
                .any(|l| l.starts_with("  delete command: FORGED")),
            "{args:?}: a forged row: {table}"
        );
    }
    let view = text(&env.agent(&["object", "view", "obj_1"]).stdout);
    assert_eq!(
        view.lines()
            .filter(|l| l.starts_with("  delete command:"))
            .count(),
        1,
        "{view}"
    );
}

/// Review round 2, F3 route 2 end to end: a check command written into the
/// database file with a plain `UPDATE` (no action set it) never runs, under
/// `doctor --fix`; the object is not marked gone and the refusal is logged.
#[test]
fn a_check_command_written_into_the_database_never_runs() {
    let env = Env::new("cloud-raw-update");
    env.register("gcloud");
    let check = env.tracer("raw", 1);
    let n = Connection::open(&env.db)
        .unwrap()
        .execute(
            "UPDATE objects SET check_command = ?1 WHERE id = 1",
            [serde_json::to_string(&[&check]).unwrap()],
        )
        .unwrap();
    assert_eq!(n, 1);
    let out = env.agent(&["doctor", "--fix", "--all"]);
    assert!(out.status.success(), "{out:?}");
    assert!(!env.marker("raw").exists(), "it never ran");
    let status: String = Connection::open(&env.db)
        .unwrap()
        .query_row("SELECT status FROM objects WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(status, "active");
    let runs = env.check_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["exit"], "refused");
    assert!(
        runs[0]["error"]
            .as_str()
            .unwrap()
            .contains("brot object update obj_1 --check-command"),
        "{runs:?}"
    );
}

/// P06 review m2: a check command on an object that is not `cloud`
/// (reachable only by editing the database) never runs. A `file` row whose
/// file exists keeps its status under `doctor --fix` (its existence comes
/// from `locate`, read again under its lock) and `object mark-cleaned`
/// refuses it as existing; no `check-run` row is written.
#[test]
fn a_check_command_on_a_non_cloud_object_never_runs() {
    let env = Env::new("cloud-non-cloud-check");
    let file = env.dir.join("kept.txt");
    std::fs::write(&file, "x").unwrap();
    let out = env.agent(&[
        "object",
        "register",
        file.to_str().unwrap(),
        "--type",
        "file",
    ]);
    assert!(out.status.success(), "{out:?}");
    // It says "gone" if it ever runs.
    let check = env.tracer("check", 1);
    env.set_check(1, &[&check]);
    let out = env.agent(&["doctor", "--fix", "--all"]);
    assert!(out.status.success(), "{out:?}");
    let status = || -> String {
        Connection::open(&env.db)
            .unwrap()
            .query_row("SELECT status FROM objects WHERE id = 1", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(status(), "active", "doctor --fix did not mark it gone");
    let out = env.agent(&["object", "mark-cleaned", "obj_1"]);
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    assert!(text(&out.stderr).contains("BROT503"), "{out:?}");
    std::thread::sleep(Duration::from_millis(200));
    assert!(!env.marker("check").exists(), "the check command never ran");
    assert!(env.check_runs().is_empty(), "no check-run action");
    assert_eq!(status(), "active");
}

/// P06 review M1 through the binary, as an agent with no terminal: a
/// `file` object whose `cloud-gone` blocker is `satisfied` with no fresh
/// evaluation (here set by hand) is refused with the overridable
/// `BROT503:unevaluated-blocker` and both ways out; with the override the
/// real run cleans it, and its output still lists the blocker as not
/// evaluated.
#[test]
fn a_stale_unevaluated_blocker_refuses_a_claiming_clean_unless_overridden() {
    let env = Env::new("cloud-unevaluated");
    let file = env.dir.join("out.csv");
    std::fs::write(&file, "x").unwrap();
    let out = env.agent(&[
        "object",
        "register",
        file.to_str().unwrap(),
        "--type",
        "file",
    ]);
    assert!(out.status.success(), "{out:?}");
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
    let conn = Connection::open(&env.db).unwrap();
    conn.execute(
        "UPDATE blockers SET state = 'satisfied', last_evaluated_at = NULL WHERE id = 1",
        [],
    )
    .unwrap();
    conn.execute("UPDATE objects SET status = 'active' WHERE id = 1", [])
        .unwrap();
    drop(conn);

    let out = env.agent(&["object", "clean", "obj_1"]);
    assert_eq!(out.status.code(), Some(5), "{out:?}");
    let stderr = text(&out.stderr);
    assert!(stderr.contains("BROT503:unevaluated-blocker"), "{stderr}");
    assert!(
        stderr.contains(&format!(
            "blk_1 (cloud-gone {API}, satisfied, never evaluated)"
        )),
        "{stderr}"
    );
    assert!(stderr.contains("brot blocker evaluate --all"), "{stderr}");
    assert!(file.exists(), "nothing was cleaned");

    let out = env.agent(&[
        "object",
        "clean",
        "obj_1",
        "--force-agent",
        "--override",
        "BROT503:unevaluated-blocker",
        "--reason",
        "the bucket was deleted by hand",
    ]);
    assert!(out.status.success(), "{out:?}");
    let stdout = text(&out.stdout);
    assert!(
        stdout.contains(&format!(
            "  blocker blk_1 (cloud-gone {API}, satisfied): not evaluated: object clean runs \
             no check command"
        )),
        "{stdout}"
    );
    assert!(!file.exists(), "cleaned");
    assert!(env.check_runs().is_empty(), "no check-run action");
}
