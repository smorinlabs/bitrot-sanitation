//! `brot skill view|list|status|install|uninstall` front end.
//!
//! Dispatched before opening SQLite read-write (and with fail-open config
//! loading on `view`) so reading or installing the built-in agent guide never
//! creates, migrates, or checkpoints `brot.db` and keeps working even if a
//! user's config is broken.

use std::io::{self, Write};

use bitrot_sanitation_core::config::Config;
use bitrot_sanitation_core::context::{Caller, SessionRef};
use bitrot_sanitation_core::harness_config::{Declaration, Trust};
use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::skill::catalog::{
    LiveEnvironmentSummary, OVERVIEW_MD, STUB_VERSION, TOPICS, TopicSummary, find_topic,
    render_all_static, render_overview_with_live_header, suggest_topic,
};
use bitrot_sanitation_core::skill::install::{
    ActionOutcome, ConsentItem, ExitDecision, HarnessSkillStatus, InstallOptions, ItemStatus,
    SkillAction, SkillMutationReport, SkillStatusReport, UninstallOptions, execute_plan,
    plan_install, plan_uninstall, status as run_status,
};
use bitrot_sanitation_core::{BrotError, ErrorCode};
use serde::Serialize;
use serde_json::{Value, json};

use crate::commands::{SkillCmd, SkillHarnessArg};
use crate::render::{Rendered, ReportedExit, json_line, row, safe_text};
use crate::{Runtime, UnmigratedStore};

/// Rendered payload for `brot skill view [<topic>] [--all] [--static]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillViewPayload {
    /// Installed `brot` version.
    pub version: String,
    /// Ownership stub version stamped into thin `SKILL.md` stubs.
    pub stub_version: &'static str,
    /// Advertised CLI capabilities.
    pub capabilities: Vec<&'static str>,
    /// `"overview"`, `"topic"`, or `"all"`.
    pub mode: &'static str,
    /// Selected topic slug when `mode == "topic"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic: Option<&'static str>,
    /// Live environment snapshot (present on overview unless `--static`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<LiveEnvironmentSummary>,
    /// Available Layer 2 topics in canonical order.
    pub topics: Vec<TopicSummary>,
    /// Markdown guide content for agents and humans.
    pub content: String,
}

/// Rendered payload for `brot skill list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillListPayload {
    /// Installed `brot` version.
    pub version: String,
    /// Canonical topic catalog in deterministic order (R7.11).
    pub topics: Vec<TopicSummary>,
}

/// Execute `brot skill …` before read-write SQLite open or fatal config load.
pub(crate) fn run(
    cmd: &SkillCmd,
    rt: &Runtime<'_>,
    caller: &Caller,
    explicit_config: Option<&std::path::Path>,
    no_input: bool,
) -> Result<Rendered, BrotError> {
    match cmd {
        SkillCmd::View {
            topic,
            all,
            static_only,
        } => run_view(
            topic.as_deref(),
            *all,
            *static_only,
            rt,
            caller,
            explicit_config,
        ),
        SkillCmd::List => Ok(Rendered::SkillList(SkillListPayload {
            version: rt.info.version.to_owned(),
            topics: TOPICS.iter().map(TopicSummary::from).collect(),
        })),
        SkillCmd::Status { harness, project } => {
            let filter = map_harnesses(harness);
            let report = run_status(rt.skill_install, rt.harness_config, &filter, *project);
            Ok(Rendered::SkillStatus(report))
        }
        SkillCmd::Install {
            harness,
            project,
            skill_only,
            dry_run,
            force,
            yes,
        } => {
            let opts = InstallOptions {
                harnesses: map_harnesses(harness),
                project: *project,
                skill_only: *skill_only,
                dry_run: *dry_run,
                force: *force,
            };
            let plan = plan_install(rt.skill_install, rt.harness_config, &opts);
            if *dry_run {
                return finish_mutation_report(plan.into_dry_run_report());
            }
            let consent_items = plan.consent_items();
            if !consent_items.is_empty() && !*yes {
                // R8.1 / R8.2: replacing foreign files under `--force` NEVER
                // proceeds silently without consent, even when non-TTY (`H5`).
                obtain_consent(
                    rt,
                    &consent_items,
                    "replace foreign or modified file(s)?",
                    "pass --yes with --force to confirm replacing foreign files",
                    no_input || !rt.env.stdin_tty,
                )?;
            }
            let report = execute_plan(plan, rt.skill_install, rt.clean.signals);
            finish_mutation_report(report)
        }
        SkillCmd::Uninstall {
            harness,
            project,
            skill_only,
            dry_run,
            yes,
        } => {
            let opts = UninstallOptions {
                harnesses: map_harnesses(harness),
                project: *project,
                skill_only: *skill_only,
                dry_run: *dry_run,
            };
            let plan = plan_uninstall(rt.skill_install, rt.harness_config, &opts);
            if *dry_run {
                return finish_mutation_report(plan.into_dry_run_report());
            }
            let consent_items = plan.consent_items();
            if !consent_items.is_empty() && !*yes {
                // R8.1 / R8.2 (`H4`): destructive removals require consent on a
                // TTY or under `--no-input` (`BROT205`); non-TTY without
                // `--no-input` proceeds (matching `object clean` / `quarantine purge`).
                if no_input {
                    return Err(BrotError::new(
                        ErrorCode::ConsentUnavailable,
                        format!(
                            "removing {} brot-managed item(s) requires --yes under --no-input",
                            consent_items.len()
                        ),
                    )
                    .with_hint("pass --yes to confirm removal non-interactively"));
                }
                if rt.env.stdin_tty {
                    obtain_consent(
                        rt,
                        &consent_items,
                        "remove CLI-installed brot skill/hook item(s)?",
                        "pass --yes to confirm removal non-interactively",
                        false,
                    )?;
                }
            }
            let report = execute_plan(plan, rt.skill_install, rt.clean.signals);
            finish_mutation_report(report)
        }
    }
}

