//! Central Hook Rule Registry: single source of truth for every finite
//! auto-capture (`capture.*`), auto-close capture (`close.*`), pre-tool
//! auto-guard (`guard.*`), and shell parser (`parse.*`) rule in `brot`.
//!
//! Configuration validation (`crates/core/src/config.rs`), hook execution
//! (`crates/core/src/recognize/`, `crates/core/src/service/{hook,guard,close}.rs`),
//! CLI inspection (`brot rule list|view|explain`), and the Level 1 evaluation
//! suite (`tests/integration/hook_evals.rs`) all derive from this registry so
//! rule IDs, matching criteria, defaults, and harness support cannot drift.

use serde::Serialize;

pub use crate::config::{
    BuiltinRuleInfo, CaptureRuleAction, CloseRuleAction, CustomCaptureRule, CustomCloseRule,
    CustomGuardAction, CustomGuardRule, CustomGuardTarget, CustomLocatorSource, GuardRuleAction,
    MAX_CUSTOM_FLAGS, MAX_CUSTOM_PREFIX_TOKENS, MAX_CUSTOM_RULES, MAX_CUSTOM_TEXT_BYTES,
    MAX_CUSTOM_TOKEN_BYTES, RuleCatalog, RuleDefault, RuleFamily, RuleSource, is_valid_custom_code,
    is_valid_custom_name, static_object_type,
};
use crate::config::{
    CloseConfig, Config, GuardConfig, LayerTable, ParseConfig, RecognizeConfig, resolve_with_rules,
};
use crate::error::BrotError;
use crate::model::Harness;

/// Built-in [`RuleCatalog`] backed by [`RULES`], passed into
/// [`crate::config::resolve_with_rules`] by [`resolve_config`].
#[derive(Debug, Clone, Copy, Default)]
pub struct BuiltinRuleCatalog;

impl RuleCatalog for BuiltinRuleCatalog {
    fn find_by_family_key(&self, family: RuleFamily, key_or_code: &str) -> Option<BuiltinRuleInfo> {
        find_by_family_key(family, key_or_code).map(|r| BuiltinRuleInfo {
            config_key: r.config_key,
            code: r.code,
            id: r.id,
            default_state: r.default_state,
        })
    }

    fn collides_with_builtin(&self, family: RuleFamily, name: &str) -> bool {
        collides_with_builtin_in_family(family, name)
    }
}

/// Resolve layered configuration using the built-in [`RULES`] registry for
/// `[recognize]`, `[close]`, and `[guard]` rule validation (ADR-0001 §3.2).
///
/// # Errors
/// Same as [`crate::config::resolve_with_rules`].
pub fn resolve_config(layers: &[LayerTable]) -> Result<Config, BrotError> {
    resolve_with_rules(layers, &BuiltinRuleCatalog)
}

impl GuardConfig {
    /// Effective action for a guard rule identified by its short `config_key`,
    /// fixed code (`"G104"` / `"g104"`), or full ID (`"guard.git-push-delete"`).
    #[must_use]
    pub fn effective_rule(&self, key_or_code: &str) -> GuardRuleAction {
        let spec = find_by_family_key(RuleFamily::Guard, key_or_code);
        let canonical = spec.map_or(key_or_code, |r| r.config_key);
        let default_state = spec.map_or(RuleDefault::GuardInherit, |r| r.default_state);
        self.effective_action_for(canonical, default_state)
    }
}

impl ParseConfig {
    /// Look up one parse option by its registry `config_key`, fixed code (`"P101"`), or full ID.
    #[must_use]
    pub fn get(&self, key_or_code: &str) -> Option<bool> {
        let canonical = find_by_family_key(RuleFamily::Parse, key_or_code)
            .map_or(key_or_code, |r| r.config_key);
        self.get_canonical(canonical)
    }
}

impl RecognizeConfig {
    /// Effective action for a capture rule identified by its short `config_key`,
    /// fixed code (`"C101"` / `"c101"`), or full ID (`"capture.git-worktree-add"`).
    #[must_use]
    pub fn effective_rule(&self, key_or_code: &str) -> CaptureRuleAction {
        if !self.enabled {
            return CaptureRuleAction::Off;
        }
        let spec = find_by_family_key(RuleFamily::Capture, key_or_code);
        let canonical = spec.map_or(key_or_code, |r| r.config_key);
        if let Some(&overridden) = self.rules.get(canonical) {
            return overridden;
        }
        match spec.map(|r| r.default_state) {
            Some(RuleDefault::Capture(action)) => action,
            _ => CaptureRuleAction::Off,
        }
    }

    /// Effective state for a `[recognize.parse]` toggle.
    #[must_use]
    pub fn effective_parse(&self, config_key: &str) -> bool {
        self.enabled && self.parse.get(config_key).unwrap_or(false)
    }
}

impl CloseConfig {
    /// Whether any auto-close rule can fire under this configuration.
    #[must_use]
    pub fn is_active(&self) -> bool {
        if !self.enabled {
            return false;
        }
        rules_in_family(RuleFamily::Close)
            .any(|r| self.effective_rule(r.config_key) == CloseRuleAction::On)
            || self
                .custom_rules
                .iter()
                .any(|r| self.effective_custom_rule(&r.config_key) == CloseRuleAction::On)
    }

    /// Effective action for a built-in close rule identified by its short
    /// `config_key`, fixed code (`"X202"` / `"x202"`), or full ID (`"close.gh-pr-merge"`).
    #[must_use]
    pub fn effective_rule(&self, key_or_code: &str) -> CloseRuleAction {
        if !self.enabled {
            return CloseRuleAction::Off;
        }
        let spec = find_by_family_key(RuleFamily::Close, key_or_code);
        let canonical = spec.map_or(key_or_code, |r| r.config_key);
        if let Some(&overridden) = self.rules.get(canonical) {
            return overridden;
        }
        match spec.map(|r| r.default_state) {
            Some(RuleDefault::Close(action)) => action,
            _ => CloseRuleAction::Off,
        }
    }
}

/// Whether a coding-agent harness supports a rule's wire protocol requirements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessSupportStatus {
    /// The harness delivers all events/fields required for this rule.
    Supported,
    /// The harness wire protocol omits an event or field required by this rule.
    Unsupported(&'static str),
}

impl HarnessSupportStatus {
    /// Stable short status label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            HarnessSupportStatus::Supported => "supported",
            HarnessSupportStatus::Unsupported(_) => "unsupported-by-harness",
        }
    }

    /// Optional reason why a harness cannot satisfy this rule.
    #[must_use]
    pub const fn reason(self) -> Option<&'static str> {
        match self {
            HarnessSupportStatus::Supported => None,
            HarnessSupportStatus::Unsupported(r) => Some(r),
        }
    }
}

/// Per-harness support matrix across all seven built-in `brot` harnesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessMatrix {
    /// Claude Code (`claude`).
    pub claude_code: HarnessSupportStatus,
    /// Codex (`codex`).
    pub codex: HarnessSupportStatus,
    /// Muse (`muse`).
    pub muse: HarnessSupportStatus,
    /// OpenCode (`opencode`).
    pub opencode: HarnessSupportStatus,
    /// Antigravity (`agy`).
    pub antigravity: HarnessSupportStatus,
    /// Borg One (`borg1`).
    pub borg1: HarnessSupportStatus,
    /// Pi (`@earendil-works/pi`).
    pub pi: HarnessSupportStatus,
    /// DeepSeek Harness (`dsh`).
    pub deepseek_harness: HarnessSupportStatus,
}

impl HarnessMatrix {
    /// Supported uniformly across all eight harnesses.
    pub const ALL: Self = Self {
        claude_code: HarnessSupportStatus::Supported,
        codex: HarnessSupportStatus::Supported,
        muse: HarnessSupportStatus::Supported,
        opencode: HarnessSupportStatus::Supported,
        antigravity: HarnessSupportStatus::Supported,
        borg1: HarnessSupportStatus::Supported,
        pi: HarnessSupportStatus::Supported,
        deepseek_harness: HarnessSupportStatus::Supported,
    };

    /// Look up support for a specific harness.
    #[must_use]
    pub const fn for_harness(self, harness: Harness) -> HarnessSupportStatus {
        match harness {
            Harness::ClaudeCode => self.claude_code,
            Harness::Codex => self.codex,
            Harness::Muse => self.muse,
            Harness::OpenCode => self.opencode,
            Harness::Antigravity => self.antigravity,
            Harness::Borg1 => self.borg1,
            Harness::Pi => self.pi,
            Harness::DeepSeekHarness => self.deepseek_harness,
            Harness::Other => HarnessSupportStatus::Unsupported("custom harness"),
        }
    }

    /// Iterate `(harness, status)` in canonical order.
    #[must_use]
    pub const fn entries(self) -> [(Harness, HarnessSupportStatus); 8] {
        [
            (Harness::ClaudeCode, self.claude_code),
            (Harness::Codex, self.codex),
            (Harness::Muse, self.muse),
            (Harness::OpenCode, self.opencode),
            (Harness::Antigravity, self.antigravity),
            (Harness::Borg1, self.borg1),
            (Harness::Pi, self.pi),
            (Harness::DeepSeekHarness, self.deepseek_harness),
        ]
    }
}

/// Structured description of what a rule matches, ignores, and verifies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MatchingCriteria {
    /// Command lines or harness tool calls recognized by this rule.
    pub patterns: &'static [&'static str],
    /// How shell wrappers, paths, and working directories are resolved.
    pub resolution: &'static str,
    /// Explicit non-matching forms and safety exclusions.
    pub exclusions: &'static [&'static str],
    /// Local filesystem, git, or SQLite verification performed before acting.
    pub verification: &'static str,
}

/// Whether `.brot/brot_config.toml` (`Layer::Project`) may configure a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProjectPolicy {
    /// Only user/system configuration may set this rule; project configs are refused (`BROT203`).
    UserOrSystemOnly,
    /// Project configuration may tighten severity (`ignore -> warn -> block`), never weaken (`BROT203`).
    TightenOnly,
}

impl ProjectPolicy {
    /// Human-readable policy description for `brot rule view`.
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            ProjectPolicy::UserOrSystemOnly => {
                "user/system config only (project .brot/brot_config.toml cannot modify)"
            }
            ProjectPolicy::TightenOnly => {
                "project .brot/brot_config.toml may tighten (ignore -> warn -> block), never weaken"
            }
        }
    }
}

/// Complete specification of one rule in the central registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleSpec {
    /// Permanent Ruff-style fixed code (`C101`, `G104`, `P102`, ...).
    /// Append-only: never renamed or reassigned once shipped.
    pub code: &'static str,
    /// Globally unique rule identifier (`<family>.<config-key>`).
    pub id: &'static str,
    /// Short key inside `[recognize.rules]`, `[guard.rules]`, or `[recognize.parse]`.
    pub config_key: &'static str,
    /// Which hook family owns this rule.
    pub family: RuleFamily,
    /// Concise one-line description shown in `brot rule list`.
    pub summary: &'static str,
    /// Exact matching criteria shown in `brot rule view <id>`.
    pub criteria: MatchingCriteria,
    /// Representative commands or tool calls that match this rule.
    pub examples_match: &'static [&'static str],
    /// Representative commands or tool calls intentionally ignored by this rule.
    pub examples_ignore: &'static [&'static str],
    /// `brot` object types produced or protected by this rule.
    pub object_types: &'static [&'static str],
    /// Built-in default state.
    pub default_state: RuleDefault,
    /// Whether `.brot/brot_config.toml` (`Layer::Project`) may configure this rule.
    pub project_policy: ProjectPolicy,
    /// Wire-protocol support across all five harnesses.
    pub harnesses: HarnessMatrix,
    /// First `brot` version that shipped this rule.
    pub since: &'static str,
}

