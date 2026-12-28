//! P04-TS04 through the built binary: `brot hook` is fail-open (FR-HOOK-8,
//! design §10.1). Every case exits 0, prints nothing on stderr and nothing
//! on stdout, and the failures append a line to `hook.log`. A hook never
//! creates, converts, or migrates the database.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use assert_cmd::cargo::cargo_bin_cmd;
use rusqlite::Connection;

struct Env {
    dir: support::TempDirGuard,
    db: PathBuf,
}

impl Env {
    fn new(label: &str) -> Self {
        let dir = support::temp_dir(label);
        Self {
            db: dir.join("data").join("brot").join("brot.db"),
            dir,
        }
    }

    fn cmd(&self) -> assert_cmd::Command {
        let mut cmd = cargo_bin_cmd!("brot");
        cmd.timeout(Duration::from_secs(20))
            .current_dir(support::isolated_cwd())
            .env("BROT_DB", &self.db)
            .env("HOME", &self.dir)
            .env("XDG_STATE_HOME", self.dir.join("state"))
            .env("XDG_DATA_HOME", self.dir.join("data"))
            .env_remove("BROT_OUTPUT")
            .env_remove("BROT_CONFIG")
            .env_remove("BROT_LOG_LEVEL")
            .env_remove("BROT_HOOK_TEST_PANIC")
            .env_remove("MUSE_PLUGIN_ROOT")
            .env_remove("CLAUDE_PLUGIN_ROOT")
            .env_remove("PLUGIN_ROOT")
            .envs(support::config_env());
        for key in support::SESSION_ENV {
            cmd.env_remove(key);
        }
        for key in support::repo::HOOK_ISOLATION_VARS {
            cmd.env_remove(key);
        }
        cmd
    }

    /// A migrated database, initialized explicitly via `brot db init`.
    fn with_db(self) -> Self {
        self.cmd().args(["db", "init"]).assert().success();
        assert!(self.db.exists());
        self
    }

    fn hook(&self, args: &[&str], stdin: &[u8]) -> Output {
        self.hook_with(args, stdin, |_| {})
    }

    fn hook_with(
        &self,
        args: &[&str],
        stdin: &[u8],
        f: impl FnOnce(&mut assert_cmd::Command),
    ) -> Output {
        let mut cmd = self.cmd();
        cmd.arg("hook").args(args).write_stdin(stdin.to_vec());
        f(&mut cmd);
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(0), "hook must exit 0: {out:?}");
        assert!(
            out.stderr.is_empty(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stdout.is_empty(),
            "stdout: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        out
    }

    fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.join("state/brot/hook.log"))
            .map(|t| t.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    fn rows(&self) -> Vec<(String, String, String)> {
        let conn = Connection::open(&self.db).unwrap();
        let mut stmt = conn
            .prepare("SELECT harness, event, outcome FROM hook_events ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

fn fixture(rel: &str) -> Vec<u8> {
    std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/hooks")
            .join(rel),
    )
    .unwrap()
}

fn row(h: &str, e: &str, o: &str) -> (String, String, String) {
    (h.to_owned(), e.to_owned(), o.to_owned())
}

#[test]
fn a_handled_event_is_recorded_without_a_log_line() {
    let env = Env::new("hook-ok").with_db();
    env.hook(
        &["claude-code", "session-start"],
        &fixture("claude-code/SessionStart.json"),
    );
    env.hook(
        &["muse", "post-tool-use"],
        &fixture("muse/PostToolUse.bash-worktree.json"),
    );
    assert_eq!(
        env.rows(),
        [
            row("claude-code", "session-start", "ok"),
            row("muse", "post-tool-use", "ok")
        ]
    );
    assert!(env.log().is_empty(), "{:?}", env.log());
    // Each event's session is tracked; the sanitised fixture paths do not
    // exist here, so the worktree registers nothing.
    let conn = Connection::open(&env.db).unwrap();
    let n: i64 = conn
        .query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 2);
    let n: i64 = conn
        .query_row("SELECT count(*) FROM objects", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
}

#[test]
fn malformed_json_is_an_error_row_and_a_log_line() {
    let env = Env::new("hook-malformed").with_db();
    env.hook(&["claude-code", "session-start"], b"{not json");
    assert_eq!(env.rows(), [row("claude-code", "session-start", "error")]);
    let log = env.log();
    assert_eq!(log.len(), 1);
    assert!(log[0].contains("not valid JSON"), "{log:?}");
}

#[test]
fn an_unknown_event_is_accepted_as_ignored() {
    let env = Env::new("hook-unknown-event").with_db();
    env.hook(&["claude-code", "user-prompt-submit"], b"anything");
    assert_eq!(
        env.rows(),
        [row("claude-code", "user-prompt-submit", "ignored")]
    );
    // The contract invites such declarations: the row is enough (E6).
    assert!(env.log().is_empty(), "{:?}", env.log());
}

#[test]
fn an_unknown_harness_is_logged_and_not_recorded() {
    let env = Env::new("hook-harness").with_db();
    env.hook(&["vim", "session-start"], b"{}");
    env.hook(&["claude-code"], b"{}");
    env.hook(&[], b"");
    assert!(env.rows().is_empty());
    assert_eq!(env.log().len(), 3, "{:?}", env.log());
}

#[test]
fn an_oversized_payload_is_not_read() {
    let env = Env::new("hook-big").with_db();
    let mut big = b"{\"session_id\":\"s\",\"pad\":\"".to_vec();
    big.resize(1024 * 1024 + 16, b'x');
    env.hook(&["claude-code", "session-start"], &big);
    assert_eq!(env.rows(), [row("claude-code", "session-start", "error")]);
    let log = env.log();
    assert!(log[0].contains("larger than"), "{log:?}");
}

#[test]
fn a_locked_database_waits_only_the_hook_budget() {
    let env = Env::new("hook-locked").with_db();
    let conn = Connection::open(&env.db).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = Instant::now();
    env.hook(
        &["claude-code", "session-start"],
        &fixture("claude-code/SessionStart.json"),
    );
    let took = started.elapsed();
    assert!(
        took < Duration::from_secs(3),
        "the 250 ms busy wait, not the 5 s default: {took:?}"
    );
    conn.execute_batch("ROLLBACK").unwrap();
    assert!(env.rows().is_empty(), "the contended write is lost");
    let log = env.log();
    assert_eq!(log.len(), 1);
    assert!(log[0].contains("not recorded"), "{log:?}");
}

#[test]
fn a_schema_behind_database_is_never_migrated() {
    let env = Env::new("hook-behind").with_db();
    Connection::open(&env.db)
        .unwrap()
        .pragma_update(None, "user_version", 1)
        .unwrap();
    let backups = support::files_in(&env.db.with_file_name("backups"));
    env.hook(
        &["claude-code", "session-start"],
        &fixture("claude-code/SessionStart.json"),
    );
    let conn = Connection::open(&env.db).unwrap();
    let v: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(v, 1, "not migrated");
    assert_eq!(
        support::files_in(&env.db.with_file_name("backups")),
        backups,
        "no backup taken"
    );
    assert!(env.rows().is_empty());
    let log = env.log();
    assert!(log[0].contains("behind"), "{log:?}");
}

#[test]
fn a_missing_database_is_not_created() {
    let env = Env::new("hook-missing");
    env.hook(
        &["claude-code", "session-start"],
        &fixture("claude-code/SessionStart.json"),
    );
    let dir = env.db.parent().unwrap();
    assert!(
        !dir.exists(),
        "no data directory, database, or migrate.lock"
    );
    let log = env.log();
    assert_eq!(log.len(), 1);
    assert!(log[0].contains("no database"), "{log:?}");
    let dir = env.dir.to_string_lossy();
    assert!(
        !log[0].contains(dir.as_ref()),
        "no path in the line: {log:?}"
    );
}

#[test]
fn an_injected_panic_is_caught() {
    let env = Env::new("hook-panic").with_db();
    env.hook_with(
        &["claude-code", "session-start"],
        &fixture("claude-code/SessionStart.json"),
        |c| {
            c.env("BROT_HOOK_TEST_PANIC", "1");
        },
    );
    let log = env.log();
    assert_eq!(log.len(), 1);
    assert!(log[0].contains("panic"), "{log:?}");
    assert!(env.dir.join("state/brot/crash.jsonl").exists());
}

#[test]
fn bad_global_settings_do_not_break_a_hook() {
    // A normal command would fail on these before running (BROT201).
    let env = Env::new("hook-env").with_db();
    env.hook_with(
        &["claude-code", "session-start"],
        &fixture("claude-code/SessionStart.json"),
        |c| {
            c.env("BROT_OUTPUT", "yaml").env("BROT_SESSION", "nope");
        },
    );
    assert_eq!(env.rows(), [row("claude-code", "session-start", "ok")]);
}

#[test]
fn hook_is_hidden_from_the_command_list_and_documented_in_help() {
    let env = Env::new("hook-help");
    let top = env.cmd().arg("--help").output().unwrap();
    assert!(!String::from_utf8_lossy(&top.stdout).contains("hook"));
    let help = env.cmd().args(["help", "hook"]).output().unwrap();
    assert_eq!(help.status.code(), Some(0));
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(
        text.contains("<HARNESS>") && text.contains("exits 0"),
        "{text}"
    );
}

#[test]
fn the_plugin_version_is_read_from_the_manifest() {
    let env = Env::new("hook-plugin").with_db();
    let root = env.dir.join("plugin");
    std::fs::create_dir_all(root.join(".claude-plugin")).unwrap();
    std::fs::write(
        root.join(".claude-plugin/plugin.json"),
        r#"{"name":"brot","version":"0.4.0"}"#,
    )
    .unwrap();
    env.hook_with(
        &["claude-code", "session-start"],
        &fixture("claude-code/SessionStart.json"),
        |c| {
            c.env("CLAUDE_PLUGIN_ROOT", &root);
        },
    );
    // OpenCode plugins package their version in `package.json` via `PLUGIN_ROOT`.
    let oc_root = env.dir.join("opencode-plugin");
    std::fs::create_dir_all(&oc_root).unwrap();
    std::fs::write(
        oc_root.join("package.json"),
        r#"{"name":"brot-opencode","version":"0.3.0","type":"module"}"#,
    )
    .unwrap();
    env.hook_with(
        &["opencode", "session-created"],
        &fixture("opencode/session.created.root-v251.json"),
        |c| {
            c.env("PLUGIN_ROOT", &oc_root);
        },
    );
    // Without a plugin root: no version.
    env.hook(&["claude-code", "user-prompt-submit"], b"{}");
    let conn = Connection::open(&env.db).unwrap();
    let mut stmt = conn
        .prepare("SELECT plugin_version FROM hook_events ORDER BY id")
        .unwrap();
    let got: Vec<Option<String>> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        got,
        [Some("0.4.0".to_owned()), Some("0.3.0".to_owned()), None]
    );
}

#[test]
fn an_error_is_logged_even_at_the_error_level() {
    let env = Env::new("hook-level").with_db();
    env.hook_with(&["claude-code", "session-start"], b"{", |c| {
        c.env("BROT_LOG_LEVEL", "error");
    });
    assert_eq!(env.log().len(), 1, "{:?}", env.log());
}

fn git(dir: &Path, args: &[&str]) {
    let mut cmd = std::process::Command::new("git");
    support::repo::scrub_git_env(&mut cmd);
    let out = cmd
        .args([
            "-c",
            "user.name=brot-test",
            "-c",
            "user.email=brot@example.invalid",
        ])
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {:?}", out);
}

/// `git` and `ps` on `PATH` that log each call to `<dir>/<tool>.log` and
/// run the real ones: the hook's spawns, counted.
fn shims(dir: &Path) -> PathBuf {
    let bin = dir.join("shim");
    std::fs::create_dir_all(&bin).unwrap();
    for tool in ["git", "ps"] {
        let real = std::process::Command::new("sh")
            .args(["-c", &format!("command -v {tool}")])
            .output()
            .unwrap();
        let real = String::from_utf8(real.stdout).unwrap().trim().to_owned();
        let script = bin.join(tool);
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\nexec '{real}' \"$@\"\n",
                dir.join(format!("{tool}.log")).display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        // The first exec of a newly written executable can take most of
        // the hook's 1 s deadline (about 0.8 s on macOS, the system's check
        // of the new file). Run each shim once, then forget its call.
        let warm = if tool == "git" {
            vec!["--version"]
        } else {
            vec!["-p", "1"]
        };
        let ran = std::process::Command::new(&script)
            .args(warm)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(ran.success(), "the {tool} shim runs");
        std::fs::remove_file(dir.join(format!("{tool}.log"))).unwrap();
    }
    bin
}

/// The calls to `tool` since the last count.
fn spawns(dir: &Path, tool: &str) -> usize {
    let log = dir.join(format!("{tool}.log"));
    let n = std::fs::read_to_string(&log)
        .map(|t| t.lines().count())
        .unwrap_or(0);
    let _ = std::fs::remove_file(&log);
    n
}

#[test]
fn a_real_worktree_add_registers_through_the_hook_with_bounded_git_spawns() {
    let env = Env::new("hook-real").with_db();
    let repo = env.dir.join("demo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    git(&repo, &["worktree", "add", "-q", "-b", "x-fix", "wt/x-fix"]);
    git(
        &repo,
        &["worktree", "add", "-q", "wt/plain", "main", "--force"],
    );
    git(&repo, &["branch", "topic"]);
    git(&repo, &["branch", "co"]);
    git(&repo, &["branch", "sw"]);
    let bin = shims(&env.dir);
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let run = |command: &str| {
        let payload = serde_json::json!({
            "session_id": "s-1",
            "cwd": repo,
            "tool_name": "Bash",
            "tool_input": {"command": command},
            "tool_response": {"stdout": ""},
        });
        env.hook_with(
            &["claude-code", "post-tool-use"],
            payload.to_string().as_bytes(),
            |c| {
                c.env("PATH", &path);
            },
        );
        assert_eq!(
            spawns(&env.dir, "ps"),
            0,
            "{command}: no ps on the tool path"
        );
        spawns(&env.dir, "git")
    };
    // As built (design §10.1): one combined `rev-parse` per worktree, plus
    // one `show-ref` per branch; the new worktree's repository is reused.
    assert_eq!(run("git worktree add wt/x-fix -b x-fix"), 2);
    assert_eq!(run("git worktree add wt/plain main"), 1);
    assert_eq!(run("git branch topic"), 2);
    assert_eq!(run("git checkout -b co"), 2);
    assert_eq!(run("git switch -c sw"), 2);
    assert_eq!(run("ls"), 0);

    // Session start: one `ps` for the parent, which is not a harness here
    // (the test runner), so no start time is read; session end: none.
    for (event, n) in [("session-start", 1), ("session-end", 0)] {
        env.hook_with(
            &["claude-code", event],
            br#"{"session_id":"s-1","source":"startup","reason":"other"}"#,
            |c| {
                c.env("PATH", &path);
            },
        );
        assert_eq!(
            (spawns(&env.dir, "ps"), spawns(&env.dir, "git")),
            (n, 0),
            "{event}"
        );
    }

    let conn = Connection::open(&env.db).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT o.type, o.needs_validation, g.source, g.origin FROM objects o \
             JOIN registrations g ON g.object_id = o.id ORDER BY g.id",
        )
        .unwrap();
    let got: Vec<(String, bool, String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let row = |t: &str, o: &str| (t.to_owned(), true, "hook".to_owned(), o.to_owned());
    assert_eq!(
        got,
        [
            row("worktree", "post-tool-use:git-worktree-add"),
            row("branch", "post-tool-use:git-worktree-add-branch"),
            row("worktree", "post-tool-use:git-worktree-add"),
            row("branch", "post-tool-use:git-branch"),
            row("branch", "post-tool-use:git-checkout-b"),
            row("branch", "post-tool-use:git-switch-c"),
        ]
    );
    assert!(env.log().is_empty(), "{:?}", env.log());
}

/// An OpenCode database in WAL mode with one fork row; the connection is
/// returned open (OpenCode running).
fn opencode_db(env: &Env) -> (PathBuf, Connection) {
    let dir = env.dir.join("data/opencode");
    std::fs::create_dir_all(&dir).unwrap();
    let live = Connection::open(dir.join("opencode.db")).unwrap();
    live.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, fork_session_id TEXT);
         INSERT INTO session_v2 VALUES ('ses_ORIG1000000000000000000000', NULL, NULL);
         INSERT INTO session_v2 VALUES
           ('ses_FORK2000000000000000000000', NULL, 'ses_ORIG1000000000000000000000');",
    )
    .unwrap();
    (dir, live)
}

/// Every file in `dir` with its bytes.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    support::files_in(dir)
        .into_iter()
        .map(|p| {
            let b = std::fs::read(&p).unwrap();
            (p, b)
        })
        .collect()
}

