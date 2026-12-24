//! Contract cases for Migration 16 / ADR-0001 §2.4 invariants, executed against
//! both `InMemoryStore` and `SqliteStore`:
//! - Three-plane persistence, M6 three-valued-logic CHECK, and retired persisted `Ready`.
//! - Partial live-locator uniqueness (`objects_live_locator`), live-first
//!   `object_by_locator`, and `id DESC` `objects_by_locator_all`.
//! - `objects.lifetime` guard (`ledger_state != 'restoring'`).
//! - `backup_refs.restore_started_at` round-trip and `id_floor.backup_refs` retirement.
//! - Open-ended `HarnessSlug` across sessions, actions, hook events, and aggregate
//!   stats, plus `sessions.instance_id` round-trip.

use crate::error::ErrorCode;
use crate::model::{
    Action, ActionRow, BackupRefId, HarnessSlug, HookEventRow, HookOutcome, Intent, LedgerState,
    NewBackupRef, NewObject, ObjectPlanes, ObservedConfidence, ObservedState, Source, StartSource,
    Status, StatusUpdate,
};
use crate::store::{Store, read, write};

const T0: &str = "2026-12-19T00:00:00.000Z";
const T1: &str = "2026-12-19T01:00:00.000Z";
const T2: &str = "2026-12-19T02:00:00.000Z";

pub(super) fn run<S: Store>(make: &impl Fn() -> S) {
    three_plane_persistence_m6_and_retired_ready(&make());
    partial_live_locator_uniqueness_and_live_first_lookup(&make());
    live_objects_filters_to_live_locators_and_types(&make());
    lifetime_guard_skips_increment_when_leaving_restoring(&make());
    backup_ref_restore_started_and_id_floor_retirement(&make(), &make());
    harness_slug_and_session_instance_id_round_trip(&make());
    active_sessions_by_instance_and_verified_start_hook(&make());
    reassign_post_hold_rows_aligns_new_object_lifetime(&make());
}

fn new_file(lk: &str, status: Status, planes: ObjectPlanes) -> NewObject {
    NewObject {
        type_key: "file".to_owned(),
        subtype: None,
        locator_key: lk.to_owned(),
        locator_json: format!("{{\"path\":\"{lk}\"}}"),
        status,
        needs_validation: false,
        status_reason: "seeded".to_owned(),
        now: T0.to_owned(),
        planes,
    }
}

fn status_upd(status: Status, planes: ObjectPlanes, now: &str) -> StatusUpdate {
    StatusUpdate {
        status,
        reason: format!("set-{status}"),
        needs_validation: false,
        checked_at: now.to_owned(),
        now: now.to_owned(),
        planes,
    }
}

