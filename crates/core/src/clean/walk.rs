//! The shared walk (design §9.1 steps 6a, 6c, 10b; capture step 5; every
//! deleting traversal). Written by the foundation; lane A owns it after.
//!
//! The walk never follows a symlink: it opens each directory relative to
//! its open parent with `O_NOFOLLOW` and records every entry from
//! `fstatat`. It never descends across a mount (step 6c): an entry that is
//! a mount point by the table, has another `st_dev` than the root, or (on
//! Linux) another mount ID, refuses with `BROT505`.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::model::{WalkDiff, WalkEntry, WalkManifest};
use crate::error::{BrotError, ErrorCode};
use crate::ports::{EntryStat, FileKind, FsAtPort, MountPort, OpenDir};

/// The mount table as one run read it (design §9.1 step 6c).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountTable {
    /// The mount points, or `None` when the table could not be read.
    points: Option<Vec<PathBuf>>,
    /// Every entry must carry a mount ID (Linux).
    require_mount_id: bool,
}

impl MountTable {
    /// A readable table.
    #[must_use]
    pub fn new(points: Vec<PathBuf>, require_mount_id: bool) -> Self {
        Self {
            points: Some(points),
            require_mount_id,
        }
    }

    /// A table that could not be read: a recursive walk refuses.
    #[must_use]
    pub const fn unreadable(require_mount_id: bool) -> Self {
        Self {
            points: None,
            require_mount_id,
        }
    }

    /// Read the table through the port once.
    #[must_use]
    pub fn read(port: &dyn MountPort) -> Self {
        let require = port.requires_mount_id();
        match port.mount_points() {
            Ok(points) => Self::new(points, require),
            Err(_) => Self::unreadable(require),
        }
    }

    /// Whether the table was read.
    #[must_use]
    pub const fn is_readable(&self) -> bool {
        self.points.is_some()
    }

    /// Whether `path` is a mount point by the table; `None` when the
    /// table could not be read.
    #[must_use]
    pub fn is_mount_point(&self, path: &Path) -> Option<bool> {
        self.points
            .as_ref()
            .map(|p| p.iter().any(|m| m.as_path() == path))
    }
}

fn io(path: &Path, e: &std::io::Error) -> BrotError {
    BrotError::new(ErrorCode::Io, format!("{}: {e}", path.display()))
}

fn mount_refusal(path: &Path, why: &str) -> BrotError {
    BrotError::new(
        ErrorCode::DenyList,
        format!("{}: {why}; brot never crosses a mount", path.display()),
    )
}

/// The step-6c test for one entry, against the root's identity.
fn check_mount(
    path: &Path,
    stat: &EntryStat,
    root: &EntryStat,
    mounts: &MountTable,
    is_root: bool,
) -> Result<(), BrotError> {
    match mounts.is_mount_point(path) {
        Some(true) => return Err(mount_refusal(path, "it is a mount point")),
        Some(false) => {}
        None if stat.kind == FileKind::Dir || !is_root => {
            return Err(mount_refusal(path, "the mount table cannot be read"));
        }
        None => {}
    }
    if mounts.require_mount_id && stat.mount_id.is_none() {
        return Err(mount_refusal(path, "its mount ID cannot be read"));
    }
    if stat.id.dev != root.id.dev {
        return Err(mount_refusal(path, "it is on another device"));
    }
    if stat.mount_id != root.mount_id {
        return Err(mount_refusal(path, "it is on another mount"));
    }
    Ok(())
}

