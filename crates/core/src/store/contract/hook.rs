//! Contract cases for the `hook_events` primitives (P04-T01):
//! `insert_hook_event` and `hook_events`, and their export round trip.

use crate::model::{Harness, HookEventRow, HookOutcome, SessionId, StartSource};
use crate::store::{Store, read, write};

pub(super) fn run<S: Store>(make: &impl Fn() -> S) {
    hook_events_round_trip(&make());
    hook_events_refuse_an_unknown_session(&make());
    hook_events_export_and_import(&make(), &make());
}

fn row(session: Option<SessionId>, event: &str, outcome: HookOutcome) -> HookEventRow {
    HookEventRow {
        id: None,
        session_id: session,
        harness: Harness::ClaudeCode,
        event: event.to_owned(),
        outcome,
        plugin_version: None,
        received_at: "2026-11-14T09:00:00.000Z".to_owned(),
    }
}

/// Seed one session and three events; return the session.
fn seed(store: &dyn Store) -> SessionId {
    write(store, |tx| {
        let s = tx.insert_session(
            Harness::ClaudeCode,
            "c-1",
            StartSource::Startup,
            "2026-11-14T08:59:00.000Z",
        )?;
        tx.insert_hook_event(&row(Some(s), "session-start", HookOutcome::Ok))?;
        tx.insert_hook_event(&row(None, "pre-tool", HookOutcome::Ignored))?;
        let mut err = row(None, "post-tool-use", HookOutcome::Error);
        err.harness = Harness::Muse;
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