fn run_view(
    topic: Option<&str>,
    all: bool,
    static_only: bool,
    rt: &Runtime<'_>,
    caller: &Caller,
    explicit_config: Option<&std::path::Path>,
) -> Result<Rendered, BrotError> {
    let topics: Vec<TopicSummary> = TOPICS.iter().map(TopicSummary::from).collect();
    let capabilities = rt.info.capabilities.to_vec();
    let version = rt.info.version.to_owned();

    if let Some(slug) = topic {
        let Some(spec) = find_topic(slug) else {
            let mut err =
                BrotError::new(ErrorCode::NotFound, format!("unknown skill topic '{slug}'"));
            if let Some(suggestion) = suggest_topic(slug) {
                err = err.with_hint(format!(
                    "did you mean '{suggestion}'? Run 'brot skill list' to see all topics"
                ));
            } else {
                err = err.with_hint("run 'brot skill list' to see all topics");
            }
            return Err(err);
        };
        return Ok(Rendered::SkillView(Box::new(SkillViewPayload {
            version,
            stub_version: STUB_VERSION,
            capabilities,
            mode: "topic",
            topic: Some(spec.slug),
            environment: None,
            topics,
            content: spec.body.to_owned(),
        })));
    }

    let environment = (!static_only).then(|| probe_environment(rt, caller, explicit_config));

    if all {
        let content = match &environment {
            Some(env) => {
                let mut full = render_overview_with_live_header(env).trim_end().to_owned();
                for spec in TOPICS {
                    full.push_str("\n\n---\n\n");
                    full.push_str(spec.body.trim_end());
                }
                full.push('\n');
                full
            }
            None => render_all_static(),
        };
        return Ok(Rendered::SkillView(Box::new(SkillViewPayload {
            version,
            stub_version: STUB_VERSION,
            capabilities,
            mode: "all",
            topic: None,
            environment,
            topics,
            content,
        })));
    }

    let content = match &environment {
        Some(env) => render_overview_with_live_header(env),
        None => OVERVIEW_MD.to_owned(),
    };
    Ok(Rendered::SkillView(Box::new(SkillViewPayload {
        version,
        stub_version: STUB_VERSION,
        capabilities,
        mode: "overview",
        topic: None,
        environment,
        topics,
        content,
    })))
}

fn obtain_consent(
    rt: &Runtime<'_>,
    items: &[ConsentItem],
    heading: &str,
    hint: &str,
    cannot_prompt: bool,
) -> Result<(), BrotError> {
    let safe_paths: Vec<String> = items.iter().map(|i| safe_text(&i.path)).collect();
    if cannot_prompt {
        return Err(BrotError::new(
            ErrorCode::ConsentUnavailable,
            format!("confirmation required for: {}", safe_paths.join(", ")),
        )
        .with_hint(hint));
    }
    let lines: Vec<String> = items
        .iter()
        .map(|i| format!("  {} ({})", safe_text(&i.path), safe_text(&i.detail)))
        .collect();
    let question = format!("{heading}\n{}\nproceed?", lines.join("\n"));
    if !(rt.prompt)(&question)? {
        return Err(BrotError::new(
            ErrorCode::ConsentUnavailable,
            "declined; nothing was changed",
        ));
    }
    Ok(())
}

/// Route single-target failures and signal interrupts to `Err(BrotError)` so
/// stdout stays empty and stderr gets the standard error envelope (`H12`–`H14`).
fn finish_mutation_report(report: SkillMutationReport) -> Result<Rendered, BrotError> {
    match report.exit_decision() {
        ExitDecision::Interrupted(sig) => Err(BrotError::new(
            sig,
            "interrupted by signal; remaining skill changes skipped",
        )),
        ExitDecision::SingleFailure(err) => Err(err),
        ExitDecision::Success | ExitDecision::BatchFailure { .. } => {
            Ok(Rendered::SkillMutation(report))
        }
    }
}

