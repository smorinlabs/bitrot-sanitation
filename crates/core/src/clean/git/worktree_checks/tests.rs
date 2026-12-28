//! Fake-level tests of the worktree check, plan and removal effect
//! (P05-TS11, P05-TS25, P05-TS14, P05-TS07 lines of lane C2). The
//! completeness check and the backup-ref numbering are C1's; these tests
//! pass stubs for them (`check_with`, `plan_with`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::*;
use crate::clean::git::removal::plan_with;
use crate::clean::model::{ApprovedPlan, CleanPlan, Effect, End, PhaseMarker};
use crate::clean::{Checkpoint, effects};
use crate::fakes::{HostCall, RecordingHost};
use crate::model::{ObjectId, Status as ObjStatus};
use crate::ports::{GitClass, GitEnd, GitOutput};
use crate::types::contract::ContractWorld;
use crate::types::{ExecCx, Locator, ObjectView};

const H: &str = "1111111111111111111111111111111111111111";
const P: &str = "2222222222222222222222222222222222222222";
const WT: &str = "/w/wt";
const COMMON: &str = "/r/.git";
const ENTRY: &str = "/r/.git/worktrees/wt";

fn locator() -> Locator {
    Locator {
        type_key: "worktree",
        subtype: None,
        key: format!("worktree:{WT}?repo={COMMON}"),
        fields: [
            ("path".to_owned(), WT.to_owned()),
            ("repo".to_owned(), COMMON.to_owned()),
        ]
        .into_iter()
        .collect(),
    }
}

fn exit(code: i32, stdout: &str, stderr: &str) -> GitOutput {
    GitOutput {
        end: GitEnd::Exit(code),
        stdout: stdout.as_bytes().to_vec(),
        stderr: stderr.as_bytes().to_vec(),
    }
}

fn listing(extra: &str) -> String {
    format!(
        "worktree /r\0HEAD {H}\0branch refs/heads/main\0\0worktree {WT}\0HEAD {H}\0branch refs/heads/topic\0{extra}\0"
    )
}

fn primary_only() -> String {
    format!("worktree /r\0HEAD {H}\0branch refs/heads/main\0\0")
}

/// A clean, pushed linked worktree at `/w/wt` of `/r`.
fn live() -> ContractWorld {
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir(WT).file("/w/wt/.git").file("/w/wt/a");
    w.fs.write(format!("{ENTRY}/gitdir"), b"/w/wt/.git\n");
    script_common(&w, &listing(""));
    let g = &w.git_run;
    g.on(
        &["rev-parse", "--git-dir"],
        GitOutput::ok(format!("{ENTRY}\n")),
    );
    g.on(&["status"], GitOutput::ok(""));
    g.on(&["ls-files", "-v"], GitOutput::ok("H a\0"));
    g.on(
        &["ls-files", "--stage"],
        GitOutput::ok("100644 aaaa 0\ta\0"),
    );
    g.on(&["rev-list", "HEAD"], GitOutput::ok(""));
    w
}

/// A worktree whose directory was removed by hand; git still lists it.
fn stale() -> ContractWorld {
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir("/w");
    w.fs.write(format!("{ENTRY}/gitdir"), b"/w/wt/.git\n");
    script_common(
        &w,
        &listing("prunable gitdir file points to non-existent location\0"),
    );
    w.git_run.on(&["diff-index"], GitOutput::ok(""));
    w.git_run.on(&["rev-list", "HEAD"], GitOutput::ok(""));
    w
}

fn script_common(w: &ContractWorld, list: &str) {
    let g = &w.git_run;
    g.on(&["worktree", "list"], GitOutput::ok(list.to_owned()));
    g.on(&["rev-parse", "--verify"], GitOutput::ok(format!("{H}\n")));
    g.on(&["for-each-ref"], GitOutput::ok(""));
    g.on(&["config", "--get", "branch.topic.remote"], exit(1, "", ""));
    g.on(
        &["symbolic-ref", "-q", "HEAD"],
        GitOutput::ok("refs/heads/main\n"),
    );
    g.on(&["merge-base", "--is-ancestor"], GitOutput::ok(""));
    g.on(&["remote", "get-url"], exit(2, "", ""));
}

fn complete(_: &Path, _: &[&str], _: &CheckPorts<'_>) -> Result<Option<Refusal>, BrotError> {
    Ok(None)
}

fn incomplete(c: &Path, shas: &[&str], _: &CheckPorts<'_>) -> Result<Option<Refusal>, BrotError> {
    Ok(Some(Refusal {
        key: RefusalKey::PartialClone,
        message: "partial".into(),
        evidence: std::iter::once(c.display().to_string())
            .chain(shas.iter().map(|s| (*s).to_owned()))
            .collect(),
    }))
}

fn run_check(w: &ContractWorld) -> Result<TypeCheck, BrotError> {
    let loc = locator();
    let obj = ObjectView {
        id: ObjectId(9),
        locator: &loc,
        stored: ObjStatus::Active,
        commands: &crate::model::ObjectCommands::NONE,
    };
    check_with(&obj, &w.check_ports(), complete)
}

fn keys(w: &ContractWorld) -> Vec<RefusalKey> {
    run_check(w).unwrap().keys()
}

fn next_ref(_: &Path, id: ObjectId, _: &dyn GitRunPort) -> Result<String, BrotError> {
    Ok(format!("refs/brot/backup/{}/3", id.0))
}

fn plan(w: &ContractWorld) -> CleanPlan {
    let loc = locator();
    let obj = ObjectView {
        id: ObjectId(9),
        locator: &loc,
        stored: ObjStatus::Active,
        commands: &crate::model::ObjectCommands::NONE,
    };
    plan_with(&obj, &w.plan_ports(), next_ref).unwrap()
}

// --- P05-TS11: the checks -------------------------------------------------

#[test]
fn ts11_a_clean_pushed_worktree_passes_with_read_only_calls() {
    let w = live();
    let c = run_check(&w).unwrap();
    assert!(c.passes(), "{c:?}");
    assert!(!c.stale_entry);
    let calls = w.git_run.calls();
    assert!(calls.iter().all(|c| c.class == GitClass::Read));
    let status = calls.iter().find(|c| c.args[0] == "status").unwrap();
    assert_eq!(status.cwd, PathBuf::from(WT));
    for flag in [
        "--porcelain=v2",
        "--untracked-files=all",
        "--ignore-submodules=none",
    ] {
        assert!(status.args.iter().any(|a| a == flag), "{flag}");
    }
    assert!(
        calls
            .iter()
            .all(|c| c.args[0] != "fetch" && c.args[0] != "push")
    );
}

#[test]
fn ts11_modified_and_untracked_files_refuse_with_dirty_tree_and_are_the_evidence() {
    let w = live_with(&[(
        &["status"],
        GitOutput::ok(format!(
            "1 .M N... 100644 100644 100644 {H} {H} a\0? new file.txt\0"
        )),
    )]);
    let c = run_check(&w).unwrap();
    assert_eq!(c.keys(), [RefusalKey::DirtyTree]);
    assert_eq!(c.refusals[0].evidence, ["a", "new file.txt"]);
}

/// Everything `live` scripts but `status`.
fn script_rest(w: &ContractWorld) {
    script_common(w, &listing(""));
    let g = &w.git_run;
    g.on(
        &["rev-parse", "--git-dir"],
        GitOutput::ok(format!("{ENTRY}\n")),
    );
    g.on(&["status"], GitOutput::ok(""));
    g.on(&["ls-files", "-v"], GitOutput::ok("H a\0"));
    g.on(
        &["ls-files", "--stage"],
        GitOutput::ok("100644 aaaa 0\ta\0"),
    );
    g.on(&["rev-list", "HEAD"], GitOutput::ok(""));
}

/// A world whose first scripts are `first`, then everything else `live`
/// has (the fake answers with the first matching script).
fn live_with(first: &[(&[&str], GitOutput)]) -> ContractWorld {
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir(WT).file("/w/wt/.git").file("/w/wt/a");
    w.fs.write(format!("{ENTRY}/gitdir"), b"/w/wt/.git\n");
    for (prefix, out) in first {
        w.git_run.on(prefix, out.clone());
    }
    script_rest(&w);
    w
}

#[test]
fn ts11_a_locked_worktree_refuses_with_locked() {
    let w = live_with(&[(
        &["worktree", "list"],
        GitOutput::ok(listing("locked on a usb disk\0")),
    )]);
    let c = run_check(&w).unwrap();
    assert_eq!(c.keys(), [RefusalKey::Locked]);
    assert_eq!(c.refusals[0].evidence, ["on a usb disk"]);
    assert!(RefusalKey::Locked.never_overridable());
}

