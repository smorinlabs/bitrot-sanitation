//! P36 end-to-end integration tests for front-door `brot status`, `brot sweep`,
//! and the read-only `brot check` registry (Q1–Q4 + follow-ups) using real Git
//! repositories, real SQLite stores, zero-network `core.sshCommand` shims, and
//! the logging `gh` stub (`tests/fixtures/bin/gh`).
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::Connection;
use serde_json::{Value, json};

use crate::p05_support as p05;
use crate::support;
use crate::support::repo::{Repo, git};

mod handoff;

struct GhRemoteFixture {
    _root: support::TempDirGuard,
    bare: PathBuf,
    repo: Repo,
}

impl GhRemoteFixture {
    fn new(label: &str) -> Self {
        let root = support::temp_dir(label);
        let bare = root.join("origin.git");
        git(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
        let ssh_script = root.join("fake-ssh.sh");
        write_ssh_shim(&ssh_script, &bare);

        let repo_dir = root.join("repo");
        git(&root, &["init", "-q", "-b", "main", "repo"]);
        let repo = Repo::at(&root, &repo_dir);
        repo.git(&["config", "user.email", "test@example.invalid"]);
        repo.git(&["config", "user.name", "Test"]);
        let ssh_cmd = support::shell_quote_posix(ssh_script.to_str().unwrap());
        repo.git(&["config", "core.sshCommand", &ssh_cmd]);
        repo.git(&["remote", "add", "origin", "git@github.com:o/r.git"]);
        repo.commit("base.txt", "base\n", "init");
        repo.git(&["push", "-q", "-u", "origin", "main"]);
        repo.git(&["remote", "set-head", "origin", "main"]);
        Self {
            _root: root,
            bare,
            repo,
        }
    }

    fn push_branch(&self, branch: &str, file: &str, content: &str) -> String {
        self.repo.git(&["switch", "-q", "-c", branch]);
        let sha = self
            .repo
            .commit(file, content, &format!("work on {branch}"));
        self.repo.git(&["push", "-q", "origin", branch]);
        self.repo.git(&["switch", "-q", "main"]);
        sha
    }

    fn repo_s(&self) -> &str {
        self.repo.path.to_str().unwrap()
    }
}

fn write_ssh_shim(path: &Path, bare: &Path) {
    let bare_s = bare.to_str().unwrap();
    let script = format!(
        "#!/bin/sh\n\
         set -eu\n\
         cmd=\"\"\n\
         for a in \"$@\"; do cmd=\"$a\"; done\n\
         case \"$cmd\" in\n\
           *git-upload-pack*) exec git-upload-pack '{bare_s}' ;;\n\
           *git-receive-pack*) exec git-receive-pack '{bare_s}' ;;\n\
           *) echo \"unexpected ssh cmd: $cmd\" >&2; exit 1 ;;\n\
         esac\n"
    );
    std::fs::write(path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

struct RunOut {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl RunOut {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid JSON ({e}):\nstdout: {}\nstderr: {}",
                self.stdout, self.stderr
            )
        })
    }
}

fn run_brot(
    db: &Path,
    cfg_dir: &Path,
    cwd: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> RunOut {
    let gh_bin = p05::gh_stub_bin();
    let path = p05::path_with(&gh_bin);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_brot"));
    cmd.args(args)
        .current_dir(cwd)
        .env("PATH", &path)
        .env("BROT_DB", db)
        .env("XDG_CONFIG_HOME", cfg_dir)
        .env("XDG_CONFIG_DIRS", "/nonexistent")
        .env("XDG_DATA_HOME", db.parent().unwrap())
        .env("XDG_STATE_HOME", db.parent().unwrap())
        .env_remove("BROT_CONFIG")
        .env_remove("BROT_SESSION")
        .env_remove("BROT_OUTPUT")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("MUSE_SESSION_ID")
        .env_remove("OPENCODE_SESSION_ID")
        .env_remove("ANTIGRAVITY_CONVERSATION_ID")
        .env_remove("BORG1_SESSION_ID")
        .env_remove("PI_SESSION_ID")
        .env_remove("DSH_SESSION_ID");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    RunOut {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn run_hook(db: &Path, cfg_dir: &Path, cwd: &Path, harness: &str, event: &str, payload: &Value) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_brot"));
    cmd.args(["hook", harness, event])
        .current_dir(cwd)
        .env("BROT_DB", db)
        .env("XDG_CONFIG_HOME", cfg_dir)
        .env("XDG_CONFIG_DIRS", "/nonexistent")
        .env("XDG_DATA_HOME", db.parent().unwrap())
        .env("XDG_STATE_HOME", db.parent().unwrap())
        .env_remove("BROT_CONFIG")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(
        out.stderr.is_empty(),
        "hook must write zero stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn p36_ts01_check_registry_read_only_and_sweep_forbids_override_flags() {
    let dir = support::temp_dir("p36-ts01");
    let db = dir.join("state/brot.db");
    let cfg = dir.join("config");
    std::fs::create_dir_all(&cfg).unwrap();

    // `brot check list` and `brot check view` never create or touch the DB.
    let list = run_brot(&db, &cfg, &dir, &["check", "list", "--json"], &[]);
    assert_eq!(list.code, Some(0), "{}", list.stderr);
    let doc = list.json();
    assert_eq!(doc["configurable"], false);
    assert_eq!(doc["checks"].as_array().unwrap().len(), 25);

    let view = run_brot(&db, &cfg, &dir, &["check", "view", "k301", "--json"], &[]);
    assert_eq!(view.code, Some(0), "{}", view.stderr);
    assert_eq!(view.json()["check"]["id"], "fs.ignored-files-safe");

    let missing = run_brot(&db, &cfg, &dir, &["check", "view", "K999"], &[]);
    assert_eq!(missing.code, Some(3), "{}", missing.stderr);
    assert!(missing.stderr.contains("BROT301"), "{}", missing.stderr);

    // `brot sweep` MUST NOT accept --force, --override, or --force-agent.
    for bad in [
        &["sweep", "--force"][..],
        &["sweep", "--override", "BROT504:dirty-tree"][..],
        &["sweep", "--force-agent"][..],
        &["sweep", "--fetch", "--offline"][..],
        &["sweep", "--fetch", "--local-only"][..],
    ] {
        let out = run_brot(
            &db,
            &cfg,
            &dir,
            bad,
            &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
        );
        assert_eq!(
            out.code,
            Some(2),
            "{bad:?}: stdout={} stderr={}",
            out.stdout,
            out.stderr
        );
    }

    assert!(
        !db.exists(),
        "brot check / rejected sweep flags must never create DB"
    );
}

#[test]
fn p36_ts02_status_missing_and_behind_db_strictly_read_only() {
    let dir = support::temp_dir("p36-ts02");
    let db = dir.join("state/brot.db");
    let cfg = dir.join("config");
    std::fs::create_dir_all(&cfg).unwrap();

    // Missing DB: status exits 0 with NOT REGISTERED (0 evaluated) and creates no DB.
    let st = run_brot(
        &db,
        &cfg,
        &dir,
        &["status"],
        &[("CLAUDE_CODE_SESSION_ID", "sess-missing")],
    );
    assert_eq!(st.code, Some(0), "{}", st.stderr);
    assert!(st.stdout.contains("Scope:"), "{}", st.stdout);
    assert!(
        st.stdout.contains("NOT REGISTERED (0 evaluated)"),
        "{}",
        st.stdout
    );
    assert!(!db.exists(), "status must never create DB");

    // Missing DB: sweep from an agent session also exits 0 without creating DB.
    let sw = run_brot(
        &db,
        &cfg,
        &dir,
        &["sweep", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "sess-missing")],
    );
    assert_eq!(sw.code, Some(0), "{}", sw.stderr);
    assert_eq!(sw.json()["registered"], false);
    assert_eq!(sw.json()["summary"]["evaluated"], 0);
    assert!(!db.exists(), "sweep on missing DB must never create DB");

    // Seed DB then rewind user_version to 13 (behind schema v14).
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    let seed = run_brot(&db, &cfg, &dir, &["object", "list", "--all"], &[]);
    assert_eq!(seed.code, Some(0), "{}", seed.stderr);
    Connection::open(&db)
        .unwrap()
        .execute_batch("PRAGMA user_version = 13;")
        .unwrap();

    for cmd in [&["status"][..], &["sweep"][..]] {
        let out = run_brot(
            &db,
            &cfg,
            &dir,
            cmd,
            &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
        );
        assert_eq!(out.code, Some(5), "{cmd:?}: {}", out.stderr);
        assert!(out.stderr.contains("DB BEHIND"), "{cmd:?}: {}", out.stderr);
        assert!(
            out.stderr.contains("brot doctor --fix"),
            "{cmd:?}: {}",
            out.stderr
        );
    }
    let uv: i64 = Connection::open(&db)
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(
        uv, 13,
        "status and sweep must never silently migrate behind DB"
    );
}

#[test]
fn p36_ts03_scope_auth_unattributed_agent_session_flag_and_formats() {
    let fx = GhRemoteFixture::new("p36-ts03");
    let dir = support::temp_dir("p36-ts03-state");
    let db = dir.join("state/brot.db");
    let cfg = dir.join("config");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();

    let f = fx.repo.path.join("note.txt");
    std::fs::write(&f, "hi\n").unwrap();
    let reg = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["object", "register", f.to_str().unwrap(), "--type", "file"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-a")],
    );
    assert_eq!(reg.code, Some(0), "{}", reg.stderr);

    // Unattributed: status succeeds (view-only, exit 0); sweep refuses BROT402 (exit 4).
    let st = run_brot(&db, &cfg, &fx.repo.path, &["status"], &[]);
    assert_eq!(st.code, Some(0), "{}", st.stderr);
    assert!(st.stdout.contains("[view-only]"), "{}", st.stdout);

    let sw = run_brot(&db, &cfg, &fx.repo.path, &["sweep"], &[]);
    assert_eq!(sw.code, Some(4), "{}", sw.stderr);
    assert!(sw.stderr.contains("BROT402"), "{}", sw.stderr);

    // Agent passing CLI `--session ses_1`: status is view-only (exit 0); sweep refuses BROT402 (exit 4).
    let st_ses = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--session", "ses_1", "--details"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-b")],
    );
    assert_eq!(st_ses.code, Some(0), "{}", st_ses.stderr);
    assert!(st_ses.stdout.contains("[view-only]"), "{}", st_ses.stdout);
    assert!(st_ses.stdout.contains("K401"), "{}", st_ses.stdout);

    let sw_ses = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["sweep", "--session", "ses_1"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-b")],
    );
    assert_eq!(sw_ses.code, Some(4), "{}", sw_ses.stderr);
    assert!(sw_ses.stderr.contains("BROT402"), "{}", sw_ses.stderr);

    // Missing explicit scope returns exit 3 (BROT301).
    let bad_repo = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--repo", "/no/such/repo"],
        &[],
    );
    assert_eq!(bad_repo.code, Some(3), "{}", bad_repo.stderr);
    let bad_ses = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--session", "ses_999"],
        &[],
    );
    assert_eq!(bad_ses.code, Some(3), "{}", bad_ses.stderr);
    let bad_exp = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--explain", "obj_999"],
        &[],
    );
    assert_eq!(bad_exp.code, Some(3), "{}", bad_exp.stderr);

    // Output formats: BROT_OUTPUT=json, -o jsonl, -o name.
    let env_json = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-a"),
            ("BROT_OUTPUT", "json"),
        ],
    );
    assert_eq!(env_json.code, Some(0), "{}", env_json.stderr);
    assert_eq!(env_json.json()["command"], "status");

    let jsonl = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "-o", "jsonl"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-a")],
    );
    assert_eq!(jsonl.code, Some(0), "{}", jsonl.stderr);
    let line: Value = serde_json::from_str(jsonl.stdout.trim()).unwrap();
    assert_eq!(line["id"], "obj_1");

    let name = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "-o", "name"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-a")],
    );
    assert_eq!(name.code, Some(0), "{}", name.stderr);
    assert_eq!(name.stdout.trim(), "obj_1");
}

