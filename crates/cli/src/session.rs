//! `brot session current` (fast zero-probe `whoami`) and `brot session report`
//! (single-call read-only end-of-session report built on `brot status` core;
//! `L4-INTROSPECT-STATIC`).
//!
//! Both commands are strictly read-only:
//! - `session current` performs zero writes, zero external subprocesses (`git`,
//!   `gh`, `ps`, check commands), fail-open config inspection, O(1) indexed
//!   session lookup over `open_read_only` (`Missing` -> exit 0, `Behind` ->
//!   `BROT501` exit 5), and lazy single-harness hook/config inspection through
//!   [`IntegrationReport`].
//! - `session report` reuses PR #86's read-only `brot status` core to collect
//!   status/readiness checks, scoped objects, open blockers, validation items,
//!   same-workspace orphaned objects, and held quarantine items/backup refs in
//!   one call (`Missing` -> exit 0, `Behind` -> `BROT501` exit 5).

use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

use bitrot_sanitation_core::config::Config;
use bitrot_sanitation_core::context::{ResolvedContext, SessionRef};
use bitrot_sanitation_core::harness_config::{HarnessIntegrationSummary, IntegrationReport};
use bitrot_sanitation_core::model::{
    Harness, HarnessSlug, Liveness, SessionId, Source, StartSource,
};
use bitrot_sanitation_core::ports::Ports;
use bitrot_sanitation_core::service::{
    Services, SessionReport, StatusRequest, preflight_missing_db_session_report,
};
use bitrot_sanitation_core::store::Store;
use bitrot_sanitation_core::{BrotError, ErrorCode};
use serde::Serialize;
use serde_json::{Value, json};

use crate::commands::SessionReportArgs;
use crate::render::{JSON_SCHEMA_V1, Rendered, blocker_line, json_line, object_line, row};
use crate::{Runtime, UnmigratedStore};

/// Resolved caller identity and attribution status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallerInfo {
    /// Trust / caller source (`agent`, `agent-requested`, `human`, `unattributed`).
    pub source: Source,
    /// How the caller identity was detected (`--session`, `CLAUDE_CODE_SESSION_ID`, `tty`, ...).
    pub via: &'static str,
    /// `true` when attributed to a session or a human terminal; `false` when unattributed.
    pub attributed: bool,
    /// Whether stdin is attached to a terminal.
    pub stdin_tty: bool,
}

impl CallerInfo {
    #[must_use]
    pub(crate) fn from_context(resolved: &ResolvedContext) -> Self {
        let attributed =
            resolved.caller.session.is_some() || resolved.caller.source == Source::Human;
        Self {
            source: resolved.caller.source,
            via: resolved.via.as_str(),
            attributed,
            stdin_tty: resolved.stdin_tty,
        }
    }
}

/// Calling session facts returned by `brot session current` (zero subprocess probes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CurrentSessionInfo {
    /// `ses_<n>` when registered in the database (or explicitly passed as `--session ses_<n>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<SessionId>,
    /// Harness slug (`claude-code`, `codex`, ...), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Harness-native session ID, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness_session_id: Option<String>,
    /// Whether a matching row exists in `sessions`.
    pub registered: bool,
    /// Recorded session start source (`startup`, `resume`, `clear`, ..., `unknown`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_source: Option<StartSource>,
    /// `true` when the session is registered with a non-`unknown` `start_source`
    /// (confirms the session-start hook fired without needing a write probe).
    pub start_hook_verified: bool,
    /// Stored liveness state (read directly without spawning `ps`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub liveness: Option<Liveness>,
    /// When the session started (RFC 3339 UTC).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    /// When the session ended, if ended.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    /// Timestamp of the last hook event received for this session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_event_at: Option<String>,
}

/// Read-only database status returned by `brot session current`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CurrentDatabaseInfo {
    /// Resolved path of `brot.db`.
    pub path: String,
    /// `ready`, `missing`, or `unreadable` (behind/newer schemas fail closed `BROT501`).
    pub status: &'static str,
    /// Schema version verified in `brot.db` when `status == "ready"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<i64>,
    /// Actionable code-only hint when `status != "ready"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Fail-open effective config summary returned by `brot session current`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CurrentConfigInfo {
    /// `ok` or `invalid`.
    pub status: &'static str,
    /// Fixed code-only diagnostic when `status == "invalid"` (never echoes raw TOML).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// Effective `[clean] policy`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clean_policy: Option<String>,
    /// Effective `[clean] ownership`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ownership: Option<String>,
    /// Effective `[delete] mode`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delete_mode: Option<String>,
    /// Effective `[delete.mode-by-type]` overrides in sorted order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub delete_mode_by_type: Vec<(String, String)>,
    /// Effective `[guard] mode` (or `"disabled"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guard_mode: Option<String>,
    /// Effective `[delete] auto-purge` mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_purge: Option<String>,
    /// Effective `[reconcile] mode`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reconcile_mode: Option<String>,
}

/// Pinned JSON v1 payload for `brot session current` (`whoami`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionCurrentPayload {
    /// JSON contract schema version (`1`).
    pub v: u8,
    /// Installed `brot` version.
    pub version: String,
    /// Database schema version supported by this binary.
    pub schema_version: usize,
    /// Advertised CLI capabilities.
    pub capabilities: Vec<&'static str>,
    /// Names only, when more than one harness supplies a session.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ambient_harnesses: Vec<&'static str>,
    /// The same sessions as `<harness>:<id>`, the form `BROT_SESSION` takes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ambient_sessions: Vec<String>,
    /// Resolved caller identity and attribution status.
    pub caller: CallerInfo,
    /// Resolved session row or session ref, when a calling session is present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<CurrentSessionInfo>,
    /// Read-only database status.
    pub database: CurrentDatabaseInfo,
    /// Fail-open configuration summary.
    pub config: CurrentConfigInfo,
    /// Lazy single-harness integration summary via [`IntegrationReport`],
    /// populated only for the detected active harness (zero probes of others).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integration: Option<HarnessIntegrationSummary>,
}

