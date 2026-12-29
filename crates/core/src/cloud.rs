//! Cloud commands (design §11; FR-CLOUD-3, 6, 7): the command-line form of
//! a delete or check command, its stored form, and what one check run
//! means. Pure: running a command is [`crate::ports::CommandPort`]'s job.

use std::time::Duration;

use serde_json::{Value, json};

use crate::error::{BrotError, ErrorCode};
use crate::model::ObjectCommands;
use crate::ports::{CommandExit, CommandRun};
use crate::types::Existence;

/// A check command's timeout when none was set (FR-CLOUD-7c).
pub const DEFAULT_CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// The longest timeout `--check-timeout` accepts.
pub const MAX_CHECK_TIMEOUT: Duration = Duration::from_secs(600);

fn usage(message: String) -> BrotError {
    BrotError::new(ErrorCode::Usage, message)
}

/// Parse a command flag's value: a JSON array of strings, the argument
/// vector itself (design §12.1a). A shell string is never accepted, so
/// nothing is split, quoted, or expanded.
///
/// # Errors
/// `BROT201` for anything but a non-empty array of strings whose first
/// element (the program) is not blank, or for a NUL byte, which no
/// argument can carry.
pub fn parse_argv(flag: &str, text: &str) -> Result<Vec<String>, BrotError> {
    let example = if flag == "--callback" {
        r#"'["/usr/bin/printf","done"]'"#
    } else if flag == "--check-command" {
        // Never a raw provider call: most exit 1 for an expired login too,
        // and 1 means gone (design §11).
        r#"'["/Users/you/bin/check-api-gone"]' (a script that exits 1 only when the resource is confirmed absent)"#
    } else {
        r#"'["gcloud","run","services","delete","api","--project","my-proj","--region","us-central1"]'"#
    };
    let bad = |why: &str| {
        usage(format!("{flag}: {why}")).with_hint(format!(
            "give the argument vector as a JSON array of strings, for example {flag} {example}"
        ))
    };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(text) else {
        return Err(bad(
            "not a JSON array of strings (a shell command line is not accepted)",
        ));
    };
    let argv = items
        .into_iter()
        .map(|v| match v {
            Value::String(s) => Ok(s),
            _ => Err(bad("every element must be a string")),
        })
        .collect::<Result<Vec<String>, BrotError>>()?;
    match argv.first() {
        None => return Err(bad("the array is empty")),
        Some(program) if program.trim().is_empty() => {
            return Err(bad("the program (the first element) is empty"));
        }
        Some(_) => {}
    }
    if argv.iter().any(|a| a.contains('\0')) {
        return Err(bad("an argument contains a NUL byte"));
    }
    Ok(argv)
}

/// Parse `--check-timeout`: a duration such as `30s` or `2m`, more than
/// zero and at most [`MAX_CHECK_TIMEOUT`]. Returns milliseconds, the
/// stored form.
///
/// # Errors
/// `BROT201` for anything else.
pub fn parse_timeout(text: &str) -> Result<i64, BrotError> {
    let bad = || {
        usage(format!(
            "--check-timeout: '{text}' is not a duration between 1ms and 10m (for example 30s)"
        ))
    };
    let span: jiff::Span = text.trim().parse().map_err(|_| bad())?;
    let d = span
        .to_duration(jiff::SpanRelativeTo::days_are_24_hours())
        .map_err(|_| bad())?;
    let ms = d.as_millis();
    let max = i128::try_from(MAX_CHECK_TIMEOUT.as_millis()).unwrap_or(i128::MAX);
    if ms <= 0 || ms > max {
        return Err(bad());
    }
    i64::try_from(ms).map_err(|_| bad())
}

/// The stored argv JSON text, parsed; `None` when it is not a valid
/// argument vector.
#[must_use]
pub fn stored_argv(text: &str) -> Option<Vec<String>> {
    parse_argv("stored", text).ok()
}

/// The stored form of an argument vector.
#[must_use]
pub fn argv_json(argv: &[String]) -> String {
    Value::from(argv.to_vec()).to_string()
}

/// Whether `c` may not appear in a paste line: anything outside printable
/// ASCII (0x20 to 0x7E). An allow-list, so no control, invisible,
/// direction-changing or locale-dependent character reaches a shell or a
/// terminal through a printed command (P06 review F1, round 2).
#[must_use]
pub fn unshowable(c: char) -> bool {
    !(' '..='~').contains(&c)
}