fn three_plane_persistence_m6_and_retired_ready(store: &dyn Store) {
    let planes = ObjectPlanes {
        intent: Intent::Pinned,
        observed_state: ObservedState::Exists,
        observed_confidence: Some(ObservedConfidence::Verified),
        observed_fingerprint: Some("sha256:abc123".to_owned()),
        observed_reason: Some("verified present".to_owned()),
        observed_at: Some(T0.to_owned()),
        ledger_state: LedgerState::None,
    };
    let id = write(store, |tx| {
        tx.insert_object(&new_file("file:/w/planes", Status::Keep, planes.clone()))
    })
    .expect("insert valid planes");

    let row = read(store, |r| r.object(id))
        .expect("read")
        .expect("exists");
    assert_eq!(row.status, Status::Keep);
    assert_eq!(row.planes, planes);

    // Persisted Status::Ready is rejected on insert_object and set_status.
    assert!(
        write(store, |tx| {
            tx.insert_object(&new_file(
                "file:/w/ready-ins",
                Status::Ready,
                ObjectPlanes::ephemeral_unknown(),
            ))
        })
        .is_err(),
        "insert_object must reject persisted Status::Ready"
    );
    assert!(
        write(store, |tx| {
            tx.set_status(
                id,
                &status_upd(Status::Ready, ObjectPlanes::ephemeral_unknown(), T1),
            )
        })
        .is_err(),
        "set_status must reject persisted Status::Ready"
    );

    // M6 CHECK: unknown with non-null confidence, or exists/absent with null confidence.
    let bad_planes = [
        ObjectPlanes {
            intent: Intent::Ephemeral,
            observed_state: ObservedState::Unknown,
            observed_confidence: Some(ObservedConfidence::Verified),
            observed_fingerprint: None,
            observed_reason: None,
            observed_at: None,
            ledger_state: LedgerState::None,
        },
        ObjectPlanes {
            intent: Intent::Ephemeral,
            observed_state: ObservedState::Exists,
            observed_confidence: None,
            observed_fingerprint: None,
            observed_reason: None,
            observed_at: None,
            ledger_state: LedgerState::None,
        },
        ObjectPlanes {
            intent: Intent::Ephemeral,
            observed_state: ObservedState::Absent,
            observed_confidence: None,
            observed_fingerprint: None,
            observed_reason: None,
            observed_at: None,
            ledger_state: LedgerState::None,
        },
    ];
    for (idx, bad) in bad_planes.into_iter().enumerate() {
        assert!(
            write(store, |tx| {
                tx.insert_object(&new_file(
                    &format!("file:/w/bad-m6-{idx}"),
                    Status::Active,
                    bad.clone(),
                ))
            })
            .is_err(),
            "insert_object must reject M6 violation #{idx}"
        );
        assert!(
            write(store, |tx| {
                tx.set_status(id, &status_upd(Status::Active, bad.clone(), T1))
            })
            .is_err(),
            "set_status must reject M6 violation #{idx}"
        );
    }
}

fn partial_live_locator_uniqueness_and_live_first_lookup(store: &dyn Store) {
    let lk = "file:/w/multi-life";
    let o1 = write(store, |tx| {
        tx.insert_object(&new_file(
            lk,
            Status::Active,
            ObjectPlanes::ephemeral_unknown(),
        ))
    })
    .expect("o1");

    // Second live row at the same (type, locator_key) MUST fail.
    assert!(
        write(store, |tx| {
            tx.insert_object(&new_file(
                lk,
                Status::Active,
                ObjectPlanes::ephemeral_unknown(),
            ))
        })
        .is_err(),
        "duplicate live locator must be refused"
    );

    // Move o1 to Quarantined (non-live) -> fresh live o2 succeeds.
    write(store, |tx| {
        tx.set_status(
            o1,
            &status_upd(
                Status::Quarantined,
                ObjectPlanes::for_initial_status(Status::Quarantined, T1),
                T1,
            ),
        )
    })
    .expect("quarantine o1");
    let o2 = write(store, |tx| {
        tx.insert_object(&new_file(
            lk,
            Status::Active,
            ObjectPlanes::ephemeral_unknown(),
        ))
    })
    .expect("o2 live while o1 quarantined");

    // Transitioning historical o1 back to Active while o2 is live MUST fail.
    assert!(
        write(store, |tx| {
            tx.set_status(
                o1,
                &status_upd(Status::Active, ObjectPlanes::ephemeral_unknown(), T2),
            )
        })
        .is_err(),
        "transitioning historical row back to live must fail while another live row exists"
    );

    // Move o2 to Cleaned, insert live o3 -> 3 rows total sharing (type, locator_key).
    write(store, |tx| {
        tx.set_status(
            o2,
            &status_upd(
                Status::Cleaned,
                ObjectPlanes::for_initial_status(Status::Cleaned, T2),
                T2,
            ),
        )
    })
    .expect("clean o2");
    let o3 = write(store, |tx| {
        tx.insert_object(&new_file(
            lk,
            Status::Active,
            ObjectPlanes::ephemeral_unknown(),
        ))
    })
    .expect("o3 live");

    // Live-first `object_by_locator` returns o3 ONLY; `objects_by_locator_all` returns id DESC.
    let live = read(store, |r| r.object_by_locator("file", lk))
        .expect("read live")
        .expect("live row");
    assert_eq!(live.id, o3);
    let all = read(store, |r| r.objects_by_locator_all("file", lk)).expect("read all");
    assert_eq!(
        all.iter().map(|o| o.id).collect::<Vec<_>>(),
        vec![o3, o2, o1]
    );

    // Once o3 becomes Gone, live lookup returns None while history preserves all 3 rows.
    write(store, |tx| {
        tx.set_status(
            o3,
            &status_upd(
                Status::Gone,
                ObjectPlanes::for_initial_status(Status::Gone, T2),
                T2,
            ),
        )
    })
    .expect("gone o3");
    assert!(
        read(store, |r| r.object_by_locator("file", lk))
            .expect("read live")
            .is_none()
    );
    let all_after = read(store, |r| r.objects_by_locator_all("file", lk)).expect("read all");
    assert_eq!(
        all_after.iter().map(|o| o.id).collect::<Vec<_>>(),
        vec![o3, o2, o1]
    );
}

