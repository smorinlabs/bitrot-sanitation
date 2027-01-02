//! The P02 commands: `object`, `blocker`, `session` (design §12.1, §12.1a).

use std::path::PathBuf;

use bitrot_sanitation_core::BrotError;
use bitrot_sanitation_core::checks::CheckCategory;
use bitrot_sanitation_core::clean::RefusalKey;
use bitrot_sanitation_core::cloud::{CommandsUpdate, parse_argv, parse_timeout};
use bitrot_sanitation_core::config::{DeleteMode, Trigger};
use bitrot_sanitation_core::context::{Caller, SessionRef};
use bitrot_sanitation_core::model::{BlockerId, ConditionKind, Harness, ObjectId, Status};
use bitrot_sanitation_core::ports::LivenessPort;
use bitrot_sanitation_core::rules::{RuleFamily, RuleSource};
use bitrot_sanitation_core::service::{
    BlockerSpec, Checks, LinkKind, ListQuery, REFRESH_SKIPS_CHECKS, RegisterRequest, Scope,
    Services, SortBy,
};
use bitrot_sanitation_core::types::RawLocator;
use clap::{Args, Subcommand, ValueEnum};

use crate::render::Rendered;

fn object_id(s: &str) -> Result<ObjectId, String> {
    s.parse()
}

fn blocker_id(s: &str) -> Result<BlockerId, String> {
    s.parse()
}

/// Object types (FR-OBJ-1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TypeArg {
    /// A file.
    File,
    /// A directory.
    Directory,
    /// A git worktree.
    Worktree,
    /// A git branch.
    Branch,
    /// A pull request.
    Pr,
    /// A cloud resource.
    Cloud,
    /// Anything else, with --subtype.
    Custom,
}

impl TypeArg {
    fn key(self) -> &'static str {
        match self {
            TypeArg::File => "file",
            TypeArg::Directory => "directory",
            TypeArg::Worktree => "worktree",
            TypeArg::Branch => "branch",
            TypeArg::Pr => "pr",
            TypeArg::Cloud => "cloud",
            TypeArg::Custom => "custom",
        }
    }
}

/// The evaluation trigger a `blocker evaluate` run answers to (design §8.2).
/// `scheduled` is reserved and not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum TriggerArg {
    /// Run by hand (`evaluate.triggers` must include `on-demand`).
    #[default]
    OnDemand,
    /// The detached child a session-start hook starts (FR-STAT-6).
    SessionStart,
}

impl From<TriggerArg> for Trigger {
    fn from(t: TriggerArg) -> Self {
        match t {
            TriggerArg::OnDemand => Trigger::OnDemand,
            TriggerArg::SessionStart => Trigger::SessionStart,
        }
    }
}

/// Statuses `object list --status` filters on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum StatusArg {
    /// Registered and not blocked.
    Active,
    /// At least one open blocker.
    Blocked,
    /// Type checks passed.
    Ready,
    /// Being cleaned.
    Cleaning,
    /// In quarantine.
    Quarantined,
    /// Cleaned.
    Cleaned,
    /// Found missing.
    Gone,
    /// Pinned.
    Keep,
}

impl From<StatusArg> for Status {
    fn from(s: StatusArg) -> Self {
        match s {
            StatusArg::Active => Status::Active,
            StatusArg::Blocked => Status::Blocked,
            StatusArg::Ready => Status::Ready,
            StatusArg::Cleaning => Status::Cleaning,
            StatusArg::Quarantined => Status::Quarantined,
            StatusArg::Cleaned => Status::Cleaned,
            StatusArg::Gone => Status::Gone,
            StatusArg::Keep => Status::Keep,
        }
    }
}

/// Statuses a person may set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum UpdateStatus {
    /// Pin: never cleanable until updated.
    Keep,
    /// Unpin.
    Active,
}

/// `--sort-by`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum SortArg {
    /// By ID.
    #[default]
    Id,
    /// By status, then ID.
    Status,
    /// Most recently updated first.
    Updated,
}

/// Checked-blocker conditions (FR-OBJ-7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ConditionArg {
    /// PR <url> is merged or closed.
    PrMergedOrClosed,
    /// Path <p> no longer exists.
    PathAbsent,
    /// Branch <b> is merged into its base.
    BranchMerged,
    /// Object <id> is cleaned.
    ObjectCleaned,
    /// The cloud resource is gone.
    CloudGone,
}

impl From<ConditionArg> for ConditionKind {
    fn from(c: ConditionArg) -> Self {
        match c {
            ConditionArg::PrMergedOrClosed => ConditionKind::PrMergedOrClosed,
            ConditionArg::PathAbsent => ConditionKind::PathAbsent,
            ConditionArg::BranchMerged => ConditionKind::BranchMerged,
            ConditionArg::ObjectCleaned => ConditionKind::ObjectCleaned,
            ConditionArg::CloudGone => ConditionKind::CloudGone,
        }
    }
}

/// Top-level commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Inspect tracked objects, safety checks, and cleanup readiness (strictly read-only)
    Status(StatusArgs),
    /// Clean every provably safe object in scope under the configured safety bar and policy
    Sweep(SweepArgs),
    /// Watch process exits, session ends or unused paths and act once
    #[command(subcommand)]
    Watch(crate::watch::WatchCmd),
    /// Register, list, and inspect objects
    #[command(subcommand)]
    Object(ObjectCmd),
    /// Add, list, and resolve blockers
    #[command(subcommand)]
    Blocker(BlockerCmd),
    /// List and inspect sessions
    #[command(subcommand)]
    Session(SessionCmd),
    /// Inspect ownership, report completion, or claim targeted Git cleanup
    #[command(subcommand)]
    Handoff(crate::handoff::HandoffCmd),
    /// Initialize, export, import, and prune the database
    #[command(subcommand)]
    Db(DbCmd),
    /// List and purge quarantined items
    #[command(subcommand)]
    Quarantine(QuarantineCmd),
    /// Recompute statuses from the facts and report what is stale (`--fix` writes)
    Doctor(DoctorArgs),
    /// Verify unverified auto-closes, reconcile stale open objects, and report SLA status
    Reconcile(ReconcileArgs),
    /// Run explicit maintenance: reconcile tracked objects and purge expired quarantine items
    Maintain(MaintainArgs),
    /// Inspect and validate the effective configuration
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Inspect built-in auto-capture, guard, and parser rules
    #[command(subcommand)]
    Rule(RuleCmd),
    /// Inspect fixed, read-only safety checks enforced by status, sweep, and clean
    #[command(subcommand)]
    Check(CheckCmd),
    /// Read the built-in agent workflow guide and manage agent integration setup
    #[command(subcommand)]
    Skill(SkillCmd),
    /// Harness hook entry point (hidden; see `brot help hook`)
    #[command(hide = true, long_about = HOOK_ABOUT)]
    Hook(HookArgs),
}

/// Harness selector for `brot skill status|install|uninstall --harness`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SkillHarnessArg {
    /// Claude Code.
    #[value(name = "claude-code")]
    ClaudeCode,
    /// Codex.
    #[value(name = "codex")]
    Codex,
    /// Muse.
    #[value(name = "muse")]
    Muse,
    /// OpenCode.
    #[value(name = "opencode")]
    OpenCode,
    /// Antigravity (`agy`).
    #[value(name = "antigravity")]
    Antigravity,
    /// Borg One (`borg1`).
    #[value(name = "borg1")]
    Borg1,
    /// Pi (`@earendil-works/pi`).
    #[value(name = "pi")]
    Pi,
    /// DeepSeek Harness (`dsh`).
    #[value(name = "deepseek-harness")]
    DeepSeekHarness,
}

impl SkillHarnessArg {
    /// Convert into core [`Harness`].
    #[must_use]
    pub const fn into_harness(self) -> Harness {
        match self {
            Self::ClaudeCode => Harness::ClaudeCode,
            Self::Codex => Harness::Codex,
            Self::Muse => Harness::Muse,
            Self::OpenCode => Harness::OpenCode,
            Self::Antigravity => Harness::Antigravity,
            Self::Borg1 => Harness::Borg1,
            Self::Pi => Harness::Pi,
            Self::DeepSeekHarness => Harness::DeepSeekHarness,
        }
    }
}

