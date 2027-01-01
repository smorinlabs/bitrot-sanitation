//! The claim, finish and release transactions of the clean pipeline
//! (design §9.1 steps 10a item 3 and 10d, and "Release"; P05-T05),
//! implemented by the foundation because three lanes call them.
//!
//! Each runs inside a caller's [`StoreTx`], so the rules live once here
//! and the stores hold only primitives (plan choice O7).

use serde_json::{Value, json};

use super::{Actor, Services, require_object};
use crate::clean::End;
use crate::config::DeleteMode;
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    Action, BackupRefState, CLAIM_PRIOR_STATUSES, ClaimRow, CloseMetadata, CloseVerification,
    Intent, LedgerState, NewBackupRef, NewQuarantineItem, ObjectId, ObservedConfidence,
    ObservedState, QuarantineItemId, QuarantineState, Status,
};
use crate::store::{Store, StoreTx, claim_taken};

/// How `finish_tx` handles prior unverified hook-close metadata and Plane 2
/// observations on `End::Cleaned`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FinishCloseMode {
    /// Brot performed a physical/remote deletion (`Hard`, `Trash`, `GhPrClose`,
    /// `GitBranchDelete`, etc.): clear stale `close` metadata and record
    /// verified absence.
    BrotDisposed,
    /// The plan directly verified the target was already absent (`pr`
    /// Merged/Closed or remote `branch` absent): confirm any pending unverified
    /// close via `confirm_pending_close_tx` (preserving `close_rule` /
    /// `close_bypass` and clearing `needs_validation`), or record verified
    /// absence when no pending close existed.
    VerifiedAlreadyAbsent,
    /// Unverifiable `MarkOnly` (`custom`): preserve `close_verified =
    /// 'unverified'` and leave Plane 2 honest (`unknown`) without fabricating
    /// verified absence.
    PreserveUnverified,
}

/// What step 10a item 3 writes for one claim group.
#[derive(Debug, Clone, Copy)]
pub struct ClaimSpec<'a> {
    /// The object named on the command line.
    pub leader: ObjectId,
    /// The other members of the claim group (exception 2 of step 6e),
    /// without the leader.
    pub members: &'a [ObjectId],
    /// The delete mode, recorded on every member's row.
    pub mode: Option<DeleteMode>,
    /// The planned backup ref, recorded on the leader's row.
    pub backup_ref: Option<&'a str>,
    /// The leader's `pending` row (`quarantine` and `hard`).
    pub quarantine: Option<&'a NewQuarantineItem>,
    /// The `override` action's `detail`, when stage 7 cleared any key.
    pub override_detail: Option<&'a Value>,
}

/// Consume the hold in the same transaction that ends the claim, including
/// when doctor releases or abandons a claim without allocating a backup.
pub(super) fn take_pending_bundle(
    tx: &mut dyn StoreTx,
    leader: ObjectId,
) -> Result<Option<String>, BrotError> {
    let key = format!("preserve.pending.{leader}");
    let bundle = tx.meta_get(&key)?.filter(|v| !v.is_empty());
    if bundle.is_some() {
        tx.meta_set(&key, "")?;
    }
    Ok(bundle)
}

fn claim_refused(message: String) -> BrotError {
    BrotError::new(ErrorCode::CleanClaimRefused, message)
}

