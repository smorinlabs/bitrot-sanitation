//! The plan model of the clean pipeline (design §9, §6.1–§6.3), frozen by
//! the foundation: the refusal-key catalog, the type check, the plan, its
//! effects, the approved plan, the outcome, and the walk manifest.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::config::DeleteMode;
use crate::error::{BrotError, ErrorCode};
use crate::model::{ObjectId, QuarantineItemId};
use crate::ports::{EntryStat, FileId};

pub use super::policy::ApprovedPlan;

/// High-level outcome kind of one object in `brot object clean` (ADR-0001 §2.2 item 6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CleanOutcomeKind {
    /// Object was cleaned (deleted, branch removed, PR closed, or mark-only).
    Cleaned,
    /// Object payload was captured into quarantine and held for restore/purge.
    Quarantined,
    /// Object was positively verified absent with zero remaining physical or
    /// remote effects and converged directly to `disposed` (`cleaned`).
    AlreadyGone,
    /// `--dry-run` preview of a cleanable or gate-checked plan.
    Planned,
    /// Print-only plan (`PrintCommand`); nothing executed or mutated.
    Printed,
    /// Stopped by a pre-gate, policy, drift, or execution refusal.
    Refused,
}

impl CleanOutcomeKind {
    /// Stable kebab-case wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cleaned => "cleaned",
            Self::Quarantined => "quarantined",
            Self::AlreadyGone => "already-gone",
            Self::Planned => "planned",
            Self::Printed => "printed",
            Self::Refused => "refused",
        }
    }
}

impl std::fmt::Display for CleanOutcomeKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One pre-gate refusal collected before Stage 7 so single-target and
/// multi-target `--dry-run` surface every blocker/gate/hard-stop refusal in
/// one structured pass (L2-CLEAN-PLAN).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub struct PreGateRefusal {
    /// Pipeline stage that raised this refusal (`stage-1`, `stage-2`,
    /// `stage-3`, `stage-4`, `stage-5`, `stage-6`, `b1-ignored`, `eligibility`).
    pub stage: &'static str,
    /// Stable BROT error code (`BROT503`, `BROT504`, `BROT505`, `BROT506`, ...).
    pub code: &'static str,
    /// Refusal key when raised by a keyed check (for example `BROT504:locked`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<RefusalKey>,
    /// Risk class (`soft-risk` or `hard-stop`).
    pub risk_class: RiskClass,
    /// Human-readable explanation.
    pub message: String,
    /// Concrete evidence lines, when any.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    /// Remediation hint, when any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Risk classification of a clean plan, refusal, or clean outcome
/// (design §9; P22, T4 `DEP-15`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RiskClass {
    /// Clean checks passed with reversible/low-risk cleanup (no refusals, no
    /// irreversible hard deletion).
    #[default]
    Low,
    /// Overridable refusal (whether uncleared or cleared by `--override`) or
    /// irreversible hard deletion (`--mode hard`).
    SoftRisk,
    /// Non-overridable refusal: deny list, mount point, never-overridable
    /// type check, stale-entry submodules, or blocking precondition failure.
    HardStop,
}

impl RiskClass {
    /// The printed spelling: `low`, `soft-risk`, or `hard-stop`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            RiskClass::Low => "low",
            RiskClass::SoftRisk => "soft-risk",
            RiskClass::HardStop => "hard-stop",
        }
    }

    /// Risk class for a pipeline error that stopped an object without a plan.
    #[must_use]
    pub const fn for_error(code: ErrorCode) -> Self {
        match code {
            ErrorCode::SanityRefused => RiskClass::SoftRisk,
            _ => RiskClass::HardStop,
        }
    }
}

