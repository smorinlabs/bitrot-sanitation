//! Front-door `brot status` and `brot sweep` engine (`P36` Q1–Q4).
//!
//! - `status` is 100% strictly read-only: operates on a read-only store,
//!   computes session liveness in memory only (`liveness_check`), never writes
//!   Git indexes (`GIT_OPTIONAL_LOCKS=0`), never runs external cloud/custom
//!   `--check-command`, and uses bounded-concurrency (`std::thread::scope`,
//!   zero `tokio`) with probe deduplication and a GitHub rate-limit circuit
//!   breaker.
//! - `sweep` reuses the exact same check and eligibility evaluators as `status`
//!   and `object clean` (never bypassing checks, never accepting `--force`,
//!   `--override`, or `--force-agent`), enforces `[clean] policy` for consent
//!   only, runs borrowers-first worktree cleanup followed by live branch
//!   re-evaluation, forces reversible `backup-ref` on Rung 4 remote branches,
//!   reports execution-time races visibly as `raced` (exit 0), and surfaces
//!   mid-execution git/fs errors as `error` (exit 1).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;

use super::clean::CleanRequest;
use super::{Hint, Services};
use crate::checks::{CheckOutcome, CheckState};
use crate::clean::deny::{DenyList, normalize};
use crate::clean::eligibility::{self, EligibilityDecision, EligibilityInput};
use crate::clean::git::branch::{self, parse_github_slug};
use crate::clean::git::nested::batch_worktree_order;
use crate::clean::git::remote;
use crate::clean::git::repo_filters;
use crate::clean::git::worktree_checks;
use crate::clean::ignored::{self, IgnoredBlockReason, IgnoredVerdict};
use crate::clean::mode;
use crate::clean::sanity::{self, SanityContext};
use crate::clean::{EndOfLifeProof, RefusalKey};
use crate::config::{CheckPrMerge, CleanPolicy, Config, DeleteMode, SweepRemoteBranches};
use crate::context::{Caller, ResolvedContext, SessionRef};
use crate::error::{BrotError, ErrorCode};
use crate::model::{
    Action, ActionRow, BlockerKind, BlockerState, ConditionKind, Liveness, ObjectId, ObjectRow,
    SessionId, Source, Status, StatusUpdate, ValidationReason,
};
use crate::ports::{
    BranchPrInfo, BranchProtection, CleanPorts, EvalPorts, ForgeEffects, ForgeFailure, ForgePort,
    FsPort, GitCall, GitClass, GitEnd, GitOutput, GitRunPort, LivenessPort, LockMode, LockName,
    PrInfo, PrState, RepoPrBatch,
};
use crate::store::{self, StoreRead};
use crate::types::{
    CheckPorts, Condition, Existence, Locator, ObjectView, PlanPorts, Tri, evaluate_declared,
};

/// Maximum concurrent evaluation workers (`std::thread::scope`, zero `tokio`).
const MAX_CONCURRENCY: usize = 8;

/// Default overall reporting wall-clock budget for `brot status` (25 seconds).
/// Items still pending once the budget expires cleanly report `unknown`
/// (`reporting time budget exceeded`) instead of hanging for minutes.
pub const DEFAULT_STATUS_BUDGET: Duration = Duration::from_secs(25);

/// High-level diagnostic bucket for one object in `status` / `sweep`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum StatusBucket {
    /// Ready to auto-reconcile or auto-clean safely with zero overrides.
    Ready,
    /// Dirty trees, stateful/unknown ignored files, nested repos, escaping symlinks,
    /// deny-list, caller cwd, locked/active git ops, or remote URL drift.
    DataAtRisk,
    /// Active work not yet merged: open PRs, stacked open PRs, unmerged branches,
    /// unpushed commits, or branches that have not advanced past `creation_sha`.
    NotFinished,
    /// Needs manual review or validation: `brot object validate <id>` (`K402`),
    /// legacy locally-merged branch missing `creation_sha`, or detached HEAD.
    NeedsReview,
    /// Open blockers, checked-out branch, default/protected/reused branch,
    /// remote sweep opt-out, view-only caller, or cloud/custom external check.
    Blocked,
    /// Owned by another live session, outside agent's disposal authority, or
    /// linked only via an inferred session rule (`K401`).
    OtherSessions,
    /// Check could not complete (offline, gh failure, rate-limited, reporting
    /// time budget exceeded, unreadable cache); always fail-closed.
    Unknown,
    /// Pinned (`keep`) or active clean claim (`cleaning`).
    Pinned,
    /// Already moved to quarantine (`quarantined`); held for purge.
    Quarantined,
}

impl StatusBucket {
    /// Human-readable kebab-case label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::DataAtRisk => "data-at-risk",
            Self::NotFinished => "not-finished",
            Self::NeedsReview => "needs-review",
            Self::Blocked => "blocked",
            Self::OtherSessions => "other-sessions",
            Self::Unknown => "unknown",
            Self::Pinned => "pinned",
            Self::Quarantined => "quarantined",
        }
    }
}

/// Execution verdict for one object in `status` or `sweep`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SweepVerdict {
    /// Preview only (`status` or `sweep --dry-run`): ready to sweep.
    Ready,
    /// Executed zero-deletion reconciliation (merged/closed PR, confirmed-absent, deleted remote branch).
    Reconciled,
    /// Executed reversible cleanup (`archive` / `backup-ref` / `quarantine` / `trash`).
    Swept,
    /// Not eligible (data-at-risk, needs-validation, blocked, unknown, pinned) or declined.
    Skipped,
    /// Eligible before execution, but state changed mid-flight (exit 0; visibly reported).
    Raced,
    /// Mid-execution git/fs/transport error (causes exit 1).
    Error,
}

/// Planned action for an eligible object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlannedAction {
    /// Zero-deletion reconciliation (no disk or remote deletion).
    Reconcile,
    /// Reversible cleanup via `object_clean`.
    Clean,
    /// Not eligible to act.
    Skip,
}

/// Resolved scope header (shown on every `status` / `sweep` invocation; Q3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScopeDiagnostic {
    /// `session`, `repo`, or `all`.
    pub kind: &'static str,
    /// Resolved scope identifier (session ID/harness, repo common dir, or `"all"`).
    pub target: String,
    /// How the scope was detected (`via CLAUDE_CODE_SESSION_ID`, `via cwd`, `via --repo`, etc.).
    pub via: String,
    /// Whether this invocation is view-only (unattributed, or agent `--session`).
    pub view_only: bool,
    /// Count of outstanding tracked objects outside the current repository (for repo scope footer).
    pub outside_repo_count: usize,
    /// Count of same-repo unowned/orphaned outstanding objects (for agent 1-line footer).
    pub same_repo_unowned_count: usize,
    /// Fork-parent hints from D-21 scope (`scope_hints`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fork_hints: Vec<Hint>,
}

/// Primary deciding check surfaced inline in the compact 1-row-per-object table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DecidingCheck {
    /// Fixed check code (`K101`–`K405`).
    pub code: &'static str,
    /// Descriptive safety-direction slug.
    pub id: &'static str,
    /// Four-state outcome.
    pub state: CheckState,
    /// Concise inline reason.
    pub detail: String,
}

/// Evaluated (and optionally swept) state of one tracked object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusSweepItem {
    /// Saved local cleanup requests, independent of the readiness verdict.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub watches: Vec<super::watch::Summary>,
    /// Local completion and assignment history, independent of the cleanup verdict.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub handoffs: Vec<super::handoff::Receipt>,
    /// Object ID (`obj_<n>`).
    pub id: ObjectId,
    /// Display object type (`remote-branch` for remote branches; otherwise `row.type_key`).
    #[serde(rename = "type")]
    pub type_key: String,
    /// Human-readable locator without `<type>:` prefix.
    pub locator: String,
    /// Stored status before evaluation.
    pub status: Status,
    /// Whether `objects.needs_validation` is currently set.
    pub needs_validation: bool,
    /// Effective provenance reason when `needs_validation` is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validation_reason: Option<ValidationReason>,
    /// Diagnostic bucket.
    pub bucket: StatusBucket,
    /// Execution verdict (`ready` in `status`/`--dry-run`, else `swept`/`reconciled`/`skipped`/`raced`/`error`).
    pub verdict: SweepVerdict,
    /// Primary check driving this item's bucket/verdict.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deciding_check: Option<DecidingCheck>,
    /// Planned action (`reconcile`, `clean`, or `skip`).
    pub planned_action: PlannedAction,
    /// Effective reversible delete mode when `planned_action == Clean`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<DeleteMode>,
    /// Merged PR URL, when proven via a merged GitHub PR (printed beside restore command for Rung 4!).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// Exact restore command after a reversible clean (`brot object restore obj_<n>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restore_command: Option<String>,
    /// Execution note (what happened during sweep, race detail, or error text).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome_note: Option<String>,
    /// Error code when `verdict == SweepVerdict::Error`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<&'static str>,
    /// Structured `B1` `.env`/ignored-loss report for live worktrees
    /// (L2-CLEAN-PLAN).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignored_loss: Option<crate::clean::ignored::IgnoredLossReport>,
    /// Full 4-state check outcomes (`K101`–`K405`).
    pub checks: Vec<CheckOutcome>,
    /// Internal: worktree path blocking this branch (`K103`), used for post-worktree live re-evaluation.
    #[serde(skip)]
    checked_out_in: Option<PathBuf>,
    /// Internal: whether a stale tracking-ref hint (`brot sweep --fetch`) applies.
    #[serde(skip)]
    stale_tracking_hint: bool,
    /// Internal: underlying worktree path for borrowers-first ordering.
    #[serde(skip)]
    worktree_path: Option<PathBuf>,
    /// Internal: whether this object is a remote branch.
    #[serde(skip)]
    is_remote_branch: bool,
    /// Internal: stored locator parsed once.
    #[serde(skip)]
    stored_locator: Option<Locator>,
    /// Internal: end-of-life proof computed during evaluation (for PR state /
    /// merge SHA binding in `plan_fingerprint`).
    #[serde(skip)]
    proof: Option<EndOfLifeProof>,
    /// Internal: row snapshot for re-evaluation.
    #[serde(skip)]
    row: Option<ObjectRow>,
}

/// Summary counters for `status` and `sweep`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct StatusSweepSummary {
    /// Total outstanding objects evaluated in scope.
    pub evaluated: usize,
    /// Ready to sweep / reconcile (in `status` or `--dry-run`).
    pub ready: usize,
    /// Zero-deletion reconciliations executed.
    pub reconciled: usize,
    /// Reversible cleanups executed.
    pub swept: usize,
    /// Execution-time races caught safely (exit 0).
    pub raced: usize,
    /// Mid-execution git/fs/transport errors (exit 1).
    pub errors: usize,
    /// Items in `DataAtRisk`.
    pub data_at_risk: usize,
    /// Items in `NotFinished`.
    pub not_finished: usize,
    /// Items in `NeedsReview`.
    pub needs_review: usize,
    /// Items in `Blocked`.
    pub blocked: usize,
    /// Items in `OtherSessions`.
    pub other_sessions: usize,
    /// Items in `Unknown` (fail-closed).
    pub unknown: usize,
    /// Items in `Pinned` (`keep` / `cleaning` / active claim).
    pub pinned: usize,
    /// Items in `Quarantined` (held for purge).
    pub quarantined: usize,
}

/// Complete report returned by `brot status` and `brot sweep`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusSweepReport {
    /// `"status"` or `"sweep"`.
    pub command: &'static str,
    /// `false` when the database does not exist or an ambient agent session is not yet registered.
    pub registered: bool,
    /// Scope header and diagnostics.
    pub scope: ScopeDiagnostic,
    /// Effective `[clean] policy`.
    pub policy: CleanPolicy,
    /// Canonical SHA-256 fingerprint of the sweep's planned ready set,
    /// effects, content-hashed filesystem manifests, Git SHAs, ignored-loss
    /// reports, and effective policy (`Some` for `brot sweep`, `None` for
    /// `brot status`; ADR-0001 §3.2 item 4, `Q3.B`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_fingerprint: Option<String>,
    /// Whether `--dry-run` was set.
    pub dry_run: bool,
    /// Whether `--offline` was set.
    pub offline: bool,
    /// Whether `--local-only` was set.
    pub local_only: bool,
    /// Repositories refreshed via `brot sweep --fetch` (`refs/remotes/*` only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fetched_repos: Vec<String>,
    /// Whether the GitHub rate-limit circuit breaker tripped during evaluation.
    pub rate_limited: bool,
    /// Whether the overall reporting time budget expired before every item finished.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub budget_exceeded: bool,
    /// Whether `status` recommends `brot sweep --fetch` for unmerged branches with remotes.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub suggest_fetch: bool,
    /// Aggregate summary counts.
    pub summary: StatusSweepSummary,
    /// Evaluated items in canonical order.
    pub items: Vec<StatusSweepItem>,
    /// Unregistered worktrees and branches that were created while one of the
    /// calling session's commands ran (P54). Only in `status` and `session
    /// report` for the caller's own session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub possibly_yours: Vec<super::PossiblyYours>,
    /// What that search could not check.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub possibly_yours_incomplete: Vec<String>,
    /// Actionable one-line next step for humans and agents.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_action: Option<String>,
    /// Whether `--details` was requested (controls table expansion).
    #[serde(skip)]
    pub details: bool,
    /// Optional `--explain <id>` filter.
    #[serde(skip)]
    pub explain: Option<ObjectId>,
    /// Post-render failure for exit codes (R6.3): e.g. `BROT205` consent needed
    /// after preview, or exit 1 on mid-execution errors.
    #[serde(skip)]
    pub exit_error: Option<BrotError>,
}

/// Inputs for `brot status`.
pub struct StatusRequest<'a> {
    /// Resolved caller identity & detection source.
    pub context: &'a ResolvedContext,
    /// Explicit `--repo <path>`.
    pub repo: Option<&'a Path>,
    /// `--all`.
    pub all: bool,
    /// `--offline`: zero network calls.
    pub offline: bool,
    /// `--local-only`: read PRs, skip live remote-branch deletion.
    pub local_only: bool,
    /// `--details`: expand all checks per item.
    pub details: bool,
    /// `--explain <id>`: focus on one object with full check breakdown.
    pub explain: Option<ObjectId>,
    /// Caller working directory.
    pub cwd: Option<&'a Path>,
    /// Effective config.
    pub config: &'a Config,
    /// Forge port for checked blockers.
    pub forge: &'a dyn ForgePort,
    /// Session liveness port.
    pub liveness: &'a dyn LivenessPort,
    /// Clean ports (read-only subsets used during `status`).
    pub clean: &'a CleanPorts<'a>,
    /// Optional reporting wall-clock budget override (`None` uses [`DEFAULT_STATUS_BUDGET`]
    /// in `status` / `sweep --dry-run`, and unbounded in live `sweep`).
    pub budget: Option<Duration>,
}

/// Inputs for `brot sweep`.
pub struct SweepRequest<'a> {
    /// Shared evaluation inputs.
    pub status: StatusRequest<'a>,
    /// `--dry-run`.
    pub dry_run: bool,
    /// `--fetch` (single non-interactive `git fetch --no-prune`, `refs/remotes/*` only).
    pub fetch: bool,
    /// `-y` / `--yes`.
    pub yes: bool,
    /// `--expect-plan <fp>`: canonical `plan_fingerprint` from `brot sweep
    /// --dry-run` required by `Q3.B` for non-TTY confirmation policies and
    /// drift verification (`BROT509` on mismatch).
    pub expect_plan: Option<&'a str>,
    /// `--fail-fast`.
    pub fail_fast: bool,
    /// `--no-input`.
    pub no_input: bool,
    /// Interactive confirmation callback at a TTY.
    pub confirm: &'a dyn Fn(&str) -> Result<bool, BrotError>,
}

/// Single-call read-only end-of-session report built on `brot status` core
/// (replaces the 6-command `end_report.md` recipe; `L4-INTROSPECT-STATIC`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionReport {
    /// `false` when the database does not exist or an ambient agent session is
    /// not yet registered.
    pub registered: bool,
    /// Calling session summary with live in-memory liveness applied, when the
    /// calling session exists in the registry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<super::SessionSummary>,
    /// Live readiness, scope, and safety check evaluation from PR #86 `brot status` core.
    pub status: StatusSweepReport,
    /// Outstanding objects in scope with trust, registration counts, open
    /// blocker counts, and live in-memory `orphaned` state.
    pub objects: Vec<super::ObjectSummary>,
    /// Open blockers on objects in scope, agent blockers first.
    pub blockers: Vec<super::BlockerView>,
    /// Objects in scope requiring validation, with origin labels.
    pub needs_validation: Vec<super::ValidationItem>,
    /// Orphaned outstanding objects in the current repository or workspace
    /// (all machine orphans under `--all`), candidates for `brot object adopt`.
    pub workspace_orphans: Vec<super::ObjectSummary>,
    /// Held quarantine items and held Git backup refs (recoverable as of this check).
    pub quarantine: super::QuarantineList,
}

/// Build an empty read-only [`SessionReport`] when no database file exists yet,
/// still enforcing explicit scope validation (`BROT201` / `BROT301`).
///
/// # Errors
/// Same as [`preflight_missing_db`].
pub fn preflight_missing_db_session_report(
    req: &StatusRequest<'_>,
    git: &dyn crate::ports::GitPort,
) -> Result<SessionReport, BrotError> {
    let status = preflight_missing_db("status", req, git)?;
    Ok(SessionReport {
        registered: false,
        session: None,
        status,
        objects: Vec::new(),
        blockers: Vec::new(),
        needs_validation: Vec::new(),
        workspace_orphans: Vec::new(),
        quarantine: super::QuarantineList::default(),
    })
}

/// Authorization and scope pre-flight check that runs BEFORE even touching the
/// database (so missing DBs still enforce `BROT402`, `BROT201`, and `BROT301`
/// for explicit `--repo` / `--session`!).
///
/// # Errors
/// `BROT402` (exit 4) for unattributed or agent `--session` sweep;
/// `BROT201` (exit 2) for human outside Git without explicit scope;
/// `BROT301` (exit 3) for explicit `--repo` that is not a valid Git repo or
/// explicit `--session` when no database exists.
pub fn preflight_missing_db(
    command: &'static str,
    req: &StatusRequest<'_>,
    git: &dyn crate::ports::GitPort,
) -> Result<StatusSweepReport, BrotError> {
    let is_sweep = command == "sweep";
    if is_sweep {
        enforce_sweep_auth(req.context)?;
    }
    validate_scope_flags(req)?;
    let scope = resolve_missing_db_scope(req, git)?;
    let next_action = Some(
        "nothing registered yet; run 'brot object register …' or install hooks with 'brot skill install'"
            .to_owned(),
    );
    Ok(StatusSweepReport {
        command,
        registered: false,
        scope,
        policy: req.config.clean.policy,
        plan_fingerprint: None,
        dry_run: false,
        offline: req.offline,
        local_only: req.local_only,
        fetched_repos: Vec::new(),
        rate_limited: false,
        budget_exceeded: false,
        suggest_fetch: false,
        summary: StatusSweepSummary::default(),
        items: Vec::new(),
        possibly_yours: Vec::new(),
        possibly_yours_incomplete: Vec::new(),
        next_action,
        details: req.details,
        explain: req.explain,
        exit_error: None,
    })
}

/// Reject conflicting scope flags (`--session` combined with `--all` or `--repo`).
fn validate_scope_flags(req: &StatusRequest<'_>) -> Result<(), BrotError> {
    if req.context.explicit_session_flag && (req.all || req.repo.is_some()) {
        return Err(BrotError::new(
            ErrorCode::Usage,
            "'--session' cannot be combined with '--all' or '--repo'",
        )
        .with_hint("pass only one of --session <id>, --repo <path>, or --all"));
    }
    Ok(())
}

/// Enforce `sweep` caller authorization (`BROT402`, exit 4).
pub fn enforce_sweep_auth(context: &ResolvedContext) -> Result<(), BrotError> {
    if context.caller.source == Source::Unattributed {
        return Err(BrotError::new(
            ErrorCode::TrustRefused,
            "cannot run 'brot sweep' from an unattributed caller (no session and no TTY)",
        )
        .with_hint(
            "run 'brot status' to inspect, or run 'brot sweep' from a TTY or tracked agent session",
        ));
    }
    if context.explicit_session_flag && !context.is_human_tty_session_target() {
        return Err(BrotError::new(
            ErrorCode::TrustRefused,
            "'--session' is view-only for agents in 'brot sweep'",
        )
        .with_hint(
            "run 'brot status --session <id>' to inspect another session, or run 'brot sweep' without '--session' for your own session",
        ));
    }
    Ok(())
}

fn resolve_missing_db_scope(
    req: &StatusRequest<'_>,
    git: &dyn crate::ports::GitPort,
) -> Result<ScopeDiagnostic, BrotError> {
    if let Some(id) = req.explain {
        return Err(BrotError::new(
            ErrorCode::NotFound,
            format!("object {id} is not registered (no database)"),
        ));
    }
    if req.all {
        return Ok(ScopeDiagnostic {
            kind: "all",
            target: "all".to_owned(),
            via: "--all".to_owned(),
            view_only: req.context.caller.source == Source::Unattributed,
            outside_repo_count: 0,
            same_repo_unowned_count: 0,
            fork_hints: Vec::new(),
        });
    }
    if let Some(repo_arg) = req.repo {
        let common = git.common_dir(repo_arg).map_err(|_| {
            BrotError::new(
                ErrorCode::NotFound,
                format!("git repository not found at {}", repo_arg.display()),
            )
            .with_hint("pass a path inside a git repository, or pass --all")
        })?;
        return Ok(ScopeDiagnostic {
            kind: "repo",
            target: common.display().to_string(),
            via: "via --repo".to_owned(),
            view_only: req.context.caller.source == Source::Unattributed,
            outside_repo_count: 0,
            same_repo_unowned_count: 0,
            fork_hints: Vec::new(),
        });
    }
    if let Some(sref) = &req.context.caller.session {
        if req.context.explicit_session_flag {
            return Err(BrotError::new(
                ErrorCode::NotFound,
                format!(
                    "session '{}' is not registered (no database)",
                    format_session_ref(sref)
                ),
            ));
        }
        return Ok(ScopeDiagnostic {
            kind: "session",
            target: format_session_ref(sref),
            via: format!("via {}", req.context.via.as_str()),
            view_only: false,
            outside_repo_count: 0,
            same_repo_unowned_count: 0,
            fork_hints: Vec::new(),
        });
    }
    if req.context.caller.source == Source::Human {
        let Some(cwd) = req.cwd else {
            return Err(outside_git_error());
        };
        let common = git.common_dir(cwd).map_err(|_| outside_git_error())?;
        return Ok(ScopeDiagnostic {
            kind: "repo",
            target: common.display().to_string(),
            via: "via cwd".to_owned(),
            view_only: false,
            outside_repo_count: 0,
            same_repo_unowned_count: 0,
            fork_hints: Vec::new(),
        });
    }
    // Unattributed status with no DB: report NOT REGISTERED cleanly.
    if let Some(cwd) = req.cwd
        && let Ok(common) = git.common_dir(cwd)
    {
        return Ok(ScopeDiagnostic {
            kind: "repo",
            target: common.display().to_string(),
            via: "unattributed; via cwd".to_owned(),
            view_only: true,
            outside_repo_count: 0,
            same_repo_unowned_count: 0,
            fork_hints: Vec::new(),
        });
    }
    Ok(ScopeDiagnostic {
        kind: "all",
        target: "all".to_owned(),
        via: "unattributed".to_owned(),
        view_only: true,
        outside_repo_count: 0,
        same_repo_unowned_count: 0,
        fork_hints: Vec::new(),
    })
}

fn outside_git_error() -> BrotError {
    BrotError::new(
        ErrorCode::Usage,
        "not inside a git repository; refusing machine-wide default",
    )
    .with_hint("pass --repo <path>, --session <id>, or --all")
}

fn format_session_ref(sref: &SessionRef) -> String {
    match sref {
        SessionRef::Id(id) => id.to_string(),
        SessionRef::Harness(h, id) => format!("{h}:{id}"),
    }
}

/// Internal resolved scope used to filter rows and compute disposal authority.
#[derive(Debug, Clone)]
enum ResolvedScope {
    All,
    Repo {
        common_dir: PathBuf,
    },
    Session {
        human_tty_target: bool,
        view_only: bool,
    },
    UnregisteredSession,
}

struct ScopePlan {
    resolved: ResolvedScope,
    caller_source: Source,
    diagnostic: ScopeDiagnostic,
    candidates: Vec<ObjectRow>,
    effective_liveness: BTreeMap<SessionId, Liveness>,
    /// Objects judged orphaned by live in-memory `liveness_check`.
    live_orphaned: BTreeSet<ObjectId>,
    /// For agent callers: sessions within disposal authority + own continuation chain.
    agent_authority: Option<(BTreeSet<SessionId>, BTreeSet<SessionId>)>,
    /// For human `--session` targets: own verified continuation chain of the targeted session.
    human_target_continuations: BTreeSet<SessionId>,
    /// Objects reached only via inferred session links (strictly non-sweepable for agents).
    inferred_only: BTreeMap<ObjectId, String>,
    /// Newest `import` action row for `effective_validation_reason`.
    newest_import: Option<ActionRow>,
    /// Mapping from normalized worktree path -> tracked worktree ObjectId (for K103 linkage).
    worktree_by_path: BTreeMap<PathBuf, ObjectId>,
}

type PrListCache = SingleFlight<(String, String), Result<Vec<BranchPrInfo>, ForgeFailure>>;
type RepoBatchCache = SingleFlight<String, Option<Result<RepoPrBatch, ForgeFailure>>>;
type GitReadKey = (
    PathBuf,
    Option<PathBuf>,
    Vec<(String, String)>,
    u8,
    Vec<String>,
);
type ScopeTuple = (
    ResolvedScope,
    ScopeDiagnostic,
    Vec<ObjectRow>,
    Option<(BTreeSet<SessionId>, BTreeSet<SessionId>)>,
    BTreeSet<SessionId>,
    BTreeMap<ObjectId, String>,
);

/// Panic-safe in-flight coalescing cache (`std::sync::{Mutex, Condvar}`, zero `tokio`).
/// Concurrent workers requesting the same key wait for the first caller's probe
/// instead of spawning duplicate `git` or `gh` subprocesses.
struct SingleFlight<K, V> {
    state: Mutex<BTreeMap<K, FlightEntry<V>>>,
    cv: Condvar,
}

enum FlightEntry<V> {
    InFlight,
    Ready(V),
}

struct FlightGuard<'a, K: Ord + Clone, V> {
    sf: &'a SingleFlight<K, V>,
    key: Option<K>,
}

impl<K: Ord + Clone, V> Drop for FlightGuard<'_, K, V> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let mut map = self
                .sf
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(map.get(&key), Some(FlightEntry::InFlight)) {
                map.remove(&key);
            }
            self.sf.cv.notify_all();
        }
    }
}

impl<K: Ord + Clone, V: Clone> SingleFlight<K, V> {
    fn new() -> Self {
        Self {
            state: Mutex::new(BTreeMap::new()),
            cv: Condvar::new(),
        }
    }

    fn get_or_compute(&self, key: K, compute: impl FnOnce() -> V) -> V {
        {
            let mut map = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            loop {
                match map.get(&key) {
                    Some(FlightEntry::Ready(v)) => return v.clone(),
                    Some(FlightEntry::InFlight) => {
                        map = self
                            .cv
                            .wait(map)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                    None => {
                        map.insert(key.clone(), FlightEntry::InFlight);
                        break;
                    }
                }
            }
        }
        let mut guard = FlightGuard {
            sf: self,
            key: Some(key.clone()),
        };
        let value = compute();
        let mut map = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.insert(key, FlightEntry::Ready(value.clone()));
        guard.key = None;
        self.cv.notify_all();
        value
    }

    fn get_or_try_cache(
        &self,
        key: K,
        compute: impl FnOnce() -> io::Result<V>,
        should_cache: impl FnOnce(&V) -> bool,
    ) -> io::Result<V> {
        {
            let mut map = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            loop {
                match map.get(&key) {
                    Some(FlightEntry::Ready(v)) => return Ok(v.clone()),
                    Some(FlightEntry::InFlight) => {
                        map = self
                            .cv
                            .wait(map)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                    None => {
                        map.insert(key.clone(), FlightEntry::InFlight);
                        break;
                    }
                }
            }
        }
        let mut guard = FlightGuard {
            sf: self,
            key: Some(key.clone()),
        };
        let res = compute();
        let mut map = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &res {
            Ok(val) if should_cache(val) => {
                map.insert(key, FlightEntry::Ready(val.clone()));
            }
            _ => {
                map.remove(&key);
            }
        }
        guard.key = None;
        self.cv.notify_all();
        res
    }
}

fn git_class_tag(class: GitClass) -> u8 {
    match class {
        GitClass::Read => 1,
        GitClass::Completeness => 2,
        GitClass::Write => 3,
        GitClass::WorktreeRemove => 4,
    }
}

fn parse_github_pr_url(url: &str) -> Option<(String, u64)> {
    let slug = super::github_pr_slug(url)?;
    let trimmed = url.trim().trim_end_matches('/');
    let num_str = trimmed.rsplit('/').next()?;
    let num = num_str.parse::<u64>().ok().filter(|n| *n > 0)?;
    Some((slug, num))
}

/// Thread-safe deduplicating & repo-batching probe cache with in-flight
/// coalescing, an overall reporting time budget, and a shared GitHub
/// rate-limit circuit breaker (`std::sync`, zero `tokio`).
struct ProbeCache<'a> {
    forge_effects: &'a dyn ForgeEffects,
    forge_port: &'a dyn ForgePort,
    git: &'a dyn GitRunPort,
    fs: &'a dyn FsPort,
    offline: bool,
    deadline: Option<Instant>,
    rate_limited: AtomicBool,
    budget_exceeded: AtomicBool,
    multi_object_repos: BTreeSet<PathBuf>,
    batch_slugs: Mutex<BTreeSet<String>>,
    repo_batches: RepoBatchCache,
    pr_infos: SingleFlight<String, Result<PrInfo, ForgeFailure>>,
    branch_prs: PrListCache,
    base_prs: PrListCache,
    protections: SingleFlight<(String, String), Result<BranchProtection, ForgeFailure>>,
    pr_states: SingleFlight<String, Result<PrState, String>>,
    git_reads: SingleFlight<GitReadKey, GitOutput>,
}

impl<'a> ProbeCache<'a> {
    fn new(
        forge_effects: &'a dyn ForgeEffects,
        forge_port: &'a dyn ForgePort,
        git: &'a dyn GitRunPort,
        fs: &'a dyn FsPort,
        offline: bool,
        deadline: Option<Instant>,
        candidates: &[ObjectRow],
    ) -> Self {
        let mut repo_counts: BTreeMap<PathBuf, usize> = BTreeMap::new();
        let mut local_repo_counts: BTreeMap<PathBuf, usize> = BTreeMap::new();
        let mut slug_counts: BTreeMap<String, usize> = BTreeMap::new();
        for row in candidates {
            if matches!(
                row.status,
                Status::Quarantined | Status::Keep | Status::Cleaning | Status::Cleaned
            ) {
                continue;
            }
            if !matches!(row.type_key.as_str(), "branch" | "worktree" | "pr") {
                continue;
            }
            let map = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(
                &row.locator_json,
            )
            .ok();
            let common_dir = row
                .provenance
                .repo_common_dir
                .as_deref()
                .or_else(|| {
                    map.as_ref()
                        .and_then(|m| m.get("repo"))
                        .and_then(serde_json::Value::as_str)
                })
                .map(|p| normalize(Path::new(p)));
            let parsed_slug = map
                .as_ref()
                .and_then(|m| m.get("url"))
                .and_then(serde_json::Value::as_str)
                .and_then(|u| {
                    if row.type_key == "pr" {
                        super::github_pr_slug(u)
                    } else {
                        parse_github_slug(u)
                    }
                });
            if let Some(dir) = &common_dir {
                *repo_counts.entry(dir.clone()).or_insert(0) += 1;
            }
            if let Some(slug) = parsed_slug {
                *slug_counts.entry(slug.to_ascii_lowercase()).or_insert(0) += 1;
            } else if let Some(dir) = common_dir {
                *local_repo_counts.entry(dir).or_insert(0) += 1;
            }
        }
        let multi_object_repos: BTreeSet<PathBuf> = repo_counts
            .into_iter()
            .filter(|(_, n)| *n >= 2)
            .map(|(p, _)| p)
            .collect();
        let total_gh_candidates: usize =
            local_repo_counts.values().sum::<usize>() + slug_counts.values().sum::<usize>();
        let batch_slugs: BTreeSet<String> = slug_counts
            .iter()
            .filter(|(_, n)| **n >= 2)
            .map(|(s, _)| s.clone())
            .collect();
        let cache = Self {
            forge_effects,
            forge_port,
            git,
            fs,
            offline,
            deadline,
            rate_limited: AtomicBool::new(false),
            budget_exceeded: AtomicBool::new(false),
            multi_object_repos,
            batch_slugs: Mutex::new(batch_slugs),
            repo_batches: SingleFlight::new(),
            pr_infos: SingleFlight::new(),
            branch_prs: SingleFlight::new(),
            base_prs: SingleFlight::new(),
            protections: SingleFlight::new(),
            pr_states: SingleFlight::new(),
            git_reads: SingleFlight::new(),
        };
        if !offline && total_gh_candidates >= 2 && !cache.is_budget_exceeded() {
            let has_explicit_slugs = !slug_counts.is_empty();
            for (common_dir, count) in local_repo_counts {
                if count < 2 && !has_explicit_slugs {
                    continue;
                }
                if cache.is_budget_exceeded() {
                    break;
                }
                if let Some(slug) = repo_origin_github_slug(&common_dir, &cache) {
                    let entry = slug_counts.entry(slug.to_ascii_lowercase()).or_insert(0);
                    *entry += count;
                    if *entry >= 2 {
                        cache.enable_batch_slug(&slug);
                    }
                }
            }
        }
        cache
    }

