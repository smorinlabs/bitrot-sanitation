//! `brot rule list`, `brot rule view <id>`, and `brot rule explain "<cmd>"`.
//!
//! Reads directly from the central [`bitrot_sanitation_core::rules`] registry
//! and the active merged [`Config`]. Dispatched before the database is opened
//! so rule inspection never creates or migrates a database.

use std::io::{self, Write};
use std::path::{Path, PathBuf};

use bitrot_sanitation_core::clean::CleanEnv;
use bitrot_sanitation_core::clean::deny::DenyList;
use bitrot_sanitation_core::config::{Config, ParseConfig, RecognizeConfig};
use bitrot_sanitation_core::model::Harness;
use bitrot_sanitation_core::ports::FsPort;
use bitrot_sanitation_core::recognize::{
    CommandCall, DeleteCall, DeleteTarget, recognize_command_with_config,
    recognize_deletes_with_vars,
};
use bitrot_sanitation_core::rules::{
    self, CaptureRuleAction, GuardRuleAction, HarnessSupportStatus, MatchingCriteria,
    ProjectPolicy, RuleFamily, RuleSpec,
};
use bitrot_sanitation_core::{BrotError, ErrorCode};
use serde::Serialize;
use serde_json::json;

use crate::commands::{RuleCmd, RuleFamilyArg, RuleHarnessArg, RulePhaseArg};
use crate::config::OriginInfo;
use crate::render::{Rendered, json_line, row};

/// One harness's support status for a rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HarnessSupportView {
    /// Harness identifier (`claude-code`, `codex`, `muse`, `opencode`, `antigravity`).
    pub harness: &'static str,
    /// `supported` or `unsupported-by-harness`.
    pub status: &'static str,
    /// Explanation when `status == "unsupported-by-harness"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

/// Summary row for one rule in `brot rule list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleSummaryView {
    /// Fixed Ruff-style rule code (for example `G104`, `C101`, `P102`).
    pub code: &'static str,
    /// Full rule ID (for example `guard.git-push-delete`).
    pub id: &'static str,
    /// Short key under `[recognize.rules]`, `[guard.rules]`, or `[recognize.parse]`.
    pub config_key: &'static str,
    /// Rule family (`capture`, `guard`, `parse`).
    pub family: RuleFamily,
    /// Built-in default state label.
    pub default: &'static str,
    /// Effective state under the active configuration.
    pub effective: &'static str,
    /// Whether a master switch (`guard.enabled = false` or `recognize.enabled = false`)
    /// is currently suppressing this rule.
    pub suppressed_by_master: bool,
    /// Configuration layer/file that supplied the effective state.
    pub origin: OriginInfo,
    /// Concise one-line description.
    pub summary: &'static str,
    /// Object types produced or protected.
    pub object_types: &'static [&'static str],
    /// Wire-protocol support across harnesses.
    pub harnesses: Vec<HarnessSupportView>,
}

/// Payload for `brot rule list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleListView {
    /// Effective `guard.enabled` master kill switch.
    pub guard_enabled: bool,
    /// Effective `guard.mode`.
    pub guard_mode: &'static str,
    /// Effective `recognize.enabled` master kill switch.
    pub recognize_enabled: bool,
    /// Matching rules in canonical registry order.
    pub rules: Vec<RuleSummaryView>,
    /// Whether `--show-origin` was requested.
    #[serde(skip)]
    pub show_origin: bool,
}

/// Full detail payload for `brot rule view <id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleDetailView {
    /// Fixed Ruff-style rule code (for example `G104`).
    pub code: &'static str,
    /// Full rule ID.
    pub id: &'static str,
    /// Short config key.
    pub config_key: &'static str,
    /// TOML table path (`recognize.rules`, `guard.rules`, `recognize.parse`).
    pub config_table: &'static str,
    /// Rule family.
    pub family: RuleFamily,
    /// First version shipping this rule.
    pub since: &'static str,
    /// Concise description.
    pub summary: &'static str,
    /// Built-in default state label.
    pub default: &'static str,
    /// Effective state under active config.
    pub effective: &'static str,
    /// Whether suppressed by a master kill switch.
    pub suppressed_by_master: bool,
    /// Effective state origin.
    pub origin: OriginInfo,
    /// Project-config policy.
    pub project_policy: ProjectPolicy,
    /// Human-readable project-config policy text.
    pub project_policy_text: &'static str,
    /// Object types produced or protected.
    pub object_types: &'static [&'static str],
    /// Structured matching criteria.
    pub criteria: MatchingCriteria,
    /// Representative commands/calls that match.
    pub examples_match: &'static [&'static str],
    /// Representative commands/calls that are ignored.
    pub examples_ignore: &'static [&'static str],
    /// Per-harness support matrix.
    pub harnesses: Vec<HarnessSupportView>,
    /// Copy-paste TOML configuration snippet.
    pub config_snippet: String,
}

