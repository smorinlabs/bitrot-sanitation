//! Rendering command results in `table`, `json`, `jsonl`, and `name`
//! (design §12.1; R7.2, FR-STAT-4). Machine shapes are pinned by `insta`
//! snapshots.

use std::io::{self, Write};

use bitrot_sanitation_core::model::Source;
use bitrot_sanitation_core::service::{
    BlockerEvaluation, BlockerView, Hint, ImportReport, MarkCleaned, ObjectDetail, ObjectSummary,
    PruneReport, Registered, SessionDetail, SessionSummary, ValidationItem, Verified,
};
use serde::Serialize;
use serde_json::json;

use crate::OutputFormat;

/// Pinned schema version stamped as `"v": 1` on agent-facing `-o json`
/// contracts (`status`, `sweep`, `check`, `session current|report`,
/// `object clean`, `skill view`; `L4-INTROSPECT-STATIC`).
pub const JSON_SCHEMA_V1: u8 = 1;

/// A command result, before rendering.
#[derive(Debug)]
pub enum Rendered {
    /// `object register`.
    Registered(Registered),
    /// `object list`.
    Objects(Vec<ObjectSummary>),
    /// One object after a change.
    Object(ObjectSummary),
    /// `object view`.
    ObjectDetail(Box<ObjectDetail>),
    /// `object mark-cleaned`.
    MarkCleaned(MarkCleaned),
    /// One blocker.
    Blocker(BlockerView),
    /// `blocker list`.
    Blockers(Vec<BlockerView>),
    /// `handoff` ownership facts and append-only history.
    Handoffs(
        bitrot_sanitation_core::config::Ownership,
        Vec<bitrot_sanitation_core::service::handoff::History>,
    ),
    /// `session list`.
    Sessions(Vec<SessionSummary>),
    /// `session view`.
    SessionDetail(Box<SessionDetail>),
    /// `session current` (rendered by `crate::session`).
    SessionCurrent(Box<crate::session::SessionCurrentPayload>),
    /// `session report` (rendered by `crate::session`).
    SessionReport(Box<crate::session::SessionReportPayload>),
    /// `blocker evaluate`: the results, and how many candidates the
    /// session-start refresh's deadline left unchecked.
    Evaluations(Vec<BlockerEvaluation>, usize),
    /// `blocker add`: the new blocker and its hints (also warned on stderr).
    BlockerAdded(BlockerView, Vec<String>),
    /// `db init` (Proposal #5).
    DbInit(crate::db::DbInitReport),
    /// `db export` to standard output: the export itself, in any format.
    Export(Vec<u8>),
    /// `db export --output-file`.
    Exported(crate::db::ExportWritten),
    /// `db import`.
    Imported(ImportReport),
    /// `db prune`.
    Pruned(PruneReport),
    /// A listing followed by hint lines; `hints[]` in JSON (design §7).
    Hinted(Box<Rendered>, Vec<Hint>),
    /// `blocker list` followed by validation work (FR-OBJ-5c).
    WithValidation(Box<Rendered>, Vec<ValidationItem>),
    /// `doctor`.
    Doctor(Box<bitrot_sanitation_core::service::DoctorReport>),
    /// `reconcile` (rendered by `crate::reconcile`).
    Reconcile(Box<bitrot_sanitation_core::service::ReconcileReport>),
    /// `maintain` (rendered by `crate::maintain`).
    Maintain(Box<crate::maintain::MaintainReport>),
    /// `object clean` (rendered by `crate::clean`).
    Clean {
        report: Box<bitrot_sanitation_core::service::CleanReport>,
        dry_run: bool,
    },
    /// `object restore` (rendered by `crate::quarantine`).
    Restored(bitrot_sanitation_core::service::Restored),
    /// `quarantine list` (rendered by `crate::quarantine`).
    Held(bitrot_sanitation_core::service::QuarantineList),
    /// `quarantine purge` (rendered by `crate::quarantine`).
    Purged(Box<bitrot_sanitation_core::service::PurgeReport>),
    /// `config view` (rendered by `crate::config`).
    ConfigView(Box<crate::config::ConfigView>),
    /// `config validate` (rendered by `crate::config`).
    ConfigValidated(crate::config::ConfigValidation),
    /// `rule list` (rendered by `crate::rule`).
    RuleList(Box<crate::rule::RuleListView>),
    /// `rule view` (rendered by `crate::rule`).
    RuleDetail(Box<crate::rule::RuleDetailView>),
    /// `rule explain` (rendered by `crate::rule`).
    RuleExplain(Box<crate::rule::RuleExplainView>),
    /// `check list` (rendered by `crate::check`).
    CheckList(Box<crate::check::CheckListView>),
    /// `check view` (rendered by `crate::check`).
    CheckDetail(Box<crate::check::CheckDetailView>),
    /// `status` and `sweep` (rendered by `crate::status_sweep`).
    StatusSweep(Box<bitrot_sanitation_core::service::StatusSweepReport>),
    /// `skill view` (rendered by `crate::skill`).
    SkillView(Box<crate::skill::SkillViewPayload>),
    /// `skill list` (rendered by `crate::skill`).
    SkillList(crate::skill::SkillListPayload),
    /// `skill status` (rendered by `crate::skill`).
    SkillStatus(bitrot_sanitation_setup::install::SkillStatusReport),
    /// `skill install` / `skill uninstall` (rendered by `crate::skill`).
    SkillMutation(bitrot_sanitation_setup::install::SkillMutationReport),
    /// `skill install --print` (rendered by `crate::skill`).
    SkillPrint(bitrot_sanitation_setup::print::SkillPrintReport),
    /// `skill compat` (rendered by `crate::skill`).
    SkillCompat(Box<bitrot_sanitation_core::skill::CapabilityNegotiation>),
    /// `skill generate` (rendered by `crate::skill`).
    SkillGenerate(Box<bitrot_sanitation_core::skill::GenerateReport>),
    /// Wrapper adding top-level `"maintenance_due": true` in JSON output (`Q5.A`).
    WithMaintenanceDue(Box<Rendered>),
}

