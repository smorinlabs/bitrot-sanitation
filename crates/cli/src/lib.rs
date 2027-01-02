//! `brot` front end: the `clap` grammar, rendering, and error envelopes.
//!
//! Output goes only to the writers the caller passes in; the process
//! boundary (signals, exit status, crash sink) lives in the facade's `main`.
#![deny(clippy::print_stdout, clippy::print_stderr)]

mod check;
mod clean;
mod cloud;
pub mod commands;
mod config;
mod db;
mod doctor;
mod handoff;
mod maintain;
mod quarantine;
mod reconcile;
pub mod render;
mod rule;
mod session;
mod skill;
mod status_sweep;
mod watch;

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

use bitrot_sanitation_core::config::Config;
use bitrot_sanitation_core::context::{self, ContextInputs};
use bitrot_sanitation_core::ports::{Clock, ForgePort, FsPort, GitPort, LivenessPort, Ports};
use bitrot_sanitation_core::service::{HostFacts, Services, origin_from_argv};
use bitrot_sanitation_core::store::Store;
use bitrot_sanitation_core::types::TypeRegistry;
use bitrot_sanitation_core::{BrotError, ErrorCode};
use clap::error::{ContextKind, ContextValue};
use clap::parser::ValueSource;
use clap::{ArgAction, Args, CommandFactory, FromArgMatches, Parser, ValueEnum};
use serde::Serialize;

use crate::commands::{Call, Command};

/// Machine-readable feature capabilities advertised by `brot --version -o json`
/// (design §12.1, §15; T4 `DEP-08`, `DS-03`; ADR-0001 §3.2 `#6`). Single source
/// of truth in [`bitrot_sanitation_core::skill::BUILTIN_CAPABILITIES`].
pub const CAPABILITIES: &[&str] = bitrot_sanitation_core::skill::BUILTIN_CAPABILITIES;

/// Build facts compiled into the binary by the facade's `build.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BuildInfo {
    /// Package version (semver).
    pub version: &'static str,
    /// Git commit the binary was built from, or `unknown`.
    pub commit: &'static str,
    /// Build time, RFC 3339 UTC.
    pub built: &'static str,
    /// Database schema version (`PRAGMA user_version`) this binary supports.
    pub schema_version: usize,
    /// Machine-readable feature capabilities supported by this binary.
    pub capabilities: &'static [&'static str],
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

    /// The command to run.
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// A log level chosen by the `-q`/`-v`/`--debug` ladder (design §14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    /// `-q`.
    Error,
    /// The default.
    Warn,
    /// `-v`.
    Info,
    /// `-vv`.
    Debug,
    /// `-vvv` or `--debug`.
    Trace,
}

/// What the calling process's environment says (design §10.2), gathered by
/// the facade so this crate reads no environment for context.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallEnv {
    /// `BROT_SESSION`.
    pub brot_session: Option<String>,
    /// The sessions that may be calling, from
    /// [`bitrot_sanitation_core::session_env::calling_sessions`].
    pub harness_env: Vec<bitrot_sanitation_core::context::HarnessEnvEntry>,
    /// Whether stdin is a terminal.
    pub stdin_tty: bool,
    /// Whether stderr is a terminal (used by `delete.auto-purge = "notify"`, P29).
    pub stderr_tty: bool,
    /// Whether stdout supports color for human clean results.
    pub clean_color: bool,
    /// Terminal columns available to clean results, absent for a pipe.
    pub clean_columns: Option<usize>,
    /// Terminal columns available to the clean prompt on stderr.
    pub prompt_columns: Option<usize>,
    /// The working directory; `None` when it cannot be read (for
    /// example, it was deleted). Only resolving a relative path then fails,
    /// with `BROT101`.
    pub cwd: Option<PathBuf>,
    /// `BROT_CONFIG`, when set and not empty: the `--config` default. Read
    /// here rather than by clap, so an empty value means unset.
    pub brot_config: Option<PathBuf>,
}

impl CallEnv {
    /// Set or clear a compiled harness's ambient session ID in canonical
    /// [`bitrot_sanitation_core::harness_spec::HARNESS_SPECS`] precedence order.
    pub fn set_harness_session(
        &mut self,
        harness: bitrot_sanitation_core::model::Harness,
        session_id: Option<&str>,
    ) {
        let Some(spec) = bitrot_sanitation_core::harness_spec::find_spec(harness) else {
            return;
        };
        self.harness_env
            .retain(|entry| entry.env_var != spec.session_env_var);
        if let Some(id) = session_id.filter(|s| !s.is_empty()) {
            self.harness_env
                .push(bitrot_sanitation_core::context::HarnessEnvEntry {
                    harness: bitrot_sanitation_core::model::HarnessSlug::from(harness),
                    env_var: spec.session_env_var,
                    session_id: id.to_owned(),
                });
            self.harness_env.sort_by_key(|entry| {
                bitrot_sanitation_core::harness_spec::HARNESS_SPECS
                    .iter()
                    .position(|s| s.session_env_var == entry.env_var)
                    .unwrap_or(usize::MAX)
            });
        }
    }
}

/// Loads the effective configuration (design §13): the `--config` /
/// `BROT_CONFIG` file, if given, and the working directory (`None` when it
/// cannot be read: then no project file is read).
pub type ConfigLoader =
    dyn Fn(Option<&std::path::Path>, Option<&std::path::Path>) -> Result<Config, BrotError>;

/// Opportunistically spawns the detached background auto-purge child (P29),
/// given the explicit `--config` / `BROT_CONFIG` path if any.
pub type AutoPurgeSpawner = dyn Fn(Option<&std::path::Path>);

/// Opportunistically spawns the detached background reconcile child,
/// given the explicit `--config` / `BROT_CONFIG` path if any.
pub type AutoReconcileSpawner = dyn Fn(Option<&std::path::Path>);

/// What the report-only `doctor` open finds (design §4). That open never
/// creates, converts, or migrates the database.
pub enum UnmigratedStore {
    /// The schema is at this binary's version.
    Current(Arc<dyn Store>),
    /// The schema is behind, at this version.
    Behind(i64),
    /// There is no database file.
    Missing,
}

/// Where the database is, for `doctor` (design §3.1, §4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseFacts {
    /// The database file.
    pub path: String,
    /// The filesystem type it sits on, when it could be told.
    pub filesystem: Option<String>,
    /// The schema version this binary migrates to.
    pub latest: i64,
}

