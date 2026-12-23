//! P05-TS04 (steps 2a–2g) and P05-TS18 against the fakes.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::*;
use crate::clean::{Refusal, RefusalKey};
use crate::config::Config;
use crate::context::Caller;
use crate::dbio::Snapshot;
use crate::fakes::{FakeLiveness, FakeRepo};
use crate::model::{NewObject, ObjectId, Source};
use crate::ports::{GitOutput, Ports, PrState};
use crate::service::{BlockerSpec, HostFacts, Scope};
use crate::store::InMemoryStore;
use crate::types::contract::ContractWorld;
use crate::types::{TypeRegistry, builtin_registry};

/// What the scripted type answers.
#[derive(Default)]
struct Script {
    existence: Option<Existence>,
    /// Answers given before `existence`, one per `locate` call.
    then: Vec<Existence>,
    refusals: Vec<RefusalKey>,
    checks: usize,
    locate_fails: bool,
}

/// A test double whose `locate` and `check` the test scripts.
struct Scripted(Arc<Mutex<Script>>);

impl ObjectType for Scripted {
    fn key(&self) -> &'static str {
        "scripted"
    }
    fn canonicalize(&self, raw: &RawLocator, _: &Ports<'_>) -> Result<Locator, BrotError> {
        Ok(Locator {
            type_key: "scripted",
            subtype: None,
            key: format!("scripted:{}", raw.input),
            fields: BTreeMap::from([("value".to_owned(), raw.input.clone())]),
        })
    }
    fn locate(&self, _: &Locator, _: &Ports<'_>) -> Result<Existence, BrotError> {
        let mut s = self.0.lock().unwrap();
        if s.locate_fails {
            return Err(BrotError::new(ErrorCode::Io, "checking: permission denied"));
        }
        if !s.then.is_empty() {
            return Ok(s.then.remove(0));
        }
        Ok(s.existence.clone().unwrap_or(Existence::Exists))
    }
    fn check(&self, _: &ObjectView<'_>, _: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
        let mut s = self.0.lock().unwrap();
        s.checks += 1;
        Ok(TypeCheck {
            refusals: s
                .refusals
                .iter()
                .map(|k| Refusal::new(*k, "scripted"))
                .collect(),
            ..TypeCheck::default()
        })
    }
    fn plan_clean(
        &self,
        _: &ObjectView<'_>,
        _: crate::config::DeleteMode,
        _: &crate::types::PlanPorts<'_>,
    ) -> Result<crate::clean::CleanPlan, BrotError> {
        Err(BrotError::new(
            ErrorCode::Unexpected,
            "scripted test double does not implement plan_clean",
        ))
    }
}

/// A type whose `check` fails with an error (surfaces without writing).
struct FailingCheck;

impl ObjectType for FailingCheck {
    fn key(&self) -> &'static str {
        "failing-check"
    }
    fn canonicalize(&self, raw: &RawLocator, _: &Ports<'_>) -> Result<Locator, BrotError> {
        Ok(Locator {
            type_key: "failing-check",
            subtype: None,
            key: format!("failing-check:{}", raw.input),
            fields: BTreeMap::from([("value".to_owned(), raw.input.clone())]),
        })
    }
    fn locate(&self, _: &Locator, _: &Ports<'_>) -> Result<Existence, BrotError> {
        Ok(Existence::Exists)
    }
    fn check(&self, _: &ObjectView<'_>, _: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
        Err(BrotError::new(
            ErrorCode::Unexpected,
            "failing-check test error",
        ))
    }
    fn plan_clean(
        &self,
        _: &ObjectView<'_>,
        _: crate::config::DeleteMode,
        _: &crate::types::PlanPorts<'_>,
    ) -> Result<crate::clean::CleanPlan, BrotError> {
        Err(BrotError::new(
            ErrorCode::Unexpected,
            "failing-check test error",
        ))
    }
}

struct World {
    cw: ContractWorld,
    store: InMemoryStore,
    types: TypeRegistry,
    host: HostFacts,
    live: FakeLiveness,
    locks: crate::fakes::FakeLocks,
    config: Config,
    script: Arc<Mutex<Script>>,
    caller: Caller,
}

const PR: &str = "https://github.com/o/x/pull/12";

impl World {
    fn new() -> Self {
        let script = Arc::new(Mutex::new(Script::default()));
        let mut types = builtin_registry();
        types.register(Box::new(Scripted(Arc::clone(&script))));
        types.register(Box::new(FailingCheck));
        let cw = ContractWorld::default();
        cw.fs.dir("/r/x/.git").dir("/r/x-wt").file("/w/f");
        cw.git.repo(FakeRepo {
            common_dir: "/r/x/.git".into(),
            worktrees: vec!["/r/x".into(), "/r/x-wt".into()],
            remotes: [("origin".to_owned(), "https://e.test/new.git".to_owned())].into(),
            refs: ["refs/heads/main", "refs/remotes/origin/main"]
                .map(str::to_owned)
                .into(),
        });
        Self {
            cw,
            store: InMemoryStore::new(),
            types,
            host: HostFacts {
                hostname: "h".to_owned(),
                os_user: "u".to_owned(),
                brot_version: "0.5.0".to_owned(),
            },
            live: FakeLiveness::new(),
            locks: crate::fakes::FakeLocks::new(),
            config: Config::default(),
            script,
            caller: Caller {
                session: None,
                source: Source::Human,
            },
        }
    }