#[test]
fn ts11_an_unborn_head_refuses_and_runs_no_rev_list_of_head() {
    let w = live_with(&[(&["rev-parse", "--verify"], exit(1, "", ""))]);
    assert_eq!(keys(&w), [RefusalKey::UnbornHead]);
    assert!(
        w.git_run
            .calls()
            .iter()
            .all(|c| c.args[..2] != ["rev-list", "HEAD"])
    );
}

#[test]
fn ts11_a_failing_head_read_is_brot103_never_a_pass() {
    let w = live_with(&[(
        &["rev-parse", "--verify"],
        exit(128, "", "fatal: bad object"),
    )]);
    assert_eq!(run_check(&w).unwrap_err().code, ErrorCode::ExternalTool);
    let w = live_with(&[
        (&["merge-base", "--is-ancestor"], exit(1, "", "")),
        (&["rev-list", "HEAD"], exit(128, "", "fatal")),
    ]);
    assert_eq!(run_check(&w).unwrap_err().code, ErrorCode::ExternalTool);
}

#[test]
fn ts11_each_operation_in_progress_refuses() {
    for name in OPERATION_FILES {
        let w = live();
        if name.contains('-') || *name == "sequencer" {
            w.fs.dir(format!("{ENTRY}/{name}"));
        } else {
            w.fs.file(format!("{ENTRY}/{name}"));
        }
        assert_eq!(keys(&w), [RefusalKey::OperationInProgress], "{name}");
    }
}

#[test]
fn ts11_hidden_index_bits_refuse_and_an_absent_sparse_path_passes() {
    let w = live_with(&[(&["ls-files", "-v"], GitOutput::ok("H a\0h b\0"))]);
    assert_eq!(keys(&w), [RefusalKey::HiddenChanges]);
    let w = live_with(&[(&["ls-files", "-v"], GitOutput::ok("H a\0S a\0"))]);
    assert_eq!(keys(&w), [RefusalKey::HiddenChanges]);
    let w = live_with(&[(&["ls-files", "-v"], GitOutput::ok("H a\0S gone/x\0"))]);
    assert!(keys(&w).is_empty());
}

#[test]
fn ts11_an_initialized_submodule_refuses_and_its_unpushed_commits_beside_it() {
    let stage = || GitOutput::ok(format!("100644 aaaa 0\ta\x00160000 {H} 0\tsub\0"));
    // Initialized, all pushed: only `submodules`.
    let w = live_with(&[
        (&["ls-files", "--stage"], stage()),
        (&["rev-list", "--all"], GitOutput::ok("")),
    ]);
    w.fs.file("/w/wt/sub/.git");
    let c = run_check(&w).unwrap();
    assert_eq!(c.keys(), [RefusalKey::Submodules]);
    // A commit on no remote-tracking branch: both keys, the commit listed.
    let w = live_with(&[
        (&["ls-files", "--stage"], stage()),
        (&["rev-list", "--all"], GitOutput::ok(format!("{P}\n"))),
    ]);
    w.fs.file("/w/wt/sub/.git");
    let c = run_check(&w).unwrap();
    assert_eq!(
        c.keys(),
        [RefusalKey::Submodules, RefusalKey::SubmoduleUnpushedCommits]
    );
    assert_eq!(c.refusals[1].evidence, [format!("sub: {P}")]);
    let sub_call = w
        .git_run
        .calls()
        .into_iter()
        .find(|c| c.args[..2] == ["rev-list", "--all"])
        .unwrap();
    assert_eq!(sub_call.cwd, PathBuf::from("/w/wt/sub"));
    assert_eq!(sub_call.args, ["rev-list", "--all", "--not", "--remotes"]);
    // Not initialized (no `.git`): nothing.
    let w = live_with(&[(&["ls-files", "--stage"], stage())]);
    assert!(keys(&w).is_empty());
}

#[test]
fn ts11_commits_on_no_remote_tracking_ref_refuse_with_unpushed_commits() {
    let w = live_with(&[
        (&["merge-base", "--is-ancestor"], exit(1, "", "")),
        (&["rev-list", "HEAD"], GitOutput::ok(format!("{P}\n"))),
    ]);
    let c = run_check(&w).unwrap();
    assert_eq!(c.keys(), [RefusalKey::UnpushedCommits]);
    assert_eq!(c.refusals[0].evidence, [P]);
}

#[test]
fn p36_pushed_worktree_branch_with_open_pr_or_unmerged_refuses_and_merged_pr_passes() {
    use crate::ports::{BranchPrInfo, PrState};

    // 1. Pushed commits (rev-list HEAD --not --remotes is empty) + NOT merged into main + no GitHub remote -> BROT504:unmerged.
    let w = live_with(&[(&["merge-base", "--is-ancestor"], exit(1, "", ""))]);
    let c = run_check(&w).unwrap();
    assert_eq!(c.keys(), [RefusalKey::Unmerged]);

    // 2. Pushed commits + OPEN PR on GitHub -> BROT504:pr-open (Pushed != Done).
    let w = live_with(&[
        (&["merge-base", "--is-ancestor"], exit(1, "", "")),
        (
            &["remote", "get-url", "--", "origin"],
            GitOutput::ok("https://github.com/o/r.git\n"),
        ),
    ]);
    w.forge_effects.add_branch_pr(
        "o/r",
        "topic",
        BranchPrInfo {
            number: 99,
            url: "https://github.com/o/r/pull/99".into(),
            state: PrState::Open,
            head_ref_oid: H.to_owned(),
            merged_at: None,
            is_cross_repository: Some(false),
            head_repo_owner: Some("o".into()),
        },
    );
    let c = run_check(&w).unwrap();
    assert_eq!(c.keys(), [RefusalKey::PrOpen]);

    // 3. Squash-merged PR matching HEAD passes even if rev-list HEAD --not --remotes is non-empty!
    let w = live_with(&[
        (&["merge-base", "--is-ancestor"], exit(1, "", "")),
        (&["rev-list", "HEAD"], GitOutput::ok(format!("{H}\n"))),
        (
            &["remote", "get-url", "--", "origin"],
            GitOutput::ok("https://github.com/o/r.git\n"),
        ),
    ]);
    w.forge_effects.add_branch_pr(
        "o/r",
        "topic",
        BranchPrInfo {
            number: 42,
            url: "https://github.com/o/r/pull/42".into(),
            state: PrState::Merged,
            head_ref_oid: H.to_owned(),
            merged_at: Some("2026-12-19T00:00:00Z".into()),
            is_cross_repository: Some(false),
            head_repo_owner: Some("o".into()),
        },
    );
    let c = run_check(&w).unwrap();
    assert!(c.passes(), "{c:?}");
    assert!(matches!(
        c.proof,
        Some(EndOfLifeProof::MergedPr {
            number: 42,
            exact_sha_match: true,
            ..
        })
    ));
}

#[test]
fn ts11_ignored_files_raise_no_refusal() {
    let w = live_with(&[(&["status"], GitOutput::ok("! .env\0! build/\0"))]);
    // The check does not ask for ignored files; a status that printed them
    // would still not be dirty.
    assert!(keys(&w).is_empty());
}

#[test]
fn ts11_partial_clone_walks_head_and_every_private_ref_in_the_common_dir() {
    let w = live_with(&[(
        &["for-each-ref"],
        GitOutput::ok(format!("{P} refs/worktree/saved\n")),
    )]);
    let loc = locator();
    let obj = ObjectView {
        id: ObjectId(9),
        locator: &loc,
        stored: ObjStatus::Active,
        commands: &crate::model::ObjectCommands::NONE,
    };
    let c = check_with(&obj, &w.check_ports(), incomplete).unwrap();
    assert_eq!(c.keys(), [RefusalKey::PartialClone]);
    assert_eq!(c.refusals[0].evidence, [COMMON, H, P]);
    let fer = w
        .git_run
        .calls()
        .into_iter()
        .find(|c| c.args[0] == "for-each-ref")
        .unwrap();
    assert_eq!(fer.cwd, PathBuf::from(WT));
    assert_eq!(
        &fer.args[2..],
        ["refs/worktree", "refs/bisect", "refs/rewritten"]
    );
}

#[test]
fn ts11_every_refusal_is_collected_in_the_order_of_the_design() {
    let w = live_with(&[
        (&["worktree", "list"], GitOutput::ok(listing("locked\0"))),
        (&["status"], GitOutput::ok("? u\0")),
        (&["merge-base", "--is-ancestor"], exit(1, "", "")),
        (&["rev-list", "HEAD"], GitOutput::ok(format!("{P}\n"))),
    ]);
    w.fs.file(format!("{ENTRY}/MERGE_HEAD"));
    assert_eq!(
        keys(&w),
        [
            RefusalKey::Locked,
            RefusalKey::OperationInProgress,
            RefusalKey::DirtyTree,
            RefusalKey::UnpushedCommits
        ]
    );
}