/// Walk the root `root` (an absolute path) inside the open directory
/// `parent`, which must be `root`'s parent. A single file is walked as one
/// entry; a missing root is `BROT101` with `NotFound` in the message.
///
/// # Errors
/// `BROT505` when the walk would cross a mount or the table cannot be read
/// for a recursive root; `BROT101` for an I/O error.
pub fn walk(
    fs: &dyn FsAtPort,
    parent: &OpenDir<'_>,
    root: &Path,
    mounts: &MountTable,
) -> Result<WalkManifest, BrotError> {
    let name = root.file_name().ok_or_else(|| {
        BrotError::new(
            ErrorCode::Usage,
            format!("{}: no final component", root.display()),
        )
    })?;
    let parent_stat = fs
        .stat_dir(parent.id())
        .map_err(|e| io(root.parent().unwrap_or(root), &e))?;
    let stat = fs
        .stat_at(parent.id(), name)
        .map_err(|e| io(root, &e))?
        .ok_or_else(|| io(root, &std::io::Error::from(std::io::ErrorKind::NotFound)))?;
    check_mount(root, &stat, &stat, mounts, true)?;
    // A root on another device or mount than its own parent is a mount
    // point, whatever the table says: this also catches a bind-mounted
    // file root on Linux when the table cannot be read.
    if stat.id.dev != parent_stat.id.dev || stat.mount_id != parent_stat.mount_id {
        return Err(mount_refusal(
            root,
            "it is a mount point (its parent is on another mount)",
        ));
    }
    let root_stat = stat.clone();
    let mut entries = vec![entry(fs, parent, name, PathBuf::new(), stat, root)?];
    if root_stat.kind == FileKind::Dir {
        let dir = parent.open_at(name).map_err(|e| io(root, &e))?;
        descend(
            fs,
            &dir,
            root,
            Path::new(""),
            &root_stat,
            mounts,
            &mut entries,
        )?;
    }
    entries.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(WalkManifest {
        parent: parent_stat,
        entries,
    })
}

fn entry(
    fs: &dyn FsAtPort,
    dir: &OpenDir<'_>,
    name: &OsStr,
    rel: PathBuf,
    stat: EntryStat,
    path: &Path,
) -> Result<WalkEntry, BrotError> {
    let link_target = if stat.kind == FileKind::Symlink {
        Some(fs.read_link_at(dir.id(), name).map_err(|e| io(path, &e))?)
    } else {
        None
    };
    Ok(WalkEntry {
        rel,
        stat,
        link_target,
    })
}

fn descend(
    fs: &dyn FsAtPort,
    dir: &OpenDir<'_>,
    abs: &Path,
    rel: &Path,
    root: &EntryStat,
    mounts: &MountTable,
    out: &mut Vec<WalkEntry>,
) -> Result<(), BrotError> {
    for name in fs.list(dir.id()).map_err(|e| io(abs, &e))? {
        let path = abs.join(&name);
        let child_rel = rel.join(&name);
        let Some(stat) = fs.stat_at(dir.id(), &name).map_err(|e| io(&path, &e))? else {
            // Removed between the listing and the stat: the walk records
            // what it sees, and step 10b compares.
            continue;
        };
        check_mount(&path, &stat, root, mounts, false)?;
        let is_dir = stat.kind == FileKind::Dir;
        out.push(entry(fs, dir, &name, child_rel.clone(), stat, &path)?);
        if is_dir {
            let sub = dir.open_at(&name).map_err(|e| io(&path, &e))?;
            descend(fs, &sub, &path, &child_rel, root, mounts, out)?;
        }
    }
    Ok(())
}

