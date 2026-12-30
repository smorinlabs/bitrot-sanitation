//! Explicit, bounded one-shot delivery. Only a committed armed or waiting → running
//! transition authorizes a runner. Losing the final receipt cannot re-arm it.

mod inspect;
mod lifecycle;
pub use lifecycle::Lifecycle;
mod quiet;
mod request;
pub use quiet::SampleWindow;
pub(super) mod usage;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::clean::deferred::{Exception, Pair, Review};
use super::{Actor, Services, liveness, not_found, usage};
use crate::clean::overrides::OverrideFlags;
use crate::context::SessionRef;
use crate::context::{Caller, ResolvedContext};
use crate::model::ObjectId;
use crate::model::{Action, Liveness, SessionId, Source, format_ts};
use crate::ports::{CleanPorts, ForgePort};
use crate::ports::{CommandExit, CommandRun, FsAtPort, OpenDir};
use crate::ports::{FileKind, FsPort, LivenessPort, LockMode, LockName};
use crate::store::{self, StoreRead, StoreTx};
use crate::{BrotError, ErrorCode};

/// An observed process reference, without command lines or file contents.
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProcessUse {
    pub pid: u32,
    pub kind: &'static str,
}

/// A hint to poll again. Native notification never supplies an exit status
/// or replaces an identity check.
pub trait ExitNotifications {
    fn wait(&mut self, timeout: std::time::Duration) -> std::io::Result<bool>;
}

/// A verified executable image and working directory, retained until delivery.
pub type PreparedCallback<'a> =
    Box<dyn FnOnce(std::time::Duration, Option<String>) -> CommandRun + 'a>;

/// OS operations available only at the explicit watch command boundary.
pub trait WatchHost {
    /// Positive OS evidence for a process still listed after exit.
    /// False leaves the ordinary PID and start-time check in control.
    fn exited(&self, _pid: i64) -> bool {
        false
    }
    /// None means use bounded polling, including on unsupported platforms.
    fn subscribe(&self, _pids: &[i64]) -> Option<Box<dyn ExitNotifications>> {
        None
    }
    /// Pin the approved image and directory before final condition checks.
    /// The returned operation runs only the literal argv in an isolated environment.
    fn prepare_callback<'a>(
        &'a self,
        argv: &'a [String],
        digest: [u8; 32],
        cwd: &'a Path,
        identity: crate::ports::FileId,
    ) -> Result<PreparedCallback<'a>, BrotError>;
    /// Identify a runner that may disappear before recording its result.
    fn runner_pid(&self) -> Option<i64> {
        None
    }
    /// A process using this directory tree, or a positive absence.
    fn users(&self, path: &Path) -> Result<Vec<ProcessUse>, BrotError>;
    /// Start a bounded runner independent of this terminal.
    fn detach(&self, id: &str, db: &Path) -> Result<(), BrotError>;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Process {
    pid: i64,
    started: String,
}