fn live_objects_filters_to_live_locators_and_types(store: &dyn Store) {
    let ids = write(store, |tx| {
        let active_file = tx.insert_object(&new_file(
            "file:/w/live-a",
            Status::Active,
            ObjectPlanes::ephemeral_unknown(),
        ))?;
        let keep_dir = tx.insert_object(&NewObject {
            type_key: "directory".to_owned(),
            subtype: None,
            locator_key: "directory:/w/live-dir".to_owned(),
            locator_json: "{\"path\":\"/w/live-dir\"}".to_owned(),
            status: Status::Keep,
            needs_validation: false,
            status_reason: "pinned".to_owned(),
            now: T0.to_owned(),
            planes: ObjectPlanes {
                intent: Intent::Pinned,
                ..ObjectPlanes::ephemeral_unknown()
            },
        })?;
        let live_wt = tx.insert_object(&NewObject {
            type_key: "worktree".to_owned(),
            subtype: None,
            locator_key: "worktree:/w/wt?repo=/repo/.git".to_owned(),
            locator_json: "{\"path\":\"/w/wt\",\"repo\":\"/repo/.git\"}".to_owned(),
            status: Status::Blocked,
            needs_validation: false,
            status_reason: "blocked".to_owned(),
            now: T0.to_owned(),
            planes: ObjectPlanes::ephemeral_unknown(),
        })?;
        let live_pr = tx.insert_object(&NewObject {
            type_key: "pr".to_owned(),
            subtype: None,
            locator_key: "pr:https://github.com/o/r/pull/1".to_owned(),
            locator_json: "{\"url\":\"https://github.com/o/r/pull/1\"}".to_owned(),
            status: Status::Cleaning,
            needs_validation: false,
            status_reason: "claiming".to_owned(),
            now: T0.to_owned(),
            planes: ObjectPlanes {
                ledger_state: LedgerState::Claiming,
                ..ObjectPlanes::ephemeral_unknown()
            },
        })?;
        let cleaned_file = tx.insert_object(&new_file(
            "file:/w/cleaned-a",
            Status::Cleaned,
            ObjectPlanes::for_initial_status(Status::Cleaned, T0),
        ))?;
        let gone_wt = tx.insert_object(&NewObject {
            type_key: "worktree".to_owned(),
            subtype: None,
            locator_key: "worktree:/w/gone-wt?repo=/repo/.git".to_owned(),
            locator_json: "{\"path\":\"/w/gone-wt\",\"repo\":\"/repo/.git\"}".to_owned(),
            status: Status::Gone,
            needs_validation: false,
            status_reason: "gone".to_owned(),
            now: T0.to_owned(),
            planes: ObjectPlanes::for_initial_status(Status::Gone, T0),
        })?;
        let quar_file = tx.insert_object(&new_file(
            "file:/w/quar-a",
            Status::Quarantined,
            ObjectPlanes::for_initial_status(Status::Quarantined, T0),
        ))?;
        Ok((
            active_file,
            keep_dir,
            live_wt,
            live_pr,
            cleaned_file,
            gone_wt,
            quar_file,
        ))
    })
    .expect("seed live_objects");

    let all_live = read(store, |r| r.live_objects(&[])).expect("all live");
    assert_eq!(
        all_live.iter().map(|o| o.id).collect::<Vec<_>>(),
        vec![ids.0, ids.1, ids.2, ids.3],
        "empty types returns every live-locator object in id ASC order"
    );

    let path_live = read(store, |r| {
        r.live_objects(&["file", "directory", "worktree"])
    })
    .expect("path live");
    assert_eq!(
        path_live.iter().map(|o| o.id).collect::<Vec<_>>(),
        vec![ids.0, ids.1, ids.2]
    );

    let wt_live = read(store, |r| r.live_objects(&["worktree"])).expect("wt live");
    assert_eq!(
        wt_live.iter().map(|o| o.id).collect::<Vec<_>>(),
        vec![ids.2]
    );

    let pr_live = read(store, |r| r.live_objects(&["pr"])).expect("pr live");
    assert_eq!(
        pr_live.iter().map(|o| o.id).collect::<Vec<_>>(),
        vec![ids.3]
    );

    let none_live = read(store, |r| r.live_objects(&["branch"])).expect("branch live");
    assert!(none_live.is_empty());
}