impl Services<'_> {
    /// Step 10a item 3 only: every member `cleaning` with its claim row,
    /// the `override` action, and the leader's `pending` row. Items 1 and 2
    /// (the re-reads) are the caller's, in the same transaction.
    ///
    /// # Errors
    /// `BROT508` when a member is already `cleaning` or claimed, its status
    /// is not one a claim may record, or the leader already has a live
    /// quarantine row; storage failure.
    pub(super) fn claim_tx(
        &self,
        tx: &mut dyn StoreTx,
        actor: &Actor,
        spec: &ClaimSpec<'_>,
        now: &str,
    ) -> Result<Option<QuarantineItemId>, BrotError> {
        let group = std::iter::once(spec.leader).chain(spec.members.iter().copied());
        for id in group {
            let o = require_object(tx, id)?;
            if tx.claim(id)?.is_some() || o.status == Status::Cleaning {
                return Err(claim_taken(id));
            }
            if !CLAIM_PRIOR_STATUSES.contains(&o.status) {
                return Err(claim_refused(format!(
                    "{id} is {} now and cannot be claimed",
                    o.status
                )));
            }
            tx.insert_claim(&ClaimRow {
                object_id: id,
                leader_id: spec.leader,
                prior_status: o.status,
                prior_reason: o.status_reason.clone(),
                session_id: actor.session_id(),
                mode: spec.mode,
                backup_ref: (id == spec.leader)
                    .then(|| spec.backup_ref.map(str::to_owned))
                    .flatten(),
                effect_started_at: None,
                created_at: now.to_owned(),
            })?;
            let reason = if id == spec.leader {
                "cleaning".to_owned()
            } else {
                format!("cleaning with {}", spec.leader)
            };
            let mut planes = o.planes.clone();
            planes.ledger_state = LedgerState::Claiming;
            Self::transition_to_live_checked(tx, id, planes, Some(&reason), None, true, now)?;
        }
        if let Some(detail) = spec.override_detail {
            self.log(tx, actor, Action::Override, Some(spec.leader), detail, now)?;
        }
        spec.quarantine
            .map(|q| tx.insert_quarantine_item(q))
            .transpose()
    }

    /// Step 10d: the final status of every member, the row's final state,
    /// the `clean` action, and the group's claim rows deleted.
    ///
    /// # Errors
    /// `BROT508` when a claim row or the `pending` row is missing (the
    /// caller leaves the filesystem as it is and reports both paths), or
    /// when `End::Cleaned` is asked over a `pending` row (a capture ends as
    /// `quarantined` or `purged`); storage failure.
    #[expect(
        clippy::too_many_arguments,
        reason = "step-10d commit combines actor, end state, detail, backup refs, and timestamp in one transaction"
    )]
    pub(super) fn finish_tx(
        &self,
        tx: &mut dyn StoreTx,
        actor: &Actor,
        leader: ObjectId,
        end: End,
        close_mode: FinishCloseMode,
        detail: &Value,
        backup_refs: &[NewBackupRef],
        now: &str,
    ) -> Result<(), BrotError> {
        let claims = tx.claims(Some(leader))?;
        if !claims.iter().any(|c| c.object_id == leader) {
            return Err(claim_refused(format!(
                "{leader} has no claim row; nothing is changed, run 'brot doctor --fix --object {leader}'"
            )));
        }
        let pending = tx
            .live_quarantine_item(leader)?
            .filter(|q| q.state == QuarantineState::Pending);
        if end == End::Cleaned && pending.is_some() {
            return Err(claim_refused(format!(
                "{leader} has a pending quarantine row; a capture ends as quarantined or \
                 purged, never as cleaned"
            )));
        }
        let mut held_item_id: Option<QuarantineItemId> = None;
        if matches!(end, End::Quarantined | End::Purged) {
            let row = tx
                .live_quarantine_item(leader)?
                .filter(|q| q.state == QuarantineState::Pending)
                .ok_or_else(|| {
                    claim_refused(format!(
                        "{leader} has no pending quarantine row; nothing is changed, \
                         run 'brot doctor --fix --object {leader}'"
                    ))
                })?;
            let state = if end == End::Quarantined {
                held_item_id = Some(row.id);
                QuarantineState::Held
            } else {
                QuarantineState::Purged
            };
            tx.set_quarantine_state(row.id, state, now)?;
        }
        // Doctor and normal completion share this transaction. Bind protection
        // to the allocated row, since restore can free the Git ref name.
        let bundle = take_pending_bundle(tx, leader)?;
        for b in backup_refs {
            let mut row = b.clone();
            row.quarantine_item_id = held_item_id;
            let backup = tx.insert_backup_ref(&row)?;
            if let Some(path) = &bundle {
                tx.meta_set(&format!("preserve.hold.{backup}.{}", row.sha), path)?;
            }
        }
        // Delete `clean_claims` rows BEFORE recomputing and writing final planes/status
        // (ADR-0001 §2.4).
        tx.delete_claims(leader)?;
        for c in &claims {
            let o = require_object(tx, c.object_id)?;
            if c.object_id == leader
                && end == End::Cleaned
                && close_mode == FinishCloseMode::VerifiedAlreadyAbsent
                && o.close.verified == Some(CloseVerification::Unverified)
            {
                // ADR-0001 §2.2 item 2: route verified-absent `MarkOnly` cleans
                // (merged/closed PR or absent remote branch) through the unified
                // confirmation helper so `close_rule`/`close_bypass` survive,
                // `observed_confidence` becomes `verified`, and `needs_validation`
                // clears even when unrelated overrides were applied.
                Self::confirm_pending_close_tx(tx, &o, "confirmed absent by clean", now)?;
                continue;
            }
            let keep_unverified_close = close_mode == FinishCloseMode::PreserveUnverified
                && c.object_id == leader
                && end == End::Cleaned
                && o.close.verified == Some(CloseVerification::Unverified);
            if !keep_unverified_close && !o.close.is_empty() {
                tx.set_close_metadata(c.object_id, &CloseMetadata::NONE)?;
            }
            let mut planes = o.planes.clone();
            planes.intent = Intent::Ephemeral;
            let reason = if c.object_id != leader {
                planes.ledger_state = LedgerState::Disposed;
                if matches!(end, End::Quarantined | End::Purged) {
                    planes.observed_state = ObservedState::Absent;
                    planes.observed_confidence = Some(ObservedConfidence::Verified);
                    planes.observed_reason = Some(format!("cleaned with {leader}"));
                    planes.observed_at = Some(now.to_owned());
                }
                format!("cleaned with {leader}")
            } else if end == End::Quarantined {
                planes.ledger_state = LedgerState::Quarantined;
                planes.observed_state = ObservedState::Absent;
                planes.observed_confidence = Some(ObservedConfidence::Verified);
                planes.observed_reason = Some("quarantined by brot".to_owned());
                planes.observed_at = Some(now.to_owned());
                "quarantined by brot".to_owned()
            } else if end == End::Purged {
                planes.ledger_state = LedgerState::Disposed;
                planes.observed_state = ObservedState::Absent;
                planes.observed_confidence = Some(ObservedConfidence::Verified);
                planes.observed_reason = Some("cleaned by brot".to_owned());
                planes.observed_at = Some(now.to_owned());
                "cleaned by brot".to_owned()
            } else {
                // `End::Cleaned`: for unverified `MarkOnly` (`custom`), keep
                // `close_verified = 'unverified'` and Plane 2 honest (`unknown`);
                // for brot-performed or verified-absent disposals, record
                // verified absence so stale `Absent(Unverified)` never survives
                // on a `Disposed` row.
                planes.ledger_state = LedgerState::Disposed;
                if keep_unverified_close {
                    planes.observed_state = ObservedState::Unknown;
                    planes.observed_confidence = None;
                    planes.observed_reason = None;
                    planes.observed_at = None;
                } else if close_mode != FinishCloseMode::PreserveUnverified {
                    planes.observed_state = ObservedState::Absent;
                    planes.observed_confidence = Some(ObservedConfidence::Verified);
                    planes.observed_reason = Some("cleaned by brot".to_owned());
                    planes.observed_at = Some(now.to_owned());
                }
                "cleaned by brot".to_owned()
            };
            Self::refresh_planes(tx, c.object_id, planes, Some(&reason), None, true, now)?;
        }
        self.log(tx, actor, Action::Clean, Some(leader), detail, now)?;
        Ok(())
    }

    /// The one release path (design §9.1 "Release"): every member back to
    /// its prior status, re-derived; a `pending` row `abandoned`; a `clean`
    /// action `{"outcome":"released","code":…}`; the claim rows deleted.
    ///
    /// # Errors
    /// `BROT508` when the group has no claim row; storage failure.
    pub(super) fn release_tx(
        &self,
        tx: &mut dyn StoreTx,
        actor: &Actor,
        leader: ObjectId,
        code: ErrorCode,
        now: &str,
    ) -> Result<(), BrotError> {
        let claims = tx.claims(Some(leader))?;
        if claims.is_empty() {
            return Err(claim_refused(format!(
                "{leader} has no claim to release; run 'brot doctor --fix --object {leader}'"
            )));
        }
        if let Some(row) = tx
            .live_quarantine_item(leader)?
            .filter(|q| q.state == QuarantineState::Pending)
        {
            tx.set_quarantine_state(row.id, QuarantineState::Abandoned, now)?;
        }
        take_pending_bundle(tx, leader)?;
        // Delete `clean_claims` rows BEFORE recomputing and writing released planes/status
        // (ADR-0001 §2.4).
        tx.delete_claims(leader)?;
        for c in &claims {
            let o = require_object(tx, c.object_id)?;
            let mut planes = o.planes.clone();
            planes.ledger_state = LedgerState::None;
            match c.prior_status {
                Status::Keep => {
                    planes.intent = Intent::Pinned;
                }
                Status::Gone => {
                    planes.intent = Intent::Ephemeral;
                    planes.observed_state = ObservedState::Absent;
                    planes.observed_confidence = Some(ObservedConfidence::Verified);
                    if planes.observed_reason.is_none() {
                        planes.observed_reason = Some(c.prior_reason.clone());
                    }
                    if planes.observed_at.is_none() {
                        planes.observed_at = Some(now.to_owned());
                    }
                }
                _ => {
                    planes.intent = Intent::Ephemeral;
                    if matches!(
                        (planes.observed_state, planes.observed_confidence),
                        (ObservedState::Absent, Some(ObservedConfidence::Verified))
                    ) {
                        planes.observed_state = ObservedState::Unknown;
                        planes.observed_confidence = None;
                        planes.observed_reason = None;
                        planes.observed_at = None;
                    }
                }
            }
            Self::refresh_planes(
                tx,
                c.object_id,
                planes,
                Some(&c.prior_reason),
                None,
                false,
                now,
            )?;
        }
        self.log(
            tx,
            actor,
            Action::Clean,
            Some(leader),
            &json!({ "outcome": "released", "code": code.as_str() }),
            now,
        )?;
        Ok(())
    }
}

