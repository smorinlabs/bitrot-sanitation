//! Read authoritative object receipts. No command, hook or network ports
//! are used to produce evidence. The completion receipt is the entire effect.
use super::{
    Delivery, Runner, Services, State, Trigger, Watch, changed, invalid, not_found, request,
};
use crate::BrotError;
use crate::model::{Action, ActionRow, BlockerId, BlockerRow, BlockerState, ObjectId, ObjectRow};
use crate::model::{ActionId, SessionId};
use crate::service::handoff::{Operation, read_receipts};
use crate::service::require_object;
use crate::store::{self, StoreRead};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// One event source for a record-only watch.
#[derive(Clone, Copy, Serialize)]
pub enum Lifecycle<'a> {
    PrMerged(ObjectId, &'a str),
    BlockerCleared(BlockerId),
    HandoffCompleted(ObjectId, SessionId),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Binding {
    pub object: String,
    lifetime: i64,
    identity: String,
    after: i64,
    import: Option<i64>,
    #[serde(flatten)]
    subject: Subject,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "kebab-case")]
enum Subject {
    PrMerged {
        url: String,
        head: String,
        armed: i64,
    },
    HandoffCompleted {
        worker: String,
        started: String,
        assignment: String,
    },
    BlockerCleared {
        blocker: String,
        definition: String,
    },
}

pub(super) struct Observation {
    pub reason: String,
    receipt: Option<Value>,
}

impl Observation {
    fn waiting(reason: String) -> Self {
        Self {
            reason,
            receipt: None,
        }
    }
    fn matched(reason: String, mut detail: Value, action: &ActionRow) -> Result<Self, BrotError> {
        detail["receipt"] = json!(action.id.ok_or_else(|| changed("missing receipt ID"))?);
        detail["recorded_at"] = json!(action.ts);
        detail["object"] = json!(action.object_id);
        Ok(Self {
            reason,
            receipt: Some(detail),
        })
    }
}

fn identity(runner: &Runner<'_>, row: &ObjectRow) -> String {
    request::digest(
        runner,
        &json!([row.type_key, row.locator_key, row.created_at]),
    )
}
fn definition(runner: &Runner<'_>, b: &BlockerRow) -> String {
    request::digest(
        runner,
        &json!([
            b.id,
            b.object_id,
            b.created_at,
            b.kind,
            b.condition,
            b.reference,
            b.text
        ]),
    )
}
fn last_import(r: &dyn StoreRead) -> Result<Option<i64>, BrotError> {
    Ok(r.newest_action(Action::Import)?
        .and_then(|a| a.id)
        .map(|id| id.0))
}
fn blocker(r: &dyn StoreRead, id: BlockerId) -> Result<BlockerRow, BrotError> {
    r.blocker(id)?.ok_or_else(|| not_found(id))
}

struct Assignment {
    id: ActionId,
    started: String,
    completion: Option<ActionId>,
}

fn assignment(
    r: &dyn StoreRead,
    row: &ObjectRow,
    worker: SessionId,
) -> Result<Assignment, BrotError> {
    let session = r.session(worker)?.ok_or_else(|| not_found(worker))?;
    let receipts = read_receipts(r, row)?;
    let current = receipts
        .iter()
        .rev()
        .find(|a| {
            a.current_registration && matches!(a.event.op, Operation::Assign | Operation::Revoke)
        })
        .filter(|a| {
            a.event.op == Operation::Assign && a.event.to.as_deref() == Some(&worker.to_string())
        })
        .ok_or_else(|| changed(format!("{} has no current assignment to {worker}", row.id)))?;
    let completion = receipts
        .iter()
        .find(|a| {
            a.current_registration
                && a.id > current.id
                && a.actor == worker
                && a.event.op == Operation::Complete
        })
        .map(|a| a.id);
    Ok(Assignment {
        id: current.id,
        started: session.started_at,
        completion,
    })
}

impl Lifecycle<'_> {
    pub(super) fn bind(
        self,
        r: &dyn StoreRead,
        runner: &Runner<'_>,
        armed: jiff::Timestamp,
    ) -> Result<Binding, BrotError> {
        let (row, subject) = match self {
            Self::PrMerged(id, head) => {
                let row = require_object(r, id)?;
                if !matches!(head.len(), 40 | 64)
                    || !head.bytes().all(|b| b.is_ascii_hexdigit())
                    || head.bytes().all(|b| b == b'0')
                {
                    return Err(super::usage("--head needs the full reviewed commit ID"));
                }
                let url = pr_url(&row)?;
                (
                    row,
                    Subject::PrMerged {
                        url,
                        head: head.to_ascii_lowercase(),
                        armed: armed.as_second(),
                    },
                )
            }
            Self::HandoffCompleted(id, worker) => {
                let row = require_object(r, id)?;
                let current = assignment(r, &row, worker)?;
                if current.completion.is_some() {
                    return Err(changed(
                        "worker already reported completion for this assignment",
                    ));
                }
                (
                    row,
                    Subject::HandoffCompleted {
                        worker: worker.to_string(),
                        started: current.started,
                        assignment: current.id.to_string(),
                    },
                )
            }
            Self::BlockerCleared(id) => {
                let b = blocker(r, id)?;
                if b.state != BlockerState::Open {
                    return Err(changed(format!("{id} is not open")));
                }
                (
                    require_object(r, b.object_id)?,
                    Subject::BlockerCleared {
                        blocker: id.to_string(),
                        definition: definition(runner, &b),
                    },
                )
            }
        };
        if !row.is_live_locator() || row.needs_validation {
            return Err(changed("expected a validated live object"));
        }
        let after = r
            .actions(Some(row.id))?
            .last()
            .and_then(|a| a.id)
            .ok_or_else(|| changed("missing object history"))?;
        Ok(Binding {
            object: row.id.to_string(),
            lifetime: row.lifetime,
            identity: identity(runner, &row),
            after: after.0,
            import: last_import(r)?,
            subject,
        })
    }
}

