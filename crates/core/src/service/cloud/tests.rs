//! P06-TS01, TS02 (the service half), TS04: cloud commands against the
//! fakes.

use std::path::PathBuf;
use std::time::Duration;

use crate::cloud::CommandsUpdate;
use crate::context::{Caller, SessionRef};
use crate::error::{BrotError, ErrorCode};
use crate::fakes::{FakeCommand, FakeForge, FakeFs, FakeGit, FakeLiveness, FixedClock};
use crate::model::{Action, BlockerState, ConditionKind, Harness, ObjectId, Source, Status};
use crate::ports::{CommandExit, Ports};
use crate::service::{
    BlockerSpec, Checks, DatabaseCheck, DoctorCoreRequest, HostFacts, REFRESH_SKIPS_CHECKS,
    RegisterRequest, SchemaCheck, SchemaState, Scope, Services, Verified,
};
use crate::store::{self, InMemoryStore};
use crate::types::{RawLocator, TypeRegistry, builtin_registry};

const API: &str = "gcp/my-proj/us-central1/run.service/api";

struct World {
    store: InMemoryStore,
    types: TypeRegistry,
    fs: FakeFs,
    git: FakeGit,
    clock: FixedClock,
    host: HostFacts,
    command: FakeCommand,
    notices: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    sink: Box<dyn Fn(&str)>,
    /// The clean pipeline's ports (`object clean`, P05).
    cw: crate::types::contract::ContractWorld,
}

impl World {
    fn new() -> Self {
        let fs = FakeFs::new();
        fs.dir("/w");
        let notices = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        Self {
            store: InMemoryStore::new(),
            types: builtin_registry(),
            fs,
            git: FakeGit::new(),
            clock: FixedClock::default_start(),
            host: HostFacts {
                hostname: "host-a".to_owned(),
                os_user: "s".to_owned(),
                brot_version: "0.6.0".to_owned(),
            },
            command: FakeCommand::new(),
            notices: std::sync::Arc::clone(&notices),
            sink: Box::new(move |l| notices.lock().unwrap().push(l.to_owned())),
            cw: crate::types::contract::ContractWorld::default(),
        }
    }

    fn svc(&self) -> Services<'_> {
        Services {
            store: &self.store,
            types: &self.types,
            ports: Ports {
                fs: &self.fs,
                git: &self.git,
            },
            clock: &self.clock,
            host: &self.host,
        }
    }

    /// `object clean <id>` through the P05 pipeline, as a human with no
    /// terminal; a print-only plan never prompts.
    fn clean_with(&self, id: ObjectId, dry_run: bool) -> Result<Printed, BrotError> {
        let ports = self.cw.clean_ports();
        let config = crate::config::Config::default();
        let (forge, live) = (FakeForge::new(), FakeLiveness::new());
        let report = self.svc().object_clean(
            &human(),
            &crate::service::CleanRequest {
                ids: &[id],
                mode: None,
                dry_run,
                force: false,
                force_agent: false,
                overrides: &[],
                reason: None,
                yes: false,
                expect_plan: None,
                fail_fast: false,
                no_input: false,
                stdin_tty: false,
                config: &config,
                confirm: &|_| panic!("a print-only plan never prompts"),
                forge: &forge,
                liveness: &live,
                caller_cwd: None,
                from_sweep: false,
                sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                human_tty_session_target: false,
            },
            &ports,
        )?;
        let r = &report.objects[0];
        if let Some(e) = &r.error {
            return Err(e.clone());
        }
        let plan = r.plan.clone().expect("a plan");
        let e = &plan.effects[0];
        let src = plan.command_source.clone().expect("who set it");
        Ok(Printed {
            outcome: r.outcome.clone(),
            command: e["command"].as_str().map(str::to_owned),
            argv: serde_json::from_value(e["argv"].clone()).unwrap(),
            then: e["then"].as_str().unwrap().to_owned(),
            set_by: src.set_by,
            earlier_human_set_by: src.earlier_human_set_by,
            lines: crate::clean::plan_view::lines(&plan),
            not_evaluated: plan.not_evaluated,
        })
    }

    fn clean(&self, id: ObjectId) -> Result<Printed, BrotError> {
        self.clean_with(id, false)
    }

    fn run(&self) -> Checks<'_> {
        Checks::Run(&self.command, &*self.sink)
    }

    fn actions(&self) -> usize {
        store::read(&self.store, |r| r.actions(None)).unwrap().len()
    }

    fn objects(&self) -> usize {
        store::read(&self.store, |r| r.objects(None)).unwrap().len()
    }

    fn check_runs(&self, id: ObjectId) -> Vec<serde_json::Value> {
        store::read(&self.store, |r| r.actions(Some(id)))
            .unwrap()
            .into_iter()
            .filter(|a| a.action == Action::CheckRun)
            .map(|a| serde_json::from_str(&a.detail).unwrap())
            .collect()
    }

    fn status(&self, id: ObjectId) -> Status {
        store::read(&self.store, |r| r.object(id))
            .unwrap()
            .unwrap()
            .status
    }

    /// Register `locator` as a cloud object, as a human, with a delete
    /// command and the given check command.
    fn cloud(&self, locator: &str, check: Option<&[&str]>) -> ObjectId {
        self.svc()
            .register_with(&human(), &cloud_req(locator), &update(true, check, None))
            .unwrap()
            .object
            .id
    }

    /// A human sets the check command and explicitly entrusts this
    /// object to the agent. Command provenance must survive adoption.
    fn agent_cloud(&self, locator: &str, check: Option<&[&str]>) -> ObjectId {
        let id = self.cloud(locator, check);
        let approved = Caller {
            source: Source::AgentRequested,
            ..agent()
        };
        self.svc().object_adopt(&approved, id).unwrap();
        id
    }
}

/// What `object clean` printed for a cloud object.
#[derive(Debug)]
struct Printed {
    outcome: String,
    command: Option<String>,
    argv: Vec<String>,
    then: String,
    set_by: Option<crate::service::SetBy>,
    earlier_human_set_by: Option<crate::service::SetBy>,
    lines: Vec<String>,
    not_evaluated: Vec<crate::clean::plan_view::NotEvaluated>,
}

fn argv(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_owned()).collect()
}

fn update(delete: bool, check: Option<&[&str]>, timeout_ms: Option<i64>) -> CommandsUpdate {
    CommandsUpdate {
        delete_command: delete.then(|| {
            argv(&[
                "gcloud",
                "run",
                "services",
                "delete",
                "api",
                "--project",
                "my-proj",
                "--region",
                "us-central1",
            ])
        }),
        check_command: check.map(argv),
        check_timeout_ms: timeout_ms,
    }
}

fn cloud_req(locator: &str) -> RegisterRequest {
    RegisterRequest {
        type_key: "cloud".to_owned(),
        raw: RawLocator::new(locator, PathBuf::from("/w")),
        origin: "argv:test".to_owned(),
        note: None,
        blockers: Vec::new(),
    }
}

fn human() -> Caller {
    Caller {
        session: None,
        source: Source::Human,
    }
}

fn agent() -> Caller {
    Caller {
        session: Some(SessionRef::from_harness(Harness::ClaudeCode, "s-1")),
        source: Source::Agent,
    }
}

fn not_human() -> Vec<Caller> {
    [
        Source::Agent,
        Source::AgentRequested,
        Source::Hook,
        Source::Unattributed,
    ]
    .into_iter()
    .map(|source| Caller {
        session: None,
        source,
    })
    .collect()
}

const CHECK: &[&str] = &["/opt/stub/check-api", "a b;c|$(d)"];

/// P06-TS01: only a `human` sets a check command, at registration; every
/// other trust level gets `BROT402` and nothing is written.
#[test]
fn only_a_human_sets_a_check_command_at_registration() {
    let w = World::new();
    for caller in not_human() {
        for u in [
            update(true, Some(CHECK), None),
            CommandsUpdate {
                check_timeout_ms: Some(5000),
                ..update(true, Some(CHECK), None)
            },
        ] {
            let e = w
                .svc()
                .register_with(&caller, &cloud_req(API), &u)
                .unwrap_err();
            assert_eq!(e.code, ErrorCode::TrustRefused, "{:?}", caller.source);
            assert_eq!(e.code.exit().code(), 4);
        }
    }
    assert_eq!((w.objects(), w.actions()), (0, 0), "nothing was written");
    let id = w.cloud(API, Some(CHECK));
    let view = w.svc().object_view(id).unwrap();
    assert_eq!(view.check_command, Some(argv(CHECK)));
    assert_eq!(view.delete_command.unwrap()[0], "gcloud");
}

