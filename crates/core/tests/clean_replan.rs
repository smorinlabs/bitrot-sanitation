//! Review finding B2, closed in the pipeline: for a plan with a git
//! footprint, step 10b (and its repeat inside the worktree effect) plans
//! again and requires the plan that was shown. A world changed between
//! stage 5 and step 10b refuses with `BROT509` and runs nothing; an
//! unchanged world, including brot's own backup-ref numbering after its
//! transaction, passes. Against the recording fakes, with lane C2's
//! scripted worktree.

use std::sync::Arc;

use bitrot_sanitation_core::BrotError;
use bitrot_sanitation_core::clean::{Checkpoint, RefusalKey};
use bitrot_sanitation_core::config::Config;
use bitrot_sanitation_core::context::Caller;
use bitrot_sanitation_core::fakes::{FakeLiveness, FakeRepo};
use bitrot_sanitation_core::model::{NewObject, ObjectId, Source, Status};
use bitrot_sanitation_core::ports::{FsPort, GitEnd, GitOutput};
use bitrot_sanitation_core::service::{CleanReport, CleanRequest, HostFacts, Services};
use bitrot_sanitation_core::store::{self, InMemoryStore};
use bitrot_sanitation_core::types::contract::ContractWorld;
use bitrot_sanitation_core::types::{ObjectType, RawLocator, WorktreeType, builtin_registry};

const H: &str = "1111111111111111111111111111111111111111";
const H2: &str = "3333333333333333333333333333333333333333";
const P: &str = "2222222222222222222222222222222222222222";
const WT: &str = "/w/wt";
const COMMON: &str = "/r/.git";
const ENTRY: &str = "/r/.git/worktrees/wt";
/// `worktree list` calls before the removal of a stale entry (stage 1 adds
/// one to the live count).
const STALE_LISTED: usize = 6;

fn exit(code: i32, stdout: &str) -> GitOutput {
    GitOutput {
        end: GitEnd::Exit(code),
        stdout: stdout.as_bytes().to_vec(),
        stderr: Vec::new(),
    }
}

fn listing() -> GitOutput {
    GitOutput::ok(format!(
        "worktree /r\0HEAD {H}\0branch refs/heads/main\0\0worktree {WT}\0HEAD {H}\0branch refs/heads/topic\0\0"
    ))
}

fn primary_only() -> GitOutput {
    GitOutput::ok(format!("worktree /r\0HEAD {H}\0branch refs/heads/main\0\0"))
}

/// Three answers for a command whose answer changes once stage 5 has
/// planned: the check and the plan see `before`, step 10b sees `after`
/// (`on_seq` repeats its last answer).
fn changes(before: &str, after: &str) -> Vec<GitOutput> {
    vec![
        GitOutput::ok(before.to_owned()),
        GitOutput::ok(before.to_owned()),
        GitOutput::ok(after.to_owned()),
    ]
}

/// The repository `/r` with the linked worktree `/w/wt` (live) or its
/// stale entry, complete history, pushed. `first` scripts win over the
/// defaults; `seq` scripts are sequences. `first` repositories are found
/// before `/r` (the fake answers with the first that holds a path).
fn world(
    live: bool,
    seq: &[(&[&str], Vec<GitOutput>)],
    listed: usize,
    first: &[FakeRepo],
) -> ContractWorld {
    let w = ContractWorld::default();
    for r in first {
        w.git.repo(r.clone());
    }
    w.git.repo(FakeRepo {
        common_dir: COMMON.into(),
        worktrees: vec!["/r".into(), WT.into()],
        ..FakeRepo::default()
    });
    w.fs.file("/db/brot.db")
        .dir("/r/.git/objects/pack")
        .dir("/r/.git/objects/ab")
        .dir("/r/.git/objects/info")
        .dir("/r/.git/info")
        .dir(ENTRY)
        .dir(WT)
        .file("/w/wt/.git")
        .file("/w/wt/a");
    w.fs.write(format!("{ENTRY}/gitdir"), b"/w/wt/.git\n");
    let g = &w.git_run;
    for (prefix, outs) in seq {
        g.on_seq(prefix, outs.clone());
    }
    let (listed_n, listed) = (listed, listing());
    g.on_seq(
        &["worktree", "list"],
        vec![listed.clone(); listed_n]
            .into_iter()
            .chain([primary_only()])
            .collect(),
    );
    let fs = Arc::clone(&w.fs);
    g.on(&["worktree", "remove"], GitOutput::ok(""));
    g.then(&["worktree", "remove"], move || {
        fs.remove(WT);
    });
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
    g.on(&["config", "--get", "extensions.partialclone"], exit(1, ""));
    g.on(&["config", "--type=bool"], exit(1, ""));
    g.on(
        &["rev-parse", "--is-shallow-repository"],
        GitOutput::ok("false\n"),
    );
    g.on(&["rev-list", "--objects"], GitOutput::ok(""));
    g.on(&["for-each-ref", "--format=%(refname)"], GitOutput::ok(""));
    g.repo(
        if live { WT } else { ENTRY },
        &[("HEAD", H), ("refs/worktree/late", P)],
    );
    if !live {
        w.fs.remove(WT);
    }
    w
}

