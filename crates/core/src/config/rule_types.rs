//! Pure rule-configuration data types, bounds, syntactic validators, and the
//! [`RuleCatalog`] callback trait used by [`super::resolve_with_rules`].
//!
//! Keeping these types in the engine `config` module lets `config.rs` parse
//! and validate `[recognize]`, `[close]`, and `[guard]` sections without
//! importing the integration-side `crate::rules` registry (ADR-0001 §3.2).

use serde::Serialize;

/// Maximum user-defined custom rules allowed per family (`[[guard.custom-rules]]`,
/// `[[recognize.custom-rules]]`, and `[[close.custom-rules]]`) so hook evaluation
/// stays strictly bounded.
pub const MAX_CUSTOM_RULES: usize = 64;

/// Maximum tokens in a custom rule's `argv-prefix`.
pub const MAX_CUSTOM_PREFIX_TOKENS: usize = 8;

/// Maximum bytes in one custom rule prefix token or flag string.
pub const MAX_CUSTOM_TOKEN_BYTES: usize = 128;

/// Maximum entries in `require-any-flag` or `exclude-any-flag`.
pub const MAX_CUSTOM_FLAGS: usize = 16;

/// Maximum bytes in a custom rule `summary` or `reason`.
pub const MAX_CUSTOM_TEXT_BYTES: usize = 256;

/// Where a rule in `brot rule` originates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuleSource {
    /// Compiled into `brot`'s central built-in registry.
    Builtin,
    /// Declared by the user in `[[guard.custom-rules]]`,
    /// `[[recognize.custom-rules]]`, or `[[close.custom-rules]]`.
    Custom,
}

impl RuleSource {
    /// Canonical lowercase spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            RuleSource::Builtin => "builtin",
            RuleSource::Custom => "custom",
        }
    }
}

/// Which hook phase a rule belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuleFamily {
    /// `PostToolUse` / `tool-after` auto-capture rules (`[recognize.rules]`).
    Capture,
    /// `PostToolUse` / `tool-after` non-blocking auto-close rules (`[close.rules]`).
    Close,
    /// `PreToolUse` / `pre-tool` raw-delete guard rules (`[guard.rules]`).
    Guard,
    /// Shell-command normalization options for capture parsing (`[recognize.parse]`).
    Parse,
}

impl RuleFamily {
    /// Stable lowercase spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            RuleFamily::Capture => "capture",
            RuleFamily::Close => "close",
            RuleFamily::Guard => "guard",
            RuleFamily::Parse => "parse",
        }
    }

    /// Parse from CLI or config text.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "capture" => Some(RuleFamily::Capture),
            "close" => Some(RuleFamily::Close),
            "guard" => Some(RuleFamily::Guard),
            "parse" => Some(RuleFamily::Parse),
            _ => None,
        }
    }

    /// TOML table path where rules in this family are configured.
    #[must_use]
    pub const fn config_table(self) -> &'static str {
        match self {
            RuleFamily::Capture => "recognize.rules",
            RuleFamily::Close => "close.rules",
            RuleFamily::Guard => "guard.rules",
            RuleFamily::Parse => "recognize.parse",
        }
    }

    /// Single-letter fixed code prefix (`C` capture, `X` close, `G` guard, `P` parse).
    #[must_use]
    pub const fn code_prefix(self) -> char {
        match self {
            RuleFamily::Capture => 'C',
            RuleFamily::Close => 'X',
            RuleFamily::Guard => 'G',
            RuleFamily::Parse => 'P',
        }
    }
}

/// Configured or effective state for an auto-capture rule (`[recognize.rules]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaptureRuleAction {
    /// Disabled: rule never emits candidates or hints.
    Off,
    /// Passive hint only: never auto-registers into SQLite; emits a diagnostic
    /// hint for the agent/skill when supported.
    Hint,
    /// Active: auto-registers accepted candidates into SQLite (`needs_validation`).
    On,
}

impl CaptureRuleAction {
    /// Parse a capture rule state string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "off" | "ignore" => Some(CaptureRuleAction::Off),
            "hint" => Some(CaptureRuleAction::Hint),
            "on" => Some(CaptureRuleAction::On),
            _ => None,
        }
    }

    /// Canonical spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            CaptureRuleAction::Off => "off",
            CaptureRuleAction::Hint => "hint",
            CaptureRuleAction::On => "on",
        }
    }
}