#[test]
fn a_worktree_git_does_not_list_and_the_primary_are_errors_not_passes() {
    let w = live_with(&[(&["worktree", "list"], GitOutput::ok(primary_only()))]);
    assert_eq!(run_check(&w).unwrap_err().code, ErrorCode::ExternalTool);
    let w = live_with(&[(
        &["worktree", "list"],
        GitOutput::ok(format!("worktree {WT}\0HEAD {H}\0\0")),
    )]);
    let e = run_check(&w).unwrap_err();
    assert!(e.message.contains("primary worktree"), "{e:?}");
}

#[test]
fn the_list_entry_is_found_under_another_spelling_by_identity() {
    // git lists `/w2/wt`, a hard-linked twin of the directory `/w`
    // (another spelling of the same inode, as on a case-insensitive disk).
    let w = live_with(&[(
        &["worktree", "list"],
        GitOutput::ok(format!(
            "worktree /r\0HEAD {H}\0\0worktree /w/./wt\0HEAD {H}\0detached\0\0"
        )),
    )]);
    assert!(run_check(&w).unwrap().passes());
    // Through a symbolic link: the same directory by identity.
    let w = live_with(&[(
        &["worktree", "list"],
        GitOutput::ok(format!(
            "worktree /r\0HEAD {H}\0\0worktree /link/wt\0HEAD {H}\0detached\0\0"
        )),
    )]);
    w.fs.symlink("/link", "/w");
    assert!(run_check(&w).unwrap().passes());
}

// --- P05-TS25: the stale-entry checks --------------------------------------

#[test]
fn ts25_a_stale_entry_is_checked_from_the_entry_alone() {
    let w = stale();
    let c = run_check(&w).unwrap();
    assert!(c.passes(), "{c:?}");
    assert!(c.stale_entry);
    for call in w.git_run.calls() {
        if call.args[0] == "worktree" {
            assert_eq!(call.cwd, PathBuf::from(COMMON));
        } else {
            assert_eq!(call.cwd, PathBuf::from(ENTRY), "{call:?}");
        }
        assert!(!call.cwd.starts_with(format!("{ENTRY}/modules")));
    }
    let di = w
        .git_run
        .calls()
        .into_iter()
        .find(|c| c.args[0] == "diff-index")
        .unwrap();
    assert_eq!(di.git_dir, Some(PathBuf::from(ENTRY)));
    assert_eq!(
        di.args,
        ["diff-index", "--cached", "--name-status", "-z", "HEAD"]
    );
    // None of the reads of a directory run; `rev-list HEAD` reads the
    // repository, in the entry.
    assert!(
        w.git_run
            .calls()
            .iter()
            .all(|c| !matches!(c.args[0].as_str(), "status" | "ls-files")
                && c.args[..2] != ["rev-list", "--all"])
    );
}

#[test]
fn ts25_staged_changes_in_the_entry_refuse_with_dirty_tree() {
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir("/w");
    w.fs.write(format!("{ENTRY}/gitdir"), b"/w/wt/.git\n");
    w.git_run
        .on(&["diff-index"], GitOutput::ok("M\0a\0A\0staged.txt\0"));
    w.git_run.on(&["rev-list", "HEAD"], GitOutput::ok(""));
    script_common(&w, &listing("prunable\0"));
    let c = run_check(&w).unwrap();
    assert_eq!(c.keys(), [RefusalKey::DirtyTree]);
    assert_eq!(c.refusals[0].evidence, ["M a", "A staged.txt"]);
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir("/w");
    w.fs.write(format!("{ENTRY}/gitdir"), b"/w/wt/.git\n");
    w.git_run
        .on(&["diff-index"], exit(128, "", "fatal: bad index"));
    script_common(&w, &listing("prunable\0"));
    assert_eq!(run_check(&w).unwrap_err().code, ErrorCode::ExternalTool);
}

#[test]
fn ts25_a_modules_directory_that_is_not_empty_refuses_with_submodules() {
    type Setup = fn(&ContractWorld);
    let cases: [(&str, Setup); 4] = [
        ("an entry", |w| {
            w.fs.dir(format!("{ENTRY}/modules/sub"));
        }),
        ("a file", |w| {
            w.fs.file(format!("{ENTRY}/modules"));
        }),
        ("a symlink", |w| {
            w.fs.dir("/elsewhere")
                .symlink(format!("{ENTRY}/modules"), "/elsewhere");
        }),
        ("unlistable", |w| {
            w.fs.dir(format!("{ENTRY}/modules"))
                .unsearchable(format!("{ENTRY}/modules"));
        }),
    ];
    for (label, setup) in cases {
        let w = stale();
        setup(&w);
        let c = run_check(&w).unwrap();
        assert_eq!(c.keys(), [RefusalKey::Submodules], "{label}");
        let m = &c.refusals[0].message;
        assert!(m.contains("no override clears"), "{m}");
        assert!(m.contains(&format!("git worktree remove {WT}")), "{m}");
        assert!(m.contains("git worktree prune"), "{m}");
    }
    let w = stale();
    w.fs.dir(format!("{ENTRY}/modules"));
    assert!(keys(&w).is_empty(), "an empty modules/ raises nothing");
}

#[test]
fn ts25_a_stale_entry_with_a_paused_rebase_or_a_lock_refuses() {
    let w = stale();
    w.fs.dir(format!("{ENTRY}/rebase-merge"));
    assert_eq!(keys(&w), [RefusalKey::OperationInProgress]);
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir("/w");
    w.fs.write(format!("{ENTRY}/gitdir"), b"/w/wt/.git\n");
    w.git_run.on(&["diff-index"], GitOutput::ok(""));
    w.git_run.on(&["rev-list", "HEAD"], GitOutput::ok(""));
    script_common(&w, &listing("locked\0prunable\0"));
    assert_eq!(keys(&w), [RefusalKey::Locked]);
}

#[test]
fn ts25_a_stale_entry_reflog_and_other_files_raise_nothing() {
    let w = stale();
    w.fs.file(format!("{ENTRY}/ORIG_HEAD"))
        .file(format!("{ENTRY}/COMMIT_EDITMSG"))
        .file(format!("{ENTRY}/logs/HEAD"));
    assert!(keys(&w).is_empty());
}

// --- P05-T13: the plan -----------------------------------------------------

#[test]
fn t13_the_live_plan_backs_up_head_and_private_refs_in_the_worktree_then_removes() {
    let w = live_with(&[
        (
            &["for-each-ref"],
            GitOutput::ok(format!("{P} refs/worktree/saved\n")),
        ),
        (&["status"], GitOutput::ok("? u.txt\0! .env\0! build/\0")),
    ]);
    let p = plan(&w);
    let base = "refs/brot/backup/9/3";
    let refs = vec![
        crate::clean::BackupRef {
            name: base.into(),
            target: H.into(),
            source_ref: Some("HEAD".into()),
        },
        crate::clean::BackupRef {
            name: format!("{base}.private/worktree/saved"),
            target: P.into(),
            source_ref: Some("refs/worktree/saved".into()),
        },
    ];
    assert_eq!(
        p.effects,
        [
            Effect::GitBackupRefs {
                common_dir: WT.into(),
                refs: refs.clone(),
            },
            Effect::GitWorktreeRemove {
                common_dir: COMMON.into(),
                path: WT.into(),
                force: false,
                stale_entry: false,
            }
        ]
    );
    assert_eq!(p.backup_refs, refs);
    assert_eq!(p.roots.len(), 1);
    assert!(!p.roots[0].must_be_absent);
    assert_eq!(p.mode, Some(crate::config::DeleteMode::BackupRef));
    assert!(p.captures.is_empty());
    let g = p.git.unwrap();
    assert_eq!(g.common_dir, PathBuf::from(COMMON));
    assert_eq!(g.worktree_dir, Some(PathBuf::from(WT)));
    assert_eq!(g.admin_entry, Some(PathBuf::from(ENTRY)));
    assert_eq!(
        g.refs,
        [base.to_owned(), format!("{base}.private/worktree/saved")]
    );
    assert_eq!(p.lists.ignored, [".env", "build/"]);
    assert_eq!(p.lists.dirty, ["u.txt"]);
    assert_eq!(
        p.lists.restore_command.as_deref(),
        Some(
            "git -C /r/.git worktree add /w/wt topic && git -C /w/wt update-ref \
             refs/worktree/saved refs/brot/backup/9/3.private/worktree/saved"
        )
    );
    let st = w
        .git_run
        .calls()
        .into_iter()
        .rfind(|c| c.args[0] == "status")
        .unwrap();
    assert!(st.args.iter().any(|a| a == "--ignored=matching"));
    assert!(w.git_run.calls().iter().all(|c| c.class == GitClass::Read));
    assert!(w.fs.mutations().is_empty());
}

#[test]
fn t13_a_detached_head_is_brought_back_from_its_backup_ref() {
    let w = live_with(&[(
        &["worktree", "list"],
        GitOutput::ok(format!(
            "worktree /r\0HEAD {H}\0\0worktree {WT}\0HEAD {H}\0detached\0\0"
        )),
    )]);
    assert_eq!(
        plan(&w).lists.restore_command.as_deref(),
        Some("git -C /r/.git worktree add --detach /w/wt refs/brot/backup/9/3")
    );
}

