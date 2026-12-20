//! Shared Migration 16 three-plane backfill planner, `v16` semantic integrity
//! validator, and PR non-canonical alias metadata reconstructor (ADR-0001 §2.4).
//!
//! Both `migrate_v16_sqlite` (in `src/dbio.rs`) and `Services::db_import` (for
//! `SqliteStore` and `InMemoryStore`) execute [`plan_v16_backfill`] so all
//! three upgrade paths produce byte-identical state.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::Serialize;
use serde_json::{Value, json};

use super::{
    ID_FLOOR_PREFIX, MAX_ID, RekeyV14Report, Row, Tables, pr_locator_pair_v14, pr_url_from_row_v14,
};
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    Action, BlockerId, Intent, LedgerState, ObjectId, ObjectPlanes, ObservedConfidence,
    ObservedState, RegistrationId, Source, Status, ValidationReason,
};
use crate::status::{StatusFacts, derive_status, derive_status_only};

/// Sentinel `action_log.machine_id` stamped on synthetic `Action::Register`
/// rows when the moved registration was NOT classified as local by
/// `local_registration_ids`, ensuring imported/pre-import rows can never be
/// promoted to local provenance (ADR-0001 §2.4 Step 3a).
pub const IMPORTED_MIGRATION_16_MACHINE_ID: &str = "imported-migration-16";

/// Summary of a v16 backfill pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct BackfillV16Report {
    /// Existing objects backfilled with 3-plane columns.
    pub backfilled_objects: usize,
    /// Quarantined objects whose post-hold registrations were split into fresh live rows.
    pub split_quarantined: usize,
    /// Unlinked held `backup_refs` generations detached onto dedicated historical `disposed` rows.
    pub detached_backup_generations: usize,
}

/// Snapshot of one existing `objects` row fed into [`plan_v16_backfill`].
#[derive(Debug, Clone)]
pub struct V16ObjectInput {
    /// Object ID.
    pub id: i64,
    /// `type`.
    pub type_key: String,
    /// `subtype`.
    pub subtype: Option<String>,
    /// `locator_key`.
    pub locator_key: String,
    /// `locator_json`.
    pub locator_json: String,
    /// Pre-v16 `status`.
    pub status: String,
    /// `needs_validation`.
    pub needs_validation: bool,
    /// `validation_reason`.
    pub validation_reason: Option<ValidationReason>,
    /// `status_checked_at`.
    pub status_checked_at: String,
    /// `status_reason`.
    pub status_reason: String,
    /// `created_at`.
    pub created_at: String,
    /// `updated_at`.
    pub updated_at: String,
    /// `close_verified`.
    pub close_verified: Option<String>,
    /// `close_prior_status`.
    pub close_prior_status: Option<String>,
    /// `repo_common_dir`.
    pub repo_common_dir: Option<String>,
}

/// Snapshot of one `sessions` row (`id -> harness`).
#[derive(Debug, Clone)]
pub struct V16SessionInput {
    /// Session ID.
    pub id: i64,
    /// Harness slug.
    pub harness: String,
}

/// Snapshot of one `registrations` row.
#[derive(Debug, Clone)]
pub struct V16RegistrationInput {
    /// Registration ID.
    pub id: i64,
    /// Object ID.
    pub object_id: i64,
    /// Session ID.
    pub session_id: Option<i64>,
    /// Source.
    pub source: Source,
    /// `created_at`.
    pub created_at: String,
    /// `last_seen_at`.
    pub last_seen_at: Option<String>,
    /// `lifetime`.
    pub lifetime: i64,
}

/// Snapshot of one `notes` row (identified by `id` in SQLite or `index` in `Tables`).
#[derive(Debug, Clone)]
pub struct V16NoteInput {
    /// Stable identifier (`notes.id` in SQLite, or row index in `Tables`).
    pub key: i64,
    /// Object ID.
    pub object_id: i64,
    /// `created_at`.
    pub created_at: String,
}

/// Snapshot of one `blockers` row.
#[derive(Debug, Clone)]
pub struct V16BlockerInput {
    /// Blocker ID.
    pub id: i64,
    /// Owning object ID.
    pub object_id: i64,
    /// Condition name, if checked.
    pub condition: Option<String>,
    /// Condition reference, if checked.
    pub reference: Option<String>,
    /// `state` (`open`, `satisfied`, `resolved`).
    pub state: String,
}

/// Snapshot of one `object_links` row.
#[derive(Debug, Clone)]
pub struct V16ObjectLinkInput {
    /// Dependent object ID.
    pub src: i64,
    /// Target object ID.
    pub dst: i64,
    /// Link kind (`depends_on`).
    pub kind: String,
    /// `created_at`.
    pub created_at: String,
}

/// Snapshot of one `clean_claims` row.
#[derive(Debug, Clone)]
pub struct V16ClaimInput {
    /// Claimed object ID.
    pub object_id: i64,
    /// `prior_status`.
    pub prior_status: String,
    /// `prior_reason`.
    pub prior_reason: String,
}

/// Snapshot of one `quarantine_items` row.
#[derive(Debug, Clone)]
pub struct V16QuarantineInput {
    /// Row ID.
    pub id: i64,
    /// Object ID.
    pub object_id: i64,
    /// `state`.
    pub state: String,
    /// `restore_started_at`.
    pub restore_started_at: Option<String>,
}

/// Snapshot of one `backup_refs` row.
#[derive(Debug, Clone)]
pub struct V16BackupRefInput {
    /// Row ID.
    pub id: i64,
    /// Object ID.
    pub object_id: i64,
    /// Linked `quarantine_items.id`, if any.
    pub quarantine_item_id: Option<i64>,
    /// `repo_common_dir`.
    pub repo_common_dir: String,
    /// `ref_name`.
    pub ref_name: String,
    /// `created_at`.
    pub created_at: String,
    /// `state`.
    pub state: String,
    /// `restore_started_at`.
    pub restore_started_at: Option<String>,
}

/// Snapshot of one `action_log` row.
#[derive(Debug, Clone)]
pub struct V16ActionInput {
    /// Action ID.
    pub id: i64,
    /// Timestamp.
    pub ts: String,
    /// Action text.
    pub action: String,
    /// Object ID.
    pub object_id: Option<i64>,
    /// Session ID.
    pub session_id: Option<i64>,
    /// Harness slug.
    pub harness: Option<String>,
    /// Trust source text.
    pub trust: String,
    /// Hostname.
    pub hostname: String,
    /// Machine ID.
    pub machine_id: String,
    /// OS user.
    pub os_user: String,
    /// JSON detail string.
    pub detail: String,
}

/// Complete database input for [`plan_v16_backfill`].
#[derive(Debug, Clone)]
pub struct V16Input {
    /// `meta['machine_id']` of the DB being migrated (unused for local
    /// classification when `is_import == true`).
    pub machine_id: String,
    /// True during `db import` (no imported registration is treated as local).
    pub is_import: bool,
    /// Current `brot` binary version stamped on synthetic audit rows.
    pub brot_version: String,
    /// Current UTC timestamp for synthetic `doctor-fix` detach rows.
    pub now: String,
    /// Current `meta['id_floor.objects']` (0 if unset).
    pub id_floor_objects: i64,
    /// Current `meta['id_floor.action_log']` (0 if unset).
    pub id_floor_action_log: i64,
    /// All `objects` rows (ordered by `id ASC`).
    pub objects: Vec<V16ObjectInput>,
    /// All `sessions` rows.
    pub sessions: Vec<V16SessionInput>,
    /// All `registrations` rows (ordered by `id ASC`).
    pub registrations: Vec<V16RegistrationInput>,
    /// All `notes` rows (ordered by `id` / insertion order).
    pub notes: Vec<V16NoteInput>,
    /// All `blockers` rows (ordered by `id ASC`).
    pub blockers: Vec<V16BlockerInput>,
    /// All `object_links` rows.
    pub object_links: Vec<V16ObjectLinkInput>,
    /// All `clean_claims` rows.
    pub claims: Vec<V16ClaimInput>,
    /// All `quarantine_items` rows.
    pub quarantine_items: Vec<V16QuarantineInput>,
    /// All `backup_refs` rows (ordered by `id ASC`).
    pub backup_refs: Vec<V16BackupRefInput>,
    /// All `action_log` rows (ordered by `id ASC`).
    pub action_log: Vec<V16ActionInput>,
}

/// Update to apply to an existing `objects` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V16ObjectUpdate {
    /// Target object ID.
    pub id: i64,
    /// Derived status.
    pub status: Status,
    /// Derived status reason.
    pub status_reason: String,
    /// Updated `needs_validation`.
    pub needs_validation: bool,
    /// Updated `validation_reason`.
    pub validation_reason: Option<ValidationReason>,
    /// Backfilled three-plane state.
    pub planes: ObjectPlanes,
}

/// New `objects` row inserted by Step 3a (post-hold live split) or Step 3b
/// (dedicated historical `disposed` backup-ref holder).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V16NewObject {
    /// Allocated ID (strictly above `id_floor.objects` and existing max ID).
    pub id: i64,
    /// `type`.
    pub type_key: String,
    /// `subtype`.
    pub subtype: Option<String>,
    /// `locator_key`.
    pub locator_key: String,
    /// `locator_json`.
    pub locator_json: String,
    /// Derived `status`.
    pub status: Status,
    /// `needs_validation`.
    pub needs_validation: bool,
    /// `validation_reason`.
    pub validation_reason: Option<ValidationReason>,
    /// `status_checked_at`.
    pub status_checked_at: String,
    /// `status_reason`.
    pub status_reason: String,
    /// `created_at`.
    pub created_at: String,
    /// `updated_at`.
    pub updated_at: String,
    /// `lifetime`.
    pub lifetime: i64,
    /// `repo_common_dir`.
    pub repo_common_dir: Option<String>,
    /// Backfilled three-plane state.
    pub planes: ObjectPlanes,
}

/// Registration reassignment produced by Step 3a.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V16MoveRegistration {
    /// Registration ID.
    pub id: i64,
    /// New owning object ID.
    pub new_object_id: i64,
    /// Aligned `registrations.lifetime` matching `new_object_id.lifetime`.
    pub new_lifetime: i64,
}