#[test]
fn p36_ts04_pushed_not_done_hook_git_auto_eligibility_and_auto_reconcile() {
    let fx = GhRemoteFixture::new("p36-ts04");
    let dir = support::temp_dir("p36-ts04-state");
    let db = dir.join("state/brot.db");
    let cfg = dir.join("config");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();

    // Seed session via hook session-start so hook captures attach cleanly.
    run_hook(
        &db,
        &cfg,
        &fx.repo.path,
        "claude-code",
        "session-start",
        &json!({
            "session_id": "agent-1",
            "cwd": fx.repo.path,
            "source": "startup"
        }),
    );

    // 1. Pushed branch with OPEN PR -> Not finished (K201), never swept!
    let open_sha = fx.push_branch("feat/open-pr", "open.txt", "wip\n");
    let reg_open = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            "feat/open-pr",
            "--type",
            "branch",
            "--repo",
            fx.repo_s(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(reg_open.code, Some(0), "{}", reg_open.stderr);
    let open_id = reg_open.json()["object"]["id"].as_str().unwrap().to_owned();

    let open_pr_json = json!([{
        "number": 10,
        "url": "https://github.com/o/r/pull/10",
        "state": "OPEN",
        "headRefOid": open_sha,
        "mergedAt": null,
        "isCrossRepository": false,
        "headRepositoryOwner": {"login": "o"}
    }])
    .to_string();
    let st_open = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--explain", &open_id, "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-1"),
            ("STUB_GH_PR_LIST", &open_pr_json),
        ],
    );
    assert_eq!(st_open.code, Some(0), "{}", st_open.stderr);
    let open_item = &st_open.json()["items"][0];
    assert_eq!(open_item["bucket"], "not-finished");
    assert_eq!(open_item["deciding_check"]["code"], "K201");

    // 2. Hook-captured branch (creation-proving C103 `git checkout -b`) + exact merged PR
    //    auto-sweeps WITHOUT manual `validate`, records `auto_validated_proof` in action_log,
    //    and preserves `needs_validation = 1` on `objects`!
    fx.repo.git(&["checkout", "-q", "-b", "feat/hook-merged"]);
    run_hook(
        &db,
        &cfg,
        &fx.repo.path,
        "claude-code",
        "post-tool-use",
        &json!({
            "session_id": "agent-1",
            "cwd": fx.repo.path,
            "tool_name": "Bash",
            "tool_input": { "command": "git checkout -b feat/hook-merged" },
            "tool_response": { "stdout": "" }
        }),
    );
    let merged_sha = fx.repo.commit("done.txt", "done\n", "hook feature work");
    fx.repo.git(&["switch", "-q", "main"]);

    // 3. Hook-captured file under /tmp stays strictly gated (no /tmp exemption!).
    let tmp_dir = std::env::temp_dir().join(format!("brot-p36-ts04-{}", std::process::id()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let tmp_file = tmp_dir.join("tmp-hook.txt");
    std::fs::write(&tmp_file, "keep\n").unwrap();
    run_hook(
        &db,
        &cfg,
        &fx.repo.path,
        "claude-code",
        "post-tool-use",
        &json!({
            "session_id": "agent-1",
            "cwd": fx.repo.path,
            "tool_name": "Write",
            "tool_input": { "file_path": tmp_file },
            "tool_response": { "type": "create" }
        }),
    );

    // 4. Hook-captured PR that is already MERGED auto-reconciles (zero deletion).
    run_hook(
        &db,
        &cfg,
        &fx.repo.path,
        "claude-code",
        "post-tool-use",
        &json!({
            "session_id": "agent-1",
            "cwd": fx.repo.path,
            "tool_name": "Bash",
            "tool_input": { "command": "gh pr create --title test" },
            "tool_response": { "stdout": "https://github.com/o/r/pull/42\n" }
        }),
    );

    let merged_pr_json = json!([{
        "number": 42,
        "url": "https://github.com/o/r/pull/42",
        "state": "MERGED",
        "headRefOid": merged_sha,
        "mergedAt": "2026-12-19T10:00:00Z",
        "isCrossRepository": false,
        "headRepositoryOwner": {"login": "o"}
    }])
    .to_string();

    // Run `brot sweep --json` as agent-1 (auto policy):
    // - feat/open-pr: skipped (not-finished, because merged_pr_json is for feat/hook-merged; open-pr has different SHA -> unmerged/not-finished!)
    // - feat/hook-merged: SWEPT automatically with backup-ref!
    // - tmp-hook.txt: SKIPPED (needs-review)!
    // - PR #42: RECONCILED (zero deletion)!
    let sw = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["sweep", "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-1"),
            ("STUB_GH_PR_LIST", &merged_pr_json),
            ("STUB_GH_STATE", "MERGED"),
        ],
    );
    assert_eq!(
        sw.code,
        Some(0),
        "stdout={} stderr={}",
        sw.stdout,
        sw.stderr
    );
    let sw_doc = sw.json();
    let items = sw_doc["items"].as_array().unwrap();

    let hook_br = items
        .iter()
        .find(|i| i["locator"].as_str().unwrap().contains("feat/hook-merged"))
        .expect("hook branch present");
    assert_eq!(hook_br["verdict"], "swept", "{hook_br}");
    assert_eq!(hook_br["mode"], "backup-ref", "{hook_br}");

    let pr_item = items
        .iter()
        .find(|i| i["type"] == "pr")
        .expect("pr item present");
    assert_eq!(pr_item["verdict"], "reconciled", "{pr_item}");

    let file_item = items
        .iter()
        .find(|i| i["type"] == "file")
        .expect("hook file present");
    assert_eq!(file_item["bucket"], "needs-review", "{file_item}");
    assert_eq!(file_item["verdict"], "skipped", "{file_item}");
    assert!(tmp_file.exists(), "hook file must never be auto-deleted");
    let _ = std::fs::remove_dir_all(&tmp_dir);

    // Verify DB invariants on hook branch: needs_validation stays 1 AND action_log has auto_validated_proof!
    let hook_br_num: i64 = hook_br["id"]
        .as_str()
        .unwrap()
        .strip_prefix("obj_")
        .unwrap()
        .parse()
        .unwrap();
    let conn = Connection::open(&db).unwrap();
    let (status, needs_val): (String, i64) = conn
        .query_row(
            "SELECT status, needs_validation FROM objects WHERE id = ?1",
            [hook_br_num],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(status, "cleaned");
    assert_eq!(
        needs_val, 1,
        "Q1 invariant: needs_validation must NOT be flipped to 0 on auto-eligible clean"
    );
    let detail: String = conn
        .query_row(
            "SELECT detail FROM action_log WHERE object_id = ?1 AND action = 'clean' ORDER BY id DESC LIMIT 1",
            [hook_br_num],
            |r| r.get(0),
        )
        .unwrap();
    let detail_json: Value = serde_json::from_str(&detail).unwrap();
    assert_eq!(
        detail_json["auto_validated_proof"]["proof_kind"],
        "merged-pr-exact-sha"
    );
    assert_eq!(
        detail_json["auto_validated_proof"]["pr_url"],
        "https://github.com/o/r/pull/42"
    );
    assert_eq!(detail_json["auto_validated_proof"]["tip_sha"], merged_sha);
}

#[test]
fn p36_ts05_b1_ignored_files_caller_cwd_and_worktree_then_branch_live_reeval() {
    let dir = support::temp_dir("p36-ts05");
    let repo_dir = dir.join("repo");
    git(&dir, &["init", "-q", "-b", "main", "repo"]);
    let repo = Repo::at(&dir, &repo_dir);
    repo.git(&["config", "user.email", "test@example.invalid"]);
    repo.git(&["config", "user.name", "Test"]);
    std::fs::write(
        repo_dir.join(".gitignore"),
        "target/\n.DS_Store\n.env\n*.sqlite3\nscratch.log\n",
    )
    .unwrap();
    repo.commit(
        ".gitignore",
        "target/\n.DS_Store\n.env\n*.sqlite3\nscratch.log\n",
        "init",
    );

    let db = dir.join("state/brot.db");
    let cfg = dir.join("config");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();

    // Create a worktree + branch, commit on branch, and locally merge into main so tip != creation_sha!
    let wt = dir.join("wt-feat");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/local",
        wt.to_str().unwrap(),
    ]);
    let wt_repo = Repo::at(&dir, &wt);
    let reg_wt = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &[
            "object",
            "register",
            wt.to_str().unwrap(),
            "--type",
            "worktree",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(reg_wt.code, Some(0), "{}", reg_wt.stderr);
    let wt_id = reg_wt.json()["object"]["id"].as_str().unwrap().to_owned();

    let reg_br = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &[
            "object",
            "register",
            "feat/local",
            "--type",
            "branch",
            "--repo",
            repo_dir.to_str().unwrap(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(reg_br.code, Some(0), "{}", reg_br.stderr);
    let br_id = reg_br.json()["object"]["id"].as_str().unwrap().to_owned();

    wt_repo.commit("work.txt", "done\n", "local work");
    repo.git(&["merge", "-q", "--ff-only", "feat/local"]);

    // 1. Caller cwd inside worktree blocks with K305 (and object clean refuses BROT505!).
    let st_cwd = run_brot(
        &db,
        &cfg,
        &wt,
        &["status", "--explain", &wt_id, "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(st_cwd.code, Some(0), "{}", st_cwd.stderr);
    assert_eq!(st_cwd.json()["items"][0]["bucket"], "data-at-risk");
    assert_eq!(st_cwd.json()["items"][0]["deciding_check"]["code"], "K305");

    let clean_cwd = run_brot(
        &db,
        &cfg,
        &wt,
        &["object", "clean", &wt_id, "--dry-run"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(clean_cwd.code, Some(5), "{}", clean_cwd.stderr);
    assert!(clean_cwd.stderr.contains("BROT505"), "{}", clean_cwd.stderr);

    // 2. B1: `.env` in worktree blocks into Data at risk (`K301`); dependent branch reports `blocked by obj_1`!
    std::fs::write(wt.join(".env"), "SECRET=1\n").unwrap();
    let sw_env = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &["sweep", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(sw_env.code, Some(0), "{}", sw_env.stderr);
    let items = sw_env.json()["items"].as_array().unwrap().clone();
    let wt_item = items.iter().find(|i| i["id"] == wt_id).unwrap();
    let br_item = items.iter().find(|i| i["id"] == br_id).unwrap();
    assert_eq!(wt_item["bucket"], "data-at-risk", "{wt_item}");
    assert_eq!(wt_item["deciding_check"]["code"], "K301", "{wt_item}");
    assert_eq!(br_item["verdict"], "skipped", "{br_item}");
    assert_eq!(
        br_item["outcome_note"],
        format!("blocked by {wt_id}"),
        "{br_item}"
    );
    assert!(wt.join(".env").exists(), ".env must never be deleted");

    // 3. Remove `.env`, add allow-listed build cache `target/debug/app` + `.DS_Store`:
    //    now B1 passes AND sweep removes `wt_id` FIRST, then LIVE re-evaluates and cleans `br_id`!
    std::fs::remove_file(wt.join(".env")).unwrap();
    std::fs::create_dir_all(wt.join("target/debug")).unwrap();
    std::fs::write(wt.join("target/debug/app"), "bin").unwrap();
    std::fs::write(wt.join(".DS_Store"), "mac").unwrap();

    let sw_ok = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &["sweep", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(
        sw_ok.code,
        Some(0),
        "stdout={} stderr={}",
        sw_ok.stdout,
        sw_ok.stderr
    );
    let ok_items = sw_ok.json()["items"].as_array().unwrap().clone();
    let wt_after = ok_items.iter().find(|i| i["id"] == wt_id).unwrap();
    let br_after = ok_items.iter().find(|i| i["id"] == br_id).unwrap();
    assert_eq!(wt_after["verdict"], "swept", "{wt_after}");
    assert_eq!(br_after["verdict"], "swept", "{br_after}");
    assert!(!wt.exists(), "worktree removed");
    assert!(
        repo.git(&["branch", "--list", "feat/local"])
            .trim()
            .is_empty(),
        "local branch removed after live re-evaluation"
    );
}

#[test]
fn p36_ts06_rung4_remote_branch_hardenings_offline_rate_limit_and_fetch() {
    let fx = GhRemoteFixture::new("p36-ts06");
    let dir = support::temp_dir("p36-ts06-state");
    let db = dir.join("state/brot.db");
    let cfg = dir.join("config");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();

    let tip = fx.push_branch("feat/remote-clean", "r.txt", "remote\n");
    let reg = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            "feat/remote-clean",
            "--type",
            "branch",
            "--repo",
            fx.repo_s(),
            "--remote",
            "origin",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(reg.code, Some(0), "{}", reg.stderr);
    let rb_id = reg.json()["object"]["id"].as_str().unwrap().to_owned();

    let single_merged = json!([{
        "number": 55,
        "url": "https://github.com/o/r/pull/55",
        "state": "MERGED",
        "headRefOid": tip,
        "mergedAt": "2026-12-19T12:00:00Z",
        "isCrossRepository": false,
        "headRepositoryOwner": {"login": "o"}
    }])
    .to_string();

    // 1. Stacked open PR blocks (`K204`).
    let stacked = json!([{
        "number": 56,
        "url": "https://github.com/o/r/pull/56",
        "state": "OPEN",
        "headRefOid": "b".repeat(40),
        "mergedAt": null
    }])
    .to_string();
    let st_stacked = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-1"),
            ("STUB_GH_PR_LIST", &single_merged),
            ("STUB_GH_PR_LIST_BASE", &stacked),
        ],
    );
    assert_eq!(st_stacked.code, Some(0), "{}", st_stacked.stderr);
    assert_eq!(
        st_stacked.json()["items"][0]["deciding_check"]["code"],
        "K204"
    );

    // 2. >1 merged PR for the same branch name blocks (`K205`).
    let two_merged = json!([
        {
            "number": 55,
            "url": "https://github.com/o/r/pull/55",
            "state": "MERGED",
            "headRefOid": tip,
            "mergedAt": "2026-12-19T12:00:00Z",
            "isCrossRepository": false,
            "headRepositoryOwner": {"login": "o"}
        },
        {
            "number": 12,
            "url": "https://github.com/o/r/pull/12",
            "state": "MERGED",
            "headRefOid": "c".repeat(40),
            "mergedAt": "2026-11-01T12:00:00Z",
            "isCrossRepository": false,
            "headRepositoryOwner": {"login": "o"}
        }
    ])
    .to_string();
    let st_reused = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-1"),
            ("STUB_GH_PR_LIST", &two_merged),
        ],
    );
    assert_eq!(
        st_reused.json()["items"][0]["deciding_check"]["code"],
        "K205"
    );

    // 3. GitHub branch protection and rulesets block (`K206`), and API failure fails closed (`unknown`).
    let st_prot = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-1"),
            ("STUB_GH_PR_LIST", &single_merged),
            ("STUB_GH_BRANCH_PROTECTION", "{\"protected\":true}"),
        ],
    );
    let prot_item = &st_prot.json()["items"][0];
    assert_eq!(prot_item["bucket"], "blocked", "{prot_item}");
    assert_eq!(prot_item["deciding_check"]["code"], "K206", "{prot_item}");
    assert_eq!(prot_item["deciding_check"]["state"], "block", "{prot_item}");
    assert!(
        prot_item["deciding_check"]["detail"]
            .as_str()
            .is_some_and(|d| d.contains("protection")),
        "expected branch-protection block detail, not parse failure: {prot_item}"
    );

    let st_rules = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-1"),
            ("STUB_GH_PR_LIST", &single_merged),
            ("STUB_GH_BRANCH_RULES", "[{\"type\":\"deletion\"}]"),
        ],
    );
    let rules_item = &st_rules.json()["items"][0];
    assert_eq!(rules_item["bucket"], "blocked", "{rules_item}");
    assert_eq!(rules_item["deciding_check"]["code"], "K206", "{rules_item}");
    assert_eq!(
        rules_item["deciding_check"]["state"], "block",
        "{rules_item}"
    );

    let st_api_err = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-1"),
            ("STUB_GH_PR_LIST", &single_merged),
            ("STUB_GH_API_EXIT", "1"),
            ("STUB_GH_API_STDERR", "HTTP 403 forbidden"),
        ],
    );
    assert_eq!(st_api_err.json()["items"][0]["bucket"], "unknown");

    // 4. `--local-only` skips live remote deletion (`K405`).
    let st_local = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--local-only", "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-1"),
            ("STUB_GH_PR_LIST", &single_merged),
        ],
    );
    assert_eq!(st_local.json()["items"][0]["bucket"], "blocked");
    assert_eq!(
        st_local.json()["items"][0]["deciding_check"]["code"],
        "K405"
    );

    // 5. `--offline` makes ZERO gh calls and marks unknown.
    let gh_log = dir.join("offline-gh.log");
    let st_off = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--offline", "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-1"),
            ("STUB_GH_LOG", gh_log.to_str().unwrap()),
        ],
    );
    assert_eq!(st_off.json()["items"][0]["bucket"], "unknown");
    assert!(!gh_log.exists(), "--offline must make zero gh calls");

    // 6. Rate-limit circuit breaker marks `rate_limited: true` and `unknown`.
    let st_rl = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-1"),
            ("STUB_GH_EXIT", "1"),
            ("STUB_GH_STDERR", "API rate limit exceeded for user"),
        ],
    );
    assert_eq!(st_rl.json()["rate_limited"], true);
    assert_eq!(st_rl.json()["items"][0]["bucket"], "unknown");

    // 7. Full Rung 4 live remote-branch sweep with `--fetch`:
    //    even if user configures `delete.mode-by-type.remote-branch = "hard"`, sweep
    //    MUST force `backup-ref`, delete remote branch with lease, print PR URL + restore cmd,
    //    and never fast-forward local `main`!
    let brot_cfg_dir = cfg.join("brot");
    std::fs::create_dir_all(&brot_cfg_dir).unwrap();
    std::fs::write(
        brot_cfg_dir.join("brot_config.toml"),
        "[delete.mode-by-type]\nremote-branch = \"hard\"\n",
    )
    .unwrap();
    let main_before = fx.repo.git(&["rev-parse", "refs/heads/main"]);

    let sw = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["sweep", "--fetch"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-1"),
            ("STUB_GH_PR_LIST", &single_merged),
        ],
    );
    assert_eq!(
        sw.code,
        Some(0),
        "stdout={} stderr={}",
        sw.stdout,
        sw.stderr
    );
    assert!(
        sw.stdout.contains(&format!("brot object restore {rb_id}")),
        "must print restore command:\n{}",
        sw.stdout
    );
    assert!(
        sw.stdout.contains("https://github.com/o/r/pull/55"),
        "must print merged PR URL alongside restore command:\n{}",
        sw.stdout
    );
    assert_eq!(
        fx.repo.git(&["rev-parse", "refs/heads/main"]),
        main_before,
        "--fetch must never fast-forward local main"
    );
    let bare_refs = git(&fx.bare, &["for-each-ref", "--format=%(refname)"]);
    assert!(
        !bare_refs.contains("refs/heads/feat/remote-clean"),
        "remote branch deleted on bare origin: {bare_refs}"
    );
    let local_refs = fx.repo.git(&["for-each-ref", "--format=%(refname)"]);
    assert!(
        local_refs.contains("refs/brot/backup/"),
        "Rung 4 sweep forced backup-ref even when config said hard: {local_refs}"
    );
}

