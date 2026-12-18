//! Capture, then verify, and the move back (design §9.5, §9.1 step 10c).
//! Lane B.

use std::ffi::OsStr;
use std::io;
use std::path::Path;

use super::identity::{self, Evidence};
use super::layout::{self, ITEM_DIR, Place, RECORD_FILE, changed, io_err};
use super::record::{self, Record};
use crate::clean::model::{ExecFailure, PhaseMarker, WalkDiff, WalkManifest};
use crate::clean::walk::{self, MountTable};
use crate::clean::{AreaKind, Checkpoint};
use crate::error::{BrotError, ErrorCode};
use crate::model::{QuarantineRow, format_ts};
use crate::ports::{CleanPorts, FsAtPort, FsMutPort, LockMode, LockName, OpenDir};
use crate::types::ExecCx;

/// Move the row's item back to its original path with the exclusive
/// rename (step 10c "Move back"; recovery; `object restore` of a crashed
/// clean).
///
/// # Errors
/// `BROT509` when the original path is occupied or its parent is gone, or
/// the evidence is unavailable; `BROT101` for an I/O error.
pub fn move_back(row: &QuarantineRow, ports: &CleanPorts<'_>) -> Result<(), BrotError> {
    let at: &dyn FsAtPort = ports.fs;
    let proved = identity::prove(row, at, ports.env)?;
    let attempt = match (&proved.evidence, proved.attempt) {
        (Evidence::ItemPresent, Some(a)) => a,
        (Evidence::Unavailable(why), _) => {
            return Err(changed(format!(
                "the evidence of quarantine row {} is unavailable: {why}",
                row.id
            )));
        }
        _ => {
            return Err(changed(format!(
                "the item of quarantine row {} is not in its attempt directory {}",
                row.id,
                proved.place.attempt_dir().display()
            )));
        }
    };
    let original = Path::new(&row.original_path);
    let item = proved.place.item_path();
    let both = || format!("{} back to {}", item.display(), original.display());
    let (Some(parent_path), Some(name)) = (original.parent(), original.file_name()) else {
        return Err(changed(format!("{} has no parent", original.display())));
    };
    let parent = match OpenDir::open(at, parent_path) {
        Ok(p) => p,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Err(changed(format!(
                "cannot move {}: the parent directory is gone",
                both()
            )));
        }
        Err(e) => return Err(io_err(parent_path, &e)),
    };
    let item_dir = attempt
        .open_at(OsStr::new(ITEM_DIR))
        .map_err(|e| io_err(&proved.place.item_dir(), &e))?;
    rename_back(ports.fs, &item_dir, &proved.place.basename, &parent, name)
        .map_err(|e| move_back_error(&e, &both()))?;
    let _ = ports.fs.sync_dir(parent.id());
    let _ = ports.fs.sync_dir(item_dir.id());
    Ok(())
}

/// The exclusive rename from `item_dir/<basename>` to `parent/<name>`.
pub(crate) fn rename_back(
    fs: &dyn FsMutPort,
    item_dir: &OpenDir<'_>,
    basename: &OsStr,
    parent: &OpenDir<'_>,
    name: &OsStr,
) -> io::Result<()> {
    fs.rename_excl(item_dir.id(), basename, parent.id(), name)
}

fn move_back_error(e: &io::Error, both: &str) -> BrotError {
    match e.kind() {
        io::ErrorKind::AlreadyExists => {
            changed(format!("cannot move {both}: the original path is occupied"))
        }
        io::ErrorKind::NotFound => changed(format!(
            "cannot move {both}: the item or the parent is gone"
        )),
        io::ErrorKind::CrossesDevices | io::ErrorKind::Unsupported => {
            changed(format!("cannot move {both}: {e}"))
        }
        _ => BrotError::new(ErrorCode::Io, format!("cannot move {both}: {e}")),
    }
}

/// A verified capture: the item sits at its item path and `verified_at`
/// is committed.
pub(crate) struct Captured<'a> {
    pub place: Place,
    pub area_id: String,
    pub object_dir: OpenDir<'a>,
    pub attempt: OpenDir<'a>,
    pub item_dir: OpenDir<'a>,
}

/// The open directories of an attempt made in capture step 2.
pub(crate) struct Attempt<'a> {
    pub(crate) place: Place,
    pub(crate) area_id: String,
    pub(crate) object_dir: OpenDir<'a>,
    pub(crate) attempt: OpenDir<'a>,
    pub(crate) item_dir: OpenDir<'a>,
}

