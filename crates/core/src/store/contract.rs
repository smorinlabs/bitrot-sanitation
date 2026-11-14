//! `assert_store_contract` (design §3.6; P02-TS01): the behaviors every
//! [`Store`] must show, run against `InMemoryStore` here and against
//! `SqliteStore` in the facade's tests.
//!
//! The SQLite-only half of TS01 (the `action_log` triggers refuse raw
//! `UPDATE` and `DELETE`) lives with `SqliteStore`, because the port itself
//! offers no way to change or remove an entry.

use std::path::PathBuf;

use super::{Store, read, write};
use crate::context::{Caller, SessionRef};
use crate::error::ErrorCode;
use crate::fakes::{FakeFs, FakeGit, FixedClock};
use crate::model::{
    Action, ActionRow, BlockerId, BlockerKind, BlockerState, ConditionKind, Harness, NewBlocker,
    NewObject, NoteRow, ObjectId, SessionId, Source, StartSource, Status, StatusUpdate,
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
    write_rolls_back_on_error(&make());
    sessions_and_scope(&make());
    action_entries_carry_identity(&make());
    blockers_drive_status(&make());
    primitives_round_trip(&make());
    primitives_enforce_constraints(&make());
    status_checked_at_tracks_checks(&make());
    blocker_evaluations_round_trip(&make());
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
    assert_eq!(a.harness, Some(Harness::ClaudeCode));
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
            Harness::Codex,
            "t-1",
            StartSource::Startup,
            "2026-11-12T09:00:00.000Z",
        )
    })
    .expect("insert session");
    let dup = write(store, |tx| {
        tx.insert_session(
            Harness::Codex,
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
    };
    let (a, b, s) = write(store, |tx| {
        let a = tx.insert_object(&new_object("a"))?;
        let b = tx.insert_object(&new_object("b"))?;
        let s = tx.insert_session(Harness::Codex, "c-1", StartSource::Startup, NOW)?;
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