#[test]
fn p36_ts07_policy_confirm_batch_and_confirm_each_and_cloud_skip() {
    let dir = support::temp_dir("p36-ts07");
    let db = dir.join("state/brot.db");
    let cfg = dir.join("config");
    let brot_cfg_dir = cfg.join("brot");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&brot_cfg_dir).unwrap();

    // Register a validated local file + a cloud object with a check command that writes a marker if run.
    let f = dir.join("cleanme.txt");
    std::fs::write(&f, "ok\n").unwrap();
    let reg_f = run_brot(
        &db,
        &cfg,
        &dir,
        &["object", "register", f.to_str().unwrap(), "--type", "file"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(reg_f.code, Some(0), "{}", reg_f.stderr);

    let marker = dir.join("cloud-check-ran");
    let check_script = dir.join("check-cloud.sh");
    std::fs::write(
        &check_script,
        format!("#!/bin/sh\ntouch '{}'\nexit 0\n", marker.display()),
    )
    .unwrap();
    std::fs::set_permissions(&check_script, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Register cloud object (agents cannot set --check-command per FR-CLOUD-7a,
    // so register it and attach the human-configured check command directly in SQLite).
    let reg_c = run_brot(
        &db,
        &cfg,
        &dir,
        &[
            "object",
            "register",
            "gcp/proj/us/run.service/svc1",
            "--type",
            "cloud",
            "--delete-command",
            "[\"echo\",\"delete\"]",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(reg_c.code, Some(0), "{}", reg_c.stderr);
    let check_cmd_json = json!([check_script.to_str().unwrap()]).to_string();
    Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE objects SET check_command = ?1 WHERE type = 'cloud'",
            [check_cmd_json],
        )
        .unwrap();

    // `brot status` skips cloud `--check-command` and NEVER executes it!
    let st = run_brot(
        &db,
        &cfg,
        &dir,
        &["status", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(st.code, Some(0), "{}", st.stderr);
    assert!(
        !marker.exists(),
        "brot status must NEVER run cloud --check-command"
    );
    let cloud_item = st
        .json()
        .get("items")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["type"] == "cloud")
        .unwrap()
        .clone();
    assert_eq!(cloud_item["deciding_check"]["state"], "skip");
    assert!(
        cloud_item["deciding_check"]["detail"]
            .as_str()
            .unwrap()
            .contains("skip: external check command"),
        "{cloud_item}"
    );

    // Policy `confirm-batch`: non-TTY agent refuses BROT205 (exit 2) with preview + `--on-behalf-of user --yes` hint.
    std::fs::write(
        brot_cfg_dir.join("brot_config.toml"),
        "[clean]\npolicy = \"confirm-batch\"\n",
    )
    .unwrap();
    let sw_refused = run_brot(
        &db,
        &cfg,
        &dir,
        &["sweep"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(
        sw_refused.code,
        Some(2),
        "stdout={} stderr={}",
        sw_refused.stdout,
        sw_refused.stderr
    );
    assert!(
        sw_refused.stdout.contains("Ready to sweep"),
        "{}",
        sw_refused.stdout
    );
    assert!(
        sw_refused.stderr.contains("--expect-plan"),
        "{}",
        sw_refused.stderr
    );
    assert!(
        f.exists(),
        "file must not be cleaned when confirm-batch refuses"
    );

    // Q3.B: `--on-behalf-of user --yes` WITHOUT `--expect-plan` is also refused BROT205!
    let sw_obo_only = run_brot(
        &db,
        &cfg,
        &dir,
        &["sweep", "--on-behalf-of", "user", "--yes"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(sw_obo_only.code, Some(2), "{}", sw_obo_only.stderr);
    assert!(f.exists());

    // Policy `confirm-each`: non-TTY agent refuses BROT205 without `--expect-plan` even with `--on-behalf-of user --yes`.
    std::fs::write(
        brot_cfg_dir.join("brot_config.toml"),
        "[clean]\npolicy = \"confirm-each\"\n",
    )
    .unwrap();
    let sw_each = run_brot(
        &db,
        &cfg,
        &dir,
        &["sweep", "--on-behalf-of", "user", "--yes"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(sw_each.code, Some(2), "{}", sw_each.stderr);
    assert!(f.exists());

    // Back to `confirm-batch` + `--dry-run` -> `--expect-plan <fp> --on-behalf-of user --yes`: succeeds and quarantines `cleanme.txt`!
    std::fs::write(
        brot_cfg_dir.join("brot_config.toml"),
        "[clean]\npolicy = \"confirm-batch\"\n",
    )
    .unwrap();
    let sw_dry = run_brot(
        &db,
        &cfg,
        &dir,
        &["sweep", "--dry-run", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(sw_dry.code, Some(0), "{}", sw_dry.stderr);
    let sw_fp = sw_dry.json()["plan_fingerprint"]
        .as_str()
        .unwrap()
        .to_owned();
    let sw_ok = run_brot(
        &db,
        &cfg,
        &dir,
        &[
            "sweep",
            "--on-behalf-of",
            "user",
            "--expect-plan",
            &sw_fp,
            "--yes",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(
        sw_ok.code,
        Some(0),
        "stdout={} stderr={}",
        sw_ok.stdout,
        sw_ok.stderr
    );
    assert_eq!(sw_ok.json()["summary"]["swept"], 1);
    assert!(!f.exists(), "file quarantined on confirmed sweep");
}

#[test]
fn p36_ts08_agent_ownership_subagents_inferred_links_fork_hints_and_local_merges() {
    let fx = GhRemoteFixture::new("p36-ts08");
    let dir = support::temp_dir("p36-ts08-state");
    let db = dir.join("state/brot.db");
    let cfg = dir.join("config");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();

    // Initialize the DB before running hooks (hooks stay silent when no DB exists yet).
    let init = run_brot(&db, &cfg, &fx.repo.path, &["db", "init"], &[]);
    assert_eq!(init.code, Some(0), "{}", init.stderr);

    // 1. Seed parent session (`ses_1`), a live subagent (`ses_2`), an ended subagent (`ses_3`),
    //    an inferred-only `/clear` predecessor (`ses_4`), a `forked_from` parent (`ses_5`),
    //    and an unrelated ended session (`ses_6`) in the same repo (unowned footer).
    run_hook(
        &db,
        &cfg,
        &fx.repo.path,
        "claude-code",
        "session-start",
        &json!({ "session_id": "parent-sess", "cwd": fx.repo.path, "source": "startup" }),
    );
    run_hook(
        &db,
        &cfg,
        &fx.repo.path,
        "claude-code",
        "subagent-start",
        &json!({ "session_id": "parent-sess", "agent_id": "sub-live", "cwd": fx.repo.path }),
    );
    run_hook(
        &db,
        &cfg,
        &fx.repo.path,
        "claude-code",
        "subagent-start",
        &json!({ "session_id": "parent-sess", "agent_id": "sub-ended", "cwd": fx.repo.path }),
    );
    run_hook(
        &db,
        &cfg,
        &fx.repo.path,
        "claude-code",
        "subagent-stop",
        &json!({ "session_id": "parent-sess", "agent_id": "sub-ended", "cwd": fx.repo.path }),
    );

    // Register one file owned by the live subagent, one by the ended subagent, one by an
    // inferred-only predecessor, one by a forked parent, and one by an unrelated ended session.
    let f_live = fx.repo.path.join("live-sub.txt");
    let f_ended = fx.repo.path.join("ended-sub.txt");
    let f_inferred = fx.repo.path.join("inferred-prev.txt");
    let f_fork = fx.repo.path.join("fork-parent.txt");
    let f_unowned = fx.repo.path.join("same-repo-unowned.txt");
    for f in [&f_live, &f_ended, &f_inferred, &f_fork, &f_unowned] {
        std::fs::write(f, "data\n").unwrap();
    }

    // Register files under the respective sessions using SQLite session wiring for deterministic IDs.
    let reg_parent = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            f_live.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "parent-sess")],
    );
    assert_eq!(reg_parent.code, Some(0), "{}", reg_parent.stderr);
    let live_id = reg_parent.json()["object"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let reg_ended = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            f_ended.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "parent-sess")],
    );
    assert_eq!(reg_ended.code, Some(0), "{}", reg_ended.stderr);
    let ended_id = reg_ended.json()["object"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Register inferred predecessor session + object.
    run_hook(
        &db,
        &cfg,
        &fx.repo.path,
        "claude-code",
        "session-start",
        &json!({ "session_id": "prev-cleared", "cwd": fx.repo.path, "source": "startup" }),
    );
    let reg_inf = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            f_inferred.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "prev-cleared")],
    );
    assert_eq!(reg_inf.code, Some(0), "{}", reg_inf.stderr);
    let inf_id = reg_inf.json()["object"]["id"].as_str().unwrap().to_owned();
    run_hook(
        &db,
        &cfg,
        &fx.repo.path,
        "claude-code",
        "session-end",
        &json!({ "session_id": "prev-cleared", "cwd": fx.repo.path, "reason": "clear" }),
    );

    // Fork parent session + object.
    run_hook(
        &db,
        &cfg,
        &fx.repo.path,
        "claude-code",
        "session-start",
        &json!({ "session_id": "fork-origin", "cwd": fx.repo.path, "source": "startup" }),
    );
    let reg_fork = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            f_fork.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "fork-origin")],
    );
    assert_eq!(reg_fork.code, Some(0), "{}", reg_fork.stderr);
    run_hook(
        &db,
        &cfg,
        &fx.repo.path,
        "claude-code",
        "session-end",
        &json!({ "session_id": "fork-origin", "cwd": fx.repo.path, "reason": "logout" }),
    );

    // Unrelated ended session in the same repo (surfaces in 1-line unowned footer).
    run_hook(
        &db,
        &cfg,
        &fx.repo.path,
        "claude-code",
        "session-start",
        &json!({ "session_id": "other-ended", "cwd": fx.repo.path, "source": "startup" }),
    );
    let reg_unowned = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            f_unowned.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "other-ended")],
    );
    assert_eq!(reg_unowned.code, Some(0), "{}", reg_unowned.stderr);
    run_hook(
        &db,
        &cfg,
        &fx.repo.path,
        "claude-code",
        "session-end",
        &json!({ "session_id": "other-ended", "cwd": fx.repo.path, "reason": "logout" }),
    );

    // Wire ownership in SQLite:
    // - live_id owned solely by live subagent (`sub-live`)
    // - ended_id owned solely by ended subagent (`sub-ended`)
    // - parent-sess has `continues` (`inferred`) link to `prev-cleared`
    // - parent-sess has `forked_from` (`explicit`) link to `fork-origin`
    {
        let conn = Connection::open(&db).unwrap();
        let sid = |hid: &str| -> i64 {
            conn.query_row(
                "SELECT id FROM sessions WHERE harness_session_id = ?1",
                [hid],
                |r| r.get(0),
            )
            .unwrap_or_else(|e| panic!("missing session '{hid}': {e}"))
        };
        let parent_sid = sid("parent-sess");
        let sub_live_sid = sid("sub-live");
        let sub_ended_sid = sid("sub-ended");
        let prev_sid = sid("prev-cleared");
        let fork_sid = sid("fork-origin");

        let obj_num = |id: &str| -> i64 { id.strip_prefix("obj_").unwrap().parse().unwrap() };
        conn.execute(
            "UPDATE registrations SET session_id = ?1 WHERE object_id = ?2",
            rusqlite::params![sub_live_sid, obj_num(&live_id)],
        )
        .unwrap();
        conn.execute(
            "UPDATE registrations SET session_id = ?1 WHERE object_id = ?2",
            rusqlite::params![sub_ended_sid, obj_num(&ended_id)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_links (src, dst, kind, link_source, rule, created_at) \
             VALUES (?1, ?2, 'continues', 'inferred', 'same-cwd-clear', '2026-12-19T10:00:00Z')",
            rusqlite::params![parent_sid, prev_sid],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_links (src, dst, kind, link_source, rule, created_at) \
             VALUES (?1, ?2, 'forked_from', 'human', 'explicit', '2026-12-19T10:00:00Z')",
            rusqlite::params![parent_sid, fork_sid],
        )
        .unwrap();
    }

    // Incidental action `brot object note` MUST NOT silently upgrade `inferred`-only link (Q3)!
    let note = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["object", "note", &inf_id, "--text", "just inspecting"],
        &[("CLAUDE_CODE_SESSION_ID", "parent-sess")],
    );
    assert_eq!(note.code, Some(0), "{}", note.stderr);

    // Inspect agent status: must show fork hint AND same-repo unowned footer!
    let st_tbl = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status"],
        &[("CLAUDE_CODE_SESSION_ID", "parent-sess")],
    );
    assert_eq!(st_tbl.code, Some(0), "{}", st_tbl.stderr);
    assert!(
        st_tbl.stdout.contains("Same repo (unowned/orphaned):"),
        "expected 1-line same-repo unowned footer:\n{}",
        st_tbl.stdout
    );
    assert!(
        st_tbl.stdout.contains("Hint:"),
        "expected fork-parent hint:\n{}",
        st_tbl.stdout
    );

    // Agent sweep:
    // - ended_id (ended subagent): SWEPT!
    // - live_id (live subagent): BLOCKED on K401, untouched!
    // - inf_id (inferred-only link, even after `object note`): BLOCKED on K401, untouched!
    // - fork-parent & same-repo unowned: NOT swept, untouched!
    let sw = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["sweep", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "parent-sess")],
    );
    assert_eq!(sw.code, Some(0), "{}", sw.stderr);
    let doc = sw.json();
    let find_item = |id: &str| {
        doc["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("missing {id} in {doc}"))
    };
    assert_eq!(find_item(&ended_id)["verdict"], "swept");
    assert!(!f_ended.exists(), "ended subagent object should be swept");

    let live_item = find_item(&live_id);
    assert_eq!(live_item["verdict"], "skipped");
    assert_eq!(live_item["deciding_check"]["code"], "K401");
    assert!(f_live.exists(), "live subagent object must NEVER be swept");

    let inf_item = find_item(&inf_id);
    assert_eq!(inf_item["verdict"], "skipped");
    assert_eq!(inf_item["deciding_check"]["code"], "K401");
    assert!(
        f_inferred.exists(),
        "inferred-only /clear object must stay protected even after object note"
    );
    assert!(
        f_fork.exists(),
        "forked_from parent object must NEVER be swept"
    );
    assert!(
        f_unowned.exists(),
        "same-repo unowned object must NEVER be swept by agent"
    );

    // Local-only merge rule (Q2):
    // A pure local repo (no GitHub remote): tip != creation_sha AND is_ancestor(tip, main) -> READY!
    // A GitHub-remote repo with --offline: fails closed to `unknown` (K201)!
    let local_root = support::temp_dir("p36-ts08-local");
    let local_dir = local_root.join("repo");
    git(&local_root, &["init", "-q", "-b", "main", "repo"]);
    let local_repo = Repo::at(&local_root, &local_dir);
    local_repo.git(&["config", "user.email", "test@example.invalid"]);
    local_repo.git(&["config", "user.name", "Test"]);
    local_repo.commit("init.txt", "init\n", "init");
    local_repo.git(&["switch", "-q", "-c", "feat/local-merged"]);
    let reg_local_br = run_brot(
        &db,
        &cfg,
        &local_repo.path,
        &[
            "object",
            "register",
            "feat/local-merged",
            "--type",
            "branch",
            "--repo",
            local_repo.path.to_str().unwrap(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "parent-sess")],
    );
    assert_eq!(reg_local_br.code, Some(0), "{}", reg_local_br.stderr);
    let local_br_id = reg_local_br.json()["object"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Advance branch past creation_sha, then merge locally into main.
    local_repo.commit("feature.txt", "local work\n", "feature commit");
    local_repo.git(&["switch", "-q", "main"]);
    local_repo.git(&["merge", "--ff-only", "feat/local-merged"]);

    let st_local = run_brot(
        &db,
        &cfg,
        &local_repo.path,
        &["status", "--explain", &local_br_id, "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "parent-sess")],
    );
    assert_eq!(st_local.code, Some(0), "{}", st_local.stderr);
    assert_eq!(
        st_local.json()["items"][0]["bucket"],
        "ready",
        "local-only merge past creation_sha with no GitHub remote must be ready: {}",
        st_local.stdout
    );

    // Same local merge in the GitHub-remote repo under `--offline`: MUST fail closed to `unknown`!
    fx.repo.git(&["switch", "-q", "-c", "feat/gh-local-merge"]);
    let reg_gh_br = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            "feat/gh-local-merge",
            "--type",
            "branch",
            "--repo",
            fx.repo_s(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "parent-sess")],
    );
    assert_eq!(reg_gh_br.code, Some(0), "{}", reg_gh_br.stderr);
    let gh_br_id = reg_gh_br.json()["object"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    fx.repo.commit("gh-local.txt", "work\n", "gh local work");
    fx.repo.git(&["switch", "-q", "main"]);
    fx.repo.git(&["merge", "--ff-only", "feat/gh-local-merge"]);

    let st_gh_off = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--explain", &gh_br_id, "--offline", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "parent-sess")],
    );
    assert_eq!(st_gh_off.code, Some(0), "{}", st_gh_off.stderr);
    assert_eq!(
        st_gh_off.json()["items"][0]["bucket"],
        "unknown",
        "GitHub remote + --offline local merge must fail closed to unknown: {}",
        st_gh_off.stdout
    );
}

