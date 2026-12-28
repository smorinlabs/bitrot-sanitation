//! `brot config view [--show-origin]` and `brot config validate`
//! (design §12.1, §13; R5.7, R5.8; P22).
//!
//! Dispatched before the database is opened so config inspection and
//! validation never create or migrate a database.

use std::collections::BTreeMap;
use std::io::{self, Write};

use bitrot_sanitation_core::config::{
    AutoPurgeMode, CheckPrMerge, CleanPolicy, CloudRecognizer, Config, DeleteMode, GuardMode,
    Layer, Ownership, ParseConfig, ReconcileMode, SweepRemoteBranches, Trigger,
};
use bitrot_sanitation_core::rules::{
    CaptureRuleAction, CloseRuleAction, CustomCaptureRule, CustomCloseRule, CustomGuardRule,
    GuardRuleAction,
};
use serde::Serialize;
use serde_json::json;

use crate::commands::ConfigCmd;
use crate::render::{Rendered, row};

/// Layer and optional file path for one effective configuration key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OriginInfo {
    /// `default`, `system`, `user`, or `project`.
    pub layer: &'static str,
    /// Path of the highest-precedence file that set this key, or `null` when
    /// using the built-in default.
    pub path: Option<String>,
}

impl OriginInfo {
    pub(crate) fn for_key(config: &Config, key: &str) -> Self {
        match config.origin_layers.get(key) {
            Some(layer) => Self {
                layer: layer.as_str(),
                path: config.origins.get(key).cloned(),
            },
            None => Self::default_origin(),
        }
    }

    pub(crate) fn default_origin() -> Self {
        Self {
            layer: "default",
            path: None,
        }
    }

    pub(crate) fn format_table(&self, show_origin: bool) -> String {
        if show_origin {
            match &self.path {
                Some(p) => format!("({}: {p})", self.layer),
                None => format!("({})", self.layer),
            }
        } else {
            format!("({})", self.layer)
        }
    }
}

/// `[clean]` section in `config view`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CleanSection {
    /// Effective `clean.policy`.
    pub policy: CleanPolicy,
    /// Effective `clean.ownership`.
    pub ownership: Ownership,
    /// Effective `clean.check-pr-merge`.
    pub check_pr_merge: CheckPrMerge,
}

/// `[sweep]` section in `config view`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SweepSection {
    /// Effective `sweep.remote-branches`.
    pub remote_branches: SweepRemoteBranches,
    /// Effective `sweep.ignored-allowlist`.
    pub ignored_allowlist: Vec<String>,
    /// Effective `sweep.protected-branches`.
    pub protected_branches: Vec<String>,
}

/// `[delete]` section in `config view`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeleteSection {
    /// Effective `delete.mode`.
    pub mode: DeleteMode,
    /// Effective `delete.quarantine-retention`.
    pub quarantine_retention: String,
    /// Effective `delete.quarantine-max-size`.
    pub quarantine_max_size: String,
    /// Effective `delete.auto-purge`.
    pub auto_purge: AutoPurgeMode,
    /// Effective `delete.notify-when-non-tty`.
    pub notify_when_non_tty: bool,
    /// Effective `[delete.mode-by-type]`.
    pub mode_by_type: BTreeMap<String, DeleteMode>,
}

/// `[deny]` section in `config view`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DenySection {
    /// Effective `deny.paths`.
    pub paths: Vec<String>,
    /// Effective `deny.prefixes`.
    pub prefixes: Vec<String>,
    /// Effective `deny.unprotect`.
    pub unprotect: Vec<String>,
}

/// `[evaluate]` section in `config view`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EvaluateSection {
    /// Effective `evaluate.triggers`.
    pub triggers: Vec<Trigger>,
}

/// `[close]` section in `config view`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CloseSection {
    /// Effective `close.enabled` master kill switch.
    pub enabled: bool,
    /// Explicit per-rule overrides under `[close.rules]`.
    pub rules: BTreeMap<String, CloseRuleAction>,
    /// User-defined post-tool auto-close rules (`[[close.custom-rules]]`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub custom_rules: Vec<CustomCloseRule>,
}

