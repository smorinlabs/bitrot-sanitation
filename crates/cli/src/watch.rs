//! Watches are driven only by explicit commands. No maintenance or hook dispatch.
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bitrot_sanitation_core::clean::{RefusalKey, overrides::OverrideFlags};
use bitrot_sanitation_core::config::DurationValue;
use bitrot_sanitation_core::context::ResolvedContext;
use bitrot_sanitation_core::model::{BlockerId, ObjectId, SessionId, Source};
use bitrot_sanitation_core::ports::Ports;
use bitrot_sanitation_core::service::Services;
use bitrot_sanitation_core::service::watch::{Add, Lifecycle, Runner, State, Watch};
use bitrot_sanitation_core::{BrotError, ErrorCode};
use clap::{Args, Subcommand};
use serde_json::json;

use crate::{OutputFormat, Runtime, UnmigratedStore, render};

#[derive(Debug, Subcommand)]
pub enum WatchCmd {
    /// Arm a one-shot watch and wait in the foreground. Default action records the event
    #[command(after_help = "Examples:
  brot watch create --path-unused ./build-output --detach
  brot watch inspect --object obj_12
  brot watch create --object-unused obj_12 --unused-for 10s --detach
  brot watch wait watch_1 --timeout 5m -o json
  brot watch create --blocker-cleared blk_1 --detach
  brot watch create --handoff-completed obj_1 --worker ses_2 --detach
  brot watch create --pr-merged obj_3 --head <full-commit-id> --detach
  brot watch create --pid 123 --pid 456 --all --detach
  brot watch create --session-ended ses_2 --path-unused /tmp/build
  brot watch create --session-ended ses_2 --action clean --object obj_1 --dry-run
  brot watch create --pid 123 --exec /usr/bin/printf --yes -- '%s' done

Use one lifecycle trigger alone with the default record action.
--blocker-cleared observes a new check or resolution. It never runs the check.
--handoff-completed needs an existing assignment and a new report from its worker.
--pr-merged reads evidence saved by authorized brot reconcile network checks.
The watch never queries GitHub. A closed PR alone cannot confirm a merge.

Combine --pid and --session-ended to require both. --any applies only to PIDs.
Add --path-unused or record-only --object-unused to wait for other users too.
Use the returned ID with watch wait. Exit 124 leaves the watch running.
Never block on a session or directory your own caller must release.
Process exit gives no exit status. A shell can leave the directory without exiting.
Native cleanup always checks the worktree. Start outside it and review --dry-run.
Use --detach when waiting for your own session. Inspect the returned ID with watch view.
Changing --check-at never disables native cleanup safeguards. Watches expire in 1h by default.")]
    Create(Box<Create>),
    /// Inspect current directory or registered worktree users without creating a watch
    Inspect {
        #[arg(long, required_unless_present = "object", conflicts_with = "object")]
        path: Option<PathBuf>,
        #[arg(long, required_unless_present = "path")]
        object: Option<ObjectId>,
    },
    /// Compare saved state with a fresh observation. Never dispatch an action
    Explain { id: String },
    /// Block for an existing runner's result. Local timeout exits 124 without cancelling or delivering
    Wait {
        id: String,
        /// How long this caller waits, independently of watch expiry (1s to 24h)
        #[arg(long, default_value = "5m")]
        timeout: String,
    },
    /// List pending watches without polling or dispatching
    List {
        /// Include terminal watches
        #[arg(long)]
        all: bool,
        /// Select a lifecycle state, including terminal states
        #[arg(long)]
        state: Option<String>,
        #[arg(long)]
        pid: Option<i64>,
        #[arg(long)]
        object: Option<ObjectId>,
    },
    /// Inspect the saved trigger, conditions, action, policy and receipts
    #[command(visible_alias = "show")]
    View { id: String },
    /// Read transition and action receipts, optionally for a single watch
    History {
        id: Option<String>,
        /// Include only receipts in this state
        #[arg(long)]
        outcome: Option<String>,
        /// Limit to the last duration, for example 2h
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        object: Option<ObjectId>,
    },
    /// Preview current native cleanup evidence for an unclaimed watch without writing
    Review { id: String },
    /// Re-arm a held, unclaimed cleanup using the original owner and deadline
    Approve {
        id: String,
        #[arg(long)]
        expect_plan: String,
        #[arg(short = 'y', long, required = true)]
        yes: bool,
    },
    /// Cancel before delivery is claimed
    Cancel { id: String },
    /// Poll until delivery, hold, cancellation or expiry. Never replay a claim
    Run {
        id: String,
        /// Evaluate once. This can execute the action. Use view to inspect saved state
        #[arg(long, conflicts_with = "detach")]
        once: bool,
        /// Start an independent bounded process
        #[arg(long)]
        detach: bool,
    },
}

