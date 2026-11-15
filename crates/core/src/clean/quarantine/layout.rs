//! `<area>/<machine_id>/<obj-id>/<n>/item/<basename>` (design §9.5). Lane B.
//!
//! Every component is opened relative to its open parent without following
//! a symlink, and must be a real directory owned by the current user.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

use crate::clean::{AreaKind, CleanEnv};
use crate::error::{BrotError, ErrorCode};
use crate::model::{ObjectId, QuarantineItemId};
use crate::ports::{FileKind, FsAtPort, OpenDir};

/// The directory of an attempt that holds the item.
pub const ITEM_DIR: &str = "item";
/// The area marker inside `<machine_id>/`.
pub const AREA_FILE: &str = "area.json";
/// The record inside an attempt directory.
pub const RECORD_FILE: &str = "record.json";

/// `BROT509` with a message.
pub(crate) fn changed(message: impl Into<String>) -> BrotError {
    BrotError::new(ErrorCode::TargetChanged, message)
}

/// `BROT101` for an I/O error at `path`.
pub(crate) fn io_err(path: &Path, e: &io::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("{}: {e}", path.display()))
}

/// Where one quarantine row's item lives, parsed back from its item path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// `<area>`.
    pub area: PathBuf,
    /// Which kind of area.
    pub kind: AreaKind,
    /// `<machine_id>`.
    pub machine_id: OsString,
    /// `<obj-id>`.
    pub object: ObjectId,
    /// `<n>`.
    pub n: QuarantineItemId,
    /// The item's own name.
    pub basename: OsString,
}

impl Place {
    /// A place for a new capture.
    #[must_use]
    pub fn new(
        area: PathBuf,
        kind: AreaKind,
        machine_id: &str,
        object: ObjectId,
        n: QuarantineItemId,
        basename: &OsStr,
    ) -> Self {
        Self {
            area,
            kind,
            machine_id: machine_id.into(),
            object,
            n,
            basename: basename.to_os_string(),
        }
    }

    /// Parse `item_path` and check that it is the item path of row `n` of
    /// object `object` in an area of this registry's environment: the
    /// central area, or a beside-item area of the current user.
    ///
    /// # Errors
    /// `BROT509` when the path does not have that shape.
    pub fn parse(
        item_path: &Path,
        object: ObjectId,
        n: QuarantineItemId,
        env: &CleanEnv,
    ) -> Result<Self, BrotError> {
        let bad = |why: &str| {
            changed(format!(
                "{} is not the item path of quarantine row {n} of {object}: {why}",
                item_path.display()
            ))
        };
        let parts: Vec<&OsStr> = item_path.iter().collect();
        if !item_path.is_absolute() || parts.len() < 7 {
            return Err(bad("too short"));
        }
        let k = parts.len();
        let (machine, obj, num, item, base) = (
            parts[k - 5],
            parts[k - 4],
            parts[k - 3],
            parts[k - 2],
            parts[k - 1],
        );
        if item != ITEM_DIR {
            return Err(bad("no item/ directory"));
        }
        if obj != OsStr::new(&object.0.to_string()) || num != OsStr::new(&n.0.to_string()) {
            return Err(bad("another object or row"));
        }
        if machine.is_empty()
            || base.is_empty()
            || [machine, base].iter().any(|c| *c == ".." || *c == ".")
        {
            return Err(bad("an empty or relative component"));
        }
        let area: PathBuf = parts[..k - 5].iter().collect();
        let kind = if area == env.central_area() {
            AreaKind::Central
        } else if area.file_name() == Some(OsStr::new(&env.beside_area_name())) {
            AreaKind::BesideItem
        } else {
            return Err(bad("not in a quarantine area of this user"));
        };
        Ok(Self {
            area,
            kind,
            machine_id: machine.to_os_string(),
            object,
            n,
            basename: base.to_os_string(),
        })
    }

    /// `<area>/<machine_id>/`.
    #[must_use]
    pub fn machine_dir(&self) -> PathBuf {
        self.area.join(&self.machine_id)
    }

    /// `<area>/<machine_id>/<obj-id>/`.
    #[must_use]
    pub fn object_dir(&self) -> PathBuf {
        self.machine_dir().join(self.object.0.to_string())
    }

    /// The attempt directory `<area>/<machine_id>/<obj-id>/<n>/`.
    #[must_use]
    pub fn attempt_dir(&self) -> PathBuf {
        self.object_dir().join(self.n.0.to_string())
    }

    /// `<attempt>/item/`.
    #[must_use]
    pub fn item_dir(&self) -> PathBuf {
        self.attempt_dir().join(ITEM_DIR)
    }

