//! P03-TS01: both stores return the same D-21 scope (design §3.6, §7) for
//! random session-link graphs, including cycles, forks, and inferred links,
//! and random action kinds (some of which never widen the scope).
use crate::support;

use std::collections::BTreeSet;

use bitrot_sanitation::sqlite::SqliteStore;
use bitrot_sanitation_core::model::{
    Action, ActionRow, Harness, NewObject, ObjectId, ScopeProvenance, SessionId, SessionLinkRow,
    Source, StartSource, Status,
};
use bitrot_sanitation_core::store::{self, InMemoryStore, NON_SCOPING_ACTIONS, Store};
use proptest::prelude::*;

const T0: &str = "2026-11-12T09:00:00.000Z";
const KINDS: [&str; 3] = ["continues", "forked_from", "spawned"];
const SOURCES: [&str; 3] = ["hook", "inferred", "human"];

#[derive(Debug, Clone)]
struct Graph {
    sessions: usize,
    objects: usize,
    links: Vec<(usize, usize, usize, usize)>,
    actions: Vec<(usize, usize, usize)>,
}

fn graph() -> impl Strategy<Value = Graph> {
    (1usize..=7, 1usize..=6).prop_flat_map(|(n, m)| {
        (
            proptest::collection::vec((0..n, 0..n, 0..3usize, 0..3usize), 0..=14),
            proptest::collection::vec((0..n, 0..m, 0..Action::ALL.len()), 0..=12),
        )
            .prop_map(move |(links, actions)| Graph {
                sessions: n,
                objects: m,
                links,
                actions,
            })
    })
}

fn sid(i: usize) -> SessionId {
    SessionId(i64::try_from(i).expect("small index") + 1)
}

fn seed(store: &dyn Store, g: &Graph) {
    store::write(store, |tx| {
        for i in 0..g.sessions {
            tx.insert_session(
                &Harness::Codex.slug(),
                &format!("s{i}"),
                StartSource::Startup,
                T0,
            )?;
        }
        for j in 0..g.objects {
            tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: format!("file:/w/{j}"),
                locator_json: format!("{{\"path\":\"/w/{j}\"}}"),
                status: Status::Active,
                needs_validation: false,
                status_reason: "registered".to_owned(),
                now: T0.to_owned(),
                planes: bitrot_sanitation_core::model::ObjectPlanes::ephemeral_unknown(),
            })?;
        }
        for &(src, dst, kind, source) in &g.links {
            if src != dst {
                tx.insert_session_link(
                    &SessionLinkRow {
                        src: sid(src),
                        dst: sid(dst),
                        kind: KINDS[kind].to_owned(),
                        link_source: SOURCES[source].to_owned(),
                        rule: "proptest".to_owned(),
                    },
                    T0,
                )?;
            }
        }
        let machine_id = tx.machine_id()?;
        for &(s, o, a) in &g.actions {
            tx.append_action(&ActionRow {
                id: None,
                ts: T0.to_owned(),
                action: Action::ALL[a],
                object_id: Some(ObjectId(i64::try_from(o).expect("small index") + 1)),
                session_id: Some(sid(s)),
                harness: Some(Harness::Codex.slug()),
                trust: Source::Agent,
                hostname: "h".to_owned(),
                machine_id: machine_id.clone(),
                os_user: "u".to_owned(),
                brot_version: "0.3.0".to_owned(),
                detail: "{}".to_owned(),
            })?;
        }
        Ok(())
    })
    .expect("seed the graph");
}

/// A fixed point over the edge list: an independent statement of the rule.
fn reference(
    g: &Graph,
    start: usize,
) -> (
    Vec<SessionId>,
    Vec<(SessionId, ScopeProvenance)>,
    Vec<ObjectId>,
) {
    // Mirror `session_links` PRIMARY KEY (src, dst, kind) ON CONFLICT DO NOTHING:
    // the first inserted link for each `(src, dst, kind)` wins.
    let mut stored_links: Vec<(usize, usize, usize, usize)> = Vec::new();
    let mut seen_keys: BTreeSet<(usize, usize, usize)> = BTreeSet::new();
    for &(src, dst, kind, source) in &g.links {
        if src != dst && seen_keys.insert((src, dst, kind)) {
            stored_links.push((src, dst, kind, source));
        }
    }
    let mut auth = BTreeSet::from([start]);
    loop {
        let before = auth.len();
        for &(src, dst, kind, source) in &stored_links {
            if auth.contains(&src) && KINDS[kind] != "forked_from" && SOURCES[source] != "inferred"
            {
                auth.insert(dst);
            }
        }
        if auth.len() == before {
            break;
        }
    }
    let mut scope = BTreeSet::from([start]);
    loop {
        let before = scope.len();
        for &(src, dst, kind, _) in &stored_links {
            if scope.contains(&src) && KINDS[kind] != "forked_from" {
                scope.insert(dst);
            }
        }
        if scope.len() == before {
            break;
        }
    }
    let prov: Vec<(SessionId, ScopeProvenance)> = scope
        .iter()
        .map(|&s| {
            let p = if auth.contains(&s) {
                ScopeProvenance::Authoritative
            } else {
                ScopeProvenance::Inferred
            };
            (sid(s), p)
        })
        .collect();
    let objects: BTreeSet<usize> = g
        .actions
        .iter()
        .filter(|(s, _, a)| scope.contains(s) && !NON_SCOPING_ACTIONS.contains(&Action::ALL[*a]))
        .map(|(_, o, _)| *o)
        .collect();
    (
        scope.into_iter().map(sid).collect(),
        prov,
        objects
            .into_iter()
            .map(|o| ObjectId(i64::try_from(o).expect("small index") + 1))
            .collect(),
    )
}

fn walk(
    store: &dyn Store,
    s: SessionId,
) -> (
    Vec<SessionId>,
    Vec<(SessionId, ScopeProvenance)>,
    Vec<ObjectId>,
) {
    store::read(store, |r| {
        Ok((
            r.related_sessions(s)?,
            r.related_session_provenance(s)?,
            r.related_objects(s)?.iter().map(|o| o.id).collect(),
        ))
    })
    .expect("walk")
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn both_stores_return_the_same_scope(g in graph()) {
        let memory = InMemoryStore::new();
        let db = support::fresh_migrated_db("scope-prop");
        let sqlite = SqliteStore::open(&db).unwrap();
        seed(&memory, &g);
        seed(&sqlite, &g);
        for i in 0..g.sessions {
            let want = reference(&g, i);
            prop_assert_eq!(&walk(&memory, sid(i)), &want, "memory, session {}", i);
            prop_assert_eq!(&walk(&sqlite, sid(i)), &want, "sqlite, session {}", i);
        }
    }
}
