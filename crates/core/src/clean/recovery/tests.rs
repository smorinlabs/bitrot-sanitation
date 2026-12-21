//! P05-TS10 (decision level) and P05-TS26 (the rule): one case per
//! sub-outcome of each cell of the four tables of design §8.3, each named
//! after the row it checks. Evidence and repository facts are left
//! ungathered where the row says no path or repository is read.

use super::*;

const O: ObjectId = ObjectId(9);

fn facts(status: Status) -> Facts {
    let ledger_state = match status {
        Status::Cleaning => LedgerState::Claiming,
        Status::Quarantined => LedgerState::Quarantined,
        Status::Cleaned => LedgerState::Disposed,
        _ => LedgerState::None,
    };
    Facts {
        object: O,
        status,
        ledger_state,
        lock_free: true,
        claim: None,
        row: None,
        held_backup_refs: BackupRefFacts::default(),
        restore_kind: None,
        evidence: None,
        worktree_listed: None,
        backup_ref: None,
        remote_branch_exists: None,
        located: None,
        target_presence: None,
        backup_restore_state: None,
    }
}

fn claim(kind: ClaimKind) -> ClaimFacts {
    ClaimFacts {
        leader: O,
        kind: Some(kind),
        effect_started: false,
        has_backup_ref: kind == ClaimKind::LocalBranch,
    }
}

fn row(state: RowState) -> RowFacts {
    RowFacts {
        state,
        capture_started: false,
        verified: false,
        destroy_started: false,
        restore_started: false,
    }
}

const QUARANTINE: ClaimKind = ClaimKind::Capture { hard: false };
const HARD: ClaimKind = ClaimKind::Capture { hard: true };

fn capture_claim(kind: ClaimKind, r: RowFacts) -> Facts {
    Facts {
        claim: Some(claim(kind)),
        row: Some(r),
        ..facts(Status::Cleaning)
    }
}

fn started() -> RowFacts {
    RowFacts {
        capture_started: true,
        ..row(RowState::Pending)
    }
}

fn verified() -> RowFacts {
    RowFacts {
        verified: true,
        ..started()
    }
}

fn destroying() -> RowFacts {
    RowFacts {
        destroy_started: true,
        ..verified()
    }
}

fn with_evidence(mut f: Facts, e: Evidence) -> Facts {
    f.evidence = Some(e);
    f
}

fn gone() -> Evidence {
    Evidence::Unavailable("area.json holds another area ID".to_owned())
}

fn act(f: &Facts) -> Action {
    match decide(f) {
        Decision::Act(a) => a,
        Decision::Need(p) => panic!("needs {p:?} for {f:?}"),
    }
}

/// Normal recovery under `--assume-lost`: the decision, then the failure
/// fallback when the attempt failed.
fn outcome(f: &Facts, attempt_failed: bool) -> Action {
    let a = act(f);
    if attempt_failed {
        a.on_failure().unwrap_or(a)
    } else {
        a
    }
}

const PRIOR: ReleaseTo = ReleaseTo::Prior;

// ---- The order: lock, leader, tables ----

/// "Lock first": a held lock is a live operation; nothing changes, and
/// `--assume-lost` refuses with `BROT508`.
#[test]
fn ts10_lock_held_reports_a_live_operation() {
    let mut f = capture_claim(QUARANTINE, row(RowState::Pending));
    f.lock_free = false;
    assert_eq!(decide(&f), Decision::Act(Action::LockHeld));
    assert_eq!(assume_lost(Action::LockHeld), AssumeLost::LockHeld);
}

/// "A member's own claim row is never recovered alone"; `--assume-lost`
/// on a member refuses with `BROT503` naming the leader.
#[test]
fn ts10_a_member_is_recovered_only_through_its_leader() {
    let mut c = claim(ClaimKind::MarkOrClose);
    c.leader = ObjectId(3);
    let f = Facts {
        claim: Some(c),
        ..facts(Status::Cleaning)
    };
    assert_eq!(act(&f), Action::NotLeader(ObjectId(3)));
    assert_eq!(assume_lost(act(&f)), AssumeLost::NotLeader(ObjectId(3)));
}

#[test]
fn ts10_objects_with_nothing_recorded_need_nothing() {
    for s in [
        Status::Active,
        Status::Blocked,
        Status::Ready,
        Status::Keep,
        Status::Cleaned,
        Status::Gone,
    ] {
        assert_eq!(act(&facts(s)), Action::Nothing, "{s}");
        assert_eq!(
            assume_lost(act(&facts(s))),
            AssumeLost::NormalRecoveryApplies
        );
    }
}

