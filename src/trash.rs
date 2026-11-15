//! `MacTrash`: `trash` mode through the `trash` crate, macOS only (design
//! §9.5, FR-DEL-12). Lane B builds it (spike S7, choice O11).

use std::io;
use std::path::Path;

use bitrot_sanitation_core::ports::TrashPort;

/// The platform Trash.
#[derive(Debug, Default, Clone, Copy)]
pub struct MacTrash;

impl TrashPort for MacTrash {
    fn supported(&self) -> bool {
        cfg!(target_os = "macos")
    }

    fn trash(&self, _path: &Path) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "trash mode is not built yet (P05)",
        ))
    }
}
