//! The harness-neutral hook event model (design §10.1; FR-HOOK-1).
//!
//! Every adapter turns one harness payload into a [`Parsed`]: either a
//! [`HookEvent`] that later lanes act on, or an [`Ignored`] with the reason
//! it was not acted on. Adapters normalize harness differences here, so no
//! later lane needs to know which harness puts the parent where:
//!
//! - [`HookEvent::session`] is the parent session's harness ID and
//!   [`HookEvent::subagent`] the child, when the event came from inside a
//!   subagent and the harness says which parent. Claude Code sends the
//!   parent in `session_id`; Muse sends the child there and the parent only
//!   in `MUSE_SESSION_ID` (P04-TS01 D2, D12). When the harness does not say
//!   (OpenCode child tool events; Muse without `MUSE_SESSION_ID`),
//!   `session` is the event's own session and `subagent` is `None`.
//! - A tool use carries what the recognizers need and nothing else: the
//!   command line, its working directory, whether it failed, and its output
//!   for a shell; the path and what is known about creation for a file write.

use std::path::PathBuf;

use serde::Serialize;

use crate::model::{Harness, StartSource};

/// The result of parsing one payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "kebab-case")]
#[expect(
    clippy::large_enum_variant,
    reason = "Parsed is returned once per hook invocation and never stored in collections; keeping HookEvent unboxed preserves pattern matching"
)]
pub enum Parsed {
    /// An event `brot` acts on.
    Event(HookEvent),
    /// Accepted, deliberately not acted on.
    Ignored(Ignored),
}

/// One normalized hook event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookEvent {
    /// The harness that sent it.
    pub harness: Harness,
    /// The parent session's harness ID when the harness names it (always
    /// for subagent start and stop); otherwise the event's own session.
    pub session: String,
    /// The child's harness ID when the event came from inside a subagent;
    /// `None` when it came from the session itself or the harness does not
    /// say (OpenCode child tool events carry only the child's own ID).
    pub subagent: Option<String>,
    /// The session's working directory, when the payload gives one.
    pub cwd: Option<PathBuf>,
    /// The session transcript, when the payload gives one (Muse sends
    /// `null`, D6; OpenCode has none).
    pub transcript: Option<PathBuf>,
    /// Bounded tool-call identifier from the harness payload for `ToolUsed`
    /// events, used for exact-once delivery deduplication (schema v13).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// Opaque harness/plugin instance identifier from a `"v": 2` hook envelope,
    /// persisted in `sessions.instance_id` for SQLite-backed multi-instance
    /// ownership and `clearedFrom` lineage tracking (Migration 16, #9).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    /// Optional harness/shim process ID reported in a `"v": 2` hook envelope.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<i64>,
    /// What happened.
    pub kind: EventKind,
}