fn map_harnesses(args: &[SkillHarnessArg]) -> Vec<Harness> {
    args.iter()
        .copied()
        .map(SkillHarnessArg::into_harness)
        .collect()
}

fn probe_environment(
    rt: &Runtime<'_>,
    caller: &Caller,
    explicit_config: Option<&std::path::Path>,
) -> LiveEnvironmentSummary {
    let cfg_res = (rt.load_config)(explicit_config, rt.env.cwd.as_deref());
    let (config_status, config_warning, clean_policy, delete_mode, delete_mode_by_type, guard_mode) =
        match cfg_res {
            Ok(cfg) => extract_config_fields(&cfg),
            Err(err) => (
                "invalid".to_owned(),
                // M1: fixed code-only diagnostic; never echo untrusted raw TOML values.
                Some(format!("{} — run 'brot config validate'", err.code)),
                None,
                None,
                Vec::new(),
                None,
            ),
        };

    // H8: strictly read-only probe (`open_read_only`), never checkpoints WAL or
    // writes to SQLite, and verifies all canonical tables exist via a single
    // O(1) `sqlite_master` metadata query (zero history table scans).
    let facts = (rt.database_facts)();
    let (db_status, db_note) = match (rt.open_read_only)() {
        Ok(UnmigratedStore::Current(store)) => {
            match bitrot_sanitation_core::store::read(&*store, |tx| {
                tx.verify_schema_tables()?;
                tx.machine_id()?;
                Ok(())
            }) {
                Ok(()) => ("ready".to_owned(), None),
                Err(err) => (
                    "unreadable".to_owned(),
                    Some(format!(
                        "{} — database schema incomplete; run 'brot doctor'",
                        err.code
                    )),
                ),
            }
        }
        Ok(UnmigratedStore::Missing) => (
            "missing".to_owned(),
            Some(
                "run 'brot doctor --fix' to initialize; hooks record nothing until then".to_owned(),
            ),
        ),
        Ok(UnmigratedStore::Behind(v)) => (
            "behind".to_owned(),
            Some(format!(
                "schema v{v} < v{}; run 'brot doctor' then 'brot doctor --fix' to migrate",
                facts.latest
            )),
        ),
        Err(err) => (
            "unreadable".to_owned(),
            Some(format!("{} — run 'brot doctor'", err.code)),
        ),
    };

    let current_harness = detect_current_harness(rt, caller);
    let (harness, hooks) = match current_harness {
        Some(h) => {
            let hc = rt.harness_config.hook_config(h);
            let summary = summarize_harness_hooks(h, &hc);
            (Some(h.as_str().to_owned()), Some(summary))
        }
        None => (None, None),
    };

    LiveEnvironmentSummary {
        version: rt.info.version.to_owned(),
        capabilities: rt
            .info
            .capabilities
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
        config_status,
        config_warning,
        clean_policy,
        delete_mode,
        delete_mode_by_type,
        guard_mode,
        db_status,
        db_note,
        harness,
        hooks,
    }
}

type ExtractedConfig = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Vec<(String, String)>,
    Option<String>,
);

fn extract_config_fields(cfg: &Config) -> ExtractedConfig {
    let guard = if !cfg.guard.enabled {
        "disabled".to_owned()
    } else {
        cfg.guard.mode.as_str().to_owned()
    };
    let mut mode_by_type: Vec<(String, String)> = cfg
        .delete
        .mode_by_type
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().to_owned()))
        .collect();
    mode_by_type.sort_by(|a, b| a.0.cmp(&b.0));
    (
        "ok".to_owned(),
        None,
        Some(cfg.clean.policy.as_str().to_owned()),
        Some(cfg.delete.mode.as_str().to_owned()),
        mode_by_type,
        Some(guard),
    )
}

fn detect_current_harness(rt: &Runtime<'_>, caller: &Caller) -> Option<Harness> {
    if let Some(SessionRef::Harness(harness, _)) = &caller.session
        && *harness != Harness::Other
    {
        return Some(*harness);
    }
    if rt.env.claude_code_session_id.is_some() {
        Some(Harness::ClaudeCode)
    } else if rt.env.codex_thread_id.is_some() {
        Some(Harness::Codex)
    } else if rt.env.muse_session_id.is_some() {
        Some(Harness::Muse)
    } else if rt.env.opencode_session_id.is_some() {
        Some(Harness::OpenCode)
    } else if rt.env.antigravity_conversation_id.is_some() {
        Some(Harness::Antigravity)
    } else if rt.env.borg1_session_id.is_some() {
        Some(Harness::Borg1)
    } else if rt.env.pi_session_id.is_some() {
        Some(Harness::Pi)
    } else if rt.env.dsh_session_id.is_some() {
        Some(Harness::DeepSeekHarness)
    } else {
        None
    }
}

