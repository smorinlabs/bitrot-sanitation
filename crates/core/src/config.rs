//! Configuration: keys, defaults, layers, and the merge safety rules
//! (design §13; R5.1–R5.4).
//!
//! The facade finds and parses the files; this module only sees each
//! layer's already-parsed table (TOML read into a JSON value) and applies
//! every rule: known keys, value checks, precedence, and which layer may set
//! what. Adding a key means adding a field, its default, and one arm in the
//! section's `apply` function.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::error::{BrotError, ErrorCode};
use crate::rules::{
    self, CaptureRuleAction, CloseRuleAction, CustomCaptureRule, CustomCloseRule,
    CustomGuardAction, CustomGuardRule, CustomGuardTarget, CustomLocatorSource, GuardRuleAction,
    MAX_CUSTOM_FLAGS, MAX_CUSTOM_PREFIX_TOKENS, MAX_CUSTOM_RULES, MAX_CUSTOM_TEXT_BYTES,
    MAX_CUSTOM_TOKEN_BYTES, RuleDefault, RuleFamily,
};

/// Where a configuration table came from, lowest precedence first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Layer {
    /// One of `$XDG_CONFIG_DIRS/brot/brot_config.toml`.
    System,
    /// `$XDG_CONFIG_HOME/brot/brot_config.toml`, or the file `--config` /
    /// `BROT_CONFIG` names in its place.
    User,
    /// The nearest `.brot/brot_config.toml` inside the repository.
    Project,
}

impl Layer {
    /// The name used in messages.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Layer::System => "system",
            Layer::User => "user",
            Layer::Project => "project",
        }
    }
}

/// One parsed configuration file.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerTable {
    /// Which layer it is.
    pub layer: Layer,
    /// Its path, for messages and `config view --show-origin`.
    pub origin: String,
    /// The parsed document.
    pub table: Value,
}

/// Evaluation triggers (FR-STAT-5; design §8.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Trigger {
    /// `brot doctor`, `brot blocker evaluate`, and the re-check inside clean.
    OnDemand,
    /// The detached child the session-start hook spawns (FR-STAT-6).
    SessionStart,
}

impl Trigger {
    /// The configuration spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Trigger::OnDemand => "on-demand",
            Trigger::SessionStart => "session-start",
        }
    }
}

/// `delete.mode` and `[delete.mode-by-type]` values (design §9.5; P05, P23).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeleteMode {
    /// Move a local file or directory into the quarantine area.
    Quarantine,
    /// Move a local file or directory to the platform trash.
    Trash,
    /// Delete outright (after verified capture for files/dirs; no backup ref for worktrees/branches).
    Hard,
    /// Archive a linked worktree (HEAD backup ref, staged/unstaged patches, untracked files except ignored ones) before removing it.
    Archive,
    /// Delete a local branch, remote branch, or linked worktree while retaining a `refs/brot/backup/<id>/<n>` ref for restore.
    BackupRef,
    /// Print the leased push command for a remote branch without executing it (P31; takes no claim).
    Print,
    /// Close an open pull request without deleting its remote head branch.
    Close,
}

impl DeleteMode {
    /// Parse a delete mode spelling.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "quarantine" => Some(DeleteMode::Quarantine),
            "trash" => Some(DeleteMode::Trash),
            "hard" => Some(DeleteMode::Hard),
            "archive" => Some(DeleteMode::Archive),
            "backup-ref" => Some(DeleteMode::BackupRef),
            "print" => Some(DeleteMode::Print),
            "close" => Some(DeleteMode::Close),
            _ => None,
        }
    }

    /// Valid modes for a given object type key (`None` when the type has no
    /// selectable delete mode).
    #[must_use]
    pub fn allowed_for_type(type_key: &str) -> Option<&'static [Self]> {
        match type_key {
            "file" | "directory" => {
                Some(&[DeleteMode::Quarantine, DeleteMode::Trash, DeleteMode::Hard])
            }
            "worktree" => Some(&[DeleteMode::Archive, DeleteMode::BackupRef, DeleteMode::Hard]),
            "branch" => Some(&[DeleteMode::BackupRef, DeleteMode::Hard]),
            "remote-branch" => Some(&[DeleteMode::BackupRef, DeleteMode::Print, DeleteMode::Hard]),
            "pr" => Some(&[DeleteMode::Close]),
            _ => None,
        }
    }

    /// The spelling in configuration, on the command line and in
    /// `clean_claims.mode` (design §3.2). `Print` never creates a claim row.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            DeleteMode::Quarantine => "quarantine",
            DeleteMode::Trash => "trash",
            DeleteMode::Hard => "hard",
            DeleteMode::Archive => "archive",
            DeleteMode::BackupRef => "backup-ref",
            DeleteMode::Print => "print",
            DeleteMode::Close => "close",
        }
    }
}

impl std::str::FromStr for DeleteMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| {
            format!(
                "'{s}' is not a delete mode (quarantine, trash, hard, archive, backup-ref, print, close)"
            )
        })
    }
}

impl std::fmt::Display for DeleteMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A duration key: the text as written and its length, days counted as
/// 24 hours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurationValue {
    /// As written, for example `14d`.
    pub text: String,
    /// The length.
    pub duration: jiff::SignedDuration,
}

impl DurationValue {
    /// Parse a duration the way configuration does (`6h`, `14d`), for a
    /// command-line flag (`quarantine purge --older-than`).
    ///
    /// # Errors
    /// `BROT201` when the text is not a duration.
    pub fn from_flag(text: &str) -> Result<Self, crate::BrotError> {
        Self::parse(text).map_err(|why| crate::BrotError::new(crate::ErrorCode::Usage, why))
    }

    fn parse(text: &str) -> Result<Self, String> {
        let span: jiff::Span = text
            .parse()
            .map_err(|_| format!("'{text}' is not a duration (for example 6h or 14d)"))?;
        let duration = span
            .to_duration(jiff::SpanRelativeTo::days_are_24_hours())
            .map_err(|_| format!("'{text}' is not a duration (for example 6h or 14d)"))?;
        if duration.is_negative() {
            return Err(format!("'{text}' is negative"));
        }
        Ok(Self {
            text: text.to_owned(),
            duration,
        })
    }

    fn default_of(text: &str) -> Self {
        Self::parse(text).unwrap_or(Self {
            text: text.to_owned(),
            duration: jiff::SignedDuration::ZERO,
        })
    }
}

/// `delete.auto-purge` modes (design §9.5, §13; P29; Q5.A).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AutoPurgeMode {
    /// Print one concise notice line to `stderr` (and emit `maintenance_due: true`
    /// in JSON) when quarantine has work ready to purge. Default under Q5.A.
    #[default]
    Notify,
    /// Opt-in: opportunistically spawn a detached background purge after eligible
    /// write CLI commands (`background` accepted as a compatibility alias).
    OnWrite,
    /// Never auto-purge or emit quarantine notices; only explicit `brot quarantine purge` / `brot maintain` acts.
    Off,
}

impl AutoPurgeMode {
    /// Parse a `delete.auto-purge` mode spelling (`background` aliases `on-write`).
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "notify" => Some(Self::Notify),
            "on-write" | "background" => Some(Self::OnWrite),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// The canonical kebab-case spelling in configuration and JSON output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Notify => "notify",
            Self::OnWrite => "on-write",
            Self::Off => "off",
        }
    }
}

impl std::str::FromStr for AutoPurgeMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| {
            format!("'{s}' is not an auto-purge mode (notify, on-write, off; alias: background)")
        })
    }
}

impl std::fmt::Display for AutoPurgeMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A byte-size configuration key (for example `delete.quarantine-max-size`):
/// the text as written and its parsed limit in bytes (`None` when disabled by
/// `0` or `unlimited`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ByteSizeValue {
    /// As written, for example `10GiB`, `500MiB`, `0`, or `unlimited`.
    pub text: String,
    /// Positive byte limit, or `None` when size-cap eviction is disabled.
    pub bytes: Option<u64>,
}

impl ByteSizeValue {
    /// Parse a byte size string (`B`, `KiB`/`KB`, `MiB`/`MB`, `GiB`/`GB`,
    /// `TiB`/`TB`, plain integer bytes, `0`, or `unlimited`).
    ///
    /// # Errors
    /// Returns a human-readable explanation on malformed, negative, or
    /// overflowing inputs.
    pub fn parse(text: &str) -> Result<Self, String> {
        const HINT: &str =
            "use B, KiB/KB, MiB/MB, GiB/GB, TiB/TB, 0, or unlimited (for example 10GiB)";
        if text.is_empty() || text.trim() != text {
            return Err(format!("'{text}' is not a byte size ({HINT})"));
        }
        if text.eq_ignore_ascii_case("unlimited") {
            return Ok(Self {
                text: text.to_owned(),
                bytes: None,
            });
        }
        let split = text
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(text.len());
        let (num, unit) = text.split_at(split);
        if num.is_empty() {
            return Err(format!("'{text}' is not a byte size ({HINT})"));
        }
        let mult: u128 = match unit {
            "" | "B" | "b" => 1,
            "KiB" | "kib" | "Ki" | "ki" => 1024,
            "MiB" | "mib" | "Mi" | "mi" => 1024_u128.pow(2),
            "GiB" | "gib" | "Gi" | "gi" => 1024_u128.pow(3),
            "TiB" | "tib" | "Ti" | "ti" => 1024_u128.pow(4),
            "KB" | "kb" | "kB" => 1_000,
            "MB" | "mb" => 1_000_u128.pow(2),
            "GB" | "gb" => 1_000_u128.pow(3),
            "TB" | "tb" => 1_000_u128.pow(4),
            _ => return Err(format!("'{text}' is not a byte size ({HINT})")),
        };
        let total: u128 = if let Some((whole, frac)) = num.split_once('.') {
            if whole.is_empty()
                || frac.is_empty()
                || frac.contains('.')
                || frac.len() > 9
                || mult == 1
            {
                return Err(format!("'{text}' is not a byte size ({HINT})"));
            }
            let w: u128 = whole
                .parse()
                .map_err(|_| format!("'{text}' is not a byte size ({HINT})"))?;
            let f: u128 = frac
                .parse()
                .map_err(|_| format!("'{text}' is not a byte size ({HINT})"))?;
            let denom = 10_u128.pow(u32::try_from(frac.len()).unwrap_or(0));
            let whole_bytes = w
                .checked_mul(mult)
                .ok_or_else(|| format!("'{text}' overflows maximum byte size"))?;
            let frac_bytes = f
                .checked_mul(mult)
                .ok_or_else(|| format!("'{text}' overflows maximum byte size"))?
                / denom;
            whole_bytes
                .checked_add(frac_bytes)
                .ok_or_else(|| format!("'{text}' overflows maximum byte size"))?
        } else {
            let w: u128 = num
                .parse()
                .map_err(|_| format!("'{text}' is not a byte size ({HINT})"))?;
            w.checked_mul(mult)
                .ok_or_else(|| format!("'{text}' overflows maximum byte size"))?
        };
        let total_u64 = u64::try_from(total)
            .ok()
            .filter(|&v| v <= i64::MAX as u64)
            .ok_or_else(|| format!("'{text}' overflows maximum byte size"))?;
        Ok(Self {
            text: text.to_owned(),
            bytes: (total_u64 > 0).then_some(total_u64),
        })
    }

    fn default_of(text: &str) -> Self {
        Self::parse(text).unwrap_or(Self {
            text: text.to_owned(),
            bytes: None,
        })
    }
}

/// Format a byte count using binary IEC units (`B`, `KiB`, `MiB`, `GiB`, `TiB`)
/// with deterministic integer rounding.
#[must_use]
pub fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    const TIB: u64 = 1024 * 1024 * 1024 * 1024;
    if bytes < KIB {
        return format!("{bytes} B");
    }
    let (unit, label) = if bytes < MIB {
        (KIB, "KiB")
    } else if bytes < GIB {
        (MIB, "MiB")
    } else if bytes < TIB {
        (GIB, "GiB")
    } else {
        (TIB, "TiB")
    };
    let tenths = (u128::from(bytes) * 10 + u128::from(unit) / 2) / u128::from(unit);
    let whole = tenths / 10;
    let frac = tenths % 10;
    if frac == 0 || whole >= 100 {
        format!("{whole} {label}")
    } else {
        format!("{whole}.{frac} {label}")
    }
}

/// `clean.policy` values (design §9, §13; P22, T4 C-2/SK-17/DEP-14).
///
/// Ordered strictly from most confirmation required to most autonomous:
/// `ConfirmEach < ConfirmBatch < AutoLowRisk < Auto < Direct`.
/// A project config file may tighten policy (smaller or equal) and must not
/// loosen it past the effective user/system/default layer (`BROT203`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CleanPolicy {
    /// Every object clean requires explicit individual confirmation.
    ConfirmEach,
    /// One explicit confirmation covers the run or batch.
    ConfirmBatch,
    /// Low-risk items may clean autonomously; soft-risk items require confirmation.
    AutoLowRisk,
    /// Default (D-3): clean items and explicitly overridden soft-risk items may
    /// clean autonomously without a TTY, prompting at a TTY unless `--yes`.
    #[default]
    Auto,
    /// Skip confirmation prompts (even at a TTY) when checks pass or are
    /// explicitly overridden; hard stops are never bypassed.
    Direct,
}

impl CleanPolicy {
    /// Every policy value, from strictest to most autonomous.
    pub const ALL: &'static [CleanPolicy] = &[
        CleanPolicy::ConfirmEach,
        CleanPolicy::ConfirmBatch,
        CleanPolicy::AutoLowRisk,
        CleanPolicy::Auto,
        CleanPolicy::Direct,
    ];

    fn parse(s: &str) -> Option<Self> {
        match s {
            "confirm-each" => Some(CleanPolicy::ConfirmEach),
            "confirm-batch" => Some(CleanPolicy::ConfirmBatch),
            "auto-low-risk" => Some(CleanPolicy::AutoLowRisk),
            "auto" => Some(CleanPolicy::Auto),
            "direct" => Some(CleanPolicy::Direct),
            _ => None,
        }
    }

    /// The configuration spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            CleanPolicy::ConfirmEach => "confirm-each",
            CleanPolicy::ConfirmBatch => "confirm-batch",
            CleanPolicy::AutoLowRisk => "auto-low-risk",
            CleanPolicy::Auto => "auto",
            CleanPolicy::Direct => "direct",
        }
    }
}

impl std::str::FromStr for CleanPolicy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| {
            format!(
                "'{s}' is not a cleanup policy (confirm-each, confirm-batch, auto-low-risk, auto, direct)"
            )
        })
    }
}

impl std::fmt::Display for CleanPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `clean.check-pr-merge` values (design §6.2, §9, §13; P30).
///
/// Ordered strictly from strictest (no network, local git checks only) to most
/// permissive: `Never < Auto`. A project config file may tighten (`auto -> never`)
/// or repeat the effective value, and must not loosen `never -> auto` (`BROT203`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckPrMerge {
    /// Never query GitHub during local-branch merge checks (zero `gh` calls).
    Never,
    /// Default: when local git checks report a branch unmerged and a GitHub
    /// remote is configured, query GitHub for a merged PR matching the exact
    /// local commit SHA.
    #[default]
    Auto,
}

impl CheckPrMerge {
    /// Every value, from strictest to most permissive.
    pub const ALL: &'static [CheckPrMerge] = &[CheckPrMerge::Never, CheckPrMerge::Auto];

    fn parse(s: &str) -> Option<Self> {
        match s {
            "never" => Some(CheckPrMerge::Never),
            "auto" => Some(CheckPrMerge::Auto),
            _ => None,
        }
    }

    /// The configuration spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            CheckPrMerge::Never => "never",
            CheckPrMerge::Auto => "auto",
        }
    }
}

impl std::str::FromStr for CheckPrMerge {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| format!("'{s}' is not a PR merge check mode (auto, never)"))
    }
}

impl std::fmt::Display for CheckPrMerge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `[clean]` (design §9, §13; P22, P30).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CleanConfig {
    /// `clean.policy`; default `auto`.
    pub policy: CleanPolicy,
    /// `clean.check-pr-merge`; default `auto`.
    pub check_pr_merge: CheckPrMerge,
}

/// `sweep.remote-branches` values (P36).
///
/// User/system only (`BROT203` in project config). Defaults to `auto`, which
/// enables Rung 4 hardened remote-branch cleanup during `brot sweep` unless
/// overridden by `--local-only` or `--offline`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SweepRemoteBranches {
    /// Default: auto-delete live merged remote branches in `brot sweep` when
    /// every Rung 4 hardening check passes (always `backup-ref` + lease).
    #[default]
    Auto,
    /// Opt out of live remote-branch deletion in `brot sweep` (still allows
    /// read-only reconciliation of already-deleted remote branches).
    Off,
}

impl SweepRemoteBranches {
    /// Parse a `sweep.remote-branches` spelling.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(Self::Auto),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// Canonical kebab-case spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
        }
    }
}

impl std::str::FromStr for SweepRemoteBranches {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
            .ok_or_else(|| format!("'{s}' is not a sweep.remote-branches mode (auto, off)"))
    }
}

impl std::fmt::Display for SweepRemoteBranches {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Default build-cache allow-list for gitignored worktree entries (`B1`; P36).
///
/// Entries ending with `/` match a directory (recursively verified for hidden
/// nested git repos, unreadable entries, and stateful files); entries without
/// `/` match exact basenames.
pub const DEFAULT_IGNORED_ALLOWLIST: &[&str] = &[
    "target/",
    "node_modules/",
    ".venv/",
    "__pycache__/",
    ".pytest_cache/",
    ".hypothesis/",
    ".mypy_cache/",
    ".ruff_cache/",
    ".import_linter_cache/",
    ".build/",
    ".DS_Store",
];

/// Default protected branch name globs refused by Rung 4 remote-branch sweep (P36).
pub const DEFAULT_PROTECTED_BRANCHES: &[&str] = &[
    "main",
    "master",
    "develop",
    "dev",
    "staging",
    "stage",
    "prod",
    "production",
    "release/*",
    "hotfix/*",
    "trunk",
    "gh-pages",
];

/// `[sweep]` (P36 front-door `brot status` and `brot sweep` safety controls).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SweepConfig {
    /// `sweep.remote-branches`; default `auto` (`UserOrSystemOnly`).
    pub remote_branches: SweepRemoteBranches,
    /// `sweep.ignored-allowlist`; default [`DEFAULT_IGNORED_ALLOWLIST`].
    /// Project config may only tighten to a subset of the effective baseline.
    pub ignored_allowlist: Vec<String>,
    /// `sweep.protected-branches`; default [`DEFAULT_PROTECTED_BRANCHES`].
    /// Extended across layers so defaults and user entries are never weakened.
    pub protected_branches: Vec<String>,
}

impl Default for SweepConfig {
    fn default() -> Self {
        Self {
            remote_branches: SweepRemoteBranches::Auto,
            ignored_allowlist: DEFAULT_IGNORED_ALLOWLIST
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            protected_branches: DEFAULT_PROTECTED_BRANCHES
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
        }
    }
}

impl SweepConfig {
    /// Whether `branch` (short name, without `refs/heads/`) matches any
    /// configured protected-branch glob.
    #[must_use]
    pub fn is_protected_branch(&self, branch: &str) -> bool {
        let short = branch.strip_prefix("refs/heads/").unwrap_or(branch);
        self.protected_branches
            .iter()
            .any(|pat| glob_match(pat, short))
    }

    /// Return the first configured protected-branch glob matching `branch`.
    #[must_use]
    pub fn matched_protected_glob(&self, branch: &str) -> Option<&str> {
        let short = branch.strip_prefix("refs/heads/").unwrap_or(branch);
        self.protected_branches
            .iter()
            .find(|pat| glob_match(pat, short))
            .map(String::as_str)
    }
}

