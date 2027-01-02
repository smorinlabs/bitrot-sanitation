//! `brot quarantine list|purge` and `brot object restore` (design §9.5).
//! Lane B owns this file after the foundation.

use std::io::{self, Write};

use crate::render::row;

use bitrot_sanitation_core::clean::AreaKind;
use bitrot_sanitation_core::model::ObjectId;
use bitrot_sanitation_core::service::{
    PurgeReport, PurgeRequest, QuarantineList, Restored, Services,
};
use bitrot_sanitation_core::{BrotError, ErrorCode};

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
    Ok(Rendered::Restored(svc.object_restore_checked(
        call.caller,
        id,
        call.clean,
        Some(call.recovery_probe()),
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
            Rendered::Purged(Box::new(svc.quarantine_purge_checked(
                call.caller,
                &PurgeRequest {
                    older_than,
                    dry_run,
                    yes,
                    no_input: call.no_input,
                    stdin_tty: call.stdin_tty,
                    ids: &ids,
                    retention: call.config.delete.quarantine_retention.duration,
                    max_size_bytes: call.config.delete.quarantine_max_size.bytes,
                    confirm: call.prompt,
                },
                call.clean,
                Some(call.recovery_probe()),
            )?))
        }
    })
}

/// `object restore`, as a table.
pub(crate) fn restored_table(r: &Restored, out: &mut dyn Write) -> io::Result<()> {
    row!(out, "{} restored to {}", r.id, r.original_path)
}

/// `quarantine list`, as a table.
pub(crate) fn held_table(list: &QuarantineList, out: &mut dyn Write) -> io::Result<()> {
    if list.held.is_empty() && list.backup_refs.is_empty() {
        return row!(out, "nothing is held in quarantine");
    }
    for i in &list.held {
        let area = match i.area {
            AreaKind::Central => "central area",
            AreaKind::BesideItem => "beside-item area",
        };
        let meta = match i.size_bytes.and_then(|v| u64::try_from(v).ok()) {
            Some(bytes) => format!(
                "{area}, {}",
                bitrot_sanitation_core::config::format_bytes(bytes)
            ),
            None => area.to_owned(),
        };
        row!(
            out,
            "{} {} -> {} ({meta})",
            i.object,
            i.original_path,
            i.quarantine_path
        )?;
    }
    if !list.backup_refs.is_empty() {
        row!(out, "backup refs:")?;
        for b in &list.backup_refs {
            if let Some(bundle) = &b.protected_bundle {
                row!(out, "  protected local work. Independent bundle: {bundle}")?;
            }
            row!(
                out,
                "  {}  {}  {} -> {}  (age {}, restore: {})",
                b.object,
                b.repo,
                b.ref_name,
                b.sha,
                b.age,
                b.restore_command
            )?;
        }
    }
    Ok(())
}

/// `quarantine purge`, as a table.
pub(crate) fn purge_table(r: &PurgeReport, out: &mut dyn Write) -> io::Result<()> {
    let verb = if r.dry_run { "would purge" } else { "purged" };
    for i in &r.purged {
        row!(out, "{} {verb} {}", i.object, i.quarantine_path)?;
    }
    for b in &r.purged_backup_refs {
        match &b.note {
            Some(note) => row!(
                out,
                "{} {verb} backup ref {} ({note})",
                b.object,
                b.ref_name
            )?,
            None => row!(
                out,
                "{} {verb} backup ref {} -> {}",
                b.object,
                b.ref_name,
                b.sha
            )?,
        }
    }
    for (id, code, why) in &r.skipped {
        row!(out, "{id} skipped {code}: {why}")?;
    }
    for p in &r.left {
        row!(out, "left for a person: {}", p.display())?;
    }
    if r.purged.is_empty() && r.purged_backup_refs.is_empty() && r.skipped.is_empty() {
        row!(out, "nothing to purge")?;
    }
    Ok(())
}

/// The failure `quarantine purge` exits with after printing its results
/// (R6.3): `None` when no row was skipped. Lane B.
/// One named object exits with its row's own code (`BROT508` for a locked
/// one); otherwise any skip exits 1 (R6.3), carrying the first skipped
/// row's own error.
pub(crate) fn exit_error(report: &PurgeReport) -> Option<crate::render::ReportedExit> {
    let (_, code, why) = report.skipped.first()?;
    let own = ErrorCode::ALL
        .iter()
        .copied()
        .find(|c| c.as_str() == *code)
        .unwrap_or(ErrorCode::Io);
    let alone = report.single && report.skipped.len() == 1;
    Some(crate::render::ReportedExit {
        error: BrotError::new(own, why.clone()),
        status: (!alone).then_some(1),
    })
}
