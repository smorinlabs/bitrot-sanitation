//! Two-direction reconciliation engine, one-shot unverified-close verifier, and
//! configurable open-item SLA reporting.
//!
//! Three cleanly separated passes gather all filesystem, git, and forge facts
//! outside any SQLite transaction and write atomically:
//!
//! 1. **Pass 1 — One-shot close verifier:** Checks rows where
//!    `status = 'cleaned' AND close_verified = 'unverified'`. Confirmed closes
//!    are stamped `verified` forever (`Action::ReconcileVerify`); false closes
//!    (still open/present) are reopened to `close_prior_status`
//!    (`Action::ReconcileReopen`, `false_close = true`).
//! 2. **Pass 2 — Stale-open reconciler:** Checks outstanding objects
//!    (`active`, `ready`, `blocked`, `keep`) on split local vs network
//!    cadences (bounded by `max_network_checks` and the `ForgePort` deadline).
//!    Vanished local/remote items transition to `gone`, merged/closed PRs
//!    transition to `cleaned` (`Action::Reconcile`), and live items stamp
//!    `status_checked_at`.
//! 3. **Pass 3 — SLA & drift summary:** Evaluates effective per-type SLAs
//!    (`reconcile.sla` / `[reconcile.sla-by-type]`) and summarizes `past_sla`,
//!    `unverified_closes`, `false_close_reopens`, and `bypasses`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::Serialize;
use serde_json::{Value, json};

use super::{Scope, Services};
use crate::clean::git::remote;
use crate::config::ReconcileConfig;
use crate::context::Caller;
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    Action, BlockerState, CloseMetadata, CloseVerification, Intent, LedgerState, ObjectId,
    ObjectPlanes, ObjectRow, ObservedConfidence, ObservedState, Source, Status, StatusUpdate,
    format_ts,
};
use crate::ports::{ForgePort, GitRunPort, LockMode, LockName, LockPort, PrState};
use crate::status::{StatusFacts, derive_status};
use crate::store::{self, StoreRead};
use crate::types::{Existence, Locator, display_locator};

/// `meta` key recording the last completed local reconcile scan.
pub const META_LAST_LOCAL_AT: &str = "last_reconcile_local_at";
/// `meta` key recording the last completed network reconcile scan.
pub const META_LAST_NETWORK_AT: &str = "last_reconcile_network_at";
/// `meta` key recording per-object failed network probe timestamps for fair backoff.
pub const META_PROBE_BACKOFF: &str = "reconcile_probe_backoff";
/// Cooldown applied in background mode after an inconclusive (`Unknown`) network probe.
const PROBE_BACKOFF_SECS: i64 = 15 * 60;
/// Retention TTL for pruning stale probe-backoff entries.
const PROBE_BACKOFF_TTL_SECS: i64 = 7 * 86_400;

/// Fast read-only reconcile & SLA summary (zero filesystem, git, or network I/O).
///
/// Used by the opportunistic background runner pre-check, `notify` mode, and
/// `brot doctor`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReconcileSummary {
    /// Total `cleaned` rows with `close_verified = 'unverified'`.
    pub unverified_closes: usize,
    /// `unverified` closes inside `verify-after..verify-window`, due for automatic verification.
    pub due_unverified_closes: usize,
    /// Total outstanding objects (`active`, `ready`, `blocked`, `keep`).
    pub open_objects: usize,
    /// Outstanding objects older than their effective SLA threshold.
    pub past_sla: usize,
    /// Total objects with `close_bypass = true` recorded.
    pub bypasses: usize,
    /// Timestamp of last completed local open-item scan (`meta.last_reconcile_local_at`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_local_reconcile_at: Option<String>,
    /// Timestamp of last completed network open-item scan (`meta.last_reconcile_network_at`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_network_reconcile_at: Option<String>,
    /// Whether a background local open-item scan is due per `reconcile.local-interval`.
    #[serde(skip)]
    pub local_due: bool,
    /// Whether a background network open-item scan is due per `reconcile.network` & `network-interval`.
    #[serde(skip)]
    pub network_due: bool,
}

impl ReconcileSummary {
    /// Whether the detached background reconcile child has work to perform.
    #[must_use]
    pub const fn has_background_work(&self) -> bool {
        self.due_unverified_closes > 0 || self.local_due || self.network_due
    }

    /// Whether `notify` mode should emit a concise `stderr` reminder.
    #[must_use]
    pub const fn has_notify_work(&self) -> bool {
        self.due_unverified_closes > 0 || self.past_sla > 0
    }
}

/// Decision made by [`evaluate_auto_reconcile`] after an eligible CLI command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoReconcileAction {
    /// No reconcile work due, or suppressed by mode/command/flags.
    None,
    /// Spawn the detached background `brot reconcile --background` child.
    SpawnBackground,
    /// Write one concise notice line to `stderr`.
    Notify(String),
}

/// Gate flags controlling whether opportunistic background reconcile or `notify`
/// may act after a CLI command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoReconcileEvalOptions {
    /// Whether this command is allowed to spawn a detached background reconcile.
    pub allow_background: bool,
    /// Whether this command is allowed to emit a `notify` stderr line.
    pub allow_notify: bool,
    /// `--quiet` suppresses `notify` notices.
    pub quiet: bool,
    /// Whether `stderr` is attached to a terminal.
    pub stderr_tty: bool,
}

/// Format one concise `stderr` notice line for `reconcile.mode = "notify"`.
#[must_use]
pub fn format_reconcile_notify_line(summary: &ReconcileSummary) -> Option<String> {
    if !summary.has_notify_work() {
        return None;
    }
    let mut parts = Vec::new();
    if summary.due_unverified_closes > 0 {
        let n = summary.due_unverified_closes;
        let noun = if n == 1 { "close" } else { "closes" };
        parts.push(format!("{n} unverified hook {noun}"));
    }
    if summary.past_sla > 0 {
        let n = summary.past_sla;
        let noun = if n == 1 { "object" } else { "objects" };
        parts.push(format!("{n} open {noun} past SLA"));
    }
    Some(format!(
        "note: reconcile has {}; run 'brot reconcile --all' (or 'brot reconcile --all --dry-run')",
        parts.join(" and ")
    ))
}

/// Evaluate whether an eligible CLI command should spawn background reconcile
/// or emit a concise `stderr` notice, using one fast read-only SQLite scan
/// with zero filesystem, git, or network I/O. Fails open to
/// [`AutoReconcileAction::None`] on any read error.
#[must_use]
pub fn evaluate_auto_reconcile(
    store: &dyn crate::store::Store,
    clock: &dyn crate::ports::Clock,
    config: &crate::config::Config,
    opts: AutoReconcileEvalOptions,
) -> AutoReconcileAction {
    use crate::config::ReconcileMode;

    match config.reconcile.mode {
        ReconcileMode::Off => return AutoReconcileAction::None,
        ReconcileMode::OnWrite if !opts.allow_background => return AutoReconcileAction::None,
        ReconcileMode::Notify
            if !opts.allow_notify
                || opts.quiet
                || (!opts.stderr_tty && !config.reconcile.notify_when_non_tty) =>
        {
            return AutoReconcileAction::None;
        }
        ReconcileMode::OnWrite | ReconcileMode::Notify => {}
    }

    let now = clock.now();
    let Ok(summary) = store::read(store, |r| summary_in_tx(r, &config.reconcile, now)) else {
        return AutoReconcileAction::None;
    };

    match config.reconcile.mode {
        ReconcileMode::Off => AutoReconcileAction::None,
        ReconcileMode::OnWrite => {
            if summary.has_background_work() {
                AutoReconcileAction::SpawnBackground
            } else {
                AutoReconcileAction::None
            }
        }
        ReconcileMode::Notify => format_reconcile_notify_line(&summary)
            .map_or(AutoReconcileAction::None, AutoReconcileAction::Notify),
    }
}

/// Parameters for [`Services::reconcile`].
pub struct ReconcileRequest<'a> {
    /// `--all` or calling session's scope.
    pub scope: Scope,
    /// Compute the report without writing any status, close metadata, or action rows.
    pub dry_run: bool,
    /// `Some(true)` forces network (`--network`), `Some(false)` forces local-only
    /// (`--local-only`), `None` follows `config.network`.
    pub network_override: Option<bool>,
    /// Run Pass 1 only (one-shot unverified close verification).
    pub verify_only: bool,
    /// Run Pass 2 only (stale-open reconciliation).
    pub open_only: bool,
    /// Restrict Pass 2 & Pass 3 to objects at least this old (`--older-than`).
    pub older_than: Option<jiff::SignedDuration>,
    /// Include only past-SLA objects in the SLA report (`--past-sla`).
    pub past_sla_only: bool,
    /// True when invoked by the detached background child (`--background`):
    /// applies `verify-after..verify-window` and `local-interval`/`network-interval`
    /// cadences and updates `meta` throttle stamps.
    pub background: bool,
    /// Effective `[reconcile]` configuration.
    pub config: &'a ReconcileConfig,
    /// Network forge port for PR state queries (may carry a watchdog deadline).
    pub forge: &'a dyn ForgePort,
    /// Optional argument-level git runner for `remote-branch` `git ls-remote` probes.
    pub git_run: Option<&'a dyn GitRunPort>,
    /// Optional advisory object lock port so local vanished-item updates recheck
    /// existence under `LockName::Object(id)` (mirroring `doctor --fix`).
    pub locks: Option<&'a dyn LockPort>,
}

/// One unverified auto-close confirmed closed/absent by Pass 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifiedClose {
    /// `obj_<n>`.
    pub id: ObjectId,
    /// Type key.
    #[serde(rename = "type")]
    pub type_key: String,
    /// Locator without type prefix.
    pub locator: String,
    /// Rule code that originally closed it (`X201`, `X202`, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// Confirmation reason.
    pub reason: String,
}

/// One false auto-close reopened by Pass 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReopenedClose {
    /// `obj_<n>`.
    pub id: ObjectId,
    /// Type key.
    #[serde(rename = "type")]
    pub type_key: String,
    /// Locator without type prefix.
    pub locator: String,
    /// Rule code that produced the false close.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// Status restored to the object (`active`, `blocked`, `ready`, or `keep`).
    pub restored_status: Status,
    /// Reason the target is still open/alive.
    pub reason: String,
}

/// One false-close reopen skipped at commit time because another live object
/// owns the locator (`BROT507`) or the object lock was held elsewhere.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedReopen {
    /// `obj_<n>`.
    pub id: ObjectId,
    /// Type key.
    #[serde(rename = "type")]
    pub type_key: String,
    /// Locator without type prefix.
    pub locator: String,
    /// Why reopening this row was skipped without aborting the batch.
    pub reason: String,
}

/// One stale-open object reconciled to reality by Pass 2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReconciledOpen {
    /// `obj_<n>`.
    pub id: ObjectId,
    /// Type key.
    #[serde(rename = "type")]
    pub type_key: String,
    /// Locator without type prefix.
    pub locator: String,
    /// Status before reconciliation.
    pub prior_status: Status,
    /// New status (`gone` or `cleaned`).
    pub new_status: Status,
    /// Whether this bypassed `keep` or open blockers.
    pub bypass: bool,
    /// Whether hooks cover this type (eval signal for missed-hook detection).
    pub missed_hook_candidate: bool,
    /// Evidence reason.
    pub reason: String,
}

/// One outstanding object evaluated against its effective SLA in Pass 3.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlaItem {
    /// `obj_<n>`.
    pub id: ObjectId,
    /// Type key.
    #[serde(rename = "type")]
    pub type_key: String,
    /// Locator without type prefix.
    pub locator: String,
    /// Current status.
    pub status: Status,
    /// Whether the object is orphaned.
    pub orphaned: bool,
    /// Creation timestamp.
    pub created_at: String,
    /// Last status check timestamp.
    pub status_checked_at: String,
    /// Age in seconds since `created_at`.
    pub age_seconds: i64,
    /// Effective SLA label (`"14d"`, `"7d"`, ...), or `None` if SLA disabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sla: Option<String>,
    /// True when `age_seconds` meets or exceeds the effective SLA.
    pub past_sla: bool,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if signature"
)]
fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// Complete report returned by [`Services::reconcile`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReconcileReport {
    /// Whether `--dry-run` was set (no DB mutations written).
    pub dry_run: bool,
    /// Whether network checks were enabled for this run.
    pub network_enabled: bool,
    /// Number of network checks actually executed (`<= max_network_checks`).
    pub network_checks_used: u32,
    /// Whether the per-run `max_network_checks` cap was hit.
    pub network_cap_reached: bool,
    /// Whether the forge watchdog deadline expired mid-run.
    pub deadline_expired: bool,
    /// Pass 1: total unverified closes inspected.
    pub verify_checked: usize,
    /// Pass 1: unverified closes confirmed closed/absent (`verified` forever).
    pub verified_closes: Vec<VerifiedClose>,
    /// Pass 1: false closes reopened to their prior status.
    pub reopened_closes: Vec<ReopenedClose>,
    /// Pass 1: false closes skipped because another live object owns the
    /// locator (`BROT507`) or the object lock was busy. Absent from JSON when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reopen_skipped: Vec<SkippedReopen>,
    /// Pass 1: unverified closes skipped (network disabled, cap, unreachable, unverifiable).
    pub verify_skipped: usize,
    /// Pass 2: total open objects inspected.
    pub open_checked: usize,
    /// Pass 2: open objects reconciled to `gone` or `cleaned`.
    pub reconciled_open: Vec<ReconciledOpen>,
    /// Pass 2: open objects confirmed still alive (`status_checked_at` refreshed).
    pub open_confirmed_alive: usize,
    /// Pass 2: open objects skipped (network disabled, cap, unreachable, cloud/custom).
    pub open_skipped: usize,
    /// Decisions skipped at commit time because a concurrent mutation bumped
    /// the object's state or `revision` while probes ran. Absent from JSON when 0.
    #[serde(skip_serializing_if = "is_zero")]
    pub superseded: usize,
    /// Pass 3: count of outstanding objects within SLA (or with SLA disabled).
    pub within_sla: usize,
    /// Pass 3: count of outstanding objects past their effective SLA.
    pub past_sla: usize,
    /// Pass 3: outstanding objects reported (past-SLA items, or all filtered items when `--older-than` is set without `--past-sla`).
    pub sla_items: Vec<SlaItem>,
    /// Remaining `unverified` auto-closes after this run.
    pub unverified_closes_remaining: usize,
    /// Total objects in scope with `close_bypass = true` after this run.
    pub bypasses_total: usize,
}

/// Whether `row` is a tracked remote branch (`branch:<repo>#refs/heads/<name>@<remote>=<url>`).
#[must_use]
pub fn is_remote_branch_row(row: &ObjectRow) -> bool {
    if row.type_key != "branch" {
        return false;
    }
    match serde_json::from_str::<serde_json::Value>(&row.locator_json) {
        Ok(v) => v
            .get("remote")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|r| !r.is_empty()),
        Err(_) => row.locator_key.contains('@'),
    }
}

/// Whether probing `row` requires a network call (`pr` or `remote-branch`).
#[must_use]
pub fn object_needs_network(row: &ObjectRow) -> bool {
    row.type_key == "pr" || is_remote_branch_row(row)
}

/// Whether `row` is an outstanding object eligible for SLA tracking and Pass 2 reconciliation.
#[must_use]
pub const fn is_reconcilable_open(status: Status) -> bool {
    matches!(
        status,
        Status::Active | Status::Ready | Status::Blocked | Status::Keep
    )
}

/// Whether `row` is past its effective SLA as of `now`.
#[must_use]
pub fn is_past_sla(row: &ObjectRow, config: &ReconcileConfig, now: jiff::Timestamp) -> bool {
    if !is_reconcilable_open(row.status) {
        return false;
    }
    let Some(sla) = config.effective_sla(&row.type_key, is_remote_branch_row(row)) else {
        return false;
    };
    let Some(limit) = sla.duration else {
        return false;
    };
    age_since(&row.created_at, now).is_some_and(|age| age >= limit)
}

/// Elapsed duration from RFC 3339 timestamp `ts` to `now` (`None` if unparseable).
#[must_use]
pub fn age_since(ts: &str, now: jiff::Timestamp) -> Option<jiff::SignedDuration> {
    let parsed: jiff::Timestamp = ts.parse().ok()?;
    Some(now.duration_since(parsed))
}