// ---- Missing rows ----

/// Missing rows, row 1: "`cleaning`, claim row missing, `pending` row
/// present: apply the capture table; release ends as `active` with
/// `needs_validation`, reason `cleaning without a claim row`".
#[test]
fn ts10_missing_claim_row_applies_the_capture_table_without_a_prior_status() {
    let nv = ReleaseTo::NeedsValidation(NO_CLAIM_ROW);
    let base = Facts {
        row: Some(row(RowState::Pending)),
        ..facts(Status::Cleaning)
    };
    assert_eq!(act(&base), Action::Release { to: nv });
    let moved = Facts {
        row: Some(started()),
        ..base.clone()
    };
    assert_eq!(
        act(&with_evidence(moved.clone(), Evidence::ItemPresent)),
        Action::MoveBackThenRelease { to: nv }
    );
    assert_eq!(
        act(&with_evidence(moved, Evidence::Absent)),
        Action::Release { to: nv }
    );
    let v = Facts {
        row: Some(verified()),
        ..base
    };
    assert_eq!(
        act(&v),
        Action::FinishQuarantined {
            hard_not_started: false
        }
    );
}

/// Missing rows, row 2: "claim row present, `pending` row missing (a
/// `quarantine` or `hard` claim): end as `active` with `needs_validation`,
/// reason `claim without its quarantine row`; report every attempt
/// directory".
#[test]
fn ts10_missing_pending_row_ends_needing_validation_and_reports_attempt_dirs() {
    for kind in [QUARANTINE, HARD] {
        let f = Facts {
            claim: Some(claim(kind)),
            ..facts(Status::Cleaning)
        };
        assert_eq!(
            act(&f),
            Action::EndNeedsValidation {
                reason: NO_QUARANTINE_ROW,
                report_attempt_dirs: true
            }
        );
    }
}

/// Missing rows, row 3: "`cleaning`, both missing: end as `active` with
/// `needs_validation`, reason `cleaning without a claim row`".
#[test]
fn ts10_both_rows_missing_ends_needing_validation() {
    assert_eq!(
        act(&facts(Status::Cleaning)),
        Action::EndNeedsValidation {
            reason: NO_CLAIM_ROW,
            report_attempt_dirs: false
        }
    );
}

// ---- Captures ----

/// Captures, row 1: "no `capture_started_at`: row `abandoned`; release. No
/// path is read" (decided with no evidence gathered).
#[test]
fn ts10_capture_never_started_releases_without_reading_a_path() {
    for kind in [QUARANTINE, HARD] {
        let f = capture_claim(kind, row(RowState::Pending));
        assert_eq!(decide(&f), Decision::Act(Action::Release { to: PRIOR }));
    }
}

/// Captures, row 2 needs the identity check first.
#[test]
fn ts10_capture_started_reads_the_evidence_first() {
    assert_eq!(
        decide(&capture_claim(QUARANTINE, started())),
        Decision::Need(Probe::Evidence)
    );
}

/// Captures, row 2, "Evidence unavailable: no change"; `--assume-lost`
/// applies (state 1).
#[test]
fn ts10_ts26_capture_started_evidence_unavailable_is_reported() {
    let f = with_evidence(capture_claim(QUARANTINE, started()), gone());
    assert_eq!(act(&f), Action::Report(Stuck::EvidenceUnavailable));
    assert_eq!(
        assume_lost(outcome(&f, false)),
        AssumeLost::Applies(Stuck::EvidenceUnavailable)
    );
}

/// Captures, row 2, "the item is in the row's attempt directory: move
/// back; row `abandoned`; release". Without a failed attempt
/// `--assume-lost` refuses: normal recovery applies.
#[test]
fn ts10_capture_started_item_present_moves_back_and_releases() {
    let f = with_evidence(capture_claim(QUARANTINE, started()), Evidence::ItemPresent);
    assert_eq!(act(&f), Action::MoveBackThenRelease { to: PRIOR });
    assert_eq!(
        assume_lost(outcome(&f, false)),
        AssumeLost::NormalRecoveryApplies
    );
}

/// Captures, row 2, "if the move back fails: no change, both paths
/// reported; ended by `object restore`, a later `--fix`, or
/// `--assume-lost`" (state 3).
#[test]
fn ts10_ts26_a_move_back_that_fails_is_reported_and_assume_lost_applies() {
    let f = with_evidence(capture_claim(QUARANTINE, started()), Evidence::ItemPresent);
    assert_eq!(outcome(&f, true), Action::Report(Stuck::CannotMoveBack));
    assert_eq!(
        assume_lost(outcome(&f, true)),
        AssumeLost::Applies(Stuck::CannotMoveBack)
    );
}