#[test]
fn ts25_the_stale_plan_backs_up_from_the_entry_and_requires_the_path_absent() {
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir("/w");
    w.fs.write(format!("{ENTRY}/gitdir"), b"/w/wt/.git\n");
    w.git_run.on(&["diff-index"], GitOutput::ok("A\0s.txt\0"));
    w.git_run.on(&["rev-list", "HEAD"], GitOutput::ok(""));
    script_common(&w, &listing("prunable\0"));
    let p = plan(&w);
    assert!(
        matches!(&p.effects[0], Effect::GitBackupRefs { common_dir, .. } if common_dir == Path::new(ENTRY))
    );
    assert!(matches!(
        &p.effects[1],
        Effect::GitWorktreeRemove {
            stale_entry: true,
            force: false,
            ..
        }
    ));
    assert!(p.roots[0].must_be_absent);
    let g = p.git.clone().unwrap();
    assert_eq!(g.worktree_dir, None);
    assert_eq!(g.admin_entry, Some(PathBuf::from(ENTRY)));
    assert_eq!(p.lists.staged, ["A s.txt"]);
    // A cleared dirty-tree never selects --force on a stale entry.
    let approved = p.approve(&[RefusalKey::DirtyTree]);
    assert!(matches!(
        approved.plan().effects[1],
        Effect::GitWorktreeRemove { force: false, .. }
    ));
}

// --- P05-T13, TS07, TS14: the removal effect -------------------------------

fn removal(force: bool, stale_entry: bool) -> CleanPlan {
    CleanPlan::only(Effect::GitWorktreeRemove {
        common_dir: COMMON.into(),
        path: WT.into(),
        force,
        stale_entry,
    })
}

fn execute(
    w: &ContractWorld,
    approved: &ApprovedPlan,
    host: &RecordingHost,
) -> Result<crate::clean::CleanOutcome, crate::clean::ExecFailure> {
    let ports = w.clean_ports();
    let manifests = Vec::new();
    let cx = ExecCx {
        ports: &ports,
        host,
        object: ObjectId(9),
        type_key: "worktree",
        item: None,
        clock: &w.clock,
        brot_version: "0.5.0",
        manifests: &manifests,
    };
    effects::run(approved, &cx)
}

/// A world for the effect: the worktree is listed before the command and
/// not after; `worktree remove` exits with `remove` and, when `deletes`,
/// removes the directory from the fake file system.
fn effect_world(remove: GitOutput, after: &str, deletes: bool) -> ContractWorld {
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir(WT);
    w.git_run.on_seq(
        &["worktree", "list"],
        vec![GitOutput::ok(listing("")), GitOutput::ok(after.to_owned())],
    );
    w.git_run.on(&["worktree", "remove"], remove);
    if deletes {
        let fs = Arc::clone(&w.fs);
        w.git_run.then(&["worktree", "remove"], move || {
            fs.remove(WT);
        });
    }
    w
}

fn remove_calls(w: &ContractWorld) -> Vec<crate::fakes::RecordedCall> {
    w.git_run
        .calls()
        .into_iter()
        .filter(|c| c.args[..2] == ["worktree", "remove"])
        .collect()
}

#[test]
fn t13_the_plain_removal_marks_runs_git_and_reads_the_outcome_from_the_list() {
    let w = effect_world(GitOutput::ok(""), &primary_only(), true);
    let host = RecordingHost::new();
    let out = execute(&w, &removal(false, false).approve(&[]), &host).unwrap();
    assert_eq!(out.end, Some(End::Cleaned));
    assert!(out.exit.is_none());
    let rm = remove_calls(&w);
    assert_eq!(rm.len(), 1);
    assert_eq!(rm[0].args, ["worktree", "remove", WT]);
    assert_eq!(
        rm[0].config,
        [("status.showUntrackedFiles".to_owned(), "all".to_owned())]
    );
    assert_eq!(rm[0].class, GitClass::WorktreeRemove);
    assert_eq!(
        host.calls(),
        [
            HostCall::Mark(PhaseMarker::EffectStarted),
            HostCall::Checkpoint(Checkpoint::AfterEffectStarted),
            HostCall::Checkpoint(Checkpoint::AfterEffect),
        ],
        "no repeat of step 10b without --force"
    );
    let lists = w
        .git_run
        .calls()
        .iter()
        .filter(|c| c.args[..2] == ["worktree", "list"])
        .count();
    assert_eq!(lists, 2);
}

#[test]
fn merge_flow_preferences_trigger_a_post_backup_recheck_before_removal() {
    for path in [".claude/pr-merge-flow.local.md", ".claude/"] {
        let w = effect_world(GitOutput::ok(""), &primary_only(), true);
        let host = RecordingHost::new();
        host.reverify_with(TypeCheck::pass());
        let mut plan = removal(false, false);
        plan.lists.ignored.push(path.to_owned());
        execute(&w, &plan.approve(&[]), &host).unwrap();
        assert_eq!(host.calls()[0], HostCall::Reverify);
        assert_eq!(host.calls()[1], HostCall::Mark(PhaseMarker::EffectStarted));
        assert_eq!(remove_calls(&w)[0].args, ["worktree", "remove", WT]);
    }
}

#[test]
fn ts07_force_reaches_git_only_for_a_cleared_dirty_tree_or_submodules_and_once() {
    for key in [RefusalKey::DirtyTree, RefusalKey::Submodules] {
        let w = effect_world(GitOutput::ok(""), &primary_only(), true);
        let host = RecordingHost::new();
        let mut again = TypeCheck::pass();
        again.refusals.push(Refusal::new(key, "still"));
        if key == RefusalKey::Submodules {
            again
                .refusals
                .push(Refusal::new(RefusalKey::SubmoduleUnpushedCommits, "c"));
        }
        host.reverify_with(again);
        let cleared = [key, RefusalKey::SubmoduleUnpushedCommits];
        execute(&w, &removal(false, false).approve(&cleared), &host).unwrap();
        let rm = remove_calls(&w);
        assert_eq!(rm.len(), 1, "{key}");
        assert_eq!(rm[0].args, ["worktree", "remove", "--force", WT], "{key}");
        assert_eq!(rm[0].args.iter().filter(|a| *a == "--force").count(), 1);
        assert_eq!(
            host.calls()[0],
            HostCall::Reverify,
            "repeat before the marker"
        );
        assert_eq!(host.calls()[1], HostCall::Mark(PhaseMarker::EffectStarted));
    }
    for key in [
        RefusalKey::UnpushedCommits,
        RefusalKey::Unmerged,
        RefusalKey::EscapingSymlink,
    ] {
        let w = effect_world(GitOutput::ok(""), &primary_only(), true);
        let host = RecordingHost::new();
        execute(&w, &removal(false, false).approve(&[key]), &host).unwrap();
        assert_eq!(
            remove_calls(&w)[0].args,
            ["worktree", "remove", WT],
            "{key}"
        );
        assert!(!host.calls().contains(&HostCall::Reverify));
    }
}

#[test]
fn ts25_force_is_dropped_when_the_repeat_no_longer_raises_its_key() {
    let w = effect_world(GitOutput::ok(""), &primary_only(), true);
    let host = RecordingHost::new();
    // Another process committed the files: the repeat raises only the
    // cleared unpushed-commits.
    let mut again = TypeCheck::pass();
    again
        .refusals
        .push(Refusal::new(RefusalKey::UnpushedCommits, "x"));
    host.reverify_with(again);
    let cleared = [RefusalKey::DirtyTree, RefusalKey::UnpushedCommits];
    execute(&w, &removal(false, false).approve(&cleared), &host).unwrap();
    assert_eq!(remove_calls(&w)[0].args, ["worktree", "remove", WT]);
}

#[test]
fn ts25_a_repeat_that_raises_an_uncleared_key_refuses_with_brot509_before_anything() {
    let w = effect_world(GitOutput::ok(""), &primary_only(), true);
    let host = RecordingHost::new();
    let mut again = TypeCheck::pass();
    again
        .refusals
        .push(Refusal::new(RefusalKey::DirtyTree, "x"));
    again
        .refusals
        .push(Refusal::new(RefusalKey::SubmoduleUnpushedCommits, "new"));
    host.reverify_with(again);
    let e = execute(
        &w,
        &removal(false, false).approve(&[RefusalKey::DirtyTree]),
        &host,
    )
    .unwrap_err();
    assert_eq!(e.error.code, ErrorCode::TargetChanged);
    assert!(!e.keep_claim);
    assert!(remove_calls(&w).is_empty());
    assert!(
        !host
            .calls()
            .contains(&HostCall::Mark(PhaseMarker::EffectStarted))
    );
}