#[test]
fn p36_ts09_rung4_globs_cross_repo_pushurl_opt_out_and_multi_id_validate() {
    let fx = GhRemoteFixture::new("p36-ts09");
    let dir = support::temp_dir("p36-ts09-state");
    let db = dir.join("state/brot.db");
    let cfg = dir.join("config");
    let brot_cfg_dir = cfg.join("brot");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&brot_cfg_dir).unwrap();

    // 1. Protected branch name glob (`release/v1` matches default `release/*` -> K107).
    let rel_sha = fx.push_branch("release/v1", "rel.txt", "rel\n");
    let reg_rel = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            "release/v1",
            "--type",
            "branch",
            "--remote",
            "origin",
            "--repo",
            fx.repo_s(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(reg_rel.code, Some(0), "{}", reg_rel.stderr);
    let rel_id = reg_rel.json()["object"]["id"].as_str().unwrap().to_owned();

    // 2. Cross-repo fork PR (`isCrossRepository: true`) must NOT qualify as same-repo merged PR!
    let fork_sha = fx.push_branch("feat/fork-pr", "fork.txt", "fork\n");
    let reg_fork = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            "feat/fork-pr",
            "--type",
            "branch",
            "--remote",
            "origin",
            "--repo",
            fx.repo_s(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(reg_fork.code, Some(0), "{}", reg_fork.stderr);
    let fork_id = reg_fork.json()["object"]["id"].as_str().unwrap().to_owned();

    let rel_pr = json!([{
        "number": 501,
        "url": "https://github.com/o/r/pull/501",
        "state": "MERGED",
        "headRefOid": rel_sha,
        "mergedAt": "2026-12-19T10:00:00Z",
        "isCrossRepository": false,
        "headRepositoryOwner": {"login": "o"}
    }])
    .to_string();
    let st_rel = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--explain", &rel_id, "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-1"),
            ("STUB_GH_PR_LIST", &rel_pr),
        ],
    );
    assert_eq!(st_rel.code, Some(0), "{}", st_rel.stderr);
    assert_eq!(st_rel.json()["items"][0]["bucket"], "blocked");
    assert_eq!(st_rel.json()["items"][0]["deciding_check"]["code"], "K107");

    let cross_pr = json!([{
        "number": 502,
        "url": "https://github.com/o/r/pull/502",
        "state": "MERGED",
        "headRefOid": fork_sha,
        "mergedAt": "2026-12-19T10:00:00Z",
        "isCrossRepository": true,
        "headRepositoryOwner": {"login": "outsider"}
    }])
    .to_string();
    let st_fork = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--explain", &fork_id, "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-1"),
            ("STUB_GH_PR_LIST", &cross_pr),
        ],
    );
    assert_eq!(st_fork.code, Some(0), "{}", st_fork.stderr);
    assert_eq!(st_fork.json()["items"][0]["bucket"], "not-finished");
    assert_eq!(st_fork.json()["items"][0]["deciding_check"]["code"], "K202");

    // 3. `[sweep] remote-branches = "off"` opt-out blocks live remote branch on K405,
    //    while an already-deleted remote branch STILL auto-reconciles (zero pushes)!
    std::fs::write(
        brot_cfg_dir.join("brot_config.toml"),
        "[sweep]\nremote-branches = \"off\"\n",
    )
    .unwrap();
    let live_sha = fx.push_branch("feat/opt-out", "opt.txt", "opt\n");
    let reg_opt = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            "feat/opt-out",
            "--type",
            "branch",
            "--remote",
            "origin",
            "--repo",
            fx.repo_s(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(reg_opt.code, Some(0), "{}", reg_opt.stderr);
    let opt_id = reg_opt.json()["object"]["id"].as_str().unwrap().to_owned();

    let gone_sha = fx.push_branch("feat/already-gone", "gone.txt", "gone\n");
    let _ = gone_sha;
    let reg_gone = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            "feat/already-gone",
            "--type",
            "branch",
            "--remote",
            "origin",
            "--repo",
            fx.repo_s(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(reg_gone.code, Some(0), "{}", reg_gone.stderr);
    let gone_id = reg_gone.json()["object"]["id"].as_str().unwrap().to_owned();
    // Delete on bare remote externally so `ls-remote` confirms absence.
    git(
        &fx.bare,
        &["update-ref", "-d", "refs/heads/feat/already-gone"],
    );

    let opt_pr = json!([{
        "number": 503,
        "url": "https://github.com/o/r/pull/503",
        "state": "MERGED",
        "headRefOid": live_sha,
        "mergedAt": "2026-12-19T10:00:00Z",
        "isCrossRepository": false,
        "headRepositoryOwner": {"login": "o"}
    }])
    .to_string();
    let sw_opt = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["sweep", "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-1"),
            ("STUB_GH_PR_LIST", &opt_pr),
        ],
    );
    assert_eq!(sw_opt.code, Some(0), "{}", sw_opt.stderr);
    let opt_doc = sw_opt.json();
    let opt_item = opt_doc["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == opt_id)
        .unwrap();
    assert_eq!(opt_item["verdict"], "skipped");
    assert_eq!(opt_item["deciding_check"]["code"], "K405");
    let gone_item = opt_doc["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == gone_id)
        .unwrap();
    assert_eq!(gone_item["verdict"], "reconciled");

    // 4. Multi-pushurl remote blocks on K108!
    std::fs::remove_file(brot_cfg_dir.join("brot_config.toml")).unwrap();
    fx.repo.git(&[
        "remote",
        "set-url",
        "--add",
        "--push",
        "origin",
        "git@github.com:o/r.git",
    ]);
    fx.repo.git(&[
        "remote",
        "set-url",
        "--add",
        "--push",
        "origin",
        "git@github.com:o/mirror.git",
    ]);
    let st_pushurl = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--explain", &opt_id, "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(st_pushurl.code, Some(0), "{}", st_pushurl.stderr);
    assert_eq!(
        st_pushurl.json()["items"][0]["deciding_check"]["code"],
        "K108"
    );

    // 5. Multi-ID `brot object validate <id1> <id2>` validates multiple objects atomically.
    let f1 = dir.join("v1.txt");
    let f2 = dir.join("v2.txt");
    std::fs::write(&f1, "1\n").unwrap();
    std::fs::write(&f2, "2\n").unwrap();
    let r1 = run_brot(
        &db,
        &cfg,
        &dir,
        &[
            "object",
            "register",
            f1.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
        &[],
    );
    let r2 = run_brot(
        &db,
        &cfg,
        &dir,
        &[
            "object",
            "register",
            f2.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
        &[],
    );
    let id1 = r1.json()["object"]["id"].as_str().unwrap().to_owned();
    let id2 = r2.json()["object"]["id"].as_str().unwrap().to_owned();
    let val = run_brot(
        &db,
        &cfg,
        &dir,
        &["object", "validate", &id1, &id2, "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-1")],
    );
    assert_eq!(val.code, Some(0), "{}", val.stderr);
    let conn = Connection::open(&db).unwrap();
    for id in [&id1, &id2] {
        let num: i64 = id.strip_prefix("obj_").unwrap().parse().unwrap();
        let (nv, vr): (i64, Option<String>) = conn
            .query_row(
                "SELECT needs_validation, validation_reason FROM objects WHERE id = ?1",
                [num],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(nv, 0, "{id} should be validated");
        assert_eq!(vr, None, "{id} validation_reason should clear on validate");
    }
}

#[test]
fn p36_adversarial_regressions_scope_provenance_hard_clamp_and_b1() {
    let dir = support::temp_dir("p36-adv-reg");
    let db = dir.join("brot.db");
    let cfg = dir.join("cfg");
    let brot_cfg_dir = cfg.join("brot");
    std::fs::create_dir_all(&brot_cfg_dir).unwrap();

    let repo = Repo::init("p36-adv-repo");
    let repo_s = repo.path.to_str().unwrap();

    // 1. P0 #1: Agent `brot sweep --repo <path>` and unregistered-agent `brot sweep --all`
    //    must NEVER sweep another ended/orphaned session's objects (K401 blocks).
    let orphan_file = dir.join("other-session-file.txt");
    std::fs::write(&orphan_file, "owned by ended session\n").unwrap();
    let reg_other = run_brot(
        &db,
        &cfg,
        &repo.path,
        &[
            "object",
            "register",
            orphan_file.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "ended-owner")],
    );
    assert_eq!(reg_other.code, Some(0), "{}", reg_other.stderr);
    let other_id = reg_other.json()["object"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Mark `ended-owner` as ended so a human COULD sweep it, but another agent CANNOT.
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE sessions SET liveness = 'ended' WHERE harness_session_id = 'ended-owner'",
            [],
        )
        .unwrap();
    }
    // Register a second agent session `other-agent` so it exists in DB, and also test an unregistered agent.
    let _ = run_brot(
        &db,
        &cfg,
        &repo.path,
        &["session", "start", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "other-agent")],
    );
    let sw_repo = run_brot(
        &db,
        &cfg,
        &repo.path,
        &["sweep", "--repo", repo_s, "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "other-agent")],
    );
    assert_eq!(sw_repo.code, Some(0), "{}", sw_repo.stderr);
    assert!(
        orphan_file.exists(),
        "agent `sweep --repo` must NOT sweep another ended session's file"
    );
    let sw_unreg_all = run_brot(
        &db,
        &cfg,
        &repo.path,
        &["sweep", "--all", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "brand-new-unregistered-agent")],
    );
    assert_eq!(sw_unreg_all.code, Some(0), "{}", sw_unreg_all.stderr);
    assert!(
        orphan_file.exists(),
        "unregistered agent `sweep --all` must NOT sweep another ended session's file"
    );
    let other_item = sw_unreg_all.json()["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == other_id)
        .unwrap()
        .clone();
    assert_eq!(other_item["verdict"], "skipped");
    assert_eq!(other_item["deciding_check"]["code"], "K401");

    // 2. P1 #6 & P2 #13: `--session` combined with `--all`/`--repo` returns BROT201 (exit 2),
    //    and `brot sweep --explain` is rejected as an unknown argument (exit 2).
    let conflict_all = run_brot(
        &db,
        &cfg,
        &repo.path,
        &["status", "--session", "ses_1", "--all", "--json"],
        &[],
    );
    assert_eq!(conflict_all.code, Some(2), "{}", conflict_all.stderr);
    assert!(
        conflict_all.stderr.contains("BROT201"),
        "{}",
        conflict_all.stderr
    );

    let conflict_repo = run_brot(
        &db,
        &cfg,
        &repo.path,
        &["status", "--session", "ses_1", "--repo", repo_s, "--json"],
        &[],
    );
    assert_eq!(conflict_repo.code, Some(2), "{}", conflict_repo.stderr);
    assert!(
        conflict_repo.stderr.contains("BROT201"),
        "{}",
        conflict_repo.stderr
    );

    let bad_explain = run_brot(
        &db,
        &cfg,
        &repo.path,
        &["sweep", "--explain", &other_id],
        &[("CLAUDE_CODE_SESSION_ID", "other-agent")],
    );
    assert_eq!(bad_explain.code, Some(2), "sweep must not accept --explain");

    // 3. P1 #3: `[delete.mode-by-type] worktree = "hard"` is clamped by `brot sweep`
    //    to reversible `archive` (worktree quarantined/archived, never hard-deleted!).
    std::fs::write(
        brot_cfg_dir.join("brot_config.toml"),
        "[delete.mode-by-type]\nworktree = \"hard\"\n",
    )
    .unwrap();
    let wt_dir = dir.join("wt-hard-clamp");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/clamp-wt",
        wt_dir.to_str().unwrap(),
    ]);
    let reg_wt = run_brot(
        &db,
        &cfg,
        &repo.path,
        &[
            "object",
            "register",
            wt_dir.to_str().unwrap(),
            "--type",
            "worktree",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "other-agent")],
    );
    assert_eq!(reg_wt.code, Some(0), "{}", reg_wt.stderr);
    let wt_id = reg_wt.json()["object"]["id"].as_str().unwrap().to_owned();
    // Advance branch past creation_sha and merge into main.
    std::fs::write(wt_dir.join("clamp.txt"), "work\n").unwrap();
    git(&wt_dir, &["add", "clamp.txt"]);
    git(&wt_dir, &["commit", "-q", "-m", "clamp work"]);
    repo.git(&["merge", "-q", "--ff-only", "feat/clamp-wt"]);
    let sw_wt = run_brot(
        &db,
        &cfg,
        &repo.path,
        &["sweep", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "other-agent")],
    );
    assert_eq!(sw_wt.code, Some(0), "{}", sw_wt.stderr);
    let wt_item = sw_wt.json()["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == wt_id)
        .unwrap()
        .clone();
    assert_eq!(wt_item["verdict"], "swept", "{wt_item}");
    assert_eq!(
        wt_item["mode"], "archive",
        "worktree=hard must be clamped to reversible archive: {wt_item}"
    );
    assert!(
        wt_item["restore_command"]
            .as_str()
            .is_some_and(|s| s.contains(&wt_id)),
        "archived worktree must carry restore_command: {wt_item}"
    );
    std::fs::remove_file(brot_cfg_dir.join("brot_config.toml")).unwrap();

    // 4. P1 #7a: Freshly registered validated branch at `tip == creation_sha` blocks on K104!
    repo.git(&["branch", "feat/fresh-validated", "main"]);
    let reg_fresh = run_brot(
        &db,
        &cfg,
        &repo.path,
        &[
            "object",
            "register",
            "feat/fresh-validated",
            "--type",
            "branch",
            "--repo",
            repo_s,
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "other-agent")],
    );
    assert_eq!(reg_fresh.code, Some(0), "{}", reg_fresh.stderr);
    let fresh_id = reg_fresh.json()["object"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let st_fresh = run_brot(
        &db,
        &cfg,
        &repo.path,
        &["status", "--explain", &fresh_id, "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "other-agent")],
    );
    assert_eq!(st_fresh.code, Some(0), "{}", st_fresh.stderr);
    assert_eq!(st_fresh.json()["items"][0]["bucket"], "not-finished");
    assert_eq!(
        st_fresh.json()["items"][0]["deciding_check"]["code"],
        "K104"
    );

    // 5. P1 #4d: Compound `git worktree add -b feat/c1 ../wt1 && git worktree add ../wt2 existing`
    //    marks ONLY wt1 as creation_proving=1 and leaves wt2 as creation_proving=0.
    repo.git(&["branch", "feat/existing-br", "main"]);
    let wt1 = dir.join("wt-compound-1");
    let wt2 = dir.join("wt-compound-2");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/compound-new",
        wt1.to_str().unwrap(),
    ]);
    repo.git(&[
        "worktree",
        "add",
        "-q",
        wt2.to_str().unwrap(),
        "feat/existing-br",
    ]);
    let compound_cmd = format!(
        "git worktree add -b feat/compound-new {} && git worktree add {} feat/existing-br",
        wt1.display(),
        wt2.display()
    );
    let payload = json!({
        "session_id": "other-agent",
        "cwd": repo_s,
        "tool_name": "Bash",
        "tool_input": { "command": compound_cmd },
        "tool_response": { "stdout": "", "stderr": "", "interrupted": false }
    });
    run_hook(
        &db,
        &cfg,
        &repo.path,
        "claude-code",
        "post-tool-use",
        &payload,
    );
    {
        let conn = Connection::open(&db).unwrap();
        let wt1_canon = std::fs::canonicalize(&wt1).unwrap();
        let wt2_canon = std::fs::canonicalize(&wt2).unwrap();
        let cp1: i64 = conn
            .query_row(
                "SELECT creation_proving FROM objects WHERE type = 'worktree' AND locator_key LIKE ?1",
                [format!("%{}%", wt1_canon.display())],
                |r| r.get(0),
            )
            .unwrap();
        let cp2: i64 = conn
            .query_row(
                "SELECT creation_proving FROM objects WHERE type = 'worktree' AND locator_key LIKE ?1",
                [format!("%{}%", wt2_canon.display())],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cp1, 1, "paired C102 worktree must be creation_proving=1");
        assert_eq!(
            cp2, 0,
            "second non-creation-proving C101 worktree must NOT be tainted"
        );
    }

    // 6. P1 #5a & #8c: Direct `brot object clean` on a hook-captured `needs_validation`
    //    branch owned by another live session is refused (Gate 3), and direct `brot object clean`
    //    on an unvalidated hook-captured worktree with `.envrc` refuses (B1)!
    //    Advance `feat/compound-new` and merge so it would pass EOL checks if not for `.envrc` / authority.
    std::fs::write(wt1.join("c1.txt"), "c1\n").unwrap();
    git(&wt1, &["add", "c1.txt"]);
    git(&wt1, &["commit", "-q", "-m", "c1"]);
    repo.git(&["merge", "-q", "--ff-only", "feat/compound-new"]);
    std::fs::write(wt1.join(".gitignore"), ".envrc\n").unwrap();
    git(&wt1, &["add", ".gitignore"]);
    git(&wt1, &["commit", "-q", "-m", "ignore envrc"]);
    repo.git(&["merge", "-q", "--ff-only", "feat/compound-new"]);
    std::fs::write(wt1.join(".envrc"), "export SECRET=1\n").unwrap();

    let (wt1_id, br_c1_id) = {
        let conn = Connection::open(&db).unwrap();
        let wt1_canon = std::fs::canonicalize(&wt1).unwrap();
        let wid: i64 = conn
            .query_row(
                "SELECT id FROM objects WHERE type = 'worktree' AND locator_key LIKE ?1",
                [format!("%{}%", wt1_canon.display())],
                |r| r.get(0),
            )
            .unwrap();
        let bid: i64 = conn
            .query_row(
                "SELECT id FROM objects WHERE type = 'branch' AND locator_key LIKE '%feat/compound-new'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        (format!("obj_{wid}"), format!("obj_{bid}"))
    };
    let clean_wt1 = run_brot(
        &db,
        &cfg,
        &repo.path,
        &["object", "clean", &wt1_id, "--yes"],
        &[("CLAUDE_CODE_SESSION_ID", "other-agent")],
    );
    assert_ne!(
        clean_wt1.code,
        Some(0),
        "direct object clean on unvalidated worktree with .envrc must refuse (B1)"
    );
    assert!(wt1.join(".envrc").exists(), ".envrc must survive refusal");

    // Clean wt1 out of git manually so `feat/compound-new` is no longer checked out,
    // then verify ANOTHER live agent cannot `object clean` `other-agent`'s unvalidated branch!
    repo.git(&["worktree", "remove", "--force", wt1.to_str().unwrap()]);
    let _ = run_brot(
        &db,
        &cfg,
        &repo.path,
        &["session", "start", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "intruder-agent")],
    );
    let clean_stolen = run_brot(
        &db,
        &cfg,
        &repo.path,
        &["object", "clean", &br_c1_id, "--yes"],
        &[("CLAUDE_CODE_SESSION_ID", "intruder-agent")],
    );
    assert_ne!(
        clean_stolen.code,
        Some(0),
        "another live agent must not auto-qualify another session's unvalidated branch"
    );

    // 7. P2 #11: `object-cleaned` blocker targeting a `gone` object blocks K403.
    let gone_target = dir.join("gone-target.txt");
    let blocked_file = dir.join("blocked-file.txt");
    std::fs::write(&gone_target, "t\n").unwrap();
    std::fs::write(&blocked_file, "b\n").unwrap();
    let reg_t = run_brot(
        &db,
        &cfg,
        &repo.path,
        &[
            "object",
            "register",
            gone_target.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "other-agent")],
    );
    let t_id = reg_t.json()["object"]["id"].as_str().unwrap().to_owned();
    let reg_b = run_brot(
        &db,
        &cfg,
        &repo.path,
        &[
            "object",
            "register",
            blocked_file.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "other-agent")],
    );
    assert_eq!(reg_b.code, Some(0), "{}", reg_b.stderr);
    let b_id = reg_b.json()["object"]["id"].as_str().unwrap().to_owned();
    let add_blk = run_brot(
        &db,
        &cfg,
        &repo.path,
        &[
            "blocker",
            "add",
            &b_id,
            "--condition",
            "object-cleaned",
            "--ref",
            &t_id,
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "other-agent")],
    );
    assert_eq!(add_blk.code, Some(0), "{}", add_blk.stderr);
    {
        let conn = Connection::open(&db).unwrap();
        let t_num: i64 = t_id.strip_prefix("obj_").unwrap().parse().unwrap();
        conn.execute("UPDATE objects SET status = 'gone' WHERE id = ?1", [t_num])
            .unwrap();
    }
    let st_blk = run_brot(
        &db,
        &cfg,
        &repo.path,
        &["status", "--explain", &b_id, "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "other-agent")],
    );
    assert_eq!(st_blk.code, Some(0), "{}", st_blk.stderr);
    assert_eq!(st_blk.json()["items"][0]["bucket"], "blocked");
    assert_eq!(st_blk.json()["items"][0]["deciding_check"]["code"], "K403");

    // 8. P1 #7c: Local branch matching `refs/remotes/origin/HEAD` blocks on K106
    //    even when primary checkout `HEAD` is switched to another branch.
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    repo.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/main",
    ]);
    repo.git(&["switch", "-q", "-c", "feat/not-main"]);
    let reg_main = run_brot(
        &db,
        &cfg,
        &repo.path,
        &[
            "object", "register", "main", "--type", "branch", "--repo", repo_s, "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "other-agent")],
    );
    assert_eq!(reg_main.code, Some(0), "{}", reg_main.stderr);
    let main_id = reg_main.json()["object"]["id"].as_str().unwrap().to_owned();
    let st_main = run_brot(
        &db,
        &cfg,
        &repo.path,
        &["status", "--explain", &main_id, "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "other-agent")],
    );
    assert_eq!(st_main.code, Some(0), "{}", st_main.stderr);
    assert_eq!(st_main.json()["items"][0]["bucket"], "blocked");
    assert_eq!(st_main.json()["items"][0]["deciding_check"]["code"], "K106");
    repo.git(&["switch", "-q", "main"]);
}

#[test]
fn p36_adversarial_regression_absent_remote_repush_race_never_pushes_under_local_only() {
    let dir = support::temp_dir("p36-adv-race");
    let db = dir.join("brot.db");
    let cfg = dir.join("cfg");
    std::fs::create_dir_all(cfg.join("brot")).unwrap();

    let fx = GhRemoteFixture::new("p36-adv-race-repo");
    let sha = fx.push_branch("feat/race-absent", "r.txt", "race\n");
    let reg = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            "feat/race-absent",
            "--type",
            "branch",
            "--remote",
            "origin",
            "--repo",
            fx.repo_s(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-race")],
    );
    assert_eq!(reg.code, Some(0), "{}", reg.stderr);
    let id = reg.json()["object"]["id"].as_str().unwrap().to_owned();

    // Delete on bare remote so sweep evaluation sees it absent, AND install an
    // SSH shim hook that re-creates the branch right after the first ls-remote!
    git(
        &fx.bare,
        &["update-ref", "-d", "refs/heads/feat/race-absent"],
    );
    let marker = dir.join("first-ls-remote-seen");
    let push_log = dir.join("push-called");
    let bare_s = fx.bare.to_str().unwrap();
    let ssh_script = fx._root.join("fake-ssh.sh");
    let script = format!(
        "#!/bin/sh\n\
         set -eu\n\
         cmd=\"\"\n\
         for a in \"$@\"; do cmd=\"$a\"; done\n\
         case \"$cmd\" in\n\
           *git-receive-pack*)\n\
             echo pushed > '{}'\n\
             exec git-receive-pack '{}'\n\
             ;;\n\
           *git-upload-pack*)\n\
             if [ ! -f '{}' ]; then\n\
               touch '{}'\n\
               git-upload-pack '{}'\n\
               rc=$?\n\
               git -C '{}' update-ref refs/heads/feat/race-absent '{}'\n\
               exit $rc\n\
             fi\n\
             exec git-upload-pack '{}'\n\
             ;;\n\
           *) echo \"unexpected ssh cmd: $cmd\" >&2; exit 1 ;;\n\
         esac\n",
        push_log.display(),
        bare_s,
        marker.display(),
        marker.display(),
        bare_s,
        bare_s,
        sha,
        bare_s,
    );
    std::fs::write(&ssh_script, script).unwrap();
    std::fs::set_permissions(&ssh_script, std::fs::Permissions::from_mode(0o755)).unwrap();

    // Run `brot sweep --local-only --json`: evaluation sees absent, re-creation races before
    // reconcile -> MUST report `raced` (exit 0), ZERO `git push`, and re-pushed remote ref survives!
    let sw = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["sweep", "--local-only", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-race")],
    );
    assert_eq!(sw.code, Some(0), "{}", sw.stderr);
    let item = sw.json()["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == id)
        .unwrap()
        .clone();
    assert_eq!(item["verdict"], "raced", "{item}");
    assert!(
        !push_log.exists(),
        "reconcile under --local-only must NEVER invoke git push"
    );
    assert!(
        git(&fx.bare, &["show-ref"]).contains(&format!("{sha} refs/heads/feat/race-absent")),
        "re-pushed remote branch must survive race"
    );
}

#[test]
fn p36_coderabbit_regressions_absent_branch_satisfied_blocker_and_fetch_no_tags() {
    let dir = support::temp_dir("p36-cr-reg");
    let db = dir.join("brot.db");
    let cfg = dir.join("cfg");
    std::fs::create_dir_all(cfg.join("brot")).unwrap();

    let fx = GhRemoteFixture::new("p36-cr-repo");

    // Seed the database so `brot hook` records captures.
    let init = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["db", "init"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-cr")],
    );
    assert_eq!(init.code, Some(0), "{}", init.stderr);

    // 1. Thread [12] & [15]: An already-absent local branch reconciled in Pass 1 must
    //    NOT be re-processed into `raced` by Pass 3, and a hook-captured absent item
    //    records `auto_validated_proof` in `action_log`.
    fx.repo.git(&["branch", "feat/vanished-local", "main"]);
    let payload = json!({
        "session_id": "agent-cr",
        "cwd": fx.repo_s(),
        "tool_name": "Bash",
        "tool_input": { "command": "git branch feat/vanished-local" },
        "tool_response": { "stdout": "", "stderr": "", "interrupted": false }
    });
    run_hook(
        &db,
        &cfg,
        &fx.repo.path,
        "claude-code",
        "post-tool-use",
        &payload,
    );
    fx.repo.git(&["branch", "-D", "feat/vanished-local"]);

    let sw = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["sweep", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-cr")],
    );
    assert_eq!(sw.code, Some(0), "{}", sw.stderr);
    let sw_doc = sw.json();
    let br_item = sw_doc["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| {
            i["locator"]
                .as_str()
                .is_some_and(|s| s.contains("feat/vanished-local"))
        })
        .unwrap();
    assert_eq!(
        br_item["verdict"], "reconciled",
        "absent local branch must stay reconciled (not overwritten to raced in Pass 3): {br_item}"
    );
    {
        let conn = Connection::open(&db).unwrap();
        let num: i64 = br_item["id"]
            .as_str()
            .unwrap()
            .strip_prefix("obj_")
            .unwrap()
            .parse()
            .unwrap();
        let detail: String = conn
            .query_row(
                "SELECT detail FROM action_log WHERE object_id = ?1 AND action = 'reconcile' ORDER BY id DESC LIMIT 1",
                [num],
                |r| r.get(0),
            )
            .unwrap();
        let parsed: Value = serde_json::from_str(&detail).unwrap();
        assert_eq!(
            parsed["auto_validated_proof"]["proof_kind"], "zero-deletion-reconcile",
            "local auto-reconcile of needs_validation row must log auto_validated_proof: {detail}"
        );
    }

    // 2. Thread [13]: A previously `satisfied` `path-absent` blocker whose path reappeared
    //    must block K403 in `status` (re-evaluated live, not skipped!).
    let target_f = dir.join("blocked-by-reappear.txt");
    let guard_f = dir.join("reappeared-guard.txt");
    std::fs::write(&target_f, "t\n").unwrap();
    let reg_f = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            target_f.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-cr")],
    );
    assert_eq!(reg_f.code, Some(0), "{}", reg_f.stderr);
    let f_id = reg_f.json()["object"]["id"].as_str().unwrap().to_owned();
    let add_blk = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "blocker",
            "add",
            &f_id,
            "--condition",
            "path-absent",
            "--ref",
            guard_f.to_str().unwrap(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-cr")],
    );
    assert_eq!(add_blk.code, Some(0), "{}", add_blk.stderr);
    // Evaluate once while `guard_f` is absent -> marks blocker `satisfied`.
    let eval = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["blocker", "evaluate", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-cr")],
    );
    assert_eq!(eval.code, Some(0), "{}", eval.stderr);
    // Now `guard_f` reappears on disk! `brot status` MUST re-evaluate and block K403.
    std::fs::write(&guard_f, "back!\n").unwrap();
    let st_reappear = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--explain", &f_id, "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-cr")],
    );
    assert_eq!(st_reappear.code, Some(0), "{}", st_reappear.stderr);
    assert_eq!(st_reappear.json()["items"][0]["bucket"], "blocked");
    assert_eq!(
        st_reappear.json()["items"][0]["deciding_check"]["code"],
        "K403"
    );

    // 3. Thread [18]: `brot sweep --fetch` passes `--no-tags` and never writes tags or
    //    fast-forwards local branches even with a custom `refs/heads/*` fetch refspec!
    let main_sha = fx.repo.git(&["rev-parse", "refs/heads/main"]);
    git(&fx.bare, &["tag", "v99-remote-only", &main_sha]);
    // Push a second commit to bare `refs/heads/main` from a temp clone while local `main` stays behind.
    let other = dir.join("other-clone");
    git(
        &dir,
        &[
            "clone",
            "-q",
            fx.bare.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    git(&other, &["config", "user.email", "o@e"]);
    git(&other, &["config", "user.name", "O"]);
    std::fs::write(other.join("remote-ahead.txt"), "ahead\n").unwrap();
    git(&other, &["add", "remote-ahead.txt"]);
    git(&other, &["commit", "-q", "-m", "remote ahead"]);
    git(&other, &["push", "-q", "origin", "main"]);
    // Configure an aggressive local-branch-targeting refspec on origin and switch off `main`.
    fx.repo.git(&["switch", "-q", "-c", "feat/stay"]);
    let reg_stay = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            "feat/stay",
            "--type",
            "branch",
            "--repo",
            fx.repo_s(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-cr")],
    );
    assert_eq!(reg_stay.code, Some(0), "{}", reg_stay.stderr);
    fx.repo.git(&[
        "config",
        "--add",
        "remote.origin.fetch",
        "+refs/heads/main:refs/heads/main",
    ]);
    let sw_fetch = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["sweep", "--fetch", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-cr")],
    );
    assert_eq!(sw_fetch.code, Some(0), "{}", sw_fetch.stderr);
    assert!(
        !sw_fetch.json()["fetched_repos"]
            .as_array()
            .unwrap()
            .is_empty(),
        "expected fx.repo to be fetched: {}",
        sw_fetch.stdout
    );
    assert!(
        fx.repo.git(&["tag", "-l", "v99-remote-only"]).is_empty(),
        "sweep --fetch must not write remote tags into refs/tags/*"
    );
    assert_eq!(
        fx.repo.git(&["rev-parse", "refs/heads/main"]),
        main_sha,
        "sweep --fetch must NEVER move local refs/heads/main"
    );
    assert_ne!(
        fx.repo.git(&["rev-parse", "refs/remotes/origin/main"]),
        main_sha,
        "sweep --fetch must refresh refs/remotes/origin/main"
    );
}

#[test]
fn p36_dogfooding_k301_stateful_suffixes_build_db_and_python_caches() {
    let dir = support::temp_dir("p36-dogfood-k301");
    let repo_dir = dir.join("repo");
    git(&dir, &["init", "-q", "-b", "main", "repo"]);
    let repo = Repo::at(&dir, &repo_dir);
    repo.git(&["config", "user.email", "test@example.invalid"]);
    repo.git(&["config", "user.name", "Test"]);
    let gitignore = "\
node_modules/
.build/
.pytest_cache/
.hypothesis/
.mypy_cache/
.ruff_cache/
.import_linter_cache/
*.db
*.db-wal
.env
*.pem
";
    repo.commit(".gitignore", gitignore, "init");

    let db = dir.join("state/brot.db");
    let cfg = dir.join("config");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();

    // Create a clean, merged worktree so K301 is the sole deciding check.
    let wt = dir.join("wt-b1");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/b1-dogfood",
        wt.to_str().unwrap(),
    ]);
    let wt_repo = Repo::at(&dir, &wt);
    let reg_wt = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &[
            "object",
            "register",
            wt.to_str().unwrap(),
            "--type",
            "worktree",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-b1")],
    );
    assert_eq!(reg_wt.code, Some(0), "{}", reg_wt.stderr);
    let wt_id = reg_wt.json()["object"]["id"].as_str().unwrap().to_owned();
    wt_repo.commit("feature.txt", "ok\n", "b1 feature work");
    repo.git(&["merge", "-q", "--ff-only", "feat/b1-dogfood"]);

    // 1. All allow-listed / non-stateful paths observed in live dogfooding MUST pass K301:
    //    - vitest chunk with `.DB-` mid-filename (NOT a `.db` suffix)
    //    - SwiftPM/Xcode compiler build.db + sidecar under `.build/`
    //    - Python caches (.pytest_cache, .hypothesis, .mypy_cache, .ruff_cache, .import_linter_cache)
    let allowed_files = [
        "node_modules/.pnpm/vitest@3.0.0/node_modules/vitest/dist/chunks/startVitestModuleRunner.DB-7oCpn.js",
        ".build/Build/Intermediates.noindex/XCBuildData/build.db",
        ".build/Build/Intermediates.noindex/XCBuildData/build.db-wal",
        ".build/build.db",
        ".pytest_cache/v/cache/nodeids",
        ".hypothesis/constants/abc",
        ".mypy_cache/3.12/app.meta.json",
        ".ruff_cache/0.8.0/123",
        ".import_linter_cache/graph.json",
    ];
    for rel in allowed_files {
        let p = wt.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "cache\n").unwrap();
    }

    let st_pass = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &["status", "--explain", &wt_id, "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-b1")],
    );
    assert_eq!(st_pass.code, Some(0), "{}", st_pass.stderr);
    let item_pass = &st_pass.json()["items"][0];
    assert_eq!(item_pass["bucket"], "ready", "{item_pass}");
    let k301 = item_pass["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["code"] == "K301")
        .expect("K301 check present");
    assert_eq!(k301["state"], "pass", "{item_pass}");

    // 2. Genuine stateful files MUST still block in `Data at risk` (K301):
    //    - user `build.db` outside `.build/`
    //    - non-compiler `.build/user.db`
    //    - `.env`
    //    - `cert.pem` (keep `*.pem` hard-forbidden)
    for forbidden in ["build.db", ".build/user.db", ".env", "cert.pem"] {
        let p = wt.join(forbidden);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "sensitive\n").unwrap();

        let st_blk = run_brot(
            &db,
            &cfg,
            &repo_dir,
            &["status", "--explain", &wt_id, "--json"],
            &[("CLAUDE_CODE_SESSION_ID", "agent-b1")],
        );
        assert_eq!(st_blk.code, Some(0), "{}", st_blk.stderr);
        let item_blk = &st_blk.json()["items"][0];
        assert_eq!(
            item_blk["bucket"], "data-at-risk",
            "expected {forbidden} to block in data-at-risk: {item_blk}"
        );
        assert_eq!(
            item_blk["deciding_check"]["code"], "K301",
            "expected {forbidden} deciding check K301: {item_blk}"
        );

        std::fs::remove_file(&p).unwrap();
    }

    // 3. Symlinked `.build/build.db` is NOT a regular file and MUST stay blocked (K301).
    let target_secret = dir.join("outside-secret.db");
    std::fs::write(&target_secret, "sqlite\n").unwrap();
    let build_db = wt.join(".build/build.db");
    std::fs::remove_file(&build_db).unwrap();
    std::os::unix::fs::symlink(&target_secret, &build_db).unwrap();

    let st_sym = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &["status", "--explain", &wt_id, "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-b1")],
    );
    assert_eq!(st_sym.code, Some(0), "{}", st_sym.stderr);
    let item_sym = &st_sym.json()["items"][0];
    assert_eq!(item_sym["bucket"], "data-at-risk", "{item_sym}");
    assert_eq!(item_sym["deciding_check"]["code"], "K301", "{item_sym}");
}

