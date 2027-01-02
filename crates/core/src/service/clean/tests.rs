//! The pipeline against the fakes (lane D): P05-TS04 (stages 1 and 3),
//! TS07, TS08, TS09 (claim race and claim group), TS13 (step 10b), TS14
//! (release path, signals, failed markers and missing rows), TS15, TS20,
//! TS22, TS30.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use super::*;
use crate::clean::{
    AreaKind, Checkpoint, CleanOutcome, CleanPlan, Effect, End, ExecFailure, PhaseMarker,
    PlannedCapture, Refusal, Root, TypeCheck,
};
use crate::dbio::Snapshot;
use crate::error::ErrorCode;
use crate::fakes::FakeLiveness;
use crate::model::{Action, NewObject, ObjectRow, QuarantineState, Source, Status};
use crate::ports::{LockMode, LockName, Ports};
use crate::service::{BlockerSpec, HostFacts, Services};
use crate::store::{self, InMemoryStore};
use crate::types::contract::ContractWorld;
use crate::types::{
    CheckPorts, ExecCx, Existence, Locator, ObjectType, ObjectView, PlanPorts, RawLocator,
    TypeRegistry, builtin_registry,
};

/// What `execute` does in a test.
#[derive(Clone)]
enum Exec {
    /// The shared interpreter.
    Default,
    /// Fail before the point of no return; `true` keeps the claim.
    Fail(BrotError, bool),
    /// Ask the host for a marker, then run the interpreter; a refused
    /// marker fails as the effect table says (release).
    Mark(PhaseMarker),
    /// End past the point of no return as this.
    End(End),
}

/// What the scripted type answers.
struct Script {
    /// Each `check` call takes the next entry; the last one repeats.
    checks: VecDeque<Vec<RefusalKey>>,
    plan: CleanPlan,
    /// `plan_clean` fails with this (stage 5).
    plan_err: Option<BrotError>,
    exec: Exec,
    executed: usize,
}

impl Default for Script {
    fn default() -> Self {
        Self {
            checks: VecDeque::from([vec![]]),
            plan: CleanPlan::only(Effect::MarkOnly),
            plan_err: None,
            exec: Exec::Default,
            executed: 0,
        }
    }
}

/// A type whose check, plan and execute the test scripts.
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
        Ok(Existence::Exists)
    }
    fn check(&self, _: &ObjectView<'_>, _: &CheckPorts<'_>) -> Result<TypeCheck, BrotError> {
        let mut s = self.0.lock().unwrap();
        let keys = if s.checks.len() > 1 {
            s.checks.pop_front().unwrap_or_default()
        } else {
            s.checks.front().cloned().unwrap_or_default()
        };
        Ok(TypeCheck {
            refusals: keys
                .into_iter()
                .map(|k| Refusal::new(k, "scripted"))
                .collect(),
            ..TypeCheck::default()
        })
    }
    fn plan_clean(
        &self,
        _: &ObjectView<'_>,
        _: DeleteMode,
        _: &PlanPorts<'_>,
    ) -> Result<CleanPlan, BrotError> {
        let s = self.0.lock().unwrap();
        match &s.plan_err {
            Some(e) => Err(e.clone()),
            None => Ok(s.plan.clone()),
        }
    }
    fn execute(
        &self,
        plan: &crate::clean::ApprovedPlan,
        cx: &ExecCx<'_>,
    ) -> Result<CleanOutcome, ExecFailure> {
        let exec = {
            let mut s = self.0.lock().unwrap();
            s.executed += 1;
            s.exec.clone()
        };
        match exec {
            Exec::Default => crate::clean::effects::run(plan, cx),
            Exec::Fail(error, keep_claim) => Err(ExecFailure { error, keep_claim }),
            Exec::Mark(m) => {
                cx.host.mark(m).map_err(ExecFailure::release)?;
                crate::clean::effects::run(plan, cx)
            }
            Exec::End(end) => {
                if end != End::Cleaned {
                    // A capture is verified before it can end held.
                    cx.host
                        .mark(PhaseMarker::Verified)
                        .map_err(ExecFailure::release)?;
                }
                Ok(CleanOutcome {
                    end: Some(end),
                    exit: None,
                    detail: serde_json::json!({ "effects": [] }),
                })
            }
        }
    }
}

type PromptHook = Box<dyn Fn(&InMemoryStore) + Send>;

/// The store, with one commit that fails once armed: a busy database or an
/// I/O error at that moment (P05-TS14 "a commit that fails").
struct Failing {
    inner: Arc<InMemoryStore>,
    armed: Arc<std::sync::atomic::AtomicBool>,
}

impl crate::store::Store for Failing {
    fn read(
        &self,
        f: &mut dyn FnMut(&dyn crate::store::StoreRead) -> crate::store::StoreResult<()>,
    ) -> crate::store::StoreResult<()> {
        self.inner.read(f)
    }

    fn write(
        &self,
        f: &mut dyn FnMut(&mut dyn crate::store::StoreTx) -> crate::store::StoreResult<()>,
    ) -> crate::store::StoreResult<()> {
        if self.armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(BrotError::new(
                ErrorCode::Io,
                "database is locked (injected)",
            ));
        }
        self.inner.write(f)
    }
}

struct World {
    cw: ContractWorld,
    store: Arc<InMemoryStore>,
    failing: Failing,
    types: TypeRegistry,
    host: HostFacts,
    live: FakeLiveness,
    config: Config,
    script: Arc<Mutex<Script>>,
    caller: Caller,
    /// What the stage-9 prompt answers; `None`: it must not be shown.
    answer: Mutex<Option<bool>>,
    prompts: Mutex<Vec<String>>,
    /// Run inside the prompt: after stage 7, before step 10a.
    on_prompt: Mutex<Option<PromptHook>>,
    /// How far the clock moves while the prompt is up.
    prompt_takes: Mutex<Option<jiff::SignedDuration>>,
}

/// The flags of one run.
#[derive(Clone)]
struct Flags {
    overrides: Vec<RefusalKey>,
    dry_run: bool,
    yes: bool,
    no_input: bool,
    tty: bool,
    reason: Option<&'static str>,
}

impl Default for Flags {
    fn default() -> Self {
        Self {
            overrides: Vec::new(),
            dry_run: false,
            yes: false,
            no_input: false,
            tty: false,
            reason: Some("finished"),
        }
    }
}

fn dry() -> Flags {
    Flags {
        dry_run: true,
        ..Flags::default()
    }
}

fn cleared(keys: &[RefusalKey]) -> Flags {
    Flags {
        overrides: keys.to_vec(),
        ..Flags::default()
    }
}

impl World {
    fn new() -> Self {
        let script = Arc::new(Mutex::new(Script::default()));
        let mut types = builtin_registry();
        types.register(Box::new(Scripted(Arc::clone(&script))));
        let cw = ContractWorld::default();
        cw.fs.file("/db/brot.db").dir("/w/tree").file("/w/tree/a");
        let store = Arc::new(InMemoryStore::new());
        Self {
            cw,
            failing: Failing {
                inner: Arc::clone(&store),
                armed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            },
            store,
            types,
            host: HostFacts {
                hostname: "h".to_owned(),
                os_user: "u".to_owned(),
                brot_version: "0.5.0".to_owned(),
            },
            live: FakeLiveness::new(),
            config: Config::default(),
            script,
            caller: Caller {
                session: None,
                source: Source::Agent,
            },
            answer: Mutex::new(None),
            prompts: Mutex::new(Vec::new()),
            on_prompt: Mutex::new(None),
            prompt_takes: Mutex::new(None),
        }
    }

    fn svc(&self) -> Services<'_> {
        Services {
            store: &self.failing,
            types: &self.types,
            ports: self.cw.ports(),
            clock: &self.cw.clock,
            host: &self.host,
        }
    }

    fn script(&self) -> std::sync::MutexGuard<'_, Script> {
        self.script.lock().unwrap()
    }

    fn insert(
        &self,
        type_key: &str,
        key: &str,
        fields: &[(&str, &str)],
        status: Status,
    ) -> ObjectId {
        let json: serde_json::Map<String, Value> = fields
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Value::String((*v).to_owned())))
            .collect();
        store::write(&*self.store, |tx| {
            tx.insert_object(&NewObject {
                type_key: type_key.to_owned(),
                subtype: None,
                locator_key: format!("{type_key}:{key}"),
                locator_json: Value::Object(json.clone()).to_string(),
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

    fn scripted(&self, status: Status) -> ObjectId {
        self.insert("scripted", "s1", &[("value", "s1")], status)
    }

    /// A plan with the root `/w/tree` and `effect`; with a capture into the
    /// central area when `capture`.
    fn plan_with_root(&self, effect: Effect, capture: bool) {
        let root = PathBuf::from("/w/tree");
        let mut plan = CleanPlan::only(effect);
        plan.roots = vec![Root {
            path: root.clone(),
            must_be_absent: false,
        }];
        if capture {
            plan.captures = vec![PlannedCapture {
                root,
                area: AreaKind::Central,
                area_dir: PathBuf::from("/db/quarantine"),
                machine_id: ContractWorld::MACHINE_ID.to_owned(),
            }];
            plan.mode = Some(DeleteMode::Quarantine);
        }
        self.script().plan = plan;
    }

    fn clean(&self, ids: &[ObjectId], f: &Flags) -> Result<CleanReport, BrotError> {
        self.clean_with_expect_plan(ids, f, None)
    }

    fn clean_with_expect_plan(
        &self,
        ids: &[ObjectId],
        f: &Flags,
        expect_plan: Option<&str>,
    ) -> Result<CleanReport, BrotError> {
        let ports = self.cw.clean_ports();
        let confirm = |text: &str| -> Result<bool, BrotError> {
            self.prompts.lock().unwrap().push(text.to_owned());
            if let Some(hook) = self.on_prompt.lock().unwrap().as_ref() {
                hook(&self.store);
            }
            if let Some(by) = *self.prompt_takes.lock().unwrap() {
                self.cw.clock.advance(by);
            }
            Ok(self
                .answer
                .lock()
                .unwrap()
                .expect("the prompt must not be shown"))
        };
        self.svc().object_clean(
            &self.caller,
            &CleanRequest {
                ids,
                mode: None,
                dry_run: f.dry_run,
                force: false,
                force_agent: !f.overrides.is_empty(),
                overrides: &f.overrides,
                reason: f.reason,
                yes: f.yes,
                expect_plan,
                fail_fast: false,
                no_input: f.no_input,
                stdin_tty: f.tty,
                config: &self.config,
                confirm: &confirm,
                forge: &self.cw.forge,
                liveness: &self.live,
                caller_cwd: None,
                from_sweep: false,
                sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                human_tty_session_target: false,
            },
            &ports,
        )
    }

    fn clean_one(&self, id: ObjectId, f: &Flags) -> Result<CleanResult, BrotError> {
        self.clean(&[id], f).map(|mut r| r.objects.remove(0))
    }

    fn row(&self, id: ObjectId) -> ObjectRow {
        store::read(&*self.store, |r| crate::service::require_object(r, id)).unwrap()
    }

    fn snapshot(&self) -> Snapshot {
        store::read(&*self.store, |r| r.snapshot()).unwrap()
    }

    fn actions(&self, id: ObjectId, kind: Action) -> Vec<Value> {
        store::read(&*self.store, |r| r.actions(Some(id)))
            .unwrap()
            .into_iter()
            .filter(|a| a.action == kind)
            .map(|a| serde_json::from_str(&a.detail).unwrap())
            .collect()
    }

    fn claims(&self) -> usize {
        store::read(&*self.store, |r| r.claims(None)).unwrap().len()
    }

    /// Run `f` with the store when the run reaches `point`.
    fn at(&self, point: Checkpoint, f: impl Fn(&InMemoryStore) + Send + Sync + 'static) {
        let s = Arc::clone(&self.store);
        self.cw.checkpoints.at(point, move || f(&s));
    }

    /// Fail the next commit once the run reaches `point`, and keep the
    /// snapshot taken there.
    fn fail_commit_at(&self, point: Checkpoint) -> Arc<Mutex<Option<Snapshot>>> {
        let armed = Arc::clone(&self.failing.armed);
        let snap = Arc::new(Mutex::new(None));
        let s2 = Arc::clone(&snap);
        self.at(point, move |s| {
            *s2.lock().unwrap() = Some(store::read(s, |r| r.snapshot()).unwrap());
            armed.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        snap
    }

    fn on_prompt(&self, f: impl Fn(&InMemoryStore) + Send + 'static) {
        *self.answer.lock().unwrap() = Some(true);
        *self.on_prompt.lock().unwrap() = Some(Box::new(f));
    }
}

fn code<T: std::fmt::Debug>(r: Result<T, BrotError>) -> &'static str {
    r.expect_err("refused").code.as_str()
}

fn tty() -> Flags {
    Flags {
        tty: true,
        ..Flags::default()
    }
}

/// The milestone path at fake level: cleaned, one `clean` action, no claim
/// left, the lock released, one deferral held only during stage 10.
#[test]
fn t03_a_passing_plan_is_cleaned_and_the_lock_released() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    let sig = w.cw.signals.clone();
    let during = Arc::new(Mutex::new(0));
    let d2 = Arc::clone(&during);
    w.cw.checkpoints.at(Checkpoint::AfterClaim, move || {
        *d2.lock().unwrap() = sig.deferrals();
    });
    let r = w.clean_one(id, &Flags::default()).unwrap();
    assert_eq!(r.outcome, "cleaned");
    assert!(r.error.is_none());
    assert_eq!(*during.lock().unwrap(), 1, "one deferral from 10a to 10e");
    assert_eq!(w.cw.signals.deferrals(), 0);
    assert_eq!(w.row(id).status, Status::Cleaned);
    assert_eq!(w.claims(), 0);
    let c = w.actions(id, Action::Clean);
    assert_eq!(c.len(), 1);
    assert_eq!(c[0]["effects"][0]["effect"], "MarkOnly");
    assert!(w.actions(id, Action::Override).is_empty());
    assert!(!w.cw.locks.held(LockName::Object(id)));
    assert_eq!(
        w.cw.locks.log(),
        [(LockName::Object(id), LockMode::Exclusive, true)]
    );
}

/// P05-TS04, stage 1: `quarantined`, `cleaned`, `gone` and `keep` refuse
/// with `BROT503`, `cleaning` with `BROT508`, an unknown ID with
/// `BROT301`; stage 3: an open blocker and `needs_validation` refuse with
/// `BROT503`. None of them writes anything or takes a lock.
#[test]
fn ts04_stages_1_and_3_refuse_and_write_nothing() {
    for (status, want) in [
        (Status::Quarantined, "BROT503"),
        (Status::Cleaned, "BROT503"),
        (Status::Keep, "BROT503"),
        (Status::Cleaning, "BROT508"),
    ] {
        let w = World::new();
        let id = w.scripted(status);
        let before = w.snapshot();
        assert_eq!(code(w.clean_one(id, &Flags::default())), want, "{status}");
        assert_eq!(w.snapshot(), before, "{status}");
        assert!(w.cw.locks.log().is_empty());
    }
    // `Status::Gone` with `LedgerState::Abandoned` (--assume-lost) refuses BROT503 at Stage 1.
    let w = World::new();
    let abandoned = w.scripted(Status::Gone);
    store::write(&*w.store, |tx| {
        let o = crate::service::require_object(tx, abandoned)?;
        let mut planes = o.planes;
        planes.ledger_state = crate::model::LedgerState::Abandoned;
        planes.observed_state = crate::model::ObservedState::Unknown;
        planes.observed_confidence = None;
        tx.set_status(
            abandoned,
            &crate::model::StatusUpdate {
                status: Status::Gone,
                reason: "assumed lost".to_owned(),
                needs_validation: false,
                checked_at: o.status_checked_at,
                now: "2026-01-01T00:00:01Z".to_owned(),
                planes,
            },
        )
    })
    .unwrap();
    let before = w.snapshot();
    assert_eq!(code(w.clean_one(abandoned, &Flags::default())), "BROT503");
    assert_eq!(w.snapshot(), before);
    assert!(w.cw.locks.log().is_empty());
    let w = World::new();
    assert_eq!(code(w.clean(&[ObjectId(77)], &Flags::default())), "BROT301");

    let w = World::new();
    let id = w.scripted(Status::Active);
    w.svc()
        .blocker_add(
            &w.caller,
            id,
            &BlockerSpec::Agent {
                text: "wait".to_owned(),
                reference: None,
            },
            Path::new("/w"),
        )
        .unwrap();
    let before = w.snapshot();
    assert_eq!(code(w.clean_one(id, &Flags::default())), "BROT503");
    assert_eq!(w.snapshot(), before);

    let w = World::new();
    let id = w.scripted(Status::Active);
    store::write(&*w.store, |tx| {
        let o = crate::service::require_object(tx, id)?;
        tx.set_status(
            id,
            &crate::model::StatusUpdate {
                status: o.status,
                reason: o.status_reason,
                needs_validation: true,
                checked_at: o.status_checked_at,
                now: "2026-01-01T00:00:01Z".to_owned(),
                planes: o.planes,
            },
        )
    })
    .unwrap();
    let before = w.snapshot();
    let e = w.clean_one(id, &Flags::default()).unwrap_err();
    assert_eq!(e.code.as_str(), "BROT503");
    assert!(e.message.contains("validation"), "{}", e.message);
    assert_eq!(w.snapshot(), before);
}

/// P26 F2: an object with an open blocker that also needs validation is
/// refused once, naming both gates.
#[test]
fn stage3_names_blocker_and_validation_together() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.svc()
        .blocker_add(
            &w.caller,
            id,
            &BlockerSpec::Agent {
                text: "wait".to_owned(),
                reference: None,
            },
            Path::new("/w"),
        )
        .unwrap();
    store::write(&*w.store, |tx| {
        let o = crate::service::require_object(tx, id)?;
        tx.set_status(
            id,
            &crate::model::StatusUpdate {
                status: o.status,
                reason: o.status_reason,
                needs_validation: true,
                checked_at: o.status_checked_at,
                now: "2026-01-01T00:00:01Z".to_owned(),
                planes: o.planes,
            },
        )
    })
    .unwrap();
    // Real run returns single BROT503 naming both blocker and validation.
    let e = w.clean_one(id, &Flags::default()).unwrap_err();
    assert_eq!(e.code.as_str(), "BROT503");
    assert_eq!(
        e.message,
        "obj_1 has an unresolved blocker; resolve it or wait for it; it also needs validation: run 'brot object validate obj_1'"
    );
    // Unified `--dry-run` returns Ok(CleanResult) exposing BOTH pre-gate refusals structurally!
    let dry_res = w.clean_one(id, &dry()).unwrap();
    assert_eq!(dry_res.outcome, "refused");
    assert_eq!(dry_res.code, Some("BROT503"));
    assert_eq!(dry_res.pre_gate_refusals.len(), 2);
    assert!(
        dry_res
            .pre_gate_refusals
            .iter()
            .any(|r| r.message.contains("unresolved blocker"))
    );
    assert!(
        dry_res
            .pre_gate_refusals
            .iter()
            .any(|r| r.message.contains("needs validation"))
    );
}

/// P05-TS04 and P05-TS22, stage 4: a never-overridable key stops at once
/// with `BROT504`, listing every key, and writes nothing.
#[test]
fn ts04_a_never_overridable_key_stops_at_stage_4() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script().checks = VecDeque::from([vec![RefusalKey::Locked, RefusalKey::DirtyTree]]);
    let before = w.snapshot();
    let e = w
        .clean_one(id, &cleared(&[RefusalKey::DirtyTree]))
        .unwrap_err();
    assert_eq!(e.code.as_str(), "BROT504");
    assert!(e.message.contains("BROT504:locked") && e.message.contains("BROT504:dirty-tree"));
    assert_eq!(w.snapshot(), before);
    assert_eq!(w.script().executed, 0);
}

/// P05-TS07: an uncleared collected refusal stops at stage 7 with its code;
/// the dry run reports every refusal with its key, whether it is cleared,
/// and the given keys that matched nothing.
#[test]
fn ts07_the_gate_and_the_dry_run_report() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script().checks = VecDeque::from([vec![RefusalKey::DirtyTree, RefusalKey::UnpushedCommits]]);
    let before = w.snapshot();
    assert_eq!(
        code(w.clean_one(id, &cleared(&[RefusalKey::UnpushedCommits]))),
        "BROT504"
    );
    let f = Flags {
        dry_run: true,
        ..cleared(&[RefusalKey::UnpushedCommits, RefusalKey::Unmerged])
    };
    let r = w.clean_one(id, &f).unwrap();
    assert_eq!(r.outcome, "planned");
    assert_eq!(r.code, Some("BROT504"));
    let plan = r.plan.unwrap();
    let state: Vec<(RefusalKey, bool)> = plan.refusals.iter().map(|v| (v.key, v.cleared)).collect();
    assert_eq!(
        state,
        [
            (RefusalKey::DirtyTree, false),
            (RefusalKey::UnpushedCommits, true)
        ]
    );
    assert_eq!(plan.unused_overrides, [RefusalKey::Unmerged]);
    assert_eq!(w.snapshot(), before);
    assert!(w.cw.locks.log().is_empty());
}