    fn svc(&self) -> Services<'_> {
        Services {
            store: &self.store,
            types: &self.types,
            ports: self.cw.ports(),
            clock: &self.cw.clock,
            host: &self.host,
        }
    }

    fn locator(&self, type_key: &str, raw: &RawLocator) -> Locator {
        self.types
            .get(type_key)
            .unwrap()
            .canonicalize(raw, &self.cw.ports())
            .unwrap()
    }

    /// Insert an object with `loc` in `status`, as an earlier run left it.
    fn insert(&self, loc: &Locator, status: Status) -> ObjectId {
        store::write(&self.store, |tx| {
            tx.insert_object(&NewObject {
                type_key: loc.type_key.to_owned(),
                subtype: loc.subtype.clone(),
                locator_key: loc.key.clone(),
                locator_json: loc.json(),
                status,
                needs_validation: false,
                status_reason: "seeded".to_owned(),
                now: "2026-01-01T00:00:00Z".to_owned(),
                planes: crate::model::ObjectPlanes::for_initial_status(
                    status,
                    "2026-01-01T00:00:00Z",
                ),
            })
        })
        .unwrap()
    }

    fn row(&self, id: ObjectId) -> ObjectRow {
        store::read(&self.store, |r| super::super::require_object(r, id)).unwrap()
    }

    fn snapshot(&self) -> Snapshot {
        store::read(&self.store, |r| r.snapshot()).unwrap()
    }

    fn fresh(&self, id: ObjectId, dry_run: bool) -> Result<Fresh, BrotError> {
        let deps = FreshDeps {
            caller: &self.caller,
            eval: self.cw.eval_ports(),
            check: self.cw.check_ports(),
            liveness: &self.live,
            config: &self.config,
            locks: &self.locks,
            worktree_listed: None,
        };
        self.svc().fresh_status(&self.row(id), &deps, dry_run)
    }

    /// `git worktree list` of `/r/x` answers these worktrees, the primary
    /// first.
    fn list_worktrees(&self, paths: &[&str]) {
        let list: String = paths
            .iter()
            .map(|p| format!("worktree {p}\0HEAD {}\0detached\0\0", "a".repeat(40)))
            .collect();
        self.cw
            .git_run
            .on(&["worktree", "list"], GitOutput::ok(list));
    }

    fn block_on_pr(&self, id: ObjectId) {
        self.svc()
            .blocker_add(
                &self.caller,
                id,
                &BlockerSpec::Checked {
                    condition: crate::model::ConditionKind::PrMergedOrClosed,
                    reference: PR.to_owned(),
                    base: None,
                },
                Path::new("/w"),
            )
            .unwrap();
    }

    fn scripted(&self, status: Status) -> ObjectId {
        let loc = self.locator("scripted", &RawLocator::new("s1", "/w"));
        self.insert(&loc, status)
    }

    fn update_actions(&self, id: ObjectId) -> Vec<serde_json::Value> {
        store::read(&self.store, |r| r.actions(Some(id)))
            .unwrap()
            .into_iter()
            .filter(|a| a.action == Action::Update)
            .map(|a| serde_json::from_str(&a.detail).unwrap())
            .collect()
    }
}

fn code(r: Result<Fresh, BrotError>) -> &'static str {
    r.unwrap_err().code.as_str()
}

/// TS04: a stale stored status on a worktree git still lists refuses with
/// `BROT502` and is corrected with an `update` action whose `detail.source`
/// is `clean-stage-2`. A vanished file with zero remaining effects enters
/// `already_gone` instead without writing in Stage 2.
#[test]
fn ts04_a_stale_status_is_corrected_and_refused() {
    let w = World::new();
    let loc = w.locator("worktree", &RawLocator::new("/r/x-wt", "/w"));
    let id = w.insert(&loc, Status::Active);
    w.cw.fs.remove("/r/x-wt");
    w.list_worktrees(&["/r/x", "/r/x-wt"]);
    assert_eq!(code(w.fresh(id, false)), "BROT502");
    assert_eq!(w.row(id).status, Status::Gone);
    let updates = w.update_actions(id);
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["source"], "clean-stage-2");
    assert_eq!(updates[0]["from"], "active");
    assert_eq!(updates[0]["to"], "gone");

    let floc = w.locator("file", &RawLocator::new("/w/f", "/w"));
    let fid = w.insert(&floc, Status::Active);
    w.cw.fs.remove("/w/f");
    let before = w.snapshot();
    let fresh = w.fresh(fid, false).unwrap();
    assert!(fresh.already_gone);
    assert_eq!(
        w.snapshot(),
        before,
        "stage 2 writes nothing for already-gone"
    );
}

