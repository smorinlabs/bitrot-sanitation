//! Session receipt invariants shared by SQLite and the in-memory store.
use super::{World, caller, file, related_ids};
use crate::config::Ownership::{Balanced, Strict};
use crate::context::SessionRef;
use crate::error::ErrorCode;
use crate::fakes::FakeDumpFiles;
use crate::model::{Action, ObjectId, SessionId, Source, Status};
use crate::service::handoff::{Operation, Request};
use crate::service::{BlockerSpec, PruneRequest};
use crate::store::{Store, read};

pub(super) fn run<S: Store>(make: &impl Fn() -> S) {
    receipts_do_not_transfer_scope(&make(), &make());
    a_worker_cannot_remove_safety_gates(&make());
    interrupted_workers_and_owner_continuations(&make());
}

fn receipts_do_not_transfer_scope(store: &dyn Store, other: &dyn Store) {
    let world = World::new();
    world.fs.file("/w/a").file("/w/b");
    let svc = world.services(store);
    let owner = caller(Source::Agent, Some("origin"));
    let worker = caller(Source::Agent, Some("worker"));
    let second = caller(Source::Agent, Some("second"));
    let a = svc.register(&owner, &file("a")).expect("a").object.id;
    let b = svc.register(&owner, &file("b")).expect("b").object.id;
    let finish = Request {
        op: Operation::Complete,
        ids: &[a, a, b],
        to: None,
        reason: "done with both",
        evidence: Some("reviewed PR 1"),
        head: None,
    };
    let snapshot = || read(store, |r| r.snapshot()).expect("snapshot");
    let before = snapshot();
    let bad = Request {
        ids: &[a, ObjectId(987)],
        ..finish
    };
    assert_eq!(
        svc.handoff(&worker, &bad, Balanced)
            .expect_err("unknown object")
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        before,
        snapshot(),
        "no partial receipt or phantom worker session"
    );
    let invalid = Request {
        reason: "  ",
        ..finish
    };
    assert!(svc.handoff(&worker, &invalid, Balanced).is_err());
    assert!(
        svc.handoff(&caller(Source::Unattributed, None), &finish, Balanced)
            .is_err()
    );
    assert_eq!(before, snapshot());
    let completed = svc.handoff(&worker, &finish, Strict).expect("record");
    assert_eq!(completed.len(), 2);
    let worker_id = completed[0].caller.expect("worker id");
    let id = completed[0].recorded.expect("receipt");
    let after = snapshot();
    assert_eq!(
        completed,
        svc.handoff(&worker, &finish, Strict).expect("retry")
    );
    assert_eq!(after, snapshot());
    assert_eq!(before.tables["objects"], after.tables["objects"]);
    assert_eq!(
        before.tables["registrations"],
        after.tables["registrations"]
    );
    let raw = read(store, |r| r.actions(Some(a))).expect("raw");
    let last = raw.last().expect("receipt action");
    assert_eq!(last.action, Action::Note);
    assert_eq!(
        last.session_id, None,
        "v16 clients would otherwise acquire a scope edge"
    );
    let view = svc.object_view(a).expect("view");
    assert_eq!(
        view.history.last().expect("action").session,
        Some(worker_id)
    );
    assert!(view.notes.is_empty());
    assert!(related_ids(store, worker_id).is_empty());
    let h = svc.handoff_list(&owner, &[], Balanced).expect("owner");
    assert_eq!(h[0].receipts[0].id, id);
    assert!(h[0].owned);
    let more = svc
        .handoff(&second, &finish, Strict)
        .expect("another borrower");
    assert_ne!(more[0].recorded, Some(id));
    assert_eq!(more[0].receipts.len(), 2);
    let replay = svc
        .handoff(&worker, &finish, Strict)
        .expect("retry after other worker");
    assert_eq!(replay[0].recorded, Some(id));
    assert_eq!(replay[0].receipts.len(), 2);
    assert!(
        svc.session_adopt(&second, &SessionRef::Id(worker_id))
            .expect("adopt empty")
            .objects
            .is_empty()
    );
    svc.object_note(&worker, a, "a normal note").expect("note");
    assert_eq!(related_ids(store, worker_id), vec![a]);
    assert!(
        svc.session_adopt(&second, &SessionRef::Id(worker_id))
            .expect("adopt excludes note")
            .objects
            .is_empty()
    );
    let revoke = Request {
        op: Operation::Revoke,
        ids: &[a],
        ..finish
    };
    svc.handoff(&owner, &revoke, Balanced)
        .expect("owner revocation");
    let cutoff = "2030-01-01T00:00:00Z".parse().expect("cutoff");
    let request = PruneRequest {
        cutoff,
        dry_run: false,
        yes: true,
    };
    svc.db_prune(&owner, &request, &FakeDumpFiles::default())
        .expect("live rows survive prune");
    let history = svc.handoff_list(&owner, &[a], Balanced).expect("read back");
    assert_eq!(
        history[0].receipts.last().expect("revocation").event.op,
        Operation::Revoke
    );
    let imported = world.services(other);
    imported
        .db_import(&owner, &svc.db_export().expect("export"))
        .expect("import");
    let h = imported
        .handoff_list(&owner, &[a], Balanced)
        .expect("imported");
    assert_eq!(h[0].receipts.len(), 3);
    assert!(h[0].receipts.iter().all(|a| !a.current_lifetime));
}