/// Everything `run` needs from the composition root (design §1.3).
pub struct Runtime<'a> {
    /// Build facts.
    pub info: &'a BuildInfo,
    /// Calling environment.
    pub env: &'a CallEnv,
    /// Object types.
    pub types: &'a TypeRegistry,
    /// Filesystem port.
    pub fs: &'a dyn FsPort,
    /// Git port.
    pub git: &'a dyn GitPort,
    /// Clock.
    pub clock: &'a dyn Clock,
    /// Machine facts.
    pub host: &'a HostFacts,
    /// Opens the store; called only by commands that need it.
    pub open_store: &'a dyn Fn() -> Result<Arc<dyn Store>, BrotError>,
    /// Installs logging at the chosen level (`None`: no flag given).
    pub init_logging: &'a dyn Fn(Option<LogLevel>),
    /// Forge port (network); only evaluating commands use it.
    pub forge: &'a dyn ForgePort,
    /// Runs check commands (design §11); `None` where none may run (the
    /// session-start refresh child). Only `blocker evaluate`, `doctor
    /// --fix` and `object mark-cleaned` are handed it (FR-CLOUD-6).
    pub command: Option<&'a dyn bitrot_sanitation_core::ports::CommandPort>,
    /// Explicit one-shot runner. Never part of the hook ports.
    pub watch_host: Option<&'a dyn bitrot_sanitation_core::service::watch::WatchHost>,
    /// Writes one warning line to stderr (the library owns no stream).
    pub warn: &'a dyn Fn(&str),
    /// Writes one concise notice line to stderr without a `warning:` prefix (P29).
    /// `None` disables `notify` evaluation (for example in background child processes).
    pub notice: Option<&'a dyn Fn(&str)>,
    /// Opportunistically spawns the detached background auto-purge child (P29),
    /// given the explicit `--config`/`BROT_CONFIG` path if any.
    /// `None` disables background auto-purge evaluation.
    pub spawn_auto_purge: Option<&'a AutoPurgeSpawner>,
    /// Opportunistically spawns the detached background reconcile child,
    /// given the explicit `--config`/`BROT_CONFIG` path if any.
    /// `None` disables background reconcile evaluation.
    pub spawn_auto_reconcile: Option<&'a AutoReconcileSpawner>,
    /// Loads the effective configuration (design §13) from the
    /// `--config` / `BROT_CONFIG` file, if given, and the working directory.
    pub load_config: &'a ConfigLoader,
    /// Export and import files (`db`).
    pub dump_files: &'a dyn bitrot_sanitation_core::ports::DumpFiles,
    /// Session liveness facts (design §10.4).
    pub liveness: &'a dyn LivenessPort,
    /// Opens an existing store read-write without creating or migrating: used
    /// by `maintain`, `sweep`, and background workers (design §4).
    pub open_unmigrated: &'a dyn Fn() -> Result<UnmigratedStore, BrotError>,
    /// Where the database is and its filesystem.
    pub database_facts: &'a dyn Fn() -> DatabaseFacts,
    /// The harnesses' own configuration, read-only (`doctor`, design §10.5).
    pub harness_config: &'a dyn bitrot_sanitation_core::harness_config::HarnessConfigPort,
    /// Harness skill/hook installation port (`brot skill status|install|uninstall`).
    pub skill_install: &'a dyn bitrot_sanitation_setup::SkillInstallPort,
    /// Generated asset output port (`brot skill generate --out` / `--check`).
    pub asset_output: &'a dyn bitrot_sanitation_core::skill::AssetOutputPort,
    /// The clean pipeline's ports (design §9).
    pub clean: &'a bitrot_sanitation_core::ports::CleanPorts<'a>,
    /// Shows a question on stderr and reads a yes or no from the terminal
    /// (stage 9, `quarantine purge`); `Ok(false)` for a declined or empty
    /// answer.
    pub prompt: &'a dyn Fn(&str) -> Result<bool, BrotError>,
    /// Optional details-aware reader for human object clean only.
    pub clean_prompt: Option<&'a bitrot_sanitation_core::service::CleanReader<'a>>,
    /// Opens the store strictly read-only for all read commands (including
    /// report-only `doctor`, lists, views, `status`, and `--dry-run` previews):
    /// no create, no conversion, no migration, zero writes (ADR-0001 §3.2 / Q5.A).
    pub open_read_only: &'a dyn Fn() -> Result<UnmigratedStore, BrotError>,
    /// Why the clean environment could not be resolved (`<db-dir>`, design
    /// §9 "Identifiers"); `clean` is then unusable, and every P05 command
    /// fails with this error.
    pub clean_error: Option<&'a BrotError>,
}

/// Global flags (design §12.1; R4.1, R4.4, R4.5).
#[derive(Debug, Args)]
pub struct GlobalArgs {
    /// Print version (`-o json` for version, commit, build time, schema, and capabilities)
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

    /// Use this config file in place of the user config (or set BROT_CONFIG)
    #[arg(long, global = true, value_name = "PATH")]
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

    /// The level the flags ask for, if any.
    #[must_use]
    pub const fn log_level(&self) -> Option<LogLevel> {
        if self.debug {
            Some(LogLevel::Trace)
        } else if self.quiet {
            Some(LogLevel::Error)
        } else {
            match self.verbose {
                0 => None,
                1 => Some(LogLevel::Info),
                2 => Some(LogLevel::Debug),
                _ => Some(LogLevel::Trace),
            }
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
    /// A command group was given without a subcommand: a usage failure,
    /// plus that group's help for the caller to print after it.
    MissingSubcommand {
        /// The usage failure.
        error: BrotError,
        /// The format the envelope should use.
        format: OutputFormat,
        /// The group's rendered help.
        help: String,
    },
    /// Writing the result stream failed.
    Stdout(io::Error),
    /// The results were printed; the command still fails (R6.3 batches,
    /// purge skips, a worktree directory left over).
    Reported {
        /// Why the command fails.
        error: BrotError,
        /// The format the results were printed in.
        format: OutputFormat,
        /// The exit status, when it is not `error`'s own (1 when some of
        /// several items failed).
        exit: Option<u8>,
        /// Emit the failure summary on stderr when stdout omits failed items
        /// (e.g. partial-failure `brot skill` batches under `-o name`, R6.3).
        emit_stderr: bool,
    },
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CliError::Failure { error, .. }
            | CliError::MissingSubcommand { error, .. }
            | CliError::Reported { error, .. } => {
                write!(f, "{}: {}", error.code, error.message)
            }
            CliError::Stdout(e) => write!(f, "writing output: {e}"),
        }
    }
}

impl std::error::Error for CliError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            CliError::Failure { error, .. }
            | CliError::MissingSubcommand { error, .. }
            | CliError::Reported { error, .. } => Some(error),
            CliError::Stdout(e) => Some(e),
        }
    }
}

