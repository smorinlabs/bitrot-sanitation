//! `brot skill view|list|status|install|uninstall` front end.
//!
//! - `brot skill view` and `brot skill list` are 100% pure static: they never
//!   read config files, never open SQLite, and never scan harness config files.
//! - `brot skill status|install|uninstall` share the lazy [`IntegrationReport`]
//!   cache with `doctor` and `session current`.

use std::io::{self, Write};

use bitrot_sanitation_core::harness_config::IntegrationReport;
use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::skill::capabilities::{
    CapabilityNegotiation, OPTIONAL_PLUGIN_CAPABILITIES, REQUIRED_PLUGIN_CAPABILITIES,
    negotiate_capabilities,
};
use bitrot_sanitation_core::skill::catalog::{
    OVERVIEW_MD, STUB_VERSION, TOPICS, TopicSummary, find_topic, render_all_static, suggest_topic,
};
use bitrot_sanitation_core::skill::generator::{
    AssetGroup, AssetSyncStatus, GenerateReport, run_generate_check, run_generate_print,
    run_generate_write,
};
use bitrot_sanitation_core::{BrotError, ErrorCode};
use bitrot_sanitation_setup::install::{
    ActionOutcome, ConsentItem, ExitDecision, HarnessSkillStatus, InstallOptions, ItemStatus,
    SkillAction, SkillMutationReport, SkillStatusReport, UninstallOptions, execute_plan,
    plan_install, plan_uninstall, status as run_status,
};
use bitrot_sanitation_setup::print::{SkillPrintReport, build_print_report};
use serde::Serialize;
use serde_json::{Value, json};

use crate::Runtime;
use crate::commands::{SkillAssetGroupArg, SkillCmd, SkillHarnessArg};
use crate::render::{JSON_SCHEMA_V1, Rendered, ReportedExit, json_line, row, safe_text};

/// Rendered payload for `brot skill view [<topic>] [--all] [--static]`
/// (100% pure static; pinned JSON schema `"v": 1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillViewPayload {
    /// JSON contract schema version (`1`).
    pub v: u8,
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
    /// Available Layer 2 topics in canonical order.
    pub topics: Vec<TopicSummary>,
    /// Pure static markdown guide content for agents and humans.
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

