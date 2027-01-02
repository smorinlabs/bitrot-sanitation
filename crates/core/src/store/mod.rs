//! The `Store` port (design §1.2, §3): all persistence.
//!
//! Stores implement primitive reads and writes only. Every rule (trust,
//! `needs_validation`, status derivation, the action log entry for each
//! fact) lives once, in [`crate::service`], and runs inside one
//! [`Store::write`] transaction. Both stores therefore apply the same rules
//! by construction; [`contract::assert_store_contract`] checks that their
//! primitives behave alike.

mod memory;

pub mod contract;

pub use memory::InMemoryStore;

use crate::dbio::{Snapshot, Tables};
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    Action, ActionId, ActionRow, BackupRefId, BackupRefRow, BackupRefState, BlockerId, BlockerRow,
    BlockerState, ClaimRow, CloseMetadata, HarnessSlug, HookEventRow, Liveness, NewBackupRef,
    NewBlocker, NewObject, NewQuarantineItem, NoteRow, ObjectCommands, ObjectId, ObjectLinkRow,
    ObjectProvenance, ObjectRow, QuarantineItemId, QuarantineMarker, QuarantineRow,
    QuarantineState, QuarantineSummary, RegistrationId, RegistrationRow, ScopeProvenance,
    SessionEnd, SessionId, SessionLinkRow, SessionProcess, SessionRow, Source, StartSource,
    StatusUpdate,
};

/// Action kinds that do not relate a session to an object by intent, so
/// the D-21 scope ignores them (design §7, as built P03): a session that
/// evaluates or reconciles another session's object does not take it on.
pub const NON_SCOPING_ACTIONS: &[Action] = &[
    Action::BlockerEvaluate,
    Action::Doctor,
    Action::DoctorFix,
    Action::Reconcile,
    Action::ReconcileVerify,
    Action::ReconcileReopen,
    Action::CheckRun,
    Action::Import,
    Action::Prune,
];

/// Hook event names that affirmatively verify a session's start hook fired
/// when committed with `outcome = 'ok'` (CF-5).
pub const VERIFIED_START_HOOK_EVENTS: &[&str] = &[
    "session-start",
    "session-created",
    "session-fork",
    "session-forked",
    "subagent-start",
];

/// Directory filter for [`StoreRead::active_sessions_by_instance`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceCwdFilter<'a> {
    /// Match active sessions for the instance regardless of `start_cwd`.
    Any,
    /// Match active sessions whose `start_cwd` equals this exact path.
    Exact(&'a str),
    /// Match active sessions whose `start_cwd` is `NULL`.
    Missing,
}

/// Result alias for store calls.
pub type StoreResult<T> = Result<T, BrotError>;

/// One harness's `hook_events` summary (FR-HOOK-9), from
/// [`StoreRead::hook_event_stats`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookEventStats {
    /// The harness slug.
    pub harness: HarnessSlug,
    /// Its newest row, whenever it was received.
    pub last: HookEventRow,
    /// The plugin version of its newest row that carries one.
    pub plugin_version: Option<String>,
    /// Rows received at or after `since`.
    pub events: usize,
    /// Of those, rows with outcome `error`.
    pub errors: usize,
}

/// Whether a registration's `origin` is a command line that named its
/// session with `--session` (or `--session=`). Such a registration shows
/// nothing about whether the agent shell passes its session in the
/// environment, so the attribution check does not count it (FR-HOOK-5a).
#[must_use]
pub fn origin_names_session_flag(origin: &str) -> bool {
    origin.strip_prefix("argv:").is_some_and(|argv| {
        shell_words::split(argv).is_ok_and(|words| {
            words
                .iter()
                .any(|w| w == "--session" || w.starts_with("--session="))
        })
    })
}

/// Registrations created at or after a time (FR-HOOK-5a), from
/// [`StoreRead::registration_stats`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegistrationStats {
    /// `unattributed` ones: no session was resolved, so no harness is known.
    pub unattributed: usize,
    /// Explicit `agent` and `agent-requested` ones, per harness slug of the
    /// session they resolved to, in harness text order; harnesses with none
    /// are absent. Those whose command line named the session with
    /// `--session` are left out ([`origin_names_session_flag`]).
    pub resolved: Vec<(HarnessSlug, usize)>,
}

