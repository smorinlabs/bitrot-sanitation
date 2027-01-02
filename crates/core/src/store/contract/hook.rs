//! Contract cases for the `hook_events` primitives (P04-T01):
//! `insert_hook_event` and `hook_events`, and their export round trip;
//! and the session primitives the hook dispatcher writes (P04-T03):
//! `set_session_start`, `set_session_end`, `set_last_event`; and
//! `set_last_fyi`, which the session-start context writes (P04-T04).

use crate::model::{
    Harness, HookEventRow, HookOutcome, Liveness, SessionEnd, SessionId, SessionLinkRow,
    StartSource,
};
use crate::store::{Store, read, write};

pub(super) fn run<S: Store>(make: &impl Fn() -> S) {
    hook_events_round_trip(&make());
    hook_events_refuse_an_unknown_session(&make());
    related_hook_events_follow_the_scope(&make());
    hook_events_export_and_import(&make(), &make());
    session_hook_primitives_round_trip(&make());
    session_hook_columns_export_and_import(&make(), &make());
    last_fyi_round_trip(&make(), &make());
}

fn row(session: Option<SessionId>, event: &str, outcome: HookOutcome) -> HookEventRow {
    HookEventRow {
        id: None,
        session_id: session,
        harness: Harness::ClaudeCode.slug(),
        event: event.to_owned(),
        outcome,
        plugin_version: None,
        received_at: "2026-11-14T09:00:00.000Z".to_owned(),
        delivery_key: None,
    }
}

/// Seed one session and three events; return the session.
fn seed(store: &dyn Store) -> SessionId {
    write(store, |tx| {
        let s = tx.insert_session(
            &Harness::ClaudeCode.slug(),
            "c-1",
            StartSource::Startup,
            "2026-11-14T08:59:00.000Z",
        )?;
        tx.insert_hook_event(&row(Some(s), "session-start", HookOutcome::Ok))?;
        tx.insert_hook_event(&row(None, "pre-tool", HookOutcome::Ignored))?;
        let mut err = row(None, "post-tool-use", HookOutcome::Error);
        err.harness = Harness::Muse.slug();
        err.plugin_version = Some("0.4.0".to_owned());
        tx.insert_hook_event(&err)?;
        Ok(s)
    })
    .expect("seed hook events")
}

fn hook_events_round_trip(store: &dyn Store) {
    assert!(read(store, |r| r.hook_events()).expect("empty").is_empty());
    let s = seed(store);
    let rows = read(store, |r| r.hook_events()).expect("hook events");
    let ids: Vec<Option<i64>> = rows.iter().map(|r| r.id).collect();
    assert_eq!(
        ids,
        [Some(1), Some(2), Some(3)],
        "ordered by id, ids assigned"
    );
    assert_eq!(rows[0].session_id, Some(s));
    assert_eq!(rows[0].event, "session-start");
    assert_eq!(rows[0].outcome, HookOutcome::Ok);
    assert_eq!(rows[1].session_id, None);
    assert_eq!(rows[1].outcome, HookOutcome::Ignored);
    assert_eq!(rows[2].harness, Harness::Muse);
    assert_eq!(rows[2].outcome, HookOutcome::Error);
    assert_eq!(rows[2].plugin_version.as_deref(), Some("0.4.0"));
    assert_eq!(rows[2].received_at, "2026-11-14T09:00:00.000Z");
}

/// P54: the session's own events and those of the sessions it spawned, not
/// its parent's, and none without a session.
fn related_hook_events_follow_the_scope(store: &dyn Store) {
    let parent = seed(store);
    let child = write(store, |tx| {
        let at = "2026-11-14T09:00:00.000Z";
        let c = tx.insert_session(
            &Harness::ClaudeCode.slug(),
            "c-2",
            StartSource::Subagent,
            at,
        )?;
        tx.insert_session_link(
            &SessionLinkRow {
                src: parent,
                dst: c,
                kind: "spawned".to_owned(),
                link_source: "hook".to_owned(),
                rule: "test".to_owned(),
            },
            at,
        )?;
        tx.insert_hook_event(&row(Some(c), "pre-tool", HookOutcome::Ignored))?;
        Ok(c)
    })
    .expect("seed a child");
    let of = |s| -> Vec<(Option<SessionId>, String)> {
        read(store, |r| r.related_hook_events(s))
            .expect("related events")
            .into_iter()
            .map(|e| (e.session_id, e.event))
            .collect()
    };
    let own = (Some(child), "pre-tool".to_owned());
    assert_eq!(
        of(parent),
        [(Some(parent), "session-start".to_owned()), own.clone()]
    );
    assert_eq!(of(child), [own]);
}

fn hook_events_refuse_an_unknown_session(store: &dyn Store) {
    let err = write(store, |tx| {
        tx.insert_hook_event(&row(Some(SessionId(99)), "session-start", HookOutcome::Ok))
    });
    assert!(err.is_err(), "the session reference is enforced");
    assert!(read(store, |r| r.hook_events()).expect("rows").is_empty());
}

