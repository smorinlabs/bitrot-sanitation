//! P05-TS01 (design §6.3, C1–C9 but C6) for `worktree`, against the
//! recording fakes, with the completeness calls of lane C1 scripted
//! exactly. `FakeGitRun` answers by argument prefix only; `worktree list`
//! is a sequence: listed for the check, the two plans and the effect's
//! first read, and gone after `git worktree remove`.

use std::path::PathBuf;
use std::sync::Arc;

use bitrot_sanitation_core::clean::RefusalKey;
use bitrot_sanitation_core::config::DeleteMode;
use bitrot_sanitation_core::fakes::{FakeRepo, FsOp};
use bitrot_sanitation_core::model::{ConditionKind, ObjectId, Status};
use bitrot_sanitation_core::ports::{GitEnd, GitOutput};
use bitrot_sanitation_core::types::contract::{
    CleanCase, ContractWorld, Post, TypeFixtures, assert_object_type_contract,
};
use bitrot_sanitation_core::types::{ObjectType, ObjectView, RawLocator, WorktreeType};

const H: &str = "1111111111111111111111111111111111111111";
const P: &str = "2222222222222222222222222222222222222222";
const WT: &str = "/w/wt";
const COMMON: &str = "/r/.git";
const ENTRY: &str = "/r/.git/worktrees/wt";

fn exit(code: i32, stdout: &str) -> GitOutput {
    GitOutput {
        end: GitEnd::Exit(code),
        stdout: stdout.as_bytes().to_vec(),
        stderr: Vec::new(),
    }
}

fn listing(extra: &str) -> GitOutput {
    GitOutput::ok(format!(
        "worktree /r\0HEAD {H}\0branch refs/heads/main\0\0worktree {WT}\0HEAD {H}\0branch refs/heads/topic\0{extra}\0"
    ))
}

fn primary_only() -> GitOutput {
    GitOutput::ok(format!("worktree /r\0HEAD {H}\0branch refs/heads/main\0\0"))
}

/// A repository `/r` with the linked worktree `/w/wt`, complete history,
/// clean and pushed; `git worktree remove` deletes the directory. `first`
/// scripts win over the defaults.
fn world(live: bool, list_extra: &str, first: &[(&[&str], GitOutput)]) -> ContractWorld {
    let w = ContractWorld::default();
    w.git.repo(FakeRepo {
        common_dir: COMMON.into(),
        worktrees: vec!["/r".into(), WT.into()],
        ..FakeRepo::default()
    });
    w.fs.dir("/r/.git/objects/pack")
        .dir("/r/.git/objects/ab")
        .dir("/r/.git/objects/info")
        .dir("/r/.git/info")
        .dir(ENTRY)
        .dir(WT)
        .file("/w/wt/.git")
        .file("/w/wt/a");
    w.fs.write(format!("{ENTRY}/gitdir"), b"/w/wt/.git\n");
    if !live {
        // The directory is removed by hand after registration: the check's
        // first `fstatat` of it finds it gone.
        let fs = Arc::clone(&w.fs);
        w.fs.before(FsOp::StatAt, WT, move |_| {
            fs.remove(WT);
        });
    }
    let g = &w.git_run;
    for (prefix, out) in first {
        g.on(prefix, out.clone());
    }
    let listed = listing(list_extra);
    g.on_seq(
        &["worktree", "list"],
        vec![
            listed.clone(),
            listed.clone(),
            listed.clone(),
            listed,
            primary_only(),
        ],
    );
    let fs = Arc::clone(&w.fs);
    g.on(&["worktree", "remove"], GitOutput::ok(""));
    g.then(&["worktree", "remove"], move || {
        fs.remove(WT);
    });
    // The worktree's reads.
    g.on(
        &["rev-parse", "--git-dir"],
        GitOutput::ok(format!("{ENTRY}\n")),
    );
    g.on(&["rev-parse", "--verify"], GitOutput::ok(format!("{H}\n")));
    g.on(
        &["for-each-ref", "--format=%(objectname) %(refname)"],
        GitOutput::ok(""),
    );
    g.on(&["status"], GitOutput::ok(""));
    g.on(&["ls-files", "-v"], GitOutput::ok("H a\0"));
    g.on(
        &["ls-files", "--stage"],
        GitOutput::ok("100644 aaaa 0\ta\0"),
    );
    g.on(&["rev-list", "HEAD"], GitOutput::ok(""));
    g.on(&["rev-list", "--all"], GitOutput::ok(""));
    g.on(&["diff-index"], GitOutput::ok(""));
    g.on(&["diff", "--cached"], GitOutput::ok(""));
    g.on(&["diff"], GitOutput::ok(""));
    g.on(&["ls-files", "--others"], GitOutput::ok(""));
    // Lane C1's completeness calls and the backup-ref numbering.
    g.on(&["config", "--get", "extensions.partialclone"], exit(1, ""));
    g.on(&["config", "--get"], exit(1, ""));
    g.on(&["config", "--type=bool"], exit(1, ""));
    g.on(&["remote", "get-url"], exit(2, ""));
    g.on(
        &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"],
        exit(1, ""),
    );
    g.on(
        &["symbolic-ref", "-q", "HEAD"],
        GitOutput::ok("refs/heads/main\n"),
    );
    g.on(&["merge-base", "--is-ancestor"], GitOutput::ok(""));
    g.on(
        &["rev-parse", "--is-shallow-repository"],
        GitOutput::ok("false\n"),
    );
    g.on(&["rev-list", "--objects"], GitOutput::ok(""));
    g.on(&["for-each-ref", "--format=%(refname)"], GitOutput::ok(""));
    // The refs `update-ref --stdin` verifies, where it runs.
    g.repo(
        if live { WT } else { ENTRY },
        &[("HEAD", H), ("refs/worktree/saved", P)],
    );
    w
}

