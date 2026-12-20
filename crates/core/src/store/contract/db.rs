//! Contract cases for the export, import, and prune primitives
//! (P03-TS05): `snapshot`, `import_tables`, `prune_objects`.

use super::{World, caller, file};
use crate::dbio::{TABLES, Tables};
use crate::error::ErrorCode;
use crate::model::{
    BlockerId, ConditionKind, Harness, Liveness, ObjectId, SessionLinkRow, SessionProcess, Source,
    StartSource,
};
use crate::service::BlockerSpec;
use crate::store::{Store, read, write};

pub(super) fn run<S: Store>(make: &impl Fn() -> S) {
    snapshot_lists_every_table(&make());
    snapshot_round_trips_through_import(&make(), &make());
    import_is_all_or_nothing(&make(), &make());
    prune_removes_objects_and_their_rows(&make());
    prune_rolls_back_with_its_write(&make());
    ids_freed_by_a_prune_are_never_assigned_again(&make());
    import_enforces_the_schema_rules(make);
    session_links_sort_by_their_full_key(&make());
}

/// R5: both stores refuse the same bad rows on import, with `BROT201`, and
/// load nothing; and both apply the schema's column defaults.
fn import_enforces_the_schema_rules<S: Store>(make: &impl Fn() -> S) {
    let from = make();
    seed(&from);
    let base = without_meta(&read(&from, |r| r.snapshot()).expect("snapshot").tables);
    let row = |v: serde_json::Value| v.as_object().expect("a row").clone();
    let first = |t: &str| base[t][0].clone();
    let ts = "2026-11-12T09:00:00.000Z";
    let objects = &base["objects"];
    let (a, b) = (objects[0]["id"].clone(), objects[1]["id"].clone());
    let sessions = &base["sessions"];
    let s1 = sessions[0]["id"].clone();
    let checked = base["blockers"]
        .iter()
        .find(|b| b["kind"] == "checked")
        .expect("a checked blocker")
        .clone();
    let with = |mut r: crate::dbio::Row, pairs: &[(&str, serde_json::Value)]| {
        for (k, v) in pairs {
            r.insert((*k).to_owned(), v.clone());
        }
        r
    };
    let cases: Vec<(&str, &str, crate::dbio::Row)> = vec![
        (
            "object self-link",
            "object_links",
            row(serde_json::json!({ "src": a, "dst": a, "kind": "depends_on", "created_at": ts })),
        ),
        (
            "object link kind",
            "object_links",
            row(serde_json::json!({ "src": a, "dst": b, "kind": "blocks", "created_at": ts })),
        ),
        (
            "duplicate object link",
            "object_links",
            first("object_links"),
        ),
        (
            "duplicate (type, locator_key)",
            "objects",
            with(first("objects"), &[("id", serde_json::json!(900))]),
        ),
        (
            "duplicate (harness, harness_session_id)",
            "sessions",
            with(first("sessions"), &[("id", serde_json::json!(900))]),
        ),
        (
            "last_result maybe",
            "blockers",
            with(
                checked.clone(),
                &[
                    ("id", serde_json::json!(900)),
                    ("last_result", serde_json::json!("maybe")),
                ],
            ),
        ),
        (
            "checked blocker without reference",
            "blockers",
            with(
                checked,
                &[
                    ("id", serde_json::json!(901)),
                    ("reference", serde_json::Value::Null),
                ],
            ),
        ),
        (
            "session self-link",
            "session_links",
            row(
                serde_json::json!({ "src": s1, "dst": s1, "kind": "continues", "link_source": "human", "rule": "r", "created_at": ts }),
            ),
        ),
        (
            "session link kind",
            "session_links",
            row(
                serde_json::json!({ "src": sessions[1]["id"], "dst": s1, "kind": "cousin", "link_source": "human", "rule": "r", "created_at": ts }),
            ),
        ),
        (
            "session link source",
            "session_links",
            row(
                serde_json::json!({ "src": sessions[1]["id"], "dst": s1, "kind": "spawned", "link_source": "guess", "rule": "r", "created_at": ts }),
            ),
        ),
        (
            "duplicate session link",
            "session_links",
            first("session_links"),
        ),
        (
            "id written as a real",
            "objects",
            with(
                first("objects"),
                &[
                    ("id", serde_json::json!(902.0)),
                    ("locator_key", serde_json::json!("/w/real")),
                ],
            ),
        ),
        // P06 review F15: the command columns hold argv JSON or null.
        (
            "delete_command an integer",
            "objects",
            with(
                first("objects"),
                &[
                    ("id", serde_json::json!(903)),
                    ("locator_key", serde_json::json!("/w/c1")),
                    ("delete_command", serde_json::json!(5)),
                ],
            ),
        ),
        (
            "delete_command not JSON",
            "objects",
            with(
                first("objects"),
                &[
                    ("id", serde_json::json!(904)),
                    ("locator_key", serde_json::json!("/w/c2")),
                    ("delete_command", serde_json::json!("gcloud delete x")),
                ],
            ),
        ),
        (
            "check_command an empty array",
            "objects",
            with(
                first("objects"),
                &[
                    ("id", serde_json::json!(905)),
                    ("locator_key", serde_json::json!("/w/c3")),
                    ("check_command", serde_json::json!("[]")),
                ],
            ),
        ),
        (
            "check_command a JSON array value",
            "objects",
            with(
                first("objects"),
                &[
                    ("id", serde_json::json!(906)),
                    ("locator_key", serde_json::json!("/w/c4")),
                    ("check_command", serde_json::json!(["/bin/true"])),
                ],
            ),
        ),
        (
            "check_timeout_ms zero",
            "objects",
            with(
                first("objects"),
                &[
                    ("id", serde_json::json!(907)),
                    ("locator_key", serde_json::json!("/w/c5")),
                    ("check_timeout_ms", serde_json::json!(0)),
                ],
            ),
        ),
        // Migration 14: sessions.harness CHECK allows any lowercase slug, so
        // dbio::check_harness_columns keeps both stores rejecting unknown slugs.
        (
            "unknown session harness slug",
            "sessions",
            with(
                first("sessions"),
                &[
                    ("id", serde_json::json!(908)),
                    ("harness", serde_json::json!("future-harness")),
                    ("harness_session_id", serde_json::json!("f-1")),
                ],
            ),
        ),
        (
            "unknown hook_events harness slug",
            "hook_events",
            row(serde_json::json!({
                "id": 909,
                "session_id": serde_json::Value::Null,
                "harness": "future-harness",
                "event": "session-start",
                "outcome": "ok",
                "plugin_version": serde_json::Value::Null,
                "received_at": ts,
            })),
        ),
        (
            "unknown action_log harness slug",
            "action_log",
            with(
                first("action_log"),
                &[
                    ("id", serde_json::json!(910)),
                    ("harness", serde_json::json!("future-harness")),
                ],
            ),
        ),
    ];
    for (what, table, bad) in cases {
        let mut t = base.clone();
        t.get_mut(table).expect("table").push(bad);
        let to = make();
        let e = write(&to, |tx| tx.import_tables(&t)).expect_err(what);
        assert_eq!(e.code, ErrorCode::Usage, "{what}: {e:?}");
        assert!(
            read(&to, |r| r.snapshot()).expect("snapshot").is_empty(),
            "{what}: nothing loads"
        );
    }
    // Columns with a schema default may be left out.
    let mut t = base.clone();
    let mut bare = first("objects");
    for col in ["orphaned", "needs_validation"] {
        bare.remove(col);
    }
    t.get_mut("objects").expect("objects")[0] = bare;
    let to = make();
    write(&to, |tx| tx.import_tables(&t)).expect("defaults apply");
    let o = &read(&to, |r| r.snapshot()).expect("snapshot").tables["objects"][0];
    assert_eq!(
        (o["orphaned"].clone(), o["needs_validation"].clone()),
        (serde_json::json!(0), serde_json::json!(0))
    );
}

