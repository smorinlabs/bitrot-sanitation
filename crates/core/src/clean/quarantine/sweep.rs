//! "Empty directories" (design §9.5): the sweep of step 10e, of every
//! restore and purge, and of `doctor --fix`. Lane B.
//!
//! Only this registry's `<machine_id>/` is ever looked into. An attempt
//! directory is removed when no `pending` or `held` row of the object
//! names it and it holds nothing but `record.json` and an empty `item/`;
//! an `<obj-id>/` only under the object's lock (the caller's), a
//! `<machine_id>/` only under the exclusive area-marker lock, and a
//! beside-item area when it is empty. `rmdir` never removes a directory
//! that is not empty: whatever else is there is left and reported.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use super::layout::{self, AREA_FILE, ITEM_DIR, RECORD_FILE, io_err};
use super::record;
use crate::clean::Checkpoint;
use crate::error::BrotError;
use crate::model::{ObjectId, QuarantineState};
use crate::ports::{CleanPorts, FsAtPort, LockMode, LockName, OpenDir};
use crate::store::StoreRead;

/// Where a sweep looks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepScope {
    /// The object whose `<obj-id>/` directories may be removed (its lock
    /// is held).
    pub object: Option<ObjectId>,
    /// The areas (`<area>` directories) to look in.
    pub areas: Vec<PathBuf>,
}

/// What a sweep removed and what it left for a person.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SweepReport {
    /// Directories and records removed.
    pub removed: Vec<PathBuf>,
    /// Brot-owned directories that are not empty and that no live row
    /// needs.
    pub left: Vec<PathBuf>,
}

/// Remove the emptied quarantine directories in `scope`.
///
/// # Errors
/// `BROT101` for an I/O error.
pub fn run(
    scope: &SweepScope,
    ports: &CleanPorts<'_>,
    read: &dyn StoreRead,
) -> Result<SweepReport, BrotError> {
    ports.checkpoints.reach(Checkpoint::BeforeSweep);
    // The area-marker lock, exclusive, before the first store read: the
    // check that no live row records an area ID and the removal of its
    // marker then both run under it. Without it no marker is removed.
    let areas_lock = ports
        .locks
        .try_lock(LockName::Areas, LockMode::Exclusive)
        .ok()
        .flatten();
    let machine_id = read.machine_id()?;
    let live = read.quarantine_items(&[QuarantineState::Pending, QuarantineState::Held])?;
    let mut report = SweepReport::default();
    let mut seen = BTreeSet::new();
    for area in &scope.areas {
        if !seen.insert(area.clone()) {
            continue;
        }
        sweep_area(
            area,
            scope.object,
            &machine_id,
            &live,
            areas_lock.is_some(),
            ports,
            &mut report,
        )?;
    }
    Ok(report)
}

fn ignore_missing(r: io::Result<()>, path: &Path) -> Result<bool, BrotError> {
    match r {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(false),
        Err(e) => Err(io_err(path, &e)),
    }
}

fn sweep_area(
    area: &Path,
    object: Option<ObjectId>,
    machine_id: &str,
    live: &[crate::model::QuarantineRow],
    areas_locked: bool,
    ports: &CleanPorts<'_>,
    report: &mut SweepReport,
) -> Result<(), BrotError> {
    let at: &dyn FsAtPort = ports.fs;
    let uid = ports.env.uid;
    let Ok(Some(area_dir)) = layout::open_area(at, area, uid) else {
        return Ok(());
    };
    let machine_path = area.join(machine_id);
    if let Ok(Some(machine)) =
        layout::open_component(&area_dir, OsStr::new(machine_id), &machine_path, uid)
    {
        if let Some(obj) = object {
            sweep_object(&machine, &machine_path, obj, live, ports, report)?;
        }
        drop(machine);
        if areas_locked {
            sweep_machine(&area_dir, &machine_path, machine_id, live, ports, report)?;
        }
    }
    // A beside-item area goes once it is empty; the central one stays.
    if area != ports.env.central_area()
        && area.file_name() == Some(OsStr::new(&ports.env.beside_area_name()))
    {
        let empty = at
            .list(area_dir.id())
            .map_err(|e| io_err(area, &e))?
            .is_empty();
        drop(area_dir);
        // Removing the area itself also runs under the exclusive area lock,
        // so a capture that just created it (and holds the lock shared)
        // never finds it gone.
        if empty
            && areas_locked
            && let Some(parent) = area.parent()
        {
            if let Ok(p) = OpenDir::open(at, parent) {
                let name = area.file_name().unwrap_or_default();
                if ignore_missing(ports.fs.rmdir_at(p.id(), name), area)? {
                    report.removed.push(area.to_path_buf());
                }
            }
        } else if !empty && areas_locked {
            report_left_if_unneeded(area, live, report);
        }
    }
    Ok(())
}

