//! Read-only Safety Check Registry (`K101`–`K405`; P36).
//!
//! Unlike hook rules (`crates/core/src/rules.rs`, inspected via `brot rule`),
//! safety checks are **fixed and non-configurable**: they define the invariants
//! that `brot status`, `brot sweep`, and `brot object clean` enforce. Each check
//! pairs a Ruff-style fixed code (`K1xx` git, `K2xx` github, `K3xx` fs,
//! `K4xx` session/provenance/blockers) with a descriptive safety-direction slug,
//! documents all four states (`pass | block | unknown | skip`), and maps
//! `block` back to the existing [`RefusalKey`] / [`ErrorCode`] taxonomy so
//! `brot object clean --override` keeps one canonical vocabulary.

use serde::Serialize;

use crate::clean::RefusalKey;
use crate::error::ErrorCode;

/// All tracked object type keys (including `remote-branch` as distinct from
/// local `branch`).
const ALL_TYPES: &[&str] = &[
    "file",
    "directory",
    "worktree",
    "branch",
    "remote-branch",
    "pr",
    "cloud",
    "custom",
];

/// Four-state safety-direction evaluation outcome (P36).
///
/// Safety-direction means `Pass` always means "safe to proceed", `Block` means
/// "safety condition violated", `Unknown` means "probe tried and failed, timed
/// out, was offline, or hit a rate limit — always fail-closed", and `Skip`
/// means "not applicable to this object/mode or intentionally skipped".
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckState {
    /// Safety condition confirmed satisfied.
    Pass,
    /// Safety condition violated (data at risk, in-use, protected, or gated).
    Block,
    /// Check tried to verify safety and could not reach a verdict (offline,
    /// tool error, timeout, truncation, or rate limit); always fail-closed.
    Unknown,
    /// Check does not apply to this object type/mode or was skipped by design
    /// (for example external cloud `--check-command` in read-only `brot status`).
    Skip,
}

impl CheckState {
    /// Canonical lowercase spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Block => "block",
            Self::Unknown => "unknown",
            Self::Skip => "skip",
        }
    }

    /// Whether this outcome stops automatic cleanup (fail-closed on both
    /// `Block` and `Unknown`).
    #[must_use]
    pub const fn stops_sweep(self) -> bool {
        matches!(self, Self::Block | Self::Unknown)
    }
}

impl std::fmt::Display for CheckState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Top-level check category, aligned with fixed code ranges (`K1xx`–`K4xx`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckCategory {
    /// `K1xx`: local and remote Git repository state.
    Git,
    /// `K2xx`: GitHub / forge pull-request and branch-protection checks.
    Github,
    /// `K3xx`: filesystem, gitignored files, symlinks, deny list, and cwd.
    Fs,
    /// `K4xx`: session ownership, provenance validation, blockers, and sweep gates.
    Session,
}

impl CheckCategory {
    /// All categories in canonical order.
    pub const ALL: &'static [CheckCategory] = &[
        CheckCategory::Git,
        CheckCategory::Github,
        CheckCategory::Fs,
        CheckCategory::Session,
    ];

    /// Canonical lowercase spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Git => "git",
            Self::Github => "github",
            Self::Fs => "fs",
            Self::Session => "session",
        }
    }

    /// Parse a category name.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "git" => Some(Self::Git),
            "github" => Some(Self::Github),
            "fs" => Some(Self::Fs),
            "session" => Some(Self::Session),
            _ => None,
        }
    }
}