/// Captures, row 2, "the item is not in the attempt directory, or that
/// directory is absent in an available area: row `abandoned`; release".
#[test]
fn ts10_capture_started_item_absent_releases() {
    for e in [Evidence::Absent, Evidence::RecordOnly] {
        let f = with_evidence(capture_claim(QUARANTINE, started()), e);
        assert_eq!(act(&f), Action::Release { to: PRIOR });
    }
}

/// Captures, row 3: "`verified_at`, no `destroy_started_at`: row `held`
/// with `moved_at`; finish as `quarantined`. For a `hard` claim the report
/// says the deletion did not start". Decided without the evidence.
#[test]
fn ts10_verified_capture_finishes_as_quarantined() {
    assert_eq!(
        decide(&capture_claim(QUARANTINE, verified())),
        Decision::Act(Action::FinishQuarantined {
            hard_not_started: false
        })
    );
    assert_eq!(
        decide(&capture_claim(HARD, verified())),
        Decision::Act(Action::FinishQuarantined {
            hard_not_started: true
        })
    );
}

/// Captures, row 4, "`destroy_started_at`: Evidence unavailable: no
/// change" (state 1).
#[test]
fn ts10_ts26_started_deletion_with_evidence_unavailable_is_reported() {
    let f = capture_claim(HARD, destroying());
    assert_eq!(decide(&f), Decision::Need(Probe::Evidence));
    let f = with_evidence(f, gone());
    assert_eq!(act(&f), Action::Report(Stuck::EvidenceUnavailable));
    assert_eq!(
        assume_lost(act(&f)),
        AssumeLost::Applies(Stuck::EvidenceUnavailable)
    );
}

/// Captures, row 4, "Otherwise delete what is left, row `purged`; finish as
/// `cleaned`, whatever now exists at the original path".
#[test]
fn ts10_started_deletion_is_finished() {
    for e in [
        Evidence::ItemPresent,
        Evidence::RecordOnly,
        Evidence::Absent,
    ] {
        let f = with_evidence(capture_claim(HARD, destroying()), e);
        assert_eq!(act(&f), Action::FinishCaptureDeletion);
        assert_eq!(assume_lost(act(&f)), AssumeLost::NormalRecoveryApplies);
    }
}

/// Captures, row 4, "If the deletion fails again: finish as `quarantined`
/// with the row `held`, as step 10c does": a change, so `--assume-lost`
/// does not apply.
#[test]
fn ts10_a_capture_deletion_that_fails_again_finishes_as_quarantined() {
    let f = with_evidence(capture_claim(HARD, destroying()), Evidence::ItemPresent);
    assert_eq!(
        outcome(&f, true),
        Action::FinishQuarantinedAfterFailedDeletion
    );
    assert_eq!(
        assume_lost(outcome(&f, true)),
        AssumeLost::NormalRecoveryApplies
    );
}

// ---- Other claims ----

fn other_claim(kind: ClaimKind, effect_started: bool) -> Facts {
    let mut c = claim(kind);
    c.effect_started = effect_started;
    Facts {
        claim: Some(c),
        ..facts(Status::Cleaning)
    }
}

/// Other claims, worktree row 1: "no `effect_started_at`: release"; the
/// repository is not read (also when it is unreadable: the last row).
#[test]
fn ts10_worktree_without_marker_releases_without_the_repository() {
    let mut f = other_claim(ClaimKind::Worktree, false);
    assert_eq!(decide(&f), Decision::Act(Action::Release { to: PRIOR }));
    f.worktree_listed = Some(RepoProbe::Unreadable);
    assert_eq!(act(&f), Action::Release { to: PRIOR });
}

/// Other claims, worktree row 2: "`effect_started_at`; git no longer lists
/// the worktree: finish as `cleaned`".
#[test]
fn ts10_worktree_started_and_unlisted_finishes_as_cleaned() {
    let mut f = other_claim(ClaimKind::Worktree, true);
    assert_eq!(decide(&f), Decision::Need(Probe::WorktreeListed));
    f.worktree_listed = Some(RepoProbe::No);
    assert_eq!(act(&f), Action::FinishCleaned);
}

/// Other claims, worktree row 3: "`effect_started_at`; git still lists
/// the worktree: not released; no change; ended by a later `--fix` or by
/// `--assume-lost`" (state 5).
#[test]
fn ts10_ts26_worktree_started_and_still_listed_is_not_released() {
    let mut f = other_claim(ClaimKind::Worktree, true);
    f.worktree_listed = Some(RepoProbe::Yes);
    assert_eq!(act(&f), Action::Report(Stuck::WorktreeStillListed));
    assert_eq!(
        assume_lost(act(&f)),
        AssumeLost::Applies(Stuck::WorktreeStillListed)
    );
}

