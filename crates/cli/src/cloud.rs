//! Table output for cloud objects (design §11, §12): the command lines of
//! `object view` (`object clean` prints through the clean pipeline's plan,
//! `crate::clean`). Every line goes through the shared
//! row writer, which replaces control characters. A command line is
//! printed only when it runs exactly the stored argument vector
//! ([`display_command`]); otherwise the output says so and points to
//! `-o json`.

use std::io::{self, Write};

use bitrot_sanitation_core::cloud::display_command;
use bitrot_sanitation_core::service::ObjectDetail;

use crate::render::row;

/// Why no line is printed for a command.
const UNSHOWABLE: &str =
    "cannot be shown on one line (an argument holds a character outside printable ASCII)";

/// The `object view` lines for a cloud object's commands, if any.
pub(crate) fn detail_lines(d: &ObjectDetail, out: &mut dyn Write) -> io::Result<()> {
    let id = d.summary.id;
    let line = |argv: &[String]| {
        display_command(argv)
            .unwrap_or_else(|| format!("({UNSHOWABLE}; see 'brot object view {id} -o json')"))
    };
    if let Some(argv) = &d.delete_command {
        row!(out, "  delete command: {}", line(argv))?;
    }
    if let Some(argv) = &d.check_command {
        let timeout = d
            .check_timeout_ms
            .map_or_else(|| "30s, the default".to_owned(), |ms| format!("{ms} ms"));
        row!(out, "  check command: {}  (timeout {timeout})", line(argv))?;
    }
    Ok(())
}
