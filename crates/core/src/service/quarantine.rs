//! `brot quarantine list`, `brot quarantine purge` and `brot object
//! restore` (design §9.5 "Restore and purge"). Lane B.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::json;

use super::{Actor, Services, require_object};
use crate::clean::effects::worktree_archive;
use crate::clean::git::branch as git_branch;
use crate::clean::git::call;
use crate::clean::git::refs::{self, RefUpdate, TxOutcome};
use crate::clean::git::{Listing, worktree_listing};
use crate::clean::quarantine::capture::{self, rename_back};
use crate::clean::quarantine::delete::{self, Hooks, delete_attempt};
use crate::clean::quarantine::identity::{self, Evidence};
use crate::clean::quarantine::layout::{ITEM_DIR, Place, changed, io_err};
use crate::clean::quarantine::sweep::{self, SweepScope};
use crate::clean::{AreaKind, Checkpoint, contained};
use crate::context::Caller;
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    Action, BackupRefId, BackupRefRow, BackupRefState, Intent, LedgerState, NewBackupRef, ObjectId,
    ObjectPlanes, ObservedConfidence, ObservedState, QuarantineItemId, QuarantineMarker,
    QuarantineRow, QuarantineState, Status,
};
use crate::ports::{CleanPorts, FsAtPort, GitClass, LockGuard, LockMode, LockName, OpenDir};
use crate::store::{self, StoreTx};

/// Automatic retention is machine-wide. Only a manual selection
/// checks the calling session's authority over the individual objects.
#[derive(Clone, Copy)]
enum PurgeScope<'a> {
    Configured,
    Manual(Option<super::RecoveryProbe<'a>>),
}

/// One `held` row, as `quarantine list` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeldItem {
    /// The object.
    pub object: ObjectId,
    /// The row.
    pub item: QuarantineItemId,
    /// Where it came from.
    pub original_path: String,
    /// Where it is.
    pub quarantine_path: String,
    /// Which area holds it.
    pub area: AreaKind,
    /// When it was captured.
    pub moved_at: Option<String>,
    /// Recorded payload size in bytes (migration 9, P29).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<i64>,
}

/// One `held` Git backup ref, as `quarantine list` shows it (P28).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeldBackupRef {
    /// A protected independent bundle is never an age or size eviction candidate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protected_bundle: Option<String>,
    /// The `backup_refs` row ID.
    pub id: BackupRefId,
    /// The object whose clean created this backup ref.
    pub object: ObjectId,
    /// The linked worktree archive `quarantine_items` row, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quarantine_item: Option<QuarantineItemId>,
    /// The repository's git common directory.
    pub repo: String,
    /// Full ref name (`refs/brot/backup/<obj-id>/<k>` or `.private/...`).
    pub ref_name: String,
    /// Commit OID the ref points to.
    pub sha: String,
    /// When the backup ref was recorded (RFC 3339 UTC).
    pub created_at: String,
    /// Age relative to the current clock (`0s`, `5m`, `2h`, `3d`).
    pub age: String,
    /// Command to restore the object (`brot object restore <id>`).
    pub restore_command: String,
}

/// What `quarantine list` returns: held quarantine items and held Git backup
/// refs (P28). Serializes with `held` preserved for backwards compatibility
/// and `backup_refs` alongside it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct QuarantineList {
    /// Held `quarantine_items` rows.
    pub held: Vec<HeldItem>,
    /// Held `backup_refs` rows.
    pub backup_refs: Vec<HeldBackupRef>,
}

/// One `backup_refs` row purged (or that would be under `--dry-run`, P28).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PurgedBackupRef {
    /// The `backup_refs` row ID.
    pub id: BackupRefId,
    /// The object.
    pub object: ObjectId,
    /// The linked worktree archive `quarantine_items` row, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quarantine_item: Option<QuarantineItemId>,
    /// The repository's git common directory.
    pub repo: String,
    /// Full ref name.
    pub ref_name: String,
    /// Commit OID.
    pub sha: String,
    /// Explanation when the repo was missing or the ref was already absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Outcome of deleting a tracked `backup_refs` row in Git.
pub(super) enum RefDeleteOutcome {
    /// Compare-and-delete committed cleanly.
    Deleted,
    /// Repository directory is missing or ref is already absent; safe to mark `purged`.
    AlreadyGone(String),
}

/// Delete one tracked `backup_refs` row in Git using atomic compare-and-delete
/// (`git update-ref --stdin` with `option no-deref`). Never runs `git gc`.
pub(super) fn delete_backup_ref_in_git(
    row: &BackupRefRow,
    ports: &CleanPorts<'_>,
) -> Result<RefDeleteOutcome, BrotError> {
    let repo = Path::new(&row.repo_common_dir);
    let at: &dyn FsAtPort = ports.fs;
    match OpenDir::open(at, repo) {
        Ok(_dir) => {}
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(RefDeleteOutcome::AlreadyGone(format!(
                "repository {} is missing; marked purged",
                repo.display()
            )));
        }
        Err(e) => return Err(io_err(repo, &e)),
    }
    match refs::read_ref(repo, &row.ref_name, ports.git)? {
        None => {
            return Ok(RefDeleteOutcome::AlreadyGone(format!(
                "backup ref {} was already absent in {}; marked purged",
                row.ref_name,
                repo.display()
            )));
        }
        Some(found) if found != row.sha => {
            return Err(changed(format!(
                "backup ref {} points at {found}, not {}; left untouched",
                row.ref_name, row.sha
            )));
        }
        Some(_) => {}
    }
    let outcome = refs::transaction_outcome(
        repo,
        &[RefUpdate::Delete {
            name: row.ref_name.clone(),
            old: row.sha.clone(),
        }],
        ports.git,
    );
    match outcome {
        TxOutcome::Committed => Ok(RefDeleteOutcome::Deleted),
        TxOutcome::Aborted(e) => match refs::read_ref(repo, &row.ref_name, ports.git)? {
            None => Ok(RefDeleteOutcome::AlreadyGone(format!(
                "backup ref {} was already absent in {}; marked purged",
                row.ref_name,
                repo.display()
            ))),
            Some(found) if found != row.sha => Err(changed(format!(
                "backup ref {} points at {found}, not {}; left untouched",
                row.ref_name, row.sha
            ))),
            Some(_) => Err(e),
        },
        TxOutcome::Uncertain(e) => match refs::read_ref(repo, &row.ref_name, ports.git)? {
            None => Ok(RefDeleteOutcome::Deleted),
            Some(_) => Err(e),
        },
    }
}

/// Best-effort deletion of restored backup refs in Git after DB commit.
/// Uses [`delete_backup_ref_in_git`] so compare-and-delete still protects
/// against removing a repointed ref.
pub(super) fn best_effort_delete_backup_refs(rows: &[BackupRefRow], ports: &CleanPorts<'_>) {
    for row in rows {
        let _ = delete_backup_ref_in_git(row, ports);
    }
}

fn compact_age(created_at: &str, now: jiff::Timestamp) -> String {
    let Ok(ts) = created_at.parse::<jiff::Timestamp>() else {
        return "unknown".to_owned();
    };
    let secs = now.duration_since(ts).as_secs().max(0);
    match secs {
        ..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        3600..86_400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

fn held_backup_ref(row: &BackupRefRow, now: jiff::Timestamp) -> HeldBackupRef {
    HeldBackupRef {
        protected_bundle: None,
        id: row.id,
        object: row.object_id,
        quarantine_item: row.quarantine_item_id,
        repo: row.repo_common_dir.clone(),
        ref_name: row.ref_name.clone(),
        sha: row.sha.clone(),
        created_at: row.created_at.clone(),
        age: compact_age(&row.created_at, now),
        restore_command: format!("brot object restore {}", row.object_id),
    }
}

fn purged_backup_ref(row: &BackupRefRow, note: Option<String>) -> PurgedBackupRef {
    PurgedBackupRef {
        id: row.id,
        object: row.object_id,
        quarantine_item: row.quarantine_item_id,
        repo: row.repo_common_dir.clone(),
        ref_name: row.ref_name.clone(),
        sha: row.sha.clone(),
        note,
    }
}

/// One `quarantine purge` command line.
pub struct PurgeRequest<'a> {
    /// `--older-than`; `None` is the retention window.
    pub older_than: Option<jiff::SignedDuration>,
    /// `--dry-run`.
    pub dry_run: bool,
    /// `--yes`.
    pub yes: bool,
    /// `--no-input`.
    pub no_input: bool,
    /// Whether stdin is a terminal.
    pub stdin_tty: bool,
    /// `<id>…`: purge these objects' rows now, whatever their age.
    pub ids: &'a [ObjectId],
    /// The retention window (`delete.quarantine-retention`).
    pub retention: jiff::SignedDuration,
    /// Optional size cap (`delete.quarantine-max-size`); `None` disables
    /// oldest-first size eviction. Ignored when `older_than` or `ids` is set.
    pub max_size_bytes: Option<u64>,
    /// Show what will be purged on stderr and read a yes or no.
    pub confirm: &'a dyn Fn(&str) -> Result<bool, BrotError>,
}

/// The result of one purge.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct PurgeReport {
    /// Rows purged (or, under `--dry-run`, that would be).
    pub purged: Vec<HeldItem>,
    /// Git backup refs purged (or, under `--dry-run`, that would be; P28).
    pub purged_backup_refs: Vec<PurgedBackupRef>,
    /// Rows skipped, with the code and the reason (the command exits 1).
    pub skipped: Vec<(ObjectId, &'static str, String)>,
    /// Whether the command named exactly one object (`purge <id>`): a
    /// skip then exits with its own code.
    #[serde(skip)]
    pub single: bool,
    /// `--dry-run`: nothing was purged.
    pub dry_run: bool,
    /// Brot-owned directories that are not empty and that no live row
    /// needs, left for a person.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<PathBuf>,
}

/// Shared `ObjectPlanes` for Phase R1 atomic `restoring` reservation
/// (ADR-0001 §2.3.3).
fn restoring_planes(existing: &ObjectPlanes, reason: &str, now: &str) -> ObjectPlanes {
    ObjectPlanes {
        intent: Intent::Ephemeral,
        observed_state: ObservedState::Unknown,
        observed_confidence: None,
        observed_fingerprint: existing.observed_fingerprint.clone(),
        observed_reason: Some(reason.to_owned()),
        observed_at: Some(now.to_owned()),
        ledger_state: LedgerState::Restoring,
    }
}

/// Shared `ObjectPlanes` for Phase R3 finalized restore (`Exists / Verified / None`).
fn restored_live_planes(existing: &ObjectPlanes, reason: &str, now: &str) -> ObjectPlanes {
    ObjectPlanes {
        intent: Intent::Ephemeral,
        observed_state: ObservedState::Exists,
        observed_confidence: Some(ObservedConfidence::Verified),
        observed_fingerprint: existing.observed_fingerprint.clone(),
        observed_reason: Some(reason.to_owned()),
        observed_at: Some(now.to_owned()),
        ledger_state: LedgerState::None,
    }
}

/// Shared `ObjectPlanes` when rolling a `quarantine_items` restore back to `quarantined`.
fn rollback_quarantined_planes(existing: &ObjectPlanes, now: &str) -> ObjectPlanes {
    ObjectPlanes {
        intent: Intent::Ephemeral,
        observed_state: ObservedState::Absent,
        observed_confidence: Some(ObservedConfidence::Verified),
        observed_fingerprint: existing.observed_fingerprint.clone(),
        observed_reason: Some("quarantined by brot".to_owned()),
        observed_at: Some(now.to_owned()),
        ledger_state: LedgerState::Quarantined,
    }
}

/// Shared `ObjectPlanes` when rolling a standalone `backup_refs` restore back to `disposed`.
fn rollback_disposed_planes(existing: &ObjectPlanes) -> ObjectPlanes {
    ObjectPlanes {
        intent: Intent::Ephemeral,
        observed_state: existing.observed_state,
        observed_confidence: existing.observed_confidence,
        observed_fingerprint: existing.observed_fingerprint.clone(),
        observed_reason: existing.observed_reason.clone(),
        observed_at: existing.observed_at.clone(),
        ledger_state: LedgerState::Disposed,
    }
}

/// 4-part `backup_refs` purge ownership, identity, held-state, and
/// restore-in-progress guard (ADR-0001 §2.3.4).
pub(super) fn verify_backup_ref_purgeable(
    current: &BackupRefRow,
    candidate: &BackupRefRow,
    owner: ObjectId,
) -> Result<(), BrotError> {
    if current.object_id != owner {
        return Err(changed(format!(
            "backup ref {} was detached from {owner} onto {}",
            candidate.id, current.object_id
        )));
    }
    if current.repo_common_dir != candidate.repo_common_dir
        || current.ref_name != candidate.ref_name
        || current.sha != candidate.sha
    {
        return Err(changed(format!(
            "backup ref {} changed identity since selection; left untouched",
            candidate.id
        )));
    }
    if current.state != BackupRefState::Held {
        return Err(changed(format!(
            "backup ref {} is no longer held",
            candidate.id
        )));
    }
    if current.restore_started_at.is_some() {
        return Err(changed(format!(
            "backup ref {} has an unfinished restore; run 'brot doctor --fix --object {owner}' first",
            candidate.id
        )));
    }
    Ok(())
}

fn held_item(row: &QuarantineRow, env: &crate::clean::CleanEnv) -> HeldItem {
    let area = Place::parse(Path::new(&row.quarantine_path), row.object_id, row.id, env)
        .map(|p| p.kind)
        .unwrap_or_else(|_| {
            if row.quarantine_path.contains(&env.beside_area_name()) {
                AreaKind::BesideItem
            } else {
                AreaKind::Central
            }
        });
    HeldItem {
        object: row.object_id,
        item: row.id,
        original_path: row.original_path.clone(),
        quarantine_path: row.quarantine_path.clone(),
        area,
        moved_at: row.moved_at.clone(),
        size_bytes: row.size_bytes,
    }
}

/// Decision made after a CLI command completes for opportunistic quarantine
/// maintenance (P29).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoPurgeAction {
    /// No quarantine work to do, or suppressed by mode/command/flags.
    None,
    /// Spawn the detached background `brot quarantine purge --yes` child.
    SpawnBackground,
    /// Write one concise notice line to `stderr`.
    Notify(String),
}

