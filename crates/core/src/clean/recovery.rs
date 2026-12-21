//! The recovery rules of `doctor --fix` (design §8.3): one pure function
//! from recorded facts to an action, one case per table row. Lane E.
//!
//! [`decide`] reads only [`Facts`]. A fact that needs a path or a git call
//! (the identity check, `git worktree list`, the backup ref, `locate`) is
//! `None` until the executor has gathered it: [`decide`] then answers
//! [`Decision::Need`], so the rows that say "no path is read" or "needs no
//! repository" are decided without it. [`Action::on_failure`] gives the
//! action that follows a failed move back or deletion, and
//! [`assume_lost`] is the one `--assume-lost` rule.
//!
//! The order is fixed: the lock, then the claim group's leader, then the
//! tables. A combination no table lists is [`Action::Anomaly`]: reported,
//! nothing changed.

use crate::config::DeleteMode;
use crate::model::{LedgerState, ObjectId, Status};

pub use super::quarantine::identity::Evidence;

/// What a claim's effect is, from its object's type and the claim's mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimKind {
    /// `quarantine` or `hard` of a `file` or `directory`: a capture with a
    /// `pending` row.
    Capture {
        /// `hard`.
        hard: bool,
    },
    /// `git worktree remove` (default or `hard`, stale-entry plan included).
    Worktree,
    /// Worktree `archive` mode: central archive bundle + `git worktree remove`.
    WorktreeArchive,
    /// `trash` of a `file` or `directory`.
    Trash,
    /// A local branch's `update-ref` transaction with a backup ref.
    LocalBranch,
    /// A local branch's `hard` `update-ref` deletion (no backup ref; uses `effect_started_at`).
    LocalBranchHard,
    /// A remote branch's `backup-ref` leased push delete (uses `effect_started_at` + `ls-remote`, P31).
    RemoteBranch,
    /// A remote branch's `hard` leased push delete (no backup ref; uses `effect_started_at` + `ls-remote`, P31).
    RemoteBranchHard,
    /// `pr` (`gh pr close`) and `custom` (`MarkOnly`): no marker.
    MarkOrClose,
}

/// The kind of claim an object of `type_key` with `mode` holds; `None` for
/// a plan that takes no claim (`cloud`, remote branch in `print` mode:
/// `PrintCommand`) and for a `file`/`directory`/remote-branch claim without a
/// claiming mode.
#[must_use]
pub fn claim_kind(
    type_key: &str,
    mode: Option<DeleteMode>,
    remote_branch: bool,
) -> Option<ClaimKind> {
    match (type_key, mode) {
        ("file" | "directory", Some(DeleteMode::Quarantine)) => {
            Some(ClaimKind::Capture { hard: false })
        }
        ("file" | "directory", Some(DeleteMode::Hard)) => Some(ClaimKind::Capture { hard: true }),
        ("file" | "directory", Some(DeleteMode::Trash)) => Some(ClaimKind::Trash),
        ("worktree", Some(DeleteMode::Archive)) => Some(ClaimKind::WorktreeArchive),
        ("worktree", _) => Some(ClaimKind::Worktree),
        ("branch", Some(DeleteMode::Hard)) if !remote_branch => Some(ClaimKind::LocalBranchHard),
        ("branch", _) if !remote_branch => Some(ClaimKind::LocalBranch),
        ("branch", Some(DeleteMode::BackupRef)) if remote_branch => Some(ClaimKind::RemoteBranch),
        ("branch", Some(DeleteMode::Hard)) if remote_branch => Some(ClaimKind::RemoteBranchHard),
        ("pr" | "custom", _) => Some(ClaimKind::MarkOrClose),
        _ => None,
    }
}

/// The recorded claim row (`clean_claims`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaimFacts {
    /// `leader_id`.
    pub leader: ObjectId,
    /// [`claim_kind`] of the object; `None` when no plan takes a claim.
    pub kind: Option<ClaimKind>,
    /// `effect_started_at` is set.
    pub effect_started: bool,
    /// `backup_ref` is set (the planned `refs/brot/backup/<obj-id>/<k>`).
    pub has_backup_ref: bool,
}

