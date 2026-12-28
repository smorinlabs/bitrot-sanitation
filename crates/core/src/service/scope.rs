//! The D-21 related-object scope (design §7; FR-OBJ-13, FR-SES-5).
//!
//! The walk itself is a store primitive ([`StoreRead::related_objects`]);
//! this module adds what is derived from it: the fork hint, the marker for
//! objects in scope only through an `inferred` link, and the session
//! cleanup state.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::Serialize;

use super::{CallerScope, Scope, Services};
use crate::context::Caller;
use crate::error::BrotError;
use crate::model::{
    Action, ActionRow, ObjectId, ObjectRow, RegistrationId, RegistrationRow, ScopeProvenance,
    SessionId, SessionLinkRow, Source, Status, ValidationReason,
};
use crate::store::{self, NON_SCOPING_ACTIONS, StoreRead};

/// Actions that establish strict session ownership of an object (Q3 / P36).
/// Incidental actions (`note`, `update`, `link`, `blocker-add`, `validate`,
/// etc.) must NOT silently upgrade an object reached only via an `inferred`
/// session link into strict ownership.
pub(crate) const OWNERSHIP_ACTIONS: &[Action] = &[Action::Register, Action::Adopt];

/// The link kinds the walk follows.
const FOLLOWED: [&str; 2] = ["continues", "spawned"];

/// Hint kind emitted when an unattributed caller runs a scoped read command
/// without `--session` or `--all` (refuses silent global widening).
pub const UNRESOLVED_ATTRIBUTION_KIND: &str = "unresolved-attribution";

/// Human-readable message paired with [`UNRESOLVED_ATTRIBUTION_KIND`].
pub const UNRESOLVED_ATTRIBUTION_MESSAGE: &str = "unresolved-attribution: no calling session and no terminal; pass --session <id> or --all to inspect objects across the machine (run 'brot session current -o json' to check attribution)";

/// A line printed after a listing, and a `hints[]` entry in JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hint {
    /// What the hint is about: `fork-parent` or `unresolved-attribution`.
    pub kind: &'static str,
    /// The line as printed.
    pub message: String,
    /// The session the hint points to (present on `fork-parent` hints).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionId>,
    /// How many objects it counts (present on `fork-parent` hints).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub objects: Option<usize>,
}

impl Hint {
    /// Build the explicit `unresolved-attribution` hint for unattributed
    /// callers that omitted `--session` and `--all`.
    #[must_use]
    pub fn unresolved_attribution() -> Self {
        Self {
            kind: UNRESOLVED_ATTRIBUTION_KIND,
            message: UNRESOLVED_ATTRIBUTION_MESSAGE.to_owned(),
            session: None,
            objects: None,
        }
    }
}

/// The label validation work carries (FR-OBJ-5c; design §10).
pub const VALIDATION_LABEL: &str = "auto-detected; verify before cleanup";

/// Label for objects registered with no session and no TTY.
pub const UNATTRIBUTED_LABEL: &str = "registered outside any session; verify before cleanup";

/// Label for objects that arrived by `db import` with no local registration.
pub const IMPORTED_LABEL: &str = "imported; verify before cleanup";

/// Label for objects that need validation with no low-trust registration
/// and no import to explain it, for example a human-registered object
/// stored as gone that was found present again.
pub const RECHECK_LABEL: &str = "needs validation; verify before cleanup";

/// One object awaiting validation, as `blocker list` shows it (FR-OBJ-5c).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ValidationItem {
    /// Always `needs-validation`, which tells these rows from blockers.
    pub kind: &'static str,
    /// The object.
    #[serde(flatten)]
    pub object: super::ObjectSummary,
    /// [`VALIDATION_LABEL`], [`UNATTRIBUTED_LABEL`], [`IMPORTED_LABEL`], or
    /// [`RECHECK_LABEL`].
    pub label: &'static str,
}

/// A session's cleanup state over its related objects (FR-SES-5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CleanupState {
    /// No related object is outstanding.
    Clean,
    /// Some related object is outstanding; none is blocked.
    Outstanding,
    /// Some related object is blocked.
    Blocked,
}

impl std::fmt::Display for CleanupState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            CleanupState::Clean => "clean",
            CleanupState::Outstanding => "outstanding",
            CleanupState::Blocked => "blocked",
        })
    }
}

/// Links leaving `session`, in (dst, kind) order, so derived output does
/// not depend on a store's row order.
fn outgoing(r: &dyn StoreRead, session: SessionId) -> Result<Vec<SessionLinkRow>, BrotError> {
    let mut links: Vec<SessionLinkRow> = r
        .session_links(session)?
        .into_iter()
        .filter(|l| l.src == session)
        .collect();
    links.sort_by(|a, b| (a.dst, &a.kind).cmp(&(b.dst, &b.kind)));
    Ok(links)
}

/// FR-SES-5 over `session`'s D-21 scope. `outstanding` uses the same test
/// as `object list` (every status but `cleaned` and `gone`, so a `keep`
/// object counts); `blocked` wins when any related object is `blocked`.
pub(super) fn cleanup_state(
    r: &dyn StoreRead,
    session: SessionId,
) -> Result<CleanupState, BrotError> {
    let family: BTreeSet<_> = r.related_sessions(session)?.into_iter().collect();
    let objects = owned_objects(r, session, &family)?;
    Ok(if objects.iter().any(|o| o.status == Status::Blocked) {
        CleanupState::Blocked
    } else if objects.iter().any(|o| o.status.is_outstanding()) {
        CleanupState::Outstanding
    } else {
        CleanupState::Clean
    })
}

/// The registration named in a register event. A migration may have
/// moved it to a different object while keeping this event for audit.
fn registration_detail(a: &ActionRow) -> Option<(RegistrationId, bool)> {
    let detail = serde_json::from_str::<serde_json::Value>(&a.detail).ok()?;
    let value = detail.get("registration")?;
    let id = value
        .as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| value.as_i64().map(RegistrationId))?;
    Some((id, detail["revived"] == true))
}