impl Process {
    fn exit_reason(&self, runner: &Runner<'_>) -> std::io::Result<Option<String>> {
        let reason = liveness::process_exit(runner.live, self.pid, Some(&self.started))?;
        Ok(reason.or_else(|| {
            runner
                .host
                .is_some_and(|host| host.exited(self.pid))
                .then(|| format!("PID {} exited", self.pid))
        }))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
enum Trigger {
    Processes {
        processes: Vec<Process>,
        any: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requires_session: Option<SessionCondition>,
    },
    SessionEnded(SessionCondition),
    Lifecycle(Box<lifecycle::Binding>),
    Unused,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionCondition {
    session: i64,
    started: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    harness_process: Option<super::SessionProcessEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Directory {
    pub(super) path: PathBuf,
    dev: u64,
    ino: u64,
}

pub(super) fn changed(why: impl ToString) -> BrotError {
    BrotError::new(ErrorCode::TargetChanged, why.to_string())
}

impl Directory {
    pub(super) fn bind(fs: &dyn FsPort, path: &Path) -> Result<Self, BrotError> {
        let path = fs.realpath(path).map_err(changed)?;
        if fs.lstat(&path).map_err(changed)? != Some(FileKind::Dir) {
            return Err(changed("expected an existing directory"));
        }
        if path.to_str().is_none() {
            return Err(usage("watch paths must be UTF-8"));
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

    pub(super) fn check(
        &self,
        fs: &dyn FsPort,
        host: &dyn WatchHost,
    ) -> Result<Vec<ProcessUse>, BrotError> {
        if Self::bind(fs, &self.path)? != *self {
            return Err(changed("directory identity changed"));
        }
        host.users(&self.path)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
enum Delivery {
    Record,
    Cleanup {
        pair: Box<Pair>,
    },
    Callback {
        argv: Vec<String>,
        timeout: u32,
        digest: [u8; 32],
        cwd: Directory,
        event_stdin: bool,
    },
}

/// Durable outcomes. Running is never retried, even after a crash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    Preview,
    Waiting,
    Armed,
    Running,
    Completed,
    Partial,
    Uncertain,
    TimedOut,
    Failed,
    Held,
    Cancelled,
    Expired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Policy {
    source: String,
    session: Option<i64>,
    expires_at: String,
    trigger_deadline: Option<String>,
    evaluate_on_timeout: bool,
    check_on_create: bool,
    check_on_trigger: bool,
}

/// A local subscription and its delivery receipts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Watch {
    pub id: String,
    pub name: Option<String>,
    #[serde(
        skip_deserializing,
        default,
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub replayed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    registered: Option<inspect::Registered>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unused_for: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    idempotency_key: Option<String>,
    revision: u64,
    binding: String,
    runner: Option<Process>,
    event: Option<String>,
    pub plan_fingerprint: Option<String>,
    trigger: Trigger,
    unused: Option<Directory>,
    action: Delivery,
    policy: Policy,
    pub state: State,
    pub reason: String,
    pub history: Vec<Value>,
    result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observation: Option<usage::Observation>,
}

/// User-supplied intent. State, process identities and owner are derived here.
pub struct Add<'a> {
    pub lifecycle: Option<Lifecycle<'a>>,
    pub pids: &'a [i64],
    pub any: bool,
    pub session_ended: Option<SessionId>,
    pub unused: Option<&'a Path>,
    pub expires_in: u32,
    pub object_unused: Option<ObjectId>,
    pub unused_for: Option<u32>,
    pub idempotency_key: Option<&'a str>,
    pub name: Option<&'a str>,
    pub trigger_timeout: Option<u32>,
    pub evaluate_on_timeout: bool,
    pub check_on_create: bool,
    pub check_on_trigger: bool,
    pub flags: OverrideFlags<'a>,
    pub callback: Option<Vec<String>>,
    pub callback_cwd: Option<&'a Path>,
    pub event_stdin: bool,
    pub timeout: u32,
    pub yes: bool,
    pub clean: Option<&'a [ObjectId]>,
    pub cwd: Option<&'a Path>,
    pub config: Option<&'a Path>,
    pub dry_run: bool,
    pub expect_plan: Option<&'a str>,
}

type ConfigLoader<'a> =
    dyn Fn(Option<&Path>, Option<&Path>) -> Result<crate::config::Config, BrotError> + 'a;

/// Execution capabilities passed explicitly, never reachable from a hook.
pub struct Runner<'a> {
    pub live: &'a dyn LivenessPort,
    pub host: Option<&'a dyn WatchHost>,
    pub clean: &'a CleanPorts<'a>,
    pub forge: &'a dyn ForgePort,
    pub load_config: &'a ConfigLoader<'a>,
}

fn program_digest(at: &dyn FsAtPort, argv: &[String]) -> Result<[u8; 32], BrotError> {
    if let Some(why) = crate::cloud::program_refusal(argv) {
        return Err(usage(why));
    }
    let path = Path::new(&argv[0]);
    let dir = OpenDir::open(
        at,
        path.parent()
            .ok_or_else(|| usage("expected absolute program path"))?,
    )
    .map_err(changed)?;
    at.file_digest(
        dir.id(),
        path.file_name()
            .ok_or_else(|| usage("missing program name"))?,
    )
    .map_err(changed)
}

const COUNT: &str = "watch.v1.count";

fn invalid(e: impl std::fmt::Display) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("invalid local watch data: {e}"))
}

fn count(r: &dyn StoreRead) -> Result<u64, BrotError> {
    r.meta_get(COUNT)?
        .map_or(Ok(0), |s| s.parse().map_err(invalid))
}

fn number(id: &str) -> Result<u64, BrotError> {
    id.strip_prefix("watch_")
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| n > 0 && id == format!("watch_{n}"))
        .ok_or_else(|| usage("expected watch_<number>"))
}

fn key(id: &str) -> Result<String, BrotError> {
    Ok(format!("watch.v1.{}", number(id)?))
}

fn get(r: &dyn StoreRead, id: &str) -> Result<Watch, BrotError> {
    let data = r.meta_get(&key(id)?)?.ok_or_else(|| not_found(id))?;
    let watch: Watch = serde_json::from_str(&data).map_err(invalid)?;
    if watch.id != id {
        return Err(invalid("watch identity mismatch"));
    }
    Ok(watch)
}

impl State {
    #[must_use]
    pub const fn pending(self) -> bool {
        matches!(self, Self::Armed | Self::Waiting)
    }
}

impl Watch {
    #[must_use]
    pub fn objects(&self) -> Vec<String> {
        if let Trigger::Lifecycle(binding) = &self.trigger {
            return vec![binding.object.clone()];
        }
        match &self.action {
            Delivery::Cleanup { pair } => pair.targets(),
            _ => self
                .registered
                .iter()
                .map(|r| ObjectId(r.id).to_string())
                .collect(),
        }
    }
    #[must_use]
    pub fn watches_pid(&self, pid: i64) -> bool {
        matches!(&self.trigger,Trigger::Processes{processes,..} if processes.iter().any(|p|p.pid==pid))
    }
    /// Bind only live members and close the race between sampling and
    /// registration. Discard the whole subscription on uncertain evidence.
    pub fn subscribe(&self, runner: &Runner<'_>) -> Option<Box<dyn ExitNotifications>> {
        let Trigger::Processes { processes, any, .. } = &self.trigger else {
            return None;
        };
        if self.event.is_some() || !self.state.pending() {
            return None;
        }
        let mut live = Vec::new();
        for p in processes {
            if p.exit_reason(runner).ok()?.is_none() {
                live.push(p.pid);
            } else if *any {
                return None;
            }
        }
        if live.is_empty() {
            return None;
        }
        let notification = runner.host?.subscribe(&live)?;
        for p in processes.iter().filter(|p| live.contains(&p.pid)) {
            if p.exit_reason(runner).ok()?.is_some() {
                return None;
            }
        }
        Some(notification)
    }

    /// Native waits always yield for periodic identity refresh, deadlines
    /// and cancellation. A competing runner may already have seen an exit.
    pub fn wake_after(&self, now: jiff::Timestamp) -> Result<std::time::Duration, BrotError> {
        let end = self
            .policy
            .trigger_deadline
            .as_deref()
            .map(str::parse::<jiff::Timestamp>)
            .transpose()
            .map_err(invalid)?
            .unwrap_or(self.expires()?)
            .min(self.expires()?);
        Ok(std::time::Duration::from_millis(
            (end.as_millisecond() - now.as_millisecond()).clamp(0, 15000) as u64,
        ))
    }

    pub fn same_wait(&self, other: &Self) -> bool {
        other.state.pending() && other.binding == self.binding && other.event == self.event
    }

    fn session_requirement(&self) -> Option<&SessionCondition> {
        match &self.trigger {
            Trigger::SessionEnded(s) => Some(s),
            Trigger::Processes {
                requires_session, ..
            } => requires_session.as_ref(),
            Trigger::Unused | Trigger::Lifecycle(_) => None,
        }
    }
    fn named_session(&self) -> Option<SessionId> {
        self.session_requirement().map(|s| SessionId(s.session))
    }
    fn footprint(&self) -> Result<Option<usage::Footprint<'_>>, BrotError> {
        if let Delivery::Cleanup { pair } = &self.action {
            return pair.footprint(self.named_session()).map(Some);
        }
        if let Some(registered) = &self.registered {
            return Ok(Some(usage::Footprint {
                session: self.named_session(),
                ..registered.footprint()
            }));
        }
        Ok(self.unused.as_ref().map(|dir| usage::Footprint {
            directory: dir,
            admin: None,
            objects: vec![],
            session: self.named_session(),
        }))
    }
    fn observe(
        &self,
        svc: &Services<'_>,
        runner: &Runner<'_>,
    ) -> Result<Option<usage::Observation>, BrotError> {
        self.footprint()?
            .map(|foot| {
                let (_, mut o) = foot.check(
                    svc,
                    runner
                        .host
                        .ok_or_else(|| changed("path probe unavailable"))?,
                )?;
                o.identify(runner.live);
                Ok(o)
            })
            .transpose()
    }

    fn blocked(
        &self,
        svc: &Services<'_>,
        runner: &Runner<'_>,
    ) -> Result<Option<String>, BrotError> {
        Ok(self.observe(svc, runner)?.and_then(|o| o.reason))
    }
    fn owner(&self) -> Result<Caller, BrotError> {
        Ok(Caller {
            source: self.policy.source.parse().map_err(invalid)?,
            session: self.policy.session.map(|id| SessionRef::Id(SessionId(id))),
        })
    }
    fn expires(&self) -> Result<jiff::Timestamp, BrotError> {
        self.policy.expires_at.parse().map_err(invalid)
    }
    // Detect corruption or accidental edits to the saved action between
    // authorization and delivery. Local database writers are trusted.
    fn binding(&self, runner: &Runner<'_>, r: &dyn StoreRead) -> Result<String, BrotError> {
        Ok(self.fingerprint(
            runner,
            json!([r.machine_id()?, self.id, self.plan_fingerprint, self.policy]),
        ))
    }
    fn verify_binding(&self, runner: &Runner<'_>, r: &dyn StoreRead) -> Result<(), BrotError> {
        if self.binding != self.binding(runner, r)? {
            return Err(changed("saved authorization or machine identity changed"));
        }
        Ok(())
    }
    fn fingerprint(&self, runner: &Runner<'_>, scope: Value) -> String {
        // Keep the original byte representation for unextended P47 requests.
        let scope = if self.unused_for.is_some()
            || self.registered.is_some()
            || self.idempotency_key.is_some()
        {
            json!([
                "conditions-v2",
                self.registered,
                self.unused_for,
                self.idempotency_key,
                scope
            ])
        } else {
            scope
        };
        let payload = json!([
            "watch-v1",
            self.revision,
            self.trigger,
            self.unused,
            self.action,
            self.policy.source,
            self.policy.session,
            self.policy.check_on_create,
            self.policy.check_on_trigger,
            self.policy.evaluate_on_timeout,
            scope
        ]);
        let hash = runner.clean.digest.sha256(payload.to_string().as_bytes());
        format!(
            "sha256:{}",
            hash.iter().map(|b| format!("{b:02x}")).collect::<String>()
        )
    }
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
        ctx: &ResolvedContext,
        runner: &Runner<'_>,
        spec: &Add<'_>,
    ) -> Result<Watch, BrotError> {
        let live = runner.live;
        let at = runner.clean.at;
        let caller = &ctx.caller;
        if spec
            .trigger_timeout
            .is_some_and(|n| n == 0 || n >= spec.expires_in)
            || (spec.evaluate_on_timeout
                && (spec.clean.is_none() || spec.trigger_timeout.is_none()))
        {
            return Err(usage(
                "trigger timeout must precede expiry. Only approved cleanup may evaluate on timeout",
            ));
        }
        if [
            spec.unused,
            spec.callback_cwd,
            spec.config,
            spec.clean.and(spec.cwd),
        ]
        .into_iter()
        .flatten()
        .any(|p| p.to_str().is_none())
        {
            return Err(usage("watch paths must be UTF-8"));
        }
        if spec.name.is_some_and(|s| {
            s.trim().is_empty() || s.len() > 128 || s.chars().any(char::is_control)
        }) {
            return Err(usage("expected a printable watch name of 1–128 bytes"));
        }
        if spec.lifecycle.is_some()
            && (spec.clean.is_some()
                || spec.callback.is_some()
                || !spec.pids.is_empty()
                || spec.session_ended.is_some()
                || spec.unused.is_some()
                || spec.object_unused.is_some()
                || spec.unused_for.is_some()
                || spec.evaluate_on_timeout)
        {
            return Err(usage(
                "lifecycle events require one standalone, record-only trigger",
            ));
        }
        if spec.object_unused.is_some()
            && (spec.clean.is_some() || spec.callback.is_some() || spec.unused.is_some())
        {
            return Err(usage(
                "--object-unused is a record-only alternative to --path-unused",
            ));
        }
        if spec.unused_for.is_some_and(|d| {
            d == 0
                || d >= spec.expires_in
                || (spec.clean.is_none() && spec.unused.is_none() && spec.object_unused.is_none())
        }) {
            return Err(usage(
                "--unused-for needs a directory or worktree and a positive duration shorter than expiry",
            ));
        }
        if spec.evaluate_on_timeout && !spec.pids.is_empty() && spec.session_ended.is_some() {
            return Err(usage(
                "combined session and process requirements cannot be replaced by a timeout",
            ));
        }
        let flags = OverrideFlags {
            human: caller.source == Source::Human,
            stdin_tty: ctx.stdin_tty,
            ..spec.flags
        };
        let exception = Exception::authorize(&flags)?;
        if (spec.clean.is_none() && (spec.expect_plan.is_some() || exception.is_some()))
            || (spec.clean.is_some() && spec.callback.is_some())
        {
            return Err(usage(
                "approval and overrides apply only to a native cleanup",
            ));
        }
        if let Some(argv) = &spec.callback {
            if caller.source != Source::Human
                || !ctx.stdin_tty
                || ctx.has_ambient_agent_env
                || ctx.explicit_session_flag
            {
                return Err(BrotError::new(
                    ErrorCode::TrustRefused,
                    "only a human at a terminal outside an agent session can authorize a callback",
                ));
            }
            if !spec.yes && !spec.dry_run {
                return Err(BrotError::new(
                    ErrorCode::ConsentUnavailable,
                    "review the callback and pass --yes",
                ));
            }
            if !(1..=600).contains(&spec.timeout) {
                return Err(usage("--timeout must be 1–600 seconds"));
            }
            if argv.iter().any(|v| v.contains('\0')) {
                return Err(usage("NUL is forbidden in callback arguments"));
            }
        }
        let request = store::read(self.store, |r| {
            request::Request::new(spec, caller, runner, r)
        })?;
        if let Some(key) = &request
            && let Some(w) = store::read(self.store, |r| key.lookup(r, runner))?
        {
            return Ok(w);
        }
        let action = if let Some(argv) = &spec.callback {
            let cwd = Directory::bind(self.ports.fs, spec.callback_cwd.unwrap_or(Path::new("/")))?;
            let digest = program_digest(at, argv)?;
            Delivery::Callback {
                argv: argv.clone(),
                cwd,
                event_stdin: spec.event_stdin,
                digest,
                timeout: spec.timeout,
            }
        } else if let Some(ids) = spec.clean {
            if matches!(caller.source, Source::Unattributed | Source::Hook)
                || (caller.source == Source::Human && ctx.has_ambient_agent_env)
            {
                return Err(BrotError::new(
                    ErrorCode::TrustRefused,
                    "cleanup needs an attributed owner or human terminal",
                ));
            }
            let cwd = spec.cwd.ok_or_else(|| changed("unknown caller cwd"))?;
            Delivery::Cleanup {
                pair: Box::new(Pair::preview(
                    self,
                    runner,
                    caller,
                    Review {
                        ids,
                        cwd,
                        config: spec.config,
                        exception,
                        check: spec.check_on_create,
                    },
                )?),
            }
        } else {
            Delivery::Record
        };
        if !(1..=86400).contains(&spec.expires_in) || spec.pids.len() > 64 {
            return Err(usage("use 1–86400 seconds and at most 64 PIDs"));
        }
        if spec.any && spec.pids.len() < 2 {
            return Err(usage("--any needs at least two PIDs"));
        }
        let required = if let Some(id) = spec.session_ended {
            let s = store::read(self.store, |r| r.session(id))?.ok_or_else(|| not_found(id))?;
            if s.liveness == Liveness::Ended {
                return Err(changed(format!("{id} has already ended")));
            }
            Some(SessionCondition {
                harness_process: store::read(self.store, |r| super::session_process(r, &s))?,
                session: id.0,
                started: s.started_at,
            })
        } else {
            None
        };
        let registered = spec
            .object_unused
            .map(|id| inspect::Registered::bind(self, id))
            .transpose()?;
        let armed = self.clock.now();
        let trigger = if let Some(event) = spec.lifecycle {
            Trigger::Lifecycle(Box::new(store::read(self.store, |r| {
                event.bind(r, runner, armed)
            })?))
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
                    .filter(|s| !s.is_empty() && !runner.host.is_some_and(|host| host.exited(pid)))
                    .ok_or_else(|| changed(format!("cannot bind PID {pid}")))?;
                processes.push(Process { pid, started });
            }
            Trigger::Processes {
                processes,
                any: spec.any,
                requires_session: required,
            }
        } else if let Some(needed) = required {
            Trigger::SessionEnded(needed)
        } else if spec.unused.is_some() || spec.clean.is_some() || registered.is_some() {
            Trigger::Unused
        } else {
            return Err(usage(
                "supply --pid, --session-ended, --path-unused or --object-unused",
            ));
        };
        let unused = match &action {
            Delivery::Cleanup { pair } => {
                if let Some(path) = spec.unused
                    && Directory::bind(self.ports.fs, path)? != pair.directory
                {
                    return Err(changed("--path-unused must match the authorized worktree"));
                }
                Some(pair.directory.clone())
            }
            _ => spec
                .unused
                .map(|p| Directory::bind(self.ports.fs, p))
                .transpose()?,
        };
        let session =
            store::read(self.store, |r| super::scope::caller_session(r, caller))?.map(|id| id.0);