#[derive(Debug, Clone)]
struct CleanHookSnapshot {
    action_id: Option<i64>,
    close_ts: String,
    prior_needs_validation: Option<bool>,
    prior_validation_reason: Option<crate::model::ValidationReason>,
}

fn latest_clean_hook(r: &dyn StoreRead, row: &ObjectRow) -> Result<CleanHookSnapshot, BrotError> {
    let actions = r.actions(Some(row.id))?;
    if let Some(a) = actions.iter().rev().find(|a| a.action == Action::CleanHook) {
        let parsed = serde_json::from_str::<serde_json::Value>(&a.detail).ok();
        let prior_needs_validation = parsed
            .as_ref()
            .and_then(|v| v.get("prior_needs_validation")?.as_bool());
        let prior_validation_reason = parsed
            .as_ref()
            .and_then(|v| v.get("prior_validation_reason")?.as_str())
            .and_then(|s| s.parse::<crate::model::ValidationReason>().ok());
        return Ok(CleanHookSnapshot {
            action_id: a.id.map(|i| i.0),
            close_ts: a.ts.clone(),
            prior_needs_validation,
            prior_validation_reason,
        });
    }
    Ok(CleanHookSnapshot {
        action_id: None,
        close_ts: row.updated_at.clone(),
        prior_needs_validation: None,
        prior_validation_reason: None,
    })
}

fn load_backoff(r: &dyn StoreRead) -> BTreeMap<i64, String> {
    let Ok(Some(raw)) = r.meta_get(META_PROBE_BACKOFF) else {
        return BTreeMap::new();
    };
    let Ok(map) = serde_json::from_str::<BTreeMap<String, String>>(&raw) else {
        return BTreeMap::new();
    };
    map.into_iter()
        .filter_map(|(k, v)| k.parse::<i64>().ok().map(|id| (id, v)))
        .collect()
}

#[derive(Debug, Clone)]
enum BackoffOp {
    /// Failed network probe recorded at `ts` for an object observed at `observed_revision`.
    Fail { ts: String, observed_revision: i64 },
    /// Completed probe at `ts` for an object observed at `observed_revision`.
    Clear { ts: String, observed_revision: i64 },
}

impl BackoffOp {
    const fn observed_revision(&self) -> i64 {
        match self {
            Self::Fail {
                observed_revision, ..
            }
            | Self::Clear {
                observed_revision, ..
            } => *observed_revision,
        }
    }
}

fn merge_and_save_backoff(
    tx: &mut dyn crate::store::StoreTx,
    ops: &BTreeMap<i64, BackoffOp>,
    now: jiff::Timestamp,
) -> Result<(), BrotError> {
    let mut current = load_backoff(tx);
    for (&id, op) in ops {
        match op {
            BackoffOp::Fail { ts, .. } => {
                if current
                    .get(&id)
                    .is_none_or(|cur| cur.as_str() < ts.as_str())
                {
                    current.insert(id, ts.clone());
                }
            }
            BackoffOp::Clear { ts, .. } => {
                if current
                    .get(&id)
                    .is_some_and(|cur| cur.as_str() <= ts.as_str())
                {
                    current.remove(&id);
                }
            }
        }
    }
    let pruned: BTreeMap<String, &String> = current
        .iter()
        .filter(|(_, ts)| {
            age_since(ts, now).is_some_and(|age| age.as_secs() < PROBE_BACKOFF_TTL_SECS)
        })
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    let encoded = serde_json::to_string(&pruned).unwrap_or_else(|_| "{}".to_owned());
    tx.meta_set(META_PROBE_BACKOFF, &encoded)
}

fn is_in_backoff(backoff: &BTreeMap<i64, String>, id: ObjectId, now: jiff::Timestamp) -> bool {
    backoff
        .get(&id.0)
        .and_then(|ts| age_since(ts, now))
        .is_some_and(|age| age.as_secs() >= 0 && age.as_secs() < PROBE_BACKOFF_SECS)
}

fn restored_needs_validation(
    r: &dyn StoreRead,
    id: ObjectId,
    prior_from_action: Option<bool>,
) -> Result<bool, BrotError> {
    if let Some(v) = prior_from_action {
        return Ok(v);
    }
    let regs = r.registrations(id)?;
    if regs.iter().any(|g| {
        matches!(
            g.source,
            Source::Human | Source::Agent | Source::AgentRequested
        )
    }) {
        return Ok(false);
    }
    let latest_reg_ts = regs.iter().map(|g| g.created_at.as_str()).max();
    let validated = r.actions(Some(id))?.into_iter().any(|a| {
        a.action == Action::Validate && latest_reg_ts.is_none_or(|reg| a.ts.as_str() >= reg)
    });
    Ok(!validated)
}

/// Compute [`ReconcileSummary`] inside an open read transaction (zero I/O).
///
/// # Errors
/// Storage read failure.
pub(crate) fn summary_in_tx(
    r: &dyn StoreRead,
    config: &ReconcileConfig,
    now: jiff::Timestamp,
) -> Result<ReconcileSummary, BrotError> {
    let objects = r.objects(None)?;
    let last_local = r.meta_get(META_LAST_LOCAL_AT)?;
    let last_network = r.meta_get(META_LAST_NETWORK_AT)?;
    let backoff = load_backoff(r);

    let mut summary = ReconcileSummary {
        last_local_reconcile_at: last_local.clone(),
        last_network_reconcile_at: last_network.clone(),
        ..ReconcileSummary::default()
    };

    let mut stale_local = 0usize;
    let mut stale_network = 0usize;

    for o in &objects {
        if o.close.bypass {
            summary.bypasses += 1;
        }
        if o.needs_close_verification() {
            summary.unverified_closes += 1;
            let close_snap = latest_clean_hook(r, o)?;
            if let Some(age) = age_since(&close_snap.close_ts, now)
                && age >= config.verify_after.duration
                && age <= config.verify_window.duration
            {
                let needs_net = object_needs_network(o);
                let can_verify = !needs_net || config.network;
                let backed_off = needs_net && is_in_backoff(&backoff, o.id, now);
                if can_verify && !backed_off && !matches!(o.type_key.as_str(), "cloud" | "custom") {
                    summary.due_unverified_closes += 1;
                }
            }
        }
        if is_reconcilable_open(o.status) && !o.is_pending_unverified_close() {
            summary.open_objects += 1;
            if is_past_sla(o, config, now) {
                summary.past_sla += 1;
            }
            if !matches!(o.type_key.as_str(), "cloud" | "custom")
                && !is_pinned_non_pr_already_absent(o)
            {
                if object_needs_network(o) {
                    if !is_in_backoff(&backoff, o.id, now)
                        && age_since(&o.status_checked_at, now)
                            .is_none_or(|age| age >= config.network_interval.duration)
                    {
                        stale_network += 1;
                    }
                } else if age_since(&o.status_checked_at, now)
                    .is_none_or(|age| age >= config.local_interval.duration)
                {
                    stale_local += 1;
                }
            }
        }
    }

    summary.local_due = stale_local > 0
        && last_local
            .as_deref()
            .and_then(|ts| age_since(ts, now))
            .is_none_or(|age| age >= config.local_interval.duration);
    summary.network_due = config.network
        && stale_network > 0
        && last_network
            .as_deref()
            .and_then(|ts| age_since(ts, now))
            .is_none_or(|age| age >= config.network_interval.duration);

    Ok(summary)
}

#[derive(Debug)]
enum ProbeOutcome {
    Alive,
    Absent(String),
    Unknown,
}

enum VerifyDecision {
    Confirm {
        row: Box<ObjectRow>,
        observed_clean_action_id: Option<i64>,
        reason: String,
    },
    Reopen {
        row: Box<ObjectRow>,
        observed_clean_action_id: Option<i64>,
        prior_needs_validation: Option<bool>,
        prior_validation_reason: Option<crate::model::ValidationReason>,
        reason: String,
    },
    Skipped,
}

enum OpenDecision {
    Reconcile {
        row: Box<ObjectRow>,
        new_status: Status,
        needs_net: bool,
        reason: String,
    },
    Alive {
        id: ObjectId,
        needs_net: bool,
        observed_status: Status,
        observed_updated_at: String,
        observed_checked_at: String,
        observed_revision: i64,
    },
    Skipped,
}

fn probe_local(svc: &Services<'_>, row: &ObjectRow) -> ProbeOutcome {
    let Ok(t) = svc.types.get(&row.type_key) else {
        return ProbeOutcome::Unknown;
    };
    let Ok(loc) = Locator::from_stored(
        t.key(),
        row.subtype.clone(),
        &row.locator_key,
        &row.locator_json,
    ) else {
        return ProbeOutcome::Unknown;
    };
    match t.locate(&loc, &svc.ports) {
        Ok(Existence::Exists) => ProbeOutcome::Alive,
        Ok(Existence::Gone) => ProbeOutcome::Absent(format!("{} not found locally", row.type_key)),
        Ok(Existence::Unknown(_)) | Err(_) => ProbeOutcome::Unknown,
    }
}

/// Only attach a proof to the exact close applied in this transaction.
/// Unrelated reconciliation receipts retain their existing shape.
fn with_pr(mut detail: Value, proof: Option<&Value>) -> Value {
    if let Some(proof) = proof {
        detail["pull_request"] = proof.clone();
    }
    detail
}

fn probe_network(
    row: &ObjectRow,
    forge: &dyn ForgePort,
    git_run: Option<&dyn GitRunPort>,
    proofs: &mut BTreeMap<ObjectId, Value>,
) -> ProbeOutcome {
    if row.type_key == "pr" {
        let url = serde_json::from_str::<serde_json::Value>(&row.locator_json)
            .ok()
            .and_then(|v| v.get("url").and_then(|u| u.as_str()).map(str::to_owned))
            .unwrap_or_else(|| display_locator(&row.locator_key).to_owned());
        let Ok(info) = forge.pr_observation(&url) else {
            return ProbeOutcome::Unknown;
        };
        let reported = info
            .url
            .as_deref()
            .and_then(|u| crate::types::canonical_pr_url(u).ok());
        let mismatch =
            info.url.is_some() && (reported.is_none() || reported.as_ref() != Some(&url));
        let state = match info.state {
            PrState::Open => "open",
            PrState::Merged => "merged",
            PrState::Closed => "closed",
        };
        if info.url.is_some() || info.head.is_some() {
            proofs.insert(
                row.id,
                json!({"state":state,"url":reported,"head":info.head,
                "merged_at":info.merged_at,"mismatch":mismatch}),
            );
        }
        if mismatch {
            return ProbeOutcome::Unknown;
        }
        return match info.state {
            PrState::Open => ProbeOutcome::Alive,
            PrState::Merged => ProbeOutcome::Absent("PR merged on forge".to_owned()),
            PrState::Closed => ProbeOutcome::Absent("PR closed on forge".to_owned()),
        };
    }
    if is_remote_branch_row(row) {
        let Some(git) = git_run else {
            return ProbeOutcome::Unknown;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&row.locator_json) else {
            return ProbeOutcome::Unknown;
        };
        let Some(repo_s) = v.get("repo").and_then(|x| x.as_str()) else {
            return ProbeOutcome::Unknown;
        };
        let Some(remote_name) = v.get("remote").and_then(|x| x.as_str()) else {
            return ProbeOutcome::Unknown;
        };
        let Some(ref_name) = v.get("ref").and_then(|x| x.as_str()) else {
            return ProbeOutcome::Unknown;
        };
        let expected_url = v.get("url").and_then(|x| x.as_str()).unwrap_or("");
        let common_dir = PathBuf::from(repo_s);
        let Ok(verified_url) =
            remote::resolve_verified_remote_url(&common_dir, remote_name, expected_url, git)
        else {
            return ProbeOutcome::Unknown;
        };
        if forge.cancelled() || forge.expired() {
            return ProbeOutcome::Unknown;
        }
        // Probe the resolved, verified URL directly so a concurrent `git remote set-url`
        // cannot redirect `ls-remote` to a different repository; keep `verified_url` out
        // of reports/logs in case it carries credentials.
        return match remote::probe_remote_ref(&common_dir, &verified_url, ref_name, git) {
            Ok(Some(_sha)) => ProbeOutcome::Alive,
            Ok(None) => {
                ProbeOutcome::Absent(format!("remote branch {ref_name} absent on {remote_name}"))
            }
            Err(_) => ProbeOutcome::Unknown,
        };
    }
    ProbeOutcome::Unknown
}