#[test]
fn ts14_git_refuses_and_still_lists_the_worktree_released_with_brot103() {
    let w = effect_world(
        exit(
            128,
            "",
            "fatal: '/w/wt' contains modified or untracked files, use --force to delete it",
        ),
        &listing(""),
        false,
    );
    let host = RecordingHost::new();
    let e = execute(&w, &removal(false, false).approve(&[]), &host).unwrap_err();
    assert_eq!(e.error.code, ErrorCode::ExternalTool);
    assert!(!e.keep_claim);
    assert!(
        e.error.message.contains("contains modified or untracked"),
        "{e:?}"
    );
    assert!(w.fs.mutations().is_empty());
}

#[test]
fn ts14_git_exits_non_zero_after_dropping_the_entry_cleaned_with_the_leftover_reported() {
    let w = effect_world(
        exit(255, "", "error: failed to delete '/w/wt'"),
        &primary_only(),
        false,
    );
    let host = RecordingHost::new();
    let out = execute(&w, &removal(false, false).approve(&[]), &host).unwrap();
    assert_eq!(out.end, Some(End::Cleaned));
    let e = out.exit.unwrap();
    assert_eq!(e.code, ErrorCode::ExternalTool);
    assert!(e.message.contains("left over"), "{e:?}");
    let d = &out.detail["effects"][1]["detail"];
    assert_eq!(d["left_over"], WT);
    assert_eq!(out.detail["effects"][0]["effect"], "GitBackupRefs");
}

#[test]
fn a_removal_stopped_at_its_time_limit_says_files_may_be_deleted() {
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir(WT);
    w.git_run
        .on(&["worktree", "list"], GitOutput::ok(listing("")));
    w.git_run.stall(&["worktree", "remove"]);
    let e = execute(
        &w,
        &removal(false, false).approve(&[]),
        &RecordingHost::new(),
    )
    .unwrap_err();
    assert_eq!(e.error.code, ErrorCode::ExternalTool);
    assert!(
        e.error.message.contains("files may already be deleted"),
        "{e:?}"
    );
}

#[test]
fn an_unreadable_outcome_keeps_the_claim_for_doctor() {
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir(WT);
    w.git_run.on_seq(
        &["worktree", "list"],
        vec![GitOutput::ok(listing("")), exit(128, "", "fatal: oops")],
    );
    w.git_run.on(&["worktree", "remove"], GitOutput::ok(""));
    let e = execute(
        &w,
        &removal(false, false).approve(&[]),
        &RecordingHost::new(),
    )
    .unwrap_err();
    assert!(e.keep_claim);
    assert_eq!(e.error.code, ErrorCode::ExternalTool);
}

#[test]
fn ts14_a_marker_that_cannot_be_committed_runs_no_removal_and_releases() {
    let w = effect_world(GitOutput::ok(""), &primary_only(), true);
    let host = RecordingHost::new();
    host.refuse(PhaseMarker::EffectStarted);
    let e = execute(&w, &removal(false, false).approve(&[]), &host).unwrap_err();
    assert!(!e.keep_claim);
    assert!(remove_calls(&w).is_empty());
}

#[test]
fn ts25_a_stale_entry_whose_path_is_occupied_again_refuses_with_brot509_and_never_forces() {
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir("/w");
    w.git_run.on_seq(
        &["worktree", "list"],
        vec![
            GitOutput::ok(listing("prunable\0")),
            GitOutput::ok(primary_only()),
        ],
    );
    w.git_run.on(&["worktree", "remove"], GitOutput::ok(""));
    // Absent: removed with the plain command, even with force set.
    let mut raw = removal(true, true);
    if let Effect::GitWorktreeRemove { force, .. } = &mut raw.effects[0] {
        *force = true;
    }
    let p = crate::clean::policy::approve_raw_for_test(raw, &[]);
    let host = RecordingHost::new();
    execute(&w, &p, &host).unwrap();
    assert_eq!(remove_calls(&w)[0].args, ["worktree", "remove", WT]);
    assert!(!host.calls().contains(&HostCall::Reverify));
    // Back at the path: BROT509, nothing run, the directory survives.
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir(WT).file("/w/wt/.env");
    w.git_run
        .on(&["worktree", "list"], GitOutput::ok(listing("prunable\0")));
    let e = execute(
        &w,
        &removal(false, true).approve(&[]),
        &RecordingHost::new(),
    )
    .unwrap_err();
    assert_eq!(e.error.code, ErrorCode::TargetChanged);
    assert!(remove_calls(&w).is_empty());
}

#[test]
fn a_worktree_git_no_longer_lists_before_the_command_is_not_removed() {
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir(WT);
    w.git_run
        .on(&["worktree", "list"], GitOutput::ok(primary_only()));
    let e = execute(
        &w,
        &removal(false, false).approve(&[]),
        &RecordingHost::new(),
    )
    .unwrap_err();
    assert_eq!(e.error.code, ErrorCode::TargetChanged);
    assert!(remove_calls(&w).is_empty());
}

#[test]
fn the_porcelain_parser_reads_every_attribute() {
    let l = parse_worktree_list(listing("locked\0prunable x\0").as_bytes()).unwrap();
    assert_eq!(l.len(), 2);
    assert_eq!(l[1].path, WT);
    assert_eq!(l[1].branch.as_deref(), Some("refs/heads/topic"));
    assert_eq!(l[1].locked.as_deref(), Some(""));
    assert!(l[1].prunable);
    assert!(parse_worktree_list(b"HEAD x\0").is_err());
}

#[test]
fn the_status_parser_reads_renames_unmerged_and_quoting_free_paths() {
    let out = format!(
        "1 M. N... 100644 100644 100644 {H} {H} a b\0\
         2 R. N... 100644 100644 100644 {H} {H} R100 new\0old\0\
         u UU N... 100644 100644 100644 100644 {H} {H} {H} c\0\
         ? d\0! e/\0"
    );
    let st = parse_status(out.as_bytes()).unwrap();
    assert_eq!(st.dirty, ["a b", "new", "c", "d"]);
    assert_eq!(st.ignored, ["e/"]);
}

#[test]
fn ts25_a_file_created_after_the_plan_was_shown_refuses_under_force_with_brot509() {
    let w = effect_world(GitOutput::ok(""), &primary_only(), true);
    let host = RecordingHost::new();
    let mut again = TypeCheck::pass();
    again.refusals.push(Refusal {
        key: RefusalKey::DirtyTree,
        message: "dirty".into(),
        evidence: vec!["a".into(), "late.txt".into()],
    });
    host.reverify_with(again);
    let mut p = removal(false, false);
    p.lists.dirty = vec!["a".into()];
    let e = execute(&w, &p.approve(&[RefusalKey::DirtyTree]), &host).unwrap_err();
    assert_eq!(e.error.code, ErrorCode::TargetChanged);
    assert!(e.error.message.contains("late.txt"), "{e:?}");
    assert!(remove_calls(&w).is_empty());
}

#[test]
fn a_stale_entry_with_unpushed_commits_refuses_with_unpushed_commits() {
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir("/w");
    w.fs.write(format!("{ENTRY}/gitdir"), b"/w/wt/.git\n");
    w.git_run.on(&["diff-index"], GitOutput::ok(""));
    w.git_run
        .on(&["rev-list", "HEAD"], GitOutput::ok(format!("{P}\n")));
    script_common(&w, &listing("prunable\0"));
    let c = run_check(&w).unwrap();
    assert_eq!(c.keys(), [RefusalKey::UnpushedCommits]);
    let rl = w
        .git_run
        .calls()
        .into_iter()
        .find(|c| c.args[0] == "rev-list")
        .unwrap();
    assert_eq!(rl.cwd, PathBuf::from(ENTRY));
}

// --- the two reads recovery needs (lane E) ---------------------------------

/// A case-insensitive world: the directory is `/w/Trees`; git lists the
/// worktree as `/w/trees/wtb`, the spelling it was given; brot stores the
/// `realpath` `/w/Trees/wtb` (review M1).
fn case_world(listed_extra: &str) -> (ContractWorld, crate::fakes::FakeFs) {
    let w = ContractWorld::default();
    let fs = crate::fakes::FakeFs::case_insensitive();
    fs.dir("/r/.git/worktrees/wtb").dir("/w/Trees/wtb");
    w.git_run.on_seq(
        &["worktree", "list"],
        vec![GitOutput::ok(format!(
            "worktree /r\0HEAD {H}\0\0worktree /w/trees/wtb\0HEAD {H}\0detached\0{listed_extra}\0"
        ))],
    );
    (w, fs)
}