/// The state of the object's live quarantine row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowState {
    /// `pending`: a capture in progress.
    Pending,
    /// `held`: a quarantined item.
    Held,
}

/// The object's live (`pending` or `held`) quarantine row and its phase
/// markers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per phase marker of design §3.2"
)]
pub struct RowFacts {
    /// Its state.
    pub state: RowState,
    /// `capture_started_at` is set.
    pub capture_started: bool,
    /// `verified_at` is set.
    pub verified: bool,
    /// `destroy_started_at` is set.
    pub destroy_started: bool,
    /// `restore_started_at` is set.
    pub restore_started: bool,
}

/// A fact read in the repository: yes, no, or the repository cannot be
/// read (its directory is missing or unreadable, or `git` fails in it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoProbe {
    /// It holds.
    Yes,
    /// It does not.
    No,
    /// The repository cannot be read.
    Unreadable,
}

/// Which of the 5 restore variants an in-flight `LedgerState::Restoring`
/// object represents (ADR-0001 §2.3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreKind {
    /// File or directory restored from a `held` `quarantine_items` row.
    FileOrDir,
    /// Worktree restored from a `held` archive `quarantine_items` row (+ linked `backup_refs`).
    WorktreeArchive,
    /// Worktree restored from standalone `held` `backup_refs` rows.
    WorktreeBackupRef,
    /// Local branch restored from a standalone `held` `backup_refs` row.
    LocalBranchBackupRef,
    /// Remote branch restored from a standalone `held` `backup_refs` row.
    RemoteBranchBackupRef,
}

/// Summary of `held` `backup_refs` rows attached to the object.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BackupRefFacts {
    /// Count of `held` `backup_refs` rows on the object.
    pub held_count: usize,
    /// Whether at least one `held` `backup_refs` row has `restore_started_at` set.
    pub restore_started: bool,
}

/// Presence of a restore target on disk (for file/dir and worktree archive recovery).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPresence {
    /// The target exists at its original path.
    Present,
    /// The target is absent from its original path.
    Absent,
    /// Existence at the original path could not be determined.
    Unknown,
}

/// Result of probing external state for a standalone `backup_refs` restore
/// (worktree backup-ref, local branch, or remote branch; ADR-0001 §2.3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupRestoreState {
    /// The target exists cleanly at the exact recorded SHA(s): safe to finish Phase R3.
    Complete,
    /// The target is absent and all held `backup_refs` still point at their recorded SHA(s):
    /// safe to roll back to `disposed`.
    RollbackSafe,
    /// Partial, divergent, or ambiguous state: fail closed in `restoring`.
    Partial,
    /// Repository or remote cannot be read: fail closed in `restoring`.
    Unreadable,
}

/// `locate` on the original path, reduced to what the `trash` row asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Located {
    /// `Gone`.
    Gone,
    /// `Exists` or `Unknown` ("otherwise").
    NotGone,
}

/// Everything recovery decides from, for one object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// The object.
    pub object: ObjectId,
    /// Its stored status.
    pub status: Status,
    /// Its Plane 3 ledger state (ADR-0001 §2.1).
    pub ledger_state: LedgerState,
    /// `try_lock` on its lock file succeeded.
    pub lock_free: bool,
    /// Its claim row.
    pub claim: Option<ClaimFacts>,
    /// Its live quarantine row.
    pub row: Option<RowFacts>,
    /// Summary of `held` `backup_refs` rows on the object (ADR-0001 §2.2 item 5).
    pub held_backup_refs: BackupRefFacts,
    /// Which of the 5 restore variants applies when `ledger_state == Restoring`.
    pub restore_kind: Option<RestoreKind>,
    /// The identity check (design §9.5), once gathered.
    pub evidence: Option<Evidence>,
    /// Whether git still lists the worktree, once gathered.
    pub worktree_listed: Option<RepoProbe>,
    /// Whether the claim's backup ref exists, once gathered.
    pub backup_ref: Option<RepoProbe>,
    /// Whether the remote branch still exists on its remote (`ls-remote`, P31),
    /// once gathered.
    pub remote_branch_exists: Option<RepoProbe>,
    /// `locate`, once gathered.
    pub located: Option<Located>,
    /// Whether the target path exists on disk (for `restoring` file/dir & worktree archive).
    pub target_presence: Option<TargetPresence>,
    /// External probe result for a standalone `backup_refs` restore.
    pub backup_restore_state: Option<BackupRestoreState>,
}