fn lifetime_guard_skips_increment_when_leaving_restoring(store: &dyn Store) {
    let restoring_planes = ObjectPlanes {
        intent: Intent::Ephemeral,
        observed_state: ObservedState::Unknown,
        observed_confidence: None,
        observed_fingerprint: None,
        observed_reason: None,
        observed_at: None,
        ledger_state: LedgerState::Restoring,
    };

    // Case 1: Quarantine -> Restoring -> Quarantined rollback must NOT increment lifetime.
    let q_obj = write(store, |tx| {
        let id = tx.insert_object(&new_file(
            "file:/w/lt-quar",
            Status::Active,
            ObjectPlanes::ephemeral_unknown(),
        ))?;
        tx.set_status(
            id,
            &status_upd(
                Status::Quarantined,
                ObjectPlanes::for_initial_status(Status::Quarantined, T0),
                T0,
            ),
        )?;
        Ok(id)
    })
    .expect("seed quar");
    assert_eq!(
        read(store, |r| r.object(q_obj))
            .expect("read")
            .expect("row")
            .lifetime,
        1
    );
    write(store, |tx| {
        tx.set_status(
            q_obj,
            &status_upd(Status::Cleaning, restoring_planes.clone(), T1),
        )?;
        tx.set_status(
            q_obj,
            &status_upd(
                Status::Quarantined,
                ObjectPlanes::for_initial_status(Status::Quarantined, T2),
                T2,
            ),
        )
    })
    .expect("rollback restoring->quarantined");
    assert_eq!(
        read(store, |r| r.object(q_obj))
            .expect("read")
            .expect("row")
            .lifetime,
        1,
        "rolling back out of Restoring into Quarantined must not increment lifetime"
    );

    // Case 2: Disposed -> Restoring -> Disposed rollback must NOT increment lifetime.
    let d_obj = write(store, |tx| {
        let id = tx.insert_object(&new_file(
            "file:/w/lt-disp",
            Status::Active,
            ObjectPlanes::ephemeral_unknown(),
        ))?;
        tx.set_status(
            id,
            &status_upd(
                Status::Cleaned,
                ObjectPlanes::for_initial_status(Status::Cleaned, T0),
                T0,
            ),
        )?;
        Ok(id)
    })
    .expect("seed disp");
    assert_eq!(
        read(store, |r| r.object(d_obj))
            .expect("read")
            .expect("row")
            .lifetime,
        1
    );
    write(store, |tx| {
        tx.set_status(
            d_obj,
            &status_upd(Status::Cleaning, restoring_planes.clone(), T1),
        )?;
        tx.set_status(
            d_obj,
            &status_upd(
                Status::Cleaned,
                ObjectPlanes::for_initial_status(Status::Cleaned, T2),
                T2,
            ),
        )
    })
    .expect("rollback restoring->cleaned");
    assert_eq!(
        read(store, |r| r.object(d_obj))
            .expect("read")
            .expect("row")
            .lifetime,
        1,
        "rolling back out of Restoring into Cleaned must not increment lifetime"
    );

    // Case 3: Normal Claiming -> Cleaned DOES increment lifetime (0 -> 1).
    let c_obj = write(store, |tx| {
        let id = tx.insert_object(&new_file(
            "file:/w/lt-claim",
            Status::Active,
            ObjectPlanes::ephemeral_unknown(),
        ))?;
        tx.set_status(
            id,
            &status_upd(
                Status::Cleaning,
                ObjectPlanes::for_initial_status(Status::Cleaning, T0),
                T0,
            ),
        )?;
        tx.set_status(
            id,
            &status_upd(
                Status::Cleaned,
                ObjectPlanes::for_initial_status(Status::Cleaned, T1),
                T1,
            ),
        )?;
        Ok(id)
    })
    .expect("claiming->cleaned");
    assert_eq!(
        read(store, |r| r.object(c_obj))
            .expect("read")
            .expect("row")
            .lifetime,
        1,
        "Claiming -> Cleaned must increment lifetime"
    );
}