/// Gate flags controlling whether opportunistic auto-purge or `notify` may act
/// after a CLI command (P29).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoPurgeEvalOptions {
    /// Whether this command is allowed to spawn a detached background purge.
    pub allow_background: bool,
    /// Whether this command is allowed to emit a `notify` stderr line.
    pub allow_notify: bool,
    /// `--quiet` suppresses `notify` notices.
    pub quiet: bool,
    /// Whether `stderr` is attached to a terminal.
    pub stderr_tty: bool,
}

/// Evaluate whether an eligible CLI command should spawn background auto-purge
/// or print a concise `stderr` notice, using one read-only SQLite summary
/// query with zero filesystem traversal (P29). Fails open to
/// [`AutoPurgeAction::None`] on any read error so a CLI command is never
/// disrupted.
#[must_use]
pub fn evaluate_auto_purge(
    store: &dyn crate::store::Store,
    clock: &dyn crate::ports::Clock,
    config: &crate::config::Config,
    opts: AutoPurgeEvalOptions,
) -> AutoPurgeAction {
    use crate::config::AutoPurgeMode;

    match config.delete.auto_purge {
        AutoPurgeMode::Off => return AutoPurgeAction::None,
        AutoPurgeMode::OnWrite if !opts.allow_background => return AutoPurgeAction::None,
        AutoPurgeMode::Notify
            if !opts.allow_notify
                || opts.quiet
                || (!opts.stderr_tty && !config.delete.notify_when_non_tty) =>
        {
            return AutoPurgeAction::None;
        }
        AutoPurgeMode::OnWrite | AutoPurgeMode::Notify => {}
    }

    let now = clock.now();
    let Ok(cutoff) = now.checked_sub(config.delete.quarantine_retention.duration) else {
        return AutoPurgeAction::None;
    };
    let cutoff_str = crate::model::format_ts(cutoff);
    let max_size = config.delete.quarantine_max_size.bytes;
    let Ok(summary) = store::read(store, |r| r.quarantine_summary(&cutoff_str, max_size)) else {
        return AutoPurgeAction::None;
    };
    if !summary.has_work() {
        return AutoPurgeAction::None;
    }

    match config.delete.auto_purge {
        AutoPurgeMode::Off => AutoPurgeAction::None,
        AutoPurgeMode::OnWrite => AutoPurgeAction::SpawnBackground,
        AutoPurgeMode::Notify => format_notify_line(&summary, now, config)
            .map_or(AutoPurgeAction::None, AutoPurgeAction::Notify),
    }
}