/// Pinned JSON v1 payload for `brot session report`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionReportPayload {
    /// JSON contract schema version (`1`).
    pub v: u8,
    /// Resolved caller identity and attribution status.
    pub caller: CallerInfo,
    /// Single-call read-only end-of-session report built on `brot status` core.
    #[serde(flatten)]
    pub report: SessionReport,
}

/// Execute `brot session current` (fast, zero-probe, strictly read-only).
///
/// # Errors
/// `BROT501` (exit 5) when the database schema is behind or newer than this
/// binary (ADR-0001 §3.2 item 4, `Q5.A`).
pub(crate) fn run_current(
    rt: &Runtime<'_>,
    resolved: &ResolvedContext,
    explicit_config: Option<&Path>,
) -> Result<Rendered, BrotError> {
    let config = match (rt.load_config)(explicit_config, rt.env.cwd.as_deref()) {
        Ok(cfg) => extract_config_info(&cfg),
        Err(err) => CurrentConfigInfo {
            status: "invalid",
            // Fixed code-only diagnostic; never echo untrusted raw TOML values.
            warning: Some(format!("{} — run 'brot config validate'", err.code)),
            clean_policy: None,
            ownership: None,
            delete_mode: None,
            delete_mode_by_type: Vec::new(),
            guard_mode: None,
            auto_purge: None,
            reconcile_mode: None,
        },
    };

    // Never call `rt.database_facts()` here: on macOS it invokes `/sbin/mount`
    // for filesystem detection, which `session current` never reports.
    let db_path = rt.clean.env.db_file.display().to_string();
    let latest_schema = i64::try_from(rt.info.schema_version).unwrap_or(i64::MAX);
    let mut session = resolved
        .caller
        .session
        .as_ref()
        .map(unregistered_session_info);
    let mut resolved_db_harness: Option<HarnessSlug> = None;

    let database = match (rt.open_read_only)() {
        Ok(UnmigratedStore::Current(store)) => {
            let probe = bitrot_sanitation_core::store::read(&*store, |r| {
                r.verify_schema_tables()?;
                r.machine_id()?;
                let row = match &resolved.caller.session {
                    Some(SessionRef::Id(id)) => r.session(*id)?,
                    Some(SessionRef::Harness(h, hid)) => r.session_by_harness(h, hid)?,
                    None => None,
                };
                let start_hook_verified = match row.as_ref() {
                    Some(s) => match s.start_source {
                        Some(
                            StartSource::Startup
                            | StartSource::Resume
                            | StartSource::Clear
                            | StartSource::Compact
                            | StartSource::Fork,
                        ) => true,
                        // `StartSource::Subagent` can also be written by non-start hooks
                        // via `touch_actor -> spawned`; verify a real start hook fired via
                        // narrow `StoreRead::has_verified_start_hook` lookup (CF-5).
                        Some(StartSource::Subagent) => r.has_verified_start_hook(s.id)?,
                        Some(StartSource::Unknown) | None => false,
                    },
                    None => false,
                };
                Ok((row, start_hook_verified))
            });
            match probe {
                Ok((row, start_hook_verified)) => {
                    if let Some(row) = row {
                        resolved_db_harness = Some(row.harness.clone());
                        session = Some(CurrentSessionInfo {
                            id: Some(row.id),
                            harness: Some(row.harness.to_string()),
                            harness_session_id: Some(row.harness_session_id),
                            registered: true,
                            start_source: row.start_source,
                            start_hook_verified,
                            liveness: Some(row.liveness),
                            started_at: Some(row.started_at),
                            ended_at: row.ended_at,
                            last_event_at: row.last_event_at,
                        });
                    }
                    CurrentDatabaseInfo {
                        path: db_path,
                        status: "ready",
                        schema_version: Some(latest_schema),
                        note: None,
                    }
                }
                Err(err) => CurrentDatabaseInfo {
                    path: db_path,
                    status: "unreadable",
                    schema_version: None,
                    note: Some(format!(
                        "{} — database schema incomplete; run 'brot doctor'",
                        err.code
                    )),
                },
            }
        }
        Ok(UnmigratedStore::Missing) => CurrentDatabaseInfo {
            path: db_path,
            status: "missing",
            schema_version: None,
            note: Some(
                "run 'brot db init' or 'brot doctor --fix' to initialize; hooks record nothing until then"
                    .to_owned(),
            ),
        },
        Ok(UnmigratedStore::Behind(v)) => {
            return Err(crate::db_behind(v, latest_schema));
        }
        Err(err) if err.code == ErrorCode::SchemaTooNew => {
            return Err(err);
        }
        Err(err) => CurrentDatabaseInfo {
            path: db_path,
            status: "unreadable",
            schema_version: None,
            note: Some(format!("{} — run 'brot doctor'", err.code)),
        },
    };

    let active_harness = detect_active_harness(rt, resolved, resolved_db_harness.as_ref());
    let integration = active_harness.map(|h| {
        let report = IntegrationReport::new(rt.harness_config);
        report.summary(h)
    });

    let mut ambient_harnesses: Vec<_> = rt
        .env
        .harness_env
        .iter()
        .filter(|entry| !entry.session_id.is_empty())
        .map(|entry| entry.env_var)
        .collect();
    let mut ambient_sessions: Vec<String> = rt
        .env
        .harness_env
        .iter()
        .filter(|entry| !entry.session_id.is_empty())
        .map(|entry| format!("{}:{}", entry.harness, entry.session_id))
        .collect();
    if ambient_harnesses.len() < 2 {
        ambient_harnesses.clear();
        ambient_sessions.clear();
    }
    Ok(Rendered::SessionCurrent(Box::new(SessionCurrentPayload {
        v: JSON_SCHEMA_V1,
        version: rt.info.version.to_owned(),
        schema_version: rt.info.schema_version,
        capabilities: rt.info.capabilities.to_vec(),
        ambient_harnesses,
        ambient_sessions,
        caller: CallerInfo::from_context(resolved),
        session,
        database,
        config,
        integration,
    })))
}