/// P05-TS09: a blocker added after stage 3 (here, while the prompt is up)
/// makes step 10a refuse with `BROT508`; nothing is claimed.
#[test]
fn ts09_a_blocker_added_after_stage_3_refuses_the_claim() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.on_prompt(move |s| {
        store::write(s, |tx| {
            tx.insert_blocker(
                id,
                &crate::model::NewBlocker {
                    kind: crate::model::BlockerKind::Agent,
                    condition: None,
                    reference: None,
                    text: Some("late".to_owned()),
                },
                None,
                "2026-01-01T00:00:02Z",
            )
            .map(drop)
        })
        .unwrap();
    });
    assert_eq!(code(w.clean_one(id, &tty())), "BROT508");
    assert_eq!(w.row(id).status, Status::Active);
    assert_eq!(w.claims(), 0);
    assert!(w.actions(id, Action::Clean).is_empty());
}

/// P05-TS09: an object registered under the roots between step 6e and
/// step 10a makes the claim refuse with `BROT508` (set comparison).
#[test]
fn ts09_a_registration_under_the_roots_after_6e_refuses_the_claim() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.plan_with_root(Effect::MarkOnly, false);
    w.on_prompt(|s| {
        store::write(s, |tx| {
            tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/w/tree/a".to_owned(),
                locator_json: r#"{"path":"/w/tree/a"}"#.to_owned(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "late".to_owned(),
                now: "2026-01-01T00:00:02Z".to_owned(),
                planes: crate::model::ObjectPlanes::ephemeral_unknown(),
            })
            .map(drop)
        })
        .unwrap();
    });
    assert_eq!(code(w.clean_one(id, &tty())), "BROT508");
    assert_eq!(w.row(id).status, Status::Active);
    assert_eq!(w.claims(), 0);
}

/// P05-TS09: a same-path object of another type joins the claim group: it
/// is `cleaning` while the claim stands, `cleaned` with `cleaned with
/// obj_<id>` after step 10d, and back to its own prior status after a
/// release.
#[test]
fn ts09_the_claim_group_is_cleaning_together_and_ends_together() {
    for fail in [false, true] {
        let w = World::new();
        let id = w.scripted(Status::Active);
        let member = w.insert(
            "directory",
            "/w/tree",
            &[("path", "/w/tree")],
            Status::Active,
        );
        w.plan_with_root(Effect::MarkOnly, false);
        if fail {
            w.script().exec = Exec::Fail(BrotError::new(ErrorCode::ExternalTool, "boom"), false);
        }
        let seen = Arc::new(Mutex::new(None));
        let s2 = Arc::clone(&seen);
        w.at(Checkpoint::AfterClaim, move |s| {
            let o = store::read(s, |r| crate::service::require_object(r, member)).unwrap();
            *s2.lock().unwrap() = Some(o.status);
        });
        let r = w.clean_one(id, &Flags::default());
        assert_eq!(*seen.lock().unwrap(), Some(Status::Cleaning), "fail={fail}");
        let m = w.row(member);
        if fail {
            assert_eq!(code(r), "BROT103");
            assert_eq!(m.status, Status::Active, "its own prior status");
            assert_eq!(w.row(id).status, Status::Active);
        } else {
            r.unwrap();
            assert_eq!(m.status, Status::Cleaned);
            assert_eq!(m.status_reason, format!("cleaned with {id}"));
        }
        assert_eq!(w.claims(), 0);
    }
}

/// P05-TS14: each effect failure before its point of no return releases:
/// the prior status, no claim rows, the `pending` row `abandoned`, a
/// `clean` action with `outcome` `released` and the code; a second clean is
/// not `BROT508`.
#[test]
fn ts14_an_effect_failure_releases() {
    for c in [
        ErrorCode::Io,
        ErrorCode::Transport,
        ErrorCode::ExternalTool,
        ErrorCode::GhUnauthenticated,
    ] {
        let w = World::new();
        let id = w.scripted(Status::Active);
        w.plan_with_root(Effect::MarkOnly, true);
        w.script().exec = Exec::Fail(BrotError::new(c, "the effect failed"), false);
        assert_eq!(code(w.clean_one(id, &Flags::default())), c.as_str());
        assert_eq!(w.row(id).status, Status::Active, "{c:?}");
        assert_eq!(w.claims(), 0);
        let rows = store::read(&*w.store, |r| r.quarantine_items(&[])).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].state, QuarantineState::Abandoned);
        let released = w.actions(id, Action::Clean);
        assert_eq!(released.len(), 1);
        assert_eq!(released[0]["outcome"], "released");
        assert_eq!(released[0]["code"], c.as_str());
        w.script().exec = Exec::End(End::Cleaned);
        w.script().plan = CleanPlan::only(Effect::MarkOnly);
        w.clean_one(id, &Flags::default()).unwrap();
        assert_eq!(w.row(id).status, Status::Cleaned);
    }
}

/// P05-TS14: a failure that keeps the claim (a move back that failed)
/// leaves the claim, `cleaning` and the `pending` row for `doctor --fix`;
/// no release is written, and the lock is let go.
#[test]
fn ts14_a_failure_that_keeps_the_claim_writes_no_release() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.plan_with_root(Effect::MarkOnly, true);
    w.script().exec = Exec::Fail(BrotError::new(ErrorCode::TargetChanged, "stuck"), true);
    assert_eq!(code(w.clean_one(id, &Flags::default())), "BROT509");
    assert_eq!(w.row(id).status, Status::Cleaning);
    assert_eq!(w.claims(), 1);
    assert!(w.actions(id, Action::Clean).is_empty());
    assert!(!w.cw.locks.held(LockName::Object(id)));
}

/// P05-TS14: a marker is committed in its own transaction before its step;
/// a marker that cannot be committed leaves its step unrun and releases.
#[test]
fn ts14_markers_commit_or_their_step_does_not_run() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script().exec = Exec::Mark(PhaseMarker::EffectStarted);
    let marked = Arc::new(Mutex::new(None));
    let m2 = Arc::clone(&marked);
    w.at(Checkpoint::BeforeFinish, move |s| {
        let c = store::read(s, |r| r.claim(id)).unwrap();
        *m2.lock().unwrap() = c.and_then(|c| c.effect_started_at);
    });
    w.clean_one(id, &Flags::default()).unwrap();
    assert!(
        marked.lock().unwrap().is_some(),
        "effect_started_at committed"
    );

    // `verified_at` without a `pending` row cannot be committed.
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script().exec = Exec::Mark(PhaseMarker::Verified);
    assert_eq!(code(w.clean_one(id, &Flags::default())), "BROT508");
    assert_eq!(w.row(id).status, Status::Active);
    assert_eq!(w.actions(id, Action::Clean)[0]["outcome"], "released");
}

/// P05-TS14: step 10d refuses with `BROT508` when the claim row, the
/// `pending` row, or both are missing, and changes nothing more.
#[test]
fn ts14_step_10d_refuses_when_its_rows_are_missing() {
    for (drop_claim, drop_pending) in [(true, false), (false, true), (true, true)] {
        let w = World::new();
        let id = w.scripted(Status::Active);
        w.plan_with_root(Effect::MarkOnly, true);
        w.script().exec = Exec::End(End::Quarantined);
        let snap = Arc::new(Mutex::new(None));
        let s2 = Arc::clone(&snap);
        w.at(Checkpoint::BeforeFinish, move |s| {
            store::write(s, |tx| {
                if drop_pending {
                    let row = tx.live_quarantine_item(id)?.expect("pending");
                    tx.set_quarantine_state(
                        row.id,
                        QuarantineState::Abandoned,
                        "2026-01-02T00:00:00Z",
                    )?;
                }
                if drop_claim {
                    tx.delete_claims(id)?;
                }
                Ok(())
            })
            .unwrap();
            *s2.lock().unwrap() = Some(store::read(s, |r| r.snapshot()).unwrap());
        });
        assert_eq!(code(w.clean_one(id, &Flags::default())), "BROT508");
        assert_eq!(w.row(id).status, Status::Cleaning, "left to doctor --fix");
        assert!(w.actions(id, Action::Clean).is_empty());
        assert_eq!(Some(w.snapshot()), snap.lock().unwrap().clone());
    }
}

/// P05-TS14: a signal before the claim claims nothing; after the claim and
/// before the point of no return it releases with `BROT901`, `BROT902` or
/// (P06) `BROT903`;
/// after the point of no return step 10d commits and the result still
/// carries the signal.
#[test]
fn ts14_signals_before_and_after_the_point_of_no_return() {
    for signal in [
        ErrorCode::Interrupted,
        ErrorCode::Terminated,
        ErrorCode::HangUp,
    ] {
        for (point, claimed) in [
            (Checkpoint::AfterLock, false),
            (Checkpoint::AfterClaim, true),
        ] {
            let w = World::new();
            let id = w.scripted(Status::Active);
            let sig = w.cw.signals.clone();
            w.cw.checkpoints.at(point, move || {
                sig.raise(signal);
            });
            let before = w.snapshot();
            assert_eq!(code(w.clean_one(id, &Flags::default())), signal.as_str());
            assert_eq!(w.row(id).status, Status::Active);
            assert_eq!(w.claims(), 0);
            if claimed {
                assert_eq!(w.actions(id, Action::Clean)[0]["code"], signal.as_str());
            } else {
                assert_eq!(w.snapshot(), before, "{point}");
            }
            assert!(!w.cw.locks.held(LockName::Object(id)));
        }
        let w = World::new();
        let id = w.scripted(Status::Active);
        let sig = w.cw.signals.clone();
        w.cw.checkpoints.at(Checkpoint::BeforeFinish, move || {
            sig.raise(signal);
        });
        let r = w.clean_one(id, &Flags::default()).unwrap();
        assert_eq!(r.outcome, "cleaned");
        assert_eq!(r.code, Some(signal.as_str()));
        assert_eq!(w.row(id).status, Status::Cleaned);
    }
}

/// P05-TS13 (step 10b): a refusal key the check raises now and stage 7 did
/// not clear, or any difference in the walk, refuses with `BROT509` and
/// releases; a key that was cleared passes.
#[test]
fn ts13_step_10b_refuses_a_new_key_or_a_changed_tree() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script().checks = VecDeque::from([vec![], vec![RefusalKey::UnpushedCommits]]);
    assert_eq!(code(w.clean_one(id, &Flags::default())), "BROT509");
    assert_eq!(w.row(id).status, Status::Active);
    assert_eq!(w.actions(id, Action::Clean)[0]["outcome"], "released");

    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script().checks = VecDeque::from([vec![RefusalKey::NoCheck]]);
    w.clean_one(id, &cleared(&[RefusalKey::NoCheck])).unwrap();
    assert_eq!(w.row(id).status, Status::Cleaned);
    let o = w.actions(id, Action::Override);
    assert_eq!(o.len(), 1);
    assert_eq!(o[0]["cleared"], serde_json::json!(["BROT504:no-check"]));
    assert_eq!(o[0]["trust"], "agent");
    assert_eq!(o[0]["reason"], "finished");

    let w = World::new();
    let id = w.scripted(Status::Active);
    w.plan_with_root(Effect::MarkOnly, false);
    let fs = Arc::clone(&w.cw.fs);
    w.cw.checkpoints.at(Checkpoint::AfterClaim, move || {
        fs.file("/w/tree/new");
    });
    let e = w.clean_one(id, &Flags::default()).unwrap_err();
    assert_eq!(e.code.as_str(), "BROT509", "{}", e.message);
    assert_eq!(w.row(id).status, Status::Active);
}