fn fork_links(env: &Env) -> Vec<(String, String, String, String, String)> {
    let conn = Connection::open(&env.db).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT s.harness_session_id, l.kind, d.harness_session_id, l.link_source, l.rule \
             FROM session_links l JOIN sessions s ON s.id = l.src JOIN sessions d ON d.id = l.dst",
        )
        .unwrap();
    stmt.query_map([], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

#[test]
fn an_opencode_fork_reads_a_closed_opencode_database_without_touching_it() {
    let env = Env::new("hook-opencode").with_db();
    let (dir, live) = opencode_db(&env);
    drop(live);
    let before = snapshot(&dir);
    env.hook_with(
        &["opencode", "session-forked"],
        &fixture("opencode/fork/session.hook.fork.json"),
        |c| {
            c.env_remove("OPENCODE_DB");
        },
    );
    assert_eq!(
        snapshot(&dir),
        before,
        "no file created, removed or changed"
    );
    assert_eq!(
        fork_links(&env),
        [(
            "ses_FORK2000000000000000000000".to_owned(),
            "forked_from".to_owned(),
            "ses_ORIG1000000000000000000000".to_owned(),
            "inferred".to_owned(),
            "opencode.session_v2.fork_session_id".to_owned(),
        )]
    );
    assert!(env.log().is_empty(), "{:?}", env.log());
}

#[test]
fn an_opencode_fork_skips_a_running_opencode_database() {
    let env = Env::new("hook-opencode-live").with_db();
    let (dir, live) = opencode_db(&env);
    let before = snapshot(&dir);
    env.hook_with(
        &["opencode", "session-forked"],
        &fixture("opencode/fork/session.hook.fork.json"),
        |c| {
            c.env_remove("OPENCODE_DB");
        },
    );
    assert_eq!(
        snapshot(&dir),
        before,
        "no file created, removed or changed"
    );
    drop(live);
    assert!(fork_links(&env).is_empty(), "side files present: not read");
    assert_eq!(env.rows(), [row("opencode", "session-forked", "ok")]);
}

#[test]
fn an_opencode_fork_takes_the_parent_the_plugin_sends() {
    let env = Env::new("hook-opencode-named").with_db();
    let (dir, live) = opencode_db(&env);
    let before = snapshot(&dir);
    env.hook_with(
        &["opencode", "session-forked"],
        br#"{"sessionID":"ses_FORK2000000000000000000000","forkedFrom":"ses_ORIG1000000000000000000000"}"#,
        |c| {
            c.env_remove("OPENCODE_DB");
        },
    );
    assert_eq!(snapshot(&dir), before);
    drop(live);
    assert_eq!(
        fork_links(&env),
        [(
            "ses_FORK2000000000000000000000".to_owned(),
            "forked_from".to_owned(),
            "ses_ORIG1000000000000000000000".to_owned(),
            "hook".to_owned(),
            "payload.forkedFrom".to_owned(),
        )]
    );
}

#[test]
fn an_unreadable_config_fails_a_file_write_open_and_logs_no_paths() {
    let env = Env::new("hook-badcfg").with_db();
    let config = env.dir.join("secret-dir/brot_config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "not = [valid").unwrap();
    let file = env.dir.join("scratch/new.txt");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "x").unwrap();
    let payload = serde_json::json!({
        "session_id": "s-1",
        "cwd": env.dir.path(),
        "tool_name": "Write",
        "tool_input": {"file_path": file},
        "tool_response": {"type": "create"},
    });
    env.hook_with(
        &["claude-code", "post-tool-use"],
        payload.to_string().as_bytes(),
        |c| {
            c.env("BROT_CONFIG", &config);
        },
    );
    assert_eq!(env.rows(), [row("claude-code", "post-tool-use", "error")]);
    let conn = Connection::open(&env.db).unwrap();
    for table in ["sessions", "objects"] {
        let n: i64 = conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "{table}: the event rolled back");
    }
    let log = env.log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("BROT202"), "{log:?}");
    assert!(
        !log[0].contains("secret-dir"),
        "no path in the log: {log:?}"
    );
}

/// P26 F4: the registration note belongs to `object register` only; a hook
/// that registers a path not on disk still exits 0 with empty stderr.
/// Final review W8: the test sandbox holds a `.git`, so a file in it is
/// inside a work tree and the hook would register nothing; the file is
/// put outside the repository instead, so the hook does register it.
#[test]
fn hook_registration_of_missing_path_stays_silent() {
    let env = Env::new("hook-missing").with_db();
    let outside = outside_any_work_tree("hook-missing");
    let file = outside.join("not-yet.txt");
    assert!(!file.exists());
    let payload = serde_json::json!({
        "session_id": "s-1",
        "cwd": outside,
        "tool_name": "Write",
        "tool_input": {"file_path": file},
        "tool_response": {"type": "create"},
    });
    let out = env.hook(
        &["claude-code", "post-tool-use"],
        payload.to_string().as_bytes(),
    );
    assert!(out.stderr.is_empty());
    assert_eq!(env.rows(), [row("claude-code", "post-tool-use", "ok")]);
    let objects: i64 = Connection::open(&env.db)
        .unwrap()
        .query_row("SELECT count(*) FROM objects", [], |r| r.get(0))
        .unwrap();
    assert_eq!(objects, 1, "the hook registered the missing path");
    std::fs::remove_dir_all(&outside).unwrap();
}