/// `[guard]` section in `config view`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GuardSection {
    /// Effective `guard.enabled` master kill switch.
    pub enabled: bool,
    /// Effective `guard.mode`.
    pub mode: GuardMode,
    /// Explicit per-rule overrides under `[guard.rules]`.
    pub rules: BTreeMap<String, GuardRuleAction>,
    /// User-defined pre-tool guard rules (`[[guard.custom-rules]]`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub custom_rules: Vec<CustomGuardRule>,
}

/// `[recognize]` section in `config view`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecognizeSection {
    /// Effective `recognize.enabled` master kill switch.
    pub enabled: bool,
    /// Effective `recognize.file-exclude-prefixes`.
    pub file_exclude_prefixes: Vec<String>,
    /// Effective `recognize.cloud`.
    pub cloud: Vec<CloudRecognizer>,
    /// Explicit per-rule overrides under `[recognize.rules]`.
    pub rules: BTreeMap<String, CaptureRuleAction>,
    /// User-defined post-tool capture/hint rules (`[[recognize.custom-rules]]`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub custom_rules: Vec<CustomCaptureRule>,
    /// Effective `[recognize.parse]` normalizer switches.
    pub parse: ParseConfig,
}

/// `[reconcile]` section in `config view`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReconcileSection {
    /// Effective `reconcile.mode`.
    pub mode: ReconcileMode,
    /// Effective `reconcile.notify-when-non-tty`.
    pub notify_when_non_tty: bool,
    /// Effective `reconcile.local-interval`.
    pub local_interval: String,
    /// Effective `reconcile.network`.
    pub network: bool,
    /// Effective `reconcile.network-interval`.
    pub network_interval: String,
    /// Effective `reconcile.verify-after`.
    pub verify_after: String,
    /// Effective `reconcile.verify-window`.
    pub verify_window: String,
    /// Effective `reconcile.max-network-checks`.
    pub max_network_checks: u32,
    /// Effective `reconcile.sla`.
    pub sla: String,
    /// Effective `[reconcile.sla-by-type]`.
    pub sla_by_type: BTreeMap<String, String>,
}

/// `[liveness]` section in `config view`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LivenessSection {
    /// Effective `liveness.stale-after`.
    pub stale_after: String,
}

/// The rendered payload of `brot config view`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigView {
    /// `[clean]`.
    pub clean: CleanSection,
    /// `[sweep]`.
    pub sweep: SweepSection,
    /// `[delete]`.
    pub delete: DeleteSection,
    /// `[deny]`.
    pub deny: DenySection,
    /// `[evaluate]`.
    pub evaluate: EvaluateSection,
    /// `[guard]`.
    pub guard: GuardSection,
    /// `[close]`.
    pub close: CloseSection,
    /// `[reconcile]`.
    pub reconcile: ReconcileSection,
    /// `[recognize]`.
    pub recognize: RecognizeSection,
    /// `[liveness]`.
    pub liveness: LivenessSection,
    /// Layer and file origin for every effective key.
    pub origins: BTreeMap<String, OriginInfo>,
    /// Whether `--show-origin` was requested (controls table path display).
    #[serde(skip)]
    pub show_origin: bool,
}

/// The rendered payload of `brot config validate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigValidation {
    /// Always `true` when returned (`load_config` fails with `BROT104`/`BROT202`/`BROT203` otherwise).
    pub valid: bool,
    /// Effective `clean.policy`.
    pub effective_policy: CleanPolicy,
    /// Layer that supplied `clean.policy` (`default`, `system`, `user`, `project`).
    pub policy_layer: &'static str,
    /// Effective `guard.enabled` master kill switch.
    pub effective_guard_enabled: bool,
    /// Effective `guard.mode`.
    pub effective_guard_mode: GuardMode,
    /// Layer that supplied `guard.mode` (`default`, `system`, `user`, `project`).
    pub guard_mode_layer: &'static str,
    /// Distinct config files that contributed keys to the effective config, in
    /// sorted order.
    pub files: Vec<String>,
}