/// Objects in `session`'s scope only through an `inferred` link, each with
/// the rule of the first inferred link on the path that reaches it.
///
/// A session reachable without any inferred link is unmarked, and an object
/// is unmarked when any session it reaches the scope through is. When
/// several qualify, the lowest session ID's rule is reported.
pub(super) fn inferred_only(
    r: &dyn StoreRead,
    session: SessionId,
) -> Result<BTreeMap<ObjectId, String>, BrotError> {
    // Enforce authoritative vs inferred session reachability from `SCOPE_CTE`
    // (`StoreRead::related_session_provenance`): short-circuit in O(1) when
    // every reachable session has an authoritative (`hook`/`human`) path.
    let provenance = r.related_session_provenance(session)?;
    if !provenance
        .iter()
        .any(|(_, p)| *p == ScopeProvenance::Inferred)
    {
        return Ok(BTreeMap::new());
    }

    // Seed authoritative sessions from `SCOPE_CTE` (`None`), then resolve the
    // first inferred edge's `rule` for every session classified `Inferred`.
    let mut via: BTreeMap<SessionId, Option<String>> = BTreeMap::new();
    let mut authoritative: Vec<SessionId> = Vec::new();
    for (sid, prov) in &provenance {
        if *prov == ScopeProvenance::Authoritative {
            via.insert(*sid, None);
            authoritative.push(*sid);
        }
    }
    let mut queue: VecDeque<(SessionId, String)> = VecDeque::new();
    for s in authoritative {
        for l in outgoing(r, s)? {
            if !FOLLOWED.contains(&l.kind.as_str()) || l.link_source != "inferred" {
                continue;
            }
            if let Entry::Vacant(e) = via.entry(l.dst) {
                e.insert(Some(l.rule.clone()));
                queue.push_back((l.dst, l.rule));
            }
        }
    }
    while let Some((s, rule)) = queue.pop_front() {
        for l in outgoing(r, s)? {
            if FOLLOWED.contains(&l.kind.as_str())
                && let Entry::Vacant(e) = via.entry(l.dst)
            {
                e.insert(Some(rule.clone()));
                queue.push_back((l.dst, rule.clone()));
            }
        }
    }
    for (sid, prov) in &provenance {
        if *prov == ScopeProvenance::Inferred {
            via.entry(*sid)
                .or_insert_with(|| Some("inferred".to_owned()));
        }
    }
    let mut out = BTreeMap::new();
    for o in r.related_objects(session)? {
        let sessions = object_owners(r, o.id)?;
        let rules: Vec<&Option<String>> = sessions.iter().filter_map(|s| via.get(s)).collect();
        if !rules.is_empty()
            && rules.iter().all(|x| x.is_some())
            && let Some(Some(rule)) = rules.first()
        {
            out.insert(o.id, rule.clone());
        }
    }
    Ok(out)
}

/// The calling session plus the owners whose work it directly continues.
/// Only a human or harness can establish a verified continuation.
pub(super) fn verified_continuations(
    r: &dyn StoreRead,
    root: SessionId,
) -> Result<BTreeSet<SessionId>, BrotError> {
    // Pass 1: exact transitive closure of verified `continues` links from `root`
    // so a diamond via `spawned` can never prevent own-chain promotion.
    let mut own_continuations = BTreeSet::new();
    let mut cont_queue = VecDeque::new();
    own_continuations.insert(root);
    cont_queue.push_back(root);
    while let Some(cur) = cont_queue.pop_front() {
        for l in outgoing(r, cur)? {
            if l.link_source != "inferred"
                && l.kind == "continues"
                && own_continuations.insert(l.dst)
            {
                cont_queue.push_back(l.dst);
            }
        }
    }

    Ok(own_continuations)
}

/// Include the sessions that verifiably continue these sessions. Walk
/// incoming edges, including through ended intermediaries. A fork or
/// inferred link never transfers control or prevents recovery.
pub(super) fn verified_successors(
    r: &dyn StoreRead,
    mut ids: BTreeSet<SessionId>,
) -> Result<BTreeSet<SessionId>, BrotError> {
    let mut queue: VecDeque<_> = ids.iter().copied().collect();
    while let Some(cur) = queue.pop_front() {
        for link in r.session_links(cur)? {
            if link.dst == cur
                && link.kind == "continues"
                && link.link_source != "inferred"
                && ids.insert(link.src)
            {
                queue.push_back(link.src);
            }
        }
    }
    Ok(ids)
}

/// For disposal only, a live successor keeps the predecessor's interest
/// alive. Keep the registration and the displayed liveness unchanged.
fn protect_successors(
    r: &dyn StoreRead,
    owners: &mut BTreeSet<SessionId>,
    live: &BTreeMap<SessionId, crate::model::Liveness>,
) -> Result<(), BrotError> {
    let active = |id: &SessionId| {
        live.get(id)
            .is_none_or(|l| *l == crate::model::Liveness::Active)
    };
    let ended = owners.iter().filter(|id| !active(id)).copied().collect();
    owners.extend(verified_successors(r, ended)?.into_iter().filter(active));
    Ok(())
}

pub(super) fn disposal_owners(
    r: &dyn StoreRead,
    id: ObjectId,
    live: &BTreeMap<SessionId, crate::model::Liveness>,
) -> Result<BTreeSet<SessionId>, BrotError> {
    let mut owners = object_owners(r, id)?;
    protect_successors(r, &mut owners, live)?;
    Ok(owners)
}

/// Sessions over which an agent session `root` holds disposal authority (`P36` Q3):
/// - `root` itself,
/// - verified `continues` chains (`link_source != "inferred"` — never inferred `/clear` links),
/// - `spawned` subagents whose effective liveness is `Ended` or `PresumedDead` (never live subagents).
///
/// Never follows `forked_from` parents.
///
/// Returns `(sweepable, own_verified_continuations)` so callers can distinguish
/// the agent's own continuation chain from ended subagents when checking co-owners.
pub(crate) fn agent_sweepable_sessions(
    r: &dyn StoreRead,
    root: SessionId,
    liveness: &BTreeMap<SessionId, crate::model::Liveness>,
) -> Result<(BTreeSet<SessionId>, BTreeSet<SessionId>), BrotError> {
    let own_continuations = verified_continuations(r, root)?;

    // Pass 2: sweepable set seeded with `own_continuations`, expanding across
    // verified `continues` and non-active (`ended`/`presumed-dead`) `spawned` links.
    let mut sweepable = own_continuations.clone();
    let mut queue: VecDeque<SessionId> = own_continuations.iter().copied().collect();
    while let Some(cur) = queue.pop_front() {
        for l in outgoing(r, cur)? {
            if l.link_source == "inferred" {
                continue;
            }
            match l.kind.as_str() {
                "continues" => {
                    if sweepable.insert(l.dst) {
                        queue.push_back(l.dst);
                    }
                }
                "spawned" => {
                    let sub_live = liveness
                        .get(&l.dst)
                        .copied()
                        .unwrap_or(crate::model::Liveness::Active);
                    if sub_live != crate::model::Liveness::Active && sweepable.insert(l.dst) {
                        queue.push_back(l.dst);
                    }
                }
                _ => {}
            }
        }
    }
    Ok((sweepable, own_continuations))
}

