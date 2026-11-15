//! Building `GitCall`s for the clean pipeline, and reading their results
//! under the rule of design §6.2: a call passes only on exit status 0 and
//! the expected output; a non-zero exit, a stop at the time limit or a
//! child that could not run is `BROT103`. Lane C1.

use std::path::Path;

use crate::error::{BrotError, ErrorCode};
use crate::ports::{GitCall, GitClass, GitEnd, GitOutput, GitRunPort};

/// A call with no `GIT_DIR`, no `-c` options and no stdin.
#[must_use]
pub fn plain<'a>(cwd: &'a Path, class: GitClass, args: &'a [&'a str]) -> GitCall<'a> {
    GitCall {
        cwd,
        git_dir: None,
        config: &[],
        args,
        stdin: None,
        class,
    }
}

/// `git <args>`, for messages.
fn shown(call: &GitCall<'_>) -> String {
    let mut s = String::from("git");
    for (k, v) in call.config {
        s.push_str(" -c ");
        s.push_str(k);
        s.push('=');
        s.push_str(v);
    }
    for a in call.args {
        s.push(' ');
        s.push_str(a);
    }
    s
}

/// The first non-empty line of `bytes`, or `fallback`.
#[must_use]
pub fn first_line(bytes: &[u8], fallback: &str) -> String {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map_or_else(|| fallback.to_owned(), str::to_owned)
}

/// `BROT103` for a child that could not run.
#[must_use]
pub fn start_error(call: &GitCall<'_>, e: &std::io::Error) -> BrotError {
    BrotError::new(
        ErrorCode::ExternalTool,
        format!("{} in {}: {e}", shown(call), call.cwd.display()),
    )
}

/// `BROT103` for a call that did not exit 0: git's first line, or that it
/// was stopped at its time limit.
#[must_use]
pub fn failure(call: &GitCall<'_>, out: &GitOutput) -> BrotError {
    let what = match out.end {
        GitEnd::TimedOut => "did not finish within its time limit and was stopped".to_owned(),
        GitEnd::Exit(code) => format!("exited {code}: {}", first_line(&out.stderr, "no message")),
    };
    BrotError::new(
        ErrorCode::ExternalTool,
        format!("{} in {} {what}", shown(call), call.cwd.display()),
    )
}

/// Run `call`; `Ok` carries a child that exited, with any status.
///
/// # Errors
/// `BROT103` when the child could not run or was stopped at its limit.
pub fn finished(git: &dyn GitRunPort, call: &GitCall<'_>) -> Result<GitOutput, BrotError> {
    let out = git.run(call).map_err(|e| start_error(call, &e))?;
    if out.end == GitEnd::TimedOut {
        return Err(failure(call, &out));
    }
    Ok(out)
}

/// Run `call` and require exit 0; returns its stdout as text.
///
/// # Errors
/// `BROT103` for any other outcome.
pub fn stdout(git: &dyn GitRunPort, call: &GitCall<'_>) -> Result<String, BrotError> {
    let out = finished(git, call)?;
    if !out.success() {
        return Err(failure(call, &out));
    }
    String::from_utf8(out.stdout).map_err(|_| {
        BrotError::new(
            ErrorCode::ExternalTool,
            format!("{} printed output that is not UTF-8", shown(call)),
        )
    })
}

/// Run a read-only `git <args>` in `cwd` and require exit 0.
///
/// # Errors
/// `BROT103` for any other outcome.
pub fn read(git: &dyn GitRunPort, cwd: &Path, args: &[&str]) -> Result<String, BrotError> {
    stdout(git, &plain(cwd, GitClass::Read, args))
}

/// Whether `s` is a full object name (40 or 64 lowercase hex digits).
#[must_use]
pub fn is_object_name(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::FakeGitRun;

    /// P05-TS23: a call that exits non-zero with empty stdout is `BROT103`,
    /// never a pass.
    #[test]
    fn ts23_a_nonzero_exit_with_empty_stdout_is_brot103() {
        let g = FakeGitRun::new();
        g.on(
            &["rev-list", "HEAD"],
            GitOutput {
                end: GitEnd::Exit(128),
                stdout: Vec::new(),
                stderr: b"fatal: ambiguous argument 'HEAD'\n".to_vec(),
            },
        );
        let e = read(&g, Path::new("/r"), &["rev-list", "HEAD"]).unwrap_err();
        assert_eq!(e.code, ErrorCode::ExternalTool);
        assert!(
            e.message.contains("exited 128: fatal: ambiguous"),
            "{}",
            e.message
        );
    }

    /// P05-TS23: a `git` call that exceeds its time limit is `BROT103`.
    #[test]
    fn ts23_a_stopped_git_call_is_brot103() {
        let g = FakeGitRun::new();
        g.stall(&["status"]);
        let e = read(&g, Path::new("/r"), &["status"]).unwrap_err();
        assert_eq!(e.code, ErrorCode::ExternalTool);
        assert!(e.message.contains("time limit"), "{}", e.message);
    }

    #[test]
    fn a_child_that_cannot_start_is_brot103() {
        let g = FakeGitRun::new();
        g.fail_to_start();
        let e = read(&g, Path::new("/r"), &["status"]).unwrap_err();
        assert_eq!(e.code, ErrorCode::ExternalTool);
    }

    #[test]
    fn object_names() {
        assert!(is_object_name(&"a".repeat(40)));
        assert!(is_object_name(&"0".repeat(64)));
        assert!(!is_object_name(&"A".repeat(40)));
        assert!(!is_object_name("HEAD"));
        assert!(!is_object_name(&format!("-{}", "a".repeat(39))));
    }
}