impl std::fmt::Display for RiskClass {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

macro_rules! refusal_keys {
    ($($(#[$doc:meta])* $variant:ident => ($code:ident, $text:literal, $never:literal, $force:literal)),+ $(,)?) => {
        /// The twenty refusal keys of design §9.2.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum RefusalKey {
            $($(#[$doc])* $variant),+
        }

        impl RefusalKey {
            /// Every key, in the order of design §9.2's table.
            pub const ALL: &'static [RefusalKey] = &[$(RefusalKey::$variant),+];

            /// The printed key, `<code>:<reason>`, for example
            /// `BROT504:dirty-tree`.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(RefusalKey::$variant => $text),+
                }
            }

            /// The code the refusal carries: `BROT503`, `BROT504` or
            /// `BROT506`.
            #[must_use]
            pub const fn code(self) -> ErrorCode {
                match self {
                    $(RefusalKey::$variant => ErrorCode::$code),+
                }
            }

            /// Whether no `--override` may clear it (the seven of §9.2).
            #[must_use]
            pub const fn never_overridable(self) -> bool {
                match self {
                    $(RefusalKey::$variant => $never),+
                }
            }

            /// Whether clearing it selects `git worktree remove --force`
            /// (only `dirty-tree` and `submodules`, §9.2).
            #[must_use]
            pub const fn selects_force(self) -> bool {
                match self {
                    $(RefusalKey::$variant => $force),+
                }
            }

            /// Risk classification of this refusal key (design §9; P22).
            /// Never-overridable keys and `submodules` in a stale-entry
            /// worktree plan are always `hard-stop`; every overridable key
            /// is `soft-risk`.
            #[must_use]
            pub const fn risk_class(self, stale_entry: bool) -> RiskClass {
                if self.never_overridable()
                    || (stale_entry && matches!(self, RefusalKey::Submodules))
                {
                    RiskClass::HardStop
                } else {
                    RiskClass::SoftRisk
                }
            }
        }
    };
}

refusal_keys! {
    /// Modified or untracked files; for a stale entry, staged changes.
    DirtyTree => (TypeCheckRefused, "BROT504:dirty-tree", false, true),
    /// An initialized submodule; for a stale entry, a non-empty `modules/`.
    Submodules => (TypeCheckRefused, "BROT504:submodules", false, true),
    /// A submodule commit on no remote-tracking branch.
    SubmoduleUnpushedCommits => (TypeCheckRefused, "BROT504:submodule-unpushed-commits", false, false),
    /// Worktree HEAD has commits on no remote-tracking ref.
    UnpushedCommits => (TypeCheckRefused, "BROT504:unpushed-commits", false, false),
    /// A local branch neither merged nor on a remote.
    Unmerged => (TypeCheckRefused, "BROT504:unmerged", false, false),
    /// A `custom` object with no check command.
    NoCheck => (TypeCheckRefused, "BROT504:no-check", false, false),
    /// An open pull request (closing a PR, or deleting a remote branch with an open PR).
    PrOpen => (TypeCheckRefused, "BROT504:pr-open", false, false),
    /// A remote branch whose associated pull request was closed without merging (P31).
    PrClosedUnmerged => (TypeCheckRefused, "BROT504:pr-closed-unmerged", false, false),
    /// Retired: no step raises it. A symlink that points outside the root is
    /// noted (step 6b). Kept so that `--override` still accepts the key and
    /// stored plans still parse.
    EscapingSymlink => (SanityRefused, "BROT506:escaping-symlink", false, false),
    /// Eligible gitignored nested repositories inside a live worktree (step 6d, P25).
    IgnoredRepository => (SanityRefused, "BROT506:ignored-repository", false, false),
    /// Eligible strictly-nested repositories inside a reversible directory plan (step 6d, P25).
    NestedRepository => (SanityRefused, "BROT506:nested-repository", false, false),
    /// Gitignored stateful files (`.env*`, `*.pem`, `*.db`, `*.sqlite*`)
    /// inside a live worktree plan (step 6, P41).
    StatefulFile => (SanityRefused, "BROT506:stateful-file", false, false),
    /// A claiming plan's `satisfied` blocker that step 2c did not evaluate
    /// (a `cloud-gone` one), with no fresh stored answer (P06 review M1).
    UnevaluatedBlocker => (NotCleanable, "BROT503:unevaluated-blocker", false, false),
    /// The worktree is locked.
    Locked => (TypeCheckRefused, "BROT504:locked", true, false),
    /// An `assume-unchanged` or present `skip-worktree` entry.
    HiddenChanges => (TypeCheckRefused, "BROT504:hidden-changes", true, false),
    /// Worktree HEAD has no commit.
    UnbornHead => (TypeCheckRefused, "BROT504:unborn-head", true, false),
    /// A rebase, merge, cherry-pick, revert, bisect, sequencer or autostash.
    OperationInProgress => (TypeCheckRefused, "BROT504:operation-in-progress", true, false),
    /// The local branch is checked out, or named by a rebase or bisect.
    CheckedOut => (TypeCheckRefused, "BROT504:checked-out", true, false),
    /// The local branch, or a remote branch's tracking ref, is symbolic.
    SymbolicRef => (TypeCheckRefused, "BROT504:symbolic-ref", true, false),
    /// The repository does not hold the complete history itself.
    PartialClone => (TypeCheckRefused, "BROT504:partial-clone", true, false),
    /// The remote's default branch (`HEAD` symref) can never be deleted (P31).
    DefaultBranch => (TypeCheckRefused, "BROT504:default-branch", true, false),
}

impl std::fmt::Display for RefusalKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for RefusalKey {
    type Err = String;

    /// The printed key, exactly (`--override BROT504:dirty-tree`).
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .iter()
            .copied()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| format!("'{s}' is not a refusal key (expected <code>:<reason>)"))
    }
}

