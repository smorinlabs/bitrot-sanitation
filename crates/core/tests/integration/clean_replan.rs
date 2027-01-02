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
                planes: bitrot_sanitation_core::model::ObjectPlanes::for_initial_status(
                    if live { Status::Active } else { Status::Gone },
                    "2026-01-01T00:00:00Z",
                ),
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
                expect_plan: None,
                fail_fast: false,
                no_input: false,
                stdin_tty: false,
                config: &config,
                confirm: &confirm,
                forge: &self.cw.forge,
                liveness: &live,
                caller_cwd: None,
                from_sweep: false,
                sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                human_tty_session_target: false,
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

// ---------------------------------------------------------------------------
// P25-TS05 & P25-TS06: Step 10b / post-backup revalidation without `--force`,
// override action inventory logging, and borrower-first batch ordering.
// ---------------------------------------------------------------------------

/// Build a live worktree `/w/wt` with a gitignored checkout + bare mirror under
/// `.build/SourcePackages/`, plus an optional live sibling worktree `/w/wt2`.
fn ignored_repo_run(with_sibling: bool, extra_status: Option<Vec<GitOutput>>) -> Run {
    let list_text = if with_sibling {
        format!(
            "worktree /r\0HEAD {H}\0branch refs/heads/main\0\0\
             worktree {WT}\0HEAD {H}\0branch refs/heads/topic\0\0\
             worktree /w/wt2\0HEAD {H}\0branch refs/heads/other\0\0"
        )
    } else {
        format!(
            "worktree /r\0HEAD {H}\0branch refs/heads/main\0\0\
             worktree {WT}\0HEAD {H}\0branch refs/heads/topic\0\0"
        )
    };
    let status_seq = extra_status.unwrap_or_else(|| vec![GitOutput::ok("! .build/\0")]);
    // Generous listing count (includes stage 6d + step 10b + post-backup repeat).
    let mut seqs: Vec<(&[&str], Vec<GitOutput>)> = vec![(&["status"], status_seq)];
    let mut list_seq = vec![GitOutput::ok(list_text); 12];
    list_seq.push(primary_only());
    seqs.push((&["worktree", "list"], list_seq));
    let mut repos = Vec::new();
    if with_sibling {
        repos.push(FakeRepo {
            common_dir: COMMON.into(),
            worktrees: vec!["/r".into(), WT.into(), "/w/wt2".into()],
            ..FakeRepo::default()
        });
    }
    let r = Run::with_repos(true, &seqs, 12, &repos);
    // Add gitignored checkout + bare mirror inside `/w/wt/.build/SourcePackages/`.
    r.cw.fs
        .write(
            format!("{WT}/.build/SourcePackages/checkouts/pkg/.git/HEAD"),
            b"ref: refs/heads/main\n",
        )
        .dir(format!(
            "{WT}/.build/SourcePackages/checkouts/pkg/.git/objects"
        ))
        .dir(format!(
            "{WT}/.build/SourcePackages/checkouts/pkg/.git/refs"
        ))
        .write(
            format!("{WT}/.build/SourcePackages/repositories/pkg-1/HEAD"),
            b"ref: refs/heads/main\n",
        )
        .dir(format!(
            "{WT}/.build/SourcePackages/repositories/pkg-1/objects"
        ))
        .dir(format!(
            "{WT}/.build/SourcePackages/repositories/pkg-1/refs"
        ));
    if with_sibling {
        r.cw.fs
            .dir("/r/.git/worktrees/wt2")
            .write("/r/.git/worktrees/wt2/gitdir", b"/w/wt2/.git\n")
            .dir("/w/wt2")
            .file("/w/wt2/.git");
    }
    r
}