/// A fact [`decide`] needs before it can choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    /// The identity check of the live row.
    Evidence,
    /// `git worktree list --porcelain` in the claim's repository.
    WorktreeListed,
    /// Whether the claim's backup ref exists.
    BackupRef,
    /// Whether the remote branch still exists on its remote (`ls-remote`, P31).
    RemoteBranchExists,
    /// `locate` on the original path.
    Locate,
    /// Exact disk presence of `original_path` (for `restoring` quarantine items).
    TargetPresence,
    /// External verification of a standalone `backup_refs` restore.
    BackupRestoreState,
}

/// Where a release ends each member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseTo {
    /// Its prior status from the claim row, re-derived.
    Prior,
    /// No prior status is recorded: `active` with `needs_validation`, with
    /// this reason.
    NeedsValidation(&'static str),
}

/// `cleaning without a claim row` (design §8.3 "Missing rows").
pub const NO_CLAIM_ROW: &str = "cleaning without a claim row";
/// `claim without its quarantine row`.
pub const NO_QUARANTINE_ROW: &str = "claim without its quarantine row";
/// `trash was started`.
pub const TRASH_STARTED: &str = "trash was started";

/// What normal recovery reports and cannot end: the `--assume-lost`
/// states of design §8.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stuck {
    /// A `pending` or `held` row whose evidence is unavailable.
    EvidenceUnavailable,
    /// A `held` row whose item is missing, with no marker that explains it.
    HeldItemMissing,
    /// A capture that cannot be moved back.
    CannotMoveBack,
    /// A started deletion whose remainder cannot be deleted.
    DeletionRemainder,
    /// A worktree claim whose removal was started while git still lists
    /// the worktree.
    WorktreeStillListed,
    /// A local-branch claim, or a worktree claim with `effect_started_at`,
    /// whose repository cannot be read.
    RepositoryUnreadable,
    /// An interrupted restore whose external state is partial or ambiguous
    /// (fails closed in `restoring` until operator resolves or uses `--assume-lost`).
    InterruptedRestore,
}

/// What recovery does for one object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// The lock is held: a live operation; reported, nothing changed.
    LockHeld,
    /// A member of a claim group: recovered only through its leader.
    NotLeader(ObjectId),
    /// Nothing to recover (a healthy quarantined item; no claim, no row).
    Nothing,
    /// Reported, nothing changed; `--assume-lost` applies.
    Report(Stuck),
    /// No table row covers this combination: reported, nothing changed.
    Anomaly(&'static str),
    /// Release the claim; a `pending` row becomes `abandoned`.
    Release {
        /// Where the members end.
        to: ReleaseTo,
    },
    /// Move the item back (exclusive rename), the row `abandoned`, release.
    MoveBackThenRelease {
        /// Where the members end.
        to: ReleaseTo,
    },
    /// Row `held` with `moved_at`; finish as `quarantined`.
    FinishQuarantined {
        /// A `hard` claim: the report says the deletion did not start and
        /// the item is kept.
        hard_not_started: bool,
    },
    /// Delete what is left of the payload, record and directories; row
    /// `purged`; finish as `cleaned`, whatever is at the original path.
    FinishCaptureDeletion,
    /// The deletion of [`Action::FinishCaptureDeletion`] failed again:
    /// finish as `quarantined`, the row `held` with `destroy_started_at`
    /// kept, as step 10c does.
    FinishQuarantinedAfterFailedDeletion,
    /// Finish as `cleaned`.
    FinishCleaned,
    /// End as `active` with `needs_validation`, the claim rows deleted.
    EndNeedsValidation {
        /// The reason.
        reason: &'static str,
        /// Report every attempt directory of both areas (never deleted).
        report_attempt_dirs: bool,
    },
    /// Finish a `held` row's deletion (§9.5); row `purged`; object
    /// `cleaned` unless a registration arrived after `moved_at`; `purge`
    /// action.
    FinishHeldPurge,
    /// Nothing was restored: clear `restore_started_at`; the row stays
    /// `held` and the object rolls back to `quarantined` without incrementing `lifetime`.
    ClearRestoreMarker,
    /// The restore rename completed: row `restored`, object `active`
    /// re-derived, `restore` action.
    CompleteRestore,
    /// Nothing was restored for a standalone `backup_refs` restore: clear
    /// `restore_started_at` on held backup refs and roll back to `disposed`
    /// without incrementing `lifetime`.
    RollbackBackupRefRestore,
    /// Standalone `backup_refs` restore completed externally: mark held backup
    /// refs `restored`, object `active` (`Exists(Verified)`), `restore` action,
    /// then best-effort delete local backup refs.
    CompleteBackupRefRestore,
}

