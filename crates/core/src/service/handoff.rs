//! Local, cooperative handoffs. A worker can always leave evidence without
//! assuming ownership. Only a fresh, tightly scoped Git cleanup can use a
//! claim. No event changes a registration, blocker, pin or validation state.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::liveness::SessionChecks;
use super::{Services, not_found, refuse_cleaning, require_object, scope, usage};
use crate::config::Ownership;
use crate::context::Caller;
use crate::error::{BrotError, ErrorCode};
use crate::model::{Action, ActionId, Liveness, ObjectId, ObjectRow, SessionId, Source, Status};
use crate::store::{self, StoreRead};
use crate::types::display_locator;

const KIND: &str = "handoff-v1";
const STRICT_REASON: &str = "strict ownership leaves cleanup to the owner";

/// v16 treats a note with an action-log session ID as an ownership edge.
/// The structured payload records the real actor even on older clients.
/// The free text of `object note` is stored separately and never accepted.
pub(super) fn reporter(action: Action, detail: &Value) -> Option<SessionId> {
    if action == Action::Note && detail["kind"] == KIND {
        return detail["actor"].as_str()?.parse().ok();
    }
    None
}

/// What the session is reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Operation {
    /// The session has finished using the object. This grants no rights.
    Complete,
    /// The session has finished its task and is volunteering for cleanup.
    Claim,
    /// The original owner names a worker.
    Assign,
    /// The original owner withdraws a delegation or blocks self-assignment.
    Revoke,
}

/// One atomic request over an explicit set of objects.
pub struct Request<'a> {
    /// Event to append.
    pub op: Operation,
    /// Selected objects.
    pub ids: &'a [ObjectId],
    /// Recipient of an assignment, local to this database.
    pub to: Option<SessionId>,
    /// Why the session is reporting or accepting responsibility.
    pub reason: &'a str,
    /// Supporting information, such as a verified pull request URL.
    pub evidence: Option<&'a str>,
    /// Full Git commit ID that cleanup must independently verify.
    pub head: Option<&'a str>,
}

/// Payload of a structured note. Free-form `object note` text is never parsed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    kind: String,
    /// Recorded action. A denied cleanup request still records completion.
    pub op: Operation,
    /// Human-readable explanation supplied by the session.
    pub reason: String,
    /// Reported evidence. Brot verifies Git facts independently at cleanup.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// Full claimed tip, if supplied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// Local session ID of the assigned worker.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// Why the caller's offer to clean was recorded as completion only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deferred: Option<String>,
    /// Identity at the time of reporting.
    pub lifetime: i64,
    principal: Option<String>,
    locator: String,
    object_type: String,
    owners: Vec<String>,
}

/// Durable receipt from the append-only action log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Receipt {
    /// Stable action ID. Retries of the same report return this ID.
    pub id: ActionId,
    /// Session that actually wrote this entry.
    pub actor: SessionId,
    /// Recorded time, in UTC.
    pub ts: String,
    /// Whether the agent asserted an explicit user instruction.
    pub user_directed: bool,
    /// False for imported entries and previous object lifetimes.
    pub current_lifetime: bool,
    /// Whether the object's registration and adoption history is unchanged.
    pub current_registration: bool,
    /// Reported facts.
    #[serde(flatten)]
    pub event: Event,
}

/// Ownership discovery and history for a single object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct History {
    /// Exact local ID.
    pub id: ObjectId,
    /// Current registry state, independent of what a worker reported.
    pub status: Status,
    /// Human-readable locator.
    pub locator: String,
    /// Direct registration and adoption owners, irrespective of visibility.
    pub owners: BTreeSet<SessionId>,
    /// Resolved caller, if registered.
    pub caller: Option<SessionId>,
    /// The calling session registered, adopted, or verifiably continues an owner.
    pub owned: bool,
    /// Sole owner eligible to delegate after checking continuations and adoptions.
    pub principal: Option<SessionId>,
    /// Whether the current caller represents this principal.
    pub can_delegate: bool,
    /// Historical entries in append order.
    pub receipts: Vec<Receipt>,
    /// Receipt a worker may use for a targeted preview, subject to live checks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate: Option<ActionId>,
    /// Newly written or replayed action on a mutation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded: Option<ActionId>,
}