/// A new directory outside this repository and outside any session
/// scratchpad (`/tmp/claude-*`, which the hook never registers in).
fn outside_any_work_tree(label: &str) -> PathBuf {
    let tmp = std::env::temp_dir();
    let base = if tmp.to_string_lossy().contains("/tmp/claude-") {
        PathBuf::from("/var/tmp")
    } else {
        tmp
    };
    let dir = base.join(format!(
        "brot-{label}-{}-{}",
        std::process::id(),
        jiff::Timestamp::now().as_nanosecond()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    assert!(
        dir.ancestors().skip(1).all(|a| !a.join(".git").exists()),
        "{} is inside a work tree",
        dir.display()
    );
    dir
}

/// A `brot hook` child with stdin piped and held open by the test.
fn spawn_open_stdin(
    env: &Env,
    args: &[&str],
    payload: &[u8],
) -> (std::process::Child, std::process::ChildStdin, Instant) {
    use std::io::Write as _;
    let bin = assert_cmd::cargo::cargo_bin!("brot");
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("hook")
        .args(args)
        .current_dir(support::isolated_cwd())
        .env("BROT_DB", &env.db)
        .env("HOME", &env.dir)
        .env("XDG_STATE_HOME", env.dir.join("state"))
        .env("XDG_DATA_HOME", env.dir.join("data"))
        .env_remove("BROT_LOG_LEVEL")
        .env_remove("BROT_CONFIG")
        .envs(support::config_env())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for key in support::SESSION_ENV {
        cmd.env_remove(key);
    }
    let started = Instant::now();
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(payload).unwrap();
    (child, stdin, started)
}

fn wait_quiet(child: std::process::Child, limit: Duration) -> (Output, Duration, Instant) {
    let started = Instant::now();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let out = rx
        .recv_timeout(limit)
        .expect("the hook must end on its own")
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(out.stdout.is_empty() && out.stderr.is_empty(), "{out:?}");
    (out, started.elapsed(), started)
}

#[test]
fn an_unclosed_stdin_ends_at_the_hook_deadline() {
    let env = Env::new("hook-deadline").with_db();
    // The payload is written but the pipe is never closed (E1).
    let (child, stdin, spawned) = spawn_open_stdin(
        &env,
        &["claude-code", "session-start"],
        &fixture("claude-code/SessionStart.json"),
    );
    let _ = wait_quiet(child, Duration::from_secs(10));
    let took = spawned.elapsed();
    drop(stdin);
    assert!(took >= Duration::from_millis(900), "{took:?}");
    let log = env.log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("deadline"), "{log:?}");
}

#[test]
fn an_unhandled_event_drains_stdin_without_a_broken_pipe() {
    // H4: a harness writing a large payload to an event brot does not
    // handle must not get EPIPE; the bytes are discarded, nothing logged.
    let env = Env::new("hook-drain").with_db();
    let (child, mut stdin, _) = spawn_open_stdin(&env, &["claude-code", "user-prompt-submit"], b"");
    let writer = std::thread::spawn(move || {
        use std::io::Write as _;
        let chunk = vec![b'x'; 64 * 1024];
        let mut result = Ok(());
        for _ in 0..64 {
            result = stdin.write_all(&chunk);
            if result.is_err() {
                break;
            }
        }
        result
    });
    let _ = wait_quiet(child, Duration::from_secs(10));
    writer
        .join()
        .unwrap()
        .expect("4 MiB written with no broken pipe");
    assert!(env.log().is_empty(), "{:?}", env.log());
    assert_eq!(
        env.rows(),
        [row("claude-code", "user-prompt-submit", "ignored")]
    );
}

#[test]
fn a_log_that_cannot_be_written_prints_nothing() {
    // A file-size limit of 0, with SIGXFSZ ignored, makes every write fail
    // with EFBIG, as a full disk would (E2).
    let env = Env::new("hook-unwritable").with_db();
    let bin = assert_cmd::cargo::cargo_bin!("brot");
    let out = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg("trap '' XFSZ; ulimit -f 0; exec \"$0\" hook claude-code session-start")
        .arg(bin)
        .current_dir(support::isolated_cwd())
        .env("BROT_DB", &env.db)
        .env("HOME", &env.dir)
        .env("XDG_STATE_HOME", env.dir.join("state"))
        .env("XDG_DATA_HOME", env.dir.join("data"))
        .env("BROT_LOG_LEVEL", "debug")
        .envs(support::config_env())
        .stdin(
            std::fs::File::open(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/hooks/claude-code/SessionStart.json"),
            )
            .unwrap(),
        )
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(
        out.stderr.is_empty(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stdout.is_empty(), "{out:?}");
}

#[test]
fn hook_log_rotates_to_one_copy() {
    let env = Env::new("hook-rotate").with_db();
    let state = env.dir.join("state/brot");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("hook.log.1"), "older copy\n").unwrap();
    let big = "x".repeat(1024 * 1024 + 1) + "\n";
    std::fs::write(state.join("hook.log"), &big).unwrap();
    env.hook(&["claude-code", "session-start"], b"{");
    assert_eq!(
        std::fs::read_to_string(state.join("hook.log.1")).unwrap(),
        big,
        "the full log became the one rotated copy, replacing the older one"
    );
    assert_eq!(env.log().len(), 1, "{:?}", env.log());
}

#[test]
fn concurrent_hooks_lose_no_line_to_rotation() {
    let env = Env::new("hook-rotate-many").with_db();
    let state = env.dir.join("state/brot");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("hook.log"), "x".repeat(1024 * 1024 + 1) + "\n").unwrap();
    let children: Vec<_> = (0..8)
        .map(|_| {
            let (c, stdin, _) = spawn_open_stdin(&env, &["claude-code", "session-start"], b"{");
            drop(stdin);
            c
        })
        .collect();
    for c in children {
        let _ = wait_quiet(c, Duration::from_secs(20));
    }
    let count = |name: &str| {
        std::fs::read_to_string(state.join(name))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("not valid JSON"))
            .count()
    };
    assert_eq!(count("hook.log") + count("hook.log.1"), 8);
}