fn a_worker_cannot_remove_safety_gates(store: &dyn Store) {
    let world = World::new();
    world.fs.file("/w/held");
    let svc = world.services(store);
    let owner = caller(Source::Agent, Some("origin"));
    let worker = caller(Source::Agent, Some("worker"));
    let id = svc.register(&owner, &file("held")).expect("file").object.id;
    let hold = svc
        .blocker_add(
            &owner,
            id,
            &BlockerSpec::Agent {
                text: "still needed".to_owned(),
                reference: None,
            },
            None,
        )
        .expect("hold");
    assert_eq!(
        svc.blocker_resolve(&worker, hold.id, None)
            .expect_err("worker cannot release")
            .code,
        ErrorCode::TrustRefused
    );
    svc.blocker_resolve(&owner, hold.id, None)
        .expect("creator releases");
    let checked = svc
        .blocker_add(
            &owner,
            id,
            &BlockerSpec::Checked {
                condition: crate::model::ConditionKind::PathAbsent,
                reference: "/w/held".to_owned(),
                base: None,
            },
            None,
        )
        .expect("checked dependency");
    assert_eq!(
        svc.blocker_resolve(&worker, checked.id, None)
            .expect_err("a worker cannot manually resolve the owner's checked dependency")
            .code,
        ErrorCode::TrustRefused
    );
    svc.blocker_resolve(&owner, checked.id, None)
        .expect("owner releases");
    let mut pr = file("https://github.com/o/r/pull/42");
    pr.type_key = "pr".to_owned();
    let registered = svc.register(&owner, &pr).expect("pr").object;
    assert_eq!(
        svc.object_mark_cleaned(&worker, registered.id, None, crate::service::NO_CHECKS)
            .expect_err("worker cannot mark an unverifiable PR cleaned")
            .code,
        ErrorCode::TrustRefused
    );
    svc.object_update(&owner, id, Status::Keep).expect("pin");
    assert_eq!(
        svc.object_update(&worker, id, Status::Active)
            .expect_err("unpin")
            .code,
        ErrorCode::TrustRefused
    );
    assert_eq!(
        svc.object_validate(&worker, id, false)
            .expect_err("validate")
            .code,
        ErrorCode::TrustRefused
    );
    assert_eq!(
        svc.object_adopt(&worker, id)
            .expect_err("owner active")
            .code,
        ErrorCode::TrustRefused
    );
    assert_eq!(
        svc.session_adopt(&worker, &SessionRef::Id(SessionId(1)))
            .expect_err("owner active")
            .code,
        ErrorCode::TrustRefused
    );
    svc.object_update(&owner, id, Status::Active)
        .expect("owner unpin");
    let record = svc
        .handoff_list(&owner, &[id], Balanced)
        .expect("still one owner");
    assert_eq!(record[0].owners.len(), 1);
}