#[derive(Debug, Args)]
pub struct Create {
    /// Optional descriptive label
    #[arg(long)]
    name: Option<String>,
    /// Bind a live PID to its start time. Repeat to wait for all exits
    #[arg(long)]
    pid: Vec<i64>,
    /// Trigger on the first exit among multiple PIDs
    #[arg(long, requires = "pid")]
    any: bool,
    /// Require all watched processes to exit (default)
    #[arg(long, requires = "pid", conflicts_with = "any")]
    all: bool,
    /// Observe an explicit end for a registered session. Does not select its PID
    #[arg(long, value_name = "ses_N")]
    session_ended: Option<SessionId>,
    /// Record a new resolution or successful check of this open blocker
    #[arg(long, value_name = "blk_N")]
    blocker_cleared: Option<BlockerId>,
    /// Record a new completion report for the current explicit assignment
    #[arg(
        long,
        requires = "worker",
        conflicts_with = "blocker_cleared",
        value_name = "obj_N"
    )]
    handoff_completed: Option<ObjectId>,
    /// Require a report by exactly this assigned session
    #[arg(long, requires = "handoff_completed", value_name = "ses_N")]
    worker: Option<SessionId>,
    /// Record a verified merge of the reviewed commit from a new reconciliation
    #[arg(long, requires="head", conflicts_with_all=["blocker_cleared","handoff_completed"], value_name="obj_N")]
    pr_merged: Option<ObjectId>,
    /// Full reviewed source commit ID of this pull request
    #[arg(long, requires = "pr_merged", value_name = "COMMIT")]
    head: Option<String>,
    /// Wait for a clear session and process check under DIR, even on the first poll
    #[arg(long, value_name = "DIR")]
    path_unused: Option<PathBuf>,
    /// Record when a registered linked worktree and its private Git directory are free
    #[arg(long,conflicts_with_all=["path_unused","exec"],value_name="obj_N")]
    object_unused: Option<ObjectId>,
    /// Require clear samples spanning this interval. Restarts and busy samples reset it
    #[arg(long, value_name = "DURATION")]
    unused_for: Option<String>,
    /// Retry an identical registration under the same caller without creating another watch
    #[arg(long, value_name = "KEY")]
    idempotency_key: Option<String>,
    /// Hard deadline from creation, at most 24h
    #[arg(long, default_value = "1h")]
    expires_in: String,
    /// Earlier deadline for observing the trigger
    #[arg(long)]
    trigger_timeout: Option<String>,
    /// Record with no action, or evaluate approved cleanup even without the event. Guards still apply
    #[arg(long,requires="trigger_timeout",value_parser=["record","evaluate"])]
    on_timeout: Option<String>,
    /// Record an event or use native object cleanup
    #[arg(long,value_parser=["record","clean"],conflicts_with="exec")]
    action: Option<String>,
    /// Worktree to archive. Repeat for its local branch to back up and remove
    #[arg(long, requires = "action")]
    object: Vec<ObjectId>,
    /// Preliminary objection checks for cleanup. Native safety checks always run
    #[arg(long,value_parser=["both","create","trigger","never"],conflicts_with_all=["no_check_on_create","no_check_on_trigger"])]
    check_at: Option<String>,
    /// Defer the preliminary registration check
    #[arg(long)]
    no_check_on_create: bool,
    /// Skip the extra preliminary check before claiming delivery
    #[arg(long)]
    no_check_on_trigger: bool,
    /// Human terminal authorization for a specific reviewed refusal
    #[arg(long, conflicts_with = "force_agent")]
    force: bool,
    /// Owner agent authorization for a specific reviewed refusal
    #[arg(long)]
    force_agent: bool,
    /// Only BROT506:escaping-symlink is accepted. It is no longer needed
    #[arg(long = "override", value_name = "KEY")]
    overrides: Vec<RefusalKey>,
    /// Required explanation for a scoped override
    #[arg(long)]
    reason: Option<String>,
    /// Preview without writing or starting a runner
    #[arg(long,conflicts_with_all=["detach","expect_plan","yes"])]
    dry_run: bool,
    /// Bind cleanup to this exact watch preview
    #[arg(long, requires = "yes", value_name = "FINGERPRINT")]
    expect_plan: Option<String>,
    /// Human terminal only. No shell expansion. Pass literal arguments after --.
    /// Arguments and output are logged. Never include credentials.
    #[arg(long, value_name = "PROGRAM")]
    exec: Option<PathBuf>,
    /// Fixed callback directory (default /)
    #[arg(long, requires = "exec")]
    cwd: Option<PathBuf>,
    /// Send one JSON event to callback stdin (otherwise closed)
    #[arg(long, requires = "exec")]
    event_stdin: bool,
    /// Callback runtime limit (default 30s, maximum 10m)
    #[arg(long, requires = "exec")]
    timeout: Option<String>,
    /// Authorize the exact action
    #[arg(short = 'y', long)]
    yes: bool,
    /// Start a bounded runner independent of this terminal
    #[arg(long, conflicts_with = "no_start")]
    detach: bool,
    /// Save only. Use watch run to start
    #[arg(long)]
    no_start: bool,
    /// Literal callback arguments
    #[arg(last = true, requires = "exec")]
    args: Vec<String>,
}

