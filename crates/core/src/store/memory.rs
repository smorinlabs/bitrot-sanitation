//! `InMemoryStore`: the shipped fake (R01 F013).
//!
//! A write runs against a copy of the state and replaces it only on `Ok`,
//! which gives the same all-or-nothing behavior as a SQLite transaction.

use std::collections::BTreeSet;
use std::sync::Mutex;

mod dump;

use super::{
    HookEventStats, InstanceCwdFilter, NON_SCOPING_ACTIONS, PostHoldSplit, RegistrationStats,
    Store, StoreRead, StoreResult, StoreTx, VERIFIED_START_HOOK_EVENTS,
};
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    Action, ActionId, ActionRow, BackupRefId, BackupRefRow, BackupRefState, BlockerId, BlockerKind,
    BlockerRow, BlockerState, CLAIM_PRIOR_STATUSES, ClaimRow, CloseMetadata, HarnessSlug,
    HookEventRow, LedgerState, Liveness, NewBackupRef, NewBlocker, NewObject, NewQuarantineItem,
    NoteRow, ObjectCommands, ObjectId, ObjectLinkRow, ObjectProvenance, ObjectRow,
    QuarantineItemId, QuarantineMarker, QuarantineRow, QuarantineState, QuarantineSummary,
    RegistrationId, RegistrationRow, ScopeProvenance, SessionEnd, SessionId, SessionLinkRow,
    SessionProcess, SessionRow, Source, StartSource, Status, StatusUpdate,
};

#[derive(Debug, Clone, Default)]
struct State {
    machine_id: String,
    objects: Vec<ObjectRow>,
    registrations: Vec<RegistrationRow>,
    sessions: Vec<SessionRow>,
    session_links: Vec<SessionLinkRow>,
    notes: Vec<NoteRow>,
    object_links: Vec<ObjectLinkRow>,
    blockers: Vec<BlockerRow>,
    actions: Vec<ActionRow>,
    hook_events: Vec<HookEventRow>,
    /// `clean_claims`, in object-ID order.
    claims: Vec<ClaimRow>,
    /// `quarantine_items`, in ID order.
    quarantine: Vec<QuarantineRow>,
    /// `backup_refs`, in ID order.
    backup_refs: Vec<BackupRefRow>,
    /// `session_links.created_at`, by `(src, dst, kind)`; the row type does
    /// not carry it.
    link_times: std::collections::BTreeMap<(SessionId, SessionId, String), String>,
    /// `id_floor.<table>` (see [`crate::dbio::ID_FLOOR_PREFIX`]).
    floors: std::collections::BTreeMap<String, i64>,
    /// Arbitrary `meta` key-value pairs (for example reconcile throttle timestamps).
    meta: std::collections::BTreeMap<String, String>,
    /// How many times the whole action log was read (`actions(None)`),
    /// shared by every copy of this state (P09-T06).
    whole_log_reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// How many times the whole objects table was scanned (`objects(None)`),
    /// shared by every copy of this state (L3-HOOK-PERF-MAINT).
    whole_object_reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// The next key after the highest in use, as SQLite assigns a rowid; a
/// prune or an import can leave gaps.
fn next_id(ids: impl Iterator<Item = i64>) -> i64 {
    ids.max().unwrap_or(0) + 1
}

fn constraint(message: impl Into<String>) -> BrotError {
    BrotError::new(ErrorCode::Io, message)
}

const FOREIGN_KEY: &str = "FOREIGN KEY constraint failed";

/// The `session_links.kind` and `link_source` CHECKs (design §3.2).
const LINK_KINDS: &[&str] = &["continues", "forked_from", "spawned"];
const LINK_SOURCES: &[&str] = &["hook", "inferred", "human"];
/// The link kinds the D-21 walk follows (design §7).
const FOLLOWED_KINDS: &[&str] = &["continues", "spawned"];

impl State {
    /// When `link` was recorded.
    fn link_time(&self, link: &SessionLinkRow) -> &str {
        self.link_times
            .get(&(link.src, link.dst, link.kind.clone()))
            .map_or("", String::as_str)
    }

    /// `table`'s ID floor, if a prune or an import set one.
    fn floor(&self, table: &str) -> Option<i64> {
        self.floors.get(table).copied()
    }

    /// The `REFERENCES objects(id)` check SQLite applies.
    fn require_object(&self, id: ObjectId) -> StoreResult<()> {
        if self.objects.iter().any(|o| o.id == id) {
            Ok(())
        } else {
            Err(constraint(FOREIGN_KEY))
        }
    }

    fn session_mut(&mut self, id: SessionId) -> StoreResult<&mut SessionRow> {
        self.sessions
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| constraint(format!("no session {id}")))
    }

    fn quarantine_mut(&mut self, id: QuarantineItemId) -> StoreResult<&mut QuarantineRow> {
        self.quarantine
            .iter_mut()
            .find(|q| q.id == id)
            .ok_or_else(|| constraint(format!("no quarantine item {id}")))
    }

    /// The nullable `REFERENCES sessions(id)` check SQLite applies.
    fn require_session(&self, id: Option<SessionId>) -> StoreResult<()> {
        match id {
            Some(s) if !self.sessions.iter().any(|row| row.id == s) => Err(constraint(FOREIGN_KEY)),
            _ => Ok(()),
        }
    }

    /// The nullable `REFERENCES quarantine_items(id)` check SQLite applies.
    fn require_quarantine_item(&self, id: Option<QuarantineItemId>) -> StoreResult<()> {
        match id {
            Some(q) if !self.quarantine.iter().any(|row| row.id == q) => {
                Err(constraint(FOREIGN_KEY))
            }
            _ => Ok(()),
        }
    }

    fn backup_ref_mut(&mut self, id: BackupRefId) -> StoreResult<&mut BackupRefRow> {
        self.backup_refs
            .iter_mut()
            .find(|b| b.id == id)
            .ok_or_else(|| constraint(format!("no backup ref {id}")))
    }
}

impl StoreRead for State {
    fn machine_id(&self) -> StoreResult<String> {
        Ok(self.machine_id.clone())
    }

    fn object(&self, id: ObjectId) -> StoreResult<Option<ObjectRow>> {
        Ok(self.objects.iter().find(|o| o.id == id).cloned())
    }

    fn object_by_locator(
        &self,
        type_key: &str,
        locator_key: &str,
    ) -> StoreResult<Option<ObjectRow>> {
        Ok(self
            .objects
            .iter()
            .find(|o| o.type_key == type_key && o.locator_key == locator_key && o.is_live_locator())
            .cloned())
    }

