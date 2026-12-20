//! P05-TS21 at the pipeline level, through the real binary, per type: no
//! clean of any type makes a network call. `git` and `gh` are the logging
//! stubs of `tests/fixtures/bin` (git running the real git through
//! `STUB_GIT_REAL`, `gh` answering from the test); every remote is a local
//! bare repository. A `pr` clean calls `gh pr view` and `gh pr close`
//! only; no git call fetches, pushes or otherwise reaches a remote, and
//! every one carries `GIT_NO_LAZY_FETCH=1`; a refused clean makes no
//! network call either.
#![allow(clippy::unwrap_used, reason = "test helpers panic on setup failure")]
use crate::p05_support as p05;
use crate::support;

mod slow {
    use std::path::{Path, PathBuf};

    use super::p05::{self, Lab, Out, StubCall};
    use super::support;
    use super::support::repo::git;

    /// The logs of one run.
    struct Logs {
        _dir: support::TempDirGuard,
        git: PathBuf,
        gh: PathBuf,
    }

    /// `brot <args>` with the stubs first on `PATH`.
    fn run(lab: &Lab, args: &[&str], gh_state: &str) -> (Out, Logs) {
        let dir = support::temp_dir("net-logs");
        let logs = Logs {
            git: dir.join("git.log"),
            gh: dir.join("gh.log"),
            _dir: dir,
        };
        let path = p05::path_with(&p05::stub_bin());
        let real = p05::real_git();
        let o = lab.run_env(
            args,
            &[
                ("PATH", path.to_str().unwrap()),
                ("STUB_GIT_LOG", logs.git.to_str().unwrap()),
                ("STUB_GIT_REAL", &real),
                ("STUB_GH_LOG", logs.gh.to_str().unwrap()),
                ("STUB_GH_STATE", gh_state),
            ],
        );
        (o, logs)
    }

    /// git verbs that reach a remote (`remote update|prune|show` too; a
    /// `remote get-url` reads the configuration only).
    const NETWORK_GIT: [&str; 6] = ["fetch", "push", "pull", "ls-remote", "clone", "archive"];

    fn networked(cmd: &[&str]) -> bool {
        match cmd {
            [verb, ..] if NETWORK_GIT.contains(verb) => true,
            ["remote", sub, ..] => ["update", "prune", "show"].contains(sub),
            _ => false,
        }
    }

    /// Every git call is local: no network verb, no `remote update`, and
    /// `GIT_NO_LAZY_FETCH=1`.
    fn assert_git_local(calls: &[StubCall], what: &str) {
        for c in calls {
            let cmd = c.command();
            if cmd.first() == Some(&"--version") {
                continue;
            }
            assert!(!networked(&cmd), "{what}: a network git call {:?}", c.args);
            assert_eq!(
                c.var("GIT_NO_LAZY_FETCH"),
                Some("1"),
                "{what}: {:?}",
                c.args
            );
        }
    }

    /// The `gh` subcommands called (`pr view`, …).
    fn gh_verbs(log: &Path) -> Vec<String> {
        p05::stub_calls(log)
            .iter()
            .map(|c| c.args.iter().take(2).cloned().collect::<Vec<_>>().join(" "))
            .collect()
    }

    /// A repository with a bare `origin`, `main` pushed, a pushed branch
    /// `done` and a linked worktree `wt` on a pushed branch `topic`.
    fn repo(label: &str) -> (support::repo::Repo, PathBuf) {
        let repo = support::repo::Repo::init(label);
        repo.add_bare_remote("origin");
        repo.push("origin", "main");
        repo.git(&["branch", "done"]);
        repo.push("origin", "done");
        let wt = repo.add_worktree("wt", "topic");
        git(&wt, &["push", "-q", "-u", "origin", "topic"]);
        repo.git(&["fetch", "-q", "origin"]);
        (repo, wt)
    }

    /// Each built-in type, cleaned through the real pipeline (a dry run,
    /// then the real run), calls no network git and no `gh` except as the
    /// `pr` type allows.
    #[test]
    #[ignore = "slow: real git, many runs"]
    fn ts21_no_clean_of_any_type_makes_a_network_call() {
        let lab = Lab::new("net-types");
        let (r, wt) = repo("net-types-repo");
        let file = lab.file("f", "f");
        let dir = lab.dir("d");
        let repo_s = r.path.to_str().unwrap().to_owned();
        let objects = [
            ("file", lab.register_path(&file, "file"), Vec::<&str>::new()),
            ("directory", lab.register_path(&dir, "directory"), vec![]),
            ("worktree", lab.register_path(&wt, "worktree"), vec![]),
            (
                "branch",
                lab.register("done", "branch", &["--repo", &repo_s]),
                vec![],
            ),
            (
                "remote branch",
                lab.register("done", "branch", &["--repo", &repo_s, "--remote", "origin"]),
                vec![],
            ),
            (
                "custom",
                lab.register("job-1", "custom", &["--subtype", "job"]),
                vec![
                    "--force-agent",
                    "--override",
                    "BROT504:no-check",
                    "--reason",
                    "test",
                ],
            ),
        ];
        for (what, id, extra) in &objects {
            for dry in [true, false] {
                let mut args = vec!["object", "clean", id.as_str()];
                if dry {
                    args.push("--dry-run");
                }
                args.extend(extra.iter().copied());
                let (o, logs) = run(&lab, &args, "OPEN");
                assert_eq!(o.code, Some(0), "{what} dry={dry}\n{}", o.text());
                let calls = p05::stub_calls(&logs.git);
                if ["worktree", "branch", "remote branch"].contains(what) {
                    assert!(!calls.is_empty(), "{what}: git ran through the stub");
                }
                assert_git_local(&calls, what);
                assert!(
                    gh_verbs(&logs.gh).is_empty(),
                    "{what}: gh {:?}",
                    gh_verbs(&logs.gh)
                );
            }
        }
        assert_eq!(lab.status(&objects[2].1), "quarantined", "the worktree");
        assert_eq!(lab.status(&objects[3].1), "cleaned", "the local branch");
        // The remote still has the branch: brot pushed nothing.
        assert!(git(&r.path.parent().unwrap().join("origin.git"), &["branch"]).contains("done"));
    }

