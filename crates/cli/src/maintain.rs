//! `brot maintain`: explicit foreground maintenance (reconcile + quarantine purge; Q5.A).
//!
//! Dispatched before the store opens so `--dry-run` opens strictly read-only
//! (`open_read_only`), real runs open unmigrated (`open_unmigrated`, never
//! creating a missing database or auto-migrating a behind database), and zero
//! background workers are spawned.

use std::io::{self, Write};

use bitrot_sanitation_core::BrotError;
use bitrot_sanitation_core::config::{Config, DurationValue};
use bitrot_sanitation_core::context::Caller;
use bitrot_sanitation_core::ports::Ports;
use bitrot_sanitation_core::service::{
    PurgeReport, PurgeRequest, ReconcileReport, ReconcileRequest, Scope, Services,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::commands::MaintainArgs;
use crate::render::{Rendered, ReportedExit, json_line, row};
use crate::{Runtime, UnmigratedStore, db_behind};

/// Combined result of `brot maintain` (reconcile + quarantine purge).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MaintainReport {
    /// Whether `--dry-run` was set.
    pub dry_run: bool,
    /// Reconcile phase report (`None` when `--skip-reconcile` or reconcile failed after purge).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reconcile: Option<ReconcileReport>,
    /// Quarantine purge phase report (`None` when `--skip-purge`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purge: Option<PurgeReport>,
    /// Non-serialized reconcile failure preserved when purge already mutated
    /// state so stdout still reports purged items before exiting non-zero (R6.3).
    #[serde(skip)]
    pub reconcile_error: Option<BrotError>,
}