/// One argument for a POSIX-like shell line: left bare only when it is
/// non-empty and made of `A-Z a-z 0-9 _ @ % + : , . / -` alone, which no
/// shell (sh, bash, zsh, history expansion included) expands; otherwise
/// single-quoted, an embedded `'` written `'\''`.
fn quote(arg: &str) -> String {
    let bare = |c: char| c.is_ascii_alphanumeric() || "_@%+:,./-".contains(c);
    if !arg.is_empty() && arg.chars().all(bare) {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

/// Why a paste line is not printed: [`display_command`] withholds it.
pub const WITHHELD: &str = "cannot be shown on one line: an argument holds a character outside \
     printable ASCII";

/// An argument vector as one line a person can paste into a shell and
/// that runs exactly that vector (FR-CLOUD-3). `None` when an argument
/// holds a character outside printable ASCII ([`unshowable`]):
/// then no line is printed and the caller points to `-o json`, whose
/// `delete_command` array is exact.
#[must_use]
pub fn display_command(argv: &[String]) -> Option<String> {
    if argv.iter().any(|a| a.chars().any(unshowable)) {
        return None;
    }
    Some(argv.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" "))
}

/// Why `argv` may not be a check command's program, if it may not: the
/// program must be an absolute path, so neither the caller's working
/// directory nor its `PATH` decides what runs (P06 review F2).
#[must_use]
pub fn program_refusal(argv: &[String]) -> Option<String> {
    let program = argv.first().map_or("", String::as_str);
    (!program.starts_with('/'))
        .then(|| format!("the check command's program '{program}' is not an absolute path"))
}

/// `BROT201` unless `argv`'s program is an absolute path
/// ([`program_refusal`]).
///
/// # Errors
/// `BROT201`, with a hint that shows how to find one.
pub fn require_absolute_program(argv: &[String]) -> Result<(), BrotError> {
    match program_refusal(argv) {
        None => Ok(()),
        Some(why) => Err(usage(format!("--check-command: {why}")).with_hint(
            "give the full path of a script you wrote, for example \
             '[\"/Users/you/bin/check-api-gone\"]'; 'command -v <name>' prints the full \
             path of a program on PATH",
        )),
    }
}

/// A check command ready to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckCommand {
    /// The argument vector.
    pub argv: Vec<String>,
    /// When it is killed.
    pub timeout: Duration,
}

impl CheckCommand {
    /// The object's check command: `None` when it has none, `Some(Err)`
    /// when the stored text is not an argument vector.
    #[must_use]
    pub fn from_stored(c: &ObjectCommands) -> Option<Result<Self, String>> {
        let text = c.check_command.as_deref()?;
        let Some(argv) = stored_argv(text) else {
            return Some(Err(
                "the stored check command is not an argument vector".to_owned()
            ));
        };
        let timeout = c
            .check_timeout_ms
            .and_then(|ms| u64::try_from(ms).ok())
            .filter(|ms| *ms > 0)
            .map_or(DEFAULT_CHECK_TIMEOUT, Duration::from_millis);
        Some(Ok(Self { argv, timeout }))
    }
}

/// What one run says (FR-CLOUD-6): exit 0 means the resource exists, exit
/// 1 that it is gone, and anything else, or a timeout, is unknown. Only
/// the exit status is read; the output is never interpreted (FR-CLOUD-7e).
#[must_use]
pub fn existence(run: &CommandRun, timeout: Duration) -> Existence {
    match &run.exit {
        CommandExit::Code(0) => Existence::Exists,
        CommandExit::Code(1) => Existence::Gone,
        CommandExit::Code(n) => Existence::Unknown(format!(
            "the check command exited {n} (only 0, exists, and 1, gone, are answers)"
        )),
        CommandExit::Signal(Some(n)) => {
            Existence::Unknown(format!("the check command was ended by signal {n}"))
        }
        CommandExit::Signal(None) => {
            Existence::Unknown("the check command was ended by a signal".to_owned())
        }
        CommandExit::TimedOut => Existence::Unknown(format!(
            "the check command timed out after {} ms and was killed",
            timeout.as_millis()
        )),
        CommandExit::Interrupted => {
            Existence::Unknown("the check command was interrupted".to_owned())
        }
        CommandExit::Cancelled => {
            Existence::Unknown("the check command was not started: interrupted".to_owned())
        }
        CommandExit::NotStarted(why) => {
            Existence::Unknown(format!("the check command could not start: {why}"))
        }
        CommandExit::Refused(why) => Existence::Unknown(format!("{why}, so it was not run")),
        CommandExit::KillFailed(why) => {
            Existence::Unknown(format!("the check command timed out and {why}"))
        }
    }
}