/// Every difference between two manifests of one root (design §9.1 step
/// 10b; capture step 5 passes `ignore_root_ctime`, because the capture
/// rename itself changes the root's ctime).
#[must_use]
pub fn diff(before: &WalkManifest, after: &WalkManifest, ignore_root_ctime: bool) -> Vec<WalkDiff> {
    let mut out = Vec::new();
    if before.parent.id != after.parent.id || before.parent.kind != after.parent.kind {
        out.push(WalkDiff::ParentReplaced);
    }
    let a: BTreeMap<&Path, &WalkEntry> = before
        .entries
        .iter()
        .map(|e| (e.rel.as_path(), e))
        .collect();
    let b: BTreeMap<&Path, &WalkEntry> =
        after.entries.iter().map(|e| (e.rel.as_path(), e)).collect();
    for (rel, x) in &a {
        let Some(y) = b.get(rel) else {
            out.push(WalkDiff::Missing(rel.to_path_buf()));
            continue;
        };
        let is_root = rel.as_os_str().is_empty();
        let changed = |field| WalkDiff::Changed {
            rel: rel.to_path_buf(),
            field,
        };
        if x.stat.kind != y.stat.kind {
            out.push(changed("kind"));
        }
        if x.stat.id != y.stat.id {
            out.push(changed("id"));
        }
        if x.stat.size != y.stat.size {
            out.push(changed("size"));
        }
        if x.stat.mtime_ns != y.stat.mtime_ns {
            out.push(changed("mtime"));
        }
        if x.stat.ctime_ns != y.stat.ctime_ns && !(is_root && ignore_root_ctime) {
            out.push(changed("ctime"));
        }
        if x.link_target != y.link_target {
            out.push(changed("link_target"));
        }
    }
    for rel in b.keys() {
        if !a.contains_key(rel) {
            out.push(WalkDiff::Added(rel.to_path_buf()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeFs;

    fn manifest(fs: &FakeFs, root: &str) -> WalkManifest {
        let root = Path::new(root);
        let parent = OpenDir::open(fs, root.parent().unwrap()).unwrap();
        walk(fs, &parent, root, &MountTable::read(fs)).unwrap()
    }

    fn tree() -> FakeFs {
        let fs = FakeFs::new();
        fs.write("/t/job/a", b"one")
            .write("/t/job/d/b", b"two")
            .symlink("/t/job/l", "a");
        fs
    }

    /// P05-TS13 (walk-compare line): a path modified, added, removed or
    /// replaced after step 6a is a difference; an unchanged tree has none.
    #[test]
    fn ts13_every_change_after_step_6a_is_a_difference() {
        let fs = tree();
        let before = manifest(&fs, "/t/job");
        assert!(diff(&before, &manifest(&fs, "/t/job"), false).is_empty());

        fs.write("/t/job/a", b"one, longer");
        let d = diff(&before, &manifest(&fs, "/t/job"), false);
        assert!(
            d.contains(&WalkDiff::Changed {
                rel: PathBuf::from("a"),
                field: "size"
            }),
            "{d:?}"
        );

        let fs = tree();
        let before = manifest(&fs, "/t/job");
        fs.file("/t/job/new");
        assert!(
            diff(&before, &manifest(&fs, "/t/job"), false)
                .contains(&WalkDiff::Added(PathBuf::from("new")))
        );

        let fs = tree();
        let before = manifest(&fs, "/t/job");
        fs.remove("/t/job/d/b");
        assert!(
            diff(&before, &manifest(&fs, "/t/job"), false)
                .contains(&WalkDiff::Missing(PathBuf::from("d/b")))
        );

        let fs = tree();
        let before = manifest(&fs, "/t/job");
        fs.remove("/t/job/a").write("/t/job/a", b"one");
        assert!(
            diff(&before, &manifest(&fs, "/t/job"), false).contains(&WalkDiff::Changed {
                rel: PathBuf::from("a"),
                field: "id"
            })
        );

        let fs = tree();
        let before = manifest(&fs, "/t/job");
        fs.remove("/t/job/l").symlink("/t/job/l", "d/b");
        let d = diff(&before, &manifest(&fs, "/t/job"), false);
        assert!(
            d.contains(&WalkDiff::Changed {
                rel: PathBuf::from("l"),
                field: "link_target"
            }),
            "{d:?}"
        );
    }

    /// P05-TS13: a replaced parent directory is a difference.
    #[test]
    fn ts13_a_replaced_parent_is_a_difference() {
        let fs = tree();
        let before = manifest(&fs, "/t/job/d");
        fs.dir("/t/job");
        assert!(
            diff(&before, &manifest(&fs, "/t/job/d"), false).contains(&WalkDiff::ParentReplaced)
        );
    }

    /// P05-TS03: a root on another device or mount than its parent is a
    /// mount point even when the table does not list it.
    #[test]
    fn ts03_a_root_on_another_mount_than_its_parent_refuses() {
        let fs = FakeFs::new();
        fs.linux_mount_ids().write("/t/f", b"x").bind_mount("/t/f");
        let parent = OpenDir::open(&fs, Path::new("/t")).unwrap();
        let blind = MountTable::new(Vec::new(), true);
        let e = walk(&fs, &parent, Path::new("/t/f"), &blind).unwrap_err();
        assert_eq!(e.code, ErrorCode::DenyList);
        assert!(
            e.message.contains("its parent is on another mount"),
            "{e:?}"
        );
    }
}
