//! `brot` front end: the `clap` grammar, rendering, and error envelopes.
//!
//! Output goes only to the writers the caller passes in; the process
//! boundary (signals, exit status, crash sink) lives in the facade's `main`.
#![deny(clippy::print_stdout, clippy::print_stderr)]

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;

use bitrot_sanitation_core::{BrotError, ErrorCode};
use clap::{ArgAction, Args, CommandFactory, Parser, ValueEnum};
use serde::Serialize;

/// Build facts compiled into the binary by the facade's `build.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BuildInfo {
    /// Package version (semver).
    pub version: &'static str,
    /// Git commit the binary was built from, or `unknown`.
    pub commit: &'static str,
    /// Build time, RFC 3339 UTC.
    pub built: &'static str,
}

/// Output formats (design §12.1; R7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum OutputFormat {
    /// Human-readable text.
    #[default]
    Table,
    /// One JSON document.
    Json,
    /// One JSON object per line.
    Jsonl,
    /// Identifiers only, one per line.
    Name,
}

impl OutputFormat {
    /// Whether this format is meant for programs rather than people.
    #[must_use]
    pub const fn is_machine(self) -> bool {
        !matches!(self, OutputFormat::Table)
    }
}

/// The top-level grammar.
#[derive(Debug, Parser)]
#[command(
    name = "brot",
    version,
    disable_version_flag = true,
    about = "Track what coding agents create on this machine, and clean it up safely.",
    long_about = None
)]
pub struct Cli {
    /// Flags accepted by every command.
    #[command(flatten)]
    pub global: GlobalArgs,
}

/// Global flags (design §12.1; R4.1, R4.4, R4.5).
#[derive(Debug, Args)]
pub struct GlobalArgs {
    /// Print version (`-o json` for version, commit, and build time)
    #[arg(short = 'V', long, global = true)]
    pub version: bool,

    /// More diagnostic output on stderr (repeatable)
    #[arg(short, long, global = true, action = ArgAction::Count, conflicts_with = "quiet")]
    pub verbose: u8,

    /// Only errors on stderr
    #[arg(short, long, global = true)]
    pub quiet: bool,

    /// Full diagnostic output on stderr
    #[arg(long, global = true)]
    pub debug: bool,

    /// Use this config file in place of the user config
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        env = "BROT_CONFIG",
        hide_env_values = true
    )]
    pub config: Option<PathBuf>,

    /// Output format
    #[arg(
        short,
        long,
        global = true,
        value_enum,
        default_value_t = OutputFormat::Table,
        env = "BROT_OUTPUT",
        hide_env_values = true
    )]
    pub output: OutputFormat,

    /// Shorthand for `--output json`
    #[arg(long, global = true)]
    pub json: bool,

    /// Never prompt; fail where consent would be needed
    #[arg(long, global = true)]
    pub no_input: bool,

    /// Act as this brot session
    #[arg(
        long,
        global = true,
        value_name = "ID",
        env = "BROT_SESSION",
        hide_env_values = true
    )]
    pub session: Option<String>,

    /// Record this action as a human's, not an agent's
    #[arg(long, global = true)]
    pub as_human: bool,

    /// Record the user this action is on behalf of
    #[arg(long, global = true, value_name = "USER")]
    pub on_behalf_of: Option<String>,
}

impl GlobalArgs {
    /// The effective output format (`--json` wins over `--output`).
    #[must_use]
    pub const fn format(&self) -> OutputFormat {
        if self.json {
            OutputFormat::Json
        } else {
            self.output
        }
    }
}

/// Why `run` did not complete normally.
#[derive(Debug)]
pub enum CliError {
    /// A classified failure, to be rendered in `format`.
    Failure {
        /// The failure.
        error: BrotError,
        /// The format the envelope should use.
        format: OutputFormat,
    },
    /// Writing the result stream failed.
    Stdout(io::Error),
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CliError::Failure { error, .. } => write!(f, "{}: {}", error.code, error.message),
            CliError::Stdout(e) => write!(f, "writing output: {e}"),
        }
    }
}

impl std::error::Error for CliError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CliError::Failure { error, .. } => Some(error),
            CliError::Stdout(e) => Some(e),
        }
    }
}

/// Parse `args` and run the command, writing results to `out`.
///
/// # Errors
/// A [`CliError::Failure`] for any classified failure, or
/// [`CliError::Stdout`] if writing results fails.
pub fn run<I, T>(args: I, info: &BuildInfo, out: &mut dyn Write) -> Result<(), CliError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let cli = match Cli::try_parse_from(&args) {
        Ok(cli) => cli,
        Err(e) if e.kind() == clap::error::ErrorKind::DisplayHelp => {
            return write!(out, "{}", e.render()).map_err(CliError::Stdout);
        }
        Err(e) => {
            return Err(CliError::Failure {
                error: usage_error(&e),
                format: prescan_format(&args),
            });
        }
    };

    if cli.global.version {
        return print_version(info, cli.global.format(), out).map_err(CliError::Stdout);
    }

    // No command given: help on stdout, exit 0 (R7.9).
    write!(out, "{}", Cli::command().render_help()).map_err(CliError::Stdout)
}