/// P25-TS05: cleaning a live worktree with gitignored nested repos requires
/// `--override BROT506:ignored-repository`, executes plain `git worktree remove`
/// (NO `--force`!), still performs post-backup revalidation, and records the
/// exact approved `nested_repositories` inventory in the `override` action.
#[test]
fn p25_ts05_ignored_repo_cleans_without_force_and_logs_inventory() {
    let r = ignored_repo_run(false, None);
    // Without override: refused with BROT506:ignored-repository.
    let e = r.clean(&[]).expect_err("needs BROT506:ignored-repository");
    assert_eq!(e.code.as_str(), "BROT506", "{e:?}");
    assert!(
        e.message.contains("BROT506:ignored-repository"),
        "{}",
        e.message
    );

    // With override: cleans without `--force`!
    let r = ignored_repo_run(false, None);
    // Replace worktree list sequence so after `worktree remove` git lists primary only.
    let removed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let removed_flag = Arc::clone(&removed);
    let fs = Arc::clone(&r.cw.fs);
    r.cw.git_run.then(&["worktree", "remove"], move || {
        removed_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        fs.remove(WT);
    });
    // Exact worktree list call count for live clean + Stage 6d + Step 10b + post-backup repeat:
    // 1. Target::resolve (stage 2/check)
    // 2. Target::resolve (stage 5/plan)
    // 3. Stage 6d external alternates
    // 4. Step 10b check
    // 5. Step 10b same_plan
    // 6. Step 10b reverify_with_manifests
    // 7. Effect `before` list_worktrees
    // 8. Post-backup repeat check
    // 9. Post-backup repeat same_plan
    // 10. Post-backup repeat reverify_with_manifests
    // 11. Effect `after` list_worktrees -> primary_only()!
    let live_list = GitOutput::ok(format!(
        "worktree /r\0HEAD {H}\0branch refs/heads/main\0\0\
         worktree {WT}\0HEAD {H}\0branch refs/heads/topic\0\0"
    ));
    let mut seq = vec![live_list; 10];
    seq.push(primary_only());
    let r = {
        let mut seqs: Vec<(&[&str], Vec<GitOutput>)> = vec![
            (&["status"], vec![GitOutput::ok("! .build/\0")]),
            (&["worktree", "list"], seq),
        ];
        let r = Run::with_repos(true, &seqs, 10, &[]);
        r.cw.fs
            .write(
                format!("{WT}/.build/SourcePackages/checkouts/pkg/.git/HEAD"),
                b"ref: refs/heads/main\n",
            )
            .dir(format!(
                "{WT}/.build/SourcePackages/checkouts/pkg/.git/objects"
            ))
            .dir(format!(
                "{WT}/.build/SourcePackages/checkouts/pkg/.git/refs"
            ))
            .write(
                format!("{WT}/.build/SourcePackages/repositories/pkg-1/HEAD"),
                b"ref: refs/heads/main\n",
            )
            .dir(format!(
                "{WT}/.build/SourcePackages/repositories/pkg-1/objects"
            ))
            .dir(format!(
                "{WT}/.build/SourcePackages/repositories/pkg-1/refs"
            ));
        let _ = &mut seqs;
        r
    };
    let report = r
        .clean(&[RefusalKey::IgnoredRepository])
        .expect("cleaned without --force");
    assert_eq!(r.status(), Status::Quarantined);
    assert_eq!(report.objects[0].outcome, "quarantined");
    // Review Thread 8: successful result view preserves `nested_repositories`.
    let plan_view = report.objects[0]
        .plan
        .as_ref()
        .expect("executed result carries plan view");
    assert_eq!(
        plan_view.nested_repositories.len(),
        2,
        "{:?}",
        plan_view.nested_repositories
    );
    assert_eq!(
        plan_view.nested_repositories[0].rel_path,
        ".build/SourcePackages/checkouts/pkg"
    );
    assert_eq!(
        plan_view.nested_repositories[1].rel_path,
        ".build/SourcePackages/repositories/pkg-1"
    );
    let ran = r.ran();
    assert!(
        ran.iter().any(|a| a == &format!("worktree remove {WT}")),
        "must run plain `worktree remove` without --force: {ran:?}"
    );
    assert!(
        !ran.iter().any(|a| a.contains("worktree remove --force")),
        "must NOT pass --force: {ran:?}"
    );
    // Verify override action logged `nested_repositories`.
    let actions = store::read(&r.store, |sr| sr.actions(Some(r.id))).unwrap();
    let ov = actions
        .iter()
        .find(|a| a.action == bitrot_sanitation_core::model::Action::Override)
        .expect("override action logged");
    let detail: serde_json::Value = serde_json::from_str(&ov.detail).unwrap();
    let repos = detail["nested_repositories"]
        .as_array()
        .expect("nested_repositories recorded in override action");
    assert_eq!(repos.len(), 2, "{detail}");
    assert_eq!(repos[0]["rel_path"], ".build/SourcePackages/checkouts/pkg");
    assert_eq!(
        repos[1]["rel_path"],
        ".build/SourcePackages/repositories/pkg-1"
    );
}