/// P05-TS07 and P05-TS22: a step-10b refusal keeps the `override` action
/// and writes exactly the release besides it.
#[test]
fn ts22_a_step_10b_refusal_writes_the_override_and_the_release_only() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script().checks = VecDeque::from([
        vec![RefusalKey::NoCheck],
        vec![RefusalKey::NoCheck, RefusalKey::Unmerged],
    ]);
    let before = w.snapshot();
    assert_eq!(
        code(w.clean_one(id, &cleared(&[RefusalKey::NoCheck]))),
        "BROT509"
    );
    let after = w.snapshot();
    assert_eq!(w.row(id).status, Status::Active);
    let table = |s: &Snapshot, t: &str| s.tables.get(t).cloned().unwrap_or_default();
    let kinds = |s: &Snapshot| -> Vec<String> {
        table(s, "action_log")
            .iter()
            .map(|a| a["action"].as_str().unwrap_or_default().to_owned())
            .collect()
    };
    let mut want = kinds(&before);
    want.extend(["override".to_owned(), "clean".to_owned()]);
    assert_eq!(kinds(&after), want);
    assert!(table(&after, "clean_claims").is_empty());
    assert!(table(&after, "quarantine_items").is_empty());
    let statuses = |s: &Snapshot| -> Vec<Value> {
        table(s, "objects")
            .iter()
            .map(|o| o["status"].clone())
            .collect()
    };
    assert_eq!(
        statuses(&after),
        statuses(&before),
        "the release restores it"
    );
}

/// P05-TS22: stages 1, 4, 7 (gate and flags), 9 and a lock held elsewhere
/// write nothing and run no effect.
#[test]
fn ts22_refusals_before_the_claim_write_nothing() {
    type Case = Box<dyn Fn(&World) -> (ObjectId, Flags)>;
    let cases: Vec<(&str, Case)> = vec![
        (
            "stage 1",
            Box::new(|w| (w.scripted(Status::Cleaned), Flags::default())),
        ),
        (
            "stage 4",
            Box::new(|w| {
                w.script().checks = VecDeque::from([vec![RefusalKey::CheckedOut]]);
                (w.scripted(Status::Active), Flags::default())
            }),
        ),
        (
            "stage 7",
            Box::new(|w| {
                w.script().checks = VecDeque::from([vec![RefusalKey::Unmerged]]);
                (w.scripted(Status::Active), Flags::default())
            }),
        ),
        (
            "stage 7 flags",
            Box::new(|w| {
                let f = Flags {
                    reason: None,
                    ..cleared(&[RefusalKey::NoCheck])
                };
                (w.scripted(Status::Active), f)
            }),
        ),
        (
            "stage 9",
            Box::new(|w| {
                let f = Flags {
                    no_input: true,
                    ..Flags::default()
                };
                (w.scripted(Status::Active), f)
            }),
        ),
        (
            "lock",
            Box::new(|w| {
                let id = w.scripted(Status::Active);
                w.cw.locks.held_elsewhere(LockName::Object(id));
                (id, Flags::default())
            }),
        ),
    ];
    for (what, case) in cases {
        let w = World::new();
        let (id, f) = case(&w);
        let before = w.snapshot();
        assert!(w.clean_one(id, &f).is_err(), "{what}");
        assert_eq!(w.snapshot(), before, "{what}");
        assert_eq!(w.script().executed, 0, "{what}");
    }
}

/// P05-TS20: at a terminal without `--yes` the prompt lists the plan; a
/// declined answer and `--no-input` are `BROT205`; `--yes` and no terminal
/// show no prompt.
#[test]
fn ts20_the_confirmation() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    *w.answer.lock().unwrap() = Some(false);
    assert_eq!(code(w.clean_one(id, &tty())), "BROT205");
    let prompts = w.prompts.lock().unwrap().clone();
    assert_eq!(prompts.len(), 1);
    assert!(
        prompts[0].contains("- record as cleaned") && prompts[0].contains("mode: not applicable"),
        "{}",
        prompts[0]
    );
    assert_eq!(w.row(id).status, Status::Active);
    let no_input = Flags {
        no_input: true,
        ..tty()
    };
    assert_eq!(code(w.clean_one(id, &no_input)), "BROT205");
    assert_eq!(w.prompts.lock().unwrap().len(), 1, "no prompt");
    let yes = Flags { yes: true, ..tty() };
    w.clean_one(id, &yes).unwrap();
    assert_eq!(w.prompts.lock().unwrap().len(), 1);

    let w = World::new();
    let id = w.scripted(Status::Active);
    w.clean_one(id, &Flags::default()).unwrap();
    assert!(w.prompts.lock().unwrap().is_empty());
}

/// P05-TS20 and R6.3: a batch goes past a failed object and exits 1.
#[test]
fn ts20_a_batch_goes_past_a_failure() {
    let w = World::new();
    let a = w.scripted(Status::Active);
    let kept = w.insert("scripted", "s2", &[("value", "s2")], Status::Keep);
    let r = w.clean(&[kept, a], &Flags::default()).unwrap();
    assert_eq!(r.objects.len(), 2);
    assert_eq!(r.objects[0].code, Some("BROT503"));
    assert_eq!(r.objects[1].outcome, "cleaned");
    // The batch ends with the first failed object's own error and exit 1,
    // never with a code of its own.
    assert_eq!(r.exit_error().unwrap().code.as_str(), "BROT503");
    assert_eq!(r.exit_status(), Some(1));
}

/// P05-TS30 (pipeline side): a print-only plan takes no lock, no claim and
/// no prompt, changes no status and writes nothing; every line of its
/// `then` is printed, and its dry run prints the same plan.
#[test]
fn ts30_a_print_only_plan_takes_no_claim_and_writes_nothing() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script().plan = CleanPlan::only(Effect::PrintCommand {
        argv: [
            "git",
            "push",
            "--force-with-lease=refs/heads/x:abc",
            "my remote",
            ":refs/heads/x",
        ]
        .map(str::to_owned)
        .to_vec(),
        then: format!(
            "brot object mark-cleaned {id}\nbrot writes no backup ref for a remote branch"
        ),
    });
    let before = w.snapshot();
    let r = w.clean_one(id, &tty()).unwrap();
    assert_eq!(r.outcome, "printed");
    assert!(r.error.is_none());
    assert_eq!(w.snapshot(), before);
    assert!(w.cw.locks.log().is_empty());
    assert!(w.prompts.lock().unwrap().is_empty());
    let lines = crate::clean::plan_view::lines(r.plan.as_ref().unwrap());
    let has = |s: &str| lines.iter().any(|l| l.contains(s));
    let argv = [
        "git",
        "push",
        "--force-with-lease=refs/heads/x:abc",
        "my remote",
        ":refs/heads/x",
    ];
    assert!(
        has(&format!("run: {}", shell_words::join(argv))),
        "{lines:?}"
    );
    assert!(has("'my remote'"), "an argument with a space is quoted");
    assert!(
        has(&format!("then: brot object mark-cleaned {id}")),
        "{lines:?}"
    );
    assert!(has("then: brot writes no backup ref"), "{lines:?}");
    let d = w.clean_one(id, &dry()).unwrap();
    assert_eq!(d.plan, r.plan);
}

#[test]
fn receipt_tracks_the_retained_capture_after_a_cross_device_retry() {
    let w = World::new();
    w.cw.fs
        .write("/w/f.txt", b"keep")
        .exdev_between("/w", "/db");
    let id = w.insert("file", "/w/f.txt", &[("path", "/w/f.txt")], Status::Active);
    let result = w.clean_one(id, &Flags::default()).unwrap();
    let held = store::read(&*w.store, |r| r.live_quarantine_item(id))
        .unwrap()
        .unwrap();
    assert!(held.quarantine_path.starts_with("/w/.brot-quarantine-"));
    let wire = serde_json::to_value(&result).unwrap();
    assert!(wire.get("receipt").is_none());
    assert!(
        wire["plan"]["captures"][0]["item_path"]
            .as_str()
            .unwrap()
            .starts_with("/db/quarantine/")
    );
    let receipt = result.receipt.unwrap();
    assert!(
        receipt.contains(&format!("Quarantine: {}", held.quarantine_path)),
        "{receipt:?}"
    );
}

/// P05-TS08: the dry run's plan equals the executed one except for `<n>`,
/// lists the full path set, and takes no lock.
#[test]
fn ts08_the_dry_run_plan_equals_the_executed_one_but_for_n() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.plan_with_root(Effect::MarkOnly, true);
    w.script().exec = Exec::End(End::Quarantined);
    let d = w.clean_one(id, &dry()).unwrap();
    assert!(w.cw.locks.log().is_empty());
    let d = d.plan.unwrap();
    assert!(
        d.captures[0].item_path.contains("/<n>/"),
        "{:?}",
        d.captures
    );
    assert_eq!(d.paths, ["/w/tree", "/w/tree/a"]);
    let real = w.clean_one(id, &Flags::default()).unwrap();
    assert_eq!(real.outcome, "quarantined");
    let mut real = real.plan.unwrap();
    assert!(!real.captures[0].item_path.contains("<n>"));
    real.captures[0]
        .item_path
        .clone_from(&d.captures[0].item_path);
    assert_eq!(real, d);
}

/// Review m2 (P14, owner decision: no rule change): a walk holding a
/// `.brot/brot_config.toml` this run did not load says so in a plan note,
/// in the dry run, in the stage-9 prompt and in the real run's plan; a
/// walk without one has no note. The JSON has no `notes` key when empty.
#[test]
fn an_unloaded_project_config_in_the_walk_is_noted() {
    let note = "note: /w/tree/.brot/brot_config.toml is a brot project config this run \
                did not load; it will be cleaned with the object";
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.plan_with_root(Effect::MarkOnly, false);
    let d = w.clean_one(id, &dry()).unwrap().plan.unwrap();
    assert!(d.notes.is_empty());
    assert!(serde_json::to_value(&d).unwrap().get("notes").is_none());
    w.cw.fs
        .dir("/w/tree/.brot")
        .file("/w/tree/.brot/brot_config.toml");
    let d = w.clean_one(id, &dry()).unwrap().plan.unwrap();
    assert!(
        crate::clean::plan_view::lines(&d).contains(&format!("  {note}")),
        "{:?}",
        crate::clean::plan_view::lines(&d)
    );
    *w.answer.lock().unwrap() = Some(true);
    let r = w.clean_one(id, &tty()).unwrap();
    let prompts = w.prompts.lock().unwrap().clone();
    assert!(prompts.iter().any(|p| p.contains(note)), "{prompts:?}");
    assert!(
        crate::clean::plan_view::lines(r.plan.as_ref().unwrap()).contains(&format!("  {note}"))
    );
}

/// P05-TS15: a lock held by another process refuses with `BROT508`; a lock
/// directory that is not the resolved database's refuses before any lock.
#[test]
fn ts15_the_lock_and_its_directory() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.cw.locks.held_elsewhere(LockName::Object(id));
    assert_eq!(code(w.clean_one(id, &Flags::default())), "BROT508");
    w.cw.locks.released_elsewhere(LockName::Object(id));
    w.clean_one(id, &Flags::default()).unwrap();

    let w = World::new();
    let id = w.scripted(Status::Active);
    w.cw.fs.remove("/db/brot.db");
    assert_eq!(code(w.clean_one(id, &Flags::default())), "BROT508");
    assert!(w.cw.locks.log().is_empty());
    assert_eq!(w.row(id).status, Status::Active);
}

/// P05-TS07: under a cleared `dirty-tree`, the plan lists the files that
/// will be deleted in the dry run and in the real run alike (one
/// `CleanResult.plan`, which `table`, `json` and `jsonl` all print).
#[test]
fn ts07_the_plan_lists_appear_in_the_dry_run_and_the_real_run() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    let mut plan = CleanPlan::only(Effect::MarkOnly);
    plan.lists.dirty = vec!["src/new.rs".to_owned()];
    plan.lists.ignored = vec!["target/".to_owned()];
    w.script().plan = plan;
    w.script().checks = VecDeque::from([vec![RefusalKey::DirtyTree]]);
    let f = cleared(&[RefusalKey::DirtyTree]);
    let d = w
        .clean_one(
            id,
            &Flags {
                dry_run: true,
                ..f.clone()
            },
        )
        .unwrap();
    let r = w.clean_one(id, &f).unwrap();
    for p in [d.plan.unwrap(), r.plan.unwrap()] {
        assert_eq!(p.dirty, ["src/new.rs"]);
        assert_eq!(p.ignored, ["target/"]);
        let lines = crate::clean::plan_view::lines(&p);
        assert!(
            lines
                .join("\n")
                .contains("  Modified or untracked (1)\n    src/new.rs")
        );
        let json = serde_json::to_value(&p).unwrap();
        assert_eq!(json["dirty"], serde_json::json!(["src/new.rs"]));
    }
}

/// P05-TS08: a dry run at a terminal without `--yes` never prompts and
/// never fails with `BROT205`.
#[test]
fn ts08_a_dry_run_at_a_terminal_never_prompts() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    let r = w
        .clean_one(
            id,
            &Flags {
                dry_run: true,
                ..tty()
            },
        )
        .unwrap();
    assert_eq!(r.outcome, "planned");
    assert!(w.prompts.lock().unwrap().is_empty());
}

/// P05-TS14: a commit that fails at step 10d or at a release stops the run
/// with the error's code, and the state equals the one a kill at that point
/// leaves (the claim stays for `doctor --fix`).
#[test]
fn ts14_a_commit_that_fails_at_10d_or_at_the_release_stops_there() {
    for at_release in [false, true] {
        let w = World::new();
        let id = w.scripted(Status::Active);
        let point = if at_release {
            w.script().exec = Exec::Fail(BrotError::new(ErrorCode::ExternalTool, "boom"), false);
            Checkpoint::BeforeRelease
        } else {
            Checkpoint::BeforeFinish
        };
        let snap = w.fail_commit_at(point);
        let e = w.clean_one(id, &Flags::default()).unwrap_err();
        assert_eq!(e.code, ErrorCode::Io, "{point}");
        if at_release {
            let hint = e.hint.as_deref().unwrap_or("");
            assert!(
                hint.contains(&format!("brot doctor --fix --object {id}")),
                "a form that works from any session: {hint}"
            );
        }
        assert_eq!(Some(w.snapshot()), snap.lock().unwrap().clone(), "{point}");
        assert_eq!(w.row(id).status, Status::Cleaning);
        assert_eq!(w.claims(), 1);
    }
}

/// P05-TS14: a phase marker whose commit fails leaves its step unrun and
/// takes the release path (`effect_started_at`).
#[test]
fn ts14_a_marker_whose_commit_fails_releases() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script().exec = Exec::Mark(PhaseMarker::EffectStarted);
    w.fail_commit_at(Checkpoint::AfterReverify);
    assert_eq!(code(w.clean_one(id, &Flags::default())), "BROT101");
    assert_eq!(w.row(id).status, Status::Active);
    assert_eq!(w.claims(), 0);
    assert_eq!(w.actions(id, Action::Clean)[0]["outcome"], "released");
}

/// P05-TS22, stages 5 and 6: a plan error, a root on the deny list and a
/// registered child under the root refuse and write nothing.
#[test]
fn ts22_stages_5_and_6_write_nothing() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script().plan_err = Some(BrotError::new(ErrorCode::ExternalTool, "git failed"));
    let before = w.snapshot();
    assert_eq!(code(w.clean_one(id, &Flags::default())), "BROT103");
    assert_eq!(w.snapshot(), before);

    let w = World::new();
    let id = w.scripted(Status::Active);
    let mut plan = CleanPlan::only(Effect::MarkOnly);
    plan.roots = vec![Root {
        path: PathBuf::from("/home/u"),
        must_be_absent: false,
    }];
    w.script().plan = plan;
    let before = w.snapshot();
    assert_eq!(code(w.clean_one(id, &Flags::default())), "BROT505");
    assert_eq!(w.snapshot(), before);

    let w = World::new();
    let id = w.scripted(Status::Active);
    w.insert(
        "file",
        "/w/tree/a",
        &[("path", "/w/tree/a")],
        Status::Active,
    );
    w.plan_with_root(Effect::MarkOnly, false);
    let before = w.snapshot();
    assert_eq!(code(w.clean_one(id, &Flags::default())), "BROT503");
    assert_eq!(w.snapshot(), before);
    assert_eq!(w.script().executed, 0);
}

