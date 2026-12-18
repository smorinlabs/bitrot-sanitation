//! Contract cases for migration 4's primitives (P05-T05, P05-TS24): the
//! `clean_claims` rows, the new `quarantine_items` columns and the
//! one-live rule, their export round trip, and fixed claim sequences
//! through the claim, finish and release transactions.

use super::{World, caller, file};
use crate::clean::End;
use crate::config::DeleteMode;
use crate::error::ErrorCode;
use crate::model::{
    Action, ActionRow, BackupRefId, BackupRefState, ClaimRow, NewBackupRef, NewQuarantineItem,
    ObjectId, QuarantineItemId, QuarantineMarker, QuarantineState, SessionId, Source, StartSource,
    Status,
};
use crate::service::ClaimOp;
use crate::store::{Store, read, write};

pub(super) fn run<S: Store>(make: &impl Fn() -> S) {
    claim_rows_round_trip(&make());
    claim_rows_enforce_their_constraints(&make());
    quarantine_rows_round_trip(&make());
    a_second_live_row_is_refused(&make());
    only_a_verified_row_becomes_held(&make());
    overrides_are_seen(&make());
    claims_and_rows_export_and_import(&make(), &make());
    prune_removes_claims_and_rows(&make());
    backup_refs_round_trip_and_constraints(&make());
    backup_refs_export_import_and_prune(&make(), &make());
    fixed_claim_sequences(&make);
}

const T: &str = "2026-11-14T09:00:00.000Z";

/// Register `n` files `/w/o<k>`; their IDs.
fn objects(store: &dyn Store, n: usize) -> Vec<ObjectId> {
    let w = World::new();
    let svc = w.services(store);
    let who = caller(Source::Human, None);
    (0..n)
        .map(|k| {
            svc.register(&who, &file(&format!("o{k}")))
                .expect("register")
                .object
                .id
        })
        .collect()
}

fn claim(object: ObjectId, leader: ObjectId) -> ClaimRow {
    ClaimRow {
        object_id: object,
        leader_id: leader,
        prior_status: Status::Active,
        prior_reason: "registered".to_owned(),
        session_id: None,
        mode: Some(DeleteMode::Quarantine),
        backup_ref: Some("refs/brot/backup/1/1".to_owned()),
        effect_started_at: None,
        created_at: T.to_owned(),
    }
}

fn item(object: ObjectId, token: &str) -> NewQuarantineItem {
    NewQuarantineItem {
        object_id: object,
        original_path: format!("/w/{object}"),
        quarantine_path: format!("/q/m/{}/<n>/item/x", object.0),
        attempt_token: token.to_owned(),
        now: T.to_owned(),
    }
}

fn claim_rows_round_trip(store: &dyn Store) {
    let ids = objects(store, 3);
    let (a, b, c) = (ids[0], ids[1], ids[2]);
    let session = write(store, |tx| {
        tx.insert_session(crate::model::Harness::Codex, "t-1", StartSource::Unknown, T)
    })
    .expect("session");
    write(store, |tx| {
        tx.insert_claim(&claim(a, a))?;
        let mut m = claim(b, a);
        m.session_id = Some(session);
        m.mode = None;
        m.backup_ref = None;
        m.prior_status = Status::Gone;
        tx.insert_claim(&m)?;
        tx.insert_claim(&claim(c, c))
    })
    .expect("insert claims");
    let got = read(store, |r| r.claim(b)).expect("read").expect("b's row");
    assert_eq!(got.leader_id, a);
    assert_eq!(got.session_id, Some(session));
    assert_eq!(got.prior_status, Status::Gone);
    assert_eq!(got.mode, None);
    assert_eq!(
        read(store, |r| r.claim(a)).expect("read"),
        Some(claim(a, a))
    );
    let group: Vec<ObjectId> = read(store, |r| r.claims(Some(a)))
        .expect("group")
        .iter()
        .map(|c| c.object_id)
        .collect();
    assert_eq!(group, [a, b]);
    assert_eq!(read(store, |r| r.claims(None)).expect("all").len(), 3);
    write(store, |tx| {
        tx.set_effect_started(a, "2026-11-14T09:00:01.000Z")
    })
    .expect("marker");
    assert_eq!(
        read(store, |r| r.claim(a))
            .expect("read")
            .and_then(|c| c.effect_started_at)
            .as_deref(),
        Some("2026-11-14T09:00:01.000Z")
    );
    assert!(write(store, |tx| tx.set_effect_started(ObjectId(999), T)).is_err());
    assert_eq!(write(store, |tx| tx.delete_claims(a)).expect("delete"), 2);
    assert_eq!(write(store, |tx| tx.delete_claims(a)).expect("again"), 0);
    let left: Vec<ObjectId> = read(store, |r| r.claims(None))
        .expect("all")
        .iter()
        .map(|c| c.object_id)
        .collect();
    assert_eq!(left, [c]);
}