/// Deterministic wildcard matcher supporting `*` (any sequence of chars) and
/// `?` (any single char) in O(pattern * text) time with no backtracking blowup.
#[must_use]
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Hard-forbidden database filename suffixes matched strictly at the end of a
/// basename so hashed JS/TS chunks like `startVitestModuleRunner.DB-7oCpn.js`
/// are never misclassified as databases while real SQLite/DB files and their
/// WAL/SHM/journal/backup sidecars always stay blocked.
const FORBIDDEN_DB_SUFFIXES: &[&str] = &[
    ".db",
    ".db-wal",
    ".db-shm",
    ".db-journal",
    ".db-bak",
    ".db.bak",
    ".sqlite",
    ".sqlite2",
    ".sqlite3",
    ".sqlite-wal",
    ".sqlite-shm",
    ".sqlite-journal",
    ".sqlite-bak",
    ".sqlite.bak",
    ".sqlite2-wal",
    ".sqlite2-shm",
    ".sqlite2-journal",
    ".sqlite2-bak",
    ".sqlite2.bak",
    ".sqlite3-wal",
    ".sqlite3-shm",
    ".sqlite3-journal",
    ".sqlite3-bak",
    ".sqlite3.bak",
];

/// Whether a single filename (basename) matches a hard-forbidden stateful file
/// pattern that `B1` must never allow-list or silently delete (`.env*`,
/// `*.sqlite*`, `*.db`, `*.db-{wal,shm,journal,bak}`, `*.pem`).
#[must_use]
pub fn is_forbidden_stateful_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with(".env")
        || lower.ends_with(".pem")
        || FORBIDDEN_DB_SUFFIXES
            .iter()
            .any(|suffix| lower.ends_with(suffix))
}

/// Whether an ignored-allowlist pattern is invalid or attempts to allow-list a
/// hard-forbidden stateful file or catch-all wildcard.
fn validate_ignored_allowlist_entry(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed != raw {
        return Err(format!("'{raw}' must be a non-empty trimmed path pattern"));
    }
    if raw.chars().any(char::is_control) {
        return Err(format!("'{raw}' must not contain control characters"));
    }
    if raw.starts_with('/') || raw.starts_with('~') {
        return Err(format!("'{raw}' must be relative to the worktree root"));
    }
    let clean = raw.trim_end_matches('/');
    if clean.is_empty()
        || clean == "."
        || clean == "*"
        || clean == "**"
        || clean.contains('*')
        || clean.contains('?')
        || clean
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(format!(
            "'{raw}' must be a concrete relative file or directory name without wildcards or '..'"
        ));
    }
    if clean.split('/').any(is_forbidden_stateful_name) {
        return Err(format!(
            "'{raw}' matches a hard-forbidden stateful file pattern (.env*, *.sqlite*, *.db, *.pem)"
        ));
    }
    Ok(raw.to_owned())
}

fn is_allowlist_subset_of(candidate: &str, baseline: &[String]) -> bool {
    baseline.iter().any(|base| {
        if base == candidate {
            return true;
        }
        // A narrower path beneath an allow-listed directory (e.g. `target/debug/`
        // under `target/`) is strictly tighter.
        base.ends_with('/') && candidate.starts_with(base.as_str())
    })
}

/// `guard.mode` values (design §10, §13; P24, FR-HOOK-16/Q-GUARD).
///
/// Ordered strictly from least strict to most strict: `Off < Warn < Block`.
/// A project config file may tighten guard mode (greater or equal:
/// `off -> warn -> block`) and must not weaken it below the effective
/// user/system/default layer (`BROT203`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum GuardMode {
    /// Default: preserve v1 pass-through behavior (`ignored` / no output; `{}` on Antigravity).
    #[default]
    Off,
    /// Detect raw destructive shell commands targeting tracked objects or
    /// deny-listed paths and emit a non-blocking harness-native warning.
    Warn,
    /// Emit the harness-native pre-tool deny/block JSON envelope while keeping
    /// exit code 0 (`FR-HOOK-8`) and staying fail-open on DB/config errors.
    Block,
}

impl GuardMode {
    /// Every guard mode value, from least strict to strictest.
    pub const ALL: &'static [GuardMode] = &[GuardMode::Off, GuardMode::Warn, GuardMode::Block];

    fn parse(s: &str) -> Option<Self> {
        match s {
            "off" => Some(GuardMode::Off),
            "warn" => Some(GuardMode::Warn),
            "block" => Some(GuardMode::Block),
            _ => None,
        }
    }

    /// The configuration spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            GuardMode::Off => "off",
            GuardMode::Warn => "warn",
            GuardMode::Block => "block",
        }
    }
}

impl std::str::FromStr for GuardMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| format!("'{s}' is not a guard mode (off, warn, block)"))
    }
}

impl std::fmt::Display for GuardMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `[guard]` (design §10, §13; P24 + central rule registry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardConfig {
    /// Master kill switch (`guard.enabled`; default `true`). When `false`, ALL
    /// pre-tool guards are unconditionally off (zero-spawn fast path), even if
    /// `guard.mode` or `[guard.rules]` enables individual rules.
    pub enabled: bool,
    /// Baseline guard mode (`guard.mode`; default `off`).
    pub mode: GuardMode,
    /// Per-rule severity overrides (`[guard.rules]`), keyed by
    /// [`crate::rules::RuleSpec::config_key`] or `custom.<name>`.
    pub rules: BTreeMap<String, GuardRuleAction>,
    /// User-defined pre-tool guard rules (`[[guard.custom-rules]]`).
    pub custom_rules: Vec<CustomGuardRule>,
}

impl Default for GuardConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: GuardMode::Off,
            rules: BTreeMap::new(),
            custom_rules: Vec::new(),
        }
    }
}

impl GuardConfig {
    /// Whether any pre-tool guard rule can fire under this configuration.
    /// When `false`, `pre-tool` takes the zero-spawn fast path.
    #[must_use]
    pub fn is_active(&self) -> bool {
        if !self.enabled {
            return false;
        }
        self.mode != GuardMode::Off
            || self.rules.values().any(|a| *a != GuardRuleAction::Ignore)
            || self
                .custom_rules
                .iter()
                .any(|r| self.effective_custom_rule(&r.config_key) != GuardRuleAction::Ignore)
    }

    /// Find a user-defined guard rule by code (`UG101`), full ID
    /// (`guard.custom.<name>`), config key (`custom.<name>`), or short `<name>`.
    #[must_use]
    pub fn find_custom_rule(&self, key_or_code: &str) -> Option<&CustomGuardRule> {
        self.custom_rules
            .iter()
            .find(|r| r.code.eq_ignore_ascii_case(key_or_code))
            .or_else(|| {
                self.custom_rules.iter().find(|r| {
                    r.id == key_or_code || r.config_key == key_or_code || r.name == key_or_code
                })
            })
    }

    /// Effective action for a user-defined guard rule identified by code, ID,
    /// config key (`custom.<name>`), or `<name>`.
    #[must_use]
    pub fn effective_custom_rule(&self, key_or_code: &str) -> GuardRuleAction {
        if !self.enabled {
            return GuardRuleAction::Ignore;
        }
        let Some(rule) = self.find_custom_rule(key_or_code) else {
            return GuardRuleAction::Ignore;
        };
        if let Some(&overridden) = self.rules.get(&rule.config_key) {
            return overridden;
        }
        match rule.default_action {
            CustomGuardAction::Inherit => match self.mode {
                GuardMode::Off => GuardRuleAction::Ignore,
                GuardMode::Warn => GuardRuleAction::Warn,
                GuardMode::Block => GuardRuleAction::Block,
            },
            CustomGuardAction::Ignore => GuardRuleAction::Ignore,
            CustomGuardAction::Warn => GuardRuleAction::Warn,
            CustomGuardAction::Block => GuardRuleAction::Block,
        }
    }

    /// Effective action for a guard rule identified by its short `config_key`,
    /// fixed code (`"G104"` / `"g104"`), or full ID (`"guard.git-push-delete"`).
    #[must_use]
    pub fn effective_rule(&self, key_or_code: &str) -> GuardRuleAction {
        if !self.enabled {
            return GuardRuleAction::Ignore;
        }
        let spec = rules::find_by_family_key(RuleFamily::Guard, key_or_code);
        let canonical = spec.map_or(key_or_code, |r| r.config_key);
        if let Some(&overridden) = self.rules.get(canonical) {
            return overridden;
        }
        let baseline = match self.mode {
            GuardMode::Off => GuardRuleAction::Ignore,
            GuardMode::Warn => GuardRuleAction::Warn,
            GuardMode::Block => GuardRuleAction::Block,
        };
        match spec.map(|r| r.default_state) {
            Some(RuleDefault::GuardInherit) | None => baseline,
            Some(RuleDefault::GuardWhenActive(action)) => {
                if self.mode == GuardMode::Off {
                    GuardRuleAction::Ignore
                } else {
                    action
                }
            }
            Some(_) => baseline,
        }
    }
}

/// `[evaluate]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvaluateConfig {
    /// `evaluate.triggers`; default `["on-demand", "session-start"]`.
    pub triggers: Vec<Trigger>,
}

/// `[delete]` (design §9.5, §13; P05, P23, P28, P29).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteConfig {
    /// `delete.mode`; default `quarantine`.
    pub mode: DeleteMode,
    /// `delete.quarantine-retention`; default `14d`.
    pub quarantine_retention: DurationValue,
    /// `delete.quarantine-max-size`; default `10GiB` (`None` when `0` / `unlimited`).
    pub quarantine_max_size: ByteSizeValue,
    /// `delete.auto-purge`; default `notify` (`Q5.A`).
    pub auto_purge: AutoPurgeMode,
    /// `delete.notify-when-non-tty`; default `false`.
    pub notify_when_non_tty: bool,
    /// `[delete.mode-by-type]`: type key to mode.
    pub mode_by_type: BTreeMap<String, DeleteMode>,
}

/// `[deny]` (parsed now; its effects arrive in P05).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DenyConfig {
    /// `deny.paths`, concatenated across layers.
    pub paths: Vec<String>,
    /// `deny.prefixes`, concatenated across layers.
    pub prefixes: Vec<String>,
    /// `deny.unprotect`, from user and system files only.
    pub unprotect: Vec<String>,
}

/// One `recognize.cloud` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CloudRecognizer {
    /// The argv prefix to match.
    pub pattern: Vec<String>,
    /// The cloud resource type it registers.
    #[serde(rename = "type")]
    pub type_: String,
}

/// Shell-command normalization options (`[recognize.parse]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ParseConfig {
    /// Recognize absolute-path `git` / `gh` invocations (`/usr/bin/git`).
    pub abs_bin_path: bool,
    /// Unwrap `sh -c '...'` / `bash -lc '...'` wrappers (depth <= 4).
    pub shell_wrapper: bool,
    /// Allow trailing `hint:` blocks, `gh` upgrade notices, and filter pipes after `gh pr create`.
    pub pr_trailing_hint: bool,
    /// Carry `cd <dir>` across newlines when `set -e` / `set -o errexit` is active.
    pub multiline_errexit_cd: bool,
    /// Propagate same-command literal `NAME=value` assignments into `$NAME` / `${NAME}`.
    pub static_var_assign: bool,
    /// Carry `cd <dir>` across `;` and newlines without requiring `set -e`.
    pub seq_cd: bool,
    /// Strip transparent wrappers (`env`, `command`, `timeout`, `sudo`) and recover after subshells.
    pub cmd_wrappers: bool,
}

impl Default for ParseConfig {
    fn default() -> Self {
        Self {
            abs_bin_path: true,
            shell_wrapper: true,
            pr_trailing_hint: true,
            multiline_errexit_cd: true,
            static_var_assign: true,
            seq_cd: true,
            cmd_wrappers: true,
        }
    }
}

impl ParseConfig {
    /// Strict v0.4-compatible parser options (all extended normalizers disabled).
    #[must_use]
    pub const fn strict() -> Self {
        Self {
            abs_bin_path: false,
            shell_wrapper: false,
            pr_trailing_hint: false,
            multiline_errexit_cd: false,
            static_var_assign: false,
            seq_cd: false,
            cmd_wrappers: false,
        }
    }

    /// Look up one parse option by its registry `config_key`, fixed code (`"P101"`), or full ID.
    #[must_use]
    pub fn get(&self, key_or_code: &str) -> Option<bool> {
        let canonical = rules::find_by_family_key(RuleFamily::Parse, key_or_code)
            .map_or(key_or_code, |r| r.config_key);
        match canonical {
            "abs-bin-path" => Some(self.abs_bin_path),
            "shell-wrapper" => Some(self.shell_wrapper),
            "pr-trailing-hint" => Some(self.pr_trailing_hint),
            "multiline-errexit-cd" => Some(self.multiline_errexit_cd),
            "static-var-assign" => Some(self.static_var_assign),
            "seq-cd" => Some(self.seq_cd),
            "cmd-wrappers" => Some(self.cmd_wrappers),
            _ => None,
        }
    }
}

/// `[recognize]` (hook recognizers; P04/P06 + central rule registry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecognizeConfig {
    /// Master switch (`recognize.enabled`; default `true`). When `false`, all
    /// auto-capture rules are turned off.
    pub enabled: bool,
    /// `recognize.file-exclude-prefixes`.
    pub file_exclude_prefixes: Vec<String>,
    /// `recognize.cloud`.
    pub cloud: Vec<CloudRecognizer>,
    /// Per-rule auto-capture overrides (`[recognize.rules]`).
    pub rules: BTreeMap<String, CaptureRuleAction>,
    /// User-defined post-tool capture/hint rules (`[[recognize.custom-rules]]`).
    pub custom_rules: Vec<CustomCaptureRule>,
    /// Shell parser normalization toggles (`[recognize.parse]`).
    pub parse: ParseConfig,
}

impl Default for RecognizeConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            file_exclude_prefixes: Vec::new(),
            cloud: Vec::new(),
            rules: BTreeMap::new(),
            custom_rules: Vec::new(),
            parse: ParseConfig::default(),
        }
    }
}

impl RecognizeConfig {
    /// Find a user-defined capture rule by code (`UC101`), full ID
    /// (`capture.custom.<name>`), config key (`custom.<name>`), or short `<name>`.
    #[must_use]
    pub fn find_custom_rule(&self, key_or_code: &str) -> Option<&CustomCaptureRule> {
        self.custom_rules
            .iter()
            .find(|r| r.code.eq_ignore_ascii_case(key_or_code))
            .or_else(|| {
                self.custom_rules.iter().find(|r| {
                    r.id == key_or_code || r.config_key == key_or_code || r.name == key_or_code
                })
            })
    }

    /// Effective action for a user-defined capture rule.
    #[must_use]
    pub fn effective_custom_rule(&self, key_or_code: &str) -> CaptureRuleAction {
        if !self.enabled {
            return CaptureRuleAction::Off;
        }
        let Some(rule) = self.find_custom_rule(key_or_code) else {
            return CaptureRuleAction::Off;
        };
        if let Some(&overridden) = self.rules.get(&rule.config_key) {
            return overridden;
        }
        rule.default_action
    }
    /// Effective action for a capture rule identified by its short `config_key`,
    /// fixed code (`"C101"` / `"c101"`), or full ID (`"capture.git-worktree-add"`).
    #[must_use]
    pub fn effective_rule(&self, key_or_code: &str) -> CaptureRuleAction {
        if !self.enabled {
            return CaptureRuleAction::Off;
        }
        let spec = rules::find_by_family_key(RuleFamily::Capture, key_or_code);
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

/// `[close]` (post-tool non-blocking auto-close capture).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseConfig {
    /// Master switch (`close.enabled`; default `true`). When `false`, all
    /// auto-close capture rules are turned off.
    pub enabled: bool,
    /// Per-rule auto-close overrides (`[close.rules]`).
    pub rules: BTreeMap<String, CloseRuleAction>,
    /// User-defined post-tool auto-close rules (`[[close.custom-rules]]`).
    pub custom_rules: Vec<CustomCloseRule>,
}

impl Default for CloseConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            rules: BTreeMap::new(),
            custom_rules: Vec::new(),
        }
    }
}

impl CloseConfig {
    /// Whether any auto-close rule can fire under this configuration.
    #[must_use]
    pub fn is_active(&self) -> bool {
        if !self.enabled {
            return false;
        }
        rules::rules_in_family(RuleFamily::Close)
            .any(|r| self.effective_rule(r.config_key) == CloseRuleAction::On)
            || self
                .custom_rules
                .iter()
                .any(|r| self.effective_custom_rule(&r.config_key) == CloseRuleAction::On)
    }

    /// Find a user-defined close rule by code (`UX101`), full ID
    /// (`close.custom.<name>`), config key (`custom.<name>`), or short `<name>`.
    #[must_use]
    pub fn find_custom_rule(&self, key_or_code: &str) -> Option<&CustomCloseRule> {
        self.custom_rules
            .iter()
            .find(|r| r.code.eq_ignore_ascii_case(key_or_code))
            .or_else(|| {
                self.custom_rules.iter().find(|r| {
                    r.id == key_or_code || r.config_key == key_or_code || r.name == key_or_code
                })
            })
    }

    /// Effective action for a user-defined close rule.
    #[must_use]
    pub fn effective_custom_rule(&self, key_or_code: &str) -> CloseRuleAction {
        if !self.enabled {
            return CloseRuleAction::Off;
        }
        let Some(rule) = self.find_custom_rule(key_or_code) else {
            return CloseRuleAction::Off;
        };
        if let Some(&overridden) = self.rules.get(&rule.config_key) {
            return overridden;
        }
        rule.default_action
    }

    /// Effective action for a built-in close rule identified by its short
    /// `config_key`, fixed code (`"X202"` / `"x202"`), or full ID (`"close.gh-pr-merge"`).
    #[must_use]
    pub fn effective_rule(&self, key_or_code: &str) -> CloseRuleAction {
        if !self.enabled {
            return CloseRuleAction::Off;
        }
        let spec = rules::find_by_family_key(RuleFamily::Close, key_or_code);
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

/// `reconcile.mode` modes (stderr notice + JSON hint vs opt-in on-write background vs off; Q5.A).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReconcileMode {
    /// Print one concise notice line to `stderr` (and emit `maintenance_due: true`
    /// in JSON) when unverified closes or past-SLA items need attention. Default under Q5.A.
    #[default]
    Notify,
    /// Opt-in: opportunistically spawn a detached background reconcile after eligible
    /// write CLI commands (`background` accepted as a compatibility alias).
    OnWrite,
    /// Never auto-reconcile or emit notices; only explicit `brot reconcile` / `brot maintain` acts.
    Off,
}

impl ReconcileMode {
    /// Parse a `reconcile.mode` spelling (`background` aliases `on-write`).
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "notify" => Some(Self::Notify),
            "on-write" | "background" => Some(Self::OnWrite),
            "off" => Some(Self::Off),
            _ => None,
        }
    }

    /// Canonical kebab-case spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Notify => "notify",
            Self::OnWrite => "on-write",
            Self::Off => "off",
        }
    }
}

impl std::str::FromStr for ReconcileMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| {
            format!("'{s}' is not a reconcile mode (notify, on-write, off; alias: background)")
        })
    }
}

impl std::fmt::Display for ReconcileMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An open-item SLA threshold (`reconcile.sla` or `[reconcile.sla-by-type]`):
/// either a positive duration (`14d`, `72h`) or disabled (`"0"` / `"off"`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlaDuration {
    /// As written (for example `14d`, `7d`, `0`, or `off`).
    pub text: String,
    /// Positive duration threshold, or `None` when disabled.
    pub duration: Option<jiff::SignedDuration>,
}

impl SlaDuration {
    /// Parse an SLA threshold (`14d`, `48h`, `0`, or `off`).
    ///
    /// # Errors
    /// Returns an explanation on invalid or negative inputs.
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.eq_ignore_ascii_case("off") || text == "0" {
            return Ok(Self {
                text: text.to_owned(),
                duration: None,
            });
        }
        let d = DurationValue::parse(text)?;
        Ok(Self {
            text: text.to_owned(),
            duration: (!d.duration.is_zero()).then_some(d.duration),
        })
    }

    fn default_of(text: &str) -> Self {
        Self::parse(text).unwrap_or(Self {
            text: text.to_owned(),
            duration: None,
        })
    }

    /// Whether `candidate` is strictly tighter than or equal to `baseline`
    /// (`Some(shorter) <= Some(longer)`, and `Some(_)` is tighter than `None`).
    #[must_use]
    pub fn is_tighter_or_equal(&self, baseline: &Self) -> bool {
        match (self.duration, baseline.duration) {
            (Some(c), Some(b)) => c <= b,
            (Some(_), None) | (None, None) => true,
            (None, Some(_)) => false,
        }
    }
}

/// Valid type keys accepted under `[reconcile.sla-by-type]`.
pub const SLA_TYPE_KEYS: &[&str] = &[
    "file",
    "directory",
    "worktree",
    "branch",
    "remote-branch",
    "pr",
    "cloud",
    "custom",
];

