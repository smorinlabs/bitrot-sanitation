//! Contract cases for the narrow reads behind `doctor`'s hook and
//! attribution sections (P04-T05; FR-HOOK-5a, 9): `hook_event_stats` and
//! `registration_stats`.

use crate::model::{
    Harness, HookEventRow, HookOutcome, NewObject, ObjectPlanes, SessionId, Source, StartSource,
    Status,
};
use crate::store::{HookEventStats, RegistrationStats, Store, read, write};

pub(super) fn run<S: Store>(make: &impl Fn() -> S) {
    hook_event_stats_per_harness(&make());
    registration_stats_since(&make());
}

fn event(
    harness: Harness,
    event: &str,
    outcome: HookOutcome,
    version: Option<&str>,
    at: &str,
) -> HookEventRow {
    HookEventRow {
        id: None,
        session_id: None,
        harness: harness.slug(),
        event: event.to_owned(),
        outcome,
        plugin_version: version.map(str::to_owned),
        received_at: at.to_owned(),
        delivery_key: None,
    }
}

fn hook_event_stats_per_harness(store: &dyn Store) {
    assert_eq!(
        read(store, |r| r.hook_event_stats("2026-11-14T00:00:00.000Z")).expect("empty"),
        Vec::<HookEventStats>::new()
    );
    write(store, |tx| {
        for row in [
            // Old: before `since`, but still the newest version seen.
            event(
                Harness::Muse,
                "session-start",
                HookOutcome::Ok,
                Some("0.4.0"),
                "2026-11-10T09:00:00.000Z",
            ),
            event(
                Harness::ClaudeCode,
                "session-start",
                HookOutcome::Ok,
                Some("0.3.9"),
                "2026-11-13T09:00:00.000Z",
            ),
            event(
                Harness::ClaudeCode,
                "post-tool-use",
                HookOutcome::Error,
                Some("0.4.1"),
                "2026-11-14T08:00:00.000Z",
            ),
            event(
                Harness::ClaudeCode,
                "pre-tool",
                HookOutcome::Ignored,
                None,
                "2026-11-14T09:00:00.000Z",
            ),
            event(
                Harness::Muse,
                "post-tool-use",
                HookOutcome::Error,
                None,
                "2026-11-11T09:00:00.000Z",
            ),
        ] {
            tx.insert_hook_event(&row)?;
        }
        Ok(())
    })
    .expect("seed");
    let stats = read(store, |r| r.hook_event_stats("2026-11-14T00:00:00.000Z")).expect("stats");
    let claude = HookEventStats {
        harness: Harness::ClaudeCode.slug(),
        last: HookEventRow {
            id: Some(4),
            ..event(
                Harness::ClaudeCode,
                "pre-tool",
                HookOutcome::Ignored,
                None,
                "2026-11-14T09:00:00.000Z",
            )
        },
        plugin_version: Some("0.4.1".to_owned()),
        events: 2,
        errors: 1,
    };
    let muse = HookEventStats {
        harness: Harness::Muse.slug(),
        last: HookEventRow {
            id: Some(5),
            ..event(
                Harness::Muse,
                "post-tool-use",
                HookOutcome::Error,
                None,
                "2026-11-11T09:00:00.000Z",
            )
        },
        plugin_version: Some("0.4.0".to_owned()),
        events: 0,
        errors: 0,
    };
    assert_eq!(
        stats,
        vec![claude, muse],
        "one entry per harness with events, in harness text order"
    );
    let all = read(store, |r| r.hook_event_stats("2026-11-01T00:00:00.000Z")).expect("stats");
    assert_eq!((all[0].events, all[0].errors), (3, 1));
    assert_eq!((all[1].events, all[1].errors), (2, 1));
}

fn object(n: u32) -> NewObject {
    NewObject {
        type_key: "file".to_owned(),
        subtype: None,
        locator_key: format!("/w/f{n}"),
        locator_json: format!(r#"{{"path":"/w/f{n}"}}"#),
        status: Status::Active,
        needs_validation: false,
        status_reason: "registered".to_owned(),
        now: "2026-11-10T00:00:00.000Z".to_owned(),
        planes: ObjectPlanes::ephemeral_unknown(),
    }
}

fn registration_stats_since(store: &dyn Store) {
    let since = "2026-11-14T00:00:00.000Z";
    assert_eq!(
        read(store, |r| r.registration_stats(since)).expect("empty"),
        RegistrationStats::default()
    );
    write(store, |tx| {
        let claude = tx.insert_session(
            &Harness::ClaudeCode.slug(),
            "c-1",
            StartSource::Startup,
            "2026-11-10T00:00:00.000Z",
        )?;
        let codex = tx.insert_session(
            &Harness::Codex.slug(),
            "x-1",
            StartSource::Startup,
            "2026-11-10T00:00:00.000Z",
        )?;
        let rows: [(Option<SessionId>, Source, &str); 7] = [
            (Some(claude), Source::Agent, "2026-11-14T01:00:00.000Z"),
            (
                Some(claude),
                Source::AgentRequested,
                "2026-11-14T02:00:00.000Z",
            ),
            // Before `since`: not counted.
            (Some(codex), Source::Agent, "2026-11-13T23:59:59.999Z"),
            // A hook registration proves nothing about the agent shell.
            (Some(codex), Source::Hook, "2026-11-14T03:00:00.000Z"),
            (None, Source::Unattributed, "2026-11-14T04:00:00.000Z"),
            (None, Source::Unattributed, "2026-11-13T04:00:00.000Z"),
            (None, Source::Human, "2026-11-14T05:00:00.000Z"),
        ];
        for (n, (session, source, at)) in (0..).zip(rows) {
            let id = tx.insert_object(&object(n))?;
            tx.insert_registration(id, session, source, "test", at)?;
        }
        // A session named by the --session flag proves nothing about the
        // agent shell's environment: not counted.
        for (n, origin) in [
            (
                7,
                "argv:brot object register /w/f7 --type file --session claude-code:c-1",
            ),
            (
                8,
                "argv:brot --session=claude-code:c-1 object register /w/f8",
            ),
        ] {
            let id = tx.insert_object(&object(n))?;
            tx.insert_registration(
                id,
                Some(claude),
                Source::Agent,
                origin,
                "2026-11-14T06:00:00.000Z",
            )?;
        }
        // An argument that merely contains the text still counts.
        let id = tx.insert_object(&object(9))?;
        tx.insert_registration(
            id,
            Some(claude),
            Source::Agent,
            "argv:brot object register /w/--session-notes",
            "2026-11-14T06:00:00.000Z",
        )?;
        Ok(())
    })
    .expect("seed");
    assert_eq!(
        read(store, |r| r.registration_stats(since)).expect("stats"),
        RegistrationStats {
            unattributed: 1,
            resolved: vec![(Harness::ClaudeCode.slug(), 3)],
        }
    );
}
