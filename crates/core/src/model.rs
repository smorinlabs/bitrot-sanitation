//! Domain model (design §2): identifiers, enums, and stored rows.

use std::fmt;
use std::str::FromStr;

use serde::{Serialize, Serializer};

/// Format a timestamp the way every stored column holds it: UTC RFC 3339
/// with milliseconds, for example `2026-11-12T09:14:03.120Z` (design §3.2).
#[must_use]
pub fn format_ts(ts: jiff::Timestamp) -> String {
    ts.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

macro_rules! id_type {
    ($(#[$doc:meta])* $name:ident, $prefix:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub i64);

        impl $name {
            /// The display prefix, for example `obj`.
            pub const PREFIX: &'static str = $prefix;
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}_{}", $prefix, self.0)
            }
        }

        impl FromStr for $name {
            type Err = String;

            /// Accepts `<prefix>_<n>` or a bare positive `<n>`.
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                let digits = s
                    .strip_prefix(concat!($prefix, "_"))
                    .unwrap_or(s);
                match digits.parse::<i64>() {
                    Ok(n) if n > 0 && !digits.starts_with('+') => Ok(Self(n)),
                    _ => Err(format!("'{s}' is not a {} ID (expected {}_<n>)", $prefix, $prefix)),
                }
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.collect_str(self)
            }
        }
    };
}

id_type!(
    /// An object, `obj_<n>`.
    ObjectId,
    "obj"
);
id_type!(
    /// A registration, `reg_<n>`.
    RegistrationId,
    "reg"
);
id_type!(
    /// A blocker, `blk_<n>`.
    BlockerId,
    "blk"
);
id_type!(
    /// A session, `ses_<n>`.
    SessionId,
    "ses"
);
id_type!(
    /// An action-log entry, `act_<n>`.
    ActionId,
    "act"
);

macro_rules! text_enum {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$vdoc])* $variant),+
        }

        impl $name {
            /// Every value, in declaration order.
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            /// The stored text form.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text),+
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $name {
            type Err = String;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($text => Ok($name::$variant),)+
                    _ => Err(format!(concat!("unknown ", stringify!($name), " '{}'"), s)),
                }
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(self.as_str())
            }
        }
    };
}

text_enum!(
    /// Registration source and trust level (FR-OBJ-5, 5a; D-14).
    ///
    /// Declared lowest trust first, so the derived order is the trust order.
    Source {
        /// No session and no TTY: lowest trust.
        Unattributed => "unattributed",
        /// Inferred by a harness hook.
        Hook => "hook",
        /// An explicit `brot` call from an agent session.
        Agent => "agent",
        /// An agent call made with `--on-behalf-of user` (self-reported).
        AgentRequested => "agent-requested",
        /// A person at a terminal: highest trust.
        Human => "human",
    }
);

impl PartialOrd for Source {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Source {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (*self as u8).cmp(&(*other as u8))
    }
}

impl Source {
    /// Whether a registration from this source validates the object
    /// (FR-OBJ-5b: an explicit agent or human registration).
    #[must_use]
    pub const fn is_explicit(self) -> bool {
        matches!(self, Source::Agent | Source::AgentRequested | Source::Human)
    }

    /// The indefinite article before this source's name in a sentence:
    /// "an unattributed caller", "a hook caller".
    #[must_use]
    pub const fn article(self) -> &'static str {
        match self {
            Source::Unattributed | Source::Agent | Source::AgentRequested => "an",
            Source::Hook | Source::Human => "a",
        }
    }
}

/// An object's trust: the highest source among its registrations
/// (FR-OBJ-5a; design §3.4). `None` when there are no registrations.
pub fn trust_of(sources: impl IntoIterator<Item = Source>) -> Option<Source> {
    sources.into_iter().max()
}

text_enum!(
    /// Lifecycle status (FR-OBJ-4; design §2).
    Status {
        /// Registered and not blocked.
        Active => "active",
        /// At least one open blocker.
        Blocked => "blocked",
        /// Type checks passed (set by `doctor`, P03).
        Ready => "ready",
        /// Claimed by a clean in progress (P05).
        Cleaning => "cleaning",
        /// Moved to quarantine (P05).
        Quarantined => "quarantined",
        /// Cleaned, by `brot` or recorded with `mark-cleaned`.
        Cleaned => "cleaned",
        /// Found missing.
        Gone => "gone",
        /// Pinned: never cleanable until updated.
        Keep => "keep",
    }
);

impl Status {
    /// Whether the object still needs attention (shown by default in `object list`).
    #[must_use]
    pub const fn is_outstanding(self) -> bool {
        !matches!(self, Status::Cleaned | Status::Gone)
    }

    /// Whether entering this status from a non-terminal/non-quarantined status
    /// ends the current resource lifetime for hook registration coalescing.
    #[must_use]
    pub const fn ends_lifetime(self) -> bool {
        matches!(self, Status::Cleaned | Status::Gone | Status::Quarantined)
    }

    /// Whether this derived status owns the unique live locator slot
    /// (`status NOT IN ('cleaned', 'gone', 'quarantined')`; ADR-0001 §2.2).
    #[must_use]
    pub const fn is_live_locator(self) -> bool {
        !self.ends_lifetime()
    }
}

text_enum!(
    /// Plane 1: owner intent for a tracked object (ADR-0001 §2.1).
    Intent {
        /// Eligible for cleanup when safety checks and policy permit.
        Ephemeral => "ephemeral",
        /// Protected from cleanup and from silent `gone` transitions (projects to `keep`).
        Pinned => "pinned",
    }
);

