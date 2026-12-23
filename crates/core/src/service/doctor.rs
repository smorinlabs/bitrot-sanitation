//! `brot doctor` (design §8.3; FR-STAT-3, 9 amended by ADR-0001 Q5.A, 10;
//! FR-HOOK-18; NFR-STO-3).
//!
//! Every fact is gathered first, outside any transaction: blocker
//! evaluation (which may reach the network), session liveness, and
//! `locate`. The report is computed from those facts in memory. A
//! report-only run writes nothing at all — not even an `Action::Doctor` row
//! (FR-STAT-9 amended by ADR-0001 §3.2 / Q5.A) — and operates over a strictly
//! read-only store; `--fix` writes the computed corrections and its `doctor`
//! action in one transaction, re-checking each object's stored status there.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::json;

use super::cloud::{Checks, CloudChecks, NO_ON_DEMAND_SKIPS_CHECKS, REPORT_ONLY_SKIPS_CHECKS};
use super::doctor_hooks::{AttributionSection, HooksSection};
use super::evaluate::{
    Timed, evaluation_candidates, legacy_branch_blockers, next_state, object_cleaned,
};
use super::{
    Actor, CallerScope, Hint, Scope, Services, SessionLiveness, UNRESOLVED_ATTRIBUTION_KIND,
    not_found, require_object,
};
use crate::context::{Caller, SessionRef};
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    Action, BlockerId, BlockerRow, BlockerState, ConditionKind, Intent, LedgerState, ObjectId,
    ObjectPlanes, ObjectRow, ObservedConfidence, ObservedState, Status,
};
use crate::ports::{ForgePort, HarnessConfigPort, LivenessPort};
use crate::status::{StatusFacts, derive_status};
use crate::store::{self, StoreRead, StoreTx};
use crate::types::{Existence, Locator, Tri, display_locator, is_location_missing};

/// Filesystem types that are network filesystems (design §3.1: WAL needs
/// every process on one host). Compared case-insensitively.
const NETWORK_FILESYSTEMS: &[&str] = &[
    "nfs",
    "nfs4",
    "smbfs",
    "smb",
    "smb2",
    "smb3",
    "cifs",
    "afpfs",
    "webdav",
    "davfs",
    "fuse.davfs",
    "sshfs",
    "fuse.sshfs",
    "9p",
    "afs",
    "ceph",
    "glusterfs",
    "fuse.glusterfs",
    "lustre",
];

/// Whether `fstype` names a network filesystem.
#[must_use]
pub fn is_network_filesystem(fstype: &str) -> bool {
    let t = fstype.trim().to_ascii_lowercase();
    NETWORK_FILESYSTEMS.contains(&t.as_str())
}

/// The schema as `doctor` found it (design §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SchemaState {
    /// At this binary's version.
    Current,
    /// Behind: a report-only run reports it, `--fix` migrates.
    Behind,
    /// No database file yet: `--fix` creates it.
    Missing,
    /// Was behind (or missing); this `--fix` run migrated it.
    Migrated,
}

/// The schema version check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SchemaCheck {
    /// The version the database had when `doctor` started (0: no file).
    pub found: i64,
    /// The version this binary migrates to.
    pub latest: i64,
    /// What that means.
    pub state: SchemaState,
}

/// The database section of the report: where it is and its schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DatabaseCheck {
    /// The database file.
    pub path: String,
    /// The filesystem type it sits on, when the facade could tell.
    pub filesystem: Option<String>,
    /// Whether that is a network filesystem (design §3.1); `false` when
    /// the type is unknown.
    pub network: bool,
    /// The schema check.
    pub schema: SchemaCheck,
    /// This `--fix` run created the database file: it did not exist
    /// before (an existing empty file is a migration, not a creation).
    /// Absent when `false`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub created: bool,
}

impl DatabaseCheck {
    /// The section for a database at `path` on `filesystem`.
    #[must_use]
    pub fn new(path: impl Into<String>, filesystem: Option<String>, schema: SchemaCheck) -> Self {
        let network = filesystem.as_deref().is_some_and(is_network_filesystem);
        Self {
            path: path.into(),
            filesystem,
            network,
            schema,
            created: false,
        }
    }

    /// The same section, recording whether this run created the file.
    #[must_use]
    pub const fn with_created(mut self, created: bool) -> Self {
        self.created = created;
        self
    }
}

/// What `doctor` checks and whether it writes.
pub struct DoctorRequest<'a> {
    /// `--all` or the calling session's scope (the default).
    pub scope: Scope,
    /// `--object`: only this object.
    pub object: Option<ObjectId>,
    /// `--type`: only these types; empty means all.
    pub types: Vec<String>,
    /// `--fix`: write the corrections.
    pub fix: bool,
    /// `--discover`: list unregistered candidates (FR-STAT-3).
    pub discover: bool,
    /// Whether the `on-demand` evaluation trigger is configured (FR-STAT-5).
    pub evaluate: bool,
    /// `liveness.stale-after`.
    pub stale_after: jiff::SignedDuration,
    /// The forge, for checked blockers (NFR-2a).
    pub forge: &'a dyn ForgePort,
    /// Check commands, for cloud objects and `cloud-gone` (design §11).
    /// Used only with `fix`: a report-only run runs none, because every
    /// run is logged (FR-CLOUD-7f) and a report-only run writes nothing at
    /// all (FR-STAT-9 amended by ADR-0001 Q5.A).
    pub checks: Checks<'a>,
    /// Session liveness facts.
    pub liveness: &'a dyn LivenessPort,
    /// Prints one warning line on stderr (the FR-STAT-10 network warning).
    pub warn: &'a dyn Fn(&str),
    /// The database section, from the facade.
    pub database: DatabaseCheck,
    /// The harnesses' own configuration, read-only (design §10.5).
    pub harness_config: &'a dyn HarnessConfigPort,
    /// Whether a scope flag was given: the hook and attribution sections
    /// are machine-wide and say so.
    pub scoped: bool,
    /// The clean ports, for claim recovery under `--fix` (design §8.3);
    /// `None` where no recovery can run.
    pub clean: Option<&'a crate::ports::CleanPorts<'a>>,
    /// `--assume-lost <id> --reason <text>` (design §8.3).
    pub assume_lost: Option<(ObjectId, &'a str)>,
    /// Effective `[reconcile]` configuration for SLA & reconcile summary reporting.
    pub reconcile: Option<&'a crate::config::ReconcileConfig>,
}

/// Whether blockers were re-evaluated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvaluationCheck {
    /// Whether evaluation ran.
    pub ran: bool,
    /// How many checked blockers were evaluated.
    pub blockers: usize,
    /// Why it did not run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
}

/// One checked blocker as `doctor` evaluated it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlockerCheck {
    /// `blk_<n>`.
    pub id: BlockerId,
    /// The condition.
    pub condition: Option<ConditionKind>,
    /// Its reference.
    pub reference: Option<String>,
    /// `true`, `false`, or `unknown`.
    pub result: &'static str,
    /// Why, when the result carries a reason.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The stored state.
    pub stored: BlockerState,
    /// The state the result gives.
    pub computed: BlockerState,
}

/// One object in scope: stored and computed facts (FR-STAT-9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObjectCheck {
    /// `obj_<n>`.
    pub id: ObjectId,
    /// Type key.
    #[serde(rename = "type")]
    pub type_key: String,
    /// Locator without the type prefix.
    pub locator: String,
    /// Stored status.
    pub stored: Status,
    /// Status the facts give.
    pub computed: Status,
    /// Why the computed status is what it is.
    pub computed_reason: String,
    /// Stored `orphaned` flag.
    pub stored_orphaned: bool,
    /// `orphaned` as the liveness check gives it.
    pub computed_orphaned: bool,
    /// What `locate` found: `exists`, `gone`, or `unknown`.
    pub existence: &'static str,
    /// Why existence is unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub existence_reason: Option<String>,
    /// Checked blockers evaluated.
    pub blockers: Vec<BlockerCheck>,
    /// What would change (or changed, with `--fix`), and why.
    pub changes: Vec<String>,
    /// Facts reported but never changed by `doctor`.
    pub notes: Vec<String>,
    /// Whether `--fix` would write something for this object.
    pub fix_recommended: bool,
    /// Whether this run wrote it.
    pub fixed: bool,
}

/// An unregistered thing near registered objects (FR-STAT-3): a candidate
/// only, never registered by `doctor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Candidate {
    /// Type key.
    #[serde(rename = "type")]
    pub type_key: &'static str,
    /// Locator without the type prefix.
    pub locator: String,
    /// The command that would register it.
    pub register: String,
}

/// The `--discover` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DiscoverSection {
    /// Candidates, in discovery order.
    pub candidates: Vec<Candidate>,
    /// Repositories that could not be listed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

/// Objects stuck in `cleaning` (design §8.3), recovered by `--fix` from
/// their claim rows and phase markers ([`DoctorReport::recovery`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CleaningSection {
    /// The objects.
    pub objects: Vec<ObjectId>,
    /// How they are recovered, or why they cannot be in this run.
    pub recovery: &'static str,
}

/// A `branch-merged` blocker written before P03 (review D5): its stored
/// reference is the raw `--ref` text, without the repository and base, so
/// it evaluates `unknown` forever. Detected by the evaluation code's
/// [`legacy_branch_blockers`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LegacyBlocker {
    /// `blk_<n>`.
    pub id: BlockerId,
    /// The blocked object.
    pub object: ObjectId,
    /// The stored reference.
    pub reference: String,
    /// What to do about it.
    pub advice: String,
}

/// The report rows for the legacy blockers the evaluation code detects
/// ([`legacy_branch_blockers`]): one detector for both.
fn legacy_rows(found: Vec<super::BlockerView>) -> Vec<LegacyBlocker> {
    found
        .into_iter()
        .map(|b| LegacyBlocker {
            id: b.id,
            object: b.object,
            advice: format!(
                "written before P03 and never evaluated; resolve it with 'brot blocker \
                 resolve {}' and add it again with 'brot blocker add {} --condition \
                 branch-merged --ref <branch> --base <base>'",
                b.id, b.object
            ),
            reference: b.reference.unwrap_or_default(),
        })
        .collect()
}

/// How objects stuck in `cleaning` are recovered, in a report-only run.
pub const CLEANING_RECOVERY: &str = "'brot doctor --fix' would recover them from their claim \
     rows and phase markers; see the recovery lines (design §8.3)";

/// What a `--fix` run did with them.
const CLEANING_RECOVERED: &str = "this run applied claim recovery to them; see the recovery lines for what it did \
     (design §8.3)";

/// No object is in `cleaning`: claim recovery covers the whole machine
/// (owner decision 2026-11-15, P14), or the one `--object`.
const NO_CLEANING: &str = "no object is in cleaning; 'brot doctor --fix' recovers every one \
     on this machine, from any session";

/// Why this run cannot recover them: the clean environment (`<db-dir>`)
/// could not be resolved.
const NO_RECOVERY: &str =
    "recovery needs the database directory, which could not be resolved in this run";