/// Format one concise single-line `stderr` notice for `delete.auto-purge = "notify"` (P29).
#[must_use]
pub fn format_notify_line(
    summary: &crate::model::QuarantineSummary,
    now: jiff::Timestamp,
    config: &crate::config::Config,
) -> Option<String> {
    if !summary.has_work() {
        return None;
    }
    let items = summary.ready_items();
    let refs = summary.expired_backup_refs;
    let subject = match (items, refs) {
        (0, r) => format!("{r} backup ref(s)"),
        (i, 0) => format!("{i} item(s)"),
        (i, r) => format!("{i} item(s) and {r} backup ref(s)"),
    };

    let retention = &config.delete.quarantine_retention.text;
    let held_size = crate::config::format_bytes(summary.total_size_bytes);
    let max_cap = &config.delete.quarantine_max_size.text;

    let oldest_expired = match (
        summary.oldest_expired_moved_at.as_deref(),
        summary.oldest_expired_backup_ref_at.as_deref(),
    ) {
        (Some(a), Some(b)) => Some(if a <= b { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    let mut details: Vec<String> = Vec::new();
    if let Some(oldest) = oldest_expired {
        details.push(format!(
            "oldest {} past {retention} retention",
            compact_age(oldest, now)
        ));
    }

    if summary.size_evict_items > 0 {
        details.push(format!("{held_size} held exceeds {max_cap} cap"));
    } else if summary.held_items > 0 {
        details.push(format!("{held_size} held"));
    }

    let detail = if details.is_empty() {
        String::new()
    } else {
        format!(" ({})", details.join("; "))
    };
    Some(format!(
        "brot: quarantine has {subject} ready to purge{detail}. Run 'brot quarantine purge --dry-run'."
    ))
}

/// `BROT508` naming `doctor --fix` for a crashed clean.
fn cleaning_refused(id: ObjectId, why: &str) -> BrotError {
    BrotError::new(
        ErrorCode::CleanClaimRefused,
        format!("{id} is cleaning and {why}; run 'brot doctor --fix --object {id}'"),
    )
}

fn lock<'p>(ports: &CleanPorts<'p>, id: ObjectId) -> Result<Option<Box<dyn LockGuard>>, BrotError> {
    ports
        .locks
        .try_lock(LockName::Object(id), LockMode::Exclusive)
        .map_err(|e| io_err(&ports.env.locks_dir(), &e))
}

/// The areas a sweep of `row` looks in (design §9.5 "Empty directories",
/// §8.3): the central area, the area its item path names, and the
/// beside-item area of its original path's parent. Reads and writes
/// nothing; pass the result as [`SweepScope::areas`].
pub(super) fn areas_of(row: &QuarantineRow, env: &crate::clean::CleanEnv) -> Vec<PathBuf> {
    let mut v = vec![env.central_area()];
    if let Ok(p) = Place::parse(Path::new(&row.quarantine_path), row.object_id, row.id, env) {
        v.push(p.area);
    }
    if let Some(parent) = Path::new(&row.original_path).parent() {
        v.push(parent.join(env.beside_area_name()));
    }
    v
}

/// Read held quarantine items and held Git backup refs inside an existing
/// read-only transaction (shared by `quarantine_list` and `session_report`).
fn protected_bundle(
    r: &dyn crate::store::StoreRead,
    b: &BackupRefRow,
) -> Result<Option<String>, BrotError> {
    Ok(r.meta_get(&format!("preserve.hold.{}.{}", b.id, b.sha))?
        .filter(|p| !p.is_empty()))
}

pub(super) fn quarantine_list_in_tx(
    r: &dyn crate::store::StoreRead,
    env: &crate::clean::CleanEnv,
    now: jiff::Timestamp,
) -> Result<QuarantineList, BrotError> {
    let rows = r.quarantine_items(&[QuarantineState::Held])?;
    let brefs = r.backup_refs(&[BackupRefState::Held])?;
    Ok(QuarantineList {
        held: rows.iter().map(|row| held_item(row, env)).collect(),
        backup_refs: brefs
            .iter()
            .map(|b| {
                let mut held = held_backup_ref(b, now);
                held.protected_bundle = protected_bundle(r, b)?;
                Ok(held)
            })
            .collect::<Result<_, BrotError>>()?,
    })
}

impl Services<'_> {
    /// Every `held` quarantine row and every `held` Git backup ref (P28).
    ///
    /// # Errors
    /// Storage failure.
    pub fn quarantine_list(&self, ports: &CleanPorts<'_>) -> Result<QuarantineList, BrotError> {
        let now = self.clock.now();
        store::read(self.store, |r| quarantine_list_in_tx(r, ports.env, now))
    }

    fn sweep_after(&self, row: &QuarantineRow, ports: &CleanPorts<'_>) -> Vec<PathBuf> {
        let scope = SweepScope {
            object: Some(row.object_id),
            areas: areas_of(row, ports.env),
        };
        store::read(self.store, |r| sweep::run(&scope, ports, r))
            .map(|s| s.left)
            .unwrap_or_default()
    }

    /// Pre-flight check that no other live object already owns `(type, locator_key)`,
    /// returning `BROT507` naming the occupying live `ObjectId` before disk/Git/remote
    /// occupancy probes can hide it with a generic "already exists" error.
    /// Phase R1 still re-checks atomically inside the write transaction.
    fn ensure_live_slot_free(&self, object: &crate::model::ObjectRow) -> Result<(), BrotError> {
        store::read(self.store, |r| {
            if let Some(other) = r.object_by_locator(&object.type_key, &object.locator_key)?
                && other.id != object.id
            {
                return Err(BrotError::new(
                    ErrorCode::TargetMoved,
                    format!(
                        "{} cannot be restored: {} is already owned by live object {}",
                        object.id,
                        crate::types::display_locator(&object.locator_key),
                        other.id
                    ),
                )
                .with_hint(format!(
                    "inspect or clean {} first ('brot object view {}')",
                    other.id, other.id
                )));
            }
            Ok(())
        })
    }

    // A delegated clean creates recovery data belonging to the original
    // owner. Neither a cleanup claim nor its receipt grants restore or purge.
    fn require_recovery_authority(
        &self,
        caller: &Caller,
        id: ObjectId,
        probe: Option<super::RecoveryProbe<'_>>,
    ) -> Result<(), BrotError> {
        let observed = self.probe_owners(caller, probe, &[id])?;
        store::read(self.store, |r| {
            let actor = super::doctor_core::observed_actor(r, caller)?;
            super::scope::require_controller(
                r,
                &actor,
                id,
                super::scope::Control::Manage(&observed),
            )
        })
    }

    /// As [`Self::object_restore`], with a fresh check of previously adopted objects.
    ///
    /// # Errors
    /// The codes of design §9.4's `object restore` row.
    pub fn object_restore_checked(
        &self,
        caller: &Caller,
        id: ObjectId,
        ports: &CleanPorts<'_>,
        probe: Option<super::RecoveryProbe<'_>>,
    ) -> Result<super::Restored, BrotError> {
        let Some(_lock) = lock(ports, id)? else {
            return Err(BrotError::new(
                ErrorCode::CleanClaimRefused,
                format!(
                    "{id} is locked by another brot process (a clean, restore or purge is running)"
                ),
            ));
        };
        let (object, row) = store::read(self.store, |r| {
            Ok((require_object(r, id)?, r.live_quarantine_item(id)?))
        })?;
        self.require_recovery_authority(caller, id, probe)?;
        // ADR-0001 §2.3.3: an interrupted restore (`ledger_state == Restoring`,
        // projecting `Status::Cleaning`) refuses with `BROT509` naming `doctor --fix`
        // across all 5 restore variants before falling into crashed-clean handling.
        if object.planes.ledger_state == LedgerState::Restoring {
            return Err(changed(format!(
                "{id} has an unfinished restore; run 'brot doctor --fix --object {id}' first"
            )));
        }
        if object.status == Status::Cleaning {
            if object.type_key == "worktree" {
                return Err(cleaning_refused(
                    id,
                    "is a worktree archive clean in progress",
                ));
            }
            return self.restore_crashed(caller, id, row, ports);
        }
        if row.is_none() && object.type_key == "branch" {
            let locator = crate::types::Locator::from_stored(
                "branch",
                object.subtype.clone(),
                &object.locator_key,
                &object.locator_json,
            )?;
            if locator.fields.contains_key("remote") {
                return self.restore_remote_branch(caller, &object, &locator, ports);
            }
            return self.restore_local_branch(caller, &object, ports);
        }
        if row.is_none() && object.type_key == "worktree" {
            return self.restore_worktree_backup_ref(caller, &object, ports);
        }
        if object.planes.ledger_state != LedgerState::Quarantined {
            return Err(BrotError::new(
                ErrorCode::NotFound,
                format!("{id} has nothing held in quarantine"),
            ));
        }
        let row = row
            .filter(|r| r.state == QuarantineState::Held)
            .ok_or_else(|| {
                BrotError::new(
                    ErrorCode::NotFound,
                    format!("{id} has nothing held in quarantine"),
                )
            })?;
        if row.destroy_started_at.is_some() {
            return Err(changed(format!(
                "the deletion of {id}'s quarantined item has started; it cannot be restored. \
                 'brot doctor --fix --object {id}' or 'brot quarantine purge {id}' finishes it"
            )));
        }
        if row.restore_started_at.is_some() {
            return Err(changed(format!(
                "quarantine row {} of {id} has an unfinished restore; run 'brot doctor --fix --object {id}' first",
                row.id
            )));
        }
        if object.type_key == "worktree" {
            return self.restore_worktree_archive(caller, &object, row, ports);
        }
        self.ensure_live_slot_free(&object)?;
        let at: &dyn FsAtPort = ports.fs;
        let proved = identity::prove(&row, at, ports.env)?;
        let attempt = match (proved.evidence, proved.attempt) {
            (Evidence::ItemPresent, Some(a)) => a,
            (Evidence::Unavailable(why), _) => {
                return Err(changed(format!(
                    "the evidence of {id}'s quarantine row is unavailable: {why}"
                )));
            }
            _ => {
                return Err(changed(format!(
                    "the item of {id} is not in its attempt directory {}; run 'brot doctor --fix --object {id}'",
                    proved.place.attempt_dir().display()
                )));
            }
        };
        let place = proved.place;
        let item_path = place.item_path();
        let original = PathBuf::from(&row.original_path);
        let (Some(parent_path), Some(name)) = (original.parent(), original.file_name()) else {
            return Err(changed(format!("{} has no parent", original.display())));
        };
        let item_dir = attempt
            .open_at(OsStr::new(ITEM_DIR))
            .map_err(|e| io_err(&place.item_dir(), &e))?;
        let item_dev = at
            .stat_at(item_dir.id(), &place.basename)
            .map_err(|e| io_err(&item_path, &e))?
            .map(|s| s.id.dev)
            .ok_or_else(|| changed(format!("{} vanished", item_path.display())))?;
        let parent = match OpenDir::open(at, parent_path) {
            Ok(p) => p,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Err(BrotError::new(
                    ErrorCode::TargetMoved,
                    format!(
                        "{} does not exist; nothing was restored",
                        parent_path.display()
                    ),
                ));
            }
            Err(e) => return Err(io_err(parent_path, &e)),
        };
        let parent_dev = at
            .stat_dir(parent.id())
            .map_err(|e| io_err(parent_path, &e))?
            .id
            .dev;
        if parent_dev != item_dev {
            return Err(changed(format!(
                "{} is on volume {item_dev} and {} is on volume {parent_dev}: brot restores only by a \
                 rename within one volume; copy the item out by hand",
                item_path.display(),
                parent_path.display()
            )));
        }
        if let Some(code) = ports.signals.pending() {
            return Err(BrotError::new(code, "interrupted; nothing was restored"));
        }
        // Signals are deferred from Phase R1 reservation to Phase R3 commit.
        let _defer = ports.signals.defer();
        let now = self.now();
        // Phase R1: atomically reserve `objects_live_locator` (`ledger_state = restoring`)
        // and stamp `quarantine_items.restore_started_at` BEFORE the filesystem rename.
        store::write(self.store, |tx| {
            let cur = require_object(tx, id)?;
            let q = tx
                .quarantine_item(row.id)?
                .filter(|q| {
                    q.state == QuarantineState::Held
                        && q.destroy_started_at.is_none()
                        && q.restore_started_at.is_none()
                })
                .ok_or_else(|| {
                    changed(format!("quarantine row {} is no longer restorable", row.id))
                })?;
            if cur.planes.ledger_state != LedgerState::Quarantined {
                return Err(changed(format!(
                    "{id} changed state to {} before restore started",
                    cur.status
                )));
            }
            if let Some(other) = contained::lies_under(&original, &contained::cleaning_roots(tx)?) {
                return Err(BrotError::new(
                    ErrorCode::CleanClaimRefused,
                    format!(
                        "{} lies under the roots of {other}, which is cleaning",
                        original.display()
                    ),
                ));
            }
            tx.set_quarantine_marker(q.id, QuarantineMarker::RestoreStarted, Some(&now))?;
            let planes = restoring_planes(&cur.planes, "restoring from quarantine", &now);
            Self::transition_to_live_checked(
                tx,
                id,
                planes,
                Some("restoring from quarantine"),
                None,
                false,
                &now,
            )?;
            Ok(())
        })?;
        ports.checkpoints.reach(Checkpoint::AfterRestoreStarted);
        // Phase R2: external rename back to original path.
        if let Err(e) = rename_back(ports.fs, &item_dir, &place.basename, &parent, name) {
            let item_gone = at
                .stat_at(item_dir.id(), &place.basename)
                .ok()
                .flatten()
                .is_none();
            let target_absent = at.stat_at(parent.id(), name).ok().flatten().is_none();
            let err = match e.kind() {
                io::ErrorKind::NotFound if item_gone => changed(format!(
                    "{} is no longer in its attempt directory; nothing was restored",
                    item_path.display()
                )),
                io::ErrorKind::AlreadyExists | io::ErrorKind::NotFound => BrotError::new(
                    ErrorCode::TargetMoved,
                    format!(
                        "{} is occupied or its parent is gone; nothing was restored",
                        original.display()
                    ),
                ),
                io::ErrorKind::CrossesDevices | io::ErrorKind::Unsupported => changed(format!(
                    "{} cannot be renamed to {}: {e}; nothing was restored",
                    item_path.display(),
                    original.display()
                )),
                _ => io_err(&original, &e),
            };
            // Roll back Phase R1 when the item is still safely in quarantine, OR
            // when the rename failed with `NotFound` because the item vanished
            // before moving and the target path is still absent (nothing restored).
            if !item_gone || (e.kind() == io::ErrorKind::NotFound && target_absent) {
                store::write(self.store, |tx| {
                    tx.set_quarantine_marker(row.id, QuarantineMarker::RestoreStarted, None)?;
                    let cur = require_object(tx, id)?;
                    let rb = rollback_quarantined_planes(&cur.planes, &now);
                    Self::refresh_planes(
                        tx,
                        id,
                        rb,
                        Some("quarantined by brot"),
                        None,
                        false,
                        &now,
                    )?;
                    self.split_legacy_post_hold_on_rollback_tx(tx, id, &now)?;
                    Ok(())
                })?;
            }
            return Err(err);
        }
        ports.checkpoints.reach(Checkpoint::AfterRestoreRename);
        let _ = ports.fs.sync_dir(parent.id());
        let _ = ports.fs.sync_dir(item_dir.id());
        // Phase R3: finalize restore (`Restored`, `ledger_state = None`, `Exists(Verified)`).
        store::write(self.store, |tx| {
            let actor = self.actor(tx, caller, &now)?;
            let cur = require_object(tx, id)?;
            tx.set_quarantine_state(row.id, QuarantineState::Restored, &now)?;
            let planes = restored_live_planes(&cur.planes, "restored from quarantine", &now);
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
                &actor,
                Action::Restore,
                Some(id),
                &json!({ "item": row.id.0, "from": item_path.to_string_lossy(), "to": row.original_path }),
                &now,
            )?;
            Ok(())
        })?;
        drop(_defer);
        drop(item_dir);
        self.finish_attempt(&row, &place, attempt, proved.object, ports);
        Ok(super::Restored {
            id,
            item: Some(row.id),
            original_path: row.original_path.clone(),
            area: Some(place.kind),
            backup_ref: None,
        })
    }

    /// Restore a `held` worktree archive bundle (`worktree` `archive` mode, P23).
    fn restore_worktree_archive(
        &self,
        caller: &Caller,
        object: &crate::model::ObjectRow,
        row: QuarantineRow,
        ports: &CleanPorts<'_>,
    ) -> Result<super::Restored, BrotError> {
        let id = object.id;
        self.ensure_live_slot_free(object)?;
        let at: &dyn FsAtPort = ports.fs;
        let proved = identity::prove(&row, at, ports.env)?;
        let attempt = match (proved.evidence, proved.attempt) {
            (Evidence::ItemPresent, Some(a)) => a,
            (Evidence::Unavailable(why), _) => {
                return Err(changed(format!(
                    "the evidence of {id}'s quarantine row is unavailable: {why}"
                )));
            }
            _ => {
                return Err(changed(format!(
                    "the archive of {id} is not in its attempt directory {}; run 'brot doctor --fix --object {id}'",
                    proved.place.attempt_dir().display()
                )));
            }
        };
        let place = proved.place;
        let item_path = place.item_path();
        let item_dir = attempt
            .open_at(OsStr::new(ITEM_DIR))
            .map_err(|e| io_err(&place.item_dir(), &e))?;
        let (bundle, prep) = worktree_archive::prepare_restore(&place, &item_dir, ports)?;
        if let Some(code) = ports.signals.pending() {
            return Err(BrotError::new(code, "interrupted; nothing was restored"));
        }
        let _defer = ports.signals.defer();
        let now = self.now();
        // Phase R1: atomically reserve `objects_live_locator` (`ledger_state = restoring`)
        // and stamp `quarantine_items.restore_started_at` BEFORE external worktree creation.
        store::write(self.store, |tx| {
            let cur = require_object(tx, id)?;
            let q = tx
                .quarantine_item(row.id)?
                .filter(|q| {
                    q.state == QuarantineState::Held
                        && q.destroy_started_at.is_none()
                        && q.restore_started_at.is_none()
                })
                .ok_or_else(|| {
                    changed(format!("quarantine row {} is no longer restorable", row.id))
                })?;
            if cur.planes.ledger_state != LedgerState::Quarantined {
                return Err(changed(format!(
                    "{id} changed state to {} before restore started",
                    cur.status
                )));
            }
            if let Some(other) =
                contained::lies_under(&prep.worktree_path, &contained::cleaning_roots(tx)?)
            {
                return Err(BrotError::new(
                    ErrorCode::CleanClaimRefused,
                    format!(
                        "{} lies under the roots of {other}, which is cleaning",
                        prep.worktree_path.display()
                    ),
                ));
            }
            tx.set_quarantine_marker(q.id, QuarantineMarker::RestoreStarted, Some(&now))?;
            let planes = restoring_planes(&cur.planes, "restoring from worktree archive", &now);
            Self::transition_to_live_checked(
                tx,
                id,
                planes,
                Some("restoring from worktree archive"),
                None,
                false,
                &now,
            )?;
            Ok(())
        })?;
        ports.checkpoints.reach(Checkpoint::AfterRestoreStarted);
        if let Err((created, err)) =
            worktree_archive::apply_restore(&prep, &bundle, &item_path, ports)
        {
            if !created {
                store::write(self.store, |tx| {
                    tx.set_quarantine_marker(row.id, QuarantineMarker::RestoreStarted, None)?;
                    let cur = require_object(tx, id)?;
                    let rb = rollback_quarantined_planes(&cur.planes, &now);
                    Self::refresh_planes(
                        tx,
                        id,
                        rb,
                        Some("quarantined by brot"),
                        None,
                        false,
                        &now,
                    )?;
                    self.split_legacy_post_hold_on_rollback_tx(tx, id, &now)?;
                    Ok(())
                })?;
            }
            return Err(err);
        }
        ports.checkpoints.reach(Checkpoint::AfterRestoreRename);
        let linked_refs = store::write(self.store, |tx| {
            let actor = self.actor(tx, caller, &now)?;
            let cur = require_object(tx, id)?;
            tx.set_quarantine_state(row.id, QuarantineState::Restored, &now)?;
            let linked: Vec<BackupRefRow> = tx
                .backup_refs_for_quarantine_item(row.id)?
                .into_iter()
                .filter(|b| b.state == BackupRefState::Held)
                .collect();
            for b in &linked {
                tx.set_backup_ref_state(b.id, BackupRefState::Restored, &now)?;
            }
            let planes = restored_live_planes(&cur.planes, "restored from worktree archive", &now);
            Self::refresh_planes(
                tx,
                id,
                planes,
                Some("restored from worktree archive"),
                None,
                true,
                &now,
            )?;
            self.log(
                tx,
                &actor,
                Action::Restore,
                Some(id),
                &json!({
                    "kind": "worktree-archive",
                    "item": row.id.0,
                    "from": item_path.to_string_lossy(),
                    "to": row.original_path,
                    "backup_ref": prep.manifest.backup_ref,
                }),
                &now,
            )?;
            Ok(linked)
        })?;
        drop(_defer);
        drop(bundle);
        drop(item_dir);
        self.finish_attempt(&row, &place, attempt, proved.object, ports);
        best_effort_delete_backup_refs(&linked_refs, ports);
        Ok(super::Restored {
            id,
            item: Some(row.id),
            original_path: row.original_path.clone(),
            area: Some(place.kind),
            backup_ref: prep.manifest.backup_ref,
        })
    }

    /// Restore a worktree cleaned in `backup-ref` mode (including stale-entry
    /// fallback) from its held `backup_refs` row(s) (P28).
    fn restore_worktree_backup_ref(
        &self,
        caller: &Caller,
        object: &crate::model::ObjectRow,
        ports: &CleanPorts<'_>,
    ) -> Result<super::Restored, BrotError> {
        let id = object.id;
        let nothing_held = || {
            BrotError::new(
                ErrorCode::NotFound,
                format!("{id} has nothing held in quarantine"),
            )
        };
        if object.planes.ledger_state != LedgerState::Disposed {
            return Err(nothing_held());
        }
        let held_refs = store::read(self.store, |r| {
            r.backup_refs_for_object(id, &[BackupRefState::Held])
        })?;
        let Some(primary) = held_refs
            .iter()
            .rev()
            .find(|b| !b.ref_name.contains(".private/"))
            .cloned()
        else {
            return Err(nothing_held());
        };
        let locator = crate::types::Locator::from_stored(
            "worktree",
            object.subtype.clone(),
            &object.locator_key,
            &object.locator_json,
        )?;
        let Some(path) = locator.fields.get("path").cloned() else {
            return Err(nothing_held());
        };
        let common_dir = PathBuf::from(&primary.repo_common_dir);
        let worktree_path = PathBuf::from(&path);
        let (Some(parent_path), Some(wt_name)) =
            (worktree_path.parent(), worktree_path.file_name())
        else {
            return Err(changed(format!(
                "{} has no parent",
                worktree_path.display()
            )));
        };
        let private_prefix = format!("{}.private/", primary.ref_name);
        let private_refs: Vec<BackupRefRow> = held_refs
            .iter()
            .filter(|b| b.ref_name.starts_with(&private_prefix))
            .cloned()
            .collect();
        let mut restored_refs = vec![primary.clone()];
        restored_refs.extend(private_refs.iter().cloned());
        if restored_refs.iter().any(|b| b.restore_started_at.is_some()) {
            return Err(changed(format!(
                "{id} has an unfinished restore; run 'brot doctor --fix --object {id}' first"
            )));
        }
        self.ensure_live_slot_free(object)?;

        let at: &dyn FsAtPort = ports.fs;
        OpenDir::open(at, &common_dir).map_err(|e| {
            changed(format!(
                "repository {} is not accessible: {e}",
                common_dir.display()
            ))
        })?;
        // Verify primary and private backup refs still exist at their recorded SHAs.
        for b in &restored_refs {
            match refs::read_ref(&common_dir, &b.ref_name, ports.git)? {
                Some(found) if found == b.sha => {}
                Some(found) => {
                    return Err(changed(format!(
                        "backup ref {} points at {found}, not {}; nothing was restored",
                        b.ref_name, b.sha
                    )));
                }
                None => {
                    return Err(changed(format!(
                        "backup ref {} no longer exists in {}; nothing was restored",
                        b.ref_name,
                        common_dir.display()
                    )));
                }
            }
        }
        // Refuse BROT507 when the worktree path is occupied or its parent is missing.
        let parent = match OpenDir::open(at, parent_path) {
            Ok(p) => p,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Err(BrotError::new(
                    ErrorCode::TargetMoved,
                    format!(
                        "{} does not exist; nothing was restored",
                        parent_path.display()
                    ),
                ));
            }
            Err(e) => return Err(io_err(parent_path, &e)),
        };
        if at
            .stat_at(parent.id(), wt_name)
            .map_err(|e| io_err(&worktree_path, &e))?
            .is_some()
        {
            return Err(BrotError::new(
                ErrorCode::TargetMoved,
                format!(
                    "{} is occupied; nothing was restored",
                    worktree_path.display()
                ),
            ));
        }
        drop(parent);
        if let Some(code) = ports.signals.pending() {
            return Err(BrotError::new(code, "interrupted; nothing was restored"));
        }
        let _defer = ports.signals.defer();
        let now = self.now();
        // Phase R1: atomically reserve `objects_live_locator` (`ledger_state = restoring`)
        // and stamp `backup_refs.restore_started_at` BEFORE external git worktree creation.
        let prior_planes = store::write(self.store, |tx| {
            let cur = require_object(tx, id)?;
            if cur.planes.ledger_state != LedgerState::Disposed {
                return Err(changed(format!(
                    "{id} changed state to {} before restore started",
                    cur.status
                )));
            }
            if let Some(other) =
                contained::lies_under(&worktree_path, &contained::cleaning_roots(tx)?)
            {
                return Err(BrotError::new(
                    ErrorCode::CleanClaimRefused,
                    format!(
                        "{} lies under the roots of {other}, which is cleaning",
                        worktree_path.display()
                    ),
                ));
            }
            for b in &restored_refs {
                let current = tx
                    .backup_ref(b.id)?
                    .ok_or_else(|| changed(format!("backup ref {} vanished", b.id)))?;
                verify_backup_ref_purgeable(&current, b, id)?;
                tx.set_backup_ref_restore_started(b.id, Some(&now))?;
            }
            let planes = restoring_planes(&cur.planes, "restoring from backup ref", &now);
            Self::transition_to_live_checked(
                tx,
                id,
                planes,
                Some("restoring from backup ref"),
                None,
                false,
                &now,
            )?;
            Ok(cur.planes)
        })?;
        ports.checkpoints.reach(Checkpoint::AfterRestoreStarted);

        // Phase R2: external `git worktree add` + private refs creation.
        let wt_str = worktree_path.to_str().ok_or_else(|| {
            changed(format!(
                "worktree path {} is not valid UTF-8",
                worktree_path.display()
            ))
        });
        let r2_res: Result<(), BrotError> = (|| {
            let wt_str = wt_str?;
            let args = ["worktree", "add", "--detach", wt_str, &primary.ref_name];
            let c = call::plain(&common_dir, GitClass::Write, &args);
            let out = call::finished(ports.git, &c)?;
            if !out.success() {
                return Err(call::failure(&c, &out));
            }
            if !private_refs.is_empty() {
                let mut updates = Vec::with_capacity(private_refs.len());
                for p in &private_refs {
                    if let Some(rest) = p.ref_name.strip_prefix(&private_prefix) {
                        updates.push(RefUpdate::Create {
                            name: format!("refs/{rest}"),
                            new: p.sha.clone(),
                        });
                    }
                }
                if !updates.is_empty() {
                    refs::transaction(&worktree_path, &updates, ports.git)?;
                }
            }
            Ok(())
        })();
        if let Err(err) = r2_res {
            let on_disk = matches!(
                crate::ports::FsPort::lstat(self.ports.fs, &worktree_path),
                Ok(Some(_))
            );
            let listed = matches!(
                worktree_listing(&common_dir, &worktree_path, ports.git, ports.at),
                Listing::Listed | Listing::CannotTell(_)
            );
            if !on_disk && !listed {
                store::write(self.store, |tx| {
                    for b in &restored_refs {
                        tx.set_backup_ref_restore_started(b.id, None)?;
                    }
                    let rb = rollback_disposed_planes(&prior_planes);
                    Self::refresh_planes(
                        tx,
                        id,
                        rb,
                        Some(&object.status_reason),
                        None,
                        false,
                        &now,
                    )?;
                    Ok(())
                })?;
            }
            return Err(err);
        }
        ports.checkpoints.reach(Checkpoint::AfterRestoreRename);
        // Phase R3: finalize restore.
        store::write(self.store, |tx| {
            let actor = self.actor(tx, caller, &now)?;
            let cur = require_object(tx, id)?;
            for b in &restored_refs {
                tx.set_backup_ref_state(b.id, BackupRefState::Restored, &now)?;
            }
            let planes = restored_live_planes(&cur.planes, "restored from backup ref", &now);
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
                &actor,
                Action::Restore,
                Some(id),
                &json!({
                    "kind": "worktree-backup-ref",
                    "to": path,
                    "backup_ref": primary.ref_name,
                    "sha": primary.sha,
                }),
                &now,
            )?;
            Ok(())
        })?;
        drop(_defer);
        best_effort_delete_backup_refs(&restored_refs, ports);
        Ok(super::Restored {
            id,
            item: None,
            original_path: path,
            area: None,
            backup_ref: Some(primary.ref_name),
        })
    }

    /// Restore a deleted local branch from its retained `refs/brot/backup/<id>/<k>`
    /// backup ref (`branch` `backup-ref` mode, P23).
    fn restore_local_branch(
        &self,
        caller: &Caller,
        object: &crate::model::ObjectRow,
        ports: &CleanPorts<'_>,
    ) -> Result<super::Restored, BrotError> {
        let id = object.id;
        let nothing_held = || {
            BrotError::new(
                ErrorCode::NotFound,
                format!("{id} has nothing held in quarantine"),
            )
        };
        let locator = crate::types::Locator::from_stored(
            "branch",
            object.subtype.clone(),
            &object.locator_key,
            &object.locator_json,
        )?;
        if locator.fields.contains_key("remote")
            || object.planes.ledger_state != LedgerState::Disposed
        {
            return Err(nothing_held());
        }
        let Some(branch_ref) = locator.fields.get("ref") else {
            return Err(nothing_held());
        };
        // Prefer tracked `backup_refs` rows (v8+). Fall back to pre-v8
        // `action_log` ONLY when the shared two-part fallback guard passes
        // (ADR-0001 §2.3.3 Phase R1).
        let (tracked_bref, backup_ref, sha, common_dir) = store::read(self.store, |r| {
            let all_brefs = r.backup_refs_for_object(id, &[])?;
            if let Some(bref) = all_brefs
                .iter()
                .rev()
                .find(|b| b.state == BackupRefState::Held)
                .cloned()
            {
                let dir = PathBuf::from(&bref.repo_common_dir);
                let name = bref.ref_name.clone();
                let sha = bref.sha.clone();
                Ok(Some((Some(bref), name, sha, dir)))
            } else if !all_brefs.is_empty() {
                Ok(None)
            } else if let Some((repo_dir, ref_name, sha)) =
                crate::dbio::eligible_pre_v8_branch_backup(r, object)?
            {
                Ok(Some((None, ref_name, sha, PathBuf::from(repo_dir))))
            } else {
                Ok(None)
            }
        })?
        .ok_or_else(nothing_held)?;
        if let Some(b) = &tracked_bref
            && b.restore_started_at.is_some()
        {
            return Err(changed(format!(
                "{id} has an unfinished restore; run 'brot doctor --fix --object {id}' first"
            )));
        }
        self.ensure_live_slot_free(object)?;
        let at: &dyn FsAtPort = ports.fs;
        OpenDir::open(at, &common_dir).map_err(|e| {
            changed(format!(
                "repository {} is not accessible: {e}",
                common_dir.display()
            ))
        })?;
        match refs::read_ref(&common_dir, &backup_ref, ports.git)? {
            Some(found) if found == sha => {}
            Some(found) => {
                return Err(changed(format!(
                    "backup ref {backup_ref} points at {found}, not {sha}; nothing was restored"
                )));
            }
            None => {
                return Err(changed(format!(
                    "backup ref {backup_ref} no longer exists in {}; nothing was restored",
                    common_dir.display()
                )));
            }
        }
        if git_branch::is_symbolic(&common_dir, branch_ref, ports.git)?.is_some()
            || refs::read_ref(&common_dir, branch_ref, ports.git)?.is_some()
        {
            return Err(BrotError::new(
                ErrorCode::TargetMoved,
                format!("{branch_ref} already exists; nothing was restored"),
            ));
        }
        if let Some(code) = ports.signals.pending() {
            return Err(BrotError::new(code, "interrupted; nothing was restored"));
        }
        let _defer = ports.signals.defer();
        let now = self.now();
        // Phase R1: atomically reserve `objects_live_locator` (`ledger_state = restoring`),
        // materializing a `held` `backup_refs` row for eligible pre-v8 restores so
        // crash recovery is durable across all variants (ADR-0001 §2.3.3).
        let (active_bref, prior_planes, was_pre_v8) = store::write(self.store, |tx| {
            let cur = require_object(tx, id)?;
            if cur.planes.ledger_state != LedgerState::Disposed {
                return Err(changed(format!(
                    "{id} changed state to {} before restore started",
                    cur.status
                )));
            }
            let (bref_row, pre_v8) = if let Some(b) = &tracked_bref {
                let current = tx
                    .backup_ref(b.id)?
                    .ok_or_else(|| changed(format!("backup ref {} vanished", b.id)))?;
                verify_backup_ref_purgeable(&current, b, id)?;
                tx.set_backup_ref_restore_started(b.id, Some(&now))?;
                (current, false)
            } else {
                let Some((repo_dir, ref_name, ref_sha)) =
                    crate::dbio::eligible_pre_v8_branch_backup(tx, &cur)?
                else {
                    return Err(nothing_held());
                };
                let bid = tx.insert_backup_ref(&NewBackupRef {
                    object_id: id,
                    quarantine_item_id: None,
                    repo_common_dir: repo_dir,
                    ref_name,
                    sha: ref_sha,
                    now: now.clone(),
                })?;
                tx.set_backup_ref_restore_started(bid, Some(&now))?;
                let row = tx
                    .backup_ref(bid)?
                    .ok_or_else(|| changed(format!("materialized backup ref {bid} vanished")))?;
                (row, true)
            };
            let planes = restoring_planes(&cur.planes, "restoring from backup ref", &now);
            Self::transition_to_live_checked(
                tx,
                id,
                planes,
                Some("restoring from backup ref"),
                None,
                false,
                &now,
            )?;
            Ok((bref_row, cur.planes, pre_v8))
        })?;
        ports.checkpoints.reach(Checkpoint::AfterRestoreStarted);

        let rollback_local = || -> Result<(), BrotError> {
            store::write(self.store, |tx| {
                tx.set_backup_ref_restore_started(active_bref.id, None)?;
                let rb = rollback_disposed_planes(&prior_planes);
                Self::refresh_planes(tx, id, rb, Some(&object.status_reason), None, false, &now)?;
                Ok(())
            })
        };

        // Phase R2: atomic Git branch ref creation.
        let outcome = refs::transaction_outcome(
            &common_dir,
            &[RefUpdate::Create {
                name: branch_ref.clone(),
                new: sha.clone(),
            }],
            ports.git,
        );
        match outcome {
            TxOutcome::Committed => {}
            TxOutcome::Aborted(e) => {
                rollback_local()?;
                if refs::read_ref(&common_dir, branch_ref, ports.git)?.is_some() {
                    return Err(BrotError::new(
                        ErrorCode::TargetMoved,
                        format!("{branch_ref} already exists; nothing was restored"),
                    ));
                }
                return Err(e);
            }
            TxOutcome::Uncertain(e) => match refs::read_ref(&common_dir, branch_ref, ports.git)? {
                Some(v) if v == sha => {}
                None => {
                    rollback_local()?;
                    return Err(e);
                }
                Some(_) => return Err(e),
            },
        }
        ports.checkpoints.reach(Checkpoint::AfterRestoreRename);
        // Phase R3: finalize restore.
        store::write(self.store, |tx| {
            let actor = self.actor(tx, caller, &now)?;
            let cur = require_object(tx, id)?;
            tx.set_backup_ref_state(active_bref.id, BackupRefState::Restored, &now)?;
            let planes = restored_live_planes(&cur.planes, "restored from backup ref", &now);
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
                &actor,
                Action::Restore,
                Some(id),
                &json!({
                    "kind": "branch-backup-ref",
                    "branch_ref": branch_ref,
                    "backup_ref": backup_ref,
                    "sha": sha,
                }),
                &now,
            )?;
            Ok(())
        })?;
        drop(_defer);
        if !was_pre_v8 {
            best_effort_delete_backup_refs(std::slice::from_ref(&active_bref), ports);
        }
        Ok(super::Restored {
            id,
            item: None,
            original_path: branch_ref.clone(),
            area: None,
            backup_ref: Some(backup_ref),
        })
    }

    /// Restore a deleted remote branch by pushing its retained
    /// `refs/brot/backup/<id>/<k>` ref back to `<remote>` (`remote-branch`
    /// `backup-ref` mode, P31, FR-DEL-7).
    fn restore_remote_branch(
        &self,
        caller: &Caller,
        object: &crate::model::ObjectRow,
        locator: &crate::types::Locator,
        ports: &CleanPorts<'_>,
    ) -> Result<super::Restored, BrotError> {
        let id = object.id;
        let nothing_held = || {
            BrotError::new(
                ErrorCode::NotFound,
                format!("{id} has nothing held in quarantine"),
            )
        };
        if object.planes.ledger_state != LedgerState::Disposed {
            return Err(nothing_held());
        }
        let (Some(remote), Some(branch_ref)) =
            (locator.fields.get("remote"), locator.fields.get("ref"))
        else {
            return Err(nothing_held());
        };
        let held_brefs = store::read(self.store, |r| {
            r.backup_refs_for_object(id, &[BackupRefState::Held])
        })?;
        let Some(bref) = held_brefs.into_iter().next_back() else {
            return Err(nothing_held());
        };
        if bref.restore_started_at.is_some() {
            return Err(changed(format!(
                "{id} has an unfinished restore; run 'brot doctor --fix --object {id}' first"
            )));
        }
        self.ensure_live_slot_free(object)?;
        let common_dir = PathBuf::from(&bref.repo_common_dir);
        let at: &dyn FsAtPort = ports.fs;
        OpenDir::open(at, &common_dir).map_err(|e| {
            changed(format!(
                "repository {} is not accessible: {e}",
                common_dir.display()
            ))
        })?;
        match refs::read_ref(&common_dir, &bref.ref_name, ports.git)? {
            Some(found) if found == bref.sha => {}
            Some(found) => {
                return Err(changed(format!(
                    "backup ref {} points at {found}, not {}; nothing was restored",
                    bref.ref_name, bref.sha
                )));
            }
            None => {
                return Err(changed(format!(
                    "backup ref {} no longer exists in {}; nothing was restored",
                    bref.ref_name,
                    common_dir.display()
                )));
            }
        }
        let expected_url = locator.fields.get("url").map_or("", String::as_str);
        crate::clean::git::remote::verify_remote_url(&common_dir, remote, expected_url, ports.git)?;
        if let Some(existing) =
            crate::clean::git::remote::probe_remote_ref(&common_dir, remote, branch_ref, ports.git)?
        {
            return Err(BrotError::new(
                ErrorCode::TargetMoved,
                format!(
                    "{branch_ref} already exists on remote {remote} (at {existing}); nothing was \
                     restored"
                ),
            ));
        }
        if let Some(code) = ports.signals.pending() {
            return Err(BrotError::new(code, "interrupted; nothing was restored"));
        }
        let _defer = ports.signals.defer();
        let now = self.now();
        // Phase R1: atomically reserve `objects_live_locator` (`ledger_state = restoring`)
        // and stamp `backup_refs.restore_started_at` BEFORE pushing to remote.
        let prior_planes = store::write(self.store, |tx| {
            let cur = require_object(tx, id)?;
            if cur.planes.ledger_state != LedgerState::Disposed {
                return Err(changed(format!(
                    "{id} changed state to {} before restore started",
                    cur.status
                )));
            }
            let current = tx
                .backup_ref(bref.id)?
                .ok_or_else(|| changed(format!("backup ref {} vanished", bref.id)))?;
            verify_backup_ref_purgeable(&current, &bref, id)?;
            tx.set_backup_ref_restore_started(bref.id, Some(&now))?;
            let planes = restoring_planes(&cur.planes, "restoring from backup ref", &now);
            Self::transition_to_live_checked(
                tx,
                id,
                planes,
                Some("restoring from backup ref"),
                None,
                false,
                &now,
            )?;
            Ok(cur.planes)
        })?;
        ports.checkpoints.reach(Checkpoint::AfterRestoreStarted);

        let rollback_remote = || -> Result<(), BrotError> {
            store::write(self.store, |tx| {
                tx.set_backup_ref_restore_started(bref.id, None)?;
                let rb = rollback_disposed_planes(&prior_planes);
                Self::refresh_planes(tx, id, rb, Some(&object.status_reason), None, false, &now)?;
                Ok(())
            })
        };

        // Phase R2: leased push (`--force-with-lease=<ref>:`).
        let lease = format!("--force-with-lease={branch_ref}:");
        let refspec = format!("{}:{branch_ref}", bref.ref_name);
        let args = ["push", &lease, "--", remote.as_str(), &refspec];
        let c = call::plain(&common_dir, GitClass::Write, &args);
        let out = match ports.git.run(&c) {
            Ok(out) => out,
            Err(e) => {
                rollback_remote()?;
                return Err(call::start_error(&c, &e));
            }
        };
        if !out.success() {
            let lower = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
            let looks_occupied = lower.contains("stale info")
                || lower.contains("already exists")
                || (lower.contains("[rejected]") && !lower.contains("[remote rejected]"));
            let probe = crate::clean::git::remote::probe_remote_ref(
                &common_dir,
                remote,
                branch_ref,
                ports.git,
            );
            if looks_occupied && matches!(probe, Ok(Some(_))) {
                rollback_remote()?;
                return Err(BrotError::new(
                    ErrorCode::TargetMoved,
                    format!("{branch_ref} already exists on remote {remote}; nothing was restored"),
                ));
            }
            if matches!(probe, Ok(None)) || matches!(&probe, Ok(Some(found)) if found != &bref.sha)
            {
                rollback_remote()?;
            }
            return Err(crate::clean::git::remote::classify_remote_git_error(
                &c, &out,
            ));
        }
        ports.checkpoints.reach(Checkpoint::AfterRestoreRename);
        // Phase R3: finalize restore.
        store::write(self.store, |tx| {
            let actor = self.actor(tx, caller, &now)?;
            let cur = require_object(tx, id)?;
            tx.set_backup_ref_state(bref.id, BackupRefState::Restored, &now)?;
            let planes = restored_live_planes(&cur.planes, "restored from backup ref", &now);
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
                &actor,
                Action::Restore,
                Some(id),
                &json!({
                    "kind": "remote-branch-backup-ref",
                    "remote": remote,
                    "branch_ref": branch_ref,
                    "backup_ref": bref.ref_name,
                    "sha": bref.sha,
                }),
                &now,
            )?;
            Ok(())
        })?;
        drop(_defer);
        best_effort_delete_backup_refs(std::slice::from_ref(&bref), ports);
        Ok(super::Restored {
            id,
            item: None,
            original_path: format!("{branch_ref}@{remote}"),
            area: None,
            backup_ref: Some(bref.ref_name),
        })
    }

    /// Remove the emptied attempt directory and sweep, best effort.
    fn finish_attempt(
        &self,
        row: &QuarantineRow,
        place: &Place,
        attempt: OpenDir<'_>,
        object: Option<OpenDir<'_>>,
        ports: &CleanPorts<'_>,
    ) -> Vec<PathBuf> {
        let mut left = Vec::new();
        if let Some(object) = object {
            let checkpoint = |_| {};
            let interrupted = || None;
            if let Ok(r) = delete_attempt(
                ports.fs,
                ports.mounts,
                &object,
                attempt,
                &place.attempt_dir(),
                &place.basename,
                &Hooks {
                    checkpoint: &checkpoint,
                    interrupted: &interrupted,
                },
            ) {
                left.extend(r.left);
            }
        }
        left.extend(self.sweep_after(row, ports));
        left
    }

    /// `object restore` of a crashed clean (design §9.5): the lock is free,
    /// so no brot process is working on the object.
    fn restore_crashed(
        &self,
        caller: &Caller,
        id: ObjectId,
        row: Option<QuarantineRow>,
        ports: &CleanPorts<'_>,
    ) -> Result<super::Restored, BrotError> {
        let row = row
            .filter(|r| r.state == QuarantineState::Pending)
            .ok_or_else(|| cleaning_refused(id, "has no pending quarantine row"))?;
        if row.destroy_started_at.is_some() {
            return Err(changed(format!(
                "{id} is cleaning and the deletion of its item has started; it cannot be restored. \
                 'brot doctor --fix --object {id}' finishes it"
            )));
        }
        let at: &dyn FsAtPort = ports.fs;
        let evidence = if row.capture_started_at.is_some() {
            identity::prove(&row, at, ports.env)?.evidence
        } else {
            Evidence::Absent
        };
        match evidence {
            Evidence::ItemPresent => {}
            Evidence::Unavailable(why) => {
                return Err(cleaning_refused(
                    id,
                    &format!(
                        "its quarantine area cannot be read or identified ({why}), so where its item is \
                         cannot be told"
                    ),
                ));
            }
            _ => {
                return Err(cleaning_refused(
                    id,
                    "its item is not in its attempt directory",
                ));
            }
        }
        // Coordinator's rule: clear `verified_at` before the move back, so
        // a kill between the move back and the release leaves the
        // recovery row "`capture_started_at`, no `verified_at`", which
        // moves back or abandons and releases (never `held` over an item
        // that is back at its original path).
        let _defer = ports.signals.defer();
        if row.verified_at.is_some() {
            store::write(self.store, |tx| {
                tx.set_quarantine_marker(row.id, QuarantineMarker::Verified, None)
            })?;
        }
        capture::move_back(&row, ports)?;
        ports.checkpoints.reach(Checkpoint::AfterMoveBack);
        let now = self.now();
        store::write(self.store, |tx| {
            let actor = self.actor(tx, caller, &now)?;
            if tx.claims(Some(id))?.iter().any(|c| c.object_id == id) {
                self.release_tx(tx, &actor, id, ErrorCode::TargetChanged, &now)?;
            } else {
                tx.set_quarantine_state(row.id, QuarantineState::Abandoned, &now)?;
                Self::refresh(
                    tx,
                    id,
                    Some((Status::Active, "cleaning without a claim row")),
                    Some(true),
                    true,
                    &now,
                )?;
                let mut prov = tx.object(id)?.map(|o| o.provenance).unwrap_or_default();
                prov.validation_reason = Some(crate::model::ValidationReason::Recovered);
                tx.set_provenance(id, &prov)?;
            }
            self.log(
                tx,
                &actor,
                Action::Restore,
                Some(id),
                &json!({ "item": row.id.0, "crashed_clean": true, "to": row.original_path }),
                &now,
            )?;
            Ok(())
        })?;
        drop(_defer);
        let area = Place::parse(Path::new(&row.quarantine_path), id, row.id, ports.env)
            .map_or(AreaKind::Central, |p| p.kind);
        self.sweep_after(&row, ports);
        Ok(super::Restored {
            id,
            item: Some(row.id),
            original_path: row.original_path.clone(),
            area: Some(area),
            backup_ref: None,
        })
    }

    /// Purge quarantine rows and held Git backup refs past the retention
    /// window, rows whose deletion started, or the named objects' held items
    /// and backup refs (design §9.5, P28).
    ///
    /// # Errors
    /// `BROT301` for an ID with no `held` row or backup ref, `BROT508` for a
    /// locked/cleaning one, `BROT205` without consent.
    pub fn quarantine_purge(
        &self,
        caller: &Caller,
        req: &PurgeRequest<'_>,
        ports: &CleanPorts<'_>,
    ) -> Result<PurgeReport, BrotError> {
        self.quarantine_purge_checked(caller, req, ports, None)
    }

    /// As [`Self::quarantine_purge`], with a fresh check of previously adopted objects.
    ///
    /// # Errors
    /// As for [`Self::quarantine_purge`].
    #[expect(
        clippy::too_many_lines,
        reason = "unified retention purge covers quarantine items, linked backup refs, and standalone backup refs"
    )]
    pub fn quarantine_purge_checked(
        &self,
        caller: &Caller,
        req: &PurgeRequest<'_>,
        ports: &CleanPorts<'_>,
        probe: Option<crate::service::RecoveryProbe<'_>>,
    ) -> Result<PurgeReport, BrotError> {
        let now_ts = self.clock.now();
        let window = req.older_than.unwrap_or(req.retention);
        let cutoff = now_ts
            .checked_sub(window)
            .map_err(|e| BrotError::new(ErrorCode::Usage, format!("--older-than: {e}")))?;
        let (rows, pending, held_backup_refs, protected) = store::read(self.store, |r| {
            let held = r.quarantine_items(&[QuarantineState::Held])?;
            let pending = r.quarantine_items(&[QuarantineState::Pending])?;
            let backup_refs = r.backup_refs(&[BackupRefState::Held])?;
            let mut protected = std::collections::BTreeSet::new();
            for b in &backup_refs {
                if protected_bundle(r, b)?.is_some() {
                    protected.insert(b.object_id);
                }
            }
            Ok((held, pending, backup_refs, protected))
        })?;
        let is_linked_to_held = |b: &BackupRefRow| {
            b.quarantine_item_id
                .is_some_and(|qid| rows.iter().any(|r| r.id == qid))
        };
        let mut report = PurgeReport {
            single: req.ids.len() == 1,
            ..PurgeReport::default()
        };
        let (chosen_items, chosen_standalone_refs): (Vec<QuarantineRow>, Vec<BackupRefRow>) = if req
            .ids
            .is_empty()
        {
            for p in &pending {
                report.skipped.push((
                    p.object_id,
                    ErrorCode::CleanClaimRefused.as_str(),
                    format!(
                        "row {} is pending (a clean is running or crashed); it is never purged",
                        p.id
                    ),
                ));
            }
            let mut items: Vec<QuarantineRow> = Vec::new();
            let mut remaining: Vec<QuarantineRow> = Vec::new();
            for r in &rows {
                if protected.contains(&r.object_id) {
                    continue;
                }
                let by_age = r.destroy_started_at.is_some()
                    || r.moved_at
                        .as_deref()
                        .and_then(|m| m.parse::<jiff::Timestamp>().ok())
                        .is_some_and(|m| m < cutoff);
                if by_age {
                    items.push(r.clone());
                } else {
                    remaining.push(r.clone());
                }
            }
            // Oldest-first size-cap eviction (P29): runs only when no explicit
            // `--older-than` window overrides retention and a positive cap is
            // configured. Zero-byte and legacy NULL-size rows do not reclaim
            // cap space and wait for the retention window instead.
            if req.older_than.is_none()
                && let Some(cap) = req.max_size_bytes
                && cap > 0
            {
                let mut total_remaining: u64 = remaining
                    .iter()
                    .map(|r| {
                        r.size_bytes
                            .and_then(|v| u64::try_from(v).ok())
                            .unwrap_or(0)
                    })
                    .fold(0_u64, u64::saturating_add);
                if total_remaining > cap {
                    remaining.sort_by(|a, b| a.moved_at.cmp(&b.moved_at).then(a.id.cmp(&b.id)));
                    for r in remaining {
                        if total_remaining <= cap {
                            break;
                        }
                        let sz = r
                            .size_bytes
                            .and_then(|v| u64::try_from(v).ok())
                            .unwrap_or(0);
                        if sz == 0 {
                            continue;
                        }
                        items.push(r);
                        total_remaining = total_remaining.saturating_sub(sz);
                    }
                }
            }
            let standalone = held_backup_refs
                .iter()
                .filter(|b| {
                    !protected.contains(&b.object_id)
                        && !is_linked_to_held(b)
                        && b.created_at
                            .parse::<jiff::Timestamp>()
                            .ok()
                            .is_some_and(|t| t < cutoff)
                })
                .cloned()
                .collect();
            (items, standalone)
        } else {
            let mut items: Vec<QuarantineRow> = Vec::new();
            let mut standalone: Vec<BackupRefRow> = Vec::new();
            for id in req.ids {
                let cleaning = store::read(self.store, |r| {
                    Ok(r.object(*id)?.is_some_and(|o| o.status == Status::Cleaning))
                })?;
                if cleaning || pending.iter().any(|p| p.object_id == *id) {
                    return Err(BrotError::new(
                        ErrorCode::CleanClaimRefused,
                        format!(
                            "{id} is cleaning; nothing of it is purged (run 'brot doctor --fix --object {id}' if no clean is running)"
                        ),
                    ));
                }
                let mut found = false;
                if let Some(row) = rows.iter().find(|r| r.object_id == *id) {
                    found = true;
                    if !items.iter().any(|r| r.id == row.id) {
                        items.push(row.clone());
                    }
                }
                for b in held_backup_refs
                    .iter()
                    .filter(|b| b.object_id == *id && !is_linked_to_held(b))
                {
                    found = true;
                    if !standalone.iter().any(|x| x.id == b.id) {
                        standalone.push(b.clone());
                    }
                }
                if !found {
                    return Err(BrotError::new(
                        ErrorCode::NotFound,
                        format!("{id} has nothing held in quarantine"),
                    ));
                }
            }
            (items, standalone)
        };
        // The configured retention window and size cap are machine-wide.
        // Selecting IDs or a custom age is a separate, manual decision.
        let scope = if !req.ids.is_empty() || req.older_than.is_some() {
            PurgeScope::Manual(probe)
        } else {
            PurgeScope::Configured
        };
        // Preflight explicit targets together before any irreversible step.
        for &id in req.ids {
            self.require_recovery_authority(caller, id, probe)?;
            if protected.contains(&id)
                && (caller.source != crate::model::Source::Human || !req.stdin_tty)
            {
                return Err(BrotError::new(
                    ErrorCode::TrustRefused,
                    format!(
                        "{id} has protected local work. Only the owner at a terminal can purge the named recovery refs. The independent bundle is retained"
                    ),
                ));
            }
        }
        // An age selection can include other owners. Exclude their
        // recovery data from both the preview and the consent prompt.
        // Recheck each remaining item under its lock at execution.
        let mut chosen_items = chosen_items;
        let mut chosen_standalone_refs = chosen_standalone_refs;
        if req.older_than.is_some() {
            let mut allowed = |id| match self.require_recovery_authority(caller, id, probe) {
                Ok(()) => true,
                Err(e) => {
                    report.skipped.push((id, e.code.as_str(), e.message));
                    false
                }
            };
            chosen_items.retain(|item| allowed(item.object_id));
            chosen_standalone_refs.retain(|item| allowed(item.object_id));
        }
        if req.dry_run {
            report.dry_run = true;
            report.purged = chosen_items
                .iter()
                .map(|r| held_item(r, ports.env))
                .collect();
            let mut preview_refs: Vec<PurgedBackupRef> = Vec::new();
            for item in &chosen_items {
                for b in held_backup_refs
                    .iter()
                    .filter(|b| b.quarantine_item_id == Some(item.id))
                {
                    preview_refs.push(purged_backup_ref(b, None));
                }
            }
            for b in &chosen_standalone_refs {
                preview_refs.push(purged_backup_ref(b, None));
            }
            report.purged_backup_refs = preview_refs;
            return Ok(report);
        }
        if (!chosen_items.is_empty() || !chosen_standalone_refs.is_empty()) && !req.yes {
            if req.no_input {
                return Err(BrotError::new(
                    ErrorCode::ConsentUnavailable,
                    "--no-input without --yes: purging needs consent",
                ));
            }
            if req.stdin_tty {
                let mut lines: Vec<String> = chosen_items
                    .iter()
                    .map(|r| format!("  {} {}", r.object_id, r.quarantine_path))
                    .collect();
                for b in &chosen_standalone_refs {
                    lines.push(format!("  {} {} ({})", b.object_id, b.ref_name, b.sha));
                }
                let total = chosen_items.len() + chosen_standalone_refs.len();
                if !(req.confirm)(&format!(
                    "purge {total} quarantined item(s)/backup ref(s)?\n{}",
                    lines.join("\n")
                ))? {
                    return Err(BrotError::new(
                        ErrorCode::ConsentUnavailable,
                        "purge declined",
                    ));
                }
            }
        }
        for row in &chosen_items {
            if let Some(code) = ports.signals.pending() {
                // The rows already purged stay in the report; the rest are
                // skipped with the signal's code.
                report.skipped.push((
                    row.object_id,
                    code.as_str(),
                    "interrupted before this row".to_owned(),
                ));
                continue;
            }
            match self.purge_one(caller, row, ports, scope) {
                Ok((left, purged_refs, ref_skips)) => {
                    report.purged.push(held_item(row, ports.env));
                    report.purged_backup_refs.extend(purged_refs);
                    report.skipped.extend(ref_skips);
                    report.left.extend(left);
                }
                Err(e) => report
                    .skipped
                    .push((row.object_id, e.code.as_str(), e.message)),
            }
        }
        for bref in &chosen_standalone_refs {
            if let Some(code) = ports.signals.pending() {
                report.skipped.push((
                    bref.object_id,
                    code.as_str(),
                    "interrupted before this backup ref".to_owned(),
                ));
                continue;
            }
            match self.purge_backup_ref_one(caller, bref, ports, scope) {
                Ok(purged) => report.purged_backup_refs.push(purged),
                Err(e) => report
                    .skipped
                    .push((bref.object_id, e.code.as_str(), e.message)),
            }
        }
        Ok(report)
    }

    /// Purge one standalone held `backup_refs` row under its object lock.
    fn purge_backup_ref_one(
        &self,
        caller: &Caller,
        bref: &BackupRefRow,
        ports: &CleanPorts<'_>,
        scope: PurgeScope<'_>,
    ) -> Result<PurgedBackupRef, BrotError> {
        let id = bref.object_id;
        let Some(_lock) = lock(ports, id)? else {
            return Err(BrotError::new(
                ErrorCode::CleanClaimRefused,
                format!("{id} is locked by another brot process"),
            ));
        };
        if let PurgeScope::Manual(probe) = scope {
            self.require_recovery_authority(caller, id, probe)?;
        }
        let (cleaning, current) = store::read(self.store, |r| {
            Ok((
                r.object(id)?.is_some_and(|o| {
                    o.status == Status::Cleaning || o.planes.ledger_state == LedgerState::Restoring
                }),
                r.backup_ref(bref.id)?,
            ))
        })?;
        if cleaning {
            return Err(BrotError::new(
                ErrorCode::CleanClaimRefused,
                format!(
                    "{id} is cleaning; nothing of it is purged (run 'brot doctor --fix --object {id}' if no clean is running)"
                ),
            ));
        }
        let current =
            current.ok_or_else(|| changed(format!("backup ref {} is no longer held", bref.id)))?;
        // 4-part purge guard under `LockName::Object(id)` (ADR-0001 §2.3.4):
        // (a) object ownership, (b) immutable identity, (c) held state, (d) not restoring.
        verify_backup_ref_purgeable(&current, bref, id)?;
        let _defer = ports.signals.defer();
        let note = match delete_backup_ref_in_git(&current, ports)? {
            RefDeleteOutcome::Deleted => None,
            RefDeleteOutcome::AlreadyGone(msg) => Some(msg),
        };
        let now = self.now();
        store::write(self.store, |tx| {
            let latest = tx
                .backup_ref(bref.id)?
                .ok_or_else(|| changed(format!("backup ref {} vanished before commit", bref.id)))?;
            verify_backup_ref_purgeable(&latest, bref, id)?;
            let actor = self.actor(tx, caller, &now)?;
            tx.set_backup_ref_state(current.id, BackupRefState::Purged, &now)?;
            self.log(
                tx,
                &actor,
                Action::Purge,
                Some(id),
                &json!({
                    "kind": "backup-ref",
                    "backup_ref_id": current.id.0,
                    "ref": current.ref_name,
                    "sha": current.sha,
                    "repo": current.repo_common_dir,
                    "note": note,
                }),
                &now,
            )?;
            Ok(())
        })?;
        drop(_defer);
        Ok(purged_backup_ref(&current, note))
    }

    /// One row of a purge (design §9.5 steps 1 to 5), also deleting any linked
    /// `held` Git backup refs (P28).
    #[expect(
        clippy::type_complexity,
        reason = "returns (left dirs, purged linked backup refs, skipped linked backup refs)"
    )]
    fn purge_one(
        &self,
        caller: &Caller,
        row: &QuarantineRow,
        ports: &CleanPorts<'_>,
        scope: PurgeScope<'_>,
    ) -> Result<
        (
            Vec<PathBuf>,
            Vec<PurgedBackupRef>,
            Vec<(ObjectId, &'static str, String)>,
        ),
        BrotError,
    > {
        let id = row.object_id;
        let Some(_lock) = lock(ports, id)? else {
            return Err(BrotError::new(
                ErrorCode::CleanClaimRefused,
                format!("{id} is locked by another brot process"),
            ));
        };
        if let PurgeScope::Manual(probe) = scope {
            self.require_recovery_authority(caller, id, probe)?;
        }
        // Re-read under the lock: the row must still be the one chosen.
        let row = store::read(self.store, |r| r.quarantine_item(row.id))?
            .filter(|r| r.state == QuarantineState::Held)
            .ok_or_else(|| changed(format!("quarantine row {} is no longer held", row.id)))?;
        if row.restore_started_at.is_some() {
            return Err(changed(format!(
                "row {} has an unfinished restore; run 'brot doctor --fix --object {}' first",
                row.id, row.object_id
            )));
        }
        match identity::check(&row, ports)? {
            Evidence::Unavailable(why) => {
                return Err(changed(format!(
                    "the evidence of row {} is unavailable: {why}",
                    row.id
                )));
            }
            Evidence::ItemPresent => {}
            Evidence::RecordOnly | Evidence::Absent if row.destroy_started_at.is_some() => {}
            Evidence::RecordOnly | Evidence::Absent => {
                return Err(changed(format!(
                    "the item of row {} is not in its attempt directory; 'brot doctor' reports it",
                    row.id
                )));
            }
        }
        let _defer = ports.signals.defer();
        let now = self.now();
        if row.destroy_started_at.is_none() {
            store::write(self.store, |tx| {
                tx.set_quarantine_marker(row.id, QuarantineMarker::DestroyStarted, Some(&now))
            })?;
        }
        ports.checkpoints.reach(Checkpoint::AfterDestroyStarted);
        let report = delete::delete_payload(&row, ports)?;
        // Delete any linked held Git backup refs (e.g. worktree archive HEAD +
        // `.private/…` refs). A failure on an individual ref is recorded as a
        // skip and never aborts purging the archive or sibling refs.
        let linked: Vec<BackupRefRow> =
            store::read(self.store, |r| r.backup_refs_for_quarantine_item(row.id))?
                .into_iter()
                .filter(|b| {
                    b.object_id == id
                        && b.state == BackupRefState::Held
                        && b.restore_started_at.is_none()
                })
                .collect();
        let mut purged_refs: Vec<PurgedBackupRef> = Vec::new();
        let mut purged_rows: Vec<BackupRefRow> = Vec::new();
        let mut ref_skips: Vec<(ObjectId, &'static str, String)> = Vec::new();
        for b in &linked {
            match delete_backup_ref_in_git(b, ports) {
                Ok(RefDeleteOutcome::Deleted) => {
                    purged_rows.push(b.clone());
                    purged_refs.push(purged_backup_ref(b, None));
                }
                Ok(RefDeleteOutcome::AlreadyGone(note)) => {
                    purged_rows.push(b.clone());
                    purged_refs.push(purged_backup_ref(b, Some(note)));
                }
                Err(e) => ref_skips.push((b.object_id, e.code.as_str(), e.message)),
            }
        }
        store::write(self.store, |tx| {
            self.purged_tx(tx, caller, &row, &now)?;
            for b in &purged_rows {
                if let Some(cur) = tx.backup_ref(b.id)?
                    && verify_backup_ref_purgeable(&cur, b, id).is_ok()
                {
                    tx.set_backup_ref_state(b.id, BackupRefState::Purged, &now)?;
                }
            }
            // CF-4: if any linked Git backup ref failed to delete, detach all
            // surviving held `backup_refs` onto a historical `disposed` ObjectId
            // (clearing `quarantine_item_id`) so `db export -> db import` always
            // passes `validate_v16_semantic_integrity`.
            if !tx
                .backup_refs_for_object(id, &[BackupRefState::Held])?
                .is_empty()
            {
                let actor = self.actor(tx, caller, &now)?;
                let cur = require_object(tx, id)?;
                self.detach_held_backup_refs_tx(tx, &actor, &cur, &now)?;
            }
            Ok(())
        })?;
        drop(_defer);
        let mut left = report.left;
        left.extend(self.sweep_after(&row, ports));
        Ok((left, purged_refs, ref_skips))
    }

    /// Step 5 of a purge (design §9.5, ADR-0001 §2.3.4), inside the caller's
    /// write transaction: mark the quarantine row `purged` with `closed_at`,
    /// ALWAYS transition the purged `ObjectId` to `ledger_state = 'disposed'`
    /// (`Status::Cleaned`, NEVER reactivating it onto `(type, locator_key)`),
    /// and append one `purge` action.
    ///
    /// The caller holds the object's lock, has deleted the payload, and passes
    /// the row as it read it; the row must still be `held` in `tx`.
    ///
    /// # Errors
    /// `BROT509` when the row vanished or is not `held`; storage failure.
    pub(super) fn purged_tx(
        &self,
        tx: &mut dyn StoreTx,
        caller: &Caller,
        row: &QuarantineRow,
        now: &str,
    ) -> Result<(), BrotError> {
        let actor: Actor = self.actor(tx, caller, now)?;
        let held = tx
            .quarantine_item(row.id)?
            .filter(|q| q.state == QuarantineState::Held)
            .ok_or_else(|| changed(format!("quarantine row {} is no longer held", row.id)))?;
        let cur = require_object(tx, held.object_id)?;
        tx.set_quarantine_state(row.id, QuarantineState::Purged, now)?;
        let planes = ObjectPlanes {
            intent: Intent::Ephemeral,
            observed_state: ObservedState::Absent,
            observed_confidence: Some(ObservedConfidence::Verified),
            observed_fingerprint: cur.planes.observed_fingerprint,
            observed_reason: Some("purged from quarantine".to_owned()),
            observed_at: Some(now.to_owned()),
            ledger_state: LedgerState::Disposed,
        };
        Self::refresh_planes(
            tx,
            row.object_id,
            planes,
            Some("purged from quarantine"),
            None,
            true,
            now,
        )?;
        self.log(
            tx,
            &actor,
            Action::Purge,
            Some(row.object_id),
            &json!({ "item": row.id.0, "quarantine_path": row.quarantine_path }),
            now,
        )?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "quarantine_tests.rs"]
mod tests;