/// TS04 and design §9.3: under `--dry-run`, a stale listed worktree reports
/// the correction and refuses `BROT502` writing nothing, while a vanished file
/// enters `already_gone` writing nothing.
#[test]
fn ts04_a_dry_run_reports_the_correction_and_writes_nothing() {
    let w = World::new();
    let loc = w.locator("worktree", &RawLocator::new("/r/x-wt", "/w"));
    let id = w.insert(&loc, Status::Active);
    w.cw.fs.remove("/r/x-wt");
    w.list_worktrees(&["/r/x", "/r/x-wt"]);
    let before = w.snapshot();
    let e = w.fresh(id, true).unwrap_err();
    assert_eq!(e.code.as_str(), "BROT502");
    assert!(e.message.contains("nothing was written"), "{e:?}");
    assert_eq!(w.snapshot(), before);

    let floc = w.locator("file", &RawLocator::new("/w/f", "/w"));
    let fid = w.insert(&floc, Status::Active);
    w.cw.fs.remove("/w/f");
    let before = w.snapshot();
    let fresh = w.fresh(fid, true).unwrap();
    assert!(fresh.already_gone);
    assert_eq!(w.snapshot(), before);
}

/// TS04: an `active` worktree that became dirty returns its `DirtyTree`
/// refusal in `Fresh::check` so stage 4 acts on it (in v16 `ready` is
/// retired as a persisted status).
#[test]
fn ts04_an_active_object_whose_check_refuses_surfaces_refusal() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script.lock().unwrap().refusals = vec![RefusalKey::DirtyTree];
    let fresh = w.fresh(id, false).unwrap();
    assert_eq!(fresh.status, Status::Active);
    assert_eq!(fresh.check.keys(), vec![RefusalKey::DirtyTree]);
    assert_eq!(
        w.script.lock().unwrap().checks,
        1,
        "check runs once per call"
    );
}

/// TS04: "a stored `active` object whose checks pass is not refused at
/// stage 2"; a passing check never moves `active` to `ready`.
#[test]
fn ts04_an_active_object_with_passing_checks_is_not_refused() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    let before = w.snapshot();
    let fresh = w.fresh(id, false).unwrap();
    assert_eq!(fresh.status, Status::Active);
    assert!(fresh.check.passes());
    assert_eq!(w.snapshot(), before);
}

/// Lane D's first milestone: `custom` and `cloud`, whose existence is
/// unknown by nature, pass stage 2; `custom`'s check result carries
/// `no-check` for stage 4.
#[test]
fn ts04_custom_and_cloud_pass_stage_2() {
    let w = World::new();
    let mut raw = RawLocator::new("job-7", "/w");
    raw.subtype = Some("ci".to_owned());
    let custom = w.insert(&w.locator("custom", &raw), Status::Active);
    let fresh = w.fresh(custom, false).unwrap();
    assert_eq!(fresh.check.keys(), vec![RefusalKey::NoCheck]);
    let cloud_loc = w.locator(
        "cloud",
        &RawLocator::new("aws/123/us-east-1/s3-bucket/my-bucket", "/w"),
    );
    let cloud = w.insert(&cloud_loc, Status::Active);
    assert!(w.fresh(cloud, false).unwrap().check.passes());
}

/// A type whose `check` fails surfaces its error, writing nothing; it is
/// never read as "no refusals".
#[test]
fn ts04_a_failing_check_surfaces_and_writes_nothing() {
    let w = World::new();
    let loc = w.locator("failing-check", &RawLocator::new("u1", "/w"));
    let id = w.insert(&loc, Status::Active);
    let before = w.snapshot();
    let e = w.fresh(id, false).unwrap_err();
    assert_eq!(e.code.as_str(), "BROT000", "{e:?}");
    assert!(e.message.contains("failing-check"), "{e:?}");
    assert_eq!(w.snapshot(), before);
}

/// TS04: "a `satisfied` blocker whose condition is false again is
/// reopened and refuses".
#[test]
fn ts04_a_satisfied_blocker_false_again_reopens_and_refuses() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.block_on_pr(id);
    w.cw.forge.pr(PR, PrState::Merged);
    w.svc()
        .blocker_evaluate(
            &w.caller,
            Scope::All,
            &w.cw.forge,
            crate::service::NO_CHECKS,
        )
        .unwrap();
    assert_eq!(w.row(id).status, Status::Active);
    w.cw.forge.pr(PR, PrState::Open);
    assert_eq!(code(w.fresh(id, false)), "BROT502");
    assert_eq!(w.row(id).status, Status::Blocked);
    let b = store::read(&w.store, |r| r.blockers(Some(id))).unwrap();
    assert_eq!(b[0].state, BlockerState::Open);
}

