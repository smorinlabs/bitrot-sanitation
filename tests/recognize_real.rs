//! P04 review R2 against real git: only a linked worktree's root passes the
//! recognizer's worktree filter; a submodule checkout and a
//! `--separate-git-dir` primary checkout, which also hold a `.git` file,
//! do not.
#![cfg(unix)]
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
mod support;

use std::path::Path;
use std::process::Command;

use bitrot_sanitation::adapters::{HookGit, SystemFs};
use bitrot_sanitation_core::ports::Ports;
use bitrot_sanitation_core::recognize::{
    CommandCall, Exclusions, filter_candidates, recognize_command,
};
use bitrot_sanitation_core::types::builtin_registry;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=brot-test",
            "-c",
            "user.email=brot@example.invalid",
            "-c",
            "protocol.file.allow=always",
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
fn only_a_linked_worktree_root_is_a_worktree() {
    let root = std::fs::canonicalize(support::temp_dir("recognize-real")).unwrap();
    let lib = root.join("lib");
    std::fs::create_dir(&lib).unwrap();
    git(&lib, &["init", "-q", "-b", "main"]);
    git(&lib, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let repo = root.join("demo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    git(
        &repo,
        &[
            "submodule",
            "add",
            "-q",
            lib.to_str().unwrap(),
            "vendor/lib",
        ],
    );
    git(&repo, &["worktree", "add", "-q", "-b", "x-fix", "wt/x-fix"]);
    let sep = root.join("sep");
    std::fs::create_dir(root.join("store")).unwrap();
    git(
        &root,
        &["init", "-q", "--separate-git-dir", "store/sep.git", "sep"],
    );

    let command = format!(
        "git worktree add vendor/lib; git worktree add wt/x-fix; git worktree add {}",
        sep.display()
    );
    let call = CommandCall {
        command: &command,
        cwd: Some(&repo),
        stdout: None,
        failed: false,
        home: None,
        git_env: false,
    };
    let candidates = recognize_command(&call, &[]).candidates;
    assert_eq!(candidates.len(), 3);
    let git = HookGit::default();
    let ports = Ports {
        fs: &SystemFs,
        git: &git,
    };
    let f = filter_candidates(
        candidates,
        &builtin_registry(),
        &ports,
        &Exclusions::new(None, &[]),
    );
    let accepted: Vec<&str> = f.accepted.iter().map(|a| a.locator.key.as_str()).collect();
    assert_eq!(
        accepted,
        [format!(
            "worktree:{}?repo={}",
            repo.join("wt/x-fix").display(),
            repo.join(".git").display()
        )]
    );
    let rejected: Vec<(&str, &str)> = f
        .rejected
        .iter()
        .map(|r| (r.candidate.raw.input.as_str(), r.reason.as_str()))
        .collect();
    assert_eq!(rejected.len(), 2, "{rejected:?}");
    for (input, reason) in rejected {
        assert!(
            reason.contains("not a linked worktree"),
            "{input}: {reason}"
        );
    }
}