impl std::fmt::Display for CheckCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Static specification of one fixed safety check in `brot check list|view`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckSpec {
    /// Fixed Ruff-style code (`K101`–`K405`).
    pub code: &'static str,
    /// Stable descriptive safety-direction slug (for example `git.worktree-clean`).
    pub id: &'static str,
    /// Category (`git`, `github`, `fs`, `session`).
    pub category: CheckCategory,
    /// Concise one-line description.
    pub summary: &'static str,
    /// Object types this check applies to.
    pub applies_to: &'static [&'static str],
    /// Meaning of `pass` for this check.
    pub when_pass: &'static str,
    /// Meaning of `block` for this check.
    pub when_block: &'static str,
    /// Meaning of `unknown` for this check (always fail-closed).
    pub when_unknown: &'static str,
    /// Meaning of `skip` for this check.
    pub when_skip: &'static str,
    /// Existing [`RefusalKey`]s produced when this check blocks (`object clean --override` taxonomy).
    pub block_refusals: &'static [RefusalKey],
    /// Non-refusal [`ErrorCode`] produced when this check blocks (for example `BROT402`, `BROT505`, `BROT507`).
    pub block_error_code: Option<ErrorCode>,
    /// Whether `block` is a hard stop that `--override` can never bypass.
    pub never_overridable: bool,
    /// First `brot` release shipping this check.
    pub since: &'static str,
}

/// Per-refusal override rule for one `block` mapping of a [`CheckSpec`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RefusalMappingRule {
    /// Existing `RefusalKey` or `ErrorCode` string (e.g. `BROT504:dirty-tree`).
    pub key: &'static str,
    /// Whether this specific refusal/error code is never overridable.
    pub never_overridable: bool,
}

impl CheckSpec {
    /// Human-readable refusal/error mapping strings (`BROT504:dirty-tree`, `BROT505`, etc.).
    #[must_use]
    pub fn refusal_mappings(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = self.block_refusals.iter().map(|k| k.as_str()).collect();
        if let Some(code) = self.block_error_code {
            let s = code.as_str();
            if !out.contains(&s) {
                out.push(s);
            }
        }
        out
    }

    /// Per-refusal override rules derived from each mapped [`RefusalKey`]'s
    /// authoritative `never_overridable()` predicate (and `self.never_overridable`
    /// for non-refusal error codes).
    #[must_use]
    pub fn refusal_mapping_rules(&self) -> Vec<RefusalMappingRule> {
        let mut out: Vec<RefusalMappingRule> = self
            .block_refusals
            .iter()
            .map(|k| RefusalMappingRule {
                key: k.as_str(),
                never_overridable: k.never_overridable(),
            })
            .collect();
        if let Some(code) = self.block_error_code {
            let s = code.as_str();
            if !out.iter().any(|r| r.key == s) {
                out.push(RefusalMappingRule {
                    key: s,
                    never_overridable: self.never_overridable,
                });
            }
        }
        out
    }

    /// Whether this check's mapped refusal keys include both overridable and
    /// never-overridable keys (for example `K101` and `K102`).
    #[must_use]
    pub fn has_mixed_overridability(&self) -> bool {
        let rules = self.refusal_mapping_rules();
        rules.iter().any(|r| r.never_overridable) && rules.iter().any(|r| !r.never_overridable)
    }
}

/// One runtime check result emitted for an object in `brot status` / `brot sweep`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckOutcome {
    /// Fixed check code (for example `K101`).
    pub code: &'static str,
    /// Stable descriptive check slug (for example `git.worktree-clean`).
    pub id: &'static str,
    /// Four-state safety outcome.
    pub state: CheckState,
    /// Concise human- and LLM-readable explanation for this object.
    pub detail: String,
    /// Mapped `RefusalKey` or `ErrorCode` when `state == CheckState::Block`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal_key: Option<String>,
    /// Supporting paths, SHAs, URLs, or git lines (omitted when empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
}

impl CheckOutcome {
    /// Construct an outcome from a registered check code (`K101`–`K405`).
    ///
    /// # Panics
    /// Panics in tests/debug if `code` is not in [`CHECKS`].
    #[must_use]
    pub fn from_code(
        code: &'static str,
        state: CheckState,
        detail: impl Into<String>,
        refusal_key: Option<String>,
        evidence: Vec<String>,
    ) -> Self {
        let spec = find_check(code).unwrap_or_else(|| panic!("unknown check code {code}"));
        Self {
            code: spec.code,
            id: spec.id,
            state,
            detail: detail.into(),
            refusal_key,
            evidence,
        }
    }

    /// Construct a `pass` outcome.
    #[must_use]
    pub fn pass(code: &'static str, detail: impl Into<String>) -> Self {
        Self::from_code(code, CheckState::Pass, detail, None, Vec::new())
    }