fn usage(message: &str) -> BrotError {
    BrotError::new(ErrorCode::Usage, message)
}
fn seconds(text: &str) -> Result<u32, BrotError> {
    if let Ok(n) = text.parse::<u32>() {
        return Ok(n);
    }
    let d = DurationValue::from_flag(text)?.duration;
    if d.subsec_nanos() != 0 {
        return Err(usage("use whole seconds"));
    }
    d.as_secs()
        .try_into()
        .map_err(|_| usage("duration out of range"))
}

impl Create {
    fn add(
        &self,
        rt: &Runtime<'_>,
        ctx: &ResolvedContext,
        svc: &Services<'_>,
        runner: &Runner<'_>,
        explicit: Option<&Path>,
    ) -> Result<Watch, BrotError> {
        let absolute = |p: &PathBuf| {
            if p.to_str().is_none() {
                return Err(usage("watch paths must be UTF-8"));
            }
            if p.is_absolute() {
                Ok(p.clone())
            } else {
                rt.env
                    .cwd
                    .as_ref()
                    .map(|cwd| cwd.join(p))
                    .ok_or_else(|| usage("cannot resolve relative path"))
            }
        };
        let clean = self.action.as_deref() == Some("clean");
        if clean && !(1..=2).contains(&self.object.len()) {
            return Err(usage(
                "clean needs --object WORKTREE [--object LOCAL_BRANCH]",
            ));
        }
        if !clean
            && (!self.object.is_empty()
                || self.check_at.is_some()
                || self.no_check_on_create
                || self.no_check_on_trigger)
        {
            return Err(usage(
                "objects and preliminary checks require --action clean",
            ));
        }
        let path = self.path_unused.as_ref().map(absolute).transpose()?;
        let cwd = self.cwd.as_ref().map(absolute).transpose()?;
        let callback = self.exec.as_ref().map(absolute).transpose()?.map(|p| {
            std::iter::once(p.display().to_string())
                .chain(self.args.iter().cloned())
                .collect()
        });
        let check = self.check_at.as_deref().unwrap_or("both");
        svc.watch_add(
            ctx,
            runner,
            &Add {
                lifecycle: self
                    .blocker_cleared
                    .map(Lifecycle::BlockerCleared)
                    .or_else(|| {
                        self.handoff_completed
                            .zip(self.worker)
                            .map(|(id, s)| Lifecycle::HandoffCompleted(id, s))
                    })
                    .or_else(|| {
                        self.pr_merged
                            .zip(self.head.as_deref())
                            .map(|(id, head)| Lifecycle::PrMerged(id, head))
                    }),
                pids: &self.pid,
                any: self.any,
                session_ended: self.session_ended,
                unused: path.as_deref(),
                object_unused: self.object_unused,
                unused_for: self.unused_for.as_deref().map(seconds).transpose()?,
                idempotency_key: self.idempotency_key.as_deref(),
                name: self.name.as_deref(),
                expires_in: seconds(&self.expires_in)?,
                trigger_timeout: self.trigger_timeout.as_deref().map(seconds).transpose()?,
                evaluate_on_timeout: self.on_timeout.as_deref() == Some("evaluate"),
                check_on_create: !self.no_check_on_create && matches!(check, "both" | "create"),
                check_on_trigger: !self.no_check_on_trigger && matches!(check, "both" | "trigger"),
                flags: OverrideFlags {
                    force: self.force,
                    force_agent: self.force_agent,
                    reason: self.reason.as_deref(),
                    overrides: &self.overrides,
                    human: ctx.caller.source == Source::Human,
                    stdin_tty: ctx.stdin_tty,
                },
                callback,
                callback_cwd: cwd.as_deref(),
                event_stdin: self.event_stdin,
                timeout: seconds(self.timeout.as_deref().unwrap_or("30s"))?,
                clean: clean.then_some(self.object.as_slice()),
                dry_run: self.dry_run,
                expect_plan: self.expect_plan.as_deref(),
                yes: self.yes,
                cwd: rt.env.cwd.as_deref(),
                config: explicit,
            },
        )
    }
}