/// Note reassignment produced by Step 3a.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V16MoveNote {
    /// Note key (`notes.id` in SQLite, or row index in `Tables`).
    pub key: i64,
    /// New owning object ID.
    pub new_object_id: i64,
}

/// Blocker owner reassignment produced by Step 3a.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V16MoveBlocker {
    /// Blocker ID.
    pub id: i64,
    /// New owning object ID.
    pub new_object_id: i64,
}

/// Inbound `object-cleaned` blocker reference repointing produced by Step 3a.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V16RepointBlocker {
    /// Blocker ID.
    pub id: i64,
    /// New `reference` (`obj_<new_id>`).
    pub new_reference: String,
}

/// Inbound `object_links` target repointing produced by Step 3a.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V16RepointLink {
    /// Dependent `src`.
    pub src: i64,
    /// Old `dst`.
    pub old_dst: i64,
    /// New `dst`.
    pub new_dst: i64,
    /// `kind`.
    pub kind: String,
}

/// `backup_refs` update produced by Step 3b (moving to a dedicated historical
/// `disposed` object and/or clearing stale `quarantine_item_id = NULL`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V16UpdateBackupRef {
    /// Backup ref row ID.
    pub id: i64,
    /// New owning `object_id` (same as original when only clearing stale `quarantine_item_id`).
    pub new_object_id: i64,
    /// Always `true` when updated by Step 3b (clears `quarantine_item_id = NULL`).
    pub clear_quarantine_item_id: bool,
}

/// Synthetic append-only `action_log` entry appended by Step 3a or Step 3b.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct V16NewAction {
    /// Allocated action ID (strictly above `id_floor.action_log` and existing max ID).
    pub id: i64,
    /// Timestamp.
    pub ts: String,
    /// Action kind.
    pub action: Action,
    /// Target object ID.
    pub object_id: Option<i64>,
    /// Session ID.
    pub session_id: Option<i64>,
    /// Harness slug.
    pub harness: Option<String>,
    /// Trust source.
    pub trust: Source,
    /// Hostname.
    pub hostname: String,
    /// Machine ID.
    pub machine_id: String,
    /// OS user.
    pub os_user: String,
    /// `brot` version.
    pub brot_version: String,
    /// JSON detail string.
    pub detail: String,
}

/// Deterministic mutation plan produced by [`plan_v16_backfill`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct V16MigrationPlan {
    /// Summary counters.
    pub report: BackfillV16Report,
    /// Plane/status/validation updates to existing objects.
    pub object_updates: Vec<V16ObjectUpdate>,
    /// Fresh objects allocated by Steps 3a and 3b.
    pub new_objects: Vec<V16NewObject>,
    /// Registrations reassigned by Step 3a.
    pub move_registrations: Vec<V16MoveRegistration>,
    /// Notes reassigned by Step 3a.
    pub move_notes: Vec<V16MoveNote>,
    /// Owned blockers reassigned by Step 3a.
    pub move_blockers: Vec<V16MoveBlocker>,
    /// Inbound `object-cleaned` blockers repointed by Step 3a.
    pub repoint_blockers: Vec<V16RepointBlocker>,
    /// Inbound `object_links` repointed by Step 3a.
    pub repoint_links: Vec<V16RepointLink>,
    /// `backup_refs` updates produced by Step 3b.
    pub update_backup_refs: Vec<V16UpdateBackupRef>,
    /// Synthetic `action_log` entries appended by Steps 3a and 3b.
    pub new_actions: Vec<V16NewAction>,
}

fn alloc_id(counter: &mut i64, table: &str) -> Result<i64, BrotError> {
    if *counter >= MAX_ID {
        return Err(BrotError::new(
            ErrorCode::Io,
            format!("{table} IDs are exhausted: migration 16 cannot allocate past 2^53"),
        ));
    }
    *counter += 1;
    Ok(*counter)
}

fn parse_detail(detail: &str) -> Option<Value> {
    serde_json::from_str::<Value>(detail).ok()
}

fn assume_lost_member_ids(a: &V16ActionInput) -> Vec<i64> {
    if a.action != "doctor-fix" {
        return Vec::new();
    }
    let Some(v) = parse_detail(&a.detail) else {
        return Vec::new();
    };
    if v.get("assume_lost").and_then(Value::as_bool) != Some(true) {
        return Vec::new();
    }
    let mut ids = Vec::new();
    if let Some(oid) = a.object_id {
        ids.push(oid);
    }
    if let Some(arr) = v.get("members").and_then(Value::as_array) {
        for item in arr {
            if let Some(n) = item.as_i64() {
                ids.push(n);
            } else if let Some(oid) = item.as_str().and_then(|s| s.parse::<ObjectId>().ok()) {
                ids.push(oid.0);
            }
        }
    }
    ids
}

fn is_gone_history_action(action: &str) -> bool {
    matches!(
        action,
        "doctor-fix"
            | "reconcile"
            | "register"
            | "restore"
            | "clean"
            | "clean-hook"
            | "clean-manual"
    )
}

fn backup_generation_base(ref_name: &str) -> &str {
    ref_name.split(".private/").next().unwrap_or(ref_name)
}

fn local_reg_ids_for(
    obj_id: i64,
    regs: &[&V16RegistrationInput],
    actions: &[&V16ActionInput],
    newest_import_id: Option<i64>,
    machine_id: &str,
    is_import: bool,
) -> HashSet<i64> {
    if is_import {
        return HashSet::new();
    }
    let Some(import_id) = newest_import_id else {
        return regs.iter().map(|r| r.id).collect();
    };
    let named: HashSet<i64> = actions
        .iter()
        .filter(|a| {
            a.object_id == Some(obj_id)
                && a.action == "register"
                && a.id > import_id
                && a.machine_id == machine_id
        })
        .filter_map(|a| {
            parse_detail(&a.detail)?
                .get("registration")?
                .as_str()?
                .parse::<RegistrationId>()
                .ok()
                .map(|rid| rid.0)
        })
        .collect();
    regs.iter()
        .map(|r| r.id)
        .filter(|id| named.contains(id))
        .collect()
}