    fn is_rate_limited(&self) -> bool {
        self.rate_limited.load(Ordering::Relaxed)
    }

    fn is_budget_exceeded(&self) -> bool {
        if self.budget_exceeded.load(Ordering::Relaxed) {
            return true;
        }
        if let Some(dl) = self.deadline
            && Instant::now() >= dl
        {
            self.budget_exceeded.store(true, Ordering::Relaxed);
            return true;
        }
        false
    }

    fn is_multi_object_repo(&self, common_dir: &Path) -> bool {
        self.multi_object_repos.contains(&normalize(common_dir))
    }

    fn enable_batch_slug(&self, slug: &str) {
        self.batch_slugs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(slug.to_ascii_lowercase());
    }

    fn should_batch_slug(&self, slug: &str) -> bool {
        self.batch_slugs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&slug.to_ascii_lowercase())
    }

    fn repo_batch(&self, slug: &str) -> Option<Result<RepoPrBatch, ForgeFailure>> {
        if !self.should_batch_slug(slug) {
            return None;
        }
        let key = slug.to_ascii_lowercase();
        self.repo_batches.get_or_compute(key, || {
            if let Err(e) = self.check_breaker() {
                return Some(Err(e));
            }
            let res = self.forge_effects.repo_prs(slug);
            if let Some(ref r) = res {
                self.note_result(r);
            }
            res
        })
    }

    fn check_breaker(&self) -> Result<(), ForgeFailure> {
        if self.offline {
            return Err(ForgeFailure::Network("offline (--offline)".to_owned()));
        }
        if self.is_budget_exceeded() {
            return Err(ForgeFailure::Network(
                "reporting time budget exceeded".to_owned(),
            ));
        }
        if self.is_rate_limited() {
            return Err(ForgeFailure::RateLimited(
                "rate-limited (skipped after earlier GitHub rate limit)".to_owned(),
            ));
        }
        Ok(())
    }

    fn note_result<T>(&self, res: &Result<T, ForgeFailure>) {
        if let Err(f) = res
            && f.is_rate_limited()
        {
            self.rate_limited.store(true, Ordering::Relaxed);
        }
    }
}

impl ForgeEffects for ProbeCache<'_> {
    fn pr_view(&self, url: &str) -> Result<PrState, ForgeFailure> {
        Ok(self.pr_info(url)?.state)
    }

    fn pr_info(&self, url: &str) -> Result<PrInfo, ForgeFailure> {
        self.check_breaker()?;
        if let Some((slug, number)) = parse_github_pr_url(url)
            && let Some(batch_res) = self.repo_batch(&slug)
        {
            let batch = batch_res?;
            if let Some(entry) = batch.prs.iter().find(|e| e.pr.number == number) {
                return Ok(PrInfo {
                    state: entry.pr.state,
                    head_ref: Some(entry.head_ref_name.clone()),
                });
            }
        }
        self.pr_infos.get_or_compute(url.to_owned(), || {
            self.check_breaker()?;
            let res = self.forge_effects.pr_info(url);
            self.note_result(&res);
            res
        })
    }

    fn prs_for_branch(
        &self,
        repo_slug: &str,
        branch: &str,
    ) -> Result<Vec<BranchPrInfo>, ForgeFailure> {
        self.check_breaker()?;
        if let Some(batch_res) = self.repo_batch(repo_slug) {
            match batch_res {
                Ok(batch) if batch.complete => {
                    return Ok(batch
                        .prs
                        .into_iter()
                        .filter(|e| e.head_ref_name == branch)
                        .map(|e| e.pr)
                        .collect());
                }
                Ok(_) => {}
                Err(e) => return Err(e),
            }
        }
        let key = (repo_slug.to_owned(), branch.to_owned());
        self.branch_prs.get_or_compute(key, || {
            self.check_breaker()?;
            let res = self.forge_effects.prs_for_branch(repo_slug, branch);
            self.note_result(&res);
            res
        })
    }

    fn open_prs_by_base(
        &self,
        repo_slug: &str,
        base_branch: &str,
    ) -> Result<Vec<BranchPrInfo>, ForgeFailure> {
        self.check_breaker()?;
        if let Some(batch_res) = self.repo_batch(repo_slug) {
            match batch_res {
                Ok(batch) if batch.complete => {
                    return Ok(batch
                        .prs
                        .into_iter()
                        .filter(|e| e.pr.state == PrState::Open && e.base_ref_name == base_branch)
                        .map(|e| e.pr)
                        .collect());
                }
                Ok(_) => {}
                Err(e) => return Err(e),
            }
        }
        let key = (repo_slug.to_owned(), base_branch.to_owned());
        self.base_prs.get_or_compute(key, || {
            self.check_breaker()?;
            let res = self.forge_effects.open_prs_by_base(repo_slug, base_branch);
            self.note_result(&res);
            res
        })
    }

    fn branch_protection(
        &self,
        repo_slug: &str,
        branch: &str,
    ) -> Result<BranchProtection, ForgeFailure> {
        self.check_breaker()?;
        let key = (repo_slug.to_owned(), branch.to_owned());
        self.protections.get_or_compute(key, || {
            self.check_breaker()?;
            let res = self.forge_effects.branch_protection(repo_slug, branch);
            self.note_result(&res);
            res
        })
    }

    fn pr_close(&self, _url: &str) -> Result<(), ForgeFailure> {
        Err(ForgeFailure::Tool(
            "read-only probe cache never closes PRs".to_owned(),
        ))
    }
}

impl ForgePort for ProbeCache<'_> {
    fn pr_state(&self, url: &str) -> io::Result<PrState> {
        if self.offline {
            return Err(io::Error::other("offline (--offline)"));
        }
        if self.is_budget_exceeded() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "reporting time budget exceeded",
            ));
        }
        if self.is_rate_limited() {
            return Err(io::Error::other("rate-limited"));
        }
        if let Some((slug, number)) = parse_github_pr_url(url)
            && let Some(Ok(batch)) = self.repo_batch(&slug)
            && let Some(entry) = batch.prs.iter().find(|e| e.pr.number == number)
        {
            return Ok(entry.pr.state);
        }
        self.pr_states
            .get_or_compute(url.to_owned(), || {
                if self.is_budget_exceeded() {
                    return Err("reporting time budget exceeded".to_owned());
                }
                if self.is_rate_limited() {
                    return Err("rate-limited".to_owned());
                }
                match self.forge_port.pr_state(url) {
                    Ok(s) => Ok(s),
                    Err(e) => {
                        let msg = e.to_string();
                        if msg.to_ascii_lowercase().contains("rate limit")
                            || msg.to_ascii_lowercase().contains("http 429")
                        {
                            self.rate_limited.store(true, Ordering::Relaxed);
                        }
                        Err(msg)
                    }
                }
            })
            .map_err(io::Error::other)
    }

    fn cancelled(&self) -> bool {
        self.forge_port.cancelled()
    }

    fn signal(&self) -> Option<ErrorCode> {
        self.forge_port.signal()
    }
}

impl ProbeCache<'_> {
    /// Run `git status` with the repository's own filter commands off, so
    /// that a read-only report never runs them (FR-STAT-1).
    fn run_status(&self, call: &GitCall<'_>) -> io::Result<GitOutput> {
        let off = repo_filters::off(&repo_filters::names(self, self.fs, call.cwd)?);
        let mut config = call.config.to_vec();
        config.extend(off.iter().map(|(key, value)| (key.as_str(), *value)));
        self.run_cached(&GitCall {
            config: &config,
            ..*call
        })
    }

    /// The repository filters without which git cannot tell whether the
    /// files it lists as modified in `worktree` changed; `None` when it
    /// lists a change that needs no filter.
    fn filters_needed(&self, worktree: &Path) -> io::Result<Option<BTreeSet<String>>> {
        let names = repo_filters::names(self, self.fs, worktree)?;
        if names.is_empty() {
            return Ok(None);
        }
        let args = worktree_checks::status_args(false);
        let out = self.run(&crate::clean::git::call::plain(
            worktree,
            GitClass::Read,
            &args,
        ))?;
        repo_filters::needed(self, worktree, &names, &out.stdout)
    }
}

impl GitRunPort for ProbeCache<'_> {
    fn run(&self, call: &GitCall<'_>) -> io::Result<GitOutput> {
        if call.args.first() == Some(&"status") {
            return self.run_status(call);
        }
        self.run_cached(call)
    }

    fn alternates_env_set(&self) -> bool {
        self.git.alternates_env_set()
    }
}

impl ProbeCache<'_> {
    fn run_cached(&self, call: &GitCall<'_>) -> io::Result<GitOutput> {
        let is_ls_remote = call.args.first() == Some(&"ls-remote");
        if is_ls_remote && self.offline {
            return Err(io::Error::other("offline (--offline)"));
        }
        if self.is_budget_exceeded() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "reporting time budget exceeded",
            ));
        }
        if matches!(call.class, GitClass::Read | GitClass::Completeness) && call.stdin.is_none() {
            let key: GitReadKey = (
                call.cwd.to_path_buf(),
                call.git_dir.map(Path::to_path_buf),
                call.config
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
                git_class_tag(call.class),
                call.args.iter().map(|s| (*s).to_owned()).collect(),
            );
            return self.git_reads.get_or_try_cache(
                key,
                || {
                    if self.is_budget_exceeded() {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "reporting time budget exceeded",
                        ));
                    }
                    self.git.run(call)
                },
                |out| {
                    if is_ls_remote {
                        out.success()
                    } else {
                        out.end != GitEnd::TimedOut
                    }
                },
            );
        }
        self.git.run(call)
    }
}