/// Step 2g: when only blocker states change, they are written and the
/// pipeline goes on; under `--dry-run` they are not written.
#[test]
fn ts04_blocker_changes_alone_are_written_and_do_not_refuse() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.block_on_pr(id);
    w.block_on_pr(id);
    // Two open blockers: blocked. Both stay open while the PR is open.
    let mut other = w.row(id);
    assert_eq!(other.status, Status::Blocked);
    // Satisfy one through the store, then the PR stays open: it reopens.
    let ids: Vec<_> = store::read(&w.store, |r| r.blockers(Some(id)))
        .unwrap()
        .into_iter()
        .map(|b| b.id)
        .collect();
    store::write(&w.store, |tx| {
        tx.record_evaluation(
            ids[0],
            "true",
            BlockerState::Satisfied,
            "2026-01-01T00:00:00Z",
        )
    })
    .unwrap();
    w.cw.forge.pr(PR, PrState::Open);
    let before = w.snapshot();
    let dry = w.fresh(id, true).unwrap();
    assert_eq!(dry.status, Status::Blocked);
    assert_eq!(w.snapshot(), before, "dry run writes nothing");
    let fresh = w.fresh(id, false).unwrap();
    assert_eq!(fresh.status, Status::Blocked);
    other = w.row(id);
    assert_eq!(other.status, Status::Blocked);
    let states: Vec<_> = store::read(&w.store, |r| r.blockers(Some(id)))
        .unwrap()
        .into_iter()
        .map(|b| b.state)
        .collect();
    assert_eq!(states, vec![BlockerState::Open, BlockerState::Open]);
}

/// A signal during evaluation stops stage 2 with `BROT901`, nothing
/// written.
#[test]
fn ts04_a_signal_during_evaluation_writes_nothing() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.block_on_pr(id);
    w.cw.forge.pr(PR, PrState::Merged).cancel_after(0);
    let before = w.snapshot();
    assert_eq!(code(w.fresh(id, false)), "BROT901");
    assert_eq!(w.snapshot(), before);
}

/// TS04: "a parent directory replaced by a symlink refuses with `BROT509`
/// (locator form) and writes nothing".
#[test]
fn ts04_a_parent_replaced_by_a_symlink_refuses_with_brot509() {
    let w = World::new();
    w.cw.fs.dir("/w/d").file("/w/d/f");
    let loc = w.locator("file", &RawLocator::new("/w/d/f", "/w"));
    let id = w.insert(&loc, Status::Active);
    w.cw.fs.remove("/w/d");
    w.cw.fs.dir("/w/e").file("/w/e/f").symlink("/w/d", "/w/e");
    let before = w.snapshot();
    assert_eq!(code(w.fresh(id, false)), "BROT509");
    assert_eq!(w.snapshot(), before);
}

/// TS04: "a `git remote set-url` since registration refuses a remote
/// branch at step 2a with `BROT509`".
#[test]
fn ts04_a_remote_url_changed_since_registration_refuses_with_brot509() {
    let w = World::new();
    let mut raw = RawLocator::new("main", "/r/x");
    raw.remote = Some("origin".to_owned());
    let mut loc = w.locator("branch", &raw);
    // Registered when origin pointed elsewhere.
    loc.key = loc.key.replace("new.git", "old.git");
    loc.fields
        .insert("url".to_owned(), "https://e.test/old.git".to_owned());
    let id = w.insert(&loc, Status::Active);
    let before = w.snapshot();
    assert_eq!(code(w.fresh(id, false)), "BROT509");
    assert_eq!(w.snapshot(), before);
}

/// P14 loose end 2 (design §6.2, P05-TS30): a remote branch with no
/// tracking ref refuses at stage 2 with `BROT502`, and the hint names the
/// fetch that creates the ref, quoted by `cloud::display_command`, as the
/// plan's own refusal does. Nothing is written.
#[test]
fn a_remote_branch_without_its_tracking_ref_names_the_fetch_at_stage_2() {
    let w = World::new();
    let mut raw = RawLocator::new("main", "/r/x");
    raw.remote = Some("origin".to_owned());
    let mut loc = w.locator("branch", &raw);
    for v in loc.fields.values_mut() {
        *v = v.replace("refs/heads/main", "refs/heads/gone");
    }
    loc.key = loc.key.replace("refs/heads/main", "refs/heads/gone");
    let id = w.insert(&loc, Status::Active);
    let before = w.snapshot();
    let e = w.fresh(id, false).unwrap_err();
    assert_eq!(e.code.as_str(), "BROT502", "{e:?}");
    assert!(e.message.contains("no remote-tracking ref"), "{e:?}");
    let hint = e.hint.unwrap_or_default();
    assert!(
        hint.contains("git -C /r/x/.git fetch origin refs/heads/gone:refs/remotes/origin/gone"),
        "{hint}"
    );
    assert_eq!(w.snapshot(), before);
}

/// P14-T05: a branch stored before P14 under a name that is not a valid
/// git ref name no longer canonicalizes, so step 2a cannot confirm its
/// locator: `BROT502`, nothing written. The row itself is not touched.
#[test]
fn a_stored_branch_whose_name_is_no_valid_ref_refuses_at_step_2a() {
    let w = World::new();
    let mut raw = RawLocator::new("main", "/r/x");
    raw.repo = Some("/r/x".into());
    let mut loc = w.locator("branch", &raw);
    loc.key = loc.key.replace("refs/heads/main", "refs/heads/a:b");
    loc.fields
        .insert("ref".to_owned(), "refs/heads/a:b".to_owned());
    let id = w.insert(&loc, Status::Active);
    let before = w.snapshot();
    let e = w.fresh(id, false).unwrap_err();
    assert_eq!(e.code.as_str(), "BROT502", "{e:?}");
    assert!(e.message.contains("not a valid git ref name"), "{e:?}");
    assert_eq!(w.snapshot(), before);
}