fn unregistered_session_info(sref: &SessionRef) -> CurrentSessionInfo {
    match sref {
        SessionRef::Id(id) => CurrentSessionInfo {
            id: Some(*id),
            harness: None,
            harness_session_id: None,
            registered: false,
            start_source: None,
            start_hook_verified: false,
            liveness: None,
            started_at: None,
            ended_at: None,
            last_event_at: None,
        },
        SessionRef::Harness(h, hid) => CurrentSessionInfo {
            id: None,
            harness: Some(h.as_str().to_owned()),
            harness_session_id: Some(hid.clone()),
            registered: false,
            start_source: None,
            start_hook_verified: false,
            liveness: None,
            started_at: None,
            ended_at: None,
            last_event_at: None,
        },
    }
}

fn extract_config_info(cfg: &Config) -> CurrentConfigInfo {
    let guard = if !cfg.guard.enabled {
        "disabled".to_owned()
    } else {
        cfg.guard.mode.as_str().to_owned()
    };
    let mut mode_by_type: Vec<(String, String)> = cfg
        .delete
        .mode_by_type
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().to_owned()))
        .collect();
    mode_by_type.sort_by(|a, b| a.0.cmp(&b.0));
    CurrentConfigInfo {
        status: "ok",
        warning: None,
        clean_policy: Some(cfg.clean.policy.as_str().to_owned()),
        ownership: Some(cfg.clean.ownership.as_str().to_owned()),
        delete_mode: Some(cfg.delete.mode.as_str().to_owned()),
        delete_mode_by_type: mode_by_type,
        guard_mode: Some(guard),
        auto_purge: Some(cfg.delete.auto_purge.as_str().to_owned()),
        reconcile_mode: Some(cfg.reconcile.mode.as_str().to_owned()),
    }
}

fn detect_active_harness(
    rt: &Runtime<'_>,
    resolved: &ResolvedContext,
    db_harness: Option<&HarnessSlug>,
) -> Option<Harness> {
    if let Some(slug) = db_harness {
        return slug.known_harness().filter(|h| *h != Harness::Other);
    }
    if let Some(SessionRef::Harness(slug, _)) = &resolved.caller.session {
        return slug.known_harness().filter(|h| *h != Harness::Other);
    }
    // Explicit `--as-human` intentionally drops ambient harness context.
    if resolved.caller.source == Source::Human {
        return None;
    }
    // Several sessions do not say which harness is calling.
    let [entry] = rt.env.harness_env.as_slice() else {
        return None;
    };
    entry
        .harness
        .known_harness()
        .filter(|h| *h != Harness::Other)
}

