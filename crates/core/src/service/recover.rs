//! Claim recovery and `--assume-lost` of `doctor --fix` (design §8.3).
//! Lane E.
//!
//! [`Services::recover`] takes the leader's lock, gathers the recorded
//! facts, asks [`decide`] for the row of the §8.3 tables (gathering a fact
//! only when the row needs it), and carries the action out. Every change
//! appends one `doctor-fix` action. With `--assume-lost` the same normal
//! recovery runs first, under the same lock hold; the assume-lost step runs
//! only when that recovery reported the object and changed nothing.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::json;

use super::clean_tx::{FinishCloseMode, take_pending_bundle};
use super::quarantine::{
    RefDeleteOutcome, areas_of, best_effort_delete_backup_refs, delete_backup_ref_in_git,
    verify_backup_ref_purgeable,
};
use super::{Actor, Services, require_object};
use crate::clean::git::{Listing, ref_exists, refs, worktree_listing};
use crate::clean::quarantine::sweep::{self, SweepScope};
use crate::clean::quarantine::{capture, delete, identity};
use crate::clean::recovery::{
    Action as Act, AssumeLost, BackupRefFacts, BackupRestoreState, ClaimFacts, Decision, Facts,
    Located, Probe, ReleaseTo, RepoProbe, RestoreKind, RowFacts, RowState, Stuck, TargetPresence,
    assume_lost as assume_lost_rule, claim_kind, decide,
};
use crate::clean::{Checkpoint, End};
use crate::context::Caller;
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    Action, BackupRefRow, BackupRefState, ClaimRow, CloseMetadata, Intent, LedgerState,
    NewBackupRef, ObjectId, ObjectPlanes, ObjectRow, ObservedConfidence, ObservedState,
    QuarantineMarker, QuarantineRow, QuarantineState, Status,
};
use crate::ports::{CleanPorts, FsPort, LockMode, LockName};
use crate::store::{self, StoreTx};
use crate::types::{Existence, Locator};

/// What recovery did, or reports, for one claim group or `held` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Recovered {
    /// The leader (or the object of a `held` row).
    pub leader: ObjectId,
    /// What was done: a row of the §8.3 tables, as a short label.
    pub action: String,
    /// The `doctor-fix` action's `detail`, or what a report-only run read.
    pub detail: serde_json::Value,
    /// Whether anything was written.
    pub changed: bool,
    /// What a person should know: paths, the reason a step failed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// The error a recovery ended in (action `error`): the command prints
    /// its report, then exits with it.
    #[serde(skip)]
    pub failure: Option<BrotError>,
}

/// The recorded facts of one object, read under its leader's lock.
struct Gathered {
    object: ObjectRow,
    claim: Option<ClaimRow>,
    row: Option<QuarantineRow>,
    held_backup_refs: Vec<BackupRefRow>,
    locator: Option<Locator>,
}

/// The label of an action, as the report and the `doctor-fix` action name
/// it.
fn label(a: Act) -> &'static str {
    match a {
        Act::LockHeld => "lock-held",
        Act::NotLeader(_) => "not-leader",
        Act::Nothing => "nothing",
        Act::Report(Stuck::EvidenceUnavailable) => "evidence-unavailable",
        Act::Report(Stuck::HeldItemMissing) => "held-item-missing",
        Act::Report(Stuck::CannotMoveBack) => "cannot-move-back",
        Act::Report(Stuck::DeletionRemainder) => "deletion-remainder",
        Act::Report(Stuck::WorktreeStillListed) => "worktree-still-listed",
        Act::Report(Stuck::RepositoryUnreadable) => "repository-unreadable",
        Act::Report(Stuck::InterruptedRestore) => "interrupted-restore",
        Act::Anomaly(_) => "anomaly",
        Act::Release { .. } => "released",
        Act::MoveBackThenRelease { .. } => "moved-back-and-released",
        Act::FinishQuarantined { .. } => "finished-as-quarantined",
        Act::FinishCaptureDeletion => "deletion-finished",
        Act::FinishQuarantinedAfterFailedDeletion => "deletion-failed-finished-as-quarantined",
        Act::FinishCleaned => "finished-as-cleaned",
        Act::EndNeedsValidation { .. } => "ended-needing-validation",
        Act::FinishHeldPurge => "purge-finished",
        Act::ClearRestoreMarker => "restore-marker-cleared",
        Act::CompleteRestore => "restore-completed",
        Act::RollbackBackupRefRestore => "backup-ref-restore-rolled-back",
        Act::CompleteBackupRefRestore => "backup-ref-restore-completed",
    }
}

/// Human explanation incorporating object-specific path / restore variant guidance.
fn explain_with(
    id: ObjectId,
    a: Act,
    restore_kind: Option<RestoreKind>,
    worktree_path: Option<&Path>,
) -> String {
    match a {
        Act::LockHeld => "a clean, restore or purge is running; nothing was changed".into(),
        Act::NotLeader(l) => format!("member of the claim group led by {l}; recovered with it"),
        Act::Nothing => "nothing to recover".into(),
        Act::Report(Stuck::InterruptedRestore) => match (restore_kind, worktree_path) {
            (Some(RestoreKind::WorktreeArchive | RestoreKind::WorktreeBackupRef), Some(path)) => {
                format!(
                    "an interrupted worktree restore left partial state; inspect or remove the partial \
                 worktree at {}, run 'brot doctor --fix --object {id}' to roll back the \
                 interrupted restore, and then retry 'brot object restore {id}' (or declare it \
                 lost with 'brot doctor --fix --assume-lost {id} --reason <text>')",
                    path.display()
                )
            }
            (Some(RestoreKind::LocalBranchBackupRef | RestoreKind::RemoteBranchBackupRef), _) => {
                format!(
                    "an interrupted branch restore left partial or divergent ref state (BROT507); \
                 inspect the branch and backup ref manually, then run 'brot doctor --fix --object \
                 {id}' or 'brot doctor --fix --assume-lost {id} --reason <text>'"
                )
            }
            _ => format!(
                "an interrupted restore left ambiguous state between the quarantine item and its \
                 original path; nothing was changed; inspect both paths, then run 'brot doctor \
                 --fix --object {id}' or 'brot doctor --fix --assume-lost {id} --reason <text>'"
            ),
        },
        Act::Report(s) => {
            let what = match s {
                Stuck::EvidenceUnavailable => {
                    "the quarantine area cannot be identified (its volume or area is gone)"
                }
                Stuck::HeldItemMissing => {
                    "the quarantined item is missing and no recorded step explains it"
                }
                Stuck::CannotMoveBack => "the captured item cannot be moved back",
                Stuck::DeletionRemainder => "what is left of a started deletion cannot be deleted",
                Stuck::WorktreeStillListed => {
                    "git still lists the worktree although its removal was started"
                }
                Stuck::RepositoryUnreadable => "the repository cannot be read",
                Stuck::InterruptedRestore => unreachable!("handled above"),
            };
            format!(
                "{what}; nothing was changed; a later 'brot doctor --fix --object {id}' or \
                 'brot doctor --fix --assume-lost {id} --reason <text>' ends it"
            )
        }
        Act::Anomaly(why) => format!(
            "{why}: no recovery rule covers this; nothing was changed; \
             'brot doctor --fix --assume-lost {id} --reason <text>' ends it"
        ),
        other => format!(
            "'brot doctor --fix --object {id}' would end it: {}",
            label(other)
        ),
    }
}