impl Services<'_> {
    /// Front-door `brot status` (100% strictly read-only; zero DB writes, zero
    /// Git index writes, skips external cloud `--check-command`).
    ///
    /// # Errors
    /// `BROT201` for human outside Git without explicit scope; `BROT301` for
    /// missing `--repo`, `--session`, or `--explain <id>`.
    pub fn status(&self, req: &StatusRequest<'_>) -> Result<StatusSweepReport, BrotError> {
        validate_scope_flags(req)?;
        let plan = self.build_scope_plan(req, false)?;
        let mut report = self.status_from_plan(req, &plan)?;
        if !report.items.is_empty() {
            let mut watches = store::read(self.store, super::watch::by_object)?;
            for item in &mut report.items {
                item.watches = watches.remove(&item.id).unwrap_or_default();
            }
        }
        Ok(report)
    }

    fn status_from_plan(
        &self,
        req: &StatusRequest<'_>,
        plan: &ScopePlan,
    ) -> Result<StatusSweepReport, BrotError> {
        if matches!(plan.resolved, ResolvedScope::UnregisteredSession) {
            return Ok(StatusSweepReport {
                command: "status",
                registered: false,
                scope: plan.diagnostic.clone(),
                policy: req.config.clean.policy,
                plan_fingerprint: None,
                dry_run: false,
                offline: req.offline,
                local_only: req.local_only,
                fetched_repos: Vec::new(),
                rate_limited: false,
                budget_exceeded: false,
                suggest_fetch: false,
                summary: StatusSweepSummary::default(),
                items: Vec::new(),
                possibly_yours: Vec::new(),
                possibly_yours_incomplete: Vec::new(),
                next_action: Some(
                    "session not yet registered; objects appear here after registration or hook capture"
                        .to_owned(),
                ),
                details: req.details,
                explain: req.explain,
                exit_error: None,
            });
        }
        let deadline = Some(Instant::now() + req.budget.unwrap_or(DEFAULT_STATUS_BUDGET));
        let cache = ProbeCache::new(
            req.clean.forge,
            req.forge,
            req.clean.git,
            self.ports.fs,
            req.offline,
            deadline,
            &plan.candidates,
        );
        let deny = DenyList::build(req.clean.env, req.config)?;
        let items = self.evaluate_candidates(req, plan, &cache, &deny)?;
        let mut report = build_report(
            "status",
            req,
            false,
            Vec::new(),
            plan.diagnostic.clone(),
            items,
            cache.is_rate_limited(),
            cache.is_budget_exceeded(),
            None,
            None,
        );
        // Last, so that it never takes time from the safety checks.
        let search = self.search_for(req, plan, deadline)?;
        report.possibly_yours = search.items;
        report.possibly_yours_incomplete = search.problems;
        if !report.possibly_yours.is_empty() && report.summary.evaluated == 0 {
            report.next_action = Some(
                "check 'Possibly yours': register only what your own command created".to_owned(),
            );
        }
        Ok(report)
    }

    /// [`Self::possibly_yours`] when this report is about the calling
    /// session itself: its commands are the ones compared, and the command
    /// each item comes with registers it for that session.
    fn search_for(
        &self,
        req: &StatusRequest<'_>,
        plan: &ScopePlan,
        deadline: Option<Instant>,
    ) -> Result<super::possibly_yours::Search, BrotError> {
        let session = match &req.context.caller.session {
            Some(sref)
                if matches!(plan.resolved, ResolvedScope::Session { .. })
                    && !req.context.explicit_session_flag
                    && req.explain.is_none() =>
            {
                store::read(self.store, |r| Self::find_session_id(r, sref))?
            }
            _ => None,
        };
        match session {
            Some(id) => self.possibly_yours(id, req.cwd, deadline),
            None => Ok(super::possibly_yours::Search::default()),
        }
    }

    /// Single-call read-only `brot session report` built directly on
    /// [`Self::status`] core: evaluates readiness and safety checks (`K101`–
    /// `K405`), lists scoped objects, open blockers, validation work,
    /// same-workspace orphaned objects, and held quarantine items/backup refs
    /// with zero DB writes and zero background worker spawns.
    ///
    /// # Errors
    /// Same as [`Self::status`].
    pub fn session_report(&self, req: &StatusRequest<'_>) -> Result<SessionReport, BrotError> {
        validate_scope_flags(req)?;
        let plan = self.build_scope_plan(req, false)?;
        let status = self.status_from_plan(req, &plan)?;
        let now = self.clock.now();

        // Resolve workspace / repository context outside the DB lock so
        // `workspace_orphans` never runs git subprocesses inside SQLite read tx.
        let orphan_repo = if req.all {
            None
        } else if let Some(repo_arg) = req.repo {
            self.ports.git.common_dir(repo_arg).ok()
        } else if let Some(cwd) = req.cwd {
            self.ports.git.common_dir(cwd).ok()
        } else {
            None
        };
        let orphan_repo_meta = orphan_repo.as_deref().map(|common| {
            let slug = repo_origin_github_slug(common, req.clean.git);
            let wt_roots = repo_worktree_roots(common, req.clean.git);
            (common.to_path_buf(), slug, wt_roots)
        });
        let orphan_cwd_norm = (!req.all && orphan_repo_meta.is_none())
            .then(|| req.cwd.map(normalize))
            .flatten();
        let orphan_cwd_real = orphan_cwd_norm
            .as_deref()
            .and_then(|p| self.ports.fs.realpath(p).ok());

        let (session, objects, mut blockers, needs_validation, workspace_orphans, quarantine) =
            store::read(self.store, |r| {
                let session = match &req.context.caller.session {
                    Some(sref) => match Self::find_session_id(r, sref)? {
                        Some(sid) => r
                            .session(sid)?
                            .map(|mut row| {
                                if let Some(&live) = plan.effective_liveness.get(&row.id) {
                                    row.liveness = live;
                                }
                                super::session_summary(r, row)
                            })
                            .transpose()?,
                        None => None,
                    },
                    None => None,
                };

                let import = plan.newest_import.as_ref();
                let mut objects = Vec::with_capacity(plan.candidates.len());
                let mut needs_validation = Vec::new();
                let mut candidate_ids = BTreeSet::new();
                for row in &plan.candidates {
                    candidate_ids.insert(row.id);
                    let mut sum = super::summary_with(r, row, import)?;
                    sum.via_inferred_link = plan.inferred_only.get(&row.id).cloned();
                    if plan.live_orphaned.contains(&row.id) {
                        sum.orphaned = true;
                    }
                    if row.needs_validation && row.status.is_outstanding() {
                        let mut item = super::scope::validation_item_with(r, row, import)?;
                        item.object.via_inferred_link = sum.via_inferred_link.clone();
                        item.object.orphaned = sum.orphaned;
                        needs_validation.push(item);
                    }
                    objects.push(sum);
                }

                let blockers: Vec<super::BlockerView> = if candidate_ids.is_empty() {
                    Vec::new()
                } else {
                    r.blockers(None)?
                        .into_iter()
                        .filter(|b| {
                            b.state == BlockerState::Open && candidate_ids.contains(&b.object_id)
                        })
                        .map(super::BlockerView::from)
                        .collect()
                };

                let mut live_owned = BTreeSet::new();
                for s in r.sessions()? {
                    let live = plan
                        .effective_liveness
                        .get(&s.id)
                        .copied()
                        .unwrap_or(s.liveness);
                    if live == Liveness::Active {
                        live_owned.extend(
                            super::scope::continued_objects(r, s.id)?
                                .into_iter()
                                .map(|o| o.id),
                        );
                    }
                }
                if !req.context.explicit_session_flag
                    && let Some(ref s) = session
                {
                    live_owned.extend(
                        super::scope::continued_objects(r, s.id)?
                            .into_iter()
                            .map(|o| o.id),
                    );
                }

                let mut workspace_orphans = Vec::new();
                for row in r.objects(None)? {
                    if !row.status.is_outstanding() {
                        continue;
                    }
                    let is_orphaned = !live_owned.contains(&row.id)
                        && (row.orphaned
                            || plan.live_orphaned.contains(&row.id)
                            || !super::scope::object_owners(r, row.id)?.is_empty());
                    if !is_orphaned {
                        continue;
                    }
                    let matches_workspace = if req.all {
                        true
                    } else if let Some((common, slug, wt_roots)) = &orphan_repo_meta {
                        object_matches_repo(&row, common, slug.as_deref(), wt_roots, self.ports.fs)
                    } else if let Some(cwd_norm) = &orphan_cwd_norm {
                        object_path_under_dir(
                            &row,
                            cwd_norm,
                            orphan_cwd_real.as_deref(),
                            self.ports.fs,
                        )
                    } else {
                        false
                    };
                    if matches_workspace {
                        let mut sum = super::summary_with(r, &row, import)?;
                        sum.orphaned = true;
                        workspace_orphans.push(sum);
                    }
                }
                workspace_orphans.sort_by_key(|o| o.id);

                let quarantine = super::quarantine::quarantine_list_in_tx(r, req.clean.env, now)?;
                Ok((
                    session,
                    objects,
                    blockers,
                    needs_validation,
                    workspace_orphans,
                    quarantine,
                ))
            })?;

        blockers.sort_by_key(|b| (b.kind != BlockerKind::Agent, b.id));
        let registered =
            status.registered && (req.context.caller.session.is_none() || session.is_some());
        Ok(SessionReport {
            registered,
            session,
            status,
            objects,
            blockers,
            needs_validation,
            workspace_orphans,
            quarantine,
        })
    }

    /// Compute the canonical `plan_fingerprint` over all `StatusBucket::Ready`
    /// items of a `brot sweep` invocation using the exact shared serializer
    /// from [`crate::clean::policy::compute_plan_fingerprint`] (including
    /// streaming SHA-256 content digests via `FsAtPort::file_digest` for
    /// ready file/directory/worktree roots).
    fn build_ready_sweep_target(
        &self,
        req: &SweepRequest<'_>,
        item: &StatusSweepItem,
        cache: &ProbeCache<'_>,
        mounts: &crate::clean::walk::MountTable,
        machine_id: &str,
    ) -> Result<crate::clean::policy::CanonicalTarget, BrotError> {
        use crate::clean::policy::{
            CanonicalGitSha, CanonicalTarget, canonical_effect, encode_ignored_exact,
            extract_plan_git_shas, extract_proof_git_shas, hash_walk_manifest,
        };
        use crate::clean::walk::walk;
        use crate::ports::OpenDir;

        let row = item.row.as_ref().ok_or_else(|| {
            BrotError::new(
                ErrorCode::Unexpected,
                format!(
                    "{} missing row snapshot for sweep plan fingerprint",
                    item.id
                ),
            )
        })?;
        let stored = item.stored_locator.as_ref().ok_or_else(|| {
            BrotError::new(
                ErrorCode::Unexpected,
                format!(
                    "{} missing stored locator for sweep plan fingerprint",
                    item.id
                ),
            )
        })?;

        if item.planned_action == PlannedAction::Reconcile {
            let mut git_shas = extract_proof_git_shas(&row.locator_key, item.proof.as_ref());
            if item.is_remote_branch {
                git_shas.push(CanonicalGitSha {
                    kind: "remote-absent".to_owned(),
                    name: row.locator_key.clone(),
                    value: "absent".to_owned(),
                });
            }
            return Ok(CanonicalTarget {
                handoff: None,
                id: item.id,
                type_key: row.type_key.clone(),
                canonical_locator: row.locator_key.clone(),
                outcome_kind: "reconcile".to_owned(),
                delete_mode: None,
                effective_policy: req.status.config.clean.policy,
                risk_class: crate::clean::RiskClass::Low,
                effects: Vec::new(),
                manifests: Vec::new(),
                git_shas,
                ignored_exact_hex: Vec::new(),
                ignored_loss: item.ignored_loss.clone(),
                refusals: Vec::new(),
                pre_gate_refusals: Vec::new(),
            });
        }

        let t = self.types.get(&row.type_key)?;
        let effective_mode = item.mode.unwrap_or(DeleteMode::Quarantine);
        let check_ports = CheckPorts {
            local: self.ports,
            at: req.status.clean.at,
            mounts: req.status.clean.mounts,
            git: cache,
            forge: cache,
            check_pr_merge: req.status.config.clean.check_pr_merge,
            delete_mode: Some(effective_mode),
            env: req.status.clean.env,
        };
        let obj_view = ObjectView {
            id: row.id,
            locator: stored,
            stored: row.status,
            commands: &row.commands,
        };
        let plan = t.plan_clean(
            &obj_view,
            effective_mode,
            &PlanPorts {
                check: check_ports,
                forge: cache,
                machine_id,
            },
        )?;
        let mut hashed_manifests = Vec::with_capacity(plan.roots.len());
        for root in &plan.roots {
            if req.dry_run && cache.is_budget_exceeded() {
                return Err(BrotError::new(
                    ErrorCode::Io,
                    "reporting time budget exceeded while hashing sweep plan",
                ));
            }
            let manifest = if root.must_be_absent {
                sanity::prove_absent(req.status.clean.at, &root.path)?;
                None
            } else {
                let parent_path = root.path.parent().ok_or_else(|| {
                    BrotError::new(
                        ErrorCode::DenyList,
                        format!("{}: a root without a parent", root.path.display()),
                    )
                })?;
                let parent = OpenDir::open(req.status.clean.at, parent_path).map_err(|e| {
                    BrotError::new(ErrorCode::Io, format!("{}: {e}", parent_path.display()))
                })?;
                Some(walk(req.status.clean.at, &parent, &root.path, mounts)?)
            };
            hashed_manifests.push(hash_walk_manifest(
                req.status.clean.at,
                &root.path,
                manifest.as_ref(),
            )?);
        }
        let mut git_shas = extract_plan_git_shas(&plan);
        if row.type_key == "worktree"
            && !git_shas
                .iter()
                .any(|g| g.kind == "head" || (g.kind == "backup-ref" && g.name == "HEAD"))
            && let Some(wt_path) = stored.fields.get("path")
            && let Ok(Some(sha)) = self.ports.git.rev_parse(Path::new(wt_path), "HEAD")
        {
            git_shas.push(CanonicalGitSha {
                kind: "head".to_owned(),
                name: "HEAD".to_owned(),
                value: sha,
            });
        }
        git_shas.extend(extract_proof_git_shas(
            &row.locator_key,
            item.proof.as_ref(),
        ));
        Ok(CanonicalTarget {
            handoff: None,
            id: item.id,
            type_key: row.type_key.clone(),
            canonical_locator: row.locator_key.clone(),
            outcome_kind: "clean".to_owned(),
            delete_mode: plan.mode,
            effective_policy: req.status.config.clean.policy,
            risk_class: crate::clean::RiskClass::Low,
            effects: plan.effects.iter().map(canonical_effect).collect(),
            manifests: hashed_manifests,
            git_shas,
            ignored_exact_hex: encode_ignored_exact(plan.ignored_exact.as_deref()),
            ignored_loss: item.ignored_loss.clone(),
            refusals: Vec::new(),
            pre_gate_refusals: Vec::new(),
        })
    }

    fn compute_sweep_plan_fingerprint(
        &self,
        req: &SweepRequest<'_>,
        items: &mut [StatusSweepItem],
        cache: &ProbeCache<'_>,
    ) -> Result<
        (
            Option<String>,
            BTreeMap<ObjectId, crate::clean::policy::CanonicalTarget>,
        ),
        BrotError,
    > {
        use crate::clean::PreGateRefusal;
        use crate::clean::policy::{
            CanonicalTarget, PlanFingerprintInput, compute_plan_fingerprint,
        };
        use crate::clean::walk::MountTable;

        // If the `--dry-run` reporting budget already expired, return a partial
        // report (`plan_fingerprint: None`) rather than failing the command.
        if req.dry_run && cache.is_budget_exceeded() {
            return Ok((None, BTreeMap::new()));
        }

        let machine_id = store::read(self.store, |r| r.machine_id())?;
        let mounts = MountTable::read(req.status.clean.mounts);
        let mut targets = Vec::new();
        let mut approved = BTreeMap::new();

        for item in items.iter_mut() {
            if item.bucket != StatusBucket::Ready {
                continue;
            }
            if req.dry_run && cache.is_budget_exceeded() {
                return Ok((None, BTreeMap::new()));
            }
            if item.row.is_none() || item.stored_locator.is_none() {
                continue;
            }
            match self.build_ready_sweep_target(req, item, cache, &mounts, &machine_id) {
                Ok(target) => {
                    approved.insert(item.id, target.clone());
                    targets.push(target);
                }
                Err(e) => {
                    if req.dry_run && cache.is_budget_exceeded() {
                        return Ok((None, BTreeMap::new()));
                    }
                    // Fail closed on THIS item only (e.g. mode-000 unreadable or
                    // vanished file during content hashing) without aborting
                    // unrelated ready items in the sweep!
                    let detail = format!("could not hash/plan target: {}", e.message);
                    item.bucket = StatusBucket::Unknown;
                    item.planned_action = PlannedAction::Skip;
                    item.verdict = SweepVerdict::Skipped;
                    item.mode = None;
                    item.error_code = Some(e.code.as_str());
                    item.outcome_note = Some(format!("skipped ({}): {}", e.code, e.message));
                    item.checks
                        .push(CheckOutcome::unknown("K306", detail.clone(), Vec::new()));
                    item.deciding_check = Some(DecidingCheck {
                        code: "K306",
                        id: "fs.target-present",
                        state: CheckState::Unknown,
                        detail,
                    });
                    let risk = crate::clean::RiskClass::for_error(e.code);
                    let row = item.row.as_ref();
                    targets.push(CanonicalTarget {
                        handoff: None,
                        id: item.id,
                        type_key: row.map_or_else(|| item.type_key.clone(), |r| r.type_key.clone()),
                        canonical_locator: row
                            .map_or_else(|| item.locator.clone(), |r| r.locator_key.clone()),
                        outcome_kind: "refused".to_owned(),
                        delete_mode: None,
                        effective_policy: req.status.config.clean.policy,
                        risk_class: risk,
                        effects: Vec::new(),
                        manifests: Vec::new(),
                        git_shas: Vec::new(),
                        ignored_exact_hex: Vec::new(),
                        ignored_loss: item.ignored_loss.clone(),
                        refusals: Vec::new(),
                        pre_gate_refusals: vec![PreGateRefusal {
                            stage: "fingerprint",
                            code: e.code.as_str(),
                            key: None,
                            risk_class: risk,
                            message: e.message,
                            evidence: Vec::new(),
                            hint: e.hint,
                        }],
                    });
                }
            }
        }

        if req.dry_run && cache.is_budget_exceeded() {
            return Ok((None, BTreeMap::new()));
        }

        let fp = compute_plan_fingerprint(
            &PlanFingerprintInput {
                command: "sweep",
                effective_policy: req.status.config.clean.policy,
                overrides: &[],
                targets,
            },
            req.status.clean.digest,
        );
        Ok((Some(fp), approved))
    }

    /// Front-door `brot sweep`: evaluates via the exact same safety engine as
    /// `status`, enforces `[clean] policy` via shared `Q3.B` rules for consent
    /// only, runs borrowers-first worktree removal with live post-worktree
    /// branch re-evaluation (deferring newly unblocked branches under
    /// `--expect-plan`), forces reversible modes (`backup-ref` on Rung 4 remote
    /// branches), and classifies execution races (`raced`, exit 0) separately
    /// from hard execution errors (`error`, exit 1).
    ///
    /// # Errors
    /// `BROT402` (exit 4) for unattributed or agent `--session`; `BROT201` (exit 2)
    /// for human outside Git or empty `--expect-plan`; `BROT301` (exit 3) for
    /// missing explicit scope.
    pub fn sweep(&self, req: &SweepRequest<'_>) -> Result<StatusSweepReport, BrotError> {
        enforce_sweep_auth(req.status.context)?;
        validate_scope_flags(&req.status)?;
        crate::clean::policy::validate_expected_plan_flag(req.expect_plan)?;

        // Dry-run stays strictly read-only (never calls liveness_apply or fetch).
        if req.dry_run {
            let plan = self.build_scope_plan(&req.status, false)?;
            if matches!(plan.resolved, ResolvedScope::UnregisteredSession) {
                return Ok(unregistered_sweep_report(req, plan.diagnostic));
            }
            let deadline =
                Some(Instant::now() + req.status.budget.unwrap_or(DEFAULT_STATUS_BUDGET));
            let cache = ProbeCache::new(
                req.status.clean.forge,
                req.status.forge,
                req.status.clean.git,
                self.ports.fs,
                req.status.offline,
                deadline,
                &plan.candidates,
            );
            let deny = DenyList::build(req.status.clean.env, req.status.config)?;
            let mut items = self.evaluate_candidates(&req.status, &plan, &cache, &deny)?;
            let (plan_fp, _approved) =
                self.compute_sweep_plan_fingerprint(req, &mut items, &cache)?;
            let drift_err = req.expect_plan.and_then(|expected| match &plan_fp {
                Some(fp) => crate::clean::policy::verify_expected_plan(expected, fp).err(),
                None => Some(BrotError::new(
                    ErrorCode::TargetChanged,
                    "reporting time budget exceeded before plan fingerprint could be computed; \
                     re-run with a larger budget or narrower scope",
                )),
            });
            return Ok(build_report(
                "sweep",
                &req.status,
                true,
                Vec::new(),
                plan.diagnostic,
                items,
                cache.is_rate_limited(),
                cache.is_budget_exceeded(),
                plan_fp,
                drift_err,
            ));
        }

        // Stage scope and plan read-only BEFORE committing `liveness_apply` so
        // unregistered-session, `--expect-plan` drift (`BROT509`), empty,
        // consent-refused (`BROT205`), and user-declined sweeps write zero DB
        // mutations (matching `clean_expect_plan`).
        let plan = self.build_scope_plan(&req.status, false)?;
        if matches!(plan.resolved, ResolvedScope::UnregisteredSession) {
            return Ok(unregistered_sweep_report(req, plan.diagnostic));
        }

        // Optional `--fetch`: single non-interactive `git fetch --no-prune` per
        // distinct repository in scope (updates `refs/remotes/*` only).
        let mut fetched_repos = Vec::new();
        if req.fetch {
            let repos = collect_scope_repos(&plan);
            for repo_dir in repos {
                remote::fetch_no_prune(&repo_dir, req.status.clean.git)?;
                fetched_repos.push(repo_dir.display().to_string());
            }
        }

        let deadline = req.status.budget.map(|d| Instant::now() + d);
        let cache = ProbeCache::new(
            req.status.clean.forge,
            req.status.forge,
            req.status.clean.git,
            self.ports.fs,
            req.status.offline,
            deadline,
            &plan.candidates,
        );
        let deny = DenyList::build(req.status.clean.env, req.status.config)?;
        let mut items = self.evaluate_candidates(&req.status, &plan, &cache, &deny)?;
        let (plan_fp_opt, approved_targets) =
            self.compute_sweep_plan_fingerprint(req, &mut items, &cache)?;
        let plan_fp = plan_fp_opt.unwrap_or_default();

        // Verify `--expect-plan <fp>` BEFORE checking `ready_count == 0` so a
        // stale fingerprint still refuses `BROT509` even if every ready item
        // disappeared since `--dry-run`!
        if let Some(expected) = req.expect_plan
            && let Err(drift_err) = crate::clean::policy::verify_expected_plan(expected, &plan_fp)
        {
            for item in &mut items {
                item.verdict = SweepVerdict::Skipped;
            }
            return Ok(build_report(
                "sweep",
                &req.status,
                false,
                fetched_repos,
                plan.diagnostic,
                items,
                cache.is_rate_limited(),
                cache.is_budget_exceeded(),
                Some(plan_fp),
                Some(drift_err),
            ));
        }

        let ready_count = items
            .iter()
            .filter(|i| i.bucket == StatusBucket::Ready)
            .count();
        if ready_count == 0 {
            for item in &mut items {
                item.verdict = SweepVerdict::Skipped;
            }
            return Ok(build_report(
                "sweep",
                &req.status,
                false,
                fetched_repos,
                plan.diagnostic,
                items,
                cache.is_rate_limited(),
                cache.is_budget_exceeded(),
                Some(plan_fp),
                None,
            ));
        }

        // Enforce `[clean] policy` consent ceiling via shared Q3.B policy
        // engine (consent ONLY; never widens safety!).
        let policy = req.status.config.clean.policy;
        let caller = &req.status.context.caller;
        let effective_source = if req.status.context.is_human_tty_session_target() {
            Source::Human
        } else {
            caller.source
        };
        let is_all_human = req.status.all && effective_source == Source::Human;
        let per_item_prompt = match enforce_sweep_consent(
            policy,
            effective_source,
            req.status.context.stdin_tty,
            req.no_input,
            req.yes,
            req.expect_plan.is_some(),
            &plan_fp,
            is_all_human,
            ready_count,
            &items,
            req.confirm,
        ) {
            Ok(ConsentPlan::Proceed { per_item_prompt }) => per_item_prompt,
            Ok(ConsentPlan::Declined) => {
                for item in &mut items {
                    if item.bucket == StatusBucket::Ready {
                        item.verdict = SweepVerdict::Skipped;
                        item.outcome_note = Some("declined by user".to_owned());
                    } else {
                        item.verdict = SweepVerdict::Skipped;
                    }
                }
                return Ok(build_report(
                    "sweep",
                    &req.status,
                    false,
                    fetched_repos,
                    plan.diagnostic,
                    items,
                    cache.is_rate_limited(),
                    cache.is_budget_exceeded(),
                    Some(plan_fp),
                    None,
                ));
            }
            Err(consent_err) => {
                // Report preview cleanly alongside BROT205 (exit 2).
                return Ok(build_report(
                    "sweep",
                    &req.status,
                    false,
                    fetched_repos,
                    plan.diagnostic,
                    items,
                    cache.is_rate_limited(),
                    cache.is_budget_exceeded(),
                    Some(plan_fp),
                    Some(consent_err),
                ));
            }
        };

        // Persist liveness only after `--expect-plan` and `Q3.B` consent pass;
        // mirror the exact `+1` revision bump from `set_orphaned` onto our
        // cached `item.row` snapshots so Pass 1 CAS checks stay exact without
        // masking concurrent external updates.
        let liveness_report = self.liveness_apply(
            req.status.liveness,
            req.status.config.liveness.stale_after.duration,
        )?;
        if !liveness_report.orphaned.is_empty() {
            let newly_orphaned: BTreeSet<ObjectId> = liveness_report.orphaned.into_iter().collect();
            for item in &mut items {
                if newly_orphaned.contains(&item.id)
                    && let Some(row) = item.row.as_mut()
                {
                    row.orphaned = true;
                    row.revision = row.revision.saturating_add(1);
                }
            }
        }

        // Mark non-ready items as Skipped before running execution waves.
        for item in &mut items {
            if item.bucket != StatusBucket::Ready {
                item.verdict = SweepVerdict::Skipped;
            }
        }

        // Execute in strict safety order:
        // 1. Auto-reconcile items (zero deletion)
        // 2. Worktrees (borrowers-first via `batch_worktree_order`)
        // 3. Local branches (with LIVE re-evaluation for branches checked out in cleaned worktrees!)
        // 4. Rung 4 live merged remote branches (forced `backup-ref`, never `hard`)
        // 5. Explicitly validated local files / directories (reversible mode only)
        let mut stop_on_error = false;
        let mut cleaned_worktree_ids: BTreeSet<ObjectId> = BTreeSet::new();
        let mut worktree_id_by_path: BTreeMap<PathBuf, ObjectId> = BTreeMap::new();
        // ADR-0001 §2.2: index live-locator worktrees ONLY so a historical
        // `quarantined` worktree at the same path never shadows a live worktree.
        for item in &items {
            if item.status.is_live_locator()
                && let Some(p) = &item.worktree_path
            {
                worktree_id_by_path.insert(normalize(p), item.id);
                if let Ok(real) = self.ports.fs.realpath(p) {
                    worktree_id_by_path.insert(normalize(&real), item.id);
                }
            }
        }

        // Pass 1: Zero-deletion auto-reconciliations.
        let reconcile_idxs: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, i)| {
                i.bucket == StatusBucket::Ready && i.planned_action == PlannedAction::Reconcile
            })
            .map(|(idx, _)| idx)
            .collect();
        for idx in reconcile_idxs {
            if stop_on_error {
                items[idx].verdict = SweepVerdict::Skipped;
                items[idx].outcome_note = Some("skipped (--fail-fast)".to_owned());
                continue;
            }
            if per_item_prompt && !prompt_one(&items[idx], req.confirm)? {
                items[idx].verdict = SweepVerdict::Skipped;
                items[idx].outcome_note = Some("declined by user".to_owned());
                continue;
            }
            if !self.recheck_live_authority(
                items[idx].id,
                &plan,
                req.status.liveness,
                req.status.config,
            )? {
                items[idx].verdict = SweepVerdict::Raced;
                items[idx].outcome_note =
                    Some("raced: owning session became active before reconciliation".to_owned());
                continue;
            }
            let approved = approved_targets.get(&items[idx].id);
            let errored = self.execute_reconcile_item(req, &mut items[idx], &plan_fp, approved);
            if items[idx].type_key == "worktree"
                && matches!(
                    items[idx].verdict,
                    SweepVerdict::Swept | SweepVerdict::Reconciled
                )
            {
                cleaned_worktree_ids.insert(items[idx].id);
            }
            if errored && req.fail_fast {
                stop_on_error = true;
            }
        }

        // Pass 2: Worktrees, ordered borrowers-first.
        let mut wt_idxs: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, i)| {
                i.bucket == StatusBucket::Ready
                    && i.planned_action == PlannedAction::Clean
                    && i.type_key == "worktree"
            })
            .map(|(idx, _)| idx)
            .collect();
        if wt_idxs.len() > 1 {
            let wt_paths: Vec<Option<PathBuf>> = wt_idxs
                .iter()
                .map(|&idx| items[idx].worktree_path.clone())
                .collect();
            let order = batch_worktree_order(req.status.clean.at, self.ports.fs, &wt_paths);
            wt_idxs = order.into_iter().map(|pos| wt_idxs[pos]).collect();
        }
        for idx in wt_idxs {
            if stop_on_error {
                items[idx].verdict = SweepVerdict::Skipped;
                items[idx].outcome_note = Some("skipped (--fail-fast)".to_owned());
                continue;
            }
            if per_item_prompt && !prompt_one(&items[idx], req.confirm)? {
                items[idx].verdict = SweepVerdict::Skipped;
                items[idx].outcome_note = Some("declined by user".to_owned());
                continue;
            }
            if !self.recheck_live_authority(
                items[idx].id,
                &plan,
                req.status.liveness,
                req.status.config,
            )? {
                items[idx].verdict = SweepVerdict::Raced;
                items[idx].outcome_note =
                    Some("raced: owning session became active before worktree cleanup".to_owned());
                continue;
            }
            let approved = approved_targets.get(&items[idx].id);
            let errored = self.execute_clean_item(req, &mut items[idx], None, &plan_fp, approved);
            if matches!(
                items[idx].verdict,
                SweepVerdict::Swept | SweepVerdict::Reconciled
            ) {
                cleaned_worktree_ids.insert(items[idx].id);
            }
            if errored && req.fail_fast {
                stop_on_error = true;
            }
        }

        // Track whether the human interactively approved the initial batch
        // prompt without `-y` so newly-unblocked Pass 3 branches are prompted
        // live before deletion (never silently deleted without consent).
        let prompted_batch_interactive = !req.yes
            && !per_item_prompt
            && effective_source == Source::Human
            && policy != CleanPolicy::Direct;

        // Pass 3: Local branches — including LIVE re-evaluation of branches
        // that were checked out in a worktree removed in Pass 2!
        // Skip items already finalized in Pass 1 (e.g. absent local branches
        // that were already reconciled to `gone`).
        let branch_idxs: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, i)| {
                i.type_key == "branch"
                    && !i.is_remote_branch
                    && !matches!(
                        i.verdict,
                        SweepVerdict::Reconciled
                            | SweepVerdict::Swept
                            | SweepVerdict::Raced
                            | SweepVerdict::Error
                    )
            })
            .map(|(idx, _)| idx)
            .collect();
        for idx in branch_idxs {
            let mut newly_unblocked = false;
            if let Some(wt_path) = items[idx].checked_out_in.clone() {
                let real_wt = self.ports.fs.realpath(&wt_path).ok().map(|r| normalize(&r));
                let dep_id = worktree_id_by_path
                    .get(&normalize(&wt_path))
                    .or_else(|| real_wt.as_ref().and_then(|r| worktree_id_by_path.get(r)))
                    .or_else(|| plan.worktree_by_path.get(&normalize(&wt_path)))
                    .or_else(|| real_wt.as_ref().and_then(|r| plan.worktree_by_path.get(r)))
                    .copied();
                if let Some(wt_id) = dep_id {
                    if !cleaned_worktree_ids.contains(&wt_id) {
                        // Dependent worktree was NOT cleaned (skipped / raced / errored / data-at-risk).
                        items[idx].verdict = SweepVerdict::Skipped;
                        items[idx].outcome_note = Some(format!("blocked by {wt_id}"));
                        if let Some(dc) = items[idx].deciding_check.as_mut() {
                            dc.detail = format!("blocked by {wt_id}");
                        }
                        continue;
                    }
                    // Worktree WAS removed: LIVE re-evaluate this branch (never pre-authorized!).
                    if let Some(row) = items[idx].row.clone() {
                        let live_cache = ProbeCache::new(
                            req.status.clean.forge,
                            req.status.forge,
                            req.status.clean.git,
                            self.ports.fs,
                            req.status.offline,
                            None,
                            std::slice::from_ref(&row),
                        );
                        match self.evaluate_status_item(
                            &row,
                            &req.status,
                            &plan,
                            &live_cache,
                            &deny,
                        ) {
                            Ok(re_eval) => {
                                items[idx] = re_eval;
                                if items[idx].bucket != StatusBucket::Ready {
                                    items[idx].verdict = SweepVerdict::Skipped;
                                    continue;
                                }
                                newly_unblocked = true;
                            }
                            Err(e) => {
                                items[idx].verdict = SweepVerdict::Error;
                                items[idx].error_code = Some(e.code.as_str());
                                items[idx].outcome_note = Some(e.message);
                                if req.fail_fast {
                                    stop_on_error = true;
                                }
                                continue;
                            }
                        }
                    }
                } else {
                    // Checked out in an untracked worktree (e.g. primary checkout).
                    continue;
                }
            }
            if items[idx].bucket != StatusBucket::Ready
                || items[idx].planned_action == PlannedAction::Skip
            {
                continue;
            }
            if stop_on_error {
                items[idx].verdict = SweepVerdict::Skipped;
                items[idx].outcome_note = Some("skipped (--fail-fast)".to_owned());
                continue;
            }
            // Q3.B (ADR-0001 §3.2 item 4): under plan-bound `--expect-plan`,
            // defer any newly unblocked Pass 3 branch that was blocked by a
            // worktree during `--dry-run` so it is never deleted outside the
            // approved plan.
            if newly_unblocked && req.expect_plan.is_some() {
                items[idx].verdict = SweepVerdict::Skipped;
                items[idx].outcome_note = Some(
                    "newly unblocked after worktree cleanup; re-run 'brot sweep --dry-run' and approve updated plan"
                        .to_owned(),
                );
                continue;
            }
            if (per_item_prompt || (newly_unblocked && prompted_batch_interactive))
                && !prompt_one(&items[idx], req.confirm)?
            {
                items[idx].verdict = SweepVerdict::Skipped;
                items[idx].outcome_note = Some("declined by user".to_owned());
                continue;
            }
            if !self.recheck_live_authority(
                items[idx].id,
                &plan,
                req.status.liveness,
                req.status.config,
            )? {
                items[idx].verdict = SweepVerdict::Raced;
                items[idx].outcome_note =
                    Some("raced: owning session became active before branch cleanup".to_owned());
                continue;
            }
            let approved = (!newly_unblocked)
                .then(|| approved_targets.get(&items[idx].id))
                .flatten();
            let errored = if items[idx].planned_action == PlannedAction::Reconcile {
                self.execute_reconcile_item(req, &mut items[idx], &plan_fp, approved)
            } else {
                self.execute_clean_item(
                    req,
                    &mut items[idx],
                    Some(DeleteMode::BackupRef),
                    &plan_fp,
                    approved,
                )
            };
            if errored && req.fail_fast {
                stop_on_error = true;
            }
        }

        // Pass 4: Rung 4 live merged remote branches (ALWAYS force BackupRef, never Hard).
        let remote_idxs: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, i)| {
                i.bucket == StatusBucket::Ready
                    && i.planned_action == PlannedAction::Clean
                    && i.is_remote_branch
            })
            .map(|(idx, _)| idx)
            .collect();
        for idx in remote_idxs {
            if stop_on_error {
                items[idx].verdict = SweepVerdict::Skipped;
                items[idx].outcome_note = Some("skipped (--fail-fast)".to_owned());
                continue;
            }
            if per_item_prompt && !prompt_one(&items[idx], req.confirm)? {
                items[idx].verdict = SweepVerdict::Skipped;
                items[idx].outcome_note = Some("declined by user".to_owned());
                continue;
            }
            if !self.recheck_live_authority(
                items[idx].id,
                &plan,
                req.status.liveness,
                req.status.config,
            )? {
                items[idx].verdict = SweepVerdict::Raced;
                items[idx].outcome_note = Some(
                    "raced: owning session became active before remote branch cleanup".to_owned(),
                );
                continue;
            }
            let approved = approved_targets.get(&items[idx].id);
            let errored = self.execute_clean_item(
                req,
                &mut items[idx],
                Some(DeleteMode::BackupRef),
                &plan_fp,
                approved,
            );
            if errored && req.fail_fast {
                stop_on_error = true;
            }
        }

        // Pass 5: Explicitly validated local files & directories (reversible mode only).
        let path_idxs: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, i)| {
                i.bucket == StatusBucket::Ready
                    && i.planned_action == PlannedAction::Clean
                    && matches!(i.type_key.as_str(), "file" | "directory")
            })
            .map(|(idx, _)| idx)
            .collect();
        for idx in path_idxs {
            if stop_on_error {
                items[idx].verdict = SweepVerdict::Skipped;
                items[idx].outcome_note = Some("skipped (--fail-fast)".to_owned());
                continue;
            }
            if per_item_prompt && !prompt_one(&items[idx], req.confirm)? {
                items[idx].verdict = SweepVerdict::Skipped;
                items[idx].outcome_note = Some("declined by user".to_owned());
                continue;
            }
            if !self.recheck_live_authority(
                items[idx].id,
                &plan,
                req.status.liveness,
                req.status.config,
            )? {
                items[idx].verdict = SweepVerdict::Raced;
                items[idx].outcome_note =
                    Some("raced: owning session became active before cleanup".to_owned());
                continue;
            }
            let forced_mode = items[idx].mode.filter(|m| *m != DeleteMode::Hard);
            let approved = approved_targets.get(&items[idx].id);
            let errored =
                self.execute_clean_item(req, &mut items[idx], forced_mode, &plan_fp, approved);
            if errored && req.fail_fast {
                stop_on_error = true;
            }
        }

        let err_count = items
            .iter()
            .filter(|i| i.verdict == SweepVerdict::Error)
            .count();
        let exit_error = (err_count > 0).then(|| {
            BrotError::new(
                ErrorCode::Io,
                format!("sweep encountered {err_count} execution error(s)"),
            )
        });
        Ok(build_report(
            "sweep",
            &req.status,
            false,
            fetched_repos,
            plan.diagnostic,
            items,
            cache.is_rate_limited(),
            cache.is_budget_exceeded(),
            Some(plan_fp),
            exit_error,
        ))
    }

    fn build_scope_plan(
        &self,
        req: &StatusRequest<'_>,
        liveness_already_applied: bool,
    ) -> Result<ScopePlan, BrotError> {
        let live_report = if liveness_already_applied {
            None
        } else {
            Some(self.liveness_check(req.liveness, req.config.liveness.stale_after.duration)?)
        };
        let live_orphaned: BTreeSet<ObjectId> = live_report
            .as_ref()
            .map(|lr| lr.orphaned.iter().copied().collect())
            .unwrap_or_default();

        let (mut plan, fork_hint_session) = store::read(self.store, |r| {
            let newest_import = r.newest_action(Action::Import)?;
            let mut effective_liveness = BTreeMap::new();
            for s in r.sessions()? {
                effective_liveness.insert(s.id, s.liveness);
            }
            if let Some(lr) = &live_report {
                for s in &lr.sessions {
                    effective_liveness.insert(s.session, s.computed);
                }
            }

            let all_objects = r.objects(None)?;
            let all_outstanding: Vec<ObjectRow> = all_objects
                .into_iter()
                .filter(|o| o.status.is_outstanding())
                .collect();

            // Map every live-locator tracked worktree path (and its realpath for
            // macOS `/var` -> `/private/var`) to its ObjectId so checked-out
            // branches link cleanly without historical quarantined rows shadowing
            // live worktrees (ADR-0001 §2.2).
            let mut worktree_by_path = BTreeMap::new();
            for o in &all_outstanding {
                if o.type_key == "worktree"
                    && o.is_live_locator()
                    && let Ok(loc) = Locator::from_stored(
                        "worktree",
                        o.subtype.clone(),
                        &o.locator_key,
                        &o.locator_json,
                    )
                    && let Some(p) = loc.fields.get("path")
                {
                    let pp = Path::new(p);
                    worktree_by_path.insert(normalize(pp), o.id);
                    if let Ok(real) = self.ports.fs.realpath(pp) {
                        worktree_by_path.insert(normalize(&real), o.id);
                    }
                }
            }

            let mut fork_hint_session: Option<SessionId> = None;

            let (
                resolved,
                mut diagnostic,
                candidates,
                agent_authority,
                human_target_continuations,
                inferred_only,
            ) = if req.all {
                let via = "--all".to_owned();
                let (auth, inf) =
                    Self::compute_agent_authority(r, req.context, &effective_liveness)?;
                (
                    ResolvedScope::All,
                    ScopeDiagnostic {
                        kind: "all",
                        target: "all".to_owned(),
                        via,
                        view_only: req.context.caller.source == Source::Unattributed,
                        outside_repo_count: 0,
                        same_repo_unowned_count: 0,
                        fork_hints: Vec::new(),
                    },
                    all_outstanding.clone(),
                    auth,
                    BTreeSet::new(),
                    inf,
                )
            } else if let Some(repo_arg) = req.repo {
                let common = self.ports.git.common_dir(repo_arg).map_err(|_| {
                    BrotError::new(
                        ErrorCode::NotFound,
                        format!("git repository not found at {}", repo_arg.display()),
                    )
                    .with_hint("pass a path inside a git repository, or pass --all")
                })?;
                let (auth, inf) =
                    Self::compute_agent_authority(r, req.context, &effective_liveness)?;
                self.plan_repo_scope(
                    r,
                    &common,
                    "via --repo",
                    req.context.caller.source == Source::Unattributed,
                    &all_outstanding,
                    req.clean.git,
                    auth,
                    inf,
                )?
            } else if let Some(sref) = &req.context.caller.session {
                let Some(sid) = Self::find_session_id(r, sref)? else {
                    if req.context.explicit_session_flag {
                        return Err(BrotError::new(
                            ErrorCode::NotFound,
                            format!("session '{}' is not registered", format_session_ref(sref)),
                        ));
                    }
                    return Ok((
                        ScopePlan {
                            resolved: ResolvedScope::UnregisteredSession,
                            caller_source: req.context.caller.source,
                            diagnostic: ScopeDiagnostic {
                                kind: "session",
                                target: format_session_ref(sref),
                                via: format!("via {}", req.context.via.as_str()),
                                view_only: false,
                                outside_repo_count: 0,
                                same_repo_unowned_count: 0,
                                fork_hints: Vec::new(),
                            },
                            candidates: Vec::new(),
                            effective_liveness,
                            live_orphaned: live_orphaned.clone(),
                            agent_authority: None,
                            human_target_continuations: BTreeSet::new(),
                            inferred_only: BTreeMap::new(),
                            newest_import,
                            worktree_by_path,
                        },
                        None,
                    ));
                };
                let human_tty_target = req.context.is_human_tty_session_target();
                let view_only = req.context.explicit_session_flag && !human_tty_target;
                let visible: Vec<ObjectRow> = r
                    .related_objects(sid)?
                    .into_iter()
                    .filter(|o| o.status.is_outstanding())
                    .collect();
                let visible_ids: BTreeSet<ObjectId> = visible.iter().map(|o| o.id).collect();
                let inferred = super::scope::inferred_only(r, sid)?;
                let (sweepable, own_cont) =
                    super::scope::agent_sweepable_sessions(r, sid, &effective_liveness)?;
                fork_hint_session = Some(sid);
                let fork_hints = Vec::new();
                // 1-line same-repo footer for agents: count unowned/orphaned objects in cwd's repo
                // that are outside this session's visible scope.
                let same_repo_unowned = if let Some(cwd) = req.cwd
                    && let Ok(common) = self.ports.git.common_dir(cwd)
                {
                    let slug = repo_origin_github_slug(&common, req.clean.git);
                    let wt_roots = repo_worktree_roots(&common, req.clean.git);
                    let mut count = 0usize;
                    for o in &all_outstanding {
                        if visible_ids.contains(&o.id) {
                            continue;
                        }
                        if !object_matches_repo(
                            o,
                            &common,
                            slug.as_deref(),
                            &wt_roots,
                            self.ports.fs,
                        ) {
                            continue;
                        }
                        let owners = super::scope::object_owners(r, o.id)?;
                        let has_live_owner = owners.iter().any(|s| {
                            effective_liveness
                                .get(s)
                                .copied()
                                .unwrap_or(Liveness::Active)
                                == Liveness::Active
                        });
                        if !has_live_owner {
                            count += 1;
                        }
                    }
                    count
                } else {
                    0
                };
                let label = r
                    .session(sid)?
                    .map(|s| format!("{sid} ({})", s.harness))
                    .unwrap_or_else(|| sid.to_string());
                (
                    ResolvedScope::Session {
                        human_tty_target,
                        view_only,
                    },
                    ScopeDiagnostic {
                        kind: "session",
                        target: label,
                        via: format!("via {}", req.context.via.as_str()),
                        view_only,
                        outside_repo_count: 0,
                        same_repo_unowned_count: same_repo_unowned,
                        fork_hints,
                    },
                    visible,
                    (!human_tty_target).then_some((sweepable, own_cont.clone())),
                    if human_tty_target {
                        own_cont
                    } else {
                        BTreeSet::new()
                    },
                    inferred,
                )
            } else if req.context.caller.source == Source::Human {
                let Some(cwd) = req.cwd else {
                    return Err(outside_git_error());
                };
                let common = self
                    .ports
                    .git
                    .common_dir(cwd)
                    .map_err(|_| outside_git_error())?;
                self.plan_repo_scope(
                    r,
                    &common,
                    "via cwd",
                    false,
                    &all_outstanding,
                    req.clean.git,
                    None,
                    BTreeMap::new(),
                )?
            } else {
                // Unattributed report-only status.
                if let Some(cwd) = req.cwd
                    && let Ok(common) = self.ports.git.common_dir(cwd)
                {
                    self.plan_repo_scope(
                        r,
                        &common,
                        "unattributed; via cwd",
                        true,
                        &all_outstanding,
                        req.clean.git,
                        None,
                        BTreeMap::new(),
                    )?
                } else {
                    (
                        ResolvedScope::All,
                        ScopeDiagnostic {
                            kind: "all",
                            target: "all".to_owned(),
                            via: "unattributed".to_owned(),
                            view_only: true,
                            outside_repo_count: 0,
                            same_repo_unowned_count: 0,
                            fork_hints: Vec::new(),
                        },
                        all_outstanding.clone(),
                        None,
                        BTreeSet::new(),
                        BTreeMap::new(),
                    )
                }
            };

            // If `--explain <id>` was requested, validate the object exists (or return BROT301).
            let mut candidates = candidates;
            if let Some(target_id) = req.explain {
                if let Some(pos) = candidates.iter().position(|o| o.id == target_id) {
                    candidates = vec![candidates.swap_remove(pos)];
                } else if let Some(row) = r.object(target_id)? {
                    candidates = vec![row];
                } else {
                    return Err(BrotError::new(
                        ErrorCode::NotFound,
                        format!("object {target_id} is not registered"),
                    ));
                }
            }
            candidates.sort_by_key(|o| o.id);
            diagnostic.view_only =
                diagnostic.view_only || req.context.caller.source == Source::Unattributed;
            Ok((
                ScopePlan {
                    resolved,
                    caller_source: req.context.caller.source,
                    diagnostic,
                    candidates,
                    effective_liveness,
                    live_orphaned: live_orphaned.clone(),
                    agent_authority,
                    human_target_continuations,
                    inferred_only,
                    newest_import,
                    worktree_by_path,
                },
                fork_hint_session,
            ))
        })?;
        // Compute fork-parent hints AFTER releasing the store read lock (avoids
        // re-entrant `SqliteStore` mutex deadlock).
        if let Some(sid) = fork_hint_session {
            plan.diagnostic.fork_hints = self.scope_hints(
                &Caller {
                    session: Some(SessionRef::Id(sid)),
                    source: req.context.caller.source,
                },
                super::Scope::Caller,
            )?;
        }
        Ok(plan)
    }

    /// Compute verified agent disposal authority for `--all` / `--repo` scopes.
    /// Non-human callers ALWAYS receive `Some(...)` (an empty set when their
    /// session is not yet registered) so `Repo`/`All` never escalates an agent
    /// into human machine-wide "all no-live-owner" authority (P36 Q3).
    #[expect(
        clippy::type_complexity,
        reason = "internal tuple matching ScopePlan fields"
    )]
    fn compute_agent_authority(
        r: &dyn StoreRead,
        context: &ResolvedContext,
        effective_liveness: &BTreeMap<SessionId, Liveness>,
    ) -> Result<
        (
            Option<(BTreeSet<SessionId>, BTreeSet<SessionId>)>,
            BTreeMap<ObjectId, String>,
        ),
        BrotError,
    > {
        if matches!(
            context.caller.source,
            Source::Agent | Source::AgentRequested
        ) && !context.is_human_tty_session_target()
        {
            if let Some(sref) = &context.caller.session
                && !context.explicit_session_flag
                && let Some(sid) = Self::find_session_id(r, sref)?
            {
                return Ok((
                    Some(super::scope::agent_sweepable_sessions(
                        r,
                        sid,
                        effective_liveness,
                    )?),
                    super::scope::inferred_only(r, sid)?,
                ));
            }
            return Ok((Some((BTreeSet::new(), BTreeSet::new())), BTreeMap::new()));
        }
        Ok((None, BTreeMap::new()))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal repo-scope builder threading precomputed agent authority"
    )]
    fn plan_repo_scope(
        &self,
        _r: &dyn StoreRead,
        common: &Path,
        via: &str,
        view_only: bool,
        all_outstanding: &[ObjectRow],
        git_run: &dyn GitRunPort,
        agent_authority: Option<(BTreeSet<SessionId>, BTreeSet<SessionId>)>,
        inferred_only: BTreeMap<ObjectId, String>,
    ) -> Result<ScopeTuple, BrotError> {
        let slug = repo_origin_github_slug(common, git_run);
        let wt_roots = repo_worktree_roots(common, git_run);
        let mut matched = Vec::new();
        let mut outside = 0usize;
        for o in all_outstanding {
            if object_matches_repo(o, common, slug.as_deref(), &wt_roots, self.ports.fs) {
                matched.push(o.clone());
            } else {
                outside += 1;
            }
        }
        Ok((
            ResolvedScope::Repo {
                common_dir: common.to_path_buf(),
            },
            ScopeDiagnostic {
                kind: "repo",
                target: common.display().to_string(),
                via: via.to_owned(),
                view_only,
                outside_repo_count: outside,
                same_repo_unowned_count: 0,
                fork_hints: Vec::new(),
            },
            matched,
            agent_authority,
            BTreeSet::new(),
            inferred_only,
        ))
    }

    fn find_session_id(
        r: &dyn StoreRead,
        sref: &SessionRef,
    ) -> Result<Option<SessionId>, BrotError> {
        Ok(match sref {
            SessionRef::Id(id) => r.session(*id)?.map(|s| s.id),
            SessionRef::Harness(h, id) => r.session_by_harness(h, id)?.map(|s| s.id),
        })
    }

    fn evaluate_candidates(
        &self,
        req: &StatusRequest<'_>,
        plan: &ScopePlan,
        cache: &ProbeCache<'_>,
        deny: &DenyList,
    ) -> Result<Vec<StatusSweepItem>, BrotError> {
        if plan.candidates.is_empty() {
            return Ok(Vec::new());
        }
        if plan.candidates.len() == 1 {
            return Ok(vec![self.evaluate_status_item(
                &plan.candidates[0],
                req,
                plan,
                cache,
                deny,
            )?]);
        }
        let workers = plan.candidates.len().min(MAX_CONCURRENCY);
        let next_idx = AtomicUsize::new(0);
        let candidates = &plan.candidates;
        let results: Vec<Result<Vec<StatusSweepItem>, BrotError>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    let next_ref = &next_idx;
                    s.spawn(move || {
                        let mut local = Vec::new();
                        loop {
                            let idx = next_ref.fetch_add(1, Ordering::Relaxed);
                            if idx >= candidates.len() {
                                break;
                            }
                            let row = &candidates[idx];
                            local.push(self.evaluate_status_item(row, req, plan, cache, deny)?);
                        }
                        Ok(local)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        Err(BrotError::new(
                            ErrorCode::Unexpected,
                            "status worker thread panicked",
                        ))
                    })
                })
                .collect()
        });
        let mut all = Vec::with_capacity(plan.candidates.len());
        for part in results {
            all.extend(part?);
        }
        all.sort_by_key(|i| i.id);
        Ok(all)
    }

    fn evaluate_status_item(
        &self,
        row: &ObjectRow,
        req: &StatusRequest<'_>,
        plan: &ScopePlan,
        cache: &ProbeCache<'_>,
        deny: &DenyList,
    ) -> Result<StatusSweepItem, BrotError> {
        let t = self.types.get(&row.type_key)?;
        let stored = Locator::from_stored(
            t.key(),
            row.subtype.clone(),
            &row.locator_key,
            &row.locator_json,
        )?;
        let is_remote_branch = t.key() == "branch" && stored.fields.contains_key("remote");
        let display_type = if is_remote_branch {
            "remote-branch".to_owned()
        } else {
            row.type_key.clone()
        };
        let worktree_path = (t.key() == "worktree")
            .then(|| stored.fields.get("path").map(PathBuf::from))
            .flatten();

        let (validation_reason, owners, blockers, claim, handoffs) =
            store::read(self.store, |r| {
                let vr =
                    super::scope::effective_validation_reason(r, row, plan.newest_import.as_ref())?;
                let owners = super::scope::disposal_owners(r, row.id, &plan.effective_liveness)?;
                let blockers = r.blockers(Some(row.id))?;
                let claim = r.claim(row.id)?;
                Ok((
                    vr,
                    owners,
                    blockers,
                    claim,
                    super::handoff::read_receipts(r, row)?,
                ))
            })?;

        let mut checks: Vec<CheckOutcome> = Vec::new();
        let mut checked_out_in: Option<PathBuf> = None;
        let mut stale_tracking_hint = false;
        let mut pr_url: Option<String> = None;
        let mut is_zero_deletion = false;
        let mut proof: Option<EndOfLifeProof> = None;
        let mut legacy_missing_creation_sha = false;
        let mut ignored_loss: Option<crate::clean::ignored::IgnoredLossReport> = None;
        let view_only = plan.diagnostic.view_only;
        let expand_checks = req.details || req.explain.is_some();

        // 1. K404: cleanable lifecycle status.
        let mut k404_blocked = false;
        match row.status {
            Status::Keep => {
                k404_blocked = true;
                checks.push(CheckOutcome::block(
                    "K404",
                    "object is pinned keep",
                    "BROT503",
                    Vec::new(),
                ));
            }
            Status::Cleaning => {
                k404_blocked = true;
                checks.push(CheckOutcome::block(
                    "K404",
                    "object has an active clean in progress",
                    "BROT508",
                    Vec::new(),
                ));
            }
            Status::Cleaned | Status::Quarantined => {
                k404_blocked = true;
                checks.push(CheckOutcome::block(
                    "K404",
                    format!("object is already {}", row.status),
                    "BROT503",
                    Vec::new(),
                ));
            }
            Status::Gone if row.planes.ledger_state == crate::model::LedgerState::Abandoned => {
                k404_blocked = true;
                checks.push(CheckOutcome::block(
                    "K404",
                    "object was declared abandoned via --assume-lost",
                    "BROT503",
                    Vec::new(),
                ));
            }
            _ if claim.is_some() => {
                k404_blocked = true;
                checks.push(CheckOutcome::block(
                    "K404",
                    "object has an active clean claim",
                    "BROT508",
                    Vec::new(),
                ));
            }
            _ => {
                checks.push(CheckOutcome::pass(
                    "K404",
                    format!("status '{}' is cleanable", row.status),
                ));
            }
        }

        // Short-circuit locally-decided `K404` items (`quarantined`, `keep`, `cleaning`,
        // `cleaned`, active claim): zero git/GitHub/filesystem probes needed.
        if k404_blocked {
            let (bucket, deciding_check) =
                classify_item(&checks, &display_type, row.status, view_only, false);
            return Ok(StatusSweepItem {
                watches: Vec::new(),
                handoffs,
                id: row.id,
                type_key: display_type,
                locator: stored.display().to_owned(),
                status: row.status,
                needs_validation: row.needs_validation,
                validation_reason,
                bucket,
                verdict: SweepVerdict::Skipped,
                deciding_check,
                planned_action: PlannedAction::Skip,
                mode: None,
                pr_url: None,
                restore_command: None,
                outcome_note: None,
                error_code: None,
                ignored_loss: None,
                checks,
                checked_out_in: None,
                stale_tracking_hint: false,
                worktree_path,
                is_remote_branch,
                stored_locator: Some(stored),
                proof: None,
                row: Some(row.clone()),
            });
        }

        // 2. K401: disposal authority & live session ownership.
        let authority_check = evaluate_disposal_authority(row, &owners, plan, req.context);
        let has_disposal_authority = authority_check.state == CheckState::Pass;
        let other_session_blocked = authority_check.state == CheckState::Block && !view_only;
        checks.push(authority_check);

        // Short-circuit objects owned by another active session or outside an agent's
        // disposal authority in compact mode (still fully inspected for `--details` /
        // `--explain` and for view-only callers).
        if other_session_blocked && !expand_checks {
            let (bucket, deciding_check) =
                classify_item(&checks, &display_type, row.status, view_only, false);
            return Ok(StatusSweepItem {
                watches: Vec::new(),
                handoffs,
                id: row.id,
                type_key: display_type,
                locator: stored.display().to_owned(),
                status: row.status,
                needs_validation: row.needs_validation,
                validation_reason,
                bucket,
                verdict: SweepVerdict::Skipped,
                deciding_check,
                planned_action: PlannedAction::Skip,
                mode: None,
                pr_url: None,
                restore_command: None,
                outcome_note: None,
                error_code: None,
                ignored_loss: None,
                checks,
                checked_out_in: None,
                stale_tracking_hint: false,
                worktree_path,
                is_remote_branch,
                stored_locator: Some(stored),
                proof: None,
                row: Some(row.clone()),
            });
        }

        // Enforce overall reporting time budget before spawning git/GitHub/fs probes.
        if cache.is_budget_exceeded() {
            checks.push(CheckOutcome::unknown(
                "K306",
                "reporting time budget exceeded",
                Vec::new(),
            ));
            let (bucket, deciding_check) =
                classify_item(&checks, &display_type, row.status, view_only, false);
            return Ok(StatusSweepItem {
                watches: Vec::new(),
                handoffs,
                id: row.id,
                type_key: display_type,
                locator: stored.display().to_owned(),
                status: row.status,
                needs_validation: row.needs_validation,
                validation_reason,
                bucket,
                verdict: SweepVerdict::Skipped,
                deciding_check,
                planned_action: PlannedAction::Skip,
                mode: None,
                pr_url: None,
                restore_command: None,
                outcome_note: None,
                error_code: None,
                ignored_loss: None,
                checks,
                checked_out_in: None,
                stale_tracking_hint: false,
                worktree_path,
                is_remote_branch,
                stored_locator: Some(stored),
                proof: None,
                row: Some(row.clone()),
            });
        }

        // 3. K403: open blockers (evaluated read-only without running cloud check commands).
        let blocker_check = self.evaluate_blockers_readonly(row, &blockers, cache, req.offline)?;
        checks.push(blocker_check);

        // Determine effective reversible delete mode for this type (never Hard in sweep!).
        let github_remote = is_remote_branch && remote::is_github_remote(&stored);
        let configured_mode = mode::resolve(
            None,
            t.key(),
            is_remote_branch,
            github_remote,
            req.config,
            req.clean.trash.supported(),
        )
        .ok()
        .flatten();
        let sweep_mode = match (t.key(), is_remote_branch) {
            ("branch", true) => Some(DeleteMode::BackupRef),
            ("branch", false) => Some(DeleteMode::BackupRef),
            ("worktree", _) => match configured_mode {
                Some(DeleteMode::BackupRef) => Some(DeleteMode::BackupRef),
                _ => Some(DeleteMode::Archive),
            },
            ("file" | "directory", _) => match configured_mode {
                Some(DeleteMode::Trash) => Some(DeleteMode::Trash),
                _ => Some(DeleteMode::Quarantine),
            },
            ("pr", _) => Some(DeleteMode::Close),
            _ => configured_mode,
        };

        let check_ports = CheckPorts {
            local: self.ports,
            at: req.clean.at,
            mounts: req.clean.mounts,
            git: cache,
            forge: cache,
            check_pr_merge: if req.offline {
                CheckPrMerge::Never
            } else {
                req.config.clean.check_pr_merge
            },
            delete_mode: sweep_mode,
            env: req.clean.env,
        };
        let obj_view = ObjectView {
            id: row.id,
            locator: &stored,
            stored: row.status,
            commands: &row.commands,
        };

        // 4. Type-specific checks (K1xx, K2xx, K3xx, K405).
        match (t.key(), is_remote_branch) {
            ("cloud" | "custom", _) => {
                // Strictly read-only status/sweep skips external check commands!
                checks.push(CheckOutcome::skip(
                    "K306",
                    "skip: external check command (use 'brot object mark-cleaned' or 'brot object clean')",
                ));
            }
            ("pr", _) => {
                if req.offline {
                    checks.push(CheckOutcome::unknown(
                        "K203",
                        "offline (--offline)",
                        Vec::new(),
                    ));
                } else {
                    match cache.pr_info(stored.fields.get("url").map_or("", String::as_str)) {
                        Ok(info) => match info.state {
                            PrState::Merged => {
                                is_zero_deletion = true;
                                proof = Some(EndOfLifeProof::PrTerminal {
                                    state: "merged".to_owned(),
                                });
                                checks.push(CheckOutcome::pass("K203", "PR is merged"));
                            }
                            PrState::Closed => {
                                is_zero_deletion = true;
                                proof = Some(EndOfLifeProof::PrTerminal {
                                    state: "closed".to_owned(),
                                });
                                checks.push(CheckOutcome::pass("K203", "PR is closed"));
                            }
                            PrState::Open => {
                                checks.push(CheckOutcome::block(
                                    "K203",
                                    "PR is still open",
                                    "BROT504:pr-open",
                                    vec![stored.display().to_owned()],
                                ));
                            }
                        },
                        Err(f) => {
                            let label = if f.is_rate_limited() {
                                "rate-limited".to_owned()
                            } else {
                                f.message().to_owned()
                            };
                            checks.push(CheckOutcome::unknown("K203", label, Vec::new()));
                        }
                    }
                }
            }
            ("branch", true) => {
                self.evaluate_remote_branch_checks(
                    row,
                    &stored,
                    configured_mode,
                    req,
                    cache,
                    &check_ports,
                    &mut checks,
                    &mut is_zero_deletion,
                    &mut proof,
                    &mut pr_url,
                )?;
            }
            ("branch", false) => {
                self.evaluate_local_branch_checks(
                    row,
                    &stored,
                    &obj_view,
                    req,
                    cache,
                    &check_ports,
                    &mut checks,
                    &mut is_zero_deletion,
                    &mut proof,
                    &mut pr_url,
                    &mut checked_out_in,
                    &mut stale_tracking_hint,
                    &mut legacy_missing_creation_sha,
                )?;
            }
            ("worktree", _) => {
                self.evaluate_worktree_checks(
                    row,
                    &stored,
                    &obj_view,
                    req,
                    cache,
                    &check_ports,
                    deny,
                    &mut checks,
                    &mut is_zero_deletion,
                    &mut proof,
                    &mut pr_url,
                    &mut stale_tracking_hint,
                    &mut legacy_missing_creation_sha,
                    &mut ignored_loss,
                )?;
            }
            ("file" | "directory", _) => {
                self.evaluate_path_checks(
                    row,
                    &stored,
                    &obj_view,
                    req,
                    &check_ports,
                    deny,
                    &mut checks,
                    &mut is_zero_deletion,
                )?;
            }
            _ => {}
        }

        // 5. K402: single shared provenance & auto-eligibility evaluator (Q1).
        let safety_checks_clean = checks
            .iter()
            .filter(|c| !matches!(c.code, "K401" | "K402"))
            .all(|c| matches!(c.state, CheckState::Pass | CheckState::Skip));
        let reversible_effect =
            is_zero_deletion || !matches!(sweep_mode, Some(DeleteMode::Hard | DeleteMode::Print));
        let elig = eligibility::evaluate(&EligibilityInput {
            row,
            validation_reason,
            is_zero_deletion_reconcile: is_zero_deletion,
            has_disposal_authority,
            proof: proof.as_ref(),
            all_checks_low_risk: safety_checks_clean,
            reversible_effect,
        });
        match elig {
            EligibilityDecision::Validated => {
                checks.push(CheckOutcome::pass(
                    "K402",
                    "validated or explicitly registered",
                ));
            }
            EligibilityDecision::AutoReconcile { .. } => {
                checks.push(CheckOutcome::pass(
                    "K402",
                    "zero-deletion auto-reconciliation",
                ));
            }
            EligibilityDecision::HookGitAutoEligible { ref proof } => {
                checks.push(CheckOutcome::pass(
                    "K402",
                    format!("hook Git auto-eligible ({})", proof.proof_kind),
                ));
            }
            EligibilityDecision::Gated { reason } => {
                checks.push(CheckOutcome::block("K402", reason, "BROT503", Vec::new()));
            }
        }

        let (bucket, mut deciding_check) = classify_item(
            &checks,
            &display_type,
            row.status,
            view_only,
            legacy_missing_creation_sha,
        );
        let mut outcome_note = None;
        if let Some(wt_path) = &checked_out_in {
            let dep_id = plan
                .worktree_by_path
                .get(&normalize(wt_path))
                .or_else(|| {
                    self.ports
                        .fs
                        .realpath(wt_path)
                        .ok()
                        .and_then(|real| plan.worktree_by_path.get(&normalize(&real)))
                })
                .copied();
            if let Some(wt_id) = dep_id
                && let Some(dc) = deciding_check.as_mut().filter(|dc| dc.code == "K103")
            {
                dc.detail = format!("blocked by {wt_id} ({})", dc.detail);
                outcome_note = Some(format!("blocked by {wt_id}"));
            }
        }
        let planned_action = if bucket == StatusBucket::Ready {
            if is_zero_deletion {
                PlannedAction::Reconcile
            } else {
                PlannedAction::Clean
            }
        } else {
            PlannedAction::Skip
        };
        let restore_command = if planned_action == PlannedAction::Clean {
            Some(format!("brot object restore {}", row.id))
        } else {
            None
        };

        Ok(StatusSweepItem {
            watches: Vec::new(),
            handoffs,
            id: row.id,
            type_key: display_type,
            locator: stored.display().to_owned(),
            status: row.status,
            needs_validation: row.needs_validation,
            validation_reason,
            bucket,
            verdict: if bucket == StatusBucket::Ready {
                SweepVerdict::Ready
            } else {
                SweepVerdict::Skipped
            },
            deciding_check,
            planned_action,
            mode: if planned_action == PlannedAction::Clean {
                sweep_mode
            } else {
                None
            },
            pr_url,
            restore_command,
            outcome_note,
            error_code: None,
            ignored_loss,
            checks,
            checked_out_in,
            stale_tracking_hint,
            worktree_path,
            is_remote_branch,
            stored_locator: Some(stored),
            proof,
            row: Some(row.clone()),
        })
    }

    fn evaluate_blockers_readonly(
        &self,
        row: &ObjectRow,
        blockers: &[crate::model::BlockerRow],
        cache: &ProbeCache<'_>,
        offline: bool,
    ) -> Result<CheckOutcome, BrotError> {
        if blockers.is_empty() {
            return Ok(CheckOutcome::skip("K403", "no blockers"));
        }
        // Re-evaluate both Open blockers (agent + checked) AND Satisfied
        // checked blockers (matching `object clean` / `evaluate::evaluation_candidates`
        // so a reappeared `path-absent` target blocks cleanly). Explicitly
        // `Resolved` blockers stay excluded.
        let active: Vec<&crate::model::BlockerRow> = blockers
            .iter()
            .filter(|b| {
                b.state == BlockerState::Open
                    || (b.state == BlockerState::Satisfied && b.kind == BlockerKind::Checked)
            })
            .collect();
        if active.is_empty() {
            return Ok(CheckOutcome::pass(
                "K403",
                format!("all {} blocker(s) resolved", blockers.len()),
            ));
        }
        let mut blocking_evidence = Vec::new();
        let mut unknown_reasons = Vec::new();
        let eval_ports = EvalPorts {
            local: self.ports,
            forge: cache,
        };
        for b in &active {
            let text = b.text.as_deref().unwrap_or("");
            match b.kind {
                BlockerKind::Agent => {
                    blocking_evidence.push(format!("{}: {text}", b.id));
                }
                BlockerKind::Checked => {
                    let Some(cond_kind) = b.condition else {
                        blocking_evidence.push(format!("{}: {text}", b.id));
                        continue;
                    };
                    let reference = b.reference.as_deref().unwrap_or("");
                    match cond_kind {
                        ConditionKind::CloudGone => {
                            if b.state == BlockerState::Open {
                                blocking_evidence.push(format!(
                                    "{}: cloud-gone blocker open (skip: external check command)",
                                    b.id
                                ));
                            } else {
                                // Satisfied cloud-gone blocker: trust only when evaluated within
                                // the 15-minute freshness window (matches `object clean` stage 7),
                                // otherwise fail closed as `unknown` without running check commands.
                                let fresh = b.last_result.as_deref() == Some("true")
                                    && b.last_evaluated_at
                                        .as_deref()
                                        .and_then(|ts| ts.parse::<jiff::Timestamp>().ok())
                                        .and_then(|ts| {
                                            self.clock
                                                .now()
                                                .duration_since(ts)
                                                .as_secs()
                                                .try_into()
                                                .ok()
                                        })
                                        .is_some_and(|secs: u64| secs < 15 * 60);
                                if !fresh {
                                    unknown_reasons.push(format!(
                                        "{}: stale cloud-gone blocker (skip: external check command; run 'brot blocker evaluate')",
                                        b.id
                                    ));
                                }
                            }
                        }
                        ConditionKind::ObjectCleaned => {
                            match store::read(self.store, |r| {
                                super::evaluate::object_cleaned(r, b.reference.as_deref())
                            })? {
                                Tri::True => {}
                                Tri::False => {
                                    blocking_evidence.push(format!(
                                        "{}: waiting on {reference} to be cleaned",
                                        b.id
                                    ));
                                }
                                Tri::FalseBecause(why) => {
                                    blocking_evidence.push(format!("{}: {why}", b.id));
                                }
                                Tri::Unknown(why) => {
                                    unknown_reasons.push(format!("{}: {why}", b.id));
                                }
                            }
                        }
                        ConditionKind::PrMergedOrClosed if offline => {
                            unknown_reasons
                                .push(format!("{}: offline checking PR {reference}", b.id));
                        }
                        other => {
                            let owner = crate::types::condition_owner(other);
                            if let Some(key) = owner
                                && let Ok(ty) = self.types.get(key)
                            {
                                let cond = Condition {
                                    kind: other,
                                    reference,
                                };
                                match evaluate_declared(ty, &cond, &eval_ports) {
                                    Tri::True => {}
                                    Tri::False => {
                                        blocking_evidence
                                            .push(format!("{}: {other} not yet satisfied", b.id));
                                    }
                                    Tri::FalseBecause(why) => {
                                        blocking_evidence.push(format!("{}: {why}", b.id));
                                    }
                                    Tri::Unknown(why) => {
                                        unknown_reasons.push(format!("{}: {why}", b.id));
                                    }
                                }
                            } else {
                                blocking_evidence.push(format!("{}: {text}", b.id));
                            }
                        }
                    }
                }
            }
        }
        if !blocking_evidence.is_empty() {
            return Ok(CheckOutcome::block(
                "K403",
                format!(
                    "{} open blocker(s): {}",
                    blocking_evidence.len(),
                    blocking_evidence[0]
                ),
                "BROT503",
                blocking_evidence,
            ));
        }
        if !unknown_reasons.is_empty() {
            return Ok(CheckOutcome::unknown(
                "K403",
                unknown_reasons[0].clone(),
                unknown_reasons,
            ));
        }
        let _ = row;
        Ok(CheckOutcome::pass(
            "K403",
            "checked blockers are freshly satisfied",
        ))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal per-type check helper threads shared status/sweep state"
    )]
    fn evaluate_remote_branch_checks(
        &self,
        _row: &ObjectRow,
        stored: &Locator,
        configured_mode: Option<DeleteMode>,
        req: &StatusRequest<'_>,
        cache: &ProbeCache<'_>,
        check_ports: &CheckPorts<'_>,
        checks: &mut Vec<CheckOutcome>,
        is_zero_deletion: &mut bool,
        proof: &mut Option<EndOfLifeProof>,
        pr_url: &mut Option<String>,
    ) -> Result<(), BrotError> {
        let common = PathBuf::from(stored.fields.get("repo").map_or("", String::as_str));
        let remote_name = stored.fields.get("remote").map_or("", String::as_str);
        let full_ref = stored.fields.get("ref").map_or("", String::as_str);
        let branch_name = full_ref.strip_prefix("refs/heads/").unwrap_or(full_ref);
        let url = stored.fields.get("url").map_or("", String::as_str);

        if req.offline {
            checks.push(CheckOutcome::unknown(
                "K306",
                "offline (--offline): cannot probe remote ref",
                Vec::new(),
            ));
            return Ok(());
        }

        // K108: single pushurl + URL match.
        if let Err(e) = remote::verify_remote_url(&common, remote_name, url, cache) {
            checks.push(CheckOutcome::block(
                "K108",
                e.message,
                e.code.as_str(),
                Vec::new(),
            ));
            return Ok(());
        }
        checks.push(CheckOutcome::pass(
            "K108",
            "remote URL and single pushurl match locator",
        ));

        // K106: remote default-branch hard stop (`refs/remotes/<remote>/HEAD` and live `ls-remote --symref`).
        let tracking = format!("refs/remotes/{remote_name}/{branch_name}");
        let remote_head = format!("refs/remotes/{remote_name}/HEAD");
        match branch::is_symbolic(&common, &remote_head, cache) {
            Ok(Some(target)) if target == tracking => {
                checks.push(CheckOutcome::block(
                    "K106",
                    format!("default branch ({remote_head} -> {target})"),
                    "BROT504:default-branch",
                    vec![format!("{remote_head} -> {target}")],
                ));
                return Ok(());
            }
            Ok(_) => {}
            Err(e) => {
                checks.push(CheckOutcome::unknown(
                    "K106",
                    format!("could not read {remote_head}: {}", e.message),
                    Vec::new(),
                ));
                return Ok(());
            }
        }

        // Read-only `ls-remote --symref`: checks live default branch AND absence.
        let probe = match remote::probe_remote(&common, remote_name, full_ref, cache) {
            Ok(p) => p,
            Err(e) => {
                checks.push(CheckOutcome::unknown("K306", e.message, Vec::new()));
                return Ok(());
            }
        };
        if probe.default_branch.as_deref() == Some(full_ref) {
            checks.push(CheckOutcome::block(
                "K106",
                format!("remote default branch (HEAD -> {full_ref})"),
                "BROT504:default-branch",
                vec![format!("HEAD -> {full_ref}")],
            ));
            return Ok(());
        }
        checks.push(CheckOutcome::pass(
            "K106",
            "not local or remote default branch",
        ));

        if let Some(sym) = probe.target_symref {
            checks.push(CheckOutcome::block(
                "K103",
                format!("remote ref {full_ref} is symbolic -> {sym}"),
                "BROT504:symbolic-ref",
                vec![sym],
            ));
            return Ok(());
        }

        let Some(sha) = probe.sha else {
            // Already deleted on remote -> zero-deletion auto-reconciliation!
            *is_zero_deletion = true;
            *proof = Some(EndOfLifeProof::RemoteAbsent);
            checks.push(CheckOutcome::pass(
                "K306",
                format!("already deleted on remote '{remote_name}' (will reconcile locally)"),
            ));
            checks.push(CheckOutcome::skip(
                "K405",
                "remote branch already absent (zero pushes)",
            ));
            return Ok(());
        };
        checks.push(CheckOutcome::pass(
            "K306",
            format!("present on remote '{remote_name}' at {}", short_sha(&sha)),
        ));

        // K405: Rung 4 sweep opt-out / --local-only / print-only mode.
        if req.local_only {
            checks.push(CheckOutcome::block(
                "K405",
                "skipped live remote branch deletion (--local-only)",
                "BROT503",
                Vec::new(),
            ));
        } else if req.config.sweep.remote_branches == SweepRemoteBranches::Off {
            checks.push(CheckOutcome::block(
                "K405",
                "remote branch sweep disabled ([sweep] remote-branches = \"off\")",
                "BROT503",
                Vec::new(),
            ));
        } else if configured_mode == Some(DeleteMode::Print) {
            checks.push(CheckOutcome::block(
                "K405",
                "remote-branch delete mode is 'print'",
                "BROT503",
                Vec::new(),
            ));
        } else {
            checks.push(CheckOutcome::pass(
                "K405",
                "remote branch sweep enabled (backup-ref + lease)",
            ));
        }

        // K107: protected branch name globs (`develop`, `staging`, `release/*`, etc.).
        if let Some(glob) = req.config.sweep.matched_protected_glob(branch_name) {
            checks.push(CheckOutcome::block(
                "K107",
                format!("matches protected branch pattern '{glob}'"),
                "BROT504:default-branch",
                vec![glob.to_owned()],
            ));
        } else {
            checks.push(CheckOutcome::pass("K107", "not a protected branch pattern"));
        }

        // Completeness check for backup-ref restorable history.
        match crate::clean::git::completeness::check(&common, &[], check_ports) {
            Ok(Some(r)) => {
                checks.push(CheckOutcome::block(
                    "K108",
                    r.message,
                    r.key.as_str(),
                    r.evidence,
                ));
            }
            Ok(None) => {}
            Err(e) => {
                checks.push(CheckOutcome::unknown(
                    "K108",
                    format!("could not verify repository completeness: {}", e.message),
                    Vec::new(),
                ));
            }
        }

        let Some(slug) = parse_github_slug(url) else {
            checks.push(CheckOutcome::block(
                "K202",
                "non-GitHub remote cannot verify merged PR",
                "BROT504:unmerged",
                vec![sha],
            ));
            return Ok(());
        };
        if cache.is_multi_object_repo(&common) {
            cache.enable_batch_slug(&slug);
        }

        if req.config.clean.check_pr_merge == CheckPrMerge::Never {
            checks.push(CheckOutcome::unknown(
                "K202",
                "clean.check-pr-merge = never; cannot verify remote PR state",
                vec![sha],
            ));
            return Ok(());
        }

        // Fetch same-repo PRs (paginated/truncation-checked in GhCli).
        let same_repo_prs = match cache.prs_for_branch(&slug, branch_name) {
            Ok(prs) => prs
                .into_iter()
                .filter(|p| p.is_same_repo(&slug))
                .collect::<Vec<_>>(),
            Err(f) => {
                let msg = if f.is_rate_limited() {
                    "rate-limited".to_owned()
                } else {
                    f.message().to_owned()
                };
                checks.push(CheckOutcome::unknown("K201", msg.clone(), Vec::new()));
                checks.push(CheckOutcome::unknown("K202", msg, Vec::new()));
                return Ok(());
            }
        };

        // K201: no open PR.
        if let Some(open_pr) = same_repo_prs.iter().find(|p| p.state == PrState::Open) {
            checks.push(CheckOutcome::block(
                "K201",
                format!("open PR #{} ({})", open_pr.number, open_pr.url),
                "BROT504:pr-open",
                vec![open_pr.url.clone()],
            ));
        } else {
            checks.push(CheckOutcome::pass("K201", "no open PR"));
        }

        // K202: exact merged PR at live remote tip SHA.
        let merged_prs: Vec<&BranchPrInfo> = same_repo_prs
            .iter()
            .filter(|p| p.state == PrState::Merged)
            .collect();
        if let Some(matched) = merged_prs
            .iter()
            .find(|p| p.head_ref_oid.eq_ignore_ascii_case(&sha))
        {
            *pr_url = Some(matched.url.clone());
            *proof = Some(EndOfLifeProof::MergedPr {
                number: matched.number,
                url: matched.url.clone(),
                head_ref_oid: matched.head_ref_oid.clone(),
                tip_sha: sha.clone(),
                exact_sha_match: true,
            });
            checks.push(CheckOutcome::pass(
                "K202",
                format!("merged via PR #{} ({})", matched.number, matched.url),
            ));
        } else if let Some(closed) = same_repo_prs.iter().find(|p| p.state == PrState::Closed) {
            checks.push(CheckOutcome::block(
                "K202",
                format!(
                    "PR #{} closed without merging ({})",
                    closed.number, closed.url
                ),
                "BROT504:pr-closed-unmerged",
                vec![closed.url.clone()],
            ));
        } else if let Some(prev) = merged_prs.first() {
            checks.push(CheckOutcome::block(
                "K202",
                format!(
                    "remote tip {} differs from merged PR #{} head {}",
                    short_sha(&sha),
                    prev.number,
                    short_sha(&prev.head_ref_oid)
                ),
                "BROT504:unmerged",
                vec![sha, prev.url.clone()],
            ));
        } else {
            checks.push(CheckOutcome::block(
                "K202",
                "no merged GitHub PR for remote branch",
                "BROT504:unmerged",
                vec![sha],
            ));
        }

        // Rung 4 long-lived & stacked-PR guards (K205, K204, K206).
        let audit = remote::audit_rung4_guards(
            &slug,
            branch_name,
            &same_repo_prs,
            &req.config.sweep,
            cache,
        );
        if audit.same_repo_merged_pr_count > 1 {
            checks.push(CheckOutcome::block(
                "K205",
                format!(
                    "branch name reused across {} merged PRs (long-lived guard)",
                    audit.same_repo_merged_pr_count
                ),
                "BROT504:unmerged",
                Vec::new(),
            ));
        } else {
            checks.push(CheckOutcome::pass("K205", "single-use branch name"));
        }

        match audit.stacked_open_prs {
            Ok(stacked) if stacked.is_empty() => {
                checks.push(CheckOutcome::pass(
                    "K204",
                    "no open stacked PRs targeting branch",
                ));
            }
            Ok(stacked) => {
                let ev: Vec<String> = stacked.iter().map(|p| p.url.clone()).collect();
                checks.push(CheckOutcome::block(
                    "K204",
                    format!(
                        "{} open stacked PR(s) target this branch (first #{})",
                        stacked.len(),
                        stacked[0].number
                    ),
                    "BROT504:pr-open",
                    ev,
                ));
            }
            Err(f) => {
                let msg = if f.is_rate_limited() {
                    "rate-limited".to_owned()
                } else {
                    f.message().to_owned()
                };
                checks.push(CheckOutcome::unknown("K204", msg, Vec::new()));
            }
        }

        match audit.branch_protection {
            Ok(prot) if !prot.is_protected() => {
                checks.push(CheckOutcome::pass(
                    "K206",
                    "no GitHub branch protection or active rulesets",
                ));
            }
            Ok(prot) => {
                let why = if prot.protected && prot.active_rulesets > 0 {
                    format!(
                        "branch is protected and has {} active ruleset(s)",
                        prot.active_rulesets
                    )
                } else if prot.protected {
                    "GitHub branch protection is enabled".to_owned()
                } else {
                    format!(
                        "{} active GitHub repository ruleset(s)",
                        prot.active_rulesets
                    )
                };
                checks.push(CheckOutcome::block(
                    "K206",
                    why,
                    "BROT504:default-branch",
                    Vec::new(),
                ));
            }
            Err(f) => {
                let msg = if f.is_rate_limited() {
                    "rate-limited".to_owned()
                } else {
                    f.message().to_owned()
                };
                checks.push(CheckOutcome::unknown("K206", msg, Vec::new()));
            }
        }

        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal per-type check helper threads shared status/sweep state"
    )]
    fn evaluate_local_branch_checks(
        &self,
        row: &ObjectRow,
        stored: &Locator,
        obj_view: &ObjectView<'_>,
        req: &StatusRequest<'_>,
        cache: &ProbeCache<'_>,
        check_ports: &CheckPorts<'_>,
        checks: &mut Vec<CheckOutcome>,
        is_zero_deletion: &mut bool,
        proof: &mut Option<EndOfLifeProof>,
        pr_url: &mut Option<String>,
        checked_out_in: &mut Option<PathBuf>,
        stale_tracking_hint: &mut bool,
        legacy_missing_creation_sha: &mut bool,
    ) -> Result<(), BrotError> {
        let t = self.types.get("branch")?;
        match t.locate(stored, &self.ports) {
            Ok(Existence::Gone) => {
                *is_zero_deletion = true;
                checks.push(CheckOutcome::pass(
                    "K306",
                    "branch ref already absent (will reconcile as gone)",
                ));
                return Ok(());
            }
            Ok(Existence::Unknown(why)) => {
                checks.push(CheckOutcome::unknown("K306", why, Vec::new()));
                return Ok(());
            }
            Ok(Existence::Exists) => {
                checks.push(CheckOutcome::pass("K306", "local branch exists"));
            }
            Err(e) => {
                checks.push(CheckOutcome::unknown(
                    "K306",
                    format!("presence probe failed: {}", e.message),
                    Vec::new(),
                ));
                return Ok(());
            }
        }

        let common = PathBuf::from(stored.fields.get("repo").map_or("", String::as_str));
        let full_ref = stored.fields.get("ref").map_or("", String::as_str);

        // K106: refuse local default branch (remote HEAD symref, or init.defaultBranch / main / master).
        match branch::is_default_branch(&common, full_ref, cache) {
            Ok(Some(why)) => {
                checks.push(CheckOutcome::block(
                    "K106",
                    why,
                    "BROT504:default-branch",
                    vec![full_ref.to_owned()],
                ));
                if !req.details && req.explain.is_none() {
                    return Ok(());
                }
            }
            Ok(None) => {
                checks.push(CheckOutcome::pass("K106", "not default branch"));
            }
            Err(e) => {
                checks.push(CheckOutcome::unknown(
                    "K106",
                    format!("could not check default branch: {}", e.message),
                    Vec::new(),
                ));
            }
        }

        if !req.offline
            && cache.is_multi_object_repo(&common)
            && let Ok(Some(slug)) = branch::github_slug_for_ref(&common, full_ref, cache)
        {
            cache.enable_batch_slug(&slug);
        }

        let tc = match branch::check(obj_view, check_ports) {
            Ok(tc) => tc,
            Err(e) if e.code == ErrorCode::TargetChanged => {
                *is_zero_deletion = true;
                checks.push(CheckOutcome::pass(
                    "K306",
                    "branch ref absent (will reconcile as gone)",
                ));
                return Ok(());
            }
            Err(e) => {
                checks.push(CheckOutcome::unknown("K104", e.message, Vec::new()));
                return Ok(());
            }
        };

        let mut has_checked_out = false;
        let mut has_pr_open = false;
        let mut has_unmerged = false;
        for r in &tc.refusals {
            match r.key {
                RefusalKey::DefaultBranch => {} // K106 above
                RefusalKey::CheckedOut => {
                    has_checked_out = true;
                    if let Some(p) = r.evidence.first() {
                        *checked_out_in = Some(PathBuf::from(p));
                    }
                    checks.push(CheckOutcome::block(
                        "K103",
                        r.message.clone(),
                        r.key.as_str(),
                        r.evidence.clone(),
                    ));
                }
                RefusalKey::SymbolicRef => {
                    has_checked_out = true;
                    checks.push(CheckOutcome::block(
                        "K103",
                        r.message.clone(),
                        r.key.as_str(),
                        r.evidence.clone(),
                    ));
                }
                RefusalKey::PartialClone => {
                    checks.push(CheckOutcome::block(
                        "K102",
                        r.message.clone(),
                        r.key.as_str(),
                        r.evidence.clone(),
                    ));
                }
                RefusalKey::PrOpen => {
                    has_pr_open = true;
                    checks.push(CheckOutcome::block(
                        "K201",
                        r.message.clone(),
                        r.key.as_str(),
                        r.evidence.clone(),
                    ));
                }
                RefusalKey::Unmerged | RefusalKey::UnpushedCommits => {
                    has_unmerged = true;
                    if let Some(fu) = &tc.forge_unknown {
                        let msg = if tc.rate_limited {
                            "rate-limited".to_owned()
                        } else {
                            fu.clone()
                        };
                        checks.push(CheckOutcome::unknown("K202", msg, r.evidence.clone()));
                    } else if req.offline
                        && branch::github_slug_for_ref(&common, full_ref, cache)
                            .ok()
                            .flatten()
                            .is_some()
                    {
                        checks.push(CheckOutcome::unknown(
                            "K202",
                            "offline (--offline): cannot check GitHub PR merge state",
                            r.evidence.clone(),
                        ));
                    } else {
                        *stale_tracking_hint = true;
                        checks.push(CheckOutcome::block(
                            "K104",
                            r.message.clone(),
                            r.key.as_str(),
                            r.evidence.clone(),
                        ));
                    }
                }
                other => {
                    checks.push(CheckOutcome::block(
                        "K104",
                        r.message.clone(),
                        other.as_str(),
                        r.evidence.clone(),
                    ));
                }
            }
        }
        if !has_checked_out {
            checks.push(CheckOutcome::pass("K103", "branch not checked out"));
        }

        // Verify local-only merge creation_sha + GitHub open-PR fail-closed rule (Q2).
        verify_git_eol_proof(
            row,
            &common,
            full_ref,
            tc.proof,
            has_pr_open,
            has_unmerged,
            req,
            cache,
            checks,
            proof,
            pr_url,
            legacy_missing_creation_sha,
        );

        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal per-type check helper threads shared status/sweep state"
    )]
    fn evaluate_worktree_checks(
        &self,
        row: &ObjectRow,
        stored: &Locator,
        obj_view: &ObjectView<'_>,
        req: &StatusRequest<'_>,
        cache: &ProbeCache<'_>,
        check_ports: &CheckPorts<'_>,
        deny: &DenyList,
        checks: &mut Vec<CheckOutcome>,
        is_zero_deletion: &mut bool,
        proof: &mut Option<EndOfLifeProof>,
        pr_url: &mut Option<String>,
        stale_tracking_hint: &mut bool,
        legacy_missing_creation_sha: &mut bool,
        ignored_loss: &mut Option<crate::clean::ignored::IgnoredLossReport>,
    ) -> Result<(), BrotError> {
        let common = PathBuf::from(stored.fields.get("repo").map_or("", String::as_str));
        let wt_path = PathBuf::from(stored.fields.get("path").map_or("", String::as_str));

        // Check worktree listing vs presence on disk.
        let listing = crate::clean::git::worktree_listing(&common, &wt_path, cache, req.clean.at);
        match listing {
            crate::clean::git::Listing::NotListed => {
                // If neither listed nor on disk -> confirmed absent (auto-reconcile).
                if matches!(self.ports.fs.lstat(&wt_path), Ok(None)) {
                    *is_zero_deletion = true;
                    checks.push(CheckOutcome::pass(
                        "K306",
                        "worktree already removed and unlisted (will reconcile as gone)",
                    ));
                    return Ok(());
                }
                checks.push(CheckOutcome::block(
                    "K102",
                    "path exists on disk but is not listed as a linked worktree",
                    "BROT504:locked",
                    vec![wt_path.display().to_string()],
                ));
                return Ok(());
            }
            crate::clean::git::Listing::CannotTell(e) => {
                checks.push(CheckOutcome::unknown("K306", e.message, Vec::new()));
                return Ok(());
            }
            crate::clean::git::Listing::Listed => {
                checks.push(CheckOutcome::pass(
                    "K306",
                    "linked worktree registered in git",
                ));
            }
        }

        // K305: caller cwd hard stop.
        if let Some(cwd) = req.cwd
            && sanity::path_contains_cwd(&wt_path, cwd, self.ports.fs)
        {
            checks.push(CheckOutcome::block(
                "K305",
                format!("contains caller cwd {}", cwd.display()),
                "BROT505",
                vec![cwd.display().to_string()],
            ));
        } else {
            checks.push(CheckOutcome::pass("K305", "outside caller cwd"));
        }

        // K304: deny list.
        match deny.matches(&wt_path, self.ports.fs) {
            Ok(Some(d)) => {
                checks.push(CheckOutcome::block(
                    "K304",
                    format!("deny-listed ({})", d.why),
                    "BROT505",
                    vec![wt_path.display().to_string()],
                ));
            }
            Ok(None) => {
                checks.push(CheckOutcome::pass("K304", "not deny-listed"));
            }
            Err(e) => {
                checks.push(CheckOutcome::unknown(
                    "K304",
                    format!("could not verify deny-list: {}", e.message),
                    Vec::new(),
                ));
            }
        }

        // Inspect attached branch vs detached HEAD (`K105`).
        let (listed_branch, list_worktrees_err) =
            match worktree_checks::list_worktrees(cache, &common) {
                Ok(list) => {
                    let norm_wt = normalize(&wt_path);
                    let real_wt = self.ports.fs.realpath(&wt_path).ok();
                    let br = list
                        .into_iter()
                        .find(|l| {
                            let lp = Path::new(&l.path);
                            normalize(lp) == norm_wt
                                || real_wt.as_deref().is_some_and(|rw| {
                                    self.ports.fs.realpath(lp).ok().as_deref() == Some(rw)
                                })
                        })
                        .and_then(|l| l.branch);
                    (br, None)
                }
                Err(e) => (None, Some(e.message)),
            };

        if !req.offline
            && cache.is_multi_object_repo(&common)
            && let Some(br) = listed_branch.as_deref()
            && let Ok(Some(slug)) = branch::github_slug_for_ref(&common, br, cache)
        {
            cache.enable_batch_slug(&slug);
        }

        let tc = match worktree_checks::check(obj_view, check_ports) {
            Ok(tc) => tc,
            Err(e) => {
                checks.push(CheckOutcome::block(
                    "K102",
                    e.message,
                    e.code.as_str(),
                    Vec::new(),
                ));
                return Ok(());
            }
        };

        if !tc.stale_entry {
            if let Some(err) = list_worktrees_err {
                checks.push(CheckOutcome::unknown(
                    "K105",
                    format!("could not list worktrees: {err}"),
                    Vec::new(),
                ));
            } else if let Some(br) = &listed_branch {
                checks.push(CheckOutcome::pass(
                    "K105",
                    format!("attached to branch {br}"),
                ));
            } else {
                checks.push(CheckOutcome::block(
                    "K105",
                    "detached HEAD fails safe to review",
                    "BROT504:unmerged",
                    Vec::new(),
                ));
            }
        } else {
            checks.push(CheckOutcome::skip(
                "K105",
                "stale worktree entry (directory absent)",
            ));
        }

        let mut has_dirty = false;
        let mut has_unblocked_issue = false;
        let mut has_pr_open = false;
        let mut has_unmerged = false;
        for r in &tc.refusals {
            match r.key {
                RefusalKey::DirtyTree | RefusalKey::HiddenChanges => {
                    has_dirty = true;
                    if r.key == RefusalKey::DirtyTree
                        && let Ok(Some(names)) = cache.filters_needed(&wt_path)
                    {
                        let names: Vec<String> = names.into_iter().collect();
                        checks.push(CheckOutcome::unknown(
                            "K101",
                            format!(
                                "cannot tell whether {} path(s) changed without running the \
                                 filter '{}', which this repository's own Git settings name; \
                                 if you trust them, run `git status` in the worktree and check again",
                                r.evidence.len(),
                                names.join("', '")
                            ),
                            r.evidence.clone(),
                        ));
                        continue;
                    }
                    checks.push(CheckOutcome::block(
                        "K101",
                        r.message.clone(),
                        r.key.as_str(),
                        r.evidence.clone(),
                    ));
                }
                RefusalKey::Locked
                | RefusalKey::UnbornHead
                | RefusalKey::OperationInProgress
                | RefusalKey::Submodules
                | RefusalKey::SubmoduleUnpushedCommits
                | RefusalKey::PartialClone => {
                    has_unblocked_issue = true;
                    checks.push(CheckOutcome::block(
                        "K102",
                        r.message.clone(),
                        r.key.as_str(),
                        r.evidence.clone(),
                    ));
                }
                RefusalKey::PrOpen => {
                    has_pr_open = true;
                    checks.push(CheckOutcome::block(
                        "K201",
                        r.message.clone(),
                        r.key.as_str(),
                        r.evidence.clone(),
                    ));
                }
                RefusalKey::Unmerged | RefusalKey::UnpushedCommits => {
                    has_unmerged = true;
                    if let Some(fu) = &tc.forge_unknown {
                        let msg = if tc.rate_limited {
                            "rate-limited".to_owned()
                        } else {
                            fu.clone()
                        };
                        checks.push(CheckOutcome::unknown("K202", msg, r.evidence.clone()));
                    } else if req.offline
                        && listed_branch.as_deref().is_some_and(|br| {
                            branch::github_slug_for_ref(&common, br, cache)
                                .ok()
                                .flatten()
                                .is_some()
                        })
                    {
                        checks.push(CheckOutcome::unknown(
                            "K202",
                            "offline (--offline): cannot check GitHub PR merge state",
                            r.evidence.clone(),
                        ));
                    } else {
                        if r.key == RefusalKey::Unmerged {
                            *stale_tracking_hint = true;
                        }
                        checks.push(CheckOutcome::block(
                            "K104",
                            r.message.clone(),
                            r.key.as_str(),
                            r.evidence.clone(),
                        ));
                    }
                }
                other => {
                    checks.push(CheckOutcome::block(
                        "K102",
                        r.message.clone(),
                        other.as_str(),
                        r.evidence.clone(),
                    ));
                }
            }
        }
        if !has_dirty {
            checks.push(CheckOutcome::pass("K101", "working tree clean"));
        }
        if !has_unblocked_issue {
            checks.push(CheckOutcome::pass(
                "K102",
                "worktree unlocked with no active operations",
            ));
        }

        if let Some(br) = listed_branch.as_deref() {
            verify_git_eol_proof(
                row,
                &common,
                br,
                tc.proof,
                has_pr_open,
                has_unmerged,
                req,
                cache,
                checks,
                proof,
                pr_url,
                legacy_missing_creation_sha,
            );
        }

        // B1: fail-closed recursive gitignored worktree verification (`K301` + `K302`).
        let expand_checks = req.details || req.explain.is_some();
        let blocked_by_hard_fs = checks
            .iter()
            .any(|c| matches!(c.code, "K305" | "K304") && c.state == CheckState::Block);
        if !tc.stale_entry {
            if expand_checks || !blocked_by_hard_fs {
                match worktree_checks::list_ignored_entries(cache, &wt_path) {
                    Ok(ignored_entries) => {
                        let verdict = ignored::verify_worktree_ignored(
                            &wt_path,
                            &ignored_entries,
                            &req.config.sweep.ignored_allowlist,
                            req.clean.at,
                        );
                        *ignored_loss =
                            Some(crate::clean::ignored::IgnoredLossReport::from_verdict(
                                &ignored_entries,
                                &verdict,
                                &[],
                            ));
                        match verdict {
                            IgnoredVerdict::Clean { verified_entries } => {
                                let msg = if verified_entries == 0 {
                                    "no gitignored files".to_owned()
                                } else {
                                    format!(
                                        "{verified_entries} allow-listed cache entry(ies) verified clean"
                                    )
                                };
                                checks.push(CheckOutcome::pass("K301", msg));
                            }
                            IgnoredVerdict::Blocked { findings } => {
                                let ev: Vec<String> = findings
                                    .iter()
                                    .map(ignored::IgnoredFinding::describe)
                                    .collect();
                                let has_nested_git = findings
                                    .iter()
                                    .any(|f| f.reason == IgnoredBlockReason::NestedGitRepo);
                                checks.push(CheckOutcome::block(
                                    "K301",
                                    format!("ignored file(s) at risk: {}", ev[0]),
                                    "BROT506",
                                    ev.clone(),
                                ));
                                if has_nested_git {
                                    checks.push(CheckOutcome::block(
                                        "K302",
                                        "nested git repository inside ignored directory",
                                        "BROT506:ignored-repository",
                                        ev,
                                    ));
                                }
                            }
                            IgnoredVerdict::Unknown { reason } => {
                                checks.push(CheckOutcome::unknown("K301", reason, Vec::new()));
                            }
                        }
                    }
                    Err(e) => {
                        *ignored_loss = Some(crate::clean::ignored::IgnoredLossReport::unknown(
                            format!("could not list gitignored files: {}", e.message),
                            &[],
                        ));
                        checks.push(CheckOutcome::unknown(
                            "K301",
                            format!("could not list gitignored files: {}", e.message),
                            Vec::new(),
                        ));
                    }
                }
            }

            // Stage 6 sanity pass (escaping symlinks, nested repos, deny list, cwd).
            // Skip the redundant full-tree walk (and its O(N^2) sibling-worktree
            // alternates scan) when B1 already found a nested repo (`K302`) or when
            // compact mode already has a blocking/unknown check. Every candidate that
            // could be `Ready` still runs the full Stage 6 sanity check here AND inside
            // `object_clean` during `sweep`.
            let already_has_nested_repo = checks
                .iter()
                .any(|c| c.code == "K302" && c.state == CheckState::Block);
            let already_stopped = checks.iter().any(|c| c.state.stops_sweep());
            if !already_has_nested_repo && (expand_checks || !already_stopped) {
                let machine_id = store::read(self.store, |r| r.machine_id())?;
                let plan_ports = PlanPorts {
                    check: *check_ports,
                    forge: cache,
                    machine_id: &machine_id,
                };
                match self.types.get("worktree")?.plan_clean(
                    obj_view,
                    DeleteMode::Archive,
                    &plan_ports,
                ) {
                    Ok(plan) if !plan.roots.is_empty() => {
                        self.record_sanity_checks(&plan, check_ports, deny, req.cwd, checks);
                    }
                    Ok(_) => {}
                    Err(e) => {
                        checks.push(CheckOutcome::unknown(
                            "K302",
                            format!("could not plan worktree sanity walk: {}", e.message),
                            Vec::new(),
                        ));
                    }
                }
            }
        } else {
            checks.push(CheckOutcome::skip(
                "K301",
                "stale worktree entry (directory absent)",
            ));
        }

        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal per-type check helper threads shared status/sweep state"
    )]
    fn evaluate_path_checks(
        &self,
        row: &ObjectRow,
        stored: &Locator,
        obj_view: &ObjectView<'_>,
        req: &StatusRequest<'_>,
        check_ports: &CheckPorts<'_>,
        deny: &DenyList,
        checks: &mut Vec<CheckOutcome>,
        is_zero_deletion: &mut bool,
    ) -> Result<(), BrotError> {
        let t = self.types.get(&row.type_key)?;
        match t.locate(stored, &self.ports) {
            Ok(Existence::Gone) => {
                *is_zero_deletion = true;
                checks.push(CheckOutcome::pass(
                    "K306",
                    "path already absent on disk (will reconcile as gone)",
                ));
                return Ok(());
            }
            Ok(Existence::Unknown(why)) => {
                checks.push(CheckOutcome::unknown("K306", why, Vec::new()));
                return Ok(());
            }
            Ok(Existence::Exists) => {
                checks.push(CheckOutcome::pass("K306", "path exists on disk"));
            }
            Err(e) => {
                checks.push(CheckOutcome::unknown(
                    "K306",
                    format!("presence probe failed: {}", e.message),
                    Vec::new(),
                ));
                return Ok(());
            }
        }
        let path = PathBuf::from(stored.fields.get("path").map_or("", String::as_str));
        if let Some(cwd) = req.cwd
            && sanity::path_contains_cwd(&path, cwd, self.ports.fs)
        {
            checks.push(CheckOutcome::block(
                "K305",
                format!("contains caller cwd {}", cwd.display()),
                "BROT505",
                vec![cwd.display().to_string()],
            ));
        } else {
            checks.push(CheckOutcome::pass("K305", "outside caller cwd"));
        }
        match deny.matches(&path, self.ports.fs) {
            Ok(Some(d)) => {
                checks.push(CheckOutcome::block(
                    "K304",
                    format!("deny-listed ({})", d.why),
                    "BROT505",
                    vec![path.display().to_string()],
                ));
            }
            Ok(None) => {
                checks.push(CheckOutcome::pass("K304", "not deny-listed"));
            }
            Err(e) => {
                checks.push(CheckOutcome::unknown(
                    "K304",
                    format!("could not verify deny-list: {}", e.message),
                    Vec::new(),
                ));
            }
        }

        // Run Stage 6 sanity for directories (nested repos, escaping symlinks, deny list).
        if row.type_key == "directory" {
            let machine_id = store::read(self.store, |r| r.machine_id())?;
            let plan_ports = PlanPorts {
                check: *check_ports,
                forge: check_ports.forge,
                machine_id: &machine_id,
            };
            match t.plan_clean(obj_view, DeleteMode::Quarantine, &plan_ports) {
                Ok(plan) if !plan.roots.is_empty() => {
                    self.record_sanity_checks(&plan, check_ports, deny, req.cwd, checks);
                }
                Ok(_) => {}
                Err(e) => {
                    checks.push(CheckOutcome::unknown(
                        "K302",
                        format!("could not plan directory sanity walk: {}", e.message),
                        Vec::new(),
                    ));
                }
            }
        }
        Ok(())
    }

    fn record_sanity_checks(
        &self,
        plan: &crate::clean::CleanPlan,
        check_ports: &CheckPorts<'_>,
        deny: &DenyList,
        cwd: Option<&Path>,
        checks: &mut Vec<CheckOutcome>,
    ) {
        let ctx = SanityContext {
            registered_peers: Vec::new(),
            dry_run_assumed_removed: Vec::new(),
            caller_cwd: cwd.map(Path::to_path_buf),
        };
        match sanity::run_with_context(plan, check_ports, deny, &ctx) {
            Ok(report) => {
                let mut has_nested = false;
                let escaping = report.escaping_check();
                for r in report.refusals {
                    match r.key {
                        RefusalKey::IgnoredRepository | RefusalKey::NestedRepository => {
                            has_nested = true;
                            if !checks
                                .iter()
                                .any(|c| c.code == "K302" && c.state == CheckState::Block)
                            {
                                checks.push(CheckOutcome::block(
                                    "K302",
                                    r.message,
                                    r.key.as_str(),
                                    r.evidence,
                                ));
                            }
                        }
                        _ => {}
                    }
                }
                if !has_nested && !checks.iter().any(|c| c.code == "K302") {
                    checks.push(CheckOutcome::pass("K302", "no nested git repositories"));
                }
                checks.push(match escaping {
                    Some((detail, evidence)) => {
                        CheckOutcome::from_code("K303", CheckState::Pass, detail, None, evidence)
                    }
                    None => CheckOutcome::pass("K303", "no escaping symlinks"),
                });
            }
            Err(e) => {
                let is_cwd = e
                    .details
                    .as_deref()
                    .is_some_and(|d| d.reasons.iter().any(|r| r == "caller-cwd"));
                let is_repo = e.details.as_deref().is_some_and(|d| {
                    d.reasons.iter().any(|r| {
                        matches!(
                            r.as_str(),
                            "primary-repository"
                                | "bare-repository"
                                | "separate-git-dir"
                                | "linked-worktree"
                                | "repository-hazard"
                                | "alternates-borrower"
                        )
                    })
                });
                let code = if is_cwd {
                    "K305"
                } else if is_repo {
                    "K302"
                } else {
                    "K304"
                };
                if !checks
                    .iter()
                    .any(|c| c.code == code && c.state == CheckState::Block)
                {
                    // Replace a prior `Pass` for the same code if sanity caught a nested denial.
                    checks.retain(|c| c.code != code);
                    checks.push(CheckOutcome::block(
                        code,
                        e.message,
                        e.code.as_str(),
                        Vec::new(),
                    ));
                }
            }
        }
    }

    /// Re-verify live session ownership right before acting on `id` during `sweep` (Q3).
    fn recheck_live_authority(
        &self,
        id: ObjectId,
        plan: &ScopePlan,
        liveness: &dyn LivenessPort,
        config: &Config,
    ) -> Result<bool, BrotError> {
        let lr = self.liveness_check(liveness, config.liveness.stale_after.duration)?;
        store::read(self.store, |r| {
            let mut live_map = BTreeMap::new();
            for s in r.sessions()? {
                live_map.insert(s.id, s.liveness);
            }
            for s in &lr.sessions {
                live_map.insert(s.session, s.computed);
            }
            let owners = super::scope::disposal_owners(r, id, &live_map)?;
            Ok(match &plan.resolved {
                ResolvedScope::Repo { .. } | ResolvedScope::All => {
                    if let Some((sweepable, own_cont)) = &plan.agent_authority {
                        super::scope::has_agent_authority(
                            id,
                            &owners,
                            sweepable,
                            own_cont,
                            &plan.inferred_only,
                            &live_map,
                        )
                    } else if plan.caller_source == Source::Human {
                        owners.iter().all(|s| {
                            live_map.get(s).copied().unwrap_or(Liveness::Active) != Liveness::Active
                        })
                    } else {
                        false
                    }
                }
                ResolvedScope::Session {
                    human_tty_target: true,
                    ..
                } => owners.iter().all(|s| {
                    plan.human_target_continuations.contains(s)
                        || live_map.get(s).copied().unwrap_or(Liveness::Active) != Liveness::Active
                }),
                ResolvedScope::Session {
                    view_only: false, ..
                } => {
                    if let Some((sweepable, own_cont)) = &plan.agent_authority {
                        super::scope::has_agent_authority(
                            id,
                            &owners,
                            sweepable,
                            own_cont,
                            &plan.inferred_only,
                            &live_map,
                        )
                    } else {
                        false
                    }
                }
                _ => false,
            })
        })
    }

    /// Execute one zero-deletion auto-reconciliation item (PR merged/closed,
    /// already-deleted remote branch, or confirmed-absent local item).
    /// Returns `true` when a hard execution error occurred (for `--fail-fast`).
    fn execute_reconcile_item(
        &self,
        req: &SweepRequest<'_>,
        item: &mut StatusSweepItem,
        plan_fp: &str,
        approved_target: Option<&crate::clean::policy::CanonicalTarget>,
    ) -> bool {
        // For merged/closed PRs, run through `object_clean` (`MarkOnly`) so Step 10b
        // re-verifies live PR state and records `auto_validated_proof` in `action_log`.
        if item.type_key == "pr" {
            let res = self.execute_clean_item(req, item, None, plan_fp, approved_target);
            if item.verdict == SweepVerdict::Swept {
                item.verdict = SweepVerdict::Reconciled;
                item.restore_command = None;
                item.outcome_note = Some("reconciled (PR terminal)".to_owned());
            }
            return res;
        }

        // For already-deleted remote branches, reconcile strictly locally without
        // EVER delegating to `object_clean` (which could live-push if the branch
        // were re-pushed concurrently, violating `--local-only`, `[sweep]
        // remote-branches = "off"`, and Rung 4 guards!).
        if item.is_remote_branch {
            return self.reconcile_absent_remote_branch(req, item, plan_fp);
        }

        // Confirmed-absent local file/dir/branch/worktree: acquire exclusive
        // object lock, re-verify absence live, and apply a revision CAS check
        // so concurrent recreation + re-registration resolves as `Raced`.
        let Some(stored) = item.stored_locator.as_ref() else {
            item.verdict = SweepVerdict::Error;
            item.error_code = Some(ErrorCode::Unexpected.as_str());
            item.outcome_note = Some("missing locator for reconciliation".to_owned());
            return true;
        };
        let _lock = match req
            .status
            .clean
            .locks
            .try_lock(LockName::Object(item.id), LockMode::Exclusive)
        {
            Ok(Some(g)) => g,
            Ok(None) => {
                item.verdict = SweepVerdict::Raced;
                item.outcome_note = Some("raced: object lock is busy".to_owned());
                return false;
            }
            Err(e) => {
                item.verdict = SweepVerdict::Error;
                item.error_code = Some(ErrorCode::Io.as_str());
                item.outcome_note = Some(format!("failed to lock {}: {e}", item.id));
                return true;
            }
        };
        let observed_revision = item.row.as_ref().map(|r| r.revision);
        let still_absent = match self.types.get(&item.type_key) {
            Ok(t) => match t.locate(stored, &self.ports) {
                Ok(Existence::Gone) => true,
                Ok(Existence::Exists) => {
                    item.verdict = SweepVerdict::Raced;
                    item.outcome_note =
                        Some("raced: target reappeared before reconciliation".to_owned());
                    return false;
                }
                Ok(Existence::Unknown(why)) => {
                    item.verdict = SweepVerdict::Raced;
                    item.outcome_note = Some(format!("raced: could not confirm absence ({why})"));
                    return false;
                }
                Err(e) => {
                    item.verdict = SweepVerdict::Error;
                    item.error_code = Some(e.code.as_str());
                    item.outcome_note = Some(e.message);
                    return true;
                }
            },
            Err(e) => {
                item.verdict = SweepVerdict::Error;
                item.error_code = Some(e.code.as_str());
                item.outcome_note = Some(e.message);
                return true;
            }
        };
        if !still_absent {
            return false;
        }
        let now = self.now();
        let write_res = store::write(self.store, |tx| {
            let cur = super::require_object(tx, item.id)?;
            if !cur.status.is_outstanding()
                || cur.status == Status::Keep
                || cur.status == Status::Cleaning
                || tx.claim(item.id)?.is_some()
                || observed_revision.is_some_and(|rev| cur.revision != rev)
            {
                return Err(BrotError::new(
                    ErrorCode::CleanClaimRefused,
                    format!(
                        "{} changed (status={}, rev={}) before reconciliation",
                        item.id, cur.status, cur.revision
                    ),
                ));
            }
            let actor = self.actor(tx, &req.status.context.caller, &now)?;
            let confirmed_pending_close = cur.needs_close_verification();
            if confirmed_pending_close {
                Self::confirm_pending_close_tx(tx, &cur, "confirmed absent by sweep", &now)?;
            } else {
                let next_planes = crate::model::ObjectPlanes {
                    intent: crate::model::Intent::Ephemeral,
                    observed_state: crate::model::ObservedState::Absent,
                    observed_confidence: Some(crate::model::ObservedConfidence::Verified),
                    observed_fingerprint: cur.planes.observed_fingerprint.clone(),
                    observed_reason: Some("confirmed absent by sweep".to_owned()),
                    observed_at: Some(now.clone()),
                    ledger_state: crate::model::LedgerState::None,
                };
                tx.set_status(
                    item.id,
                    &StatusUpdate {
                        status: Status::Gone,
                        reason: "confirmed absent by sweep".to_owned(),
                        // Preserve `needs_validation` on the row (Q1 invariant).
                        needs_validation: cur.needs_validation,
                        checked_at: now.clone(),
                        now: now.clone(),
                        planes: next_planes,
                    },
                )?;
            }
            let mut detail = json!({
                "outcome": if confirmed_pending_close {
                    "reconciled-pending-close"
                } else {
                    "reconciled-absent"
                },
                "via": "sweep",
                "caller": crate::clean::policy::audit_caller_label(req.status.context.caller.source),
                "plan_fingerprint": plan_fp,
            });
            if let Some(obo) =
                crate::clean::policy::on_behalf_of_hint(req.status.context.caller.source)
            {
                detail["on_behalf_of"] = json!(obo);
            }
            if cur.needs_validation {
                detail["auto_validated_proof"] = json!({
                    "proof_kind": "zero-deletion-reconcile",
                });
            }
            self.log(tx, &actor, Action::Reconcile, Some(item.id), &detail, &now)?;
            Ok(confirmed_pending_close)
        });
        match write_res {
            Ok(confirmed_pending_close) => {
                item.verdict = SweepVerdict::Reconciled;
                item.restore_command = None;
                item.outcome_note = Some(
                    if confirmed_pending_close {
                        "reconciled (confirmed pending close -> cleaned)"
                    } else {
                        "reconciled (confirmed absent -> gone)"
                    }
                    .to_owned(),
                );
                false
            }
            Err(e) if is_race_error(e.code) => {
                item.verdict = SweepVerdict::Raced;
                item.outcome_note = Some(format!("raced: {}", e.message));
                false
            }
            Err(e) => {
                item.verdict = SweepVerdict::Error;
                item.error_code = Some(e.code.as_str());
                item.outcome_note = Some(e.message);
                true
            }
        }
    }

    /// Zero-push reconciliation of a remote branch confirmed absent on its
    /// remote: acquires an exclusive object lock, re-verifies remote URL and
    /// `ls-remote` live (failing into `Raced` if the branch reappeared), prunes
    /// any stale local tracking ref best-effort, and marks the object `cleaned`
    /// (preserving `needs_validation` on non-pending rows per Q1/Q2, or
    /// confirming a pending unverified close via `confirm_pending_close_tx`).
    fn reconcile_absent_remote_branch(
        &self,
        req: &SweepRequest<'_>,
        item: &mut StatusSweepItem,
        plan_fp: &str,
    ) -> bool {
        let Some(stored) = item.stored_locator.as_ref() else {
            item.verdict = SweepVerdict::Error;
            item.error_code = Some(ErrorCode::Unexpected.as_str());
            item.outcome_note = Some("missing locator for remote-branch reconciliation".to_owned());
            return true;
        };
        let common = PathBuf::from(stored.fields.get("repo").map_or("", String::as_str));
        let remote_name = stored.fields.get("remote").map_or("", String::as_str);
        let full_ref = stored.fields.get("ref").map_or("", String::as_str);
        let branch_name = full_ref.strip_prefix("refs/heads/").unwrap_or(full_ref);
        let url = stored.fields.get("url").map_or("", String::as_str);

        let _lock = match req
            .status
            .clean
            .locks
            .try_lock(LockName::Object(item.id), LockMode::Exclusive)
        {
            Ok(Some(g)) => g,
            Ok(None) => {
                item.verdict = SweepVerdict::Raced;
                item.outcome_note = Some("raced: object lock is busy".to_owned());
                return false;
            }
            Err(e) => {
                item.verdict = SweepVerdict::Error;
                item.error_code = Some(ErrorCode::Io.as_str());
                item.outcome_note = Some(format!("failed to lock {}: {e}", item.id));
                return true;
            }
        };

        let observed_revision = item.row.as_ref().map(|r| r.revision);
        if let Err(e) = remote::verify_remote_url(&common, remote_name, url, req.status.clean.git) {
            item.verdict = SweepVerdict::Raced;
            item.outcome_note = Some(format!("raced: {}", e.message));
            return false;
        }
        let probe = match remote::probe_remote(&common, remote_name, full_ref, req.status.clean.git)
        {
            Ok(p) => p,
            Err(e) => {
                item.verdict = SweepVerdict::Raced;
                item.outcome_note = Some(format!(
                    "raced: could not re-confirm remote branch absence ({})",
                    e.message
                ));
                return false;
            }
        };
        if probe.sha.is_some() || probe.target_symref.is_some() {
            item.verdict = SweepVerdict::Raced;
            item.outcome_note =
                Some("raced: remote branch reappeared before reconciliation (no push)".to_owned());
            return false;
        }

        // Best-effort local prune of stale tracking ref `refs/remotes/<remote>/<branch>`.
        let tracking = format!("refs/remotes/{remote_name}/{branch_name}");
        if let Ok(Some(stale_sha)) = branch::tip(&common, &tracking, req.status.clean.git) {
            let args = ["update-ref", "-d", &tracking, &stale_sha];
            let call = GitCall {
                cwd: &common,
                git_dir: None,
                config: &[],
                class: GitClass::Write,
                args: &args,
                stdin: None,
            };
            let _ = req.status.clean.git.run(&call);
        }

        let now = self.now();
        let write_res = store::write(self.store, |tx| {
            let cur = super::require_object(tx, item.id)?;
            if !cur.status.is_outstanding()
                || cur.status == Status::Keep
                || cur.status == Status::Cleaning
                || tx.claim(item.id)?.is_some()
                || observed_revision.is_some_and(|rev| cur.revision != rev)
            {
                return Err(BrotError::new(
                    ErrorCode::CleanClaimRefused,
                    format!(
                        "{} changed (status={}, rev={}) before reconciliation",
                        item.id, cur.status, cur.revision
                    ),
                ));
            }
            let actor = self.actor(tx, &req.status.context.caller, &now)?;
            let confirmed_pending_close = cur.needs_close_verification();
            if confirmed_pending_close {
                Self::confirm_pending_close_tx(
                    tx,
                    &cur,
                    "remote branch already absent; reconciled by sweep",
                    &now,
                )?;
            } else {
                let next_planes = crate::model::ObjectPlanes {
                    intent: crate::model::Intent::Ephemeral,
                    observed_state: crate::model::ObservedState::Absent,
                    observed_confidence: Some(crate::model::ObservedConfidence::Verified),
                    observed_fingerprint: cur.planes.observed_fingerprint.clone(),
                    observed_reason: Some(
                        "remote branch already absent; reconciled by sweep".to_owned(),
                    ),
                    observed_at: Some(now.clone()),
                    ledger_state: crate::model::LedgerState::Disposed,
                };
                tx.set_status(
                    item.id,
                    &StatusUpdate {
                        status: Status::Cleaned,
                        reason: "remote branch already absent; reconciled by sweep".to_owned(),
                        // Preserve `needs_validation` on non-pending rows (Q1 invariant).
                        needs_validation: cur.needs_validation,
                        checked_at: now.clone(),
                        now: now.clone(),
                        planes: next_planes,
                    },
                )?;
            }
            let mut detail = json!({
                "outcome": if confirmed_pending_close {
                    "reconciled-pending-close"
                } else {
                    "reconciled-remote-absent"
                },
                "via": "sweep",
                "caller": crate::clean::policy::audit_caller_label(req.status.context.caller.source),
                "plan_fingerprint": plan_fp,
            });
            if let Some(obo) =
                crate::clean::policy::on_behalf_of_hint(req.status.context.caller.source)
            {
                detail["on_behalf_of"] = json!(obo);
            }
            if cur.needs_validation {
                detail["auto_validated_proof"] = json!({
                    "proof_kind": "zero-deletion-reconcile",
                });
            }
            self.log(tx, &actor, Action::Reconcile, Some(item.id), &detail, &now)?;
            Ok(())
        });
        match write_res {
            Ok(()) => {
                item.verdict = SweepVerdict::Reconciled;
                item.restore_command = None;
                item.outcome_note = Some("reconciled (remote branch already absent)".to_owned());
                false
            }
            Err(e) if is_race_error(e.code) => {
                item.verdict = SweepVerdict::Raced;
                item.outcome_note = Some(format!("raced: {}", e.message));
                false
            }
            Err(e) => {
                item.verdict = SweepVerdict::Error;
                item.error_code = Some(e.code.as_str());
                item.outcome_note = Some(e.message);
                true
            }
        }
    }

    /// Execute one reversible cleanup item through `self.object_clean` with
    /// ZERO overrides and `force: false` / `force_agent: false`.
    /// Returns `true` when a hard execution error occurred (for `--fail-fast`).
    fn execute_clean_item(
        &self,
        req: &SweepRequest<'_>,
        item: &mut StatusSweepItem,
        forced_mode: Option<DeleteMode>,
        plan_fp: &str,
        approved_target: Option<&crate::clean::policy::CanonicalTarget>,
    ) -> bool {
        let mut sweep_config = req.status.config.clone();
        // Clamp every configured `Hard` delete mode to its reversible equivalent
        // so `brot sweep` NEVER performs an irreversible hard delete even if
        // `[delete]` or `[delete.mode-by-type]` sets `hard` (P36 Q1/Q2).
        if sweep_config.delete.mode == DeleteMode::Hard {
            sweep_config.delete.mode = DeleteMode::Quarantine;
        }
        for (type_key, mode) in &mut sweep_config.delete.mode_by_type {
            if *mode == DeleteMode::Hard {
                *mode = match type_key.as_str() {
                    "worktree" => DeleteMode::Archive,
                    "branch" | "remote-branch" => DeleteMode::BackupRef,
                    _ => DeleteMode::Quarantine,
                };
            }
        }
        // Policy consent was already verified at the sweep boundary (`from_sweep:
        // true` suppresses Stage 9 prompting inside `object_clean` while keeping
        // the real `sweep_config.clean.policy` intact for `action_log.detail`).
        let confirm = |_: &str| Ok(true);
        let clean_req = CleanRequest {
            ids: &[item.id],
            mode: forced_mode,
            dry_run: false,
            force: false,
            force_agent: false,
            overrides: &[],
            reason: None,
            yes: true,
            expect_plan: None,
            fail_fast: true,
            no_input: true,
            stdin_tty: req.status.context.stdin_tty,
            config: &sweep_config,
            confirm: &confirm,
            forge: req.status.forge,
            liveness: req.status.liveness,
            caller_cwd: req.status.cwd,
            from_sweep: true,
            sweep_plan_fingerprint: Some(plan_fp),
            expected_sweep_target: approved_target,
            human_tty_session_target: req.status.context.is_human_tty_session_target(),
        };
        match self.object_clean(&req.status.context.caller, &clean_req, req.status.clean) {
            Ok(report) => {
                if let Some(res) = report.objects.into_iter().next() {
                    if let Some(err) = res.error {
                        return classify_exec_failure(item, err);
                    }
                    if res.outcome == crate::clean::CleanOutcomeKind::AlreadyGone.as_str() {
                        item.verdict = SweepVerdict::Reconciled;
                        item.restore_command = None;
                        item.outcome_note = Some("reconciled (already gone)".to_owned());
                        return false;
                    }
                    item.verdict = SweepVerdict::Swept;
                    if let Some(p) = res.plan {
                        if let Some(rc) = p.restore_command {
                            item.restore_command = Some(rc);
                        }
                        if item.mode.is_none() {
                            item.mode = DeleteMode::parse(&p.mode);
                        }
                    }
                    let mode_s = item.mode.map_or("reversible", DeleteMode::as_str);
                    item.outcome_note = Some(format!("{} ({mode_s})", res.outcome));
                    false
                } else {
                    item.verdict = SweepVerdict::Error;
                    item.error_code = Some(ErrorCode::Unexpected.as_str());
                    item.outcome_note = Some("object_clean returned no result".to_owned());
                    true
                }
            }
            Err(e) => classify_exec_failure(item, e),
        }
    }
}