impl Rendered {
    /// `inner` with `hints`, or `inner` alone when there are none.
    #[must_use]
    pub fn with_hints(inner: Rendered, hints: Vec<Hint>) -> Rendered {
        if hints.is_empty() {
            inner
        } else {
            Rendered::Hinted(Box::new(inner), hints)
        }
    }

    /// Wrap `inner` to emit `"maintenance_due": true` in JSON output when `due`.
    #[must_use]
    pub fn with_maintenance_due(inner: Rendered, due: bool) -> Rendered {
        if due {
            Rendered::WithMaintenanceDue(Box::new(inner))
        } else {
            inner
        }
    }

    /// Unwrap decorative wrappers (`WithMaintenanceDue`, `Hinted`, `WithValidation`).
    #[must_use]
    pub fn inner(&self) -> &Rendered {
        let mut cur = self;
        while let Rendered::WithMaintenanceDue(inner)
        | Rendered::Hinted(inner, _)
        | Rendered::WithValidation(inner, _) = cur
        {
            cur = inner;
        }
        cur
    }

    /// The failure a command still exits with after its results were
    /// printed (R6.3): one object of a batch refused, `quarantine purge`
    /// skipped a row, a worktree directory was left over. `None`: exit 0.
    #[must_use]
    pub fn exit_error(&self) -> Option<ReportedExit> {
        match self.inner() {
            Rendered::Clean { report, .. } => crate::clean::exit_error(report),
            Rendered::Purged(p) => crate::quarantine::exit_error(p),
            Rendered::Doctor(d) => crate::doctor::exit_error(d),
            Rendered::StatusSweep(s) => crate::status_sweep::exit_error(s),
            Rendered::SkillMutation(m) => crate::skill::exit_error(m),
            Rendered::SkillCompat(c) => crate::skill::compat_exit_error(c),
            Rendered::SkillGenerate(g) => crate::skill::generate_exit_error(g),
            Rendered::Maintain(m) => crate::maintain::exit_error(m),
            _ => None,
        }
    }
}

/// How a command ends after it printed its results (R6.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportedExit {
    /// Why the command fails.
    pub error: bitrot_sanitation_core::BrotError,
    /// The exit status, when it is not the error code's own: 1 for a batch
    /// or a purge in which some of several items failed.
    pub status: Option<u8>,
}

pub(crate) fn json_line(out: &mut dyn Write, v: &impl Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut *out, v).map_err(io::Error::other)?;
    writeln!(out)
}