/// The `check-run` action's detail (FR-CLOUD-7f): the argument vector, how
/// it ended (`exit` is the status, or `"timeout"`, `"signal"`,
/// `"interrupted"`, `"not-started"`), how long it ran, what that means, why
/// it ran, the bounded output, the working directory and the program as
/// resolved (`null` when the run never started).
#[must_use]
pub fn run_detail(argv: &[String], run: &CommandRun, found: &Existence, purpose: &str) -> Value {
    let mut detail = command_detail(argv, run, purpose);
    detail["result"] = json!(match found {
        Existence::Exists => "exists",
        Existence::Gone => "gone",
        Existence::Unknown(_) => "unknown",
    });
    detail
}

/// Shared command receipt without interpreting a callback as a cloud check.
pub(crate) fn command_detail(argv: &[String], run: &CommandRun, purpose: &str) -> Value {
    let (exit, error) = match &run.exit {
        CommandExit::Code(n) => (json!(n), None),
        CommandExit::Signal(n) => (json!("signal"), n.map(|n| format!("signal {n}"))),
        CommandExit::TimedOut => (json!("timeout"), None),
        CommandExit::Interrupted => (json!("interrupted"), None),
        CommandExit::Cancelled => (json!("cancelled"), None),
        CommandExit::NotStarted(why) => (json!("not-started"), Some(why.clone())),
        CommandExit::Refused(why) => (json!("refused"), Some(why.clone())),
        CommandExit::KillFailed(why) => (json!("kill-failed"), Some(why.clone())),
    };
    let mut detail = json!({
        "argv": argv,
        "exit": exit,
        "duration_ms": u64::try_from(run.duration.as_millis()).unwrap_or(u64::MAX),
        "purpose": purpose,
        "stdout": run.stdout,
        "stderr": run.stderr,
        "output_truncated": run.truncated,
        "cwd": run.cwd,
        "program": run.program,
    });
    if let (Some(e), Some(map)) = (error, detail.as_object_mut()) {
        map.insert("error".to_owned(), json!(e));
    }
    detail
}

/// A change to an object's commands, as `object register` and `object
/// update` take it. `None` leaves a field as stored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandsUpdate {
    /// `--delete-command`.
    pub delete_command: Option<Vec<String>>,
    /// `--check-command`: only a `human` caller may give it (FR-CLOUD-7a).
    pub check_command: Option<Vec<String>>,
    /// `--check-timeout`, in milliseconds: also `human` only.
    pub check_timeout_ms: Option<i64>,
}