fn claim_rows_enforce_their_constraints(store: &dyn Store) {
    let ids = objects(store, 2);
    let (a, b) = (ids[0], ids[1]);
    write(store, |tx| tx.insert_claim(&claim(a, a))).expect("first claim");
    let again = write(store, |tx| tx.insert_claim(&claim(a, a))).expect_err("second row");
    assert_eq!(again.code, ErrorCode::CleanClaimRefused, "{again:?}");
    for prior in [
        Status::Blocked,
        Status::Cleaning,
        Status::Keep,
        Status::Cleaned,
    ] {
        let mut bad = claim(b, b);
        bad.prior_status = prior;
        assert!(
            write(store, |tx| tx.insert_claim(&bad)).is_err(),
            "prior status {prior} must be refused"
        );
    }
    for bad in [
        claim(ObjectId(999), b),
        claim(b, ObjectId(999)),
        ClaimRow {
            session_id: Some(SessionId(999)),
            ..claim(b, b)
        },
    ] {
        assert!(
            write(store, |tx| tx.insert_claim(&bad)).is_err(),
            "{bad:?} names a missing row"
        );
    }
    assert!(read(store, |r| r.claim(b)).expect("read").is_none());
}

fn quarantine_rows_round_trip(store: &dyn Store) {
    let a = objects(store, 1)[0];
    let id = write(store, |tx| tx.insert_quarantine_item(&item(a, "tok-1"))).expect("insert");
    let row = read(store, |r| r.quarantine_item(id))
        .expect("read")
        .expect("row");
    assert_eq!(row.state, QuarantineState::Pending);
    assert_eq!(row.attempt_token.as_deref(), Some("tok-1"));
    assert_eq!(row.created_at, T);
    assert!(row.area_id.is_none() && row.capture_started_at.is_none());
    assert_eq!(
        read(store, |r| r.live_quarantine_item(a)).expect("live"),
        Some(row.clone())
    );
    write(store, |tx| {
        tx.set_quarantine_place(id, "area-1", "/q/m/1/1/item/x")?;
        for m in [
            QuarantineMarker::CaptureStarted,
            QuarantineMarker::Verified,
            QuarantineMarker::DestroyStarted,
            QuarantineMarker::RestoreStarted,
        ] {
            tx.set_quarantine_marker(id, m, Some(m.column()))?;
        }
        tx.set_quarantine_marker(id, QuarantineMarker::RestoreStarted, None)
    })
    .expect("place and markers");
    let row = read(store, |r| r.quarantine_item(id))
        .expect("read")
        .expect("row");
    assert_eq!(row.area_id.as_deref(), Some("area-1"));
    assert_eq!(row.quarantine_path, "/q/m/1/1/item/x");
    assert_eq!(
        row.capture_started_at.as_deref(),
        Some("capture_started_at")
    );
    assert_eq!(row.verified_at.as_deref(), Some("verified_at"));
    assert_eq!(
        row.destroy_started_at.as_deref(),
        Some("destroy_started_at")
    );
    assert_eq!(row.restore_started_at, None);
    write(store, |tx| {
        tx.set_quarantine_state(id, QuarantineState::Held, "t-held")
    })
    .expect("held");
    let row = read(store, |r| r.quarantine_item(id))
        .expect("read")
        .expect("row");
    assert_eq!(
        (row.state, row.moved_at.as_deref()),
        (QuarantineState::Held, Some("t-held"))
    );
    assert_eq!(
        read(store, |r| r.quarantine_items(&[QuarantineState::Held]))
            .expect("held rows")
            .len(),
        1
    );
    assert!(
        read(store, |r| r.quarantine_items(&[QuarantineState::Pending]))
            .expect("pending rows")
            .is_empty()
    );
    write(store, |tx| {
        tx.set_quarantine_state(id, QuarantineState::Purged, "t-end")
    })
    .expect("purged");
    let row = read(store, |r| r.quarantine_item(id))
        .expect("read")
        .expect("row");
    assert_eq!(
        (row.state, row.closed_at.as_deref()),
        (QuarantineState::Purged, Some("t-end"))
    );
    assert_eq!(
        read(store, |r| r.quarantine_items(&[])).expect("all").len(),
        1
    );
    assert!(
        read(store, |r| r.live_quarantine_item(a))
            .expect("live")
            .is_none()
    );
    assert!(
        read(store, |r| r.quarantine_item(QuarantineItemId(999)))
            .expect("read")
            .is_none()
    );
    assert!(
        write(store, |tx| tx.set_quarantine_place(
            QuarantineItemId(999),
            "a",
            "p"
        ))
        .is_err()
    );
}