/// P25-TS05: a surviving sibling acquiring `objects/info/alternates` AFTER
/// Stage 6 (`AfterClaim`) OR AFTER backup refs (`AfterRefTransaction`) with
/// `force == false` releases the claim with `BROT509` and never runs
/// `git worktree remove`.
#[test]
fn p25_ts05_post_claim_and_post_backup_sibling_alternates_release_with_brot509() {
    for (cp, expect_backup) in [
        (Checkpoint::AfterClaim, false),
        (Checkpoint::AfterRefTransaction, true),
    ] {
        let r = ignored_repo_run(true, None);
        let fs = Arc::clone(&r.cw.fs);
        r.cw.checkpoints.at(cp, move || {
            fs.dir("/w/wt2/.build/SourcePackages/checkouts/pkg/.git/objects/info")
                .write(
                    "/w/wt2/.build/SourcePackages/checkouts/pkg/.git/objects/info/alternates",
                    format!("{WT}/.build/SourcePackages/repositories/pkg-1/objects\n").as_bytes(),
                );
        });
        let e = r
            .clean(&[RefusalKey::IgnoredRepository])
            .expect_err("must release with BROT509");
        assert_eq!(e.code.as_str(), "BROT509", "{cp:?}: {}", e.message);
        assert!(
            e.message.contains("alternates") && e.message.contains("/w/wt2"),
            "{cp:?}: {}",
            e.message
        );
        let ran = r.ran();
        assert_eq!(
            ran.iter().any(|a| a.contains("update-ref")),
            expect_backup,
            "{cp:?}: {ran:?}"
        );
        assert!(
            !ran.iter().any(|a| a.contains("worktree remove")),
            "{cp:?}: worktree remove must NOT run: {ran:?}"
        );
        assert_ne!(r.status(), Status::Cleaning, "{cp:?}: claim released");
        assert!(
            r.cw.fs.lstat(std::path::Path::new(WT)).unwrap().is_some(),
            "{cp:?}: worktree untouched"
        );
    }
}

/// P25-TS05: a new nested-repo hazard (or file inside `.build/`) appearing
/// after backup refs (`AfterRefTransaction`) with `force == false` releases the
/// claim with `BROT509` without starting `git worktree remove`.
#[test]
fn p25_ts05_post_backup_mutation_releases_with_brot509_without_force() {
    let r = ignored_repo_run(false, None);
    let fs = Arc::clone(&r.cw.fs);
    r.cw.checkpoints
        .at(Checkpoint::AfterRefTransaction, move || {
            fs.file(format!(
                "{WT}/.build/SourcePackages/checkouts/pkg/.git/MERGE_HEAD"
            ));
        });
    let e = r
        .clean(&[RefusalKey::IgnoredRepository])
        .expect_err("post-backup drift must fail with BROT509");
    assert_eq!(e.code.as_str(), "BROT509", "{}", e.message);
    let ran = r.ran();
    assert!(ran.iter().any(|a| a.contains("update-ref")), "{ran:?}");
    assert!(
        !ran.iter().any(|a| a.contains("worktree remove")),
        "worktree remove must NOT run: {ran:?}"
    );
    assert_ne!(r.status(), Status::Cleaning);
}

/// P25-TS05: `.gitignore` mutation between Stage 5 and Step 10b (removing
/// `.build/` from ignored paths) releases the claim with `BROT509`.
#[test]
fn p25_ts05_gitignore_mutation_after_plan_releases_with_brot509() {
    // status call 1 (stage 2 check): empty or ignored (stage 2 runs without --ignored)
    // status call 2 (stage 5 plan): `! .build/`
    // status call 3 (step 10b check): ``
    // status call 4 (step 10b same_plan): `` (no longer ignored!)
    let status_seq = vec![
        GitOutput::ok(""),
        GitOutput::ok("! .build/\0"),
        GitOutput::ok(""),
        GitOutput::ok(""),
    ];
    let r = ignored_repo_run(false, Some(status_seq));
    let e = r
        .clean(&[RefusalKey::IgnoredRepository])
        .expect_err("gitignore change must refuse BROT509");
    assert_eq!(e.code.as_str(), "BROT509", "{}", e.message);
    assert!(r.ran().is_empty(), "nothing may run: {:?}", r.ran());
    assert_ne!(r.status(), Status::Cleaning);
}