fn classify_exec_failure(item: &mut StatusSweepItem, err: BrotError) -> bool {
    if is_race_error(err.code) {
        item.verdict = SweepVerdict::Raced;
        if err.code == ErrorCode::TargetChanged {
            item.error_code = Some(err.code.as_str());
        }
        item.outcome_note = Some(format!("raced ({}): {}", err.code, err.message));
        false
    } else {
        item.verdict = SweepVerdict::Error;
        item.error_code = Some(err.code.as_str());
        item.outcome_note = Some(format!("{}: {}", err.code, err.message));
        true
    }
}

fn is_race_error(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::TargetChanged
            | ErrorCode::StaleStatus
            | ErrorCode::CleanClaimRefused
            | ErrorCode::TypeCheckRefused
            | ErrorCode::SanityRefused
            | ErrorCode::NotCleanable
            | ErrorCode::TargetMoved
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal per-type check helper threads shared status/sweep state"
)]
fn verify_git_eol_proof(
    row: &ObjectRow,
    common: &Path,
    full_ref: &str,
    tc_proof: Option<EndOfLifeProof>,
    has_pr_open: bool,
    has_unmerged: bool,
    req: &StatusRequest<'_>,
    cache: &ProbeCache<'_>,
    checks: &mut Vec<CheckOutcome>,
    proof_out: &mut Option<EndOfLifeProof>,
    pr_url_out: &mut Option<String>,
    legacy_missing_creation_sha: &mut bool,
) {
    if has_pr_open || has_unmerged {
        return;
    }
    match tc_proof {
        Some(
            ref p @ EndOfLifeProof::MergedPr {
                number,
                ref url,
                exact_sha_match,
                ..
            },
        ) => {
            *pr_url_out = Some(url.clone());
            checks.push(CheckOutcome::pass("K201", "no open PR"));
            if exact_sha_match {
                checks.push(CheckOutcome::pass(
                    "K202",
                    format!("merged via PR #{number} ({url})"),
                ));
                checks.push(CheckOutcome::pass(
                    "K104",
                    format!("merged via PR #{number}"),
                ));
            } else {
                for code in ["K202", "K104"] {
                    checks.push(CheckOutcome::block(
                        code,
                        format!("local tip precedes the head of merged PR #{number} ({url}). Review with object clean --dry-run"),
                        "BROT504:unmerged",
                        vec![url.clone()],
                    ));
                }
                return;
            }
            *proof_out = Some(p.clone());
        }
        Some(EndOfLifeProof::LocalAncestor { base, tip_sha }) => {
            // Q2 local-only merge rule:
            // 1. If a GitHub remote exists, MUST confirm zero open PRs (fail closed to
            //    `unknown` when offline / gh fails).
            let branch_name = full_ref.strip_prefix("refs/heads/").unwrap_or(full_ref);
            let slug = match branch::github_slug_for_ref(common, full_ref, cache) {
                Ok(s) => s,
                Err(e) => {
                    checks.push(CheckOutcome::unknown(
                        "K201",
                        format!("could not inspect git remotes: {}", e.message),
                        Vec::new(),
                    ));
                    return;
                }
            };
            if let Some(slug) = slug {
                if req.offline || req.config.clean.check_pr_merge == CheckPrMerge::Never {
                    checks.push(CheckOutcome::unknown(
                        "K201",
                        "offline or check-pr-merge=never on GitHub repo: cannot verify no open PR",
                        Vec::new(),
                    ));
                    return;
                }
                match cache.prs_for_branch(&slug, branch_name) {
                    Ok(prs) => {
                        let same_repo: Vec<BranchPrInfo> =
                            prs.into_iter().filter(|p| p.is_same_repo(&slug)).collect();
                        if let Some(open_pr) = same_repo.iter().find(|p| p.state == PrState::Open) {
                            checks.push(CheckOutcome::block(
                                "K201",
                                format!("open PR #{} ({})", open_pr.number, open_pr.url),
                                "BROT504:pr-open",
                                vec![open_pr.url.clone()],
                            ));
                            return;
                        }
                        checks.push(CheckOutcome::pass("K201", "no open PR"));
                        // If an exact merged PR also exists, upgrade proof to MergedPr!
                        if let Some(m) = same_repo.iter().find(|p| {
                            p.state == PrState::Merged
                                && p.head_ref_oid.eq_ignore_ascii_case(&tip_sha)
                        }) {
                            *pr_url_out = Some(m.url.clone());
                            checks.push(CheckOutcome::pass(
                                "K202",
                                format!("merged via PR #{} ({})", m.number, m.url),
                            ));
                            checks.push(CheckOutcome::pass(
                                "K104",
                                format!("merged into {base} and PR #{}", m.number),
                            ));
                            *proof_out = Some(EndOfLifeProof::MergedPr {
                                number: m.number,
                                url: m.url.clone(),
                                head_ref_oid: m.head_ref_oid.clone(),
                                tip_sha,
                                exact_sha_match: true,
                            });
                            return;
                        }
                    }
                    Err(f) => {
                        let msg = if f.is_rate_limited() {
                            "rate-limited".to_owned()
                        } else {
                            f.message().to_owned()
                        };
                        checks.push(CheckOutcome::unknown("K201", msg, Vec::new()));
                        return;
                    }
                }
            }
            // 2. Local-only merge qualifies ONLY when `tip != creation_sha` (both
            //    hook-captured and validated freshly created branches with
            //    `tip == creation_sha`, as well as legacy branches without
            //    `creation_sha`, fail safe to review in `status`/`sweep`).
            match row.provenance.creation_sha.as_deref() {
                Some(created) if !created.is_empty() && created != tip_sha.as_str() => {
                    checks.push(CheckOutcome::pass(
                        "K104",
                        format!("locally merged into {base} (tip != creation_sha)"),
                    ));
                    *proof_out = Some(EndOfLifeProof::LocalAncestor { base, tip_sha });
                }
                Some(_) => {
                    checks.push(CheckOutcome::block(
                        "K104",
                        format!(
                            "branch tip {} has not advanced past creation_sha",
                            short_sha(&tip_sha)
                        ),
                        "BROT504:unmerged",
                        vec![tip_sha],
                    ));
                }
                None => {
                    // Legacy branch without creation_sha fails safe to review in sweep!
                    *legacy_missing_creation_sha = true;
                    checks.push(CheckOutcome::block(
                        "K104",
                        format!(
                            "merged into {base}, but no creation_sha recorded (legacy branch fails safe to review)"
                        ),
                        "BROT504:unmerged",
                        vec![tip_sha],
                    ));
                }
            }
        }
        Some(other) => {
            *proof_out = Some(other);
        }
        None => {}
    }
}