/// Other claims, last row, for a worktree with `effect_started_at`: "the
/// repository cannot be read: reported; no change; `--assume-lost`"
/// (state 6).
#[test]
fn ts10_ts26_worktree_started_in_an_unreadable_repository_is_reported() {
    let mut f = other_claim(ClaimKind::Worktree, true);
    f.worktree_listed = Some(RepoProbe::Unreadable);
    assert_eq!(act(&f), Action::Report(Stuck::RepositoryUnreadable));
    assert_eq!(
        assume_lost(act(&f)),
        AssumeLost::Applies(Stuck::RepositoryUnreadable)
    );
}

/// Other claims, `trash` row 1: "no `effect_started_at`: release".
#[test]
fn ts10_trash_without_marker_releases() {
    assert_eq!(
        decide(&other_claim(ClaimKind::Trash, false)),
        Decision::Act(Action::Release { to: PRIOR })
    );
}

/// Other claims, `trash` row 2: "`effect_started_at`; `locate` returns
/// `Gone`: finish as `cleaned`".
#[test]
fn ts10_trash_started_and_gone_finishes_as_cleaned() {
    let mut f = other_claim(ClaimKind::Trash, true);
    assert_eq!(decide(&f), Decision::Need(Probe::Locate));
    f.located = Some(Located::Gone);
    assert_eq!(act(&f), Action::FinishCleaned);
}

/// Other claims, `trash` row 3: "`effect_started_at`; otherwise: end as
/// `active` with `needs_validation`, reason `trash was started`".
#[test]
fn ts10_trash_started_and_present_ends_needing_validation() {
    let mut f = other_claim(ClaimKind::Trash, true);
    f.located = Some(Located::NotGone);
    assert_eq!(
        act(&f),
        Action::EndNeedsValidation {
            reason: TRASH_STARTED,
            report_attempt_dirs: false
        }
    );
}

/// Other claims, local `branch` row 1: "the claim's `backup_ref` exists:
/// finish as `cleaned`, whatever `refs/heads/<name>` is now".
#[test]
fn ts10_branch_with_its_backup_ref_finishes_as_cleaned() {
    let mut f = other_claim(ClaimKind::LocalBranch, false);
    assert_eq!(decide(&f), Decision::Need(Probe::BackupRef));
    f.backup_ref = Some(RepoProbe::Yes);
    assert_eq!(act(&f), Action::FinishCleaned);
}

/// Other claims, local `branch` row 2: "no such ref: release".
#[test]
fn ts10_branch_without_its_backup_ref_releases() {
    let mut f = other_claim(ClaimKind::LocalBranch, false);
    f.backup_ref = Some(RepoProbe::No);
    assert_eq!(act(&f), Action::Release { to: PRIOR });
}

/// Other claims, last row, for a local branch: "the repository cannot be
/// read: reported; no change; `--assume-lost`" (state 6).
#[test]
fn ts10_ts26_branch_in_an_unreadable_repository_is_reported() {
    let mut f = other_claim(ClaimKind::LocalBranch, false);
    f.backup_ref = Some(RepoProbe::Unreadable);
    assert_eq!(act(&f), Action::Report(Stuck::RepositoryUnreadable));
    assert_eq!(
        assume_lost(act(&f)),
        AssumeLost::Applies(Stuck::RepositoryUnreadable)
    );
}

/// Other claims, `pr`, `custom` row: "release".
#[test]
fn ts10_pr_and_custom_claims_release() {
    for started in [false, true] {
        assert_eq!(
            decide(&other_claim(ClaimKind::MarkOrClose, started)),
            Decision::Act(Action::Release { to: PRIOR })
        );
    }
}

// ---- Rows in held ----

fn held_row(r: RowFacts) -> Facts {
    Facts {
        row: Some(r),
        ..facts(Status::Quarantined)
    }
}

fn plain_held() -> RowFacts {
    RowFacts {
        state: RowState::Held,
        ..verified()
    }
}

/// Held, every row reads the evidence first.
#[test]
fn ts10_held_rows_read_the_evidence_first() {
    assert_eq!(
        decide(&held_row(plain_held())),
        Decision::Need(Probe::Evidence)
    );
}