text_enum!(
    /// Plane 2: latest observed external state of a tracked resource (ADR-0001 §2.1).
    ObservedState {
        /// Resource was observed present.
        Exists => "exists",
        /// Resource was observed absent.
        Absent => "absent",
        /// Existence has not been observed or was inconclusive.
        Unknown => "unknown",
    }
);

text_enum!(
    /// Plane 2 confidence paired with non-`unknown` observations (ADR-0001 §2.1).
    ObservedConfidence {
        /// Directly verified against the filesystem, Git, or forge.
        Verified => "verified",
        /// Inferred without direct verification (for example an unverified hook close).
        Unverified => "unverified",
    }
);

text_enum!(
    /// Plane 3: execution & undo ledger state (ADR-0001 §2.1).
    LedgerState {
        /// No active claim, in-flight restore, held quarantine, disposal, or abandonment.
        None => "none",
        /// Active cleanup claim in `clean_claims` (or legacy pre-v4 orphaned `cleaning`).
        Claiming => "claiming",
        /// Transactional restore reservation in progress (`restore_started_at IS NOT NULL`).
        Restoring => "restoring",
        /// Active `held` item exists in `quarantine_items`.
        Quarantined => "quarantined",
        /// Completed cleanup / disposal (may still hold `backup_refs` for restore).
        Disposed => "disposed",
        /// Operator-declared lost via `doctor --fix --assume-lost`.
        Abandoned => "abandoned",
    }
);

/// Three orthogonal object state planes stored on `objects` (schema v16, ADR-0001 §2.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObjectPlanes {
    /// Plane 1: `ephemeral` or `pinned`.
    pub intent: Intent,
    /// Plane 2: `exists`, `absent`, or `unknown`.
    pub observed_state: ObservedState,
    /// Plane 2 confidence: `Some(verified|unverified)` when `observed_state != unknown`,
    /// `None` when `observed_state == unknown`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_confidence: Option<ObservedConfidence>,
    /// Optional content/revision identity of the last observation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_fingerprint: Option<String>,
    /// Optional diagnostic explanation of the observation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_reason: Option<String>,
    /// Optional RFC 3339 UTC timestamp of the observation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    /// Plane 3: active lock or disposal/abandonment ledger state.
    pub ledger_state: LedgerState,
}

impl Default for ObjectPlanes {
    fn default() -> Self {
        Self::ephemeral_unknown()
    }
}

impl ObjectPlanes {
    /// Default planes for a newly registered ephemeral object whose existence
    /// has not been separately recorded.
    #[must_use]
    pub const fn ephemeral_unknown() -> Self {
        Self {
            intent: Intent::Ephemeral,
            observed_state: ObservedState::Unknown,
            observed_confidence: None,
            observed_fingerprint: None,
            observed_reason: None,
            observed_at: None,
            ledger_state: LedgerState::None,
        }
    }

    /// Enforce the M6 three-valued-logic invariant between `observed_state` and
    /// `observed_confidence` (ADR-0001 §2.4).
    ///
    /// # Errors
    /// Returns a human-readable constraint description when invalid.
    pub fn validate(&self) -> Result<(), String> {
        match (self.observed_state, self.observed_confidence) {
            (ObservedState::Unknown, None)
            | (ObservedState::Exists | ObservedState::Absent, Some(_)) => Ok(()),
            (ObservedState::Unknown, Some(c)) => Err(format!(
                "observed_confidence must be NULL when observed_state is 'unknown' (got '{c}')"
            )),
            (state, None) => Err(format!(
                "observed_confidence must be NOT NULL when observed_state is '{state}'"
            )),
        }
    }

    /// Produce updated planes when applying a legacy status transition to `self`.
    ///
    /// Preserves Plane 2 observations when entering `claiming` or `disposed` so
    /// stale worktrees keep verified absence and administrative disposals never
    /// fabricate verified absence.
    #[must_use]
    pub fn apply_status_transition(
        &self,
        target: Status,
        reason: Option<&str>,
        now: Option<&str>,
    ) -> Self {
        let mut next = self.clone();
        match target {
            Status::Keep => {
                next.intent = Intent::Pinned;
                next.ledger_state = LedgerState::None;
            }
            Status::Active | Status::Blocked | Status::Ready => {
                next.intent = Intent::Ephemeral;
                next.ledger_state = LedgerState::None;
                if matches!(
                    (next.observed_state, next.observed_confidence),
                    (ObservedState::Absent, Some(ObservedConfidence::Verified))
                ) {
                    next.observed_state = ObservedState::Unknown;
                    next.observed_confidence = None;
                    next.observed_reason = None;
                    next.observed_at = None;
                }
            }
            Status::Cleaning => {
                next.ledger_state = LedgerState::Claiming;
            }
            Status::Quarantined => {
                next.intent = Intent::Ephemeral;
                next.ledger_state = LedgerState::Quarantined;
                next.observed_state = ObservedState::Absent;
                next.observed_confidence = Some(ObservedConfidence::Verified);
                next.observed_reason = reason.map(str::to_owned);
                next.observed_at = now.map(str::to_owned);
            }
            Status::Cleaned => {
                next.intent = Intent::Ephemeral;
                next.ledger_state = LedgerState::Disposed;
            }
            Status::Gone => {
                next.intent = Intent::Ephemeral;
                next.ledger_state = LedgerState::None;
                next.observed_state = ObservedState::Absent;
                next.observed_confidence = Some(ObservedConfidence::Verified);
                next.observed_reason = reason.map(str::to_owned);
                next.observed_at = now.map(str::to_owned);
            }
        }
        next
    }

    /// Initial planes matching `status` at object creation time.
    #[must_use]
    pub fn for_initial_status(status: Status, now: &str) -> Self {
        Self::ephemeral_unknown().apply_status_transition(status, None, Some(now))
    }
}