impl Services<'_> {
    /// Fast read-only reconcile & SLA summary (zero filesystem, git, or network I/O).
    ///
    /// # Errors
    /// Storage read failure.
    pub fn reconcile_summary(
        &self,
        config: &ReconcileConfig,
    ) -> Result<ReconcileSummary, BrotError> {
        let now = self.clock.now();
        store::read(self.store, |r| summary_in_tx(r, config, now))
    }

    /// Execute the three-pass reconcile & SLA reporting engine.
    ///
    /// # Errors
    /// Interrupted signal (`BROT901`..`BROT903`) or storage failure.
    #[allow(
        clippy::too_many_lines,
        reason = "three-pass gather-outside-tx then atomic write-tx reconcile pipeline"
    )]
    pub fn reconcile(
        &self,
        caller: &Caller,
        req: &ReconcileRequest<'_>,
    ) -> Result<ReconcileReport, BrotError> {
        let now_ts = self.clock.now();
        let now = format_ts(now_ts);
        let network_enabled = req.network_override.unwrap_or(req.config.network);
        let max_net = req.config.max_network_checks;
        let mut proofs = BTreeMap::new();

        // Snapshot objects in scope, throttle timestamps, close snapshots, and backoff map.
        let (scoped_objects, last_local, last_network, backoff, close_snaps) =
            store::read(self.store, |r| {
                let objs = Self::scoped_objects(r, caller, req.scope)?;
                let last_local = r.meta_get(META_LAST_LOCAL_AT)?;
                let last_network = r.meta_get(META_LAST_NETWORK_AT)?;
                let backoff = load_backoff(r);
                let mut snaps: BTreeMap<ObjectId, CleanHookSnapshot> = BTreeMap::new();
                for o in &objs {
                    if o.needs_close_verification() {
                        snaps.insert(o.id, latest_clean_hook(r, o)?);
                    }
                }
                Ok((objs, last_local, last_network, backoff, snaps))
            })?;
        let mut backoff_ops: BTreeMap<i64, BackoffOp> = BTreeMap::new();
        let local_pass_due = !req.background
            || last_local
                .as_deref()
                .and_then(|ts| age_since(ts, now_ts))
                .is_none_or(|age| age >= req.config.local_interval.duration);
        let network_pass_due = network_enabled
            && (!req.background
                || last_network
                    .as_deref()
                    .and_then(|ts| age_since(ts, now_ts))
                    .is_none_or(|age| age >= req.config.network_interval.duration));

        let mut net_used: u32 = 0;
        let mut net_cap_reached = false;
        let mut deadline_expired = false;

        // ---------------------------------------------------------------------
        // Pass 1: One-shot unverified close verifier (gather outside SQLite tx)
        // ---------------------------------------------------------------------
        let mut verify_decisions: Vec<VerifyDecision> = Vec::new();
        let mut verify_checked = 0usize;
        let mut verify_skipped = 0usize;

        if !req.open_only {
            // Order candidates fairly: oldest last-failed-probe / close timestamp first so
            // an unreachable lowest-ID PR cannot starve subsequent PRs under max_network_checks.
            let mut pass1_candidates: Vec<&ObjectRow> = scoped_objects
                .iter()
                .filter(|row| row.needs_close_verification())
                .collect();
            pass1_candidates.sort_by(|a, b| {
                let ka = backoff.get(&a.id.0).map_or("", String::as_str);
                let kb = backoff.get(&b.id.0).map_or("", String::as_str);
                ka.cmp(kb).then(a.id.cmp(&b.id))
            });

            for row in pass1_candidates {
                let snap = close_snaps.get(&row.id);
                let close_ts = snap.map_or(row.updated_at.as_str(), |s| s.close_ts.as_str());
                let needs_net = object_needs_network(row);
                if req.background {
                    let Some(age) = age_since(close_ts, now_ts) else {
                        continue;
                    };
                    if age < req.config.verify_after.duration
                        || age > req.config.verify_window.duration
                    {
                        continue;
                    }
                    if needs_net && is_in_backoff(&backoff, row.id, now_ts) {
                        continue;
                    }
                }
                if req.forge.cancelled() {
                    return Err(BrotError::new(
                        req.forge.signal().unwrap_or(ErrorCode::Interrupted),
                        "reconcile interrupted",
                    ));
                }
                if req.forge.expired() {
                    deadline_expired = true;
                    verify_skipped += 1;
                    continue;
                }
                if matches!(row.type_key.as_str(), "cloud" | "custom") {
                    verify_skipped += 1;
                    continue;
                }
                if needs_net {
                    if !network_enabled {
                        verify_skipped += 1;
                        continue;
                    }
                    if net_used >= max_net {
                        net_cap_reached = true;
                        verify_skipped += 1;
                        continue;
                    }
                    net_used += 1;
                }
                verify_checked += 1;
                let probe = if needs_net {
                    probe_network(row, req.forge, req.git_run, &mut proofs)
                } else {
                    probe_local(self, row)
                };
                if req.forge.cancelled() {
                    return Err(BrotError::new(
                        req.forge.signal().unwrap_or(ErrorCode::Interrupted),
                        "reconcile interrupted",
                    ));
                }
                if req.forge.expired() {
                    if needs_net && matches!(probe, ProbeOutcome::Unknown) {
                        let fail_ts = format_ts(self.clock.now());
                        backoff_ops.insert(
                            row.id.0,
                            BackoffOp::Fail {
                                ts: fail_ts,
                                observed_revision: row.revision,
                            },
                        );
                    }
                    deadline_expired = true;
                    verify_skipped += 1;
                    continue;
                }
                let observed_clean_action_id = snap.and_then(|s| s.action_id);
                let prior_needs_validation = snap.and_then(|s| s.prior_needs_validation);
                let prior_validation_reason = snap.and_then(|s| s.prior_validation_reason);
                match probe {
                    ProbeOutcome::Absent(reason) => {
                        if backoff.contains_key(&row.id.0) || needs_net {
                            backoff_ops.insert(
                                row.id.0,
                                BackoffOp::Clear {
                                    ts: format_ts(self.clock.now()),
                                    observed_revision: row.revision,
                                },
                            );
                        }
                        verify_decisions.push(VerifyDecision::Confirm {
                            row: Box::new(row.clone()),
                            observed_clean_action_id,
                            reason,
                        });
                    }
                    ProbeOutcome::Alive => {
                        if backoff.contains_key(&row.id.0) || needs_net {
                            backoff_ops.insert(
                                row.id.0,
                                BackoffOp::Clear {
                                    ts: format_ts(self.clock.now()),
                                    observed_revision: row.revision,
                                },
                            );
                        }
                        let reason = if row.type_key == "pr" {
                            "PR is still open on forge".to_owned()
                        } else if is_remote_branch_row(row) {
                            "remote branch still exists on remote".to_owned()
                        } else {
                            format!("{} still exists locally", row.type_key)
                        };
                        verify_decisions.push(VerifyDecision::Reopen {
                            row: Box::new(row.clone()),
                            observed_clean_action_id,
                            prior_needs_validation,
                            prior_validation_reason,
                            reason,
                        });
                    }
                    ProbeOutcome::Unknown => {
                        if needs_net {
                            backoff_ops.insert(
                                row.id.0,
                                BackoffOp::Fail {
                                    ts: format_ts(self.clock.now()),
                                    observed_revision: row.revision,
                                },
                            );
                        }
                        verify_skipped += 1;
                        verify_decisions.push(VerifyDecision::Skipped);
                    }
                }
            }
        }

        // ---------------------------------------------------------------------
        // Pass 2: Stale-open reconciler (gather outside SQLite tx)
        // ---------------------------------------------------------------------
        let mut open_decisions: Vec<OpenDecision> = Vec::new();
        let mut open_checked = 0usize;
        let mut open_skipped = 0usize;
        let mut local_open_checked = 0usize;
        let mut network_open_checked = 0usize;

        if !req.verify_only {
            let mut pass2_candidates: Vec<&ObjectRow> = scoped_objects
                .iter()
                .filter(|row| {
                    is_reconcilable_open(row.status)
                        && !row.is_pending_unverified_close()
                        && !is_pinned_non_pr_already_absent(row)
                })
                .collect();
            pass2_candidates.sort_by(|a, b| {
                let ka = backoff
                    .get(&a.id.0)
                    .map_or(a.status_checked_at.as_str(), String::as_str);
                let kb = backoff
                    .get(&b.id.0)
                    .map_or(b.status_checked_at.as_str(), String::as_str);
                ka.cmp(kb).then(a.id.cmp(&b.id))
            });

            for row in pass2_candidates {
                if let Some(min_age) = req.older_than
                    && age_since(&row.created_at, now_ts).is_none_or(|a| a < min_age)
                {
                    continue;
                }
                if matches!(row.type_key.as_str(), "cloud" | "custom") {
                    open_skipped += 1;
                    continue;
                }
                let needs_net = object_needs_network(row);
                if req.background {
                    if needs_net && (!network_pass_due || is_in_backoff(&backoff, row.id, now_ts)) {
                        continue;
                    }
                    if !needs_net && !local_pass_due {
                        continue;
                    }
                    let interval = if needs_net {
                        req.config.network_interval.duration
                    } else {
                        req.config.local_interval.duration
                    };
                    if let Some(checked_age) = age_since(&row.status_checked_at, now_ts)
                        && checked_age < interval
                    {
                        continue;
                    }
                }
                if req.forge.cancelled() {
                    return Err(BrotError::new(
                        req.forge.signal().unwrap_or(ErrorCode::Interrupted),
                        "reconcile interrupted",
                    ));
                }
                if req.forge.expired() {
                    deadline_expired = true;
                    open_skipped += 1;
                    continue;
                }
                if needs_net {
                    if !network_enabled {
                        open_skipped += 1;
                        continue;
                    }
                    if net_used >= max_net {
                        net_cap_reached = true;
                        open_skipped += 1;
                        continue;
                    }
                    net_used += 1;
                    network_open_checked += 1;
                } else {
                    local_open_checked += 1;
                }
                open_checked += 1;
                let probe = if needs_net {
                    probe_network(row, req.forge, req.git_run, &mut proofs)
                } else {
                    probe_local(self, row)
                };
                if req.forge.cancelled() {
                    return Err(BrotError::new(
                        req.forge.signal().unwrap_or(ErrorCode::Interrupted),
                        "reconcile interrupted",
                    ));
                }
                if req.forge.expired() {
                    if needs_net && matches!(probe, ProbeOutcome::Unknown) {
                        backoff_ops.insert(
                            row.id.0,
                            BackoffOp::Fail {
                                ts: format_ts(self.clock.now()),
                                observed_revision: row.revision,
                            },
                        );
                    }
                    deadline_expired = true;
                    open_skipped += 1;
                    continue;
                }
                match probe {
                    ProbeOutcome::Absent(reason) => {
                        if backoff.contains_key(&row.id.0) || needs_net {
                            backoff_ops.insert(
                                row.id.0,
                                BackoffOp::Clear {
                                    ts: format_ts(self.clock.now()),
                                    observed_revision: row.revision,
                                },
                            );
                        }
                        let new_status = if row.type_key == "pr" {
                            Status::Cleaned
                        } else if row.planes.intent == Intent::Pinned {
                            Status::Keep
                        } else {
                            Status::Gone
                        };
                        open_decisions.push(OpenDecision::Reconcile {
                            row: Box::new(row.clone()),
                            new_status,
                            needs_net,
                            reason,
                        });
                    }
                    ProbeOutcome::Alive => {
                        if backoff.contains_key(&row.id.0) || needs_net {
                            backoff_ops.insert(
                                row.id.0,
                                BackoffOp::Clear {
                                    ts: format_ts(self.clock.now()),
                                    observed_revision: row.revision,
                                },
                            );
                        }
                        open_decisions.push(OpenDecision::Alive {
                            id: row.id,
                            needs_net,
                            observed_status: row.status,
                            observed_updated_at: row.updated_at.clone(),
                            observed_checked_at: row.status_checked_at.clone(),
                            observed_revision: row.revision,
                        });
                    }
                    ProbeOutcome::Unknown => {
                        if needs_net {
                            backoff_ops.insert(
                                row.id.0,
                                BackoffOp::Fail {
                                    ts: format_ts(self.clock.now()),
                                    observed_revision: row.revision,
                                },
                            );
                        }
                        open_skipped += 1;
                        open_decisions.push(OpenDecision::Skipped);
                    }
                }
            }
        }

        // ---------------------------------------------------------------------
        // Atomic write transaction (or dry-run projection) + Pass 3 SLA report
        // ---------------------------------------------------------------------
        let mut verified_closes: Vec<VerifiedClose> = Vec::new();
        let mut reopened_closes: Vec<ReopenedClose> = Vec::new();
        let mut reopen_skipped: Vec<SkippedReopen> = Vec::new();
        let mut reconciled_open: Vec<ReconciledOpen> = Vec::new();
        let mut open_confirmed_alive = 0usize;
        let mut superseded = 0usize;
        let mut local_applied = 0usize;
        let mut local_superseded = 0usize;
        let mut network_applied = 0usize;
        let mut network_superseded = 0usize;
        let mut alive_ids: BTreeSet<ObjectId> = BTreeSet::new();
        struct DeferredReopen {
            row: ObjectRow,
            observed_clean_action_id: Option<i64>,
            prior_needs_validation: Option<bool>,
            prior_validation_reason: Option<crate::model::ValidationReason>,
            reason: String,
        }
        // Deferred `Disposed` false-close reopens executed one-by-one under
        // `LockName::Object(id)` so backup-ref detachment serializes cleanly
        // with `quarantine purge` (ADR-0001 §2.2 item 2).
        let mut deferred_reopens: Vec<DeferredReopen> = Vec::new();
        // Deferred local vanished-item reconciliations executed one-by-one under
        // `LockName::Object(id)` when advisory locks are available (mirroring `doctor --fix`).
        let mut deferred_local: Vec<(ObjectRow, Status, String)> = Vec::new();

        if req.dry_run {
            store::read(self.store, |r| {
                for dec in &verify_decisions {
                    match dec {
                        VerifyDecision::Confirm { row, reason, .. } => {
                            verified_closes.push(VerifiedClose {
                                id: row.id,
                                type_key: row.type_key.clone(),
                                locator: display_locator(&row.locator_key).to_owned(),
                                rule: row.close.rule.clone(),
                                reason: reason.clone(),
                            });
                        }
                        VerifyDecision::Reopen { row, reason, .. } => {
                            if !row.is_live_locator()
                                && let Some(other) =
                                    r.object_by_locator(&row.type_key, &row.locator_key)?
                                && other.id != row.id
                            {
                                verify_skipped += 1;
                                reopen_skipped.push(SkippedReopen {
                                    id: row.id,
                                    type_key: row.type_key.clone(),
                                    locator: display_locator(&row.locator_key).to_owned(),
                                    reason: format!(
                                        "{} is already owned by live object {}",
                                        display_locator(&row.locator_key),
                                        other.id
                                    ),
                                });
                                continue;
                            }
                            let open_blockers = r
                                .blockers(Some(row.id))?
                                .into_iter()
                                .filter(|b| b.state == BlockerState::Open)
                                .count();
                            let rule_label = row.close.rule.as_deref().unwrap_or("hook");
                            let prior_for_dry = if row.planes.intent == Intent::Pinned {
                                Some(Status::Keep)
                            } else if row.planes.ledger_state == LedgerState::Disposed {
                                row.close.prior_status
                            } else {
                                None
                            };
                            let (restored_status, _) = restored_status_and_reason(
                                prior_for_dry,
                                open_blockers,
                                rule_label,
                            );
                            reopened_closes.push(ReopenedClose {
                                id: row.id,
                                type_key: row.type_key.clone(),
                                locator: display_locator(&row.locator_key).to_owned(),
                                rule: row.close.rule.clone(),
                                restored_status,
                                reason: reason.clone(),
                            });
                        }
                        VerifyDecision::Skipped => {}
                    }
                }
                for dec in &open_decisions {
                    match dec {
                        OpenDecision::Reconcile {
                            row,
                            new_status,
                            reason,
                            ..
                        } => {
                            let is_pinned_non_pr =
                                row.type_key != "pr" && row.planes.intent == Intent::Pinned;
                            let open_blockers = r
                                .blockers(Some(row.id))?
                                .into_iter()
                                .filter(|b| b.state == BlockerState::Open)
                                .count();
                            let bypass = !is_pinned_non_pr
                                && (row.status == Status::Keep || open_blockers > 0);
                            let missed_hook_candidate = !is_pinned_non_pr
                                && matches!(
                                    row.type_key.as_str(),
                                    "file" | "directory" | "worktree" | "branch" | "pr"
                                );
                            let report_reason = if is_pinned_non_pr {
                                format!("missing on disk (pinned keep preserved): {reason}")
                            } else {
                                reason.clone()
                            };
                            reconciled_open.push(ReconciledOpen {
                                id: row.id,
                                type_key: row.type_key.clone(),
                                locator: display_locator(&row.locator_key).to_owned(),
                                prior_status: row.status,
                                new_status: *new_status,
                                bypass,
                                missed_hook_candidate,
                                reason: report_reason,
                            });
                        }
                        OpenDecision::Alive { id, .. } => {
                            open_confirmed_alive += 1;
                            alive_ids.insert(*id);
                        }
                        OpenDecision::Skipped => {}
                    }
                }
                Ok(())
            })?;
        } else {
            store::write(self.store, |tx| {
                let actor = super::doctor_core::observed_actor(tx, caller)?;
                // Retain open heads and wrong-target answers so a later
                // merge cannot hide intervening drift. These observations
                // never assign the caller ownership or close the object.
                for observed in &scoped_objects {
                    if let Some(proof) = proofs.get(&observed.id)
                        && (proof["state"] == "open" || proof["mismatch"] == true)
                        && tx
                            .object(observed.id)?
                            .is_some_and(|cur| cur.revision == observed.revision)
                    {
                        self.log(
                            tx,
                            &super::Actor {
                                session: None,
                                source: actor.source,
                            },
                            Action::Reconcile,
                            Some(observed.id),
                            &json!({"direction":"pr-observed","pull_request":proof}),
                            &now,
                        )?;
                    }
                }
                // Filter backoff updates against live revisions BEFORE applying
                // Pass 1 / Pass 2 writes so a superseded failed probe never
                // delays a concurrently mutated or re-registered object (MI05).
                let mut valid_backoff_ops: BTreeMap<i64, BackoffOp> = BTreeMap::new();
                for (&id, op) in &backoff_ops {
                    if tx
                        .object(ObjectId(id))?
                        .is_some_and(|cur| cur.revision == op.observed_revision())
                    {
                        valid_backoff_ops.insert(id, op.clone());
                    } else if matches!(op, BackoffOp::Fail { .. }) {
                        // A failed network probe whose object mutated/coalesced concurrently
                        // left `OpenDecision::Skipped`, so count its rejection here to
                        // withhold `META_LAST_NETWORK_AT` when no network probe applied.
                        superseded += 1;
                        network_superseded += 1;
                    }
                }

                for dec in &verify_decisions {
                    match dec {
                        VerifyDecision::Confirm {
                            row,
                            observed_clean_action_id,
                            reason,
                        } => {
                            let Some(cur) = tx.object(row.id)? else {
                                superseded += 1;
                                continue;
                            };
                            // CAS guard: never apply verification to a superseded close.
                            if !cur.needs_close_verification()
                                || cur.close != row.close
                                || cur.updated_at != row.updated_at
                                || cur.revision != row.revision
                                || latest_clean_hook(tx, &cur)?.action_id
                                    != *observed_clean_action_id
                            {
                                superseded += 1;
                                continue;
                            }
                            Self::confirm_pending_close_tx(tx, &cur, reason, &now)?;
                            self.log(
                                tx,
                                &actor,
                                Action::ReconcileVerify,
                                Some(cur.id),
                                &with_pr(
                                    json!({
                                        "rule_code": cur.close.rule,
                                        "verified": "verified",
                                        "reason": reason,
                                    }),
                                    proofs.get(&cur.id),
                                ),
                                &now,
                            )?;
                            verified_closes.push(VerifiedClose {
                                id: cur.id,
                                type_key: cur.type_key,
                                locator: display_locator(&cur.locator_key).to_owned(),
                                rule: cur.close.rule,
                                reason: reason.clone(),
                            });
                        }
                        VerifyDecision::Reopen {
                            row,
                            observed_clean_action_id,
                            prior_needs_validation,
                            prior_validation_reason,
                            reason,
                        } => {
                            if row.planes.ledger_state == LedgerState::Disposed
                                && req.locks.is_some()
                            {
                                deferred_reopens.push(DeferredReopen {
                                    row: row.as_ref().clone(),
                                    observed_clean_action_id: *observed_clean_action_id,
                                    prior_needs_validation: *prior_needs_validation,
                                    prior_validation_reason: *prior_validation_reason,
                                    reason: reason.clone(),
                                });
                                continue;
                            }
                            match self.apply_reopen_in_tx(
                                tx,
                                &actor,
                                row,
                                *observed_clean_action_id,
                                *prior_needs_validation,
                                *prior_validation_reason,
                                reason,
                                &now,
                            )? {
                                ReopenOutcome::Reopened(r) => reopened_closes.push(r),
                                ReopenOutcome::Skipped(s) => {
                                    verify_skipped += 1;
                                    reopen_skipped.push(s);
                                }
                                ReopenOutcome::Superseded => superseded += 1,
                            }
                        }
                        VerifyDecision::Skipped => {}
                    }
                }

                for dec in &open_decisions {
                    match dec {
                        OpenDecision::Reconcile {
                            row,
                            new_status,
                            needs_net,
                            reason,
                        } => {
                            if !needs_net && req.locks.is_some() {
                                deferred_local.push((
                                    row.as_ref().clone(),
                                    *new_status,
                                    reason.clone(),
                                ));
                                continue;
                            }
                            if let Some(rec) = self.apply_open_reconcile_in_tx(
                                tx,
                                &actor,
                                row,
                                *new_status,
                                (reason, proofs.get(&row.id)),
                                &now,
                            )? {
                                reconciled_open.push(rec);
                                if *needs_net {
                                    network_applied += 1;
                                } else {
                                    local_applied += 1;
                                }
                            } else {
                                superseded += 1;
                                if *needs_net {
                                    network_superseded += 1;
                                } else {
                                    local_superseded += 1;
                                }
                            }
                        }
                        OpenDecision::Alive {
                            id,
                            needs_net,
                            observed_status,
                            observed_updated_at,
                            observed_checked_at,
                            observed_revision,
                        } => {
                            // CAS guard: never overwrite newer status/timestamps/revision.
                            if let Some(cur) = tx.object(*id)?
                                && cur.status == *observed_status
                                && cur.updated_at == *observed_updated_at
                                && cur.status_checked_at == *observed_checked_at
                                && cur.revision == *observed_revision
                                && is_reconcilable_open(cur.status)
                                && !cur.is_pending_unverified_close()
                            {
                                let mut alive_planes = cur.planes.clone();
                                alive_planes.observed_state = ObservedState::Exists;
                                alive_planes.observed_confidence =
                                    Some(ObservedConfidence::Verified);
                                alive_planes.observed_at = Some(now.clone());
                                tx.set_status(
                                    cur.id,
                                    &StatusUpdate {
                                        status: cur.status,
                                        reason: cur.status_reason,
                                        needs_validation: cur.needs_validation,
                                        checked_at: now.clone(),
                                        now: cur.updated_at,
                                        planes: alive_planes,
                                    },
                                )?;
                                open_confirmed_alive += 1;
                                alive_ids.insert(cur.id);
                                if *needs_net {
                                    network_applied += 1;
                                } else {
                                    local_applied += 1;
                                }
                            } else {
                                superseded += 1;
                                if *needs_net {
                                    network_superseded += 1;
                                } else {
                                    local_superseded += 1;
                                }
                            }
                        }
                        OpenDecision::Skipped => {}
                    }
                }

                if !valid_backoff_ops.is_empty() {
                    merge_and_save_backoff(tx, &valid_backoff_ops, self.clock.now())?;
                }

                // Update background cadence throttle stamps when the pass finished cleanly.
                // Defer `META_LAST_LOCAL_AT` until after any locked local corrections finish
                // so a busy lock, expiry, or write error leaves the local scan eligible for retry.
                // Never advance a cadence stamp when every eligible decision in that pass
                // was superseded by concurrent mutations.
                let stamp_window_eligible = !deadline_expired
                    && !req.verify_only
                    && req.older_than.is_none()
                    && req.scope == Scope::All;
                if stamp_window_eligible {
                    let local_all_superseded = local_superseded > 0 && local_applied == 0;
                    let network_all_superseded = network_superseded > 0 && network_applied == 0;
                    if local_pass_due
                        && deferred_local.is_empty()
                        && !local_all_superseded
                        && (!req.background || local_open_checked > 0)
                    {
                        tx.meta_set(META_LAST_LOCAL_AT, &now)?;
                    }
                    if network_pass_due
                        && !net_cap_reached
                        && !network_all_superseded
                        && (!req.background || network_open_checked > 0)
                    {
                        tx.meta_set(META_LAST_NETWORK_AT, &now)?;
                    }
                }
                Ok(())
            })?;

            // Apply deferred `Disposed` false-close reopens under `LockName::Object(id)`
            // so backup-ref detachment serializes cleanly with `quarantine purge`
            // (ADR-0001 §2.2 item 2). Busy locks or occupied-locator collisions are
            // reported in `reopen_skipped` without aborting the batch.
            if let Some(locks) = req.locks
                && !deferred_reopens.is_empty()
            {
                for DeferredReopen {
                    row,
                    observed_clean_action_id,
                    prior_needs_validation,
                    prior_validation_reason,
                    reason,
                } in deferred_reopens
                {
                    if req.forge.cancelled() {
                        return Err(BrotError::new(
                            req.forge.signal().unwrap_or(ErrorCode::Interrupted),
                            "reconcile interrupted",
                        ));
                    }
                    let Ok(Some(_guard)) =
                        locks.try_lock(LockName::Object(row.id), LockMode::Exclusive)
                    else {
                        verify_skipped += 1;
                        reopen_skipped.push(SkippedReopen {
                            id: row.id,
                            type_key: row.type_key.clone(),
                            locator: display_locator(&row.locator_key).to_owned(),
                            reason: "object lock is held by another brot process".to_owned(),
                        });
                        continue;
                    };
                    let outcome = store::write(self.store, |tx| {
                        let actor = super::doctor_core::observed_actor(tx, caller)?;
                        self.apply_reopen_in_tx(
                            tx,
                            &actor,
                            &row,
                            observed_clean_action_id,
                            prior_needs_validation,
                            prior_validation_reason,
                            &reason,
                            &now,
                        )
                    })?;
                    match outcome {
                        ReopenOutcome::Reopened(r) => reopened_closes.push(r),
                        ReopenOutcome::Skipped(s) => {
                            verify_skipped += 1;
                            reopen_skipped.push(s);
                        }
                        ReopenOutcome::Superseded => superseded += 1,
                    }
                }
            }

            // Apply deferred local vanished-item updates one object lock at a time,
            // re-verifying local absence under the lock so concurrent cleans or
            // re-registrations are never overwritten.
            if let Some(locks) = req.locks
                && !deferred_local.is_empty()
            {
                let mut deferred_incomplete = false;
                for (row, new_status, reason) in deferred_local {
                    if req.forge.cancelled() {
                        return Err(BrotError::new(
                            req.forge.signal().unwrap_or(ErrorCode::Interrupted),
                            "reconcile interrupted",
                        ));
                    }
                    if req.forge.expired() {
                        deadline_expired = true;
                        deferred_incomplete = true;
                        open_skipped += 1;
                        continue;
                    }
                    let Ok(Some(_guard)) =
                        locks.try_lock(LockName::Object(row.id), LockMode::Exclusive)
                    else {
                        deferred_incomplete = true;
                        open_skipped += 1;
                        continue;
                    };
                    if req.forge.expired() {
                        deadline_expired = true;
                        deferred_incomplete = true;
                        open_skipped += 1;
                        continue;
                    }
                    let probe = probe_local(self, &row);
                    if req.forge.cancelled() {
                        return Err(BrotError::new(
                            req.forge.signal().unwrap_or(ErrorCode::Interrupted),
                            "reconcile interrupted",
                        ));
                    }
                    if req.forge.expired() {
                        deadline_expired = true;
                        deferred_incomplete = true;
                        open_skipped += 1;
                        continue;
                    }
                    match probe {
                        ProbeOutcome::Absent(_) => {}
                        ProbeOutcome::Alive => {
                            superseded += 1;
                            local_superseded += 1;
                            continue;
                        }
                        ProbeOutcome::Unknown => {
                            deferred_incomplete = true;
                            open_skipped += 1;
                            continue;
                        }
                    }
                    if let Some(rec) = store::write(self.store, |tx| {
                        let actor = super::doctor_core::observed_actor(tx, caller)?;
                        self.apply_open_reconcile_in_tx(
                            tx,
                            &actor,
                            &row,
                            new_status,
                            (&reason, None),
                            &now,
                        )
                    })? {
                        reconciled_open.push(rec);
                        local_applied += 1;
                    } else {
                        superseded += 1;
                        local_superseded += 1;
                    }
                }
                let local_all_superseded = local_superseded > 0 && local_applied == 0;
                if !deferred_incomplete
                    && !deadline_expired
                    && !local_all_superseded
                    && !req.verify_only
                    && req.older_than.is_none()
                    && req.scope == Scope::All
                    && local_pass_due
                    && (!req.background || local_open_checked > 0)
                {
                    store::write(self.store, |tx| tx.meta_set(META_LAST_LOCAL_AT, &now))?;
                }
            }
        }

        // ---------------------------------------------------------------------
        // Pass 3: SLA & Drift Summary (read post-update state or dry-run projection)
        // ---------------------------------------------------------------------
        let mut within_sla = 0usize;
        let mut past_sla = 0usize;
        let mut sla_items: Vec<SlaItem> = Vec::new();
        let mut unverified_closes_remaining = 0usize;
        let mut bypasses_total = 0usize;

        let post_objects: Vec<ObjectRow> = if req.dry_run {
            // Project dry-run changes (including `status_checked_at`) so Pass 3
            // matches applied JSON accurately.
            let closed_ids: BTreeSet<ObjectId> = reconciled_open.iter().map(|x| x.id).collect();
            let verified_ids: BTreeSet<ObjectId> = verified_closes.iter().map(|x| x.id).collect();
            let reopened_map: BTreeMap<ObjectId, Status> = reopened_closes
                .iter()
                .map(|x| (x.id, x.restored_status))
                .collect();
            scoped_objects
                .into_iter()
                .map(|mut o| {
                    if let Some(&st) = reopened_map.get(&o.id) {
                        o.status = st;
                        o.close = CloseMetadata::NONE;
                        o.planes.ledger_state = LedgerState::None;
                        o.planes.observed_state = ObservedState::Exists;
                        o.planes.observed_confidence = Some(ObservedConfidence::Verified);
                        o.status_checked_at.clone_from(&now);
                    } else if verified_ids.contains(&o.id) {
                        o.status = Status::Cleaned;
                        o.close.verified = Some(CloseVerification::Verified);
                        o.planes.ledger_state = LedgerState::Disposed;
                        o.planes.observed_state = ObservedState::Absent;
                        o.planes.observed_confidence = Some(ObservedConfidence::Verified);
                        o.status_checked_at.clone_from(&now);
                    } else if closed_ids.contains(&o.id)
                        && let Some(rec) = reconciled_open.iter().find(|r| r.id == o.id)
                    {
                        o.status = rec.new_status;
                        o.close.bypass = rec.bypass;
                        o.status_checked_at.clone_from(&now);
                    } else if alive_ids.contains(&o.id) {
                        o.status_checked_at.clone_from(&now);
                    }
                    o
                })
                .collect()
        } else {
            store::read(self.store, |r| Self::scoped_objects(r, caller, req.scope))?
        };

        for o in &post_objects {
            if o.close.bypass {
                bypasses_total += 1;
            }
            if o.needs_close_verification() {
                unverified_closes_remaining += 1;
            }
            if !is_reconcilable_open(o.status) || o.is_pending_unverified_close() {
                continue;
            }
            let age = age_since(&o.created_at, now_ts).unwrap_or(jiff::SignedDuration::ZERO);
            if let Some(min_age) = req.older_than
                && age < min_age
            {
                continue;
            }
            let eff_sla = req
                .config
                .effective_sla(&o.type_key, is_remote_branch_row(o));
            let is_past = eff_sla
                .and_then(|s| s.duration)
                .is_some_and(|limit| age >= limit);
            if is_past {
                past_sla += 1;
            } else {
                within_sla += 1;
            }
            let include_item = if req.past_sla_only {
                is_past
            } else if req.older_than.is_some() {
                true
            } else {
                is_past
            };
            if include_item {
                sla_items.push(SlaItem {
                    id: o.id,
                    type_key: o.type_key.clone(),
                    locator: display_locator(&o.locator_key).to_owned(),
                    status: o.status,
                    orphaned: o.orphaned,
                    created_at: o.created_at.clone(),
                    status_checked_at: o.status_checked_at.clone(),
                    age_seconds: age.as_secs().max(0),
                    sla: eff_sla.map(|s| s.text.clone()),
                    past_sla: is_past,
                });
            }
        }
        // Sort oldest first so the worst SLA offenders appear at the top.
        sla_items.sort_by(|a, b| b.age_seconds.cmp(&a.age_seconds).then(a.id.cmp(&b.id)));

        Ok(ReconcileReport {
            dry_run: req.dry_run,
            network_enabled,
            network_checks_used: net_used,
            network_cap_reached: net_cap_reached,
            deadline_expired,
            verify_checked,
            verified_closes,
            reopened_closes,
            reopen_skipped,
            verify_skipped,
            open_checked,
            reconciled_open,
            open_confirmed_alive,
            open_skipped,
            superseded,
            within_sla,
            past_sla,
            sla_items,
            unverified_closes_remaining,
            bypasses_total,
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "reopen helper verifies CAS guard, detaches held backup refs, reopens through transition_to_live_checked, and logs ReconcileReopen"
    )]
    fn apply_reopen_in_tx(
        &self,
        tx: &mut dyn crate::store::StoreTx,
        actor: &super::Actor,
        row: &ObjectRow,
        observed_clean_action_id: Option<i64>,
        prior_needs_validation: Option<bool>,
        prior_validation_reason: Option<crate::model::ValidationReason>,
        reason: &str,
        now: &str,
    ) -> Result<ReopenOutcome, BrotError> {
        let Some(cur) = tx.object(row.id)? else {
            return Ok(ReopenOutcome::Superseded);
        };
        // CAS guard: never reopen a superseded close.
        if !cur.needs_close_verification()
            || cur.close != row.close
            || cur.updated_at != row.updated_at
            || cur.revision != row.revision
            || latest_clean_hook(tx, &cur)?.action_id != observed_clean_action_id
        {
            return Ok(ReopenOutcome::Superseded);
        }
        // Never reopen a `Cleaned` legacy PR alias while a canonical
        // sibling currently holds an active `Cleaning` claim.
        if cur.type_key == "pr" && super::pr_alias::has_skipped_v14_pr_collisions(tx)? {
            let canon_key = crate::dbio::pr_url_from_row_v14(&cur.locator_key, &cur.locator_json)
                .map_or_else(
                    || cur.locator_key.clone(),
                    |u| crate::types::pr_locator_key(&u),
                );
            if super::pr_alias::live_pr_aliases(tx, &canon_key)?
                .into_iter()
                .any(|other| other.id != cur.id && other.status == Status::Cleaning)
            {
                return Ok(ReopenOutcome::Superseded);
            }
        }
        let rule_label = cur.close.rule.as_deref().unwrap_or("hook");
        let reopen_reason = format!("reopened: auto-close ({rule_label}) did not hold");
        let needs_validation = if cur.is_pending_unverified_close() {
            cur.needs_validation
        } else {
            restored_needs_validation(tx, cur.id, prior_needs_validation)?
        };
        let (summary, detached) = match self.reopen_false_close_tx(
            tx,
            actor,
            &cur,
            &reopen_reason,
            reason,
            needs_validation,
            prior_validation_reason,
            now,
        ) {
            Ok(ok) => ok,
            Err(e) if e.code == ErrorCode::TargetMoved => {
                return Ok(ReopenOutcome::Skipped(SkippedReopen {
                    id: cur.id,
                    type_key: cur.type_key,
                    locator: display_locator(&cur.locator_key).to_owned(),
                    reason: e.message,
                }));
            }
            Err(e) => return Err(e),
        };
        let mut detail = json!({
            "false_close": true,
            "rule_code": cur.close.rule,
            "prior_status": cur.close.prior_status.map(Status::as_str),
            "restored_status": summary.status.as_str(),
            "restored_needs_validation": summary.needs_validation,
            "reason": reason,
        });
        if !detached.is_empty() {
            detail["detached_backup_objects"] =
                json!(detached.iter().map(ToString::to_string).collect::<Vec<_>>());
        }
        self.log(
            tx,
            actor,
            Action::ReconcileReopen,
            Some(cur.id),
            &detail,
            now,
        )?;
        Ok(ReopenOutcome::Reopened(ReopenedClose {
            id: cur.id,
            type_key: cur.type_key,
            locator: display_locator(&cur.locator_key).to_owned(),
            rule: cur.close.rule,
            restored_status: summary.status,
            reason: reason.to_owned(),
        }))
    }

    fn apply_open_reconcile_in_tx(
        &self,
        tx: &mut dyn crate::store::StoreTx,
        actor: &super::Actor,
        observed: &ObjectRow,
        new_status: Status,
        (reason, proof): (&str, Option<&Value>),
        now: &str,
    ) -> Result<Option<ReconciledOpen>, BrotError> {
        let Some(cur) = tx.object(observed.id)? else {
            return Ok(None);
        };
        // CAS guard: skip if the object was updated/re-registered while probes ran.
        if cur.status != observed.status
            || cur.updated_at != observed.updated_at
            || cur.status_checked_at != observed.status_checked_at
            || cur.revision != observed.revision
            || !is_reconcilable_open(cur.status)
            || cur.is_pending_unverified_close()
        {
            return Ok(None);
        }
        let prior = cur.status;
        // ADR-0001 §2.2 item 3: a non-PR pinned (`keep`) object verified absent
        // in Pass 2 records `absent(verified)` while keeping `intent = 'pinned'`
        // and `status = 'keep'` (never projecting `Status::Gone`).
        if cur.type_key != "pr" && cur.planes.intent == Intent::Pinned {
            let mut next_planes = cur.planes.clone();
            next_planes.intent = Intent::Pinned;
            next_planes.ledger_state = LedgerState::None;
            next_planes.observed_state = ObservedState::Absent;
            next_planes.observed_confidence = Some(ObservedConfidence::Verified);
            next_planes.observed_reason = Some(reason.to_owned());
            next_planes.observed_at = Some(now.to_owned());
            tx.set_status(
                cur.id,
                &StatusUpdate {
                    status: Status::Keep,
                    reason: cur.status_reason.clone(),
                    needs_validation: cur.needs_validation,
                    checked_at: now.to_owned(),
                    now: now.to_owned(),
                    planes: next_planes,
                },
            )?;
            let report_reason = format!("missing on disk (pinned keep preserved): {reason}");
            self.log(
                tx,
                actor,
                Action::Reconcile,
                Some(cur.id),
                &json!({
                    "direction": "pinned-missing",
                    "prior_status": prior.as_str(),
                    "new_status": Status::Keep.as_str(),
                    "bypass": false,
                    "reason": reason,
                }),
                now,
            )?;
            return Ok(Some(ReconciledOpen {
                id: cur.id,
                type_key: cur.type_key,
                locator: display_locator(&cur.locator_key).to_owned(),
                prior_status: prior,
                new_status: Status::Keep,
                bypass: false,
                missed_hook_candidate: false,
                reason: report_reason,
            }));
        }
        let open_blockers = tx
            .blockers(Some(cur.id))?
            .into_iter()
            .filter(|b| b.state == BlockerState::Open)
            .count();
        let bypass = prior == Status::Keep || open_blockers > 0;
        let missed_hook_candidate = matches!(
            cur.type_key.as_str(),
            "file" | "directory" | "worktree" | "branch" | "pr"
        );
        let status_reason = if bypass {
            format!("reconciled: {reason}; bypassed {}", prior.as_str())
        } else {
            format!("reconciled: {reason}")
        };
        let next_planes = ObjectPlanes {
            intent: Intent::Ephemeral,
            observed_state: ObservedState::Absent,
            observed_confidence: Some(ObservedConfidence::Verified),
            observed_fingerprint: cur.planes.observed_fingerprint.clone(),
            observed_reason: Some(reason.to_owned()),
            observed_at: Some(now.to_owned()),
            ledger_state: if new_status == Status::Cleaned {
                LedgerState::Disposed
            } else {
                LedgerState::None
            },
        };
        tx.set_status(
            cur.id,
            &StatusUpdate {
                status: new_status,
                reason: status_reason,
                needs_validation: false,
                checked_at: now.to_owned(),
                now: now.to_owned(),
                planes: next_planes,
            },
        )?;
        tx.set_close_metadata(
            cur.id,
            &CloseMetadata {
                verified: Some(CloseVerification::Verified),
                rule: None,
                prior_status: Some(prior),
                bypass,
            },
        )?;
        self.log(
            tx,
            actor,
            Action::Reconcile,
            Some(cur.id),
            &with_pr(
                json!({
                    "direction": "open-to-closed",
                    "prior_status": prior.as_str(),
                    "new_status": new_status.as_str(),
                    "bypass": bypass,
                    "open_blockers": open_blockers,
                    "missed_hook_candidate": missed_hook_candidate,
                    "reason": reason,
                }),
                proof,
            ),
            now,
        )?;
        Ok(Some(ReconciledOpen {
            id: cur.id,
            type_key: cur.type_key,
            locator: display_locator(&cur.locator_key).to_owned(),
            prior_status: prior,
            new_status,
            bypass,
            missed_hook_candidate,
            reason: reason.to_owned(),
        }))
    }
}