/// Held, row 1: "no marker; the item is in its attempt directory: no
/// change". Not reported, so `--assume-lost` refuses (`BROT503`, "a
/// healthy `held` row").
#[test]
fn ts10_ts26_a_healthy_held_row_is_left_and_assume_lost_refuses() {
    let f = with_evidence(held_row(plain_held()), Evidence::ItemPresent);
    assert_eq!(act(&f), Action::Nothing);
    assert_eq!(assume_lost(act(&f)), AssumeLost::NormalRecoveryApplies);
}

/// Held, row 2: "no marker; evidence unavailable: reported; no change;
/// ended by `--assume-lost`" (state 1).
#[test]
fn ts10_ts26_held_row_with_evidence_unavailable_is_reported() {
    let f = with_evidence(held_row(plain_held()), gone());
    assert_eq!(act(&f), Action::Report(Stuck::EvidenceUnavailable));
    assert_eq!(
        assume_lost(act(&f)),
        AssumeLost::Applies(Stuck::EvidenceUnavailable)
    );
}

/// Held, row 3: "no marker; the item is not in its attempt directory
/// (available area): reported prominently; no change; never `active`;
/// ended by `--assume-lost`" (state 2).
#[test]
fn ts10_ts26_held_row_whose_item_is_missing_is_reported() {
    for e in [Evidence::Absent, Evidence::RecordOnly] {
        let f = with_evidence(held_row(plain_held()), e);
        assert_eq!(act(&f), Action::Report(Stuck::HeldItemMissing));
        assert_eq!(
            assume_lost(act(&f)),
            AssumeLost::Applies(Stuck::HeldItemMissing)
        );
    }
}

fn held_destroying() -> RowFacts {
    RowFacts {
        destroy_started: true,
        ..plain_held()
    }
}

/// Held, row 4, "`destroy_started_at`: Evidence unavailable: no change"
/// (state 1).
#[test]
fn ts10_ts26_held_deletion_with_evidence_unavailable_is_reported() {
    let f = with_evidence(held_row(held_destroying()), gone());
    assert_eq!(act(&f), Action::Report(Stuck::EvidenceUnavailable));
    assert_eq!(
        assume_lost(act(&f)),
        AssumeLost::Applies(Stuck::EvidenceUnavailable)
    );
}

/// Held, row 4, "Otherwise finish the deletion; row `purged`; object
/// `cleaned` unless a registration arrived after `moved_at`".
#[test]
fn ts10_held_deletion_is_finished() {
    for e in [
        Evidence::ItemPresent,
        Evidence::RecordOnly,
        Evidence::Absent,
    ] {
        let f = with_evidence(held_row(held_destroying()), e);
        assert_eq!(act(&f), Action::FinishHeldPurge);
        assert_eq!(assume_lost(act(&f)), AssumeLost::NormalRecoveryApplies);
    }
}

/// Held, row 4, "If the deletion fails again, the row stays `held` and is
/// reported" (state 4).
#[test]
fn ts10_ts26_a_held_deletion_that_fails_again_is_reported() {
    let f = with_evidence(held_row(held_destroying()), Evidence::ItemPresent);
    assert_eq!(outcome(&f, true), Action::Report(Stuck::DeletionRemainder));
    assert_eq!(
        assume_lost(outcome(&f, true)),
        AssumeLost::Applies(Stuck::DeletionRemainder)
    );
}

fn held_restoring() -> RowFacts {
    RowFacts {
        restore_started: true,
        ..plain_held()
    }
}

/// Held, row 5, "`restore_started_at`: Evidence unavailable: no change"
/// (state 1).
#[test]
fn ts10_ts26_held_restore_with_evidence_unavailable_is_reported() {
    let f = with_evidence(held_row(held_restoring()), gone());
    assert_eq!(act(&f), Action::Report(Stuck::EvidenceUnavailable));
    assert_eq!(
        assume_lost(act(&f)),
        AssumeLost::Applies(Stuck::EvidenceUnavailable)
    );
}

/// Held, row 5, "The item is in its attempt directory: nothing was
/// restored; clear `restore_started_at`; the row stays `held`".
#[test]
fn ts10_held_restore_not_renamed_clears_the_marker() {
    let f = with_evidence(held_row(held_restoring()), Evidence::ItemPresent);
    assert_eq!(act(&f), Action::ClearRestoreMarker);
}

/// Held, row 5, "The item is not there: the rename completed; row
/// `restored`, object `active` re-derived, `restore` action".
#[test]
fn ts10_held_restore_renamed_completes_the_restore() {
    for e in [Evidence::Absent, Evidence::RecordOnly] {
        let f = with_evidence(held_row(held_restoring()), e);
        assert_eq!(act(&f), Action::CompleteRestore);
    }
}

// ---- Combinations no table lists: reported, nothing changed ----