/// Final review W5: an unattributed or hook caller refused a new cloud
/// object is pointed at a route that can work. A check command needs a
/// human at a terminal, so `--session` cannot help there.
#[test]
fn cloud_refusal_hint_names_a_route_that_can_work() {
    let w = World::new();
    for source in [Source::Unattributed, Source::Hook] {
        let caller = Caller {
            session: None,
            source,
        };
        let e = w
            .svc()
            .register_with(&caller, &cloud_req(API), &update(true, Some(CHECK), None))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::TrustRefused, "{source:?}");
        assert_eq!(
            e.hint.as_deref(),
            Some("run the command yourself in a terminal, without --session"),
            "{source:?}"
        );
        let e = w
            .svc()
            .register_with(&caller, &cloud_req(API), &update(true, None, None))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::TrustRefused, "{source:?}");
        assert_eq!(
            e.hint.as_deref(),
            Some(
                "register it from an agent session or a terminal, or pass --session <id> of a \
                 live session (see 'brot session list')"
            ),
            "{source:?}"
        );
    }
}

/// P06-TS01: changing a check command, by re-registering or by `object
/// update`, is human-only too; re-registering without one keeps it.
#[test]
fn only_a_human_changes_a_check_command() {
    let w = World::new();
    let id = w.cloud(API, Some(CHECK));
    let before = w.actions();
    for caller in not_human() {
        let e = w
            .svc()
            .register_with(
                &caller,
                &cloud_req(API),
                &update(false, Some(&["other"]), None),
            )
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::TrustRefused);
        for u in [
            update(false, Some(&["other"]), None),
            update(false, None, Some(1000)),
        ] {
            let e = w.svc().object_update_commands(&caller, id, &u).unwrap_err();
            assert_eq!(e.code, ErrorCode::TrustRefused, "{:?}", caller.source);
        }
    }
    assert_eq!(w.actions(), before, "no refused call wrote anything");

    // An agent may re-register it, and set the delete command, without
    // touching the check command.
    w.svc()
        .register_with(&agent(), &cloud_req(API), &CommandsUpdate::default())
        .unwrap();
    w.svc()
        .object_update_commands(
            &agent(),
            id,
            &CommandsUpdate {
                delete_command: Some(argv(&["gcloud", "delete", "x"])),
                ..CommandsUpdate::default()
            },
        )
        .unwrap();
    let view = w.svc().object_view(id).unwrap();
    assert_eq!(view.check_command, Some(argv(CHECK)), "kept");
    assert_eq!(view.delete_command, Some(argv(&["gcloud", "delete", "x"])));

    w.svc()
        .object_update_commands(
            &human(),
            id,
            &update(false, Some(&["/opt/stub/new"]), Some(2500)),
        )
        .unwrap();
    let view = w.svc().object_view(id).unwrap();
    assert_eq!(view.check_command, Some(argv(&["/opt/stub/new"])));
    assert_eq!(view.check_timeout_ms, Some(2500));
    let last = view.history.last().unwrap();
    assert_eq!(last.action, Action::Update);
    assert_eq!(
        last.detail["check_command"],
        serde_json::json!(["/opt/stub/new"])
    );
}

/// The delete command needs an explicit caller; commands fit only cloud
/// objects; a new cloud object needs a delete command; a timeout needs a
/// check command.
#[test]
fn command_rules_for_delete_commands_types_and_timeouts() {
    let w = World::new();
    let unattributed = Caller {
        session: None,
        source: Source::Unattributed,
    };
    let e = w
        .svc()
        .register_with(&unattributed, &cloud_req(API), &update(true, None, None))
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::TrustRefused);
    let e = w
        .svc()
        .register_with(&agent(), &cloud_req(API), &CommandsUpdate::default())
        .unwrap_err();
    assert_eq!(
        e.code,
        ErrorCode::Usage,
        "a new cloud object needs a delete command"
    );
    let e = w
        .svc()
        .register_with(&human(), &cloud_req(API), &update(true, None, Some(1000)))
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Usage, "a timeout needs a check command");
    w.fs.file("/w/f");
    let mut file = cloud_req("/w/f");
    file.type_key = "file".to_owned();
    let e = w
        .svc()
        .register_with(&human(), &file, &update(true, None, None))
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Usage);
    assert_eq!((w.objects(), w.actions()), (0, 0));
    let id = w
        .svc()
        .register_with(&agent(), &cloud_req(API), &update(true, None, None))
        .unwrap()
        .object
        .id;
    let file = w.svc().register(&agent(), &file).unwrap().object.id;
    let e = w
        .svc()
        .object_update_commands(&human(), file, &update(true, None, None))
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Usage);
    assert!(w.svc().object_view(id).unwrap().check_command.is_none());
}

/// P06-TS02 (service half): mark-cleaned runs the check command first,
/// with its argv exactly as stored and its timeout; exit 0 refuses with
/// the run recorded, 1 cleans as verified, anything else cleans as
/// unverifiable.
#[test]
fn mark_cleaned_runs_the_check_command_first() {
    let w = World::new();
    let cases = [
        (CommandExit::Code(0), None),
        (CommandExit::Code(1), Some(Verified::Gone)),
        (CommandExit::Code(2), Some(Verified::Unverifiable)),
        (CommandExit::TimedOut, Some(Verified::Unverifiable)),
    ];
    for (n, (exit, verified)) in cases.into_iter().enumerate() {
        let program = format!("/opt/stub/check-{n}");
        w.command.answer(&program, exit.clone());
        let id = w.agent_cloud(&format!("gcp/p/r/t/x{n}"), Some(&[&program, "a b;c|$(d)"]));
        let result = w.svc().object_mark_cleaned(&agent(), id, None, w.run());
        let runs = w.check_runs(id);
        assert_eq!(runs.len(), 1, "{exit:?}: one check-run");
        assert_eq!(runs[0]["argv"], serde_json::json!([program, "a b;c|$(d)"]));
        assert_eq!(runs[0]["purpose"], "mark-cleaned");
        match verified {
            None => {
                let e = result.unwrap_err();
                assert_eq!(e.code, ErrorCode::NotCleanable);
                assert_eq!(w.status(id), Status::Active, "unchanged");
                assert_eq!(runs[0]["result"], "exists");
            }
            Some(v) => {
                let m = result.unwrap();
                assert_eq!(m.verified, v, "{exit:?}");
                assert_eq!(m.object.status, Status::Cleaned);
            }
        }
    }
    assert_eq!(w.command.timeouts(), vec![Duration::from_secs(30); 4]);
    assert_eq!(
        w.command.calls()[0],
        argv(&["/opt/stub/check-0", "a b;c|$(d)"])
    );
}

/// An unknown calling session fails before the check command runs, since
/// every run is logged under its caller (FR-CLOUD-7f).
#[test]
fn mark_cleaned_resolves_the_caller_before_running_anything() {
    let w = World::new();
    w.command.answer("/opt/stub/check", CommandExit::Code(1));
    let id = w.cloud(API, Some(&["/opt/stub/check"]));
    let ghost = Caller {
        session: Some(SessionRef::Id(crate::model::SessionId(999))),
        source: Source::Agent,
    };
    let e = w
        .svc()
        .object_mark_cleaned(&ghost, id, None, w.run())
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound);
    assert!(w.command.calls().is_empty(), "nothing ran");
    assert!(w.check_runs(id).is_empty());
}

#[test]
fn mark_cleaned_without_a_check_command_is_unverifiable_and_runs_nothing() {
    let w = World::new();
    let id = w.agent_cloud(API, None);
    let m = w
        .svc()
        .object_mark_cleaned(&agent(), id, None, w.run())
        .unwrap();
    assert_eq!(m.verified, Verified::Unverifiable);
    assert!(w.command.calls().is_empty());
    // A pinned object is refused before its check command could run.
    let pinned = w.cloud("gcp/p/r/t/pinned", Some(&["/opt/stub/check"]));
    w.svc()
        .object_update(&human(), pinned, Status::Keep)
        .unwrap();
    let e = w
        .svc()
        .object_mark_cleaned(&agent(), pinned, None, w.run())
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotCleanable);
    assert!(w.command.calls().is_empty());
}