/// TS04: "a missing parent directory (unmounted volume) refuses with
/// `BROT502` and writes nothing".
#[test]
fn ts04_a_missing_parent_directory_refuses_and_writes_nothing() {
    let w = World::new();
    w.cw.fs.dir("/v/x").file("/v/x/f");
    let loc = w.locator("file", &RawLocator::new("/v/x/f", "/w"));
    let id = w.insert(&loc, Status::Active);
    w.cw.fs.remove("/v/x");
    let before = w.snapshot();
    let e = w.fresh(id, false).unwrap_err();
    assert_eq!(e.code.as_str(), "BROT502");
    assert!(e.message.contains("nothing was written"), "{e:?}");
    assert_eq!(w.snapshot(), before);
    assert_eq!(w.row(id).status, Status::Active);
}

/// Step 2b, fail closed: an unknown existence refuses for every type not
/// unknown by nature.
#[test]
fn ts04_an_unknown_existence_refuses_unless_unknown_by_nature() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script.lock().unwrap().existence = Some(Existence::Unknown("no idea".to_owned()));
    let before = w.snapshot();
    assert_eq!(code(w.fresh(id, false)), "BROT502");
    assert_eq!(w.snapshot(), before);
}

/// TS04: "a stored `gone` worktree whose directory is back is corrected to
/// `active` with `needs_validation`, refused with `BROT502`, and its
/// directory is untouched".
#[test]
fn ts04_a_gone_worktree_found_present_is_corrected_and_untouched() {
    let w = World::new();
    let loc = w.locator("worktree", &RawLocator::new("/r/x-wt", "/w"));
    let id = w.insert(&loc, Status::Gone);
    assert_eq!(code(w.fresh(id, false)), "BROT502");
    let row = w.row(id);
    assert_eq!(row.status, Status::Active);
    assert!(row.needs_validation);
    assert!(w.cw.fs.mutations().is_empty());
}

/// Step 2a for a `gone` worktree whose directory is absent: the parent is
/// resolved and the final component compared as stored, so the run
/// reaches the type check. The check asks git for its worktrees; git lists
/// none here, which is a `BROT103`, not a locator-form refusal.
#[test]
fn ts04_a_gone_worktree_still_absent_passes_the_locator_form() {
    let w = World::new();
    let loc = w.locator("worktree", &RawLocator::new("/r/x-wt", "/w"));
    let id = w.insert(&loc, Status::Gone);
    w.cw.fs.remove("/r/x-wt");
    w.cw.git_run.on(&["worktree", "list"], GitOutput::ok(""));
    let r = w.fresh(id, false);
    if let Err(e) = &r {
        assert!(!matches!(e.code.as_str(), "BROT509" | "BROT502"), "{e:?}");
    }
    assert_eq!(w.row(id).status, Status::Gone);
}

/// Step 2f: a stored `orphaned` flag shows in the facts.
#[test]
fn ts04_orphaned_is_reported() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    store::write(&w.store, |tx| tx.set_orphaned(id, true, "t")).unwrap();
    assert!(w.fresh(id, false).unwrap().orphaned);
}

/// TS18: only `active`, `blocked` and `ready` become `gone`; `keep`,
/// `quarantined`, `cleaning` and `cleaned` never do.
#[test]
fn ts18_existence_precedence() {
    use super::super::doctor_core::gone_request;
    for s in [Status::Active, Status::Blocked, Status::Ready] {
        assert_eq!(gone_request(s, &Existence::Gone), Some(Status::Gone), "{s}");
    }
    for s in [
        Status::Keep,
        Status::Quarantined,
        Status::Cleaning,
        Status::Cleaned,
        Status::Gone,
    ] {
        assert_eq!(gone_request(s, &Existence::Gone), None, "{s}");
    }
    for s in [Status::Active, Status::Keep] {
        assert_eq!(gone_request(s, &Existence::Exists), None);
        assert_eq!(gone_request(s, &Existence::Unknown(String::new())), None);
    }
}

/// Step 2a's re-raw survives a round trip for every built-in type, so a
/// clean of an unchanged object never refuses with `BROT509`.
#[test]
fn reraw_round_trips_every_builtin_type() {
    let w = World::new();
    let mut custom = RawLocator::new("job-7", "/w");
    custom.subtype = Some("ci".to_owned());
    let mut remote = RawLocator::new("main", "/r/x");
    remote.remote = Some("origin".to_owned());
    let mut local = RawLocator::new("main", "/r/x");
    local.repo = Some("/r/x".into());
    w.cw.fs.dir("/w/dir");
    let cases = [
        ("file", RawLocator::new("/w/f", "/w")),
        ("directory", RawLocator::new("/w/dir", "/w")),
        ("worktree", RawLocator::new("/r/x-wt", "/w")),
        ("branch", local),
        ("branch", remote),
        ("pr", RawLocator::new(PR, "/w")),
        ("custom", custom),
        (
            "cloud",
            RawLocator::new("aws/123/us-east-1/s3-bucket/my-bucket", "/w"),
        ),
    ];
    for (key, raw) in cases {
        let loc = w.locator(key, &raw);
        let again = w.locator(key, &reraw(&loc));
        assert_eq!(again, loc, "{key}");
    }
}