#[test]
fn p36_dogfooding_k106_default_branch_vs_k103_checked_out_feature() {
    let dir = support::temp_dir("p36-dogfood-k106");
    let db = dir.join("state/brot.db");
    let cfg = dir.join("config");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();

    // Part 1: Repo WITH `refs/remotes/origin/HEAD -> refs/remotes/origin/main`.
    let fx = GhRemoteFixture::new("p36-dogfood-k106-remote");
    let merged_sha = fx.push_branch("feat/checked-out-merged", "m.txt", "merged\n");
    let _unmerged_sha = fx.push_branch("feat/checked-out-wip", "u.txt", "wip\n");

    // Register merged feature branch, unmerged feature branch, and `main`.
    let reg_merged = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            "feat/checked-out-merged",
            "--type",
            "branch",
            "--repo",
            fx.repo_s(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-k106")],
    );
    assert_eq!(reg_merged.code, Some(0), "{}", reg_merged.stderr);
    let merged_id = reg_merged.json()["object"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let reg_wip = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            "feat/checked-out-wip",
            "--type",
            "branch",
            "--repo",
            fx.repo_s(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-k106")],
    );
    assert_eq!(reg_wip.code, Some(0), "{}", reg_wip.stderr);
    let wip_id = reg_wip.json()["object"]["id"].as_str().unwrap().to_owned();

    let reg_main = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            "main",
            "--type",
            "branch",
            "--repo",
            fx.repo_s(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-k106")],
    );
    assert_eq!(reg_main.code, Some(0), "{}", reg_main.stderr);
    let main_id = reg_main.json()["object"]["id"].as_str().unwrap().to_owned();

    // Switch primary HEAD to merged feature branch:
    // MUST pass K106 and block on K103 (`BROT504:checked-out`) in `Blocked`.
    fx.repo.git(&["switch", "-q", "feat/checked-out-merged"]);
    let merged_pr = json!([{
        "number": 77,
        "url": "https://github.com/o/r/pull/77",
        "state": "MERGED",
        "headRefOid": merged_sha,
        "mergedAt": "2026-12-19T10:00:00Z",
        "isCrossRepository": false,
        "headRepositoryOwner": {"login": "o"}
    }])
    .to_string();
    let st_merged = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--explain", &merged_id, "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-k106"),
            ("STUB_GH_PR_LIST", &merged_pr),
        ],
    );
    assert_eq!(st_merged.code, Some(0), "{}", st_merged.stderr);
    let m_item = &st_merged.json()["items"][0];
    assert_eq!(m_item["bucket"], "blocked", "{m_item}");
    assert_eq!(m_item["deciding_check"]["code"], "K103", "{m_item}");
    let m_checks = m_item["checks"].as_array().unwrap();
    assert_eq!(
        m_checks.iter().find(|c| c["code"] == "K106").unwrap()["state"],
        "pass",
        "checked-out feature branch must pass K106: {m_item}"
    );
    assert_eq!(
        m_checks.iter().find(|c| c["code"] == "K103").unwrap()["refusal_key"],
        "BROT504:checked-out",
        "{m_item}"
    );

    // Meanwhile `main` (NOT currently checked out) still blocks on K106 in `Blocked`.
    let st_main = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--explain", &main_id, "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-k106")],
    );
    assert_eq!(st_main.code, Some(0), "{}", st_main.stderr);
    assert_eq!(st_main.json()["items"][0]["bucket"], "blocked");
    assert_eq!(st_main.json()["items"][0]["deciding_check"]["code"], "K106");

    // Switch primary HEAD to unmerged feature branch:
    // MUST pass K106 and bucket as `Not finished` (never K106).
    fx.repo.git(&["switch", "-q", "feat/checked-out-wip"]);
    let st_wip = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--explain", &wip_id, "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-k106"),
            ("STUB_GH_PR_LIST", "[]"),
        ],
    );
    assert_eq!(st_wip.code, Some(0), "{}", st_wip.stderr);
    let w_item = &st_wip.json()["items"][0];
    assert_eq!(w_item["bucket"], "not-finished", "{w_item}");
    assert_ne!(w_item["deciding_check"]["code"], "K106", "{w_item}");
    let w_checks = w_item["checks"].as_array().unwrap();
    assert_eq!(
        w_checks.iter().find(|c| c["code"] == "K106").unwrap()["state"],
        "pass",
        "unmerged checked-out feature branch must pass K106: {w_item}"
    );
    assert_eq!(
        w_checks.iter().find(|c| c["code"] == "K103").unwrap()["refusal_key"],
        "BROT504:checked-out",
        "{w_item}"
    );

    // Part 2: Pure local repo WITHOUT any remote HEAD symref.
    let local_dir = dir.join("local-no-remote");
    git(&dir, &["init", "-q", "-b", "main", "local-no-remote"]);
    let local = Repo::at(&dir, &local_dir);
    local.git(&["config", "user.email", "test@example.invalid"]);
    local.git(&["config", "user.name", "Test"]);
    local.commit("init.txt", "init\n", "init");

    local.git(&["switch", "-q", "-c", "feat/local-primary"]);
    let reg_local = run_brot(
        &db,
        &cfg,
        &local.path,
        &[
            "object",
            "register",
            "feat/local-primary",
            "--type",
            "branch",
            "--repo",
            local.path.to_str().unwrap(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-k106")],
    );
    assert_eq!(reg_local.code, Some(0), "{}", reg_local.stderr);
    let local_id = reg_local.json()["object"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    // Advance past creation_sha, merge into main, then keep feature branch checked out on primary HEAD.
    local.commit("local.txt", "done\n", "local work");
    local.git(&["switch", "-q", "main"]);
    local.git(&["merge", "-q", "--ff-only", "feat/local-primary"]);
    local.git(&["switch", "-q", "feat/local-primary"]);

    let st_local = run_brot(
        &db,
        &cfg,
        &local.path,
        &["status", "--explain", &local_id, "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-k106")],
    );
    assert_eq!(st_local.code, Some(0), "{}", st_local.stderr);
    let l_item = &st_local.json()["items"][0];
    // Without a remote HEAD and with primary HEAD on the branch itself, K104 has no
    // separate base ref (design §6.2), so bucket is `not-finished` — critically,
    // K106 MUST pass and K103 MUST record `BROT504:checked-out` (never K106!).
    assert_eq!(l_item["bucket"], "not-finished", "{l_item}");
    assert_ne!(l_item["deciding_check"]["code"], "K106", "{l_item}");
    let l_checks = l_item["checks"].as_array().unwrap();
    assert_eq!(
        l_checks.iter().find(|c| c["code"] == "K106").unwrap()["state"],
        "pass",
        "no-remote checked-out feature branch must pass K106: {l_item}"
    );
    assert_eq!(
        l_checks.iter().find(|c| c["code"] == "K103").unwrap()["state"],
        "block",
        "{l_item}"
    );
    assert_eq!(
        l_checks.iter().find(|c| c["code"] == "K103").unwrap()["refusal_key"],
        "BROT504:checked-out",
        "{l_item}"
    );

    // And `main` in the no-remote repo still blocks on K106 even when not checked out.
    let reg_local_main = run_brot(
        &db,
        &cfg,
        &local.path,
        &[
            "object",
            "register",
            "main",
            "--type",
            "branch",
            "--repo",
            local.path.to_str().unwrap(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-k106")],
    );
    assert_eq!(reg_local_main.code, Some(0), "{}", reg_local_main.stderr);
    let local_main_id = reg_local_main.json()["object"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let st_local_main = run_brot(
        &db,
        &cfg,
        &local.path,
        &["status", "--explain", &local_main_id, "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-k106")],
    );
    assert_eq!(st_local_main.code, Some(0), "{}", st_local_main.stderr);
    assert_eq!(st_local_main.json()["items"][0]["bucket"], "blocked");
    assert_eq!(
        st_local_main.json()["items"][0]["deciding_check"]["code"],
        "K106"
    );
}

#[test]
fn p36_dogfooding_repo_pr_batching_and_quarantined_short_circuit() {
    // 1. Multiple branches + PRs in one GitHub repo with STUB_GH_PR_LIST_REPO
    //    must issue EXACTLY ONE `gh pr list` subprocess total!
    let fx = GhRemoteFixture::new("p36-dogfood-batch");
    let dir = support::temp_dir("p36-dogfood-batch-state");
    let db = dir.join("state/brot.db");
    let cfg = dir.join("config");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();

    let sha1 = fx.push_branch("feat/batch-1", "b1.txt", "one\n");
    let sha2 = fx.push_branch("feat/batch-2", "b2.txt", "two\n");
    let sha3 = fx.push_branch("feat/batch-3", "b3.txt", "three\n");

    let mut branch_ids = Vec::new();
    for br in ["feat/batch-1", "feat/batch-2", "feat/batch-3"] {
        let reg = run_brot(
            &db,
            &cfg,
            &fx.repo.path,
            &[
                "object",
                "register",
                br,
                "--type",
                "branch",
                "--repo",
                fx.repo_s(),
                "--json",
            ],
            &[("CLAUDE_CODE_SESSION_ID", "agent-batch")],
        );
        assert_eq!(reg.code, Some(0), "{}", reg.stderr);
        branch_ids.push(reg.json()["object"]["id"].as_str().unwrap().to_owned());
    }

    // Register 2 PRs in the same repo too (1 merged, 1 open).
    let reg_pr1 = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            "https://github.com/o/r/pull/101",
            "--type",
            "pr",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-batch")],
    );
    assert_eq!(reg_pr1.code, Some(0), "{}", reg_pr1.stderr);
    let pr1_id = reg_pr1.json()["object"]["id"].as_str().unwrap().to_owned();

    let reg_pr2 = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            "https://github.com/o/r/pull/102",
            "--type",
            "pr",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-batch")],
    );
    assert_eq!(reg_pr2.code, Some(0), "{}", reg_pr2.stderr);
    let pr2_id = reg_pr2.json()["object"]["id"].as_str().unwrap().to_owned();

    let repo_prs_json = json!([
        {
            "number": 101,
            "url": "https://github.com/o/r/pull/101",
            "state": "MERGED",
            "headRefOid": sha1,
            "headRefName": "feat/batch-1",
            "baseRefName": "main",
            "mergedAt": "2026-12-19T10:00:00Z",
            "isCrossRepository": false,
            "headRepositoryOwner": {"login": "o"}
        },
        {
            "number": 102,
            "url": "https://github.com/o/r/pull/102",
            "state": "OPEN",
            "headRefOid": sha2,
            "headRefName": "feat/batch-2",
            "baseRefName": "main",
            "mergedAt": null,
            "isCrossRepository": false,
            "headRepositoryOwner": {"login": "o"}
        },
        {
            "number": 103,
            "url": "https://github.com/o/r/pull/103",
            "state": "MERGED",
            "headRefOid": sha3,
            "headRefName": "feat/batch-3",
            "baseRefName": "main",
            "mergedAt": "2026-12-19T11:00:00Z",
            "isCrossRepository": false,
            "headRepositoryOwner": {"login": "o"}
        }
    ])
    .to_string();

    let gh_log = dir.join("batch-gh.log");
    let st = run_brot(
        &db,
        &cfg,
        &fx.repo.path,
        &["status", "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-batch"),
            ("STUB_GH_PR_LIST_REPO", &repo_prs_json),
            ("STUB_GH_LOG", gh_log.to_str().unwrap()),
        ],
    );
    assert_eq!(st.code, Some(0), "{}", st.stderr);
    let doc = st.json();
    let items = doc["items"].as_array().unwrap();
    let find = |id: &str| {
        items
            .iter()
            .find(|i| i["id"] == id)
            .unwrap_or_else(|| panic!("missing {id} in {doc}"))
    };
    assert_eq!(find(&branch_ids[0])["bucket"], "ready");
    assert_eq!(find(&branch_ids[1])["bucket"], "not-finished");
    assert_eq!(find(&branch_ids[2])["bucket"], "ready");
    assert_eq!(find(&pr1_id)["bucket"], "ready");
    assert_eq!(find(&pr2_id)["bucket"], "not-finished");

    let log_text = std::fs::read_to_string(&gh_log).expect("gh log written");
    let call_count = log_text.lines().filter(|l| *l == "call").count();
    assert_eq!(
        call_count, 1,
        "expected exactly ONE repo-wide `gh pr list` subprocess across 3 branches + 2 PRs, got {call_count}:\n{log_text}"
    );
    assert!(log_text.contains("arg pr\narg list\n"), "{log_text}");
    assert!(
        !log_text.contains("arg --head\n")
            && !log_text.contains("arg --base\n")
            && !log_text.contains("arg view\n"),
        "expected single repo-wide batch call with no per-branch or per-PR calls:\n{log_text}"
    );

    // 2. Quarantined (`Status::Quarantined`) worktree in a GitHub repo triggers ZERO `gh` calls
    //    and renders in the concise Quarantined footer (NOT Pinned).
    let q_db = dir.join("state/quarantine.db");
    let wt_q = dir.join("wt-quarantined");
    fx.repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/quarantine-me",
        wt_q.to_str().unwrap(),
    ]);
    let wt_q_repo = Repo::at(&dir, &wt_q);
    let reg_wt = run_brot(
        &q_db,
        &cfg,
        &fx.repo.path,
        &[
            "object",
            "register",
            wt_q.to_str().unwrap(),
            "--type",
            "worktree",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-q")],
    );
    assert_eq!(reg_wt.code, Some(0), "{}", reg_wt.stderr);
    let wt_id = reg_wt.json()["object"]["id"].as_str().unwrap().to_owned();
    let q_sha = wt_q_repo.commit("q.txt", "done\n", "quarantine work");
    fx.repo.git(&["push", "-q", "origin", "feat/quarantine-me"]);
    let q_pr_json = json!([{
        "number": 201,
        "url": "https://github.com/o/r/pull/201",
        "state": "MERGED",
        "headRefOid": q_sha,
        "mergedAt": "2026-12-19T12:00:00Z",
        "isCrossRepository": false,
        "headRepositoryOwner": {"login": "o"}
    }])
    .to_string();
    let clean_wt = run_brot(
        &q_db,
        &cfg,
        &fx.repo.path,
        &["object", "clean", &wt_id, "--yes", "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-q"),
            ("STUB_GH_PR_LIST", &q_pr_json),
        ],
    );
    assert_eq!(
        clean_wt.code,
        Some(0),
        "stdout={} stderr={}",
        clean_wt.stdout,
        clean_wt.stderr
    );
    let wt_num: i64 = wt_id.strip_prefix("obj_").unwrap().parse().unwrap();
    let stored_status: String = Connection::open(&q_db)
        .unwrap()
        .query_row("SELECT status FROM objects WHERE id = ?1", [wt_num], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(stored_status, "quarantined");

    let q_gh_log = dir.join("quarantine-gh.log");
    let st_q_json = run_brot(
        &q_db,
        &cfg,
        &fx.repo.path,
        &["status", "--all", "--json"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-q"),
            ("STUB_GH_LOG", q_gh_log.to_str().unwrap()),
        ],
    );
    assert_eq!(st_q_json.code, Some(0), "{}", st_q_json.stderr);
    assert!(
        !q_gh_log.exists(),
        "quarantined worktree must short-circuit K404 with ZERO gh calls"
    );
    let q_doc = st_q_json.json();
    assert_eq!(q_doc["summary"]["quarantined"], 1, "{q_doc}");
    assert_eq!(q_doc["summary"]["pinned"], 0, "{q_doc}");
    assert_eq!(q_doc["items"][0]["bucket"], "quarantined", "{q_doc}");
    assert_eq!(
        q_doc["items"][0]["deciding_check"]["code"], "K404",
        "{q_doc}"
    );

    let st_q_tbl = run_brot(
        &q_db,
        &cfg,
        &fx.repo.path,
        &["status", "--all"],
        &[
            ("CLAUDE_CODE_SESSION_ID", "agent-q"),
            ("STUB_GH_LOG", q_gh_log.to_str().unwrap()),
        ],
    );
    assert_eq!(st_q_tbl.code, Some(0), "{}", st_q_tbl.stderr);
    assert!(
        !q_gh_log.exists(),
        "quarantined table status must also make ZERO gh calls"
    );
    assert!(
        st_q_tbl
            .stdout
            .contains("Quarantined (1): held for purge — run 'brot quarantine list'"),
        "expected concise Quarantined footer:\n{}",
        st_q_tbl.stdout
    );
    assert!(
        !st_q_tbl.stdout.contains("Pinned ("),
        "quarantined objects must NOT appear under Pinned:\n{}",
        st_q_tbl.stdout
    );
    assert!(
        !st_q_tbl.stdout.contains(&wt_id),
        "compact table should omit verbose quarantined row:\n{}",
        st_q_tbl.stdout
    );
}