/// One step of a claim sequence (P05-TS24): the transactions of a clean,
/// its release and its recovery, and a crash inside a claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimOp {
    /// Claim a group (indexes into the sequence's objects); with
    /// `quarantine`, the leader also gets a `pending` row.
    Claim {
        /// The leader.
        leader: usize,
        /// The other members.
        members: Vec<usize>,
        /// Whether a `pending` row is written.
        quarantine: bool,
    },
    /// The same claim, but the transaction fails after its writes (a
    /// crash or a failed commit): nothing may remain.
    CrashInClaim {
        /// The leader.
        leader: usize,
        /// The other members.
        members: Vec<usize>,
    },
    /// Commit `verified_at` on the leader's `pending` row.
    Verify {
        /// The leader.
        leader: usize,
    },
    /// Step 10d.
    Finish {
        /// The leader.
        leader: usize,
        /// How it ends.
        end: End,
    },
    /// The release path.
    Release {
        /// The leader.
        leader: usize,
    },
    /// What `doctor --fix` recovery does after a kill: finish a verified
    /// capture as `quarantined`, release anything else.
    Recover {
        /// The leader.
        leader: usize,
    },
    /// A new registration revives a finished object to `active`.
    Revive {
        /// The object.
        object: usize,
    },
}

impl Services<'_> {
    /// Run `ops` over `objects` (which must exist) and assert after each
    /// step that a `clean_claims` row exists exactly while its object is
    /// `cleaning`, every row's leader has its own row, and a step changes
    /// the claimed set by one whole group or not at all (P05-TS24). Steps
    /// the transactions refuse are allowed; they must change nothing.
    ///
    /// # Panics
    /// When an invariant does not hold.
    pub fn assert_claim_sequence(&self, objects: &[ObjectId], ops: &[ClaimOp]) {
        let actor = Actor {
            session: None,
            source: crate::model::Source::Human,
        };
        let store: &dyn Store = self.store;
        let pick = |i: usize| objects[i % objects.len()];
        let group = |leader: usize, members: &[usize]| -> Vec<ObjectId> {
            let l = pick(leader);
            let mut ids: Vec<ObjectId> = members
                .iter()
                .map(|m| pick(*m))
                .filter(|m| *m != l)
                .collect();
            ids.sort();
            ids.dedup();
            ids
        };
        let mut before_rows = claim_rows(store);
        for (step, op) in ops.iter().enumerate() {
            let before = ids(&before_rows);
            let now = self.now();
            let result = crate::store::write(store, |tx| match op {
                ClaimOp::Claim {
                    leader,
                    members,
                    quarantine,
                } => {
                    let l = pick(*leader);
                    let m = group(*leader, members);
                    let item = NewQuarantineItem {
                        object_id: l,
                        original_path: format!("/w/{l}"),
                        quarantine_path: format!("/q/{l}"),
                        attempt_token: format!("token-{step}"),
                        now: now.clone(),
                    };
                    let spec = ClaimSpec {
                        leader: l,
                        members: &m,
                        mode: quarantine.then_some(DeleteMode::Quarantine),
                        backup_ref: None,
                        quarantine: quarantine.then_some(&item),
                        override_detail: None,
                    };
                    self.claim_tx(tx, &actor, &spec, &now).map(drop)
                }
                ClaimOp::CrashInClaim { leader, members } => {
                    let l = pick(*leader);
                    let m = group(*leader, members);
                    let spec = ClaimSpec {
                        leader: l,
                        members: &m,
                        mode: None,
                        backup_ref: None,
                        quarantine: None,
                        override_detail: None,
                    };
                    self.claim_tx(tx, &actor, &spec, &now)?;
                    Err(BrotError::new(ErrorCode::Io, "crash before the commit"))
                }
                ClaimOp::Verify { leader } => {
                    let row = tx
                        .live_quarantine_item(pick(*leader))?
                        .ok_or_else(|| BrotError::new(ErrorCode::NotFound, "no live row"))?;
                    tx.set_quarantine_marker(
                        row.id,
                        crate::model::QuarantineMarker::Verified,
                        Some(&now),
                    )
                }
                ClaimOp::Finish { leader, end } => self.finish_tx(
                    tx,
                    &actor,
                    pick(*leader),
                    *end,
                    FinishCloseMode::BrotDisposed,
                    &json!({}),
                    &[],
                    &now,
                ),
                ClaimOp::Release { leader } => {
                    self.release_tx(tx, &actor, pick(*leader), ErrorCode::TargetChanged, &now)
                }
                ClaimOp::Recover { leader } => {
                    let l = pick(*leader);
                    let verified = tx
                        .live_quarantine_item(l)?
                        .is_some_and(|q| q.verified_at.is_some());
                    if verified {
                        self.finish_tx(
                            tx,
                            &actor,
                            l,
                            End::Quarantined,
                            FinishCloseMode::BrotDisposed,
                            &json!({}),
                            &[],
                            &now,
                        )
                    } else {
                        self.release_tx(tx, &actor, l, ErrorCode::Unexpected, &now)
                    }
                }
                ClaimOp::Revive { object } => {
                    let id = pick(*object);
                    let o = require_object(tx, id)?;
                    if !matches!(o.status, Status::Cleaned | Status::Gone) {
                        return Err(BrotError::new(ErrorCode::NotCleanable, "not finished"));
                    }
                    Self::refresh(
                        tx,
                        id,
                        Some((Status::Active, "registered again")),
                        None,
                        true,
                        &now,
                    )
                    .map(drop)
                }
            });
            let after_rows = claim_rows(store);
            let after = ids(&after_rows);
            assert_invariants(store, step, op);
            let gained: Vec<ObjectId> = after
                .iter()
                .filter(|x| !before.contains(x))
                .copied()
                .collect();
            let lost: Vec<ObjectId> = before
                .iter()
                .filter(|x| !after.contains(x))
                .copied()
                .collect();
            match op {
                ClaimOp::CrashInClaim { .. } => {
                    assert!(result.is_err(), "step {step}: a crash must not commit");
                    assert_eq!(before, after, "step {step}: a crashed claim left rows");
                }
                ClaimOp::Claim {
                    leader, members, ..
                } if result.is_ok() => {
                    let mut want = group(*leader, members);
                    want.push(pick(*leader));
                    want.sort();
                    assert_eq!(gained, want, "step {step}: {op:?}");
                    assert!(lost.is_empty(), "step {step}: {op:?}");
                }
                ClaimOp::Finish { leader, .. }
                | ClaimOp::Release { leader }
                | ClaimOp::Recover { leader }
                    if result.is_ok() =>
                {
                    let l = pick(*leader);
                    let mut was: Vec<ObjectId> = before_rows
                        .iter()
                        .filter(|c| c.leader_id == l)
                        .map(|c| c.object_id)
                        .collect();
                    was.sort();
                    assert!(gained.is_empty(), "step {step}: {op:?}");
                    assert_eq!(lost, was, "step {step}: {op:?} must end the whole group");
                }
                _ if result.is_err() => {
                    assert_eq!(
                        before, after,
                        "step {step}: a refused {op:?} changed claims"
                    );
                }
                _ => {
                    assert!(gained.is_empty() && lost.is_empty(), "step {step}: {op:?}");
                }
            }
            before_rows = after_rows;
        }
    }
}