impl serde::Serialize for RefusalKey {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

/// One refusal of a type check (stage 4) or of step 6b.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// Its key.
    pub key: RefusalKey,
    /// One line for a person.
    pub message: String,
    /// What was found: paths, commits, git output lines.
    pub evidence: Vec<String>,
}

impl Refusal {
    /// A refusal with no evidence.
    pub fn new(key: RefusalKey, message: impl Into<String>) -> Self {
        Self {
            key,
            message: message.into(),
            evidence: Vec::new(),
        }
    }
}

/// Machine-verified end-of-life proof collected by a type check (`P36` Q1/Q2).
///
/// Shared between `brot status`, `brot sweep`, and `brot object clean` (Stage 3
/// and Step 10b) so every surface agrees on whether a Git artifact or PR has
/// positive proof beyond mere ancestry.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum EndOfLifeProof {
    /// Same-repository merged GitHub PR (`exact_sha_match`: `headRefOid == tip_sha`).
    MergedPr {
        /// GitHub PR number.
        number: u64,
        /// Canonical PR URL.
        url: String,
        /// `headRefOid` from GitHub.
        head_ref_oid: String,
        /// Live local or remote tip commit SHA.
        tip_sha: String,
        /// Whether `head_ref_oid` equals `tip_sha` exactly (required for hook auto-eligibility).
        exact_sha_match: bool,
    },
    /// Local commit tip is an ancestor of `base` (`git merge-base --is-ancestor`).
    /// For hook auto-eligibility and `brot sweep`, callers additionally verify
    /// `creation_sha.is_some_and(|c| c != tip_sha)` and zero open GitHub PRs.
    LocalAncestor {
        /// Base branch ref (e.g. `refs/heads/main` or `refs/remotes/origin/main`).
        base: String,
        /// Live tip commit SHA.
        tip_sha: String,
    },
    /// Remote branch is already absent on the remote (zero-deletion reconciliation).
    RemoteAbsent,
    /// Pull request is already in a terminal state (`MERGED` or `CLOSED`).
    PrTerminal {
        /// Terminal state string (`merged` or `closed`).
        state: String,
    },
}

/// The result of `ObjectType::check` (design §6.1; stage 4, step 10b).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TypeCheck {
    /// Every refusal found; empty means pass.
    pub refusals: Vec<Refusal>,
    /// The worktree check took the stale-entry plan (§6.2).
    pub stale_entry: bool,
    /// Informational notes from the type check to surface on the plan
    /// (e.g., `merged via PR #42 (https://github.com/o/r/pull/42)`, P30).
    pub notes: Vec<String>,
    /// Positive end-of-life proof when established by the check (`P36`).
    pub proof: Option<EndOfLifeProof>,
    /// Reason a forge check could not complete (offline, auth, tool error,
    /// truncation, or rate limit) so callers fail closed as `unknown` (`P36`).
    pub forge_unknown: Option<String>,
    /// Whether the forge failure was a GitHub rate-limit response (`P36`).
    pub rate_limited: bool,
}

impl TypeCheck {
    /// A passing check.
    #[must_use]
    pub fn pass() -> Self {
        Self::default()
    }

    /// Whether nothing was refused.
    #[must_use]
    pub fn passes(&self) -> bool {
        self.refusals.is_empty()
    }

    /// The keys found, in order, without repeats.
    #[must_use]
    pub fn keys(&self) -> Vec<RefusalKey> {
        let mut keys: Vec<RefusalKey> = Vec::new();
        for r in &self.refusals {
            if !keys.contains(&r.key) {
                keys.push(r.key);
            }
        }
        keys
    }
}

/// A filesystem root of a plan (FR-DEL-1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Root {
    /// The canonical path.
    pub path: PathBuf,
    /// The stale-entry plan: the root must be absent, and is not walked.
    pub must_be_absent: bool,
}

/// Which kind of quarantine area a capture uses (design §9.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AreaKind {
    /// `<db-dir>/quarantine/`.
    Central,
    /// `<parent>/.brot-quarantine-<uid>/`, on the item's own volume.
    BesideItem,
}

/// A capture the plan will perform: a root to its item path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedCapture {
    /// The root.
    pub root: PathBuf,
    /// The area kind chosen at plan time.
    pub area: AreaKind,
    /// The area directory (`<area>`).
    pub area_dir: PathBuf,
    /// The registry's `machine_id`.
    pub machine_id: String,
}