/// Parse `args` and run the command, writing results to `out`.
///
/// # Errors
/// A [`CliError::Failure`] for any classified failure,
/// [`CliError::MissingSubcommand`] for a group given without a subcommand,
/// or [`CliError::Stdout`] if writing results fails.
pub fn run<I, T>(args: I, rt: &Runtime<'_>, out: &mut dyn Write) -> Result<(), CliError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let matches = match Cli::command().try_get_matches_from(&args) {
        Ok(m) => m,
        Err(e) if e.kind() == clap::error::ErrorKind::DisplayHelp => {
            return write!(out, "{}", e.render()).map_err(CliError::Stdout);
        }
        Err(e) if is_missing_subcommand(&e) => {
            let format = prescan_format(&args);
            return Err(match group_path(&e) {
                Some(group) => CliError::MissingSubcommand {
                    error: BrotError::new(
                        ErrorCode::Usage,
                        format!("'{group}' requires a subcommand"),
                    )
                    .with_hint(format!("run '{group} --help'")),
                    format,
                    help: group_help(&group),
                },
                None => CliError::Failure {
                    error: usage_error(&e, &help_path(&Cli::command(), &args)),
                    format,
                },
            });
        }
        Err(e) => {
            return Err(CliError::Failure {
                error: usage_error(&e, &help_path(&Cli::command(), &args)),
                format: prescan_format(&args),
            });
        }
    };
    let session_from_cli = matches.value_source("session") == Some(ValueSource::CommandLine);
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(e) => {
            return Err(CliError::Failure {
                error: usage_error(&e, &help_path(&Cli::command(), &args)),
                format: prescan_format(&args),
            });
        }
    };

    (rt.init_logging)(cli.global.log_level());
    let format = cli.global.format();
    if cli.global.version {
        return print_version(rt.info, format, out).map_err(CliError::Stdout);
    }

    let Some(command) = cli.command else {
        // No command given: help on stdout, exit 0 (R7.9).
        return write!(out, "{}", Cli::command().render_help()).map_err(CliError::Stdout);
    };
    let fail = |error| CliError::Failure { error, format };
    let g = &cli.global;
    let inputs = ContextInputs {
        flag: session_from_cli.then(|| g.session.clone()).flatten(),
        brot_session: rt
            .env
            .brot_session
            .clone()
            .or_else(|| (!session_from_cli).then(|| g.session.clone()).flatten()),
        harness_env: rt.env.harness_env.clone(),
        stdin_tty: rt.env.stdin_tty,
        as_human: g.as_human,
        on_behalf_of: g.on_behalf_of.clone(),
    };
    let resolved_ctx = context::resolve_detailed(&inputs).map_err(fail)?;
    let caller = resolved_ctx.caller.clone();
    if resolved_ctx.via == context::DetectionSource::SeveralSessions
        && needs_calling_session(&command)
    {
        return Err(fail(context::several_sessions(&inputs.harness_env)));
    }
    check_session_selector(&command, &inputs, &caller, rt).map_err(fail)?;
    if let Command::Watch(cmd) = &command {
        let rows = watch::run(
            cmd,
            rt,
            &resolved_ctx,
            g.config.as_deref().or(rt.env.brot_config.as_deref()),
        )
        .map_err(fail)?;
        let rows = match rows {
            watch::Response::Rows(rows) => rows,
            watch::Response::Observation(report) => {
                return watch::print_observation(&report, format, out).map_err(CliError::Stdout);
            }
        };
        watch::print(cmd, &rows, format, out).map_err(CliError::Stdout)?;
        return watch::exit(cmd, &rows, format);
    }
    if let Command::Check(c) = &command {
        let rendered = check::run(c).map_err(fail)?;
        return finish(&rendered, format, out);
    }
    let explicit = g.config.as_deref().or(rt.env.brot_config.as_deref());
    if let Command::Skill(s) = &command {
        let rendered = skill::run(s, rt, g.no_input).map_err(fail)?;
        return finish(&rendered, format, out);
    }
    if let Command::Session(commands::SessionCmd::Current) = &command {
        let rendered = session::run_current(rt, &resolved_ctx, explicit).map_err(fail)?;
        return finish(&rendered, format, out);
    }
    let config = (rt.load_config)(explicit, rt.env.cwd.as_deref()).map_err(fail)?;
    if let Command::Config(c) = &command {
        let rendered = config::run(c, &config);
        return finish(&rendered, format, out);
    }
    if let Command::Rule(r) = &command {
        let home =
            (!rt.clean.env.home.as_os_str().is_empty()).then_some(rt.clean.env.home.as_path());
        let clean_env = home.map(|_| rt.clean.env);
        let rendered = rule::run(
            r,
            &config,
            rt.env.cwd.as_deref(),
            home,
            clean_env,
            Some(rt.fs),
        )
        .map_err(fail)?;
        return finish(&rendered, format, out);
    }
    if let Command::Doctor(a) = &command {
        let scoped = g.session.is_some();
        let (report, store) =
            doctor::run(a, rt, &caller, &config, g.quiet, scoped).map_err(fail)?;
        return finish_with_maintenance(
            report,
            store.as_deref(),
            rt,
            &config,
            explicit,
            format,
            g.quiet,
            // Never spawn an async purge/reconcile writer behind `doctor` / `doctor --fix`.
            MaintenancePolicy::READ_NOTIFY_ONLY,
            out,
        );
    }
    if let Command::Db(commands::DbCmd::Init) = &command {
        let rendered = db::run_init(rt).map_err(fail)?;
        return finish(&rendered, format, out);
    }
    let needs_clean = matches!(
        &command,
        Command::Status(_)
            | Command::Sweep(_)
            | Command::Session(commands::SessionCmd::Report(_))
            | Command::Maintain(_)
            | Command::Object(commands::ObjectCmd::Clean(_) | commands::ObjectCmd::Restore { .. })
            | Command::Quarantine(_)
    );
    if let (true, Some(e)) = (needs_clean, rt.clean_error) {
        return Err(fail(e.clone()));
    }
    if let Command::Session(commands::SessionCmd::Report(a)) = &command {
        // Strictly read-only: built on `brot status` core, never writes or spawns workers.
        let (rendered, store) = session::run_report(a, rt, &resolved_ctx, &config).map_err(fail)?;
        return finish_with_maintenance(
            rendered,
            store.as_deref(),
            rt,
            &config,
            explicit,
            format,
            g.quiet,
            MaintenancePolicy::READ_NOTIFY_ONLY,
            out,
        );
    }
    if let Command::Maintain(a) = &command {
        let rendered = maintain::run(a, rt, &caller, &config, g.no_input).map_err(fail)?;
        return finish(&rendered, format, out);
    }
    if let Command::Status(a) = &command {
        // Strictly read-only: never creates/migrates DB and never spawns background workers.
        let (rendered, store) =
            status_sweep::run_status(a, rt, &resolved_ctx, &config).map_err(fail)?;
        return finish_with_maintenance(
            rendered,
            store.as_deref(),
            rt,
            &config,
            explicit,
            format,
            g.quiet,
            MaintenancePolicy::READ_NOTIFY_ONLY,
            out,
        );
    }
    if let Command::Sweep(a) = &command {
        let (rendered, store) =
            status_sweep::run_sweep(a, rt, &resolved_ctx, &config, g.no_input).map_err(fail)?;
        let policy = if a.dry_run {
            MaintenancePolicy::READ_NOTIFY_ONLY
        } else {
            MaintenancePolicy {
                allow_purge_background: true,
                allow_purge_notify: true,
                allow_reconcile_background: false,
                allow_reconcile_notify: true,
            }
        };
        return finish_with_maintenance(
            rendered,
            store.as_deref(),
            rt,
            &config,
            explicit,
            format,
            g.quiet,
            policy,
            out,
        );
    }
    if let Command::Reconcile(a) = &command {
        // Parse flags and open read-only for `--dry-run` before touching storage
        // so `--dry-run` never creates or migrates the database.
        let rendered = reconcile::run(a, rt, &caller, &config).map_err(fail)?;
        return finish(&rendered, format, out);
    }
    if let Command::Object(commands::ObjectCmd::Clean(a)) = &command {
        // Before the store opens: `--dry-run` may not create or migrate
        // anything (design §9.3).
        // Explicit selectors have already been matched to a native harness
        // identity by check_session_selector, including on a dry run.
        if a.preserve_local
            && matches!(
                resolved_ctx.via,
                context::DetectionSource::AsHumanFlag | context::DetectionSource::Unattributed
            )
        {
            return Err(fail(BrotError::new(
                ErrorCode::TrustRefused,
                "preservation requires a human terminal or a detected harness session",
            )));
        }
        let (report, store) =
            clean::run(a, rt, &caller, &config, g.no_input, format).map_err(|mut e| {
                // A single blocked clean exits before there is a report to render.
                if format == OutputFormat::Table
                    && !a.dry_run
                    && matches!(
                        e.code,
                        ErrorCode::SanityRefused | ErrorCode::TypeCheckRefused
                    )
                {
                    if let [id] = a.ids.as_slice()
                        && let Some(reason) = e.message.strip_prefix("refused: ")
                    {
                        e.message = format!("{id} blocked by {reason}");
                    }
                    let inspect = "add --dry-run to inspect the risks before retrying";
                    e.hint = Some(match e.hint {
                        Some(hint) => format!("{inspect}. {hint}"),
                        None => inspect.to_owned(),
                    });
                }
                fail(e)
            })?;
        let policy = if a.dry_run {
            MaintenancePolicy::READ_NOTIFY_ONLY
        } else {
            MaintenancePolicy::WRITE_FULL
        };
        if format == OutputFormat::Table {
            clean::table_with_options(
                &report,
                out,
                a.details,
                rt.env.clean_color && !a.plain,
                rt.env.clean_columns,
            )
            .map_err(CliError::Stdout)?;
            check_exit(&render::Rendered::Clean(Box::new(report)), format)?;
            after_success(store.as_ref(), rt, &config, explicit, g.quiet, policy);
            return Ok(());
        }
        return finish_with_maintenance(
            render::Rendered::Clean(Box::new(report)),
            Some(store.as_ref()),
            rt,
            &config,
            explicit,
            format,
            g.quiet,
            policy,
            out,
        );
    }
    let read_only = is_read_only_command(&command);
    let policy = maintenance_policy(&command);
    let store = if read_only {
        preflight_read_only(&command).map_err(fail)?;
        match (rt.open_read_only)().map_err(fail)? {
            UnmigratedStore::Current(s) => s,
            UnmigratedStore::Behind(v) => {
                return Err(fail(db_behind(v, (rt.database_facts)().latest)));
            }
            UnmigratedStore::Missing => {
                let empty = missing_db_read_result(&command, &caller, rt, &config).map_err(fail)?;
                return finish(&empty, format, out);
            }
        }
    } else {
        (rt.open_store)().map_err(fail)?
    };
    let svc = Services {
        store: store.as_ref(),
        types: rt.types,
        ports: Ports {
            fs: rt.fs,
            git: rt.git,
        },
        clock: rt.clock,
        host: rt.host,
    };
    let argv: Vec<String> = std::iter::once("brot".to_owned())
        .chain(
            args.iter()
                .skip(1)
                .map(|a| a.to_string_lossy().into_owned()),
        )
        .collect();
    let origin = origin_from_argv(&argv);
    // The pre-run notice obeys `-q` for every command that runs check
    // commands, as `doctor`'s warnings do.
    let quiet = g.quiet;
    let notice = |line: &str| {
        if !quiet {
            (rt.warn)(line);
        }
    };
    let call = Call {
        caller: &caller,
        notice: &notice,
        cwd: rt.env.cwd.as_deref(),
        origin: &origin,
        forge: rt.forge,
        command: rt.command,
        config: &config,
        files: rt.dump_files,
        liveness: rt.liveness,
        warn: rt.warn,
        clean: rt.clean,
        prompt: rt.prompt,
        no_input: g.no_input,
        stdin_tty: rt.env.stdin_tty,
    };
    let result = commands::execute(command, &svc, &call).map_err(fail)?;
    if let render::Rendered::BlockerAdded(_, hints) = &result
        && !g.quiet
    {
        hints.iter().for_each(|h| (rt.warn)(h));
    }
    // Only a live object (`active`, `blocked`, `ready`) is ever recorded as
    // gone. A pinned one stays pinned. Any other status (`quarantined`,
    // `cleaning`) has its path missing because a clean moved it.
    if let render::Rendered::Registered(r) = &result
        && r.missing_on_disk
        && !g.quiet
    {
        use bitrot_sanitation_core::model::Status;
        let after = match r.object.status {
            Status::Active | Status::Blocked | Status::Ready => Some(
                "brot records it as gone when 'brot object clean' or 'brot doctor --fix' \
                 finds it missing",
            ),
            Status::Keep => Some("it stays pinned (keep), so brot never records it as gone"),
            _ => None,
        };
        if let Some(after) = after {
            (rt.warn)(&format!("{} does not exist; {after}", r.object.locator));
        }
    }
    finish_with_maintenance(
        result,
        Some(store.as_ref()),
        rt,
        &config,
        explicit,
        format,
        g.quiet,
        policy,
        out,
    )
}