#[test]
fn p36_dogfooding_split_buckets_scope_header_and_legacy_merged_branch() {
    let dir = support::temp_dir("p36-dogfood-ux");
    let repo_dir = dir.join("repo");
    git(&dir, &["init", "-q", "-b", "main", "repo"]);
    let repo = Repo::at(&dir, &repo_dir);
    repo.git(&["config", "user.email", "test@example.invalid"]);
    repo.git(&["config", "user.name", "Test"]);
    repo.commit(".gitignore", ".env\n", "init");

    let db = dir.join("state/brot.db");
    let cfg = dir.join("config");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();

    // Seed agent session via hook so hook capture attaches cleanly.
    run_hook(
        &db,
        &cfg,
        &repo_dir,
        "claude-code",
        "session-start",
        &json!({
            "session_id": "agent-ux",
            "cwd": repo_dir,
            "source": "startup"
        }),
    );

    // 1. Ready: validated file owned by agent-ux.
    let f_ready = repo_dir.join("ready.txt");
    std::fs::write(&f_ready, "ok\n").unwrap();
    let reg_ready = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &[
            "object",
            "register",
            f_ready.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-ux")],
    );
    assert_eq!(reg_ready.code, Some(0), "{}", reg_ready.stderr);

    // 2. Not finished: unmerged local branch.
    repo.git(&["switch", "-q", "-c", "feat/ux-wip"]);
    repo.commit("wip.txt", "wip\n", "unmerged work");
    repo.git(&["switch", "-q", "main"]);
    let reg_wip = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &[
            "object",
            "register",
            "feat/ux-wip",
            "--type",
            "branch",
            "--repo",
            repo_dir.to_str().unwrap(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-ux")],
    );
    assert_eq!(reg_wip.code, Some(0), "{}", reg_wip.stderr);

    // 3. Data at risk (worktree with .env) + Blocked (merged branch checked out in that worktree,
    //    which also exercises deduplication of `(blocked by obj_N)` in compact rows!).
    let wt_risk = dir.join("wt-risk");
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/ux-in-wt",
        wt_risk.to_str().unwrap(),
    ]);
    let wt_risk_repo = Repo::at(&dir, &wt_risk);
    let reg_wt = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &[
            "object",
            "register",
            wt_risk.to_str().unwrap(),
            "--type",
            "worktree",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-ux")],
    );
    assert_eq!(reg_wt.code, Some(0), "{}", reg_wt.stderr);
    let wt_id = reg_wt.json()["object"]["id"].as_str().unwrap().to_owned();
    let reg_wt_br = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &[
            "object",
            "register",
            "feat/ux-in-wt",
            "--type",
            "branch",
            "--repo",
            repo_dir.to_str().unwrap(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-ux")],
    );
    assert_eq!(reg_wt_br.code, Some(0), "{}", reg_wt_br.stderr);
    let wt_br_id = reg_wt_br.json()["object"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    wt_risk_repo.commit("wt.txt", "done\n", "wt work");
    repo.git(&["merge", "-q", "--ff-only", "feat/ux-in-wt"]);
    std::fs::write(wt_risk.join(".env"), "SECRET=1\n").unwrap();

    // 4a. Needs review: hook-captured unvalidated temp file (C301 -> K402).
    let tmp_hook_dir =
        std::env::temp_dir().join(format!("brot-p36-dogfood-ux-{}", std::process::id()));
    std::fs::create_dir_all(&tmp_hook_dir).unwrap();
    let f_hook = tmp_hook_dir.join("hook-unvalidated.txt");
    std::fs::write(&f_hook, "check me\n").unwrap();
    run_hook(
        &db,
        &cfg,
        &repo_dir,
        "claude-code",
        "post-tool-use",
        &json!({
            "session_id": "agent-ux",
            "cwd": repo_dir,
            "tool_name": "Write",
            "tool_input": { "file_path": f_hook },
            "tool_response": { "type": "create" }
        }),
    );

    // 4b. Needs review: legacy locally-merged branch with NULL `creation_sha`.
    repo.git(&["switch", "-q", "-c", "feat/ux-legacy-merged"]);
    repo.commit("legacy.txt", "legacy\n", "legacy work");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--ff-only", "feat/ux-legacy-merged"]);
    let reg_legacy = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &[
            "object",
            "register",
            "feat/ux-legacy-merged",
            "--type",
            "branch",
            "--repo",
            repo_dir.to_str().unwrap(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-ux")],
    );
    assert_eq!(reg_legacy.code, Some(0), "{}", reg_legacy.stderr);
    let legacy_id = reg_legacy.json()["object"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let legacy_num: i64 = legacy_id.strip_prefix("obj_").unwrap().parse().unwrap();
    Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE objects SET creation_sha = NULL WHERE id = ?1",
            [legacy_num],
        )
        .unwrap();

    // 5. Blocked (also): default branch `main` (K106).
    let reg_main = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &[
            "object",
            "register",
            "main",
            "--type",
            "branch",
            "--repo",
            repo_dir.to_str().unwrap(),
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-ux")],
    );
    assert_eq!(reg_main.code, Some(0), "{}", reg_main.stderr);

    // 6. Other sessions: file owned by a different live session (`K401`).
    let f_other = dir.join("other-live.txt");
    std::fs::write(&f_other, "mine\n").unwrap();
    let reg_other = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &[
            "object",
            "register",
            f_other.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "live-other-session")],
    );
    assert_eq!(reg_other.code, Some(0), "{}", reg_other.stderr);

    // 7. Pinned: file explicitly marked `keep`.
    let f_keep = dir.join("keep-me.txt");
    std::fs::write(&f_keep, "keep\n").unwrap();
    let reg_keep = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &[
            "object",
            "register",
            f_keep.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-ux")],
    );
    assert_eq!(reg_keep.code, Some(0), "{}", reg_keep.stderr);
    let keep_id = reg_keep.json()["object"]["id"].as_str().unwrap().to_owned();
    let upd_keep = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &["object", "update", &keep_id, "--status", "keep"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-ux")],
    );
    assert_eq!(upd_keep.code, Some(0), "{}", upd_keep.stderr);

    // 8. Quarantined: file cleaned into quarantine.
    let f_q = dir.join("quarantine-file.txt");
    std::fs::write(&f_q, "bye\n").unwrap();
    let reg_q = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &[
            "object",
            "register",
            f_q.to_str().unwrap(),
            "--type",
            "file",
            "--json",
        ],
        &[("CLAUDE_CODE_SESSION_ID", "agent-ux")],
    );
    assert_eq!(reg_q.code, Some(0), "{}", reg_q.stderr);
    let q_id = reg_q.json()["object"]["id"].as_str().unwrap().to_owned();
    let cln_q = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &["object", "clean", &q_id, "--yes"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-ux")],
    );
    assert_eq!(cln_q.code, Some(0), "{}", cln_q.stderr);

    // Verify table output for `brot status --all`.
    let st_tbl = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &["status", "--all"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-ux")],
    );
    assert_eq!(st_tbl.code, Some(0), "{}", st_tbl.stderr);
    let out = &st_tbl.stdout;
    assert!(
        out.contains("Scope: all (--all)"),
        "expected fixed Scope header:\n{out}"
    );
    assert!(
        !out.contains("Scope: all all"),
        "duplicate 'all' must not appear in Scope header:\n{out}"
    );
    for heading in [
        "Ready to sweep (1):",
        "Not finished (1):",
        "Data at risk (1):",
        "Needs review (2):",
        "Blocked (2):",
        "Other sessions (1):",
        "Pinned (1):",
        "Quarantined (1): held for purge — run 'brot quarantine list'",
    ] {
        assert!(out.contains(heading), "missing '{heading}' in:\n{out}");
    }
    // Check that the compact row for `wt_br_id` does not duplicate `blocked by obj_N`.
    let br_row = out
        .lines()
        .find(|l| l.contains(&wt_br_id))
        .unwrap_or_else(|| panic!("missing row for {wt_br_id} in:\n{out}"));
    let needle = format!("blocked by {wt_id}");
    assert_eq!(
        br_row.matches(&needle).count(),
        1,
        "compact row should not duplicate '{needle}': {br_row}"
    );

    // Verify JSON summary and legacy branch classification.
    let st_json = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &["status", "--all", "--json"],
        &[("CLAUDE_CODE_SESSION_ID", "agent-ux")],
    );
    assert_eq!(st_json.code, Some(0), "{}", st_json.stderr);
    let doc = st_json.json();
    assert!(
        doc.get("budget_exceeded").is_none(),
        "budget_exceeded should be omitted when false: {doc}"
    );
    assert_eq!(doc["summary"]["ready"], 1, "{doc}");
    assert_eq!(doc["summary"]["not_finished"], 1, "{doc}");
    assert_eq!(doc["summary"]["data_at_risk"], 1, "{doc}");
    assert_eq!(doc["summary"]["needs_review"], 2, "{doc}");
    assert_eq!(doc["summary"]["blocked"], 2, "{doc}");
    assert_eq!(doc["summary"]["other_sessions"], 1, "{doc}");
    assert_eq!(doc["summary"]["pinned"], 1, "{doc}");
    assert_eq!(doc["summary"]["quarantined"], 1, "{doc}");

    let legacy_item = doc["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == legacy_id)
        .expect("legacy merged branch present");
    assert_eq!(legacy_item["bucket"], "needs-review", "{legacy_item}");
    assert_eq!(
        legacy_item["deciding_check"]["code"], "K104",
        "{legacy_item}"
    );
    let _ = std::fs::remove_dir_all(&tmp_hook_dir);
}

