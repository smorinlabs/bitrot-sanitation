//! `brot quarantine list|purge` and `brot object restore` (design §9.5).
//! Lane B owns this file after the foundation.

use std::io::{self, Write};

use crate::render::row;

use bitrot_sanitation_core::BrotError;
use bitrot_sanitation_core::model::ObjectId;
use bitrot_sanitation_core::service::{HeldItem, PurgeReport, PurgeRequest, Restored, Services};

use crate::commands::{Call, QuarantineCmd};
use crate::render::Rendered;

/// `brot object restore <id>`.
///
/// # Errors
/// The service's refusal.
pub(crate) fn restore(
    id: ObjectId,
    svc: &Services<'_>,
    call: &Call<'_>,
) -> Result<Rendered, BrotError> {
    Ok(Rendered::Restored(svc.object_restore(
        call.caller,
        id,
        call.clean,
    )?))
}

/// `brot quarantine …`.
///
/// # Errors
/// The service's refusal, or a malformed `--older-than`.
pub(crate) fn execute(
    cmd: QuarantineCmd,
    svc: &Services<'_>,
    call: &Call<'_>,
) -> Result<Rendered, BrotError> {
    Ok(match cmd {
        QuarantineCmd::List => Rendered::Held(svc.quarantine_list(call.clean)?),
        QuarantineCmd::Purge {
            older_than,
            dry_run,
            yes,
            ids,
        } => {
            let older_than = older_than
                .map(|d| {
                    bitrot_sanitation_core::config::DurationValue::from_flag(&d).map(|v| v.duration)
                })
                .transpose()?;
            Rendered::Purged(Box::new(svc.quarantine_purge(
                call.caller,
                &PurgeRequest {
                    older_than,
                    dry_run,
                    yes,
                    no_input: call.no_input,
                    stdin_tty: call.stdin_tty,
                    ids: &ids,
                    retention: call.config.delete.quarantine_retention.duration,
                    confirm: call.prompt,
                },
                call.clean,
            )?))
        }
    })
}

/// `object restore`, as a table.
pub(crate) fn restored_table(r: &Restored, out: &mut dyn Write) -> io::Result<()> {
    row!(out, "{} restored to {}", r.id, r.original_path)
}

/// `quarantine list`, as a table.
pub(crate) fn held_table(items: &[HeldItem], out: &mut dyn Write) -> io::Result<()> {
    if items.is_empty() {
        return row!(out, "nothing is held in quarantine");
    }
    items.iter().try_for_each(|i| {
        row!(
            out,
            "{} {} -> {}",
            i.object,
            i.original_path,
            i.quarantine_path
        )
    })
}

/// `quarantine purge`, as a table.
pub(crate) fn purge_table(r: &PurgeReport, out: &mut dyn Write) -> io::Result<()> {
    for i in &r.purged {
        row!(out, "{} purged {}", i.object, i.quarantine_path)?;
    }
    for (id, code, why) in &r.skipped {
        row!(out, "{id} skipped {code}: {why}")?;
    }
    Ok(())
}

/// The failure `quarantine purge` exits with after printing its results
/// (R6.3): `None` when no row was skipped. Lane B.
pub(crate) fn exit_error(_report: &PurgeReport) -> Option<BrotError> {
    None
}