impl Attempt<'_> {
    /// Remove what step 2 created in the attempt: nothing was moved there.
    pub(crate) fn discard(self, fs: &dyn FsMutPort) {
        let Attempt {
            place,
            object_dir,
            attempt,
            item_dir,
            ..
        } = self;
        drop(item_dir);
        let _ = fs.rmdir_at(attempt.id(), OsStr::new(ITEM_DIR));
        let _ = fs.unlink_at(attempt.id(), OsStr::new(RECORD_FILE));
        drop(attempt);
        let _ = fs.rmdir_at(object_dir.id(), OsStr::new(&place.n.0.to_string()));
    }
}

/// Initialize an attempt directory in the central quarantine area and commit
/// `capture_started_at` (used by worktree `archive` mode, P23).
///
/// # Errors
/// `BROT509`, `BROT508`, `BROT101`, or `BROT000` if no pending row exists.
pub(crate) fn begin_central_attempt<'a>(
    root: &Path,
    machine_id: &str,
    cx: &ExecCx<'a>,
) -> Result<Attempt<'a>, BrotError> {
    let ports = cx.ports;
    let fs = ports.fs;
    let item = cx.item.ok_or_else(|| {
        BrotError::new(
            ErrorCode::Unexpected,
            "an archive capture without its pending quarantine row",
        )
    })?;
    let central = ports.env.central_area();
    let db = open_db(cx)?;
    let mut hold = AreaHold::take_shared(ports.locks, &ports.env.locks_dir())?;
    let a = make_attempt(
        cx,
        (&central, AreaKind::Central),
        &db,
        root,
        machine_id,
        item,
        &mut hold,
    )?;
    let item_path = a.place.item_path();
    if let Err(e) = cx.host.capture_started(&a.area_id, &item_path) {
        a.discard(fs);
        return Err(e);
    }
    drop(hold);
    cx.host.checkpoint(Checkpoint::AfterCaptureStarted);
    Ok(a)
}

fn release(e: BrotError) -> ExecFailure {
    ExecFailure::release(e)
}

/// Capture steps 1 to 6 for `root` (design §9.5).
///
/// # Errors
/// Before the rename, or after a successful move back: a failure that
/// releases. A failed move back: `keep_claim`.
pub(crate) fn capture<'a>(
    root: &Path,
    machine_id: &str,
    cx: &ExecCx<'a>,
) -> Result<Captured<'a>, ExecFailure> {
    let ports = cx.ports;
    let fs = ports.fs;
    let at: &'a dyn FsAtPort = ports.fs;
    let item = cx.item.ok_or_else(|| {
        release(BrotError::new(
            ErrorCode::Unexpected,
            "a capture without its pending quarantine row",
        ))
    })?;
    let manifest = baseline(root, cx).map_err(release)?;
    let (Some(parent_path), Some(name)) = (root.parent(), root.file_name()) else {
        return Err(release(changed(format!(
            "{} has no parent",
            root.display()
        ))));
    };
    // Step 1: the parent still has its step-6a identity.
    let parent = OpenDir::open(at, parent_path).map_err(|e| {
        release(changed(format!(
            "{}: the parent directory cannot be opened: {e}",
            root.display()
        )))
    })?;
    let pst = at
        .stat_dir(parent.id())
        .map_err(|e| release(io_err(parent_path, &e)))?;
    if pst.id != manifest.parent.id || pst.kind != manifest.parent.kind {
        return Err(release(changed(format!(
            "{} was replaced since it was checked; nothing was moved",
            parent_path.display()
        ))));
    }
    let central = ports.env.central_area();
    let central_dev = at
        .open_dir(&ports.env.db_dir)
        .ok()
        .map(|d| {
            let st = at.stat_dir(d);
            at.close(d);
            st
        })
        .and_then(Result::ok)
        .map(|s| s.id.dev);
    let mut kind = if central_dev == Some(pst.id.dev) {
        AreaKind::Central
    } else {
        AreaKind::BesideItem
    };
    loop {
        let area = match kind {
            AreaKind::Central => central.clone(),
            AreaKind::BesideItem => parent_path.join(ports.env.beside_area_name()),
        };
        let attempt = {
            // Capture steps 2 and 3 under the shared area-marker lock.
            let mut hold =
                AreaHold::take_shared(ports.locks, &ports.env.locks_dir()).map_err(release)?;
            let a = make_attempt(
                cx,
                (&area, kind),
                &parent,
                root,
                machine_id,
                item,
                &mut hold,
            )
            .map_err(release)?;
            let item_path = a.place.item_path();
            if let Err(e) = cx.host.capture_started(&a.area_id, &item_path) {
                a.discard(fs);
                return Err(release(e));
            }
            drop(hold);
            a
        };
        cx.host.checkpoint(Checkpoint::AfterCaptureStarted);
        if let Some(code) = cx.host.interrupted() {
            attempt.discard(fs);
            return Err(release(BrotError::new(
                code,
                "interrupted before the capture; nothing was moved",
            )));
        }
        // Step 4.
        match fs.rename_excl(parent.id(), name, attempt.item_dir.id(), name) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices && kind == AreaKind::Central => {
                attempt.discard(fs);
                kind = AreaKind::BesideItem;
                continue;
            }
            Err(e) => {
                let item_path = attempt.place.item_path();
                attempt.discard(fs);
                let msg = format!(
                    "{} could not be captured into {}: {e}",
                    root.display(),
                    item_path.display()
                );
                return Err(release(match e.kind() {
                    io::ErrorKind::Unsupported => changed(format!(
                        "{msg}; this filesystem has no exclusive rename, so quarantine and hard cannot be used"
                    )),
                    io::ErrorKind::AlreadyExists
                    | io::ErrorKind::NotFound
                    | io::ErrorKind::CrossesDevices => changed(msg),
                    _ => BrotError::new(ErrorCode::Io, msg),
                }));
            }
        }
        cx.host.checkpoint(Checkpoint::AfterCaptureRename);
        return verify(root, cx, &manifest, &parent, attempt);
    }
}