impl Action {
    /// The action that follows when this one's move back or deletion
    /// fails; `None` for an action that has no such step.
    #[must_use]
    pub const fn on_failure(self) -> Option<Action> {
        match self {
            Action::MoveBackThenRelease { .. } => Some(Action::Report(Stuck::CannotMoveBack)),
            Action::FinishCaptureDeletion => Some(Action::FinishQuarantinedAfterFailedDeletion),
            Action::FinishHeldPurge => Some(Action::Report(Stuck::DeletionRemainder)),
            _ => None,
        }
    }

    /// Whether the action changes nothing.
    #[must_use]
    pub const fn changes_nothing(self) -> bool {
        matches!(
            self,
            Action::LockHeld
                | Action::NotLeader(_)
                | Action::Nothing
                | Action::Report(_)
                | Action::Anomaly(_)
        )
    }
}

/// [`decide`]'s answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Gather this fact and decide again.
    Need(Probe),
    /// Do this.
    Act(Action),
}

use Decision::{Act, Need};

/// The recovery rules of design §8.3.
#[must_use]
pub fn decide(f: &Facts) -> Decision {
    if !f.lock_free {
        return Act(Action::LockHeld);
    }
    if let Some(c) = f.claim
        && c.leader != f.object
    {
        return Act(Action::NotLeader(c.leader));
    }
    if f.ledger_state == LedgerState::Restoring {
        return restoring(f);
    }
    match f.status {
        Status::Cleaning => cleaning(f),
        Status::Quarantined => match (f.claim, f.row) {
            (None, Some(r)) if r.state == RowState::Held => held(f, r),
            (Some(_), _) => Act(Action::Anomaly("a quarantined object with a claim row")),
            (None, _) => Act(Action::Anomaly("a quarantined object without a held row")),
        },
        _ if f.claim.is_some() => Act(Action::Anomaly("a claim row on an object not in cleaning")),
        _ if f.row.is_some() => Act(Action::Anomaly(
            "a live quarantine row on an object neither cleaning nor quarantined",
        )),
        _ => Act(Action::Nothing),
    }
}