/// P05-TS24: a second `pending`/`held` row for one object is refused.
fn a_second_live_row_is_refused(store: &dyn Store) {
    let a = objects(store, 1)[0];
    let first = write(store, |tx| tx.insert_quarantine_item(&item(a, "t1"))).expect("first");
    let err = write(store, |tx| tx.insert_quarantine_item(&item(a, "t2"))).expect_err("second");
    assert_eq!(err.code, ErrorCode::CleanClaimRefused, "{err:?}");
    write(store, |tx| {
        tx.set_quarantine_state(first, QuarantineState::Abandoned, T)
    })
    .expect("end");
    let second = write(store, |tx| tx.insert_quarantine_item(&item(a, "t2"))).expect("after end");
    let err = write(store, |tx| {
        tx.set_quarantine_state(first, QuarantineState::Pending, T)
    })
    .expect_err("revive a second live row");
    assert_eq!(err.code, ErrorCode::CleanClaimRefused, "{err:?}");
    let live = read(store, |r| r.live_quarantine_item(a))
        .expect("live")
        .expect("row");
    assert_eq!(live.id, second);
}

/// Design §9.5: only a row with `verified_at` ever becomes `held`.
fn only_a_verified_row_becomes_held(store: &dyn Store) {
    let a = objects(store, 1)[0];
    let id = write(store, |tx| tx.insert_quarantine_item(&item(a, "t"))).expect("insert");
    let err = write(store, |tx| {
        tx.set_quarantine_state(id, QuarantineState::Held, T)
    })
    .expect_err("unverified");
    assert_eq!(err.code, ErrorCode::Unexpected, "{err:?}");
    let row = read(store, |r| r.quarantine_item(id))
        .expect("read")
        .expect("row");
    assert_eq!(row.state, QuarantineState::Pending);
}

fn overrides_are_seen(store: &dyn Store) {
    let ids = objects(store, 2);
    assert!(!read(store, |r| r.has_override(ids[0])).expect("read"));
    let machine_id = read(store, |r| r.machine_id()).expect("machine id");
    write(store, |tx| {
        tx.append_action(&ActionRow {
            id: None,
            ts: T.to_owned(),
            action: Action::Override,
            object_id: Some(ids[0]),
            session_id: None,
            harness: None,
            trust: Source::Human,
            hostname: "h".to_owned(),
            machine_id: machine_id.clone(),
            os_user: "u".to_owned(),
            brot_version: "0.5.0".to_owned(),
            detail: "{}".to_owned(),
        })
    })
    .expect("override action");
    assert!(read(store, |r| r.has_override(ids[0])).expect("read"));
    assert!(!read(store, |r| r.has_override(ids[1])).expect("read"));
}

fn claims_and_rows_export_and_import(from: &dyn Store, to: &dyn Store) {
    let ids = objects(from, 2);
    write(from, |tx| {
        tx.insert_claim(&claim(ids[0], ids[0]))?;
        tx.insert_claim(&claim(ids[1], ids[0]))?;
        let q = tx.insert_quarantine_item(&item(ids[0], "tok"))?;
        tx.set_quarantine_place(q, "area", "/q/item")?;
        tx.set_quarantine_marker(q, QuarantineMarker::CaptureStarted, Some(T))
    })
    .expect("seed");
    let snap = read(from, |r| r.snapshot()).expect("export");
    for table in ["clean_claims", "quarantine_items"] {
        assert_eq!(
            snap.tables[table].len(),
            if table == "clean_claims" { 2 } else { 1 }
        );
    }
    let tables: crate::dbio::Tables = snap
        .tables
        .iter()
        .filter(|(k, _)| k.as_str() != "meta")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    write(to, |tx| tx.import_tables(&tables)).expect("import");
    let back = read(to, |r| r.snapshot()).expect("re-export");
    for table in ["clean_claims", "quarantine_items"] {
        assert_eq!(back.tables[table], snap.tables[table], "{table}");
    }
    let row = read(to, |r| r.claim(ids[1])).expect("read").expect("row");
    assert_eq!(row.leader_id, ids[0]);
}