    /// A `pr` clean: an open PR without override calls `gh pr view` only and
    /// refuses `BROT504:pr-open` without closing; with `--override
    /// BROT504:pr-open`, it calls `gh pr view` and `gh pr close` (once) and
    /// nothing else; a merged PR only `gh pr view` and is marked.
    #[test]
    #[ignore = "slow: many runs"]
    fn ts21_a_pr_clean_calls_pr_view_and_pr_close_only() {
        let lab = Lab::new("net-pr");
        let open = lab.register("https://github.com/example/repo/pull/1", "pr", &[]);
        let merged = lab.register("https://github.com/example/repo/pull/2", "pr", &[]);
        let (o, logs) = run(&lab, &["object", "clean", &open, "--dry-run"], "OPEN");
        o.assert_code(5, "BROT504:pr-open");
        assert_eq!(gh_verbs(&logs.gh), ["pr view"]);
        let (o, logs) = run(&lab, &["object", "clean", &open], "OPEN");
        o.assert_code(5, "BROT504:pr-open");
        assert_eq!(gh_verbs(&logs.gh), ["pr view"]);
        assert_eq!(lab.status(&open), "active");
        let (o, logs) = run(
            &lab,
            &[
                "object",
                "clean",
                &open,
                "--force-agent",
                "--override",
                "BROT504:pr-open",
                "--reason",
                "closing open pr in test",
            ],
            "OPEN",
        );
        assert_eq!(o.code, Some(0), "{}", o.text());
        let verbs = gh_verbs(&logs.gh);
        assert!(verbs.contains(&"pr close".to_owned()), "{verbs:?}");
        assert!(
            verbs.iter().all(|v| v == "pr view" || v == "pr close"),
            "{verbs:?}"
        );
        assert_eq!(verbs.iter().filter(|v| *v == "pr close").count(), 1);
        let close = p05::stub_calls(&logs.gh)
            .into_iter()
            .find(|c| c.args.get(1).map(String::as_str) == Some("close"))
            .unwrap();
        assert!(
            close
                .args
                .iter()
                .any(|a| a.contains("github.com/example/repo/pull/1")),
            "{close:?}"
        );
        assert_git_local(&p05::stub_calls(&logs.git), "pr");
        assert_eq!(lab.status(&open), "cleaned");
        let (o, logs) = run(&lab, &["object", "clean", &merged], "MERGED");
        assert_eq!(o.code, Some(0), "{}", o.text());
        let verbs = gh_verbs(&logs.gh);
        assert!(
            !verbs.is_empty() && verbs.iter().all(|v| v == "pr view"),
            "{verbs:?}"
        );
        assert_eq!(lab.status(&merged), "cleaned");
    }

    /// No network call after a refusal: a dirty worktree, an unmerged
    /// branch and a `custom` object without its override are refused with
    /// no fetch, no push and no `gh` call.
    #[test]
    #[ignore = "slow: real git"]
    fn ts21_a_refused_clean_makes_no_network_call() {
        let lab = Lab::new("net-refused");
        let (r, wt) = repo("net-refused-repo");
        std::fs::write(wt.join("untracked.txt"), b"u").unwrap();
        r.git(&["branch", "local-only"]);
        r.git(&["checkout", "-q", "local-only"]);
        r.commit("x.txt", "x\n", "unpushed");
        r.git(&["checkout", "-q", "main"]);
        let repo_s = r.path.to_str().unwrap().to_owned();
        let ids = [
            lab.register_path(&wt, "worktree"),
            lab.register("local-only", "branch", &["--repo", &repo_s]),
            lab.register("job", "custom", &["--subtype", "job"]),
        ];
        for id in &ids {
            let (o, logs) = run(&lab, &["object", "clean", id], "OPEN");
            o.assert_code(5, "BROT504");
            assert_git_local(&p05::stub_calls(&logs.git), id);
            assert!(gh_verbs(&logs.gh).is_empty(), "{id}");
            assert_eq!(lab.status(id), "active");
        }
    }
}