/// Execute `brot maintain`.
///
/// # Errors
/// Invalid `--older-than`, `BROT501` (exit 5) on behind-schema DB, `BROT205`
/// when purge needs consent, or storage/service failure.
pub(crate) fn run(
    a: &MaintainArgs,
    rt: &Runtime<'_>,
    caller: &Caller,
    config: &Config,
    no_input: bool,
) -> Result<Rendered, BrotError> {
    let older_than = a
        .older_than
        .as_deref()
        .map(|d| DurationValue::from_flag(d).map(|v| v.duration))
        .transpose()?;
    let network_override = if a.local_only {
        Some(false)
    } else if a.network {
        Some(true)
    } else {
        None
    };
    let network_enabled = network_override.unwrap_or(config.reconcile.network);

    let open = if a.dry_run {
        (rt.open_read_only)()?
    } else {
        (rt.open_unmigrated)()?
    };
    let store = match open {
        UnmigratedStore::Current(s) => s,
        UnmigratedStore::Behind(v) => {
            return Err(db_behind(v, (rt.database_facts)().latest));
        }
        UnmigratedStore::Missing => {
            return Ok(Rendered::Maintain(Box::new(MaintainReport {
                dry_run: a.dry_run,
                reconcile: (!a.skip_reconcile)
                    .then(|| crate::reconcile::empty_report(a.dry_run, network_enabled)),
                purge: (!a.skip_purge).then(|| PurgeReport {
                    dry_run: a.dry_run,
                    ..PurgeReport::default()
                }),
                reconcile_error: None,
            })));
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

    // Run `quarantine_purge` BEFORE `reconcile`: its built-in consent gate
    // handles `--no-input` and interactive TTY confirmation atomically against
    // the exact rows it will purge (zero TOCTOU re-selection), and fails
    // closed with `BROT205` before reconcile mutates any object state.
    let purge = if a.skip_purge {
        None
    } else {
        Some(svc.quarantine_purge(
            caller,
            &PurgeRequest {
                older_than,
                dry_run: a.dry_run,
                yes: a.yes,
                no_input,
                stdin_tty: rt.env.stdin_tty,
                ids: &[],
                retention: config.delete.quarantine_retention.duration,
                max_size_bytes: config.delete.quarantine_max_size.bytes,
                confirm: rt.prompt,
            },
            rt.clean,
        )?)
    };

    let (reconcile, reconcile_error) = if a.skip_reconcile {
        (None, None)
    } else {
        match svc.reconcile(
            caller,
            &ReconcileRequest {
                scope: Scope::All,
                dry_run: a.dry_run,
                network_override,
                verify_only: false,
                open_only: false,
                older_than: None,
                past_sla_only: false,
                background: false,
                config: &config.reconcile,
                forge: rt.forge,
                git_run: Some(rt.clean.git),
                locks: rt.clean_error.is_none().then_some(rt.clean.locks),
            },
        ) {
            Ok(report) => (Some(report), None),
            Err(err) => {
                let purge_acted = !a.dry_run
                    && purge.as_ref().is_some_and(|p| {
                        !p.purged.is_empty()
                            || !p.purged_backup_refs.is_empty()
                            || !p.skipped.is_empty()
                    });
                if purge_acted {
                    (None, Some(err))
                } else {
                    return Err(err);
                }
            }
        }
    };

    Ok(Rendered::Maintain(Box::new(MaintainReport {
        dry_run: a.dry_run,
        reconcile,
        purge,
        reconcile_error,
    })))
}

/// Render `MaintainReport` in human-readable `table` format.
pub(crate) fn table(r: &MaintainReport, out: &mut dyn Write) -> io::Result<()> {
    let label = if r.dry_run {
        "maintain (dry-run):"
    } else {
        "maintain:"
    };
    row!(out, "{label}")?;
    if let Some(rec) = &r.reconcile {
        crate::reconcile::table(rec, out)?;
    }
    if let Some(purge) = &r.purge {
        row!(out, "quarantine purge:")?;
        crate::quarantine::purge_table(purge, out)?;
    }
    Ok(())
}

/// JSON envelope (`-o json`).
#[must_use]
pub(crate) fn json_doc(r: &MaintainReport) -> Value {
    json!({ "maintain": r })
}

/// Streaming JSONL records (`-o jsonl`), ending with a `kind: "summary"` record.
pub(crate) fn jsonl(r: &MaintainReport, out: &mut dyn Write) -> io::Result<()> {
    if let Some(rec) = &r.reconcile {
        crate::reconcile::jsonl(rec, out)?;
    }
    if let Some(purge) = &r.purge {
        for item in &purge.purged {
            let mut v = json!(item);
            if let Some(map) = v.as_object_mut() {
                map.insert("kind".to_owned(), json!("purged-item"));
            }
            json_line(out, &v)?;
        }
        for bref in &purge.purged_backup_refs {
            let mut v = json!(bref);
            if let Some(map) = v.as_object_mut() {
                map.insert("kind".to_owned(), json!("purged-backup-ref"));
            }
            json_line(out, &v)?;
        }
    }
    json_line(
        out,
        &json!({
            "kind": "summary",
            "dry_run": r.dry_run,
            "reconciled": r.reconcile.as_ref().map(|x| x.verified_closes.len() + x.reopened_closes.len() + x.reconciled_open.len()),
            "purged_items": r.purge.as_ref().map(|x| x.purged.len()),
            "purged_backup_refs": r.purge.as_ref().map(|x| x.purged_backup_refs.len()),
        }),
    )
}

/// Deduplicated object IDs touched or surfaced (`-o name`).
pub(crate) fn names(r: &MaintainReport) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |id: String| {
        if !out.contains(&id) {
            out.push(id);
        }
    };
    if let Some(rec) = &r.reconcile {
        for id in crate::reconcile::names(rec) {
            push(id);
        }
    }
    if let Some(purge) = &r.purge {
        for i in &purge.purged {
            push(i.object.to_string());
        }
        for b in &purge.purged_backup_refs {
            push(b.object.to_string());
        }
    }
    out
}

/// Propagate R6.3 exit failure if reconcile failed after purge or any purge row was skipped.
pub(crate) fn exit_error(r: &MaintainReport) -> Option<ReportedExit> {
    if let Some(err) = &r.reconcile_error {
        return Some(ReportedExit {
            error: err.clone(),
            status: None,
        });
    }
    r.purge.as_ref().and_then(crate::quarantine::exit_error)
}