/// Validated open-ended harness slug stored in SQLite (`sessions.harness`,
/// `action_log.harness`, `hook_events.harness`) so unknown future harnesses
/// round-trip intact without collapsing into `other` (ADR-0001 §2.4).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HarnessSlug(String);

impl HarnessSlug {
    /// Validate and construct a harness slug.
    ///
    /// Rejects empty, whitespace-only, leading/trailing-whitespace, or
    /// control-character strings.
    ///
    /// # Errors
    /// Returns an error description when `raw` is not a valid harness slug.
    pub fn try_new(raw: impl Into<String>) -> Result<Self, String> {
        let s = raw.into();
        if s.trim().is_empty() {
            return Err("harness slug must not be empty or whitespace-only".to_owned());
        }
        if s != s.trim() {
            return Err(format!(
                "harness slug '{s}' must not have leading or trailing whitespace"
            ));
        }
        if s.chars().any(char::is_control) {
            return Err("harness slug must not contain control characters".to_owned());
        }
        Ok(Self(s))
    }

    /// The stored harness slug text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Resolve to a compiled built-in [`Harness`] variant when supported.
    #[must_use]
    pub fn known_harness(&self) -> Option<Harness> {
        self.0.parse::<Harness>().ok()
    }

    /// Construct from a built-in [`Harness`].
    #[must_use]
    pub fn from_harness(harness: Harness) -> Self {
        Self(harness.as_str().to_owned())
    }
}

impl fmt::Display for HarnessSlug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for HarnessSlug {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for HarnessSlug {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_new(s)
    }
}

impl TryFrom<String> for HarnessSlug {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl TryFrom<&str> for HarnessSlug {
    type Error = String;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<Harness> for HarnessSlug {
    fn from(harness: Harness) -> Self {
        Self::from_harness(harness)
    }
}

impl From<&Harness> for HarnessSlug {
    fn from(harness: &Harness) -> Self {
        Self::from_harness(*harness)
    }
}

impl PartialEq<Harness> for HarnessSlug {
    fn eq(&self, other: &Harness) -> bool {
        self.0 == other.as_str()
    }
}

impl PartialEq<HarnessSlug> for Harness {
    fn eq(&self, other: &HarnessSlug) -> bool {
        self.as_str() == other.0
    }
}

impl PartialEq<str> for HarnessSlug {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for HarnessSlug {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl Serialize for HarnessSlug {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

text_enum!(
    /// Harness that ran a session (FR-SES-1).
    Harness {
        /// Claude Code.
        ClaudeCode => "claude-code",
        /// Codex.
        Codex => "codex",
        /// OpenCode.
        OpenCode => "opencode",
        /// Muse.
        Muse => "muse",
        /// Antigravity.
        Antigravity => "antigravity",
        /// Borg One.
        Borg1 => "borg1",
        /// Pi (`@earendil-works/pi`).
        Pi => "pi",
        /// DeepSeek Harness (`dsh`).
        DeepSeekHarness => "deepseek-harness",
        /// Any other harness.
        Other => "other",
    }
);

impl Harness {
    /// Convert this compiled harness variant into an open-ended [`HarnessSlug`].
    #[must_use]
    pub fn slug(self) -> HarnessSlug {
        HarnessSlug::from_harness(self)
    }
}

text_enum!(
    /// How a session started (FR-SES-1).
    StartSource {
        /// New session.
        Startup => "startup",
        /// Resumed.
        Resume => "resume",
        /// After `/clear`.
        Clear => "clear",
        /// After compaction.
        Compact => "compact",
        /// A fork.
        Fork => "fork",
        /// A subagent.
        Subagent => "subagent",
        /// First seen through an explicit call, not a `SessionStart` (design §10.2).
        Unknown => "unknown",
    }
);

text_enum!(
    /// Session liveness (FR-SES-4, checked in P03).
    Liveness {
        /// Running, or not yet checked.
        Active => "active",
        /// Ended normally.
        Ended => "ended",
        /// Presumed dead by the liveness rules.
        PresumedDead => "presumed-dead",
    }
);

text_enum!(
    /// Blocker kind (FR-OBJ-7a).
    BlockerKind {
        /// A condition `brot` evaluates.
        Checked => "checked",
        /// Free text `brot` lists but never evaluates.
        Agent => "agent",
    }
);

text_enum!(
    /// Blocker state (design §3.2).
    BlockerState {
        /// Not yet satisfied or resolved.
        Open => "open",
        /// `brot` evaluated the condition true (P03).
        Satisfied => "satisfied",
        /// Marked by `blocker resolve`.
        Resolved => "resolved",
    }
);

text_enum!(
    /// Checked-blocker condition kinds (FR-OBJ-7; design §3.2).
    ConditionKind {
        /// PR `<url>` is merged or closed.
        PrMergedOrClosed => "pr-merged-or-closed",
        /// Path `<p>` no longer exists.
        PathAbsent => "path-absent",
        /// Branch `<b>` is merged into its base.
        BranchMerged => "branch-merged",
        /// Object `<id>` is cleaned.
        ObjectCleaned => "object-cleaned",
        /// Cloud resource is gone.
        CloudGone => "cloud-gone",
    }
);

text_enum!(
    /// Action-log action names (FR-OBJ-11; design §3.2).
    Action {
        /// Registration.
        Register => "register",
        /// Field change.
        Update => "update",
        /// Dependency link.
        Link => "link",
        /// Note appended.
        Note => "note",
        /// Blocker added.
        BlockerAdd => "blocker-add",
        /// Blocker resolved.
        BlockerResolve => "blocker-resolve",
        /// Blocker evaluated with a state change (P03).
        BlockerEvaluate => "blocker-evaluate",
        /// Validation (FR-OBJ-5b).
        Validate => "validate",
        /// Clean by `brot` (P05).
        Clean => "clean",
        /// Clean recorded with `mark-cleaned` (FR-OBJ-12).
        CleanManual => "clean-manual",
        /// Clean observed and recorded automatically by a `PostToolUse` close hook.
        CleanHook => "clean-hook",
        /// Restore from quarantine (P05).
        Restore => "restore",
        /// Quarantine purge (P05).
        Purge => "purge",
        /// Adoption (P03).
        Adopt => "adopt",
        /// Safety override (P05).
        Override => "override",
        /// Check command run (P06).
        CheckRun => "check-run",
        /// `doctor` run (P03).
        Doctor => "doctor",
        /// `doctor --fix` run (P03).
        DoctorFix => "doctor-fix",
        /// Stale-open reconciliation (`brot reconcile`).
        Reconcile => "reconcile",
        /// One-shot confirmation of an unverified hook auto-close.
        ReconcileVerify => "reconcile-verify",
        /// False-close reopen when an unverified hook auto-close was still open.
        ReconcileReopen => "reconcile-reopen",
        /// Database import (P03).
        Import => "import",
        /// Database prune (P03).
        Prune => "prune",
    }
);

text_enum!(
    /// Verification state of an auto-closed object.
    CloseVerification {
        /// Confirmed absent/closed locally at hook time or by reconcile verification.
        Verified => "verified",
        /// Closed on a succeeded hook without network/local confirmation yet; due for one-shot verification.
        Unverified => "unverified",
    }
);

text_enum!(
    /// Explicit provenance reason when `needs_validation` is set (Q1 / P36,
    /// amending FR-OBJ-5b).
    ValidationReason {
        /// Auto-captured by a harness hook (`PostToolUse` / `tool-after`).
        HookCapture => "hook-capture",
        /// Registered outside any session and without a TTY.
        Unattributed => "unattributed",
        /// Loaded from another machine via `brot db import`.
        Imported => "imported",
        /// Recovered from an interrupted clean or inconsistent state.
        Recovered => "recovered",
        /// Previously `cleaned`/`gone` object revived by a low-trust registration or reappearance.
        Revived => "revived",
    }
);

/// Provenance and creation-time repository metadata stored on `objects` (schema v14, P36).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ObjectProvenance {
    /// Explicit reason when `needs_validation` is true (`None` when validated
    /// or on legacy v1-v13 rows before derivation).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validation_reason: Option<ValidationReason>,
    /// Branch tip or worktree HEAD commit SHA recorded at capture/registration time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub creation_sha: Option<String>,
    /// Canonical absolute Git common directory containing this object, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_common_dir: Option<String>,
    /// True when a hook capture proved new creation (`C102`/`C103`-`C105`/`C108`,
    /// or `git worktree add -b`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub creation_proving: bool,
}

impl ObjectProvenance {
    /// Empty provenance metadata.
    pub const NONE: ObjectProvenance = ObjectProvenance {
        validation_reason: None,
        creation_sha: None,
        repo_common_dir: None,
        creation_proving: false,
    };

