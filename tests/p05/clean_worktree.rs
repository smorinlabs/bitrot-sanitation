//! P05-TS11 (worktree checks, design §6.2) on real git, at type level: the
//! real `check`, `plan_clean` and `execute` through the real adapters.
use crate::wts;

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
        git(
            &repo.main,
            &["merge", "-q", "--no-ff", "-m", "merge sparse", "sparse"],
        );
        git(&repo.main, &["push", "-q", "origin", "main"]);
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

    /// P15 review m1: with the reftable ref backend a paused cherry-pick
    /// leaves no `CHERRY_PICK_HEAD` file in the worktree's entry; brot asks
    /// git, and the clean refuses with `operation-in-progress`.
    #[test]
    #[ignore = "slow"]
    fn p15_a_cherry_pick_paused_in_a_reftable_worktree_refuses() {
        let _v = GitVersionOnFailure;
        let Some(repo) = reftable_repo("p15-reftable") else {
            return;
        };
        let wt = repo.worktree("topic");
        write(&repo.main, "a.txt", "main side\n");
        let pick = commit_all(&repo.main, "main side");
        git(&repo.main, &["push", "-q", "origin", "main"]);
        write(&wt, "a.txt", "topic side\n");
        commit_all(&wt, "topic side");
        git(&wt, &["push", "-q"]);
        assert!(
            !git_try(&wt, &["cherry-pick", &pick]).status.success(),
            "a conflict"
        );
        let entry = repo.entry(&wt);
        assert!(
            !entry.join("CHERRY_PICK_HEAD").exists(),
            "a ref, not a file"
        );
        assert!(
            git_try(&wt, &["rev-parse", "--verify", "CHERRY_PICK_HEAD"])
                .status
                .success()
        );
        let w = World::default();
        let loc = w.locator(&wt);
        let c = w.check(&loc).unwrap();
        assert_eq!(c.keys()[0], RefusalKey::OperationInProgress, "{c:?}");
        let cleaned = w.clean(&loc, &[RefusalKey::DirtyTree], &Host::default());
        assert!(
            cleaned.refused.contains(&RefusalKey::OperationInProgress),
            "{:?}",
            cleaned.refused
        );
        assert!(repo.lists(&wt) && wt.is_dir());
    }

    /// A clone in the reftable ref format of a fresh fixture's remote;
    /// `None` (with a SKIPPED line) when this git has no reftable.
    fn reftable_repo(label: &str) -> Option<Repo> {
        let mut files = Repo::new(label);
        let probe = git_try(
            &files.root,
            &["init", "-q", "--ref-format=reftable", "probe"],
        );
        if !probe.status.success() {
            eprintln!(
                "SKIPPED: this git does not support --ref-format=reftable: {}",
                String::from_utf8_lossy(&probe.stderr)
            );
            return None;
        }
        git(
            &files.root,
            &["clone", "-q", "--ref-format=reftable", "origin.git", "rt"],
        );
        files.main = files.root.join("rt");
        assert!(
            files.common().join("reftable").is_dir(),
            "a reftable repository"
        );
        Some(files)
    }

    /// P15 confirmation n1: a branch named like a pseudo-ref is not an
    /// operation. `rev-parse` would expand `CHERRY_PICK_HEAD` to
    /// `refs/heads/CHERRY_PICK_HEAD`; brot asks for the exact name.
    #[test]
    #[ignore = "slow"]
    fn p15_a_branch_named_like_a_pseudo_ref_is_no_operation_in_reftable() {
        let _v = GitVersionOnFailure;
        let Some(repo) = reftable_repo("p15-reftable-branch") else {
            return;
        };
        let wt = repo.worktree("topic");
        for name in ["CHERRY_PICK_HEAD", "REVERT_HEAD", "MERGE_AUTOSTASH"] {
            git(&repo.main, &["branch", name]);
        }
        assert!(
            git_try(
                &wt,
                &["rev-parse", "--quiet", "--verify", "CHERRY_PICK_HEAD"]
            )
            .status
            .success(),
            "rev-parse expands the short name to the branch"
        );
        let w = World::default();
        let c = w.check(&w.locator(&wt)).unwrap();
        assert!(c.keys().is_empty(), "nothing is in progress: {c:?}");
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

    // --- partial-clone (design §6.2), on real git ---------------------------

    /// `repo` with a second commit on `main` and a pushed `topic` whose
    /// blob is its own; the remote serves filters.
    fn served(label: &str) -> Repo {
        let repo = Repo::new(label);
        write(&repo.main, "b.txt", "b\n");
        commit_all(&repo.main, "second");
        git(&repo.main, &["push", "-q", "origin", "main"]);
        git(&repo.main, &["switch", "-q", "-c", "topic"]);
        write(&repo.main, "t.txt", "topic blob\n");
        commit_all(&repo.main, "topic");
        git(&repo.main, &["push", "-q", "-u", "origin", "topic"]);
        git(&repo.main, &["switch", "-q", "main"]);
        git(&repo.origin, &["config", "uploadpack.allowFilter", "true"]);
        repo
    }

    /// A clone `<root>/<name>` of the remote with `args`, from `url`.
    fn clone(repo: &Repo, name: &str, args: &[&str], url: &str) -> std::path::PathBuf {
        let mut all = vec!["clone", "-q"];
        all.extend(args);
        let dest = repo.root.join(name);
        all.extend([url, dest.to_str().expect("utf-8")]);
        git(&repo.root, &all);
        std::fs::canonicalize(dest).expect("canonical clone")
    }

    /// A linked worktree `<clone>-wt` of `clone`, detached at `at`, made
    /// with `extra` options.
    fn worktree_of(clone: &Path, at: &str, extra: &[&str]) -> std::path::PathBuf {
        let wt = clone.with_file_name(format!(
            "{}-wt",
            clone.file_name().expect("a name").to_string_lossy()
        ));
        let mut args = vec!["worktree", "add", "-q", "--detach"];
        args.extend(extra);
        args.extend([wt.to_str().expect("utf-8"), at]);
        git(clone, &args);
        std::fs::canonicalize(wt).expect("canonical worktree")
    }

    /// The filtered clone of P05-TS17: `--filter=blob:none`, its remote
    /// removed and added again, so no partial-clone setting is left.
    fn filtered(repo: &Repo) -> std::path::PathBuf {
        let url = format!("file://{}", repo.origin.display());
        let f = clone(
            repo,
            "filtered",
            &["--filter=blob:none", "--no-checkout"],
            &url,
        );
        git(&f, &["branch", "topic", "origin/topic"]);
        git(&f, &["remote", "remove", "origin"]);
        git(&f, &["remote", "add", "origin", &url]);
        f
    }

    /// The clean refuses with `partial-clone` at stage 4, before any
    /// backup ref is written and with nothing removed.
    fn refuses_partial_clone(w: &World, wt: &Path, common: &Path) {
        let refs = || {
            git(
                common,
                &["for-each-ref", "--format=%(refname) %(objectname)"],
            )
        };
        let before = refs();
        let c = w.clean(&w.locator(wt), &[], &Host::default());
        assert!(
            c.refused.contains(&RefusalKey::PartialClone),
            "{:?}",
            c.refused
        );
        assert!(c.result.is_none());
        assert_eq!(refs(), before, "no backup ref");
        assert!(wt.exists());
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_worktrees_of_a_shallow_and_a_shared_clone_refuse_with_partial_clone() {
        let _v = GitVersionOnFailure;
        let repo = served("ts11-shallow");
        let w = World::default();
        let url = format!("file://{}", repo.origin.display());
        let shallow = clone(&repo, "shallow", &["--depth", "1"], &url);
        let wt = worktree_of(&shallow, "HEAD", &[]);
        refuses_partial_clone(&w, &wt, &shallow);
        let shared = clone(
            &repo,
            "shared",
            &["--shared"],
            repo.origin.to_str().unwrap(),
        );
        let wt = worktree_of(&shared, "HEAD", &[]);
        refuses_partial_clone(&w, &wt, &shared);
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_the_direct_check_refuses_the_filtered_clone_and_a_replace_ref_does_not_hide_it() {
        let _v = GitVersionOnFailure;
        let repo = served("ts11-filtered");
        let f = filtered(&repo);
        let w = World::default();
        let wt = worktree_of(&f, "topic", &["--no-checkout"]);
        refuses_partial_clone(&w, &wt, &f);
        let tip = git(&f, &["rev-parse", "topic"]);
        let empty = git(&f, &["hash-object", "-t", "tree", "-w", "/dev/null"]);
        let swap = git(&f, &["commit-tree", &empty, "-m", "swap"]);
        git(&f, &["replace", &tip, &swap]);
        refuses_partial_clone(&w, &wt, &f);
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_a_private_ref_at_a_commit_with_a_missing_blob_refuses() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts11-private-missing");
        let wt = repo.detached("det", "main");
        write(&wt, "lost.txt", "a blob only this commit has\n");
        let saved = commit_all(&wt, "saved");
        git(&wt, &["update-ref", "refs/worktree/saved", &saved]);
        let blob = git(&wt, &["rev-parse", "HEAD:lost.txt"]);
        git(&wt, &["reset", "-q", "--hard", "HEAD~1"]);
        let object = repo
            .common()
            .join("objects")
            .join(&blob[..2])
            .join(&blob[2..]);
        std::fs::remove_file(object).expect("the blob is loose");
        let w = World::default();
        refuses_partial_clone(&w, &wt, &repo.main);
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_a_grafts_file_and_a_symlinked_object_store_refuse() {
        let _v = GitVersionOnFailure;
        let w = World::default();
        let repo = Repo::new("ts11-grafts");
        let wt = repo.worktree("topic");
        std::fs::create_dir_all(repo.common().join("info")).unwrap();
        std::fs::write(repo.common().join("info/grafts"), "").unwrap();
        refuses_partial_clone(&w, &wt, &repo.main);
        let repo = Repo::new("ts11-objects-link");
        let wt = repo.worktree("topic");
        let objects = repo.common().join("objects");
        let moved = repo.root.join("objects-elsewhere");
        std::fs::rename(&objects, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &objects).unwrap();
        refuses_partial_clone(&w, &wt, &repo.main);
    }

    #[test]
    #[ignore = "slow"]
    fn ts11_a_private_ref_at_a_tag_a_tree_or_a_blob_is_walked_without_an_error() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts11-private-kinds");
        let wt = repo.worktree("topic");
        git(&repo.main, &["tag", "-a", "-m", "t", "annotated", "main"]);
        git(
            &wt,
            &["update-ref", "refs/worktree/tag", "refs/tags/annotated"],
        );
        let tree = git(&wt, &["rev-parse", "HEAD^{tree}"]);
        git(&wt, &["update-ref", "refs/worktree/tree", &tree]);
        let blob = git(&wt, &["rev-parse", "HEAD:a.txt"]);
        git(&wt, &["update-ref", "refs/worktree/blob", &blob]);
        let w = World::default();
        let loc = w.locator(&wt);
        assert!(w.check(&loc).unwrap().passes());
        w.clean(&loc, &[], &Host::default()).outcome();
        assert_eq!(
            git(
                &repo.main,
                &["rev-parse", "refs/brot/backup/7/1.private/worktree/blob"]
            ),
            blob
        );
    }

    #[test]
    #[ignore = "slow"]
    fn ts25_stale_entries_still_get_the_whole_partial_clone_rule() {
        let _v = GitVersionOnFailure;
        let repo = served("ts25-stale-partial");
        let w = World::default();
        let url = format!("file://{}", repo.origin.display());
        let shallow = clone(&repo, "shallow", &["--depth", "1"], &url);
        let shared = clone(
            &repo,
            "shared",
            &["--shared"],
            repo.origin.to_str().unwrap(),
        );
        let f = filtered(&repo);
        for (clone, at, extra) in [
            (&shallow, "HEAD", &[][..]),
            (&shared, "HEAD", &[][..]),
            (&f, "topic", &["--no-checkout"][..]),
        ] {
            let wt = worktree_of(clone, at, extra);
            let loc = w.locator(&wt);
            std::fs::rename(&wt, wt.with_extension("away")).unwrap();
            let c = w.clean(&loc, &[], &Host::default());
            assert!(
                c.refused.contains(&RefusalKey::PartialClone),
                "{}: {:?}",
                clone.display(),
                c.refused
            );
            assert!(c.result.is_none());
            let listed = git(clone, &["worktree", "list", "--porcelain"]);
            assert!(
                listed.contains(&format!("worktree {}", wt.display())),
                "the entry stays"
            );
        }
    }

    /// P05-TS11: a worktree of a partial clone whose configuration is
    /// intact refuses with `partial-clone` (the early refusal).
    #[test]
    #[ignore = "slow"]
    fn ts11_a_configured_partial_clone_refuses() {
        let _v = GitVersionOnFailure;
        let repo = served("ts11-configured");
        let url = format!("file://{}", repo.origin.display());
        let p = clone(&repo, "partial", &["--filter=blob:none"], &url);
        let w = World::default();
        let wt = worktree_of(&p, "HEAD", &[]);
        let c = w.check(&w.locator(&wt)).unwrap();
        let r = c
            .refusals
            .iter()
            .find(|r| r.key == RefusalKey::PartialClone)
            .expect("refused");
        assert!(r.message.contains("partial"), "{}", r.message);
        refuses_partial_clone(&w, &wt, &p);
    }
}