struct HookWorktree {
    repo_dir: PathBuf,
    db: PathBuf,
    cfg: PathBuf,
    wt: PathBuf,
    wt_id: String,
}

fn hook_worktree(dir: &Path) -> HookWorktree {
    let repo_dir = dir.join("repo");
    git(dir, &["init", "-q", "-b", "main", "repo"]);
    let repo = Repo::at(dir, &repo_dir);
    repo.git(&["config", "user.email", "test@example.invalid"]);
    repo.git(&["config", "user.name", "Test"]);
    repo.commit("README.md", "init\n", "init");

    let db = dir.join("state/brot.db");
    let cfg = dir.join("config");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();
    // Hooks never create the database, so seed it before the first hook.
    let seed = run_brot(&db, &cfg, &repo_dir, &["db", "init"], &[]);
    assert_eq!(seed.code, Some(0), "{}", seed.stderr);

    run_hook(
        &db,
        &cfg,
        &repo_dir,
        "claude-code",
        "session-start",
        &json!({ "session_id": "agent-q2", "cwd": repo_dir, "source": "startup" }),
    );
    let wt = dir.join("wt-hint");
    let add_cmd = format!("git worktree add -b feat/hint {}", wt.display());
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "feat/hint",
        wt.to_str().unwrap(),
    ]);
    run_hook(
        &db,
        &cfg,
        &repo_dir,
        "claude-code",
        "post-tool-use",
        &json!({
            "session_id": "agent-q2",
            "cwd": repo_dir,
            "tool_name": "Bash",
            "tool_input": { "command": add_cmd },
            "tool_response": { "stdout": "", "stderr": "", "interrupted": false }
        }),
    );

    let list = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &["object", "list", "--all", "--json"],
        &[],
    );
    assert_eq!(list.code, Some(0), "{}", list.stderr);
    let listed = list.json();
    let objects = listed["objects"]
        .as_array()
        .or(listed.as_array())
        .unwrap()
        .clone();
    let wt_id = objects
        .iter()
        .find(|o| o["type"] == "worktree")
        .and_then(|o| o["id"].as_str())
        .unwrap_or_else(|| panic!("no hook-captured worktree in {listed}"))
        .to_owned();
    HookWorktree {
        repo_dir,
        db,
        cfg,
        wt,
        wt_id,
    }
}

