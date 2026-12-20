//! Core services: every rule that turns a command into stored facts.
//!
//! Each write gathers local facts first (canonicalize, locate), then runs
//! one short store transaction (design §5) that records the fact, appends
//! its action-log entry, and recomputes the affected status with
//! [`derive_status`] (design §3.5).

use std::path::Path;

use serde::Serialize;
use serde_json::{Value, json};

use crate::context::{Caller, SessionRef};
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    Action, ActionId, ActionRow, BlockerId, BlockerKind, BlockerRow, BlockerState, CloseMetadata,
    CloseVerification, ConditionKind, HarnessSlug, Intent, LedgerState, Liveness, NewBlocker,
    NewObject, NoteRow, ObjectId, ObjectPlanes, ObjectProvenance, ObjectRow, ObservedConfidence,
    ObservedState, RegistrationId, SessionId, SessionRow, Source, StartSource, Status,
    StatusUpdate, ValidationReason, format_ts, trust_of,
};
use crate::ports::{Clock, Ports};
use crate::status::{StatusFacts, derive_status};
use crate::store::{self, Store, StoreRead, StoreTx};
use crate::types::{
    Existence, Locator, RawLocator, TypeRegistry, canonical_pr_url, display_locator,
};

mod clean;
mod clean_fresh;
mod clean_tx;
pub mod close;
mod cloud;
mod doctor;
mod doctor_hooks;
mod evaluate;
pub mod fyi;
pub mod guard;
pub mod hook;
mod liveness;
pub(crate) mod pr_alias;
mod quarantine;
pub mod reconcile;
mod recover;
mod scope;
pub mod status_sweep;

pub use clean::{CleanReport, CleanRequest, Restored};
pub use clean_fresh::{Fresh, FreshDeps};
pub use clean_tx::{ClaimOp, ClaimSpec};
pub use cloud::{
    CLEAN_SKIPS_CHECKS, Checks, NO_CHECKS, REFRESH_SKIPS_CHECKS, REPORT_ONLY_SKIPS_CHECKS, SetBy,
};
pub use doctor::{
    BlockerCheck, CLEANING_RECOVERY, Candidate, CleaningSection, DatabaseCheck, DiscoverSection,
    DoctorReport, DoctorRequest, EvaluationCheck, LegacyBlocker, ObjectCheck, SchemaCheck,
    SchemaState, is_network_filesystem,
};
pub use doctor_hooks::{
    ATTRIBUTION_WINDOW, Attribution, AttributionSection, FIRING_WINDOW, HarnessAttribution,
    HarnessHooks, HooksSection, LastEvent, MACHINE_WIDE_NOTE, hooks_without_store,
};
pub use evaluate::{BlockerEvaluation, blocker_hints, legacy_branch_blockers};
pub use liveness::{Adopted, DEFAULT_STALE_AFTER, LinkKind, LivenessReport, SessionLiveness};
pub use quarantine::{
    AutoPurgeAction, AutoPurgeEvalOptions, HeldBackupRef, HeldItem, PurgeReport, PurgeRequest,
    PurgedBackupRef, QuarantineList, evaluate_auto_purge, format_notify_line,
};
pub use reconcile::{
    AutoReconcileAction, AutoReconcileEvalOptions, META_LAST_LOCAL_AT, META_LAST_NETWORK_AT,
    ReconcileReport, ReconcileRequest, ReconcileSummary, ReconciledOpen, ReopenedClose, SlaItem,
    VerifiedClose, evaluate_auto_reconcile, format_reconcile_notify_line,
};
pub use recover::Recovered;
pub use scope::{
    CleanupState, Hint, IMPORTED_LABEL, RECHECK_LABEL, UNATTRIBUTED_LABEL, VALIDATION_LABEL,
    ValidationItem,
};
pub use status_sweep::{
    DecidingCheck, PlannedAction, ScopeDiagnostic, StatusBucket, StatusRequest, StatusSweepItem,
    StatusSweepReport, StatusSweepSummary, SweepRequest, SweepVerdict, enforce_sweep_auth,
    preflight_missing_db,
};

/// Facts about this machine and binary, recorded on every action
/// (FR-OBJ-11, FR-HOOK-5b). The facade gathers them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostFacts {
    /// Machine hostname.
    pub hostname: String,
    /// OS user.
    pub os_user: String,
    /// `brot` version.
    pub brot_version: String,
}

/// Build the `origin` of a command-line registration from its argv.
#[must_use]
pub fn origin_from_argv(argv: &[String]) -> String {
    format!("argv:{}", shell_words::join(argv))
}

/// Everything a service call needs, borrowed from the composition root.
#[derive(Clone, Copy)]
pub struct Services<'a> {
    /// Persistence.
    pub store: &'a dyn Store,
    /// Object types.
    pub types: &'a TypeRegistry,
    /// Local ports.
    pub ports: Ports<'a>,
    /// Time.
    pub clock: &'a dyn Clock,
    /// Machine facts.
    pub host: &'a HostFacts,
}

/// A blocker as a command asks for it, before its reference is canonical.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockerSpec {
    /// A condition `brot` evaluates, with its exact reference.
    Checked {
        /// The condition.
        condition: ConditionKind,
        /// The reference (URL, path, object ID, …).
        reference: String,
        /// `branch-merged` only: the base branch (`--base`).
        base: Option<String>,
    },
    /// Free text, with an optional exact reference.
    Agent {
        /// The condition in words.
        text: String,
        /// An optional reference.
        reference: Option<String>,
    },
}

/// `object register`.
#[derive(Debug, Clone)]
pub struct RegisterRequest {
    /// Object type key.
    pub type_key: String,
    /// The raw locator.
    pub raw: RawLocator,
    /// Where the registration came from (argv or hook rule).
    pub origin: String,
    /// A note to append in the same transaction.
    pub note: Option<String>,
    /// Blockers to add in the same transaction.
    pub blockers: Vec<BlockerSpec>,
}

/// Which objects a listing covers (FR-OBJ-13, 13a; D-7 base in P02).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    /// The calling session's objects, or all objects with no calling session.
    #[default]
    Caller,
    /// Every object on the machine.
    All,
}

/// `object list --sort-by`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortBy {
    /// By ID.
    #[default]
    Id,
    /// By status, then ID.
    Status,
    /// Most recently updated first.
    Updated,
}

/// `object list`.
#[derive(Debug, Clone, Default)]
pub struct ListQuery {
    /// Scope.
    pub scope: Scope,
    /// Only these statuses; empty means outstanding ones (not cleaned or gone),
    /// except when `bypassed_only` or `unverified_close_only` is set (which include closed items).
    pub statuses: Vec<Status>,
    /// Only these types; empty means all.
    pub types: Vec<String>,
    /// Only objects whose out-of-band close bypassed `keep`, open blockers, `cleaning`, or `quarantined`.
    pub bypassed_only: bool,
    /// Only auto-closed objects awaiting one-shot close verification (`close_verified = unverified`).
    pub unverified_close_only: bool,
    /// Only objects whose age (`now - created_at`) is at least this duration (`--older-than`).
    pub older_than: Option<jiff::SignedDuration>,
    /// Only outstanding objects past their effective SLA (`--past-sla`).
    pub past_sla_only: bool,
    /// Effective `[reconcile]` config used to compute per-type SLAs when `past_sla_only` is set.
    pub reconcile_config: Option<crate::config::ReconcileConfig>,
    /// Order.
    pub sort: SortBy,
}

/// One object, as every listing shows it (FR-STAT-4 stable schema).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObjectSummary {
    /// `obj_<n>`.
    pub id: ObjectId,
    /// Type key.
    #[serde(rename = "type")]
    pub type_key: String,
    /// Subtype (custom).
    pub subtype: Option<String>,
    /// Canonical locator without the type prefix.
    pub locator: String,
    /// Lifecycle status.
    pub status: Status,
    /// Which fact set it.
    pub status_reason: String,
    /// When it was last confirmed (FR-OBJ-4b).
    pub status_checked_at: String,
    /// Orphaned flag.
    pub orphaned: bool,
    /// Needs-validation flag.
    pub needs_validation: bool,
    /// Explicit reason when `needs_validation` is set (Q1 / P36); absent when false.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validation_reason: Option<ValidationReason>,
    /// Highest registration trust (FR-OBJ-5a), of the registrations made
    /// on this machine: one that came in with `db import` is no evidence
    /// (P09-T09), so an object every registration of which was imported
    /// has none here and is labelled by [`Self::imported_by`].
    pub trust: Option<Source>,
    /// Who ran the `db import` that brought in some of the object's
    /// registrations (`imported by …`, as `set by:` says); absent when none
    /// came in with one (P09-T09).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imported_by: Option<cloud::SetBy>,
    /// Number of registrations.
    pub registrations: usize,
    /// Number of open blockers.
    pub open_blockers: usize,
    /// Creation time.
    pub created_at: String,
    /// Last change time.
    pub updated_at: String,
    /// Set by `object list` when the object is in scope only through an
    /// `inferred` session link: that link's rule (design §7).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via_inferred_link: Option<String>,
    /// Whether any `override` action names the object (`! overridden`,
    /// design §9.2); absent from JSON when false.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub overridden: bool,
    /// Auto-close provenance and out-of-band bypass eval metadata (schema v10);
    /// absent from JSON when empty.
    #[serde(skip_serializing_if = "CloseMetadata::is_empty")]
    pub close: CloseMetadata,
}

fn is_one(v: &i64) -> bool {
    *v == 1
}

/// One registration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistrationView {
    /// `reg_<n>`.
    pub id: RegistrationId,
    /// Registering session.
    pub session: Option<SessionId>,
    /// Source and trust.
    pub source: Source,
    /// Hook rule or argv.
    pub origin: String,
    /// Time of first registration.
    pub created_at: String,
    /// Total times observed (`1` initially; omitted from JSON when `1`).
    #[serde(skip_serializing_if = "is_one")]
    pub seen_count: i64,
    /// Most recent coalesced observation time, when seen more than once.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<String>,
}

/// One note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoteView {
    /// Writing session.
    pub session: Option<SessionId>,
    /// Text.
    pub body: String,
    /// Time.
    pub created_at: String,
}

/// One blocker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlockerView {
    /// `blk_<n>`.
    pub id: BlockerId,
    /// The blocked object.
    pub object: ObjectId,
    /// Kind.
    pub kind: BlockerKind,
    /// Condition (checked).
    pub condition: Option<ConditionKind>,
    /// Reference.
    pub reference: Option<String>,
    /// Text (agent).
    pub text: Option<String>,
    /// State.
    pub state: BlockerState,
    /// Last evaluation result.
    pub last_result: Option<String>,
    /// Last evaluation time.
    pub last_evaluated_at: Option<String>,
    /// Creating session.
    pub created_by_session: Option<SessionId>,
    /// Resolving session.
    pub resolved_by_session: Option<SessionId>,
    /// Resolution note.
    pub resolved_note: Option<String>,
    /// Creation time.
    pub created_at: String,
    /// Resolution time.
    pub resolved_at: Option<String>,
}

impl From<BlockerRow> for BlockerView {
    fn from(b: BlockerRow) -> Self {
        Self {
            id: b.id,
            object: b.object_id,
            kind: b.kind,
            condition: b.condition,
            reference: b.reference,
            text: b.text,
            state: b.state,
            last_result: b.last_result,
            last_evaluated_at: b.last_evaluated_at,
            created_by_session: b.created_by_session,
            resolved_by_session: b.resolved_by_session,
            resolved_note: b.resolved_note,
            created_at: b.created_at,
            resolved_at: b.resolved_at,
        }
    }
}

/// One action-log entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActionView {
    /// `act_<n>`.
    pub id: Option<ActionId>,
    /// Time.
    pub ts: String,
    /// Action name.
    pub action: Action,
    /// Acting session.
    pub session: Option<SessionId>,
    /// Acting harness.
    pub harness: Option<HarnessSlug>,
    /// Actor trust.
    pub trust: Source,
    /// Hostname.
    pub hostname: String,
    /// Machine ID.
    pub machine_id: String,
    /// OS user.
    pub os_user: String,
    /// `brot` version.
    pub brot_version: String,
    /// Detail.
    pub detail: Value,
}