/// Reads, inside a read or write transaction.
pub trait StoreRead {
    /// The database's stable machine ID (FR-HOOK-5b).
    ///
    /// # Errors
    /// Storage failure.
    fn machine_id(&self) -> StoreResult<String>;

    /// One object.
    ///
    /// # Errors
    /// Storage failure.
    fn object(&self, id: ObjectId) -> StoreResult<Option<ObjectRow>>;

    /// The unique live locator owner for `(type, locator)` (`status NOT IN
    /// ('cleaned', 'gone', 'quarantined')`), if any (ADR-0001 §2.3).
    ///
    /// # Errors
    /// Storage failure.
    fn object_by_locator(
        &self,
        type_key: &str,
        locator_key: &str,
    ) -> StoreResult<Option<ObjectRow>>;

    /// All objects (live and historical) matching `(type, locator)`, ordered
    /// newest first (`id DESC`; ADR-0001 §2.3).
    ///
    /// # Errors
    /// Storage failure.
    fn objects_by_locator_all(
        &self,
        type_key: &str,
        locator_key: &str,
    ) -> StoreResult<Vec<ObjectRow>>;

    /// Objects ordered by ID: all of them, or (D-7 base) those with at least
    /// one action-log entry from `session` whose action is not in
    /// [`NON_SCOPING_ACTIONS`].
    ///
    /// # Errors
    /// Storage failure.
    fn objects(&self, session: Option<SessionId>) -> StoreResult<Vec<ObjectRow>>;

    /// Live-locator objects (`status NOT IN ('cleaned', 'gone', 'quarantined')`),
    /// optionally restricted to `types` (empty slice returns all live types),
    /// ordered by ID. Backed by SQLite's `objects_live_status` partial index.
    ///
    /// # Errors
    /// Storage failure.
    fn live_objects(&self, types: &[&str]) -> StoreResult<Vec<ObjectRow>>;

    /// An object's registrations, oldest first.
    ///
    /// # Errors
    /// Storage failure.
    fn registrations(&self, object: ObjectId) -> StoreResult<Vec<RegistrationRow>>;

    /// An object's notes, oldest first.
    ///
    /// # Errors
    /// Storage failure.
    fn notes(&self, object: ObjectId) -> StoreResult<Vec<NoteRow>>;

    /// `depends_on` links where the object is either end, oldest first.
    ///
    /// # Errors
    /// Storage failure.
    fn object_links(&self, object: ObjectId) -> StoreResult<Vec<ObjectLinkRow>>;

    /// One blocker.
    ///
    /// # Errors
    /// Storage failure.
    fn blocker(&self, id: BlockerId) -> StoreResult<Option<BlockerRow>>;

    /// Blockers ordered by ID: of one object, or all.
    ///
    /// # Errors
    /// Storage failure.
    fn blockers(&self, object: Option<ObjectId>) -> StoreResult<Vec<BlockerRow>>;

    /// Action-log entries ordered by ID: of one object, or all.
    ///
    /// # Errors
    /// Storage failure.
    fn actions(&self, object: Option<ObjectId>) -> StoreResult<Vec<ActionRow>>;

    /// The action-log entry of this kind with the highest ID, if any: one
    /// targeted read, not the whole log (P09-T06).
    ///
    /// # Errors
    /// Storage failure.
    fn newest_action(&self, kind: Action) -> StoreResult<Option<ActionRow>>;

    /// One session.
    ///
    /// # Errors
    /// Storage failure.
    fn session(&self, id: SessionId) -> StoreResult<Option<SessionRow>>;

    /// The session with this harness identity.
    ///
    /// # Errors
    /// Storage failure.
    fn session_by_harness(
        &self,
        harness: &HarnessSlug,
        harness_session_id: &str,
    ) -> StoreResult<Option<SessionRow>>;

    /// Active sessions owned by `(harness, instance_id)` matching `cwd`,
    /// ordered by ID. Backed by SQLite's `sessions_instance_cwd` partial index
    /// (Migration 16, ADR-0001 §2.4).
    ///
    /// # Errors
    /// Storage failure.
    fn active_sessions_by_instance(
        &self,
        harness: &HarnessSlug,
        instance_id: &str,
        cwd: InstanceCwdFilter<'_>,
    ) -> StoreResult<Vec<SessionRow>>;