/// Quarantine and migration 14 can advance the lifetime counter without
/// changing the owner. Only an explicit revival of this same record resets
/// ownership. Older records without a marker retain their prior owners.
fn since_revival<'a>(
    regs: &'a [RegistrationRow],
    actions: &'a [ActionRow],
) -> (&'a [RegistrationRow], &'a [ActionRow]) {
    for (i, action) in actions.iter().enumerate().rev() {
        if action.action == Action::Register
            && action.detail.contains("revived")
            && let Some((id, true)) = registration_detail(action)
            && let Some(j) = regs.iter().position(|r| r.id == id)
        {
            return (&regs[j..], &actions[i..]);
        }
    }
    (regs, actions)
}

fn terminal_registration(reg: &RegistrationRow) -> bool {
    reg.source == Source::Human && reg.session_id.is_none()
}

/// Strict owners of the most recently registered lifetime. A hook may
/// observe a terminal user's artifact but only explicit adoption confers
/// authority over it. Keep prior lifetimes visible in the audit trail.
pub(crate) fn object_owners(
    r: &dyn StoreRead,
    id: ObjectId,
) -> Result<BTreeSet<SessionId>, BrotError> {
    Ok(ownership(r, id)?.owners)
}

/// Count only adoptions since the last genuine reuse of this object ID.
/// Without an adoption an inactive co-owner still has a say in delegation.
pub(super) struct OwnershipHistory {
    pub(super) owners: BTreeSet<SessionId>,
    pub(super) adopted: bool,
    pub(super) terminal: bool,
}

pub(super) fn ownership(r: &dyn StoreRead, id: ObjectId) -> Result<OwnershipHistory, BrotError> {
    let regs = r.registrations(id)?;
    let actions = r.actions(Some(id))?;
    let (regs, actions) = since_revival(&regs, &actions);
    let current: BTreeSet<_> = regs.iter().map(|reg| reg.id).collect();
    let mut adopted = false;
    let terminal = regs.iter().any(terminal_registration);
    let mut owners: BTreeSet<_> = regs
        .iter()
        .filter(|reg| !(terminal && reg.source == Source::Hook))
        .filter_map(|reg| reg.session_id)
        .collect();
    let mut has_ownership_history = !regs.is_empty();
    for action in actions {
        if !OWNERSHIP_ACTIONS.contains(&action.action) {
            continue;
        }
        has_ownership_history = true;
        if action.action == Action::Register
            && ((terminal && action.trust == Source::Hook)
                || registration_detail(action).is_some_and(|(reg, _)| !current.contains(&reg)))
        {
            continue;
        }
        if let Some(sid) = action.session_id {
            owners.insert(sid);
            adopted |= action.action == Action::Adopt;
        }
    }
    // Legacy synthetic rows with no registration or adoption history.
    if !has_ownership_history {
        owners.extend(
            actions
                .iter()
                .filter(|a| !NON_SCOPING_ACTIONS.contains(&a.action))
                .filter_map(|a| a.session_id),
        );
    }
    Ok(OwnershipHistory {
        owners,
        adopted,
        terminal,
    })
}

/// Check shared owners and the successors of inactive owners. Even a
/// sole owner can return to an object its parent is about to manage.
/// A sole active owner already has protection without a process probe.
pub(super) fn recovery_subjects(
    r: &dyn StoreRead,
    ids: impl IntoIterator<Item = ObjectId>,
) -> Result<BTreeSet<SessionId>, BrotError> {
    let mut subjects = BTreeSet::new();
    for id in ids {
        let owners = object_owners(r, id)?;
        if owners.len() == 1
            && let Some(&sid) = owners.first()
            && r.session(sid)?
                .is_some_and(|s| s.liveness == crate::model::Liveness::Active)
        {
            continue;
        }
        subjects.extend(owners);
    }
    verified_successors(r, subjects)
}

/// A note or blocker can make a row visible. Only a registration or adoption
/// gives a session responsibility for that row's lifecycle.
fn owned_objects(
    r: &dyn StoreRead,
    session: SessionId,
    owners: &BTreeSet<SessionId>,
) -> Result<Vec<ObjectRow>, BrotError> {
    let mut out = Vec::new();
    for row in r.related_objects(session)? {
        if !object_owners(r, row.id)?.is_disjoint(owners) {
            out.push(row);
        }
    }
    Ok(out)
}

/// A verified continuation still uses its predecessor's objects. A fork,
/// inferred link, or unrelated borrower cannot acquire them this way.
pub(super) fn continued_objects(
    r: &dyn StoreRead,
    session: SessionId,
) -> Result<Vec<ObjectRow>, BrotError> {
    owned_objects(r, session, &verified_continuations(r, session)?)
}

pub(super) fn directly_owned(
    r: &dyn StoreRead,
    session: SessionId,
) -> Result<Vec<ObjectRow>, BrotError> {
    owned_objects(r, session, &BTreeSet::from([session]))
}

pub(super) fn caller_session(
    r: &dyn StoreRead,
    caller: &Caller,
) -> Result<Option<SessionId>, BrotError> {
    use crate::context::SessionRef;
    Ok(match &caller.session {
        Some(SessionRef::Id(id)) => r.session(*id)?,
        Some(SessionRef::Harness(h, hid)) => r.session_by_harness(h, hid)?,
        None => None,
    }
    .map(|s| s.id))
}

pub(super) fn outside(id: ObjectId) -> BrotError {
    BrotError::new(crate::error::ErrorCode::TrustRefused,
        format!("{id} is outside this session's disposal authority"))
        .with_hint(format!("inspect 'brot handoff list {id}', record completion or request a handoff. For abandoned work, use 'brot object adopt {id}' once no other owner is active"))
}