#[test]
fn m1_worktree_listing_matches_another_spelling_live_and_hand_deleted() {
    use crate::clean::git::{Listing, worktree_listing};
    let (c, p) = (Path::new(COMMON), Path::new("/w/Trees/wtb"));
    let (w, fs) = case_world("");
    assert!(matches!(
        worktree_listing(c, p, &w.git_run, &fs),
        Listing::Listed
    ));
    // Hand-deleted: the deepest existing ancestor of both spellings is
    // `/w/Trees`, and the rest (`wtb`) is equal.
    let (w, fs) = case_world("prunable\0");
    fs.remove("/w/Trees/wtb");
    assert!(matches!(
        worktree_listing(c, p, &w.git_run, &fs),
        Listing::Listed
    ));
    // A rest that differs only in case cannot be told.
    let (w, fs) = case_world("prunable\0");
    fs.remove("/w/Trees/wtb");
    let q = Path::new("/w/Trees/WTB");
    assert!(matches!(
        worktree_listing(c, q, &w.git_run, &fs),
        Listing::CannotTell(_)
    ));
    // Another path is proven not listed.
    let (w, fs) = case_world("");
    let other = Path::new("/w/Trees/other");
    assert!(matches!(
        worktree_listing(c, other, &w.git_run, &fs),
        Listing::NotListed
    ));
}

#[test]
fn n2_an_empty_listing_or_one_without_the_primary_is_never_not_listed() {
    use crate::clean::git::{Listing, worktree_listing};
    let (c, p) = (Path::new(COMMON), Path::new(WT));
    let w = ContractWorld::default();
    w.fs.dir(WT).dir("/r/.git");
    w.git_run.on_seq(
        &["worktree", "list"],
        vec![
            GitOutput::ok(""),
            GitOutput::ok(format!("worktree /elsewhere\0HEAD {H}\0\0")),
        ],
    );
    assert!(matches!(
        worktree_listing(c, p, &w.git_run, &*w.fs),
        Listing::CannotTell(_)
    ));
    assert!(matches!(
        worktree_listing(c, p, &w.git_run, &*w.fs),
        Listing::CannotTell(_)
    ));
    // The check refuses to work from an empty listing too.
    let w = live_with(&[(&["worktree", "list"], GitOutput::ok(""))]);
    assert_eq!(run_check(&w).unwrap_err().code, ErrorCode::ExternalTool);
}

#[test]
fn ref_exists_answers_from_git() {
    use crate::clean::git::ref_exists;
    let w = ContractWorld::default();
    let c = Path::new(COMMON);
    // `for-each-ref refs/heads/x` also prints refs below it.
    w.git_run.on_seq(
        &["for-each-ref"],
        vec![
            GitOutput::ok("refs/heads/x\n"),
            GitOutput::ok("refs/heads/x/y\n"),
            GitOutput::ok(""),
            exit(128, "", "fatal"),
        ],
    );
    assert!(ref_exists(c, "refs/heads/x", &w.git_run).unwrap());
    assert!(!ref_exists(c, "refs/heads/x", &w.git_run).unwrap());
    assert!(!ref_exists(c, "refs/heads/x", &w.git_run).unwrap());
    assert!(ref_exists(c, "refs/heads/x", &w.git_run).is_err());
}

// --- review B1/M2: modules/ in a live worktree's entry --------------------

#[test]
fn b1_a_live_entry_holding_a_repository_no_submodule_accounts_for_is_an_error() {
    // `git submodule deinit -f lib`: the index still has `lib` but its
    // directory has no `.git`; `<entry>/modules/lib` stays.
    let stage = || GitOutput::ok(format!("100644 aaaa 0\ta\0160000 {H} 0\tlib\0"));
    let w = live_with(&[
        (&["ls-files", "--stage"], stage()),
        (&["status"], GitOutput::ok("? scratch.txt\0")),
    ]);
    w.fs.dir("/w/wt/lib")
        .file(format!("{ENTRY}/modules/lib/HEAD"));
    let e = run_check(&w).unwrap_err();
    assert_eq!(e.code, ErrorCode::TypeCheckRefused);
    assert!(e.message.contains("BROT504:submodules"), "{e:?}");
    assert!(e.message.contains("no override clears"), "{e:?}");
    assert!(
        e.message.contains("BROT504:dirty-tree"),
        "every key is listed: {e:?}"
    );
    // A file, a symbolic link or an empty directory counts too; an empty
    // `modules/` does not.
    for setup in [
        (|w: &ContractWorld| {
            w.fs.file(format!("{ENTRY}/modules"));
        }) as fn(&ContractWorld),
        |w| {
            w.fs.dir("/x").symlink(format!("{ENTRY}/modules"), "/x");
        },
        |w| {
            w.fs.dir(format!("{ENTRY}/modules/empty"));
        },
    ] {
        let w = live();
        setup(&w);
        assert!(run_check(&w).is_err());
    }
    let w = live();
    w.fs.dir(format!("{ENTRY}/modules"));
    assert!(run_check(&w).unwrap().passes());
}

#[test]
fn b1_a_checked_out_submodule_accounts_for_the_repository_its_git_file_names() {
    let stage = || GitOutput::ok(format!("100644 aaaa 0\ta\0160000 {H} 0\tlib\0"));
    let w = live_with(&[
        (&["ls-files", "--stage"], stage()),
        (&["rev-list", "--all"], GitOutput::ok("")),
    ]);
    w.fs.file(format!("{ENTRY}/modules/lib/HEAD"));
    w.fs.write(
        "/w/wt/lib/.git",
        b"gitdir: ../../../r/.git/worktrees/wt/modules/lib\n",
    );
    assert_eq!(run_check(&w).unwrap().keys(), [RefusalKey::Submodules]);
    // The same name, but the `.git` file names another directory: not
    // accounted for, by git directory and not by name.
    let w = live_with(&[
        (&["ls-files", "--stage"], stage()),
        (&["rev-list", "--all"], GitOutput::ok("")),
    ]);
    w.fs.file(format!("{ENTRY}/modules/lib/HEAD"))
        .file("/elsewhere/lib/HEAD");
    w.fs.write("/w/wt/lib/.git", b"gitdir: /elsewhere/lib\n");
    assert!(run_check(&w).is_err());
}

// --- P15: a submodule paused in an operation -------------------------------

/// A live worktree whose `ls-files --stage` answers come from `stages`, in
/// walk order (the last repeats), with every submodule's commits pushed.
fn live_with_stages(stages: &[&str]) -> ContractWorld {
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir(WT).file("/w/wt/.git").file("/w/wt/a");
    w.fs.write(format!("{ENTRY}/gitdir"), b"/w/wt/.git\n");
    w.git_run.on_seq(
        &["ls-files", "--stage"],
        stages.iter().map(|s| GitOutput::ok(*s)).collect(),
    );
    w.git_run.on(&["rev-list", "--all"], GitOutput::ok(""));
    script_rest(&w);
    w
}

/// `lib`, checked out, its repository at `<entry>/modules/lib`.
fn with_lib() -> ContractWorld {
    let top = format!("100644 aaaa 0\ta\0160000 {H} 0\tlib\0");
    let w = live_with_stages(&[&top, "100644 bbbb 0\ts.txt\0"]);
    w.fs.file(format!("{ENTRY}/modules/lib/HEAD"));
    w.fs.write(
        "/w/wt/lib/.git",
        b"gitdir: ../../../r/.git/worktrees/wt/modules/lib\n",
    );
    w
}

#[test]
fn p15_a_submodule_paused_in_a_rebase_with_an_autostash_refuses() {
    assert_eq!(keys(&with_lib()), [RefusalKey::Submodules], "not paused");
    let w = with_lib();
    w.fs.file(format!("{ENTRY}/modules/lib/rebase-merge/autostash"));
    let c = run_check(&w).unwrap();
    assert_eq!(
        c.keys(),
        [RefusalKey::OperationInProgress, RefusalKey::Submodules]
    );
    let r = &c.refusals[0];
    assert!(r.message.contains("submodule lib "), "{r:?}");
    assert!(r.message.contains("a rebase with an autostash"), "{r:?}");
    assert!(r.message.contains(WT), "{r:?}");
    assert_eq!(
        r.evidence,
        [format!("{ENTRY}/modules/lib/rebase-merge")],
        "{r:?}"
    );
    assert!(RefusalKey::OperationInProgress.never_overridable());
}

#[test]
fn p15_each_operation_in_a_submodule_refuses() {
    let named = [
        ("rebase-merge", "a rebase"),
        ("rebase-apply", "a rebase"),
        ("MERGE_HEAD", "a merge"),
        ("CHERRY_PICK_HEAD", "a cherry-pick"),
        ("REVERT_HEAD", "a revert"),
        ("BISECT_LOG", "a bisect"),
        ("sequencer", "a sequencer operation"),
        ("MERGE_AUTOSTASH", "a merge with an autostash"),
    ];
    assert_eq!(named.len(), OPERATION_FILES.len());
    for (name, what) in named {
        let w = with_lib();
        let at = format!("{ENTRY}/modules/lib/{name}");
        if name.contains('-') || name == "sequencer" {
            w.fs.dir(&at);
        } else {
            w.fs.file(&at);
        }
        let c = run_check(&w).unwrap();
        assert_eq!(
            c.keys(),
            [RefusalKey::OperationInProgress, RefusalKey::Submodules],
            "{name}"
        );
        assert!(c.refusals[0].message.contains(what), "{name}: {c:?}");
        assert_eq!(c.refusals[0].evidence, [at], "{name}");
    }
}