impl PlannedCapture {
    /// `<area>/<machine_id>/<obj-id>/<n>/`, the attempt directory.
    #[must_use]
    pub fn attempt_dir(&self, object: ObjectId, n: QuarantineItemId) -> PathBuf {
        self.area_dir
            .join(&self.machine_id)
            .join(object.0.to_string())
            .join(n.to_string())
    }

    /// `<attempt>/item/<basename>`, the item path.
    #[must_use]
    pub fn item_path(&self, object: ObjectId, n: QuarantineItemId) -> PathBuf {
        let base = self.root.file_name().unwrap_or_default();
        self.attempt_dir(object, n).join("item").join(base)
    }

    /// The item path with `<n>` printed as `<n>` (design §9.3: the dry
    /// run's placeholder).
    #[must_use]
    pub fn item_path_placeholder(&self, object: ObjectId) -> PathBuf {
        let base = self.root.file_name().unwrap_or_default();
        self.area_dir
            .join(&self.machine_id)
            .join(object.0.to_string())
            .join("<n>")
            .join("item")
            .join(base)
    }
}

/// One backup ref a git plan writes (design §6.2 "Backup refs").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupRef {
    /// `refs/brot/backup/<obj-id>/<k>`, or a ref under `<k>.private/`.
    pub name: String,
    /// The object it will point at.
    pub target: String,
    /// For a private ref: the worktree ref it keeps.
    pub source_ref: Option<String>,
}

/// The git footprint of a plan (`plan.git_admin`, design §6.3 C4).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitFootprint {
    /// The common git directory.
    pub common_dir: PathBuf,
    /// Every ref the plan creates or deletes.
    pub refs: Vec<String>,
    /// The worktree's directory, when `git worktree remove` deletes it.
    pub worktree_dir: Option<PathBuf>,
    /// `<common-dir>/worktrees/<entry>/`.
    pub admin_entry: Option<PathBuf>,
    /// Config sections removed (`branch.<name>`).
    pub config_sections: Vec<String>,
}

/// The lists a plan prints (design §6.2, §9.1 stage 5).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PlanLists {
    /// Files git ignores that the removal deletes.
    pub ignored: Vec<String>,
    /// Modified and untracked files the removal deletes.
    pub dirty: Vec<String>,
    /// Staged paths (stale entry).
    pub staged: Vec<String>,
    /// Submodule commits on no remote-tracking branch.
    pub submodule_commits: Vec<String>,
    /// How to undo: `brot object restore obj_<id>` or a `git` command.
    pub restore_command: Option<String>,
    /// Remote head branch name preserved when closing a PR (`pr` `close` mode, P23).
    pub preserved_branch: Option<String>,
}

