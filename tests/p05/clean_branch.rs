//! P05-TS17 (local branch) on real git: the completeness rule (design §6.2
//! "Partial clones …"), the backup-ref numbering and the `update-ref
//! --stdin` transaction, through the real adapters. Every repository is a
//! throwaway one under the test's own directory; no network.
use crate::support;

mod slow {
    use std::ffi::OsString;
    use std::path::Path;

    use bitrot_sanitation::adapters::{GitCli, SystemFs};
    use bitrot_sanitation::fs::SystemFsAt;
    use bitrot_sanitation::git_run::{BoundedGit, GitRunner};
    use bitrot_sanitation::mounts::SystemMounts;
    use bitrot_sanitation_core::clean::git::completeness;
    use bitrot_sanitation_core::clean::git::refs::{self, RefUpdate};
    use bitrot_sanitation_core::clean::{CleanEnv, RefusalKey};
    use bitrot_sanitation_core::error::ErrorCode;
    use bitrot_sanitation_core::model::ObjectId;
    use bitrot_sanitation_core::ports::{GitRunPort, Ports};
    use bitrot_sanitation_core::types::CheckPorts;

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

    /// The completeness check of `shas` in `repo`'s common directory,
    /// through `git`: `None` passes, `Some(message)` is the refusal.
    fn check_with(repo: &Repo, shas: &[&str], git: &dyn GitRunPort) -> Option<String> {
        let at = SystemFsAt::new();
        let forge = FakeForgeEffects::new();
        let env = env();
        let ports = CheckPorts {
            local: Ports {
                fs: &SystemFs,
                git: &GitCli,
            },
            at: &at,
            mounts: &SystemMounts,
            git,
            forge: &forge,
            check_pr_merge: bitrot_sanitation_core::config::CheckPrMerge::Auto,
            delete_mode: None,
            env: &env,
        };
        let common = repo.common_dir();
        completeness::check(&common, shas, &ports)
            .expect("the check runs")
            .map(|r| {
                assert_eq!(r.key, RefusalKey::PartialClone);
                r.message
            })
    }

    fn check(repo: &Repo, shas: &[&str]) -> Option<String> {
        check_with(repo, shas, &GitRunner)
    }

    /// A source repository with `main` (one file) and `topic` (one more
    /// file), serving filters.
    fn source(label: &str) -> Repo {
        let src = Repo::init(label);
        src.git(&["switch", "-q", "-c", "topic"]);
        src.commit("t.txt", "topic\n", "topic");
        src.git(&["switch", "-q", "main"]);
        src.git(&["config", "uploadpack.allowFilter", "true"]);
        src
    }

    /// The fixture of the first Codex confirmation: a `--filter=blob:none
    /// --no-checkout` clone that keeps a local `topic`, whose remote is then
    /// removed and added again, so no partial-clone setting is left.
    fn filtered(src: &Repo) -> Repo {
        let f = src.clone_as("filtered", &["--filter=blob:none", "--no-checkout"]);
        f.git(&["branch", "topic", "origin/topic"]);
        f.git(&["remote", "remove", "origin"]);
        let url = format!("file://{}", src.path.display());
        f.git(&["remote", "add", "origin", &url]);
        let left = support::repo::git_cmd(&f.path)
            .args(["config", "--get-regexp", "promisor|partialclone"])
            .output()
            .expect("git runs");
        assert!(left.stdout.is_empty(), "no partial-clone setting is left");
        f
    }

    fn refs_of(repo: &Repo) -> String {
        repo.git(&["for-each-ref", "--format=%(refname) %(objectname)"])
    }

    /// P05-TS17: a full clone passes; the filtered clone refuses at the
    /// direct check, quoting git's line about the missing object, and no
    /// ref changes.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts17_the_direct_check_refuses_a_filtered_clone() {
        let src = source("cb-filter");
        let full = src.clone_as("full", &[]);
        full.git(&["branch", "topic", "origin/topic"]);
        let tip = full.git(&["rev-parse", "topic"]);
        assert_eq!(check(&full, &[&tip]), None);