#[test]
fn p15_a_nested_submodule_and_a_git_directory_inside_the_tree_are_tested_too() {
    // `lib/inner`, its repository under `lib`'s own `modules/`.
    let top = format!("100644 aaaa 0\ta\0160000 {H} 0\tlib\0");
    let lib = format!("100644 bbbb 0\ts.txt\0160000 {H} 0\tinner\0");
    let w = live_with_stages(&[&top, &lib, "100644 cccc 0\ts.txt\0"]);
    w.fs.file(format!("{ENTRY}/modules/lib/modules/inner/HEAD"))
        .file(format!("{ENTRY}/modules/lib/modules/inner/MERGE_HEAD"));
    w.fs.write(
        "/w/wt/lib/.git",
        format!("gitdir: {ENTRY}/modules/lib\n").as_bytes(),
    );
    w.fs.write(
        "/w/wt/lib/inner/.git",
        format!("gitdir: {ENTRY}/modules/lib/modules/inner\n").as_bytes(),
    );
    let c = run_check(&w).unwrap();
    assert_eq!(
        c.keys(),
        [RefusalKey::OperationInProgress, RefusalKey::Submodules]
    );
    assert_eq!(c.refusals.len(), 2, "lib itself is not paused: {c:?}");
    assert!(
        c.refusals[0].message.contains("submodule lib/inner "),
        "{c:?}"
    );
    assert!(c.refusals[0].message.contains("a merge"), "{c:?}");

    // A submodule whose `.git` is a directory inside the worktree.
    let w = live_with_stages(&[&top, "100644 bbbb 0\ts.txt\0"]);
    w.fs.file("/w/wt/lib/.git/HEAD")
        .file("/w/wt/lib/.git/CHERRY_PICK_HEAD");
    let c = run_check(&w).unwrap();
    assert_eq!(
        c.keys(),
        [RefusalKey::OperationInProgress, RefusalKey::Submodules]
    );
    assert_eq!(c.refusals[0].evidence, ["/w/wt/lib/.git/CHERRY_PICK_HEAD"]);
}

#[test]
fn p15_the_worktree_and_its_submodule_each_get_a_refusal_at_step_4() {
    let top = format!("100644 aaaa 0\ta\0160000 {H} 0\tlib\0");
    let w = ContractWorld::default();
    w.fs.dir(ENTRY).dir(WT).file("/w/wt/.git").file("/w/wt/a");
    w.fs.write(format!("{ENTRY}/gitdir"), b"/w/wt/.git\n");
    w.git_run.on(&["status"], GitOutput::ok("? u\0"));
    w.git_run.on_seq(
        &["ls-files", "--stage"],
        vec![GitOutput::ok(top), GitOutput::ok("100644 bbbb 0\ts.txt\0")],
    );
    w.git_run.on(&["rev-list", "--all"], GitOutput::ok(""));
    script_rest(&w);
    w.fs.file(format!("{ENTRY}/MERGE_HEAD"))
        .file(format!("{ENTRY}/modules/lib/REVERT_HEAD"));
    w.fs.write(
        "/w/wt/lib/.git",
        format!("gitdir: {ENTRY}/modules/lib\n").as_bytes(),
    );
    let c = run_check(&w).unwrap();
    assert_eq!(
        c.keys(),
        [
            RefusalKey::OperationInProgress,
            RefusalKey::DirtyTree,
            RefusalKey::Submodules
        ]
    );
    let order: Vec<_> = c.refusals.iter().map(|r| r.key).collect();
    assert_eq!(
        order,
        [
            RefusalKey::OperationInProgress,
            RefusalKey::OperationInProgress,
            RefusalKey::DirtyTree,
            RefusalKey::Submodules
        ],
        "the submodule's refusal sits at step 4, after the worktree's own"
    );
    assert!(
        c.refusals[0].message.contains("in progress in /w/wt"),
        "{c:?}"
    );
    assert!(c.refusals[1].message.contains("submodule lib "), "{c:?}");
    assert!(c.refusals[1].message.contains("a revert"), "{c:?}");
    // `git rebase --abort` fails on an empty `rebase-merge/`; `--quit` is
    // the way out, so the hint names it.
    for r in &c.refusals[..2] {
        assert!(r.message.contains("finish, abort or quit it"), "{r:?}");
    }
}

/// P15 review M1: a submodule repository with a linked worktree of its
/// own is an error no override clears; `--force` would delete the
/// repository that worktree depends on.
#[test]
fn p15_a_submodule_repository_with_a_linked_worktree_is_an_error() {
    let w = with_lib();
    w.fs.write(
        format!("{ENTRY}/modules/lib/worktrees/libwt/gitdir"),
        b"/s/libwt/.git\n",
    );
    let e = run_check(&w).unwrap_err();
    assert_eq!(e.code, ErrorCode::TypeCheckRefused, "{e:?}");
    assert!(e.message.contains("BROT504:submodules"), "{e:?}");
    assert!(
        e.message
            .contains("/s/libwt, a worktree of the submodule lib"),
        "{e:?}"
    );
    assert!(e.message.contains("no override clears"), "{e:?}");
    assert!(
        e.message.contains("BROT504:submodules: the worktree"),
        "the other refusals are listed: {e:?}"
    );
    // `/s/libwt` is gone: a stale entry, which `worktree remove` cannot
    // drop; the hint is `prune`, and says what prune discards.
    assert!(
        e.message.contains("git -C /w/wt/lib worktree prune"),
        "{e:?}"
    );
    assert!(
        e.message
            .contains("also discards any paused operation and autostash recorded in that entry"),
        "{e:?}"
    );
    assert!(!e.message.contains("worktree remove /s/libwt"), "{e:?}");
    // The worktree is there: the hint is `worktree remove`.
    let w = with_lib();
    w.fs.dir("/s/libwt");
    w.fs.write(
        format!("{ENTRY}/modules/lib/worktrees/libwt/gitdir"),
        b"/s/libwt/.git\n",
    );
    let e = run_check(&w).unwrap_err();
    assert!(
        e.message
            .contains("git -C /w/wt/lib worktree remove /s/libwt"),
        "{e:?}"
    );
    assert!(!e.message.contains("worktree prune"), "{e:?}");
    // Paused in that worktree: the message says so.
    let w = with_lib();
    w.fs.write(
        format!("{ENTRY}/modules/lib/worktrees/libwt/gitdir"),
        b"/s/libwt/.git\n",
    );
    w.fs.file(format!(
        "{ENTRY}/modules/lib/worktrees/libwt/rebase-merge/autostash"
    ));
    let e = run_check(&w).unwrap_err();
    assert!(e.message.contains("a rebase with an autostash"), "{e:?}");
    // An entry with no readable `gitdir` still counts; an empty
    // `worktrees/` does not.
    let w = with_lib();
    w.fs.dir(format!("{ENTRY}/modules/lib/worktrees/odd"));
    assert!(run_check(&w).is_err());
    let w = with_lib();
    w.fs.dir(format!("{ENTRY}/modules/lib/worktrees"));
    assert_eq!(keys(&w), [RefusalKey::Submodules]);
}