/// Target layout selector for `brot skill generate --target`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum SkillAssetTargetArg {
    /// Companion `bitrot-sanitation-skill/plugins/brot/` layout.
    #[default]
    Plugin,
    /// Direct CLI installation templates.
    Cli,
    /// Canonical `"v": 2` thin-shim starter templates for in-process harnesses.
    #[value(name = "adapter-templates")]
    AdapterTemplates,
}

impl SkillAssetTargetArg {
    /// Convert into core [`bitrot_sanitation_core::skill::AssetTarget`].
    #[must_use]
    pub const fn into_target(self) -> bitrot_sanitation_core::skill::AssetTarget {
        match self {
            Self::Plugin => bitrot_sanitation_core::skill::AssetTarget::Plugin,
            Self::Cli => bitrot_sanitation_core::skill::AssetTarget::Cli,
            Self::AdapterTemplates => bitrot_sanitation_core::skill::AssetTarget::AdapterTemplates,
        }
    }
}

/// Asset category selector for `brot skill generate --group`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SkillAssetGroupArg {
    /// Layer 0 thin `SKILL.md` stub.
    Skill,
    /// Deterministic capability contract (`compat.toml`).
    Compat,
    /// Declarative hook JSON and TOML files.
    Hooks,
    /// In-process JS/TS harness adapter files and templates.
    Adapters,
}

impl SkillAssetGroupArg {
    /// Convert into core [`bitrot_sanitation_core::skill::AssetGroup`].
    #[must_use]
    pub const fn into_group(self) -> bitrot_sanitation_core::skill::AssetGroup {
        match self {
            Self::Skill => bitrot_sanitation_core::skill::AssetGroup::Skill,
            Self::Compat => bitrot_sanitation_core::skill::AssetGroup::Compat,
            Self::Hooks => bitrot_sanitation_core::skill::AssetGroup::Hooks,
            Self::Adapters => bitrot_sanitation_core::skill::AssetGroup::Adapters,
        }
    }
}

/// `brot skill …`: built-in progressive-disclosure agent guide and plugin-aware
/// harness setup.
#[derive(Debug, Subcommand)]
pub enum SkillCmd {
    /// Print the pure static agent workflow overview or one focused topic module
    #[command(
        after_help = "Examples:\n  brot skill view -o table\n  brot skill view cleanup -o table\n  brot skill view -o json"
    )]
    View {
        /// Topic slug to view (see `brot skill list`); omit for the Layer 1 overview
        #[arg(value_name = "TOPIC", conflicts_with = "all")]
        topic: Option<String>,
        /// Print the overview followed by every topic module in canonical order
        #[arg(long)]
        all: bool,
        /// Compatibility no-op: `brot skill view` is always pure static (use `brot session current -o json` for live state)
        #[arg(long = "static")]
        static_only: bool,
    },
    /// List every available progressive-disclosure topic in canonical order
    #[command(
        visible_alias = "ls",
        after_help = "Examples:\n  brot skill list\n  brot skill list -o name"
    )]
    List,
    /// Report per-harness skill and hook installation status (plugin vs. direct)
    #[command(
        after_help = "Examples:\n  brot skill status\n  brot skill status --project -o json\n  brot skill status --harness claude-code --harness codex"
    )]
    Status {
        /// Limit to one or more harnesses (repeatable)
        #[arg(long, value_enum)]
        harness: Vec<SkillHarnessArg>,
        /// Inspect the current repository workspace instead of your account
        #[arg(long)]
        project: bool,
    },
    /// Install the thin skill stub and clean direct hooks where no brot plugin is installed
    #[command(
        after_help = "Examples:\n  brot skill install --dry-run\n  brot skill install --print --harness claude-code\n  brot skill install --harness opencode\n  brot skill install --project --skill-only"
    )]
    Install {
        /// Limit to one or more harnesses (repeatable; default: detected harnesses)
        #[arg(long, value_enum)]
        harness: Vec<SkillHarnessArg>,
        /// Install into the current repository workspace instead of your account
        #[arg(long)]
        project: bool,
        /// Install thin SKILL.md stubs only; do not write hooks
        #[arg(long)]
        skill_only: bool,
        /// Print the canonical skill stub and hook configuration to stdout without writing any files
        #[arg(long, conflicts_with_all = ["dry_run", "force", "yes"])]
        print: bool,
        /// Show planned changes without writing any files
        #[arg(long)]
        dry_run: bool,
        /// Replace an existing foreign SKILL.md or foreign hook file not owned by brot
        #[arg(short = 'f', long)]
        force: bool,
        /// Confirm replacing foreign files without prompting
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Remove direct brot skill stubs and hook entries (leaves plugins and foreign files untouched)
    #[command(
        after_help = "Examples:\n  brot skill uninstall --dry-run\n  brot skill uninstall --harness codex --yes\n  brot skill uninstall --project --yes"
    )]
    Uninstall {
        /// Limit to one or more harnesses (repeatable; default: all managed harnesses)
        #[arg(long, value_enum)]
        harness: Vec<SkillHarnessArg>,
        /// Remove from the current repository workspace instead of your account
        #[arg(long)]
        project: bool,
        /// Remove thin SKILL.md stubs only; leave hooks untouched
        #[arg(long)]
        skill_only: bool,
        /// Show planned removals without modifying any files
        #[arg(long)]
        dry_run: bool,
        /// Confirm removal without prompting (required with --no-input when removing items)
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Negotiate required and optional capability tokens deterministically (no semver upper-cap)
    #[command(
        after_help = "Examples:\n  brot skill compat -o json\n  brot skill compat --require guide-v1 --require hook-v1 -o json\n  brot skill compat --require guide-v1 --optional hook-v2"
    )]
    Compat {
        /// Required capability token (repeatable; defaults to guide-v1, hook-v1)
        #[arg(long = "require", value_name = "CAP")]
        require: Vec<String>,
        /// Optional capability token (repeatable; defaults to hook-v2)
        #[arg(long = "optional", value_name = "CAP")]
        optional: Vec<String>,
    },
    /// Generate canonical SKILL.md stub, compat.toml, hook JSON/TOML, and adapter templates one-way
    #[command(
        after_help = "Examples:\n  brot skill generate -o json\n  brot skill generate --out ./plugins/brot\n  brot skill generate --out ./plugins/brot --check\n  brot skill generate --target adapter-templates -o table"
    )]
    Generate {
        /// Target bundle layout (`plugin`, `cli`, or `adapter-templates`)
        #[arg(long, value_enum, default_value_t = SkillAssetTargetArg::Plugin)]
        target: SkillAssetTargetArg,
        /// Restrict to one or more asset groups (`skill`, `compat`, `hooks`, `adapters`; repeatable)
        #[arg(long, value_enum)]
        group: Vec<SkillAssetGroupArg>,
        /// Restrict harness-specific assets to one or more harnesses (repeatable)
        #[arg(long, value_enum)]
        harness: Vec<SkillHarnessArg>,
        /// Write generated assets one-way under this directory (omit to print read-only to stdout)
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
        /// Check `--out` for missing or drifted generated files without writing (exits 5 on drift)
        #[arg(long, requires = "out")]
        check: bool,
    },
}

/// `brot config …` (design §12.1, §13; R5.7, R5.8).
#[derive(Debug, Subcommand)]
pub enum ConfigCmd {
    /// Show the effective merged configuration, cleanup policy, and safety defaults
    View {
        /// Show which layer and file supplied each setting
        #[arg(long)]
        show_origin: bool,
    },
    /// Validate configuration files and layer safety rules
    Validate,
}

/// Filter by rule family (`brot rule list --family`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RuleFamilyArg {
    /// Post-tool auto-capture rules (`[recognize.rules]`).
    Capture,
    /// Post-tool non-blocking auto-close capture rules (`[close.rules]`).
    Close,
    /// Pre-tool raw-delete guard rules (`[guard.rules]`).
    Guard,
    /// Shell-command normalization options (`[recognize.parse]`).
    Parse,
}