/// Build the rendered result for `brot config view|validate`.
#[must_use]
pub(crate) fn run(cmd: &ConfigCmd, config: &Config) -> Rendered {
    match cmd {
        ConfigCmd::View { show_origin } => {
            Rendered::ConfigView(Box::new(build_view(config, *show_origin)))
        }
        ConfigCmd::Validate => Rendered::ConfigValidated(build_validation(config)),
    }
}

fn build_view(config: &Config, show_origin: bool) -> ConfigView {
    let mut origins = BTreeMap::new();
    for key in [
        "clean.policy",
        "clean.ownership",
        "clean.check-pr-merge",
        "sweep.remote-branches",
        "sweep.ignored-allowlist",
        "sweep.protected-branches",
        "delete.mode",
        "delete.quarantine-retention",
        "delete.quarantine-max-size",
        "delete.auto-purge",
        "delete.notify-when-non-tty",
        "deny.paths",
        "deny.prefixes",
        "deny.unprotect",
        "evaluate.triggers",
        "guard.enabled",
        "guard.mode",
        "close.enabled",
        "reconcile.mode",
        "reconcile.notify-when-non-tty",
        "reconcile.local-interval",
        "reconcile.network",
        "reconcile.network-interval",
        "reconcile.verify-after",
        "reconcile.verify-window",
        "reconcile.max-network-checks",
        "reconcile.sla",
        "recognize.enabled",
        "recognize.file-exclude-prefixes",
        "recognize.cloud",
        "recognize.parse.abs-bin-path",
        "recognize.parse.shell-wrapper",
        "recognize.parse.pr-trailing-hint",
        "recognize.parse.multiline-errexit-cd",
        "recognize.parse.static-var-assign",
        "recognize.parse.seq-cd",
        "recognize.parse.cmd-wrappers",
        "liveness.stale-after",
    ] {
        origins.insert(key.to_owned(), OriginInfo::for_key(config, key));
    }
    for type_key in config.delete.mode_by_type.keys() {
        let key = format!("delete.mode-by-type.{type_key}");
        origins.insert(key.clone(), OriginInfo::for_key(config, &key));
    }
    for rule_key in config.guard.rules.keys() {
        let key = format!("guard.rules.{rule_key}");
        origins.insert(key.clone(), OriginInfo::for_key(config, &key));
    }
    for rule_key in config.close.rules.keys() {
        let key = format!("close.rules.{rule_key}");
        origins.insert(key.clone(), OriginInfo::for_key(config, &key));
    }
    for type_key in config.reconcile.sla_by_type.keys() {
        let key = format!("reconcile.sla-by-type.{type_key}");
        origins.insert(key.clone(), OriginInfo::for_key(config, &key));
    }
    for rule_key in config.recognize.rules.keys() {
        let key = format!("recognize.rules.{rule_key}");
        origins.insert(key.clone(), OriginInfo::for_key(config, &key));
    }
    if !config.guard.custom_rules.is_empty() {
        origins.insert(
            "guard.custom-rules".to_owned(),
            OriginInfo::for_key(config, "guard.custom-rules"),
        );
    }
    if !config.close.custom_rules.is_empty() {
        origins.insert(
            "close.custom-rules".to_owned(),
            OriginInfo::for_key(config, "close.custom-rules"),
        );
    }
    if !config.recognize.custom_rules.is_empty() {
        origins.insert(
            "recognize.custom-rules".to_owned(),
            OriginInfo::for_key(config, "recognize.custom-rules"),
        );
    }
    ConfigView {
        clean: CleanSection {
            policy: config.clean.policy,
            ownership: config.clean.ownership,
            check_pr_merge: config.clean.check_pr_merge,
        },
        sweep: SweepSection {
            remote_branches: config.sweep.remote_branches,
            ignored_allowlist: config.sweep.ignored_allowlist.clone(),
            protected_branches: config.sweep.protected_branches.clone(),
        },
        delete: DeleteSection {
            mode: config.delete.mode,
            quarantine_retention: config.delete.quarantine_retention.text.clone(),
            quarantine_max_size: config.delete.quarantine_max_size.text.clone(),
            auto_purge: config.delete.auto_purge,
            notify_when_non_tty: config.delete.notify_when_non_tty,
            mode_by_type: config.delete.mode_by_type.clone(),
        },
        deny: DenySection {
            paths: config.deny.paths.clone(),
            prefixes: config.deny.prefixes.clone(),
            unprotect: config.deny.unprotect.clone(),
        },
        evaluate: EvaluateSection {
            triggers: config.evaluate.triggers.clone(),
        },
        guard: GuardSection {
            enabled: config.guard.enabled,
            mode: config.guard.mode,
            rules: config.guard.rules.clone(),
            custom_rules: config.guard.custom_rules.clone(),
        },
        close: CloseSection {
            enabled: config.close.enabled,
            rules: config.close.rules.clone(),
            custom_rules: config.close.custom_rules.clone(),
        },
        reconcile: ReconcileSection {
            mode: config.reconcile.mode,
            notify_when_non_tty: config.reconcile.notify_when_non_tty,
            local_interval: config.reconcile.local_interval.text.clone(),
            network: config.reconcile.network,
            network_interval: config.reconcile.network_interval.text.clone(),
            verify_after: config.reconcile.verify_after.text.clone(),
            verify_window: config.reconcile.verify_window.text.clone(),
            max_network_checks: config.reconcile.max_network_checks,
            sla: config.reconcile.sla.text.clone(),
            sla_by_type: config
                .reconcile
                .sla_by_type
                .iter()
                .map(|(k, v)| (k.clone(), v.text.clone()))
                .collect(),
        },
        recognize: RecognizeSection {
            enabled: config.recognize.enabled,
            file_exclude_prefixes: config.recognize.file_exclude_prefixes.clone(),
            cloud: config.recognize.cloud.clone(),
            rules: config.recognize.rules.clone(),
            custom_rules: config.recognize.custom_rules.clone(),
            parse: config.recognize.parse,
        },
        liveness: LivenessSection {
            stale_after: config.liveness.stale_after.text.clone(),
        },
        origins,
        show_origin,
    }
}