fn backup_ref_restore_started_and_id_floor_retirement(store: &dyn Store, target: &dyn Store) {
    let (o1, o2, b1, b2) = write(store, |tx| {
        let o1 = tx.insert_object(&new_file(
            "branch:/r/.git#refs/heads/b1",
            Status::Cleaned,
            ObjectPlanes::for_initial_status(Status::Cleaned, T0),
        ))?;
        let o2 = tx.insert_object(&new_file(
            "branch:/r/.git#refs/heads/b2",
            Status::Cleaned,
            ObjectPlanes::for_initial_status(Status::Cleaned, T0),
        ))?;
        let b1 = tx.insert_backup_ref(&NewBackupRef {
            object_id: o1,
            quarantine_item_id: None,
            repo_common_dir: "/r/.git".to_owned(),
            ref_name: "refs/brot/backup/1/1".to_owned(),
            sha: "1111111111111111111111111111111111111111".to_owned(),
            now: T0.to_owned(),
        })?;
        let b2 = tx.insert_backup_ref(&NewBackupRef {
            object_id: o2,
            quarantine_item_id: None,
            repo_common_dir: "/r/.git".to_owned(),
            ref_name: "refs/brot/backup/2/1".to_owned(),
            sha: "2222222222222222222222222222222222222222".to_owned(),
            now: T0.to_owned(),
        })?;
        tx.set_backup_ref_restore_started(b1, Some(T1))?;
        Ok((o1, o2, b1, b2))
    })
    .expect("seed backup refs");

    let rows = read(store, |r| r.backup_refs_for_object(o1, &[])).expect("read b1");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, b1);
    assert_eq!(rows[0].restore_started_at.as_deref(), Some(T1));

    // Clearing restore_started_at back to None round-trips cleanly.
    write(store, |tx| tx.set_backup_ref_restore_started(b1, None)).expect("clear");
    let rows = read(store, |r| r.backup_refs_for_object(o1, &[])).expect("read cleared");
    assert_eq!(rows[0].restore_started_at, None);

    // Unknown BackupRefId returns a storage error (`Io`) on both stores.
    let err = write(store, |tx| {
        tx.set_backup_ref_restore_started(BackupRefId(9999), Some(T1))
    })
    .expect_err("missing backup_ref");
    assert_eq!(err.code, ErrorCode::Io);

    // Re-set restore_started_at on b1, prune o2 (holding highest BackupRefId b2),
    // and verify id_floor.backup_refs prevents ABA reuse on both live store and
    // exported/imported target store.
    write(store, |tx| {
        tx.set_backup_ref_restore_started(b1, Some(T2))?;
        tx.prune_objects(&[o2])
    })
    .expect("prune o2");
    assert_eq!(
        read(store, |r| r.meta_get("id_floor.backup_refs")).expect("floor"),
        Some(b2.0.to_string())
    );
    let b3 = write(store, |tx| {
        tx.insert_backup_ref(&NewBackupRef {
            object_id: o1,
            quarantine_item_id: None,
            repo_common_dir: "/r/.git".to_owned(),
            ref_name: "refs/brot/backup/1/2".to_owned(),
            sha: "3333333333333333333333333333333333333333".to_owned(),
            now: T2.to_owned(),
        })
    })
    .expect("b3");
    assert!(b3.0 > b2.0, "pruned BackupRefId {b2} must stay retired");

    // Round-trip snapshot (including id_floor.*) into target store.
    let snap = read(store, |r| r.snapshot()).expect("snapshot");
    let mut tables = snap.tables;
    if let Some(meta) = tables.get_mut("meta") {
        meta.retain(|r| crate::dbio::id_floor(r).is_some());
    }
    write(target, |tx| tx.import_tables(&tables)).expect("import");
    let imported_rows = read(target, |r| r.backup_refs_for_object(o1, &[])).expect("read imported");
    let imported_b1 = imported_rows.iter().find(|r| r.id == b1).expect("b1");
    assert_eq!(imported_b1.restore_started_at.as_deref(), Some(T2));
    assert_eq!(
        read(target, |r| r.meta_get("id_floor.backup_refs")).expect("target floor"),
        Some(b2.0.to_string())
    );
}

