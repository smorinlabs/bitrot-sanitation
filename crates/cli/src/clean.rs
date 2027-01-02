//! `brot object clean` (design §9): dispatched before the store opens,
//! because `--dry-run` may not create or migrate anything (§9.3). Lane D
//! owns this file after the foundation.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::sync::Arc;
use unicode_width::UnicodeWidthStr;

use crate::render::row;

use bitrot_sanitation_core::clean::plan_view;

use bitrot_sanitation_core::config::Config;
use bitrot_sanitation_core::context::Caller;
use bitrot_sanitation_core::model::{ObjectId, Source};
use bitrot_sanitation_core::ports::Ports;
use bitrot_sanitation_core::service::{
    CleanDisplay, CleanReport, CleanRequest, CleanResult, Services,
};
use bitrot_sanitation_core::store::Store;
use bitrot_sanitation_core::{BrotError, ErrorCode, Exit};

use crate::commands::CleanArgs;
use crate::{OutputFormat, Runtime, UnmigratedStore};

/// Run the pipeline for every ID on the command line.
///
/// # Errors
/// The failing object's code.
pub(crate) fn run(
    a: &CleanArgs,
    rt: &Runtime<'_>,
    caller: &Caller,
    config: &Config,
    no_input: bool,
    format: OutputFormat,
) -> Result<(CleanReport, Arc<dyn Store>), BrotError> {
    let store = if a.dry_run {
        match (rt.open_read_only)()? {
            UnmigratedStore::Current(s) => s,
            UnmigratedStore::Behind(v) => {
                return Err(crate::db_behind(v, (rt.database_facts)().latest));
            }
            UnmigratedStore::Missing => {
                return Err(BrotError::new(
                    bitrot_sanitation_core::ErrorCode::NotFound,
                    "no database: nothing is registered",
                ));
            }
        }
    } else {
        (rt.open_store)()?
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
    let mode = a.mode.map(Into::into);
    let req = CleanRequest {
        ids: &a.ids,
        mode,
        dry_run: a.dry_run,
        force: a.force,
        force_agent: a.force_agent,
        overrides: &a.overrides,
        reason: a.reason.as_deref(),
        yes: a.yes,
        expect_plan: a.expect_plan.as_deref(),
        fail_fast: a.fail_fast,
        no_input,
        stdin_tty: rt.env.stdin_tty,
        config,
        confirm: rt.prompt,
        forge: rt.forge,
        liveness: rt.liveness,
        caller_cwd: rt.env.cwd.as_deref(),
        from_sweep: false,
        sweep_plan_fingerprint: None,
        expected_sweep_target: None,
        human_tty_session_target: false,
    };
    let report = if a.preserve_local {
        svc.preserve_local(
            caller,
            &req,
            rt.clean,
            rt.watch_host,
            a.delegate_to.as_deref(),
            a.revoke_delegation,
        )?
    } else {
        let columns = rt.env.prompt_columns;
        if format == OutputFormat::Table
            && caller.source == Source::Human
            && req.stdin_tty
            && let Some(read) = rt.clean_prompt
        {
            let ask = |question: &str| {
                let mut text = question
                    .lines()
                    .map(|line| layout(line, columns))
                    .collect::<Vec<_>>()
                    .join("\n");
                let hint = "(d for details)";
                let last = text.rsplit('\n').next().unwrap_or_default();
                let split = columns
                    .is_some_and(|width| last.width() + hint.len() + "  [y/N] ".len() > width);
                text.push(if split { '\n' } else { ' ' });
                text.push_str(hint);
                read(&text)
            };
            svc.object_clean_with_display(
                caller,
                &req,
                rt.clean,
                CleanDisplay {
                    details: a.details,
                    fits: Some(&|line| fits(line, columns)),
                    ask: Some(&ask),
                },
            )?
        } else {
            svc.object_clean_with_details(caller, &req, rt.clean, a.details)?
        }
    };
    Ok((report, store))
}

/// Only executed objects have a receipt, even with `--expect-plan`.
pub(crate) fn table(r: &CleanReport, out: &mut dyn Write) -> io::Result<()> {
    table_with_options(r, out, false, false, None)
}

fn fits(line: &str, columns: Option<usize>) -> bool {
    columns.is_none_or(|w| crate::render::safe_text(line).width() <= w)
}

/// Break only at a known label boundary. In particular, never wrap inside
/// a command, path, ref or fingerprint, even if it exceeds the terminal.
fn layout(line: &str, columns: Option<usize>) -> String {
    let line = crate::render::safe_text(line);
    let Some(width) = columns.filter(|&w| line.width() > w) else {
        return line;
    };
    // Four-space inventory and evidence rows can themselves look like labels.
    let Some(body) = line.strip_prefix("  ").filter(|s| !s.starts_with(' ')) else {
        return line;
    };
    if let Some((label, value)) = body.split_once(": ")
        && matches!(
            label,
            "Action"
                | "Root"
                | "Target"
                | "Repository"
                | "Branch"
                | "Worktree"
                | "Backup ref"
                | "backup ref"
                | "Restore"
                | "Restore before purge"
                | "Archive"
                | "Quarantine"
                | "Planned destination"
                | "Planned Git command"
                | "Root for relative paths"
                | "run"
                | "then"
                | "Tip"
                | "Commit"
                | "Overridden by brot (risk remains)"
                | "Not recoverable from brot"
                | "Permanent loss"
        )
    {
        if matches!(label, "Permanent loss" | "Not recoverable from brot") {
            return format!("  {label}:\n{}", wrap_notice(value, width));
        }
        return format!("  {label}:\n    {value}");
    }
    // Wrap fixed prose only. Evidence and arbitrary stored text remain intact.
    if body.starts_with("Save HEAD, staged and unstaged patches,")
        || body.starts_with("Back up Git refs only.")
        || body.starts_with("Hard deletion: no backup")
        || (body.starts_with("Remove ") && body.ends_with("Link targets stay intact."))
    {
        return wrap_notice(body, width);
    }
    line
}

fn wrap_notice(body: &str, width: usize) -> String {
    let mut text = String::from("  ");
    let mut used = 2;
    for word in body.split_whitespace() {
        if used > 2 && used + 1 + word.width() > width {
            text.push_str("\n  ");
            used = 2;
        }
        if used > 2 {
            text.push(' ');
            used += 1;
        }
        text.push_str(word);
        used += word.width();
    }
    text
}

fn result_kind(o: &CleanResult) -> &str {
    match &o.error {
        Some(e) if e.code.is_signal() => "interrupted",
        Some(_) if o.receipt.is_some() => "finished with error",
        Some(e) if e.code == ErrorCode::ConsentUnavailable => "without consent",
        Some(e) if matches!(e.code.exit(), Exit::Runtime | Exit::NotFound) => "failed",
        Some(_) => "blocked",
        None => &o.outcome,
    }
}

fn result_label(o: &CleanResult) -> String {
    match (o.code, &o.receipt) {
        (Some(code), Some(_)) => format!("{} {} with error {code}", o.id, o.outcome),
        (Some(code), None) if o.outcome == "planned" => format!("{} blocked {code}", o.id),
        (Some(code), None) => format!("{} {} {code}", o.id, o.outcome),
        (None, _) => format!("{} {}", o.id, o.outcome),
    }
}

/// Keep the status word readable without styling. Only these constant escape
/// sequences may bypass the table row sanitizer, never a value from the plan.
fn heading(out: &mut dyn Write, line: &str, color: bool, tone: &str) -> io::Result<()> {
    if color {
        writeln!(out, "\x1b[{tone}m{}\x1b[0m", crate::render::safe_text(line))
    } else {
        row!(out, "{line}")
    }
}

pub(crate) fn table_with_options(
    r: &CleanReport,
    out: &mut dyn Write,
    details: bool,
    color: bool,
    columns: Option<usize>,
) -> io::Result<()> {
    if let Some(order) = &r.reordered {
        let names: Vec<String> = order.iter().map(ToString::to_string).collect();
        row!(
            out,
            "note: batch reordered borrowers-first: {}",
            names.join(", ")
        )?;
    }
    let mut targets = r.batch_targets.iter().peekable();
    let aligned = if r.batch {
        batch_header(r, out, columns)?
    } else {
        None
    };
    for o in &r.objects {
        // Fail-fast during staging can omit even earlier, unexecuted plans.
        // Merge the results with the ordered request without changing either.
        while targets.peek().is_some_and(|(id, _)| *id != o.id) {
            if let Some((id, name)) = targets.next() {
                skipped(out, *id, name.as_deref(), columns)?;
            }
        }
        let target = targets.next().and_then(|(_, name)| name.as_deref());
        let receipt = item_header(o, out, target, r.batch, aligned, columns, color)?;
        // A dry run already has individual reasons and evidence. Avoid
        // repeating the same checks in a joined error and in the plan.
        let has_checks = !o.pre_gate_refusals.is_empty()
            || o.plan
                .as_ref()
                .is_some_and(|p| p.refusals.iter().any(|r| !r.cleared));
        if (o.receipt.is_some() || !has_checks)
            && let Some(m) = &o.message
        {
            // The prompt knows only about this decision. In a sequential
            // batch, an earlier item may already have completed.
            if r.batch
                && o.error
                    .as_ref()
                    .is_some_and(|e| e.code.is_signal() || e.code == ErrorCode::ConsentUnavailable)
                && let Some(reason) = m.strip_suffix("; nothing was cleaned")
            {
                row!(out, "  {reason}. This item was not cleaned.")?;
            } else {
                row!(out, "  {m}")?;
            }
        } else if !o.pre_gate_refusals.is_empty()
            && let Some(hint) = o.error.as_ref().and_then(|e| e.hint.as_ref())
            && !o
                .pre_gate_refusals
                .iter()
                .any(|r| r.hint.as_ref() == Some(hint))
        {
            // An --expect-plan result can add guidance after inspection.
            row!(out, "  Next: {hint}")?;
        }
        for line in receipt {
            writeln!(out, "{}", layout(&format!("  {line}"), columns))?;
        }
        if r.batch
            && !details
            && o.receipt.is_some()
            && let Some(p) = &o.plan
        {
            for check in p.refusals.iter().filter(|check| check.overridden()) {
                row!(out, "  Overridden: {}", check.key)?;
            }
        }
        preservation(o.preservation.as_ref(), out)?;
        if o.receipt.is_some() {
            if !details {
                continue;
            }
            row!(out, "Plan for {} (actual result above)", o.id)?;
        }
        for check in &o.pre_gate_refusals {
            if o.plan.as_ref().is_some_and(|p| {
                p.refusals.iter().any(|r| {
                    Some(r.key) == check.key
                        && r.message == check.message
                        && r.evidence == check.evidence
                })
            }) {
                continue;
            }
            let code = check
                .key
                .map_or_else(|| check.code.to_owned(), |k| k.to_string());
            row!(
                out,
                "  Blocked: {code} [{}] ({})",
                check.risk_class,
                check.stage
            )?;
            row!(out, "    {}", check.message)?;
            for entry in &check.evidence {
                row!(out, "    {entry}")?;
            }
            if let Some(hint) = &check.hint {
                row!(out, "    Next: {hint}")?;
            }
        }
        if let Some(p) = &o.plan {
            for line in plan_view::lines(p) {
                writeln!(out, "{}", layout(&line, columns))?;
            }
        } else {
            if !r.batch {
                row!(out, "  policy: {}", o.effective_policy)?;
                row!(out, "  risk: {}", o.risk_class)?;
            }
            if let Some(loss) = &o.ignored_loss {
                for line in plan_view::ignored_lines(loss) {
                    row!(out, "{line}")?;
                }
            }
        }
    }
    if r.batch {
        for (id, name) in targets {
            skipped(out, *id, name.as_deref(), columns)?;
        }
        totals(r, out, columns)?;
    }
    if let Some(fp) = &r.plan_fingerprint {
        row!(out, "plan_fingerprint:")?;
        row!(out, "  {fp}")?;
    }
    Ok(())
}

fn batch_header(
    r: &CleanReport,
    out: &mut dyn Write,
    columns: Option<usize>,
) -> io::Result<Option<usize>> {
    row!(out, "Batch policy: {}", r.effective_policy)?;
    // IDs, outcome words, codes and risk names are all ASCII.
    let pad = r
        .objects
        .iter()
        .map(|o| result_label(o).len())
        .max()
        .unwrap_or(0)
        .max(17);
    let labels = format!(
        "{:<pad$}  {:<9}  Action or target",
        "Object and result", "Risk"
    );
    if fits(&labels, columns) {
        row!(out, "{labels}")?;
        return Ok(Some(pad));
    }
    Ok(None)
}

/// Return the part of the receipt not already shown in the heading.
fn item_header<'a>(
    o: &'a CleanResult,
    out: &mut dyn Write,
    target: Option<&str>,
    batch: bool,
    aligned: Option<usize>,
    columns: Option<usize>,
    color: bool,
) -> io::Result<&'a [String]> {
    let tone = if o.code.is_some() {
        "31"
    } else if o.receipt.is_some() {
        "32"
    } else {
        "36"
    };
    let mut receipt = o.receipt.as_deref().unwrap_or_default().iter();
    let action =
        if o.code.is_none() && (!batch || o.plan.as_ref().is_some_and(|p| !p.roots.is_empty())) {
            receipt.next()
        } else {
            None
        };
    let header = result_label(o);
    if batch {
        // Only consume the first receipt line here if it identifies a
        // path. A branch also needs the repository to distinguish it.
        let description = action
            .cloned()
            .unwrap_or_else(|| format!("Target: {}", target.unwrap_or("unavailable")));
        let mut separate = true;
        if let Some(pad) = aligned {
            let prefix = format!("{header:<pad$}  {}", o.risk_class);
            let summary = format!(
                "{header:<pad$}  {:<9}  {description}",
                o.risk_class.as_str()
            );
            separate = !fits(&summary, columns);
            heading(out, if separate { &prefix } else { &summary }, color, tone)?;
        } else {
            heading(out, &header, color, tone)?;
            row!(out, "  Risk: {}", o.risk_class)?;
        }
        if separate {
            writeln!(out, "{}", layout(&format!("  {description}"), columns))?;
        }
    } else if let Some(first) = action {
        let combined = format!("{header}: {first}");
        if fits(&combined, columns) {
            heading(out, &combined, color, tone)?;
        } else {
            heading(out, &header, color, tone)?;
            writeln!(out, "{}", layout(&format!("  {first}"), columns))?;
        }
    } else {
        heading(out, &header, color, tone)?;
    }
    Ok(receipt.as_slice())
}