/// P25-TS06: multi-worktree batch reorders borrowers before providers in both
/// `--dry-run` and real runs; a failed borrower still blocks its provider with
/// hard `BROT505`; a mutual cycle fails closed on both.
#[test]
fn p25_ts06_batch_borrower_first_ordering_and_failure_blocking() {
    fn batch_world(
        borrower_status: Status,
        mutual_cycle: bool,
    ) -> (ContractWorld, InMemoryStore, ObjectId, ObjectId) {
        let cw = ContractWorld::default();
        let wt1 = "/w/wt-provider";
        let wt2 = "/w/wt-borrower";
        let e1 = "/r/.git/worktrees/wt-provider";
        let e2 = "/r/.git/worktrees/wt-borrower";
        cw.git.repo(FakeRepo {
            common_dir: COMMON.into(),
            worktrees: vec!["/r".into(), wt1.into(), wt2.into()],
            ..FakeRepo::default()
        });
        cw.fs
            .file("/db/brot.db")
            .dir("/r/.git/objects/pack")
            .dir("/r/.git/objects/ab")
            .dir("/r/.git/objects/info")
            .dir("/r/.git/info")
            .dir(e1)
            .write(format!("{e1}/gitdir"), format!("{wt1}/.git\n").as_bytes())
            .dir(e2)
            .write(format!("{e2}/gitdir"), format!("{wt2}/.git\n").as_bytes())
            .dir(wt1)
            .file(format!("{wt1}/.git"))
            .write(
                format!("{wt1}/.build/SourcePackages/repositories/pkg/HEAD"),
                b"ref: refs/heads/main\n",
            )
            .dir(format!(
                "{wt1}/.build/SourcePackages/repositories/pkg/objects"
            ))
            .dir(format!("{wt1}/.build/SourcePackages/repositories/pkg/refs"))
            .dir(wt2)
            .file(format!("{wt2}/.git"))
            .write(
                format!("{wt2}/.build/SourcePackages/checkouts/pkg/.git/HEAD"),
                b"ref: refs/heads/main\n",
            )
            .dir(format!(
                "{wt2}/.build/SourcePackages/checkouts/pkg/.git/objects/info"
            ))
            .dir(format!(
                "{wt2}/.build/SourcePackages/checkouts/pkg/.git/refs"
            ))
            .write(
                format!("{wt2}/.build/SourcePackages/checkouts/pkg/.git/objects/info/alternates"),
                format!("{wt1}/.build/SourcePackages/repositories/pkg/objects\n").as_bytes(),
            );
        if mutual_cycle {
            cw.fs
                .dir(format!(
                    "{wt1}/.build/SourcePackages/repositories/pkg/objects/info"
                ))
                .write(
                    format!("{wt1}/.build/SourcePackages/repositories/pkg/objects/info/alternates"),
                    format!("{wt2}/.build/SourcePackages/checkouts/pkg/.git/objects\n").as_bytes(),
                );
        }

        let g = &cw.git_run;
        let both = GitOutput::ok(format!(
            "worktree /r\0HEAD {H}\0branch refs/heads/main\0\0\
             worktree {wt1}\0HEAD {H}\0branch refs/heads/p\0\0\
             worktree {wt2}\0HEAD {H}\0branch refs/heads/b\0\0"
        ));
        g.on(&["worktree", "list"], both);
        g.on(
            &["rev-parse", "--git-dir"],
            GitOutput::ok(format!("{e2}\n")),
        );
        g.on(&["rev-parse", "--verify"], GitOutput::ok(format!("{H}\n")));
        g.on(
            &["for-each-ref", "--format=%(objectname) %(refname)"],
            GitOutput::ok(""),
        );
        g.on(&["status"], GitOutput::ok("! .build/\0"));
        g.on(&["ls-files", "-v"], GitOutput::ok(""));
        g.on(&["ls-files", "--stage"], GitOutput::ok(""));
        g.on(&["rev-list", "HEAD"], GitOutput::ok(""));
        g.on(&["rev-list", "--all"], GitOutput::ok(""));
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
        g.repo(wt1, &[("HEAD", H)]);
        g.repo(wt2, &[("HEAD", H)]);

        let loc1 = WorktreeType
            .canonicalize(&RawLocator::new(wt1, "/w"), &cw.ports())
            .unwrap();
        let loc2 = WorktreeType
            .canonicalize(&RawLocator::new(wt2, "/w"), &cw.ports())
            .unwrap();
        let store = InMemoryStore::new();
        let id1 = store::write(&store, |tx| {
            tx.insert_object(&NewObject {
                type_key: "worktree".to_owned(),
                subtype: None,
                locator_key: loc1.key.clone(),
                locator_json: loc1.json(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "seeded".to_owned(),
                now: "2026-01-01T00:00:00Z".to_owned(),
                planes: bitrot_sanitation_core::model::ObjectPlanes::ephemeral_unknown(),
            })
        })
        .unwrap();
        let id2 = store::write(&store, |tx| {
            tx.insert_object(&NewObject {
                type_key: "worktree".to_owned(),
                subtype: None,
                locator_key: loc2.key.clone(),
                locator_json: loc2.json(),
                status: borrower_status,
                needs_validation: false,
                status_reason: "seeded".to_owned(),
                now: "2026-01-01T00:00:00Z".to_owned(),
                planes: bitrot_sanitation_core::model::ObjectPlanes::for_initial_status(
                    borrower_status,
                    "2026-01-01T00:00:00Z",
                ),
            })
        })
        .unwrap();
        (cw, store, id1, id2)
    }

    let run_batch = |cw: &ContractWorld,
                     store: &InMemoryStore,
                     ids: &[ObjectId],
                     dry_run: bool,
                     overrides: &[RefusalKey]| {
        let types = builtin_registry();
        let host = HostFacts {
            hostname: "h".to_owned(),
            os_user: "u".to_owned(),
            brot_version: "0.10.0".to_owned(),
        };
        let svc = Services {
            store,
            types: &types,
            ports: cw.ports(),
            clock: &cw.clock,
            host: &host,
        };
        let config = Config::default();
        let live = FakeLiveness::new();
        let confirm = |_: &str| -> Result<bool, BrotError> { panic!("no prompt") };
        svc.object_clean(
            &Caller {
                session: None,
                source: Source::Agent,
            },
            &CleanRequest {
                ids,
                mode: None,
                dry_run,
                force: false,
                force_agent: !overrides.is_empty(),
                overrides,
                reason: Some("batch"),
                yes: false,
                expect_plan: None,
                fail_fast: false,
                no_input: false,
                stdin_tty: false,
                config: &config,
                confirm: &confirm,
                forge: &cw.forge,
                liveness: &live,
                caller_cwd: None,
                from_sweep: false,
                sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                human_tty_session_target: false,
            },
            &cw.clean_ports(),
        )
        .unwrap()
    };

    // 1. Dry-run of [provider, borrower]: reordered to [borrower, provider],
    //    both reach Stage 8 `planned` (and provider notes the borrower dependency).
    let (cw, store, provider, borrower) = batch_world(Status::Active, false);
    let report = run_batch(
        &cw,
        &store,
        &[provider, borrower],
        true,
        &[RefusalKey::IgnoredRepository],
    );
    assert_eq!(report.reordered, Some(vec![borrower, provider]));
    assert_eq!(report.objects[0].id, borrower);
    assert_eq!(report.objects[0].outcome, "planned");
    assert_eq!(report.objects[1].id, provider);
    assert_eq!(report.objects[1].outcome, "planned");
    assert!(report.exit_error().is_none(), "{report:#?}");
    let p_notes = &report.objects[1].plan.as_ref().unwrap().notes;
    assert!(
        p_notes.iter().any(|n| n.contains("/w/wt-borrower")),
        "{p_notes:?}"
    );

    // 1b. Review Thread 6: when a dry-run borrower has an uncleared refusal
    //     (e.g. a stateful file without `--override BROT506:stateful-file`),
    //     its roots must NOT be added to `dry_run_assumed_removed`, so the
    //     provider still reports its hard `BROT505` borrower denial.
    let (cw, store, provider, borrower) = batch_world(Status::Active, false);
    cw.fs.file("/w/wt-borrower/.build/secret.pem");
    let report = run_batch(
        &cw,
        &store,
        &[provider, borrower],
        true,
        &[RefusalKey::IgnoredRepository],
    );
    assert_eq!(report.reordered, Some(vec![borrower, provider]));
    assert_eq!(report.objects[0].id, borrower);
    assert_eq!(report.objects[0].outcome, "planned");
    assert_eq!(
        report.objects[0].code,
        Some("BROT506"),
        "borrower must carry uncleared stateful-file refusal: {:?}",
        report.objects[0]
    );
    assert_eq!(report.objects[1].id, provider);
    assert_eq!(
        report.objects[1].code,
        Some("BROT505"),
        "provider must NOT assume refused dry-run borrower was removed: {:?}",
        report.objects[1]
    );
    assert!(
        report.objects[1]
            .message
            .as_deref()
            .unwrap()
            .contains("/w/wt-borrower"),
        "{:?}",
        report.objects[1]
    );

    // 2. If borrower fails (pinned `keep`), provider STILL hard-blocks with BROT505!
    let (cw, store, provider, borrower) = batch_world(Status::Keep, false);
    let report = run_batch(
        &cw,
        &store,
        &[provider, borrower],
        false,
        &[RefusalKey::IgnoredRepository],
    );
    assert_eq!(report.reordered, Some(vec![borrower, provider]));
    assert_eq!(report.objects[0].id, borrower);
    assert_eq!(report.objects[0].code, Some("BROT503"));
    assert_eq!(report.objects[1].id, provider);
    assert_eq!(report.objects[1].code, Some("BROT505"));
    assert!(
        report.objects[1]
            .message
            .as_deref()
            .unwrap()
            .contains("/w/wt-borrower"),
        "{:?}",
        report.objects[1]
    );

    // 3. Mutual cycle fails closed with BROT505 on BOTH in dry-run and real run.
    let (cw, store, a, b) = batch_world(Status::Active, true);
    for dry in [true, false] {
        let report = run_batch(&cw, &store, &[a, b], dry, &[RefusalKey::IgnoredRepository]);
        assert_eq!(report.objects[0].code, Some("BROT505"), "dry={dry}");
        assert_eq!(report.objects[1].code, Some("BROT505"), "dry={dry}");
    }

    // 4. `clean.policy = "confirm-batch"` (P22): reorders borrowers before
    //    providers in the single batch prompt, and if the borrower fails during
    //    execution, Step 10b releases the provider with `BROT509` (never deleting it).
    let (cw, store, provider, borrower) = batch_world(Status::Active, false);
    cw.git_run.on(
        &["worktree", "remove"],
        exit(128, "simulated remove failure"),
    );
    let types = builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.10.0".to_owned(),
    };
    let svc = Services {
        store: &store,
        types: &types,
        ports: cw.ports(),
        clock: &cw.clock,
        host: &host,
    };
    let mut config = Config::default();
    config.clean.policy = bitrot_sanitation_core::config::CleanPolicy::ConfirmBatch;
    let live = FakeLiveness::new();
    let seen_prompt = std::sync::Mutex::new(String::new());
    let confirm = |text: &str| -> Result<bool, BrotError> {
        *seen_prompt.lock().unwrap() = text.to_owned();
        Ok(true)
    };
    let report = svc
        .object_clean(
            &Caller {
                session: None,
                source: Source::Human,
            },
            &CleanRequest {
                ids: &[provider, borrower],
                mode: Some(bitrot_sanitation_core::config::DeleteMode::BackupRef),
                dry_run: false,
                force: true,
                force_agent: false,
                overrides: &[RefusalKey::IgnoredRepository],
                reason: None,
                yes: false,
                expect_plan: None,
                fail_fast: false,
                no_input: false,
                stdin_tty: true,
                config: &config,
                confirm: &confirm,
                forge: &cw.forge,
                liveness: &live,
                caller_cwd: None,
                from_sweep: false,
                sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                human_tty_session_target: false,
            },
            &cw.clean_ports(),
        )
        .unwrap();
    assert_eq!(report.reordered, Some(vec![borrower, provider]));
    let prompt = seen_prompt.lock().unwrap().clone();
    let b_pos = prompt
        .find(&format!("Remove worktree {borrower} (risk:"))
        .expect("borrower section in prompt");
    let p_pos = prompt
        .find(&format!("Remove worktree {provider} (risk:"))
        .expect("provider section in prompt");
    assert!(
        b_pos < p_pos,
        "prompt must list borrower before provider:\n{prompt}"
    );
    assert_eq!(report.objects[0].id, borrower);
    assert_eq!(report.objects[0].code, Some("BROT103"));
    assert_eq!(report.objects[1].id, provider);
    assert_eq!(
        report.objects[1].code,
        Some("BROT509"),
        "{:#?}",
        report.objects[1]
    );
    assert!(
        report.objects[1]
            .message
            .as_deref()
            .unwrap()
            .contains("/w/wt-borrower"),
        "{:?}",
        report.objects[1]
    );
}