/// P05-TS09: a member of a claim group that is left `cleaning` refuses
/// `blocker add` and `object validate --keep` with `BROT508`.
#[test]
fn ts09_a_claimed_member_refuses_writers_with_brot508() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    let member = w.insert(
        "directory",
        "/w/tree",
        &[("path", "/w/tree")],
        Status::Active,
    );
    w.plan_with_root(Effect::MarkOnly, false);
    w.script().exec = Exec::Fail(BrotError::new(ErrorCode::TargetChanged, "stuck"), true);
    assert_eq!(code(w.clean_one(id, &Flags::default())), "BROT509");
    assert_eq!(w.row(member).status, Status::Cleaning);
    let spec = BlockerSpec::Agent {
        text: "wait".to_owned(),
        reference: None,
    };
    assert_eq!(
        code(
            w.svc()
                .blocker_add(&w.caller, member, &spec, Path::new("/w"))
        ),
        "BROT508"
    );
    assert_eq!(
        code(w.svc().object_validate(&w.caller, member, true)),
        "BROT508"
    );
}

/// Another object, of `type_key` at `path`, already `cleaning` (its own
/// clean claimed it, or crashed).
fn cleaning_elsewhere(w: &World, type_key: &str, path: &str) -> ObjectId {
    let other = w.insert(type_key, path, &[("path", path)], Status::Active);
    store::write(&*w.store, |tx| {
        let o = crate::service::require_object(tx, other)?;
        tx.set_status(
            other,
            &crate::model::StatusUpdate {
                status: Status::Cleaning,
                reason: "cleaning".to_owned(),
                needs_validation: false,
                checked_at: o.status_checked_at,
                now: "2026-01-01T00:00:01Z".to_owned(),
                planes: crate::model::ObjectPlanes::for_initial_status(
                    Status::Cleaning,
                    "2026-01-01T00:00:01Z",
                ),
            },
        )
    })
    .unwrap();
    other
}

/// P05-TS09 and P05-TS12, step 10a item 2: another `cleaning` object whose
/// path contains a root of this plan refuses the claim with `BROT508`.
/// Stage 6e does not see it (it is no child of the root), so only this
/// guard refuses.
#[test]
fn ts12_another_cleaning_object_that_contains_a_root_refuses_the_claim() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    w.plan_with_root(Effect::MarkOnly, false);
    let other = cleaning_elsewhere(&w, "directory", "/w");
    let e = w.clean_one(id, &Flags::default()).unwrap_err();
    assert_eq!(e.code.as_str(), "BROT508", "{}", e.message);
    assert!(e.message.contains(&other.to_string()), "{}", e.message);
    assert_eq!(w.row(id).status, Status::Active);
    assert_eq!(w.claims(), 0);
    assert_eq!(w.script().executed, 0);
}

/// Step 10a item 2, the other directions: a `cleaning` object at a root's
/// own path or under it refuses with `BROT508` (stage 6e refuses it first
/// when it is there already; here it becomes `cleaning` after stage 7).
#[test]
fn ts12_another_cleaning_object_at_or_under_a_root_refuses_the_claim() {
    for path in ["/w/tree", "/w/tree/a"] {
        let w = World::new();
        let id = w.scripted(Status::Active);
        w.plan_with_root(Effect::MarkOnly, false);
        let p = path.to_owned();
        w.on_prompt(move |s| {
            store::write(s, |tx| {
                let other = tx.insert_object(&NewObject {
                    type_key: "file".to_owned(),
                    subtype: None,
                    locator_key: format!("file:{p}"),
                    locator_json: serde_json::json!({ "path": p }).to_string(),
                    status: Status::Cleaning,
                    needs_validation: false,
                    status_reason: "cleaning".to_owned(),
                    now: "2026-01-01T00:00:02Z".to_owned(),
                    planes: crate::model::ObjectPlanes::for_initial_status(
                        Status::Cleaning,
                        "2026-01-01T00:00:02Z",
                    ),
                })?;
                let _ = other;
                Ok(())
            })
            .unwrap();
        });
        assert_eq!(code(w.clean_one(id, &tty())), "BROT508", "{path}");
        assert_eq!(w.claims(), 0, "{path}");
        assert_eq!(w.script().executed, 0, "{path}");
    }
}

/// P05-TS09, step 10a item 2: a `held` row whose restore has started and
/// whose original path lies under a root refuses the claim with
/// `BROT508`; the same row without `restore_started_at` does not.
#[test]
fn ts09_a_restore_in_progress_under_a_root_refuses_the_claim() {
    for (original, started, refused) in [
        ("/w/tree/b", true, true),
        // An original path equal to the root exists again by definition:
        // stage 6e refuses it (exception 1), before step 10a.
        ("/w/tree/b", false, false),
        ("/w/elsewhere", true, false),
    ] {
        let w = World::new();
        let id = w.scripted(Status::Active);
        w.plan_with_root(Effect::MarkOnly, false);
        let q = w.insert("file", original, &[("path", original)], Status::Quarantined);
        store::write(&*w.store, |tx| {
            let n = tx.insert_quarantine_item(&crate::model::NewQuarantineItem {
                object_id: q,
                original_path: original.to_owned(),
                quarantine_path: format!("/db/quarantine/m1/{}/1/item/b", q.0),
                attempt_token: "t".repeat(32),
                now: "2026-01-01T00:00:00Z".to_owned(),
            })?;
            let at = Some("2026-01-01T00:00:01Z");
            tx.set_quarantine_marker(n, crate::model::QuarantineMarker::CaptureStarted, at)?;
            tx.set_quarantine_marker(n, crate::model::QuarantineMarker::Verified, at)?;
            tx.set_quarantine_state(n, QuarantineState::Held, "2026-01-01T00:00:01Z")?;
            // The `clean` action that ended its own clean as held.
            let machine_id = tx.machine_id()?;
            tx.append_action(&crate::model::ActionRow {
                id: None,
                ts: "2026-01-01T00:00:01Z".to_owned(),
                action: Action::Clean,
                object_id: Some(q),
                session_id: None,
                harness: None,
                trust: Source::Agent,
                hostname: "h".to_owned(),
                machine_id,
                os_user: "u".to_owned(),
                brot_version: "0.5.0".to_owned(),
                detail: "{}".to_owned(),
            })?;
            if started {
                tx.set_quarantine_marker(n, crate::model::QuarantineMarker::RestoreStarted, at)?;
            }
            Ok(())
        })
        .unwrap();
        let r = w.clean_one(id, &Flags::default());
        if refused {
            let e = r.unwrap_err();
            assert_eq!(e.code.as_str(), "BROT508", "{original}: {}", e.message);
            assert!(e.message.contains("restore"), "{original}: {}", e.message);
            assert_eq!(w.claims(), 0);
            assert_eq!(w.script().executed, 0);
        } else {
            assert!(r.is_ok(), "{original} started={started}: {r:?}");
        }
    }
}

/// Merge of P05 and P06: SIGHUP (`BROT903`, exit 129) is a signal like the
/// other two in a batch: it stops the batch, outranks every other failure,
/// and keeps its own exit status instead of the batch's 1.
#[test]
fn a_hangup_stops_a_batch_like_the_other_signals() {
    for signal in [
        ErrorCode::Interrupted,
        ErrorCode::Terminated,
        ErrorCode::HangUp,
    ] {
        let w = World::new();
        let a = w.scripted(Status::Active);
        let b = w.insert("scripted", "s2", &[("value", "s2")], Status::Active);
        let c = w.insert("scripted", "s3", &[("value", "s3")], Status::Active);
        let sig = w.cw.signals.clone();
        w.cw.checkpoints.at(Checkpoint::AfterLock, move || {
            sig.raise(signal);
        });
        let report = w.clean(&[a, b, c], &Flags::default()).unwrap();
        assert_eq!(report.objects.len(), 1, "{signal:?}: the batch stopped");
        assert_eq!(report.exit_error().unwrap().code, signal);
        assert_eq!(report.exit_status(), None, "the signal's own status");
    }
}

/// P06 review m3: a signal during step 2c stops the clean with the pending
/// signal's own code (`BROT901` to `BROT903`), so a batch whose earlier
/// object already committed still exits 130, 143 or 129.
#[test]
fn a_signal_during_step_2c_keeps_its_own_code() {
    const PR: &str = "https://github.com/o/x/pull/12";
    for code in [
        crate::ErrorCode::Interrupted,
        crate::ErrorCode::Terminated,
        crate::ErrorCode::HangUp,
    ] {
        let w = World::new();
        let id = w.scripted(Status::Active);
        w.svc()
            .blocker_add(
                &w.caller,
                id,
                &BlockerSpec::Checked {
                    condition: crate::model::ConditionKind::PrMergedOrClosed,
                    reference: PR.to_owned(),
                    base: None,
                },
                Path::new("/w"),
            )
            .unwrap();
        w.cw.forge.pr(PR, crate::ports::PrState::Merged);
        w.cw.forge.cancel_after(1).with_signal(code);
        let e = w.clean_one(id, &Flags::default()).unwrap_err();
        assert_eq!(e.code, code, "{}", e.message);
    }
}

/// A `file` object at `/w/tree/a` with one `cloud-gone` blocker in
/// `state`, last evaluated `age` before now (`None`: never; a negative age
/// is in the future; [`UNREADABLE`]: a time that cannot be parsed).
fn unevaluated(state: crate::model::BlockerState, age: Option<i64>) -> (World, ObjectId) {
    let w = World::new();
    let at = age.filter(|a| *a != UNREADABLE).map(|secs| {
        crate::model::format_ts(
            crate::ports::Clock::now(&w.cw.clock)
                .checked_sub(jiff::SignedDuration::from_secs(secs))
                .unwrap(),
        )
    });
    // Written into a scratch store first, so a blocker satisfied by hand
    // (or by an import) can lose its evaluation time, then imported.
    let scratch = InMemoryStore::new();
    let id = store::write(&scratch, |tx| {
        let id = tx.insert_object(&NewObject {
            type_key: "file".to_owned(),
            subtype: None,
            locator_key: "file:/w/tree/a".to_owned(),
            locator_json: r#"{"path":"/w/tree/a"}"#.to_owned(),
            status: if state == crate::model::BlockerState::Open {
                Status::Blocked
            } else {
                Status::Active
            },
            needs_validation: false,
            status_reason: "seeded".to_owned(),
            now: "2026-01-01T00:00:00Z".to_owned(),
            planes: crate::model::ObjectPlanes::ephemeral_unknown(),
        })?;
        let b = tx.insert_blocker(
            id,
            &crate::model::NewBlocker {
                kind: crate::model::BlockerKind::Checked,
                condition: Some(crate::model::ConditionKind::CloudGone),
                reference: Some("gcp/p/r/t/api".to_owned()),
                text: None,
            },
            None,
            "2026-01-01T00:00:00Z",
        )?;
        if state != crate::model::BlockerState::Open {
            tx.record_evaluation(
                b,
                "true",
                state,
                at.as_deref().unwrap_or("2026-01-01T00:00:00Z"),
            )?;
        }
        Ok(id)
    })
    .unwrap();
    let mut tables = store::read(&scratch, |r| r.snapshot()).unwrap().tables;
    tables.remove("meta");
    let edit = match age {
        None => Some(Value::Null),
        Some(UNREADABLE) => Some(Value::String("yesterday-ish".to_owned())),
        Some(_) => None,
    };
    if let Some(v) = edit {
        for row in tables.get_mut("blockers").unwrap() {
            row.insert("last_evaluated_at".to_owned(), v.clone());
        }
    }
    store::write(&*w.store, |tx| tx.import_tables(&tables)).unwrap();
    (w, id)
}

const UNEVALUATED: RefusalKey = RefusalKey::UnevaluatedBlocker;

/// The `age` of [`unevaluated`] whose stored time cannot be parsed.
const UNREADABLE: i64 = i64::MIN;

/// P06 review M1 (owner decision A): a claiming plan whose satisfied
/// `cloud-gone` blocker step 2c did not evaluate refuses with the
/// overridable `BROT503:unevaluated-blocker` unless its stored answer is
/// fresh (evaluated less than 10 minutes ago, by the injected clock).
/// Never evaluated, older, and in the future refuse; the override clears
/// each, and the `override` action records the cleared key.
#[test]
fn m1_a_stale_unevaluated_blocker_refuses_unless_overridden() {
    use crate::model::BlockerState::Satisfied;
    // Fresh (9 minutes): the clean passes, and the real run's plan still
    // lists the blocker as not evaluated.
    let (w, id) = unevaluated(Satisfied, Some(9 * 60));
    let r = w.clean_one(id, &Flags::default()).unwrap();
    assert!(r.error.is_none(), "{r:?}");
    let lines = crate::clean::plan_view::lines(r.plan.as_ref().unwrap());
    assert!(
        lines.iter().any(|l| l.contains("not evaluated")),
        "{lines:?}"
    );
    assert_eq!(w.row(id).status, Status::Quarantined);

    for (age, said) in [
        (Some(11 * 60), "evaluated 11 min ago"),
        (Some(2 * 3600), "evaluated 2 h ago"),
        (None, "never evaluated"),
        (Some(-60), "in the future"),
        (Some(UNREADABLE), "cannot be read"),
    ] {
        let (w, id) = unevaluated(Satisfied, age);
        let before = w.snapshot();
        for flags in [Flags::default(), dry()] {
            let e = match w.clean_one(id, &flags) {
                Err(e) => e,
                Ok(r) => r.error.expect("refused"),
            };
            assert_eq!(e.code, ErrorCode::NotCleanable, "{age:?}");
            assert!(e.message.contains("BROT503:unevaluated-blocker"), "{e:?}");
            assert!(
                e.message
                    .contains("blk_1 (cloud-gone gcp/p/r/t/api, satisfied"),
                "{e:?}"
            );
            assert!(e.message.contains(said), "{age:?}: {}", e.message);
            assert!(e.message.contains("10 minutes"), "{}", e.message);
            let hint = e.hint.unwrap();
            assert!(hint.contains("brot blocker evaluate --all"), "{hint}");
            assert!(
                hint.contains("--force-agent --reason '…' --override BROT503:unevaluated-blocker"),
                "{hint}"
            );
        }
        assert_eq!(w.snapshot(), before, "{age:?}: nothing written");

        let r = w.clean_one(id, &cleared(&[UNEVALUATED])).unwrap();
        assert!(r.error.is_none(), "{age:?}: {r:?}");
        assert_eq!(w.row(id).status, Status::Quarantined, "{age:?}");
        let o = w.actions(id, Action::Override);
        assert_eq!(o.len(), 1, "{age:?}");
        assert_eq!(
            o[0]["cleared"],
            serde_json::json!(["BROT503:unevaluated-blocker"])
        );
    }
}