/// `[reconcile]` (one-shot unverified-close verification, stale-open reconciliation,
/// detached background runner, and configurable open-item SLAs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileConfig {
    /// Background runner mode (`background` | `notify` | `off`; default `background`).
    pub mode: ReconcileMode,
    /// Whether `notify` mode emits its single `stderr` line when stderr is not a TTY.
    pub notify_when_non_tty: bool,
    /// Minimum cadence between background local open-item scans (`6h`).
    pub local_interval: DurationValue,
    /// Whether automatic/default reconcile may perform network checks (`gh`/remote git; default `true`, user/system-only).
    pub network: bool,
    /// Minimum cadence between background network open-item scans (`24h`).
    pub network_interval: DurationValue,
    /// Brief settle delay before verifying an `unverified` hook close (`1m`).
    pub verify_after: DurationValue,
    /// How long an `unverified` hook close stays eligible for automatic one-shot verification (`24h`).
    pub verify_window: DurationValue,
    /// Maximum network calls (`gh`/remote git) per reconcile run (`50`, valid `1..=500`).
    pub max_network_checks: u32,
    /// Global open-item SLA threshold (`14d`; `"0"` or `"off"` disables SLA alerts).
    pub sla: SlaDuration,
    /// Per-type SLA overrides (`[reconcile.sla-by-type]`).
    pub sla_by_type: BTreeMap<String, SlaDuration>,
}

impl Default for ReconcileConfig {
    fn default() -> Self {
        Self {
            mode: ReconcileMode::Notify,
            notify_when_non_tty: false,
            local_interval: DurationValue::default_of("6h"),
            network: true,
            network_interval: DurationValue::default_of("24h"),
            verify_after: DurationValue::default_of("1m"),
            verify_window: DurationValue::default_of("24h"),
            max_network_checks: 50,
            sla: SlaDuration::default_of("14d"),
            sla_by_type: BTreeMap::new(),
        }
    }
}

impl ReconcileConfig {
    /// Effective SLA for an object type (distinguishing remote branches from local branches).
    /// Returns `None` when the effective SLA is disabled (`"0"` / `"off"`).
    #[must_use]
    pub fn effective_sla(&self, type_key: &str, is_remote_branch: bool) -> Option<&SlaDuration> {
        let key = if type_key == "branch" && is_remote_branch {
            "remote-branch"
        } else {
            type_key
        };
        let entry = self.effective_sla_raw_for_key(key);
        entry.duration.is_some().then_some(entry)
    }

    /// Raw effective SLA (including disabled `"off"` / `"0"`) for a config
    /// `[reconcile.sla-by-type]` key, using `remote-branch -> branch -> sla`
    /// fallback consistently with [`Self::effective_sla`].
    #[must_use]
    pub fn effective_sla_raw_for_key(&self, key: &str) -> &SlaDuration {
        if key == "remote-branch" {
            self.sla_by_type
                .get("remote-branch")
                .or_else(|| self.sla_by_type.get("branch"))
                .unwrap_or(&self.sla)
        } else {
            self.sla_by_type.get(key).unwrap_or(&self.sla)
        }
    }
}

/// `[liveness]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LivenessConfig {
    /// `liveness.stale-after`; default `6h`.
    pub stale_after: DurationValue,
}

/// The effective configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// `[clean]`.
    pub clean: CleanConfig,
    /// `[sweep]`.
    pub sweep: SweepConfig,
    /// `[evaluate]`.
    pub evaluate: EvaluateConfig,
    /// `[guard]`.
    pub guard: GuardConfig,
    /// `[close]`.
    pub close: CloseConfig,
    /// `[reconcile]`.
    pub reconcile: ReconcileConfig,
    /// `[delete]`.
    pub delete: DeleteConfig,
    /// `[deny]`.
    pub deny: DenyConfig,
    /// `[recognize]`.
    pub recognize: RecognizeConfig,
    /// `[liveness]`.
    pub liveness: LivenessConfig,
    /// For each key a file set, the file that set it last (highest
    /// precedence). Keys left at their default are absent.
    pub origins: BTreeMap<String, String>,
    /// For each key a file set, the layer that set it last (highest
    /// precedence). Keys left at their default are absent.
    pub origin_layers: BTreeMap<String, Layer>,
    /// The files the load used, which the deny list protects (design §9.1
    /// stage 6); the facade's load fills it, [`resolve`] leaves it empty.
    pub sources: ConfigSources,
}

/// The configuration files one load used (design §13): one lookup, whose
/// result both the load and the deny list read (review M1, m1; P14).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConfigSources {
    /// Every system file, read or not.
    pub system: Vec<PathBuf>,
    /// The `--config` / `BROT_CONFIG` file, resolved against the working
    /// directory as the load read it.
    pub explicit: Option<PathBuf>,
    /// The project file the load read (`<dir>/.brot/brot_config.toml`).
    pub project: Option<PathBuf>,
}

impl ConfigSources {
    /// The project file's `.brot/` directory, when one was read.
    #[must_use]
    pub fn project_dir(&self) -> Option<&Path> {
        self.project.as_deref().and_then(Path::parent)
    }

    /// The paths the deny list protects as prefixes: every system file,
    /// the explicit file, and the project `.brot/` directory.
    #[must_use]
    pub fn protected(&self) -> Vec<PathBuf> {
        let mut out = self.system.clone();
        out.extend(self.explicit.clone());
        out.extend(self.project_dir().map(Path::to_path_buf));
        out
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            clean: CleanConfig::default(),
            sweep: SweepConfig::default(),
            evaluate: EvaluateConfig {
                triggers: vec![Trigger::OnDemand, Trigger::SessionStart],
            },
            guard: GuardConfig::default(),
            close: CloseConfig::default(),
            reconcile: ReconcileConfig::default(),
            delete: DeleteConfig {
                mode: DeleteMode::Quarantine,
                quarantine_retention: DurationValue::default_of("14d"),
                quarantine_max_size: ByteSizeValue::default_of("10GiB"),
                auto_purge: AutoPurgeMode::Notify,
                notify_when_non_tty: false,
                mode_by_type: BTreeMap::new(),
            },
            deny: DenyConfig::default(),
            recognize: RecognizeConfig::default(),
            liveness: LivenessConfig {
                stale_after: DurationValue::default_of("6h"),
            },
            origins: BTreeMap::new(),
            origin_layers: BTreeMap::new(),
            sources: ConfigSources::default(),
        }
    }
}

impl Config {
    /// Whether `trigger` is enabled.
    #[must_use]
    pub fn triggers_on(&self, trigger: Trigger) -> bool {
        self.evaluate.triggers.contains(&trigger)
    }

    /// Refuse `command`, which evaluates blockers through `trigger`, when
    /// `evaluate.triggers` does not include it (FR-STAT-5).
    ///
    /// # Errors
    /// `BROT203`, naming the key and the file that set it.
    pub fn require_trigger(&self, trigger: Trigger, command: &str) -> Result<(), BrotError> {
        if self.triggers_on(trigger) {
            return Ok(());
        }
        let origin = self
            .origins
            .get("evaluate.triggers")
            .map_or_else(|| "the configuration".to_owned(), Clone::clone);
        Err(BrotError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "evaluate.triggers does not include '{}', so {command} does not evaluate",
                trigger.as_str()
            ),
        )
        .with_hint(format!(
            "add \"{}\" to evaluate.triggers in {origin}",
            trigger.as_str()
        )))
    }
}

/// Merge `layers` (any order; sorted by [`Layer`] here, stable within a
/// layer, so pass system files least important first) over the defaults.
///
/// # Errors
/// `BROT203` for an unknown key, a wrong type or value, `scheduled`, or a
/// key the file's layer may not set.
pub fn resolve(layers: &[LayerTable]) -> Result<Config, BrotError> {
    let mut ordered: Vec<&LayerTable> = layers.iter().collect();
    ordered.sort_by_key(|l| l.layer);
    let mut config = Config::default();
    for l in ordered {
        apply_layer(&mut config, l)?;
    }
    if config.reconcile.verify_after.duration > config.reconcile.verify_window.duration {
        return Err(BrotError::new(
            ErrorCode::ConfigInvalid,
            format!(
                "reconcile.verify-after ({}) must not exceed reconcile.verify-window ({})",
                config.reconcile.verify_after.text, config.reconcile.verify_window.text
            ),
        ));
    }
    Ok(config)
}

/// The file being applied, for messages and origins.
struct Ctx<'a> {
    layer: Layer,
    origin: &'a str,
}

impl Ctx<'_> {
    fn invalid(&self, key: &str, why: impl std::fmt::Display) -> BrotError {
        BrotError::new(
            ErrorCode::ConfigInvalid,
            format!("{key} in {}: {why}", self.origin),
        )
        .with_hint("fix or remove the key in that file")
    }

    fn not_in_project(&self, key: &str, why: &str) -> Result<(), BrotError> {
        if self.layer == Layer::Project {
            return Err(BrotError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "{key} in {}: not allowed in a project config ({why})",
                    self.origin
                ),
            )
            .with_hint("set it in the user config instead, or remove it"));
        }
        Ok(())
    }

    fn table<'v>(
        &self,
        key: &str,
        v: &'v Value,
    ) -> Result<&'v serde_json::Map<String, Value>, BrotError> {
        v.as_object()
            .ok_or_else(|| self.invalid(key, "expected a table"))
    }

    fn string<'v>(&self, key: &str, v: &'v Value) -> Result<&'v str, BrotError> {
        v.as_str()
            .ok_or_else(|| self.invalid(key, "expected a string"))
    }

    fn strings(&self, key: &str, v: &Value) -> Result<Vec<String>, BrotError> {
        v.as_array()
            .ok_or_else(|| self.invalid(key, "expected an array of strings"))?
            .iter()
            .map(|s| {
                s.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| self.invalid(key, "expected an array of strings"))
            })
            .collect()
    }

    fn duration(&self, key: &str, v: &Value) -> Result<DurationValue, BrotError> {
        DurationValue::parse(self.string(key, v)?).map_err(|why| self.invalid(key, why))
    }

    fn byte_size(&self, key: &str, v: &Value) -> Result<ByteSizeValue, BrotError> {
        ByteSizeValue::parse(self.string(key, v)?).map_err(|why| self.invalid(key, why))
    }

    fn boolean(&self, key: &str, v: &Value) -> Result<bool, BrotError> {
        v.as_bool()
            .ok_or_else(|| self.invalid(key, "expected a boolean"))
    }

    fn mode_global(&self, key: &str, v: &Value) -> Result<DeleteMode, BrotError> {
        let s = self.string(key, v)?;
        let mode = DeleteMode::parse(s).filter(|m| {
            matches!(
                m,
                DeleteMode::Quarantine | DeleteMode::Trash | DeleteMode::Hard
            )
        });
        let mode = mode.ok_or_else(|| {
            self.invalid(
                key,
                format!(
                    "'{s}' is not a delete mode for files/directories (quarantine, trash, hard)"
                ),
            )
        })?;
        if mode == DeleteMode::Hard {
            self.not_in_project(key, "a cloned repository may not weaken deletion")?;
        }
        Ok(mode)
    }

    fn mode_for_type(&self, key: &str, type_key: &str, v: &Value) -> Result<DeleteMode, BrotError> {
        let Some(allowed) = DeleteMode::allowed_for_type(type_key) else {
            return Err(self.invalid(
                key,
                format!("'{type_key}' does not accept a selectable delete mode"),
            ));
        };
        let s = self.string(key, v)?;
        let mode = DeleteMode::parse(s).filter(|m| allowed.contains(m));
        let mode = mode.ok_or_else(|| {
            let names: Vec<&str> = allowed.iter().map(|m| m.as_str()).collect();
            self.invalid(
                key,
                format!(
                    "'{s}' is not a valid delete mode for '{type_key}' ({})",
                    names.join(", ")
                ),
            )
        })?;
        if mode == DeleteMode::Hard {
            self.not_in_project(key, "a cloned repository may not weaken deletion")?;
        }
        Ok(mode)
    }
}

fn apply_layer(config: &mut Config, l: &LayerTable) -> Result<(), BrotError> {
    let cx = Ctx {
        layer: l.layer,
        origin: &l.origin,
    };
    let root = l.table.as_object().ok_or_else(|| {
        BrotError::new(
            ErrorCode::ConfigInvalid,
            format!("{}: expected a table of sections", l.origin),
        )
    })?;
    for (section, v) in root {
        let table = cx.table(section, v)?;
        match section.as_str() {
            "clean" => apply_clean(config, &cx, table)?,
            "sweep" => apply_sweep(config, &cx, table)?,
            "evaluate" => apply_evaluate(config, &cx, table)?,
            "guard" => apply_guard(config, &cx, table)?,
            "close" => apply_close(config, &cx, table)?,
            "reconcile" => apply_reconcile(config, &cx, table)?,
            "delete" => apply_delete(config, &cx, table)?,
            "deny" => apply_deny(config, &cx, table)?,
            "recognize" => apply_recognize(config, &cx, table)?,
            "liveness" => apply_liveness(config, &cx, table)?,
            _ => return Err(cx.invalid(section, "unknown section")),
        }
    }
    Ok(())
}

type Table = serde_json::Map<String, Value>;

fn set_origin(config: &mut Config, cx: &Ctx<'_>, key: &str) {
    config.origins.insert(key.to_owned(), cx.origin.to_owned());
    config.origin_layers.insert(key.to_owned(), cx.layer);
}

fn apply_clean(config: &mut Config, cx: &Ctx<'_>, t: &Table) -> Result<(), BrotError> {
    for (k, v) in t {
        let key = format!("clean.{k}");
        match k.as_str() {
            "policy" => {
                let raw = cx.string(&key, v)?;
                let parsed = CleanPolicy::parse(raw).ok_or_else(|| {
                    cx.invalid(
                        &key,
                        format!(
                            "'{raw}' is not a cleanup policy (confirm-each, confirm-batch, auto-low-risk, auto, direct)"
                        ),
                    )
                })?;
                if cx.layer == Layer::Project && parsed > config.clean.policy {
                    return Err(BrotError::new(
                        ErrorCode::ConfigInvalid,
                        format!(
                            "{key} in {}: project config may not loosen clean.policy from '{}' to '{}'",
                            cx.origin,
                            config.clean.policy.as_str(),
                            parsed.as_str()
                        ),
                    )
                    .with_hint(
                        "choose a stricter policy in the project config, or set it in the user config instead",
                    ));
                }
                config.clean.policy = parsed;
            }
            "check-pr-merge" => {
                let raw = cx.string(&key, v)?;
                let parsed = CheckPrMerge::parse(raw).ok_or_else(|| {
                    cx.invalid(
                        &key,
                        format!("'{raw}' is not a PR merge check mode (auto, never)"),
                    )
                })?;
                if cx.layer == Layer::Project && parsed > config.clean.check_pr_merge {
                    return Err(BrotError::new(
                        ErrorCode::ConfigInvalid,
                        format!(
                            "{key} in {}: project config may not loosen clean.check-pr-merge from '{}' to '{}'",
                            cx.origin,
                            config.clean.check_pr_merge.as_str(),
                            parsed.as_str()
                        ),
                    )
                    .with_hint(
                        "use 'never' in the project config, or set 'auto' in the user config instead",
                    ));
                }
                config.clean.check_pr_merge = parsed;
            }
            _ => return Err(cx.invalid(&key, "unknown key")),
        }
        set_origin(config, cx, &key);
    }
    Ok(())
}

fn apply_sweep(config: &mut Config, cx: &Ctx<'_>, t: &Table) -> Result<(), BrotError> {
    let baseline_allowlist = config.sweep.ignored_allowlist.clone();
    for (k, v) in t {
        let key = format!("sweep.{k}");
        match k.as_str() {
            "remote-branches" => {
                cx.not_in_project(
                    &key,
                    "a cloned repository may not alter remote-branch sweep behavior",
                )?;
                let raw = cx.string(&key, v)?;
                let parsed = SweepRemoteBranches::parse(raw).ok_or_else(|| {
                    cx.invalid(
                        &key,
                        format!("'{raw}' is not a sweep.remote-branches mode (auto, off)"),
                    )
                })?;
                config.sweep.remote_branches = parsed;
            }
            "ignored-allowlist" => {
                let raw_list = cx.strings(&key, v)?;
                let mut next = Vec::with_capacity(raw_list.len());
                for raw in raw_list {
                    let entry = validate_ignored_allowlist_entry(&raw)
                        .map_err(|why| cx.invalid(&key, why))?;
                    if cx.layer == Layer::Project
                        && !is_allowlist_subset_of(&entry, &baseline_allowlist)
                    {
                        return Err(BrotError::new(
                            ErrorCode::ConfigInvalid,
                            format!(
                                "{key} in {}: project config may not widen sweep.ignored-allowlist with '{entry}'",
                                cx.origin
                            ),
                        )
                        .with_hint(
                            "project config may only tighten sweep.ignored-allowlist to a subset; add new cache patterns in the user config instead",
                        ));
                    }
                    if !next.contains(&entry) {
                        next.push(entry);
                    }
                }
                config.sweep.ignored_allowlist = next;
            }
            "protected-branches" => {
                for raw in cx.strings(&key, v)? {
                    if raw.is_empty() || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
                        return Err(cx.invalid(
                            &key,
                            format!("'{raw}' must be a non-empty branch glob without whitespace"),
                        ));
                    }
                    if !config.sweep.protected_branches.contains(&raw) {
                        config.sweep.protected_branches.push(raw);
                    }
                }
            }
            _ => return Err(cx.invalid(&key, "unknown key")),
        }
        set_origin(config, cx, &key);
    }
    Ok(())
}

fn apply_evaluate(config: &mut Config, cx: &Ctx<'_>, t: &Table) -> Result<(), BrotError> {
    for (k, v) in t {
        let key = format!("evaluate.{k}");
        match k.as_str() {
            "triggers" => {
                cx.not_in_project(&key, "a cloned repository may not cause network calls")?;
                let mut triggers = Vec::new();
                for name in cx.strings(&key, v)? {
                    let t = match name.as_str() {
                        "on-demand" => Trigger::OnDemand,
                        "session-start" => Trigger::SessionStart,
                        "scheduled" => {
                            return Err(cx.invalid(&key, "'scheduled' is not available in v1"));
                        }
                        other => {
                            return Err(cx.invalid(
                                &key,
                                format!(
                                    "'{other}' is not a trigger (on-demand, session-start, scheduled)"
                                ),
                            ));
                        }
                    };
                    if !triggers.contains(&t) {
                        triggers.push(t);
                    }
                }
                config.evaluate.triggers = triggers;
            }
            _ => return Err(cx.invalid(&key, "unknown key")),
        }
        set_origin(config, cx, &key);
    }
    Ok(())
}

fn apply_delete(config: &mut Config, cx: &Ctx<'_>, t: &Table) -> Result<(), BrotError> {
    for (k, v) in t {
        let key = format!("delete.{k}");
        match k.as_str() {
            "mode" => config.delete.mode = cx.mode_global(&key, v)?,
            "quarantine-retention" => {
                cx.not_in_project(&key, "a cloned repository may not shorten retention")?;
                config.delete.quarantine_retention = cx.duration(&key, v)?;
            }
            "quarantine-max-size" => {
                cx.not_in_project(
                    &key,
                    "a cloned repository may not change the quarantine size cap",
                )?;
                config.delete.quarantine_max_size = cx.byte_size(&key, v)?;
            }
            "auto-purge" => {
                cx.not_in_project(
                    &key,
                    "a cloned repository may not change auto-purge behavior",
                )?;
                let raw = cx.string(&key, v)?;
                config.delete.auto_purge = AutoPurgeMode::parse(raw).ok_or_else(|| {
                    cx.invalid(
                        &key,
                        format!("'{raw}' is not an auto-purge mode (notify, on-write, off; alias: background)"),
                    )
                })?;
            }
            "notify-when-non-tty" => {
                cx.not_in_project(
                    &key,
                    "a cloned repository may not change non-TTY stderr notices",
                )?;
                config.delete.notify_when_non_tty = cx.boolean(&key, v)?;
            }
            "mode-by-type" => {
                for (type_key, mode) in cx.table(&key, v)? {
                    let key = format!("{key}.{type_key}");
                    let parsed = cx.mode_for_type(&key, type_key, mode)?;
                    // A project config may not weaken a user/system `remote-branch = "print"`
                    // setting back to `backup-ref` (which triggers network calls and remote
                    // branch deletion, P31).
                    if type_key == "remote-branch"
                        && cx.layer == Layer::Project
                        && parsed == DeleteMode::BackupRef
                        && config.delete.mode_by_type.get("remote-branch")
                            == Some(&DeleteMode::Print)
                    {
                        return Err(BrotError::new(
                            ErrorCode::ConfigInvalid,
                            format!(
                                "{key} in {}: project config may not loosen remote-branch mode \
                                 from 'print' to 'backup-ref'",
                                cx.origin
                            ),
                        )
                        .with_hint(
                            "keep 'print' in the project config, or configure 'backup-ref' in the user config instead",
                        ));
                    }
                    config.delete.mode_by_type.insert(type_key.clone(), parsed);
                    set_origin(config, cx, &key);
                }
                continue;
            }
            _ => return Err(cx.invalid(&key, "unknown key")),
        }
        set_origin(config, cx, &key);
    }
    Ok(())
}