pub enum Response {
    Rows(Vec<Watch>),
    Observation(serde_json::Value),
}

pub fn run(
    cmd: &WatchCmd,
    rt: &Runtime<'_>,
    ctx: &ResolvedContext,
    explicit: Option<&Path>,
) -> Result<Response, BrotError> {
    let preview = matches!(cmd,WatchCmd::Create(a) if a.dry_run);
    if let Some(e) = rt.clean_error
        && matches!(
            cmd,
            WatchCmd::Run { .. }
                | WatchCmd::Create(_)
                | WatchCmd::Approve { .. }
                | WatchCmd::Review { .. }
        )
    {
        return Err(e.clone());
    }
    let runner = Runner {
        live: rt.liveness,
        host: rt.watch_host,
        clean: rt.clean,
        forge: rt.forge,
        load_config: rt.load_config,
    };
    let store = match cmd {
        WatchCmd::Create(_) if !preview => (rt.open_store)()?,
        _ => {
            let open = if preview
                || matches!(
                    cmd,
                    WatchCmd::List { .. }
                        | WatchCmd::History { .. }
                        | WatchCmd::View { .. }
                        | WatchCmd::Review { .. }
                        | WatchCmd::Inspect { .. }
                        | WatchCmd::Explain { .. }
                        | WatchCmd::Wait { .. }
                ) {
                rt.open_read_only
            } else {
                rt.open_unmigrated
            };
            match open()? {
                UnmigratedStore::Current(store) => store,
                UnmigratedStore::Behind(v) => {
                    return Err(crate::db_behind(v, (rt.database_facts)().latest));
                }
                UnmigratedStore::Missing if preview || matches!(cmd, WatchCmd::Inspect { .. }) => {
                    std::sync::Arc::new(bitrot_sanitation_core::store::InMemoryStore::default())
                }
                UnmigratedStore::Missing
                    if matches!(
                        cmd,
                        WatchCmd::List { .. } | WatchCmd::History { id: None, .. }
                    ) =>
                {
                    return Ok(Response::Rows(Vec::new()));
                }
                UnmigratedStore::Missing => {
                    return Err(BrotError::new(ErrorCode::NotFound, "no saved watches"));
                }
            }
        }
    };
    let svc = Services {
        store: store.as_ref(),
        types: rt.types,
        ports: Ports {
            fs: rt.fs,
            git: rt.git,
        },
        clock: rt.clock,
        host: rt.host,
    };
    let report = match cmd {
        WatchCmd::Inspect { path, object } => {
            Some(svc.watch_inspect(&runner, path.as_deref(), *object)?)
        }
        WatchCmd::Explain { id } => Some(svc.watch_explain(&runner, id)?),
        _ => None,
    };
    if let Some(report) = report {
        return Ok(Response::Observation(report));
    }
    run_watch(cmd, rt, ctx, explicit, preview, svc, runner).map(Response::Rows)
}