    /// `<attempt>/item/<basename>`, the item path.
    #[must_use]
    pub fn item_path(&self) -> PathBuf {
        self.item_dir().join(&self.basename)
    }
}

/// Check that an opened directory is a real directory owned by `uid`.
///
/// # Errors
/// `BROT509` when it is not; `BROT101` when it cannot be read.
pub fn require_owned(dir: &OpenDir<'_>, path: &Path, uid: u32) -> Result<(), BrotError> {
    let st = dir.fs().stat_dir(dir.id()).map_err(|e| io_err(path, &e))?;
    if st.kind != FileKind::Dir || st.uid != uid {
        return Err(changed(format!(
            "{}: a quarantine directory must be a directory owned by user {uid}",
            path.display()
        )));
    }
    Ok(())
}

/// Open the absolute directory `path` (an area) without following a final
/// symlink; `Ok(None)` when absent.
///
/// # Errors
/// `BROT509` for a symlink, a non-directory or another owner; `BROT101`
/// for an I/O error.
pub fn open_area<'a>(
    fs: &'a dyn FsAtPort,
    path: &Path,
    uid: u32,
) -> Result<Option<OpenDir<'a>>, BrotError> {
    match OpenDir::open(fs, path) {
        Ok(d) => {
            require_owned(&d, path, uid)?;
            Ok(Some(d))
        }
        Err(e) => absent_or(path, &e),
    }
}

/// Open the component `name` of `dir` (at `path`) without following a
/// symlink; `Ok(None)` when absent.
///
/// # Errors
/// As [`open_area`].
pub fn open_component<'a>(
    dir: &OpenDir<'a>,
    name: &OsStr,
    path: &Path,
    uid: u32,
) -> Result<Option<OpenDir<'a>>, BrotError> {
    match dir.open_at(name) {
        Ok(d) => {
            require_owned(&d, path, uid)?;
            Ok(Some(d))
        }
        Err(e) => absent_or(path, &e),
    }
}

fn absent_or<T>(path: &Path, e: &io::Error) -> Result<Option<T>, BrotError> {
    match e.kind() {
        io::ErrorKind::NotFound => Ok(None),
        io::ErrorKind::NotADirectory => Err(changed(format!(
            "{}: a quarantine-path component is a symlink or not a directory",
            path.display()
        ))),
        _ => Err(io_err(path, e)),
    }
}

/// The area a capture of `root` uses: the central area when `root`'s
/// parent has the `st_dev` of `<db-dir>`, the beside-item area otherwise.
///
/// # Errors
/// `BROT101` when the parent cannot be read.
pub fn area_for(
    fs: &dyn FsAtPort,
    env: &CleanEnv,
    root: &Path,
) -> Result<(AreaKind, PathBuf), BrotError> {
    let parent = root.parent().unwrap_or(root);
    let dev = |p: &Path| -> io::Result<u64> {
        let d = OpenDir::open(fs, p)?;
        Ok(fs.stat_dir(d.id())?.id.dev)
    };
    let pdev = dev(parent).map_err(|e| io_err(parent, &e))?;
    if dev(&env.db_dir).ok() == Some(pdev) {
        Ok((AreaKind::Central, env.central_area()))
    } else {
        Ok((AreaKind::BesideItem, parent.join(env.beside_area_name())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> CleanEnv {
        CleanEnv {
            db_dir: PathBuf::from("/db"),
            uid: 501,
            ..CleanEnv::default()
        }
    }

    #[test]
    fn item_paths_parse_back_only_for_their_row() {
        let p = Path::new("/db/quarantine/m1/9/4/item/job");
        let place = Place::parse(p, ObjectId(9), QuarantineItemId(4), &env()).unwrap();
        assert_eq!(place.kind, AreaKind::Central);
        assert_eq!(place.item_path(), p);
        let b = Path::new("/w/.brot-quarantine-501/m1/9/4/item/job");
        let place = Place::parse(b, ObjectId(9), QuarantineItemId(4), &env()).unwrap();
        assert_eq!(place.kind, AreaKind::BesideItem);
        assert_eq!(place.area, Path::new("/w/.brot-quarantine-501"));
        for bad in [
            "/db/quarantine/m1/9/5/item/job",
            "/db/quarantine/m1/8/4/item/job",
            "/db/quarantine/m1/9/4/stuff/job",
            "/w/.brot-quarantine-502/m1/9/4/item/job",
            "/tmp/q/m1/9/4/item/job",
            "/db/quarantine/../9/4/item/job",
            "9/4/item/job",
        ] {
            let e =
                Place::parse(Path::new(bad), ObjectId(9), QuarantineItemId(4), &env()).unwrap_err();
            assert_eq!(e.code, ErrorCode::TargetChanged, "{bad}");
        }
    }
}