/// Per-variant crash recovery for `LedgerState::Restoring` (ADR-0001 §2.3.3),
/// dispatched BEFORE `Status::Cleaning` so restoring objects are never treated
/// as cleaning anomalies or sent down `EndNeedsValidation`.
fn restoring(f: &Facts) -> Decision {
    if f.claim.is_some() {
        return Act(Action::Anomaly("a restoring object with a claim row"));
    }
    match f.restore_kind {
        Some(RestoreKind::FileOrDir) => {
            let Some(r) = f.row else {
                return Act(Action::Anomaly(
                    "a restoring file/directory without a held quarantine row",
                ));
            };
            if r.state != RowState::Held || !r.restore_started {
                return Act(Action::Anomaly(
                    "a restoring object whose quarantine row is not a held restore",
                ));
            }
            if r.destroy_started {
                return Act(Action::Anomaly(
                    "a held row with both a deletion and a restore started",
                ));
            }
            let Some(evidence) = &f.evidence else {
                return Need(Probe::Evidence);
            };
            if matches!(evidence, Evidence::Unavailable(_)) {
                return Act(Action::Report(Stuck::EvidenceUnavailable));
            }
            let Some(presence) = f.target_presence else {
                return Need(Probe::TargetPresence);
            };
            match (evidence, presence) {
                (Evidence::ItemPresent, TargetPresence::Absent) => Act(Action::ClearRestoreMarker),
                (Evidence::RecordOnly, TargetPresence::Present) => Act(Action::CompleteRestore),
                _ => Act(Action::Report(Stuck::InterruptedRestore)),
            }
        }
        Some(RestoreKind::WorktreeArchive) => {
            let Some(r) = f.row else {
                return Act(Action::Anomaly(
                    "a restoring worktree archive without a held quarantine row",
                ));
            };
            if r.state != RowState::Held || !r.restore_started {
                return Act(Action::Anomaly(
                    "a restoring worktree archive whose quarantine row is not a held restore",
                ));
            }
            if r.destroy_started {
                return Act(Action::Anomaly(
                    "a held row with both a deletion and a restore started",
                ));
            }
            let Some(evidence) = &f.evidence else {
                return Need(Probe::Evidence);
            };
            if matches!(evidence, Evidence::Unavailable(_)) {
                return Act(Action::Report(Stuck::EvidenceUnavailable));
            }
            let Some(presence) = f.target_presence else {
                return Need(Probe::TargetPresence);
            };
            let Some(listed) = f.worktree_listed else {
                return Need(Probe::WorktreeListed);
            };
            if listed == RepoProbe::Unreadable {
                return Act(Action::Report(Stuck::RepositoryUnreadable));
            }
            // Worktree archive restore runs 5 non-atomic steps: NEVER auto-finalize
            // on `HEAD` alone. Roll back only when the worktree is absent from BOTH
            // disk and `git worktree list` while the archive bundle is intact.
            if *evidence == Evidence::ItemPresent
                && presence == TargetPresence::Absent
                && listed == RepoProbe::No
            {
                Act(Action::ClearRestoreMarker)
            } else {
                Act(Action::Report(Stuck::InterruptedRestore))
            }
        }
        Some(
            RestoreKind::WorktreeBackupRef
            | RestoreKind::LocalBranchBackupRef
            | RestoreKind::RemoteBranchBackupRef,
        ) => {
            if f.row.is_some() {
                return Act(Action::Anomaly(
                    "a standalone backup-ref restore with a live quarantine row",
                ));
            }
            if f.held_backup_refs.held_count == 0 || !f.held_backup_refs.restore_started {
                return Act(Action::Anomaly(
                    "a restoring object without a restoring backup_refs row",
                ));
            }
            match f.backup_restore_state {
                None => Need(Probe::BackupRestoreState),
                Some(BackupRestoreState::Complete) => Act(Action::CompleteBackupRefRestore),
                Some(BackupRestoreState::RollbackSafe) => Act(Action::RollbackBackupRefRestore),
                Some(BackupRestoreState::Unreadable) => {
                    Act(Action::Report(Stuck::RepositoryUnreadable))
                }
                Some(BackupRestoreState::Partial) => Act(Action::Report(Stuck::InterruptedRestore)),
            }
        }
        None => Act(Action::Anomaly(
            "a restoring object without a held quarantine row or backup ref",
        )),
    }
}