/// `BROT501` (exit 5) error for read-only / unmigrated commands hitting a
/// behind-schema database (ADR-0001 §3.2 item 4, Q5.A).
pub(crate) fn db_behind(found: i64, latest: i64) -> BrotError {
    BrotError::new(
        ErrorCode::SchemaTooNew,
        format!("DB BEHIND: database schema v{found} is behind this brot (v{latest})"),
    )
    .with_hint("run 'brot doctor --fix' to migrate the database, then retry")
}

/// Whether `command` changes something for the calling session, or answers
/// for it. With several agent sessions in the environment, such a command
/// would act for an agent that may not be the caller. Reads with an explicit
/// scope do not depend on the caller.
///
/// `doctor` always runs, because it shows what is wrong and migrates the
/// database. Without a calling session it reports no objects as the caller's.
fn needs_calling_session(command: &Command) -> bool {
    use commands::{BlockerCmd, DbCmd, ObjectCmd, SessionCmd};
    match command {
        Command::Status(a) => a.repo.is_none() && !a.all && a.explain.is_none(),
        Command::Session(SessionCmd::Report(a)) => a.repo.is_none() && !a.all,
        Command::Object(ObjectCmd::List(a)) => !a.all,
        Command::Blocker(BlockerCmd::List { all, .. }) => !all,
        Command::Reconcile(a) => !(a.dry_run && a.all),
        Command::Maintain(a) => !a.dry_run,
        Command::Sweep(_)
        | Command::Handoff(_)
        | Command::Session(SessionCmd::Adopt { .. } | SessionCmd::Link(_))
        | Command::Watch(
            watch::WatchCmd::Create(_)
            | watch::WatchCmd::Cancel { .. }
            | watch::WatchCmd::Approve { .. },
        ) => true,
        Command::Object(_)
        | Command::Blocker(_)
        | Command::Quarantine(_)
        | Command::Db(DbCmd::Import { .. } | DbCmd::Prune { .. }) => !is_read_only_command(command),
        Command::Session(SessionCmd::Current | SessionCmd::List | SessionCmd::View { .. })
        | Command::Db(DbCmd::Init | DbCmd::Export { .. })
        | Command::Doctor(_)
        | Command::Config(_)
        | Command::Rule(_)
        | Command::Check(_)
        | Command::Skill(_)
        | Command::Hook(_)
        // These read, or deliver what the watch's owner already authorized.
        | Command::Watch(
            watch::WatchCmd::Inspect { .. }
            | watch::WatchCmd::Explain { .. }
            | watch::WatchCmd::Wait { .. }
            | watch::WatchCmd::List { .. }
            | watch::WatchCmd::View { .. }
            | watch::WatchCmd::History { .. }
            | watch::WatchCmd::Review { .. }
            | watch::WatchCmd::Run { .. },
        ) => false,
    }
}

