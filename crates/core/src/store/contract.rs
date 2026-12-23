//! `assert_store_contract` (design §3.6; P02-TS01): the behaviors every
//! [`Store`] must show, run against `InMemoryStore` here and against
//! `SqliteStore` in the facade's tests.
//!
//! The SQLite-only half of TS01 (the `action_log` triggers refuse raw
//! `UPDATE` and `DELETE`) lives with `SqliteStore`, because the port itself
//! offers no way to change or remove an entry.

use std::path::PathBuf;

mod clean;
mod cloud;
mod db;
mod doctor;
mod hook;
mod hook_stats;
mod v16;

use super::{Store, read, write};
use crate::context::{Caller, SessionRef};
use crate::error::ErrorCode;
use crate::fakes::{FakeFs, FakeGit, FixedClock};
use crate::model::{
    Action, ActionRow, BlockerId, BlockerKind, BlockerState, ConditionKind, Harness, Liveness,
    NewBlocker, NewObject, NoteRow, ObjectId, ObjectPlanes, SessionId, SessionLinkRow,
    SessionProcess, Source, StartSource, Status, StatusUpdate,
};
use crate::ports::Ports;
use crate::service::{BlockerSpec, HostFacts, ListQuery, RegisterRequest, Scope, Services};
use crate::types::{RawLocator, builtin_registry};

struct World {
    fs: FakeFs,
    git: FakeGit,
    clock: FixedClock,
    host: HostFacts,
    types: crate::types::TypeRegistry,
}

impl World {
    fn new() -> Self {
        let fs = FakeFs::new();
        fs.dir("/w");
        Self {
            fs,
            git: FakeGit::new(),
            clock: FixedClock::default_start(),
            host: HostFacts {
                hostname: "host-a".to_owned(),
                os_user: "sam".to_owned(),
                brot_version: "0.2.0".to_owned(),
            },
            types: builtin_registry(),
        }
    }

    fn services<'a>(&'a self, store: &'a dyn Store) -> Services<'a> {
        Services {
            store,
            types: &self.types,
            ports: Ports {
                fs: &self.fs,
                git: &self.git,
            },
            clock: &self.clock,
            host: &self.host,
        }
    }
}

fn caller(source: Source, session: Option<&str>) -> Caller {
    Caller {
        session: session.map(|s| SessionRef::Harness(Harness::ClaudeCode, s.to_owned())),
        source,
    }
}

fn file(input: &str) -> RegisterRequest {
    RegisterRequest {
        type_key: "file".to_owned(),
        raw: RawLocator::new(input, PathBuf::from("/w")),
        origin: format!("argv:brot object register {input} --type file"),
        note: None,
        blockers: Vec::new(),
    }
}

/// Run every store behavior against stores made by `make` (one per case).
///
/// # Panics
/// On the first behavior the store does not show.
pub fn assert_store_contract<S: Store>(make: impl Fn() -> S) {
    idempotent_registration(&make());
    trust_derivation(&make());
    needs_validation_rules(&make());
    action_log_is_append_only(&make());
    newest_action_is_the_highest_id_of_its_kind(&make());
    write_rolls_back_on_error(&make());
    sessions_and_scope(&make());
    action_entries_carry_identity(&make());
    blockers_drive_status(&make());
    primitives_round_trip(&make());
    primitives_enforce_constraints(&make());
    status_checked_at_tracks_checks(&make());
    clean::run(&make);
    db::run(&make);
    doctor::run(&make);
    hook::run(&make);
    hook_stats::run(&make);
    v16::run(&make);
    scope_walk_worked_example(&make());
    scope_walk_terminates_on_cycles(&make());
    session_primitives_round_trip(&make());
    session_link_constraints(&make());
    scope_and_liveness_services(&make());
    only_intent_actions_widen_the_scope(&make());
    blocker_evaluations_round_trip(&make());
    session_objects_ignore_evaluation_actions(&make());
    commands_round_trip(&make());
    provenance_round_trip(&make());
    cloud::run(&make);
    hook_coalescing_and_idempotency(&make());
    reconcile_cas_aborts_on_coalesced_hook_repeat(&make());
    delivery_key_uniqueness_and_rollback(&make());
    v13_bump_registration_clamps_reverse_order_timestamps(&make());
    v13_counters_fail_cleanly_on_i64_max_overflow(&make());
    v13_lifetime_boundaries_and_false_boundaries(&make());
    v13_hook_with_note_or_blocker_never_revives_terminal_pr(&make());
    v13_reconcile_superseded_counts_and_cadence_guard(&make());
    v14_reconcile_superseded_failed_probe_withholds_cadence_and_blocks_reopen_during_cleaning(
        &make(),
    );
    v13_failed_dispatcher_retry_with_same_delivery_key(&make());
}

/// P36: `set_provenance` writes the four migration-14 columns, every read and
/// snapshot returns them, clearing `needs_validation` via `set_status` clears
/// `validation_reason`, and a missing object is refused.
fn provenance_round_trip(store: &dyn Store) {
    use crate::model::{ObjectProvenance, ValidationReason};
    let w = World::new();
    let svc = w.services(store);
    let o = svc
        .register(&caller(Source::Hook, Some("s1")), &file("p"))
        .expect("register")
        .object
        .id;
    let row = read(store, |r| r.object(o)).expect("read").expect("row");
    assert!(row.needs_validation);
    assert_eq!(
        row.provenance.validation_reason,
        Some(ValidationReason::HookCapture)
    );

    let p = ObjectProvenance {
        validation_reason: Some(ValidationReason::HookCapture),
        creation_sha: Some("1111111111111111111111111111111111111111".to_owned()),
        repo_common_dir: Some("/repo/.git".to_owned()),
        creation_proving: true,
    };
    write(store, |tx| tx.set_provenance(o, &p)).expect("set provenance");
    let row = read(store, |r| r.object(o)).expect("read").expect("row");
    assert_eq!(row.provenance, p);
    let by_loc = read(store, |r| r.object_by_locator("file", &row.locator_key))
        .expect("read")
        .expect("row");
    assert_eq!(by_loc.provenance, p);
    let snap = read(store, |r| r.snapshot()).expect("snapshot");
    let exported = &snap.tables["objects"][0];
    assert_eq!(exported["validation_reason"], "hook-capture");
    assert_eq!(
        exported["creation_sha"],
        "1111111111111111111111111111111111111111"
    );
    assert_eq!(exported["repo_common_dir"], "/repo/.git");
    assert_eq!(exported["creation_proving"], 1);

    // Clearing needs_validation via set_status clears validation_reason while preserving
    // creation_sha / repo_common_dir / creation_proving.
    write(store, |tx| {
        tx.set_status(
            o,
            &StatusUpdate {
                status: Status::Active,
                reason: "validated".to_owned(),
                needs_validation: false,
                checked_at: "2026-12-19T10:00:01.000Z".to_owned(),
                now: "2026-12-19T10:00:01.000Z".to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            },
        )
    })
    .expect("validate");
    let validated = read(store, |r| r.object(o)).expect("read").expect("row");
    assert!(!validated.needs_validation);
    assert_eq!(validated.provenance.validation_reason, None);
    assert_eq!(
        validated.provenance.creation_sha.as_deref(),
        Some("1111111111111111111111111111111111111111")
    );
    assert!(validated.provenance.creation_proving);

    let missing = write(store, |tx| tx.set_provenance(ObjectId(999), &p));
    assert!(missing.is_err(), "no such object");
}

