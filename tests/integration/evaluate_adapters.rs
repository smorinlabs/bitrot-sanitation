//! P03-T01 against the real adapters: `GhCli` through a stub `gh`, and
//! `branch-merged` through `GitCli` on a throwaway repository. These run
//! in the default profile: each takes well under a second.
use crate::support;

use std::path::Path;

use bitrot_sanitation::adapters::GhCli;
use bitrot_sanitation_core::ports::{ForgePort, PrState};

#[cfg(unix)]
fn stub_gh(dir: &Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let gh = dir.join("gh");
    std::fs::write(
        &gh,
        r#"#!/bin/sh
printf '%s\n' "$@" > "$(dirname "$0")/args"
printf '%s\n' "$GH_PROMPT_DISABLED" > "$(dirname "$0")/env"
case "$6" in
  */pull/1) echo '{"state":"MERGED"}' ;;
  */pull/2) echo '{"state":"OPEN"}' ;;
  */pull/3) echo '{"state":"CLOSED"}' ;;
  */pull/4) echo 'not json' ;;
  *) echo 'GraphQL: Could not resolve to a PullRequest' >&2; exit 1 ;;
esac
"#,
    )
    .expect("write the stub gh");
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755))
        .expect("make the stub gh executable");
    gh
}

#[cfg(unix)]
#[test]
fn gh_cli_reads_pr_state_from_an_argument_vector() {
    let dir = support::temp_dir("gh");
    let gh = GhCli::with_program(stub_gh(&dir));
    let url = |n| format!("https://github.com/o/x/pull/{n}");
    assert_eq!(gh.pr_state(&url(1)).unwrap(), PrState::Merged);
    let args = std::fs::read_to_string(dir.join("args")).unwrap();
    assert_eq!(
        args.lines().collect::<Vec<_>>(),
        ["pr", "view", "--json", "state", "--", &url(1)]
    );
    assert_eq!(std::fs::read_to_string(dir.join("env")).unwrap(), "1\n");
    assert_eq!(gh.pr_state(&url(2)).unwrap(), PrState::Open);
    assert_eq!(gh.pr_state(&url(3)).unwrap(), PrState::Closed);
    assert!(gh.pr_state(&url(4)).is_err(), "unparseable output");
    let e = gh.pr_state(&url(5)).unwrap_err();
    assert!(e.to_string().contains("Could not resolve"), "{e}");
}

#[cfg(unix)]
#[test]
fn gh_cli_kills_a_hung_gh() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};
    let dir = support::temp_dir("hung-gh");
    let gh = dir.join("gh");
    std::fs::write(&gh, "#!/bin/sh\nexec sleep 10\n").unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let start = Instant::now();
    let e = GhCli::with_program(&gh)
        .with_timeout(Duration::from_millis(300))
        .pr_state("https://github.com/o/x/pull/1")
        .unwrap_err();
    assert!(e.to_string().contains("gh timed out"), "{e}");
    assert!(
        start.elapsed() < Duration::from_secs(5),
        "{:?}",
        start.elapsed()
    );
}

#[cfg(unix)]
fn script(dir: &Path, body: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let gh = dir.join("gh");
    std::fs::write(&gh, format!("#!/bin/sh\n{body}")).expect("write the stub gh");
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755))
        .expect("make the stub gh executable");
    gh
}

/// Review E3: a `gh` that leaves a background child holding its output
/// pipe open still returns as soon as `gh` itself exits.
#[cfg(unix)]
#[test]
fn gh_cli_does_not_wait_for_a_grandchild_holding_the_pipe() {
    use std::time::{Duration, Instant};
    let dir = support::temp_dir("grandchild-gh");
    let gh = script(&dir, "sleep 10 &\necho '{\"state\":\"MERGED\"}'\n");
    let start = Instant::now();
    let got = GhCli::with_program(&gh).pr_state("https://github.com/o/x/pull/1");
    assert_eq!(got.unwrap(), PrState::Merged);
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
}