/// One capture match produced by `brot rule explain`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExplainCaptureHit {
    /// Fixed Ruff-style rule code (`C101`..`C401`).
    pub rule_code: &'static str,
    /// Full rule ID (`capture.<key>`).
    pub rule_id: &'static str,
    /// Effective state under active config (`on`, `hint`, `off`).
    pub effective: &'static str,
    /// Whether this match would actually auto-register under active config.
    pub active: bool,
    /// Why it would not auto-register when `active == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suppressed_reason: Option<String>,
    /// `brot` object type (`worktree`, `branch`, `pr`, `file`, `directory`).
    pub object_type: &'static str,
    /// Raw locator input parsed from the command.
    pub target: String,
    /// Optional git remote (for `capture.git-push-remote-branch`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// Resolved repo/working directory for the candidate, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// One guard match produced by `brot rule explain`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExplainGuardHit {
    /// Fixed Ruff-style rule code (`G101`..`G304`).
    pub rule_code: &'static str,
    /// Full rule ID (`guard.<key>`).
    pub rule_id: &'static str,
    /// Effective action under active config (`block`, `warn`, `ignore`).
    pub effective: &'static str,
    /// Whether this guard rule can fire (`block` or `warn`) under active config.
    pub active: bool,
    /// Why it is suppressed when `active == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suppressed_reason: Option<String>,
    /// Target kind (`path`, `worktree`, `worktree-prune`, `branch`, `remote-branch`, `pr`, `api-remote-ref`).
    pub target_kind: &'static str,
    /// Human-readable parsed target.
    pub target: String,
}

/// Payload for `brot rule explain "<command>"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleExplainView {
    /// The shell command analyzed.
    pub command: String,
    /// Working directory used for relative path resolution, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Effective `recognize.enabled`.
    pub recognize_enabled: bool,
    /// Effective `guard.enabled`.
    pub guard_enabled: bool,
    /// Effective `guard.mode`.
    pub guard_mode: &'static str,
    /// Effective `[recognize.parse]` normalizer flags.
    pub parse: ParseConfig,
    /// Capture hits (populated when phase is `capture` or `both`).
    pub capture: Vec<ExplainCaptureHit>,
    /// Guard hits (populated when phase is `guard` or `both`).
    pub guard: Vec<ExplainGuardHit>,
    /// Requested phase (`capture`, `guard`, or `both`).
    pub phase: &'static str,
}

/// Execute `brot rule <list|view|explain>` without opening the database.
///
/// # Errors
/// `BROT102` when `brot rule view <id>` names an unknown rule, or `BROT101`
/// for an invalid `--state` filter.
pub(crate) fn run(
    cmd: &RuleCmd,
    config: &Config,
    cwd: Option<&Path>,
    home: Option<&Path>,
    clean_env: Option<&CleanEnv>,
    fs: Option<&dyn FsPort>,
) -> Result<Rendered, BrotError> {
    match cmd {
        RuleCmd::List {
            family,
            harness,
            state,
            show_origin,
        } => Ok(Rendered::RuleList(Box::new(build_list(
            config,
            family.map(RuleFamilyArg::into_family),
            harness.map(RuleHarnessArg::into_harness),
            state.as_deref(),
            *show_origin,
        )?))),
        RuleCmd::View { id } => {
            let spec = rules::find_rule(id).ok_or_else(|| {
                BrotError::new(ErrorCode::NotFound, format!("unknown rule '{id}'"))
                    .with_hint("run 'brot rule list' to see every built-in rule code, ID, and key")
            })?;
            Ok(Rendered::RuleDetail(Box::new(build_detail(spec, config))))
        }
        RuleCmd::Explain {
            command,
            cwd: flag_cwd,
            phase,
        } => {
            let effective_cwd: Option<PathBuf> = match flag_cwd {
                Some(p) if p.is_absolute() => Some(p.clone()),
                Some(rel) => {
                    let base = cwd.ok_or_else(|| {
                        BrotError::new(
                            ErrorCode::Usage,
                            format!(
                                "cannot resolve relative --cwd '{}' without a working directory",
                                rel.display()
                            ),
                        )
                        .with_hint("pass an absolute path to --cwd")
                    })?;
                    Some(base.join(rel))
                }
                None => cwd.map(Path::to_path_buf),
            };
            Ok(Rendered::RuleExplain(Box::new(build_explain(
                command,
                effective_cwd.as_deref(),
                home,
                clean_env,
                fs,
                *phase,
                config,
            ))))
        }
    }
}

fn harness_views(spec: &RuleSpec) -> Vec<HarnessSupportView> {
    spec.harnesses
        .entries()
        .into_iter()
        .map(|(h, st)| HarnessSupportView {
            harness: h.as_str(),
            status: st.as_str(),
            reason: st.reason(),
        })
        .collect()
}