/// Step 2c: an evaluation cut short (the refresh deadline) refuses with
/// `BROT502` and writes nothing; an unchecked blocker proves nothing.
#[test]
fn ts04_an_evaluation_cut_short_refuses() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.block_on_pr(id);
    w.cw.forge.pr(PR, PrState::Merged).expire_after(0);
    let before = w.snapshot();
    assert_eq!(code(w.fresh(id, false)), "BROT502");
    assert_eq!(w.snapshot(), before);
}

/// Step 2b: a `locate` error refuses with `BROT502` for every type; only
/// an `Ok(Unknown)` consults [`UNKNOWN_BY_NATURE`].
#[test]
fn ts04_a_locate_error_refuses() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script.lock().unwrap().locate_fails = true;
    let before = w.snapshot();
    assert_eq!(code(w.fresh(id, false)), "BROT502");
    assert_eq!(w.snapshot(), before);
}

/// TS18 through stage 2: "a `keep` object whose path is moved away stays
/// `keep` ..., and is still `keep` when the path returns"; a
/// `quarantined` object with its original absent stays `quarantined`.
#[test]
fn ts18_pinned_and_quarantined_objects_are_never_made_gone_by_stage_2() {
    let w = World::new();
    for status in [Status::Keep, Status::Quarantined, Status::Cleaned] {
        let loc = w.locator("scripted", &RawLocator::new(status.to_string(), "/w"));
        let id = w.insert(&loc, status);
        for e in [Existence::Gone, Existence::Exists] {
            w.script.lock().unwrap().existence = Some(e);
            let before = w.snapshot();
            assert_eq!(w.fresh(id, false).unwrap().status, status);
            assert_eq!(w.snapshot(), before, "{status}");
        }
    }
}

/// Step 2a's path fallback with a correction: an `active` worktree whose
/// directory was deleted refuses with `BROT502` and is corrected to
/// `gone`.
#[test]
fn ts04_an_active_worktree_whose_directory_is_gone_becomes_gone() {
    let w = World::new();
    let loc = w.locator("worktree", &RawLocator::new("/r/x-wt", "/w"));
    let id = w.insert(&loc, Status::Active);
    w.cw.fs.remove("/r/x-wt");
    // Git still lists it (P26 U1): stage 1 takes it once `gone`, so the
    // rerun prunes the entry, and the message says to run it.
    w.list_worktrees(&["/r/x", "/r/x-wt"]);
    let e = w.fresh(id, false).unwrap_err();
    assert_eq!(e.code.as_str(), "BROT502");
    assert!(
        e.message.ends_with("; corrected, run the clean again"),
        "{e:?}"
    );
    assert_eq!(w.row(id).status, Status::Gone);
}

/// L2 already-gone: a worktree git no longer lists has zero remaining
/// effects and enters `already_gone` in Stage 2 (writing nothing in Stage 2).
#[test]
fn u1_a_worktree_git_no_longer_lists_has_nothing_left() {
    let w = World::new();
    let loc = w.locator("worktree", &RawLocator::new("/r/x-wt", "/w"));
    let id = w.insert(&loc, Status::Active);
    w.cw.fs.remove("/r/x-wt");
    w.list_worktrees(&["/r/x"]);
    let before = w.snapshot();
    let dry = w.fresh(id, true).unwrap();
    assert!(dry.already_gone);
    assert_eq!(w.snapshot(), before);
    let real = w.fresh(id, false).unwrap();
    assert!(real.already_gone);
    assert_eq!(w.snapshot(), before);
}

/// P26 U1: when git's listing cannot be read, stage 1 cannot say the
/// worktree is beyond cleaning, so the correction keeps its rerun advice
/// (the rerun reports the listing error itself).
#[test]
fn u1_a_worktree_whose_listing_cannot_be_read_keeps_rerun_advice() {
    let w = World::new();
    let loc = w.locator("worktree", &RawLocator::new("/r/x-wt", "/w"));
    let id = w.insert(&loc, Status::Active);
    w.cw.fs.remove("/r/x-wt");
    w.cw.git_run.on(
        &["worktree", "list"],
        GitOutput {
            end: crate::ports::GitEnd::Exit(128),
            stdout: Vec::new(),
            stderr: b"fatal: not a git repository".to_vec(),
        },
    );
    let e = w.fresh(id, false).unwrap_err();
    assert!(
        e.message.ends_with("; corrected, run the clean again"),
        "{e:?}"
    );
    assert_eq!(w.row(id).status, Status::Gone);
}