fn harness_slug_and_session_instance_id_round_trip(store: &dyn Store) {
    assert!(HarnessSlug::try_new("").is_err());
    assert!(HarnessSlug::try_new("   ").is_err());
    let custom = HarnessSlug::try_new("acme-future-harness").expect("valid slug");

    let (sid, oid) = write(store, |tx| {
        let sid = tx.insert_session(&custom, "fut-s1", StartSource::Startup, T0)?;
        tx.set_session_instance_id(sid, Some("pane-99"))?;
        let oid = tx.insert_object(&new_file(
            "file:/w/fut",
            Status::Active,
            ObjectPlanes::ephemeral_unknown(),
        ))?;
        tx.insert_registration(
            oid,
            Some(sid),
            Source::Agent,
            "argv:brot object register /w/fut",
            T0,
        )?;
        let machine_id = tx.machine_id()?;
        tx.append_action(&ActionRow {
            id: None,
            ts: T0.to_owned(),
            action: Action::Register,
            object_id: Some(oid),
            session_id: Some(sid),
            harness: Some(custom.clone()),
            trust: Source::Hook,
            hostname: "h".to_owned(),
            machine_id,
            os_user: "u".to_owned(),
            brot_version: "0.12.0".to_owned(),
            detail: "{}".to_owned(),
        })?;
        tx.insert_hook_event(&HookEventRow {
            id: None,
            session_id: Some(sid),
            harness: custom.clone(),
            event: "PostToolUse".to_owned(),
            outcome: HookOutcome::Ok,
            plugin_version: Some("1.0.0".to_owned()),
            received_at: T0.to_owned(),
            delivery_key: None,
        })?;
        Ok((sid, oid))
    })
    .expect("seed custom harness");

    let session = read(store, |r| r.session(sid))
        .expect("read")
        .expect("session");
    assert_eq!(session.harness, custom);
    assert_eq!(session.instance_id.as_deref(), Some("pane-99"));

    // Clearing instance_id to None also round-trips cleanly.
    write(store, |tx| tx.set_session_instance_id(sid, None)).expect("clear instance_id");
    assert_eq!(
        read(store, |r| r.session(sid))
            .expect("read")
            .expect("session")
            .instance_id,
        None
    );

    // Actions, hook_event_stats, and registration_stats all preserve the exact unknown slug.
    let actions = read(store, |r| r.actions(Some(oid))).expect("actions");
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].harness.as_ref(), Some(&custom));

    let stats = read(store, |r| r.hook_event_stats("2026-12-18T00:00:00.000Z")).expect("hstats");
    let custom_stat = stats
        .iter()
        .find(|s| s.harness == custom)
        .expect("custom harness preserved in hook_event_stats");
    assert_eq!(custom_stat.events, 1);

    let rstats = read(store, |r| r.registration_stats("2026-12-18T00:00:00.000Z")).expect("rstats");
    let resolved = rstats
        .resolved
        .iter()
        .find(|(h, _)| h == &custom)
        .expect("custom harness preserved in registration_stats");
    assert_eq!(resolved.1, 1);
}