/// A reference to a particular claim, bound into the approved plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Binding {
    /// Receipt.
    pub claim: ActionId,
    /// Session taking responsibility.
    pub worker: SessionId,
    /// Owner represented at the time of approval.
    pub owner: SessionId,
    /// Generation.
    pub lifetime: i64,
    /// Modification counter before claiming.
    pub revision: i64,
    /// Expected Git commit ID.
    pub head: String,
    /// Policy in force during preview.
    pub ownership: Ownership,
}

pub(super) fn read_receipts(r: &dyn StoreRead, row: &ObjectRow) -> Result<Vec<Receipt>, BrotError> {
    let actions = r.actions(Some(row.id))?;
    if !actions
        .iter()
        .any(|a| a.action == Action::Note && a.detail.contains(KIND))
    {
        return Ok(Vec::new());
    }
    let import = r.newest_action(Action::Import)?.and_then(|a| a.id);
    let machine = r.machine_id()?;
    // A restore can reuse a locator and lifetime. Registration, adoption
    // and restore invalidate authority. A note or refresh only invalidates
    // the *preview*, which is bound to the live revision instead.
    let restored = actions
        .iter()
        .rev()
        .find(|a| a.action == Action::Restore)
        .and_then(|a| a.id);
    let registration = actions
        .iter()
        .rev()
        .find(|a| matches!(a.action, Action::Register | Action::Adopt))
        .and_then(|a| a.id);
    let mut receipts = Vec::new();
    for a in actions.into_iter().filter(|a| a.action == Action::Note) {
        let (Some(id), Ok(detail)) = (a.id, serde_json::from_str::<Value>(&a.detail)) else {
            continue;
        };
        let Some(actor) = reporter(a.action, &detail) else {
            continue;
        };
        let Ok(event) = serde_json::from_value::<Event>(detail) else {
            continue;
        };
        let current_lifetime = Some(id) > import.max(restored)
            && a.machine_id == machine
            && event.lifetime == row.lifetime
            && event.locator == row.locator_key
            && event.object_type == row.type_key;
        receipts.push(Receipt {
            id,
            actor,
            ts: a.ts,
            user_directed: a.trust == Source::AgentRequested,
            current_lifetime,
            current_registration: current_lifetime && Some(id) > registration,
            event,
        });
    }
    Ok(receipts)
}

fn assignment(receipts: &[Receipt], owner: SessionId) -> Option<&Receipt> {
    receipts
        .iter()
        .rev()
        .find(|a| {
            a.current_lifetime
                && a.event.principal.as_deref() == Some(&owner.to_string())
                && matches!(a.event.op, Operation::Assign | Operation::Revoke)
        })
        .filter(|a| a.current_registration || a.event.op == Operation::Revoke)
}

fn reason_to_defer(
    policy: Ownership,
    receipts: &[Receipt],
    owner: SessionId,
    worker: SessionId,
    directed: bool,
) -> Option<&'static str> {
    if policy == Ownership::Strict {
        return Some(STRICT_REASON);
    }
    if let Some(a) = assignment(receipts, owner) {
        if a.event.op == Operation::Revoke {
            return Some("owner revoked cleanup, a new assignment is required");
        }
        if a.event.to.as_deref() != Some(&worker.to_string()) {
            return Some("owner assigned another worker");
        }
    } else if policy == Ownership::Balanced && !directed {
        return Some("balanced ownership needs an assignment or an explicit user instruction");
    }
    None
}

