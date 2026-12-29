//! Explicit, bounded one-shot delivery. Only a committed waiting → claimed
//! transition authorizes a runner. Losing the final receipt cannot re-arm it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Actor, Services, liveness, not_found, usage};
use crate::context::Caller;
use crate::model::{Action, Liveness, SessionId, Source, format_ts};
use crate::ports::{FileKind, FsPort, LivenessPort};
use crate::store::{self, StoreRead, StoreTx};
use crate::{BrotError, ErrorCode};

/// OS operations available only at the explicit watch command boundary.
pub trait WatchHost {
    /// A process using this directory tree, or a positive absence.
    fn user(&self, path: &Path) -> Result<Option<String>, BrotError>;
    /// Start a bounded runner independent of this terminal.
    fn detach(&self, id: &str, db: &Path) -> Result<(), BrotError>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Process {
    pid: i64,
    started: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
enum Trigger {
    Processes { processes: Vec<Process>, any: bool },
    SessionEnded { session: i64, started: String },
    Unused,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Directory {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

fn changed(why: impl ToString) -> BrotError {
    BrotError::new(ErrorCode::TargetChanged, why.to_string())
}

impl Directory {
    fn bind(fs: &dyn FsPort, path: &Path) -> Result<Self, BrotError> {
        let path = fs.realpath(path).map_err(changed)?;
        if fs.lstat(&path).map_err(changed)? != Some(FileKind::Dir) {
            return Err(changed("expected an existing directory"));
        }
        let id = fs
            .file_id(&path)
            .map_err(changed)?
            .ok_or_else(|| changed("directory disappeared"))?;
        Ok(Self {
            path,
            dev: id.dev,
            ino: id.ino,
        })
    }

    fn check(&self, fs: &dyn FsPort, host: &dyn WatchHost) -> Result<Option<String>, BrotError> {
        if Self::bind(fs, &self.path)? != *self {
            return Err(changed("directory identity changed"));
        }
        host.user(&self.path)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
enum Delivery {
    Record,
}

/// Durable outcomes. Claimed is never retried, even after a crash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Waiting,
    Claimed,
    Done,
    Held,
    Cancelled,
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Policy {
    source: String,
    session: Option<i64>,
    expires_at: String,
}

/// A local subscription and its delivery receipts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Watch {
    pub id: String,
    trigger: Trigger,
    unused: Option<Directory>,
    action: Delivery,
    policy: Policy,
    pub state: State,
    pub reason: String,
    history: Vec<Value>,
}

/// User-supplied intent. State, process identities and owner are derived here.
pub struct Add<'a> {
    pub pids: &'a [i64],
    pub any: bool,
    pub session_ended: Option<SessionId>,
    pub unused: Option<&'a Path>,
    pub expires_in: u32,
}

const COUNT: &str = "watch.v1.count";

fn invalid(e: impl std::fmt::Display) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("invalid local watch data: {e}"))
}

fn count(r: &dyn StoreRead) -> Result<u64, BrotError> {
    r.meta_get(COUNT)?
        .map_or(Ok(0), |s| s.parse().map_err(invalid))
}

fn key(id: &str) -> Result<String, BrotError> {
    let n = id
        .strip_prefix("watch_")
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| n > 0 && id == format!("watch_{n}"))
        .ok_or_else(|| usage("expected watch_<number>"))?;
    Ok(format!("watch.v1.{n}"))
}

fn get(r: &dyn StoreRead, id: &str) -> Result<Watch, BrotError> {
    let data = r.meta_get(&key(id)?)?.ok_or_else(|| not_found(id))?;
    let watch: Watch = serde_json::from_str(&data).map_err(invalid)?;
    if watch.id != id {
        return Err(invalid("watch identity mismatch"));
    }
    Ok(watch)
}

impl Services<'_> {
    pub fn watches(&self, id: Option<&str>) -> Result<Vec<Watch>, BrotError> {
        store::read(self.store, |r| match id {
            Some(id) => Ok(vec![get(r, id)?]),
            None => (1..=count(r)?)
                .map(|n| get(r, &format!("watch_{n}")))
                .collect(),
        })
    }