/// The whole `doctor` report.
///
/// The per-harness hook and attribution sections of design §8.3
/// (FR-HOOK-5a, 9) are machine-wide, absent when the database was not
/// checked, and never count as changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorReport {
    /// Whether this run wrote corrections (`--fix`).
    pub fix: bool,
    /// Explicit scope indicator when missing attribution prevented default
    /// session scoping (`unresolved-attribution`); omitted otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<&'static str>,
    /// Actionable scope hints (for example `unresolved-attribution`); absent
    /// when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<Hint>,
    /// The database section.
    pub database: DatabaseCheck,
    /// Whether objects were checked: `false` when the schema is behind or
    /// the database is missing and this run does not migrate.
    pub checked: bool,
    /// Blocker evaluation.
    pub evaluation: EvaluationCheck,
    /// Every object in scope.
    pub objects: Vec<ObjectCheck>,
    /// Every `active` session, judged (design §10.4).
    pub sessions: Vec<SessionLiveness>,
    /// Objects stuck in `cleaning`.
    pub cleaning: CleaningSection,
    /// Claim recovery and the `held` rows (design §8.3): what `--fix` did
    /// or, report-only, would do; `--assume-lost` first. Absent when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub recovery: Vec<super::Recovered>,
    /// Brot-owned quarantine directories that are not empty and that no
    /// live row needs, left for a person (`--fix` only). Absent when empty.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub quarantine_left: Vec<String>,
    /// `--discover` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discover: Option<DiscoverSection>,
    /// `branch-merged` blockers from before P03; absent when none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub legacy_blockers: Vec<LegacyBlocker>,
    /// Hooks per harness (FR-HOOK-9); absent when not checked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hooks: Option<HooksSection>,
    /// Attribution per harness (FR-HOOK-5a); absent when not checked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution: Option<AttributionSection>,
    /// Machine-wide reconcile & SLA summary (read-only, zero I/O); absent when not checked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reconcile: Option<super::reconcile::ReconcileSummary>,
    /// Corrections recommended (or written, with `--fix`): objects plus
    /// sessions whose liveness changes.
    pub changes: usize,
}

impl DoctorReport {
    /// The report for a database `doctor` did not check because its schema
    /// is behind or it does not exist yet (design §4): nothing is read or
    /// written, and `--fix` migrates.
    #[must_use]
    pub fn unchecked(database: DatabaseCheck) -> Self {
        Self {
            fix: false,
            scope: None,
            hints: Vec::new(),
            database,
            checked: false,
            evaluation: EvaluationCheck {
                ran: false,
                blockers: 0,
                skipped: Some("the database was not checked".to_owned()),
            },
            objects: Vec::new(),
            sessions: Vec::new(),
            cleaning: CleaningSection {
                objects: Vec::new(),
                recovery: CLEANING_RECOVERY,
            },
            recovery: Vec::new(),
            quarantine_left: Vec::new(),
            discover: None,
            legacy_blockers: Vec::new(),
            hooks: None,
            attribution: None,
            reconcile: None,
            changes: 0,
        }
    }
}

impl DoctorReport {
    /// [`DoctorReport::unchecked`] for a machine with no database yet, plus
    /// the hook configuration, which is read from harness files and needs
    /// no store (design §8.3). No event counts exist, and no attribution.
    #[must_use]
    pub fn unchecked_with_hooks(database: DatabaseCheck, hooks: HooksSection) -> Self {
        Self {
            hooks: Some(hooks),
            ..Self::unchecked(database)
        }
    }

    /// Record explicit `unresolved-attribution` on an unchecked report when an
    /// unattributed caller omitted `--all` and `--object`.
    #[must_use]
    pub fn with_unresolved_attribution(mut self, unresolved: bool) -> Self {
        if unresolved {
            self.scope = Some(UNRESOLVED_ATTRIBUTION_KIND);
            self.hints = vec![Hint::unresolved_attribution()];
        }
        self
    }
}

/// Why a live object found missing becomes `gone`.
const GONE_REASON: &str = "found missing by doctor";

/// The computed status of an object stored as `stored` with `open` open
/// blockers after evaluation and `existence` from `locate`, its reason,
/// and a fact to report without changing anything.
///
/// Binding rules (design review, P03): only `active`, `blocked`, and
/// `ready` objects become `gone` when `locate` says gone; `keep`,
/// `quarantined`, `cleaning`, and `cleaned` never do, and a missing pinned
/// object is reported. `unknown` never changes a status. A `cleaned` or
/// `gone` object found present again is reported, not revived
/// (registering it again revives it). Everything else is
/// [`derive_status`], the function every writer uses.
fn compute_status(
    o: &ObjectRow,
    open: usize,
    existence: &Existence,
) -> (Status, String, Option<String>) {
    let stored = o.status;
    let confirming_pending_close = o.needs_close_verification()
        && matches!(existence, Existence::Gone)
        && stored != Status::Keep;
    let requested = if confirming_pending_close {
        Some(Status::Cleaned)
    } else {
        gone_request(stored, existence)
    };
    let candidate_planes = match requested {
        Some(Status::Cleaned) if confirming_pending_close => ObjectPlanes {
            intent: Intent::Ephemeral,
            observed_state: ObservedState::Absent,
            observed_confidence: Some(ObservedConfidence::Verified),
            observed_fingerprint: o.planes.observed_fingerprint.clone(),
            observed_reason: Some(GONE_REASON.to_owned()),
            observed_at: None,
            ledger_state: LedgerState::Disposed,
        },
        Some(target) => o
            .planes
            .apply_status_transition(target, Some(GONE_REASON), None),
        None => o.planes.clone(),
    };
    let (status, why) = derive_status(&StatusFacts {
        planes: &candidate_planes,
        current: stored,
        current_reason: &o.status_reason,
        requested_reason: requested.map(|_| GONE_REASON),
        open_blockers: open,
    });
    let note = match (stored, existence) {
        (Status::Keep, Existence::Gone) => Some(
            "missing: locate found it gone; a pinned (keep) object is never marked gone".to_owned(),
        ),
        (Status::Cleaned | Status::Gone, Existence::Exists) => Some(format!(
            "present again; doctor does not revive a {stored} object (register it again to track it)"
        )),
        (Status::Cleaning, _) => Some("stuck in cleaning".to_owned()),
        _ => None,
    };
    (status, why, note)
}

/// The one existence rule (design §2, §8.3 step 1; P05-TS18): only an
/// `active`, `blocked` or `ready` object found `Gone` becomes `gone`.
/// `doctor` and `object clean` stage 2 both use it.
pub(super) fn gone_request(stored: Status, existence: &Existence) -> Option<Status> {
    let live = matches!(stored, Status::Active | Status::Blocked | Status::Ready);
    (live && *existence == Existence::Gone).then_some(Status::Gone)
}

const fn existence_label(e: &Existence) -> &'static str {
    match e {
        Existence::Exists => "exists",
        Existence::Gone => "gone",
        Existence::Unknown(_) => "unknown",
    }
}

/// Whether `doctor` checks the existence of an object in `status` with its
/// check command: only where the result can change a status (§8.3), and
/// never for one a clean has claimed.
const fn existence_checked(status: Status) -> bool {
    matches!(status, Status::Active | Status::Blocked | Status::Ready)
}

/// The caller as recorded, without the writes [`Services::actor`] makes
/// (creating a first-seen session, reviving a presumed-dead one): a
/// report-only run writes nothing (FR-STAT-9 amended by ADR-0001 Q5.A), and
/// `--fix` writes only what its report showed.
pub(super) fn observed_actor(r: &dyn StoreRead, caller: &Caller) -> Result<Actor, BrotError> {
    let session = match &caller.session {
        None => None,
        Some(SessionRef::Id(id)) => Some(
            r.session(*id)?
                .ok_or_else(|| not_found(format!("session {id}")))?,
        ),
        Some(SessionRef::Harness(h, hid)) => r.session_by_harness(&h.slug(), hid)?,
    };
    Ok(Actor {
        session: session.map(|s| (s.id, s.harness)),
        source: caller.source,
    })
}

/// The command that registers a discovered candidate, quoted as every other
/// paste line is (`cloud::display_command`) and withheld by the same rule
/// (P09 review m2).
fn register_command(loc: &Locator) -> String {
    let field = |k: &str| loc.fields.get(k).map_or("", String::as_str);
    let argv: Vec<&str> = match loc.type_key {
        "worktree" => vec![field("path"), "--type", "worktree"],
        // The full ref after `--`: a name that looks like a ref or an
        // option registers as itself.
        "branch" => vec![
            "--type",
            "branch",
            "--repo",
            field("repo"),
            "--",
            field("ref"),
        ],
        other => vec![loc.display(), "--type", other],
    };
    let argv: Vec<String> = ["brot", "object", "register"]
        .into_iter()
        .chain(argv)
        .map(str::to_owned)
        .collect();
    crate::cloud::display_command(&argv).unwrap_or_else(|| {
        format!(
            "brot object register of this {} ({})",
            loc.type_key,
            crate::cloud::WITHHELD
        )
    })
}

/// What doctor's evaluation gives: the summary, the report's results in
/// blocker order, and the timed results `--fix` records.
type DoctorEvaluation = (EvaluationCheck, Vec<(BlockerRow, Tri)>, Vec<Timed>);

/// One object's gathered facts, kept for the `--fix` write.
struct Gathered {
    row: ObjectRow,
    existence: Existence,
    locator: Option<Locator>,
    /// Whether `existence` is the answer of the object's check command
    /// (design §11), not of `locate`.
    from_check: bool,
}