#[test]
fn merge_flow_cache_in_a_merged_hook_worktree() {
    let dir = support::temp_dir("merge-flow-cache");
    let HookWorktree {
        repo_dir,
        db,
        cfg,
        wt,
        wt_id,
    } = hook_worktree(&dir);
    let agent = [("CLAUDE_CODE_SESSION_ID", "agent-q2")];
    Repo::at(&dir, &wt).commit("PROJECTS.md", "# Projects\n", "add project tracker");
    Repo::at(&dir, &repo_dir).git(&["merge", "-q", "--ff-only", "feat/hint"]);
    let name = ".claude/pr-merge-flow.local.md";
    std::fs::write(repo_dir.join(".git/info/exclude"), format!("/{name}\n")).unwrap();
    std::fs::create_dir(wt.join(".claude")).unwrap();
    let prefs = wt.join(name);
    let plan = || {
        run_brot(
            &db,
            &cfg,
            &repo_dir,
            &["object", "clean", &wt_id, "--dry-run", "--json"],
            &agent,
        )
    };
    let status = || {
        run_brot(
            &db,
            &cfg,
            &repo_dir,
            &["status", "--explain", &wt_id, "--json"],
            &agent,
        )
        .json()
    };

    let generated = "---\ndefer-target: PROJECTS.md\n---\n";
    std::fs::write(&prefs, generated).unwrap();
    let ready = status();
    assert_eq!(ready["items"][0]["bucket"], "ready", "{ready}");
    let planned = plan();
    assert_eq!(
        planned.code,
        Some(0),
        "{}{}",
        planned.stdout,
        planned.stderr
    );
    assert_eq!(
        planned.json()["clean"]["objects"][0]["plan"]["ignored"],
        json!([name])
    );

    let edited = "---\ndefer-target: PROJECTS.md\ndelete-branch: true\n---\n";
    std::fs::write(&prefs, edited).unwrap();
    assert_eq!(status()["items"][0]["deciding_check"]["code"], "K301");
    let blocked = plan();
    assert_eq!(blocked.code, Some(5));
    assert!(blocked.stderr.contains("BROT506") || blocked.stdout.contains("BROT506"));
    let sweep = run_brot(&db, &cfg, &repo_dir, &["sweep", "--json"], &agent);
    assert_eq!(sweep.code, Some(0), "{}", sweep.stderr);
    assert_eq!(std::fs::read_to_string(&prefs).unwrap(), edited);

    // Restoring the generated file must also pass the final check at removal.
    std::fs::write(&prefs, generated).unwrap();
    let clean = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &["object", "clean", &wt_id, "--yes", "--json"],
        &agent,
    );
    assert_eq!(clean.code, Some(0), "{}{}", clean.stdout, clean.stderr);
    assert!(!wt.exists());
}

/// A merged worktree that tracks a link to a file outside it is ready, and
/// `brot sweep` archives it with no override. The target is not changed.
#[test]
fn sweep_archives_a_merged_worktree_that_tracks_an_outside_link() {
    use std::os::unix::fs::MetadataExt;

    let dir = support::temp_dir("sweep-outside-link");
    let HookWorktree {
        repo_dir,
        db,
        cfg,
        wt,
        wt_id,
    } = hook_worktree(&dir);
    let agent = [("CLAUDE_CODE_SESSION_ID", "agent-q2")];
    let outside = dir.join("outside.toml");
    std::fs::write(&outside, "keep = true\n").unwrap();
    let seen = || {
        let m = std::fs::symlink_metadata(&outside).unwrap();
        (
            (m.ino(), m.mode(), m.size()),
            (m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()),
            std::fs::read(&outside).unwrap(),
        )
    };
    let before = seen();
    std::os::unix::fs::symlink(&outside, wt.join("config-link")).unwrap();
    let linked = Repo::at(&dir, &wt);
    linked.git(&["add", "config-link"]);
    linked.git(&["commit", "-q", "-m", "track a link"]);
    Repo::at(&dir, &repo_dir).git(&["merge", "-q", "--ff-only", "feat/hint"]);

    let status = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &["status", "--explain", &wt_id, "--json"],
        &agent,
    )
    .json();
    assert_eq!(status["items"][0]["bucket"], "ready", "{status}");
    let k303 = status["items"][0]["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["code"] == "K303")
        .unwrap();
    assert_eq!(k303["state"], "pass", "{k303}");
    assert!(
        k303["evidence"].to_string().contains("config-link -> "),
        "{k303}"
    );

    let sweep = run_brot(&db, &cfg, &repo_dir, &["sweep", "--yes", "--json"], &agent);
    assert_eq!(sweep.code, Some(0), "{}{}", sweep.stdout, sweep.stderr);
    assert!(!wt.exists(), "{}", sweep.stdout);
    assert_eq!(seen(), before);
}

#[test]
fn p36_q2_clean_refusal_names_validate_for_unvalidated_hook_worktree() {
    // A hook-captured worktree whose branch never advanced past `creation_sha` is
    // refused by `object clean` (Q2). The refusal must name the remedy that
    // `status` already names (`brot object validate <id>`), and that remedy must work.
    let dir = support::temp_dir("p36-q2-hint");
    let HookWorktree {
        repo_dir,
        db,
        cfg,
        wt_id,
        ..
    } = hook_worktree(&dir);
    let agent = [("CLAUDE_CODE_SESSION_ID", "agent-q2")];
    let hint = format!("run 'brot object validate {wt_id}'");

    // 1. tip == creation_sha: refused, and the refusal names `validate`.
    let unadvanced = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &["object", "clean", &wt_id, "--dry-run", "--json"],
        &agent,
    );
    let text = format!("{}{}", unadvanced.stdout, unadvanced.stderr);
    assert_eq!(unadvanced.code, Some(5), "{text}");
    assert!(
        text.contains("has not advanced past creation_sha"),
        "{text}"
    );
    assert!(text.contains(&hint), "refusal must name `{hint}`: {text}");

    // 2. Legacy row with no `creation_sha`: refused, and the refusal names `validate`.
    let wt_num: i64 = wt_id.strip_prefix("obj_").unwrap().parse().unwrap();
    Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE objects SET creation_sha = NULL WHERE id = ?1",
            [wt_num],
        )
        .unwrap();
    let legacy = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &["object", "clean", &wt_id, "--dry-run", "--json"],
        &agent,
    );
    let text = format!("{}{}", legacy.stdout, legacy.stderr);
    assert_eq!(legacy.code, Some(5), "{text}");
    assert!(text.contains("no creation_sha recorded"), "{text}");
    assert!(text.contains(&hint), "refusal must name `{hint}`: {text}");

    // 3. The named remedy works: validating the worktree alone lets the dry-run plan it.
    let validate = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &["object", "validate", &wt_id],
        &agent,
    );
    assert_eq!(validate.code, Some(0), "{}", validate.stderr);
    let planned = run_brot(
        &db,
        &cfg,
        &repo_dir,
        &["object", "clean", &wt_id, "--dry-run", "--json"],
        &agent,
    );
    assert_eq!(
        planned.code,
        Some(0),
        "{}{}",
        planned.stdout,
        planned.stderr
    );
}