    /// All sessions ordered by ID.
    ///
    /// # Errors
    /// Storage failure.
    fn sessions(&self) -> StoreResult<Vec<SessionRow>>;

    /// Links where the session is either end.
    ///
    /// # Errors
    /// Storage failure.
    fn session_links(&self, session: SessionId) -> StoreResult<Vec<SessionLinkRow>>;

    /// Every table, row by row, for `db export` (NFR-STO-4).
    ///
    /// # Errors
    /// Storage failure.
    fn snapshot(&self) -> StoreResult<Snapshot>;

    /// The D-21 walk (design §7): `session` plus every session reached from
    /// it over `continues` and `spawned` links (`src` to `dst`), recursively;
    /// `forked_from` is never followed. Terminates on cycles. Ordered by ID.
    ///
    /// # Errors
    /// Storage failure.
    fn related_sessions(&self, session: SessionId) -> StoreResult<Vec<SessionId>>;

    /// Sessions in `session`'s D-21 scope paired with whether each session is
    /// authoritatively reachable (`hook`/`human` path exists) or reachable
    /// only via at least one `inferred` link (`SCOPE_CTE` provenance), ordered
    /// by session ID.
    ///
    /// # Errors
    /// Storage failure.
    fn related_session_provenance(
        &self,
        session: SessionId,
    ) -> StoreResult<Vec<(SessionId, ScopeProvenance)>>;

    /// Objects with an action-log entry from any of
    /// [`related_sessions`](Self::related_sessions)`(session)`, ordered by ID.
    /// Entries whose action is in [`NON_SCOPING_ACTIONS`] do not count.
    ///
    /// # Errors
    /// Storage failure.
    fn related_objects(&self, session: SessionId) -> StoreResult<Vec<ObjectRow>>;

    /// Whether a committed `hook_events` row already carries this delivery key
    /// (schema v13 exact-once hook delivery deduplication).
    ///
    /// # Errors
    /// Storage failure.
    fn has_delivery_key(&self, key: &str) -> StoreResult<bool>;

    /// Whether `session` has at least one committed (`outcome = 'ok'`) start
    /// hook event in [`VERIFIED_START_HOOK_EVENTS`] (CF-5 narrow lookup).
    ///
    /// # Errors
    /// Storage failure.
    fn has_verified_start_hook(&self, session: SessionId) -> StoreResult<bool>;

    /// Every `hook_events` row, ordered by ID (FR-HOOK-9).
    ///
    /// # Errors
    /// Storage failure.
    fn hook_events(&self) -> StoreResult<Vec<HookEventRow>>;

    /// The `hook_events` rows of every session in
    /// [`related_sessions`](Self::related_sessions)`(session)`, ordered by ID
    /// (P54).
    ///
    /// # Errors
    /// Storage failure.
    fn related_hook_events(&self, session: SessionId) -> StoreResult<Vec<HookEventRow>>;

    /// A summary per harness that has any `hook_events` row, in harness
    /// text order, counting rows received at or after `since` (FR-HOOK-9).
    ///
    /// # Errors
    /// Storage failure.
    fn hook_event_stats(&self, since: &str) -> StoreResult<Vec<HookEventStats>>;

    /// Counts of the registrations created at or after `since`
    /// (FR-HOOK-5a).
    ///
    /// # Errors
    /// Storage failure.
    fn registration_stats(&self, since: &str) -> StoreResult<RegistrationStats>;

    /// The `clean_claims` row of one object (design §3.2, migration 4).
    ///
    /// # Errors
    /// Storage failure.
    fn claim(&self, object: ObjectId) -> StoreResult<Option<ClaimRow>>;

    /// `clean_claims` rows ordered by object ID: of one claim group (its
    /// leader's ID), or every row.
    ///
    /// # Errors
    /// Storage failure.
    fn claims(&self, leader: Option<ObjectId>) -> StoreResult<Vec<ClaimRow>>;

    /// One `quarantine_items` row.
    ///
    /// # Errors
    /// Storage failure.
    fn quarantine_item(&self, id: QuarantineItemId) -> StoreResult<Option<QuarantineRow>>;