    /// Whether all provenance fields are unset.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.validation_reason.is_none()
            && self.creation_sha.is_none()
            && self.repo_common_dir.is_none()
            && !self.creation_proving
    }
}

/// Auto-close provenance and out-of-band bypass metadata stored on `objects`
/// (schema v10).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CloseMetadata {
    /// Whether the close has been confirmed against reality (`verified` vs `unverified`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified: Option<CloseVerification>,
    /// Rule code that recorded the close (for example `"X202"` or `"UX101"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// Object status immediately prior to out-of-band close (for bypass evals and false-close reopens).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prior_status: Option<Status>,
    /// True when an out-of-band close bypassed `keep`, open blockers (`blocked`), `cleaning`, or tampered `quarantined`.
    pub bypass: bool,
}

impl CloseMetadata {
    /// Empty close metadata (for active objects and objects closed via `brot object clean`).
    pub const NONE: CloseMetadata = CloseMetadata {
        verified: None,
        rule: None,
        prior_status: None,
        bypass: false,
    };

    /// Whether any close metadata field is populated.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.verified.is_none()
            && self.rule.is_none()
            && self.prior_status.is_none()
            && !self.bypass
    }
}

/// A stored object row (design §3.2 `objects`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectRow {
    /// Identity.
    pub id: ObjectId,
    /// `ObjectType` key.
    pub type_key: String,
    /// Subtype (custom types).
    pub subtype: Option<String>,
    /// Canonical locator string, unique per type.
    pub locator_key: String,
    /// Locator fields as JSON text.
    pub locator_json: String,
    /// Lifecycle status.
    pub status: Status,
    /// FR-OBJ-4d flag.
    pub orphaned: bool,
    /// FR-OBJ-5b flag.
    pub needs_validation: bool,
    /// When the status was last confirmed.
    pub status_checked_at: String,
    /// Which fact set the status.
    pub status_reason: String,
    /// Creation time.
    pub created_at: String,
    /// Last change time.
    pub updated_at: String,
    /// The cloud commands (design §11); empty for every other type.
    pub commands: ObjectCommands,
    /// Auto-close provenance and bypass eval metadata (schema v10).
    pub close: CloseMetadata,
    /// Monotonic mutation counter bumped on every object mutation and every
    /// coalesced hook registration (schema v14), used by `reconcile` CAS guards.
    pub revision: i64,
    /// Resource lifetime generation incremented whenever the object transitions
    /// from a live status into `cleaned`, `gone`, or `quarantined` (schema v14),
    /// used to scope hook registration coalescing to the current lifetime.
    pub lifetime: i64,
    /// Validation provenance and creation-time repository metadata (schema v15, P36).
    pub provenance: ObjectProvenance,
    /// Three orthogonal object state planes (schema v16, ADR-0001).
    pub planes: ObjectPlanes,
}