/// The step-6a manifest of `root`.
fn baseline(root: &Path, cx: &ExecCx<'_>) -> Result<WalkManifest, BrotError> {
    match cx.manifests.iter().find(|(p, _)| p == root) {
        Some((_, Some(m))) => Ok(m.clone()),
        _ => Err(changed(format!(
            "{}: no walk manifest from step 6a; nothing was moved",
            root.display()
        ))),
    }
}

/// Capture step 2: the area, `<machine_id>/` with its marker, `<obj-id>/`,
/// the attempt directory (exclusively) with an empty `item/`, and
/// `record.json`, flushed with its directory.
fn make_attempt<'a>(
    cx: &ExecCx<'a>,
    (area, kind): (&Path, AreaKind),
    parent: &OpenDir<'a>,
    root: &Path,
    machine_id: &str,
    item: crate::types::ClaimedItem<'_>,
    hold: &mut AreaHold<'_>,
) -> Result<Attempt<'a>, BrotError> {
    let (n, token) = (item.id, item.attempt_token);
    let ports = cx.ports;
    let fs = ports.fs;
    let uid = ports.env.uid;
    if machine_id.is_empty() {
        return Err(changed("the plan names no machine_id; nothing was moved"));
    }
    let machine_path = area.join(machine_id);
    let marked = || -> Result<Option<(OpenDir<'a>, String)>, BrotError> {
        open_marked(cx, area, kind, parent, &machine_path)
    };
    // Opening an initialized area needs only the shared hold. A missing
    // area, `<machine_id>/` or marker is initialized as one serialized
    // step under the exclusive hold, so nobody reads a marker while it is
    // written and no two captures initialize one area at once.
    let mut found = marked()?;
    for _ in 0..3 {
        if found.is_some() {
            break;
        }
        hold.exclusive()?;
        let made = init_area(cx, area, kind, parent, &machine_path);
        hold.shared()?;
        made?;
        found = marked()?;
    }
    let (machine, area_id) = found.ok_or_else(|| {
        BrotError::new(
            ErrorCode::CleanClaimRefused,
            format!(
                "{} keeps changing under a sweep; try again",
                machine_path.display()
            ),
        )
    })?;
    // The window the shared area lock exists for: `<machine_id>/` and its
    // marker exist, and no row records the area ID yet.
    cx.host.checkpoint(Checkpoint::AreaOpened);
    let object = cx.object.0.to_string();
    let object_path = machine_path.join(&object);
    let object_dir = ensure_dir(fs, &machine, &object_path, uid)?;
    let place = Place::new(
        area.to_path_buf(),
        kind,
        machine_id,
        cx.object,
        n,
        root.file_name().unwrap_or_default(),
    );
    let attempt_path = place.attempt_dir();
    let n_name = n.0.to_string();
    fs.mkdir_at(object_dir.id(), OsStr::new(&n_name), 0o700)
        .map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                changed(format!(
                    "{} already exists; nothing was moved",
                    attempt_path.display()
                ))
            } else {
                io_err(&attempt_path, &e)
            }
        })?;
    fs.sync_dir(object_dir.id())
        .map_err(|e| io_err(&object_path, &e))?;
    let attempt = layout::open_component(&object_dir, OsStr::new(&n_name), &attempt_path, uid)?
        .ok_or_else(|| changed(format!("{} vanished", attempt_path.display())))?;
    let made = (|| {
        fs.mkdir_at(attempt.id(), OsStr::new(ITEM_DIR), 0o700)
            .map_err(|e| io_err(&place.item_dir(), &e))?;
        let item_dir =
            layout::open_component(&attempt, OsStr::new(ITEM_DIR), &place.item_dir(), uid)?
                .ok_or_else(|| changed(format!("{} vanished", place.item_dir().display())))?;
        let captured_at = format_ts(cx.clock.now());
        let bytes = Record {
            object_id: cx.object,
            object_type: cx.type_key,
            original_path: root,
            captured_at: &captured_at,
            brot_version: cx.brot_version,
            machine_id,
            area_id: &area_id,
            attempt_token: token,
        }
        .to_bytes();
        fs.create_file_at(attempt.id(), OsStr::new(RECORD_FILE), &bytes)
            .map_err(|e| io_err(&attempt_path.join(RECORD_FILE), &e))?;
        fs.sync_dir(attempt.id())
            .map_err(|e| io_err(&attempt_path, &e))?;
        Ok::<_, BrotError>(item_dir)
    })();
    match made {
        Ok(item_dir) => {
            cx.host.checkpoint(Checkpoint::AfterAttemptDir);
            Ok(Attempt {
                place,
                area_id,
                object_dir,
                attempt,
                item_dir,
            })
        }
        Err(e) => {
            let _ = fs.rmdir_at(attempt.id(), OsStr::new(ITEM_DIR));
            let _ = fs.unlink_at(attempt.id(), OsStr::new(RECORD_FILE));
            drop(attempt);
            let _ = fs.rmdir_at(object_dir.id(), OsStr::new(&n_name));
            Err(e)
        }
    }
}

