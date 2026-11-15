//! `MacTrash`: `trash` mode through the `trash` crate, macOS only (design
//! §9.5, FR-DEL-12; spike S7, choice O11).
//!
//! The method is `NSFileManager.trashItemAtURL`, not the crate's default
//! Finder method. The Finder method runs `osascript` to drive Finder, which
//! can ask the user for an Automation permission in a dialog; a session with
//! no terminal (an agent's shell) cannot answer it. `trashItemAtURL` needs no
//! extra permission and shows nothing. The crate resolves only the parent
//! directory of the path (`canonicalize_paths`), so a symlink goes to the
//! Trash as the link itself and its target stays (P05-TS19). On Linux there
//! is no Trash: `supported` is false and choosing `trash` is `BROT203`.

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

    #[cfg(target_os = "macos")]
    fn trash(&self, path: &Path) -> io::Result<()> {
        use trash::macos::{DeleteMethod, TrashContextExtMacos};
        let mut ctx = trash::TrashContext::default();
        ctx.set_delete_method(DeleteMethod::NsFileManager);
        ctx.delete(path)
            .map_err(|e| io::Error::other(e.to_string()))
    }

    #[cfg(not(target_os = "macos"))]
    fn trash(&self, _path: &Path) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "trash mode is supported on macOS only",
        ))
    }
}