/// A selector is useful for inspection. On an authority-changing command it
/// must name the caller when the harness supplies an identity. The two
/// spellings of the same session (ses_N and harness:id) are equivalent.
fn check_session_selector(
    command: &Command,
    inputs: &ContextInputs,
    caller: &context::Caller,
    rt: &Runtime<'_>,
) -> Result<(), BrotError> {
    use commands::{DbCmd, SessionCmd};
    use context::SessionRef;
    let protected = match command {
        Command::Watch(
            watch::WatchCmd::Create(_)
            | watch::WatchCmd::Cancel { .. }
            | watch::WatchCmd::Approve { .. },
        ) => true,
        Command::Object(_)
        | Command::Blocker(_)
        | Command::Quarantine(_)
        | Command::Handoff(_)
        | Command::Db(DbCmd::Prune { .. } | DbCmd::Import { .. }) => !is_read_only_command(command),
        Command::Reconcile(a) => !a.dry_run,
        Command::Maintain(a) => !a.dry_run,
        Command::Session(SessionCmd::Adopt { .. }) | Command::Sweep(_) => true,
        _ => false,
    };
    if !protected || inputs.as_human {
        return Ok(());
    }
    let Some(chosen) = &caller.session else {
        return Ok(());
    };
    let mut ambient = inputs
        .harness_env
        .iter()
        .filter(|s| !s.session_id.is_empty())
        .map(|s| SessionRef::Harness(s.harness.clone(), s.session_id.clone()))
        .peekable();
    let from_env = inputs
        .brot_session
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(SessionRef::parse)
        .transpose()?;
    let matches = |expected: &SessionRef| -> Result<bool, BrotError> {
        if chosen == expected {
            return Ok(true);
        }
        if let (SessionRef::Id(id), SessionRef::Harness(h, raw))
        | (SessionRef::Harness(h, raw), SessionRef::Id(id)) = (chosen, expected)
            && let UnmigratedStore::Current(db) = (rt.open_read_only)()?
        {
            return Ok(
                bitrot_sanitation_core::store::read(db.as_ref(), |r| r.session(*id))?
                    .is_some_and(|s| &s.harness == h && &s.harness_session_id == raw),
            );
        }
        Ok(false)
    };
    let mismatch = || {
        BrotError::new(
            ErrorCode::TrustRefused,
            "the selected session differs from the ambient agent session",
        )
        .with_hint("use your own identity. For a nested harness with no native session variable, set BROT_SESSION=<harness>:<id> for this command only")
    };
    let preserve =
        matches!(command, Command::Object(commands::ObjectCmd::Clean(a)) if a.preserve_local);
    if let Some(explicit) = &from_env {
        if !matches(explicit)? {
            return Err(mismatch());
        }
        // A nested harness without a native session variable can supply
        // its own harness:id. Never replace a different ID of the same harness.
        if !preserve && let SessionRef::Harness(h, id) = explicit {
            return if inputs
                .harness_env
                .iter()
                .any(|s| !s.session_id.is_empty() && s.harness == *h && s.session_id != *id)
            {
                Err(mismatch())
            } else {
                Ok(())
            };
        }
    }
    // Permission to preserve may only be used by a detected session.
    if !preserve && ambient.peek().is_none() {
        return Ok(());
    }
    for identity in ambient {
        if matches(&identity)? {
            return Ok(());
        }
    }
    Err(mismatch())
}

/// Commands handled through the generic `commands::execute` path that MUST open
/// the database strictly read-only (`open_read_only`), perform zero DB writes,
/// and spawn zero background workers (ADR-0001 §3.2 item 4, Q5.A).
fn is_read_only_command(command: &Command) -> bool {
    matches!(
        command,
        Command::Object(commands::ObjectCmd::List(_) | commands::ObjectCmd::View { .. })
            | Command::Handoff(handoff::HandoffCmd::List { .. })
            | Command::Blocker(commands::BlockerCmd::List { .. })
            | Command::Session(commands::SessionCmd::List | commands::SessionCmd::View { .. })
            | Command::Quarantine(
                commands::QuarantineCmd::List
                    | commands::QuarantineCmd::Purge { dry_run: true, .. }
            )
            | Command::Db(
                commands::DbCmd::Export { .. } | commands::DbCmd::Prune { dry_run: true, .. }
            )
    )
}

/// Validate read-only command flags BEFORE checking for a missing database so
/// syntax/flag errors always return `BROT201` rather than an empty exit-0 list.
fn preflight_read_only(command: &Command) -> Result<(), BrotError> {
    match command {
        Command::Object(commands::ObjectCmd::List(a)) => {
            if let Some(d) = a.older_than.as_deref() {
                bitrot_sanitation_core::config::DurationValue::from_flag(d)?;
            }
        }
        Command::Session(commands::SessionCmd::View { id }) => {
            bitrot_sanitation_core::context::SessionRef::parse(id)?;
        }
        Command::Quarantine(commands::QuarantineCmd::Purge {
            older_than: Some(d),
            ..
        }) => {
            bitrot_sanitation_core::config::DurationValue::from_flag(d)?;
        }
        Command::Db(commands::DbCmd::Prune { cleaned_before, .. }) => {
            bitrot_sanitation_core::dbio::parse_cutoff(cleaned_before)?;
        }
        _ => {}
    }
    Ok(())
}

/// Result returned by a read-only command when no database file exists yet:
/// list/dry-run commands return an empty result with exit `0` and create no DB
/// file (Proposal #5); single-item lookups and raw exports return `BROT301`.
fn missing_db_read_result(
    command: &Command,
    caller: &bitrot_sanitation_core::context::Caller,
    rt: &Runtime<'_>,
    config: &Config,
) -> Result<render::Rendered, BrotError> {
    use bitrot_sanitation_core::service::{Hint, Scope};
    match command {
        Command::Object(commands::ObjectCmd::List(a)) => {
            let scope = if a.all { Scope::All } else { Scope::Caller };
            let hints = if Services::is_unresolved_attribution(caller, scope) {
                vec![Hint::unresolved_attribution()]
            } else {
                Vec::new()
            };
            Ok(render::Rendered::with_hints(
                render::Rendered::Objects(Vec::new()),
                hints,
            ))
        }
        Command::Object(commands::ObjectCmd::View { id }) => Err(BrotError::new(
            ErrorCode::NotFound,
            format!("object {id} not found"),
        )),
        Command::Blocker(commands::BlockerCmd::List { all, .. }) => {
            let scope = if *all { Scope::All } else { Scope::Caller };
            let hints = if Services::is_unresolved_attribution(caller, scope) {
                vec![Hint::unresolved_attribution()]
            } else {
                Vec::new()
            };
            Ok(render::Rendered::with_hints(
                render::Rendered::Blockers(Vec::new()),
                hints,
            ))
        }
        Command::Handoff(handoff::HandoffCmd::List { ids }) => {
            if let Some(id) = ids.first() {
                return Err(BrotError::new(
                    ErrorCode::NotFound,
                    format!("object {id} not found"),
                ));
            }
            Ok(render::Rendered::Handoffs(
                config.clean.ownership,
                Vec::new(),
            ))
        }
        Command::Session(commands::SessionCmd::List) => Ok(render::Rendered::Sessions(Vec::new())),
        Command::Session(commands::SessionCmd::View { id }) => Err(BrotError::new(
            ErrorCode::NotFound,
            format!("session {id} not found"),
        )),
        Command::Quarantine(commands::QuarantineCmd::List) => Ok(render::Rendered::Held(
            bitrot_sanitation_core::service::QuarantineList {
                held: Vec::new(),
                backup_refs: Vec::new(),
            },
        )),
        Command::Quarantine(commands::QuarantineCmd::Purge {
            dry_run: true, ids, ..
        }) => {
            if let Some(id) = ids.first() {
                return Err(BrotError::new(
                    ErrorCode::NotFound,
                    format!("{id} has nothing held in quarantine"),
                ));
            }
            Ok(render::Rendered::Purged(Box::new(
                bitrot_sanitation_core::service::PurgeReport {
                    dry_run: true,
                    ..bitrot_sanitation_core::service::PurgeReport::default()
                },
            )))
        }
        Command::Db(commands::DbCmd::Prune {
            cleaned_before,
            dry_run: true,
            ..
        }) => {
            let cutoff = bitrot_sanitation_core::dbio::parse_cutoff(cleaned_before)?;
            Ok(render::Rendered::Pruned(
                bitrot_sanitation_core::service::PruneReport {
                    dry_run: true,
                    cutoff: bitrot_sanitation_core::model::format_ts(cutoff),
                    objects: Vec::new(),
                    kept: Vec::new(),
                    export: None,
                },
            ))
        }
        Command::Db(commands::DbCmd::Export { .. }) => Err(BrotError::new(
            ErrorCode::NotFound,
            format!("no database at {}", (rt.database_facts)().path),
        )
        .with_hint("run 'brot db init' to create the database")),
        _ => Err(BrotError::new(
            ErrorCode::Unexpected,
            "non-read-only command reached missing_db_read_result",
        )),
    }
}