impl RuleFamilyArg {
    /// Convert into core [`RuleFamily`].
    #[must_use]
    pub const fn into_family(self) -> RuleFamily {
        match self {
            RuleFamilyArg::Capture => RuleFamily::Capture,
            RuleFamilyArg::Close => RuleFamily::Close,
            RuleFamilyArg::Guard => RuleFamily::Guard,
            RuleFamilyArg::Parse => RuleFamily::Parse,
        }
    }
}

/// Filter by rule source (`brot rule list --source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RuleSourceArg {
    /// Compiled-in central registry rules.
    Builtin,
    /// User-defined rules from `[[guard.custom-rules]]` / `[[recognize.custom-rules]]`.
    Custom,
}

impl RuleSourceArg {
    /// Convert into core [`RuleSource`].
    #[must_use]
    pub const fn into_source(self) -> RuleSource {
        match self {
            RuleSourceArg::Builtin => RuleSource::Builtin,
            RuleSourceArg::Custom => RuleSource::Custom,
        }
    }
}

/// Filter by harness (`brot rule list --harness`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RuleHarnessArg {
    /// Claude Code.
    ClaudeCode,
    /// Codex.
    Codex,
    /// Muse.
    Muse,
    /// OpenCode.
    OpenCode,
    /// Antigravity (`agy`).
    Antigravity,
    /// Borg One (`borg1`).
    Borg1,
    /// Pi (`@earendil-works/pi`).
    Pi,
    /// DeepSeek Harness (`dsh`).
    #[value(name = "deepseek-harness")]
    DeepSeekHarness,
}

impl RuleHarnessArg {
    /// Convert into core [`Harness`].
    #[must_use]
    pub const fn into_harness(self) -> Harness {
        match self {
            RuleHarnessArg::ClaudeCode => Harness::ClaudeCode,
            RuleHarnessArg::Codex => Harness::Codex,
            RuleHarnessArg::Muse => Harness::Muse,
            RuleHarnessArg::OpenCode => Harness::OpenCode,
            RuleHarnessArg::Antigravity => Harness::Antigravity,
            RuleHarnessArg::Borg1 => Harness::Borg1,
            RuleHarnessArg::Pi => Harness::Pi,
            RuleHarnessArg::DeepSeekHarness => Harness::DeepSeekHarness,
        }
    }
}

/// Phase selector for `brot rule explain --phase`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum RulePhaseArg {
    /// Auto-capture (`PostToolUse`) rules only.
    Capture,
    /// Auto-close capture (`PostToolUse`) rules only.
    Close,
    /// Pre-tool guard (`PreToolUse`) rules only.
    Guard,
    /// Capture and guard rules (legacy alias; prefer `all` to include close).
    Both,
    /// All phases: capture, close, and guard rules.
    #[default]
    All,
}

impl RulePhaseArg {
    /// Canonical lowercase label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            RulePhaseArg::Capture => "capture",
            RulePhaseArg::Close => "close",
            RulePhaseArg::Guard => "guard",
            RulePhaseArg::Both => "both",
            RulePhaseArg::All => "all",
        }
    }
}

/// `brot rule …`: inspect built-in hook rules and explain how a shell command matches.
#[derive(Debug, Subcommand)]
pub enum RuleCmd {
    /// List every built-in and user-defined capture, close, guard, and parse rule with its effective state
    List {
        /// Restrict to one rule family (`capture`, `close`, `guard`, or `parse`)
        #[arg(long, value_enum)]
        family: Option<RuleFamilyArg>,
        /// Restrict to built-in or user-defined custom rules (`builtin` or `custom`)
        #[arg(long, value_enum)]
        source: Option<RuleSourceArg>,
        /// Restrict to rules supported on a specific harness
        #[arg(long, value_enum)]
        harness: Option<RuleHarnessArg>,
        /// Restrict to rules with a specific effective state (`on`, `hint`, `off`, `block`, `warn`, `ignore`)
        #[arg(long)]
        state: Option<String>,
        /// Show which config layer and file supplied each rule's effective state
        #[arg(long)]
        show_origin: bool,
    },
    /// Show full description, matching criteria, examples, and harness support for one rule
    View {
        /// Fixed code (e.g. `G104`, `X202`, `UG101`), full ID (`close.gh-pr-merge`), or unique short key (`gh-pr-merge`)
        id: String,
    },
    /// Show which capture, close, and guard rules match a shell command under the active configuration
    Explain {
        /// Shell command string to evaluate
        command: String,
        /// Working directory for resolving relative paths (defaults to current directory)
        #[arg(long)]
        cwd: Option<PathBuf>,
        /// Limit evaluation to `capture`, `close`, `guard`, `both`, or `all`
        #[arg(long, value_enum, default_value_t = RulePhaseArg::All)]
        phase: RulePhaseArg,
    },
}

/// Check category filter for `brot check list --category`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CheckCategoryArg {
    /// Local and remote Git checks (`K1xx`).
    Git,
    /// GitHub pull-request and branch-protection checks (`K2xx`).
    Github,
    /// Filesystem, ignored-file, symlink, deny-list, and cwd checks (`K3xx`).
    Fs,
    /// Session ownership, provenance, blocker, and sweep-gate checks (`K4xx`).
    Session,
}

impl CheckCategoryArg {
    /// Convert into core [`CheckCategory`].
    #[must_use]
    pub const fn into_category(self) -> CheckCategory {
        match self {
            Self::Git => CheckCategory::Git,
            Self::Github => CheckCategory::Github,
            Self::Fs => CheckCategory::Fs,
            Self::Session => CheckCategory::Session,
        }
    }
}

/// Object type filter for `brot check list --type` (including `remote-branch`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CheckTypeArg {
    /// Local file.
    File,
    /// Local directory.
    Directory,
    /// Linked Git worktree.
    Worktree,
    /// Local Git branch.
    Branch,
    /// Remote Git branch.
    #[value(name = "remote-branch")]
    RemoteBranch,
    /// GitHub pull request.
    Pr,
    /// Cloud resource.
    Cloud,
    /// Custom resource.
    Custom,
}

impl CheckTypeArg {
    /// Canonical type string matching [`bitrot_sanitation_core::checks::CheckSpec::applies_to`].
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
            Self::Worktree => "worktree",
            Self::Branch => "branch",
            Self::RemoteBranch => "remote-branch",
            Self::Pr => "pr",
            Self::Cloud => "cloud",
            Self::Custom => "custom",
        }
    }
}

/// `brot check …`: read-only fixed safety check registry (`K101`–`K405`).
#[derive(Debug, Subcommand)]
pub enum CheckCmd {
    /// List every fixed safety check (non-configurable)
    #[command(
        visible_alias = "ls",
        after_help = "Examples:\n  brot check list\n  brot check list --category github\n  brot check list --type remote-branch -o json"
    )]
    List {
        /// Filter by check category (`git`, `github`, `fs`, `session`)
        #[arg(long, value_enum)]
        category: Option<CheckCategoryArg>,
        /// Filter by object type (`file`, `directory`, `worktree`, `branch`, `remote-branch`, `pr`, `cloud`, `custom`)
        #[arg(long = "type", value_enum)]
        type_: Option<CheckTypeArg>,
    },
    /// Show full four-state semantics and refusal mapping for one fixed safety check
    #[command(
        after_help = "Examples:\n  brot check view K101\n  brot check view github.no-open-pr\n  brot check view K301 --json"
    )]
    View {
        /// Fixed code (e.g. `K101`) or descriptive slug (e.g. `git.worktree-clean`)
        id: String,
    },
}

const HOOK_ABOUT: &str = "Harness hook entry point (design §10). A harness plugin runs \
`brot hook <HARNESS> <EVENT>` with the event's JSON payload (at most 1 MiB) on stdin. \
`hook` must be the first argument.

The hook never prompts and never writes to stderr. It prints to stdout only what the \
harness expects for that event, and it always exits 0: a malformed payload, an unknown \
event, a locked or outdated database, or a crash is appended to $XDG_STATE_HOME/brot/hook.log \
instead. It never creates or migrates the database. Unknown event names, such as \
user-prompt-submit, are accepted and ignored.

