//! The identity check (design §9.5): a row's quarantine directory proves it
//! is the one the row means. Lane B.

use std::ffi::OsStr;
use std::path::Path;

use super::layout::{self, Place, RECORD_FILE, io_err};
use super::record;
use crate::error::BrotError;
use crate::model::QuarantineRow;
use crate::ports::{CleanPorts, FsAtPort, OpenDir};

/// What the identity check found for one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Evidence {
    /// The area's `area.json` does not hold the row's `area_id`, or the
    /// attempt's `record.json` holds another token: nothing may change.
    Unavailable(String),
    /// The area is the row's, and the attempt directory does not exist or
    /// holds neither an item nor a record.
    Absent,
    /// The attempt directory is the row's and holds its record but no item.
    RecordOnly,
    /// The attempt directory is the row's and its item is in place.
    ItemPresent,
}

/// The row's area, opened and proved, with its place.
pub(crate) struct Proved<'a> {
    pub place: Place,
    pub evidence: Evidence,
    /// `<obj-id>/`, when it exists.
    pub object: Option<OpenDir<'a>>,
    /// The attempt directory, when it exists and is the row's.
    pub attempt: Option<OpenDir<'a>>,
}

/// Check `row` against its area and attempt directory.
///
/// # Errors
/// `BROT101` for an I/O error other than a missing entry.
pub fn check(row: &QuarantineRow, ports: &CleanPorts<'_>) -> Result<Evidence, BrotError> {
    Ok(prove(row, ports.at, ports.env)?.evidence)
}

/// [`check`], keeping the opened attempt directory for the caller.
pub(crate) fn prove<'a>(
    row: &QuarantineRow,
    fs: &'a dyn FsAtPort,
    env: &crate::clean::CleanEnv,
) -> Result<Proved<'a>, BrotError> {
    let unavailable = |place: Place, why: String| {
        Ok(Proved {
            place,
            evidence: Evidence::Unavailable(why),
            object: None,
            attempt: None,
        })
    };
    let place = match Place::parse(Path::new(&row.quarantine_path), row.object_id, row.id, env) {
        Ok(p) => p,
        Err(e) => {
            return Ok(Proved {
                place: Place::new(
                    Path::new("/").into(),
                    crate::clean::AreaKind::Central,
                    "",
                    row.object_id,
                    row.id,
                    OsStr::new(""),
                ),
                evidence: Evidence::Unavailable(e.message),
                object: None,
                attempt: None,
            });
        }
    };
    let Some(want_area) = row.area_id.as_deref() else {
        return unavailable(place, format!("quarantine row {} records no area", row.id));
    };
    let uid = env.uid;
    let soft = |r: Result<Option<OpenDir<'a>>, BrotError>| match r {
        Ok(d) => Ok(Ok(d)),
        Err(e) if e.code == crate::ErrorCode::TargetChanged => Ok(Err(e.message)),
        Err(e) => Err(e),
    };
    let area = match soft(layout::open_area(fs, &place.area, uid))? {
        Ok(Some(d)) => d,
        Ok(None) => {
            return unavailable(
                place.clone(),
                format!("{} is missing", place.area.display()),
            );
        }
        Err(why) => return unavailable(place, why),
    };
    let machine_path = place.machine_dir();
    let machine = match soft(layout::open_component(
        &area,
        &place.machine_id,
        &machine_path,
        uid,
    ))? {
        Ok(Some(d)) => d,
        Ok(None) => return unavailable(place, format!("{} is missing", machine_path.display())),
        Err(why) => return unavailable(place, why),
    };
    let found = record::area_id(fs, machine.id()).map_err(|e| io_err(&machine_path, &e))?;
    if found.as_deref() != Some(want_area) {
        return unavailable(
            place,
            format!(
                "{} does not hold this row's area ID: another volume or disk, or a deleted area",
                machine_path.join(layout::AREA_FILE).display()
            ),
        );
    }
    let object_path = place.object_dir();
    let obj = match soft(layout::open_component(
        &machine,
        OsStr::new(&place.object.0.to_string()),
        &object_path,
        uid,
    ))? {
        Ok(Some(d)) => d,
        Ok(None) => {
            return Ok(Proved {
                place,
                evidence: Evidence::Absent,
                object: None,
                attempt: None,
            });
        }
        Err(why) => return unavailable(place, why),
    };
    let attempt_path = place.attempt_dir();
    let attempt = match soft(layout::open_component(
        &obj,
        OsStr::new(&place.n.0.to_string()),
        &attempt_path,
        uid,
    ))? {
        Ok(Some(d)) => d,
        Ok(None) => {
            return Ok(Proved {
                place,
                evidence: Evidence::Absent,
                object: Some(obj),
                attempt: None,
            });
        }
        Err(why) => return unavailable(place, why),
    };
    let has_record = fs
        .stat_at(attempt.id(), OsStr::new(RECORD_FILE))
        .map_err(|e| io_err(&attempt_path, &e))?
        .is_some();
    let item_dir = soft(layout::open_component(
        &attempt,
        OsStr::new(layout::ITEM_DIR),
        &place.item_dir(),
        uid,
    ));
    let has_item = match item_dir? {
        Ok(Some(d)) => fs
            .stat_at(d.id(), &place.basename)
            .map_err(|e| io_err(&place.item_path(), &e))?
            .is_some(),
        Ok(None) => false,
        Err(why) => return unavailable(place, why),
    };
    if has_record {
        let token =
            record::attempt_token(fs, attempt.id()).map_err(|e| io_err(&attempt_path, &e))?;
        if token.as_deref() != row.attempt_token.as_deref() || token.is_none() {
            return unavailable(
                place,
                format!(
                    "{} holds another attempt token",
                    attempt_path.join(RECORD_FILE).display()
                ),
            );
        }
    }
    let evidence = match (has_record, has_item) {
        (true, true) => Evidence::ItemPresent,
        (true, false) => Evidence::RecordOnly,
        (false, false) => Evidence::Absent,
        // The record is written before the capture rename and removed
        // after the payload: an item without a record is not provably
        // this row's.
        (false, true) => {
            return unavailable(
                place,
                format!("{} holds an item without a record", attempt_path.display()),
            );
        }
    };
    Ok(Proved {
        place,
        evidence,
        object: Some(obj),
        attempt: Some(attempt),
    })
}