fn totals(r: &CleanReport, out: &mut dyn Write, columns: Option<usize>) -> io::Result<()> {
    let mut counts = BTreeMap::new();
    for o in &r.objects {
        *counts.entry(result_kind(o)).or_insert(0) += 1;
    }
    let omitted = r.batch_targets.len().saturating_sub(r.objects.len());
    if omitted != 0 {
        counts.insert("skipped", omitted);
    }
    let completed = r
        .objects
        .iter()
        .any(|o| o.error.is_none() && o.outcome != "planned");
    let status = if completed && r.objects.iter().any(|o| o.error.is_some()) {
        "Partial failure"
    } else {
        "Batch"
    };
    let total = format!("{status}: {} total", r.batch_targets.len());
    let parts: Vec<_> = counts
        .iter()
        .map(|(kind, n)| format!("{n} {kind}"))
        .collect();
    let combined = format!("{total}, {}", parts.join(", "));
    if columns.is_some_and(|w| combined.len() > w) {
        row!(out, "{total}")?;
        for part in parts {
            row!(out, "  {part}")?;
        }
    } else {
        row!(out, "{combined}")?;
    }
    Ok(())
}

fn skipped(
    out: &mut dyn Write,
    id: ObjectId,
    name: Option<&str>,
    columns: Option<usize>,
) -> io::Result<()> {
    row!(out, "{id} skipped")?;
    if let Some(name) = name {
        writeln!(out, "{}", layout(&format!("  Target: {name}"), columns))?;
    }
    Ok(())
}