Events: claude-code, codex, muse: session-start, session-end, pre-tool, post-tool-use, \
post-tool-use-failure, subagent-start, subagent-stop, post-compact. opencode: \
session-created, session-forked, execution-ended, session-deleted, pre-tool, tool-after, \
post-compact. antigravity: session-start, pre-tool, post-tool-use, stop. borg1: \
session-start, session-end, pre-tool, post-tool-use, post-tool-use-failure. pi: \
session-start, session-end, pre-tool, post-tool-use, post-compact. deepseek-harness: \
session-start, session-end, pre-tool, tool-after, subagent-start, subagent-stop, post-compact.";

/// `brot hook` arguments. Free strings: an unknown harness or event is
/// handled fail-open by the facade, never rejected by the parser.
#[derive(Debug, Args)]
pub struct HookArgs {
    /// claude-code, codex, muse, opencode, antigravity, borg1, pi, or deepseek-harness
    pub harness: String,
    /// The harness event, for example session-start
    pub event: String,
}

/// `brot status` arguments (P36; 100% strictly read-only).
#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  brot status\n  brot status --details\n  brot status --explain obj_14\n  brot status --offline --json\n  brot status --all"
)]
pub struct StatusArgs {
    /// Inspect tracked objects for this Git repository (defaults to cwd for humans)
    #[arg(long, value_name = "PATH", conflicts_with = "all")]
    pub repo: Option<PathBuf>,
    /// Inspect tracked objects across all repositories on this machine
    #[arg(long, conflicts_with = "repo")]
    pub all: bool,
    /// Make zero network calls (marks network-dependent checks unknown / fail-closed)
    #[arg(long)]
    pub offline: bool,
    /// Read GitHub PR state when online, but mark live remote-branch deletions skipped
    #[arg(long)]
    pub local_only: bool,
    /// Expand every individual safety check (K101–K405) for each object
    #[arg(long)]
    pub details: bool,
    /// Focus on one object (obj_<n>) with its full safety check breakdown and evidence
    #[arg(long, value_name = "ID", value_parser = object_id)]
    pub explain: Option<ObjectId>,
}

/// `brot sweep` arguments (P36; never accepts `--force`, `--override`, or `--force-agent`).
#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  brot sweep --dry-run\n  brot sweep\n  brot sweep --fetch\n  brot sweep --local-only --yes\n  brot sweep --all"
)]
pub struct SweepArgs {
    /// Sweep tracked objects for this Git repository (defaults to cwd for humans)
    #[arg(long, value_name = "PATH", conflicts_with = "all")]
    pub repo: Option<PathBuf>,
    /// Sweep across all repositories on this machine (requires confirmation at a TTY unless --yes)
    #[arg(long, conflicts_with = "repo")]
    pub all: bool,
    /// Preview what sweep would do without modifying storage, disk, or remotes (strictly read-only)
    #[arg(long)]
    pub dry_run: bool,
    /// Make zero network calls (marks network-dependent checks unknown / fail-closed)
    #[arg(long, conflicts_with = "fetch")]
    pub offline: bool,
    /// Read GitHub PR state when online, but skip live remote-branch deletions
    #[arg(long, conflicts_with = "fetch")]
    pub local_only: bool,
    /// Run a single non-interactive `git fetch --no-prune` (refs/remotes/* only) before evaluating
    #[arg(long, conflicts_with_all = ["offline", "local_only"])]
    pub fetch: bool,
    /// Skip interactive confirmation prompts when allowed by `[clean] policy`
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// Require the live sweep plan fingerprint to match this value from `--dry-run` (refuses BROT509 on drift)
    #[arg(long, value_name = "FINGERPRINT")]
    pub expect_plan: Option<String>,
    /// Stop immediately on the first mid-execution git/filesystem error
    #[arg(long)]
    pub fail_fast: bool,
    /// Expand every individual safety check (K101–K405) for each object
    #[arg(long)]
    pub details: bool,
}

/// `brot doctor` arguments (design §12.1a; FR-STAT-3, 9, 10).
#[derive(Debug, Args)]
pub struct DoctorArgs {
    /// Write the corrections (and migrate a schema that is behind)
    #[arg(long)]
    pub fix: bool,
    /// Also list unregistered worktrees and branches near registered objects
    #[arg(long)]
    pub discover: bool,
    /// Only this object (obj_<n>)
    #[arg(long, value_name = "ID", value_parser = object_id, conflicts_with = "all")]
    pub object: Option<ObjectId>,
    /// Only these types (repeatable)
    #[arg(long = "type", value_enum)]
    pub type_: Vec<TypeArg>,
    /// Every object on the machine (network calls for every checked blocker)
    #[arg(long)]
    pub all: bool,
    /// End a claim or held item normal recovery reports and cannot end
    #[arg(long, value_name = "ID", value_parser = object_id, requires = "fix", requires = "reason")]
    pub assume_lost: Option<ObjectId>,
    /// Why the item is lost (required with --assume-lost)
    #[arg(long, value_name = "TEXT", requires = "assume_lost")]
    pub reason: Option<String>,
}

/// `brot reconcile` arguments.
#[derive(Debug, Args)]
pub struct ReconcileArgs {
    /// Compute and print the reconcile report without writing changes
    #[arg(long)]
    pub dry_run: bool,
    /// Check local filesystem and git state only (skip forge/remote network probes)
    #[arg(long, conflicts_with = "network")]
    pub local_only: bool,
    /// Enable forge and remote-branch network probes regardless of `[reconcile] network`
    #[arg(long, conflicts_with = "local_only")]
    pub network: bool,
    /// Run Pass 1 only (verify unverified hook auto-closes)
    #[arg(long, conflicts_with = "open_only")]
    pub verify_only: bool,
    /// Run Pass 2 only (reconcile stale open objects)
    #[arg(long, conflicts_with = "verify_only")]
    pub open_only: bool,
    /// Reconcile every object on the machine, not just the calling session's
    #[arg(long)]
    pub all: bool,
    /// Restrict open-object reconciliation and SLA listing to objects at least this old (e.g. `14d`, `30d`)
    #[arg(long, value_name = "DURATION")]
    pub older_than: Option<String>,
    /// List only outstanding objects that exceed their effective SLA
    #[arg(long)]
    pub past_sla: bool,
    /// Internal: detached background child mode (applies cadence intervals and throttle stamps)
    #[arg(long, hide = true)]
    pub background: bool,
}

/// `brot maintain` arguments (`Q5.A`).
#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  brot maintain --dry-run\n  brot maintain --yes\n  brot maintain --local-only --yes\n  brot maintain --skip-reconcile --older-than 7d --yes"
)]
pub struct MaintainArgs {
    /// Preview what maintain would reconcile and purge without writing anything (strictly read-only)
    #[arg(long)]
    pub dry_run: bool,
    /// Consent to purge expired or over-cap quarantine items without prompting
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// Check local filesystem and git state only during reconcile (skip forge/remote network probes)
    #[arg(long, conflicts_with = "network")]
    pub local_only: bool,
    /// Enable forge and remote-branch network probes during reconcile regardless of `[reconcile] network`
    #[arg(long, conflicts_with = "local_only")]
    pub network: bool,
    /// Skip the reconcile phase and run quarantine purge only
    #[arg(long, conflicts_with = "skip_purge")]
    pub skip_reconcile: bool,
    /// Skip the quarantine purge phase and run reconcile only
    #[arg(long, conflicts_with = "skip_reconcile")]
    pub skip_purge: bool,
    /// Override quarantine retention window for purge (default: `delete.quarantine-retention`)
    #[arg(long, value_name = "DURATION")]
    pub older_than: Option<String>,
}

impl TypeArg {
    /// The stored type key.
    #[must_use]
    pub fn type_key(self) -> &'static str {
        self.key()
    }
}