/// R5: `session_links` come back in `(created_at, src, dst, kind)` order on
/// both stores, also when timestamps are equal.
fn session_links_sort_by_their_full_key(store: &dyn Store) {
    let ids = write(store, |tx| {
        let mut ids = Vec::new();
        for n in ["p", "c", "b", "a"] {
            ids.push(tx.insert_session(
                Harness::Codex,
                n,
                StartSource::Startup,
                "2026-11-12T09:00:00.000Z",
            )?);
        }
        Ok(ids)
    })
    .expect("sessions");
    let p = ids[0];
    write(store, |tx| {
        let link = |src, kind: &str| SessionLinkRow {
            src,
            dst: p,
            kind: kind.to_owned(),
            link_source: "hook".to_owned(),
            rule: "r".to_owned(),
        };
        // Inserted out of order; the first two share a timestamp.
        tx.insert_session_link(&link(ids[3], "spawned"), "2026-11-12T09:00:01.000Z")?;
        tx.insert_session_link(&link(ids[2], "forked_from"), "2026-11-12T09:00:01.000Z")?;
        tx.insert_session_link(&link(ids[3], "continues"), "2026-11-12T09:00:01.000Z")?;
        tx.insert_session_link(&link(ids[1], "continues"), "2026-11-12T09:00:02.000Z")?;
        Ok(())
    })
    .expect("links");
    let got: Vec<(i64, String)> = read(store, |r| r.session_links(p))
        .expect("links")
        .into_iter()
        .map(|l| (l.src.0, l.kind))
        .collect();
    let want = vec![
        (ids[2].0, "forked_from".to_owned()),
        (ids[3].0, "continues".to_owned()),
        (ids[3].0, "spawned".to_owned()),
        (ids[1].0, "continues".to_owned()),
    ];
    assert_eq!(got, want);
}