    fn objects_by_locator_all(
        &self,
        type_key: &str,
        locator_key: &str,
    ) -> StoreResult<Vec<ObjectRow>> {
        let mut matches: Vec<ObjectRow> = self
            .objects
            .iter()
            .filter(|o| o.type_key == type_key && o.locator_key == locator_key)
            .cloned()
            .collect();
        matches.sort_by_key(|a| std::cmp::Reverse(a.id));
        Ok(matches)
    }

    fn objects(&self, session: Option<SessionId>) -> StoreResult<Vec<ObjectRow>> {
        if session.is_none() {
            self.whole_object_reads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(self
            .objects
            .iter()
            .filter(|o| {
                session.is_none_or(|s| {
                    self.actions.iter().any(|a| {
                        a.session_id == Some(s)
                            && a.object_id == Some(o.id)
                            && !super::NON_SCOPING_ACTIONS.contains(&a.action)
                    })
                })
            })
            .cloned()
            .collect())
    }

    fn live_objects(&self, types: &[&str]) -> StoreResult<Vec<ObjectRow>> {
        let mut out: Vec<ObjectRow> = self
            .objects
            .iter()
            .filter(|o| {
                o.is_live_locator() && (types.is_empty() || types.contains(&o.type_key.as_str()))
            })
            .cloned()
            .collect();
        out.sort_by_key(|o| o.id);
        Ok(out)
    }

    fn registrations(&self, object: ObjectId) -> StoreResult<Vec<RegistrationRow>> {
        Ok(self
            .registrations
            .iter()
            .filter(|r| r.object_id == object)
            .cloned()
            .collect())
    }

    fn notes(&self, object: ObjectId) -> StoreResult<Vec<NoteRow>> {
        Ok(self
            .notes
            .iter()
            .filter(|n| n.object_id == object)
            .cloned()
            .collect())
    }

    fn object_links(&self, object: ObjectId) -> StoreResult<Vec<ObjectLinkRow>> {
        Ok(self
            .object_links
            .iter()
            .filter(|l| l.src == object || l.dst == object)
            .cloned()
            .collect())
    }

    fn blocker(&self, id: BlockerId) -> StoreResult<Option<BlockerRow>> {
        Ok(self.blockers.iter().find(|b| b.id == id).cloned())
    }

    fn blockers(&self, object: Option<ObjectId>) -> StoreResult<Vec<BlockerRow>> {
        Ok(self
            .blockers
            .iter()
            .filter(|b| object.is_none_or(|o| b.object_id == o))
            .cloned()
            .collect())
    }

    fn actions(&self, object: Option<ObjectId>) -> StoreResult<Vec<ActionRow>> {
        if object.is_none() {
            self.whole_log_reads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(self
            .actions
            .iter()
            .filter(|a| object.is_none_or(|o| a.object_id == Some(o)))
            .cloned()
            .collect())
    }

    fn newest_action(&self, kind: Action) -> StoreResult<Option<ActionRow>> {
        Ok(self
            .actions
            .iter()
            .filter(|a| a.action == kind)
            .max_by_key(|a| a.id.map(|i| i.0))
            .cloned())
    }

    fn session(&self, id: SessionId) -> StoreResult<Option<SessionRow>> {
        Ok(self.sessions.iter().find(|s| s.id == id).cloned())
    }

    fn session_by_harness(
        &self,
        harness: &HarnessSlug,
        harness_session_id: &str,
    ) -> StoreResult<Option<SessionRow>> {
        Ok(self
            .sessions
            .iter()
            .find(|s| &s.harness == harness && s.harness_session_id == harness_session_id)
            .cloned())
    }

    fn active_sessions_by_instance(
        &self,
        harness: &HarnessSlug,
        instance_id: &str,
        cwd: InstanceCwdFilter<'_>,
    ) -> StoreResult<Vec<SessionRow>> {
        Ok(self
            .sessions
            .iter()
            .filter(|s| {
                &s.harness == harness
                    && s.instance_id.as_deref() == Some(instance_id)
                    && s.liveness == Liveness::Active
                    && match cwd {
                        InstanceCwdFilter::Any => true,
                        InstanceCwdFilter::Exact(dir) => s.start_cwd.as_deref() == Some(dir),
                        InstanceCwdFilter::Missing => s.start_cwd.is_none(),
                    }
            })
            .cloned()
            .collect())
    }

    fn sessions(&self) -> StoreResult<Vec<SessionRow>> {
        Ok(self.sessions.clone())
    }

    fn session_links(&self, session: SessionId) -> StoreResult<Vec<SessionLinkRow>> {
        let mut links: Vec<SessionLinkRow> = self
            .session_links
            .iter()
            .filter(|l| l.src == session || l.dst == session)
            .cloned()
            .collect();
        // SQLite's ORDER BY created_at, src, dst, kind.
        links.sort_by(|a, b| {
            (self.link_time(a), a.src, a.dst, &a.kind).cmp(&(
                self.link_time(b),
                b.src,
                b.dst,
                &b.kind,
            ))
        });
        Ok(links)
    }

    fn snapshot(&self) -> StoreResult<crate::dbio::Snapshot> {
        dump::snapshot(self)
    }

    fn related_sessions(&self, session: SessionId) -> StoreResult<Vec<SessionId>> {
        Ok(self
            .related_session_provenance(session)?
            .into_iter()
            .map(|(sid, _)| sid)
            .collect())
    }

    fn related_session_provenance(
        &self,
        session: SessionId,
    ) -> StoreResult<Vec<(SessionId, ScopeProvenance)>> {
        // Mirrors SQLite `SCOPE_CTE(sid, inferred)`: a `(sid, inferred)` pair is
        // visited at most once, and `Authoritative` (false) wins over `Inferred` (true)
        // when both paths reach the same session.
        let mut seen: BTreeSet<(SessionId, bool)> = BTreeSet::from([(session, false)]);
        let mut todo: Vec<(SessionId, bool)> = vec![(session, false)];
        while let Some((s, inf)) = todo.pop() {
            for l in &self.session_links {
                if l.src == s && FOLLOWED_KINDS.contains(&l.kind.as_str()) {
                    let next_inf = inf || l.link_source == "inferred";
                    if seen.insert((l.dst, next_inf)) {
                        todo.push((l.dst, next_inf));
                    }
                }
            }
        }
        let mut best: std::collections::BTreeMap<SessionId, ScopeProvenance> =
            std::collections::BTreeMap::new();
        for (sid, inf) in seen {
            let prov = if inf {
                ScopeProvenance::Inferred
            } else {
                ScopeProvenance::Authoritative
            };
            best.entry(sid)
                .and_modify(|cur| {
                    if prov == ScopeProvenance::Authoritative {
                        *cur = ScopeProvenance::Authoritative;
                    }
                })
                .or_insert(prov);
        }
        Ok(best.into_iter().collect())
    }

    fn related_objects(&self, session: SessionId) -> StoreResult<Vec<ObjectRow>> {
        let scope: BTreeSet<SessionId> = self.related_sessions(session)?.into_iter().collect();
        Ok(self
            .objects
            .iter()
            .filter(|o| {
                self.actions.iter().any(|a| {
                    a.object_id == Some(o.id)
                        && !NON_SCOPING_ACTIONS.contains(&a.action)
                        && a.session_id.is_some_and(|s| scope.contains(&s))
                })
            })
            .cloned()
            .collect())
    }

    fn has_delivery_key(&self, key: &str) -> StoreResult<bool> {
        Ok(self
            .hook_events
            .iter()
            .any(|e| e.delivery_key.as_deref() == Some(key)))
    }

    fn has_verified_start_hook(&self, session: SessionId) -> StoreResult<bool> {
        Ok(self.hook_events.iter().any(|e| {
            e.session_id == Some(session)
                && e.outcome == crate::model::HookOutcome::Ok
                && VERIFIED_START_HOOK_EVENTS.contains(&e.event.as_str())
        }))
    }

    fn hook_events(&self) -> StoreResult<Vec<HookEventRow>> {
        Ok(self.hook_events.clone())
    }

    fn related_hook_events(&self, session: SessionId) -> StoreResult<Vec<HookEventRow>> {
        let scope = self.related_sessions(session)?;
        Ok(self
            .hook_events
            .iter()
            .filter(|e| e.session_id.is_some_and(|s| scope.contains(&s)))
            .cloned()
            .collect())
    }

    fn hook_event_stats(&self, since: &str) -> StoreResult<Vec<HookEventStats>> {
        let mut out: Vec<HookEventStats> = Vec::new();
        for e in &self.hook_events {
            let recent = e.received_at.as_str() >= since;
            let error = recent && e.outcome == crate::model::HookOutcome::Error;
            match out.iter_mut().find(|s| s.harness == e.harness) {
                Some(s) => {
                    s.last = e.clone();
                    if e.plugin_version.is_some() {
                        s.plugin_version.clone_from(&e.plugin_version);
                    }
                    s.events += usize::from(recent);
                    s.errors += usize::from(error);
                }
                None => out.push(HookEventStats {
                    harness: e.harness.clone(),
                    last: e.clone(),
                    plugin_version: e.plugin_version.clone(),
                    events: usize::from(recent),
                    errors: usize::from(error),
                }),
            }
        }
        out.sort_by(|a, b| a.harness.as_str().cmp(b.harness.as_str()));
        Ok(out)
    }

    fn registration_stats(&self, since: &str) -> StoreResult<RegistrationStats> {
        let mut stats = RegistrationStats::default();
        for r in self
            .registrations
            .iter()
            .filter(|r| r.created_at.as_str() >= since)
        {
            match r.source {
                Source::Unattributed => stats.unattributed += 1,
                Source::Agent | Source::AgentRequested
                    if !super::origin_names_session_flag(&r.origin) =>
                {
                    let Some(h) = r
                        .session_id
                        .and_then(|id| self.sessions.iter().find(|s| s.id == id))
                        .map(|s| s.harness.clone())
                    else {
                        continue;
                    };
                    match stats.resolved.iter_mut().find(|(k, _)| *k == h) {
                        Some((_, n)) => *n += 1,
                        None => stats.resolved.push((h, 1)),
                    }
                }
                Source::Agent | Source::AgentRequested | Source::Hook | Source::Human => {}
            }
        }
        stats
            .resolved
            .sort_by(|(a, _), (b, _)| a.as_str().cmp(b.as_str()));
        Ok(stats)
    }

    fn claim(&self, object: ObjectId) -> StoreResult<Option<ClaimRow>> {
        Ok(self.claims.iter().find(|c| c.object_id == object).cloned())
    }

    fn claims(&self, leader: Option<ObjectId>) -> StoreResult<Vec<ClaimRow>> {
        Ok(self
            .claims
            .iter()
            .filter(|c| leader.is_none_or(|l| c.leader_id == l))
            .cloned()
            .collect())
    }

    fn quarantine_item(&self, id: QuarantineItemId) -> StoreResult<Option<QuarantineRow>> {
        Ok(self.quarantine.iter().find(|q| q.id == id).cloned())
    }

    fn live_quarantine_item(&self, object: ObjectId) -> StoreResult<Option<QuarantineRow>> {
        Ok(self
            .quarantine
            .iter()
            .find(|q| q.object_id == object && q.state.is_live())
            .cloned())
    }

    fn quarantine_items(&self, states: &[QuarantineState]) -> StoreResult<Vec<QuarantineRow>> {
        Ok(self
            .quarantine
            .iter()
            .filter(|q| states.is_empty() || states.contains(&q.state))
            .cloned()
            .collect())
    }

    fn has_override(&self, object: ObjectId) -> StoreResult<bool> {
        Ok(self
            .actions
            .iter()
            .any(|a| a.object_id == Some(object) && a.action == Action::Override))
    }

    fn backup_ref(&self, id: BackupRefId) -> StoreResult<Option<BackupRefRow>> {
        Ok(self.backup_refs.iter().find(|b| b.id == id).cloned())
    }

    fn backup_refs(&self, states: &[BackupRefState]) -> StoreResult<Vec<BackupRefRow>> {
        Ok(self
            .backup_refs
            .iter()
            .filter(|b| states.is_empty() || states.contains(&b.state))
            .cloned()
            .collect())
    }

    fn backup_refs_for_object(
        &self,
        object: ObjectId,
        states: &[BackupRefState],
    ) -> StoreResult<Vec<BackupRefRow>> {
        Ok(self
            .backup_refs
            .iter()
            .filter(|b| b.object_id == object && (states.is_empty() || states.contains(&b.state)))
            .cloned()
            .collect())
    }

    fn backup_refs_for_quarantine_item(
        &self,
        item: QuarantineItemId,
    ) -> StoreResult<Vec<BackupRefRow>> {
        Ok(self
            .backup_refs
            .iter()
            .filter(|b| b.quarantine_item_id == Some(item))
            .cloned()
            .collect())
    }

    fn quarantine_summary(
        &self,
        cutoff: &str,
        max_size_bytes: Option<u64>,
    ) -> StoreResult<QuarantineSummary> {
        let protected = |b: &BackupRefRow| {
            self.meta
                .get(&format!("preserve.hold.{}.{}", b.id, b.sha))
                .is_some_and(|v| !v.is_empty())
        };
        let mut summary = QuarantineSummary::default();
        let mut remaining: Vec<(&QuarantineRow, u64)> = Vec::new();
        let held_ids: std::collections::BTreeSet<QuarantineItemId> = self
            .quarantine
            .iter()
            .filter(|q| q.state == QuarantineState::Held)
            .map(|q| q.id)
            .collect();

        for q in self
            .quarantine
            .iter()
            .filter(|q| q.state == QuarantineState::Held)
        {
            if self.backup_refs.iter().any(|b| {
                b.quarantine_item_id == Some(q.id)
                    && b.state == BackupRefState::Held
                    && protected(b)
            }) {
                continue;
            }
            summary.held_items += 1;
            let sz = q
                .size_bytes
                .and_then(|v| u64::try_from(v).ok())
                .unwrap_or(0);
            summary.total_size_bytes = summary.total_size_bytes.saturating_add(sz);
            if let Some(m) = &q.moved_at
                && summary
                    .oldest_held_moved_at
                    .as_deref()
                    .is_none_or(|cur| m.as_str() < cur)
            {
                summary.oldest_held_moved_at = Some(m.clone());
            }
            let expired = q.moved_at.as_deref().is_some_and(|m| m < cutoff);
            if expired
                && let Some(m) = &q.moved_at
                && summary
                    .oldest_expired_moved_at
                    .as_deref()
                    .is_none_or(|cur| m.as_str() < cur)
            {
                summary.oldest_expired_moved_at = Some(m.clone());
            }
            if expired {
                summary.expired_items += 1;
            }
            if q.destroy_started_at.is_none() && !expired {
                summary.remaining_size_bytes = summary.remaining_size_bytes.saturating_add(sz);
                if sz > 0 {
                    remaining.push((q, sz));
                }
            }
        }

        if let Some(cap) = max_size_bytes
            && cap > 0
            && summary.remaining_size_bytes > cap
        {
            remaining.sort_by(|(a, _), (b, _)| a.moved_at.cmp(&b.moved_at).then(a.id.cmp(&b.id)));
            let mut cur = summary.remaining_size_bytes;
            for (_, sz) in remaining {
                if cur <= cap {
                    break;
                }
                summary.size_evict_items += 1;
                cur = cur.saturating_sub(sz);
            }
        }

        for b in self
            .backup_refs
            .iter()
            .filter(|b| b.state == BackupRefState::Held && !protected(b))
        {
            let linked_to_held = b
                .quarantine_item_id
                .is_some_and(|qid| held_ids.contains(&qid));
            if !linked_to_held && b.created_at.as_str() < cutoff {
                summary.expired_backup_refs += 1;
                if summary
                    .oldest_expired_backup_ref_at
                    .as_deref()
                    .is_none_or(|cur| b.created_at.as_str() < cur)
                {
                    summary.oldest_expired_backup_ref_at = Some(b.created_at.clone());
                }
            }
        }

        Ok(summary)
    }

    fn meta_get(&self, key: &str) -> StoreResult<Option<String>> {
        if key == "machine_id" {
            return Ok(Some(self.machine_id.clone()));
        }
        if let Some(table) = key.strip_prefix(crate::dbio::ID_FLOOR_PREFIX)
            && crate::dbio::ID_TABLES.contains(&table)
        {
            return Ok(self.floors.get(table).map(i64::to_string));
        }
        Ok(self.meta.get(key).cloned())
    }
}

impl StoreTx for State {
    fn insert_object(&mut self, o: &NewObject) -> StoreResult<ObjectId> {
        if o.status == Status::Ready {
            return Err(constraint(
                "CHECK constraint failed: status IN ('active','blocked','cleaning','quarantined','cleaned','gone','keep')",
            ));
        }
        o.planes.validate().map_err(constraint)?;
        if o.status.is_live_locator()
            && self
                .object_by_locator(&o.type_key, &o.locator_key)?
                .is_some()
        {
            return Err(constraint(
                "UNIQUE constraint failed: objects.type, objects.locator_key",
            ));
        }
        let id = ObjectId(next_id(
            self.objects
                .iter()
                .map(|o| o.id.0)
                .chain(self.floor("objects")),
        ));
        self.objects.push(ObjectRow {
            id,
            type_key: o.type_key.clone(),
            subtype: o.subtype.clone(),
            locator_key: o.locator_key.clone(),
            locator_json: o.locator_json.clone(),
            status: o.status,
            orphaned: false,
            needs_validation: o.needs_validation,
            status_checked_at: o.now.clone(),
            status_reason: o.status_reason.clone(),
            created_at: o.now.clone(),
            updated_at: o.now.clone(),
            commands: ObjectCommands::default(),
            close: CloseMetadata::NONE,
            revision: 0,
            lifetime: i64::from(o.status.ends_lifetime()),
            provenance: ObjectProvenance::NONE,
            planes: o.planes.clone(),
        });
        Ok(id)
    }

    fn set_status(&mut self, id: ObjectId, u: &StatusUpdate) -> StoreResult<()> {
        if u.status == Status::Ready {
            return Err(constraint(
                "CHECK constraint failed: status IN ('active','blocked','cleaning','quarantined','cleaned','gone','keep')",
            ));
        }
        u.planes.validate().map_err(constraint)?;
        let (type_key, locator_key, was_live) = {
            let o = self
                .objects
                .iter()
                .find(|o| o.id == id)
                .ok_or_else(|| constraint(format!("no object {id}")))?;
            (
                o.type_key.clone(),
                o.locator_key.clone(),
                o.is_live_locator(),
            )
        };
        if !was_live
            && u.status.is_live_locator()
            && self.objects.iter().any(|other| {
                other.id != id
                    && other.type_key == type_key
                    && other.locator_key == locator_key
                    && other.is_live_locator()
            })
        {
            return Err(constraint(
                "UNIQUE constraint failed: objects.type, objects.locator_key",
            ));
        }
        let o = self
            .objects
            .iter_mut()
            .find(|o| o.id == id)
            .ok_or_else(|| constraint(format!("no object {id}")))?;
        let next_revision = o
            .revision
            .checked_add(1)
            .ok_or_else(|| constraint("revision overflow"))?;
        let next_lifetime = if !o.status.ends_lifetime()
            && o.planes.ledger_state != LedgerState::Restoring
            && u.status.ends_lifetime()
        {
            o.lifetime
                .checked_add(1)
                .ok_or_else(|| constraint("lifetime overflow"))?
        } else {
            o.lifetime
        };
        o.status = u.status;
        o.status_reason.clone_from(&u.reason);
        o.needs_validation = u.needs_validation;
        if !u.needs_validation {
            o.provenance.validation_reason = None;
        }
        o.status_checked_at.clone_from(&u.checked_at);
        o.updated_at.clone_from(&u.now);
        o.revision = next_revision;
        o.lifetime = next_lifetime;
        o.planes = u.planes.clone();
        Ok(())
    }

    fn set_close_metadata(&mut self, id: ObjectId, close: &CloseMetadata) -> StoreResult<()> {
        let o = self
            .objects
            .iter_mut()
            .find(|o| o.id == id)
            .ok_or_else(|| constraint(format!("no object {id}")))?;
        let next_revision = o
            .revision
            .checked_add(1)
            .ok_or_else(|| constraint("revision overflow"))?;
        o.close = close.clone();
        o.revision = next_revision;
        Ok(())
    }

    fn set_provenance(&mut self, id: ObjectId, provenance: &ObjectProvenance) -> StoreResult<()> {
        let o = self
            .objects
            .iter_mut()
            .find(|o| o.id == id)
            .ok_or_else(|| constraint(format!("no object {id}")))?;
        let next_revision = o
            .revision
            .checked_add(1)
            .ok_or_else(|| constraint("revision overflow"))?;
        o.provenance = provenance.clone();
        o.revision = next_revision;
        Ok(())
    }

    fn meta_set(&mut self, key: &str, value: &str) -> StoreResult<()> {
        if key == "machine_id" {
            self.machine_id = value.to_owned();
            return Ok(());
        }
        if let Some(table) = key.strip_prefix(crate::dbio::ID_FLOOR_PREFIX)
            && crate::dbio::ID_TABLES.contains(&table)
        {
            let floor = value
                .parse::<i64>()
                .ok()
                .filter(|&v| v >= 0)
                .ok_or_else(|| constraint(format!("invalid id floor value '{value}' for {key}")))?;
            self.floors.insert(table.to_owned(), floor);
            return Ok(());
        }
        self.meta.insert(key.to_owned(), value.to_owned());
        Ok(())
    }

    fn insert_registration(
        &mut self,
        object: ObjectId,
        session: Option<SessionId>,
        source: Source,
        origin: &str,
        now: &str,
    ) -> StoreResult<RegistrationId> {
        let lifetime = self
            .objects
            .iter()
            .find(|o| o.id == object)
            .ok_or_else(|| constraint(FOREIGN_KEY))?
            .lifetime;
        self.require_session(session)?;
        let next_revision = self
            .objects
            .iter()
            .find(|o| o.id == object)
            .ok_or_else(|| constraint(FOREIGN_KEY))?
            .revision
            .checked_add(1)
            .ok_or_else(|| constraint("revision overflow"))?;
        let id = RegistrationId(next_id(
            self.registrations
                .iter()
                .map(|r| r.id.0)
                .chain(self.floor("registrations")),
        ));
        self.registrations.push(RegistrationRow {
            id,
            object_id: object,
            session_id: session,
            source,
            origin: origin.to_owned(),
            created_at: now.to_owned(),
            seen_count: 1,
            last_seen_at: None,
            lifetime,
        });
        if let Some(o) = self.objects.iter_mut().find(|o| o.id == object) {
            o.revision = next_revision;
        }
        Ok(id)
    }

    fn bump_registration(
        &mut self,
        object: ObjectId,
        id: RegistrationId,
        now: &str,
    ) -> StoreResult<()> {
        let next_seen = self
            .registrations
            .iter()
            .find(|r| r.id == id && r.object_id == object)
            .ok_or_else(|| constraint(format!("no registration {id} for {object}")))?
            .seen_count
            .checked_add(1)
            .ok_or_else(|| constraint("seen_count overflow"))?;
        let next_revision = self
            .objects
            .iter()
            .find(|o| o.id == object)
            .ok_or_else(|| constraint(format!("no object {object}")))?
            .revision
            .checked_add(1)
            .ok_or_else(|| constraint("revision overflow"))?;
        let reg = self
            .registrations
            .iter_mut()
            .find(|r| r.id == id && r.object_id == object)
            .ok_or_else(|| constraint(format!("no registration {id} for {object}")))?;
        reg.seen_count = next_seen;
        let floor = reg
            .last_seen_at
            .as_deref()
            .map_or(reg.created_at.as_str(), |cur| {
                cur.max(reg.created_at.as_str())
            });
        reg.last_seen_at = Some(now.max(floor).to_owned());
        let o = self
            .objects
            .iter_mut()
            .find(|o| o.id == object)
            .ok_or_else(|| constraint(format!("no object {object}")))?;
        o.revision = next_revision;
        Ok(())
    }

    fn insert_session(
        &mut self,
        harness: &HarnessSlug,
        harness_session_id: &str,
        start_source: StartSource,
        now: &str,
    ) -> StoreResult<SessionId> {
        if self
            .session_by_harness(harness, harness_session_id)?
            .is_some()
        {
            return Err(constraint(
                "UNIQUE constraint failed: sessions.harness, sessions.harness_session_id",
            ));
        }
        let id = SessionId(next_id(
            self.sessions
                .iter()
                .map(|s| s.id.0)
                .chain(self.floor("sessions")),
        ));
        self.sessions.push(SessionRow {
            id,
            harness: harness.clone(),
            harness_session_id: harness_session_id.to_owned(),
            instance_id: None,
            start_cwd: None,
            start_source: Some(start_source),
            transcript_path: None,
            liveness: Liveness::Active,
            started_at: now.to_owned(),
            ended_at: None,
            harness_pid: None,
            harness_pid_started: None,
            liveness_checked_at: None,
            end_reason: None,
            last_event_at: None,
            last_fyi_at: None,
        });
        Ok(id)
    }

    fn set_session_instance_id(
        &mut self,
        id: SessionId,
        instance_id: Option<&str>,
    ) -> StoreResult<()> {
        self.session_mut(id)?.instance_id = instance_id.map(str::to_owned);
        Ok(())
    }

    fn insert_note(&mut self, note: &NoteRow) -> StoreResult<()> {
        self.require_object(note.object_id)?;
        self.require_session(note.session_id)?;
        self.notes.push(note.clone());
        Ok(())
    }

    fn insert_object_link(&mut self, src: ObjectId, dst: ObjectId, now: &str) -> StoreResult<bool> {
        if src == dst {
            return Err(constraint("CHECK constraint failed: src <> dst"));
        }
        self.require_object(src)?;
        self.require_object(dst)?;
        if self
            .object_links
            .iter()
            .any(|l| l.src == src && l.dst == dst)
        {
            return Ok(false);
        }
        self.object_links.push(ObjectLinkRow {
            src,
            dst,
            created_at: now.to_owned(),
        });
        Ok(true)
    }

    fn insert_blocker(
        &mut self,
        object: ObjectId,
        b: &NewBlocker,
        session: Option<SessionId>,
        now: &str,
    ) -> StoreResult<BlockerId> {
        self.require_object(object)?;
        self.require_session(session)?;
        if b.kind == BlockerKind::Checked && (b.condition.is_none() || b.reference.is_none()) {
            return Err(constraint(
                "CHECK constraint failed: kind = 'agent' OR (condition IS NOT NULL AND reference IS NOT NULL)",
            ));
        }
        let id = BlockerId(next_id(
            self.blockers
                .iter()
                .map(|b| b.id.0)
                .chain(self.floor("blockers")),
        ));
        self.blockers.push(BlockerRow {
            id,
            object_id: object,
            kind: b.kind,
            condition: b.condition,
            reference: b.reference.clone(),
            text: b.text.clone(),
            state: BlockerState::Open,
            last_result: None,
            last_evaluated_at: None,
            created_by_session: session,
            resolved_by_session: None,
            resolved_note: None,
            created_at: now.to_owned(),
            resolved_at: None,
        });
        Ok(id)
    }

    fn resolve_blocker(
        &mut self,
        id: BlockerId,
        session: Option<SessionId>,
        note: Option<&str>,
        now: &str,
    ) -> StoreResult<()> {
        self.require_session(session)?;
        let b = self
            .blockers
            .iter_mut()
            .find(|b| b.id == id)
            .ok_or_else(|| constraint(format!("no blocker {id}")))?;
        b.state = BlockerState::Resolved;
        b.resolved_by_session = session;
        b.resolved_note = note.map(str::to_owned);
        b.resolved_at = Some(now.to_owned());
        Ok(())
    }

    fn record_evaluation(
        &mut self,
        id: BlockerId,
        result: &str,
        state: BlockerState,
        now: &str,
    ) -> StoreResult<()> {
        if !matches!(result, "true" | "false" | "unknown") {
            return Err(constraint(
                "CHECK constraint failed: last_result IN ('true','false','unknown')",
            ));
        }
        let b = self
            .blockers
            .iter_mut()
            .find(|b| b.id == id)
            .ok_or_else(|| constraint(format!("no blocker {id}")))?;
        b.state = state;
        b.last_result = Some(result.to_owned());
        b.last_evaluated_at = Some(now.to_owned());
        Ok(())
    }

    fn append_action(&mut self, action: &ActionRow) -> StoreResult<ActionId> {
        if let Some(o) = action.object_id {
            self.require_object(o)?;
        }
        self.require_session(action.session_id)?;
        let id = ActionId(next_id(
            self.actions
                .iter()
                .filter_map(|a| a.id.map(|i| i.0))
                .chain(self.floor("action_log")),
        ));
        let mut row = action.clone();
        row.id = Some(id);
        self.actions.push(row);
        Ok(id)
    }

    fn import_tables(&mut self, tables: &crate::dbio::Tables) -> StoreResult<()> {
        dump::import_tables(self, tables)
    }

    fn prune_objects(&mut self, ids: &[ObjectId]) -> StoreResult<()> {
        dump::prune_objects(self, ids)
    }

    fn insert_session_link(&mut self, link: &SessionLinkRow, now: &str) -> StoreResult<bool> {
        if !LINK_KINDS.contains(&link.kind.as_str()) {
            return Err(constraint("CHECK constraint failed: kind"));
        }
        if !LINK_SOURCES.contains(&link.link_source.as_str()) {
            return Err(constraint("CHECK constraint failed: link_source"));
        }
        if link.src == link.dst {
            return Err(constraint("CHECK constraint failed: src <> dst"));
        }
        self.require_session(Some(link.src))?;
        self.require_session(Some(link.dst))?;
        if self
            .session_links
            .iter()
            .any(|l| l.src == link.src && l.dst == link.dst && l.kind == link.kind)
        {
            return Ok(false);
        }
        self.session_links.push(link.clone());
        self.link_times
            .insert((link.src, link.dst, link.kind.clone()), now.to_owned());
        Ok(true)
    }

    fn set_session_liveness(
        &mut self,
        id: SessionId,
        liveness: Liveness,
        checked_at: &str,
    ) -> StoreResult<()> {
        let s = self.session_mut(id)?;
        s.liveness = liveness;
        s.liveness_checked_at = Some(checked_at.to_owned());
        Ok(())
    }

    fn set_session_process(&mut self, id: SessionId, process: &SessionProcess) -> StoreResult<()> {
        let s = self.session_mut(id)?;
        s.transcript_path.clone_from(&process.transcript_path);
        s.harness_pid = process.harness_pid;
        s.harness_pid_started
            .clone_from(&process.harness_pid_started);
        Ok(())
    }

    fn set_session_start(
        &mut self,
        id: SessionId,
        source: StartSource,
        cwd: Option<&str>,
    ) -> StoreResult<()> {
        let s = self.session_mut(id)?;
        s.start_source = Some(source);
        s.start_cwd = cwd.map(str::to_owned);
        Ok(())
    }

    fn set_session_end(&mut self, id: SessionId, end: Option<&SessionEnd>) -> StoreResult<()> {
        let s = self.session_mut(id)?;
        s.liveness = if end.is_some() {
            Liveness::Ended
        } else {
            Liveness::Active
        };
        s.end_reason = end.map(|e| e.reason.clone());
        s.ended_at = end.map(|e| e.at.clone());
        Ok(())
    }

    fn set_last_event(&mut self, id: SessionId, at: &str) -> StoreResult<()> {
        self.session_mut(id)?.last_event_at = Some(at.to_owned());
        Ok(())
    }

    fn set_last_fyi(&mut self, id: SessionId, at: &str) -> StoreResult<()> {
        self.session_mut(id)?.last_fyi_at = Some(at.to_owned());
        Ok(())
    }

    fn set_commands(
        &mut self,
        id: ObjectId,
        commands: &ObjectCommands,
        now: &str,
    ) -> StoreResult<()> {
        let o = self
            .objects
            .iter_mut()
            .find(|o| o.id == id)
            .ok_or_else(|| constraint(format!("no object {id}")))?;
        let next_revision = o
            .revision
            .checked_add(1)
            .ok_or_else(|| constraint("revision overflow"))?;
        o.commands = commands.clone();
        o.updated_at = now.to_owned();
        o.revision = next_revision;
        Ok(())
    }

    fn set_orphaned(&mut self, id: ObjectId, orphaned: bool, now: &str) -> StoreResult<()> {
        let o = self
            .objects
            .iter_mut()
            .find(|o| o.id == id)
            .ok_or_else(|| constraint(format!("no object {id}")))?;
        let next_revision = o
            .revision
            .checked_add(1)
            .ok_or_else(|| constraint("revision overflow"))?;
        o.orphaned = orphaned;
        o.updated_at = now.to_owned();
        o.revision = next_revision;
        Ok(())
    }

    fn insert_hook_event(&mut self, event: &HookEventRow) -> StoreResult<i64> {
        self.require_session(event.session_id)?;
        if let Some(ref key) = event.delivery_key
            && self
                .hook_events
                .iter()
                .any(|e| e.delivery_key.as_deref() == Some(key.as_str()))
        {
            return Err(constraint(
                "UNIQUE constraint failed: hook_events.delivery_key",
            ));
        }
        let id = next_id(self.hook_events.iter().filter_map(|e| e.id));
        let mut row = event.clone();
        row.id = Some(id);
        self.hook_events.push(row);
        Ok(id)
    }

    fn insert_claim(&mut self, c: &ClaimRow) -> StoreResult<()> {
        if !CLAIM_PRIOR_STATUSES.contains(&c.prior_status) {
            return Err(constraint(
                "CHECK constraint failed: prior_status IN ('active','ready','gone')",
            ));
        }
        if c.mode == Some(crate::config::DeleteMode::Print) {
            return Err(constraint(
                "CHECK constraint failed: print mode never creates a clean_claims row",
            ));
        }
        self.require_object(c.object_id)?;
        self.require_object(c.leader_id)?;
        self.require_session(c.session_id)?;
        if self.claims.iter().any(|x| x.object_id == c.object_id) {
            return Err(super::claim_taken(c.object_id));
        }
        self.claims.push(c.clone());
        self.claims.sort_by_key(|x| x.object_id);
        Ok(())
    }

    fn delete_claims(&mut self, leader: ObjectId) -> StoreResult<usize> {
        let before = self.claims.len();
        self.claims.retain(|c| c.leader_id != leader);
        Ok(before - self.claims.len())
    }

    fn set_effect_started(&mut self, object: ObjectId, at: &str) -> StoreResult<()> {
        let c = self
            .claims
            .iter_mut()
            .find(|c| c.object_id == object)
            .ok_or_else(|| constraint(format!("no claim row for {object}")))?;
        c.effect_started_at = Some(at.to_owned());
        Ok(())
    }

    fn insert_quarantine_item(&mut self, q: &NewQuarantineItem) -> StoreResult<QuarantineItemId> {
        self.require_object(q.object_id)?;
        if self.live_quarantine_item(q.object_id)?.is_some() {
            return Err(super::live_row_taken(q.object_id));
        }
        let id = QuarantineItemId(next_id(self.quarantine.iter().map(|x| x.id.0)));
        self.quarantine.push(QuarantineRow {
            id,
            object_id: q.object_id,
            original_path: q.original_path.clone(),
            quarantine_path: q.quarantine_path.clone(),
            state: QuarantineState::Pending,
            created_at: q.now.clone(),
            moved_at: None,
            closed_at: None,
            attempt_token: Some(q.attempt_token.clone()),
            area_id: None,
            capture_started_at: None,
            verified_at: None,
            destroy_started_at: None,
            restore_started_at: None,
            size_bytes: None,
        });
        Ok(id)
    }

    fn set_quarantine_place(
        &mut self,
        id: QuarantineItemId,
        area_id: &str,
        quarantine_path: &str,
    ) -> StoreResult<()> {
        let q = self.quarantine_mut(id)?;
        q.area_id = Some(area_id.to_owned());
        quarantine_path.clone_into(&mut q.quarantine_path);
        Ok(())
    }

    fn set_quarantine_size(&mut self, id: QuarantineItemId, size_bytes: i64) -> StoreResult<()> {
        self.quarantine_mut(id)?.size_bytes = Some(size_bytes);
        Ok(())
    }

    fn set_quarantine_marker(
        &mut self,
        id: QuarantineItemId,
        marker: QuarantineMarker,
        at: Option<&str>,
    ) -> StoreResult<()> {
        let q = self.quarantine_mut(id)?;
        let slot = match marker {
            QuarantineMarker::CaptureStarted => &mut q.capture_started_at,
            QuarantineMarker::Verified => &mut q.verified_at,
            QuarantineMarker::DestroyStarted => &mut q.destroy_started_at,
            QuarantineMarker::RestoreStarted => &mut q.restore_started_at,
        };
        *slot = at.map(str::to_owned);
        Ok(())
    }

    fn set_quarantine_state(
        &mut self,
        id: QuarantineItemId,
        state: QuarantineState,
        at: &str,
    ) -> StoreResult<()> {
        let object = self.quarantine_mut(id)?.object_id;
        if state.is_live()
            && self
                .quarantine
                .iter()
                .any(|x| x.id != id && x.object_id == object && x.state.is_live())
        {
            return Err(super::live_row_taken(object));
        }
        let q = self.quarantine_mut(id)?;
        if state == QuarantineState::Held && q.verified_at.is_none() {
            return Err(super::unverified_hold(id));
        }
        q.state = state;
        match state {
            QuarantineState::Held => q.moved_at = Some(at.to_owned()),
            QuarantineState::Abandoned | QuarantineState::Restored | QuarantineState::Purged => {
                q.closed_at = Some(at.to_owned());
            }
            QuarantineState::Pending => {}
        }
        Ok(())
    }

    fn insert_backup_ref(&mut self, item: &NewBackupRef) -> StoreResult<BackupRefId> {
        self.require_object(item.object_id)?;
        self.require_quarantine_item(item.quarantine_item_id)?;
        let id = BackupRefId(next_id(
            self.backup_refs
                .iter()
                .map(|b| b.id.0)
                .chain(self.floor("backup_refs")),
        ));
        self.backup_refs.push(BackupRefRow {
            id,
            object_id: item.object_id,
            quarantine_item_id: item.quarantine_item_id,
            repo_common_dir: item.repo_common_dir.clone(),
            ref_name: item.ref_name.clone(),
            sha: item.sha.clone(),
            created_at: item.now.clone(),
            state: BackupRefState::Held,
            closed_at: None,
            restore_started_at: None,
        });
        Ok(id)
    }

    fn set_backup_ref_state(
        &mut self,
        id: BackupRefId,
        state: BackupRefState,
        at: &str,
    ) -> StoreResult<()> {
        let b = self.backup_ref_mut(id)?;
        b.state = state;
        match state {
            BackupRefState::Held => b.closed_at = None,
            BackupRefState::Restored | BackupRefState::Purged => b.closed_at = Some(at.to_owned()),
        }
        Ok(())
    }

    fn set_backup_ref_restore_started(
        &mut self,
        id: BackupRefId,
        at: Option<&str>,
    ) -> StoreResult<()> {
        self.backup_ref_mut(id)?.restore_started_at = at.map(str::to_owned);
        Ok(())
    }

    fn increment_lifetime(&mut self, id: ObjectId) -> StoreResult<()> {
        let o = self
            .objects
            .iter_mut()
            .find(|o| o.id == id)
            .ok_or_else(|| constraint(format!("no object {id}")))?;
        let next_lifetime = o
            .lifetime
            .checked_add(1)
            .ok_or_else(|| constraint("lifetime overflow"))?;
        let next_revision = o
            .revision
            .checked_add(1)
            .ok_or_else(|| constraint("revision overflow"))?;
        o.lifetime = next_lifetime;
        o.revision = next_revision;
        Ok(())
    }

    fn detach_backup_ref(&mut self, id: BackupRefId, new_object: ObjectId) -> StoreResult<()> {
        self.require_object(new_object)?;
        let b = self.backup_ref_mut(id)?;
        b.object_id = new_object;
        b.quarantine_item_id = None;
        b.restore_started_at = None;
        Ok(())
    }

    fn reassign_post_hold_rows(&mut self, spec: &PostHoldSplit) -> StoreResult<()> {
        self.require_object(spec.old_object)?;
        self.require_object(spec.new_object)?;
        if let Some(obj) = self.objects.iter_mut().find(|o| o.id == spec.new_object) {
            obj.lifetime = spec.new_lifetime;
        }
        for reg in &mut self.registrations {
            if reg.object_id == spec.old_object && spec.registrations.contains(&reg.id) {
                reg.object_id = spec.new_object;
                reg.lifetime = spec.new_lifetime;
            }
        }
        let note_set: BTreeSet<usize> = spec.note_indices.iter().copied().collect();
        let mut old_idx = 0usize;
        for note in &mut self.notes {
            if note.object_id == spec.old_object {
                if note_set.contains(&old_idx) {
                    note.object_id = spec.new_object;
                }
                old_idx += 1;
            }
        }
        let new_ref = spec.new_object.to_string();
        for b in &mut self.blockers {
            if b.object_id == spec.old_object && spec.blockers.contains(&b.id) {
                b.object_id = spec.new_object;
            }
            if spec.inbound_blockers.contains(&b.id) {
                b.reference = Some(new_ref.clone());
            }
        }
        let existing_new_links: BTreeSet<ObjectId> = self
            .object_links
            .iter()
            .filter(|l| l.dst == spec.new_object)
            .map(|l| l.src)
            .collect();
        let mut to_remove_indices = Vec::new();
        for (idx, l) in self.object_links.iter_mut().enumerate() {
            if l.dst == spec.old_object
                && l.src != spec.new_object
                && spec.inbound_link_srcs.contains(&l.src)
            {
                if existing_new_links.contains(&l.src) {
                    to_remove_indices.push(idx);
                } else {
                    l.dst = spec.new_object;
                }
            }
        }
        for idx in to_remove_indices.into_iter().rev() {
            self.object_links.remove(idx);
        }
        Ok(())
    }
}

/// An in-memory [`Store`].
#[derive(Debug)]
pub struct InMemoryStore {
    state: Mutex<State>,
}

impl InMemoryStore {
    /// The machine ID every `InMemoryStore` reports unless told otherwise.
    pub const MACHINE_ID: &'static str = "00000000-0000-4000-8000-000000000000";

    /// An empty store with [`Self::MACHINE_ID`].
    #[must_use]
    pub fn new() -> Self {
        Self::with_machine_id(Self::MACHINE_ID)
    }

    /// An empty store with the given machine ID.
    #[must_use]
    pub fn with_machine_id(machine_id: &str) -> Self {
        Self {
            state: Mutex::new(State {
                machine_id: machine_id.to_owned(),
                ..State::default()
            }),
        }
    }
}

impl InMemoryStore {
    /// How many times the whole action log has been read
    /// (`actions(None)`), for tests that a call uses a targeted query.
    #[must_use]
    pub fn whole_action_log_reads(&self) -> usize {
        self.state
            .lock()
            .expect("in-memory store lock")
            .whole_log_reads
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many times the whole `objects` table has been scanned
    /// (`objects(None)`), for tests proving hot hook paths use indexed queries.
    #[must_use]
    pub fn whole_object_reads(&self) -> usize {
        self.state
            .lock()
            .expect("in-memory store lock")
            .whole_object_reads
            .load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Default for InMemoryStore {
    fn default() -> Self {
        Self::new()
    }
}

impl Store for InMemoryStore {
    fn read(&self, f: &mut dyn FnMut(&dyn StoreRead) -> StoreResult<()>) -> StoreResult<()> {
        let state = self.state.lock().expect("in-memory store lock");
        f(&*state)
    }

    fn write(&self, f: &mut dyn FnMut(&mut dyn StoreTx) -> StoreResult<()>) -> StoreResult<()> {
        let mut state = self.state.lock().expect("in-memory store lock");
        let mut draft = state.clone();
        f(&mut draft)?;
        *state = draft;
        Ok(())
    }
}
