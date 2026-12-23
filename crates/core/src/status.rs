//! Pure three-plane `derive_status` (ADR-0001 §2.2, FR-OBJ-4a): the single
//! projection turning `(Intent, Observed Reality + Confidence, Execution & Undo
//! Ledger)` plus live open-blocker count into the backward-compatible stored
//! `(status, status_reason)` columns.
//!
//! `Status::Ready` is retired as a persisted status; `derive_status` never
//! emits `Status::Ready`.

use crate::model::{Intent, LedgerState, ObjectPlanes, ObservedConfidence, ObservedState, Status};

/// The facts a derived status is projected from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusFacts<'a> {
    /// The three-plane state after the mutation.
    pub planes: &'a ObjectPlanes,
    /// The stored status before this write (used to detect unblock from
    /// `blocked` and to preserve `current_reason` when status is unchanged).
    pub current: Status,
    /// The stored reason before this write.
    pub current_reason: &'a str,
    /// An explicit transition reason supplied by this write, if any.
    pub requested_reason: Option<&'a str>,
    /// Blockers in state `open`.
    pub open_blockers: usize,
}

/// Pure status projection from the three orthogonal planes plus open-blocker
/// count (ADR-0001 §2.2). Never returns `Status::Ready`.
///
/// Priority order:
/// 1. `ledger_state IN ('claiming', 'restoring')` -> `cleaning`
/// 2. `ledger_state == 'quarantined'` -> `quarantined`
/// 3. `ledger_state == 'disposed'` -> `cleaned`
/// 4. `ledger_state == 'abandoned'` -> `gone`
/// 5. `intent == 'pinned'` -> `keep`
/// 6. `observed_state == 'absent' && observed_confidence == 'verified'` -> `gone`
/// 7. `open_blockers > 0` -> `blocked`
/// 8. Otherwise -> `active`
#[must_use]
pub const fn derive_status_only(planes: &ObjectPlanes, open_blockers: usize) -> Status {
    match planes.ledger_state {
        LedgerState::Claiming | LedgerState::Restoring => Status::Cleaning,
        LedgerState::Quarantined => Status::Quarantined,
        LedgerState::Disposed => Status::Cleaned,
        LedgerState::Abandoned => Status::Gone,
        LedgerState::None => match planes.intent {
            Intent::Pinned => Status::Keep,
            Intent::Ephemeral => {
                if matches!(
                    (planes.observed_state, planes.observed_confidence),
                    (ObservedState::Absent, Some(ObservedConfidence::Verified))
                ) {
                    Status::Gone
                } else if open_blockers > 0 {
                    Status::Blocked
                } else {
                    Status::Active
                }
            }
        },
    }
}

