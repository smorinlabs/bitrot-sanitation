//! Bind the actual spawn to the approved bytes and directory. Reopening the
//! registration paths after the last probe would allow either to be replaced.
use std::fs::{File, Metadata, Permissions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use bitrot_sanitation_core::ports::FileId;
use sha2::{Digest, Sha256};

pub(super) struct Pinned {
    pub(super) program: PathBuf,
    pub(super) cwd: PathBuf,
    _directory: File,
    _image: Image,
}

struct Image {
    file: File,
    #[cfg(target_os = "macos")]
    _staged: Option<tempfile::TempPath>,
}

fn id(meta: &Metadata) -> FileId {
    FileId {
        dev: meta.dev(),
        ino: meta.ino(),
    }
}

fn stable_path(file: &File) -> io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    let path = {
        use std::os::fd::AsRawFd;
        PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
    };
    #[cfg(target_os = "macos")]
    let path = {
        let m = file.metadata()?;
        PathBuf::from(format!("/.vol/{}/{}", m.dev(), m.ino()))
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let path: PathBuf = {
        let _ = file;
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "descriptor pinning is unsupported on this platform",
        ));
    };
    if id(&path.metadata()?) != id(&file.metadata()?) {
        return Err(io::Error::other("file identity mismatch"));
    }
    Ok(path)
}

fn immutable_in_place(source: &File, path: &Path) -> io::Result<bool> {
    use rustix::fs::{Access, AtFlags, CWD, StatVfsMountFlags, accessat, fstatvfs};
    if fstatvfs(source)?.f_flag.contains(StatVfsMountFlags::RDONLY) {
        return Ok(true);
    }
    let meta = source.metadata()?;
    // Root-owned, non-writable system binaries (e.g., multicall coreutils
    // checking /proc/self/exe, or sealed platform tools) cannot be modified
    // in place by unprivileged users and keep their real dentry identity
    // when pinned by an open read-only descriptor.
    Ok(rustix::process::geteuid().as_raw() != 0
        && meta.uid() == 0
        && (meta.mode() & 0o022) == 0
        && matches!(
            accessat(CWD, path, Access::WRITE_OK, AtFlags::EACCESS),
            Err(rustix::io::Errno::ACCESS | rustix::io::Errno::ROFS)
        ))
}

#[cfg(target_os = "linux")]
fn snapshot(mut source: File, source_path: &Path) -> io::Result<Image> {
    if immutable_in_place(&source, source_path)? {
        return Ok(Image { file: source });
    }
    use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
    let mut copy = File::from(memfd_create(
        "brot-callback",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?);
    io::copy(&mut source, &mut copy)?;
    copy.set_permissions(Permissions::from_mode(0o500))?;
    fcntl_add_seals(
        &copy,
        SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE | SealFlags::SEAL,
    )?;
    let file = File::open(stable_path(&copy)?)?;
    Ok(Image { file })
}

#[cfg(target_os = "macos")]
fn snapshot(mut source: File, source_path: &Path) -> io::Result<Image> {
    // Apple platform executables on the sealed system volume (and root-owned
    // non-writable binaries) run in place; an open handle keeps the inode alive.
    if immutable_in_place(&source, source_path)? {
        return Ok(Image {
            file: source,
            _staged: None,
        });
    }
    let mut copy = tempfile::NamedTempFile::new()?;
    io::copy(&mut source, &mut copy)?;
    copy.as_file()
        .set_permissions(Permissions::from_mode(0o500))?;
    let file = File::open(stable_path(copy.as_file())?)?;
    Ok(Image {
        file,
        _staged: Some(copy.into_temp_path()),
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn snapshot(_source: File, _source_path: &Path) -> io::Result<Image> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "executable pinning is unsupported on this platform",
    ))
}

pub(super) fn pin(
    program: &Path,
    digest: [u8; 32],
    cwd: &Path,
    identity: FileId,
) -> io::Result<Pinned> {
    let open = |path: &Path, flags| {
        File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | flags)
            .open(path)
    };
    let directory = open(cwd, libc::O_DIRECTORY)?;
    if id(&directory.metadata()?) != identity {
        return Err(io::Error::other("working directory changed"));
    }
    let cwd = stable_path(&directory)?;
    let source = open(program, 0)?;
    if !source.metadata()?.is_file() {
        return Err(io::Error::other("expected a regular executable"));
    }
    let source_path = stable_path(&source)?;
    rustix::fs::access(&source_path, rustix::fs::Access::EXEC_OK)?;
    let mut image = snapshot(source, &source_path)?;
    let mut hash = Sha256::new();
    let mut buf = [0; 64 * 1024];
    loop {
        let n = image.file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    if <[u8; 32]>::from(hash.finalize()) != digest {
        return Err(io::Error::other("callback executable changed"));
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::FileExt;
        let mut magic = [0; 2];
        // The shebang interpreter reopens /proc/self/fd/N after exec.
        // Only the sealed, read-only script descriptor must survive.
        if image.file.read_at(&mut magic, 0)? == 2 && &magic == b"#!" {
            rustix::io::fcntl_setfd(&image.file, rustix::io::FdFlags::empty())?;
        }
    }
    let program = stable_path(&image.file)?;
    Ok(Pinned {
        program,
        cwd,
        _directory: directory,
        _image: image,
    })
}
