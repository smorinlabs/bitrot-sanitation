//! `SystemFsAt`: the real handle-relative filesystem adapter (design §9.1
//! step 6a, §9.5), a table of open directory descriptors over `rustix`.
//! Lane B owns it after the foundation.
//!
//! Every descriptor is opened with `O_CLOEXEC`, so no git child inherits
//! one, and every directory with `O_NOFOLLOW`. Errors are normalized to the
//! `io::ErrorKind`s the port documents, so the fake and this adapter agree
//! (`assert_fs_contract`).
//!
//! Spikes S1 to S3 of P05-T01 land here: the exclusive rename
//! (`renameat_with(.., RenameFlags::NOREPLACE)`: `renameat2` on Linux,
//! `renameatx_np(RENAME_EXCL)` on macOS), the directory flush
//! (`fcntl_fullfsync` on macOS, `fsync` on Linux) and `fchmod` on an open
//! directory, and the mount ID from `statx` on Linux. The user-flag clear
//! (S5, plan choice O3) uses `nix::unistd::chflags` on macOS.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use bitrot_sanitation_core::ports::{DirId, EntryStat, FileId, FileKind, FsAtPort, FsMutPort};
use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags};
use rustix::io::Errno;

/// The open directories, by handle.
#[derive(Debug, Default)]
pub struct SystemFsAt {
    dirs: Mutex<HashMap<u64, OwnedFd>>,
    next: AtomicU64,
}

fn io_err(e: Errno) -> io::Error {
    e.into()
}

fn with_path(e: io::Error, path: &Path) -> io::Error {
    io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}

fn unknown_handle() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "unknown directory handle")
}

const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// A symlink or other non-directory where a directory was opened:
/// `ELOOP` (`O_NOFOLLOW` on a symlink) and `ENOTDIR` both read as
/// `NotADirectory`.
fn dir_open_error(e: Errno) -> io::Error {
    if e == Errno::LOOP || e == Errno::NOTDIR {
        io::Error::new(io::ErrorKind::NotADirectory, "not a directory")
    } else {
        io_err(e)
    }
}

/// `mode` as the platform's `RawMode`: `u16` on macOS, `u32` on Linux,
/// where the cast is the identity.
#[allow(
    clippy::unnecessary_cast,
    clippy::cast_possible_truncation,
    reason = "RawMode is u16 on macOS and u32 on Linux; permission bits fit both"
)]
const fn raw_mode(mode: u32) -> rustix::fs::RawMode {
    mode as rustix::fs::RawMode
}

fn kind_of(mode: u32) -> FileKind {
    match rustix::fs::FileType::from_raw_mode(raw_mode(mode)) {
        rustix::fs::FileType::RegularFile => FileKind::File,
        rustix::fs::FileType::Directory => FileKind::Dir,
        rustix::fs::FileType::Symlink => FileKind::Symlink,
        _ => FileKind::Other,
    }
}

#[cfg(not(target_os = "linux"))]
#[allow(
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation,
    reason = "st_dev and st_size are cast as std's MetadataExt casts them"
)]
fn entry_stat(st: &rustix::fs::Stat) -> EntryStat {
    let flags = {
        #[cfg(target_os = "macos")]
        {
            st.st_flags
        }
        #[cfg(not(target_os = "macos"))]
        {
            0
        }
    };
    EntryStat {
        kind: kind_of(u32::from(st.st_mode)),
        id: FileId {
            dev: st.st_dev as u64,
            ino: st.st_ino,
        },
        size: st.st_size as u64,
        mtime_ns: i128::from(st.st_mtime) * 1_000_000_000 + i128::from(st.st_mtime_nsec),
        ctime_ns: i128::from(st.st_ctime) * 1_000_000_000 + i128::from(st.st_ctime_nsec),
        mode: u32::from(st.st_mode) & 0o7777,
        uid: st.st_uid,
        nlink: u64::from(st.st_nlink),
        flags,
        mount_id: None,
    }
}