/// `mkdirat` when absent, then open without following a symlink and check
/// the owner.
fn ensure_dir<'a>(
    fs: &dyn FsMutPort,
    dir: &OpenDir<'a>,
    path: &Path,
    uid: u32,
) -> Result<OpenDir<'a>, BrotError> {
    let name = path.file_name().unwrap_or_default();
    match fs.mkdir_at(dir.id(), name, 0o700) {
        // A new directory is flushed into its parent before the capture
        // rename can put an item below it.
        Ok(()) => fs
            .sync_dir(dir.id())
            .map_err(|e| io_err(path.parent().unwrap_or(path), &e))?,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(io_err(path, &e)),
    }
    layout::open_component(dir, name, path, uid)?
        .ok_or_else(|| changed(format!("{} vanished", path.display())))
}

/// `<db-dir>`, opened, for the central area.
fn open_db<'a>(cx: &ExecCx<'a>) -> Result<OpenDir<'a>, BrotError> {
    let at: &'a dyn FsAtPort = cx.ports.fs;
    OpenDir::open(at, &cx.ports.env.db_dir).map_err(|e| io_err(&cx.ports.env.db_dir, &e))
}

/// An initialized area, opened without creating anything: `<machine_id>/`
/// and its area ID. `None` when the area, `<machine_id>/` or the marker
/// is missing. A marker that is there and cannot be read, and a
/// `<machine_id>/` with entries and no marker, are not brot's (`BROT509`):
/// a marker is written only under the exclusive hold, so it is never seen
/// half-written.
fn open_marked<'a>(
    cx: &ExecCx<'a>,
    area: &Path,
    kind: AreaKind,
    parent: &OpenDir<'a>,
    machine_path: &Path,
) -> Result<Option<(OpenDir<'a>, String)>, BrotError> {
    let at: &'a dyn FsAtPort = cx.ports.fs;
    let uid = cx.ports.env.uid;
    let db;
    let holder = match kind {
        AreaKind::Central => {
            db = open_db(cx)?;
            &db
        }
        AreaKind::BesideItem => parent,
    };
    let Some(area_dir) =
        layout::open_component(holder, area.file_name().unwrap_or_default(), area, uid)?
    else {
        return Ok(None);
    };
    let name = machine_path.file_name().unwrap_or_default();
    let Some(machine) = layout::open_component(&area_dir, name, machine_path, uid)? else {
        return Ok(None);
    };
    let marker = machine_path.join(layout::AREA_FILE);
    if at
        .stat_at(machine.id(), OsStr::new(layout::AREA_FILE))
        .map_err(|e| io_err(&marker, &e))?
        .is_none()
    {
        if at
            .list(machine.id())
            .map_err(|e| io_err(machine_path, &e))?
            .is_empty()
        {
            return Ok(None);
        }
        return Err(changed(format!(
            "{} has entries and no area.json: it is not brot's",
            machine_path.display()
        )));
    }
    let id = record::area_id(at, machine.id())
        .map_err(|e| io_err(&marker, &e))?
        .ok_or_else(|| {
            changed(format!(
                "{} cannot be read: it is not brot's",
                marker.display()
            ))
        })?;
    Ok(Some((machine, id)))
}

