//! P04-TS04 through the built binary: `brot hook` is fail-open (FR-HOOK-8,
//! design §10.1). Every case exits 0, prints nothing on stderr and nothing
//! on stdout, and the failures append a line to `hook.log`. A hook never
//! creates, converts, or migrates the database.
#![cfg(unix)]
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
mod support;

use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::{Duration, Instant};

use assert_cmd::cargo::cargo_bin_cmd;
use rusqlite::Connection;

struct Env {
    dir: PathBuf,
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
        cmd
    }

    /// A migrated database, made by an ordinary command.
    fn with_db(self) -> Self {
        self.cmd().args(["session", "list"]).assert().success();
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
    let env = Env::new("hook-pre-tool").with_db();
    env.hook(&["claude-code", "pre-tool"], b"anything");
    assert_eq!(env.rows(), [row("claude-code", "pre-tool", "ignored")]);
    assert_eq!(env.log().len(), 1);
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
    // Without a plugin root: no version.
    env.hook(&["claude-code", "pre-tool"], b"{}");
    let conn = Connection::open(&env.db).unwrap();
    let mut stmt = conn
        .prepare("SELECT plugin_version FROM hook_events ORDER BY id")
        .unwrap();
    let got: Vec<Option<String>> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(got, [Some("0.4.0".to_owned()), None]);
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
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=brot-test",
            "-c",
            "user.email=brot@example.invalid",
        ])
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {:?}", out);
}

/// A `git` on `PATH` that logs each call to `<dir>/git.log` and runs the
/// real one: the hook's git spawns, counted.
fn git_shim(dir: &Path) -> PathBuf {
    let real = std::process::Command::new("sh")
        .args(["-c", "command -v git"])
        .output()
        .unwrap();
    let real = String::from_utf8(real.stdout).unwrap().trim().to_owned();
    let bin = dir.join("shim");
    std::fs::create_dir_all(&bin).unwrap();
    let script = bin.join("git");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nexec '{real}' \"$@\"\n",
            dir.join("git.log").display()
        ),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&script, perms).unwrap();
    bin
}

fn spawns(dir: &Path) -> usize {
    let n = std::fs::read_to_string(dir.join("git.log"))
        .map(|t| t.lines().count())
        .unwrap_or(0);
    let _ = std::fs::remove_file(dir.join("git.log"));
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
    let bin = git_shim(&env.dir);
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
        spawns(&env.dir)
    };
    // As built (design §10.1): one combined `rev-parse` per worktree, plus
    // one `show-ref` per branch; the new worktree's repository is reused.
    assert_eq!(run("git worktree add wt/x-fix -b x-fix"), 2);
    assert_eq!(run("git worktree add wt/plain main"), 1);
    assert_eq!(run("git branch topic"), 2);
    assert_eq!(run("ls"), 0);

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
        ]
    );
    assert!(env.log().is_empty(), "{:?}", env.log());
}