    /// The object's live (`pending` or `held`) row; there is at most one.
    ///
    /// # Errors
    /// Storage failure.
    fn live_quarantine_item(&self, object: ObjectId) -> StoreResult<Option<QuarantineRow>>;

    /// `quarantine_items` rows in any of `states` (every row when `states`
    /// is empty), ordered by ID.
    ///
    /// # Errors
    /// Storage failure.
    fn quarantine_items(&self, states: &[QuarantineState]) -> StoreResult<Vec<QuarantineRow>>;

    /// Whether the object's action log holds any `override` action
    /// (`! overridden`, design §9.2).
    ///
    /// # Errors
    /// Storage failure.
    fn has_override(&self, object: ObjectId) -> StoreResult<bool>;

    /// One `backup_refs` row (design §3.2, migration 8).
    ///
    /// # Errors
    /// Storage failure.
    fn backup_ref(&self, id: BackupRefId) -> StoreResult<Option<BackupRefRow>>;

    /// `backup_refs` rows in any of `states` (every row when `states` is
    /// empty), ordered by ID.
    ///
    /// # Errors
    /// Storage failure.
    fn backup_refs(&self, states: &[BackupRefState]) -> StoreResult<Vec<BackupRefRow>>;

    /// `backup_refs` rows for one object in any of `states` (every state
    /// when `states` is empty), ordered by ID.
    ///
    /// # Errors
    /// Storage failure.
    fn backup_refs_for_object(
        &self,
        object: ObjectId,
        states: &[BackupRefState],
    ) -> StoreResult<Vec<BackupRefRow>>;

    /// `backup_refs` rows linked to one `quarantine_items` row, ordered by ID.
    ///
    /// # Errors
    /// Storage failure.
    fn backup_refs_for_quarantine_item(
        &self,
        item: QuarantineItemId,
    ) -> StoreResult<Vec<BackupRefRow>>;

    /// Fast read-only summary of held quarantine items and expired standalone
    /// backup refs (P29), used by opportunistic auto-purge and `notify` mode.
    ///
    /// # Errors
    /// Storage failure.
    fn quarantine_summary(
        &self,
        cutoff: &str,
        max_size_bytes: Option<u64>,
    ) -> StoreResult<QuarantineSummary>;

    /// Verify every canonical schema table exists via a bounded O(1) metadata
    /// check without scanning table contents (`H8`).
    ///
    /// # Errors
    /// Storage failure when any required table is absent or unreadable.
    fn verify_schema_tables(&self) -> StoreResult<()> {
        Ok(())
    }

    /// Read one key from the `meta` key-value table, if present.
    ///
    /// # Errors
    /// Storage failure.
    fn meta_get(&self, key: &str) -> StoreResult<Option<String>>;
}

/// Writes, inside one write transaction. No primitive changes an
/// action-log entry, and only [`StoreTx::prune_objects`] removes any
/// (FR-OBJ-11, NFR-STO-7).
pub trait StoreTx: StoreRead {
    /// Insert an object; fails if (type, locator) exists.
    ///
    /// # Errors
    /// Storage failure or constraint violation.
    fn insert_object(&mut self, object: &NewObject) -> StoreResult<ObjectId>;

    /// Write status, reason, `needs_validation`, and timestamps together.
    ///
    /// # Errors
    /// Storage failure, or the object does not exist.
    fn set_status(&mut self, id: ObjectId, update: &StatusUpdate) -> StoreResult<()>;

    /// Write auto-close provenance and bypass metadata for an object (schema v10).
    ///
    /// # Errors
    /// Storage failure, or the object does not exist.
    fn set_close_metadata(&mut self, id: ObjectId, close: &CloseMetadata) -> StoreResult<()>;

    /// Write validation provenance, creation SHA, repository common dir, and
    /// creation-proving metadata for an object (schema v14, P36).
    ///
    /// # Errors
    /// Storage failure, or the object does not exist.
    fn set_provenance(&mut self, id: ObjectId, provenance: &ObjectProvenance) -> StoreResult<()>;