/// `brot object …`.
#[derive(Debug, Subcommand)]
pub enum ObjectCmd {
    /// Register an object, or add a registration to an existing one (idempotent)
    Register(Box<RegisterArgs>),
    /// List outstanding objects in scope
    List(ListArgs),
    /// Show one object: registrations, trust, blockers, links, notes, history
    View {
        /// Object ID (obj_<n>)
        #[arg(value_parser = object_id)]
        id: ObjectId,
    },
    /// Change an object's fields; `--status keep` pins it
    Update(UpdateArgs),
    /// Append a note
    Note {
        /// Object ID (obj_<n>)
        #[arg(value_parser = object_id)]
        id: ObjectId,
        /// Note text
        #[arg(long)]
        text: String,
    },
    /// Record that this object depends on another
    Link {
        /// Object ID (obj_<n>)
        #[arg(value_parser = object_id)]
        id: ObjectId,
        /// The object it depends on
        #[arg(long, value_name = "ID", value_parser = object_id)]
        depends_on: ObjectId,
    },
    /// Clear needs-validation
    Validate {
        /// Object IDs (obj_<n>), validated atomically in order
        #[arg(required = true, value_parser = object_id)]
        ids: Vec<ObjectId>,
        /// Also pin the object (status keep)
        #[arg(long)]
        keep: bool,
    },
    /// Record a clean done outside brot, verifying it where possible
    MarkCleaned {
        /// Object ID (obj_<n>)
        #[arg(value_parser = object_id)]
        id: ObjectId,
        /// Note to record with it
        #[arg(long)]
        note: Option<String>,
    },
    /// Take an object on as the calling session; clears orphaned
    Adopt {
        /// Object ID (obj_<n>)
        #[arg(value_parser = object_id)]
        id: ObjectId,
    },
    /// Clean objects safely: check, plan, confirm, then delete or quarantine
    #[command(
        after_help = "Examples:\n  brot object clean obj_12 --dry-run\n  brot object clean obj_12 --details\n  brot object clean obj_12 --dry-run -o json\n  brot object clean obj_12 obj_13 --dry-run\n\nAt a human table prompt, enter d to inspect the same plan. Enter y or yes to approve. The default is No."
    )]
    Clean(CleanArgs),
    /// Move a quarantined object back to where it was
    Restore {
        /// Object ID (obj_<n>)
        #[arg(value_parser = object_id)]
        id: ObjectId,
    },
}

/// Delete modes (design §9.5; FR-DEL-10, P23).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ModeArg {
    /// Move a local file or directory into the quarantine area
    Quarantine,
    /// Move a local file or directory to the Trash (macOS)
    Trash,
    /// Delete outright (files/dirs after verified capture; worktrees/branches without backup)
    Hard,
    /// Archive a linked worktree (HEAD backup ref, patches, untracked files except ignored ones) before removing it
    Archive,
    /// Delete a local branch, remote branch, or linked worktree while retaining a `refs/brot/backup/<id>/<n>` ref for restore
    BackupRef,
    /// Print the leased push command for a remote branch without running it
    Print,
    /// Close an open PR without deleting its remote head branch
    Close,
}

impl From<ModeArg> for DeleteMode {
    fn from(m: ModeArg) -> Self {
        match m {
            ModeArg::Quarantine => DeleteMode::Quarantine,
            ModeArg::Trash => DeleteMode::Trash,
            ModeArg::Hard => DeleteMode::Hard,
            ModeArg::Archive => DeleteMode::Archive,
            ModeArg::BackupRef => DeleteMode::BackupRef,
            ModeArg::Print => DeleteMode::Print,
            ModeArg::Close => DeleteMode::Close,
        }
    }
}

fn refusal_key(s: &str) -> Result<RefusalKey, String> {
    s.parse()
}

/// `brot object clean` arguments (design §9, §12.1a).
#[derive(Debug, Args)]
pub struct CleanArgs {
    /// Archive one live local Git object with verified recovery. Preview first and execute with --yes --expect-plan
    #[arg(long)]
    pub preserve_local: bool,
    /// Authorize one agent session for this exact local archive for 15 minutes
    #[arg(
        long,
        requires = "preserve_local",
        value_name = "SESSION",
        conflicts_with = "revoke_delegation"
    )]
    pub delegate_to: Option<String>,
    /// Revoke the local archive authorization for this object
    #[arg(long, requires = "preserve_local")]
    pub revoke_delegation: bool,
    /// Object IDs (obj_<n>), cleaned one after another
    #[arg(required = true, value_parser = object_id)]
    pub ids: Vec<ObjectId>,
    /// Delete mode per type: quarantine|trash|hard (files/dirs), archive|backup-ref|hard (worktrees), backup-ref|hard (local branches), backup-ref|print|hard (remote branches), close (PRs)
    #[arg(long, value_enum)]
    pub mode: Option<ModeArg>,
    /// Print the plan and every refusal; change nothing
    #[arg(long)]
    pub dry_run: bool,
    /// Show the full plan at confirmation and with results. Does not imply --dry-run
    #[arg(long)]
    pub details: bool,
    /// Disable terminal colors in clean results
    #[arg(long)]
    pub plain: bool,
    /// Override named brot checks at a terminal. Does not grant consent
    #[arg(short = 'f', long, conflicts_with = "force_agent")]
    pub force: bool,
    /// Override named brot checks as an agent (needs --reason)
    #[arg(long)]
    pub force_agent: bool,
    /// A refusal key to override, for example BROT504:dirty-tree (repeatable)
    #[arg(long = "override", value_name = "KEY", value_parser = refusal_key)]
    pub overrides: Vec<RefusalKey>,
    /// Why the checks are overridden (required with --force-agent)
    #[arg(long, value_name = "TEXT")]
    pub reason: Option<String>,
    /// Consent without a prompt
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// Require the live plan fingerprint to match this value from `--dry-run` (refuses BROT509 on drift)
    #[arg(long, value_name = "FINGERPRINT")]
    pub expect_plan: Option<String>,
    /// Stop at the first object that fails
    #[arg(long)]
    pub fail_fast: bool,
}

/// `brot quarantine …` (design §9.5).
#[derive(Debug, Subcommand)]
pub enum QuarantineCmd {
    /// List held quarantined items and held Git backup refs
    List,
    /// Delete held items and Git backup refs past the retention window, or the named objects' items now
    Purge {
        /// Only items and backup refs held longer than this (default: delete.quarantine-retention)
        #[arg(long, value_name = "DURATION")]
        older_than: Option<String>,
        /// List what would be purged; delete nothing
        #[arg(long)]
        dry_run: bool,
        /// Consent to delete
        #[arg(short = 'y', long)]
        yes: bool,
        /// Purge these objects' held items and backup refs now, whatever their age
        #[arg(value_parser = object_id)]
        ids: Vec<ObjectId>,
    },
}

/// `brot object update` arguments.
#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("change").required(true).multiple(true)
    .args(["status", "delete_command", "check_command", "check_timeout"])))]
pub struct UpdateArgs {
    /// Object ID (obj_<n>)
    #[arg(value_parser = object_id)]
    pub id: ObjectId,
    /// New status
    #[arg(long, value_enum, conflicts_with_all = ["delete_command", "check_command", "check_timeout"])]
    pub status: Option<UpdateStatus>,
    #[command(flatten)]
    pub commands: CommandArgs,
}

/// The cloud command flags of `object register` and `object update`
/// (design §11, §12.1a).
#[derive(Debug, Args)]
pub struct CommandArgs {
    /// Cloud only: the command that deletes it, as a JSON array of strings;
    /// `object clean` prints it and never runs it. It must not contain a
    /// credential: it is stored and shown in full
    #[arg(long, value_name = "JSON")]
    pub delete_command: Option<String>,
    /// Cloud only, human only: a command that checks it, as a JSON array of
    /// strings whose program is an absolute path, run without a shell; exit 0
    /// means it exists, 1 that it is gone (wrap the provider tool in a script
    /// that exits 1 only when the resource is confirmed absent: most tools
    /// also exit 1 for an expired login). It must not contain a credential:
    /// it and its output are stored and shown in full
    #[arg(long, value_name = "JSON")]
    pub check_command: Option<String>,
    /// Human only: kill the check command after this long (default 30s,
    /// at most 10m)
    #[arg(long, value_name = "DURATION")]
    pub check_timeout: Option<String>,
}