/// P06: `set_commands` writes the three command columns as given, every
/// read returns them, the snapshot exports them, and a missing object is
/// refused.
fn commands_round_trip(store: &dyn Store) {
    use crate::model::ObjectCommands;
    let w = World::new();
    let svc = w.services(store);
    let o = svc
        .register(&caller(Source::Human, None), &file("c"))
        .expect("register")
        .object
        .id;
    let row = read(store, |r| r.object(o)).expect("read").expect("row");
    assert_eq!(row.commands, ObjectCommands::default());
    let c = ObjectCommands {
        delete_command: Some(r#"["gcloud","delete","x"]"#.to_owned()),
        check_command: Some(r#"["check","x"]"#.to_owned()),
        check_timeout_ms: Some(1500),
    };
    write(store, |tx| {
        tx.set_commands(o, &c, "2026-11-12T10:00:00.000Z")
    })
    .expect("set");
    let row = read(store, |r| r.object(o)).expect("read").expect("row");
    assert_eq!(row.commands, c);
    assert_eq!(row.updated_at, "2026-11-12T10:00:00.000Z");
    let by_locator = read(store, |r| r.object_by_locator("file", &row.locator_key))
        .expect("read")
        .expect("row");
    assert_eq!(by_locator.commands, c);
    assert_eq!(
        read(store, |r| r.objects(None)).expect("all")[0].commands,
        c
    );
    let snap = read(store, |r| r.snapshot()).expect("snapshot");
    let exported = &snap.tables["objects"][0];
    assert_eq!(exported["check_command"], r#"["check","x"]"#);
    assert_eq!(exported["delete_command"], r#"["gcloud","delete","x"]"#);
    assert_eq!(exported["check_timeout_ms"], 1500);
    write(store, |tx| {
        tx.set_commands(o, &ObjectCommands::default(), "2026-11-12T10:00:01.000Z")
    })
    .expect("clear");
    let row = read(store, |r| r.object(o)).expect("read").expect("row");
    assert_eq!(row.commands, ObjectCommands::default());
    let missing = write(store, |tx| {
        tx.set_commands(ObjectId(999), &c, "2026-11-12T10:00:02.000Z")
    });
    assert!(missing.is_err(), "no such object");
}

/// Review D4: a session that only evaluated an object does not count or
/// list it (`objects(Some(session))`, `session list`, `session view`).
fn session_objects_ignore_evaluation_actions(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let owner = caller(Source::Agent, Some("owner"));
    let o = svc
        .register(&owner, &file("o"))
        .expect("register")
        .object
        .id;
    svc.blocker_add(
        &owner,
        o,
        &BlockerSpec::Checked {
            condition: ConditionKind::PathAbsent,
            reference: "/w/absent".to_owned(),
            base: None,
        },
        std::path::Path::new("/w"),
    )
    .expect("blocker");
    // Evaluation never creates the caller's session (review E4), so the
    // evaluating session exists before it evaluates.
    write(store, |tx| {
        tx.insert_session(
            &Harness::ClaudeCode.slug(),
            "evaluator",
            crate::model::StartSource::Startup,
            "2026-11-12T09:00:00.000Z",
        )
    })
    .expect("session");
    let evaluator = caller(Source::Agent, Some("evaluator"));
    let evals = svc
        .blocker_evaluate(
            &evaluator,
            Scope::All,
            &crate::fakes::FakeForge::new(),
            crate::service::NO_CHECKS,
        )
        .expect("evaluate");
    assert!(evals[0].changed, "a blocker-evaluate action was logged");
    let e = read(store, |r| {
        r.session_by_harness(&Harness::ClaudeCode.slug(), "evaluator")
    })
    .expect("read")
    .expect("the evaluating session exists")
    .id;
    assert!(
        read(store, |r| r.objects(Some(e)))
            .expect("read")
            .is_empty()
    );
    let listed = svc.session_list().expect("list");
    let row = listed.iter().find(|s| s.id == e).expect("listed");
    assert_eq!(row.objects, 0);
    let view = svc.session_view(&SessionRef::Id(e)).expect("view");
    assert!(view.object_ids.is_empty());
}

fn idempotent_registration(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let human = caller(Source::Human, None);
    let first = svc
        .register(&human, &file("out.csv"))
        .expect("first register");
    let second = svc
        .register(&human, &file("/w/./out.csv"))
        .expect("second register");
    assert!(
        first.created && !second.created,
        "idempotent on (type, locator)"
    );
    assert_eq!(first.object.id, second.object.id);
    assert_eq!(second.object.registrations, 2);
    assert_eq!(second.object.locator, "/w/out.csv");
    assert_eq!(second.object.status, Status::Active);
    assert_ne!(first.registration, second.registration);

    let dir = RegisterRequest {
        type_key: "directory".to_owned(),
        ..file("out.csv")
    };
    let d = svc.register(&human, &dir).expect("directory register");
    assert!(
        d.created,
        "the same path under another type is another object"
    );
    assert_ne!(d.object.id, first.object.id);

    let all = svc
        .object_list(&human, &ListQuery::default())
        .expect("list");
    assert_eq!(all.len(), 2);
    let registers = read(store, |r| r.actions(None))
        .expect("actions")
        .iter()
        .filter(|a| a.action == Action::Register)
        .count();
    assert_eq!(registers, 3, "one register action per registration");
}

fn trust_derivation(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let steps = [
        (caller(Source::Unattributed, None), Source::Unattributed),
        (caller(Source::Hook, Some("s1")), Source::Hook),
        (caller(Source::Agent, Some("s1")), Source::Agent),
        (
            caller(Source::AgentRequested, Some("s1")),
            Source::AgentRequested,
        ),
        (caller(Source::Hook, Some("s2")), Source::AgentRequested),
        (caller(Source::Human, None), Source::Human),
        (caller(Source::Agent, Some("s2")), Source::Human),
    ];
    for (i, (who, expected)) in steps.iter().enumerate() {
        let r = svc.register(who, &file("t.txt")).expect("register");
        assert_eq!(r.object.trust, Some(*expected), "trust after step {i}");
        assert_eq!(r.object.registrations, i + 1);
    }
}

fn needs_validation_rules(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let hook = caller(Source::Hook, Some("s1"));
    let unattributed = caller(Source::Unattributed, None);
    let agent = caller(Source::Agent, Some("s1"));
    let human = caller(Source::Human, None);

    let a = svc.register(&hook, &file("a")).expect("hook");
    assert!(
        a.object.needs_validation,
        "hook-only object needs validation"
    );
    let a = svc
        .register(&unattributed, &file("a"))
        .expect("unattributed");
    assert!(a.object.needs_validation, "unattributed does not validate");
    let a = svc.register(&agent, &file("a")).expect("agent");
    assert!(
        !a.object.needs_validation,
        "explicit agent registration validates"
    );

    let b = svc
        .register(&unattributed, &file("b"))
        .expect("unattributed");
    assert!(
        b.object.needs_validation,
        "unattributed-only object needs validation"
    );

    let c = svc.register(&hook, &file("c")).expect("hook");
    let v = svc
        .object_validate(&human, c.object.id, false)
        .expect("validate");
    assert!(!v.needs_validation);
    assert_eq!(v.status, Status::Active);
    let c = svc.register(&hook, &file("c")).expect("hook again");
    assert!(
        !c.object.needs_validation,
        "a validated object stays validated"
    );

    let d = svc.register(&human, &file("d")).expect("human");
    assert!(!d.object.needs_validation);
    let d = svc.register(&hook, &file("d")).expect("hook after human");
    assert!(
        !d.object.needs_validation,
        "a hook never re-flags an object"
    );

    let e = svc.register(&hook, &file("e")).expect("hook");
    let k = svc
        .object_validate(&agent, e.object.id, true)
        .expect("keep");
    assert_eq!((k.status, k.needs_validation), (Status::Keep, false));
    let validations = read(store, |r| r.actions(Some(e.object.id)))
        .expect("actions")
        .iter()
        .filter(|a| a.action == Action::Validate)
        .count();
    assert_eq!(validations, 1, "validation is logged");
}

fn action_log_is_append_only(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let human = caller(Source::Human, None);
    let o = svc
        .register(&human, &file("x"))
        .expect("register")
        .object
        .id;
    let before = read(store, |r| r.actions(None)).expect("actions");
    svc.object_note(&human, o, "first").expect("note");
    svc.object_update(&human, o, Status::Keep).expect("keep");
    svc.register(&human, &file("y")).expect("register");
    let after = read(store, |r| r.actions(None)).expect("actions");
    assert_eq!(after.len(), before.len() + 3);
    assert_eq!(
        &after[..before.len()],
        &before[..],
        "earlier entries unchanged"
    );
    let ids: Vec<_> = after.iter().map(|a| a.id).collect();
    let mut sorted = ids.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(ids, sorted, "IDs strictly increase");
}

/// P09-T06: `newest_action` returns the entry of that kind with the
/// highest ID, the same row a scan of the whole log finds, and `None` when
/// there is none.
fn newest_action_is_the_highest_id_of_its_kind(store: &dyn Store) {
    use crate::model::Action;
    let w = World::new();
    let svc = w.services(store);
    let human = caller(Source::Human, None);
    assert_eq!(
        read(store, |r| r.newest_action(Action::Note)).expect("read"),
        None
    );
    let o = svc
        .register(&human, &file("x"))
        .expect("register")
        .object
        .id;
    svc.object_note(&human, o, "first").expect("note");
    svc.register(&human, &file("y")).expect("register");
    svc.object_note(&human, o, "second").expect("note");
    svc.register(&human, &file("z")).expect("register");
    let all = read(store, |r| r.actions(None)).expect("actions");
    for kind in [Action::Note, Action::Register] {
        let newest = read(store, |r| r.newest_action(kind)).expect("read");
        let scanned = all.iter().rev().find(|a| a.action == kind).cloned();
        assert!(scanned.is_some());
        assert_eq!(newest, scanned, "{kind}");
    }
    assert_eq!(
        read(store, |r| r.newest_action(Action::Import)).expect("read"),
        None
    );
}

fn write_rolls_back_on_error(store: &dyn Store) {
    let failed: Result<(), _> = write(store, |tx| {
        tx.insert_object(&NewObject {
            type_key: "file".to_owned(),
            subtype: None,
            locator_key: "file:/w/never".to_owned(),
            locator_json: "{\"path\":\"/w/never\"}".to_owned(),
            status: Status::Active,
            needs_validation: false,
            status_reason: "registered".to_owned(),
            now: "2026-11-12T09:00:00.000Z".to_owned(),
            planes: ObjectPlanes::ephemeral_unknown(),
        })?;
        Err(crate::error::BrotError::new(ErrorCode::Usage, "abort"))
    });
    assert_eq!(failed.map_err(|e| e.code), Err(ErrorCode::Usage));
    let found = read(store, |r| r.object_by_locator("file", "file:/w/never")).expect("read");
    assert!(found.is_none(), "an aborted write leaves nothing behind");

    let w = World::new();
    let svc = w.services(store);
    let mut req = file("z");
    req.blockers.push(BlockerSpec::Checked {
        condition: ConditionKind::ObjectCleaned,
        reference: "obj_999".to_owned(),
        base: None,
    });
    let err = svc
        .register(&caller(Source::Human, None), &req)
        .expect_err("unknown blocker target");
    assert_eq!(err.code, ErrorCode::NotFound);
    let found = read(store, |r| r.object_by_locator("file", "file:/w/z")).expect("read");
    assert!(found.is_none(), "a failed register leaves no object");
    let sessions = read(store, |r| r.sessions()).expect("sessions");
    assert!(sessions.is_empty());
}

fn sessions_and_scope(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let a = caller(Source::Agent, Some("A"));
    let b = caller(Source::Agent, Some("B"));
    let oa = svc.register(&a, &file("a")).expect("a").object.id;
    let ob = svc.register(&b, &file("b")).expect("b").object.id;
    svc.register(&a, &file("a")).expect("a again");

    let sessions = svc.session_list().expect("sessions");
    assert_eq!(sessions.len(), 2, "a session is created once, on first use");
    assert_eq!(sessions[0].start_source, Some(StartSource::Unknown));
    assert_eq!(sessions[0].harness_session_id, "A");
    assert_eq!(sessions[0].objects, 1);

    let ids = |c: &Caller, scope| {
        svc.object_list(
            c,
            &ListQuery {
                scope,
                ..ListQuery::default()
            },
        )
        .expect("list")
        .iter()
        .map(|o| o.id)
        .collect::<Vec<_>>()
    };
    assert_eq!(ids(&a, Scope::Caller), vec![oa], "D-7: own objects only");
    assert_eq!(ids(&b, Scope::Caller), vec![ob]);
    assert_eq!(ids(&a, Scope::All), vec![oa, ob]);
    assert_eq!(
        ids(&caller(Source::Human, None), Scope::Caller),
        vec![oa, ob],
        "FR-OBJ-13a: no session sees all"
    );
    assert!(ids(&caller(Source::Agent, Some("unseen")), Scope::Caller).is_empty());

    let by_id = Caller {
        session: Some(SessionRef::Id(sessions[1].id)),
        source: Source::Agent,
    };
    svc.object_note(&by_id, oa, "from B")
        .expect("note by ses id");
    assert_eq!(
        ids(&b, Scope::Caller),
        vec![oa, ob],
        "any action brings an object into scope"
    );
    let missing = Caller {
        session: Some(SessionRef::Id(crate::model::SessionId(99))),
        source: Source::Agent,
    };
    let err = svc
        .register(&missing, &file("q"))
        .expect_err("unknown ses id");
    assert_eq!(err.code, ErrorCode::NotFound);
}

fn action_entries_carry_identity(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let machine = read(store, |r| r.machine_id()).expect("machine id");
    assert_eq!(machine.len(), 36, "machine_id is a UUID: {machine}");
    assert_eq!(
        read(store, |r| r.machine_id()).expect("again"),
        machine,
        "stable"
    );

    let o = svc
        .register(&caller(Source::AgentRequested, Some("S")), &file("m"))
        .expect("register")
        .object
        .id;
    let acts = read(store, |r| r.actions(Some(o))).expect("actions");
    let a = &acts[0];
    assert_eq!(a.action, Action::Register);
    assert_eq!(a.trust, Source::AgentRequested);
    assert_eq!(a.harness, Some(Harness::ClaudeCode.slug()));
    assert!(a.session_id.is_some());
    assert_eq!(
        (
            a.hostname.as_str(),
            a.os_user.as_str(),
            a.brot_version.as_str()
        ),
        ("host-a", "sam", "0.2.0")
    );
    assert_eq!(a.machine_id, machine);
    assert!(a.ts.ends_with('Z') && a.ts.len() == 24, "{}", a.ts);
    let detail: serde_json::Value = serde_json::from_str(&a.detail).expect("detail is JSON");
    assert_eq!(detail["source"], "agent-requested");
}

fn blockers_drive_status(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let human = caller(Source::Human, None);
    let o = svc
        .register(&human, &file("p"))
        .expect("register")
        .object
        .id;
    let pr = BlockerSpec::Checked {
        condition: ConditionKind::PrMergedOrClosed,
        reference: "HTTPS://GitHub.com/o/x/pull/7/files".to_owned(),
        base: None,
    };
    let b1 = svc.blocker_add(&human, o, &pr, "/w".as_ref()).expect("add");
    assert_eq!(
        b1.reference.as_deref(),
        Some("https://github.com/o/x/pull/7")
    );
    let agent = BlockerSpec::Agent {
        text: "wait for the demo".to_owned(),
        reference: None,
    };
    let b2 = svc
        .blocker_add(&human, o, &agent, "/w".as_ref())
        .expect("add");
    let view = svc.object_view(o).expect("view");
    assert_eq!(view.summary.status, Status::Blocked);
    assert_eq!(view.summary.status_reason, "2 open blockers");

    let listed = svc.blocker_list(&human, Scope::Caller).expect("list");
    assert_eq!(
        listed.iter().map(|b| b.id).collect::<Vec<_>>(),
        vec![b2.id, b1.id],
        "agent kind first"
    );

    svc.blocker_resolve(&human, b1.id, Some("merged"))
        .expect("resolve");
    let r2 = svc.blocker_resolve(&human, b2.id, None).expect("resolve");
    assert_eq!(r2.state, BlockerState::Resolved);
    let again = svc
        .blocker_resolve(&human, b2.id, None)
        .expect("resolve again");
    assert_eq!(again, r2, "resolving a resolved blocker changes nothing");
    let view = svc.object_view(o).expect("view");
    assert_eq!(
        (view.summary.status, view.summary.status_reason.as_str()),
        (Status::Active, "no open blockers")
    );
    assert!(
        svc.blocker_list(&human, Scope::Caller)
            .expect("list")
            .is_empty()
    );

    svc.object_update(&human, o, Status::Keep).expect("keep");
    svc.blocker_add(&human, o, &agent, "/w".as_ref())
        .expect("add");
    assert_eq!(
        svc.object_view(o).expect("view").summary.status,
        Status::Keep
    );
    let unpinned = svc
        .object_update(&human, o, Status::Active)
        .expect("active");
    assert_eq!(unpinned.status, Status::Blocked);
    let err = svc.object_view(ObjectId(999)).expect_err("unknown object");
    assert_eq!(err.code, ErrorCode::NotFound);
}

fn primitives_round_trip(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let human = caller(Source::Human, None);
    let mut req = file("q");
    req.note = Some("made by a test".to_owned());
    let a = svc.register(&human, &req).expect("register").object.id;
    let b = svc
        .register(&human, &file("r"))
        .expect("register")
        .object
        .id;
    svc.object_link(&human, a, b).expect("link");
    svc.object_link(&human, a, b).expect("link is idempotent");
    let view = svc.object_view(a).expect("view");
    assert_eq!(view.depends_on, vec![b]);
    assert_eq!(view.notes.len(), 1);
    assert_eq!(view.notes[0].body, "made by a test");
    assert_eq!(view.locator_fields["path"], "/w/q");
    assert_eq!(
        view.registration_list[0].origin,
        "argv:brot object register q --type file"
    );
    assert_eq!(svc.object_view(b).expect("view").depended_on_by, vec![a]);

    let sid = read(store, |r| r.sessions()).expect("sessions");
    assert!(sid.is_empty(), "human calls create no session");
    let s = write(store, |tx| {
        tx.insert_session(
            &Harness::Codex.slug(),
            "t-1",
            StartSource::Startup,
            "2026-11-12T09:00:00.000Z",
        )
    })
    .expect("insert session");
    let dup = write(store, |tx| {
        tx.insert_session(
            &Harness::Codex.slug(),
            "t-1",
            StartSource::Startup,
            "2026-11-12T09:00:00.000Z",
        )
    });
    assert!(dup.is_err(), "(harness, harness_session_id) is unique");
    let detail = svc.session_view(&SessionRef::Id(s)).expect("session view");
    assert_eq!(detail.summary.harness, Harness::Codex);
    assert!(detail.object_ids.is_empty());
}

type Primitive = dyn Fn(&mut dyn super::StoreTx) -> super::StoreResult<()>;

/// The schema's constraints hold for the raw primitives too: each refused
/// write fails with `BROT101` on every store, never `Ok`.
fn primitives_enforce_constraints(store: &dyn Store) {
    const NOW: &str = "2026-11-12T09:00:00.000Z";
    let new_object = |key: &str| NewObject {
        type_key: "file".to_owned(),
        subtype: None,
        locator_key: format!("file:/w/{key}"),
        locator_json: format!("{{\"path\":\"/w/{key}\"}}"),
        status: Status::Active,
        needs_validation: false,
        status_reason: "registered".to_owned(),
        now: NOW.to_owned(),
        planes: ObjectPlanes::ephemeral_unknown(),
    };
    let (a, b, s) = write(store, |tx| {
        let a = tx.insert_object(&new_object("a"))?;
        let b = tx.insert_object(&new_object("b"))?;
        let s = tx.insert_session(&Harness::Codex.slug(), "c-1", StartSource::Startup, NOW)?;
        Ok((a, b, s))
    })
    .expect("seed");
    let blocker = write(store, |tx| {
        tx.insert_blocker(
            a,
            &NewBlocker {
                kind: BlockerKind::Agent,
                condition: None,
                reference: None,
                text: Some("wait".to_owned()),
            },
            Some(s),
            NOW,
        )
    })
    .expect("seed blocker");
    let missing_o = ObjectId(999);
    let missing_s = SessionId(999);
    let agent = |text: &str| NewBlocker {
        kind: BlockerKind::Agent,
        condition: None,
        reference: None,
        text: Some(text.to_owned()),
    };
    let action = |object: Option<ObjectId>, session: Option<SessionId>| ActionRow {
        id: None,
        ts: NOW.to_owned(),
        action: Action::Note,
        object_id: object,
        session_id: session,
        harness: None,
        trust: Source::Human,
        hostname: "h".to_owned(),
        machine_id: "m".to_owned(),
        os_user: "u".to_owned(),
        brot_version: "0.2.0".to_owned(),
        detail: "{}".to_owned(),
    };
    let note = |object: ObjectId, session: Option<SessionId>| NoteRow {
        object_id: object,
        session_id: session,
        body: "n".to_owned(),
        created_at: NOW.to_owned(),
    };

    let refused: Vec<(&str, Box<Primitive>)> = vec![
        (
            "self-link",
            Box::new(move |tx| tx.insert_object_link(a, a, NOW).map(drop)),
        ),
        (
            "link to a missing object",
            Box::new(move |tx| tx.insert_object_link(a, missing_o, NOW).map(drop)),
        ),
        (
            "link from a missing object",
            Box::new(move |tx| tx.insert_object_link(missing_o, a, NOW).map(drop)),
        ),
        (
            "resolve a missing blocker",
            Box::new(move |tx| tx.resolve_blocker(BlockerId(999), None, None, NOW)),
        ),
        (
            "resolve with a missing session",
            Box::new(move |tx| tx.resolve_blocker(blocker, Some(missing_s), None, NOW)),
        ),
        (
            "status of a missing object",
            Box::new(move |tx| {
                tx.set_status(
                    missing_o,
                    &StatusUpdate {
                        status: Status::Keep,
                        reason: "pinned".to_owned(),
                        needs_validation: false,
                        now: NOW.to_owned(),
                        checked_at: NOW.to_owned(),
                        planes: ObjectPlanes::for_initial_status(Status::Keep, NOW),
                    },
                )
            }),
        ),
        (
            "registration of a missing object",
            Box::new(move |tx| {
                tx.insert_registration(missing_o, None, Source::Human, "o", NOW)
                    .map(drop)
            }),
        ),
        (
            "registration with a missing session",
            Box::new(move |tx| {
                tx.insert_registration(a, Some(missing_s), Source::Agent, "o", NOW)
                    .map(drop)
            }),
        ),
        (
            "note on a missing object",
            Box::new(move |tx| tx.insert_note(&note(missing_o, None))),
        ),
        (
            "note with a missing session",
            Box::new(move |tx| tx.insert_note(&note(a, Some(missing_s)))),
        ),
        (
            "blocker on a missing object",
            Box::new(move |tx| {
                tx.insert_blocker(missing_o, &agent("x"), None, NOW)
                    .map(drop)
            }),
        ),
        (
            "blocker with a missing session",
            Box::new(move |tx| {
                tx.insert_blocker(a, &agent("x"), Some(missing_s), NOW)
                    .map(drop)
            }),
        ),
        (
            "checked blocker without a condition",
            Box::new(move |tx| {
                tx.insert_blocker(
                    a,
                    &NewBlocker {
                        kind: BlockerKind::Checked,
                        condition: None,
                        reference: None,
                        text: None,
                    },
                    None,
                    NOW,
                )
                .map(drop)
            }),
        ),
        (
            "action on a missing object",
            Box::new(move |tx| tx.append_action(&action(Some(missing_o), None)).map(drop)),
        ),
        (
            "action with a missing session",
            Box::new(move |tx| {
                tx.append_action(&action(Some(a), Some(missing_s)))
                    .map(drop)
            }),
        ),
    ];
    let before = read(store, |r| {
        Ok((
            r.object_links(a)?,
            r.blockers(None)?,
            r.registrations(a)?,
            r.notes(a)?,
            r.actions(None)?,
        ))
    })
    .expect("snapshot");
    let accepted: Vec<String> = refused
        .iter()
        .filter_map(|(label, f)| {
            let got = write(store, |tx| f(tx)).map_err(|e| e.code);
            (got != Err(ErrorCode::Io)).then(|| format!("{label}: {got:?}"))
        })
        .collect();
    assert!(
        accepted.is_empty(),
        "must be refused with BROT101: {accepted:#?}"
    );
    let after = read(store, |r| {
        Ok((
            r.object_links(a)?,
            r.blockers(None)?,
            r.registrations(a)?,
            r.notes(a)?,
            r.actions(None)?,
        ))
    })
    .expect("snapshot");
    assert_eq!(after, before, "refused writes change nothing");

    assert_eq!(
        write(store, |tx| tx.insert_object_link(a, b, NOW)),
        Ok(true)
    );
    assert_eq!(
        write(store, |tx| tx.insert_object_link(a, b, NOW)),
        Ok(false),
        "a duplicate link is Ok(false), not an error"
    );
    write(store, |tx| {
        tx.resolve_blocker(blocker, Some(s), Some("done"), NOW)
    })
    .expect("resolve an existing blocker");
}

/// FR-OBJ-4b, design §2: a write that neither changes the status nor checks
/// it (note, validate) moves `updated_at` but leaves `status_checked_at`
/// alone.
fn status_checked_at_tracks_checks(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let human = caller(Source::Human, None);
    let first = svc
        .register(&human, &file("out.csv"))
        .expect("register")
        .object;
    let noted = svc
        .object_note(&human, first.id, "still here")
        .expect("note");
    assert_eq!(noted.status_checked_at, first.status_checked_at);
    assert!(noted.updated_at > first.updated_at);
    let validated = svc
        .object_validate(&human, first.id, false)
        .expect("validate");
    assert_eq!(validated.status_checked_at, first.status_checked_at);
    assert!(validated.updated_at > noted.updated_at);
}

const T0: &str = "2026-11-12T09:00:00.000Z";

/// Insert one session per name, in order (`ses_1`, `ses_2`, …).
fn sessions(store: &dyn Store, names: &[&str]) -> Vec<SessionId> {
    write(store, |tx| {
        names
            .iter()
            .map(|n| tx.insert_session(&Harness::ClaudeCode.slug(), n, StartSource::Startup, T0))
            .collect::<Result<Vec<_>, _>>()
    })
    .expect("insert sessions")
}

fn link(src: SessionId, dst: SessionId, kind: &str, link_source: &str) -> SessionLinkRow {
    SessionLinkRow {
        src,
        dst,
        kind: kind.to_owned(),
        link_source: link_source.to_owned(),
        rule: "test".to_owned(),
    }
}

fn add_links(store: &dyn Store, links: &[SessionLinkRow]) {
    write(store, |tx| {
        for l in links {
            assert!(tx.insert_session_link(l, T0)?, "new link {l:?}");
        }
        Ok(())
    })
    .expect("insert links");
}

fn related_ids(store: &dyn Store, s: SessionId) -> Vec<ObjectId> {
    read(store, |r| r.related_objects(s))
        .expect("related objects")
        .iter()
        .map(|o| o.id)
        .collect()
}

/// P03-TS01 (design §7 worked example): A registers obj_1; B continues A;
/// B spawned S, which registers obj_2; F forked from B registers obj_3.
fn scope_walk_worked_example(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let ses = sessions(store, &["A", "B", "S", "F", "lonely"]);
    let (a, b, sub, f, lonely) = (ses[0], ses[1], ses[2], ses[3], ses[4]);
    add_links(
        store,
        &[
            link(b, a, "continues", "inferred"),
            link(b, sub, "spawned", "hook"),
            link(f, b, "forked_from", "hook"),
        ],
    );
    let o1 = svc
        .register(&caller(Source::Agent, Some("A")), &file("1"))
        .expect("1")
        .object
        .id;
    let o2 = svc
        .register(&caller(Source::Agent, Some("S")), &file("2"))
        .expect("2")
        .object
        .id;
    let o3 = svc
        .register(&caller(Source::Agent, Some("F")), &file("3"))
        .expect("3")
        .object
        .id;

    let walk = |s| read(store, |r| r.related_sessions(s)).expect("walk");
    assert_eq!(walk(a), vec![a]);
    assert_eq!(walk(b), vec![a, b, sub], "continues back, spawned down");
    assert_eq!(walk(sub), vec![sub]);
    assert_eq!(walk(f), vec![f], "forked_from is never followed");
    assert_eq!(related_ids(store, a), vec![o1]);
    assert_eq!(related_ids(store, b), vec![o1, o2]);
    assert_eq!(related_ids(store, sub), vec![o2]);
    assert_eq!(related_ids(store, f), vec![o3]);
    assert_eq!(
        walk(lonely),
        vec![lonely],
        "no link: the session alone (D-7)"
    );
    assert!(related_ids(store, lonely).is_empty());
    assert_eq!(
        walk(SessionId(99)),
        vec![SessionId(99)],
        "an unknown session walks to itself"
    );
    assert!(related_ids(store, SessionId(99)).is_empty());
}

/// P03-TS01: a link cycle terminates and visits each session once.
fn scope_walk_terminates_on_cycles(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let ses = sessions(store, &["x", "y", "z"]);
    let (x, y, z) = (ses[0], ses[1], ses[2]);
    add_links(
        store,
        &[
            link(x, y, "continues", "hook"),
            link(y, z, "spawned", "hook"),
            link(z, x, "continues", "human"),
            link(y, x, "spawned", "inferred"),
        ],
    );
    let oz = svc
        .register(&caller(Source::Agent, Some("z")), &file("z"))
        .expect("z")
        .object
        .id;
    let ox = svc
        .register(&caller(Source::Agent, Some("x")), &file("x"))
        .expect("x")
        .object
        .id;
    for s in [x, y, z] {
        assert_eq!(
            read(store, |r| r.related_sessions(s)).expect("walk"),
            vec![x, y, z]
        );
        assert_eq!(related_ids(store, s), vec![oz, ox]);
    }
}

fn session_primitives_round_trip(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let s = sessions(store, &["p"])[0];
    let id = svc
        .register(&caller(Source::Agent, Some("p")), &file("p"))
        .expect("p")
        .object
        .id;
    let row = read(store, |r| r.session(s))
        .expect("read")
        .expect("session");
    assert_eq!(
        (
            row.harness_pid,
            row.harness_pid_started,
            row.liveness_checked_at
        ),
        (None, None, None)
    );
    let process = SessionProcess {
        transcript_path: Some("/w/t.jsonl".to_owned()),
        harness_pid: Some(4242),
        harness_pid_started: Some("Thu Nov 12 09:00:00 2026".to_owned()),
    };
    write(store, |tx| {
        tx.set_session_process(s, &process)?;
        tx.set_session_liveness(s, Liveness::PresumedDead, "2026-11-12T10:00:00.000Z")?;
        tx.set_orphaned(id, true, "2026-11-12T10:00:00.001Z")
    })
    .expect("writes");
    let row = read(store, |r| r.session(s))
        .expect("read")
        .expect("session");
    assert_eq!(row.transcript_path, process.transcript_path);
    assert_eq!(row.harness_pid, Some(4242));
    assert_eq!(row.harness_pid_started, process.harness_pid_started);
    assert_eq!(row.liveness, Liveness::PresumedDead);
    assert_eq!(
        row.liveness_checked_at.as_deref(),
        Some("2026-11-12T10:00:00.000Z")
    );
    let o = read(store, |r| r.object(id))
        .expect("read")
        .expect("object");
    assert!(o.orphaned);
    assert_eq!(o.updated_at, "2026-11-12T10:00:00.001Z");
    write(store, |tx| {
        tx.set_orphaned(id, false, "2026-11-12T10:00:00.002Z")
    })
    .expect("clear");
    assert!(
        !read(store, |r| r.object(id))
            .expect("read")
            .expect("object")
            .orphaned
    );

    let missing = SessionId(99);
    assert!(
        write(store, |tx| tx.set_session_liveness(
            missing,
            Liveness::Ended,
            T0
        ))
        .is_err()
    );
    assert!(write(store, |tx| tx.set_session_process(missing, &process)).is_err());
    assert!(write(store, |tx| tx.set_orphaned(ObjectId(99), true, T0)).is_err());
}

fn session_link_constraints(store: &dyn Store) {
    let ses = sessions(store, &["l1", "l2"]);
    let (a, b) = (ses[0], ses[1]);
    let l = link(a, b, "continues", "human");
    assert!(write(store, |tx| tx.insert_session_link(&l, T0)).expect("first"));
    assert!(
        !write(store, |tx| tx.insert_session_link(&l, T0)).expect("again"),
        "an existing (src, dst, kind) is not added twice"
    );
    assert!(
        write(store, |tx| tx
            .insert_session_link(&link(a, b, "spawned", "hook"), T0))
        .expect("another kind"),
        "the kind is part of the key"
    );
    for bad in [
        link(a, a, "continues", "hook"),
        link(a, SessionId(99), "continues", "hook"),
        link(SessionId(99), a, "continues", "hook"),
        link(b, a, "parent", "hook"),
        link(b, a, "continues", "guess"),
    ] {
        let e = write(store, |tx| tx.insert_session_link(&bad, T0)).expect_err("refused");
        assert_eq!(e.code, ErrorCode::Io, "{bad:?}");
    }
    let links = read(store, |r| r.session_links(a)).expect("links");
    assert_eq!(links.len(), 2, "refused links left nothing behind");
    assert_eq!(links[0].link_source, "human");
}

/// P03-TS01 and TS04 above the primitives, so both stores run them: the
/// marker, the fork hint, cleanup state, liveness, orphans, and adoption.
fn scope_and_liveness_services(store: &dyn Store) {
    use crate::fakes::FakeLiveness;
    use crate::service::{CleanupState, DEFAULT_STALE_AFTER};

    let w = World::new();
    let svc = w.services(store);
    let ses = sessions(store, &["A", "B", "F"]);
    let (a, b, f) = (ses[0], ses[1], ses[2]);
    add_links(
        store,
        &[
            link(b, a, "continues", "inferred"),
            link(f, b, "forked_from", "hook"),
        ],
    );
    let o1 = svc
        .register(&caller(Source::Agent, Some("A")), &file("1"))
        .expect("1")
        .object
        .id;
    let listed = svc
        .object_list(&caller(Source::Agent, Some("B")), &ListQuery::default())
        .expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].via_inferred_link.as_deref(), Some("test"));
    let hints = svc
        .scope_hints(&caller(Source::Agent, Some("F")), Scope::Caller)
        .expect("hints");
    assert_eq!(hints.len(), 1);
    assert_eq!((hints[0].session, hints[0].objects), (Some(b), Some(1)));
    let summaries = svc.session_list().expect("sessions");
    assert_eq!(summaries[1].cleanup, CleanupState::Outstanding);
    assert_eq!(summaries[2].cleanup, CleanupState::Clean);

    let live = FakeLiveness::new();
    let o4 = svc
        .register(&caller(Source::Agent, Some("D")), &file("4"))
        .expect("4")
        .object
        .id;
    let d = read(store, |r| {
        r.session_by_harness(&Harness::ClaudeCode.slug(), "D")
    })
    .expect("read")
    .expect("D")
    .id;
    write(store, |tx| {
        for (s, path) in [(a, "/w/a.jsonl"), (d, "/w/d.jsonl")] {
            tx.set_session_process(
                s,
                &SessionProcess {
                    transcript_path: Some(path.to_owned()),
                    harness_pid: Some(7),
                    harness_pid_started: Some("then".to_owned()),
                },
            )?;
        }
        Ok(())
    })
    .expect("process facts");
    let stale = jiff::Timestamp::from_second(1_794_474_000 - 7 * 3600).expect("ts");
    live.modified_at("/w/a.jsonl", stale)
        .modified_at("/w/d.jsonl", stale);
    let report = svc
        .liveness_apply(&live, DEFAULT_STALE_AFTER)
        .expect("apply");
    assert_eq!(
        report.orphaned,
        vec![o4],
        "obj_1 is not an orphan: B is active and has it in scope"
    );
    assert!(
        read(store, |r| r.object(o4))
            .expect("read")
            .expect("o4")
            .orphaned
    );
    assert_eq!(
        read(store, |r| r.session(a))
            .expect("read")
            .expect("A")
            .liveness,
        Liveness::PresumedDead
    );
    write(store, |tx| tx.set_orphaned(o1, true, T0)).expect("flag");
    let adopted = svc
        .session_adopt(&caller(Source::Agent, Some("F")), &SessionRef::Id(a))
        .expect("adopt");
    assert_eq!(adopted.objects.len(), 1);
    assert!(
        !read(store, |r| r.object(o1))
            .expect("read")
            .expect("o1")
            .orphaned
    );
    assert_eq!(
        related_ids(store, f),
        vec![o1],
        "adoption brings it into F's scope"
    );
    assert!(
        svc.liveness_apply(&live, DEFAULT_STALE_AFTER)
            .expect("again")
            .orphaned
            .is_empty()
    );
}

/// As built (P03): an evaluate, doctor, check, import, or prune entry by
/// session X on session Y's object does not put it in X's scope; every
/// other action kind does.
fn only_intent_actions_widen_the_scope(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let y_obj = svc
        .register(&caller(Source::Agent, Some("Y")), &file("y"))
        .expect("y")
        .object
        .id;
    for (i, action) in Action::ALL.iter().enumerate() {
        let x = write(store, |tx| {
            let x = tx.insert_session(
                &Harness::Codex.slug(),
                &format!("x{i}"),
                StartSource::Startup,
                T0,
            )?;
            let machine_id = tx.machine_id()?;
            tx.append_action(&ActionRow {
                id: None,
                ts: T0.to_owned(),
                action: *action,
                object_id: Some(y_obj),
                session_id: Some(x),
                harness: Some(Harness::Codex.slug()),
                trust: Source::Agent,
                hostname: "h".to_owned(),
                machine_id,
                os_user: "u".to_owned(),
                brot_version: "0.3.0".to_owned(),
                detail: "{}".to_owned(),
            })?;
            Ok(x)
        })
        .expect("seed");
        let excluded = super::NON_SCOPING_ACTIONS.contains(action);
        let want = if excluded { vec![] } else { vec![y_obj] };
        assert_eq!(related_ids(store, x), want, "{action}");
    }
    assert_eq!(super::NON_SCOPING_ACTIONS.len(), 9);
}
/// P03-T05 (FR-STAT-8): `record_evaluation` stores the result, the time,
/// and the state, and refuses a missing blocker or an invalid result.
fn blocker_evaluations_round_trip(store: &dyn Store) {
    const NOW: &str = "2026-11-12T09:00:00.000Z";
    const LATER: &str = "2026-11-12T10:00:00.000Z";
    let (blocker, other) = write(store, |tx| {
        let o = tx.insert_object(&NewObject {
            type_key: "file".to_owned(),
            subtype: None,
            locator_key: "file:/w/e".to_owned(),
            locator_json: "{\"path\":\"/w/e\"}".to_owned(),
            status: Status::Active,
            needs_validation: false,
            status_reason: "registered".to_owned(),
            now: NOW.to_owned(),
            planes: ObjectPlanes::ephemeral_unknown(),
        })?;
        let checked = |r: &str| NewBlocker {
            kind: BlockerKind::Checked,
            condition: Some(ConditionKind::PathAbsent),
            reference: Some(r.to_owned()),
            text: None,
        };
        Ok((
            tx.insert_blocker(o, &checked("/w/e"), None, NOW)?,
            tx.insert_blocker(o, &checked("/w/f"), None, NOW)?,
        ))
    })
    .expect("seed");
    write(store, |tx| {
        tx.record_evaluation(blocker, "false", BlockerState::Open, NOW)
    })
    .expect("record false");
    let b = read(store, |r| r.blocker(blocker))
        .expect("read")
        .expect("row");
    assert_eq!(
        (
            b.state,
            b.last_result.as_deref(),
            b.last_evaluated_at.as_deref()
        ),
        (BlockerState::Open, Some("false"), Some(NOW))
    );
    write(store, |tx| {
        tx.record_evaluation(blocker, "true", BlockerState::Satisfied, LATER)
    })
    .expect("record true");
    let b = read(store, |r| r.blocker(blocker))
        .expect("read")
        .expect("row");
    assert_eq!(
        (
            b.state,
            b.last_result.as_deref(),
            b.last_evaluated_at.as_deref()
        ),
        (BlockerState::Satisfied, Some("true"), Some(LATER))
    );
    assert_eq!(
        (b.resolved_at, b.resolved_by_session, b.resolved_note),
        (None, None, None),
        "satisfied is not resolved"
    );
    write(store, |tx| {
        tx.record_evaluation(blocker, "false", BlockerState::Open, LATER)
    })
    .expect("reopen");
    let b = read(store, |r| r.blocker(blocker))
        .expect("read")
        .expect("row");
    assert_eq!(
        (b.state, b.last_result.as_deref()),
        (BlockerState::Open, Some("false")),
        "a satisfied blocker can be reopened (P03 F2)"
    );
    let untouched = read(store, |r| r.blocker(other))
        .expect("read")
        .expect("row");
    assert_eq!(
        (untouched.last_result, untouched.last_evaluated_at),
        (None, None)
    );

    let before = read(store, |r| r.blockers(None)).expect("snapshot");
    for (label, id, result) in [
        ("missing blocker", BlockerId(999), "true"),
        ("invalid result", other, "maybe"),
    ] {
        let got = write(store, |tx| {
            tx.record_evaluation(id, result, BlockerState::Open, LATER)
        })
        .map_err(|e| e.code);
        assert_eq!(got, Err(ErrorCode::Io), "{label}");
    }
    assert_eq!(
        read(store, |r| r.blockers(None)).expect("snapshot"),
        before,
        "refused writes change nothing"
    );
}

/// Schema v13: `bump_registration`, narrow hook-only coalescing, lifetime
/// boundaries, quarantine exclusion, import provenance boundary, and
/// non-revival of `cleaned`/`gone` PRs.
#[expect(clippy::too_many_lines, reason = "end-to-end store contract matrix")]
fn hook_coalescing_and_idempotency(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let hook_s1 = caller(Source::Hook, Some("s1"));
    let hook_s2 = caller(Source::Hook, Some("s2"));
    let human = caller(Source::Human, None);

    let hook_req = |input: &str, origin: &str| RegisterRequest {
        type_key: "file".to_owned(),
        raw: RawLocator::new(input, PathBuf::from("/w")),
        origin: origin.to_owned(),
        note: None,
        blockers: Vec::new(),
    };

    // 1. Live object: repeated hook registration with same (session, origin)
    // coalesces into one registration row, keeps original timestamps, bumps
    // `seen_count`/`last_seen_at`/`objects.revision`, and appends no new action.
    w.fs.file("/w/f.txt");
    let r1 = svc
        .register(&hook_s1, &hook_req("f.txt", "post-tool-use:file-write"))
        .expect("first hook");
    assert!(r1.created && !r1.deduplicated);
    let obj_before = read(store, |r| r.object(r1.object.id))
        .expect("read")
        .expect("obj");
    let actions_before = read(store, |r| r.actions(Some(r1.object.id)))
        .expect("actions")
        .len();

    w.clock.advance(jiff::SignedDuration::from_secs(30));
    let r2 = svc
        .register(
            &hook_s1,
            &hook_req("/w/./f.txt", "post-tool-use:file-write"),
        )
        .expect("coalesced hook");
    assert!(!r2.created && r2.deduplicated);
    assert_eq!(r2.registration, r1.registration);
    assert_eq!(r2.object.registrations, 1);

    let obj_after = read(store, |r| r.object(r1.object.id))
        .expect("read")
        .expect("obj");
    assert_eq!(obj_after.created_at, obj_before.created_at);
    assert_eq!(obj_after.updated_at, obj_before.updated_at);
    assert_eq!(obj_after.status_checked_at, obj_before.status_checked_at);
    assert!(
        obj_after.revision > obj_before.revision,
        "coalesced bump increments objects.revision"
    );
    assert_eq!(
        read(store, |r| r.actions(Some(r1.object.id)))
            .expect("actions")
            .len(),
        actions_before,
        "coalescing adds no action_log row"
    );
    let regs = read(store, |r| r.registrations(r1.object.id)).expect("regs");
    assert_eq!(regs.len(), 1);
    assert_eq!(regs[0].seen_count, 2);
    assert_eq!(regs[0].created_at, obj_before.created_at);
    let seen_t2 = regs[0].last_seen_at.clone().expect("last_seen_at set");
    assert!(seen_t2 > regs[0].created_at);

    // 2. Monotonic `last_seen_at`: bumping with an earlier timestamp never
    // moves `last_seen_at` backwards.
    write(store, |tx| {
        tx.bump_registration(r1.object.id, r1.registration, "2020-01-01T00:00:00.000Z")
    })
    .expect("monotonic bump");
    let regs = read(store, |r| r.registrations(r1.object.id)).expect("regs");
    assert_eq!(regs[0].seen_count, 3);
    assert_eq!(regs[0].last_seen_at.as_deref(), Some(seen_t2.as_str()));

    // Missing or mismatched (object, registration) fails cleanly.
    assert!(
        write(store, |tx| tx.bump_registration(
            ObjectId(999),
            r1.registration,
            "2026-11-12T10:00:00.000Z"
        ))
        .is_err()
    );

    // 3. Different session OR different origin creates a separate registration.
    let diff_session = svc
        .register(&hook_s2, &hook_req("f.txt", "post-tool-use:file-write"))
        .expect("diff session");
    assert!(!diff_session.deduplicated);
    assert_ne!(diff_session.registration, r1.registration);
    let diff_origin = svc
        .register(&hook_s1, &hook_req("f.txt", "post-tool-use:shell-file"))
        .expect("diff origin");
    assert!(!diff_origin.deduplicated);
    assert_eq!(diff_origin.object.registrations, 3);

    // 4. Live quarantine item (pre-hold `Pending`) prevents hook coalescing.
    write(store, |tx| {
        tx.insert_quarantine_item(&crate::model::NewQuarantineItem {
            object_id: r1.object.id,
            original_path: "/w/f.txt".to_owned(),
            quarantine_path: "/q/f.txt".to_owned(),
            attempt_token: "tok-q".to_owned(),
            now: "2026-11-12T10:00:00.000Z".to_owned(),
        })
    })
    .expect("pending quarantine");
    let under_q = svc
        .register(&hook_s1, &hook_req("f.txt", "post-tool-use:file-write"))
        .expect("under quarantine");
    assert!(
        !under_q.deduplicated,
        "live quarantine item disables hook coalescing"
    );
    assert_eq!(under_q.object.registrations, 4);

    // 5. Resource lifetime boundary: clean -> revive -> hook repeat must NOT
    // coalesce into pre-clean registration, but a subsequent repeat in the new
    // lifetime DOES coalesce into the new-lifetime registration.
    w.fs.file("/w/life.txt");
    let l1 = svc
        .register(&hook_s1, &hook_req("life.txt", "post-tool-use:file-write"))
        .expect("life 1");
    w.fs.remove("/w/life.txt");
    svc.object_mark_cleaned(&human, l1.object.id, None, crate::service::NO_CHECKS)
        .expect("mark cleaned");
    w.fs.file("/w/life.txt");
    svc.register(&human, &file("life.txt")).expect("revive");
    let l2 = svc
        .register(&hook_s1, &hook_req("life.txt", "post-tool-use:file-write"))
        .expect("post-revive hook");
    assert!(
        !l2.deduplicated,
        "must not coalesce across prior cleaned lifetime"
    );
    assert_ne!(l2.registration, l1.registration);
    let l3 = svc
        .register(&hook_s1, &hook_req("life.txt", "post-tool-use:file-write"))
        .expect("second post-revive hook");
    assert!(l3.deduplicated, "coalesces within current revived lifetime");
    assert_eq!(l3.registration, l2.registration);

    // 6. Cleaned/Gone PR: hook never revives, preserves `close` metadata;
    // same session+origin coalesces, different session adds provenance without
    // reviving.
    let pr_req = |url: &str| RegisterRequest {
        type_key: "pr".to_owned(),
        raw: RawLocator::new(url, PathBuf::from("/w")),
        origin: "post-tool-use:gh-pr-create".to_owned(),
        note: None,
        blockers: Vec::new(),
    };
    let pr1 = svc
        .register(
            &hook_s1,
            &pr_req("HTTPS://WWW.GitHub.com:443/Acme/Demo/pull/0042/files"),
        )
        .expect("pr1");
    assert_eq!(pr1.object.locator, "https://github.com/acme/demo/pull/42");
    write(store, |tx| {
        tx.set_status(
            pr1.object.id,
            &StatusUpdate {
                status: Status::Cleaned,
                reason: "auto-closed".to_owned(),
                needs_validation: false,
                checked_at: "2026-11-12T09:05:00.000Z".to_owned(),
                now: "2026-11-12T09:05:00.000Z".to_owned(),
                planes: ObjectPlanes::for_initial_status(
                    Status::Cleaned,
                    "2026-11-12T09:05:00.000Z",
                ),
            },
        )?;
        tx.set_close_metadata(
            pr1.object.id,
            &crate::model::CloseMetadata {
                verified: Some(crate::model::CloseVerification::Unverified),
                rule: Some("X202".to_owned()),
                prior_status: Some(Status::Active),
                bypass: false,
            },
        )
    })
    .expect("close pr");

    let pr_replay_same = svc
        .register(&hook_s1, &pr_req("https://github.com/acme/demo/pull/42"))
        .expect("pr replay same");
    assert!(pr_replay_same.deduplicated);
    assert_eq!(pr_replay_same.registration, pr1.registration);
    assert_eq!(pr_replay_same.object.status, Status::Cleaned);
    assert_eq!(
        pr_replay_same.object.close.verified,
        Some(crate::model::CloseVerification::Unverified)
    );

    let pr_replay_other = svc
        .register(&hook_s2, &pr_req("http://github.com/ACME/DEMO/pull/42"))
        .expect("pr replay other session");
    assert!(!pr_replay_other.deduplicated);
    assert_ne!(pr_replay_other.registration, pr1.registration);
    assert_eq!(pr_replay_other.object.status, Status::Cleaned);
    assert_eq!(
        pr_replay_other.object.close.verified,
        Some(crate::model::CloseVerification::Unverified)
    );
    assert_eq!(pr_replay_other.object.registrations, 2);

    // Explicit CLI registration still revives a closed PR if asked.
    let pr_cli_revive = svc
        .register(&human, &pr_req("https://github.com/acme/demo/pull/42"))
        .expect("cli revive");
    assert!(!pr_cli_revive.deduplicated);
    assert_eq!(pr_cli_revive.object.status, Status::Active);
    assert!(pr_cli_revive.object.close.is_empty());
}

/// Schema v13: a coalesced hook repeat leaves `updated_at` untouched while
/// bumping `objects.revision`, so `reconcile`'s CAS guard still detects the
/// concurrent repeat and aborts a stale `Gone` write.
fn reconcile_cas_aborts_on_coalesced_hook_repeat(store: &dyn Store) {
    use crate::fakes::FakeForge;
    use crate::service::{ReconcileRequest, Scope};
    use std::sync::atomic::{AtomicBool, Ordering};

    let w = World::new();
    let svc = w.services(store);
    let hook_s1 = caller(Source::Hook, Some("s1"));
    let pr_req = RegisterRequest {
        type_key: "pr".to_owned(),
        raw: RawLocator::new("https://github.com/acme/cas/pull/9", PathBuf::from("/w")),
        origin: "post-tool-use:gh-pr-create".to_owned(),
        note: None,
        blockers: Vec::new(),
    };
    let created = svc.register(&hook_s1, &pr_req).expect("register pr");
    let before = read(store, |r| r.object(created.object.id))
        .expect("read")
        .expect("obj");

    // Forge that reports the PR merged AND triggers a coalesced hook repeat
    // mid-probe (simulating a concurrent hook arriving while reconcile probes).
    struct RacingForge<'a> {
        inner: FakeForge,
        svc: &'a Services<'a>,
        caller: Caller,
        req: RegisterRequest,
        fired: AtomicBool,
    }
    impl crate::ports::ForgePort for RacingForge<'_> {
        fn pr_state(&self, url: &str) -> std::io::Result<crate::ports::PrState> {
            if !self.fired.swap(true, Ordering::SeqCst) {
                let r = self
                    .svc
                    .register(&self.caller, &self.req)
                    .expect("coalesced repeat");
                assert!(r.deduplicated);
            }
            self.inner.pr_state(url)
        }
    }

    let inner = FakeForge::new();
    inner.pr(
        "https://github.com/acme/cas/pull/9",
        crate::ports::PrState::Merged,
    );
    let racing = RacingForge {
        inner,
        svc: &svc,
        caller: hook_s1,
        req: pr_req,
        fired: AtomicBool::new(false),
    };
    let report = svc
        .reconcile(
            &caller(Source::Human, None),
            &ReconcileRequest {
                scope: Scope::All,
                dry_run: false,
                network_override: Some(true),
                verify_only: false,
                open_only: false,
                older_than: None,
                past_sla_only: false,
                background: false,
                config: &crate::config::ReconcileConfig::default(),
                forge: &racing,
                git_run: None,
                locks: None,
            },
        )
        .expect("reconcile");
    assert!(
        racing.fired.load(Ordering::SeqCst),
        "concurrent repeat fired during probe"
    );
    assert!(
        report.reconciled_open.is_empty(),
        "CAS guard aborted stale close on bumped revision"
    );
    let after = read(store, |r| r.object(created.object.id))
        .expect("read")
        .expect("obj");
    assert_eq!(after.status, Status::Active);
    assert_eq!(after.updated_at, before.updated_at);
    assert!(after.revision > before.revision);
}