/// Review Thread 7 + Architecture Finding #1: quarantining a borrowing sibling
/// directory moves its payload into quarantine rather than deleting it, so
/// attempting to clean the provider directory afterward MUST still refuse with
/// hard `BROT505` (naming the held borrower) until the borrower is purged.
#[test]
fn p25_review_quarantined_borrower_directory_blocks_provider_clean() {
    use bitrot_sanitation_core::types::PathType;

    let cw = ContractWorld::default();
    let dir_p = "/w/dir-provider";
    let dir_b = "/w/dir-borrower";
    cw.fs
        .file("/db/brot.db")
        .dir("/db/quarantine")
        .write(format!("{dir_p}/mirror/HEAD"), b"ref: refs/heads/main\n")
        .dir(format!("{dir_p}/mirror/objects"))
        .dir(format!("{dir_p}/mirror/refs"))
        .write(format!("{dir_b}/sub/.git/HEAD"), b"ref: refs/heads/main\n")
        .dir(format!("{dir_b}/sub/.git/refs"))
        .write(
            format!("{dir_b}/sub/.git/objects/info/alternates"),
            b"../../../../dir-provider/mirror/objects\n",
        );

    let loc_p = PathType::DIRECTORY
        .canonicalize(&RawLocator::new(dir_p, "/w"), &cw.ports())
        .unwrap();
    let loc_b = PathType::DIRECTORY
        .canonicalize(&RawLocator::new(dir_b, "/w"), &cw.ports())
        .unwrap();
    let store = InMemoryStore::new();
    let id_p = store::write(&store, |tx| {
        tx.insert_object(&NewObject {
            type_key: "directory".to_owned(),
            subtype: None,
            locator_key: loc_p.key.clone(),
            locator_json: loc_p.json(),
            status: Status::Active,
            needs_validation: false,
            status_reason: "seeded".to_owned(),
            now: "2026-01-01T00:00:00Z".to_owned(),
            planes: bitrot_sanitation_core::model::ObjectPlanes::ephemeral_unknown(),
        })
    })
    .unwrap();
    let id_b = store::write(&store, |tx| {
        tx.insert_object(&NewObject {
            type_key: "directory".to_owned(),
            subtype: None,
            locator_key: loc_b.key.clone(),
            locator_json: loc_b.json(),
            status: Status::Active,
            needs_validation: false,
            status_reason: "seeded".to_owned(),
            now: "2026-01-01T00:00:00Z".to_owned(),
            planes: bitrot_sanitation_core::model::ObjectPlanes::ephemeral_unknown(),
        })
    })
    .unwrap();

    let types = builtin_registry();
    let host = HostFacts {
        hostname: "h".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.10.0".to_owned(),
    };
    let svc = Services {
        store: &store,
        types: &types,
        ports: cw.ports(),
        clock: &cw.clock,
        host: &host,
    };
    let config = Config::default();
    let live = FakeLiveness::new();
    let confirm = |_: &str| -> Result<bool, BrotError> { panic!("no prompt") };
    let clean = |ids: &[ObjectId], dry_run: bool| {
        svc.object_clean(
            &Caller {
                session: None,
                source: Source::Agent,
            },
            &CleanRequest {
                ids,
                mode: None,
                dry_run,
                force: false,
                force_agent: true,
                overrides: &[RefusalKey::NestedRepository],
                reason: Some("test"),
                yes: false,
                expect_plan: None,
                fail_fast: false,
                no_input: false,
                stdin_tty: false,
                config: &config,
                confirm: &confirm,
                forge: &cw.forge,
                liveness: &live,
                caller_cwd: None,
                from_sweep: false,
                sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                human_tty_session_target: false,
            },
            &cw.clean_ports(),
        )
    };

    // 1. Dry-run batch of [borrower, provider] in default `quarantine` mode
    //    must NOT assume the quarantined borrower is removed, so provider still
    //    fails with hard `BROT505`.
    let dry = clean(&[id_b, id_p], true).unwrap();
    assert_eq!(dry.objects[0].outcome, "planned");
    assert!(dry.objects[0].error.is_none());
    assert_eq!(
        dry.objects[1].code,
        Some("BROT505"),
        "quarantining borrower does not delete it: {:?}",
        dry.objects[1]
    );

    // 2. Quarantine the borrower directory (moves `/w/dir-borrower` into quarantine).
    let res_b = clean(&[id_b], false).unwrap();
    assert_eq!(res_b.objects[0].outcome, "quarantined");
    assert_eq!(
        res_b.objects[0]
            .plan
            .as_ref()
            .unwrap()
            .nested_repositories
            .len(),
        1
    );
    assert!(
        cw.fs.lstat(std::path::Path::new(dir_b)).unwrap().is_none(),
        "original borrower path moved to quarantine"
    );

    // 3. Attempting to clean the provider while the borrower is still held in
    //    quarantine MUST refuse with hard `BROT505` naming the borrower.
    let err_p = clean(&[id_p], false).expect_err("provider must refuse while borrower is held");
    assert_eq!(err_p.code.as_str(), "BROT505", "{err_p:?}");
    assert!(
        err_p.message.contains(dir_b) && err_p.message.contains("held in quarantine"),
        "{}",
        err_p.message
    );
}