impl CommandArgs {
    fn update(&self) -> Result<CommandsUpdate, BrotError> {
        Ok(CommandsUpdate {
            delete_command: self
                .delete_command
                .as_deref()
                .map(|t| parse_argv("--delete-command", t))
                .transpose()?,
            check_command: self
                .check_command
                .as_deref()
                .map(|t| parse_argv("--check-command", t))
                .transpose()?,
            check_timeout_ms: self
                .check_timeout
                .as_deref()
                .map(parse_timeout)
                .transpose()?,
        })
    }
}

/// The cloud locator flags (FR-CLOUD-1), in place of the positional
/// locator.
#[derive(Debug, Args)]
pub struct CloudArgs {
    /// Cloud only: the provider, for example gcp (with --account, --region,
    /// --resource-type and --resource-id, in place of LOCATOR)
    #[arg(long, value_name = "NAME", conflicts_with = "locator",
          requires_all = ["account", "region", "resource_type", "resource_id"])]
    pub provider: Option<String>,
    /// Cloud only: the account or project
    #[arg(long, value_name = "ID", requires = "provider")]
    pub account: Option<String>,
    /// Cloud only: the region (or `global`)
    #[arg(long, value_name = "REGION", requires = "provider")]
    pub region: Option<String>,
    /// Cloud only: the resource type, for example run.service
    #[arg(long, value_name = "TYPE", requires = "provider")]
    pub resource_type: Option<String>,
    /// Cloud only: the resource ID (may contain `/`)
    #[arg(long, value_name = "ID", requires = "provider")]
    pub resource_id: Option<String>,
}

impl CloudArgs {
    /// The `provider/account/region/resource-type/resource-id` locator the
    /// flags spell, or `None` without `--provider`.
    fn locator(&self) -> Result<Option<String>, BrotError> {
        let Some(provider) = &self.provider else {
            return Ok(None);
        };
        let parts = [
            ("--provider", Some(provider)),
            ("--account", self.account.as_ref()),
            ("--region", self.region.as_ref()),
            ("--resource-type", self.resource_type.as_ref()),
        ];
        let mut out = Vec::new();
        for (flag, value) in parts {
            let v = value.map(String::as_str).unwrap_or_default();
            if v.contains('/') {
                return Err(BrotError::new(
                    bitrot_sanitation_core::ErrorCode::Usage,
                    format!("{flag} '{v}' may not contain '/'"),
                ));
            }
            out.push(v);
        }
        out.push(self.resource_id.as_deref().unwrap_or_default());
        Ok(Some(out.join("/")))
    }
}

/// `brot object register` arguments.
#[derive(Debug, Args)]
pub struct RegisterArgs {
    /// Path, branch name, PR URL, cloud locator
    /// (provider/account/region/resource-type/resource-id), or custom string
    #[arg(required_unless_present = "provider")]
    pub locator: Option<String>,
    #[command(flatten)]
    pub cloud: CloudArgs,
    #[command(flatten)]
    pub commands: CommandArgs,
    /// Object type
    #[arg(long = "type", value_enum)]
    pub type_: TypeArg,
    /// Subtype (custom only)
    #[arg(long)]
    pub subtype: Option<String>,
    /// Repository (branch only; default: the current directory)
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,
    /// Remote name (remote branch only)
    #[arg(long, value_name = "NAME")]
    pub remote: Option<String>,
    /// Append a note in the same action
    #[arg(long)]
    pub note: Option<String>,
    /// Blocked until this PR is merged or closed (repeatable)
    #[arg(long, value_name = "URL")]
    pub blocked_by_pr: Vec<String>,
    /// Blocked until this path no longer exists (repeatable)
    #[arg(long, value_name = "PATH")]
    pub blocked_by_path: Vec<String>,
    /// Blocked until this object is cleaned (repeatable)
    #[arg(long, value_name = "ID")]
    pub blocked_by_object: Vec<String>,
}

/// `brot object list` arguments.
#[derive(Debug, Args)]
pub struct ListArgs {
    /// Only these statuses (repeatable; default: all but cleaned and gone)
    #[arg(long, value_enum)]
    pub status: Vec<StatusArg>,
    /// Only these types (repeatable)
    #[arg(long = "type", value_enum)]
    pub type_: Vec<TypeArg>,
    /// Every object on the machine, not just the calling session's
    #[arg(long)]
    pub all: bool,
    /// Only objects whose out-of-band close bypassed `keep`, open blockers, `cleaning`, or `quarantined`
    #[arg(long)]
    pub bypassed: bool,
    /// Only auto-closed objects awaiting one-shot close verification
    #[arg(long)]
    pub unverified_close: bool,
    /// Only objects at least this old (e.g. `14d`, `30d`)
    #[arg(long, value_name = "DURATION")]
    pub older_than: Option<String>,
    /// Only outstanding objects past their effective `[reconcile]` SLA
    #[arg(long)]
    pub past_sla: bool,
    /// Order
    #[arg(long, value_enum, default_value_t)]
    pub sort_by: SortArg,
}

/// `brot blocker …`.
#[derive(Debug, Subcommand)]
pub enum BlockerCmd {
    /// Add a checked blocker (--condition with --ref) or an agent blocker (--text)
    Add {
        /// The blocked object (obj_<n>)
        #[arg(value_parser = object_id)]
        object: ObjectId,
        /// Condition brot evaluates
        #[arg(
            long,
            value_enum,
            requires = "reference",
            conflicts_with = "text",
            required_unless_present = "text"
        )]
        condition: Option<ConditionArg>,
        /// Exact reference: URL, path, branch, or object ID
        #[arg(long = "ref", id = "reference", value_name = "REF")]
        reference: Option<String>,
        /// Free-text condition brot lists but never evaluates
        #[arg(long)]
        text: Option<String>,
        /// branch-merged: the branch it must be merged into (default: the
        /// remote default branch git recorded, refs/remotes/origin/HEAD)
        #[arg(long, value_name = "BRANCH", requires = "condition")]
        base: Option<String>,
    },
    /// List unresolved blockers in scope, agent blockers first
    List {
        /// Only the calling session's objects (the default)
        #[arg(long, conflicts_with = "all")]
        mine: bool,
        /// Blockers on every object on the machine
        #[arg(long)]
        all: bool,
    },
    /// Evaluate open checked blockers in scope (network calls for PR blockers)
    Evaluate {
        /// Only the calling session's objects (the default)
        #[arg(long, conflicts_with = "all")]
        mine: bool,
        /// Blockers on every object on the machine
        #[arg(long)]
        all: bool,
        /// Refresh only this object's checked blockers, even outside my scope
        #[arg(long, value_parser = object_id, conflicts_with_all = ["mine", "all"], value_name = "OBJ")]
        object: Option<ObjectId>,
        /// The evaluation trigger this run answers to; set to
        /// session-start by the session-start hook's background refresh
        #[arg(long, value_enum, default_value_t)]
        trigger: TriggerArg,
    },
    /// Mark a blocker resolved
    Resolve {
        /// Blocker ID (blk_<n>)
        #[arg(value_parser = blocker_id)]
        id: BlockerId,
        /// Resolution note
        #[arg(long)]
        note: Option<String>,
    },
}

/// `brot session …`.
#[derive(Debug, Subcommand)]
pub enum SessionCmd {
    /// Show resolved caller identity, attribution, config, DB, and current harness integration (fast, zero-probe, strictly read-only)
    #[command(
        after_help = "Examples:\n  brot session current\n  brot session current -o json\n  brot session current --session ses_1 -o json"
    )]
    Current,
    /// Single-call read-only end-of-session report (status, blockers, validation, orphans, quarantine)
    Report(SessionReportArgs),
    /// List sessions with live liveness status (strictly read-only)
    List,
    /// Show one session (ses_<n> or <harness>:<id>)
    View {
        /// Session
        id: String,
    },
    /// Adopt directly owned objects of another session when no other owner is active
    Adopt {
        /// Session (ses_<n> or <harness>:<id>)
        id: String,
    },
    /// Link two sessions (human only, from a terminal)
    Link(LinkArgs),
}