/// L2 already-gone: a vanished non-blocked object of any locally-locatable
/// type enters `already_gone` in Stage 2 (zero DB writes until Stage 10).
#[test]
fn u1_a_vanished_object_of_any_type_has_nothing_left() {
    let w = World::new();
    for status in [Status::Active, Status::Blocked] {
        let loc = w.locator("scripted", &RawLocator::new(status.to_string(), "/w"));
        let id = w.insert(&loc, status);
        w.script.lock().unwrap().existence = Some(Existence::Gone);
        let before = w.snapshot();
        let fresh = w.fresh(id, false).unwrap();
        assert!(fresh.already_gone, "{status}: {fresh:?}");
        assert_eq!(w.snapshot(), before, "{status}");
    }
}

/// A `cloud` stand-in whose existence reads as gone: the built-in type
/// answers unknown, so no stale `gone` correction reaches it today.
struct GoneCloud;

impl ObjectType for GoneCloud {
    fn key(&self) -> &'static str {
        "cloud"
    }
    fn canonicalize(&self, raw: &RawLocator, _: &Ports<'_>) -> Result<Locator, BrotError> {
        Ok(Locator {
            type_key: "cloud",
            subtype: None,
            key: format!("cloud:{}", raw.input),
            fields: BTreeMap::from([("value".to_owned(), raw.input.clone())]),
        })
    }
    fn locate(&self, _: &Locator, _: &Ports<'_>) -> Result<Existence, BrotError> {
        Ok(Existence::Gone)
    }
    fn check(&self, _: &ObjectView<'_>, _: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
        Ok(TypeCheck::pass())
    }
    fn plan_clean(
        &self,
        _: &ObjectView<'_>,
        _: crate::config::DeleteMode,
        _: &crate::types::PlanPorts<'_>,
    ) -> Result<crate::clean::CleanPlan, BrotError> {
        Err(BrotError::new(
            ErrorCode::Unexpected,
            "gone-cloud test double does not implement plan_clean",
        ))
    }
}

/// P26 U1: a cloud object with a check command keeps the stage-1 way out
/// (`mark-cleaned`) on the honest text.
#[test]
fn u1_a_vanished_cloud_object_keeps_the_mark_cleaned_hint() {
    let mut w = World::new();
    w.types.register(Box::new(GoneCloud));
    let loc = w.locator("cloud", &RawLocator::new("x", "/w"));
    let id = w.insert(&loc, Status::Active);
    store::write(&w.store, |tx| {
        tx.set_commands(
            id,
            &crate::model::ObjectCommands {
                delete_command: Some(r#"["/bin/echo","delete"]"#.to_owned()),
                check_command: Some(r#"["/usr/bin/true"]"#.to_owned()),
                check_timeout_ms: None,
            },
            "2026-01-01T00:00:01Z",
        )
    })
    .unwrap();
    let hint = "if it still exists, run 'brot object mark-cleaned obj_1': it runs the check \
                command again, and an answer of exists makes it active again";
    let before = w.snapshot();
    let e = w.fresh(id, true).unwrap_err();
    assert!(
        e.message
            .ends_with("a clean would record it as gone; nothing was written"),
        "{e:?}"
    );
    assert_eq!(e.hint.as_deref(), Some(hint));
    assert_eq!(w.snapshot(), before);
    let e = w.fresh(id, false).unwrap_err();
    assert!(
        e.message
            .ends_with("recorded as gone; there is nothing left to clean"),
        "{e:?}"
    );
    assert_eq!(e.hint.as_deref(), Some(hint));
}

/// Review R2-N7: the item was away (in another process's quarantine) at
/// the first `locate`, then moved back before the write. Read again under
/// the object's lock, it exists: nothing is written and the object stays
/// `active`.
#[test]
fn ts04_a_gone_correction_is_read_again_under_the_lock() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script.lock().unwrap().then = vec![Existence::Gone];
    let before = w.snapshot();
    let e = w.fresh(id, false).unwrap_err();
    assert_eq!(e.code.as_str(), "BROT502");
    // P26 U2: something moved under the clean; look before a rerun.
    assert_eq!(
        e.message,
        "obj_1: its existence changed while it was checked; nothing was written; check what \
         is at its path, then run a dry run again"
    );
    assert_eq!(w.snapshot(), before);
    assert_eq!(w.row(id).status, Status::Active);
    assert!(
        !w.locks.held(crate::ports::LockName::Object(id)),
        "released"
    );
    // Still gone under the lock: enters `already_gone` cleanly.
    w.script.lock().unwrap().existence = Some(Existence::Gone);
    let fresh = w.fresh(id, false).unwrap();
    assert!(fresh.already_gone);
    assert!(!w.locks.held(crate::ports::LockName::Object(id)));
}

/// Review R2-N7: with the lock held by another process, stage 2 refuses
/// with `BROT508` and writes nothing; a dry run asks the same without
/// taking the lock.
#[test]
fn ts04_a_gone_correction_waits_for_a_held_lock() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script.lock().unwrap().existence = Some(Existence::Gone);
    w.locks.held_elsewhere(crate::ports::LockName::Object(id));
    let before = w.snapshot();
    assert_eq!(code(w.fresh(id, false)), "BROT508");
    assert_eq!(code(w.fresh(id, true)), "BROT508");
    assert_eq!(w.snapshot(), before);
    w.locks
        .released_elsewhere(crate::ports::LockName::Object(id));
    let fresh = w.fresh(id, true).unwrap();
    assert!(fresh.already_gone);
    assert!(!w.locks.held(crate::ports::LockName::Object(id)));
}