fn prune_removes_claims_and_rows(store: &dyn Store) {
    let ids = objects(store, 2);
    write(store, |tx| {
        let q = tx.insert_quarantine_item(&item(ids[0], "tok"))?;
        tx.set_quarantine_state(q, QuarantineState::Abandoned, T)?;
        tx.insert_claim(&claim(ids[1], ids[1]))
    })
    .expect("seed");
    write(store, |tx| tx.prune_objects(&ids)).expect("prune");
    assert!(
        read(store, |r| r.quarantine_items(&[]))
            .expect("rows")
            .is_empty()
    );
    assert!(read(store, |r| r.claims(None)).expect("claims").is_empty());
}

fn new_backup_ref(
    object: ObjectId,
    q: Option<QuarantineItemId>,
    ref_name: &str,
    sha: &str,
) -> NewBackupRef {
    NewBackupRef {
        object_id: object,
        quarantine_item_id: q,
        repo_common_dir: "/repos/demo/.git".to_owned(),
        ref_name: ref_name.to_owned(),
        sha: sha.to_owned(),
        now: T.to_owned(),
    }
}

/// P28-TS02: `backup_refs` CRUD, filtering, FK constraints, and state updates.
fn backup_refs_round_trip_and_constraints(store: &dyn Store) {
    let ids = objects(store, 2);
    let (a, b) = (ids[0], ids[1]);
    let q = write(store, |tx| tx.insert_quarantine_item(&item(a, "tok-br"))).expect("quarantine");
    let br1 = write(store, |tx| {
        tx.insert_backup_ref(&new_backup_ref(
            a,
            Some(q),
            "refs/brot/backup/1/1",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ))
    })
    .expect("insert br1");
    let br2 = write(store, |tx| {
        tx.insert_backup_ref(&new_backup_ref(
            b,
            None,
            "refs/brot/backup/2/1",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        ))
    })
    .expect("insert br2");

    // Foreign-key constraints on object_id and quarantine_item_id.
    assert!(
        write(store, |tx| {
            tx.insert_backup_ref(&new_backup_ref(
                ObjectId(999),
                None,
                "refs/brot/backup/999/1",
                "cccccccccccccccccccccccccccccccccccccccc",
            ))
        })
        .is_err()
    );
    assert!(
        write(store, |tx| {
            tx.insert_backup_ref(&new_backup_ref(
                b,
                Some(QuarantineItemId(999)),
                "refs/brot/backup/2/2",
                "cccccccccccccccccccccccccccccccccccccccc",
            ))
        })
        .is_err()
    );

    let row1 = read(store, |r| r.backup_ref(br1))
        .expect("read")
        .expect("row1");
    assert_eq!(row1.object_id, a);
    assert_eq!(row1.quarantine_item_id, Some(q));
    assert_eq!(row1.state, BackupRefState::Held);
    assert_eq!(row1.closed_at, None);
    assert_eq!(
        read(store, |r| r.backup_refs_for_quarantine_item(q)).expect("by q"),
        vec![row1.clone()]
    );
    assert_eq!(
        read(store, |r| r.backup_refs(&[BackupRefState::Held]))
            .expect("held")
            .len(),
        2
    );

    write(store, |tx| {
        tx.set_backup_ref_state(br1, BackupRefState::Restored, "t-restored")?;
        tx.set_backup_ref_state(br2, BackupRefState::Purged, "t-purged")
    })
    .expect("transitions");
    assert!(
        read(store, |r| r.backup_refs(&[BackupRefState::Held]))
            .expect("held")
            .is_empty()
    );
    let r1 = read(store, |r| r.backup_ref(br1))
        .expect("read")
        .expect("r1");
    assert_eq!(
        (r1.state, r1.closed_at.as_deref()),
        (BackupRefState::Restored, Some("t-restored"))
    );
    let r2 = read(store, |r| r.backup_ref(br2))
        .expect("read")
        .expect("r2");
    assert_eq!(
        (r2.state, r2.closed_at.as_deref()),
        (BackupRefState::Purged, Some("t-purged"))
    );
    assert_eq!(
        read(store, |r| r
            .backup_refs_for_object(a, &[BackupRefState::Restored]))
        .expect("by obj")
        .len(),
        1
    );
    assert_eq!(
        read(store, |r| r
            .backup_refs_for_object(a, &[BackupRefState::Held]))
        .expect("by obj held")
        .len(),
        0
    );
    assert!(
        read(store, |r| r.backup_ref(BackupRefId(999)))
            .expect("missing")
            .is_none()
    );
    assert!(
        write(store, |tx| {
            tx.set_backup_ref_state(BackupRefId(999), BackupRefState::Purged, T)
        })
        .is_err()
    );
}