/// Execute `brot skill …` before config load or database open.
pub(crate) fn run(cmd: &SkillCmd, rt: &Runtime<'_>, no_input: bool) -> Result<Rendered, BrotError> {
    match cmd {
        SkillCmd::View {
            topic,
            all,
            static_only: _,
        } => run_view(topic.as_deref(), *all, rt),
        SkillCmd::List => Ok(Rendered::SkillList(SkillListPayload {
            version: rt.info.version.to_owned(),
            topics: TOPICS.iter().map(TopicSummary::from).collect(),
        })),
        SkillCmd::Status { harness, project } => {
            let filter = map_harnesses(harness);
            let integration = IntegrationReport::new(rt.harness_config);
            let report = run_status(rt.skill_install, &integration, &filter, *project);
            Ok(Rendered::SkillStatus(report))
        }
        SkillCmd::Install {
            harness,
            project,
            skill_only,
            print,
            dry_run,
            force,
            yes,
        } => {
            let harnesses = map_harnesses(harness);
            if *print {
                let report =
                    build_print_report(rt.skill_install, &harnesses, *project, *skill_only);
                return Ok(Rendered::SkillPrint(report));
            }
            let opts = InstallOptions {
                harnesses,
                project: *project,
                skill_only: *skill_only,
                dry_run: *dry_run,
                force: *force,
            };
            let integration = IntegrationReport::new(rt.harness_config);
            let plan = plan_install(rt.skill_install, &integration, &opts);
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
            let integration = IntegrationReport::new(rt.harness_config);
            let plan = plan_uninstall(rt.skill_install, &integration, &opts);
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
        SkillCmd::Compat { require, optional } => run_compat(require, optional, rt),
        SkillCmd::Generate {
            target,
            group,
            harness,
            out,
            check,
        } => run_generate(
            target.into_target(),
            group,
            harness,
            out.as_deref(),
            *check,
            rt,
        ),
    }
}

fn run_compat(
    require: &[String],
    optional: &[String],
    rt: &Runtime<'_>,
) -> Result<Rendered, BrotError> {
    for (flag, values) in [("--require", require), ("--optional", optional)] {
        for raw in values {
            if raw.trim().is_empty() {
                return Err(BrotError::new(
                    ErrorCode::Usage,
                    format!("{flag} capability name cannot be empty"),
                ));
            }
        }
    }
    let req_refs: Vec<&str> = if require.is_empty() {
        REQUIRED_PLUGIN_CAPABILITIES.to_vec()
    } else {
        require.iter().map(String::as_str).collect()
    };
    let opt_refs: Vec<&str> = if optional.is_empty() {
        OPTIONAL_PLUGIN_CAPABILITIES.to_vec()
    } else {
        optional.iter().map(String::as_str).collect()
    };
    let report = negotiate_capabilities(
        rt.info.version,
        rt.info.schema_version,
        rt.info.capabilities,
        &req_refs,
        &opt_refs,
    );
    Ok(Rendered::SkillCompat(Box::new(report)))
}

fn run_generate(
    target: bitrot_sanitation_core::skill::AssetTarget,
    groups: &[SkillAssetGroupArg],
    harnesses: &[SkillHarnessArg],
    out: Option<&std::path::Path>,
    check: bool,
    rt: &Runtime<'_>,
) -> Result<Rendered, BrotError> {
    let groups: Vec<AssetGroup> = groups
        .iter()
        .copied()
        .map(SkillAssetGroupArg::into_group)
        .collect();
    let harnesses = map_harnesses(harnesses);
    let Some(dir) = out else {
        return Ok(Rendered::SkillGenerate(Box::new(run_generate_print(
            target, &groups, &harnesses,
        ))));
    };
    let resolved = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        let cwd = rt.env.cwd.as_deref().ok_or_else(|| {
            BrotError::new(
                ErrorCode::Io,
                "cannot resolve relative --out path without a working directory",
            )
        })?;
        cwd.join(dir)
    };
    let report = if check {
        run_generate_check(rt.asset_output, &resolved, target, &groups, &harnesses)?
    } else {
        run_generate_write(rt.asset_output, &resolved, target, &groups, &harnesses)?
    };
    Ok(Rendered::SkillGenerate(Box::new(report)))
}