/// An object in `cleaning`: "Missing rows", "Captures", "Other claims".
fn cleaning(f: &Facts) -> Decision {
    let pending = match f.row {
        Some(r) if r.state == RowState::Pending => Some(r),
        Some(_) => return Act(Action::Anomaly("a held row on an object in cleaning")),
        None => None,
    };
    let no_plan = Action::Anomaly("a claim on an object whose plan takes none");
    match (f.claim, pending) {
        (Some(c), Some(r)) => match c.kind {
            Some(ClaimKind::Capture { hard }) => capture(f, r, ReleaseTo::Prior, hard),
            Some(ClaimKind::WorktreeArchive) => worktree_archive(f, c, r),
            Some(_) => Act(Action::Anomaly(
                "a pending row on a claim that captures nothing",
            )),
            None => Act(no_plan),
        },
        (Some(c), None) => match c.kind {
            Some(ClaimKind::Capture { .. } | ClaimKind::WorktreeArchive) => {
                Act(Action::EndNeedsValidation {
                    reason: NO_QUARANTINE_ROW,
                    report_attempt_dirs: true,
                })
            }
            Some(kind) => other(f, c, kind),
            None => Act(no_plan),
        },
        (None, Some(r)) => capture(f, r, ReleaseTo::NeedsValidation(NO_CLAIM_ROW), false),
        (None, None) => Act(Action::EndNeedsValidation {
            reason: NO_CLAIM_ROW,
            report_attempt_dirs: false,
        }),
    }
}

/// The "Captures" table, one row per phase of the `pending` row.
fn capture(f: &Facts, r: RowFacts, to: ReleaseTo, hard: bool) -> Decision {
    if r.restore_started {
        return Act(Action::Anomaly("a pending row with restore_started_at"));
    }
    if r.destroy_started {
        return match f.evidence {
            None => Need(Probe::Evidence),
            Some(Evidence::Unavailable(_)) => Act(Action::Report(Stuck::EvidenceUnavailable)),
            Some(_) => Act(Action::FinishCaptureDeletion),
        };
    }
    if r.verified {
        return Act(Action::FinishQuarantined {
            hard_not_started: hard,
        });
    }
    if !r.capture_started {
        return Act(Action::Release { to });
    }
    match f.evidence {
        None => Need(Probe::Evidence),
        Some(Evidence::Unavailable(_)) => Act(Action::Report(Stuck::EvidenceUnavailable)),
        Some(Evidence::ItemPresent) => Act(Action::MoveBackThenRelease { to }),
        Some(Evidence::Absent | Evidence::RecordOnly) => Act(Action::Release { to }),
    }
}

/// Recovery of a worktree `archive` claim (`pending` row + `effect_started_at`).
fn worktree_archive(f: &Facts, c: ClaimFacts, r: RowFacts) -> Decision {
    if r.restore_started {
        return Act(Action::Anomaly("a pending row with restore_started_at"));
    }
    if !c.effect_started {
        return Act(Action::Release {
            to: ReleaseTo::Prior,
        });
    }
    match f.worktree_listed {
        None => Need(Probe::WorktreeListed),
        Some(RepoProbe::Unreadable) => Act(Action::Report(Stuck::RepositoryUnreadable)),
        Some(RepoProbe::Yes) => Act(Action::Report(Stuck::WorktreeStillListed)),
        Some(RepoProbe::No) if r.verified => Act(Action::FinishQuarantined {
            hard_not_started: false,
        }),
        Some(RepoProbe::No) => Act(Action::Anomaly(
            "a removed worktree archive without a verified archive row",
        )),
    }
}