/// Only a recorded adoption lets us discount a presumed-dead co-owner.
/// A returning owner, including a live continuation, prevents delegation.
fn principal(
    r: &dyn StoreRead,
    current: &scope::OwnershipHistory,
    observed: &SessionChecks,
) -> Result<Option<SessionId>, BrotError> {
    let owners = &current.owners;
    if owners.len() < 2 {
        return Ok(owners.first().copied());
    }
    // A verified successor that adopted the object represents its
    // predecessor, even if the predecessor missed its end hook. Distinct
    // live successors are still separate owners. Cycles grant no authority.
    let mut represented = BTreeSet::new();
    let mut retired = BTreeSet::new();
    for &sid in owners {
        let Some(session) = r.session(sid)? else {
            return Ok(None);
        };
        let mut chain = scope::verified_continuations(r, sid)?;
        chain.remove(&sid);
        let state = observed.state(&session);
        if state != Liveness::Active {
            // A stale continuation cannot speak for a predecessor that
            // has resumed. Absent adoption, keep unrelated co-owners.
            if state == Liveness::Ended || current.adopted || !chain.is_disjoint(owners) {
                retired.insert(sid);
            }
            continue;
        }
        represented.extend(chain);
    }
    let mut owner = None;
    for &sid in owners.difference(&represented) {
        if retired.contains(&sid) {
            let mut continued = false;
            for successor in scope::verified_successors(r, BTreeSet::from([sid]))? {
                // Count a successor who has since adopted this object
                // through its own registration, never a second time here.
                if !owners.contains(&successor)
                    && r.session(successor)?
                        .is_none_or(|s| observed.state(&s) == Liveness::Active)
                {
                    continued = true;
                    break;
                }
            }
            if !continued {
                continue;
            }
        }
        if owner.replace(sid).is_some() {
            return Ok(None);
        }
    }
    Ok(owner)
}

/// Only the latest claim can be used. Completion by that same worker spends
/// it. A second worker reporting completion cannot cancel the first worker.
fn current_claim(row: &ObjectRow, state: &History, policy: Ownership) -> Option<Binding> {
    let owner = state.principal?;
    let receipts = &state.receipts;
    let claim = receipts
        .iter()
        .rev()
        .find(|a| a.current_registration && a.event.op == Operation::Claim)?;
    let worker = claim.actor;
    let event = &claim.event;
    if worker == owner
        || event.principal.as_deref() != Some(&owner.to_string())
        || !event
            .owners
            .iter()
            .cloned()
            .eq(state.owners.iter().map(ToString::to_string))
        || !matches!(
            row.status,
            Status::Active | Status::Ready | Status::Cleaning
        )
        || receipts
            .iter()
            .rev()
            .take_while(|a| a.id > claim.id)
            .any(|a| {
                a.current_lifetime
                    && (a.actor == worker
                        || (a.event.principal == event.principal
                            && matches!(a.event.op, Operation::Assign | Operation::Revoke)))
            })
        || reason_to_defer(policy, receipts, owner, worker, claim.user_directed).is_some()
    {
        return None;
    }
    Some(Binding {
        claim: claim.id,
        worker,
        owner,
        lifetime: row.lifetime,
        revision: row
            .revision
            .checked_sub(i64::from(row.status == Status::Cleaning))?,
        head: event.head.clone()?,
        ownership: policy,
    })
}

pub(super) fn binding(
    r: &dyn StoreRead,
    row: &ObjectRow,
    caller: &Caller,
    policy: Ownership,
    observed: &SessionChecks,
) -> Result<Option<Binding>, BrotError> {
    if policy == Ownership::Strict
        || !matches!(row.type_key.as_str(), "worktree" | "branch")
        || !matches!(caller.source, Source::Agent | Source::AgentRequested)
    {
        return Ok(None);
    }
    let Some(worker) = scope::caller_session(r, caller)? else {
        return Ok(None);
    };
    let chain = scope::verified_continuations(r, worker)?;
    let state = history(r, row, Some(worker), &chain, policy, observed)?;
    Ok(current_claim(row, &state, policy)
        .filter(|b| b.worker == worker && state.candidate == Some(b.claim)))
}