/// Configured or effective state for a post-tool auto-close capture rule (`[close.rules]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CloseRuleAction {
    /// Disabled: rule never records closes.
    Off,
    /// Active: matching succeeded commands/tools close already-tracked objects.
    #[default]
    On,
}

impl CloseRuleAction {
    /// Parse a close rule state string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "off" | "ignore" => Some(CloseRuleAction::Off),
            "on" => Some(CloseRuleAction::On),
            _ => None,
        }
    }

    /// Canonical spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            CloseRuleAction::Off => "off",
            CloseRuleAction::On => "on",
        }
    }
}

/// Configured or effective state for a pre-tool guard rule (`[guard.rules]`).
///
/// Ordered from least strict (`Ignore`) to strictest (`Block`) so project-layer
/// monotonicity checks (`parsed < current`) are a single comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum GuardRuleAction {
    /// Pass-through: this rule never warns or blocks.
    #[default]
    Ignore,
    /// Allow execution, emitting a harness-native advisory warning naming the rule ID.
    Warn,
    /// Deny execution via harness-native pre-tool block envelope naming the rule ID.
    Block,
}

impl GuardRuleAction {
    /// Parse a guard rule action string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "ignore" | "off" => Some(GuardRuleAction::Ignore),
            "warn" => Some(GuardRuleAction::Warn),
            "block" => Some(GuardRuleAction::Block),
            _ => None,
        }
    }

    /// Canonical spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            GuardRuleAction::Ignore => "ignore",
            GuardRuleAction::Warn => "warn",
            GuardRuleAction::Block => "block",
        }
    }
}

/// Built-in default behavior of a rule before user/project overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleDefault {
    /// Default capture state (`on`, `hint`, or `off`).
    Capture(CaptureRuleAction),
    /// Default auto-close state (`on` or `off`).
    Close(CloseRuleAction),
    /// Guard rule inherits `[guard].mode` (`off -> ignore`, `warn -> warn`, `block -> block`).
    GuardInherit,
    /// Guard rule uses a fixed ceiling when `[guard].mode != off` (e.g. `warn` or `ignore`),
    /// and is `ignore` when `[guard].mode == off` unless explicitly overridden in `[guard.rules]`.
    GuardWhenActive(GuardRuleAction),
    /// Default boolean state for a `[recognize.parse]` toggle.
    Parse(bool),
}

impl RuleDefault {
    /// Human-readable default label for tables and `rule view`.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            RuleDefault::Capture(a) => a.as_str(),
            RuleDefault::Close(a) => a.as_str(),
            RuleDefault::GuardInherit => "inherit",
            RuleDefault::GuardWhenActive(GuardRuleAction::Ignore) => "ignore",
            RuleDefault::GuardWhenActive(GuardRuleAction::Warn) => "warn (when active)",
            RuleDefault::GuardWhenActive(GuardRuleAction::Block) => "block (when active)",
            RuleDefault::Parse(true) => "on",
            RuleDefault::Parse(false) => "off",
        }
    }
}

/// What a user-defined `[[guard.custom-rules]]` entry guards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CustomGuardTarget {
    /// Guard the command itself unconditionally when matched (e.g. `limactl delete`, `gh release delete`).
    #[default]
    Command,
    /// Extract non-flag path operands and guard only when targeting a tracked object or `[deny]` path.
    TrackedPath,
}

impl CustomGuardTarget {
    /// Parse from TOML string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "command" => Some(Self::Command),
            "tracked-path" => Some(Self::TrackedPath),
            _ => None,
        }
    }

    /// Canonical spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::TrackedPath => "tracked-path",
        }
    }
}

/// Default action on a `[[guard.custom-rules]]` entry before `[guard.rules]` overrides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CustomGuardAction {
    /// Inherit `[guard].mode` (`off -> ignore`, `warn -> warn`, `block -> block`).
    #[default]
    Inherit,
    /// Pass-through unless overridden in `[guard.rules]`.
    Ignore,
    /// Emit an advisory warning when `[guard].enabled = true`.
    Warn,
    /// Block execution when `[guard].enabled = true`.
    Block,
}

impl CustomGuardAction {
    /// Parse from TOML string.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "inherit" => Some(Self::Inherit),
            "ignore" | "off" => Some(Self::Ignore),
            "warn" => Some(Self::Warn),
            "block" => Some(Self::Block),
            _ => None,
        }
    }

    /// Canonical label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Ignore => "ignore",
            Self::Warn => "warn",
            Self::Block => "block",
        }
    }
}

