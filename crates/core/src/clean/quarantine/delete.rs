//! Deleting inside an attempt directory (design §9.5): `hard`, purge and
//! the deletions recovery finishes. Lane B.
//!
//! The deletion is recursive from opened directories, never follows a
//! symlink and never crosses a mount (step 6c's test, per entry). It adds
//! owner write and search permission to a directory that lacks them, and
//! clears a user-immutable or user-append-only flag only when every link
//! to the entry is inside the item. Anything else that blocks it is left
//! as it is: the deletion stops there.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use super::identity::{self, Evidence};
use super::layout::{ITEM_DIR, RECORD_FILE, changed, io_err};
use crate::clean::Checkpoint;
use crate::clean::walk::{self, MountTable};
use crate::error::{BrotError, ErrorCode};
use crate::model::QuarantineRow;
use crate::ports::{
    CleanPorts, EntryStat, FileKind, FsAtPort, FsMutPort, OpenDir, UF_APPEND, UF_IMMUTABLE,
};

/// What a deletion left.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeleteReport {
    /// Entries left in place because something blocks their deletion.
    pub left: Vec<PathBuf>,
}

/// The run's callbacks during a deletion.
pub(crate) struct Hooks<'h> {
    /// A test boundary.
    pub checkpoint: &'h dyn Fn(Checkpoint),
    /// A pending signal stops the deletion.
    pub interrupted: &'h dyn Fn() -> Option<ErrorCode>,
}

/// Delete the row's payload, then its record, then the directories.
///
/// # Errors
/// `BROT509` when the evidence is unavailable; `BROT505` at a mount;
/// `BROT101` when an entry cannot be deleted (the deletion stops there and
/// the row stays as it is); `BROT901` to `BROT903` on a signal.
pub fn delete_payload(
    row: &QuarantineRow,
    ports: &CleanPorts<'_>,
) -> Result<DeleteReport, BrotError> {
    let at: &dyn FsAtPort = ports.fs;
    let proved = identity::prove(row, at, ports.env)?;
    if let Evidence::Unavailable(why) = &proved.evidence {
        return Err(changed(format!(
            "the evidence of quarantine row {} is unavailable: {why}",
            row.id
        )));
    }
    let (Some(object), Some(attempt)) = (proved.object, proved.attempt) else {
        return Ok(DeleteReport::default());
    };
    let checkpoint = |c| ports.checkpoints.reach(c);
    let interrupted = || ports.signals.pending();
    delete_attempt(
        ports.fs,
        ports.mounts,
        &object,
        attempt,
        &proved.place.attempt_dir(),
        &proved.place.basename,
        &Hooks {
            checkpoint: &checkpoint,
            interrupted: &interrupted,
        },
    )
}

/// Delete the item in `attempt` (a child of `object`, at `attempt_path`),
/// then the record, `item/` and the attempt directory itself.
pub(crate) fn delete_attempt(
    fs: &dyn FsMutPort,
    mounts: &dyn crate::ports::MountPort,
    object: &OpenDir<'_>,
    attempt: OpenDir<'_>,
    attempt_path: &Path,
    basename: &OsStr,
    hooks: &Hooks<'_>,
) -> Result<DeleteReport, BrotError> {
    let mut report = DeleteReport::default();
    let item_path = attempt_path.join(ITEM_DIR);
    match attempt.open_at(OsStr::new(ITEM_DIR)) {
        Ok(item_dir) => {
            delete_item(fs, mounts, &item_dir, &item_path.join(basename), hooks)?;
            drop(item_dir);
            match fs.rmdir_at(attempt.id(), OsStr::new(ITEM_DIR)) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => report.left.push(item_path.clone()),
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_err(&item_path, &e)),
    }
    match fs.unlink_at(attempt.id(), OsStr::new(RECORD_FILE)) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_err(&attempt_path.join(RECORD_FILE), &e)),
    }
    (hooks.checkpoint)(Checkpoint::AfterPurgeRecordRemoved);
    drop(attempt);
    let name = attempt_path.file_name().unwrap_or_default();
    match fs.rmdir_at(object.id(), name) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => report.left.push(attempt_path.to_path_buf()),
    }
    (hooks.checkpoint)(Checkpoint::AfterDestroy);
    Ok(report)
}