#[test]
/// P17: the capture shows `session_id` is the parent and `agent_id` the
/// child, so a Codex subagent links parent `spawned` child.
fn a_codex_subagent_links_parent_spawned_child() {
    let env = Env::new("hook-codex-link").with_db();
    env.hook(
        &["codex", "subagent-start"],
        &fixture("codex/SubagentStart.json"),
    );
    let conn = Connection::open(&env.db).unwrap();
    let count = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(count("SELECT count(*) FROM sessions"), 2);
    let (src, dst, kind): (String, String, String) = conn
        .query_row(
            "SELECT p.harness_session_id, c.harness_session_id, l.kind FROM session_links l \
             JOIN sessions p ON p.id = l.src JOIN sessions c ON c.id = l.dst",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(src, "00000000-0000-4000-8000-000000000001");
    assert_eq!(dst, "00000000-0000-4000-8000-000000000003");
    assert_eq!(kind, "spawned");
}

/// D1: the hooks run from one shell named `claude`, so every hook has the
/// same "harness" parent and the same-process rule can fire.
#[test]
fn a_failed_context_render_keeps_the_session_its_pid_and_its_link() {
    let env = Env::new("hook-fyi-fail").with_db();
    let d = &env.dir;
    std::fs::write(
        d.join("a-start.json"),
        r#"{"session_id":"A","source":"startup"}"#,
    )
    .unwrap();
    std::fs::write(
        d.join("a-end.json"),
        r#"{"session_id":"A","reason":"clear"}"#,
    )
    .unwrap();
    std::fs::write(
        d.join("b-start.json"),
        r#"{"session_id":"B","source":"clear"}"#,
    )
    .unwrap();
    let shell = d.join("claude");
    std::os::unix::fs::symlink("/bin/bash", &shell).unwrap();
    let brot = env!("CARGO_BIN_EXE_brot");
    let script = format!(
        "'{brot}' hook claude-code session-start < a-start.json\n\
         '{brot}' hook claude-code session-end < a-end.json\n\
         while [ ! -f go ]; do sleep 0.05; done\n\
         '{brot}' hook claude-code session-start < b-start.json\n:\n"
    );
    let mut cmd = std::process::Command::new(&shell);
    cmd.arg("-c")
        .arg(script)
        .current_dir(d)
        .env("BROT_DB", &env.db)
        .env("HOME", d)
        .env("XDG_STATE_HOME", d.join("state"))
        .env("XDG_DATA_HOME", d.join("data"))
        .env_remove("BROT_CONFIG")
        .env_remove("BROT_LOG_LEVEL")
        .envs(support::config_env());
    for key in support::SESSION_ENV {
        cmd.env_remove(key);
    }
    let mut child = cmd.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while env.rows().len() < 2 {
        assert!(Instant::now() < deadline, "A's events never landed");
        std::thread::sleep(Duration::from_millis(20));
    }
    // An object in A's scope with a blocker whose condition this binary
    // does not know: reading it fails, so rendering B's context fails.
    let conn = Connection::open(&env.db).unwrap();
    conn.execute_batch(
        "INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, \
           status_reason, created_at, updated_at) VALUES (1, 'file', 'file:/x', '{}', 'blocked', \
           't', 'r', 't', 't');
         INSERT INTO action_log (ts, action, object_id, session_id, trust, hostname, machine_id, \
           os_user, brot_version) SELECT 't', 'register', 1, id, 'hook', 'h', 'm', 'u', 'v' \
           FROM sessions WHERE harness_session_id = 'A';
         INSERT INTO blockers (object_id, kind, condition, reference, state, created_at) \
           VALUES (1, 'checked', 'from-a-future-version', 'x', 'open', 't');",
    )
    .unwrap();
    std::fs::write(d.join("go"), "").unwrap();
    assert!(child.wait().unwrap().success());

    assert_eq!(
        env.rows(),
        [
            row("claude-code", "session-start", "ok"),
            row("claude-code", "session-end", "ok"),
            row("claude-code", "session-start", "ok"),
        ]
    );
    let (pid, fyi, event_session): (Option<i64>, Option<String>, Option<i64>) = conn
        .query_row(
            "SELECT s.harness_pid, s.last_fyi_at, (SELECT session_id FROM hook_events \
             ORDER BY id DESC LIMIT 1) FROM sessions s WHERE harness_session_id = 'B'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert!(pid.is_some(), "B's PID is recorded");
    assert_eq!(fyi, None, "no context was shown, so none is stamped");
    assert!(event_session.is_some());
    let link: String = conn
        .query_row(
            "SELECT s.harness_session_id || ' ' || l.kind || ' ' || d.harness_session_id \
             FROM session_links l JOIN sessions s ON s.id = l.src JOIN sessions d ON d.id = l.dst",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(link, "B continues A");
    let log = env.log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("context was skipped"), "{log:?}");
    assert!(log[0].contains("outcome=\"ok\""), "{log:?}");
    assert!(
        !log[0].contains("from-a-future-version"),
        "code only: {log:?}"
    );
}

/// H1: every line is one line of fixed text, codes, the harness and event
/// names and numbers: no path and nothing copied from a payload.
fn assert_clean(log: &[String]) {
    const MARK: &str = "EVIL";
    for line in log {
        assert!(!line.contains(MARK), "payload text in the log: {line}");
        let allowed = |c: char| c.is_ascii_alphanumeric() || " _.,:;'\"()=<>-".contains(c);
        let bad: String = line.chars().filter(|c| !allowed(*c)).collect();
        assert!(bad.is_empty(), "unexpected characters {bad:?} in: {line}");
    }
}

#[test]
fn hostile_values_never_reach_the_log() {
    let env = Env::new("hook-hostile").with_db();
    let debug = |c: &mut assert_cmd::Command| {
        c.env("BROT_LOG_LEVEL", "debug");
    };
    let mut runs = 0;
    let mut run = |args: &[&str], payload: &[u8], f: &dyn Fn(&mut assert_cmd::Command)| {
        env.hook_with(args, payload, |c| {
            debug(c);
            f(c);
        });
        runs += 1;
    };
    let none = |_: &mut assert_cmd::Command| {};
    // (b) a hook_event_name holding a newline and a forged second line.
    run(
        &["claude-code", "post-tool-use"],
        br#"{"session_id":"s","hook_event_name":"Post\nERROR EVIL /etc/forged","tool_name":"Bash"}"#,
        &none,
    );
    // Invalid JSON, an oversized and a hostile ID, a control character.
    run(&["claude-code", "session-start"], b"{EVIL /etc/x", &none);
    let long = format!(r#"{{"session_id":"EVIL{}"}}"#, "/".repeat(300));
    run(&["claude-code", "session-start"], long.as_bytes(), &none);
    run(
        &["muse", "session-start"],
        b"{\"session_id\":\"EVIL\\n/x\"}",
        &none,
    );
    // Hostile command-line names.
    run(&["EVIL\n/x", "session-start"], b"{}", &none);
    run(&["claude-code", "EVIL\n/y"], b"{}", &none);
    // An unreadable configuration whose path is hostile.
    let cfg = env.dir.join("EVIL dir/brot_config.toml");
    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, "not = [valid").unwrap();
    run(
        &["claude-code", "session-start"],
        br#"{"session_id":"s2","source":"startup"}"#,
        &|c| {
            c.env("BROT_CONFIG", &cfg);
        },
    );
    // A panic.
    run(
        &["claude-code", "session-start"],
        br#"{"session_id":"s3"}"#,
        &|c| {
            c.env("BROT_HOOK_TEST_PANIC", "1");
        },
    );
    // (a) BROT_DB naming a directory.
    let dir_db = env.dir.join("EVIL-db-dir");
    std::fs::create_dir_all(&dir_db).unwrap();
    run(
        &["claude-code", "session-start"],
        br#"{"session_id":"s4"}"#,
        &|c| {
            c.env("BROT_DB", &dir_db);
        },
    );
    let log = env.log();
    assert!(log.len() >= runs - 1, "{log:?}");
    let dir = env.dir.to_string_lossy();
    for line in &log {
        assert!(!line.contains(dir.as_ref()), "a path: {line}");
    }
    assert_clean(&log);
}

#[test]
fn the_deadline_fires_while_stdout_is_blocked() {
    // H2: a session start with context to print, stdout a full pipe.
    let env = Env::new("hook-full-stdout").with_db();
    let file = env.dir.join("kept.txt");
    std::fs::write(&file, "x").unwrap();
    let session = "claude-code:full-1";
    env.cmd()
        .args(["--session", session, "object", "register"])
        .arg(&file)
        .args(["--type", "file"])
        .assert()
        .success();
    env.cmd()
        .args([
            "--session",
            session,
            "blocker",
            "add",
            "obj_1",
            "--text",
            "wait",
        ])
        .assert()
        .success();
    let (reader, writer) = std::io::pipe().unwrap();
    let filler = writer.try_clone().unwrap();
    // Fill the pipe until a write blocks; the thread stays parked there.
    std::thread::spawn(move || {
        use std::io::Write as _;
        let mut w = filler;
        loop {
            if w.write_all(&[b'f'; 512]).is_err() {
                break;
            }
        }
    });
    std::thread::sleep(Duration::from_millis(300));
    let bin = assert_cmd::cargo::cargo_bin!("brot");
    let mut cmd = std::process::Command::new(bin);
    cmd.args(["hook", "claude-code", "session-start"])
        .current_dir(support::isolated_cwd())
        .env("BROT_DB", &env.db)
        .env("HOME", &env.dir)
        .env("XDG_STATE_HOME", env.dir.join("state"))
        .env("XDG_DATA_HOME", env.dir.join("data"))
        .env_remove("BROT_LOG_LEVEL")
        .env_remove("BROT_CONFIG")
        .envs(support::config_env())
        .stdin(std::process::Stdio::piped())
        .stdout(writer)
        .stderr(std::process::Stdio::piped());
    for key in support::SESSION_ENV {
        cmd.env_remove(key);
    }
    let started = Instant::now();
    let mut child = cmd.spawn().unwrap();
    {
        use std::io::Write as _;
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(br#"{"session_id":"full-1","source":"resume"}"#)
            .unwrap();
    }
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "still running with stdout blocked"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    drop(reader);
    assert_eq!(status.code(), Some(0));
    let log = env.log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("incomplete"), "{log:?}");
    assert_clean(&log);
}

#[test]
fn a_deadline_line_names_the_harness_the_event_and_the_phase() {
    // H3.
    let env = Env::new("hook-deadline-line").with_db();
    let (child, stdin, _) = spawn_open_stdin(&env, &["muse", "session-end"], b"{");
    let _ = wait_quiet(child, Duration::from_secs(10));
    drop(stdin);
    let log = env.log();
    assert_eq!(log.len(), 1, "{log:?}");
    for want in ["harness=\"muse\"", "event=\"session-end\"", "reading stdin"] {
        assert!(log[0].contains(want), "{want}: {log:?}");
    }
    assert!(!log[0].contains("was stdin left open"), "{log:?}");
}

#[test]
fn antigravity_hook_emits_json_and_reads_plugin_version_and_shell_attribution() {
    let env = Env::new("hook-antigravity").with_db();
    let run_agy = |event: &str, stdin: &[u8], extra: &[(&str, &str)]| -> Output {
        let mut cmd = env.cmd();
        cmd.args(["hook", "antigravity", event])
            .write_stdin(stdin.to_vec());
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(0), "hook must exit 0: {out:?}");
        assert!(
            out.stderr.is_empty(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };

    // 1. Plugin version discovery from `.antigravity-plugin/plugin.json` and
    //    root `plugin.json` via `PLUGIN_ROOT`.
    let p_nested = env.dir.join("plugin-nested");
    std::fs::create_dir_all(p_nested.join(".antigravity-plugin")).unwrap();
    std::fs::write(
        p_nested.join(".antigravity-plugin/plugin.json"),
        r#"{"name":"brot","version":"0.9.1"}"#,
    )
    .unwrap();
    std::fs::write(
        p_nested.join("plugin.json"),
        r#"{"name":"brot","version":"0.1.0"}"#,
    )
    .unwrap();
    let p_root = env.dir.join("plugin-root");
    std::fs::create_dir_all(&p_root).unwrap();
    std::fs::write(
        p_root.join("plugin.json"),
        r#"{"name":"brot","version":"0.9.2"}"#,
    )
    .unwrap();

    // Empty session-start emits `{}\n`.
    let out = run_agy(
        "session-start",
        &fixture("antigravity/SessionStart.json"),
        &[("PLUGIN_ROOT", p_nested.to_str().unwrap())],
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "{}\n");

    // PostToolUse and Stop emit `{}\n`.
    let out = run_agy(
        "post-tool-use",
        &fixture("antigravity/PostToolUse.run-command-failed.json"),
        &[("PLUGIN_ROOT", p_root.to_str().unwrap())],
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "{}\n");
    let out = run_agy("stop", &fixture("antigravity/Stop.json"), &[]);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "{}\n");

    // Unhandled Antigravity events emit empty stdout.
    let out = run_agy(
        "pre-tool-use",
        &fixture("antigravity/PreToolUse.run-command.json"),
        &[],
    );
    assert!(out.stdout.is_empty(), "stdout: {:?}", out.stdout);

    // 2. Shell attribution via `ANTIGRAVITY_CONVERSATION_ID`: an explicit
    //    registration + open agent blocker attributes to the Antigravity
    //    session, and the next `session-start` emits `injectSteps`.
    let note_file = env.dir.join("scratch.txt");
    std::fs::write(&note_file, "hi").unwrap();
    let agy_id = "00000000-0000-4000-8000-000000000001";
    env.cmd()
        .env("ANTIGRAVITY_CONVERSATION_ID", agy_id)
        .args([
            "object",
            "register",
            note_file.to_str().unwrap(),
            "--type",
            "file",
        ])
        .assert()
        .success();
    env.cmd()
        .env("ANTIGRAVITY_CONVERSATION_ID", agy_id)
        .args([
            "blocker",
            "add",
            "obj_1",
            "--text",
            "confirm before cleanup",
        ])
        .assert()
        .success();
    let out = run_agy(
        "session-start",
        &fixture("antigravity/SessionStart.json"),
        &[],
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let msg = doc["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .unwrap();
    assert!(msg.contains("confirm before cleanup"), "{doc}");

    // Verify plugin_version precedence and session liveness in SQLite.
    let conn = Connection::open(&env.db).unwrap();
    let mut stmt = conn
        .prepare("SELECT event, outcome, plugin_version FROM hook_events ORDER BY id")
        .unwrap();
    let events: Vec<(String, String, Option<String>)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        events,
        [
            (
                "session-start".to_owned(),
                "ok".to_owned(),
                Some("0.9.1".to_owned())
            ),
            (
                "post-tool-use".to_owned(),
                "ok".to_owned(),
                Some("0.9.2".to_owned())
            ),
            ("stop".to_owned(), "ok".to_owned(), None),
            ("pre-tool-use".to_owned(), "ignored".to_owned(), None),
            ("session-start".to_owned(), "ok".to_owned(), None),
        ]
    );
    let (harness, liveness): (String, String) = conn
        .query_row(
            "SELECT harness, liveness FROM sessions WHERE harness_session_id = ?1",
            [agy_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        (harness.as_str(), liveness.as_str()),
        ("antigravity", "active")
    );
    assert!(env.log().is_empty(), "{:?}", env.log());
}

#[test]
fn antigravity_v1_5_22_pr_result_subagent_link_and_backfill_persist_in_sqlite() {
    let env = Env::new("hook-antigravity-v1522").with_db();
    let run_agy = |event: &str, stdin: &[u8]| {
        let mut cmd = env.cmd();
        let out = cmd
            .args(["hook", "antigravity", event])
            .write_stdin(stdin.to_vec())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "hook must exit 0: {out:?}");
        assert!(out.stderr.is_empty());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "{}\n");
    };

    // 1. Cold PostToolUse with `result` registers the PR and backfills `start_cwd` + `transcript_path`.
    run_agy(
        "post-tool-use",
        &fixture("antigravity/PostToolUse.run-command-pr.json"),
    );

    // 2. Subagent SessionStart creates `root spawned child` with rule `payload.rootConversationId`.
    run_agy(
        "session-start",
        &fixture("antigravity/SessionStart.subagent.json"),
    );

    let conn = Connection::open(&env.db).unwrap();
    let pr_key: String = conn
        .query_row(
            "SELECT locator_key FROM objects WHERE type = 'pr'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(pr_key, "pr:https://github.com/acme/demo/pull/42");

    let (start_source, start_cwd, transcript_path): (String, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT start_source, start_cwd, transcript_path FROM sessions \
             WHERE harness = 'antigravity' AND harness_session_id = '00000000-0000-4000-8000-000000000001'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(start_source, "unknown");
    assert_eq!(start_cwd.as_deref(), Some("/Users/USER/src/demo"));
    assert_eq!(
        transcript_path.as_deref(),
        Some(
            "/Users/USER/.gemini/antigravity-cli/brain/00000000-0000-4000-8000-000000000001/.system_generated/logs/transcript.jsonl"
        )
    );

    let (kind, link_source, rule): (String, String, String) = conn
        .query_row(
            "SELECT kind, link_source, rule FROM session_links",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (kind.as_str(), link_source.as_str(), rule.as_str()),
        ("spawned", "hook", "payload.rootConversationId")
    );
    assert!(env.log().is_empty(), "{:?}", env.log());
}

#[test]
fn deepseek_harness_hook_reads_package_json_version_and_dsh_session_id() {
    let env = Env::new("hook-deepseek-harness").with_db();
    let run_dsh = |event: &str, stdin: &[u8], extra: &[(&str, &str)]| -> Output {
        let mut cmd = env.cmd();
        cmd.args(["hook", "deepseek-harness", event])
            .write_stdin(stdin.to_vec());
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(0), "hook must exit 0: {out:?}");
        assert!(
            out.stderr.is_empty(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };

    // 1. Plugin version discovery from `package.json` via `PLUGIN_ROOT`.
    let plugin_root = env.dir.join("dsh-plugin");
    std::fs::create_dir_all(&plugin_root).unwrap();
    std::fs::write(
        plugin_root.join("package.json"),
        r#"{"name":"brot-deepseek-harness","version":"0.10.0"}"#,
    )
    .unwrap();

    // Empty session-start emits empty stdout.
    let out = run_dsh(
        "session-start",
        &fixture("deepseek-harness/SessionStart.json"),
        &[("PLUGIN_ROOT", plugin_root.to_str().unwrap())],
    );
    assert!(out.stdout.is_empty(), "stdout: {:?}", out.stdout);

    // 2. Shell attribution via `DSH_SESSION_ID`: registering an object + open
    //    agent blocker attributes to the DeepSeek Harness session, and the
    //    next `session-start` and `post-compact` emit `{"context": ...}`.
    let note_file = env.dir.join("scratch.txt");
    std::fs::write(&note_file, "hi").unwrap();
    let dsh_id = "00000000-0000-4000-8000-000000000001";
    env.cmd()
        .env("DSH_SESSION_ID", dsh_id)
        .args([
            "object",
            "register",
            note_file.to_str().unwrap(),
            "--type",
            "file",
        ])
        .assert()
        .success();
    env.cmd()
        .env("DSH_SESSION_ID", dsh_id)
        .args([
            "blocker",
            "add",
            "obj_1",
            "--text",
            "confirm before dsh cleanup",
        ])
        .assert()
        .success();

    let out = run_dsh(
        "session-start",
        &fixture("deepseek-harness/SessionStart.json"),
        &[],
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let msg = doc["context"].as_str().unwrap();
    assert!(msg.contains("confirm before dsh cleanup"), "{doc}");

    let out = run_dsh(
        "post-compact",
        &fixture("deepseek-harness/PostCompact.json"),
        &[],
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let msg = doc["context"].as_str().unwrap();
    assert!(msg.contains("obj_1"), "{doc}");
    assert!(msg.contains("confirm before dsh cleanup"), "{doc}");

    // 3. SessionEnd marks the session ended with reason "disposed".
    let out = run_dsh(
        "session-end",
        &fixture("deepseek-harness/SessionEnd.json"),
        &[],
    );
    assert!(out.stdout.is_empty());

    let conn = Connection::open(&env.db).unwrap();
    let version: Option<String> = conn
        .query_row(
            "SELECT plugin_version FROM hook_events ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(version.as_deref(), Some("0.10.0"));
    let (harness, liveness, end_reason): (String, String, Option<String>) = conn
        .query_row(
            "SELECT harness, liveness, end_reason FROM sessions WHERE harness_session_id = ?1",
            [dsh_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (harness.as_str(), liveness.as_str(), end_reason.as_deref()),
        ("deepseek-harness", "ended", Some("disposed"))
    );
    assert!(env.log().is_empty(), "{:?}", env.log());
}

#[test]
fn p20_unstarted_session_end_fixture_is_ignored_without_creating_a_session() {
    let env = Env::new("hook-p20-unstarted").with_db();
    env.hook(
        &["claude-code", "session-end"],
        &fixture("claude-code/SessionEnd.unstarted.json"),
    );
    assert_eq!(env.rows(), [row("claude-code", "session-end", "ignored")]);
    assert!(env.log().is_empty(), "{:?}", env.log());

    let conn = Connection::open(&env.db).unwrap();
    let sessions: i64 = conn
        .query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sessions, 0, "no bogus ended unknown session row created");
    let event_session: Option<i64> = conn
        .query_row("SELECT session_id FROM hook_events LIMIT 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(event_session, None);
}

#[test]
fn p21_ts01_ts02_post_compact_emits_envelopes_when_populated_and_empty_when_clean() {
    let env = Env::new("hook-p21-post-compact").with_db();
    let run_hook = |harness: &str, event: &str, stdin: &[u8]| -> Output {
        let out = env
            .cmd()
            .args(["hook", harness, event])
            .write_stdin(stdin.to_vec())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "hook must exit 0: {out:?}");
        assert!(
            out.stderr.is_empty(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };

    // P21-TS02: with no related objects, Claude Code post-compact emits empty
    // stdout and stamps last_event_at without advancing last_fyi_at; then
    // session-start(source="compact") emits empty stdout and stamps last_fyi_at.
    let empty_cc = run_hook(
        "claude-code",
        "post-compact",
        &fixture("claude-code/PostCompact.manual.json"),
    );
    assert!(
        empty_cc.stdout.is_empty(),
        "empty scope must print nothing: {}",
        String::from_utf8_lossy(&empty_cc.stdout)
    );
    let conn = Connection::open(&env.db).unwrap();
    let (last_event, last_fyi): (Option<String>, Option<String>) = conn
        .query_row(
            "SELECT last_event_at, last_fyi_at FROM sessions WHERE harness = 'claude-code' \
             AND harness_session_id = '00000000-0000-4000-8000-000000000001'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(last_event.is_some(), "last_event_at must be stamped");
    assert_eq!(
        last_fyi, None,
        "Claude Code post-compact must not stamp last_fyi_at"
    );

    let empty_cc_start = run_hook(
        "claude-code",
        "session-start",
        &fixture("claude-code/SessionStart.compact.json"),
    );
    assert!(
        empty_cc_start.stdout.is_empty(),
        "empty scope must print nothing on SessionStart(compact): {}",
        String::from_utf8_lossy(&empty_cc_start.stdout)
    );
    let last_fyi_after_empty_start: Option<String> = conn
        .query_row(
            "SELECT last_fyi_at FROM sessions WHERE harness = 'claude-code' \
             AND harness_session_id = '00000000-0000-4000-8000-000000000001'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        last_fyi_after_empty_start.is_some(),
        "SessionStart(compact) must stamp last_fyi_at"
    );

    // P21-TS01: register a file + open blocker per harness and verify the
    // harness-native post-compaction context envelope on stdout:
    // - Claude Code: PostCompact prints empty stdout (leaving last_fyi_at
    //   unchanged), then SessionStart(source="compact") prints SessionStart envelope.
    // - Codex, Muse: PostCompact prints PostCompact envelope.
    // - OpenCode: post-compact prints {"context": ...}.
    let file = env.dir.join("scratch-p21.txt");
    std::fs::write(&file, "hi").unwrap();
    struct CompactCase<'a> {
        harness: &'a str,
        sid: &'a str,
        pc_payload: Vec<u8>,
        cc_start_payload: Option<Vec<u8>>,
        is_opencode: bool,
    }
    let cases = [
        CompactCase {
            harness: "claude-code",
            sid: "00000000-0000-4000-8000-000000000001",
            pc_payload: fixture("claude-code/PostCompact.manual.json"),
            cc_start_payload: Some(fixture("claude-code/SessionStart.compact.json")),
            is_opencode: false,
        },
        CompactCase {
            harness: "codex",
            sid: "00000000-0000-4000-8000-000000000001",
            pc_payload: fixture("codex/PostCompact.json"),
            cc_start_payload: None,
            is_opencode: false,
        },
        CompactCase {
            harness: "muse",
            sid: "00000000-0000-7000-8000-000000000031",
            pc_payload: fixture("muse/PostCompact.manual.json"),
            cc_start_payload: None,
            is_opencode: false,
        },
        CompactCase {
            harness: "opencode",
            sid: "ses_OC_COMPACT_1",
            pc_payload: br#"{"data":{"sessionID":"ses_OC_COMPACT_1"}}"#.to_vec(),
            cc_start_payload: None,
            is_opencode: true,
        },
        CompactCase {
            harness: "deepseek-harness",
            sid: "00000000-0000-4000-8000-000000000001",
            pc_payload: fixture("deepseek-harness/PostCompact.json"),
            cc_start_payload: None,
            is_opencode: true,
        },
    ];
    for CompactCase {
        harness,
        sid,
        pc_payload,
        cc_start_payload,
        is_opencode,
    } in cases
    {
        let session_flag = format!("{harness}:{sid}");
        env.cmd()
            .args([
                "--session",
                &session_flag,
                "object",
                "register",
                file.to_str().unwrap(),
                "--type",
                "file",
            ])
            .assert()
            .success();
        env.cmd()
            .args([
                "--session",
                &session_flag,
                "blocker",
                "add",
                "obj_1",
                "--text",
                "keep until post-compact check",
            ])
            .assert()
            .success();

        let (out, want_event_name) = if let Some(start_payload) = cc_start_payload {
            let fyi_before: Option<String> = conn
                .query_row(
                    "SELECT last_fyi_at FROM sessions WHERE harness = ?1 AND harness_session_id = ?2",
                    [harness, sid],
                    |r| r.get(0),
                )
                .unwrap();
            let pc_out = run_hook(harness, "post-compact", &pc_payload);
            assert!(
                pc_out.stdout.is_empty(),
                "claude-code post-compact must emit empty stdout: {}",
                String::from_utf8_lossy(&pc_out.stdout)
            );
            let fyi_after_pc: Option<String> = conn
                .query_row(
                    "SELECT last_fyi_at FROM sessions WHERE harness = ?1 AND harness_session_id = ?2",
                    [harness, sid],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                fyi_after_pc, fyi_before,
                "claude-code post-compact must not advance last_fyi_at"
            );
            (
                run_hook(harness, "session-start", &start_payload),
                "SessionStart",
            )
        } else {
            (
                run_hook(harness, "post-compact", &pc_payload),
                "PostCompact",
            )
        };
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(!stdout.is_empty(), "{harness} compaction must emit context");
        let doc: serde_json::Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("{harness}: invalid JSON ({e}): {stdout:?}"));
        let text = if is_opencode {
            doc["context"].as_str().expect("opencode context string")
        } else {
            assert_eq!(
                doc["hookSpecificOutput"]["hookEventName"], want_event_name,
                "{harness}: {doc}"
            );
            doc["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .expect("additionalContext string")
        };
        assert!(text.contains("obj_1"), "{harness}: {text}");
        assert!(
            text.contains("keep until post-compact check"),
            "{harness}: {text}"
        );
        assert!(text.len() <= 4096, "{harness}: {} bytes", text.len());
        assert!(
            text.lines().count() <= 25,
            "{harness}: {} lines",
            text.lines().count()
        );
    }
    assert!(env.log().is_empty(), "{:?}", env.log());
}

#[test]
fn pi_hook_emits_json_and_reads_package_version_and_shell_attribution() {
    let env = Env::new("hook-pi").with_db();
    let run_pi = |event: &str, stdin: &[u8], extra: &[(&str, &str)]| -> Output {
        let mut cmd = env.cmd();
        cmd.args(["hook", "pi", event]).write_stdin(stdin.to_vec());
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(0), "hook must exit 0: {out:?}");
        assert!(
            out.stderr.is_empty(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };

    // 1. Plugin version discovery from `package.json` via `PLUGIN_ROOT`.
    let pkg_root = env.dir.join("pi-pkg");
    std::fs::create_dir_all(&pkg_root).unwrap();
    std::fs::write(
        pkg_root.join("package.json"),
        r#"{"name":"@smorinlabs/brot-pi","version":"0.10.0"}"#,
    )
    .unwrap();

    // Empty session-start emits empty stdout.
    let out = run_pi(
        "session-start",
        &fixture("pi/SessionStart.json"),
        &[("PLUGIN_ROOT", pkg_root.to_str().unwrap())],
    );
    assert!(out.stdout.is_empty(), "stdout: {:?}", out.stdout);

    // Reload keeps the session active and emits empty stdout.
    let out = run_pi("session-end", &fixture("pi/SessionEnd.reload.json"), &[]);
    assert!(out.stdout.is_empty());

    // Unhandled Pi event emits empty stdout.
    let out = run_pi("turn-end", b"{}", &[]);
    assert!(out.stdout.is_empty());

    // 2. Shell attribution via `PI_SESSION_ID`: an explicit registration +
    //    open agent blocker attributes to the Pi session, and both
    //    `session-start` and `post-compact` emit `{"context": ...}`.
    let note_file = env.dir.join("scratch.txt");
    std::fs::write(&note_file, "hi").unwrap();
    let pi_id = "00000000-0000-4000-8000-000000000001";
    env.cmd()
        .env("PI_SESSION_ID", pi_id)
        .args([
            "object",
            "register",
            note_file.to_str().unwrap(),
            "--type",
            "file",
        ])
        .assert()
        .success();
    env.cmd()
        .env("PI_SESSION_ID", pi_id)
        .args([
            "blocker",
            "add",
            "obj_1",
            "--text",
            "confirm before cleanup",
        ])
        .assert()
        .success();

    let out = run_pi("session-start", &fixture("pi/SessionStart.json"), &[]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        doc["context"]
            .as_str()
            .unwrap()
            .contains("confirm before cleanup"),
        "{doc}"
    );

    let out = run_pi("post-compact", &fixture("pi/PostCompact.json"), &[]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        doc["context"].as_str().unwrap().contains("obj_1"),
        "post-compact context: {doc}"
    );

    // Quit marks the session ended.
    let out = run_pi("session-end", &fixture("pi/SessionEnd.quit.json"), &[]);
    assert!(out.stdout.is_empty());

    let conn = Connection::open(&env.db).unwrap();
    let version: Option<String> = conn
        .query_row(
            "SELECT plugin_version FROM hook_events WHERE harness = 'pi' AND event = 'session-start' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(version.as_deref(), Some("0.10.0"));
    let (harness, liveness): (String, String) = conn
        .query_row(
            "SELECT harness, liveness FROM sessions WHERE harness_session_id = ?1",
            [pi_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((harness.as_str(), liveness.as_str()), ("pi", "ended"));
    assert!(env.log().is_empty(), "{:?}", env.log());
}

#[test]
fn p21_ts03_post_compact_render_failure_skips_context_and_commits_last_event() {
    let env = Env::new("hook-p21-fail-open").with_db();
    env.hook(
        &["claude-code", "session-start"],
        &fixture("claude-code/SessionStart.json"),
    );

    // Seed an object in the session's scope with an unknown blocker condition
    // so reading blockers fails during post-compact context rendering, and pin
    // an older last_event_at plus NULL last_fyi_at so we can prove which writes
    // commit.
    let conn = Connection::open(&env.db).unwrap();
    conn.execute_batch(
        "UPDATE sessions SET last_event_at = '2020-01-01T00:00:00.000Z', last_fyi_at = NULL \
           WHERE harness_session_id = '00000000-0000-4000-8000-000000000001';
         INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, \
           status_reason, created_at, updated_at) VALUES (1, 'file', 'file:/x', '{}', 'blocked', \
           't', 'r', 't', 't');
         INSERT INTO action_log (ts, action, object_id, session_id, trust, hostname, machine_id, \
           os_user, brot_version) SELECT 't', 'register', 1, id, 'hook', 'h', 'm', 'u', 'v' \
           FROM sessions WHERE harness_session_id = '00000000-0000-4000-8000-000000000001';
         INSERT INTO blockers (object_id, kind, condition, reference, state, created_at) \
           VALUES (1, 'checked', 'from-a-future-version', 'x', 'open', 't');",
    )
    .unwrap();

    // First Claude Code fires PostCompact: does not render context, commits
    // last_event_at, leaves last_fyi_at NULL, and writes no log line.
    env.hook(
        &["claude-code", "post-compact"],
        &fixture("claude-code/PostCompact.manual.json"),
    );
    assert!(env.log().is_empty(), "{:?}", env.log());
    conn.execute(
        "UPDATE sessions SET last_event_at = '2020-01-01T00:00:00.000Z' \
         WHERE harness_session_id = '00000000-0000-4000-8000-000000000001'",
        [],
    )
    .unwrap();

    // Then Claude Code fires SessionStart(source="compact"): post-compact render
    // fails open, skipping context and last_fyi_at while committing last_event_at.
    env.hook(
        &["claude-code", "session-start"],
        &fixture("claude-code/SessionStart.compact.json"),
    );

    assert_eq!(
        env.rows(),
        [
            row("claude-code", "session-start", "ok"),
            row("claude-code", "post-compact", "ok"),
            row("claude-code", "session-start", "ok"),
        ]
    );
    let (last_event_at, last_fyi_at, event_session): (Option<String>, Option<String>, Option<i64>) =
        conn.query_row(
            "SELECT s.last_event_at, s.last_fyi_at, \
               (SELECT session_id FROM hook_events ORDER BY id DESC LIMIT 1) \
             FROM sessions s WHERE harness_session_id = '00000000-0000-4000-8000-000000000001'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_ne!(
        last_event_at.as_deref(),
        Some("2020-01-01T00:00:00.000Z"),
        "last_event_at must commit even when post-compact rendering fails"
    );
    assert_eq!(
        last_fyi_at, None,
        "last_fyi_at must not be stamped when context was skipped"
    );
    assert!(event_session.is_some());

    let log = env.log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(
        log[0].contains("post-compact context was skipped"),
        "{log:?}"
    );
    assert!(log[0].contains("outcome=\"ok\""), "{log:?}");
    assert!(
        !log[0].contains("from-a-future-version"),
        "code only, no error message: {log:?}"
    );
    assert_clean(&log);

    // Non-Claude-Code harnesses (e.g. Muse) still render on `post-compact` and
    // keep the exact same fail-open behavior there.
    let muse_env = Env::new("hook-p21-fail-open-muse").with_db();
    muse_env.hook(
        &["muse", "post-compact"],
        &fixture("muse/PostCompact.manual.json"),
    );
    let mconn = Connection::open(&muse_env.db).unwrap();
    mconn
        .execute_batch(
            "UPDATE sessions SET last_event_at = '2020-01-01T00:00:00.000Z', last_fyi_at = NULL \
               WHERE harness = 'muse';
             INSERT INTO objects (id, type, locator_key, locator_json, status, status_checked_at, \
               status_reason, created_at, updated_at) VALUES (1, 'file', 'file:/x', '{}', 'blocked', \
               't', 'r', 't', 't');
             INSERT INTO action_log (ts, action, object_id, session_id, trust, hostname, machine_id, \
               os_user, brot_version) SELECT 't', 'register', 1, id, 'hook', 'h', 'm', 'u', 'v' \
               FROM sessions WHERE harness = 'muse';
             INSERT INTO blockers (object_id, kind, condition, reference, state, created_at) \
               VALUES (1, 'checked', 'from-a-future-version', 'x', 'open', 't');",
        )
        .unwrap();
    muse_env.hook(
        &["muse", "post-compact"],
        &fixture("muse/PostCompact.manual.json"),
    );
    let (m_last_event, m_last_fyi): (Option<String>, Option<String>) = mconn
        .query_row(
            "SELECT last_event_at, last_fyi_at FROM sessions WHERE harness = 'muse'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_ne!(m_last_event.as_deref(), Some("2020-01-01T00:00:00.000Z"));
    assert_eq!(m_last_fyi, None);
    let mlog = muse_env.log();
    assert_eq!(mlog.len(), 1, "{mlog:?}");
    assert!(
        mlog[0].contains("post-compact context was skipped"),
        "{mlog:?}"
    );
    assert!(mlog[0].contains("outcome=\"ok\""), "{mlog:?}");
    assert!(!mlog[0].contains("from-a-future-version"), "{mlog:?}");
    assert_clean(&mlog);
}

#[test]
fn p24_ts03_pre_tool_guard_end_to_end_across_harnesses_and_modes() {
    let env = Env::new("hook-p24-guard").with_db();
    let work = env.dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let tracked = work.join("report.csv");
    std::fs::write(&tracked, "a,b\n").unwrap();
    let safe_file = work.join("untracked.tmp");
    std::fs::write(&safe_file, "tmp\n").unwrap();

    // Register a tracked file, a tracked worktree + branch, and a tracked PR.
    let repo = work.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let wt = work.join("wt-fix");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/guard-me",
            wt.to_str().unwrap(),
        ],
    );

    env.cmd()
        .args([
            "object",
            "register",
            tracked.to_str().unwrap(),
            "--type",
            "file",
        ])
        .assert()
        .success();
    env.cmd()
        .args([
            "object",
            "register",
            wt.to_str().unwrap(),
            "--type",
            "worktree",
        ])
        .assert()
        .success();
    env.cmd()
        .args([
            "object",
            "register",
            "feat/guard-me",
            "--type",
            "branch",
            "--repo",
            repo.to_str().unwrap(),
        ])
        .assert()
        .success();
    env.cmd()
        .args([
            "object",
            "register",
            "https://github.com/acme/demo/pull/42",
            "--type",
            "pr",
        ])
        .assert()
        .success();

    let cfg_path = env.dir.join("guard.toml");
    let run_pre = |harness: &str, payload: serde_json::Value, cfg: Option<&Path>| -> Output {
        let mut cmd = env.cmd();
        if let Some(p) = cfg {
            cmd.env("BROT_CONFIG", p);
        }
        let out = cmd
            .args(["hook", harness, "pre-tool"])
            .write_stdin(payload.to_string().into_bytes())
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "{harness} pre-tool must exit 0: {out:?}"
        );
        assert!(
            out.stderr.is_empty(),
            "{harness} stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };

    let make_payload = |harness: &str, command: &str, cwd: &Path| -> serde_json::Value {
        match harness {
            "claude-code" | "codex" | "borg1" => serde_json::json!({
                "session_id": "s-guard",
                "cwd": cwd,
                "hook_event_name": "PreToolUse",
                "tool_name": "Bash",
                "tool_input": { "command": command },
            }),
            "muse" => serde_json::json!({
                "session_id": "s-guard",
                "cwd": cwd,
                "hook_event_name": "PreToolUse",
                "tool_name": "bash",
                "tool_input": { "command": command, "workdir": cwd },
            }),
            "opencode" => serde_json::json!({
                "tool": "shell",
                "sessionID": "s-guard",
                "input": { "command": command, "workdir": cwd },
            }),
            "antigravity" => serde_json::json!({
                "conversationId": "s-guard",
                "cwd": cwd,
                "hookEventName": "PreToolUse",
                "toolCall": {
                    "name": "run_command",
                    "args": { "CommandLine": command, "Cwd": cwd },
                },
            }),
            "pi" => serde_json::json!({
                "type": "tool_call",
                "sessionId": "s-guard",
                "cwd": cwd,
                "toolName": "bash",
                "input": { "command": command },
            }),
            "deepseek-harness" => serde_json::json!({
                "sessionId": "s-guard",
                "cwd": cwd,
                "tool": "bash",
                "input": { "command": command, "workdir": cwd },
            }),
            other => panic!("unexpected harness {other}"),
        }
    };

    let rm_tracked = format!("rm -f {}", tracked.display());
    // 1. Default (`off`): pass-through across all 7 harnesses.
    for harness in [
        "claude-code",
        "codex",
        "muse",
        "opencode",
        "antigravity",
        "borg1",
        "pi",
        "deepseek-harness",
    ] {
        let out = run_pre(harness, make_payload(harness, &rm_tracked, &work), None);
        if harness == "antigravity" {
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                "{}\n",
                "antigravity off must emit {{}}"
            );
        } else {
            assert!(
                out.stdout.is_empty(),
                "{harness} off must emit nothing: {:?}",
                String::from_utf8_lossy(&out.stdout)
            );
        }
    }

    // 2. `warn` mode across all 7 harnesses.
    std::fs::write(&cfg_path, "[guard]\nmode = \"warn\"\n").unwrap();
    for harness in [
        "claude-code",
        "codex",
        "muse",
        "opencode",
        "antigravity",
        "borg1",
        "pi",
        "deepseek-harness",
    ] {
        let out = run_pre(
            harness,
            make_payload(harness, &rm_tracked, &work),
            Some(&cfg_path),
        );
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{harness} warn JSON ({e}): {:?}", out.stdout));
        let msg = match harness {
            "claude-code" | "codex" | "muse" | "borg1" => {
                assert_eq!(doc["hookSpecificOutput"]["hookEventName"], "PreToolUse");
                assert!(
                    doc["hookSpecificOutput"]["permissionDecision"].is_null(),
                    "{harness} warn must not set permissionDecision: {doc}"
                );
                doc["hookSpecificOutput"]["additionalContext"]
                    .as_str()
                    .unwrap()
            }
            "opencode" | "pi" | "deepseek-harness" => {
                assert_eq!(doc["decision"], "warn");
                assert_eq!(doc["context"], doc["reason"]);
                doc["reason"].as_str().unwrap()
            }
            "antigravity" => {
                assert_eq!(doc["decision"], "allow");
                doc["reason"].as_str().unwrap()
            }
            _ => unreachable!(),
        };
        assert!(msg.contains("obj_1"), "{harness} warn msg: {msg}");
        assert!(
            msg.contains("brot object clean obj_1"),
            "{harness} warn msg: {msg}"
        );

        // Safe command in warn mode emits no warning.
        let safe = run_pre(
            harness,
            make_payload(harness, "ls -la", &work),
            Some(&cfg_path),
        );
        if harness == "antigravity" {
            assert_eq!(String::from_utf8_lossy(&safe.stdout), "{}\n");
        } else {
            assert!(safe.stdout.is_empty(), "{harness} safe: {:?}", safe.stdout);
        }
    }

    // 3. `block` mode across all 7 harnesses, plus worktree/branch/PR/deny-list targets.
    std::fs::write(&cfg_path, "[guard]\nmode = \"block\"\n").unwrap();
    for harness in [
        "claude-code",
        "codex",
        "muse",
        "opencode",
        "antigravity",
        "borg1",
        "pi",
        "deepseek-harness",
    ] {
        let out = run_pre(
            harness,
            make_payload(harness, &rm_tracked, &work),
            Some(&cfg_path),
        );
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{harness} block JSON ({e}): {:?}", out.stdout));
        let msg = match harness {
            "claude-code" | "codex" | "muse" | "borg1" => {
                assert_eq!(doc["hookSpecificOutput"]["hookEventName"], "PreToolUse");
                assert_eq!(doc["hookSpecificOutput"]["permissionDecision"], "deny");
                doc["hookSpecificOutput"]["permissionDecisionReason"]
                    .as_str()
                    .unwrap()
            }
            "opencode" | "antigravity" | "pi" | "deepseek-harness" => {
                assert_eq!(doc["decision"], "deny");
                doc["reason"].as_str().unwrap()
            }
            _ => unreachable!(),
        };
        assert!(msg.contains("obj_1"), "{harness} block msg: {msg}");
        assert!(
            msg.contains("brot object clean obj_1"),
            "{harness} block msg: {msg}"
        );
    }

    // Worktree (`git worktree remove`), branch (`git branch -D`), PR (`gh pr close`),
    // and deny-listed path (`rm -rf ~/.local/share/brot` / `rm /etc/hosts`).
    for (cmd, want_substr, cwd) in [
        (
            format!("git worktree remove {}", wt.display()),
            "brot object clean obj_2",
            repo.as_path(),
        ),
        (
            "git branch -D feat/guard-me".to_owned(),
            "brot object clean obj_3",
            repo.as_path(),
        ),
        (
            "gh pr close https://github.com/acme/demo/pull/42".to_owned(),
            "brot object clean obj_4",
            repo.as_path(),
        ),
        (
            format!("rm -rf {}", env.dir.join("data/brot").display()),
            "protected path",
            work.as_path(),
        ),
        (
            "rm -f /etc/hosts".to_owned(),
            "protected path",
            work.as_path(),
        ),
    ] {
        let out = run_pre(
            "claude-code",
            make_payload("claude-code", &cmd, cwd),
            Some(&cfg_path),
        );
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|e| panic!("{cmd}: invalid JSON ({e}): {:?}", out.stdout));
        assert_eq!(
            doc["hookSpecificOutput"]["permissionDecision"], "deny",
            "{cmd}: {doc}"
        );
        let reason = doc["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap();
        assert!(reason.contains(want_substr), "{cmd}: {reason}");
    }

    // Untracked file & `brot object clean` are never blocked even in `block` mode.
    for safe_cmd in [
        format!("rm -f {}", safe_file.display()),
        "brot object clean obj_1".to_owned(),
        format!("echo \"rm -rf {}\"", tracked.display()),
    ] {
        let out = run_pre(
            "claude-code",
            make_payload("claude-code", &safe_cmd, &work),
            Some(&cfg_path),
        );
        assert!(
            out.stdout.is_empty(),
            "safe command blocked: {safe_cmd} -> {:?}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    // 4. Project-layer tightening (`off -> block`) takes effect from payload `cwd`,
    //    while project-layer weakening (`user=block`, `project=off`) fails open (`BROT203`).
    let proj_cfg = repo.join(".brot/brot_config.toml");
    std::fs::create_dir_all(proj_cfg.parent().unwrap()).unwrap();
    std::fs::write(&proj_cfg, "[guard]\nmode = \"block\"\n").unwrap();
    let tightened = run_pre(
        "claude-code",
        make_payload("claude-code", "git branch -D feat/guard-me", &repo),
        None,
    );
    let doc: serde_json::Value = serde_json::from_slice(&tightened.stdout).unwrap();
    assert_eq!(doc["hookSpecificOutput"]["permissionDecision"], "deny");

    std::fs::write(&proj_cfg, "[guard]\nmode = \"off\"\n").unwrap();
    let weakened = run_pre(
        "claude-code",
        make_payload("claude-code", "git branch -D feat/guard-me", &repo),
        Some(&cfg_path),
    );
    assert!(
        weakened.stdout.is_empty(),
        "project weakening BROT203 must fail open: {:?}",
        String::from_utf8_lossy(&weakened.stdout)
    );
    std::fs::remove_dir_all(proj_cfg.parent().unwrap()).unwrap();

    // 5. Fail-open on invalid config and missing DB.
    let bad_cfg = env.dir.join("bad-guard.toml");
    std::fs::write(&bad_cfg, "[guard]\nmode = \"not-a-mode\"\n").unwrap();
    let out = run_pre(
        "claude-code",
        make_payload("claude-code", &rm_tracked, &work),
        Some(&bad_cfg),
    );
    assert!(out.stdout.is_empty(), "invalid config must fail open");
    let agy_bad = run_pre(
        "antigravity",
        make_payload("antigravity", &rm_tracked, &work),
        Some(&bad_cfg),
    );
    assert_eq!(
        String::from_utf8_lossy(&agy_bad.stdout),
        "{}\n",
        "antigravity invalid config must fail open with {{}}"
    );

    let missing_env = Env::new("hook-p24-missing-db");
    let out = missing_env
        .cmd()
        .env("BROT_CONFIG", &cfg_path)
        .args(["hook", "claude-code", "pre-tool"])
        .write_stdin(
            make_payload("claude-code", &rm_tracked, &work)
                .to_string()
                .into_bytes(),
        )
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty(), "missing DB must fail open");
    assert!(out.stderr.is_empty());

    let agy_missing = missing_env
        .cmd()
        .env("BROT_CONFIG", &cfg_path)
        .args(["hook", "antigravity", "pre-tool"])
        .write_stdin(
            make_payload("antigravity", &rm_tracked, &work)
                .to_string()
                .into_bytes(),
        )
        .output()
        .unwrap();
    assert_eq!(agy_missing.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&agy_missing.stdout), "{}\n");
    assert!(agy_missing.stderr.is_empty());
}

#[test]
fn borg1_hook_e2e_context_compact_monitor_guard_and_shell_attribution() {
    let env = Env::new("hook-borg1").with_db();
    let run_b1 = |event: &str, stdin: &[u8], extra: &[(&str, &str)]| -> Output {
        let mut cmd = env.cmd();
        cmd.args(["hook", "borg1", event])
            .write_stdin(stdin.to_vec());
        for (k, v) in extra {
            cmd.env(k, v);
        }
        let out = cmd.output().unwrap();
        assert_eq!(out.status.code(), Some(0), "hook must exit 0: {out:?}");
        assert!(
            out.stderr.is_empty(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };

    // 1. Empty session-start emits empty stdout.
    let out = run_b1("session-start", &fixture("borg1/SessionStart.json"), &[]);
    assert!(out.stdout.is_empty(), "empty scope prints nothing");

    // 2. Shell attribution via `BORG1_SESSION_ID`: register a file and add a blocker.
    let note_file = env.dir.join("scratch.txt");
    std::fs::write(&note_file, "hi").unwrap();
    let b1_id = "00000000-0000-4000-8000-000000000001";
    env.cmd()
        .env("BORG1_SESSION_ID", b1_id)
        .args([
            "object",
            "register",
            note_file.to_str().unwrap(),
            "--type",
            "file",
        ])
        .assert()
        .success();
    env.cmd()
        .env("BORG1_SESSION_ID", b1_id)
        .args([
            "blocker",
            "add",
            "obj_1",
            "--text",
            "confirm before cleanup",
        ])
        .assert()
        .success();

    // 3. Post-compaction `SessionStart` (`source: "compact"`) emits `post_compact_fyi`
    //    (tracked objects + open blockers) in the `SessionStart` Claude envelope.
    let out = run_b1(
        "session-start",
        &fixture("borg1/SessionStart.compact.json"),
        &[],
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["hookSpecificOutput"]["hookEventName"], "SessionStart");
    let ctx = doc["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(ctx.contains("Tracked objects (1):"), "{doc}");
    assert!(ctx.contains("confirm before cleanup"), "{doc}");

    // 4. `PreToolUse` on `Monitor` blocks raw delete when `[guard] mode = "block"`.
    let cfg_path = env.dir.join("guard.toml");
    std::fs::write(&cfg_path, "[guard]\nmode = \"block\"\n").unwrap();
    let monitor_payload = serde_json::json!({
        "session_id": b1_id,
        "cwd": env.dir.path(),
        "hook_event_name": "PreToolUse",
        "tool_name": "Monitor",
        "tool_input": { "command": format!("rm -f {}", note_file.display()) }
    });
    let out = run_b1(
        "pre-tool",
        monitor_payload.to_string().as_bytes(),
        &[("BROT_CONFIG", cfg_path.to_str().unwrap())],
    );
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    assert_eq!(doc["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(
        doc["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("obj_1"),
        "{doc}"
    );

    // 5. `SessionEnd` marks the session ended and prints nothing.
    let out = run_b1("session-end", &fixture("borg1/SessionEnd.json"), &[]);
    assert!(out.stdout.is_empty());
    let conn = Connection::open(&env.db).unwrap();
    let (harness, liveness, end_reason): (String, String, Option<String>) = conn
        .query_row(
            "SELECT harness, liveness, end_reason FROM sessions WHERE harness_session_id = ?1",
            [b1_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (harness.as_str(), liveness.as_str(), end_reason.as_deref()),
        ("borg1", "ended", Some("exit"))
    );
    assert!(env.log().is_empty(), "{:?}", env.log());
}

/// P36-T06 end-to-end real-git + SQLite + `brot status` regression test:
/// running a masked compound shell command like `git branch <existing>; true`
/// exits 0 in a real shell even though `git branch` fails, and MUST stamp
/// `creation_proving = 0` so `brot status` / `brot sweep` keep the pre-existing
/// branch in `needs-validation` instead of granting Q1 auto-sweep authority.
#[test]
fn p36_t06_masked_compound_branch_stays_needs_validation_e2e() {
    let env = Env::new("hook-p36-t06").with_db();
    let repo = env.dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |cwd: &Path, args: &[&str]| {
        let mut cmd = std::process::Command::new("git");
        support::repo::scrub_git_env(&mut cmd);
        let out = cmd.current_dir(cwd).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.email", "test@example.com"]);
    git(&repo, &["config", "user.name", "Test"]);
    std::fs::write(repo.join("README.md"), "init\n").unwrap();
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    // Pre-existing branches and a pre-existing linked worktree (merged into main
    // so only Gate 1 `creation_proving` separates `needs-validation` from `ready`).
    for br in [
        "feat/pre-existing",
        "feat/pre-existing-co",
        "feat/pre-existing-sw",
        "feat/pre-existing-wt-br",
    ] {
        git(&repo, &["branch", br]);
    }
    let pre_wt = env.dir.join("pre-existing-wt");
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            pre_wt.to_str().unwrap(),
            "feat/pre-existing-wt-br",
        ],
    );
    // Advance main with a commit from pre-existing? Even better: advance
    // `feat/pre-existing` by one commit and fast-forward merge into `main` so
    // it has a different tip if needed, while `creation_sha` would equal tip.
    // Even if tip == main, checking `creation_proving = 0` AND `brot status`
    // bucket == `needs-validation` proves Gate 1 stays closed.
    let run_sh = |cmd: &str| {
        let mut sh = std::process::Command::new("sh");
        support::repo::scrub_git_env(&mut sh);
        let out = sh.current_dir(&repo).args(["-c", cmd]).output().unwrap();
        assert!(
            out.status.success(),
            "expected shell exit 0 for `{cmd}`, got {:?}: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
    };

    let repo_canon = std::fs::canonicalize(&repo).unwrap();
    let pre_wt_canon = std::fs::canonicalize(&pre_wt).unwrap();
    let mut call_seq = 0usize;
    let mut fire_hook = |cmd: &str| {
        call_seq += 1;
        let payload = serde_json::json!({
            "session_id": "s-p36-t06-e2e",
            "tool_use_id": format!("toolu_e2e_{call_seq}"),
            "cwd": repo_canon,
            "tool_name": "Bash",
            "tool_input": { "command": cmd },
            "tool_response": { "stdout": "", "stderr": "", "interrupted": false }
        });
        env.hook(
            &["claude-code", "post-tool-use"],
            payload.to_string().as_bytes(),
        );
    };

    // Masked failing commands really exit 0 in `sh -c`!
    let masked_cmds = [
        "git branch feat/pre-existing; true".to_owned(),
        "git checkout -b feat/pre-existing-co; true".to_owned(),
        "git switch -c feat/pre-existing-sw; true".to_owned(),
        format!(
            "git worktree add -b feat/pre-existing-wt-br {}; true",
            pre_wt_canon.display()
        ),
    ];
    for cmd in &masked_cmds {
        run_sh(cmd);
        fire_hook(cmd);
    }

    // Genuine newly-created branches in clean single and `&&` commands.
    for cmd in [
        "git branch feat/brand-new",
        "git branch feat/brand-new-and && echo ok",
    ] {
        run_sh(cmd);
        fire_hook(cmd);
    }

    // Verify exact SQLite `creation_proving` values.
    let conn = Connection::open(&env.db).unwrap();
    let cp_branch = |name: &str| -> i64 {
        conn.query_row(
            "SELECT creation_proving FROM objects WHERE type = 'branch' AND locator_key LIKE ?1",
            [format!("%#refs/heads/{name}")],
            |r| r.get(0),
        )
        .unwrap_or_else(|e| panic!("missing branch {name}: {e}"))
    };
    let cp_wt: i64 = conn
        .query_row(
            "SELECT creation_proving FROM objects WHERE type = 'worktree' AND locator_key LIKE ?1",
            [format!("worktree:{}?repo=%", pre_wt_canon.display())],
            |r| r.get(0),
        )
        .unwrap();

    for masked_br in [
        "feat/pre-existing",
        "feat/pre-existing-co",
        "feat/pre-existing-sw",
        "feat/pre-existing-wt-br",
    ] {
        assert_eq!(
            cp_branch(masked_br),
            0,
            "masked existing branch `{masked_br}` MUST have creation_proving = 0"
        );
    }
    assert_eq!(
        cp_wt, 0,
        "masked pre-existing worktree MUST have creation_proving = 0"
    );
    assert_eq!(
        cp_branch("feat/brand-new"),
        1,
        "clean `git branch feat/brand-new` MUST have creation_proving = 1"
    );
    assert_eq!(
        cp_branch("feat/brand-new-and"),
        1,
        "clean `git branch feat/brand-new-and && echo ok` MUST have creation_proving = 1"
    );

    // Advance and fast-forward merge BOTH `feat/pre-existing` (masked) and
    // `feat/brand-new` (exit-proved) into `main` so both satisfy local EOL
    // checks; `brot status --offline --json` MUST keep `feat/pre-existing` in
    // `needs-review` (Gate 1 / K402 blocked, `needs_validation = true`) while
    // promoting `feat/brand-new` to `ready` (Gate 1 satisfied).
    for (br, file) in [
        ("feat/pre-existing", "work-pre.txt"),
        ("feat/brand-new", "work-new.txt"),
    ] {
        git(&repo, &["checkout", "-q", br]);
        std::fs::write(repo.join(file), "done\n").unwrap();
        git(&repo, &["add", file]);
        git(&repo, &["commit", "-q", "-m", file]);
        git(&repo, &["checkout", "-q", "main"]);
        git(&repo, &["merge", "-q", "--no-ff", "-m", file, br]);
    }

    let status_out = env
        .cmd()
        .current_dir(&repo_canon)
        .env("CLAUDE_CODE_SESSION_ID", "s-p36-t06-e2e")
        .args(["status", "--offline", "--json"])
        .output()
        .unwrap();
    assert_eq!(
        status_out.status.code(),
        Some(0),
        "brot status failed: {}",
        String::from_utf8_lossy(&status_out.stderr)
    );
    let status_doc: serde_json::Value = serde_json::from_slice(&status_out.stdout).unwrap();
    let find_status_item = |branch: &str| {
        status_doc["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| {
                i["locator"]
                    .as_str()
                    .is_some_and(|k| k.ends_with(&format!("#refs/heads/{branch}")))
            })
            .unwrap_or_else(|| panic!("{branch} in brot status: {status_doc}"))
    };
    let pre_item = find_status_item("feat/pre-existing");
    assert_eq!(
        pre_item["bucket"], "needs-review",
        "masked pre-existing branch MUST stay in needs-review even after merge: {pre_item}"
    );
    assert_eq!(
        pre_item["needs_validation"], true,
        "masked pre-existing branch MUST keep needs_validation=true: {pre_item}"
    );
    assert_eq!(
        pre_item["deciding_check"]["code"], "K402",
        "masked pre-existing branch MUST be blocked by K402: {pre_item}"
    );
    let new_item = find_status_item("feat/brand-new");
    assert_eq!(
        new_item["bucket"], "ready",
        "clean exit-proved brand-new branch MUST reach ready after local merge: {new_item}"
    );
    assert!(env.log().is_empty(), "{:?}", env.log());
}

/// Regression test: running `p36_t06_masked_compound_branch_stays_needs_validation_e2e`
/// inside a git hook environment (with `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`,
/// `GIT_COMMON_DIR`, `GIT_CONFIG_GLOBAL`, etc. pointing at an outer repository)
/// MUST pass without mutating the outer repository's config, HEAD, branches, or
/// worktrees.
#[test]
fn p36_t06_ignores_inherited_git_dir_and_config() {
    let sentinel_root = support::temp_dir("p36-t06-git-hook-sentinel");
    let host_repo = sentinel_root.join("host");
    std::fs::create_dir_all(&host_repo).unwrap();

    let host_git = |args: &[&str]| -> String {
        let out = support::repo::git_cmd(&host_repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "sentinel git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };

    host_git(&["init", "-q", "-b", "main"]);
    host_git(&["config", "user.name", "sentinel-owner"]);
    host_git(&["config", "user.email", "sentinel@example.invalid"]);
    std::fs::write(host_repo.join("HOST.md"), "sentinel\n").unwrap();
    host_git(&["add", "HOST.md"]);
    host_git(&["commit", "-q", "-m", "sentinel init"]);

    let head_before = host_git(&["rev-parse", "HEAD"]);
    let host_git_dir = host_repo.join(".git");
    let poisoned_global = sentinel_root.join("poisoned.gitconfig");
    std::fs::write(
        &poisoned_global,
        "[user]\n\tname = poisoned\n\temail = poisoned@example.invalid\n[commit]\n\tgpgsign = true\n",
    )
    .unwrap();

    let exe = std::env::current_exe().expect("current test binary path");
    let out = std::process::Command::new(exe)
        .args([
            "--exact",
            "cli_hook::p36_t06_masked_compound_branch_stays_needs_validation_e2e",
        ])
        .env("GIT_DIR", &host_git_dir)
        .env("GIT_WORK_TREE", &host_repo)
        .env("GIT_INDEX_FILE", host_git_dir.join("index"))
        .env("GIT_COMMON_DIR", &host_git_dir)
        .env("GIT_OBJECT_DIRECTORY", host_git_dir.join("objects"))
        .env(
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            host_git_dir.join("objects"),
        )
        .env("GIT_NAMESPACE", "hostile")
        .env("GIT_PREFIX", "subdir/")
        .env("GIT_CONFIG_GLOBAL", &poisoned_global)
        .output()
        .expect("spawn child test under hostile GIT_* env");

    assert!(
        out.status.success(),
        "p36_t06 failed under inherited GIT_* env:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        host_git(&["config", "--local", "--get", "core.bare"]),
        "false"
    );
    assert_eq!(
        host_git(&["config", "--local", "--get", "user.name"]),
        "sentinel-owner"
    );
    assert_eq!(
        host_git(&["config", "--local", "--get", "user.email"]),
        "sentinel@example.invalid"
    );
    assert_eq!(host_git(&["rev-parse", "HEAD"]), head_before);
    assert_eq!(host_git(&["branch", "--format=%(refname:short)"]), "main");
    let wt_count = host_git(&["worktree", "list", "--porcelain"])
        .lines()
        .filter(|l| l.starts_with("worktree "))
        .count();
    assert_eq!(wt_count, 1, "sentinel repo must have no extra worktrees");
}