/// Compute the complete, deterministic Migration 16 backfill plan (Steps 1–4
/// of ADR-0001 §2.4).
///
/// # Errors
/// `BROT101` if allocating a new object or action ID would exceed [`MAX_ID`].
#[expect(
    clippy::too_many_lines,
    reason = "implements ADR-0001 §2.4 Steps 1–4 atomically"
)]
pub fn plan_v16_backfill(input: &V16Input) -> Result<V16MigrationPlan, BrotError> {
    let mut plan = V16MigrationPlan::default();

    let mut next_obj_id = input
        .objects
        .iter()
        .map(|o| o.id)
        .max()
        .unwrap_or(0)
        .max(input.id_floor_objects);
    let mut next_act_id = input
        .action_log
        .iter()
        .map(|a| a.id)
        .max()
        .unwrap_or(0)
        .max(input.id_floor_action_log);

    // Index inputs for fast O(1) lookup.
    let session_harness: HashMap<i64, &str> = input
        .sessions
        .iter()
        .map(|s| (s.id, s.harness.as_str()))
        .collect();
    let claims_by_obj: HashMap<i64, &V16ClaimInput> =
        input.claims.iter().map(|c| (c.object_id, c)).collect();

    let mut held_q_by_obj: HashMap<i64, &V16QuarantineInput> = HashMap::new();
    for q in &input.quarantine_items {
        if q.state == "held" {
            held_q_by_obj.insert(q.object_id, q);
        }
    }

    let mut held_brefs_by_obj: HashMap<i64, Vec<&V16BackupRefInput>> = HashMap::new();
    for b in &input.backup_refs {
        if b.state == "held" {
            held_brefs_by_obj.entry(b.object_id).or_default().push(b);
        }
    }

    let mut regs_by_obj: HashMap<i64, Vec<&V16RegistrationInput>> = HashMap::new();
    for r in &input.registrations {
        regs_by_obj.entry(r.object_id).or_default().push(r);
    }

    let mut notes_by_obj: HashMap<i64, Vec<&V16NoteInput>> = HashMap::new();
    for n in &input.notes {
        notes_by_obj.entry(n.object_id).or_default().push(n);
    }

    let mut actions_by_obj: HashMap<i64, Vec<&V16ActionInput>> = HashMap::new();
    // Pre-index the newest gone-history action per object in one O(actions) pass:
    // maps `object_id -> (action_id, is_assume_lost)` so Priority 10 is O(1).
    let mut latest_gone_action_by_obj: HashMap<i64, (i64, bool)> = HashMap::new();
    let mut newest_import_id: Option<i64> = None;
    let mut blocker_add_action_id: HashMap<i64, i64> = HashMap::new();
    let mut link_add_actions: HashMap<(i64, i64), i64> = HashMap::new();
    for a in &input.action_log {
        if a.action == "import" {
            newest_import_id = Some(newest_import_id.map_or(a.id, |cur| cur.max(a.id)));
        }
        if let Some(oid) = a.object_id {
            actions_by_obj.entry(oid).or_default().push(a);
            if is_gone_history_action(&a.action) {
                latest_gone_action_by_obj
                    .entry(oid)
                    .and_modify(|cur| {
                        if a.id >= cur.0 {
                            *cur = (a.id, false);
                        }
                    })
                    .or_insert((a.id, false));
            }
        }
        for oid in assume_lost_member_ids(a) {
            latest_gone_action_by_obj
                .entry(oid)
                .and_modify(|cur| {
                    if a.id >= cur.0 {
                        *cur = (a.id, true);
                    }
                })
                .or_insert((a.id, true));
        }
        if a.action == "blocker-add"
            && let Some(v) = parse_detail(&a.detail)
            && let Some(bid) = v
                .get("blocker")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<BlockerId>().ok())
        {
            blocker_add_action_id
                .entry(bid.0)
                .and_modify(|cur| *cur = (*cur).max(a.id))
                .or_insert(a.id);
        }
        if a.action == "link"
            && let Some(src) = a.object_id
            && let Some(v) = parse_detail(&a.detail)
            && v.get("added").and_then(Value::as_bool) == Some(true)
            && let Some(dst) = v
                .get("depends_on")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<ObjectId>().ok())
        {
            link_add_actions
                .entry((src, dst.0))
                .and_modify(|cur| *cur = (*cur).max(a.id))
                .or_insert(a.id);
        }
    }

    // Track per-object mutable working state through Steps 1–4.
    struct WorkingObj {
        planes: ObjectPlanes,
        needs_validation: bool,
        validation_reason: Option<ValidationReason>,
    }

    let mut working: BTreeMap<i64, WorkingObj> = BTreeMap::new();

    // =========================================================================
    // Step 1 — Conservative, honest plane backfill (Priorities 1..=12)
    // =========================================================================
    for obj in &input.objects {
        let obj_actions = actions_by_obj.get(&obj.id).map_or(&[][..], Vec::as_slice);
        let has_restoring = held_q_by_obj
            .get(&obj.id)
            .is_some_and(|q| q.restore_started_at.is_some())
            || held_brefs_by_obj
                .get(&obj.id)
                .is_some_and(|bs| bs.iter().any(|b| b.restore_started_at.is_some()));

        let obs_ts = if obj.status_checked_at.is_empty() {
            obj.updated_at.clone()
        } else {
            obj.status_checked_at.clone()
        };

        let planes = if has_restoring {
            // Priority 1
            ObjectPlanes {
                intent: Intent::Ephemeral,
                observed_state: ObservedState::Unknown,
                observed_confidence: None,
                observed_fingerprint: None,
                observed_reason: None,
                observed_at: None,
                ledger_state: LedgerState::Restoring,
            }
        } else if obj.status == "cleaning"
            && claims_by_obj
                .get(&obj.id)
                .is_some_and(|c| c.prior_status == "gone")
        {
            // Priority 2
            let reason = claims_by_obj
                .get(&obj.id)
                .map(|c| c.prior_reason.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| Some(obj.status_reason.clone()));
            ObjectPlanes {
                intent: Intent::Ephemeral,
                observed_state: ObservedState::Absent,
                observed_confidence: Some(ObservedConfidence::Verified),
                observed_fingerprint: None,
                observed_reason: reason,
                observed_at: Some(obs_ts),
                ledger_state: LedgerState::Claiming,
            }
        } else if obj.status == "cleaning" {
            // Priority 3
            ObjectPlanes {
                intent: Intent::Ephemeral,
                observed_state: ObservedState::Unknown,
                observed_confidence: None,
                observed_fingerprint: None,
                observed_reason: None,
                observed_at: None,
                ledger_state: LedgerState::Claiming,
            }
        } else if obj.status == "quarantined" {
            // Priority 4
            ObjectPlanes {
                intent: Intent::Ephemeral,
                observed_state: ObservedState::Absent,
                observed_confidence: Some(ObservedConfidence::Verified),
                observed_fingerprint: None,
                observed_reason: Some(obj.status_reason.clone()),
                observed_at: Some(obs_ts),
                ledger_state: LedgerState::Quarantined,
            }
        } else if obj.status == "keep" {
            // Priority 5
            ObjectPlanes {
                intent: Intent::Pinned,
                observed_state: ObservedState::Unknown,
                observed_confidence: None,
                observed_fingerprint: None,
                observed_reason: None,
                observed_at: None,
                ledger_state: LedgerState::None,
            }
        } else if obj.status == "cleaned" && obj.close_verified.as_deref() == Some("unverified") {
            let latest_clean_hook_id = obj_actions
                .iter()
                .filter(|a| a.action == "clean-hook")
                .map(|a| a.id)
                .max();
            let has_newer_explicit_disposal = obj_actions.iter().any(|a| {
                let newer = latest_clean_hook_id.is_none_or(|ch| a.id > ch);
                if !newer {
                    return false;
                }
                match a.action.as_str() {
                    "clean-manual" => {
                        parse_detail(&a.detail)
                            .and_then(|v| v.get("verified")?.as_str().map(str::to_owned))
                            .as_deref()
                            != Some("exists")
                    }
                    "clean" => {
                        parse_detail(&a.detail)
                            .and_then(|v| v.get("outcome")?.as_str().map(str::to_owned))
                            .as_deref()
                            != Some("released")
                    }
                    _ => false,
                }
            });
            if has_newer_explicit_disposal {
                // Priority 6
                ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Unknown,
                    observed_confidence: None,
                    observed_fingerprint: None,
                    observed_reason: None,
                    observed_at: None,
                    ledger_state: LedgerState::Disposed,
                }
            } else {
                // Priority 7
                let intent = if obj.close_prior_status.as_deref() == Some("keep") {
                    Intent::Pinned
                } else {
                    Intent::Ephemeral
                };
                ObjectPlanes {
                    intent,
                    observed_state: ObservedState::Absent,
                    observed_confidence: Some(ObservedConfidence::Unverified),
                    observed_fingerprint: None,
                    observed_reason: Some(obj.status_reason.clone()),
                    observed_at: Some(obs_ts),
                    ledger_state: LedgerState::None,
                }
            }
        } else if obj.status == "cleaned" && obj.close_verified.as_deref() == Some("verified") {
            // Priority 8
            ObjectPlanes {
                intent: Intent::Ephemeral,
                observed_state: ObservedState::Absent,
                observed_confidence: Some(ObservedConfidence::Verified),
                observed_fingerprint: None,
                observed_reason: Some(obj.status_reason.clone()),
                observed_at: Some(obs_ts),
                ledger_state: LedgerState::Disposed,
            }
        } else if obj.status == "cleaned" {
            // Priority 9
            ObjectPlanes {
                intent: Intent::Ephemeral,
                observed_state: ObservedState::Unknown,
                observed_confidence: None,
                observed_fingerprint: None,
                observed_reason: None,
                observed_at: None,
                ledger_state: LedgerState::Disposed,
            }
        } else if obj.status == "gone" {
            let is_assume_lost = latest_gone_action_by_obj
                .get(&obj.id)
                .is_some_and(|&(_, assumed)| assumed);
            if is_assume_lost {
                // Priority 10
                ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Unknown,
                    observed_confidence: None,
                    observed_fingerprint: None,
                    observed_reason: None,
                    observed_at: None,
                    ledger_state: LedgerState::Abandoned,
                }
            } else {
                // Priority 11
                ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Absent,
                    observed_confidence: Some(ObservedConfidence::Verified),
                    observed_fingerprint: None,
                    observed_reason: Some(obj.status_reason.clone()),
                    observed_at: Some(obs_ts),
                    ledger_state: LedgerState::None,
                }
            }
        } else {
            // Priority 12: ready / active / blocked
            ObjectPlanes::ephemeral_unknown()
        };

        // =====================================================================
        // Step 2 — Recover validation provenance on unverified closes
        // =====================================================================
        let is_pending_unverified = matches!(
            (
                planes.observed_state,
                planes.observed_confidence,
                planes.ledger_state,
            ),
            (
                ObservedState::Absent,
                Some(ObservedConfidence::Unverified),
                LedgerState::None,
            )
        );
        let (needs_validation, validation_reason) = if is_pending_unverified {
            let latest_ch = obj_actions.iter().rev().find(|a| a.action == "clean-hook");
            let parsed_ch = latest_ch.and_then(|a| parse_detail(&a.detail));
            let prior_nv = parsed_ch
                .as_ref()
                .and_then(|v| v.get("prior_needs_validation")?.as_bool());
            let prior_vr = parsed_ch
                .as_ref()
                .and_then(|v| v.get("prior_validation_reason")?.as_str())
                .and_then(|s| s.parse::<ValidationReason>().ok());

            let regs = regs_by_obj.get(&obj.id).map_or(&[][..], Vec::as_slice);
            let local_ids = local_reg_ids_for(
                obj.id,
                regs,
                obj_actions,
                newest_import_id,
                &input.machine_id,
                input.is_import,
            );
            let has_imported = regs.iter().any(|r| !local_ids.contains(&r.id));
            let local_regs: Vec<&V16RegistrationInput> = regs
                .iter()
                .copied()
                .filter(|r| local_ids.contains(&r.id))
                .collect();
            let newest_local_low_trust = local_regs
                .iter()
                .rev()
                .find(|r| matches!(r.source, Source::Hook | Source::Unattributed))
                .map(|r| r.source);

            let compute_reason = |fallback: ValidationReason| -> Option<ValidationReason> {
                if newest_local_low_trust.is_none() && has_imported {
                    Some(ValidationReason::Imported)
                } else {
                    prior_vr
                        .or(obj.validation_reason)
                        .or(match newest_local_low_trust {
                            Some(Source::Hook) => Some(ValidationReason::HookCapture),
                            Some(Source::Unattributed) => Some(ValidationReason::Unattributed),
                            _ => Some(fallback),
                        })
                }
            };

            match prior_nv {
                Some(false) => (false, None),
                Some(true) => (true, compute_reason(ValidationReason::Revived)),
                None => {
                    // Absent or ambiguous: fall back conservatively using local
                    // registrations, Action::Validate, and Action::Import.
                    let latest_reg_ts = regs.iter().map(|r| r.created_at.as_str()).max();
                    let has_local_validate = !input.is_import
                        && obj_actions.iter().any(|a| {
                            a.action == "validate"
                                && newest_import_id.is_none_or(|imp| {
                                    a.id > imp && a.machine_id == input.machine_id
                                })
                                && latest_reg_ts.is_none_or(|ts| a.ts.as_str() >= ts)
                        });
                    let has_local_explicit = local_regs.iter().any(|r| r.source.is_explicit());
                    if !regs.is_empty() && (has_local_validate || has_local_explicit) {
                        (false, None)
                    } else {
                        (true, compute_reason(ValidationReason::Recovered))
                    }
                }
            }
        } else {
            (obj.needs_validation, obj.validation_reason)
        };

        working.insert(
            obj.id,
            WorkingObj {
                planes,
                needs_validation,
                validation_reason,
            },
        );
        plan.report.backfilled_objects += 1;
    }

    // Track which (type, locator_key) slots already have a live owner after Step 1.
    let mut open_blockers_by_obj: HashMap<i64, usize> = HashMap::new();
    for b in &input.blockers {
        if b.state == "open" {
            *open_blockers_by_obj.entry(b.object_id).or_insert(0) += 1;
        }
    }
    let mut live_locators: HashSet<(String, String)> = HashSet::new();
    for obj in &input.objects {
        let w = &working[&obj.id];
        let open = open_blockers_by_obj.get(&obj.id).copied().unwrap_or(0);
        if derive_status_only(&w.planes, open).is_live_locator() {
            live_locators.insert((obj.type_key.clone(), obj.locator_key.clone()));
        }
    }

    // Track current owner of each blocker (updated by Step 3a) and current links.
    let mut blocker_owner: HashMap<i64, i64> =
        input.blockers.iter().map(|b| (b.id, b.object_id)).collect();
    let mut existing_links: HashSet<(i64, i64, String)> = input
        .object_links
        .iter()
        .map(|l| (l.src, l.dst, l.kind.clone()))
        .collect();

    // =========================================================================
    // Step 3a — Split legacy post-hold quarantine registrations
    // =========================================================================
    let mut step3a_new_ids: Vec<(usize, i64)> = Vec::new();
    for obj in &input.objects {
        if working[&obj.id].planes.ledger_state != LedgerState::Quarantined {
            continue;
        }
        if !held_q_by_obj.contains_key(&obj.id) {
            continue;
        }
        let obj_actions = actions_by_obj.get(&obj.id).map_or(&[][..], Vec::as_slice);
        let Some(hold_clean) = obj_actions
            .iter()
            .filter(|a| a.action == "clean")
            .max_by_key(|a| a.id)
        else {
            continue;
        };
        let post_hold_reg_actions: Vec<&V16ActionInput> = obj_actions
            .iter()
            .copied()
            .filter(|a| a.id > hold_clean.id && a.action == "register")
            .collect();
        if post_hold_reg_actions.is_empty() {
            continue;
        }
        let slot = (obj.type_key.clone(), obj.locator_key.clone());
        if live_locators.contains(&slot) {
            continue;
        }

        // Classify registrations on `old_id` BEFORE moving any registration.
        let all_obj_regs = regs_by_obj.get(&obj.id).map_or(&[][..], Vec::as_slice);
        let local_ids = local_reg_ids_for(
            obj.id,
            all_obj_regs,
            obj_actions,
            newest_import_id,
            &input.machine_id,
            input.is_import,
        );

        let mut action_by_reg_id: HashMap<i64, &V16ActionInput> = HashMap::new();
        let mut unnamed_reg_actions: Vec<&V16ActionInput> = Vec::new();
        for a in &post_hold_reg_actions {
            if let Some(rid) = parse_detail(&a.detail).and_then(|v| {
                v.get("registration")?
                    .as_str()?
                    .parse::<RegistrationId>()
                    .ok()
            }) {
                action_by_reg_id.insert(rid.0, a);
            } else {
                unnamed_reg_actions.push(a);
            }
        }
        let moved_regs: Vec<&V16RegistrationInput> = all_obj_regs
            .iter()
            .copied()
            .filter(|r| action_by_reg_id.contains_key(&r.id))
            .collect();

        let new_id = alloc_id(&mut next_obj_id, "objects")?;
        live_locators.insert(slot);

        let new_lifetime = moved_regs
            .iter()
            .map(|r| r.lifetime)
            .max()
            .unwrap_or(1)
            .max(1);
        let created_at = moved_regs
            .iter()
            .map(|r| r.created_at.as_str())
            .chain(post_hold_reg_actions.iter().map(|a| a.ts.as_str()))
            .min()
            .unwrap_or(obj.updated_at.as_str())
            .to_owned();
        let updated_at = moved_regs
            .iter()
            .map(|r| r.last_seen_at.as_deref().unwrap_or(r.created_at.as_str()))
            .chain(post_hold_reg_actions.iter().map(|a| a.ts.as_str()))
            .max()
            .unwrap_or(created_at.as_str())
            .to_owned();

        let has_explicit_post_hold = moved_regs.iter().any(|r| r.source.is_explicit())
            || unnamed_reg_actions
                .iter()
                .any(|a| a.trust.parse::<Source>().is_ok_and(Source::is_explicit));
        let (new_nv, new_vr) = if has_explicit_post_hold {
            (false, None)
        } else {
            (true, Some(ValidationReason::Revived))
        };

        // Move post-hold registrations (aligning `registrations.lifetime = new_lifetime`).
        for r in &moved_regs {
            plan.move_registrations.push(V16MoveRegistration {
                id: r.id,
                new_object_id: new_id,
                new_lifetime,
            });
            let src_action = action_by_reg_id.get(&r.id).copied();
            let hostname = src_action
                .map(|a| a.hostname.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "migration".to_owned());
            let os_user = src_action
                .map(|a| a.os_user.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "migration".to_owned());
            let harness = r
                .session_id
                .and_then(|sid| session_harness.get(&sid).map(|h| (*h).to_owned()))
                .or_else(|| src_action.and_then(|a| a.harness.clone()));
            let act_machine_id = if !input.is_import && local_ids.contains(&r.id) {
                input.machine_id.clone()
            } else {
                IMPORTED_MIGRATION_16_MACHINE_ID.to_owned()
            };
            let act_id = alloc_id(&mut next_act_id, "action_log")?;
            plan.new_actions.push(V16NewAction {
                id: act_id,
                ts: r.created_at.clone(),
                action: Action::Register,
                object_id: Some(new_id),
                session_id: r.session_id,
                harness,
                trust: r.source,
                hostname,
                machine_id: act_machine_id,
                os_user,
                brot_version: input.brot_version.clone(),
                detail: json!({
                    "registration": RegistrationId(r.id),
                    "migrated_from_quarantined": ObjectId(obj.id),
                    "migration": 16,
                })
                .to_string(),
            });
        }
        // Preserve synthetic D-21 scope for any unnamed post-hold register action.
        for a in &unnamed_reg_actions {
            let trust = a.trust.parse::<Source>().unwrap_or(Source::Unattributed);
            let is_local_act = !input.is_import
                && newest_import_id
                    .is_none_or(|imp| a.id > imp && a.machine_id == input.machine_id);
            let act_id = alloc_id(&mut next_act_id, "action_log")?;
            plan.new_actions.push(V16NewAction {
                id: act_id,
                ts: a.ts.clone(),
                action: Action::Register,
                object_id: Some(new_id),
                session_id: a.session_id,
                harness: a.harness.clone(),
                trust,
                hostname: if a.hostname.is_empty() {
                    "migration".to_owned()
                } else {
                    a.hostname.clone()
                },
                machine_id: if is_local_act {
                    input.machine_id.clone()
                } else {
                    IMPORTED_MIGRATION_16_MACHINE_ID.to_owned()
                },
                os_user: if a.os_user.is_empty() {
                    "migration".to_owned()
                } else {
                    a.os_user.clone()
                },
                brot_version: input.brot_version.clone(),
                detail: json!({
                    "migrated_from_quarantined": ObjectId(obj.id),
                    "migration": 16,
                })
                .to_string(),
            });
        }

        // Move post-hold notes on `old_id` created at/after the first post-hold
        // registration action (ADR-0001 §2.4 Step 3a.2).
        if let Some(obj_notes) = notes_by_obj.get(&obj.id) {
            let first_post_hold_reg_id = post_hold_reg_actions
                .iter()
                .map(|a| a.id)
                .min()
                .unwrap_or(hold_clean.id);
            let total_note_actions = obj_actions.iter().filter(|a| a.action == "note").count();
            let post_hold_note_action_count = obj_actions
                .iter()
                .filter(|a| a.id >= first_post_hold_reg_id && a.action == "note")
                .count();
            let pre_reg_note_action_count = total_note_actions - post_hold_note_action_count;
            let tail_start = obj_notes.len().saturating_sub(post_hold_note_action_count);
            for (idx, n) in obj_notes.iter().enumerate() {
                // When the action log accounts for every note on this object, trust
                // action-log order exclusively so equal timestamps never move a
                // pre-registration note onto `new_id`. Fall back to timestamps only
                // for notes that lack action-log coverage.
                let move_note = if total_note_actions >= obj_notes.len() {
                    idx >= tail_start
                } else if idx >= tail_start {
                    true
                } else if idx < pre_reg_note_action_count {
                    false
                } else {
                    n.created_at.as_str() >= created_at.as_str()
                        && n.created_at.as_str() > hold_clean.ts.as_str()
                };
                if move_note {
                    plan.move_notes.push(V16MoveNote {
                        key: n.key,
                        new_object_id: new_id,
                    });
                }
            }
        }

        // Move post-hold blockers on `old_id` and repoint post-hold inbound blockers.
        for b in &input.blockers {
            let add_after_hold = blocker_add_action_id
                .get(&b.id)
                .is_some_and(|&aid| aid > hold_clean.id);
            if !add_after_hold {
                continue;
            }
            if b.object_id == obj.id {
                plan.move_blockers.push(V16MoveBlocker {
                    id: b.id,
                    new_object_id: new_id,
                });
                blocker_owner.insert(b.id, new_id);
            } else if b.condition.as_deref() == Some("object-cleaned")
                && b.reference
                    .as_deref()
                    .and_then(|r| r.parse::<ObjectId>().ok())
                    .is_some_and(|target| target.0 == obj.id)
            {
                plan.repoint_blockers.push(V16RepointBlocker {
                    id: b.id,
                    new_reference: ObjectId(new_id).to_string(),
                });
            }
        }

        // Repoint post-hold inbound `object_links` (`dst == old_id`, `added == true`).
        for l in &input.object_links {
            if l.dst == obj.id
                && l.src != new_id
                && link_add_actions
                    .get(&(l.src, obj.id))
                    .is_some_and(|&aid| aid > hold_clean.id)
                && !existing_links.contains(&(l.src, new_id, l.kind.clone()))
            {
                existing_links.remove(&(l.src, obj.id, l.kind.clone()));
                existing_links.insert((l.src, new_id, l.kind.clone()));
                plan.repoint_links.push(V16RepointLink {
                    src: l.src,
                    old_dst: obj.id,
                    new_dst: new_id,
                    kind: l.kind.clone(),
                });
            }
        }

        let new_obj = V16NewObject {
            id: new_id,
            type_key: obj.type_key.clone(),
            subtype: obj.subtype.clone(),
            locator_key: obj.locator_key.clone(),
            locator_json: obj.locator_json.clone(),
            status: Status::Active, // finalized in Step 4 after blocker count
            needs_validation: new_nv,
            validation_reason: new_vr,
            status_checked_at: updated_at.clone(),
            status_reason: "registered again while quarantined".to_owned(),
            created_at,
            updated_at,
            lifetime: new_lifetime,
            repo_common_dir: obj.repo_common_dir.clone(),
            planes: ObjectPlanes::ephemeral_unknown(),
        };
        let idx = plan.new_objects.len();
        plan.new_objects.push(new_obj);
        step3a_new_ids.push((idx, new_id));
        plan.report.split_quarantined += 1;
    }

    // =========================================================================
    // Step 3b — Universal legacy v15 held backup_refs separation by generation
    // =========================================================================
    for obj in &input.objects {
        let Some(held_brefs) = held_brefs_by_obj.get(&obj.id) else {
            continue;
        };
        let active_held_q_id = held_q_by_obj.get(&obj.id).map(|q| q.id);

        // Group unlinked held backup_refs by `(repo_common_dir, base_ref)`.
        let mut unlinked_groups: BTreeMap<(String, String), Vec<&V16BackupRefInput>> =
            BTreeMap::new();
        for &b in held_brefs {
            let is_archive_linked =
                active_held_q_id.is_some() && b.quarantine_item_id == active_held_q_id;
            if is_archive_linked {
                continue;
            }
            let base = backup_generation_base(&b.ref_name).to_owned();
            unlinked_groups
                .entry((b.repo_common_dir.clone(), base))
                .or_default()
                .push(b);
        }
        if unlinked_groups.is_empty() {
            continue;
        }

        // Order generations oldest -> newest by `(max_created_at, max_id)`.
        let mut gens: Vec<Vec<&V16BackupRefInput>> = unlinked_groups.into_values().collect();
        gens.sort_by(|a, b| {
            let ka = (
                a.iter().map(|r| r.created_at.as_str()).max().unwrap_or(""),
                a.iter().map(|r| r.id).max().unwrap_or(0),
            );
            let kb = (
                b.iter().map(|r| r.created_at.as_str()).max().unwrap_or(""),
                b.iter().map(|r| r.id).max().unwrap_or(0),
            );
            ka.cmp(&kb)
        });

        let keep_newest_on_src = working[&obj.id].planes.ledger_state == LedgerState::Disposed
            && active_held_q_id.is_none();
        let move_count = if keep_newest_on_src {
            // Clear any stale non-held `quarantine_item_id` on the kept generation.
            if let Some(kept) = gens.last() {
                for b in kept {
                    if b.quarantine_item_id.is_some() {
                        plan.update_backup_refs.push(V16UpdateBackupRef {
                            id: b.id,
                            new_object_id: obj.id,
                            clear_quarantine_item_id: true,
                        });
                    }
                }
            }
            gens.len().saturating_sub(1)
        } else {
            gens.len()
        };

        for gen_rows in gens.into_iter().take(move_count) {
            let hist_id = alloc_id(&mut next_obj_id, "objects")?;
            let min_ts = gen_rows
                .iter()
                .map(|r| r.created_at.as_str())
                .min()
                .unwrap_or(obj.created_at.as_str())
                .to_owned();
            let max_ts = gen_rows
                .iter()
                .map(|r| r.created_at.as_str())
                .max()
                .unwrap_or(obj.updated_at.as_str())
                .to_owned();
            let hist_planes = ObjectPlanes {
                intent: Intent::Ephemeral,
                observed_state: ObservedState::Unknown,
                observed_confidence: None,
                observed_fingerprint: None,
                observed_reason: None,
                observed_at: None,
                ledger_state: LedgerState::Disposed,
            };
            plan.new_objects.push(V16NewObject {
                id: hist_id,
                type_key: obj.type_key.clone(),
                subtype: obj.subtype.clone(),
                locator_key: obj.locator_key.clone(),
                locator_json: obj.locator_json.clone(),
                status: Status::Cleaned,
                needs_validation: false,
                validation_reason: None,
                status_checked_at: max_ts.clone(),
                status_reason: "detached backup ref".to_owned(),
                created_at: min_ts,
                updated_at: max_ts,
                lifetime: 1,
                repo_common_dir: obj.repo_common_dir.clone(),
                planes: hist_planes,
            });
            for b in gen_rows {
                plan.update_backup_refs.push(V16UpdateBackupRef {
                    id: b.id,
                    new_object_id: hist_id,
                    clear_quarantine_item_id: true,
                });
                let act_id = alloc_id(&mut next_act_id, "action_log")?;
                plan.new_actions.push(V16NewAction {
                    id: act_id,
                    ts: input.now.clone(),
                    action: Action::DoctorFix,
                    object_id: Some(obj.id),
                    session_id: None,
                    harness: None,
                    trust: Source::Unattributed,
                    hostname: "migration".to_owned(),
                    machine_id: if input.is_import {
                        IMPORTED_MIGRATION_16_MACHINE_ID.to_owned()
                    } else {
                        input.machine_id.clone()
                    },
                    os_user: "migration".to_owned(),
                    brot_version: input.brot_version.clone(),
                    detail: json!({
                        "backup_ref_detached": true,
                        "repo_common_dir": b.repo_common_dir,
                        "ref_name": b.ref_name,
                        "to": ObjectId(hist_id),
                    })
                    .to_string(),
                });
            }
            plan.report.detached_backup_generations += 1;
        }
    }

    // =========================================================================
    // Step 4 — Recompute derived status from actual open blockers
    // =========================================================================
    let mut final_open_blockers: HashMap<i64, usize> = HashMap::new();
    for b in &input.blockers {
        if b.state == "open" {
            let owner = blocker_owner.get(&b.id).copied().unwrap_or(b.object_id);
            *final_open_blockers.entry(owner).or_insert(0) += 1;
        }
    }

    for obj in &input.objects {
        let w = &working[&obj.id];
        let old_status = obj.status.parse::<Status>().unwrap_or(Status::Active);
        let open = final_open_blockers.get(&obj.id).copied().unwrap_or(0);
        let (derived_status, derived_reason) = derive_status(&StatusFacts {
            planes: &w.planes,
            current: old_status,
            current_reason: &obj.status_reason,
            requested_reason: None,
            open_blockers: open,
        });
        plan.object_updates.push(V16ObjectUpdate {
            id: obj.id,
            status: derived_status,
            status_reason: derived_reason,
            needs_validation: w.needs_validation,
            validation_reason: w.validation_reason,
            planes: w.planes.clone(),
        });
    }

    for (idx, new_id) in step3a_new_ids {
        let open = final_open_blockers.get(&new_id).copied().unwrap_or(0);
        let new_obj = &mut plan.new_objects[idx];
        let (derived_status, derived_reason) = derive_status(&StatusFacts {
            planes: &new_obj.planes,
            current: Status::Active,
            current_reason: &new_obj.status_reason,
            requested_reason: None,
            open_blockers: open,
        });
        new_obj.status = derived_status;
        new_obj.status_reason = derived_reason;
    }

    Ok(plan)
}