/// Linux: `statx` with the mount ID (spike S3). `dev` is built from the
/// major and minor with `makedev`, the encoding `st_dev` uses, so it equals
/// what `SystemFs::file_id` reports.
#[cfg(target_os = "linux")]
fn statx_at(dir: &OwnedFd, name: &OsStr, flags: AtFlags) -> Result<EntryStat, Errno> {
    use rustix::fs::StatxFlags;
    let st = rustix::fs::statx(
        dir,
        name,
        flags | AtFlags::SYMLINK_NOFOLLOW,
        StatxFlags::BASIC_STATS | StatxFlags::MNT_ID,
    )?;
    let ts = |t: rustix::fs::StatxTimestamp| {
        i128::from(t.tv_sec) * 1_000_000_000 + i128::from(t.tv_nsec)
    };
    Ok(EntryStat {
        kind: kind_of(u32::from(st.stx_mode)),
        id: FileId {
            dev: rustix::fs::makedev(st.stx_dev_major, st.stx_dev_minor),
            ino: st.stx_ino,
        },
        size: st.stx_size,
        mtime_ns: ts(st.stx_mtime),
        ctime_ns: ts(st.stx_ctime),
        mode: u32::from(st.stx_mode) & 0o7777,
        uid: st.stx_uid,
        nlink: u64::from(st.stx_nlink),
        flags: 0,
        mount_id: (st.stx_mask & StatxFlags::MNT_ID.bits() != 0).then_some(st.stx_mnt_id),
    })
}

fn stat_name(dir: &OwnedFd, name: &OsStr) -> Result<EntryStat, Errno> {
    #[cfg(target_os = "linux")]
    {
        statx_at(dir, name, AtFlags::empty())
    }
    #[cfg(not(target_os = "linux"))]
    {
        rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).map(|st| entry_stat(&st))
    }
}

fn stat_fd(dir: &OwnedFd) -> Result<EntryStat, Errno> {
    #[cfg(target_os = "linux")]
    {
        statx_at(dir, OsStr::new(""), AtFlags::EMPTY_PATH)
    }
    #[cfg(not(target_os = "linux"))]
    {
        rustix::fs::fstat(dir).map(|st| entry_stat(&st))
    }
}

/// Flush a file or directory: `F_FULLFSYNC` on macOS (the only call there
/// that asks the drive to persist), `fsync` elsewhere (spike S2).
fn flush(fd: &OwnedFd) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        rustix::fs::fcntl_fullfsync(fd).map_err(io_err)
    }
    #[cfg(not(target_os = "macos"))]
    {
        rustix::fs::fsync(fd).map_err(io_err)
    }
}

impl SystemFsAt {
    /// No open directories.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn insert(&self, fd: OwnedFd) -> DirId {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.dirs.lock().expect("fs handle table").insert(id, fd);
        DirId(id)
    }

    /// Run `f` with the descriptor of `dir`.
    fn with<T>(&self, dir: DirId, f: impl FnOnce(&OwnedFd) -> io::Result<T>) -> io::Result<T> {
        let dirs = self.dirs.lock().expect("fs handle table");
        let fd = dirs.get(&dir.0).ok_or_else(unknown_handle)?;
        f(fd)
    }

    /// How many handles are open (for tests: every one is closed).
    #[must_use]
    pub fn open_handles(&self) -> usize {
        self.dirs.lock().expect("fs handle table").len()
    }
}

impl FsAtPort for SystemFsAt {
    fn open_dir(&self, path: &Path) -> io::Result<DirId> {
        let fd = rustix::fs::open(path, DIR_FLAGS, Mode::empty())
            .map_err(|e| with_path(dir_open_error(e), path))?;
        Ok(self.insert(fd))
    }

    fn open_dir_at(&self, dir: DirId, name: &OsStr) -> io::Result<DirId> {
        let fd = self.with(dir, |d| {
            rustix::fs::openat(d, name, DIR_FLAGS, Mode::empty()).map_err(dir_open_error)
        })?;
        Ok(self.insert(fd))
    }

    fn close(&self, dir: DirId) {
        self.dirs.lock().expect("fs handle table").remove(&dir.0);
    }

    fn stat_dir(&self, dir: DirId) -> io::Result<EntryStat> {
        self.with(dir, |d| stat_fd(d).map_err(io_err))
    }

    fn stat_at(&self, dir: DirId, name: &OsStr) -> io::Result<Option<EntryStat>> {
        self.with(dir, |d| match stat_name(d, name) {
            Ok(st) => Ok(Some(st)),
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(io_err(e)),
        })
    }