/// P09-T13 (P06 confirmation review): the 10-minute freshness is judged
/// again in step 10b. A stored answer 9 minutes old passes stage 7, but a
/// prompt left open 2 minutes makes it stale: step 10b releases the claim
/// with `BROT509` and nothing is cleaned. Only an override that stage 7
/// used (and recorded) clears it there.
#[test]
fn t13_step_10b_refuses_an_answer_that_went_stale_during_the_prompt() {
    use crate::model::BlockerState::Satisfied;
    let tty = Flags {
        tty: true,
        ..Flags::default()
    };
    let (w, id) = unevaluated(Satisfied, Some(9 * 60));
    *w.answer.lock().unwrap() = Some(true);
    *w.prompt_takes.lock().unwrap() = Some(jiff::SignedDuration::from_secs(120));
    let e = match w.clean_one(id, &tty) {
        Err(e) => e,
        Ok(r) => r.error.expect("refused"),
    };
    assert_eq!(e.code, ErrorCode::TargetChanged, "{e:?}");
    assert!(e.message.contains("BROT503:unevaluated-blocker"), "{e:?}");
    assert!(e.message.contains("evaluated 11 min ago"), "{e:?}");
    assert_eq!(e.hint, None, "no override was given");
    assert_eq!(w.row(id).status, Status::Active, "released, not cleaned");
    assert_eq!(w.claims(), 0);

    // An override given before stage 7 needed it clears nothing and is not
    // recorded, so step 10b refuses that run too; the rerun raises the key
    // at stage 7, where the override clears it and the `override` action
    // records it.
    let (w, id) = unevaluated(Satisfied, Some(9 * 60));
    *w.answer.lock().unwrap() = Some(true);
    *w.prompt_takes.lock().unwrap() = Some(jiff::SignedDuration::from_secs(120));
    let forced = Flags {
        tty: true,
        ..cleared(&[UNEVALUATED])
    };
    let e = match w.clean_one(id, &forced) {
        Err(e) => e,
        Ok(r) => r.error.expect("refused"),
    };
    assert_eq!(e.code, ErrorCode::TargetChanged, "{e:?}");
    // P09 review m6: the rerun succeeds, and the hint says so.
    assert_eq!(
        e.hint.as_deref(),
        Some("run the same command again: the override is recorded when it is needed"),
        "{e:?}"
    );
    assert_eq!(w.row(id).status, Status::Active);
    let r = w.clean_one(id, &forced).unwrap();
    assert!(r.error.is_none(), "{r:?}");
    assert_eq!(w.row(id).status, Status::Quarantined);
    let o = w.actions(id, Action::Override);
    assert_eq!(o.len(), 1);
    assert_eq!(
        o[0]["cleared"],
        serde_json::json!(["BROT503:unevaluated-blocker"])
    );
}

/// P09 review m5 (coordinator decision): T13 holds per blocker. Blocker A
/// is stale at stage 7 and the override clears it, so the `override`
/// action records A; blocker B is fresh at stage 7 and goes stale while
/// the prompt is open. Step 10b reads both from the store again and
/// refuses with `BROT509`, naming B and not A.
#[test]
fn t13_step_10b_honours_the_override_only_for_the_blockers_it_cleared() {
    use crate::model::BlockerState::Satisfied;
    let (w, id) = unevaluated(Satisfied, Some(20 * 60));
    let at = crate::model::format_ts(
        crate::ports::Clock::now(&w.cw.clock)
            .checked_sub(jiff::SignedDuration::from_secs(9 * 60))
            .unwrap(),
    );
    let b = store::write(&*w.store, |tx| {
        let b = tx.insert_blocker(
            id,
            &crate::model::NewBlocker {
                kind: crate::model::BlockerKind::Checked,
                condition: Some(crate::model::ConditionKind::CloudGone),
                reference: Some("gcp/p/r/t/b".to_owned()),
                text: None,
            },
            None,
            "2026-01-01T00:00:00Z",
        )?;
        tx.record_evaluation(b, "true", Satisfied, &at)?;
        Ok(b)
    })
    .unwrap();
    let a = store::read(&*w.store, |r| r.blockers(Some(id)))
        .unwrap()
        .into_iter()
        .map(|x| x.id)
        .find(|x| *x != b)
        .unwrap();
    *w.answer.lock().unwrap() = Some(true);
    *w.prompt_takes.lock().unwrap() = Some(jiff::SignedDuration::from_secs(120));
    let forced = Flags {
        tty: true,
        ..cleared(&[UNEVALUATED])
    };
    let e = match w.clean_one(id, &forced) {
        Err(e) => e,
        Ok(r) => r.error.expect("refused"),
    };
    assert_eq!(e.code, ErrorCode::TargetChanged, "{e:?}");
    assert!(e.message.contains(&format!("{b} (")), "{e:?}");
    assert!(!e.message.contains(&format!("{a} (")), "{e:?}");
    assert_eq!(w.row(id).status, Status::Active, "released, not cleaned");
    assert_eq!(w.claims(), 0);
    let o = w.actions(id, Action::Override);
    assert_eq!(o.len(), 1);
    assert_eq!(
        o[0]["unevaluated_blockers"],
        serde_json::json!([a.to_string()])
    );

    // Read from the store, not from the stage-2 snapshot: a fresh blocker
    // evaluated again during the prompt with no answer is stale at step
    // 10b, with no time passing.
    let (w, id) = unevaluated(Satisfied, Some(60));
    let b = store::read(&*w.store, |r| r.blockers(Some(id))).unwrap()[0].id;
    let now = crate::model::format_ts(crate::ports::Clock::now(&w.cw.clock));
    w.on_prompt(move |s| {
        store::write(s, |tx| tx.record_evaluation(b, "unknown", Satisfied, &now)).unwrap();
    });
    let e = match w.clean_one(
        id,
        &Flags {
            tty: true,
            ..Flags::default()
        },
    ) {
        Err(e) => e,
        Ok(r) => r.error.expect("refused"),
    };
    assert_eq!(e.code, ErrorCode::TargetChanged, "{e:?}");
    assert!(
        e.message.contains("with no answer (result unknown)"),
        "{e:?}"
    );
    assert_eq!(w.row(id).status, Status::Active);
}

/// P06 review M1: an open blocker of that kind still refuses at stage 3,
/// and no override clears it; a print-only plan is not affected.
#[test]
fn m1_an_open_one_refuses_as_before_and_a_print_only_plan_is_unaffected() {
    use crate::model::BlockerState::{Open, Satisfied};
    let (w, id) = unevaluated(Open, None);
    for flags in [Flags::default(), cleared(&[UNEVALUATED])] {
        let e = w.clean_one(id, &flags).unwrap_err();
        assert_eq!(e.code, ErrorCode::NotCleanable);
        assert!(e.message.contains("unresolved blocker"), "{}", e.message);
    }
    assert_eq!(w.row(id).status, Status::Blocked);

    let w = World::new();
    let id = w.scripted(Status::Active);
    w.script().plan = CleanPlan::only(Effect::PrintCommand {
        argv: vec!["/bin/echo".to_owned(), "x".to_owned()],
        then: "brot object mark-cleaned obj_1".to_owned(),
    });
    store::write(&*w.store, |tx| {
        let b = tx.insert_blocker(
            id,
            &crate::model::NewBlocker {
                kind: crate::model::BlockerKind::Checked,
                condition: Some(crate::model::ConditionKind::CloudGone),
                reference: Some("gcp/p/r/t/api".to_owned()),
                text: None,
            },
            None,
            "2026-01-01T00:00:00Z",
        )?;
        tx.record_evaluation(b, "true", Satisfied, "2026-01-01T00:00:00Z")
    })
    .unwrap();
    let r = w.clean_one(id, &Flags::default()).unwrap();
    assert_eq!(r.outcome, "printed");
    assert!(r.error.is_none(), "{r:?}");
}

/// P22-TS03: `confirm-each` prompts per object for a human at a TTY,
/// `confirm-batch` prompts ONCE for the whole batch (approving or declining
/// every claiming item together), `auto-low-risk` cleans low-risk items and
/// gates soft-risk items for an agent, and `direct` skips TTY prompts while
/// still blocking hard-stops.
#[test]
fn p22_ts03_pipeline_enforces_all_five_policies() {
    use crate::config::CleanPolicy;

    // 1. `confirm-each`: human at TTY on 2 objects -> prompts TWICE.
    let mut w = World::new();
    w.caller = Caller {
        session: None,
        source: Source::Human,
    };
    w.config.clean.policy = CleanPolicy::ConfirmEach;
    let a = w.insert("scripted", "s1", &[("value", "s1")], Status::Active);
    let b = w.insert("scripted", "s2", &[("value", "s2")], Status::Active);
    *w.answer.lock().unwrap() = Some(true);
    let r = w.clean(&[a, b], &tty()).unwrap();
    assert_eq!(r.effective_policy, CleanPolicy::ConfirmEach);
    assert_eq!(r.objects[0].outcome, "cleaned");
    assert_eq!(r.objects[1].outcome, "cleaned");
    assert_eq!(
        w.prompts.lock().unwrap().len(),
        2,
        "confirm-each prompts once per object"
    );

    // 2. `confirm-batch`: human at TTY on 2 objects -> prompts ONCE (approve).
    let mut w = World::new();
    w.caller = Caller {
        session: None,
        source: Source::Human,
    };
    w.config.clean.policy = CleanPolicy::ConfirmBatch;
    let a = w.insert("scripted", "s1", &[("value", "s1")], Status::Active);
    let b = w.insert("scripted", "s2", &[("value", "s2")], Status::Active);
    *w.answer.lock().unwrap() = Some(true);
    let r = w.clean(&[a, b], &tty()).unwrap();
    assert_eq!(r.effective_policy, CleanPolicy::ConfirmBatch);
    assert_eq!(r.objects[0].outcome, "cleaned");
    assert_eq!(r.objects[1].outcome, "cleaned");
    let prompts = w.prompts.lock().unwrap().clone();
    assert_eq!(prompts.len(), 1, "confirm-batch prompts once for the batch");
    assert!(
        prompts[0].contains("clean 2 objects")
            && prompts[0].contains("obj_1:")
            && prompts[0].contains("obj_2:"),
        "{}",
        prompts[0]
    );

    // `confirm-batch` declined -> neither object is cleaned, both refused BROT205.
    let mut w = World::new();
    w.caller = Caller {
        session: None,
        source: Source::Human,
    };
    w.config.clean.policy = CleanPolicy::ConfirmBatch;
    let a = w.insert("scripted", "s1", &[("value", "s1")], Status::Active);
    let b = w.insert("scripted", "s2", &[("value", "s2")], Status::Active);
    *w.answer.lock().unwrap() = Some(false);
    let r = w.clean(&[a, b], &tty()).unwrap();
    assert_eq!(w.prompts.lock().unwrap().len(), 1);
    assert_eq!(r.objects[0].code, Some("BROT205"));
    assert_eq!(r.objects[1].code, Some("BROT205"));
    assert_eq!(w.row(a).status, Status::Active);
    assert_eq!(w.row(b).status, Status::Active);
    assert_eq!(r.exit_status(), Some(1));

    // 3. `auto-low-risk`: agent in a batch with [low, soft-risk] cleans low and
    // refuses soft-risk with BROT205, keeping `risk_class: SoftRisk` on the refused entry.
    let mut w = World::new();
    w.caller = Caller {
        session: None,
        source: Source::Agent,
    };
    w.config.clean.policy = CleanPolicy::AutoLowRisk;
    let low_id = w.insert("scripted", "s1", &[("value", "s1")], Status::Active);
    let soft_id = w.insert("scripted", "s2", &[("value", "s2")], Status::Active);
    // `low_id` checks twice (stage 2e + step 10b -> no refusals = low);
    // `soft_id` checks at stage 2e -> NoCheck (soft-risk, cleared by override,
    // then gated at stage 9 by `auto-low-risk`).
    w.script().checks = VecDeque::from([vec![], vec![], vec![RefusalKey::NoCheck]]);
    let r = w
        .clean(&[low_id, soft_id], &cleared(&[RefusalKey::NoCheck]))
        .unwrap();
    assert_eq!(r.objects[0].outcome, "cleaned");
    assert_eq!(r.objects[0].risk_class, crate::clean::RiskClass::Low);
    assert_eq!(r.objects[1].outcome, "refused");
    assert_eq!(r.objects[1].code, Some("BROT205"));
    assert_eq!(r.objects[1].risk_class, crate::clean::RiskClass::SoftRisk);
    assert_eq!(w.row(low_id).status, Status::Cleaned);
    assert_eq!(w.row(soft_id).status, Status::Active);

    // 4. `direct`: human at TTY without --yes skips prompt, but still stops on hard-stop.
    let mut w = World::new();
    w.caller = Caller {
        session: None,
        source: Source::Human,
    };
    w.config.clean.policy = CleanPolicy::Direct;
    let ok_id = w.insert("scripted", "s1", &[("value", "s1")], Status::Active);
    let r = w.clean_one(ok_id, &tty()).unwrap();
    assert_eq!(r.outcome, "cleaned");
    assert!(w.prompts.lock().unwrap().is_empty(), "direct never prompts");

    let hard_id = w.insert("scripted", "s2", &[("value", "s2")], Status::Active);
    w.script().checks = VecDeque::from([vec![RefusalKey::Locked]]);
    assert_eq!(
        code(w.clean_one(hard_id, &tty())),
        "BROT504",
        "direct never bypasses hard-stop"
    );
    assert_eq!(w.row(hard_id).status, Status::Active);
}