/// One user-defined pre-tool guard rule from `[[guard.custom-rules]]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CustomGuardRule {
    /// Fixed user rule code (`UG001`..`UG999`).
    pub code: String,
    /// Unique kebab-case rule name (`[a-z0-9][a-z0-9-]{0,63}`).
    pub name: String,
    /// Full rule ID (`guard.custom.<name>`).
    pub id: String,
    /// Short key inside `[guard.rules]` (`custom.<name>`).
    pub config_key: String,
    /// Concise one-line description shown in `brot rule list`.
    pub summary: String,
    /// Required leading argv tokens (`argv[0]` also matches basename).
    pub argv_prefix: Vec<String>,
    /// If non-empty, at least one listed flag must be present in remaining args.
    pub require_any_flag: Vec<String>,
    /// If any listed flag is present in remaining args, the rule does not fire.
    pub exclude_any_flag: Vec<String>,
    /// Whether to guard the command unconditionally or only tracked/denied paths.
    pub target: CustomGuardTarget,
    /// For `TrackedPath`, whether to match descendants recursively.
    pub recursive: bool,
    /// Default action before `[guard.rules]` overrides.
    pub default_action: CustomGuardAction,
    /// Human-readable reason shown in block/warn messages.
    pub reason: String,
}

/// Where a `[[recognize.custom-rules]]` or `[[close.custom-rules]]` rule extracts its object locator from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CustomLocatorSource {
    /// Last non-flag positional argument after `argv-prefix`.
    LastArg,
    /// Zero-based positional argument index after `argv-prefix`.
    Arg(usize),
    /// Value of a named option (`--name <val>`, `--name=<val>`, or `-n <val>`).
    Flag(String),
    /// Single non-empty trimmed line emitted on unredirected command stdout.
    StdoutLine,
}

impl CustomLocatorSource {
    /// Parse from TOML string (`"last-arg"`, `"arg:<n>"`, `"flag:<opt>"`, `"stdout-line"`).
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        if s == "last-arg" {
            return Some(Self::LastArg);
        }
        if s == "stdout-line" {
            return Some(Self::StdoutLine);
        }
        if let Some(rest) = s.strip_prefix("arg:") {
            let idx = rest.parse::<usize>().ok()?;
            return (idx < 32).then_some(Self::Arg(idx));
        }
        if let Some(flag) = s.strip_prefix("flag:")
            && flag.starts_with('-')
            && flag.len() >= 2
            && flag.len() <= MAX_CUSTOM_TOKEN_BYTES
            && !flag.chars().any(char::is_whitespace)
        {
            return Some(Self::Flag(flag.to_owned()));
        }
        None
    }

    /// Canonical TOML spelling.
    #[must_use]
    pub fn as_toml_string(&self) -> String {
        match self {
            Self::LastArg => "last-arg".to_owned(),
            Self::Arg(n) => format!("arg:{n}"),
            Self::Flag(f) => format!("flag:{f}"),
            Self::StdoutLine => "stdout-line".to_owned(),
        }
    }
}

/// One user-defined post-tool capture or hint rule from `[[recognize.custom-rules]]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CustomCaptureRule {
    /// Fixed user rule code (`UC001`..`UC999`).
    pub code: String,
    /// Unique kebab-case rule name (`[a-z0-9][a-z0-9-]{0,63}`).
    pub name: String,
    /// Full rule ID (`capture.custom.<name>`).
    pub id: String,
    /// Short key inside `[recognize.rules]` (`custom.<name>`).
    pub config_key: String,
    /// Concise one-line description shown in `brot rule list`.
    pub summary: String,
    /// Required leading argv tokens (`argv[0]` also matches basename when `P101` is on).
    pub argv_prefix: Vec<String>,
    /// If non-empty, at least one listed flag must be present in remaining args.
    pub require_any_flag: Vec<String>,
    /// If any listed flag is present in remaining args, the rule does not fire.
    pub exclude_any_flag: Vec<String>,
    /// Default capture state (`hint`, `on`, or `off`) before `[recognize.rules]` overrides.
    pub default_action: CaptureRuleAction,
    /// Target `brot` object type (`file`, `directory`, `worktree`, `branch`, `pr`, `cloud`, `custom`).
    pub object_type: String,
    /// Optional subtype (required when `object_type == "custom"` and `action == "on"`).
    pub subtype: Option<String>,
    /// Locator extraction strategy (required when `action == "on"`).
    pub locator_from: Option<CustomLocatorSource>,
}

