//! P05-TS30 on real git: a remote branch's clean prints the leased push
//! and runs nothing (design §6.2 "Remote branches in P05"; deleting it
//! is deferred to P11). The test itself runs the printed command against a
//! local bare remote it created; no network.
use crate::support;

mod slow {
    use bitrot_sanitation::adapters::{GitCli, SystemFs};
    use bitrot_sanitation::fs::SystemFsAt;
    use bitrot_sanitation::git_run::GitRunner;
    use bitrot_sanitation::mounts::SystemMounts;
    use bitrot_sanitation_core::clean::{CleanEnv, Effect, RefusalKey};
    use bitrot_sanitation_core::config::DeleteMode;
    use bitrot_sanitation_core::fakes::FakeForgeEffects;
    use bitrot_sanitation_core::model::{ObjectId, Status};
    use bitrot_sanitation_core::ports::Ports;
    use bitrot_sanitation_core::types::{
        BranchType, CheckPorts, Locator, ObjectType, ObjectView, PlanPorts, RawLocator,
    };

    use super::support;
    use super::support::repo::Repo;

    fn env() -> CleanEnv {
        CleanEnv {
            db_dir: "/nonexistent/db".into(),
            db_file: "/nonexistent/db/brot.db".into(),
            uid: 0,
            home: "/nonexistent/home".into(),
            data_dir: "/nonexistent/data".into(),
            config_paths: Vec::new(),
        }
    }