/// One effect of a plan (design §9.1 step 10c; extended in P23, P31).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Capture `root` into quarantine and keep it `held`.
    Quarantine {
        /// The root.
        root: PathBuf,
    },
    /// `hard`: capture `root` as `Quarantine` does, then delete it there.
    Unlink {
        /// The root.
        root: PathBuf,
    },
    /// `trash`: move `root` to the Trash.
    Trash {
        /// The root.
        root: PathBuf,
    },
    /// Create the plan's backup refs (one `update-ref --stdin` transaction).
    GitBackupRefs {
        /// The common git directory.
        common_dir: PathBuf,
        /// The refs, with the values that were walked.
        refs: Vec<BackupRef>,
    },
    /// Archive a linked worktree's HEAD backup ref, uncommitted staged/unstaged
    /// diff patches, and untracked files into the central quarantine area
    /// before removing the worktree (`worktree` `archive` mode, P23).
    GitWorktreeArchive {
        /// The common git directory.
        common_dir: PathBuf,
        /// The worktree path.
        path: PathBuf,
        /// Worktree `HEAD` commit SHA, or `None` on an unborn branch.
        head: Option<String>,
        /// Checked-out branch (`refs/heads/<name>`), or `None` when detached.
        branch: Option<String>,
        /// The backup refs written by the preceding `GitBackupRefs` effect.
        backup_refs: Vec<BackupRef>,
    },
    /// `git worktree remove [--force] <path>`.
    GitWorktreeRemove {
        /// The common git directory.
        common_dir: PathBuf,
        /// The worktree path.
        path: PathBuf,
        /// One `--force`, selected by a cleared `dirty-tree` or `submodules`.
        force: bool,
        /// The stale-entry plan (§6.2): never `--force`.
        stale_entry: bool,
    },
    /// One `update-ref --stdin` transaction deleting `refs/heads/<name>` at
    /// `sha` (without following a symbolic ref), and when `backup_ref` is
    /// `Some`, atomically creating the backup ref in the same transaction;
    /// then `branch.<name>` config removal, best effort.
    GitBranchDeleteLocal {
        /// The common git directory.
        common_dir: PathBuf,
        /// `refs/heads/<name>`.
        branch_ref: String,
        /// The SHA it must still point at.
        sha: String,
        /// The backup ref created in the same transaction (`None` in `hard` mode).
        backup_ref: Option<String>,
    },
    /// Delete a remote branch via leased push, optionally fetching its exact
    /// commit into a local `refs/brot/backup/<id>/<k>` ref first, then pruning
    /// the local tracking ref best effort (`remote-branch` `backup-ref` /
    /// `hard` modes, P31, FR-DEL-7).
    GitBranchDeleteRemote {
        /// The common git directory.
        common_dir: PathBuf,
        /// The remote name (e.g. `origin`).
        remote: String,
        /// `refs/heads/<name>`.
        branch_ref: String,
        /// The exact remote SHA `S` planned for backup and `--force-with-lease`.
        sha: String,
        /// Local backup ref fetched before deletion (`None` in `hard` mode).
        backup_ref: Option<String>,
        /// Local remote-tracking ref (`refs/remotes/<remote>/<name>`) to prune
        /// best effort after deletion.
        tracking_ref: String,
    },
    /// Best-effort prune of a stale local remote-tracking ref after confirming
    /// the remote branch is already absent (P31).
    GitTrackingRefPrune {
        /// The common git directory.
        common_dir: PathBuf,
        /// `refs/remotes/<remote>/<name>`.
        tracking_ref: String,
        /// Expected SHA for compare-and-delete.
        sha: String,
    },
    /// `gh pr close <url>` (without `--delete-branch`, preserving the remote
    /// head branch).
    GhPrClose {
        /// The canonical PR URL.
        url: String,
        /// The remote head branch preserved by closing without branch deletion.
        preserved_branch: Option<String>,
    },
    /// A recorded clean, no effect on anything.
    MarkOnly,
    /// Print a command for a person to run; brot runs nothing.
    PrintCommand {
        /// The command, as argv.
        argv: Vec<String>,
        /// What to do afterwards (`brot object mark-cleaned obj_<id>`).
        then: String,
    },
}

impl Effect {
    /// The effect variant's name, as recorded in `detail`.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Effect::Quarantine { .. } => "Quarantine",
            Effect::Unlink { .. } => "Unlink",
            Effect::Trash { .. } => "Trash",
            Effect::GitBackupRefs { .. } => "GitBackupRefs",
            Effect::GitWorktreeArchive { .. } => "GitWorktreeArchive",
            Effect::GitWorktreeRemove { .. } => "GitWorktreeRemove",
            Effect::GitBranchDeleteLocal { .. } => "GitBranchDeleteLocal",
            Effect::GitBranchDeleteRemote { .. } => "GitBranchDeleteRemote",
            Effect::GitTrackingRefPrune { .. } => "GitTrackingRefPrune",
            Effect::GhPrClose { .. } => "GhPrClose",
            Effect::MarkOnly => "MarkOnly",
            Effect::PrintCommand { .. } => "PrintCommand",
        }
    }

    /// Whether the plan holding it takes a claim (design §6.2: a
    /// `PrintCommand` plan takes none and writes no status).
    #[must_use]
    pub const fn claims(&self) -> bool {
        !matches!(self, Effect::PrintCommand { .. })
    }
}

/// Kind of an eligible nested repository discovered during Stage 6d (P25).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum NestedRepoKind {
    /// A checkout whose `.git` is a directory.
    Checkout,
    /// A bare repository (`HEAD`, `objects/`, `refs/`).
    Bare,
}

impl NestedRepoKind {
    /// Human-readable label (`checkout` or `bare`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Checkout => "checkout",
            Self::Bare => "bare",
        }
    }
}

/// One eligible nested repository discovered in Stage 6d (P25).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct NestedRepo {
    /// Path relative to the plan root.
    pub rel_path: String,
    /// Absolute path to the repository root.
    pub path: String,
    /// `checkout` or `bare`.
    pub kind: NestedRepoKind,
    /// Enclosing gitignored directory (live worktree plans only), e.g. `.build/`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignored_dir: Option<String>,
    /// Initialized nested submodules whose git directories live under this
    /// repository's `modules/` directory.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub submodules: Vec<String>,
    /// Accounted self-contained linked worktrees in the same enclosing
    /// gitignored directory (live worktree plans only), relative to the plan
    /// root.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub worktrees: Vec<String>,
    /// Filesystem identity of the repository root directory (Step 10b drift guard).
    #[serde(skip)]
    pub id: Option<FileId>,
    /// Filesystem identity of the repository's git directory (`<repo>/.git` or `<repo>`).
    #[serde(skip)]
    pub git_dir_id: Option<FileId>,
    /// Filesystem identities of the accounted self-contained linked worktrees
    /// and their administrative entries (Step 10b drift guard).
    #[serde(skip)]
    pub worktree_ids: Vec<FileId>,
}