fn report_left_if_unneeded(
    dir: &Path,
    live: &[crate::model::QuarantineRow],
    report: &mut SweepReport,
) {
    if !live
        .iter()
        .any(|r| Path::new(&r.quarantine_path).starts_with(dir))
        && !report.left.iter().any(|l| l.starts_with(dir))
    {
        report.left.push(dir.to_path_buf());
    }
}

fn sweep_object(
    machine: &OpenDir<'_>,
    machine_path: &Path,
    object: ObjectId,
    live: &[crate::model::QuarantineRow],
    ports: &CleanPorts<'_>,
    report: &mut SweepReport,
) -> Result<(), BrotError> {
    let at: &dyn FsAtPort = ports.fs;
    let uid = ports.env.uid;
    let name = object.0.to_string();
    let obj_path = machine_path.join(&name);
    let Ok(Some(obj)) = layout::open_component(machine, OsStr::new(&name), &obj_path, uid) else {
        return Ok(());
    };
    for n in at.list(obj.id()).map_err(|e| io_err(&obj_path, &e))? {
        let attempt_path = obj_path.join(&n);
        let needed = live
            .iter()
            .any(|r| r.object_id == object && OsStr::new(&r.id.0.to_string()) == n.as_os_str());
        if needed {
            continue;
        }
        let Ok(Some(attempt)) = layout::open_component(&obj, &n, &attempt_path, uid) else {
            report.left.push(attempt_path);
            continue;
        };
        if !attempt_is_empty(at, &attempt, &attempt_path)? {
            report.left.push(attempt_path);
            continue;
        }
        if ignore_missing(
            ports.fs.unlink_at(attempt.id(), OsStr::new(RECORD_FILE)),
            &attempt_path,
        )? {
            report.removed.push(attempt_path.join(RECORD_FILE));
        }
        ignore_missing(
            ports.fs.rmdir_at(attempt.id(), OsStr::new(ITEM_DIR)),
            &attempt_path,
        )?;
        drop(attempt);
        if ignore_missing(ports.fs.rmdir_at(obj.id(), &n), &attempt_path)? {
            report.removed.push(attempt_path);
        } else {
            report.left.push(attempt_path);
        }
    }
    let empty = at
        .list(obj.id())
        .map_err(|e| io_err(&obj_path, &e))?
        .is_empty();
    drop(obj);
    if empty
        && ignore_missing(
            ports.fs.rmdir_at(machine.id(), OsStr::new(&name)),
            &obj_path,
        )?
    {
        report.removed.push(obj_path);
    }
    Ok(())
}

/// Nothing but `record.json` and an empty `item/` (either may be absent).
fn attempt_is_empty(
    at: &dyn FsAtPort,
    attempt: &OpenDir<'_>,
    path: &Path,
) -> Result<bool, BrotError> {
    for entry in at.list(attempt.id()).map_err(|e| io_err(path, &e))? {
        if entry == RECORD_FILE {
            continue;
        }
        if entry != ITEM_DIR {
            return Ok(false);
        }
        match attempt.open_at(OsStr::new(ITEM_DIR)) {
            Ok(item) => {
                if !at.list(item.id()).map_err(|e| io_err(path, &e))?.is_empty() {
                    return Ok(false);
                }
            }
            Err(_) => return Ok(false),
        }
    }
    Ok(true)
}

fn sweep_machine(
    area_dir: &OpenDir<'_>,
    machine_path: &Path,
    machine_id: &str,
    live: &[crate::model::QuarantineRow],
    ports: &CleanPorts<'_>,
    report: &mut SweepReport,
) -> Result<(), BrotError> {
    let at: &dyn FsAtPort = ports.fs;
    let uid = ports.env.uid;
    // The caller holds the exclusive area-marker lock.
    let Ok(Some(machine)) =
        layout::open_component(area_dir, OsStr::new(machine_id), machine_path, uid)
    else {
        return Ok(());
    };
    let entries = at
        .list(machine.id())
        .map_err(|e| io_err(machine_path, &e))?;
    if entries.iter().any(|e| e != AREA_FILE) {
        let unneeded = entries.iter().filter(|e| *e != AREA_FILE).all(|e| {
            !live
                .iter()
                .any(|r| Path::new(&r.quarantine_path).starts_with(machine_path.join(e)))
        });
        if unneeded {
            report_left_if_unneeded(machine_path, live, report);
        }
        return Ok(());
    }
    if let Some(id) = record::area_id(at, machine.id()).map_err(|e| io_err(machine_path, &e))?
        && live
            .iter()
            .any(|r| r.area_id.as_deref() == Some(id.as_str()))
    {
        return Ok(());
    }
    if ignore_missing(
        ports.fs.unlink_at(machine.id(), OsStr::new(AREA_FILE)),
        machine_path,
    )? {
        report.removed.push(machine_path.join(AREA_FILE));
    }
    drop(machine);
    if ignore_missing(
        ports.fs.rmdir_at(area_dir.id(), OsStr::new(machine_id)),
        machine_path,
    )? {
        report.removed.push(machine_path.to_path_buf());
    }
    Ok(())
}