/// `brot session report` arguments (single-call read-only end-of-session report).
#[derive(Debug, Args)]
#[command(
    after_help = "Examples:\n  brot session report\n  brot session report -o json\n  brot session report --offline -o json\n  brot session report --all -o json"
)]
pub struct SessionReportArgs {
    /// Inspect tracked objects for this Git repository (defaults to cwd for humans)
    #[arg(long, value_name = "PATH", conflicts_with = "all")]
    pub repo: Option<PathBuf>,
    /// Inspect tracked objects across all repositories on this machine
    #[arg(long, conflicts_with = "repo")]
    pub all: bool,
    /// Make zero network calls (marks network-dependent checks unknown / fail-closed)
    #[arg(long)]
    pub offline: bool,
    /// Read GitHub PR state when online, but mark live remote-branch deletions skipped
    #[arg(long)]
    pub local_only: bool,
    /// Expand every individual safety check (K101–K405) for each object
    #[arg(long)]
    pub details: bool,
}

/// `brot session link` arguments.
#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("kind").required(true).args(["continues", "forked_from", "spawned"])))]
pub struct LinkArgs {
    /// The linking session (ses_<n> or <harness>:<id>)
    pub src: String,
    /// SRC continues this session
    #[arg(long, value_name = "DST")]
    pub continues: Option<String>,
    /// SRC was forked from this session
    #[arg(long, value_name = "DST")]
    pub forked_from: Option<String>,
    /// SRC spawned this session
    #[arg(long, value_name = "DST")]
    pub spawned: Option<String>,
}

/// `brot db …` (NFR-STO-4, 7; Proposal #5).
#[derive(Debug, Subcommand)]
pub enum DbCmd {
    /// Create and initialize the database if it does not exist yet (idempotent)
    Init,
    /// Write every table to a JSON export
    Export {
        /// Where to write it (`-`: standard output)
        #[arg(long, value_name = "PATH", default_value = "-")]
        output_file: PathBuf,
    },
    /// Load an export into an empty database
    Import {
        /// The export to load (`-`: standard input)
        #[arg(long, value_name = "PATH")]
        file: PathBuf,
    },
    /// Delete cleaned and gone objects whose last action is before a date, after exporting
    Prune {
        /// Cutoff: YYYY-MM-DD (midnight UTC) or an RFC 3339 timestamp
        #[arg(long, value_name = "DATE")]
        cleaned_before: String,
        /// List what would be deleted; write nothing
        #[arg(long)]
        dry_run: bool,
        /// Consent to delete
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

/// What a command needs beyond the services.
pub struct Call<'a> {
    /// The resolved caller.
    pub caller: &'a Caller,
    /// The working directory; `None` when it cannot be read.
    pub cwd: Option<&'a std::path::Path>,
    /// The registration origin (argv).
    pub origin: &'a str,
    /// The forge, for evaluating commands only (NFR-2a).
    pub forge: &'a dyn bitrot_sanitation_core::ports::ForgePort,
    /// Names each check command before it runs; drops it under `-q`.
    pub notice: &'a dyn Fn(&str),
    /// Runs check commands; `None` where none may run (design §11).
    pub command: Option<&'a dyn bitrot_sanitation_core::ports::CommandPort>,
    /// The effective configuration (design §13).
    pub config: &'a bitrot_sanitation_core::config::Config,
    /// Export and import files (`db`).
    pub files: &'a dyn bitrot_sanitation_core::ports::DumpFiles,
    /// Session liveness facts.
    pub liveness: &'a dyn LivenessPort,
    /// Writes one warning line (stderr; `hook.log` for the session-start
    /// refresh child).
    pub warn: &'a dyn Fn(&str),
    /// The clean ports (`object restore`, `quarantine`).
    pub clean: &'a bitrot_sanitation_core::ports::CleanPorts<'a>,
    /// Shows a question on stderr and reads a yes or no (stage 9; purge).
    pub prompt: &'a dyn Fn(&str) -> Result<bool, BrotError>,
    /// `--no-input`.
    pub no_input: bool,
    /// Whether stdin is a terminal.
    pub stdin_tty: bool,
}

impl Call<'_> {
    pub(crate) fn recovery_probe(&self) -> bitrot_sanitation_core::service::RecoveryProbe<'_> {
        bitrot_sanitation_core::service::RecoveryProbe {
            port: self.liveness,
            stale_after: self.config.liveness.stale_after.duration,
        }
    }

    /// The check commands this process may run (FR-CLOUD-6).
    fn checks(&self) -> Checks<'_> {
        self.command.map_or(
            Checks::Skip("check commands do not run in this process"),
            |port| Checks::Run(port, self.notice),
        )
    }
}