fn hook_events_export_and_import(from: &dyn Store, to: &dyn Store) {
    seed(from);
    let snap = read(from, |r| r.snapshot()).expect("snapshot");
    let exported = &snap.tables["hook_events"];
    assert_eq!(exported.len(), 3, "hook events are exported");
    assert_eq!(exported[2]["plugin_version"], "0.4.0");
    assert_eq!(exported[0]["session_id"], 1);
    let tables: crate::dbio::Tables = snap
        .tables
        .iter()
        .filter(|(k, _)| k.as_str() != "meta")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    write(to, |tx| tx.import_tables(&tables)).expect("import");
    assert_eq!(
        read(from, |r| r.hook_events()).expect("from"),
        read(to, |r| r.hook_events()).expect("to")
    );
}

const T1: &str = "2026-11-14T09:01:00.000Z";
const T2: &str = "2026-11-14T09:02:00.000Z";

fn session_hook_primitives_round_trip(store: &dyn Store) {
    let s = seed(store);
    let row = read(store, |r| r.session(s))
        .expect("read")
        .expect("session");
    assert_eq!(
        (row.end_reason, row.last_event_at, row.start_cwd),
        (None, None, None)
    );
    write(store, |tx| {
        tx.set_session_start(s, StartSource::Clear, Some("/w/repo"))?;
        tx.set_last_event(s, T1)?;
        tx.set_session_end(
            s,
            Some(&SessionEnd {
                reason: "clear".to_owned(),
                at: T2.to_owned(),
            }),
        )
    })
    .expect("writes");
    let row = read(store, |r| r.session(s))
        .expect("read")
        .expect("session");
    assert_eq!(row.start_source, Some(StartSource::Clear));
    assert_eq!(row.start_cwd.as_deref(), Some("/w/repo"));
    assert_eq!(row.last_event_at.as_deref(), Some(T1));
    assert_eq!(row.liveness, Liveness::Ended);
    assert_eq!(row.end_reason.as_deref(), Some("clear"));
    assert_eq!(row.ended_at.as_deref(), Some(T2));

    // Reopening (a resumed session keeps its ID) clears the end facts.
    write(store, |tx| {
        tx.set_session_end(s, None)?;
        tx.set_session_start(s, StartSource::Resume, None)
    })
    .expect("reopen");
    let row = read(store, |r| r.session(s))
        .expect("read")
        .expect("session");
    assert_eq!(row.liveness, Liveness::Active);
    assert_eq!((row.end_reason, row.ended_at), (None, None));
    assert_eq!(row.start_source, Some(StartSource::Resume));
    assert_eq!(row.start_cwd, None, "start_cwd is written as given");

    let missing = SessionId(99);
    assert!(
        write(store, |tx| tx.set_session_start(
            missing,
            StartSource::Startup,
            None
        ))
        .is_err()
    );
    assert!(write(store, |tx| tx.set_last_event(missing, T1)).is_err());
    assert!(write(store, |tx| tx.set_session_end(missing, None)).is_err());
}

fn session_hook_columns_export_and_import(from: &dyn Store, to: &dyn Store) {
    let s = seed(from);
    write(from, |tx| {
        tx.set_session_start(s, StartSource::Startup, Some("/w/repo"))?;
        tx.set_last_event(s, T1)?;
        tx.set_session_end(
            s,
            Some(&SessionEnd {
                reason: "logout".to_owned(),
                at: T2.to_owned(),
            }),
        )
    })
    .expect("writes");
    let snap = read(from, |r| r.snapshot()).expect("snapshot");
    let exported = &snap.tables["sessions"][0];
    assert_eq!(exported["end_reason"], "logout");
    assert_eq!(exported["last_event_at"], T1);
    assert_eq!(exported["start_cwd"], "/w/repo");
    let tables: crate::dbio::Tables = snap
        .tables
        .iter()
        .filter(|(k, _)| k.as_str() != "meta")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    write(to, |tx| tx.import_tables(&tables)).expect("import");
    assert_eq!(
        read(from, |r| r.session(s)).expect("from"),
        read(to, |r| r.session(s)).expect("to")
    );
}

fn last_fyi_round_trip(from: &dyn Store, to: &dyn Store) {
    let s = seed(from);
    let row = read(from, |r| r.session(s))
        .expect("read")
        .expect("session");
    assert_eq!(row.last_fyi_at, None, "never shown a context yet");
    write(from, |tx| tx.set_last_fyi(s, T1)).expect("first");
    write(from, |tx| tx.set_last_fyi(s, T2)).expect("second");
    let row = read(from, |r| r.session(s))
        .expect("read")
        .expect("session");
    assert_eq!(row.last_fyi_at.as_deref(), Some(T2), "the latest wins");
    assert_eq!(row.last_event_at, None, "only last_fyi_at moves");
    assert!(write(from, |tx| tx.set_last_fyi(SessionId(99), T1)).is_err());

    let snap = read(from, |r| r.snapshot()).expect("snapshot");
    assert_eq!(snap.tables["sessions"][0]["last_fyi_at"], T2);
    let tables: crate::dbio::Tables = snap
        .tables
        .iter()
        .filter(|(k, _)| k.as_str() != "meta")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    write(to, |tx| tx.import_tables(&tables)).expect("import");
    let row = read(to, |r| r.session(s)).expect("read").expect("session");
    assert_eq!(row.last_fyi_at.as_deref(), Some(T2));
}