fn interrupted_workers_and_owner_continuations(store: &dyn Store) {
    use super::{T0, add_links, link, sessions};
    use crate::model::{Liveness, NewObject, ObjectPlanes};
    use crate::store::write;
    let world = World::new();
    let svc = world.services(store);
    let s = sessions(store, &["owner", "worker", "next", "resumed", "inferred"]);
    let id = write(store, |tx| {
        let id = tx.insert_object(&NewObject {
            type_key: "branch".to_owned(),
            subtype: None,
            locator_key: "branch:/w/.git#refs/heads/fix".to_owned(),
            locator_json: r#"{"repo":"/w/.git","ref":"refs/heads/fix"}"#.to_owned(),
            status: Status::Active,
            needs_validation: false,
            status_reason: "registered".to_owned(),
            now: T0.to_owned(),
            planes: ObjectPlanes::ephemeral_unknown(),
        })?;
        tx.insert_registration(id, Some(s[0]), Source::Agent, "owner", T0)?;
        Ok(id)
    })
    .expect("branch");
    let worker = caller(Source::AgentRequested, Some("worker"));
    let next = caller(Source::AgentRequested, Some("next"));
    let tip = "a".repeat(40);
    let claim = Request {
        op: Operation::Claim,
        ids: &[id],
        to: None,
        head: Some(&tip),
        reason: "finished change",
        evidence: Some("merged PR"),
    };
    let first = svc.handoff(&worker, &claim, Balanced).expect("first");
    let active = svc.handoff(&next, &claim, Balanced).expect("defer");
    assert_eq!(active[0].candidate, first[0].recorded);
    assert_ne!(active[0].candidate, active[0].recorded);
    write(store, |tx| {
        tx.set_session_liveness(s[1], Liveness::PresumedDead, T0)
    })
    .expect("missed hook");
    assert_eq!(
        svc.handoff_list(&worker, &[id], Balanced).expect("resume")[0].candidate,
        first[0].recorded
    );
    write(store, |tx| {
        tx.set_session_liveness(s[1], Liveness::Ended, T0)
    })
    .expect("ended");
    let replacement = svc.handoff(&next, &claim, Balanced).expect("new worker");
    assert_eq!(replacement[0].candidate, replacement[0].recorded);
    add_links(
        store,
        &[
            link(s[3], s[0], "continues", "hook"),
            link(s[4], s[0], "continues", "inferred"),
        ],
    );
    let continued = caller(Source::Agent, Some("resumed"));
    let inferred = caller(Source::Agent, Some("inferred"));
    let revoke = Request {
        op: Operation::Revoke,
        head: None,
        ..claim
    };
    assert!(
        svc.handoff_list(&inferred, &[], Balanced)
            .expect("no inheritance")
            .is_empty()
    );
    assert_eq!(
        svc.handoff(&inferred, &revoke, Balanced)
            .expect_err("no control")
            .code,
        ErrorCode::TrustRefused
    );
    assert!(svc.handoff_list(&continued, &[], Balanced).expect("owned")[0].owned);
    let revoked = svc
        .handoff(&continued, &revoke, Balanced)
        .expect("verified owner");
    assert!(revoked[0].candidate.is_none());
    assert_eq!(revoked[0].receipts.last().expect("receipt").actor, s[3]);
    assert!(
        svc.handoff(&next, &claim, Balanced)
            .expect("defer after revoke")[0]
            .candidate
            .is_none()
    );
    let assign = Request {
        op: Operation::Assign,
        to: Some(s[2]),
        ..revoke
    };
    let original = caller(Source::Agent, Some("owner"));
    svc.handoff(&original, &assign, Balanced).expect("reassign");
    let retracted = svc
        .handoff(&continued, &revoke, Balanced)
        .expect("withdraw again");
    assert_ne!(
        retracted[0].recorded, revoked[0].recorded,
        "an intervening assignment needs a new revocation"
    );
    assert!(
        svc.handoff(&next, &claim, Balanced)
            .expect("defer after second revoke")[0]
            .candidate
            .is_none()
    );
    svc.handoff(&continued, &assign, Balanced)
        .expect("assign again");
    let assigned = caller(Source::Agent, Some("next"));
    assert!(
        svc.handoff(&assigned, &claim, Balanced).expect("assigned")[0]
            .candidate
            .is_some()
    );
    write(store, |tx| {
        tx.set_session_liveness(s[0], Liveness::Ended, T0)
    })
    .expect("end original");
    svc.object_adopt(&continued, id).expect("adopt");
    assert!(
        svc.handoff_list(&assigned, &[id], Balanced)
            .expect("fresh grant required")[0]
            .candidate
            .is_none()
    );
    svc.handoff(&continued, &assign, Balanced)
        .expect("assign as successor");
    assert!(
        svc.handoff(&assigned, &claim, Balanced)
            .expect("assigned again")[0]
            .candidate
            .is_some()
    );

    for state in [Liveness::Active, Liveness::PresumedDead, Liveness::Ended] {
        write(store, |tx| tx.set_session_liveness(s[0], state, T0)).expect("predecessor state");
        let view = svc
            .handoff_list(&continued, &[id], Balanced)
            .expect("adopted");
        assert!(
            view[0].can_delegate,
            "verified adopter counted twice after {state:?}"
        );
        assert_eq!(view[0].principal, Some(s[3]));
        assert!(view[0].candidate.is_some());
    }

    // A different co-owner ended, but a live session continues that
    // co-owner. An inferred link alone is insufficient. A verified
    // successor must invalidate the outstanding worker's authorization.
    let peers = sessions(store, &["peer", "peer-resumed", "peer-inferred"]);
    write(store, |tx| {
        tx.insert_registration(id, Some(peers[0]), Source::Hook, "also in use", T0)?;
        tx.set_session_liveness(peers[0], Liveness::Ended, T0)
    })
    .expect("ended peer");
    add_links(store, &[link(peers[2], peers[0], "continues", "inferred")]);
    let prior = svc
        .handoff(&next, &claim, Balanced)
        .expect("ended peer only");
    assert!(prior[0].candidate.is_some());
    add_links(store, &[link(peers[1], peers[0], "continues", "hook")]);
    let guarded = &svc
        .handoff_list(&continued, &[id], Balanced)
        .expect("two owners")[0];
    assert!(!guarded.can_delegate);
    assert!(guarded.candidate.is_none());
    assert_eq!(
        svc.handoff(&continued, &assign, Balanced)
            .expect_err("live successor")
            .code,
        ErrorCode::TrustRefused
    );
    let deferred = svc
        .handoff(&next, &claim, Balanced)
        .expect("still records completion");
    assert!(deferred[0].candidate.is_none());
    assert_eq!(
        deferred[0].receipts.last().expect("receipt").event.op,
        Operation::Complete
    );
}
