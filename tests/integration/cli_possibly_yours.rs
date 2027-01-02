//! `brot status` and `brot session report` ask a session about unregistered
//! worktrees and branches that were created while one of its commands ran
//! (P54, FR-STAT-3), through the real binary and the real `git`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::support::brot::Sandbox;
use crate::support::repo::git_cmd;

fn git(cwd: &Path, args: &[&str]) {
    let out = git_cmd(cwd).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn new_repo(sb: &Sandbox, name: &str) -> PathBuf {
    let dir = sb.dir.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    git(&dir, &["commit", "-q", "--allow-empty", "-m", "one"]);
    dir
}

/// A committed repository that `brot` knows because someone else registered
/// one of its branches.
fn known_repo(sb: &Sandbox) -> PathBuf {
    let dir = new_repo(sb, "app");
    git(&dir, &["branch", "known"]);
    sb.cmd(&["object", "register", "--type", "branch", "--repo"])
        .args([dir.to_str().unwrap(), "known"])
        .env("CLAUDE_CODE_SESSION_ID", "someone-else")
        .assert()
        .success();
    dir
}

fn hook(sb: &Sandbox, event: &str, name: &str, session: &str, extra: &Value) {
    let mut p = json!({
        "session_id": session,
        "cwd": sb.dir,
        "hook_event_name": name,
        "tool_name": "Bash",
        "tool_input": {"command": "sh spinoff.sh"},
    });
    for (k, v) in extra.as_object().unwrap() {
        p[k] = v.clone();
    }
    let out = sb
        .cmd(&["hook", "claude-code", event])
        .write_stdin(p.to_string())
        .assert()
        .success();
    assert!(!String::from_utf8_lossy(&out.get_output().stdout).contains("deny"));
}

fn start(sb: &Sandbox, session: &str) {
    hook(
        sb,
        "session-start",
        "SessionStart",
        session,
        &json!({"source": "startup"}),
    );
}

fn begin(sb: &Sandbox, session: &str) {
    hook(sb, "pre-tool", "PreToolUse", session, &json!({}));
}

fn end(sb: &Sandbox, session: &str) {
    hook(
        sb,
        "post-tool-use",
        "PostToolUse",
        session,
        &json!({"tool_response": {"stdout": "", "stderr": "", "interrupted": false}}),
    );
}

/// Longer than Git's whole-second times, for what must not match.
fn pause() {
    std::thread::sleep(Duration::from_millis(1100));
}

/// A script that makes a worktree and its branch, as an agent would run it.
fn run_script(sb: &Sandbox, repo: &Path, name: &str) -> PathBuf {
    let wt = sb.dir.join(format!("wt-{name}"));
    let script = sb.dir.join("spinoff.sh");
    std::fs::write(
        &script,
        "git -C \"$1\" worktree add -q -b \"$2\" \"$3\" main\n",
    )
    .unwrap();
    let out = git_cmd(repo);
    let mut cmd = std::process::Command::new("sh");
    for (k, v) in out.get_envs() {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
    let out = cmd
        .arg(&script)
        .arg(repo)
        .arg(name)
        .arg(&wt)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    wt
}

fn run(sb: &Sandbox, session: &str, args: &[&str]) -> Value {
    let out = sb
        .cmd(args)
        .args(["--offline", "-o", "json"])
        .env("CLAUDE_CODE_SESSION_ID", session)
        .assert()
        .success();
    serde_json::from_slice(&out.get_output().stdout).unwrap()
}

/// The `(type, last part of the locator)` of each item that `status` lists.
fn asked(sb: &Sandbox, session: &str) -> Vec<(String, String)> {
    let doc = run(sb, session, &["status"]);
    assert_eq!(doc.get("possibly_yours_incomplete"), None, "{doc}");
    doc.get("possibly_yours")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|i| {
            let locator = i["locator"].as_str().unwrap();
            let short = locator.split("?repo=").next().unwrap();
            (
                i["type"].as_str().unwrap().to_owned(),
                short.rsplit('/').next().unwrap().to_owned(),
            )
        })
        .collect()
}

fn pair(name: &str) -> Vec<(String, String)> {
    vec![
        ("branch".to_owned(), name.to_owned()),
        ("worktree".to_owned(), format!("wt-{name}")),
    ]
}

fn files(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            files(&p, out);
        } else {
            let body = std::fs::read(&p).unwrap();
            out.push((p, body));
        }
    }
}

/// The database and its write-ahead log. The `-shm` file is a lock area that
/// readers also use.
fn database(dir: &Path, out: &mut Vec<(PathBuf, Vec<u8>)>) {
    let mut all = Vec::new();
    files(dir, &mut all);
    all.retain(|(p, body)| !p.to_string_lossy().ends_with("-shm") && !body.is_empty());
    assert!(!all.is_empty());
    out.extend(all);
}