struct Run {
    cw: ContractWorld,
    store: InMemoryStore,
    id: ObjectId,
}

impl Run {
    /// `listed`: how many `worktree list` calls see the worktree before
    /// `git worktree remove` (the check, the two plans, the effect's first
    /// read, and the `--force` repeat's check and plan).
    fn new(live: bool, seq: &[(&[&str], Vec<GitOutput>)], listed: usize) -> Self {
        Self::with_repos(live, seq, listed, &[])
    }

    /// [`Run::new`] with `first` repositories found before `/r`.
    fn with_repos(
        live: bool,
        seq: &[(&[&str], Vec<GitOutput>)],
        listed: usize,
        first: &[FakeRepo],
    ) -> Self {
        let cw = world(live, seq, listed, first);
        if !live {
            // Canonicalize while the directory is there, as registration
            // did; then it is removed by hand.
            cw.fs.dir(WT).file("/w/wt/.git");
        }
        let loc = WorktreeType
            .canonicalize(&RawLocator::new(WT, "/w"), &cw.ports())
            .expect("canonicalize");
        if !live {
            cw.fs.remove(WT);
        }
        let store = InMemoryStore::new();
        let id = store::write(&store, |tx| {
            tx.insert_object(&NewObject {
                type_key: "worktree".to_owned(),
                subtype: None,
                locator_key: loc.key.clone(),
                locator_json: loc.json(),
                status: if live { Status::Active } else { Status::Gone },
                needs_validation: false,
                status_reason: "seeded".to_owned(),
                now: "2026-01-01T00:00:00Z".to_owned(),
            })
        })
        .expect("insert");
        Self { cw, store, id }
    }

    fn clean(&self, overrides: &[RefusalKey]) -> Result<CleanReport, BrotError> {
        let types = builtin_registry();
        let host = HostFacts {
            hostname: "h".to_owned(),
            os_user: "u".to_owned(),
            brot_version: "0.5.0".to_owned(),
        };
        let svc = Services {
            store: &self.store,
            types: &types,
            ports: self.cw.ports(),
            clock: &self.cw.clock,
            host: &host,
        };
        let config = Config::default();
        let live = FakeLiveness::new();
        let confirm = |_: &str| -> Result<bool, BrotError> { panic!("no prompt without a TTY") };
        svc.object_clean(
            &Caller {
                session: None,
                source: Source::Agent,
            },
            &CleanRequest {
                ids: &[self.id],
                mode: None,
                dry_run: false,
                force: false,
                force_agent: !overrides.is_empty(),
                overrides,
                reason: Some("finished"),
                yes: false,
                fail_fast: false,
                no_input: false,
                stdin_tty: false,
                config: &config,
                confirm: &confirm,
                forge: &self.cw.forge,
                liveness: &live,
            },
            &self.cw.clean_ports(),
        )
    }

    /// Whether git was asked to change anything.
    fn ran(&self) -> Vec<String> {
        self.cw
            .git_run
            .calls()
            .iter()
            .map(|c| c.args.join(" "))
            .filter(|a| a.contains("update-ref") || a.contains("worktree remove"))
            .collect()
    }

