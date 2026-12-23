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
    CommandCall, DeleteCall, DeleteTarget, recognize_closes_with_config,
    recognize_command_with_config, recognize_deletes_with_config,
};
use bitrot_sanitation_core::rules::{
    self, CaptureRuleAction, CloseRuleAction, CustomCaptureRule, CustomCloseRule, CustomGuardRule,
    CustomGuardTarget, CustomLocatorSource, GuardRuleAction, HarnessMatrix, HarnessSupportStatus,
    ProjectPolicy, RuleFamily, RuleSource, RuleSpec,
};
use bitrot_sanitation_core::{BrotError, ErrorCode};
use serde::Serialize;
use serde_json::json;

use crate::commands::{RuleCmd, RuleFamilyArg, RuleHarnessArg, RulePhaseArg, RuleSourceArg};
use crate::config::OriginInfo;
use crate::render::{Rendered, json_line, row};

/// Structured matching criteria rendered in `brot rule view <id>` (for both
/// built-in and user-defined custom rules).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleCriteriaView {
    /// Command lines or harness tool calls recognized by this rule.
    pub patterns: Vec<String>,
    /// How shell wrappers, paths, and working directories are resolved.
    pub resolution: String,
    /// Explicit non-matching forms and safety exclusions.
    pub exclusions: Vec<String>,
    /// Local filesystem, git, or SQLite verification performed before acting.
    pub verification: String,
}

/// One harness's support status for a rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HarnessSupportView {
    /// Harness identifier (`claude-code`, `codex`, `muse`, `opencode`, `antigravity`, `borg1`, `pi`, `deepseek-harness`).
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
    /// Fixed Ruff-style rule code (for example `G104`, `C101`, `P102`, `UG101`, `UC101`).
    pub code: String,
    /// Full rule ID (for example `guard.git-push-delete` or `guard.custom.limactl-delete`).
    pub id: String,
    /// Short key under `[recognize.rules]`, `[guard.rules]`, or `[recognize.parse]`.
    pub config_key: String,
    /// Rule family (`capture`, `guard`, `parse`).
    pub family: RuleFamily,
    /// Origin of the rule definition (`builtin` or `custom`).
    pub source: RuleSource,
    /// Default state label.
    pub default: String,
    /// Effective state under the active configuration.
    pub effective: &'static str,
    /// Whether a master switch (`guard.enabled = false` or `recognize.enabled = false`)
    /// is currently suppressing this rule.
    pub suppressed_by_master: bool,
    /// Configuration layer/file that supplied the effective state.
    pub origin: OriginInfo,
    /// Concise one-line description.
    pub summary: String,
    /// Object types produced or protected.
    pub object_types: Vec<String>,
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
    /// Effective `close.enabled` master kill switch.
    pub close_enabled: bool,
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
    /// Fixed Ruff-style rule code (for example `G104` or `UG101`).
    pub code: String,
    /// Full rule ID.
    pub id: String,
    /// Short config key.
    pub config_key: String,
    /// TOML table path (`recognize.rules`, `guard.rules`, `recognize.parse`).
    pub config_table: &'static str,
    /// Rule family.
    pub family: RuleFamily,
    /// Rule source (`builtin` or `custom`).
    pub source: RuleSource,
    /// First version shipping this rule (or `"user-config"` for custom rules).
    pub since: String,
    /// Concise description.
    pub summary: String,
    /// Default state label.
    pub default: String,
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
    pub object_types: Vec<String>,
    /// Structured matching criteria.
    pub criteria: RuleCriteriaView,
    /// Representative commands/calls that match.
    pub examples_match: Vec<String>,
    /// Representative commands/calls that are ignored.
    pub examples_ignore: Vec<String>,
    /// Per-harness support matrix.
    pub harnesses: Vec<HarnessSupportView>,
    /// Copy-paste TOML configuration snippet.
    pub config_snippet: String,
}

/// One capture match produced by `brot rule explain`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExplainCaptureHit {
    /// Fixed Ruff-style rule code (`C101`..`C401`, `UC001`..`UC999`).
    pub rule_code: String,
    /// Full rule ID (`capture.<key>` or `capture.custom.<name>`).
    pub rule_id: String,
    /// Rule source (`builtin` or `custom`).
    pub source: RuleSource,
    /// Effective state under active config (`on`, `hint`, `off`).
    pub effective: &'static str,
    /// Whether this match would actually auto-register (or emit hint) under active config.
    pub active: bool,
    /// Why it would not fire when `active == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suppressed_reason: Option<String>,
    /// `brot` object type (`worktree`, `branch`, `pr`, `file`, `directory`, `cloud`, `custom`).
    pub object_type: String,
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
    /// Fixed Ruff-style rule code (`G101`..`G306`, `UG001`..`UG999`).
    pub rule_code: String,
    /// Full rule ID (`guard.<key>` or `guard.custom.<name>`).
    pub rule_id: String,
    /// Rule source (`builtin` or `custom`).
    pub source: RuleSource,
    /// Effective action under active config (`block`, `warn`, `ignore`).
    pub effective: &'static str,
    /// Whether this guard rule can fire (`block` or `warn`) under active config.
    pub active: bool,
    /// Why it is suppressed when `active == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suppressed_reason: Option<String>,
    /// Target kind (`path`, `worktree`, `worktree-prune`, `branch`, `remote-branch`, `pr`, `api-remote-ref`, `custom-path`, `custom-command`).
    pub target_kind: &'static str,
    /// Human-readable parsed target.
    pub target: String,
}

