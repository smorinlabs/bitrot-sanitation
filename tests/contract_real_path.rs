//! P05-TS02 for `file` and `directory`, and the real-filesystem lines of
//! P05-TS05, TS13 and TS27: capture, verify and delete through
//! `SystemFsAt` and the real mount table in a temporary directory. Every
//! path the tests move or delete lies under a directory they created.
mod support;

use std::collections::BTreeMap;
use std::io::Write;
#[cfg(target_os = "macos")]
use std::os::macos::fs::MetadataExt as _;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use bitrot_sanitation_core::clean::{Checkpoint, End};
use bitrot_sanitation_core::config::DeleteMode;
use bitrot_sanitation_core::error::ErrorCode;
use bitrot_sanitation_core::model::{QuarantineState, Status};
use support::volumes::Real;

/// Every entry under `root` (no symlink followed): relative path to
/// `(inode, is_dir, symlink target)`.
fn tree(root: &Path) -> BTreeMap<PathBuf, (u64, bool, Option<PathBuf>)> {
    let mut out = BTreeMap::new();
    let mut todo = vec![root.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            let m = std::fs::symlink_metadata(&p).unwrap();
            let link = m
                .file_type()
                .is_symlink()
                .then(|| std::fs::read_link(&p).unwrap());
            out.insert(
                p.strip_prefix(root).unwrap().to_path_buf(),
                (m.ino(), m.is_dir(), link),
            );
            if m.is_dir() {
                todo.push(p);
            }
        }
    }
    out
}

fn build(base: &Path) -> PathBuf {
    let job = base.join("w/job");
    std::fs::create_dir_all(job.join("sub/empty")).unwrap();
    std::fs::write(job.join("a"), b"a").unwrap();
    std::fs::write(job.join("sub/b"), b"bb").unwrap();
    std::os::unix::fs::symlink("../a", job.join("sub/l")).unwrap();
    std::fs::write(base.join("w/f.txt"), b"file").unwrap();
    std::fs::write(base.join("w/bystander"), b"keep").unwrap();
    job
}

/// P05-TS02: file and directory, quarantine and hard, on the real
/// filesystem: outside the quarantine area only the root changes, and a
/// quarantined item keeps every inode, symlink and empty directory.
#[test]
fn ts02_path_types_change_only_their_footprint_on_the_real_filesystem() {
    for (type_key, rel) in [("directory", "w/job"), ("file", "w/f.txt")] {
        for mode in [DeleteMode::Quarantine, DeleteMode::Hard] {
            let base = support::temp_dir("real-path");
            build(&base);
            let w = Real::new(&base);
            let root = base.join(rel);
            let before_w = tree(&base.join("w"));
            let before_root = if root.is_dir() {
                tree(&root)
            } else {
                BTreeMap::new()
            };
            let (id, out) = w.clean(&root, type_key, mode);
            let out = out.unwrap_or_else(|e| panic!("{type_key} {mode}: {e:?}"));
            assert!(out.exit.is_none(), "{out:?}");
            let after_w = tree(&base.join("w"));
            let expected: BTreeMap<_, _> = before_w
                .into_iter()
                .filter(|(p, _)| !Path::new("w").join(p).starts_with(rel))
                .collect();
            assert_eq!(
                after_w, expected,
                "{type_key} {mode}: only the root left w/"
            );
            match mode {
                DeleteMode::Quarantine => {
                    assert_eq!(out.end, Some(End::Quarantined));
                    let item = PathBuf::from(w.live(id).unwrap().quarantine_path);
                    assert!(item.starts_with(base.join("db/quarantine")));
                    if item.is_dir() {
                        assert_eq!(tree(&item), before_root, "the captured tree is unchanged");
                    }
                }
                _ => {
                    assert_eq!(out.end, Some(End::Purged));
                    assert!(w.live(id).is_none());
                    let mid = std::fs::read_dir(base.join("db/quarantine"))
                        .unwrap()
                        .count();
                    assert!(mid <= 1, "only <machine_id>/ may remain until the sweep");
                }
            }
        }
    }
}

/// P05-TS05 (macOS): the captured item keeps its extended attributes and
/// its resource fork.
#[cfg(target_os = "macos")]
#[test]
fn ts05_xattrs_and_resource_forks_survive_the_capture() {
    let base = support::temp_dir("real-xattr");
    let f = base.join("w/f.txt");
    std::fs::create_dir_all(f.parent().unwrap()).unwrap();
    std::fs::write(&f, b"data").unwrap();
    let x = |args: &[&str], p: &Path| {
        let o = std::process::Command::new("xattr")
            .args(args)
            .arg(p)
            .output()
            .unwrap();
        assert!(o.status.success(), "{o:?}");
        o.stdout
    };
    x(&["-w", "user.brot", "kept"], &f);
    x(&["-w", "com.apple.ResourceFork", "fork"], &f);
    let w = Real::new(&base);
    let (id, out) = w.clean(&f, "file", DeleteMode::Quarantine);
    out.unwrap();
    let item = PathBuf::from(w.live(id).unwrap().quarantine_path);
    assert_eq!(x(&["-p", "user.brot"], &item), b"kept\n");
    assert_eq!(x(&["-p", "com.apple.ResourceFork"], &item), b"fork\n");
}