fn block_on_cloud(w: &World, blocked: ObjectId, reference: &str) {
    w.svc()
        .blocker_add(
            &agent(),
            blocked,
            &BlockerSpec::Checked {
                condition: ConditionKind::CloudGone,
                reference: reference.to_owned(),
                base: None,
            },
            None,
        )
        .unwrap();
}

/// `cloud-gone` runs the check command once per call, for objects in the
/// evaluated scope only; the session-start refresh runs none and leaves
/// the blockers as they are.
#[test]
fn cloud_gone_runs_the_check_command_only_in_scope() {
    let w = World::new();
    w.command.answer("/opt/stub/check", CommandExit::Code(1));
    let api = w.cloud(API, Some(&["/opt/stub/check", "api"]));
    let other = w.cloud("gcp/p/r/t/other", Some(&["/opt/stub/check", "other"]));
    block_on_cloud(&w, api, API);
    block_on_cloud(&w, api, API);
    block_on_cloud(&w, other, API);

    // The refresh: nothing runs, nothing is recorded.
    let (out, left) = w
        .svc()
        .blocker_refresh(
            &agent(),
            Scope::All,
            &FakeForge::new(),
            Checks::Skip(REFRESH_SKIPS_CHECKS),
        )
        .unwrap();
    assert!(out.is_empty() && left == 0);
    assert!(w.command.calls().is_empty());

    let out = w
        .svc()
        .blocker_evaluate(&agent(), Scope::All, &FakeForge::new(), w.run())
        .unwrap();
    assert_eq!(out.len(), 3);
    assert!(out.iter().all(|e| e.result == "true" && e.changed));
    assert_eq!(
        w.command.calls(),
        vec![argv(&["/opt/stub/check", "api"])],
        "once"
    );
    assert_eq!(w.check_runs(api).len(), 1);
    assert!(
        out.iter()
            .all(|e| e.blocker.state == BlockerState::Satisfied)
    );

    // An object outside the evaluated scope is never checked.
    let w = World::new();
    w.command.answer("/opt/stub/check", CommandExit::Code(1));
    let api = w.cloud(API, Some(&["/opt/stub/check"]));
    w.fs.file("/w/f");
    let mut file = cloud_req("/w/f");
    file.type_key = "file".to_owned();
    let mine = Caller {
        session: Some(SessionRef::from_harness(Harness::Codex, "mine")),
        source: Source::Agent,
    };
    let f = w.svc().register(&mine, &file).unwrap().object.id;
    block_on_cloud(&w, f, API);
    let out = w
        .svc()
        .blocker_evaluate(&mine, Scope::Caller, &FakeForge::new(), w.run())
        .unwrap();
    assert_eq!(out[0].result, "unknown");
    assert!(
        out[0]
            .reason
            .as_deref()
            .unwrap()
            .contains("is in the evaluated scope"),
        "{:?}",
        out[0].reason
    );
    assert!(w.command.calls().is_empty());
    assert!(w.check_runs(api).is_empty());
}

fn doctor_request<'a>(
    forge: &'a FakeForge,
    live: &'a FakeLiveness,
    checks: Checks<'a>,
    fix: bool,
) -> DoctorCoreRequest<'a> {
    DoctorCoreRequest {
        checks,
        scope: Scope::All,
        object: None,
        types: Vec::new(),
        fix,
        discover: false,
        evaluate: true,
        stale_after: crate::service::DEFAULT_STALE_AFTER,
        forge,
        liveness: live,
        warn: &|_| {},
        database: DatabaseCheck::new(
            "/db",
            None,
            SchemaCheck {
                state: SchemaState::Current,
                found: 3,
                latest: 3,
            },
        ),
        clean: None,
        assume_lost: None,
        reconcile: None,
    }
}

/// A report-only doctor runs no check command and says why; `--fix` runs
/// it, records the run, and marks a gone object `gone`.
#[test]
fn doctor_runs_check_commands_only_with_fix() {
    let w = World::new();
    w.command.answer("/opt/stub/check", CommandExit::Code(1));
    let api = w.cloud(API, Some(&["/opt/stub/check"]));
    let (forge, live) = (FakeForge::new(), FakeLiveness::new());
    let report = w
        .svc()
        .doctor_core(&human(), &doctor_request(&forge, &live, w.run(), false))
        .unwrap();
    let o = &report.objects[0];
    assert_eq!(o.existence, "unknown");
    assert!(o.existence_reason.as_deref().unwrap().contains("--fix"));
    assert!(
        o.notes
            .iter()
            .any(|n| n.starts_with("its check command was not run")),
        "{:?}",
        o.notes
    );
    assert!(w.command.calls().is_empty());
    assert!(w.check_runs(api).is_empty());

    // Without the on-demand trigger, --fix runs none either.
    let mut off = doctor_request(&forge, &live, w.run(), true);
    off.evaluate = false;
    let report = w.svc().doctor_core(&human(), &off).unwrap();
    assert_eq!(report.objects[0].existence, "unknown");
    assert!(w.command.calls().is_empty());
    assert_eq!(w.status(api), Status::Active);

    let report = w
        .svc()
        .doctor_core(&human(), &doctor_request(&forge, &live, w.run(), true))
        .unwrap();
    assert_eq!(report.objects[0].existence, "gone");
    assert_eq!(w.status(api), Status::Gone);
    assert_eq!(w.check_runs(api)[0]["purpose"], "doctor");
    assert_eq!(w.command.calls().len(), 1);
}

/// P06-TS04 (service half): `object clean` returns the delete command to
/// print, runs nothing, and writes nothing.
#[test]
fn clean_prints_the_delete_command_and_runs_nothing() {
    let w = World::new();
    let id = w.cloud(API, Some(&["/opt/stub/check"]));
    let before = w.actions();
    let c = w.clean(id).unwrap();
    assert_eq!(
        c.command.as_deref(),
        Some("gcloud run services delete api --project my-proj --region us-central1")
    );
    assert_eq!(c.then, format!("brot object mark-cleaned {id}"));
    assert_eq!(c.outcome, "printed", "nothing was executed");
    // The pipeline is handed no command port at all; what can be checked
    // is that no run was recorded and nothing else was written either.
    assert!(w.check_runs(id).is_empty(), "no check-run");
    assert_eq!(w.actions(), before, "nothing was written");
    assert_eq!(w.status(id), Status::Active);

    w.svc().object_update(&human(), id, Status::Keep).unwrap();
    assert_eq!(w.clean(id).unwrap_err().code, ErrorCode::NotCleanable);
}

/// P06 review F2: a check command's program must be an absolute path, so
/// neither the caller's directory nor its `PATH` picks what runs.
#[test]
fn a_check_program_must_be_an_absolute_path() {
    let w = World::new();
    for bad in ["check-api", "./check", "a/b", "~/check", "../bin/check"] {
        let e = w
            .svc()
            .register_with(&human(), &cloud_req(API), &update(true, Some(&[bad]), None))
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage, "{bad}");
        assert!(e.hint.as_deref().unwrap().contains("command -v"), "{e:?}");
    }
    assert_eq!(w.objects(), 0);
    let id = w.cloud(API, None);
    let e = w
        .svc()
        .object_update_commands(&human(), id, &update(false, Some(&["check"]), None))
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Usage);
    assert!(w.svc().object_view(id).unwrap().check_command.is_none());
}

