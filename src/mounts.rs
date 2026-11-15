//! `SystemMounts`: the mount table (design §9.1 step 6c): `/proc/self/
//! mountinfo` on Linux, the `statfs` mount names on macOS (plan choice O6).
//! Lane A builds it; until then the table reads as unreadable, so every
//! recursive effect refuses with `BROT505`.

use std::io;
use std::path::PathBuf;

use bitrot_sanitation_core::ports::MountPort;

/// The system mount table.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemMounts;

impl MountPort for SystemMounts {
    fn mount_points(&self) -> io::Result<Vec<PathBuf>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the mount table is not built yet (P05)",
        ))
    }

    fn requires_mount_id(&self) -> bool {
        cfg!(target_os = "linux")
    }
}
