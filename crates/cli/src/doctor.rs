//! `brot doctor` (design §8.3, §12.1; FR-STAT-3, 9, 10).
//!
//! Dispatched before the store is opened, because a report-only run must
//! not open it the way every other command does: that open creates,
//! converts, and migrates the database (design §4).

use std::io::{self, Write};

use bitrot_sanitation_core::BrotError;
use bitrot_sanitation_core::config::{Config, Trigger};
use bitrot_sanitation_core::context::Caller;
use bitrot_sanitation_core::harness_config::{Declaration, Trust};
use bitrot_sanitation_core::ports::Ports;
use bitrot_sanitation_core::service::{
    Attribution, AttributionSection, Checks, DatabaseCheck, DoctorCoreRequest, DoctorReport,
    HarnessHooks, HooksSection, ObjectCheck, REPORT_ONLY_SKIPS_CHECKS, ReconcileSummary,
    SchemaCheck, SchemaState, Scope, Services, hooks_without_store, sections_for_store,
};
use bitrot_sanitation_core::store::Store;
use serde_json::{Value, json};

use crate::commands::DoctorArgs;
use crate::render::{Rendered, json_line};
use crate::{Runtime, UnmigratedStore};

/// Open the store the way `a` needs, run the doctor service, and return
/// the report.
pub(crate) fn run(
    a: &DoctorArgs,
    rt: &Runtime<'_>,
    caller: &Caller,
    config: &Config,
    quiet: bool,
    session_flag: bool,
) -> Result<(Rendered, Option<std::sync::Arc<dyn Store>>), BrotError> {
    let facts = (rt.database_facts)();
    let latest = facts.latest;
    let mut created = false;
    let (store, schema): (Option<std::sync::Arc<dyn Store>>, SchemaCheck) = {
        let found = (rt.open_read_only)()?;
        let check = |found, state| SchemaCheck {
            found,
            latest,
            state,
        };
        let (version, state) = match &found {
            UnmigratedStore::Current(_) => (latest, SchemaState::Current),
            UnmigratedStore::Behind(v) => (*v, SchemaState::Behind),
            UnmigratedStore::Missing => (0, SchemaState::Missing),
        };
        match (found, a.fix) {
            (UnmigratedStore::Current(s), false) => (Some(s), check(version, state)),
            (UnmigratedStore::Missing, false) => (None, check(version, state)),
            // ADR-0001 §3.2 / Q5.A: all read commands (including report-only
            // `doctor`) fail closed with `BROT501` (exit 5) on a behind schema.
            (UnmigratedStore::Behind(v), false) => {
                return Err(crate::db_behind(v, latest));
            }
            // `--fix` opens the normal way, which migrates (or creates).
            (found, true) => {
                created = state == SchemaState::Missing;
                drop(found);
                let state = if state == SchemaState::Current {
                    state
                } else {
                    SchemaState::Migrated
                };
                (Some((rt.open_store)()?), check(version, state))
            }
        }
    };
    let database = DatabaseCheck::new(facts.path, facts.filesystem, schema).with_created(created);
    let Some(store) = store else {
        // Only `SchemaState::Missing` reaches here (`Behind` returns `BROT501`
        // above); the harness configuration needs no store, so a machine with
        // no database yet still gets its hook report (and no database).
        let hooks = hooks_without_store(
            rt.harness_config,
            rt.clock.now(),
            session_flag || a.all || a.object.is_some() || !a.type_.is_empty(),
        );
        let scope = if a.all { Scope::All } else { Scope::Caller };
        let unresolved = a.object.is_none() && Services::is_unresolved_attribution(caller, scope);
        let report = DoctorReport::unchecked_with_hooks(database, hooks)
            .with_unresolved_attribution(unresolved);
        return Ok((Rendered::Doctor(Box::new(report)), None));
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
    let warn = |line: &str| {
        if !quiet {
            (rt.warn)(line);
        }
    };
    let core = svc.doctor_core(
        caller,
        &DoctorCoreRequest {
            checks: match (a.fix, rt.command) {
                (true, Some(port)) => Checks::Run(port, &warn),
                (true, None) => Checks::Skip("check commands do not run in this process"),
                (false, _) => Checks::Skip(REPORT_ONLY_SKIPS_CHECKS),
            },
            scope: if a.all { Scope::All } else { Scope::Caller },
            object: a.object,
            types: a.type_.iter().map(|t| t.type_key().to_owned()).collect(),
            fix: a.fix,
            discover: a.discover,
            evaluate: config.triggers_on(Trigger::OnDemand),
            stale_after: config.liveness.stale_after.duration,
            forge: rt.forge,
            liveness: rt.liveness,
            warn: &warn,
            database,
            clean: rt.clean_error.is_none().then_some(rt.clean),
            assume_lost: a.assume_lost.zip(a.reason.as_deref()),
            reconcile: Some(&config.reconcile),
        },
    )?;
    let scoped = session_flag || a.all || a.object.is_some() || !a.type_.is_empty();
    let now = core.checked_at.unwrap_or_else(|| rt.clock.now());
    let (hooks, attribution) =
        match sections_for_store(store.as_ref(), rt.harness_config, now, scoped) {
            Ok((h, a)) => (Some(h), Some(a)),
            Err(err) if core.fix => {
                warn(&format!(
                    "could not read hook and attribution sections after applying fixes: {}",
                    err.message
                ));
                (None, None)
            }
            Err(err) => return Err(err),
        };
    let report = DoctorReport::from_core(core, hooks, attribution);
    Ok((Rendered::Doctor(Box::new(report)), Some(store)))
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

/// `(blk_3 satisfied: true)`: the facts behind a change, compactly.
fn why(o: &ObjectCheck) -> Vec<String> {
    let mut parts: Vec<String> = o
        .blockers
        .iter()
        .filter(|b| b.computed != b.stored)
        .map(|b| {
            let condition = b.condition.map(|c| c.to_string()).unwrap_or_default();
            format!("{} {}: {condition} {}", b.id, b.computed, b.result)
        })
        .collect();
    if o.computed != o.stored && parts.is_empty() {
        parts.push(o.computed_reason.clone());
    }
    if o.computed_orphaned != o.stored_orphaned {
        parts.push("orphaned: no active session has it".to_owned());
    }
    parts
}

fn object_line(o: &ObjectCheck, fix: bool) -> String {
    let mut line = format!("{}  stored={}  computed={}", o.id, o.stored, o.computed);
    let parts = why(o);
    if !parts.is_empty() {
        line.push_str(&format!("  ({})", parts.join("; ")));
    }
    line.push_str(match (o.fix_recommended, fix && o.fixed) {
        (_, true) => "  fixed",
        (true, false) => "  fix recommended",
        (false, false) => "  ok",
    });
    line
}

fn schema_line(d: &DatabaseCheck) -> Option<String> {
    let s = d.schema;
    if d.created {
        return Some(format!("created the database (schema v{})", s.latest));
    }
    match s.state {
        SchemaState::Current => None,
        SchemaState::Behind => Some(format!(
            "schema behind (v{} → v{}); objects were not checked; run 'brot doctor --fix' to migrate",
            s.found, s.latest
        )),
        SchemaState::Missing => Some(format!(
            "no database at {} yet: run 'brot db init' or 'brot doctor --fix' to create it; hooks record nothing until it exists",
            d.path
        )),
        SchemaState::Migrated => Some(format!("schema migrated (v{} → v{})", s.found, s.latest)),
    }
}

/// The table form. Every value in it can come from a database row, a
/// harness file or the environment, so each row is written with
/// [`crate::render::write_row`]: every control character in it, a newline
/// included, becomes `?`, and only doctor's own line ends are newlines.
pub(crate) fn table(d: &DoctorReport, out: &mut dyn Write) -> io::Result<()> {
    table_raw(d, out)
}

fn table_raw(d: &DoctorReport, out: &mut dyn Write) -> io::Result<()> {
    let core = &d.core;
    if core.database.network {
        crate::render::row!(
            out,
            "warning: {} is on a network filesystem ({}); SQLite needs every process on one host",
            core.database.path,
            core.database.filesystem.as_deref().unwrap_or("unknown")
        )?;
    }
    if let Some(line) = schema_line(&core.database) {
        crate::render::row!(out, "{line}")?;
    }
    if !core.checked {
        if core.scope == Some(bitrot_sanitation_core::service::UNRESOLVED_ATTRIBUTION_KIND) {
            for h in &core.hints {
                crate::render::row!(out, "{}", h.message)?;
            }
        }
        if let Some(h) = &d.hooks {
            hooks_table(h, out)?;
        }
        return Ok(());
    }
    if let Some(why) = &core.evaluation.skipped {
        crate::render::row!(out, "blocker evaluation skipped: {why}")?;
    }
    if core.scope == Some(bitrot_sanitation_core::service::UNRESOLVED_ATTRIBUTION_KIND) {
        for h in &core.hints {
            crate::render::row!(out, "{}", h.message)?;
        }
    } else if core.objects.is_empty() {
        crate::render::row!(out, "no objects in scope")?;
    }
    for o in &core.objects {
        crate::render::row!(out, "{}", object_line(o, core.fix))?;
        for n in &o.notes {
            crate::render::row!(out, "  note: {n}")?;
        }
    }
    for s in core.sessions.iter().filter(|s| s.computed != s.stored) {
        crate::render::row!(
            out,
            "{}  liveness {} → {}  ({})  {}",
            s.session,
            s.stored,
            s.computed,
            s.reason,
            if core.fix { "fixed" } else { "fix recommended" }
        )?;
    }
    if !core.cleaning.objects.is_empty() {
        let ids: Vec<String> = core
            .cleaning
            .objects
            .iter()
            .map(ToString::to_string)
            .collect();
        crate::render::row!(
            out,
            "{} stuck in cleaning ({}); {}",
            plural(ids.len(), "object"),
            ids.join(", "),
            core.cleaning.recovery
        )?;
    }
    for r in &core.recovery {
        let state = match (r.changed, r.detail["would_change"] == true) {
            (true, _) => "fixed",
            (false, true) => "fix recommended",
            (false, false) => "reported",
        };
        crate::render::row!(out, "{}  recovery: {}  {state}", r.leader, r.action)?;
        for n in &r.notes {
            crate::render::row!(out, "  note: {n}")?;
        }
    }
    for p in &core.quarantine_left {
        crate::render::row!(
            out,
            "left for a person (brot-owned, not empty, no row needs it): {p}"
        )?;
    }
    for b in &core.legacy_blockers {
        crate::render::row!(
            out,
            "{} on {}: branch-merged '{}' {}",
            b.id,
            b.object,
            b.reference,
            b.advice
        )?;
    }
    if let Some(disc) = &core.discover {
        if disc.candidates.is_empty() {
            crate::render::row!(out, "discover: no unregistered candidates found")?;
        } else {
            crate::render::row!(out, "discover: candidates (not registered):")?;
        }
        for c in &disc.candidates {
            crate::render::row!(out, "  {}  {}  {}", c.type_key, c.locator, c.register)?;
        }
        for e in &disc.errors {
            crate::render::row!(out, "  could not list {e}")?;
        }
    }
    if let Some(h) = &d.hooks {
        hooks_table(h, out)?;
    }
    if let Some(a) = &d.attribution {
        attribution_table(a, out)?;
    }
    if let Some(r) = &core.reconcile {
        reconcile_table(r, out)?;
    }
    // Creating or migrating the database is itself a change `--fix` made.
    let applied =
        usize::from(core.database.created || core.database.schema.state == SchemaState::Migrated);
    match (core.changes + applied, core.fix) {
        (0, _) => crate::render::row!(out, "no changes"),
        (n, false) => crate::render::row!(
            out,
            "{}; run 'brot doctor --fix' to apply",
            plural(n, "change")
        ),
        (n, true) => crate::render::row!(out, "{} applied", plural(n, "change")),
    }
}

const fn trust_label(t: Trust) -> &'static str {
    match t {
        Trust::Trusted => "trusted",
        Trust::PartlyTrusted => "partly trusted",
        Trust::NotTrusted => "not trusted",
        Trust::NotApplicable => "no consent step",
        Trust::Unknown => "trust unknown",
        Trust::Mixed => "mixed (see each source)",
    }
}

/// `claude-code  declared, trusted  last 2026-… post-tool-use (ok)  24h: 3 events, 0 errors`.
/// Without measurements (no database), the event part is left out.
fn harness_line(e: &HarnessHooks, window: &str, measured: bool) -> String {
    let mut line = format!("  {}  ", e.harness);
    line.push_str(match e.declaration {
        Declaration::Declared => "declared",
        Declaration::NotDeclared => "not declared",
        Declaration::Unknown => "unknown",
    });
    if let Some(t) = e.trust {
        line.push_str(&format!(", {}", trust_label(t)));
    }
    if let Some(path) = &e.hooks_disabled {
        line.push_str(&format!(", hooks disabled by disableAllHooks in {path}"));
    }
    if measured {
        match &e.last_event {
            Some(l) => line.push_str(&format!(
                "  last event {} {} ({})",
                l.at, l.event, l.outcome
            )),
            None => line.push_str("  no event seen"),
        }
        line.push_str(&format!(
            "  {window}: {}, {}",
            plural(e.events, "event"),
            plural(e.errors, "error")
        ));
    }
    if let Some(v) = &e.plugin_version {
        line.push_str(&format!("  plugin {v}"));
    }
    line
}

fn hooks_table(h: &HooksSection, out: &mut dyn Write) -> io::Result<()> {
    // With no database no events are counted, so no window is named.
    if h.events_note.is_some() {
        crate::render::row!(out, "hooks per harness (machine-wide):")?;
    } else {
        crate::render::row!(
            out,
            "hooks per harness (machine-wide; events since {}, {}):",
            h.since,
            h.window
        )?;
    }
    if let Some(note) = h.scope_note {
        crate::render::row!(out, "  note: {note}")?;
    }
    if let Some(note) = h.events_note {
        crate::render::row!(out, "  {note}")?;
    }
    for e in &h.harnesses {
        crate::render::row!(
            out,
            "{}",
            harness_line(e, &h.window, h.events_note.is_none())
        )?;
        if let Some(why) = &e.declaration_reason {
            crate::render::row!(out, "    {why}")?;
        }
        for s in &e.sources {
            let mut from = format!("    from {}", s.path);
            match (&s.plugin, &s.version) {
                (Some(p), Some(v)) => from.push_str(&format!(" (plugin {p} {v})")),
                (Some(p), None) => from.push_str(&format!(" (plugin {p})")),
                _ => {}
            }
            from.push_str(&format!(": {}; {}", trust_label(s.trust), s.trust_reason));
            crate::render::row!(out, "{from}")?;
        }
        for a in &e.advice {
            crate::render::row!(out, "    to do: {a}")?;
        }
    }
    Ok(())
}

fn attribution_table(a: &AttributionSection, out: &mut dyn Write) -> io::Result<()> {
    crate::render::row!(
        out,
        "attribution per harness (machine-wide; registrations since {}, {}): {} ({})",
        a.since,
        a.window,
        plural(a.unattributed, "unattributed registration"),
        a.note
    )?;
    if let Some(note) = a.scope_note {
        crate::render::row!(out, "  note: {note}")?;
    }
    if let Some(causes) = &a.unattributed_causes {
        crate::render::row!(out, "  possible causes: {causes}")?;
    }
    for e in &a.harnesses {
        let verdict = match e.verdict {
            Attribution::Working => "working",
            Attribution::Suspect => "suspect",
            Attribution::NoData => "no explicit registrations",
            Attribution::NoHookEvents => "no hook events",
            Attribution::Unclear => "unclear",
        };
        let mut line = format!("  {}  {verdict}", e.harness);
        if e.verdict != Attribution::NoHookEvents || e.resolved > 0 {
            line.push_str(&format!(
                "  {} resolved, {}",
                e.resolved,
                plural(e.hook_events, "hook event")
            ));
        }
        crate::render::row!(out, "{line}")?;
        if let Some(m) = &e.meaning {
            crate::render::row!(out, "    {m}")?;
        }
    }
    Ok(())
}

fn reconcile_table(r: &ReconcileSummary, out: &mut dyn Write) -> io::Result<()> {
    let last_local = r.last_local_reconcile_at.as_deref().unwrap_or("never");
    let last_network = r.last_network_reconcile_at.as_deref().unwrap_or("never");
    let bypasses = if r.bypasses == 1 {
        "1 out-of-band bypass".to_owned()
    } else {
        format!("{} out-of-band bypasses", r.bypasses)
    };
    crate::render::row!(
        out,
        "reconcile (machine-wide): {} past SLA, {}, {bypasses}  (last local: {last_local}, last network: {last_network})",
        r.past_sla,
        plural(r.unverified_closes, "unverified close"),
    )?;
    if r.past_sla > 0 || r.unverified_closes > 0 {
        crate::render::row!(
            out,
            "  to do: run 'brot reconcile --all' to verify closes and inspect past-SLA objects"
        )?;
    }
    Ok(())
}

/// How a `doctor` run ends after printing its report: a claim recovery
/// that ended in `error` makes it exit with that error's code (with
/// several, the first error and exit status 1). A state that recovery
/// reports and leaves is a finding, not a failure, and keeps exit 0.
pub(crate) fn exit_error(d: &DoctorReport) -> Option<crate::render::ReportedExit> {
    let mut failed = d.core.recovery.iter().filter_map(|r| r.failure.clone());
    let first = failed.next()?;
    let several = failed.next().is_some();
    Some(crate::render::ReportedExit {
        error: first,
        status: several.then_some(1),
    })
}

/// The `name` form: objects with a recommended (or applied) fix, then the
/// recovered (or recoverable) claim leaders and `held` rows not already
/// named.
pub(crate) fn names(d: &DoctorReport) -> Vec<String> {
    let mut out: Vec<String> = d
        .core
        .objects
        .iter()
        .filter(|o| o.fix_recommended)
        .map(|o| o.id.to_string())
        .collect();
    for r in &d.core.recovery {
        let id = r.leader.to_string();
        if (r.changed || r.detail["would_change"] == true) && !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

fn with_kind(kind: &str, v: &impl serde::Serialize) -> Value {
    let mut v = json!(v);
    if let Some(map) = v.as_object_mut() {
        map.insert("kind".to_owned(), json!(kind));
    }
    v
}

/// The `jsonl` form: one line per object, session, candidate, harness hook
/// check (`hooks`) and harness attribution check (`attribution`), each with
/// a `kind`, then one `summary` line with the other sections.
pub(crate) fn jsonl(d: &DoctorReport, out: &mut dyn Write) -> io::Result<()> {
    for o in &d.core.objects {
        json_line(out, &with_kind("object", o))?;
    }
    for s in &d.core.sessions {
        json_line(out, &with_kind("session", s))?;
    }
    for r in &d.core.recovery {
        json_line(out, &with_kind("recovery", r))?;
    }
    if let Some(disc) = &d.core.discover {
        for c in &disc.candidates {
            json_line(out, &with_kind("candidate", c))?;
        }
    }
    for e in d.hooks.iter().flat_map(|h| &h.harnesses) {
        json_line(out, &with_kind("hooks", e))?;
    }
    for e in d.attribution.iter().flat_map(|a| &a.harnesses) {
        json_line(out, &with_kind("attribution", e))?;
    }
    let mut summary = json!(d);
    if let Some(map) = summary.as_object_mut() {
        map.remove("objects");
        map.remove("sessions");
        map.remove("recovery");
        if let Some(disc) = map.get_mut("discover").and_then(Value::as_object_mut) {
            disc.remove("candidates");
        }
        for key in ["hooks", "attribution"] {
            if let Some(section) = map.get_mut(key).and_then(Value::as_object_mut) {
                section.remove("harnesses");
            }
        }
        map.insert("kind".to_owned(), json!("summary"));
    }
    json_line(out, &summary)
}
