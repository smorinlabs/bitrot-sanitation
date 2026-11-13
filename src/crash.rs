//! Best-effort crash records for unexpected failures (R67).
//!
//! One JSON line per crash: timestamp, version, commit, PID, code, and the
//! cause chain. Never argv, environment values, or config contents. Every
//! failure here is swallowed: a crash record never changes the exit status.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use bitrot_sanitation_core::ErrorCode;
use serde_json::json;

/// Append a crash record to `path`, creating it with mode 0600.
pub fn record(path: &Path, version: &str, commit: &str, causes: &[String]) {
    let _ = try_record(path, version, commit, causes);
}

fn try_record(path: &Path, version: &str, commit: &str, causes: &[String]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    let line = json!({
        "ts": jiff::Timestamp::now().to_string(),
        "version": version,
        "commit": commit,
        "pid": std::process::id(),
        "code": ErrorCode::Unexpected.as_str(),
        "causes": causes,
    });
    writeln!(file, "{line}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_one_private_line_and_never_fails() {
        let dir = std::env::temp_dir().join(format!("brot-crash-test-{}", std::process::id()));
        let path = dir.join("nested/crash.jsonl");
        record(&path, "0.1.0", "abc", &["boom".to_owned()]);
        let text = fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(value["code"], "BROT000");
        assert_eq!(value["causes"][0], "boom");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        // An unwritable location is swallowed, not a panic.
        record(Path::new("/dev/null/x/crash.jsonl"), "0.1.0", "abc", &[]);
        let _ = fs::remove_dir_all(dir);
    }
}