        let f = filtered(&src);
        let before = refs_of(&f);
        let tip = f.git(&["rev-parse", "topic"]);
        let m = check(&f, &[&tip]).expect("refused");
        assert!(m.contains("missing") && m.contains("object"), "{m}");
        assert_eq!(refs_of(&f), before);
    }

    /// P05-TS17: the same fixture with a replace ref that swaps the tip for
    /// a commit with an empty tree still refuses (`GIT_NO_REPLACE_OBJECTS=1`
    /// in the walk's environment).
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts17_a_replace_ref_does_not_hide_the_missing_blob() {
        let src = source("cb-replace");
        let f = filtered(&src);
        let tip = f.git(&["rev-parse", "topic"]);
        let empty = f.git(&["hash-object", "-t", "tree", "-w", "/dev/null"]);
        let swap = f.git(&["commit-tree", &empty, "-m", "swap"]);
        f.git(&["replace", &tip, &swap]);
        assert!(check(&f, &[&tip]).is_some());
    }

    /// P05-TS17: a configured partial clone, a depth-1 clone and a
    /// `--shared` clone each refuse, and the message names the case.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts17_partial_shallow_and_shared_clones_refuse() {
        let src = source("cb-kinds");
        let tip = src.git(&["rev-parse", "topic"]);

        let p = src.clone_as("partial", &["--filter=blob:none", "--no-checkout"]);
        let m = check(&p, &[&tip]).expect("refused");
        assert!(m.contains("promisor"), "{m}");

        let shallow = src.clone_as("shallow", &["--depth", "1"]);
        let head = shallow.head();
        let m = check(&shallow, &[&head]).expect("refused");
        assert!(m.contains("shallow"), "{m}");

        let shared = src.clone_local_as("shared", &["--shared"]);
        let head = shared.head();
        let m = check(&shared, &[&head]).expect("refused");
        assert!(m.contains("alternates"), "{m}");
    }

    /// P05-TS17: a grafts file in the common git directory refuses, and the
    /// message names it.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts17_a_grafts_file_refuses() {
        let repo = Repo::init("cb-grafts");
        let head = repo.commit("b", "b\n", "second");
        std::fs::write(repo.common_dir().join("info/grafts"), format!("{head}\n")).unwrap();
        let m = check(&repo, &[&head]).expect("refused");
        assert!(m.contains("info/grafts"), "{m}");
    }

    /// P05-TS17: the fixture of the second Codex confirmation: `objects`
    /// is a symbolic link to another repository's (separate refs, not
    /// shallow, no alternates, no grafts). The walk exits 0 there, and the
    /// check still refuses naming the link; the same for `objects/pack`
    /// and one fan-out directory.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts17_a_symbolic_link_in_the_object_store_refuses() {
        let donor = Repo::init("cb-link");
        let head = donor.commit("b", "b\n", "second");
        let borrower = donor.clone_local_as("borrower", &["--no-local"]);
        let objects = borrower.common_dir().join("objects");
        std::fs::rename(&objects, borrower.root.join("moved-objects")).unwrap();
        std::os::unix::fs::symlink(donor.common_dir().join("objects"), &objects).unwrap();
        assert!(
            !borrower
                .git(&["rev-list", "--objects", "--missing=error", &head])
                .is_empty(),
            "git reads objects through the link"
        );
        let m = check(&borrower, &[&head]).expect("refused");
        assert!(m.contains(&objects.display().to_string()), "{m}");

        // `objects/pack`.
        let b2 = donor.clone_local_as("pack-link", &["--no-local"]);
        let pack = b2.common_dir().join("objects/pack");
        std::fs::rename(&pack, b2.root.join("moved-pack")).unwrap();
        std::os::unix::fs::symlink(b2.root.join("moved-pack"), &pack).unwrap();
        let m = check(&b2, &[&head]).expect("refused");
        assert!(m.contains("objects/pack"), "{m}");

        // One fan-out directory of loose objects.
        let b3 = Repo::init("cb-fanout");
        let head3 = b3.head();
        let fan = b3.common_dir().join("objects").join(&head3[..2]);
        std::fs::rename(&fan, b3.root.join("moved-fan")).unwrap();
        std::os::unix::fs::symlink(b3.root.join("moved-fan"), &fan).unwrap();
        let m = check(&b3, &[&head3]).expect("refused");
        assert!(m.contains(&fan.display().to_string()), "{m}");
    }

    /// P05-TS17: with a commit-graph file and one older commit object
    /// removed by hand, the walk with `-c core.commitGraph=false` refuses;
    /// a complete repository with a commit-graph file passes.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts17_the_walk_does_not_trust_the_commit_graph() {
        let repo = Repo::init("cb-graph");
        let first = repo.head();
        repo.commit("b", "b\n", "second");
        let head = repo.commit("c", "c\n", "third");
        repo.git(&["commit-graph", "write", "--reachable"]);
        assert_eq!(check(&repo, &[&head]), None);

        let loose = repo
            .common_dir()
            .join("objects")
            .join(&first[..2])
            .join(&first[2..]);
        std::fs::remove_file(&loose).unwrap();
        assert!(check(&repo, &[&head]).is_some());
    }

    /// P05-TS17: with `GIT_GRAFT_FILE` (a file that gives the tip no
    /// parents), `GIT_SHALLOW_FILE=/dev/null` and `core.commitGraph=true`
    /// through `GIT_CONFIG_*` in brot's own environment, the result does
    /// not change: the filtered clone still refuses, a full clone passes.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts17_brots_environment_does_not_change_the_result() {
        let src = source("cb-env");
        let f = filtered(&src);
        let full = src.clone_as("full", &[]);
        let ftip = f.git(&["rev-parse", "topic"]);
        let tip = full.head();
        let grafts = src.root.join("grafts");
        std::fs::write(&grafts, format!("{ftip}\n{tip}\n")).unwrap();

        let mut parent: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        parent.extend(
            [
                ("GIT_GRAFT_FILE", grafts.to_str().unwrap()),
                ("GIT_SHALLOW_FILE", "/dev/null"),
                ("GIT_CONFIG_COUNT", "1"),
                ("GIT_CONFIG_KEY_0", "core.commitGraph"),
                ("GIT_CONFIG_VALUE_0", "true"),
            ]
            .map(|(k, v)| (OsString::from(k), OsString::from(v))),
        );
        let git = BoundedGit::system().with_env(parent);
        assert!(check_with(&f, &[&ftip], &git).is_some());
        assert_eq!(check_with(&full, &[&tip], &git), None);
    }

    /// P05-TS17: a clean run with `GIT_ALTERNATE_OBJECT_DIRECTORIES` set
    /// refuses.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts17_the_alternates_variable_refuses() {
        let repo = Repo::init("cb-altenv");
        let head = repo.head();
        let mut parent: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        parent.push((
            "GIT_ALTERNATE_OBJECT_DIRECTORIES".into(),
            "/elsewhere".into(),
        ));
        let git = BoundedGit::system().with_env(parent);
        let m = check_with(&repo, &[&head], &git).expect("refused");
        assert!(m.contains("GIT_ALTERNATE_OBJECT_DIRECTORIES"), "{m}");
    }

    /// A private ref may point at a tag, a tree or a blob: each is walked
    /// without an error.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn tags_trees_and_blobs_are_walked() {
        let repo = Repo::init("cb-kinds-walk");
        repo.git(&["tag", "-a", "-m", "t", "v1"]);
        let tag = repo.git(&["rev-parse", "v1"]);
        let tree = repo.git(&["rev-parse", "HEAD^{tree}"]);
        let blob = repo.git(&["rev-parse", "HEAD:README"]);
        assert_eq!(check(&repo, &[&tag, &tree, &blob]), None);
    }

    /// Backup refs are numbered 1 plus the highest used.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn backup_refs_are_numbered_from_the_highest_used() {
        let repo = Repo::init("cb-number");
        let head = repo.head();
        let common = repo.common_dir();
        assert_eq!(
            refs::next_backup_ref(&common, ObjectId(9), &GitRunner).unwrap(),
            "refs/brot/backup/9/1"
        );
        repo.git(&["update-ref", "refs/brot/backup/9/3", &head]);
        repo.git(&[
            "update-ref",
            "refs/brot/backup/9/4.private/worktree/x",
            &head,
        ]);
        repo.git(&["update-ref", "refs/brot/backup/90/7", &head]);
        assert_eq!(
            refs::next_backup_ref(&common, ObjectId(9), &GitRunner).unwrap(),
            "refs/brot/backup/9/5"
        );
    }

    /// P05-TS17: brot plans at commit A, another process advances the
    /// branch to B before the transaction: it fails, creates no backup ref,
    /// deletes nothing, and refuses with `BROT509`. At A it applies whole.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts17_a_branch_moved_before_the_transaction_is_brot509() {
        let repo = Repo::init("cb-moved");
        let a = repo.head();
        repo.git(&["branch", "topic"]);
        let tx = |at: &str| {
            [
                RefUpdate::Create {
                    name: "refs/brot/backup/1/1".into(),
                    new: at.to_owned(),
                },
                RefUpdate::Delete {
                    name: "refs/heads/topic".into(),
                    old: at.to_owned(),
                },
            ]
        };
        repo.git(&["switch", "-q", "topic"]);
        let b = repo.commit("b", "b\n", "moved");
        repo.git(&["switch", "-q", "main"]);
        let before = refs_of(&repo);
        let e = refs::transaction(&repo.common_dir(), &tx(&a), &GitRunner).unwrap_err();
        assert_eq!(e.code, ErrorCode::TargetChanged, "{}", e.message);
        assert_eq!(refs_of(&repo), before);

        refs::transaction(&repo.common_dir(), &tx(&b), &GitRunner).unwrap();
        assert_eq!(repo.git(&["rev-parse", "refs/brot/backup/1/1"]), b);
        assert!(repo.git(&["branch", "--list", "topic"]).is_empty());

        // The backup ref exists now: a create of it refuses.
        let again = [RefUpdate::Create {
            name: "refs/brot/backup/1/1".into(),
            new: a.clone(),
        }];
        let e = refs::transaction(&repo.common_dir(), &again, &GitRunner).unwrap_err();
        assert_eq!(e.code, ErrorCode::TargetChanged);
    }

    /// P05-TS17: a symbolic ref to `refs/heads/valuable` substituted at the
    /// same SHA: the `option no-deref` transaction deletes only the
    /// symbolic ref, and `valuable` survives.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts17_no_deref_deletes_only_the_symbolic_ref() {
        let repo = Repo::init("cb-noderef");
        let head = repo.head();
        repo.git(&["branch", "valuable"]);
        repo.git(&["symbolic-ref", "refs/heads/topic", "refs/heads/valuable"]);
        let tx = [RefUpdate::Delete {
            name: "refs/heads/topic".into(),
            old: head.clone(),
        }];
        refs::transaction(&repo.common_dir(), &tx, &GitRunner).unwrap();
        assert_eq!(repo.git(&["rev-parse", "refs/heads/valuable"]), head);
        let gone = support::repo::git_cmd(&repo.path)
            .args(["show-ref", "--verify", "--quiet", "refs/heads/topic"])
            .status()
            .unwrap();
        assert!(!gone.success());
    }

    /// `option no-deref` before a branch's `verify`, on real git: it passes
    /// at the branch's SHA and is `BROT509` at another one.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn a_branch_verify_with_no_deref_runs_on_real_git() {
        let repo = Repo::init("cb-verify");
        let head = repo.head();
        repo.git(&["branch", "kept"]);
        let at = |sha: &str| {
            [
                RefUpdate::Verify {
                    name: "refs/heads/kept".into(),
                    old: sha.to_owned(),
                },
                RefUpdate::Create {
                    name: "refs/brot/backup/3/1".into(),
                    new: head.clone(),
                },
            ]
        };
        let e =
            refs::transaction(&repo.common_dir(), &at(&"1".repeat(40)), &GitRunner).unwrap_err();
        assert_eq!(e.code, ErrorCode::TargetChanged, "{}", e.message);
        refs::transaction(&repo.common_dir(), &at(&head), &GitRunner).unwrap();
        assert_eq!(repo.git(&["rev-parse", "refs/brot/backup/3/1"]), head);
    }

    /// The transaction runs in the directory it is given: in a worktree,
    /// `verify HEAD` is that worktree's HEAD.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn a_transaction_in_a_worktree_verifies_its_head() {
        let repo = Repo::init("cb-wt");
        let wt = repo.add_worktree("wt", "side");
        let wt_head = repo.head();
        repo.commit("m", "m\n", "main moves");
        let tx = [
            RefUpdate::Verify {
                name: "HEAD".into(),
                old: wt_head.clone(),
            },
            RefUpdate::Create {
                name: "refs/brot/backup/2/1".into(),
                new: wt_head.clone(),
            },
        ];
        refs::transaction(Path::new(&wt), &tx, &GitRunner).unwrap();
        assert_eq!(repo.git(&["rev-parse", "refs/brot/backup/2/1"]), wt_head);
        let e = refs::transaction(&repo.path, &tx[..1], &GitRunner).unwrap_err();
        assert_eq!(e.code, ErrorCode::TargetChanged);
    }

    // ---- the local branch end to end (P05-TS02 for `branch`, TS17) ----

    use bitrot_sanitation_core::clean::{CleanOutcome, CleanPlan, ExecFailure, TypeCheck};
    use bitrot_sanitation_core::fakes::{
        FakeCheckpoints, FakeForgeEffects, FakeLocks, FakeSignals, FakeTrash, FixedTokens,
        RecordingHost,
    };
    use bitrot_sanitation_core::model::Status;
    use bitrot_sanitation_core::ports::CleanPorts;
    use bitrot_sanitation_core::types::{
        BranchType, ExecCx, Locator, ObjectType, ObjectView, PlanPorts, RawLocator,
    };

    /// Every port of a clean: the real file system and git, fakes for the
    /// rest (no branch clean touches them).
    struct Real {
        at: SystemFsAt,
        env: CleanEnv,
        forge: FakeForgeEffects,
        trash: FakeTrash,
        locks: FakeLocks,
        signals: FakeSignals,
        tokens: FixedTokens,
        checkpoints: FakeCheckpoints,
        clock: bitrot_sanitation_core::fakes::FixedClock,
    }

    impl Real {
        fn new() -> Self {
            Self {
                at: SystemFsAt::new(),
                env: env(),
                forge: FakeForgeEffects::new(),
                trash: FakeTrash::new(),
                locks: FakeLocks::new(),
                signals: FakeSignals::new(),
                tokens: FixedTokens::new(),
                checkpoints: FakeCheckpoints::new(),
                clock: bitrot_sanitation_core::fakes::FixedClock::default_start(),
            }
        }

        fn local(&self) -> Ports<'_> {
            Ports {
                fs: &SystemFs,
                git: &GitCli,
            }
        }

        fn check_ports(&self) -> CheckPorts<'_> {
            CheckPorts {
                local: self.local(),
                at: &self.at,
                mounts: &SystemMounts,
                git: &GitRunner,
                forge: &self.forge,
                check_pr_merge: bitrot_sanitation_core::config::CheckPrMerge::Auto,
                delete_mode: None,
                env: &self.env,
            }
        }

        fn locator(&self, repo: &Repo, name: &str) -> Locator {
            BranchType
                .canonicalize(&RawLocator::new(name, &repo.path), &self.local())
                .expect("canonicalize")
        }

        fn check(&self, loc: &Locator) -> TypeCheck {
            BranchType
                .check(&view(loc), &self.check_ports())
                .expect("check runs")
        }

        fn plan(&self, loc: &Locator) -> CleanPlan {
            let ports = PlanPorts {
                check: self.check_ports(),
                forge: &self.forge,
                machine_id: "m1",
            };
            BranchType
                .plan_clean(
                    &view(loc),
                    bitrot_sanitation_core::config::DeleteMode::Quarantine,
                    &ports,
                )
                .expect("plan")
        }

        fn execute(&self, plan: CleanPlan) -> Result<CleanOutcome, ExecFailure> {
            self.execute_with(plan, &GitRunner)
        }

        fn execute_with(
            &self,
            plan: CleanPlan,
            git: &dyn GitRunPort,
        ) -> Result<CleanOutcome, ExecFailure> {
            let ports = CleanPorts {
                at: &self.at,
                fs: &self.at,
                mounts: &SystemMounts,
                git,
                forge: &self.forge,
                trash: &self.trash,
                locks: &self.locks,
                signals: &self.signals,
                tokens: &self.tokens,
                checkpoints: &self.checkpoints,
                digest: &bitrot_sanitation::adapters::SystemDigest,
                env: &self.env,
            };
            let host = RecordingHost::new();
            let cx = ExecCx {
                ports: &ports,
                host: &host,
                object: ObjectId(7),
                type_key: "branch",
                item: None,
                clock: &self.clock,
                brot_version: "0.5.0",
                manifests: &[],
            };
            BranchType.execute(
                &bitrot_sanitation_core::fakes::approve_plan_for_test(plan, &[]),
                &cx,
            )
        }
    }

    fn view(loc: &Locator) -> ObjectView<'_> {
        ObjectView {
            id: ObjectId(7),
            locator: loc,
            stored: Status::Active,
            commands: &bitrot_sanitation_core::model::ObjectCommands::NONE,
        }
    }

    /// A repository with a local bare remote `origin` that holds `main`.
    fn with_remote(label: &str) -> Repo {
        let repo = Repo::init(label);
        repo.add_bare_remote("origin");
        repo.push("origin", "main");
        repo.git(&["fetch", "-q", "origin"]);
        repo
    }

    /// P05-TS02 (`branch` C9 fixture) + P36 Q2 (Pushed != Done): a branch
    /// pushed without merging refuses `BROT504:unmerged`; once merged into
    /// `main`, it passes brot's check and is deleted with its backup ref;
    /// `branch.<name>` is removed; refs differ only by the plan's footprint.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts17_a_pushed_branch_without_upstream_is_deleted_with_its_backup_ref() {
        let repo = with_remote("cb-e2e");
        repo.git(&["switch", "-q", "-c", "topic"]);
        let tip = repo.commit("t", "t\n", "topic work");
        repo.git(&["push", "-q", "origin", "topic"]);
        repo.git(&["switch", "-q", "main"]);
        repo.git(&["config", "branch.topic.description", "work"]);
        let real = Real::new();
        let loc = real.locator(&repo, "topic");
        // Pushed != Done: unmerged pushed branch refuses with BROT504:unmerged.
        assert_eq!(
            real.check(&loc).keys(),
            [bitrot_sanitation_core::clean::RefusalKey::Unmerged]
        );
        // Once merged into main, it passes and deletes with its backup ref.
        repo.git(&["merge", "-q", "--ff-only", "topic"]);
        assert!(real.check(&loc).passes(), "{:?}", real.check(&loc));
        let before = refs_of(&repo);
        let plan = real.plan(&loc);
        assert_eq!(refs_of(&repo), before, "plan_clean changes nothing");
        let restore = plan
            .lists
            .restore_command
            .clone()
            .expect("a restore command");
        let out = real.execute(plan).expect("execute");
        assert!(out.exit.is_none());
        let after = refs_of(&repo);
        let mut want: Vec<String> = before
            .lines()
            .filter(|l| !l.starts_with("refs/heads/topic "))
            .map(str::to_owned)
            .collect();
        want.push(format!("refs/brot/backup/7/1 {tip}"));
        want.sort();
        let mut got: Vec<String> = after.lines().map(str::to_owned).collect();
        got.sort();
        assert_eq!(got, want);
        let section = support::repo::git_cmd(&repo.path)
            .args(["config", "--get-regexp", "^branch\\.topic\\."])
            .output()
            .expect("git runs");
        assert!(section.stdout.is_empty(), "branch.topic is removed");
        assert_eq!(
            BranchType.locate(&loc, &real.local()).unwrap(),
            bitrot_sanitation_core::types::Existence::Gone
        );

        // P23: local branch `backup-ref` prints `brot object restore obj_7`,
        // and the retained backup ref restores the branch at its exact tip.
        assert_eq!(restore, "brot object restore obj_7");
        repo.git(&["branch", "topic", "refs/brot/backup/7/1"]);
        assert_eq!(repo.git(&["rev-parse", "refs/heads/topic"]), tip);
    }

    /// P05-TS17: checked out in a worktree refuses `checked-out`; a
    /// symbolic `refs/heads/<name>` refuses `symbolic-ref`; a branch on no
    /// remote and not merged refuses `unmerged`.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts17_real_refusals() {
        let repo = with_remote("cb-refuse");
        let real = Real::new();
        repo.add_worktree("wt", "busy");
        let busy = real.locator(&repo, "busy");
        assert!(real.check(&busy).keys().contains(&RefusalKey::CheckedOut));

        repo.git(&["branch", "valuable"]);
        repo.git(&["symbolic-ref", "refs/heads/alias", "refs/heads/valuable"]);
        let alias = real.locator(&repo, "alias");
        assert_eq!(real.check(&alias).keys(), [RefusalKey::SymbolicRef]);

        repo.git(&["switch", "-q", "-c", "lonely"]);
        repo.commit("l", "l\n", "local only");
        repo.git(&["switch", "-q", "main"]);
        let lonely = real.locator(&repo, "lonely");
        assert_eq!(real.check(&lonely).keys(), [RefusalKey::Unmerged]);

        // Merged into the primary HEAD (no upstream): passes.
        repo.git(&["branch", "done"]);
        let done = real.locator(&repo, "done");
        assert!(real.check(&done).passes());
    }

    /// P05-TS17: brot plans at A, another process advances the branch to B
    /// before the transaction: no backup ref, nothing deleted, `BROT509`.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts17_a_branch_moved_after_the_plan_is_brot509() {
        let repo = with_remote("cb-race");
        repo.git(&["branch", "topic"]);
        let real = Real::new();
        let loc = real.locator(&repo, "topic");
        let plan = real.plan(&loc);
        repo.git(&["switch", "-q", "topic"]);
        repo.commit("b", "b\n", "moved on");
        repo.git(&["switch", "-q", "main"]);
        let before = refs_of(&repo);
        let e = real.execute(plan).unwrap_err();
        assert_eq!(e.error.code, ErrorCode::TargetChanged, "{:?}", e.error);
        assert_eq!(refs_of(&repo), before);
    }

    /// P05-TS21 (real partial clone): the git calls of a branch check make
    /// no connection and write no object. The remote's `uploadpack` is a
    /// script that logs any connection; the object count is compared.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn ts21_a_partial_clone_is_never_fetched_from() {
        let src = source("cb-net");
        for configured in [true, false] {
            let f = if configured {
                let p = src.clone_as("partial", &["--filter=blob:none", "--no-checkout"]);
                p.git(&["branch", "topic", "origin/topic"]);
                p
            } else {
                filtered(&src)
            };
            let log = f.root.join(format!("connections-{configured}.log"));
            let logger = f.root.join(format!("upload-pack-{configured}"));
            std::fs::write(
                &logger,
                format!("#!/bin/sh\necho \"$@\" >>'{}'\nexit 1\n", log.display()),
            )
            .unwrap();
            std::fs::set_permissions(&logger, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
            f.git(&[
                "config",
                "remote.origin.uploadpack",
                logger.to_str().unwrap(),
            ]);
            let count = || f.git(&["count-objects", "-v"]);
            let objects = count();
            let real = Real::new();
            let loc = real.locator(&f, "topic");
            let c = real.check(&loc);
            assert!(c.keys().contains(&RefusalKey::PartialClone), "{c:?}");
            assert!(!log.exists(), "no connection was made");
            assert_eq!(count(), objects, "no object was written");
        }
    }

    /// A transaction whose reply is cut short (the stub `git` runs the real
    /// `update-ref --stdin` and drops its stdout): brot reads the backup
    /// ref, finds it at the planned commit, and finishes as cleaned with
    /// the error.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn an_uncertain_transaction_is_settled_by_the_backup_ref() {
        let repo = with_remote("cb-uncertain");
        repo.git(&["branch", "topic"]);
        let tip = repo.git(&["rev-parse", "topic"]);
        let real = Real::new();
        let loc = real.locator(&repo, "topic");
        let plan = real.plan(&loc);
        let which = std::process::Command::new("sh")
            .args(["-c", "command -v git"])
            .output()
            .expect("sh runs");
        let real_git = String::from_utf8(which.stdout)
            .expect("UTF-8")
            .trim()
            .to_owned();
        let stubs = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bin");
        let mut path = OsString::from(stubs);
        path.push(":");
        path.push(std::env::var_os("PATH").expect("PATH"));
        let mut parent: Vec<(OsString, OsString)> =
            std::env::vars_os().filter(|(k, _)| k != "PATH").collect();
        parent.extend([
            ("PATH".into(), path),
            ("STUB_GIT_REAL".into(), real_git.into()),
            ("STUB_GIT_SILENCE".into(), "update-ref".into()),
        ]);
        let git = BoundedGit::system().with_env(parent);
        let out = real.execute_with(plan, &git).expect("finishes");
        assert_eq!(out.end, Some(bitrot_sanitation_core::clean::End::Cleaned));
        let exit = out.exit.expect("the cut reply is the exit error");
        assert!(
            exit.message.contains("without reporting a commit"),
            "{}",
            exit.message
        );
        assert_eq!(repo.git(&["rev-parse", "refs/brot/backup/7/1"]), tip);
        assert!(repo.git(&["branch", "--list", "topic"]).is_empty());
    }

    /// The branch check reads the worktree listing through lane C2's
    /// identity proof: a bare repository and a `--separate-git-dir`
    /// repository pass it, and a branch checked out in a linked worktree
    /// is still found.
    #[test]
    #[ignore = "slow: run with `just test-slow`"]
    fn bare_and_separate_git_dir_repositories_find_a_checked_out_branch() {
        let src = Repo::init("cb-bare-src");
        src.git(&["branch", "busy"]);
        src.git(&["branch", "idle"]);
        let real = Real::new();

        // A bare clone with a linked worktree on `busy`.
        let bare_dir = src.root.join("bare.git");
        support::repo::git(
            &src.root,
            &[
                "clone",
                "-q",
                "--bare",
                src.path.to_str().unwrap(),
                bare_dir.to_str().unwrap(),
            ],
        );
        let wt = src.root.join("bare-wt");
        support::repo::git(
            &bare_dir,
            &["worktree", "add", "-q", wt.to_str().unwrap(), "busy"],
        );
        let bare = Repo::at(&src.root, &bare_dir);
        let busy = real.locator(&bare, "busy");
        assert!(real.check(&busy).keys().contains(&RefusalKey::CheckedOut));
        let idle = real.locator(&bare, "idle");
        assert!(!real.check(&idle).keys().contains(&RefusalKey::CheckedOut));

        // A repository whose git directory is elsewhere.
        let work = src.root.join("sep-work");
        let gitdir = src.root.join("sep.git");
        support::repo::git(
            &src.root,
            &[
                "clone",
                "-q",
                "--separate-git-dir",
                gitdir.to_str().unwrap(),
                src.path.to_str().unwrap(),
                work.to_str().unwrap(),
            ],
        );
        let sep = Repo::at(&src.root, &work);
        sep.git(&["branch", "busy", "origin/busy"]);
        sep.git(&["branch", "idle", "origin/idle"]);
        sep.add_worktree("sep-wt", "side");
        support::repo::git(&src.root.join("sep-wt"), &["switch", "-q", "busy"]);
        let busy = real.locator(&sep, "busy");
        assert!(real.check(&busy).keys().contains(&RefusalKey::CheckedOut));
        let idle = real.locator(&sep, "idle");
        assert!(!real.check(&idle).keys().contains(&RefusalKey::CheckedOut));
    }
}