impl Services<'_> {
    /// `brot doctor` (design §8.3).
    ///
    /// 1. Gather, outside any transaction: the objects in scope, an
    ///    evaluation of their open and satisfied checked blockers (only when
    ///    the `on-demand` trigger is configured; with the whole machine in
    ///    scope the FR-STAT-10 warning is printed first), session liveness
    ///    (design §10.4), and `locate` for each object.
    /// 2. Compute each object's status with [`compute_status`] and report
    ///    what would change and why.
    /// 3. The caller's session is resolved read-only in both modes: it is
    ///    never created or revived, because `--session` is a scope flag
    ///    here (FR-STAT-10). Report-only writes nothing at all — zero
    ///    `Action::Doctor` rows (FR-STAT-9 amended by ADR-0001 §3.2 / Q5.A).
    ///    With `fix`: one transaction writes session liveness and `orphaned`,
    ///    the evaluation results (with a `blocker-evaluate` action per state
    ///    change, as `blocker evaluate` does), and the statuses, re-checking
    ///    each stored status first; it appends one `doctor-fix` action per
    ///    changed object and one `doctor` action for the run.
    ///
    /// Objects stuck in `cleaning`, and `quarantined` objects with a `held`
    /// row, go through claim recovery ([`Services::recover`]) under their
    /// lock: report-only shows what `--fix` would do; `--fix` does it,
    /// each object in its own transactions, before the status write, then
    /// sweeps the emptied quarantine directories. `--assume-lost` runs
    /// first, and its refusal fails the command. A failure to read
    /// one object (an unknown type, a malformed locator, a `locate` error)
    /// makes its existence unknown; the run goes on.
    ///
    /// # Errors
    /// `BROT301` for an unknown `--object` or calling session ID; the
    /// codes of `--assume-lost` (design §8.3); `BROT901` to `BROT903` after a
    /// signal between recoveries; storage failure.
    pub fn doctor(
        &self,
        caller: &Caller,
        req: &DoctorRequest<'_>,
    ) -> Result<DoctorReport, BrotError> {
        let mut recovery = Vec::new();
        if req.assume_lost.is_some() && !req.fix {
            return Err(BrotError::new(
                ErrorCode::Usage,
                "--assume-lost needs --fix",
            ));
        }
        let (rows, blockers, resolved_scope, legacy) = store::read(self.store, |r| {
            if let Some(SessionRef::Id(id)) = &caller.session {
                r.session(*id)?
                    .ok_or_else(|| not_found(format!("session {id}")))?;
            }
            let resolved_scope = match req.object {
                Some(_) => None,
                None => Some(Self::resolve_scope(r, caller, req.scope)?),
            };
            let rows: Vec<ObjectRow> = match req.object {
                Some(id) => vec![require_object(r, id)?],
                None => Self::scoped_objects(r, caller, req.scope)?,
            }
            .into_iter()
            .filter(|o| req.types.is_empty() || req.types.contains(&o.type_key))
            .collect();
            let ids: BTreeSet<ObjectId> = rows.iter().map(|o| o.id).collect();
            let blockers: Vec<BlockerRow> = r
                .blockers(None)?
                .into_iter()
                .filter(|b| ids.contains(&b.object_id))
                .collect();
            let legacy = legacy_rows(legacy_branch_blockers(r, &rows)?);
            Ok((rows, blockers, resolved_scope, legacy))
        })?;
        let whole_machine = resolved_scope == Some(CallerScope::All);
        let unresolved_attribution = resolved_scope == Some(CallerScope::UnresolvedAttribution);

        // Check commands run only with `--fix`, and only when on-demand
        // evaluation is configured: they are network checks (design §11).
        let checks = match (req.fix, req.evaluate) {
            (false, _) => Checks::Skip(REPORT_ONLY_SKIPS_CHECKS),
            (true, false) => Checks::Skip(NO_ON_DEMAND_SKIPS_CHECKS),
            (true, true) => req.checks,
        };
        let cloud = CloudChecks::new(checks, caller, "doctor", &rows);
        let (evaluation, results, timed) =
            self.doctor_evaluate(&rows, whole_machine, req, &cloud)?;
        let liveness = self.liveness_check(req.liveness, req.stale_after)?;
        let orphaned: BTreeSet<ObjectId> = liveness.orphaned.iter().copied().collect();

        // `--assume-lost` runs once the scope, the evaluation and liveness
        // are known (so a refusal there has written nothing), and before
        // the objects are located and recovered. Its refusal fails the
        // command; the rows it changed are read again.
        let mut rows = rows;
        if let Some((id, reason)) = req.assume_lost {
            let ports = req.clean.ok_or_else(|| {
                BrotError::new(
                    ErrorCode::Io,
                    format!("{id} cannot be recovered: {NO_RECOVERY}"),
                )
            })?;
            let done = self.recover(caller, id, ports, Some(reason))?;
            let members: Vec<ObjectId> = done.detail["members"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m.as_str()?.parse().ok())
                .collect();
            recovery.push(done);
            for row in &mut rows {
                if members.contains(&row.id) || row.id == id {
                    *row = store::read(self.store, |r| require_object(r, row.id))?;
                }
            }
        }

        let mut gathered: Vec<Gathered> = rows
            .into_iter()
            .map(|row| {
                let (mut existence, locator) = self.locate_row(&row);
                let mut from_check = false;
                // A cloud object's existence comes from its check command
                // (FR-CLOUD-6), under the same rules as evaluation: only
                // for an object its result could change (§8.3 status
                // rules), and none after a signal.
                if existence_checked(row.status)
                    && !req.forge.cancelled()
                    && !cloud.interrupted()
                    && let Some(found) = cloud.existence(self, &row)
                {
                    existence = found;
                    from_check = true;
                }
                Gathered {
                    row,
                    existence,
                    locator,
                    from_check,
                }
            })
            .collect();
        if req.forge.cancelled() || cloud.interrupted() {
            // `--assume-lost` may have committed above (review pass 4,
            // R4-N1: never say "nothing was written" after a commit).
            return Err(cloud.stopped(
                req.forge,
                if recovery.is_empty() {
                    "interrupted; nothing was written"
                } else {
                    "interrupted; the --assume-lost recovery was committed and nothing else \
                     was written; run the command again to finish"
                },
            ));
        }
        let mut objects: Vec<ObjectCheck> = gathered
            .iter()
            .map(|g| object_check(g, &blockers, &results, orphaned.contains(&g.row.id)))
            .collect();
        // A check command brot refused to run is said on screen too, not
        // only in `existence_reason` (P09-T07).
        for (check, g) in objects.iter_mut().zip(&gathered) {
            if let Some(why) = cloud.refused(g.row.id) {
                check
                    .notes
                    .push(format!("its check command was refused: {why}"));
            }
        }
        if let Some(why) = cloud.skipped() {
            for (check, g) in objects.iter_mut().zip(&gathered) {
                if super::cloud::has_check(&g.row) && existence_checked(g.row.status) {
                    check
                        .notes
                        .push(format!("its check command was not run: {why}"));
                }
            }
        }
        // Claim recovery is machine-wide (owner decision 2026-11-15, P14):
        // without `--object` it covers every `cleaning` and `quarantined`
        // object on the machine, whatever the caller's scope; `--type`
        // still narrows it. Each recovery acts only under a free lock.
        let claimed: Vec<ObjectRow> = match req.object {
            Some(_) => gathered.iter().map(|g| g.row.clone()).collect::<Vec<_>>(),
            None => store::read(self.store, |r| r.objects(None))?
                .into_iter()
                .filter(|o| req.types.is_empty() || req.types.contains(&o.type_key))
                .collect(),
        }
        .into_iter()
        .filter(|o| matches!(o.status, Status::Cleaning | Status::Quarantined))
        .collect();
        let cleaning = CleaningSection {
            objects: claimed
                .iter()
                .filter(|o| o.status == Status::Cleaning)
                .map(|o| o.id)
                .collect(),
            recovery: match (
                claimed.iter().any(|o| o.status == Status::Cleaning),
                req.clean.is_some(),
                req.fix,
            ) {
                (false, _, _) => NO_CLEANING,
                (true, false, _) => NO_RECOVERY,
                (true, true, false) => CLEANING_RECOVERY,
                (true, true, true) => CLEANING_RECOVERED,
            },
        };
        let mut quarantine_left = Vec::new();
        if let Some(ports) = req.clean {
            self.recover_all(caller, &claimed, req.fix, ports, &mut recovery)?;
            // Design §9.6: every `doctor` run lists what is left for a
            // person; only `--fix` sweeps (review R2-N5).
            let left = if req.fix {
                self.sweep_all(ports)
            } else {
                self.left_for_a_person(ports)
            };
            quarantine_left = left.iter().map(|p| p.display().to_string()).collect();
        }
        let recovered: BTreeSet<ObjectId> = recovery
            .iter()
            .filter(|r| r.changed)
            .map(|r| r.leader)
            .collect();
        let recovery_changes = recovery
            .iter()
            .filter(|r| r.changed || r.detail["would_change"] == true)
            .count();
        let discover = if req.discover {
            let near: Vec<Locator> = gathered.iter().filter_map(|g| g.locator.clone()).collect();
            Some(self.discover_near(&near)?)
        } else {
            None
        };
        let integration = crate::harness_config::IntegrationReport::new(req.harness_config);
        let configs = integration.all();
        let default_reconcile = crate::config::ReconcileConfig::default();
        let reconcile_cfg = req.reconcile.unwrap_or(&default_reconcile);
        let (hooks, attribution, reconcile) = store::read(self.store, |r| {
            let checked_at = self.clock.now();
            let (hooks, attribution) =
                super::doctor_hooks::sections(r, &configs, checked_at, req.scoped)?;
            let reconcile = super::reconcile::summary_in_tx(r, reconcile_cfg, checked_at)?;
            Ok((hooks, attribution, reconcile))
        })?;
        let session_changes = liveness
            .sessions
            .iter()
            .filter(|s| s.computed != s.stored)
            .count();
        let changes = objects
            .iter()
            .filter(|c| c.fix_recommended && !recovered.contains(&c.id))
            .count()
            + session_changes
            + recovery_changes;
        let mut report = DoctorReport {
            fix: req.fix,
            scope: unresolved_attribution.then_some(UNRESOLVED_ATTRIBUTION_KIND),
            hints: if unresolved_attribution {
                vec![Hint::unresolved_attribution()]
            } else {
                Vec::new()
            },
            database: req.database.clone(),
            checked: true,
            evaluation,
            objects,
            sessions: liveness.sessions,
            cleaning,
            recovery,
            quarantine_left,
            discover,
            legacy_blockers: legacy,
            hooks: Some(hooks),
            attribution: Some(attribution),
            reconcile: Some(reconcile),
            changes,
        };
        let detail = |report: &DoctorReport| {
            json!({
                "fix": report.fix,
                "scope": match (req.object, resolved_scope) {
                    (Some(_), _) => "object",
                    (None, Some(CallerScope::All)) => "all",
                    (None, Some(CallerScope::UnresolvedAttribution)) => UNRESOLVED_ATTRIBUTION_KIND,
                    (None, _) => "caller",
                },
                "objects": report.objects.len(),
                "changes": report.changes,
                "evaluated": report.evaluation.ran,
            })
        };
        if !req.fix {
            // FR-STAT-9 amended by ADR-0001 §3.2 / Q5.A: report-only `doctor`
            // is strictly read-only and writes zero rows (including zero
            // `Action::Doctor` rows).
            return Ok(report);
        }
        let now = self.now();
        // A `gone` correction rests on an existence read made with no
        // lock: another process's clean may have had the item in
        // quarantine then and moved it back since (review R2-N7). Those
        // corrections are left out of the run's transaction and written
        // after it, one object at a time: its lock taken, `locate` again,
        // its own transaction, the lock released. So at most one object
        // lock is open at a time (review R3-N1). Without the clean
        // environment (`<db-dir>` unresolved) there is no lock to take and
        // they are written in the run's transaction, as before (P03).
        let deferred: Vec<bool> = gathered
            .iter()
            .map(|g| {
                req.clean.is_some()
                    && (gone_request(g.row.status, &g.existence).is_some()
                        || (g.row.needs_close_verification()
                            && matches!(g.existence, Existence::Gone)
                            && g.row.status != Status::Keep))
            })
            .collect();
        let (flagged, written) = store::write(self.store, |tx| {
            // The objects this run flags `orphaned` (review R4-N2: only a
            // change this run made is its fix).
            let flagged: BTreeSet<ObjectId> =
                super::liveness::apply_judged(tx, &report.sessions, &now)?
                    .orphaned
                    .into_iter()
                    .collect();
            // Read-only here too: reviving or creating the caller's
            // session would write facts the report did not show.
            let actor = observed_actor(tx, caller)?;
            // Each result with the time its own check ran (review E2).
            // The objects whose blocker states this write changed: only
            // those are this run's blocker fixes (review m5, P14).
            let written: BTreeSet<ObjectId> = self
                .record_timed(tx, &actor, &timed, &now)?
                .into_iter()
                .filter(|e| e.changed)
                .map(|e| e.blocker.object)
                .collect();
            for ((check, g), later) in report.objects.iter_mut().zip(&gathered).zip(&deferred) {
                // Claim recovery owns objects in `cleaning` (every member
                // of a group); a recovered object has its own `doctor-fix`
                // action.
                check.fixed = recovered.contains(&g.row.id)
                    || (!*later
                        && g.row.status != Status::Cleaning
                        && self.fix_one(
                            tx,
                            &actor,
                            check,
                            g,
                            Fixes {
                                flagged: flagged.contains(&g.row.id),
                                blockers: written.contains(&g.row.id),
                            },
                            &now,
                        )?);
            }
            if super::pr_alias::has_skipped_v14_pr_collisions(tx)? {
                let any_non_canonical = tx.objects(None)?.into_iter().any(|o| {
                    o.type_key == "pr"
                        && crate::dbio::pr_url_from_row_v14(&o.locator_key, &o.locator_json)
                            .is_some_and(|u| crate::types::pr_locator_key(&u) != o.locator_key)
                });
                if !any_non_canonical
                    && let Some(raw) = tx.meta_get(crate::dbio::REKEY_V14_META_KEY)?
                    && let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&raw)
                    && let Some(obj) = v.as_object_mut()
                {
                    obj.insert("skipped_collisions".to_owned(), json!(0));
                    tx.meta_set(crate::dbio::REKEY_V14_META_KEY, &v.to_string())?;
                }
            }
            self.log(tx, &actor, Action::Doctor, None, &detail(&report), &now)?;
            Ok((flagged, written))
        })?;
        if let Some(ports) = req.clean {
            for ((check, g), later) in report
                .objects
                .iter_mut()
                .zip(gathered.iter_mut())
                .zip(&deferred)
            {
                if *later {
                    let fixes = Fixes {
                        flagged: flagged.contains(&g.row.id),
                        blockers: written.contains(&g.row.id),
                    };
                    check.fixed = self.fix_gone_locked(caller, ports, check, g, fixes, &now)?;
                }
            }
        }
        // Recompute the machine-wide reconcile summary AFTER all `--fix` writes
        // (including deferred locked `gone` fixes) so counts reflect post-fix state.
        let post_at = self.clock.now();
        report.reconcile = Some(store::read(self.store, |r| {
            super::reconcile::summary_in_tx(r, reconcile_cfg, post_at)
        })?);
        Ok(report)
    }

    /// One deferred `gone` correction under the object's lock (review
    /// R2-N7, R3-N1): take the lock, `locate` again, write the correction
    /// in its own transaction, release the lock after the commit. A lock
    /// another brot process holds, or one that cannot be taken, skips the
    /// correction with a note naming the real cause.
    ///
    /// # Errors
    /// Storage failure.
    fn fix_gone_locked(
        &self,
        caller: &Caller,
        ports: &crate::ports::CleanPorts<'_>,
        check: &mut ObjectCheck,
        g: &mut Gathered,
        fixes: Fixes,
        now: &str,
    ) -> Result<bool, BrotError> {
        let id = g.row.id;
        let busy = match ports.locks.try_lock(
            crate::ports::LockName::Object(id),
            crate::ports::LockMode::Exclusive,
        ) {
            Ok(Some(guard)) => Ok(guard),
            Ok(None) => Err(format!(
                "not marked gone: another brot process holds its lock; run 'brot doctor \
                 --fix --object {id}' again"
            )),
            Err(e) => Err(format!(
                "not marked gone: its lock cannot be taken ({e}); run 'brot doctor --fix \
                 --object {id}' again"
            )),
        };
        let guard = match busy {
            Ok(guard) => guard,
            Err(note) => {
                check.notes.push(note);
                // As before R3-N1: the rest of its correction (the status
                // its blockers give, `orphaned`, the `doctor-fix` action)
                // is still written in this run. No lock is needed: with an
                // unknown existence `gone_request` answers `None`, so
                // `compute_status` requests nothing and `derive_status`
                // never moves a live object to `gone`.
                g.existence = Existence::Unknown("busy".to_owned());
                return store::write(self.store, |tx| {
                    let actor = observed_actor(tx, caller)?;
                    self.fix_one(tx, &actor, check, g, fixes, now)
                });
            }
        };
        // A check command's answer is not read again: it runs at most once
        // per call (design §11), and the race this lock closes (an item
        // moved back from quarantine) cannot happen to a cloud resource,
        // which no clean ever claims.
        let again = if g.from_check && g.row.type_key == "cloud" {
            g.existence.clone()
        } else {
            self.locate_row(&g.row).0
        };
        if again != Existence::Gone {
            check
                .notes
                .push("present again when read under its lock; not marked gone".to_owned());
        }
        g.existence = again;
        let fixed = store::write(self.store, |tx| {
            let actor = observed_actor(tx, caller)?;
            self.fix_one(tx, &actor, check, g, fixes, now)
        })?;
        // Released only after the commit.
        drop(guard);
        Ok(fixed)
    }

    /// Claim recovery for every object of `claimed` (each in `cleaning` or
    /// `quarantined`), through each claim group's leader:
    /// with `fix` it recovers, otherwise it reports what `--fix` would do.
    /// An object already handled (by `--assume-lost`) is skipped, and so
    /// is a healthy `held` row. One object's failure is reported and the
    /// run goes on; a pending signal stops between objects.
    ///
    /// # Errors
    /// `BROT901` to `BROT903` when a signal is pending; storage failure.
    fn recover_all(
        &self,
        caller: &Caller,
        claimed: &[ObjectRow],
        fix: bool,
        ports: &crate::ports::CleanPorts<'_>,
        out: &mut Vec<super::Recovered>,
    ) -> Result<(), BrotError> {
        let mut leaders: Vec<ObjectId> = Vec::new();
        for o in claimed {
            let leader = store::read(self.store, |r| r.claim(o.id))?.map_or(o.id, |c| c.leader_id);
            if !leaders.contains(&leader) && !out.iter().any(|r| r.leader == leader) {
                leaders.push(leader);
            }
        }
        for id in leaders {
            if let Some(code) = ports.signals.pending() {
                return Err(BrotError::new(
                    code,
                    "interrupted between recoveries; the objects before were recovered",
                ));
            }
            let r = if fix {
                self.recover(caller, id, ports, None)
            } else {
                self.recovery_plan(id, ports)
            };
            match r {
                Ok(r) if r.action == "nothing" => {}
                Ok(r) => out.push(r),
                Err(e) => out.push(super::Recovered {
                    leader: id,
                    action: "error".to_owned(),
                    detail: json!({ "code": e.code.as_str() }),
                    changed: false,
                    notes: vec![format!("{}: {}", e.code.as_str(), e.message)],
                    // Only a `--fix` run fails on it; report-only is
                    // unchanged and exits 0.
                    failure: fix.then_some(e),
                }),
            }
        }
        Ok(())
    }

    /// Evaluate the checked blockers of `rows`, or skip it without the
    /// `on-demand` trigger, through the shared [`Services::evaluate_timed`]
    /// (network checks first, each result stamped with its own check
    /// time). `object-cleaned` is read from the store now, so the report
    /// and `--fix` use one result. Returns the report's results in blocker
    /// order and the timed ones `--fix` records.
    ///
    /// # Errors
    /// `BROT901` when a signal stopped the evaluation: a report from a
    /// partial list is never shown or written. Storage failure.
    fn doctor_evaluate(
        &self,
        rows: &[ObjectRow],
        whole_machine: bool,
        req: &DoctorRequest<'_>,
        cloud: &CloudChecks<'_>,
    ) -> Result<DoctorEvaluation, BrotError> {
        if !req.evaluate {
            return Ok((
                EvaluationCheck {
                    ran: false,
                    blockers: 0,
                    skipped: Some(
                        "evaluate.triggers does not include on-demand; stored blocker states \
                         were used"
                            .to_owned(),
                    ),
                },
                Vec::new(),
                Vec::new(),
            ));
        }
        let candidates = store::read(self.store, |r| evaluation_candidates(r, rows))?;
        let n = candidates.len();
        let commands = if cloud.runs() {
            rows.iter()
                .filter(|o| existence_checked(o.status) && super::cloud::has_check(o))
                .count()
        } else {
            0
        };
        if whole_machine && n + commands > 0 {
            let also = match commands {
                0 => String::new(),
                1 => " and 1 check command".to_owned(),
                m => format!(" and {m} check commands"),
            };
            (req.warn)(&format!(
                "evaluating {n} checked blocker{}{also}; this makes network calls",
                if n == 1 { "" } else { "s" }
            ));
        }
        let evaluated = self.evaluate_timed(candidates, req.forge, cloud);
        if req.forge.cancelled() || cloud.interrupted() {
            return Err(cloud.stopped(req.forge, "interrupted; nothing was written"));
        }
        let timed = store::read(self.store, |r| {
            evaluated
                .iter()
                .map(|t| {
                    Ok(match &t.tri {
                        Some(tri) => Timed {
                            blocker: t.blocker.clone(),
                            tri: Some(tri.clone()),
                            at: t.at.clone(),
                        },
                        None => Timed {
                            at: self.now(),
                            tri: Some(object_cleaned(r, t.blocker.reference.as_deref())?),
                            blocker: t.blocker.clone(),
                        },
                    })
                })
                .collect::<Result<Vec<_>, BrotError>>()
        })?;
        let mut results: Vec<(BlockerRow, Tri)> = timed
            .iter()
            .filter_map(|t| t.tri.clone().map(|tri| (t.blocker.clone(), tri)))
            .collect();
        results.sort_by_key(|(b, _)| b.id);
        Ok((
            EvaluationCheck {
                ran: true,
                blockers: n,
                skipped: None,
            },
            results,
            timed,
        ))
    }

    /// `locate` for a stored row; any failure is unknown existence.
    fn locate_row(&self, o: &ObjectRow) -> (Existence, Option<Locator>) {
        let t = match self.types.get(&o.type_key) {
            Ok(t) => t,
            Err(e) => return (Existence::Unknown(e.message), None),
        };
        let loc =
            match Locator::from_stored(t.key(), o.subtype.clone(), &o.locator_key, &o.locator_json)
            {
                Ok(l) => l,
                Err(e) => return (Existence::Unknown(e.message), None),
            };
        match t.locate(&loc, &self.ports) {
            Ok(e) => (e, Some(loc)),
            Err(e) => (Existence::Unknown(e.message), Some(loc)),
        }
    }

    /// `--discover` (FR-STAT-3): every type's candidates near the
    /// registered locators, one repository at a time, minus everything
    /// registered (in scope or not). Nothing is registered.
    fn discover_near(&self, near: &[Locator]) -> Result<DiscoverSection, BrotError> {
        let mut repos: Vec<&String> = Vec::new();
        for repo in near.iter().filter_map(|l| l.fields.get("repo")) {
            if !repos.contains(&repo) {
                repos.push(repo);
            }
        }
        let mut section = DiscoverSection::default();
        let mut found: Vec<Locator> = Vec::new();
        for repo in repos {
            let group: Vec<Locator> = near
                .iter()
                .filter(|l| l.fields.get("repo") == Some(repo))
                .cloned()
                .collect();
            for key in self.types.keys() {
                for item in self.types.get(key)?.discover(&group, &self.ports) {
                    match item {
                        Ok(loc) => found.push(loc),
                        Err(e) => section.errors.push(format!("{repo}: {}", e.message)),
                    }
                }
            }
        }
        found.sort_by(|a, b| (a.type_key, &a.key).cmp(&(b.type_key, &b.key)));
        found.dedup_by(|a, b| a.type_key == b.type_key && a.key == b.key);
        section.candidates = store::read(self.store, |r| {
            let mut out = Vec::new();
            for loc in &found {
                if r.object_by_locator(loc.type_key, &loc.key)?.is_none() {
                    out.push(Candidate {
                        type_key: loc.type_key,
                        locator: loc.display().to_owned(),
                        register: register_command(loc),
                    });
                }
            }
            Ok(out)
        })?;
        Ok(section)
    }

    /// Write one object's corrections inside the `--fix` transaction, after
    /// liveness and evaluations were recorded; re-checks the stored status,
    /// so the gone rule applies to what is stored now. Appends a
    /// `doctor-fix` action and returns `true` when this run changed
    /// anything: the status against the one read here, not at the start
    /// (review R4-N2: another process may have written it in between),
    /// and `orphaned` when this run flagged it (`fixes.flagged`) or this
    /// write changed it, and a blocker state only when this run's
    /// evaluation write changed one (`fixes.blockers`, review m5).
    fn fix_one(
        &self,
        tx: &mut dyn StoreTx,
        actor: &Actor,
        check: &ObjectCheck,
        g: &Gathered,
        fixes: Fixes,
        now: &str,
    ) -> Result<bool, BrotError> {
        let Some(row) = tx.object(g.row.id)? else {
            return Ok(false);
        };
        let open = tx
            .blockers(Some(row.id))?
            .iter()
            .filter(|b| b.state == BlockerState::Open)
            .count();
        let (status, _, _) = compute_status(&row, open, &g.existence);
        let confirming_close = row.needs_close_verification()
            && matches!(g.existence, Existence::Gone)
            && row.status != Status::Keep;
        if confirming_close {
            Self::confirm_pending_close_tx(tx, &row, GONE_REASON, now)?;
        } else if status != row.status {
            let requested = (status == Status::Gone).then_some((Status::Gone, GONE_REASON));
            Self::refresh(tx, row.id, requested, None, true, now)?;
        }
        let after = require_object(tx, row.id)?;
        let changed = confirming_close
            || after.status != row.status
            || after.orphaned != row.orphaned
            || fixes.flagged;
        if !(changed || fixes.blockers) {
            return Ok(false);
        }
        self.log(
            tx,
            actor,
            Action::DoctorFix,
            Some(row.id),
            &json!({
                "from": row.status,
                "to": after.status,
                "reason": after.status_reason,
                "orphaned": after.orphaned,
                "changes": check.changes,
            }),
            now,
        )?;
        Ok(true)
    }
}