fn live() -> ContractWorld {
    world(true, "", &[])
}

fn case(label: &'static str, world: fn() -> ContractWorld, cleared: Vec<RefusalKey>) -> CleanCase {
    CleanCase {
        label,
        world,
        raw: RawLocator::new(WT, "/w"),
        mode: DeleteMode::Quarantine,
        cleared,
        post: Post::Gone,
        commands: bitrot_sanitation_core::model::ObjectCommands::NONE,
    }
}

const SUB_STAGE: &str = "100644 aaaa 0\ta\x00160000 bbbb 0\tsub\0";

#[test]
fn worktree_meets_the_object_type_contract() {
    assert_object_type_contract(
        "worktree",
        || WorktreeType,
        &TypeFixtures {
            world: live,
            raws: vec![RawLocator::new(WT, "/w"), RawLocator::new("/w/wt/a", "/w")],
            references: vec![(ConditionKind::PathAbsent, WT.to_owned())],
            cleans: vec![
                case("clean and pushed", live, vec![]),
                case(
                    "a private ref",
                    || {
                        world(
                            true,
                            "",
                            &[(
                                &["for-each-ref", "--format=%(objectname) %(refname)"],
                                GitOutput::ok(format!("{P} refs/worktree/saved\n")),
                            )],
                        )
                    },
                    vec![],
                ),
                case(
                    "a dirty tree cleared (the passing repeat drops --force; see ts07_*)",
                    || world(true, "", &[(&["status"], GitOutput::ok("? u.txt\0"))]),
                    vec![RefusalKey::DirtyTree],
                ),
                case(
                    "a submodule cleared (the passing repeat drops --force; see ts07_*)",
                    || {
                        let w = world(
                            true,
                            "",
                            &[(&["ls-files", "--stage"], GitOutput::ok(SUB_STAGE))],
                        );
                        w.fs.file("/w/wt/sub/.git");
                        w
                    },
                    vec![RefusalKey::Submodules],
                ),
                case(
                    "a submodule commit on no remote-tracking branch, both keys",
                    || {
                        let w = world(
                            true,
                            "",
                            &[
                                (&["ls-files", "--stage"], GitOutput::ok(SUB_STAGE)),
                                (&["rev-list", "--all"], GitOutput::ok(format!("{P}\n"))),
                            ],
                        );
                        w.fs.file("/w/wt/sub/.git");
                        w
                    },
                    vec![RefusalKey::Submodules, RefusalKey::SubmoduleUnpushedCommits],
                ),
                case(
                    "unpushed commits, no --force",
                    || {
                        world(
                            true,
                            "",
                            &[(&["rev-list", "HEAD"], GitOutput::ok(format!("{P}\n")))],
                        )
                    },
                    vec![RefusalKey::UnpushedCommits],
                ),
                case("a stale entry", || world(false, "prunable\0", &[]), vec![]),
                case(
                    "a stale entry with staged changes, dirty-tree alone",
                    || {
                        world(
                            false,
                            "prunable\0",
                            &[(&["diff-index"], GitOutput::ok("A\0staged.txt\0"))],
                        )
                    },
                    vec![RefusalKey::DirtyTree],
                ),
            ],
        },
    );
}