fn run_watch(
    cmd: &WatchCmd,
    rt: &Runtime<'_>,
    ctx: &ResolvedContext,
    explicit: Option<&Path>,
    preview: bool,
    svc: Services<'_>,
    runner: Runner<'_>,
) -> Result<Vec<Watch>, BrotError> {
    let (id, once, detach) = match cmd {
        WatchCmd::Inspect { .. } | WatchCmd::Explain { .. } => {
            return Err(usage("inspection expects read-only mode"));
        }
        WatchCmd::Wait { id, timeout } => {
            let limit = seconds(timeout)?;
            if !(1..=86400).contains(&limit) {
                return Err(usage("wait timeout must be 1s to 24h"));
            }
            let until = Instant::now() + Duration::from_secs(limit.into());
            loop {
                if let Some(code) = rt.clean.signals.pending() {
                    return Err(BrotError::new(code, "wait interrupted. Watch unchanged"));
                }
                let rows = svc.watches(Some(id))?;
                if !rows.iter().any(waiting) || Instant::now() >= until {
                    return Ok(rows);
                }
                std::thread::sleep(
                    until
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(250)),
                );
            }
        }
        WatchCmd::List {
            all,
            state,
            pid,
            object,
        } => {
            let mut rows = svc.watches(None)?;
            rows.retain(|w| {
                state.as_ref().map_or(
                    *all || w.state.pending() || matches!(w.state, State::Running | State::Held),
                    |s| json!(w.state) == *s,
                ) && pid.is_none_or(|p| w.watches_pid(p))
                    && object.is_none_or(|o| w.objects().contains(&o.to_string()))
            });
            return Ok(rows);
        }
        WatchCmd::History {
            id,
            outcome,
            since,
            object,
        } => {
            let mut rows = svc.watches(id.as_deref())?;
            let cutoff = since
                .as_ref()
                .map(|s| DurationValue::from_flag(s))
                .transpose()?
                .map(|d| {
                    rt.clock
                        .now()
                        .checked_sub(d.duration)
                        .map(bitrot_sanitation_core::model::format_ts)
                        .map_err(|_| usage("duration out of range"))
                })
                .transpose()?;
            for w in &mut rows {
                w.history.retain(|e| {
                    outcome.as_ref().is_none_or(|s| e["state"] == *s)
                        && cutoff.as_ref().is_none_or(|t| e["at"].as_str() >= Some(t))
                });
            }
            rows.retain(|w| {
                !w.history.is_empty() && object.is_none_or(|o| w.objects().contains(&o.to_string()))
            });
            return Ok(rows);
        }
        WatchCmd::View { id } => return svc.watches(Some(id)),
        WatchCmd::Review { id } => return svc.watch_review(id, &runner).map(|w| vec![w]),
        WatchCmd::Approve {
            id, expect_plan, ..
        } => {
            return svc
                .watch_approve(id, ctx, &runner, expect_plan, rt.env.cwd.as_deref())
                .map(|w| vec![w]);
        }
        WatchCmd::Create(a) => {
            let w = a.add(rt, ctx, &svc, &runner, explicit)?;
            if a.no_start || preview || w.replayed {
                return Ok(vec![w]);
            }
            (w.id, false, a.detach)
        }
        WatchCmd::Cancel { id } => return svc.watch_cancel(id, ctx).map(|w| vec![w]),
        WatchCmd::Run { id, once, detach } => (id.clone(), *once, *detach),
    };
    if detach {
        let rows = svc.watches(Some(&id))?;
        if rows.iter().any(|w| w.state.pending()) {
            rt.watch_host
                .ok_or_else(|| BrotError::new(ErrorCode::Io, "runner unavailable"))?
                .detach(&id, &rt.clean.env.db_file)?;
        }
        return Ok(rows);
    }
    let start = Instant::now();
    let mut window = Default::default();
    loop {
        if let Some(code) = rt.clean.signals.pending() {
            return Err(BrotError::new(code, "runner interrupted"));
        }
        let w = svc.watch_tick(&id, &runner, &mut window)?;
        if once || !waiting(&w) {
            return Ok(vec![w]);
        }
        if start.elapsed() >= Duration::from_secs(86400) {
            return Err(BrotError::new(
                ErrorCode::TargetChanged,
                "watch still in progress after 24 hours",
            ));
        }
        let poll = Duration::from_secs(1);
        if w.state == State::Running {
            std::thread::sleep(poll);
            continue;
        }
        if let Some(mut events) = w.subscribe(&runner) {
            let until = Instant::now() + w.wake_after(rt.clock.now())?;
            loop {
                let remaining = until
                    .saturating_duration_since(Instant::now())
                    .min(w.wake_after(rt.clock.now())?);
                if remaining.is_zero() || rt.clean.signals.pending().is_some() {
                    break;
                }
                match events.wait(poll.min(remaining)) {
                    Ok(true) => break,
                    Ok(false) => {}
                    Err(_) => {
                        std::thread::sleep(
                            poll.min(until.saturating_duration_since(Instant::now())),
                        );
                        break;
                    }
                }
                if !svc
                    .watches(Some(&id))?
                    .first()
                    .is_some_and(|other| w.same_wait(other))
                {
                    break;
                }
            }
        } else {
            std::thread::sleep(poll);
        }
    }
}