impl From<ActionRow> for ActionView {
    fn from(a: ActionRow) -> Self {
        Self {
            id: a.id,
            ts: a.ts,
            action: a.action,
            session: a.session_id,
            harness: a.harness,
            trust: a.trust,
            hostname: a.hostname,
            machine_id: a.machine_id,
            os_user: a.os_user,
            brot_version: a.brot_version,
            detail: serde_json::from_str(&a.detail).unwrap_or(Value::String(a.detail)),
        }
    }
}

/// `object view`: one object with everything recorded about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObjectDetail {
    /// The summary fields.
    #[serde(flatten)]
    pub summary: ObjectSummary,
    /// Locator fields.
    pub locator_fields: Value,
    /// Registrations, oldest first.
    pub registration_list: Vec<RegistrationView>,
    /// All blockers, oldest first.
    pub blockers: Vec<BlockerView>,
    /// Objects this one depends on.
    pub depends_on: Vec<ObjectId>,
    /// Objects that depend on this one.
    pub depended_on_by: Vec<ObjectId>,
    /// Notes, oldest first.
    pub notes: Vec<NoteView>,
    /// Action history, oldest first.
    pub history: Vec<ActionView>,
    /// `cloud`: the delete command `object clean` prints (FR-CLOUD-3).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delete_command: Option<Vec<String>>,
    /// `cloud`: the check command (FR-CLOUD-6).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_command: Option<Vec<String>>,
    /// `cloud`: the check command's timeout in milliseconds, when one is
    /// set (default 30 s).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_timeout_ms: Option<i64>,
}

/// `object register` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Registered {
    /// The object after the registration.
    pub object: ObjectSummary,
    /// Whether this registration created the object.
    pub created: bool,
    /// The new registration.
    pub registration: RegistrationId,
    /// The `file` or `directory` path did not exist when it was registered
    /// (legal: an agent may register before it creates). Absent from JSON
    /// when `false`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub missing_on_disk: bool,
    /// True when a repeated hook observation coalesced into an existing
    /// registration rather than inserting a new row. Absent from JSON when
    /// `false`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub deduplicated: bool,
}

/// How `mark-cleaned` verified the object (FR-OBJ-12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verified {
    /// Checked and found missing.
    Gone,
    /// Could not be checked locally.
    Unverifiable,
    /// Checked and still present: recorded, status unchanged.
    Exists,
}

/// `object mark-cleaned` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MarkCleaned {
    /// The object after the write.
    pub object: ObjectSummary,
    /// The verification result.
    pub verified: Verified,
    /// Why brot refused to run the object's check command, when it did; the
    /// result is then `unverifiable` (P09-T07). Absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_refused: Option<String>,
}

/// One session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionSummary {
    /// `ses_<n>`.
    pub id: SessionId,
    /// Harness.
    pub harness: HarnessSlug,
    /// Harness session ID.
    pub harness_session_id: String,
    /// How it started.
    pub start_source: Option<StartSource>,
    /// Start cwd.
    pub start_cwd: Option<String>,
    /// Transcript location.
    pub transcript_path: Option<String>,
    /// Stored liveness (checked from P03).
    pub liveness: Liveness,
    /// Start time.
    pub started_at: String,
    /// End time.
    pub ended_at: Option<String>,
    /// Objects with an action from this session.
    pub objects: usize,
    /// FR-SES-5 over the session's D-21 scope.
    pub cleanup: CleanupState,
}

/// One session link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionLinkView {
    /// Source session.
    pub src: SessionId,
    /// Destination session.
    pub dst: SessionId,
    /// Kind.
    pub kind: String,
    /// Link source.
    pub link_source: String,
    /// Rule.
    pub rule: String,
}

/// `session view`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionDetail {
    /// The summary fields.
    #[serde(flatten)]
    pub summary: SessionSummary,
    /// Links with this session at either end.
    pub links: Vec<SessionLinkView>,
    /// Object IDs with an action from this session.
    pub object_ids: Vec<ObjectId>,
}

fn not_found(what: impl std::fmt::Display) -> BrotError {
    BrotError::new(ErrorCode::NotFound, format!("no {what}"))
}

fn usage(message: impl Into<String>) -> BrotError {
    BrotError::new(ErrorCode::Usage, message)
}

/// The status reason of a `gone` cloud object that `object mark-cleaned`
/// returned to its computed status (P09-T10).
const REVIVED: &str = "mark-cleaned: its check command says it exists";

/// The hint for an `unattributed` caller refused a verb: it names the scripted
/// route, `--session <id>` of a live session.
pub(crate) const UNATTRIBUTED_HINT: &str = "run it from an agent session or a terminal, or pass --session <id> of a live session (see 'brot session list')";

fn summary(r: &dyn StoreRead, o: &ObjectRow) -> Result<ObjectSummary, BrotError> {
    summary_with(r, o, r.newest_action(Action::Import)?.as_ref())
}

/// [`summary`] with the newest `import` action already read: a listing
/// reads it once, not once per object (the query has no index to use).
fn summary_with(
    r: &dyn StoreRead,
    o: &ObjectRow,
    import: Option<&ActionRow>,
) -> Result<ObjectSummary, BrotError> {
    let regs = r.registrations(o.id)?;
    let (local, imported_by) = cloud::registration_provenance(r, o.id, &regs, import)?;
    let open = r
        .blockers(Some(o.id))?
        .iter()
        .filter(|b| b.state == BlockerState::Open)
        .count();
    let validation_reason = scope::effective_validation_reason(r, o, import)?;
    Ok(ObjectSummary {
        id: o.id,
        type_key: o.type_key.clone(),
        subtype: o.subtype.clone(),
        locator: display_locator(&o.locator_key).to_owned(),
        status: o.status,
        status_reason: o.status_reason.clone(),
        status_checked_at: o.status_checked_at.clone(),
        orphaned: o.orphaned,
        needs_validation: o.needs_validation,
        validation_reason,
        trust: trust_of(local),
        imported_by,
        registrations: regs.len(),
        open_blockers: open,
        created_at: o.created_at.clone(),
        updated_at: o.updated_at.clone(),
        via_inferred_link: None,
        overridden: r.has_override(o.id)?,
        close: o.close.clone(),
    })
}

fn session_summary(r: &dyn StoreRead, s: SessionRow) -> Result<SessionSummary, BrotError> {
    let objects = r.objects(Some(s.id))?.len();
    let cleanup = scope::cleanup_state(r, s.id)?;
    Ok(SessionSummary {
        id: s.id,
        harness: s.harness,
        harness_session_id: s.harness_session_id,
        start_source: s.start_source,
        start_cwd: s.start_cwd,
        transcript_path: s.transcript_path,
        liveness: s.liveness,
        started_at: s.started_at,
        ended_at: s.ended_at,
        objects,
        cleanup,
    })
}

/// Refuse a `hook` or `unattributed` caller: only an agent or a human may
/// `verb` an object (FR-OBJ-5b).
fn require_explicit(caller: &Caller, verb: &str, id: ObjectId) -> Result<(), BrotError> {
    if caller.source.is_explicit() {
        return Ok(());
    }
    Err(BrotError::new(
        ErrorCode::TrustRefused,
        format!(
            "{} {} caller cannot {verb} {id}; an agent or a human must",
            caller.source.article(),
            caller.source
        ),
    )
    .with_hint(UNATTRIBUTED_HINT))
}

/// Refuse a write to an object that a clean has claimed (design §9 stage 10).
fn refuse_cleaning(current: Status, verb: &str, id: ObjectId) -> Result<(), BrotError> {
    if current != Status::Cleaning {
        return Ok(());
    }
    Err(BrotError::new(
        ErrorCode::CleanClaimRefused,
        format!("{id} is being cleaned; cannot {verb} it"),
    ))
}

/// Refuse a status change that does not apply to `current`: `BROT508` while
/// cleaning, else `BROT503`.
fn refuse_transition(
    current: Status,
    allowed: bool,
    verb: &str,
    id: ObjectId,
) -> Result<(), BrotError> {
    refuse_cleaning(current, verb, id)?;
    if allowed {
        return Ok(());
    }
    Err(BrotError::new(
        ErrorCode::NotCleanable,
        format!("cannot {verb} {id}: it is {current}"),
    )
    .with_hint(format!("run 'brot object view {id}'")))
}

/// `BROT503`: a pinned object cannot be marked cleaned.
fn pinned_refusal(id: ObjectId) -> BrotError {
    BrotError::new(
        ErrorCode::NotCleanable,
        format!("{id} is pinned (keep); it cannot be marked cleaned"),
    )
    .with_hint(format!(
        "unpin it first with 'brot object update {id} --status active'"
    ))
}

/// Whether `keep` may pin an object in `current` status.
const fn pinnable(current: Status) -> bool {
    matches!(current, Status::Active | Status::Blocked | Status::Ready)
}

fn require_object(r: &dyn StoreRead, id: ObjectId) -> Result<ObjectRow, BrotError> {
    r.object(id)?
        .ok_or_else(|| not_found(format!("object {id}")))
}

/// A registration whose locator and blockers are canonical, ready for
/// `Services::record_registration`.
struct Prepared<'r> {
    loc: Locator,
    origin: &'r str,
    note: Option<&'r str>,
    blockers: Vec<NewBlocker>,
    /// The path did not exist when it was registered.
    missing_on_disk: bool,
    /// Branch tip or worktree HEAD SHA recorded at capture/registration (P36).
    creation_sha: Option<String>,
    /// Canonical absolute common git dir containing this object, if any (P36).
    repo_common_dir: Option<String>,
    /// Whether this registration came from a creation-proving hook rule (P36).
    creation_proving: bool,
}