/// Controls whether a command may emit `maintenance_due: true` JSON hints /
/// `notify` stderr lines and/or spawn opt-in `on-write` background workers.
#[derive(Debug, Clone, Copy)]
struct MaintenancePolicy {
    allow_purge_background: bool,
    allow_purge_notify: bool,
    allow_reconcile_background: bool,
    allow_reconcile_notify: bool,
}

impl MaintenancePolicy {
    const NONE: Self = Self {
        allow_purge_background: false,
        allow_purge_notify: false,
        allow_reconcile_background: false,
        allow_reconcile_notify: false,
    };

    const READ_NOTIFY_ONLY: Self = Self {
        allow_purge_background: false,
        allow_purge_notify: true,
        allow_reconcile_background: false,
        allow_reconcile_notify: true,
    };

    const WRITE_FULL: Self = Self {
        allow_purge_background: true,
        allow_purge_notify: true,
        allow_reconcile_background: true,
        allow_reconcile_notify: true,
    };
}

/// Maintenance eligibility for commands dispatched through `commands::execute`.
/// All read commands strictly disallow background spawns (`Q5.A`).
fn maintenance_policy(command: &Command) -> MaintenancePolicy {
    match command {
        Command::Quarantine(commands::QuarantineCmd::Purge { .. })
        | Command::Reconcile(_)
        | Command::Maintain(_)
        | Command::Config(_)
        | Command::Rule(_)
        | Command::Check(_)
        | Command::Skill(_)
        | Command::Hook(_)
        | Command::Db(
            commands::DbCmd::Init | commands::DbCmd::Export { .. } | commands::DbCmd::Import { .. },
        )
        | Command::Handoff(_)
        | Command::Object(commands::ObjectCmd::Restore { .. }) => MaintenancePolicy::NONE,
        cmd if is_read_only_command(cmd) => MaintenancePolicy::READ_NOTIFY_ONLY,
        _ => MaintenancePolicy::WRITE_FULL,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "single post-command render + maintenance dispatch helper"
)]
fn finish_with_maintenance(
    result: render::Rendered,
    store: Option<&dyn Store>,
    rt: &Runtime<'_>,
    config: &Config,
    explicit: Option<&std::path::Path>,
    format: OutputFormat,
    quiet: bool,
    policy: MaintenancePolicy,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let mut rendered = result;
    if format == OutputFormat::Json
        && let Some(store) = store
        && (policy.allow_purge_notify || policy.allow_reconcile_notify)
    {
        use bitrot_sanitation_core::config::{AutoPurgeMode, ReconcileMode};
        let due =
            bitrot_sanitation_core::service::evaluate_maintenance_due(store, rt.clock, config);
        let purge_will_spawn = policy.allow_purge_background
            && rt.spawn_auto_purge.is_some()
            && config.delete.auto_purge == AutoPurgeMode::OnWrite;
        let rec_will_spawn = policy.allow_reconcile_background
            && rt.spawn_auto_reconcile.is_some()
            && config.reconcile.mode == ReconcileMode::OnWrite;
        let hint_due = (policy.allow_purge_notify && due.auto_purge && !purge_will_spawn)
            || (policy.allow_reconcile_notify && due.reconcile && !rec_will_spawn);
        if hint_due {
            rendered = render::Rendered::with_maintenance_due(rendered, true);
        }
    }
    finish(&rendered, format, out)?;
    if let Some(store) = store {
        after_success(store, rt, config, explicit, quiet, policy);
    }
    Ok(())
}

fn after_success(
    store: &dyn Store,
    rt: &Runtime<'_>,
    config: &Config,
    explicit: Option<&std::path::Path>,
    quiet: bool,
    policy: MaintenancePolicy,
) {
    maybe_auto_purge(
        store,
        rt,
        config,
        explicit,
        bitrot_sanitation_core::service::AutoPurgeEvalOptions {
            allow_background: policy.allow_purge_background,
            allow_notify: policy.allow_purge_notify,
            quiet,
            stderr_tty: rt.env.stderr_tty,
        },
    );
    maybe_auto_reconcile(
        store,
        rt,
        config,
        explicit,
        bitrot_sanitation_core::service::AutoReconcileEvalOptions {
            allow_background: policy.allow_reconcile_background,
            allow_notify: policy.allow_reconcile_notify,
            quiet,
            stderr_tty: rt.env.stderr_tty,
        },
    );
}

fn maybe_auto_reconcile(
    store: &dyn Store,
    rt: &Runtime<'_>,
    config: &Config,
    explicit: Option<&std::path::Path>,
    mut opts: bitrot_sanitation_core::service::AutoReconcileEvalOptions,
) {
    use bitrot_sanitation_core::service::{AutoReconcileAction, evaluate_auto_reconcile};
    opts.allow_background = opts.allow_background && rt.spawn_auto_reconcile.is_some();
    opts.allow_notify = opts.allow_notify && rt.notice.is_some();
    match evaluate_auto_reconcile(store, rt.clock, config, opts) {
        AutoReconcileAction::None => {}
        AutoReconcileAction::SpawnBackground => {
            if let Some(spawn) = rt.spawn_auto_reconcile {
                spawn(explicit);
            }
        }
        AutoReconcileAction::Notify(line) => {
            if let Some(notice) = rt.notice {
                notice(&line);
            }
        }
    }
}

fn maybe_auto_purge(
    store: &dyn Store,
    rt: &Runtime<'_>,
    config: &Config,
    explicit: Option<&std::path::Path>,
    mut opts: bitrot_sanitation_core::service::AutoPurgeEvalOptions,
) {
    use bitrot_sanitation_core::service::{AutoPurgeAction, evaluate_auto_purge};
    opts.allow_background = opts.allow_background && rt.spawn_auto_purge.is_some();
    opts.allow_notify = opts.allow_notify && rt.notice.is_some();
    match evaluate_auto_purge(store, rt.clock, config, opts) {
        AutoPurgeAction::None => {}
        AutoPurgeAction::SpawnBackground => {
            if let Some(spawn) = rt.spawn_auto_purge {
                spawn(explicit);
            }
        }
        AutoPurgeAction::Notify(line) => {
            if let Some(notice) = rt.notice {
                notice(&line);
            }
        }
    }
}

/// Print `result`; a result that carries a failure (R6.3) still ends the
/// command with that failure's code.
fn finish(
    result: &render::Rendered,
    format: OutputFormat,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    render::render(result, format, out).map_err(CliError::Stdout)?;
    check_exit(result, format)
}