impl ObjectRow {
    /// Whether this object currently owns the unique live locator slot
    /// (`active`, `blocked`, `keep`, `cleaning`; ADR-0001 §2.2).
    #[must_use]
    pub const fn is_live_locator(&self) -> bool {
        self.status.is_live_locator()
    }

    /// Whether this object is still outstanding (`status NOT IN ('cleaned', 'gone')`).
    #[must_use]
    pub const fn is_outstanding(&self) -> bool {
        self.status.is_outstanding()
    }

    /// True when an unverified hook close recorded `absent(unverified)` while
    /// keeping `ledger_state = 'none'` (ADR-0001 §2.2).
    #[must_use]
    pub const fn is_pending_unverified_close(&self) -> bool {
        matches!(
            (
                self.planes.observed_state,
                self.planes.observed_confidence,
                self.planes.ledger_state,
            ),
            (
                ObservedState::Absent,
                Some(ObservedConfidence::Unverified),
                LedgerState::None,
            )
        )
    }

    /// Shared close-verification predicate across `object list --unverified-close`,
    /// `reconcile` Pass 1, and `evaluate::object_cleaned` (ADR-0001 §2.2).
    #[must_use]
    pub const fn needs_close_verification(&self) -> bool {
        self.is_pending_unverified_close()
            || matches!(
                (self.planes.ledger_state, self.close.verified),
                (LedgerState::Disposed, Some(CloseVerification::Unverified))
            )
    }
}

/// An object's stored commands (design §3.2 `objects.delete_command`,
/// `check_command`, `check_timeout_ms`; FR-CLOUD-3, 6, 7). The commands are
/// argument vectors as JSON text, stored as written so an export carries
/// them byte for byte.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObjectCommands {
    /// The delete command: printed by `object clean`, never run.
    pub delete_command: Option<String>,
    /// The check command `brot` runs (exit 0 exists, 1 gone).
    pub check_command: Option<String>,
    /// The check command's timeout in milliseconds; `None` is the default.
    pub check_timeout_ms: Option<i64>,
}

impl ObjectCommands {
    /// No commands: every type but `cloud`, and a cloud object registered
    /// before P06.
    pub const NONE: ObjectCommands = ObjectCommands {
        delete_command: None,
        check_command: None,
        check_timeout_ms: None,
    };
}

/// A new object, before it has an ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewObject {
    /// `ObjectType` key.
    pub type_key: String,
    /// Subtype (custom types).
    pub subtype: Option<String>,
    /// Canonical locator string.
    pub locator_key: String,
    /// Locator fields as JSON text.
    pub locator_json: String,
    /// Initial status.
    pub status: Status,
    /// Initial `needs_validation`.
    pub needs_validation: bool,
    /// Initial status reason.
    pub status_reason: String,
    /// Creation time (also `status_checked_at` and `updated_at`).
    pub now: String,
    /// Initial three-plane state (schema v16, ADR-0001).
    pub planes: ObjectPlanes,
}

/// The stored-status fields one write changes together (FR-OBJ-4a, 4b; ADR-0001).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusUpdate {
    /// Derived status.
    pub status: Status,
    /// Why.
    pub reason: String,
    /// New `needs_validation`.
    pub needs_validation: bool,
    /// New `status_checked_at`: the write time when the status changed or
    /// was checked, else the stored value (FR-OBJ-4b).
    pub checked_at: String,
    /// Write time (`updated_at`).
    pub now: String,
    /// Updated three-plane state written atomically with the derived status.
    pub planes: ObjectPlanes,
}

/// A stored registration (design §3.2 `registrations`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrationRow {
    /// Identity.
    pub id: RegistrationId,
    /// The object.
    pub object_id: ObjectId,
    /// The registering session, if any.
    pub session_id: Option<SessionId>,
    /// Source and trust.
    pub source: Source,
    /// Hook event and rule, or argv.
    pub origin: String,
    /// Time of first registration (preserved on coalesced hook repeats).
    pub created_at: String,
    /// Number of times this registration was observed (`1` initially; incremented
    /// on coalesced hook repeats, schema v14).
    pub seen_count: i64,
    /// Timestamp of the most recent coalesced observation, if seen more than once
    /// (schema v14).
    pub last_seen_at: Option<String>,
    /// Object `lifetime` generation when this registration was recorded (schema v14).
    pub lifetime: i64,
}

/// A stored session (design §3.2 `sessions`, schema v16).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    /// Identity.
    pub id: SessionId,
    /// Harness slug (open-ended validated text since schema v16).
    pub harness: HarnessSlug,
    /// The harness's own session ID.
    pub harness_session_id: String,
    /// Optional harness instance identifier for multi-instance lineage (schema v16).
    pub instance_id: Option<String>,
    /// Start working directory.
    pub start_cwd: Option<String>,
    /// How it started.
    pub start_source: Option<StartSource>,
    /// Transcript location (FR-SES-2).
    pub transcript_path: Option<String>,
    /// Liveness as last stored.
    pub liveness: Liveness,
    /// Start time.
    pub started_at: String,
    /// End time.
    pub ended_at: Option<String>,
    /// The harness process ID recorded at `SessionStart` (FR-HOOK-2).
    pub harness_pid: Option<i64>,
    /// That process's start time, as the liveness port reports it; guards
    /// against PID reuse (design §10.4).
    pub harness_pid_started: Option<String>,
    /// When liveness was last checked (design §10.4).
    pub liveness_checked_at: Option<String>,
    /// The harness's reason for ending it (`clear` drives the same-process
    /// `continues` rule, design §10.3).
    pub end_reason: Option<String>,
    /// When a hook last wrote for it.
    pub last_event_at: Option<String>,
    /// When the session-start context last covered it (FR-STAT-7 "since
    /// the session last saw them").
    pub last_fyi_at: Option<String>,
}