pub fn print_observation(
    report: &serde_json::Value,
    format: OutputFormat,
    out: &mut dyn Write,
) -> io::Result<()> {
    if matches!(format, OutputFormat::Json | OutputFormat::Jsonl) {
        return render::json_line(out, report);
    }
    let evidence = &report["usage"];
    if format == OutputFormat::Name {
        return render::row!(
            out,
            "{}",
            report["id"]
                .as_str()
                .or(evidence["status"].as_str())
                .unwrap_or_default()
        );
    }
    if let Some(id) = report["id"].as_str() {
        render::row!(
            out,
            "{}  saved {}  {}  expires {}{}",
            id,
            report["saved_state"].as_str().unwrap_or_default(),
            report["saved_reason"].as_str().unwrap_or_default(),
            report["expires_at"].as_str().unwrap_or_default(),
            if report["past_expiry"] == true {
                " (elapsed)"
            } else {
                ""
            }
        )?;
        if let Some(interval) = report["unused_for"].as_u64() {
            render::row!(out, "required clear interval  {interval}s")?;
        }
        render::row!(
            out,
            "trigger  {}",
            report["trigger"].as_str().unwrap_or_default()
        )?;
    }
    if !evidence.is_null() {
        render::row!(
            out,
            "{}  {}  observed {}",
            evidence["status"].as_str().unwrap_or_default(),
            evidence["directory"]["path"].as_str().unwrap_or_default(),
            report["observed_at"].as_str().unwrap_or_default()
        )?;
        if let Some(why) = evidence["reason"].as_str() {
            render::row!(out, "  {why}")?;
        }
        if let Some(users) = evidence["users"].as_array() {
            for user in users {
                render::row!(
                    out,
                    "  {}  {}  {}",
                    user["session"]
                        .as_str()
                        .map_or_else(|| format!("PID {}", user["pid"]), str::to_owned),
                    user["kind"].as_str().unwrap_or_default(),
                    user["resource"].as_str().unwrap_or_default()
                )?;
            }
        }
        if evidence["omitted"].as_u64().unwrap_or(0) > 0 {
            render::row!(out, "  {} more users", evidence["omitted"])?;
        }
    }
    render::row!(
        out,
        "Visible use only. Inspection never authorizes cleanup."
    )
}