/// What a [`HookEvent`] reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum EventKind {
    /// A session started (FR-SES-1). `source` is `unknown` for a value the
    /// harness sent that `brot` does not know.
    SessionStart {
        /// How it started.
        source: StartSource,
        /// The session this one was forked from, when the payload names it
        /// (the OpenCode plugin's optional `forkedFrom`, design §10.3).
        #[serde(skip_serializing_if = "Option::is_none")]
        forked_from: Option<String>,
        /// The session this one replaced by `/clear`, when the payload names
        /// it (the OpenCode plugin's optional `clearedFrom`, P18).
        #[serde(skip_serializing_if = "Option::is_none")]
        cleared_from: Option<String>,
        /// True when a thin shim lazily synthesized a root start from a tool
        /// event (for example headless `opencode run`), suppressing SQLite
        /// `same-instance-clear` inference.
        #[serde(skip_serializing_if = "is_false")]
        synthetic: bool,
    },
    /// A session ended (FR-HOOK-6).
    SessionEnd {
        /// The harness's reason, as sent and bounded (`clear` drives the
        /// same-process `continues` rule, design §10.3). `unknown` when the
        /// payload has none.
        reason: String,
    },
    /// Instance-wide or directory-scoped shutdown (`"v": 2` envelope with
    /// `instance_id` and no single `session`, ending every active session
    /// owned by `(harness, instance_id)` in SQLite).
    InstanceShutdown {
        /// When `Some`, end only active sessions whose `start_cwd` matches
        /// this exact absolute path; when `None`, end all active sessions for
        /// the instance.
        #[serde(skip_serializing_if = "Option::is_none")]
        scope_cwd: Option<PathBuf>,
        /// Bounded end reason (typically `"shutdown"`).
        reason: String,
    },
    /// A tool the recognizers read ran.
    ToolUsed {
        /// The tool use.
        tool: ToolUse,
    },
    /// A shell tool is about to run (`PreToolUse` / `tool.execute.before`, P24).
    PreToolUse {
        /// The shell command line about to run.
        command: String,
        /// The working directory the command will run in, when known and absolute.
        cwd: Option<PathBuf>,
    },
    /// A structured non-shell destructive tool is about to run (`ExitWorktree`,
    /// `apply_patch` deletes, `mcp__codex_apps__github_update_pull_request`).
    PreToolTargets {
        /// Structured targets evaluated by the pre-tool guard.
        targets: Vec<PreToolTarget>,
    },
    /// A subagent started; [`HookEvent::session`] is its parent.
    SubagentStart {
        /// The child's harness ID.
        child: String,
        /// The harness's agent type, when sent.
        agent_type: Option<String>,
    },
    /// A subagent stopped. Muse sends several stops per child (D3), so a
    /// handler must treat a repeated stop as already handled.
    SubagentStop {
        /// The child's harness ID.
        child: String,
    },
    /// The context was compacted (`PostCompact`).
    Compacted,
    /// One execution turn ended without ending the session (OpenCode
    /// `execution-ended` other than `shutdown`, FR-HOOK-12; Antigravity
    /// `Stop`). FR-HOOK-13 derives a subagent stop from a child's executions.
    ExecutionEnded {
        /// `succeeded`, `failed`, or the interrupt / termination reason.
        reason: String,
    },
}

fn is_true(v: &bool) -> bool {
    *v
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// A tool use the recognizers (FR-OBJ-9) read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "tool", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum ToolUse {
    /// A shell command.
    Shell {
        /// The command line, exactly as the agent wrote it.
        command: String,
        /// Where it ran, when the payload says.
        cwd: Option<PathBuf>,
        /// Whether it failed: a failure event or a non-zero exit (and, for
        /// OpenCode and Muse, an exit status the payload does not give;
        /// Codex never gives one and counts as succeeded). A recognizer
        /// registers nothing for a failed command.
        failed: bool,
        /// Whether the harness payload explicitly confirmed an exit status or
        /// success/failure channel (`false` on Codex plain-string responses
        /// without an exit code, and on Muse `background_running`).
        #[serde(skip_serializing_if = "is_true")]
        exit_known: bool,
        /// Whether the command is still running in the background and has not
        /// exited yet (Muse `execution_state: "background_running"`).
        #[serde(skip_serializing_if = "is_false")]
        pending: bool,
        /// Its output, when the payload gives it (`gh pr create` prints the
        /// PR URL).
        output: Option<String>,
    },
    /// A file-write tool succeeded.
    FileWrite {
        /// The path written.
        path: WritePath,
        /// What is known about whether the write created the file.
        change: FileChange,
    },
    /// Multiple file creations from one structured patch tool (Codex `apply_patch`).
    FileWrites {
        /// Every created file path in patch order.
        writes: Vec<WritePath>,
    },
    /// Mixed file creations and deletions from one structured patch tool (Codex `apply_patch`).
    Patch {
        /// Every created file path in patch order.
        writes: Vec<WritePath>,
        /// Every deleted file target in patch order.
        deletes: Vec<PreToolTarget>,
    },
    /// Built-in harness worktree creation (Claude Code `EnterWorktree`).
    WorktreeCreated {
        /// Absolute worktree path reported by the harness.
        path: PathBuf,
        /// Optional new branch name reported by the harness.
        #[serde(skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        /// Session working directory, if known.
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<PathBuf>,
    },
    /// Structured pull request creation (Codex MCP `github_create_pull_request`).
    PrCreated {
        /// Pull request URL.
        url: String,
        /// Session working directory, if known.
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<PathBuf>,
    },
    /// Structured non-shell close/delete tool call that succeeded (`ExitWorktree(remove)`,
    /// pure-delete `apply_patch`, or `mcp__codex_apps__github_update_pull_request(state="closed")`).
    CloseTargets {
        /// Structured close targets evaluated by post-tool auto-close capture.
        targets: Vec<PreToolTarget>,
        /// Optional response text for error checking (e.g. Codex MCP responses).
        #[serde(skip_serializing_if = "Option::is_none")]
        output: Option<String>,
    },
}