    fn status(&self) -> Status {
        store::read(&self.store, |r| r.object(self.id))
            .expect("read")
            .expect("object")
            .status
    }
}

fn refused(r: &Run, overrides: &[RefusalKey], phrase: &str) {
    let e = r.clean(overrides).expect_err("refused");
    assert_eq!(e.code.as_str(), "BROT509", "{}", e.message);
    assert!(e.message.contains(phrase), "{}", e.message);
    assert!(r.ran().is_empty(), "nothing may run: {:?}", r.ran());
    assert_ne!(r.status(), Status::Cleaning, "released");
}

/// An unchanged world passes step 10b and its repeat (which runs after
/// this clean's own backup-ref transaction, so the next free `<k>` moved).
#[test]
fn b2_an_unchanged_world_passes() {
    let r = Run::new(true, &[], 5);
    r.clean(&[]).expect("quarantined");
    assert_eq!(r.status(), Status::Quarantined);
    assert!(r.ran().iter().any(|a| a.contains("worktree remove")));
    // Under a cleared `dirty-tree`, `--force` makes the effect repeat step
    // 10b after the backup refs were written: still equal.
    let dirty = "? new.txt\0";
    let r = Run::new(true, &[(&["status"], vec![GitOutput::ok(dirty)])], 7);
    r.clean(&[RefusalKey::DirtyTree])
        .expect("quarantined under --force");
    let calls = r.ran();
    assert!(
        calls.iter().any(|a| a.contains("worktree remove --force")),
        "{calls:?}"
    );
}

/// A private ref created between the plan and step 10b (the reviewer's
/// reproduction) refuses and nothing runs.
#[test]
fn b2_a_private_ref_created_after_the_plan_refuses() {
    let late = format!("{P} refs/worktree/late\n");
    let r = Run::new(
        true,
        &[(
            &["for-each-ref", "--format=%(objectname) %(refname)"],
            changes("", &late),
        )],
        5,
    );
    refused(
        &r,
        &[],
        "a private ref was created since the plan was shown: refs/worktree/late",
    );
}

/// A file modified or created under a cleared `dirty-tree` after the plan
/// listed the files to delete refuses: the new file was never shown.
#[test]
fn b2_a_dirty_file_added_under_a_cleared_dirty_tree_refuses() {
    let r = Run::new(
        true,
        &[(
            &["status"],
            changes("? new.txt\0", "? new.txt\0? later.txt\0"),
        )],
        7,
    );
    refused(
        &r,
        &[RefusalKey::DirtyTree],
        "a file was modified or created since the plan was shown: later.txt",
    );
}

/// HEAD moved between the plan and step 10b refuses.
#[test]
fn b2_head_moved_refuses() {
    let r = Run::new(
        true,
        &[(
            &["rev-parse", "--verify"],
            changes(&format!("{H}\n"), &format!("{H2}\n")),
        )],
        5,
    );
    refused(&r, &[], "HEAD moved since the plan was shown");
}

/// A stale entry: a path staged after the plan, under a cleared
/// `dirty-tree`, refuses.
#[test]
fn b2_a_staged_path_added_in_a_stale_entry_refuses() {
    let r = Run::new(
        false,
        &[(&["diff-index"], changes("M\0a\0", "M\0a\0A\0b\0"))],
        STALE_LISTED,
    );
    refused(
        &r,
        &[RefusalKey::DirtyTree],
        "a path was staged since the plan was shown: A b",
    );
}

#[test]
fn the_fixture_stale_entry_cleans_when_nothing_changes() {
    let r = Run::new(false, &[], STALE_LISTED);
    r.clean(&[]).expect("cleaned");
    assert_eq!(r.status(), Status::Cleaned);
}