/// One auto-close match produced by `brot rule explain`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExplainCloseHit {
    /// Fixed Ruff-style rule code (`X101`..`X305`, `UX001`..`UX999`).
    pub rule_code: String,
    /// Full rule ID (`close.<key>` or `close.custom.<name>`).
    pub rule_id: String,
    /// Rule source (`builtin` or `custom`).
    pub source: RuleSource,
    /// Effective state under active config (`on`, `off`).
    pub effective: &'static str,
    /// Whether this close rule is enabled (`on`) under active config.
    pub active: bool,
    /// Why it is suppressed when `active == false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suppressed_reason: Option<String>,
    /// Target kind (`path`, `worktree`, `worktree-prune`, `branch`, `remote-branch`, `pr`, `api-remote-ref`, `custom-close`).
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
    /// Effective `close.enabled`.
    pub close_enabled: bool,
    /// Effective `guard.enabled`.
    pub guard_enabled: bool,
    /// Effective `guard.mode`.
    pub guard_mode: &'static str,
    /// Effective `[recognize.parse]` normalizer flags.
    pub parse: ParseConfig,
    /// Capture hits (populated when phase is `capture`, `both`, or `all`).
    pub capture: Vec<ExplainCaptureHit>,
    /// Auto-close hits (populated when phase is `close` or `all`).
    pub close: Vec<ExplainCloseHit>,
    /// Guard hits (populated when phase is `guard`, `both`, or `all`).
    pub guard: Vec<ExplainGuardHit>,
    /// Requested phase (`capture`, `close`, `guard`, `both`, or `all`).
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
            source,
            harness,
            state,
            show_origin,
        } => Ok(Rendered::RuleList(Box::new(build_list(
            config,
            family.map(RuleFamilyArg::into_family),
            source.map(RuleSourceArg::into_source),
            harness.map(RuleHarnessArg::into_harness),
            state.as_deref(),
            *show_origin,
        )?))),
        RuleCmd::View { id } => {
            let id = id.as_str();
            // Exact fixed code or full ID always uniquely identifies one rule.
            if let Some(spec) = rules::RULES
                .iter()
                .find(|r| r.code.eq_ignore_ascii_case(id) || r.id == id)
            {
                return Ok(Rendered::RuleDetail(Box::new(build_detail(spec, config))));
            }
            if let Some(cg) = config
                .guard
                .custom_rules
                .iter()
                .find(|r| r.code.eq_ignore_ascii_case(id) || r.id == id)
            {
                return Ok(Rendered::RuleDetail(Box::new(build_custom_guard_detail(
                    cg, config,
                ))));
            }
            if let Some(cx) = config
                .close
                .custom_rules
                .iter()
                .find(|r| r.code.eq_ignore_ascii_case(id) || r.id == id)
            {
                return Ok(Rendered::RuleDetail(Box::new(build_custom_close_detail(
                    cx, config,
                ))));
            }
            if let Some(cc) = config
                .recognize
                .custom_rules
                .iter()
                .find(|r| r.code.eq_ignore_ascii_case(id) || r.id == id)
            {
                return Ok(Rendered::RuleDetail(Box::new(build_custom_capture_detail(
                    cc, config,
                ))));
            }

            // Unqualified short key / custom name: detect cross-family ambiguity
            // across built-in and custom rules before resolving.
            enum ViewMatch<'a> {
                Builtin(&'static RuleSpec),
                CustomGuard(&'a CustomGuardRule),
                CustomClose(&'a CustomCloseRule),
                CustomCapture(&'a CustomCaptureRule),
            }
            let mut matches: Vec<(String, String, ViewMatch<'_>)> = Vec::new();
            for r in rules::find_rules_by_key(id) {
                matches.push((r.code.to_owned(), r.id.to_owned(), ViewMatch::Builtin(r)));
            }
            if let Some(cg) = config
                .guard
                .custom_rules
                .iter()
                .find(|r| r.config_key == id || r.name == id)
            {
                matches.push((cg.code.clone(), cg.id.clone(), ViewMatch::CustomGuard(cg)));
            }
            if let Some(cx) = config
                .close
                .custom_rules
                .iter()
                .find(|r| r.config_key == id || r.name == id)
            {
                matches.push((cx.code.clone(), cx.id.clone(), ViewMatch::CustomClose(cx)));
            }
            if let Some(cc) = config
                .recognize
                .custom_rules
                .iter()
                .find(|r| r.config_key == id || r.name == id)
            {
                matches.push((cc.code.clone(), cc.id.clone(), ViewMatch::CustomCapture(cc)));
            }
            if matches.len() > 1 {
                let choices: Vec<String> = matches
                    .iter()
                    .map(|(code, rid, _)| format!("{code} ({rid})"))
                    .collect();
                return Err(BrotError::new(
                    ErrorCode::Usage,
                    format!(
                        "ambiguous rule key '{id}': matches {}",
                        choices.join(", ")
                    ),
                )
                .with_hint("specify a fixed code (e.g. G104 / X104 / UG101) or full rule ID (e.g. guard.rm / close.rm)"));
            }
            if let Some((_, _, single)) = matches.into_iter().next() {
                return Ok(Rendered::RuleDetail(Box::new(match single {
                    ViewMatch::Builtin(spec) => build_detail(spec, config),
                    ViewMatch::CustomGuard(cg) => build_custom_guard_detail(cg, config),
                    ViewMatch::CustomClose(cx) => build_custom_close_detail(cx, config),
                    ViewMatch::CustomCapture(cc) => build_custom_capture_detail(cc, config),
                })));
            }
            Err(
                BrotError::new(ErrorCode::NotFound, format!("unknown rule '{id}'")).with_hint(
                    "run 'brot rule list' to see every built-in and custom rule code, ID, and key",
                ),
            )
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

fn harness_views_matrix(matrix: HarnessMatrix) -> Vec<HarnessSupportView> {
    matrix
        .entries()
        .into_iter()
        .map(|(h, st)| HarnessSupportView {
            harness: h.as_str(),
            status: st.as_str(),
            reason: st.reason(),
        })
        .collect()
}

fn harness_views(spec: &RuleSpec) -> Vec<HarnessSupportView> {
    harness_views_matrix(spec.harnesses)
}

fn custom_capture_harnesses(rule: &CustomCaptureRule) -> HarnessMatrix {
    if matches!(rule.locator_from, Some(CustomLocatorSource::StdoutLine)) {
        HarnessMatrix {
            antigravity: HarnessSupportStatus::Unsupported(
                "Antigravity PostToolUse payload does not include command stdout",
            ),
            ..HarnessMatrix::ALL
        }
    } else {
        HarnessMatrix::ALL
    }
}

fn custom_guard_effective(
    rule: &CustomGuardRule,
    config: &Config,
) -> (&'static str, bool, OriginInfo) {
    let state = config
        .guard
        .effective_custom_rule(&rule.config_key)
        .as_str();
    let suppressed = !config.guard.enabled;
    let override_key = format!("guard.rules.{}", rule.config_key);
    let origin = if suppressed {
        OriginInfo::for_key(config, "guard.enabled")
    } else if config.origin_layers.contains_key(&override_key) {
        OriginInfo::for_key(config, &override_key)
    } else {
        OriginInfo::for_key(config, "guard.custom-rules")
    };
    (state, suppressed, origin)
}

fn custom_capture_effective(
    rule: &CustomCaptureRule,
    config: &Config,
) -> (&'static str, bool, OriginInfo) {
    let state = config
        .recognize
        .effective_custom_rule(&rule.config_key)
        .as_str();
    let suppressed = !config.recognize.enabled;
    let override_key = format!("recognize.rules.{}", rule.config_key);
    let origin = if suppressed {
        OriginInfo::for_key(config, "recognize.enabled")
    } else if config.origin_layers.contains_key(&override_key) {
        OriginInfo::for_key(config, &override_key)
    } else {
        OriginInfo::for_key(config, "recognize.custom-rules")
    };
    (state, suppressed, origin)
}

fn custom_close_effective(
    rule: &CustomCloseRule,
    config: &Config,
) -> (&'static str, bool, OriginInfo) {
    let state = config
        .close
        .effective_custom_rule(&rule.config_key)
        .as_str();
    let suppressed = !config.close.enabled;
    let override_key = format!("close.rules.{}", rule.config_key);
    let origin = if suppressed {
        OriginInfo::for_key(config, "close.enabled")
    } else if config.origin_layers.contains_key(&override_key) {
        OriginInfo::for_key(config, &override_key)
    } else {
        OriginInfo::for_key(config, "close.custom-rules")
    };
    (state, suppressed, origin)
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
        RuleFamily::Close => {
            let state = config.close.effective_rule(spec.config_key).as_str();
            let suppressed = !config.close.enabled;
            let key = format!("close.rules.{}", spec.config_key);
            let origin = if suppressed {
                OriginInfo::for_key(config, "close.enabled")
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
    source_filter: Option<RuleSource>,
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
    if source_filter.is_none() || source_filter == Some(RuleSource::Builtin) {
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
                code: spec.code.to_owned(),
                id: spec.id.to_owned(),
                config_key: spec.config_key.to_owned(),
                family: spec.family,
                source: RuleSource::Builtin,
                default: spec.default_state.label().to_owned(),
                effective,
                suppressed_by_master: suppressed,
                origin,
                summary: spec.summary.to_owned(),
                object_types: spec.object_types.iter().map(|s| (*s).to_owned()).collect(),
                harnesses: harness_views(spec),
            });
        }
    }
    if source_filter.is_none() || source_filter == Some(RuleSource::Custom) {
        if family.is_none() || family == Some(RuleFamily::Capture) {
            for r in &config.recognize.custom_rules {
                let matrix = custom_capture_harnesses(r);
                if let Some(h) = harness
                    && matches!(matrix.for_harness(h), HarnessSupportStatus::Unsupported(_))
                {
                    continue;
                }
                let (effective, suppressed, origin) = custom_capture_effective(r, config);
                if let Some(want) = state_filter
                    && effective != want
                {
                    continue;
                }
                rows.push(RuleSummaryView {
                    code: r.code.clone(),
                    id: r.id.clone(),
                    config_key: r.config_key.clone(),
                    family: RuleFamily::Capture,
                    source: RuleSource::Custom,
                    default: r.default_action.as_str().to_owned(),
                    effective,
                    suppressed_by_master: suppressed,
                    origin,
                    summary: r.summary.clone(),
                    object_types: vec![r.object_type.clone()],
                    harnesses: harness_views_matrix(matrix),
                });
            }
        }
        if family.is_none() || family == Some(RuleFamily::Close) {
            for r in &config.close.custom_rules {
                let (effective, suppressed, origin) = custom_close_effective(r, config);
                if let Some(want) = state_filter
                    && effective != want
                {
                    continue;
                }
                rows.push(RuleSummaryView {
                    code: r.code.clone(),
                    id: r.id.clone(),
                    config_key: r.config_key.clone(),
                    family: RuleFamily::Close,
                    source: RuleSource::Custom,
                    default: r.default_action.as_str().to_owned(),
                    effective,
                    suppressed_by_master: suppressed,
                    origin,
                    summary: r.summary.clone(),
                    object_types: vec![r.object_type.clone()],
                    harnesses: harness_views_matrix(HarnessMatrix::ALL),
                });
            }
        }
        if family.is_none() || family == Some(RuleFamily::Guard) {
            for r in &config.guard.custom_rules {
                let (effective, suppressed, origin) = custom_guard_effective(r, config);
                if let Some(want) = state_filter
                    && effective != want
                {
                    continue;
                }
                let object_types = match r.target {
                    CustomGuardTarget::Command => vec!["command".to_owned()],
                    CustomGuardTarget::TrackedPath => {
                        vec![
                            "file".to_owned(),
                            "directory".to_owned(),
                            "worktree".to_owned(),
                        ]
                    }
                };
                rows.push(RuleSummaryView {
                    code: r.code.clone(),
                    id: r.id.clone(),
                    config_key: r.config_key.clone(),
                    family: RuleFamily::Guard,
                    source: RuleSource::Custom,
                    default: r.default_action.as_str().to_owned(),
                    effective,
                    suppressed_by_master: suppressed,
                    origin,
                    summary: r.summary.clone(),
                    object_types,
                    harnesses: harness_views_matrix(HarnessMatrix::ALL),
                });
            }
        }
    }
    rows.sort_by(|a, b| a.code.cmp(&b.code));
    Ok(RuleListView {
        guard_enabled: config.guard.enabled,
        guard_mode: config.guard.mode.as_str(),
        close_enabled: config.close.enabled,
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
        RuleFamily::Close => format!(
            "[close.rules]\n{} = \"on\"   # on | off (or use fixed code: {} = \"on\")\n\n# Disable ALL auto-close rules in one line:\n# [close]\n# enabled = false",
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
        code: spec.code.to_owned(),
        id: spec.id.to_owned(),
        config_key: spec.config_key.to_owned(),
        config_table: spec.family.config_table(),
        family: spec.family,
        source: RuleSource::Builtin,
        since: spec.since.to_owned(),
        summary: spec.summary.to_owned(),
        default: spec.default_state.label().to_owned(),
        effective,
        suppressed_by_master: suppressed,
        origin,
        project_policy: spec.project_policy,
        project_policy_text: spec.project_policy.describe(),
        object_types: spec.object_types.iter().map(|s| (*s).to_owned()).collect(),
        criteria: RuleCriteriaView {
            patterns: spec
                .criteria
                .patterns
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            resolution: spec.criteria.resolution.to_owned(),
            exclusions: spec
                .criteria
                .exclusions
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            verification: spec.criteria.verification.to_owned(),
        },
        examples_match: spec
            .examples_match
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
        examples_ignore: spec
            .examples_ignore
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
        harnesses: harness_views(spec),
        config_snippet,
    }
}

fn build_custom_guard_detail(rule: &CustomGuardRule, config: &Config) -> RuleDetailView {
    let (effective, suppressed, origin) = custom_guard_effective(rule, config);
    let prefix = rule.argv_prefix.join(" ");
    let mut patterns = vec![format!("{prefix} ...")];
    if !rule.require_any_flag.is_empty() {
        patterns.push(format!(
            "requires at least one flag: {}",
            rule.require_any_flag.join(", ")
        ));
    }
    let mut exclusions =
        vec!["Quoted strings, comments, heredoc bodies, and `command -v`".to_owned()];
    if !rule.exclude_any_flag.is_empty() {
        exclusions.push(format!(
            "Excluded when any of these flags is present: {}",
            rule.exclude_any_flag.join(", ")
        ));
    }
    let (object_types, verification) = match rule.target {
        CustomGuardTarget::Command => (
            vec!["command".to_owned()],
            format!(
                "Matches unconditionally as a command-level guard (reason: {}).",
                rule.reason
            ),
        ),
        CustomGuardTarget::TrackedPath => (
            vec![
                "file".to_owned(),
                "directory".to_owned(),
                "worktree".to_owned(),
            ],
            format!(
                "Matches resolved path operands{} against outstanding tracked objects and [deny].",
                if rule.recursive { " recursively" } else { "" }
            ),
        ),
    };
    let ex_match = if let Some(req) = rule.require_any_flag.first() {
        format!("{prefix} {req} /tmp/target")
    } else {
        format!("{prefix} /tmp/target")
    };
    let ex_ignore = if let Some(excl) = rule.exclude_any_flag.first() {
        format!("{prefix} {excl} /tmp/target")
    } else {
        format!("echo \"{prefix} /tmp/target\"")
    };
    let config_snippet = format!(
        "[[guard.custom-rules]]\nname = {:?}\ncode = {:?}\nargv-prefix = {:?}\ntarget = {:?}\naction = {:?}\nreason = {:?}\n\n# Override per rule:\n# [guard.rules]\n# {} = \"warn\"",
        rule.name,
        rule.code,
        rule.argv_prefix,
        rule.target.as_str(),
        rule.default_action.as_str(),
        rule.reason,
        rule.code
    );
    RuleDetailView {
        code: rule.code.clone(),
        id: rule.id.clone(),
        config_key: rule.config_key.clone(),
        config_table: "guard.rules",
        family: RuleFamily::Guard,
        source: RuleSource::Custom,
        since: "user-config".to_owned(),
        summary: rule.summary.clone(),
        default: rule.default_action.as_str().to_owned(),
        effective,
        suppressed_by_master: suppressed,
        origin,
        project_policy: ProjectPolicy::UserOrSystemOnly,
        project_policy_text: ProjectPolicy::UserOrSystemOnly.describe(),
        object_types,
        criteria: RuleCriteriaView {
            patterns,
            resolution: "Strips transparent wrappers (`env`, `sudo`, `command`, `nohup`, `nice`, `timeout`), unwraps `sh -c` and subshells, and honors `P105` static variables.".to_owned(),
            exclusions,
            verification,
        },
        examples_match: vec![ex_match],
        examples_ignore: vec![ex_ignore],
        harnesses: harness_views_matrix(HarnessMatrix::ALL),
        config_snippet,
    }
}

fn build_custom_close_detail(rule: &CustomCloseRule, config: &Config) -> RuleDetailView {
    let (effective, suppressed, origin) = custom_close_effective(rule, config);
    let prefix = rule.argv_prefix.join(" ");
    let mut patterns = vec![format!("{prefix} ...")];
    if !rule.require_any_flag.is_empty() {
        patterns.push(format!(
            "requires at least one flag: {}",
            rule.require_any_flag.join(", ")
        ));
    }
    patterns.push(format!(
        "locator extracted via: {}",
        rule.locator_from.as_toml_string()
    ));
    let mut exclusions = vec![
        "Failed commands".to_owned(),
        "Untracked objects".to_owned(),
        "Local targets still present on disk or in git".to_owned(),
    ];
    if !rule.exclude_any_flag.is_empty() {
        exclusions.push(format!(
            "Excluded when any of these flags is present: {}",
            rule.exclude_any_flag.join(", ")
        ));
    }
    let verification = match rule.object_type.as_str() {
        "file" | "directory" | "worktree" | "branch" => format!(
            "Locally verifies the '{}' target is absent on disk/git before recording `cleaned` (`close_verified = verified`).",
            rule.object_type
        ),
        _ => format!(
            "Zero network in hooks (`NFR-2`): marks matching tracked '{}' objects `cleaned` with `close_verified = unverified` for reconcile verification.",
            rule.object_type
        ),
    };
    let locator_args = match &rule.locator_from {
        CustomLocatorSource::Flag(flag) => format!("{flag} /tmp/target"),
        CustomLocatorSource::Arg(0) | CustomLocatorSource::LastArg => "/tmp/target".to_owned(),
        CustomLocatorSource::Arg(n) => {
            let mut parts: Vec<String> = (0..*n).map(|i| format!("arg{i}")).collect();
            parts.push("/tmp/target".to_owned());
            parts.join(" ")
        }
        CustomLocatorSource::StdoutLine => "/tmp/target".to_owned(),
    };
    let ex_match = if let Some(req) = rule.require_any_flag.first() {
        format!("{prefix} {req} {locator_args}")
    } else {
        format!("{prefix} {locator_args}")
    };
    let ex_ignore = if let Some(excl) = rule.exclude_any_flag.first() {
        format!("{prefix} {excl} {locator_args}")
    } else {
        format!("echo \"{prefix} {locator_args}\"")
    };
    let subtype_line = rule
        .subtype
        .as_deref()
        .map(|st| format!("\nsubtype = {st:?}"))
        .unwrap_or_default();
    let config_snippet = format!(
        "[[close.custom-rules]]\nname = {:?}\ncode = {:?}\nargv-prefix = {:?}\nobject-type = {:?}{subtype_line}\nlocator-from = {:?}\naction = {:?}\n\n# Override per rule:\n# [close.rules]\n# {} = \"off\"",
        rule.name,
        rule.code,
        rule.argv_prefix,
        rule.object_type,
        rule.locator_from.as_toml_string(),
        rule.default_action.as_str(),
        rule.code
    );
    RuleDetailView {
        code: rule.code.clone(),
        id: rule.id.clone(),
        config_key: rule.config_key.clone(),
        config_table: "close.rules",
        family: RuleFamily::Close,
        source: RuleSource::Custom,
        since: "user-config".to_owned(),
        summary: rule.summary.clone(),
        default: rule.default_action.as_str().to_owned(),
        effective,
        suppressed_by_master: suppressed,
        origin,
        project_policy: ProjectPolicy::UserOrSystemOnly,
        project_policy_text: ProjectPolicy::UserOrSystemOnly.describe(),
        object_types: vec![rule.object_type.clone()],
        criteria: RuleCriteriaView {
            patterns,
            resolution: "Strips transparent wrappers (`env`, `sudo`, `command`, `nohup`, `nice`, `timeout`), unwraps `sh -c` and subshells, and honors `P105` static variables.".to_owned(),
            exclusions,
            verification,
        },
        examples_match: vec![ex_match],
        examples_ignore: vec![ex_ignore],
        harnesses: harness_views_matrix(HarnessMatrix::ALL),
        config_snippet,
    }
}

fn build_custom_capture_detail(rule: &CustomCaptureRule, config: &Config) -> RuleDetailView {
    let (effective, suppressed, origin) = custom_capture_effective(rule, config);
    let prefix = rule.argv_prefix.join(" ");
    let mut patterns = vec![format!("{prefix} ...")];
    if !rule.require_any_flag.is_empty() {
        patterns.push(format!(
            "requires at least one flag: {}",
            rule.require_any_flag.join(", ")
        ));
    }
    if let Some(src) = &rule.locator_from {
        patterns.push(format!("locator extracted via: {}", src.as_toml_string()));
    }
    let mut exclusions = vec!["Failed commands or `||` lists".to_owned()];
    if !rule.exclude_any_flag.is_empty() {
        exclusions.push(format!(
            "Excluded when any of these flags is present: {}",
            rule.exclude_any_flag.join(", ")
        ));
    }
    let verification = if rule.object_type == "cloud" {
        "Passive hint only; never auto-registers into SQLite.".to_owned()
    } else {
        format!(
            "Canonicalizes extracted '{}' target via brot's type registry and filter_candidates before registering.",
            rule.object_type
        )
    };
    let ex_match = if let Some(req) = rule.require_any_flag.first() {
        format!("{prefix} {req} /tmp/target")
    } else {
        format!("{prefix} /tmp/target")
    };
    let ex_ignore = if let Some(excl) = rule.exclude_any_flag.first() {
        format!("{prefix} {excl} /tmp/target")
    } else {
        format!("{prefix} /tmp/target || true")
    };
    let loc_line = rule
        .locator_from
        .as_ref()
        .map(|s| format!("\nlocator-from = {:?}", s.as_toml_string()))
        .unwrap_or_default();
    let config_snippet = format!(
        "[[recognize.custom-rules]]\nname = {:?}\ncode = {:?}\nargv-prefix = {:?}\nobject-type = {:?}\naction = {:?}{loc_line}\n\n# Override per rule:\n# [recognize.rules]\n# {} = \"off\"",
        rule.name,
        rule.code,
        rule.argv_prefix,
        rule.object_type,
        rule.default_action.as_str(),
        rule.code
    );
    RuleDetailView {
        code: rule.code.clone(),
        id: rule.id.clone(),
        config_key: rule.config_key.clone(),
        config_table: "recognize.rules",
        family: RuleFamily::Capture,
        source: RuleSource::Custom,
        since: "user-config".to_owned(),
        summary: rule.summary.clone(),
        default: rule.default_action.as_str().to_owned(),
        effective,
        suppressed_by_master: suppressed,
        origin,
        project_policy: ProjectPolicy::UserOrSystemOnly,
        project_policy_text: ProjectPolicy::UserOrSystemOnly.describe(),
        object_types: vec![rule.object_type.clone()],
        criteria: RuleCriteriaView {
            patterns,
            resolution: "Matches static argv after stripping wrappers (`P107`), honoring `cd` (`P104`/`P106`) and same-command literal vars (`P105`).".to_owned(),
            exclusions,
            verification,
        },
        examples_match: vec![ex_match],
        examples_ignore: vec![ex_ignore],
        harnesses: harness_views_matrix(custom_capture_harnesses(rule)),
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
    let mut close_hits = Vec::new();
    let mut guard_hits = Vec::new();

    if matches!(
        phase,
        RulePhaseArg::Capture | RulePhaseArg::Both | RulePhaseArg::All
    ) {
        // Probe with every capture rule turned on while honoring active `[recognize.parse]`
        // so `brot rule explain` can report BOTH active captures and matches that are
        // currently disabled by `recognize.enabled = false` or `[recognize.rules]`.
        let mut probe_cfg = RecognizeConfig {
            enabled: true,
            file_exclude_prefixes: config.recognize.file_exclude_prefixes.clone(),
            cloud: config.recognize.cloud.clone(),
            rules: config.recognize.rules.clone(),
            custom_rules: config.recognize.custom_rules.clone(),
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
        for cr in &config.recognize.custom_rules {
            let probe_act = if cr.object_type == "cloud" || cr.locator_from.is_none() {
                CaptureRuleAction::Hint
            } else {
                CaptureRuleAction::On
            };
            probe_cfg.rules.insert(cr.config_key.clone(), probe_act);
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
            if let Some(cr) = c.custom {
                let eff = config.recognize.effective_custom_rule(&cr.config_key);
                let active = config.recognize.enabled && eff == CaptureRuleAction::On;
                let suppressed_reason = if !config.recognize.enabled {
                    Some("recognize.enabled = false".to_owned())
                } else if !active {
                    Some(format!("{} is '{}'", cr.id, eff.as_str()))
                } else {
                    None
                };
                capture_hits.push(ExplainCaptureHit {
                    rule_code: cr.code,
                    rule_id: cr.id,
                    source: RuleSource::Custom,
                    effective: eff.as_str(),
                    active,
                    suppressed_reason,
                    object_type: c.type_key.to_owned(),
                    target: c.raw.input,
                    remote: c.raw.remote,
                    cwd: c.raw.repo.or(c.raw.cwd).map(|p| p.display().to_string()),
                });
            } else {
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
                let rule_code = rules::find_rule(c.rule.rule_id())
                    .map_or_else(String::new, |s| s.code.to_owned());
                capture_hits.push(ExplainCaptureHit {
                    rule_code,
                    rule_id: c.rule.rule_id().to_owned(),
                    source: RuleSource::Builtin,
                    effective: eff.as_str(),
                    active,
                    suppressed_reason,
                    object_type: c.type_key.to_owned(),
                    target: c.raw.input,
                    remote: c.raw.remote,
                    cwd: c.raw.repo.or(c.raw.cwd).map(|p| p.display().to_string()),
                });
            }
        }
        for hint in recognized.custom_hints {
            let eff = config.recognize.effective_custom_rule(&hint.id);
            let active = config.recognize.enabled && eff != CaptureRuleAction::Off;
            let suppressed_reason = if !config.recognize.enabled {
                Some("recognize.enabled = false".to_owned())
            } else if !active {
                Some(format!("{} is '{}'", hint.id, eff.as_str()))
            } else {
                None
            };
            capture_hits.push(ExplainCaptureHit {
                rule_code: hint.code,
                rule_id: hint.id,
                source: RuleSource::Custom,
                effective: eff.as_str(),
                active,
                suppressed_reason,
                object_type: hint.object_type,
                target: hint.argv.join(" "),
                remote: None,
                cwd: cwd.map(|p| p.display().to_string()),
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
                rule_code: "C401".to_owned(),
                rule_id: "capture.cloud-cli".to_owned(),
                source: RuleSource::Builtin,
                effective: eff.as_str(),
                active,
                suppressed_reason,
                object_type: "cloud".to_owned(),
                target: format!("{} ({})", cm.resource_type, cm.argv.join(" ")),
                remote: None,
                cwd: cwd.map(|p| p.display().to_string()),
            });
        }
    }

    if matches!(phase, RulePhaseArg::Close | RulePhaseArg::All) {
        let targets = recognize_closes_with_config(
            &DeleteCall {
                command,
                cwd,
                home,
                git_env: false,
            },
            config,
        );
        for t in targets {
            let (target_kind, target_desc) = describe_delete_target(&t);
            match &t {
                DeleteTarget::CustomClose {
                    rule_code,
                    rule_id,
                    config_key,
                    ..
                } => {
                    let eff = config.close.effective_custom_rule(config_key);
                    let active = config.close.enabled && eff == CloseRuleAction::On;
                    let suppressed_reason = if !config.close.enabled {
                        Some("close.enabled = false (master kill switch)".to_owned())
                    } else if !active {
                        Some(format!("{rule_id} is 'off'"))
                    } else {
                        None
                    };
                    close_hits.push(ExplainCloseHit {
                        rule_code: rule_code.clone(),
                        rule_id: rule_id.clone(),
                        source: RuleSource::Custom,
                        effective: eff.as_str(),
                        active,
                        suppressed_reason,
                        target_kind,
                        target: target_desc,
                    });
                }
                _ => {
                    let rule = t.rule();
                    let eff = config.close.effective_rule(rule.close_config_key());
                    let active = config.close.enabled && eff == CloseRuleAction::On;
                    let suppressed_reason = if !config.close.enabled {
                        Some("close.enabled = false (master kill switch)".to_owned())
                    } else if !active {
                        Some(format!("{} is 'off'", rule.close_rule_id()))
                    } else {
                        None
                    };
                    close_hits.push(ExplainCloseHit {
                        rule_code: rule.close_code().to_owned(),
                        rule_id: rule.close_rule_id().to_owned(),
                        source: RuleSource::Builtin,
                        effective: eff.as_str(),
                        active,
                        suppressed_reason,
                        target_kind,
                        target: target_desc,
                    });
                }
            }
        }
    }

    if matches!(
        phase,
        RulePhaseArg::Guard | RulePhaseArg::Both | RulePhaseArg::All
    ) {
        let targets = recognize_deletes_with_config(
            &DeleteCall {
                command,
                cwd,
                home,
                git_env: false,
            },
            config,
        );
        let deny_list = clean_env.and_then(|env| DenyList::build(env, config).ok());
        let deny_eff = config.guard.effective_rule("deny-list");
        for t in targets {
            let (target_kind, target_desc) = describe_delete_target(&t);
            match &t {
                DeleteTarget::CustomPath {
                    rule_code,
                    rule_id,
                    config_key,
                    ..
                }
                | DeleteTarget::CustomCommand {
                    rule_code,
                    rule_id,
                    config_key,
                    ..
                } => {
                    let eff = config.guard.effective_custom_rule(config_key);
                    let active = eff != GuardRuleAction::Ignore;
                    let suppressed_reason = if !config.guard.enabled {
                        Some("guard.enabled = false (master kill switch)".to_owned())
                    } else if !active {
                        Some(format!(
                            "{rule_id} is 'ignore' (guard.mode = '{}')",
                            config.guard.mode.as_str()
                        ))
                    } else {
                        None
                    };
                    guard_hits.push(ExplainGuardHit {
                        rule_code: rule_code.clone(),
                        rule_id: rule_id.clone(),
                        source: RuleSource::Custom,
                        effective: eff.as_str(),
                        active,
                        suppressed_reason,
                        target_kind,
                        target: target_desc,
                    });
                }
                _ => {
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
                    let rule_code = rules::find_rule(rule.rule_id())
                        .map_or_else(String::new, |s| s.code.to_owned());
                    guard_hits.push(ExplainGuardHit {
                        rule_code,
                        rule_id: rule.rule_id().to_owned(),
                        source: RuleSource::Builtin,
                        effective: eff.as_str(),
                        active,
                        suppressed_reason,
                        target_kind,
                        target: target_desc,
                    });
                }
            }

            // Independent deny-list (`G304`) check mirroring `guard::prepare`:
            // fires even if the path's own delete rule (e.g. `G301`) is `ignore`.
            if let (Some(dl), Some(fs_port)) = (&deny_list, fs) {
                let check_path = match &t {
                    DeleteTarget::Path {
                        path, recursive, ..
                    }
                    | DeleteTarget::CustomPath {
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
                        rule_code: "G304".to_owned(),
                        rule_id: "guard.deny-list".to_owned(),
                        source: RuleSource::Builtin,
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
        close_enabled: config.close.enabled,
        guard_enabled: config.guard.enabled,
        guard_mode: config.guard.mode.as_str(),
        parse: config.recognize.parse,
        capture: capture_hits,
        close: close_hits,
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
        DeleteTarget::CustomPath {
            path, recursive, ..
        } => {
            let suffix = if *recursive { " (recursive)" } else { "" };
            ("custom-path", format!("{}{suffix}", path.display()))
        }
        DeleteTarget::CustomCommand { argv, .. } => ("custom-command", argv.join(" ")),
        DeleteTarget::CustomClose {
            object_type,
            locator,
            recursive,
            ..
        } => {
            let suffix = if *recursive { " (recursive)" } else { "" };
            ("custom-close", format!("{object_type}: {locator}{suffix}"))
        }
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
    if !v.close_enabled {
        row!(
            out,
            "note: close.enabled = false (all auto-close rules are turned off)"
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
    row!(out, "source: {}", v.source.as_str())?;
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
        let switch = match v.family {
            RuleFamily::Guard => "guard.enabled = false",
            RuleFamily::Close => "close.enabled = false",
            RuleFamily::Capture | RuleFamily::Parse => "recognize.enabled = false",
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
    for p in &v.criteria.patterns {
        row!(out, "  pattern: {p}")?;
    }
    row!(out, "  resolution: {}", v.criteria.resolution)?;
    for ex in &v.criteria.exclusions {
        row!(out, "  exclusion: {ex}")?;
    }
    row!(out, "  verification: {}", v.criteria.verification)?;
    row!(out, "")?;
    row!(out, "examples (matches):")?;
    for ex in &v.examples_match {
        row!(out, "  + {ex}")?;
    }
    row!(out, "examples (ignored):")?;
    for ex in &v.examples_ignore {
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
        "switches: recognize.enabled={}, close.enabled={}, guard.enabled={}, guard.mode={}",
        v.recognize_enabled,
        v.close_enabled,
        v.guard_enabled,
        v.guard_mode
    )?;
    if matches!(v.phase, "capture" | "both" | "all") {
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
    if matches!(v.phase, "close" | "all") {
        row!(out, "")?;
        row!(out, "close (PostToolUse):")?;
        if v.close.is_empty() {
            row!(out, "  (no close rules matched)")?;
        } else {
            for h in &v.close {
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
    if matches!(v.phase, "guard" | "both" | "all") {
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
        if !ids.iter().any(|x| x == &c.rule_id) {
            ids.push(c.rule_id.clone());
        }
    }
    for x in &v.close {
        if !ids.iter().any(|id| id == &x.rule_id) {
            ids.push(x.rule_id.clone());
        }
    }
    for g in &v.guard {
        if !ids.iter().any(|x| x == &g.rule_id) {
            ids.push(g.rule_id.clone());
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use bitrot_sanitation_core::config::{Layer, LayerTable};
    use bitrot_sanitation_core::rules::{self, resolve_config as resolve};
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
        let borg1_names = h.ok(&["brot", "rule", "list", "--harness", "borg1", "-o", "name"]);
        assert!(borg1_names.lines().any(|l| l == "capture.file-write"));
        assert!(borg1_names.lines().any(|l| l == "capture.gh-pr-create"));
        assert!(borg1_names.lines().any(|l| l == "guard.rm"));
        assert!(!borg1_names.lines().any(|l| l == "capture.harness-worktree"));
        assert!(!borg1_names.lines().any(|l| l == "capture.mcp-pr-create"));
        let pi_names = h.ok(&["brot", "rule", "list", "--harness", "pi", "-o", "name"]);
        assert!(!pi_names.lines().any(|l| l == "capture.file-write"));
        assert!(pi_names.lines().any(|l| l == "capture.gh-pr-create"));
        assert!(pi_names.lines().any(|l| l == "guard.rm"));
        assert!(!pi_names.lines().any(|l| l == "capture.harness-worktree"));
        assert!(!pi_names.lines().any(|l| l == "capture.mcp-pr-create"));
        let dsh_names = h.ok(&[
            "brot",
            "rule",
            "list",
            "--harness",
            "deepseek-harness",
            "-o",
            "name",
        ]);
        assert!(dsh_names.lines().any(|l| l == "capture.file-write"));
        assert!(dsh_names.lines().any(|l| l == "capture.gh-pr-create"));
        assert!(dsh_names.lines().any(|l| l == "guard.rm"));
        assert!(!dsh_names.lines().any(|l| l == "capture.harness-worktree"));
        assert!(!dsh_names.lines().any(|l| l == "capture.mcp-pr-create"));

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

        // Fixed codes (case-insensitive) resolve unambiguously even when guard/close share a short key.
        for alias in ["G104", "g104"] {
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
        // Ambiguous short key shared by guard.git-push-delete and close.git-push-delete returns BROT201.
        assert_eq!(
            h.err(&["brot", "rule", "view", "git-push-delete"]),
            "BROT201"
        );
        // Unique short key resolves directly (e.g. `gh-pr-merge` -> `X202`).
        let merge_json: serde_json::Value =
            serde_json::from_str(&h.ok(&["brot", "rule", "view", "gh-pr-merge", "-o", "json"]))
                .unwrap();
        assert_eq!(merge_json["rule"]["code"], "X202");
        assert_eq!(merge_json["rule"]["id"], "close.gh-pr-merge");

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

    #[test]
    fn custom_rules_appear_in_rule_list_view_and_explain() {
        let mut h = Harness::new();
        h.config = resolve(&[LayerTable {
            layer: Layer::User,
            origin: "/Users/dev/.config/brot/brot_config.toml".to_owned(),
            table: json!({
                "guard": {
                    "mode": "off",
                    "custom-rules": [
                        {
                            "name": "limactl-delete",
                            "code": "UG101",
                            "argv-prefix": ["limactl", "delete"],
                            "exclude-any-flag": ["--dry-run"],
                            "target": "command",
                            "action": "block",
                            "reason": "Clean Lima VMs through brot"
                        },
                        {
                            "name": "rimraf",
                            "code": "UG102",
                            "argv-prefix": ["rimraf"],
                            "target": "tracked-path",
                            "recursive": true,
                            "action": "block"
                        }
                    ]
                },
                "recognize": {
                    "custom-rules": [
                        {
                            "name": "cp-clone-dir",
                            "code": "UC101",
                            "argv-prefix": ["cp"],
                            "require-any-flag": ["-R"],
                            "action": "on",
                            "object-type": "directory",
                            "locator-from": "last-arg"
                        },
                        {
                            "name": "wrangler-d1",
                            "code": "UC102",
                            "argv-prefix": ["wrangler", "d1", "create"],
                            "object-type": "cloud"
                        }
                    ]
                }
            }),
        }])
        .unwrap();

        // `--source custom` lists only user-defined rules.
        let custom_names = h.ok(&["brot", "rule", "list", "--source", "custom", "-o", "name"]);
        let listed: Vec<&str> = custom_names.lines().collect();
        assert_eq!(
            listed,
            vec![
                "capture.custom.cp-clone-dir",
                "capture.custom.wrangler-d1",
                "guard.custom.limactl-delete",
                "guard.custom.rimraf",
            ]
        );
        // `--source builtin` excludes user-defined rules.
        let builtin_names = h.ok(&["brot", "rule", "list", "--source", "builtin", "-o", "name"]);
        assert_eq!(builtin_names.lines().count(), rules::all_rules().len());

        // `brot rule view` resolves custom rules by code, full ID, and short name.
        for alias in [
            "UG101",
            "ug101",
            "guard.custom.limactl-delete",
            "limactl-delete",
        ] {
            let v: serde_json::Value =
                serde_json::from_str(&h.ok(&["brot", "rule", "view", alias, "-o", "json"]))
                    .unwrap();
            assert_eq!(v["rule"]["code"], "UG101");
            assert_eq!(v["rule"]["source"], "custom");
            assert_eq!(v["rule"]["effective"], "block");
        }
        let view_cap = h.ok(&["brot", "rule", "view", "UC101"]);
        assert!(view_cap.contains("source: custom"), "{view_cap}");
        assert!(view_cap.contains("last-arg"), "{view_cap}");

        // `brot rule explain` reports custom capture (on & hint) and custom guard hits.
        let exp: serde_json::Value = serde_json::from_str(&h.ok(&[
            "brot",
            "rule",
            "explain",
            "cp -cR /r/src /tmp/out && wrangler d1 create db1 && limactl delete vm1 && rimraf /tmp/out",
            "--cwd",
            "/r",
            "-o",
            "json",
        ]))
        .unwrap();
        let caps = exp["explain"]["capture"].as_array().unwrap();
        assert_eq!(caps.len(), 2, "{caps:?}");
        assert_eq!(caps[0]["rule_code"], "UC101");
        assert_eq!(caps[0]["source"], "custom");
        assert_eq!(caps[0]["active"], true);
        assert_eq!(caps[1]["rule_code"], "UC102");
        assert_eq!(caps[1]["effective"], "hint");
        let guards = exp["explain"]["guard"].as_array().unwrap();
        assert_eq!(guards.len(), 2, "{guards:?}");
        assert_eq!(guards[0]["rule_code"], "UG101");
        assert_eq!(guards[0]["target_kind"], "custom-command");
        assert_eq!(guards[1]["rule_code"], "UG102");
        assert_eq!(guards[1]["target_kind"], "custom-path");
        assert_eq!(h.opens.get(), 0, "custom rule commands never open SQLite");
    }

    #[test]
    fn close_rules_list_view_ambiguity_and_explain() {
        let mut h = Harness::new();
        h.config = resolve(&[LayerTable {
            layer: Layer::User,
            origin: "/Users/dev/.config/brot/brot_config.toml".to_owned(),
            table: json!({
                "close": {
                    "enabled": true,
                    "custom-rules": [{
                        "name": "limactl-delete",
                        "code": "UX101",
                        "argv-prefix": ["limactl", "delete"],
                        "object-type": "custom",
                        "subtype": "lima-vm",
                        "locator-from": "last-arg"
                    }]
                }
            }),
        }])
        .unwrap();

        // `--family close` returns all 16 built-ins plus our custom close rule.
        let names = h.ok(&["brot", "rule", "list", "--family", "close", "-o", "name"]);
        let lines: Vec<&str> = names.lines().collect();
        assert_eq!(lines.len(), 17, "{lines:?}");
        assert!(lines.contains(&"close.gh-pr-merge"));
        assert!(lines.contains(&"close.custom.limactl-delete"));

        // Shared short key `rm` refuses with `BROT201` listing both `G301` and `X301`.
        let err = h
            .run_with(&["brot", "rule", "view", "rm"], &crate::tests_support::INFO)
            .0
            .unwrap_err()
            .to_string();
        assert!(err.contains("BROT201"), "{err}");
        assert!(err.contains("G301"), "{err}");
        assert!(err.contains("X301"), "{err}");

        // Explicit code / full ID / unique short key all resolve.
        for alias in ["X301", "x301", "close.rm"] {
            let v: serde_json::Value =
                serde_json::from_str(&h.ok(&["brot", "rule", "view", alias, "-o", "json"]))
                    .unwrap();
            assert_eq!(v["rule"]["code"], "X301");
            assert_eq!(v["rule"]["family"], "close");
            assert_eq!(v["rule"]["effective"], "on");
        }
        let ux: serde_json::Value =
            serde_json::from_str(&h.ok(&["brot", "rule", "view", "UX101", "-o", "json"])).unwrap();
        assert_eq!(ux["rule"]["code"], "UX101");
        assert_eq!(ux["rule"]["source"], "custom");
        assert!(
            ux["rule"]["config_snippet"]
                .as_str()
                .unwrap()
                .contains("subtype = \"lima-vm\""),
            "custom object-type snippet must include subtype: {}",
            ux["rule"]["config_snippet"]
        );

        // Flag and positional-arg custom close rules emit matching examples, and
        // family-scoped custom guard names (e.g. `gh-pr-merge`) stay loadable while
        // unqualified `rule view` reports cross-family ambiguity.
        let mut h2 = Harness::new();
        h2.config = resolve(&[LayerTable {
            layer: Layer::User,
            origin: "/Users/dev/.config/brot/brot_config.toml".to_owned(),
            table: json!({
                "guard": {
                    "custom-rules": [{
                        "name": "gh-pr-merge",
                        "code": "UG101",
                        "argv-prefix": ["gh", "pr", "merge"],
                        "action": "warn"
                    }]
                },
                "close": {
                    "custom-rules": [
                        {
                            "name": "unlink-flag",
                            "code": "UX102",
                            "argv-prefix": ["unlink-by-name"],
                            "object-type": "file",
                            "locator-from": "flag:--path"
                        },
                        {
                            "name": "unlink-pos",
                            "code": "UX103",
                            "argv-prefix": ["unlink-pos"],
                            "object-type": "file",
                            "locator-from": "arg:2"
                        }
                    ]
                }
            }),
        }])
        .unwrap();
        let flag_v: serde_json::Value =
            serde_json::from_str(&h2.ok(&["brot", "rule", "view", "UX102", "-o", "json"])).unwrap();
        assert_eq!(
            flag_v["rule"]["examples_match"][0],
            "unlink-by-name --path /tmp/target"
        );
        let pos_v: serde_json::Value =
            serde_json::from_str(&h2.ok(&["brot", "rule", "view", "UX103", "-o", "json"])).unwrap();
        assert_eq!(
            pos_v["rule"]["examples_match"][0],
            "unlink-pos arg0 arg1 /tmp/target"
        );
        let amb = h2
            .run_with(
                &["brot", "rule", "view", "gh-pr-merge"],
                &crate::tests_support::INFO,
            )
            .0
            .unwrap_err()
            .to_string();
        assert!(
            amb.contains("BROT201") && amb.contains("X202") && amb.contains("UG101"),
            "{amb}"
        );
        let by_code: serde_json::Value =
            serde_json::from_str(&h2.ok(&["brot", "rule", "view", "UG101", "-o", "json"])).unwrap();
        assert_eq!(by_code["rule"]["id"], "guard.custom.gh-pr-merge");

        // `rule explain --phase close` reports both `X202` and `UX101`.
        let exp: serde_json::Value = serde_json::from_str(&h.ok(&[
            "brot",
            "rule",
            "explain",
            "--phase",
            "close",
            "gh pr merge 42 --squash && limactl delete sandbox-01",
            "--cwd",
            "/r",
            "-o",
            "json",
        ]))
        .unwrap();
        let closes = exp["explain"]["close"].as_array().unwrap();
        assert_eq!(closes.len(), 2, "{closes:?}");
        assert_eq!(closes[0]["rule_code"], "X202");
        assert_eq!(closes[0]["active"], true);
        assert_eq!(closes[1]["rule_code"], "UX101");
        assert_eq!(closes[1]["source"], "custom");
        assert_eq!(h.opens.get(), 0, "close rule commands never open SQLite");
    }
}