impl World {
    /// A `type_key` object at `input`, its locator as `canonicalize` makes it.
    fn insert_canonical(&self, type_key: &str, input: &str, status: Status) -> ObjectId {
        let loc = self
            .types
            .get(type_key)
            .unwrap()
            .canonicalize(&RawLocator::new(input, "/w"), &self.cw.ports())
            .unwrap();
        store::write(&*self.store, |tx| {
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
}

/// L2 already-gone (Entry Path B): a registered file that vanished converges
/// directly to `cleaned` (`outcome: "already-gone"`, exit 0) with one audit
/// action and zero physical mutations.
#[test]
fn vanished_file_message_has_no_rerun_advice() {
    let w = World::new();
    let id = w.insert_canonical("file", "/w/tree/a", Status::Active);
    w.cw.fs.remove("/w/tree/a");
    let f = Flags {
        yes: true,
        ..Flags::default()
    };
    let r = w.clean_one(id, &f).unwrap();
    assert_eq!(r.outcome, "already-gone");
    assert!(r.error.is_none());
    assert_eq!(w.row(id).status, Status::Cleaned);
    assert_eq!(
        w.row(id).planes.ledger_state,
        crate::model::LedgerState::Disposed
    );
    let actions = w.actions(id, Action::Clean);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0]["outcome"], "already-gone");
}

/// L2 already-gone: `--dry-run` on a vanished file previews `already-gone`
/// and writes nothing.
#[test]
fn vanished_file_dry_run_writes_nothing() {
    let w = World::new();
    let id = w.insert_canonical("file", "/w/tree/a", Status::Active);
    w.cw.fs.remove("/w/tree/a");
    let before = w.snapshot();
    let r = w.clean_one(id, &dry()).unwrap();
    assert_eq!(r.outcome, "already-gone");
    assert!(r.error.is_none());
    assert_eq!(w.snapshot(), before);
    assert_eq!(w.row(id).status, Status::Active);
}

/// L2 already-gone (Entry Path A & follow-up): a stored `gone` verified-absent
/// file converges as `already-gone` -> `cleaned`, and a subsequent clean
/// refuses `BROT503` as `cleaned`.
#[test]
fn second_clean_of_gone_file_says_recorded_as_gone() {
    let w = World::new();
    let id = w.insert_canonical("file", "/w/tree/a", Status::Gone);
    w.cw.fs.remove("/w/tree/a");
    let r = w.clean_one(id, &Flags::default()).unwrap();
    assert_eq!(r.outcome, "already-gone");
    assert_eq!(w.row(id).status, Status::Cleaned);

    let e = w.clean_one(id, &Flags::default()).unwrap_err();
    assert_eq!(e.code.as_str(), "BROT503", "{e:?}");
    assert_eq!(e.message, "obj_1 is cleaned and cannot be cleaned");
    assert_eq!(e.code.exit().code(), 5);
}

/// P26 F3: a `gone` cloud object keeps its `mark-cleaned` way out (P09-T10).
#[test]
fn gone_cloud_keeps_mark_cleaned_hint() {
    let w = World::new();
    let id = w.insert_canonical("cloud", "gcp/p/r/t/x", Status::Gone);
    store::write(&*w.store, |tx| {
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
    let e = w.clean_one(id, &Flags::default()).unwrap_err();
    assert_eq!(e.code.as_str(), "BROT503", "{e:?}");
    assert_eq!(e.message, "obj_1 is gone");
    assert_eq!(
        e.hint.as_deref(),
        Some(
            "if it still exists, run 'brot object mark-cleaned obj_1': it runs the check \
             command again, and an answer of exists makes it active again"
        )
    );
}

/// P27-TS02: open PR refuses `BROT504:pr-open` (`soft-risk`), stage 2 + stage 5
/// share a single `pr_info` call during planning, human `--force --override
/// BROT504:pr-open` closes while preserving `head_ref`, merged/closed PRs clean
/// as `low` risk (`MarkOnly`), and a `ready` open PR demotes to `active` (`BROT502`).
#[test]
fn p27_ts02_open_pr_refuses_and_shares_one_view_during_plan() {
    const OPEN_URL: &str = "https://github.com/o/r/pull/27";
    const MERGED_URL: &str = "https://github.com/o/r/pull/28";
    const CLOSED_URL: &str = "https://github.com/o/r/pull/29";
    const READY_URL: &str = "https://github.com/o/r/pull/30";

    let w = World::new();
    let open_id = w.insert_canonical("pr", OPEN_URL, Status::Active);
    w.cw.forge_effects
        .pr_with_head_ref(OPEN_URL, crate::ports::PrState::Open, "feat/open");

    // Dry-run without override: reports BROT504:pr-open, soft-risk, and makes
    // exactly one `pr_info` ("view") call across stage 2 + stage 5.
    let dry_res = w.clean_one(open_id, &dry()).unwrap();
    assert_eq!(dry_res.outcome, "planned");
    assert_eq!(dry_res.risk_class, RiskClass::SoftRisk);
    assert_eq!(dry_res.code, Some("BROT504"));
    let plan = dry_res.plan.as_ref().unwrap();
    assert_eq!(plan.mode, "close");
    assert_eq!(plan.risk_class, RiskClass::SoftRisk);
    assert_eq!(plan.preserved_branch.as_deref(), Some("feat/open"));
    assert_eq!(plan.refusals.len(), 1);
    assert_eq!(plan.refusals[0].key, RefusalKey::PrOpen);
    assert_eq!(plan.refusals[0].risk_class, RiskClass::SoftRisk);
    assert!(!plan.refusals[0].cleared);
    assert_eq!(
        w.cw.forge_effects.calls(),
        [("view".to_owned(), OPEN_URL.to_owned())]
    );

    // Real clean without override: refuses BROT504:pr-open, makes one view and
    // zero closes, leaves object active.
    let e = w.clean_one(open_id, &Flags::default()).unwrap_err();
    assert_eq!(e.code, ErrorCode::TypeCheckRefused);
    assert!(e.message.contains("BROT504:pr-open"), "{}", e.message);
    assert_eq!(w.row(open_id).status, Status::Active);
    assert_eq!(
        w.cw.forge_effects.calls(),
        [
            ("view".to_owned(), OPEN_URL.to_owned()),
            ("view".to_owned(), OPEN_URL.to_owned()),
        ]
    );

    // Human `--force --override BROT504:pr-open` at a TTY (no `--reason`):
    // clears refusal, closes PR, stays soft-risk, logs override action.
    let mut human_world = World::new();
    human_world.caller = Caller {
        session: None,
        source: Source::Human,
    };
    let hid = human_world.insert_canonical("pr", OPEN_URL, Status::Active);
    human_world.cw.forge_effects.pr_with_head_ref(
        OPEN_URL,
        crate::ports::PrState::Open,
        "feat/human-close",
    );
    let ports = human_world.cw.clean_ports();
    let confirm = |_: &str| Ok(true);
    let report = human_world
        .svc()
        .object_clean(
            &human_world.caller,
            &CleanRequest {
                ids: &[hid],
                mode: None,
                dry_run: false,
                force: true,
                force_agent: false,
                overrides: &[RefusalKey::PrOpen],
                reason: None,
                yes: true,
                expect_plan: None,
                fail_fast: false,
                no_input: false,
                stdin_tty: true,
                config: &human_world.config,
                confirm: &confirm,
                forge: &human_world.cw.forge,
                liveness: &human_world.live,
                caller_cwd: None,
                from_sweep: false,
                sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                human_tty_session_target: false,
            },
            &ports,
        )
        .unwrap();
    let res = &report.objects[0];
    assert_eq!(res.outcome, "cleaned");
    assert_eq!(res.risk_class, RiskClass::SoftRisk);
    assert_eq!(
        res.plan.as_ref().unwrap().preserved_branch.as_deref(),
        Some("feat/human-close")
    );
    assert_eq!(human_world.row(hid).status, Status::Cleaned);
    // 1 view in plan + 1 fresh view in step 10b + 1 close in step 10c.
    assert_eq!(
        human_world.cw.forge_effects.calls(),
        [
            ("view".to_owned(), OPEN_URL.to_owned()),
            ("view".to_owned(), OPEN_URL.to_owned()),
            ("close".to_owned(), OPEN_URL.to_owned()),
        ]
    );
    let overrides = human_world.actions(hid, Action::Override);
    assert_eq!(overrides.len(), 1);
    assert_eq!(overrides[0]["flag"], "--force");
    assert_eq!(
        overrides[0]["cleared"],
        serde_json::json!(["BROT504:pr-open"])
    );

    // Merged and closed PRs clean without override as low risk (`MarkOnly`,
    // zero `pr_close` calls).
    for (url, state) in [
        (MERGED_URL, crate::ports::PrState::Merged),
        (CLOSED_URL, crate::ports::PrState::Closed),
    ] {
        let w = World::new();
        let id = w.insert_canonical("pr", url, Status::Active);
        w.cw.forge_effects.pr(url, state);
        let res = w.clean_one(id, &Flags::default()).unwrap();
        assert_eq!(res.outcome, "cleaned");
        assert_eq!(res.risk_class, RiskClass::Low);
        assert_eq!(w.row(id).status, Status::Cleaned);
        assert_eq!(
            w.cw.forge_effects.calls(),
            [
                ("view".to_owned(), url.to_owned()),
                ("view".to_owned(), url.to_owned()),
            ],
            "1 plan view + 1 step-10b fresh view, zero closes"
        );
    }

    // An `active` open PR refuses directly with `BROT504:pr-open` in stage 4
    // (in v16 `ready` is retired as a persisted status).
    let w = World::new();
    let ready_id = w.insert_canonical("pr", READY_URL, Status::Active);
    w.cw.forge_effects
        .pr(READY_URL, crate::ports::PrState::Open);
    let e = w.clean_one(ready_id, &Flags::default()).unwrap_err();
    assert_eq!(e.code, ErrorCode::TypeCheckRefused);
    assert!(e.message.contains("BROT504:pr-open"), "{}", e.message);
    assert_eq!(w.row(ready_id).status, Status::Active);
}

/// P27-TS02: step 10b reads live PR state directly (never from the plan cache),
/// so a closed PR that is reopened between planning and execution refuses with
/// `BROT509` naming `BROT504:pr-open` and releases the claim.
#[test]
fn p27_ts02_pr_reopened_before_step_10b_refuses_brot509_and_releases() {
    use crate::ports::{ForgeEffects, ForgeFailure, PrInfo, PrState};

    struct SequenceForge {
        states: Mutex<VecDeque<PrState>>,
        closes: Mutex<usize>,
    }

    impl ForgeEffects for SequenceForge {
        fn pr_view(&self, _url: &str) -> Result<PrState, ForgeFailure> {
            let mut q = self.states.lock().unwrap();
            let s = if q.len() > 1 {
                q.pop_front().unwrap()
            } else {
                *q.front().unwrap()
            };
            Ok(s)
        }

        fn pr_info(&self, url: &str) -> Result<PrInfo, ForgeFailure> {
            Ok(PrInfo {
                state: self.pr_view(url)?,
                head_ref: Some("feat/reopened".to_owned()),
            })
        }

        fn pr_close(&self, _url: &str) -> Result<(), ForgeFailure> {
            *self.closes.lock().unwrap() += 1;
            Ok(())
        }
    }

    const URL: &str = "https://github.com/o/r/pull/31";
    let w = World::new();
    let id = w.insert_canonical("pr", URL, Status::Active);
    let forge = SequenceForge {
        // Call 1 (stage 2, cached for stage 5): Closed.
        // Call 2 (step 10b fresh verification): Open!
        states: Mutex::new(VecDeque::from([PrState::Closed, PrState::Open])),
        closes: Mutex::new(0),
    };
    let mut ports = w.cw.clean_ports();
    ports.forge = &forge;
    let confirm = |_: &str| panic!("non-TTY agent should not prompt");
    let e = w
        .svc()
        .object_clean(
            &w.caller,
            &CleanRequest {
                ids: &[id],
                mode: None,
                dry_run: false,
                force: false,
                force_agent: false,
                overrides: &[],
                reason: None,
                yes: false,
                expect_plan: None,
                fail_fast: false,
                no_input: false,
                stdin_tty: false,
                config: &w.config,
                confirm: &confirm,
                forge: &w.cw.forge,
                liveness: &w.live,
                caller_cwd: None,
                from_sweep: false,
                sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                human_tty_session_target: false,
            },
            &ports,
        )
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::TargetChanged, "{e:?}");
    assert!(
        e.message.contains("BROT504:pr-open") && e.message.contains("claim was released"),
        "{}",
        e.message
    );
    assert_eq!(w.row(id).status, Status::Active);
    assert_eq!(*forge.closes.lock().unwrap(), 0);
    assert_eq!(w.claims(), 0, "claim must be released");
}

/// L2-CLEAN-PLAN (`already-gone` Stage 10 concurrency guard): if an absent
/// target reappears on disk after the exclusive object lock is acquired
/// (`Checkpoint::AfterLock`), `stage10_already_gone` refuses `BROT509` and
/// writes nothing to the store.
#[test]
fn l2_already_gone_reappearance_under_lock_refuses_brot509() {
    let w = World::new();
    let id = w.insert(
        "file",
        "/w/vanished.txt",
        &[("path", "/w/vanished.txt")],
        Status::Active,
    );
    let snap_before = w.snapshot();
    let dry_report = w.clean(&[id], &dry()).unwrap();
    assert_eq!(dry_report.objects[0].outcome, "already-gone");
    let fp = dry_report.plan_fingerprint.as_deref().unwrap();

    let fs = Arc::clone(&w.cw.fs);
    w.cw.checkpoints.at(Checkpoint::AfterLock, move || {
        fs.file("/w/vanished.txt");
    });

    let flags = Flags {
        yes: true,
        ..Flags::default()
    };
    let err = w
        .clean_with_expect_plan(&[id], &flags, Some(fp))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::TargetChanged, "{err:?}");
    assert!(
        err.message.contains("no longer verified absent"),
        "expected reappearance message, got: {}",
        err.message
    );
    assert_eq!(
        w.snapshot(),
        snap_before,
        "nothing may be written on BROT509"
    );
}

/// L2-CLEAN-PLAN (`already-gone` Stage 10 `(object_id, revision)` CAS guard):
/// if another writer bumps the object's `revision` before the final commit
/// (`Checkpoint::BeforeFinish`), `stage10_already_gone` refuses `BROT509` and
/// writes nothing.
#[test]
fn l2_already_gone_concurrent_revision_bump_refuses_brot509() {
    let w = World::new();
    let id = w.insert(
        "file",
        "/w/cas.txt",
        &[("path", "/w/cas.txt")],
        Status::Active,
    );
    let dry_report = w.clean(&[id], &dry()).unwrap();
    assert_eq!(dry_report.objects[0].outcome, "already-gone");
    let fp = dry_report.plan_fingerprint.as_deref().unwrap();

    w.at(Checkpoint::BeforeFinish, move |s| {
        store::write(s, |tx| tx.set_orphaned(id, true, "2026-01-01T00:01:00Z")).unwrap();
    });

    let flags = Flags {
        yes: true,
        ..Flags::default()
    };
    let err = w
        .clean_with_expect_plan(&[id], &flags, Some(fp))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::TargetChanged, "{err:?}");
    assert!(
        err.message.contains("revision"),
        "expected revision CAS message, got: {}",
        err.message
    );
    assert_eq!(w.row(id).status, Status::Active);
    assert!(w.actions(id, Action::Clean).is_empty());
}

/// L2-CLEAN-PLAN (`already-gone` Entry Path A strict 10-minute freshness
/// window on `cloud-gone` blockers): a stored `Satisfied` `cloud-gone` blocker
/// evaluated 9 minutes ago (< 600s) converges without running `--check-command`;
/// evaluated 11 minutes ago (> 600s) refuses `BROT504:unevaluated-blocker`
/// unless overridden.
#[test]
fn l2_already_gone_cloud_gone_blocker_strict_10m_freshness() {
    use crate::model::{
        BlockerKind, BlockerState::Satisfied, ConditionKind, LedgerState, NewBlocker,
        ObservedConfidence, ObservedState,
    };

    let seed_gone_with_cloud_blocker = |age_secs: i64| -> (World, ObjectId) {
        let w = World::new();
        let id = w.insert(
            "file",
            "/w/gone-fresh.txt",
            &[("path", "/w/gone-fresh.txt")],
            Status::Gone,
        );
        let at = crate::model::format_ts(
            crate::ports::Clock::now(&w.cw.clock)
                .checked_sub(jiff::SignedDuration::from_secs(age_secs))
                .unwrap(),
        );
        store::write(&*w.store, |tx| {
            let mut planes = crate::model::ObjectPlanes::for_initial_status(
                Status::Gone,
                "2026-01-01T00:00:00Z",
            );
            planes.observed_state = ObservedState::Absent;
            planes.observed_confidence = Some(ObservedConfidence::Verified);
            planes.ledger_state = LedgerState::None;
            tx.set_status(
                id,
                &crate::model::StatusUpdate {
                    status: Status::Gone,
                    reason: "verified gone".to_owned(),
                    needs_validation: false,
                    checked_at: "2026-01-01T00:00:00Z".to_owned(),
                    now: "2026-01-01T00:00:00Z".to_owned(),
                    planes,
                },
            )?;
            let b = tx.insert_blocker(
                id,
                &NewBlocker {
                    kind: BlockerKind::Checked,
                    condition: Some(ConditionKind::CloudGone),
                    reference: Some("gcp/p/r/t/api".to_owned()),
                    text: None,
                },
                None,
                "2026-01-01T00:00:00Z",
            )?;
            tx.record_evaluation(b, "true", Satisfied, &at)
        })
        .unwrap();
        (w, id)
    };

    // 1. 9 minutes old (< 600s): converges cleanly to `already-gone`.
    let (w_fresh, id_fresh) = seed_gone_with_cloud_blocker(9 * 60);
    let dry_r = w_fresh.clean(&[id_fresh], &dry()).unwrap();
    assert_eq!(dry_r.objects[0].outcome, "already-gone");
    assert!(dry_r.objects[0].error.is_none(), "{:?}", dry_r.objects[0]);
    let fp = dry_r.plan_fingerprint.as_deref().unwrap();
    let res = w_fresh
        .clean_with_expect_plan(
            &[id_fresh],
            &Flags {
                yes: true,
                ..Flags::default()
            },
            Some(fp),
        )
        .unwrap();
    assert_eq!(res.objects[0].outcome, "already-gone");
    assert_eq!(w_fresh.row(id_fresh).status, Status::Cleaned);
    assert_eq!(
        w_fresh.row(id_fresh).planes.ledger_state,
        LedgerState::Disposed
    );

    // 2. 11 minutes old (> 600s): refuses `BROT503:unevaluated-blocker`.
    let (w_stale, id_stale) = seed_gone_with_cloud_blocker(11 * 60);
    let dry_stale = w_stale.clean(&[id_stale], &dry()).unwrap();
    let stale_err = dry_stale.objects[0]
        .error
        .as_ref()
        .expect("11-min cloud-gone blocker must refuse");
    assert_eq!(stale_err.code, ErrorCode::NotCleanable);
    assert!(
        stale_err.message.contains("BROT503:unevaluated-blocker"),
        "{}",
        stale_err.message
    );
    let real_err = w_stale.clean(&[id_stale], &Flags::default()).unwrap_err();
    assert_eq!(real_err.code, ErrorCode::NotCleanable);
    assert_eq!(w_stale.row(id_stale).status, Status::Gone);
}