/// Run one command.
///
/// # Errors
/// Any service failure.
pub fn execute(cmd: Command, svc: &Services<'_>, call: &Call<'_>) -> Result<Rendered, BrotError> {
    let caller = call.caller;
    Ok(match cmd {
        Command::Handoff(cmd) => crate::handoff::run(cmd, svc, call)?,
        Command::Object(ObjectCmd::Register(a)) => {
            let input = match (a.cloud.locator()?, a.locator) {
                (Some(l), _) | (None, Some(l)) => l,
                (None, None) => {
                    return Err(BrotError::new(
                        bitrot_sanitation_core::ErrorCode::Usage,
                        "give a LOCATOR (or, for --type cloud, --provider with the other cloud flags)",
                    ));
                }
            };
            if a.cloud.provider.is_some() && a.type_ != TypeArg::Cloud {
                return Err(BrotError::new(
                    bitrot_sanitation_core::ErrorCode::Usage,
                    "--provider and the other cloud locator flags apply only to --type cloud",
                ));
            }
            let update = a.commands.update()?;
            let mut raw = RawLocator::with_cwd(input, call.cwd.map(Into::into));
            raw.subtype = a.subtype;
            raw.repo = a.repo;
            raw.remote = a.remote;
            let checked = |condition, refs: Vec<String>| {
                refs.into_iter().map(move |reference| BlockerSpec::Checked {
                    condition,
                    reference,
                    base: None,
                })
            };
            let blockers = checked(ConditionKind::PrMergedOrClosed, a.blocked_by_pr)
                .chain(checked(ConditionKind::PathAbsent, a.blocked_by_path))
                .chain(checked(ConditionKind::ObjectCleaned, a.blocked_by_object))
                .collect();
            Rendered::Registered(svc.register_with(
                caller,
                &RegisterRequest {
                    type_key: a.type_.key().to_owned(),
                    raw,
                    origin: call.origin.to_owned(),
                    note: a.note,
                    blockers,
                },
                &update,
            )?)
        }
        Command::Object(ObjectCmd::List(a)) => {
            let scope = if a.all { Scope::All } else { Scope::Caller };
            let older_than = a
                .older_than
                .as_deref()
                .map(|d| {
                    bitrot_sanitation_core::config::DurationValue::from_flag(d).map(|v| v.duration)
                })
                .transpose()?;
            let objects = svc.object_list(
                caller,
                &ListQuery {
                    scope,
                    statuses: a.status.into_iter().map(Into::into).collect(),
                    types: a.type_.iter().map(|t| t.key().to_owned()).collect(),
                    bypassed_only: a.bypassed,
                    unverified_close_only: a.unverified_close,
                    older_than,
                    past_sla_only: a.past_sla,
                    reconcile_config: a.past_sla.then(|| call.config.reconcile.clone()),
                    sort: match a.sort_by {
                        SortArg::Id => SortBy::Id,
                        SortArg::Status => SortBy::Status,
                        SortArg::Updated => SortBy::Updated,
                    },
                },
            )?;
            Rendered::with_hints(Rendered::Objects(objects), svc.scope_hints(caller, scope)?)
        }
        Command::Object(ObjectCmd::View { id }) => {
            Rendered::ObjectDetail(Box::new(svc.object_view(id)?))
        }
        Command::Object(ObjectCmd::Update(a)) => match a.status {
            Some(status) => {
                let s = match status {
                    UpdateStatus::Keep => Status::Keep,
                    UpdateStatus::Active => Status::Active,
                };
                Rendered::Object(svc.object_update_checked(
                    caller,
                    a.id,
                    s,
                    Some(call.recovery_probe()),
                )?)
            }
            None => Rendered::Object(svc.object_update_commands_checked(
                caller,
                a.id,
                &a.commands.update()?,
                Some(call.recovery_probe()),
            )?),
        },
        Command::Object(ObjectCmd::Note { id, text }) => {
            Rendered::Object(svc.object_note(caller, id, &text)?)
        }
        Command::Object(ObjectCmd::Link { id, depends_on }) => {
            Rendered::Object(svc.object_link(caller, id, depends_on)?)
        }
        Command::Object(ObjectCmd::Validate { ids, keep }) => {
            if ids.len() == 1 {
                Rendered::Object(svc.object_validate_checked(
                    caller,
                    ids[0],
                    keep,
                    Some(call.recovery_probe()),
                )?)
            } else {
                Rendered::Objects(svc.object_validate_many_checked(
                    caller,
                    &ids,
                    keep,
                    Some(call.recovery_probe()),
                )?)
            }
        }
        Command::Object(ObjectCmd::MarkCleaned { id, note }) => {
            Rendered::MarkCleaned(svc.object_mark_cleaned_checked(
                caller,
                id,
                note.as_deref(),
                call.checks(),
                Some(call.recovery_probe()),
            )?)
        }
        Command::Blocker(BlockerCmd::Add {
            object,
            condition,
            reference,
            text,
            base,
        }) => {
            let spec = match (condition, text) {
                (Some(c), _) => BlockerSpec::Checked {
                    condition: c.into(),
                    reference: reference.unwrap_or_default(),
                    base,
                },
                (None, Some(text)) => BlockerSpec::Agent { text, reference },
                (None, None) => {
                    return Err(BrotError::new(
                        bitrot_sanitation_core::ErrorCode::Usage,
                        "give --condition with --ref, or --text",
                    ));
                }
            };
            let added = svc.blocker_add(caller, object, &spec, call.cwd)?;
            let hints = bitrot_sanitation_core::service::blocker_hints(&added);
            Rendered::BlockerAdded(added, hints)
        }
        Command::Blocker(BlockerCmd::List { mine: _, all }) => {
            let scope = if all { Scope::All } else { Scope::Caller };
            let blockers = Rendered::Blockers(svc.blocker_list(caller, scope)?);
            let work = svc.validation_work(caller, scope)?;
            let listing = if work.is_empty() {
                blockers
            } else {
                Rendered::WithValidation(Box::new(blockers), work)
            };
            Rendered::with_hints(listing, svc.scope_hints(caller, scope)?)
        }
        Command::Blocker(BlockerCmd::Evaluate {
            mine: _,
            all,
            object,
            trigger,
        }) => {
            let command = match trigger {
                TriggerArg::OnDemand => "brot blocker evaluate",
                TriggerArg::SessionStart => "brot blocker evaluate --trigger session-start",
            };
            call.config.require_trigger(trigger.into(), command)?;
            // The session-start refresh runs no check command (design §11).
            let checks = match trigger {
                TriggerArg::OnDemand => call.checks(),
                TriggerArg::SessionStart => Checks::Skip(REFRESH_SKIPS_CHECKS),
            };
            let scope = if all { Scope::All } else { Scope::Caller };
            let (done, left) = match object {
                Some(id) => svc.blocker_refresh_object(caller, id, call.forge, checks)?,
                None => svc.blocker_refresh(caller, scope, call.forge, checks)?,
            };
            if left > 0 {
                (call.warn)(&format!(
                    "background refresh deadline: {} checked, {left} left for the next refresh",
                    done.len()
                ));
            }
            let hints = if object.is_none() && Services::is_unresolved_attribution(caller, scope) {
                vec![bitrot_sanitation_core::service::Hint::unresolved_attribution()]
            } else {
                Vec::new()
            };
            Rendered::with_hints(Rendered::Evaluations(done, left), hints)
        }
        Command::Blocker(BlockerCmd::Resolve { id, note }) => Rendered::Blocker(
            svc.blocker_resolve_checked(caller, id, note.as_deref(), Some(call.recovery_probe()))?,
        ),
        Command::Session(SessionCmd::Current | SessionCmd::Report(_)) => {
            return Err(BrotError::new(
                bitrot_sanitation_core::ErrorCode::Unexpected,
                "session current/report is dispatched before the store is opened",
            ));
        }
        Command::Session(SessionCmd::List) => Rendered::Sessions(
            svc.session_list_checked(call.liveness, call.config.liveness.stale_after.duration)?,
        ),
        Command::Session(SessionCmd::View { id }) => {
            Rendered::SessionDetail(Box::new(svc.session_view(&SessionRef::parse(&id)?)?))
        }
        Command::Db(cmd) => crate::db::execute(cmd, svc, call)?,
        Command::Quarantine(cmd) => crate::quarantine::execute(cmd, svc, call)?,
        Command::Reconcile(_) => {
            return Err(BrotError::new(
                bitrot_sanitation_core::ErrorCode::Unexpected,
                "reconcile is dispatched before the store is opened",
            ));
        }
        Command::Maintain(_) => {
            return Err(BrotError::new(
                bitrot_sanitation_core::ErrorCode::Unexpected,
                "maintain is dispatched before the store is opened",
            ));
        }
        Command::Object(ObjectCmd::Restore { id }) => crate::quarantine::restore(id, svc, call)?,
        Command::Object(ObjectCmd::Clean(_)) => {
            return Err(BrotError::new(
                bitrot_sanitation_core::ErrorCode::Unexpected,
                "object clean is dispatched before the store is opened",
            ));
        }
        Command::Doctor(_) => {
            return Err(BrotError::new(
                bitrot_sanitation_core::ErrorCode::Unexpected,
                "doctor is dispatched before the store is opened",
            ));
        }
        Command::Config(_) => {
            return Err(BrotError::new(
                bitrot_sanitation_core::ErrorCode::Unexpected,
                "config is dispatched before the store is opened",
            ));
        }
        Command::Rule(_) => {
            return Err(BrotError::new(
                bitrot_sanitation_core::ErrorCode::Unexpected,
                "rule is dispatched before the store is opened",
            ));
        }
        Command::Check(_) => {
            return Err(BrotError::new(
                bitrot_sanitation_core::ErrorCode::Unexpected,
                "check is dispatched before the store is opened",
            ));
        }
        Command::Watch(_) | Command::Status(_) => {
            return Err(BrotError::new(
                bitrot_sanitation_core::ErrorCode::Unexpected,
                "status is dispatched before the store is opened",
            ));
        }
        Command::Sweep(_) => {
            return Err(BrotError::new(
                bitrot_sanitation_core::ErrorCode::Unexpected,
                "sweep is dispatched before the store is opened",
            ));
        }
        Command::Skill(_) => {
            return Err(BrotError::new(
                bitrot_sanitation_core::ErrorCode::Unexpected,
                "skill is dispatched before the store is opened",
            ));
        }
        Command::Hook(_) => {
            return Err(BrotError::new(
                bitrot_sanitation_core::ErrorCode::Usage,
                "'hook' must be the first argument: brot hook <harness> <event>",
            ));
        }
        Command::Object(ObjectCmd::Adopt { id }) => {
            Rendered::Object(svc.object_adopt_checked(caller, id, Some(call.recovery_probe()))?)
        }
        Command::Session(SessionCmd::Adopt { id }) => Rendered::Objects(
            svc.session_adopt_checked(
                caller,
                &SessionRef::parse(&id)?,
                Some(call.recovery_probe()),
            )?
            .objects,
        ),
        Command::Session(SessionCmd::Link(a)) => {
            let (kind, dst) = match (a.continues, a.forked_from, a.spawned) {
                (Some(d), _, _) => (LinkKind::Continues, d),
                (None, Some(d), _) => (LinkKind::ForkedFrom, d),
                (None, None, Some(d)) => (LinkKind::Spawned, d),
                (None, None, None) => {
                    return Err(BrotError::new(
                        bitrot_sanitation_core::ErrorCode::Usage,
                        "give --continues, --forked-from, or --spawned",
                    ));
                }
            };
            let src = SessionRef::parse(&a.src)?;
            svc.session_link(caller, &src, kind, &SessionRef::parse(&dst)?)?;
            Rendered::SessionDetail(Box::new(svc.session_view(&src)?))
        }
    })
}
