//! P02-T03 against the real adapters: `worktree` and `branch` through
//! `SystemFs` and `GitCli` on a throwaway repository.
use crate::support;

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
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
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

    // The clone is deleted: nothing is proven gone (D1); a remote branch
    // may still exist on the server.
    std::fs::remove_dir_all(&wt).unwrap();
    std::fs::remove_dir_all(&repo).unwrap();
    let reg_branch = reg.get("branch").unwrap();
    assert_eq!(
        reg_branch.locate(&fix, &ports).unwrap(),
        Existence::Unknown(format!("the repository {common} is missing")),
        "a missing repository proves nothing (D1)"
    );
    assert_eq!(
        reg_branch.locate(&remote, &ports).unwrap(),
        Existence::Unknown("the local clone is gone; checking the remote needs the network".into())
    );

    // Not-a-repo errors are covered against FakeGit: the temp root here
    // lives under target/, which is itself inside a git work tree.
}

/// P03-T04 `--discover` against real git: linked worktrees (not the
/// primary checkout) and local branches, then the type-level candidates.
#[test]
fn discover_lists_linked_worktrees_and_branches_with_real_git() {
    use bitrot_sanitation_core::ports::GitPort;
    let root = support::temp_dir("git-discover");
    let repo = root.join("x");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    git(&repo, &["branch", "feat"]);
    git(&repo, &["worktree", "add", "-q", "-b", "fix", "../x fix"]);
    let common = repo.join(".git");
    let wt = root.join("x fix");

    assert_eq!(GitCli.linked_worktrees(&common).unwrap(), vec![wt.clone()]);
    assert_eq!(GitCli.linked_worktrees(&repo).unwrap(), vec![wt.clone()]);
    let mut branches = GitCli.local_branches(&common).unwrap();
    branches.sort();
    assert_eq!(
        branches,
        ["refs/heads/feat", "refs/heads/fix", "refs/heads/main"].map(str::to_owned)
    );

    let reg = builtin_registry();
    let ports = Ports {
        fs: &SystemFs,
        git: &GitCli,
    };
    let near = reg
        .get("branch")
        .unwrap()
        .canonicalize(&RawLocator::new("feat", &repo), &ports)
        .unwrap();
    let keys = |key: &str| -> Vec<String> {
        reg.get(key)
            .unwrap()
            .discover(std::slice::from_ref(&near), &ports)
            .into_iter()
            .map(|l| l.unwrap().key)
            .collect()
    };
    let c = common.display();
    assert_eq!(
        keys("worktree"),
        vec![format!("worktree:{}?repo={c}", wt.display())]
    );
    assert_eq!(
        keys("branch"),
        vec![
            format!("branch:{c}#refs/heads/feat"),
            format!("branch:{c}#refs/heads/fix"),
        ],
        "main is checked out in the primary worktree"
    );

    // Deleted without `git worktree remove`: git still lists it, but it
    // is no candidate.
    std::fs::remove_dir_all(&wt).unwrap();
    assert_eq!(GitCli.linked_worktrees(&common).unwrap(), vec![wt.clone()]);
    assert!(keys("worktree").is_empty());
}

mod slow {
    use super::*;

    /// D2: discovering 1,000 branches spawns no git per branch (it took
    /// 10 s when each one was canonicalized).
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn discovering_many_branches_is_fast() {
        let root = support::temp_dir("git-many");
        let repo = root.join("x");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
        let refs: String = (0..1000)
            .map(|i| format!("create refs/heads/b{i:04} HEAD\n"))
            .collect();
        std::fs::write(root.join("refs.txt"), refs).unwrap();
        let out = Command::new("sh")
            .arg("-c")
            .arg("git update-ref --stdin < ../refs.txt")
            .current_dir(&repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let reg = builtin_registry();
        let ports = Ports {
            fs: &SystemFs,
            git: &GitCli,
        };
        let near = reg
            .get("branch")
            .unwrap()
            .canonicalize(&RawLocator::new("main", &repo), &ports)
            .unwrap();
        let start = std::time::Instant::now();
        let found = reg.get("branch").unwrap().discover(&[near], &ports);
        let took = start.elapsed();
        assert_eq!(found.len(), 1000);
        assert!(found.iter().all(Result::is_ok));
        assert!(took < std::time::Duration::from_secs(3), "took {took:?}");
    }
}