    /// Upsert one key in the `meta` key-value table.
    ///
    /// # Errors
    /// Storage failure.
    fn meta_set(&mut self, key: &str, value: &str) -> StoreResult<()>;

    /// Append a registration.
    ///
    /// # Errors
    /// Storage failure.
    fn insert_registration(
        &mut self,
        object: ObjectId,
        session: Option<SessionId>,
        source: Source,
        origin: &str,
        now: &str,
    ) -> StoreResult<RegistrationId>;

    /// Record a coalesced repeat on an existing registration (schema v13):
    /// increments `registrations.seen_count`, advances `registrations.last_seen_at`
    /// monotonically (`max(last_seen_at, now)`), and bumps `objects.revision`
    /// without altering `objects.created_at`, `objects.updated_at`,
    /// `objects.status_checked_at`, or `registrations.created_at`.
    ///
    /// # Errors
    /// Storage failure, or the registration does not belong to `object`.
    fn bump_registration(
        &mut self,
        object: ObjectId,
        id: RegistrationId,
        now: &str,
    ) -> StoreResult<()>;

    /// Insert a session; fails if (harness, harness session ID) exists.
    ///
    /// # Errors
    /// Storage failure or constraint violation.
    fn insert_session(
        &mut self,
        harness: &HarnessSlug,
        harness_session_id: &str,
        start_source: StartSource,
        now: &str,
    ) -> StoreResult<SessionId>;

    /// Write or clear a session's `instance_id` (schema v16, ADR-0001 §2.4).
    ///
    /// # Errors
    /// Storage failure, or the session does not exist.
    fn set_session_instance_id(
        &mut self,
        id: SessionId,
        instance_id: Option<&str>,
    ) -> StoreResult<()>;

    /// Append a note.
    ///
    /// # Errors
    /// Storage failure.
    fn insert_note(&mut self, note: &NoteRow) -> StoreResult<()>;

    /// Add a `depends_on` link; `Ok(false)` when it already exists.
    ///
    /// # Errors
    /// Storage failure, a self-link, or either object does not exist.
    fn insert_object_link(&mut self, src: ObjectId, dst: ObjectId, now: &str) -> StoreResult<bool>;

    /// Add an open blocker.
    ///
    /// # Errors
    /// Storage failure.
    fn insert_blocker(
        &mut self,
        object: ObjectId,
        blocker: &NewBlocker,
        session: Option<SessionId>,
        now: &str,
    ) -> StoreResult<BlockerId>;

    /// Mark a blocker resolved.
    ///
    /// # Errors
    /// Storage failure, or the blocker does not exist.
    fn resolve_blocker(
        &mut self,
        id: BlockerId,
        session: Option<SessionId>,
        note: Option<&str>,
        now: &str,
    ) -> StoreResult<()>;

    /// Record one evaluation of a checked blocker (FR-STAT-8): its result
    /// (`true`, `false`, or `unknown`), the time, and its state after it.
    ///
    /// # Errors
    /// Storage failure, an invalid result, or the blocker does not exist.
    fn record_evaluation(
        &mut self,
        id: BlockerId,
        result: &str,
        state: BlockerState,
        now: &str,
    ) -> StoreResult<()>;

    /// Append an action-log entry (its `id` field is ignored).
    ///
    /// # Errors
    /// Storage failure.
    fn append_action(&mut self, action: &ActionRow) -> StoreResult<ActionId>;

    /// Insert exported rows as they are, keeping their IDs, parents first
    /// (`db import`). Tables absent from `tables` are skipped.
    ///
    /// # Errors
    /// An unknown table or column, a constraint violation, or storage
    /// failure.
    fn import_tables(&mut self, tables: &Tables) -> StoreResult<()>;

    /// Delete these objects and every row that refers to them, their
    /// action-log entries included (`db prune`, NFR-STO-7). The only way to
    /// remove an action-log entry; SQLite allows it by setting
    /// `prune_in_progress` for the duration (design §3.2).
    ///
    /// # Errors
    /// Storage failure.
    fn prune_objects(&mut self, ids: &[ObjectId]) -> StoreResult<()>;

    /// Add a session link; `Ok(false)` when (src, dst, kind) already exists.
    ///
    /// # Errors
    /// Storage failure, a self-link, an unknown kind or link source, or
    /// either session does not exist.
    fn insert_session_link(&mut self, link: &SessionLinkRow, now: &str) -> StoreResult<bool>;