#[test]
fn ts10_unlisted_combinations_change_nothing() {
    let cases = [
        // A plan that takes no claim (cloud, remote branch).
        Facts {
            claim: Some(ClaimFacts {
                kind: None,
                ..claim(ClaimKind::MarkOrClose)
            }),
            ..facts(Status::Cleaning)
        },
        // A pending row beside a claim that captures nothing.
        Facts {
            claim: Some(claim(ClaimKind::Worktree)),
            row: Some(row(RowState::Pending)),
            ..facts(Status::Cleaning)
        },
        // A held row on a cleaning object.
        Facts {
            row: Some(plain_held()),
            ..facts(Status::Cleaning)
        },
        // A quarantined object without its held row.
        facts(Status::Quarantined),
        // A claim on an object that is not cleaning.
        Facts {
            claim: Some(claim(ClaimKind::MarkOrClose)),
            ..facts(Status::Active)
        },
        // A branch claim with no planned backup ref.
        Facts {
            claim: Some(ClaimFacts {
                has_backup_ref: false,
                ..claim(ClaimKind::LocalBranch)
            }),
            ..facts(Status::Cleaning)
        },
        // A pending row with restore_started_at.
        capture_claim(
            QUARANTINE,
            RowFacts {
                restore_started: true,
                ..started()
            },
        ),
        // A held row with both a deletion and a restore started.
        held_row(RowFacts {
            restore_started: true,
            ..held_destroying()
        }),
    ];
    for f in &cases {
        let a = act(f);
        let Action::Anomaly(why) = a else {
            panic!("{f:?}: {a:?}");
        };
        assert!(a.changes_nothing());
        assert_eq!(assume_lost(a), AssumeLost::AppliesToAnomaly(why));
    }
}

#[test]
fn claim_kinds_follow_the_type_and_mode() {
    use crate::config::DeleteMode as M;
    assert_eq!(
        claim_kind("file", Some(M::Quarantine), false),
        Some(QUARANTINE)
    );
    assert_eq!(claim_kind("directory", Some(M::Hard), false), Some(HARD));
    assert_eq!(
        claim_kind("file", Some(M::Trash), false),
        Some(ClaimKind::Trash)
    );
    assert_eq!(claim_kind("file", None, false), None);
    assert_eq!(
        claim_kind("worktree", None, false),
        Some(ClaimKind::Worktree)
    );
    assert_eq!(
        claim_kind("worktree", Some(M::Hard), false),
        Some(ClaimKind::Worktree)
    );
    assert_eq!(
        claim_kind("worktree", Some(M::Archive), false),
        Some(ClaimKind::WorktreeArchive)
    );
    assert_eq!(
        claim_kind("branch", None, false),
        Some(ClaimKind::LocalBranch)
    );
    assert_eq!(
        claim_kind("branch", Some(M::BackupRef), false),
        Some(ClaimKind::LocalBranch)
    );
    assert_eq!(
        claim_kind("branch", Some(M::Hard), false),
        Some(ClaimKind::LocalBranchHard)
    );
    assert_eq!(claim_kind("branch", None, true), None);
    assert_eq!(claim_kind("branch", Some(M::Print), true), None);
    assert_eq!(
        claim_kind("branch", Some(M::BackupRef), true),
        Some(ClaimKind::RemoteBranch)
    );
    assert_eq!(
        claim_kind("branch", Some(M::Hard), true),
        Some(ClaimKind::RemoteBranchHard)
    );
    assert_eq!(claim_kind("pr", None, false), Some(ClaimKind::MarkOrClose));
    assert_eq!(
        claim_kind("pr", Some(M::Close), false),
        Some(ClaimKind::MarkOrClose)
    );
    assert_eq!(
        claim_kind("custom", None, false),
        Some(ClaimKind::MarkOrClose)
    );
    assert_eq!(claim_kind("cloud", None, false), None);
    assert_eq!(claim_kind("other", None, false), None);
}

/// Only a [`Action::Report`] or an [`Action::Anomaly`] lets
/// `--assume-lost` apply.
#[test]
fn ts26_only_a_report_lets_assume_lost_apply() {
    let all = [
        Action::LockHeld,
        Action::NotLeader(O),
        Action::Nothing,
        Action::Release { to: PRIOR },
        Action::MoveBackThenRelease { to: PRIOR },
        Action::FinishQuarantined {
            hard_not_started: true,
        },
        Action::FinishCaptureDeletion,
        Action::FinishQuarantinedAfterFailedDeletion,
        Action::FinishCleaned,
        Action::EndNeedsValidation {
            reason: TRASH_STARTED,
            report_attempt_dirs: false,
        },
        Action::FinishHeldPurge,
        Action::ClearRestoreMarker,
        Action::CompleteRestore,
    ];
    for a in all {
        assert!(!matches!(assume_lost(a), AssumeLost::Applies(_)), "{a:?}");
    }
}