/// Execute `brot session report` (single-call read-only end-of-session report
/// built on PR #86's `brot status` core).
///
/// # Errors
/// `BROT201` (exit 2) for human outside Git without explicit scope; `BROT301`
/// (exit 3) for missing explicit `--repo`/`--session`; `BROT501` (exit 5) when
/// the database schema is behind or newer.
pub(crate) fn run_report(
    a: &SessionReportArgs,
    rt: &Runtime<'_>,
    resolved: &ResolvedContext,
    config: &Config,
) -> Result<(Rendered, Option<Arc<dyn Store>>), BrotError> {
    let req = StatusRequest {
        context: resolved,
        repo: a.repo.as_deref(),
        all: a.all,
        offline: a.offline,
        local_only: a.local_only,
        details: a.details,
        explain: None,
        cwd: rt.env.cwd.as_deref(),
        config,
        forge: rt.forge,
        liveness: rt.liveness,
        clean: rt.clean,
        budget: None,
    };
    let caller = CallerInfo::from_context(resolved);
    let store = match (rt.open_read_only)()? {
        UnmigratedStore::Missing => {
            let report = preflight_missing_db_session_report(&req, rt.git)?;
            return Ok((
                Rendered::SessionReport(Box::new(SessionReportPayload {
                    v: JSON_SCHEMA_V1,
                    caller,
                    report,
                })),
                None,
            ));
        }
        UnmigratedStore::Behind(v) => {
            let latest = i64::try_from(rt.info.schema_version).unwrap_or(i64::MAX);
            return Err(crate::db_behind(v, latest));
        }
        UnmigratedStore::Current(s) => s,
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
    let report = svc.session_report(&req)?;
    Ok((
        Rendered::SessionReport(Box::new(SessionReportPayload {
            v: JSON_SCHEMA_V1,
            caller,
            report,
        })),
        Some(store),
    ))
}

// ---------------------------------------------------------------------------
// Rendering (`table`, `json`, `jsonl`, `name`)
// ---------------------------------------------------------------------------

pub(crate) fn current_table(p: &SessionCurrentPayload, out: &mut dyn Write) -> io::Result<()> {
    row!(
        out,
        "caller: {} (via {}, attributed={})",
        p.caller.source,
        p.caller.via,
        if p.caller.attributed { "yes" } else { "no" }
    )?;
    if !p.ambient_harnesses.is_empty() {
        let choices: Vec<String> = p
            .ambient_sessions
            .iter()
            .map(|s| bitrot_sanitation_core::context::session_assignment(s))
            .collect();
        row!(
            out,
            "multiple harness sessions ({}). Name the worker's own session before acting: {}",
            p.ambient_harnesses.join(", "),
            choices.join(" or ")
        )?;
    }
    if let Some(s) = &p.session {
        let id =
            s.id.map_or_else(|| "unregistered".to_owned(), |i| i.to_string());
        let harness_ref = match (&s.harness, &s.harness_session_id) {
            (Some(h), Some(hid)) => format!("  {h}:{hid}"),
            (Some(h), None) => format!("  {h}"),
            _ => String::new(),
        };
        let state = if s.registered {
            let live = s.liveness.map_or("unknown", |l| l.as_str());
            let start = s.start_source.map_or("none", |st| st.as_str());
            format!(
                "  liveness={live}  start={start} (hook_verified={})",
                if s.start_hook_verified { "yes" } else { "no" }
            )
        } else {
            "  not registered in database".to_owned()
        };
        row!(out, "session: {id}{harness_ref}{state}")?;
    }
    match (&p.database.note, p.database.schema_version) {
        (Some(note), _) => row!(
            out,
            "database: {} ({}) — {note}",
            p.database.status,
            p.database.path
        )?,
        (None, Some(v)) => row!(
            out,
            "database: {} ({}, schema v{v})",
            p.database.status,
            p.database.path
        )?,
        (None, None) => row!(out, "database: {} ({})", p.database.status, p.database.path)?,
    }
    if p.config.status == "ok" {
        let mut overrides = String::new();
        if !p.config.delete_mode_by_type.is_empty() {
            let pairs: Vec<String> = p
                .config
                .delete_mode_by_type
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            overrides = format!("  mode-by-type={}", pairs.join(","));
        }
        row!(
            out,
            "config: ok  policy={}  ownership={}  delete={}{overrides}  guard={}  auto-purge={}  reconcile={}",
            p.config.clean_policy.as_deref().unwrap_or("auto"),
            p.config.ownership.as_deref().unwrap_or("balanced"),
            p.config.delete_mode.as_deref().unwrap_or("quarantine"),
            p.config.guard_mode.as_deref().unwrap_or("off"),
            p.config.auto_purge.as_deref().unwrap_or("notify"),
            p.config.reconcile_mode.as_deref().unwrap_or("notify"),
        )?;
    } else {
        row!(
            out,
            "config: {} ({})",
            p.config.status,
            p.config
                .warning
                .as_deref()
                .unwrap_or("run 'brot config validate'")
        )?;
    }
    if let Some(int) = &p.integration {
        row!(out, "integration ({}): {}", int.harness, int.summary)?;
        for a in &int.advice {
            row!(out, "  to do: {a}")?;
        }
    }
    Ok(())
}

pub(crate) fn current_names(p: &SessionCurrentPayload) -> Vec<String> {
    let Some(s) = &p.session else {
        return Vec::new();
    };
    if let Some(id) = s.id {
        return vec![id.to_string()];
    }
    if let (Some(h), Some(hid)) = (&s.harness, &s.harness_session_id) {
        return vec![format!("{h}:{hid}")];
    }
    Vec::new()
}

pub(crate) fn current_json(p: &SessionCurrentPayload) -> Value {
    json!(p)
}

pub(crate) fn report_table(p: &SessionReportPayload, out: &mut dyn Write) -> io::Result<()> {
    crate::status_sweep::table(&p.report.status, out)?;
    if !p.report.blockers.is_empty() {
        row!(out, "Open blockers ({}):", p.report.blockers.len())?;
        for b in &p.report.blockers {
            row!(out, "  {}", blocker_line(b))?;
        }
    }
    if !p.report.needs_validation.is_empty() {
        row!(
            out,
            "Needs validation ({}):",
            p.report.needs_validation.len()
        )?;
        for v in &p.report.needs_validation {
            row!(out, "  {}  {}", object_line(&v.object, true), v.label)?;
        }
    }
    if !p.report.workspace_orphans.is_empty() {
        row!(
            out,
            "Workspace orphans ({}):",
            p.report.workspace_orphans.len()
        )?;
        for o in &p.report.workspace_orphans {
            row!(
                out,
                "  {}  adopt: brot object adopt {}",
                object_line(o, true),
                o.id
            )?;
        }
    }
    let held = p.report.quarantine.held.len();
    let brefs = p.report.quarantine.backup_refs.len();
    if held > 0 || brefs > 0 {
        row!(
            out,
            "Quarantine ({held} held item{}, {brefs} backup ref{}):",
            if held == 1 { "" } else { "s" },
            if brefs == 1 { "" } else { "s" }
        )?;
        for item in &p.report.quarantine.held {
            row!(
                out,
                "  {}  {}  {}  restore: brot object restore {}",
                item.object,
                item.item,
                item.original_path,
                item.object
            )?;
        }
        for bref in &p.report.quarantine.backup_refs {
            row!(
                out,
                "  {}  {}  {}  restore: {}",
                bref.object,
                bref.id,
                bref.ref_name,
                bref.restore_command
            )?;
        }
    }
    Ok(())
}

pub(crate) fn report_names(p: &SessionReportPayload) -> Vec<String> {
    let mut out = crate::status_sweep::names(&p.report.status);
    for o in &p.report.workspace_orphans {
        let id = o.id.to_string();
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

pub(crate) fn report_json(p: &SessionReportPayload) -> Value {
    json!(p)
}

fn with_kind(kind: &str, v: &impl Serialize) -> Value {
    let mut v = json!(v);
    if let Some(map) = v.as_object_mut() {
        map.insert("kind".to_owned(), json!(kind));
    }
    v
}

fn blocker_jsonl(b: &bitrot_sanitation_core::service::BlockerView) -> Value {
    let mut v = json!(b);
    if let Some(map) = v.as_object_mut() {
        map.insert("blocker_kind".to_owned(), json!(b.kind));
        map.insert("kind".to_owned(), json!("blocker"));
    }
    v
}

pub(crate) fn report_jsonl(p: &SessionReportPayload, out: &mut dyn Write) -> io::Result<()> {
    for item in &p.report.status.items {
        json_line(out, &with_kind("item", item))?;
    }
    for b in &p.report.blockers {
        json_line(out, &blocker_jsonl(b))?;
    }
    for v in &p.report.needs_validation {
        json_line(out, v)?;
    }
    for o in &p.report.workspace_orphans {
        json_line(out, &with_kind("workspace-orphan", o))?;
    }
    for i in &p.report.status.possibly_yours {
        json_line(out, &with_kind("possibly-yours", i))?;
    }
    for p in &p.report.status.possibly_yours_incomplete {
        let reason = serde_json::json!({ "reason": p });
        json_line(out, &with_kind("possibly-yours-incomplete", &reason))?;
    }
    for h in &p.report.quarantine.held {
        json_line(out, &with_kind("held-item", h))?;
    }
    for b in &p.report.quarantine.backup_refs {
        json_line(out, &with_kind("held-backup-ref", b))?;
    }
    json_line(
        out,
        &json!({
            "kind": "summary",
            "v": p.v,
            "caller": p.caller,
            "registered": p.report.registered,
            "session": p.report.session,
            "scope": p.report.status.scope,
            "summary": p.report.status.summary,
            "next_action": p.report.status.next_action,
        }),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "unit tests assert deterministic setup")]
mod tests {
    use std::path::PathBuf;

    use bitrot_sanitation_core::harness_config::{
        Declaration, HookConfig, HookSource, SourceScope, Trust,
    };
    use bitrot_sanitation_core::model::{
        Harness, Liveness, NewBackupRef, ObjectId, ObjectPlanes, ObjectProvenance, SessionId,
        StartSource, Status, StatusUpdate, ValidationReason,
    };
    use bitrot_sanitation_core::store::write;
    use serde_json::{Value, json};

    use crate::tests_support::Harness as CliHarness;

    fn parse_json(s: &str) -> Value {
        serde_json::from_str(s).expect("valid JSON output")
    }

    fn seed_agent_workspace() -> CliHarness {
        let mut h = CliHarness::new();
        h.fs.dir("/Users/s/.local/share/brot")
            .file("/Users/s/.local/share/brot/brot.db")
            .dir("/Users/s/work")
            .file("/Users/s/work/ready.txt")
            .file("/Users/s/work/blocked.txt")
            .file("/Users/s/work/orphan.txt")
            .file("/Users/s/work/old.log");
        h.env.cwd = Some(PathBuf::from("/Users/s/work"));
        h.env.stdin_tty = false;
        h.env
            .set_harness_session(Harness::ClaudeCode, Some("cc-session-1"));

        // Pre-register the calling session with StartSource::Startup so
        // `start_hook_verified` is true.
        write(h.store.as_ref(), |tx| {
            let _sid = tx.insert_session(
                &Harness::ClaudeCode.slug(),
                "cc-session-1",
                StartSource::Startup,
                "2026-11-12T08:55:00.000Z",
            )?;
            let dead_sid = tx.insert_session(
                &Harness::Codex.slug(),
                "codex-dead-1",
                StartSource::Startup,
                "2026-11-12T07:00:00.000Z",
            )?;
            tx.set_session_liveness(dead_sid, Liveness::PresumedDead, "2026-11-12T08:00:00.000Z")?;
            Ok(())
        })
        .unwrap();

        // obj_1: ready file owned by cc-session-1.
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/work/ready.txt",
            "--type",
            "file",
        ]);
        // obj_2: blocked file owned by cc-session-1 + needs validation (hook capture).
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/work/blocked.txt",
            "--type",
            "file",
        ]);
        h.ok(&[
            "brot",
            "blocker",
            "add",
            "obj_2",
            "--text",
            "wait for review",
        ]);
        write(h.store.as_ref(), |tx| {
            tx.set_provenance(
                ObjectId(2),
                &ObjectProvenance {
                    validation_reason: Some(ValidationReason::HookCapture),
                    ..ObjectProvenance::NONE
                },
            )?;
            tx.set_status(
                ObjectId(2),
                &StatusUpdate {
                    status: Status::Blocked,
                    reason: "1 open blocker".to_owned(),
                    needs_validation: true,
                    checked_at: "2026-11-12T09:00:01.000Z".to_owned(),
                    now: "2026-11-12T09:00:01.000Z".to_owned(),
                    planes: ObjectPlanes::for_initial_status(
                        Status::Blocked,
                        "2026-11-12T09:00:01.000Z",
                    ),
                },
            )?;
            Ok(())
        })
        .unwrap();

        // obj_3: same-workspace orphan registered by dead peer session ses_2.
        h.env.set_harness_session(Harness::ClaudeCode, None);
        h.env
            .set_harness_session(Harness::Codex, Some("codex-dead-1"));
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/work/orphan.txt",
            "--type",
            "file",
        ]);
        write(h.store.as_ref(), |tx| {
            tx.set_orphaned(ObjectId(3), true, "2026-11-12T09:00:02.000Z")?;
            tx.set_session_liveness(
                SessionId(2),
                Liveness::PresumedDead,
                "2026-11-12T09:00:02.000Z",
            )?;
            Ok(())
        })
        .unwrap();

        // obj_4: quarantined file with a held quarantine item + held backup ref.
        h.env.set_harness_session(Harness::Codex, None);
        h.env
            .set_harness_session(Harness::ClaudeCode, Some("cc-session-1"));
        h.ok(&[
            "brot",
            "object",
            "register",
            "/Users/s/work/old.log",
            "--type",
            "file",
        ]);
        h.ok(&["brot", "object", "clean", "obj_4", "--yes"]);
        write(h.store.as_ref(), |tx| {
            tx.insert_backup_ref(&NewBackupRef {
                object_id: ObjectId(4),
                quarantine_item_id: None,
                repo_common_dir: "/Users/s/work/.git".to_owned(),
                ref_name: "refs/brot/backup/20261112T083500Z-obj_4-feat".to_owned(),
                sha: "1111111111111111111111111111111111111111".to_owned(),
                now: "2026-11-12T08:35:00.000Z".to_owned(),
            })?;
            Ok(())
        })
        .unwrap();

        h.harness_config.set(
            Harness::ClaudeCode,
            HookConfig {
                declaration: Declaration::Declared,
                reason: None,
                sources: vec![HookSource {
                    path: "/Users/s/.claude/settings.json".to_owned(),
                    raw_path: PathBuf::from("/Users/s/.claude/settings.json"),
                    scope: SourceScope::User,
                    plugin: Some("brot@smorinlabs".to_owned()),
                    version: Some("0.12.0".to_owned()),
                    events: vec!["post-tool-use".to_owned(), "session-start".to_owned()],
                    trust: Trust::Trusted,
                    trust_reason: "enabled in /Users/s/.claude/settings.json".to_owned(),
                }],
                read: vec!["/Users/s/.claude/settings.json".to_owned()],
                plugin_files_read: 0,
                hooks_disabled: None,
            },
        );
        // Reset open counters after setup so contract assertions check only the read command.
        h.opens.set(0);
        h.read_only_opens.set(0);
        h
    }

    #[test]
    fn json_v1_contract_status() {
        let h = seed_agent_workspace();
        let doc = parse_json(&h.ok(&["brot", "status", "-o", "json"]));
        assert_eq!(doc["v"], 1);
        assert_eq!(h.opens.get(), 0, "status must never open the DB writable");
        insta::assert_json_snapshot!("status_v1_json", doc);
    }

    #[test]
    fn json_v1_contract_sweep_dry_run() {
        let h = seed_agent_workspace();
        let doc = parse_json(&h.ok(&["brot", "sweep", "--dry-run", "-o", "json"]));
        assert_eq!(doc["v"], 1);
        assert!(doc["plan_fingerprint"].as_str().is_some());
        assert_eq!(
            h.opens.get(),
            0,
            "sweep --dry-run must never open the DB writable"
        );
        insta::assert_json_snapshot!("sweep_dry_run_v1_json", doc);
    }

    #[test]
    fn json_v1_contract_check_list_and_view() {
        let h = CliHarness::new();
        let list_doc = parse_json(&h.ok(&["brot", "check", "list", "-o", "json"]));
        assert_eq!(list_doc["v"], 1);
        insta::assert_json_snapshot!("check_list_v1_json", list_doc);

        let view_doc = parse_json(&h.ok(&["brot", "check", "view", "K101", "-o", "json"]));
        assert_eq!(view_doc["v"], 1);
        insta::assert_json_snapshot!("check_view_k101_v1_json", view_doc);
    }

    #[test]
    fn json_v1_contract_session_current_agent_and_unattributed() {
        let h = seed_agent_workspace();
        let doc = parse_json(&h.ok(&["brot", "session", "current", "-o", "json"]));
        assert_eq!(doc["v"], 1);
        assert_eq!(
            h.opens.get(),
            0,
            "session current must never open DB writable"
        );
        assert_eq!(
            h.harness_config.calls(),
            vec![Harness::ClaudeCode],
            "session current must lazily probe ONLY the active harness"
        );
        insta::assert_json_snapshot!("session_current_agent_v1_json", doc);

        let mut h_unattr = CliHarness::new();
        h_unattr.env.stdin_tty = false;
        h_unattr.schema_behind = Some(0);
        let unattr = parse_json(&h_unattr.ok(&["brot", "session", "current", "-o", "json"]));
        assert_eq!(unattr["v"], 1);
        assert_eq!(h_unattr.opens.get(), 0);
        assert!(
            h_unattr.harness_config.calls().is_empty(),
            "unattributed session current must probe zero harnesses"
        );
        insta::assert_json_snapshot!("session_current_unattributed_missing_db_v1_json", unattr);
    }

    #[test]
    fn json_v1_contract_session_report() {
        let h = seed_agent_workspace();
        let doc = parse_json(&h.ok(&["brot", "session", "report", "-o", "json"]));
        assert_eq!(doc["v"], 1);
        assert_eq!(
            h.opens.get(),
            0,
            "session report must never open DB writable"
        );
        assert!(
            h.harness_config.calls().is_empty(),
            "session report must not probe harness configs"
        );
        insta::assert_json_snapshot!("session_report_v1_json", doc);
    }

    #[test]
    fn json_v1_contract_object_clean_dry_run() {
        let h = seed_agent_workspace();
        let doc = parse_json(&h.ok(&[
            "brot",
            "object",
            "clean",
            "obj_1",
            "--dry-run",
            "-o",
            "json",
        ]));
        assert_eq!(doc["v"], 1);
        assert!(doc["clean"]["plan_fingerprint"].as_str().is_some());
        assert_eq!(
            h.opens.get(),
            0,
            "object clean --dry-run must never open DB writable"
        );
        insta::assert_json_snapshot!("object_clean_dry_run_v1_json", doc);
    }

    #[test]
    fn json_v1_contract_skill_view_static() {
        let h = seed_agent_workspace();
        let doc = parse_json(&h.ok(&["brot", "skill", "view", "-o", "json"]));
        assert_eq!(doc["v"], 1);
        assert!(doc.get("environment").is_none());
        assert_eq!(h.opens.get(), 0);
        assert_eq!(h.read_only_opens.get(), 0);
        assert!(h.harness_config.calls().is_empty());
        let first_line = doc["content"]
            .as_str()
            .unwrap()
            .lines()
            .next()
            .unwrap_or_default();
        assert!(
            first_line.contains("brot session current -o json")
                && first_line.contains("brot status -o json"),
            "line 1 must point to session current & status: {first_line:?}"
        );
        insta::assert_json_snapshot!("skill_view_overview_v1_json", doc);
    }

    #[test]
    fn json_contract_unresolved_attribution_across_list_blocker_evaluate_reconcile_and_doctor() {
        let mut h = seed_agent_workspace();
        // Seed a pending unverified close on obj_1 so unattributed `reconcile --dry-run`
        // proves it refuses global widening AND explicitly signals unresolved-attribution
        // instead of printing false zeros.
        write(h.store.as_ref(), |tx| {
            let mut planes =
                ObjectPlanes::for_initial_status(Status::Active, "2026-11-12T09:00:05.000Z");
            planes.observed_state = bitrot_sanitation_core::model::ObservedState::Absent;
            planes.observed_confidence =
                Some(bitrot_sanitation_core::model::ObservedConfidence::Unverified);
            tx.set_status(
                ObjectId(1),
                &StatusUpdate {
                    status: Status::Active,
                    reason: "closed by hook (unverified)".to_owned(),
                    needs_validation: false,
                    checked_at: "2026-11-12T09:00:05.000Z".to_owned(),
                    now: "2026-11-12T09:00:05.000Z".to_owned(),
                    planes,
                },
            )?;
            Ok(())
        })
        .unwrap();
        h.env.set_harness_session(Harness::ClaudeCode, None);
        h.env.stdin_tty = false;
        h.opens.set(0);

        let obj_list = parse_json(&h.ok(&["brot", "object", "list", "-o", "json"]));
        let blk_list = parse_json(&h.ok(&["brot", "blocker", "list", "-o", "json"]));
        let blk_eval = parse_json(&h.ok(&["brot", "blocker", "evaluate", "-o", "json"]));
        let reconcile = parse_json(&h.ok(&["brot", "reconcile", "--dry-run", "-o", "json"]));
        let reconcile_table = h.ok(&["brot", "reconcile", "--dry-run", "-o", "table"]);
        assert!(
            reconcile_table.contains("unresolved-attribution")
                && !reconcile_table.contains("unverified closes remaining: 0"),
            "unattributed reconcile table must surface unresolved-attribution, not false zeros: {reconcile_table}"
        );
        let doctor = parse_json(&h.ok(&["brot", "doctor", "-o", "json"]));
        assert_eq!(h.opens.get(), 1, "only blocker evaluate opens writable DB");

        // Missing-DB `brot doctor -o table` must also emit the unresolved-attribution hint.
        h.schema_behind = Some(0);
        let doctor_missing_table = h.ok(&["brot", "doctor", "-o", "table"]);
        assert!(
            doctor_missing_table.contains("unresolved-attribution"),
            "missing-DB unattributed doctor table must print unresolved-attribution hint: {doctor_missing_table}"
        );
        h.schema_behind = None;

        let combined = json!({
            "object_list": obj_list,
            "blocker_list": blk_list,
            "blocker_evaluate": blk_eval,
            "reconcile_dry_run": {
                "scope": reconcile["scope"],
                "hints": reconcile["hints"],
                "verify_checked": reconcile["reconcile"]["verify_checked"],
            },
            "doctor_scope": {
                "scope": doctor["doctor"]["scope"],
                "hints": doctor["doctor"]["hints"],
                "objects": doctor["doctor"]["objects"],
            }
        });
        insta::assert_json_snapshot!("unresolved_attribution_contracts_json", combined);
    }

    #[test]
    fn session_report_jsonl_preserves_blocker_kind_and_ambient_ended_caller_is_not_self_orphaned() {
        let mut h = seed_agent_workspace();

        // 1. JSONL preserves `blocker_kind` (`"agent"`) alongside record discriminator `"kind": "blocker"`.
        let lines: Vec<Value> = h
            .ok(&["brot", "session", "report", "-o", "jsonl"])
            .lines()
            .map(parse_json)
            .collect();
        let blk = lines
            .iter()
            .find(|l| l["kind"] == "blocker")
            .expect("blocker JSONL record present");
        assert_eq!(blk["id"], "blk_1");
        assert_eq!(blk["blocker_kind"], "agent", "{blk}");

        // 2. If the ambient calling session's stored row is still `ended` (e.g.
        //    resumed without firing start hook yet), its own objects must NOT
        //    appear in `workspace_orphans[]`, while explicit `--session ses_1`
        //    inspection from outside still treats an ended session's objects as orphaned.
        write(h.store.as_ref(), |tx| {
            tx.set_session_liveness(SessionId(1), Liveness::Ended, "2026-11-12T09:05:00.000Z")
        })
        .unwrap();
        let ambient = parse_json(&h.ok(&["brot", "session", "report", "-o", "json"]));
        let ambient_orphan_ids: Vec<&str> = ambient["workspace_orphans"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o["id"].as_str())
            .collect();
        assert_eq!(
            ambient_orphan_ids,
            vec!["obj_3"],
            "ambient ended caller's own objects must not be flagged as self-orphans: {ambient}"
        );

        h.env.set_harness_session(Harness::ClaudeCode, None);
        let explicit = parse_json(&h.ok(&[
            "brot",
            "--session",
            "ses_1",
            "session",
            "report",
            "-o",
            "json",
        ]));
        let explicit_orphan_ids: Vec<&str> = explicit["workspace_orphans"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| o["id"].as_str())
            .collect();
        assert!(
            explicit_orphan_ids.contains(&"obj_1") && explicit_orphan_ids.contains(&"obj_3"),
            "explicit --session inspection of ended session keeps orphan status: {explicit_orphan_ids:?}"
        );
    }

    #[test]
    fn integration_report_lazy_probes_across_session_current_skill_status_and_doctor() {
        // 1. session current probes ONLY the active harness.
        let h1 = seed_agent_workspace();
        h1.ok(&["brot", "session", "current", "-o", "json"]);
        assert_eq!(h1.harness_config.calls(), vec![Harness::ClaudeCode]);

        // 2. skill status --harness claude-code probes ONLY claude-code via IntegrationReport.
        let h2 = seed_agent_workspace();
        h2.ok(&[
            "brot",
            "skill",
            "status",
            "--harness",
            "claude-code",
            "-o",
            "json",
        ]);
        assert_eq!(h2.harness_config.calls(), vec![Harness::ClaudeCode]);

        // 3. doctor --all probes every known harness at most once (zero duplicate reads).
        let h3 = seed_agent_workspace();
        h3.ok(&["brot", "doctor", "--all", "-o", "json"]);
        let calls = h3.harness_config.calls();
        assert_eq!(
            calls,
            bitrot_sanitation_core::harness_config::KNOWN_HARNESSES.to_vec()
        );
    }

    #[test]
    fn session_current_and_report_schema_behind_and_missing_db_contracts() {
        let mut h_behind = seed_agent_workspace();
        h_behind.schema_behind = Some(1);
        assert_eq!(
            h_behind.err(&["brot", "session", "current", "-o", "json"]),
            "BROT501"
        );
        assert_eq!(
            h_behind.err(&["brot", "session", "report", "-o", "json"]),
            "BROT501"
        );
        assert_eq!(h_behind.opens.get(), 0);

        let mut h_missing = seed_agent_workspace();
        h_missing.schema_behind = Some(0);
        let report = parse_json(&h_missing.ok(&["brot", "session", "report", "-o", "json"]));
        assert_eq!(report["v"], 1);
        assert_eq!(report["registered"], false);
        assert_eq!(report["objects"], json!([]));
        assert_eq!(report["blockers"], json!([]));
        assert_eq!(report["workspace_orphans"], json!([]));
        assert_eq!(h_missing.opens.get(), 0);
    }

    #[test]
    fn subagent_start_hook_verified_requires_real_start_event_and_unregistered_all_report_is_false()
    {
        use bitrot_sanitation_core::model::{HookEventRow, HookOutcome};

        let mut h = seed_agent_workspace();

        // 1. Subagent created by a non-start hook (no SessionStart hook_events row)
        //    must report `start_hook_verified: false`.
        let sub_id = write(h.store.as_ref(), |tx| {
            tx.insert_session(
                &Harness::ClaudeCode.slug(),
                "cc-subagent-1",
                StartSource::Subagent,
                "2026-11-12T09:01:00.000Z",
            )
        })
        .unwrap();
        h.env
            .set_harness_session(Harness::ClaudeCode, Some("cc-subagent-1"));
        let before = parse_json(&h.ok(&["brot", "session", "current", "-o", "json"]));
        assert_eq!(before["session"]["registered"], true);
        assert_eq!(before["session"]["start_source"], "subagent");
        assert_eq!(
            before["session"]["start_hook_verified"], false,
            "subagent without session-start event must not verify start hook: {before}"
        );

        // Once a real non-error `session-start` hook event is recorded for the subagent,
        // `start_hook_verified` flips to `true`.
        write(h.store.as_ref(), |tx| {
            tx.insert_hook_event(&HookEventRow {
                id: None,
                session_id: Some(sub_id),
                harness: Harness::ClaudeCode.slug(),
                event: "session-start".to_owned(),
                outcome: HookOutcome::Ok,
                plugin_version: None,
                received_at: "2026-11-12T09:01:01.000Z".to_owned(),
                delivery_key: None,
            })
        })
        .unwrap();
        let after = parse_json(&h.ok(&["brot", "session", "current", "-o", "json"]));
        assert_eq!(
            after["session"]["start_hook_verified"], true,
            "subagent with session-start event must verify start hook: {after}"
        );

        // 2. Fresh unregistered harness session calling `session report --all`
        //    on an initialized DB must report top-level `registered: false`
        //    (agreeing with `session current`).
        h.env
            .set_harness_session(Harness::ClaudeCode, Some("cc-never-registered"));
        let cur = parse_json(&h.ok(&["brot", "session", "current", "-o", "json"]));
        assert_eq!(cur["session"]["registered"], false);
        let rep_all = parse_json(&h.ok(&["brot", "session", "report", "--all", "-o", "json"]));
        assert_eq!(
            rep_all["registered"], false,
            "session report --all for unregistered ambient session must report registered=false: {rep_all}"
        );
        assert!(rep_all.get("session").is_none());
    }

    #[test]
    fn r1_session_current_unknown_harness_slug_does_not_fallback_to_ambient_harness() {
        let mut h = seed_agent_workspace();
        h.env
            .set_harness_session(Harness::ClaudeCode, Some("cc-ambient"));

        // 1. Unregistered explicit unknown harness slug must NOT attach Claude Code integration.
        let unreg = parse_json(&h.ok(&[
            "brot",
            "session",
            "current",
            "--session",
            "acme-future:thread-1",
            "-o",
            "json",
        ]));
        assert_eq!(unreg["session"]["harness"], "acme-future");
        assert!(
            unreg.get("integration").is_none() || unreg["integration"].is_null(),
            "unknown harness slug must not fall back to ambient claude-code integration: {unreg}"
        );

        // 2. Registered DB row with unknown harness slug targeted by `--session ses_N`.
        let custom = bitrot_sanitation_core::model::HarnessSlug::try_new("acme-future").unwrap();
        let sid = write(h.store.as_ref(), |tx| {
            tx.insert_session(
                &custom,
                "thread-2",
                StartSource::Startup,
                "2026-11-12T09:05:00.000Z",
            )
        })
        .unwrap();
        let reg = parse_json(&h.ok(&[
            "brot",
            "session",
            "current",
            "--session",
            &sid.to_string(),
            "-o",
            "json",
        ]));
        assert_eq!(reg["session"]["harness"], "acme-future");
        assert!(
            reg.get("integration").is_none() || reg["integration"].is_null(),
            "registered unknown harness slug must not fall back to ambient integration: {reg}"
        );
    }
}