    fn list(&self, dir: DirId) -> io::Result<Vec<OsString>> {
        self.with(dir, |d| {
            let mut names = Vec::new();
            for entry in rustix::fs::Dir::read_from(d).map_err(io_err)? {
                let entry = entry.map_err(io_err)?;
                let name = entry.file_name().to_bytes();
                if name != b"." && name != b".." {
                    names.push(OsStr::from_bytes(name).to_os_string());
                }
            }
            names.sort();
            Ok(names)
        })
    }

    fn read_link_at(&self, dir: DirId, name: &OsStr) -> io::Result<OsString> {
        self.with(dir, |d| {
            let target = rustix::fs::readlinkat(d, name, Vec::new()).map_err(|e| {
                if e == Errno::INVAL {
                    io::Error::new(io::ErrorKind::InvalidInput, "not a symlink")
                } else {
                    io_err(e)
                }
            })?;
            Ok(OsStr::from_bytes(target.as_bytes()).to_os_string())
        })
    }

    fn read_file_with_stat_at(
        &self,
        dir: DirId,
        name: &OsStr,
        max: usize,
    ) -> io::Result<(EntryStat, Vec<u8>)> {
        use std::io::Read;
        let fd = self.with(dir, |d| {
            rustix::fs::openat(
                d,
                name,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .map_err(|e| {
                if e == Errno::LOOP {
                    io::Error::new(io::ErrorKind::InvalidData, "not a regular file (a symlink)")
                } else {
                    io_err(e)
                }
            })
        })?;
        let stat = stat_fd(&fd).map_err(io_err)?;
        if stat.kind != FileKind::File {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not a regular file",
            ));
        }
        let mut bytes = Vec::new();
        std::fs::File::from(fd)
            .take(max as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > max {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "file too large"));
        }
        Ok((stat, bytes))
    }

    fn file_digest(&self, dir: DirId, name: &OsStr) -> io::Result<[u8; 32]> {
        use sha2::{Digest, Sha256};
        use std::io::Read;

        let fd = self.with(dir, |d| {
            rustix::fs::openat(
                d,
                name,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )
            .map_err(|e| {
                if e == Errno::LOOP {
                    io::Error::new(io::ErrorKind::InvalidData, "not a regular file (a symlink)")
                } else {
                    io_err(e)
                }
            })
        })?;
        if stat_fd(&fd).map_err(io_err)?.kind != FileKind::File {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "not a regular file",
            ));
        }
        let mut file = std::fs::File::from(fd);
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => hasher.update(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(hasher.finalize().into())
    }
}

impl FsMutPort for SystemFsAt {
    fn mkdir_at(&self, dir: DirId, name: &OsStr, mode: u32) -> io::Result<()> {
        self.with(dir, |d| {
            rustix::fs::mkdirat(d, name, Mode::from_raw_mode(raw_mode(mode))).map_err(io_err)
        })
    }

    fn create_file_at(&self, dir: DirId, name: &OsStr, bytes: &[u8]) -> io::Result<()> {
        self.create_file_mode_at(dir, name, bytes, 0o644)
    }

    fn create_file_mode_at(
        &self,
        dir: DirId,
        name: &OsStr,
        bytes: &[u8],
        mode: u32,
    ) -> io::Result<()> {
        let bits = raw_mode(mode & 0o777);
        let fd = self.with(dir, |d| {
            rustix::fs::openat(
                d,
                name,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(bits),
            )
            .map_err(io_err)
        })?;
        // Apply exact permission bits unaffected by umask (preserves +x on restored scripts).
        rustix::fs::fchmod(&fd, Mode::from_raw_mode(bits)).map_err(io_err)?;
        let mut file = std::fs::File::from(fd);
        file.write_all(bytes)?;
        flush(&OwnedFd::from(file))
    }

    fn symlink_at(&self, dir: DirId, name: &OsStr, target: &OsStr) -> io::Result<()> {
        self.with(dir, |d| {
            rustix::fs::symlinkat(target, d, name).map_err(io_err)
        })
    }