        let now = self.clock.now();
        let deadline = |secs: u32| {
            now.checked_add(jiff::SignedDuration::from_secs(secs.into()))
                .map(format_ts)
                .map_err(invalid)
        };
        let policy = Policy {
            source: caller.source.to_string(),
            session,
            expires_at: deadline(spec.expires_in)?,
            trigger_deadline: spec.trigger_timeout.map(deadline).transpose()?,
            evaluate_on_timeout: spec.evaluate_on_timeout,
            check_on_create: spec.check_on_create,
            check_on_trigger: spec.check_on_trigger,
        };
        let mut draft = Watch {
            id: "preview".into(),
            name: spec.name.map(str::to_owned),
            replayed: false,
            registered,
            unused_for: spec.unused_for,
            idempotency_key: spec.idempotency_key.map(str::to_owned),
            revision: 1,
            binding: String::new(),
            runner: None,
            event: None,
            trigger,
            unused,
            action,
            policy,
            plan_fingerprint: None,
            state: State::Preview,
            reason: "no watch created".into(),
            history: Vec::new(),
            result: None,
            observation: None,
        };
        if spec.clean.is_some() {
            let fp = draft.fingerprint(runner, json!([spec.expires_in, spec.trigger_timeout]));
            if !spec.dry_run {
                let expected = spec.expect_plan.filter(|_| spec.yes).ok_or_else(|| {
                    BrotError::new(
                        ErrorCode::ConsentUnavailable,
                        "review --dry-run, then supply --expect-plan and --yes",
                    )
                })?;
                crate::clean::policy::verify_expected_plan(expected, &fp)?;
            }
            draft.plan_fingerprint = Some(fp);
        }
        let mut arm_reason = "armed".to_owned();
        if spec.check_on_create
            && matches!(draft.action, Delivery::Cleanup { .. })
            && let Some(reason) = draft.blocked(self, runner)?
        {
            draft.reason = format!("would wait. {reason}");
            arm_reason = format!("armed, waiting. {reason}");
        }
        if spec.dry_run {
            return Ok(draft);
        }
        store::write(self.store, |tx| {
            if let Some(key) = &request
                && let Some(w) = key.lookup(tx, runner)?
            {
                return Ok(w);
            }
            let next = count(tx)?
                .checked_add(1)
                .ok_or_else(|| invalid("watch IDs exhausted"))?;
            let id = format!("watch_{next}");
            if tx.meta_get(&key(&id)?)?.is_some() {
                return Err(invalid("duplicate watch ID"));
            }
            tx.meta_set(COUNT, &next.to_string())?;
            let mut w = draft.clone();
            w.id = id;
            w.policy.session = self
                .actor(tx, caller, &self.now())?
                .session_id()
                .map(|id| id.0);
            if spec.clean.is_some() && w.policy.session != session {
                return Err(changed("owner changed since preview"));
            }
            if let (Some(event), Trigger::Lifecycle(binding)) = (spec.lifecycle, &w.trigger)
                && event.bind(tx, runner, armed)? != **binding
            {
                return Err(changed("lifecycle evidence changed during registration"));
            }
            w.binding = w.binding(runner, tx)?;
            if let Some(key) = &request {
                key.remember(tx, &w.id)?;
            }
            self.save(tx, &mut w, State::Armed, &arm_reason)?;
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
        let log = w.state != state
            || w.history.is_empty()
            || state != State::Waiting
            || w.reason != reason
            || w.history
                .last()
                .is_some_and(|r| r["usage"] != json!(w.observation));
        w.reason = reason.to_owned();
        w.state = state;
        if log {
            let mut receipt = json!({
                "watch":w.id,"revision":w.revision,"state":state,"at":now,
                "reason":reason,"owner":w.policy.session,"event":w.event,
                "objects":w.objects(),"plan_fingerprint":w.plan_fingerprint
            });
            if let Some(observation) = &w.observation {
                receipt["usage"] = json!(observation);
            }
            if let Some(result) = &w.result {
                receipt["result"] = result.clone();
            }
            if state == State::Armed {
                receipt["policy"] = json!(w.policy);
                receipt["trigger"] = json!(w.trigger);
                receipt["unused_for"] = json!(w.unused_for);
                receipt["idempotency_key"] = json!(w.idempotency_key);
                if matches!(w.action, Delivery::Cleanup { .. }) {
                    receipt["approval"] = json!(w.action);
                }
            }
            w.history.push(receipt.clone());
            let action = if w.result.is_some() && matches!(w.action, Delivery::Callback { .. }) {
                Action::CheckRun
            } else {
                Action::Update
            };
            let actor = Actor {
                session: None,
                source: w.policy.source.parse().map_err(invalid)?,
            };
            // A receipt must never grant disposal authority via a new session edge.
            if let Delivery::Cleanup { pair } = &w.action {
                for id in pair.targets() {
                    self.log(
                        tx,
                        &actor,
                        action,
                        Some(id.parse().map_err(invalid)?),
                        &receipt,
                        &now,
                    )?;
                }
            } else {
                self.log(tx, &actor, action, None, &receipt, &now)?;
            }
        }
        tx.meta_set(&key(&w.id)?, &serde_json::to_string(w).map_err(invalid)?)
    }

    /// Rebuild a held native plan without changing its owner, trigger or deadlines.
    /// Even a known partial result is past the point where rearming is safe.
    pub fn watch_review(&self, id: &str, runner: &Runner<'_>) -> Result<Watch, BrotError> {
        let mut w = store::read(self.store, |r| get(r, id))?;
        store::read(self.store, |r| w.verify_binding(runner, r))?;
        if !matches!(w.state, State::Armed | State::Waiting | State::Held)
            || w.history.iter().any(|e| e["state"] == "running")
            || self.clock.now() >= w.expires()?
        {
            return Err(changed(
                "only unexpired watches with no delivery claim can be reviewed",
            ));
        }
        let Delivery::Cleanup { pair } = &w.action else {
            return Err(usage("review requires native cleanup"));
        };
        let fresh = pair.inspect(self, runner, &w.owner()?)?;
        w.action = Delivery::Cleanup {
            pair: Box::new(fresh),
        };
        w.binding.clear();
        w.state = State::Preview;
        w.reason = w
            .blocked(self, runner)?
            .unwrap_or_else(|| "reviewed without dispatch".into());
        w.revision = w
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("watch revision exhausted"))?;
        w.plan_fingerprint = Some(w.fingerprint(
            runner,
            json!([
                id,
                w.plan_fingerprint,
                w.event,
                w.policy.expires_at,
                w.policy.trigger_deadline
            ]),
        ));
        Ok(w)
    }