/// P23: worktree `archive` claims release before `effect_started_at`, probe
/// `WorktreeListed` afterwards, and finish as `quarantined` once unlisted with
/// a verified archive row; local-branch `hard` claims release before
/// `effect_started_at` and probe `Locate` afterwards.
#[test]
fn p23_worktree_archive_and_local_branch_hard_recovery() {
    let mut wt = facts(Status::Cleaning);
    wt.claim = Some(ClaimFacts {
        leader: O,
        kind: Some(ClaimKind::WorktreeArchive),
        effect_started: false,
        has_backup_ref: true,
    });
    wt.row = Some(verified());
    assert_eq!(decide(&wt), Decision::Act(Action::Release { to: PRIOR }));

    wt.claim.as_mut().unwrap().effect_started = true;
    assert_eq!(decide(&wt), Decision::Need(Probe::WorktreeListed));
    wt.worktree_listed = Some(RepoProbe::Yes);
    assert_eq!(
        decide(&wt),
        Decision::Act(Action::Report(Stuck::WorktreeStillListed))
    );
    wt.worktree_listed = Some(RepoProbe::Unreadable);
    assert_eq!(
        decide(&wt),
        Decision::Act(Action::Report(Stuck::RepositoryUnreadable))
    );
    wt.worktree_listed = Some(RepoProbe::No);
    assert_eq!(
        decide(&wt),
        Decision::Act(Action::FinishQuarantined {
            hard_not_started: false
        })
    );
    wt.row = None;
    assert_eq!(
        decide(&wt),
        Decision::Act(Action::EndNeedsValidation {
            reason: NO_QUARANTINE_ROW,
            report_attempt_dirs: true,
        })
    );

    let mut br = facts(Status::Cleaning);
    br.claim = Some(ClaimFacts {
        leader: O,
        kind: Some(ClaimKind::LocalBranchHard),
        effect_started: false,
        has_backup_ref: false,
    });
    assert_eq!(decide(&br), Decision::Act(Action::Release { to: PRIOR }));
    br.claim.as_mut().unwrap().effect_started = true;
    assert_eq!(decide(&br), Decision::Need(Probe::Locate));
    br.located = Some(Located::Gone);
    assert_eq!(decide(&br), Decision::Act(Action::FinishCleaned));
    br.located = Some(Located::NotGone);
    assert_eq!(decide(&br), Decision::Act(Action::Release { to: PRIOR }));
}

/// P31-TS01: remote-branch `backup-ref` and `hard` claims release before
/// `effect_started_at`, probe `RemoteBranchExists` afterwards, finish as
/// `cleaned` when absent, release when still present, and report
/// `RepositoryUnreadable` when unreachable.
#[test]
fn p31_remote_branch_recovery() {
    for (kind, has_backup_ref) in [
        (ClaimKind::RemoteBranch, true),
        (ClaimKind::RemoteBranchHard, false),
    ] {
        let mut rb = facts(Status::Cleaning);
        rb.claim = Some(ClaimFacts {
            leader: O,
            kind: Some(kind),
            effect_started: false,
            has_backup_ref,
        });
        assert_eq!(decide(&rb), Decision::Act(Action::Release { to: PRIOR }));

        rb.claim.as_mut().unwrap().effect_started = true;
        assert_eq!(decide(&rb), Decision::Need(Probe::RemoteBranchExists));

        rb.remote_branch_exists = Some(RepoProbe::No);
        assert_eq!(decide(&rb), Decision::Act(Action::FinishCleaned));

        rb.remote_branch_exists = Some(RepoProbe::Yes);
        assert_eq!(decide(&rb), Decision::Act(Action::Release { to: PRIOR }));

        rb.remote_branch_exists = Some(RepoProbe::Unreadable);
        assert_eq!(
            decide(&rb),
            Decision::Act(Action::Report(Stuck::RepositoryUnreadable))
        );
    }
}