fn effective_state(spec: &RuleSpec, config: &Config) -> (&'static str, bool, OriginInfo) {
    match spec.family {
        RuleFamily::Capture => {
            let state = config.recognize.effective_rule(spec.config_key).as_str();
            let suppressed = !config.recognize.enabled;
            let key = format!("recognize.rules.{}", spec.config_key);
            let origin = if suppressed {
                OriginInfo::for_key(config, "recognize.enabled")
            } else if config.origin_layers.contains_key(&key) {
                OriginInfo::for_key(config, &key)
            } else {
                OriginInfo::default_origin()
            };
            (state, suppressed, origin)
        }
        RuleFamily::Guard => {
            let state = config.guard.effective_rule(spec.config_key).as_str();
            let suppressed = !config.guard.enabled;
            let key = format!("guard.rules.{}", spec.config_key);
            let origin = if suppressed {
                OriginInfo::for_key(config, "guard.enabled")
            } else if config.origin_layers.contains_key(&key) {
                OriginInfo::for_key(config, &key)
            } else if config.origin_layers.contains_key("guard.mode") {
                OriginInfo::for_key(config, "guard.mode")
            } else {
                OriginInfo::default_origin()
            };
            (state, suppressed, origin)
        }
        RuleFamily::Parse => {
            let enabled = config.recognize.effective_parse(spec.config_key);
            let state = if enabled { "on" } else { "off" };
            let suppressed = !config.recognize.enabled;
            let key = format!("recognize.parse.{}", spec.config_key);
            let origin = if suppressed {
                OriginInfo::for_key(config, "recognize.enabled")
            } else if config.origin_layers.contains_key(&key) {
                OriginInfo::for_key(config, &key)
            } else {
                OriginInfo::default_origin()
            };
            (state, suppressed, origin)
        }
    }
}

fn build_list(
    config: &Config,
    family: Option<RuleFamily>,
    harness: Option<Harness>,
    state_filter: Option<&str>,
    show_origin: bool,
) -> Result<RuleListView, BrotError> {
    if let Some(st) = state_filter {
        let valid = ["on", "hint", "off", "block", "warn", "ignore"];
        if !valid.contains(&st) {
            return Err(BrotError::new(
                ErrorCode::Usage,
                format!(
                    "unknown --state '{st}' (expected one of: {})",
                    valid.join(", ")
                ),
            ));
        }
    }
    let mut rows = Vec::new();
    for spec in rules::all_rules() {
        if let Some(f) = family
            && spec.family != f
        {
            continue;
        }
        if let Some(h) = harness
            && matches!(
                spec.harnesses.for_harness(h),
                HarnessSupportStatus::Unsupported(_)
            )
        {
            continue;
        }
        let (effective, suppressed, origin) = effective_state(spec, config);
        if let Some(want) = state_filter
            && effective != want
        {
            continue;
        }
        rows.push(RuleSummaryView {
            code: spec.code,
            id: spec.id,
            config_key: spec.config_key,
            family: spec.family,
            default: spec.default_state.label(),
            effective,
            suppressed_by_master: suppressed,
            origin,
            summary: spec.summary,
            object_types: spec.object_types,
            harnesses: harness_views(spec),
        });
    }
    rows.sort_by_key(|r| r.code);
    Ok(RuleListView {
        guard_enabled: config.guard.enabled,
        guard_mode: config.guard.mode.as_str(),
        recognize_enabled: config.recognize.enabled,
        rules: rows,
        show_origin,
    })
}

fn build_detail(spec: &RuleSpec, config: &Config) -> RuleDetailView {
    let (effective, suppressed, origin) = effective_state(spec, config);
    let config_snippet = match spec.family {
        RuleFamily::Capture if spec.config_key == "cloud-cli" => format!(
            "[recognize.rules]\n{} = \"hint\"   # hint | off (hint-only; 'on' is rejected; or use fixed code: {} = \"hint\")\n\n# Disable all auto-capture rules:\n# [recognize]\n# enabled = false",
            spec.config_key, spec.code
        ),
        RuleFamily::Capture => format!(
            "[recognize.rules]\n{} = \"on\"   # on | hint | off (supported actions vary by rule; or use fixed code: {} = \"on\")\n\n# Disable all auto-capture rules:\n# [recognize]\n# enabled = false",
            spec.config_key, spec.code
        ),
        RuleFamily::Guard => format!(
            "[guard]\nmode = \"block\"   # off | warn | block\n\n[guard.rules]\n{} = \"block\"   # block | warn | ignore (or use fixed code: {} = \"block\")\n\n# Disable ALL guards in one line:\n# [guard]\n# enabled = false",
            spec.config_key, spec.code
        ),
        RuleFamily::Parse => format!(
            "[recognize.parse]\n{} = true   # true | false (or use fixed code: {} = true)",
            spec.config_key, spec.code
        ),
    };
    RuleDetailView {
        code: spec.code,
        id: spec.id,
        config_key: spec.config_key,
        config_table: spec.family.config_table(),
        family: spec.family,
        since: spec.since,
        summary: spec.summary,
        default: spec.default_state.label(),
        effective,
        suppressed_by_master: suppressed,
        origin,
        project_policy: spec.project_policy,
        project_policy_text: spec.project_policy.describe(),
        object_types: spec.object_types,
        criteria: spec.criteria,
        examples_match: spec.examples_match,
        examples_ignore: spec.examples_ignore,
        harnesses: harness_views(spec),
        config_snippet,
    }
}