fn waiting(w: &Watch) -> bool {
    w.state.pending() || w.state == State::Running
}
pub fn print(
    cmd: &WatchCmd,
    rows: &[Watch],
    format: OutputFormat,
    out: &mut dyn Write,
) -> io::Result<()> {
    if let WatchCmd::Wait { timeout, .. } = cmd
        && let Some(w) = rows.first()
    {
        let outcome = if waiting(w) { "timed-out" } else { "finished" };
        if matches!(format, OutputFormat::Json | OutputFormat::Jsonl) {
            return render::json_line(
                out,
                &json!({"v":1,"wait":{"outcome":outcome,"timeout":timeout},"watch":w}),
            );
        }
        if format == OutputFormat::Table && waiting(w) {
            render::row!(out, "Wait timed out after {timeout}. Watch unchanged.")?;
        }
    }
    let history = matches!(cmd, WatchCmd::History { .. });
    let list = matches!(cmd, WatchCmd::List { .. });
    if format == OutputFormat::Json {
        return if history {
            let receipts = rows.iter().flat_map(|w| &w.history).collect::<Vec<_>>();
            render::json_line(out, &json!({"v":1,"history":receipts}))
        } else if list {
            render::json_line(out, &json!({"v":1,"watches":rows}))
        } else {
            render::json_line(out, &json!({"v":1,"watch":rows.first()}))
        };
    }
    for w in rows {
        if history && format != OutputFormat::Name {
            for e in &w.history {
                if format == OutputFormat::Jsonl {
                    render::json_line(out, e)?;
                } else {
                    render::row!(
                        out,
                        "{}  {}  {}  {}",
                        w.id,
                        e["at"].as_str().unwrap_or_default(),
                        e["state"].as_str().unwrap_or_default(),
                        e["reason"].as_str().unwrap_or_default()
                    )?;
                    if !e["result"].is_null() {
                        render::row!(out, "  result  {}", e["result"])?;
                    }
                }
            }
            continue;
        }
        match format {
            OutputFormat::Json | OutputFormat::Jsonl => render::json_line(out, w)?,
            OutputFormat::Name => render::row!(out, "{}", w.id)?,
            OutputFormat::Table => {
                let v = json!(w);
                render::row!(
                    out,
                    "{}  {}  {}  {}  expires {}",
                    w.id,
                    w.name.as_deref().unwrap_or_default(),
                    v["state"].as_str().unwrap_or_default(),
                    w.reason,
                    v["policy"]["expires_at"].as_str().unwrap_or_default()
                )?;
                if !list {
                    details(w, &v, out)?;
                }
            }
        }
    }
    Ok(())
}

pub fn exit(cmd: &WatchCmd, rows: &[Watch], format: OutputFormat) -> Result<(), crate::CliError> {
    if matches!(
        cmd,
        WatchCmd::Create(_) | WatchCmd::Run { .. } | WatchCmd::Wait { .. }
    ) && let Some(w) = rows.first()
    {
        let (status, code) = match w.state {
            _ if matches!(cmd, WatchCmd::Wait { .. }) && waiting(w) => {
                (124, ErrorCode::TargetChanged)
            }
            State::Cancelled if matches!(cmd, WatchCmd::Wait { .. }) => {
                (5, ErrorCode::TargetChanged)
            }
            State::Failed | State::Partial => (1, ErrorCode::ExternalTool),
            State::Expired | State::TimedOut | State::Held | State::Uncertain => {
                (5, ErrorCode::TargetChanged)
            }
            _ => return Ok(()),
        };
        return Err(crate::CliError::Reported {
            error: BrotError::new(code, &w.reason),
            format,
            exit: Some(status),
            emit_stderr: format == OutputFormat::Name,
        });
    }
    Ok(())
}

pub(crate) fn summaries(
    object: ObjectId,
    items: &[bitrot_sanitation_core::service::watch::Summary],
    out: &mut dyn Write,
) -> io::Result<()> {
    for item in items {
        render::row!(
            out,
            "  {} for {}  {}  {}",
            item.id,
            object,
            json!(item.state).as_str().unwrap_or_default(),
            item.reason
        )?;
    }
    Ok(())
}