fn summarize_harness_hooks(
    harness: Harness,
    hc: &bitrot_sanitation_core::harness_config::HookConfig,
) -> String {
    if let Some(disabled) = &hc.hooks_disabled {
        return format!("disabled in {disabled}");
    }
    match hc.declaration {
        Declaration::Declared => match hc.trust() {
            // M5: config/trust state alone cannot prove live hook events fired.
            Some(Trust::Trusted | Trust::NotApplicable) => {
                "declared (configured; verify live events via 'brot doctor')".to_owned()
            }
            Some(Trust::NotTrusted | Trust::PartlyTrusted) => match harness {
                Harness::Codex => "declared (not trusted — open /hooks in Codex)".to_owned(),
                Harness::Muse => {
                    // M8: use the actual discovered plugin ID rather than hardcoding `brot`.
                    let raw_id = hc
                        .sources
                        .iter()
                        .find_map(|s| s.plugin.as_deref())
                        .unwrap_or("brot");
                    let pid = raw_id.split('@').next().unwrap_or(raw_id);
                    format!("declared (not approved — run 'muse plugins approve {pid}')")
                }
                Harness::Borg1 => "declared (untrusted repo — run 'borg1 trust allow')".to_owned(),
                Harness::Pi => {
                    let disabled_in_cfg = hc.sources.iter().any(|s| {
                        s.trust == Trust::NotTrusted && s.trust_reason.starts_with("disabled in ")
                    });
                    if disabled_in_cfg {
                        "declared (disabled in settings.json — re-enable brot extension)".to_owned()
                    } else {
                        "declared (project untrusted — trust project in Pi)".to_owned()
                    }
                }
                Harness::DeepSeekHarness => {
                    "declared (disabled in cordis.patch.yml — remove disabled: true)".to_owned()
                }
                _ => "declared (not trusted — run 'brot doctor')".to_owned(),
            },
            Some(Trust::Mixed) => "declared (mixed trust — run 'brot doctor')".to_owned(),
            Some(Trust::Unknown) | None => {
                "declared (trust/activity unverified — run 'brot doctor')".to_owned()
            }
        },
        Declaration::NotDeclared => match harness {
            Harness::Muse => "not declared (install brot Muse plugin)".to_owned(),
            Harness::Borg1 => {
                "not declared (merge hooks/borg1-hooks.toml into ~/.borg1/config.toml)".to_owned()
            }
            Harness::Pi => {
                "not declared (install brot Pi extension via 'pi install' or ~/.pi/agent/extensions/brot.ts)".to_owned()
            }
            Harness::DeepSeekHarness => {
                "not declared (install brot Cordis plugin via 'dsh plugin' or ~/.dsh/cordis.patch.yml)".to_owned()
            }
            _ => format!(
                "not declared (run 'brot skill install --harness {}')",
                harness.as_str()
            ),
        },
        Declaration::Unknown => "unknown (run 'brot doctor')".to_owned(),
    }
}

/// Exit error for multi-target `brot skill install` / `uninstall` batches after
/// results have been printed on stdout (R6.3, `H13`).
#[must_use]
pub(crate) fn exit_error(report: &SkillMutationReport) -> Option<ReportedExit> {
    match report.exit_decision() {
        ExitDecision::BatchFailure { error, status } => Some(ReportedExit {
            error,
            status: Some(status),
        }),
        ExitDecision::SingleFailure(error) => Some(ReportedExit {
            error,
            status: None,
        }),
        ExitDecision::Interrupted(sig) => Some(ReportedExit {
            error: BrotError::new(sig, "interrupted by signal"),
            status: None,
        }),
        ExitDecision::Success => None,
    }
}

// ---------------------------------------------------------------------------
// Rendering (`table`, `json`, `jsonl`, `name`)
// ---------------------------------------------------------------------------

pub(crate) fn view_table(v: &SkillViewPayload, out: &mut dyn Write) -> io::Result<()> {
    out.write_all(v.content.as_bytes())
}

pub(crate) fn list_table(v: &SkillListPayload, out: &mut dyn Write) -> io::Result<()> {
    for t in &v.topics {
        row!(out, "{:<16}  {}", t.slug, t.summary)?;
        row!(out, "{:<16}  when: {}", "", t.when_to_read)?;
    }
    Ok(())
}

pub(crate) fn list_names(v: &SkillListPayload) -> Vec<String> {
    v.topics.iter().map(|t| t.slug.to_owned()).collect()
}

pub(crate) fn list_jsonl(v: &SkillListPayload, out: &mut dyn Write) -> io::Result<()> {
    for t in &v.topics {
        json_line(out, t)?;
    }
    Ok(())
}