fn evaluate_disposal_authority(
    row: &ObjectRow,
    owners: &BTreeSet<SessionId>,
    plan: &ScopePlan,
    context: &ResolvedContext,
) -> CheckOutcome {
    if context.caller.source == Source::Unattributed {
        return CheckOutcome::block(
            "K401",
            "unattributed caller (report-only; no disposal authority)",
            "BROT402",
            Vec::new(),
        );
    }
    match &plan.resolved {
        ResolvedScope::Session {
            view_only: true, ..
        } => CheckOutcome::block(
            "K401",
            "view-only '--session' scope for agent",
            "BROT402",
            Vec::new(),
        ),
        ResolvedScope::Session {
            human_tty_target: true,
            ..
        } => {
            let other_live: Vec<String> = owners
                .iter()
                .filter(|s| {
                    !plan.human_target_continuations.contains(s)
                        && plan
                            .effective_liveness
                            .get(s)
                            .copied()
                            .unwrap_or(Liveness::Active)
                            == Liveness::Active
                })
                .map(ToString::to_string)
                .collect();
            if other_live.is_empty() {
                CheckOutcome::pass("K401", "targeted session at human TTY")
            } else {
                CheckOutcome::block(
                    "K401",
                    format!("co-owned by live session {}", other_live.join(", ")),
                    "BROT402",
                    other_live,
                )
            }
        }
        ResolvedScope::Session {
            view_only: false, ..
        } => {
            if let Some(rule) = plan.inferred_only.get(&row.id) {
                return CheckOutcome::block(
                    "K401",
                    format!("linked only via inferred session rule '{rule}' (not auto-swept)"),
                    "BROT402",
                    Vec::new(),
                );
            }
            if let Some((sweepable, own_cont)) = &plan.agent_authority {
                if !owners.iter().any(|s| sweepable.contains(s)) {
                    let live_subs: Vec<String> = owners
                        .iter()
                        .filter(|s| {
                            plan.effective_liveness
                                .get(s)
                                .copied()
                                .unwrap_or(Liveness::Active)
                                == Liveness::Active
                        })
                        .map(ToString::to_string)
                        .collect();
                    let detail = if !live_subs.is_empty() {
                        format!("owned by live session/subagent {}", live_subs.join(", "))
                    } else {
                        "outside agent's verified disposal authority".to_owned()
                    };
                    return CheckOutcome::block("K401", detail, "BROT402", live_subs);
                }
                let live_co: Vec<String> = owners
                    .iter()
                    .filter(|s| {
                        !own_cont.contains(s)
                            && plan
                                .effective_liveness
                                .get(s)
                                .copied()
                                .unwrap_or(Liveness::Active)
                                == Liveness::Active
                    })
                    .map(ToString::to_string)
                    .collect();
                if !live_co.is_empty() {
                    return CheckOutcome::block(
                        "K401",
                        format!("co-owned by active session {}", live_co.join(", ")),
                        "BROT402",
                        live_co,
                    );
                }
                return CheckOutcome::pass("K401", "within agent disposal authority");
            }
            CheckOutcome::block("K401", "no owning session authority", "BROT402", Vec::new())
        }
        ResolvedScope::Repo { .. } | ResolvedScope::All => {
            if let Some((sweepable, own_cont)) = &plan.agent_authority {
                if super::scope::has_agent_authority(
                    row.id,
                    owners,
                    sweepable,
                    own_cont,
                    &plan.inferred_only,
                    &plan.effective_liveness,
                ) {
                    CheckOutcome::pass("K401", "within agent disposal authority")
                } else {
                    CheckOutcome::block(
                        "K401",
                        "owned outside agent's own session",
                        "BROT402",
                        Vec::new(),
                    )
                }
            } else if plan.caller_source == Source::Human {
                // Human TTY repo / --all scope: sweeps ALL "no live owner" objects.
                let live_owners: Vec<String> = owners
                    .iter()
                    .filter(|s| {
                        plan.effective_liveness
                            .get(s)
                            .copied()
                            .unwrap_or(Liveness::Active)
                            == Liveness::Active
                    })
                    .map(ToString::to_string)
                    .collect();
                if live_owners.is_empty() {
                    let why = if owners.is_empty() {
                        "unowned / orphaned"
                    } else {
                        "no live owning session (ended / presumed-dead)"
                    };
                    CheckOutcome::pass("K401", why)
                } else {
                    CheckOutcome::block(
                        "K401",
                        format!("owned by active session {}", live_owners.join(", ")),
                        "BROT402",
                        live_owners,
                    )
                }
            } else {
                CheckOutcome::block(
                    "K401",
                    "outside caller's disposal authority",
                    "BROT402",
                    Vec::new(),
                )
            }
        }
        ResolvedScope::UnregisteredSession => {
            CheckOutcome::block("K401", "session not registered", "BROT402", Vec::new())
        }
    }
}