impl NestedRepo {
    /// One concise summary line for evidence lists, `--dry-run`, and prompts.
    #[must_use]
    pub fn summary(&self) -> String {
        let mut meta = vec![self.kind.as_str().to_owned()];
        if let Some(ig) = &self.ignored_dir {
            meta.push(format!("ignored via {ig}"));
        }
        if !self.submodules.is_empty() {
            meta.push(format!("submodules: {}", self.submodules.join(", ")));
        }
        if !self.worktrees.is_empty() {
            meta.push(format!("worktrees: {}", self.worktrees.join(", ")));
        }
        format!("{} ({})", self.rel_path, meta.join(", "))
    }
}

/// What `plan_clean` produces (design §9.1 stage 5).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CleanPlan {
    /// The effects, in execution order (C4).
    pub effects: Vec<Effect>,
    /// The filesystem roots the effects may touch.
    pub roots: Vec<Root>,
    /// The captures (`quarantine`, `hard`).
    pub captures: Vec<PlannedCapture>,
    /// The git footprint, for git types.
    pub git: Option<GitFootprint>,
    /// The backup refs the plan writes.
    pub backup_refs: Vec<BackupRef>,
    /// What the plan prints.
    pub lists: PlanLists,
    /// The delete mode; `None` for types without one (`mode: not
    /// applicable`).
    pub mode: Option<DeleteMode>,
    /// Lossless raw UTF-8 ignored path entries from `git status --porcelain=v2 -z
    /// --ignored=matching` for a live worktree plan (`None` for other plans, P25).
    pub ignored_exact: Option<Vec<Vec<u8>>>,
}

impl CleanPlan {
    /// A plan of one effect and nothing else.
    #[must_use]
    pub fn only(effect: Effect) -> Self {
        Self {
            effects: vec![effect],
            ..Self::default()
        }
    }

    /// Whether the plan takes a claim (any effect but `PrintCommand`).
    #[must_use]
    pub fn claims(&self) -> bool {
        self.effects.iter().any(Effect::claims)
    }

    /// Return a copy of this plan with effect variants adjusted for `cleared`
    /// keys (a cleared `dirty-tree` or `submodules` selects `--force` on a
    /// live worktree removal, never on a stale entry; design §9.2).
    ///
    /// Used internally for `--dry-run` preview and inside [`super::policy`]
    /// when sealing an [`ApprovedPlan`].
    #[must_use]
    pub(crate) fn with_cleared_variants(mut self, cleared: &[RefusalKey]) -> Self {
        let force = cleared.iter().any(|k| k.selects_force());
        for e in &mut self.effects {
            if let Effect::GitWorktreeRemove {
                force: f,
                stale_entry,
                ..
            } = e
            {
                *f = force && !*stale_entry;
            }
        }
        self
    }

    /// Test-only helper inside `crates/core` unit tests to seal an
    /// [`ApprovedPlan`] without running Stage 9. Production code must go
    /// through [`super::policy`].
    #[cfg(test)]
    #[must_use]
    pub(crate) fn approve(self, cleared: &[RefusalKey]) -> ApprovedPlan {
        super::policy::approve_for_test(self, cleared)
    }
}

/// How a clean ends in step 10d (`finish_tx`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The object becomes `cleaned`.
    Cleaned,
    /// The row becomes `held`, the object `quarantined`.
    Quarantined,
    /// The row becomes `purged`, the object `cleaned` (`hard`).
    Purged,
}

/// What `execute` returns past every point of no return.
#[derive(Debug, Clone, PartialEq)]
pub struct CleanOutcome {
    /// How step 10d ends the claim; `None` for a print-only plan, which
    /// has no claim to finish.
    pub end: Option<End>,
    /// The error the command still exits with after 10d (a `hard`
    /// deletion stopped mid-way, a signal after a point of no return).
    pub exit: Option<BrotError>,
    /// What the `clean` action's `detail` records.
    pub detail: serde_json::Value,
}