/// P05-TS13 on the real filesystem: a change between the check and the
/// capture is caught after the rename and moved back; the original is
/// where it was.
#[test]
fn ts13_a_change_after_the_check_is_moved_back_on_the_real_filesystem() {
    let base = support::temp_dir("real-swap");
    let job = build(&base);
    let w = Real::new(&base);
    let a = job.join("a");
    w.on(Checkpoint::AfterCaptureStarted, move || {
        std::fs::write(&a, b"changed after the check").unwrap();
    });
    let (id, out) = w.clean(&job, "directory", DeleteMode::Quarantine);
    let e = out.unwrap_err();
    assert_eq!(e.error.code, ErrorCode::TargetChanged, "{e:?}");
    assert!(!e.keep_claim);
    assert_eq!(
        std::fs::read(job.join("a")).unwrap(),
        b"changed after the check"
    );
    assert_eq!(w.status(id), Status::Active);
}

/// P05-TS27 line 1 (design §9.6): a process holding a file open that
/// writes after the capture writes into the quarantined item.
#[test]
fn ts27_a_writer_with_an_open_file_writes_into_the_item() {
    let base = support::temp_dir("real-writer");
    std::fs::create_dir_all(base.join("w")).unwrap();
    let f = base.join("w/log");
    std::fs::write(&f, b"before\n").unwrap();
    let mut open = std::fs::OpenOptions::new().append(true).open(&f).unwrap();
    let w = Real::new(&base);
    let (id, out) = w.clean(&f, "file", DeleteMode::Quarantine);
    out.unwrap();
    writeln!(open, "after").unwrap();
    drop(open);
    let item = PathBuf::from(w.live(id).unwrap().quarantine_path);
    assert_eq!(std::fs::read(&item).unwrap(), b"before\nafter\n");
    assert!(!f.exists());
}

fn set_flags(p: &Path, uchg: bool) {
    #[cfg(target_os = "macos")]
    {
        let flags = if uchg {
            nix::sys::stat::FileFlag::UF_IMMUTABLE
        } else {
            nix::sys::stat::FileFlag::empty()
        };
        nix::unistd::chflags(p, flags).unwrap();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (p, uchg);
}

/// P05-TS05 on the real filesystem: `hard` and purge delete an item that
/// holds a mode-0500 directory with children and (macOS) a `uchg` file and
/// a `uchg` directory.
#[test]
fn ts05_read_only_and_flagged_entries_are_deleted_inside_the_item() {
    for hard in [true, false] {
        let base = support::temp_dir("real-relax");
        let job = base.join("w/job");
        std::fs::create_dir_all(job.join("ro/deep")).unwrap();
        std::fs::write(job.join("ro/deep/f"), b"f").unwrap();
        std::fs::create_dir_all(job.join("lockdir")).unwrap();
        std::fs::write(job.join("lockdir/x"), b"x").unwrap();
        std::fs::write(job.join("locked"), b"l").unwrap();
        for d in ["ro/deep", "ro"] {
            std::fs::set_permissions(job.join(d), std::fs::Permissions::from_mode(0o500)).unwrap();
        }
        set_flags(&job.join("locked"), true);
        set_flags(&job.join("lockdir"), true);
        let w = Real::new(&base);
        let mode = if hard {
            DeleteMode::Hard
        } else {
            DeleteMode::Quarantine
        };
        let (id, out) = w.clean(&job, "directory", mode);
        let out = out.unwrap();
        if !hard {
            let r = support::volumes::purge(&w, &[id]);
            assert_eq!(r.purged.len(), 1, "{r:?}");
        } else {
            assert!(out.exit.is_none(), "{out:?}");
        }
        assert!(!job.exists());
        assert_eq!(w.status(id), Status::Cleaned);
        let left = std::fs::read_dir(base.join("db/quarantine"))
            .unwrap()
            .count();
        assert!(left <= 1);
    }
}

/// P05-TS05 (macOS): a `uchg` file with a link outside the item keeps its
/// flag; the purge stops and the row stays `held`.
#[cfg(target_os = "macos")]
#[test]
fn ts05_a_flagged_file_with_an_outside_link_stops_the_purge() {
    let base = support::temp_dir("real-outside");
    let job = base.join("w/job");
    std::fs::create_dir_all(&job).unwrap();
    std::fs::write(job.join("f"), b"f").unwrap();
    std::fs::hard_link(job.join("f"), base.join("w/outside")).unwrap();
    set_flags(&job.join("f"), true);
    let w = Real::new(&base);
    let (id, out) = w.clean(&job, "directory", DeleteMode::Quarantine);
    out.unwrap();
    let r = support::volumes::purge(&w, &[id]);
    assert_eq!(r.skipped.len(), 1, "{r:?}");
    assert_eq!(w.live(id).unwrap().state, QuarantineState::Held);
    let outside = base.join("w/outside");
    assert_ne!(
        std::fs::metadata(&outside).unwrap().st_flags() & 2,
        0,
        "the flag is kept"
    );
    set_flags(&outside, false);
}