/// P28-TS02: `backup_refs` round-trips through export/import and is removed
/// by `prune_objects`.
fn backup_refs_export_import_and_prune(from: &dyn Store, to: &dyn Store) {
    let ids = objects(from, 2);
    write(from, |tx| {
        let q = tx.insert_quarantine_item(&item(ids[0], "tok-q"))?;
        let br1 = tx.insert_backup_ref(&new_backup_ref(
            ids[0],
            Some(q),
            "refs/brot/backup/1/1",
            "1111111111111111111111111111111111111111",
        ))?;
        let _br2 = tx.insert_backup_ref(&new_backup_ref(
            ids[1],
            None,
            "refs/brot/backup/2/1",
            "2222222222222222222222222222222222222222",
        ))?;
        tx.set_backup_ref_state(br1, BackupRefState::Purged, "t-closed")
    })
    .expect("seed");
    let snap = read(from, |r| r.snapshot()).expect("export");
    assert_eq!(snap.tables["backup_refs"].len(), 2);
    let tables: crate::dbio::Tables = snap
        .tables
        .iter()
        .filter(|(k, _)| k.as_str() != "meta")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    write(to, |tx| tx.import_tables(&tables)).expect("import");
    let back = read(to, |r| r.snapshot()).expect("re-export");
    assert_eq!(back.tables["backup_refs"], snap.tables["backup_refs"]);
    write(to, |tx| tx.prune_objects(&ids)).expect("prune");
    assert!(
        read(to, |r| r.backup_refs(&[]))
            .expect("backup refs")
            .is_empty()
    );
}

/// P05-TS24 with fixed sequences; the random ones are in
/// `tests/clean_claims.rs` and in `service::clean_tx`'s tests.
fn fixed_claim_sequences<S: Store>(make: &impl Fn() -> S) {
    use ClaimOp::*;
    let sequences: Vec<Vec<ClaimOp>> = vec![
        // A plain clean, a second claim refused while it runs, then finish.
        vec![
            Claim {
                leader: 0,
                members: vec![1],
                quarantine: true,
            },
            Claim {
                leader: 1,
                members: vec![],
                quarantine: false,
            },
            Claim {
                leader: 2,
                members: vec![0],
                quarantine: false,
            },
            Verify { leader: 0 },
            Finish {
                leader: 0,
                end: End::Quarantined,
            },
            Claim {
                leader: 0,
                members: vec![],
                quarantine: true,
            },
        ],
        // A crash inside the claim leaves nothing; a release ends a claim.
        vec![
            CrashInClaim {
                leader: 0,
                members: vec![1, 2],
            },
            Claim {
                leader: 0,
                members: vec![1, 2],
                quarantine: false,
            },
            Release { leader: 0 },
            Release { leader: 0 },
            Claim {
                leader: 0,
                members: vec![],
                quarantine: false,
            },
            Finish {
                leader: 0,
                end: End::Cleaned,
            },
            Revive { object: 0 },
            Claim {
                leader: 0,
                members: vec![],
                quarantine: true,
            },
            Finish {
                leader: 0,
                end: End::Quarantined,
            },
            Recover { leader: 0 },
        ],
        // Recovery: release an unverified capture, finish a verified one.
        vec![
            Claim {
                leader: 1,
                members: vec![],
                quarantine: true,
            },
            Recover { leader: 1 },
            Claim {
                leader: 1,
                members: vec![2],
                quarantine: true,
            },
            Verify { leader: 1 },
            Recover { leader: 1 },
            Finish {
                leader: 1,
                end: End::Purged,
            },
        ],
    ];
    for ops in sequences {
        let store = make();
        let ids = objects(&store, 3);
        let w = World::new();
        w.services(&store).assert_claim_sequence(&ids, &ops);
    }
}