/// What this run itself changed for one object before `fix_one` runs
/// (review R4-N2, m5): only those changes are its fix.
#[derive(Debug, Clone, Copy)]
struct Fixes {
    /// This run flagged it `orphaned`.
    flagged: bool,
    /// This run's evaluation write changed one of its blocker states.
    blockers: bool,
}

/// The report row for one object.
fn object_check(
    g: &Gathered,
    blockers: &[BlockerRow],
    results: &[(BlockerRow, Tri)],
    becomes_orphaned: bool,
) -> ObjectCheck {
    let o = &g.row;
    let evaluated: Vec<BlockerCheck> = results
        .iter()
        .filter(|(b, _)| b.object_id == o.id)
        .map(|(b, tri)| BlockerCheck {
            id: b.id,
            condition: b.condition,
            reference: b.reference.clone(),
            result: tri.as_str(),
            reason: match tri {
                Tri::Unknown(r) | Tri::FalseBecause(r) => Some(r.clone()),
                _ => None,
            },
            stored: b.state,
            computed: next_state(tri, b.state),
        })
        .collect();
    let open = blockers
        .iter()
        .filter(|b| b.object_id == o.id)
        .filter(|b| {
            let state = evaluated
                .iter()
                .find(|e| e.id == b.id)
                .map_or(b.state, |e| e.computed);
            state == BlockerState::Open
        })
        .count();
    let (computed, computed_reason, note) = compute_status(o, open, &g.existence);
    let computed_orphaned = o.orphaned || (becomes_orphaned && o.status.is_outstanding());
    let mut changes: Vec<String> = evaluated
        .iter()
        .filter(|b| b.computed != b.stored)
        .map(|b| {
            let condition = b.condition.map(|c| c.to_string()).unwrap_or_default();
            format!(
                "{} {} → {} ({condition}: {})",
                b.id, b.stored, b.computed, b.result
            )
        })
        .collect();
    if computed != o.status {
        changes.push(format!(
            "status {} → {computed} ({computed_reason})",
            o.status
        ));
    } else if o.needs_close_verification()
        && matches!(g.existence, Existence::Gone)
        && o.status != Status::Keep
    {
        changes.push("unverified close confirmed absent".to_owned());
    }
    if computed_orphaned != o.orphaned {
        changes.push("orphaned: no active session has it in scope".to_owned());
    }
    let mut notes: Vec<String> = note.into_iter().collect();
    if let Existence::Unknown(why) = &g.existence
        && is_location_missing(why)
        && matches!(
            o.status,
            Status::Active | Status::Blocked | Status::Ready | Status::Keep
        )
    {
        notes.push(format!(
            "location missing ({why}); if you removed it, run `brot object mark-cleaned {}`",
            o.id
        ));
    }
    if o.status == Status::Keep
        && let Some(b) = evaluated.iter().find(|b| b.computed != b.stored)
    {
        notes.push(format!("{} changes, but a pinned object stays keep", b.id));
    }
    if o.type_key == "pr" {
        match crate::dbio::pr_url_from_row_v14(&o.locator_key, &o.locator_json) {
            Some(canon) => {
                let expected = crate::types::pr_locator_key(&canon);
                if o.locator_key != expected {
                    notes.push(format!(
                        "non-canonical PR locator key (expected {expected}); likely a skipped \
                         protected collision during migration v14 — finish or recover active \
                         cleaning/quarantine (`brot doctor --fix`), mark the duplicate alias \
                         cleaned (`brot object mark-cleaned <id>`) to resolve live ambiguity, or \
                         export to a file (`brot db export --output-file <path>`), import into a \
                         new `BROT_DB` (`BROT_DB=<new-db> brot db import --file <path>`), and \
                         verify the new database before switching (import still skips protected \
                         groups, including those with historical quarantine/backup rows)"
                    ));
                }
            }
            None => {
                notes.push("malformed PR locator key; cannot canonicalize URL".to_owned());
            }
        }
    }
    let fix_recommended = !changes.is_empty();
    ObjectCheck {
        id: o.id,
        type_key: o.type_key.clone(),
        locator: display_locator(&o.locator_key).to_owned(),
        stored: o.status,
        computed,
        computed_reason,
        stored_orphaned: o.orphaned,
        computed_orphaned,
        existence: existence_label(&g.existence),
        existence_reason: match &g.existence {
            Existence::Unknown(r) => Some(r.clone()),
            _ => None,
        },
        blockers: evaluated,
        changes,
        notes,
        fix_recommended,
        fixed: false,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::fakes::{FakeForge, FakeFs, FakeGit, FakeLiveness, FakeRepo, FixedClock};
    use crate::model::{NewObject, Source, StatusUpdate};
    use crate::ports::{Ports, PrState};
    use crate::service::{BlockerSpec, DEFAULT_STALE_AFTER, HostFacts, RegisterRequest, Services};
    use crate::store::InMemoryStore;
    use crate::types::{RawLocator, TypeRegistry, builtin_registry};

    struct World {
        store: InMemoryStore,
        types: TypeRegistry,
        fs: FakeFs,
        git: FakeGit,
        clock: FixedClock,
        host: HostFacts,
        forge: FakeForge,
        live: FakeLiveness,
        harness_config: crate::fakes::FakeHarnessConfig,
    }

    const PR: &str = "https://github.com/o/x/pull/12";

    impl World {
        fn new() -> Self {
            let fs = FakeFs::new();
            fs.dir("/r/x/.git")
                .dir("/r/x-fix")
                .file("/r/x/a")
                .file("/r/x/b");
            let git = FakeGit::new();
            git.repo(FakeRepo {
                common_dir: "/r/x/.git".into(),
                worktrees: vec!["/r/x".into(), "/r/x-fix".into()],
                remotes: [("origin".to_owned(), "https://github.com/o/x.git".to_owned())].into(),
                refs: [
                    "refs/heads/main",
                    "refs/heads/feat",
                    "refs/heads/fix",
                    "refs/remotes/origin/main",
                ]
                .map(str::to_owned)
                .into(),
            });
            Self {
                store: InMemoryStore::new(),
                types: builtin_registry(),
                fs,
                git,
                clock: FixedClock::default_start(),
                host: HostFacts {
                    hostname: "h".to_owned(),
                    os_user: "u".to_owned(),
                    brot_version: "0.3.0".to_owned(),
                },
                forge: FakeForge::new(),
                live: FakeLiveness::new(),
                harness_config: crate::fakes::FakeHarnessConfig::new(),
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

        fn register(&self, who: &Caller, type_key: &str, input: &str) -> ObjectId {
            self.svc()
                .register(
                    who,
                    &RegisterRequest {
                        type_key: type_key.to_owned(),
                        raw: RawLocator::new(input, "/r/x"),
                        origin: "test".to_owned(),
                        note: None,
                        blockers: Vec::new(),
                    },
                )
                .unwrap()
                .object
                .id
        }

        fn block_on_pr(&self, o: ObjectId) {
            self.svc()
                .blocker_add(
                    &human(),
                    o,
                    &BlockerSpec::Checked {
                        condition: ConditionKind::PrMergedOrClosed,
                        reference: PR.to_owned(),
                        base: None,
                    },
                    Path::new("/r/x"),
                )
                .unwrap();
        }

        fn request<'a>(&'a self, warn: &'a dyn Fn(&str)) -> DoctorRequest<'a> {
            DoctorRequest {
                checks: crate::service::NO_CHECKS,
                scope: Scope::Caller,
                object: None,
                types: Vec::new(),
                fix: false,
                discover: false,
                evaluate: true,
                stale_after: DEFAULT_STALE_AFTER,
                forge: &self.forge,
                liveness: &self.live,
                warn,
                database: DatabaseCheck::new(
                    "/d/brot.db",
                    None,
                    SchemaCheck {
                        found: 2,
                        latest: 2,
                        state: SchemaState::Current,
                    },
                ),
                harness_config: &self.harness_config,
                scoped: false,
                clean: None,
                assume_lost: None,
                reconcile: None,
            }
        }

        fn doctor(&self, who: &Caller, req: &DoctorRequest<'_>) -> DoctorReport {
            self.svc().doctor(who, req).unwrap()
        }

        fn set_status(&self, id: ObjectId, status: Status) {
            store::write(&self.store, |tx| {
                tx.set_status(
                    id,
                    &StatusUpdate {
                        status,
                        reason: "seeded".to_owned(),
                        needs_validation: false,
                        checked_at: "t".to_owned(),
                        now: "t".to_owned(),
                        planes: crate::model::ObjectPlanes::for_initial_status(status, "t"),
                    },
                )
            })
            .unwrap();
        }

        fn object_count(&self) -> usize {
            store::read(&self.store, |r| r.objects(None)).unwrap().len()
        }
    }

    fn human() -> Caller {
        Caller {
            session: None,
            source: Source::Human,
        }
    }

    /// Resolves one blocker the first time `doctor` reads the harness
    /// configuration: another process, between the run's read and its
    /// transaction.
    struct ResolvesMeanwhile<'a> {
        w: &'a World,
        blocker: crate::model::BlockerId,
        done: std::sync::atomic::AtomicBool,
    }

    impl crate::ports::HarnessConfigPort for ResolvesMeanwhile<'_> {
        fn hook_config(&self, harness: crate::model::Harness) -> crate::harness_config::HookConfig {
            if !self.done.swap(true, std::sync::atomic::Ordering::SeqCst) {
                self.w
                    .svc()
                    .blocker_resolve(&human(), self.blocker, Some("another process"))
                    .unwrap();
            }
            self.w.harness_config.hook_config(harness)
        }
    }

    /// Review m5 (P14): a blocker change is this run's fix only when
    /// `record_timed` wrote it. Another process resolves the blocker after
    /// the run read it open and evaluated it satisfied: the run writes no
    /// evaluation for it, so `fixed` is false and no `doctor-fix` row is
    /// written. The same run with nothing in between does fix it.
    #[test]
    fn a_blocker_resolved_meanwhile_is_not_reported_fixed() {
        let setup = |w: &World| {
            let file = w.register(&human(), "file", "/r/x/a");
            let b = w
                .svc()
                .blocker_add(
                    &human(),
                    file,
                    &BlockerSpec::Checked {
                        condition: ConditionKind::PathAbsent,
                        reference: "/r/x/lock".to_owned(),
                        base: None,
                    },
                    Path::new("/r/x"),
                )
                .unwrap();
            (file, b.id)
        };
        let fixes = |w: &World, id| {
            store::read(&w.store, |r| r.actions(Some(id)))
                .unwrap()
                .into_iter()
                .filter(|a| a.action == Action::DoctorFix)
                .count()
        };
        let w = World::new();
        let (file, blocker) = setup(&w);
        let meanwhile = ResolvesMeanwhile {
            w: &w,
            blocker,
            done: std::sync::atomic::AtomicBool::new(false),
        };
        let mut req = w.request(&|_| {});
        req.scope = Scope::All;
        req.fix = true;
        req.harness_config = &meanwhile;
        let r = w.doctor(&human(), &req);
        assert!(meanwhile.done.load(std::sync::atomic::Ordering::SeqCst));
        let c = r.objects.iter().find(|c| c.id == file).unwrap();
        assert!(
            c.blockers.iter().any(|b| b.computed != b.stored),
            "the run read it open and evaluated it satisfied: {c:#?}"
        );
        assert!(!c.fixed, "the other process made the change: {c:#?}");
        assert_eq!(fixes(&w, file), 0);
        // Nothing in between: the run's own write is its fix.
        let w = World::new();
        let (file, _) = setup(&w);
        let mut req = w.request(&|_| {});
        req.scope = Scope::All;
        req.fix = true;
        let r = w.doctor(&human(), &req);
        assert!(r.objects.iter().find(|c| c.id == file).unwrap().fixed);
        assert_eq!(fixes(&w, file), 1);
    }

    fn agent(session: &str) -> Caller {
        Caller {
            session: Some(SessionRef::Harness(
                crate::model::Harness::ClaudeCode,
                session.to_owned(),
            )),
            source: Source::Agent,
        }
    }

    /// The binding status rules: only live objects become `gone`; `keep`,
    /// `quarantined`, `cleaning`, and `cleaned` never do; unknown never
    /// changes a status; a finished object found again is only reported.
    #[test]
    fn status_rules_for_every_status_and_existence() {
        let row_for = |stored: Status| ObjectRow {
            id: ObjectId(1),
            type_key: "file".to_owned(),
            subtype: None,
            locator_key: "file:/w/x".to_owned(),
            locator_json: r#"{"path":"/w/x"}"#.to_owned(),
            status: stored,
            orphaned: false,
            needs_validation: false,
            status_checked_at: "t".to_owned(),
            status_reason: "old".to_owned(),
            created_at: "t".to_owned(),
            updated_at: "t".to_owned(),
            commands: crate::model::ObjectCommands::NONE,
            close: crate::model::CloseMetadata::NONE,
            revision: 0,
            lifetime: 0,
            provenance: crate::model::ObjectProvenance::NONE,
            planes: crate::model::ObjectPlanes::for_initial_status(stored, "t"),
        };
        let unknown = Existence::Unknown("no tracking ref".to_owned());
        for stored in Status::ALL.iter().copied().filter(|s| *s != Status::Ready) {
            for existence in [Existence::Exists, Existence::Gone, unknown.clone()] {
                let (computed, _, note) = compute_status(&row_for(stored), 0, &existence);
                let live = matches!(stored, Status::Active | Status::Blocked);
                let want = match (&existence, live, stored) {
                    (Existence::Gone, true, _) => Status::Gone,
                    (_, true, Status::Blocked) => Status::Active,
                    _ => stored,
                };
                assert_eq!(computed, want, "{stored} with {existence:?}");
                let noted = matches!(
                    (stored, &existence),
                    (Status::Keep, Existence::Gone)
                        | (Status::Cleaned | Status::Gone, Existence::Exists)
                        | (Status::Cleaning, _)
                );
                assert_eq!(
                    note.is_some(),
                    noted,
                    "note for {stored} with {existence:?}"
                );
            }
        }
        // Open blockers still block a live object whose existence is unknown.
        assert_eq!(
            compute_status(&row_for(Status::Active), 1, &unknown).0,
            Status::Blocked
        );
    }

    /// D1 reproduction: the directory holding every object is moved aside
    /// (an unmounted volume), `doctor --fix` runs from an unattributed
    /// caller, and the directory returns. Nothing becomes `gone`, the
    /// blocker stays open and tracked, and the report says where to look.
    #[test]
    fn a_missing_containing_directory_proves_nothing() {
        let w = World::new();
        w.fs.file("/r/x/lock");
        let mut raw = RawLocator::new("feat", "/r/x");
        raw.repo = Some("/r/x".into());
        let branch = w
            .svc()
            .register(
                &human(),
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
        let worktree = w.register(&human(), "worktree", "/r/x-fix");
        let file = w.register(&human(), "file", "/r/x/a");
        w.svc()
            .blocker_add(
                &human(),
                file,
                &BlockerSpec::Checked {
                    condition: ConditionKind::PathAbsent,
                    reference: "/r/x/lock".to_owned(),
                    base: None,
                },
                Path::new("/r/x"),
            )
            .unwrap();
        let unattributed = Caller {
            session: None,
            source: Source::Unattributed,
        };
        let status = |id| {
            store::read(&w.store, |r| r.object(id))
                .unwrap()
                .unwrap()
                .status
        };

        w.fs.remove("/r");
        let mut req = w.request(&|_| {});
        req.scope = Scope::All;
        req.fix = true;
        let r = w.doctor(&unattributed, &req);
        assert_eq!(r.changes, 0, "{:#?}", r.objects);
        for (id, want) in [
            (branch, Status::Active),
            (worktree, Status::Active),
            (file, Status::Blocked),
        ] {
            let c = r.objects.iter().find(|c| c.id == id).unwrap();
            assert_eq!((c.existence, c.computed), ("unknown", want), "{id}");
            assert_eq!(
                c.notes,
                vec![format!(
                    "location missing ({}); if you removed it, run `brot object mark-cleaned {id}`",
                    c.existence_reason.as_deref().unwrap()
                )],
                "{id}"
            );
            assert_eq!(status(id), want, "{id} unchanged");
        }
        let blk = &r.objects.iter().find(|c| c.id == file).unwrap().blockers[0];
        assert_eq!(blk.result, "unknown");
        assert_eq!(
            blk.reason.as_deref(),
            Some("the containing directory /r/x is missing")
        );
        assert_eq!(blk.computed, BlockerState::Open);

        w.fs.dir("/r/x/.git")
            .dir("/r/x-fix")
            .file("/r/x/a")
            .file("/r/x/lock");
        req.fix = false;
        let r = w.doctor(&unattributed, &req);
        assert_eq!(r.changes, 0, "{:#?}", r.objects);
        assert!(
            r.objects
                .iter()
                .all(|c| c.existence == "exists" && c.notes.is_empty())
        );
        assert_eq!(
            status(file),
            Status::Blocked,
            "the blocker is still tracked"
        );
    }

    /// D5: `branch-merged` blockers written before P03 (raw `--ref`
    /// text, no ` into `) are listed with the advice to add them again.
    #[test]
    fn legacy_branch_merged_blockers_are_listed() {
        let w = World::new();
        let o = w.register(&human(), "file", "/r/x/a");
        let legacy = store::write(&w.store, |tx| {
            tx.insert_blocker(
                o,
                &crate::model::NewBlocker {
                    kind: crate::model::BlockerKind::Checked,
                    condition: Some(ConditionKind::BranchMerged),
                    reference: Some("feat".to_owned()),
                    text: None,
                },
                None,
                "t",
            )
        })
        .unwrap();
        w.svc()
            .blocker_add(
                &human(),
                o,
                &BlockerSpec::Checked {
                    condition: ConditionKind::BranchMerged,
                    reference: "feat".to_owned(),
                    base: Some("main".to_owned()),
                },
                Path::new("/r/x"),
            )
            .unwrap();
        let r = w.doctor(&human(), &w.request(&|_| {}));
        assert_eq!(
            r.legacy_blockers,
            vec![LegacyBlocker {
                id: legacy,
                object: o,
                reference: "feat".to_owned(),
                advice: format!(
                    "written before P03 and never evaluated; resolve it with 'brot blocker \
                     resolve {legacy}' and add it again with 'brot blocker add {o} --condition \
                     branch-merged --ref <branch> --base <base>'"
                ),
            }]
        );
    }

    /// A forge whose call re-creates a path, like a file put back while a
    /// slow `gh` call runs.
    struct RecreatingForge<'a> {
        fs: &'a FakeFs,
        path: &'static str,
    }

    impl ForgePort for RecreatingForge<'_> {
        fn pr_state(&self, _url: &str) -> std::io::Result<PrState> {
            self.fs.file(self.path);
            Ok(PrState::Merged)
        }
    }

    /// Follow-up 2 (review E2 on the doctor path): `--fix` writes each
    /// blocker's `last_evaluated_at` from the time its own check ran,
    /// network checks first.
    #[test]
    fn each_result_carries_the_time_its_check_ran() {
        let w = World::new();
        let o = w.register(&human(), "file", "/r/x/a");
        let blocker = |condition, reference: &str| {
            w.svc()
                .blocker_add(
                    &human(),
                    o,
                    &BlockerSpec::Checked {
                        condition,
                        reference: reference.to_owned(),
                        base: None,
                    },
                    Path::new("/r/x"),
                )
                .unwrap()
                .id
        };
        let path = blocker(ConditionKind::PathAbsent, "/r/x/later");
        let pr = blocker(ConditionKind::PrMergedOrClosed, PR);
        let forge = RecreatingForge {
            fs: &w.fs,
            path: "/r/x/later",
        };
        let mut req = w.request(&|_| {});
        req.fix = true;
        req.forge = &forge;
        let r = w.doctor(&human(), &req);
        let result = |id| {
            r.objects[0]
                .blockers
                .iter()
                .find(|b| b.id == id)
                .unwrap()
                .result
        };
        assert_eq!((result(pr), result(path)), ("true", "false"));
        let row = |id| store::read(&w.store, |r| r.blocker(id)).unwrap().unwrap();
        let (p, q) = (row(pr).last_evaluated_at, row(path).last_evaluated_at);
        assert!(p.is_some() && p < q, "{p:?} then {q:?}");
        let doctor_ts = store::read(&w.store, |r| r.actions(None))
            .unwrap()
            .into_iter()
            .rfind(|a| a.action == Action::Doctor)
            .unwrap()
            .ts;
        assert!(
            q.as_deref() < Some(doctor_ts.as_str()),
            "stamped before the write"
        );
    }

    /// Follow-up 3: a signal during evaluation stops doctor before any
    /// report or write; the command then exits 130, 143 or 129.
    #[test]
    fn a_cancelled_doctor_reports_and_writes_nothing() {
        let w = World::new();
        let o = w.register(&human(), "file", "/r/x/a");
        w.block_on_pr(o);
        w.block_on_pr(w.register(&human(), "file", "/r/x/b"));
        w.forge.pr(PR, PrState::Merged);
        w.forge.cancel_after(1);
        let before = store::read(&w.store, |r| r.snapshot()).unwrap().tables;
        for fix in [false, true] {
            let mut req = w.request(&|_| {});
            req.scope = Scope::All;
            req.fix = fix;
            let e = w.svc().doctor(&human(), &req).unwrap_err();
            assert_eq!(e.code, crate::ErrorCode::Interrupted, "fix={fix}");
        }
        let after = store::read(&w.store, |r| r.snapshot()).unwrap().tables;
        assert_eq!(before, after, "nothing written");
    }

    /// P06 review m3: the error carries the pending signal's own code, so
    /// SIGTERM and SIGHUP exit 143 and 129 even after a write committed.
    #[test]
    fn a_signal_stops_doctor_with_its_own_code() {
        for code in [
            crate::ErrorCode::Interrupted,
            crate::ErrorCode::Terminated,
            crate::ErrorCode::HangUp,
        ] {
            let w = World::new();
            let o = w.register(&human(), "file", "/r/x/a");
            w.block_on_pr(o);
            w.forge.pr(PR, PrState::Merged);
            w.forge.cancel_after(1).with_signal(code);
            for fix in [false, true] {
                let mut req = w.request(&|_| {});
                req.scope = Scope::All;
                req.fix = fix;
                let e = w.svc().doctor(&human(), &req).unwrap_err();
                assert_eq!(e.code, code, "fix={fix}");
            }
        }
    }

    #[test]
    fn a_finished_object_found_again_is_reported_not_revived() {
        let w = World::new();
        let o = w.register(&human(), "file", "/r/x/a");
        w.set_status(o, Status::Cleaned);
        let r = w.doctor(&human(), &w.request(&|_| {}));
        let c = &r.objects[0];
        assert_eq!(
            (c.stored, c.computed, c.existence),
            (Status::Cleaned, Status::Cleaned, "exists")
        );
        assert!(!c.fix_recommended);
        assert!(c.notes[0].contains("register it again"), "{:?}", c.notes);
    }

    /// A remote branch whose tracking ref is gone is unknown, not gone.
    #[test]
    fn unknown_existence_never_changes_a_status() {
        let w = World::new();
        let mut raw = RawLocator::new("feat", "/r/x");
        raw.remote = Some("origin".to_owned());
        let o = w
            .svc()
            .register(
                &human(),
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
        let r = w.doctor(&human(), &w.request(&|_| {}));
        let c = r.objects.iter().find(|c| c.id == o).unwrap();
        assert_eq!((c.existence, c.computed), ("unknown", Status::Active));
        assert!(c.existence_reason.is_some());
        assert!(!c.fix_recommended);
    }

    /// One object whose type is unknown or whose locator is malformed is
    /// reported as unknown; the run goes on.
    #[test]
    fn one_bad_object_does_not_stop_the_run() {
        let w = World::new();
        store::write(&w.store, |tx| {
            tx.insert_object(&NewObject {
                type_key: "bogus".to_owned(),
                subtype: None,
                locator_key: "bogus:x".to_owned(),
                locator_json: "{}".to_owned(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "seeded".to_owned(),
                now: "t".to_owned(),
                planes: crate::model::ObjectPlanes::ephemeral_unknown(),
            })
        })
        .unwrap();
        let good = w.register(&human(), "file", "/r/x/a");
        w.fs.remove("/r/x/a");
        let r = w.doctor(&human(), &w.request(&|_| {}));
        assert_eq!(r.objects[0].existence, "unknown");
        assert_eq!(r.objects[0].computed, Status::Active);
        let g = r.objects.iter().find(|c| c.id == good).unwrap();
        assert_eq!(g.computed, Status::Gone);
    }

    /// P03-T05: without `on-demand`, evaluation does not run (no forge
    /// call, no network warning) and the report says so; the rest runs.
    #[test]
    fn evaluation_is_skipped_without_the_on_demand_trigger() {
        let w = World::new();
        w.forge.pr(PR, PrState::Merged);
        let o = w.register(&human(), "file", "/r/x/a");
        w.block_on_pr(o);
        let gone = w.register(&human(), "file", "/r/x/b");
        w.fs.remove("/r/x/b");
        let warned = std::cell::RefCell::new(Vec::new());
        let warn = |m: &str| warned.borrow_mut().push(m.to_owned());
        let mut req = w.request(&warn);
        req.scope = Scope::All;
        req.evaluate = false;
        let r = w.doctor(&human(), &req);
        assert!(!r.evaluation.ran);
        assert!(
            r.evaluation
                .skipped
                .as_deref()
                .unwrap()
                .contains("on-demand"),
            "{:?}",
            r.evaluation
        );
        assert!(w.forge.calls().is_empty(), "no network call");
        assert!(warned.borrow().is_empty(), "no network warning");
        let c = r.objects.iter().find(|c| c.id == o).unwrap();
        assert_eq!(c.computed, Status::Blocked, "stored blocker states stand");
        assert!(c.blockers.is_empty());
        let g = r.objects.iter().find(|c| c.id == gone).unwrap();
        assert_eq!(g.computed, Status::Gone, "locate still runs");
    }

    /// FR-STAT-10: `--all` warns before evaluating; a session scope does
    /// not.
    #[test]
    fn all_warns_before_its_network_calls() {
        let w = World::new();
        w.forge.pr(PR, PrState::Merged);
        let o = w.register(&agent("s1"), "file", "/r/x/a");
        w.block_on_pr(o);
        let warned = std::cell::RefCell::new(Vec::new());
        let warn = |m: &str| {
            assert!(w.forge.calls().is_empty(), "warned before the call");
            warned.borrow_mut().push(m.to_owned());
        };
        let mut req = w.request(&warn);
        req.scope = Scope::All;
        let r = w.doctor(&agent("s1"), &req);
        assert_eq!(
            *warned.borrow(),
            vec!["evaluating 1 checked blocker; this makes network calls".to_owned()]
        );
        assert_eq!(r.evaluation.blockers, 1);
        let c = &r.objects[0];
        assert_eq!((c.stored, c.computed), (Status::Blocked, Status::Active));
        assert!(
            c.changes.iter().any(|x| x.contains("satisfied")),
            "{:?}",
            c.changes
        );

        warned.borrow_mut().clear();
        let req = w.request(&warn);
        w.doctor(&agent("s1"), &req);
        assert!(
            warned.borrow().is_empty(),
            "the session scope does not warn"
        );
    }

    #[test]
    fn object_and_type_flags_narrow_the_scope() {
        let w = World::new();
        let a = w.register(&human(), "file", "/r/x/a");
        let wt = w.register(&human(), "worktree", "/r/x-fix");
        let mut req = w.request(&|_| {});
        req.object = Some(a);
        let r = w.doctor(&agent("someone"), &req);
        assert_eq!(r.objects.iter().map(|c| c.id).collect::<Vec<_>>(), vec![a]);
        req.object = None;
        req.scope = Scope::All;
        req.types = vec!["worktree".to_owned()];
        let r = w.doctor(&human(), &req);
        assert_eq!(r.objects.iter().map(|c| c.id).collect::<Vec<_>>(), vec![wt]);
        req.object = Some(ObjectId(99));
        let e = w.svc().doctor(&human(), &req).unwrap_err();
        assert_eq!(e.code, crate::ErrorCode::NotFound);
    }

    #[test]
    fn cleaning_objects_are_reported_and_left_alone() {
        let w = World::new();
        let o = w.register(&human(), "file", "/r/x/a");
        w.set_status(o, Status::Cleaning);
        w.fs.remove("/r/x/a");
        let mut req = w.request(&|_| {});
        req.fix = true;
        let r = w.doctor(&human(), &req);
        assert_eq!(r.cleaning.objects, vec![o]);
        assert_eq!(
            r.cleaning.recovery, NO_RECOVERY,
            "no clean ports: no recovery"
        );
        assert_eq!(r.objects[0].computed, Status::Cleaning);
        let row = store::read(&w.store, |r| r.object(o)).unwrap().unwrap();
        assert_eq!(row.status, Status::Cleaning);
    }

    /// FR-STAT-3: worktrees and local branches near registered objects,
    /// minus registered ones, the primary checkout, and the checked-out and
    /// default branches; nothing is registered, even with `--fix`.
    /// D2: one item that cannot be canonicalized is reported and the rest
    /// of its type is still listed.
    #[test]
    fn one_bad_candidate_does_not_hide_the_others() {
        let w = World::new();
        w.fs.dir("/q/y/.git")
            .dir("/q/y-ok")
            .symlink("/q/y-bad", "/q/nowhere");
        w.git.repo(FakeRepo {
            common_dir: "/q/y/.git".into(),
            worktrees: vec!["/q/y".into(), "/q/y-bad".into(), "/q/y-ok".into()],
            remotes: std::collections::BTreeMap::new(),
            refs: ["refs/heads/a\u{a0}b", "refs/heads/other"]
                .map(str::to_owned)
                .into(),
        });
        let o = w.register(&human(), "worktree", "/q/y");
        let mut req = w.request(&|_| {});
        req.object = Some(o);
        req.discover = true;
        let d = w.doctor(&human(), &req).discover.unwrap();
        let got: Vec<&str> = d.candidates.iter().map(|c| c.locator.as_str()).collect();
        assert_eq!(
            got,
            vec!["/q/y/.git#refs/heads/other", "/q/y-ok?repo=/q/y/.git"]
        );
        assert_eq!(d.errors.len(), 2, "{:?}", d.errors);
        assert!(
            d.errors.iter().any(|e| e.contains("/q/y-bad")),
            "{:?}",
            d.errors
        );
        assert!(
            d.errors.iter().any(|e| e.contains("a\u{a0}b")),
            "{:?}",
            d.errors
        );
    }

    #[test]
    fn discover_lists_candidates_and_registers_nothing() {
        let w = World::new();
        w.git.symbolic("HEAD", "refs/heads/main");
        let mut raw = RawLocator::new("feat", "/r/x");
        raw.repo = Some("/r/x".into());
        w.svc()
            .register(
                &human(),
                &RegisterRequest {
                    type_key: "branch".to_owned(),
                    raw,
                    origin: "test".to_owned(),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .unwrap();
        let n = w.object_count();
        for fix in [false, true] {
            let mut req = w.request(&|_| {});
            req.discover = true;
            req.fix = fix;
            let r = w.doctor(&human(), &req);
            let d = r.discover.unwrap();
            let got: Vec<(&str, &str)> = d
                .candidates
                .iter()
                .map(|c| (c.type_key, c.locator.as_str()))
                .collect();
            assert_eq!(
                got,
                vec![
                    ("branch", "/r/x/.git#refs/heads/fix"),
                    ("worktree", "/r/x-fix?repo=/r/x/.git"),
                ]
            );
            assert_eq!(
                d.candidates[0].register,
                "brot object register --type branch --repo /r/x/.git -- refs/heads/fix"
            );
            assert_eq!(
                d.candidates[1].register,
                "brot object register /r/x-fix --type worktree"
            );
            assert_eq!(w.object_count(), n, "candidates are never registered");
        }
        let r = w.doctor(&human(), &w.request(&|_| {}));
        assert!(r.discover.is_none(), "no section without --discover");
    }

    #[test]
    fn network_filesystems_are_recognized() {
        for t in [
            "nfs",
            "NFS4",
            "smbfs",
            "cifs",
            "afpfs",
            "webdav",
            "fuse.sshfs",
        ] {
            assert!(is_network_filesystem(t), "{t}");
        }
        for t in ["apfs", "ext4", "btrfs", "tmpfs", "hfs", "zfs", ""] {
            assert!(!is_network_filesystem(t), "{t}");
        }
        let d = DatabaseCheck::new(
            "/d",
            Some("nfs".to_owned()),
            SchemaCheck {
                found: 2,
                latest: 2,
                state: SchemaState::Current,
            },
        );
        assert!(d.network);
    }

    /// P09 review m2: the register paste line of a discovered candidate is
    /// quoted as every other paste line is (`cloud::display_command`), and
    /// withheld by the same rule when an argument is not printable ASCII.
    #[test]
    fn the_register_line_uses_the_paste_line_quoting() {
        let loc = |type_key: &'static str, key: &str, fields: &[(&str, &str)]| Locator {
            type_key,
            subtype: None,
            key: key.to_owned(),
            fields: fields
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        };
        // `!` is left bare by `shell_words` but expands in an interactive
        // bash or zsh (history expansion).
        let wt = loc("worktree", "worktree:/r/x!y", &[("path", "/r/x!y")]);
        assert_eq!(
            register_command(&wt),
            "brot object register '/r/x!y' --type worktree"
        );
        let branch = loc(
            "branch",
            "branch:/r/.git#refs/heads/a!b",
            &[("repo", "/r/.git"), ("ref", "refs/heads/a!b")],
        );
        assert_eq!(
            register_command(&branch),
            "brot object register --type branch --repo /r/.git -- 'refs/heads/a!b'"
        );
        let esc = loc(
            "worktree",
            "worktree:/r/a\u{1b}[2Jb",
            &[("path", "/r/a\u{1b}[2Jb")],
        );
        let line = register_command(&esc);
        assert!(!line.contains('\u{1b}'), "{line:?}");
        assert!(line.contains(crate::cloud::WITHHELD), "{line}");
    }
}

#[cfg(test)]
mod fix_tests {
    use super::*;
    use crate::fakes::{FakeForge, FakeFs, FakeGit, FakeLiveness, FakeRepo, FixedClock};
    use crate::model::{Harness, Liveness, SessionProcess, Source, StatusUpdate};
    use crate::ports::Ports;
    use crate::service::{DEFAULT_STALE_AFTER, HostFacts, RegisterRequest};
    use crate::store::InMemoryStore;
    use crate::types::{RawLocator, TypeRegistry, builtin_registry};

    struct W {
        store: InMemoryStore,
        types: TypeRegistry,
        fs: FakeFs,
        git: FakeGit,
        clock: FixedClock,
        host: HostFacts,
        forge: FakeForge,
        live: FakeLiveness,
        harness_config: crate::fakes::FakeHarnessConfig,
    }

    impl W {
        fn new() -> Self {
            let fs = FakeFs::new();
            fs.dir("/w");
            Self {
                store: InMemoryStore::new(),
                types: builtin_registry(),
                fs,
                git: FakeGit::new(),
                clock: FixedClock::default_start(),
                host: HostFacts {
                    hostname: "h".to_owned(),
                    os_user: "u".to_owned(),
                    brot_version: "0.3.0".to_owned(),
                },
                forge: FakeForge::new(),
                live: FakeLiveness::new(),
                harness_config: crate::fakes::FakeHarnessConfig::new(),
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

        fn register(&self, who: &Caller, path: &str) -> ObjectId {
            self.fs.file(path);
            self.svc()
                .register(
                    who,
                    &RegisterRequest {
                        type_key: "file".to_owned(),
                        raw: RawLocator::new(path, "/w"),
                        origin: "test".to_owned(),
                        note: None,
                        blockers: Vec::new(),
                    },
                )
                .unwrap()
                .object
                .id
        }

        fn run(&self, who: &Caller, fix: bool) -> DoctorReport {
            self.svc()
                .doctor(
                    who,
                    &DoctorRequest {
                        checks: crate::service::NO_CHECKS,
                        scope: Scope::All,
                        object: None,
                        types: Vec::new(),
                        fix,
                        discover: false,
                        evaluate: true,
                        stale_after: DEFAULT_STALE_AFTER,
                        forge: &self.forge,
                        liveness: &self.live,
                        warn: &|_| {},
                        database: DatabaseCheck::new(
                            "/d",
                            None,
                            SchemaCheck {
                                found: 2,
                                latest: 2,
                                state: SchemaState::Current,
                            },
                        ),
                        harness_config: &self.harness_config,
                        scoped: false,
                        clean: None,
                        assume_lost: None,
                        reconcile: None,
                    },
                )
                .unwrap()
        }

        fn kill(&self, harness_id: &str) {
            let id = store::read(&self.store, |r| {
                r.session_by_harness(&Harness::ClaudeCode.slug(), harness_id)
            })
            .unwrap()
            .unwrap()
            .id;
            let path = format!("/w/{harness_id}.jsonl");
            store::write(&self.store, |tx| {
                tx.set_session_process(
                    id,
                    &SessionProcess {
                        transcript_path: Some(path.clone()),
                        harness_pid: Some(7),
                        harness_pid_started: Some("then".to_owned()),
                    },
                )
            })
            .unwrap();
            let stale = jiff::Timestamp::from_second(1_794_474_000 - 7 * 3600).unwrap();
            self.live.modified_at(&path, stale);
        }

        fn liveness(&self, harness_id: &str) -> Liveness {
            store::read(&self.store, |r| {
                r.session_by_harness(&Harness::ClaudeCode.slug(), harness_id)
            })
            .unwrap()
            .unwrap()
            .liveness
        }
    }

    fn session(id: &str) -> Caller {
        Caller {
            session: Some(SessionRef::Harness(Harness::ClaudeCode, id.to_owned())),
            source: Source::Agent,
        }
    }

    /// `--fix` run from a session writes what it reported: it neither
    /// revives the caller (dead this run or before) nor creates one.
    #[test]
    fn fix_from_a_session_writes_what_it_reports() {
        let w = W::new();
        let o = w.register(&session("me"), "/w/a");
        w.kill("me");
        let r = w.run(&session("me"), true);
        assert_eq!(r.changes, 2, "the session and its orphan");
        assert_eq!(w.liveness("me"), Liveness::PresumedDead);
        let row = store::read(&w.store, |r| r.object(o)).unwrap().unwrap();
        assert!(row.orphaned);
        let again = w.run(&session("me"), true);
        assert_eq!(again.changes, 0, "{:?} {:?}", again.sessions, again.objects);
        assert_eq!(w.liveness("me"), Liveness::PresumedDead, "not revived");
        assert!(
            store::read(&w.store, |r| r.object(o))
                .unwrap()
                .unwrap()
                .orphaned,
            "still orphaned"
        );
        w.run(&session("first-seen"), true);
        assert!(
            store::read(&w.store, |r| {
                r.session_by_harness(&Harness::ClaudeCode.slug(), "first-seen")
            })
            .unwrap()
            .is_none(),
            "doctor creates no session"
        );
    }

    /// Changes an object's stored status the first time doctor reads the
    /// harness configurations: after the run read its rows and located
    /// them, before its write transaction (as another process would).
    struct ChangesStatusMeanwhile<'a> {
        store: &'a InMemoryStore,
        object: ObjectId,
        to: Status,
        done: std::sync::atomic::AtomicBool,
        inner: crate::fakes::FakeHarnessConfig,
    }

    impl crate::ports::HarnessConfigPort for ChangesStatusMeanwhile<'_> {
        fn hook_config(&self, harness: Harness) -> crate::harness_config::HookConfig {
            if !self.done.swap(true, std::sync::atomic::Ordering::SeqCst) {
                store::write(self.store, |tx| {
                    tx.set_status(
                        self.object,
                        &StatusUpdate {
                            status: self.to,
                            reason: "another process".to_owned(),
                            needs_validation: false,
                            checked_at: "t".to_owned(),
                            now: "t".to_owned(),
                            planes: crate::model::ObjectPlanes::for_initial_status(self.to, "t"),
                        },
                    )
                })
                .unwrap();
            }
            self.inner.hook_config(harness)
        }
    }

    /// Review R4-N2: a status another process wrote between the run's
    /// read and its transaction is not this run's fix: no `fixed`, no
    /// `doctor-fix` row.
    #[test]
    fn a_status_written_meanwhile_by_another_process_is_not_reported_fixed() {
        let w = W::new();
        let human = Caller {
            session: None,
            source: Source::Human,
        };
        let o = w.register(&human, "/w/a");
        w.fs.remove("/w/a");
        let meanwhile = ChangesStatusMeanwhile {
            store: &w.store,
            object: o,
            to: Status::Gone,
            done: std::sync::atomic::AtomicBool::new(false),
            inner: crate::fakes::FakeHarnessConfig::new(),
        };
        let r = w
            .svc()
            .doctor(
                &human,
                &DoctorRequest {
                    checks: crate::service::NO_CHECKS,
                    scope: Scope::All,
                    object: None,
                    types: Vec::new(),
                    fix: true,
                    discover: false,
                    evaluate: true,
                    stale_after: DEFAULT_STALE_AFTER,
                    forge: &w.forge,
                    liveness: &w.live,
                    warn: &|_| {},
                    database: DatabaseCheck::new(
                        "/d",
                        None,
                        SchemaCheck {
                            found: 2,
                            latest: 2,
                            state: SchemaState::Current,
                        },
                    ),
                    harness_config: &meanwhile,
                    scoped: false,
                    clean: None,
                    assume_lost: None,
                    reconcile: None,
                },
            )
            .unwrap();
        assert!(meanwhile.done.load(std::sync::atomic::Ordering::SeqCst));
        let check = r.objects.iter().find(|c| c.id == o).unwrap();
        assert!(check.fix_recommended, "the run saw active, found missing");
        assert!(!check.fixed, "the other process made the change");
        let fixes = store::read(&w.store, |r| r.actions(Some(o)))
            .unwrap()
            .into_iter()
            .filter(|a| a.action == Action::DoctorFix)
            .count();
        assert_eq!(fixes, 0);
        // The same run with nothing in between does report it.
        let w = W::new();
        let o = w.register(&human, "/w/a");
        w.fs.remove("/w/a");
        let r = w.run(&human, true);
        assert!(r.objects.iter().find(|c| c.id == o).unwrap().fixed);
    }

    /// The binding status rules, as `--fix` writes them.
    #[test]
    fn fix_applies_the_status_rules_for_every_status() {
        let w = W::new();
        let human = Caller {
            session: None,
            source: Source::Human,
        };
        let mut seeded = Vec::new();
        for (i, status) in Status::ALL
            .iter()
            .copied()
            .filter(|s| *s != Status::Ready)
            .enumerate()
        {
            let missing = w.register(&human, &format!("/w/missing-{i}"));
            let present = w.register(&human, &format!("/w/present-{i}"));
            w.fs.remove(format!("/w/missing-{i}"));
            store::write(&w.store, |tx| {
                for id in [missing, present] {
                    tx.set_status(
                        id,
                        &StatusUpdate {
                            status,
                            reason: "seeded".to_owned(),
                            needs_validation: false,
                            checked_at: "t".to_owned(),
                            now: "t".to_owned(),
                            planes: crate::model::ObjectPlanes::for_initial_status(status, "t"),
                        },
                    )?;
                }
                Ok(())
            })
            .unwrap();
            seeded.push((status, missing, present));
        }
        w.run(&human, true);
        for (status, missing, present) in seeded {
            let get = |id| {
                store::read(&w.store, |r| r.object(id))
                    .unwrap()
                    .unwrap()
                    .status
            };
            let live = matches!(status, Status::Active | Status::Blocked | Status::Ready);
            let after_missing = if live { Status::Gone } else { status };
            assert_eq!(get(missing), after_missing, "{status}, missing");
            let after_present = if status == Status::Blocked {
                Status::Active
            } else {
                status
            };
            assert_eq!(get(present), after_present, "{status}, present");
        }
    }

    /// A worktree directory deleted without `git worktree remove` is still
    /// listed by git; it is skipped, and the other candidates remain.
    #[test]
    fn a_stale_worktree_entry_does_not_hide_the_others() {
        let w = W::new();
        w.fs.dir("/r/x/.git").dir("/r/x-b");
        w.git.repo(FakeRepo {
            common_dir: "/r/x/.git".into(),
            worktrees: vec!["/r/x".into(), "/r/x-a".into(), "/r/x-b".into()],
            remotes: std::collections::BTreeMap::new(),
            refs: ["refs/heads/main".to_owned()].into(),
        });
        let wt = w
            .types
            .get("worktree")
            .unwrap()
            .canonicalize(&RawLocator::new("/r/x", "/r/x"), &w.svc().ports)
            .unwrap();
        let found = w
            .types
            .get("worktree")
            .unwrap()
            .discover(&[wt], &w.svc().ports)
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(
            found.iter().map(|l| l.key.as_str()).collect::<Vec<_>>(),
            vec!["worktree:/r/x-b?repo=/r/x/.git"]
        );
    }
}