    /// Write a session's liveness and when it was checked.
    ///
    /// # Errors
    /// Storage failure, or the session does not exist.
    fn set_session_liveness(
        &mut self,
        id: SessionId,
        liveness: Liveness,
        checked_at: &str,
    ) -> StoreResult<()>;

    /// Record the facts liveness reads (design §10.4): transcript path,
    /// harness PID, and that process's start time.
    ///
    /// # Errors
    /// Storage failure, or the session does not exist.
    fn set_session_process(&mut self, id: SessionId, process: &SessionProcess) -> StoreResult<()>;

    /// Write how a session started and its starting directory, as given.
    ///
    /// # Errors
    /// Storage failure, or the session does not exist.
    fn set_session_start(
        &mut self,
        id: SessionId,
        source: StartSource,
        cwd: Option<&str>,
    ) -> StoreResult<()>;

    /// `Some`: mark the session `ended` with its reason and time. `None`:
    /// make it `active` again and clear both (a resumed session keeps its
    /// ID).
    ///
    /// # Errors
    /// Storage failure, or the session does not exist.
    fn set_session_end(&mut self, id: SessionId, end: Option<&SessionEnd>) -> StoreResult<()>;

    /// Write `last_event_at`.
    ///
    /// # Errors
    /// Storage failure, or the session does not exist.
    fn set_last_event(&mut self, id: SessionId, at: &str) -> StoreResult<()>;

    /// Write `last_fyi_at`: when the session-start context last covered
    /// the session (FR-STAT-7).
    ///
    /// # Errors
    /// Storage failure, or the session does not exist.
    fn set_last_fyi(&mut self, id: SessionId, at: &str) -> StoreResult<()>;

    /// Write an object's three command columns as given (design §11);
    /// moves `updated_at`.
    ///
    /// # Errors
    /// Storage failure, or the object does not exist.
    fn set_commands(
        &mut self,
        id: ObjectId,
        commands: &ObjectCommands,
        now: &str,
    ) -> StoreResult<()>;

    /// Set or clear the `orphaned` flag (FR-OBJ-4d); moves `updated_at`.
    ///
    /// # Errors
    /// Storage failure, or the object does not exist.
    fn set_orphaned(&mut self, id: ObjectId, orphaned: bool, now: &str) -> StoreResult<()>;

    /// Append one `hook_events` row (its `id` field is ignored).
    ///
    /// # Errors
    /// Storage failure, or `session_id` names no session.
    fn insert_hook_event(&mut self, event: &HookEventRow) -> StoreResult<i64>;

    /// Insert a `clean_claims` row (design §9.1 step 10a item 3).
    ///
    /// # Errors
    /// `BROT508` when the object already has one; a constraint violation
    /// (a prior status other than `active`, `ready` or `gone`, an unknown
    /// object, leader or session); storage failure.
    fn insert_claim(&mut self, claim: &ClaimRow) -> StoreResult<()>;

    /// Delete every claim row of the group `leader` leads; returns how many.
    ///
    /// # Errors
    /// Storage failure.
    fn delete_claims(&mut self, leader: ObjectId) -> StoreResult<usize>;

    /// Write `effect_started_at` on the object's claim row.
    ///
    /// # Errors
    /// The object has no claim row, or storage failure.
    fn set_effect_started(&mut self, object: ObjectId, at: &str) -> StoreResult<()>;

    /// Insert a `pending` row with method `rename`.
    ///
    /// # Errors
    /// `BROT508` when the object already has a `pending` or `held` row
    /// (`quarantine_items_one_live`); an unknown object; storage failure.
    fn insert_quarantine_item(&mut self, item: &NewQuarantineItem)
    -> StoreResult<QuarantineItemId>;

    /// Write the row's `area_id` and `quarantine_path` (capture step 3).
    ///
    /// # Errors
    /// No such row, or storage failure.
    fn set_quarantine_place(
        &mut self,
        id: QuarantineItemId,
        area_id: &str,
        quarantine_path: &str,
    ) -> StoreResult<()>;

