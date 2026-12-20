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

struct GhRemoteFixture {
    _root: PathBuf,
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

    // 1. Pushed branch with OPEN PR -> Data at risk (K201), never swept!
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
    assert_eq!(open_item["bucket"], "data-at-risk");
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
    // - feat/open-pr: skipped (data-at-risk, because merged_pr_json is for feat/hook-merged; open-pr has different SHA -> unmerged/data-at-risk!)
    // - feat/hook-merged: SWEPT automatically with backup-ref!
    // - tmp-hook.txt: SKIPPED (needs-validation)!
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
    assert_eq!(file_item["bucket"], "needs-validation", "{file_item}");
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
    assert_eq!(st_prot.json()["items"][0]["deciding_check"]["code"], "K206");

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
    assert_eq!(
        st_rules.json()["items"][0]["deciding_check"]["code"],
        "K206"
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
        sw_refused.stderr.contains("--on-behalf-of user --yes"),
        "{}",
        sw_refused.stderr
    );
    assert!(
        f.exists(),
        "file must not be cleaned when confirm-batch refuses"
    );

    // Policy `confirm-each`: non-TTY agent stays report-only (exit 2) even with `--on-behalf-of user --yes`.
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

    // Back to `confirm-batch` + `--on-behalf-of user --yes`: succeeds and quarantines `cleanme.txt`!
    std::fs::write(
        brot_cfg_dir.join("brot_config.toml"),
        "[clean]\npolicy = \"confirm-batch\"\n",
    )
    .unwrap();
    let sw_ok = run_brot(
        &db,
        &cfg,
        &dir,
        &["sweep", "--on-behalf-of", "user", "--yes", "--json"],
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
    let init = run_brot(&db, &cfg, &fx.repo.path, &["object", "list", "--all"], &[]);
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
    assert_eq!(st_rel.json()["items"][0]["bucket"], "data-at-risk");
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
    assert_eq!(st_fork.json()["items"][0]["bucket"], "data-at-risk");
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