/// Delete `item_dir/<basename>` (the payload at `item_path`) by the rule
/// of design §9.5. A missing item is already deleted.
///
/// # Errors
/// As [`delete_payload`].
pub(crate) fn delete_item(
    fs: &dyn FsMutPort,
    mounts: &dyn crate::ports::MountPort,
    item_dir: &OpenDir<'_>,
    item_path: &Path,
    hooks: &Hooks<'_>,
) -> Result<(), BrotError> {
    let at: &dyn FsAtPort = fs;
    let name = item_path.file_name().unwrap_or_default();
    if at
        .stat_at(item_dir.id(), name)
        .map_err(|e| io_err(item_path, &e))?
        .is_none()
    {
        return Ok(());
    }
    let table = MountTable::read(mounts);
    // Count each entry's names inside the item before anything is
    // deleted: a flag is cleared only when all its links are here.
    let manifest = walk::walk(at, item_dir, item_path, &table)?;
    let mut names: BTreeMap<(u64, u64), u64> = BTreeMap::new();
    for e in &manifest.entries {
        if e.stat.kind != FileKind::Dir {
            *names.entry((e.stat.id.dev, e.stat.id.ino)).or_default() += 1;
        }
    }
    let Some(root) = manifest.root().map(|e| e.stat.clone()) else {
        return Ok(());
    };
    let mut del = Deletion {
        fs,
        table,
        root,
        names,
        hooks,
        started: false,
    };
    del.entry(item_dir, name, item_path)
}

struct Deletion<'d> {
    fs: &'d dyn FsMutPort,
    table: MountTable,
    root: EntryStat,
    names: BTreeMap<(u64, u64), u64>,
    hooks: &'d Hooks<'d>,
    started: bool,
}

fn blocked(path: &Path, e: &io::Error) -> BrotError {
    BrotError::new(
        ErrorCode::Io,
        format!(
            "{}: {e}; the deletion stopped there and what is left stays in quarantine",
            path.display()
        ),
    )
}

impl Deletion<'_> {
    fn mount_check(&self, path: &Path, st: &EntryStat, is_root: bool) -> Result<(), BrotError> {
        let refuse = |why: &str| {
            Err(BrotError::new(
                ErrorCode::DenyList,
                format!(
                    "{}: {why}; brot never deletes across a mount",
                    path.display()
                ),
            ))
        };
        match self.table.is_mount_point(path) {
            Some(true) => return refuse("it is a mount point"),
            None if st.kind == FileKind::Dir || !is_root => {
                return refuse("the mount table cannot be read");
            }
            _ => {}
        }
        if st.id.dev != self.root.id.dev || st.mount_id != self.root.mount_id {
            return refuse("it is on another device or mount");
        }
        Ok(())
    }

    fn deleted_one(&mut self) {
        if !self.started {
            self.started = true;
            (self.hooks.checkpoint)(Checkpoint::MidDestroy);
        }
    }

    fn entry(&mut self, dir: &OpenDir<'_>, name: &OsStr, path: &Path) -> Result<(), BrotError> {
        if let Some(code) = (self.hooks.interrupted)() {
            return Err(BrotError::new(
                code,
                format!(
                    "interrupted while deleting {}; the rest stays in quarantine",
                    path.display()
                ),
            ));
        }
        let at: &dyn FsAtPort = self.fs;
        let Some(st) = at.stat_at(dir.id(), name).map_err(|e| io_err(path, &e))? else {
            return Ok(());
        };
        self.mount_check(path, &st, path_is_root(&st, &self.root))?;
        if st.flags & (UF_IMMUTABLE | UF_APPEND) != 0 {
            let inside = self
                .names
                .get(&(st.id.dev, st.id.ino))
                .copied()
                .unwrap_or(0);
            if st.kind != FileKind::Dir && inside != st.nlink {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    format!(
                        "{}: user-immutable or append-only, with a link outside the item; its flag \
                         is kept and what is left stays in quarantine",
                        path.display()
                    ),
                ));
            }
            self.fs
                .clear_user_flags_at(dir.id(), name)
                .map_err(|e| blocked(path, &e))?;
        }
        if st.kind == FileKind::Dir {
            let sub = dir.open_at(name).map_err(|e| blocked(path, &e))?;
            let now = at.stat_dir(sub.id()).map_err(|e| io_err(path, &e))?;
            if now.id != st.id {
                return Err(changed(format!(
                    "{} was replaced during the deletion",
                    path.display()
                )));
            }
            if now.mode & 0o300 != 0o300 {
                self.fs
                    .add_owner_write_search(sub.id())
                    .map_err(|e| blocked(path, &e))?;
            }
            for child in at.list(sub.id()).map_err(|e| blocked(path, &e))? {
                self.entry(&sub, &child, &path.join(&child))?;
            }
            drop(sub);
            match self.fs.rmdir_at(dir.id(), name) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(blocked(path, &e)),
            }
        } else {
            match self.fs.unlink_at(dir.id(), name) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(blocked(path, &e)),
            }
        }
        self.deleted_one();
        Ok(())
    }
}

fn path_is_root(st: &EntryStat, root: &EntryStat) -> bool {
    st.id == root.id
}