fn apply_deny(config: &mut Config, cx: &Ctx<'_>, t: &Table) -> Result<(), BrotError> {
    for (k, v) in t {
        let key = format!("deny.{k}");
        match k.as_str() {
            "paths" => config.deny.paths.extend(cx.strings(&key, v)?),
            "prefixes" => config.deny.prefixes.extend(cx.strings(&key, v)?),
            "unprotect" => {
                cx.not_in_project(&key, "only a user or system config may unprotect a path")?;
                config.deny.unprotect.extend(cx.strings(&key, v)?);
            }
            _ => return Err(cx.invalid(&key, "unknown key")),
        }
        set_origin(config, cx, &key);
    }
    Ok(())
}

fn apply_recognize(config: &mut Config, cx: &Ctx<'_>, t: &Table) -> Result<(), BrotError> {
    // Parse `custom-rules` before `rules` so `[recognize.rules]` can reference
    // custom rules declared in the same file regardless of TOML key order.
    if let Some(v) = t.get("custom-rules") {
        let key = "recognize.custom-rules";
        cx.not_in_project(
            key,
            "a cloned repository may not define custom capture rules",
        )?;
        config.recognize.custom_rules = parse_recognize_custom_rules(cx, key, v)?;
        // Prune lower-layer `[recognize.rules]` overrides belonging to replaced custom rules.
        let stale: Vec<String> = config
            .recognize
            .rules
            .keys()
            .filter(|k| rules::find_by_family_key(RuleFamily::Capture, k).is_none())
            .cloned()
            .collect();
        for k in stale {
            let full = format!("recognize.rules.{k}");
            config.recognize.rules.remove(&k);
            config.origins.remove(&full);
            config.origin_layers.remove(&full);
        }
        set_origin(config, cx, key);
    }
    for (k, v) in t {
        if k == "custom-rules" {
            continue;
        }
        let key = format!("recognize.{k}");
        match k.as_str() {
            "enabled" => {
                cx.not_in_project(&key, "a cloned repository may not toggle hook recognizers")?;
                config.recognize.enabled = cx.boolean(&key, v)?;
            }
            "file-exclude-prefixes" => {
                // Concatenated across layers, like `deny.prefixes`, so a
                // project file cannot empty the user's list (P04 review).
                for entry in cx.strings(&key, v)? {
                    if !(entry == "~" || entry.starts_with("~/") || entry.starts_with('/')) {
                        return Err(cx.invalid(
                            &key,
                            format!("'{entry}' is not an absolute path, ~ or ~/…"),
                        ));
                    }
                    config.recognize.file_exclude_prefixes.push(entry);
                }
            }
            "cloud" => {
                // Design §13 is silent; patterns are protected (P04).
                cx.not_in_project(&key, "a cloned repository may not add recognizers")?;
                let entries = v
                    .as_array()
                    .ok_or_else(|| cx.invalid(&key, "expected an array of tables"))?;
                let mut cloud = Vec::new();
                for entry in entries {
                    let e = cx.table(&key, entry)?;
                    let mut pattern = None;
                    let mut type_ = None;
                    for (field, fv) in e {
                        let fkey = format!("{key}.{field}");
                        match field.as_str() {
                            "pattern" => pattern = Some(cx.strings(&fkey, fv)?),
                            "type" => type_ = Some(cx.string(&fkey, fv)?.to_owned()),
                            _ => return Err(cx.invalid(&fkey, "unknown key")),
                        }
                    }
                    match (pattern, type_) {
                        (Some(pattern), Some(type_))
                            if !pattern.is_empty()
                                && !type_.is_empty()
                                && pattern.iter().all(|p| !p.is_empty()) =>
                        {
                            cloud.push(CloudRecognizer { pattern, type_ });
                        }
                        _ => {
                            return Err(
                                cx.invalid(&key, "each entry needs a non-empty pattern of non-empty words and a type")
                            );
                        }
                    }
                }
                config.recognize.cloud = cloud;
            }
            "rules" => {
                cx.not_in_project(&key, "a cloned repository may not alter capture rules")?;
                let table = cx.table(&key, v)?;
                let mut seen = std::collections::BTreeSet::new();
                for (rule_key, rv) in table {
                    let raw_full_key = format!("{key}.{rule_key}");
                    let (canonical_key, code_label, id_label, is_cloud_custom) = if let Some(spec) =
                        rules::find_by_family_key(RuleFamily::Capture, rule_key)
                    {
                        (
                            spec.config_key.to_owned(),
                            spec.code.to_owned(),
                            spec.id.to_owned(),
                            false,
                        )
                    } else if let Some(custom) = config.recognize.find_custom_rule(rule_key) {
                        (
                            custom.config_key.clone(),
                            custom.code.clone(),
                            custom.id.clone(),
                            custom.object_type == "cloud",
                        )
                    } else {
                        return Err(cx
                                .invalid(&raw_full_key, format!("unknown capture rule '{rule_key}'"))
                                .with_hint("run 'brot rule list --family capture' to see valid capture rule codes and names"));
                    };
                    if !seen.insert(canonical_key.clone()) {
                        return Err(cx.invalid(
                            &raw_full_key,
                            format!(
                                "duplicate configuration for capture rule {code_label} ({id_label}) in the same table"
                            ),
                        ));
                    }
                    let raw = cx.string(&raw_full_key, rv)?;
                    let action = CaptureRuleAction::parse(raw).ok_or_else(|| {
                        cx.invalid(
                            &raw_full_key,
                            format!("'{raw}' is not a capture rule state (on, hint, off)"),
                        )
                    })?;
                    if (canonical_key == "cloud-cli" || is_cloud_custom)
                        && action == CaptureRuleAction::On
                    {
                        return Err(cx.invalid(
                            &raw_full_key,
                            format!(
                                "capture rule {code_label} ({id_label}) is hint-only and does not support 'on' (use 'hint' or 'off')"
                            ),
                        ));
                    }
                    let canonical_full = format!("{key}.{canonical_key}");
                    config.recognize.rules.insert(canonical_key, action);
                    set_origin(config, cx, &canonical_full);
                }
                continue;
            }
            "parse" => {
                cx.not_in_project(&key, "a cloned repository may not alter recognizer parsing")?;
                let table = cx.table(&key, v)?;
                let mut seen = std::collections::BTreeSet::new();
                for (parse_key, pv) in table {
                    let raw_full_key = format!("{key}.{parse_key}");
                    let Some(spec) = rules::find_by_family_key(RuleFamily::Parse, parse_key) else {
                        return Err(cx
                            .invalid(&raw_full_key, format!("unknown parse rule '{parse_key}'"))
                            .with_hint(
                                "run 'brot rule list --family parse' to see valid parse rule codes and names",
                            ));
                    };
                    if !seen.insert(spec.config_key) {
                        return Err(cx.invalid(
                            &raw_full_key,
                            format!(
                                "duplicate configuration for parse rule {} ({}) in the same table",
                                spec.code, spec.id
                            ),
                        ));
                    }
                    let flag = cx.boolean(&raw_full_key, pv)?;
                    match spec.config_key {
                        "abs-bin-path" => config.recognize.parse.abs_bin_path = flag,
                        "shell-wrapper" => config.recognize.parse.shell_wrapper = flag,
                        "pr-trailing-hint" => config.recognize.parse.pr_trailing_hint = flag,
                        "multiline-errexit-cd" => {
                            config.recognize.parse.multiline_errexit_cd = flag;
                        }
                        "static-var-assign" => config.recognize.parse.static_var_assign = flag,
                        "seq-cd" => config.recognize.parse.seq_cd = flag,
                        "cmd-wrappers" => config.recognize.parse.cmd_wrappers = flag,
                        _ => {}
                    }
                    let canonical_full = format!("{key}.{}", spec.config_key);
                    set_origin(config, cx, &canonical_full);
                }
                continue;
            }
            _ => return Err(cx.invalid(&key, "unknown key")),
        }
        set_origin(config, cx, &key);
    }
    Ok(())
}

fn apply_reconcile(config: &mut Config, cx: &Ctx<'_>, t: &Table) -> Result<(), BrotError> {
    // Snapshot effective system/user settings before mutating in the project layer
    // so all project SLA keys validate against the immutable baseline (e.g., setting
    // both `sla = "2d"` and `sla-by-type.pr = "7d"` against user `14d` is valid, while
    // `sla-by-type.remote-branch = "7d"` against user `branch = "1d"` is refused).
    let baseline_reconcile = config.reconcile.clone();
    if let Some(v) = t.get("sla") {
        let key = "reconcile.sla";
        let raw = cx.string(key, v)?;
        let parsed = SlaDuration::parse(raw).map_err(|why| cx.invalid(key, why))?;
        if cx.layer == Layer::Project && !parsed.is_tighter_or_equal(&baseline_reconcile.sla) {
            return Err(BrotError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "{key} in {}: project config may not loosen reconcile.sla from '{}' to '{}'",
                    cx.origin, baseline_reconcile.sla.text, parsed.text
                ),
            )
            .with_hint(
                "choose a shorter SLA in the project config, or set it in the user config",
            ));
        }
        config.reconcile.sla = parsed;
        set_origin(config, cx, key);
    }
    for (k, v) in t {
        if k == "sla" {
            continue;
        }
        let key = format!("reconcile.{k}");
        match k.as_str() {
            "mode" => {
                cx.not_in_project(
                    &key,
                    "a cloned repository may not alter background reconcile",
                )?;
                let raw = cx.string(&key, v)?;
                let mode = ReconcileMode::parse(raw).ok_or_else(|| {
                    cx.invalid(
                        &key,
                        format!("'{raw}' is not a reconcile mode (notify, on-write, off; alias: background)"),
                    )
                })?;
                config.reconcile.mode = mode;
            }
            "notify-when-non-tty" => {
                cx.not_in_project(&key, "a cloned repository may not alter reconcile notices")?;
                config.reconcile.notify_when_non_tty = cx.boolean(&key, v)?;
            }
            "local-interval" => {
                cx.not_in_project(&key, "a cloned repository may not alter reconcile cadence")?;
                let d = cx.duration(&key, v)?;
                if d.duration.is_zero() {
                    return Err(cx.invalid(&key, "must be a positive duration (for example 6h)"));
                }
                config.reconcile.local_interval = d;
            }
            "network" => {
                cx.not_in_project(
                    &key,
                    "a cloned repository may not toggle reconcile network checks",
                )?;
                config.reconcile.network = cx.boolean(&key, v)?;
            }
            "network-interval" => {
                cx.not_in_project(&key, "a cloned repository may not alter reconcile cadence")?;
                let d = cx.duration(&key, v)?;
                if d.duration.is_zero() {
                    return Err(cx.invalid(&key, "must be a positive duration (for example 24h)"));
                }
                config.reconcile.network_interval = d;
            }
            "verify-after" => {
                cx.not_in_project(
                    &key,
                    "a cloned repository may not alter close verification timing",
                )?;
                config.reconcile.verify_after = cx.duration(&key, v)?;
            }
            "verify-window" => {
                cx.not_in_project(
                    &key,
                    "a cloned repository may not alter close verification timing",
                )?;
                let d = cx.duration(&key, v)?;
                if d.duration.is_zero() {
                    return Err(cx.invalid(&key, "must be a positive duration (for example 24h)"));
                }
                config.reconcile.verify_window = d;
            }
            "max-network-checks" => {
                cx.not_in_project(
                    &key,
                    "a cloned repository may not alter reconcile network limits",
                )?;
                let n = v
                    .as_u64()
                    .ok_or_else(|| cx.invalid(&key, "expected a positive integer (1..=500)"))?;
                if !(1..=500).contains(&n) {
                    return Err(cx.invalid(&key, "must be between 1 and 500"));
                }
                config.reconcile.max_network_checks = u32::try_from(n).unwrap_or(50);
            }
            "sla-by-type" => {
                let table = cx.table(&key, v)?;
                for (type_key, tv) in table {
                    let tkey = format!("{key}.{type_key}");
                    if !SLA_TYPE_KEYS.contains(&type_key.as_str()) {
                        return Err(cx.invalid(
                            &tkey,
                            format!(
                                "unknown object type '{type_key}' (expected one of: {})",
                                SLA_TYPE_KEYS.join(", ")
                            ),
                        ));
                    }
                    let raw = cx.string(&tkey, tv)?;
                    let parsed = SlaDuration::parse(raw).map_err(|why| cx.invalid(&tkey, why))?;
                    if cx.layer == Layer::Project {
                        let baseline = baseline_reconcile.effective_sla_raw_for_key(type_key);
                        if !parsed.is_tighter_or_equal(baseline) {
                            return Err(BrotError::new(
                                ErrorCode::ConfigInvalid,
                                format!(
                                    "{tkey} in {}: project config may not loosen SLA from '{}' to '{}'",
                                    cx.origin, baseline.text, parsed.text
                                ),
                            )
                            .with_hint(
                                "choose a shorter SLA in the project config, or set it in the user config",
                            ));
                        }
                    }
                    config
                        .reconcile
                        .sla_by_type
                        .insert(type_key.clone(), parsed);
                    set_origin(config, cx, &tkey);
                }
                continue;
            }
            _ => return Err(cx.invalid(&key, "unknown key")),
        }
        set_origin(config, cx, &key);
    }
    Ok(())
}

fn apply_liveness(config: &mut Config, cx: &Ctx<'_>, t: &Table) -> Result<(), BrotError> {
    for (k, v) in t {
        let key = format!("liveness.{k}");
        match k.as_str() {
            "stale-after" => {
                cx.not_in_project(&key, "a cloned repository may not mark sessions dead")?;
                config.liveness.stale_after = cx.duration(&key, v)?;
            }
            _ => return Err(cx.invalid(&key, "unknown key")),
        }
        set_origin(config, cx, &key);
    }
    Ok(())
}

fn apply_guard(config: &mut Config, cx: &Ctx<'_>, t: &Table) -> Result<(), BrotError> {
    let pre_layer = config.guard.clone();
    // Parse `custom-rules` before `rules` so `[guard.rules]` can reference
    // custom rules declared in the same file regardless of TOML key order.
    if let Some(v) = t.get("custom-rules") {
        let key = "guard.custom-rules";
        cx.not_in_project(
            key,
            "a cloned repository may not define custom pre-tool guard rules",
        )?;
        config.guard.custom_rules = parse_guard_custom_rules(cx, key, v)?;
        // Prune lower-layer `[guard.rules]` overrides belonging to replaced custom rules.
        let stale: Vec<String> = config
            .guard
            .rules
            .keys()
            .filter(|k| rules::find_by_family_key(RuleFamily::Guard, k).is_none())
            .cloned()
            .collect();
        for k in stale {
            let full = format!("guard.rules.{k}");
            config.guard.rules.remove(&k);
            config.origins.remove(&full);
            config.origin_layers.remove(&full);
        }
        set_origin(config, cx, key);
    }
    for (k, v) in t {
        if k == "custom-rules" {
            continue;
        }
        let key = format!("guard.{k}");
        match k.as_str() {
            "enabled" => {
                cx.not_in_project(
                    &key,
                    "a cloned repository may not override the global guard master switch",
                )?;
                config.guard.enabled = cx.boolean(&key, v)?;
            }
            "mode" => {
                let raw = cx.string(&key, v)?;
                let parsed = GuardMode::parse(raw).ok_or_else(|| {
                    cx.invalid(
                        &key,
                        format!("'{raw}' is not a guard mode (off, warn, block)"),
                    )
                })?;
                if cx.layer == Layer::Project && parsed < pre_layer.mode {
                    return Err(BrotError::new(
                        ErrorCode::ConfigInvalid,
                        format!(
                            "{key} in {}: project config may not weaken guard.mode from '{}' to '{}'",
                            cx.origin,
                            pre_layer.mode.as_str(),
                            parsed.as_str()
                        ),
                    )
                    .with_hint(
                        "choose a stricter or equal guard mode in the project config, or set it in the user config instead",
                    ));
                }
                config.guard.mode = parsed;
            }
            "rules" => {
                let table = cx.table(&key, v)?;
                let mut seen = std::collections::BTreeSet::new();
                for (rule_key, rv) in table {
                    let raw_full_key = format!("{key}.{rule_key}");
                    let (canonical_key, code_label, id_label, is_custom) = if let Some(spec) =
                        rules::find_by_family_key(RuleFamily::Guard, rule_key)
                    {
                        (
                            spec.config_key.to_owned(),
                            spec.code.to_owned(),
                            spec.id.to_owned(),
                            false,
                        )
                    } else if let Some(custom) = config.guard.find_custom_rule(rule_key) {
                        (
                            custom.config_key.clone(),
                            custom.code.clone(),
                            custom.id.clone(),
                            true,
                        )
                    } else {
                        return Err(cx
                                .invalid(&raw_full_key, format!("unknown guard rule '{rule_key}'"))
                                .with_hint(
                                    "run 'brot rule list --family guard' to see valid guard rule codes and names",
                                ));
                    };
                    if is_custom {
                        cx.not_in_project(
                            &raw_full_key,
                            "a cloned repository may not alter user-defined custom guard rules",
                        )?;
                    }
                    if !seen.insert(canonical_key.clone()) {
                        return Err(cx.invalid(
                            &raw_full_key,
                            format!(
                                "duplicate configuration for guard rule {code_label} ({id_label}) in the same table"
                            ),
                        ));
                    }
                    let raw = cx.string(&raw_full_key, rv)?;
                    let parsed = GuardRuleAction::parse(raw).ok_or_else(|| {
                        cx.invalid(
                            &raw_full_key,
                            format!("'{raw}' is not a guard rule action (block, warn, ignore)"),
                        )
                    })?;
                    if !is_custom {
                        let baseline = GuardConfig {
                            enabled: true,
                            ..pre_layer.clone()
                        };
                        let current = baseline.effective_rule(&canonical_key);
                        if cx.layer == Layer::Project && parsed < current {
                            return Err(BrotError::new(
                                ErrorCode::ConfigInvalid,
                                format!(
                                    "{raw_full_key} in {}: project config may not weaken guard rule {code_label} ({canonical_key}) from '{}' to '{}'",
                                    cx.origin,
                                    current.as_str(),
                                    parsed.as_str()
                                ),
                            )
                            .with_hint(
                                "choose a stricter or equal rule action in the project config, or set it in the user config instead",
                            ));
                        }
                    }
                    let canonical_full = format!("{key}.{canonical_key}");
                    config.guard.rules.insert(canonical_key, parsed);
                    set_origin(config, cx, &canonical_full);
                }
                continue;
            }
            _ => return Err(cx.invalid(&key, "unknown key")),
        }
        set_origin(config, cx, &key);
    }
    Ok(())
}

fn validate_custom_tokens(
    cx: &Ctx<'_>,
    key: &str,
    tokens: &[String],
    min_len: usize,
    max_len: usize,
    label: &str,
) -> Result<(), BrotError> {
    if tokens.len() < min_len || tokens.len() > max_len {
        return Err(cx.invalid(
            key,
            format!("{label} must contain between {min_len} and {max_len} entries"),
        ));
    }
    for tok in tokens {
        if tok.is_empty()
            || tok.len() > MAX_CUSTOM_TOKEN_BYTES
            || tok.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(cx.invalid(
                key,
                format!(
                    "{label} entries must be 1..={MAX_CUSTOM_TOKEN_BYTES} non-whitespace characters"
                ),
            ));
        }
    }
    Ok(())
}

