//! P05-TS11 (worktree checks, design §6.2) on real git, at type level: the
//! real `check`, `plan_clean` and `execute` through the real adapters.
mod support;
#[path = "worktree_support/mod.rs"]
mod wts;

mod slow {
    use std::path::Path;

    use bitrot_sanitation_core::clean::{End, RefusalKey};

    use super::wts::{
        GitVersionOnFailure, Host, Repo, World, commit_all, git, git_try, tree, write,
    };

    fn keys(w: &World, wt: &Path) -> Vec<RefusalKey> {
        w.check(&w.locator(wt)).expect("the check runs").keys()
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_an_untracked_file_refuses_even_with_show_untracked_files_no() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts11-untracked");
        let wt = repo.worktree("topic");
        git(&repo.main, &["config", "status.showUntrackedFiles", "no"]);
        write(&wt, "u.txt", "x\n");
        let w = World::default();
        let c = w.check(&w.locator(&wt)).unwrap();
        assert_eq!(c.keys(), [RefusalKey::DirtyTree]);
        assert_eq!(c.refusals[0].evidence, ["u.txt"]);
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_a_locked_worktree_refuses_and_cannot_be_overridden() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts11-locked");
        let wt = repo.worktree("topic");
        git(&repo.main, &["worktree", "lock", wt.to_str().unwrap()]);
        let w = World::default();
        assert_eq!(keys(&w, &wt), [RefusalKey::Locked]);
        let c = w.clean(&w.locator(&wt), &[RefusalKey::Locked], &Host::default());
        assert_eq!(c.refused, [RefusalKey::Locked]);
        assert!(repo.lists(&wt));
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_submodules_and_their_unpushed_commits() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts11-sub");
        let w = World::default();
        // All pushed: only `submodules`.
        let wt = repo.worktree("topic");
        let sub = repo.add_submodule(&wt);
        assert_eq!(keys(&w, &wt), [RefusalKey::Submodules]);
        // A commit on a side branch only, and one the remote holds only
        // under a tag; the superproject stays clean and pushed.
        git(&sub, &["switch", "-q", "-c", "side"]);
        let side = commit_all(&sub, "side");
        git(&sub, &["switch", "-q", "-c", "tagged"]);
        let tagged = commit_all(&sub, "tagged");
        git(&sub, &["tag", "t1"]);
        git(&sub, &["push", "-q", "origin", "t1"]);
        git(&sub, &["switch", "-q", "--detach", "main"]);
        git(
            &sub,
            &[
                "checkout",
                "-q",
                &git(&wt, &["ls-tree", "HEAD", "sub", "--format=%(objectname)"]),
            ],
        );
        let loc = w.locator(&wt);
        let c = w.check(&loc).unwrap();
        assert_eq!(
            c.keys(),
            [RefusalKey::Submodules, RefusalKey::SubmoduleUnpushedCommits]
        );
        let plan = w.plan(&loc).unwrap();
        for sha in [&side, &tagged] {
            assert!(
                plan.lists
                    .submodule_commits
                    .contains(&format!("sub: {sha}")),
                "{sha}"
            );
        }
        // Only `submodules` named: still refused.
        let only = w.clean(&loc, &[RefusalKey::Submodules], &Host::default());
        assert_eq!(only.refused, [RefusalKey::SubmoduleUnpushedCommits]);
        // Both named: removed; the repeat raised both again.
        let both = [RefusalKey::Submodules, RefusalKey::SubmoduleUnpushedCommits];
        let host = Host::default();
        let out = w.clean(&loc, &both, &host).outcome();
        assert_eq!(out.end, Some(End::Cleaned));
        assert!(host.calls().contains(&"reverify".to_owned()));
        assert!(!repo.lists(&wt));
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_hidden_index_bits_refuse_and_a_sparse_checkout_passes() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts11-hidden");
        let w = World::default();
        let wt = repo.worktree("skip");
        git(&wt, &["update-index", "--skip-worktree", "a.txt"]);
        assert_eq!(keys(&w, &wt), [RefusalKey::HiddenChanges]);
        let wt = repo.worktree("assume");
        git(&wt, &["update-index", "--assume-unchanged", "a.txt"]);
        assert_eq!(keys(&w, &wt), [RefusalKey::HiddenChanges]);
        let wt = repo.worktree("sparse");
        write(&wt, "dir1/x.txt", "x\n");
        commit_all(&wt, "dir1");
        git(&wt, &["push", "-q"]);
        git(&wt, &["sparse-checkout", "set", "--no-cone", "/dir1/"]);
        assert!(!wt.join("a.txt").exists());
        assert!(keys(&w, &wt).is_empty());
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_an_unborn_head_refuses_with_unborn_head() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts11-unborn");
        let wt = repo.root.join("orphan");
        git(
            &repo.main,
            &[
                "worktree",
                "add",
                "-q",
                "--orphan",
                "-b",
                "orphan",
                wt.to_str().unwrap(),
            ],
        );
        let w = World::default();
        assert!(keys(&w, &wt).contains(&RefusalKey::UnbornHead));
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_a_paused_rebase_with_autostash_and_each_operation_file_refuse() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts11-op");
        let w = World::default();
        let wt = repo.worktree("topic");
        commit_all(&wt, "second");
        git(&wt, &["push", "-q"]);
        write(&wt, "topic.txt", "dirty for the autostash\n");
        let editor = r#"f() { printf 'break\n' | cat - "$1" > "$1.n" && mv "$1.n" "$1"; }; f"#;
        let out = super::wts::git_cmd(&wt)
            .env("GIT_SEQUENCE_EDITOR", editor)
            .args(["rebase", "-q", "-i", "--autostash", "HEAD~1"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let entry = repo.entry(&wt);
        let autostash = std::fs::read_to_string(entry.join("rebase-merge/autostash")).unwrap();
        let c = w.clean(&w.locator(&wt), &[], &Host::default());
        assert!(
            c.refused.contains(&RefusalKey::OperationInProgress),
            "{:?}",
            c.refused
        );
        assert!(RefusalKey::OperationInProgress.never_overridable());
        assert!(
            git_try(&wt, &["cat-file", "-e", autostash.trim()])
                .status
                .success()
        );
        for name in [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "BISECT_LOG",
            "MERGE_AUTOSTASH",
        ] {
            let wt = repo.worktree(&format!("op-{}", name.to_lowercase()));
            std::fs::write(repo.entry(&wt).join(name), "x\n").unwrap();
            assert_eq!(keys(&w, &wt), [RefusalKey::OperationInProgress], "{name}");
        }
        let wt = repo.worktree("op-sequencer");
        std::fs::create_dir(repo.entry(&wt).join("sequencer")).unwrap();
        assert_eq!(keys(&w, &wt), [RefusalKey::OperationInProgress]);
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_ignored_files_raise_nothing_are_listed_and_are_deleted() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts11-ignored");
        let wt = repo.worktree("topic");
        write(&wt, ".env", "SECRET=1\n");
        write(&wt, "build/out.o", "x\n");
        let w = World::default();
        let loc = w.locator(&wt);
        assert!(w.check(&loc).unwrap().passes());
        let c = w.clean(&loc, &[], &Host::default());
        assert_eq!(c.plan.lists.ignored, [".env", "build/"]);
        assert!(c.plan.lists.dirty.is_empty());
        c.outcome();
        assert!(!wt.exists());
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_unpushed_commits_refuse_and_with_the_override_the_branch_keeps_them() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts11-unpushed");
        let wt = repo.worktree("topic");
        let local = commit_all(&wt, "local only");
        let w = World::default();
        let loc = w.locator(&wt);
        let c = w.check(&loc).unwrap();
        assert_eq!(c.keys(), [RefusalKey::UnpushedCommits]);
        assert_eq!(c.refusals[0].evidence, std::slice::from_ref(&local));
        let host = Host::default();
        let out = w
            .clean(&loc, &[RefusalKey::UnpushedCommits], &host)
            .outcome();
        assert!(out.detail.to_string().contains("\"force\":false"));
        assert!(!host.calls().contains(&"reverify".to_owned()));
        assert_eq!(git(&repo.main, &["rev-parse", "topic"]), local);
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_a_detached_head_on_a_stale_tracking_ref_is_pinned_by_the_backup_ref() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts11-stale-origin");
        let topic = repo.worktree("topic");
        let sha = git(&topic, &["rev-parse", "HEAD"]);
        git(&topic, &["switch", "-q", "--detach"]);
        git(&repo.main, &["branch", "-q", "-D", "topic"]);
        // Another clone deletes the branch on the remote; main's
        // `origin/topic` is now stale.
        git(&repo.root, &["clone", "-q", "origin.git", "other"]);
        git(
            &repo.root.join("other"),
            &["push", "-q", "origin", "--delete", "topic"],
        );
        let w = World::default();
        let loc = w.locator(&topic);
        assert!(w.check(&loc).unwrap().passes());
        w.clean(&loc, &[], &Host::default()).outcome();
        git(&repo.main, &["fetch", "-q", "--prune"]);
        git(&repo.main, &["reflog", "expire", "--expire=now", "--all"]);
        git(&repo.main, &["gc", "-q", "--prune=now"]);
        assert_eq!(git(&repo.main, &["rev-parse", "refs/brot/backup/7/1"]), sha);
        assert!(
            git_try(&repo.main, &["cat-file", "-e", &sha])
                .status
                .success()
        );
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_a_private_ref_on_no_other_ref_resolves_from_its_backup_after_gc() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts11-private");
        let wt = repo.worktree("topic");
        let saved = commit_all(&wt, "saved only");
        git(&wt, &["update-ref", "refs/worktree/saved", "HEAD"]);
        git(&wt, &["reset", "-q", "--hard", "HEAD~1"]);
        let w = World::default();
        w.clean(&w.locator(&wt), &[], &Host::default()).outcome();
        git(&repo.main, &["reflog", "expire", "--expire=now", "--all"]);
        git(&repo.main, &["gc", "-q", "--prune=now"]);
        let backup = "refs/brot/backup/7/1.private/worktree/saved";
        assert_eq!(git(&repo.main, &["rev-parse", backup]), saved);
        assert!(
            git_try(&repo.main, &["cat-file", "-e", &saved])
                .status
                .success()
        );
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_no_other_worktree_metadata_changes() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts11-others");
        let wt = repo.worktree("topic");
        let other = repo.worktree("other");
        let entry = repo.entry(&other);
        let before = (tree(&entry), std::fs::read(entry.join("HEAD")).unwrap());
        let w = World::default();
        w.clean(&w.locator(&wt), &[], &Host::default()).outcome();
        assert_eq!(
            (tree(&entry), std::fs::read(entry.join("HEAD")).unwrap()),
            before
        );
        assert!(repo.lists(&other));
    }
}
