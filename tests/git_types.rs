//! P02-T03 against the real adapters: `worktree` and `branch` through
//! `SystemFs` and `GitCli` on a throwaway repository.
mod support;

use std::path::Path;
use std::process::Command;

use bitrot_sanitation::adapters::{GitCli, SystemFs};
use bitrot_sanitation_core::ports::Ports;
use bitrot_sanitation_core::types::{Existence, Locator, RawLocator, builtin_registry};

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
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn worktree_and_branch_canonicalize_and_locate_with_real_git() {
    let root = support::temp_dir("git");
    let repo = root.join("x");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    git(
        &repo,
        &["remote", "add", "origin", "https://example.invalid/o/x.git"],
    );
    git(&repo, &["worktree", "add", "-q", "-b", "fix", "../x-fix"]);
    std::fs::create_dir(root.join("x-fix/sub")).unwrap();

    let reg = builtin_registry();
    let ports = Ports {
        fs: &SystemFs,
        git: &GitCli,
    };
    let canon = |key: &str, raw: &RawLocator| -> Locator {
        reg.get(key).unwrap().canonicalize(raw, &ports).unwrap()
    };
    let locate = |key: &str, loc: &Locator| reg.get(key).unwrap().locate(loc, &ports).unwrap();
    let common = format!("{}/.git", repo.display());
    let wt = root.join("x-fix");

    let from_sub = canon("worktree", &RawLocator::new("sub", &wt));
    assert_eq!(
        from_sub.key,
        format!("worktree:{}?repo={common}", wt.display())
    );
    assert_eq!(canon("worktree", &RawLocator::new(".", &wt)), from_sub);
    assert_eq!(locate("worktree", &from_sub), Existence::Exists);

    let fix = canon("branch", &RawLocator::new("fix", wt.join("sub")));
    assert_eq!(fix.key, format!("branch:{common}#refs/heads/fix"));
    assert_eq!(
        canon("branch", &RawLocator::new("refs/heads/fix", &repo)),
        fix
    );
    assert_eq!(locate("branch", &fix), Existence::Exists);

    let gone = canon("branch", &RawLocator::new("never", &repo));
    assert_eq!(locate("branch", &gone), Existence::Gone);

    let mut remote = RawLocator::new("main", &repo);
    remote.remote = Some("origin".into());
    let remote = canon("branch", &remote);
    assert_eq!(
        remote.key,
        format!("branch:{common}#refs/heads/main@origin=https://example.invalid/o/x.git")
    );
    assert!(matches!(locate("branch", &remote), Existence::Unknown(_)));

    git(
        &repo,
        &[
            "remote",
            "add",
            "tok",
            "https://user:ghp_SECRET@example.invalid/o/x.git",
        ],
    );
    let mut tok = RawLocator::new("main", &repo);
    tok.remote = Some("tok".into());
    let tok = canon("branch", &tok);
    assert_eq!(
        tok.key,
        format!("branch:{common}#refs/heads/main@tok=https://example.invalid/o/x.git")
    );
    assert!(!format!("{tok:?}").contains("SECRET"));

    // The clone is deleted: its local branches are gone; a remote branch
    // may still exist on the server.
    std::fs::remove_dir_all(&wt).unwrap();
    std::fs::remove_dir_all(&repo).unwrap();
    let reg_branch = reg.get("branch").unwrap();
    assert_eq!(reg_branch.locate(&fix, &ports).unwrap(), Existence::Gone);
    assert_eq!(
        reg_branch.locate(&remote, &ports).unwrap(),
        Existence::Unknown("the local clone is gone; checking the remote needs the network".into())
    );

    // Not-a-repo errors are covered against FakeGit: the temp root here
    // lives under target/, which is itself inside a git work tree.
}