fn classify_item(
    checks: &[CheckOutcome],
    display_type: &str,
    row_status: Status,
    view_only: bool,
    legacy_missing_creation_sha: bool,
) -> (StatusBucket, Option<DecidingCheck>) {
    let pick = |c: &CheckOutcome| {
        Some(DecidingCheck {
            code: c.code,
            id: c.id,
            state: c.state,
            detail: c.detail.clone(),
        })
    };

    // 1. Quarantined vs Pinned (`K404` block).
    if let Some(c) = checks
        .iter()
        .find(|c| c.code == "K404" && c.state == CheckState::Block)
    {
        if row_status == Status::Quarantined {
            return (StatusBucket::Quarantined, pick(c));
        }
        return (StatusBucket::Pinned, pick(c));
    }

    // 2. Other sessions (`K401` block when NOT a view-only caller).
    if !view_only
        && let Some(c) = checks
            .iter()
            .find(|c| c.code == "K401" && c.state == CheckState::Block)
    {
        return (StatusBucket::OtherSessions, pick(c));
    }

    // 3. Data at risk (dirty trees, ignored files, nested repos, symlinks, deny/cwd, locked/op, remote URL drift).
    const DATA_AT_RISK: &[&str] = &[
        "K305", "K304", "K301", "K302", "K303", "K101", "K102", "K108",
    ];
    for code in DATA_AT_RISK {
        if let Some(c) = checks
            .iter()
            .find(|c| c.code == *code && c.state == CheckState::Block)
        {
            return (StatusBucket::DataAtRisk, pick(c));
        }
    }

    // 4. Hard-stop protected/default/reused branch guards (`Blocked` — outranks NotFinished).
    for code in ["K106", "K107", "K206", "K205"] {
        if let Some(c) = checks
            .iter()
            .find(|c| c.code == code && c.state == CheckState::Block)
        {
            return (StatusBucket::Blocked, pick(c));
        }
    }

    // 5. Not finished (open PRs, stacked open PRs, unmerged/unpushed branches).
    for code in ["K201", "K203", "K204", "K202"] {
        if let Some(c) = checks
            .iter()
            .find(|c| c.code == code && c.state == CheckState::Block)
        {
            return (StatusBucket::NotFinished, pick(c));
        }
    }
    if !legacy_missing_creation_sha
        && let Some(c) = checks
            .iter()
            .find(|c| c.code == "K104" && c.state == CheckState::Block)
    {
        return (StatusBucket::NotFinished, pick(c));
    }

    // 6. Unknown (fail-closed: offline, rate-limited, reporting budget exceeded, tool/read failure).
    if let Some(c) = checks.iter().find(|c| c.state == CheckState::Unknown) {
        return (StatusBucket::Unknown, pick(c));
    }

    // 7. Blocked (open blockers, checked-out branch, remote opt-out, view-only K401, or cloud/custom external check).
    for code in ["K403", "K103", "K405", "K401"] {
        if let Some(c) = checks
            .iter()
            .find(|c| c.code == code && c.state == CheckState::Block)
        {
            return (StatusBucket::Blocked, pick(c));
        }
    }
    if matches!(display_type, "cloud" | "custom")
        && let Some(c) = checks
            .iter()
            .find(|c| c.code == "K306" && c.state == CheckState::Skip)
    {
        return (StatusBucket::Blocked, pick(c));
    }

    // 8. Needs review (legacy locally-merged branch missing creation_sha, detached HEAD, or K402 validation).
    if legacy_missing_creation_sha
        && let Some(c) = checks
            .iter()
            .find(|c| c.code == "K104" && c.state == CheckState::Block)
    {
        return (StatusBucket::NeedsReview, pick(c));
    }
    for code in ["K105", "K402"] {
        if let Some(c) = checks
            .iter()
            .find(|c| c.code == code && c.state == CheckState::Block)
        {
            return (StatusBucket::NeedsReview, pick(c));
        }
    }

    // 9. Ready to sweep / reconcile! Pick the most informative positive check.
    for code in ["K202", "K203", "K104", "K306", "K402"] {
        if let Some(c) = checks
            .iter()
            .find(|c| c.code == code && c.state == CheckState::Pass)
        {
            return (StatusBucket::Ready, pick(c));
        }
    }
    (StatusBucket::Ready, checks.first().and_then(pick))
}

