//! P01-TS02: behavior of the built `brot` binary (R7.9, R4.6, R7.8).
use std::time::Duration;

use assert_cmd::Command;
use assert_cmd::cargo::cargo_bin_cmd;
use predicates::str::{contains, starts_with};

fn brot() -> Command {
    let mut cmd = cargo_bin_cmd!("brot");
    cmd.timeout(Duration::from_secs(10))
        .env_remove("BROT_OUTPUT")
        .envs(support::config_env())
        .env_remove("BROT_CONFIG")
        .current_dir(support::isolated_cwd());
    without_session_env(&mut cmd);
    cmd
}

/// Clear the variables that pick the caller's session (design §10.2), so
/// tests do not depend on the runner's environment.
fn without_session_env(cmd: &mut Command) {
    for key in SESSION_ENV {
        cmd.env_remove(key);
    }
}

const SESSION_ENV: [&str; 9] = [
    "BROT_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CODEX_THREAD_ID",
    "MUSE_SESSION_ID",
    "OPENCODE_SESSION_ID",
    "ANTIGRAVITY_CONVERSATION_ID",
    "BORG1_SESSION_ID",
    "PI_SESSION_ID",
    "DSH_SESSION_ID",
];

#[test]
fn bare_invocation_prints_help_to_stdout() {
    brot()
        .assert()
        .success()
        .stdout(starts_with("Track what coding agents create"))
        .stderr("");
}

#[test]
fn help_flag_prints_help_to_stdout() {
    brot()
        .arg("--help")
        .assert()
        .success()
        .stdout(contains("Usage: brot"))
        .stderr("");
}

#[test]
fn version_prints_name_and_semver() {
    let expected = format!("brot {}\n", env!("CARGO_PKG_VERSION"));
    brot()
        .arg("--version")
        .assert()
        .success()
        .stdout(expected.clone());
    brot().arg("-V").assert().success().stdout(expected);
}

