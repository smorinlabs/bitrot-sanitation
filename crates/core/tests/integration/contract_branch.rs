//! P05-TS01 (design §6.3) for `branch` (local and remote) and `pr`, against
//! the recording fakes. Lane C1.
//!
//! The semantic `FakeGit` answers `canonicalize` and `locate`; the
//! argument-level `FakeGitRun` answers `check`, `plan_clean` and `execute`.

use std::collections::{BTreeMap, BTreeSet};

use bitrot_sanitation_core::clean::RefusalKey;
use bitrot_sanitation_core::config::DeleteMode;
use bitrot_sanitation_core::fakes::FakeRepo;
use bitrot_sanitation_core::model::ConditionKind;
use bitrot_sanitation_core::ports::{BranchPrInfo, GitEnd, GitOutput, PrState};
use bitrot_sanitation_core::types::contract::{
    CleanCase, ContractWorld, Post, TypeFixtures, assert_object_type_contract,
};
use bitrot_sanitation_core::types::{BranchType, PrType, RawLocator};

const URL: &str = "https://github.com/o/r/pull/7";

fn sha(c: char) -> String {
    c.to_string().repeat(40)
}

fn exit(code: i32) -> GitOutput {
    GitOutput {
        end: GitEnd::Exit(code),
        stdout: Vec::new(),
        stderr: Vec::new(),
    }
}

/// `/r` with `refs/heads/topic` and `refs/remotes/origin/fix`.
fn repo_world() -> ContractWorld {
    let w = ContractWorld::default();
    w.fs.dir("/r/.git/objects");
    w.git.repo(FakeRepo {
        common_dir: "/r/.git".into(),
        worktrees: vec!["/r".into()],
        remotes: BTreeMap::from([(
            "origin".to_owned(),
            "https://example.invalid/o/r".to_owned(),
        )]),
        refs: BTreeSet::from([
            "refs/heads/main".to_owned(),
            "refs/heads/topic".to_owned(),
            "refs/remotes/origin/fix".to_owned(),
        ]),
    });
    w
}

/// The remote branch `fix` on `origin`, its tracking ref at `c…c`.
fn remote_world() -> ContractWorld {
    let w = repo_world();
    w.git_run
        .on(&["symbolic-ref", "-q", "refs/remotes/origin/fix"], exit(1));
    w.git_run.on(
        &["rev-parse", "--verify", "--quiet"],
        GitOutput::ok(format!("{}\n", sha('c'))),
    );
    w
}

fn remote_raw() -> RawLocator {
    let mut raw = RawLocator::new("fix", "/r");
    raw.remote = Some("origin".to_owned());
    raw
}

/// A remote branch: `print` mode stays local-only with `PrintCommand` (C7, C4);
/// `backup-ref`, `hard`, and already-gone (`MarkOnly`) GitHub remote branches
/// satisfy the full `ObjectType` contract (P31).
fn gh_repo_world() -> ContractWorld {
    let w = ContractWorld::default();
    w.fs.dir("/r/.git/objects");
    w.git.repo(FakeRepo {
        common_dir: "/r/.git".into(),
        worktrees: vec!["/r".into()],
        remotes: BTreeMap::from([("origin".to_owned(), "https://github.com/o/r.git".to_owned())]),
        refs: BTreeSet::from([
            "refs/heads/main".to_owned(),
            "refs/remotes/origin/fix".to_owned(),
        ]),
    });
    w
}