fn pr_url(row: &ObjectRow) -> Result<String, BrotError> {
    if row.type_key != "pr" {
        return Err(super::usage("--pr-merged needs a registered pull request"));
    }
    let locator: Value = serde_json::from_str(&row.locator_json).map_err(invalid)?;
    crate::types::canonical_pr_url(
        locator["url"]
            .as_str()
            .ok_or_else(|| changed("PR URL missing"))?,
    )
}

fn observe_pr(
    row: &ObjectRow,
    newer: &[ActionRow],
    lifetime: i64,
    url: &str,
    head: &str,
    armed: i64,
    now: i64,
) -> Result<Observation, BrotError> {
    if row.needs_validation
        || pr_url(row)? != url
        || row.lifetime.checked_sub(lifetime) != Some(i64::from(!row.is_live_locator()))
    {
        return Err(changed("PR identity, validation or lifetime changed"));
    }
    for action in newer {
        if !matches!(action.action, Action::Reconcile | Action::ReconcileVerify) {
            continue;
        }
        let detail: Value = serde_json::from_str(&action.detail).map_err(invalid)?;
        let evidence = &detail["pull_request"];
        if evidence["url"] != url || evidence["mismatch"] != false {
            return Err(changed("missing or different reconciled PR URL"));
        }
        if evidence["head"]
            .as_str()
            .is_none_or(|actual| !actual.eq_ignore_ascii_case(head))
        {
            return Err(changed("reviewed PR head changed or missing"));
        }
        match evidence["state"].as_str() {
            Some("open") => continue,
            Some("closed") => return Err(changed("PR closed without merging")),
            Some("merged") => {}
            _ => return Err(changed("unknown PR state")),
        }
        if row.status != crate::model::Status::Cleaned
            || row.close.verified != Some(crate::model::CloseVerification::Verified)
            || !(detail["direction"] == "open-to-closed" || detail["verified"] == "verified")
        {
            return Err(changed("merge no longer matches the verified close"));
        }
        let merged_at = evidence["merged_at"]
            .as_str()
            .and_then(|t| t.parse::<jiff::Timestamp>().ok())
            .filter(|ts| (armed..=now).contains(&ts.as_second()))
            .ok_or_else(|| changed("missing merge time or merge outside watch window"))?;
        return Observation::matched(
            format!("{url} merged at reviewed head {head}"),
            json!({
                "event":"pr-merged","url":url,"head":head,"merged_at":merged_at.to_string()
            }),
            action,
        );
    }
    if !row.is_live_locator() && !row.needs_close_verification() {
        return Err(changed("PR closed without a verified merge receipt"));
    }
    Ok(Observation::waiting(format!(
        "awaiting reconciliation of {url} at {head}"
    )))
}