fn io(context: &Path, e: &std::io::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("{}: {e}", context.display()))
}

/// A pending SIGINT, SIGTERM or SIGHUP, as a seam reports it.
fn is_signal(e: &BrotError) -> bool {
    e.code.is_signal()
}

fn not_cleanable(message: String) -> BrotError {
    BrotError::new(ErrorCode::NotCleanable, message)
}

fn no_row() -> BrotError {
    BrotError::new(ErrorCode::Unexpected, "recovery needs the quarantine row")
}

/// The areas an object without a live row can have used: the central
/// one and the beside-item area of its locator path's parent.
fn areas_without_row(original: Option<&Path>, env: &crate::clean::CleanEnv) -> Vec<PathBuf> {
    let mut v = vec![env.central_area()];
    if let Some(parent) = original.and_then(Path::parent) {
        v.push(parent.join(env.beside_area_name()));
    }
    v
}

/// The areas a sweep for `g` looks in: lane B's [`areas_of`] for its row,
/// else the areas its locator path can have used.
fn sweep_areas(g: &Gathered, env: &crate::clean::CleanEnv) -> Vec<PathBuf> {
    g.row.as_ref().map_or_else(
        || areas_without_row(g.original().as_deref(), env),
        |r| areas_of(r, env),
    )
}

impl Gathered {
    fn original(&self) -> Option<PathBuf> {
        self.row
            .as_ref()
            .map(|r| PathBuf::from(&r.original_path))
            .or_else(|| self.field("path").map(PathBuf::from))
    }

    fn field(&self, k: &str) -> Option<&str> {
        self.locator
            .as_ref()
            .and_then(|l| l.fields.get(k))
            .map(String::as_str)
    }

    fn restore_kind(&self) -> Option<RestoreKind> {
        if self.object.planes.ledger_state != LedgerState::Restoring {
            return None;
        }
        if self
            .row
            .as_ref()
            .is_some_and(|r| r.state == QuarantineState::Held && r.restore_started_at.is_some())
        {
            return Some(if self.object.type_key == "worktree" {
                RestoreKind::WorktreeArchive
            } else {
                RestoreKind::FileOrDir
            });
        }
        if self
            .held_backup_refs
            .iter()
            .any(|b| b.restore_started_at.is_some())
        {
            return match self.object.type_key.as_str() {
                "worktree" => Some(RestoreKind::WorktreeBackupRef),
                "branch" if self.field("remote").is_some() => {
                    Some(RestoreKind::RemoteBranchBackupRef)
                }
                "branch" => Some(RestoreKind::LocalBranchBackupRef),
                _ => None,
            };
        }
        None
    }

    fn facts(&self, lock_free: bool) -> Facts {
        let remote = self.field("remote").is_some();
        Facts {
            object: self.object.id,
            status: self.object.status,
            ledger_state: self.object.planes.ledger_state,
            lock_free,
            claim: self.claim.as_ref().map(|c| ClaimFacts {
                leader: c.leader_id,
                kind: claim_kind(&self.object.type_key, c.mode, remote),
                effect_started: c.effect_started_at.is_some(),
                has_backup_ref: c.backup_ref.is_some(),
            }),
            row: self.row.as_ref().and_then(|r| {
                let state = match r.state {
                    QuarantineState::Pending => RowState::Pending,
                    QuarantineState::Held => RowState::Held,
                    _ => return None,
                };
                Some(RowFacts {
                    state,
                    capture_started: r.capture_started_at.is_some(),
                    verified: r.verified_at.is_some(),
                    destroy_started: r.destroy_started_at.is_some(),
                    restore_started: r.restore_started_at.is_some(),
                })
            }),
            held_backup_refs: BackupRefFacts {
                held_count: self.held_backup_refs.len(),
                restore_started: self
                    .held_backup_refs
                    .iter()
                    .any(|b| b.restore_started_at.is_some()),
            },
            restore_kind: self.restore_kind(),
            evidence: None,
            worktree_listed: None,
            backup_ref: None,
            remote_branch_exists: None,
            located: None,
            target_presence: None,
            backup_restore_state: None,
        }
    }
}