fn details(w: &Watch, v: &serde_json::Value, out: &mut dyn Write) -> io::Result<()> {
    let policy = &v["policy"];
    let owner = policy["session"]
        .as_i64()
        .map(|id| format!(" ses_{id}"))
        .unwrap_or_default();
    render::row!(
        out,
        "  owner  {}{}  revision {}",
        policy["source"].as_str().unwrap_or_default(),
        owner,
        v["revision"]
    )?;
    let trigger = &v["trigger"];
    if let Some(event) = trigger["event"].as_str() {
        render::row!(
            out,
            "  trigger  {event}  {}  after act_{}",
            trigger["object"].as_str().unwrap_or_default(),
            trigger["after"]
        )?;
        for field in ["blocker", "worker", "assignment", "url", "head"] {
            if let Some(value) = trigger[field].as_str() {
                render::row!(out, "    {field}  {value}")?;
            }
        }
    }
    if let Some(processes) = trigger["processes"].as_array() {
        let mode = if trigger["any"] == true { "any" } else { "all" };
        render::row!(out, "  trigger  {mode} process exits (status unknown)")?;
        for p in processes {
            render::row!(
                out,
                "    PID {}  started {}",
                p["pid"],
                p["started"].as_str().unwrap_or_default()
            )?;
        }
    }
    let session = if trigger["requires_session"].is_null() {
        trigger
    } else {
        &trigger["requires_session"]
    };
    if let Some(id) = session["session"].as_i64() {
        render::row!(out, "  trigger  ses_{id} ends")?;
    }
    if let Some(pid) = session["harness_process"]["pid"].as_i64() {
        render::row!(
            out,
            "  recorded agent PID {pid}  started {}  {}  session end required",
            session["harness_process"]["started"]
                .as_str()
                .unwrap_or_default(),
            if session["harness_process"]["shared"] == true {
                "shared"
            } else {
                "exclusive use unproven"
            }
        )?;
    }
    if w.replayed {
        render::row!(
            out,
            "  existing registration returned. No new runner started."
        )?;
    }
    if let Some(path) = v["unused"]["path"].as_str() {
        render::row!(out, "  requires unused directory  {path}")?;
    }
    if let Some(t) = policy["trigger_deadline"].as_str() {
        let mode = if policy["evaluate_on_timeout"] == true {
            "evaluate cleanup even without this trigger. All use checks remain mandatory"
        } else {
            "record, no action"
        };
        render::row!(out, "  trigger deadline  {t}  {mode}")?;
    }
    if let Some(dir) = v["registered"]["directory"]["path"].as_str() {
        render::row!(
            out,
            "  observe obj_{}  {dir} and private Git directory",
            v["registered"]["id"]
        )?;
    }
    if let Some(seconds) = v["unused_for"].as_u64() {
        render::row!(out, "  continuous clear samples  {seconds}s")?;
    }
    if let Some(key) = v["idempotency_key"].as_str() {
        render::row!(out, "  idempotency key  {key}")?;
    }
    let action = &v["action"];
    if let Some(program) = action["argv"].as_array() {
        render::row!(
            out,
            "  callback  {}  runtime limit {}s",
            json!(program),
            action["timeout"]
        )?;
        render::row!(
            out,
            "  directory  {}  JSON input {}",
            action["cwd"]["path"].as_str().unwrap_or_default(),
            action["event_stdin"]
        )?;
    } else if let Some(pair) = action["pair"].as_object() {
        render::row!(
            out,
            "  archive  {}",
            pair["worktree"]["id"].as_str().unwrap_or_default()
        )?;
        if let Some(branch) = pair["branch"]["id"].as_str() {
            render::row!(out, "  then back up and delete local branch  {branch}")?;
        } else {
            render::row!(out, "  preserve local branch")?;
        }
        render::row!(
            out,
            "  branch  {}  {}",
            pair["branch_ref"].as_str().unwrap_or_default(),
            pair["tip"].as_str().unwrap_or_default()
        )?;
        render::row!(
            out,
            "  preliminary checks  create {}  trigger {}",
            policy["check_on_create"],
            policy["check_on_trigger"]
        )?;
        for field in ["objections", "links", "exception", "effects"] {
            if !pair[field].is_null() && !pair[field].as_array().is_some_and(Vec::is_empty) {
                render::row!(out, "  {field}  {}", pair[field])?;
            }
        }
    } else {
        render::row!(out, "  action  record")?;
    }
    if let Some(fp) = &w.plan_fingerprint {
        render::row!(out, "  plan_fingerprint  {fp}")?;
    }
    if !v["result"].is_null() {
        render::row!(out, "  result  {}", v["result"])?;
    }
    Ok(())
}