/// Register a few objects with notes, links, blockers, and a session.
fn seed(store: &dyn Store) -> (ObjectId, ObjectId, ObjectId) {
    let w = World::new();
    let svc = w.services(store);
    let agent = caller(Source::Agent, Some("s-1"));
    let human = caller(Source::Human, None);
    let mut req = file("a");
    req.note = Some("first".to_owned());
    let a = svc.register(&agent, &req).expect("register a").object.id;
    let b = svc
        .register(&human, &file("b"))
        .expect("register b")
        .object
        .id;
    let c = svc
        .register(&agent, &file("c"))
        .expect("register c")
        .object
        .id;
    svc.object_link(&human, b, a).expect("link");
    let checked = svc
        .blocker_add(
            &agent,
            c,
            &BlockerSpec::Checked {
                condition: ConditionKind::ObjectCleaned,
                reference: a.to_string(),
                base: None,
            },
            std::path::Path::new("/w"),
        )
        .expect("checked blocker");
    // Evaluation columns only `record_evaluation` writes (FR-STAT-8).
    write(store, |tx| {
        tx.record_evaluation(
            checked.id,
            "false",
            crate::model::BlockerState::Open,
            "2026-11-12T10:00:00.001Z",
        )
    })
    .expect("record an evaluation");
    let agent_blocker = svc
        .blocker_add(
            &agent,
            a,
            &BlockerSpec::Agent {
                text: "wait".to_owned(),
                reference: None,
            },
            std::path::Path::new("/w"),
        )
        .expect("agent blocker");
    svc.blocker_resolve(&human, agent_blocker.id, Some("done"))
        .expect("resolve");
    // Session columns and links that only the liveness and link primitives write.
    write(store, |tx| {
        let parent = tx
            .session_by_harness(Harness::ClaudeCode, "s-1")?
            .map(|s| s.id)
            .expect("the agent's session");
        let child = tx.insert_session(
            Harness::Codex,
            "t-2",
            StartSource::Fork,
            "2026-11-12T09:00:00.000Z",
        )?;
        tx.insert_session_link(
            &SessionLinkRow {
                src: child,
                dst: parent,
                kind: "forked_from".to_owned(),
                link_source: "hook".to_owned(),
                rule: "codex.session_meta.forked_from_id".to_owned(),
            },
            "2026-11-12T09:00:00.000Z",
        )?;
        tx.set_session_process(
            parent,
            &SessionProcess {
                transcript_path: Some("/t.jsonl".to_owned()),
                harness_pid: Some(4242),
                harness_pid_started: Some("Thu Nov 12 09:00:00 2026".to_owned()),
            },
        )?;
        tx.set_session_liveness(child, Liveness::PresumedDead, "2026-11-12T10:00:00.000Z")
    })
    .expect("session facts");
    (a, b, c)
}