/// An `execute` failure before a point of no return.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecFailure {
    /// The code the command exits with.
    pub error: BrotError,
    /// `true`: do not release (a move back failed; the claim and the
    /// `pending` row stay for `doctor --fix`). `false`: release.
    pub keep_claim: bool,
}

impl ExecFailure {
    /// A failure that releases the claim.
    #[must_use]
    pub const fn release(error: BrotError) -> Self {
        Self {
            error,
            keep_claim: false,
        }
    }
}

/// A phase marker `execute` asks its host to commit (design §9.1 step 10c);
/// `capture_started_at` has its own host call, because it records the area
/// ID and the item path in the same transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhaseMarker {
    /// `quarantine_items.verified_at`.
    Verified,
    /// `quarantine_items.destroy_started_at`.
    DestroyStarted,
    /// `clean_claims.effect_started_at`.
    EffectStarted,
}

/// One walked entry (design §9.1 step 6a).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkEntry {
    /// The path relative to the root; empty for the root itself.
    pub rel: PathBuf,
    /// Its `fstatat` fields.
    pub stat: EntryStat,
    /// A symlink's target text.
    pub link_target: Option<OsString>,
}

/// The walk manifest of one root: the parent's identity and every entry,
/// sorted by relative path, the root first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalkManifest {
    /// The open parent directory's own stat.
    pub parent: EntryStat,
    /// The root and everything under it.
    pub entries: Vec<WalkEntry>,
}

impl WalkManifest {
    /// The root entry.
    #[must_use]
    pub fn root(&self) -> Option<&WalkEntry> {
        self.entries.first()
    }

    /// The entry at `rel`.
    #[must_use]
    pub fn get(&self, rel: &Path) -> Option<&WalkEntry> {
        self.entries.iter().find(|e| e.rel == rel)
    }
}