fn check_of(w: &ContractWorld) -> bitrot_sanitation_core::clean::TypeCheck {
    let loc = WorktreeType
        .canonicalize(&RawLocator::new(WT, "/w"), &w.ports())
        .expect("canonicalize");
    let _ = WorktreeType.locate(&loc, &w.ports());
    let obj = ObjectView {
        id: ObjectId(1),
        locator: &loc,
        stored: Status::Active,
        commands: &bitrot_sanitation_core::model::ObjectCommands::NONE,
    };
    WorktreeType.check(&obj, &w.check_ports()).expect("check")
}

/// C9, the fixtures the contract cannot run: a stale entry whose
/// `modules/` is not empty (refused whatever is named, P12) and a locked
/// worktree (never overridable).
#[test]
fn a_stale_entry_with_modules_and_a_locked_worktree_are_refused() {
    let w = world(false, "prunable\0", &[]);
    w.fs.dir(format!("{ENTRY}/modules/sub"));
    let c = check_of(&w);
    assert!(c.stale_entry);
    assert_eq!(c.keys(), [RefusalKey::Submodules]);
    // In this plan no key selects --force and `submodules` stops the run
    // at stage 4 (lane D), so it is never executed.
    let w = world(true, "locked\0", &[]);
    let c = check_of(&w);
    assert_eq!(c.keys(), [RefusalKey::Locked]);
    assert!(RefusalKey::Locked.never_overridable());
}

/// C4/C5 on the git side: every call of the check and the plan is a read
/// in its class; none fetches or pushes.
#[test]
fn the_check_and_the_plan_only_read() {
    let w = live();
    let _ = check_of(&w);
    let loc = WorktreeType
        .canonicalize(&RawLocator::new(WT, "/w"), &w.ports())
        .unwrap();
    let obj = ObjectView {
        id: ObjectId(1),
        locator: &loc,
        stored: Status::Active,
        commands: &bitrot_sanitation_core::model::ObjectCommands::NONE,
    };
    let plan = WorktreeType
        .plan_clean(&obj, DeleteMode::Archive, &w.plan_ports())
        .unwrap();
    assert_eq!(
        plan.mode,
        Some(DeleteMode::Archive),
        "a live worktree defaults to archive"
    );
    let refs: Vec<PathBuf> = vec![PathBuf::from(WT)];
    assert_eq!(
        plan.roots
            .iter()
            .map(|r| r.path.clone())
            .collect::<Vec<_>>(),
        refs
    );
    use bitrot_sanitation_core::ports::GitClass;
    for c in w.git_run.calls() {
        assert!(
            matches!(c.class, GitClass::Read | GitClass::Completeness),
            "{c:?}"
        );
        assert!(!matches!(c.args[0].as_str(), "fetch" | "push"));
    }
}
