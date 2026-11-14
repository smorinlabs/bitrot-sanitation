//! Table output for cloud objects (design §11, §12): `object clean` and
//! the command lines of `object view`. A stored command is user text, so
//! control characters (other than the line ends) become `?` before they
//! reach the terminal, as in the `doctor` table.

use std::io::{self, Write};

use bitrot_sanitation_core::cloud::display_command;
use bitrot_sanitation_core::service::{CloudClean, ObjectDetail};

fn printable(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() && c != '\n' { '?' } else { c })
        .collect()
}

/// `object clean` for a cloud object: the command to run, then the
/// follow-up (the P06 deliverable).
pub(crate) fn clean_table(c: &CloudClean, out: &mut dyn Write) -> io::Result<()> {
    writeln!(
        out,
        "{} is a cloud resource; brot does not delete it. Run:",
        c.object.id
    )?;
    writeln!(out, "  {}", printable(&c.command).replace('\n', "?"))?;
    writeln!(out, "then: {}", c.then)
}

/// The `object view` lines for a cloud object's commands, if any.
pub(crate) fn detail_lines(d: &ObjectDetail, out: &mut dyn Write) -> io::Result<()> {
    let line = |argv: &[String]| printable(&display_command(argv)).replace('\n', "?");
    if let Some(argv) = &d.delete_command {
        writeln!(out, "  delete command: {}", line(argv))?;
    }
    if let Some(argv) = &d.check_command {
        let timeout = d
            .check_timeout_ms
            .map_or_else(|| "30s, the default".to_owned(), |ms| format!("{ms} ms"));
        writeln!(out, "  check command: {}  (timeout {timeout})", line(argv))?;
    }
    Ok(())
}