/// Derive `(status, status_reason)` from `facts` (ADR-0001 §2.2).
///
/// Rules:
/// - Status is always [`derive_status_only`]`(facts.planes, facts.open_blockers)`.
/// - `blocked` always reports `"{n} open blocker(s)"` tracking the live count.
/// - Transitioning from `blocked` to `active` without an explicit requested
///   reason reports `"no open blockers"`.
/// - When an explicit `requested_reason` is given (and status is not `blocked`),
///   that reason is used.
/// - Otherwise, when status is unchanged, `current_reason` is preserved; when
///   entering `gone` via verified absence without a requested reason,
///   `planes.observed_reason` is used if non-empty before falling back to
///   `current_reason`.
#[must_use]
pub fn derive_status(facts: &StatusFacts<'_>) -> (Status, String) {
    let status = derive_status_only(facts.planes, facts.open_blockers);
    let reason = if status == Status::Blocked {
        let n = facts.open_blockers;
        let plural = if n == 1 { "" } else { "s" };
        format!("{n} open blocker{plural}")
    } else if let Some(req) = facts.requested_reason {
        req.to_owned()
    } else if status == Status::Active && facts.current == Status::Blocked {
        "no open blockers".to_owned()
    } else if status == facts.current {
        facts.current_reason.to_owned()
    } else if status == Status::Gone
        && facts.planes.ledger_state == LedgerState::None
        && let Some(obs) = facts
            .planes
            .observed_reason
            .as_deref()
            .filter(|s| !s.is_empty())
    {
        obs.to_owned()
    } else {
        facts.current_reason.to_owned()
    };
    (status, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_planes() -> ObjectPlanes {
        ObjectPlanes::ephemeral_unknown()
    }

    #[test]
    fn priority_order_matches_adr_0001_section_2_2() {
        // 1. claiming / restoring outrank everything (including pinned, verified absent, blockers)
        for ls in [LedgerState::Claiming, LedgerState::Restoring] {
            let p = ObjectPlanes {
                intent: Intent::Pinned,
                observed_state: ObservedState::Absent,
                observed_confidence: Some(ObservedConfidence::Verified),
                ledger_state: ls,
                ..base_planes()
            };
            assert_eq!(derive_status_only(&p, 3), Status::Cleaning);
        }

        // 2. quarantined outranks pinned, verified absent, blockers
        let p = ObjectPlanes {
            intent: Intent::Pinned,
            observed_state: ObservedState::Absent,
            observed_confidence: Some(ObservedConfidence::Verified),
            ledger_state: LedgerState::Quarantined,
            ..base_planes()
        };
        assert_eq!(derive_status_only(&p, 2), Status::Quarantined);

        // 3. disposed outranks pinned, verified absent, blockers
        let p = ObjectPlanes {
            intent: Intent::Pinned,
            observed_state: ObservedState::Unknown,
            observed_confidence: None,
            ledger_state: LedgerState::Disposed,
            ..base_planes()
        };
        assert_eq!(derive_status_only(&p, 2), Status::Cleaned);

        // 4. abandoned projects to gone while keeping observed unknown
        let p = ObjectPlanes {
            intent: Intent::Pinned,
            observed_state: ObservedState::Unknown,
            observed_confidence: None,
            ledger_state: LedgerState::Abandoned,
            ..base_planes()
        };
        assert_eq!(derive_status_only(&p, 2), Status::Gone);

        // 5. pinned outranks verified absent and open blockers
        let p = ObjectPlanes {
            intent: Intent::Pinned,
            observed_state: ObservedState::Absent,
            observed_confidence: Some(ObservedConfidence::Verified),
            ledger_state: LedgerState::None,
            ..base_planes()
        };
        assert_eq!(derive_status_only(&p, 2), Status::Keep);

        // 6. verified absent (ephemeral, ledger none) -> gone, outranking blockers
        let p = ObjectPlanes {
            intent: Intent::Ephemeral,
            observed_state: ObservedState::Absent,
            observed_confidence: Some(ObservedConfidence::Verified),
            ledger_state: LedgerState::None,
            ..base_planes()
        };
        assert_eq!(derive_status_only(&p, 2), Status::Gone);

        // Unverified absent does NOT project to gone or cleaned!
        let p = ObjectPlanes {
            intent: Intent::Ephemeral,
            observed_state: ObservedState::Absent,
            observed_confidence: Some(ObservedConfidence::Unverified),
            ledger_state: LedgerState::None,
            ..base_planes()
        };
        assert_eq!(derive_status_only(&p, 1), Status::Blocked);
        assert_eq!(derive_status_only(&p, 0), Status::Active);

        // 7 & 8. blockers vs active
        let p = base_planes();
        assert_eq!(derive_status_only(&p, 2), Status::Blocked);
        assert_eq!(derive_status_only(&p, 0), Status::Active);
    }

    #[test]
    fn derive_status_never_emits_ready_and_tracks_reasons() {
        let p = base_planes();
        // Historical current == Ready normalizes to Active/Blocked.
        assert_eq!(
            derive_status(&StatusFacts {
                planes: &p,
                current: Status::Ready,
                current_reason: "legacy ready",
                requested_reason: None,
                open_blockers: 0,
            }),
            (Status::Active, "legacy ready".into())
        );
        assert_eq!(
            derive_status(&StatusFacts {
                planes: &p,
                current: Status::Ready,
                current_reason: "legacy ready",
                requested_reason: None,
                open_blockers: 1,
            }),
            (Status::Blocked, "1 open blocker".into())
        );

        // Resolving last blocker emits "no open blockers".
        assert_eq!(
            derive_status(&StatusFacts {
                planes: &p,
                current: Status::Blocked,
                current_reason: "1 open blocker",
                requested_reason: None,
                open_blockers: 0,
            }),
            (Status::Active, "no open blockers".into())
        );

        // Unchanged non-blocked status preserves current_reason when requested_reason is None.
        assert_eq!(
            derive_status(&StatusFacts {
                planes: &p,
                current: Status::Active,
                current_reason: "old",
                requested_reason: None,
                open_blockers: 0,
            }),
            (Status::Active, "old".into())
        );

        // Blocked always tracks the live open-blocker count even if requested_reason is given.
        assert_eq!(
            derive_status(&StatusFacts {
                planes: &p,
                current: Status::Keep,
                current_reason: "pinned",
                requested_reason: Some("unpinned"),
                open_blockers: 3,
            }),
            (Status::Blocked, "3 open blockers".into())
        );

        // Verified absent uses observed_reason when requested_reason is None and transitioning.
        let gone_planes = ObjectPlanes {
            observed_state: ObservedState::Absent,
            observed_confidence: Some(ObservedConfidence::Verified),
            observed_reason: Some("found missing by doctor".into()),
            ..base_planes()
        };
        assert_eq!(
            derive_status(&StatusFacts {
                planes: &gone_planes,
                current: Status::Active,
                current_reason: "registered",
                requested_reason: None,
                open_blockers: 0,
            }),
            (Status::Gone, "found missing by doctor".into())
        );
    }
}