fn without_meta(t: &Tables) -> Tables {
    t.iter()
        .filter(|(k, _)| k.as_str() != "meta")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn snapshot_lists_every_table(store: &dyn Store) {
    seed(store);
    let snap = read(store, |r| r.snapshot()).expect("snapshot");
    let names: Vec<&str> = snap.tables.keys().map(String::as_str).collect();
    let mut expected = TABLES.to_vec();
    expected.sort_unstable();
    assert_eq!(names, expected);
    assert!(!snap.is_empty());
    assert!(!snap.tables["action_log"].is_empty());
    assert_eq!(snap.tables["session_links"].len(), 1);
    let parent = &snap.tables["sessions"][0];
    assert_eq!(parent["harness_pid"], 4242);
    assert_eq!(parent["harness_pid_started"], "Thu Nov 12 09:00:00 2026");
    assert_eq!(
        snap.tables["sessions"][1]["liveness_checked_at"],
        "2026-11-12T10:00:00.000Z"
    );
    let checked = &snap.tables["blockers"][0];
    assert_eq!(
        (&checked["last_result"], &checked["last_evaluated_at"]),
        (
            &serde_json::json!("false"),
            &serde_json::json!("2026-11-12T10:00:00.001Z")
        ),
        "evaluation results are exported (FR-STAT-8)"
    );
}

fn snapshot_round_trips_through_import(from: &dyn Store, to: &dyn Store) {
    seed(from);
    let a = read(from, |r| r.snapshot()).expect("snapshot");
    let before = read(to, |r| r.snapshot()).expect("empty snapshot");
    assert!(before.is_empty(), "a fresh store is empty");
    assert_eq!(before.schema_version, a.schema_version);
    let tables = without_meta(&a.tables);
    write(to, |tx| tx.import_tables(&tables)).expect("import");
    let b = read(to, |r| r.snapshot()).expect("snapshot after import");
    assert_eq!(without_meta(&b.tables), tables, "every row round-trips");
    // The typed reads agree too.
    assert_eq!(
        read(from, |r| r.objects(None)).expect("objects"),
        read(to, |r| r.objects(None)).expect("objects")
    );
    assert_eq!(
        read(from, |r| r.blockers(None)).expect("blockers"),
        read(to, |r| r.blockers(None)).expect("blockers")
    );
    assert_eq!(
        read(from, |r| r.actions(None)).expect("actions"),
        read(to, |r| r.actions(None)).expect("actions")
    );
    assert_eq!(
        read(from, |r| r.sessions()).expect("sessions"),
        read(to, |r| r.sessions()).expect("sessions")
    );
    for s in read(from, |r| r.sessions()).expect("sessions") {
        assert_eq!(
            read(from, |r| r.session_links(s.id)).expect("links"),
            read(to, |r| r.session_links(s.id)).expect("links")
        );
    }
}

fn import_is_all_or_nothing(from: &dyn Store, to: &dyn Store) {
    seed(from);
    let tables = without_meta(&read(from, |r| r.snapshot()).expect("snapshot").tables);
    write(to, |tx| tx.import_tables(&tables)).expect("first import");
    let once = read(to, |r| r.snapshot()).expect("snapshot");
    let again = write(to, |tx| tx.import_tables(&tables));
    assert_eq!(again.expect_err("duplicate keys").code, ErrorCode::Usage);
    assert_eq!(read(to, |r| r.snapshot()).expect("snapshot"), once);

    let mut unknown = Tables::new();
    unknown.insert("users".to_owned(), Vec::new());
    let e = write(to, |tx| tx.import_tables(&unknown)).expect_err("unknown table");
    assert!(e.message.contains("users"), "{}", e.message);

    let mut bad = Tables::new();
    let mut row = tables["objects"][0].clone();
    row.insert("colour".to_owned(), serde_json::json!("blue"));
    row.insert("id".to_owned(), serde_json::json!(999));
    bad.insert("objects".to_owned(), vec![row]);
    let e = write(to, |tx| tx.import_tables(&bad)).expect_err("unknown column");
    assert!(e.message.contains("colour"), "{}", e.message);
    assert_eq!(read(to, |r| r.snapshot()).expect("snapshot"), once);
}

fn prune_removes_objects_and_their_rows(store: &dyn Store) {
    let (a, b, c) = seed(store);
    write(store, |tx| tx.prune_objects(&[a])).expect("prune a");
    read(store, |r| {
        assert!(r.object(a)?.is_none());
        assert!(r.registrations(a)?.is_empty());
        assert!(r.notes(a)?.is_empty());
        assert!(r.object_links(b)?.is_empty(), "links to a are gone");
        assert!(r.blockers(Some(a))?.is_empty());
        assert!(r.actions(Some(a))?.is_empty());
        assert!(r.object(b)?.is_some() && r.object(c)?.is_some());
        assert_eq!(r.blockers(Some(c))?.len(), 1, "c's own blocker stays");
        assert!(!r.actions(Some(b))?.is_empty());
        Ok(())
    })
    .expect("read after prune");
    let snap = read(store, |r| r.snapshot()).expect("snapshot");
    assert!(
        !snap.tables["meta"]
            .iter()
            .any(|m| m.get("key").and_then(|k| k.as_str()) == Some(crate::dbio::PRUNE_IN_PROGRESS)),
        "the prune key never outlives the prune"
    );
    // Pruning an ID that does not exist removes no row of any table. (That
    // nothing but a prune can remove an action-log entry is tested on
    // SQLite in `tests/db_sqlite.rs`; the port offers no other delete.)
    let before = without_meta(&read(store, |r| r.snapshot()).expect("snapshot").tables);
    write(store, |tx| tx.prune_objects(&[ObjectId(999)])).expect("prune of a missing ID");
    let after = without_meta(&read(store, |r| r.snapshot()).expect("snapshot").tables);
    assert_eq!(after, before, "a prune of a missing ID deletes nothing");
}

/// The highest ID of every user-visible kind, from the typed reads.
fn highest(store: &dyn Store) -> (i64, i64, i64, i64, i64) {
    read(store, |r| {
        let objects = r.objects(None)?;
        let mut regs = 0;
        for o in &objects {
            for g in r.registrations(o.id)? {
                regs = regs.max(g.id.0);
            }
        }
        Ok((
            objects.iter().map(|o| o.id.0).max().unwrap_or(0),
            r.blockers(None)?.iter().map(|b| b.id.0).max().unwrap_or(0),
            r.sessions()?.iter().map(|s| s.id.0).max().unwrap_or(0),
            regs,
            r.actions(None)?
                .iter()
                .filter_map(|a| a.id.map(|i| i.0))
                .max()
                .unwrap_or(0),
        ))
    })
    .expect("highest IDs")
}

/// A new object with a blocker, a registration, and a new session, so every
/// user-visible kind gets a fresh ID.
fn add_one(store: &dyn Store, name: &str) -> (ObjectId, BlockerId) {
    let w = World::new();
    let svc = w.services(store);
    let who = caller(Source::Agent, Some(&format!("session-{name}")));
    let id = svc.register(&who, &file(name)).expect("register").object.id;
    let blk = svc
        .blocker_add(
            &who,
            id,
            &BlockerSpec::Agent {
                text: "wait".to_owned(),
                reference: None,
            },
            std::path::Path::new("/w"),
        )
        .expect("blocker")
        .id;
    (id, blk)
}

fn ids_freed_by_a_prune_are_never_assigned_again(store: &dyn Store) {
    seed(store);
    // The newest object holds the highest object, blocker, registration,
    // session, and action IDs; pruning it frees all of them.
    let (top, top_blk) = add_one(store, "top");
    let before = highest(store);
    write(store, |tx| tx.prune_objects(&[top])).expect("prune top");
    let (next, next_blk) = add_one(store, "next");
    assert!(
        next.0 > top.0,
        "object {next} reuses a pruned ID (<= {top})"
    );
    assert!(
        next_blk.0 > top_blk.0,
        "blocker {next_blk} reuses {top_blk}"
    );
    let after = highest(store);
    assert!(after.2 > before.2, "sessions: {after:?} vs {before:?}");
    assert!(after.3 > before.3, "registrations: {after:?} vs {before:?}");
    assert!(after.4 > before.4, "actions: {after:?} vs {before:?}");
    // A second prune keeps the floor rising.
    write(store, |tx| tx.prune_objects(&[next])).expect("prune next");
    let (third, third_blk) = add_one(store, "third");
    assert!(third.0 > next.0 && third_blk.0 > next_blk.0);
    // The floors are in the export, under `id_floor.<table>`.
    let meta = &read(store, |r| r.snapshot()).expect("snapshot").tables["meta"];
    let floor = meta
        .iter()
        .find(|m| m.get("key").and_then(|k| k.as_str()) == Some("id_floor.objects"))
        .and_then(|m| m.get("value").and_then(|v| v.as_str()).map(str::to_owned));
    assert_eq!(floor, Some(next.0.to_string()));
}

fn prune_rolls_back_with_its_write(store: &dyn Store) {
    let (a, _, _) = seed(store);
    let before = read(store, |r| r.snapshot()).expect("snapshot");
    let failed = write(store, |tx| {
        tx.prune_objects(&[a])?;
        Err::<(), _>(crate::BrotError::new(ErrorCode::Io, "injected"))
    });
    assert!(failed.is_err());
    assert_eq!(read(store, |r| r.snapshot()).expect("snapshot"), before);
}
