//! The only command that arms or drives watches. No maintenance or hook dispatch.
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use bitrot_sanitation_core::context::ResolvedContext;
use bitrot_sanitation_core::model::SessionId;
use bitrot_sanitation_core::ports::Ports;
use bitrot_sanitation_core::service::Services;
use bitrot_sanitation_core::service::watch::{Add, State, Watch};
use bitrot_sanitation_core::{BrotError, ErrorCode};
use clap::{Args, Subcommand};
use serde_json::json;

use crate::{OutputFormat, Runtime, UnmigratedStore, render};

#[derive(Debug, Subcommand)]
pub enum WatchCmd {
    /// Save a watch. By default only record the event, and wait for an explicit run
    #[command(
        after_help = "Examples:\n  brot watch add --pid 123 --pid 456 --detach\n  brot watch add --session-ended ses_2 --unused /tmp/build"
    )]
    Add(AddArgs),
    /// List saved watches without polling or dispatching
    List,
    /// Inspect trigger, conditions, action, policy and receipts without polling
    View { id: String },
    /// Cancel a waiting watch before its delivery is claimed
    Cancel { id: String },
    /// Poll until delivery, hold, cancellation or expiry. Never replay a claim
    Run {
        id: String,
        /// Evaluate once and return, even if still waiting
        #[arg(long)]
        once: bool,
    },
}

#[derive(Debug, Args)]
pub struct AddArgs {
    /// Bind a live PID to its start time. Repeat to wait for all exits (status unknown)
    #[arg(long, conflicts_with = "session_ended")]
    pid: Vec<i64>,
    /// Trigger on the first exit among multiple PIDs
    #[arg(long, requires = "pid")]
    any: bool,
    /// Wait for a registered session to explicitly end
    #[arg(long, value_name = "ses_N")]
    session_ended: Option<SessionId>,
    /// Require an unused directory tree, alone or after the trigger
    #[arg(long, value_name = "DIR")]
    unused: Option<PathBuf>,
    /// Deadline in seconds from creation (1–86400)
    #[arg(long, default_value_t = 3600, value_name = "SECONDS")]
    expires_in: u32,
    /// Human TTY only. Fixed JSON argv with an absolute executable, no shell, from /
    #[arg(long, value_name = "JSON")]
    callback: Option<String>,
    /// Callback time limit in seconds (1–600)
    #[arg(long, requires = "callback", value_name = "SECONDS")]
    timeout: Option<u32>,
    /// Authorize the exact action
    #[arg(short = 'y', long)]
    yes: bool,
    /// Start one bounded runner independent of this terminal
    #[arg(long)]
    detach: bool,
}

pub fn run(
    cmd: &WatchCmd,
    rt: &Runtime<'_>,
    ctx: &ResolvedContext,
) -> Result<Vec<Watch>, BrotError> {
    let store = match cmd {
        WatchCmd::Add(_) => (rt.open_store)()?,
        _ => {
            let open = if matches!(cmd, WatchCmd::List | WatchCmd::View { .. }) {
                rt.open_read_only
            } else {
                rt.open_unmigrated
            };
            match open()? {
                UnmigratedStore::Current(store) => store,
                UnmigratedStore::Behind(v) => {
                    return Err(crate::db_behind(v, (rt.database_facts)().latest));
                }
                UnmigratedStore::Missing if matches!(cmd, WatchCmd::List) => return Ok(Vec::new()),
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
    let w = match cmd {
        WatchCmd::List => return svc.watches(None),
        WatchCmd::View { id } => return svc.watches(Some(id)),
        WatchCmd::Add(a) => {
            let path = a
                .unused
                .as_ref()
                .map(|p| {
                    if p.is_absolute() {
                        Ok(p.clone())
                    } else {
                        rt.env.cwd.as_ref().map(|cwd| cwd.join(p)).ok_or_else(|| {
                            BrotError::new(ErrorCode::Io, "cannot resolve relative directory")
                        })
                    }
                })
                .transpose()?;
            let w = svc.watch_add(
                ctx,
                rt.clean.at,
                &Add {
                    pids: &a.pid,
                    any: a.any,
                    session_ended: a.session_ended,
                    unused: path.as_deref(),
                    expires_in: a.expires_in,
                    callback: a.callback.as_deref(),
                    timeout: a.timeout.unwrap_or(30),
                    yes: a.yes,
                },
                rt.liveness,
            )?;
            if a.detach {
                rt.watch_host
                    .ok_or_else(|| BrotError::new(ErrorCode::Io, "runner unavailable"))?
                    .detach(&w.id, &rt.clean.env.db_file)?;
            }
            w
        }
        WatchCmd::Cancel { id } => svc.watch_cancel(id, &ctx.caller)?,
        WatchCmd::Run { id, once } => {
            let start = Instant::now();
            loop {
                if let Some(code) = rt.clean.signals.pending() {
                    return Err(BrotError::new(code, "runner interrupted"));
                }
                let w = svc.watch_tick(id, rt.liveness, rt.watch_host, rt.clean.at)?;
                if *once
                    || w.state != State::Waiting
                    || start.elapsed() >= Duration::from_secs(86400)
                {
                    break w;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
    };
    Ok(vec![w])
}

pub fn print(
    cmd: &WatchCmd,
    rows: &[Watch],
    format: OutputFormat,
    out: &mut dyn Write,
) -> io::Result<()> {
    let list = matches!(cmd, WatchCmd::List);
    if format == OutputFormat::Json && list {
        return render::json_line(out, &json!({"v":1,"watches":rows}));
    }
    for w in rows {
        match format {
            OutputFormat::Json | OutputFormat::Jsonl => render::json_line(out, w)?,
            OutputFormat::Name => render::row!(out, "{}", w.id)?,
            OutputFormat::Table => {
                let v = json!(w);
                render::row!(
                    out,
                    "{} {}  {}  expires {}",
                    w.id,
                    v["state"].as_str().unwrap_or_default(),
                    w.reason,
                    v["policy"]["expires_at"].as_str().unwrap_or_default()
                )?;
                if !list {
                    for field in ["trigger", "unused", "action", "policy", "history", "result"] {
                        if !v[field].is_null() {
                            render::row!(out, "  {field}  {}", v[field])?;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
