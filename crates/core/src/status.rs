//! `derive_status` (design §3.5, FR-OBJ-4a): the one function that turns
//! facts into a stored status. Writers, `doctor`, and `clean` all call it,
//! so stored and recomputed status cannot drift by construction.

use crate::model::Status;

/// The facts a status is derived from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusFacts<'a> {
    /// The stored status before this write.
    pub current: Status,
    /// The stored reason before this write.
    pub current_reason: &'a str,
    /// A status an explicit action asks for (`keep`, `active`, `cleaned`).
    pub requested: Option<Status>,
    /// Why the action asks for it.
    pub requested_reason: &'a str,
    /// Blockers in state `open`.
    pub open_blockers: usize,
}

/// Derive `(status, reason)` from `facts`.
///
/// Rules, in order:
/// 1. The base is the requested status, else the current one.
/// 2. A base outside the live set (`keep`, `cleaning`, `quarantined`,
///    `cleaned`, `gone`) is kept: blockers do not move a pinned or finished
///    object.
/// 3. Otherwise open blockers give `blocked`; with none, `blocked` falls
///    back to `active`, and `active`/`ready` stay as they are.
/// 4. When nothing changed and nothing was requested, the stored reason is
///    kept, because no new fact set the status. `blocked` is the exception:
///    its reason is the open-blocker count, so it always tracks the facts.
#[must_use]
pub fn derive_status(facts: &StatusFacts<'_>) -> (Status, String) {
    let base = facts.requested.unwrap_or(facts.current);
    let live = matches!(base, Status::Active | Status::Blocked | Status::Ready);
    let (status, reason) = if !live {
        (base, facts.requested_reason.to_owned())
    } else if facts.open_blockers > 0 {
        let n = facts.open_blockers;
        let plural = if n == 1 { "" } else { "s" };
        (Status::Blocked, format!("{n} open blocker{plural}"))
    } else if base == Status::Blocked {
        (Status::Active, "no open blockers".to_owned())
    } else {
        (base, facts.requested_reason.to_owned())
    };
    if facts.requested.is_none() && status == facts.current && status != Status::Blocked {
        return (status, facts.current_reason.to_owned());
    }
    (status, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(current: Status, requested: Option<Status>, open: usize) -> StatusFacts<'static> {
        StatusFacts {
            current,
            current_reason: "old",
            requested,
            requested_reason: "new",
            open_blockers: open,
        }
    }

    #[test]
    fn open_blockers_block_a_live_object() {
        assert_eq!(
            derive_status(&facts(Status::Active, None, 2)),
            (Status::Blocked, "2 open blockers".into())
        );
        assert_eq!(
            derive_status(&facts(Status::Ready, None, 1)),
            (Status::Blocked, "1 open blocker".into())
        );
    }

    #[test]
    fn blocked_reason_tracks_the_count() {
        assert_eq!(
            derive_status(&facts(Status::Blocked, None, 3)),
            (Status::Blocked, "3 open blockers".into())
        );
    }

    #[test]
    fn resolving_the_last_blocker_returns_to_active() {
        assert_eq!(
            derive_status(&facts(Status::Blocked, None, 0)),
            (Status::Active, "no open blockers".into())
        );
    }

    #[test]
    fn unchanged_status_keeps_its_reason() {
        assert_eq!(
            derive_status(&facts(Status::Active, None, 0)),
            (Status::Active, "old".into())
        );
        assert_eq!(
            derive_status(&facts(Status::Cleaned, None, 3)),
            (Status::Cleaned, "old".into())
        );
    }

    #[test]
    fn keep_ignores_blockers_and_unpinning_rederives() {
        assert_eq!(
            derive_status(&facts(Status::Blocked, Some(Status::Keep), 1)),
            (Status::Keep, "new".into())
        );
        assert_eq!(
            derive_status(&facts(Status::Keep, Some(Status::Active), 1)),
            (Status::Blocked, "1 open blocker".into())
        );
        assert_eq!(
            derive_status(&facts(Status::Keep, Some(Status::Active), 0)),
            (Status::Active, "new".into())
        );
    }

    #[test]
    fn finished_statuses_are_sticky() {
        for s in [
            Status::Cleaning,
            Status::Quarantined,
            Status::Cleaned,
            Status::Gone,
        ] {
            assert_eq!(derive_status(&facts(s, None, 1)).0, s);
        }
        assert_eq!(
            derive_status(&facts(Status::Blocked, Some(Status::Cleaned), 1)),
            (Status::Cleaned, "new".into())
        );
    }
}