fn validate_custom_text(cx: &Ctx<'_>, key: &str, text: &str) -> Result<String, BrotError> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_CUSTOM_TEXT_BYTES {
        return Err(cx.invalid(key, format!("must be 1..={MAX_CUSTOM_TEXT_BYTES} bytes")));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(cx.invalid(key, "must not contain control characters"));
    }
    Ok(trimmed.to_owned())
}

fn allocate_custom_code(
    prefix: &str,
    used: &mut std::collections::BTreeSet<String>,
) -> Option<String> {
    for n in 1..=999 {
        let candidate = format!("{prefix}{n:03}");
        if used.insert(candidate.clone()) {
            return Some(candidate);
        }
    }
    None
}

fn parse_guard_custom_rules(
    cx: &Ctx<'_>,
    key: &str,
    v: &Value,
) -> Result<Vec<CustomGuardRule>, BrotError> {
    let entries = v
        .as_array()
        .ok_or_else(|| cx.invalid(key, "expected an array of tables"))?;
    if entries.len() > MAX_CUSTOM_RULES {
        return Err(cx.invalid(
            key,
            format!("at most {MAX_CUSTOM_RULES} custom guard rules are allowed"),
        ));
    }

    // First pass: parse fields and collect explicit codes so auto-assigned codes never collide.
    struct RawGuard {
        name: String,
        explicit_code: Option<String>,
        summary: Option<String>,
        argv_prefix: Vec<String>,
        require_any_flag: Vec<String>,
        exclude_any_flag: Vec<String>,
        target: CustomGuardTarget,
        recursive: bool,
        default_action: CustomGuardAction,
        reason: Option<String>,
    }

    let mut raw_list = Vec::with_capacity(entries.len());
    let mut seen_names = std::collections::BTreeSet::new();
    let mut used_codes = std::collections::BTreeSet::new();

    for (idx, entry) in entries.iter().enumerate() {
        let ekey = format!("{key}[{idx}]");
        let tbl = cx.table(&ekey, entry)?;
        let mut name: Option<String> = None;
        let mut explicit_code: Option<String> = None;
        let mut summary: Option<String> = None;
        let mut argv_prefix: Option<Vec<String>> = None;
        let mut require_any_flag = Vec::new();
        let mut exclude_any_flag = Vec::new();
        let mut target = CustomGuardTarget::Command;
        let mut recursive = false;
        let mut default_action = CustomGuardAction::Inherit;
        let mut reason: Option<String> = None;

        for (field, fv) in tbl {
            let fkey = format!("{ekey}.{field}");
            match field.as_str() {
                "name" => {
                    let s = cx.string(&fkey, fv)?;
                    if !rules::is_valid_custom_name(s) {
                        return Err(cx.invalid(
                            &fkey,
                            format!("'{s}' must be kebab-case ASCII (1..=64 chars, [a-z0-9-])"),
                        ));
                    }
                    if rules::collides_with_builtin_in_family(RuleFamily::Guard, s) {
                        return Err(cx.invalid(
                            &fkey,
                            format!("custom rule name '{s}' collides with a built-in rule"),
                        ));
                    }
                    if !seen_names.insert(s.to_owned()) {
                        return Err(
                            cx.invalid(&fkey, format!("duplicate custom guard rule name '{s}'"))
                        );
                    }
                    name = Some(s.to_owned());
                }
                "code" => {
                    let s = cx.string(&fkey, fv)?.to_ascii_uppercase();
                    if !rules::is_valid_custom_code(RuleFamily::Guard, &s) {
                        return Err(cx.invalid(&fkey, format!("'{s}' must match UG001..UG999")));
                    }
                    if !used_codes.insert(s.clone()) {
                        return Err(
                            cx.invalid(&fkey, format!("duplicate custom guard rule code '{s}'"))
                        );
                    }
                    explicit_code = Some(s);
                }
                "summary" => {
                    summary = Some(validate_custom_text(cx, &fkey, cx.string(&fkey, fv)?)?)
                }
                "argv-prefix" => {
                    let toks = cx.strings(&fkey, fv)?;
                    validate_custom_tokens(
                        cx,
                        &fkey,
                        &toks,
                        1,
                        MAX_CUSTOM_PREFIX_TOKENS,
                        "argv-prefix",
                    )?;
                    argv_prefix = Some(toks);
                }
                "require-any-flag" => {
                    let flags = cx.strings(&fkey, fv)?;
                    validate_custom_tokens(
                        cx,
                        &fkey,
                        &flags,
                        0,
                        MAX_CUSTOM_FLAGS,
                        "require-any-flag",
                    )?;
                    if flags.iter().any(|f| !f.starts_with('-') || f == "-") {
                        return Err(cx.invalid(&fkey, "every flag entry must start with '-'"));
                    }
                    require_any_flag = flags;
                }
                "exclude-any-flag" => {
                    let flags = cx.strings(&fkey, fv)?;
                    validate_custom_tokens(
                        cx,
                        &fkey,
                        &flags,
                        0,
                        MAX_CUSTOM_FLAGS,
                        "exclude-any-flag",
                    )?;
                    if flags.iter().any(|f| !f.starts_with('-') || f == "-") {
                        return Err(cx.invalid(&fkey, "every flag entry must start with '-'"));
                    }
                    exclude_any_flag = flags;
                }
                "target" => {
                    let raw = cx.string(&fkey, fv)?;
                    target = CustomGuardTarget::parse(raw).ok_or_else(|| {
                        cx.invalid(
                            &fkey,
                            format!("'{raw}' is not a guard target (command, tracked-path)"),
                        )
                    })?;
                }
                "recursive" => recursive = cx.boolean(&fkey, fv)?,
                "action" => {
                    let raw = cx.string(&fkey, fv)?;
                    default_action = CustomGuardAction::parse(raw).ok_or_else(|| {
                        cx.invalid(
                            &fkey,
                            format!("'{raw}' is not a custom guard action (inherit, block, warn, ignore)"),
                        )
                    })?;
                }
                "reason" => reason = Some(validate_custom_text(cx, &fkey, cx.string(&fkey, fv)?)?),
                _ => return Err(cx.invalid(&fkey, "unknown key")),
            }
        }

        let name = name.ok_or_else(|| cx.invalid(&ekey, "missing required field 'name'"))?;
        let argv_prefix =
            argv_prefix.ok_or_else(|| cx.invalid(&ekey, "missing required field 'argv-prefix'"))?;
        raw_list.push(RawGuard {
            name,
            explicit_code,
            summary,
            argv_prefix,
            require_any_flag,
            exclude_any_flag,
            target,
            recursive,
            default_action,
            reason,
        });
    }

    let mut out = Vec::with_capacity(raw_list.len());
    for item in raw_list {
        let code = match item.explicit_code {
            Some(c) => c,
            None => allocate_custom_code("UG", &mut used_codes)
                .ok_or_else(|| cx.invalid(key, "exhausted custom guard rule codes"))?,
        };
        let joined = item.argv_prefix.join(" ");
        let summary = item
            .summary
            .unwrap_or_else(|| format!("Guard `{joined}` commands (user-defined rule)."));
        let reason = item
            .reason
            .unwrap_or_else(|| format!("command '{joined}' matched custom guard rule"));
        let id = format!("guard.custom.{}", item.name);
        let config_key = format!("custom.{}", item.name);
        out.push(CustomGuardRule {
            code,
            name: item.name,
            id,
            config_key,
            summary,
            argv_prefix: item.argv_prefix,
            require_any_flag: item.require_any_flag,
            exclude_any_flag: item.exclude_any_flag,
            target: item.target,
            recursive: item.recursive,
            default_action: item.default_action,
            reason,
        });
    }
    Ok(out)
}

fn parse_recognize_custom_rules(
    cx: &Ctx<'_>,
    key: &str,
    v: &Value,
) -> Result<Vec<CustomCaptureRule>, BrotError> {
    let entries = v
        .as_array()
        .ok_or_else(|| cx.invalid(key, "expected an array of tables"))?;
    if entries.len() > MAX_CUSTOM_RULES {
        return Err(cx.invalid(
            key,
            format!("at most {MAX_CUSTOM_RULES} custom capture rules are allowed"),
        ));
    }

    struct RawCapture {
        name: String,
        explicit_code: Option<String>,
        summary: Option<String>,
        argv_prefix: Vec<String>,
        require_any_flag: Vec<String>,
        exclude_any_flag: Vec<String>,
        default_action: CaptureRuleAction,
        object_type: String,
        subtype: Option<String>,
        locator_from: Option<CustomLocatorSource>,
    }

    let mut raw_list = Vec::with_capacity(entries.len());
    let mut seen_names = std::collections::BTreeSet::new();
    let mut used_codes = std::collections::BTreeSet::new();

    for (idx, entry) in entries.iter().enumerate() {
        let ekey = format!("{key}[{idx}]");
        let tbl = cx.table(&ekey, entry)?;
        let mut name: Option<String> = None;
        let mut explicit_code: Option<String> = None;
        let mut summary: Option<String> = None;
        let mut argv_prefix: Option<Vec<String>> = None;
        let mut require_any_flag = Vec::new();
        let mut exclude_any_flag = Vec::new();
        let mut default_action = CaptureRuleAction::Hint;
        let mut object_type: Option<String> = None;
        let mut subtype: Option<String> = None;
        let mut locator_from: Option<CustomLocatorSource> = None;

        for (field, fv) in tbl {
            let fkey = format!("{ekey}.{field}");
            match field.as_str() {
                "name" => {
                    let s = cx.string(&fkey, fv)?;
                    if !rules::is_valid_custom_name(s) {
                        return Err(cx.invalid(
                            &fkey,
                            format!("'{s}' must be kebab-case ASCII (1..=64 chars, [a-z0-9-])"),
                        ));
                    }
                    if rules::collides_with_builtin_in_family(RuleFamily::Capture, s) {
                        return Err(cx.invalid(
                            &fkey,
                            format!("custom rule name '{s}' collides with a built-in rule"),
                        ));
                    }
                    if !seen_names.insert(s.to_owned()) {
                        return Err(
                            cx.invalid(&fkey, format!("duplicate custom capture rule name '{s}'"))
                        );
                    }
                    name = Some(s.to_owned());
                }
                "code" => {
                    let s = cx.string(&fkey, fv)?.to_ascii_uppercase();
                    if !rules::is_valid_custom_code(RuleFamily::Capture, &s) {
                        return Err(cx.invalid(&fkey, format!("'{s}' must match UC001..UC999")));
                    }
                    if !used_codes.insert(s.clone()) {
                        return Err(
                            cx.invalid(&fkey, format!("duplicate custom capture rule code '{s}'"))
                        );
                    }
                    explicit_code = Some(s);
                }
                "summary" => {
                    summary = Some(validate_custom_text(cx, &fkey, cx.string(&fkey, fv)?)?)
                }
                "argv-prefix" => {
                    let toks = cx.strings(&fkey, fv)?;
                    validate_custom_tokens(
                        cx,
                        &fkey,
                        &toks,
                        1,
                        MAX_CUSTOM_PREFIX_TOKENS,
                        "argv-prefix",
                    )?;
                    argv_prefix = Some(toks);
                }
                "require-any-flag" => {
                    let flags = cx.strings(&fkey, fv)?;
                    validate_custom_tokens(
                        cx,
                        &fkey,
                        &flags,
                        0,
                        MAX_CUSTOM_FLAGS,
                        "require-any-flag",
                    )?;
                    if flags.iter().any(|f| !f.starts_with('-') || f == "-") {
                        return Err(cx.invalid(&fkey, "every flag entry must start with '-'"));
                    }
                    require_any_flag = flags;
                }
                "exclude-any-flag" => {
                    let flags = cx.strings(&fkey, fv)?;
                    validate_custom_tokens(
                        cx,
                        &fkey,
                        &flags,
                        0,
                        MAX_CUSTOM_FLAGS,
                        "exclude-any-flag",
                    )?;
                    if flags.iter().any(|f| !f.starts_with('-') || f == "-") {
                        return Err(cx.invalid(&fkey, "every flag entry must start with '-'"));
                    }
                    exclude_any_flag = flags;
                }
                "action" => {
                    let raw = cx.string(&fkey, fv)?;
                    default_action = CaptureRuleAction::parse(raw).ok_or_else(|| {
                        cx.invalid(
                            &fkey,
                            format!("'{raw}' is not a capture rule state (on, hint, off)"),
                        )
                    })?;
                }
                "object-type" => {
                    let raw = cx.string(&fkey, fv)?;
                    let Some(ty) = rules::static_object_type(raw) else {
                        return Err(cx.invalid(
                            &fkey,
                            format!(
                                "'{raw}' is not a valid object-type (file, directory, worktree, branch, pr, cloud, custom)"
                            ),
                        ));
                    };
                    object_type = Some(ty.to_owned());
                }
                "subtype" => {
                    let raw = cx.string(&fkey, fv)?;
                    if !rules::is_valid_custom_name(raw) {
                        return Err(cx.invalid(
                            &fkey,
                            format!("'{raw}' must be kebab-case ASCII (1..=64 chars, [a-z0-9-])"),
                        ));
                    }
                    subtype = Some(raw.to_owned());
                }
                "locator-from" => {
                    let raw = cx.string(&fkey, fv)?;
                    locator_from = Some(CustomLocatorSource::parse(raw).ok_or_else(|| {
                        cx.invalid(
                            &fkey,
                            format!(
                                "'{raw}' is not a valid locator-from (last-arg, arg:<n>, flag:<opt>, stdout-line)"
                            ),
                        )
                    })?);
                }
                _ => return Err(cx.invalid(&fkey, "unknown key")),
            }
        }

        let name = name.ok_or_else(|| cx.invalid(&ekey, "missing required field 'name'"))?;
        let argv_prefix =
            argv_prefix.ok_or_else(|| cx.invalid(&ekey, "missing required field 'argv-prefix'"))?;
        let object_type = object_type.unwrap_or_else(|| "custom".to_owned());
        if object_type == "cloud" && default_action == CaptureRuleAction::On {
            return Err(cx.invalid(
                &ekey,
                "custom rules with object-type = 'cloud' only support action = 'hint' or 'off' (cloud objects require an explicit --delete-command)",
            ));
        }
        if default_action == CaptureRuleAction::On && locator_from.is_none() {
            return Err(cx.invalid(
                &ekey,
                "custom capture rules with action = 'on' require 'locator-from' (last-arg, arg:<n>, flag:<opt>, or stdout-line)",
            ));
        }
        if default_action == CaptureRuleAction::On && object_type == "custom" && subtype.is_none() {
            return Err(cx.invalid(
                &ekey,
                "custom capture rules with object-type = 'custom' and action = 'on' require 'subtype'",
            ));
        }
        raw_list.push(RawCapture {
            name,
            explicit_code,
            summary,
            argv_prefix,
            require_any_flag,
            exclude_any_flag,
            default_action,
            object_type,
            subtype,
            locator_from,
        });
    }

    let mut out = Vec::with_capacity(raw_list.len());
    for item in raw_list {
        let code = match item.explicit_code {
            Some(c) => c,
            None => allocate_custom_code("UC", &mut used_codes)
                .ok_or_else(|| cx.invalid(key, "exhausted custom capture rule codes"))?,
        };
        let joined = item.argv_prefix.join(" ");
        let summary = item.summary.unwrap_or_else(|| {
            format!(
                "Match `{joined}` commands as {} (user-defined rule).",
                item.object_type
            )
        });
        let id = format!("capture.custom.{}", item.name);
        let config_key = format!("custom.{}", item.name);
        out.push(CustomCaptureRule {
            code,
            name: item.name,
            id,
            config_key,
            summary,
            argv_prefix: item.argv_prefix,
            require_any_flag: item.require_any_flag,
            exclude_any_flag: item.exclude_any_flag,
            default_action: item.default_action,
            object_type: item.object_type,
            subtype: item.subtype,
            locator_from: item.locator_from,
        });
    }
    Ok(out)
}

fn apply_close(config: &mut Config, cx: &Ctx<'_>, t: &Table) -> Result<(), BrotError> {
    // Parse `custom-rules` before `rules` so `[close.rules]` can reference
    // custom rules declared in the same file regardless of TOML key order.
    if let Some(v) = t.get("custom-rules") {
        let key = "close.custom-rules";
        cx.not_in_project(
            key,
            "a cloned repository may not define custom auto-close rules",
        )?;
        config.close.custom_rules = parse_close_custom_rules(cx, key, v)?;
        // Prune lower-layer `[close.rules]` overrides belonging to replaced custom rules.
        let stale: Vec<String> = config
            .close
            .rules
            .keys()
            .filter(|k| rules::find_by_family_key(RuleFamily::Close, k).is_none())
            .cloned()
            .collect();
        for k in stale {
            let full = format!("close.rules.{k}");
            config.close.rules.remove(&k);
            config.origins.remove(&full);
            config.origin_layers.remove(&full);
        }
        set_origin(config, cx, key);
    }
    for (k, v) in t {
        if k == "custom-rules" {
            continue;
        }
        let key = format!("close.{k}");
        match k.as_str() {
            "enabled" => {
                cx.not_in_project(
                    &key,
                    "a cloned repository may not override the global auto-close master switch",
                )?;
                config.close.enabled = cx.boolean(&key, v)?;
            }
            "rules" => {
                cx.not_in_project(&key, "a cloned repository may not alter auto-close rules")?;
                let table = cx.table(&key, v)?;
                let mut seen = std::collections::BTreeSet::new();
                for (rule_key, rv) in table {
                    let raw_full_key = format!("{key}.{rule_key}");
                    let (canonical_key, code_label, id_label) = if let Some(spec) =
                        rules::find_by_family_key(RuleFamily::Close, rule_key)
                    {
                        (
                            spec.config_key.to_owned(),
                            spec.code.to_owned(),
                            spec.id.to_owned(),
                        )
                    } else if let Some(custom) = config.close.find_custom_rule(rule_key) {
                        (
                            custom.config_key.clone(),
                            custom.code.clone(),
                            custom.id.clone(),
                        )
                    } else {
                        return Err(cx
                            .invalid(&raw_full_key, format!("unknown close rule '{rule_key}'"))
                            .with_hint(
                                "run 'brot rule list --family close' to see valid close rule codes and names",
                            ));
                    };
                    if !seen.insert(canonical_key.clone()) {
                        return Err(cx.invalid(
                            &raw_full_key,
                            format!(
                                "duplicate configuration for close rule {code_label} ({id_label}) in the same table"
                            ),
                        ));
                    }
                    let raw = cx.string(&raw_full_key, rv)?;
                    let action = CloseRuleAction::parse(raw).ok_or_else(|| {
                        cx.invalid(
                            &raw_full_key,
                            format!("'{raw}' is not a close rule state (on, off)"),
                        )
                    })?;
                    let canonical_full = format!("{key}.{canonical_key}");
                    config.close.rules.insert(canonical_key, action);
                    set_origin(config, cx, &canonical_full);
                }
                continue;
            }
            _ => return Err(cx.invalid(&key, "unknown key")),
        }
        set_origin(config, cx, &key);
    }
    Ok(())
}