/// Schema v13: `hook_events.delivery_key` partial unique index allows multiple
/// `NULL` rows, rejects duplicate non-null keys, and rolls back cleanly.
fn delivery_key_uniqueness_and_rollback(store: &dyn Store) {
    use crate::model::{HookEventRow, HookOutcome};

    let row = |key: Option<&str>| HookEventRow {
        id: None,
        session_id: None,
        harness: Harness::ClaudeCode.slug(),
        event: "post-tool-use".to_owned(),
        outcome: HookOutcome::Ok,
        plugin_version: None,
        received_at: "2026-11-14T09:00:00.000Z".to_owned(),
        delivery_key: key.map(str::to_owned),
    };

    assert!(!read(store, |r| r.has_delivery_key("k1")).expect("read"));
    // Multiple NULL delivery keys succeed.
    write(store, |tx| {
        tx.insert_hook_event(&row(None))?;
        tx.insert_hook_event(&row(None))?;
        Ok(())
    })
    .expect("multiple nulls");

    // Failed transaction rolls back delivery key.
    let rolled = write(store, |tx| {
        tx.insert_hook_event(&row(Some("k1")))?;
        Err::<(), _>(crate::BrotError::new(ErrorCode::Io, "abort"))
    });
    assert!(rolled.is_err());
    assert!(!read(store, |r| r.has_delivery_key("k1")).expect("rolled back"));

    // Committed key is visible and rejects duplicates.
    write(store, |tx| tx.insert_hook_event(&row(Some("k1")))).expect("commit k1");
    assert!(read(store, |r| r.has_delivery_key("k1")).expect("found k1"));
    assert!(write(store, |tx| tx.insert_hook_event(&row(Some("k1")))).is_err());
}

