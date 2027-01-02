//! `brot object clean` (design §9): dispatched before the store opens,
//! because `--dry-run` may not create or migrate anything (§9.3). Lane D
//! owns this file after the foundation.

use std::io::{self, Write};
use std::sync::Arc;

use crate::render::row;

use bitrot_sanitation_core::clean::plan_view;

use bitrot_sanitation_core::BrotError;
use bitrot_sanitation_core::config::Config;
use bitrot_sanitation_core::context::Caller;
use bitrot_sanitation_core::ports::Ports;
use bitrot_sanitation_core::service::{CleanReport, CleanRequest, Services};
use bitrot_sanitation_core::store::Store;

use crate::commands::CleanArgs;
use crate::{Runtime, UnmigratedStore};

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
        svc.object_clean_with_details(caller, &req, rt.clean, a.details)?
    };
    Ok((report, store))
}

/// Only executed objects have a receipt, even with `--expect-plan`.
pub(crate) fn table(r: &CleanReport, out: &mut dyn Write) -> io::Result<()> {
    table_with_options(r, out, false, false)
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
) -> io::Result<()> {
    if let Some(order) = &r.reordered {
        let names: Vec<String> = order.iter().map(ToString::to_string).collect();
        row!(
            out,
            "note: batch reordered borrowers-first: {}",
            names.join(", ")
        )?;
    }
    for o in &r.objects {
        let tone = if o.code.is_some() {
            "31"
        } else if o.receipt.is_some() {
            "32"
        } else {
            "36"
        };
        let mut receipt = o.receipt.iter().flatten();
        let header = match (o.code, &o.receipt) {
            (Some(code), Some(_)) => format!("{} {} with error {code}", o.id, o.outcome),
            (Some(code), None) if o.outcome == "planned" => format!("{} blocked {code}", o.id),
            (Some(code), None) => format!("{} {} {code}", o.id, o.outcome),
            (None, Some(_)) => format!(
                "{} {}: {}",
                o.id,
                o.outcome,
                receipt.next().map_or("", String::as_str)
            ),
            (None, None) => format!("{} {}", o.id, o.outcome),
        };
        heading(out, &header, color, tone)?;
        // A dry run already has individual reasons and evidence. Avoid
        // repeating the same checks in a joined error and in the plan.
        let has_checks = !o.pre_gate_refusals.is_empty()
            || o.plan
                .as_ref()
                .is_some_and(|p| p.refusals.iter().any(|r| !r.cleared));
        if (o.receipt.is_some() || !has_checks)
            && let Some(m) = &o.message
        {
            row!(out, "  {m}")?;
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
            row!(out, "  {line}")?;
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
                row!(out, "{line}")?;
            }
        } else {
            row!(out, "  policy: {}", o.effective_policy)?;
            row!(out, "  risk: {}", o.risk_class)?;
            if let Some(loss) = &o.ignored_loss {
                for line in plan_view::ignored_lines(loss) {
                    row!(out, "{line}")?;
                }
            }
        }
    }
    if let Some(fp) = &r.plan_fingerprint {
        row!(out, "plan_fingerprint:")?;
        row!(out, "  {fp}")?;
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