/// Spin-off 1: Step 10b (and post-backup repeat) TOCTOU drift on a
/// self-contained gitignored linked worktree (locked or swapped inode between
/// Stage 6 and Stage 10) refuses with `BROT509`, releases the claim, and never
/// invokes `git worktree remove`.
#[test]
fn self_contained_worktree_step10b_toctou_drift_releases_with_brot509() {
    let inner_repo = format!("{WT}/.build/sandbox/repo");
    let inner_wt = format!("{WT}/.build/sandbox/linked");
    let inner_git = format!("{inner_repo}/.git");
    let inner_entry = format!("{inner_git}/worktrees/linked");

    for (cp, mutate_kind) in [
        (Checkpoint::AfterClaim, "lock"),
        (Checkpoint::AfterClaim, "swap"),
        (Checkpoint::AfterRefTransaction, "lock"),
    ] {
        let seqs: Vec<(&[&str], Vec<GitOutput>)> =
            vec![(&["status"], vec![GitOutput::ok("! .build/\0")])];
        let r = Run::with_repos(
            true,
            &seqs,
            10,
            &[FakeRepo {
                common_dir: std::path::PathBuf::from(&inner_git),
                worktrees: vec![
                    std::path::PathBuf::from(&inner_repo),
                    std::path::PathBuf::from(&inner_wt),
                ],
                ..FakeRepo::default()
            }],
        );
        r.cw.fs
            .write(format!("{inner_git}/HEAD"), b"ref: refs/heads/main\n")
            .dir(format!("{inner_git}/objects"))
            .dir(format!("{inner_git}/refs"))
            .write(format!("{inner_entry}/HEAD"), b"ref: refs/heads/feat\n")
            .write(format!("{inner_entry}/commondir"), b"../..\n")
            .write(
                format!("{inner_entry}/gitdir"),
                format!("{inner_wt}/.git\n").as_bytes(),
            )
            .write(
                format!("{inner_wt}/.git"),
                format!("gitdir: {inner_entry}\n").as_bytes(),
            );

        let fs = Arc::clone(&r.cw.fs);
        let entry_path = inner_entry.clone();
        let wt_path = inner_wt.clone();
        r.cw.checkpoints.at(cp, move || match mutate_kind {
            "lock" => {
                fs.write(format!("{entry_path}/locked"), b"hold\n");
            }
            "swap" => {
                fs.remove(&wt_path).write(
                    format!("{wt_path}/.git"),
                    format!("gitdir: {entry_path}\n").as_bytes(),
                );
            }
            _ => unreachable!(),
        });

        let e = r
            .clean(&[RefusalKey::IgnoredRepository])
            .expect_err("Step 10b drift on self-contained worktree must refuse BROT509");
        assert_eq!(
            e.code.as_str(),
            "BROT509",
            "{cp:?}/{mutate_kind}: {}",
            e.message
        );
        let ran = r.ran();
        assert!(
            !ran.iter().any(|a| a.contains("worktree remove")),
            "{cp:?}/{mutate_kind}: worktree remove must NOT run: {ran:?}"
        );
        assert_ne!(r.status(), Status::Cleaning, "{cp:?}/{mutate_kind}");
    }
}