fn build_explain(
    command: &str,
    cwd: Option<&Path>,
    home: Option<&Path>,
    clean_env: Option<&CleanEnv>,
    fs: Option<&dyn FsPort>,
    phase: RulePhaseArg,
    config: &Config,
) -> RuleExplainView {
    let mut capture_hits = Vec::new();
    let mut guard_hits = Vec::new();

    if matches!(phase, RulePhaseArg::Capture | RulePhaseArg::Both) {
        // Probe with every capture rule turned on while honoring active `[recognize.parse]`
        // so `brot rule explain` can report BOTH active captures and matches that are
        // currently disabled by `recognize.enabled = false` or `[recognize.rules]`.
        let mut probe_cfg = RecognizeConfig {
            enabled: true,
            file_exclude_prefixes: config.recognize.file_exclude_prefixes.clone(),
            cloud: config.recognize.cloud.clone(),
            rules: config.recognize.rules.clone(),
            parse: config.recognize.parse,
        };
        for spec in rules::rules_in_family(RuleFamily::Capture) {
            let probe_act = if spec.config_key == "cloud-cli" {
                CaptureRuleAction::Hint
            } else {
                CaptureRuleAction::On
            };
            probe_cfg
                .rules
                .insert(spec.config_key.to_owned(), probe_act);
        }
        let call = CommandCall {
            command,
            cwd,
            stdout: None,
            failed: false,
            home,
            git_env: false,
        };
        let recognized = recognize_command_with_config(&call, &probe_cfg);
        for c in recognized.candidates {
            let key = c.rule.as_str();
            let eff = config.recognize.effective_rule(key);
            let active = config.recognize.enabled && eff == CaptureRuleAction::On;
            let suppressed_reason = if !config.recognize.enabled {
                Some("recognize.enabled = false".to_owned())
            } else if !active {
                Some(format!("{} is '{}'", c.rule.rule_id(), eff.as_str()))
            } else {
                None
            };
            let rule_code = rules::find_rule(c.rule.rule_id()).map_or("", |s| s.code);
            capture_hits.push(ExplainCaptureHit {
                rule_code,
                rule_id: c.rule.rule_id(),
                effective: eff.as_str(),
                active,
                suppressed_reason,
                object_type: c.type_key,
                target: c.raw.input,
                remote: c.raw.remote,
                cwd: c.raw.repo.or(c.raw.cwd).map(|p| p.display().to_string()),
            });
        }
        for cm in recognized.cloud {
            let eff = config.recognize.effective_rule("cloud-cli");
            let active = config.recognize.enabled && eff == CaptureRuleAction::Hint;
            let suppressed_reason = if !config.recognize.enabled {
                Some("recognize.enabled = false".to_owned())
            } else if !active {
                Some(format!("capture.cloud-cli is '{}'", eff.as_str()))
            } else {
                None
            };
            capture_hits.push(ExplainCaptureHit {
                rule_code: "C401",
                rule_id: "capture.cloud-cli",
                effective: eff.as_str(),
                active,
                suppressed_reason,
                object_type: "cloud",
                target: format!("{} ({})", cm.resource_type, cm.argv.join(" ")),
                remote: None,
                cwd: cwd.map(|p| p.display().to_string()),
            });
        }
    }

    if matches!(phase, RulePhaseArg::Guard | RulePhaseArg::Both) {
        let targets = recognize_deletes_with_vars(
            &DeleteCall {
                command,
                cwd,
                home,
                git_env: false,
            },
            config.recognize.parse.static_var_assign,
        );
        let deny_list = clean_env.and_then(|env| DenyList::build(env, config).ok());
        let deny_eff = config.guard.effective_rule("deny-list");
        for t in targets {
            let rule = t.rule();
            let eff = config.guard.effective_rule(rule.as_str());
            let active = eff != GuardRuleAction::Ignore;
            let suppressed_reason = if !config.guard.enabled {
                Some("guard.enabled = false (master kill switch)".to_owned())
            } else if !active {
                Some(format!(
                    "{} is 'ignore' (guard.mode = '{}')",
                    rule.rule_id(),
                    config.guard.mode.as_str()
                ))
            } else {
                None
            };
            let (target_kind, target_desc) = describe_delete_target(&t);
            let rule_code = rules::find_rule(rule.rule_id()).map_or("", |s| s.code);
            guard_hits.push(ExplainGuardHit {
                rule_code,
                rule_id: rule.rule_id(),
                effective: eff.as_str(),
                active,
                suppressed_reason,
                target_kind,
                target: target_desc,
            });

            // Independent deny-list (`G304`) check mirroring `guard::prepare`:
            // fires even if the path's own delete rule (e.g. `G301`) is `ignore`.
            if let (Some(dl), Some(fs_port)) = (&deny_list, fs) {
                let check_path = match &t {
                    DeleteTarget::Path {
                        path, recursive, ..
                    } if path.is_absolute() => Some((path.as_path(), *recursive)),
                    DeleteTarget::Worktree { path, .. } if path.is_absolute() => {
                        Some((path.as_path(), false))
                    }
                    _ => None,
                };
                if let Some((path, recursive)) = check_path
                    && let Ok(Some(denial)) = dl.matches_target(path, recursive, fs_port)
                {
                    let deny_active = deny_eff != GuardRuleAction::Ignore;
                    let deny_suppressed = if !config.guard.enabled {
                        Some("guard.enabled = false (master kill switch)".to_owned())
                    } else if !deny_active {
                        Some(format!(
                            "guard.deny-list is 'ignore' (guard.mode = '{}')",
                            config.guard.mode.as_str()
                        ))
                    } else {
                        None
                    };
                    guard_hits.push(ExplainGuardHit {
                        rule_code: "G304",
                        rule_id: "guard.deny-list",
                        effective: deny_eff.as_str(),
                        active: deny_active,
                        suppressed_reason: deny_suppressed,
                        target_kind: "protected",
                        target: format!("{} ({})", path.display(), denial.why),
                    });
                }
            }
        }
    }

    RuleExplainView {
        command: command.to_owned(),
        cwd: cwd.map(|p| p.display().to_string()),
        recognize_enabled: config.recognize.enabled,
        guard_enabled: config.guard.enabled,
        guard_mode: config.guard.mode.as_str(),
        parse: config.recognize.parse,
        capture: capture_hits,
        guard: guard_hits,
        phase: phase.as_str(),
    }
}

