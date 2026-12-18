//! The real mount table, `SystemMounts` (P05-TS03 mount lines, plan spike
//! S6, design §9.1 step 6c), on every CI leg. Not in the `slow` class: it
//! only reads the table and walks a temp dir. The Linux bind-mount case is
//! `tests/clean_mounts_linux.rs`.
use crate::support;

use std::path::{Path, PathBuf};

use bitrot_sanitation::fs::SystemFsAt;
use bitrot_sanitation::mounts::{SystemMounts, read_bsd_mount, read_mountinfo};
use bitrot_sanitation_core::clean::mounts::MountTable;
use bitrot_sanitation_core::clean::walk::walk;
use bitrot_sanitation_core::error::ErrorCode;
use bitrot_sanitation_core::ports::{MountPort, OpenDir};

/// P05-TS03: the table reads, lists `/`, and holds only absolute paths.
#[test]
fn ts03_the_real_mount_table_reads_and_lists_the_root() {
    let points = SystemMounts.mount_points().expect("the mount table reads");
    assert!(points.contains(&PathBuf::from("/")), "{points:?}");
    assert!(points.iter().all(|p| p.is_absolute()), "{points:?}");
    assert_eq!(SystemMounts.requires_mount_id(), cfg!(target_os = "linux"));
}

/// P05-TS03 (macOS, choice O6): the volume that holds the temp dir, as
/// `statfs(2)` names it, is in the table `/sbin/mount` gave.
#[cfg(target_os = "macos")]
#[test]
fn ts03_the_table_lists_the_temp_dirs_volume_by_statfs() {
    let dir = support::temp_dir("mounts-statfs");
    let volume = bitrot_sanitation::mounts::statfs_mount_point(&dir).unwrap();
    let root = bitrot_sanitation::mounts::statfs_mount_point(Path::new("/")).unwrap();
    assert_eq!(root, PathBuf::from("/"));
    let points = SystemMounts.mount_points().unwrap();
    assert!(points.contains(&volume), "{volume:?} not in {points:?}");
}

/// P05-TS03: with the real table, a temp tree walks, and a mount point
/// (`/dev`, a devfs or devtmpfs mount on both legs) refuses with
/// `BROT505` before anything below it is read.
#[test]
fn ts03_the_real_table_lets_a_temp_tree_walk_and_refuses_dev() {
    let base = support::temp_dir("mounts-walk");
    std::fs::create_dir(base.join("tree")).unwrap();
    std::fs::write(base.join("tree/f"), b"x").unwrap();
    let fs = SystemFsAt::new();
    let mounts = MountTable::read(&SystemMounts);
    assert!(mounts.is_readable());
    let parent = OpenDir::open(&fs, &base).unwrap();
    let manifest = walk(&fs, &parent, &base.join("tree"), &mounts);
    assert!(manifest.is_ok(), "{manifest:?}");
    let root = OpenDir::open(&fs, Path::new("/")).unwrap();
    let e = walk(&fs, &root, Path::new("/dev"), &mounts).unwrap_err();
    assert_eq!(e.code, ErrorCode::DenyList, "{e:?}");
    assert!(e.message.contains("mount point"), "{e:?}");
}

/// P05-TS03: each reader fails closed. A missing file, a program that
/// exits non-zero, and output the parser refuses are all `Err`.
#[test]
fn ts03_the_readers_fail_closed() {
    let base = support::temp_dir("mounts-closed");
    assert!(read_mountinfo(&base.join("missing")).is_err());
    std::fs::write(base.join("mountinfo"), b"garbage\n").unwrap();
    assert!(read_mountinfo(&base.join("mountinfo")).is_err());
    assert!(read_bsd_mount(Path::new("/usr/bin/false")).is_err());
    assert!(read_bsd_mount(&base.join("missing")).is_err());
    // `/usr/bin/true` exits 0 and prints nothing: no `/`, so `Err`.
    assert!(read_bsd_mount(Path::new("/usr/bin/true")).is_err());
}
