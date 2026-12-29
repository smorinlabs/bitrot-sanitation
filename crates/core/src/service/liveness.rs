//! Session liveness, orphans, adoption, and manual links (design §10.4;
//! FR-HOOK-2, FR-SES-3, 4, 7, FR-OBJ-4d).
//!
//! [`Services::liveness_check`] computes and writes nothing (for `doctor`);
//! [`Services::liveness_apply`] computes the same report and writes it.
//! A session is presumed dead only when every check positively says so; a
//! check that cannot run keeps it alive.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;
use serde_json::json;

use super::{Services, SessionLinkView, not_found, require_object, summary, usage};
use crate::context::{Caller, SessionRef};
use crate::error::{BrotError, ErrorCode};
use crate::model::{Action, Liveness, ObjectId, SessionId, SessionLinkRow, SessionRow, Source};
use crate::ports::LivenessPort;
use crate::service::ObjectSummary;
use crate::store::{self, StoreRead, StoreTx};

/// `liveness.stale-after` default (design §10.4, §13).
pub const DEFAULT_STALE_AFTER: jiff::SignedDuration = jiff::SignedDuration::from_hours(6);

/// Live evidence used when another session may have crashed. The caller
/// supplies the same checks as status. No maintenance or writes are run.
#[derive(Clone, Copy)]
pub struct RecoveryProbe<'a> {
    /// Process, transcript and native session checks.
    pub port: &'a dyn LivenessPort,
    /// Transcript age configured by the user.
    pub stale_after: jiff::SignedDuration,
}

/// Keep the exact row behind every positive or negative liveness decision.
/// A session whose hook changed that row must be treated as active until
/// checked again. Explicit end events remain authoritative.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct SessionChecks(BTreeMap<SessionId, (SessionRow, Liveness)>);

impl SessionChecks {
    pub(super) fn state(&self, session: &SessionRow) -> Liveness {
        match self.0.get(&session.id) {
            Some((row, state)) if session == row => *state,
            Some(_) if session.liveness != Liveness::Ended => Liveness::Active,
            _ => session.liveness,
        }
    }

    /// A live owner can keep working while a delegate finishes cleanup.
    /// Compare identity and verdict here. The writer still uses `state`
    /// to discard stale evidence when a probed row has changed.
    pub(super) fn same_decisions(&self, other: &Self) -> bool {
        self.0.len() == other.0.len()
            && self
                .0
                .iter()
                .all(|(id, (_, state))| other.0.get(id).is_some_and(|(_, next)| state == next))
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// One checked session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionLiveness {
    /// The session.
    pub session: SessionId,
    /// Liveness as stored before the check.
    pub stored: Liveness,
    /// Liveness the checks give.
    pub computed: Liveness,
    /// Why, in words.
    pub reason: String,
}

/// What a liveness pass found (and, from `apply`, wrote).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LivenessReport {
    /// Every `active` session, checked.
    pub sessions: Vec<SessionLiveness>,
    /// Objects newly flagged `orphaned`.
    pub orphaned: Vec<ObjectId>,
}

/// `session adopt` result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Adopted {
    /// The session whose objects were adopted.
    pub from: SessionId,
    /// The adopted objects, after the write.
    pub objects: Vec<ObjectSummary>,
}

/// The `session link` kinds (FR-SES-3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    /// `src` continues `dst`.
    Continues,
    /// `src` was forked from `dst`.
    ForkedFrom,
    /// `src` spawned `dst`.
    Spawned,
}

impl LinkKind {
    const fn as_str(self) -> &'static str {
        match self {
            LinkKind::Continues => "continues",
            LinkKind::ForkedFrom => "forked_from",
            LinkKind::Spawned => "spawned",
        }
    }
}

/// The `rule` recorded on a `session link` row.
const HUMAN_LINK_RULE: &str = "brot session link";

/// Per-pass memoizing wrapper over [`LivenessPort`] so multiple active sessions
/// sharing the same harness PID (for example subagents or resumed tabs) invoke
/// `ps` at most once per distinct PID during a single `judge_all` pass.
struct CachedLiveness<'a> {
    inner: &'a dyn LivenessPort,
    pids: std::sync::Mutex<BTreeMap<i64, Result<Option<String>, String>>>,
}

impl<'a> CachedLiveness<'a> {
    fn new(inner: &'a dyn LivenessPort) -> Self {
        Self {
            inner,
            pids: std::sync::Mutex::new(BTreeMap::new()),
        }
    }
}

impl LivenessPort for CachedLiveness<'_> {
    fn process_started(&self, pid: i64) -> std::io::Result<Option<String>> {
        if let Some(res) = self
            .pids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&pid)
            .cloned()
        {
            return res.map_err(std::io::Error::other);
        }
        let res = self.inner.process_started(pid);
        let stored = match &res {
            Ok(v) => Ok(v.clone()),
            Err(e) => Err(e.to_string()),
        };
        self.pids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(pid, stored);
        res
    }

    fn modified(&self, path: &Path) -> std::io::Result<Option<jiff::Timestamp>> {
        self.inner.modified(path)
    }

    fn natively_listed(
        &self,
        harness: crate::model::Harness,
        harness_session_id: &str,
    ) -> std::io::Result<Option<bool>> {
        self.inner.natively_listed(harness, harness_session_id)
    }
}

/// Positive evidence that the original process has exited. A missing
/// start identity can never prove reuse. No exit status can be inferred.
pub(super) fn process_exit(
    port: &dyn LivenessPort,
    pid: i64,
    recorded: Option<&str>,
) -> std::io::Result<Option<String>> {
    Ok(match port.process_started(pid)? {
        None => Some(format!("PID {pid} gone")),
        Some(started) if recorded.is_some_and(|r| r != started) => {
            Some(format!("PID {pid} reused (start time differs)"))
        }
        Some(_) => None,
    })
}