fn describe_delete_target(target: &DeleteTarget) -> (&'static str, String) {
    match target {
        DeleteTarget::Path {
            path, recursive, ..
        } => {
            let suffix = if *recursive { " (recursive)" } else { "" };
            ("path", format!("{}{suffix}", path.display()))
        }
        DeleteTarget::Worktree { path, .. } => ("worktree", path.display().to_string()),
        DeleteTarget::WorktreePrune { repo_dir } => (
            "worktree-prune",
            repo_dir
                .as_deref()
                .map_or_else(|| "<cwd>".to_owned(), |p| p.display().to_string()),
        ),
        DeleteTarget::Branch {
            ref_name, repo_dir, ..
        } => (
            "branch",
            match repo_dir {
                Some(r) => format!("{ref_name} in {}", r.display()),
                None => ref_name.clone(),
            },
        ),
        DeleteTarget::RemoteBranch {
            remote,
            ref_name,
            repo_dir,
            ..
        } => (
            "remote-branch",
            match repo_dir {
                Some(r) => format!("{remote}:{ref_name} in {}", r.display()),
                None => format!("{remote}:{ref_name}"),
            },
        ),
        DeleteTarget::Pr {
            url, number, repo, ..
        } => (
            "pr",
            if let Some(u) = url {
                u.clone()
            } else {
                match (repo, number) {
                    (Some(r), Some(n)) => format!("{r}#{n}"),
                    (None, Some(n)) => format!("#{n}"),
                    _ => "<pr>".to_owned(),
                }
            },
        ),
        DeleteTarget::ApiRemoteRef {
            owner_repo,
            ref_name,
            ..
        } => ("api-remote-ref", format!("{owner_repo}:{ref_name}")),
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// Table rendering for `brot rule list`.
pub(crate) fn list_table(v: &RuleListView, out: &mut dyn Write) -> io::Result<()> {
    if !v.guard_enabled {
        row!(
            out,
            "note: guard.enabled = false (all guard rules are turned off)"
        )?;
    }
    if !v.recognize_enabled {
        row!(
            out,
            "note: recognize.enabled = false (all capture rules are turned off)"
        )?;
    }
    if v.rules.is_empty() {
        return row!(out, "no matching rules");
    }
    let code_w = v
        .rules
        .iter()
        .map(|r| r.code.len())
        .max()
        .unwrap_or(4)
        .max(4);
    let id_w = v.rules.iter().map(|r| r.id.len()).max().unwrap_or(2).max(2);
    let fam_w = 7;
    let def_w = v
        .rules
        .iter()
        .map(|r| r.default.len())
        .max()
        .unwrap_or(7)
        .max(7);
    let eff_w = v
        .rules
        .iter()
        .map(|r| r.effective.len())
        .max()
        .unwrap_or(9)
        .max(9);
    if v.show_origin {
        row!(
            out,
            "{:<code_w$}  {:<id_w$}  {:<fam_w$}  {:<def_w$}  {:<eff_w$}  ORIGIN  SUMMARY",
            "CODE",
            "ID",
            "FAMILY",
            "DEFAULT",
            "EFFECTIVE"
        )?;
    } else {
        row!(
            out,
            "{:<code_w$}  {:<id_w$}  {:<fam_w$}  {:<def_w$}  {:<eff_w$}  SUMMARY",
            "CODE",
            "ID",
            "FAMILY",
            "DEFAULT",
            "EFFECTIVE"
        )?;
    }
    for r in &v.rules {
        if v.show_origin {
            let origin = r.origin.format_table(true);
            row!(
                out,
                "{:<code_w$}  {:<id_w$}  {:<fam_w$}  {:<def_w$}  {:<eff_w$}  {}  {}",
                r.code,
                r.id,
                r.family.as_str(),
                r.default,
                r.effective,
                origin,
                r.summary
            )?;
        } else {
            row!(
                out,
                "{:<code_w$}  {:<id_w$}  {:<fam_w$}  {:<def_w$}  {:<eff_w$}  {}",
                r.code,
                r.id,
                r.family.as_str(),
                r.default,
                r.effective,
                r.summary
            )?;
        }
    }
    Ok(())
}

/// JSONL rendering for `brot rule list -o jsonl`.
pub(crate) fn list_jsonl(v: &RuleListView, out: &mut dyn Write) -> io::Result<()> {
    v.rules.iter().try_for_each(|r| json_line(out, r))
}

/// Name rendering for `brot rule list -o name`.
pub(crate) fn list_names(v: &RuleListView) -> Vec<String> {
    v.rules.iter().map(|r| r.id.to_owned()).collect()
}

/// JSON rendering for `brot rule list -o json`.
pub(crate) fn list_json(v: &RuleListView) -> serde_json::Value {
    json!(v)
}

/// Table rendering for `brot rule view <id>`.
pub(crate) fn detail_table(v: &RuleDetailView, out: &mut dyn Write) -> io::Result<()> {
    row!(out, "code: {}", v.code)?;
    row!(out, "rule: {}", v.id)?;
    row!(out, "family: {}", v.family.as_str())?;
    row!(
        out,
        "config: [{}] {}  (or {})",
        v.config_table,
        v.config_key,
        v.code
    )?;
    row!(out, "since: {}", v.since)?;
    row!(out, "summary: {}", v.summary)?;
    let eff_suffix = if v.suppressed_by_master {
        let switch = if v.family == RuleFamily::Guard {
            "guard.enabled = false"
        } else {
            "recognize.enabled = false"
        };
        format!(" (suppressed by {switch})")
    } else {
        String::new()
    };
    row!(
        out,
        "effective: {}  {}{}",
        v.effective,
        v.origin.format_table(true),
        eff_suffix
    )?;
    row!(out, "default: {}", v.default)?;
    row!(out, "project policy: {}", v.project_policy_text)?;
    row!(out, "object types: {}", v.object_types.join(", "))?;
    row!(out, "")?;
    row!(out, "matching criteria:")?;
    for p in v.criteria.patterns {
        row!(out, "  pattern: {p}")?;
    }
    row!(out, "  resolution: {}", v.criteria.resolution)?;
    for ex in v.criteria.exclusions {
        row!(out, "  exclusion: {ex}")?;
    }
    row!(out, "  verification: {}", v.criteria.verification)?;
    row!(out, "")?;
    row!(out, "examples (matches):")?;
    for ex in v.examples_match {
        row!(out, "  + {ex}")?;
    }
    row!(out, "examples (ignored):")?;
    for ex in v.examples_ignore {
        row!(out, "  - {ex}")?;
    }
    row!(out, "")?;
    row!(out, "harnesses:")?;
    for h in &v.harnesses {
        match h.reason {
            Some(reason) => row!(out, "  {:<12} {} ({reason})", h.harness, h.status)?,
            None => row!(out, "  {:<12} {}", h.harness, h.status)?,
        }
    }
    row!(out, "")?;
    row!(out, "config example:")?;
    for line in v.config_snippet.lines() {
        row!(out, "  {line}")?;
    }
    Ok(())
}

/// Table rendering for `brot rule explain "<cmd>"`.
pub(crate) fn explain_table(v: &RuleExplainView, out: &mut dyn Write) -> io::Result<()> {
    row!(out, "command: {}", v.command)?;
    if let Some(cwd) = &v.cwd {
        row!(out, "cwd: {cwd}")?;
    }
    row!(
        out,
        "switches: recognize.enabled={}, guard.enabled={}, guard.mode={}",
        v.recognize_enabled,
        v.guard_enabled,
        v.guard_mode
    )?;
    if v.phase == "capture" || v.phase == "both" {
        row!(out, "")?;
        row!(out, "capture (PostToolUse):")?;
        if v.capture.is_empty() {
            row!(out, "  (no capture rules matched)")?;
        } else {
            for h in &v.capture {
                let status = match &h.suppressed_reason {
                    Some(why) => format!("{} [suppressed: {why}]", h.effective),
                    None => h.effective.to_owned(),
                };
                let remote = h
                    .remote
                    .as_deref()
                    .map(|r| format!(" (remote={r})"))
                    .unwrap_or_default();
                row!(
                    out,
                    "  {}  {}  [{}]  {} {}{}",
                    h.rule_code,
                    h.rule_id,
                    status,
                    h.object_type,
                    h.target,
                    remote
                )?;
            }
        }
    }
    if v.phase == "guard" || v.phase == "both" {
        row!(out, "")?;
        row!(out, "guard (PreToolUse):")?;
        if v.guard.is_empty() {
            row!(out, "  (no guard rules matched)")?;
        } else {
            for h in &v.guard {
                let status = match &h.suppressed_reason {
                    Some(why) => format!("{} [suppressed: {why}]", h.effective),
                    None => h.effective.to_owned(),
                };
                row!(
                    out,
                    "  {}  {}  [{}]  {}: {}",
                    h.rule_code,
                    h.rule_id,
                    status,
                    h.target_kind,
                    h.target
                )?;
            }
        }
    }
    Ok(())
}

/// Name rendering for `brot rule explain -o name`.
pub(crate) fn explain_names(v: &RuleExplainView) -> Vec<String> {
    let mut ids = Vec::new();
    for c in &v.capture {
        if !ids.iter().any(|x| x == c.rule_id) {
            ids.push(c.rule_id.to_owned());
        }
    }
    for g in &v.guard {
        if !ids.iter().any(|x| x == g.rule_id) {
            ids.push(g.rule_id.to_owned());
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use bitrot_sanitation_core::config::{Layer, LayerTable, resolve};
    use bitrot_sanitation_core::rules;
    use serde_json::json;

    use crate::tests_support::Harness;

    #[test]
    fn rule_list_filters_formats_and_master_switch() {
        let mut h = Harness::new();

        // Default: every registry rule appears in `-o name` and `-o json`.
        let names = h.ok(&["brot", "rule", "list", "-o", "name"]);
        let listed: Vec<&str> = names.lines().collect();
        assert_eq!(listed.len(), rules::all_rules().len());
        assert_eq!(listed[0], "capture.git-worktree-add");

        // Family filter + JSONL.
        let guards_jsonl = h.ok(&["brot", "rule", "list", "--family", "guard", "-o", "jsonl"]);
        assert_eq!(
            guards_jsonl.lines().count(),
            rules::rules_in_family(rules::RuleFamily::Guard).count()
        );
        for line in guards_jsonl.lines() {
            let v: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(v["family"], "guard");
            assert!(
                v["code"].as_str().unwrap().starts_with('G'),
                "expected guard code prefix G: {v}"
            );
        }

        // Harness filter excludes Muse on `capture.file-write`, while Codex now supports it.
        let muse_names = h.ok(&["brot", "rule", "list", "--harness", "muse", "-o", "name"]);
        assert!(!muse_names.lines().any(|l| l == "capture.file-write"));
        assert!(muse_names.lines().any(|l| l == "guard.rm"));
        let codex_names = h.ok(&["brot", "rule", "list", "--harness", "codex", "-o", "name"]);
        assert!(codex_names.lines().any(|l| l == "capture.file-write"));
        assert!(codex_names.lines().any(|l| l == "capture.mcp-pr-create"));
        assert!(!codex_names.lines().any(|l| l == "capture.harness-worktree"));

        // Master kill switch `guard.enabled = false` forces every guard rule to `ignore`
        // and emits a table note without opening the database.
        h.config = resolve(&[LayerTable {
            layer: Layer::User,
            origin: "/Users/dev/.config/brot/brot_config.toml".to_owned(),
            table: json!({
                "guard": {
                    "enabled": false,
                    "mode": "block",
                    "rules": { "rm": "block" }
                }
            }),
        }])
        .unwrap();
        let table = h.ok(&["brot", "rule", "list", "--family", "guard", "--show-origin"]);
        assert!(table.contains("guard.enabled = false"), "{table}");
        let json_out: serde_json::Value = serde_json::from_str(
            &h.ok(&["brot", "rule", "list", "--family", "guard", "-o", "json"]),
        )
        .unwrap();
        assert_eq!(json_out["guard_enabled"], false);
        for item in json_out["rules"].as_array().unwrap() {
            assert_eq!(item["effective"], "ignore");
            assert_eq!(item["suppressed_by_master"], true);
        }
        assert_eq!(h.opens.get(), 0, "rule list must never open the store");
    }

    #[test]
    fn rule_view_shows_criteria_and_rejects_unknown() {
        let h = Harness::new();
        let table = h.ok(&["brot", "rule", "view", "guard.git-push-delete"]);
        assert!(table.contains("code: G104"), "{table}");
        assert!(table.contains("matching criteria:"), "{table}");
        assert!(table.contains("examples (matches):"), "{table}");
        assert!(table.contains("enabled = false"), "{table}");

        // Short unique config key and fixed code (case-insensitive) all resolve identically.
        for alias in ["git-push-delete", "G104", "g104"] {
            let json_out: serde_json::Value =
                serde_json::from_str(&h.ok(&["brot", "rule", "view", alias, "-o", "json"]))
                    .unwrap();
            assert_eq!(json_out["rule"]["code"], "G104", "alias={alias}");
            assert_eq!(
                json_out["rule"]["id"], "guard.git-push-delete",
                "alias={alias}"
            );
            assert!(
                !json_out["rule"]["criteria"]["patterns"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
        }

        let err = h.err(&["brot", "rule", "view", "does-not-exist"]);
        assert_eq!(err, "BROT301");
        assert_eq!(h.opens.get(), 0, "rule view must never open the store");
    }

    #[test]
    fn rule_explain_evaluates_capture_guard_and_suppressions() {
        let mut h = Harness::new();
        // Configure the guard rule using its fixed code (`G104`) to prove end-to-end alias support.
        h.config = resolve(&[LayerTable {
            layer: Layer::User,
            origin: "/Users/dev/.config/brot/brot_config.toml".to_owned(),
            table: json!({
                "guard": {
                    "mode": "block",
                    "rules": { "G104": "warn" }
                }
            }),
        }])
        .unwrap();

        let out = h.ok(&[
            "brot",
            "rule",
            "explain",
            "git worktree add ../wt -b feat/x && git push origin --delete feat/old",
            "--cwd",
            "/r/demo",
            "-o",
            "json",
        ]);
        let doc: serde_json::Value = serde_json::from_str(&out).unwrap();
        let cap = doc["explain"]["capture"].as_array().unwrap();
        assert_eq!(cap.len(), 2);
        assert_eq!(cap[0]["rule_code"], "C101");
        assert_eq!(cap[0]["rule_id"], "capture.git-worktree-add");
        assert_eq!(cap[0]["active"], true);
        assert_eq!(cap[1]["rule_code"], "C102");
        assert_eq!(cap[1]["rule_id"], "capture.git-worktree-add-branch");
        let guard = doc["explain"]["guard"].as_array().unwrap();
        assert_eq!(guard.len(), 1);
        assert_eq!(guard[0]["rule_code"], "G104");
        assert_eq!(guard[0]["rule_id"], "guard.git-push-delete");
        assert_eq!(guard[0]["effective"], "warn");
        assert_eq!(guard[0]["active"], true);

        // With `guard.enabled = false`, guard hits are reported as suppressed.
        h.config = resolve(&[LayerTable {
            layer: Layer::User,
            origin: "/Users/dev/.config/brot/brot_config.toml".to_owned(),
            table: json!({
                "guard": { "enabled": false, "mode": "block" }
            }),
        }])
        .unwrap();
        let suppressed: serde_json::Value = serde_json::from_str(&h.ok(&[
            "brot",
            "rule",
            "explain",
            "rm -rf /tmp/scratch/foo",
            "--phase",
            "guard",
            "-o",
            "json",
        ]))
        .unwrap();
        let g = suppressed["explain"]["guard"].as_array().unwrap();
        assert_eq!(g.len(), 1);
        assert_eq!(g[0]["rule_code"], "G301");
        assert_eq!(g[0]["rule_id"], "guard.rm");
        assert_eq!(g[0]["active"], false);
        assert!(
            g[0]["suppressed_reason"]
                .as_str()
                .unwrap()
                .contains("guard.enabled = false")
        );
        assert_eq!(h.opens.get(), 0, "rule explain must never open the store");
    }

    #[test]
    fn rule_explain_resolves_relative_cwd_cloud_hints_and_independent_deny_list() {
        let mut h = Harness::new();
        h.config = resolve(&[LayerTable {
            layer: Layer::User,
            origin: "/Users/dev/.config/brot/brot_config.toml".to_owned(),
            table: json!({
                "guard": {
                    "mode": "off",
                    "rules": { "deny-list": "block" }
                },
                "recognize": {
                    "cloud": [
                        { "pattern": ["gcloud", "run", "deploy"], "type": "cloud-run" }
                    ]
                }
            }),
        }])
        .unwrap();

        // 1. Relative `--cwd .` resolves against runtime cwd `/r/demo`.
        let rel_out: serde_json::Value = serde_json::from_str(&h.ok(&[
            "brot",
            "rule",
            "explain",
            "git worktree add ../wt",
            "--cwd",
            ".",
            "-o",
            "json",
        ]))
        .unwrap();
        assert_eq!(rel_out["explain"]["capture"].as_array().unwrap().len(), 1);
        assert_eq!(rel_out["explain"]["capture"][0]["rule_code"], "C101");

        // 2. Cloud hint C401 appears in capture hits with hint-only state.
        let cloud_out: serde_json::Value = serde_json::from_str(&h.ok(&[
            "brot",
            "rule",
            "explain",
            "gcloud run deploy demo",
            "--phase",
            "capture",
            "-o",
            "json",
        ]))
        .unwrap();
        let cap = cloud_out["explain"]["capture"].as_array().unwrap();
        assert_eq!(cap.len(), 1);
        assert_eq!(cap[0]["rule_code"], "C401");
        assert_eq!(cap[0]["effective"], "hint");
        assert_eq!(cap[0]["active"], true);

        // 3. Independent deny-list G304 appears alongside ignored G301 for `rm -rf /`.
        let deny_out: serde_json::Value = serde_json::from_str(&h.ok(&[
            "brot", "rule", "explain", "rm -rf /", "--phase", "guard", "-o", "json",
        ]))
        .unwrap();
        let guards = deny_out["explain"]["guard"].as_array().unwrap();
        assert!(
            guards
                .iter()
                .any(|g| g["rule_code"] == "G301" && g["active"] == false),
            "expected ignored G301 in {guards:?}"
        );
        assert!(
            guards
                .iter()
                .any(|g| g["rule_code"] == "G304" && g["active"] == true),
            "expected active G304 in {guards:?}"
        );
        assert_eq!(h.opens.get(), 0, "rule explain must never open the store");
    }
}