pub(crate) fn status_table(report: &SkillStatusReport, out: &mut dyn Write) -> io::Result<()> {
    row!(out, "scope: {}", report.scope)?;
    for h in &report.harnesses {
        render_harness_status(h, out)?;
    }
    Ok(())
}

fn render_harness_status(h: &HarnessSkillStatus, out: &mut dyn Write) -> io::Result<()> {
    let presence = if h.detected { "found" } else { "not found" };
    // N1: write blank line directly instead of putting `\n` inside `row!`.
    writeln!(out)?;
    row!(out, "{} ({presence})", h.display_name)?;
    let skill_loc = h.skill_path.as_deref().unwrap_or("-");
    row!(out, "  skill  {:<22}  {skill_loc}", h.skill_status.as_str())?;
    let hook_loc = h
        .plugin_source
        .as_deref()
        .filter(|_| h.hook_status == ItemStatus::Plugin)
        .or(h.hook_path.as_deref())
        .unwrap_or("-");
    row!(out, "  hooks  {:<22}  {hook_loc}", h.hook_status.as_str())?;
    for note in &h.notes {
        row!(out, "  note: {note}")?;
    }
    for step in &h.next_steps {
        row!(out, "  next: {step}")?;
    }
    Ok(())
}

pub(crate) fn status_names(report: &SkillStatusReport) -> Vec<String> {
    report
        .harnesses
        .iter()
        .map(|h| h.harness.to_owned())
        .collect()
}

pub(crate) fn status_jsonl(report: &SkillStatusReport, out: &mut dyn Write) -> io::Result<()> {
    for h in &report.harnesses {
        json_line(out, h)?;
    }
    Ok(())
}

pub(crate) fn mutation_table(report: &SkillMutationReport, out: &mut dyn Write) -> io::Result<()> {
    let mode = if report.dry_run { " (dry run)" } else { "" };
    row!(
        out,
        "brot skill {} [{}]{mode} ({})",
        report.operation,
        report.scope,
        report.validation
    )?;
    for action in &report.actions {
        render_action(action, report.dry_run, out)?;
    }
    if !report.next_steps.is_empty() {
        // N1: separate blank line so `row!` does not turn `\n` into `?`.
        writeln!(out)?;
        row!(out, "Next steps:")?;
        for step in &report.next_steps {
            row!(out, "  {step}")?;
        }
    }
    Ok(())
}

fn render_action(a: &SkillAction, dry_run: bool, out: &mut dyn Write) -> io::Result<()> {
    let outcome = match a.outcome {
        ActionOutcome::Installed if dry_run => "would-install",
        ActionOutcome::Installed => "installed",
        ActionOutcome::Updated if dry_run => "would-update",
        ActionOutcome::Updated => "updated",
        ActionOutcome::Replaced if dry_run => "would-replace",
        ActionOutcome::Replaced => "replaced",
        ActionOutcome::Removed if dry_run => "would-remove",
        ActionOutcome::Removed => "removed",
        ActionOutcome::Unchanged => "unchanged",
        ActionOutcome::Skipped => "skipped",
        ActionOutcome::ManualRequired => "manual",
        ActionOutcome::Conflict => "conflict",
        ActionOutcome::Failed => "failed",
    };
    let consumers = if a.harnesses.len() > 1 {
        a.harnesses.join(",")
    } else {
        a.harness.to_owned()
    };
    match &a.path {
        Some(p) => row!(
            out,
            "  {:<12}  {:<5}  {:<13}  {} ({})",
            consumers,
            a.target,
            outcome,
            p,
            a.detail
        ),
        None => row!(
            out,
            "  {:<12}  {:<5}  {:<13}  {}",
            consumers,
            a.target,
            outcome,
            a.detail
        ),
    }
}

/// `-o name` emits only mutated (or planned-to-mutate under `--dry-run`) paths,
/// sanitized single-line (`M1`, `M5`).
pub(crate) fn mutation_names(report: &SkillMutationReport) -> Vec<String> {
    let mut out = Vec::new();
    for a in &report.actions {
        let mutated = matches!(
            a.outcome,
            ActionOutcome::Installed
                | ActionOutcome::Updated
                | ActionOutcome::Replaced
                | ActionOutcome::Removed
        );
        if mutated && let Some(p) = &a.path {
            let clean = safe_text(p);
            if !out.contains(&clean) {
                out.push(clean);
            }
        }
    }
    out
}

/// `-o jsonl` preserves `operation`, `scope`, `dry_run`, `validation`, and
/// `next_steps` alongside each action record (`M5`).
pub(crate) fn mutation_jsonl(report: &SkillMutationReport, out: &mut dyn Write) -> io::Result<()> {
    for a in &report.actions {
        json_line(
            out,
            &json!({
                "kind": "action",
                "operation": report.operation,
                "scope": report.scope,
                "dry_run": report.dry_run,
                "validation": report.validation,
                "action": a,
            }),
        )?;
    }
    if !report.next_steps.is_empty() {
        json_line(
            out,
            &json!({
                "kind": "next-steps",
                "operation": report.operation,
                "scope": report.scope,
                "dry_run": report.dry_run,
                "next_steps": report.next_steps,
            }),
        )?;
    }
    Ok(())
}