/// First use of an area, under the exclusive hold: the area,
/// `<machine_id>/` and a marker written and flushed completely. What
/// another capture initialized meanwhile is kept.
fn init_area<'a>(
    cx: &ExecCx<'a>,
    area: &Path,
    kind: AreaKind,
    parent: &OpenDir<'a>,
    machine_path: &Path,
) -> Result<(), BrotError> {
    let fs = cx.ports.fs;
    let at: &dyn FsAtPort = fs;
    let uid = cx.ports.env.uid;
    let db;
    let holder = match kind {
        AreaKind::Central => {
            db = open_db(cx)?;
            &db
        }
        AreaKind::BesideItem => parent,
    };
    let area_dir = ensure_dir(fs, holder, area, uid)?;
    let machine = ensure_dir(fs, &area_dir, machine_path, uid)?;
    if at
        .stat_at(machine.id(), OsStr::new(layout::AREA_FILE))
        .map_err(|e| io_err(machine_path, &e))?
        .is_some()
    {
        return Ok(());
    }
    if !at
        .list(machine.id())
        .map_err(|e| io_err(machine_path, &e))?
        .is_empty()
    {
        return Err(changed(format!(
            "{} has entries and no area.json: it is not brot's",
            machine_path.display()
        )));
    }
    let id = cx.ports.tokens.token();
    fs.create_file_at(
        machine.id(),
        OsStr::new(layout::AREA_FILE),
        &record::area_json(&id),
    )
    .map_err(|e| io_err(&machine_path.join(layout::AREA_FILE), &e))?;
    fs.sync_dir(machine.id())
        .map_err(|e| io_err(machine_path, &e))
}

/// How often a capture tries the area lock before it refuses with
/// `BROT508`, and the pause between tries: about 2 s in all.
const AREA_LOCK_ATTEMPTS: usize = 400;
#[cfg(not(test))]
const AREA_LOCK_PAUSE: std::time::Duration = std::time::Duration::from_millis(5);
/// Core's own tests wait 1 ms between tries (0.4 s in all), so a test of
/// the bound does not sleep for real seconds.
#[cfg(test)]
const AREA_LOCK_PAUSE: std::time::Duration = std::time::Duration::from_millis(1);

/// The area-marker lock as one capture holds it: shared, and exclusive
/// for the first-use initialization of an area.
pub(crate) struct AreaHold<'l> {
    locks: &'l dyn crate::ports::LockPort,
    path: std::path::PathBuf,
    guard: Option<Box<dyn crate::ports::LockGuard>>,
}

impl<'l> AreaHold<'l> {
    /// Take the lock shared, waiting a short while for an exclusive holder.
    pub(crate) fn take_shared(
        locks: &'l dyn crate::ports::LockPort,
        path: &Path,
    ) -> Result<Self, BrotError> {
        let mut h = Self {
            locks,
            path: path.to_path_buf(),
            guard: None,
        };
        h.shared()?;
        Ok(h)
    }

    fn take(&mut self, mode: LockMode) -> Result<(), BrotError> {
        self.guard = None;
        // Another capture initializes an area, or a sweep removes one, for
        // a few milliseconds at a time.
        for _ in 0..AREA_LOCK_ATTEMPTS {
            if let Some(g) = self
                .locks
                .try_lock(LockName::Areas, mode)
                .map_err(|e| io_err(&self.path, &e))?
            {
                self.guard = Some(g);
                return Ok(());
            }
            std::thread::sleep(AREA_LOCK_PAUSE);
        }
        Err(BrotError::new(
            ErrorCode::CleanClaimRefused,
            "another brot process holds the quarantine area lock; try again",
        ))
    }