fn int_col(row: &Row, col: &str) -> Option<i64> {
    row.get(col).and_then(Value::as_i64)
}

fn str_col<'r>(row: &'r Row, col: &str) -> Option<&'r str> {
    row.get(col).and_then(Value::as_str)
}

fn rows_slice<'t>(tables: &'t Tables, name: &str) -> &'t [Row] {
    tables.get(name).map_or(&[][..], Vec::as_slice)
}

fn floor_from_tables(tables: &Tables, table: &str) -> i64 {
    let key = format!("{ID_FLOOR_PREFIX}{table}");
    rows_slice(tables, "meta")
        .iter()
        .find(|r| str_col(r, "key") == Some(key.as_str()))
        .and_then(|r| str_col(r, "value")?.parse::<i64>().ok())
        .unwrap_or(0)
}

/// Apply the shared Migration 16 backfill (Steps 1–4) in place on a `< 16`
/// exported [`Tables`] map during `db import` (ADR-0001 §2.4).
///
/// # Errors
/// `BROT101` if allocating new object/action IDs overflows `MAX_ID`.
#[expect(
    clippy::too_many_lines,
    reason = "extracts V16Input from Tables and applies V16MigrationPlan"
)]
pub fn backfill_v16_tables(
    tables: &mut Tables,
    brot_version: &str,
    now: &str,
) -> Result<BackfillV16Report, BrotError> {
    let bad = |table: &str, idx: usize, col: &str| {
        BrotError::new(
            ErrorCode::Usage,
            format!(
                "the import file's rows do not fit the schema: {table}[{idx}].{col} missing or wrong type"
            ),
        )
    };
    let req_i = |table: &str, idx: usize, r: &Row, col: &str| -> Result<i64, BrotError> {
        int_col(r, col).ok_or_else(|| bad(table, idx, col))
    };
    let req_s = |table: &str, idx: usize, r: &Row, col: &str| -> Result<String, BrotError> {
        str_col(r, col)
            .map(str::to_owned)
            .ok_or_else(|| bad(table, idx, col))
    };

    let mut objects: Vec<V16ObjectInput> = rows_slice(tables, "objects")
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            Ok(V16ObjectInput {
                id: req_i("objects", idx, r, "id")?,
                type_key: req_s("objects", idx, r, "type")?,
                subtype: str_col(r, "subtype").map(str::to_owned),
                locator_key: req_s("objects", idx, r, "locator_key")?,
                locator_json: req_s("objects", idx, r, "locator_json")?,
                status: req_s("objects", idx, r, "status")?,
                needs_validation: int_col(r, "needs_validation").unwrap_or(0) != 0,
                validation_reason: str_col(r, "validation_reason")
                    .and_then(|s| s.parse::<ValidationReason>().ok()),
                status_checked_at: req_s("objects", idx, r, "status_checked_at")?,
                status_reason: req_s("objects", idx, r, "status_reason")?,
                created_at: req_s("objects", idx, r, "created_at")?,
                updated_at: req_s("objects", idx, r, "updated_at")?,
                close_verified: str_col(r, "close_verified").map(str::to_owned),
                close_prior_status: str_col(r, "close_prior_status").map(str::to_owned),
                repo_common_dir: str_col(r, "repo_common_dir").map(str::to_owned),
            })
        })
        .collect::<Result<Vec<_>, BrotError>>()?;
    objects.sort_by_key(|o| o.id);

    let sessions: Vec<V16SessionInput> = rows_slice(tables, "sessions")
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            Ok(V16SessionInput {
                id: req_i("sessions", idx, r, "id")?,
                harness: req_s("sessions", idx, r, "harness")?,
            })
        })
        .collect::<Result<Vec<_>, BrotError>>()?;

    let mut registrations: Vec<V16RegistrationInput> = rows_slice(tables, "registrations")
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            let source_raw = req_s("registrations", idx, r, "source")?;
            let source = source_raw
                .parse::<Source>()
                .map_err(|_| bad("registrations", idx, "source"))?;
            Ok(V16RegistrationInput {
                id: req_i("registrations", idx, r, "id")?,
                object_id: req_i("registrations", idx, r, "object_id")?,
                session_id: int_col(r, "session_id"),
                source,
                created_at: req_s("registrations", idx, r, "created_at")?,
                last_seen_at: str_col(r, "last_seen_at").map(str::to_owned),
                lifetime: int_col(r, "lifetime").unwrap_or(0),
            })
        })
        .collect::<Result<Vec<_>, BrotError>>()?;
    registrations.sort_by_key(|r| r.id);

    let notes: Vec<V16NoteInput> = rows_slice(tables, "notes")
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            Ok(V16NoteInput {
                key: i64::try_from(idx).map_err(|_| bad("notes", idx, "index"))?,
                object_id: req_i("notes", idx, r, "object_id")?,
                created_at: req_s("notes", idx, r, "created_at")?,
            })
        })
        .collect::<Result<Vec<_>, BrotError>>()?;

    let mut blockers: Vec<V16BlockerInput> = rows_slice(tables, "blockers")
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            Ok(V16BlockerInput {
                id: req_i("blockers", idx, r, "id")?,
                object_id: req_i("blockers", idx, r, "object_id")?,
                condition: str_col(r, "condition").map(str::to_owned),
                reference: str_col(r, "reference").map(str::to_owned),
                state: str_col(r, "state").unwrap_or("open").to_owned(),
            })
        })
        .collect::<Result<Vec<_>, BrotError>>()?;
    blockers.sort_by_key(|b| b.id);

    let object_links: Vec<V16ObjectLinkInput> = rows_slice(tables, "object_links")
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            Ok(V16ObjectLinkInput {
                src: req_i("object_links", idx, r, "src")?,
                dst: req_i("object_links", idx, r, "dst")?,
                kind: req_s("object_links", idx, r, "kind")?,
                created_at: req_s("object_links", idx, r, "created_at")?,
            })
        })
        .collect::<Result<Vec<_>, BrotError>>()?;

    let claims: Vec<V16ClaimInput> = rows_slice(tables, "clean_claims")
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            Ok(V16ClaimInput {
                object_id: req_i("clean_claims", idx, r, "object_id")?,
                prior_status: req_s("clean_claims", idx, r, "prior_status")?,
                prior_reason: req_s("clean_claims", idx, r, "prior_reason")?,
            })
        })
        .collect::<Result<Vec<_>, BrotError>>()?;

    let quarantine_items: Vec<V16QuarantineInput> = rows_slice(tables, "quarantine_items")
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            Ok(V16QuarantineInput {
                id: req_i("quarantine_items", idx, r, "id")?,
                object_id: req_i("quarantine_items", idx, r, "object_id")?,
                state: req_s("quarantine_items", idx, r, "state")?,
                restore_started_at: str_col(r, "restore_started_at").map(str::to_owned),
            })
        })
        .collect::<Result<Vec<_>, BrotError>>()?;

    let mut backup_refs: Vec<V16BackupRefInput> = rows_slice(tables, "backup_refs")
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            Ok(V16BackupRefInput {
                id: req_i("backup_refs", idx, r, "id")?,
                object_id: req_i("backup_refs", idx, r, "object_id")?,
                quarantine_item_id: int_col(r, "quarantine_item_id"),
                repo_common_dir: req_s("backup_refs", idx, r, "repo_common_dir")?,
                ref_name: req_s("backup_refs", idx, r, "ref_name")?,
                created_at: req_s("backup_refs", idx, r, "created_at")?,
                state: str_col(r, "state").unwrap_or("held").to_owned(),
                restore_started_at: str_col(r, "restore_started_at").map(str::to_owned),
            })
        })
        .collect::<Result<Vec<_>, BrotError>>()?;
    backup_refs.sort_by_key(|b| b.id);

    let mut action_log: Vec<V16ActionInput> = rows_slice(tables, "action_log")
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            Ok(V16ActionInput {
                id: req_i("action_log", idx, r, "id")?,
                ts: req_s("action_log", idx, r, "ts")?,
                action: req_s("action_log", idx, r, "action")?,
                object_id: int_col(r, "object_id"),
                session_id: int_col(r, "session_id"),
                harness: str_col(r, "harness").map(str::to_owned),
                trust: req_s("action_log", idx, r, "trust")?,
                hostname: req_s("action_log", idx, r, "hostname")?,
                machine_id: req_s("action_log", idx, r, "machine_id")?,
                os_user: req_s("action_log", idx, r, "os_user")?,
                detail: str_col(r, "detail").unwrap_or("{}").to_owned(),
            })
        })
        .collect::<Result<Vec<_>, BrotError>>()?;
    action_log.sort_by_key(|a| a.id);

    let input = V16Input {
        machine_id: IMPORTED_MIGRATION_16_MACHINE_ID.to_owned(),
        is_import: true,
        brot_version: brot_version.to_owned(),
        now: now.to_owned(),
        id_floor_objects: floor_from_tables(tables, "objects"),
        id_floor_action_log: floor_from_tables(tables, "action_log"),
        objects,
        sessions,
        registrations,
        notes,
        blockers,
        object_links,
        claims,
        quarantine_items,
        backup_refs,
        action_log,
    };

    let plan = plan_v16_backfill(&input)?;

    // Apply object updates.
    let updates_by_id: HashMap<i64, &V16ObjectUpdate> =
        plan.object_updates.iter().map(|u| (u.id, u)).collect();
    let objects_table = tables.entry("objects".to_owned()).or_default();
    for row in objects_table.iter_mut() {
        let Some(id) = int_col(row, "id") else {
            continue;
        };
        let Some(u) = updates_by_id.get(&id) else {
            continue;
        };
        row.insert(
            "status".to_owned(),
            Value::String(u.status.as_str().to_owned()),
        );
        row.insert(
            "status_reason".to_owned(),
            Value::String(u.status_reason.clone()),
        );
        row.insert(
            "needs_validation".to_owned(),
            Value::from(i64::from(u.needs_validation)),
        );
        row.insert(
            "validation_reason".to_owned(),
            u.validation_reason
                .map_or(Value::Null, |v| Value::String(v.as_str().to_owned())),
        );
        write_planes_into_row(row, &u.planes);
    }

    // Append newly allocated objects (Steps 3a & 3b).
    for o in &plan.new_objects {
        let mut row = Row::new();
        row.insert("id".to_owned(), Value::from(o.id));
        row.insert("type".to_owned(), Value::String(o.type_key.clone()));
        row.insert(
            "subtype".to_owned(),
            o.subtype.clone().map_or(Value::Null, Value::String),
        );
        row.insert(
            "locator_key".to_owned(),
            Value::String(o.locator_key.clone()),
        );
        row.insert(
            "locator_json".to_owned(),
            Value::String(o.locator_json.clone()),
        );
        row.insert(
            "status".to_owned(),
            Value::String(o.status.as_str().to_owned()),
        );
        row.insert("orphaned".to_owned(), Value::from(0_i64));
        row.insert(
            "needs_validation".to_owned(),
            Value::from(i64::from(o.needs_validation)),
        );
        row.insert(
            "status_checked_at".to_owned(),
            Value::String(o.status_checked_at.clone()),
        );
        row.insert(
            "status_reason".to_owned(),
            Value::String(o.status_reason.clone()),
        );
        row.insert("created_at".to_owned(), Value::String(o.created_at.clone()));
        row.insert("updated_at".to_owned(), Value::String(o.updated_at.clone()));
        row.insert("delete_command".to_owned(), Value::Null);
        row.insert("check_command".to_owned(), Value::Null);
        row.insert("check_timeout_ms".to_owned(), Value::Null);
        row.insert("close_verified".to_owned(), Value::Null);
        row.insert("close_rule".to_owned(), Value::Null);
        row.insert("close_prior_status".to_owned(), Value::Null);
        row.insert("close_bypass".to_owned(), Value::from(0_i64));
        row.insert("revision".to_owned(), Value::from(0_i64));
        row.insert("lifetime".to_owned(), Value::from(o.lifetime));
        row.insert(
            "validation_reason".to_owned(),
            o.validation_reason
                .map_or(Value::Null, |v| Value::String(v.as_str().to_owned())),
        );
        row.insert("creation_sha".to_owned(), Value::Null);
        row.insert(
            "repo_common_dir".to_owned(),
            o.repo_common_dir.clone().map_or(Value::Null, Value::String),
        );
        row.insert("creation_proving".to_owned(), Value::from(0_i64));
        write_planes_into_row(&mut row, &o.planes);
        objects_table.push(row);
    }

    // Apply registration moves.
    if !plan.move_registrations.is_empty()
        && let Some(regs) = tables.get_mut("registrations")
    {
        let moves: HashMap<i64, (i64, i64)> = plan
            .move_registrations
            .iter()
            .map(|m| (m.id, (m.new_object_id, m.new_lifetime)))
            .collect();
        for row in regs.iter_mut() {
            if let Some(id) = int_col(row, "id")
                && let Some(&(new_oid, new_life)) = moves.get(&id)
            {
                row.insert("object_id".to_owned(), Value::from(new_oid));
                row.insert("lifetime".to_owned(), Value::from(new_life));
            }
        }
    }

    // Apply note moves.
    if !plan.move_notes.is_empty()
        && let Some(notes_table) = tables.get_mut("notes")
    {
        for m in &plan.move_notes {
            if let Ok(idx) = usize::try_from(m.key)
                && let Some(row) = notes_table.get_mut(idx)
            {
                row.insert("object_id".to_owned(), Value::from(m.new_object_id));
            }
        }
    }

    // Apply blocker owner moves and inbound reference repoints.
    if (!plan.move_blockers.is_empty() || !plan.repoint_blockers.is_empty())
        && let Some(blockers_table) = tables.get_mut("blockers")
    {
        let moves: HashMap<i64, i64> = plan
            .move_blockers
            .iter()
            .map(|m| (m.id, m.new_object_id))
            .collect();
        let repoints: HashMap<i64, &str> = plan
            .repoint_blockers
            .iter()
            .map(|r| (r.id, r.new_reference.as_str()))
            .collect();
        for row in blockers_table.iter_mut() {
            if let Some(id) = int_col(row, "id") {
                if let Some(&new_oid) = moves.get(&id) {
                    row.insert("object_id".to_owned(), Value::from(new_oid));
                }
                if let Some(&new_ref) = repoints.get(&id) {
                    row.insert("reference".to_owned(), Value::String(new_ref.to_owned()));
                }
            }
        }
    }

    // Apply inbound object_link repoints.
    if !plan.repoint_links.is_empty()
        && let Some(links_table) = tables.get_mut("object_links")
    {
        let repoints: HashMap<(i64, i64, &str), i64> = plan
            .repoint_links
            .iter()
            .map(|r| ((r.src, r.old_dst, r.kind.as_str()), r.new_dst))
            .collect();
        for row in links_table.iter_mut() {
            if let (Some(src), Some(dst), Some(kind)) = (
                int_col(row, "src"),
                int_col(row, "dst"),
                str_col(row, "kind"),
            ) && let Some(&new_dst) = repoints.get(&(src, dst, kind))
            {
                row.insert("dst".to_owned(), Value::from(new_dst));
            }
        }
    }

    // Apply backup_refs moves / quarantine_item_id clears.
    if !plan.update_backup_refs.is_empty()
        && let Some(brefs_table) = tables.get_mut("backup_refs")
    {
        let updates: HashMap<i64, &V16UpdateBackupRef> =
            plan.update_backup_refs.iter().map(|u| (u.id, u)).collect();
        for row in brefs_table.iter_mut() {
            if let Some(id) = int_col(row, "id")
                && let Some(u) = updates.get(&id)
            {
                row.insert("object_id".to_owned(), Value::from(u.new_object_id));
                if u.clear_quarantine_item_id {
                    row.insert("quarantine_item_id".to_owned(), Value::Null);
                }
            }
        }
    }

    // Append synthetic action_log rows.
    if !plan.new_actions.is_empty() {
        let act_table = tables.entry("action_log".to_owned()).or_default();
        for a in &plan.new_actions {
            let mut row = Row::new();
            row.insert("id".to_owned(), Value::from(a.id));
            row.insert("ts".to_owned(), Value::String(a.ts.clone()));
            row.insert(
                "action".to_owned(),
                Value::String(a.action.as_str().to_owned()),
            );
            row.insert(
                "object_id".to_owned(),
                a.object_id.map_or(Value::Null, Value::from),
            );
            row.insert(
                "session_id".to_owned(),
                a.session_id.map_or(Value::Null, Value::from),
            );
            row.insert(
                "harness".to_owned(),
                a.harness.clone().map_or(Value::Null, Value::String),
            );
            row.insert(
                "trust".to_owned(),
                Value::String(a.trust.as_str().to_owned()),
            );
            row.insert("hostname".to_owned(), Value::String(a.hostname.clone()));
            row.insert("machine_id".to_owned(), Value::String(a.machine_id.clone()));
            row.insert("os_user".to_owned(), Value::String(a.os_user.clone()));
            row.insert(
                "brot_version".to_owned(),
                Value::String(a.brot_version.clone()),
            );
            row.insert("detail".to_owned(), Value::String(a.detail.clone()));
            act_table.push(row);
        }
    }

    Ok(plan.report)
}