fn claim_rows(store: &dyn Store) -> Vec<ClaimRow> {
    crate::store::read(store, |r| r.claims(None)).expect("read claims")
}

fn ids(rows: &[ClaimRow]) -> Vec<ObjectId> {
    let mut ids: Vec<ObjectId> = rows.iter().map(|c| c.object_id).collect();
    ids.sort();
    ids
}

fn assert_invariants(store: &dyn Store, step: usize, op: &ClaimOp) {
    crate::store::read(store, |r| {
        let claims = r.claims(None)?;
        let live = r.quarantine_items(&[QuarantineState::Pending, QuarantineState::Held])?;
        let held_refs = r.backup_refs(&[BackupRefState::Held])?;
        for o in r.objects(None)? {
            let has = claims.iter().any(|c| c.object_id == o.id);
            match o.planes.ledger_state {
                LedgerState::Claiming => {
                    assert_eq!(
                        o.status,
                        Status::Cleaning,
                        "step {step} ({op:?}): {} has ledger_state=claiming but status {}",
                        o.id,
                        o.status
                    );
                    assert!(
                        has,
                        "step {step} ({op:?}): {} has ledger_state=claiming without claim row",
                        o.id
                    );
                }
                LedgerState::Restoring => {
                    assert_eq!(
                        o.status,
                        Status::Cleaning,
                        "step {step} ({op:?}): {} has ledger_state=restoring but status {}",
                        o.id,
                        o.status
                    );
                    assert!(
                        !has,
                        "step {step} ({op:?}): {} has ledger_state=restoring with claim row",
                        o.id
                    );
                    let has_restore_marker = live.iter().any(|q| {
                        q.object_id == o.id
                            && q.state == QuarantineState::Held
                            && q.restore_started_at.is_some()
                    }) || held_refs.iter().any(|b| {
                        b.object_id == o.id && b.restore_started_at.is_some()
                    });
                    assert!(
                        has_restore_marker,
                        "step {step} ({op:?}): {} has ledger_state=restoring without restore_started_at",
                        o.id
                    );
                }
                other => {
                    assert_ne!(
                        o.status,
                        Status::Cleaning,
                        "step {step} ({op:?}): {} is cleaning with ledger_state={other}",
                        o.id
                    );
                    assert!(
                        !has,
                        "step {step} ({op:?}): {} has ledger_state={other} with stray claim row",
                        o.id
                    );
                }
            }
        }
        for c in &claims {
            assert!(
                claims
                    .iter()
                    .any(|l| l.object_id == c.leader_id && l.leader_id == c.leader_id),
                "step {step} ({op:?}): {}'s leader {} has no row of its own",
                c.object_id,
                c.leader_id
            );
        }
        for q in live.iter().filter(|q| q.state == QuarantineState::Pending) {
            let obj = r.object(q.object_id)?;
            assert_eq!(
                obj.as_ref().map(|o| (o.status, o.planes.ledger_state)),
                Some((Status::Cleaning, LedgerState::Claiming)),
                "step {step} ({op:?}): {} has a pending row while {:?}",
                q.object_id,
                obj.as_ref().map(|o| (o.status, o.planes.ledger_state))
            );
        }
        for q in &live {
            assert_eq!(
                live.iter().filter(|x| x.object_id == q.object_id).count(),
                1,
                "step {step}: two live rows for {}",
                q.object_id
            );
            if q.state == QuarantineState::Held {
                assert!(
                    q.verified_at.is_some(),
                    "step {step}: held without verified_at"
                );
            }
        }
        Ok(())
    })
    .expect("read invariants");
}