/// Review "Tests" item 7: step 2g's re-read on a stale listed worktree. The
/// row the pipeline read is stale (another writer pinned the object meanwhile):
/// the correction refuses and writes nothing.
#[test]
fn ts04_the_correction_rereads_the_row_before_writing() {
    let w = World::new();
    let loc = w.locator("worktree", &RawLocator::new("/r/x-wt", "/w"));
    let id = w.insert(&loc, Status::Active);
    w.cw.fs.remove("/r/x-wt");
    w.list_worktrees(&["/r/x", "/r/x-wt"]);
    let stale_row = w.row(id);
    store::write(&w.store, |tx| {
        Services::refresh(tx, id, Some((Status::Keep, "pinned")), None, true, "t").map(drop)
    })
    .unwrap();
    let before = w.snapshot();
    let deps = FreshDeps {
        caller: &w.caller,
        eval: w.cw.eval_ports(),
        check: w.cw.check_ports(),
        liveness: &w.live,
        config: &w.config,
        locks: &w.locks,
        worktree_listed: None,
    };
    let e = w.svc().fresh_status(&stale_row, &deps, false).unwrap_err();
    assert!(e.message.contains("changed while it was checked"), "{e:?}");
    assert_eq!(w.snapshot(), before);
    assert_eq!(w.row(id).status, Status::Keep);
}

/// Review "Tests" item 5 for stage 2: the object's lock is held over the
/// write of the `gone` correction on a stale listed worktree, and released
/// before stage 2 returns.
#[test]
fn ts04_the_gone_correction_is_written_under_the_lock() {
    use crate::service::recover::tests::{CountingLocks, LockChecked};
    let w = World::new();
    let loc = w.locator("worktree", &RawLocator::new("/r/x-wt", "/w"));
    let id = w.insert(&loc, Status::Active);
    w.cw.fs.remove("/r/x-wt");
    w.list_worktrees(&["/r/x", "/r/x-wt"]);
    let locks = CountingLocks::default();
    let checked = LockChecked {
        inner: &w.store,
        locks: &locks,
        unlocked_gone: Mutex::new(Vec::new()),
    };
    let svc = Services {
        store: &checked,
        ..w.svc()
    };
    let deps = FreshDeps {
        caller: &w.caller,
        eval: w.cw.eval_ports(),
        check: w.cw.check_ports(),
        liveness: &w.live,
        config: &w.config,
        locks: &locks,
        worktree_listed: None,
    };
    let e = svc.fresh_status(&w.row(id), &deps, false).unwrap_err();
    assert_eq!(e.code.as_str(), "BROT502");
    assert_eq!(w.row(id).status, Status::Gone);
    assert!(
        checked.unlocked_gone.lock().unwrap().is_empty(),
        "gone written without the lock"
    );
    assert!(!locks.holds(id), "released before stage 2 returns");
}

/// Migrated pending unverified close (`Absent / Unverified / None`) verified
/// absent during stage 2 enters `already_gone` with `needs_validation = false`
/// (Stage 10 then confirms via `confirm_pending_close_tx` atomically under lock).
#[test]
fn v16_fresh_confirms_pending_unverified_close_instead_of_gone() {
    use crate::model::{
        CloseMetadata, CloseVerification, Intent, LedgerState, ObjectPlanes, ObservedConfidence,
        ObservedState, StatusUpdate,
    };

    let w = World::new();
    let id = w.scripted(Status::Active);
    store::write(&w.store, |tx| {
        tx.set_status(
            id,
            &StatusUpdate {
                status: Status::Active,
                reason: "auto-closed by hook (X201)".to_owned(),
                needs_validation: true,
                checked_at: "2026-01-01T00:00:00Z".to_owned(),
                now: "2026-01-01T00:00:00Z".to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Absent,
                    observed_confidence: Some(ObservedConfidence::Unverified),
                    observed_fingerprint: None,
                    observed_reason: Some("auto-closed by hook (X201)".to_owned()),
                    observed_at: Some("2026-01-01T00:00:00Z".to_owned()),
                    ledger_state: LedgerState::None,
                },
            },
        )?;
        tx.set_close_metadata(
            id,
            &CloseMetadata {
                verified: Some(CloseVerification::Unverified),
                rule: Some("X201".to_owned()),
                prior_status: Some(Status::Active),
                bypass: false,
            },
        )
    })
    .unwrap();
    w.script.lock().unwrap().existence = Some(Existence::Gone);

    let before = w.snapshot();
    let dry = w.fresh(id, true).unwrap();
    assert!(dry.already_gone);
    assert!(!dry.needs_validation);
    assert_eq!(w.snapshot(), before);

    let real = w.fresh(id, false).unwrap();
    assert!(real.already_gone);
    assert!(!real.needs_validation);
    assert_eq!(
        w.snapshot(),
        before,
        "Stage 10 confirms pending close atomically"
    );
}