/// P15 review m1: with the reftable backend, `CHERRY_PICK_HEAD`,
/// `REVERT_HEAD` and `MERGE_AUTOSTASH` are refs, not files; brot asks git
/// for them, by exact name (`show-ref --exists`), in every git directory
/// that has a `reftable/`; exit 2 is absent, anything else stops.
#[test]
fn p15_reftable_pseudo_refs_are_asked_of_git() {
    let absent = || exit(2, "", "error: reference does not exist");
    // A submodule repository in a reftable layout, paused in a cherry-pick.
    let w = with_lib();
    w.fs.dir(format!("{ENTRY}/modules/lib/reftable"));
    w.git_run.on(
        &["show-ref", "--exists", "CHERRY_PICK_HEAD"],
        GitOutput::ok(format!("{P}\n")),
    );
    w.git_run.on(&["show-ref", "--exists"], absent());
    let c = run_check(&w).unwrap();
    assert_eq!(
        c.keys(),
        [RefusalKey::OperationInProgress, RefusalKey::Submodules]
    );
    assert!(c.refusals[0].message.contains("a cherry-pick"), "{c:?}");
    assert_eq!(
        c.refusals[0].evidence,
        [format!("{ENTRY}/modules/lib/CHERRY_PICK_HEAD")]
    );
    let asked: Vec<_> = w
        .git_run
        .calls()
        .into_iter()
        .filter(|c| c.args[..2] == ["show-ref", "--exists"])
        .collect();
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert!(
        asked
            .iter()
            .all(|c| c.git_dir.as_deref() == Some(Path::new(&format!("{ENTRY}/modules/lib")))),
        "{asked:?}"
    );

    // The worktree's own entry, paused in a revert.
    let w = live();
    w.fs.dir(format!("{ENTRY}/reftable"));
    w.git_run.on(
        &["show-ref", "--exists", "REVERT_HEAD"],
        GitOutput::ok(format!("{P}\n")),
    );
    w.git_run.on(&["show-ref", "--exists"], absent());
    let c = run_check(&w).unwrap();
    assert_eq!(c.keys(), [RefusalKey::OperationInProgress]);
    assert_eq!(c.refusals[0].evidence, [format!("{ENTRY}/REVERT_HEAD")]);

    // A git that cannot answer is "cannot tell": the check stops.
    let w = live();
    w.fs.dir(format!("{ENTRY}/reftable"));
    w.git_run
        .on(&["show-ref", "--exists"], exit(128, "", "fatal: bad"));
    assert_eq!(run_check(&w).unwrap_err().code, ErrorCode::ExternalTool);
    // Exit 1 is not `show-ref --exists`'s "absent" (2): it stops too.
    let w = live();
    w.fs.dir(format!("{ENTRY}/reftable"));
    w.git_run.on(&["show-ref", "--exists"], exit(1, "", ""));
    assert_eq!(run_check(&w).unwrap_err().code, ErrorCode::ExternalTool);

    // No `reftable/`: no question is asked.
    let w = live();
    assert!(run_check(&w).unwrap().passes());
    assert!(
        w.git_run
            .calls()
            .iter()
            .all(|c| c.args[..2] != ["show-ref", "--exists"])
    );
}

// --- P14: an uncertain backup-ref transaction ------------------------------

/// A git whose `update-ref --stdin` commits on the inner fake and then
/// fails in a way that does not show whether it committed (a read error on
/// its output, as when git is killed after the commit).
struct CommitsThenUncertain<'a>(&'a crate::fakes::FakeGitRun);

impl crate::ports::GitRunPort for CommitsThenUncertain<'_> {
    fn run(&self, call: &crate::ports::GitCall<'_>) -> std::io::Result<GitOutput> {
        if call.args.first() == Some(&"update-ref") {
            self.0.run(call)?;
            return Err(std::io::Error::other("reading the child's stdout failed"));
        }
        self.0.run(call)
    }

    fn alternates_env_set(&self) -> bool {
        false
    }
}

/// Design §6.2 as built (review pass 4): a worktree's backup-ref
/// transaction that ends uncertain releases the claim with `BROT103` and
/// runs no `git worktree remove`; the backup ref it did write stays, and
/// keeps the commits. The next clean numbers the next one.
fn uncertain_transaction_releases(w: &ContractWorld, tx_dir: &str) {
    w.git_run.repo(tx_dir, &[("HEAD", H)]);
    let p = plan(w);
    assert!(
        matches!(&p.effects[0], Effect::GitBackupRefs { common_dir, .. } if common_dir == Path::new(tx_dir))
    );
    let git = CommitsThenUncertain(&w.git_run);
    let mut ports = w.clean_ports();
    ports.git = &git;
    let manifests = Vec::new();
    let host = RecordingHost::new();
    let cx = ExecCx {
        ports: &ports,
        host: &host,
        object: ObjectId(9),
        type_key: "worktree",
        item: None,
        clock: &w.clock,
        brot_version: "0.8.0",
        manifests: &manifests,
    };
    let e = effects::run(&p.approve(&[]), &cx).unwrap_err();
    assert!(!e.keep_claim, "{e:?}");
    assert_eq!(e.error.code, ErrorCode::ExternalTool);
    assert!(remove_calls(w).is_empty(), "no worktree removal");
    assert_eq!(
        w.git_run
            .refs(tx_dir)
            .get("refs/brot/backup/9/3")
            .map(String::as_str),
        Some(H),
        "the stray backup ref stays"
    );
}

#[test]
fn an_uncertain_backup_ref_transaction_of_a_live_worktree_releases() {
    let w = live();
    uncertain_transaction_releases(&w, WT);
    assert!(w.fs.mutations().is_empty(), "the worktree stays");
}

#[test]
fn an_uncertain_backup_ref_transaction_of_a_stale_entry_releases() {
    let w = stale();
    uncertain_transaction_releases(&w, ENTRY);
    assert!(w.fs.mutations().is_empty(), "the entry stays");
}

// --- review B2: a private ref created after the plan ----------------------

#[test]
fn b2_a_private_ref_created_after_the_plan_refuses_the_transaction() {
    let w = ContractWorld::default();
    w.git_run.repo(WT, &[("HEAD", H)]);
    w.git_run.on(
        &["for-each-ref"],
        GitOutput::ok(format!("{P} refs/worktree/late\n")),
    );
    let plan = CleanPlan::only(Effect::GitBackupRefs {
        common_dir: WT.into(),
        refs: vec![crate::clean::BackupRef {
            name: "refs/brot/backup/9/1".into(),
            target: H.into(),
            source_ref: Some("HEAD".into()),
        }],
    });
    let e = execute(&w, &plan.approve(&[]), &RecordingHost::new()).unwrap_err();
    assert_eq!(e.error.code, ErrorCode::TargetChanged);
    assert!(e.error.message.contains("refs/worktree/late"), "{e:?}");
    assert!(w.git_run.calls().iter().all(|c| c.args[0] != "update-ref"));
    assert!(!w.git_run.refs(WT).contains_key("refs/brot/backup/9/1"));
}

#[test]
fn r2_a_listing_whose_first_entry_is_a_foreign_repository_cannot_tell() {
    use crate::clean::git::{Listing, worktree_listing};
    let (c, p) = (Path::new(COMMON), Path::new(WT));
    let w = ContractWorld::default();
    w.fs.dir("/r/.git").dir("/other/.git").dir(WT);
    w.git_run.on(
        &["worktree", "list"],
        GitOutput::ok(format!("worktree /other\0HEAD {H}\0\0")),
    );
    assert!(matches!(
        worktree_listing(c, p, &w.git_run, &*w.fs),
        Listing::CannotTell(_)
    ));
    // A `.git` file naming another git directory is foreign too.
    let w = ContractWorld::default();
    w.fs.dir("/r/.git")
        .dir("/x/store.git")
        .dir("/other")
        .dir(WT);
    w.fs.write("/other/.git", b"gitdir: /x/store.git\n");
    w.git_run.on(
        &["worktree", "list"],
        GitOutput::ok(format!("worktree /other\0HEAD {H}\0\0")),
    );
    assert!(matches!(
        worktree_listing(c, p, &w.git_run, &*w.fs),
        Listing::CannotTell(_)
    ));
    // The same file naming this git directory proves the primary.
    w.fs.write("/other/.git", b"gitdir: ../r/.git\n");
    let w2 = ContractWorld::default();
    w2.fs.dir("/r/.git").dir("/other").dir(WT);
    w2.fs.write("/other/.git", b"gitdir: ../r/.git\n");
    w2.git_run.on(
        &["worktree", "list"],
        GitOutput::ok(format!("worktree /other\0HEAD {H}\0\0")),
    );
    assert!(matches!(
        worktree_listing(c, p, &w2.git_run, &*w2.fs),
        Listing::NotListed
    ));
}

#[test]
fn r2_an_unprovable_layout_is_refused_by_the_check_before_anything_is_written() {
    let w = live_with(&[(
        &["worktree", "list"],
        GitOutput::ok(format!(
            "worktree /nowhere\0HEAD {H}\0\0worktree {WT}\0HEAD {H}\0\0"
        )),
    )]);
    let e = run_check(&w).unwrap_err();
    assert!(e.message.contains("unsupported repository layout"), "{e:?}");
    assert!(w.git_run.calls().iter().all(|c| c.class == GitClass::Read));
}

#[test]
fn p25_ts03_parse_status_preserves_valid_utf8_and_fails_closed_on_lossy_bytes() {
    let mut raw = Vec::new();
    raw.extend_from_slice(b"! .build/\0");
    raw.extend_from_slice(b"! cache/sub dir/\0");
    raw.extend_from_slice(b"! bad/\xff/\0");
    raw.extend_from_slice("! bad/\u{FFFD}/\0".as_bytes());
    raw.extend_from_slice(b"? untracked.txt\0");
    let st = parse_status(&raw).unwrap();
    assert_eq!(st.dirty, vec!["untracked.txt"]);
    // Human display keeps all 4 entries (lossy for invalid bytes).
    assert_eq!(st.ignored.len(), 4);
    // Exact ignore list keeps ONLY lossless valid-UTF-8 entries without U+FFFD.
    assert_eq!(
        st.ignored_exact,
        vec![b".build/".to_vec(), b"cache/sub dir/".to_vec()]
    );
}