    /// Hold it shared again.
    pub(crate) fn shared(&mut self) -> Result<(), BrotError> {
        self.take(LockMode::Shared)
    }

    /// Hold it exclusively.
    pub(crate) fn exclusive(&mut self) -> Result<(), BrotError> {
        self.take(LockMode::Exclusive)
    }
}

/// Capture steps 5 and 6, or the move back.
fn verify<'a>(
    root: &Path,
    cx: &ExecCx<'a>,
    manifest: &WalkManifest,
    parent: &OpenDir<'a>,
    attempt: Attempt<'a>,
) -> Result<Captured<'a>, ExecFailure> {
    let fs = cx.ports.fs;
    let at: &dyn FsAtPort = fs;
    let item_path = attempt.place.item_path();
    let name = attempt.place.basename.clone();
    let mismatch = (|| {
        if let Some(code) = cx.host.interrupted() {
            return Some(BrotError::new(code, "interrupted during the verification"));
        }
        let table = MountTable::read(cx.ports.mounts);
        let after = match walk::walk(at, &attempt.item_dir, &item_path, &table) {
            Ok(m) => m,
            Err(e) => return Some(e),
        };
        let root_now = after.root();
        let root_then = manifest.root();
        let same_root = matches!((root_now, root_then), (Some(a), Some(b)) if a.stat.id == b.stat.id && a.stat.kind == b.stat.kind);
        let diffs: Vec<WalkDiff> = walk::diff(manifest, &after, true)
            .into_iter()
            .filter(|d| *d != WalkDiff::ParentReplaced)
            .collect();
        if !same_root || !diffs.is_empty() {
            return Some(changed(format!(
                "{} changed between the check and the capture ({}); it was moved back",
                root.display(),
                if same_root {
                    format!("{diffs:?}")
                } else {
                    "another entry".to_owned()
                }
            )));
        }
        if let Some(code) = cx.host.interrupted() {
            return Some(BrotError::new(code, "interrupted during the verification"));
        }
        // Step 6: flush the two directories the rename changed.
        for (d, p) in [
            (parent, root.parent().unwrap_or(root)),
            (&attempt.item_dir, item_path.parent().unwrap_or(&item_path)),
        ] {
            if let Err(e) = fs.sync_dir(d.id()) {
                return Some(io_err(p, &e));
            }
        }
        let size_bytes = manifest_size_bytes(&after);
        if let Err(e) = cx.host.set_quarantine_size(size_bytes) {
            return Some(e);
        }
        cx.host.mark(PhaseMarker::Verified).err()
    })();
    let Some(why) = mismatch else {
        cx.host.checkpoint(Checkpoint::AfterVerified);
        let Attempt {
            place,
            area_id,
            object_dir,
            attempt,
            item_dir,
        } = attempt;
        return Ok(Captured {
            place,
            area_id,
            object_dir,
            attempt,
            item_dir,
        });
    };
    // The move back: the exclusive rename to the original path.
    let original_name = root.file_name().unwrap_or_default();
    match rename_back(fs, &attempt.item_dir, &name, parent, original_name) {
        Ok(()) => {
            cx.host.checkpoint(Checkpoint::AfterMoveBack);
            let _ = fs.sync_dir(parent.id());
            attempt.discard(fs);
            Err(release(why))
        }
        Err(e) => Err(ExecFailure {
            error: changed(format!(
                "{} ({}); moving {} back to {} failed: {e}. Nothing was deleted; run 'brot doctor --fix --object {}' or \
                 'brot object restore {}' once the path is usable",
                why.message,
                why.code,
                item_path.display(),
                root.display(),
                cx.object,
                cx.object
            )),
            keep_claim: true,
        }),
    }
}

/// Total payload size in bytes across walked regular files and symlinks,
/// deduplicating hard links by `(dev, ino)` and excluding directory metadata.
pub(crate) fn manifest_size_bytes(manifest: &WalkManifest) -> i64 {
    let mut seen = std::collections::BTreeSet::new();
    let mut total: u64 = 0;
    for entry in &manifest.entries {
        match entry.stat.kind {
            crate::ports::FileKind::File | crate::ports::FileKind::Symlink => {
                if seen.insert((entry.stat.id.dev, entry.stat.id.ino)) {
                    total = total.saturating_add(entry.stat.size);
                }
            }
            crate::ports::FileKind::Dir | crate::ports::FileKind::Other => {}
        }
    }
    i64::try_from(total).unwrap_or(i64::MAX)
}