#[test]
fn version_json_has_version_commit_built_schema_and_capabilities() {
    let out = brot()
        .args(["--version", "-o", "json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
    let keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys.len(), 5, "unexpected keys in {value}");
    for key in ["version", "commit", "built"] {
        assert!(value[key].is_string(), "{key} missing in {value}");
    }
    assert_eq!(value["version"], env!("CARGO_PKG_VERSION"));
    let built = value["built"].as_str().unwrap();
    assert!(
        built.len() == 20 && built.ends_with('Z'),
        "built is not RFC 3339 UTC: {built}"
    );
    assert_eq!(
        value["schema_version"].as_u64(),
        Some(
            u64::try_from(bitrot_sanitation::sqlite::latest_version())
                .expect("schema version fits u64")
        ),
        "schema_version missing or drifted in {value}"
    );
    let caps: Vec<&str> = value["capabilities"]
        .as_array()
        .expect("capabilities array")
        .iter()
        .map(|v| v.as_str().expect("capability token is string"))
        .collect();
    assert!(
        caps.contains(&"post-compact-context"),
        "missing post-compact-context in {caps:?}"
    );
    assert!(
        caps.contains(&"cleanup-policy"),
        "missing cleanup-policy in {caps:?}"
    );
    assert!(
        caps.contains(&"soft-delete-modes"),
        "missing soft-delete-modes in {caps:?}"
    );
    assert!(
        caps.contains(&"pre-tool-guard"),
        "missing pre-tool-guard in {caps:?}"
    );
    assert!(
        caps.contains(&"ignored-nested-repositories"),
        "missing ignored-nested-repositories in {caps:?}"
    );
}

#[test]
fn unknown_command_is_exit_2_with_json_envelope() {
    let out = brot()
        .args(["nope", "--json"])
        .assert()
        .code(2)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(value["error"]["code"], "BROT201");
    assert!(value["error"]["message"].as_str().unwrap().contains("nope"));
}

#[test]
fn unknown_command_is_human_readable_by_default() {
    brot()
        .arg("nope")
        .assert()
        .code(2)
        .stdout("")
        .stderr(starts_with("error[BROT201]: "));
}

#[test]
fn output_env_selects_envelope_format() {
    brot()
        .arg("nope")
        .env("BROT_OUTPUT", "json")
        .assert()
        .code(2)
        .stderr(starts_with("{\"error\":"));
}

use crate::support;

/// The P02 deliverable through the real binary and a real database. stdin
/// is not a terminal under the test runner, so the caller is
/// `unattributed` (design §10.2).
#[test]
fn register_twice_is_idempotent_end_to_end() {
    let dir = support::temp_dir("e2e");
    let file = dir.join("out.csv");
    std::fs::write(&file, "a,b\n").unwrap();
    let db = dir.join("db").join("brot.db");
    let run = |args: &[&str]| {
        brot()
            .args(args)
            .env("BROT_DB", &db)
            .env_remove("BROT_SESSION")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("CODEX_THREAD_ID")
            .env_remove("MUSE_SESSION_ID")
            .env_remove("OPENCODE_SESSION_ID")
            .env_remove("ANTIGRAVITY_CONVERSATION_ID")
            .env_remove("BORG1_SESSION_ID")
            .env_remove("PI_SESSION_ID")
            .assert()
    };
    let path = file.to_str().unwrap();
    run(&["object", "register", path, "--type", "file"])
        .success()
        .stdout(format!(
            "obj_1  file  {path}  active  (unattributed, needs validation)\n"
        ));
    run(&["object", "register", path, "--type", "file"])
        .success()
        .stdout(format!(
            "obj_1  file  {path}  active  (unattributed, 2 registrations, needs validation)\n"
        ));
    run(&[
        "object",
        "register",
        path,
        "--type",
        "file",
        "--session",
        "codex:t1",
    ])
    .success()
    .stdout(format!(
        "obj_1  file  {path}  active  (agent, 3 registrations)\n"
    ));
    run(&["object", "view", "obj_9"])
        .code(3)
        .stderr(starts_with("error[BROT301]"));
    run(&["--as-human", "object", "list"])
        .code(4)
        .stderr(starts_with("error[BROT402]"));
    run(&["object", "list", "-o", "name", "--all"])
        .success()
        .stdout("obj_1\n");
}

/// A command group without a subcommand is a usage error that names the
/// group; table format adds the group's help, machine formats only the
/// envelope.
#[test]
fn group_without_subcommand_is_usage_error_with_group_help() {
    for group in ["object", "blocker", "session", "config"] {
        let message = format!("'brot {group}' requires a subcommand");
        brot()
            .arg(group)
            .assert()
            .code(2)
            .stdout("")
            .stderr(starts_with(format!("error[BROT201]: {message}\n")))
            .stderr(contains(format!("hint: run 'brot {group} --help'")))
            .stderr(contains(format!("Usage: brot {group} [OPTIONS] <COMMAND>")));
        let spellings: [(&[&str], Option<&str>); 3] = [
            (&[group, "--json"], None),
            (&["--json", group], None),
            (&[group], Some("json")),
        ];
        for (args, env) in spellings {
            let mut cmd = brot();
            cmd.args(args);
            if let Some(v) = env {
                cmd.env("BROT_OUTPUT", v);
            }
            let out = cmd.assert().code(2).stdout("").get_output().stderr.clone();
            let value: serde_json::Value = serde_json::from_slice(&out)
                .unwrap_or_else(|e| panic!("{args:?}: {e}: {}", String::from_utf8_lossy(&out)));
            assert_eq!(value["error"]["code"], "BROT201", "{args:?}");
            assert_eq!(value["error"]["message"], message, "{args:?}");
            assert_eq!(
                value["error"]["hint"],
                format!("run 'brot {group} --help'"),
                "{args:?}"
            );
        }
    }
}

/// Run the binary from `dir` after removing `dir`, so the process starts
/// with a working directory that no longer exists.
#[cfg(unix)]
fn brot_in_removed_dir(dir: &std::path::Path, db: &std::path::Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("sh");
    cmd.timeout(Duration::from_secs(10))
        .env_remove("BROT_OUTPUT")
        .env("BROT_DB", db)
        .envs(support::config_env())
        .env_remove("BROT_CONFIG")
        .arg("-c")
        .arg(r#"cd "$1" && rmdir "$1" && shift 2 && exec "$BROT_BIN" "$@""#)
        .arg("sh")
        .arg(dir)
        .arg("unused")
        .args(args)
        .env("BROT_BIN", env!("CARGO_BIN_EXE_brot"));
    without_session_env(&mut cmd);
    cmd
}

/// A deleted working directory fails only what must resolve a relative
/// path, instead of resolving it against `/`; commands that need no cwd,
/// absolute paths and URLs work, and so do help and version.
#[cfg(unix)]
#[test]
fn removed_cwd_fails_only_relative_resolution() {
    let root = support::temp_dir("gone-cwd");
    let db = root.join("db").join("brot.db");
    let n = std::cell::Cell::new(0);
    let gone = || {
        n.set(n.get() + 1);
        let d = root.join(format!("d{}", n.get()));
        std::fs::create_dir_all(&d).unwrap();
        d
    };
    let fails_with_brot101 = |args: &[&str]| {
        let mut full = args.to_vec();
        full.push("--json");
        let out = brot_in_removed_dir(&gone(), &db, &full)
            .assert()
            .code(1)
            .stdout("")
            .get_output()
            .stderr
            .clone();
        let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(value["error"]["code"], "BROT101", "{args:?}");
        assert_eq!(
            value["error"]["message"], "the current directory cannot be read",
            "{args:?}"
        );
    };
    let succeeds = |args: &[&str]| -> String {
        let out = brot_in_removed_dir(&gone(), &db, args).assert().success();
        String::from_utf8_lossy(&out.get_output().stdout).into_owned()
    };

    // Relative resolution fails and creates nothing.
    brot_in_removed_dir(
        &gone(),
        &db,
        &["object", "register", "notes.txt", "--type", "file"],
    )
    .assert()
    .code(1)
    .stdout("")
    .stderr(starts_with("error[BROT101]: "))
    .stderr(contains("current directory"));
    fails_with_brot101(&["object", "register", "notes.txt", "--type", "file"]);
    fails_with_brot101(&["object", "register", "main", "--type", "branch"]);

    // Absolute paths, URLs and commands that need no cwd work.
    let abs = root.join("abs.txt");
    let abs = abs.to_str().unwrap();
    succeeds(&["object", "register", abs, "--type", "file"]);
    succeeds(&[
        "object",
        "register",
        "https://github.com/o/x/pull/1",
        "--type",
        "pr",
    ]);
    // The failed registrations created no object: the first one is obj_1.
    let list = succeeds(&["object", "list", "--all", "--json"]);
    assert!(
        list.contains("abs.txt") && !list.contains("notes.txt"),
        "{list}"
    );
    assert!(succeeds(&["object", "view", "obj_1"]).contains("abs.txt"));
    succeeds(&["object", "note", "obj_1", "--text", "seen"]);
    succeeds(&["session", "list"]);
    succeeds(&["blocker", "list", "--all"]);

    // A relative blocker reference needs the cwd; an absolute one does not.
    fails_with_brot101(&[
        "blocker",
        "add",
        "obj_2",
        "--condition",
        "path-absent",
        "--ref",
        "rel.txt",
    ]);
    succeeds(&[
        "blocker",
        "add",
        "obj_2",
        "--condition",
        "path-absent",
        "--ref",
        abs,
    ]);
    succeeds(&["object", "mark-cleaned", "obj_1"]);

    assert!(succeeds(&["--help"]).contains("Usage: brot"));
    assert!(succeeds(&["--version"]).starts_with("brot "));
}

/// SIGINT and SIGTERM while waiting (R67, design §14): see
/// `signals::*` below.
#[cfg(unix)]
mod signals {
    use std::path::Path;
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::time::{Duration, Instant};

    use super::support;

    fn spawn(db: &Path, cwd: &Path, args: &[&str]) -> Child {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_brot"));
        for key in super::SESSION_ENV {
            cmd.env_remove(key);
        }
        cmd.args(args)
            .current_dir(cwd)
            .env("BROT_DB", db)
            .env_remove("BROT_OUTPUT")
            .envs(support::config_env())
            .env_remove("BROT_CONFIG")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn brot")
    }

    fn send(child: &Child, signal: &str) {
        let ok = Command::new("kill")
            .args([signal, &child.id().to_string()])
            .status()
            .expect("run kill")
            .success();
        assert!(ok, "kill {signal} failed");
    }

    /// Wait up to `limit` for `child`; kill it and panic on timeout.
    fn wait(child: &mut Child, limit: Duration) -> (ExitStatus, Duration) {
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait().expect("try_wait") {
                return (status, start.elapsed());
            }
            if start.elapsed() > limit {
                let _ = child.kill();
                let _ = child.wait();
                panic!("brot did not exit within {limit:?} of the signal");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_for(cond: impl Fn() -> bool) {
        let start = Instant::now();
        while !cond() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "brot never got ready"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn object_count(db: &Path) -> i64 {
        let conn = rusqlite::Connection::open(db).expect("open the database");
        conn.query_row("SELECT count(*) FROM objects", [], |r| r.get(0))
            .expect("count objects")
    }

    /// SIGINT while another process holds `migrate.lock` stops the wait
    /// and exits 130, migrating and writing nothing.
    #[test]
    fn sigint_interrupts_the_migrate_lock_wait() {
        let dir = support::temp_dir("sig-lock");
        let db = dir.join("brot.db");
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        let lock = std::fs::File::create(dir.join("migrate.lock")).unwrap();
        lock.lock().unwrap();
        let mut child = spawn(
            &db,
            &dir,
            &["object", "register", "notes.txt", "--type", "file"],
        );
        wait_for(|| db.exists());
        std::thread::sleep(Duration::from_millis(300));
        send(&child, "-INT");
        let (status, _) = wait(&mut child, Duration::from_secs(3));
        assert_eq!(status.code(), Some(130), "{status:?}");
        drop(lock);
        let conn = rusqlite::Connection::open(&db).unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, 0, "the migration must not have run");
    }

    /// SIGTERM while another connection holds the write lock stops the
    /// busy wait well before `busy_timeout` and exits 143 with nothing
    /// written.
    #[test]
    fn sigterm_interrupts_the_busy_wait() {
        let dir = support::temp_dir("sig-busy");
        let db = dir.join("brot.db");
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        bitrot_sanitation::sqlite::SqliteStore::open(&db).unwrap();
        let holder = rusqlite::Connection::open(&db).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        let mut child = spawn(
            &db,
            &dir,
            &["object", "register", "notes.txt", "--type", "file"],
        );
        // No cheap readiness condition: the database, `-wal`, and `-shm`
        // files already exist, and the blocked child leaves no trace on
        // disk. 700 ms is ample for the handlers to install and the busy
        // wait to start, and well under the 5 s busy timeout.
        std::thread::sleep(Duration::from_millis(700));
        send(&child, "-TERM");
        let (status, elapsed) = wait(&mut child, Duration::from_secs(10));
        assert_eq!(status.code(), Some(143), "{status:?}");
        assert!(
            elapsed < Duration::from_secs(2),
            "the busy wait ran on for {elapsed:?} after SIGTERM"
        );
        holder.execute_batch("ROLLBACK").unwrap();
        assert_eq!(object_count(&db), 0);
    }
}

/// A missing required argument is named in the message, in every format.
#[test]
fn missing_required_argument_is_named() {
    brot()
        .args(["object", "register"])
        .assert()
        .code(2)
        .stdout("")
        .stderr(starts_with(
            "error[BROT201]: the following required arguments were not provided: \
             --type <TYPE>, <LOCATOR>\n",
        ));
    let out = brot()
        .args(["object", "view", "--json"])
        .assert()
        .code(2)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(
        value["error"]["message"],
        "the following required arguments were not provided: <ID>"
    );
}

/// P03-T03: `session link` is human only; a process without a terminal on
/// stdin is refused with exit 4 and the `BROT402` envelope.
#[test]
fn session_link_without_a_terminal_is_refused() {
    let db = support::fresh_db("link-no-tty");
    brot()
        .env("BROT_DB", &db)
        .args([
            "session",
            "link",
            "claude-code:b",
            "--continues",
            "claude-code:a",
            "--json",
        ])
        .assert()
        .code(4)
        .stdout("")
        .stderr(contains("\"code\":\"BROT402\""));
}

/// P26 F4 on the built binary: the stderr line is the library's message
/// behind the single `warning: ` prefix, and `-q` drops it.
#[test]
fn register_of_a_missing_path_warns_once_on_stderr() {
    let dir = support::temp_dir("e2e-missing");
    let db = dir.join("db").join("brot.db");
    let missing = dir.join("later.txt");
    let path = missing.to_str().unwrap();
    let run = |extra: &[&str]| {
        brot()
            .args(["object", "register", "--type", "file", path])
            .args(extra)
            .env("BROT_DB", &db)
            .assert()
            .success()
    };
    run(&[]).stderr(format!(
        "warning: {path} does not exist; brot records it as gone when 'brot object clean' or \
         'brot doctor --fix' finds it missing\n"
    ));
    run(&["-q"]).stderr("");
}

/// Final review W2: the warning states no status, so a missing path
/// registered with a blocker still warns and its row says `blocked`.
#[test]
fn register_of_a_missing_path_with_a_blocker_warns_and_says_blocked() {
    let dir = support::temp_dir("e2e-missing-blocked");
    let db = dir.join("db").join("brot.db");
    let other = dir.join("other.txt");
    std::fs::write(&other, "x").unwrap();
    let missing = dir.join("later.txt");
    let path = missing.to_str().unwrap();
    let out = brot()
        .args(["object", "register", "--type", "file", path])
        .args(["--blocked-by-path", other.to_str().unwrap()])
        .env("BROT_DB", &db)
        .assert()
        .success();
    let o = out.get_output();
    let stdout = String::from_utf8_lossy(&o.stdout);
    assert!(stdout.contains("blocked"), "{stdout}");
    assert_eq!(
        String::from_utf8_lossy(&o.stderr),
        format!(
            "warning: {path} does not exist; brot records it as gone when 'brot object clean' \
             or 'brot doctor --fix' finds it missing\n"
        )
    );
}

/// PR #49 review: a pinned (`keep`) object is never recorded as gone, so
/// registering its missing path again says it stays pinned.
#[test]
fn register_of_a_missing_pinned_path_says_it_stays_pinned() {
    let dir = support::temp_dir("e2e-missing-keep");
    let db = dir.join("db").join("brot.db");
    let file = dir.join("keep.txt");
    std::fs::write(&file, "x").unwrap();
    let path = file.to_str().unwrap();
    let cmd = |args: &[&str]| brot().args(args).env("BROT_DB", &db).assert().success();
    let out = cmd(&["object", "register", "--type", "file", path, "-o", "name"]);
    let id = String::from_utf8_lossy(&out.get_output().stdout)
        .trim()
        .to_owned();
    cmd(&["object", "update", &id, "--status", "keep"]);
    std::fs::remove_file(&file).unwrap();
    cmd(&["object", "register", "--type", "file", path]).stderr(format!(
        "warning: {path} does not exist; it stays pinned (keep), so brot never records it as \
         gone\n"
    ));
}

/// ADR-0001 §2.2 item 2: registering a path whose prior row is `quarantined`
/// allocates a fresh live `ObjectId` (`obj_2`), leaving `obj_1` quarantined.
/// If the file has not been recreated on disk, `register` warns that the new
/// path does not exist; if recreated on disk, it registers cleanly with no
/// warning.
#[test]
fn register_of_a_quarantined_path_allocates_fresh_live_id() {
    let dir = support::temp_dir("e2e-missing-quarantined");
    let db = dir.join("db").join("brot.db");
    let file = dir.join("data.csv");
    std::fs::write(&file, "x").unwrap();
    let path = file.to_str().unwrap();
    let agent = |args: &[&str]| {
        let mut c = brot();
        c.args(args)
            .env("BROT_DB", &db)
            .env("CODEX_THREAD_ID", "e2e-agent");
        c
    };
    agent(&["object", "register", "--type", "file", path])
        .assert()
        .success();
    agent(&["object", "clean", "obj_1"]).assert().success();
    assert!(!file.exists(), "moved into quarantine");

    // Re-registering while missing on disk allocates a fresh live `obj_2` and
    // warns that the path does not exist, while `obj_1` remains `quarantined`.
    let out = agent(&["object", "register", "--type", "file", path])
        .assert()
        .success();
    let o = out.get_output();
    let stdout = String::from_utf8_lossy(&o.stdout);
    let stderr = String::from_utf8_lossy(&o.stderr);
    assert!(
        stdout.contains("obj_2") && stdout.contains("active"),
        "expected fresh live obj_2: {o:?}"
    );
    assert!(
        stderr.contains("does not exist"),
        "expected missing-path warning for fresh obj_2: {o:?}"
    );
    let show1 = agent(&["object", "view", "obj_1"]).assert().success();
    assert!(
        String::from_utf8_lossy(&show1.get_output().stdout).contains("quarantined"),
        "historical obj_1 must stay quarantined"
    );

    // Recreating the file and re-registering coalesces onto live `obj_2` cleanly.
    std::fs::write(&file, "recreated").unwrap();
    let out2 = agent(&["object", "register", "--type", "file", path])
        .assert()
        .success();
    let o2 = out2.get_output();
    assert!(String::from_utf8_lossy(&o2.stdout).contains("obj_2"));
    assert_eq!(String::from_utf8_lossy(&o2.stderr), "", "{o2:?}");
}