enum ReopenOutcome {
    Reopened(ReopenedClose),
    Skipped(SkippedReopen),
    Superseded,
}

/// Non-PR pinned (`keep`) rows already marked `observed = absent(verified)` are
/// skipped by Pass 2 until re-observed or unpinned (ADR-0001 §2.2 item 3).
fn is_pinned_non_pr_already_absent(o: &ObjectRow) -> bool {
    o.type_key != "pr"
        && o.planes.intent == Intent::Pinned
        && o.planes.observed_state == ObservedState::Absent
        && o.planes.observed_confidence == Some(ObservedConfidence::Verified)
}

fn restored_status_and_reason(
    prior: Option<Status>,
    open_blockers: usize,
    rule_label: &str,
) -> (Status, String) {
    let reopen_reason = format!("reopened: auto-close ({rule_label}) did not hold");
    let planes = ObjectPlanes {
        intent: if prior == Some(Status::Keep) {
            Intent::Pinned
        } else {
            Intent::Ephemeral
        },
        observed_state: ObservedState::Exists,
        observed_confidence: Some(ObservedConfidence::Verified),
        observed_fingerprint: None,
        observed_reason: Some(reopen_reason.clone()),
        observed_at: None,
        ledger_state: LedgerState::None,
    };
    derive_status(&StatusFacts {
        planes: &planes,
        current: Status::Active,
        current_reason: &reopen_reason,
        requested_reason: Some(&reopen_reason),
        open_blockers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{FakeForge, FakeFs, FakeGit, FakeGitRun, FixedClock};
    use crate::model::{BlockerKind, Harness, NewBlocker, NewObject, Source, StartSource};
    use crate::ports::{GitEnd, GitOutput, Ports};
    use crate::service::HostFacts;
    use crate::store::InMemoryStore;
    use crate::types::builtin_registry;

    fn test_host() -> HostFacts {
        HostFacts {
            hostname: "host-a".to_owned(),
            os_user: "dev".to_owned(),
            brot_version: "0.11.0".to_owned(),
        }
    }

    fn caller() -> Caller {
        Caller {
            session: None,
            source: Source::Human,
        }
    }

    #[test]
    fn pass1_verifies_confirmed_pr_once_and_reopens_false_close_preserving_keep_or_blockers() {
        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let forge = FakeForge::new();
        let now_str = "2026-12-19T12:00:00Z";
        let closed_at = "2026-12-19T11:50:00Z"; // 10m ago (inside 1m..24h window)
        let too_fresh = "2026-12-19T11:59:45Z"; // 15s ago (inside verify-after settle delay)
        let clock = FixedClock::new(now_str.parse().unwrap());
        let host = test_host();
        let types = builtin_registry();
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };

        let merged_url = "https://github.com/acme/web-app/pull/10";
        let open_url = "https://github.com/acme/web-app/pull/11";
        let fresh_url = "https://github.com/acme/web-app/pull/12";
        forge.pr(merged_url, PrState::Merged);
        forge.pr(open_url, PrState::Open);
        forge.pr(fresh_url, PrState::Merged);

        let (id_merged, id_open, id_fresh) = store::write(&store, |tx| {
            let sid = tx.insert_session(
                &Harness::Codex.slug(),
                "s1",
                StartSource::Startup,
                closed_at,
            )?;
            let mut insert_pr = |url: &str, ts: &str, prior: Status, bypass: bool| {
                let id = tx.insert_object(&NewObject {
                    type_key: "pr".to_owned(),
                    subtype: None,
                    locator_key: format!("pr:{url}"),
                    locator_json: json!({ "url": url }).to_string(),
                    status: Status::Cleaned,
                    needs_validation: false,
                    status_reason: "auto-closed by hook (X202)".to_owned(),
                    now: ts.to_owned(),
                    planes: ObjectPlanes::for_initial_status(Status::Cleaned, ts),
                })?;
                tx.insert_registration(id, Some(sid), Source::Hook, "hook:codex:gh-pr-create", ts)?;
                tx.set_close_metadata(
                    id,
                    &CloseMetadata {
                        verified: Some(CloseVerification::Unverified),
                        rule: Some("X202".to_owned()),
                        prior_status: Some(prior),
                        bypass,
                    },
                )?;
                Ok::<_, BrotError>(id)
            };
            let a = insert_pr(merged_url, closed_at, Status::Active, false)?;
            let b = insert_pr(open_url, closed_at, Status::Keep, true)?;
            let c = insert_pr(fresh_url, too_fresh, Status::Active, false)?;
            Ok((a, b, c))
        })
        .unwrap();

        let cfg = ReconcileConfig::default();

        // Background Pass 1 checks merged + open, defers too_fresh (<1m settle delay).
        let rep = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: None,
                    verify_only: true,
                    open_only: false,
                    older_than: None,
                    past_sla_only: false,
                    background: true,
                    config: &cfg,
                    forge: &forge,
                    git_run: None,
                    locks: None,
                },
            )
            .unwrap();
        assert_eq!(rep.verify_checked, 2);
        assert_eq!(rep.verified_closes.len(), 1);
        assert_eq!(rep.verified_closes[0].id, id_merged);
        assert_eq!(rep.reopened_closes.len(), 1);
        assert_eq!(rep.reopened_closes[0].id, id_open);
        assert_eq!(rep.reopened_closes[0].restored_status, Status::Keep);
        assert_eq!(rep.unverified_closes_remaining, 1);

        // Verify persisted DB state: `id_merged` is verified forever, `id_open` is restored to `Keep`.
        store::read(&store, |r| {
            let m = r.object(id_merged)?.unwrap();
            assert_eq!(m.status, Status::Cleaned);
            assert_eq!(m.close.verified, Some(CloseVerification::Verified));

            let o = r.object(id_open)?.unwrap();
            assert_eq!(o.status, Status::Keep);
            assert!(o.close.is_empty());
            let actions = r.actions(Some(id_open))?;
            assert!(actions.iter().any(|a| a.action == Action::ReconcileReopen));

            let f = r.object(id_fresh)?.unwrap();
            assert_eq!(f.close.verified, Some(CloseVerification::Unverified));
            Ok(())
        })
        .unwrap();

        // Second background run never re-checks `id_merged`!
        let rep2 = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: None,
                    verify_only: true,
                    open_only: false,
                    older_than: None,
                    past_sla_only: false,
                    background: true,
                    config: &cfg,
                    forge: &forge,
                    git_run: None,
                    locks: None,
                },
            )
            .unwrap();
        assert_eq!(rep2.verify_checked, 0);
        assert_eq!(rep2.network_checks_used, 0);
    }

    #[test]
    fn pass2_and_pass3_reconcile_vanished_items_respect_cap_and_report_per_type_slas() {
        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let forge = FakeForge::new();
        let git_run = FakeGitRun::new();

        let now_str = "2026-12-19T12:00:00Z";
        let old_ts = "2026-11-20T12:00:00Z"; // 29d old (past 14d global & 7d PR SLA)
        let mid_ts = "2026-12-10T12:00:00Z"; // 9d old (past 7d PR SLA, within 14d global)
        let clock = FixedClock::new(now_str.parse().unwrap());
        let host = test_host();
        let types = builtin_registry();
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };

        let alive_file = PathBuf::from("/Users/dev/outside/alive.txt");
        let gone_file = PathBuf::from("/Users/dev/outside/vanished.txt");
        let open_pr = "https://github.com/acme/web-app/pull/55";
        let merged_pr = "https://github.com/acme/web-app/pull/56";
        fs.file(&alive_file);
        forge.pr(open_pr, PrState::Open);
        forge.pr(merged_pr, PrState::Merged);

        // Configure remote-branch probe returning absent.
        git_run.on(
            &["remote"],
            GitOutput {
                end: GitEnd::Exit(0),
                stdout: b"https://github.com/acme/web-app.git\n".to_vec(),
                stderr: Vec::new(),
            },
        );
        git_run.on(
            &["ls-remote"],
            GitOutput {
                end: GitEnd::Exit(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
        );

        let (id_alive, id_gone, id_open_pr, id_merged_pr, id_remote_br) = store::write(&store, |tx| {
            let a = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: format!("file:{}", alive_file.display()),
                locator_json: json!({ "path": alive_file.display().to_string() }).to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "registered".to_owned(),
                now: old_ts.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            let g = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: format!("file:{}", gone_file.display()),
                locator_json: json!({ "path": gone_file.display().to_string() }).to_string(),
                status: Status::Blocked,
                needs_validation: false,
                status_reason: "blocked".to_owned(),
                now: old_ts.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            tx.insert_blocker(
                g,
                &NewBlocker {
                    kind: BlockerKind::Agent,
                    condition: None,
                    reference: None,
                    text: Some("hold".to_owned()),
                },
                None,
                old_ts,
            )?;
            let p1 = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: format!("pr:{open_pr}"),
                locator_json: json!({ "url": open_pr }).to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "registered".to_owned(),
                now: mid_ts.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            let p2 = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: format!("pr:{merged_pr}"),
                locator_json: json!({ "url": merged_pr }).to_string(),
                status: Status::Keep,
                needs_validation: false,
                status_reason: "keep".to_owned(),
                now: mid_ts.to_owned(),
                planes: ObjectPlanes::for_initial_status(Status::Keep, mid_ts),
            })?;
            let rb = tx.insert_object(&NewObject {
                type_key: "branch".to_owned(),
                subtype: None,
                locator_key: "branch:/repo/.git#refs/heads/feat/old@origin=https://github.com/acme/web-app.git".to_owned(),
                locator_json: json!({
                    "repo": "/repo/.git",
                    "ref": "refs/heads/feat/old",
                    "remote": "origin",
                    "url": "https://github.com/acme/web-app.git"
                })
                .to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "registered".to_owned(),
                now: old_ts.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            Ok((a, g, p1, p2, rb))
        })
        .unwrap();

        let mut cfg = ReconcileConfig::default();
        cfg.sla_by_type.insert(
            "pr".to_owned(),
            crate::config::SlaDuration::parse("7d").unwrap(),
        );

        // Dry-run previews everything without mutating SQLite.
        let dry = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: true,
                    network_override: Some(true),
                    verify_only: false,
                    open_only: false,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &forge,
                    git_run: Some(&git_run),
                    locks: None,
                },
            )
            .unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.reconciled_open.len(), 3);
        assert_eq!(dry.open_confirmed_alive, 2);
        assert_eq!(dry.past_sla, 2); // alive_file (29d > 14d) + open_pr (9d > 7d)!
        store::read(&store, |r| {
            assert_eq!(r.object(id_gone)?.unwrap().status, Status::Blocked);
            assert_eq!(r.object(id_merged_pr)?.unwrap().status, Status::Keep);
            assert!(r.meta_get(META_LAST_LOCAL_AT)?.is_none());
            Ok(())
        })
        .unwrap();

        // Real run commits reconciliation, bypass flags, and meta throttle stamps.
        let real = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(true),
                    verify_only: false,
                    open_only: false,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &forge,
                    git_run: Some(&git_run),
                    locks: None,
                },
            )
            .unwrap();
        assert_eq!(real.reconciled_open.len(), 3);
        assert_eq!(real.past_sla, 2);
        assert_eq!(real.bypasses_total, 2); // gone blocked file + merged keep PR

        store::read(&store, |r| {
            let alive = r.object(id_alive)?.unwrap();
            assert_eq!(alive.status, Status::Active);
            assert!(
                alive.status_checked_at.starts_with("2026-12-19T12:00:00."),
                "{}",
                alive.status_checked_at
            );
            let g = r.object(id_gone)?.unwrap();
            assert_eq!(g.status, Status::Gone);
            assert!(g.close.bypass);
            assert_eq!(g.close.prior_status, Some(Status::Blocked));
            let m = r.object(id_merged_pr)?.unwrap();
            assert_eq!(m.status, Status::Cleaned);
            assert!(m.close.bypass);
            assert_eq!(m.close.prior_status, Some(Status::Keep));
            assert_eq!(r.object(id_remote_br)?.unwrap().status, Status::Gone);
            assert_eq!(r.object(id_open_pr)?.unwrap().status, Status::Active);
            assert!(
                r.meta_get(META_LAST_LOCAL_AT)?
                    .is_some_and(|s| s.starts_with("2026-12-19T12:00:00."))
            );
            assert!(
                r.meta_get(META_LAST_NETWORK_AT)?
                    .is_some_and(|s| s.starts_with("2026-12-19T12:00:00."))
            );
            Ok(())
        })
        .unwrap();

        // Fast summary now reports `local_due = false` and `network_due = false` right after run!
        let sum = svc.reconcile_summary(&cfg).unwrap();
        assert!(!sum.local_due);
        assert!(!sum.network_due);
        assert_eq!(sum.past_sla, 2);
        assert_eq!(sum.bypasses, 2);

        // `evaluate_auto_reconcile` honors `Background`, `Notify`, `Off`, and `quiet`/`stderr_tty`.
        let mut full_cfg = crate::config::Config {
            reconcile: cfg.clone(),
            ..crate::config::Config::default()
        };
        full_cfg.reconcile.mode = crate::config::ReconcileMode::Notify;
        let opts = AutoReconcileEvalOptions {
            allow_background: true,
            allow_notify: true,
            quiet: false,
            stderr_tty: true,
        };
        match evaluate_auto_reconcile(&store, &clock, &full_cfg, opts) {
            AutoReconcileAction::Notify(line) => {
                assert!(line.contains("2 open objects past SLA"), "{line}");
            }
            other => panic!("expected Notify, got {other:?}"),
        }
        assert_eq!(
            evaluate_auto_reconcile(
                &store,
                &clock,
                &full_cfg,
                AutoReconcileEvalOptions {
                    quiet: true,
                    ..opts
                }
            ),
            AutoReconcileAction::None
        );
        full_cfg.reconcile.mode = crate::config::ReconcileMode::Off;
        assert_eq!(
            evaluate_auto_reconcile(&store, &clock, &full_cfg, opts),
            AutoReconcileAction::None
        );
    }

    #[test]
    fn max_network_checks_caps_probes_without_stamping_network_throttle() {
        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let forge = FakeForge::new();
        let now_str = "2026-12-19T12:00:00Z";
        let old_ts = "2026-11-01T12:00:00Z";
        let clock = FixedClock::new(now_str.parse().unwrap());
        let host = test_host();
        let types = builtin_registry();
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };

        for n in 1..=3 {
            let url = format!("https://github.com/acme/web-app/pull/{n}");
            forge.pr(&url, PrState::Merged);
            store::write(&store, |tx| {
                tx.insert_object(&NewObject {
                    type_key: "pr".to_owned(),
                    subtype: None,
                    locator_key: format!("pr:{url}"),
                    locator_json: json!({ "url": url }).to_string(),
                    status: Status::Active,
                    needs_validation: false,
                    status_reason: "registered".to_owned(),
                    now: old_ts.to_owned(),
                    planes: ObjectPlanes::ephemeral_unknown(),
                })?;
                Ok(())
            })
            .unwrap();
        }

        let cfg = ReconcileConfig {
            max_network_checks: 2,
            ..ReconcileConfig::default()
        };
        let rep = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(true),
                    verify_only: false,
                    open_only: false,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &forge,
                    git_run: None,
                    locks: None,
                },
            )
            .unwrap();
        assert_eq!(rep.network_checks_used, 2);
        assert!(rep.network_cap_reached);
        assert_eq!(rep.reconciled_open.len(), 2);
        assert_eq!(rep.open_skipped, 1);
        store::read(&store, |r| {
            assert!(
                r.meta_get(META_LAST_NETWORK_AT)?.is_none(),
                "capped run must not stamp network throttle so remaining items get checked later"
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn false_close_reopen_restores_needs_validation_and_blocked_reason_and_ignores_notes_for_window()
     {
        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let forge = FakeForge::new();
        let now_str = "2026-12-19T12:00:00Z";
        let clock = FixedClock::new(now_str.parse().unwrap());
        let host = test_host();
        let types = builtin_registry();
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };

        let url_reopen = "https://github.com/acme/web-app/pull/201";
        let url_expired_with_note = "https://github.com/acme/web-app/pull/202";
        forge.pr(url_reopen, PrState::Open);
        forge.pr(url_expired_with_note, PrState::Open);

        let (id_reopen, id_note) = store::write(&store, |tx| {
            let sid = tx.insert_session(
                &Harness::ClaudeCode.slug(),
                "s-val",
                StartSource::Startup,
                "2026-12-19T10:00:00Z",
            )?;
            // 1. Hook-registered PR (`needs_validation = true`) with open blocker, auto-closed `X202`.
            let id1 = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: format!("pr:{url_reopen}"),
                locator_json: json!({ "url": url_reopen }).to_string(),
                status: Status::Blocked,
                needs_validation: true,
                status_reason: "1 open blocker".to_owned(),
                now: "2026-12-19T10:00:00Z".to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            tx.insert_registration(
                id1,
                Some(sid),
                Source::Hook,
                "hook:gh-pr",
                "2026-12-19T10:00:00Z",
            )?;
            tx.insert_blocker(
                id1,
                &NewBlocker {
                    kind: BlockerKind::Agent,
                    condition: None,
                    reference: None,
                    text: Some("wait for QA".to_owned()),
                },
                Some(sid),
                "2026-12-19T10:00:00Z",
            )?;
            tx.set_status(
                id1,
                &StatusUpdate {
                    status: Status::Cleaned,
                    reason: "auto-closed by hook (X202)".to_owned(),
                    needs_validation: false,
                    checked_at: "2026-12-19T11:30:00Z".to_owned(),
                    now: "2026-12-19T11:30:00Z".to_owned(),
                    planes: ObjectPlanes::for_initial_status(
                        Status::Cleaned,
                        "2026-12-19T11:30:00Z",
                    ),
                },
            )?;
            tx.set_close_metadata(
                id1,
                &CloseMetadata {
                    verified: Some(CloseVerification::Unverified),
                    rule: Some("X202".to_owned()),
                    prior_status: Some(Status::Blocked),
                    bypass: true,
                },
            )?;
            svc.log(
                tx,
                &super::super::Actor {
                    session: Some((sid, Harness::ClaudeCode.slug())),
                    source: Source::Hook,
                },
                Action::CleanHook,
                Some(id1),
                &json!({ "rule_code": "X202", "prior_needs_validation": true }),
                "2026-12-19T11:30:00Z",
            )?;

            // 2. Old unverified close (48h ago, outside 24h window) whose `updated_at` was
            //    bumped recently by a note: must NOT become due again in background mode.
            let id2 = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: format!("pr:{url_expired_with_note}"),
                locator_json: json!({ "url": url_expired_with_note }).to_string(),
                status: Status::Cleaned,
                needs_validation: false,
                status_reason: "auto-closed by hook (X201)".to_owned(),
                now: "2026-12-17T10:00:00Z".to_owned(),
                planes: ObjectPlanes::for_initial_status(Status::Cleaned, "2026-12-17T10:00:00Z"),
            })?;
            tx.set_close_metadata(
                id2,
                &CloseMetadata {
                    verified: Some(CloseVerification::Unverified),
                    rule: Some("X201".to_owned()),
                    prior_status: Some(Status::Active),
                    bypass: false,
                },
            )?;
            svc.log(
                tx,
                &super::super::Actor {
                    session: Some((sid, Harness::ClaudeCode.slug())),
                    source: Source::Hook,
                },
                Action::CleanHook,
                Some(id2),
                &json!({ "rule_code": "X201", "prior_needs_validation": false }),
                "2026-12-17T10:00:00Z",
            )?;
            // Simulate a recent note bumping `updated_at` to 5 minutes ago.
            tx.set_status(
                id2,
                &StatusUpdate {
                    status: Status::Cleaned,
                    reason: "auto-closed by hook (X201)".to_owned(),
                    needs_validation: false,
                    checked_at: "2026-12-17T10:00:00Z".to_owned(),
                    now: "2026-12-19T11:55:00Z".to_owned(),
                    planes: ObjectPlanes::for_initial_status(
                        Status::Cleaned,
                        "2026-12-19T11:55:00Z",
                    ),
                },
            )?;
            Ok((id1, id2))
        })
        .unwrap();

        let cfg = ReconcileConfig::default();
        let sum = svc.reconcile_summary(&cfg).unwrap();
        assert_eq!(sum.unverified_closes, 2);
        assert_eq!(
            sum.due_unverified_closes, 1,
            "note bump must not re-open expired verify-window"
        );

        let rep = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(true),
                    verify_only: true,
                    open_only: false,
                    older_than: None,
                    past_sla_only: false,
                    background: true,
                    config: &cfg,
                    forge: &forge,
                    git_run: None,
                    locks: None,
                },
            )
            .unwrap();
        assert_eq!(rep.reopened_closes.len(), 1);
        assert_eq!(rep.reopened_closes[0].id, id_reopen);

        store::read(&store, |r| {
            let o1 = r.object(id_reopen)?.unwrap();
            assert_eq!(o1.status, Status::Blocked);
            assert!(
                o1.needs_validation,
                "false-close reopen must restore mandatory needs_validation"
            );
            assert_eq!(
                o1.status_reason, "1 open blocker",
                "blocked status reason must follow derive_status"
            );
            let o2 = r.object(id_note)?.unwrap();
            assert_eq!(o2.status, Status::Cleaned);
            assert_eq!(o2.close.verified, Some(CloseVerification::Unverified));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn local_branch_with_at_sign_and_unreachable_pr_backoff_prevent_misclassification_and_starvation()
     {
        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let forge = FakeForge::new();
        let now_str = "2026-12-19T12:00:00Z";
        let old_ts = "2026-11-01T12:00:00Z";
        let clock = FixedClock::new(now_str.parse().unwrap());
        let host = test_host();
        let types = builtin_registry();
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };

        // 1. Local branch whose name contains `@` must NOT be classified as a remote branch.
        let local_at_id = store::write(&store, |tx| {
            tx.insert_object(&NewObject {
                type_key: "branch".to_owned(),
                subtype: None,
                locator_key: "branch:/Users/dev/repo#refs/heads/feature@v2".to_owned(),
                locator_json: json!({
                    "repo": "/Users/dev/repo",
                    "ref": "refs/heads/feature@v2"
                })
                .to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "registered".to_owned(),
                now: old_ts.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })
        })
        .unwrap();
        store::read(&store, |r| {
            let row = r.object(local_at_id)?.unwrap();
            assert!(!is_remote_branch_row(&row));
            assert!(!object_needs_network(&row));
            Ok(())
        })
        .unwrap();

        // 2. Lowest-ID PR is unreachable (`Err`); second PR is merged. With `max_network_checks = 1`,
        //    run 1 backs off PR 1 and suppresses background re-spawn for PR 1; run 2 rotates to PR 2!
        let url_bad = "https://github.com/acme/web-app/pull/301";
        let url_ok = "https://github.com/acme/web-app/pull/302";
        // `FakeForge` returns Err for unknown PRs (`url_bad` not registered); register `url_ok` as Merged.
        forge.pr(url_ok, PrState::Merged);
        let (bad_id, ok_id) = store::write(&store, |tx| {
            let id1 = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: format!("pr:{url_bad}"),
                locator_json: json!({ "url": url_bad }).to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "registered".to_owned(),
                now: old_ts.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            let id2 = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: format!("pr:{url_ok}"),
                locator_json: json!({ "url": url_ok }).to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "registered".to_owned(),
                now: old_ts.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            Ok((id1, id2))
        })
        .unwrap();

        let cfg = ReconcileConfig {
            max_network_checks: 1,
            ..ReconcileConfig::default()
        };
        let r1 = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(true),
                    verify_only: false,
                    open_only: true,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &forge,
                    git_run: None,
                    locks: None,
                },
            )
            .unwrap();
        assert_eq!(r1.network_checks_used, 1);
        assert!(r1.network_cap_reached);
        assert!(r1.reconciled_open.is_empty());

        // Run 2 rotates past backed-off `bad_id` and reconciles `ok_id`!
        let r2 = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(true),
                    verify_only: false,
                    open_only: true,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &forge,
                    git_run: None,
                    locks: None,
                },
            )
            .unwrap();
        assert_eq!(r2.reconciled_open.len(), 1);
        assert_eq!(r2.reconciled_open[0].id, ok_id);
        // Now only `bad_id` remains open and it is in backoff, so `network_due` is false (no spawn storm).
        let sum = svc.reconcile_summary(&cfg).unwrap();
        assert!(
            !sum.network_due,
            "backed-off PR must not trigger spawn loop"
        );
        let _ = bad_id;
    }

    #[test]
    fn cas_guards_skip_stale_pass1_and_pass2_observations_after_concurrent_mutations() {
        struct RacingForge<'a> {
            store: &'a InMemoryStore,
            fs: &'a FakeFs,
            file_id: ObjectId,
            pr_id: ObjectId,
            file_path: PathBuf,
            fired: std::sync::atomic::AtomicBool,
        }
        impl ForgePort for RacingForge<'_> {
            fn pr_state(&self, _url: &str) -> std::io::Result<PrState> {
                if !self.fired.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    // Simulate concurrent recreation + re-registration of `file_id`,
                    // AND a newer re-close of `pr_id` while the forge query is in flight!
                    self.fs.file(&self.file_path);
                    store::write(self.store, |tx| {
                        tx.set_status(
                            self.file_id,
                            &StatusUpdate {
                                status: Status::Active,
                                reason: "re-registered".to_owned(),
                                needs_validation: false,
                                checked_at: "2026-12-19T12:00:05Z".to_owned(),
                                now: "2026-12-19T12:00:05Z".to_owned(),
                                planes: ObjectPlanes::ephemeral_unknown(),
                            },
                        )?;
                        tx.set_status(
                            self.pr_id,
                            &StatusUpdate {
                                status: Status::Cleaned,
                                reason: "auto-closed by hook (X202) second close".to_owned(),
                                needs_validation: false,
                                checked_at: "2026-12-19T12:00:05Z".to_owned(),
                                now: "2026-12-19T12:00:05Z".to_owned(),
                                planes: ObjectPlanes::for_initial_status(
                                    Status::Cleaned,
                                    "2026-12-19T12:00:05Z",
                                ),
                            },
                        )?;
                        Ok(())
                    })
                    .unwrap();
                }
                // Return Open for the first (now-stale) PR probe!
                Ok(PrState::Open)
            }
        }

        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let locks = crate::fakes::FakeLocks::new();
        let now_str = "2026-12-19T12:00:00Z";
        let old_ts = "2026-11-01T12:00:00Z";
        let clock = FixedClock::new(now_str.parse().unwrap());
        let host = test_host();
        let types = builtin_registry();
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };

        let file_path = PathBuf::from("/Users/dev/outside/raced.txt");
        let pr_url = "https://github.com/acme/web-app/pull/401";
        let (file_id, pr_id) = store::write(&store, |tx| {
            // File starts absent on disk, will be recreated & re-registered mid-reconcile.
            let fid = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: format!("file:{}", file_path.display()),
                locator_json: json!({ "path": file_path.display().to_string() }).to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "registered".to_owned(),
                now: old_ts.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            // PR starts as unverified close #1; concurrent write supersedes it mid-probe.
            let pid = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: format!("pr:{pr_url}"),
                locator_json: json!({ "url": pr_url }).to_string(),
                status: Status::Cleaned,
                needs_validation: false,
                status_reason: "auto-closed by hook (X202)".to_owned(),
                now: "2026-12-19T11:30:00Z".to_owned(),
                planes: ObjectPlanes::for_initial_status(Status::Cleaned, "2026-12-19T11:30:00Z"),
            })?;
            tx.set_close_metadata(
                pid,
                &CloseMetadata {
                    verified: Some(CloseVerification::Unverified),
                    rule: Some("X202".to_owned()),
                    prior_status: Some(Status::Active),
                    bypass: false,
                },
            )?;
            Ok((fid, pid))
        })
        .unwrap();

        let forge = RacingForge {
            store: &store,
            fs: &fs,
            file_id,
            pr_id,
            file_path,
            fired: std::sync::atomic::AtomicBool::new(false),
        };
        let cfg = ReconcileConfig::default();
        let rep = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(true),
                    verify_only: false,
                    open_only: false,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &forge,
                    git_run: None,
                    locks: Some(&locks),
                },
            )
            .unwrap();
        assert!(
            rep.reopened_closes.is_empty(),
            "stale Pass 1 probe must NOT reopen superseded close"
        );
        assert!(
            rep.reconciled_open.is_empty(),
            "stale Pass 2 local probe must NOT mark re-registered/recreated file gone"
        );
        store::read(&store, |r| {
            assert_eq!(r.object(file_id)?.unwrap().status, Status::Active);
            assert_eq!(r.object(pr_id)?.unwrap().status, Status::Cleaned);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn pr71_review_regressions_verified_url_backoff_merge_and_deferred_local_guards() {
        use crate::fakes::{FakeFs, FakeGit, FakeGitRun, FakeLocks};
        use crate::model::{NewObject, ObjectCommands, Status};
        use crate::ports::{
            Clock, ForgePort, GitEnd, GitOutput, LockMode, LockName, LockPort, PrState,
        };
        use crate::store::{self, InMemoryStore};
        use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

        // Stepping clock so probe failures record their own timestamp (T4).
        struct StepClock(AtomicI64);
        impl Clock for StepClock {
            fn now(&self) -> jiff::Timestamp {
                let s = self.0.fetch_add(120, Ordering::SeqCst);
                jiff::Timestamp::from_second(s).unwrap()
            }
        }

        // Forge that expires mid-flight on PR 101 to verify T3 (record backoff on expired probe)
        // and also exercises T5 (concurrent backoff map merge).
        struct ExpiringForge<'a> {
            store: &'a InMemoryStore,
            other_id: ObjectId,
            expired: AtomicBool,
        }
        impl ForgePort for ExpiringForge<'_> {
            fn pr_state(&self, _url: &str) -> std::io::Result<PrState> {
                // Simulate a concurrent session writing a failure for `other_id` before we commit.
                store::write(self.store, |tx| {
                    tx.meta_set(
                        META_PROBE_BACKOFF,
                        &format!(r#"{{"{}":"2026-12-19T12:00:05Z"}}"#, self.other_id.0),
                    )
                })
                .unwrap();
                self.expired.store(true, Ordering::SeqCst);
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "watchdog expired",
                ))
            }
            fn expired(&self) -> bool {
                self.expired.load(Ordering::SeqCst)
            }
        }

        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let git_run = FakeGitRun::default();
        let locks = FakeLocks::default();
        let base_ts: jiff::Timestamp = "2026-12-19T12:00:00Z".parse().unwrap();
        let clock = StepClock(AtomicI64::new(base_ts.as_second()));
        let host = HostFacts {
            hostname: "host-a".to_owned(),
            os_user: "dev".to_owned(),
            brot_version: "0.11.0".to_owned(),
        };
        let types = builtin_registry();
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };

        // 1. T2: `probe_network` must pass the resolved verified URL to `git ls-remote`,
        //    never the mutable remote name `origin`, and never leak credentials in reason.
        git_run.on(
            &["remote", "get-url", "--", "origin"],
            GitOutput {
                end: GitEnd::Exit(0),
                stdout: b"https://tok:secret@github.com/acme/web-app.git\n".to_vec(),
                stderr: Vec::new(),
            },
        );
        git_run.on(
            &[
                "ls-remote",
                "--heads",
                "--",
                "https://tok:secret@github.com/acme/web-app.git",
                "refs/heads/feat/gone",
            ],
            GitOutput {
                end: GitEnd::Exit(0),
                stdout: Vec::new(),
                stderr: Vec::new(),
            },
        );
        let rb_row = ObjectRow {
            id: ObjectId(900),
            type_key: "branch".to_owned(),
            subtype: None,
            locator_key:
                "branch:/repo/.git#refs/heads/feat/gone@origin=https://github.com/acme/web-app.git"
                    .to_owned(),
            locator_json: json!({
                "repo": "/repo/.git",
                "remote": "origin",
                "ref": "refs/heads/feat/gone",
                "url": "https://github.com/acme/web-app.git"
            })
            .to_string(),
            status: Status::Active,
            orphaned: false,
            needs_validation: false,
            status_checked_at: "2026-12-18T00:00:00Z".to_owned(),
            status_reason: "test".to_owned(),
            created_at: "2026-12-18T00:00:00Z".to_owned(),
            updated_at: "2026-12-18T00:00:00Z".to_owned(),
            commands: ObjectCommands::default(),
            close: CloseMetadata::NONE,
            revision: 0,
            lifetime: 0,
            provenance: crate::model::ObjectProvenance::NONE,
            planes: ObjectPlanes::ephemeral_unknown(),
        };
        let noop_forge = crate::fakes::FakeForge::default();
        match probe_network(&rb_row, &noop_forge, Some(&git_run), &mut BTreeMap::new()) {
            ProbeOutcome::Absent(reason) => {
                assert!(
                    !reason.contains("secret") && reason.contains("origin"),
                    "reason must name remote without leaking credentials: {reason}"
                );
            }
            other => panic!("expected Absent using verified URL, got {other:?}"),
        }

        // 2. T3 + T4 + T5: in-flight network failure cut by watchdog records backoff
        //    at probe failure time (later than run start) and merges with concurrent entries.
        let (pr_id, other_id) = store::write(&store, |tx| {
            let pr_id = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: "pr:https://github.com/acme/app/pull/101".to_owned(),
                locator_json: json!({ "url": "https://github.com/acme/app/pull/101" }).to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "test".to_owned(),
                now: "2026-12-18T00:00:00Z".to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            let other_id = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: "pr:https://github.com/acme/app/pull/102".to_owned(),
                locator_json: json!({ "url": "https://github.com/acme/app/pull/102" }).to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "test".to_owned(),
                now: "2026-12-18T00:00:00Z".to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            Ok((pr_id, other_id))
        })
        .unwrap();

        let forge = ExpiringForge {
            store: &store,
            other_id,
            expired: AtomicBool::new(false),
        };
        let cfg = ReconcileConfig::default();
        let rep = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(true),
                    verify_only: false,
                    open_only: true,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &forge,
                    git_run: None,
                    locks: Some(&locks),
                },
            )
            .unwrap();
        assert!(rep.deadline_expired);
        store::read(&store, |r| {
            let map = load_backoff(r);
            assert!(
                map.contains_key(&other_id.0),
                "concurrent backoff entry for other_id must be preserved: {map:?}"
            );
            let pr_ts = map
                .get(&pr_id.0)
                .expect("watchdog-cut in-flight network probe must record backoff");
            assert!(
                pr_ts.as_str() > "2026-12-19T12:00:00Z",
                "backoff timestamp must reflect failure clock time, not run start: {pr_ts}"
            );
            Ok(())
        })
        .unwrap();

        // 3. T6 + T7: isolated local store with one missing file (parent `/tmp` exists).
        fs.dir("/tmp");
        let local_store = InMemoryStore::new();
        let local_svc = Services {
            store: &local_store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        let locked_file_id = store::write(&local_store, |tx| {
            tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/tmp/busy-lock.txt".to_owned(),
                locator_json: json!({ "path": "/tmp/busy-lock.txt" }).to_string(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "test".to_owned(),
                now: "2026-12-18T00:00:00Z".to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })
        })
        .unwrap();

        // 3a. T6: busy object lock on deferred local item must NOT stamp `META_LAST_LOCAL_AT`.
        let _busy = locks
            .try_lock(LockName::Object(locked_file_id), LockMode::Exclusive)
            .unwrap()
            .expect("hold object lock");
        let rep_busy = local_svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(false),
                    verify_only: false,
                    open_only: true,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &noop_forge,
                    git_run: None,
                    locks: Some(&locks),
                },
            )
            .unwrap();
        assert!(rep_busy.reconciled_open.is_empty());
        assert!(rep_busy.open_skipped >= 1);
        store::read(&local_store, |r| {
            assert!(
                r.meta_get(META_LAST_LOCAL_AT)?.is_none(),
                "busy deferred local lock must not stamp META_LAST_LOCAL_AT"
            );
            Ok(())
        })
        .unwrap();

        // 3b. T7: watchdog expiry right before deferred local reprobe skips commit,
        //     sets `deadline_expired = true`, and does NOT stamp `META_LAST_LOCAL_AT`.
        struct ExpireOnDeferredForge(AtomicI64);
        impl ForgePort for ExpireOnDeferredForge {
            fn pr_state(&self, _url: &str) -> std::io::Result<PrState> {
                Ok(PrState::Open)
            }
            fn expired(&self) -> bool {
                // Pass 2 calls `expired()` twice for the single local object (before & after probe);
                // flip expired on the 3rd call (inside the deferred_local loop).
                self.0.fetch_add(1, Ordering::SeqCst) >= 2
            }
        }
        drop(_busy);
        let exp_def_forge = ExpireOnDeferredForge(AtomicI64::new(0));
        let rep_exp_def = local_svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(false),
                    verify_only: false,
                    open_only: true,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &exp_def_forge,
                    git_run: None,
                    locks: Some(&locks),
                },
            )
            .unwrap();
        assert!(
            rep_exp_def.deadline_expired,
            "expiry inside deferred_local must set deadline_expired"
        );
        assert!(
            rep_exp_def.reconciled_open.is_empty(),
            "expired deferred_local must not commit gone"
        );
        store::read(&local_store, |r| {
            assert!(
                r.meta_get(META_LAST_LOCAL_AT)?.is_none(),
                "expired deferred_local must not stamp META_LAST_LOCAL_AT"
            );
            Ok(())
        })
        .unwrap();

        // Once unlocked and unexpired, local reconcile completes and stamps `META_LAST_LOCAL_AT`.
        let rep_done = local_svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(false),
                    verify_only: false,
                    open_only: true,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &noop_forge,
                    git_run: None,
                    locks: Some(&locks),
                },
            )
            .unwrap();
        assert_eq!(rep_done.reconciled_open.len(), 1);
        store::read(&local_store, |r| {
            assert!(
                r.meta_get(META_LAST_LOCAL_AT)?.is_some(),
                "completed deferred local scan must stamp META_LAST_LOCAL_AT"
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn v16_reconcile_false_close_skips_reopen_when_live_sibling_owns_locator() {
        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let types = builtin_registry();
        let clock = FixedClock::new("2026-12-20T00:00:00Z".parse().unwrap());
        let host = test_host();
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        let url = "https://github.com/o/r/pull/99";
        let key = format!("pr:{url}");
        let json_loc = format!(r#"{{"url":"{url}"}}"#);
        let now = "2026-12-20T00:00:00Z";

        let (hist_id, live_id) = store::write(&store, |tx| {
            let hist = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: key.clone(),
                locator_json: json_loc.clone(),
                status: Status::Cleaned,
                status_reason: "auto-closed by hook (X201)".to_owned(),
                needs_validation: false,
                now: now.to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Absent,
                    observed_confidence: Some(ObservedConfidence::Unverified),
                    observed_fingerprint: None,
                    observed_reason: Some("auto-closed by hook (X201)".to_owned()),
                    observed_at: Some(now.to_owned()),
                    ledger_state: LedgerState::Disposed,
                },
            })?;
            tx.set_close_metadata(
                hist,
                &CloseMetadata {
                    verified: Some(CloseVerification::Unverified),
                    rule: Some("X201".to_owned()),
                    prior_status: Some(Status::Active),
                    bypass: false,
                },
            )?;
            let live = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: key.clone(),
                locator_json: json_loc.clone(),
                status: Status::Active,
                status_reason: "registered".to_owned(),
                needs_validation: false,
                now: now.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            Ok((hist, live))
        })
        .unwrap();

        let forge = FakeForge::new();
        forge.pr(url, PrState::Open);
        let cfg = ReconcileConfig {
            network: true,
            ..Default::default()
        };
        let rep = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(true),
                    verify_only: true,
                    open_only: false,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &forge,
                    git_run: None,
                    locks: None,
                },
            )
            .expect("reconcile must skip superseded false-close instead of colliding on unique live locator");
        assert!(rep.reopened_closes.is_empty());
        assert_eq!(rep.reopen_skipped.len(), 1);
        assert_eq!(rep.verify_skipped, 1);
        assert_eq!(rep.reopen_skipped[0].id, hist_id);
        assert!(
            rep.reopen_skipped[0].reason.contains(&live_id.to_string()),
            "skipped reopen must name occupying live object: {:?}",
            rep.reopen_skipped[0]
        );
        let hist_after = store::read(&store, |r| r.object(hist_id)).unwrap().unwrap();
        assert_eq!(hist_after.status, Status::Cleaned);
        let live_after = store::read(&store, |r| r.object(live_id)).unwrap().unwrap();
        assert_eq!(live_after.status, Status::Active);
    }

    /// ADR-0001 §2.2 items 2 & 4: offline `mark-cleaned` on a verifiable pending
    /// unverified PR close disposes while keeping `close_verified = unverified`
    /// and `Unknown`, keeping `object-cleaned` blockers blocked; online
    /// `reconcile --verify-only` confirms absence and unblocks dependents.
    #[test]
    fn l1b_offline_mark_cleaned_then_online_reconcile_verifies_and_unblocks() {
        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let types = builtin_registry();
        let now = "2026-12-20T00:00:00Z";
        let clock = FixedClock::new(now.parse().unwrap());
        let host = test_host();
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        let url = "https://github.com/o/r/pull/401";
        let key = format!("pr:{url}");
        let loc_json = format!(r#"{{"url":"{url}"}}"#);

        let pr_id = store::write(&store, |tx| {
            let id = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: key.clone(),
                locator_json: loc_json.clone(),
                status: Status::Active,
                status_reason: "auto-closed by hook (X201)".to_owned(),
                needs_validation: false,
                now: now.to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Absent,
                    observed_confidence: Some(ObservedConfidence::Unverified),
                    observed_fingerprint: None,
                    observed_reason: Some("auto-closed by hook (X201)".to_owned()),
                    observed_at: Some(now.to_owned()),
                    ledger_state: LedgerState::None,
                },
            })?;
            tx.set_close_metadata(
                id,
                &CloseMetadata {
                    verified: Some(CloseVerification::Unverified),
                    rule: Some("X201".to_owned()),
                    prior_status: Some(Status::Active),
                    bypass: false,
                },
            )?;
            Ok(id)
        })
        .unwrap();

        // Offline `mark-cleaned` -> Disposed + preserved Unverified + Unknown.
        let mc = svc
            .object_mark_cleaned(
                &caller(),
                pr_id,
                None,
                crate::service::Checks::Skip("offline"),
            )
            .unwrap();
        assert_eq!(mc.verified, crate::service::Verified::Unverifiable);
        let mid = store::read(&store, |r| r.object(pr_id)).unwrap().unwrap();
        assert_eq!(mid.status, Status::Cleaned);
        assert_eq!(mid.planes.ledger_state, LedgerState::Disposed);
        assert_eq!(mid.planes.observed_state, ObservedState::Unknown);
        assert_eq!(mid.close.verified, Some(CloseVerification::Unverified));
        assert!(mid.needs_close_verification());
        let blocked = store::read(&store, |r| {
            crate::service::evaluate::object_cleaned(r, Some(&pr_id.to_string()))
        })
        .unwrap();
        assert!(matches!(blocked, crate::types::Tri::FalseBecause(_)));

        // Online `reconcile --verify-only` confirms closed -> unblocks dependents!
        let forge = FakeForge::new();
        forge.pr(url, PrState::Closed);
        let cfg = ReconcileConfig {
            network: true,
            ..Default::default()
        };
        let rep = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(true),
                    verify_only: true,
                    open_only: false,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &forge,
                    git_run: None,
                    locks: None,
                },
            )
            .unwrap();
        assert_eq!(rep.verified_closes.len(), 1);
        assert_eq!(rep.verified_closes[0].id, pr_id);
        let done = store::read(&store, |r| r.object(pr_id)).unwrap().unwrap();
        assert_eq!(done.status, Status::Cleaned);
        assert_eq!(done.planes.ledger_state, LedgerState::Disposed);
        assert_eq!(done.planes.observed_state, ObservedState::Absent);
        assert_eq!(
            done.planes.observed_confidence,
            Some(ObservedConfidence::Verified)
        );
        assert_eq!(done.close.verified, Some(CloseVerification::Verified));
        assert!(!done.needs_close_verification());
        let unblocked = store::read(&store, |r| {
            crate::service::evaluate::object_cleaned(r, Some(&pr_id.to_string()))
        })
        .unwrap();
        assert_eq!(unblocked, crate::types::Tri::True);
    }

    /// ADR-0001 §2.2 item 2: false-close `exists` reopen on a `Disposed` row
    /// under `LockName::Object(id)` restores `keep` pin, detaches held
    /// `backup_refs` onto dedicated historical `disposed` `ObjectId`s (clearing
    /// `quarantine_item_id = NULL` and logging `backup_ref_detached = true`),
    /// and skips locked or locator-occupied siblings in the same batch without
    /// aborting.
    #[test]
    fn l1b_false_close_reopen_restores_keep_detaches_backups_and_skips_locked_or_occupied() {
        use crate::fakes::FakeLocks;
        use crate::model::{BackupRefState, NewBackupRef};
        use crate::ports::{LockMode, LockName, LockPort};

        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let locks = FakeLocks::new();
        let types = builtin_registry();
        let now = "2026-12-20T00:00:00Z";
        let clock = FixedClock::new(now.parse().unwrap());
        let host = test_host();
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        let url_ok = "https://github.com/o/r/pull/501";
        let url_locked = "https://github.com/o/r/pull/502";
        let url_occupied = "https://github.com/o/r/pull/503";

        let (ok_id, locked_id, occ_hist_id, occ_live_id, bref_id) = store::write(&store, |tx| {
            let mk_disposed = |tx: &mut dyn crate::store::StoreTx,
                               url: &str,
                               prior: Status|
             -> crate::store::StoreResult<ObjectId> {
                let id = tx.insert_object(&NewObject {
                    type_key: "pr".to_owned(),
                    subtype: None,
                    locator_key: format!("pr:{url}"),
                    locator_json: format!(r#"{{"url":"{url}"}}"#),
                    status: Status::Cleaned,
                    status_reason: "auto-closed by hook (X201)".to_owned(),
                    needs_validation: false,
                    now: now.to_owned(),
                    planes: ObjectPlanes {
                        intent: Intent::Ephemeral,
                        observed_state: ObservedState::Absent,
                        observed_confidence: Some(ObservedConfidence::Unverified),
                        observed_fingerprint: None,
                        observed_reason: Some("auto-closed by hook (X201)".to_owned()),
                        observed_at: Some(now.to_owned()),
                        ledger_state: LedgerState::Disposed,
                    },
                })?;
                tx.set_close_metadata(
                    id,
                    &CloseMetadata {
                        verified: Some(CloseVerification::Unverified),
                        rule: Some("X201".to_owned()),
                        prior_status: Some(prior),
                        bypass: prior == Status::Keep,
                    },
                )?;
                Ok(id)
            };
            let ok_id = mk_disposed(tx, url_ok, Status::Keep)?;
            let bref_id = tx.insert_backup_ref(&NewBackupRef {
                object_id: ok_id,
                quarantine_item_id: None,
                repo_common_dir: "/r/.git".to_owned(),
                ref_name: "refs/brot/backup/1/1".to_owned(),
                sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
                now: now.to_owned(),
            })?;
            let locked_id = mk_disposed(tx, url_locked, Status::Active)?;
            let occ_hist_id = mk_disposed(tx, url_occupied, Status::Active)?;
            let occ_live_id = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: format!("pr:{url_occupied}"),
                locator_json: format!(r#"{{"url":"{url_occupied}"}}"#),
                status: Status::Active,
                status_reason: "registered".to_owned(),
                needs_validation: false,
                now: now.to_owned(),
                planes: ObjectPlanes::ephemeral_unknown(),
            })?;
            Ok((ok_id, locked_id, occ_hist_id, occ_live_id, bref_id))
        })
        .unwrap();

        let _held_lock = locks
            .try_lock(LockName::Object(locked_id), LockMode::Exclusive)
            .unwrap()
            .expect("acquire lock on locked_id");
        let forge = FakeForge::new();
        forge.pr(url_ok, PrState::Open);
        forge.pr(url_locked, PrState::Open);
        forge.pr(url_occupied, PrState::Open);
        let cfg = ReconcileConfig {
            network: true,
            ..Default::default()
        };
        let rep = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(true),
                    verify_only: true,
                    open_only: false,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &forge,
                    git_run: None,
                    locks: Some(&locks),
                },
            )
            .unwrap();

        // Row 1 reopened with Keep pin restored and backup_ref detached onto historical disposed ObjectId!
        assert_eq!(rep.reopened_closes.len(), 1);
        assert_eq!(rep.reopened_closes[0].id, ok_id);
        assert_eq!(rep.reopened_closes[0].restored_status, Status::Keep);
        // Rows 2 & 3 skipped in reopen_skipped without aborting the batch!
        assert_eq!(rep.reopen_skipped.len(), 2, "{:?}", rep.reopen_skipped);
        assert!(rep.reopen_skipped.iter().any(|s| s.id == locked_id));
        assert!(
            rep.reopen_skipped
                .iter()
                .any(|s| s.id == occ_hist_id && s.reason.contains(&occ_live_id.to_string()))
        );

        store::read(&store, |r| {
            let ok = r.object(ok_id)?.unwrap();
            assert_eq!(ok.status, Status::Keep);
            assert_eq!(ok.planes.intent, Intent::Pinned);
            assert_eq!(ok.planes.observed_state, ObservedState::Exists);
            assert_eq!(
                ok.planes.observed_confidence,
                Some(ObservedConfidence::Verified)
            );
            assert!(ok.close.is_empty());
            assert!(
                r.backup_refs_for_object(ok_id, &[BackupRefState::Held])?
                    .is_empty(),
                "reopened live object must not retain held backup_refs"
            );
            let moved_bref = r.backup_ref(bref_id)?.unwrap();
            assert_ne!(moved_bref.object_id, ok_id);
            assert_eq!(moved_bref.quarantine_item_id, None);
            let hist = r.object(moved_bref.object_id)?.unwrap();
            assert_eq!(hist.planes.ledger_state, LedgerState::Disposed);
            assert_eq!(hist.status, Status::Cleaned);
            let acts = r.actions(Some(ok_id))?;
            assert!(acts.iter().any(|a| {
                a.action == Action::DoctorFix
                    && a.detail.contains("\"backup_ref_detached\":true")
                    && a.detail.contains(&hist.id.to_string())
            }));
            // Locked & occupied rows stayed Cleaned untouched.
            assert_eq!(r.object(locked_id)?.unwrap().status, Status::Cleaned);
            assert_eq!(r.object(occ_hist_id)?.unwrap().status, Status::Cleaned);
            Ok(())
        })
        .unwrap();
    }

    /// ADR-0001 §2.2 item 3: Pass 2 preserves `Status::Keep` on absent non-PR
    /// pinned objects (recording `Absent(Verified)` and skipping re-probing on
    /// subsequent passes), while still disposing absent pinned PRs to `Cleaned`.
    #[test]
    fn l1b_reconcile_pass2_non_pr_pinned_keeps_pin_and_skips_reprobe_while_pinned_pr_disposes() {
        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        fs.dir("/w");
        let git = FakeGit::new();
        let types = builtin_registry();
        let now = "2026-12-20T00:00:00Z";
        let clock = FixedClock::new(now.parse().unwrap());
        let host = test_host();
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        let pr_url = "https://github.com/o/r/pull/601";

        let (file_id, pr_id) = store::write(&store, |tx| {
            let fid = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/w/pinned-gone.txt".to_owned(),
                locator_json: r#"{"path":"/w/pinned-gone.txt"}"#.to_owned(),
                status: Status::Keep,
                status_reason: "pinned".to_owned(),
                needs_validation: false,
                now: now.to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Pinned,
                    ..ObjectPlanes::ephemeral_unknown()
                },
            })?;
            let pid = tx.insert_object(&NewObject {
                type_key: "pr".to_owned(),
                subtype: None,
                locator_key: format!("pr:{pr_url}"),
                locator_json: format!(r#"{{"url":"{pr_url}"}}"#),
                status: Status::Keep,
                status_reason: "pinned pr".to_owned(),
                needs_validation: false,
                now: now.to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Pinned,
                    ..ObjectPlanes::ephemeral_unknown()
                },
            })?;
            Ok((fid, pid))
        })
        .unwrap();

        let forge = FakeForge::new();
        forge.pr(pr_url, PrState::Merged);
        let cfg = ReconcileConfig {
            network: true,
            ..Default::default()
        };
        let rep1 = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(true),
                    verify_only: false,
                    open_only: false,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &forge,
                    git_run: None,
                    locks: None,
                },
            )
            .unwrap();
        assert_eq!(rep1.open_checked, 2);
        let f_after = store::read(&store, |r| r.object(file_id)).unwrap().unwrap();
        assert_eq!(f_after.status, Status::Keep);
        assert_eq!(f_after.planes.intent, Intent::Pinned);
        assert_eq!(f_after.planes.observed_state, ObservedState::Absent);
        assert_eq!(
            f_after.planes.observed_confidence,
            Some(ObservedConfidence::Verified)
        );
        assert_eq!(f_after.planes.ledger_state, LedgerState::None);

        let p_after = store::read(&store, |r| r.object(pr_id)).unwrap().unwrap();
        assert_eq!(p_after.status, Status::Cleaned);
        assert_eq!(p_after.planes.ledger_state, LedgerState::Disposed);
        assert!(p_after.close.bypass);
        assert_eq!(p_after.close.prior_status, Some(Status::Keep));
        assert_eq!(
            store::read(&store, |r| {
                crate::service::evaluate::object_cleaned(r, Some(&pr_id.to_string()))
            })
            .unwrap(),
            crate::types::Tri::True
        );

        // Second Pass 2 run skips the non-PR pinned row already marked Absent(Verified)!
        let rep2 = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(true),
                    verify_only: false,
                    open_only: false,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &forge,
                    git_run: None,
                    locks: None,
                },
            )
            .unwrap();
        assert_eq!(
            rep2.open_checked, 0,
            "non-PR pinned row already Absent(Verified) must not be re-probed"
        );
    }

    /// R1-ADVERSARIAL: a pinned object that received an unverified hook close
    /// (`close.prior_status = Keep`) and was then explicitly unpinned by the
    /// operator (`object update --status active`) must stay `Active`
    /// (`Intent::Ephemeral`) in BOTH `reconcile --dry-run` and real `reconcile`
    /// when confirmed alive (false close).
    #[test]
    fn r1_reopen_false_close_does_not_repin_explicitly_unpinned_pending_close() {
        let store = InMemoryStore::new();
        let types = builtin_registry();
        let fs = FakeFs::new();
        fs.write("/w/unpinned.txt", b"still here\n");
        let git = FakeGit::new();
        let clock = FixedClock::new("2026-12-20T00:00:00Z".parse().unwrap());
        let host = HostFacts {
            hostname: "host".to_owned(),
            os_user: "user".to_owned(),
            brot_version: "0.12.0".to_owned(),
        };
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        let now = "2026-12-20T00:00:00Z";
        let id = store::write(&store, |tx| {
            let id = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/w/unpinned.txt".to_owned(),
                locator_json: r#"{"path":"/w/unpinned.txt"}"#.to_owned(),
                status: Status::Keep,
                needs_validation: false,
                status_reason: "auto-closed by hook (X101); bypassed keep".to_owned(),
                now: now.to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Pinned,
                    observed_state: ObservedState::Absent,
                    observed_confidence: Some(ObservedConfidence::Unverified),
                    observed_fingerprint: None,
                    observed_reason: Some("auto-closed by hook (X101)".to_owned()),
                    observed_at: Some(now.to_owned()),
                    ledger_state: LedgerState::None,
                },
            })?;
            tx.set_close_metadata(
                id,
                &CloseMetadata {
                    verified: Some(CloseVerification::Unverified),
                    rule: Some("X101".to_owned()),
                    prior_status: Some(Status::Keep),
                    bypass: true,
                },
            )?;
            Ok(id)
        })
        .unwrap();

        // Operator explicitly unpins via `object update --status active`.
        svc.object_update(&caller(), id, Status::Active).unwrap();
        let mid = store::read(&store, |r| r.object(id)).unwrap().unwrap();
        assert_eq!(mid.status, Status::Active);
        assert_eq!(mid.planes.intent, Intent::Ephemeral);
        assert!(mid.is_pending_unverified_close());

        let forge = FakeForge::new();
        let cfg = ReconcileConfig::default();
        let dry_rep = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: true,
                    network_override: Some(false),
                    verify_only: true,
                    open_only: false,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &forge,
                    git_run: None,
                    locks: None,
                },
            )
            .unwrap();
        assert_eq!(dry_rep.reopened_closes.len(), 1);
        assert_eq!(
            dry_rep.reopened_closes[0].restored_status,
            Status::Active,
            "dry-run reopen must honor explicit unpin"
        );

        let real_rep = svc
            .reconcile(
                &caller(),
                &ReconcileRequest {
                    scope: Scope::All,
                    dry_run: false,
                    network_override: Some(false),
                    verify_only: true,
                    open_only: false,
                    older_than: None,
                    past_sla_only: false,
                    background: false,
                    config: &cfg,
                    forge: &forge,
                    git_run: None,
                    locks: None,
                },
            )
            .unwrap();
        assert_eq!(real_rep.reopened_closes.len(), 1);
        assert_eq!(real_rep.reopened_closes[0].restored_status, Status::Active);

        let after = store::read(&store, |r| r.object(id)).unwrap().unwrap();
        assert_eq!(after.status, Status::Active);
        assert_eq!(after.planes.intent, Intent::Ephemeral);
        assert_eq!(after.planes.observed_state, ObservedState::Exists);
        assert!(after.close.is_empty());
    }
}