fn gh_remote_world(present: bool) -> ContractWorld {
    let w = gh_repo_world();
    let tip = sha('c');
    w.git_run.on(
        &["remote", "get-url", "--", "origin"],
        GitOutput::ok("https://github.com/o/r.git\n"),
    );
    w.git_run
        .on(&["config", "--get", "extensions.partialclone"], exit(1));
    w.git_run.on(&["config", "--type=bool"], exit(1));
    w.git_run.on(
        &["rev-parse", "--is-shallow-repository"],
        GitOutput::ok("false\n"),
    );
    w.git_run.on(&["rev-list"], GitOutput::ok(""));
    w.git_run
        .on(&["symbolic-ref", "-q", "refs/remotes/origin/fix"], exit(1));
    w.git_run
        .on(&["symbolic-ref", "-q", "refs/remotes/origin/HEAD"], exit(1));
    let ls = if present {
        format!(
            "ref: refs/heads/main\tHEAD\n{}\tHEAD\n{tip}\trefs/heads/fix\n",
            sha('1')
        )
    } else {
        format!("ref: refs/heads/main\tHEAD\n{}\tHEAD\n", sha('1'))
    };
    w.git_run.on(&["ls-remote", "--symref"], GitOutput::ok(ls));
    w.git_run.on(
        &["for-each-ref", "--format=%(refname)", "refs/brot/backup/1/"],
        GitOutput::ok(""),
    );
    w.git_run.on_seq(
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/brot/backup/1/1",
        ],
        vec![
            GitOutput::ok(""),
            GitOutput::ok(format!("refs/brot/backup/1/1 {tip}\n")),
        ],
    );
    w.git_run.on(
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/remotes/origin/fix",
        ],
        GitOutput::ok(""),
    );
    w.git_run.on(
        &["remote", "get-url", "--push", "--all", "--", "origin"],
        GitOutput::ok("https://github.com/o/r.git\n"),
    );
    w.git_run.on(&["rev-parse", "--verify", "--quiet"], exit(1));
    w.git_run.on(&["fetch"], GitOutput::ok(""));
    w.git_run.on(&["push"], GitOutput::ok(""));
    w.forge_effects.branch_prs(
        "o/r",
        "fix",
        vec![BranchPrInfo {
            number: 42,
            url: "https://github.com/o/r/pull/42".into(),
            state: PrState::Merged,
            head_ref_oid: tip,
            merged_at: Some("2026-12-17T00:00:00Z".into()),
            is_cross_repository: Some(false),
            head_repo_owner: Some("o".into()),
        }],
    );
    w
}

#[test]
fn ts01_remote_branch_meets_the_object_type_contract() {
    assert_object_type_contract(
        "branch (remote)",
        || BranchType,
        &TypeFixtures {
            world: repo_world,
            raws: vec![remote_raw()],
            references: Vec::new(),
            cleans: vec![
                CleanCase {
                    label: "print only",
                    world: remote_world,
                    raw: remote_raw(),
                    mode: DeleteMode::Print,
                    cleared: Vec::new(),
                    post: Post::Unchanged,
                    commands: bitrot_sanitation_core::model::ObjectCommands::NONE,
                },
                CleanCase {
                    label: "github merged backup-ref",
                    world: || gh_remote_world(true),
                    raw: remote_raw(),
                    mode: DeleteMode::BackupRef,
                    cleared: Vec::new(),
                    post: Post::Unchanged,
                    commands: bitrot_sanitation_core::model::ObjectCommands::NONE,
                },
                CleanCase {
                    label: "github merged hard",
                    world: || gh_remote_world(true),
                    raw: remote_raw(),
                    mode: DeleteMode::Hard,
                    cleared: Vec::new(),
                    post: Post::Unchanged,
                    commands: bitrot_sanitation_core::model::ObjectCommands::NONE,
                },
                CleanCase {
                    label: "github already absent",
                    world: || gh_remote_world(false),
                    raw: remote_raw(),
                    mode: DeleteMode::BackupRef,
                    cleared: Vec::new(),
                    post: Post::Unchanged,
                    commands: bitrot_sanitation_core::model::ObjectCommands::NONE,
                },
            ],
        },
    );
}

/// A local branch: C1, C2, C3 and C8. Its clean case is below.
#[test]
fn ts01_local_branch_meets_the_object_type_contract() {
    assert_object_type_contract(
        "branch (local)",
        || BranchType,
        &TypeFixtures {
            world: repo_world,
            raws: vec![
                RawLocator::new("topic", "/r"),
                RawLocator::new("refs/heads/topic", "/r"),
            ],
            references: vec![(
                ConditionKind::BranchMerged,
                "refs/heads/topic into refs/heads/main in /r/.git".to_owned(),
            )],
            cleans: Vec::new(),
        },
    );
}

/// C1 and C2 for both kinds of branch: deterministic, idempotent from the
/// stored `ref` field, and local (no forge, no argument-level git, no
/// mutation).
#[test]
fn branch_c1_c2() {
    use bitrot_sanitation_core::types::ObjectType;
    for raw in [
        RawLocator::new("topic", "/r"),
        RawLocator::new("refs/heads/topic", "/r"),
        remote_raw(),
    ] {
        let w = repo_world();
        let once = BranchType.canonicalize(&raw, &w.ports()).unwrap();
        assert_eq!(once, BranchType.canonicalize(&raw, &w.ports()).unwrap());
        let mut again = raw.clone();
        again.input = once.fields["ref"].clone();
        assert_eq!(BranchType.canonicalize(&again, &w.ports()).unwrap(), once);
        let _ = BranchType.locate(&once, &w.ports());
        assert!(w.git_run.calls().is_empty());
        assert!(w.forge.calls().is_empty() && w.forge_effects.calls().is_empty());
        assert!(w.fs.mutations().is_empty());
    }
}