/// F13: `bump_registration` clamps `last_seen_at` monotonically to
/// `max(created_at, last_seen_at, now)`, even under clock skew backwards.
fn v13_bump_registration_clamps_reverse_order_timestamps(store: &dyn Store) {
    let mut w = World::new();
    w.clock = FixedClock::new("2026-11-14T10:00:00.000Z".parse().expect("ts"));
    w.fs.file("/w/skew.txt");
    let svc = w.services(store);
    let hook_caller = caller(Source::Hook, Some("ses-skew"));
    let req = RegisterRequest {
        type_key: "file".to_owned(),
        raw: RawLocator::new("/w/skew.txt", PathBuf::from("/w")),
        origin: "post-tool-use:file.write".to_owned(),
        note: None,
        blockers: Vec::new(),
    };
    // Initial registration at T = 10:00:00.
    let created = svc.register(&hook_caller, &req).expect("first");

    // Reverse-order write at T = 09:00:00 (earlier than created_at): must clamp to created_at.
    write(store, |tx| {
        tx.bump_registration(
            created.object.id,
            created.registration,
            "2026-11-14T09:00:00.000Z",
        )
    })
    .expect("bump earlier than created_at");
    let regs = read(store, |r| r.registrations(created.object.id)).expect("regs");
    assert_eq!(regs[0].seen_count, 2);
    assert_eq!(
        regs[0].last_seen_at.as_deref(),
        Some("2026-11-14T10:00:00.000Z"),
        "last_seen_at must never precede created_at"
    );

    // Advance to 10:05:00, then write 10:02:00: must remain 10:05:00.
    write(store, |tx| {
        tx.bump_registration(
            created.object.id,
            created.registration,
            "2026-11-14T10:05:00.000Z",
        )?;
        tx.bump_registration(
            created.object.id,
            created.registration,
            "2026-11-14T10:02:00.000Z",
        )
    })
    .expect("forward then backward bump");
    let regs = read(store, |r| r.registrations(created.object.id)).expect("regs");
    assert_eq!(regs[0].seen_count, 4);
    assert_eq!(
        regs[0].last_seen_at.as_deref(),
        Some("2026-11-14T10:05:00.000Z"),
        "last_seen_at must stay monotonic at max"
    );
}