/// L2-CLEAN-PLAN (`already-gone` Entry Path A explicit blocker re-evaluation):
/// a stored `Satisfied` `object-cleaned` blocker referencing a dependency whose
/// close is `Unverified` (`Tri::FalseBecause`) MUST be re-evaluated, reopened,
/// and refuse convergence (`BROT503`).
#[test]
fn l2_already_gone_reopens_satisfied_blocker_with_unverified_close_dependency() {
    use crate::model::{
        BlockerKind, BlockerState, CloseMetadata, CloseVerification, ConditionKind, LedgerState,
        NewBlocker, ObservedConfidence, ObservedState,
    };

    let w = World::new();
    let dep = w.insert(
        "file",
        "/w/dep.txt",
        &[("path", "/w/dep.txt")],
        Status::Cleaned,
    );
    let target = w.insert(
        "file",
        "/w/target-gone.txt",
        &[("path", "/w/target-gone.txt")],
        Status::Gone,
    );
    let blocker_id = store::write(&*w.store, |tx| {
        // Mark `dep` as Disposed with Unverified close (`object_cleaned` -> Tri::FalseBecause).
        tx.set_close_metadata(
            dep,
            &CloseMetadata {
                verified: Some(CloseVerification::Unverified),
                rule: Some("X202".to_owned()),
                prior_status: Some(Status::Active),
                bypass: false,
            },
        )?;
        let mut target_planes =
            crate::model::ObjectPlanes::for_initial_status(Status::Gone, "2026-01-01T00:00:00Z");
        target_planes.observed_state = ObservedState::Absent;
        target_planes.observed_confidence = Some(ObservedConfidence::Verified);
        target_planes.ledger_state = LedgerState::None;
        tx.set_status(
            target,
            &crate::model::StatusUpdate {
                status: Status::Gone,
                reason: "verified gone".to_owned(),
                needs_validation: false,
                checked_at: "2026-01-01T00:00:00Z".to_owned(),
                now: "2026-01-01T00:00:00Z".to_owned(),
                planes: target_planes,
            },
        )?;
        let b = tx.insert_blocker(
            target,
            &NewBlocker {
                kind: BlockerKind::Checked,
                condition: Some(ConditionKind::ObjectCleaned),
                reference: Some(dep.to_string()),
                text: None,
            },
            None,
            "2026-01-01T00:00:00Z",
        )?;
        // Previously stored as `Satisfied`: Entry Path A MUST re-evaluate it!
        tx.record_evaluation(b, "true", BlockerState::Satisfied, "2026-01-01T00:00:00Z")?;
        Ok(b)
    })
    .unwrap();

    let err = w.clean(&[target], &Flags::default()).unwrap_err();
    assert_eq!(err.code, ErrorCode::NotCleanable, "{err:?}");
    assert!(
        err.message.contains("unresolved blocker"),
        "{}",
        err.message
    );
    assert_eq!(w.row(target).status, Status::Gone);
    let blockers = store::read(&*w.store, |r| r.blockers(Some(target))).unwrap();
    let b = blockers.into_iter().find(|x| x.id == blocker_id).unwrap();
    assert_eq!(
        b.state,
        BlockerState::Open,
        "stored Satisfied blocker must be reopened on unverified-close dependency"
    );
}

/// L2-CLEAN-PLAN (`already-gone` Entry Path B pending unverified close):
/// a live `Active` object carrying `Absent(Unverified)` + `LedgerState::None` +
/// `close.verified = Unverified` + `needs_validation = true` previews
/// `already-gone` read-only on `--dry-run` and converges via
/// `confirm_pending_close_tx` on real run, setting `close.verified = Verified`,
/// `needs_validation = false`, `status = Cleaned`, and logging
/// `confirmed_pending_close: true` + `plan_fingerprint`.
#[test]
fn l2_already_gone_pending_unverified_close_confirms_tx() {
    use crate::model::{
        CloseMetadata, CloseVerification, LedgerState, ObservedConfidence, ObservedState,
    };

    let w = World::new();
    let id = w.insert(
        "file",
        "/w/pending-close.txt",
        &[("path", "/w/pending-close.txt")],
        Status::Active,
    );
    store::write(&*w.store, |tx| {
        let mut planes =
            crate::model::ObjectPlanes::for_initial_status(Status::Active, "2026-01-01T00:00:00Z");
        planes.observed_state = ObservedState::Absent;
        planes.observed_confidence = Some(ObservedConfidence::Unverified);
        planes.ledger_state = LedgerState::None;
        tx.set_status(
            id,
            &crate::model::StatusUpdate {
                status: Status::Active,
                reason: "pending unverified hook close".to_owned(),
                needs_validation: true,
                checked_at: "2026-01-01T00:00:00Z".to_owned(),
                now: "2026-01-01T00:00:00Z".to_owned(),
                planes,
            },
        )?;
        tx.set_close_metadata(
            id,
            &CloseMetadata {
                verified: Some(CloseVerification::Unverified),
                rule: Some("X202".to_owned()),
                prior_status: Some(Status::Active),
                bypass: false,
            },
        )
    })
    .unwrap();
    assert!(w.row(id).is_pending_unverified_close());

    let snap_before = w.snapshot();
    let dry_r = w.clean(&[id], &dry()).unwrap();
    assert_eq!(dry_r.objects[0].outcome, "already-gone");
    assert!(dry_r.objects[0].error.is_none(), "{:?}", dry_r.objects[0]);
    assert_eq!(w.snapshot(), snap_before, "dry-run must be read-only");
    let fp = dry_r.plan_fingerprint.as_deref().unwrap().to_owned();

    let res = w
        .clean_with_expect_plan(
            &[id],
            &Flags {
                yes: true,
                ..Flags::default()
            },
            Some(&fp),
        )
        .unwrap();
    assert_eq!(res.objects[0].outcome, "already-gone");
    let row = w.row(id);
    assert_eq!(row.status, Status::Cleaned);
    assert_eq!(row.planes.ledger_state, LedgerState::Disposed);
    assert_eq!(row.planes.observed_state, ObservedState::Absent);
    assert_eq!(
        row.planes.observed_confidence,
        Some(ObservedConfidence::Verified)
    );
    assert_eq!(row.close.verified, Some(CloseVerification::Verified));
    assert!(!row.needs_validation);

    let actions = w.actions(id, Action::Clean);
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0]["outcome"], "already-gone");
    assert_eq!(actions[0]["confirmed_pending_close"], true);
    assert_eq!(actions[0]["plan_fingerprint"], fp);
    assert_eq!(actions[0]["caller"], "agent");
}

/// L2-CLEAN-PLAN (`--expect-plan` atomic zero-mutation drift guard): when a
/// cleanable target drifts into a Stage 2 stale-status condition (`BROT502`,
/// e.g. a verified `Gone` file reappears on disk) between `--dry-run` and
/// `--expect-plan <fp> --yes`, staging runs strictly read-only so `BROT509`
/// fires with ZERO store mutations (not even Stage 2 status correction writes).
#[test]
fn l2_expect_plan_drift_on_stage2_stale_status_writes_zero_store_mutations() {
    use crate::model::{LedgerState, ObservedConfidence, ObservedState};

    let w = World::new();
    let id = w.insert(
        "file",
        "/w/reappear-drift.txt",
        &[("path", "/w/reappear-drift.txt")],
        Status::Gone,
    );
    store::write(&*w.store, |tx| {
        let mut planes =
            crate::model::ObjectPlanes::for_initial_status(Status::Gone, "2026-01-01T00:00:00Z");
        planes.observed_state = ObservedState::Absent;
        planes.observed_confidence = Some(ObservedConfidence::Verified);
        planes.ledger_state = LedgerState::None;
        tx.set_status(
            id,
            &crate::model::StatusUpdate {
                status: Status::Gone,
                reason: "verified gone".to_owned(),
                needs_validation: false,
                checked_at: "2026-01-01T00:00:00Z".to_owned(),
                now: "2026-01-01T00:00:00Z".to_owned(),
                planes,
            },
        )
    })
    .unwrap();
    let dry_r = w.clean(&[id], &dry()).unwrap();
    assert_eq!(dry_r.objects[0].outcome, "already-gone");
    let fp = dry_r.plan_fingerprint.as_deref().unwrap().to_owned();

    // Target reappears on disk -> Stage 2 would normally write `Gone -> Active` (`BROT502`).
    w.cw.fs.file("/w/reappear-drift.txt");
    let snap_before = w.snapshot();

    let err = w
        .clean_with_expect_plan(
            &[id],
            &Flags {
                yes: true,
                ..Flags::default()
            },
            Some(&fp),
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::TargetChanged, "{err:?}");
    assert_eq!(
        w.snapshot(),
        snap_before,
        "BROT509 drift refusal must perform zero DB mutations"
    );
}

/// L2-CLEAN-PLAN (Review R1 Important #1): advancing the wall clock between
/// `--dry-run` and `--expect-plan <fp> --yes` must NOT cause a false `BROT509`
/// when `BROT503:unevaluated-blocker` is overridden (normal AND `already-gone`
/// paths), because `plan_fingerprint` binds stable blocker fields rather than
/// relative display age (`"11 min ago"` -> `"12 min ago"`).
#[test]
fn l2_unevaluated_blocker_fingerprint_stable_across_clock_ticks() {
    use crate::model::{
        BlockerKind, BlockerState::Satisfied, ConditionKind, LedgerState, NewBlocker,
        ObservedConfidence, ObservedState,
    };

    // 1. Active file with a stale (11-min-old) satisfied `cloud-gone` blocker.
    let w = World::new();
    w.cw.fs.write("/w/tick.txt", b"payload\n");
    let id = w.insert(
        "file",
        "/w/tick.txt",
        &[("path", "/w/tick.txt")],
        Status::Active,
    );
    let evaluated_at = crate::model::format_ts(
        crate::ports::Clock::now(&w.cw.clock)
            .checked_sub(jiff::SignedDuration::from_secs(11 * 60))
            .unwrap(),
    );
    store::write(&*w.store, |tx| {
        let b = tx.insert_blocker(
            id,
            &NewBlocker {
                kind: BlockerKind::Checked,
                condition: Some(ConditionKind::CloudGone),
                reference: Some("gcp/p/r/t/api".to_owned()),
                text: None,
            },
            None,
            "2026-01-01T00:00:00Z",
        )?;
        tx.record_evaluation(b, "true", Satisfied, &evaluated_at)
    })
    .unwrap();

    let ov = [RefusalKey::UnevaluatedBlocker];
    let dry_flags = Flags {
        overrides: ov.to_vec(),
        dry_run: true,
        ..Flags::default()
    };
    let dry_r = w.clean(&[id], &dry_flags).unwrap();
    assert_eq!(dry_r.objects[0].outcome, "planned");
    let fp = dry_r.plan_fingerprint.as_deref().unwrap().to_owned();

    // Advance the clock by 90 seconds so human display shifts "11 min ago" -> "12 min ago".
    w.cw.clock.advance(jiff::SignedDuration::from_secs(90));

    let exec_flags = Flags {
        overrides: ov.to_vec(),
        yes: true,
        ..Flags::default()
    };
    let res = w
        .clean_with_expect_plan(&[id], &exec_flags, Some(&fp))
        .unwrap();
    assert_eq!(res.objects[0].outcome, "quarantined");
    assert_eq!(res.plan_fingerprint.as_deref(), Some(fp.as_str()));

    // 2. Entry Path A `already-gone` file with stale (11-min-old) satisfied `cloud-gone` blocker.
    let w2 = World::new();
    let id2 = w2.insert(
        "file",
        "/w/tick-gone.txt",
        &[("path", "/w/tick-gone.txt")],
        Status::Gone,
    );
    let evaluated_at2 = crate::model::format_ts(
        crate::ports::Clock::now(&w2.cw.clock)
            .checked_sub(jiff::SignedDuration::from_secs(11 * 60))
            .unwrap(),
    );
    store::write(&*w2.store, |tx| {
        let mut planes =
            crate::model::ObjectPlanes::for_initial_status(Status::Gone, "2026-01-01T00:00:00Z");
        planes.observed_state = ObservedState::Absent;
        planes.observed_confidence = Some(ObservedConfidence::Verified);
        planes.ledger_state = LedgerState::None;
        tx.set_status(
            id2,
            &crate::model::StatusUpdate {
                status: Status::Gone,
                reason: "verified gone".to_owned(),
                needs_validation: false,
                checked_at: "2026-01-01T00:00:00Z".to_owned(),
                now: "2026-01-01T00:00:00Z".to_owned(),
                planes,
            },
        )?;
        let b = tx.insert_blocker(
            id2,
            &NewBlocker {
                kind: BlockerKind::Checked,
                condition: Some(ConditionKind::CloudGone),
                reference: Some("gcp/p/r/t/api2".to_owned()),
                text: None,
            },
            None,
            "2026-01-01T00:00:00Z",
        )?;
        tx.record_evaluation(b, "true", Satisfied, &evaluated_at2)
    })
    .unwrap();

    let dry_ag = w2.clean(&[id2], &dry_flags).unwrap();
    assert_eq!(dry_ag.objects[0].outcome, "already-gone");
    let fp_ag = dry_ag.plan_fingerprint.as_deref().unwrap().to_owned();
    w2.cw.clock.advance(jiff::SignedDuration::from_secs(90));
    let res_ag = w2
        .clean_with_expect_plan(&[id2], &exec_flags, Some(&fp_ag))
        .unwrap();
    assert_eq!(res_ag.objects[0].outcome, "already-gone");
    assert_eq!(w2.row(id2).status, Status::Cleaned);
}

/// L2-CLEAN-PLAN (Greptile P1 #1): at an interactive TTY under `confirm-batch`,
/// passing `--expect-plan <fp>` without `--yes` prompts ONCE for the whole
/// batch (never partially removing object 1 before asking about object 2).
#[test]
fn l2_confirm_batch_tty_with_expect_plan_prompts_once_and_declines_atomically() {
    use crate::config::CleanPolicy;

    let mut w = World::new();
    w.caller = Caller {
        session: None,
        source: Source::Human,
    };
    w.config.clean.policy = CleanPolicy::ConfirmBatch;
    w.cw.fs
        .write("/w/cb-a.txt", b"aaa\n")
        .write("/w/cb-b.txt", b"bbb\n");
    let a = w.insert(
        "file",
        "/w/cb-a.txt",
        &[("path", "/w/cb-a.txt")],
        Status::Active,
    );
    let b = w.insert(
        "file",
        "/w/cb-b.txt",
        &[("path", "/w/cb-b.txt")],
        Status::Active,
    );

    let dry_r = w.clean(&[a, b], &dry()).unwrap();
    let fp = dry_r.plan_fingerprint.as_deref().unwrap().to_owned();

    // 1. Declining the single batch prompt leaves BOTH objects untouched.
    *w.answer.lock().unwrap() = Some(false);
    let declined = w
        .clean_with_expect_plan(&[a, b], &tty(), Some(&fp))
        .unwrap();
    assert_eq!(w.prompts.lock().unwrap().len(), 1, "must prompt ONCE");
    assert_eq!(declined.objects[0].outcome, "refused");
    assert_eq!(declined.objects[1].outcome, "refused");
    assert_eq!(w.row(a).status, Status::Active);
    assert_eq!(w.row(b).status, Status::Active);

    // 2. Approving the single batch prompt cleans BOTH objects with 1 prompt.
    w.prompts.lock().unwrap().clear();
    *w.answer.lock().unwrap() = Some(true);
    let approved = w
        .clean_with_expect_plan(&[a, b], &tty(), Some(&fp))
        .unwrap();
    assert_eq!(w.prompts.lock().unwrap().len(), 1, "must prompt ONCE");
    assert_eq!(approved.objects[0].outcome, "quarantined");
    assert_eq!(approved.objects[1].outcome, "quarantined");
}