/// One structured non-shell pre-tool guard target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PreToolTarget {
    /// Claude Code `ExitWorktree` with `action == "remove"`.
    HarnessWorktreeRemove {
        /// Target worktree path (explicit `worktreePath` or session `cwd`).
        path: PathBuf,
        /// Session working directory, if known.
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<PathBuf>,
    },
    /// Codex MCP `github_update_pull_request` with `state == "closed"`.
    McpPrClose {
        /// Canonical PR URL if constructed from `url` or `owner`/`repo`/`pull_number`.
        #[serde(skip_serializing_if = "Option::is_none")]
        url: Option<String>,
        /// PR number if known.
        #[serde(skip_serializing_if = "Option::is_none")]
        number: Option<u64>,
        /// `owner/repo` if known.
        #[serde(skip_serializing_if = "Option::is_none")]
        repo: Option<String>,
        /// Session working directory, if known.
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<PathBuf>,
    },
    /// Codex `apply_patch` deleting a file (`*** Delete File: <path>`).
    PatchDelete {
        /// Resolved path to the deleted file.
        path: PathBuf,
        /// Session working directory, if known.
        #[serde(skip_serializing_if = "Option::is_none")]
        cwd: Option<PathBuf>,
    },
}

/// The path a file-write tool wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "path", rename_all = "kebab-case")]
pub enum WritePath {
    /// An absolute path: from the payload, or a relative one joined to the
    /// payload's absolute working directory.
    Absolute(PathBuf),
    /// A relative path whose base the payload does not give (OpenCode's
    /// `write` tool). Never resolved against the hook process's own cwd.
    Relative(PathBuf),
}

/// Whether a file write created the file (design §10.3: "new file, not an
/// edit"; V3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum FileChange {
    /// The harness says it created the file (Claude Code `type: create`).
    Created,
    /// The harness says it changed an existing file.
    Modified,
    /// The harness does not say. Muse's patch shape and OpenCode's result
    /// text are not taken as evidence (D5, "no guessing").
    Unknown,
}

/// Why an event was accepted and not acted on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ignored {
    /// The reason.
    pub reason: IgnoreReason,
}

/// The reasons for [`Ignored`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", content = "detail", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum IgnoreReason {
    /// The event name is not one `brot` handles for this harness, for
    /// example `user-prompt-submit`. The payload is not read.
    UnknownEvent,
    /// A tool the recognizers do not read.
    UntrackedTool(String),
    /// A file-write tool that failed wrote nothing to register.
    FailedFileWrite,
    /// A Muse built-in reminder observer (`*-reminder`), which starts and
    /// stops on every turn (D3).
    ReminderObserver(String),
    /// A Muse subagent event without `MUSE_SESSION_ID`, so the parent is
    /// unknown (D2). No link is guessed.
    NoParentSession,
    /// A tool event with no `tool_name`.
    NoToolName,
    /// A Codex `hook_event_name` that does not name the event even ignoring
    /// case and separators. Codex is not captured, so this is not treated
    /// as an error (H5).
    EventNameMismatch,
    /// A shell tool whose command is not a string (an argument array, or
    /// absent).
    UnreadableCommand,
    /// A `SessionEnd` arrived for a session that `brot` has never seen
    /// (for example Claude Code's spurious `SessionEnd` on `--resume` or
    /// `--fork-session`, P20).
    UnstartedSession,
    /// A `pre-tool` event arrived while `[guard] mode = "off"` (the default,
    /// preserving v1 pass-through behavior; P24).
    GuardDisabled,
    /// A `PostToolUse`-class event whose delivery key was already committed
    /// (schema v14 exact-once delivery deduplication).
    DuplicateDelivery,
    /// A tool call targeted a remote execution host (`exec.host` set in
    /// DeepSeek Harness), so its paths do not belong to the local machine.
    RemoteHost,
    /// A `SessionStart` (`startup`) arrived from a different plugin instance
    /// (`instance_id`) for a session that is already active under another
    /// instance, so ownership and FYI state are preserved without duplicate
    /// startup work.
    DuplicateInstanceStart,
}

impl Ignored {
    pub(crate) fn parsed(reason: IgnoreReason) -> Parsed {
        Parsed::Ignored(Self { reason })
    }
}
