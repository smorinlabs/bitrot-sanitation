//! P05-TS02 for `worktree`: the C9 fixtures of design §6.3 against the
//! real adapters in temporary repositories, and the footprint (C4) checked
//! by comparing `git for-each-ref` and the file tree before and after.
//! The frozen suite runs only on the fakes, so the properties are asserted
//! here directly. The branch fixture of TS02 is lane C1's.
mod support;
#[path = "worktree_support/mod.rs"]
mod wts;

mod slow {
    use std::collections::BTreeSet;
    use std::path::Path;

    use bitrot_sanitation_core::clean::{CleanPlan, End, RefusalKey};
    use bitrot_sanitation_core::types::{Existence, ObjectType, WorktreeType};

    use super::wts::{GitVersionOnFailure, Host, Repo, World, git, tree, write};

    fn set(v: Vec<String>) -> BTreeSet<String> {
        v.into_iter().collect()
    }

    /// Run the clean of `wt` with `cleared` and check C4, C5, C7 and C9:
    /// two equal plans, `execute` succeeds, `locate` is `Gone`, and the
    /// refs and files changed only by the plan's footprint.
    fn clean_within_footprint(repo: &Repo, loc_of: &Path, cleared: &[RefusalKey], stale: bool) {
        let w = World::default();
        let loc = w.locator(loc_of);
        if stale {
            std::fs::rename(loc_of, repo.root.join("moved-away")).expect("move away");
        }
        let p1 = w.plan(&loc).expect("plan");
        let p2 = w.plan(&loc).expect("plan again");
        assert_eq!(p1, p2, "C5");
        let refs_before = set(repo.refs());
        let files_before = set(tree(&repo.root));
        let out = w.clean(&loc, cleared, &Host::default()).outcome();
        assert_eq!(out.end, Some(End::Cleaned), "C9");
        assert_eq!(
            WorktreeType.locate(&loc, &w.ports()).expect("locate"),
            Existence::Gone,
            "C7"
        );
        footprint(repo, &p1, &refs_before, &files_before);
    }

    fn footprint(
        repo: &Repo,
        plan: &CleanPlan,
        refs_before: &BTreeSet<String>,
        files_before: &BTreeSet<String>,
    ) {
        let refs_after = set(repo.refs());
        let added: BTreeSet<String> = plan
            .backup_refs
            .iter()
            .map(|r| format!("{} {}", r.name, r.target))
            .collect();
        assert!(refs_before.is_subset(&refs_after), "C4: a ref was removed");
        let new: BTreeSet<String> = refs_after.difference(refs_before).cloned().collect();
        assert_eq!(new, added, "C4: refs differ from the plan's backup refs");
        let g = plan.git.as_ref().expect("a git footprint");
        let rel = |p: &Path| {
            p.strip_prefix(&repo.root)
                .expect("under root")
                .display()
                .to_string()
        };
        let entry = rel(g.admin_entry.as_ref().expect("an entry"));
        let wt = g.worktree_dir.as_ref().map(|d| rel(d));
        let refs_dir = rel(&g.common_dir.join("refs/brot"));
        let files_after = set(tree(&repo.root));
        // git also removes `<common>/worktrees/` itself once its last entry
        // is gone (observed on Apple git 2.54.0); design §6.3 C4 does not
        // name it (lane C2 hand-back).
        let entries_dir = rel(&g.common_dir.join("worktrees"));
        for gone in files_before.difference(&files_after) {
            let ok = gone.starts_with(&entry)
                || wt.as_ref().is_some_and(|w| gone.starts_with(w))
                || (*gone == entries_dir && !g.common_dir.join("worktrees").exists());
            assert!(ok, "C4: {gone} removed outside the plan");
        }
        for made in files_after.difference(files_before) {
            let ok = made.starts_with(&refs_dir)
                || made == &rel(&g.common_dir.join("refs/brot"))
                || made.ends_with("packed-refs");
            assert!(ok, "C4: {made} created outside the plan");
        }
    }

    #[test]
    #[ignore = "slow"]
    fn ts02_a_clean_pushed_worktree() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts02-clean");
        let wt = repo.worktree("topic");
        clean_within_footprint(&repo, &wt, &[], false);
    }

    #[test]
    #[ignore = "slow"]
    fn ts02_a_dirty_tree_removed_with_force() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts02-dirty");
        let wt = repo.worktree("topic");
        write(&wt, "topic.txt", "modified\n");
        write(&wt, "u.txt", "untracked\n");
        clean_within_footprint(&repo, &wt, &[RefusalKey::DirtyTree], false);
    }

    #[test]
    #[ignore = "slow"]
    fn ts02_a_submodule_removed_with_force() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts02-sub");
        let wt = repo.worktree("topic");
        repo.add_submodule(&wt);
        clean_within_footprint(&repo, &wt, &[RefusalKey::Submodules], false);
    }

    #[test]
    #[ignore = "slow"]
    fn ts02_a_stale_entry_with_staged_changes() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts02-staged");
        let wt = repo.worktree("topic");
        write(&wt, "staged.txt", "new\n");
        git(&wt, &["add", "staged.txt"]);
        clean_within_footprint(&repo, &wt, &[RefusalKey::DirtyTree], true);
    }

    #[test]
    #[ignore = "slow"]
    fn ts02_a_stale_entry_with_modules_and_a_locked_worktree_are_refused() {
        let _v = GitVersionOnFailure;
        let repo = Repo::new("ts02-refused");
        let w = World::default();
        let wt = repo.worktree("topic");
        repo.add_submodule(&wt);
        let loc = w.locator(&wt);
        std::fs::rename(&wt, repo.root.join("away")).unwrap();
        let before = (repo.refs(), tree(&repo.root));
        let c = w.clean(&loc, &[RefusalKey::Submodules], &Host::default());
        assert_eq!(c.refused, [RefusalKey::Submodules]);
        assert_eq!((repo.refs(), tree(&repo.root)), before);
        let wt = repo.worktree("locked");
        git(&repo.main, &["worktree", "lock", wt.to_str().unwrap()]);
        let loc = w.locator(&wt);
        let before = (repo.refs(), tree(&repo.root));
        let c = w.clean(&loc, &[RefusalKey::Locked], &Host::default());
        assert_eq!(c.refused, [RefusalKey::Locked]);
        assert_eq!((repo.refs(), tree(&repo.root)), before);
    }
}