    /// Construct a `block` outcome.
    #[must_use]
    pub fn block(
        code: &'static str,
        detail: impl Into<String>,
        refusal_key: impl Into<String>,
        evidence: Vec<String>,
    ) -> Self {
        Self::from_code(
            code,
            CheckState::Block,
            detail,
            Some(refusal_key.into()),
            evidence,
        )
    }

    /// Construct an `unknown` (fail-closed) outcome.
    #[must_use]
    pub fn unknown(code: &'static str, detail: impl Into<String>, evidence: Vec<String>) -> Self {
        Self::from_code(code, CheckState::Unknown, detail, None, evidence)
    }

    /// Construct a `skip` outcome.
    #[must_use]
    pub fn skip(code: &'static str, detail: impl Into<String>) -> Self {
        Self::from_code(code, CheckState::Skip, detail, None, Vec::new())
    }
}

/// Canonical fixed read-only safety check catalog (`K101`–`K405`).
pub const CHECKS: &[CheckSpec] = &[
    // ── K1xx: Git ─────────────────────────────────────────────────────────────
    CheckSpec {
        code: "K101",
        id: "git.worktree-clean",
        category: CheckCategory::Git,
        summary: "Worktree has no modified, staged, untracked, or hidden index changes",
        applies_to: &["worktree"],
        when_pass: "Working tree and index have no tracked edits, untracked files, or assume-unchanged/skip-worktree entries.",
        when_block: "Modified, staged, untracked, or hidden index entries exist and would be lost on removal.",
        when_unknown: "Git status or index inspection failed or timed out; fails closed.",
        when_skip: "Object is not a live worktree (or worktree path is already absent/stale).",
        block_refusals: &[RefusalKey::DirtyTree, RefusalKey::HiddenChanges],
        block_error_code: None,
        never_overridable: false,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K102",
        id: "git.worktree-unblocked",
        category: CheckCategory::Git,
        summary: "Worktree is unlocked with no in-progress operation, unborn HEAD, or risky submodule state",
        applies_to: &["worktree"],
        when_pass: "Worktree is unlocked, has a committed HEAD, no active rebase/merge/bisect, complete history, and no blocking submodules.",
        when_block: "Worktree is locked, has an unborn HEAD, an active Git operation, a partial clone, or initialized/unpushed submodules.",
        when_unknown: "Worktree metadata or submodule inspection failed; fails closed.",
        when_skip: "Object is not a worktree.",
        block_refusals: &[
            RefusalKey::Locked,
            RefusalKey::UnbornHead,
            RefusalKey::OperationInProgress,
            RefusalKey::Submodules,
            RefusalKey::SubmoduleUnpushedCommits,
            RefusalKey::PartialClone,
        ],
        block_error_code: None,
        never_overridable: true,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K103",
        id: "git.branch-not-checked-out",
        category: CheckCategory::Git,
        summary: "Local branch is not a symbolic ref and is not checked out in any worktree",
        applies_to: &["branch"],
        when_pass: "Branch is a regular ref and no linked or main worktree currently checks it out or rebases/bisects it.",
        when_block: "Branch is checked out in a worktree (or active in rebase/bisect), or the ref is symbolic.",
        when_unknown: "Git worktree list or ref inspection failed; fails closed.",
        when_skip: "Object is not a local branch (or branch ref is already absent).",
        block_refusals: &[RefusalKey::CheckedOut, RefusalKey::SymbolicRef],
        block_error_code: None,
        never_overridable: true,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K104",
        id: "git.branch-merged",
        category: CheckCategory::Git,
        summary: "Branch or worktree HEAD has verified end-of-life proof (merged PR or verified local merge)",
        applies_to: &["worktree", "branch"],
        when_pass: "Branch tip matches an exact merged PR headRefOid, or is merged into base past creation_sha with no open PR (pushed commits alone never pass).",
        when_block: "Branch has unmerged commits, only pushed commits without merge proof, or no creation_sha for a local-only merge.",
        when_unknown: "Git ancestry check failed, or repository has a GitHub remote whose PR state could not be verified (offline/error/rate-limit); fails closed.",
        when_skip: "Object is not a local branch or attached worktree, or the target ref is already absent.",
        block_refusals: &[RefusalKey::Unmerged, RefusalKey::UnpushedCommits],
        block_error_code: None,
        never_overridable: false,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K105",
        id: "git.attached-branch",
        category: CheckCategory::Git,
        summary: "Worktree HEAD is attached to a named branch (detached HEAD fails safe to review)",
        applies_to: &["worktree"],
        when_pass: "Worktree HEAD points to a named refs/heads/* branch whose merge/PR state can be proven.",
        when_block: "Worktree is on a detached HEAD, so end-of-life cannot be safely auto-proven by sweep.",
        when_unknown: "Could not read worktree HEAD state; fails closed.",
        when_skip: "Object is not a live worktree.",
        block_refusals: &[RefusalKey::Unmerged],
        block_error_code: None,
        never_overridable: false,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K106",
        id: "git.not-default-branch",
        category: CheckCategory::Git,
        summary: "Branch is not the repository's local or remote default branch",
        applies_to: &["branch", "remote-branch"],
        when_pass: "Branch name differs from the repository's default branch (remote HEAD symref, or init.defaultBranch / main / master when no remote HEAD exists).",
        when_block: "Branch matches the repository's default branch (for example main/master or remote HEAD symref); hard stop.",
        when_unknown: "Could not resolve remote HEAD symref via ls-remote; fails closed.",
        when_skip: "Object is not a branch or remote branch, or the remote branch is already absent.",
        block_refusals: &[RefusalKey::DefaultBranch],
        block_error_code: None,
        never_overridable: true,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K107",
        id: "git.not-protected-branch",
        category: CheckCategory::Git,
        summary: "Remote branch does not match any configured protected-branch name glob",
        applies_to: &["remote-branch"],
        when_pass: "Branch name does not match any pattern in [sweep] protected-branches (main, master, develop, staging, release/*, etc.).",
        when_block: "Branch name matches a configured protected-branch glob; sweep refuses remote deletion.",
        when_unknown: "Not applicable (local glob evaluation is deterministic).",
        when_skip: "Object is not a live remote branch.",
        block_refusals: &[RefusalKey::DefaultBranch],
        block_error_code: None,
        never_overridable: true,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K108",
        id: "git.remote-url-matches",
        category: CheckCategory::Git,
        summary: "Git remote has a single pushurl matching the tracked remote-branch locator and complete history",
        applies_to: &["remote-branch"],
        when_pass: "git remote get-url --push --all resolves to a single push URL matching the tracked locator, and repo is not a partial clone.",
        when_block: "Remote has multiple push URLs, pushurl drifted from the tracked remote URL, or repo is a partial clone.",
        when_unknown: "Could not query git remote configuration; fails closed.",
        when_skip: "Object is not a live remote branch.",
        block_refusals: &[RefusalKey::PartialClone],
        block_error_code: Some(ErrorCode::TargetMoved),
        never_overridable: true,
        since: "0.12.0",
    },
    // ── K2xx: GitHub / Forge ──────────────────────────────────────────────────
    CheckSpec {
        code: "K201",
        id: "github.no-open-pr",
        category: CheckCategory::Github,
        summary: "No open pull request exists on GitHub for this branch",
        applies_to: &["worktree", "branch", "remote-branch"],
        when_pass: "Same-repository GitHub PR query confirms zero OPEN pull requests with this head branch.",
        when_block: "An OPEN pull request uses this branch as its head; pushed commits on an open PR are never cleanable.",
        when_unknown: "Offline mode, gh auth/network failure, truncated PR list, or GitHub rate limit; fails closed.",
        when_skip: "Repository has no GitHub remote or object is not a branch/worktree/remote-branch.",
        block_refusals: &[RefusalKey::PrOpen],
        block_error_code: None,
        never_overridable: false,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K202",
        id: "github.pr-merged-at-tip",
        category: CheckCategory::Github,
        summary: "A same-repository merged pull request matches the exact branch tip SHA",
        applies_to: &["worktree", "branch", "remote-branch"],
        when_pass: "Same-repository MERGED PR has headRefOid equal to the live local or remote branch tip SHA.",
        when_block: "No merged PR matches the exact tip SHA (PR closed unmerged, or new commits were pushed after merge).",
        when_unknown: "Offline mode, gh auth/network failure, truncated PR list, or GitHub rate limit; fails closed.",
        when_skip: "Repository has no GitHub remote, or branch already has verified local-only merge proof without a PR.",
        block_refusals: &[RefusalKey::PrClosedUnmerged, RefusalKey::Unmerged],
        block_error_code: None,
        never_overridable: false,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K203",
        id: "github.pr-terminal",
        category: CheckCategory::Github,
        summary: "Tracked pull request is in a terminal state (MERGED or CLOSED)",
        applies_to: &["pr"],
        when_pass: "GitHub reports the PR as MERGED or CLOSED, eligible for zero-deletion auto-reconciliation.",
        when_block: "PR is still OPEN on GitHub.",
        when_unknown: "Offline mode, gh auth/network failure, or GitHub rate limit; fails closed.",
        when_skip: "Object is not a tracked pull request.",
        block_refusals: &[RefusalKey::PrOpen],
        block_error_code: None,
        never_overridable: false,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K204",
        id: "github.no-stacked-prs",
        category: CheckCategory::Github,
        summary: "No open pull requests target this remote branch as their base branch",
        applies_to: &["remote-branch"],
        when_pass: "gh pr list --base <branch> --state open returned zero pull requests.",
        when_block: "One or more open stacked PRs target this branch as base; deleting it would retarget or close them.",
        when_unknown: "Offline mode, gh auth/network failure, or GitHub rate limit; fails closed.",
        when_skip: "Object is not a live remote branch.",
        block_refusals: &[RefusalKey::PrOpen],
        block_error_code: None,
        never_overridable: true,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K205",
        id: "github.single-use-branch",
        category: CheckCategory::Github,
        summary: "Remote branch name has been merged in at most one same-repository PR (not a reused long-lived branch)",
        applies_to: &["remote-branch"],
        when_pass: "Exactly one same-repository merged PR has used this head branch name, matching the live remote tip.",
        when_block: "More than one merged PR has used this head branch name, indicating a long-lived/reused branch.",
        when_unknown: "PR history could not be fetched completely (offline, error, rate limit, or truncated list); fails closed.",
        when_skip: "Object is not a live remote branch.",
        block_refusals: &[RefusalKey::Unmerged],
        block_error_code: None,
        never_overridable: true,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K206",
        id: "github.branch-unprotected",
        category: CheckCategory::Github,
        summary: "Remote branch has no GitHub branch protection or active repository rulesets",
        applies_to: &["remote-branch"],
        when_pass: "GitHub branch protection is false and active repository rulesets for this branch are empty.",
        when_block: "GitHub reports branch protection or one or more active repository rulesets on this branch.",
        when_unknown: "GitHub branch protection/rulesets API call failed, lacked permissions, was offline, or hit rate limit; fails closed.",
        when_skip: "Object is not a live remote branch.",
        block_refusals: &[RefusalKey::DefaultBranch],
        block_error_code: None,
        never_overridable: true,
        since: "0.12.0",
    },
    // ── K3xx: Filesystem ──────────────────────────────────────────────────────
    CheckSpec {
        code: "K301",
        id: "fs.ignored-files-safe",
        category: CheckCategory::Fs,
        summary: "Every gitignored worktree entry passes the allow-list and content checks",
        applies_to: &["worktree"],
        when_pass: "No gitignored entries exist, or every entry matches [sweep] ignored-allowlist and the merge-flow preferences file, if present, is the reproducible PROJECTS.md default. Recursive inspection found no stateful files (.env*, *.sqlite*, *.db, *.pem), hidden nested repos, or unreadable entries.",
        when_block: "Worktree contains non-allowlisted ignored files, custom merge-flow preferences, stateful files (.env*, *.sqlite*, *.db, *.pem), or nested git repos inside ignored directories.",
        when_unknown: "Recursive inspection hit unreadable entries or filesystem I/O error; fails closed.",
        when_skip: "Object is not a live worktree.",
        block_refusals: &[RefusalKey::StatefulFile],
        block_error_code: Some(ErrorCode::SanityRefused),
        never_overridable: false,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K302",
        id: "fs.no-nested-repos",
        category: CheckCategory::Fs,
        summary: "Worktree or directory contains no nested Git repositories",
        applies_to: &["worktree", "directory"],
        when_pass: "No nested .git directories or files exist anywhere under the target root.",
        when_block: "One or more nested Git repositories exist under the target root (including inside gitignored directories).",
        when_unknown: "Filesystem walk failed to inspect subdirectories; fails closed.",
        when_skip: "Object is not a live worktree or directory.",
        block_refusals: &[RefusalKey::IgnoredRepository, RefusalKey::NestedRepository],
        block_error_code: Some(ErrorCode::DenyList),
        never_overridable: false,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K303",
        id: "fs.no-escaping-symlinks",
        category: CheckCategory::Fs,
        summary: "Symlinks pointing outside a directory or worktree are listed; cleanup never follows them",
        applies_to: &["worktree", "directory"],
        when_pass: "Always, once the tree is walked. Each symlink that points outside the target root, or whose target cannot be resolved, is listed: only the link is removed or moved, never its target.",
        when_block: "Never. Earlier versions refused with this key; `--override` still accepts it and it clears nothing.",
        when_unknown: "Not reported; a failed walk is reported by K302 or K304.",
        when_skip: "Object is not a live worktree or directory.",
        block_refusals: &[RefusalKey::EscapingSymlink],
        block_error_code: None,
        never_overridable: false,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K304",
        id: "fs.not-deny-listed",
        category: CheckCategory::Fs,
        summary: "Target path is outside built-in and configured deny-listed paths, mount points, and brot state",
        applies_to: &["file", "directory", "worktree"],
        when_pass: "Target path is not on the deny list, not a mount point, not brot's own state/config, and not a repository root.",
        when_block: "Target path hits a built-in or configured deny rule; hard stop.",
        when_unknown: "Target path could not be canonicalized or resolved safely; fails closed.",
        when_skip: "Object does not reside at a local filesystem path.",
        block_refusals: &[],
        block_error_code: Some(ErrorCode::DenyList),
        never_overridable: true,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K305",
        id: "fs.not-caller-cwd",
        category: CheckCategory::Fs,
        summary: "Target path does not contain or equal the caller's current working directory",
        applies_to: &["file", "directory", "worktree"],
        when_pass: "Caller's working directory is outside the target path.",
        when_block: "Caller's current working directory is the target path or a descendant of it; hard stop.",
        when_unknown: "Caller's current working directory could not be determined safely; fails closed.",
        when_skip: "Object does not reside at a local filesystem path.",
        block_refusals: &[],
        block_error_code: Some(ErrorCode::DenyList),
        never_overridable: true,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K306",
        id: "fs.target-present",
        category: CheckCategory::Fs,
        summary: "Target artifact state matches its tracked locator (absent items auto-reconcile cleanly)",
        applies_to: &[
            "file",
            "directory",
            "worktree",
            "branch",
            "remote-branch",
            "cloud",
            "custom",
        ],
        when_pass: "Artifact is present (ready for normal check/clean) or confirmed absent (eligible for zero-deletion reconciliation).",
        when_block: "Artifact changed form or disappeared unexpectedly mid-clean (BROT509).",
        when_unknown: "Presence could not be verified (for example offline remote ls-remote or external check skipped); fails closed.",
        when_skip: "External cloud/custom check command skipped in read-only status (skip: external check command).",
        block_refusals: &[],
        block_error_code: Some(ErrorCode::TargetChanged),
        never_overridable: false,
        since: "0.12.0",
    },
    // ── K4xx: Session / Provenance / Blockers ─────────────────────────────────
    CheckSpec {
        code: "K401",
        id: "session.disposal-authority",
        category: CheckCategory::Session,
        summary: "Caller has disposal authority and no other live session owns this object",
        applies_to: ALL_TYPES,
        when_pass: "Agent caller owns the object (own session, verified continuation, or ended subagent) with no live co-owner; or human caller sweeps an object with no live owner.",
        when_block: "Object belongs to a live session/subagent, an inferred-only link, a fork parent, another session (for an agent), or caller is unattributed/view-only.",
        when_unknown: "Liveness check could not verify whether an owning session is dead; fails closed.",
        when_skip: "Not skipped; every object evaluates ownership and disposal authority.",
        block_refusals: &[],
        block_error_code: Some(ErrorCode::TrustRefused),
        never_overridable: true,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K402",
        id: "provenance.validated-or-proven",
        category: CheckCategory::Session,
        summary: "Object is validated/explicitly registered, zero-deletion auto-reconcilable, or a 5-gate creation-proving hook Git artifact",
        applies_to: ALL_TYPES,
        when_pass: "Object needs no validation, requires zero deletion (auto-reconcile), or passes all 5 auto-eligibility gates for creation-proving hook Git artifacts.",
        when_block: "Object needs validation (unattributed, imported, recovered, revived, hook-captured file/dir, or non-creation-proving hook Git capture like C101 existing-branch or C106 push).",
        when_unknown: "End-of-life proof required for hook auto-eligibility could not be verified; fails closed.",
        when_skip: "Not skipped; provenance is always evaluated.",
        block_refusals: &[],
        block_error_code: Some(ErrorCode::NotCleanable),
        never_overridable: true,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K403",
        id: "object.no-open-blockers",
        category: CheckCategory::Session,
        summary: "Object has no open, unsatisfied, or unevaluated blockers",
        applies_to: ALL_TYPES,
        when_pass: "All blockers on this object are resolved or freshly satisfied.",
        when_block: "One or more open agent/human/checked blockers remain unsatisfied or unevaluated.",
        when_unknown: "A checked blocker could not be evaluated (offline, auth, or rate-limit); fails closed.",
        when_skip: "Object has zero blockers attached.",
        block_refusals: &[RefusalKey::UnevaluatedBlocker],
        block_error_code: Some(ErrorCode::NotCleanable),
        never_overridable: false,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K404",
        id: "object.cleanable-status",
        category: CheckCategory::Session,
        summary: "Object status is cleanable (not keep, already cleaned/quarantined, or claimed by another clean)",
        applies_to: ALL_TYPES,
        when_pass: "Object is in an open cleanable state (active, ready, or gone) with no active clean claim.",
        when_block: "Object is pinned (keep), already being cleaned (cleaning/claimed), or already closed.",
        when_unknown: "Object state could not be read consistently; fails closed.",
        when_skip: "Not skipped; lifecycle status is always checked.",
        block_refusals: &[],
        block_error_code: Some(ErrorCode::NotCleanable),
        never_overridable: true,
        since: "0.12.0",
    },
    CheckSpec {
        code: "K405",
        id: "remote.sweep-enabled",
        category: CheckCategory::Session,
        summary: "Live remote-branch deletion is enabled by flags, config, and reversible backup-ref mode",
        applies_to: &["remote-branch"],
        when_pass: "sweep.remote-branches is auto, neither --local-only nor --offline is set, and reversible backup-ref mode is active (sweep clamps hard mode to backup-ref).",
        when_block: "Live remote-branch deletion is opted out via [sweep] remote-branches = \"off\", delete.mode-by-type.remote-branch = \"print\", or --local-only (sweep clamps \"hard\" to reversible \"backup-ref\").",
        when_unknown: "Offline mode prevents live remote-branch verification.",
        when_skip: "Object is not a live remote branch (or remote branch is already absent and only needs local reconciliation).",
        block_refusals: &[],
        block_error_code: Some(ErrorCode::NotCleanable),
        never_overridable: true,
        since: "0.12.0",
    },
];