enum ConsentPlan {
    Proceed { per_item_prompt: bool },
    Declined,
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal per-type check helper threads shared status/sweep state"
)]
fn enforce_sweep_consent(
    policy: CleanPolicy,
    source: Source,
    stdin_tty: bool,
    no_input: bool,
    yes: bool,
    plan_bound: bool,
    plan_fingerprint: &str,
    is_all_human: bool,
    ready_count: usize,
    items: &[StatusSweepItem],
    confirm: &dyn Fn(&str) -> Result<bool, BrotError>,
) -> Result<ConsentPlan, BrotError> {
    // Human `--all` sweep ALWAYS requires explicit TTY confirmation unless `-y`.
    if is_all_human && !yes {
        if !stdin_tty || no_input {
            return Err(BrotError::new(
                ErrorCode::ConsentUnavailable,
                format!(
                    "'brot sweep --all' affects multiple repositories ({ready_count} ready item(s)) and requires confirmation"
                ),
            )
            .with_hint("run interactively at a TTY or pass --yes"));
        }
        let q = format!("Sweep {ready_count} safe item(s) across ALL repositories? [y/N]");
        return if confirm(&q)? {
            Ok(ConsentPlan::Proceed {
                per_item_prompt: policy == CleanPolicy::ConfirmEach,
            })
        } else {
            Ok(ConsentPlan::Declined)
        };
    }

    let decision = crate::clean::policy::evaluate_sweep_policy(
        crate::clean::policy::PolicyContext {
            policy,
            source,
            risk: crate::clean::RiskClass::Low,
            batch: ready_count > 1,
            yes,
            no_input,
            stdin_tty,
            plan_bound,
        },
        ready_count,
        plan_fingerprint,
    );
    match decision {
        crate::clean::policy::PolicyDecision::Proceed => Ok(ConsentPlan::Proceed {
            per_item_prompt: false,
        }),
        crate::clean::policy::PolicyDecision::PromptObject => Ok(ConsentPlan::Proceed {
            per_item_prompt: true,
        }),
        crate::clean::policy::PolicyDecision::PromptBatch => {
            let summary = compact_batch_prompt(ready_count, items);
            if confirm(&summary)? {
                Ok(ConsentPlan::Proceed {
                    per_item_prompt: false,
                })
            } else {
                Ok(ConsentPlan::Declined)
            }
        }
        crate::clean::policy::PolicyDecision::Refuse(err) => Err(err),
    }
}

fn compact_batch_prompt(ready_count: usize, items: &[StatusSweepItem]) -> String {
    let mut lines = vec![format!("Sweep {ready_count} safe item(s):")];
    for item in items
        .iter()
        .filter(|i| i.bucket == StatusBucket::Ready)
        .take(10)
    {
        let act = match item.planned_action {
            PlannedAction::Reconcile => "reconcile".to_owned(),
            PlannedAction::Clean => format!(
                "clean ({})",
                item.mode.map_or("reversible", DeleteMode::as_str)
            ),
            PlannedAction::Skip => "skip".to_owned(),
        };
        lines.push(format!(
            "  {}  {}  {}  [{act}]",
            item.id, item.type_key, item.locator
        ));
    }
    if ready_count > 10 {
        lines.push(format!("  … and {} more", ready_count - 10));
    }
    let ready_wt_paths: BTreeSet<PathBuf> = items
        .iter()
        .filter(|i| i.bucket == StatusBucket::Ready && i.type_key == "worktree")
        .filter_map(|i| i.worktree_path.as_ref().map(|p| normalize(p)))
        .collect();
    let dependent_branches: Vec<&StatusSweepItem> = items
        .iter()
        .filter(|i| {
            i.type_key == "branch"
                && !i.is_remote_branch
                && i.bucket != StatusBucket::Ready
                && i.checked_out_in
                    .as_ref()
                    .is_some_and(|p| ready_wt_paths.contains(&normalize(p)))
        })
        .collect();
    if !dependent_branches.is_empty() {
        let names: Vec<String> = dependent_branches
            .iter()
            .take(5)
            .map(|b| format!("{} ({})", b.id, b.locator))
            .collect();
        lines.push(format!(
            "  Note: removing worktree(s) will re-evaluate checked-out branch(es) live and prompt if eligible: {}",
            names.join(", ")
        ));
    }
    lines.push("Proceed? [y/N]".to_owned());
    lines.join("\n")
}

fn prompt_one(
    item: &StatusSweepItem,
    confirm: &dyn Fn(&str) -> Result<bool, BrotError>,
) -> Result<bool, BrotError> {
    let act = match item.planned_action {
        PlannedAction::Reconcile => "reconcile".to_owned(),
        PlannedAction::Clean => format!(
            "clean ({})",
            item.mode.map_or("reversible", DeleteMode::as_str)
        ),
        PlannedAction::Skip => "skip".to_owned(),
    };
    confirm(&format!(
        "{} ({} {}) — {act}? [y/N]",
        item.id, item.type_key, item.locator
    ))
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal per-type check helper threads shared status/sweep state"
)]
fn build_report(
    command: &'static str,
    req: &StatusRequest<'_>,
    dry_run: bool,
    fetched_repos: Vec<String>,
    scope: ScopeDiagnostic,
    items: Vec<StatusSweepItem>,
    rate_limited: bool,
    budget_exceeded: bool,
    plan_fingerprint: Option<String>,
    exit_error: Option<BrotError>,
) -> StatusSweepReport {
    let mut summary = StatusSweepSummary {
        evaluated: items.len(),
        ..StatusSweepSummary::default()
    };
    let mut suggest_fetch = false;
    for item in &items {
        if item.stale_tracking_hint && !req.offline {
            suggest_fetch = true;
        }
        match item.verdict {
            SweepVerdict::Reconciled => summary.reconciled += 1,
            SweepVerdict::Swept => summary.swept += 1,
            SweepVerdict::Raced => summary.raced += 1,
            SweepVerdict::Error => summary.errors += 1,
            SweepVerdict::Ready => summary.ready += 1,
            SweepVerdict::Skipped => {}
        }
        if matches!(item.verdict, SweepVerdict::Skipped | SweepVerdict::Ready) {
            match item.bucket {
                StatusBucket::Ready => {}
                StatusBucket::DataAtRisk => summary.data_at_risk += 1,
                StatusBucket::NotFinished => summary.not_finished += 1,
                StatusBucket::NeedsReview => summary.needs_review += 1,
                StatusBucket::Blocked => summary.blocked += 1,
                StatusBucket::OtherSessions => summary.other_sessions += 1,
                StatusBucket::Unknown => summary.unknown += 1,
                StatusBucket::Pinned => summary.pinned += 1,
                StatusBucket::Quarantined => summary.quarantined += 1,
            }
        }
    }

    let next_action = compute_next_action(
        command,
        dry_run,
        &scope,
        &summary,
        &items,
        suggest_fetch,
        exit_error.as_ref(),
    );

    StatusSweepReport {
        command,
        registered: true,
        scope,
        policy: req.config.clean.policy,
        plan_fingerprint,
        dry_run,
        offline: req.offline,
        local_only: req.local_only,
        fetched_repos,
        rate_limited,
        budget_exceeded,
        suggest_fetch: command == "status" && suggest_fetch,
        summary,
        items,
        possibly_yours: Vec::new(),
        possibly_yours_incomplete: Vec::new(),
        next_action,
        details: req.details,
        explain: req.explain,
        exit_error,
    }
}

fn compute_next_action(
    command: &'static str,
    dry_run: bool,
    scope: &ScopeDiagnostic,
    summary: &StatusSweepSummary,
    items: &[StatusSweepItem],
    suggest_fetch: bool,
    exit_error: Option<&BrotError>,
) -> Option<String> {
    if let Some(err) = exit_error {
        return err.hint.clone().or_else(|| Some(err.message.clone()));
    }
    if (command == "status" || dry_run) && summary.ready > 0 && !scope.view_only {
        return Some(format!(
            "run 'brot sweep' to clean {} ready item(s)",
            summary.ready
        ));
    }
    if summary.needs_review > 0 {
        let ids: Vec<String> = items
            .iter()
            .filter(|i| {
                i.bucket == StatusBucket::NeedsReview
                    && i.verdict == SweepVerdict::Skipped
                    && i.needs_validation
            })
            .take(5)
            .map(|i| i.id.to_string())
            .collect();
        if !ids.is_empty() {
            return Some(format!(
                "review and validate: brot object validate {}",
                ids.join(" ")
            ));
        }
    }
    if suggest_fetch && command == "status" {
        return Some(
            "run 'brot sweep --fetch' to refresh refs/remotes/* before re-checking unmerged branches"
                .to_owned(),
        );
    }
    if summary.evaluated == 0 {
        return Some("0 outstanding objects in scope".to_owned());
    }
    None
}

fn unregistered_sweep_report(req: &SweepRequest<'_>, scope: ScopeDiagnostic) -> StatusSweepReport {
    let plan_fp = crate::clean::policy::compute_plan_fingerprint(
        &crate::clean::policy::PlanFingerprintInput {
            command: "sweep",
            effective_policy: req.status.config.clean.policy,
            overrides: &[],
            targets: Vec::new(),
        },
        req.status.clean.digest,
    );
    let drift_err = req
        .expect_plan
        .and_then(|expected| crate::clean::policy::verify_expected_plan(expected, &plan_fp).err());
    StatusSweepReport {
        command: "sweep",
        registered: false,
        scope,
        policy: req.status.config.clean.policy,
        plan_fingerprint: Some(plan_fp),
        dry_run: req.dry_run,
        offline: req.status.offline,
        local_only: req.status.local_only,
        fetched_repos: Vec::new(),
        rate_limited: false,
        budget_exceeded: false,
        suggest_fetch: false,
        summary: StatusSweepSummary::default(),
        items: Vec::new(),
        possibly_yours: Vec::new(),
        possibly_yours_incomplete: Vec::new(),
        next_action: Some("session not registered (0 evaluated)".to_owned()),
        details: req.status.details,
        explain: req.status.explain,
        exit_error: drift_err,
    }
}

fn collect_scope_repos(plan: &ScopePlan) -> Vec<PathBuf> {
    let mut repos = BTreeSet::new();
    if let ResolvedScope::Repo { common_dir, .. } = &plan.resolved {
        repos.insert(common_dir.clone());
    }
    for row in &plan.candidates {
        if let Some(dir) = &row.provenance.repo_common_dir {
            repos.insert(PathBuf::from(dir));
        } else if let Ok(loc) = Locator::from_stored(
            match row.type_key.as_str() {
                "worktree" => "worktree",
                "branch" => "branch",
                _ => continue,
            },
            row.subtype.clone(),
            &row.locator_key,
            &row.locator_json,
        ) && let Some(dir) = loc.fields.get("repo")
        {
            repos.insert(PathBuf::from(dir));
        }
    }
    repos.into_iter().collect()
}

fn repo_origin_github_slug(common_dir: &Path, git: &dyn GitRunPort) -> Option<String> {
    let call = GitCall {
        cwd: common_dir,
        git_dir: None,
        config: &[],
        args: &["remote", "get-url", "--", "origin"],
        stdin: None,
        class: crate::ports::GitClass::Read,
    };
    let out = git.run(&call).ok()?;
    if !out.success() {
        return None;
    }
    let url = String::from_utf8(out.stdout).ok()?;
    parse_github_slug(url.trim())
}

fn repo_worktree_roots(common_dir: &Path, git: &dyn GitRunPort) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(list) = worktree_checks::list_worktrees(git, common_dir) {
        for l in list {
            if !l.bare && !l.path.is_empty() {
                roots.push(normalize(Path::new(&l.path)));
            }
        }
    }
    if let Some(parent) = common_dir.parent()
        && common_dir.file_name().is_some_and(|n| n == ".git")
    {
        let p = normalize(parent);
        if !roots.contains(&p) {
            roots.push(p);
        }
    }
    roots
}

fn same_path(a: &Path, b: &Path, fs: &dyn crate::ports::FsPort) -> bool {
    let na = normalize(a);
    let nb = normalize(b);
    if na == nb {
        return true;
    }
    match (fs.realpath(&na), fs.realpath(&nb)) {
        (Ok(ra), Ok(rb)) => ra == rb,
        _ => false,
    }
}

fn object_matches_repo(
    row: &ObjectRow,
    common_dir: &Path,
    repo_slug: Option<&str>,
    worktree_roots: &[PathBuf],
    fs: &dyn crate::ports::FsPort,
) -> bool {
    // 1. Explicit stored repo_common_dir (migration 14).
    if let Some(stored_repo) = &row.provenance.repo_common_dir {
        return same_path(Path::new(stored_repo), common_dir, fs);
    }
    // 2. Legacy derivation from locator fields.
    let Ok(map) =
        serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&row.locator_json)
    else {
        return false;
    };
    if let Some(repo) = map.get("repo").and_then(serde_json::Value::as_str) {
        return same_path(Path::new(repo), common_dir, fs);
    }
    if row.type_key == "pr"
        && let Some(url) = map.get("url").and_then(serde_json::Value::as_str)
        && let Some(want_slug) = repo_slug
        && let Some(pr_slug) = super::github_pr_slug(url)
    {
        return pr_slug.eq_ignore_ascii_case(want_slug);
    }
    if matches!(row.type_key.as_str(), "file" | "directory")
        && let Some(p) = map.get("path").and_then(serde_json::Value::as_str)
    {
        let norm_p = normalize(Path::new(p));
        let real_p = fs.realpath(&norm_p).ok();
        return worktree_roots.iter().any(|root| {
            norm_p.starts_with(root)
                || real_p
                    .as_deref()
                    .is_some_and(|rp| fs.realpath(root).ok().is_some_and(|rr| rp.starts_with(&rr)))
        });
    }
    false
}

fn object_path_under_dir(
    row: &ObjectRow,
    dir_norm: &Path,
    dir_real: Option<&Path>,
    fs: &dyn crate::ports::FsPort,
) -> bool {
    if !matches!(row.type_key.as_str(), "file" | "directory" | "worktree") {
        return false;
    }
    let Ok(map) =
        serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&row.locator_json)
    else {
        return false;
    };
    let Some(p) = map.get("path").and_then(serde_json::Value::as_str) else {
        return false;
    };
    let norm_p = normalize(Path::new(p));
    if norm_p.starts_with(dir_norm) {
        return true;
    }
    if let (Some(dr), Ok(rp)) = (dir_real, fs.realpath(&norm_p)) {
        return rp.starts_with(dr);
    }
    false
}