/// Extract `<owner>/<repo>` from a canonical GitHub pull request URL.
pub(crate) fn github_pr_slug(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("http://github.com/"))?;
    let mut parts = rest.split('/');
    let owner = parts.next().filter(|s| !s.is_empty())?;
    let repo = parts.next().filter(|s| !s.is_empty())?;
    let kind = parts.next()?;
    if kind != "pull" {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

/// Gather `creation_sha` and `repo_common_dir` outside any DB transaction (P36).
pub(crate) fn gather_provenance_hints(
    loc: &Locator,
    raw_cwd: Option<&Path>,
    ports: &Ports<'_>,
    probe_path_repo: bool,
) -> (Option<String>, Option<String>) {
    let repo_common_dir = if let Some(repo) = loc.fields.get("repo") {
        Some(repo.clone())
    } else if loc.type_key == "pr" {
        loc.fields
            .get("url")
            .and_then(|u| github_pr_slug(u))
            .and_then(|pr_slug| {
                let cwd = raw_cwd?;
                let common = ports.git.common_dir(cwd).ok()?;
                let real_common = ports.fs.realpath(&common).unwrap_or(common);
                let origin_url = ports.git.remote_url(&real_common, "origin").ok()?;
                let origin_slug = crate::clean::git::branch::parse_github_slug(&origin_url)?;
                origin_slug
                    .eq_ignore_ascii_case(&pr_slug)
                    .then(|| real_common.to_str().map(str::to_owned))
                    .flatten()
            })
    } else if probe_path_repo && matches!(loc.type_key, "file" | "directory") {
        loc.fields.get("path").and_then(|p| {
            let path = Path::new(p);
            let probe = if loc.type_key == "directory" {
                path
            } else {
                path.parent().unwrap_or(path)
            };
            let common = ports.git.common_dir(probe).ok()?;
            let real_common = ports.fs.realpath(&common).unwrap_or(common);
            real_common.to_str().map(str::to_owned)
        })
    } else {
        None
    };

    let creation_sha = match loc.type_key {
        "branch" => {
            let repo = loc.fields.get("repo").map(Path::new);
            let full_ref = loc.fields.get("ref").map(String::as_str);
            match (repo, full_ref, loc.fields.get("remote")) {
                (Some(repo), Some(full_ref), None) => {
                    ports.git.rev_parse(repo, full_ref).ok().flatten()
                }
                (Some(repo), Some(full_ref), Some(remote)) => {
                    let name = full_ref.strip_prefix("refs/heads/").unwrap_or(full_ref);
                    let tracking = format!("refs/remotes/{remote}/{name}");
                    ports.git.rev_parse(repo, &tracking).ok().flatten()
                }
                _ => None,
            }
        }
        "worktree" => {
            let wt = loc.fields.get("path").map(Path::new);
            let repo = loc.fields.get("repo").map(Path::new);
            match (wt, repo) {
                (Some(wt), Some(repo)) => ports
                    .git
                    .symbolic_ref(wt, "HEAD")
                    .ok()
                    .flatten()
                    .and_then(|branch_ref| ports.git.rev_parse(repo, &branch_ref).ok().flatten()),
                _ => None,
            }
        }
        _ => None,
    };

    (creation_sha, repo_common_dir)
}

/// The acting session, resolved inside a write transaction.
#[derive(Debug, Clone)]
struct Actor {
    session: Option<(SessionId, HarnessSlug)>,
    source: Source,
}

impl Actor {
    fn session_id(&self) -> Option<SessionId> {
        self.session.as_ref().map(|s| s.0)
    }
}

impl Services<'_> {
    fn now(&self) -> String {
        format_ts(self.clock.now())
    }

    /// Resolve the caller's session, creating it on first use when it is
    /// named by harness identity (design §10.2), and revive it if it was
    /// presumed dead (design §10.4).
    fn actor(&self, tx: &mut dyn StoreTx, caller: &Caller, now: &str) -> Result<Actor, BrotError> {
        let session = match &caller.session {
            None => None,
            Some(SessionRef::Id(id)) => {
                let s = tx
                    .session(*id)?
                    .ok_or_else(|| not_found(format!("session {id}")))?;
                Some((s.id, s.harness))
            }
            Some(SessionRef::Harness(h, hid)) => {
                let slug = h.slug();
                match tx.session_by_harness(&slug, hid)? {
                    Some(s) => Some((s.id, s.harness)),
                    None => Some((
                        tx.insert_session(&slug, hid, StartSource::Unknown, now)?,
                        slug,
                    )),
                }
            }
        };
        if let Some((id, _)) = &session {
            liveness::revive(tx, *id, now)?;
        }
        Ok(Actor {
            session,
            source: caller.source,
        })
    }

    fn log(
        &self,
        tx: &mut dyn StoreTx,
        actor: &Actor,
        action: Action,
        object: Option<ObjectId>,
        detail: &Value,
        now: &str,
    ) -> Result<ActionId, BrotError> {
        let machine_id = tx.machine_id()?;
        tx.append_action(&ActionRow {
            id: None,
            ts: now.to_owned(),
            action,
            object_id: object,
            session_id: actor.session_id(),
            harness: actor.session.as_ref().map(|s| s.1.clone()),
            trust: actor.source,
            hostname: self.host.hostname.clone(),
            machine_id,
            os_user: self.host.os_user.clone(),
            brot_version: self.host.brot_version.clone(),
            detail: detail.to_string(),
        })
    }

    /// Recompute and write an object's derived status from its three-plane state
    /// (ADR-0001 §2.2, design §3.5).
    /// `status_checked_at` moves only when the status changes or `checked`
    /// says this write confirmed it against the facts by an existence check
    /// (design §2, FR-OBJ-4b); `updated_at` moves on every write.
    fn refresh_planes(
        tx: &mut dyn StoreTx,
        id: ObjectId,
        planes: ObjectPlanes,
        requested_reason: Option<&str>,
        needs_validation: Option<bool>,
        checked: bool,
        now: &str,
    ) -> Result<ObjectSummary, BrotError> {
        let o = require_object(tx, id)?;
        let open = tx
            .blockers(Some(id))?
            .iter()
            .filter(|b| b.state == BlockerState::Open)
            .count();
        let (status, reason) = derive_status(&StatusFacts {
            planes: &planes,
            current: o.status,
            current_reason: &o.status_reason,
            requested_reason,
            open_blockers: open,
        });
        let preserve_unverified_close = matches!(
            (
                planes.observed_state,
                planes.observed_confidence,
                planes.ledger_state,
            ),
            (
                ObservedState::Absent,
                Some(ObservedConfidence::Unverified),
                LedgerState::None | LedgerState::Claiming,
            )
        ) || (o.close.verified
            == Some(CloseVerification::Unverified)
            && matches!(planes.ledger_state, LedgerState::Claiming)
            && !matches!(
                (planes.observed_state, planes.observed_confidence),
                (ObservedState::Exists, Some(ObservedConfidence::Verified))
                    | (ObservedState::Absent, Some(ObservedConfidence::Verified))
            ));
        tx.set_status(
            id,
            &StatusUpdate {
                status,
                reason,
                needs_validation: needs_validation.unwrap_or(o.needs_validation),
                checked_at: if checked || status != o.status {
                    now.to_owned()
                } else {
                    o.status_checked_at.clone()
                },
                now: now.to_owned(),
                planes,
            },
        )?;
        if !matches!(status, Status::Cleaned | Status::Gone)
            && !preserve_unverified_close
            && !o.close.is_empty()
        {
            tx.set_close_metadata(id, &CloseMetadata::NONE)?;
        }
        summary(tx, &require_object(tx, id)?)
    }

    /// Confirm a pending unverified close (`Absent / Unverified / None`) once
    /// absence has been directly verified: upgrade `close.verified` to
    /// `Verified`, record verified absence + `LedgerState::Disposed`, clear
    /// `needs_validation`, and derive `Status::Cleaned` (ADR-0001 §2.2 item 2).
    pub(super) fn confirm_pending_close_tx(
        tx: &mut dyn StoreTx,
        current: &ObjectRow,
        reason: &str,
        now: &str,
    ) -> Result<ObjectSummary, BrotError> {
        let mut next_close = current.close.clone();
        next_close.verified = Some(CloseVerification::Verified);
        tx.set_close_metadata(current.id, &next_close)?;
        let planes = ObjectPlanes {
            intent: Intent::Ephemeral,
            observed_state: ObservedState::Absent,
            observed_confidence: Some(ObservedConfidence::Verified),
            observed_fingerprint: current.planes.observed_fingerprint.clone(),
            observed_reason: Some(reason.to_owned()),
            observed_at: Some(now.to_owned()),
            ledger_state: LedgerState::Disposed,
        };
        Self::refresh_planes(tx, current.id, planes, Some(reason), Some(false), true, now)
    }

    /// Recompute and write an object's status (design §3.5) by applying an
    /// optional legacy status transition onto its current planes.
    fn refresh(
        tx: &mut dyn StoreTx,
        id: ObjectId,
        requested: Option<(Status, &str)>,
        needs_validation: Option<bool>,
        checked: bool,
        now: &str,
    ) -> Result<ObjectSummary, BrotError> {
        let o = require_object(tx, id)?;
        let planes = match requested {
            Some((target, reason)) => {
                o.planes
                    .apply_status_transition(target, Some(reason), Some(now))
            }
            None => o.planes.clone(),
        };
        Self::refresh_planes(
            tx,
            id,
            planes,
            requested.map(|r| r.1),
            needs_validation,
            checked,
            now,
        )
    }

    /// Canonicalize a blocker's reference outside any transaction.
    fn new_blocker(&self, spec: &BlockerSpec, cwd: Option<&Path>) -> Result<NewBlocker, BrotError> {
        match spec {
            BlockerSpec::Agent { text, reference } => {
                if text.trim().is_empty() {
                    return Err(usage("an agent blocker needs non-empty --text"));
                }
                Ok(NewBlocker {
                    kind: BlockerKind::Agent,
                    condition: None,
                    reference: reference.clone().filter(|r| !r.is_empty()),
                    text: Some(text.clone()),
                })
            }
            BlockerSpec::Checked {
                condition,
                reference,
                base,
            } => {
                let r = reference.trim();
                if r.is_empty() {
                    return Err(usage(format!("condition {condition} needs a --ref")));
                }
                if base.is_some() && *condition != ConditionKind::BranchMerged {
                    return Err(usage(format!(
                        "--base applies only to branch-merged, not {condition}"
                    )));
                }
                let exact = match condition {
                    ConditionKind::PrMergedOrClosed => canonical_pr_url(r)?,
                    ConditionKind::PathAbsent => {
                        let t = self.types.get("file")?;
                        let raw = RawLocator::with_cwd(r, cwd.map(Path::to_path_buf));
                        let loc = t.canonicalize(&raw, &self.ports)?;
                        loc.fields.get("path").cloned().unwrap_or_default()
                    }
                    ConditionKind::ObjectCleaned => {
                        r.parse::<ObjectId>().map_err(usage)?.to_string()
                    }
                    ConditionKind::BranchMerged | ConditionKind::CloudGone => {
                        self.checked_reference(*condition, r, base.as_deref(), cwd)?
                    }
                };
                Ok(NewBlocker {
                    kind: BlockerKind::Checked,
                    condition: Some(*condition),
                    reference: Some(exact),
                    text: None,
                })
            }
        }
    }

    fn insert_blocker(
        &self,
        tx: &mut dyn StoreTx,
        actor: &Actor,
        object: ObjectId,
        b: &NewBlocker,
        now: &str,
    ) -> Result<BlockerId, BrotError> {
        if b.condition == Some(ConditionKind::ObjectCleaned) {
            let target = b
                .reference
                .as_deref()
                .unwrap_or_default()
                .parse::<ObjectId>()
                .map_err(usage)?;
            require_object(tx, target)?;
            if target == object {
                return Err(usage("an object cannot be blocked by itself"));
            }
        }
        let id = tx.insert_blocker(object, b, actor.session_id(), now)?;
        self.log(
            tx,
            actor,
            Action::BlockerAdd,
            Some(object),
            &json!({"blocker": id}),
            now,
        )?;
        Ok(id)
    }

    /// `object register`: idempotent on (type, locator) (FR-OBJ-8, 10).
    ///
    /// `needs_validation` (FR-OBJ-5b, design §3.4): a new object gets it when
    /// the registration is `hook` or `unattributed`; an explicit `agent`,
    /// `agent-requested`, or `human` registration clears it; a `hook` or
    /// `unattributed` registration that revives a `cleaned` or `gone` object
    /// sets it, because the thing now at that locator is new; any other
    /// registration leaves it as it was, so a validated object stays valid.
    ///
    /// From P05 (design §9.4): a path whose type on disk contradicts the
    /// type is `BROT201`; an object in `cleaning`, and a new object or a
    /// revival inside a `cleaning` object's roots, is `BROT508`.
    ///
    /// # Errors
    /// Canonicalization, blocker, session, or storage failures; the guards
    /// above.
    pub fn register(
        &self,
        caller: &Caller,
        req: &RegisterRequest,
    ) -> Result<Registered, BrotError> {
        self.register_with(caller, req, &crate::cloud::CommandsUpdate::default())
    }

    /// Canonicalize a registration's locator and blockers, outside any
    /// transaction.
    fn prepare<'r>(&self, req: &'r RegisterRequest) -> Result<Prepared<'r>, BrotError> {
        let t = self.types.get(&req.type_key)?;
        let loc = t.canonicalize(&req.raw, &self.ports)?;
        let on_disk = crate::clean::deny::check_registration_type(&loc, &self.ports)?;
        let (creation_sha, repo_common_dir) =
            gather_provenance_hints(&loc, req.raw.cwd.as_deref(), &self.ports, true);
        Ok(Prepared {
            missing_on_disk: on_disk == crate::clean::deny::OnDisk::Missing,
            loc,
            origin: &req.origin,
            note: req.note.as_deref(),
            blockers: req
                .blockers
                .iter()
                .map(|b| self.new_blocker(b, req.raw.cwd.as_deref()))
                .collect::<Result<Vec<_>, _>>()?,
            creation_sha,
            repo_common_dir,
            creation_proving: false,
        })
    }

    /// The in-transaction half of [`Services::register`], shared with the
    /// hook dispatcher (design §10.3), which canonicalizes in its own
    /// gather phase: every rule above, for an already canonical locator.
    fn record_registration(
        &self,
        tx: &mut dyn StoreTx,
        actor: &Actor,
        req: &Prepared<'_>,
        now: &str,
    ) -> Result<Registered, BrotError> {
        let (loc, now) = (&req.loc, now.to_owned());
        let explicit = actor.source.is_explicit();
        let existing = if loc.type_key == "pr" && pr_alias::has_skipped_v14_pr_collisions(tx)? {
            let mut aliases = pr_alias::all_pr_aliases(tx, &loc.key)?;
            aliases.sort_by_key(|o| o.id);
            if let Some(cleaning) = aliases.iter().find(|o| o.status == Status::Cleaning) {
                refuse_cleaning(cleaning.status, "register", cleaning.id)?;
            }
            // Count only non-terminal aliases so marking a duplicate alias
            // `cleaned` unblocks registration immediately (MJ1, MA03).
            let live: Vec<&ObjectRow> = aliases.iter().filter(|o| o.is_live_locator()).collect();
            match live.as_slice() {
                [] => aliases
                    .iter()
                    .rev()
                    .find(|o| o.locator_key == loc.key)
                    .or_else(|| aliases.last())
                    .cloned(),
                [one] => Some((*one).clone()),
                _ => {
                    let ids = live
                        .iter()
                        .map(|o| o.id.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(BrotError::new(
                        ErrorCode::CleanClaimRefused,
                        format!(
                            "{} has colliding live legacy entries ({ids}) from a skipped \
                             migration v14 merge; resolve them before registering it again",
                            loc.display()
                        ),
                    )
                    .with_hint(
                        "finish or recover cleaning/quarantine with 'brot doctor --fix', then \
                         mark the duplicate alias cleaned with 'brot object mark-cleaned <id>'",
                    ));
                }
            }
        } else {
            match tx.object_by_locator(loc.type_key, &loc.key)? {
                Some(live) => Some(live),
                None => tx
                    .objects_by_locator_all(loc.type_key, &loc.key)?
                    .into_iter()
                    .next(),
            }
        };
        if let Some(o) = &existing {
            refuse_cleaning(o.status, "register", o.id)?;
        }
        if existing
            .as_ref()
            .is_none_or(|o| matches!(o.status, Status::Cleaned | Status::Gone))
        {
            let path = loc.fields.get("path").map(std::path::PathBuf::from);
            let roots = crate::clean::contained::claimed_roots(tx)?;
            if let Some(owner) = path
                .as_deref()
                .and_then(|p| crate::clean::contained::lies_under(p, &roots))
            {
                return Err(BrotError::new(
                    ErrorCode::CleanClaimRefused,
                    format!(
                        "{} lies inside {owner}, which is being cleaned; it cannot be registered now",
                        loc.display()
                    ),
                ));
            }
        }
        // Hook-only coalescing (narrow FR-OBJ-10 / FR-OBJ-11 amendment, schema v14):
        // coalesce repeated unenriched hook observations for the same session,
        // origin, and lifetime generation (or any local hook observation on a
        // terminal PR) without creating duplicate registration rows or reviving.
        if actor.source == Source::Hook
            && req.note.is_none()
            && req.blockers.is_empty()
            && let Some(o) = &existing
        {
            let is_live_coalesceable = matches!(
                o.status,
                Status::Active | Status::Ready | Status::Blocked | Status::Keep
            ) && tx.live_quarantine_item(o.id)?.is_none();
            let is_terminal_pr =
                o.type_key == "pr" && matches!(o.status, Status::Cleaned | Status::Gone);

            if is_live_coalesceable || is_terminal_pr {
                let regs = tx.registrations(o.id)?;
                let import = tx.newest_action(Action::Import)?;
                let (local_ids, _) =
                    cloud::local_registration_ids(tx, o.id, &regs, import.as_ref())?;
                let matched = regs
                    .iter()
                    .rev()
                    .find(|r| {
                        local_ids.contains(&r.id)
                            && r.session_id == actor.session_id()
                            && r.source == Source::Hook
                            && r.origin == req.origin
                            && (!is_live_coalesceable || r.lifetime == o.lifetime)
                    })
                    .map(|r| r.id);

                if let Some(reg_id) = matched {
                    tx.bump_registration(o.id, reg_id, &now)?;
                    let object = summary(tx, &require_object(tx, o.id)?)?;
                    return Ok(Registered {
                        object,
                        created: false,
                        registration: reg_id,
                        missing_on_disk: req.missing_on_disk,
                        deduplicated: true,
                    });
                }
            }
        }

        // Terminal PR non-revival for any `Source::Hook` call (independent of
        // notes/blockers, F14): a PR number is immutable, so repeated or new
        // hook observations preserve provenance & D-21 scope without reviving
        // the PR or clearing its `close` metadata.
        if actor.source == Source::Hook
            && let Some(o) = &existing
            && o.type_key == "pr"
            && matches!(o.status, Status::Cleaned | Status::Gone)
        {
            let reg =
                tx.insert_registration(o.id, actor.session_id(), actor.source, req.origin, &now)?;
            self.log(
                tx,
                actor,
                Action::Register,
                Some(o.id),
                &json!({
                    "registration": reg,
                    "source": actor.source,
                    "created": false,
                    "revived": false,
                }),
                &now,
            )?;
            if let Some(body) = req.note {
                tx.insert_note(&NoteRow {
                    object_id: o.id,
                    session_id: actor.session_id(),
                    body: body.to_owned(),
                    created_at: now.clone(),
                })?;
                self.log(tx, actor, Action::Note, Some(o.id), &json!({}), &now)?;
            }
            for b in &req.blockers {
                self.insert_blocker(tx, actor, o.id, b, &now)?;
            }
            let object = summary(tx, &require_object(tx, o.id)?)?;
            return Ok(Registered {
                object,
                created: false,
                registration: reg,
                missing_on_disk: req.missing_on_disk,
                deduplicated: false,
            });
        }

        let low_trust_reason = match actor.source {
            Source::Hook => ValidationReason::HookCapture,
            _ => ValidationReason::Unattributed,
        };
        let (id, created, nv, revive, provenance) = match existing {
            Some(o) => {
                let revive = matches!(o.status, Status::Cleaned | Status::Gone);
                let nv = if explicit {
                    false
                } else {
                    revive || o.needs_validation
                };
                // Resolve effective prior provenance BEFORE updating so legacy
                // `validation_reason = NULL` or imported rows cannot silently
                // downgrade into `hook-capture` on a later low-trust touch (Q1).
                let import = tx.newest_action(Action::Import)?;
                let prior_reason = scope::effective_validation_reason(tx, &o, import.as_ref())?;
                let was_imported = prior_reason == Some(ValidationReason::Imported);
                let validation_reason = if !nv {
                    None
                } else if revive {
                    Some(ValidationReason::Revived)
                } else {
                    prior_reason.or(Some(low_trust_reason))
                };
                let creation_sha = if revive {
                    req.creation_sha.clone()
                } else {
                    o.provenance
                        .creation_sha
                        .clone()
                        .or_else(|| req.creation_sha.clone())
                };
                let repo_common_dir = req
                    .repo_common_dir
                    .clone()
                    .or_else(|| o.provenance.repo_common_dir.clone());
                let creation_proving = if revive || was_imported {
                    req.creation_proving
                } else {
                    o.provenance.creation_proving || req.creation_proving
                };
                (
                    o.id,
                    false,
                    nv,
                    revive,
                    ObjectProvenance {
                        validation_reason,
                        creation_sha,
                        repo_common_dir,
                        creation_proving,
                    },
                )
            }
            None => {
                let id = tx.insert_object(&NewObject {
                    type_key: loc.type_key.to_owned(),
                    subtype: loc.subtype.clone(),
                    locator_key: loc.key.clone(),
                    locator_json: loc.json(),
                    status: Status::Active,
                    needs_validation: !explicit,
                    status_reason: "registered".to_owned(),
                    now: now.clone(),
                    planes: ObjectPlanes::ephemeral_unknown(),
                })?;
                (
                    id,
                    true,
                    !explicit,
                    false,
                    ObjectProvenance {
                        validation_reason: (!explicit).then_some(low_trust_reason),
                        creation_sha: req.creation_sha.clone(),
                        repo_common_dir: req.repo_common_dir.clone(),
                        creation_proving: req.creation_proving,
                    },
                )
            }
        };
        tx.set_provenance(id, &provenance)?;
        let reg = tx.insert_registration(id, actor.session_id(), actor.source, req.origin, &now)?;
        self.log(
            tx,
            actor,
            Action::Register,
            Some(id),
            &json!({"registration": reg, "source": actor.source, "created": created}),
            &now,
        )?;
        if let Some(body) = req.note {
            tx.insert_note(&NoteRow {
                object_id: id,
                session_id: actor.session_id(),
                body: body.to_owned(),
                created_at: now.clone(),
            })?;
            self.log(tx, actor, Action::Note, Some(id), &json!({}), &now)?;
        }
        for b in &req.blockers {
            self.insert_blocker(tx, actor, id, b, &now)?;
        }
        if revive {
            tx.set_close_metadata(id, &CloseMetadata::NONE)?;
        }
        let requested = revive.then_some((Status::Active, "registered again"));
        let object = Self::refresh(tx, id, requested, Some(nv), false, &now)?;
        Ok(Registered {
            object,
            created,
            registration: reg,
            missing_on_disk: req.missing_on_disk,
            deduplicated: false,
        })
    }

    fn scope_session(
        r: &dyn StoreRead,
        caller: &Caller,
        scope: Scope,
    ) -> Result<Option<Option<SessionId>>, BrotError> {
        if scope == Scope::All {
            return Ok(None);
        }
        Ok(match &caller.session {
            None => None,
            Some(SessionRef::Id(id)) => Some(r.session(*id)?.map(|s| s.id)),
            Some(SessionRef::Harness(h, hid)) => {
                Some(r.session_by_harness(&h.slug(), hid)?.map(|s| s.id))
            }
        })
    }

    /// Objects in scope: all with no calling session or `Scope::All`;
    /// none for an unknown session; else the D-21 walk (design §7).
    fn scoped_objects(
        r: &dyn StoreRead,
        caller: &Caller,
        scope: Scope,
    ) -> Result<Vec<ObjectRow>, BrotError> {
        match Self::scope_session(r, caller, scope)? {
            None => r.objects(None),
            Some(None) => Ok(Vec::new()),
            Some(Some(s)) => r.related_objects(s),
        }
    }

    /// `object list`: stored rows only (FR-STAT-5).
    ///
    /// # Errors
    /// Storage failure.
    pub fn object_list(
        &self,
        caller: &Caller,
        q: &ListQuery,
    ) -> Result<Vec<ObjectSummary>, BrotError> {
        let now_ts = (q.older_than.is_some() || q.past_sla_only).then(|| self.clock.now());
        let default_rec_cfg = crate::config::ReconcileConfig::default();
        let rec_cfg = q.reconcile_config.as_ref().unwrap_or(&default_rec_cfg);
        let mut rows = store::read(self.store, |r| {
            let import = r.newest_action(Action::Import)?;
            let marks = match Self::scope_session(r, caller, q.scope)? {
                Some(Some(s)) => scope::inferred_only(r, s)?,
                _ => std::collections::BTreeMap::new(),
            };
            Self::scoped_objects(r, caller, q.scope)?
                .iter()
                .filter(|o| {
                    if q.statuses.is_empty() {
                        if q.bypassed_only || q.unverified_close_only {
                            true
                        } else {
                            o.status.is_outstanding()
                        }
                    } else {
                        q.statuses.contains(&o.status)
                    }
                })
                .filter(|o| q.types.is_empty() || q.types.contains(&o.type_key))
                .filter(|o| !q.bypassed_only || o.close.bypass)
                .filter(|o| !q.unverified_close_only || o.needs_close_verification())
                .filter(|o| {
                    q.older_than.is_none_or(|min_age| {
                        now_ts
                            .and_then(|now| reconcile::age_since(&o.created_at, now))
                            .is_some_and(|a| a >= min_age)
                    })
                })
                .filter(|o| {
                    !q.past_sla_only
                        || now_ts.is_some_and(|now| reconcile::is_past_sla(o, rec_cfg, now))
                })
                .map(|o| {
                    let mut s = summary_with(r, o, import.as_ref())?;
                    s.via_inferred_link = marks.get(&o.id).cloned();
                    Ok(s)
                })
                .collect::<Result<Vec<_>, BrotError>>()
        })?;
        let rank = |s: Status| Status::ALL.iter().position(|x| *x == s);
        match q.sort {
            SortBy::Id => rows.sort_by_key(|o| o.id),
            SortBy::Status => rows.sort_by_key(|o| (rank(o.status), o.id)),
            SortBy::Updated => {
                rows.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
            }
        }
        Ok(rows)
    }

    /// `object view`.
    ///
    /// # Errors
    /// `BROT301` for an unknown object; storage failure.
    pub fn object_view(&self, id: ObjectId) -> Result<ObjectDetail, BrotError> {
        store::read(self.store, |r| {
            let o = require_object(r, id)?;
            let links = r.object_links(id)?;
            Ok(ObjectDetail {
                summary: summary(r, &o)?,
                locator_fields: serde_json::from_str(&o.locator_json).unwrap_or(Value::Null),
                registration_list: r
                    .registrations(id)?
                    .into_iter()
                    .map(|g| RegistrationView {
                        id: g.id,
                        session: g.session_id,
                        source: g.source,
                        origin: g.origin,
                        created_at: g.created_at,
                        seen_count: g.seen_count,
                        last_seen_at: g.last_seen_at,
                    })
                    .collect(),
                blockers: r.blockers(Some(id))?.into_iter().map(Into::into).collect(),
                depends_on: links
                    .iter()
                    .filter(|l| l.src == id)
                    .map(|l| l.dst)
                    .collect(),
                depended_on_by: links
                    .iter()
                    .filter(|l| l.dst == id)
                    .map(|l| l.src)
                    .collect(),
                notes: r
                    .notes(id)?
                    .into_iter()
                    .map(|n| NoteView {
                        session: n.session_id,
                        body: n.body,
                        created_at: n.created_at,
                    })
                    .collect(),
                history: r.actions(Some(id))?.into_iter().map(Into::into).collect(),
                delete_command: o
                    .commands
                    .delete_command
                    .as_deref()
                    .and_then(crate::cloud::stored_argv),
                check_command: o
                    .commands
                    .check_command
                    .as_deref()
                    .and_then(crate::cloud::stored_argv),
                check_timeout_ms: o.commands.check_timeout_ms,
            })
        })
    }

    /// `object update --status keep|active` (FR-OBJ-4): `keep` pins an
    /// `active`, `blocked`, or `ready` object; `active` unpins a `keep`
    /// object, deriving `active` or `blocked` from its open blockers.
    ///
    /// Unpinning makes an object cleanable again, so it takes the same trust
    /// as `object validate`; pinning is open to any caller.
    ///
    /// # Errors
    /// `BROT201` for another status; `BROT402` for an unpin by a `hook` or
    /// `unattributed` caller; `BROT301`; `BROT508` for a `cleaning`
    /// object (design §9); `BROT503` for any other current status the
    /// change does not apply to; storage failure.
    pub fn object_update(
        &self,
        caller: &Caller,
        id: ObjectId,
        status: Status,
    ) -> Result<ObjectSummary, BrotError> {
        let reason = match status {
            Status::Keep => "updated: keep",
            Status::Active => "updated: active",
            other => return Err(usage(format!("status {other} is set only by brot"))),
        };
        if status == Status::Active {
            require_explicit(caller, "unpin", id)?;
        }
        let now = self.now();
        store::write(self.store, |tx| {
            let current = require_object(tx, id)?.status;
            if status == Status::Keep {
                refuse_transition(current, pinnable(current), "pin", id)?;
            } else {
                refuse_transition(current, current == Status::Keep, "unpin", id)?;
            }
            let actor = self.actor(tx, caller, &now)?;
            self.log(
                tx,
                &actor,
                Action::Update,
                Some(id),
                &json!({"status": status}),
                &now,
            )?;
            Self::refresh(tx, id, Some((status, reason)), None, false, &now)
        })
    }

    /// `object note` (FR-OBJ-3).
    ///
    /// # Errors
    /// `BROT201` for empty text; `BROT301`; storage failure.
    pub fn object_note(
        &self,
        caller: &Caller,
        id: ObjectId,
        text: &str,
    ) -> Result<ObjectSummary, BrotError> {
        if text.trim().is_empty() {
            return Err(usage("the note is empty"));
        }
        let now = self.now();
        store::write(self.store, |tx| {
            require_object(tx, id)?;
            let actor = self.actor(tx, caller, &now)?;
            tx.insert_note(&NoteRow {
                object_id: id,
                session_id: actor.session_id(),
                body: text.to_owned(),
                created_at: now.clone(),
            })?;
            self.log(tx, &actor, Action::Note, Some(id), &json!({}), &now)?;
            Self::refresh(tx, id, None, None, false, &now)
        })
    }

    /// `object link --depends-on` (FR-OBJ-6).
    ///
    /// # Errors
    /// `BROT201` for a self-link; `BROT301`; storage failure.
    pub fn object_link(
        &self,
        caller: &Caller,
        id: ObjectId,
        depends_on: ObjectId,
    ) -> Result<ObjectSummary, BrotError> {
        if id == depends_on {
            return Err(usage("an object cannot depend on itself"));
        }
        let now = self.now();
        store::write(self.store, |tx| {
            require_object(tx, id)?;
            require_object(tx, depends_on)?;
            let actor = self.actor(tx, caller, &now)?;
            let added = tx.insert_object_link(id, depends_on, &now)?;
            self.log(
                tx,
                &actor,
                Action::Link,
                Some(id),
                &json!({"depends_on": depends_on, "added": added}),
                &now,
            )?;
            Self::refresh(tx, id, None, None, false, &now)
        })
    }

    /// `object validate [--keep]` (FR-OBJ-5b): only an agent or a human
    /// validates, so a `hook` or `unattributed` caller is refused.
    ///
    /// `--keep` follows the `object update --status keep` pin rule.
    ///
    /// # Errors
    /// `BROT402` for a `hook` or `unattributed` caller; `BROT301`; `BROT508`
    /// for a `cleaning` object; `BROT503` for `--keep` on an object that is
    /// not `active`, `blocked`, or `ready`; storage failure.
    pub fn object_validate(
        &self,
        caller: &Caller,
        id: ObjectId,
        keep: bool,
    ) -> Result<ObjectSummary, BrotError> {
        let mut out = self.object_validate_many(caller, &[id], keep)?;
        out.pop()
            .ok_or_else(|| BrotError::new(ErrorCode::Unexpected, "missing validated object"))
    }

    /// `object validate <id>...` (FR-OBJ-5b): clear `needs_validation` for one
    /// or more objects atomically in a single transaction, deduplicating repeat
    /// IDs while preserving first-seen order.
    ///
    /// # Errors
    /// `BROT201` if `ids` is empty; `BROT402` for a `hook` or `unattributed`
    /// caller; `BROT301`; `BROT508` for a `cleaning` object; `BROT503` for
    /// `--keep` on an object that is not `active`, `blocked`, or `ready`;
    /// storage failure.
    pub fn object_validate_many(
        &self,
        caller: &Caller,
        ids: &[ObjectId],
        keep: bool,
    ) -> Result<Vec<ObjectSummary>, BrotError> {
        let Some(&first) = ids.first() else {
            return Err(usage("object validate requires at least one object ID"));
        };
        require_explicit(caller, "validate", first)?;
        let mut unique = Vec::with_capacity(ids.len());
        for &id in ids {
            if !unique.contains(&id) {
                unique.push(id);
            }
        }
        let now = self.now();
        store::write(self.store, |tx| {
            let mut summaries = Vec::with_capacity(unique.len());
            let mut actor: Option<Actor> = None;
            for &id in &unique {
                let current = require_object(tx, id)?.status;
                if keep {
                    refuse_transition(current, pinnable(current), "validate --keep", id)?;
                } else {
                    refuse_cleaning(current, "validate", id)?;
                }
                let act = match &actor {
                    Some(a) => a,
                    None => {
                        let a = self.actor(tx, caller, &now)?;
                        actor.insert(a)
                    }
                };
                self.log(
                    tx,
                    act,
                    Action::Validate,
                    Some(id),
                    &json!({"keep": keep}),
                    &now,
                )?;
                let requested = keep.then_some((Status::Keep, "validated: keep"));
                summaries.push(Self::refresh(tx, id, requested, Some(false), false, &now)?);
            }
            Ok(summaries)
        })
    }

    /// `object mark-cleaned` (FR-OBJ-12): verify where possible, record the
    /// result either way. An object found still present keeps its status,
    /// except a `gone` cloud object whose check command says it exists,
    /// which returns to its computed status (P09-T10; needing validation
    /// when the caller is unattributed); either way the call fails with
    /// `BROT503` after the check is recorded. A
    /// pinned (`keep`) or `cleaning` object is refused before anything is
    /// written, whoever the caller is, so mark-cleaned cannot drop a pin.
    ///
    /// # Errors
    /// `BROT301`; `BROT508` for a `cleaning` object; `BROT503` for a `keep`
    /// or `quarantined` object or when the object still exists; storage
    /// failure.
    pub fn object_mark_cleaned(
        &self,
        caller: &Caller,
        id: ObjectId,
        note: Option<&str>,
        checks: Checks<'_>,
    ) -> Result<MarkCleaned, BrotError> {
        // Resolve the caller first, read-only, so an unknown session fails
        // before a check command runs: a run must always be logged
        // (FR-CLOUD-7f), and its log names the caller.
        let row = store::read(self.store, |r| {
            doctor::observed_actor(r, caller)?;
            require_object(r, id)
        })?;
        // Refuse before any check command runs (FR-CLOUD-6): the write below
        // would refuse anyway.
        refuse_cleaning(row.status, "mark-cleaned", id)?;
        if row.status == Status::Keep {
            return Err(pinned_refusal(id));
        }
        let t = self.types.get(&row.type_key)?;
        let loc = Locator::from_stored(
            t.key(),
            row.subtype.clone(),
            &row.locator_key,
            &row.locator_json,
        )?;
        // A cloud object with a check command is verified by running it
        // first (FR-CLOUD-5, 6; FR-OBJ-12); its `check-run` is logged in
        // its own write.
        let stored = if cloud::has_check(&row) {
            crate::cloud::CheckCommand::from_stored(&row.commands)
        } else {
            None
        };
        let ran_check = matches!(stored, Some(Ok(_))) && matches!(checks, Checks::Run(..));
        let (found, check_refused) = match stored {
            None => (t.locate(&loc, &self.ports)?, None),
            Some(Err(why)) => (Existence::Unknown(why), None),
            Some(Ok(check)) => match checks {
                Checks::Run(port, notice) => {
                    self.run_check((port, notice), caller, id, &check, "mark-cleaned", true)?
                }
                Checks::Skip(why) => (Existence::Unknown(why.to_owned()), None),
            },
        };
        let (verified, why) = match found {
            Existence::Gone => (Verified::Gone, "mark-cleaned: verified gone".to_owned()),
            Existence::Unknown(r) => (Verified::Unverifiable, format!("mark-cleaned: {r}")),
            Existence::Exists => (Verified::Exists, String::new()),
        };
        let now = self.now();
        let was_revived = std::cell::Cell::new(false);
        let outcome = store::write(self.store, |tx| {
            let current = require_object(tx, id)?.status;
            refuse_cleaning(current, "mark-cleaned", id)?;
            if current == Status::Quarantined {
                return Err(BrotError::new(
                    ErrorCode::NotCleanable,
                    format!("{id} is quarantined; it cannot be marked cleaned"),
                )
                .with_hint(format!(
                    "purge it instead with 'brot quarantine purge {id}', or restore it with 'brot object restore {id}'"
                )));
            }
            if current == Status::Keep {
                return Err(pinned_refusal(id));
            }
            let actor = self.actor(tx, caller, &now)?;
            if let Some(body) = note {
                tx.insert_note(&NoteRow {
                    object_id: id,
                    session_id: actor.session_id(),
                    body: body.to_owned(),
                    created_at: now.clone(),
                })?;
                self.log(tx, &actor, Action::Note, Some(id), &json!({}), &now)?;
            }
            self.log(
                tx,
                &actor,
                Action::CleanManual,
                Some(id),
                &json!({"verified": verified}),
                &now,
            )?;
            // A `gone` cloud object whose check command says it exists was
            // marked gone wrongly: it returns to its computed status, so
            // `object clean` takes it again (P09-T10). Only that answer
            // revives it.
            let revived = verified == Verified::Exists && current == Status::Gone && ran_check;
            was_revived.set(revived);
            let cur = require_object(tx, id)?;
            let mut next_planes = cur.planes.clone();
            let requested_reason = if revived {
                next_planes.intent = Intent::Ephemeral;
                next_planes.ledger_state = LedgerState::None;
                next_planes.observed_state = ObservedState::Exists;
                next_planes.observed_confidence = Some(ObservedConfidence::Verified);
                next_planes.observed_reason = Some(REVIVED.to_owned());
                next_planes.observed_at = Some(now.clone());
                Some(REVIVED)
            } else {
                match verified {
                    Verified::Gone => {
                        next_planes.intent = Intent::Ephemeral;
                        next_planes.ledger_state = LedgerState::Disposed;
                        next_planes.observed_state = ObservedState::Absent;
                        next_planes.observed_confidence = Some(ObservedConfidence::Verified);
                        next_planes.observed_reason = Some(why.clone());
                        next_planes.observed_at = Some(now.clone());
                        Some(why.as_str())
                    }
                    Verified::Unverifiable => {
                        next_planes.intent = Intent::Ephemeral;
                        next_planes.ledger_state = LedgerState::Disposed;
                        if cur.is_pending_unverified_close() {
                            next_planes.observed_state = ObservedState::Unknown;
                            next_planes.observed_confidence = None;
                            next_planes.observed_reason = None;
                            next_planes.observed_at = None;
                        }
                        Some(why.as_str())
                    }
                    Verified::Exists => None,
                }
            };
            // The check stamps `status_checked_at` only when it confirms
            // the stored status; a change to `cleaned` stamps it anyway.
            let confirms = revived
                || match verified {
                    Verified::Gone => true,
                    Verified::Exists => !matches!(current, Status::Cleaned | Status::Gone),
                    Verified::Unverifiable => false,
                };
            // Preserve an existing `unverified` close guard when `mark-cleaned`
            // runs on an object awaiting close verification (whether already
            // `cleaned` or live pending-unverified) and gets `Unverifiable`.
            let preserve_unverified = (current == Status::Cleaned
                || cur.needs_close_verification())
                && verified == Verified::Unverifiable;
            if revived || (verified != Verified::Exists && !preserve_unverified) {
                tx.set_close_metadata(id, &CloseMetadata::NONE)?;
            }
            // A revival by an unattributed caller needs validation, as any
            // write by such a caller does (design §5; P09 review m4).
            let flag = (revived && caller.source == Source::Unattributed).then_some(true);
            if flag == Some(true) {
                tx.set_provenance(
                    id,
                    &ObjectProvenance {
                        validation_reason: Some(ValidationReason::Revived),
                        ..cur.provenance
                    },
                )?;
            }
            Ok(MarkCleaned {
                object: Self::refresh_planes(
                    tx,
                    id,
                    next_planes,
                    requested_reason,
                    flag,
                    confirms,
                    &now,
                )?,
                verified,
                check_refused: check_refused.clone(),
            })
        })?;
        if was_revived.get() {
            return Err(BrotError::new(
                ErrorCode::NotCleanable,
                format!(
                    "{id} was marked gone, but its check command says it exists; it is {} \
                     again and the check was recorded",
                    outcome.object.status
                ),
            )
            .with_hint(if outcome.object.needs_validation {
                // An unattributed revival needs validation first, which
                // only an agent or a human may give.
                format!(
                    "from an agent session or a terminal (or with --session <id> of a live \
                     session), run 'brot object validate {id}', then delete it with the command 'brot object clean {id}' prints, then retry"
                )
            } else {
                format!("delete it with the command 'brot object clean {id}' prints, then retry")
            }));
        }
        if verified == Verified::Exists {
            return Err(BrotError::new(
                ErrorCode::NotCleanable,
                format!(
                    "{id} still exists at {}; the check was recorded",
                    loc.display()
                ),
            )
            .with_hint(match (t.key(), loc.fields.get("remote")) {
                ("cloud", _) => format!(
                    "its check command says it still exists; delete it first (see 'brot object \
                     clean {id}'), then retry"
                ),
                ("branch", Some(remote)) => format!(
                    "the remote-tracking ref may be stale; run 'git fetch --prune {remote}' in {}, then retry",
                    loc.fields.get("repo").map_or("the repository", String::as_str)
                ),
                _ => format!("clean it first, or run 'brot object view {id}'"),
            }));
        }
        Ok(outcome)
    }

    /// `blocker add` (FR-OBJ-6, 7, 7a).
    ///
    /// # Errors
    /// `BROT201` for an invalid spec; `BROT101` for a relative path with no
    /// readable `cwd`; `BROT301`; `BROT508` for a `cleaning` object; storage
    /// failure.
    pub fn blocker_add<'c>(
        &self,
        caller: &Caller,
        object: ObjectId,
        spec: &BlockerSpec,
        cwd: impl Into<Option<&'c Path>>,
    ) -> Result<BlockerView, BrotError> {
        let b = self.new_blocker(spec, cwd.into())?;
        let now = self.now();
        store::write(self.store, |tx| {
            refuse_cleaning(
                require_object(tx, object)?.status,
                "add a blocker to",
                object,
            )?;
            let actor = self.actor(tx, caller, &now)?;
            let id = self.insert_blocker(tx, &actor, object, &b, &now)?;
            Self::refresh(tx, object, None, None, false, &now)?;
            tx.blocker(id)?
                .map(Into::into)
                .ok_or_else(|| not_found(format!("blocker {id}")))
        })
    }

    /// `blocker list`: open blockers on objects in scope, `agent` kind
    /// first (FR-OBJ-7d).
    ///
    /// # Errors
    /// Storage failure.
    pub fn blocker_list(
        &self,
        caller: &Caller,
        scope: Scope,
    ) -> Result<Vec<BlockerView>, BrotError> {
        let mut out = store::read(self.store, |r| {
            // A hold on a finished object is kept but not listed: it applies
            // again if the object returns (P07-T12).
            let objects: Vec<ObjectId> = Self::scoped_objects(r, caller, scope)?
                .iter()
                .filter(|o| !matches!(o.status, Status::Cleaned | Status::Gone))
                .map(|o| o.id)
                .collect();
            Ok(r.blockers(None)?
                .into_iter()
                .filter(|b| b.state == BlockerState::Open && objects.contains(&b.object_id))
                .map(BlockerView::from)
                .collect::<Vec<_>>())
        })?;
        out.sort_by_key(|b| (b.kind != BlockerKind::Agent, b.id));
        Ok(out)
    }

    /// `blocker resolve` (FR-OBJ-7b). An open or `satisfied` blocker
    /// becomes `resolved` and is never evaluated again; resolving a
    /// resolved blocker changes nothing.
    ///
    /// # Errors
    /// `BROT301`; storage failure.
    pub fn blocker_resolve(
        &self,
        caller: &Caller,
        id: BlockerId,
        note: Option<&str>,
    ) -> Result<BlockerView, BrotError> {
        let now = self.now();
        store::write(self.store, |tx| {
            let b = tx
                .blocker(id)?
                .ok_or_else(|| not_found(format!("blocker {id}")))?;
            if b.state != BlockerState::Resolved {
                let actor = self.actor(tx, caller, &now)?;
                tx.resolve_blocker(id, actor.session_id(), note, &now)?;
                self.log(
                    tx,
                    &actor,
                    Action::BlockerResolve,
                    Some(b.object_id),
                    &json!({"blocker": id, "note": note}),
                    &now,
                )?;
                Self::refresh(tx, b.object_id, None, None, false, &now)?;
            }
            tx.blocker(id)?
                .map(Into::into)
                .ok_or_else(|| not_found(format!("blocker {id}")))
        })
    }

    /// `session list`.
    ///
    /// # Errors
    /// Storage failure.
    pub fn session_list(&self) -> Result<Vec<SessionSummary>, BrotError> {
        store::read(self.store, |r| {
            r.sessions()?
                .into_iter()
                .map(|s| session_summary(r, s))
                .collect()
        })
    }

    /// `session view`.
    ///
    /// # Errors
    /// `BROT301`; storage failure.
    pub fn session_view(&self, session: &SessionRef) -> Result<SessionDetail, BrotError> {
        store::read(self.store, |r| {
            let row = match session {
                SessionRef::Id(id) => r.session(*id)?,
                SessionRef::Harness(h, hid) => r.session_by_harness(&h.slug(), hid)?,
            }
            .ok_or_else(|| not_found("such session"))?;
            let id = row.id;
            Ok(SessionDetail {
                links: r
                    .session_links(id)?
                    .into_iter()
                    .map(|l| SessionLinkView {
                        src: l.src,
                        dst: l.dst,
                        kind: l.kind,
                        link_source: l.link_source,
                        rule: l.rule,
                    })
                    .collect(),
                object_ids: r.objects(Some(id))?.iter().map(|o| o.id).collect(),
                summary: session_summary(r, row)?,
            })
        })
    }
}