    pub fn watch_add(
        &self,
        caller: &Caller,
        spec: &Add<'_>,
        live: &dyn LivenessPort,
    ) -> Result<Watch, BrotError> {
        if !(1..=86400).contains(&spec.expires_in) || spec.pids.len() > 64 {
            return Err(usage("use 1–86400 seconds and at most 64 PIDs"));
        }
        if spec.any && spec.pids.len() < 2 {
            return Err(usage("--any needs at least two PIDs"));
        }
        let trigger = if let Some(id) = spec.session_ended {
            if !spec.pids.is_empty() {
                return Err(usage("choose either --session-ended or --pid"));
            }
            let s = store::read(self.store, |r| r.session(id))?.ok_or_else(|| not_found(id))?;
            if s.liveness == Liveness::Ended {
                return Err(changed(format!("{id} has already ended")));
            }
            Trigger::SessionEnded {
                session: id.0,
                started: s.started_at,
            }
        } else if !spec.pids.is_empty() {
            let mut processes = Vec::new();
            for &pid in spec.pids {
                if !(1..=i64::from(i32::MAX)).contains(&pid)
                    || processes.iter().any(|p: &Process| p.pid == pid)
                {
                    return Err(usage("expected distinct positive PIDs"));
                }
                let started = live
                    .process_started(pid)
                    .map_err(changed)?
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| changed(format!("cannot bind PID {pid}")))?;
                processes.push(Process { pid, started });
            }
            Trigger::Processes {
                processes,
                any: spec.any,
            }
        } else if spec.unused.is_some() {
            Trigger::Unused
        } else {
            return Err(usage("supply --pid, --session-ended or --unused"));
        };
        let unused = spec
            .unused
            .map(|p| Directory::bind(self.ports.fs, p))
            .transpose()?;
        store::write(self.store, |tx| {
            let next = count(tx)?
                .checked_add(1)
                .ok_or_else(|| invalid("watch IDs exhausted"))?;
            let id = format!("watch_{next}");
            if tx.meta_get(&key(&id)?)?.is_some() {
                return Err(invalid("duplicate watch ID"));
            }
            tx.meta_set(COUNT, &next.to_string())?;
            let actor = self.actor(tx, caller, &self.now())?;
            let expires = self
                .clock
                .now()
                .checked_add(jiff::SignedDuration::from_secs(spec.expires_in.into()))
                .map_err(invalid)?;
            let policy = Policy {
                source: caller.source.to_string(),
                session: actor.session_id().map(|id| id.0),
                expires_at: format_ts(expires),
            };
            let mut w = Watch {
                id,
                trigger: trigger.clone(),
                unused: unused.clone(),
                action: Delivery::Record,
                policy,
                state: State::Waiting,
                reason: String::new(),
                history: Vec::new(),
            };
            self.save(tx, &mut w, State::Waiting, "armed")?;
            Ok(w)
        })
    }

    fn save(
        &self,
        tx: &mut dyn StoreTx,
        w: &mut Watch,
        state: State,
        reason: &str,
    ) -> Result<(), BrotError> {
        let now = self.now();
        w.reason = reason.to_owned();
        w.state = state;
        // Polling must not grow the ledger. Only durable transitions get receipts.
        if w.history.is_empty() || state != State::Waiting {
            let receipt = json!({"watch":w.id, "state":state, "at":now, "reason":reason, "owner":w.policy.session});
            w.history.push(receipt.clone());
            let source = w.policy.source.parse().map_err(invalid)?;
            self.log(
                tx,
                &Actor {
                    session: None,
                    source,
                },
                Action::Update,
                None,
                &receipt,
                &now,
            )?;
        }
        tx.meta_set(&key(&w.id)?, &serde_json::to_string(w).map_err(invalid)?)
    }

    pub fn watch_cancel(&self, id: &str, caller: &Caller) -> Result<Watch, BrotError> {
        store::write(self.store, |tx| {
            let mut w = get(tx, id)?;
            if caller.source != Source::Human
                && (caller.source.as_str() != w.policy.source
                    || super::scope::caller_session(tx, caller)?.map(|s| s.0) != w.policy.session)
            {
                return Err(BrotError::new(
                    ErrorCode::TrustRefused,
                    "only the creator or a human can cancel this watch",
                ));
            }
            if w.state != State::Waiting {
                return Err(changed(format!("{id} is no longer waiting")));
            }
            self.save(tx, &mut w, State::Cancelled, "cancelled before delivery")?;
            Ok(w)
        })
    }

    /// Evaluate without holding a writer. Under the writer, cancellation and
    /// expiry take precedence and exactly one runner can win the claim.
    pub fn watch_tick(
        &self,
        id: &str,
        live: &dyn LivenessPort,
        host: Option<&dyn WatchHost>,
    ) -> Result<Watch, BrotError> {
        let w = store::read(self.store, |r| get(r, id))?;
        if w.state != State::Waiting {
            return Ok(w);
        }
        let expires = w
            .policy
            .expires_at
            .parse::<jiff::Timestamp>()
            .map_err(invalid)?;
        let decision = if self.clock.now() >= expires {
            Decision::Expire
        } else {
            self.evaluate_watch(&w, live, host)
                .unwrap_or_else(|e| Decision::Hold(e.to_string()))
        };
        if let Decision::Wait(reason) = &decision
            && w.reason == *reason
        {
            return Ok(w);
        }
        let (mut w, won) = store::write(self.store, |tx| {
            let mut current = get(tx, id)?;
            if current.state != State::Waiting {
                return Ok((current, false));
            }
            let (state, reason) = if self.clock.now() >= expires {
                (State::Expired, "expired before delivery")
            } else {
                match &decision {
                    Decision::Expire => (State::Expired, "expired before delivery"),
                    Decision::Hold(reason) => (State::Held, reason.as_str()),
                    Decision::Wait(reason) => (State::Waiting, reason.as_str()),
                    Decision::Ready(_) => (
                        State::Claimed,
                        "delivery claimed, outcome unknown until receipt. Never replay",
                    ),
                }
            };
            self.save(tx, &mut current, state, reason)?;
            Ok((current, state == State::Claimed))
        })?;
        if won && let Decision::Ready(event) = decision {
            store::write_record(self.store, |tx| self.save(tx, &mut w, State::Done, &event))?;
        }
        Ok(w)
    }

    fn evaluate_watch(
        &self,
        w: &Watch,
        live: &dyn LivenessPort,
        host: Option<&dyn WatchHost>,
    ) -> Result<Decision, BrotError> {
        let event = match &w.trigger {
            Trigger::Processes { processes, any } => {
                let mut exits = Vec::new();
                for p in processes {
                    if let Some(reason) = liveness::process_exit(live, p.pid, Some(&p.started))
                        .map_err(|e| changed(format!("cannot check PID {}: {e}", p.pid)))?
                    {
                        exits.push(reason);
                    }
                }
                if exits.is_empty() || (!any && exits.len() != processes.len()) {
                    return Ok(Decision::Wait(format!(
                        "{} of {} processes exited",
                        exits.len(),
                        processes.len()
                    )));
                }
                format!("{} (exit status unknown)", exits.join(", "))
            }
            Trigger::SessionEnded { session, started } => {
                let id = SessionId(*session);
                let row =
                    store::read(self.store, |r| r.session(id))?.ok_or_else(|| not_found(id))?;
                if row.started_at != *started {
                    return Err(changed(format!("{id} changed")));
                }
                if row.liveness != Liveness::Ended {
                    return Ok(Decision::Wait(format!("awaiting explicit end of {id}")));
                }
                format!("{id} ended")
            }
            Trigger::Unused => "directory unused".to_owned(),
        };
        if let Some(dir) = &w.unused
            && let Some(reason) = dir.check(
                self.ports.fs,
                host.ok_or_else(|| changed("path probe unavailable"))?,
            )?
        {
            return Ok(Decision::Wait(reason));
        }
        Ok(Decision::Ready(event))
    }
}

enum Decision {
    Expire,
    Hold(String),
    Wait(String),
    Ready(String),
}