impl Binding {
    pub(super) fn observe(
        &self,
        r: &dyn StoreRead,
        runner: &Runner<'_>,
        now: jiff::Timestamp,
    ) -> Result<Observation, BrotError> {
        let id: ObjectId = self.object.parse().map_err(invalid)?;
        let row = require_object(r, id)?;
        if self.identity != identity(runner, &row) || self.import != last_import(r)? {
            return Err(changed("object identity or database import changed"));
        }
        let history = r.actions(Some(id))?;
        let start = history
            .iter()
            .position(|a| a.id.is_some_and(|key| key.0 == self.after))
            .ok_or_else(|| changed("object history no longer includes the registration cursor"))?;
        let newer = &history[start + 1..];
        let machine = r.machine_id()?;
        if newer.iter().any(|a| {
            a.machine_id != machine
                || matches!(a.action, Action::Adopt | Action::Register | Action::Restore)
        }) {
            return Err(changed("object registration or history changed"));
        }
        match &self.subject {
            Subject::PrMerged { url, head, armed } => observe_pr(
                &row,
                newer,
                self.lifetime,
                url,
                head,
                *armed,
                now.as_second(),
            ),
            _ if !row.is_live_locator()
                || row.lifetime != self.lifetime
                || row.needs_validation =>
            {
                Err(changed("object lifetime or validation changed"))
            }
            Subject::HandoffCompleted {
                worker,
                started,
                assignment: expected,
            } => {
                let current = assignment(r, &row, worker.parse().map_err(invalid)?)?;
                if current.id.to_string() != *expected || current.started != *started {
                    return Err(changed("assignment or worker identity changed"));
                }
                let Some(receipt) = current.completion else {
                    return Ok(Observation::waiting(format!(
                        "awaiting completion of {expected} by {worker}"
                    )));
                };
                let action = newer
                    .iter()
                    .find(|a| a.id == Some(receipt))
                    .ok_or_else(|| changed("missing new worker receipt"))?;
                Observation::matched(
                    format!("{worker} reported completion of {expected}"),
                    json!({
                        "event":"handoff-completed","worker":worker,"assignment":expected
                    }),
                    action,
                )
            }
            Subject::BlockerCleared {
                blocker: key,
                definition: expected,
            } => {
                let b = blocker(r, key.parse().map_err(invalid)?)?;
                if definition(runner, &b) != *expected || b.object_id != id {
                    return Err(changed("blocker definition or target changed"));
                }
                for a in newer.iter().rev() {
                    if !matches!(a.action, Action::BlockerResolve | Action::BlockerEvaluate) {
                        continue;
                    }
                    let detail: Value = serde_json::from_str(&a.detail).map_err(invalid)?;
                    if detail["blocker"] != *key {
                        continue;
                    }
                    let state = match a.action {
                        Action::BlockerResolve => BlockerState::Resolved,
                        Action::BlockerEvaluate
                            if detail["from"] == "open"
                                && detail["to"] == "satisfied"
                                && detail["result"] == "true" =>
                        {
                            BlockerState::Satisfied
                        }
                        _ => return Err(changed("unexpected blocker transition")),
                    };
                    // Unknown evaluations keep the previous state. A
                    // satisfied row alone can still carry a stale result.
                    if state == BlockerState::Satisfied && b.last_result.as_deref() != Some("true")
                    {
                        return Err(changed("latest blocker check did not confirm satisfaction"));
                    }
                    if b.state != state {
                        return Err(changed("blocker changed again after clearance"));
                    }
                    return Observation::matched(
                        format!("{key} {}", state.as_str()),
                        json!({
                            "event":"blocker-cleared","blocker":key,"state":state
                        }),
                        a,
                    );
                }
                if b.state != BlockerState::Open {
                    return Err(changed("blocker changed without a matching receipt"));
                }
                Ok(Observation::waiting(format!("awaiting clearance of {key}")))
            }
        }
    }
}

impl Services<'_> {
    /// A record-only event needs no external delivery claim. Re-read evidence
    /// in the same transaction that publishes the terminal receipt. Cancel and
    /// expiry can win until that transaction. Idle polls never take a writer.
    pub(super) fn lifecycle_tick(&self, w: Watch, runner: &Runner<'_>) -> Result<Watch, BrotError> {
        let evaluate = |r: &dyn StoreRead, w: &Watch| -> Result<(State, Observation), BrotError> {
            let Trigger::Lifecycle(source) = &w.trigger else {
                return Err(changed("missing lifecycle binding"));
            };
            w.verify_binding(runner, r)?;
            if !matches!(w.action, Delivery::Record) || w.policy.evaluate_on_timeout {
                return Err(changed("lifecycle triggers may only record"));
            }
            let deadline = w
                .policy
                .trigger_deadline
                .as_deref()
                .map(str::parse::<jiff::Timestamp>)
                .transpose()
                .map_err(invalid)?;
            let observation = source.observe(r, runner, self.clock.now());
            let now = self.clock.now();
            if now >= w.expires()? {
                return Ok((
                    State::Expired,
                    Observation::waiting(format!(
                        "expired, no action. Last observation: {}",
                        w.reason
                    )),
                ));
            }
            if deadline.is_some_and(|end| now >= end) {
                return Ok((
                    State::TimedOut,
                    Observation::waiting(format!(
                        "trigger timeout, no action. Last observation: {}",
                        w.reason
                    )),
                ));
            }
            let observed = observation?;
            Ok((
                if observed.receipt.is_some() {
                    State::Completed
                } else {
                    State::Waiting
                },
                observed,
            ))
        };
        if w.state == State::Waiting
            && let Ok((State::Waiting, o)) = store::read(self.store, |r| evaluate(r, &w))
            && o.reason == w.reason
        {
            return Ok(w);
        }
        store::write(self.store, |tx| {
            let mut current = super::get(tx, &w.id)?;
            if !current.state.pending() || current.binding != w.binding {
                return Ok(current);
            }
            let (state, observed) = evaluate(tx, &current)
                .unwrap_or_else(|e| (State::Held, Observation::waiting(e.to_string())));
            if state == State::Completed {
                current.event = Some(observed.reason.clone());
                current.result = observed.receipt;
            }
            self.save(tx, &mut current, state, &observed.reason)?;
            Ok(current)
        })
    }
}