mod db;

pub use db::{ImportReport, KeptView, PruneReport, PruneRequest};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{FakeFs, FakeGit, FixedClock};
    use crate::store::InMemoryStore;
    use crate::types::builtin_registry;

    const PATH: &str = "/Users/s/tmp/out.csv";

    struct World {
        store: InMemoryStore,
        types: TypeRegistry,
        fs: FakeFs,
        git: FakeGit,
        clock: FixedClock,
        host: HostFacts,
    }

    impl World {
        fn new() -> Self {
            let fs = FakeFs::new();
            fs.dir("/Users/s/tmp").file(PATH);
            Self {
                store: InMemoryStore::new(),
                types: builtin_registry(),
                fs,
                git: FakeGit::new(),
                clock: FixedClock::default_start(),
                host: HostFacts {
                    hostname: "host-a".to_owned(),
                    os_user: "s".to_owned(),
                    brot_version: "0.2.0".to_owned(),
                },
            }
        }

        fn svc(&self) -> Services<'_> {
            Services {
                store: &self.store,
                types: &self.types,
                ports: Ports {
                    fs: &self.fs,
                    git: &self.git,
                },
                clock: &self.clock,
                host: &self.host,
            }
        }

        fn register(&self, source: Source) -> ObjectSummary {
            self.svc()
                .register(
                    &caller(source),
                    &RegisterRequest {
                        type_key: "file".to_owned(),
                        raw: RawLocator::new(PATH, "/Users/s"),
                        origin: "test".to_owned(),
                        note: None,
                        blockers: Vec::new(),
                    },
                )
                .unwrap()
                .object
        }

        fn object(&self, id: ObjectId) -> ObjectRow {
            store::read(&self.store, |r| require_object(r, id)).unwrap()
        }
    }

    fn seed_status(w: &World, id: ObjectId, status: Status) {
        store::write(&w.store, |tx| {
            let o = require_object(tx, id)?;
            let planes = o.planes.apply_status_transition(
                status,
                Some("seeded"),
                Some("2026-11-12T08:00:00.000Z"),
            );
            tx.set_status(
                id,
                &StatusUpdate {
                    status,
                    reason: "seeded".to_owned(),
                    needs_validation: o.needs_validation,
                    checked_at: "2026-11-12T08:00:00.000Z".to_owned(),
                    now: "2026-11-12T08:00:00.000Z".to_owned(),
                    planes,
                },
            )
        })
        .unwrap();
    }

    fn caller(source: Source) -> Caller {
        Caller {
            session: None,
            source,
        }
    }

    #[test]
    fn unattributed_hint_names_session_route() {
        let w = World::new();
        let id = w.register(Source::Hook).id;
        let e = w
            .svc()
            .object_validate(&caller(Source::Unattributed), id, false)
            .unwrap_err();
        assert_eq!(
            e.hint.as_deref(),
            Some(
                "run it from an agent session or a terminal, or pass --session <id> of a live \
                 session (see 'brot session list')"
            ),
        );
    }

    #[test]
    fn validate_refuses_hook_and_unattributed_callers() {
        let w = World::new();
        let id = w.register(Source::Hook).id;
        for source in [Source::Unattributed, Source::Hook] {
            let e = w
                .svc()
                .object_validate(&caller(source), id, false)
                .unwrap_err();
            assert_eq!(e.code, ErrorCode::TrustRefused, "{source}");
            assert!(
                e.message
                    .starts_with(&format!("{} {source} caller", source.article())),
                "{e:?}"
            );
            assert!(w.object(id).needs_validation, "{source}");
        }
        for source in [Source::Agent, Source::AgentRequested, Source::Human] {
            let w = World::new();
            let id = w.register(Source::Hook).id;
            let o = w.svc().object_validate(&caller(source), id, false).unwrap();
            assert!(!o.needs_validation, "{source}");
        }
    }

    #[test]
    fn update_allows_pin_only_from_live_and_unpin_only_from_keep() {
        for &current in Status::ALL.iter().filter(|s| **s != Status::Ready) {
            for target in [Status::Keep, Status::Active] {
                let w = World::new();
                let id = w.register(Source::Human).id;
                seed_status(&w, id, current);
                let result = w.svc().object_update(&caller(Source::Human), id, target);
                let allowed = match target {
                    Status::Keep => {
                        matches!(current, Status::Active | Status::Blocked)
                    }
                    _ => current == Status::Keep,
                };
                if allowed {
                    let o = result.unwrap();
                    assert_eq!(o.status, target, "{current} -> {target}");
                } else {
                    let e = result.unwrap_err();
                    let want = if current == Status::Cleaning {
                        ErrorCode::CleanClaimRefused
                    } else {
                        ErrorCode::NotCleanable
                    };
                    assert_eq!(e.code, want, "{current} -> {target}");
                    assert_eq!(w.object(id).status, current, "{current} -> {target}");
                }
            }
        }
    }

    fn clean_and_recreate(w: &World, id: ObjectId) {
        w.fs.remove(PATH);
        w.svc()
            .object_mark_cleaned(&caller(Source::Human), id, None, crate::service::NO_CHECKS)
            .unwrap();
        w.fs.file(PATH);
    }

    #[test]
    fn a_hook_or_unattributed_revival_needs_validation_again() {
        for source in [Source::Hook, Source::Unattributed] {
            let w = World::new();
            let id = w.register(Source::Human).id;
            clean_and_recreate(&w, id);
            let o = w.register(source);
            assert_eq!(o.status, Status::Active, "{source}");
            assert!(o.needs_validation, "{source}");
        }
    }

    #[test]
    fn other_re_registrations_keep_the_normal_validation_rule() {
        let w = World::new();
        let id = w.register(Source::Human).id;
        assert!(!w.register(Source::Hook).needs_validation, "live object");
        clean_and_recreate(&w, id);
        assert!(
            !w.register(Source::Agent).needs_validation,
            "explicit revival"
        );
    }

    #[test]
    fn only_status_changes_and_checks_confirm_the_status() {
        let w = World::new();
        let svc = w.svc();
        let human = caller(Source::Human);
        let first = w.register(Source::Human);
        let other = svc
            .register(
                &human,
                &RegisterRequest {
                    type_key: "pr".to_owned(),
                    raw: RawLocator::new("https://github.com/o/x/pull/12", "/Users/s"),
                    origin: "test".to_owned(),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .unwrap()
            .object;
        let id = first.id;
        let checked = first.status_checked_at.clone();

        let o = svc.object_note(&human, id, "a note").unwrap();
        assert_eq!(o.status_checked_at, checked, "note");
        assert!(o.updated_at > first.updated_at, "note bumps updated_at");
        let o = svc.object_link(&human, id, other.id).unwrap();
        assert_eq!(o.status_checked_at, checked, "link");
        let o = w.register(Source::Human);
        assert_eq!(o.status_checked_at, checked, "re-register");

        svc.blocker_add(
            &human,
            id,
            &BlockerSpec::Agent {
                text: "wait".to_owned(),
                reference: None,
            },
            Path::new("/Users/s"),
        )
        .unwrap();
        let after_block = w.object(id);
        assert_eq!(after_block.status, Status::Blocked);
        assert!(after_block.status_checked_at > checked, "status change");

        let o = svc.object_validate(&human, id, false).unwrap();
        assert_eq!(
            o.status_checked_at, after_block.status_checked_at,
            "validate runs no existence check"
        );
        assert!(o.updated_at > after_block.updated_at, "validate is a write");
    }

    #[test]
    fn unpin_needs_an_agent_or_human_but_pin_is_open_to_all() {
        for source in [Source::Unattributed, Source::Hook] {
            let w = World::new();
            let id = w.register(Source::Human).id;
            let o = w
                .svc()
                .object_update(&caller(source), id, Status::Keep)
                .unwrap();
            assert_eq!(o.status, Status::Keep, "{source} pins");
            let e = w
                .svc()
                .object_update(&caller(source), id, Status::Active)
                .unwrap_err();
            assert_eq!(e.code, ErrorCode::TrustRefused, "{source}");
            assert_eq!(w.object(id).status, Status::Keep, "{source}");
        }
        for source in [Source::Agent, Source::AgentRequested, Source::Human] {
            let w = World::new();
            let id = w.register(Source::Human).id;
            seed_status(&w, id, Status::Keep);
            let o = w
                .svc()
                .object_update(&caller(source), id, Status::Active)
                .unwrap();
            assert_eq!(o.status, Status::Active, "{source}");
        }
    }

    #[test]
    fn validate_keep_follows_the_pin_rule() {
        for &current in Status::ALL.iter().filter(|s| **s != Status::Ready) {
            let w = World::new();
            let id = w.register(Source::Hook).id;
            seed_status(&w, id, current);
            let result = w.svc().object_validate(&caller(Source::Human), id, true);
            if matches!(current, Status::Active | Status::Blocked) {
                assert_eq!(result.unwrap().status, Status::Keep, "{current}");
            } else {
                let want = if current == Status::Cleaning {
                    ErrorCode::CleanClaimRefused
                } else {
                    ErrorCode::NotCleanable
                };
                assert_eq!(result.unwrap_err().code, want, "{current}");
                let o = w.object(id);
                assert_eq!(o.status, current, "{current}");
                assert!(o.needs_validation, "{current}");
            }
        }
    }

    #[test]
    fn validate_and_blocker_add_refuse_a_cleaning_object() {
        let w = World::new();
        let human = caller(Source::Human);
        let id = w.register(Source::Hook).id;
        seed_status(&w, id, Status::Cleaning);
        let e = w.svc().object_validate(&human, id, false).unwrap_err();
        assert_eq!(e.code, ErrorCode::CleanClaimRefused);
        assert!(w.object(id).needs_validation);
        let e = w
            .svc()
            .blocker_add(
                &human,
                id,
                &BlockerSpec::Agent {
                    text: "wait".to_owned(),
                    reference: None,
                },
                Path::new("/Users/s"),
            )
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::CleanClaimRefused);
        let blockers = store::read(&w.store, |r| r.blockers(Some(id))).unwrap();
        assert!(blockers.is_empty());
        assert_eq!(w.object(id).status, Status::Cleaning);
    }

    #[test]
    fn a_hook_revival_of_a_gone_object_needs_validation_again() {
        let w = World::new();
        let id = w.register(Source::Human).id;
        seed_status(&w, id, Status::Gone);
        assert!(!w.object(id).needs_validation);
        let o = w.register(Source::Hook);
        assert_eq!(o.status, Status::Active);
        assert!(o.needs_validation);
    }

    #[test]
    fn unpinning_an_object_with_open_blockers_derives_blocked() {
        let w = World::new();
        let human = caller(Source::Human);
        let id = w.register(Source::Human).id;
        w.svc()
            .blocker_add(
                &human,
                id,
                &BlockerSpec::Agent {
                    text: "wait".to_owned(),
                    reference: None,
                },
                Path::new("/Users/s"),
            )
            .unwrap();
        let o = w.svc().object_update(&human, id, Status::Keep).unwrap();
        assert_eq!(o.status, Status::Keep);
        let o = w.svc().object_update(&human, id, Status::Active).unwrap();
        assert_eq!(o.status, Status::Blocked);
        assert_eq!(o.status_reason, "1 open blocker");
    }

    #[test]
    fn mark_cleaned_finding_the_object_present_stamps_the_check() {
        let w = World::new();
        let before = w.register(Source::Human);
        let e = w
            .svc()
            .object_mark_cleaned(
                &caller(Source::Human),
                before.id,
                None,
                crate::service::NO_CHECKS,
            )
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::NotCleanable);
        let after = w.object(before.id);
        assert_eq!(after.status, before.status);
        assert_eq!(after.status_reason, before.status_reason);
        assert!(after.status_checked_at > before.status_checked_at);
        assert_eq!(after.status_checked_at, after.updated_at);
    }

    #[test]
    fn a_remote_branch_that_still_exists_hints_at_pruning() {
        use crate::fakes::FakeRepo;
        let w = World::new();
        w.fs.dir("/r/x").dir("/r/x/.git");
        w.git.repo(FakeRepo {
            common_dir: "/r/x/.git".into(),
            worktrees: vec!["/r/x".into()],
            remotes: [(
                "origin".to_owned(),
                "https://example.com/o/x.git".to_owned(),
            )]
            .into(),
            refs: ["refs/remotes/origin/feat".to_owned()].into(),
        });
        let mut raw = RawLocator::new("feat", "/r/x");
        raw.remote = Some("origin".to_owned());
        let id = w
            .svc()
            .register(
                &caller(Source::Human),
                &RegisterRequest {
                    type_key: "branch".to_owned(),
                    raw,
                    origin: "test".to_owned(),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .unwrap()
            .object
            .id;
        let err = w
            .svc()
            .object_mark_cleaned(&caller(Source::Human), id, None, crate::service::NO_CHECKS)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::NotCleanable);
        let hint = err.hint.unwrap();
        assert!(
            hint.contains("git fetch --prune origin") && hint.contains("/r/x/.git"),
            "{hint}"
        );
    }

    #[test]
    fn blocker_list_hides_holds_on_finished_objects_until_they_return() {
        let w = World::new();
        let svc = w.svc();
        let human = caller(Source::Human);
        let id = w.register(Source::Human).id;
        svc.blocker_add(
            &human,
            id,
            &BlockerSpec::Agent {
                text: "wait for demo".to_owned(),
                reference: None,
            },
            Path::new("/Users/s"),
        )
        .unwrap();
        assert_eq!(svc.blocker_list(&human, Scope::All).unwrap().len(), 1);

        w.fs.remove(PATH);
        svc.object_mark_cleaned(&human, id, None, crate::service::NO_CHECKS)
            .unwrap();
        assert_eq!(w.object(id).status, Status::Cleaned);
        assert!(
            svc.blocker_list(&human, Scope::All).unwrap().is_empty(),
            "a cleaned object's holds are not listed"
        );
        let view = svc.object_view(id).unwrap();
        assert_eq!(view.blockers.len(), 1, "object view still shows the hold");
        assert_eq!(
            view.blockers[0].state,
            BlockerState::Open,
            "the hold is kept"
        );

        seed_status(&w, id, Status::Gone);
        assert!(
            svc.blocker_list(&human, Scope::All).unwrap().is_empty(),
            "a gone object's holds are not listed"
        );

        w.fs.file(PATH);
        assert_eq!(
            w.register(Source::Human).status,
            Status::Blocked,
            "the hold applies again when the object returns"
        );
        assert_eq!(svc.blocker_list(&human, Scope::All).unwrap().len(), 1);
    }

    fn register_pr(w: &World) -> ObjectId {
        w.svc()
            .register(
                &caller(Source::Human),
                &RegisterRequest {
                    type_key: "pr".to_owned(),
                    raw: RawLocator::new("https://github.com/o/x/pull/12", "/Users/s"),
                    origin: "test".to_owned(),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .unwrap()
            .object
            .id
    }

    #[test]
    fn mark_cleaned_refuses_a_pinned_or_cleaning_object() {
        for current in [Status::Keep, Status::Cleaning] {
            for source in [Source::Unattributed, Source::Human] {
                let w = World::new();
                let id = register_pr(&w);
                seed_status(&w, id, current);
                let before = w.object(id);
                let actions = |w: &World| {
                    store::read(&w.store, |r| r.actions(Some(id)))
                        .unwrap()
                        .len()
                };
                let logged = actions(&w);
                let e = w
                    .svc()
                    .object_mark_cleaned(
                        &caller(source),
                        id,
                        Some("done"),
                        crate::service::NO_CHECKS,
                    )
                    .unwrap_err();
                if current == Status::Keep {
                    assert_eq!(e.code, ErrorCode::NotCleanable, "{source}");
                    let hint = e.hint.clone().unwrap_or_default();
                    assert!(
                        hint.contains(&format!("brot object update {id} --status active")),
                        "{hint}"
                    );
                } else {
                    assert_eq!(e.code, ErrorCode::CleanClaimRefused, "{source}");
                }
                assert_eq!(w.object(id), before, "{current} {source}: nothing written");
                assert_eq!(actions(&w), logged, "{current} {source}: nothing logged");
                let notes = store::read(&w.store, |r| r.notes(id)).unwrap();
                assert!(notes.is_empty(), "{current} {source}");
            }
        }
    }

    #[test]
    fn mark_cleaned_still_cleans_a_live_object() {
        for current in [Status::Active, Status::Blocked] {
            let w = World::new();
            let id = register_pr(&w);
            seed_status(&w, id, current);
            let out = w
                .svc()
                .object_mark_cleaned(&caller(Source::Human), id, None, crate::service::NO_CHECKS)
                .unwrap();
            assert_eq!(out.object.status, Status::Cleaned, "{current}");
            assert_eq!(out.verified, Verified::Unverifiable, "{current}");
        }
    }

    #[test]
    fn mark_cleaned_stamps_only_a_check_that_confirms_the_stored_status() {
        let human = caller(Source::Human);

        // A file found present again contradicts a stored `cleaned`.
        let w = World::new();
        let id = w.register(Source::Human).id;
        clean_and_recreate(&w, id);
        let cleaned = w.object(id);
        assert_eq!(cleaned.status, Status::Cleaned);
        let e = w
            .svc()
            .object_mark_cleaned(&human, id, None, crate::service::NO_CHECKS)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::NotCleanable);
        let after = w.object(id);
        assert_eq!(after.status, Status::Cleaned);
        assert_eq!(
            after.status_checked_at, cleaned.status_checked_at,
            "exists vs cleaned"
        );

        // A file verified gone again confirms a stored `cleaned`.
        w.fs.remove(PATH);
        let out = w
            .svc()
            .object_mark_cleaned(&human, id, None, crate::service::NO_CHECKS)
            .unwrap();
        assert_eq!(out.verified, Verified::Gone);
        assert!(
            out.object.status_checked_at > after.status_checked_at,
            "gone confirms"
        );

        // An unverifiable PR confirms nothing once it is already cleaned.
        let w = World::new();
        let pr = register_pr(&w);
        let first = w
            .svc()
            .object_mark_cleaned(&human, pr, None, crate::service::NO_CHECKS)
            .unwrap();
        assert_eq!(first.object.status, Status::Cleaned);
        let again = w
            .svc()
            .object_mark_cleaned(&human, pr, None, crate::service::NO_CHECKS)
            .unwrap();
        assert_eq!(again.verified, Verified::Unverifiable);
        assert_eq!(
            again.object.status_checked_at, first.object.status_checked_at,
            "unverifiable"
        );
        assert!(again.object.updated_at > first.object.updated_at);
    }

    // Lane A (P05-T10): the registration and mark-cleaned guards.

    fn register_at(
        w: &World,
        type_key: &str,
        path: &str,
        blockers: Vec<BlockerSpec>,
    ) -> Result<Registered, BrotError> {
        w.svc().register(
            &caller(Source::Human),
            &RegisterRequest {
                type_key: type_key.to_owned(),
                raw: RawLocator::new(path, "/Users/s"),
                origin: "test".to_owned(),
                note: None,
                blockers,
            },
        )
    }

    /// Claim `id` the way step 10a does: `cleaning` plus its claim row.
    fn claim(w: &World, id: ObjectId) {
        store::write(&w.store, |tx| {
            tx.insert_claim(&crate::model::ClaimRow {
                object_id: id,
                leader_id: id,
                prior_status: Status::Active,
                prior_reason: "registered".to_owned(),
                session_id: None,
                mode: None,
                backup_ref: None,
                effect_started_at: None,
                created_at: "2026-11-12T08:00:00.000Z".to_owned(),
            })
        })
        .unwrap();
        seed_status(w, id, Status::Cleaning);
    }

    fn agent_blocker() -> BlockerSpec {
        BlockerSpec::Agent {
            text: "wait".to_owned(),
            reference: None,
        }
    }

    /// P05-TS09: every guarded writer refuses with `BROT508` against a
    /// `cleaning` object, and writes nothing.
    #[test]
    fn ts09_guarded_writers_refuse_a_cleaning_object() {
        let w = World::new();
        let id = w.register(Source::Human).id;
        claim(&w, id);
        let human = caller(Source::Human);
        let svc = w.svc();
        let results: Vec<(&str, Result<(), BrotError>)> = vec![
            (
                "blocker add",
                svc.blocker_add(&human, id, &agent_blocker(), None)
                    .map(|_| ()),
            ),
            (
                "validate",
                svc.object_validate(&human, id, false).map(|_| ()),
            ),
            (
                "validate --keep",
                svc.object_validate(&human, id, true).map(|_| ()),
            ),
            (
                "update keep",
                svc.object_update(&human, id, Status::Keep).map(|_| ()),
            ),
            (
                "update active",
                svc.object_update(&human, id, Status::Active).map(|_| ()),
            ),
            (
                "mark-cleaned",
                svc.object_mark_cleaned(&human, id, None, crate::service::NO_CHECKS)
                    .map(|_| ()),
            ),
            (
                "register",
                register_at(&w, "file", PATH, Vec::new()).map(|_| ()),
            ),
            (
                "register --blocked-by",
                register_at(&w, "file", PATH, vec![agent_blocker()]).map(|_| ()),
            ),
        ];
        for (what, r) in results {
            assert_eq!(r.unwrap_err().code, ErrorCode::CleanClaimRefused, "{what}");
        }
        assert_eq!(w.object(id).status, Status::Cleaning);
        let regs = store::read(&w.store, |r| r.registrations(id)).unwrap();
        assert_eq!(regs.len(), 1, "no registration was recorded");
    }

    /// P05-TS09: a new path, and a revival of a `cleaned` object, inside a
    /// `cleaning` object's roots refuse with `BROT508`; a path outside
    /// does not.
    #[test]
    fn ts09_registration_inside_a_cleaning_root_refuses() {
        let w = World::new();
        w.fs.dir("/Users/s/tmp/job")
            .file("/Users/s/tmp/job/a.txt")
            .file("/Users/s/tmp/b.txt");
        let old = register_at(&w, "file", "/Users/s/tmp/job/a.txt", Vec::new())
            .unwrap()
            .object
            .id;
        seed_status(&w, old, Status::Cleaned);
        let dir = register_at(&w, "directory", "/Users/s/tmp/job", Vec::new())
            .unwrap()
            .object
            .id;
        claim(&w, dir);
        w.fs.file("/Users/s/tmp/job/new.txt");
        for p in ["/Users/s/tmp/job/new.txt", "/Users/s/tmp/job/a.txt"] {
            let e = register_at(&w, "file", p, Vec::new()).unwrap_err();
            assert_eq!(e.code, ErrorCode::CleanClaimRefused, "{p}");
        }
        assert_eq!(w.object(old).status, Status::Cleaned);
        assert!(register_at(&w, "file", "/Users/s/tmp/b.txt", Vec::new()).is_ok());
    }

    /// P05-T10 (design §9.4): a registration of a `quarantined` object is
    /// recorded and its status stays `quarantined`.
    #[test]
    fn t10_registering_a_quarantined_object_keeps_its_status() {
        let w = World::new();
        let id = w.register(Source::Human).id;
        seed_status(&w, id, Status::Quarantined);
        let r = register_at(&w, "file", PATH, vec![agent_blocker()]).unwrap();
        assert_eq!(r.object.status, Status::Quarantined);
        let regs = store::read(&w.store, |r| r.registrations(id)).unwrap();
        assert_eq!(regs.len(), 2);
    }

    /// P05-T10 (design §9.4): `mark-cleaned` on a `quarantined` object is
    /// `BROT503`, and names purge.
    #[test]
    fn t10_mark_cleaned_refuses_a_quarantined_object() {
        let w = World::new();
        let id = w.register(Source::Human).id;
        seed_status(&w, id, Status::Quarantined);
        w.fs.remove(PATH);
        let e = w
            .svc()
            .object_mark_cleaned(&caller(Source::Human), id, None, crate::service::NO_CHECKS)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::NotCleanable);
        assert!(e.hint.unwrap_or_default().contains("quarantine purge"));
        assert_eq!(w.object(id).status, Status::Quarantined);
    }

    /// P05-TS12: from P05, a directory as `file`, a file as `directory`
    /// and a linked worktree as `directory` are `BROT201`; a path that does
    /// not exist yet is accepted.
    #[test]
    fn ts12_registration_checks_the_type_on_disk() {
        let w = World::new();
        w.fs.dir("/Users/s/tmp/d")
            .dir("/Users/s/c/app/.git/worktrees/wt")
            .file("/Users/s/c/app/.git/worktrees/wt/commondir")
            .dir("/Users/s/tmp/wt")
            .file("/Users/s/tmp/wt/.git");
        w.git.repo(crate::fakes::FakeRepo {
            common_dir: "/Users/s/c/app/.git".into(),
            worktrees: vec!["/Users/s/c/app".into(), "/Users/s/tmp/wt".into()],
            ..crate::fakes::FakeRepo::default()
        });
        for (t, p) in [
            ("file", "/Users/s/tmp/d"),
            ("directory", PATH),
            ("directory", "/Users/s/tmp/wt"),
        ] {
            let e = register_at(&w, t, p, Vec::new()).unwrap_err();
            assert_eq!(e.code, ErrorCode::Usage, "{t} {p}");
        }
        assert!(register_at(&w, "file", "/Users/s/tmp/later.txt", Vec::new()).is_ok());
        assert!(register_at(&w, "directory", "/Users/s/tmp/later-dir", Vec::new()).is_ok());
        assert!(register_at(&w, "directory", "/Users/s/tmp/d", Vec::new()).is_ok());
        let objects = store::read(&w.store, |r| r.objects(None)).unwrap();
        assert_eq!(objects.len(), 3);
    }
}