/// How a session ended (design §10.3), written with `liveness = ended`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionEnd {
    /// The harness's reason, as sent.
    pub reason: String,
    /// When.
    pub at: String,
}

/// The process facts liveness reads (design §10.4), written together.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionProcess {
    /// Transcript location (FR-SES-2).
    pub transcript_path: Option<String>,
    /// Harness process ID.
    pub harness_pid: Option<i64>,
    /// That process's start time.
    pub harness_pid_started: Option<String>,
}

/// A session link (design §3.2 `session_links`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLinkRow {
    /// Source session.
    pub src: SessionId,
    /// Destination session.
    pub dst: SessionId,
    /// `continues`, `forked_from`, or `spawned`.
    pub kind: String,
    /// `hook`, `inferred`, or `human`.
    pub link_source: String,
    /// The rule that produced it.
    pub rule: String,
}

/// A stored note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoteRow {
    /// The object.
    pub object_id: ObjectId,
    /// Writing session, if any.
    pub session_id: Option<SessionId>,
    /// Text.
    pub body: String,
    /// Time.
    pub created_at: String,
}

/// A stored `depends_on` link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectLinkRow {
    /// The depending object.
    pub src: ObjectId,
    /// The object depended on.
    pub dst: ObjectId,
    /// Time.
    pub created_at: String,
}

/// A stored blocker (design §3.2 `blockers`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockerRow {
    /// Identity.
    pub id: BlockerId,
    /// The blocked object.
    pub object_id: ObjectId,
    /// Kind.
    pub kind: BlockerKind,
    /// Condition (checked only).
    pub condition: Option<ConditionKind>,
    /// Exact reference.
    pub reference: Option<String>,
    /// Free text (agent only).
    pub text: Option<String>,
    /// State.
    pub state: BlockerState,
    /// Last evaluation result (P03).
    pub last_result: Option<String>,
    /// Last evaluation time (P03).
    pub last_evaluated_at: Option<String>,
    /// Creating session.
    pub created_by_session: Option<SessionId>,
    /// Resolving session.
    pub resolved_by_session: Option<SessionId>,
    /// Resolution note.
    pub resolved_note: Option<String>,
    /// Creation time.
    pub created_at: String,
    /// Resolution time.
    pub resolved_at: Option<String>,
}

/// A new blocker, before it has an ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBlocker {
    /// Kind.
    pub kind: BlockerKind,
    /// Condition (checked only).
    pub condition: Option<ConditionKind>,
    /// Exact reference.
    pub reference: Option<String>,
    /// Free text (agent only).
    pub text: Option<String>,
}

/// One action-log entry (design §3.2 `action_log`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionRow {
    /// Identity (`None` before it is appended).
    pub id: Option<ActionId>,
    /// Time.
    pub ts: String,
    /// Action name.
    pub action: Action,
    /// The object, if any.
    pub object_id: Option<ObjectId>,
    /// The acting session, if any.
    pub session_id: Option<SessionId>,
    /// The acting session's harness slug.
    pub harness: Option<HarnessSlug>,
    /// The actor's trust.
    pub trust: Source,
    /// Machine hostname (FR-HOOK-5b).
    pub hostname: String,
    /// Stable machine ID (FR-HOOK-5b).
    pub machine_id: String,
    /// OS user.
    pub os_user: String,
    /// `brot` version.
    pub brot_version: String,
    /// JSON detail.
    pub detail: String,
}

/// Provenance of a session's reachability in the D-21 scope walk (`SCOPE_CTE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ScopeProvenance {
    /// Reachable via at least one path made exclusively of authoritative
    /// (`hook` or `human`) `continues` / `spawned` links, or the root session itself.
    Authoritative,
    /// Reachable only through paths that traverse at least one `inferred` link.
    Inferred,
}

text_enum!(
    /// What `brot hook` did with one event (design §10.1; `hook_events.outcome`).
    HookOutcome {
        /// Parsed and handled.
        Ok => "ok",
        /// Accepted and deliberately not acted on (an unknown event name,
        /// an untracked tool, a Muse reminder observer).
        Ignored => "ignored",
        /// The payload could not be handled; the hook still exited 0.
        Error => "error",
    }
);

/// One `hook_events` row (design §3.2; FR-HOOK-9 "last event seen").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookEventRow {
    /// Identity (`None` before it is inserted).
    pub id: Option<i64>,
    /// The brot session the event belongs to, when one is already stored.
    pub session_id: Option<SessionId>,
    /// The harness named on the command line.
    pub harness: HarnessSlug,
    /// The event named on the command line, as given (bounded).
    pub event: String,
    /// What happened.
    pub outcome: HookOutcome,
    /// The installed plugin's version, when it could be read.
    pub plugin_version: Option<String>,
    /// When the hook process received the event.
    pub received_at: String,
    /// Exact-once delivery deduplication key for committed `ToolUsed` events
    /// (JSON 5-tuple `[harness, acting_session, event, call_id, tool_fingerprint]`),
    /// `None` otherwise (schema v14).
    pub delivery_key: Option<String>,
}

/// A `quarantine_items` row, the `<n>` of design §9 "Identifiers": it names
/// the attempt directory `<area>/<machine_id>/<obj-id>/<n>/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct QuarantineItemId(pub i64);

impl fmt::Display for QuarantineItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

