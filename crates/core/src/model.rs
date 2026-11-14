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
        /// Any other harness.
        Other => "other",
    }
);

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
        /// Database import (P03).
        Import => "import",
        /// Database prune (P03).
        Prune => "prune",
    }
);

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
}

/// The stored-status fields one write changes together (FR-OBJ-4a, 4b).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusUpdate {
    /// New status.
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
    /// Time.
    pub created_at: String,
}

/// A stored session (design §3.2 `sessions`, the P02 subset).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    /// Identity.
    pub id: SessionId,
    /// Harness.
    pub harness: Harness,
    /// The harness's own session ID.
    pub harness_session_id: String,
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
    /// The acting session's harness.
    pub harness: Option<Harness>,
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
    pub harness: Harness,
    /// The event named on the command line, as given (bounded).
    pub event: String,
    /// What happened.
    pub outcome: HookOutcome,
    /// The installed plugin's version, when it could be read.
    pub plugin_version: Option<String>,
    /// When the hook process received the event.
    pub received_at: String,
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

    #[test]
    fn text_enums_round_trip() {
        for s in Status::ALL {
            assert_eq!(s.as_str().parse::<Status>(), Ok(*s));
        }
        for a in Action::ALL {
            assert_eq!(a.as_str().parse::<Action>(), Ok(*a));
        }
        assert_eq!(Action::ALL.len(), 19);
    }

    #[test]
    fn timestamps_have_milliseconds() {
        let ts: jiff::Timestamp = "2026-11-12T09:14:03.12Z".parse().unwrap();
        assert_eq!(format_ts(ts), "2026-11-12T09:14:03.120Z");
    }
}