fn active_sessions_by_instance_and_verified_start_hook(store: &dyn Store) {
    use crate::model::{Harness, SessionEnd};
    use crate::store::InstanceCwdFilter;

    let oc = Harness::OpenCode.slug();
    let pi = Harness::Pi.slug();
    let (s_a1, s_a2, s_a_missing, s_a_ended, s_other_inst, s_other_harness) = write(store, |tx| {
        let s_a1 = tx.insert_session(&oc, "oc-a1", StartSource::Startup, T0)?;
        tx.set_session_start(s_a1, StartSource::Startup, Some("/work/repo-a"))?;
        tx.set_session_instance_id(s_a1, Some("inst-1"))?;

        let s_a2 = tx.insert_session(&oc, "oc-a2", StartSource::Startup, T0)?;
        tx.set_session_start(s_a2, StartSource::Startup, Some("/work/repo-b"))?;
        tx.set_session_instance_id(s_a2, Some("inst-1"))?;

        let s_a_missing = tx.insert_session(&oc, "oc-a3", StartSource::Startup, T0)?;
        tx.set_session_instance_id(s_a_missing, Some("inst-1"))?;

        let s_a_ended = tx.insert_session(&oc, "oc-a-ended", StartSource::Startup, T0)?;
        tx.set_session_start(s_a_ended, StartSource::Startup, Some("/work/repo-a"))?;
        tx.set_session_instance_id(s_a_ended, Some("inst-1"))?;
        tx.set_session_end(
            s_a_ended,
            Some(&SessionEnd {
                reason: "clear".to_owned(),
                at: T1.to_owned(),
            }),
        )?;

        let s_other_inst = tx.insert_session(&oc, "oc-b1", StartSource::Startup, T0)?;
        tx.set_session_start(s_other_inst, StartSource::Startup, Some("/work/repo-a"))?;
        tx.set_session_instance_id(s_other_inst, Some("inst-2"))?;

        let s_other_harness = tx.insert_session(&pi, "pi-1", StartSource::Startup, T0)?;
        tx.set_session_start(s_other_harness, StartSource::Startup, Some("/work/repo-a"))?;
        tx.set_session_instance_id(s_other_harness, Some("inst-1"))?;

        Ok((
            s_a1,
            s_a2,
            s_a_missing,
            s_a_ended,
            s_other_inst,
            s_other_harness,
        ))
    })
    .expect("seed instance sessions");

    let exact_a: Vec<_> = read(store, |r| {
        r.active_sessions_by_instance(&oc, "inst-1", InstanceCwdFilter::Exact("/work/repo-a"))
    })
    .expect("exact")
    .into_iter()
    .map(|s| s.id)
    .collect();
    assert_eq!(exact_a, vec![s_a1]);

    let missing_cwd: Vec<_> = read(store, |r| {
        r.active_sessions_by_instance(&oc, "inst-1", InstanceCwdFilter::Missing)
    })
    .expect("missing")
    .into_iter()
    .map(|s| s.id)
    .collect();
    assert_eq!(missing_cwd, vec![s_a_missing]);

    let any_inst1: Vec<_> = read(store, |r| {
        r.active_sessions_by_instance(&oc, "inst-1", InstanceCwdFilter::Any)
    })
    .expect("any")
    .into_iter()
    .map(|s| s.id)
    .collect();
    assert_eq!(any_inst1, vec![s_a1, s_a2, s_a_missing]);
    assert!(!any_inst1.contains(&s_a_ended));
    assert!(!any_inst1.contains(&s_other_inst));
    assert!(!any_inst1.contains(&s_other_harness));

    // Verified start hook lookup: non-start and non-ok events never verify.
    assert!(!read(store, |r| r.has_verified_start_hook(s_a1)).expect("read"));
    write(store, |tx| {
        tx.insert_hook_event(&HookEventRow {
            id: None,
            session_id: Some(s_a1),
            harness: oc.clone(),
            event: "tool-after".to_owned(),
            outcome: HookOutcome::Ok,
            plugin_version: None,
            received_at: T0.to_owned(),
            delivery_key: None,
        })?;
        tx.insert_hook_event(&HookEventRow {
            id: None,
            session_id: Some(s_a1),
            harness: oc.clone(),
            event: "session-created".to_owned(),
            outcome: HookOutcome::Error,
            plugin_version: None,
            received_at: T0.to_owned(),
            delivery_key: None,
        })?;
        Ok(())
    })
    .expect("non-verifying hook events");
    assert!(!read(store, |r| r.has_verified_start_hook(s_a1)).expect("read"));

    for (idx, event_name) in crate::store::VERIFIED_START_HOOK_EVENTS.iter().enumerate() {
        let sid = write(store, |tx| {
            let s = tx.insert_session(&oc, &format!("oc-start-{idx}"), StartSource::Startup, T0)?;
            tx.insert_hook_event(&HookEventRow {
                id: None,
                session_id: Some(s),
                harness: oc.clone(),
                event: (*event_name).to_owned(),
                outcome: HookOutcome::Ok,
                plugin_version: None,
                received_at: T1.to_owned(),
                delivery_key: None,
            })?;
            Ok(s)
        })
        .expect("verified start hook event");
        assert!(
            read(store, |r| r.has_verified_start_hook(sid)).expect("read"),
            "expected {event_name} to verify start hook"
        );
    }
    assert!(!read(store, |r| r.has_verified_start_hook(s_a2)).expect("other session unaffected"));
}