fn history(
    r: &dyn StoreRead,
    row: &ObjectRow,
    caller: Option<SessionId>,
    chain: &BTreeSet<SessionId>,
    policy: Ownership,
    observed: &SessionChecks,
) -> Result<History, BrotError> {
    let current = scope::ownership(r, row.id)?;
    let principal = principal(r, &current, observed)?;
    let owners = current.owners;
    let mut state = History {
        id: row.id,
        status: row.status,
        locator: display_locator(&row.locator_key).to_owned(),
        owned: !chain.is_disjoint(&owners),
        can_delegate: row.is_live_locator()
            && row.status != Status::Cleaning
            && principal.is_some_and(|id| chain.contains(&id))
            && match caller {
                Some(id) => r
                    .session(id)?
                    .is_some_and(|s| s.liveness != Liveness::Ended),
                None => false,
            },
        principal,
        owners,
        caller,
        receipts: read_receipts(r, row)?,
        candidate: None,
        recorded: None,
    };
    if let Some(b) = current_claim(row, &state, policy)
        && r.session(b.worker)?.is_some_and(|s| {
            // A returning worker can preview before its first write revives
            // the session. An inactive claimant cannot strand a replacement.
            observed.state(&s) == Liveness::Active
                || (s.liveness == Liveness::PresumedDead && Some(b.worker) == caller)
        })
    {
        state.candidate = Some(b.claim);
    }
    Ok(state)
}

impl Request<'_> {
    fn validate(&self) -> Result<(), BrotError> {
        if self.ids.is_empty() {
            return Err(usage("select at least one object for a handoff"));
        }
        for text in [Some(self.reason), self.evidence].into_iter().flatten() {
            if text.trim().is_empty() || text.len() > 4096 || text.chars().any(char::is_control) {
                return Err(usage(
                    "provide a non-empty, single-line reason and evidence of at most 4096 bytes each",
                ));
            }
        }
        if (self.op == Operation::Assign) != self.to.is_some() {
            return Err(usage("only 'handoff assign' takes a required --to ses_<n>"));
        }
        if self.op == Operation::Claim {
            if self.evidence.is_none()
                || !self.head.is_some_and(|h| {
                    matches!(h.len(), 40 | 64)
                        && h.bytes().all(|b| b.is_ascii_hexdigit())
                        && h.bytes().any(|b| b != b'0')
                })
            {
                return Err(usage(
                    "a claim needs --evidence and --head with the full Git commit ID",
                ));
            }
        } else if self.head.is_some() {
            return Err(usage("only 'handoff claim' takes --head"));
        }
        Ok(())
    }

    fn event(
        &self,
        row: &ObjectRow,
        state: &History,
        actor: SessionId,
        directed: bool,
        policy: Ownership,
    ) -> Result<Event, BrotError> {
        if matches!(self.op, Operation::Assign | Operation::Revoke)
            && (!state.can_delegate || !row.is_live_locator())
        {
            return Err(BrotError::new(
                ErrorCode::TrustRefused,
                format!(
                    "only the sole owner of a live object may assign or revoke cleanup for {}",
                    row.id
                ),
            ));
        }
        let blocker_hint;
        let deferred = if self.op == Operation::Claim {
            if policy == Ownership::Strict {
                Some(STRICT_REASON)
            } else if !matches!(row.type_key.as_str(), "worktree" | "branch") {
                Some("only Git worktrees and branches support handoff cleanup")
            } else if row.status == Status::Blocked {
                blocker_hint = format!(
                    "Blocked. If a checked condition is now satisfied, run 'brot blocker evaluate --object {}' and claim again. Leave other holds in place.",
                    row.id
                );
                Some(blocker_hint.as_str())
            } else if !matches!(row.status, Status::Active | Status::Ready) {
                Some("cleanup requires an active or ready object with no blockers")
            } else if let Some(owner) = state.principal {
                if state.owned {
                    Some("you already own this object")
                } else if state.candidate.is_some_and(|id| {
                    state
                        .receipts
                        .iter()
                        .any(|a| a.id == id && a.actor != actor)
                }) {
                    Some("another worker has claimed cleanup")
                } else {
                    reason_to_defer(policy, &state.receipts, owner, actor, directed)
                }
            } else {
                Some("cleanup requires a single owner")
            }
        } else {
            None
        };
        Ok(Event {
            kind: KIND.to_owned(),
            op: if deferred.is_some() {
                Operation::Complete
            } else {
                self.op
            },
            reason: self.reason.trim().to_owned(),
            evidence: self.evidence.map(|s| s.trim().to_owned()),
            head: self.head.map(str::to_ascii_lowercase),
            to: self.to.map(|s| s.to_string()),
            deferred: deferred.map(str::to_owned),
            lifetime: row.lifetime,
            principal: state.principal.map(|s| s.to_string()),
            locator: row.locator_key.clone(),
            object_type: row.type_key.clone(),
            owners: state.owners.iter().map(ToString::to_string).collect(),
        })
    }
}