/// Only an explicit adoption can take on an unowned or abandoned
/// object. Fresh probes during later changes confer no adoption rights.
pub(super) enum Control<'a> {
    Stored,
    Manage(&'a super::liveness::SessionChecks),
    Adopt(&'a super::liveness::SessionChecks),
}

/// Check pins, validation, adoption and blockers in the writing transaction.
/// Use persisted liveness conservatively. Never probe the OS under the
/// writer lock. A temporary cleanup claim grants none of these changes.
pub(super) fn require_controller(
    r: &dyn StoreRead,
    actor: &super::Actor,
    id: ObjectId,
    control: Control<'_>,
) -> Result<(), BrotError> {
    if actor.source == Source::Human {
        return Ok(());
    }
    let adopting = matches!(control, Control::Adopt(_));
    let current = ownership(r, id)?;
    let mut owners = current.owners;
    if owners.is_empty() {
        let approved_adoption = adopting && actor.source == Source::AgentRequested;
        if !approved_adoption && current.terminal {
            return Err(BrotError::new(
                crate::error::ErrorCode::TrustRefused,
                format!("{id} was registered by a human at a terminal"),
            )
            .with_hint("leave it to that user, or obtain explicit approval for adoption"));
        }
        return Ok(());
    }
    let Some(sid) = actor.session_id() else {
        return Err(outside(id));
    };
    let live = r
        .sessions()?
        .into_iter()
        .map(|s| {
            let state = match control {
                // Registration cannot probe a returning owner inside the
                // writer. Require explicit adoption or a checked update
                // before relying on a previous presumption of death.
                Control::Stored if s.liveness == crate::model::Liveness::PresumedDead => {
                    crate::model::Liveness::Active
                }
                Control::Stored => s.liveness,
                // A probe can protect a returning co-owner. Only an
                // explicit adoption can displace an existing active row.
                Control::Manage(_)
                    if !current.adopted && s.liveness == crate::model::Liveness::Active =>
                {
                    s.liveness
                }
                Control::Manage(observed) | Control::Adopt(observed) => observed.state(&s),
            };
            (s.id, state)
        })
        .collect();
    let (sweepable, own) = agent_sweepable_sessions(r, sid, &live)?;
    protect_successors(r, &mut owners, &live)?;
    if adopting {
        if owners.iter().all(|owner| {
            own.contains(owner)
                || live
                    .get(owner)
                    .is_some_and(|l| *l != crate::model::Liveness::Active)
        }) {
            return Ok(());
        }
    } else if has_agent_authority(
        id,
        &owners,
        &sweepable,
        &own,
        &inferred_only(r, sid)?,
        &live,
    ) {
        return Ok(());
    }
    Err(outside(id))
}

/// Whether an agent with verified authority `(sweepable, own_continuations)`
/// and `inferred_only` map holds Q3 disposal authority over `id` given `owners`
/// and `effective_liveness`.
pub(crate) fn has_agent_authority(
    id: ObjectId,
    owners: &BTreeSet<SessionId>,
    sweepable: &BTreeSet<SessionId>,
    own_continuations: &BTreeSet<SessionId>,
    inferred_only: &BTreeMap<ObjectId, String>,
    effective_liveness: &BTreeMap<SessionId, crate::model::Liveness>,
) -> bool {
    if inferred_only.contains_key(&id) {
        return false;
    }
    if !owners.iter().any(|s| sweepable.contains(s)) {
        return false;
    }
    owners.iter().all(|s| {
        own_continuations.contains(s)
            || effective_liveness
                .get(s)
                .copied()
                .unwrap_or(crate::model::Liveness::Active)
                != crate::model::Liveness::Active
    })
}

/// Compute live Q3 disposal authority for `caller` over `id` (shared between
/// `object clean` Stage 3 / Step 10b and `status`/`sweep`).
pub(crate) fn caller_has_disposal_authority(
    svc: &Services<'_>,
    caller: &Caller,
    human_tty_session_target: bool,
    id: ObjectId,
    liveness: &dyn crate::ports::LivenessPort,
    config: &crate::config::Config,
) -> Result<bool, BrotError> {
    if matches!(caller.source, Source::Unattributed | Source::Hook) {
        return Ok(false);
    }
    // A sole, direct owner has no co-owner liveness question. Avoid a
    // workspace-wide process scan on each preview and effect marker.
    if matches!(caller.source, Source::Agent | Source::AgentRequested)
        && store::read(svc.store, |r| {
            let Some(sid) = caller_session(r, caller)? else {
                return Ok(false);
            };
            Ok(r.session(sid)?
                .is_some_and(|s| s.liveness == crate::model::Liveness::Active)
                && object_owners(r, id)? == BTreeSet::from([sid]))
        })?
    {
        return Ok(true);
    }
    // Include verified successors and the caller's possible subagent
    // paths. A prior presumed-dead verdict can be stale after a missed
    // resume hook. Avoid judging or orphaning unrelated sessions.
    let probe = super::RecoveryProbe {
        port: liveness,
        stale_after: config.liveness.stale_after.duration,
    };
    let observed = svc.probe_sessions(caller, Some(probe), |r| {
        let mut subjects = verified_successors(r, object_owners(r, id)?)?;
        if let Some(me) = caller_session(r, caller)? {
            subjects.extend(
                r.related_session_provenance(me)?
                    .into_iter()
                    .map(|(sid, _)| sid),
            );
        }
        Ok(subjects)
    })?;
    store::read(svc.store, |r| {
        let live_map = r
            .sessions()?
            .into_iter()
            .map(|s| (s.id, observed.state(&s)))
            .collect();
        let owners = disposal_owners(r, id, &live_map)?;
        if human_tty_session_target {
            let Some(sref) = &caller.session else {
                return Ok(false);
            };
            let sid = match sref {
                crate::context::SessionRef::Id(sid) => r.session(*sid)?.map(|s| s.id),
                crate::context::SessionRef::Harness(h, hid) => {
                    r.session_by_harness(h, hid)?.map(|s| s.id)
                }
            };
            let Some(sid) = sid else {
                return Ok(false);
            };
            let (_, own_cont) = agent_sweepable_sessions(r, sid, &live_map)?;
            return Ok(owners.iter().all(|s| {
                own_cont.contains(s)
                    || live_map
                        .get(s)
                        .copied()
                        .unwrap_or(crate::model::Liveness::Active)
                        != crate::model::Liveness::Active
            }));
        }
        if caller.source == Source::Human {
            return Ok(owners.iter().all(|s| {
                live_map
                    .get(s)
                    .copied()
                    .unwrap_or(crate::model::Liveness::Active)
                    != crate::model::Liveness::Active
            }));
        }
        // Agent / AgentRequested: must resolve to a registered session and pass
        // verified continuation / ended-subagent / non-inferred checks.
        let Some(sref) = &caller.session else {
            return Ok(false);
        };
        let sid = match sref {
            crate::context::SessionRef::Id(sid) => r.session(*sid)?.map(|s| s.id),
            crate::context::SessionRef::Harness(h, hid) => {
                r.session_by_harness(h, hid)?.map(|s| s.id)
            }
        };
        let Some(sid) = sid else {
            return Ok(false);
        };
        let (sweepable, own_cont) = agent_sweepable_sessions(r, sid, &live_map)?;
        let inf = inferred_only(r, sid)?;
        Ok(has_agent_authority(
            id, &owners, &sweepable, &own_cont, &inf, &live_map,
        ))
    })
}

/// Derive the effective [`ValidationReason`] for `o` (Q1 / P36).
///
/// - Returns `None` when `o.needs_validation` is false.
/// - Imported objects with no local registration since the newest `import`
///   always resolve to [`ValidationReason::Imported`], even if they carried
///   `hook-capture` on the source machine.
/// - Otherwise honors the stored `o.provenance.validation_reason`, falling back
///   for legacy v1–v13 rows to the newest local low-trust registration source.
///
/// # Errors
/// Storage failure.
pub(crate) fn effective_validation_reason(
    r: &dyn StoreRead,
    o: &ObjectRow,
    import: Option<&ActionRow>,
) -> Result<Option<ValidationReason>, BrotError> {
    if !o.needs_validation {
        return Ok(None);
    }
    let regs = r.registrations(o.id)?;
    let (local, imported) = super::cloud::registration_provenance(r, o.id, &regs, import)?;
    let newest_low_trust = local
        .iter()
        .rev()
        .find(|s| matches!(s, Source::Hook | Source::Unattributed));
    if newest_low_trust.is_none() && imported.is_some() {
        return Ok(Some(ValidationReason::Imported));
    }
    if let Some(stored) = o.provenance.validation_reason {
        return Ok(Some(stored));
    }
    Ok(Some(match newest_low_trust {
        Some(Source::Hook) => ValidationReason::HookCapture,
        Some(Source::Unattributed) => ValidationReason::Unattributed,
        _ => ValidationReason::Revived,
    }))
}

/// `7f3e…`: the first four characters of a harness session ID.
fn short(id: &str) -> String {
    let mut chars = id.chars();
    let head: String = chars.by_ref().take(4).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Build one [`ValidationItem`] for an outstanding object with
/// `needs_validation == true` inside an existing read transaction (shared by
/// `validation_work` and `session_report`).
pub(super) fn validation_item_with(
    r: &dyn StoreRead,
    o: &ObjectRow,
    import: Option<&ActionRow>,
) -> Result<ValidationItem, BrotError> {
    let regs = r.registrations(o.id)?;
    let (local, imported) = super::cloud::registration_provenance(r, o.id, &regs, import)?;
    // Trust is the historical maximum, so a human object revived by a hook
    // still says `human`; the newest low-trust registration says why it needs
    // validation. Only a registration that came in with an import may say
    // `imported`.
    let label = match local
        .iter()
        .rev()
        .find(|s| matches!(s, Source::Hook | Source::Unattributed))
    {
        Some(Source::Hook) => VALIDATION_LABEL,
        Some(_) => UNATTRIBUTED_LABEL,
        None if imported.is_some() => IMPORTED_LABEL,
        None => RECHECK_LABEL,
    };
    Ok(ValidationItem {
        kind: "needs-validation",
        object: super::summary_with(r, o, import)?,
        label,
    })
}

impl Services<'_> {
    /// Validation work in scope (FR-OBJ-5c): objects with `needs_validation`
    /// set, except `cleaned` and `gone` ones, ordered by ID.
    ///
    /// # Errors
    /// Storage failure.
    pub fn validation_work(
        &self,
        caller: &Caller,
        scope: Scope,
    ) -> Result<Vec<ValidationItem>, BrotError> {
        store::read(self.store, |r| {
            let import = r.newest_action(crate::model::Action::Import)?;
            Self::scoped_objects(r, caller, scope)?
                .iter()
                .filter(|o| o.needs_validation && o.status.is_outstanding())
                .map(|o| validation_item_with(r, o, import.as_ref()))
                .collect()
        })
    }

    /// Scope hints for listings:
    /// - `unresolved-attribution` when an unattributed caller omits `--all`
    ///   and `--session` (never silently widens globally), or
    /// - one `fork-parent` hint per `forked_from` parent of the scoping session
    ///   counting outstanding objects in the parent's scope not in its own.
    ///
    /// # Errors
    /// Storage failure.
    pub fn scope_hints(&self, caller: &Caller, scope: Scope) -> Result<Vec<Hint>, BrotError> {
        store::read(self.store, |r| {
            let session = match Self::resolve_scope(r, caller, scope)? {
                CallerScope::UnresolvedAttribution => {
                    return Ok(vec![Hint::unresolved_attribution()]);
                }
                CallerScope::Session(s) => s,
                CallerScope::All | CallerScope::UnknownSession => return Ok(Vec::new()),
            };
            let own: BTreeSet<ObjectId> =
                r.related_objects(session)?.iter().map(|o| o.id).collect();
            // Every session in the walk, not only the scoping one: a fork
            // that was continued (`/clear`, resume) keeps its parent hint.
            let related = r.related_sessions(session)?;
            let mut parents: Vec<SessionLinkRow> = Vec::new();
            for s in &related {
                for l in outgoing(r, *s)? {
                    if l.kind == "forked_from"
                        && !related.contains(&l.dst)
                        && !parents.iter().any(|p| p.dst == l.dst)
                    {
                        parents.push(l);
                    }
                }
            }
            parents.sort_by_key(|l| l.dst);
            let mut hints = Vec::new();
            for l in parents {
                let n = r
                    .related_objects(l.dst)?
                    .iter()
                    .filter(|o| o.status.is_outstanding() && !own.contains(&o.id))
                    .count();
                if n == 0 {
                    continue;
                }
                let who = r
                    .session(l.dst)?
                    .map(|p| format!(" ({} {})", p.harness, short(&p.harness_session_id)))
                    .unwrap_or_default();
                hints.push(Hint {
                    kind: "fork-parent",
                    message: format!(
                        "{n} object{} in parent session {}{who}; use --session {}",
                        if n == 1 { "" } else { "s" },
                        l.dst,
                        l.dst
                    ),
                    session: Some(l.dst),
                    objects: Some(n),
                });
            }
            Ok(hints)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::context::SessionRef;
    use crate::fakes::{FakeFs, FakeGit, FixedClock};
    use crate::model::{Harness, Source, StartSource};
    use crate::ports::Ports;
    use crate::service::{BlockerSpec, HostFacts, ListQuery, RegisterRequest};
    use crate::store::InMemoryStore;
    use crate::types::{RawLocator, TypeRegistry, builtin_registry};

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

        fn sessions(&self, names: &[&str]) -> Vec<SessionId> {
            store::write(&self.store, |tx| {
                names
                    .iter()
                    .map(|n| {
                        tx.insert_session(&Harness::ClaudeCode.slug(), n, StartSource::Startup, "t")
                    })
                    .collect::<Result<Vec<_>, _>>()
            })
            .unwrap()
        }

        fn link(&self, src: SessionId, dst: SessionId, kind: &str, source: &str, rule: &str) {
            store::write(&self.store, |tx| {
                tx.insert_session_link(
                    &SessionLinkRow {
                        src,
                        dst,
                        kind: kind.to_owned(),
                        link_source: source.to_owned(),
                        rule: rule.to_owned(),
                    },
                    "t",
                )
            })
            .unwrap();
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

        fn list(&self, session: &str) -> Vec<(ObjectId, Option<String>)> {
            self.svc()
                .object_list(&agent(session), &ListQuery::default())
                .unwrap()
                .into_iter()
                .map(|o| (o.id, o.via_inferred_link))
                .collect()
        }
    }

    fn agent(session: &str) -> Caller {
        Caller {
            session: Some(SessionRef::from_harness(Harness::ClaudeCode, session)),
            source: Source::Agent,
        }
    }

    fn ids(v: &[(ObjectId, Option<String>)]) -> Vec<ObjectId> {
        v.iter().map(|x| x.0).collect()
    }

    /// The §7 worked example, built with an `inferred` continues link (as
    /// `/clear` gives, §10.3) to exercise the marker too.
    fn worked_example() -> (World, [SessionId; 4], [ObjectId; 3]) {
        let w = World::new();
        let s = w.sessions(&["A", "B-7f3e9a", "S", "F"]);
        let (a, b, sub, f) = (s[0], s[1], s[2], s[3]);
        w.link(b, a, "continues", "inferred", "same-process-clear");
        w.link(b, sub, "spawned", "hook", "payload.agent_id");
        w.link(f, b, "forked_from", "hook", "payload.parent_session_id");
        let o1 = w.register("A", "1");
        let o2 = w.register("S", "2");
        let o3 = w.register("F", "3");
        (w, [a, b, sub, f], [o1, o2, o3])
    }

    /// P03-TS01: default scopes {1}, {1,2}, {2}, {3} plus the hint.
    #[test]
    fn worked_example_scopes_and_fork_hint() {
        let (w, [_, b, ..], [o1, o2, o3]) = worked_example();
        assert_eq!(ids(&w.list("A")), vec![o1]);
        assert_eq!(ids(&w.list("B-7f3e9a")), vec![o1, o2]);
        assert_eq!(ids(&w.list("S")), vec![o2]);
        assert_eq!(ids(&w.list("F")), vec![o3]);

        let hints = w.svc().scope_hints(&agent("F"), Scope::Caller).unwrap();
        assert_eq!(
            hints,
            vec![Hint {
                kind: "fork-parent",
                message:
                    "2 objects in parent session ses_2 (claude-code B-7f…); use --session ses_2"
                        .to_owned(),
                session: Some(b),
                objects: Some(2),
            }]
        );
        for s in ["A", "B-7f3e9a", "S"] {
            assert!(
                w.svc()
                    .scope_hints(&agent(s), Scope::Caller)
                    .unwrap()
                    .is_empty(),
                "{s}"
            );
        }
        assert!(
            w.svc()
                .scope_hints(&agent("F"), Scope::All)
                .unwrap()
                .is_empty()
        );
    }

    /// D3: a fork continued by `/clear` (G continues F) keeps the hint;
    /// a parent reached twice counts once, and objects already in scope
    /// are not counted.
    #[test]
    fn a_continued_fork_keeps_the_hint() {
        let (w, [_, b, sub, f], [_, o2, _]) = worked_example();
        let g = w.sessions(&["G"])[0];
        w.link(g, f, "continues", "hook", "payload.source=clear");
        let hints = w.svc().scope_hints(&agent("G"), Scope::Caller).unwrap();
        assert_eq!(hints.len(), 1, "{hints:?}");
        assert_eq!((hints[0].session, hints[0].objects), (Some(b), Some(2)));
        // G also forked from B directly, and adopted obj_2: one hint, one
        // object left to count.
        w.link(g, b, "forked_from", "hook", "payload.parent_session_id");
        assert_eq!(
            w.svc().object_adopt(&agent("G"), o2).unwrap_err().code,
            crate::error::ErrorCode::TrustRefused
        );
        store::write(&w.store, |r| {
            r.set_session_liveness(sub, crate::model::Liveness::Ended, "t")
        })
        .unwrap();
        w.svc().object_adopt(&agent("G"), o2).unwrap();
        let hints = w.svc().scope_hints(&agent("G"), Scope::Caller).unwrap();
        assert_eq!(hints.len(), 1, "{hints:?}");
        assert_eq!((hints[0].session, hints[0].objects), (Some(b), Some(1)));
    }

    /// `blocker list --mine` uses the same walk.
    #[test]
    fn blocker_list_uses_the_walk() {
        let (w, _, [o1, o2, _]) = worked_example();
        for o in [o1, o2] {
            w.svc()
                .blocker_add(
                    &agent("S"),
                    o,
                    &BlockerSpec::Agent {
                        text: "wait".to_owned(),
                        reference: None,
                    },
                    Path::new("/w"),
                )
                .unwrap();
        }
        let objects = |s: &str| {
            w.svc()
                .blocker_list(&agent(s), Scope::Caller)
                .unwrap()
                .iter()
                .map(|b| b.object)
                .collect::<Vec<_>>()
        };
        assert_eq!(objects("B-7f3e9a"), vec![o1, o2]);
        assert_eq!(objects("A"), vec![o1]);
        assert!(objects("F").is_empty());
    }

    /// Objects reached only through the inferred `continues` link carry
    /// its rule; incidental actions (`object note`) must NOT silently upgrade
    /// an inferred-only object into strict ownership (Q3 / P36), while an
    /// explicit ownership action (`object adopt`) does clear the marker.
    #[test]
    fn inferred_only_objects_are_marked() {
        let (w, [a, ..], [o1, o2, _]) = worked_example();
        let rule = Some("same-process-clear".to_owned());
        assert_eq!(w.list("B-7f3e9a"), vec![(o1, rule.clone()), (o2, None)]);
        assert_eq!(
            w.list("A"),
            vec![(o1, None)],
            "A's own object is not marked"
        );
        w.svc().object_note(&agent("S"), o1, "seen from S").unwrap();
        assert_eq!(
            w.list("B-7f3e9a"),
            vec![(o1, rule), (o2, None)],
            "an incidental note must not upgrade an inferred-only link"
        );
        assert_eq!(
            w.svc().object_adopt(&agent("S"), o1).unwrap_err().code,
            crate::error::ErrorCode::TrustRefused
        );
        store::write(&w.store, |r| {
            r.set_session_liveness(a, crate::model::Liveness::Ended, "t")
        })
        .unwrap();
        w.svc().object_adopt(&agent("S"), o1).unwrap();
        assert_eq!(
            w.list("B-7f3e9a"),
            vec![(o1, None), (o2, None)],
            "an explicit adopt through a strict path unmarks it"
        );
    }

    /// FR-OBJ-13: a missing link means only the session's own objects.
    #[test]
    fn a_missing_link_falls_back_to_the_session_alone() {
        let w = World::new();
        w.sessions(&["old", "new"]);
        let o = w.register("old", "1");
        let n = w.register("new", "2");
        assert_eq!(ids(&w.list("new")), vec![n]);
        assert_eq!(ids(&w.list("old")), vec![o]);
        assert!(
            w.svc()
                .scope_hints(&agent("new"), Scope::Caller)
                .unwrap()
                .is_empty()
        );
    }

    /// FR-SES-5 over the D-21 scope.
    #[test]
    fn cleanup_state_covers_the_related_objects() {
        let (w, [a, b, sub, f], [o1, ..]) = worked_example();
        let state = |s| store::read(&w.store, |r| cleanup_state(r, s)).unwrap();
        assert_eq!(state(b), CleanupState::Outstanding);
        w.svc()
            .blocker_add(
                &agent("A"),
                o1,
                &BlockerSpec::Agent {
                    text: "wait".to_owned(),
                    reference: None,
                },
                Path::new("/w"),
            )
            .unwrap();
        assert_eq!(
            state(b),
            CleanupState::Blocked,
            "o1 reaches B through continues"
        );
        assert_eq!(state(sub), CleanupState::Outstanding);
        assert_eq!(state(f), CleanupState::Outstanding);
        let lonely = w.sessions(&["lonely"])[0];
        assert_eq!(state(lonely), CleanupState::Clean);
        assert_eq!(state(a), CleanupState::Blocked);
        let summary = w.svc().session_list().unwrap();
        assert_eq!(summary[1].cleanup, CleanupState::Blocked);
        assert_eq!(summary[4].cleanup, CleanupState::Clean);
    }

    #[test]
    fn short_ids_are_cut_to_four_characters() {
        assert_eq!(short("7f3e9a"), "7f3e…");
        assert_eq!(short("7f3e"), "7f3e");
    }

    fn caller_with(source: Source) -> Caller {
        Caller {
            session: None,
            source,
        }
    }

    fn register_as(w: &World, source: Source) -> ObjectId {
        w.svc()
            .register(
                &caller_with(source),
                &RegisterRequest {
                    type_key: "file".to_owned(),
                    raw: RawLocator::new("tmp/v.csv", "/w"),
                    origin: "test".to_owned(),
                    note: None,
                    blockers: Vec::new(),
                },
            )
            .unwrap()
            .object
            .id
    }

    fn labels(w: &World) -> Vec<&'static str> {
        w.svc()
            .validation_work(&caller_with(Source::Human), Scope::All)
            .unwrap()
            .iter()
            .map(|v| v.label)
            .collect()
    }

    #[test]
    fn validation_label_follows_the_newest_hook_or_unattributed_registration() {
        let w = World::new();
        register_as(&w, Source::Unattributed);
        assert_eq!(labels(&w), vec![UNATTRIBUTED_LABEL]);

        let w = World::new();
        register_as(&w, Source::Hook);
        assert_eq!(labels(&w), vec![VALIDATION_LABEL]);
        assert_eq!(VALIDATION_LABEL, "auto-detected; verify before cleanup");
    }

    #[test]
    fn human_object_revived_by_hook_keeps_hook_label() {
        let w = World::new();
        let id = register_as(&w, Source::Human);
        store::write(&w.store, |tx| {
            let o = crate::service::require_object(tx, id)?;
            tx.set_status(
                id,
                &crate::model::StatusUpdate {
                    status: Status::Gone,
                    reason: "seeded".to_owned(),
                    needs_validation: o.needs_validation,
                    checked_at: "2026-11-12T08:00:00.000Z".to_owned(),
                    now: "2026-11-12T08:00:00.000Z".to_owned(),
                    planes: crate::model::ObjectPlanes::for_initial_status(
                        Status::Gone,
                        "2026-11-12T08:00:00.000Z",
                    ),
                },
            )
        })
        .unwrap();
        register_as(&w, Source::Hook);
        assert_eq!(labels(&w), vec![VALIDATION_LABEL]);
    }

    /// Export `src` and load it into a new world.
    fn imported_from(src: &World) -> World {
        let dump = src.svc().db_export().unwrap();
        let w = World::new();
        w.svc()
            .db_import(&caller_with(Source::Human), &dump)
            .unwrap();
        w
    }

    /// Final review W1: an object whose low-trust registration came in
    /// with a real `db import` is labelled imported.
    #[test]
    fn an_object_registered_by_a_hook_elsewhere_and_imported_is_labelled_imported() {
        let mut src = World::new();
        src.store = InMemoryStore::with_machine_id("source-machine");
        register_as(&src, Source::Hook);
        let w = imported_from(&src);
        assert_eq!(labels(&w), vec![IMPORTED_LABEL]);
        assert_eq!(IMPORTED_LABEL, "imported; verify before cleanup");
    }

    /// Final review W1: a hook registration made here after the import is
    /// local, so it decides the label.
    #[test]
    fn a_local_hook_registration_after_an_import_is_labelled_auto_detected() {
        let mut src = World::new();
        src.store = InMemoryStore::with_machine_id("source-machine");
        register_as(&src, Source::Hook);
        let w = imported_from(&src);
        register_as(&w, Source::Hook);
        assert_eq!(labels(&w), vec![VALIDATION_LABEL]);
    }

    /// Final review W1: needing validation with no low-trust registration
    /// and no import (for example a human-registered object stored as
    /// gone that reappeared) never claims an import.
    #[test]
    fn needing_validation_with_no_low_trust_registration_and_no_import_says_recheck() {
        let w = World::new();
        let id = register_as(&w, Source::Human);
        store::write(&w.store, |tx| {
            let o = crate::service::require_object(tx, id)?;
            tx.set_status(
                id,
                &crate::model::StatusUpdate {
                    status: o.status,
                    reason: o.status_reason.clone(),
                    needs_validation: true,
                    checked_at: "2026-11-12T08:00:00.000Z".to_owned(),
                    now: "2026-11-12T08:00:00.000Z".to_owned(),
                    planes: o.planes.clone(),
                },
            )
        })
        .unwrap();
        assert_eq!(labels(&w), vec![RECHECK_LABEL]);
        assert_eq!(RECHECK_LABEL, "needs validation; verify before cleanup");
    }

    /// ADR-0001 §2.4 Step 3a.4: after Migration 16 moves a post-hold
    /// registration (`reg_2`, session 2) off `old_id` onto `new_id`, the
    /// immutable `action_log` on `old_id` still carries session 2's historical
    /// `register` (`detail.registration = "reg_2"`) and `note` actions. Both
    /// `object_owners` and `inferred_only` MUST attribute `old_id` strictly to
    /// session 1 (ignoring the moved `reg_2` action and not falling back to
    /// `note` actions) and attribute `new_id` strictly to session 2!
    #[test]
    fn step3a_moved_registration_action_does_not_leak_ownership_on_old_id() {
        let w = World::new();
        let (s1, s2, s_root, old_id, new_id) = store::write(&w.store, |tx| {
            let s1 = tx.insert_session(
                &Harness::ClaudeCode.slug(),
                "s1",
                crate::model::StartSource::Startup,
                "2026-12-01T00:00:00.000Z",
            )?;
            let s2 = tx.insert_session(
                &Harness::Codex.slug(),
                "s2",
                crate::model::StartSource::Startup,
                "2026-12-02T00:00:00.000Z",
            )?;
            let s_root = tx.insert_session(
                &Harness::ClaudeCode.slug(),
                "s-root",
                crate::model::StartSource::Startup,
                "2026-12-03T00:00:00.000Z",
            )?;
            // s_root -> s1 is inferred ("clear-cwd"), s_root -> s2 is verified ("continues").
            tx.insert_session_link(
                &crate::model::SessionLinkRow {
                    src: s_root,
                    dst: s1,
                    kind: "continues".to_owned(),
                    link_source: "inferred".to_owned(),
                    rule: "clear-cwd".to_owned(),
                },
                "2026-12-03T00:00:00.000Z",
            )?;
            tx.insert_session_link(
                &crate::model::SessionLinkRow {
                    src: s_root,
                    dst: s2,
                    kind: "continues".to_owned(),
                    link_source: "hook".to_owned(),
                    rule: "hook-continues".to_owned(),
                },
                "2026-12-03T00:00:00.000Z",
            )?;
            let old_id = tx.insert_object(&crate::model::NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/w/split".to_owned(),
                locator_json: "{\"path\":\"/w/split\"}".to_owned(),
                status: Status::Quarantined,
                needs_validation: false,
                status_reason: "quarantined".to_owned(),
                now: "2026-12-01T00:00:00.000Z".to_owned(),
                planes: crate::model::ObjectPlanes::for_initial_status(
                    Status::Quarantined,
                    "2026-12-01T00:00:00.000Z",
                ),
            })?;
            let new_id = tx.insert_object(&crate::model::NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/w/split".to_owned(),
                locator_json: "{\"path\":\"/w/split\"}".to_owned(),
                status: Status::Active,
                needs_validation: false,
                status_reason: "recreated".to_owned(),
                now: "2026-12-02T00:00:00.000Z".to_owned(),
                planes: crate::model::ObjectPlanes::ephemeral_unknown(),
            })?;
            let reg1 = tx.insert_registration(
                old_id,
                Some(s1),
                Source::Agent,
                "argv:pre",
                "2026-12-01T00:00:00.000Z",
            )?;
            // Post-hold reg2 now lives on `new_id`, while `old_id`'s append-only
            // action_log still has s2's original Register(reg2) and Note actions.
            let reg2 = tx.insert_registration(
                new_id,
                Some(s2),
                Source::Agent,
                "argv:post",
                "2026-12-02T00:00:00.000Z",
            )?;
            let mid = tx.machine_id()?;
            let mut push_act = |oid: ObjectId, sid: SessionId, action: Action, detail: String| {
                tx.append_action(&crate::model::ActionRow {
                    id: None,
                    ts: "2026-12-02T00:00:00.000Z".to_owned(),
                    action,
                    object_id: Some(oid),
                    session_id: Some(sid),
                    harness: Some(Harness::ClaudeCode.slug()),
                    trust: Source::Agent,
                    hostname: "h".to_owned(),
                    machine_id: mid.clone(),
                    os_user: "u".to_owned(),
                    brot_version: "0.12.0".to_owned(),
                    detail,
                })
            };
            push_act(
                old_id,
                s1,
                Action::Register,
                format!("{{\"registration\":\"{reg1}\"}}"),
            )?;
            push_act(
                old_id,
                s2,
                Action::Register,
                format!("{{\"registration\":\"{reg2}\"}}"),
            )?;
            push_act(old_id, s2, Action::Note, "{}".to_owned())?;
            push_act(
                new_id,
                s2,
                Action::Register,
                format!("{{\"registration\":\"{reg2}\"}}"),
            )?;
            Ok((s1, s2, s_root, old_id, new_id))
        })
        .unwrap();

        let (old_owners, new_owners, inferred) = store::read(&w.store, |r| {
            Ok((
                object_owners(r, old_id)?,
                object_owners(r, new_id)?,
                inferred_only(r, s_root)?,
            ))
        })
        .unwrap();
        assert_eq!(
            old_owners,
            BTreeSet::from([s1]),
            "old_id owned strictly by s1"
        );
        assert_eq!(
            new_owners,
            BTreeSet::from([s2]),
            "new_id owned strictly by s2"
        );
        // Because old_id is owned ONLY by s1 (reached via inferred link) and
        // NOT by s2 (reached via strict link), `inferred_only` MUST mark old_id
        // as inferred ("clear-cwd") and leave new_id unmarked!
        assert_eq!(
            inferred.get(&old_id).map(String::as_str),
            Some("clear-cwd"),
            "old_id must remain marked inferred-only, not unmarked by moved s2 action: {inferred:?}"
        );
        assert!(
            !inferred.contains_key(&new_id),
            "new_id is strictly owned by s2 and must not be marked inferred: {inferred:?}"
        );
    }
}
