//! The hook's production adapters (P04-T03): `SystemProcesses` against this
//! test's own child process, `HarnessRecords` against a scratch OpenCode
//! database, and `HookGit` answering exactly as `GitCli` does.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::support;

use std::path::Path;
use std::process::{Command, Stdio};

use bitrot_sanitation::adapters::{GitCli, HarnessRecords, HookGit, SystemProcesses};
use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::ports::{GitPort, HarnessRecordsPort, ProcessPort};

#[test]
fn a_child_process_names_its_parent_and_command() {
    let mut child = Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let info = SystemProcesses
        .info(i64::from(child.id()))
        .unwrap()
        .expect("the child is running");
    assert_eq!(info.ppid, i64::from(std::process::id()));
    assert!(info.command.ends_with("sleep"), "{info:?}");
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(SystemProcesses.info(i64::from(child.id())).unwrap(), None);
    assert!(SystemProcesses.info(0).is_err());
    assert!(SystemProcesses.parent().is_some());
}

#[test]
fn the_opencode_fork_parent_is_read_from_session_v2_only() {
    let dir = support::temp_dir("opencode-db");
    let db = dir.join("opencode.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, fork_session_id TEXT);
         INSERT INTO session_v2 VALUES ('ses_ORIG', NULL, NULL);
         INSERT INTO session_v2 VALUES ('ses_FORK', NULL, 'ses_ORIG');
         INSERT INTO session_v2 VALUES ('ses_EMPTY', NULL, '');",
    )
    .unwrap();
    drop(conn);
    let records = HarnessRecords {
        opencode_db: Some(db.clone()),
        ..HarnessRecords::default()
    };
    let fork = |h, id| records.forked_from(h, id).unwrap();
    assert_eq!(
        fork(Harness::OpenCode, "ses_FORK").as_deref(),
        Some("ses_ORIG")
    );
    assert_eq!(fork(Harness::OpenCode, "ses_ORIG"), None);
    assert_eq!(fork(Harness::OpenCode, "ses_EMPTY"), None);
    assert_eq!(fork(Harness::OpenCode, "ses_MISSING"), None);
    assert_eq!(
        fork(Harness::ClaudeCode, "ses_FORK"),
        None,
        "no other reader"
    );

    let missing = HarnessRecords {
        opencode_db: Some(dir.join("absent.db")),
        ..HarnessRecords::default()
    };
    assert_eq!(
        missing.forked_from(Harness::OpenCode, "ses_FORK").unwrap(),
        None
    );

    let other = dir.join("other.db");
    rusqlite::Connection::open(&other)
        .unwrap()
        .execute_batch("CREATE TABLE t (x)")
        .unwrap();
    let wrong = HarnessRecords {
        opencode_db: Some(other),
        ..HarnessRecords::default()
    };
    assert!(wrong.forked_from(Harness::OpenCode, "ses_FORK").is_err());
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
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
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

#[test]
fn hook_git_answers_as_git_cli_does() {
    let root = support::temp_dir("hook-git");
    let repo = root.join("x");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    git(&repo, &["worktree", "add", "-q", "-b", "fix", "../x-fix"]);
    std::fs::create_dir(root.join("x-fix/sub")).unwrap();
    git(&root, &["init", "-q", "--bare", "bare.git"]);

    let hook = HookGit::default();
    for path in [
        repo.clone(),
        root.join("x-fix"),
        root.join("x-fix/sub"),
        repo.join(".git"),
        root.join("bare.git"),
        root.to_path_buf(),
    ] {
        // Twice, so the second answer comes from the cache.
        for _ in 0..2 {
            let same = |a: std::io::Result<std::path::PathBuf>,
                        b: std::io::Result<std::path::PathBuf>| {
                assert_eq!(a.ok(), b.ok(), "{}", path.display());
            };
            same(hook.toplevel(&path), GitCli.toplevel(&path));
            same(hook.common_dir(&path), GitCli.common_dir(&path));
            same(hook.git_dir(&path), GitCli.git_dir(&path));
        }
    }
    assert!(hook.ref_exists(&repo, "refs/heads/fix").unwrap());
}
