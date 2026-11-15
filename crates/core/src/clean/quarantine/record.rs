//! `record.json` and `area.json` (design §9.5, owner decision D-E). Lane B.
//!
//! The record is for a person; brot reads exactly two things back from
//! these files, for the identity check: `area_id` from `area.json` and
//! `attempt_token` from `record.json`.

use std::ffi::OsStr;
use std::io;
use std::path::Path;

use serde_json::{Value, json};

use super::layout::{AREA_FILE, RECORD_FILE};
use crate::ports::{DirId, FsAtPort};

/// The largest marker or record brot reads back.
const MAX: usize = 64 * 1024;

/// The format version of both files.
pub const FORMAT: u64 = 1;

/// `area.json`: the area marker.
#[must_use]
pub fn area_json(area_id: &str) -> Vec<u8> {
    let mut v = serde_json::to_vec_pretty(&json!({ "format": FORMAT, "area_id": area_id }))
        .unwrap_or_default();
    v.push(b'\n');
    v
}

/// What `record.json` holds (design §9.5 "The record").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record<'a> {
    /// The object.
    pub object_id: crate::model::ObjectId,
    /// Its type key.
    pub object_type: &'a str,
    /// Where the item came from.
    pub original_path: &'a Path,
    /// The capture time.
    pub captured_at: &'a str,
    /// brot's version.
    pub brot_version: &'a str,
    /// The registry's machine ID.
    pub machine_id: &'a str,
    /// The area's ID.
    pub area_id: &'a str,
    /// The row's attempt token.
    pub attempt_token: &'a str,
}

impl Record<'_> {
    /// The file's bytes. A path that is not valid UTF-8 is written lossily
    /// with its exact bytes in `original_path_hex`, which then rules.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let lossy = self.original_path.to_string_lossy();
        let mut v = json!({
            "format": FORMAT,
            "object_id": self.object_id.to_string(),
            "object_type": self.object_type,
            "original_path": lossy,
            "captured_at": self.captured_at,
            "brot_version": self.brot_version,
            "machine_id": self.machine_id,
            "area_id": self.area_id,
            "attempt_token": self.attempt_token,
            "restore_command": format!("brot object restore {}", self.object_id),
        });
        if self.original_path.to_str().is_none() {
            use std::os::unix::ffi::OsStrExt;
            let hex: String = self
                .original_path
                .as_os_str()
                .as_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            v["original_path_hex"] = Value::String(hex);
        }
        let mut out = serde_json::to_vec_pretty(&v).unwrap_or_default();
        out.push(b'\n');
        out
    }
}

/// One string field of a small JSON file in `dir`; `Ok(None)` when the
/// file is absent, unreadable as JSON, or lacks the field.
///
/// # Errors
/// An I/O error other than not-found or bad data.
pub fn read_field(
    fs: &dyn FsAtPort,
    dir: DirId,
    file: &str,
    field: &str,
) -> io::Result<Option<String>> {
    match fs.read_file_at(dir, OsStr::new(file), MAX) {
        Ok(bytes) => Ok(serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| v.get(field).and_then(Value::as_str).map(str::to_owned))),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidData
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// The `area_id` of `<machine_id>/area.json`.
///
/// # Errors
/// As [`read_field`].
pub fn area_id(fs: &dyn FsAtPort, machine_dir: DirId) -> io::Result<Option<String>> {
    read_field(fs, machine_dir, AREA_FILE, "area_id")
}

/// The `attempt_token` of `<n>/record.json`.
///
/// # Errors
/// As [`read_field`].
pub fn attempt_token(fs: &dyn FsAtPort, attempt_dir: DirId) -> io::Result<Option<String>> {
    read_field(fs, attempt_dir, RECORD_FILE, "attempt_token")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ObjectId;

    /// P05-TS05: `record.json` holds the format version, object ID and
    /// type, original path, capture time, brot version, machine ID, area
    /// ID, attempt token and restore command.
    #[test]
    fn ts05_the_record_holds_every_field_of_9_5() {
        let r = Record {
            object_id: ObjectId(9),
            object_type: "directory",
            original_path: Path::new("/Users/s/tmp/job"),
            captured_at: "2026-11-14T09:14:03.120Z",
            brot_version: "0.5.0",
            machine_id: "m1",
            area_id: "a1",
            attempt_token: "t1",
        };
        let v: Value = serde_json::from_slice(&r.to_bytes()).unwrap();
        assert_eq!(
            v,
            json!({
                "format": 1, "object_id": "obj_9", "object_type": "directory",
                "original_path": "/Users/s/tmp/job", "captured_at": "2026-11-14T09:14:03.120Z",
                "brot_version": "0.5.0", "machine_id": "m1", "area_id": "a1",
                "attempt_token": "t1", "restore_command": "brot object restore obj_9"
            })
        );
    }

    #[test]
    fn a_non_utf8_path_keeps_its_exact_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let p = Path::new(OsStr::from_bytes(b"/t/a\xffb"));
        let r = Record {
            object_id: ObjectId(1),
            object_type: "file",
            original_path: p,
            captured_at: "t",
            brot_version: "v",
            machine_id: "m",
            area_id: "a",
            attempt_token: "x",
        };
        let v: Value = serde_json::from_slice(&r.to_bytes()).unwrap();
        assert_eq!(v["original_path_hex"], "2f742f61ff62");
        assert_eq!(v["original_path"], "/t/a\u{fffd}b");
    }
}