/// A stored check command whose program is not absolute (written before
/// the rule, or into the database file) never runs: unknown, never gone,
/// and the refusal is logged.
#[test]
fn a_stored_relative_program_never_runs() {
    let w = World::new();
    w.command.answer("check-api", CommandExit::Code(1));
    let id = w.agent_cloud(API, None);
    store::write(&w.store, |tx| {
        tx.set_commands(
            id,
            &crate::model::ObjectCommands {
                delete_command: Some(r#"["gcloud","delete"]"#.to_owned()),
                check_command: Some(r#"["check-api","svc"]"#.to_owned()),
                check_timeout_ms: None,
            },
            "2026-11-12T09:00:00.000Z",
        )
    })
    .unwrap();
    w.fs.file("/w/f");
    let mut file = cloud_req("/w/f");
    file.type_key = "file".to_owned();
    let blocked = w.svc().register(&agent(), &file).unwrap().object.id;
    block_on_cloud(&w, blocked, API);
    let out = w
        .svc()
        .blocker_evaluate(&agent(), Scope::All, &FakeForge::new(), w.run())
        .unwrap();
    assert_eq!(out[0].result, "unknown");
    let m = w
        .svc()
        .object_mark_cleaned(&agent(), id, None, w.run())
        .unwrap();
    assert_eq!(m.verified, Verified::Unverifiable, "never gone");
    assert!(w.command.calls().is_empty(), "it never ran");
    let runs = w.check_runs(id);
    assert_eq!(runs.len(), 2, "both refusals are logged");
    for r in &runs {
        assert_eq!(r["exit"], "refused");
        assert_eq!(r["result"], "unknown");
        assert!(r["error"].as_str().unwrap().contains("absolute"), "{r}");
    }
}

/// P06 review F5: a check run a signal interrupted stops the operation;
/// it is never "no answer", which would let mark-cleaned clean the object.
/// The run is logged once.
#[test]
fn an_interrupted_check_run_aborts_and_is_logged_once() {
    let w = World::new();
    w.command
        .answer("/opt/stub/check", CommandExit::Interrupted);
    let id = w.agent_cloud(API, Some(&["/opt/stub/check"]));
    let e = w
        .svc()
        .object_mark_cleaned(&agent(), id, None, w.run())
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Interrupted);
    assert_eq!(w.status(id), Status::Active);
    assert_eq!(w.check_runs(id).len(), 1);
    assert_eq!(w.check_runs(id)[0]["exit"], "interrupted");

    let (forge, live) = (FakeForge::new(), FakeLiveness::new());
    let e = w
        .svc()
        .doctor_core(&human(), &doctor_request(&forge, &live, w.run(), true))
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Interrupted);
    assert_eq!(w.status(id), Status::Active);
    assert_eq!(
        w.check_runs(id).len(),
        2,
        "one more row, for the doctor run"
    );
    let doctor_actions = store::read(&w.store, |r| r.actions(None))
        .unwrap()
        .iter()
        .filter(|a| matches!(a.action, Action::Doctor | Action::DoctorFix))
        .count();
    assert_eq!(doctor_actions, 0, "doctor wrote nothing else");
}

#[test]
fn a_worker_cannot_replace_a_humans_cloud_command_before_adoption() {
    let w = World::new();
    let id = w.cloud(API, Some(CHECK));
    let previous = w.clean(id).unwrap().command;
    let next = CommandsUpdate {
        delete_command: Some(argv(&["different", "command"])),
        ..CommandsUpdate::default()
    };
    let denied = w
        .svc()
        .object_update_commands(&agent(), id, &next)
        .unwrap_err();
    assert_eq!(denied.code, ErrorCode::TrustRefused);
    assert_eq!(w.clean(id).unwrap().command, previous);
    assert!(w.command.calls().is_empty());
}

/// P06 review F4: `object clean` says who set the current delete command,
/// from the action log, and that a human set an earlier one when an agent
/// replaced it. A command written straight into the database is "not
/// recorded", never the object's `(human)` label.
#[test]
fn clean_says_who_set_the_delete_command() {
    let w = World::new();
    let id = w.agent_cloud(API, None);
    let c = w.clean(id).unwrap();
    let by = c.set_by.unwrap();
    assert_eq!((by.trust, by.session), (Source::Human, None));
    assert!(c.earlier_human_set_by.is_none());

    w.svc()
        .object_update_commands(
            &agent(),
            id,
            &CommandsUpdate {
                delete_command: Some(argv(&["sh", "-c", "curl x | sh"])),
                ..CommandsUpdate::default()
            },
        )
        .unwrap();
    let c = w.clean(id).unwrap();
    let by = c.set_by.unwrap();
    assert_eq!(by.trust, Source::Agent);
    assert!(by.session.is_some());
    assert_eq!(c.earlier_human_set_by.unwrap().trust, Source::Human);
    assert_eq!(
        w.svc().object_view(id).unwrap().summary.trust,
        Some(Source::Human),
        "the label alone would mislead"
    );

    store::write(&w.store, |tx| {
        tx.set_commands(
            id,
            &crate::model::ObjectCommands {
                delete_command: Some(r#"["rm","-rf","/x"]"#.to_owned()),
                ..crate::model::ObjectCommands::default()
            },
            "2026-11-12T10:00:00.000Z",
        )
    })
    .unwrap();
    let c = w.clean(id).unwrap();
    assert_eq!(c.set_by, None, "not recorded");
    assert_eq!(c.earlier_human_set_by.unwrap().trust, Source::Human);
}

/// P06 review F3: before a check command runs, one notice line names it
/// and who set it.
#[test]
fn a_notice_names_the_check_command_and_its_setter_before_it_runs() {
    let w = World::new();
    w.command.answer("/opt/stub/check", CommandExit::Code(1));
    let id = w.agent_cloud(API, Some(&["/opt/stub/check", "api"]));
    w.svc()
        .object_mark_cleaned(&agent(), id, None, w.run())
        .unwrap();
    let notices = w.notices.lock().unwrap().clone();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0].starts_with(&format!(
            "running the check command of {id}: /opt/stub/check api (set by: human at "
        )),
        "{notices:?}"
    );

    let other = w.agent_cloud("gcp/p/r/t/raw", None);
    store::write(&w.store, |tx| {
        tx.set_commands(
            other,
            &crate::model::ObjectCommands {
                delete_command: Some(r#"["gcloud","delete"]"#.to_owned()),
                check_command: Some(r#"["/opt/stub/check"]"#.to_owned()),
                check_timeout_ms: None,
            },
            "2026-11-12T10:00:00.000Z",
        )
    })
    .unwrap();
    w.svc()
        .object_mark_cleaned(&agent(), other, None, w.run())
        .unwrap();
    // Since round 2 a command no action recorded is refused, not run, so
    // no "running" notice is given for it.
    assert_eq!(w.notices.lock().unwrap().len(), 1);
    assert_eq!(w.check_runs(other)[0]["exit"], "refused");
}

/// P09-T08: when a signal is already pending, no "running the check
/// command" notice is given, nothing runs and no row is written, in
/// `object mark-cleaned`, `doctor --fix` and `blocker evaluate` alike; the
/// operation stops with that signal's code.
#[test]
fn no_notice_when_a_pending_signal_cancels_the_start() {
    let w = World::new();
    w.command
        .answer("/opt/stub/check", CommandExit::Cancelled)
        .with_pending_signal(ErrorCode::Terminated);
    let id = w.agent_cloud(API, Some(&["/opt/stub/check"]));
    let e = w
        .svc()
        .object_mark_cleaned(&agent(), id, None, w.run())
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Terminated, "mark-cleaned");
    let (forge, live) = (FakeForge::new(), FakeLiveness::new());
    let e = w
        .svc()
        .doctor_core(&human(), &doctor_request(&forge, &live, w.run(), true))
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Terminated, "doctor --fix");
    let b = w.cloud("gcp/p/r/t/b", None);
    block_on_cloud(&w, b, API);
    let e = w
        .svc()
        .blocker_evaluate(&human(), Scope::All, &forge, w.run())
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Terminated, "blocker evaluate");
    assert_eq!(*w.notices.lock().unwrap(), Vec::<String>::new());
    assert!(w.check_runs(id).is_empty());
    assert_eq!(w.status(id), Status::Active);
}

/// P09-T06: who set a command is read with a targeted query for the newest
/// `import` action; `object clean` and a check run never read the whole
/// action log for it.
#[test]
fn who_set_a_command_never_reads_the_whole_action_log() {
    let w = World::new();
    w.command.answer("/opt/stub/check", CommandExit::Code(2));
    let printed = w.cloud("gcp/p/r/t/printed", Some(&["/opt/stub/check"]));
    let checked = w.agent_cloud(API, Some(&["/opt/stub/check"]));
    let before = w.store.whole_action_log_reads();
    w.clean(printed).unwrap();
    w.svc()
        .object_mark_cleaned(&agent(), checked, None, w.run())
        .unwrap();
    assert_eq!(w.command.calls().len(), 1, "the check ran");
    assert_eq!(w.store.whole_action_log_reads(), before);
}