    fn rename_excl(
        &self,
        from: DirId,
        from_name: &OsStr,
        to: DirId,
        to_name: &OsStr,
    ) -> io::Result<()> {
        let dirs = self.dirs.lock().expect("fs handle table");
        let (f, t) = (
            dirs.get(&from.0).ok_or_else(unknown_handle)?,
            dirs.get(&to.0).ok_or_else(unknown_handle)?,
        );
        rustix::fs::renameat_with(f, from_name, t, to_name, RenameFlags::NOREPLACE).map_err(|e| {
            // No exclusive form: `ENOTSUP` on macOS; `EINVAL` from Linux's
            // `renameat2` on a filesystem without `RENAME_NOREPLACE` (it
            // also means "a directory into itself", which no capture does);
            // `ENOSYS` on a kernel without `renameat2`. There is no
            // fallback to a plain rename (V10).
            if e == Errno::NOTSUP || e == Errno::OPNOTSUPP || e == Errno::INVAL || e == Errno::NOSYS
            {
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("no exclusive rename on this filesystem ({e})"),
                )
            } else {
                io_err(e)
            }
        })
    }

    fn unlink_at(&self, dir: DirId, name: &OsStr) -> io::Result<()> {
        self.with(dir, |d| {
            match rustix::fs::unlinkat(d, name, AtFlags::empty()) {
                Ok(()) => Ok(()),
                // macOS answers `EPERM` for a directory, Linux `EISDIR`.
                Err(e) if e == Errno::PERM || e == Errno::ISDIR => match stat_name(d, name) {
                    Ok(st) if st.kind == FileKind::Dir => Err(io::Error::new(
                        io::ErrorKind::IsADirectory,
                        "is a directory",
                    )),
                    _ => Err(io_err(e)),
                },
                Err(e) => Err(io_err(e)),
            }
        })
    }

    fn rmdir_at(&self, dir: DirId, name: &OsStr) -> io::Result<()> {
        self.with(dir, |d| {
            rustix::fs::unlinkat(d, name, AtFlags::REMOVEDIR).map_err(|e| {
                if e == Errno::EXIST || e == Errno::NOTEMPTY {
                    io::Error::new(io::ErrorKind::DirectoryNotEmpty, "directory not empty")
                } else {
                    io_err(e)
                }
            })
        })
    }

    fn add_owner_write_search(&self, dir: DirId) -> io::Result<()> {
        self.with(dir, |d| {
            let mode = stat_fd(d).map_err(io_err)?.mode | 0o300;
            rustix::fs::fchmod(d, Mode::from_raw_mode(raw_mode(mode))).map_err(io_err)
        })
    }

    fn clear_user_flags_at(&self, dir: DirId, name: &OsStr) -> io::Result<()> {
        self.with(dir, |d| clear_user_flags(d, name))
    }

    fn sync_dir(&self, dir: DirId) -> io::Result<()> {
        self.with(dir, flush)
    }
}

/// Clear `UF_IMMUTABLE` and `UF_APPEND` (spike S5, plan choice O3). nix
/// offers only the path-based `chflags`, which follows a symlink, so the
/// entry is checked with `fstatat` (no symlink, its identity) before the
/// call and checked again after it.
#[cfg(target_os = "macos")]
fn clear_user_flags(d: &OwnedFd, name: &OsStr) -> io::Result<()> {
    use bitrot_sanitation_core::ports::{UF_APPEND, UF_IMMUTABLE};
    use nix::sys::stat::FileFlag;
    let before = stat_name(d, name).map_err(io_err)?;
    if before.kind == FileKind::Symlink {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a symlink"));
    }
    let dir = std::path::PathBuf::from(OsStr::from_bytes(
        rustix::fs::getpath(d).map_err(io_err)?.as_bytes(),
    ));
    let path = dir.join(name);
    let flags = before.flags & !(UF_IMMUTABLE | UF_APPEND);
    nix::unistd::chflags(&path, FileFlag::from_bits_retain(flags))
        .map_err(|e| with_path(io::Error::from_raw_os_error(e as i32), &path))?;
    let after = stat_name(d, name).map_err(io_err)?;
    if after.id != before.id || after.kind == FileKind::Symlink {
        return Err(io::Error::other(format!(
            "{}: replaced while its flags were cleared",
            path.display()
        )));
    }
    Ok(())
}

/// Linux has no user flag an unprivileged user can set or clear (design
/// §9.5), so there is nothing to clear.
#[cfg(not(target_os = "macos"))]
fn clear_user_flags(_d: &OwnedFd, _name: &OsStr) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no user-immutable flag on this platform",
    ))
}