text_enum!(
    /// `quarantine_items.state` (design §3.2, §9.5).
    QuarantineState {
        /// Written by the step-10a claim; the item may not have moved yet.
        Pending => "pending",
        /// Captured and verified; only a row with `verified_at` is ever held.
        Held => "held",
        /// Ended without anything remaining moved.
        Abandoned => "abandoned",
        /// Moved back to its original path by `object restore`.
        Restored => "restored",
        /// Deleted (`hard`, `quarantine purge`, recovery).
        Purged => "purged",
    }
);

impl QuarantineState {
    /// `pending` or `held`: the states the one-live index covers (design
    /// §3.2 `quarantine_items_one_live`).
    #[must_use]
    pub const fn is_live(self) -> bool {
        matches!(self, QuarantineState::Pending | QuarantineState::Held)
    }
}

/// The phase markers of a `quarantine_items` row (design §3.2, §8.3). Each
/// is committed in its own transaction before the step it permits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuarantineMarker {
    /// `capture_started_at`: before the capture rename.
    CaptureStarted,
    /// `verified_at`: after the post-capture verification.
    Verified,
    /// `destroy_started_at`: before the first deletion of `hard` or a purge.
    DestroyStarted,
    /// `restore_started_at`: before a restore's rename.
    RestoreStarted,
}

impl QuarantineMarker {
    /// The column that holds the marker.
    #[must_use]
    pub const fn column(self) -> &'static str {
        match self {
            QuarantineMarker::CaptureStarted => "capture_started_at",
            QuarantineMarker::Verified => "verified_at",
            QuarantineMarker::DestroyStarted => "destroy_started_at",
            QuarantineMarker::RestoreStarted => "restore_started_at",
        }
    }
}

/// A stored `quarantine_items` row (design §3.2, migration 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuarantineRow {
    /// Identity, the `<n>` of the attempt directory.
    pub id: QuarantineItemId,
    /// The object it holds.
    pub object_id: ObjectId,
    /// Where the item came from.
    pub original_path: String,
    /// The item path (planned at the claim, set again at capture step 3).
    pub quarantine_path: String,
    /// Lifecycle state.
    pub state: QuarantineState,
    /// The step-10a claim time.
    pub created_at: String,
    /// When it became `held`.
    pub moved_at: Option<String>,
    /// When it became `restored` or `purged`.
    pub closed_at: Option<String>,
    /// The random token also written in the attempt's `record.json`.
    pub attempt_token: Option<String>,
    /// The ID in the `area.json` of the area that holds the item.
    pub area_id: Option<String>,
    /// Phase marker: before the capture rename.
    pub capture_started_at: Option<String>,
    /// Phase marker: after the post-capture verification.
    pub verified_at: Option<String>,
    /// Phase marker: before the first deletion.
    pub destroy_started_at: Option<String>,
    /// Phase marker: before a restore's rename.
    pub restore_started_at: Option<String>,
    /// Recorded payload size in bytes at capture time (migration 9, P29).
    /// `None` for legacy pre-v9 rows or pending captures before verification.
    pub size_bytes: Option<i64>,
}

/// Fast read-only summary of held quarantine items and standalone backup refs
/// (P29), computed without touching the filesystem.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuarantineSummary {
    /// Total `held` rows in `quarantine_items`.
    pub held_items: u64,
    /// `held` rows past retention (`moved_at < cutoff`). Unexpired
    /// `destroy_started_at` remainders are retried by `quarantine purge` when
    /// it runs, but do not re-trigger background auto-purge on every command.
    pub expired_items: u64,
    /// Total positive `size_bytes` across all `held` rows.
    pub total_size_bytes: u64,
    /// Total positive `size_bytes` across `held` rows not already selected by
    /// age or `destroy_started_at`.
    pub remaining_size_bytes: u64,
    /// Number of oldest remaining positive-size `held` rows needed to bring
    /// `remaining_size_bytes <= max_size_bytes` (`0` when cap is unset or met).
    pub size_evict_items: u64,
    /// Oldest `moved_at` across all `held` rows.
    pub oldest_held_moved_at: Option<String>,
    /// Oldest `moved_at` across age-expired `held` rows (`moved_at < cutoff`).
    pub oldest_expired_moved_at: Option<String>,
    /// Standalone `held` `backup_refs` rows (not linked to a held quarantine
    /// item) with `created_at < cutoff`.
    pub expired_backup_refs: u64,
    /// Oldest `created_at` across standalone expired `backup_refs`.
    pub oldest_expired_backup_ref_at: Option<String>,
}

impl QuarantineSummary {
    /// Total quarantine items ready to purge (age-expired plus size-cap eviction).
    #[must_use]
    pub const fn ready_items(&self) -> u64 {
        self.expired_items.saturating_add(self.size_evict_items)
    }

    /// Whether auto-purge or `notify` has any work to act on.
    #[must_use]
    pub const fn has_work(&self) -> bool {
        self.expired_items > 0 || self.size_evict_items > 0 || self.expired_backup_refs > 0
    }
}

impl QuarantineRow {
    /// The value of one phase marker.
    #[must_use]
    pub fn marker(&self, marker: QuarantineMarker) -> Option<&str> {
        match marker {
            QuarantineMarker::CaptureStarted => self.capture_started_at.as_deref(),
            QuarantineMarker::Verified => self.verified_at.as_deref(),
            QuarantineMarker::DestroyStarted => self.destroy_started_at.as_deref(),
            QuarantineMarker::RestoreStarted => self.restore_started_at.as_deref(),
        }
    }
}

/// A new `pending` row, written by the step-10a claim (method `rename`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewQuarantineItem {
    /// The object being cleaned.
    pub object_id: ObjectId,
    /// The root's path.
    pub original_path: String,
    /// The planned item path.
    pub quarantine_path: String,
    /// A fresh random token (design §9.5 "Identity check").
    pub attempt_token: String,
    /// The claim time (`created_at`).
    pub now: String,
}