/// Whether a table row or a stderr line shows `c` as `?`: a control
/// character (P08-T04), or an invisible or direction-changing code point
/// that could hide text or reorder what a reader sees (P09-T02, P06 review
/// F14).
#[must_use]
pub fn replaced(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

/// `text` with every [`replaced`] character as `?`.
#[must_use]
pub fn safe_text(text: &str) -> String {
    text.chars()
        .map(|c| if replaced(c) { '?' } else { c })
        .collect()
}

/// Write one table row (P08-T04): every [`replaced`] character in it, a
/// newline included, becomes `?`, because its values come from database
/// rows and files; a value can neither move the cursor, forge a row nor
/// hide or reorder text. The row's own line end is written after.
pub(crate) fn write_row(out: &mut dyn Write, args: std::fmt::Arguments<'_>) -> io::Result<()> {
    writeln!(out, "{}", safe_text(&args.to_string()))
}

/// [`write_row`] with `format!` arguments.
macro_rules! row {
    ($out:expr, $($arg:tt)*) => {
        $crate::render::write_row($out, format_args!($($arg)*))
    };
}
pub(crate) use row;

fn trust_label(t: Option<Source>) -> String {
    match t {
        Some(Source::AgentRequested) => "agent-requested, self-reported".to_owned(),
        Some(s) => s.to_string(),
        None => "no registrations".to_owned(),
    }
}

/// `(human, 2 registrations, needs validation)`.
fn tags(o: &ObjectSummary) -> String {
    // An imported registration's trust is no evidence: such an object
    // reads `imported by <importer>`, as `set by:` does (P09-T09).
    let mut parts = match (&o.imported_by, o.trust) {
        (Some(by), None) => vec![by.describe()],
        (Some(by), Some(t)) => vec![trust_label(Some(t)), by.describe()],
        (None, t) => vec![trust_label(t)],
    };
    if o.registrations > 1 {
        parts.push(format!("{} registrations", o.registrations));
    }
    if o.needs_validation {
        parts.push("needs validation".to_owned());
    }
    if o.orphaned {
        parts.push("orphaned".to_owned());
    }
    if o.overridden {
        parts.push("! overridden".to_owned());
    }
    format!("({})", parts.join(", "))
}

/// `09:14Z` from a stored timestamp (FR-OBJ-4b freshness).
fn hhmm(ts: &str) -> &str {
    ts.get(11..16).unwrap_or(ts)
}

pub(crate) fn object_line(o: &ObjectSummary, fresh: bool) -> String {
    let status = if fresh {
        format!("{} · as of {}Z", o.status, hhmm(&o.status_checked_at))
    } else {
        o.status.to_string()
    };
    let via = o
        .via_inferred_link
        .as_ref()
        .map(|rule| format!("  (via inferred link: {rule})"))
        .unwrap_or_default();
    format!(
        "{}  {}  {}  {}  {}{via}",
        o.id,
        o.type_key,
        o.locator,
        status,
        tags(o)
    )
}

/// `pr-merged-or-closed https://…`, the condition and its reference.
fn condition_text(b: &BlockerView) -> String {
    match &b.condition {
        Some(c) => format!("{c} {}", b.reference.as_deref().unwrap_or(""))
            .trim_end()
            .to_owned(),
        None => String::new(),
    }
}

/// `blk_1  obj_1  pr-merged-or-closed https://…  true · satisfied (why)`.
fn evaluation_line(e: &BlockerEvaluation) -> String {
    let mut line = format!(
        "{}  {}  {}  {}",
        e.blocker.id,
        e.blocker.object,
        condition_text(&e.blocker),
        e.result
    );
    if e.changed {
        line.push_str(&format!(" · {}", e.blocker.state));
    }
    if let Some(r) = &e.reason {
        line.push_str(&format!(" ({r})"));
    }
    line
}

pub(crate) fn blocker_line(b: &BlockerView) -> String {
    let what = match (&b.condition, &b.text) {
        (Some(c), _) => format!("{c} {}", b.reference.as_deref().unwrap_or("")),
        (None, Some(t)) => match &b.reference {
            Some(r) => format!("\"{t}\" ({r})"),
            None => format!("\"{t}\""),
        },
        (None, None) => String::new(),
    };
    // An unknown last check confirmed nothing, so it is not an "as of".
    let state = match (&b.last_evaluated_at, b.last_result.as_deref()) {
        (Some(ts), Some("unknown")) => {
            format!("{} · last check unknown at {}Z", b.state, hhmm(ts))
        }
        (Some(ts), _) => format!("{} · as of {}Z", b.state, hhmm(ts)),
        (None, _) => b.state.to_string(),
    };
    format!(
        "{}  {}  {}  {}  {}",
        b.id,
        b.object,
        b.kind,
        state,
        what.trim_end()
    )
}

fn session_line(s: &SessionSummary) -> String {
    format!(
        "{}  {}  {}  {}  {}  {} object{}",
        s.id,
        s.harness,
        s.harness_session_id,
        s.liveness,
        s.cleanup,
        s.objects,
        if s.objects == 1 { "" } else { "s" }
    )
}

fn table(r: &Rendered, out: &mut dyn Write) -> io::Result<()> {
    match r {
        Rendered::Registered(x) => row!(out, "{}", object_line(&x.object, false)),
        Rendered::Object(o) => row!(out, "{}", object_line(o, false)),
        Rendered::Objects(v) if v.is_empty() => row!(out, "no objects in scope"),
        Rendered::Objects(v) => v
            .iter()
            .try_for_each(|o| row!(out, "{}", object_line(o, true))),
        Rendered::ObjectDetail(d) => {
            let s = &d.summary;
            row!(out, "{}", object_line(s, true))?;
            row!(out, "  reason: {}", s.status_reason)?;
            if !s.close.is_empty() {
                let mut parts = Vec::new();
                if let Some(rule) = &s.close.rule {
                    parts.push(format!("rule={rule}"));
                }
                if let Some(v) = s.close.verified {
                    parts.push(format!("verified={}", v.as_str()));
                }
                if let Some(prior) = s.close.prior_status {
                    parts.push(format!("prior={}", prior.as_str()));
                }
                if s.close.bypass {
                    parts.push("bypass=true".to_owned());
                }
                row!(out, "  close: {}", parts.join("  "))?;
            }
            if let Some(sub) = &s.subtype {
                row!(out, "  subtype: {sub}")?;
            }
            crate::cloud::detail_lines(d, out)?;
            crate::watch::summaries(d.summary.id, &d.watches, out)?;
            row!(out, "  registrations:")?;
            for g in &d.registration_list {
                let ses = g.session.map(|s| format!(" {s}")).unwrap_or_default();
                let seen = if g.seen_count > 1 {
                    match &g.last_seen_at {
                        Some(ts) => format!("  (×{}, last seen {ts})", g.seen_count),
                        None => format!("  (×{})", g.seen_count),
                    }
                } else {
                    String::new()
                };
                row!(
                    out,
                    "    {}  {}{ses}  {}  {}{seen}",
                    g.id,
                    g.source,
                    g.created_at,
                    g.origin
                )?;
            }
            if !d.blockers.is_empty() {
                row!(out, "  blockers:")?;
                for b in &d.blockers {
                    row!(out, "    {}", blocker_line(b))?;
                }
            }
            for dep in &d.depends_on {
                row!(out, "  depends on: {dep}")?;
            }
            for dep in &d.depended_on_by {
                row!(out, "  depended on by: {dep}")?;
            }
            if !d.notes.is_empty() {
                row!(out, "  notes:")?;
                for n in &d.notes {
                    row!(out, "    {}  {}", n.created_at, n.body)?;
                }
            }
            row!(out, "  history:")?;
            for a in &d.history {
                let id = a.id.map(|i| i.to_string()).unwrap_or_default();
                row!(out, "    {id}  {}  {}  {}", a.ts, a.action, a.trust)?;
                if a.action == bitrot_sanitation_core::model::Action::Note
                    && a.detail["kind"] == "handoff-v1"
                    && let Some(session) = a.session
                {
                    row!(
                        out,
                        "      handoff {} by {session}  {}",
                        a.detail["op"].as_str().unwrap_or("?"),
                        a.detail["reason"].as_str().unwrap_or_default()
                    )?;
                }
            }
            Ok(())
        }
        Rendered::MarkCleaned(m) => {
            let how = match m.verified {
                Verified::Gone => "verified gone",
                Verified::Unverifiable => "not verifiable",
                Verified::Exists => "still exists",
            };
            row!(out, "{}  [{how}]", object_line(&m.object, false))?;
            if let Some(why) = &m.check_refused {
                row!(out, "  note: its check command was refused: {why}")?;
            }
            Ok(())
        }
        Rendered::Blocker(b) | Rendered::BlockerAdded(b, _) => {
            row!(out, "{}", blocker_line(b))
        }
        Rendered::Blockers(v) if v.is_empty() => row!(out, "no unresolved blockers in scope"),
        Rendered::Blockers(v) => v.iter().try_for_each(|b| row!(out, "{}", blocker_line(b))),
        Rendered::Evaluations(v, 0) if v.is_empty() => {
            row!(out, "no checked blockers to evaluate in scope")
        }
        Rendered::Evaluations(v, left) => {
            v.iter()
                .try_for_each(|e| row!(out, "{}", evaluation_line(e)))?;
            if *left > 0 {
                row!(
                    out,
                    "{} checked, {left} left: the refresh deadline stopped evaluation",
                    v.len()
                )?;
            }
            Ok(())
        }
        Rendered::Handoffs(policy, v) => crate::handoff::table(*policy, v, out),
        Rendered::Sessions(v) if v.is_empty() => row!(out, "no sessions"),
        Rendered::Sessions(v) => v.iter().try_for_each(|s| row!(out, "{}", session_line(s))),
        Rendered::SessionDetail(d) => {
            row!(out, "{}", session_line(&d.summary))?;
            row!(out, "  started: {}", d.summary.started_at)?;
            if let Some(p) = &d.harness_process {
                row!(
                    out,
                    "  recorded agent PID {}  started {}  {}",
                    p.pid,
                    p.started,
                    if p.shared {
                        "shared"
                    } else {
                        "exclusive use unproven"
                    }
                )?;
            }
            for l in &d.links {
                row!(
                    out,
                    "  {} {} {} ({}: {})",
                    l.src,
                    l.kind,
                    l.dst,
                    l.link_source,
                    l.rule
                )?;
            }
            for o in &d.object_ids {
                row!(out, "  object: {o}")?;
            }
            Ok(())
        }
        Rendered::SessionCurrent(p) => crate::session::current_table(p, out),
        Rendered::SessionReport(p) => crate::session::report_table(p, out),
        Rendered::DbInit(_)
        | Rendered::Export(_)
        | Rendered::Exported(_)
        | Rendered::Imported(_)
        | Rendered::Pruned(_) => crate::db::table(r, out),
        Rendered::Doctor(d) => crate::doctor::table(d, out),
        Rendered::Reconcile(r) => crate::reconcile::table(r, out),
        Rendered::Maintain(m) => crate::maintain::table(m, out),
        Rendered::Clean { report, dry_run } => crate::clean::table(report, *dry_run, out),
        Rendered::Restored(r) => crate::quarantine::restored_table(r, out),
        Rendered::Held(h) => crate::quarantine::held_table(h, out),
        Rendered::Purged(p) => crate::quarantine::purge_table(p, out),
        Rendered::ConfigView(v) => crate::config::view_table(v, out),
        Rendered::ConfigValidated(v) => crate::config::validate_table(v, out),
        Rendered::RuleList(v) => crate::rule::list_table(v, out),
        Rendered::RuleDetail(v) => crate::rule::detail_table(v, out),
        Rendered::RuleExplain(v) => crate::rule::explain_table(v, out),
        Rendered::CheckList(v) => crate::check::list_table(v, out),
        Rendered::CheckDetail(v) => crate::check::detail_table(v, out),
        Rendered::StatusSweep(v) => crate::status_sweep::table(v, out),
        Rendered::SkillView(v) => crate::skill::view_table(v, out),
        Rendered::SkillList(v) => crate::skill::list_table(v, out),
        Rendered::SkillStatus(v) => crate::skill::status_table(v, out),
        Rendered::SkillMutation(v) => crate::skill::mutation_table(v, out),
        Rendered::SkillPrint(v) => crate::skill::print_table(v, out),
        Rendered::SkillCompat(v) => crate::skill::compat_table(v, out),
        Rendered::SkillGenerate(v) => crate::skill::generate_table(v, out),
        Rendered::WithValidation(inner, items) => {
            table(inner, out)?;
            if items.is_empty() {
                return Ok(());
            }
            row!(out, "needs validation ({}):", items.len())?;
            items
                .iter()
                .try_for_each(|v| row!(out, "  {}  {}", object_line(&v.object, true), v.label))
        }
        Rendered::Hinted(inner, hints) => {
            let unresolved = hints
                .iter()
                .any(|h| h.kind == bitrot_sanitation_core::service::UNRESOLVED_ATTRIBUTION_KIND);
            let is_empty_scoped = match inner.as_ref() {
                Rendered::Objects(v) => v.is_empty(),
                Rendered::Blockers(v) => v.is_empty(),
                Rendered::Evaluations(v, 0) => v.is_empty(),
                Rendered::Reconcile(_) => true,
                _ => false,
            };
            if !(unresolved && is_empty_scoped) {
                table(inner, out)?;
            }
            hints.iter().try_for_each(|h| row!(out, "{}", h.message))
        }
        Rendered::WithMaintenanceDue(inner) => table(inner, out),
    }
}

fn names(r: &Rendered, out: &mut dyn Write) -> io::Result<()> {
    let ids: Vec<String> = match r {
        Rendered::Registered(x) => vec![x.object.id.to_string()],
        Rendered::Object(o) => vec![o.id.to_string()],
        Rendered::Objects(v) => v.iter().map(|o| o.id.to_string()).collect(),
        Rendered::ObjectDetail(d) => vec![d.summary.id.to_string()],
        Rendered::MarkCleaned(m) => vec![m.object.id.to_string()],
        Rendered::Blocker(b) | Rendered::BlockerAdded(b, _) => vec![b.id.to_string()],
        Rendered::Blockers(v) => v.iter().map(|b| b.id.to_string()).collect(),
        Rendered::Handoffs(_, v) => v.iter().map(|s| s.id.to_string()).collect(),
        Rendered::Sessions(v) => v.iter().map(|s| s.id.to_string()).collect(),
        Rendered::SessionDetail(d) => vec![d.summary.id.to_string()],
        Rendered::SessionCurrent(p) => crate::session::current_names(p),
        Rendered::SessionReport(p) => crate::session::report_names(p),
        Rendered::Evaluations(v, _) => v.iter().map(|e| e.blocker.id.to_string()).collect(),
        Rendered::DbInit(_)
        | Rendered::Export(_)
        | Rendered::Exported(_)
        | Rendered::Imported(_) => Vec::new(),
        Rendered::Pruned(p) => p.objects.iter().map(|o| o.id.to_string()).collect(),
        Rendered::Doctor(d) => crate::doctor::names(d),
        Rendered::Reconcile(r) => crate::reconcile::names(r),
        Rendered::Maintain(m) => crate::maintain::names(m),
        Rendered::Clean { report, .. } => crate::clean::names(report),
        Rendered::Restored(r) => vec![r.id.to_string()],
        Rendered::Held(h) => {
            let mut out = Vec::new();
            for id in h
                .held
                .iter()
                .map(|i| i.object.to_string())
                .chain(h.backup_refs.iter().map(|b| b.object.to_string()))
            {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
            out
        }
        Rendered::Purged(p) => {
            let mut out = Vec::new();
            for id in p
                .purged
                .iter()
                .map(|i| i.object.to_string())
                .chain(p.purged_backup_refs.iter().map(|b| b.object.to_string()))
            {
                if !out.contains(&id) {
                    out.push(id);
                }
            }
            out
        }
        Rendered::ConfigView(v) => crate::config::view_names(v),
        Rendered::ConfigValidated(_) => Vec::new(),
        Rendered::RuleList(v) => crate::rule::list_names(v),
        Rendered::RuleDetail(v) => vec![v.id.to_owned()],
        Rendered::RuleExplain(v) => crate::rule::explain_names(v),
        Rendered::CheckList(v) => crate::check::list_names(v),
        Rendered::CheckDetail(v) => vec![v.id.to_owned()],
        Rendered::StatusSweep(v) => crate::status_sweep::names(v),
        Rendered::SkillView(v) => v
            .topic
            .map_or_else(|| vec![v.mode.to_owned()], |t| vec![t.to_owned()]),
        Rendered::SkillList(v) => crate::skill::list_names(v),
        Rendered::SkillStatus(v) => crate::skill::status_names(v),
        Rendered::SkillMutation(v) => crate::skill::mutation_names(v),
        Rendered::SkillPrint(v) => crate::skill::print_names(v),
        Rendered::SkillCompat(v) => crate::skill::compat_names(v),
        Rendered::SkillGenerate(v) => crate::skill::generate_names(v),
        Rendered::Hinted(inner, _)
        | Rendered::WithValidation(inner, _)
        | Rendered::WithMaintenanceDue(inner) => {
            return names(inner, out);
        }
    };
    ids.iter().try_for_each(|i| writeln!(out, "{i}"))
}

/// The one JSON document for `-o json`.
#[must_use]
pub fn json_document(r: &Rendered) -> serde_json::Value {
    match r {
        Rendered::Registered(x) => json!(x),
        Rendered::Object(o) => json!({ "object": o }),
        Rendered::Objects(v) => json!({ "objects": v }),
        Rendered::ObjectDetail(d) => json!({ "object": d }),
        Rendered::MarkCleaned(m) => json!(m),
        Rendered::Blocker(b) => json!({ "blocker": b }),
        Rendered::BlockerAdded(b, hints) if hints.is_empty() => json!({ "blocker": b }),
        // Same `hints[]` shape (`kind`, `message`) as the listings' hints.
        Rendered::BlockerAdded(b, hints) => json!({
            "blocker": b,
            "hints": hints
                .iter()
                .map(|h| json!({ "kind": "branch-not-ahead", "message": h }))
                .collect::<Vec<_>>(),
        }),
        Rendered::Blockers(v) => json!({ "blockers": v }),
        Rendered::Handoffs(policy, v) => {
            json!({"v": JSON_SCHEMA_V1, "ownership":policy, "objects":v})
        }
        Rendered::Sessions(v) => json!({ "sessions": v }),
        Rendered::SessionDetail(d) => json!({ "session": d }),
        Rendered::SessionCurrent(p) => crate::session::current_json(p),
        Rendered::SessionReport(p) => crate::session::report_json(p),
        Rendered::Evaluations(v, 0) => json!({ "evaluations": v }),
        Rendered::Evaluations(v, left) => json!({ "evaluations": v, "left": left }),
        Rendered::DbInit(i) => json!({ "init": i }),
        Rendered::Export(b) => serde_json::from_slice(b).unwrap_or_default(),
        Rendered::Exported(e) => json!({ "export": e }),
        Rendered::Imported(i) => json!({ "import": i }),
        Rendered::Pruned(p) => json!({ "prune": p }),
        Rendered::Doctor(d) => json!({ "doctor": d }),
        Rendered::Reconcile(r) => crate::reconcile::json_doc(r),
        Rendered::Maintain(m) => crate::maintain::json_doc(m),
        Rendered::Clean { report, .. } => crate::clean::json(report),
        Rendered::Restored(r) => json!({ "restored": r }),
        Rendered::Held(h) => json!(h),
        Rendered::Purged(p) => json!({ "purge": p }),
        Rendered::ConfigView(v) => crate::config::view_json(v),
        Rendered::ConfigValidated(v) => json!(v),
        Rendered::RuleList(v) => crate::rule::list_json(v),
        Rendered::RuleDetail(v) => json!({ "rule": v }),
        Rendered::RuleExplain(v) => json!({ "explain": v }),
        Rendered::CheckList(v) => crate::check::list_json(v),
        Rendered::CheckDetail(v) => crate::check::detail_json(v),
        Rendered::StatusSweep(v) => crate::status_sweep::json_doc(v),
        Rendered::SkillView(v) => crate::skill::view_json(v),
        Rendered::SkillList(v) => crate::skill::list_json(v),
        Rendered::SkillStatus(v) => json!(v),
        Rendered::SkillMutation(v) => json!(v),
        Rendered::SkillPrint(v) => json!(v),
        Rendered::SkillCompat(v) => json!(v),
        Rendered::SkillGenerate(v) => json!(v),
        Rendered::WithValidation(inner, items) => {
            let mut doc = json_document(inner);
            if let Some(map) = doc.as_object_mut() {
                map.insert("needs_validation".to_owned(), json!(items));
            }
            doc
        }
        Rendered::Hinted(inner, hints) => {
            let mut doc = json_document(inner);
            if let Some(map) = doc.as_object_mut() {
                if hints
                    .iter()
                    .any(|h| h.kind == bitrot_sanitation_core::service::UNRESOLVED_ATTRIBUTION_KIND)
                {
                    map.insert(
                        "scope".to_owned(),
                        json!(bitrot_sanitation_core::service::UNRESOLVED_ATTRIBUTION_KIND),
                    );
                }
                map.insert("hints".to_owned(), json!(hints));
            }
            doc
        }
        Rendered::WithMaintenanceDue(inner) => {
            let mut doc = json_document(inner);
            if let Some(map) = doc.as_object_mut() {
                map.insert("maintenance_due".to_owned(), json!(true));
            }
            doc
        }
    }
}

/// Write `r` in `format`.
///
/// # Errors
/// Any error from writing to `out`.
pub fn render(r: &Rendered, format: OutputFormat, out: &mut dyn Write) -> io::Result<()> {
    if let Rendered::Export(bytes) = r {
        return out.write_all(bytes);
    }
    match format {
        OutputFormat::Table => table(r, out),
        OutputFormat::Name => names(r, out),
        OutputFormat::Json => json_line(out, &json_document(r)),
        OutputFormat::Jsonl => match r {
            Rendered::Objects(v) => v.iter().try_for_each(|o| json_line(out, o)),
            Rendered::Blockers(v) => v.iter().try_for_each(|b| json_line(out, b)),
            Rendered::Handoffs(_, v) => v.iter().try_for_each(|s| json_line(out, s)),
            Rendered::Sessions(v) => v.iter().try_for_each(|s| json_line(out, s)),
            Rendered::SessionReport(p) => crate::session::report_jsonl(p, out),
            Rendered::Evaluations(v, _) => v.iter().try_for_each(|e| json_line(out, e)),
            Rendered::Doctor(d) => crate::doctor::jsonl(d, out),
            Rendered::Reconcile(r) => crate::reconcile::jsonl(r, out),
            Rendered::Maintain(m) => crate::maintain::jsonl(m, out),
            Rendered::Clean { report, .. } => crate::clean::jsonl(report, out),
            Rendered::RuleList(v) => crate::rule::list_jsonl(v, out),
            Rendered::CheckList(v) => crate::check::list_jsonl(v, out),
            Rendered::StatusSweep(v) => crate::status_sweep::jsonl(v, out),
            Rendered::SkillList(v) => crate::skill::list_jsonl(v, out),
            Rendered::SkillStatus(v) => crate::skill::status_jsonl(v, out),
            Rendered::SkillMutation(v) => crate::skill::mutation_jsonl(v, out),
            Rendered::SkillPrint(v) => crate::skill::print_jsonl(v, out),
            Rendered::SkillCompat(v) => crate::skill::compat_jsonl(v, out),
            Rendered::SkillGenerate(v) => crate::skill::generate_jsonl(v, out),
            Rendered::Held(h) => {
                for i in &h.held {
                    json_line(out, i)?;
                }
                for b in &h.backup_refs {
                    json_line(out, b)?;
                }
                Ok(())
            }
            Rendered::Hinted(inner, _) | Rendered::WithMaintenanceDue(inner) => {
                render(inner, format, out)
            }
            Rendered::WithValidation(inner, items) => {
                render(inner, format, out)?;
                items.iter().try_for_each(|v| json_line(out, v))
            }
            other => json_line(out, &json_document(other)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bitrot_sanitation_core::model::{
        CloseMetadata, ObjectId, RegistrationId, SessionId, Source, Status,
    };
    use bitrot_sanitation_core::service::{ObjectDetail, ObjectSummary, RegistrationView};

    fn sample_detail(seen_count: i64, last_seen_at: Option<&str>) -> ObjectDetail {
        ObjectDetail {
            watches: Vec::new(),
            summary: ObjectSummary {
                id: ObjectId(1),
                type_key: "pr".to_owned(),
                subtype: None,
                locator: "https://github.com/acme/demo/pull/42".to_owned(),
                status: Status::Active,
                status_reason: "registered".to_owned(),
                status_checked_at: "2026-11-12T09:00:00.000Z".to_owned(),
                orphaned: false,
                needs_validation: true,
                validation_reason: Some(
                    bitrot_sanitation_core::model::ValidationReason::HookCapture,
                ),
                trust: Some(Source::Hook),
                imported_by: None,
                registrations: 1,
                open_blockers: 0,
                created_at: "2026-11-12T09:00:00.000Z".to_owned(),
                updated_at: "2026-11-12T09:00:00.000Z".to_owned(),
                via_inferred_link: None,
                overridden: false,
                close: CloseMetadata::NONE,
            },
            locator_fields: serde_json::json!({ "url": "https://github.com/acme/demo/pull/42" }),
            registration_list: vec![RegistrationView {
                id: RegistrationId(1),
                session: Some(SessionId(1)),
                source: Source::Hook,
                origin: "post-tool-use:gh-pr-create".to_owned(),
                created_at: "2026-11-12T09:00:00.000Z".to_owned(),
                seen_count,
                last_seen_at: last_seen_at.map(str::to_owned),
            }],
            blockers: Vec::new(),
            depends_on: Vec::new(),
            depended_on_by: Vec::new(),
            notes: Vec::new(),
            history: Vec::new(),
            delete_command: None,
            check_command: None,
            check_timeout_ms: None,
        }
    }

    #[test]
    fn object_view_renders_repeat_counter_only_when_seen_more_than_once() {
        let single = Rendered::ObjectDetail(Box::new(sample_detail(1, None)));
        let mut table_buf = Vec::new();
        render(&single, OutputFormat::Table, &mut table_buf).unwrap();
        let table_str = String::from_utf8(table_buf).unwrap();
        assert!(!table_str.contains("×"), "{table_str}");
        let mut json_buf = Vec::new();
        render(&single, OutputFormat::Json, &mut json_buf).unwrap();
        let json_val: serde_json::Value = serde_json::from_slice(&json_buf).unwrap();
        let reg = &json_val["object"]["registration_list"][0];
        assert!(reg.get("seen_count").is_none(), "{reg}");
        assert!(reg.get("last_seen_at").is_none(), "{reg}");

        let repeated =
            Rendered::ObjectDetail(Box::new(sample_detail(3, Some("2026-11-12T09:15:00.000Z"))));
        let mut table_buf = Vec::new();
        render(&repeated, OutputFormat::Table, &mut table_buf).unwrap();
        let table_str = String::from_utf8(table_buf).unwrap();
        assert!(
            table_str.contains("(×3, last seen 2026-11-12T09:15:00.000Z)"),
            "{table_str}"
        );
        let mut json_buf = Vec::new();
        render(&repeated, OutputFormat::Json, &mut json_buf).unwrap();
        let json_val: serde_json::Value = serde_json::from_slice(&json_buf).unwrap();
        let reg = &json_val["object"]["registration_list"][0];
        assert_eq!(reg["seen_count"], 3);
        assert_eq!(reg["last_seen_at"], "2026-11-12T09:15:00.000Z");
    }
}