fn parse_close_custom_rules(
    cx: &Ctx<'_>,
    key: &str,
    v: &Value,
) -> Result<Vec<CustomCloseRule>, BrotError> {
    let entries = v
        .as_array()
        .ok_or_else(|| cx.invalid(key, "expected an array of tables"))?;
    if entries.len() > MAX_CUSTOM_RULES {
        return Err(cx.invalid(
            key,
            format!("at most {MAX_CUSTOM_RULES} custom close rules are allowed"),
        ));
    }

    struct RawClose {
        name: String,
        explicit_code: Option<String>,
        summary: Option<String>,
        argv_prefix: Vec<String>,
        require_any_flag: Vec<String>,
        exclude_any_flag: Vec<String>,
        default_action: CloseRuleAction,
        object_type: String,
        subtype: Option<String>,
        locator_from: CustomLocatorSource,
        recursive: bool,
    }

    let mut raw_list = Vec::with_capacity(entries.len());
    let mut seen_names = std::collections::BTreeSet::new();
    let mut used_codes = std::collections::BTreeSet::new();

    for (idx, entry) in entries.iter().enumerate() {
        let ekey = format!("{key}[{idx}]");
        let tbl = cx.table(&ekey, entry)?;
        let mut name: Option<String> = None;
        let mut explicit_code: Option<String> = None;
        let mut summary: Option<String> = None;
        let mut argv_prefix: Option<Vec<String>> = None;
        let mut require_any_flag = Vec::new();
        let mut exclude_any_flag = Vec::new();
        let mut default_action = CloseRuleAction::On;
        let mut object_type: Option<String> = None;
        let mut subtype: Option<String> = None;
        let mut locator_from: Option<CustomLocatorSource> = None;
        let mut recursive = false;

        for (field, fv) in tbl {
            let fkey = format!("{ekey}.{field}");
            match field.as_str() {
                "name" => {
                    let s = cx.string(&fkey, fv)?;
                    if !rules::is_valid_custom_name(s) {
                        return Err(cx.invalid(
                            &fkey,
                            format!("'{s}' must be kebab-case ASCII (1..=64 chars, [a-z0-9-])"),
                        ));
                    }
                    if rules::collides_with_builtin_in_family(RuleFamily::Close, s) {
                        return Err(cx.invalid(
                            &fkey,
                            format!("custom rule name '{s}' collides with a built-in rule"),
                        ));
                    }
                    if !seen_names.insert(s.to_owned()) {
                        return Err(
                            cx.invalid(&fkey, format!("duplicate custom close rule name '{s}'"))
                        );
                    }
                    name = Some(s.to_owned());
                }
                "code" => {
                    let s = cx.string(&fkey, fv)?.to_ascii_uppercase();
                    if !rules::is_valid_custom_code(RuleFamily::Close, &s) {
                        return Err(cx.invalid(&fkey, format!("'{s}' must match UX001..UX999")));
                    }
                    if !used_codes.insert(s.clone()) {
                        return Err(
                            cx.invalid(&fkey, format!("duplicate custom close rule code '{s}'"))
                        );
                    }
                    explicit_code = Some(s);
                }
                "summary" => {
                    summary = Some(validate_custom_text(cx, &fkey, cx.string(&fkey, fv)?)?)
                }
                "argv-prefix" => {
                    let toks = cx.strings(&fkey, fv)?;
                    validate_custom_tokens(
                        cx,
                        &fkey,
                        &toks,
                        1,
                        MAX_CUSTOM_PREFIX_TOKENS,
                        "argv-prefix",
                    )?;
                    argv_prefix = Some(toks);
                }
                "require-any-flag" => {
                    let flags = cx.strings(&fkey, fv)?;
                    validate_custom_tokens(
                        cx,
                        &fkey,
                        &flags,
                        0,
                        MAX_CUSTOM_FLAGS,
                        "require-any-flag",
                    )?;
                    if flags.iter().any(|f| !f.starts_with('-') || f == "-") {
                        return Err(cx.invalid(&fkey, "every flag entry must start with '-'"));
                    }
                    require_any_flag = flags;
                }
                "exclude-any-flag" => {
                    let flags = cx.strings(&fkey, fv)?;
                    validate_custom_tokens(
                        cx,
                        &fkey,
                        &flags,
                        0,
                        MAX_CUSTOM_FLAGS,
                        "exclude-any-flag",
                    )?;
                    if flags.iter().any(|f| !f.starts_with('-') || f == "-") {
                        return Err(cx.invalid(&fkey, "every flag entry must start with '-'"));
                    }
                    exclude_any_flag = flags;
                }
                "action" => {
                    let raw = cx.string(&fkey, fv)?;
                    default_action = CloseRuleAction::parse(raw).ok_or_else(|| {
                        cx.invalid(
                            &fkey,
                            format!("'{raw}' is not a close rule state (on, off)"),
                        )
                    })?;
                }
                "object-type" => {
                    let raw = cx.string(&fkey, fv)?;
                    let Some(ty) = rules::static_object_type(raw) else {
                        return Err(cx.invalid(
                            &fkey,
                            format!(
                                "'{raw}' is not a valid object-type (file, directory, worktree, branch, pr, cloud, custom)"
                            ),
                        ));
                    };
                    object_type = Some(ty.to_owned());
                }
                "subtype" => {
                    let raw = cx.string(&fkey, fv)?;
                    if !rules::is_valid_custom_name(raw) {
                        return Err(cx.invalid(
                            &fkey,
                            format!("'{raw}' must be kebab-case ASCII (1..=64 chars, [a-z0-9-])"),
                        ));
                    }
                    subtype = Some(raw.to_owned());
                }
                "locator-from" => {
                    let raw = cx.string(&fkey, fv)?;
                    let parsed = CustomLocatorSource::parse(raw).ok_or_else(|| {
                        cx.invalid(
                            &fkey,
                            format!(
                                "'{raw}' is not a valid locator-from (last-arg, arg:<n>, flag:<opt>)"
                            ),
                        )
                    })?;
                    if parsed == CustomLocatorSource::StdoutLine {
                        return Err(cx.invalid(
                            &fkey,
                            "custom close rules do not support locator-from = 'stdout-line' (use last-arg, arg:<n>, or flag:<opt>)",
                        ));
                    }
                    locator_from = Some(parsed);
                }
                "recursive" => recursive = cx.boolean(&fkey, fv)?,
                _ => return Err(cx.invalid(&fkey, "unknown key")),
            }
        }

        let name = name.ok_or_else(|| cx.invalid(&ekey, "missing required field 'name'"))?;
        let argv_prefix =
            argv_prefix.ok_or_else(|| cx.invalid(&ekey, "missing required field 'argv-prefix'"))?;
        let object_type = object_type.unwrap_or_else(|| "file".to_owned());
        let locator_from = locator_from.unwrap_or(CustomLocatorSource::LastArg);
        if object_type == "custom" && subtype.is_none() {
            return Err(cx.invalid(
                &ekey,
                "custom close rules with object-type = 'custom' require 'subtype'",
            ));
        }
        raw_list.push(RawClose {
            name,
            explicit_code,
            summary,
            argv_prefix,
            require_any_flag,
            exclude_any_flag,
            default_action,
            object_type,
            subtype,
            locator_from,
            recursive,
        });
    }

    let mut out = Vec::with_capacity(raw_list.len());
    for item in raw_list {
        let code = match item.explicit_code {
            Some(c) => c,
            None => allocate_custom_code("UX", &mut used_codes)
                .ok_or_else(|| cx.invalid(key, "exhausted custom close rule codes"))?,
        };
        let joined = item.argv_prefix.join(" ");
        let summary = item.summary.unwrap_or_else(|| {
            format!(
                "Auto-close tracked {} objects matched by `{joined}` (user-defined rule).",
                item.object_type
            )
        });
        let id = format!("close.custom.{}", item.name);
        let config_key = format!("custom.{}", item.name);
        out.push(CustomCloseRule {
            code,
            name: item.name,
            id,
            config_key,
            summary,
            argv_prefix: item.argv_prefix,
            require_any_flag: item.require_any_flag,
            exclude_any_flag: item.exclude_any_flag,
            default_action: item.default_action,
            object_type: item.object_type,
            subtype: item.subtype,
            locator_from: item.locator_from,
            recursive: item.recursive,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn layer(layer: Layer, origin: &str, table: Value) -> LayerTable {
        LayerTable {
            layer,
            origin: origin.to_owned(),
            table,
        }
    }

    fn system(table: Value) -> LayerTable {
        layer(Layer::System, "/etc/xdg/brot/brot_config.toml", table)
    }

    fn user(table: Value) -> LayerTable {
        layer(Layer::User, "/u/brot_config.toml", table)
    }

    fn project(table: Value) -> LayerTable {
        layer(Layer::Project, "/r/.brot/brot_config.toml", table)
    }

    fn invalid(layers: &[LayerTable]) -> BrotError {
        let e = resolve(layers).expect_err("should be refused");
        assert_eq!(e.code, ErrorCode::ConfigInvalid, "{e:?}");
        e
    }

    #[test]
    fn defaults_match_design_13() {
        let c = resolve(&[]).unwrap();
        assert_eq!(
            c.evaluate.triggers,
            vec![Trigger::OnDemand, Trigger::SessionStart]
        );
        assert!(c.triggers_on(Trigger::SessionStart));
        assert_eq!(c.delete.mode, DeleteMode::Quarantine);
        assert_eq!(c.delete.quarantine_retention.text, "14d");
        assert_eq!(
            c.delete.quarantine_retention.duration,
            jiff::SignedDuration::from_hours(14 * 24)
        );
        assert_eq!(
            c.liveness.stale_after.duration,
            jiff::SignedDuration::from_hours(6)
        );
        assert!(c.origins.is_empty());
    }

    /// P03-T05: a command that evaluates on demand refuses, with
    /// `BROT203` naming the key and the file that set it, when
    /// `on-demand` is not configured.
    #[test]
    fn require_trigger_refuses_a_disabled_trigger() {
        let on = resolve(&[]).unwrap();
        assert!(
            on.require_trigger(Trigger::OnDemand, "brot blocker evaluate")
                .is_ok()
        );
        let off = resolve(&[user(
            json!({ "evaluate": { "triggers": ["session-start"] } }),
        )])
        .unwrap();
        let e = off
            .require_trigger(Trigger::OnDemand, "brot blocker evaluate")
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::ConfigInvalid);
        assert!(e.message.contains("evaluate.triggers"), "{}", e.message);
        assert!(e.message.contains("on-demand"), "{}", e.message);
        assert!(
            e.hint
                .as_deref()
                .unwrap_or("")
                .contains("/u/brot_config.toml"),
            "{e:?}"
        );
        let none = resolve(&[user(json!({ "evaluate": { "triggers": [] } }))]).unwrap();
        assert!(none.require_trigger(Trigger::OnDemand, "x").is_err());
    }

    #[test]
    fn the_design_example_parses_in_a_user_file() {
        let c = resolve(&[user(json!({
            "delete": {
                "mode": "trash",
                "quarantine-retention": "7d",
                "mode-by-type": { "directory": "hard" }
            },
            "deny": { "paths": ["/a"], "prefixes": ["/b"], "unprotect": ["/c"] },
            "evaluate": { "triggers": ["on-demand"] },
            "recognize": {
                "file-exclude-prefixes": ["/tmp/x"],
                "cloud": [{ "pattern": ["gcloud", "run", "deploy"], "type": "run.service" }]
            },
            "liveness": { "stale-after": "2h" }
        }))])
        .unwrap();
        assert_eq!(c.evaluate.triggers, vec![Trigger::OnDemand]);
        assert!(!c.triggers_on(Trigger::SessionStart));
        assert_eq!(c.delete.mode, DeleteMode::Trash);
        assert_eq!(c.delete.mode_by_type["directory"], DeleteMode::Hard);
        assert_eq!(c.deny.unprotect, vec!["/c".to_owned()]);
        assert_eq!(c.recognize.cloud[0].type_, "run.service");
        assert_eq!(c.recognize.cloud[0].pattern.len(), 3);
        assert_eq!(c.liveness.stale_after.text, "2h");
        assert_eq!(c.origins["evaluate.triggers"], "/u/brot_config.toml");
    }

    #[test]
    fn scheduled_parses_and_is_rejected_as_not_available_in_v1() {
        let e = invalid(&[user(
            json!({ "evaluate": { "triggers": ["on-demand", "scheduled"] } }),
        )]);
        assert!(e.message.contains("not available in v1"), "{}", e.message);
        assert!(e.message.contains("evaluate.triggers"), "{}", e.message);
        assert!(e.message.contains("/u/brot_config.toml"), "{}", e.message);
    }

    #[test]
    fn unknown_trigger_and_wrong_types_are_invalid() {
        invalid(&[user(json!({ "evaluate": { "triggers": ["hourly"] } }))]);
        invalid(&[user(json!({ "evaluate": { "triggers": "on-demand" } }))]);
        invalid(&[user(json!({ "evaluate": "x" }))]);
        invalid(&[user(json!({ "delete": { "mode": "shred" } }))]);
        invalid(&[user(json!({ "liveness": { "stale-after": "soon" } }))]);
        invalid(&[user(json!({ "liveness": { "stale-after": "-2h" } }))]);
        invalid(&[user(json!({ "deny": { "paths": [1] } }))]);
        invalid(&[user(
            json!({ "recognize": { "cloud": [{ "pattern": ["x"] }] } }),
        )]);
    }

    #[test]
    fn unknown_keys_are_rejected_naming_the_key() {
        let e = invalid(&[user(json!({ "evaluate": { "trigger": ["on-demand"] } }))]);
        assert!(e.message.contains("evaluate.trigger"), "{}", e.message);
        let e = invalid(&[user(json!({ "colour": "blue" }))]);
        assert!(e.message.contains("colour"), "{}", e.message);
    }

    #[test]
    fn a_project_file_may_not_set_evaluate_triggers_even_to_the_default() {
        let e = invalid(&[project(
            json!({ "evaluate": { "triggers": ["on-demand", "session-start"] } }),
        )]);
        assert!(e.message.contains("project"), "{}", e.message);
        assert!(
            e.message.contains(".brot/brot_config.toml"),
            "{}",
            e.message
        );
    }

    /// P06 (design §11, §13): no configuration key sets, changes, or
    /// supplies a check command or its timeout, so a cloned repository's
    /// project file cannot make brot run a command. Any such key is
    /// `BROT203`, in a project file and elsewhere.
    #[test]
    fn no_file_can_supply_a_check_command_or_its_timeout() {
        for table in [
            json!({ "cloud": { "check-command": ["sh", "-c", "x"] } }),
            json!({ "cloud": { "check-timeout": "10m" } }),
            json!({ "evaluate": { "check-command": ["x"] } }),
            json!({ "evaluate": { "check-timeout": "1s" } }),
            json!({ "recognize": { "check-command": ["x"] } }),
            json!({ "recognize": { "cloud": [{
                "pattern": ["gcloud"], "type": "run.service", "check-command": ["x"]
            }] } }),
        ] {
            invalid(&[project(table.clone())]);
            invalid(&[user(table)]);
        }
    }

    #[test]
    fn a_project_file_may_not_weaken_deletion() {
        invalid(&[project(json!({ "delete": { "mode": "hard" } }))]);
        invalid(&[project(
            json!({ "delete": { "mode-by-type": { "file": "hard" } } }),
        )]);
        invalid(&[project(json!({ "deny": { "unprotect": ["/x"] } }))]);
        let c = resolve(&[project(json!({
            "delete": { "mode": "trash", "mode-by-type": { "directory": "quarantine" } },
            "deny": { "paths": ["/p"] }
        }))])
        .unwrap();
        assert_eq!(c.delete.mode, DeleteMode::Trash);
        assert_eq!(c.deny.paths, vec!["/p".to_owned()]);
    }

    #[test]
    fn a_project_file_may_not_shorten_quarantine_retention() {
        let e = invalid(&[project(
            json!({ "delete": { "quarantine-retention": "1h" } }),
        )]);
        assert!(
            e.message.contains("delete.quarantine-retention"),
            "{}",
            e.message
        );
        assert!(e.message.contains("project"), "{}", e.message);
        let c = resolve(&[user(json!({ "delete": { "quarantine-retention": "30d" } }))]).unwrap();
        assert_eq!(c.delete.quarantine_retention.text, "30d");
    }

    #[test]
    fn a_project_file_may_not_set_the_liveness_window() {
        let e = invalid(&[project(json!({ "liveness": { "stale-after": "1m" } }))]);
        assert!(e.message.contains("liveness.stale-after"), "{}", e.message);
        assert!(e.message.contains("project"), "{}", e.message);
    }

    #[test]
    fn precedence_is_project_over_user_over_system() {
        let system = layer(
            Layer::System,
            "/etc/xdg/brot/brot_config.toml",
            json!({ "delete": { "mode": "hard" }, "liveness": { "stale-after": "1h" } }),
        );
        let c = resolve(&[
            project(json!({ "delete": { "mode": "trash" } })),
            system,
            user(
                json!({ "delete": { "mode": "quarantine" }, "liveness": { "stale-after": "3h" } }),
            ),
        ])
        .unwrap();
        assert_eq!(c.delete.mode, DeleteMode::Trash);
        assert_eq!(c.liveness.stale_after.text, "3h");
        assert_eq!(c.origins["delete.mode"], "/r/.brot/brot_config.toml");
        assert_eq!(c.origins["liveness.stale-after"], "/u/brot_config.toml");
    }

    #[test]
    fn deny_lists_concatenate_across_layers() {
        let c = resolve(&[
            layer(
                Layer::System,
                "/s",
                json!({ "deny": { "paths": ["/s"], "unprotect": ["/su"] } }),
            ),
            user(json!({ "deny": { "paths": ["/u"], "prefixes": ["/up"], "unprotect": ["/uu"] } })),
            project(json!({ "deny": { "paths": ["/p"], "prefixes": ["/pp"] } })),
        ])
        .unwrap();
        assert_eq!(c.deny.paths, ["/s", "/u", "/p"]);
        assert_eq!(c.deny.prefixes, ["/up", "/pp"]);
        assert_eq!(c.deny.unprotect, ["/su", "/uu"]);
    }

    #[test]
    fn mode_by_type_merges_per_type() {
        let c = resolve(&[
            user(
                json!({ "delete": { "mode-by-type": { "file": "trash", "directory": "trash" } } }),
            ),
            project(json!({ "delete": { "mode-by-type": { "directory": "quarantine" } } })),
        ])
        .unwrap();
        assert_eq!(c.delete.mode_by_type["file"], DeleteMode::Trash);
        assert_eq!(c.delete.mode_by_type["directory"], DeleteMode::Quarantine);
    }

    #[test]
    fn a_non_table_document_is_invalid() {
        invalid(&[user(json!([1, 2]))]);
    }

    /// P22-TS01: `[clean] policy` defaults to `auto`, accepts all five values
    /// in strict order, rejects invalid values/keys with `BROT203`, allows
    /// project-layer tightening, and refuses project-layer loosening.
    #[test]
    fn p22_ts01_clean_policy_parsing_and_layer_ordering() {
        // Default.
        let def = resolve(&[]).unwrap();
        assert_eq!(def.clean.policy, CleanPolicy::Auto);
        assert!(def.origin_layers.is_empty());

        // Strict ordering across the 5-value spectrum.
        assert_eq!(CleanPolicy::ALL.len(), 5);
        for pair in CleanPolicy::ALL.windows(2) {
            assert!(pair[0] < pair[1], "{:?} < {:?}", pair[0], pair[1]);
        }

        // All 5 values parse in a user config.
        for policy in CleanPolicy::ALL {
            let c = resolve(&[user(json!({ "clean": { "policy": policy.as_str() } }))]).unwrap();
            assert_eq!(c.clean.policy, *policy);
            assert_eq!(c.origins["clean.policy"], "/u/brot_config.toml");
            assert_eq!(c.origin_layers["clean.policy"], Layer::User);
            assert_eq!(policy.as_str().parse::<CleanPolicy>(), Ok(*policy));
        }

        // Invalid values, wrong types, unknown keys -> BROT203.
        for bad in [
            json!({ "clean": { "policy": "yolo" } }),
            json!({ "clean": { "policy": 42 } }),
            json!({ "clean": { "policy": ["auto"] } }),
            json!({ "clean": { "unknown": "x" } }),
            json!({ "clean": "auto" }),
        ] {
            invalid(&[user(bad)]);
        }

        // Default (`auto`) + project tightening allowed; loosening to `direct` refused.
        for tighter in [
            CleanPolicy::ConfirmEach,
            CleanPolicy::ConfirmBatch,
            CleanPolicy::AutoLowRisk,
            CleanPolicy::Auto,
        ] {
            let c =
                resolve(&[project(json!({ "clean": { "policy": tighter.as_str() } }))]).unwrap();
            assert_eq!(c.clean.policy, tighter);
            assert_eq!(c.origin_layers["clean.policy"], Layer::Project);
        }
        let e = invalid(&[project(json!({ "clean": { "policy": "direct" } }))]);
        assert!(e.message.contains("clean.policy"), "{}", e.message);
        assert!(e.message.contains("loosen"), "{}", e.message);

        // User vs project: tightening/equal allowed, every loosening refused.
        for &u in CleanPolicy::ALL {
            for &p in CleanPolicy::ALL {
                let layers = [
                    user(json!({ "clean": { "policy": u.as_str() } })),
                    project(json!({ "clean": { "policy": p.as_str() } })),
                ];
                if p <= u {
                    let c = resolve(&layers).unwrap();
                    assert_eq!(c.clean.policy, p, "user={u}, project={p}");
                    assert_eq!(c.origin_layers["clean.policy"], Layer::Project);
                } else {
                    let e = invalid(&layers);
                    assert!(
                        e.message.contains("loosen")
                            && e.message.contains(u.as_str())
                            && e.message.contains(p.as_str()),
                        "user={u}, project={p}: {}",
                        e.message
                    );
                }
            }
        }

        // System layer sets baseline when user does not override it.
        let sys = layer(
            Layer::System,
            "/etc/xdg/brot/brot_config.toml",
            json!({ "clean": { "policy": "confirm-batch" } }),
        );
        invalid(&[
            sys.clone(),
            project(json!({ "clean": { "policy": "auto-low-risk" } })),
        ]);
        let tightened = resolve(&[
            sys.clone(),
            project(json!({ "clean": { "policy": "confirm-each" } })),
        ])
        .unwrap();
        assert_eq!(tightened.clean.policy, CleanPolicy::ConfirmEach);

        // User may override system upward, then project tightens relative to user.
        let user_over = resolve(&[
            sys,
            user(json!({ "clean": { "policy": "auto" } })),
            project(json!({ "clean": { "policy": "auto-low-risk" } })),
        ])
        .unwrap();
        assert_eq!(user_over.clean.policy, CleanPolicy::AutoLowRisk);
        assert_eq!(user_over.origin_layers["clean.policy"], Layer::Project);
    }

    /// P23-TS01: `[delete.mode-by-type]` validates valid modes per object type
    /// (`file`/`directory`: `quarantine`/`trash`/`hard`; `worktree`: `archive`/`hard`;
    /// `branch`: `backup-ref`/`hard`; `pr`: `close`), rejects invalid type/mode
    /// pairs with `BROT203`, and keeps `hard` disallowed in project configs while
    /// allowing soft modes (`archive`, `backup-ref`, `close`) per type.
    #[test]
    fn p23_ts01_soft_delete_modes_in_config_and_project_layer() {
        // User config accepts every valid type/mode pair.
        let c = resolve(&[user(json!({
            "delete": {
                "mode": "quarantine",
                "mode-by-type": {
                    "file": "trash",
                    "directory": "hard",
                    "worktree": "archive",
                    "branch": "backup-ref",
                    "pr": "close"
                }
            }
        }))])
        .unwrap();
        assert_eq!(c.delete.mode_by_type["file"], DeleteMode::Trash);
        assert_eq!(c.delete.mode_by_type["directory"], DeleteMode::Hard);
        assert_eq!(c.delete.mode_by_type["worktree"], DeleteMode::Archive);
        assert_eq!(c.delete.mode_by_type["branch"], DeleteMode::BackupRef);
        assert_eq!(c.delete.mode_by_type["pr"], DeleteMode::Close);

        // User config accepts `hard` for worktree and local branch.
        let hard = resolve(&[user(json!({
            "delete": {
                "mode-by-type": {
                    "worktree": "hard",
                    "branch": "hard"
                }
            }
        }))])
        .unwrap();
        assert_eq!(hard.delete.mode_by_type["worktree"], DeleteMode::Hard);
        assert_eq!(hard.delete.mode_by_type["branch"], DeleteMode::Hard);

        // Top-level `delete.mode` only accepts file/directory modes.
        for bad_global in ["archive", "backup-ref", "close"] {
            invalid(&[user(json!({ "delete": { "mode": bad_global } }))]);
        }

        // Invalid type/mode pairs fail with BROT203 in any layer.
        for (ty, mode) in [
            ("file", "archive"),
            ("file", "backup-ref"),
            ("file", "close"),
            ("directory", "archive"),
            ("directory", "backup-ref"),
            ("directory", "close"),
            ("worktree", "quarantine"),
            ("worktree", "trash"),
            ("worktree", "close"),
            ("branch", "quarantine"),
            ("branch", "trash"),
            ("branch", "archive"),
            ("branch", "close"),
            ("pr", "quarantine"),
            ("pr", "trash"),
            ("pr", "archive"),
            ("pr", "backup-ref"),
            ("pr", "hard"),
            ("cloud", "hard"),
            ("custom", "quarantine"),
            ("unknown", "archive"),
        ] {
            invalid(&[user(json!({ "delete": { "mode-by-type": { ty: mode } } }))]);
        }

        // Project config allows soft modes per type (including worktree `backup-ref`, P28).
        let proj = resolve(&[project(json!({
            "delete": {
                "mode-by-type": {
                    "file": "quarantine",
                    "directory": "trash",
                    "worktree": "archive",
                    "branch": "backup-ref",
                    "pr": "close"
                }
            }
        }))])
        .unwrap();
        assert_eq!(proj.delete.mode_by_type["worktree"], DeleteMode::Archive);
        assert_eq!(proj.delete.mode_by_type["branch"], DeleteMode::BackupRef);
        assert_eq!(proj.delete.mode_by_type["pr"], DeleteMode::Close);

        // P28-TS01: worktree `backup-ref` is valid in user and project config.
        let wt_bref_user = resolve(&[user(json!({
            "delete": { "mode-by-type": { "worktree": "backup-ref" } }
        }))])
        .unwrap();
        assert_eq!(
            wt_bref_user.delete.mode_by_type["worktree"],
            DeleteMode::BackupRef
        );
        let wt_bref_proj = resolve(&[project(json!({
            "delete": { "mode-by-type": { "worktree": "backup-ref" } }
        }))])
        .unwrap();
        assert_eq!(
            wt_bref_proj.delete.mode_by_type["worktree"],
            DeleteMode::BackupRef
        );

        // Project config still disallows `hard` on every type (BROT203).
        for ty in ["file", "directory", "worktree", "branch"] {
            let e = invalid(&[project(
                json!({ "delete": { "mode-by-type": { ty: "hard" } } }),
            )]);
            assert!(
                e.message.contains("project"),
                "expected project refusal for {ty}: {}",
                e.message
            );
        }
    }

    /// P24-TS02: `[guard] mode` defaults to `off`, accepts `off`/`warn`/`block`,
    /// rejects invalid values and unknown keys (`BROT203`), allows project-layer
    /// tightening (`off -> warn -> block`), and rejects project-layer weakening.
    #[test]
    fn p24_ts02_guard_mode_parsing_and_layer_rules() {
        let def = Config::default();
        assert_eq!(def.guard.mode, GuardMode::Off);
        assert!(GuardMode::Off < GuardMode::Warn);
        assert!(GuardMode::Warn < GuardMode::Block);

        // All valid modes parse and round-trip.
        for (raw, want) in [
            ("off", GuardMode::Off),
            ("warn", GuardMode::Warn),
            ("block", GuardMode::Block),
        ] {
            let c = resolve(&[user(json!({ "guard": { "mode": raw } }))]).unwrap();
            assert_eq!(c.guard.mode, want);
            assert_eq!(c.origin_layers.get("guard.mode"), Some(&Layer::User));
            assert_eq!(raw.parse::<GuardMode>().unwrap(), want);
            assert_eq!(want.to_string(), raw);
        }

        // Invalid values, wrong types, and unknown keys -> BROT203.
        for bad in [
            json!({ "guard": { "mode": "strict" } }),
            json!({ "guard": { "mode": "deny" } }),
            json!({ "guard": { "mode": true } }),
            json!({ "guard": { "enabled": "yes" } }),
            json!({ "guard": { "unknown-key": true } }),
            json!({ "guard": "block" }),
        ] {
            invalid(&[user(bad)]);
        }

        // System -> user override (user may relax or tighten system).
        let sys_to_user = resolve(&[
            system(json!({ "guard": { "mode": "block" } })),
            user(json!({ "guard": { "mode": "warn" } })),
        ])
        .unwrap();
        assert_eq!(sys_to_user.guard.mode, GuardMode::Warn);
        assert_eq!(
            sys_to_user.origin_layers.get("guard.mode"),
            Some(&Layer::User)
        );

        // Project-layer tightening and same-level pinning are allowed.
        for (base_layer, proj_mode, want) in [
            (None, "off", GuardMode::Off),
            (None, "warn", GuardMode::Warn),
            (None, "block", GuardMode::Block),
            (Some("off"), "warn", GuardMode::Warn),
            (Some("off"), "block", GuardMode::Block),
            (Some("warn"), "warn", GuardMode::Warn),
            (Some("warn"), "block", GuardMode::Block),
            (Some("block"), "block", GuardMode::Block),
        ] {
            let mut layers = Vec::new();
            if let Some(m) = base_layer {
                layers.push(user(json!({ "guard": { "mode": m } })));
            }
            layers.push(project(json!({ "guard": { "mode": proj_mode } })));
            let c = resolve(&layers).unwrap();
            assert_eq!(c.guard.mode, want, "base={base_layer:?} proj={proj_mode}");
            assert_eq!(c.origin_layers.get("guard.mode"), Some(&Layer::Project));
        }

        // Project-layer weakening below user or system -> BROT203.
        for (base_mode, proj_mode) in [("warn", "off"), ("block", "warn"), ("block", "off")] {
            let e = invalid(&[
                user(json!({ "guard": { "mode": base_mode } })),
                project(json!({ "guard": { "mode": proj_mode } })),
            ]);
            assert!(
                e.message.contains("guard.mode") && e.message.contains("weaken"),
                "base={base_mode} proj={proj_mode}: {}",
                e.message
            );

            let e = invalid(&[
                system(json!({ "guard": { "mode": base_mode } })),
                project(json!({ "guard": { "mode": proj_mode } })),
            ]);
            assert!(
                e.message.contains("guard.mode") && e.message.contains("weaken"),
                "sys={base_mode} proj={proj_mode}: {}",
                e.message
            );
        }
    }

    /// P30-TS01: `[clean] check-pr-merge` defaults to `auto`, accepts
    /// `auto`/`never`, rejects invalid values/types with `BROT203`, allows
    /// project-layer tightening (`auto -> never`) and equal pinning, and
    /// refuses project-layer loosening (`never -> auto`).
    #[test]
    fn p30_ts01_clean_check_pr_merge_parsing_and_layer_rules() {
        let def = resolve(&[]).unwrap();
        assert_eq!(def.clean.check_pr_merge, CheckPrMerge::Auto);
        assert!(CheckPrMerge::Never < CheckPrMerge::Auto);

        for (raw, want) in [("auto", CheckPrMerge::Auto), ("never", CheckPrMerge::Never)] {
            let c = resolve(&[user(json!({ "clean": { "check-pr-merge": raw } }))]).unwrap();
            assert_eq!(c.clean.check_pr_merge, want);
            assert_eq!(c.origins["clean.check-pr-merge"], "/u/brot_config.toml");
            assert_eq!(c.origin_layers["clean.check-pr-merge"], Layer::User);
            assert_eq!(raw.parse::<CheckPrMerge>(), Ok(want));
            assert_eq!(want.to_string(), raw);
        }

        for bad in [
            json!({ "clean": { "check-pr-merge": "always" } }),
            json!({ "clean": { "check-pr-merge": true } }),
            json!({ "clean": { "check-pr-merge": 1 } }),
        ] {
            invalid(&[user(bad)]);
        }

        // System `never` -> user `auto` is allowed.
        let user_over_sys = resolve(&[
            system(json!({ "clean": { "check-pr-merge": "never" } })),
            user(json!({ "clean": { "check-pr-merge": "auto" } })),
        ])
        .unwrap();
        assert_eq!(user_over_sys.clean.check_pr_merge, CheckPrMerge::Auto);

        // Project tightening and same-level pinning are allowed.
        for (base_layer, proj_val, want) in [
            (None, "auto", CheckPrMerge::Auto),
            (None, "never", CheckPrMerge::Never),
            (Some("auto"), "never", CheckPrMerge::Never),
            (Some("auto"), "auto", CheckPrMerge::Auto),
            (Some("never"), "never", CheckPrMerge::Never),
        ] {
            let mut layers = Vec::new();
            if let Some(v) = base_layer {
                layers.push(user(json!({ "clean": { "check-pr-merge": v } })));
            }
            layers.push(project(json!({ "clean": { "check-pr-merge": proj_val } })));
            let c = resolve(&layers).unwrap();
            assert_eq!(
                c.clean.check_pr_merge, want,
                "base={base_layer:?} proj={proj_val}"
            );
            assert_eq!(c.origin_layers["clean.check-pr-merge"], Layer::Project);
        }

        // Project loosening `never -> auto` (from user or system) is refused with BROT203.
        for base in [
            user(json!({ "clean": { "check-pr-merge": "never" } })),
            system(json!({ "clean": { "check-pr-merge": "never" } })),
        ] {
            let e = invalid(&[
                base,
                project(json!({ "clean": { "check-pr-merge": "auto" } })),
            ]);
            assert!(
                e.message.contains("clean.check-pr-merge") && e.message.contains("loosen"),
                "{}",
                e.message
            );
        }
    }

    /// P29-TS01: `delete.auto-purge`, `delete.quarantine-max-size` (with
    /// binary/SI byte-size parsing and `0`/`unlimited`), and
    /// `delete.notify-when-non-tty` defaults, parsing, formatting, and
    /// user/system-only project-layer `BROT203` restrictions.
    #[test]
    fn p29_ts01_auto_purge_max_size_and_notify_config_and_layer_rules() {
        let def = resolve(&[]).unwrap();
        assert_eq!(def.delete.auto_purge, AutoPurgeMode::Notify);
        assert_eq!(def.delete.quarantine_max_size.text, "10GiB");
        assert_eq!(
            def.delete.quarantine_max_size.bytes,
            Some(10 * 1024 * 1024 * 1024)
        );
        assert!(!def.delete.notify_when_non_tty);

        for (raw, want, canonical) in [
            ("notify", AutoPurgeMode::Notify, "notify"),
            ("on-write", AutoPurgeMode::OnWrite, "on-write"),
            ("background", AutoPurgeMode::OnWrite, "on-write"),
            ("off", AutoPurgeMode::Off, "off"),
        ] {
            let c = resolve(&[user(json!({ "delete": { "auto-purge": raw } }))]).unwrap();
            assert_eq!(c.delete.auto_purge, want);
            assert_eq!(c.origins["delete.auto-purge"], "/u/brot_config.toml");
            assert_eq!(c.origin_layers["delete.auto-purge"], Layer::User);
            assert_eq!(raw.parse::<AutoPurgeMode>(), Ok(want));
            assert_eq!(want.to_string(), canonical);
        }

        // Byte-size parser: binary, SI, decimals, plain bytes, 0/unlimited.
        let cases: &[(&str, Option<u64>)] = &[
            ("0", None),
            ("0B", None),
            ("0GiB", None),
            ("unlimited", None),
            ("UNLIMITED", None),
            ("1", Some(1)),
            ("512B", Some(512)),
            ("1024b", Some(1024)),
            ("1KiB", Some(1024)),
            ("1KB", Some(1_000)),
            ("2MiB", Some(2 * 1024 * 1024)),
            ("2MB", Some(2_000_000)),
            ("10GiB", Some(10 * 1024 * 1024 * 1024)),
            ("10GB", Some(10_000_000_000)),
            ("1.5GiB", Some(1_610_612_736)),
            ("1.5GB", Some(1_500_000_000)),
            ("1TiB", Some(1024_u64.pow(4))),
            ("1TB", Some(1_000_u64.pow(4))),
        ];
        for &(raw, want) in cases {
            let c = resolve(&[user(json!({ "delete": { "quarantine-max-size": raw } }))]).unwrap();
            assert_eq!(c.delete.quarantine_max_size.text, raw);
            assert_eq!(c.delete.quarantine_max_size.bytes, want, "raw={raw}");
        }

        // Formatting helper for human-readable byte counts.
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1 KiB");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(10 * 1024 * 1024), "10 MiB");
        assert_eq!(format_bytes(1_288_490_189), "1.2 GiB");
        assert_eq!(format_bytes(10 * 1024 * 1024 * 1024), "10 GiB");
        assert_eq!(format_bytes(2 * 1024_u64.pow(4)), "2 TiB");

        // `delete.notify-when-non-tty` boolean parsing and system -> user override.
        let c = resolve(&[
            system(json!({
                "delete": {
                    "auto-purge": "off",
                    "quarantine-max-size": "1GiB",
                    "notify-when-non-tty": true,
                }
            })),
            user(json!({
                "delete": {
                    "auto-purge": "notify",
                    "quarantine-max-size": "500MiB",
                    "notify-when-non-tty": false,
                }
            })),
        ])
        .unwrap();
        assert_eq!(c.delete.auto_purge, AutoPurgeMode::Notify);
        assert_eq!(c.delete.quarantine_max_size.bytes, Some(500 * 1024 * 1024));
        assert!(!c.delete.notify_when_non_tty);

        // Invalid values and types -> BROT203.
        for bad in [
            json!({ "delete": { "auto-purge": "cron" } }),
            json!({ "delete": { "auto-purge": true } }),
            json!({ "delete": { "quarantine-max-size": "" } }),
            json!({ "delete": { "quarantine-max-size": "-1GiB" } }),
            json!({ "delete": { "quarantine-max-size": "10G" } }),
            json!({ "delete": { "quarantine-max-size": "10PB" } }),
            json!({ "delete": { "quarantine-max-size": "1.5B" } }),
            json!({ "delete": { "quarantine-max-size": ".5GiB" } }),
            json!({ "delete": { "quarantine-max-size": "5.GiB" } }),
            json!({ "delete": { "quarantine-max-size": "1.2.3GiB" } }),
            json!({ "delete": { "quarantine-max-size": " 10GiB" } }),
            json!({ "delete": { "quarantine-max-size": "999999999999999999TiB" } }),
            json!({ "delete": { "quarantine-max-size": 1024 } }),
            json!({ "delete": { "notify-when-non-tty": "yes" } }),
        ] {
            invalid(&[user(bad)]);
        }

        // Project config may NEVER set any of these keys (even to defaults) -> BROT203.
        for (key, doc) in [
            (
                "delete.auto-purge",
                json!({ "delete": { "auto-purge": "background" } }),
            ),
            (
                "delete.auto-purge",
                json!({ "delete": { "auto-purge": "off" } }),
            ),
            (
                "delete.quarantine-max-size",
                json!({ "delete": { "quarantine-max-size": "10GiB" } }),
            ),
            (
                "delete.quarantine-max-size",
                json!({ "delete": { "quarantine-max-size": "1KiB" } }),
            ),
            (
                "delete.notify-when-non-tty",
                json!({ "delete": { "notify-when-non-tty": false } }),
            ),
        ] {
            let e = invalid(&[project(doc)]);
            assert!(
                e.message.contains(key) && e.message.contains("project config"),
                "key={key}: {}",
                e.message
            );
        }
    }

    /// P31-TS01: `[delete.mode-by-type] remote-branch` accepts `backup-ref`,
    /// `print`, and `hard` in user/system config; keeps local `branch` config
    /// separate; project config forbids `hard` and forbids loosening an
    /// explicit user/system `print` to `backup-ref`.
    #[test]
    fn p31_ts01_remote_branch_mode_by_type_config_rules() {
        for (raw, want) in [
            ("backup-ref", DeleteMode::BackupRef),
            ("print", DeleteMode::Print),
            ("hard", DeleteMode::Hard),
        ] {
            let c = resolve(&[user(json!({
                "delete": { "mode-by-type": { "remote-branch": raw } }
            }))])
            .unwrap();
            assert_eq!(c.delete.mode_by_type.get("remote-branch"), Some(&want));
            assert!(!c.delete.mode_by_type.contains_key("branch"));
            assert_eq!(raw.parse::<DeleteMode>(), Ok(want));
        }

        // Invalid modes for remote-branch fail with BROT203.
        for bad in ["quarantine", "trash", "archive", "close", "delete"] {
            invalid(&[user(json!({
                "delete": { "mode-by-type": { "remote-branch": bad } }
            }))]);
        }

        // Project config forbids `hard`.
        invalid(&[project(json!({
            "delete": { "mode-by-type": { "remote-branch": "hard" } }
        }))]);

        // Project config allows `print` and `backup-ref` when not loosening explicit `print`.
        for ok in ["print", "backup-ref"] {
            let c = resolve(&[project(json!({
                "delete": { "mode-by-type": { "remote-branch": ok } }
            }))])
            .unwrap();
            assert_eq!(
                c.delete.mode_by_type.get("remote-branch"),
                DeleteMode::parse(ok).as_ref()
            );
        }

        // Project config allows tightening user `backup-ref` -> `print`.
        let tightened = resolve(&[
            user(json!({ "delete": { "mode-by-type": { "remote-branch": "backup-ref" } } })),
            project(json!({ "delete": { "mode-by-type": { "remote-branch": "print" } } })),
        ])
        .unwrap();
        assert_eq!(
            tightened.delete.mode_by_type.get("remote-branch"),
            Some(&DeleteMode::Print)
        );

        // Project config forbids loosening user/system `print` -> `backup-ref`.
        for base in [
            user(json!({ "delete": { "mode-by-type": { "remote-branch": "print" } } })),
            system(json!({ "delete": { "mode-by-type": { "remote-branch": "print" } } })),
        ] {
            let e = invalid(&[
                base,
                project(json!({ "delete": { "mode-by-type": { "remote-branch": "backup-ref" } } })),
            ]);
            assert!(
                e.message.contains("remote-branch") && e.message.contains("loosen"),
                "{}",
                e.message
            );
        }
    }

    #[test]
    fn rule_registry_guard_master_switch_and_per_rule_monotonicity() {
        use crate::rules::GuardRuleAction;

        // Default: enabled = true, mode = off -> not active.
        let def = Config::default();
        assert!(def.guard.enabled);
        assert!(!def.guard.is_active());
        assert_eq!(def.guard.effective_rule("rm"), GuardRuleAction::Ignore);

        // Master kill switch turns off ALL guards even when mode = block and rules = block.
        let killed = resolve(&[user(json!({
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
        invalid(&[project(json!({ "guard": { "enabled": false } }))]);
        invalid(&[
            user(json!({ "guard": { "enabled": false } })),
            project(json!({ "guard": { "enabled": true } })),
        ]);

        // Even if project sets mode=block, user's guard.enabled=false still keeps guards off.
        let killed_with_proj = resolve(&[
            user(json!({ "guard": { "enabled": false } })),
            project(json!({ "guard": { "mode": "block", "rules": { "rm": "block" } } })),
        ])
        .unwrap();
        assert!(!killed_with_proj.guard.is_active());
        assert_eq!(
            killed_with_proj.guard.effective_rule("rm"),
            GuardRuleAction::Ignore
        );

        // Per-rule overrides work even when guard.mode is left at off.
        let selective = resolve(&[user(json!({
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
        let blk = resolve(&[user(json!({ "guard": { "mode": "block" } }))]).unwrap();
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
        let tightened = resolve(&[
            user(json!({ "guard": { "mode": "warn" } })),
            project(json!({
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
            user(json!({ "guard": { "mode": "block" } })),
            project(json!({ "guard": { "rules": { "rm": "warn" } } })),
        ]);
        invalid(&[
            user(json!({ "guard": { "rules": { "git-push-delete": "warn" } } })),
            project(json!({ "guard": { "rules": { "git-push-delete": "ignore" } } })),
        ]);

        // Unknown guard rule fails with BROT203 + CLI hint.
        let err = invalid(&[user(json!({ "guard": { "rules": { "rm-rf": "block" } } }))]);
        assert!(
            err.hint.as_deref().unwrap_or("").contains("brot rule list"),
            "{err:?}"
        );
    }

    #[test]
    fn rule_registry_recognize_master_switch_rules_and_parse() {
        use crate::rules::CaptureRuleAction;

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

        let custom = resolve(&[user(json!({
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
        invalid(&[project(json!({ "recognize": { "enabled": false } }))]);
        invalid(&[project(
            json!({ "recognize": { "rules": { "git-branch": "off" } } }),
        )]);
        invalid(&[project(
            json!({ "recognize": { "parse": { "shell-wrapper": false } } }),
        )]);

        // Unknown capture / parse keys rejected with BROT203.
        invalid(&[user(json!({ "recognize": { "rules": { "nope": "on" } } }))]);
        invalid(&[user(json!({ "recognize": { "parse": { "nope": true } } }))]);

        // Fixed Ruff-style rule codes work interchangeably with names across all 3 families.
        let by_code = resolve(&[user(json!({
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
        invalid(&[user(json!({
            "guard": { "rules": { "G104": "warn", "git-push-delete": "block" } }
        }))]);
        invalid(&[user(json!({
            "recognize": { "rules": { "C101": "off", "git-worktree-add": "on" } }
        }))]);
        invalid(&[user(json!({
            "recognize": { "parse": { "P101": false, "abs-bin-path": true } }
        }))]);

        // C401 (`capture.cloud-cli`) is hint-only: `on` is rejected with BROT203 naming C401.
        let err = resolve(&[user(json!({
            "recognize": { "rules": { "C401": "on" } }
        }))])
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
        assert!(err.message.contains("C401"), "{}", err.message);
        let c401_hint = resolve(&[user(json!({
            "recognize": { "rules": { "C401": "hint" } }
        }))])
        .unwrap();
        assert_eq!(
            c401_hint.recognize.effective_rule("cloud-cli"),
            CaptureRuleAction::Hint
        );
        let c401_off = resolve(&[user(json!({
            "recognize": { "rules": { "C401": "off" } }
        }))])
        .unwrap();
        assert_eq!(
            c401_off.recognize.effective_rule("cloud-cli"),
            CaptureRuleAction::Off
        );

        // Cross-alias project-layer weakening (user sets G104="block", project sets git-push-delete="warn") -> BROT203.
        invalid(&[
            user(json!({ "guard": { "rules": { "G104": "block" } } })),
            project(json!({ "guard": { "rules": { "git-push-delete": "warn" } } })),
        ]);
    }

    #[test]
    fn custom_rules_validation_auto_codes_overrides_and_project_refusal() {
        // 1. Valid user custom guard + capture rules, including auto-assigned codes and `[*.rules]` overrides.
        let c = resolve(&[user(json!({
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
        let off = resolve(&[user(json!({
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
        invalid(&[project(json!({
            "guard": { "custom-rules": [{ "name": "x", "argv-prefix": ["foo"] }] }
        }))]);
        invalid(&[project(json!({
            "recognize": { "custom-rules": [{ "name": "x", "argv-prefix": ["foo"] }] }
        }))]);
        invalid(&[
            user(json!({
                "guard": { "custom-rules": [{ "name": "limactl-delete", "code": "UG101", "argv-prefix": ["limactl", "delete"], "action": "block" }] }
            })),
            project(json!({ "guard": { "rules": { "UG101": "block" } } })),
        ]);

        // 4. Invalid names, codes, built-in collisions, cloud action="on", missing locator-from/subtype, >64 cap.
        invalid(&[user(json!({
            "guard": { "custom-rules": [{ "name": "Bad_Name", "argv-prefix": ["x"] }] }
        }))]);
        invalid(&[user(json!({
            "guard": { "custom-rules": [{ "name": "rm", "argv-prefix": ["x"] }] }
        }))]);
        invalid(&[user(json!({
            "guard": { "custom-rules": [{ "name": "ok-one", "code": "G101", "argv-prefix": ["x"] }] }
        }))]);
        invalid(&[user(json!({
            "recognize": { "custom-rules": [{
                "name": "bad-cloud",
                "argv-prefix": ["wrangler", "d1", "create"],
                "object-type": "cloud",
                "action": "on",
                "locator-from": "last-arg"
            }] }
        }))]);
        invalid(&[user(json!({
            "recognize": { "custom-rules": [{
                "name": "missing-loc",
                "argv-prefix": ["cp"],
                "object-type": "directory",
                "action": "on"
            }] }
        }))]);
        invalid(&[user(json!({
            "recognize": { "custom-rules": [{
                "name": "missing-subtype",
                "argv-prefix": ["limactl", "create"],
                "object-type": "custom",
                "action": "on",
                "locator-from": "last-arg"
            }] }
        }))]);
        let too_many: Vec<Value> = (0..65)
            .map(|i| json!({ "name": format!("rule-{i}"), "argv-prefix": ["tool", format!("sub-{i}")] }))
            .collect();
        invalid(&[user(json!({ "guard": { "custom-rules": too_many } }))]);
    }

    #[test]
    fn close_config_defaults_overrides_custom_rules_and_project_refusal() {
        // 1. Defaults: `[close].enabled = true` and every built-in `X###` rule is `on`.
        let def = resolve(&[]).unwrap();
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
        let c = resolve(&[user(json!({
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
        let off = resolve(&[user(json!({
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
            json!({ "close": { "enabled": false } }),
            json!({ "close": { "rules": { "X301": "off" } } }),
            json!({ "close": { "custom-rules": [{
                "name": "rimraf",
                "argv-prefix": ["rimraf"],
                "object-type": "directory",
                "locator-from": "last-arg"
            }] } }),
        ] {
            let err = resolve(&[project(tbl)]).unwrap_err();
            assert_eq!(err.code, ErrorCode::ConfigInvalid);
        }

        // 5. Rejects built-in collisions (including shared short keys like `rm`),
        //    wrong code prefix, duplicate rules in same table, and missing subtype.
        invalid(&[user(json!({
            "close": { "custom-rules": [{
                "name": "rm",
                "argv-prefix": ["rm"],
                "object-type": "file",
                "locator-from": "last-arg"
            }] }
        }))]);
        invalid(&[user(json!({
            "close": { "custom-rules": [{
                "name": "bad-code",
                "code": "UG101",
                "argv-prefix": ["foo"],
                "object-type": "file",
                "locator-from": "last-arg"
            }] }
        }))]);
        invalid(&[user(json!({
            "close": { "rules": { "X301": "off", "rm": "on" } }
        }))]);
        invalid(&[user(json!({
            "close": { "custom-rules": [{
                "name": "missing-sub",
                "argv-prefix": ["limactl", "delete"],
                "object-type": "custom",
                "locator-from": "last-arg"
            }] }
        }))]);
        // `UX000` is outside the documented `UX001`..`UX999` range.
        invalid(&[user(json!({
            "close": { "custom-rules": [{
                "name": "zero-code",
                "code": "UX000",
                "argv-prefix": ["foo"],
                "object-type": "file",
                "locator-from": "last-arg"
            }] }
        }))]);

        // 6. Replacing `[[close.custom-rules]]` in a higher layer clears lower-layer custom `[close.rules]` overrides.
        let replaced = resolve(&[
            system(json!({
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
            user(json!({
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
        let precedence = resolve(&[user(json!({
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

    #[test]
    fn reconcile_config_defaults_layers_sla_tightening_and_project_refusals() {
        // 1. Defaults match locked-in Q5.A ruling (`network = true`, `mode = notify`, `sla = 14d`).
        let def = resolve(&[]).unwrap();
        assert_eq!(def.reconcile.mode, ReconcileMode::Notify);
        for (raw, want, canonical) in [
            ("notify", ReconcileMode::Notify, "notify"),
            ("on-write", ReconcileMode::OnWrite, "on-write"),
            ("background", ReconcileMode::OnWrite, "on-write"),
            ("off", ReconcileMode::Off, "off"),
        ] {
            let c = resolve(&[user(json!({ "reconcile": { "mode": raw } }))]).unwrap();
            assert_eq!(c.reconcile.mode, want);
            assert_eq!(raw.parse::<ReconcileMode>(), Ok(want));
            assert_eq!(want.to_string(), canonical);
        }
        assert!(!def.reconcile.notify_when_non_tty);
        assert_eq!(def.reconcile.local_interval.text, "6h");
        assert!(def.reconcile.network);
        assert_eq!(def.reconcile.network_interval.text, "24h");
        assert_eq!(def.reconcile.verify_after.text, "1m");
        assert_eq!(def.reconcile.verify_window.text, "24h");
        assert_eq!(def.reconcile.max_network_checks, 50);
        assert_eq!(def.reconcile.sla.text, "14d");
        assert_eq!(
            def.reconcile
                .effective_sla("pr", false)
                .map(|s| s.text.as_str()),
            Some("14d")
        );

        // 2. User overrides + per-type SLAs + project tightening shorter only.
        let layered = resolve(&[
            user(json!({
                "reconcile": {
                    "mode": "notify",
                    "notify-when-non-tty": true,
                    "local-interval": "2h",
                    "network": false,
                    "network-interval": "12h",
                    "verify-after": "30s",
                    "verify-window": "6h",
                    "max-network-checks": 25,
                    "sla": "14d",
                    "sla-by-type": {
                        "pr": "7d",
                        "remote-branch": "10d",
                        "cloud": "off"
                    }
                }
            })),
            project(json!({
                "reconcile": {
                    "sla": "10d",
                    "sla-by-type": {
                        "pr": "3d",
                        "worktree": "5d",
                        "cloud": "30d"
                    }
                }
            })),
        ])
        .unwrap();
        assert_eq!(layered.reconcile.mode, ReconcileMode::Notify);
        assert!(layered.reconcile.notify_when_non_tty);
        assert!(!layered.reconcile.network);
        assert_eq!(layered.reconcile.max_network_checks, 25);
        assert_eq!(layered.reconcile.sla.text, "10d");
        assert_eq!(
            layered
                .reconcile
                .effective_sla("pr", false)
                .map(|s| s.text.as_str()),
            Some("3d")
        );
        assert_eq!(
            layered
                .reconcile
                .effective_sla("worktree", false)
                .map(|s| s.text.as_str()),
            Some("5d")
        );
        assert_eq!(
            layered
                .reconcile
                .effective_sla("branch", true)
                .map(|s| s.text.as_str()),
            Some("10d")
        );
        assert_eq!(
            layered
                .reconcile
                .effective_sla("cloud", false)
                .map(|s| s.text.as_str()),
            Some("30d")
        );

        // 3. Project loosening SLA or disabling SLA is refused (`BROT203`).
        for looser in [
            json!({ "reconcile": { "sla": "30d" } }),
            json!({ "reconcile": { "sla": "off" } }),
            json!({ "reconcile": { "sla": "0" } }),
            json!({ "reconcile": { "sla-by-type": { "pr": "20d" } } }),
            json!({ "reconcile": { "sla-by-type": { "pr": "off" } } }),
        ] {
            let err = resolve(&[project(looser)]).unwrap_err();
            assert_eq!(err.code, ErrorCode::ConfigInvalid);
        }

        // 4. All runner/network/interval knobs are strictly user/system-only (`BROT203`).
        for forbidden in [
            json!({ "reconcile": { "mode": "off" } }),
            json!({ "reconcile": { "notify-when-non-tty": true } }),
            json!({ "reconcile": { "local-interval": "1h" } }),
            json!({ "reconcile": { "network": false } }),
            json!({ "reconcile": { "network-interval": "1h" } }),
            json!({ "reconcile": { "verify-after": "10s" } }),
            json!({ "reconcile": { "verify-window": "1h" } }),
            json!({ "reconcile": { "max-network-checks": 10 } }),
        ] {
            let err = resolve(&[project(forbidden)]).unwrap_err();
            assert_eq!(err.code, ErrorCode::ConfigInvalid);
        }

        // 5. Invalid ranges & verify-after > verify-window rejected.
        invalid(&[user(json!({ "reconcile": { "max-network-checks": 0 } }))]);
        invalid(&[user(json!({ "reconcile": { "max-network-checks": 501 } }))]);
        invalid(&[user(json!({ "reconcile": { "local-interval": "0s" } }))]);
        invalid(&[user(json!({
            "reconcile": { "verify-after": "2h", "verify-window": "1h" }
        }))]);
        invalid(&[user(json!({
            "reconcile": { "sla-by-type": { "bogus": "7d" } }
        }))]);

        // 6. Project `remote-branch` cannot loosen user `branch` SLA fallback (`BROT203`).
        let err = resolve(&[
            user(json!({ "reconcile": { "sla-by-type": { "branch": "1d" } } })),
            project(json!({ "reconcile": { "sla-by-type": { "remote-branch": "7d" } } })),
        ])
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfigInvalid);

        // 7. Project may tighten both global `sla = "2d"` and `pr = "7d"` against user `14d`.
        let both_tighter = resolve(&[
            user(json!({ "reconcile": { "sla": "14d" } })),
            project(json!({ "reconcile": { "sla": "2d", "sla-by-type": { "pr": "7d" } } })),
        ])
        .unwrap();
        assert_eq!(both_tighter.reconcile.sla.text, "2d");
        assert_eq!(
            both_tighter
                .reconcile
                .effective_sla("pr", false)
                .map(|s| s.text.as_str()),
            Some("7d")
        );
    }

    #[test]
    fn p36_sweep_config_defaults_layer_guards_and_globs() {
        let def = resolve(&[]).unwrap();
        assert_eq!(def.sweep.remote_branches, SweepRemoteBranches::Auto);
        assert_eq!(
            def.sweep.ignored_allowlist,
            DEFAULT_IGNORED_ALLOWLIST
                .iter()
                .map(|s| (*s).to_owned())
                .collect::<Vec<_>>()
        );
        assert!(def.sweep.is_protected_branch("main"));
        assert!(def.sweep.is_protected_branch("refs/heads/develop"));
        assert!(def.sweep.is_protected_branch("release/v1.2"));
        assert!(!def.sweep.is_protected_branch("feat/p36-status-sweep"));

        // User layer may opt out of remote branches, add build caches, and append protected globs.
        let layered = resolve(&[
            user(json!({
                "sweep": {
                    "remote-branches": "off",
                    "ignored-allowlist": ["target/", "node_modules/", ".next/", "dist/"],
                    "protected-branches": ["deploy/*", "canary"]
                }
            })),
            // Project layer may tighten ignored-allowlist to a subset (or narrower subpath)
            // and add more protected-branches globs.
            project(json!({
                "sweep": {
                    "ignored-allowlist": ["target/debug/", ".next/"],
                    "protected-branches": ["prod-*"]
                }
            })),
        ])
        .unwrap();
        assert_eq!(layered.sweep.remote_branches, SweepRemoteBranches::Off);
        assert_eq!(
            layered.sweep.ignored_allowlist,
            vec!["target/debug/".to_owned(), ".next/".to_owned()]
        );
        assert!(layered.sweep.is_protected_branch("deploy/eu"));
        assert!(layered.sweep.is_protected_branch("prod-blue"));
        assert!(layered.sweep.is_protected_branch("release/2026"));

        // Project layer may not set sweep.remote-branches or widen ignored-allowlist.
        assert_eq!(
            resolve(&[project(json!({ "sweep": { "remote-branches": "off" } }))])
                .unwrap_err()
                .code,
            ErrorCode::ConfigInvalid
        );
        assert_eq!(
            resolve(&[project(
                json!({ "sweep": { "ignored-allowlist": ["target/", "dist/"] } })
            )])
            .unwrap_err()
            .code,
            ErrorCode::ConfigInvalid
        );

        // Stateful patterns and wildcards are hard-forbidden in every layer.
        for bad in [
            ".env",
            ".env.local",
            "data.sqlite",
            "app.sqlite3",
            "app.sqlite3-wal",
            "cache.db",
            "cache.db-wal",
            "cache.db-shm",
            "cache.db-journal",
            "tls.pem",
            "*",
            "**",
            "../target/",
            "/target/",
            "",
        ] {
            let err = resolve(&[user(json!({
                "sweep": { "ignored-allowlist": [bad] }
            }))])
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::ConfigInvalid, "should reject {bad:?}");
        }

        // Hashed JS/TS bundle names containing `.DB-` or `.sqlite.` mid-filename
        // must NOT be misclassified as database files.
        for non_db in [
            "startVitestModuleRunner.DB-7oCpn.js",
            "chunk.db-7oCpn.mjs",
            "adapter.sqlite.js",
            "driver.sqlite-client.d.ts",
            "better-sqlite3",
        ] {
            assert!(
                !is_forbidden_stateful_name(non_db),
                "expected {non_db:?} NOT to match stateful DB suffixes"
            );
        }
        for real_db in [
            "app.db",
            "APP.DB",
            "app.db-wal",
            "app.db-shm",
            "app.db-journal",
            "cache.db-bak",
            "cache.db.bak",
            "dev.sqlite",
            "dev.sqlite2",
            "dev.sqlite3",
            "dev.sqlite-wal",
            "dev.sqlite-shm",
            "dev.sqlite-journal",
            "dev.sqlite3-wal",
            "data.sqlite.bak",
            ".env",
            ".envrc",
            "cert.pem",
        ] {
            assert!(
                is_forbidden_stateful_name(real_db),
                "expected {real_db:?} to match stateful patterns"
            );
        }
    }
}