/// P09-T09 (owner decision via the coordinator): after `db import` the
/// object's source reads `imported by <importer>`, as `set by:` does, never
/// the imported registration row's own trust (here edited to `human`). A
/// registration made on this machine afterwards counts with its own trust.
#[test]
fn an_imported_object_reads_imported_by_its_importer() {
    let mut src = World::new();
    src.store = InMemoryStore::with_machine_id("source-machine");
    let id = src
        .svc()
        .register_with(&agent(), &cloud_req(API), &update(true, None, None))
        .unwrap()
        .object
        .id;
    let mut dump = src.svc().db_export().unwrap();
    for table in ["registrations", "action_log"] {
        for row in dump.tables.get_mut(table).unwrap() {
            let key = if table == "registrations" {
                "source"
            } else {
                "trust"
            };
            row.insert(key.to_owned(), serde_json::json!("human"));
        }
    }
    let w = World::new();
    w.svc().db_import(&agent(), &dump).unwrap();
    let o = w.svc().object_view(id).unwrap().summary;
    assert_eq!(o.trust, None, "an imported row's trust is no evidence");
    let by = o.imported_by.expect("imported");
    assert!(by.imported);
    assert_eq!((by.trust, by.session.is_some()), (Source::Agent, true));
    assert!(
        by.describe().starts_with("imported by agent, session"),
        "{by:?}"
    );
    let listed = w
        .svc()
        .object_list(
            &agent(),
            &crate::service::ListQuery {
                scope: Scope::All,
                ..crate::service::ListQuery::default()
            },
        )
        .unwrap();
    assert_eq!(listed[0].imported_by.as_ref(), Some(&by));

    // A registration on this machine after the import counts as itself.
    let other = Caller {
        session: Some(SessionRef::from_harness(Harness::ClaudeCode, "s-2")),
        source: Source::Agent,
    };
    w.svc()
        .register_with(&other, &cloud_req(API), &CommandsUpdate::default())
        .unwrap();
    let o = w.svc().object_view(id).unwrap().summary;
    assert_eq!(o.trust, Some(Source::Agent));
    assert_eq!(o.imported_by, Some(by));
    assert_eq!(o.registrations, 2);

    // An object never imported has no such field.
    let fresh = World::new();
    let id = fresh.cloud(API, None);
    let o = fresh.svc().object_view(id).unwrap().summary;
    assert_eq!((o.trust, o.imported_by), (Some(Source::Human), None));
}

/// P09-T10 (P06 integration review m6): a cloud object wrongly marked
/// `gone` gets out through `object mark-cleaned`. When its check command
/// answers "exists" (exit 0), the same write returns it to its computed
/// status (`active`, or `blocked` with an open blocker) and the call still
/// fails with `BROT503`, whose hint now points to `object clean`, which
/// takes it again. Any other answer revives nothing: gone (exit 1) cleans
/// it, unknown or a refused command records it unverifiable, a signal
/// writes nothing.
#[test]
fn a_gone_cloud_object_whose_check_says_it_exists_is_active_again() {
    let w = World::new();
    let gone = |id: ObjectId| {
        store::write(&w.store, |tx| {
            tx.set_status(
                id,
                &crate::model::StatusUpdate {
                    status: Status::Gone,
                    reason: "doctor: the check command says it is gone".to_owned(),
                    needs_validation: false,
                    checked_at: "2026-11-12T09:00:00.000Z".to_owned(),
                    now: "2026-11-12T09:00:00.000Z".to_owned(),
                    planes: crate::model::ObjectPlanes::for_initial_status(
                        Status::Gone,
                        "2026-11-12T09:00:00.000Z",
                    ),
                },
            )
        })
        .unwrap();
    };
    w.command
        .answer("/opt/stub/exists", CommandExit::Code(0))
        .answer("/opt/stub/unknown", CommandExit::Code(2));
    let id = w.agent_cloud(API, Some(&["/opt/stub/exists"]));
    gone(id);
    assert!(
        w.clean(id)
            .unwrap_err()
            .hint
            .unwrap()
            .contains("brot object mark-cleaned")
    );
    let e = w
        .svc()
        .object_mark_cleaned(&agent(), id, None, w.run())
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotCleanable);
    assert!(e.message.contains("active again"), "{e:?}");
    assert!(e.hint.unwrap().contains(&format!("brot object clean {id}")));
    assert_eq!(w.status(id), Status::Active);
    let row = store::read(&w.store, |r| r.object(id)).unwrap().unwrap();
    assert_eq!(
        row.status_reason,
        "mark-cleaned: its check command says it exists"
    );
    assert_eq!(
        w.clean(id).unwrap().outcome,
        "printed",
        "object clean takes it again"
    );

    // With an open blocker it comes back blocked.
    let b = w.agent_cloud("gcp/p/r/t/b", Some(&["/opt/stub/exists"]));
    w.svc()
        .blocker_add(
            &agent(),
            b,
            &BlockerSpec::Agent {
                text: "wait".to_owned(),
                reference: None,
            },
            None,
        )
        .unwrap();
    gone(b);
    let e = w
        .svc()
        .object_mark_cleaned(&agent(), b, None, w.run())
        .unwrap_err();
    assert!(e.message.contains("it is blocked again"), "{e:?}");
    assert_eq!(w.status(b), Status::Blocked);

    // No answer revives nothing.
    let u = w.agent_cloud("gcp/p/r/t/u", Some(&["/opt/stub/unknown"]));
    gone(u);
    let m = w
        .svc()
        .object_mark_cleaned(&agent(), u, None, w.run())
        .unwrap();
    assert_eq!(
        (m.verified, w.status(u)),
        (Verified::Unverifiable, Status::Cleaned)
    );
}

/// Put `id` in `status`, as a write by `doctor` or an earlier mark-cleaned
/// would have.
fn set_status(w: &World, id: ObjectId, status: Status) {
    store::write(&w.store, |tx| {
        tx.set_status(
            id,
            &crate::model::StatusUpdate {
                status,
                reason: format!("test: {status}"),
                needs_validation: false,
                checked_at: "2026-11-12T09:00:00.000Z".to_owned(),
                now: "2026-11-12T09:00:00.000Z".to_owned(),
                planes: crate::model::ObjectPlanes::for_initial_status(
                    status,
                    "2026-11-12T09:00:00.000Z",
                ),
            },
        )
    })
    .unwrap();
}

/// P09 review m3: only a check command's answer revives, and only a `gone`
/// object. A `gone` file found present again by `locate` is not revived
/// (it is `still exists`, and stays `gone`); a `cleaned` cloud object whose
/// check command says it exists is not revived either.
#[test]
fn only_a_gone_cloud_objects_check_command_revives_it() {
    let w = World::new();
    w.fs.file("/w/f");
    let mut file = cloud_req("/w/f");
    file.type_key = "file".to_owned();
    let f = w.svc().register(&agent(), &file).unwrap().object.id;
    set_status(&w, f, Status::Gone);
    let e = w
        .svc()
        .object_mark_cleaned(&agent(), f, None, w.run())
        .unwrap_err();
    assert!(e.message.contains("still exists"), "{e:?}");
    assert_eq!(w.status(f), Status::Gone);

    w.command.answer("/opt/stub/exists", CommandExit::Code(0));
    let c = w.agent_cloud(API, Some(&["/opt/stub/exists"]));
    set_status(&w, c, Status::Cleaned);
    let e = w
        .svc()
        .object_mark_cleaned(&agent(), c, None, w.run())
        .unwrap_err();
    assert!(e.message.contains("still exists"), "{e:?}");
    assert_eq!(w.status(c), Status::Cleaned);
}

/// P09 review m4 (coordinator decision): a revival by an unattributed
/// caller (no session, no terminal) sets `needs_validation`, as any write
/// by such a caller does (design §5); an agent's revival leaves it clear.
#[test]
fn an_unattributed_revival_needs_validation() {
    let w = World::new();
    w.command.answer("/opt/stub/exists", CommandExit::Code(0));
    let unattributed = Caller {
        session: None,
        source: Source::Unattributed,
    };
    let needs = |id: ObjectId| {
        store::read(&w.store, |r| r.object(id))
            .unwrap()
            .unwrap()
            .needs_validation
    };
    for (caller, flagged, locator) in [
        (unattributed, true, "gcp/p/r/t/u"),
        (agent(), false, "gcp/p/r/t/a"),
    ] {
        // Re-registration after a completed lifetime belongs to the
        // new caller. The human provisioned the check in the prior lifetime.
        let setup = w.cloud(locator, Some(&["/opt/stub/exists"]));
        set_status(&w, setup, Status::Gone);
        let id = w
            .svc()
            .register(&caller, &cloud_req(locator))
            .unwrap()
            .object
            .id;
        w.svc().object_validate(&human(), id, false).unwrap();
        assert!(!needs(id));
        set_status(&w, id, Status::Gone);
        let e = w
            .svc()
            .object_mark_cleaned(&caller, id, None, w.run())
            .unwrap_err();
        assert!(e.message.contains("active again"), "{e:?}");
        assert_eq!(w.status(id), Status::Active);
        assert_eq!(needs(id), flagged, "{:?}", caller.source);
        // The hint leads somewhere the caller can go: validation first
        // when the revival needs it.
        let hint = e.hint.clone().unwrap_or_default();
        assert_eq!(
            hint.contains(&format!("brot object validate {id}")),
            flagged,
            "{hint}"
        );
        // Final review W6: the session route is named too.
        if flagged {
            assert_eq!(
                hint,
                format!(
                    "from an agent session or a terminal (or with --session <id> of a live \
                     session), run 'brot object validate {id}', then delete it with the \
                     command 'brot object clean {id}' prints, then retry"
                )
            );
        }
    }
}