fn build_validation(config: &Config) -> ConfigValidation {
    let mut files: Vec<String> = config.origins.values().cloned().collect();
    files.sort();
    files.dedup();
    let policy_layer = config
        .origin_layers
        .get("clean.policy")
        .map_or("default", |l: &Layer| l.as_str());
    let guard_mode_layer = config
        .origin_layers
        .get("guard.mode")
        .map_or("default", |l: &Layer| l.as_str());
    ConfigValidation {
        valid: true,
        effective_policy: config.clean.policy,
        policy_layer,
        effective_guard_enabled: config.guard.enabled,
        effective_guard_mode: config.guard.mode,
        guard_mode_layer,
        files,
    }
}

fn json_array(items: &[String]) -> String {
    serde_json::to_string(items).unwrap_or_else(|_| "[]".to_owned())
}

fn origin_tag(view: &ConfigView, key: &str) -> String {
    view.origins.get(key).map_or_else(
        || "(default)".to_owned(),
        |o| o.format_table(view.show_origin),
    )
}

/// Table rendering for `brot config view`.
pub(crate) fn view_table(v: &ConfigView, out: &mut dyn Write) -> io::Result<()> {
    row!(
        out,
        "clean.policy = {}  {}",
        v.clean.policy,
        origin_tag(v, "clean.policy")
    )?;
    row!(
        out,
        "clean.ownership = {}  {}",
        v.clean.ownership.as_str(),
        origin_tag(v, "clean.ownership")
    )?;
    row!(
        out,
        "clean.check-pr-merge = {}  {}",
        v.clean.check_pr_merge,
        origin_tag(v, "clean.check-pr-merge")
    )?;
    row!(
        out,
        "sweep.remote-branches = {}  {}",
        v.sweep.remote_branches,
        origin_tag(v, "sweep.remote-branches")
    )?;
    row!(
        out,
        "sweep.ignored-allowlist = {}  {}",
        json_array(&v.sweep.ignored_allowlist),
        origin_tag(v, "sweep.ignored-allowlist")
    )?;
    row!(
        out,
        "sweep.protected-branches = {}  {}",
        json_array(&v.sweep.protected_branches),
        origin_tag(v, "sweep.protected-branches")
    )?;
    row!(
        out,
        "delete.mode = {}  {}",
        v.delete.mode,
        origin_tag(v, "delete.mode")
    )?;
    row!(
        out,
        "delete.quarantine-retention = {}  {}",
        v.delete.quarantine_retention,
        origin_tag(v, "delete.quarantine-retention")
    )?;
    row!(
        out,
        "delete.quarantine-max-size = {}  {}",
        v.delete.quarantine_max_size,
        origin_tag(v, "delete.quarantine-max-size")
    )?;
    row!(
        out,
        "delete.auto-purge = {}  {}",
        v.delete.auto_purge,
        origin_tag(v, "delete.auto-purge")
    )?;
    row!(
        out,
        "delete.notify-when-non-tty = {}  {}",
        v.delete.notify_when_non_tty,
        origin_tag(v, "delete.notify-when-non-tty")
    )?;
    for (type_key, mode) in &v.delete.mode_by_type {
        let key = format!("delete.mode-by-type.{type_key}");
        row!(out, "{key} = {mode}  {}", origin_tag(v, &key))?;
    }
    row!(
        out,
        "deny.paths = {}  {}",
        json_array(&v.deny.paths),
        origin_tag(v, "deny.paths")
    )?;
    row!(
        out,
        "deny.prefixes = {}  {}",
        json_array(&v.deny.prefixes),
        origin_tag(v, "deny.prefixes")
    )?;
    row!(
        out,
        "deny.unprotect = {}  {}",
        json_array(&v.deny.unprotect),
        origin_tag(v, "deny.unprotect")
    )?;
    let triggers: Vec<String> = v
        .evaluate
        .triggers
        .iter()
        .map(|t| t.as_str().to_owned())
        .collect();
    row!(
        out,
        "evaluate.triggers = {}  {}",
        json_array(&triggers),
        origin_tag(v, "evaluate.triggers")
    )?;
    row!(
        out,
        "guard.enabled = {}  {}",
        v.guard.enabled,
        origin_tag(v, "guard.enabled")
    )?;
    row!(
        out,
        "guard.mode = {}  {}",
        v.guard.mode,
        origin_tag(v, "guard.mode")
    )?;
    for (rule_key, action) in &v.guard.rules {
        let key = format!("guard.rules.{rule_key}");
        row!(out, "{key} = {}  {}", action.as_str(), origin_tag(v, &key))?;
    }
    if !v.guard.custom_rules.is_empty() {
        row!(
            out,
            "guard.custom-rules = {} rule(s)  {}",
            v.guard.custom_rules.len(),
            origin_tag(v, "guard.custom-rules")
        )?;
    }
    row!(
        out,
        "close.enabled = {}  {}",
        v.close.enabled,
        origin_tag(v, "close.enabled")
    )?;
    for (rule_key, action) in &v.close.rules {
        let key = format!("close.rules.{rule_key}");
        row!(out, "{key} = {}  {}", action.as_str(), origin_tag(v, &key))?;
    }
    if !v.close.custom_rules.is_empty() {
        row!(
            out,
            "close.custom-rules = {} rule(s)  {}",
            v.close.custom_rules.len(),
            origin_tag(v, "close.custom-rules")
        )?;
    }
    row!(
        out,
        "reconcile.mode = {}  {}",
        v.reconcile.mode,
        origin_tag(v, "reconcile.mode")
    )?;
    row!(
        out,
        "reconcile.notify-when-non-tty = {}  {}",
        v.reconcile.notify_when_non_tty,
        origin_tag(v, "reconcile.notify-when-non-tty")
    )?;
    row!(
        out,
        "reconcile.local-interval = {}  {}",
        v.reconcile.local_interval,
        origin_tag(v, "reconcile.local-interval")
    )?;
    row!(
        out,
        "reconcile.network = {}  {}",
        v.reconcile.network,
        origin_tag(v, "reconcile.network")
    )?;
    row!(
        out,
        "reconcile.network-interval = {}  {}",
        v.reconcile.network_interval,
        origin_tag(v, "reconcile.network-interval")
    )?;
    row!(
        out,
        "reconcile.verify-after = {}  {}",
        v.reconcile.verify_after,
        origin_tag(v, "reconcile.verify-after")
    )?;
    row!(
        out,
        "reconcile.verify-window = {}  {}",
        v.reconcile.verify_window,
        origin_tag(v, "reconcile.verify-window")
    )?;
    row!(
        out,
        "reconcile.max-network-checks = {}  {}",
        v.reconcile.max_network_checks,
        origin_tag(v, "reconcile.max-network-checks")
    )?;
    row!(
        out,
        "reconcile.sla = {}  {}",
        v.reconcile.sla,
        origin_tag(v, "reconcile.sla")
    )?;
    for (type_key, sla) in &v.reconcile.sla_by_type {
        let key = format!("reconcile.sla-by-type.{type_key}");
        row!(out, "{key} = {sla}  {}", origin_tag(v, &key))?;
    }
    row!(
        out,
        "recognize.enabled = {}  {}",
        v.recognize.enabled,
        origin_tag(v, "recognize.enabled")
    )?;
    row!(
        out,
        "recognize.file-exclude-prefixes = {}  {}",
        json_array(&v.recognize.file_exclude_prefixes),
        origin_tag(v, "recognize.file-exclude-prefixes")
    )?;
    let cloud = serde_json::to_string(&v.recognize.cloud).unwrap_or_else(|_| "[]".to_owned());
    row!(
        out,
        "recognize.cloud = {cloud}  {}",
        origin_tag(v, "recognize.cloud")
    )?;
    for (rule_key, action) in &v.recognize.rules {
        let key = format!("recognize.rules.{rule_key}");
        row!(out, "{key} = {}  {}", action.as_str(), origin_tag(v, &key))?;
    }
    if !v.recognize.custom_rules.is_empty() {
        row!(
            out,
            "recognize.custom-rules = {} rule(s)  {}",
            v.recognize.custom_rules.len(),
            origin_tag(v, "recognize.custom-rules")
        )?;
    }
    row!(
        out,
        "recognize.parse.abs-bin-path = {}  {}",
        v.recognize.parse.abs_bin_path,
        origin_tag(v, "recognize.parse.abs-bin-path")
    )?;
    row!(
        out,
        "recognize.parse.shell-wrapper = {}  {}",
        v.recognize.parse.shell_wrapper,
        origin_tag(v, "recognize.parse.shell-wrapper")
    )?;
    row!(
        out,
        "recognize.parse.pr-trailing-hint = {}  {}",
        v.recognize.parse.pr_trailing_hint,
        origin_tag(v, "recognize.parse.pr-trailing-hint")
    )?;
    row!(
        out,
        "recognize.parse.multiline-errexit-cd = {}  {}",
        v.recognize.parse.multiline_errexit_cd,
        origin_tag(v, "recognize.parse.multiline-errexit-cd")
    )?;
    row!(
        out,
        "recognize.parse.static-var-assign = {}  {}",
        v.recognize.parse.static_var_assign,
        origin_tag(v, "recognize.parse.static-var-assign")
    )?;
    row!(
        out,
        "recognize.parse.seq-cd = {}  {}",
        v.recognize.parse.seq_cd,
        origin_tag(v, "recognize.parse.seq-cd")
    )?;
    row!(
        out,
        "recognize.parse.cmd-wrappers = {}  {}",
        v.recognize.parse.cmd_wrappers,
        origin_tag(v, "recognize.parse.cmd-wrappers")
    )?;
    row!(
        out,
        "liveness.stale-after = {}  {}",
        v.liveness.stale_after,
        origin_tag(v, "liveness.stale-after")
    )
}