fn run_view(topic: Option<&str>, all: bool, rt: &Runtime<'_>) -> Result<Rendered, BrotError> {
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
            v: JSON_SCHEMA_V1,
            version,
            stub_version: STUB_VERSION,
            capabilities,
            mode: "topic",
            topic: Some(spec.slug),
            topics,
            content: spec.body.to_owned(),
        })));
    }

    if all {
        return Ok(Rendered::SkillView(Box::new(SkillViewPayload {
            v: JSON_SCHEMA_V1,
            version,
            stub_version: STUB_VERSION,
            capabilities,
            mode: "all",
            topic: None,
            topics,
            content: render_all_static(),
        })));
    }

    Ok(Rendered::SkillView(Box::new(SkillViewPayload {
        v: JSON_SCHEMA_V1,
        version,
        stub_version: STUB_VERSION,
        capabilities,
        mode: "overview",
        topic: None,
        topics,
        content: OVERVIEW_MD.to_owned(),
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

/// Exit error when `brot skill compat` reports missing required capabilities.
#[must_use]
pub(crate) fn compat_exit_error(report: &CapabilityNegotiation) -> Option<ReportedExit> {
    if report.compatible {
        return None;
    }
    Some(ReportedExit {
        error: BrotError::new(
            ErrorCode::SchemaTooNew,
            format!(
                "missing required capability(ies): {}",
                report.missing_required.join(", ")
            ),
        )
        .with_hint("upgrade brot to a build that advertises the required capabilities"),
        status: None,
    })
}

/// Exit error when `brot skill generate --check` detects missing or drifted assets.
#[must_use]
pub(crate) fn generate_exit_error(report: &GenerateReport) -> Option<ReportedExit> {
    if report.in_sync {
        return None;
    }
    let bad = report
        .assets
        .iter()
        .filter(|a| {
            matches!(
                a.status,
                AssetSyncStatus::Missing | AssetSyncStatus::Drifted
            )
        })
        .count();
    Some(ReportedExit {
        error: BrotError::new(
            ErrorCode::TargetChanged,
            format!("{bad} generated asset(s) are missing or out of date"),
        )
        .with_hint("run 'brot skill generate --out <dir>' to regenerate"),
        status: None,
    })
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

pub(crate) fn print_table(report: &SkillPrintReport, out: &mut dyn Write) -> io::Result<()> {
    for (idx, artifact) in report.artifacts.iter().enumerate() {
        if idx > 0 {
            writeln!(out)?;
        }
        let consumers = if artifact.harnesses.len() > 1 {
            artifact.harnesses.join(",")
        } else {
            artifact.harness.to_owned()
        };
        match &artifact.path {
            Some(path) => row!(
                out,
                "=== {consumers} {} ({}) — {path} ===",
                artifact.target,
                artifact.format
            )?,
            None => row!(
                out,
                "=== {consumers} {} ({}) ===",
                artifact.target,
                artifact.format
            )?,
        }
        out.write_all(artifact.content.as_bytes())?;
        if !artifact.content.ends_with('\n') {
            writeln!(out)?;
        }
    }
    Ok(())
}

pub(crate) fn print_names(report: &SkillPrintReport) -> Vec<String> {
    let mut out = Vec::new();
    for artifact in &report.artifacts {
        let label = artifact.path.as_deref().map_or_else(
            || format!("{}:{}", artifact.harness, artifact.target),
            safe_text,
        );
        if !out.contains(&label) {
            out.push(label);
        }
    }
    out
}

pub(crate) fn print_jsonl(report: &SkillPrintReport, out: &mut dyn Write) -> io::Result<()> {
    for artifact in &report.artifacts {
        json_line(
            out,
            &json!({
                "kind": "artifact",
                "v": report.v,
                "scope": report.scope,
                "artifact": artifact,
            }),
        )?;
    }
    Ok(())
}

pub(crate) fn compat_table(report: &CapabilityNegotiation, out: &mut dyn Write) -> io::Result<()> {
    let status = if report.compatible {
        "compatible"
    } else {
        "incompatible"
    };
    row!(
        out,
        "brot {} (schema v{}, hook envelope v{}): {status}",
        report.version,
        report.schema_version,
        report.hook_envelope_version
    )?;
    if !report.satisfied_required.is_empty() {
        row!(
            out,
            "  required ok:      {}",
            report.satisfied_required.join(", ")
        )?;
    }
    if !report.missing_required.is_empty() {
        row!(
            out,
            "  required missing: {}",
            report.missing_required.join(", ")
        )?;
    }
    if !report.satisfied_optional.is_empty() {
        row!(
            out,
            "  optional ok:      {}",
            report.satisfied_optional.join(", ")
        )?;
    }
    if !report.missing_optional.is_empty() {
        row!(
            out,
            "  optional missing: {}",
            report.missing_optional.join(", ")
        )?;
    }
    Ok(())
}

pub(crate) fn compat_names(report: &CapabilityNegotiation) -> Vec<String> {
    if report.compatible {
        report.satisfied_required.clone()
    } else {
        report.missing_required.clone()
    }
}

pub(crate) fn compat_jsonl(report: &CapabilityNegotiation, out: &mut dyn Write) -> io::Result<()> {
    json_line(out, report)
}

pub(crate) fn generate_table(report: &GenerateReport, out: &mut dyn Write) -> io::Result<()> {
    if report.mode == "print" {
        for (idx, asset) in report.assets.iter().enumerate() {
            if idx > 0 {
                writeln!(out)?;
            }
            row!(out, "=== {} ({}) ===", asset.path, asset.format)?;
            if let Some(content) = &asset.content {
                out.write_all(content.as_bytes())?;
                if !content.ends_with('\n') {
                    writeln!(out)?;
                }
            }
        }
        return Ok(());
    }
    let state = if report.in_sync { "in-sync" } else { "drifted" };
    row!(
        out,
        "brot skill generate [{}] ({}: {state})",
        report.target,
        report.mode
    )?;
    for asset in &report.assets {
        row!(
            out,
            "  {:<10}  {:<9}  {}",
            asset.status.as_str(),
            asset.group,
            asset.path
        )?;
    }
    Ok(())
}

pub(crate) fn generate_names(report: &GenerateReport) -> Vec<String> {
    if report.in_sync {
        report.assets.iter().map(|a| a.path.to_owned()).collect()
    } else {
        report
            .assets
            .iter()
            .filter(|a| {
                matches!(
                    a.status,
                    AssetSyncStatus::Missing | AssetSyncStatus::Drifted
                )
            })
            .map(|a| a.path.to_owned())
            .collect()
    }
}

pub(crate) fn generate_jsonl(report: &GenerateReport, out: &mut dyn Write) -> io::Result<()> {
    for asset in &report.assets {
        json_line(
            out,
            &json!({
                "kind": "asset",
                "v": report.v,
                "target": report.target,
                "mode": report.mode,
                "in_sync": report.in_sync,
                "asset": asset,
            }),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use bitrot_sanitation_core::skill::catalog::{
        MAX_OVERVIEW_LINES, OVERVIEW_MD, THIN_STUB_CLI_MD, THIN_STUB_PLUGIN_MD, TOPICS,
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
                "<fp>" => "sha256:0000000000000000000000000000000000000000000000000000000000000000"
                    .to_owned(),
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
    fn skill_view_is_pure_static_and_points_to_session_current_and_status() {
        use bitrot_sanitation_core::config::{CleanPolicy, DeleteMode};

        let mut h = crate::tests_support::Harness::new();
        h.config.clean.policy = CleanPolicy::ConfirmBatch;
        h.config
            .delete
            .mode_by_type
            .insert("file".to_owned(), DeleteMode::Trash);
        h.env.set_harness_session(
            bitrot_sanitation_core::model::Harness::ClaudeCode,
            Some("sess-1"),
        );

        // Overview is 100% pure static: zero DB opens, zero harness probes, line 1 points to
        // `brot session current -o json` and `brot status -o json`.
        let overview = h.ok(&["brot", "skill", "view"]);
        let first_line = overview.lines().next().unwrap_or_default();
        assert!(
            first_line.contains("brot session current -o json")
                && first_line.contains("brot status -o json"),
            "line 1 must point to session current & status, got: {first_line}"
        );
        assert!(!overview.contains("## Environment snapshot"));
        assert!(overview.contains("brot skill view cleanup"));
        assert!(overview.lines().count() <= MAX_OVERVIEW_LINES);
        assert_eq!(h.opens.get(), 0, "skill view must never open store");
        assert_eq!(
            h.read_only_opens.get(),
            0,
            "static skill view must never open read-only store"
        );
        assert!(
            h.harness_config.calls().is_empty(),
            "static skill view must never probe harness configs"
        );

        // `--static` is a backward-compatible no-op yielding identical bytes.
        let stat = h.ok(&["brot", "skill", "view", "--static"]);
        assert_eq!(overview, stat);

        // JSON output pins `"v": 1` and carries no live `environment` block.
        let view_json: serde_json::Value =
            serde_json::from_str(&h.ok(&["brot", "skill", "view", "-o", "json"])).unwrap();
        assert_eq!(view_json["v"], 1);
        assert_eq!(view_json["mode"], "overview");
        assert!(view_json.get("environment").is_none());

        let stat_json: serde_json::Value =
            serde_json::from_str(&h.ok(&["brot", "skill", "view", "--static", "-o", "json"]))
                .unwrap();
        assert_eq!(view_json, stat_json);

        // Single topic view is static and pins `"v": 1`.
        let topic_json: serde_json::Value =
            serde_json::from_str(&h.ok(&["brot", "skill", "view", "cleanup", "-o", "json"]))
                .unwrap();
        assert_eq!(topic_json["v"], 1);
        assert_eq!(topic_json["mode"], "topic");
        assert_eq!(topic_json["topic"], "cleanup");
        assert!(topic_json.get("environment").is_none());

        // --all concatenates overview and every topic with zero DB/hook reads.
        let all = h.ok(&["brot", "skill", "view", "--all"]);
        for t in TOPICS {
            assert!(all.contains(t.title), "missing topic title '{}'", t.title);
        }
        assert_eq!(h.read_only_opens.get(), 0);
        assert!(h.harness_config.calls().is_empty());

        // `skill status --harness codex` uses lazy IntegrationReport: probes ONLY Codex.
        let _ = h.ok(&[
            "brot",
            "skill",
            "status",
            "--harness",
            "codex",
            "-o",
            "json",
        ]);
        assert_eq!(
            h.harness_config.calls(),
            vec![bitrot_sanitation_core::model::Harness::Codex]
        );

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
        use bitrot_sanitation_core::model::Harness;
        use bitrot_sanitation_setup::FakeSkillInstall;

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
        use bitrot_sanitation_core::model::Harness;
        use bitrot_sanitation_setup::FakeSkillInstall;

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

    #[test]
    fn skill_install_print_is_read_only_across_formats_and_ignores_foreign_files() {
        use bitrot_sanitation_core::model::Harness;
        use bitrot_sanitation_core::skill::catalog::CLAUDE_HOOKS_JSON;
        use bitrot_sanitation_setup::FakeSkillInstall;

        let mut h = crate::tests_support::Harness::new();
        h.skill_install = FakeSkillInstall::with_detected(&[Harness::ClaudeCode]);
        h.skill_install
            .seed_file("/home/.claude/skills/brot/SKILL.md", "# foreign skill\n");

        // `--print` never writes, never prompts, and never fails on foreign files.
        let table = h.ok(&[
            "brot",
            "skill",
            "install",
            "--print",
            "--harness",
            "claude-code",
            "--no-input",
        ]);
        assert!(table.contains("=== claude-code skill (markdown)"));
        assert!(table.contains(THIN_STUB_CLI_MD));
        assert!(table.contains("=== claude-code hooks (json)"));
        assert!(table.contains(CLAUDE_HOOKS_JSON));
        assert_eq!(
            h.skill_install
                .file_text("/home/.claude/skills/brot/SKILL.md")
                .as_deref(),
            Some("# foreign skill\n"),
            "--print must not overwrite existing files"
        );
        assert!(
            h.skill_install
                .file_text("/home/.claude/settings.json")
                .is_none(),
            "--print must not create hook files"
        );
        assert_eq!(
            h.skill_install.receipt_count(),
            0,
            "--print must write zero receipts"
        );
        assert_eq!(h.opens.get(), 0);
        assert_eq!(h.read_only_opens.get(), 0);
        assert!(h.harness_config.calls().is_empty());

        // JSON contract stamps `"v": 1`.
        let doc: serde_json::Value = serde_json::from_str(&h.ok(&[
            "brot",
            "skill",
            "install",
            "--print",
            "--harness",
            "claude-code",
            "-o",
            "json",
        ]))
        .unwrap();
        assert_eq!(doc["v"], 1);
        assert_eq!(doc["scope"], "user");
        assert_eq!(doc["artifacts"].as_array().unwrap().len(), 2);

        // JSONL emits one line per artifact.
        let jsonl = h.ok(&[
            "brot",
            "skill",
            "install",
            "--print",
            "--harness",
            "claude-code",
            "-o",
            "jsonl",
        ]);
        assert_eq!(jsonl.lines().count(), 2);

        // Name format lists target paths.
        let names = h.ok(&[
            "brot",
            "skill",
            "install",
            "--print",
            "--harness",
            "claude-code",
            "--project",
            "--skill-only",
            "-o",
            "name",
        ]);
        assert_eq!(names, "/repo/.claude/skills/brot/SKILL.md\n");

        // Conflicting mutation flags are rejected with BROT201.
        assert_eq!(
            h.err(&["brot", "skill", "install", "--print", "--dry-run"]),
            "BROT201"
        );
        assert_eq!(
            h.err(&["brot", "skill", "install", "--print", "--force"]),
            "BROT201"
        );
    }

    #[test]
    fn skill_compat_and_generate_are_static_and_support_all_formats() {
        let h = crate::tests_support::Harness::new();

        // `brot skill compat` across json/table/name/jsonl without opening any DB.
        let compat_json: serde_json::Value =
            serde_json::from_str(&h.ok(&["brot", "skill", "compat", "-o", "json"])).unwrap();
        assert_eq!(compat_json["v"], 1);
        assert_eq!(compat_json["compatible"], true);
        assert_eq!(compat_json["hook_envelope_version"], 2);
        assert_eq!(
            compat_json["satisfied_required"],
            serde_json::json!(["guide-v1", "hook-v1"])
        );
        assert_eq!(
            compat_json["satisfied_optional"],
            serde_json::json!(["hook-v2"])
        );
        let compat_table = h.ok(&["brot", "skill", "compat"]);
        assert!(compat_table.contains("compatible"));
        assert!(compat_table.contains("guide-v1, hook-v1"));
        assert_eq!(
            h.ok(&["brot", "skill", "compat", "-o", "name"]),
            "guide-v1\nhook-v1\n"
        );
        assert_eq!(
            h.ok(&["brot", "skill", "compat", "-o", "jsonl"])
                .lines()
                .count(),
            1
        );

        // Passing `--require` without `--optional` preserves the documented `hook-v2` optional default.
        let req_only = h.ok(&[
            "brot",
            "skill",
            "compat",
            "--require",
            "guide-v1",
            "-o",
            "json",
        ]);
        let req_only_doc: serde_json::Value = serde_json::from_str(&req_only).unwrap();
        assert_eq!(req_only_doc["compatible"], true);
        assert_eq!(
            req_only_doc["satisfied_required"],
            serde_json::json!(["guide-v1"])
        );
        assert_eq!(
            req_only_doc["satisfied_optional"],
            serde_json::json!(["hook-v2"])
        );

        // Missing required capability fails with BROT501 while printing report on stdout.
        let (res, out) = h.run_with(
            &[
                "brot",
                "skill",
                "compat",
                "--require",
                "guide-v1",
                "--require",
                "missing-cap",
                "-o",
                "json",
            ],
            &crate::tests_support::INFO,
        );
        assert!(matches!(
            res,
            Err(crate::CliError::Reported { ref error, .. })
                if error.code == bitrot_sanitation_core::ErrorCode::SchemaTooNew
        ));
        let fail_doc: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(fail_doc["compatible"], false);
        assert_eq!(
            fail_doc["missing_required"],
            serde_json::json!(["missing-cap"])
        );

        // Empty --require token rejected with BROT201.
        assert_eq!(
            h.err(&["brot", "skill", "compat", "--require", "   "]),
            "BROT201"
        );

        // `brot skill generate` print, write, check, and drift detection.
        let gen_table = h.ok(&[
            "brot", "skill", "generate", "--group", "compat", "-o", "table",
        ]);
        assert!(gen_table.contains("=== compat.toml (toml) ==="));
        assert!(gen_table.contains("required_capabilities = [\"guide-v1\", \"hook-v1\"]"));

        let gen_write = h.ok(&[
            "brot", "skill", "generate", "--out", "bundle", "--group", "skill", "--group",
            "compat", "-o", "json",
        ]);
        let write_doc: serde_json::Value = serde_json::from_str(&gen_write).unwrap();
        assert_eq!(write_doc["mode"], "write");
        assert_eq!(write_doc["in_sync"], true);
        assert_eq!(write_doc["assets"].as_array().unwrap().len(), 2);
        assert!(
            h.asset_output
                .file_text(std::path::Path::new("/Users/s/bundle"), "compat.toml")
                .is_some()
        );

        let check_ok = h.ok(&[
            "brot", "skill", "generate", "--out", "bundle", "--group", "skill", "--group",
            "compat", "--check", "-o", "name",
        ]);
        assert_eq!(check_ok, "skills/brot/SKILL.md\ncompat.toml\n");

        // Drift compat.toml and confirm --check fails BROT509 with drifted path in -o name.
        h.asset_output.seed(
            "/Users/s/bundle",
            "compat.toml",
            bitrot_sanitation_core::skill::AssetFileState::File("stale\n".to_owned()),
        );
        let (drift_res, drift_names) = h.run_with(
            &[
                "brot", "skill", "generate", "--out", "bundle", "--group", "skill", "--group",
                "compat", "--check", "-o", "name",
            ],
            &crate::tests_support::INFO,
        );
        assert!(matches!(
            drift_res,
            Err(crate::CliError::Reported { ref error, .. })
                if error.code == bitrot_sanitation_core::ErrorCode::TargetChanged
        ));
        assert_eq!(drift_names, "compat.toml\n");

        // Zero DB opens across all static compat/generate operations.
        assert_eq!(h.opens.get(), 0);
        assert_eq!(h.read_only_opens.get(), 0);
    }
}