fn check_exit(result: &render::Rendered, format: OutputFormat) -> Result<(), CliError> {
    match result.exit_error() {
        Some(render::ReportedExit { error, status }) => Err(CliError::Reported {
            error,
            format,
            exit: status,
            emit_stderr: matches!(
                result.inner(),
                render::Rendered::StatusSweep(_)
                    | render::Rendered::SkillCompat(_)
                    | render::Rendered::SkillGenerate(_)
            ) || matches!(
                result.inner(),
                render::Rendered::Clean(c)
                    if !c.batch
                        && c.objects.iter().any(|o| !o.pre_gate_refusals.is_empty())
            ) || matches!(
                result.inner(),
                render::Rendered::Maintain(m) if m.reconcile_error.is_some()
            ) || (format == OutputFormat::Name
                && matches!(result.inner(), render::Rendered::SkillMutation(_))),
        }),
        None => Ok(()),
    }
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

fn usage_error(e: &clap::Error, path: &str) -> BrotError {
    let rendered = e.render().to_string();
    let first = rendered.lines().next().unwrap_or("invalid arguments");
    let mut message = first
        .strip_prefix("error: ")
        .unwrap_or(first)
        .trim()
        .to_owned();
    // The missing arguments follow the first line; name them in it.
    if e.kind() == clap::error::ErrorKind::MissingRequiredArgument
        && let Some(ContextValue::Strings(missing)) = e.get(ContextKind::InvalidArg)
    {
        message = format!("{} {}", message, missing.join(", "));
    }
    // clap lists candidates by ascending similarity, so the best is last.
    let suggestion = [ContextKind::SuggestedSubcommand, ContextKind::SuggestedArg]
        .into_iter()
        .find_map(|kind| match e.get(kind) {
            Some(ContextValue::Strings(s)) => s.last().cloned(),
            Some(ContextValue::String(s)) => Some(s.clone()),
            _ => None,
        });
    if let Some(s) = suggestion {
        message = format!("{message}; did you mean '{s}'?");
    }
    if let Some(ContextValue::Strings(values)) = e.get(ContextKind::ValidValue) {
        message = format!("{message}; possible values: {}", values.join(", "));
    }
    BrotError::new(ErrorCode::Usage, message).with_hint(format!("run '{path} --help'"))
}

/// What argv says before clap's parse succeeds: the subcommand path and
/// the output format. One parser reads every option spelling clap accepts
/// (`-o json`, `-ojson`, `-o=json`, `--output json`, `--output=json`,
/// grouped shorts such as `-qo json` and `-qojson`, and `--json`), so the
/// help path and the format can never disagree about a token (P26 U3).
struct Prescan {
    /// `brot` and each subcommand matched, such as `brot object update`.
    path: Vec<String>,
    /// The last `-o`/`--output` value that names a format.
    output: Option<OutputFormat>,
    /// Whether `--json` was given.
    json: bool,
}

impl Prescan {
    fn new(cmd: &clap::Command, argv: &[OsString]) -> Self {
        let find = |current: &clap::Command, matches: &dyn Fn(&clap::Arg) -> bool| {
            current
                .get_arguments()
                .find(|a| matches(a))
                .or_else(|| cmd.get_arguments().find(|a| matches(a)))
                .map(|a| {
                    (
                        a.get_id().as_str().to_owned(),
                        a.get_action().takes_values(),
                        a.is_allow_hyphen_values_set(),
                    )
                })
        };
        let mut scan = Self {
            path: vec!["brot".to_owned()],
            output: None,
            json: false,
        };
        let mut record = |id: &str, value: Option<&str>| match id {
            "output" => {
                if let Some(f) = value.and_then(|v| OutputFormat::from_str(v, true).ok()) {
                    scan.output = Some(f);
                }
            }
            "json" => scan.json = true,
            _ => {}
        };
        let tokens: Vec<String> = argv
            .iter()
            .skip(1)
            .map(|t| t.to_string_lossy().into_owned())
            .collect();
        let mut tokens = tokens.iter().map(String::as_str).peekable();
        // clap takes the next token as a value only when it is not itself an
        // option (a lone `-` is a value), unless the argument allows hyphens.
        let next_value = |tokens: &mut std::iter::Peekable<_>, hyphens: bool| {
            let is_option = |t: &&str| t.starts_with('-') && *t != "-";
            match tokens.peek() {
                Some(t) if is_option(t) && !hyphens => None,
                _ => tokens.next(),
            }
        };
        let mut current = cmd;
        let mut path = vec!["brot".to_owned()];
        let mut descending = true;
        while let Some(token) = tokens.next() {
            if token == "--" {
                break;
            }
            if let Some(long) = token.strip_prefix("--") {
                let (name, inline) = match long.split_once('=') {
                    Some((n, v)) => (n, Some(v)),
                    None => (long, None),
                };
                if let Some((id, takes, hyphens)) = find(current, &|a| a.get_long() == Some(name)) {
                    let value = if takes && inline.is_none() {
                        next_value(&mut tokens, hyphens)
                    } else {
                        inline
                    };
                    record(&id, value);
                }
            } else if let Some(cluster) = token.strip_prefix('-').filter(|c| !c.is_empty()) {
                // A group of shorts; the first that takes a value takes the
                // rest of the token (an `=` after it is clap's separator),
                // or the next token when nothing is left.
                let mut rest = cluster;
                while let Some(ch) = rest.chars().next() {
                    rest = &rest[ch.len_utf8()..];
                    let Some((id, takes, hyphens)) = find(current, &|a| a.get_short() == Some(ch))
                    else {
                        break;
                    };
                    if takes {
                        let value = if rest.is_empty() {
                            next_value(&mut tokens, hyphens)
                        } else {
                            Some(rest.strip_prefix('=').unwrap_or(rest))
                        };
                        record(&id, value);
                        break;
                    }
                    record(&id, None);
                }
            } else if let Some(sub) = current.find_subcommand(token).filter(|_| descending) {
                path.push(sub.get_name().to_owned());
                current = sub;
            } else {
                descending = false;
            }
        }
        scan.path = path;
        scan
    }

    /// The format a parse would use: `--json` wins, then the last valid
    /// `-o`, then `BROT_OUTPUT`, then the default.
    fn format(&self) -> OutputFormat {
        if self.json {
            return OutputFormat::Json;
        }
        self.output.unwrap_or_else(|| {
            std::env::var("BROT_OUTPUT")
                .ok()
                .and_then(|v| OutputFormat::from_str(&v, true).ok())
                .unwrap_or_default()
        })
    }
}

/// The command path whose `--help` fits a usage error, such as
/// `brot object update`; `brot` when no subcommand matched. clap's
/// `invalid_value` error carries no usage text, so the path comes from argv.
fn help_path(cmd: &clap::Command, argv: &[OsString]) -> String {
    Prescan::new(cmd, argv).path.join(" ")
}

fn is_missing_subcommand(e: &clap::Error) -> bool {
    use clap::error::ErrorKind;
    matches!(
        e.kind(),
        ErrorKind::MissingSubcommand | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
    )
}

/// The command path (`brot object`) from the error's `Usage:` line.
fn group_path(e: &clap::Error) -> Option<String> {
    let rendered = e.render().to_string();
    let usage = rendered
        .lines()
        .find_map(|l| l.trim_start().strip_prefix("Usage: "))?;
    let path: Vec<&str> = usage
        .split_whitespace()
        .take_while(|t| !t.starts_with(['[', '<']))
        .collect();
    (path.len() > 1).then(|| path.join(" "))
}

/// The summary help `<group> -h` would print, at the snapshot width.
fn group_help(group: &str) -> String {
    let args = group.split(' ').chain(std::iter::once("-h"));
    match Cli::command().term_width(100).try_get_matches_from(args) {
        Err(e) => e.render().to_string(),
        Ok(_) => String::new(),
    }
}

/// Best-effort format detection for errors raised before parsing succeeds.
fn prescan_format(args: &[OsString]) -> OutputFormat {
    Prescan::new(&Cli::command(), args).format()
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
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<&'a bitrot_sanitation_core::ErrorDetails>,
}

/// One `warning:` line on `err`, with [`render::safe_text`]'s replacements:
/// a warning can carry stored values, and must stay one line (P09-T03).
///
/// # Errors
/// Any error from writing to `err`.
pub fn write_warning(err: &mut dyn Write, warning: &str) -> io::Result<()> {
    writeln!(err, "warning: {}", render::safe_text(warning))
}

/// Write one concise notice line to `err` without a `warning:` prefix,
/// sanitized through [`render::safe_text`] (P29).
///
/// # Errors
/// Any error from writing to `err`.
pub fn write_notice(err: &mut dyn Write, notice: &str) -> io::Result<()> {
    writeln!(err, "{}", render::safe_text(notice))
}

/// Render a failure to `err`: the R7.8 JSON envelope for machine formats,
/// `error[CODE]: message` plus an optional `hint:` line otherwise, each
/// with [`render::safe_text`]'s replacements.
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
                details: error.details.as_deref(),
            },
        };
        serde_json::to_writer(&mut *err, &envelope).map_err(io::Error::other)?;
        writeln!(err)
    } else {
        // The message and hint can carry stored values (a locator, a
        // path), so they are shown as table rows are (P09-T03).
        writeln!(
            err,
            "error[{}]: {}",
            error.code,
            render::safe_text(&error.message)
        )?;
        if let Some(hint) = &error.hint {
            writeln!(err, "hint: {}", render::safe_text(hint))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests_support;

#[cfg(test)]
mod tests_cloud;

#[cfg(test)]
mod tests {
    use super::*;

    const INFO: BuildInfo = BuildInfo {
        version: "0.1.0",
        commit: "abc1234",
        built: "2026-11-13T00:00:00Z",
        schema_version: 16,
        capabilities: CAPABILITIES,
    };

    fn run_str(args: &[&str]) -> (Result<(), CliError>, String) {
        let h = tests_support::Harness::new();
        h.run_with(args, &INFO)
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
        assert_eq!(run_str(&["brot", "--version", "-o", "name"]).1, "0.1.0\n");
        let (_, json) = run_str(&["brot", "--version", "-o", "json"]);
        assert_eq!(
            json,
            "{\"version\":\"0.1.0\",\"commit\":\"abc1234\",\"built\":\"2026-11-13T00:00:00Z\",\"schema_version\":16,\"capabilities\":[\"post-compact-context\",\"cleanup-policy\",\"soft-delete-modes\",\"pre-tool-guard\",\"rule-registry\",\"custom-rules\",\"auto-close-capture\",\"reconcile\",\"ignored-nested-repositories\",\"cli-skill-guide\",\"skill-setup\",\"status-sweep\",\"check-registry\",\"guide-v1\",\"hook-v1\",\"hook-v2\",\"handoff-v1\"]}\n"
        );
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        insta::assert_json_snapshot!("version_json", value);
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

    /// `brot object` with no subcommand: the stderr a table caller sees.
    #[test]
    fn missing_subcommand_snapshot() {
        match run_str(&["brot", "object", "-o", "table"]) {
            (
                Err(CliError::MissingSubcommand {
                    error,
                    format,
                    help,
                }),
                out,
            ) => {
                assert!(out.is_empty());
                assert_eq!(format, OutputFormat::Table);
                let mut err = Vec::new();
                render_failure(&error, format, &mut err).unwrap();
                let err = String::from_utf8(err).unwrap();
                insta::assert_snapshot!(format!("{err}\n{help}"));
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
        // P26 U3: every spelling clap accepts, checked against clap's own
        // parse of the same argv.
        let spellings: [&[&str]; 10] = [
            &["-o", "json"],
            &["-ojson"],
            &["-o=json"],
            &["--output", "json"],
            &["--output=json"],
            &["-qo", "json"],
            &["-qojson"],
            &["-qo=json"],
            &["--json"],
            &["-q", "--output", "jsonl"],
        ];
        for spelling in spellings {
            for at in [1, 3] {
                let mut argv = vec!["brot", "object", "list"];
                argv.splice(at..at, spelling.iter().copied());
                let clap = Cli::try_parse_from(&argv)
                    .unwrap_or_else(|e| panic!("clap refuses {argv:?}: {e}"))
                    .global
                    .format();
                assert_ne!(clap, OutputFormat::Table, "{argv:?}");
                assert_eq!(p(&argv), clap, "{argv:?}");
            }
        }
        // clap does not take an option as another option's value, so the
        // `--json` after a value-less `--config` or `--type` still counts.
        assert_eq!(
            p(&["brot", "--config", "--json", "object", "list"]),
            OutputFormat::Json
        );
        assert_eq!(
            p(&["brot", "object", "list", "--type", "--json"]),
            OutputFormat::Json
        );
        assert_eq!(
            p(&["brot", "object", "list", "-o", "--json"]),
            OutputFormat::Json
        );
        // An attached value is the value, whatever it looks like.
        assert_eq!(
            p(&["brot", "--config=--json", "object", "list"]),
            OutputFormat::Table
        );
        // A value clap rejects is not read as a format.
        assert_eq!(p(&["brot", "-o", "bogus"]), OutputFormat::Table);
        assert_eq!(p(&["brot", "-qobogus"]), OutputFormat::Table);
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

    /// P09-T03: a warning line replaces what table rows replace, so it
    /// stays one line.
    #[test]
    fn a_warning_line_replaces_control_characters() {
        let mut buf = Vec::new();
        write_warning(
            &mut buf,
            "no database at /d/x\nwarning: forged\u{1b}[0m\u{2066}",
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            "warning: no database at /d/x?warning: forged?[0m?\n"
        );
    }

    /// P09-T03 (P06 review F8 on stderr): the table form of an error
    /// replaces control characters (and the code points table rows replace)
    /// in its message and hint, so a stored locator's newline and escape
    /// sequence cannot add a line or reach the terminal; JSON keeps them.
    #[test]
    fn a_table_error_line_replaces_control_characters() {
        let e = BrotError::new(
            ErrorCode::NotCleanable,
            "obj_1 at /w/a\nerror[BROT000]: forged\u{1b}[2J\u{202e} is pinned keep",
        )
        .with_hint("run 'brot object update /w/a\r\nb'");
        let mut buf = Vec::new();
        render_failure(&e, OutputFormat::Table, &mut buf).unwrap();
        let text = String::from_utf8(buf).unwrap();
        assert_eq!(
            text,
            "error[BROT503]: obj_1 at /w/a?error[BROT000]: forged?[2J? is pinned keep\n\
             hint: run 'brot object update /w/a??b'\n"
        );
        let mut buf = Vec::new();
        render_failure(&e, OutputFormat::Json, &mut buf).unwrap();
        let doc: serde_json::Value = serde_json::from_slice(&buf).unwrap();
        assert_eq!(doc["error"]["message"], e.message.as_str());
    }
}