/// Review E3: a pending signal stops the wait and kills `gh`.
#[cfg(unix)]
#[test]
fn gh_cli_stops_waiting_when_cancelled() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    let dir = support::temp_dir("cancel-gh");
    let gh = script(&dir, "exec sleep 10\n");
    let flag = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&flag);
    let cli = GhCli::with_program(&gh).with_cancel(Arc::new(move || seen.load(Ordering::SeqCst)));
    let setter = Arc::clone(&flag);
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        setter.store(true, Ordering::SeqCst);
    });
    let start = Instant::now();
    let e = cli.pr_state("https://github.com/o/x/pull/1").unwrap_err();
    t.join().unwrap();
    assert_eq!(e.kind(), std::io::ErrorKind::Interrupted, "{e}");
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "{:?}",
        start.elapsed()
    );
    assert!(cli.cancelled());
}

#[test]
fn gh_cli_without_gh_is_an_error() {
    let dir = support::temp_dir("nogh");
    let gh = GhCli::with_program(dir.join("gh"));
    let e = gh.pr_state("https://github.com/o/x/pull/1").unwrap_err();
    assert!(e.to_string().contains("gh"), "{e}");
}

mod real_git {
    use std::path::Path;
    use std::process::Command;

    use bitrot_sanitation::adapters::{GitCli, SystemFs};
    use bitrot_sanitation_core::fakes::FakeForge;
    use bitrot_sanitation_core::model::ConditionKind;
    use bitrot_sanitation_core::ports::{EvalPorts, GitPort, Ports};
    use bitrot_sanitation_core::types::{
        Condition, RawLocator, Tri, branch_merged_reference, builtin_registry, evaluate_declared,
    };