/// One difference between two walk manifests (design §9.1 step 10b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WalkDiff {
    /// The parent directory is another directory now.
    ParentReplaced,
    /// A new entry.
    Added(PathBuf),
    /// An entry that is gone.
    Missing(PathBuf),
    /// An entry whose field changed: `kind`, `id`, `size`, `mtime`,
    /// `ctime` or `link_target`.
    Changed {
        /// The entry.
        rel: PathBuf,
        /// The field.
        field: &'static str,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_matches_design_9_2() {
        assert_eq!(RefusalKey::ALL.len(), 21);
        assert_eq!(RefusalKey::PrOpen.as_str(), "BROT504:pr-open");
        assert_eq!(RefusalKey::PrOpen.code(), ErrorCode::TypeCheckRefused);
        assert!(!RefusalKey::PrOpen.never_overridable());
        assert!(!RefusalKey::PrOpen.selects_force());
        assert_eq!(RefusalKey::PrOpen.risk_class(false), RiskClass::SoftRisk);
        assert_eq!(
            RefusalKey::PrClosedUnmerged.as_str(),
            "BROT504:pr-closed-unmerged"
        );
        assert_eq!(
            RefusalKey::PrClosedUnmerged.code(),
            ErrorCode::TypeCheckRefused
        );
        assert!(!RefusalKey::PrClosedUnmerged.never_overridable());
        assert!(!RefusalKey::PrClosedUnmerged.selects_force());
        assert_eq!(
            RefusalKey::PrClosedUnmerged.risk_class(false),
            RiskClass::SoftRisk
        );
        assert_eq!(RefusalKey::DefaultBranch.as_str(), "BROT504:default-branch");
        assert_eq!(
            RefusalKey::DefaultBranch.code(),
            ErrorCode::TypeCheckRefused
        );
        assert!(RefusalKey::DefaultBranch.never_overridable());
        assert!(!RefusalKey::DefaultBranch.selects_force());
        assert_eq!(
            RefusalKey::DefaultBranch.risk_class(false),
            RiskClass::HardStop
        );
        assert_eq!(
            RefusalKey::IgnoredRepository.as_str(),
            "BROT506:ignored-repository"
        );
        assert_eq!(
            RefusalKey::IgnoredRepository.code(),
            ErrorCode::SanityRefused
        );
        assert!(!RefusalKey::IgnoredRepository.never_overridable());
        assert!(!RefusalKey::IgnoredRepository.selects_force());
        assert_eq!(
            RefusalKey::IgnoredRepository.risk_class(false),
            RiskClass::SoftRisk
        );
        assert_eq!(
            RefusalKey::NestedRepository.as_str(),
            "BROT506:nested-repository"
        );
        assert_eq!(
            RefusalKey::NestedRepository.code(),
            ErrorCode::SanityRefused
        );
        assert!(!RefusalKey::NestedRepository.never_overridable());
        assert!(!RefusalKey::NestedRepository.selects_force());
        assert_eq!(
            RefusalKey::NestedRepository.risk_class(false),
            RiskClass::SoftRisk
        );
        assert_eq!(RefusalKey::StatefulFile.as_str(), "BROT506:stateful-file");
        assert_eq!(RefusalKey::StatefulFile.code(), ErrorCode::SanityRefused);
        assert!(!RefusalKey::StatefulFile.never_overridable());
        assert!(!RefusalKey::StatefulFile.selects_force());
        assert_eq!(
            RefusalKey::StatefulFile.risk_class(false),
            RiskClass::SoftRisk
        );
        let never: Vec<_> = RefusalKey::ALL
            .iter()
            .filter(|k| k.never_overridable())
            .map(|k| k.as_str())
            .collect();
        assert_eq!(
            never,
            [
                "BROT504:locked",
                "BROT504:hidden-changes",
                "BROT504:unborn-head",
                "BROT504:operation-in-progress",
                "BROT504:checked-out",
                "BROT504:symbolic-ref",
                "BROT504:partial-clone",
                "BROT504:default-branch",
            ]
        );
        let force: Vec<_> = RefusalKey::ALL
            .iter()
            .filter(|k| k.selects_force())
            .copied()
            .collect();
        assert_eq!(force, [RefusalKey::DirtyTree, RefusalKey::Submodules]);
        for k in RefusalKey::ALL {
            assert_eq!(k.as_str().parse::<RefusalKey>(), Ok(*k));
            assert!(k.as_str().starts_with(k.code().as_str()), "{k}");
        }
        assert_eq!(RefusalKey::EscapingSymlink.code(), ErrorCode::SanityRefused);
        assert_eq!(
            RefusalKey::IgnoredRepository.code(),
            ErrorCode::SanityRefused
        );
        assert_eq!(
            RefusalKey::NestedRepository.code(),
            ErrorCode::SanityRefused
        );
        assert!(!RefusalKey::IgnoredRepository.never_overridable());
        assert!(!RefusalKey::NestedRepository.never_overridable());
        assert!(!RefusalKey::IgnoredRepository.selects_force());
        assert!(!RefusalKey::NestedRepository.selects_force());
        assert!("BROT504:remote-url".parse::<RefusalKey>().is_err());
        assert!("dirty-tree".parse::<RefusalKey>().is_err());
    }

    fn worktree_plan(stale_entry: bool) -> CleanPlan {
        CleanPlan::only(Effect::GitWorktreeRemove {
            common_dir: PathBuf::from("/r/.git"),
            path: PathBuf::from("/r/wt"),
            force: false,
            stale_entry,
        })
    }

    fn forced(p: &ApprovedPlan) -> bool {
        matches!(
            p.plan().effects[0],
            Effect::GitWorktreeRemove { force: true, .. }
        )
    }

    #[test]
    fn only_dirty_tree_and_submodules_select_force_and_never_on_a_stale_entry() {
        assert!(forced(
            &worktree_plan(false).approve(&[RefusalKey::DirtyTree])
        ));
        assert!(forced(
            &worktree_plan(false).approve(&[RefusalKey::Submodules])
        ));
        assert!(!forced(&worktree_plan(false).approve(&[
            RefusalKey::UnpushedCommits,
            RefusalKey::EscapingSymlink,
            RefusalKey::IgnoredRepository,
            RefusalKey::NestedRepository,
            RefusalKey::SubmoduleUnpushedCommits,
        ])));
        assert!(!forced(
            &worktree_plan(true).approve(&[RefusalKey::DirtyTree])
        ));
        assert!(!forced(&worktree_plan(false).approve(&[])));
    }

    #[test]
    fn a_print_only_plan_takes_no_claim() {
        let print = CleanPlan::only(Effect::PrintCommand {
            argv: vec!["gcloud".into()],
            then: "brot object mark-cleaned obj_1".into(),
        });
        assert!(!print.claims());
        assert!(CleanPlan::only(Effect::MarkOnly).claims());
    }

    #[test]
    fn item_paths_follow_the_layout_of_9_5() {
        let c = PlannedCapture {
            root: PathBuf::from("/u/tmp/job"),
            area: AreaKind::Central,
            area_dir: PathBuf::from("/db/quarantine"),
            machine_id: "m1".into(),
        };
        assert_eq!(
            c.item_path(ObjectId(9), QuarantineItemId(4)),
            PathBuf::from("/db/quarantine/m1/9/4/item/job")
        );
        assert_eq!(
            c.item_path_placeholder(ObjectId(9)),
            PathBuf::from("/db/quarantine/m1/9/<n>/item/job")
        );
    }
}
