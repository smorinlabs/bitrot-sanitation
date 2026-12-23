//! P05-TS25 (worktree removal, end to end on real git), the two `git
//! worktree remove` lines of P05-TS14, and the worktree lines of P05-TS27,
//! at type level: the real `check`, `plan_clean` and `execute` through the
//! real adapters, with a test host in place of the pipeline (lane D owns
//! the claim, the walk compare of step 10b and the status writes).
use crate::support;
use crate::wts;

mod slow {
    use std::path::Path;

    use bitrot_sanitation_core::ErrorCode;
    use bitrot_sanitation_core::clean::{Checkpoint, End, RefusalKey};

    use super::wts::{
        GitVersionOnFailure, Host, Repo, World, commit_all, git, git_try, tree, write,
    };

    fn resolves(repo: &Repo, rev: &str) -> bool {
        git_try(&repo.main, &["rev-parse", "--verify", "--quiet", rev])
            .status
            .success()
    }

    fn removed(repo: &Repo, wt: &Path) {
        assert!(!repo.lists(wt), "git still lists {}", wt.display());
        assert!(!wt.exists(), "{} survived", wt.display());
    }

    /// The effects run in the §6.2 order; without `--force` no repeat.
    #[test]
    #[ignore = "slow"]
    fn ts25_effects_run_in_the_design_order() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-order");
        let wt = repo.worktree("topic");
        let w = World::default();
        let loc = w.locator(&wt);
        let host = Host::default();
        let out = w.clean(&loc, &[], &host).outcome();
        assert_eq!(out.end, Some(End::Cleaned));
        assert_eq!(
            host.calls(),
            [
                "checkpoint:after-ref-transaction",
                "mark:EffectStarted",
                "checkpoint:after-effect-started",
                "checkpoint:after-effect",
            ]
        );
        // With `--force` selected: the repeat between the two.
        let wt = repo.worktree("dirty");
        write(&wt, "u.txt", "untracked\n");
        let loc = w.locator(&wt);
        let host = Host::default();
        w.clean(&loc, &[RefusalKey::DirtyTree], &host).outcome();
        assert_eq!(
            host.calls()[..3],
            [
                "checkpoint:after-ref-transaction",
                "reverify",
                "mark:EffectStarted"
            ]
        );
        removed(&repo, &wt);
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_a_branch_worktree_and_a_detached_one_end_cleaned_with_the_backup_ref() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-both");
        let w = World::default();
        for wt in [repo.worktree("topic"), repo.detached("det", "main")] {
            let head = git(&wt, &["rev-parse", "HEAD"]);
            let before = repo.entries().len();
            let loc = w.locator(&wt);
            let out = w.clean(&loc, &[], &Host::default()).outcome();
            assert_eq!(out.end, Some(End::Cleaned));
            assert!(out.exit.is_none());
            removed(&repo, &wt);
            assert_eq!(repo.entries().len(), before - 1);
            let backups = git(
                &repo.main,
                &[
                    "for-each-ref",
                    "--format=%(refname) %(objectname)",
                    "refs/brot/backup/7",
                ],
            );
            assert!(backups.lines().any(|l| l.ends_with(&head)), "{backups}");
        }
        assert!(resolves(&repo, "refs/brot/backup/7/1"));
        assert!(resolves(&repo, "refs/brot/backup/7/2"));
        assert!(resolves(&repo, "topic"), "the branch is kept");
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_ts14_an_untracked_file_created_after_10b_git_refuses_and_nothing_is_deleted() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-late");
        let wt = repo.worktree("topic");
        let w = World::default();
        let loc = w.locator(&wt);
        let host = Host::default();
        let late = wt.clone();
        host.at(Checkpoint::AfterEffectStarted, move || {
            write(&late, "late.txt", "late\n");
        });
        let e = w.clean(&loc, &[], &host).failure();
        assert_eq!(e.error.code, ErrorCode::ExternalTool);
        assert!(!e.keep_claim, "released");
        assert!(e.error.message.contains("modified or untracked"), "{e:?}");
        assert!(repo.lists(&wt));
        assert!(wt.join("late.txt").exists() && wt.join("topic.txt").exists());
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_a_commit_made_after_the_backup_refs_is_still_on_the_branch() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-commit");
        let wt = repo.worktree("topic");
        let w = World::default();
        let loc = w.locator(&wt);
        let host = Host::default();
        let d = wt.clone();
        host.at(Checkpoint::AfterRefTransaction, move || {
            write(&d, "later.txt", "x\n");
            commit_all(&d, "later");
        });
        w.clean(&loc, &[], &host).outcome();
        removed(&repo, &wt);
        let msg = git(&repo.main, &["log", "-1", "--format=%s", "topic"]);
        assert_eq!(msg, "later");
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_head_moved_between_10b_and_the_backup_transaction_refuses_with_brot509() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-moved");
        let wt = repo.worktree("topic");
        let w = World::default();
        let loc = w.locator(&wt);
        let refs_before = repo.refs();
        let host = Host::default();
        let d = wt.clone();
        host.before_execute(move || {
            commit_all(&d, "moved");
        });
        let e = w.clean(&loc, &[], &host).failure();
        assert_eq!(e.error.code, ErrorCode::TargetChanged);
        assert!(repo.lists(&wt));
        let refs_after = repo.refs();
        assert!(
            refs_after.iter().all(|r| !r.starts_with("refs/brot/")),
            "nothing created"
        );
        assert_eq!(refs_after.len(), refs_before.len());
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_under_a_cleared_dirty_tree_a_file_created_before_the_repeat_refuses() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-repeat");
        let wt = repo.worktree("topic");
        write(&wt, "u.txt", "listed\n");
        let w = World::default();
        let loc = w.locator(&wt);
        let host = Host::default();
        let d = wt.clone();
        host.before_reverify(move || write(&d, "new.txt", "after the plan\n"));
        let e = w.clean(&loc, &[RefusalKey::DirtyTree], &host).failure();
        assert_eq!(e.error.code, ErrorCode::TargetChanged);
        assert!(wt.join("new.txt").exists() && repo.lists(&wt));
        // Otherwise the listed files are deleted.
        std::fs::remove_file(wt.join("new.txt")).unwrap();
        let loc = w.locator(&wt);
        let c = w.clean(&loc, &[RefusalKey::DirtyTree], &Host::default());
        assert_eq!(c.plan.lists.dirty, ["u.txt"]);
        let out = c.outcome();
        assert_eq!(out.end, Some(End::Cleaned));
        removed(&repo, &wt);
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_under_a_cleared_submodules_the_worktree_is_removed_with_one_force() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-sub");
        let wt = repo.worktree("topic");
        repo.add_submodule(&wt);
        let w = World::default();
        let loc = w.locator(&wt);
        assert_eq!(w.check(&loc).unwrap().keys(), [RefusalKey::Submodules]);
        let host = Host::default();
        let out = w.clean(&loc, &[RefusalKey::Submodules], &host).outcome();
        let detail = out.detail.to_string();
        assert!(detail.contains("\"force\":true"), "{detail}");
        assert_eq!(host.calls().iter().filter(|c| *c == "reverify").count(), 1);
        removed(&repo, &wt);
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_a_commit_before_the_repeat_drops_force_and_runs_the_plain_command() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-drop");
        let wt = repo.worktree("topic");
        write(&wt, "topic.txt", "modified\n");
        let w = World::default();
        let loc = w.locator(&wt);
        let host = Host::default();
        let d = wt.clone();
        host.before_reverify(move || {
            commit_all(&d, "commit the modified file");
        });
        let cleared = [RefusalKey::DirtyTree, RefusalKey::UnpushedCommits];
        let out = w.clean(&loc, &cleared, &host).outcome();
        let detail = out.detail.to_string();
        assert!(detail.contains("\"force\":false"), "{detail}");
        removed(&repo, &wt);
        assert_eq!(
            git(&repo.main, &["log", "-1", "--format=%s", "topic"]),
            "commit the modified file"
        );
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_an_unrelated_worktree_with_a_broken_linking_file_is_unchanged() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-other");
        let wt = repo.worktree("topic");
        let other = repo.worktree("other");
        let other_entry = repo.entry(&other);
        std::fs::write(other.join(".git"), "gitdir: /nonexistent/broken\n").unwrap();
        let entry_before: Vec<_> = tree(&other_entry);
        let w = World::default();
        let loc = w.locator(&wt);
        w.clean(&loc, &[], &Host::default()).outcome();
        removed(&repo, &wt);
        assert_eq!(
            std::fs::read_to_string(other.join(".git")).unwrap(),
            "gitdir: /nonexistent/broken\n"
        );
        assert_eq!(tree(&other_entry), entry_before);
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_the_printed_command_brings_the_worktree_back_at_the_backed_up_commit() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-restore");
        let w = World::default();
        for wt in [repo.worktree("topic"), repo.detached("det", "main")] {
            let head = git(&wt, &["rev-parse", "HEAD"]);
            let loc = w.locator(&wt);
            let c = w.clean(&loc, &[], &Host::default());
            let cmd = c
                .plan
                .lists
                .restore_command
                .clone()
                .expect("a restore command");
            c.outcome();
            removed(&repo, &wt);
            let ok = std::process::Command::new("sh")
                .arg("-c")
                .arg(&cmd)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .status()
                .unwrap()
                .success();
            assert!(ok, "{cmd}");
            assert_eq!(git(&wt, &["rev-parse", "HEAD"]), head, "{cmd}");
        }
    }

    // --- stale entries --------------------------------------------------

    /// A worktree with a private ref, then its directory moved away by
    /// hand (git still lists it). Returns the locator taken while present.
    fn stale(
        repo: &Repo,
        name: &str,
    ) -> (std::path::PathBuf, bitrot_sanitation_core::types::Locator) {
        let wt = repo.worktree(name);
        git(&wt, &["update-ref", "refs/worktree/saved", "HEAD"]);
        let loc = World::default().locator(&wt);
        std::fs::rename(&wt, repo.root.join(format!("{name}.away")))
            .expect("move the worktree away");
        (wt, loc)
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_a_stale_entry_is_cleaned_by_dropping_it_after_its_refs_are_backed_up() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-stale");
        let (wt, loc) = stale(&repo, "topic");
        let entry = repo.common().join("worktrees/topic");
        std::fs::create_dir(entry.join("modules")).unwrap();
        let head = git(&entry, &["rev-parse", "HEAD"]);
        let w = World::default();
        let check = w.check(&loc).unwrap();
        assert!(check.passes() && check.stale_entry, "{check:?}");
        let c = w.clean(&loc, &[], &Host::default());
        assert!(c.plan.roots[0].must_be_absent);
        let out = c.outcome();
        assert_eq!(out.end, Some(End::Cleaned));
        assert!(!repo.lists(&wt) && !entry.exists());
        assert_eq!(
            git(&repo.main, &["rev-parse", "refs/brot/backup/7/1"]),
            head
        );
        assert_eq!(
            git(
                &repo.main,
                &["rev-parse", "refs/brot/backup/7/1.private/worktree/saved"]
            ),
            head
        );
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_a_stale_entry_with_submodule_repositories_refuses_and_nothing_changes() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-stale-sub");
        let wt = repo.worktree("topic");
        repo.add_submodule(&wt);
        let w = World::default();
        let loc = w.locator(&wt);
        std::fs::rename(&wt, repo.root.join("topic.away")).unwrap();
        let entry = repo.common().join("worktrees/topic");
        let before = tree(&entry);
        let check = w.check(&loc).unwrap();
        assert_eq!(check.keys(), [RefusalKey::Submodules]);
        let m = &check.refusals[0].message;
        assert!(m.contains("no override clears"), "{m}");
        assert!(
            m.contains(&format!("git worktree remove {}", wt.display())),
            "{m}"
        );
        assert!(m.contains("git worktree prune"), "{m}");
        let c = w.clean(&loc, &[RefusalKey::Submodules], &Host::default());
        assert_eq!(c.refused, [RefusalKey::Submodules], "clears nothing here");
        assert!(c.result.is_none());
        assert!(repo.lists(&wt));
        assert_eq!(tree(&entry), before);
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_a_stale_entry_whose_modules_is_a_file_refuses_and_an_empty_one_passes() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-modules");
        let (_wt, loc) = stale(&repo, "topic");
        let entry = repo.common().join("worktrees/topic");
        std::fs::write(entry.join("modules"), "").unwrap();
        let w = World::default();
        assert_eq!(w.check(&loc).unwrap().keys(), [RefusalKey::Submodules]);
        std::fs::remove_file(entry.join("modules")).unwrap();
        std::os::unix::fs::symlink(&repo.origin, entry.join("modules")).unwrap();
        assert_eq!(w.check(&loc).unwrap().keys(), [RefusalKey::Submodules]);
        std::fs::remove_file(entry.join("modules")).unwrap();
        std::fs::create_dir(entry.join("modules")).unwrap();
        assert!(w.check(&loc).unwrap().passes());
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_a_stale_entry_with_staged_changes_refuses_with_dirty_tree_and_clears_without_force() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-staged");
        let wt = repo.worktree("topic");
        write(&wt, "staged.txt", "new\n");
        write(&wt, "topic.txt", "changed\n");
        git(&wt, &["add", "staged.txt", "topic.txt"]);
        let w = World::default();
        let loc = w.locator(&wt);
        std::fs::rename(&wt, repo.root.join("topic.away")).unwrap();
        let check = w.check(&loc).unwrap();
        assert_eq!(check.keys(), [RefusalKey::DirtyTree]);
        assert_eq!(check.refusals[0].evidence, ["A staged.txt", "M topic.txt"]);
        let host = Host::default();
        let c = w.clean(&loc, &[RefusalKey::DirtyTree], &host);
        assert_eq!(c.plan.lists.staged, ["A staged.txt", "M topic.txt"]);
        let out = c.outcome();
        assert!(out.detail.to_string().contains("\"force\":false"));
        assert!(!host.calls().contains(&"reverify".to_owned()));
        assert!(!repo.lists(&wt));
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_an_index_that_equals_head_raises_nothing_and_a_failing_diff_index_stops() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-index");
        let (_wt, loc) = stale(&repo, "topic");
        let w = World::default();
        assert!(w.check(&loc).unwrap().passes());
        std::fs::write(repo.common().join("worktrees/topic/index"), "garbage").unwrap();
        assert_eq!(w.check(&loc).unwrap_err().code, ErrorCode::ExternalTool);
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_a_stale_entry_with_a_paused_rebase_or_a_lock_refuses_and_cannot_be_overridden() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-stale-op");
        let (wt, loc) = stale(&repo, "topic");
        let entry = repo.common().join("worktrees/topic");
        std::fs::create_dir(entry.join("rebase-merge")).unwrap();
        std::fs::write(entry.join("rebase-merge/autostash"), "x").unwrap();
        let w = World::default();
        assert_eq!(
            w.check(&loc).unwrap().keys(),
            [RefusalKey::OperationInProgress]
        );
        std::fs::remove_dir_all(entry.join("rebase-merge")).unwrap();
        git(&repo.main, &["worktree", "lock", wt.to_str().unwrap()]);
        let c = w.clean(&loc, &[RefusalKey::Locked], &Host::default());
        assert_eq!(c.refused, [RefusalKey::Locked]);
        assert!(repo.lists(&wt));
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_ts27_a_stale_entry_reflog_and_files_raise_nothing_and_are_gone_after() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-reflog");
        let (_wt, loc) = stale(&repo, "topic");
        let entry = repo.common().join("worktrees/topic");
        std::fs::write(entry.join("ORIG_HEAD"), "x").unwrap();
        std::fs::write(entry.join("COMMIT_EDITMSG"), "x").unwrap();
        assert!(entry.join("logs/HEAD").exists());
        let w = World::default();
        w.clean(&loc, &[], &Host::default()).outcome();
        assert!(!entry.exists(), "the owner-accepted loss of §9.6");
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_a_change_to_the_entry_after_stage_4_is_seen_by_the_repeat() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-race");
        let (_wt, loc) = stale(&repo, "topic");
        let entry = repo.common().join("worktrees/topic");
        let w = World::default();
        assert!(w.check(&loc).unwrap().passes());
        // A file staged into the entry's index through GIT_DIR.
        let scratch = repo.root.join("scratch");
        std::fs::create_dir(&scratch).unwrap();
        write(&scratch, "s.txt", "staged\n");
        let mut add = super::wts::git_cmd(&scratch);
        add.env("GIT_DIR", &entry)
            .env("GIT_WORK_TREE", &scratch)
            .args(["add", "s.txt"]);
        assert!(add.status().unwrap().success());
        assert_eq!(w.check(&loc).unwrap().keys(), [RefusalKey::DirtyTree]);
        // A `modules/` that gains an entry.
        std::fs::create_dir_all(entry.join("modules/x")).unwrap();
        assert!(
            w.check(&loc)
                .unwrap()
                .keys()
                .contains(&RefusalKey::Submodules)
        );
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_a_directory_back_at_the_path_refuses_with_brot509_and_survives() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts25-back");
        let (wt, loc) = stale(&repo, "topic");
        let w = World::default();
        let host = Host::default();
        let (away, back) = (repo.root.join("topic.away"), wt.clone());
        write(&away, ".env", "SECRET=1\n");
        host.before_execute(move || std::fs::rename(&away, &back).unwrap());
        let e = w.clean(&loc, &[], &host).failure();
        assert_eq!(e.error.code, ErrorCode::TargetChanged);
        assert!(wt.join(".env").exists());
        assert!(repo.lists(&wt));
    }

    // --- P05-TS14 ----------------------------------------------------------

    #[test]
    #[ignore = "slow"]
    fn ts14_git_exits_non_zero_after_dropping_the_entry_cleaned_with_the_leftover() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts14-0500");
        let wt = repo.worktree("topic");
        write(&wt, "build/out.o", "ignored\n");
        let build = wt.join("build");
        let set = |mode| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&build, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        set(0o500);
        let w = World::default();
        let loc = w.locator(&wt);
        let result = w.clean(&loc, &[], &Host::default()).outcome();
        set(0o700);
        assert_eq!(result.end, Some(End::Cleaned));
        let e = result.exit.expect("exits with BROT103 after 10d");
        assert_eq!(e.code, ErrorCode::ExternalTool);
        assert!(e.message.contains("left over"), "{e:?}");
        assert!(
            result
                .detail
                .to_string()
                .contains(&wt.display().to_string())
        );
        let detail = result.detail.to_string();
        assert!(detail.contains("refs/brot/backup/7/1"), "{detail}");
        assert!(!repo.lists(&wt));
        assert!(wt.exists());
    }

    // --- P05-TS27, worktree lines -------------------------------------------

    #[test]
    #[ignore = "slow"]
    fn ts27_under_a_cleared_dirty_tree_a_file_created_after_the_repeat_is_deleted() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts27-force");
        let wt = repo.worktree("topic");
        write(&wt, "u.txt", "listed\n");
        let w = World::default();
        let loc = w.locator(&wt);
        let host = Host::default();
        let d = wt.clone();
        host.at(Checkpoint::AfterEffectStarted, move || {
            write(&d, "late.txt", "x\n")
        });
        w.clean(&loc, &[RefusalKey::DirtyTree], &host).outcome();
        removed(&repo, &wt);
    }

    #[test]
    #[ignore = "slow"]
    fn ts27_an_ignored_file_created_after_10b_is_deleted_with_the_worktree() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts27-ignored");
        let wt = repo.worktree("topic");
        let w = World::default();
        let loc = w.locator(&wt);
        let host = Host::default();
        let d = wt.clone();
        host.at(Checkpoint::AfterEffectStarted, move || {
            write(&d, ".env", "late\n")
        });
        w.clean(&loc, &[], &host).outcome();
        removed(&repo, &wt);
    }

    #[test]
    #[ignore = "slow"]
    fn ts27_a_commit_on_a_detached_head_after_the_backup_is_on_no_ref_after() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts27-detached");
        let wt = repo.detached("det", "main");
        let w = World::default();
        let loc = w.locator(&wt);
        let host = Host::default();
        let d = wt.clone();
        let sha = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let s = std::sync::Arc::clone(&sha);
        host.at(Checkpoint::AfterRefTransaction, move || {
            *s.lock().unwrap() = commit_all(&d, "after the backup");
        });
        w.clean(&loc, &[], &host).outcome();
        removed(&repo, &wt);
        let sha = sha.lock().unwrap().clone();
        let containing = git(&repo.main, &["for-each-ref", "--contains", &sha]);
        assert!(containing.is_empty(), "owner-accepted loss: {containing}");
    }

    #[test]
    #[ignore = "slow"]
    fn ts27_a_commit_only_the_worktree_reflog_held_is_unreachable_after() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts27-reflog");
        // Detached: a branch's reflog (`logs/refs/heads/..`, shared) would
        // hold the commit too; the worktree's HEAD reflog alone must.
        let wt = repo.detached("det", "main");
        let lost = commit_all(&wt, "only in the reflog");
        git(&wt, &["reset", "-q", "--hard", "HEAD~1"]);
        let w = World::default();
        let loc = w.locator(&wt);
        w.clean(&loc, &[], &Host::default()).outcome();
        removed(&repo, &wt);
        let reachable = git(&repo.main, &["rev-list", "--all", "--reflog"]);
        assert!(!reachable.contains(&lost), "owner-accepted loss");
    }

    /// P05-TS25: the same refusal for each case of the two final
    /// confirmations, the entry and `modules/` unchanged; the paused
    /// rebase's autostash still resolves afterwards.
    #[test]
    #[ignore = "slow"]
    fn ts25_a_stale_entry_whose_submodule_holds_unpushed_staged_or_paused_work_refuses() {
        let _v = GitVersionOnFailure;
        for case in ["unpushed", "staged", "paused"] {
            let repo = Repo::new(&format!("ts25-p12-{case}"));
            let wt = repo.worktree("topic");
            let sub = repo.add_submodule(&wt);
            let mut autostash = None;
            match case {
                "unpushed" => {
                    commit_all(&sub, "on no remote");
                }
                "staged" => {
                    write(&sub, "staged.txt", "x\n");
                    git(&sub, &["add", "staged.txt"]);
                }
                _ => autostash = Some(repo.pause_rebase_with_autostash(&sub, "s.txt")),
            }
            let w = World::default();
            let loc = w.locator(&wt);
            std::fs::rename(&wt, repo.root.join("away")).unwrap();
            let entry = repo.common().join("worktrees/topic");
            let before = tree(&entry);
            let c = w.clean(&loc, &[RefusalKey::Submodules], &Host::default());
            assert_eq!(c.refused, [RefusalKey::Submodules], "{case}");
            assert!(c.result.is_none());
            assert_eq!(tree(&entry), before, "{case}");
            if let Some(sha) = autostash {
                let sub_git = entry.join("modules/sub");
                let out = super::wts::git_cmd(&repo.root)
                    .arg(format!("--git-dir={}", sub_git.display()))
                    // Its `core.worktree` names the removed directory.
                    .arg(format!("--work-tree={}", repo.root.display()))
                    .args(["cat-file", "-e", &sha])
                    .status()
                    .unwrap();
                assert!(out.success(), "the autostash still resolves");
            }
        }
    }

    /// P15-TS02 (closes P05-TS27 line 7): in a live worktree, a submodule
    /// paused in `git rebase -i --autostash` raises `operation-in-progress`
    /// beside `submodules`, which no override clears; under the named
    /// `submodules` override nothing is removed and the autostash commit
    /// still resolves.
    #[test]
    #[ignore = "slow"]
    fn p15_a_live_submodule_autostash_refuses_with_operation_in_progress() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts27-sub-autostash");
        let wt = repo.worktree("topic");
        let sub = repo.add_submodule(&wt);
        let sha = repo.pause_rebase_with_autostash(&sub, "s.txt");
        let sub_git = repo.entry(&wt).join("modules/sub");
        let w = World::default();
        let loc = w.locator(&wt);
        let check = w.check(&loc).unwrap();
        assert_eq!(
            check.keys(),
            [RefusalKey::OperationInProgress, RefusalKey::Submodules]
        );
        assert!(
            check.refusals[0].message.contains("submodule sub "),
            "{:?}",
            check.refusals[0]
        );
        let entry_before = tree(&repo.entry(&wt));
        let c = w.clean(&loc, &[RefusalKey::Submodules], &Host::default());
        assert_eq!(c.refused, [RefusalKey::OperationInProgress]);
        assert!(c.result.is_none());
        assert!(repo.lists(&wt) && wt.is_dir());
        assert_eq!(tree(&repo.entry(&wt)), entry_before);
        assert!(sub_git.join("rebase-merge/autostash").is_file());
        assert!(
            git_try(&sub, &["cat-file", "-e", &sha]).status.success(),
            "the autostash {sha} still resolves"
        );
    }

    /// P15 review M1: the submodule repository has a linked worktree of its
    /// own, paused in `git rebase -i --autostash`; its state lives under
    /// `<entry>/modules/sub/worktrees/<x>/`. Under `--override
    /// BROT504:submodules` the clean stops with a `BROT504` error no
    /// override clears; nothing changes and the autostash still resolves.
    #[test]
    #[ignore = "slow"]
    fn p15_a_submodule_repository_with_a_paused_linked_worktree_refuses() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("p15-sub-wt");
        let wt = repo.worktree("topic");
        let sub = repo.add_submodule(&wt);
        let libwt = repo.root.join("libwt");
        git(
            &sub,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                libwt.to_str().unwrap(),
                "HEAD",
            ],
        );
        let sha = repo.pause_rebase_with_autostash(&libwt, "s.txt");
        let w = World::default();
        let loc = w.locator(&wt);
        let entry_before = tree(&repo.entry(&wt));
        let c = w.clean(&loc, &[RefusalKey::Submodules], &Host::default());
        let e = c.stopped.expect("stopped at stage 4");
        assert_eq!(e.code, ErrorCode::TypeCheckRefused, "{e:?}");
        assert!(e.message.contains("BROT504:submodules"), "{e:?}");
        assert!(e.message.contains("no override clears"), "{e:?}");
        assert!(e.message.contains(libwt.to_str().unwrap()), "{e:?}");
        assert!(e.message.contains("a rebase with an autostash"), "{e:?}");
        assert!(c.result.is_none());
        assert!(repo.lists(&wt) && wt.is_dir());
        assert_eq!(tree(&repo.entry(&wt)), entry_before);
        assert!(
            git_try(&libwt, &["cat-file", "-e", &sha]).status.success(),
            "the autostash {sha} still resolves"
        );
    }

    // --- review B1 and M2: a hidden submodule repository -------------------

    /// A worktree whose initialized submodule `sub` holds a commit on no
    /// remote, then is no longer checked out: by `git submodule deinit -f`,
    /// or by switching to a commit without it and removing `sub/`.
    /// Returns the worktree, the submodule repository and the commit.
    fn hidden_submodule(
        repo: &Repo,
        name: &str,
        deinit: bool,
    ) -> (std::path::PathBuf, std::path::PathBuf, String) {
        let wt = repo.worktree(name);
        let before_sub = git(&wt, &["rev-parse", "HEAD"]);
        let sub = repo.add_submodule(&wt);
        let unpushed = commit_all(&sub, "unpushed in the submodule");
        let modules = repo.entry(&wt).join("modules/sub");
        if deinit {
            git(&wt, &["submodule", "deinit", "-q", "-f", "sub"]);
        } else {
            let _ = git_try(&wt, &["checkout", "-q", "--detach", &before_sub]);
            std::fs::remove_dir_all(wt.join("sub")).expect("remove sub/");
        }
        assert!(
            modules.join("HEAD").exists(),
            "the repository stays under the entry"
        );
        (wt, modules, unpushed)
    }

    fn still_has(modules: &Path, root: &Path, sha: &str) -> bool {
        super::wts::git_cmd(root)
            .arg(format!("--git-dir={}", modules.display()))
            .arg(format!("--work-tree={}", root.display()))
            .args(["cat-file", "-e", sha])
            .status()
            .expect("git runs")
            .success()
    }

    #[test]
    #[ignore = "slow"]
    fn b1_a_hidden_submodule_repository_refuses_even_with_dirty_tree_cleared() {
        let _v = GitVersionOnFailure;
        for deinit in [true, false] {
            let repo = Repo::new(if deinit { "b1-deinit" } else { "b1-switch" });
            let (wt, modules, sha) = hidden_submodule(&repo, "topic", deinit);
            write(&wt, "scratch.txt", "untracked\n");
            let w = World::default();
            let loc = w.locator(&wt);
            let refs = repo.refs();
            let c = w.clean(&loc, &[RefusalKey::DirtyTree], &Host::default());
            let e = c.stopped.expect("stopped at stage 4");
            assert_eq!(e.code, ErrorCode::TypeCheckRefused, "{e:?}");
            assert!(e.message.contains("BROT504:submodules"), "{e:?}");
            assert!(e.message.contains("no override clears"), "{e:?}");
            assert!(c.result.is_none());
            assert_eq!(repo.refs(), refs, "no backup ref");
            assert!(repo.lists(&wt) && wt.join("scratch.txt").exists());
            assert!(still_has(&modules, &repo.root, &sha), "deinit={deinit}");
        }
    }

    #[test]
    #[ignore = "slow"]
    fn m2_a_hidden_submodule_repository_with_a_clean_tree_refuses_at_stage_4() {
        let _v = GitVersionOnFailure;
        for deinit in [true, false] {
            let repo = Repo::new(if deinit { "m2-deinit" } else { "m2-switch" });
            let (wt, modules, sha) = hidden_submodule(&repo, "topic", deinit);
            let w = World::default();
            let loc = w.locator(&wt);
            let refs = repo.refs();
            let c = w.clean(&loc, &[RefusalKey::Submodules], &Host::default());
            assert!(c.stopped.is_some(), "deinit={deinit}");
            assert_eq!(repo.refs(), refs, "no backup ref written");
            assert!(repo.lists(&wt));
            assert!(still_has(&modules, &repo.root, &sha));
        }
    }

    #[test]
    #[ignore = "slow"]
    fn b1_a_submodule_that_was_never_initialized_passes() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("b1-uninit");
        let wt = repo.worktree("topic");
        repo.add_submodule(&wt);
        git(&repo.main, &["fetch", "-q", "origin"]);
        let fresh = repo.root.join("fresh");
        git(
            &repo.main,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                fresh.to_str().unwrap(),
                "origin/topic",
            ],
        );
        assert!(git(&fresh, &["ls-files", "--stage", "sub"]).starts_with("160000"));
        let w = World::default();
        let loc = w.locator(&fresh);
        assert!(w.check(&loc).unwrap().passes());
        w.clean(&loc, &[], &Host::default()).outcome();
        removed(&repo, &fresh);
    }

    // --- review B2: a private ref created after the plan --------------------

    #[test]
    #[ignore = "slow"]
    fn b2_a_private_ref_created_after_the_plan_refuses_with_brot509() {
        let _v = GitVersionOnFailure;
        for stale in [false, true] {
            let repo = Repo::new(if stale { "b2-stale" } else { "b2-live" });
            let wt = repo.worktree("topic");
            let w = World::default();
            let loc = w.locator(&wt);
            let entry = repo.entry(&wt);
            let late = git(
                &wt,
                &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "late"],
            );
            if stale {
                std::fs::rename(&wt, repo.root.join("away")).unwrap();
            }
            let host = Host::default();
            let (dir, sha) = (entry.clone(), late.clone());
            host.before_execute(move || {
                git(&dir, &["update-ref", "refs/worktree/late", &sha]);
            });
            let e = w.clean(&loc, &[], &host).failure();
            assert_eq!(e.error.code, ErrorCode::TargetChanged, "{e:?}");
            assert!(e.error.message.contains("refs/worktree/late"), "{e:?}");
            assert!(repo.lists(&wt), "the worktree stays");
            assert_eq!(git(&entry, &["rev-parse", "refs/worktree/late"]), late);
            assert!(repo.refs().iter().all(|r| !r.starts_with("refs/brot/")));
        }
    }

    // --- review M1: another spelling of the path ----------------------------

    /// On a case-insensitive volume (this Mac's), a worktree added as
    /// `…/trees/wtb` in a directory `Trees`: brot stores `…/Trees/wtb`.
    #[test]
    #[ignore = "slow"]
    fn m1_a_worktree_listed_under_another_spelling_is_found_live_and_hand_deleted() {
        use bitrot_sanitation::fs::SystemFsAt;
        use bitrot_sanitation::git_run::GitRunner;
        use bitrot_sanitation_core::clean::git::{Listing, worktree_listing};
        let _v = GitVersionOnFailure;
        let repo = Repo::new("m1-case");
        std::fs::create_dir(repo.root.join("Trees")).unwrap();
        if !repo.root.join("trees").exists() {
            eprintln!("skipped: the volume is case-sensitive");
            return;
        }
        let typed = repo.root.join("trees/wtb");
        git(
            &repo.main,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wtb",
                typed.to_str().unwrap(),
            ],
        );
        let w = World::default();
        let loc = w.locator(&typed);
        let stored = std::path::PathBuf::from(loc.fields["path"].clone());
        assert!(stored.ends_with("Trees/wtb"), "{}", stored.display());
        let listing = || worktree_listing(&repo.common(), &stored, &GitRunner, &SystemFsAt::new());
        assert!(matches!(listing(), Listing::Listed));
        assert!(w.check(&loc).unwrap().passes());
        // Hand-deleted: still listed, and its stale-entry plan works.
        std::fs::rename(&stored, repo.root.join("wtb.away")).unwrap();
        assert!(matches!(listing(), Listing::Listed));
        let c = w.check(&loc).unwrap();
        assert!(c.stale_entry && c.passes(), "{c:?}");
        w.clean(&loc, &[], &Host::default()).outcome();
        assert!(matches!(listing(), Listing::NotListed));
    }

    /// P05 review B2 through the real binary, with the reviewer's timing
    /// device: a pass-through `git` on `PATH` creates `refs/worktree/late`
    /// after brot's second listing of the private refs (the plan's). The
    /// clean refuses with `BROT509`; the worktree and the ref stay.
    #[test]
    #[ignore = "slow"]
    fn b2_through_the_binary_a_private_ref_created_after_the_plan_refuses() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("b2-binary");
        let wt = repo.worktree("topic");
        let late = git(
            &wt,
            &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "late"],
        );
        let real = String::from_utf8(
            std::process::Command::new("sh")
                .args(["-c", "command -v git"])
                .output()
                .expect("sh runs")
                .stdout,
        )
        .expect("utf-8");
        let bin = repo.root.join("bin");
        std::fs::create_dir(&bin).unwrap();
        let count = repo.root.join("count");
        let script = format!(
            "#!/bin/sh\n{real} \"$@\"; rc=$?\ncase \"$*\" in\n  *\"for-each-ref --format=%(objectname) %(refname) refs/worktree\"*)\n    n=$(cat '{count}' 2>/dev/null || echo 0); n=$((n+1)); echo $n > '{count}'\n    if [ \"$n\" = 2 ]; then {real} -C '{wt}' update-ref refs/worktree/late {late}; fi ;;\nesac\nexit $rc\n",
            real = real.trim(),
            count = count.display(),
            wt = wt.display(),
        );
        std::fs::write(bin.join("git"), script).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(bin.join("git"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let sandbox = super::support::brot::Sandbox::new("b2-binary-db");
        let path = format!("{}:/usr/bin:/bin", bin.display());
        let brot = |args: &[&str]| {
            let mut c = sandbox.cmd(args);
            c.env("CODEX_THREAD_ID", "lane-c2-b2")
                .env("PATH", &path)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1");
            c
        };
        let wt_text = wt.to_str().unwrap();
        brot(&["object", "register", wt_text, "--type", "worktree"])
            .assert()
            .success();
        brot(&["object", "validate", "obj_1"]).assert().success();
        let out = brot(&["object", "clean", "obj_1", "--yes"])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(5), "{stderr}");
        assert!(stderr.contains("BROT509"), "{stderr}");
        let n: u32 = std::fs::read_to_string(&count)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(n >= 2, "the ref was created ({n} listings)");
        assert!(repo.lists(&wt) && wt.exists());
        assert_eq!(git(&wt, &["rev-parse", "refs/worktree/late"]), late);
        assert!(repo.refs().iter().all(|r| !r.starts_with("refs/brot/")));
    }

    // --- review 2: a repository whose git directory is not `.git` ----------

    /// A repository made with `git init --separate-git-dir store.git work`,
    /// pushed to a local bare remote, with a clean, pushed linked worktree.
    /// Returns (common directory, primary checkout, worktree).
    fn separate_git_dir(
        label: &str,
    ) -> (
        super::support::TempDirGuard,
        std::path::PathBuf,
        std::path::PathBuf,
        std::path::PathBuf,
    ) {
        let root = super::support::temp_dir(label);
        git(&root, &["init", "-q", "--bare", "origin.git"]);
        git(
            &root,
            &["init", "-q", "--separate-git-dir", "store.git", "work"],
        );
        let work = root.join("work");
        write(&work, "a.txt", "a\n");
        commit_all(&work, "base");
        let origin = root.join("origin.git");
        git(
            &work,
            &["remote", "add", "origin", origin.to_str().expect("utf-8")],
        );
        git(&work, &["push", "-q", "origin", "main"]);
        let wt = root.join("wt");
        git(
            &work,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "topic",
                wt.to_str().expect("utf-8"),
            ],
        );
        write(&wt, "t.txt", "t\n");
        commit_all(&wt, "topic");
        git(&wt, &["push", "-q", "-u", "origin", "topic"]);
        git(
            &work,
            &["merge", "-q", "--no-ff", "-m", "merge topic", "topic"],
        );
        git(&work, &["push", "-q", "origin", "main"]);
        let common = root.join("store.git");
        (root, common, work, wt)
    }

    #[test]
    #[ignore = "slow"]
    fn r2_a_separate_git_dir_worktree_is_cleaned_and_reads_not_listed() {
        use bitrot_sanitation::fs::SystemFsAt;
        use bitrot_sanitation::git_run::GitRunner;
        use bitrot_sanitation_core::clean::git::{Listing, worktree_listing};
        let _v = GitVersionOnFailure;
        let (_root, common, _work, wt) = separate_git_dir("r2-separate");
        let w = World::default();
        let loc = w.locator(&wt);
        assert_eq!(loc.fields["repo"], common.display().to_string());
        assert!(w.check(&loc).unwrap().passes());
        let out = w.clean(&loc, &[], &Host::default()).outcome();
        assert_eq!(out.end, Some(End::Cleaned));
        assert!(out.exit.is_none());
        assert!(!wt.exists());
        assert!(matches!(
            worktree_listing(&common, &wt, &GitRunner, &SystemFsAt::new()),
            Listing::NotListed
        ));
    }

    /// The same layout through the binary, stopped (`abort`) right after
    /// `git worktree remove` returned: `doctor --fix` reads "not listed"
    /// and finishes the object as `cleaned`.
    #[test]
    #[ignore = "slow"]
    fn r2_a_separate_git_dir_removal_stopped_after_the_effect_is_recovered_as_cleaned() {
        let _v = GitVersionOnFailure;
        let (_root, _common, _work, wt) = separate_git_dir("r2-recover");
        let sandbox = super::support::brot::Sandbox::new("r2-recover-db");
        let brot = |args: &[&str]| {
            let mut c = sandbox.cmd(args);
            c.env("CODEX_THREAD_ID", "lane-c2-r2")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1");
            c
        };
        brot(&[
            "object",
            "register",
            wt.to_str().unwrap(),
            "--type",
            "worktree",
        ])
        .assert()
        .success();
        brot(&["object", "validate", "obj_1"]).assert().success();
        let out = brot(&["object", "clean", "obj_1", "--mode", "backup-ref", "--yes"])
            .env("BROT_TEST_CHECKPOINT", "after-effect:abort")
            .output()
            .unwrap();
        assert!(!out.status.success(), "stopped");
        assert!(!wt.exists(), "git removed it before the stop");
        let status = || -> String {
            let c = rusqlite::Connection::open(&sandbox.db).unwrap();
            c.query_row("SELECT status FROM objects WHERE id = 1", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(status(), "cleaning");
        let fix = brot(&["doctor", "--fix"]).output().unwrap();
        assert_eq!(
            status(),
            "cleaned",
            "{}{}",
            String::from_utf8_lossy(&fix.stdout),
            String::from_utf8_lossy(&fix.stderr)
        );
    }
}
