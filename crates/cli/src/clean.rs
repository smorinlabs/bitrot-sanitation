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
        svc.object_clean(caller, &req, rt.clean)?
    };
    Ok((report, store))
}

/// Only inspection and print-only outcomes need the full plan. A live
/// `--expect-plan` can also have a fingerprint and an already-gone outcome.
pub(crate) fn table(r: &CleanReport, dry_run: bool, out: &mut dyn Write) -> io::Result<()> {
    if let Some(order) = &r.reordered {
        let names: Vec<String> = order.iter().map(ToString::to_string).collect();
        row!(
            out,
            "note: batch reordered borrowers-first: {}",
            names.join(", ")
        )?;
    }
    for o in &r.objects {
        if !dry_run
            && matches!(
                o.outcome.as_str(),
                "cleaned" | "quarantined" | "already-gone"
            )
            && let Some(p) = &o.plan
        {
            let mut lines =
                plan_view::receipt(p, o.outcome == "quarantined", o.error.is_some()).into_iter();
            match (&o.code, &o.message) {
                (Some(code), Some(m)) => {
                    row!(out, "{} {} with error {code}: {m}", o.id, o.outcome)?
                }
                _ => row!(
                    out,
                    "{} {}: {}",
                    o.id,
                    o.outcome,
                    lines.next().unwrap_or_default()
                )?,
            }
            for line in lines {
                row!(out, "  {line}")?;
            }
            preservation(o.preservation.as_ref(), out)?;
            continue;
        }
        match (&o.code, &o.message) {
            (Some(code), Some(m)) => row!(out, "{} {} {code}: {m}", o.id, o.outcome)?,
            _ => row!(out, "{} {}", o.id, o.outcome)?,
        }
        preservation(o.preservation.as_ref(), out)?;
        if let Some(p) = &o.plan {
            for line in plan_view::lines(p) {
                row!(out, "{line}")?;
            }
        } else {
            row!(out, "  policy: {}", o.effective_policy)?;
            row!(out, "  risk: {}", o.risk_class)?;
            if let Some(loss) = &o.ignored_loss {
                for path in &loss.stateful_files {
                    row!(out, "  ignored stateful (.env/db/pem): {path}")?;
                }
                for path in &loss.not_allowlisted {
                    row!(out, "  ignored not allowlisted: {path}")?;
                }
                for path in &loss.nested_git_repos {
                    row!(out, "  ignored nested git repo: {path}")?;
                }
                if let Some(reason) = &loss.unknown_reason {
                    row!(out, "  ignored verification unknown: {reason}")?;
                }
            }
        }
        if o.pre_gate_refusals.len() > 1 {
            for r in &o.pre_gate_refusals {
                let key = r.key.map(|k| format!(" ({k})")).unwrap_or_default();
                row!(
                    out,
                    "  pre-gate [{}] {}{key} [{}]: {}",
                    r.stage,
                    r.code,
                    r.risk_class,
                    r.message
                )?;
            }
        }
    }
    if let Some(fp) = &r.plan_fingerprint {
        row!(out, "plan_fingerprint: {fp}")?;
    }
    Ok(())
}

fn preservation(value: Option<&serde_json::Value>, out: &mut dyn Write) -> io::Result<()> {
    if let Some(r) = value {
        row!(
            out,
            "  {}. {} retention. {}",
            r["evidence"]["publication"].as_str().unwrap_or("unknown"),
            r["retention"].as_str().unwrap_or("unknown"),
            r["next"].as_str().unwrap_or("")
        )?;
        if let Some(reason) = r["evidence"]["reason"].as_str() {
            row!(out, "  {reason}")?;
        }
        if let Some(bundle) = r["bundle"].as_str() {
            row!(out, "  local recovery bundle: {bundle}")?;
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