/// A merged local branch, end to end: the clean deletes it with a backup
/// ref (C4, C5, C9).
fn local_world() -> ContractWorld {
    let w = repo_world();
    let g = &w.git_run;
    g.on(&["symbolic-ref", "-q", "refs/heads/topic"], exit(1));
    g.on(
        &["rev-parse", "--verify", "--quiet"],
        GitOutput::ok(format!("{}\n", sha('a'))),
    );
    g.on(&["config", "--get", "extensions.partialclone"], exit(1));
    g.on(&["config", "--type=bool"], exit(1));
    g.on(
        &["rev-parse", "--is-shallow-repository"],
        GitOutput::ok("false\n"),
    );
    g.on(&["rev-list"], GitOutput::ok(""));
    g.on(
        &["worktree", "list"],
        GitOutput::ok("worktree /r\0HEAD x\0branch refs/heads/main\0\0"),
    );
    g.on(&["config", "--get", "branch.topic.remote"], exit(1));
    g.on(&["symbolic-ref", "-q", "refs/remotes/origin/HEAD"], exit(1));
    g.on(&["config", "--get", "init.defaultBranch"], exit(1));
    g.on(
        &["symbolic-ref", "-q", "HEAD"],
        GitOutput::ok("refs/heads/main\n"),
    );
    g.on(&["merge-base", "--is-ancestor"], exit(0));
    g.on(
        &["for-each-ref", "--format=%(refname)", "refs/brot/backup/1/"],
        GitOutput::ok(""),
    );
    g.on(&["config", "--remove-section"], exit(0));
    g.repo("/r/.git", &[("refs/heads/topic", &sha('a'))]);
    let git = std::sync::Arc::clone(&w.git);
    g.then(&["update-ref"], move || {
        git.remove_ref("/r/.git", "refs/heads/topic");
    });
    w
}

/// The local branch's clean case: a hook on the transaction deletes the
/// branch from `FakeGit` too, so `locate` (C7) sees what `execute` did.
#[test]
fn ts01_local_branch_clean_case() {
    assert_object_type_contract(
        "branch (local)",
        || BranchType,
        &TypeFixtures {
            world: repo_world,
            raws: Vec::new(),
            references: Vec::new(),
            cleans: vec![CleanCase {
                label: "merged",
                world: local_world,
                raw: RawLocator::new("topic", "/r"),
                mode: DeleteMode::Quarantine,
                cleared: Vec::new(),
                post: Post::Gone,
                commands: bitrot_sanitation_core::model::ObjectCommands::NONE,
            }],
        },
    );
}

fn pr_world(state: PrState) -> ContractWorld {
    let w = ContractWorld::default();
    w.forge_effects.pr(URL, state);
    w
}

/// A PR: open (refuses `BROT504:pr-open` until cleared, then closed by
/// `GhPrClose`), merged and closed (`MarkOnly`, zero refusals); a closed PR
/// still locates as it did (C7).
#[test]
fn ts01_pr_meets_the_object_type_contract() {
    assert_object_type_contract(
        "pr",
        || PrType,
        &TypeFixtures {
            world: ContractWorld::default,
            raws: vec![RawLocator::new(URL, "/w")],
            references: vec![(ConditionKind::PrMergedOrClosed, URL.to_owned())],
            cleans: vec![
                CleanCase {
                    label: "open",
                    world: || pr_world(PrState::Open),
                    raw: RawLocator::new(URL, "/w"),
                    mode: DeleteMode::Close,
                    cleared: vec![RefusalKey::PrOpen],
                    post: Post::Unchanged,
                    commands: bitrot_sanitation_core::model::ObjectCommands::NONE,
                },
                CleanCase {
                    label: "merged",
                    world: || pr_world(PrState::Merged),
                    raw: RawLocator::new(URL, "/w"),
                    mode: DeleteMode::Close,
                    cleared: Vec::new(),
                    post: Post::Unchanged,
                    commands: bitrot_sanitation_core::model::ObjectCommands::NONE,
                },
                CleanCase {
                    label: "closed",
                    world: || pr_world(PrState::Closed),
                    raw: RawLocator::new(URL, "/w"),
                    mode: DeleteMode::Close,
                    cleared: Vec::new(),
                    post: Post::Unchanged,
                    commands: bitrot_sanitation_core::model::ObjectCommands::NONE,
                },
            ],
        },
    );
}