impl CommandsUpdate {
    /// Whether it changes nothing.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.delete_command.is_none()
            && self.check_command.is_none()
            && self.check_timeout_ms.is_none()
    }

    /// Whether it sets or changes the check command or its timeout.
    #[must_use]
    pub const fn touches_check(&self) -> bool {
        self.check_command.is_some() || self.check_timeout_ms.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(exit: CommandExit) -> CommandRun {
        CommandRun {
            exit,
            duration: Duration::from_millis(12),
            stdout: "out".to_owned(),
            stderr: String::new(),
            truncated: false,
            cwd: None,
            program: None,
        }
    }

    #[test]
    fn argv_is_a_json_array_never_a_shell_string() {
        assert_eq!(
            parse_argv("--check-command", r#"["/opt/bin/check-api-gone","a b;c"]"#).unwrap(),
            vec!["/opt/bin/check-api-gone", "a b;c"]
        );
        for bad in [
            "/opt/bin/check-api-gone api",
            "[]",
            r#"[""]"#,
            r#"["  "]"#,
            r#"["x", 1]"#,
            r#"{"argv":["x"]}"#,
            "[\"x\", \"a\\u0000b\"]",
        ] {
            let e = parse_argv("--check-command", bad).unwrap_err();
            assert_eq!(e.code, ErrorCode::Usage, "{bad}");
        }
    }

    /// Review F18: each flag's hint shows its own kind of command, and the
    /// check-command hint is never a raw provider call.
    #[test]
    fn each_hint_shows_its_own_kind_of_command() {
        let d = parse_argv("--delete-command", "x").unwrap_err();
        assert!(d.hint.as_deref().unwrap().contains("\"delete\""), "{d:?}");
        let c = parse_argv("--check-command", "x").unwrap_err();
        let hint = c.hint.unwrap();
        assert!(
            hint.contains("check-api-gone") && !hint.contains("gcloud"),
            "{hint}"
        );
    }

    #[test]
    fn timeouts_parse_to_milliseconds_within_bounds() {
        assert_eq!(parse_timeout("30s").unwrap(), 30_000);
        assert_eq!(parse_timeout("2m").unwrap(), 120_000);
        assert_eq!(parse_timeout("250ms").unwrap(), 250);
        for bad in ["0s", "-1s", "11m", "soon", ""] {
            assert!(parse_timeout(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn exit_codes_map_to_exists_gone_and_unknown() {
        let t = DEFAULT_CHECK_TIMEOUT;
        assert_eq!(existence(&run(CommandExit::Code(0)), t), Existence::Exists);
        assert_eq!(existence(&run(CommandExit::Code(1)), t), Existence::Gone);
        for other in [
            CommandExit::Code(2),
            CommandExit::Code(-1),
            CommandExit::Signal(Some(9)),
            CommandExit::TimedOut,
            CommandExit::Interrupted,
            CommandExit::NotStarted("no such file".to_owned()),
        ] {
            assert!(
                matches!(existence(&run(other.clone()), t), Existence::Unknown(_)),
                "{other:?}"
            );
        }
    }

    #[test]
    fn the_stored_timeout_defaults_to_thirty_seconds() {
        let mut c = ObjectCommands {
            check_command: Some(r#"["true"]"#.to_owned()),
            ..ObjectCommands::default()
        };
        let check = CheckCommand::from_stored(&c).unwrap().unwrap();
        assert_eq!(check.timeout, Duration::from_secs(30));
        c.check_timeout_ms = Some(1500);
        let check = CheckCommand::from_stored(&c).unwrap().unwrap();
        assert_eq!(check.timeout, Duration::from_millis(1500));
        c.check_command = Some("true".to_owned());
        assert!(CheckCommand::from_stored(&c).unwrap().is_err());
        assert!(CheckCommand::from_stored(&ObjectCommands::default()).is_none());
    }

    #[test]
    fn a_run_is_logged_with_its_status_duration_and_output() {
        let argv = vec!["check".to_owned(), "x".to_owned()];
        let d = run_detail(
            &argv,
            &run(CommandExit::Code(1)),
            &Existence::Gone,
            "mark-cleaned",
        );
        assert_eq!(d["argv"], json!(["check", "x"]));
        assert_eq!(d["exit"], 1);
        assert_eq!(d["duration_ms"], 12);
        assert_eq!(d["result"], "gone");
        assert_eq!(d["stdout"], "out");
        let t = run_detail(
            &argv,
            &run(CommandExit::TimedOut),
            &Existence::Unknown(String::new()),
            "doctor",
        );
        assert_eq!(t["exit"], "timeout");
        assert_eq!(t["result"], "unknown");
    }

    #[test]
    fn a_command_displays_as_one_pasteable_line() {
        let argv: Vec<String> = [
            "gcloud",
            "run",
            "services",
            "delete",
            "api",
            "--project",
            "my proj",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(
            display_command(&argv).as_deref(),
            Some("gcloud run services delete api --project 'my proj'")
        );
        let odd: Vec<String> = ["x", "", "it's", "svc{a,b}", "!!", "~", "=ls"]
            .map(str::to_owned)
            .to_vec();
        assert_eq!(
            display_command(&odd).as_deref(),
            Some(r"x '' 'it'\''s' 'svc{a,b}' '!!' '~' '=ls'")
        );
        for bad in [
            "a\nb",
            "a\tb",
            "a\u{202e}b",
            "a\u{feff}b",
            "a\u{2069}b",
            "é",
            "a\u{ad}b",
            "a\u{3164}b",
            "a\u{e0041}b",
            "a\u{7f}b",
        ] {
            assert_eq!(
                display_command(&["x".to_owned(), bad.to_owned()]),
                None,
                "{bad:?}"
            );
        }
        assert_eq!(stored_argv(&argv_json(&argv)), Some(argv));
    }
}