/// Look up a safety check by fixed code (case-insensitive, e.g. `K101` or `k101`)
/// or exact descriptive slug (e.g. `git.worktree-clean`).
#[must_use]
pub fn find_check(code_or_id: &str) -> Option<&'static CheckSpec> {
    CHECKS
        .iter()
        .find(|c| c.code.eq_ignore_ascii_case(code_or_id) || c.id == code_or_id)
}

/// Filter [`CHECKS`] by optional category and/or object type.
#[must_use]
pub fn filter_checks(
    category: Option<CheckCategory>,
    object_type: Option<&str>,
) -> Vec<&'static CheckSpec> {
    CHECKS
        .iter()
        .filter(|c| category.is_none_or(|cat| c.category == cat))
        .filter(|c| object_type.is_none_or(|ty| c.applies_to.contains(&ty)))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn check_registry_invariants() {
        let mut codes = BTreeSet::new();
        let mut ids = BTreeSet::new();
        for c in CHECKS {
            assert!(
                c.code.starts_with('K') && c.code.len() == 4,
                "invalid code: {}",
                c.code
            );
            assert!(codes.insert(c.code), "duplicate code: {}", c.code);
            assert!(ids.insert(c.id), "duplicate id: {}", c.id);
            assert!(!c.summary.is_empty(), "{} empty summary", c.code);
            assert!(!c.applies_to.is_empty(), "{} empty applies_to", c.code);
            assert!(!c.when_pass.is_empty(), "{} empty when_pass", c.code);
            assert!(!c.when_block.is_empty(), "{} empty when_block", c.code);
            assert!(!c.when_unknown.is_empty(), "{} empty when_unknown", c.code);
            assert!(!c.when_skip.is_empty(), "{} empty when_skip", c.code);
            let expected_prefix = match c.category {
                CheckCategory::Git => "K1",
                CheckCategory::Github => "K2",
                CheckCategory::Fs => "K3",
                CheckCategory::Session => "K4",
            };
            assert!(
                c.code.starts_with(expected_prefix),
                "{} in category {:?} must start with {expected_prefix}",
                c.code,
                c.category
            );
            assert_eq!(find_check(c.code), Some(c));
            assert_eq!(find_check(&c.code.to_ascii_lowercase()), Some(c));
            assert_eq!(find_check(c.id), Some(c));
        }
        assert_eq!(
            CHECKS.len(),
            25,
            "K101..K108, K201..K206, K301..K306, K401..K405"
        );
    }

    /// P41-TS06: `K301` advertises a real `--override` key for the
    /// targeted-clean refusal, and that key parses and is overridable.
    #[test]
    fn k301_maps_the_overridable_stateful_file_key() {
        let k301 = CHECKS.iter().find(|c| c.code == "K301").unwrap();
        let key: RefusalKey = "BROT506:stateful-file"
            .parse()
            .expect("BROT506:stateful-file is a refusal key");
        assert!(
            k301.block_refusals.contains(&key),
            "{:?}",
            k301.block_refusals
        );
        assert!(!key.never_overridable());
        assert!(!key.selects_force());
        assert!(
            k301.refusal_mappings().contains(&"BROT506:stateful-file"),
            "{:?}",
            k301.refusal_mappings()
        );
    }

    #[test]
    fn every_non_custom_refusal_key_is_mapped_by_at_least_one_check() {
        let mapped: BTreeSet<RefusalKey> = CHECKS
            .iter()
            .flat_map(|c| c.block_refusals.iter().copied())
            .collect();
        for &key in RefusalKey::ALL {
            if key == RefusalKey::NoCheck {
                continue;
            }
            assert!(
                mapped.contains(&key),
                "RefusalKey {key} is not mapped by any CheckSpec in CHECKS"
            );
        }
    }

    #[test]
    fn filter_checks_by_category_and_type() {
        let github = filter_checks(Some(CheckCategory::Github), None);
        assert_eq!(github.len(), 6);
        assert!(github.iter().all(|c| c.code.starts_with("K2")));

        let rb = filter_checks(None, Some("remote-branch"));
        assert!(rb.iter().any(|c| c.code == "K107"));
        assert!(rb.iter().any(|c| c.code == "K204"));
        assert!(rb.iter().any(|c| c.code == "K405"));
        assert!(!rb.iter().any(|c| c.code == "K101"));
    }
}