    /// Reapproval explicitly binds the reviewed revision. It never starts a runner.
    pub fn watch_approve(
        &self,
        id: &str,
        ctx: &ResolvedContext,
        runner: &Runner<'_>,
        expected: &str,
        cwd: Option<&Path>,
    ) -> Result<Watch, BrotError> {
        let proposed = self.watch_review(id, runner)?;
        if let Some(dir) = &proposed.unused
            && cwd.is_none_or(|p| {
                crate::clean::sanity::path_contains_cwd(&dir.path, p, self.ports.fs)
            })
        {
            return Err(BrotError::new(
                ErrorCode::DenyList,
                "K305: approve from outside the target worktree",
            ));
        }
        store::write(self.store, |tx| {
            let current = get(tx, id)?;
            if current.state != State::Held
                || current.revision.checked_add(1) != Some(proposed.revision)
                || current.history != proposed.history
                || self.clock.now() >= current.expires()?
            {
                return Err(changed("only the reviewed held revision can be rearmed"));
            }
            if ctx.caller.source.as_str() != current.policy.source
                || super::scope::caller_session(tx, &ctx.caller)?.map(|s| s.0)
                    != current.policy.session
                || (ctx.caller.source == Source::Human
                    && (!ctx.stdin_tty || ctx.has_ambient_agent_env))
            {
                return Err(BrotError::new(
                    ErrorCode::TrustRefused,
                    "only the original caller can approve this watch",
                ));
            }
            let fp = proposed
                .plan_fingerprint
                .as_deref()
                .ok_or_else(|| invalid("missing plan fingerprint"))?;
            crate::clean::policy::verify_expected_plan(expected, fp)?;
            current.verify_binding(runner, tx)?;
            let mut w = proposed.clone();
            w.binding = w.binding(runner, tx)?;
            self.save(
                tx,
                &mut w,
                State::Armed,
                "new revision approved. Use watch run",
            )?;
            Ok(w)
        })
    }
    pub fn watch_cancel(&self, id: &str, ctx: &ResolvedContext) -> Result<Watch, BrotError> {
        let caller = &ctx.caller;
        if caller.source == Source::Human && ctx.has_ambient_agent_env {
            return Err(BrotError::new(
                ErrorCode::TrustRefused,
                "cancel as the original agent or from a human terminal",
            ));
        }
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
            if !w.state.pending()
                && (w.state != State::Held || w.history.iter().any(|e| e["state"] == "running"))
            {
                return Err(changed(format!("{id} is no longer waiting")));
            }
            self.save(tx, &mut w, State::Cancelled, "cancelled before delivery")?;
            Ok(w)
        })
    }

    /// Evaluate outside the writer. Cancellation, expiry and another runner's
    /// claim all take precedence when the transaction starts.
    pub fn watch_tick(
        &self,
        id: &str,
        runner: &Runner<'_>,
        window: &mut SampleWindow,
    ) -> Result<Watch, BrotError> {
        let mut w = store::read(self.store, |r| get(r, id))?;
        if !w.state.pending() && w.state != State::Running {
            return Ok(w);
        }
        // Recursive inventories can see each other opening the directory.
        // Serialize one evaluation per ID, never hold the lock while asleep.
        // The persistent compare-and-claim remains the delivery authority.
        let Some(_evaluation) = runner
            .clean
            .locks
            .try_lock(LockName::Watch(number(id)?), LockMode::Exclusive)
            .map_err(changed)?
        else {
            window.clear();
            return store::read(self.store, |r| get(r, id));
        };
        w = store::read(self.store, |r| get(r, id))?;
        if w.state == State::Running {
            return self.recover_watch(w, runner);
        }
        if !w.state.pending() {
            return Ok(w);
        }
        if matches!(w.trigger, Trigger::Lifecycle(_)) {
            return self.lifecycle_tick(w, runner);
        }
        if let Some((binding, n)) = &window.generation
            && (*binding != w.binding || *n != w.history.len())
        {
            window.clear();
        }
        let previous_history = w.history.len();
        let expires = w.expires()?;
        let previous = w.event.clone();
        let prior_usage = w.observation.clone();
        let decision = if self.clock.now() >= expires {
            Decision::Expire
        } else {
            self.evaluate_watch(&mut w, runner, window)
                .unwrap_or_else(|e| Decision::Hold(e.to_string()))
        };
        if let Decision::Wait(reason) = &decision
            && w.reason == *reason
            && w.event == previous
            && w.observation == prior_usage
        {
            window.generation = Some((w.binding.clone(), w.history.len()));
            return Ok(w);
        }
        let worker = if matches!(decision, Decision::Ready) {
            runner
                .host
                .and_then(WatchHost::runner_pid)
                .map(|pid| {
                    let started = runner
                        .live
                        .process_started(pid)
                        .map_err(changed)?
                        .ok_or_else(|| changed("cannot identify the watch runner"))?;
                    Ok::<_, BrotError>(Process { pid, started })
                })
                .transpose()?
        } else {
            None
        };
        let (mut w, won) = store::write(self.store, |tx| {
            let mut current = get(tx, id)?;
            if current.binding != w.binding
                || !current.state.pending()
                || current.revision != w.revision
                || current.event != previous
                || current.history.len() != previous_history
                || current.observation != prior_usage
            {
                window.clear();
                return Ok((current, false));
            }
            current.observation.clone_from(&w.observation);
            let (state, reason) =
                if self.clock.now() >= expires || matches!(decision, Decision::Expire) {
                    (
                        State::Expired,
                        format!(
                            "expired before delivery, no action. Last observation: {}",
                            current.reason
                        ),
                    )
                } else {
                    if current.event != w.event {
                        current.event.clone_from(&w.event);
                        if let Some(event) = &w.event {
                            self.save(tx, &mut current, State::Waiting, event)?;
                        }
                    }
                    match &decision {
                        Decision::Expire => (State::Expired, "expired, no action".into()),
                        Decision::TimedOut => (
                            State::TimedOut,
                            format!(
                                "trigger timeout, no action. Last observation: {}",
                                current.reason
                            ),
                        ),
                        Decision::Hold(reason) => (State::Held, reason.clone()),
                        Decision::Wait(reason) | Decision::Observed(reason) => {
                            (State::Waiting, reason.clone())
                        }
                        Decision::Ready => {
                            current.verify_binding(runner, tx)?;
                            current.runner.clone_from(&worker);
                            (
                                State::Running,
                                "delivery claimed, never replay without a receipt".into(),
                            )
                        }
                    }
                };
            self.save(tx, &mut current, state, &reason)?;
            Ok((current, state == State::Running))
        })?;
        window.generation = Some((w.binding.clone(), w.history.len()));
        if won {
            let (state, reason) = self.deliver(&mut w, runner, expires).unwrap_or_else(|e| {
                let partial = w
                    .result
                    .as_ref()
                    .is_some_and(|v| v["clean"].as_array().is_some_and(|r| !r.is_empty()));
                (
                    if partial { State::Partial } else { State::Held },
                    format!("{e}. Inspect the action history and quarantine before further action"),
                )
            });
            store::write_record(self.store, |tx| self.save(tx, &mut w, state, &reason))?;
        }
        Ok(w)
    }

    fn recover_watch(&self, w: Watch, runner: &Runner<'_>) -> Result<Watch, BrotError> {
        if let Some(p) = &w.runner {
            match liveness::process_exit(runner.live, p.pid, Some(&p.started)) {
                Ok(None) => return Ok(w),
                Err(e) => {
                    return Err(changed(format!(
                        "runner liveness unknown: {e}. Never replay"
                    )));
                }
                Ok(Some(_)) => {}
            }
        }
        store::write(self.store, |tx| {
            let mut current = get(tx, &w.id)?;
            if current.state == State::Running {
                self.save(
                    tx,
                    &mut current,
                    State::Uncertain,
                    "runner lost after claim. Inspect receipts and effects. Never replay",
                )?;
            }
            Ok(current)
        })
    }

    fn deliver(
        &self,
        w: &mut Watch,
        runner: &Runner<'_>,
        expires: jiff::Timestamp,
    ) -> Result<(State, String), BrotError> {
        let event = w.event.clone().ok_or_else(|| changed("missing event"))?;
        if self.clock.now() >= expires {
            return Ok((State::Expired, "expired after claim, no action".into()));
        }
        match w.action.clone() {
            Delivery::Record => Ok((State::Completed, event)),
            Delivery::Cleanup { pair } => {
                let caller = w.owner()?;
                let id = w.id.clone();
                let mut results = Vec::new();
                pair.deliver(
                    self,
                    runner,
                    &caller,
                    expires,
                    (&id, w.named_session()),
                    |result| {
                        let reason = format!("{} {}", result["id"], result["outcome"]);
                        results.push(result);
                        w.result = Some(json!({"clean":results}));
                        store::write_record(self.store, |tx| {
                            self.save(tx, w, State::Running, &reason)
                        })
                    },
                )?;
                let effect = if results.len() == 2 {
                    "worktree archived and local branch backed up and removed"
                } else {
                    "worktree archived"
                };
                Ok((State::Completed, format!("{event}, {effect}")))
            }
            Delivery::Callback {
                argv,
                timeout,
                digest,
                cwd,
                event_stdin,
            } => {
                let host = runner
                    .host
                    .ok_or_else(|| changed("callback runner unavailable"))?;
                if w.policy.source != "human"
                    || w.policy.session.is_some()
                    || !(1..=600).contains(&timeout)
                    || program_digest(runner.clean.at, &argv)? != digest
                    || Directory::bind(self.ports.fs, &cwd.path)? != cwd
                {
                    return Err(changed(
                        "callback approval, executable or working directory changed",
                    ));
                }
                let callback = host.prepare_callback(
                    &argv,
                    digest,
                    &cwd.path,
                    crate::ports::FileId {
                        dev: cwd.dev,
                        ino: cwd.ino,
                    },
                )?;
                if let Some(reason) = w.blocked(self, runner)? {
                    return Err(changed(reason));
                }
                if w.session_requirement().is_some()
                    && !matches!(self.trigger(w, runner)?, Decision::Observed(_))
                {
                    return Err(changed(
                        "session or process requirement no longer satisfied",
                    ));
                }
                let data=event_stdin.then(||format!("{}\n",json!({"v":1,"watch":w.id,"event":event,"trigger":w.trigger,"path":w.unused})));
                if self.clock.now() >= expires {
                    return Ok((State::Expired, "expired before callback, no action".into()));
                }
                let run = callback(std::time::Duration::from_secs(timeout.into()), data);
                let state = if run.exit == CommandExit::Code(0) {
                    State::Completed
                } else {
                    State::Failed
                };
                w.result = Some(crate::cloud::command_detail(&argv, &run, "watch-callback"));
                Ok((state, format!("{event}, callback {:?}", run.exit)))
            }
        }
    }

    fn trigger(&self, w: &Watch, runner: &Runner<'_>) -> Result<Decision, BrotError> {
        let session = if let Some(condition) = w.session_requirement() {
            let id = SessionId(condition.session);
            let row = store::read(self.store, |r| r.session(id))?.ok_or_else(|| not_found(id))?;
            if row.started_at != condition.started {
                return Err(changed(format!("{id} changed")));
            }
            if row.liveness != Liveness::Ended {
                return Ok(Decision::Wait(format!("awaiting explicit end of {id}")));
            }
            format!("{id} ended")
        } else {
            String::new()
        };
        let event = match &w.trigger {
            Trigger::Processes { processes, any, .. } => {
                let mut exits = Vec::new();
                for p in processes {
                    if let Some(reason) = p
                        .exit_reason(runner)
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
                if !session.is_empty() {
                    exits.push(session);
                }
                format!("{} (exit status unknown)", exits.join(", "))
            }
            Trigger::Lifecycle(_) => {
                return Err(changed(
                    "lifecycle observation requires its own record transaction",
                ));
            }
            Trigger::SessionEnded(_) => session,
            Trigger::Unused => "directory unused".to_owned(),
        };
        Ok(Decision::Observed(event))
    }

    fn evaluate_watch(
        &self,
        w: &mut Watch,
        runner: &Runner<'_>,
        window: &mut SampleWindow,
    ) -> Result<Decision, BrotError> {
        store::read(self.store, |r| w.verify_binding(runner, r))?;
        if w.event.is_none() {
            let due = w
                .policy
                .trigger_deadline
                .as_deref()
                .map(str::parse::<jiff::Timestamp>)
                .transpose()
                .map_err(invalid)?;
            if due.is_some_and(|t| self.clock.now() >= t) {
                if !w.policy.evaluate_on_timeout {
                    return Ok(Decision::TimedOut);
                }
                w.event = Some("trigger timeout, evaluate approved cleanup".into());
            } else if !matches!(w.trigger, Trigger::Unused) {
                match self.trigger(w, runner)? {
                    Decision::Observed(event) => w.event = Some(event),
                    other => return Ok(other),
                }
            }
        }
        if let Some(obj) = &w.registered
            && inspect::Registered::bind(self, ObjectId(obj.id))? != *obj
        {
            return Err(changed("worktree changed since observation request"));
        }
        w.observation = w.observe(self, runner)?;
        if let Some(reason) = w.observation.as_ref().and_then(|o| o.reason.clone()) {
            window.clear();
            return Ok(Decision::Wait(reason));
        }
        if let Some(seconds) = w.unused_for
            && !window.ready(seconds, self.clock.now())
        {
            return Ok(Decision::Wait(format!(
                "sampling unused directory for {seconds}s"
            )));
        }
        w.event.get_or_insert_with(|| "directory unused".into());
        if w.policy.check_on_trigger
            && let Delivery::Cleanup { pair } = &w.action
        {
            pair.revalidate(self, runner, &w.owner()?)?;
            // Planning can take time. If another user appeared, continue
            // waiting without taking a delivery claim.
            w.observation = w.observe(self, runner)?;
            if let Some(reason) = w.observation.as_ref().and_then(|o| o.reason.clone()) {
                window.clear();
                return Ok(Decision::Wait(reason));
            }
        }
        Ok(Decision::Ready)
    }
}

enum Decision {
    Expire,
    TimedOut,
    Hold(String),
    Wait(String),
    Observed(String),
    Ready,
}

/// Stored cleanup association for read-only status and object inspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub id: String,
    pub state: State,
    pub reason: String,
    pub expires_at: String,
}

pub(super) fn by_object(
    r: &dyn StoreRead,
) -> Result<std::collections::BTreeMap<ObjectId, Vec<Summary>>, BrotError> {
    let mut index = std::collections::BTreeMap::<ObjectId, Vec<Summary>>::new();
    for n in 1..=count(r)? {
        let w = get(r, &format!("watch_{n}"))?;
        for target in w.objects() {
            index
                .entry(target.parse().map_err(invalid)?)
                .or_default()
                .push(Summary {
                    id: w.id.clone(),
                    state: w.state,
                    reason: w.reason.clone(),
                    expires_at: w.policy.expires_at.clone(),
                });
        }
    }
    Ok(index)
}