    /// Record the item's payload byte size at capture time (migration 9, P29).
    ///
    /// # Errors
    /// No such row, or storage failure.
    fn set_quarantine_size(&mut self, id: QuarantineItemId, size_bytes: i64) -> StoreResult<()>;

    /// Set (`Some`) or clear (`None`) one phase marker.
    ///
    /// # Errors
    /// No such row, or storage failure.
    fn set_quarantine_marker(
        &mut self,
        id: QuarantineItemId,
        marker: QuarantineMarker,
        at: Option<&str>,
    ) -> StoreResult<()>;

    /// Move the row to `state` at `at`: `held` writes `moved_at`;
    /// `abandoned`, `restored` and `purged` write `closed_at`.
    ///
    /// # Errors
    /// `BROT000` for `held` on a row without `verified_at` (design §9.5:
    /// only a verified row is ever held); `BROT508` for a second live row;
    /// no such row; storage failure.
    fn set_quarantine_state(
        &mut self,
        id: QuarantineItemId,
        state: QuarantineState,
        at: &str,
    ) -> StoreResult<()>;

    /// Insert a `held` `backup_refs` row (design §3.2, migration 8).
    ///
    /// # Errors
    /// Foreign-key violation (unknown object or quarantine item), or
    /// storage failure.
    fn insert_backup_ref(&mut self, item: &NewBackupRef) -> StoreResult<BackupRefId>;

    /// Move a `backup_refs` row to `state` at `at`: `restored` and `purged`
    /// write `closed_at`; `held` clears `closed_at`.
    ///
    /// # Errors
    /// No such row, or storage failure.
    fn set_backup_ref_state(
        &mut self,
        id: BackupRefId,
        state: BackupRefState,
        at: &str,
    ) -> StoreResult<()>;

    /// Set (`Some`) or clear (`None`) `backup_refs.restore_started_at`
    /// (schema v16, ADR-0001 §2.3).
    ///
    /// # Errors
    /// No such row, or storage failure.
    fn set_backup_ref_restore_started(
        &mut self,
        id: BackupRefId,
        at: Option<&str>,
    ) -> StoreResult<()>;

    /// Increment `objects.lifetime` by 1 and bump `objects.revision` without
    /// changing status (ADR-0001 §2.3.2 Case A: pending unverified close revival
    /// increments lifetime before inserting the new registration).
    ///
    /// # Errors
    /// Storage failure, or the object does not exist.
    fn increment_lifetime(&mut self, id: ObjectId) -> StoreResult<()>;

    /// Detach a `backup_refs` row onto a dedicated historical `disposed`
    /// `ObjectId`, clearing `quarantine_item_id` and `restore_started_at`
    /// atomically (ADR-0001 §2.4 Step 3b runtime detachment).
    ///
    /// # Errors
    /// Foreign-key violation or storage failure.
    fn detach_backup_ref(&mut self, id: BackupRefId, new_object: ObjectId) -> StoreResult<()>;

    /// Reassign post-hold registrations, notes, blockers, and inbound
    /// dependencies from a rolled-back legacy quarantined object onto a fresh
    /// live `ObjectId` (ADR-0001 §2.3.3 / §2.4 Step 3a).
    ///
    /// # Errors
    /// Foreign-key violation or storage failure.
    fn reassign_post_hold_rows(&mut self, spec: &PostHoldSplit) -> StoreResult<()>;
}

/// Reassignment specification for splitting un-migrated post-hold rows off a
/// legacy quarantined object onto a fresh live [`ObjectId`] during restore
/// rollback (ADR-0001 §2.3.3 / §2.4 Step 3a).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostHoldSplit {
    /// Legacy quarantined source object.
    pub old_object: ObjectId,
    /// Newly allocated live destination object.
    pub new_object: ObjectId,
    /// Post-hold registration IDs to move onto `new_object`.
    pub registrations: Vec<RegistrationId>,
    /// Lifetime generation stamped onto all moved registrations.
    pub new_lifetime: i64,
    /// 0-based indices into `old_object`'s notes (ordered by ID) to move onto `new_object`.
    pub note_indices: Vec<usize>,
    /// Post-hold blocker IDs on `old_object` to move onto `new_object`.
    pub blockers: Vec<BlockerId>,
    /// Post-hold inbound `object-cleaned` blocker IDs whose `reference` moves to `new_object`.
    pub inbound_blockers: Vec<BlockerId>,
    /// Source object IDs of post-hold inbound `depends_on` links whose `dst` moves to `new_object`.
    pub inbound_link_srcs: Vec<ObjectId>,
}