/// `LedgerState::Restoring` objects project `Status::Cleaning` with no claim
/// row and dispatch to per-variant `restoring()` BEFORE `cleaning()`.
#[test]
fn v16_restoring_ledger_state_dispatches_per_variant_before_cleaning() {
    // 1. FileOrDir restore
    let mut file_restore = facts(Status::Cleaning);
    file_restore.ledger_state = LedgerState::Restoring;
    file_restore.restore_kind = Some(RestoreKind::FileOrDir);
    file_restore.row = Some(held_restoring());

    assert_eq!(decide(&file_restore), Decision::Need(Probe::Evidence));
    let mut with_item = with_evidence(file_restore.clone(), Evidence::ItemPresent);
    assert_eq!(decide(&with_item), Decision::Need(Probe::TargetPresence));
    with_item.target_presence = Some(TargetPresence::Absent);
    assert_eq!(act(&with_item), Action::ClearRestoreMarker);
    // Partial/ambiguous: item still in quarantine AND target exists -> fail closed
    with_item.target_presence = Some(TargetPresence::Present);
    assert_eq!(act(&with_item), Action::Report(Stuck::InterruptedRestore));
    assert_eq!(
        assume_lost(act(&with_item)),
        AssumeLost::Applies(Stuck::InterruptedRestore)
    );
    // Complete: RecordOnly + TargetPresence::Present -> CompleteRestore
    let mut with_rec = with_evidence(file_restore.clone(), Evidence::RecordOnly);
    with_rec.target_presence = Some(TargetPresence::Present);
    assert_eq!(act(&with_rec), Action::CompleteRestore);
    // RecordOnly + Absent or Absent + Present -> fail closed
    with_rec.target_presence = Some(TargetPresence::Absent);
    assert_eq!(act(&with_rec), Action::Report(Stuck::InterruptedRestore));
    let mut with_abs = with_evidence(file_restore, Evidence::Absent);
    with_abs.target_presence = Some(TargetPresence::Present);
    assert_eq!(act(&with_abs), Action::Report(Stuck::InterruptedRestore));

    // 2. WorktreeArchive restore: never auto-finalizes on HEAD alone; rolls back
    // only when archive intact + target absent + worktree not listed.
    let mut wt_arch = facts(Status::Cleaning);
    wt_arch.ledger_state = LedgerState::Restoring;
    wt_arch.restore_kind = Some(RestoreKind::WorktreeArchive);
    wt_arch.row = Some(held_restoring());
    wt_arch.evidence = Some(Evidence::ItemPresent);
    wt_arch.target_presence = Some(TargetPresence::Absent);
    assert_eq!(decide(&wt_arch), Decision::Need(Probe::WorktreeListed));
    wt_arch.worktree_listed = Some(RepoProbe::No);
    assert_eq!(act(&wt_arch), Action::ClearRestoreMarker);
    wt_arch.worktree_listed = Some(RepoProbe::Yes);
    assert_eq!(act(&wt_arch), Action::Report(Stuck::InterruptedRestore));
    wt_arch.worktree_listed = Some(RepoProbe::Unreadable);
    assert_eq!(act(&wt_arch), Action::Report(Stuck::RepositoryUnreadable));
    wt_arch.worktree_listed = Some(RepoProbe::No);
    wt_arch.target_presence = Some(TargetPresence::Present);
    assert_eq!(act(&wt_arch), Action::Report(Stuck::InterruptedRestore));

    // 3-5. Standalone backup_refs restores (WorktreeBackupRef, LocalBranchBackupRef,
    // RemoteBranchBackupRef).
    for kind in [
        RestoreKind::WorktreeBackupRef,
        RestoreKind::LocalBranchBackupRef,
        RestoreKind::RemoteBranchBackupRef,
    ] {
        let mut br = facts(Status::Cleaning);
        br.ledger_state = LedgerState::Restoring;
        br.restore_kind = Some(kind);
        br.held_backup_refs = BackupRefFacts {
            held_count: 1,
            restore_started: true,
        };
        assert_eq!(decide(&br), Decision::Need(Probe::BackupRestoreState));
        br.backup_restore_state = Some(BackupRestoreState::RollbackSafe);
        assert_eq!(act(&br), Action::RollbackBackupRefRestore);
        br.backup_restore_state = Some(BackupRestoreState::Complete);
        assert_eq!(act(&br), Action::CompleteBackupRefRestore);
        br.backup_restore_state = Some(BackupRestoreState::Partial);
        assert_eq!(act(&br), Action::Report(Stuck::InterruptedRestore));
        br.backup_restore_state = Some(BackupRestoreState::Unreadable);
        assert_eq!(act(&br), Action::Report(Stuck::RepositoryUnreadable));
    }

    // A held row on a genuine `Claiming` object remains an anomaly.
    let mut claiming = facts(Status::Cleaning);
    claiming.ledger_state = LedgerState::Claiming;
    claiming.row = Some(held_restoring());
    assert!(matches!(act(&claiming), Action::Anomaly(_)));
}