/// Judge one session (design §10.4). Dead needs all of: the PID
/// gone or reused (or never recorded), a transcript confirmed older
/// than `stale_after`, and no native list naming the session. A prior
/// recorded verdict can survive transcript retention, never a fresh
/// transcript, a live process, a positive listing, or an I/O error.
fn judge(
    port: &dyn LivenessPort,
    s: &SessionRow,
    now: jiff::Timestamp,
    stale_after: jiff::SignedDuration,
) -> (Liveness, String) {
    let alive = |why: String| (Liveness::Active, why);
    let pid = match (s.harness_pid, &s.harness_pid_started) {
        (None, _) => "no harness PID recorded".to_owned(),
        (Some(pid), recorded) => match process_exit(port, pid, recorded.as_deref()) {
            Ok(Some(reason)) => reason,
            Ok(None) if recorded.is_none() => {
                return alive(format!("PID {pid} running; start time not recorded"));
            }
            Ok(None) => return alive(format!("PID {pid} running")),
            Err(e) => return alive(format!("cannot check PID {pid}: {e}")),
        },
    };
    let Some(path) = &s.transcript_path else {
        return alive(format!("{pid}; no transcript recorded"));
    };
    let transcript = match port.modified(Path::new(path)) {
        Err(e) => return alive(format!("{pid}; cannot read transcript: {e}")),
        // Retention may have removed the transcript after a previous
        // positive check. Its absence cannot create a new dead verdict.
        Ok(None) if s.liveness == Liveness::PresumedDead && s.liveness_checked_at.is_some() => {
            "previously confirmed stale, transcript no longer present".to_owned()
        }
        Ok(None) => return alive(format!("{pid}; transcript missing")),
        Ok(Some(t)) => {
            let age = now.duration_since(t);
            if age <= stale_after {
                return alive(format!("{pid}; transcript written {}s ago", age.as_secs()));
            }
            format!("transcript stale for {}s", age.as_secs())
        }
    };
    if let Some(known) = s.harness.known_harness() {
        match port.natively_listed(known, &s.harness_session_id) {
            Err(e) => {
                return alive(format!(
                    "{pid}; cannot read the {} session list: {e}",
                    s.harness
                ));
            }
            Ok(Some(true)) => return alive(format!("{pid}; listed by {}", s.harness)),
            Ok(Some(false) | None) => {}
        }
    }
    (Liveness::PresumedDead, format!("{pid}; {transcript}"))
}

/// Objects to flag when `dead` sessions die: owned by a dead session,
/// outstanding, not yet flagged, and in no surviving `active` session's
/// ownership.
fn orphans(r: &dyn StoreRead, dead: &BTreeSet<SessionId>) -> Result<Vec<ObjectId>, BrotError> {
    if dead.is_empty() {
        return Ok(Vec::new());
    }
    let mut owned = BTreeSet::new();
    for s in r.sessions()? {
        if s.liveness == Liveness::Active && !dead.contains(&s.id) {
            owned.extend(
                super::scope::continued_objects(r, s.id)?
                    .into_iter()
                    .map(|o| o.id),
            );
        }
    }
    let mut out = BTreeSet::new();
    for d in dead {
        for o in super::scope::continued_objects(r, *d)? {
            if o.status.is_outstanding() && !o.orphaned && !owned.contains(&o.id) {
                out.insert(o.id);
            }
        }
    }
    Ok(out.into_iter().collect())
}

/// Write judged sessions inside the caller's write: each still-`active`
/// session's liveness and check time, and `orphaned` on the objects the
/// newly dead ones leave without a live owner. A session that ended or was
/// judged meanwhile is left as is.
pub(super) fn apply_judged(
    tx: &mut dyn StoreTx,
    sessions: &[SessionLiveness],
    now: &str,
) -> Result<LivenessReport, BrotError> {
    let mut written = Vec::new();
    let mut dead = BTreeSet::new();
    for s in sessions {
        if tx.session(s.session)?.map(|r| r.liveness) != Some(Liveness::Active) {
            continue;
        }
        tx.set_session_liveness(s.session, s.computed, now)?;
        if s.computed == Liveness::PresumedDead {
            dead.insert(s.session);
        }
        written.push(s.clone());
    }
    let orphaned = orphans(tx, &dead)?;
    for o in &orphaned {
        tx.set_orphaned(*o, true, now)?;
    }
    Ok(LivenessReport {
        sessions: written,
        orphaned,
    })
}

/// A `presumed-dead` session that acts again is alive: set it `active` and
/// clear `orphaned` on its own objects, which now have an active
/// session. Runs inside the acting write (`Services::actor`).
pub(super) fn revive(tx: &mut dyn StoreTx, session: SessionId, now: &str) -> Result<(), BrotError> {
    if tx.session(session)?.map(|s| s.liveness) != Some(Liveness::PresumedDead) {
        return Ok(());
    }
    tx.set_session_liveness(session, Liveness::Active, now)?;
    for o in super::scope::continued_objects(tx, session)? {
        if o.orphaned {
            tx.set_orphaned(o.id, false, now)?;
        }
    }
    Ok(())
}

fn resolve_session(r: &dyn StoreRead, s: &SessionRef) -> Result<SessionRow, BrotError> {
    match s {
        SessionRef::Id(id) => r.session(*id)?,
        SessionRef::Harness(h, hid) => r.session_by_harness(h, hid)?,
    }
    .ok_or_else(|| not_found("such session"))
}

fn need_session(caller: &Caller) -> Result<(), BrotError> {
    if caller.session.is_some() {
        return Ok(());
    }
    Err(
        usage("adopting needs a calling session: a live session takes the objects on")
            .with_hint("set --session or BROT_SESSION"),
    )
}

