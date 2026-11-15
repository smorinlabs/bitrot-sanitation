//! `SystemMounts`: the mount table (design §9.1 step 6c).
//!
//! - Linux: `/proc/self/mountinfo`, field 5 of each line.
//! - macOS and other BSDs: the output of `/sbin/mount` (plan choice O6).
//!   `MountPort::mount_points` must list every mount point, and on macOS
//!   only `getmntinfo`/`getfsstat` enumerate them. Neither rustix nor nix
//!   wraps those, and the `libc` calls need `unsafe`. `statfs(path)
//!   .f_mntonname` names only the mount that holds one path, so it cannot
//!   fill the list; it is kept as the independent check in the tests.
//!
//! Every reading fails closed: a file or a program that cannot be read, a
//! non-zero exit, or output the parser does not accept is `Err`, and a
//! recursive effect then refuses with `BROT505`.

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use bitrot_sanitation_core::clean::mounts::{parse_bsd_mount, parse_mountinfo};
use bitrot_sanitation_core::ports::MountPort;

/// The system mount table.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemMounts;

impl MountPort for SystemMounts {
    fn mount_points(&self) -> io::Result<Vec<PathBuf>> {
        read_table()
    }

    fn requires_mount_id(&self) -> bool {
        cfg!(target_os = "linux")
    }
}

#[cfg(target_os = "linux")]
fn read_table() -> io::Result<Vec<PathBuf>> {
    read_mountinfo(Path::new("/proc/self/mountinfo"))
}

#[cfg(not(target_os = "linux"))]
fn read_table() -> io::Result<Vec<PathBuf>> {
    read_bsd_mount(Path::new("/sbin/mount"))
}

/// The mount points in a `mountinfo` file.
///
/// # Errors
/// The file cannot be read, or the parser refuses it.
pub fn read_mountinfo(file: &Path) -> io::Result<Vec<PathBuf>> {
    parse_mountinfo(&std::fs::read(file)?)
}

/// The mount points `program` (a BSD `mount` with no arguments) prints.
/// It runs with an empty environment, so neither the locale nor `PATH`
/// changes what it prints or which program runs.
///
/// # Errors
/// The program cannot run, exits non-zero, or prints output the parser
/// refuses.
pub fn read_bsd_mount(program: &Path) -> io::Result<Vec<PathBuf>> {
    let out = Command::new(program)
        .env_clear()
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "{} exited with {}",
            program.display(),
            out.status
        )));
    }
    parse_bsd_mount(&out.stdout)
}

/// The mount point of the file system that holds `path`, from
/// `statfs(2)`'s `f_mntonname` (macOS).
///
/// # Errors
/// `statfs` fails, or the name is not UTF-8.
#[cfg(target_os = "macos")]
pub fn statfs_mount_point(path: &Path) -> io::Result<PathBuf> {
    let st = rustix::fs::statfs(path)?;
    let bytes: Vec<u8> = st
        .f_mntonname
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c.to_ne_bytes()[0])
        .collect();
    String::from_utf8(bytes)
        .map(PathBuf::from)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "f_mntonname is not UTF-8"))
}
