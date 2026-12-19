//! `brot skill view|list|status|install|uninstall` front end.
//!
//! Dispatched before opening SQLite (and with fail-open config loading on
//! `view`) so reading or installing the built-in agent guide never creates or
//! migrates a database and keeps working even if a user's config is broken.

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
    ActionOutcome, HarnessSkillStatus, InstallOptions, ItemStatus, SkillAction,
    SkillMutationReport, SkillStatusReport, UninstallOptions, foreign_paths_requiring_consent,
    install as run_install, status as run_status, uninstall as run_uninstall,
};
use bitrot_sanitation_core::{BrotError, ErrorCode};
use serde::Serialize;
use serde_json::{Value, json};

use crate::commands::{SkillCmd, SkillHarnessArg};
use crate::render::{Rendered, ReportedExit, json_line, row};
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

/// Execute `brot skill …` before SQLite open or fatal config validation.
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
        } => {
            let topics: Vec<TopicSummary> = TOPICS.iter().map(TopicSummary::from).collect();
            let capabilities = rt.info.capabilities.to_vec();
            let version = rt.info.version.to_owned();

            if let Some(slug) = topic {
                let Some(spec) = find_topic(slug) else {
                    let mut err = BrotError::new(
                        ErrorCode::NotFound,
                        format!("unknown skill topic '{slug}'"),
                    );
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

            if *all {
                let environment = if *static_only {
                    None
                } else {
                    Some(probe_environment(rt, caller, explicit_config))
                };
                let content = match &environment {
                    Some(env) => {
                        let mut full = render_overview_with_live_header(env);
                        full = full.trim_end().to_owned();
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

            let environment = if *static_only {
                None
            } else {
                Some(probe_environment(rt, caller, explicit_config))
            };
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
            // R8.1 / R8.2: `--force` overrides the foreign-file guard, but does
            // not supply routine consent when replacing foreign files.
            if *force && !*dry_run && !*yes {
                let foreign =
                    foreign_paths_requiring_consent(rt.skill_install, rt.harness_config, &opts);
                if !foreign.is_empty() {
                    if no_input || !rt.env.stdin_tty {
                        return Err(BrotError::new(
                            ErrorCode::ConsentUnavailable,
                            format!(
                                "replacing foreign file(s) requires consent: {}",
                                foreign.join(", ")
                            ),
                        )
                        .with_hint("pass --yes with --force to confirm replacing foreign files"));
                    }
                    let question = format!(
                        "replace foreign file(s) not installed by brot?\n  {}\nproceed?",
                        foreign.join("\n  ")
                    );
                    if !(rt.prompt)(&question)? {
                        return Err(BrotError::new(
                            ErrorCode::ConsentUnavailable,
                            "declined replacing foreign file(s); nothing was changed",
                        ));
                    }
                }
            }
            let report = run_install(rt.skill_install, rt.harness_config, &opts);
            Ok(Rendered::SkillMutation(report))
        }
        SkillCmd::Uninstall {
            harness,
            project,
            skill_only,
            dry_run,
            yes: _,
        } => {
            // `uninstall` only removes files carrying brot's own ownership
            // markers and leaves foreign files and plugins untouched, so it is
            // safely idempotent without a destructive foreign-overwrite prompt.
            let opts = UninstallOptions {
                harnesses: map_harnesses(harness),
                project: *project,
                skill_only: *skill_only,
                dry_run: *dry_run,
            };
            let report = run_uninstall(rt.skill_install, rt.harness_config, &opts);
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
    let (config_status, config_warning, clean_policy, delete_mode, guard_mode) = match cfg_res {
        Ok(cfg) => extract_config_fields(&cfg),
        Err(err) => (
            "invalid".to_owned(),
            Some(format!("{} — run 'brot config validate'", err.message)),
            None,
            None,
            None,
        ),
    };

    let facts = (rt.database_facts)();
    let (db_status, db_note) = match (rt.open_unmigrated)() {
        Ok(UnmigratedStore::Current(_)) => ("ready".to_owned(), None),
        Ok(UnmigratedStore::Missing) => (
            "missing".to_owned(),
            Some(
                "run 'brot doctor --fix' to initialize; hooks record nothing until then".to_owned(),
            ),
        ),
        Ok(UnmigratedStore::Behind(v)) => (
            "behind".to_owned(),
            Some(format!(
                "schema v{v} < v{}; run 'brot doctor --fix' to migrate",
                facts.latest
            )),
        ),
        Err(err) => ("unreadable".to_owned(), Some(err.message)),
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
        config_status,
        config_warning,
        clean_policy,
        delete_mode,
        guard_mode,
        db_status,
        db_note,
        harness,
        hooks,
    }
}

fn extract_config_fields(
    cfg: &Config,
) -> (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    let guard = if !cfg.guard.enabled {
        "disabled".to_owned()
    } else {
        cfg.guard.mode.as_str().to_owned()
    };
    (
        "ok".to_owned(),
        None,
        Some(cfg.clean.policy.as_str().to_owned()),
        Some(cfg.delete.mode.as_str().to_owned()),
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
            Some(Trust::Trusted | Trust::NotApplicable) => "declared (active)".to_owned(),
            Some(Trust::NotTrusted | Trust::PartlyTrusted) => match harness {
                Harness::Codex => "declared (not trusted — open /hooks in Codex)".to_owned(),
                Harness::Muse => {
                    "declared (not approved — run 'muse plugins approve brot')".to_owned()
                }
                _ => "declared (not trusted — run 'brot doctor')".to_owned(),
            },
            Some(Trust::Mixed) => "declared (mixed trust — run 'brot doctor')".to_owned(),
            Some(Trust::Unknown) | None => "declared".to_owned(),
        },
        Declaration::NotDeclared => match harness {
            Harness::Muse => "not declared (install brot Muse plugin)".to_owned(),
            _ => format!(
                "not declared (run 'brot skill install --harness {}')",
                harness.as_str()
            ),
        },
        Declaration::Unknown => "unknown (run 'brot doctor')".to_owned(),
    }
}

/// Exit error for `brot skill install` / `uninstall` after results print (R6.3).
#[must_use]
pub(crate) fn exit_error(report: &SkillMutationReport) -> Option<ReportedExit> {
    let error = report.first_error()?;
    let failures = report
        .actions
        .iter()
        .filter(|a| matches!(a.outcome, ActionOutcome::Conflict | ActionOutcome::Failed))
        .count();
    let status = if failures > 1 { Some(1) } else { None };
    Some(ReportedExit { error, status })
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
    row!(out, "\n{} ({presence})", h.display_name)?;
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
        "brot skill {} [{}]{mode}",
        report.operation,
        report.scope
    )?;
    for action in &report.actions {
        render_action(action, out)?;
    }
    if !report.next_steps.is_empty() {
        row!(out, "\nNext steps:")?;
        for step in &report.next_steps {
            row!(out, "  {step}")?;
        }
    }
    Ok(())
}

fn render_action(a: &SkillAction, out: &mut dyn Write) -> io::Result<()> {
    let outcome = match a.outcome {
        ActionOutcome::Installed => "installed",
        ActionOutcome::Updated => "updated",
        ActionOutcome::Replaced => "replaced",
        ActionOutcome::Removed => "removed",
        ActionOutcome::Unchanged => "unchanged",
        ActionOutcome::Skipped => "skipped",
        ActionOutcome::ManualRequired => "manual",
        ActionOutcome::Conflict => "conflict",
        ActionOutcome::Failed => "failed",
    };
    match &a.path {
        Some(p) => row!(
            out,
            "  {:<12}  {:<5}  {:<10}  {} ({})",
            a.harness,
            a.target,
            outcome,
            p,
            a.detail
        ),
        None => row!(
            out,
            "  {:<12}  {:<5}  {:<10}  {}",
            a.harness,
            a.target,
            outcome,
            a.detail
        ),
    }
}

pub(crate) fn mutation_names(report: &SkillMutationReport) -> Vec<String> {
    let mut out = Vec::new();
    for a in &report.actions {
        if let Some(p) = &a.path
            && !out.contains(p)
        {
            out.push(p.clone());
        }
    }
    out
}

pub(crate) fn mutation_jsonl(report: &SkillMutationReport, out: &mut dyn Write) -> io::Result<()> {
    for a in &report.actions {
        json_line(out, a)?;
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
        OVERVIEW_MD, THIN_STUB_CLI_MD, THIN_STUB_PLUGIN_MD, TOPICS,
    };
    use clap::Parser;

    use crate::Cli;

    /// Extract every `brot ...` command snippet (from fenced `sh` blocks and
    /// inline backticks) and verify it parses against the real `clap` grammar.
    /// This guarantees embedded skill guidance cannot drift from the CLI.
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

        let mut checked = 0usize;
        for (source, text) in docs {
            for cmd in extract_brot_commands(text) {
                let argv = instantiate_placeholders(&cmd);
                // `brot <cmd> --help` is explicitly valid help output (`DisplayHelp`),
                // so accept Ok(_) or Err(DisplayHelp).
                match Cli::try_parse_from(&argv) {
                    Ok(_) => {}
                    Err(e) if e.kind() == clap::error::ErrorKind::DisplayHelp => {}
                    Err(e) => panic!(
                        "embedded skill doc '{source}' has invalid CLI snippet:\n  snippet: {cmd}\n  argv: {argv:?}\n  clap error: {e}"
                    ),
                }
                checked += 1;
            }
        }
        assert!(
            checked >= 35,
            "expected to validate at least 35 embedded brot commands, checked {checked}"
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
                        push_if_brot_cmd(&mut cmds, &continuation);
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
                    push_if_brot_cmd(&mut cmds, &continuation);
                    continuation.clear();
                }
            } else {
                // Inline backticks on non-fenced lines.
                let mut rest = line;
                while let Some(start) = rest.find('`') {
                    let after = &rest[start + 1..];
                    let Some(end) = after.find('`') else {
                        break;
                    };
                    let snippet = after[..end].trim();
                    push_if_brot_cmd(&mut cmds, snippet);
                    rest = &after[end + 1..];
                }
            }
        }
        cmds
    }

    fn push_if_brot_cmd(out: &mut Vec<String>, snippet: &str) {
        let s = snippet.trim();
        if !s.starts_with("brot ") {
            return;
        }
        // Skip prose templates with literal ellipsis or metavariable command slots
        // (`brot <cmd> --help`, `brot object clean` without required args when used as a noun phrase).
        if s.contains('…')
            || s.contains("...")
            || s.starts_with("brot <")
            || s == "brot object clean"
            || s == "brot object register"
            || s == "brot quarantine purge"
        {
            return;
        }
        out.push(s.to_owned());
    }

    fn instantiate_placeholders(cmd: &str) -> Vec<String> {
        let tokens = split_shell_words(cmd);
        tokens
            .into_iter()
            .map(|tok| match tok.as_str() {
                "<obj>" | "<id>" => "obj_1".to_owned(),
                "<blk>" => "blk_1".to_owned(),
                "<ses>" => "ses_1".to_owned(),
                "<topic>" => "cleanup".to_owned(),
                "<harness>" => "claude-code".to_owned(),
                "<event>" => "session-start".to_owned(),
                "<cmd>" => "rm -rf ./tmp".to_owned(),
                "<path>" => "./tmp/file".to_owned(),
                "<url>" => "https://github.com/owner/repo/pull/1".to_owned(),
                "<key>" => "BROT504:dirty-tree".to_owned(),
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
        use bitrot_sanitation_core::config::CleanPolicy;
        use bitrot_sanitation_core::skill::catalog::MAX_OVERVIEW_LINES;

        let mut h = crate::tests_support::Harness::new();
        h.config.clean.policy = CleanPolicy::ConfirmBatch;
        h.env.claude_code_session_id = Some("sess-1".to_owned());

        // Live overview includes active policy and detected harness hooks, never opens migrating store.
        let live = h.ok(&["brot", "skill", "view"]);
        assert!(live.contains("## Environment snapshot"));
        assert!(live.contains("policy = confirm-batch"));
        assert!(live.contains("claude-code"));
        assert!(live.contains("brot skill view cleanup"));
        assert_eq!(
            h.opens.get(),
            0,
            "skill view must never open migrating store"
        );

        // Static overview omits Environment snapshot and stays within line budget.
        let stat = h.ok(&["brot", "skill", "view", "--static"]);
        assert!(!stat.contains("## Environment snapshot"));
        assert!(stat.lines().count() <= MAX_OVERVIEW_LINES);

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
    fn skill_list_supports_all_output_formats_and_ls_alias() {
        let h = crate::tests_support::Harness::new();
        let names = h.ok(&["brot", "skill", "list", "-o", "name"]);
        let ls_names = h.ok(&["brot", "skill", "ls", "-o", "name"]);
        assert_eq!(names, ls_names);
        let slugs: Vec<&str> = names.lines().collect();
        let expected: Vec<&str> = TOPICS.iter().map(|t| t.slug).collect();
        assert_eq!(slugs, expected);

        let jsonl = h.ok(&["brot", "skill", "list", "-o", "jsonl"]);
        assert_eq!(jsonl.lines().count(), TOPICS.len());
    }

    #[test]
    fn skill_install_force_requires_consent_for_foreign_files() {
        use bitrot_sanitation_core::fakes::FakeSkillInstall;
        use bitrot_sanitation_core::model::Harness;

        let mut h = crate::tests_support::Harness::new();
        h.skill_install = FakeSkillInstall::with_detected(&[Harness::ClaudeCode]);
        h.skill_install
            .seed_file("/home/.claude/skills/brot/SKILL.md", "# foreign skill\n");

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
    }
}