impl Services<'_> {
    pub(super) fn probe_sessions(
        &self,
        caller: &Caller,
        probe: Option<RecoveryProbe<'_>>,
        subjects: impl Fn(&dyn StoreRead) -> Result<BTreeSet<SessionId>, BrotError>,
    ) -> Result<SessionChecks, BrotError> {
        let Some(probe) = probe else {
            return Ok(SessionChecks::default());
        };
        let rows = store::read(self.store, |r| {
            let mut ids = subjects(r)?;
            if let Some(me) = super::scope::caller_session(r, caller)? {
                ids.remove(&me);
            }
            let mut rows = Vec::new();
            for id in ids {
                if let Some(row) = r.session(id)?
                    && row.liveness != Liveness::Ended
                {
                    rows.push(row);
                }
            }
            Ok(rows)
        })?;
        if rows.is_empty() {
            return Ok(SessionChecks::default());
        }
        let port = CachedLiveness::new(probe.port);
        let now = self.clock.now();
        Ok(SessionChecks(
            rows.into_iter()
                .map(|s| {
                    let live = judge(&port, &s, now, probe.stale_after).0;
                    (s.id, (s, live))
                })
                .collect(),
        ))
    }

    /// Only collect fresh evidence needed for the selected objects.
    /// The writer must compare the exact probed rows before using it.
    pub(super) fn probe_owners(
        &self,
        caller: &Caller,
        probe: Option<RecoveryProbe<'_>>,
        ids: &[ObjectId],
    ) -> Result<SessionChecks, BrotError> {
        if caller.source == Source::Human {
            return Ok(SessionChecks::default());
        }
        self.probe_sessions(caller, probe, |r| {
            super::scope::recovery_subjects(r, ids.iter().copied())
        })
    }

    pub(super) fn judge_all(
        &self,
        port: &dyn LivenessPort,
        stale_after: jiff::SignedDuration,
    ) -> Result<Vec<SessionLiveness>, BrotError> {
        let now = self.clock.now();
        let sessions = store::read(self.store, |r| r.sessions())?;
        let cached = CachedLiveness::new(port);
        Ok(sessions
            .iter()
            .filter(|s| s.liveness == Liveness::Active)
            .map(|s| {
                let (computed, reason) = judge(&cached, s, now, stale_after);
                SessionLiveness {
                    session: s.id,
                    stored: s.liveness,
                    computed,
                    reason,
                }
            })
            .collect())
    }

    /// Check every `active` session and report which would become
    /// `presumed-dead` and which objects would become `orphaned`. Writes
    /// nothing (`doctor` report-only, FR-STAT-9).
    ///
    /// # Errors
    /// Storage failure. Port failures keep the session alive instead.
    pub fn liveness_check(
        &self,
        port: &dyn LivenessPort,
        stale_after: jiff::SignedDuration,
    ) -> Result<LivenessReport, BrotError> {
        let sessions = self.judge_all(port, stale_after)?;
        let dead = sessions
            .iter()
            .filter(|s| s.computed == Liveness::PresumedDead)
            .map(|s| s.session)
            .collect();
        let orphaned = store::read(self.store, |r| orphans(r, &dead))?;
        Ok(LivenessReport { sessions, orphaned })
    }

    /// [`Self::liveness_check`], then write it in one transaction: each
    /// checked session's liveness and check time, and the `orphaned` flag.
    /// Only the `active` to `presumed-dead` transition flags objects, so
    /// an adopted object stays adopted on later passes. No action is
    /// logged: an action would bring the objects into the caller's scope.
    ///
    /// # Errors
    /// Storage failure.
    pub fn liveness_apply(
        &self,
        port: &dyn LivenessPort,
        stale_after: jiff::SignedDuration,
    ) -> Result<LivenessReport, BrotError> {
        let sessions = self.judge_all(port, stale_after)?;
        let now = self.now();
        store::write(self.store, |tx| apply_judged(tx, &sessions, &now))
    }

    fn adopt_one(
        &self,
        tx: &mut dyn StoreTx,
        actor: &super::Actor,
        id: ObjectId,
        from: Option<SessionId>,
        observed: &SessionChecks,
        now: &str,
    ) -> Result<ObjectSummary, BrotError> {
        let row = require_object(tx, id)?;
        super::refuse_cleaning(row.status, "adopt", id)?;
        super::scope::require_controller(tx, actor, id, super::scope::Control::Adopt(observed))?;
        let was = row.orphaned;
        self.log(
            tx,
            actor,
            Action::Adopt,
            Some(id),
            &json!({"was_orphaned": was, "from": from}),
            now,
        )?;
        tx.set_orphaned(id, false, now)?;
        summary(tx, &require_object(tx, id)?)
    }

    /// `object adopt` (FR-SES-7): the calling session takes the object on.
    /// Appends an `adopt` action, which puts the object in the caller's
    /// scope, and clears `orphaned`.
    ///
    /// # Errors
    /// `BROT201` with no calling session; `BROT301`; storage failure.
    pub fn object_adopt(&self, caller: &Caller, id: ObjectId) -> Result<ObjectSummary, BrotError> {
        self.object_adopt_checked(caller, id, None)
    }

    /// Like [`Self::object_adopt`], checking for a missed end hook first.
    ///
    /// # Errors
    /// As for [`Self::object_adopt`]. Ambiguous liveness preserves ownership.
    pub fn object_adopt_checked(
        &self,
        caller: &Caller,
        id: ObjectId,
        probe: Option<RecoveryProbe<'_>>,
    ) -> Result<ObjectSummary, BrotError> {
        need_session(caller)?;
        let observed = self.probe_sessions(caller, probe, |r| {
            super::scope::verified_successors(r, super::scope::object_owners(r, id)?)
        })?;
        let now = self.now();
        store::write(self.store, |tx| {
            require_object(tx, id)?;
            let actor = self.actor(tx, caller, &now)?;
            self.adopt_one(tx, &actor, id, None, &observed, &now)
        })
    }

    /// `session adopt` (FR-SES-7): adopt every object directly owned by `from`, one `adopt` action each.
    ///
    /// # Errors
    /// `BROT201` with no calling session or when adopting from itself;
    /// `BROT301`; storage failure.
    pub fn session_adopt(&self, caller: &Caller, from: &SessionRef) -> Result<Adopted, BrotError> {
        self.session_adopt_checked(caller, from, None)
    }

    /// As [`Self::session_adopt`], with a live check of the original owner.
    ///
    /// # Errors
    /// As for [`Self::session_adopt`]. No partial adoption on a refusal.
    pub fn session_adopt_checked(
        &self,
        caller: &Caller,
        from: &SessionRef,
        probe: Option<RecoveryProbe<'_>>,
    ) -> Result<Adopted, BrotError> {
        need_session(caller)?;
        let observed = self.probe_sessions(caller, probe, |r| {
            let from = resolve_session(r, from)?.id;
            let mut owners = BTreeSet::new();
            for row in super::scope::directly_owned(r, from)? {
                owners.extend(super::scope::object_owners(r, row.id)?);
            }
            super::scope::verified_successors(r, owners)
        })?;
        let now = self.now();
        store::write(self.store, |tx| {
            let from = resolve_session(tx, from)?.id;
            let actor = self.actor(tx, caller, &now)?;
            if actor.session_id() == Some(from) {
                return Err(usage(format!("{from} cannot adopt its own objects")));
            }
            let ids: Vec<ObjectId> = super::scope::directly_owned(tx, from)?
                .iter()
                .map(|o| o.id)
                .collect();
            let objects = ids
                .into_iter()
                .map(|id| self.adopt_one(tx, &actor, id, Some(from), &observed, &now))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Adopted { from, objects })
        })
    }

    /// `session link` (FR-SES-3): a human at a terminal records a link,
    /// `link_source=human`. Idempotent on (src, dst, kind).
    ///
    /// # Errors
    /// `BROT402` unless the caller is `human` (which needs a TTY, §10.2);
    /// `BROT201` for a self-link; `BROT301`; storage failure.
    pub fn session_link(
        &self,
        caller: &Caller,
        src: &SessionRef,
        kind: LinkKind,
        dst: &SessionRef,
    ) -> Result<SessionLinkView, BrotError> {
        if caller.source != Source::Human {
            return Err(BrotError::new(
                ErrorCode::TrustRefused,
                format!(
                    "{} {} caller cannot link sessions; only a human at a terminal can",
                    caller.source.article(),
                    caller.source
                ),
            )
            .with_hint("run it from a terminal with no session set"));
        }
        let now = self.now();
        store::write(self.store, |tx| {
            let (s, d) = (resolve_session(tx, src)?.id, resolve_session(tx, dst)?.id);
            if s == d {
                return Err(usage("a session cannot be linked to itself"));
            }
            let row = SessionLinkRow {
                src: s,
                dst: d,
                kind: kind.as_str().to_owned(),
                link_source: "human".to_owned(),
                rule: HUMAN_LINK_RULE.to_owned(),
            };
            let added = tx.insert_session_link(&row, &now)?;
            let actor = self.actor(tx, caller, &now)?;
            self.log(
                tx,
                &actor,
                Action::Link,
                None,
                &json!({"src": s, "dst": d, "kind": row.kind, "added": added}),
                &now,
            )?;
            Ok(SessionLinkView {
                src: s,
                dst: d,
                kind: row.kind,
                link_source: row.link_source,
                rule: row.rule,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{FakeFs, FakeGit, FakeLiveness, FixedClock};
    use crate::model::{Harness, SessionProcess};
    use crate::ports::Ports;
    use crate::service::{HostFacts, RegisterRequest};
    use crate::store::InMemoryStore;
    use crate::types::{RawLocator, TypeRegistry, builtin_registry};

    const STARTED: &str = "Thu Nov 12 08:00:00 2026";

    struct World {
        store: InMemoryStore,
        types: TypeRegistry,
        fs: FakeFs,
        git: FakeGit,
        clock: FixedClock,
        host: HostFacts,
        live: FakeLiveness,
    }

    /// 2026-11-12T09:00:00Z, the fixed clock's start.
    fn t0() -> jiff::Timestamp {
        jiff::Timestamp::from_second(1_794_474_000).unwrap()
    }

    fn hours_ago(h: i64) -> jiff::Timestamp {
        t0().checked_sub(jiff::SignedDuration::from_hours(h))
            .unwrap()
    }

    impl World {
        fn new() -> Self {
            let fs = FakeFs::new();
            fs.dir("/w");
            Self {
                store: InMemoryStore::new(),
                types: builtin_registry(),
                fs,
                git: FakeGit::new(),
                clock: FixedClock::new(t0()),
                host: HostFacts {
                    hostname: "h".to_owned(),
                    os_user: "u".to_owned(),
                    brot_version: "0.3.0".to_owned(),
                },
                live: FakeLiveness::new(),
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

        /// A session with an optional recorded PID (started at `STARTED`)
        /// and transcript `/w/<name>.jsonl`, plus one registered object.
        fn session(&self, name: &str, pid: Option<i64>, transcript: bool) -> (SessionId, ObjectId) {
            let o = self.register(name, name);
            let s = store::read(&self.store, |r| {
                r.session_by_harness(&Harness::ClaudeCode.slug(), name)
            })
            .unwrap()
            .unwrap()
            .id;
            store::write(&self.store, |tx| {
                tx.set_session_process(
                    s,
                    &SessionProcess {
                        transcript_path: transcript.then(|| format!("/w/{name}.jsonl")),
                        harness_pid: pid,
                        harness_pid_started: pid.map(|_| STARTED.to_owned()),
                    },
                )
            })
            .unwrap();
            (s, o)
        }

        fn register(&self, session: &str, path: &str) -> ObjectId {
            self.svc()
                .register(
                    &agent(session),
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

        fn apply(&self) -> LivenessReport {
            self.svc()
                .liveness_apply(&self.live, DEFAULT_STALE_AFTER)
                .unwrap()
        }

        fn liveness(&self, s: SessionId) -> Liveness {
            store::read(&self.store, |r| r.session(s))
                .unwrap()
                .unwrap()
                .liveness
        }

        fn orphaned(&self, o: ObjectId) -> bool {
            store::read(&self.store, |r| r.object(o))
                .unwrap()
                .unwrap()
                .orphaned
        }
    }

    fn agent(session: &str) -> Caller {
        Caller {
            session: Some(SessionRef::from_harness(Harness::ClaudeCode, session)),
            source: Source::Agent,
        }
    }

    fn human() -> Caller {
        Caller {
            session: None,
            source: Source::Human,
        }
    }

    #[test]
    fn missed_end_hooks_do_not_require_global_maintenance_or_release_live_dependencies() {
        let w = World::new();
        let (dead, o) = w.session("gone", Some(123), true);
        let (other, shared) = w.session("owner", Some(456), true);
        let holder = agent("gone");
        let owner = agent("owner");
        let probe = Some(RecoveryProbe {
            port: &w.live,
            stale_after: DEFAULT_STALE_AFTER,
        });
        let hold = w
            .svc()
            .blocker_add(
                &holder,
                shared,
                &crate::service::BlockerSpec::Agent {
                    text: "running tests".to_owned(),
                    reference: None,
                },
                None,
            )
            .unwrap();
        assert!(
            w.svc().object_adopt_checked(&owner, o, probe).is_err(),
            "no transcript"
        );
        assert!(
            w.svc()
                .blocker_resolve_checked(&owner, hold.id, None, probe)
                .is_err()
        );
        w.live.modified_at("/w/gone.jsonl", hours_ago(7));
        w.svc()
            .blocker_resolve_checked(&owner, hold.id, None, probe)
            .unwrap();
        w.svc().object_adopt_checked(&owner, o, probe).unwrap();
        assert!(!w.orphaned(o));
        assert_eq!(
            w.liveness(dead),
            Liveness::Active,
            "targeted recovery never writes other sessions"
        );
        assert_eq!(w.liveness(other), Liveness::Active);
    }

    #[test]
    fn verified_continuation_protects_an_ended_owners_objects_from_adoption() {
        let w = World::new();
        let (old, o) = w.session("old", Some(123), true);
        let (new, _) = w.session("new", Some(456), true);
        w.svc()
            .session_link(
                &human(),
                &SessionRef::Id(new),
                LinkKind::Continues,
                &SessionRef::Id(old),
            )
            .unwrap();
        store::write(&w.store, |tx| {
            tx.set_session_liveness(old, Liveness::Ended, "t")
        })
        .unwrap();
        let outsider = agent("outsider");
        assert_eq!(
            w.svc().object_adopt(&outsider, o).unwrap_err().code,
            ErrorCode::TrustRefused
        );
        // An old shell cannot rely on the direct-owner fast path after
        // the session ends and a verified continuation takes over.
        for (session, expected) in [("old", false), ("new", true)] {
            assert_eq!(
                super::super::scope::caller_has_disposal_authority(
                    &w.svc(),
                    &agent(session),
                    false,
                    o,
                    &w.live,
                    &crate::config::Config::default(),
                )
                .unwrap(),
                expected,
                "{session}"
            );
        }
        assert!(w.svc().object_adopt(&agent("new"), o).is_ok());
    }

    #[test]
    fn a_borrowers_continuation_owns_the_hold_until_released_or_confirmed_stale() {
        let w = World::new();
        let (former, o) = w.session("old", Some(101), true);
        let (current, _) = w.session("new", Some(102), true);
        let (_, shared) = w.session("owner", Some(103), true);
        let owner = agent("owner");
        let hold = || {
            w.svc()
                .blocker_add(
                    &agent("old"),
                    shared,
                    &crate::service::BlockerSpec::Agent {
                        text: "worker needs it".to_owned(),
                        reference: None,
                    },
                    None,
                )
                .unwrap()
                .id
        };
        let first = hold();
        let second = hold();
        w.svc()
            .session_link(
                &human(),
                &SessionRef::Id(current),
                LinkKind::Continues,
                &SessionRef::Id(former),
            )
            .unwrap();
        store::write(&w.store, |tx| {
            tx.set_session_liveness(former, Liveness::Ended, "t")
        })
        .unwrap();
        let probe = Some(RecoveryProbe {
            port: &w.live,
            stale_after: DEFAULT_STALE_AFTER,
        });
        assert_eq!(
            w.svc()
                .blocker_resolve_checked(&owner, first, None, probe)
                .unwrap_err()
                .code,
            ErrorCode::TrustRefused
        );
        w.svc()
            .blocker_resolve_checked(&agent("new"), first, None, probe)
            .unwrap();
        assert!(w.svc().object_adopt_checked(&owner, o, probe).is_err());
        assert!(
            w.svc()
                .session_adopt_checked(&owner, &SessionRef::Id(former), probe)
                .is_err()
        );
        w.live.modified_at("/w/new.jsonl", hours_ago(7));
        w.svc()
            .blocker_resolve_checked(&owner, second, None, probe)
            .unwrap();
        w.svc().object_adopt_checked(&owner, o, probe).unwrap();
        w.svc()
            .session_adopt_checked(&owner, &SessionRef::Id(former), probe)
            .unwrap();
        assert_eq!(w.liveness(current), Liveness::Active);
    }

    #[test]
    fn parents_recheck_returning_children_and_their_successors_even_with_one_owner() {
        for shared in [false, true] {
            for continued in [false, true] {
                let w = World::new();
                let (child, o) = w.session("child", Some(101), true);
                let (parent, _) = w.session("parent", Some(102), true);
                let caller = agent("parent");
                let link = |src, kind, dst| {
                    w.svc()
                        .session_link(&human(), &SessionRef::Id(src), kind, &SessionRef::Id(dst))
                        .unwrap();
                };
                link(parent, LinkKind::Spawned, child);
                if shared {
                    assert_eq!(w.register("parent", "child"), o);
                }
                let (active, path) = if continued {
                    let (successor, _) = w.session("resumed", Some(103), true);
                    link(successor, LinkKind::Continues, child);
                    store::write(&w.store, |tx| {
                        tx.set_session_liveness(child, Liveness::Ended, "t")
                    })
                    .unwrap();
                    (successor, "/w/resumed.jsonl")
                } else {
                    (child, "/w/child.jsonl")
                };
                let probe = Some(RecoveryProbe {
                    port: &w.live,
                    stale_after: DEFAULT_STALE_AFTER,
                });
                let validate = || w.svc().object_validate_checked(&caller, o, false, probe);
                w.live.modified_at(path, hours_ago(7));
                w.apply();
                assert_eq!(w.liveness(active), Liveness::PresumedDead);
                validate().unwrap();
                w.live.modified_at(path, hours_ago(1));
                assert_eq!(
                    validate().unwrap_err().code,
                    ErrorCode::TrustRefused,
                    "shared={shared}, continued={continued}"
                );
                if shared {
                    let view = w
                        .svc()
                        .handoff_list_checked(
                            &caller,
                            &[o],
                            crate::config::Ownership::Balanced,
                            probe,
                        )
                        .unwrap();
                    assert!(!view[0].can_delegate);
                }
                assert_eq!(w.liveness(active), Liveness::PresumedDead);
            }
        }
    }

    #[test]
    fn a_live_owners_heartbeat_keeps_a_decision_but_invalidates_stale_evidence() {
        let w = World::new();
        let (owner, _) = w.session("owner", Some(101), true);
        let mut row = store::read(&w.store, |r| r.session(owner))
            .unwrap()
            .unwrap();
        let snapshot = |session: &SessionRow, state| {
            SessionChecks(BTreeMap::from([(owner, (session.clone(), state))]))
        };
        let live = snapshot(&row, Liveness::Active);
        let stale = snapshot(&row, Liveness::PresumedDead);
        row.last_event_at = Some(t0().to_string());
        let updated = snapshot(&row, Liveness::Active);
        assert!(live.same_decisions(&updated));
        assert!(!stale.same_decisions(&updated));
        assert_eq!(stale.state(&row), Liveness::Active);
        assert!(!live.same_decisions(&SessionChecks::default()));
    }

    #[test]
    fn a_stale_coregistered_successor_cannot_block_or_replace_a_live_owner() {
        let w = World::new();
        let (first, o) = w.session("first", Some(101), true);
        let (second, _) = w.session("second", Some(102), true);
        w.svc()
            .session_link(
                &human(),
                &SessionRef::Id(second),
                LinkKind::Continues,
                &SessionRef::Id(first),
            )
            .unwrap();
        assert_eq!(w.register("second", "first"), o);
        let probe = Some(RecoveryProbe {
            port: &w.live,
            stale_after: DEFAULT_STALE_AFTER,
        });
        let view = || {
            w.svc()
                .handoff_list_checked(
                    &agent("first"),
                    &[o],
                    crate::config::Ownership::Balanced,
                    probe,
                )
                .unwrap()
        };
        assert_eq!(view()[0].principal, Some(second));
        w.live.modified_at("/w/second.jsonl", hours_ago(7));
        assert_eq!(view()[0].principal, Some(first));
        assert!(view()[0].can_delegate);
        // Probe evidence used to identify a delegate cannot implicitly
        // transfer ordinary management rights between co-registrants.
        assert_eq!(
            w.svc()
                .object_validate_checked(&agent("first"), o, false, probe)
                .unwrap_err()
                .code,
            ErrorCode::TrustRefused
        );
        w.live.modified_at("/w/second.jsonl", hours_ago(1));
        assert_eq!(view()[0].principal, Some(second));
    }

    #[test]
    fn loss_of_an_old_transcript_does_not_undo_a_confirmed_verdict() {
        let w = World::new();
        let (first, o) = w.session("first", Some(101), true);
        let last = agent("last");
        let after_retention = FakeLiveness::new();
        let probe = Some(RecoveryProbe {
            port: &after_retention,
            stale_after: DEFAULT_STALE_AFTER,
        });
        let adopt = || w.svc().object_adopt_checked(&last, o, probe);
        assert_eq!(
            adopt().unwrap_err().code,
            ErrorCode::TrustRefused,
            "missing was never stale"
        );
        w.live.modified_at("/w/first.jsonl", hours_ago(7));
        w.apply();
        assert_eq!(w.liveness(first), Liveness::PresumedDead);
        after_retention.process(101, STARTED);
        assert_eq!(adopt().unwrap_err().code, ErrorCode::TrustRefused);
        after_retention
            .kill(101)
            .native_list(Harness::ClaudeCode, &["first"]);
        assert_eq!(adopt().unwrap_err().code, ErrorCode::TrustRefused);
        after_retention.native_list(Harness::ClaudeCode, &[]);
        adopt().unwrap();
        after_retention.fail();
        assert_eq!(
            w.svc()
                .object_validate_checked(&last, o, false, probe)
                .unwrap_err()
                .code,
            ErrorCode::TrustRefused
        );
    }

    #[test]
    fn a_stale_continuation_cannot_hide_a_returning_owner_from_a_later_adopter() {
        let w = World::new();
        let (first, o) = w.session("first", Some(101), true);
        let (second, _) = w.session("second", Some(102), true);
        w.svc()
            .session_link(
                &human(),
                &SessionRef::Id(second),
                LinkKind::Continues,
                &SessionRef::Id(first),
            )
            .unwrap();
        w.svc().object_adopt(&agent("second"), o).unwrap();
        let probe = Some(RecoveryProbe {
            port: &w.live,
            stale_after: DEFAULT_STALE_AFTER,
        });
        w.live.modified_at("/w/second.jsonl", hours_ago(7));
        let resumed = w
            .svc()
            .handoff_list_checked(
                &agent("first"),
                &[o],
                crate::config::Ownership::Balanced,
                probe,
            )
            .unwrap();
        assert_eq!(resumed[0].principal, Some(first));
        assert!(
            resumed[0].can_delegate,
            "a stale adopter cannot block its own predecessor"
        );
        let last = agent("last");
        w.live.modified_at("/w/first.jsonl", hours_ago(7));
        w.svc().object_adopt_checked(&last, o, probe).unwrap();
        let can_delegate = || {
            w.svc()
                .handoff_list_checked(&last, &[o], crate::config::Ownership::Balanced, probe)
                .unwrap()[0]
                .can_delegate
        };
        assert!(can_delegate());
        w.live.modified_at("/w/first.jsonl", hours_ago(1));
        assert!(!can_delegate(), "stale successor masked a live predecessor");
        assert_eq!(
            w.svc()
                .object_validate_checked(&last, o, false, probe)
                .unwrap_err()
                .code,
            ErrorCode::TrustRefused
        );
        assert_eq!(w.liveness(first), Liveness::Active);
        assert_eq!(w.liveness(second), Liveness::Active);
    }

    #[test]
    fn session_adoption_checks_coowners_without_touching_unrelated_sessions() {
        let w = World::new();
        let (former, o) = w.session("former", Some(101), true);
        let (peer, _) = w.session("peer", Some(102), true);
        let (other, _) = w.session("other", Some(103), true);
        assert_eq!(w.register("peer", "former"), o);
        let new = agent("replacement");
        let from = SessionRef::Id(former);
        let probe = Some(RecoveryProbe {
            port: &w.live,
            stale_after: DEFAULT_STALE_AFTER,
        });
        w.live.modified_at("/w/former.jsonl", hours_ago(7));
        assert_eq!(
            w.svc()
                .session_adopt_checked(&new, &from, probe)
                .unwrap_err()
                .code,
            ErrorCode::TrustRefused
        );
        w.live.modified_at("/w/peer.jsonl", hours_ago(7));
        let adopted = w.svc().session_adopt_checked(&new, &from, probe).unwrap();
        assert_eq!(adopted.objects.len(), 1);
        assert_eq!(adopted.objects[0].id, o);
        assert_eq!(w.liveness(peer), Liveness::Active);
        assert_eq!(w.liveness(other), Liveness::Active);
    }

    /// P03-TS04: PID gone plus a stale transcript gives `presumed-dead`;
    /// its objects become `orphaned`; `session adopt` clears it, and a
    /// later pass does not flag it again.
    #[test]
    fn a_dead_session_orphans_its_objects_until_adopted() {
        let w = World::new();
        let (s, o) = w.session("dead", Some(101), true);
        w.live.modified_at("/w/dead.jsonl", hours_ago(7));

        let check = w
            .svc()
            .liveness_check(&w.live, DEFAULT_STALE_AFTER)
            .unwrap();
        assert_eq!(check.sessions[0].computed, Liveness::PresumedDead);
        assert_eq!(check.orphaned, vec![o]);
        assert_eq!(w.liveness(s), Liveness::Active, "check writes nothing");
        assert!(!w.orphaned(o), "check writes nothing");

        let report = w.apply();
        assert_eq!(report.orphaned, vec![o]);
        assert_eq!(w.liveness(s), Liveness::PresumedDead);
        assert!(w.orphaned(o));
        let checked = store::read(&w.store, |r| r.session(s)).unwrap().unwrap();
        assert!(checked.liveness_checked_at.is_some());

        let adopted = w
            .svc()
            .session_adopt(&agent("heir"), &SessionRef::Id(s))
            .unwrap();
        assert_eq!(adopted.from, s);
        assert_eq!(adopted.objects.len(), 1);
        assert!(!adopted.objects[0].orphaned);
        assert!(!w.orphaned(o));
        let heir = store::read(&w.store, |r| {
            r.session_by_harness(&Harness::ClaudeCode.slug(), "heir")
        })
        .unwrap()
        .unwrap();
        let in_scope = store::read(&w.store, |r| r.related_objects(heir.id)).unwrap();
        assert_eq!(
            in_scope.len(),
            1,
            "adoption puts the object in the heir's scope"
        );
        let actions = store::read(&w.store, |r| r.actions(Some(o))).unwrap();
        let adopt = actions.iter().find(|a| a.action == Action::Adopt).unwrap();
        assert_eq!(adopt.session_id, Some(heir.id));
        let visible = || {
            w.svc()
                .handoff_list(&agent("heir"), &[o], crate::config::Ownership::Balanced)
                .unwrap()
        };
        assert!(visible()[0].can_delegate);
        assert_eq!(visible()[0].principal, Some(heir.id));

        assert!(w.apply().orphaned.is_empty());
        assert!(
            !w.orphaned(o),
            "a later pass leaves the adopted object alone"
        );
        w.svc().object_note(&agent("dead"), o, "back").unwrap();
        assert_eq!(w.liveness(s), Liveness::Active);
        assert!(!visible()[0].can_delegate);
    }

    #[test]
    fn a_running_or_fresh_session_stays_active() {
        let w = World::new();
        let (running, _) = w.session("running", Some(101), true);
        w.live.process(101, STARTED);
        w.live.modified_at("/w/running.jsonl", hours_ago(9));
        let (fresh, _) = w.session("fresh", Some(102), true);
        w.live.modified_at("/w/fresh.jsonl", hours_ago(5));
        let (reused, ro) = w.session("reused", Some(103), true);
        w.live.process(103, "Thu Nov 12 08:30:00 2026");
        w.live.modified_at("/w/reused.jsonl", hours_ago(9));
        let report = w.apply();
        assert_eq!(w.liveness(running), Liveness::Active);
        assert_eq!(w.liveness(fresh), Liveness::Active);
        assert_eq!(
            w.liveness(reused),
            Liveness::PresumedDead,
            "a reused PID is not the harness"
        );
        assert_eq!(report.orphaned, vec![ro]);
        assert_eq!(report.sessions.len(), 3);
    }

    /// The safer choice wherever a fact is missing or a check fails.
    #[test]
    fn what_cannot_be_proven_dead_stays_active() {
        let w = World::new();
        let (no_transcript, _) = w.session("no-transcript", Some(101), false);
        let (missing, _) = w.session("missing", Some(102), true);
        let (bare, _) = w.session("bare", None, false);
        w.apply();
        for s in [no_transcript, missing, bare] {
            assert_eq!(w.liveness(s), Liveness::Active, "{s}");
        }

        let w = World::new();
        let (s, o) = w.session("x", Some(101), true);
        w.live.modified_at("/w/x.jsonl", hours_ago(7)).fail();
        assert!(w.apply().orphaned.is_empty());
        assert_eq!(
            w.liveness(s),
            Liveness::Active,
            "a failing port keeps it alive"
        );
        assert!(!w.orphaned(o));
    }

    /// Design §10.4: with no PID recorded, the transcript and the native
    /// list decide.
    #[test]
    fn without_a_pid_the_transcript_and_native_list_decide() {
        let w = World::new();
        let (s, _) = w.session("np", None, true);
        w.live.modified_at("/w/np.jsonl", hours_ago(7));
        w.live.native_list(Harness::ClaudeCode, &["np"]);
        w.apply();
        assert_eq!(w.liveness(s), Liveness::Active, "listed natively");
        w.live.native_list(Harness::ClaudeCode, &[]);
        w.apply();
        assert_eq!(w.liveness(s), Liveness::PresumedDead);
    }

    /// Visibility through a note does not keep a dead owner alive.
    #[test]
    fn note_from_a_live_session_does_not_prevent_orphan_detection() {
        let w = World::new();
        let (_, shared) = w.session("dead", Some(101), true);
        w.live.modified_at("/w/dead.jsonl", hours_ago(7));
        let (_, _) = w.session("alive", Some(102), true);
        w.live
            .process(102, STARTED)
            .modified_at("/w/alive.jsonl", hours_ago(1));
        w.svc()
            .object_note(&agent("alive"), shared, "mine too")
            .unwrap();
        let only = w.register("dead", "only-dead");
        let report = w.apply();
        assert_eq!(report.orphaned, vec![shared, only]);
        assert!(w.orphaned(shared));
    }

    /// A `presumed-dead` session that acts again is alive: the action's
    /// write sets it `active` and clears `orphaned` in its scope only.
    #[test]
    fn a_dead_session_that_acts_again_is_revived() {
        let w = World::new();
        let (s, o) = w.session("back", Some(101), true);
        let (other, oo) = w.session("gone", Some(102), true);
        w.live
            .modified_at("/w/back.jsonl", hours_ago(7))
            .modified_at("/w/gone.jsonl", hours_ago(7));
        w.apply();
        assert!(w.orphaned(o) && w.orphaned(oo));

        w.svc()
            .object_note(&agent("back"), o, "still here")
            .unwrap();
        assert_eq!(w.liveness(s), Liveness::Active);
        assert!(!w.orphaned(o), "its own object has an active session again");
        assert_eq!(w.liveness(other), Liveness::PresumedDead);
        assert!(w.orphaned(oo), "objects outside its scope keep the flag");

        let ro = w.register("back", "fresh");
        assert!(!w.orphaned(ro));
    }

    #[test]
    fn ended_sessions_are_not_rechecked() {
        let w = World::new();
        let (s, o) = w.session("ended", Some(101), true);
        w.live.modified_at("/w/ended.jsonl", hours_ago(7));
        store::write(&w.store, |tx| {
            tx.set_session_liveness(s, Liveness::Ended, "t")
        })
        .unwrap();
        let report = w.apply();
        assert!(report.sessions.is_empty());
        assert_eq!(w.liveness(s), Liveness::Ended);
        assert!(!w.orphaned(o));
    }

    #[test]
    fn object_adopt_clears_the_flag_and_needs_a_session() {
        let w = World::new();
        let (_, o) = w.session("dead", Some(101), true);
        w.live.modified_at("/w/dead.jsonl", hours_ago(7));
        w.apply();
        assert!(w.orphaned(o));
        let e = w.svc().object_adopt(&human(), o).unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage);
        assert!(w.orphaned(o));
        let after = w.svc().object_adopt(&agent("heir"), o).unwrap();
        assert!(!after.orphaned);
        assert_eq!(
            w.svc()
                .object_adopt(&agent("heir"), ObjectId(9))
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
        assert_eq!(
            w.svc()
                .session_adopt(
                    &agent("dead"),
                    &SessionRef::from_harness(Harness::ClaudeCode, "dead"),
                )
                .unwrap_err()
                .code,
            ErrorCode::Usage
        );
    }

    #[test]
    fn session_link_is_human_only() {
        let w = World::new();
        let (a, _) = w.session("a", None, false);
        let (b, _) = w.session("b", None, false);
        let (src, dst) = (SessionRef::Id(b), SessionRef::Id(a));
        for source in [
            Source::Agent,
            Source::AgentRequested,
            Source::Hook,
            Source::Unattributed,
        ] {
            let c = Caller {
                session: None,
                source,
            };
            let e = w
                .svc()
                .session_link(&c, &src, LinkKind::Continues, &dst)
                .unwrap_err();
            assert_eq!(e.code, ErrorCode::TrustRefused, "{source}");
            assert!(
                e.message
                    .starts_with(&format!("{} {source} caller", source.article())),
                "{e:?}"
            );
        }
        let l = w
            .svc()
            .session_link(&human(), &src, LinkKind::Continues, &dst)
            .unwrap();
        assert_eq!((l.src, l.dst, l.link_source.as_str()), (b, a, "human"));
        w.svc()
            .session_link(&human(), &src, LinkKind::Continues, &dst)
            .unwrap();
        let links = store::read(&w.store, |r| r.session_links(b)).unwrap();
        assert_eq!(links.len(), 1, "idempotent");
        assert_eq!(
            store::read(&w.store, |r| r.related_sessions(b)).unwrap(),
            vec![a, b]
        );
        let e = w
            .svc()
            .session_link(&human(), &src, LinkKind::Spawned, &src)
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Usage);
        let e = w
            .svc()
            .session_link(
                &human(),
                &SessionRef::Id(SessionId(9)),
                LinkKind::Spawned,
                &dst,
            )
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::NotFound);
    }
}