fn print_version(info: &BuildInfo, format: OutputFormat, out: &mut dyn Write) -> io::Result<()> {
    match format {
        OutputFormat::Table => writeln!(out, "brot {}", info.version),
        OutputFormat::Name => writeln!(out, "{}", info.version),
        OutputFormat::Json | OutputFormat::Jsonl => {
            serde_json::to_writer(&mut *out, info).map_err(io::Error::other)?;
            writeln!(out)
        }
    }
}

fn usage_error(e: &clap::Error) -> BrotError {
    let rendered = e.render().to_string();
    let first = rendered.lines().next().unwrap_or("invalid arguments");
    let message = first
        .strip_prefix("error: ")
        .unwrap_or(first)
        .trim()
        .to_owned();
    BrotError::new(ErrorCode::Usage, message).with_hint("run 'brot --help'")
}

/// Best-effort format detection for errors raised before parsing succeeds.
fn prescan_format(args: &[OsString]) -> OutputFormat {
    let mut format = std::env::var("BROT_OUTPUT")
        .ok()
        .and_then(|v| OutputFormat::from_str(&v, true).ok())
        .unwrap_or_default();
    let mut iter = args.iter().skip(1).filter_map(|a| a.to_str());
    while let Some(arg) = iter.next() {
        let value = match arg {
            "--json" => return OutputFormat::Json,
            "-o" | "--output" => iter.next(),
            _ => arg
                .strip_prefix("--output=")
                .or_else(|| arg.strip_prefix("-o")),
        };
        if let Some(f) = value.and_then(|v| OutputFormat::from_str(v, true).ok()) {
            format = f;
        }
    }
    format
}

#[derive(Serialize)]
struct Envelope<'a> {
    error: EnvelopeBody<'a>,
}

#[derive(Serialize)]
struct EnvelopeBody<'a> {
    code: &'static str,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'a str>,
}

/// Render a failure to `err`: the R7.8 JSON envelope for machine formats,
/// `error[CODE]: message` plus an optional `hint:` line otherwise.
///
/// # Errors
/// Any error from writing to `err`.
pub fn render_failure(
    error: &BrotError,
    format: OutputFormat,
    err: &mut dyn Write,
) -> io::Result<()> {
    if format.is_machine() {
        let envelope = Envelope {
            error: EnvelopeBody {
                code: error.code.as_str(),
                message: &error.message,
                hint: error.hint.as_deref(),
            },
        };
        serde_json::to_writer(&mut *err, &envelope).map_err(io::Error::other)?;
        writeln!(err)
    } else {
        writeln!(err, "error[{}]: {}", error.code, error.message)?;
        if let Some(hint) = &error.hint {
            writeln!(err, "hint: {hint}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: BuildInfo = BuildInfo {
        version: "0.1.0",
        commit: "abc1234",
        built: "2026-11-13T00:00:00Z",
    };

    fn run_str(args: &[&str]) -> (Result<(), CliError>, String) {
        let mut out = Vec::new();
        let result = run(args.iter().copied(), &INFO, &mut out);
        (result, String::from_utf8(out).unwrap())
    }

    #[test]
    fn grammar_is_consistent() {
        Cli::command().debug_assert();
    }

    /// P01-TS03: top-level help snapshot (R33).
    #[test]
    fn top_level_help_snapshot() {
        insta::assert_snapshot!(Cli::command().term_width(100).render_help().to_string());
    }

    #[test]
    fn version_table_and_json() {
        assert_eq!(run_str(&["brot", "-V"]).1, "brot 0.1.0\n");
        assert_eq!(run_str(&["brot", "--version"]).1, "brot 0.1.0\n");
        let (_, json) = run_str(&["brot", "--version", "-o", "json"]);
        assert_eq!(
            json,
            "{\"version\":\"0.1.0\",\"commit\":\"abc1234\",\"built\":\"2026-11-13T00:00:00Z\"}\n"
        );
    }

    #[test]
    fn unknown_argument_is_usage_error_in_requested_format() {
        let (result, out) = run_str(&["brot", "nope", "--json"]);
        assert!(out.is_empty());
        match result {
            Err(CliError::Failure { error, format }) => {
                assert_eq!(error.code, ErrorCode::Usage);
                assert_eq!(format, OutputFormat::Json);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn prescan_reads_every_spelling() {
        let p = |a: &[&str]| prescan_format(&a.iter().map(OsString::from).collect::<Vec<_>>());
        assert_eq!(p(&["brot", "-o", "jsonl"]), OutputFormat::Jsonl);
        assert_eq!(p(&["brot", "-oname"]), OutputFormat::Name);
        assert_eq!(p(&["brot", "--output=json"]), OutputFormat::Json);
        assert_eq!(p(&["brot", "--json", "-o", "table"]), OutputFormat::Json);
    }

    #[test]
    fn envelope_omits_absent_hint() {
        let mut buf = Vec::new();
        render_failure(
            &BrotError::new(ErrorCode::NotFound, "no such object"),
            OutputFormat::Json,
            &mut buf,
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            "{\"error\":{\"code\":\"BROT301\",\"message\":\"no such object\"}}\n"
        );
    }
}