/// The case of issue #95: the session has no object in the repository, and
/// runs outside it.
#[test]
fn what_a_script_created_is_listed_and_its_commands_register_it() {
    let sb = Sandbox::new("possibly-script");
    let repo = known_repo(&sb);
    start(&sb, "c1");
    begin(&sb, "c1");
    let wt = run_script(&sb, &repo, "fix");
    end(&sb, "c1");

    let data = sb.db.parent().unwrap();
    let mut before = Vec::new();
    files(&repo, &mut before);
    database(data, &mut before);
    let objects = |sb: &Sandbox| {
        let out = sb
            .cmd(&["object", "list", "--all", "-o", "json"])
            .assert()
            .success();
        let doc: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        doc["objects"].as_array().unwrap().len()
    };
    let had = objects(&sb);

    assert_eq!(asked(&sb, "c1"), pair("fix"));
    let report = run(&sb, "c1", &["session", "report"]);
    let items = report["status"]["possibly_yours"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{report}");
    assert!(items[0]["created_at"].as_str().unwrap().starts_with("20"));

    for args in [&["status"][..], &["session", "report"]] {
        let out = sb
            .cmd(args)
            .env("CLAUDE_CODE_SESSION_ID", "c1")
            .assert()
            .success();
        let text = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
        assert!(text.contains("Possibly yours (2):"), "{text}");
        assert!(
            text.contains("register only what your own command created"),
            "{text}"
        );
        assert!(!text.contains("0 outstanding objects in scope"), "{text}");
    }

    assert_eq!(objects(&sb), had, "nothing is registered");
    let mut after = Vec::new();
    files(&repo, &mut after);
    database(data, &mut after);
    assert!(
        before == after,
        "the repository and the database are the same"
    );

    for item in items {
        let argv = shell_words::split(item["register"].as_str().unwrap()).unwrap();
        assert_eq!(argv[0], "brot");
        sb.cmd(&[])
            .args(&argv[1..])
            .env("CLAUDE_CODE_SESSION_ID", "c1")
            .assert()
            .success();
    }
    assert_eq!(asked(&sb, "c1"), []);
    let doc = run(&sb, "c1", &["status"]);
    assert_eq!(doc["items"].as_array().unwrap().len(), 2, "{doc}");
    assert!(wt.is_dir());
}

/// A repository without any object is searched when the session works in it,
/// from the main checkout or from the new worktree.
#[test]
fn a_repository_that_brot_does_not_know_is_searched_from_inside() {
    let sb = Sandbox::new("possibly-cwd");
    // The first registration creates the database; a hook never does.
    known_repo(&sb);
    let repo = new_repo(&sb, "unknown");
    start(&sb, "c1");
    begin(&sb, "c1");
    let wt = run_script(&sb, &repo, "fix");
    end(&sb, "c1");
    assert_eq!(asked(&sb, "c1"), [], "from outside");
    for cwd in [&repo, &wt] {
        let out = sb
            .cmd_in(Some(cwd))
            .args(["status", "--offline", "-o", "json"])
            .env("CLAUDE_CODE_SESSION_ID", "c1")
            .assert()
            .success();
        let doc: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        let items = doc["possibly_yours"]
            .as_array()
            .unwrap_or_else(|| panic!("{cwd:?} {doc}"));
        assert_eq!(items.len(), 2, "{doc}");
        assert_eq!(doc.get("possibly_yours_incomplete"), None, "{doc}");
    }
}

#[test]
fn every_session_whose_command_ran_is_asked_and_no_other() {
    let sb = Sandbox::new("possibly-overlap");
    let repo = known_repo(&sb);
    for s in ["c1", "c2", "c3"] {
        start(&sb, s);
    }
    begin(&sb, "c3");
    end(&sb, "c3");
    pause();
    begin(&sb, "c1");
    begin(&sb, "c2");
    run_script(&sb, &repo, "fix");
    end(&sb, "c2");
    end(&sb, "c1");

    assert_eq!(asked(&sb, "c1"), pair("fix"));
    assert_eq!(asked(&sb, "c2"), pair("fix"));
    assert_eq!(asked(&sb, "c3"), []);
    // A session that no hook reported has no commands to compare.
    assert_eq!(asked(&sb, "c4"), []);
}

#[test]
fn what_was_made_between_commands_is_not_listed() {
    let sb = Sandbox::new("possibly-between");
    let repo = known_repo(&sb);
    start(&sb, "c1");
    begin(&sb, "c1");
    end(&sb, "c1");
    pause();
    run_script(&sb, &repo, "by-hand");
    pause();
    begin(&sb, "c1");
    end(&sb, "c1");
    assert_eq!(asked(&sb, "c1"), []);
}

/// A subagent is usually gone when its parent writes the report.
#[test]
fn a_session_is_asked_about_its_subagents_commands() {
    let sb = Sandbox::new("possibly-subagent");
    let repo = known_repo(&sb);
    start(&sb, "c1");
    let agent = json!({"agent_id": "sub-1", "agent_type": "Explore"});
    hook(&sb, "subagent-start", "SubagentStart", "c1", &agent);
    hook(&sb, "pre-tool", "PreToolUse", "c1", &agent);
    run_script(&sb, &repo, "fix");
    let mut done = agent.clone();
    done["tool_response"] = json!({"stdout": "", "stderr": "", "interrupted": false});
    hook(&sb, "post-tool-use", "PostToolUse", "c1", &done);
    hook(&sb, "subagent-stop", "SubagentStop", "c1", &agent);
    assert_eq!(asked(&sb, "c1"), pair("fix"));
}

/// The list is for the calling session's own report.
#[test]
fn other_scopes_have_no_list() {
    let sb = Sandbox::new("possibly-scopes");
    let repo = known_repo(&sb);
    start(&sb, "c1");
    begin(&sb, "c1");
    run_script(&sb, &repo, "fix");
    end(&sb, "c1");
    for args in [
        vec!["status", "--all"],
        vec!["status", "--repo", repo.to_str().unwrap()],
        vec!["status", "--session", "claude-code:c1"],
        vec!["status", "--explain", "obj_1"],
        vec!["sweep", "--dry-run"],
    ] {
        let doc = run(&sb, "c1", &args);
        assert_eq!(doc.get("possibly_yours"), None, "{args:?}: {doc}");
    }
}

#[test]
fn a_branch_without_a_creation_entry_and_a_removed_worktree_are_left_out() {
    let sb = Sandbox::new("possibly-missing");
    let repo = known_repo(&sb);
    start(&sb, "c1");
    begin(&sb, "c1");
    run_script(&sb, &repo, "fix");
    let gone = run_script(&sb, &repo, "gone");
    git(&repo, &["branch", "old-name"]);
    git(&repo, &["branch", "-m", "old-name", "new-name"]);
    git(&repo, &["branch", "expired"]);
    end(&sb, "c1");
    std::fs::remove_dir_all(gone).unwrap();
    std::fs::write(repo.join(".git/logs/refs/heads/expired"), "").unwrap();
    std::fs::remove_file(repo.join(".git/logs/refs/heads/gone")).unwrap();

    let names: Vec<String> = asked(&sb, "c1").into_iter().map(|(_, n)| n).collect();
    assert_eq!(names, ["fix", "new-name", "wt-fix"]);
}

/// One odd entry hides neither the other items nor itself.
#[test]
fn one_unreadable_entry_does_not_hide_the_others() {
    let sb = Sandbox::new("possibly-entry");
    let repo = known_repo(&sb);
    start(&sb, "c1");
    begin(&sb, "c1");
    run_script(&sb, &repo, "fix");
    // macOS Finder writes such files.
    std::fs::write(repo.join(".git/worktrees/.DS_Store"), "x").unwrap();
    end(&sb, "c1");
    assert_eq!(asked(&sb, "c1"), pair("fix"));

    let bad = repo.join(".git/worktrees/wt-fix/gitdir");
    std::fs::remove_file(&bad).unwrap();
    std::fs::create_dir(&bad).unwrap();
    begin(&sb, "c1");
    run_script(&sb, &repo, "two");
    end(&sb, "c1");
    let doc = run(&sb, "c1", &["status"]);
    let listed = doc["possibly_yours"].to_string();
    assert!(listed.contains("wt-two?repo="), "{doc}");
    assert!(
        doc["possibly_yours_incomplete"][0]
            .as_str()
            .is_some_and(|p| p.contains("wt-fix")),
        "{doc}"
    );
}

/// The reftable format keeps reflogs in files only Git reads.
#[test]
fn a_reftable_repository_is_reported() {
    let sb = Sandbox::new("possibly-reftable");
    let repo = known_repo(&sb);
    start(&sb, "c1");
    begin(&sb, "c1");
    end(&sb, "c1");
    std::fs::create_dir(repo.join(".git/reftable")).unwrap();
    let doc = run(&sb, "c1", &["status"]);
    assert!(
        doc["possibly_yours_incomplete"][0]
            .as_str()
            .is_some_and(|p| p.contains("reftable")),
        "{doc}"
    );
}

/// What could not be read is said, not shown as nothing found.
#[test]
#[cfg(unix)]
fn an_unreadable_repository_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    let sb = Sandbox::new("possibly-unreadable");
    let repo = known_repo(&sb);
    start(&sb, "c1");
    begin(&sb, "c1");
    run_script(&sb, &repo, "fix");
    end(&sb, "c1");
    let dir = repo.join(".git/worktrees");
    let chmod = |mode| {
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let mut cmd = sb.cmd(&["status", "--offline", "-o", "json"]);
    cmd.env("CLAUDE_CODE_SESSION_ID", "c1");
    chmod(0o000);
    let out = cmd.output();
    chmod(0o755);
    let out = out.unwrap();
    assert!(out.status.success());
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        doc["possibly_yours_incomplete"].as_array().map(Vec::len),
        Some(1),
        "{doc}"
    );
    assert_eq!(doc["possibly_yours"].as_array().unwrap().len(), 1, "{doc}");
}