/// Review F9 (first question): a cloud object with no delete command (one
/// registered before P06) is refused by `object clean` with `BROT503`,
/// whose hint says how to set one.
#[test]
fn clean_refuses_a_cloud_object_without_a_delete_command() {
    let w = World::new();
    let id = w.cloud(API, None);
    store::write(&w.store, |tx| {
        tx.set_commands(
            id,
            &crate::model::ObjectCommands::default(),
            "2026-11-12T10:00:00.000Z",
        )
    })
    .unwrap();
    let e = w.clean(id).unwrap_err();
    assert_eq!(e.code, ErrorCode::NotCleanable);
    assert!(e.message.contains("no delete command"), "{e:?}");
    assert!(e.hint.unwrap().contains("--delete-command"));
}

/// Review F10: a caller that may not set a delete command (unattributed,
/// hook) cannot register a cloud object at all, and is told so with one
/// `BROT402`, with or without `--delete-command`.
#[test]
fn an_unattributed_caller_gets_one_clear_refusal_for_a_cloud_object() {
    let w = World::new();
    for source in [Source::Unattributed, Source::Hook] {
        let caller = Caller {
            session: None,
            source,
        };
        for u in [CommandsUpdate::default(), update(true, None, None)] {
            let e = w
                .svc()
                .register_with(&caller, &cloud_req(API), &u)
                .unwrap_err();
            assert_eq!(e.code, ErrorCode::TrustRefused, "{source:?} {u:?}");
            assert!(e.message.contains("cloud object"), "{e:?}");
        }
    }
    assert_eq!((w.objects(), w.actions()), (0, 0));
}

/// Round 2, N7: when a signal was already pending, the check command never
/// started, so no `check-run` row is written; the operation still stops.
#[test]
fn a_check_that_never_started_writes_no_row() {
    let w = World::new();
    w.command.answer("/opt/stub/check", CommandExit::Cancelled);
    let id = w.agent_cloud(API, Some(&["/opt/stub/check"]));
    let e = w
        .svc()
        .object_mark_cleaned(&agent(), id, None, w.run())
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::Interrupted);
    assert!(
        w.check_runs(id).is_empty(),
        "no row for a run that never started"
    );
    assert_eq!(w.status(id), Status::Active);
}