/// Proptest strategies for [`ClaimOp`] sequences over `n` objects
/// (P05-TS24), shared by this crate's test and the facade's SQLite one.
#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::ClaimOp;
    use crate::clean::End;
    use crate::fakes::{FakeFs, FakeGit, FixedClock};
    use crate::service::{HostFacts, Services};
    use crate::store::InMemoryStore;

    fn op(n: usize) -> impl Strategy<Value = ClaimOp> {
        let members = proptest::collection::vec(0..n, 0..3);
        let end = prop_oneof![
            Just(End::Cleaned),
            Just(End::Quarantined),
            Just(End::Purged)
        ];
        prop_oneof![
            (0..n, members.clone(), any::<bool>()).prop_map(|(leader, members, quarantine)| {
                ClaimOp::Claim {
                    leader,
                    members,
                    quarantine,
                }
            }),
            (0..n, members).prop_map(|(leader, members)| ClaimOp::CrashInClaim { leader, members }),
            (0..n).prop_map(|leader| ClaimOp::Verify { leader }),
            (0..n, end).prop_map(|(leader, end)| ClaimOp::Finish { leader, end }),
            (0..n).prop_map(|leader| ClaimOp::Release { leader }),
            (0..n).prop_map(|leader| ClaimOp::Recover { leader }),
            (0..n).prop_map(|object| ClaimOp::Revive { object }),
        ]
    }

    proptest! {
        /// P05-TS24 on the shipped fake: a claim row exists exactly while
        /// its object is `cleaning`, and a claim group gains and loses its
        /// rows in one transaction.
        #[test]
        fn claim_rows_track_cleaning_through_any_sequence(
            ops in proptest::collection::vec(op(4), 1..40)
        ) {
            let store = InMemoryStore::new();
            let fs = FakeFs::new();
            fs.dir("/w");
            let git = FakeGit::new();
            let clock = FixedClock::default_start();
            let host = HostFacts {
                hostname: "h".to_owned(),
                os_user: "u".to_owned(),
                brot_version: "0.5.0".to_owned(),
            };
            let types = crate::types::builtin_registry();
            let svc = Services {
                store: &store,
                types: &types,
                ports: crate::ports::Ports { fs: &fs, git: &git },
                clock: &clock,
                host: &host,
            };
            let who = crate::context::Caller {
                session: None,
                source: crate::model::Source::Human,
            };
            let ids: Vec<_> = (0..4)
                .map(|k| {
                    svc.register(
                        &who,
                        &crate::service::RegisterRequest {
                            type_key: "file".to_owned(),
                            raw: crate::types::RawLocator::new(format!("o{k}"), "/w"),
                            origin: "argv:test".to_owned(),
                            note: None,
                            blockers: Vec::new(),
                        },
                    )
                    .expect("register")
                    .object
                    .id
                })
                .collect();
            svc.assert_claim_sequence(&ids, &ops);
        }
    }
}