/// F15: both stores fail cleanly with `ErrorCode::Io` when incrementing
/// `revision`, `seen_count`, or `lifetime` at `i64::MAX` (no panic or float promotion).
fn v13_counters_fail_cleanly_on_i64_max_overflow(store: &dyn Store) {
    let mut tables = crate::dbio::Tables::new();
    let mut obj = serde_json::Map::new();
    obj.insert("id".to_owned(), serde_json::json!(1));
    obj.insert("type".to_owned(), serde_json::json!("file"));
    obj.insert("subtype".to_owned(), serde_json::Value::Null);
    obj.insert("locator_key".to_owned(), serde_json::json!("file:/w/ovf"));
    obj.insert(
        "locator_json".to_owned(),
        serde_json::json!(r#"{"path":"/w/ovf"}"#),
    );
    obj.insert("status".to_owned(), serde_json::json!("active"));
    obj.insert("orphaned".to_owned(), serde_json::json!(0));
    obj.insert("needs_validation".to_owned(), serde_json::json!(0));
    obj.insert(
        "status_checked_at".to_owned(),
        serde_json::json!("2026-11-14T00:00:00.000Z"),
    );
    obj.insert("status_reason".to_owned(), serde_json::json!("registered"));
    obj.insert(
        "created_at".to_owned(),
        serde_json::json!("2026-11-14T00:00:00.000Z"),
    );
    obj.insert(
        "updated_at".to_owned(),
        serde_json::json!("2026-11-14T00:00:00.000Z"),
    );
    obj.insert("revision".to_owned(), serde_json::json!(i64::MAX));
    obj.insert("lifetime".to_owned(), serde_json::json!(0));

    let mut obj2 = obj.clone();
    obj2.insert("id".to_owned(), serde_json::json!(2));
    obj2.insert("locator_key".to_owned(), serde_json::json!("file:/w/ovf2"));
    obj2.insert("revision".to_owned(), serde_json::json!(0));
    obj2.insert("lifetime".to_owned(), serde_json::json!(i64::MAX));

    let mut obj3 = obj.clone();
    obj3.insert("id".to_owned(), serde_json::json!(3));
    obj3.insert("locator_key".to_owned(), serde_json::json!("file:/w/ovf3"));
    obj3.insert("revision".to_owned(), serde_json::json!(0));
    obj3.insert("lifetime".to_owned(), serde_json::json!(0));

    let mut reg = serde_json::Map::new();
    reg.insert("id".to_owned(), serde_json::json!(1));
    reg.insert("object_id".to_owned(), serde_json::json!(3));
    reg.insert("session_id".to_owned(), serde_json::Value::Null);
    reg.insert("source".to_owned(), serde_json::json!("hook"));
    reg.insert("origin".to_owned(), serde_json::json!("post-tool-use:f"));
    reg.insert(
        "created_at".to_owned(),
        serde_json::json!("2026-11-14T00:00:00.000Z"),
    );
    reg.insert("seen_count".to_owned(), serde_json::json!(i64::MAX));
    reg.insert("last_seen_at".to_owned(), serde_json::Value::Null);
    reg.insert("lifetime".to_owned(), serde_json::json!(0));

    tables.insert("objects".to_owned(), vec![obj, obj2, obj3]);
    tables.insert("registrations".to_owned(), vec![reg]);
    write(store, |tx| tx.import_tables(&tables)).expect("import max counters");

    // 1. revision overflow on set_orphaned
    let e1 = write(store, |tx| {
        tx.set_orphaned(ObjectId(1), true, "2026-11-14T00:01:00.000Z")
    })
    .expect_err("revision overflow must fail");
    assert_eq!(e1.code, ErrorCode::Io);

    // 2. lifetime overflow on Active -> Cleaned
    let e2 = write(store, |tx| {
        tx.set_status(
            ObjectId(2),
            &StatusUpdate {
                status: Status::Cleaned,
                reason: "done".to_owned(),
                needs_validation: false,
                checked_at: "2026-11-14T00:01:00.000Z".to_owned(),
                now: "2026-11-14T00:01:00.000Z".to_owned(),
                planes: ObjectPlanes::for_initial_status(
                    Status::Cleaned,
                    "2026-11-14T00:01:00.000Z",
                ),
            },
        )
    })
    .expect_err("lifetime overflow must fail");
    assert_eq!(e2.code, ErrorCode::Io);

    // 3. seen_count overflow on bump_registration
    let e3 = write(store, |tx| {
        tx.bump_registration(
            ObjectId(3),
            crate::model::RegistrationId(1),
            "2026-11-14T00:01:00.000Z",
        )
    })
    .expect_err("seen_count overflow must fail");
    assert_eq!(e3.code, ErrorCode::Io);
}

/// F09 + M3: `objects.lifetime` / `registrations.lifetime` captures every real
/// lifetime boundary (`Cleaning -> Gone`, `Active -> Quarantined -> Active`)
/// while NEVER inventing false boundaries (`Active -> Cleaning -> Active`
/// failed clean release, or `mark-cleaned` when `Exists`). Also isolates the
/// `QuarantineState::Held` coalescing guard within the SAME lifetime generation (n1).
fn v13_lifetime_boundaries_and_false_boundaries(store: &dyn Store) {
    let w = World::new();
    w.fs.file("/w/life.txt");
    let svc = w.services(store);
    let hook_c = caller(Source::Hook, Some("ses-life"));
    let human = caller(Source::Human, None);
    let req = RegisterRequest {
        type_key: "file".to_owned(),
        raw: RawLocator::new("/w/life.txt", PathBuf::from("/w")),
        origin: "post-tool-use:file.write".to_owned(),
        note: None,
        blockers: Vec::new(),
    };

    let r1 = svc.register(&hook_c, &req).expect("first");
    assert_eq!(
        read(store, |r| r.object(r1.object.id))
            .expect("read")
            .expect("obj")
            .lifetime,
        0
    );

    // False boundary #1: `mark-cleaned` when file still exists on disk records
    // `Action::CleanManual` and returns `NotCleanable`, leaving status Active
    // and lifetime == 0 -> subsequent hook STILL coalesces.
    let err = svc
        .object_mark_cleaned(&human, r1.object.id, None, crate::service::NO_CHECKS)
        .expect_err("mark-cleaned while present returns NotCleanable");
    assert_eq!(err.code, ErrorCode::NotCleanable);
    assert!(
        read(store, |r| r.actions(Some(r1.object.id)))
            .expect("actions")
            .iter()
            .any(|a| a.action == Action::CleanManual),
        "CleanManual check action was recorded"
    );
    assert_eq!(
        read(store, |r| r.object(r1.object.id))
            .expect("read")
            .expect("obj")
            .lifetime,
        0
    );
    w.clock.advance(jiff::SignedDuration::from_secs(5));
    let r2 = svc.register(&hook_c, &req).expect("repeat after Exists");
    assert!(r2.deduplicated, "mark-cleaned(Exists) is NOT a boundary");
    assert_eq!(r2.registration, r1.registration);

    // False boundary #2: failed clean claim (`Active -> Cleaning -> Active`)
    // never enters Cleaned|Gone|Quarantined -> lifetime stays 0 -> STILL coalesces.
    write(store, |tx| {
        tx.set_status(
            r1.object.id,
            &StatusUpdate {
                status: Status::Cleaning,
                reason: "claimed".to_owned(),
                needs_validation: false,
                checked_at: "2026-11-14T00:00:10.000Z".to_owned(),
                now: "2026-11-14T00:00:10.000Z".to_owned(),
                planes: ObjectPlanes::for_initial_status(
                    Status::Cleaning,
                    "2026-11-14T00:00:10.000Z",
                ),
            },
        )?;
        tx.set_status(
            r1.object.id,
            &StatusUpdate {
                status: Status::Active,
                reason: "released".to_owned(),
                needs_validation: false,
                checked_at: "2026-11-14T00:00:11.000Z".to_owned(),
                now: "2026-11-14T00:00:11.000Z".to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            },
        )
    })
    .expect("released claim");
    assert_eq!(
        read(store, |r| r.object(r1.object.id))
            .expect("read")
            .expect("obj")
            .lifetime,
        0
    );
    w.clock.advance(jiff::SignedDuration::from_secs(5));
    let r3 = svc.register(&hook_c, &req).expect("repeat after release");
    assert!(r3.deduplicated, "released clean claim is NOT a boundary");
    assert_eq!(r3.registration, r1.registration);

    // Real boundary #1: `Cleaning -> Gone` (clean-stage-2 / assume-lost) bumps
    // lifetime to 1, so revival starts a brand-new registration in lifetime 1.
    write(store, |tx| {
        tx.set_status(
            r1.object.id,
            &StatusUpdate {
                status: Status::Cleaning,
                reason: "claimed".to_owned(),
                needs_validation: false,
                checked_at: "2026-11-14T00:00:20.000Z".to_owned(),
                now: "2026-11-14T00:00:20.000Z".to_owned(),
                planes: ObjectPlanes::for_initial_status(
                    Status::Cleaning,
                    "2026-11-14T00:00:20.000Z",
                ),
            },
        )?;
        tx.set_status(
            r1.object.id,
            &StatusUpdate {
                status: Status::Gone,
                reason: "assumed lost".to_owned(),
                needs_validation: false,
                checked_at: "2026-11-14T00:00:21.000Z".to_owned(),
                now: "2026-11-14T00:00:21.000Z".to_owned(),
                planes: ObjectPlanes::for_initial_status(Status::Gone, "2026-11-14T00:00:21.000Z"),
            },
        )
    })
    .expect("Cleaning -> Gone");
    assert_eq!(
        read(store, |r| r.object(r1.object.id))
            .expect("read")
            .expect("obj")
            .lifetime,
        1
    );
    w.clock.advance(jiff::SignedDuration::from_secs(5));
    let r4 = svc.register(&hook_c, &req).expect("revive after Gone");
    assert!(
        !r4.deduplicated,
        "revival must NOT coalesce into lifetime 0"
    );
    assert_ne!(r4.registration, r1.registration);
    // Repeat within lifetime 1 DOES coalesce into r4.
    w.clock.advance(jiff::SignedDuration::from_secs(5));
    let r5 = svc.register(&hook_c, &req).expect("repeat in lifetime 1");
    assert!(r5.deduplicated);
    assert_eq!(r5.registration, r4.registration);

    // Real boundary #2: `Active -> Quarantined` bumps lifetime to 2, and a
    // live `Held` quarantine item blocks coalescing even if status were Active.
    write(store, |tx| {
        tx.set_status(
            r1.object.id,
            &StatusUpdate {
                status: Status::Quarantined,
                reason: "quarantined".to_owned(),
                needs_validation: false,
                checked_at: "2026-11-14T00:00:30.000Z".to_owned(),
                now: "2026-11-14T00:00:30.000Z".to_owned(),
                planes: ObjectPlanes::for_initial_status(
                    Status::Quarantined,
                    "2026-11-14T00:00:30.000Z",
                ),
            },
        )?;
        let qid = tx.insert_quarantine_item(&crate::model::NewQuarantineItem {
            object_id: r1.object.id,
            original_path: "/w/life.txt".to_owned(),
            quarantine_path: "/q/life.txt".to_owned(),
            attempt_token: "tok-h".to_owned(),
            now: "2026-11-14T00:00:30.000Z".to_owned(),
        })?;
        tx.set_quarantine_marker(
            qid,
            crate::model::QuarantineMarker::Verified,
            Some("2026-11-14T00:00:31.000Z"),
        )?;
        tx.set_quarantine_state(
            qid,
            crate::model::QuarantineState::Held,
            "2026-11-14T00:00:31.000Z",
        )?;
        // Even if status flips back while Held exists, coalescing is disallowed.
        tx.set_status(
            r1.object.id,
            &StatusUpdate {
                status: Status::Active,
                reason: "restored".to_owned(),
                needs_validation: false,
                checked_at: "2026-11-14T00:00:32.000Z".to_owned(),
                now: "2026-11-14T00:00:32.000Z".to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            },
        )
    })
    .expect("quarantine held");
    assert_eq!(
        read(store, |r| r.object(r1.object.id))
            .expect("read")
            .expect("obj")
            .lifetime,
        2
    );
    let r6 = svc.register(&hook_c, &req).expect("reg while held");
    assert!(!r6.deduplicated, "Quarantined boundary starts lifetime 2");
    assert_ne!(r6.registration, r4.registration);
    // n1: repeat in the SAME lifetime generation (2 == 2) while `Held` is
    // still present isolates the `live_quarantine_item` coalescing guard.
    w.clock.advance(jiff::SignedDuration::from_secs(5));
    let r7 = svc
        .register(&hook_c, &req)
        .expect("same-lifetime repeat while held");
    assert!(
        !r7.deduplicated,
        "Held quarantine must disable coalescing even within the same lifetime"
    );
    assert_ne!(r7.registration, r6.registration);
}

/// F14: `Source::Hook` on a `Cleaned` or `Gone` PR NEVER revives it or clears
/// `close` metadata, even when `note` or `blockers` are supplied.
fn v13_hook_with_note_or_blocker_never_revives_terminal_pr(store: &dyn Store) {
    let w = World::new();
    let svc = w.services(store);
    let hook_c = caller(Source::Hook, Some("ses-pr-term"));

    for (num, terminal_status) in [(101, Status::Cleaned), (102, Status::Gone)] {
        let url = format!("https://github.com/acme/term/pull/{num}");
        let created = svc
            .register(
                &hook_c,
                &RegisterRequest {
                    type_key: "pr".to_owned(),
                    raw: RawLocator::new(&url, PathBuf::from("/w")),
                    origin: "post-tool-use:shell.gh-pr-create".to_owned(),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .expect("create pr");
        let close_meta = crate::model::CloseMetadata {
            verified: Some(crate::model::CloseVerification::Verified),
            rule: Some("X201".to_owned()),
            prior_status: Some(Status::Active),
            bypass: false,
        };
        write(store, |tx| {
            tx.set_status(
                created.object.id,
                &StatusUpdate {
                    status: terminal_status,
                    reason: "closed".to_owned(),
                    needs_validation: false,
                    checked_at: "2026-11-14T00:01:00.000Z".to_owned(),
                    now: "2026-11-14T00:01:00.000Z".to_owned(),
                    planes: ObjectPlanes::for_initial_status(
                        terminal_status,
                        "2026-11-14T00:01:00.000Z",
                    ),
                },
            )?;
            tx.set_close_metadata(created.object.id, &close_meta)
        })
        .expect("mark terminal");

        // Enriched hook call with note + blocker on terminal PR must NOT revive.
        w.clock.advance(jiff::SignedDuration::from_secs(10));
        let enriched = svc
            .register(
                &hook_c,
                &RegisterRequest {
                    type_key: "pr".to_owned(),
                    raw: RawLocator::new(&url, PathBuf::from("/w")),
                    origin: "post-tool-use:shell.gh-pr-create".to_owned(),
                    note: Some("hook observation note".to_owned()),
                    blockers: vec![BlockerSpec::Agent {
                        text: "check later".to_owned(),
                        reference: None,
                    }],
                },
            )
            .expect("enriched hook on terminal PR");
        assert!(!enriched.deduplicated);
        let row = read(store, |r| r.object(created.object.id))
            .expect("read")
            .expect("obj");
        assert_eq!(
            row.status, terminal_status,
            "enriched hook must NOT revive {terminal_status} PR"
        );
        assert_eq!(
            row.close, close_meta,
            "close metadata must stay intact on {terminal_status} PR"
        );
        assert_eq!(
            read(store, |r| r.notes(created.object.id))
                .expect("notes")
                .len(),
            1
        );
        assert_eq!(
            read(store, |r| r.blockers(Some(created.object.id)))
                .expect("blockers")
                .len(),
            1
        );

        // Plain hook repeat from same session & origin coalesces without reviving.
        let plain = svc
            .register(
                &hook_c,
                &RegisterRequest {
                    type_key: "pr".to_owned(),
                    raw: RawLocator::new(&url, PathBuf::from("/w")),
                    origin: "post-tool-use:shell.gh-pr-create".to_owned(),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .expect("plain repeat on terminal PR");
        assert!(plain.deduplicated);
        assert_eq!(plain.object.status, terminal_status);
    }
}

/// Opp #5 + MI05 + P1: reconcile tracks `superseded` across Pass 1
/// (verify + reopen), Pass 2 (alive + deferred-local re-check), discards stale
/// `BackoffOp::Fail` entries on superseded revisions, and does NOT advance
/// background cadence stamps when every eligible decision in a pass was superseded.
fn v13_reconcile_superseded_counts_and_cadence_guard(store: &dyn Store) {
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::ports::{ForgePort, LockGuard, LockMode, LockName, LockPort, PrState};
    use crate::service::{META_LAST_LOCAL_AT, META_LAST_NETWORK_AT, ReconcileRequest};

    let w = World::new();
    let svc = w.services(store);
    let hook_c = caller(Source::Hook, Some("ses-sup"));

    // 1. Open PR for Pass 2 `Alive` CAS race in background mode.
    let pr_open = svc
        .register(
            &hook_c,
            &RegisterRequest {
                type_key: "pr".to_owned(),
                raw: RawLocator::new("https://github.com/acme/sup/pull/1", PathBuf::from("/w")),
                origin: "post-tool-use:shell.gh-pr-create".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
        )
        .expect("create open pr");
    // 2. Unverified closed PR for Pass 1 `Confirm` CAS race.
    let pr_verify = svc
        .register(
            &hook_c,
            &RegisterRequest {
                type_key: "pr".to_owned(),
                raw: RawLocator::new("https://github.com/acme/sup/pull/2", PathBuf::from("/w")),
                origin: "post-tool-use:shell.gh-pr-create".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
        )
        .expect("create verify pr");
    // 3. Unverified closed PR for Pass 1 `Reopen` CAS race.
    let pr_reopen = svc
        .register(
            &hook_c,
            &RegisterRequest {
                type_key: "pr".to_owned(),
                raw: RawLocator::new("https://github.com/acme/sup/pull/3", PathBuf::from("/w")),
                origin: "post-tool-use:shell.gh-pr-create".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
        )
        .expect("create reopen pr");
    // 4. Open PR for stale `BackoffOp::Fail` discard on superseded revision (MI05).
    let pr_backoff = svc
        .register(
            &hook_c,
            &RegisterRequest {
                type_key: "pr".to_owned(),
                raw: RawLocator::new("https://github.com/acme/sup/pull/4", PathBuf::from("/w")),
                origin: "post-tool-use:shell.gh-pr-create".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
        )
        .expect("create backoff pr");
    // 5. Missing local file for deferred-local `Alive` re-probe race (MI05).
    let local_file = svc
        .register(
            &hook_c,
            &RegisterRequest {
                type_key: "file".to_owned(),
                raw: RawLocator::new("/w/deferred-race.txt", PathBuf::from("/w")),
                origin: "post-tool-use:file.write".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
        )
        .expect("create local file");

    for oid in [pr_verify.object.id, pr_reopen.object.id] {
        write(store, |tx| {
            tx.set_status(
                oid,
                &StatusUpdate {
                    status: Status::Cleaned,
                    reason: "auto-closed".to_owned(),
                    needs_validation: false,
                    checked_at: "2026-11-12T09:00:00.000Z".to_owned(),
                    now: "2026-11-12T09:00:00.000Z".to_owned(),
                    planes: ObjectPlanes::for_initial_status(
                        Status::Cleaned,
                        "2026-11-12T09:00:00.000Z",
                    ),
                },
            )?;
            tx.set_close_metadata(
                oid,
                &crate::model::CloseMetadata {
                    verified: Some(crate::model::CloseVerification::Unverified),
                    rule: Some("X201".to_owned()),
                    prior_status: Some(Status::Active),
                    bypass: false,
                },
            )
        })
        .expect("seed unverified close");
    }

    // Advance past network interval & verify_after.
    w.clock.advance(jiff::SignedDuration::from_hours(4));

    struct RacingAll<'a> {
        store: &'a dyn Store,
        open_id: ObjectId,
        open_reg: crate::model::RegistrationId,
        verify_id: ObjectId,
        verify_reg: crate::model::RegistrationId,
        reopen_id: ObjectId,
        reopen_reg: crate::model::RegistrationId,
        backoff_id: ObjectId,
        backoff_reg: crate::model::RegistrationId,
        fired_open: AtomicBool,
        fired_verify: AtomicBool,
        fired_reopen: AtomicBool,
        fired_backoff: AtomicBool,
    }
    impl ForgePort for RacingAll<'_> {
        fn pr_state(&self, url: &str) -> std::io::Result<PrState> {
            if url.ends_with("/pull/1") && !self.fired_open.swap(true, Ordering::SeqCst) {
                write(self.store, |tx| {
                    tx.bump_registration(self.open_id, self.open_reg, "2026-11-12T13:00:00.000Z")
                })
                .expect("concurrent bump open");
                return Ok(PrState::Open);
            }
            if url.ends_with("/pull/2") && !self.fired_verify.swap(true, Ordering::SeqCst) {
                write(self.store, |tx| {
                    tx.bump_registration(
                        self.verify_id,
                        self.verify_reg,
                        "2026-11-12T13:00:00.000Z",
                    )
                })
                .expect("concurrent bump verify");
                return Ok(PrState::Closed);
            }
            if url.ends_with("/pull/3") && !self.fired_reopen.swap(true, Ordering::SeqCst) {
                write(self.store, |tx| {
                    tx.bump_registration(
                        self.reopen_id,
                        self.reopen_reg,
                        "2026-11-12T13:00:00.000Z",
                    )
                })
                .expect("concurrent bump reopen");
                return Ok(PrState::Open);
            }
            if url.ends_with("/pull/4") && !self.fired_backoff.swap(true, Ordering::SeqCst) {
                write(self.store, |tx| {
                    tx.bump_registration(
                        self.backoff_id,
                        self.backoff_reg,
                        "2026-11-12T13:00:00.000Z",
                    )
                })
                .expect("concurrent bump backoff");
                return Err(std::io::Error::other("transient network failure"));
            }
            Ok(PrState::Open)
        }
    }

    // Lock fake that recreates `/w/deferred-race.txt` right as the deferred
    // local re-probe acquires the object lock (MI05).
    struct RecreatingLocks<'a> {
        fs: &'a FakeFs,
    }
    struct DummyGuard;
    impl LockGuard for DummyGuard {}
    impl LockPort for RecreatingLocks<'_> {
        fn held_elsewhere(&self, _name: LockName) -> std::io::Result<bool> {
            Ok(false)
        }
        fn try_lock(
            &self,
            name: LockName,
            _mode: LockMode,
        ) -> std::io::Result<Option<Box<dyn LockGuard>>> {
            if matches!(name, LockName::Object(_)) {
                self.fs.file("/w/deferred-race.txt");
            }
            Ok(Some(Box::new(DummyGuard)))
        }
    }

    let forge = RacingAll {
        store,
        open_id: pr_open.object.id,
        open_reg: pr_open.registration,
        verify_id: pr_verify.object.id,
        verify_reg: pr_verify.registration,
        reopen_id: pr_reopen.object.id,
        reopen_reg: pr_reopen.registration,
        backoff_id: pr_backoff.object.id,
        backoff_reg: pr_backoff.registration,
        fired_open: AtomicBool::new(false),
        fired_verify: AtomicBool::new(false),
        fired_reopen: AtomicBool::new(false),
        fired_backoff: AtomicBool::new(false),
    };
    let locks = RecreatingLocks { fs: &w.fs };
    let cfg = crate::config::ReconcileConfig {
        network: true,
        network_interval: crate::config::DurationValue::from_flag("1h").expect("1h"),
        local_interval: crate::config::DurationValue::from_flag("1h").expect("1h"),
        ..crate::config::ReconcileConfig::default()
    };

    let report = svc
        .reconcile(
            &caller(Source::Human, None),
            &ReconcileRequest {
                scope: Scope::All,
                dry_run: false,
                network_override: Some(true),
                verify_only: false,
                open_only: false,
                older_than: None,
                past_sla_only: false,
                background: true,
                config: &cfg,
                forge: &forge,
                git_run: None,
                locks: Some(&locks),
            },
        )
        .expect("reconcile");
    // 5 superseded: Pass 1 Confirm + Pass 1 Reopen + Pass 2 Alive + Pass 2
    // Failed-Probe Backoff + Deferred Local Alive.
    assert_eq!(report.superseded, 5, "{report:?}");
    assert!(report.verified_closes.is_empty());
    assert!(report.reopened_closes.is_empty());
    assert!(report.reconciled_open.is_empty());
    assert_eq!(report.open_confirmed_alive, 0);
    assert_eq!(
        read(store, |r| r.object(local_file.object.id))
            .expect("read")
            .expect("obj")
            .status,
        Status::Active,
        "recreated local file must stay Active"
    );
    assert_eq!(
        read(store, |r| r.meta_get(META_LAST_NETWORK_AT)).expect("meta"),
        None,
        "background network cadence must NOT advance when every network decision was superseded"
    );
    assert_eq!(
        read(store, |r| r.meta_get(META_LAST_LOCAL_AT)).expect("meta"),
        None,
        "background local cadence must NOT advance when deferred local re-check was superseded"
    );
    // MI05: stale BackoffOp::Fail on superseded `pr_backoff` must be discarded!
    let backoff_meta = read(store, |r| r.meta_get("reconcile.probe_backoff")).expect("meta");
    assert!(
        backoff_meta
            .as_deref()
            .is_none_or(|raw| !raw.contains(&format!("\"{}\"", pr_backoff.object.id.0))),
        "stale failed probe on superseded object must not poison backoff: {backoff_meta:?}"
    );
}

/// T14 + T10:
/// - When the only open PR suffers a failed probe (`Unknown`) while receiving
///   a concurrent coalesced registration, `META_LAST_NETWORK_AT` is withheld.
/// - When a legacy PR alias holds an active `Cleaning` claim under skipped v14
///   collisions, `reconcile` refuses to reopen a `Cleaned` canonical sibling.
fn v14_reconcile_superseded_failed_probe_withholds_cadence_and_blocks_reopen_during_cleaning(
    store: &dyn Store,
) {
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::model::{CloseMetadata, CloseVerification, NewObject};
    use crate::ports::{ForgePort, PrState};
    use crate::service::{META_LAST_NETWORK_AT, ReconcileRequest, Scope};

    let w = World::new();
    let svc = w.services(store);
    let hook_c = caller(Source::Hook, Some("ses-t14"));

    // 1. T14: single open PR whose only failed network probe is superseded.
    let only_pr = svc
        .register(
            &hook_c,
            &RegisterRequest {
                type_key: "pr".to_owned(),
                raw: RawLocator::new("https://github.com/acme/solo/pull/99", PathBuf::from("/w")),
                origin: "post-tool-use:shell.gh-pr-create".to_owned(),
                note: None,
                blockers: Vec::new(),
            },
        )
        .expect("solo pr");
    w.clock.advance(jiff::SignedDuration::from_hours(2));

    struct FailAndCoalesce<'a> {
        store: &'a dyn Store,
        obj_id: ObjectId,
        reg_id: crate::model::RegistrationId,
        fired: AtomicBool,
    }
    impl ForgePort for FailAndCoalesce<'_> {
        fn pr_state(&self, _url: &str) -> std::io::Result<PrState> {
            if !self.fired.swap(true, Ordering::SeqCst) {
                write(self.store, |tx| {
                    tx.bump_registration(self.obj_id, self.reg_id, "2026-11-14T00:05:00.000Z")
                })
                .expect("coalesce during probe");
            }
            Err(std::io::Error::other("transient 503"))
        }
    }

    let forge = FailAndCoalesce {
        store,
        obj_id: only_pr.object.id,
        reg_id: only_pr.registration,
        fired: AtomicBool::new(false),
    };
    let cfg = crate::config::ReconcileConfig {
        network: true,
        network_interval: crate::config::DurationValue::from_flag("1h").expect("1h"),
        local_interval: crate::config::DurationValue::from_flag("1h").expect("1h"),
        ..crate::config::ReconcileConfig::default()
    };
    let report = svc
        .reconcile(
            &caller(Source::Human, None),
            &ReconcileRequest {
                scope: Scope::All,
                dry_run: false,
                network_override: Some(true),
                verify_only: false,
                open_only: false,
                older_than: None,
                past_sla_only: false,
                background: true,
                config: &cfg,
                forge: &forge,
                git_run: None,
                locks: None,
            },
        )
        .expect("reconcile t14");
    assert_eq!(report.superseded, 1, "{report:?}");
    assert_eq!(
        read(store, |r| r.meta_get(META_LAST_NETWORK_AT)).expect("meta"),
        None,
        "T14: superseded sole failed network probe must withhold META_LAST_NETWORK_AT"
    );

    // 2. T10: skipped v14 collision with sibling A in `Cleaning` and sibling B
    // unverified `Cleaned` — reconcile must NOT reopen B while A is `Cleaning`.
    let (alias_a, alias_b) = write(store, |tx| {
        tx.meta_set(
            crate::dbio::REKEY_V14_META_KEY,
            r#"{"rekeyed":0,"merged":0,"skipped_collisions":1,"blockers_updated":0}"#,
        )?;
        let a = tx.insert_object(&NewObject {
            type_key: "pr".to_owned(),
            subtype: None,
            locator_key: "pr:https://github.com/Acme/Race/pull/5".to_owned(),
            locator_json: r#"{"url":"https://github.com/Acme/Race/pull/5"}"#.to_owned(),
            status: Status::Cleaning,
            needs_validation: false,
            status_reason: "claiming".to_owned(),
            now: "2026-11-14T00:01:00.000Z".to_owned(),
            planes: ObjectPlanes::for_initial_status(Status::Cleaning, "2026-11-14T00:01:00.000Z"),
        })?;
        let b = tx.insert_object(&NewObject {
            type_key: "pr".to_owned(),
            subtype: None,
            locator_key: "pr:https://github.com/acme/race/pull/5".to_owned(),
            locator_json: r#"{"url":"https://github.com/acme/race/pull/5"}"#.to_owned(),
            status: Status::Cleaned,
            needs_validation: false,
            status_reason: "closed by hook".to_owned(),
            now: "2026-11-14T00:01:00.000Z".to_owned(),
            planes: ObjectPlanes::for_initial_status(Status::Cleaned, "2026-11-14T00:01:00.000Z"),
        })?;
        tx.set_close_metadata(
            b,
            &CloseMetadata {
                verified: Some(CloseVerification::Unverified),
                rule: Some("X201".to_owned()),
                prior_status: Some(Status::Active),
                bypass: false,
            },
        )?;
        Ok((a, b))
    })
    .expect("seed t10 collision");
    let _ = alias_a;

    struct OpenForge;
    impl ForgePort for OpenForge {
        fn pr_state(&self, _url: &str) -> std::io::Result<PrState> {
            Ok(PrState::Open)
        }
    }

    let r2 = svc
        .reconcile(
            &caller(Source::Human, None),
            &ReconcileRequest {
                scope: Scope::All,
                dry_run: false,
                network_override: Some(true),
                verify_only: true,
                open_only: false,
                older_than: None,
                past_sla_only: false,
                background: false,
                config: &cfg,
                forge: &OpenForge,
                git_run: None,
                locks: None,
            },
        )
        .expect("reconcile t10");
    assert_eq!(r2.superseded, 1, "{r2:?}");
    assert!(r2.reopened_closes.is_empty(), "{r2:?}");
    assert_eq!(
        read(store, |r| r.object(alias_b))
            .expect("read")
            .expect("b")
            .status,
        Status::Cleaned,
        "T10: cleaned PR alias must stay Cleaned while canonical sibling holds Cleaning claim"
    );
}

/// P1: a failing dispatcher transaction rolls back without claiming
/// `delivery_key`, so a subsequent retry with the same `call_id` succeeds.
fn v13_failed_dispatcher_retry_with_same_delivery_key(store: &dyn Store) {
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::hook::dispatch::{Applied, HookDispatcher, HookRequest, handle};
    use crate::hook::{HookEnv, HookEvent};
    use crate::model::HookOutcome;
    use crate::store::{StoreResult, StoreTx};

    struct FailOnce {
        failed_once: AtomicBool,
    }
    impl HookDispatcher for FailOnce {
        type Facts = ();
        fn gather(&self, _event: &HookEvent) {}
        fn apply(
            &self,
            _tx: &mut dyn StoreTx,
            _event: &HookEvent,
            _facts: &(),
            _now: &str,
        ) -> StoreResult<Applied> {
            if !self.failed_once.swap(true, Ordering::SeqCst) {
                return Err(crate::BrotError::new(ErrorCode::Io, "transient boom"));
            }
            Ok(Applied::default())
        }
    }

    let dispatcher = FailOnce {
        failed_once: AtomicBool::new(false),
    };
    let payload = br#"{"session_id":"s-retry","tool_use_id":"toolu_retry_1","tool_name":"Bash","tool_input":{"command":"touch /w/a"},"tool_response":{"stdout":""}}"#;
    let env = HookEnv::default();
    let req = HookRequest {
        harness: Harness::ClaudeCode,
        event: "post-tool-use",
        payload,
        env: &env,
        plugin_version: None,
        received_at: "2026-11-14T09:00:00.000Z".to_owned(),
    };

    let first = handle(Some(store), &dispatcher, &req);
    assert_eq!(first.outcome, HookOutcome::Error);
    assert!(first.recorded);

    // Retry with the exact same `tool_use_id` must succeed because the failed
    // transaction rolled back without claiming `delivery_key`.
    let second = handle(Some(store), &dispatcher, &req);
    assert_eq!(second.outcome, HookOutcome::Ok);
    assert!(second.recorded);

    // Third delivery is now properly deduplicated.
    let third = handle(Some(store), &dispatcher, &req);
    assert_eq!(third.outcome, HookOutcome::Ignored);
    assert_eq!(
        third.ignored,
        Some(crate::hook::IgnoreReason::DuplicateDelivery)
    );
}