fn short_sha(sha: &str) -> &str {
    sha.get(..10).unwrap_or(sha)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_item_orders_buckets_fail_closed() {
        let checks = vec![
            CheckOutcome::pass("K404", "cleanable"),
            CheckOutcome::block("K402", "needs validation", "BROT503", Vec::new()),
            CheckOutcome::unknown("K201", "offline", Vec::new()),
        ];
        let (b, dc) = classify_item(&checks, "branch", Status::Active, false, false);
        assert_eq!(b, StatusBucket::Unknown);
        assert_eq!(dc.unwrap().code, "K201");

        let checks = vec![
            CheckOutcome::pass("K404", "cleanable"),
            CheckOutcome::block("K301", ".env stateful", "BROT506", Vec::new()),
            CheckOutcome::unknown("K201", "offline", Vec::new()),
        ];
        let (b, dc) = classify_item(&checks, "worktree", Status::Active, false, false);
        assert_eq!(b, StatusBucket::DataAtRisk);
        assert_eq!(dc.unwrap().code, "K301");

        // Quarantined vs Keep (Pinned)
        let k404 = vec![CheckOutcome::block(
            "K404",
            "object is already quarantined",
            "BROT503",
            Vec::new(),
        )];
        let (b, _) = classify_item(&k404, "worktree", Status::Quarantined, false, false);
        assert_eq!(b, StatusBucket::Quarantined);
        let (b, _) = classify_item(&k404, "worktree", Status::Keep, false, false);
        assert_eq!(b, StatusBucket::Pinned);

        // Open PR / unmerged -> NotFinished; legacy missing creation_sha -> NeedsReview
        let open_pr = vec![
            CheckOutcome::pass("K404", "cleanable"),
            CheckOutcome::block("K201", "open PR #1", "BROT504:pr-open", Vec::new()),
        ];
        let (b, _) = classify_item(&open_pr, "branch", Status::Active, false, false);
        assert_eq!(b, StatusBucket::NotFinished);

        let legacy_k104 = vec![
            CheckOutcome::pass("K404", "cleanable"),
            CheckOutcome::block(
                "K104",
                "merged into main, but no creation_sha recorded",
                "BROT504:unmerged",
                Vec::new(),
            ),
        ];
        let (b, _) = classify_item(&legacy_k104, "branch", Status::Active, false, true);
        assert_eq!(b, StatusBucket::NeedsReview);

        // Default branch K106 -> Blocked (even if K104 also blocks)
        let default_br = vec![
            CheckOutcome::pass("K404", "cleanable"),
            CheckOutcome::block(
                "K106",
                "default branch",
                "BROT504:default-branch",
                Vec::new(),
            ),
            CheckOutcome::block("K104", "not merged", "BROT504:unmerged", Vec::new()),
        ];
        let (b, dc) = classify_item(&default_br, "branch", Status::Active, false, false);
        assert_eq!(b, StatusBucket::Blocked);
        assert_eq!(dc.unwrap().code, "K106");

        // Other session K401 -> OtherSessions (non-view-only) vs Blocked (view-only)
        let other = vec![
            CheckOutcome::pass("K404", "cleanable"),
            CheckOutcome::block(
                "K401",
                "owned by active session ses_2",
                "BROT402",
                Vec::new(),
            ),
        ];
        let (b, _) = classify_item(&other, "worktree", Status::Active, false, false);
        assert_eq!(b, StatusBucket::OtherSessions);
        let (b, _) = classify_item(&other, "worktree", Status::Active, true, false);
        assert_eq!(b, StatusBucket::Blocked);
    }

    #[test]
    fn probe_cache_batches_repo_prs_coalesces_inflight_and_enforces_budget() {
        use crate::fakes::{FakeForge, FakeForgeEffects, FakeGitRun};
        use crate::ports::{RepoPrBatch, RepoPrEntry};

        let forge_effects = FakeForgeEffects::new();
        forge_effects.repo_prs_batch(
            "o/r",
            RepoPrBatch {
                prs: vec![
                    RepoPrEntry {
                        pr: BranchPrInfo {
                            number: 10,
                            url: "https://github.com/o/r/pull/10".to_owned(),
                            state: PrState::Merged,
                            head_ref_oid: "a".repeat(40),
                            merged_at: Some("2026-12-19T10:00:00Z".to_owned()),
                            is_cross_repository: Some(false),
                            head_repo_owner: Some("o".to_owned()),
                        },
                        head_ref_name: "feat/one".to_owned(),
                        base_ref_name: "main".to_owned(),
                    },
                    RepoPrEntry {
                        pr: BranchPrInfo {
                            number: 11,
                            url: "https://github.com/o/r/pull/11".to_owned(),
                            state: PrState::Open,
                            head_ref_oid: "b".repeat(40),
                            merged_at: None,
                            is_cross_repository: Some(false),
                            head_repo_owner: Some("o".to_owned()),
                        },
                        head_ref_name: "feat/two".to_owned(),
                        base_ref_name: "feat/one".to_owned(),
                    },
                ],
                complete: true,
            },
        );
        let forge_port = FakeForge::new();
        let git = FakeGitRun::new();
        let fs = crate::fakes::FakeFs::new();
        let cache = ProbeCache::new(&forge_effects, &forge_port, &git, &fs, false, None, &[]);
        cache.enable_batch_slug("o/r");

        // Concurrent queries for multiple branches, stacked base PRs, and PR URLs
        // in `o/r` must issue ONLY ONE `list-repo-prs` call total!
        std::thread::scope(|s| {
            let h1 = s.spawn(|| cache.prs_for_branch("o/r", "feat/one").unwrap());
            let h2 = s.spawn(|| cache.prs_for_branch("o/r", "feat/two").unwrap());
            let h3 = s.spawn(|| cache.open_prs_by_base("o/r", "feat/one").unwrap());
            let h4 = s.spawn(|| cache.pr_info("https://github.com/o/r/pull/10").unwrap());
            assert_eq!(h1.join().unwrap().len(), 1);
            assert_eq!(h2.join().unwrap().len(), 1);
            assert_eq!(h3.join().unwrap().len(), 1);
            assert_eq!(h4.join().unwrap().state, PrState::Merged);
        });
        assert_eq!(
            forge_effects.calls(),
            vec![("list-repo-prs".to_owned(), "o/r".to_owned())]
        );

        // Expired deadline fails closed immediately without spawning any forge call.
        let forge2 = FakeForgeEffects::new();
        let expired = Instant::now().checked_sub(Duration::from_secs(1));
        let cache2 = ProbeCache::new(&forge2, &forge_port, &git, &fs, false, expired, &[]);
        let err = cache2.prs_for_branch("o/r", "feat/one").unwrap_err();
        assert!(err.message().contains("reporting time budget exceeded"));
        assert!(cache2.is_budget_exceeded());
        assert!(forge2.calls().is_empty());
    }

    #[test]
    fn v16_sweep_reconcile_confirms_pending_unverified_close_to_cleaned() {
        use crate::clean::CleanEnv;
        use crate::context::{Caller, DetectionSource, ResolvedContext};
        use crate::fakes::{
            FakeCheckpoints, FakeForge, FakeForgeEffects, FakeFs, FakeGit, FakeGitRun,
            FakeLiveness, FakeLocks, FakeSignals, FakeTrash, FixedClock, FixedTokens,
        };
        use crate::model::{
            CloseMetadata, CloseVerification, Intent, LedgerState, NewObject, ObjectPlanes,
            ObservedConfidence, ObservedState, Source,
        };
        use crate::ports::Ports;
        use crate::service::HostFacts;
        use crate::store::InMemoryStore;
        use crate::types::builtin_registry;

        let store = InMemoryStore::new();
        let fs = FakeFs::new();
        fs.dir("/w");
        let git = FakeGit::new();
        let types = builtin_registry();
        let clock = FixedClock::new("2026-12-20T00:00:00Z".parse().unwrap());
        let host = HostFacts {
            hostname: "h".to_owned(),
            os_user: "u".to_owned(),
            brot_version: "0.12.0".to_owned(),
        };
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        let now = "2026-12-20T00:00:00Z";
        let id = store::write(&store, |tx| {
            let oid = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/w/pending-sweep".to_owned(),
                locator_json: r#"{"path":"/w/pending-sweep"}"#.to_owned(),
                status: Status::Active,
                status_reason: "auto-closed by hook (X201)".to_owned(),
                needs_validation: true,
                now: now.to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Absent,
                    observed_confidence: Some(ObservedConfidence::Unverified),
                    observed_fingerprint: None,
                    observed_reason: Some("auto-closed by hook (X201)".to_owned()),
                    observed_at: Some(now.to_owned()),
                    ledger_state: LedgerState::None,
                },
            })?;
            tx.set_provenance(
                oid,
                &crate::model::ObjectProvenance {
                    validation_reason: Some(ValidationReason::HookCapture),
                    ..Default::default()
                },
            )?;
            tx.set_close_metadata(
                oid,
                &CloseMetadata {
                    verified: Some(CloseVerification::Unverified),
                    rule: Some("X201".to_owned()),
                    prior_status: Some(Status::Active),
                    bypass: false,
                },
            )?;
            Ok(oid)
        })
        .unwrap();

        let cfg = Config::default();
        let forge = FakeForge::new();
        let forge_effects = FakeForgeEffects::new();
        let git_run = FakeGitRun::new();
        let trash = FakeTrash::new();
        let locks = FakeLocks::new();
        let signals = FakeSignals::new();
        let tokens = FixedTokens::new();
        let checkpoints = FakeCheckpoints::new();
        let liveness = FakeLiveness::new();
        let env = CleanEnv {
            db_dir: PathBuf::from("/data"),
            db_file: PathBuf::from("/data/brot.db"),
            uid: FakeFs::UID,
            home: PathBuf::from("/home/u"),
            data_dir: PathBuf::from("/data"),
            config_paths: Vec::new(),
        };
        let clean = CleanPorts {
            fs: &fs,
            at: &fs,
            mounts: &fs,
            git: &git_run,
            forge: &forge_effects,
            trash: &trash,
            locks: &locks,
            signals: &signals,
            tokens: &tokens,
            checkpoints: &checkpoints,
            digest: &crate::fakes::FakeDigest,
            env: &env,
        };
        let ctx = ResolvedContext {
            caller: Caller {
                session: None,
                source: Source::Human,
            },
            via: DetectionSource::AsHumanFlag,
            explicit_session_flag: false,
            has_ambient_agent_env: false,
            stdin_tty: false,
        };
        let confirm = |_prompt: &str| Ok(true);
        let req = SweepRequest {
            status: StatusRequest {
                context: &ctx,
                repo: None,
                all: true,
                offline: true,
                local_only: true,
                details: false,
                explain: None,
                cwd: None,
                config: &cfg,
                forge: &forge,
                liveness: &liveness,
                clean: &clean,
                budget: None,
            },
            dry_run: false,
            fetch: false,
            yes: true,
            expect_plan: None,
            fail_fast: false,
            no_input: false,
            confirm: &confirm,
        };
        let rep = svc.sweep(&req).unwrap();
        assert_eq!(rep.summary.reconciled, 1, "report={rep:?}");
        let after = store::read(&store, |r| r.object(id)).unwrap().unwrap();
        assert_eq!(after.status, Status::Cleaned);
        assert_eq!(after.planes.ledger_state, LedgerState::Disposed);
        assert_eq!(after.planes.observed_state, ObservedState::Absent);
        assert_eq!(
            after.planes.observed_confidence,
            Some(ObservedConfidence::Verified)
        );
        assert_eq!(after.close.verified, Some(CloseVerification::Verified));
        assert!(!after.needs_validation);
        assert!(!after.needs_close_verification());
    }

    /// L2-CLEAN-PLAN (Review R1 Important #2): if a second ready target is
    /// modified in-place (same byte length!) AFTER sweep verification succeeded
    /// while an earlier item is executing, per-target sweep binding MUST refuse
    /// the drifted item with `BROT509` (`verdict == Raced`), leave the edited
    /// file untouched on disk, and record zero `Action::Clean` rows for it.
    #[test]
    fn l2_sweep_mid_execution_drift_refuses_target_with_brot509() {
        use std::sync::Arc;

        use crate::clean::Checkpoint;
        use crate::clean::CleanEnv;
        use crate::context::DetectionSource;
        use crate::fakes::{
            FakeCheckpoints, FakeForge, FakeForgeEffects, FakeFs, FakeGit, FakeGitRun,
            FakeLiveness, FakeLocks, FakeSignals, FakeTrash, FixedClock, FixedTokens,
        };
        use crate::model::{NewObject, ObjectPlanes};
        use crate::ports::{CleanPorts, Ports};
        use crate::service::HostFacts;
        use crate::store::InMemoryStore;
        use crate::types::builtin_registry;

        let store = InMemoryStore::new();
        let types = builtin_registry();
        let fs = Arc::new(FakeFs::new());
        fs.dir("/data")
            .file("/data/brot.db")
            .dir("/data/quarantine")
            .dir("/w")
            .write("/w/first.txt", b"1111\n")
            .write("/w/second.txt", b"aaaa\n");
        let git = FakeGit::new();
        let clock = FixedClock::new("2026-12-20T00:00:00Z".parse().unwrap());
        let host = HostFacts {
            hostname: "h".to_owned(),
            os_user: "u".to_owned(),
            brot_version: "0.12.0".to_owned(),
        };
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports {
                fs: &*fs,
                git: &git,
            },
            clock: &clock,
            host: &host,
        };
        let now = "2026-12-20T00:00:00Z";
        let (id1, id2) = store::write(&store, |tx| {
            let o1 = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/w/first.txt".to_owned(),
                locator_json: r#"{"path":"/w/first.txt"}"#.to_owned(),
                status: Status::Active,
                status_reason: "registered".to_owned(),
                needs_validation: false,
                now: now.to_owned(),
                planes: ObjectPlanes::for_initial_status(Status::Active, now),
            })?;
            let o2 = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/w/second.txt".to_owned(),
                locator_json: r#"{"path":"/w/second.txt"}"#.to_owned(),
                status: Status::Active,
                status_reason: "registered".to_owned(),
                needs_validation: false,
                now: now.to_owned(),
                planes: ObjectPlanes::for_initial_status(Status::Active, now),
            })?;
            Ok((o1, o2))
        })
        .unwrap();

        let mut cfg = Config::default();
        cfg.clean.policy = CleanPolicy::ConfirmBatch;
        let forge = FakeForge::new();
        let forge_effects = FakeForgeEffects::new();
        let git_run = FakeGitRun::new();
        let trash = FakeTrash::new();
        let locks = FakeLocks::new();
        let signals = FakeSignals::new();
        let tokens = FixedTokens::new();
        let checkpoints = FakeCheckpoints::new();
        let liveness = FakeLiveness::new();
        let env = CleanEnv {
            db_dir: PathBuf::from("/data"),
            db_file: PathBuf::from("/data/brot.db"),
            uid: FakeFs::UID,
            home: PathBuf::from("/home/u"),
            data_dir: PathBuf::from("/data"),
            config_paths: Vec::new(),
        };
        let clean = CleanPorts {
            fs: &*fs,
            at: &*fs,
            mounts: &*fs,
            git: &git_run,
            forge: &forge_effects,
            trash: &trash,
            locks: &locks,
            signals: &signals,
            tokens: &tokens,
            checkpoints: &checkpoints,
            digest: &crate::fakes::FakeDigest,
            env: &env,
        };
        let ctx = ResolvedContext {
            caller: Caller {
                session: None,
                source: Source::Human,
            },
            via: DetectionSource::AsHumanFlag,
            explicit_session_flag: false,
            has_ambient_agent_env: false,
            stdin_tty: false,
        };
        let confirm = |_prompt: &str| Ok(true);

        // 1. Preview sweep to capture `plan_fingerprint`.
        let dry_req = SweepRequest {
            status: StatusRequest {
                context: &ctx,
                repo: None,
                all: true,
                offline: true,
                local_only: true,
                details: false,
                explain: None,
                cwd: None,
                config: &cfg,
                forge: &forge,
                liveness: &liveness,
                clean: &clean,
                budget: None,
            },
            dry_run: true,
            fetch: false,
            yes: false,
            expect_plan: None,
            fail_fast: false,
            no_input: true,
            confirm: &confirm,
        };
        let dry_rep = svc.sweep(&dry_req).unwrap();
        let fp = dry_rep.plan_fingerprint.as_deref().unwrap().to_owned();

        // 2. While `id1` is claimed (AFTER sweep fingerprint verification passed!),
        // edit `second.txt` in-place with the SAME 5-byte length.
        let fs_mut = Arc::clone(&fs);
        checkpoints.at(Checkpoint::AfterClaim, move || {
            fs_mut.write("/w/second.txt", b"bbbb\n");
        });

        let exec_req = SweepRequest {
            dry_run: false,
            yes: true,
            expect_plan: Some(&fp),
            ..dry_req
        };
        let rep = svc.sweep(&exec_req).unwrap();
        let i1 = rep.items.iter().find(|i| i.id == id1).unwrap();
        let i2 = rep.items.iter().find(|i| i.id == id2).unwrap();
        assert_eq!(i1.verdict, SweepVerdict::Swept, "{i1:?}");
        assert_eq!(i2.verdict, SweepVerdict::Raced, "{i2:?}");
        assert_eq!(i2.error_code, Some("BROT509"), "{i2:?}");

        // `second.txt` stays untouched (`Active`, still on disk, zero clean actions).
        let row2 = store::read(&store, |r| r.object(id2)).unwrap().unwrap();
        assert_eq!(row2.status, Status::Active);
        assert!(
            crate::ports::FsPort::lstat(&*fs, Path::new("/w/second.txt"))
                .unwrap()
                .is_some()
        );
        let clean_logs2 = store::read(&store, |r| r.actions(Some(id2)))
            .unwrap()
            .into_iter()
            .filter(|a| a.action == Action::Clean)
            .count();
        assert_eq!(
            clean_logs2, 0,
            "drifted item must not log an approved clean"
        );
    }

    /// L2-CLEAN-PLAN (Review R1 Important #4): when `sweep --dry-run`'s
    /// reporting time budget expires before fingerprinting completes, it returns
    /// a partial report (`Ok` with `budget_exceeded: true, plan_fingerprint: None`)
    /// rather than failing outright, and fails closed (`BROT509`) if `--expect-plan`
    /// was supplied on that expired dry-run.
    #[test]
    fn l2_sweep_dry_run_expired_budget_returns_partial_report_with_none_fingerprint() {
        use crate::clean::CleanEnv;
        use crate::context::DetectionSource;
        use crate::fakes::{
            FakeCheckpoints, FakeForge, FakeForgeEffects, FakeFs, FakeGit, FakeGitRun,
            FakeLiveness, FakeLocks, FakeSignals, FakeTrash, FixedClock, FixedTokens,
        };
        use crate::model::{NewObject, ObjectPlanes};
        use crate::ports::{CleanPorts, Ports};
        use crate::service::HostFacts;
        use crate::store::InMemoryStore;
        use crate::types::builtin_registry;

        let store = InMemoryStore::new();
        let types = builtin_registry();
        let fs = FakeFs::new();
        fs.dir("/data")
            .file("/data/brot.db")
            .dir("/w")
            .write("/w/budget.txt", b"hello\n");
        let git = FakeGit::new();
        let clock = FixedClock::new("2026-12-20T00:00:00Z".parse().unwrap());
        let host = HostFacts {
            hostname: "h".to_owned(),
            os_user: "u".to_owned(),
            brot_version: "0.12.0".to_owned(),
        };
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        let now = "2026-12-20T00:00:00Z";
        store::write(&store, |tx| {
            tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/w/budget.txt".to_owned(),
                locator_json: r#"{"path":"/w/budget.txt"}"#.to_owned(),
                status: Status::Active,
                status_reason: "registered".to_owned(),
                needs_validation: false,
                now: now.to_owned(),
                planes: ObjectPlanes::for_initial_status(Status::Active, now),
            })
        })
        .unwrap();

        let cfg = Config::default();
        let forge = FakeForge::new();
        let forge_effects = FakeForgeEffects::new();
        let git_run = FakeGitRun::new();
        let trash = FakeTrash::new();
        let locks = FakeLocks::new();
        let signals = FakeSignals::new();
        let tokens = FixedTokens::new();
        let checkpoints = FakeCheckpoints::new();
        let liveness = FakeLiveness::new();
        let env = CleanEnv {
            db_dir: PathBuf::from("/data"),
            db_file: PathBuf::from("/data/brot.db"),
            uid: FakeFs::UID,
            home: PathBuf::from("/home/u"),
            data_dir: PathBuf::from("/data"),
            config_paths: Vec::new(),
        };
        let clean = CleanPorts {
            fs: &fs,
            at: &fs,
            mounts: &fs,
            git: &git_run,
            forge: &forge_effects,
            trash: &trash,
            locks: &locks,
            signals: &signals,
            tokens: &tokens,
            checkpoints: &checkpoints,
            digest: &crate::fakes::FakeDigest,
            env: &env,
        };
        let ctx = ResolvedContext {
            caller: Caller {
                session: None,
                source: Source::Human,
            },
            via: DetectionSource::AsHumanFlag,
            explicit_session_flag: false,
            has_ambient_agent_env: false,
            stdin_tty: false,
        };
        let confirm = |_prompt: &str| Ok(true);
        let req = SweepRequest {
            status: StatusRequest {
                context: &ctx,
                repo: None,
                all: true,
                offline: true,
                local_only: true,
                details: false,
                explain: None,
                cwd: None,
                config: &cfg,
                forge: &forge,
                liveness: &liveness,
                clean: &clean,
                budget: Some(Duration::ZERO),
            },
            dry_run: true,
            fetch: false,
            yes: false,
            expect_plan: None,
            fail_fast: false,
            no_input: true,
            confirm: &confirm,
        };
        let rep = svc.sweep(&req).unwrap();
        assert!(rep.budget_exceeded, "{rep:?}");
        assert_eq!(rep.plan_fingerprint, None, "{rep:?}");
        assert!(rep.exit_error.is_none(), "{rep:?}");

        let req_with_fp = SweepRequest {
            expect_plan: Some("sha256:0000"),
            ..req
        };
        let rep_fp = svc.sweep(&req_with_fp).unwrap();
        assert!(rep_fp.budget_exceeded);
        assert_eq!(rep_fp.plan_fingerprint, None);
        assert_eq!(
            rep_fp.exit_error.as_ref().map(|e| e.code),
            Some(ErrorCode::TargetChanged)
        );
    }

    /// R1-ADVERSARIAL:
    /// 1. Non-`--dry-run` `sweep` refused by `--expect-plan` drift (`BROT509`)
    ///    or `Q3.B` consent (`BROT205`) must NOT write `liveness_apply`
    ///    (`presumed-dead` / `orphaned`) DB mutations.
    /// 2. Approved `sweep` under `ConfirmBatch` executes cleanly, applies
    ///    liveness without spurious CAS mismatch, and records the real
    ///    `"policy": "confirm-batch"` (not `"direct"`) in `action_log.detail`.
    /// 3. `status --explain <abandoned_id>` blocks K404 (`BROT503`) rather than
    ///    reporting `Ready / Reconcile`.
    #[test]
    fn r1_sweep_defers_liveness_apply_preserves_policy_audit_and_blocks_abandoned_explain() {
        use crate::clean::CleanEnv;
        use crate::config::CleanPolicy;
        use crate::context::{Caller, DetectionSource, ResolvedContext, SessionRef};
        use crate::fakes::{
            FakeCheckpoints, FakeForge, FakeForgeEffects, FakeFs, FakeGit, FakeGitRun,
            FakeLiveness, FakeLocks, FakeSignals, FakeTrash, FixedClock, FixedTokens,
        };
        use crate::model::{
            Action, Harness, Intent, LedgerState, Liveness, NewObject, ObjectPlanes, ObservedState,
            Source, StartSource,
        };
        use crate::ports::{CleanPorts, Ports};
        use crate::service::HostFacts;
        use crate::store::InMemoryStore;
        use crate::types::builtin_registry;

        let store = InMemoryStore::new();
        let types = builtin_registry();
        let fs = FakeFs::new();
        fs.dir("/data").dir("/home/u").dir("/w");
        fs.write("/data/brot.db", b"");
        fs.write("/w/sweep-me.txt", b"hello\n");
        let git = FakeGit::new();
        let clock = FixedClock::new("2026-12-20T12:00:00Z".parse().unwrap());
        let host = HostFacts {
            hostname: "host".to_owned(),
            os_user: "user".to_owned(),
            brot_version: "0.12.0".to_owned(),
        };
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        let old_ts = "2026-12-20T00:00:00Z";
        let (dead_sid, obj_id, abandoned_id) = store::write(&store, |tx| {
            let sweeper = tx.insert_session(
                &Harness::ClaudeCode.slug(),
                "sweeper-agent",
                StartSource::Startup,
                "2026-12-20T12:00:00Z",
            )?;
            let sid = tx.insert_session(
                &Harness::ClaudeCode.slug(),
                "dead-session",
                StartSource::Startup,
                old_ts,
            )?;
            tx.set_session_process(
                sid,
                &crate::model::SessionProcess {
                    transcript_path: Some("/w/dead.jsonl".to_owned()),
                    harness_pid: Some(99999),
                    harness_pid_started: Some(old_ts.to_owned()),
                },
            )?;
            tx.insert_session_link(
                &crate::model::SessionLinkRow {
                    src: sweeper,
                    dst: sid,
                    kind: "continues".to_owned(),
                    link_source: "hook".to_owned(),
                    rule: "test".to_owned(),
                },
                "2026-12-20T12:00:00Z",
            )?;
            let id = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/w/sweep-me.txt".to_owned(),
                locator_json: r#"{"path":"/w/sweep-me.txt"}"#.to_owned(),
                status: Status::Active,
                status_reason: "registered".to_owned(),
                needs_validation: false,
                now: old_ts.to_owned(),
                planes: ObjectPlanes::for_initial_status(Status::Active, old_ts),
            })?;
            tx.insert_registration(id, Some(sid), Source::Agent, "cli", old_ts)?;
            tx.append_action(&crate::model::ActionRow {
                id: None,
                ts: old_ts.to_owned(),
                session_id: Some(sid),
                harness: Some(Harness::ClaudeCode.slug()),
                trust: Source::Agent,
                action: Action::Register,
                object_id: Some(id),
                detail: "{}".to_owned(),
                hostname: "host".to_owned(),
                os_user: "user".to_owned(),
                machine_id: "m1".to_owned(),
                brot_version: "0.12.0".to_owned(),
            })?;
            let abandoned = tx.insert_object(&NewObject {
                type_key: "file".to_owned(),
                subtype: None,
                locator_key: "file:/w/abandoned-lost.txt".to_owned(),
                locator_json: r#"{"path":"/w/abandoned-lost.txt"}"#.to_owned(),
                status: Status::Gone,
                status_reason: "assumed lost".to_owned(),
                needs_validation: false,
                now: old_ts.to_owned(),
                planes: ObjectPlanes {
                    intent: Intent::Ephemeral,
                    observed_state: ObservedState::Unknown,
                    observed_confidence: None,
                    observed_fingerprint: None,
                    observed_reason: None,
                    observed_at: None,
                    ledger_state: LedgerState::Abandoned,
                },
            })?;
            Ok((sid, id, abandoned))
        })
        .unwrap();

        // Mark `dead_sid` PID dead (omitted from FakeLiveness::processes) and
        // transcript stale so `liveness_apply` would flip it to `PresumedDead`.
        let liveness = FakeLiveness::new();
        liveness.modified_at("/w/dead.jsonl", "2026-12-20T00:00:00Z".parse().unwrap());

        let mut cfg = Config::default();
        cfg.clean.policy = CleanPolicy::ConfirmBatch;
        let forge = FakeForge::new();
        let forge_effects = FakeForgeEffects::new();
        let git_run = FakeGitRun::new();
        let trash = FakeTrash::new();
        let locks = FakeLocks::new();
        let signals = FakeSignals::new();
        let tokens = FixedTokens::new();
        let checkpoints = FakeCheckpoints::new();
        let env = CleanEnv {
            db_dir: PathBuf::from("/data"),
            db_file: PathBuf::from("/data/brot.db"),
            uid: FakeFs::UID,
            home: PathBuf::from("/home/u"),
            data_dir: PathBuf::from("/data"),
            config_paths: Vec::new(),
        };
        let clean = CleanPorts {
            fs: &fs,
            at: &fs,
            mounts: &fs,
            git: &git_run,
            forge: &forge_effects,
            trash: &trash,
            locks: &locks,
            signals: &signals,
            tokens: &tokens,
            checkpoints: &checkpoints,
            digest: &crate::fakes::FakeDigest,
            env: &env,
        };
        let agent_ctx = ResolvedContext {
            caller: Caller {
                session: Some(SessionRef::Harness(
                    Harness::ClaudeCode.slug(),
                    "sweeper-agent".to_owned(),
                )),
                source: Source::Agent,
            },
            via: DetectionSource::SessionFlag,
            explicit_session_flag: false,
            has_ambient_agent_env: true,
            stdin_tty: false,
        };
        let confirm = |_prompt: &str| Ok(true);
        let mk_status = |explain: Option<ObjectId>| StatusRequest {
            context: &agent_ctx,
            repo: None,
            all: true,
            offline: true,
            local_only: true,
            details: false,
            explain,
            cwd: None,
            config: &cfg,
            forge: &forge,
            liveness: &liveness,
            clean: &clean,
            budget: None,
        };

        // 0. `status --explain <abandoned_id>` blocks K404 with BROT503 (`Skip`, never `Ready`).
        let explain_rep = svc.status(&mk_status(Some(abandoned_id))).unwrap();
        assert_eq!(explain_rep.items.len(), 1);
        assert_ne!(explain_rep.items[0].bucket, StatusBucket::Ready);
        assert_eq!(explain_rep.items[0].planned_action, PlannedAction::Skip);
        assert_eq!(
            explain_rep.items[0].deciding_check.as_ref().map(|d| d.code),
            Some("K404"),
            "{:?}",
            explain_rep.items[0]
        );

        // Dry-run captures canonical fingerprint without mutating liveness.
        let dry_rep = svc
            .sweep(&SweepRequest {
                status: mk_status(None),
                dry_run: true,
                fetch: false,
                yes: false,
                expect_plan: None,
                fail_fast: false,
                no_input: true,
                confirm: &confirm,
            })
            .unwrap();
        let fp = dry_rep.plan_fingerprint.as_deref().unwrap().to_owned();
        assert_eq!(
            dry_rep.summary.ready, 1,
            "expected 1 ready item: {dry_rep:?}"
        );
        assert_eq!(
            store::read(&store, |r| r.session(dead_sid))
                .unwrap()
                .unwrap()
                .liveness,
            Liveness::Active
        );

        // 1a. Drifted `--expect-plan` (`BROT509`) must NOT mutate liveness/orphaned.
        let drift_rep = svc
            .sweep(&SweepRequest {
                status: mk_status(None),
                dry_run: false,
                fetch: false,
                yes: true,
                expect_plan: Some("sha256:0000"),
                fail_fast: false,
                no_input: true,
                confirm: &confirm,
            })
            .unwrap();
        assert_eq!(
            drift_rep.exit_error.as_ref().map(|e| e.code),
            Some(ErrorCode::TargetChanged)
        );
        assert_eq!(
            store::read(&store, |r| r.session(dead_sid))
                .unwrap()
                .unwrap()
                .liveness,
            Liveness::Active,
            "BROT509 sweep must not write liveness_apply"
        );
        assert!(
            !store::read(&store, |r| r.object(obj_id))
                .unwrap()
                .unwrap()
                .orphaned
        );

        // 1b. Bare `--yes` (`BROT205` under ConfirmBatch) must NOT mutate liveness/orphaned.
        let consent_rep = svc
            .sweep(&SweepRequest {
                status: mk_status(None),
                dry_run: false,
                fetch: false,
                yes: true,
                expect_plan: None,
                fail_fast: false,
                no_input: true,
                confirm: &confirm,
            })
            .unwrap();
        assert_eq!(
            consent_rep.exit_error.as_ref().map(|e| e.code),
            Some(ErrorCode::ConsentUnavailable)
        );
        assert_eq!(
            store::read(&store, |r| r.session(dead_sid))
                .unwrap()
                .unwrap()
                .liveness,
            Liveness::Active,
            "BROT205 sweep must not write liveness_apply"
        );
        assert!(
            !store::read(&store, |r| r.object(obj_id))
                .unwrap()
                .unwrap()
                .orphaned
        );

        // 2. Approved sweep with `--expect-plan <fp> --yes` succeeds, persists
        //    liveness, and records the real policy `"confirm-batch"` in `action_log`.
        let ok_rep = svc
            .sweep(&SweepRequest {
                status: mk_status(None),
                dry_run: false,
                fetch: false,
                yes: true,
                expect_plan: Some(&fp),
                fail_fast: false,
                no_input: true,
                confirm: &confirm,
            })
            .unwrap();
        assert!(ok_rep.exit_error.is_none(), "{ok_rep:?}");
        assert_eq!(
            ok_rep.items[0].verdict,
            SweepVerdict::Swept,
            "expected item to be swept: {ok_rep:?}"
        );
        assert_eq!(
            store::read(&store, |r| r.session(dead_sid))
                .unwrap()
                .unwrap()
                .liveness,
            Liveness::PresumedDead
        );
        let clean_action = store::read(&store, |r| r.actions(Some(obj_id)))
            .unwrap()
            .into_iter()
            .find(|a| a.action == Action::Clean)
            .expect("Action::Clean recorded");
        let detail: serde_json::Value = serde_json::from_str(&clean_action.detail).unwrap();
        assert_eq!(
            detail["policy"], "confirm-batch",
            "sweep action_log.detail must preserve real [clean] policy, not 'direct': {detail}"
        );
    }

    /// R1-ADVERSARIAL: `reconcile_absent_remote_branch` must fail into
    /// `SweepVerdict::Raced` if either `objects.revision` changed or an open
    /// blocker was added concurrently after Pass 0 planning.
    #[test]
    fn r1_reconcile_absent_remote_branch_races_on_revision_or_open_blocker() {
        use crate::clean::CleanEnv;
        use crate::context::{Caller, DetectionSource, ResolvedContext};
        use crate::fakes::{
            FakeCheckpoints, FakeForge, FakeForgeEffects, FakeFs, FakeGit, FakeGitRun,
            FakeLiveness, FakeLocks, FakeSignals, FakeTrash, FixedClock, FixedTokens,
        };
        use crate::model::{NewBlocker, NewObject, ObjectPlanes, Source};
        use crate::ports::{CleanPorts, GitEnd, GitOutput, Ports};
        use crate::service::HostFacts;
        use crate::store::InMemoryStore;
        use crate::types::{Locator, builtin_registry};

        let store = InMemoryStore::new();
        let types = builtin_registry();
        let fs = FakeFs::new();
        let git = FakeGit::new();
        let clock = FixedClock::new("2026-12-20T00:00:00Z".parse().unwrap());
        let host = HostFacts {
            hostname: "host".to_owned(),
            os_user: "user".to_owned(),
            brot_version: "0.12.0".to_owned(),
        };
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        let now = "2026-12-20T00:00:00Z";
        let repo = "/repo/.git";
        let url = "https://github.com/o/r.git";
        let full_ref = "refs/heads/feat/gone";
        let id = store::write(&store, |tx| {
            tx.insert_object(&NewObject {
                type_key: "branch".to_owned(),
                subtype: Some("remote".to_owned()),
                locator_key: format!("branch:remote:origin:{full_ref}?repo={repo}"),
                locator_json: serde_json::json!({
                    "repo": repo,
                    "remote": "origin",
                    "ref": full_ref,
                    "url": url,
                })
                .to_string(),
                status: Status::Active,
                status_reason: "registered".to_owned(),
                needs_validation: false,
                now: now.to_owned(),
                planes: ObjectPlanes::for_initial_status(Status::Active, now),
            })
        })
        .unwrap();
        let snapshot_row = store::read(&store, |r| r.object(id)).unwrap().unwrap();

        // Simulate concurrent blocker added after planning (bumps status -> Blocked
        // and leaves an open blocker).
        store::write(&store, |tx| {
            tx.insert_blocker(
                id,
                &NewBlocker {
                    kind: crate::model::BlockerKind::Agent,
                    condition: None,
                    reference: None,
                    text: Some("concurrent hold".to_owned()),
                },
                None,
                now,
            )?;
            tx.set_status(
                id,
                &crate::model::StatusUpdate {
                    status: Status::Blocked,
                    reason: "1 open blocker(s)".to_owned(),
                    needs_validation: false,
                    checked_at: now.to_owned(),
                    now: now.to_owned(),
                    planes: snapshot_row.planes.clone(),
                },
            )
        })
        .unwrap();

        // Script git calls inside `reconcile_absent_remote_branch`:
        // 1. `remote get-url origin` -> matching url
        // 2. `ls-remote --symref origin refs/heads/feat/gone` -> empty (absent)
        // 3. `rev-parse --verify refs/remotes/origin/feat/gone` -> absent (exit 128)
        let git_run = FakeGitRun::new();
        git_run
            .on(
                &["symbolic-ref"],
                GitOutput {
                    end: GitEnd::Exit(0),
                    stdout: b"refs/remotes/origin/main\n".to_vec(),
                    stderr: Vec::new(),
                },
            )
            .on(
                &["remote", "get-url"],
                GitOutput {
                    end: GitEnd::Exit(0),
                    stdout: format!("{url}\n").into_bytes(),
                    stderr: Vec::new(),
                },
            )
            .on(
                &["ls-remote"],
                GitOutput {
                    end: GitEnd::Exit(0),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                },
            )
            .on(
                &["rev-parse"],
                GitOutput {
                    end: GitEnd::Exit(128),
                    stdout: Vec::new(),
                    stderr: b"not found\n".to_vec(),
                },
            );

        let cfg = Config::default();
        let forge = FakeForge::new();
        let forge_effects = FakeForgeEffects::new();
        let trash = FakeTrash::new();
        let locks = FakeLocks::new();
        let signals = FakeSignals::new();
        let tokens = FixedTokens::new();
        let checkpoints = FakeCheckpoints::new();
        let liveness = FakeLiveness::new();
        let env = CleanEnv {
            db_dir: PathBuf::from("/data"),
            db_file: PathBuf::from("/data/brot.db"),
            uid: FakeFs::UID,
            home: PathBuf::from("/home/u"),
            data_dir: PathBuf::from("/data"),
            config_paths: Vec::new(),
        };
        let clean = CleanPorts {
            fs: &fs,
            at: &fs,
            mounts: &fs,
            git: &git_run,
            forge: &forge_effects,
            trash: &trash,
            locks: &locks,
            signals: &signals,
            tokens: &tokens,
            checkpoints: &checkpoints,
            digest: &crate::fakes::FakeDigest,
            env: &env,
        };
        let ctx = ResolvedContext {
            caller: Caller {
                session: None,
                source: Source::Human,
            },
            via: DetectionSource::AsHumanFlag,
            explicit_session_flag: false,
            has_ambient_agent_env: false,
            stdin_tty: false,
        };
        let confirm = |_prompt: &str| Ok(true);
        let req = SweepRequest {
            status: StatusRequest {
                context: &ctx,
                repo: None,
                all: true,
                offline: false,
                local_only: false,
                details: false,
                explain: None,
                cwd: None,
                config: &cfg,
                forge: &forge,
                liveness: &liveness,
                clean: &clean,
                budget: None,
            },
            dry_run: false,
            fetch: false,
            yes: true,
            expect_plan: None,
            fail_fast: false,
            no_input: true,
            confirm: &confirm,
        };
        let stored_loc = Locator::from_stored(
            "branch",
            Some("remote".to_owned()),
            &snapshot_row.locator_key,
            &snapshot_row.locator_json,
        )
        .unwrap();
        let mut item = StatusSweepItem {
            watches: Vec::new(),
            handoffs: Vec::new(),
            id,
            type_key: "remote-branch".to_owned(),
            locator: snapshot_row.locator_key.clone(),
            status: Status::Active,
            needs_validation: false,
            validation_reason: None,
            bucket: StatusBucket::Ready,
            verdict: SweepVerdict::Skipped,
            deciding_check: None,
            planned_action: PlannedAction::Reconcile,
            mode: None,
            pr_url: None,
            restore_command: None,
            outcome_note: None,
            error_code: None,
            ignored_loss: None,
            checks: Vec::new(),
            checked_out_in: None,
            stale_tracking_hint: false,
            worktree_path: None,
            is_remote_branch: true,
            stored_locator: Some(stored_loc),
            proof: None,
            row: Some(snapshot_row),
        };

        let hard_err = svc.reconcile_absent_remote_branch(&req, &mut item, "sha256:test");
        assert!(!hard_err);
        assert_eq!(
            item.verdict,
            SweepVerdict::Raced,
            "concurrent blocker / revision drift must race instead of marking cleaned: {item:?}"
        );
        assert_eq!(
            store::read(&store, |r| r.object(id))
                .unwrap()
                .unwrap()
                .status,
            Status::Blocked
        );
    }

    /// R1-ADVERSARIAL (Round 2): a stored-`Status::Blocked` remote branch whose
    /// checked blocker (`path-absent`) is freshly satisfied during sweep planning
    /// must reconcile cleanly to `SweepVerdict::Reconciled` (`Status::Cleaned`)
    /// when no concurrent revision drift occurs.
    #[test]
    fn r1_reconcile_absent_remote_branch_succeeds_when_stored_blocked_has_satisfied_blocker() {
        use crate::clean::CleanEnv;
        use crate::context::{Caller, DetectionSource, ResolvedContext};
        use crate::fakes::{
            FakeCheckpoints, FakeForge, FakeForgeEffects, FakeFs, FakeGit, FakeGitRun,
            FakeLiveness, FakeLocks, FakeSignals, FakeTrash, FixedClock, FixedTokens,
        };
        use crate::model::{NewBlocker, NewObject, ObjectPlanes, Source};
        use crate::ports::{CleanPorts, GitEnd, GitOutput, Ports};
        use crate::service::HostFacts;
        use crate::store::InMemoryStore;
        use crate::types::builtin_registry;

        let store = InMemoryStore::new();
        let types = builtin_registry();
        let fs = FakeFs::new();
        fs.dir("/data").dir("/home/u").dir("/w").dir("/repo/.git");
        fs.write("/data/brot.db", b"");
        let git = FakeGit::new();
        let clock = FixedClock::new("2026-12-20T00:00:00Z".parse().unwrap());
        let host = HostFacts {
            hostname: "host".to_owned(),
            os_user: "user".to_owned(),
            brot_version: "0.12.0".to_owned(),
        };
        let svc = Services {
            store: &store,
            types: &types,
            ports: Ports { fs: &fs, git: &git },
            clock: &clock,
            host: &host,
        };
        let now = "2026-12-20T00:00:00Z";
        let repo = "/repo/.git";
        let url = "https://github.com/o/r.git";
        let full_ref = "refs/heads/feat/merged-and-gone";
        let id = store::write(&store, |tx| {
            let id = tx.insert_object(&NewObject {
                type_key: "branch".to_owned(),
                subtype: Some("remote".to_owned()),
                locator_key: format!("branch:remote:origin:{full_ref}?repo={repo}"),
                locator_json: serde_json::json!({
                    "repo": repo,
                    "remote": "origin",
                    "ref": full_ref,
                    "url": url,
                })
                .to_string(),
                status: Status::Active,
                status_reason: "registered".to_owned(),
                needs_validation: false,
                now: now.to_owned(),
                planes: ObjectPlanes::for_initial_status(Status::Active, now),
            })?;
            // Stored `Open` checked blocker whose condition (`path-absent`) is now true.
            tx.insert_blocker(
                id,
                &NewBlocker {
                    kind: crate::model::BlockerKind::Checked,
                    condition: Some(crate::model::ConditionKind::PathAbsent),
                    reference: Some("/w/already-gone-dep.txt".to_owned()),
                    text: Some("wait for dep".to_owned()),
                },
                None,
                now,
            )?;
            tx.set_status(
                id,
                &crate::model::StatusUpdate {
                    status: Status::Blocked,
                    reason: "1 open blocker(s)".to_owned(),
                    needs_validation: false,
                    checked_at: now.to_owned(),
                    now: now.to_owned(),
                    planes: ObjectPlanes::ephemeral_unknown(),
                },
            )?;
            Ok(id)
        })
        .unwrap();

        let git_run = FakeGitRun::new();
        git_run
            .on(
                &["symbolic-ref"],
                GitOutput {
                    end: GitEnd::Exit(0),
                    stdout: b"refs/remotes/origin/main\n".to_vec(),
                    stderr: Vec::new(),
                },
            )
            .on(
                &["remote", "get-url"],
                GitOutput {
                    end: GitEnd::Exit(0),
                    stdout: format!("{url}\n").into_bytes(),
                    stderr: Vec::new(),
                },
            )
            .on(
                &["ls-remote"],
                GitOutput {
                    end: GitEnd::Exit(0),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                },
            )
            .on(
                &["rev-parse"],
                GitOutput {
                    end: GitEnd::Exit(128),
                    stdout: Vec::new(),
                    stderr: b"not found\n".to_vec(),
                },
            );

        let cfg = Config::default();
        let forge = FakeForge::new();
        let forge_effects = FakeForgeEffects::new();
        let trash = FakeTrash::new();
        let locks = FakeLocks::new();
        let signals = FakeSignals::new();
        let tokens = FixedTokens::new();
        let checkpoints = FakeCheckpoints::new();
        let liveness = FakeLiveness::new();
        let env = CleanEnv {
            db_dir: PathBuf::from("/data"),
            db_file: PathBuf::from("/data/brot.db"),
            uid: FakeFs::UID,
            home: PathBuf::from("/home/u"),
            data_dir: PathBuf::from("/data"),
            config_paths: Vec::new(),
        };
        let clean = CleanPorts {
            fs: &fs,
            at: &fs,
            mounts: &fs,
            git: &git_run,
            forge: &forge_effects,
            trash: &trash,
            locks: &locks,
            signals: &signals,
            tokens: &tokens,
            checkpoints: &checkpoints,
            digest: &crate::fakes::FakeDigest,
            env: &env,
        };
        let ctx = ResolvedContext {
            caller: Caller {
                session: None,
                source: Source::Human,
            },
            via: DetectionSource::AsHumanFlag,
            explicit_session_flag: false,
            has_ambient_agent_env: false,
            stdin_tty: false,
        };
        let confirm = |_prompt: &str| Ok(true);
        let rep = svc
            .sweep(&SweepRequest {
                status: StatusRequest {
                    context: &ctx,
                    repo: None,
                    all: true,
                    offline: false,
                    local_only: false,
                    details: false,
                    explain: None,
                    cwd: None,
                    config: &cfg,
                    forge: &forge,
                    liveness: &liveness,
                    clean: &clean,
                    budget: None,
                },
                dry_run: false,
                fetch: false,
                yes: true,
                expect_plan: None,
                fail_fast: false,
                no_input: true,
                confirm: &confirm,
            })
            .unwrap();
        assert!(rep.exit_error.is_none(), "{rep:?}");
        assert_eq!(rep.items.len(), 1);
        assert_eq!(
            rep.items[0].verdict,
            SweepVerdict::Reconciled,
            "stored-blocked remote branch with freshly satisfied blocker must reconcile: {rep:?}"
        );
        assert_eq!(
            store::read(&store, |r| r.object(id))
                .unwrap()
                .unwrap()
                .status,
            Status::Cleaned
        );
    }
}