/// R1-ADVERSARIAL: `reassign_post_hold_rows` must align `objects.lifetime` on
/// `new_object` with `spec.new_lifetime` so moved registrations stay in the
/// same generation as `new_object` in both `InMemoryStore` and `SqliteStore`.
fn reassign_post_hold_rows_aligns_new_object_lifetime(store: &dyn Store) {
    let (old_id, new_id, reg_id) = write(store, |tx| {
        let old_id = tx.insert_object(&new_file(
            "file:/post-hold-lifetime.txt",
            Status::Quarantined,
            ObjectPlanes {
                ledger_state: LedgerState::Quarantined,
                observed_state: ObservedState::Absent,
                observed_confidence: Some(ObservedConfidence::Verified),
                observed_at: Some(T0.to_owned()),
                ..ObjectPlanes::ephemeral_unknown()
            },
        ))?;
        let reg_id = tx.insert_registration(old_id, None, Source::Hook, "hook:write", T1)?;
        let new_id = tx.insert_object(&new_file(
            "file:/post-hold-lifetime.txt",
            Status::Active,
            ObjectPlanes::ephemeral_unknown(),
        ))?;
        tx.reassign_post_hold_rows(&crate::store::PostHoldSplit {
            old_object: old_id,
            new_object: new_id,
            registrations: vec![reg_id],
            new_lifetime: 3,
            note_indices: Vec::new(),
            blockers: Vec::new(),
            inbound_blockers: Vec::new(),
            inbound_link_srcs: Vec::new(),
        })?;
        Ok((old_id, new_id, reg_id))
    })
    .expect("reassign_post_hold_rows");

    let new_obj = read(store, |r| r.object(new_id))
        .expect("read new_obj")
        .expect("new_obj exists");
    assert_eq!(
        new_obj.lifetime, 3,
        "new_object.lifetime must match reassigned registration lifetime"
    );
    let moved_regs = read(store, |r| r.registrations(new_id)).expect("read moved regs");
    assert_eq!(moved_regs.len(), 1);
    assert_eq!(moved_regs[0].id, reg_id);
    assert_eq!(moved_regs[0].lifetime, new_obj.lifetime);
    assert!(
        read(store, |r| r.registrations(old_id))
            .expect("read old regs")
            .is_empty()
    );
}