/// A stored `clean_claims` row (design §3.2, migration 4): it exists
/// exactly while its object is `cleaning`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimRow {
    /// The claimed object.
    pub object_id: ObjectId,
    /// The object named on the command line; its own ID for that object.
    pub leader_id: ObjectId,
    /// The status a release restores: `active`, `ready` or `gone`.
    pub prior_status: Status,
    /// The reason that went with it.
    pub prior_reason: String,
    /// The claiming session; `None` for a human or unattributed caller.
    pub session_id: Option<SessionId>,
    /// The delete mode; `None` for types without one.
    pub mode: Option<crate::config::DeleteMode>,
    /// The planned `refs/brot/backup/<obj-id>/<k>`, for git types.
    pub backup_ref: Option<String>,
    /// Phase marker: before `git worktree remove` or `trash::delete`.
    pub effect_started_at: Option<String>,
    /// The claim time.
    pub created_at: String,
}

/// The statuses a claim row may record as its prior status (the
/// `clean_claims.prior_status` CHECK).
pub const CLAIM_PRIOR_STATUSES: &[Status] = &[Status::Active, Status::Ready, Status::Gone];

/// A `backup_refs` row (design §3.2, migration 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct BackupRefId(pub i64);

impl fmt::Display for BackupRefId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

text_enum!(
    /// `backup_refs.state` (design §3.2, migration 8).
    BackupRefState {
        /// Recorded by a clean and held in the Git repository.
        Held => "held",
        /// Restored by `object restore` (and removed from Git if possible).
        Restored => "restored",
        /// Deleted by `quarantine purge` (or already absent in Git / repo missing).
        Purged => "purged",
    }
);

/// A stored `backup_refs` row (design §3.2, migration 8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupRefRow {
    /// Identity.
    pub id: BackupRefId,
    /// The object whose clean created this backup ref.
    pub object_id: ObjectId,
    /// The linked worktree archive `quarantine_items` row, if any.
    pub quarantine_item_id: Option<QuarantineItemId>,
    /// The repository's git common directory (`git rev-parse --git-common-dir`).
    pub repo_common_dir: String,
    /// Full ref name under `refs/brot/backup/...` (never `refs/tags/...`).
    pub ref_name: String,
    /// Commit OID the ref points to.
    pub sha: String,
    /// When the backup ref was recorded.
    pub created_at: String,
    /// Lifecycle state.
    pub state: BackupRefState,
    /// When the row became `restored` or `purged`.
    pub closed_at: Option<String>,
    /// Phase marker: before a standalone backup-ref restore's external effect (schema v16).
    pub restore_started_at: Option<String>,
}

/// A new `held` backup-ref row, written when a clean creates a Git backup ref.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewBackupRef {
    /// The object whose clean created this backup ref.
    pub object_id: ObjectId,
    /// The linked worktree archive `quarantine_items` row, if any.
    pub quarantine_item_id: Option<QuarantineItemId>,
    /// The repository's git common directory (`git rev-parse --git-common-dir`).
    pub repo_common_dir: String,
    /// Full ref name under `refs/brot/backup/...`.
    pub ref_name: String,
    /// Commit OID the ref points to.
    pub sha: String,
    /// Creation time (`created_at`).
    pub now: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_display_and_parse() {
        assert_eq!(ObjectId(7).to_string(), "obj_7");
        assert_eq!("obj_7".parse::<ObjectId>(), Ok(ObjectId(7)));
        assert_eq!("7".parse::<ObjectId>(), Ok(ObjectId(7)));
        assert!("ses_7".parse::<ObjectId>().is_err());
        assert!("obj_0".parse::<ObjectId>().is_err());
        assert!("obj_+1".parse::<ObjectId>().is_err());
        assert_eq!(serde_json::to_string(&SessionId(3)).unwrap(), "\"ses_3\"");
    }

    #[test]
    fn trust_order_matches_fr_obj_5a() {
        use Source::*;
        assert!(Human > AgentRequested && AgentRequested > Agent);
        assert!(Agent > Hook && Hook > Unattributed);
        assert_eq!(trust_of([Hook, Human, Agent]), Some(Human));
        assert_eq!(trust_of([]), None);
    }

    /// "an unattributed caller", never "a unattributed caller".
    #[test]
    fn each_source_takes_its_article() {
        use Source::*;
        let said: Vec<String> = [Unattributed, Hook, Agent, AgentRequested, Human]
            .into_iter()
            .map(|s| format!("{} {s}", s.article()))
            .collect();
        assert_eq!(
            said,
            [
                "an unattributed",
                "a hook",
                "an agent",
                "an agent-requested",
                "a human"
            ]
        );
    }

    #[test]
    fn text_enums_round_trip() {
        for s in Status::ALL {
            assert_eq!(s.as_str().parse::<Status>(), Ok(*s));
        }
        for a in Action::ALL {
            assert_eq!(a.as_str().parse::<Action>(), Ok(*a));
        }
        assert_eq!(Action::ALL.len(), 23);
        for c in CloseVerification::ALL {
            assert_eq!(c.as_str().parse::<CloseVerification>(), Ok(*c));
        }
        for q in QuarantineState::ALL {
            assert_eq!(q.as_str().parse::<QuarantineState>(), Ok(*q));
        }
        for b in BackupRefState::ALL {
            assert_eq!(b.as_str().parse::<BackupRefState>(), Ok(*b));
        }
    }

    #[test]
    fn timestamps_have_milliseconds() {
        let ts: jiff::Timestamp = "2026-11-12T09:14:03.12Z".parse().unwrap();
        assert_eq!(format_ts(ts), "2026-11-12T09:14:03.120Z");
    }
}