/// L2-CLEAN-PLAN (Greptile P1 #2): in a multi-object `--dry-run`, a directory
/// holding a separately registered child object (`contained::find` returning
/// `BROT503`) records a `stage-6` pre-gate refusal on that directory and keeps
/// previewing the remaining targets instead of aborting the entire batch.
#[test]
fn l2_dry_run_contained_child_refusal_does_not_abort_batch_preview() {
    let w = World::new();
    w.cw.fs.write("/w/independent.txt", b"ok\n");
    let dir_id = w.insert(
        "directory",
        "/w/tree",
        &[("path", "/w/tree")],
        Status::Active,
    );
    // Register child file inside `/w/tree` as a separate object -> `contained::find` refuses `BROT503`.
    let _child_id = w.insert(
        "file",
        "/w/tree/a",
        &[("path", "/w/tree/a")],
        Status::Active,
    );
    let other_id = w.insert(
        "file",
        "/w/independent.txt",
        &[("path", "/w/independent.txt")],
        Status::Active,
    );

    let rep = w.clean(&[dir_id, other_id], &dry()).unwrap();
    assert!(rep.plan_fingerprint.is_some());
    assert_eq!(rep.objects.len(), 2, "{rep:?}");
    assert_eq!(rep.objects[0].id, dir_id);
    assert_eq!(rep.objects[0].outcome, "refused");
    assert!(
        rep.objects[0]
            .pre_gate_refusals
            .iter()
            .any(|p| p.stage == "stage-6" && p.code == "BROT503"),
        "{:?}",
        rep.objects[0]
    );
    assert_eq!(rep.objects[1].id, other_id);
    assert_eq!(rep.objects[1].outcome, "planned");
}

/// R1-ADVERSARIAL (Critical): Entry Path B (`already-gone`) on a `Status::Blocked`
/// object whose checked blocker evaluates `Tri::True` (`open == 0`) AND whose target
/// is absent must NOT return stale `Status::Blocked` (which wedged both `--dry-run`
/// and real `object clean` in `BROT503`).
#[test]
fn r1_already_gone_entry_path_b_unblocks_and_converges_blocked_absent_target() {
    let w = World::new();
    // Neither the target nor the `path-absent` blocker's path exists on disk.
    let id = w.insert(
        "file",
        "/w/vanished.txt",
        &[("path", "/w/vanished.txt")],
        Status::Active,
    );
    store::write(&*w.store, |tx| {
        tx.insert_blocker(
            id,
            &crate::model::NewBlocker {
                kind: crate::model::BlockerKind::Checked,
                condition: Some(crate::model::ConditionKind::PathAbsent),
                reference: Some("/w/dep-already-gone.txt".to_owned()),
                text: Some("wait for dep to vanish".to_owned()),
            },
            None,
            "2026-12-20T00:00:00Z",
        )?;
        tx.set_status(
            id,
            &crate::model::StatusUpdate {
                status: Status::Blocked,
                reason: "1 open blocker(s)".to_owned(),
                needs_validation: false,
                checked_at: "2026-12-20T00:00:00Z".to_owned(),
                now: "2026-12-20T00:00:00Z".to_owned(),
                planes: crate::model::ObjectPlanes::ephemeral_unknown(),
            },
        )
    })
    .unwrap();
    assert_eq!(w.row(id).status, Status::Blocked);

    // 1. `--dry-run` previews `already-gone` (never false BROT503).
    let dry_rep = w.clean(&[id], &dry()).unwrap();
    assert_eq!(dry_rep.objects[0].outcome, "already-gone", "{dry_rep:?}");
    assert!(dry_rep.objects[0].error.is_none(), "{dry_rep:?}");
    let fp = dry_rep.plan_fingerprint.as_deref().unwrap().to_owned();

    // 2. Real clean converges to `Cleaned` (`Disposed`) and persists satisfied blocker.
    let flags = Flags {
        yes: true,
        ..Flags::default()
    };
    let real_rep = w.clean_with_expect_plan(&[id], &flags, Some(&fp)).unwrap();
    assert_eq!(real_rep.objects[0].outcome, "already-gone", "{real_rep:?}");
    let after = w.row(id);
    assert_eq!(after.status, Status::Cleaned);
    assert_eq!(
        after.planes.ledger_state,
        crate::model::LedgerState::Disposed
    );
}

/// R1-ADVERSARIAL: cleaning a merged/closed `is_pending_unverified_close()` PR
/// (even with an unrelated `--override` such as `BROT503:unevaluated-blocker`)
/// must route through `confirm_pending_close_tx` so `close_rule` / `close_bypass`
/// survive, `close_verified` becomes `verified`, `observed_confidence` becomes
/// `verified`, `needs_validation` clears, and `object-cleaned` returns `Tri::True`.
#[test]
fn r1_verified_absent_pr_clean_confirms_pending_unverified_close_even_with_override() {
    let mut w = World::new();
    w.caller = Caller {
        session: None,
        source: Source::Human,
    };
    let pr_url = "https://github.com/o/r/pull/42";
    w.cw.forge_effects.pr(pr_url, crate::ports::PrState::Merged);
    let pr_id = store::write(&*w.store, |tx| {
        let id = tx.insert_object(&NewObject {
            type_key: "pr".to_owned(),
            subtype: None,
            locator_key: format!("pr:{pr_url}"),
            locator_json: serde_json::json!({"url": pr_url}).to_string(),
            status: Status::Active,
            needs_validation: true,
            status_reason: "auto-closed by hook (X201)".to_owned(),
            now: "2026-12-20T00:00:00Z".to_owned(),
            planes: crate::model::ObjectPlanes {
                intent: crate::model::Intent::Ephemeral,
                observed_state: crate::model::ObservedState::Absent,
                observed_confidence: Some(crate::model::ObservedConfidence::Unverified),
                observed_fingerprint: None,
                observed_reason: Some("auto-closed by hook (X201)".to_owned()),
                observed_at: Some("2026-12-20T00:00:00Z".to_owned()),
                ledger_state: crate::model::LedgerState::None,
            },
        })?;
        tx.set_provenance(
            id,
            &crate::model::ObjectProvenance {
                validation_reason: Some(crate::model::ValidationReason::HookCapture),
                ..crate::model::ObjectProvenance::NONE
            },
        )?;
        tx.set_close_metadata(
            id,
            &crate::model::CloseMetadata {
                verified: Some(crate::model::CloseVerification::Unverified),
                rule: Some("X201".to_owned()),
                prior_status: Some(Status::Keep),
                bypass: true,
            },
        )?;
        // Add an unevaluated `cloud-gone` blocker (`Satisfied` 15 min ago -> stale > 10m
        // so `--override BROT503:unevaluated-blocker` is exercised alongside PR MarkOnly).
        let bid = tx.insert_blocker(
            id,
            &crate::model::NewBlocker {
                kind: crate::model::BlockerKind::Checked,
                condition: Some(crate::model::ConditionKind::CloudGone),
                reference: Some("cloud:aws:s3:bucket/key".to_owned()),
                text: Some("wait for bucket".to_owned()),
            },
            None,
            "2026-12-19T23:00:00Z",
        )?;
        tx.record_evaluation(
            bid,
            "true",
            crate::model::BlockerState::Satisfied,
            "2026-12-19T23:00:00Z",
        )?;
        Ok(id)
    })
    .unwrap();
    assert!(w.row(pr_id).needs_validation);

    let flags = Flags {
        yes: true,
        overrides: vec![crate::clean::RefusalKey::UnevaluatedBlocker],
        ..Flags::default()
    };
    let rep = w.clean(&[pr_id], &flags).unwrap();
    assert_eq!(rep.objects[0].outcome, "cleaned", "{rep:?}");

    let after = w.row(pr_id);
    assert_eq!(after.status, Status::Cleaned);
    assert!(
        !after.needs_validation,
        "confirm_pending_close_tx must clear needs_validation"
    );
    assert_eq!(
        after.planes.ledger_state,
        crate::model::LedgerState::Disposed
    );
    assert_eq!(
        after.planes.observed_state,
        crate::model::ObservedState::Absent
    );
    assert_eq!(
        after.planes.observed_confidence,
        Some(crate::model::ObservedConfidence::Verified)
    );
    assert_eq!(
        after.close.verified,
        Some(crate::model::CloseVerification::Verified)
    );
    assert_eq!(after.close.rule.as_deref(), Some("X201"));
    assert!(after.close.bypass);
    assert!(!after.needs_close_verification());
    let tri = store::read(&*w.store, |r| {
        crate::service::evaluate::object_cleaned(r, Some(&pr_id.to_string()))
    })
    .unwrap();
    assert_eq!(tri, crate::types::Tri::True);
}

#[test]
fn targeted_agent_cannot_clean_another_sessions_validated_file() {
    use crate::context::SessionRef;
    use crate::model::Harness;
    use crate::service::RegisterRequest;

    let mut world = World::new();
    let session = |name: &str| Caller {
        session: Some(SessionRef::from_harness(Harness::ClaudeCode, name)),
        source: Source::Agent,
    };
    let register = |caller: &Caller, p: &str| {
        world
            .svc()
            .register(
                caller,
                &RegisterRequest {
                    type_key: "file".to_owned(),
                    raw: RawLocator::new(p, "/w"),
                    origin: "test".to_owned(),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .unwrap()
            .object
            .id
    };
    let owner = session("fixture-owner");
    let worker = session("fixture-worker");
    let id = register(&owner, "/w/tree/a");
    world.cw.fs.file("/w/tree/other");
    let _ = register(&worker, "/w/tree/other");
    let has_authority = |caller: &Caller| {
        crate::service::scope::caller_has_disposal_authority(
            &world.svc(),
            caller,
            false,
            id,
            &world.live,
            &world.config,
        )
        .unwrap()
    };
    assert!(has_authority(&owner));
    assert!(!has_authority(&worker));
    assert!(!world.row(id).needs_validation);
    world.caller = worker;
    for flags in [dry(), Flags::default()] {
        let result = world.clean_one(id, &flags);
        match result {
            Ok(preview) if flags.dry_run => assert_eq!(preview.outcome, "refused"),
            Err(e) => assert_eq!(e.code, ErrorCode::TrustRefused),
            other => panic!("unexpected cleanup: {other:?}"),
        }
    }
    assert_ne!(world.row(id).status, Status::Quarantined);
}

fn add_owner(store: &InMemoryStore, id: ObjectId) {
    use crate::model::{Harness, StartSource};
    store::write(store, |tx| {
        let now = "2026-01-01T00:00:02Z";
        let other = tx.insert_session(
            &Harness::ClaudeCode.slug(),
            "other",
            StartSource::Unknown,
            now,
        )?;
        tx.insert_registration(
            id,
            Some(other),
            Source::Agent,
            "concurrent registration",
            now,
        )?;
        Ok(())
    })
    .unwrap();
}

#[test]
fn a_registration_racing_the_claim_or_effect_stops_targeted_cleanup() {
    for point in [
        Checkpoint::AfterLock,
        Checkpoint::AfterClaim,
        Checkpoint::AfterReverify,
    ] {
        let w = World::new();
        let id = w.scripted(Status::Active);
        w.at(point, move |store| add_owner(store, id));
        let e = w.clean_one(id, &Flags::default()).unwrap_err();
        assert_eq!(e.code, ErrorCode::TargetChanged, "{point:?}");
        assert_eq!(w.row(id).status, Status::Active);
        assert_eq!(w.script().executed, 0);
        assert_eq!(w.claims(), 0);
    }
}

#[test]
fn targeted_clean_checks_the_same_path_peer_too() {
    let w = World::new();
    let id = w.scripted(Status::Active);
    let peer = w.insert(
        "directory",
        "/w/tree",
        &[("path", "/w/tree")],
        Status::Active,
    );
    w.plan_with_root(Effect::MarkOnly, false);
    add_owner(&w.store, peer);
    let preview = w.clean_one(id, &dry()).unwrap();
    assert_eq!(preview.code, Some("BROT402"));
    let error = w.clean_one(id, &Flags::default()).unwrap_err();
    assert_eq!(error.code, ErrorCode::TrustRefused);
    assert!(error.message.contains(&peer.to_string()));
    assert_eq!(w.row(peer).status, Status::Active);
    assert_eq!(w.row(id).status, Status::Active);
    assert_eq!(w.script().executed, 0);
}

#[test]
fn a_returning_owner_can_clean_after_the_resume_hook_was_missed() {
    use crate::context::SessionRef;
    use crate::model::{Harness, Liveness};
    let mut w = World::new();
    let id = w.scripted(Status::Active);
    add_owner(&w.store, id);
    w.caller = Caller {
        session: Some(SessionRef::from_harness(Harness::ClaudeCode, "other")),
        source: Source::Agent,
    };
    store::write(&*w.store, |tx| {
        let s = tx.registrations(id)?[0].session_id.unwrap();
        tx.set_session_liveness(s, Liveness::PresumedDead, "2026-01-01T00:00:03Z")
    })
    .unwrap();
    w.clean_one(id, &Flags::default()).unwrap();
    assert_eq!(w.script().executed, 1);
    assert_eq!(w.claims(), 0);
}

#[test]
fn a_human_registration_with_no_session_is_not_a_free_target() {
    use crate::context::SessionRef;
    use crate::model::Harness;
    use crate::service::RegisterRequest;
    let mut w = World::new();
    let owner = Caller {
        session: None,
        source: Source::Human,
    };
    let worker = Caller {
        session: Some(SessionRef::from_harness(Harness::Codex, "agent")),
        source: Source::Agent,
    };
    let register = RegisterRequest {
        type_key: "file".to_owned(),
        raw: RawLocator::new("/w/tree/a", "/w"),
        origin: "terminal".to_owned(),
        note: None,
        blockers: Vec::new(),
    };
    let id = w.svc().register(&owner, &register).unwrap().object.id;
    w.caller = worker.clone();
    // A capture is still recorded. It cannot silently turn a terminal
    // user's existing object into an agent's disposal target.
    let hook = Caller {
        source: Source::Hook,
        ..worker.clone()
    };
    assert_eq!(w.svc().register(&hook, &register).unwrap().object.id, id);
    let seen = w
        .svc()
        .handoff_list(&worker, &[id], crate::config::Ownership::Balanced)
        .unwrap();
    assert!(!seen[0].owned);
    assert!(!seen[0].can_delegate);
    assert_eq!(
        w.clean_one(id, &Flags::default()).unwrap_err().code,
        ErrorCode::TrustRefused
    );
    assert_eq!(
        w.svc().register(&worker, &register).unwrap_err().code,
        ErrorCode::TrustRefused
    );
    assert_eq!(
        w.svc().object_adopt(&worker, id).unwrap_err().code,
        ErrorCode::TrustRefused
    );
    use crate::service::BlockerSpec;
    assert_eq!(
        w.svc()
            .object_validate(&worker, id, false)
            .unwrap_err()
            .code,
        ErrorCode::TrustRefused
    );
    assert_eq!(
        w.svc()
            .object_mark_cleaned(&worker, id, None, crate::service::NO_CHECKS)
            .unwrap_err()
            .code,
        ErrorCode::TrustRefused
    );
    for spec in [
        BlockerSpec::Agent {
            text: "in use".to_owned(),
            reference: None,
        },
        BlockerSpec::Checked {
            condition: crate::model::ConditionKind::PathAbsent,
            reference: "/w/tree/a".to_owned(),
            base: None,
        },
    ] {
        let hold = w.svc().blocker_add(&owner, id, &spec, None).unwrap();
        assert_eq!(
            w.svc()
                .blocker_resolve(&worker, hold.id, None)
                .unwrap_err()
                .code,
            ErrorCode::TrustRefused
        );
        w.svc().blocker_resolve(&owner, hold.id, None).unwrap();
    }
    w.svc().object_update(&owner, id, Status::Keep).unwrap();
    assert_eq!(
        w.svc()
            .object_update(&worker, id, Status::Active)
            .unwrap_err()
            .code,
        ErrorCode::TrustRefused
    );
    w.svc().object_update(&owner, id, Status::Active).unwrap();
    w.caller = Caller {
        session: None,
        source: Source::Unattributed,
    };
    assert_eq!(
        w.clean_one(id, &Flags::default()).unwrap_err().code,
        ErrorCode::TrustRefused
    );
    w.caller = owner;
    assert_ne!(w.clean_one(id, &dry()).unwrap().code, Some("BROT402"));
    let approved = Caller {
        source: Source::AgentRequested,
        ..worker.clone()
    };
    w.svc().object_adopt(&approved, id).unwrap();
    let adopted = w
        .svc()
        .handoff_list(&worker, &[id], crate::config::Ownership::Balanced)
        .unwrap();
    assert!(adopted[0].owned && adopted[0].can_delegate);
}