    use super::support;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=brot-test",
                "-c",
                "user.email=brot@example.invalid",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
            ])
            .arg("-C")
            .arg(dir)
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            // Never ascend into the host checkout if a fixture lacks `.git`.
            .env("GIT_CEILING_DIRECTORIES", support::sandbox_root())
            // Never the user's or system git config (commit.gpgsign, hooks, …).
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "brot-test")
            .env("GIT_AUTHOR_EMAIL", "brot@example.invalid")
            .env("GIT_COMMITTER_NAME", "brot-test")
            .env("GIT_COMMITTER_EMAIL", "brot@example.invalid")
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn branch_merged_evaluates_with_real_git() {
        let root = support::temp_dir("merge");
        let repo = root.join("x");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
        git(&repo, &["branch", "feat"]);
        git(&repo, &["switch", "-q", "-c", "wip"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "wip"]);
        git(&repo, &["switch", "-q", "main"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "on main"]);

        let common = repo.join(".git");
        let g = GitCli;
        assert!(
            g.is_ancestor(&common, "refs/heads/feat", "refs/heads/main")
                .unwrap()
        );
        assert!(
            !g.is_ancestor(&common, "refs/heads/wip", "refs/heads/main")
                .unwrap()
        );
        assert!(
            g.is_ancestor(&common, "refs/heads/nope", "refs/heads/main")
                .is_err()
        );
        assert_eq!(
            g.symbolic_ref(&common, "refs/remotes/origin/HEAD").unwrap(),
            None
        );
        assert_eq!(
            g.symbolic_ref(&common, "HEAD").unwrap().as_deref(),
            Some("refs/heads/main")
        );

        let reg = builtin_registry();
        let local = Ports {
            fs: &SystemFs,
            git: &GitCli,
        };
        let branch = reg.get("branch").unwrap();
        let reference = |name: &str| {
            let loc = branch
                .canonicalize(&RawLocator::new(name, &repo), &local)
                .unwrap();
            branch_merged_reference(&loc, Some("main"), &local).unwrap()
        };
        let forge = FakeForge::new();
        let ports = EvalPorts {
            local,
            forge: &forge,
        };
        let eval = |r: &str| {
            evaluate_declared(
                branch,
                &Condition {
                    kind: ConditionKind::BranchMerged,
                    reference: r,
                },
                &ports,
            )
        };
        let sha = |r: &str| g.rev_parse(&common, r).unwrap().expect("the ref exists");
        assert_eq!(g.rev_parse(&common, "refs/heads/nope").unwrap(), None);
        // feat points at a commit main already contains: the fresh-branch guard.
        let feat = reference("feat");
        assert_eq!(
            feat,
            format!(
                "refs/heads/feat at {} (already merged) into refs/heads/main in {}",
                sha("refs/heads/feat"),
                common.display()
            )
        );
        assert!(matches!(eval(&feat), Tri::FalseBecause(_)));
        let wip = reference("wip");
        assert_eq!(eval(&wip), Tri::False);
        git(&repo, &["merge", "-q", "--no-edit", "wip"]);
        assert_eq!(eval(&wip), Tri::True);
        // feat gets a commit of its own, and it is merged.
        git(&repo, &["switch", "-q", "feat"]);
        git(&repo, &["commit", "-q", "--allow-empty", "-m", "feat work"]);
        assert_eq!(eval(&feat), Tri::False);
        git(&repo, &["switch", "-q", "main"]);
        git(&repo, &["merge", "-q", "--no-edit", "feat"]);
        assert_eq!(eval(&feat), Tri::True);
        git(&repo, &["branch", "-q", "-D", "feat"]);
        assert!(matches!(eval(&feat), Tri::Unknown(_)));
        assert!(forge.calls().is_empty());
    }

    /// A throwaway repository on `main` with one commit, plus the
    /// `branch-merged` machinery against `feat` and base `main`.
    struct Repo {
        dir: std::path::PathBuf,
    }

    impl Repo {
        fn new(label: &str) -> Self {
            let template = support::acquire_template_dir("eval-adapters-repo-v1", |staging| {
                let dir = staging.join("x");
                std::fs::create_dir(&dir).expect("template repo dir");
                git(&dir, &["init", "-q", "-b", "main"]);
                std::fs::write(dir.join("init.txt"), "init").expect("template init file");
                git(&dir, &["add", "-A"]);
                git(&dir, &["commit", "-q", "-m", "init"]);
            });
            let dir = support::temp_dir(label).join("x");
            support::copy_dir_all(&template.join("x"), &dir);
            Self { dir }
        }

        fn git(&self, args: &[&str]) {
            git(&self.dir, args);
        }

        /// A commit that changes its own file, so patch IDs differ.
        fn commit(&self, name: &str) {
            std::fs::write(self.dir.join(format!("{name}.txt")), name).expect("test repository");
            self.git(&["add", "-A"]);
            self.git(&["commit", "-q", "-m", name]);
        }

        fn on(&self, branch: &str) {
            self.git(&["switch", "-q", branch]);
        }

        fn reference(&self) -> String {
            let local = Ports {
                fs: &SystemFs,
                git: &GitCli,
            };
            let reg = builtin_registry();
            let loc = reg
                .get("branch")
                .expect("test repository")
                .canonicalize(&RawLocator::new("feat", &self.dir), &local)
                .expect("test repository");
            branch_merged_reference(&loc, Some("main"), &local).expect("test repository")
        }

        fn eval(&self, reference: &str) -> Tri {
            let forge = FakeForge::new();
            let reg = builtin_registry();
            evaluate_declared(
                reg.get("branch").expect("test repository"),
                &Condition {
                    kind: ConditionKind::BranchMerged,
                    reference,
                },
                &EvalPorts {
                    local: Ports {
                        fs: &SystemFs,
                        git: &GitCli,
                    },
                    forge: &forge,
                },
            )
        }
    }

    fn is_unknown(t: &Tri) -> bool {
        matches!(t, Tri::Unknown(_))
    }

    fn is_false(t: &Tri) -> bool {
        matches!(t, Tri::False | Tri::FalseBecause(_))
    }

    /// Review E1 (a): an empty branch moved onto new base commits (by
    /// `branch -f`, or by rebasing the empty branch) is not merged work.
    #[test]
    fn e1a_moving_an_empty_branch_does_not_satisfy() {
        let r = Repo::new("e1a");
        r.git(&["branch", "feat"]);
        let reference = r.reference();
        assert!(reference.contains("(already merged)"), "{reference}");
        assert!(is_false(&r.eval(&reference)));
        r.commit("m1");
        r.git(&["branch", "-f", "feat", "main"]);
        let got = r.eval(&reference);
        assert!(is_unknown(&got), "branch -f: {got:?}");
        r.commit("m2");
        r.on("feat");
        r.git(&["rebase", "-q", "main"]);
        r.on("main");
        let got = r.eval(&reference);
        assert!(is_unknown(&got), "rebased empty branch: {got:?}");
    }

    /// An empty branch moved back to an older base commit is not merged
    /// work either.
    #[test]
    fn e1a_moving_an_empty_branch_backwards_does_not_satisfy() {
        let r = Repo::new("e1back");
        r.commit("m1");
        r.git(&["branch", "feat"]);
        let reference = r.reference();
        r.git(&["branch", "-f", "feat", "main~1"]);
        let got = r.eval(&reference);
        assert!(is_false(&got), "moved back: {got:?}");
    }

    /// Review E1 (b): moving a branch with unmerged work onto the base
    /// does not merge that work.
    #[test]
    fn e1b_moving_a_branch_with_work_does_not_satisfy() {
        let r = Repo::new("e1b");
        r.git(&["switch", "-q", "-c", "feat"]);
        r.commit("x1");
        r.on("main");
        let reference = r.reference();
        assert!(!reference.contains("(already merged)"), "{reference}");
        assert_eq!(r.eval(&reference), Tri::False);
        r.git(&["branch", "-f", "feat", "main"]);
        let got = r.eval(&reference);
        assert!(
            matches!(&got, Tri::FalseBecause(why) if why.contains("are not in refs/heads/main")),
            "{got:?}"
        );
    }

    /// A merge commit satisfies; a new unmerged commit afterwards reopens.
    #[test]
    fn e1_merge_commit_then_new_work() {
        let r = Repo::new("e1m");
        r.git(&["switch", "-q", "-c", "feat"]);
        r.commit("x1");
        r.on("main");
        let reference = r.reference();
        r.commit("m1");
        assert_eq!(r.eval(&reference), Tri::False, "base moved, branch did not");
        r.git(&["merge", "-q", "--no-ff", "--no-edit", "feat"]);
        assert_eq!(r.eval(&reference), Tri::True);
        r.on("feat");
        r.commit("y1");
        r.on("main");
        assert_eq!(r.eval(&reference), Tri::False, "new unmerged commits");
    }

    /// Rebasing the recorded work and fast-forwarding it into the base
    /// satisfies (`git cherry` finds the rebased copies).
    #[test]
    fn e1_rebase_then_merge_satisfies() {
        let r = Repo::new("e1r");
        r.git(&["switch", "-q", "-c", "feat"]);
        r.commit("x1");
        r.on("main");
        let reference = r.reference();
        r.commit("m1");
        r.on("feat");
        r.git(&["rebase", "-q", "main"]);
        r.on("main");
        assert_eq!(r.eval(&reference), Tri::False, "rebased, not merged");
        r.git(&["merge", "-q", "--ff-only", "feat"]);
        assert_eq!(r.eval(&reference), Tri::True);
    }

    /// A branch that was empty at add time and then got its own commits:
    /// merged by a merge commit is true; fast-forwarded is the documented
    /// limit (false).
    #[test]
    fn e1_fresh_branch_merged_by_merge_commit_or_fast_forward() {
        let r = Repo::new("e1f");
        r.git(&["branch", "feat"]);
        let reference = r.reference();
        r.on("feat");
        r.commit("f1");
        r.on("main");
        assert_eq!(r.eval(&reference), Tri::False);
        r.commit("m1");
        r.git(&["merge", "-q", "--no-ff", "--no-edit", "feat"]);
        assert_eq!(r.eval(&reference), Tri::True);

        let ff = Repo::new("e1ff");
        ff.git(&["branch", "feat"]);
        let reference = ff.reference();
        ff.on("feat");
        ff.commit("f1");
        ff.on("main");
        ff.git(&["merge", "-q", "--ff-only", "feat"]);
        let got = ff.eval(&reference);
        assert!(is_unknown(&got), "fast-forward is never true: {got:?}");
    }

    #[test]
    fn git_cli_cherry_and_first_parent() {
        let r = Repo::new("e1git");
        let common = r.dir.join(".git");
        let g = GitCli;
        let base = g.rev_parse(&common, "refs/heads/main").unwrap().unwrap();
        r.git(&["switch", "-q", "-c", "feat"]);
        r.commit("x1");
        assert!(
            !g.patches_in_base(&common, "refs/heads/main", "refs/heads/feat")
                .unwrap()
        );
        r.on("main");
        r.commit("m1");
        let m1 = g.rev_parse(&common, "refs/heads/main").unwrap().unwrap();
        assert_eq!(
            g.first_parent_commits(&common, &base, "refs/heads/main")
                .unwrap(),
            vec![m1]
        );
        r.git(&["cherry-pick", "feat"]);
        assert!(
            g.patches_in_base(&common, "refs/heads/main", "refs/heads/feat")
                .unwrap()
        );
        assert!(
            g.patches_in_base(&common, "refs/heads/main", "nope")
                .is_err()
        );
    }

    /// Review N1: `git cherry` cannot see merge commits. A branch whose
    /// recorded tip is a merge with a hand-made resolution, then moved
    /// onto a base that merged the same side branch its own way, must not
    /// count as merged.
    #[test]
    fn n1_an_evil_merge_on_the_branch_is_not_proved_merged_by_cherry() {
        let r = Repo::new("n1");
        std::fs::write(r.dir.join("a.txt"), "base\n").unwrap();
        r.git(&["add", "-A"]);
        r.git(&["commit", "-q", "-m", "a"]);
        r.git(&["switch", "-q", "-c", "side"]);
        std::fs::write(r.dir.join("a.txt"), "side\n").unwrap();
        r.git(&["commit", "-q", "-am", "side"]);
        r.on("main");
        r.git(&["switch", "-q", "-c", "feat"]);
        r.git(&["merge", "-q", "--no-ff", "--no-commit", "side"]);
        std::fs::write(r.dir.join("a.txt"), "hand-made resolution\n").unwrap();
        r.git(&["commit", "-q", "-am", "merge side by hand"]);
        r.on("main");
        let reference = r.reference();
        assert!(!reference.contains("(already merged)"), "{reference}");
        r.git(&["merge", "-q", "--no-ff", "--no-edit", "side"]);
        r.git(&["branch", "-f", "feat", "main"]);
        let got = r.eval(&reference);
        assert!(is_false(&got), "{got:?}");

        let g = GitCli;
        let common = r.dir.join(".git");
        let recorded = reference.split(' ').nth(2).unwrap().to_owned();
        assert!(
            !g.patches_in_base(&common, "refs/heads/main", &recorded)
                .unwrap(),
            "a range holding a merge commit proves nothing"
        );
        assert!(
            !g.patches_in_base(&common, "refs/heads/main", "refs/heads/main")
                .unwrap(),
            "an empty range proves nothing"
        );
    }

    /// Review N2: a fresh branch truthfully merged by a merge commit is not
    /// reopened when it is later synced to its base (`branch -f`, a pull),
    /// even as the base moves on.
    #[test]
    fn n2_syncing_a_merged_fresh_branch_keeps_it_satisfied() {
        let r = Repo::new("n2");
        r.git(&["branch", "feat"]);
        let reference = r.reference();
        r.on("feat");
        r.commit("f1");
        r.on("main");
        r.commit("m1");
        r.git(&["merge", "-q", "--no-ff", "--no-edit", "feat"]);
        assert_eq!(r.eval(&reference), Tri::True);
        r.git(&["branch", "-f", "feat", "main"]);
        let got = r.eval(&reference);
        assert!(is_unknown(&got), "synced: {got:?}");
        r.commit("m2");
        let got = r.eval(&reference);
        assert!(is_unknown(&got), "base moved on: {got:?}");
        r.on("feat");
        r.git(&["merge", "-q", "--ff-only", "main"]);
        r.on("main");
        let got = r.eval(&reference);
        assert!(is_unknown(&got), "pulled: {got:?}");
    }

    /// Review N3 (accepted limit): work amended after the blocker was added
    /// and then merged stays false, with a reason that says what to do.
    #[test]
    fn n3_amended_then_merged_work_stays_false_with_advice() {
        let r = Repo::new("n3");
        r.git(&["switch", "-q", "-c", "feat"]);
        r.commit("x1");
        r.on("main");
        let reference = r.reference();
        r.on("feat");
        std::fs::write(r.dir.join("x1.txt"), "x1, edited").unwrap();
        r.git(&["commit", "-q", "-a", "--amend", "--no-edit"]);
        r.on("main");
        r.commit("m1");
        r.git(&["merge", "-q", "--no-ff", "--no-edit", "feat"]);
        let got = r.eval(&reference);
        assert!(
            matches!(&got, Tri::FalseBecause(why)
                if why.contains("rewritten") && why.contains("brot blocker resolve")),
            "{got:?}"
        );
    }

    /// Review N4 with real git: the recorded commit is rewritten away and
    /// garbage-collected.
    #[test]
    fn n4_a_pruned_recorded_commit_is_unknown_with_advice() {
        let r = Repo::new("n4");
        r.git(&["switch", "-q", "-c", "feat"]);
        r.commit("x1");
        r.on("main");
        let reference = r.reference();
        r.git(&["branch", "-f", "feat", "main"]);
        r.git(&["reflog", "expire", "--expire=now", "--all"]);
        r.git(&["gc", "-q", "--prune=now"]);
        let got = r.eval(&reference);
        assert!(
            matches!(&got, Tri::Unknown(why)
                if why.contains("no longer exists") && why.contains("brot blocker resolve")),
            "{got:?}"
        );
    }

    #[test]
    fn ensure_template_dir_rebuilds_when_nested_dotgit_is_stripped() {
        let root = support::temp_dir("tmpl-corrupt");
        let _guard = support::TempDirGuard::new(root.clone());
        let mut builds = 0usize;

        let build = |staging: &Path, count: &mut usize| {
            *count += 1;
            let repo = staging.join("repo");
            std::fs::create_dir_all(repo.join(".git")).unwrap();
            std::fs::write(repo.join("README.md"), "ok\n").unwrap();
            std::fs::write(repo.join(".git/config"), "[core]\n").unwrap();
        };

        let payload = support::ensure_template_dir_in(&root, "repo-v1", |s| build(s, &mut builds));
        assert_eq!(builds, 1);
        assert!(payload.join("repo/.git/config").is_file());

        // Intact template is reused without rebuilding.
        let payload2 = support::ensure_template_dir_in(&root, "repo-v1", |s| build(s, &mut builds));
        assert_eq!(builds, 1);
        assert_eq!(payload2, payload);

        // Simulate CI cache restoring non-dot files while stripping `.git/`.
        std::fs::remove_dir_all(payload.join("repo/.git")).unwrap();
        assert!(!payload.join("repo/.git/config").exists());

        let payload3 = support::ensure_template_dir_in(&root, "repo-v1", |s| build(s, &mut builds));
        assert_eq!(builds, 2, "corrupted template must be rebuilt");
        assert!(payload3.join("repo/.git/config").is_file());
    }

    #[test]
    fn acquire_template_dir_preserves_leased_generation_across_rebuild_and_gcs_after_drop() {
        let root = support::temp_dir("tmpl-lease-gc");
        let _guard = support::TempDirGuard::new(root.clone());
        let mut builds = 0usize;

        let build = |staging: &Path, count: &mut usize| {
            *count += 1;
            let keep = staging.join("keep/nested");
            std::fs::create_dir_all(keep.join(".git")).expect("create keep .git");
            std::fs::write(keep.join("data.txt"), "payload\n").expect("write data");
            std::fs::write(keep.join(".git/config"), "[core]\n").expect("write git config");
            std::fs::write(staging.join("sentinel.txt"), "ok\n").expect("write sentinel");
        };

        let lease1 =
            support::acquire_template_dir_in(&root, "leased-v1", |s| build(s, &mut builds));
        assert_eq!(builds, 1);
        let gen1_dir = lease1
            .path()
            .parent()
            .expect("generation directory")
            .to_path_buf();

        // Corrupt the active generation's sentinel while `lease1` is still held.
        std::fs::remove_file(lease1.join("sentinel.txt")).expect("remove gen1 sentinel");

        // A concurrent rebuild publishes a brand-new generation without
        // deleting `gen1_dir` while `lease1` holds its shared lock.
        let lease2 =
            support::acquire_template_dir_in(&root, "leased-v1", |s| build(s, &mut builds));
        assert_eq!(builds, 2, "rebuild must produce generation 2");
        assert_ne!(lease2.path(), lease1.path());
        assert!(lease2.join("sentinel.txt").is_file());
        assert!(
            gen1_dir.exists(),
            "leased generation {} must not be removed while lease1 is held",
            gen1_dir.display()
        );

        let gen2_dir = lease2
            .path()
            .parent()
            .expect("generation 2 directory")
            .to_path_buf();

        // Active reader on `lease1` can still copy its untouched subtree.
        let copy1 = support::temp_dir("tmpl-lease-copy1").join("keep");
        let _copy1_guard =
            support::TempDirGuard::new(copy1.parent().expect("parent").to_path_buf());
        support::copy_dir_all(&lease1.join("keep"), &copy1);
        assert_eq!(
            std::fs::read_to_string(copy1.join("nested/data.txt")).expect("read copied data"),
            "payload\n"
        );
        assert!(copy1.join("nested/.git/config").is_file());

        // Dropping `lease1` allows a subsequent rebuild's GC to reap `gen1_dir`,
        // while `gen2_dir` (still leased by `lease2`) remains protected.
        drop(lease1);
        std::fs::remove_file(lease2.join("sentinel.txt")).expect("remove gen2 sentinel");
        let lease3 =
            support::acquire_template_dir_in(&root, "leased-v1", |s| build(s, &mut builds));
        assert_eq!(builds, 3);
        assert!(
            !gen1_dir.exists(),
            "unleased generation {} should be GC'd on subsequent rebuild",
            gen1_dir.display()
        );
        assert!(
            gen2_dir.exists(),
            "leased generation {} must remain while lease2 is held",
            gen2_dir.display()
        );
        assert!(lease3.join("sentinel.txt").is_file());
        drop(lease2);
        drop(lease3);
    }

    #[test]
    fn acquire_template_dir_concurrent_readers_survive_parallel_rebuilds() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};

        // Part A: 8 threads racing on a cold cache build the template exactly once.
        let cold_root = Arc::new(support::temp_dir("tmpl-cold-race"));
        let _cold_guard = support::TempDirGuard::new((*cold_root).clone());
        let cold_builds = Arc::new(AtomicUsize::new(0));
        let cold_barrier = Arc::new(Barrier::new(8));

        let mut cold_handles = Vec::new();
        for tid in 0..8usize {
            let root = Arc::clone(&cold_root);
            let builds = Arc::clone(&cold_builds);
            let barrier = Arc::clone(&cold_barrier);
            cold_handles.push(std::thread::spawn(move || {
                barrier.wait();
                let lease = support::acquire_template_dir_in(&root, "cold-v1", |staging| {
                    builds.fetch_add(1, Ordering::SeqCst);
                    let keep = staging.join("keep");
                    std::fs::create_dir_all(keep.join(".git")).expect("create .git");
                    std::fs::write(keep.join("file.txt"), "hello\n").expect("write file");
                    std::fs::write(keep.join(".git/config"), "[core]\n").expect("write config");
                });
                let dst_root = support::temp_dir(&format!("tmpl-cold-dst-{tid}"));
                let _dst_guard = support::TempDirGuard::new(dst_root.clone());
                let dst = dst_root.join("keep");
                support::copy_dir_all(&lease.join("keep"), &dst);
                assert_eq!(
                    std::fs::read_to_string(dst.join("file.txt")).expect("read cold copy"),
                    "hello\n"
                );
                assert!(dst.join(".git/config").is_file());
            }));
        }
        for handle in cold_handles {
            handle.join().expect("cold-start worker panicked");
        }
        assert_eq!(
            cold_builds.load(Ordering::SeqCst),
            1,
            "cold-start contention must run build exactly once"
        );

        // Part B: 6 parallel reader threads copying continuously while a
        // concurrent rebuilder repeatedly triggers generation swaps & GC.
        let race_root = Arc::new(support::temp_dir("tmpl-rebuild-race"));
        let _race_guard = support::TempDirGuard::new((*race_root).clone());
        let race_builds = Arc::new(AtomicUsize::new(0));
        let populate = |staging: &Path, counter: &AtomicUsize| {
            counter.fetch_add(1, Ordering::SeqCst);
            let keep = staging.join("keep");
            std::fs::create_dir_all(keep.join("a/b")).expect("create keep/a/b");
            std::fs::create_dir_all(keep.join(".git")).expect("create keep/.git");
            std::fs::write(keep.join("a/b/file.txt"), "stable\n").expect("write file");
            std::fs::write(keep.join(".git/config"), "[core]\n").expect("write git config");
            std::fs::write(staging.join("sentinel.txt"), "ok\n").expect("write sentinel");
        };

        // Seed generation 1 before starting the concurrent race.
        drop(support::acquire_template_dir_in(
            &race_root,
            "race-v1",
            |s| {
                populate(s, &race_builds);
            },
        ));
        assert_eq!(race_builds.load(Ordering::SeqCst), 1);

        let start_barrier = Arc::new(Barrier::new(7));
        let done = Arc::new(AtomicBool::new(false));
        let mut reader_handles = Vec::new();
        for tid in 0..6usize {
            let root = Arc::clone(&race_root);
            let builds = Arc::clone(&race_builds);
            let barrier = Arc::clone(&start_barrier);
            reader_handles.push(std::thread::spawn(move || {
                barrier.wait();
                let mut iter = 0usize;
                while iter < 40 || (builds.load(Ordering::SeqCst) < 4 && iter < 200) {
                    let lease = support::acquire_template_dir_in(&root, "race-v1", |s| {
                        populate(s, &builds);
                    });
                    let dst_root = support::temp_dir(&format!("tmpl-race-r{tid}-{iter}"));
                    let _dst_guard = support::TempDirGuard::new(dst_root.clone());
                    let dst = dst_root.join("keep");
                    support::copy_dir_all(&lease.join("keep"), &dst);
                    assert_eq!(
                        std::fs::read_to_string(dst.join("a/b/file.txt")).expect("read keep file"),
                        "stable\n"
                    );
                    assert!(dst.join(".git/config").is_file());
                    iter += 1;
                }
            }));
        }

        let rebuilder_root = Arc::clone(&race_root);
        let rebuilder_builds = Arc::clone(&race_builds);
        let rebuilder_barrier = Arc::clone(&start_barrier);
        let rebuilder_done = Arc::clone(&done);
        let rebuilder = std::thread::spawn(move || {
            rebuilder_barrier.wait();
            let entry_root = rebuilder_root.join("race-v1");
            while !rebuilder_done.load(Ordering::Relaxed) {
                if let Ok(cur) = std::fs::read_to_string(entry_root.join("current")) {
                    let gen_name = cur.trim();
                    if !gen_name.is_empty() {
                        let _ = std::fs::remove_file(
                            entry_root.join(gen_name).join("payload/sentinel.txt"),
                        );
                    }
                }
                let lease = support::acquire_template_dir_in(&rebuilder_root, "race-v1", |s| {
                    populate(s, &rebuilder_builds);
                });
                assert!(lease.join("keep/a/b/file.txt").is_file());
                drop(lease);
                std::thread::yield_now();
            }
        });

        for handle in reader_handles {
            handle
                .join()
                .expect("reader thread panicked during concurrent rebuild");
        }
        done.store(true, Ordering::Relaxed);
        rebuilder.join().expect("rebuilder thread panicked");
        assert!(
            race_builds.load(Ordering::SeqCst) >= 3,
            "expected multiple concurrent rebuilds, got {}",
            race_builds.load(Ordering::SeqCst)
        );
    }

    #[test]
    fn real_git_template_cold_start_parallel_is_race_free() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};

        let root = Arc::new(support::temp_dir("tmpl-real-git-race"));
        let _guard = support::TempDirGuard::new((*root).clone());
        let builds = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(8));

        let build_repo = |staging: &Path, counter: &AtomicUsize| {
            counter.fetch_add(1, Ordering::SeqCst);
            let dir = staging.join("x");
            std::fs::create_dir(&dir).expect("template repo dir");
            git(&dir, &["init", "-q", "-b", "main"]);
            std::fs::write(dir.join("init.txt"), "init").expect("template init file");
            git(&dir, &["add", "-A"]);
            git(&dir, &["commit", "-q", "-m", "init"]);
        };

        let mut handles = Vec::new();
        for tid in 0..8usize {
            let root = Arc::clone(&root);
            let builds = Arc::clone(&builds);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let lease =
                    support::acquire_template_dir_in(&root, "eval-adapters-stress-v1", |s| {
                        build_repo(s, &builds);
                    });
                let dst_root = support::temp_dir(&format!("tmpl-real-git-dst-{tid}"));
                let _dst_guard = support::TempDirGuard::new(dst_root.clone());
                let dst = dst_root.join("x");
                support::copy_dir_all(&lease.join("x"), &dst);
                assert_eq!(
                    std::fs::read_to_string(dst.join("init.txt")).expect("read init.txt"),
                    "init"
                );
                assert!(dst.join(".git/HEAD").is_file());
                assert!(dst.join(".git/config").is_file());
            }));
        }
        for handle in handles {
            handle.join().expect("real-git cold-start worker panicked");
        }
        assert_eq!(
            builds.load(Ordering::SeqCst),
            1,
            "real-git template must build once without background maintenance invalidating manifest"
        );

        // Give any hypothetical detached git maintenance process time to exit
        // and confirm the template remains intact without rebuilding.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let follow_up = support::acquire_template_dir_in(&root, "eval-adapters-stress-v1", |s| {
            build_repo(s, &builds);
        });
        assert_eq!(
            builds.load(Ordering::SeqCst),
            1,
            "template manifest must remain intact after initial build"
        );
        assert!(follow_up.join("x/.git/HEAD").is_file());
    }
}
