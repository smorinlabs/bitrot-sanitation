//! The filesystem contract against the real adapter, `SystemFsAt` (P05-T01
//! spikes S1 to S3, plan §1.1): on the scratch filesystem of each CI leg
//! (APFS on macOS, ext4 on Linux) and, on Linux, on a tmpfs (`/dev/shm`).
//! Not in the `slow` class, so both CI legs run it.
use crate::support;

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bitrot_sanitation::adapters::SystemFs;
use bitrot_sanitation::fs::SystemFsAt;
use bitrot_sanitation_core::fs_contract::{FsFixture, FsUnderTest, assert_fs_contract};
use bitrot_sanitation_core::ports::{FsAtPort, FsMutPort, FsPort, OpenDir};

/// Sets up trees with `std::fs`, and undoes every mode and flag it set
/// when dropped, so a failed case leaves nothing `rm -rf` cannot remove.
#[derive(Default)]
struct StdFixture {
    touched: Mutex<Vec<PathBuf>>,
}

impl FsFixture for StdFixture {
    fn dir(&self, path: &Path) {
        std::fs::create_dir_all(path).expect("create_dir_all");
    }

    fn file(&self, path: &Path, bytes: &[u8]) {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).expect("create parents");
        }
        std::fs::write(path, bytes).expect("write");
    }

    fn symlink(&self, link: &Path, target: &Path) {
        std::os::unix::fs::symlink(target, link).expect("symlink");
    }

    fn set_mode(&self, path: &Path, mode: u32) {
        self.touched
            .lock()
            .expect("fixture lock")
            .push(path.to_path_buf());
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }

    #[cfg(target_os = "macos")]
    fn set_user_flags(&self, path: &Path, flags: u32) -> bool {
        self.touched
            .lock()
            .expect("fixture lock")
            .push(path.to_path_buf());
        nix::unistd::chflags(path, nix::sys::stat::FileFlag::from_bits_retain(flags))
            .expect("chflags");
        true
    }

    #[cfg(not(target_os = "macos"))]
    fn set_user_flags(&self, _path: &Path, _flags: u32) -> bool {
        false
    }

    fn exists(&self, path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok()
    }

    fn modify(&self, path: &Path, bytes: &[u8]) {
        std::fs::write(path, bytes).expect("modify");
    }
}

impl Drop for StdFixture {
    fn drop(&mut self) {
        for p in self.touched.lock().expect("fixture lock").iter() {
            #[cfg(target_os = "macos")]
            let _ = nix::unistd::chflags(p, nix::sys::stat::FileFlag::empty());
            if std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()) {
                let _ = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755));
            }
        }
    }
}

fn world(base: &Path) -> FsUnderTest {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = base.join(format!("case-{n}"));
    std::fs::create_dir_all(&root).expect("case dir");
    FsUnderTest {
        fs: Arc::new(SystemFsAt::new()),
        fixture: Arc::new(StdFixture::default()),
        root: std::fs::canonicalize(&root).expect("canonicalize"),
        user_flags: cfg!(target_os = "macos"),
        mount_ids: cfg!(target_os = "linux"),
    }
}

#[test]
fn system_fs_at_meets_the_fs_contract() {
    let base = support::temp_dir("fs-contract");
    assert_fs_contract(|| world(&base));
}

/// Spike S1 on a tmpfs: Linux's `/dev/shm`, where `renameat2` with
/// `RENAME_NOREPLACE` must work too (V16). Skipped where there is none.
#[cfg(target_os = "linux")]
#[test]
fn system_fs_at_meets_the_fs_contract_on_tmpfs() {
    let shm = Path::new("/dev/shm");
    if !shm.is_dir() {
        return;
    }
    let base = shm.join(format!("brot-fs-contract-{}", std::process::id()));
    assert_fs_contract(|| world(&base));
    let _ = std::fs::remove_dir_all(&base);
}

/// The walk's `st_dev` equals what `SystemFs::file_id` reports, so step 6a
/// and step 6e compare like with like (on Linux, `makedev` of the `statx`
/// major and minor); every handle the walk opened is closed again.
#[test]
fn entry_identities_match_the_path_port_and_handles_close() {
    let base = support::temp_dir("fs-identity");
    std::fs::write(base.join("f"), b"x").unwrap();
    std::fs::create_dir(base.join("d")).unwrap();
    let fs = SystemFsAt::new();
    {
        let dir = OpenDir::open(&fs, &base).unwrap();
        for name in ["f", "d"] {
            let st = fs.stat_at(dir.id(), OsStr::new(name)).unwrap().unwrap();
            let id = SystemFs.file_id(&base.join(name)).unwrap().unwrap();
            assert_eq!(st.id, id, "{name}");
        }
        let root = fs.stat_dir(dir.id()).unwrap();
        assert_eq!(root.id, SystemFs.file_id(&base).unwrap().unwrap());
        let mounts = bitrot_sanitation_core::clean::walk::MountTable::new(
            Vec::new(),
            cfg!(target_os = "linux"),
        );
        let parent = OpenDir::open(&fs, base.parent().unwrap()).unwrap();
        bitrot_sanitation_core::clean::walk::walk(&fs, &parent, &base, &mounts).unwrap();
    }
    assert_eq!(fs.open_handles(), 0);
    // The exclusive rename on this filesystem (spike S1).
    let dir = OpenDir::open(&fs, &base).unwrap();
    let e = fs
        .rename_excl(dir.id(), OsStr::new("f"), dir.id(), OsStr::new("d"))
        .unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
}