/// Key names, for `brot config view -o name`.
pub(crate) fn view_names(v: &ConfigView) -> Vec<String> {
    v.origins.keys().cloned().collect()
}

/// JSON document for `brot config view -o json`.
pub(crate) fn view_json(v: &ConfigView) -> serde_json::Value {
    json!({ "config": v })
}

/// Table rendering for `brot config validate`.
pub(crate) fn validate_table(v: &ConfigValidation, out: &mut dyn Write) -> io::Result<()> {
    row!(
        out,
        "config ok (clean.policy = {}, layer: {})",
        v.effective_policy,
        v.policy_layer
    )?;
    for f in &v.files {
        row!(out, "  file: {f}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use bitrot_sanitation_core::config::{Layer, LayerTable};
    use bitrot_sanitation_core::rules::resolve_config as resolve;
    use serde_json::json;

    use crate::tests_support::Harness;

    /// P22-TS04: `brot config view` (defaults) table and JSON snapshots, and
    /// confirmation that it never opens the database.
    #[test]
    fn p22_ts04_config_view_defaults_snapshots() {
        let h = Harness::new();
        let table = h.ok(&["brot", "config", "view"]);
        insta::assert_snapshot!("config_view_defaults_table", table);
        let json_out = h.ok(&["brot", "config", "view", "-o", "json"]);
        let value: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        insta::assert_json_snapshot!("config_view_defaults_json", value);
        assert_eq!(h.opens.get(), 0, "config view must never open the store");
    }

    /// P22-TS04: `brot config view --show-origin` with layered user + project
    /// tightening, table and JSON snapshots, plus `brot config validate`.
    #[test]
    fn p22_ts04_config_view_layered_show_origin_snapshots() {
        let mut h = Harness::new();
        h.config = resolve(&[
            LayerTable {
                layer: Layer::User,
                origin: "/Users/s/.config/brot/brot_config.toml".to_owned(),
                table: json!({
                    "clean": { "policy": "auto-low-risk" },
                    "delete": {
                        "mode": "quarantine",
                        "mode-by-type": { "directory": "trash" }
                    },
                    "deny": { "paths": ["/Users/s/important"] }
                }),
            },
            LayerTable {
                layer: Layer::Project,
                origin: "/Users/s/c/repo/.brot/brot_config.toml".to_owned(),
                table: json!({
                    "clean": { "policy": "confirm-each" }
                }),
            },
        ])
        .unwrap();

        let table = h.ok(&["brot", "config", "view", "--show-origin"]);
        insta::assert_snapshot!("config_view_layered_table", table);
        let json_out = h.ok(&["brot", "config", "view", "--show-origin", "-o", "json"]);
        let value: serde_json::Value = serde_json::from_str(&json_out).unwrap();
        insta::assert_json_snapshot!("config_view_layered_json", value);

        let val_table = h.ok(&["brot", "config", "validate"]);
        assert!(
            val_table.contains("config ok (clean.policy = confirm-each, layer: project)"),
            "{val_table}"
        );
        let val_json: serde_json::Value =
            serde_json::from_str(&h.ok(&["brot", "config", "validate", "-o", "json"])).unwrap();
        assert_eq!(val_json["valid"], true);
        assert_eq!(val_json["effective_policy"], "confirm-each");
        assert_eq!(val_json["policy_layer"], "project");
        assert_eq!(h.opens.get(), 0, "config commands never open the store");
    }
}