impl Services<'_> {
    fn gather(&self, id: ObjectId) -> Result<Gathered, BrotError> {
        let (object, claim, row, held_backup_refs) = store::read(self.store, |r| {
            Ok((
                require_object(r, id)?,
                r.claim(id)?,
                r.live_quarantine_item(id)?,
                r.backup_refs_for_object(id, &[BackupRefState::Held])?,
            ))
        })?;
        let locator = self.types.get(&object.type_key).ok().and_then(|t| {
            Locator::from_stored(
                t.key(),
                object.subtype.clone(),
                &object.locator_key,
                &object.locator_json,
            )
            .ok()
        });
        Ok(Gathered {
            object,
            claim,
            row,
            held_backup_refs,
            locator,
        })
    }

    /// Probe external state for a standalone `backup_refs` restore
    /// (worktree backup-ref, local branch, or remote branch; ADR-0001 §2.3.3).
    fn probe_backup_restore_state(
        &self,
        g: &Gathered,
        ports: &CleanPorts<'_>,
    ) -> BackupRestoreState {
        let Some(kind) = g.restore_kind() else {
            return BackupRestoreState::Partial;
        };
        let restoring_refs: Vec<&BackupRefRow> = g
            .held_backup_refs
            .iter()
            .filter(|b| b.restore_started_at.is_some())
            .collect();
        if restoring_refs.is_empty() {
            return BackupRestoreState::Partial;
        }
        match kind {
            RestoreKind::WorktreeBackupRef => {
                let Some(primary) = restoring_refs
                    .iter()
                    .rev()
                    .find(|b| !b.ref_name.contains(".private/"))
                    .copied()
                else {
                    return BackupRestoreState::Partial;
                };
                let Some(wt_path_str) = g.field("path") else {
                    return BackupRestoreState::Partial;
                };
                let common_dir = PathBuf::from(&primary.repo_common_dir);
                let wt_path = PathBuf::from(wt_path_str);
                if crate::ports::OpenDir::open(ports.fs, &common_dir).is_err() {
                    return BackupRestoreState::Unreadable;
                }
                let listed = worktree_listing(&common_dir, &wt_path, ports.git, ports.at);
                if matches!(listed, Listing::CannotTell(_)) {
                    return BackupRestoreState::Unreadable;
                }
                let on_disk = match FsPort::lstat(self.ports.fs, &wt_path) {
                    Ok(Some(_)) => true,
                    Ok(None) => false,
                    Err(_) => return BackupRestoreState::Unreadable,
                };
                let private_prefix = format!("{}.private/", primary.ref_name);
                let private_refs: Vec<&BackupRefRow> = restoring_refs
                    .iter()
                    .copied()
                    .filter(|b| b.ref_name.starts_with(&private_prefix))
                    .collect();

                if !on_disk && matches!(listed, Listing::NotListed) {
                    // Safe rollback only if ALL held backup refs still point to their recorded SHAs.
                    for b in std::iter::once(primary).chain(private_refs.iter().copied()) {
                        match refs::read_ref(&common_dir, &b.ref_name, ports.git) {
                            Ok(Some(found)) if found == b.sha => {}
                            Ok(_) => return BackupRestoreState::Partial,
                            Err(_) => return BackupRestoreState::Unreadable,
                        }
                    }
                    return BackupRestoreState::RollbackSafe;
                }

                // Auto-finalize ONLY when the worktree exists cleanly at exact `primary.sha`
                // AND every held private backup ref's target ref (`refs/<rest>`) exists at exact `sha`.
                if !(on_disk && matches!(listed, Listing::Listed)) {
                    return BackupRestoreState::Partial;
                }
                let head_call = crate::clean::git::call::plain(
                    &wt_path,
                    crate::ports::GitClass::Read,
                    &["rev-parse", "--verify", "HEAD^{commit}"],
                );
                let Ok(head_out) = ports.git.run(&head_call) else {
                    return BackupRestoreState::Unreadable;
                };
                if !head_out.success()
                    || String::from_utf8_lossy(&head_out.stdout).trim() != primary.sha
                {
                    return BackupRestoreState::Partial;
                }
                let status_call = crate::clean::git::call::plain(
                    &wt_path,
                    crate::ports::GitClass::Read,
                    &["status", "--porcelain=v1", "--untracked-files=all"],
                );
                let Ok(status_out) = ports.git.run(&status_call) else {
                    return BackupRestoreState::Unreadable;
                };
                if !status_out.success() || !status_out.stdout.is_empty() {
                    return BackupRestoreState::Partial;
                }
                for p in &private_refs {
                    let Some(rest) = p.ref_name.strip_prefix(&private_prefix) else {
                        return BackupRestoreState::Partial;
                    };
                    let target_ref = format!("refs/{rest}");
                    match refs::read_ref(&wt_path, &target_ref, ports.git) {
                        Ok(Some(found)) if found == p.sha => {}
                        Ok(_) => return BackupRestoreState::Partial,
                        Err(_) => return BackupRestoreState::Unreadable,
                    }
                }
                BackupRestoreState::Complete
            }
            RestoreKind::LocalBranchBackupRef => {
                let Some(b) = restoring_refs.last().copied() else {
                    return BackupRestoreState::Partial;
                };
                let Some(branch_ref) = g.field("ref") else {
                    return BackupRestoreState::Partial;
                };
                let common_dir = PathBuf::from(&b.repo_common_dir);
                if crate::ports::OpenDir::open(ports.fs, &common_dir).is_err() {
                    return BackupRestoreState::Unreadable;
                }
                match refs::read_ref(&common_dir, branch_ref, ports.git) {
                    Ok(Some(found)) if found == b.sha => BackupRestoreState::Complete,
                    Ok(Some(_)) => BackupRestoreState::Partial,
                    Ok(None) => match refs::read_ref(&common_dir, &b.ref_name, ports.git) {
                        Ok(Some(found)) if found == b.sha => BackupRestoreState::RollbackSafe,
                        Ok(_) => BackupRestoreState::Partial,
                        Err(_) => BackupRestoreState::Unreadable,
                    },
                    Err(_) => BackupRestoreState::Unreadable,
                }
            }
            RestoreKind::RemoteBranchBackupRef => {
                let Some(b) = restoring_refs.last().copied() else {
                    return BackupRestoreState::Partial;
                };
                let (Some(remote), Some(branch_ref)) = (g.field("remote"), g.field("ref")) else {
                    return BackupRestoreState::Partial;
                };
                let common_dir = PathBuf::from(&b.repo_common_dir);
                if crate::ports::OpenDir::open(ports.fs, &common_dir).is_err() {
                    return BackupRestoreState::Unreadable;
                }
                let expected_url = g.field("url").unwrap_or("");
                if crate::clean::git::remote::verify_remote_url(
                    &common_dir,
                    remote,
                    expected_url,
                    ports.git,
                )
                .is_err()
                {
                    return BackupRestoreState::Unreadable;
                }
                match crate::clean::git::remote::probe_remote_ref(
                    &common_dir,
                    remote,
                    branch_ref,
                    ports.git,
                ) {
                    Ok(Some(found)) if found == b.sha => BackupRestoreState::Complete,
                    Ok(Some(_)) => BackupRestoreState::Partial,
                    Ok(None) => match refs::read_ref(&common_dir, &b.ref_name, ports.git) {
                        Ok(Some(found)) if found == b.sha => BackupRestoreState::RollbackSafe,
                        Ok(_) => BackupRestoreState::Partial,
                        Err(_) => BackupRestoreState::Unreadable,
                    },
                    Err(_) => BackupRestoreState::Unreadable,
                }
            }
            RestoreKind::FileOrDir | RestoreKind::WorktreeArchive => BackupRestoreState::Partial,
        }
    }

    /// `locate` for the stored locator; any failure is unknown.
    fn located(&self, g: &Gathered) -> Existence {
        let Some(loc) = &g.locator else {
            return Existence::Unknown("the stored locator cannot be read".to_owned());
        };
        self.types
            .get(&g.object.type_key)
            .and_then(|t| t.locate(loc, &self.ports))
            .unwrap_or_else(|e| Existence::Unknown(e.message))
    }

    /// Decide, gathering each fact the row asks for.
    fn decide_with_probes(
        &self,
        g: &Gathered,
        lock_free: bool,
        ports: &CleanPorts<'_>,
    ) -> Result<Act, BrotError> {
        let mut f = g.facts(lock_free);
        let repo_probe = |r: Result<bool, BrotError>| match r {
            Ok(true) => RepoProbe::Yes,
            Ok(false) => RepoProbe::No,
            Err(_) => RepoProbe::Unreadable,
        };
        for _ in 0..8 {
            match decide(&f) {
                Decision::Act(a) => return Ok(a),
                Decision::Need(Probe::Evidence) => {
                    let row = g.row.as_ref().ok_or_else(no_row)?;
                    f.evidence = Some(identity::check(row, ports)?);
                }
                Decision::Need(Probe::WorktreeListed) => {
                    f.worktree_listed = Some(match (g.field("repo"), g.field("path")) {
                        // "Not listed" must be proven: it is what lets a
                        // started removal finish as `cleaned` (§8.3).
                        (Some(repo), Some(path)) => match worktree_listing(
                            Path::new(repo),
                            Path::new(path),
                            ports.git,
                            ports.at,
                        ) {
                            Listing::Listed => RepoProbe::Yes,
                            Listing::NotListed => RepoProbe::No,
                            Listing::CannotTell(_) => RepoProbe::Unreadable,
                        },
                        _ => RepoProbe::Unreadable,
                    });
                }
                Decision::Need(Probe::BackupRef) => {
                    let backup = g.claim.as_ref().and_then(|c| c.backup_ref.as_deref());
                    f.backup_ref = Some(match (g.field("repo"), backup) {
                        (Some(repo), Some(r)) => {
                            repo_probe(ref_exists(Path::new(repo), r, ports.git))
                        }
                        _ => RepoProbe::Unreadable,
                    });
                }
                Decision::Need(Probe::RemoteBranchExists) => {
                    f.remote_branch_exists =
                        Some(match (g.field("repo"), g.field("remote"), g.field("ref")) {
                            (Some(repo), Some(remote), Some(branch_ref)) => {
                                let expected_url = g.field("url").unwrap_or("");
                                if crate::clean::git::remote::verify_remote_url(
                                    Path::new(repo),
                                    remote,
                                    expected_url,
                                    ports.git,
                                )
                                .is_err()
                                {
                                    RepoProbe::Unreadable
                                } else {
                                    match crate::clean::git::remote::probe_remote_ref(
                                        Path::new(repo),
                                        remote,
                                        branch_ref,
                                        ports.git,
                                    ) {
                                        Ok(Some(_)) => RepoProbe::Yes,
                                        Ok(None) => RepoProbe::No,
                                        Err(_) => RepoProbe::Unreadable,
                                    }
                                }
                            }
                            _ => RepoProbe::Unreadable,
                        });
                }
                Decision::Need(Probe::Locate) => {
                    f.located = Some(if self.located(g) == Existence::Gone {
                        Located::Gone
                    } else {
                        Located::NotGone
                    });
                }
                Decision::Need(Probe::TargetPresence) => {
                    f.target_presence = Some(match g.original() {
                        Some(p) => match FsPort::lstat(self.ports.fs, &p) {
                            Ok(Some(_)) => TargetPresence::Present,
                            Ok(None) => TargetPresence::Absent,
                            Err(_) => TargetPresence::Unknown,
                        },
                        None => TargetPresence::Unknown,
                    });
                }
                Decision::Need(Probe::BackupRestoreState) => {
                    f.backup_restore_state = Some(self.probe_backup_restore_state(g, ports));
                }
            }
        }
        Err(BrotError::new(
            ErrorCode::Unexpected,
            "recovery did not settle on an action",
        ))
    }

    /// The leader whose lock guards `id`.
    fn leader_of(&self, id: ObjectId) -> Result<ObjectId, BrotError> {
        Ok(store::read(self.store, |r| r.claim(id))?.map_or(id, |c| c.leader_id))
    }

    /// What `--fix` would do for `id`, changing nothing (the report-only
    /// `doctor`): no lock is taken and no lock file is created.
    ///
    /// # Errors
    /// The lock or a fact cannot be read; storage failure.
    pub(super) fn recovery_plan(
        &self,
        id: ObjectId,
        ports: &CleanPorts<'_>,
    ) -> Result<Recovered, BrotError> {
        let leader = self.leader_of(id)?;
        // Report-only writes nothing (FR-STAT-9), lock files included: it
        // asks whether another process holds the lock and takes none.
        let held = ports
            .locks
            .held_elsewhere(LockName::Object(leader))
            .map_err(|e| io(&ports.env.locks_dir(), &e))?;
        let g = self.gather(id)?;
        let a = self.decide_with_probes(&g, !held, ports)?;
        Ok(Recovered {
            leader: id,
            action: label(a).to_owned(),
            detail: json!({ "recovery": label(a), "would_change": !a.changes_nothing() }),
            changed: false,
            notes: vec![explain_with(
                id,
                a,
                g.restore_kind(),
                g.original().as_deref(),
            )],
            failure: None,
        })
    }

    /// Recover one claim group or `held` row under its lock; with
    /// `assume_lost` (the reason), end what normal recovery cannot.
    ///
    /// # Errors
    /// `BROT508` (lock held), `BROT503` (normal recovery applies, or a
    /// member that is not the leader), `BROT402` (an `--assume-lost`
    /// caller that is not `agent` or `human`), `BROT201` (an empty
    /// reason); the error of a fact that cannot be read; storage failure.
    pub(super) fn recover(
        &self,
        caller: &Caller,
        id: ObjectId,
        ports: &CleanPorts<'_>,
        assume_lost: Option<&str>,
    ) -> Result<Recovered, BrotError> {
        if let Some(reason) = assume_lost {
            if !caller.source.is_explicit() {
                return Err(BrotError::new(
                    ErrorCode::TrustRefused,
                    format!(
                        "--assume-lost needs an agent or human caller; {} {} caller cannot \
                         declare {id} lost",
                        if caller.source == crate::model::Source::Unattributed {
                            "an"
                        } else {
                            "a"
                        },
                        caller.source
                    ),
                ));
            }
            if reason.trim().is_empty() {
                return Err(BrotError::new(
                    ErrorCode::Usage,
                    "--assume-lost needs a non-empty --reason",
                ));
            }
        }
        let leader = self.leader_of(id)?;
        let guard = ports
            .locks
            .try_lock(LockName::Object(leader), LockMode::Exclusive)
            .map_err(|e| io(&ports.env.locks_dir(), &e))?;
        // One deferral around this object's recovery only (design §9.1
        // "Signals"; plan risk 1).
        let _defer = guard.as_ref().map(|_| ports.signals.defer());
        let g = self.gather(id)?;
        let decided = self.decide_with_probes(&g, guard.is_some(), ports)?;
        let actor = store::read(self.store, |r| {
            super::doctor_core::observed_actor(r, caller)
        })?;
        let mut notes = Vec::new();
        let done = if decided.changes_nothing() {
            decided
        } else {
            self.execute(caller, &actor, &g, decided, ports, &mut notes)?
        };
        let changed = !done.changes_nothing();
        if changed {
            self.sweep_rows(&g, ports, &mut notes);
        } else {
            notes.push(explain_with(
                id,
                done,
                g.restore_kind(),
                g.original().as_deref(),
            ));
        }
        let out = Recovered {
            leader: id,
            action: label(done).to_owned(),
            detail: json!({ "recovery": label(done) }),
            changed,
            notes,
            failure: None,
        };
        let Some(reason) = assume_lost else {
            return Ok(out);
        };
        match assume_lost_rule(done) {
            AssumeLost::LockHeld => Err(BrotError::new(
                ErrorCode::CleanClaimRefused,
                format!("{id} is locked by another brot process; nothing was changed"),
            )),
            AssumeLost::NotLeader(l) => Err(not_cleanable(format!(
                "{id} is a member of the claim group led by {l}; run --assume-lost {l}"
            ))),
            AssumeLost::NormalRecoveryApplies if changed => Err(not_cleanable(format!(
                "normal recovery applies: it ended {id} ({}); --assume-lost was not needed",
                out.action
            ))),
            AssumeLost::NormalRecoveryApplies => Err(not_cleanable(format!(
                "normal recovery applies: {id} has nothing that recovery reports and cannot end"
            ))),
            AssumeLost::Applies(_) | AssumeLost::AppliesToAnomaly(_) => {
                if let Some(code) = ports.signals.pending() {
                    return Err(BrotError::new(
                        code,
                        format!("interrupted; {id} was not declared lost"),
                    ));
                }
                self.assume_lost_tx(caller, &g, done, reason)
            }
        }
    }

    /// Carry out a changing action; returns the action that ended up
    /// applied (a failed move back or deletion falls back as
    /// [`Act::on_failure`] says).
    fn execute(
        &self,
        caller: &Caller,
        actor: &Actor,
        g: &Gathered,
        a: Act,
        ports: &CleanPorts<'_>,
        notes: &mut Vec<String>,
    ) -> Result<Act, BrotError> {
        let id = g.object.id;
        let row = g.row.as_ref();
        match a {
            Act::MoveBackThenRelease { to } => {
                let r = row.ok_or_else(no_row)?;
                if let Err(e) = capture::move_back(r, ports) {
                    notes.push(format!(
                        "the move back failed ({}); the item is at {}, its original path is {}",
                        e.message, r.quarantine_path, r.original_path
                    ));
                    return Ok(Act::Report(Stuck::CannotMoveBack));
                }
                ports.checkpoints.reach(Checkpoint::AfterMoveBack);
                self.release(actor, g, to, a)?;
            }
            Act::Release { to } => {
                self.release(actor, g, to, a)?;
                // A crashed remote-branch clean may have fetched its local
                // backup ref before `git push` succeeded; delete that
                // untracked ref best-effort so releasing leaves no orphan ref.
                if g.object.type_key == "branch"
                    && g.field("remote").is_some()
                    && let Some(repo) = g.field("repo")
                    && let Some(backup_ref) = g.claim.as_ref().and_then(|c| c.backup_ref.as_deref())
                {
                    let still_held = store::read(self.store, |r| {
                        r.backup_refs_for_object(id, &[BackupRefState::Held])
                    })
                    .is_ok_and(|rows| {
                        rows.iter()
                            .any(|b| b.repo_common_dir == repo && b.ref_name == backup_ref)
                    });
                    if !still_held
                        && let Ok(Some(sha)) =
                            refs::read_ref(Path::new(repo), backup_ref, ports.git)
                    {
                        let _ = refs::transaction_outcome(
                            Path::new(repo),
                            &[refs::RefUpdate::Delete {
                                name: backup_ref.to_owned(),
                                old: sha,
                            }],
                            ports.git,
                        );
                    }
                }
            }
            Act::FinishQuarantined { hard_not_started } => {
                if hard_not_started {
                    notes.push("the hard deletion did not start; the item is kept".to_owned());
                }
                self.finish(actor, g, End::Quarantined, a, ports)?;
            }
            Act::FinishCaptureDeletion => {
                let r = row.ok_or_else(no_row)?;
                match delete::delete_payload(r, ports) {
                    Ok(rep) => {
                        notes.extend(rep.left.iter().map(|p| format!("left: {}", p.display())));
                        self.finish(actor, g, End::Purged, a, ports)?;
                    }
                    Err(e) => {
                        notes.push(format!("the deletion failed again: {}", e.message));
                        let fallback = Act::FinishQuarantinedAfterFailedDeletion;
                        self.finish(actor, g, End::Quarantined, fallback, ports)?;
                        return Ok(fallback);
                    }
                }
            }
            Act::FinishCleaned => {
                self.finish(actor, g, End::Cleaned, a, ports)?;
                if g.object.type_key == "worktree"
                    && let Some(p) = g.field("path")
                    && FsPort::lstat(self.ports.fs, Path::new(p))
                        .ok()
                        .flatten()
                        .is_some()
                {
                    notes.push(format!("a directory is left over at {p}"));
                }
                // Best-effort prune of stale local remote-tracking ref after a
                // recovered remote-branch delete finished as `cleaned` (P31).
                if g.object.type_key == "branch"
                    && let (Some(repo), Some(remote), Some(branch_ref)) =
                        (g.field("repo"), g.field("remote"), g.field("ref"))
                    && let Some(name) = branch_ref.strip_prefix("refs/heads/")
                {
                    let tracking = format!("refs/remotes/{remote}/{name}");
                    if let Ok(Some(sha)) = refs::read_ref(Path::new(repo), &tracking, ports.git) {
                        let _ = refs::transaction_outcome(
                            Path::new(repo),
                            &[refs::RefUpdate::Delete {
                                name: tracking,
                                old: sha,
                            }],
                            ports.git,
                        );
                    }
                }
            }
            Act::EndNeedsValidation {
                reason,
                report_attempt_dirs,
            } => {
                if report_attempt_dirs {
                    notes.extend(self.attempt_dirs(g, ports));
                }
                self.end_needs_validation(actor, g, reason, a)?;
            }
            Act::FinishHeldPurge => {
                let r = row.ok_or_else(no_row)?;
                match delete::delete_payload(r, ports) {
                    Ok(rep) => {
                        notes.extend(rep.left.iter().map(|p| format!("left: {}", p.display())));
                        let linked: Vec<BackupRefRow> =
                            store::read(self.store, |sr| sr.backup_refs_for_quarantine_item(r.id))?
                                .into_iter()
                                .filter(|b| {
                                    b.object_id == id
                                        && b.state == BackupRefState::Held
                                        && b.restore_started_at.is_none()
                                })
                                .collect();
                        let mut purged_rows: Vec<BackupRefRow> = Vec::new();
                        for b in &linked {
                            match delete_backup_ref_in_git(b, ports) {
                                Ok(RefDeleteOutcome::Deleted) => purged_rows.push(b.clone()),
                                Ok(RefDeleteOutcome::AlreadyGone(msg)) => {
                                    purged_rows.push(b.clone());
                                    notes.push(msg);
                                }
                                Err(e) => notes.push(format!(
                                    "backup ref {} was not deleted: {}",
                                    b.ref_name, e.message
                                )),
                            }
                        }
                        let now = self.now();
                        store::write(self.store, |tx| {
                            // Lane B's rule: the row `purged`, the object `cleaned` unless
                            // something was recorded after the hold (by the action log).
                            self.purged_tx(tx, caller, r, &now)?;
                            for b in &purged_rows {
                                if let Some(cur) = tx.backup_ref(b.id)?
                                    && verify_backup_ref_purgeable(&cur, b, id).is_ok()
                                {
                                    tx.set_backup_ref_state(b.id, BackupRefState::Purged, &now)?;
                                }
                            }
                            // CF-4 / R1-ADVERSARIAL: detach any surviving held
                            // linked `backup_refs` onto a historical `disposed`
                            // ObjectId (clearing `quarantine_item_id`) so
                            // `db export -> db import` stays valid.
                            if !tx
                                .backup_refs_for_object(id, &[BackupRefState::Held])?
                                .is_empty()
                            {
                                let cur = require_object(tx, id)?;
                                self.detach_held_backup_refs_tx(tx, actor, &cur, &now)?;
                            }
                            self.fixed(tx, actor, id, a, Some(r), &now)
                        })?;
                    }
                    // A signal stopped the deletion: it is not a remainder that
                    // cannot be deleted, so it ends nothing.
                    Err(e) if is_signal(&e) => return Err(e),
                    Err(e) => {
                        notes.push(format!("the deletion failed again: {}", e.message));
                        return Ok(Act::Report(Stuck::DeletionRemainder));
                    }
                }
            }
            Act::ClearRestoreMarker => {
                let r = row.ok_or_else(no_row)?;
                let now = self.now();
                store::write(self.store, |tx| {
                    tx.set_quarantine_marker(r.id, QuarantineMarker::RestoreStarted, None)?;
                    if g.object.planes.ledger_state == LedgerState::Restoring {
                        let planes = ObjectPlanes {
                            intent: Intent::Ephemeral,
                            observed_state: ObservedState::Absent,
                            observed_confidence: Some(ObservedConfidence::Verified),
                            observed_fingerprint: g.object.planes.observed_fingerprint.clone(),
                            observed_reason: Some("quarantined by brot".to_owned()),
                            observed_at: Some(now.clone()),
                            ledger_state: LedgerState::Quarantined,
                        };
                        Self::refresh_planes(
                            tx,
                            id,
                            planes,
                            Some("quarantined by brot"),
                            None,
                            false,
                            &now,
                        )?;
                        // ADR-0001 §2.3.3: if a rolled-back legacy quarantined row
                        // still carries un-migrated pre-v16 post-hold registrations,
                        // split them onto a fresh live ObjectId now that the live slot
                        // is freed.
                        self.split_legacy_post_hold_on_rollback_tx(tx, id, &now)?;
                    }
                    self.fixed(tx, actor, id, a, Some(r), &now)
                })?;
            }
            Act::CompleteRestore => {
                let r = row.ok_or_else(no_row)?;
                let now = self.now();
                let linked = store::write(self.store, |tx| {
                    tx.set_quarantine_state(r.id, QuarantineState::Restored, &now)?;
                    let linked: Vec<BackupRefRow> = tx
                        .backup_refs_for_quarantine_item(r.id)?
                        .into_iter()
                        .filter(|b| b.state == BackupRefState::Held)
                        .collect();
                    for b in &linked {
                        tx.set_backup_ref_state(b.id, BackupRefState::Restored, &now)?;
                    }
                    let planes = ObjectPlanes {
                        intent: Intent::Ephemeral,
                        observed_state: ObservedState::Exists,
                        observed_confidence: Some(ObservedConfidence::Verified),
                        observed_fingerprint: g.object.planes.observed_fingerprint.clone(),
                        observed_reason: Some("restored from quarantine".to_owned()),
                        observed_at: Some(now.clone()),
                        ledger_state: LedgerState::None,
                    };
                    Self::refresh_planes(
                        tx,
                        id,
                        planes,
                        Some("restored from quarantine"),
                        None,
                        true,
                        &now,
                    )?;
                    self.log(
                        tx,
                        actor,
                        Action::Restore,
                        Some(id),
                        &json!({ "item": r.id.0, "to": r.original_path, "outcome": "recovered" }),
                        &now,
                    )?;
                    self.fixed(tx, actor, id, a, Some(r), &now)?;
                    Ok(linked)
                })?;
                best_effort_delete_backup_refs(&linked, ports);
            }
            Act::RollbackBackupRefRestore => {
                let now = self.now();
                store::write(self.store, |tx| {
                    let held = tx.backup_refs_for_object(id, &[BackupRefState::Held])?;
                    for b in &held {
                        if b.restore_started_at.is_some() {
                            tx.set_backup_ref_restore_started(b.id, None)?;
                        }
                    }
                    let planes = ObjectPlanes {
                        intent: Intent::Ephemeral,
                        observed_state: ObservedState::Unknown,
                        observed_confidence: None,
                        observed_fingerprint: g.object.planes.observed_fingerprint.clone(),
                        observed_reason: None,
                        observed_at: None,
                        ledger_state: LedgerState::Disposed,
                    };
                    Self::refresh_planes(
                        tx,
                        id,
                        planes,
                        Some("cleaned by brot"),
                        None,
                        false,
                        &now,
                    )?;
                    self.fixed(tx, actor, id, a, None, &now)
                })?;
            }
            Act::CompleteBackupRefRestore => {
                let now = self.now();
                let restored_refs = store::write(self.store, |tx| {
                    let held: Vec<BackupRefRow> = tx
                        .backup_refs_for_object(id, &[BackupRefState::Held])?
                        .into_iter()
                        .filter(|b| b.restore_started_at.is_some())
                        .collect();
                    for b in &held {
                        tx.set_backup_ref_state(b.id, BackupRefState::Restored, &now)?;
                    }
                    let planes = ObjectPlanes {
                        intent: Intent::Ephemeral,
                        observed_state: ObservedState::Exists,
                        observed_confidence: Some(ObservedConfidence::Verified),
                        observed_fingerprint: g.object.planes.observed_fingerprint.clone(),
                        observed_reason: Some("restored from backup ref".to_owned()),
                        observed_at: Some(now.clone()),
                        ledger_state: LedgerState::None,
                    };
                    Self::refresh_planes(
                        tx,
                        id,
                        planes,
                        Some("restored from backup ref"),
                        None,
                        true,
                        &now,
                    )?;
                    self.log(
                        tx,
                        actor,
                        Action::Restore,
                        Some(id),
                        &json!({ "kind": "backup-ref", "outcome": "recovered" }),
                        &now,
                    )?;
                    self.fixed(tx, actor, id, a, None, &now)?;
                    Ok(held)
                })?;
                best_effort_delete_backup_refs(&restored_refs, ports);
            }
            Act::LockHeld
            | Act::NotLeader(_)
            | Act::Nothing
            | Act::Report(_)
            | Act::Anomaly(_)
            | Act::FinishQuarantinedAfterFailedDeletion => {}
        }
        Ok(a)
    }

    /// The `doctor-fix` action every recovery appends.
    fn fixed(
        &self,
        tx: &mut dyn StoreTx,
        actor: &Actor,
        id: ObjectId,
        a: Act,
        row: Option<&QuarantineRow>,
        now: &str,
    ) -> Result<(), BrotError> {
        self.log(
            tx,
            actor,
            Action::DoctorFix,
            Some(id),
            &json!({ "recovery": label(a), "item": row.map(|r| r.id.0) }),
            now,
        )
        .map(drop)
    }

    /// "Release": with a claim row, §9's release path; without one, the
    /// `pending` row `abandoned` and the object `active` with
    /// `needs_validation`.
    fn release(&self, actor: &Actor, g: &Gathered, to: ReleaseTo, a: Act) -> Result<(), BrotError> {
        let id = g.object.id;
        let now = self.now();
        store::write(self.store, |tx| {
            match to {
                ReleaseTo::Prior => {
                    self.release_tx(tx, actor, id, ErrorCode::CleanClaimRefused, &now)?;
                }
                ReleaseTo::NeedsValidation(reason) => {
                    if let Some(r) = &g.row {
                        tx.set_quarantine_state(r.id, QuarantineState::Abandoned, &now)?;
                    }
                    Self::refresh(
                        tx,
                        id,
                        Some((Status::Active, reason)),
                        Some(true),
                        true,
                        &now,
                    )?;
                    let mut prov = tx.object(id)?.map(|o| o.provenance).unwrap_or_default();
                    prov.validation_reason = Some(crate::model::ValidationReason::Recovered);
                    tx.set_provenance(id, &prov)?;
                }
            }
            self.fixed(tx, actor, id, a, g.row.as_ref(), &now)
        })
    }

    /// "Finish": with a claim row, step 10d's `finish_tx` with `detail`
    /// `{"outcome":"recovered"}`; without one (the "Missing rows" table),
    /// the same final state written directly.
    fn finish(
        &self,
        actor: &Actor,
        g: &Gathered,
        end: End,
        a: Act,
        ports: &CleanPorts<'_>,
    ) -> Result<(), BrotError> {
        let id = g.object.id;
        let now = self.now();
        let detail = json!({ "outcome": "recovered", "recovery": label(a) });
        let backup_refs: Vec<NewBackupRef> = if let (Some(repo), Some(base)) = (
            g.field("repo"),
            g.claim.as_ref().and_then(|c| c.backup_ref.as_deref()),
        ) {
            refs::list_backup_group(Path::new(repo), base, ports.git)
                .unwrap_or_default()
                .into_iter()
                .map(|(ref_name, sha)| NewBackupRef {
                    object_id: id,
                    quarantine_item_id: None,
                    repo_common_dir: repo.to_owned(),
                    ref_name,
                    sha,
                    now: now.clone(),
                })
                .collect()
        } else {
            Vec::new()
        };
        store::write(self.store, |tx| {
            if g.claim.is_some() {
                self.finish_tx(
                    tx,
                    actor,
                    id,
                    end,
                    FinishCloseMode::BrotDisposed,
                    &detail,
                    &backup_refs,
                    &now,
                )?;
            } else {
                let (state, status, why) = match end {
                    End::Quarantined => (
                        QuarantineState::Held,
                        Status::Quarantined,
                        "quarantined by brot",
                    ),
                    End::Purged | End::Cleaned => {
                        (QuarantineState::Purged, Status::Cleaned, "cleaned by brot")
                    }
                };
                if let Some(r) = &g.row {
                    tx.set_quarantine_state(r.id, state, &now)?;
                }
                if matches!(end, End::Purged | End::Cleaned) {
                    tx.set_close_metadata(id, &CloseMetadata::NONE)?;
                }
                Self::refresh(tx, id, Some((status, why)), None, true, &now)?;
                self.log(tx, actor, Action::Clean, Some(id), &detail, &now)?;
            }
            self.fixed(tx, actor, id, a, g.row.as_ref(), &now)
        })
    }

    /// End the claim group as `active` with `needs_validation`.
    fn end_needs_validation(
        &self,
        actor: &Actor,
        g: &Gathered,
        reason: &str,
        a: Act,
    ) -> Result<(), BrotError> {
        let id = g.object.id;
        let now = self.now();
        store::write(self.store, |tx| {
            let claims = tx.claims(Some(id))?;
            let members: Vec<ObjectId> = if claims.is_empty() {
                vec![id]
            } else {
                claims.iter().map(|c| c.object_id).collect()
            };
            if let Some(r) = tx
                .live_quarantine_item(id)?
                .filter(|r| r.state == QuarantineState::Pending)
            {
                tx.set_quarantine_state(r.id, QuarantineState::Abandoned, &now)?;
            }
            if !claims.is_empty() {
                take_pending_bundle(tx, id)?;
                tx.delete_claims(id)?;
            }
            for m in members {
                if let Some(cur) = tx.object(m)? {
                    tx.set_provenance(
                        m,
                        &crate::model::ObjectProvenance {
                            validation_reason: Some(crate::model::ValidationReason::Recovered),
                            ..cur.provenance
                        },
                    )?;
                }
                Self::refresh(
                    tx,
                    m,
                    Some((Status::Active, reason)),
                    Some(true),
                    true,
                    &now,
                )?;
            }
            if !claims.is_empty() {
                self.log(
                    tx,
                    actor,
                    Action::Clean,
                    Some(id),
                    &json!({ "outcome": "recovered", "needs_validation": true, "reason": reason }),
                    &now,
                )?;
            }
            self.fixed(tx, actor, id, a, g.row.as_ref(), &now)
        })
    }

    /// Every attempt directory under `<area>/<machine_id>/<obj-id>/` of
    /// both areas, reported and never deleted ("Missing rows", row 2).
    fn attempt_dirs(&self, g: &Gathered, ports: &CleanPorts<'_>) -> Vec<String> {
        let Ok(mid) = store::read(self.store, |r| r.machine_id()) else {
            return Vec::new();
        };
        let original = g.original();
        let mut out = Vec::new();
        for area in areas_without_row(original.as_deref(), ports.env) {
            let dir = area.join(&mid).join(g.object.id.0.to_string());
            if let Ok(entries) = FsPort::dir_entries(self.ports.fs, &dir) {
                for (name, _) in entries {
                    out.push(format!(
                        "attempt directory kept: {}",
                        dir.join(name).display()
                    ));
                }
            }
        }
        out
    }

    /// "Empty directories" for the areas this object's row can have used,
    /// under the lock the caller holds.
    fn sweep_rows(&self, g: &Gathered, ports: &CleanPorts<'_>, notes: &mut Vec<String>) {
        let scope = SweepScope {
            object: Some(g.object.id),
            areas: sweep_areas(g, ports.env),
        };
        if let Ok(rep) = store::read(self.store, |r| sweep::run(&scope, ports, r)) {
            notes.extend(
                rep.left
                    .iter()
                    .map(|p| format!("left for a person: {}", p.display())),
            );
        }
    }

    /// "Empty directories" in every `doctor --fix` run (design §8.3), for
    /// every row of this registry in any state, each under its object's
    /// lock; an object whose lock is held is left to a later run.
    /// Returns the brot-owned directories left for a person.
    pub(super) fn sweep_all(&self, ports: &CleanPorts<'_>) -> Vec<PathBuf> {
        let Ok(rows) = store::read(self.store, |r| r.quarantine_items(&[])) else {
            return Vec::new();
        };
        let mut left = Vec::new();
        let mut done: Vec<ObjectId> = Vec::new();
        for row in &rows {
            if done.contains(&row.object_id) {
                continue;
            }
            done.push(row.object_id);
            let Ok(Some(_lock)) = ports
                .locks
                .try_lock(LockName::Object(row.object_id), LockMode::Exclusive)
            else {
                continue;
            };
            let mut areas = Vec::new();
            for r in rows.iter().filter(|r| r.object_id == row.object_id) {
                areas.extend(areas_of(r, ports.env));
            }
            let scope = SweepScope {
                object: Some(row.object_id),
                areas,
            };
            if let Ok(rep) = store::read(self.store, |r| sweep::run(&scope, ports, r)) {
                left.extend(rep.left);
            }
        }
        left.sort();
        left.dedup();
        left
    }

    /// What a sweep would leave for a person, read only (report-only
    /// `doctor`, design §9.6): in every area a row of this registry can
    /// have used, each attempt directory under `<machine_id>/<obj-id>/`
    /// that no live row needs and that holds more than `record.json` and an
    /// empty `item/`. Takes no lock, creates and removes nothing.
    pub(super) fn left_for_a_person(&self, ports: &CleanPorts<'_>) -> Vec<PathBuf> {
        use crate::clean::quarantine::layout::{AREA_FILE, ITEM_DIR, RECORD_FILE};
        let Ok((rows, live, mid)) = store::read(self.store, |r| {
            Ok((
                r.quarantine_items(&[])?,
                r.quarantine_items(&[QuarantineState::Pending, QuarantineState::Held])?,
                r.machine_id()?,
            ))
        }) else {
            return Vec::new();
        };
        let fs = self.ports.fs;
        let names = |dir: &Path| -> Vec<std::ffi::OsString> {
            FsPort::dir_entries(fs, dir)
                .map(|v| v.into_iter().map(|(n, _)| n).collect())
                .unwrap_or_default()
        };
        let mut areas: Vec<PathBuf> = vec![ports.env.central_area()];
        for r in &rows {
            areas.extend(areas_of(r, ports.env));
        }
        areas.sort();
        areas.dedup();
        let mut left = Vec::new();
        for area in areas {
            let machine = area.join(&mid);
            for obj in names(&machine) {
                if obj == AREA_FILE {
                    continue;
                }
                let obj_dir = machine.join(&obj);
                for n in names(&obj_dir) {
                    let attempt = obj_dir.join(&n);
                    if live
                        .iter()
                        .any(|r| Path::new(&r.quarantine_path).starts_with(&attempt))
                    {
                        continue;
                    }
                    let only_shell = names(&attempt).iter().all(|e| {
                        e == RECORD_FILE || (e == ITEM_DIR && names(&attempt.join(e)).is_empty())
                    });
                    if !only_shell {
                        left.push(attempt);
                    }
                }
            }
        }
        left
    }

    /// The `--assume-lost` transaction (design §8.3, ADR-0001 §2.2 item 5):
    /// the live row `abandoned`; the group's claim rows deleted; members that
    /// already owned the live slot take their status from `locate`, while
    /// non-live (`quarantined`) lifetimes always end `Unknown / Abandoned`
    /// (`gone`); one `doctor-fix` action with `{"assume_lost":true}`.
    /// No file is moved or deleted.
    fn assume_lost_tx(
        &self,
        caller: &Caller,
        g: &Gathered,
        reported: Act,
        reason: &str,
    ) -> Result<Recovered, BrotError> {
        let id = g.object.id;
        let members: Vec<ObjectId> = store::read(self.store, |r| r.claims(Some(id)))?
            .iter()
            .map(|c| c.object_id)
            .collect();
        let members = if members.is_empty() {
            vec![id]
        } else {
            members
        };
        let mut found = Vec::new();
        for m in &members {
            let present = if *m == id {
                self.located(g) == Existence::Exists
            } else {
                self.located(&self.gather(*m)?) == Existence::Exists
            };
            found.push((*m, present));
        }
        let why = format!("assumed lost: {reason}");
        let item = g.row.as_ref().map(|r| r.quarantine_path.clone());
        let now = self.now();
        let detail = json!({
            "assume_lost": true,
            "reason": reason,
            "state": label(reported),
            "item": item,
            "members": members.iter().map(ToString::to_string).collect::<Vec<_>>(),
        });
        let detached_ids = store::write(self.store, |tx| {
            // An explicit write: the caller's session is created or revived
            // and recorded (coordinator's decision), unlike plain recovery.
            let actor = self.actor(tx, caller, &now)?;
            let abandoned_quarantine = if let Some(r) = tx.live_quarantine_item(id)? {
                tx.set_quarantine_state(r.id, QuarantineState::Abandoned, &now)?;
                true
            } else {
                false
            };
            // ADR-0001 §2.2 item 5: when `--assume-lost` abandons a `quarantined`
            // or `restoring` worktree archive OR ends a standalone `backup_refs`
            // restore (`ledger_state == Restoring` with no active quarantine item),
            // detach every still-`held` `backup_refs` generation onto its own
            // dedicated historical `disposed` `ObjectId` in the SAME transaction
            // (clearing `quarantine_item_id = NULL` and `restore_started_at = NULL`
            // and logging `backup_ref_detached`) whether the object ends `abandoned`
            // or `active`.
            let src_obj = require_object(tx, id)?;
            let should_detach_backups =
                abandoned_quarantine || src_obj.planes.ledger_state == LedgerState::Restoring;
            let detached = if should_detach_backups {
                self.detach_held_backup_refs_tx(tx, &actor, &src_obj, &now)?
            } else {
                Vec::new()
            };
            take_pending_bundle(tx, id)?;
            tx.delete_claims(id)?;
            for (m, present) in &found {
                let starts_live = tx.object(*m)?.is_some_and(|o| {
                    matches!(
                        o.planes.ledger_state,
                        LedgerState::Claiming | LedgerState::Restoring
                    )
                });
                if *present && starts_live {
                    let planes = ObjectPlanes {
                        intent: Intent::Ephemeral,
                        observed_state: ObservedState::Exists,
                        observed_confidence: Some(ObservedConfidence::Verified),
                        observed_fingerprint: None,
                        observed_reason: Some(why.clone()),
                        observed_at: Some(now.clone()),
                        ledger_state: LedgerState::None,
                    };
                    Self::refresh_planes(tx, *m, planes, Some(&why), Some(true), true, &now)?;
                    let mut prov = tx.object(*m)?.map(|o| o.provenance).unwrap_or_default();
                    prov.validation_reason = Some(crate::model::ValidationReason::Recovered);
                    tx.set_provenance(*m, &prov)?;
                } else {
                    let planes = ObjectPlanes {
                        intent: Intent::Ephemeral,
                        observed_state: ObservedState::Unknown,
                        observed_confidence: None,
                        observed_fingerprint: None,
                        observed_reason: None,
                        observed_at: None,
                        ledger_state: LedgerState::Abandoned,
                    };
                    tx.set_close_metadata(*m, &CloseMetadata::NONE)?;
                    Self::refresh_planes(tx, *m, planes, Some(&why), None, true, &now)?;
                }
            }
            let mut log_detail = detail.clone();
            if !detached.is_empty() {
                log_detail["detached_backup_objects"] =
                    json!(detached.iter().map(ToString::to_string).collect::<Vec<_>>());
            }
            self.log(tx, &actor, Action::DoctorFix, Some(id), &log_detail, &now)?;
            Ok(detached)
        })?;
        let mut notes = vec![explain_with(
            id,
            reported,
            g.restore_kind(),
            g.original().as_deref(),
        )];
        if let Some(p) = item {
            notes.push(format!(
                "the item is left where it is: {p}; its record.json says where it came from; \
                 move or delete it by hand"
            ));
        }
        for hist_id in &detached_ids {
            notes.push(format!(
                "held backup ref detached onto {hist_id}; restore with 'brot object restore {hist_id}'"
            ));
        }
        let mut out_detail = detail;
        if !detached_ids.is_empty() {
            out_detail["detached_backup_objects"] = json!(
                detached_ids
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            );
        }
        Ok(Recovered {
            leader: id,
            action: "assumed-lost".to_owned(),
            detail: out_detail,
            changed: true,
            notes,
            failure: None,
        })
    }
}

#[cfg(test)]
pub(super) mod tests;