/// All built-in rules in canonical display order.
pub const RULES: &[RuleSpec] = &[
    // =========================================================================
    // Auto-Capture Rules (`PostToolUse` / `[recognize.rules]`)
    // =========================================================================
    RuleSpec {
        code: "C101",
        id: "capture.git-worktree-add",
        config_key: "git-worktree-add",
        family: RuleFamily::Capture,
        summary: "Register a linked worktree created by `git worktree add <path>`.",
        criteria: MatchingCriteria {
            patterns: &["git [-C <dir>] worktree add [allow-listed flags] <path> [<commit-ish>]"],
            resolution: "Tracks `cd`/`pushd` in `&&` chains (and across newlines when `parse.multiline-errexit-cd` is on), `git -C`, `~` via HOME, and optional basename/shell wrappers per `[recognize.parse]`.",
            exclusions: &[
                "Failed commands or `||` lists",
                "Unknown git flags, `--orphan`, or `GIT_DIR`/`GIT_WORK_TREE` redirection",
                "Submodules, primary checkouts, or `--separate-git-dir` repositories",
                "Unresolvable shell variable expansions (`$WT`, `$(...)`, globs)",
            ],
            verification: "Confirms `<path>/.git` is a file whose `git_dir` lies under `<common_dir>/worktrees/`.",
        },
        examples_match: &[
            "git worktree add ../app-fix main",
            "git -C /repo worktree add -q --detach /tmp/review-1 HEAD",
        ],
        examples_ignore: &[
            "git worktree list",
            "git worktree add \"$WT\" main",
            "git worktree add ../app-fix main || true",
        ],
        object_types: &["worktree"],
        default_state: RuleDefault::Capture(CaptureRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.4.0",
    },
    RuleSpec {
        code: "C102",
        id: "capture.git-worktree-add-branch",
        config_key: "git-worktree-add-branch",
        family: RuleFamily::Capture,
        summary: "Register the new local branch created by `git worktree add -b <branch> <path>`.",
        criteria: MatchingCriteria {
            patterns: &["git [-C <dir>] worktree add -b <new-branch> <path> [<start-point>]"],
            resolution: "Resolves repository from the created worktree root; always canonicalizes branch under `refs/heads/<new-branch>`.",
            exclusions: &[
                "`-B <branch>` (may reset an existing branch rather than creating a new one)",
                "Failed commands, `||` lists, or unresolvable expansions",
            ],
            verification: "Confirms `refs/heads/<new-branch>` exists in the repository via `git rev-parse`.",
        },
        examples_match: &[
            "git worktree add -b feat/ui ../app-ui origin/main",
            "git worktree add /tmp/wt -b chore/docs main",
        ],
        examples_ignore: &[
            "git worktree add -B main ../app-main origin/main",
            "git worktree add --detach ../app-rev HEAD",
        ],
        object_types: &["branch"],
        default_state: RuleDefault::Capture(CaptureRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.4.0",
    },
    RuleSpec {
        code: "C103",
        id: "capture.git-branch",
        config_key: "git-branch",
        family: RuleFamily::Capture,
        summary: "Register a new local branch created by `git branch <name> [<start>]`.",
        criteria: MatchingCriteria {
            patterns: &[
                "git [-C <dir>] branch [-q|--quiet|--create-reflog|-t|--track|--no-track] <name> [<start>]",
            ],
            resolution: "Resolves repo from effective cwd / `git -C`; normalizes ref to `refs/heads/<name>`.",
            exclusions: &[
                "Query, rename, delete, or force flags (`-l`, `--list`, `-a`, `-d`, `-D`, `-m`, `-c`, `-f`, `--show-current`)",
                "Failed commands, `||` lists, or `GIT_DIR` redirection",
            ],
            verification: "Confirms `refs/heads/<name>` exists in the repository on disk.",
        },
        examples_match: &[
            "git branch chore/lint-pass",
            "git -C /repo branch feat/api main",
        ],
        examples_ignore: &[
            "git branch --list",
            "git branch -f main HEAD",
            "git branch -D old-branch",
        ],
        object_types: &["branch"],
        default_state: RuleDefault::Capture(CaptureRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.4.0",
    },
    RuleSpec {
        code: "C104",
        id: "capture.git-checkout-b",
        config_key: "git-checkout-b",
        family: RuleFamily::Capture,
        summary: "Register a new local branch created by `git checkout -b <name> [<start>]`.",
        criteria: MatchingCriteria {
            patterns: &["git [-C <dir>] checkout [allow-listed flags] -b <name> [<start>]"],
            resolution: "Resolves repo from effective cwd / `git -C`; supports chained `cd <repo> && git checkout -b <name>`.",
            exclusions: &[
                "`-B <name>` (resets existing branch), `--orphan`, `--detach`, or `-- <paths>`",
                "Failed commands or `||` lists",
            ],
            verification: "Confirms `refs/heads/<name>` exists in the repository on disk.",
        },
        examples_match: &[
            "git checkout -b feat/preview",
            "git -C /repo checkout -b fix/crash origin/main",
        ],
        examples_ignore: &[
            "git checkout main",
            "git checkout -B main origin/main",
            "git checkout --orphan gh-pages",
        ],
        object_types: &["branch"],
        default_state: RuleDefault::Capture(CaptureRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.4.0",
    },
    RuleSpec {
        code: "C105",
        id: "capture.git-switch-c",
        config_key: "git-switch-c",
        family: RuleFamily::Capture,
        summary: "Register a new local branch created by `git switch -c` / `--create`.",
        criteria: MatchingCriteria {
            patterns: &[
                "git [-C <dir>] switch [allow-listed flags] (-c|--create) <name> [<start>]",
            ],
            resolution: "Supports `-c <name>`, `-c<name>`, `--create <name>`, and `--create=<name>`.",
            exclusions: &["`-C` / `--force-create`, `--orphan`, `--detach`, or failed commands"],
            verification: "Confirms `refs/heads/<name>` exists in the repository on disk.",
        },
        examples_match: &[
            "git switch -c docs/conformance",
            "cd /repo && git switch --create=feat/cache main",
        ],
        examples_ignore: &["git switch main", "git switch -C main origin/main"],
        object_types: &["branch"],
        default_state: RuleDefault::Capture(CaptureRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.4.0",
    },
    RuleSpec {
        code: "C108",
        id: "capture.harness-worktree",
        config_key: "harness-worktree",
        family: RuleFamily::Capture,
        summary: "Register the linked worktree and branch created by Claude Code's built-in `EnterWorktree` tool.",
        criteria: MatchingCriteria {
            patterns: &[
                "Claude Code `EnterWorktree` PostToolUse with `tool_response.worktreePath`",
            ],
            resolution: "Reads structured `worktreePath` (worktree) and optional `worktreeBranch` (branch) directly from `tool_response`.",
            exclusions: &["Failed `EnterWorktree` calls or missing `worktreePath`"],
            verification: "Confirms the linked worktree root and branch ref exist on disk via `filter_candidates`.",
        },
        examples_match: &[
            "EnterWorktree -> { worktreePath: \"/repo/.claude/worktrees/fix\", worktreeBranch: \"worktree-fix\" }",
        ],
        examples_ignore: &["EnterWorktree (failed / missing worktreePath)"],
        object_types: &["worktree", "branch"],
        default_state: RuleDefault::Capture(CaptureRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix {
            claude_code: HarnessSupportStatus::Supported,
            codex: HarnessSupportStatus::Unsupported("EnterWorktree is specific to Claude Code"),
            muse: HarnessSupportStatus::Unsupported("EnterWorktree is specific to Claude Code"),
            opencode: HarnessSupportStatus::Unsupported("EnterWorktree is specific to Claude Code"),
            antigravity: HarnessSupportStatus::Unsupported(
                "EnterWorktree is specific to Claude Code",
            ),
            borg1: HarnessSupportStatus::Unsupported("EnterWorktree is specific to Claude Code"),
            pi: HarnessSupportStatus::Unsupported("EnterWorktree is specific to Claude Code"),
            deepseek_harness: HarnessSupportStatus::Unsupported(
                "EnterWorktree is specific to Claude Code",
            ),
        },
        since: "0.11.0",
    },
    RuleSpec {
        code: "C201",
        id: "capture.gh-pr-create",
        config_key: "gh-pr-create",
        family: RuleFamily::Capture,
        summary: "Register a pull request URL printed by `gh pr create`.",
        criteria: MatchingCriteria {
            patterns: &[
                "gh pr create [flags] (as the last command or piped into read-only filters like `tail`/`head`/`grep`)",
            ],
            resolution: "Reads stdout for exactly one canonical PR URL on the last non-empty line (ignoring multiline `hint:` blocks and `gh` upgrade notices when `parse.pr-trailing-hint` is on).",
            exclusions: &[
                "`-w` / `--web`, `--dry-run`, or redirected stdout (`>`, `>>`, `>&2`)",
                "Non-final commands (e.g. `gh pr create && echo done`)",
                "Output containing `already exists` or multiple distinct PR URLs",
            ],
            verification: "Canonicalizes PR URL (`https://<host>/<owner>/<repo>/pull/<number>`) locally with zero network calls.",
        },
        examples_match: &[
            "gh pr create --base main --head feat/auth --title \"fix: auth\" --body-file body.md",
            "gh pr create --fill 2>&1 | tail -n 1",
        ],
        examples_ignore: &[
            "gh pr create --web",
            "gh pr create --dry-run",
            "gh pr create --fill && echo done",
        ],
        object_types: &["pr"],
        default_state: RuleDefault::Capture(CaptureRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix {
            antigravity: HarnessSupportStatus::Unsupported(
                "Antigravity PostToolUse payload does not include command stdout",
            ),
            ..HarnessMatrix::ALL
        },
        since: "0.4.0",
    },
    RuleSpec {
        code: "C202",
        id: "capture.gh-api-pr-create",
        config_key: "gh-api-pr-create",
        family: RuleFamily::Capture,
        summary: "Register a pull request created via REST `gh api repos/<owner>/<repo>/pulls`.",
        criteria: MatchingCriteria {
            patterns: &[
                "gh api [-X POST|--method POST] repos/<owner>/<repo>/pulls [-f/-F ...]",
                "gh api repos/<owner>/<repo>/pulls -f head=... -f base=... [| jq -r .html_url]",
            ],
            resolution: "Matches POST calls (explicit `-X POST` or implicit via `-f`/`-F`/`--field`/`--raw-field`/`--input`) against `repos/<o>/<r>/pulls` and extracts `html_url` from JSON stdout or plain-text `--jq`/pipe output.",
            exclusions: &[
                "GET/PATCH/PUT/DELETE `gh api` calls or non-`/pulls` endpoints",
                "Redirected stdout or output containing `already exists`",
            ],
            verification: "Canonicalizes PR URL locally with zero network calls.",
        },
        examples_match: &[
            "gh api repos/acme/web-app/pulls -f title=feat -f head=feat/x -f base=main",
            "gh api -X POST repos/acme/web-app/pulls -f head=feat/x -f base=main --jq .html_url",
        ],
        examples_ignore: &[
            "gh api repos/acme/web-app/pulls",
            "gh api -X PATCH repos/acme/web-app/pulls/12 -f state=closed",
        ],
        object_types: &["pr"],
        default_state: RuleDefault::Capture(CaptureRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix {
            antigravity: HarnessSupportStatus::Unsupported(
                "Antigravity PostToolUse payload does not include command stdout",
            ),
            ..HarnessMatrix::ALL
        },
        since: "0.11.0",
    },
    RuleSpec {
        code: "C203",
        id: "capture.mcp-pr-create",
        config_key: "mcp-pr-create",
        family: RuleFamily::Capture,
        summary: "Register a pull request created via Codex `mcp__codex_apps__github_create_pull_request`.",
        criteria: MatchingCriteria {
            patterns: &["Codex `PostToolUse` for `mcp__codex_apps__github_create_pull_request`"],
            resolution: "Extracts canonical `html_url` (or `owner`/`repo` + `number`) from the MCP tool response JSON or text payload.",
            exclusions: &["Failed MCP calls or responses without a valid PR URL / number"],
            verification: "Canonicalizes PR URL locally with zero network calls.",
        },
        examples_match: &[
            "mcp__codex_apps__github_create_pull_request -> { html_url: \"https://github.com/acme/web-app/pull/42\" }",
        ],
        examples_ignore: &["mcp__codex_apps__github_fetch_workflow_job_logs"],
        object_types: &["pr"],
        default_state: RuleDefault::Capture(CaptureRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix {
            codex: HarnessSupportStatus::Supported,
            claude_code: HarnessSupportStatus::Unsupported(
                "Codex GitHub MCP tool is specific to Codex",
            ),
            muse: HarnessSupportStatus::Unsupported("Codex GitHub MCP tool is specific to Codex"),
            opencode: HarnessSupportStatus::Unsupported(
                "Codex GitHub MCP tool is specific to Codex",
            ),
            antigravity: HarnessSupportStatus::Unsupported(
                "Codex GitHub MCP tool is specific to Codex",
            ),
            borg1: HarnessSupportStatus::Unsupported("Codex GitHub MCP tool is specific to Codex"),
            pi: HarnessSupportStatus::Unsupported("Codex GitHub MCP tool is specific to Codex"),
            deepseek_harness: HarnessSupportStatus::Unsupported(
                "Codex GitHub MCP tool is specific to Codex",
            ),
        },
        since: "0.11.0",
    },
    RuleSpec {
        code: "C301",
        id: "capture.file-write",
        config_key: "file-write",
        family: RuleFamily::Capture,
        summary: "Register a new file created outside any git repo via a harness write or patch tool.",
        criteria: MatchingCriteria {
            patterns: &[
                "Claude Code `Write` with `tool_response.type == \"create\"`",
                "Antigravity `write_file` / `write_to_file` without `Overwrite: true` or `Append: true`",
                "Codex `apply_patch` adding files (`*** Add File: <path>` or `A <path>`)",
                "OpenCode `write` when plugin pre-stat reports `existedBefore: false`",
            ],
            resolution: "Resolves absolute path (or joins relative path to absolute session `cwd`) and canonicalizes via `realpath`.",
            exclusions: &[
                "Updates/overwrites/appends or tools without a create-vs-update signal",
                "Files inside any git work tree (any ancestor holding `.git`)",
                "Session scratchpads (`/tmp/claude-*`, `$TMPDIR/opencode`), harness dirs (`~/.claude`, `~/.codex`, `~/.gemini`, `~/.local/share/muse`, `~/.local/share/opencode`, `~/.cache`, `~/Library/Caches`), and `recognize.file-exclude-prefixes`",
            ],
            verification: "Requires known HOME, verifies path passes FR-OBJ-9a exclusions and lies outside every git work tree.",
        },
        examples_match: &[
            "Write /tmp/audit-notes.md (create)",
            "apply_patch *** Add File: /tmp/pr-body.md",
            "write_file /Users/dev/notes/report.md (Overwrite=false)",
        ],
        examples_ignore: &[
            "Write /repo/src/lib.rs (inside git repo)",
            "Write /tmp/claude-501/.../scratchpad/plan.md (scratchpad)",
            "Write /tmp/audit-notes.md (update)",
        ],
        object_types: &["file"],
        default_state: RuleDefault::Capture(CaptureRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix {
            muse: HarnessSupportStatus::Unsupported(
                "Muse write_file payload lacks a create-vs-update flag",
            ),
            pi: HarnessSupportStatus::Unsupported("Pi write payload lacks a create-vs-update flag"),
            ..HarnessMatrix::ALL
        },
        since: "0.4.0",
    },
    RuleSpec {
        code: "C106",
        id: "capture.git-push-remote-branch",
        config_key: "git-push-remote-branch",
        family: RuleFamily::Capture,
        summary: "Opt-in: register a remote branch pushed via `git push [-u] <remote> <branch>`.",
        criteria: MatchingCriteria {
            patterns: &["git [-C <dir>] push [-u|--set-upstream] <remote> <branch|local:remote>"],
            resolution: "Resolves local repository from cwd / `git -C` and pairs `<remote>` with target ref `refs/heads/<branch>`.",
            exclusions: &[
                "`--delete`, `-d`, `:branch` (deletion pushes), `--dry-run` / `-n`, `--tags`, `--all`, `--mirror`",
                "Default pushes without explicit remote and branch name",
                "Failed commands or `||` lists",
            ],
            verification: "Confirms remote-tracking ref `refs/remotes/<remote>/<branch>` exists locally after push.",
        },
        examples_match: &[
            "git push -u origin feat/cache",
            "git -C /repo push origin HEAD:feat/remote-test",
        ],
        examples_ignore: &[
            "git push origin --delete feat/cache",
            "git push --dry-run -u origin feat/cache",
            "git push --tags",
        ],
        object_types: &["branch"],
        default_state: RuleDefault::Capture(CaptureRuleAction::Off),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "C107",
        id: "capture.git-clone",
        config_key: "git-clone",
        family: RuleFamily::Capture,
        summary: "Opt-in: register a cloned repository directory created outside any git repo via `git clone` or `gh repo clone`.",
        criteria: MatchingCriteria {
            patterns: &[
                "git clone [allow-listed flags] <url> [<directory>]",
                "gh repo clone <owner>/<repo> [<directory>] [-- <git-flags>]",
            ],
            resolution: "Uses explicit `<directory>` argument (or derives leaf name from `<url>`/`<repo>` without `.git`) resolved against effective cwd.",
            exclusions: &[
                "Clones created inside an existing git work tree or excluded prefix",
                "`--bare` or `--mirror` without a target dir, or unresolvable expansions",
            ],
            verification: "Confirms destination exists as a directory on disk outside any parent git work tree and outside excluded prefixes.",
        },
        examples_match: &[
            "git clone https://github.com/acme/web-app.git /tmp/web-app-review",
            "gh repo clone acme/cli-kit /tmp/cli-kit-review -- --depth 1",
        ],
        examples_ignore: &[
            "git clone https://github.com/acme/web-app.git /repo/vendor/sub",
            "git clone \"$URL\" \"$DEST\"",
        ],
        object_types: &["directory"],
        default_state: RuleDefault::Capture(CaptureRuleAction::Off),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "C302",
        id: "capture.shell-file-create",
        config_key: "shell-file-create",
        family: RuleFamily::Capture,
        summary: "Opt-in: register out-of-repo files/dirs created via shell `>`, `touch`, `tee`, or `mkdir`.",
        criteria: MatchingCriteria {
            patterns: &["<cmd> > <path> | tee <path> | touch <path> | mkdir [-p] <path>"],
            resolution: "Resolves literal path operands against effective cwd; off by default because agents create many throwaway temp files.",
            exclusions: &[
                "Any path inside a git work tree, `/tmp/claude-*` scratchpad, harness directory, or `recognize.file-exclude-prefixes`",
                "Unresolvable shell variables (`$TMP`, `$(mktemp)`) or globs",
            ],
            verification: "Verifies the target path exists on disk as a file or directory outside a Git repo and passes FR-OBJ-9a exclusions (does not prove this invocation created it).",
        },
        examples_match: &[
            "printf 'a,b\\n' > /tmp/export.csv",
            "mkdir -p /tmp/release-stage",
        ],
        examples_ignore: &[
            "printf 'x' > /repo/build.log",
            "tmp=$(mktemp) && echo hi > \"$tmp\"",
        ],
        object_types: &["file", "directory"],
        default_state: RuleDefault::Capture(CaptureRuleAction::Off),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "C401",
        id: "capture.cloud-cli",
        config_key: "cloud-cli",
        family: RuleFamily::Capture,
        summary: "Match configured `[recognize.cloud]` argv prefixes (passive skill hint; never auto-registers).",
        criteria: MatchingCriteria {
            patterns: &[
                "Any command whose static argv starts with a configured `[[recognize.cloud]] pattern`",
            ],
            resolution: "Matches static argv words after stripping leading `NAME=value` assignments.",
            exclusions: &[
                "Never auto-registers a `cloud` object because provider, account, region, and resource ID cannot be guessed statically",
                "Failed commands or `||` lists",
            ],
            verification: "Pure argv prefix match against `[recognize.cloud]` configuration.",
        },
        examples_match: &[
            "wrangler d1 create staging-db (with configured cloud pattern)",
            "limactl create sandbox (with configured cloud pattern)",
        ],
        examples_ignore: &["wrangler --version", "git status"],
        object_types: &["cloud"],
        default_state: RuleDefault::Capture(CaptureRuleAction::Hint),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.4.0",
    },
    // =========================================================================
    // Auto-Guard Rules (`PreToolUse` / `[guard.rules]`)
    // =========================================================================
    RuleSpec {
        code: "G301",
        id: "guard.rm",
        config_key: "rm",
        family: RuleFamily::Guard,
        summary: "Intercept raw `rm`, `rmdir`, or `unlink` targeting a tracked object.",
        criteria: MatchingCriteria {
            patterns: &[
                "rm [flags] <path>...",
                "rmdir [flags] <path>...",
                "unlink <path>",
            ],
            resolution: "Strips transparent wrappers (`sudo`, `env`, `command`, `nohup`, `nice`, `exec`, `builtin`, `timeout`), `basename`, compound keywords, and nested subshells/`sh -c` up to depth 4.",
            exclusions: &[
                "Quoted strings (`echo \"rm -rf /tmp/x\"`), comments, heredoc bodies, `command -v rm`",
                "Untracked paths outside `[deny]` (e.g. `rm -rf target/debug`)",
            ],
            verification: "Matches lexical/canonical path (and recursive ancestor match for `-r`/`-R`/`--recursive`) against outstanding `file`, `directory`, and `worktree` objects in SQLite.",
        },
        examples_match: &[
            "rm -rf /tmp/tracked-export.csv",
            "env -u TMPDIR /bin/rm -rf /tmp/tracked-wt",
            "sh -c 'rm -f /tmp/tracked-file'",
        ],
        examples_ignore: &[
            "rm -rf /repo/target/debug",
            "echo \"rm -rf /tmp/tracked-file\"",
            "command -v rm",
        ],
        object_types: &["file", "directory", "worktree"],
        default_state: RuleDefault::GuardInherit,
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.9.0",
    },
    RuleSpec {
        code: "G302",
        id: "guard.trash",
        config_key: "trash",
        family: RuleFamily::Guard,
        summary: "Intercept raw `trash <path>` or `mv <path> ~/.Trash` targeting a tracked object.",
        criteria: MatchingCriteria {
            patterns: &[
                "trash [flags] <path>...",
                "mv [flags] <path>... (~/.Trash|.../Trash)",
            ],
            resolution: "Strips transparent wrappers and resolves operands lexically against cwd/HOME; treats targets as recursive for directory/worktree matching.",
            exclusions: &[
                "Ordinary `mv` whose destination is not a Trash directory",
                "Untracked paths outside `[deny]`",
            ],
            verification: "Matches resolved path against outstanding tracked `file`, `directory`, and `worktree` objects (and `[deny]` when `guard.deny-list` is active).",
        },
        examples_match: &[
            "trash /tmp/tracked-notes.md",
            "mv /tmp/tracked-dir ~/.Trash/",
        ],
        examples_ignore: &["mv /tmp/a.txt /tmp/b.txt", "trash /tmp/untracked.log"],
        object_types: &["file", "directory", "worktree"],
        default_state: RuleDefault::GuardInherit,
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "G303",
        id: "guard.find-delete",
        config_key: "find-delete",
        family: RuleFamily::Guard,
        summary: "Intercept `find <path> ... -delete` or `-exec rm` targeting a tracked path or directory.",
        criteria: MatchingCriteria {
            patterns: &[
                "find [options] <starting-path>... [expressions] -delete",
                "find [options] <starting-path>... [expressions] (-exec|-execdir) (rm|rmdir|unlink) ...",
            ],
            resolution: "Extracts static starting paths before the first expression (`-name`, `!`, `(`) when `-delete` or `-exec`/`-execdir` `rm`/`rmdir`/`unlink` is present.",
            exclusions: &[
                "Read-only `find` without `-delete` or destructive `-exec`",
                "Dynamic variable roots or untracked directories",
            ],
            verification: "Matches each starting path recursively against outstanding tracked `file`, `directory`, and `worktree` objects (and `[deny]`).",
        },
        examples_match: &[
            "find /tmp/tracked-dir -type f -delete",
            "find /tmp/tracked-dir -name '*.tmp' -exec rm -rf {} +",
        ],
        examples_ignore: &[
            "find /tmp/tracked-dir -name '*.rs'",
            "find /repo/target -delete",
        ],
        object_types: &["file", "directory", "worktree"],
        default_state: RuleDefault::GuardInherit,
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "G305",
        id: "guard.script-delete",
        config_key: "script-delete",
        family: RuleFamily::Guard,
        summary: "Intercept inline Python/Node scripts deleting tracked or denied literal paths (`shutil.rmtree`, `Path.unlink`, `fs.rmSync`).",
        criteria: MatchingCriteria {
            patterns: &[
                "python[3] -c '...' / heredoc calling `shutil.rmtree`, `os.remove`, `os.unlink`, `os.rmdir`, `Path(...).unlink()`, or `Path(...).rmdir()`",
                "node -e '...' / heredoc calling `fs.rmSync`, `fs.unlinkSync`, or `fs.rmdirSync`",
            ],
            resolution: "Extracts literal string path arguments (including simple same-snippet `p = '/path'` / `Path('/path')` bindings) and resolves against cwd.",
            exclusions: &[
                "Dynamic/computed paths or strings that are not direct deletion calls (e.g. `rg` or tuple literals)",
                "Untracked paths outside `[deny]`",
            ],
            verification: "Matches resolved paths against outstanding tracked `file`, `directory`, and `worktree` objects (and `[deny]`).",
        },
        examples_match: &[
            "python3 -c 'from pathlib import Path; Path(\"/tmp/tracked.txt\").unlink()'",
            "node -e 'require(\"fs\").rmSync(\"/tmp/tracked-dir\", { recursive: true })'",
        ],
        examples_ignore: &[
            "python3 -c 'print(\"os.remove\")'",
            "python3 -c 'import shutil; shutil.rmtree(\"/tmp/untracked\")'",
        ],
        object_types: &["file", "directory", "worktree"],
        default_state: RuleDefault::GuardInherit,
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "G306",
        id: "guard.patch-delete",
        config_key: "patch-delete",
        family: RuleFamily::Guard,
        summary: "Intercept Codex `apply_patch` `*** Delete File:` operations targeting a tracked or denied path.",
        criteria: MatchingCriteria {
            patterns: &[
                "Codex `PreToolUse` for `apply_patch` containing `*** Delete File: <path>`",
            ],
            resolution: "Extracts every `*** Delete File:` header from the patch text and resolves relative paths against session `cwd`.",
            exclusions: &[
                "Patch additions/updates without `*** Delete File:`",
                "Untracked paths outside `[deny]`",
            ],
            verification: "Matches resolved paths against outstanding tracked `file`, `directory`, and `worktree` objects (and `[deny]`).",
        },
        examples_match: &["apply_patch *** Delete File: /tmp/tracked-notes.md"],
        examples_ignore: &["apply_patch *** Update File: /repo/src/lib.rs"],
        object_types: &["file", "directory", "worktree"],
        default_state: RuleDefault::GuardInherit,
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix {
            codex: HarnessSupportStatus::Supported,
            claude_code: HarnessSupportStatus::Unsupported("apply_patch is specific to Codex"),
            muse: HarnessSupportStatus::Unsupported("apply_patch is specific to Codex"),
            opencode: HarnessSupportStatus::Unsupported("apply_patch is specific to Codex"),
            antigravity: HarnessSupportStatus::Unsupported("apply_patch is specific to Codex"),
            borg1: HarnessSupportStatus::Unsupported("apply_patch is specific to Codex"),
            pi: HarnessSupportStatus::Unsupported("apply_patch is specific to Codex"),
            deepseek_harness: HarnessSupportStatus::Unsupported("apply_patch is specific to Codex"),
        },
        since: "0.11.0",
    },
    RuleSpec {
        code: "G101",
        id: "guard.git-worktree-remove",
        config_key: "git-worktree-remove",
        family: RuleFamily::Guard,
        summary: "Intercept raw `git worktree remove <path>` targeting a tracked worktree.",
        criteria: MatchingCriteria {
            patterns: &["git [-C <dir>] worktree remove [-f|--force] <path>"],
            resolution: "Follows `cd`, `git -C`, wrappers, and subshells; resolves worktree root via `realpath` and `git rev-parse --show-toplevel`.",
            exclusions: &[
                "Untracked worktrees",
                "`git worktree list` or `git worktree add`",
            ],
            verification: "Matches canonicalized path against outstanding tracked `worktree` objects in SQLite.",
        },
        examples_match: &[
            "git worktree remove ../app-fix",
            "git -C /repo worktree remove --force /tmp/wt-rev",
        ],
        examples_ignore: &["git worktree list", "brot object clean obj_1 --yes"],
        object_types: &["worktree"],
        default_state: RuleDefault::GuardInherit,
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.9.0",
    },
    RuleSpec {
        code: "G102",
        id: "guard.git-worktree-prune",
        config_key: "git-worktree-prune",
        family: RuleFamily::Guard,
        summary: "Warn or block `git worktree prune` when a tracked worktree in that repo is missing on disk.",
        criteria: MatchingCriteria {
            patterns: &["git [-C <dir>] worktree prune [flags]"],
            resolution: "Resolves repository `common_dir` from effective cwd / `git -C`.",
            exclusions: &[
                "`-n` / `--dry-run`",
                "Repositories with no outstanding tracked worktrees whose checkout directory is missing on disk",
            ],
            verification: "Checks outstanding `worktree` objects belonging to `<common_dir>` whose directory no longer exists on disk (about to lose git admin metadata).",
        },
        examples_match: &["git worktree prune", "git -C /repo worktree prune -v"],
        examples_ignore: &[
            "git worktree prune --dry-run",
            "git worktree prune (when all tracked worktrees exist on disk)",
        ],
        object_types: &["worktree"],
        default_state: RuleDefault::GuardWhenActive(GuardRuleAction::Warn),
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "G103",
        id: "guard.git-branch-delete",
        config_key: "git-branch-delete",
        family: RuleFamily::Guard,
        summary: "Intercept raw `git branch -d` / `-D` / `--delete` targeting a tracked local branch.",
        criteria: MatchingCriteria {
            patterns: &["git [-C <dir>] branch (-d|-D|--delete) <branch>..."],
            resolution: "Resolves `common_dir` from cwd / `git -C` and looks up `branch:<common_dir>#refs/heads/<branch>`.",
            exclusions: &[
                "`-r` / `--remotes` (remote-tracking prune)",
                "`git branch --list`",
                "Untracked branches",
            ],
            verification: "Matches canonical local branch locator against outstanding `branch` objects in SQLite.",
        },
        examples_match: &[
            "git branch -D feat/ui-polish",
            "git -C /repo branch --delete chore/a chore/b",
        ],
        examples_ignore: &["git branch -d -r origin/old", "git branch --list"],
        object_types: &["branch"],
        default_state: RuleDefault::GuardInherit,
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.9.0",
    },
    RuleSpec {
        code: "G104",
        id: "guard.git-push-delete",
        config_key: "git-push-delete",
        family: RuleFamily::Guard,
        summary: "Intercept raw remote branch deletion (`git push <remote> --delete <branch>` or `:<branch>`).",
        criteria: MatchingCriteria {
            patterns: &[
                "git [-C <dir>] push [flags] (-d|--delete) <remote> <branch>...",
                "git [-C <dir>] push [flags] <remote> :<branch>...",
            ],
            resolution: "Resolves repository `common_dir` and stripped `<remote>` URL from cwd / `git -C` and constructs canonical remote branch locator `branch:<common_dir>#refs/heads/<branch>@<remote>=<url>`.",
            exclusions: &[
                "`-n` / `--dry-run`",
                "Normal non-delete pushes",
                "Untracked remote branches",
            ],
            verification: "Matches remote branch locator against outstanding `branch` objects in SQLite.",
        },
        examples_match: &[
            "git push origin --delete feat/old-ui",
            "git -C /repo push origin :feat/old-ui",
        ],
        examples_ignore: &[
            "git push --dry-run origin --delete feat/old-ui",
            "git push -u origin feat/new-ui",
        ],
        object_types: &["branch"],
        default_state: RuleDefault::GuardInherit,
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "G201",
        id: "guard.gh-pr-close",
        config_key: "gh-pr-close",
        family: RuleFamily::Guard,
        summary: "Intercept raw `gh pr close <url-or-number>` targeting a tracked pull request.",
        criteria: MatchingCriteria {
            patterns: &["gh pr close [flags] <url|number|#number> [-R|--repo <owner/repo>]"],
            resolution: "Canonicalizes full PR URLs directly, or resolves numeric PR IDs using `-R`/`--repo` or local `remote.origin.url` (zero network calls).",
            exclusions: &[
                "Dynamic loop variables (`gh pr close $n`)",
                "Untracked pull requests",
            ],
            verification: "Matches canonical `pr:<url>` locator against outstanding `pr` objects in SQLite.",
        },
        examples_match: &[
            "gh pr close 44 -R acme/api-service --delete-branch",
            "gh pr close https://github.com/acme/api-service/pull/44",
        ],
        examples_ignore: &["gh pr view 44", "for n in 1 2; do gh pr close $n; done"],
        object_types: &["pr"],
        default_state: RuleDefault::GuardInherit,
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.9.0",
    },
    RuleSpec {
        code: "G202",
        id: "guard.gh-pr-merge-delete-branch",
        config_key: "gh-pr-merge-delete-branch",
        family: RuleFamily::Guard,
        summary: "Opt-in: intercept `gh pr merge ... --delete-branch` when the PR is tracked in `brot`.",
        criteria: MatchingCriteria {
            patterns: &["gh pr merge [flags] <url|number> (-d|--delete-branch)"],
            resolution: "Resolves PR URL/number via `-R`/`--repo` or local `remote.origin.url`; off (`ignore`) by default so normal PR merging is never disrupted unless opted in.",
            exclusions: &[
                "`--delete-branch=false`",
                "`gh pr merge` without `-d` / `--delete-branch`",
                "Untracked pull requests",
            ],
            verification: "Matches canonical `pr:<url>` against outstanding `pr` objects in SQLite.",
        },
        examples_match: &[
            "gh pr merge 44 --merge --delete-branch -R acme/api-service",
            "gh pr merge https://github.com/acme/api-service/pull/44 -d",
        ],
        examples_ignore: &[
            "gh pr merge 44 --merge --delete-branch=false",
            "gh pr merge 44 --squash",
        ],
        object_types: &["pr", "branch"],
        default_state: RuleDefault::GuardWhenActive(GuardRuleAction::Ignore),
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "G203",
        id: "guard.gh-api-delete-ref",
        config_key: "gh-api-delete-ref",
        family: RuleFamily::Guard,
        summary: "Intercept `gh api -X DELETE repos/<o>/<r>/git/refs/heads/<branch>` on tracked remote branches.",
        criteria: MatchingCriteria {
            patterns: &[
                "gh api (-X|--method) DELETE [/]repos/<owner>/<repo>/git/refs/heads/<branch>",
            ],
            resolution: "Matches static GitHub git-ref DELETE endpoints and resolves matching repo remote (`origin`) in local git metadata.",
            exclusions: &[
                "Non-DELETE `gh api` calls or non-`git/refs/heads/` endpoints (such as Actions variables)",
                "Unresolvable shell variable paths",
            ],
            verification: "Matches tracked remote `branch` objects whose remote URL matches `<owner>/<repo>` and ref matches `refs/heads/<branch>`.",
        },
        examples_match: &[
            "gh api -X DELETE repos/acme/web-app/git/refs/heads/feat/old",
            "gh api --method DELETE /repos/acme/web-app/git/refs/heads/perf/cache",
        ],
        examples_ignore: &[
            "gh api repos/acme/web-app/pulls/44",
            "gh api -X DELETE /repos/acme/web-app/actions/variables/FOO",
        ],
        object_types: &["branch"],
        default_state: RuleDefault::GuardWhenActive(GuardRuleAction::Warn),
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "G105",
        id: "guard.git-update-ref-delete",
        config_key: "git-update-ref-delete",
        family: RuleFamily::Guard,
        summary: "Intercept raw `git update-ref -d refs/heads/<branch>` targeting a tracked local branch.",
        criteria: MatchingCriteria {
            patterns: &["git [-C <dir>] update-ref -d refs/heads/<branch> [<oldvalue>]"],
            resolution: "Resolves `common_dir` from cwd / `git -C` and looks up `branch:<common_dir>#refs/heads/<branch>`.",
            exclusions: &[
                "Non-`refs/heads/` refs (such as tags or `refs/brot/backup/`)",
                "Non-delete `git update-ref` updates or untracked branches",
            ],
            verification: "Matches canonical local branch locator against outstanding `branch` objects in SQLite.",
        },
        examples_match: &["git update-ref -d refs/heads/feat/old"],
        examples_ignore: &[
            "git update-ref -d refs/tags/v0.1.0",
            "git update-ref refs/heads/feat/x HEAD",
        ],
        object_types: &["branch"],
        default_state: RuleDefault::GuardInherit,
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "G106",
        id: "guard.harness-worktree-remove",
        config_key: "harness-worktree-remove",
        family: RuleFamily::Guard,
        summary: "Intercept Claude Code's built-in `ExitWorktree` (`action: \"remove\"`) targeting a tracked worktree.",
        criteria: MatchingCriteria {
            patterns: &[
                "Claude Code `PreToolUse` for `ExitWorktree` with `tool_input.action == \"remove\"`",
            ],
            resolution: "Resolves target worktree from `tool_input.worktreePath` or session `cwd` (`git rev-parse --show-toplevel`).",
            exclusions: &[
                "`ExitWorktree` with `action: \"keep\"`",
                "Untracked worktrees",
            ],
            verification: "Matches canonicalized worktree root against outstanding tracked `worktree` objects in SQLite.",
        },
        examples_match: &["ExitWorktree { action: \"remove\" } inside tracked worktree"],
        examples_ignore: &["ExitWorktree { action: \"keep\" }"],
        object_types: &["worktree"],
        default_state: RuleDefault::GuardInherit,
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix {
            claude_code: HarnessSupportStatus::Supported,
            codex: HarnessSupportStatus::Unsupported("ExitWorktree is specific to Claude Code"),
            muse: HarnessSupportStatus::Unsupported("ExitWorktree is specific to Claude Code"),
            opencode: HarnessSupportStatus::Unsupported("ExitWorktree is specific to Claude Code"),
            antigravity: HarnessSupportStatus::Unsupported(
                "ExitWorktree is specific to Claude Code",
            ),
            borg1: HarnessSupportStatus::Unsupported("ExitWorktree is specific to Claude Code"),
            pi: HarnessSupportStatus::Unsupported("ExitWorktree is specific to Claude Code"),
            deepseek_harness: HarnessSupportStatus::Unsupported(
                "ExitWorktree is specific to Claude Code",
            ),
        },
        since: "0.11.0",
    },
    RuleSpec {
        code: "G204",
        id: "guard.gh-api-pr-close",
        config_key: "gh-api-pr-close",
        family: RuleFamily::Guard,
        summary: "Intercept REST `gh api -X PATCH repos/<o>/<r>/pulls/<n> -f state=closed` targeting a tracked PR.",
        criteria: MatchingCriteria {
            patterns: &[
                "gh api (-X|--method) PATCH repos/<owner>/<repo>/pulls/<number> (-f|-F|--field|--raw-field) state=closed",
            ],
            resolution: "Constructs canonical PR URL `https://github.com/<owner>/<repo>/pull/<number>` locally with zero network calls.",
            exclusions: &["Non-PATCH calls, PATCH calls without `state=closed`, or untracked PRs"],
            verification: "Matches canonical PR locator against outstanding `pr` objects in SQLite.",
        },
        examples_match: &["gh api -X PATCH repos/acme/cli-kit/pulls/42 -f state=closed"],
        examples_ignore: &["gh api -X PATCH repos/acme/cli-kit/pulls/42 -f title=new-title"],
        object_types: &["pr"],
        default_state: RuleDefault::GuardInherit,
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "G205",
        id: "guard.mcp-pr-close",
        config_key: "mcp-pr-close",
        family: RuleFamily::Guard,
        summary: "Intercept Codex `mcp__codex_apps__github_update_pull_request` closing a tracked PR (`state: \"closed\"`).",
        criteria: MatchingCriteria {
            patterns: &[
                "Codex `PreToolUse` for `mcp__codex_apps__github_update_pull_request` with `state == \"closed\"`",
            ],
            resolution: "Constructs canonical PR URL from `tool_input.owner`/`repo`/`pull_number` (or `url`) locally.",
            exclusions: &["Updates without `state: \"closed\"` or untracked PRs"],
            verification: "Matches canonical PR locator against outstanding `pr` objects in SQLite.",
        },
        examples_match: &[
            "mcp__codex_apps__github_update_pull_request { owner: \"acme\", repo: \"web-app\", pull_number: 42, state: \"closed\" }",
        ],
        examples_ignore: &["mcp__codex_apps__github_update_pull_request { state: \"open\" }"],
        object_types: &["pr"],
        default_state: RuleDefault::GuardInherit,
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix {
            codex: HarnessSupportStatus::Supported,
            claude_code: HarnessSupportStatus::Unsupported(
                "Codex GitHub MCP tool is specific to Codex",
            ),
            muse: HarnessSupportStatus::Unsupported("Codex GitHub MCP tool is specific to Codex"),
            opencode: HarnessSupportStatus::Unsupported(
                "Codex GitHub MCP tool is specific to Codex",
            ),
            antigravity: HarnessSupportStatus::Unsupported(
                "Codex GitHub MCP tool is specific to Codex",
            ),
            borg1: HarnessSupportStatus::Unsupported("Codex GitHub MCP tool is specific to Codex"),
            pi: HarnessSupportStatus::Unsupported("Codex GitHub MCP tool is specific to Codex"),
            deepseek_harness: HarnessSupportStatus::Unsupported(
                "Codex GitHub MCP tool is specific to Codex",
            ),
        },
        since: "0.11.0",
    },
    RuleSpec {
        code: "G304",
        id: "guard.deny-list",
        config_key: "deny-list",
        family: RuleFamily::Guard,
        summary: "Intercept any recognized raw path delete targeting `[deny]` paths/prefixes or `brot`-managed directories.",
        criteria: MatchingCriteria {
            patterns: &[
                "Any path target from `guard.rm`, `guard.trash`, `guard.find-delete`, or `guard.git-worktree-remove`",
            ],
            resolution: "Evaluates written and canonicalized paths against the effective `DenyList` (`[deny].paths`, `[deny].prefixes`, `brot` data/quarantine dirs, system roots).",
            exclusions: &["Non-path delete targets (`branch`, `pr`)"],
            verification: "Checks `DenyList::matches_target` locally even when the path is NOT tracked in SQLite.",
        },
        examples_match: &[
            "rm -rf /protected/secrets.env (when /protected is in [deny].prefixes)",
            "rm -rf ~/.local/share/brot",
        ],
        examples_ignore: &["rm -rf /repo/target/debug"],
        object_types: &["file", "directory", "worktree"],
        default_state: RuleDefault::GuardInherit,
        project_policy: ProjectPolicy::TightenOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.9.0",
    },
    // =========================================================================
    // Auto-Close Capture Rules (`PostToolUse` / `[close.rules]`)
    // =========================================================================
    RuleSpec {
        code: "X101",
        id: "close.git-worktree-remove",
        config_key: "git-worktree-remove",
        family: RuleFamily::Close,
        summary: "Record a tracked linked worktree as `cleaned` after `git worktree remove` succeeds.",
        criteria: MatchingCriteria {
            patterns: &["git [-C <dir>] worktree remove [-f|--force] <path>"],
            resolution: "Resolves relative paths against `cwd`/`cd`/`git -C` and matches normalized/canonical worktree roots.",
            exclusions: &[
                "Failed commands",
                "Untracked worktrees",
                "Worktrees still present on disk or in `git worktree list`",
            ],
            verification: "Locally verifies the checkout path is absent and no longer listed by `git worktree list` (`close_verified = verified`).",
        },
        examples_match: &[
            "git worktree remove ../wt-feature",
            "git -C /repo worktree remove --force /tmp/wt",
        ],
        examples_ignore: &["git worktree list", "git worktree add ../wt-feature main"],
        object_types: &["worktree"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "X102",
        id: "close.git-branch-delete",
        config_key: "git-branch-delete",
        family: RuleFamily::Close,
        summary: "Record a tracked local branch as `cleaned` after `git branch -d/-D/--delete` succeeds.",
        criteria: MatchingCriteria {
            patterns: &["git [-C <dir>] branch (-d|-D|--delete) <branch>..."],
            resolution: "Resolves `common_dir` from `cwd`/`git -C` and matches `branch:<common_dir>#refs/heads/<branch>`.",
            exclusions: &[
                "Failed commands",
                "Remote-tracking flags (`-r`/`--remotes`/`-a`/`--all`)",
                "Untracked branches",
                "Branches still present in `refs/heads/`",
            ],
            verification: "Locally verifies `refs/heads/<branch>` no longer exists in git (`close_verified = verified`).",
        },
        examples_match: &["git branch -d feat/done", "git branch -D tmp/a tmp/b"],
        examples_ignore: &["git branch -a", "git branch -dr origin/feat/done"],
        object_types: &["branch"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "X103",
        id: "close.git-worktree-prune",
        config_key: "git-worktree-prune",
        family: RuleFamily::Close,
        summary: "Record tracked missing worktrees in a repo as `cleaned` after `git worktree prune` succeeds.",
        criteria: MatchingCriteria {
            patterns: &["git [-C <dir>] worktree prune [--expire ...]"],
            resolution: "Resolves `common_dir` from `cwd`/`git -C` and checks tracked `worktree` objects in that repository.",
            exclusions: &[
                "`git worktree prune --dry-run` / `-n`",
                "Failed commands",
                "Worktrees still present on disk or in `git worktree list`",
            ],
            verification: "Locally verifies each candidate worktree path is absent and absent from `git worktree list` (`close_verified = verified`).",
        },
        examples_match: &[
            "git worktree prune",
            "git -C /repo worktree prune --verbose",
        ],
        examples_ignore: &["git worktree prune --dry-run", "git worktree prune -n"],
        object_types: &["worktree"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "X104",
        id: "close.git-push-delete",
        config_key: "git-push-delete",
        family: RuleFamily::Close,
        summary: "Record a tracked remote branch as `cleaned` after `git push <remote> --delete <branch>` or `:<branch>` succeeds.",
        criteria: MatchingCriteria {
            patterns: &[
                "git [-C <dir>] push <remote> (-d|--delete) <branch>...",
                "git [-C <dir>] push <remote> :<branch>",
            ],
            resolution: "Resolves `common_dir` and matches `branch:<common_dir>#refs/heads/<branch>@<remote>=<url>`.",
            exclusions: &[
                "`--dry-run` / `-n`",
                "Failed commands",
                "Codex responses showing git push errors",
                "Untracked remote branches",
            ],
            verification: "Zero network in hooks (`NFR-2`): marks `close_verified = unverified` for one-shot reconcile verification.",
        },
        examples_match: &[
            "git push origin --delete feat/merged",
            "git push origin :feat/merged",
        ],
        examples_ignore: &[
            "git push origin --delete --dry-run feat/merged",
            "git push origin feat/new",
        ],
        object_types: &["branch"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "X105",
        id: "close.git-update-ref-delete",
        config_key: "git-update-ref-delete",
        family: RuleFamily::Close,
        summary: "Record a tracked local branch as `cleaned` after `git update-ref -d refs/heads/<branch>` succeeds.",
        criteria: MatchingCriteria {
            patterns: &["git [-C <dir>] update-ref -d refs/heads/<branch> [<oldvalue>]"],
            resolution: "Resolves `common_dir` from `cwd`/`git -C` and matches `branch:<common_dir>#refs/heads/<branch>`.",
            exclusions: &[
                "Non-`refs/heads/` refs",
                "Failed commands",
                "Ref still present in git",
            ],
            verification: "Locally verifies `refs/heads/<branch>` no longer exists in git (`close_verified = verified`).",
        },
        examples_match: &["git update-ref -d refs/heads/feat/old"],
        examples_ignore: &[
            "git update-ref -d refs/tags/v0.1.0",
            "git update-ref refs/heads/feat/x HEAD",
        ],
        object_types: &["branch"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "X106",
        id: "close.harness-worktree-remove",
        config_key: "harness-worktree-remove",
        family: RuleFamily::Close,
        summary: "Record a tracked worktree as `cleaned` after Claude Code's `ExitWorktree` (`action: \"remove\"`) succeeds.",
        criteria: MatchingCriteria {
            patterns: &[
                "Claude Code `PostToolUse` for `ExitWorktree` with `tool_input.action == \"remove\"`",
            ],
            resolution: "Resolves target worktree path from `tool_input.worktreePath`, `tool_response.worktreePath`, or session `cwd`.",
            exclusions: &[
                "`ExitWorktree` with `action: \"keep\"`",
                "Failed calls",
                "Worktree still present on disk or in git",
            ],
            verification: "Locally verifies the worktree path is absent and not listed by `git worktree list` (`close_verified = verified`).",
        },
        examples_match: &["ExitWorktree { action: \"remove\" } inside tracked worktree"],
        examples_ignore: &["ExitWorktree { action: \"keep\" }"],
        object_types: &["worktree"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix {
            claude_code: HarnessSupportStatus::Supported,
            codex: HarnessSupportStatus::Unsupported("ExitWorktree is specific to Claude Code"),
            muse: HarnessSupportStatus::Unsupported("ExitWorktree is specific to Claude Code"),
            opencode: HarnessSupportStatus::Unsupported("ExitWorktree is specific to Claude Code"),
            antigravity: HarnessSupportStatus::Unsupported(
                "ExitWorktree is specific to Claude Code",
            ),
            borg1: HarnessSupportStatus::Unsupported("ExitWorktree is specific to Claude Code"),
            pi: HarnessSupportStatus::Unsupported("ExitWorktree is specific to Claude Code"),
            deepseek_harness: HarnessSupportStatus::Unsupported(
                "ExitWorktree is specific to Claude Code",
            ),
        },
        since: "0.11.0",
    },
    RuleSpec {
        code: "X201",
        id: "close.gh-pr-close",
        config_key: "gh-pr-close",
        family: RuleFamily::Close,
        summary: "Record a tracked PR as `cleaned` after `gh pr close` succeeds.",
        criteria: MatchingCriteria {
            patterns: &["gh pr close [-R|--repo <owner/repo>] <pr-url-or-number>"],
            resolution: "Resolves canonical PR URL from the argument, `-R/--repo`, or local git `origin` remote.",
            exclusions: &[
                "Failed commands",
                "Codex responses showing gh/GitHub errors",
                "Untracked PRs",
            ],
            verification: "Zero network in hooks (`NFR-2`): marks `close_verified = unverified` for one-shot reconcile verification.",
        },
        examples_match: &[
            "gh pr close 42",
            "gh pr close https://github.com/acme/app/pull/42",
        ],
        examples_ignore: &["gh pr view 42", "gh pr list"],
        object_types: &["pr"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "X202",
        id: "close.gh-pr-merge",
        config_key: "gh-pr-merge",
        family: RuleFamily::Close,
        summary: "Record a tracked PR as `cleaned` after `gh pr merge` succeeds (with or without `--delete-branch`).",
        criteria: MatchingCriteria {
            patterns: &[
                "gh pr merge [-R|--repo <owner/repo>] [--squash|--merge|--rebase] [-d|--delete-branch] <pr-url-or-number>",
            ],
            resolution: "Resolves canonical PR URL from the argument, `-R/--repo`, or local git `origin` remote.",
            exclusions: &[
                "Failed commands",
                "`--auto` / `--disable-auto` queue toggles",
                "Codex responses showing merge errors",
                "Untracked PRs",
            ],
            verification: "Zero network in hooks (`NFR-2`): marks `close_verified = unverified` for one-shot reconcile verification.",
        },
        examples_match: &[
            "gh pr merge 42 --squash",
            "gh pr merge https://github.com/acme/app/pull/42 --merge --delete-branch",
        ],
        examples_ignore: &["gh pr merge 42 --auto", "gh pr status"],
        object_types: &["pr"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "X203",
        id: "close.gh-api-delete-ref",
        config_key: "gh-api-delete-ref",
        family: RuleFamily::Close,
        summary: "Record a tracked remote branch as `cleaned` after `gh api -X DELETE repos/<o>/<r>/git/refs/heads/<branch>` succeeds.",
        criteria: MatchingCriteria {
            patterns: &["gh api (-X|--method) DELETE repos/<owner>/<repo>/git/refs/heads/<branch>"],
            resolution: "Matches `<owner>/<repo>` against the local `origin` remote and resolves `branch:<common_dir>#refs/heads/<branch>@origin=<url>`.",
            exclusions: &[
                "Non-DELETE calls",
                "Non-`heads/` refs",
                "Failed commands",
                "Untracked remote branches",
            ],
            verification: "Zero network in hooks (`NFR-2`): marks `close_verified = unverified` for one-shot reconcile verification.",
        },
        examples_match: &["gh api -X DELETE repos/acme/app/git/refs/heads/feat/merged"],
        examples_ignore: &["gh api repos/acme/app/git/refs/heads/feat/merged"],
        object_types: &["branch"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "X204",
        id: "close.gh-api-pr-close",
        config_key: "gh-api-pr-close",
        family: RuleFamily::Close,
        summary: "Record a tracked PR as `cleaned` after `gh api -X PATCH repos/<o>/<r>/pulls/<n> -f state=closed` succeeds.",
        criteria: MatchingCriteria {
            patterns: &[
                "gh api (-X|--method) PATCH repos/<owner>/<repo>/pulls/<number> (-f|-F|--field|--raw-field) state=closed",
            ],
            resolution: "Constructs canonical PR URL `https://github.com/<owner>/<repo>/pull/<number>` locally with zero network calls.",
            exclusions: &[
                "Non-PATCH calls",
                "PATCH calls without `state=closed`",
                "Failed commands",
                "Untracked PRs",
            ],
            verification: "Zero network in hooks (`NFR-2`): marks `close_verified = unverified` for one-shot reconcile verification.",
        },
        examples_match: &["gh api -X PATCH repos/acme/app/pulls/42 -f state=closed"],
        examples_ignore: &["gh api -X PATCH repos/acme/app/pulls/42 -f title=updated"],
        object_types: &["pr"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "X205",
        id: "close.mcp-pr-close",
        config_key: "mcp-pr-close",
        family: RuleFamily::Close,
        summary: "Record a tracked PR as `cleaned` after Codex `mcp__codex_apps__github_update_pull_request` (`state: \"closed\"`) succeeds.",
        criteria: MatchingCriteria {
            patterns: &[
                "Codex `PostToolUse` for `mcp__codex_apps__github_update_pull_request` with `state == \"closed\"`",
            ],
            resolution: "Constructs canonical PR URL from `tool_input.owner`/`repo`/`pull_number` (or `url`) locally.",
            exclusions: &[
                "Updates without `state: \"closed\"`",
                "Failed calls or error responses",
                "Untracked PRs",
            ],
            verification: "Zero network in hooks (`NFR-2`): marks `close_verified = unverified` for one-shot reconcile verification.",
        },
        examples_match: &[
            "mcp__codex_apps__github_update_pull_request { owner: \"acme\", repo: \"web-app\", pull_number: 42, state: \"closed\" }",
        ],
        examples_ignore: &["mcp__codex_apps__github_update_pull_request { state: \"open\" }"],
        object_types: &["pr"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix {
            codex: HarnessSupportStatus::Supported,
            claude_code: HarnessSupportStatus::Unsupported(
                "Codex GitHub MCP tool is specific to Codex",
            ),
            muse: HarnessSupportStatus::Unsupported("Codex GitHub MCP tool is specific to Codex"),
            opencode: HarnessSupportStatus::Unsupported(
                "Codex GitHub MCP tool is specific to Codex",
            ),
            antigravity: HarnessSupportStatus::Unsupported(
                "Codex GitHub MCP tool is specific to Codex",
            ),
            borg1: HarnessSupportStatus::Unsupported("Codex GitHub MCP tool is specific to Codex"),
            pi: HarnessSupportStatus::Unsupported("Codex GitHub MCP tool is specific to Codex"),
            deepseek_harness: HarnessSupportStatus::Unsupported(
                "Codex GitHub MCP tool is specific to Codex",
            ),
        },
        since: "0.11.0",
    },
    RuleSpec {
        code: "X301",
        id: "close.rm",
        config_key: "rm",
        family: RuleFamily::Close,
        summary: "Record tracked files, directories, or worktrees as `cleaned` after `rm`, `rmdir`, or `unlink` removes them.",
        criteria: MatchingCriteria {
            patterns: &[
                "rm [flags] <path>...",
                "rmdir [flags] <path>...",
                "unlink <path>",
            ],
            resolution: "Resolves paths against `cwd`/`cd`/`~` and matches tracked `file`, `directory`, and `worktree` locators (including descendants under `-r`/`-R`/`--recursive`).",
            exclusions: &[
                "Failed commands",
                "Untracked paths",
                "Paths still present on disk (`lstat` exists)",
            ],
            verification: "Locally verifies each matched path is absent on disk (`lstat == None`) before marking `cleaned` (`close_verified = verified`).",
        },
        examples_match: &["rm scratch.txt", "rm -rf /tmp/staging-dir"],
        examples_ignore: &["echo rm scratch.txt", "ls scratch.txt"],
        object_types: &["file", "directory", "worktree"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "X302",
        id: "close.trash",
        config_key: "trash",
        family: RuleFamily::Close,
        summary: "Record tracked files, directories, or worktrees as `cleaned` after `trash` or `mv ... ~/.Trash` removes them.",
        criteria: MatchingCriteria {
            patterns: &["trash [flags] <path>...", "mv [flags] <path>... ~/.Trash"],
            resolution: "Resolves source paths against `cwd`/`cd`/`~` recursively against tracked paths.",
            exclusions: &[
                "Failed commands",
                "Regular `mv` not targeting Trash",
                "Paths still present on disk",
            ],
            verification: "Locally verifies each matched path is absent on disk (`close_verified = verified`).",
        },
        examples_match: &["trash scratch.txt", "mv old-dir ~/.Trash/"],
        examples_ignore: &["mv scratch.txt renamed.txt"],
        object_types: &["file", "directory", "worktree"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "X303",
        id: "close.find-delete",
        config_key: "find-delete",
        family: RuleFamily::Close,
        summary: "Record tracked files or directories as `cleaned` after `find ... -delete` or `-exec rm` removes them.",
        criteria: MatchingCriteria {
            patterns: &[
                "find <path>... [predicates] -delete",
                "find <path>... [predicates] -exec rm ... ;",
            ],
            resolution: "Resolves starting search paths and checks tracked descendants under those roots.",
            exclusions: &[
                "`find` without `-delete` / `-exec rm`",
                "Failed commands",
                "Paths still present on disk",
            ],
            verification: "Locally verifies each matched tracked descendant is absent on disk (`close_verified = verified`).",
        },
        examples_match: &[
            "find /tmp/work -name '*.tmp' -delete",
            "find /tmp/work -exec rm -f {} +",
        ],
        examples_ignore: &["find /tmp/work -name '-delete' -print"],
        object_types: &["file", "directory", "worktree"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "X304",
        id: "close.script-delete",
        config_key: "script-delete",
        family: RuleFamily::Close,
        summary: "Record tracked paths as `cleaned` after inline Python/Node delete scripts remove them.",
        criteria: MatchingCriteria {
            patterns: &[
                "python3 -c \"... os.remove/os.unlink/shutil.rmtree/Path(...).unlink('<path>') ...\"",
                "node -e \"... fs.rmSync/fs.unlinkSync('<path>') ...\"",
            ],
            resolution: "Extracts static literal path arguments from inline script snippets and resolves against `cwd`.",
            exclusions: &[
                "Dynamic variables/expressions",
                "Failed commands",
                "Paths still present on disk",
            ],
            verification: "Locally verifies each matched path is absent on disk (`close_verified = verified`).",
        },
        examples_match: &[
            "python3 -c \"import shutil; shutil.rmtree('/tmp/scratch')\"",
            "node -e \"require('fs').unlinkSync('scratch.txt')\"",
        ],
        examples_ignore: &["python3 -c \"print('hello')\""],
        object_types: &["file", "directory", "worktree"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "X305",
        id: "close.patch-delete",
        config_key: "patch-delete",
        family: RuleFamily::Close,
        summary: "Record tracked files as `cleaned` after Codex `apply_patch` removes them (`*** Delete File:`).",
        criteria: MatchingCriteria {
            patterns: &[
                "Codex `PostToolUse` for `apply_patch` containing `*** Delete File: <path>` headers",
            ],
            resolution: "Resolves patch paths against session `cwd` and matches tracked `file` objects.",
            exclusions: &[
                "`apply_patch` with only Add/Update headers",
                "Failed calls",
                "Files still present on disk",
            ],
            verification: "Locally verifies each deleted file path is absent on disk (`close_verified = verified`).",
        },
        examples_match: &["apply_patch with `*** Delete File: scratch/old.txt`"],
        examples_ignore: &["apply_patch with `*** Update File: src/main.rs`"],
        object_types: &["file"],
        default_state: RuleDefault::Close(CloseRuleAction::On),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix {
            codex: HarnessSupportStatus::Supported,
            claude_code: HarnessSupportStatus::Unsupported("apply_patch is specific to Codex"),
            muse: HarnessSupportStatus::Unsupported("apply_patch is specific to Codex"),
            opencode: HarnessSupportStatus::Unsupported("apply_patch is specific to Codex"),
            antigravity: HarnessSupportStatus::Unsupported("apply_patch is specific to Codex"),
            borg1: HarnessSupportStatus::Unsupported("apply_patch is specific to Codex"),
            pi: HarnessSupportStatus::Unsupported("apply_patch is specific to Codex"),
            deepseek_harness: HarnessSupportStatus::Unsupported("apply_patch is specific to Codex"),
        },
        since: "0.11.0",
    },
    // =========================================================================
    // Parser Normalization Rules (`[recognize.parse]`)
    // =========================================================================
    RuleSpec {
        code: "P101",
        id: "parse.abs-bin-path",
        config_key: "abs-bin-path",
        family: RuleFamily::Parse,
        summary: "Recognize absolute-path `git` and `gh` invocations (e.g. `/usr/bin/git`, `/opt/homebrew/bin/gh`) during auto-capture.",
        criteria: MatchingCriteria {
            patterns: &["/<path>/git <subcommand>...", "/<path>/gh pr create ..."],
            resolution: "Matches `basename(argv[0])` against `git` and `gh` (matching `pre-tool` delete recognition).",
            exclusions: &["Relative `./git` or wrapper scripts whose basename is not `git`/`gh`"],
            verification: "Downstream candidates still undergo full `filter_candidates` disk/git checks.",
        },
        examples_match: &[
            "/usr/bin/git worktree add -b fix/help /tmp/wt main",
            "/opt/homebrew/bin/gh pr create --fill",
        ],
        examples_ignore: &["./scripts/my-git-helper worktree add /tmp/wt"],
        object_types: &["worktree", "branch", "pr"],
        default_state: RuleDefault::Parse(true),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "P102",
        id: "parse.shell-wrapper",
        config_key: "shell-wrapper",
        family: RuleFamily::Parse,
        summary: "Unwrap `sh -c '...'` / `bash -lc '...'` / `zsh -c '...'` scripts during auto-capture (up to depth 4).",
        criteria: MatchingCriteria {
            patterns: &["(sh|bash|zsh|dash) [-l|-e|-u|-o <opt>]* -c '<script>'"],
            resolution: "Recursively scans static single-string `-c` payloads up to depth 4 while preserving cwd, home, and stdout.",
            exclusions: &["Dynamic `-c \"$CMD\"` scripts or nesting deeper than 4 levels"],
            verification: "Downstream candidates still undergo full `filter_candidates` disk/git checks.",
        },
        examples_match: &[
            "bash -lc 'git worktree add -b feat/wrapped /tmp/wt main'",
            "sh -c 'git checkout -b feat/test'",
        ],
        examples_ignore: &["bash -c \"$DYNAMIC_SCRIPT\""],
        object_types: &["worktree", "branch", "pr"],
        default_state: RuleDefault::Parse(true),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "P103",
        id: "parse.pr-trailing-hint",
        config_key: "pr-trailing-hint",
        family: RuleFamily::Parse,
        summary: "Allow multiline `hint:` blocks, `gh` upgrade notices, and read-only filter pipes (`| tail`/`| head`/`| grep`) on `gh pr create` / `gh api`.",
        criteria: MatchingCriteria {
            patterns: &[
                "<canonical-pr-url>\\nhint: <advisory block...>",
                "gh pr create ... 2>&1 | (tail|head|grep|jq) ...",
            ],
            resolution: "Strips multiline indented `hint:` blocks and `gh` upgrade notices from stdout, and allows read-only output filter pipes after PR-creating commands.",
            exclusions: &[
                "Arbitrary non-hint trailing text (e.g. `done` from another command)",
                "Multiple distinct PR URLs or `already exists` output",
            ],
            verification: "Still requires unredirected final stdout and exactly one canonical PR URL.",
        },
        examples_match: &[
            "https://github.com/acme/api-service/pull/3\\nhint: if you need to wait...\\n    gh event listen ...",
            "gh pr create --fill 2>&1 | tail -n 1",
        ],
        examples_ignore: &["https://github.com/acme/api-service/pull/3\\ndone"],
        object_types: &["pr"],
        default_state: RuleDefault::Parse(true),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "P104",
        id: "parse.multiline-errexit-cd",
        config_key: "multiline-errexit-cd",
        family: RuleFamily::Parse,
        summary: "Carry `cd <dir>` across newlines when `set -e`, `set -euo pipefail`, or `set -o errexit` is active.",
        criteria: MatchingCriteria {
            patterns: &["set (-e[u][o pipefail]|-o errexit)\\ncd <dir>\\ngit ..."],
            resolution: "Tracks `errexit` enabled by `set -e` / `set -o errexit` (cleared by `set +e` / `set +o errexit`); when active, a failed `cd` aborts the script, so subsequent lines safely inherit the resolved `cwd`.",
            exclusions: &[
                "Scripts without `set -e` (unless `parse.seq-cd` is also enabled)",
                "`cd` inside `||` lists or pipelines",
            ],
            verification: "Downstream candidates still undergo full `filter_candidates` disk/git checks.",
        },
        examples_match: &[
            "set -euo pipefail\\ncd /repo\\ngit checkout -b feat/check",
            "set -o errexit\\ncd /repo\\ngit checkout -b feat/check",
        ],
        examples_ignore: &["cd /repo || true\\ngit checkout -b feat/check"],
        object_types: &["worktree", "branch", "pr"],
        default_state: RuleDefault::Parse(true),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "P105",
        id: "parse.static-var-assign",
        config_key: "static-var-assign",
        family: RuleFamily::Parse,
        summary: "Propagate same-command literal `NAME=value` assignments (and static literal `for` loops in guards) into `$NAME` / `${NAME}`.",
        criteria: MatchingCriteria {
            patterns: &[
                "P=/repo; W=/wt; git -C \"$P\" worktree add \"$W\"",
                "for n in 118 119; do gh pr close $n -R acme/app; done",
            ],
            resolution: "Tracks up to 32 literal scalar assignments per command (invalidated on dynamic reassignment) and expands simple `$NAME`/`${NAME}` outside single quotes.",
            exclusions: &[
                "Unknown environment variables (`$CARGO_TARGET_DIR`), command substitutions (`$(...)`), globs, or `${VAR:-default}`",
            ],
            verification: "Downstream capture/guard rules still verify targets against disk/SQLite.",
        },
        examples_match: &[
            "B=/repo; W=/tmp/wt; git -C \"$B\" worktree remove \"$W\"",
            "branch=feat/old; git branch -d -- \"$branch\"",
        ],
        examples_ignore: &[
            "rm -rf \"$CARGO_TARGET_DIR\"",
            "WT=$(mktemp -d); git worktree add \"$WT\"",
        ],
        object_types: &["worktree", "branch", "pr", "file", "directory"],
        default_state: RuleDefault::Parse(true),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "P106",
        id: "parse.seq-cd",
        config_key: "seq-cd",
        family: RuleFamily::Parse,
        summary: "Carry `cd <dir>` across `;` and newlines during capture without requiring `set -e`.",
        criteria: MatchingCriteria {
            patterns: &[
                "cd <dir>; git worktree add ../wt -b feat/x",
                "cd <dir>\\ngit switch -c feat/x",
            ],
            resolution: "Persists resolved `cwd` across sequential `;`/newline lists outside `||` and background `&`, matching pre-tool delete parsing.",
            exclusions: &["`cd` inside `||` lists, background `&`, or pipelines"],
            verification: "Downstream `filter_candidates` confirms every candidate exists on disk in the resolved repo.",
        },
        examples_match: &["cd /repo; git worktree add ../wt -b feat/x"],
        examples_ignore: &["cd /repo || true; git switch -c feat/x"],
        object_types: &["worktree", "branch", "pr", "file", "directory"],
        default_state: RuleDefault::Parse(true),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
    RuleSpec {
        code: "P107",
        id: "parse.cmd-wrappers",
        config_key: "cmd-wrappers",
        family: RuleFamily::Parse,
        summary: "Strip transparent wrappers (`env`, `command`, `nohup`, `nice`, `time`, `sudo`, `timeout`) and recover after sibling subshells during capture.",
        criteria: MatchingCriteria {
            patterns: &[
                "env [VAR=val] git worktree add ...",
                "( [ -d app ] || gh repo clone acme/app ) && cd app && git worktree add ...",
            ],
            resolution: "Strips wrapper commands (honoring `env -C` and `GIT_DIR` overrides) and lets capture continue past sibling `( ... )` subshells.",
            exclusions: &["`command -v`/`-V` queries or `env -S`"],
            verification: "Downstream candidates still undergo full `filter_candidates` disk/git checks.",
        },
        examples_match: &[
            "env XDG_CACHE_HOME=/tmp/c gh pr create --fill",
            "( true ) && git checkout -b feat/after-subshell",
        ],
        examples_ignore: &["command -v git", "env GIT_DIR=/other git branch x"],
        object_types: &["worktree", "branch", "pr", "file", "directory"],
        default_state: RuleDefault::Parse(true),
        project_policy: ProjectPolicy::UserOrSystemOnly,
        harnesses: HarnessMatrix::ALL,
        since: "0.11.0",
    },
];

/// Every built-in rule in the central registry.
#[must_use]
pub const fn all_rules() -> &'static [RuleSpec] {
    RULES
}

/// Find a rule by fixed code (`"G104"` / `"g104"`), full ID
/// (`"guard.git-push-delete"`), or unique short config key (`"git-push-delete"`).
#[must_use]
pub fn find_rule(code_or_name: &str) -> Option<&'static RuleSpec> {
    if let Some(exact) = RULES
        .iter()
        .find(|r| r.code.eq_ignore_ascii_case(code_or_name) || r.id == code_or_name)
    {
        return Some(exact);
    }
    let mut matches = RULES.iter().filter(|r| r.config_key == code_or_name);
    let first = matches.next()?;
    if matches.next().is_some() {
        None
    } else {
        Some(first)
    }
}

/// Find a rule in `family` by fixed code (`"G104"` / `"g104"`), full ID
/// (`"guard.git-push-delete"`), or short config key (`"git-push-delete"`).
#[must_use]
pub fn find_by_family_key(family: RuleFamily, key_or_code: &str) -> Option<&'static RuleSpec> {
    RULES.iter().find(|r| {
        r.family == family
            && (r.config_key == key_or_code
                || r.code.eq_ignore_ascii_case(key_or_code)
                || r.id == key_or_code)
    })
}

/// All built-in rules whose short `config_key` equals `key` (used to detect
/// cross-family ambiguity such as `"rm"` matching both `G301` and `X301`).
#[must_use]
pub fn find_rules_by_key(key: &str) -> Vec<&'static RuleSpec> {
    RULES.iter().filter(|r| r.config_key == key).collect()
}

/// Whether `name` collides with any built-in rule code or full ID globally,
/// or with a built-in short `config_key` in `family`.
#[must_use]
pub fn collides_with_builtin_in_family(family: RuleFamily, name: &str) -> bool {
    RULES.iter().any(|r| {
        r.code.eq_ignore_ascii_case(name)
            || r.id == name
            || (r.family == family && r.config_key == name)
    })
}

/// Whether `name` collides with any built-in rule code, full ID, or short config key.
#[must_use]
pub fn collides_with_builtin(name: &str) -> bool {
    RULES
        .iter()
        .any(|r| r.code.eq_ignore_ascii_case(name) || r.id == name || r.config_key == name)
}

/// Iterate all rules belonging to `family`.
pub fn rules_in_family(family: RuleFamily) -> impl Iterator<Item = &'static RuleSpec> {
    RULES.iter().filter(move |r| r.family == family)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn registry_ids_keys_and_invariants_are_well_formed() {
        let mut codes = BTreeSet::new();
        let mut ids = BTreeSet::new();
        let mut family_keys = BTreeSet::new();
        for r in RULES {
            assert!(codes.insert(r.code), "duplicate rule code: {}", r.code);
            let mut chars = r.code.chars();
            assert_eq!(
                chars.next(),
                Some(r.family.code_prefix()),
                "rule code {} must start with family prefix {}",
                r.code,
                r.family.code_prefix()
            );
            let digits: String = chars.collect();
            assert_eq!(digits.len(), 3, "rule code {} must have 3 digits", r.code);
            assert!(
                digits.bytes().all(|b| b.is_ascii_digit()),
                "rule code {} digits must be ASCII",
                r.code
            );
            assert!(ids.insert(r.id), "duplicate rule id: {}", r.id);
            assert!(
                family_keys.insert((r.family, r.config_key)),
                "duplicate (family, key): {:?}/{}",
                r.family,
                r.config_key
            );
            assert_eq!(
                r.id,
                format!("{}.{}", r.family.as_str(), r.config_key),
                "rule id must equal <family>.<config_key>"
            );
            assert!(!r.summary.is_empty(), "empty summary on {}", r.id);
            assert!(
                !r.criteria.patterns.is_empty(),
                "empty patterns on {}",
                r.id
            );
            assert!(
                !r.examples_match.is_empty(),
                "empty match examples on {}",
                r.id
            );
            assert!(
                !r.examples_ignore.is_empty(),
                "empty ignore examples on {}",
                r.id
            );
            assert!(!r.object_types.is_empty(), "empty object_types on {}", r.id);
            match r.family {
                RuleFamily::Guard => assert_eq!(
                    r.project_policy,
                    ProjectPolicy::TightenOnly,
                    "guard rule {} must be tighten-only in project config",
                    r.id
                ),
                RuleFamily::Capture | RuleFamily::Close | RuleFamily::Parse => assert_eq!(
                    r.project_policy,
                    ProjectPolicy::UserOrSystemOnly,
                    "capture/close/parse rule {} must be user/system-only",
                    r.id
                ),
            }
        }
        assert_eq!(RULES.len(), 54);
    }

    #[test]
    fn lookup_finds_code_full_id_and_short_key() {
        let r = find_rule("guard.git-push-delete").expect("full id");
        assert_eq!(r.code, "G104");
        assert_eq!(r.config_key, "git-push-delete");
        assert_eq!(find_rule("G104"), Some(r));
        assert_eq!(find_rule("g104"), Some(r));
        // Shared short key (`guard.git-push-delete` + `close.git-push-delete`) is
        // intentionally ambiguous in unqualified `find_rule` and unambiguous per family.
        assert_eq!(find_rule("git-push-delete"), None);
        assert_eq!(find_rules_by_key("git-push-delete").len(), 2);
        assert!(collides_with_builtin("git-push-delete"));
        // Unique short keys resolve directly.
        let merge = find_rule("gh-pr-merge").expect("unique close short key");
        assert_eq!(merge.code, "X202");
        assert_eq!(find_rule("X202"), Some(merge));
        assert_eq!(find_rule("x202"), Some(merge));
        assert_eq!(
            find_by_family_key(RuleFamily::Guard, "git-push-delete"),
            Some(r)
        );
        assert_eq!(
            find_by_family_key(RuleFamily::Close, "git-push-delete").map(|s| s.code),
            Some("X104")
        );
        assert_eq!(find_by_family_key(RuleFamily::Guard, "G104"), Some(r));
        assert_eq!(find_by_family_key(RuleFamily::Guard, "g104"), Some(r));
        assert_eq!(
            find_by_family_key(RuleFamily::Guard, "guard.git-push-delete"),
            Some(r)
        );
        // Cross-family lookup must reject a code from another family.
        assert!(find_by_family_key(RuleFamily::Capture, "G104").is_none());
        assert!(find_by_family_key(RuleFamily::Close, "G104").is_none());
        assert!(find_rule("nonexistent").is_none());
    }

    fn cfg_layer(
        layer: crate::config::Layer,
        origin: &str,
        table: serde_json::Value,
    ) -> LayerTable {
        LayerTable {
            layer,
            origin: origin.to_owned(),
            table,
        }
    }

    fn system(table: serde_json::Value) -> LayerTable {
        cfg_layer(
            crate::config::Layer::System,
            "/etc/xdg/brot/brot_config.toml",
            table,
        )
    }

    fn user(table: serde_json::Value) -> LayerTable {
        cfg_layer(crate::config::Layer::User, "/u/brot_config.toml", table)
    }

    fn project(table: serde_json::Value) -> LayerTable {
        cfg_layer(
            crate::config::Layer::Project,
            "/r/.brot/brot_config.toml",
            table,
        )
    }

    fn invalid(layers: &[LayerTable]) -> BrotError {
        let e = resolve_config(layers).expect_err("should be refused");
        assert_eq!(e.code, crate::error::ErrorCode::ConfigInvalid, "{e:?}");
        e
    }

    #[test]
    fn rule_registry_guard_master_switch_and_per_rule_monotonicity() {
        // Default: enabled = true, mode = off -> not active.
        let def = Config::default();
        assert!(def.guard.enabled);
        assert!(!def.guard.is_active());
        assert_eq!(def.guard.effective_rule("rm"), GuardRuleAction::Ignore);

        // Master kill switch turns off ALL guards even when mode = block and rules = block.
        let killed = resolve_config(&[user(serde_json::json!({
            "guard": {
                "enabled": false,
                "mode": "block",
                "rules": { "rm": "block", "git-push-delete": "block" }
            }
        }))])
        .unwrap();
        assert!(!killed.guard.enabled);
        assert!(!killed.guard.is_active());
        assert_eq!(killed.guard.effective_rule("rm"), GuardRuleAction::Ignore);
        assert_eq!(
            killed.guard.effective_rule("git-push-delete"),
            GuardRuleAction::Ignore
        );
        assert_eq!(
            killed.guard.effective_rule("deny-list"),
            GuardRuleAction::Ignore
        );

        // Project layer may NOT touch guard.enabled.
        invalid(&[project(
            serde_json::json!({ "guard": { "enabled": false } }),
        )]);
        invalid(&[
            user(serde_json::json!({ "guard": { "enabled": false } })),
            project(serde_json::json!({ "guard": { "enabled": true } })),
        ]);

        // Even if project sets mode=block, user's guard.enabled=false still keeps guards off.
        let killed_with_proj = resolve_config(&[
            user(serde_json::json!({ "guard": { "enabled": false } })),
            project(
                serde_json::json!({ "guard": { "mode": "block", "rules": { "rm": "block" } } }),
            ),
        ])
        .unwrap();
        assert!(!killed_with_proj.guard.is_active());
        assert_eq!(
            killed_with_proj.guard.effective_rule("rm"),
            GuardRuleAction::Ignore
        );

        // Per-rule overrides work even when guard.mode is left at off.
        let selective = resolve_config(&[user(serde_json::json!({
            "guard": { "rules": { "rm": "block", "git-push-delete": "warn" } }
        }))])
        .unwrap();
        assert!(selective.guard.is_active());
        assert_eq!(selective.guard.effective_rule("rm"), GuardRuleAction::Block);
        assert_eq!(
            selective.guard.effective_rule("git-push-delete"),
            GuardRuleAction::Warn
        );
        assert_eq!(
            selective.guard.effective_rule("git-branch-delete"),
            GuardRuleAction::Ignore
        );

        // GuardWhenActive defaults: warn for git-worktree-prune & gh-api-delete-ref,
        // ignore for gh-pr-merge-delete-branch when mode = block.
        let blk =
            resolve_config(&[user(serde_json::json!({ "guard": { "mode": "block" } }))]).unwrap();
        assert_eq!(blk.guard.effective_rule("rm"), GuardRuleAction::Block);
        assert_eq!(
            blk.guard.effective_rule("git-worktree-prune"),
            GuardRuleAction::Warn
        );
        assert_eq!(
            blk.guard.effective_rule("gh-api-delete-ref"),
            GuardRuleAction::Warn
        );
        assert_eq!(
            blk.guard.effective_rule("gh-pr-merge-delete-branch"),
            GuardRuleAction::Ignore
        );

        // Project may tighten a guard rule or keep it equal, never weaken it.
        let tightened = resolve_config(&[
            user(serde_json::json!({ "guard": { "mode": "warn" } })),
            project(serde_json::json!({
                "guard": {
                    "mode": "block",
                    "rules": { "rm": "warn", "git-push-delete": "block" }
                }
            })),
        ])
        .unwrap();
        assert_eq!(tightened.guard.effective_rule("rm"), GuardRuleAction::Warn);
        assert_eq!(
            tightened.guard.effective_rule("git-push-delete"),
            GuardRuleAction::Block
        );

        // Weakening below user fails with BROT203.
        invalid(&[
            user(serde_json::json!({ "guard": { "mode": "block" } })),
            project(serde_json::json!({ "guard": { "rules": { "rm": "warn" } } })),
        ]);
        invalid(&[
            user(serde_json::json!({ "guard": { "rules": { "git-push-delete": "warn" } } })),
            project(serde_json::json!({ "guard": { "rules": { "git-push-delete": "ignore" } } })),
        ]);

        // Unknown guard rule fails with BROT203 + CLI hint.
        let err = invalid(&[user(
            serde_json::json!({ "guard": { "rules": { "rm-rf": "block" } } }),
        )]);
        assert!(
            err.hint.as_deref().unwrap_or("").contains("brot rule list"),
            "{err:?}"
        );
    }

    #[test]
    fn rule_registry_recognize_master_switch_rules_and_parse() {
        let def = Config::default();
        assert!(def.recognize.enabled);
        assert_eq!(
            def.recognize.effective_rule("git-worktree-add"),
            CaptureRuleAction::On
        );
        assert_eq!(
            def.recognize.effective_rule("git-push-remote-branch"),
            CaptureRuleAction::Off
        );
        assert_eq!(
            def.recognize.effective_rule("cloud-cli"),
            CaptureRuleAction::Hint
        );
        assert!(def.recognize.parse.abs_bin_path);
        assert!(def.recognize.parse.shell_wrapper);
        assert!(def.recognize.parse.pr_trailing_hint);
        assert!(def.recognize.parse.multiline_errexit_cd);

        let custom = resolve_config(&[user(serde_json::json!({
            "recognize": {
                "enabled": false,
                "rules": {
                    "git-worktree-add": "off",
                    "git-push-remote-branch": "on",
                    "git-clone": "on"
                },
                "parse": {
                    "shell-wrapper": false,
                    "pr-trailing-hint": false
                }
            }
        }))])
        .unwrap();
        assert!(!custom.recognize.enabled);
        // Master switch forces every capture rule Off.
        assert_eq!(
            custom.recognize.effective_rule("git-push-remote-branch"),
            CaptureRuleAction::Off
        );
        assert!(!custom.recognize.parse.shell_wrapper);
        assert!(!custom.recognize.parse.pr_trailing_hint);
        assert!(custom.recognize.parse.abs_bin_path);

        // Project layer may not touch recognize.enabled, rules, or parse.
        invalid(&[project(
            serde_json::json!({ "recognize": { "enabled": false } }),
        )]);
        invalid(&[project(
            serde_json::json!({ "recognize": { "rules": { "git-branch": "off" } } }),
        )]);
        invalid(&[project(
            serde_json::json!({ "recognize": { "parse": { "shell-wrapper": false } } }),
        )]);

        // Unknown capture / parse keys rejected with BROT203.
        invalid(&[user(
            serde_json::json!({ "recognize": { "rules": { "nope": "on" } } }),
        )]);
        invalid(&[user(
            serde_json::json!({ "recognize": { "parse": { "nope": true } } }),
        )]);

        // Fixed Ruff-style rule codes work interchangeably with names across all 3 families.
        let by_code = resolve_config(&[user(serde_json::json!({
            "guard": {
                "mode": "off",
                "rules": { "G104": "warn", "g301": "block" }
            },
            "recognize": {
                "rules": { "C106": "on", "c101": "off" },
                "parse": { "P102": false, "p103": false }
            }
        }))])
        .unwrap();
        assert_eq!(
            by_code.guard.effective_rule("git-push-delete"),
            crate::rules::GuardRuleAction::Warn
        );
        assert_eq!(
            by_code.guard.effective_rule("G104"),
            crate::rules::GuardRuleAction::Warn
        );
        assert_eq!(
            by_code.guard.effective_rule("rm"),
            crate::rules::GuardRuleAction::Block
        );
        assert_eq!(
            by_code.recognize.effective_rule("git-push-remote-branch"),
            CaptureRuleAction::On
        );
        assert_eq!(
            by_code.recognize.effective_rule("C101"),
            CaptureRuleAction::Off
        );
        assert!(!by_code.recognize.parse.shell_wrapper);
        assert!(!by_code.recognize.parse.pr_trailing_hint);

        // Duplicate alias (code + name) in the same table -> BROT203.
        invalid(&[user(serde_json::json!({
            "guard": { "rules": { "G104": "warn", "git-push-delete": "block" } }
        }))]);
        invalid(&[user(serde_json::json!({
            "recognize": { "rules": { "C101": "off", "git-worktree-add": "on" } }
        }))]);
        invalid(&[user(serde_json::json!({
            "recognize": { "parse": { "P101": false, "abs-bin-path": true } }
        }))]);

        // C401 (`capture.cloud-cli`) is hint-only: `on` is rejected with BROT203 naming C401.
        let err = resolve_config(&[user(serde_json::json!({
            "recognize": { "rules": { "C401": "on" } }
        }))])
        .unwrap_err();
        assert_eq!(err.code, crate::error::ErrorCode::ConfigInvalid);
        assert!(err.message.contains("C401"), "{}", err.message);
        let c401_hint = resolve_config(&[user(serde_json::json!({
            "recognize": { "rules": { "C401": "hint" } }
        }))])
        .unwrap();
        assert_eq!(
            c401_hint.recognize.effective_rule("cloud-cli"),
            CaptureRuleAction::Hint
        );
        let c401_off = resolve_config(&[user(serde_json::json!({
            "recognize": { "rules": { "C401": "off" } }
        }))])
        .unwrap();
        assert_eq!(
            c401_off.recognize.effective_rule("cloud-cli"),
            CaptureRuleAction::Off
        );

        // Cross-alias project-layer weakening (user sets G104="block", project sets git-push-delete="warn") -> BROT203.
        invalid(&[
            user(serde_json::json!({ "guard": { "rules": { "G104": "block" } } })),
            project(serde_json::json!({ "guard": { "rules": { "git-push-delete": "warn" } } })),
        ]);
    }

    #[test]
    fn custom_rules_validation_auto_codes_overrides_and_project_refusal() {
        // 1. Valid user custom guard + capture rules, including auto-assigned codes and `[*.rules]` overrides.
        let c = resolve_config(&[user(serde_json::json!({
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
                        "reason": "Clean Lima VMs via brot"
                    },
                    {
                        "name": "rimraf",
                        "argv-prefix": ["rimraf"],
                        "target": "tracked-path",
                        "recursive": true,
                        "action": "block"
                    }
                ],
                "rules": {
                    "UG101": "warn"
                }
            },
            "recognize": {
                "custom-rules": [
                    {
                        "name": "cp-clone-dir",
                        "code": "UC101",
                        "argv-prefix": ["cp"],
                        "require-any-flag": ["-R", "-r"],
                        "action": "on",
                        "object-type": "directory",
                        "locator-from": "last-arg"
                    },
                    {
                        "name": "wrangler-d1",
                        "argv-prefix": ["wrangler", "d1", "create"],
                        "object-type": "cloud"
                    }
                ],
                "rules": {
                    "UC101": "off"
                }
            }
        }))])
        .unwrap();

        assert!(
            c.guard.is_active(),
            "explicit custom guard makes guard active even when guard.mode = off"
        );
        assert_eq!(c.guard.custom_rules.len(), 2);
        assert_eq!(c.guard.custom_rules[0].code, "UG101");
        assert_eq!(c.guard.custom_rules[1].code, "UG001");
        assert_eq!(
            c.guard.effective_custom_rule("UG101"),
            crate::rules::GuardRuleAction::Warn
        );
        assert_eq!(
            c.guard.effective_custom_rule("rimraf"),
            crate::rules::GuardRuleAction::Block
        );

        assert_eq!(c.recognize.custom_rules.len(), 2);
        assert_eq!(c.recognize.custom_rules[0].code, "UC101");
        assert_eq!(c.recognize.custom_rules[1].code, "UC001");
        assert_eq!(
            c.recognize.effective_custom_rule("UC101"),
            CaptureRuleAction::Off
        );
        assert_eq!(
            c.recognize.effective_custom_rule("wrangler-d1"),
            CaptureRuleAction::Hint
        );

        // 2. Master kill switches suppress custom rules too.
        let off = resolve_config(&[user(serde_json::json!({
            "guard": {
                "enabled": false,
                "custom-rules": [{ "name": "limactl-delete", "argv-prefix": ["limactl", "delete"], "action": "block" }]
            },
            "recognize": {
                "enabled": false,
                "custom-rules": [{
                    "name": "cp-clone",
                    "argv-prefix": ["cp"],
                    "action": "on",
                    "object-type": "directory",
                    "locator-from": "last-arg"
                }]
            }
        }))])
        .unwrap();
        assert!(!off.guard.is_active());
        assert_eq!(
            off.guard.effective_custom_rule("limactl-delete"),
            crate::rules::GuardRuleAction::Ignore
        );
        assert_eq!(
            off.recognize.effective_custom_rule("cp-clone"),
            CaptureRuleAction::Off
        );

        // 3. Layer::Project MUST refuse custom rules and overrides on user custom rules (BROT203).
        invalid(&[project(serde_json::json!({
            "guard": { "custom-rules": [{ "name": "x", "argv-prefix": ["foo"] }] }
        }))]);
        invalid(&[project(serde_json::json!({
            "recognize": { "custom-rules": [{ "name": "x", "argv-prefix": ["foo"] }] }
        }))]);
        invalid(&[
            user(serde_json::json!({
                "guard": { "custom-rules": [{ "name": "limactl-delete", "code": "UG101", "argv-prefix": ["limactl", "delete"], "action": "block" }] }
            })),
            project(serde_json::json!({ "guard": { "rules": { "UG101": "block" } } })),
        ]);

        // 4. Invalid names, codes, built-in collisions, cloud action="on", missing locator-from/subtype, >64 cap.
        invalid(&[user(serde_json::json!({
            "guard": { "custom-rules": [{ "name": "Bad_Name", "argv-prefix": ["x"] }] }
        }))]);
        invalid(&[user(serde_json::json!({
            "guard": { "custom-rules": [{ "name": "rm", "argv-prefix": ["x"] }] }
        }))]);
        invalid(&[user(serde_json::json!({
            "guard": { "custom-rules": [{ "name": "ok-one", "code": "G101", "argv-prefix": ["x"] }] }
        }))]);
        invalid(&[user(serde_json::json!({
            "recognize": { "custom-rules": [{
                "name": "bad-cloud",
                "argv-prefix": ["wrangler", "d1", "create"],
                "object-type": "cloud",
                "action": "on",
                "locator-from": "last-arg"
            }] }
        }))]);
        invalid(&[user(serde_json::json!({
            "recognize": { "custom-rules": [{
                "name": "missing-loc",
                "argv-prefix": ["cp"],
                "object-type": "directory",
                "action": "on"
            }] }
        }))]);
        invalid(&[user(serde_json::json!({
            "recognize": { "custom-rules": [{
                "name": "missing-subtype",
                "argv-prefix": ["limactl", "create"],
                "object-type": "custom",
                "action": "on",
                "locator-from": "last-arg"
            }] }
        }))]);
        let too_many: Vec<serde_json::Value> = (0..65)
            .map(|i| serde_json::json!({ "name": format!("rule-{i}"), "argv-prefix": ["tool", format!("sub-{i}")] }))
            .collect();
        invalid(&[user(
            serde_json::json!({ "guard": { "custom-rules": too_many } }),
        )]);
    }

    #[test]
    fn close_config_defaults_overrides_custom_rules_and_project_refusal() {
        // 1. Defaults: `[close].enabled = true` and every built-in `X###` rule is `on`.
        let def = resolve_config(&[]).unwrap();
        assert!(def.close.enabled);
        assert!(def.close.is_active());
        for spec in crate::rules::rules_in_family(RuleFamily::Close) {
            assert_eq!(
                def.close.effective_rule(spec.config_key),
                CloseRuleAction::On,
                "expected {} ({}) to default to on",
                spec.code,
                spec.id
            );
        }

        // 2. Per-rule overrides by fixed code, short key, full ID, plus custom UX rules.
        let c = resolve_config(&[user(serde_json::json!({
            "close": {
                "enabled": true,
                "custom-rules": [
                    {
                        "name": "limactl-delete",
                        "code": "UX101",
                        "argv-prefix": ["limactl", "delete"],
                        "exclude-any-flag": ["--dry-run"],
                        "object-type": "custom",
                        "subtype": "lima-vm",
                        "locator-from": "last-arg"
                    },
                    {
                        "name": "rimraf",
                        "argv-prefix": ["rimraf"],
                        "object-type": "directory",
                        "locator-from": "last-arg",
                        "recursive": true
                    }
                ],
                "rules": {
                    "X202": "off",
                    "close.rm": "off",
                    "trash": "off",
                    "UX101": "off"
                }
            }
        }))])
        .unwrap();
        assert_eq!(c.close.effective_rule("gh-pr-merge"), CloseRuleAction::Off);
        assert_eq!(c.close.effective_rule("rm"), CloseRuleAction::Off);
        assert_eq!(c.close.effective_rule("trash"), CloseRuleAction::Off);
        assert_eq!(c.close.effective_rule("gh-pr-close"), CloseRuleAction::On);
        assert_eq!(c.close.custom_rules.len(), 2);
        assert_eq!(c.close.custom_rules[0].code, "UX101");
        assert_eq!(c.close.custom_rules[1].code, "UX001");
        assert_eq!(c.close.effective_custom_rule("UX101"), CloseRuleAction::Off);
        assert_eq!(c.close.effective_custom_rule("rimraf"), CloseRuleAction::On);

        // 3. Master kill switch `[close].enabled = false` suppresses all built-in and custom close rules.
        let off = resolve_config(&[user(serde_json::json!({
            "close": {
                "enabled": false,
                "custom-rules": [{
                    "name": "rimraf",
                    "argv-prefix": ["rimraf"],
                    "object-type": "directory",
                    "locator-from": "last-arg"
                }]
            }
        }))])
        .unwrap();
        assert!(!off.close.is_active());
        assert_eq!(off.close.effective_rule("rm"), CloseRuleAction::Off);
        assert_eq!(
            off.close.effective_custom_rule("rimraf"),
            CloseRuleAction::Off
        );

        // 4. `Layer::Project` MUST refuse all `[close]` keys (`BROT203`).
        for tbl in [
            serde_json::json!({ "close": { "enabled": false } }),
            serde_json::json!({ "close": { "rules": { "X301": "off" } } }),
            serde_json::json!({ "close": { "custom-rules": [{
                "name": "rimraf",
                "argv-prefix": ["rimraf"],
                "object-type": "directory",
                "locator-from": "last-arg"
            }] } }),
        ] {
            let err = resolve_config(&[project(tbl)]).unwrap_err();
            assert_eq!(err.code, crate::error::ErrorCode::ConfigInvalid);
        }

        // 5. Rejects built-in collisions (including shared short keys like `rm`),
        //    wrong code prefix, duplicate rules in same table, and missing subtype.
        invalid(&[user(serde_json::json!({
            "close": { "custom-rules": [{
                "name": "rm",
                "argv-prefix": ["rm"],
                "object-type": "file",
                "locator-from": "last-arg"
            }] }
        }))]);
        invalid(&[user(serde_json::json!({
            "close": { "custom-rules": [{
                "name": "bad-code",
                "code": "UG101",
                "argv-prefix": ["foo"],
                "object-type": "file",
                "locator-from": "last-arg"
            }] }
        }))]);
        invalid(&[user(serde_json::json!({
            "close": { "rules": { "X301": "off", "rm": "on" } }
        }))]);
        invalid(&[user(serde_json::json!({
            "close": { "custom-rules": [{
                "name": "missing-sub",
                "argv-prefix": ["limactl", "delete"],
                "object-type": "custom",
                "locator-from": "last-arg"
            }] }
        }))]);
        // `UX000` is outside the documented `UX001`..`UX999` range.
        invalid(&[user(serde_json::json!({
            "close": { "custom-rules": [{
                "name": "zero-code",
                "code": "UX000",
                "argv-prefix": ["foo"],
                "object-type": "file",
                "locator-from": "last-arg"
            }] }
        }))]);

        // 6. Replacing `[[close.custom-rules]]` in a higher layer clears lower-layer custom `[close.rules]` overrides.
        let replaced = resolve_config(&[
            system(serde_json::json!({
                "close": {
                    "custom-rules": [{
                        "name": "my-tool",
                        "code": "UX101",
                        "argv-prefix": ["my-tool", "rm"],
                        "object-type": "file",
                        "locator-from": "last-arg"
                    }],
                    "rules": { "UX101": "off" }
                }
            })),
            user(serde_json::json!({
                "close": {
                    "custom-rules": [{
                        "name": "my-tool",
                        "code": "UX101",
                        "argv-prefix": ["my-tool", "delete"],
                        "object-type": "file",
                        "locator-from": "last-arg"
                    }]
                }
            })),
        ])
        .unwrap();
        assert_eq!(
            replaced.close.effective_custom_rule("UX101"),
            CloseRuleAction::On
        );
        assert!(
            !replaced.origins.contains_key("close.rules.custom.my-tool")
                && !replaced
                    .origin_layers
                    .contains_key("close.rules.custom.my-tool"),
            "pruned override must be cleared from both origins and origin_layers"
        );

        // 7. Fixed codes take precedence over short names in `find_custom_rule`,
        //    and cross-family built-in short names (like `gh-pr-merge`) remain valid
        //    for custom guard/capture rules.
        let precedence = resolve_config(&[user(serde_json::json!({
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
                        "name": "ux002",
                        "code": "UX001",
                        "argv-prefix": ["tool-a"],
                        "object-type": "file",
                        "locator-from": "last-arg"
                    },
                    {
                        "name": "tool-b",
                        "code": "UX002",
                        "argv-prefix": ["tool-b"],
                        "object-type": "file",
                        "locator-from": "last-arg"
                    }
                ],
                "rules": { "ux002": "off" }
            }
        }))])
        .unwrap();
        assert_eq!(
            precedence.close.effective_custom_rule("UX001"),
            CloseRuleAction::On
        );
        assert_eq!(
            precedence.close.effective_custom_rule("UX002"),
            CloseRuleAction::Off
        );
        assert_eq!(
            precedence.guard.effective_custom_rule("UG101"),
            GuardRuleAction::Warn
        );
    }
}
