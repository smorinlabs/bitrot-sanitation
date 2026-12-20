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

use super::quarantine::{
    RefDeleteOutcome, areas_of, best_effort_delete_backup_refs, delete_backup_ref_in_git,
};
use super::{Actor, Services, require_object};
use crate::clean::git::{Listing, ref_exists, refs, worktree_listing};
use crate::clean::quarantine::sweep::{self, SweepScope};
use crate::clean::quarantine::{capture, delete, identity};
use crate::clean::recovery::{
    Action as Act, AssumeLost, ClaimFacts, Decision, Facts, Located, Probe, ReleaseTo, RepoProbe,
    RowFacts, RowState, Stuck, assume_lost as assume_lost_rule, claim_kind, decide,
};
use crate::clean::{Checkpoint, End};
use crate::context::Caller;
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    Action, BackupRefId, BackupRefRow, BackupRefState, ClaimRow, Intent, LedgerState, NewBackupRef,
    ObjectId, ObjectPlanes, ObjectRow, ObservedConfidence, ObservedState, QuarantineMarker,
    QuarantineRow, QuarantineState, Status,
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
    }
}

/// One sentence for a person about an action.
fn explain(id: ObjectId, a: Act) -> String {
    match a {
        Act::LockHeld => "a clean, restore or purge is running; nothing was changed".into(),
        Act::NotLeader(l) => format!("member of the claim group led by {l}; recovered with it"),
        Act::Nothing => "nothing to recover".into(),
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
            evidence: None,
            worktree_listed: None,
            backup_ref: None,
            remote_branch_exists: None,
            located: None,
        }
    }
}

impl Services<'_> {
    fn gather(&self, id: ObjectId) -> Result<Gathered, BrotError> {
        let (object, claim, row) = store::read(self.store, |r| {
            Ok((
                require_object(r, id)?,
                r.claim(id)?,
                r.live_quarantine_item(id)?,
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
            locator,
        })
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
            notes: vec![explain(id, a)],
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
        let actor = store::read(self.store, |r| super::doctor::observed_actor(r, caller))?;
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
            notes.push(explain(id, done));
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
                                .filter(|b| b.state == BackupRefState::Held)
                                .collect();
                        let mut purged_ids: Vec<BackupRefId> = Vec::new();
                        for b in &linked {
                            match delete_backup_ref_in_git(b, ports) {
                                Ok(RefDeleteOutcome::Deleted) => purged_ids.push(b.id),
                                Ok(RefDeleteOutcome::AlreadyGone(msg)) => {
                                    purged_ids.push(b.id);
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
                            for bid in &purged_ids {
                                tx.set_backup_ref_state(*bid, BackupRefState::Purged, &now)?;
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
                    Self::refresh(
                        tx,
                        id,
                        Some((Status::Active, "restored from quarantine")),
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
                self.finish_tx(tx, actor, id, end, false, &detail, &backup_refs, &now)?;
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
        store::write(self.store, |tx| {
            if let Some(r) = tx.live_quarantine_item(id)? {
                tx.set_quarantine_state(r.id, QuarantineState::Abandoned, &now)?;
            }
            tx.delete_claims(id)?;
            for (m, present) in &found {
                let starts_live = tx.object(*m)?.is_some_and(|o| o.is_live_locator());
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
                    Self::refresh_planes(tx, *m, planes, Some(&why), None, true, &now)?;
                }
            }
            // An explicit write: the caller's session is created or revived
            // and recorded (coordinator's decision), unlike plain recovery.
            let actor = self.actor(tx, caller, &now)?;
            self.log(tx, &actor, Action::DoctorFix, Some(id), &detail, &now)
                .map(drop)
        })?;
        let mut notes = vec![explain(id, reported)];
        if let Some(p) = item {
            notes.push(format!(
                "the item is left where it is: {p}; its record.json says where it came from; \
                 move or delete it by hand"
            ));
        }
        Ok(Recovered {
            leader: id,
            action: "assumed-lost".to_owned(),
            detail,
            changed: true,
            notes,
            failure: None,
        })
    }
}

#[cfg(test)]
pub(super) mod tests;