fn write_planes_into_row(row: &mut Row, planes: &ObjectPlanes) {
    row.insert(
        "intent".to_owned(),
        Value::String(planes.intent.as_str().to_owned()),
    );
    row.insert(
        "observed_state".to_owned(),
        Value::String(planes.observed_state.as_str().to_owned()),
    );
    row.insert(
        "observed_confidence".to_owned(),
        planes
            .observed_confidence
            .map_or(Value::Null, |c| Value::String(c.as_str().to_owned())),
    );
    row.insert(
        "observed_fingerprint".to_owned(),
        planes
            .observed_fingerprint
            .clone()
            .map_or(Value::Null, Value::String),
    );
    row.insert(
        "observed_reason".to_owned(),
        planes
            .observed_reason
            .clone()
            .map_or(Value::Null, Value::String),
    );
    row.insert(
        "observed_at".to_owned(),
        planes
            .observed_at
            .clone()
            .map_or(Value::Null, Value::String),
    );
    row.insert(
        "ledger_state".to_owned(),
        Value::String(planes.ledger_state.as_str().to_owned()),
    );
}

/// Strict `schema_version >= 16` semantic integrity verification executed on
/// `db import` for BOTH `SqliteStore` and `InMemoryStore` (ADR-0001 §2.4 item 5).
///
/// Verifies:
/// 1. All 7 plane columns + M6 CHECK invariant on every `objects` row.
/// 2. Exact `derive_status_only(&planes, open_blockers) == row.status` agreement.
/// 3. At most one derived live locator owner per `(type, locator_key)` independent
///    of JSON row order.
/// 4. Cross-table FK and ledger integrity across `objects`, `blockers`,
///    `clean_claims`, `quarantine_items`, and `backup_refs`.
///
/// # Errors
/// `BROT201` naming the first violated semantic invariant.
#[expect(
    clippy::too_many_lines,
    reason = "validates cross-table v16 invariants across all 5 tables"
)]
pub fn validate_v16_semantic_integrity(tables: &Tables) -> Result<(), BrotError> {
    let bad = |what: String| {
        BrotError::new(
            ErrorCode::Usage,
            format!("the import file's rows do not fit the schema: {what}"),
        )
    };

    let session_ids: HashSet<i64> = rows_slice(tables, "sessions")
        .iter()
        .filter_map(|r| int_col(r, "id"))
        .collect();

    // Parse objects and build open-blocker counts.
    struct ObjInfo {
        type_key: String,
        locator_key: String,
        status: Status,
        planes: ObjectPlanes,
    }
    let mut objects: HashMap<i64, ObjInfo> = HashMap::new();
    for row in rows_slice(tables, "objects") {
        let id = int_col(row, "id").ok_or_else(|| bad("objects.id missing".to_owned()))?;
        let type_key = str_col(row, "type")
            .ok_or_else(|| bad(format!("objects {id}: missing type")))?
            .to_owned();
        let locator_key = str_col(row, "locator_key")
            .ok_or_else(|| bad(format!("objects {id}: missing locator_key")))?
            .to_owned();
        let status: Status = str_col(row, "status")
            .ok_or_else(|| bad(format!("objects {id}: missing status")))?
            .parse()
            .map_err(|e: String| bad(format!("objects {id}: {e}")))?;
        if status == Status::Ready {
            return Err(bad(format!(
                "objects {id}: persisted status 'ready' is retired in schema v16"
            )));
        }
        // Require all 7 plane columns on v16 imports (explicit keys or valid values).
        for col in ["intent", "observed_state", "ledger_state"] {
            if !row.contains_key(col) {
                return Err(bad(format!(
                    "objects {id}: schema v16 requires plane column '{col}'"
                )));
            }
        }
        let planes =
            ObjectPlanes {
                intent: str_col(row, "intent")
                    .ok_or_else(|| bad(format!("objects {id}: missing intent")))?
                    .parse()
                    .map_err(|e: String| bad(format!("objects {id}.intent: {e}")))?,
                observed_state: str_col(row, "observed_state")
                    .ok_or_else(|| bad(format!("objects {id}: missing observed_state")))?
                    .parse()
                    .map_err(|e: String| bad(format!("objects {id}.observed_state: {e}")))?,
                observed_confidence: match row.get("observed_confidence") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(s.parse().map_err(|e: String| {
                        bad(format!("objects {id}.observed_confidence: {e}"))
                    })?),
                    Some(_) => {
                        return Err(bad(format!(
                            "objects {id}.observed_confidence: expected text or null"
                        )));
                    }
                },
                observed_fingerprint: str_col(row, "observed_fingerprint").map(str::to_owned),
                observed_reason: str_col(row, "observed_reason").map(str::to_owned),
                observed_at: str_col(row, "observed_at").map(str::to_owned),
                ledger_state: str_col(row, "ledger_state")
                    .ok_or_else(|| bad(format!("objects {id}: missing ledger_state")))?
                    .parse()
                    .map_err(|e: String| bad(format!("objects {id}.ledger_state: {e}")))?,
            };
        planes
            .validate()
            .map_err(|e| bad(format!("objects {id}: {e}")))?;
        objects.insert(
            id,
            ObjInfo {
                type_key,
                locator_key,
                status,
                planes,
            },
        );
    }

    let mut open_blockers: HashMap<i64, usize> = HashMap::new();
    for row in rows_slice(tables, "blockers") {
        let oid = int_col(row, "object_id")
            .ok_or_else(|| bad("blockers.object_id missing".to_owned()))?;
        if !objects.contains_key(&oid) {
            return Err(bad(format!("blockers: unknown object_id {oid}")));
        }
        if str_col(row, "state").unwrap_or("open") == "open" {
            *open_blockers.entry(oid).or_insert(0) += 1;
        }
    }

    // Derive status agreement & live locator uniqueness independent of row order.
    let mut live_locators: HashSet<(&str, &str)> = HashSet::new();
    let mut sorted_ids: Vec<i64> = objects.keys().copied().collect();
    sorted_ids.sort_unstable();
    for id in sorted_ids {
        let info = &objects[&id];
        let open = open_blockers.get(&id).copied().unwrap_or(0);
        let derived = derive_status_only(&info.planes, open);
        if info.status != derived {
            return Err(bad(format!(
                "objects {id}: stored status '{}' disagrees with derived status '{}' \
                 (intent={}, observed_state={}, ledger_state={}, open_blockers={open})",
                info.status,
                derived,
                info.planes.intent,
                info.planes.observed_state,
                info.planes.ledger_state
            )));
        }
        if derived.is_live_locator()
            && !live_locators.insert((info.type_key.as_str(), info.locator_key.as_str()))
        {
            return Err(bad(format!(
                "duplicate live objects (type, locator_key): ({}, {})",
                info.type_key, info.locator_key
            )));
        }
    }

    // Cross-table integrity: clean_claims.
    let mut claimed_objs: HashSet<i64> = HashSet::new();
    let mut claim_leaders: Vec<(i64, i64)> = Vec::new();
    for row in rows_slice(tables, "clean_claims") {
        let oid = int_col(row, "object_id")
            .ok_or_else(|| bad("clean_claims.object_id missing".to_owned()))?;
        let lid = int_col(row, "leader_id")
            .ok_or_else(|| bad("clean_claims.leader_id missing".to_owned()))?;
        let Some(info) = objects.get(&oid) else {
            return Err(bad(format!("clean_claims: unknown object_id {oid}")));
        };
        if !objects.contains_key(&lid) {
            return Err(bad(format!("clean_claims: unknown leader_id {lid}")));
        }
        if let Some(sid) = int_col(row, "session_id")
            && !session_ids.contains(&sid)
        {
            return Err(bad(format!("clean_claims: unknown session_id {sid}")));
        }
        if info.planes.ledger_state != LedgerState::Claiming {
            return Err(bad(format!(
                "clean_claims: object {oid} has a claim row but ledger_state is '{}' (expected 'claiming')",
                info.planes.ledger_state
            )));
        }
        claimed_objs.insert(oid);
        claim_leaders.push((oid, lid));
    }
    for (oid, lid) in claim_leaders {
        if !claimed_objs.contains(&lid) {
            return Err(bad(format!(
                "clean_claims: object {oid} references leader {lid} without a claim row"
            )));
        }
    }

    // Cross-table integrity: quarantine_items.
    let mut q_by_id: HashMap<i64, (i64, String)> = HashMap::new();
    let mut live_q_objs: HashSet<i64> = HashSet::new();
    let mut pending_q_objs: HashSet<i64> = HashSet::new();
    let mut held_q_objs: HashSet<i64> = HashSet::new();
    let mut restoring_evidence_objs: HashSet<i64> = HashSet::new();
    for row in rows_slice(tables, "quarantine_items") {
        let qid =
            int_col(row, "id").ok_or_else(|| bad("quarantine_items.id missing".to_owned()))?;
        let oid = int_col(row, "object_id")
            .ok_or_else(|| bad("quarantine_items.object_id missing".to_owned()))?;
        let Some(info) = objects.get(&oid) else {
            return Err(bad(format!(
                "quarantine_items {qid}: unknown object_id {oid}"
            )));
        };
        let state = str_col(row, "state")
            .ok_or_else(|| bad(format!("quarantine_items {qid}: missing state")))?;
        if matches!(state, "pending" | "held") && !live_q_objs.insert(oid) {
            return Err(bad(format!(
                "quarantine_items: object {oid} has multiple live (pending/held) rows"
            )));
        }
        match state {
            "pending" => {
                pending_q_objs.insert(oid);
                if info.planes.ledger_state != LedgerState::Claiming {
                    return Err(bad(format!(
                        "quarantine_items {qid}: pending row on object {oid} requires ledger_state = 'claiming' (got '{}')",
                        info.planes.ledger_state
                    )));
                }
            }
            "held" => {
                if str_col(row, "verified_at").is_none() {
                    return Err(bad(format!(
                        "quarantine_items {qid}: held row requires non-null verified_at"
                    )));
                }
                held_q_objs.insert(oid);
                if str_col(row, "restore_started_at").is_some() {
                    // Transitional L1A allowance: permit `Quarantined` while
                    // non-worktree restore stamps `restore_started_at` prior to
                    // `L1B-LIFECYCLE` shipping Phase R1 atomic `restoring`
                    // reservation (tracked via carry-forward to `L1B-LIFECYCLE`).
                    if !matches!(
                        info.planes.ledger_state,
                        LedgerState::Restoring | LedgerState::Quarantined
                    ) {
                        return Err(bad(format!(
                            "quarantine_items {qid}: held row with restore_started_at requires ledger_state 'restoring' or 'quarantined' (got '{}')",
                            info.planes.ledger_state
                        )));
                    }
                    restoring_evidence_objs.insert(oid);
                } else if info.planes.ledger_state != LedgerState::Quarantined {
                    return Err(bad(format!(
                        "quarantine_items {qid}: held row without restore_started_at requires ledger_state = 'quarantined' (got '{}')",
                        info.planes.ledger_state
                    )));
                }
            }
            _ => {}
        }
        q_by_id.insert(qid, (oid, state.to_owned()));
    }

    // Cross-table integrity: backup_refs.
    for row in rows_slice(tables, "backup_refs") {
        let bid = int_col(row, "id").ok_or_else(|| bad("backup_refs.id missing".to_owned()))?;
        let oid = int_col(row, "object_id")
            .ok_or_else(|| bad("backup_refs.object_id missing".to_owned()))?;
        let Some(info) = objects.get(&oid) else {
            return Err(bad(format!("backup_refs {bid}: unknown object_id {oid}")));
        };
        let qid = int_col(row, "quarantine_item_id");
        if let Some(q) = qid
            && !q_by_id.contains_key(&q)
        {
            return Err(bad(format!(
                "backup_refs {bid}: unknown quarantine_item_id {q}"
            )));
        }
        let state = str_col(row, "state").unwrap_or("held");
        let restoring_at = str_col(row, "restore_started_at");
        if state == "held" {
            if restoring_at.is_some() {
                if info.planes.ledger_state != LedgerState::Restoring {
                    return Err(bad(format!(
                        "backup_refs {bid}: held row with restore_started_at requires ledger_state = 'restoring' (got '{}')",
                        info.planes.ledger_state
                    )));
                }
                restoring_evidence_objs.insert(oid);
            }
            if let Some(q) = qid {
                let (q_oid, q_state) = &q_by_id[&q];
                if *q_oid != oid || q_state != "held" {
                    return Err(bad(format!(
                        "backup_refs {bid}: held row links to quarantine_item {q} on object {q_oid} in state '{q_state}' (must be held on object {oid})"
                    )));
                }
            } else if !matches!(
                info.planes.ledger_state,
                LedgerState::Disposed
                    | LedgerState::Restoring
                    | LedgerState::None
                    | LedgerState::Claiming
            ) {
                // Transitional L1A allowance: permit `None`/`Claiming` when a
                // cleaned branch holding a backup ref is revived prior to
                // `L1B-LIFECYCLE` shipping ADR-0001 §2.3.2 Case B fresh-ID
                // allocation (tracked via carry-forward to `L1B-LIFECYCLE`).
                return Err(bad(format!(
                    "backup_refs {bid}: unlinked held backup_ref on object {oid} has invalid ledger_state '{}' (expected disposed, restoring, none, or claiming)",
                    info.planes.ledger_state
                )));
            }
        }
    }

    // Enforce bidirectional ledger-state invariants for `claiming`,
    // `quarantined`, and `restoring` (ADR-0001 §2.4 item 5).
    for (id, info) in &objects {
        match info.planes.ledger_state {
            LedgerState::Claiming => {
                // Pre-v4 orphaned `cleaning` rows have no `clean_claims` row and
                // no `pending` `quarantine_items` row (ADR-0001 §2.1); a `pending`
                // quarantine row always requires a matching `clean_claims` row.
                if pending_q_objs.contains(id) && !claimed_objs.contains(id) {
                    return Err(bad(format!(
                        "objects {id}: ledger_state 'claiming' with a pending quarantine_items row requires a matching clean_claims row"
                    )));
                }
            }
            LedgerState::Quarantined => {
                if claimed_objs.contains(id) {
                    return Err(bad(format!(
                        "objects {id}: ledger_state 'quarantined' cannot coexist with a clean_claims row"
                    )));
                }
                if !held_q_objs.contains(id) {
                    return Err(bad(format!(
                        "objects {id}: ledger_state 'quarantined' requires a held quarantine_items row"
                    )));
                }
            }
            LedgerState::Restoring => {
                if claimed_objs.contains(id) {
                    return Err(bad(format!(
                        "objects {id}: ledger_state 'restoring' cannot coexist with a clean_claims row"
                    )));
                }
                if !restoring_evidence_objs.contains(id) {
                    return Err(bad(format!(
                        "objects {id}: ledger_state 'restoring' requires a held quarantine_items or backup_refs row with restore_started_at"
                    )));
                }
            }
            LedgerState::None | LedgerState::Disposed | LedgerState::Abandoned => {}
        }
    }

    Ok(())
}

/// Scan imported PR rows (live and historical) and count canonical PR groups
/// that still carry any non-canonical PR `locator_key`, so `meta['rekey.v14']`
/// is reconstructed on EVERY `db import` (`v1`–`v15` AND `>= 16`; ADR-0001 §2.4).
pub fn reconstruct_rekey_v14_collisions(tables: &Tables, existing: &mut RekeyV14Report) {
    let mut non_canonical_groups: HashSet<String> = HashSet::new();
    for row in rows_slice(tables, "objects") {
        if str_col(row, "type") != Some("pr") {
            continue;
        }
        let (Some(key), Some(json)) = (str_col(row, "locator_key"), str_col(row, "locator_json"))
        else {
            continue;
        };
        if let Some(canon_url) = pr_url_from_row_v14(key, json) {
            let (canon_key, _) = pr_locator_pair_v14(&canon_url);
            if canon_key != key {
                non_canonical_groups.insert(canon_key);
            }
        }
    }
    existing.skipped_collisions = existing.skipped_collisions.max(non_canonical_groups.len());
}