pub(crate) fn view_json(v: &SkillViewPayload) -> Value {
    json!(v)
}

pub(crate) fn list_json(v: &SkillListPayload) -> Value {
    json!(v)
}

#[cfg(test)]
mod tests {
    use bitrot_sanitation_core::skill::catalog::{
        MAX_LIVE_OVERVIEW_LINES, MAX_OVERVIEW_LINES, OVERVIEW_MD, THIN_STUB_CLI_MD,
        THIN_STUB_PLUGIN_MD, TOPICS,
    };
    use clap::Parser;

    use crate::Cli;

    /// Extract every `brot ...` command snippet across all embedded skill docs
    /// and verify it parses against the real `clap` grammar using distinct
    /// role-specific placeholders (`M11`).
    #[test]
    fn every_brot_command_in_embedded_skill_docs_parses_in_clap() {
        let mut docs: Vec<(&str, &str)> = vec![
            ("skill_stub_cli.md", THIN_STUB_CLI_MD),
            ("skill_stub_plugin.md", THIN_STUB_PLUGIN_MD),
            ("overview.md", OVERVIEW_MD),
        ];
        for t in TOPICS {
            docs.push((t.slug, t.body));
        }

        let mut unique_checked = std::collections::BTreeSet::new();
        for (source, text) in docs {
            let cmds = extract_brot_commands(text);
            assert!(
                !cmds.is_empty(),
                "expected at least one runnable brot command in '{source}'"
            );
            for cmd in cmds {
                let argv = instantiate_placeholders(&cmd);
                match Cli::try_parse_from(&argv) {
                    Ok(_) => {}
                    Err(e) if e.kind() == clap::error::ErrorKind::DisplayHelp => {}
                    Err(e) => panic!(
                        "embedded skill doc '{source}' has invalid CLI snippet:\n  snippet: {cmd}\n  argv: {argv:?}\n  clap error: {e}"
                    ),
                }
                unique_checked.insert(cmd);
            }
        }
        assert!(
            unique_checked.len() >= 40,
            "expected to validate at least 40 unique embedded brot commands, checked {}",
            unique_checked.len()
        );
    }

    fn extract_brot_commands(md: &str) -> Vec<String> {
        let mut cmds = Vec::new();
        let mut in_fence = false;
        let mut is_sh_fence = false;
        let mut continuation = String::new();

        for line in md.lines() {
            let trimmed = line.trim();
            if let Some(lang) = trimmed.strip_prefix("```") {
                if !in_fence {
                    in_fence = true;
                    is_sh_fence = matches!(lang.trim(), "sh" | "bash" | "shell" | "");
                    continuation.clear();
                } else {
                    if !continuation.is_empty() {
                        push_if_brot_cmd(&mut cmds, &continuation, true);
                        continuation.clear();
                    }
                    in_fence = false;
                    is_sh_fence = false;
                }
                continue;
            }
            if in_fence {
                if !is_sh_fence || trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if let Some(stripped) = trimmed.strip_suffix('\\') {
                    continuation.push_str(stripped.trim_end());
                    continuation.push(' ');
                } else {
                    continuation.push_str(trimmed);
                    push_if_brot_cmd(&mut cmds, &continuation, true);
                    continuation.clear();
                }
            } else {
                let mut rest = line;
                while let Some(start) = rest.find('`') {
                    let after = &rest[start + 1..];
                    let Some(end) = after.find('`') else {
                        break;
                    };
                    let snippet = after[..end].trim();
                    push_if_brot_cmd(&mut cmds, snippet, false);
                    rest = &after[end + 1..];
                }
            }
        }
        cmds
    }

    fn push_if_brot_cmd(out: &mut Vec<String>, snippet: &str, fenced: bool) {
        let s = snippet.trim();
        if !s.starts_with("brot ") {
            return;
        }
        // Bare subcommand citations in prose (e.g. `brot object clean`) have
        // required positional arguments; validate their exact command path in
        // clap via `--help` rather than skipping them (`M11`).
        if !fenced
            && matches!(
                s,
                "brot object clean"
                    | "brot object register"
                    | "brot object mark-cleaned"
                    | "brot object restore"
                    | "brot quarantine purge"
            )
        {
            out.push(format!("{s} --help"));
            return;
        }
        assert!(
            !s.contains('…') && !s.contains("...") && !s.starts_with("brot <"),
            "embedded doc contains non-runnable brot snippet: {s}"
        );
        out.push(s.to_owned());
    }