/// One user-defined post-tool auto-close rule from `[[close.custom-rules]]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CustomCloseRule {
    /// Fixed user rule code (`UX001`..`UX999`).
    pub code: String,
    /// Unique kebab-case rule name (`[a-z0-9][a-z0-9-]{0,63}`).
    pub name: String,
    /// Full rule ID (`close.custom.<name>`).
    pub id: String,
    /// Short key inside `[close.rules]` (`custom.<name>`).
    pub config_key: String,
    /// Concise one-line description shown in `brot rule list`.
    pub summary: String,
    /// Required leading argv tokens (`argv[0]` also matches basename).
    pub argv_prefix: Vec<String>,
    /// If non-empty, at least one listed flag must be present in remaining args.
    pub require_any_flag: Vec<String>,
    /// If any listed flag is present in remaining args, the rule does not fire.
    pub exclude_any_flag: Vec<String>,
    /// Default close state (`on` or `off`) before `[close.rules]` overrides.
    pub default_action: CloseRuleAction,
    /// Target `brot` object type (`file`, `directory`, `worktree`, `branch`, `pr`, `cloud`, `custom`).
    pub object_type: String,
    /// Optional subtype (for `object_type == "custom"`).
    pub subtype: Option<String>,
    /// Locator extraction strategy (`last-arg`, `arg:<n>`, `flag:<opt>`).
    pub locator_from: CustomLocatorSource,
    /// For `file`/`directory`, whether to close tracked descendants recursively.
    pub recursive: bool,
}

/// Validate a custom rule name (`[a-z0-9][a-z0-9-]{0,63}`, no trailing `-` or `--`).
#[must_use]
pub fn is_valid_custom_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return false;
    }
    if bytes[bytes.len() - 1] == b'-' {
        return false;
    }
    !name.contains("--")
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Validate a custom rule fixed code: `UG` + 3 digits for guards, `UC` + 3 digits for captures,
/// and `UX` + 3 digits for auto-close rules.
#[must_use]
pub fn is_valid_custom_code(family: RuleFamily, code: &str) -> bool {
    let prefix = match family {
        RuleFamily::Guard => "UG",
        RuleFamily::Capture => "UC",
        RuleFamily::Close => "UX",
        RuleFamily::Parse => return false,
    };
    let Some(rest) = code.strip_prefix(prefix) else {
        return false;
    };
    rest.len() == 3 && rest != "000" && rest.bytes().all(|b| b.is_ascii_digit())
}

/// Map a validated `brot` object type name to its static type key.
#[must_use]
pub fn static_object_type(raw: &str) -> Option<&'static str> {
    match raw {
        "file" => Some("file"),
        "directory" => Some("directory"),
        "worktree" => Some("worktree"),
        "branch" => Some("branch"),
        "pr" => Some("pr"),
        "cloud" => Some("cloud"),
        "custom" => Some("custom"),
        _ => None,
    }
}

/// Minimal built-in rule metadata returned by [`RuleCatalog`] during config resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuiltinRuleInfo {
    /// Short config key inside `[*.rules]` / `[recognize.parse]`.
    pub config_key: &'static str,
    /// Fixed display code (`C101`, `X201`, `G101`, `P101`).
    pub code: &'static str,
    /// Full rule ID (`guard.rm`, etc.).
    pub id: &'static str,
    /// Built-in default state for baseline calculations.
    pub default_state: RuleDefault,
}

/// Callback supplied by the integrations rule registry so `config.rs` validates
/// built-in rule keys, code aliases, and guard monotonicity without importing
/// `crate::rules` (ADR-0001 §3.2).
pub trait RuleCatalog {
    /// Look up a built-in rule in `family` by config key, fixed code, or full ID.
    fn find_by_family_key(&self, family: RuleFamily, key_or_code: &str) -> Option<BuiltinRuleInfo>;

    /// Whether `name` collides with a built-in rule in `family`.
    fn collides_with_builtin(&self, family: RuleFamily, name: &str) -> bool;
}

/// Empty [`RuleCatalog`] that recognizes no built-in rule keys (for engine-only
/// callers and tests that do not configure integration rule tables).
#[derive(Debug, Clone, Copy, Default)]
pub struct EmptyRuleCatalog;

impl RuleCatalog for EmptyRuleCatalog {
    fn find_by_family_key(
        &self,
        _family: RuleFamily,
        _key_or_code: &str,
    ) -> Option<BuiltinRuleInfo> {
        None
    }

    fn collides_with_builtin(&self, _family: RuleFamily, _name: &str) -> bool {
        false
    }
}