/// P15: the worktree `/w/wt` with its submodule `lib` checked out
/// (repository at `<entry>/modules/lib`), cleaned under a cleared
/// `submodules`.
fn submodule_run() -> Run {
    let stage = format!("100644 aaaa 0\ta\x00160000 {H} 0\tlib\0");
    let lib = FakeRepo {
        common_dir: format!("{ENTRY}/modules/lib").into(),
        worktrees: vec!["/w/wt/lib".into()],
        ..FakeRepo::default()
    };
    let r = Run::with_repos(
        true,
        &[(&["ls-files", "--stage"], vec![GitOutput::ok(stage)])],
        7,
        &[lib],
    );
    r.cw.fs
        .write(format!("{ENTRY}/commondir"), b"../..\n")
        .file(format!("{ENTRY}/modules/lib/HEAD"))
        .write(
            "/w/wt/lib/.git",
            format!("gitdir: {ENTRY}/modules/lib\n").as_bytes(),
        );
    r
}

/// [`submodule_run`], with `lib` paused in a rebase when the run reaches
/// `at`.
fn paused_submodule_run(at: Checkpoint) -> Run {
    let r = submodule_run();
    let fs = Arc::clone(&r.cw.fs);
    r.cw.checkpoints.at(at, move || {
        fs.file(format!("{ENTRY}/modules/lib/rebase-merge/autostash"));
    });
    r
}

/// P15-TS03: a submodule paused after the plan was shown refuses at step
/// 10b with `BROT509`, naming `operation-in-progress`; nothing runs.
#[test]
fn p15_a_submodule_paused_after_the_plan_refuses_at_step_10b() {
    let r = paused_submodule_run(Checkpoint::AfterClaim);
    refused(
        &r,
        &[RefusalKey::Submodules],
        "BROT504:operation-in-progress",
    );
}

/// P15-TS03: a submodule paused after step 10b, between the backup-ref
/// transaction and `git worktree remove --force`, refuses in the effect's
/// repeat of step 10b; no `git worktree remove` runs and the worktree
/// stays.
#[test]
fn p15_a_submodule_paused_after_step_10b_refuses_in_the_repeat() {
    let r = paused_submodule_run(Checkpoint::AfterRefTransaction);
    let e = r.clean(&[RefusalKey::Submodules]).expect_err("refused");
    assert_eq!(e.code.as_str(), "BROT509", "{}", e.message);
    assert!(
        e.message.contains("BROT504:operation-in-progress"),
        "{}",
        e.message
    );
    let ran = r.ran();
    assert!(ran.iter().any(|a| a.contains("update-ref")), "{ran:?}");
    assert!(
        !ran.iter().any(|a| a.contains("worktree remove")),
        "{ran:?}"
    );
    assert_ne!(r.status(), Status::Cleaning, "released");
    assert!(
        r.cw.fs.lstat(std::path::Path::new(WT)).unwrap().is_some(),
        "the worktree stays"
    );
}

/// The control: the same submodule, never paused, is cleaned under the
/// cleared `submodules` with one `--force`.
#[test]
fn p15_the_unpaused_submodule_fixture_cleans_under_force() {
    let r = submodule_run();
    r.clean(&[RefusalKey::Submodules]).expect("cleaned");
    assert!(
        r.ran()
            .iter()
            .any(|a| a.contains("worktree remove --force"))
    );
}

/// P15 review M1: a linked worktree of the submodule repository, added
/// after step 10b, stops the effect's repeat with the `BROT504` error no
/// override clears; no `git worktree remove` runs.
#[test]
fn p15_a_submodule_worktree_added_after_step_10b_stops_the_repeat() {
    let r = submodule_run();
    let fs = Arc::clone(&r.cw.fs);
    r.cw.checkpoints
        .at(Checkpoint::AfterRefTransaction, move || {
            fs.write(
                format!("{ENTRY}/modules/lib/worktrees/libwt/gitdir"),
                b"/s/libwt/.git\n",
            );
        });
    let e = r.clean(&[RefusalKey::Submodules]).expect_err("stopped");
    assert!(e.message.contains("/s/libwt"), "{}", e.message);
    assert!(e.message.contains("no override clears"), "{}", e.message);
    let ran = r.ran();
    assert!(ran.iter().any(|a| a.contains("update-ref")), "{ran:?}");
    assert!(
        !ran.iter().any(|a| a.contains("worktree remove")),
        "{ran:?}"
    );
    assert_ne!(r.status(), Status::Cleaning, "released");
}