    fn local() -> Ports<'static> {
        Ports {
            fs: &SystemFs,
            git: &GitCli,
        }
    }

    fn locator(repo: &Repo, name: &str) -> Locator {
        let mut raw = RawLocator::new(name, &repo.path);
        raw.remote = Some("origin".to_owned());
        BranchType
            .canonicalize(&raw, &local())
            .expect("canonicalize")
    }

    fn view(loc: &Locator) -> ObjectView<'_> {
        ObjectView {
            id: ObjectId(14),
            locator: loc,
            stored: Status::Active,
            commands: &bitrot_sanitation_core::model::ObjectCommands::NONE,
        }
    }

    /// The check and the plan's printed command and text.
    fn printed(repo: &Repo, name: &str) -> Result<(Vec<String>, String), RefusalKey> {
        let at = SystemFsAt::new();
        let env = env();
        let forge = FakeForgeEffects::new();
        let check = CheckPorts {
            local: local(),
            at: &at,
            mounts: &SystemMounts,
            git: &GitRunner,
            forge: &forge,
            check_pr_merge: bitrot_sanitation_core::config::CheckPrMerge::Auto,
            delete_mode: Some(DeleteMode::Print),
            env: &env,
        };
        let loc = locator(repo, name);
        let c = BranchType.check(&view(&loc), &check).expect("check runs");
        if let Some(r) = c.refusals.first() {
            return Err(r.key);
        }
        let plan = BranchType
            .plan_clean(
                &view(&loc),
                DeleteMode::Quarantine,
                &PlanPorts {
                    check,
                    forge: &forge,
                    machine_id: "m1",
                },
            )
            .expect("plan");
        assert!(!plan.claims() && plan.backup_refs.is_empty() && plan.git.is_none());
        match plan.effects.as_slice() {
            [Effect::PrintCommand { argv, then }] => Ok((argv.clone(), then.clone())),
            other => panic!("{other:?}"),
        }
    }

    fn refs_of(dir: &std::path::Path) -> String {
        support::repo::git(dir, &["for-each-ref", "--format=%(refname) %(objectname)"])
    }

    /// A repository whose bare remote `origin` holds `main` and `fix`, and
    /// a tag `refs/tags/fix` too.
    fn fixture(label: &str) -> (Repo, std::path::PathBuf, String) {
        let repo = Repo::init(label);
        let bare = repo.add_bare_remote("origin");
        repo.push("origin", "main");
        repo.git(&["switch", "-q", "-c", "fix"]);
        let sha = repo.commit("f", "f\n", "fix");
        repo.git(&["push", "-q", "origin", "fix"]);
        repo.git(&["switch", "-q", "main"]);
        repo.git(&["tag", "fix", "main"]);
        repo.git(&["push", "-q", "origin", "refs/tags/fix"]);
        repo.git(&["fetch", "-q", "origin"]);
        (repo, bare, sha)
    }

    /// P05-TS30: the printed command, with the tracking ref's SHA and full
    /// ref names; nothing runs: refs of the clone and of the remote are
    /// unchanged. Run by the test, the command deletes the branch and not
    /// the same-named tag.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts30_the_printed_command_works_and_brot_runs_nothing() {
        let (repo, bare, sha) = fixture("crb-print");
        let (before, before_remote) = (refs_of(&repo.path), refs_of(&bare));
        let (argv, then) = printed(&repo, "fix").unwrap();
        assert_eq!(
            argv,
            [
                "git".to_owned(),
                "push".to_owned(),
                format!("--force-with-lease=refs/heads/fix:{sha}"),
                "origin".to_owned(),
                ":refs/heads/fix".to_owned(),
            ]
        );
        assert!(
            then.starts_with("brot object mark-cleaned obj_14"),
            "{then}"
        );
        assert!(then.contains("no backup ref"), "{then}");
        assert_eq!(refs_of(&repo.path), before, "brot changed no ref");
        assert_eq!(refs_of(&bare), before_remote, "brot pushed nothing");

        let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
        support::repo::git(&repo.path, &args);
        let remote = refs_of(&bare);
        assert!(!remote.contains("refs/heads/fix "), "{remote}");
        assert!(
            remote.contains("refs/tags/fix "),
            "the tag survives: {remote}"
        );
        assert!(!refs_of(&repo.path).contains("refs/remotes/origin/fix "));
    }

    /// P05-TS30: the lease refuses the push when the branch moved on the
    /// remote.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts30_the_lease_refuses_a_moved_branch() {
        let (repo, bare, _) = fixture("crb-moved");
        let (argv, _) = printed(&repo, "fix").unwrap();
        let other_dir = repo.root.join("other");
        support::repo::git(
            &repo.root,
            &[
                "clone",
                "-q",
                bare.to_str().unwrap(),
                other_dir.to_str().unwrap(),
            ],
        );
        let other = Repo::at(&repo.root, &other_dir);
        other.git(&["switch", "-q", "-c", "mover", "origin/fix"]);
        other.commit("o", "o\n", "moved on the remote");
        other.git(&["push", "-q", "origin", "mover:refs/heads/fix"]);
        let out = support::repo::git_cmd(&repo.path)
            .args(&argv[1..])
            .output()
            .unwrap();
        assert!(!out.status.success(), "the lease refused the push");
        assert!(refs_of(&bare).contains("refs/heads/fix "));
    }

    /// P05-TS30: in a `--single-branch` clone (of `main`) whose tracking
    /// ref for `fix` came from the explicit fetch the `BROT502` message
    /// gives, the tracking ref stays after the push (the clone's fetch
    /// refspec does not cover it), and the printed `git update-ref -d`
    /// removes it.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts30_a_single_branch_clone_keeps_the_tracking_ref() {
        let (repo, _bare, sha) = fixture("crb-single");
        let url = repo.git(&["remote", "get-url", "origin"]);
        let single = repo.root.join("single");
        support::repo::git(
            &repo.root,
            &[
                "clone",
                "-q",
                "--single-branch",
                "--branch",
                "main",
                &url,
                single.to_str().unwrap(),
            ],
        );
        support::repo::git(
            &single,
            &[
                "fetch",
                "-q",
                "origin",
                "refs/heads/fix:refs/remotes/origin/fix",
            ],
        );
        let single_repo = Repo::at(&repo.root, &single);
        let (argv, then) = printed(&single_repo, "fix").unwrap();
        let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
        support::repo::git(&single, &args);
        let tracking = "refs/remotes/origin/fix";
        assert!(
            refs_of(&single).contains(tracking),
            "the tracking ref stays"
        );
        let line = format!("update-ref -d {tracking} {sha}");
        assert!(then.contains(&line), "{then}");
        support::repo::git(&single, &["update-ref", "-d", tracking, &sha]);
        assert!(!refs_of(&single).contains(tracking));
    }

    /// P05-TS30: a symbolic tracking ref refuses with `symbolic-ref`, and
    /// no command is printed.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts30_a_symbolic_tracking_ref_refuses() {
        let (repo, _, _) = fixture("crb-sym");
        repo.git(&[
            "symbolic-ref",
            "refs/remotes/origin/fix",
            "refs/remotes/origin/main",
        ]);
        assert_eq!(printed(&repo, "fix").unwrap_err(), RefusalKey::SymbolicRef);
    }
}