impl Services<'_> {
    /// Read exact targets, or discover the caller's objects and handoffs.
    /// A human without a session can see all objects.
    ///
    /// # Errors
    /// An explicit ID was not found, or the store failed.
    pub fn handoff_list(
        &self,
        caller: &Caller,
        ids: &[ObjectId],
        policy: Ownership,
    ) -> Result<Vec<History>, BrotError> {
        self.handoff_list_checked(caller, ids, policy, None)
    }

    /// As [`Self::handoff_list`], with a fresh check of previously adopted objects.
    ///
    /// # Errors
    /// As for [`Self::handoff_list`].
    pub fn handoff_list_checked(
        &self,
        caller: &Caller,
        ids: &[ObjectId],
        policy: Ownership,
        probe: Option<crate::service::RecoveryProbe<'_>>,
    ) -> Result<Vec<History>, BrotError> {
        // First select visible objects without probing unrelated sessions.
        // Most calls involve no competing owners and need one read only.
        let rows = self.handoff_list_at(caller, ids, policy, &SessionChecks::default())?;
        let candidates: Vec<_> = rows
            .iter()
            .filter(|h| h.owners.len() > 1 && h.status.is_outstanding())
            .map(|h| h.id)
            .collect();
        if candidates.is_empty() {
            return Ok(rows);
        }
        let observed = self.probe_owners(caller, probe, &candidates)?;
        if observed.is_empty() {
            return Ok(rows);
        }
        self.handoff_list_at(caller, ids, policy, &observed)
    }

    fn handoff_list_at(
        &self,
        caller: &Caller,
        ids: &[ObjectId],
        policy: Ownership,
        observed: &SessionChecks,
    ) -> Result<Vec<History>, BrotError> {
        store::read(self.store, |r| {
            let sid = scope::caller_session(r, caller)?;
            let chain = sid
                .map(|s| scope::verified_continuations(r, s))
                .transpose()?
                .unwrap_or_default();
            if !ids.is_empty() {
                return ids
                    .iter()
                    .map(|&id| history(r, &require_object(r, id)?, sid, &chain, policy, observed))
                    .collect();
            }
            if sid.is_none() && caller.source != Source::Human {
                return Ok(Vec::new());
            }
            let mut out = Vec::new();
            let target = sid.map(|s| s.to_string());
            for row in r.objects(None)? {
                let h = history(r, &row, sid, &chain, policy, observed)?;
                let involved = h
                    .receipts
                    .iter()
                    .any(|a| Some(a.actor) == sid || a.event.to == target);
                // After a retrospective handoff the owner may never
                // have authored an event. Keep that owner's evidence
                // discoverable after cleanup, without listing unrelated
                // closed objects or adding them to ordinary sweep scope.
                if involved
                    || ((h.owned || caller.source == Source::Human)
                        && (row.status.is_outstanding() || !h.receipts.is_empty()))
                {
                    out.push(h);
                }
            }
            Ok(out)
        })
    }

    /// Append one non-scoping receipt per distinct selected object, atomically.
    /// The worker does not need a prior session-start hook or a registration.
    ///
    /// # Errors
    /// Bad input, missing session or object, a concurrent cleanup, conflicting
    /// assignment, or storage failure. A policy deferral records completion.
    pub fn handoff(
        &self,
        caller: &Caller,
        req: &Request<'_>,
        policy: Ownership,
    ) -> Result<Vec<History>, BrotError> {
        self.handoff_checked(caller, req, policy, None)
    }

    /// As [`Self::handoff`], checking for an interrupted prior claimant.
    /// Reporting completion needs no probes.
    ///
    /// # Errors
    /// As for [`Self::handoff`]. Inconclusive checks preserve active claims.
    pub fn handoff_checked(
        &self,
        caller: &Caller,
        req: &Request<'_>,
        policy: Ownership,
        probe: Option<super::RecoveryProbe<'_>>,
    ) -> Result<Vec<History>, BrotError> {
        req.validate()?;
        if !matches!(caller.source, Source::Agent | Source::AgentRequested)
            || caller.session.is_none()
        {
            return Err(BrotError::new(
                ErrorCode::TrustRefused,
                "a handoff needs the reporting session's identity",
            )
            .with_hint("use the current harness session or its own BROT_SESSION"));
        }
        let observed = if req.op == Operation::Complete
            || (req.op == Operation::Claim && policy == Ownership::Strict)
        {
            SessionChecks::default()
        } else {
            self.probe_sessions(caller, probe, |r| {
                let mut subjects = scope::recovery_subjects(r, req.ids.iter().copied())?;
                if req.op != Operation::Claim {
                    return Ok(subjects);
                }
                for &id in req.ids {
                    if let Some(a) = read_receipts(r, &require_object(r, id)?)?
                        .iter()
                        .rev()
                        .find(|a| a.current_registration && a.event.op == Operation::Claim)
                    {
                        subjects.insert(a.actor);
                    }
                }
                Ok(subjects)
            })?
        };
        let now = self.now();
        store::write(self.store, |tx| {
            let actor = self.actor(tx, caller, &now)?;
            let sid = actor
                .session_id()
                .ok_or_else(|| usage("a handoff needs a calling session"))?;
            if tx
                .session(sid)?
                .is_none_or(|s| s.liveness != Liveness::Active)
            {
                return Err(BrotError::new(
                    ErrorCode::TrustRefused,
                    "an ended session cannot report a handoff",
                ));
            }
            if let Some(to) = req.to {
                let recipient = tx
                    .session(to)?
                    .ok_or_else(|| not_found(format!("session {to}")))?;
                if to == sid || recipient.liveness == Liveness::Ended {
                    return Err(usage("assign cleanup to a different, non-ended session"));
                }
            }
            let directed = actor.source == Source::AgentRequested;
            let chain = scope::verified_continuations(tx, sid)?;
            let mut seen = BTreeSet::new();
            let mut out = Vec::new();
            for &id in req.ids {
                if !seen.insert(id) {
                    continue;
                }
                let row = require_object(tx, id)?;
                refuse_cleaning(row.status, "record a handoff for", id)?;
                let mut state = history(tx, &row, Some(sid), &chain, policy, &observed)?;
                let event = req.event(&row, &state, sid, directed, policy)?;
                // A verified continuation can supersede the owner's last
                // decision. Deduplicate decisions against the entire owner
                // chain, but worker reports against that worker alone.
                let prior = if matches!(event.op, Operation::Assign | Operation::Revoke) {
                    state
                        .principal
                        .and_then(|owner| assignment(&state.receipts, owner))
                } else {
                    state
                        .receipts
                        .iter()
                        .rev()
                        .find(|a| a.actor == sid && a.current_registration)
                }
                .filter(|a| {
                    a.actor == sid
                        // A new assignment needs a fresh completion even
                        // when the worker repeats the same reason.
                        && (event.op != Operation::Complete
                            || !state.receipts.iter().any(|decision| {
                                decision.current_registration && decision.id > a.id &&
                                matches!(decision.event.op, Operation::Assign | Operation::Revoke)
                            }))
                        && a.event == event
                        && a.user_directed == directed
                        && (event.op != Operation::Claim || state.candidate == Some(a.id))
                });
                let receipt = if let Some(a) = prior {
                    a.id
                } else {
                    let mut detail = json!(event);
                    detail["actor"] = json!(sid);
                    let key = self.log(tx, &actor, Action::Note, Some(id), &detail, &now)?;
                    state.receipts.push(Receipt {
                        id: key,
                        actor: sid,
                        ts: now.clone(),
                        event,
                        user_directed: directed,
                        current_lifetime: true,
                        current_registration: true,
                    });
                    key
                };
                state.candidate = current_claim(&row, &state, policy)
                    .filter(|b| b.worker == sid || state.candidate == Some(b.claim))
                    .map(|b| b.claim);
                state.recorded = Some(receipt);
                out.push(state);
            }
            Ok(out)
        })
    }
}