    fn instantiate_placeholders(cmd: &str) -> Vec<String> {
        let tokens = split_shell_words(cmd);
        tokens
            .into_iter()
            .map(|tok| match tok.as_str() {
                "<obj>" | "<id>" | "<blocked-obj>" => "obj_1".to_owned(),
                "<prereq-obj>" => "obj_2".to_owned(),
                "<blk>" => "blk_1".to_owned(),
                "<ses>" | "<dst-ses>" => "ses_1".to_owned(),
                "<src-ses>" => "ses_2".to_owned(),
                "<topic>" => "cleanup".to_owned(),
                "<harness>" => "claude-code".to_owned(),
                "<event>" => "session-start".to_owned(),
                "<cmd>" => "rm -rf ./tmp".to_owned(),
                "<path>" => "./tmp/file".to_owned(),
                "<url>" => "https://github.com/owner/repo/pull/1".to_owned(),
                "<key>" => "BROT504:dirty-tree".to_owned(),
                "<dur>" => "14d".to_owned(),
                "<name>" => "setup-probe-1".to_owned(),
                other => other.to_owned(),
            })
            .collect()
    }

    fn split_shell_words(input: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = String::new();
        let mut in_single = false;
        let mut in_double = false;
        let mut chars = input.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\'' if !in_double => in_single = !in_single,
                '"' if !in_single => in_double = !in_double,
                '\\' if !in_single => {
                    if let Some(next) = chars.next() {
                        cur.push(next);
                    }
                }
                c if c.is_whitespace() && !in_single && !in_double => {
                    if !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                    }
                }
                _ => cur.push(c),
            }
        }
        if !cur.is_empty() {
            out.push(cur);
        }
        out
    }

    #[test]
    fn skill_view_live_static_topic_all_and_unknown_suggestion() {
        use bitrot_sanitation_core::config::{CleanPolicy, DeleteMode};

        let mut h = crate::tests_support::Harness::new();
        h.config.clean.policy = CleanPolicy::ConfirmBatch;
        h.config
            .delete
            .mode_by_type
            .insert("file".to_owned(), DeleteMode::Trash);
        h.env.claude_code_session_id = Some("sess-1".to_owned());

        // Live overview uses read-only open (never migrating open) and stays within budget (`H8`, `L1`).
        let live = h.ok(&["brot", "skill", "view"]);
        assert!(live.contains("## Environment snapshot"));
        assert!(live.contains("policy = confirm-batch"));
        assert!(live.contains("per-type: file=trash"));
        assert!(live.contains("claude-code"));
        assert!(live.contains("brot skill view cleanup"));
        assert!(live.lines().count() <= MAX_LIVE_OVERVIEW_LINES);
        assert_eq!(
            h.opens.get(),
            0,
            "skill view must never open migrating store"
        );
        assert_eq!(
            h.read_only_opens.get(),
            1,
            "live skill view must probe via open_read_only"
        );

        // Static overview omits Environment snapshot and does not open DB at all.
        let stat = h.ok(&["brot", "skill", "view", "--static"]);
        assert!(!stat.contains("## Environment snapshot"));
        assert!(stat.lines().count() <= MAX_OVERVIEW_LINES);
        assert_eq!(
            h.read_only_opens.get(),
            1,
            "static skill view must not probe DB"
        );

        // JSON output separates environment from content and omits it under --static.
        let live_json: serde_json::Value =
            serde_json::from_str(&h.ok(&["brot", "skill", "view", "-o", "json"])).unwrap();
        assert_eq!(live_json["mode"], "overview");
        assert_eq!(live_json["environment"]["clean_policy"], "confirm-batch");
        assert_eq!(live_json["environment"]["harness"], "claude-code");

        let stat_json: serde_json::Value =
            serde_json::from_str(&h.ok(&["brot", "skill", "view", "--static", "-o", "json"]))
                .unwrap();
        assert!(stat_json.get("environment").is_none());

        // Single topic view is always static.
        let topic_json: serde_json::Value =
            serde_json::from_str(&h.ok(&["brot", "skill", "view", "cleanup", "-o", "json"]))
                .unwrap();
        assert_eq!(topic_json["mode"], "topic");
        assert_eq!(topic_json["topic"], "cleanup");
        assert!(topic_json.get("environment").is_none());

        // --all concatenates overview and every topic.
        let all = h.ok(&["brot", "skill", "view", "--all", "--static"]);
        for t in TOPICS {
            assert!(all.contains(t.title), "missing topic title '{}'", t.title);
        }

        // Unknown topic fails with BROT301 and nearest suggestion.
        let (res, out) = h.run_with(
            &["brot", "skill", "view", "clenaup"],
            &crate::tests_support::INFO,
        );
        assert!(out.is_empty());
        match res {
            Err(crate::CliError::Failure { error, .. }) => {
                assert_eq!(error.code, bitrot_sanitation_core::ErrorCode::NotFound);
                assert!(
                    error
                        .hint
                        .as_deref()
                        .is_some_and(|hint| hint.contains("cleanup")),
                    "expected cleanup suggestion in {:?}",
                    error.hint
                );
            }
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn skill_list_status_and_mutation_tables_have_clean_headings_without_question_marks() {
        use bitrot_sanitation_core::fakes::FakeSkillInstall;
        use bitrot_sanitation_core::model::Harness;

        let mut h = crate::tests_support::Harness::new();
        let list = h.ok(&["brot", "skill", "list"]);
        assert!(
            list.contains("when:"),
            "skill list table should include when_to_read"
        );

        let names = h.ok(&["brot", "skill", "list", "-o", "name"]);
        let ls_names = h.ok(&["brot", "skill", "ls", "-o", "name"]);
        assert_eq!(names, ls_names);
        let slugs: Vec<&str> = names.lines().collect();
        let expected: Vec<&str> = TOPICS.iter().map(|t| t.slug).collect();
        assert_eq!(slugs, expected);

        let jsonl = h.ok(&["brot", "skill", "list", "-o", "jsonl"]);
        assert_eq!(jsonl.lines().count(), TOPICS.len());

        // N1: Verify table headings NEVER begin with `?`.
        h.skill_install = FakeSkillInstall::with_detected(&[Harness::Codex]);
        let st = h.ok(&["brot", "skill", "status"]);
        assert!(st.contains("\nCodex (found)\n"), "unexpected status:\n{st}");
        assert!(!st.contains("?Codex"), "leading ? regression:\n{st}");

        let inst = h.ok(&["brot", "skill", "install", "--harness", "codex"]);
        assert!(
            inst.contains("\nNext steps:\n"),
            "unexpected install table:\n{inst}"
        );
        assert!(
            !inst.contains("?Next steps:"),
            "leading ? regression:\n{inst}"
        );
    }

    #[test]
    fn skill_install_and_uninstall_enforce_consent_and_single_failure_stderr() {
        use bitrot_sanitation_core::fakes::FakeSkillInstall;
        use bitrot_sanitation_core::model::Harness;

        let mut h = crate::tests_support::Harness::new();
        h.skill_install = FakeSkillInstall::with_detected(&[Harness::ClaudeCode]);
        h.skill_install
            .seed_file("/home/.claude/skills/brot/SKILL.md", "# foreign skill\n");

        // Single foreign conflict returns CliError::Failure with EMPTY stdout (`H12`).
        let (res, out) = h.run_with(
            &[
                "brot",
                "skill",
                "install",
                "--harness",
                "claude-code",
                "--skill-only",
                "-o",
                "json",
            ],
            &crate::tests_support::INFO,
        );
        assert!(
            out.is_empty(),
            "single failure must emit empty stdout, got: {out}"
        );
        assert!(matches!(res, Err(crate::CliError::Failure { .. })));

        // --force with --no-input and no --yes fails BROT205 without touching the file.
        assert_eq!(
            h.err(&["brot", "skill", "install", "--force", "--no-input"]),
            "BROT205"
        );
        assert_eq!(
            h.skill_install
                .file_text("/home/.claude/skills/brot/SKILL.md")
                .as_deref(),
            Some("# foreign skill\n")
        );

        // Declined TTY prompt fails BROT205.
        h.answers.borrow_mut().push(false);
        assert_eq!(h.err(&["brot", "skill", "install", "--force"]), "BROT205");

        // --force --yes succeeds and replaces the foreign file.
        let out = h.ok(&["brot", "skill", "install", "--force", "--yes", "--no-input"]);
        assert!(out.contains("replaced"));
        assert_eq!(
            h.skill_install
                .file_text("/home/.claude/skills/brot/SKILL.md")
                .as_deref(),
            Some(THIN_STUB_CLI_MD)
        );

        // Uninstall with --no-input and no --yes fails BROT205 (`H4`).
        assert_eq!(
            h.err(&[
                "brot",
                "skill",
                "uninstall",
                "--harness",
                "claude-code",
                "--no-input"
            ]),
            "BROT205"
        );
        // Uninstall on TTY declined fails BROT205 (`H4`).
        h.answers.borrow_mut().push(false);
        assert_eq!(
            h.err(&["brot", "skill", "uninstall", "--harness", "claude-code"]),
            "BROT205"
        );
        // Uninstall with --yes succeeds.
        let un_out = h.ok(&[
            "brot",
            "skill",
            "uninstall",
            "--harness",
            "claude-code",
            "--yes",
            "--no-input",
        ]);
        assert!(un_out.contains("removed"));

        // Second uninstall (empty no-op) does NOT prompt or fail BROT205 (`H4`).
        let noop = h.ok(&[
            "brot",
            "skill",
            "uninstall",
            "--harness",
            "claude-code",
            "--no-input",
        ]);
        assert!(noop.contains("unchanged"));
    }
}