/// The "Other claims" table.
fn other(f: &Facts, c: ClaimFacts, kind: ClaimKind) -> Decision {
    let release = Act(Action::Release {
        to: ReleaseTo::Prior,
    });
    match kind {
        ClaimKind::Worktree if !c.effect_started => release,
        ClaimKind::Worktree => match f.worktree_listed {
            None => Need(Probe::WorktreeListed),
            Some(RepoProbe::Unreadable) => Act(Action::Report(Stuck::RepositoryUnreadable)),
            Some(RepoProbe::Yes) => Act(Action::Report(Stuck::WorktreeStillListed)),
            Some(RepoProbe::No) => Act(Action::FinishCleaned),
        },
        ClaimKind::Trash if !c.effect_started => release,
        ClaimKind::Trash => match f.located {
            None => Need(Probe::Locate),
            Some(Located::Gone) => Act(Action::FinishCleaned),
            Some(Located::NotGone) => Act(Action::EndNeedsValidation {
                reason: TRASH_STARTED,
                report_attempt_dirs: false,
            }),
        },
        ClaimKind::LocalBranch if !c.has_backup_ref => Act(Action::Anomaly(
            "a branch claim without a planned backup ref",
        )),
        ClaimKind::LocalBranch => match f.backup_ref {
            None => Need(Probe::BackupRef),
            Some(RepoProbe::Unreadable) => Act(Action::Report(Stuck::RepositoryUnreadable)),
            Some(RepoProbe::Yes) => Act(Action::FinishCleaned),
            Some(RepoProbe::No) => release,
        },
        ClaimKind::LocalBranchHard if !c.effect_started => release,
        ClaimKind::LocalBranchHard => match f.located {
            None => Need(Probe::Locate),
            Some(Located::Gone) => Act(Action::FinishCleaned),
            Some(Located::NotGone) => release,
        },
        ClaimKind::RemoteBranch | ClaimKind::RemoteBranchHard if !c.effect_started => release,
        ClaimKind::RemoteBranch | ClaimKind::RemoteBranchHard => match f.remote_branch_exists {
            None => Need(Probe::RemoteBranchExists),
            Some(RepoProbe::Unreadable) => Act(Action::Report(Stuck::RepositoryUnreadable)),
            Some(RepoProbe::No) => Act(Action::FinishCleaned),
            Some(RepoProbe::Yes) => release,
        },
        ClaimKind::MarkOrClose => release,
        ClaimKind::Capture { .. } | ClaimKind::WorktreeArchive => {
            Act(Action::Anomaly("a capture claim without its row"))
        }
    }
}

/// The "Rows in `held`" table. Every row of it reads the evidence first.
fn held(f: &Facts, r: RowFacts) -> Decision {
    if r.destroy_started && r.restore_started {
        return Act(Action::Anomaly(
            "a held row with both a deletion and a restore started",
        ));
    }
    let Some(evidence) = &f.evidence else {
        return Need(Probe::Evidence);
    };
    let present = *evidence == Evidence::ItemPresent;
    Act(if matches!(evidence, Evidence::Unavailable(_)) {
        Action::Report(Stuck::EvidenceUnavailable)
    } else if r.destroy_started {
        Action::FinishHeldPurge
    } else if r.restore_started {
        if present {
            Action::ClearRestoreMarker
        } else {
            Action::CompleteRestore
        }
    } else if present {
        Action::Nothing
    } else {
        Action::Report(Stuck::HeldItemMissing)
    })
}

/// What `--assume-lost` does, given the action normal recovery ended with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssumeLost {
    /// It applies: end the live row and the claim rows, and set each
    /// member's status from `locate`.
    Applies(Stuck),
    /// It applies to a combination no table lists ([`Action::Anomaly`]):
    /// a plain `--fix` reports it and changes nothing, so `--assume-lost`
    /// ends it (coordinator's decision, so that every state ends).
    AppliesToAnomaly(&'static str),
    /// `BROT508`: the lock is held.
    LockHeld,
    /// `BROT503`, naming the leader.
    NotLeader(ObjectId),
    /// `BROT503`: normal recovery applies, or there is nothing to end.
    NormalRecoveryApplies,
}

/// The one `--assume-lost` rule (design §8.3): it applies exactly when
/// normal recovery, under the same lock, reports the object under a row of
/// the recovery tables and changes nothing, or reports a combination no
/// table lists. `outcome` is the action normal
/// recovery ended with: after a failed move back or deletion, the
/// [`Action::on_failure`] of the action it attempted.
#[must_use]
pub const fn assume_lost(outcome: Action) -> AssumeLost {
    match outcome {
        Action::Report(s) => AssumeLost::Applies(s),
        Action::Anomaly(why) => AssumeLost::AppliesToAnomaly(why),
        Action::LockHeld => AssumeLost::LockHeld,
        Action::NotLeader(l) => AssumeLost::NotLeader(l),
        _ => AssumeLost::NormalRecoveryApplies,
    }
}

#[cfg(test)]
mod tests;