fn preservation(value: Option<&serde_json::Value>, out: &mut dyn Write) -> io::Result<()> {
    if let Some(r) = value {
        row!(
            out,
            "  Publication: {}",
            r["evidence"]["publication"].as_str().unwrap_or("unknown")
        )?;
        if let Some(reason) = r["evidence"]["reason"].as_str() {
            row!(out, "    {reason}")?;
        }
        row!(
            out,
            "  {} retention",
            r["retention"].as_str().unwrap_or("unknown")
        )?;
        if let Some(bundle) = r["bundle"].as_str() {
            if r["verified"] == true {
                row!(out, "  Verified local recovery bundle: {bundle}")?;
            } else {
                row!(out, "  Planned bundle destination: {bundle}")?;
            }
            row!(
                out,
                "  Local recovery only. Keep an off-machine copy of unique work."
            )?;
        } else if let Some(next) = r["next"].as_str() {
            row!(out, "  {next}")?;
        }
        if let Some(worker) = r["worker"].as_str() {
            row!(out, "  scoped worker: {worker}")?;
        }
    }
    Ok(())
}

/// The IDs, for `-o name`.
pub(crate) fn names(r: &CleanReport) -> Vec<String> {
    r.objects.iter().map(|o| o.id.to_string()).collect()
}

/// The `-o json` document (pinned schema `"v": 1`).
pub(crate) fn json(r: &CleanReport) -> serde_json::Value {
    serde_json::json!({
        "v": crate::render::JSON_SCHEMA_V1,
        "clean": r,
    })
}

/// One line per object, for `-o jsonl`.
pub(crate) fn jsonl(r: &CleanReport, out: &mut dyn Write) -> io::Result<()> {
    r.objects
        .iter()
        .try_for_each(|o| crate::render::json_line(out, o))
}

/// The failure `object clean` exits with after printing its results
/// (R6.3): one object of a batch refused, a dry run's uncleared refusal,
/// a worktree directory left over, a signal after step 10d. `None` when
/// every object succeeded.
pub(crate) fn exit_error(report: &CleanReport) -> Option<crate::render::ReportedExit> {
    report
        .exit_error()
        .map(|error| crate::render::ReportedExit {
            error,
            status: report.exit_status(),
        })
}