/// The persistence port: short read and write transactions.
///
/// `write` commits when the closure returns `Ok` and rolls back otherwise.
pub trait Store: Send + Sync {
    /// Run `f` against a consistent read view.
    ///
    /// # Errors
    /// The closure's error, or a storage failure.
    fn read(&self, f: &mut dyn FnMut(&dyn StoreRead) -> StoreResult<()>) -> StoreResult<()>;

    /// Run `f` in one write transaction (`BEGIN IMMEDIATE` for SQLite).
    ///
    /// # Errors
    /// The closure's error (after rollback), or a storage failure.
    fn write(&self, f: &mut dyn FnMut(&mut dyn StoreTx) -> StoreResult<()>) -> StoreResult<()>;

    /// [`Store::write`] for the record of something that already happened
    /// outside the database: the `check-run` entry of a check command that
    /// ran (FR-CLOUD-7f). A pending signal does not refuse it, and it does
    /// not count as the command's committed write, so the command still
    /// ends with the signal's status (P06 review F5). Nothing else may use
    /// it. Whatever the closure writes commits with the entry: when the
    /// caller's `sessions` row is first seen there (`object mark-cleaned`
    /// creates it), that row commits too (round 2, N7).
    ///
    /// # Errors
    /// The closure's error (after rollback), or a storage failure.
    fn write_record(
        &self,
        f: &mut dyn FnMut(&mut dyn StoreTx) -> StoreResult<()>,
    ) -> StoreResult<()> {
        self.write(f)
    }
}

/// `BROT508`: the object already has a claim row.
#[must_use]
pub fn claim_taken(object: ObjectId) -> BrotError {
    BrotError::new(
        ErrorCode::CleanClaimRefused,
        format!("{object} is already claimed by a clean"),
    )
}

/// `BROT508`: the object already has a `pending` or `held` quarantine row.
#[must_use]
pub fn live_row_taken(object: ObjectId) -> BrotError {
    BrotError::new(
        ErrorCode::CleanClaimRefused,
        format!("{object} already has a live quarantine item"),
    )
}

/// `BROT000`: a row without `verified_at` never becomes `held` (§9.5).
#[must_use]
pub fn unverified_hold(id: QuarantineItemId) -> BrotError {
    BrotError::new(
        ErrorCode::Unexpected,
        format!("quarantine item {id} has no verified_at and cannot become held"),
    )
}

fn no_result() -> BrotError {
    BrotError::new(ErrorCode::Unexpected, "store closure produced no result")
}

/// [`Store::read`] returning a value.
///
/// # Errors
/// The closure's error, or a storage failure.
pub fn read<T>(
    store: &dyn Store,
    mut f: impl FnMut(&dyn StoreRead) -> StoreResult<T>,
) -> StoreResult<T> {
    let mut out = None;
    store.read(&mut |r| {
        out = Some(f(r)?);
        Ok(())
    })?;
    out.ok_or_else(no_result)
}

/// [`Store::write_record`] returning a value.
///
/// # Errors
/// The closure's error (after rollback), or a storage failure.
pub fn write_record<T>(
    store: &dyn Store,
    mut f: impl FnMut(&mut dyn StoreTx) -> StoreResult<T>,
) -> StoreResult<T> {
    let mut out = None;
    store.write_record(&mut |tx| {
        out = Some(f(tx)?);
        Ok(())
    })?;
    out.ok_or_else(no_result)
}

/// [`Store::write`] returning a value.
///
/// # Errors
/// The closure's error (after rollback), or a storage failure.
pub fn write<T>(
    store: &dyn Store,
    mut f: impl FnMut(&mut dyn StoreTx) -> StoreResult<T>,
) -> StoreResult<T> {
    let mut out = None;
    store.write(&mut |tx| {
        out = Some(f(tx)?);
        Ok(())
    })?;
    out.ok_or_else(no_result)
}