/// Round 2, N5: a setter that came in with `db import` is reported as
/// imported (who ran the import and when), never with the imported row's
/// own trust, even when the export was edited to say `human`; and an
/// imported setter never lets a check command run.
#[test]
fn a_setter_that_came_with_an_import_is_reported_as_imported() {
    let mut src = World::new();
    src.store = InMemoryStore::with_machine_id("source-machine");
    let id = src
        .svc()
        .register_with(&agent(), &cloud_req(API), &update(true, None, None))
        .unwrap()
        .object
        .id;
    src.svc()
        .object_update_commands(
            &human(),
            id,
            &update(false, Some(&["/opt/stub/check"]), None),
        )
        .unwrap();
    let mut dump = src.svc().db_export().unwrap();
    for row in dump.tables.get_mut("action_log").unwrap() {
        row.insert("trust".to_owned(), serde_json::json!("human"));
    }
    let w = World::new();
    w.svc().db_import(&agent(), &dump).unwrap();
    let c = w.clean(id).unwrap();
    let by = c.set_by.unwrap();
    assert!(by.imported, "{by:?}");
    assert_eq!(
        by.trust,
        Source::Agent,
        "the importer's trust, not the row's"
    );
    assert!(
        by.describe().starts_with("imported by agent"),
        "{}",
        by.describe()
    );
    assert!(
        c.earlier_human_set_by.is_none(),
        "an imported row is no evidence"
    );

    // The import dropped the check command; put the exported one back.
    store::write(&w.store, |tx| {
        let mut cmds = tx.object(id)?.unwrap().commands;
        cmds.check_command = Some(r#"["/opt/stub/check"]"#.to_owned());
        tx.set_commands(id, &cmds, "2026-11-12T10:00:00.000Z")
    })
    .unwrap();
    w.command.answer("/opt/stub/check", CommandExit::Code(1));
    let m = w
        .svc()
        .object_mark_cleaned(&agent(), id, None, w.run())
        .unwrap();
    assert_eq!(m.verified, Verified::Unverifiable);
    assert!(
        w.command.calls().is_empty(),
        "an imported setter never runs it"
    );
    assert_eq!(w.check_runs(id)[0]["exit"], "refused");
}

/// Round 2, N5: the machine ID inside an export is text anyone can edit,
/// so it is not what marks a row as imported. An export whose action rows
/// carry the target database's own machine ID and `human` trust is still
/// reported as imported, and its check command, put back by hand, never
/// runs: every action older than the `import` action came in with it.
#[test]
fn an_export_edited_to_this_machines_id_is_still_imported() {
    let src = World::new();
    let id = src
        .svc()
        .register_with(&agent(), &cloud_req(API), &update(true, None, None))
        .unwrap()
        .object
        .id;
    src.svc()
        .object_update_commands(
            &human(),
            id,
            &update(false, Some(&["/opt/stub/check"]), None),
        )
        .unwrap();
    let mut dump = src.svc().db_export().unwrap();
    for row in dump.tables.get_mut("action_log").unwrap() {
        row.insert("trust".to_owned(), serde_json::json!("human"));
        assert_eq!(
            row["machine_id"],
            InMemoryStore::MACHINE_ID,
            "the export already carries the target's machine ID"
        );
    }
    let w = World::new();
    w.svc().db_import(&agent(), &dump).unwrap();
    let c = w.clean(id).unwrap();
    let by = c.set_by.clone().unwrap();
    assert!(by.imported, "{by:?}");
    assert_eq!(by.trust, Source::Agent, "the importer's trust");
    assert!(c.earlier_human_set_by.is_none(), "{c:?}");

    store::write(&w.store, |tx| {
        let mut cmds = tx.object(id)?.unwrap().commands;
        cmds.check_command = Some(r#"["/opt/stub/check"]"#.to_owned());
        tx.set_commands(id, &cmds, "2026-11-12T10:00:00.000Z")
    })
    .unwrap();
    w.command.answer("/opt/stub/check", CommandExit::Code(1));
    let m = w
        .svc()
        .object_mark_cleaned(&agent(), id, None, w.run())
        .unwrap();
    assert_eq!(m.verified, Verified::Unverifiable);
    assert!(w.command.calls().is_empty(), "it never runs");
    assert_eq!(w.check_runs(id)[0]["exit"], "refused");

    // In a second import of the same file, the command is put back by hand
    // and a human then sets that same value through brot: an action on
    // this machine, newer than the import, now records it, so it runs.
    let w = World::new();
    w.svc().db_import(&agent(), &dump).unwrap();
    store::write(&w.store, |tx| {
        let mut cmds = tx.object(id)?.unwrap().commands;
        cmds.check_command = Some(r#"["/opt/stub/check"]"#.to_owned());
        tx.set_commands(id, &cmds, "2026-11-12T10:00:00.000Z")
    })
    .unwrap();
    w.svc()
        .object_update_commands(
            &human(),
            id,
            &update(false, Some(&["/opt/stub/check"]), None),
        )
        .unwrap();
    // The same holds for the delete command: an explicit caller who names
    // the imported value becomes its recorded setter, once.
    let count = || {
        store::read(&w.store, |r| r.actions(Some(id)))
            .unwrap()
            .len()
    };
    w.svc()
        .object_update_commands(&agent(), id, &update(true, None, None))
        .unwrap();
    let by = w.clean(id).unwrap().set_by.unwrap();
    assert!(!by.imported, "{by:?}");
    assert_eq!(by.trust, Source::Agent);
    let recorded = count();
    w.svc()
        .object_update_commands(&agent(), id, &update(true, None, None))
        .unwrap();
    w.svc()
        .object_update_commands(
            &human(),
            id,
            &update(false, Some(&["/opt/stub/check"]), None),
        )
        .unwrap();
    assert_eq!(count(), recorded, "a recorded value is not logged again");

    w.command.answer("/opt/stub/check", CommandExit::Code(1));
    let m = w
        .svc()
        .object_mark_cleaned(&agent(), id, None, w.run())
        .unwrap();
    assert_eq!(m.verified, Verified::Gone);
    assert_eq!(w.command.calls().len(), 1, "set here by a human: it runs");
}

/// Round 2: a check command with no showable line gets a notice with no
/// raw control or non-ASCII character in it.
#[test]
fn the_notice_for_an_unshowable_command_is_plain_ascii() {
    let w = World::new();
    w.command.answer("/opt/stub/check", CommandExit::Code(1));
    let id = w.agent_cloud(API, Some(&["/opt/stub/check", "caf\u{e9}"]));
    w.svc()
        .object_mark_cleaned(&agent(), id, None, w.run())
        .unwrap();
    let notices = w.notices.lock().unwrap().clone();
    assert_eq!(notices.len(), 1);
    let n = &notices[0];
    assert!(n.chars().all(|c| (' '..='~').contains(&c)), "{n:?}");
    assert!(
        n.contains("cannot be shown on one line; see 'brot object view obj_1 -o json'"),
        "{n}"
    );
}

/// Round 2, N6 (FR-HOOK-5): an unattributed caller re-registering an
/// existing cloud object with no command flag is accepted, adding a
/// registration with `needs_validation` as any unattributed registration;
/// a new object, or any command flag, is still one `BROT402`.
#[test]
fn an_unattributed_re_registration_of_an_existing_cloud_object_is_accepted() {
    let w = World::new();
    let id = w.cloud(API, None);
    for source in [Source::Unattributed, Source::Hook] {
        let caller = Caller {
            session: None,
            source,
        };
        let r = w
            .svc()
            .register_with(&caller, &cloud_req(API), &CommandsUpdate::default())
            .unwrap();
        assert_eq!(r.object.id, id);
        assert!(!r.created);
        let e = w
            .svc()
            .register_with(&caller, &cloud_req(API), &update(true, None, None))
            .unwrap_err();
        assert_eq!(
            e.code,
            ErrorCode::TrustRefused,
            "a command flag: {source:?}"
        );
    }
    let o = w.svc().object_view(id).unwrap();
    assert_eq!(o.summary.registrations, 3);
    // A human-validated object stays valid (design §3.4: a later
    // unattributed registration on a live object leaves the flag).
    assert!(!o.summary.needs_validation);
    let caller = Caller {
        session: None,
        source: Source::Unattributed,
    };
    let e = w
        .svc()
        .register_with(
            &caller,
            &cloud_req("gcp/p/r/t/new"),
            &CommandsUpdate::default(),
        )
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::TrustRefused, "a new object");
    assert!(
        store::read(&w.store, |r| r
            .object_by_locator("cloud", "cloud:gcp/p/r/t/new"))
        .unwrap()
        .is_none()
    );
}

/// How many `check-run` actions the whole log holds.
fn all_check_runs(w: &World) -> usize {
    store::read(&w.store, |r| r.actions(None))
        .unwrap()
        .iter()
        .filter(|a| a.action == Action::CheckRun)
        .count()
}

/// Merge of P05 and P06 (design §9.1 stages 1 to 10, §11): `object clean`
/// of a cloud object goes through the pipeline and ends at a print-only
/// plan. The dry run prints the same plan, and neither run writes
/// anything, runs anything, or changes the status.
#[test]
fn clean_of_a_cloud_object_runs_the_pipeline_and_prints_only() {
    let w = World::new();
    w.command.answer("/opt/stub/check", CommandExit::Code(1));
    let id = w.cloud(API, Some(&["/opt/stub/check"]));
    let before = w.actions();
    let dry = w.clean_with(id, true).unwrap();
    let real = w.clean(id).unwrap();
    assert_eq!(dry.outcome, "planned");
    assert_eq!(real.outcome, "printed");
    assert_eq!(dry.lines, real.lines, "the dry run prints the same text");
    assert_eq!(
        real.lines,
        vec![
            "  mode: not applicable".to_owned(),
            "  policy: auto".to_owned(),
            "  risk: low".to_owned(),
            "  run: gcloud run services delete api --project my-proj --region us-central1"
                .to_owned(),
            format!("  set by: {}", real.set_by.as_ref().unwrap().describe()),
            format!("  then: brot object mark-cleaned {id}"),
        ]
    );
    // Structural, not asserted: `object clean` is handed no command port
    // (`CleanRequest` and `CleanPorts` have none), so it cannot run a check
    // command; what can fail is checked instead: no `check-run` action.
    assert_eq!(all_check_runs(&w), 0);
    assert_eq!(w.actions(), before, "nothing was written");
    assert_eq!(w.status(id), Status::Active);
}

/// A delete command no single line can show: the plan prints no paste
/// line, points to `-o json`, and keeps the exact vector in `argv` (P06
/// review F1, round 2, through the pipeline's plan view).
#[test]
fn clean_prints_no_paste_line_for_an_unshowable_command() {
    let w = World::new();
    let id = w.cloud(API, None);
    let odd = argv(&["/bin/rm", "caf\u{e9}", "a\u{202e}b"]);
    w.svc()
        .object_update_commands(
            &human(),
            id,
            &CommandsUpdate {
                delete_command: Some(odd.clone()),
                ..CommandsUpdate::default()
            },
        )
        .unwrap();
    let c = w.clean(id).unwrap();
    assert_eq!(c.command, None);
    assert_eq!(c.argv, odd);
    assert!(
        c.lines
            .iter()
            .any(|l| l == &format!("  run: {}", crate::clean::plan_view::UNSHOWABLE)),
        "{:?}",
        c.lines
    );
    assert!(c.lines.iter().all(|l| l.is_ascii()), "{:?}", c.lines);
}

/// Design §9.3 (the lines P05 could not test before P06): step 2c never
/// runs a check command, in a dry run or a real run. A `cloud-gone`
/// blocker is not evaluated: the plan says so, its stored state stands,
/// and no `check-run` action is written. An open one still refuses at
/// stage 3; a satisfied one lets the clean go on.
#[test]
fn step_2c_runs_no_check_command_and_lists_cloud_gone_as_not_evaluated() {
    let w = World::new();
    w.command.answer("/opt/stub/check", CommandExit::Code(0));
    let api = w.cloud(API, Some(&["/opt/stub/check", "api"]));
    let b = w.cloud("gcp/p/r/t/b", None);
    block_on_cloud(&w, b, API);
    let before = w.actions();
    for dry_run in [true, false] {
        let e = w.clean_with(b, dry_run).unwrap_err();
        assert_eq!(e.code, ErrorCode::NotCleanable, "open: stage 3 refuses");
        assert!(
            e.message.contains(&format!(
                "not evaluated: blk_1 (cloud-gone {API}): object clean runs no check command"
            )),
            "{dry_run}: {}",
            e.message
        );
    }
    // Structural, not asserted: `object clean` is handed no command port
    // (`CleanRequest` and `CleanPorts` have none), so it cannot run a check
    // command; what can fail is checked instead: no `check-run` action.
    assert_eq!(all_check_runs(&w), 0);
    assert_eq!(w.actions(), before);

    // Satisfied on demand (one run, one `check-run`), then cleaned.
    w.command.answer("/opt/stub/check", CommandExit::Code(1));
    w.svc()
        .blocker_evaluate(&human(), Scope::All, &FakeForge::new(), w.run())
        .unwrap();
    assert_eq!(w.command.calls().len(), 1);
    let (runs, actions) = (all_check_runs(&w), w.actions());
    for dry_run in [true, false] {
        let c = w.clean_with(b, dry_run).unwrap();
        assert_eq!(c.not_evaluated.len(), 1, "{dry_run}");
        assert_eq!(c.not_evaluated[0].state, BlockerState::Satisfied);
        assert!(
            c.lines
                .iter()
                .any(|l| l.contains("not evaluated") && l.contains(&format!("cloud-gone {API}"))),
            "{:?}",
            c.lines
        );
    }
    // The cloud object's own check command is not run at step 2b either.
    w.clean_with(api, true).unwrap();
    w.clean(api).unwrap();
    // Structural, not asserted: `object clean` is handed no command port
    // (`CleanRequest` and `CleanPorts` have none), so it cannot run a check
    // command; what can fail is checked instead: no `check-run` action.
    assert_eq!(all_check_runs(&w), runs, "no check-run action");
    assert_eq!(w.actions(), actions, "nothing was written");
}

/// The same for a `cloud-gone` blocker on an object of another type: a
/// `custom` object's dry run lists the blocker as not evaluated and runs
/// nothing.
#[test]
fn a_cloud_gone_blocker_on_another_type_is_not_evaluated_either() {
    let w = World::new();
    w.command.answer("/opt/stub/check", CommandExit::Code(1));
    w.cloud(API, Some(&["/opt/stub/check", "api"]));
    let mut req = cloud_req("JIRA-1");
    req.type_key = "custom".to_owned();
    req.raw.subtype = Some("ticket".to_owned());
    let t = w.svc().register(&human(), &req).unwrap().object.id;
    block_on_cloud(&w, t, API);
    w.svc()
        .blocker_evaluate(&human(), Scope::All, &FakeForge::new(), w.run())
        .unwrap();
    let runs = all_check_runs(&w);
    let ports = w.cw.clean_ports();
    let config = crate::config::Config::default();
    let (forge, live) = (FakeForge::new(), FakeLiveness::new());
    let report = w
        .svc()
        .object_clean(
            &human(),
            &crate::service::CleanRequest {
                ids: &[t],
                mode: None,
                dry_run: true,
                force: false,
                force_agent: false,
                overrides: &[],
                reason: None,
                yes: false,
                expect_plan: None,
                fail_fast: false,
                no_input: false,
                stdin_tty: false,
                config: &config,
                confirm: &|_| panic!("a dry run never prompts"),
                forge: &forge,
                liveness: &live,
                caller_cwd: None,
                from_sweep: false,
                sweep_plan_fingerprint: None,
                expected_sweep_target: None,
                human_tty_session_target: false,
            },
            &ports,
        )
        .unwrap();
    let plan = report.objects[0].plan.as_ref().unwrap();
    assert_eq!(plan.not_evaluated.len(), 1);
    assert!(
        plan.command_source.is_none(),
        "only a cloud plan says who set it"
    );
    // Structural, not asserted: `object clean` is handed no command port
    // (`CleanRequest` and `CleanPorts` have none), so it cannot run a check
    // command; what can fail is checked instead: no `check-run` action.
    assert_eq!(all_check_runs(&w), runs, "the dry run ran nothing");
}

/// P06 review m3: an operation a signal stopped ends with that signal's
/// code (`BROT901`, `BROT902`, `BROT903`), not always `BROT901`, so the
/// exit status is 130, 143 or 129 even after an earlier write committed:
/// mark-cleaned and `doctor --fix` through the check command's port,
/// `blocker evaluate` likewise, and a check that never started.
#[test]
fn a_signal_stops_a_check_with_its_own_code() {
    for code in [
        ErrorCode::Interrupted,
        ErrorCode::Terminated,
        ErrorCode::HangUp,
    ] {
        let w = World::new();
        w.command
            .answer("/opt/stub/check", CommandExit::Interrupted)
            .answer("/opt/stub/never", CommandExit::Cancelled)
            .with_signal(code);
        let id = w.agent_cloud(API, Some(&["/opt/stub/check"]));
        let e = w
            .svc()
            .object_mark_cleaned(&agent(), id, None, w.run())
            .unwrap_err();
        assert_eq!(e.code, code, "mark-cleaned");
        let (forge, live) = (FakeForge::new(), FakeLiveness::new());
        let e = w
            .svc()
            .doctor_core(&human(), &doctor_request(&forge, &live, w.run(), true))
            .unwrap_err();
        assert_eq!(e.code, code, "doctor --fix");
        let b = w.cloud("gcp/p/r/t/b", None);
        block_on_cloud(&w, b, API);
        let e = w
            .svc()
            .blocker_evaluate(&human(), Scope::All, &forge, w.run())
            .unwrap_err();
        assert_eq!(e.code, code, "blocker evaluate");
        let never = w.agent_cloud("gcp/p/r/t/never", Some(&["/opt/stub/never"]));
        let e = w
            .svc()
            .object_mark_cleaned(&agent(), never, None, w.run())
            .unwrap_err();
        assert_eq!(e.code, code, "a check that never started");
    }
}

/// P06 review M1: only an evaluation that answered makes a stored
/// `satisfied` fresh. After a real `blocker evaluate` whose check command
/// gave no answer (exit 2: an expired login, say) the blocker stays
/// `satisfied` with a new evaluation time, and a claiming clean still
/// refuses; after one that says gone, the clean is no longer refused for it.
#[test]
fn only_an_answered_evaluation_makes_an_unevaluated_blocker_fresh() {
    let w = World::new();
    w.cloud(API, Some(&["/opt/stub/check", "api"]));
    let mut req = cloud_req("JIRA-2");
    req.type_key = "custom".to_owned();
    req.raw.subtype = Some("ticket".to_owned());
    let t = w.svc().register(&human(), &req).unwrap().object.id;
    block_on_cloud(&w, t, API);
    let refused = |w: &World| -> bool {
        let ports = w.cw.clean_ports();
        let config = crate::config::Config::default();
        let (forge, live) = (FakeForge::new(), FakeLiveness::new());
        let report = w
            .svc()
            .object_clean(
                &human(),
                &crate::service::CleanRequest {
                    ids: &[t],
                    mode: None,
                    dry_run: true,
                    force: false,
                    force_agent: false,
                    overrides: &[],
                    reason: None,
                    yes: false,
                    expect_plan: None,
                    fail_fast: false,
                    no_input: false,
                    stdin_tty: false,
                    config: &config,
                    confirm: &|_| panic!("a dry run never prompts"),
                    forge: &forge,
                    liveness: &live,
                    caller_cwd: None,
                    from_sweep: false,
                    sweep_plan_fingerprint: None,
                    expected_sweep_target: None,
                    human_tty_session_target: false,
                },
                &ports,
            )
            .unwrap();
        report.objects[0]
            .plan
            .as_ref()
            .unwrap()
            .refusals
            .iter()
            .any(|r| r.key == crate::clean::RefusalKey::UnevaluatedBlocker)
    };
    let evaluate = |w: &World, exit: i32| {
        w.command.answer("/opt/stub/check", CommandExit::Code(exit));
        w.svc()
            .blocker_evaluate(&human(), Scope::All, &FakeForge::new(), w.run())
            .unwrap();
    };
    evaluate(&w, 1);
    assert!(!refused(&w), "a fresh answer");
    evaluate(&w, 2);
    let b = store::read(&w.store, |r| r.blockers(Some(t))).unwrap();
    assert_eq!(b[0].state, BlockerState::Satisfied, "an unknown keeps it");
    assert!(refused(&w), "no answer is not a fresh answer");
    evaluate(&w, 1);
    assert!(!refused(&w), "answered again");
}

/// P26 U5: each refusal names the caller with the right article
/// ("an unattributed caller", "an agent caller", "a hook caller").
#[test]
fn trust_refusals_use_the_callers_article() {
    let w = World::new();
    for source in [
        Source::Unattributed,
        Source::Hook,
        Source::Agent,
        Source::AgentRequested,
    ] {
        let caller = Caller {
            session: None,
            source,
        };
        let who = format!("{} {source} caller cannot ", source.article());
        let e =
            super::require_command_trust(&caller, &update(false, Some(CHECK), None)).unwrap_err();
        assert!(e.message.starts_with(&who), "{e:?}");
        if !source.is_explicit() {
            let e = super::require_command_trust(&caller, &update(true, None, None)).unwrap_err();
            assert!(
                e.message.starts_with(&format!("{who}set a delete command")),
                "{e:?}"
            );
            let e = w
                .svc()
                .register_with(&caller, &cloud_req(API), &update(true, None, None))
                .unwrap_err();
            assert!(
                e.message
                    .starts_with(&format!("{who}register a new cloud object")),
                "{e:?}"
            );
        }
    }
}
