//! The hook dispatcher (design §10.1, §10.3, §10.4; P04-T02, P04-T03):
//! what `brot hook` does with a parsed event.
//!
//! - **Sessions.** Every session an event names is created on first sight
//!   (except `SessionEnd`, which ignores sessions `brot` has never seen so
//!   spurious unstarted ends do not create bogus `unknown` rows, P20),
//!   revived when presumed dead (§10.4), and stamped with `last_event_at`. A
//!   session start records its source, directory, transcript, and the
//!   harness process; a session end marks an already-known session `ended`
//!   and never deletes anything.
//! - **Links**, only from the evidence §10.3 names (§7: missing links never
//!   guess): `spawned` from a subagent event's explicit parent and child
//!   (`link_source = hook`); `forked_from` from a parent the payload names
//!   (the OpenCode plugin's `forkedFrom`, `hook`), else from the harness's
//!   own records
//!   (FR-HOOK-3, `inferred`); `continues` from the same-process `/clear`
//!   rule (`inferred`).
//! - **Registrations.** A tool use runs the recognizers; the candidates are
//!   canonicalized and filtered in [`HookHandler::gather`], and each
//!   accepted one is registered in the transaction with `source = hook`
//!   through the same rules as `object register`
//!   (`Services::record_registration`).
//!
//! - **Session-start context** (FR-STAT-7): a session start renders the
//!   context from stored rows ([`super::fyi`]) and stamps `last_fyi_at` in
//!   the same transaction.
//! - **Post-compaction context** (P21, T4 `SL-04`): renders tracked objects
//!   and blockers from stored rows ([`super::fyi`]), stamps `last_fyi_at` on
//!   success, skips context fail-open on read failure, and never starts a
//!   background refresh (`NFR-2`). Claude Code discards `PostCompact` stdout
//!   and immediately fires `SessionStart` (`source = "compact"`), so Claude
//!   Code renders on `SessionStart` (`StartSource::Compact`) while
//!   `PostCompact` stamps `last_event_at` only; Codex, Muse, and OpenCode
//!   render on `EventKind::Compacted`.
//! - **Background refresh** (FR-STAT-6): when `session-start` is in
//!   `evaluate.triggers` and the scope has a checked blocker to evaluate,
//!   `after_commit` asks the [`RefreshPort`] to start the detached refresh.
//!
//! The phases follow [`HookDispatcher`]: process and git queries happen in
//! `gather`, outside any transaction (§5); `apply` only writes.

use std::path::Path;

use crate::clean::CleanEnv;
use crate::config::{Config, RecognizeConfig};
use crate::error::{BrotError, ErrorCode};
use crate::hook::dispatch::{Applied, HookDispatcher};
use crate::hook::output::HookOutput;
use crate::hook::{
    EventKind, FileChange, HookEvent, IgnoreReason, PreToolTarget, ToolUse, WritePath,
};
use crate::model::{
    Harness, Liveness, SessionEnd, SessionId, SessionLinkRow, SessionProcess, SessionRow, Source,
    StartSource,
};
use crate::ports::{HarnessRecordsPort, LivenessPort, ProcessPort, RefreshPort};
use crate::recognize::{
    Accepted, Candidate, Change, CommandCall, DeleteCall, DeleteRule, DeleteTarget, Exclusions,
    Rule, filter_candidates, recognize_closes_with_config, recognize_command_with_config,
    recognize_deletes_with_config, recognize_file_write,
};
use crate::rules::{CaptureRuleAction, GuardRuleAction};
use crate::store::{InstanceCwdFilter, StoreResult, StoreTx};
use crate::types::RawLocator;

use super::close::PreparedClose;
use super::guard::PreparedGuard;
use super::{Actor, Prepared, Services};

/// The ports the dispatcher reads besides [`Services::ports`].
#[derive(Clone, Copy)]
pub struct HookPorts<'a> {
    /// The hook's parent and the process table (harness PID, §10.4).
    pub processes: &'a dyn ProcessPort,
    /// Process start times, in the format liveness compares (§10.4).
    pub liveness: &'a dyn LivenessPort,
    /// The harnesses' own session records (FR-HOOK-3).
    pub records: &'a dyn HarnessRecordsPort,
}

/// Loads `[recognize]` for a directory (the event's working directory picks
/// the project file, design §13).
pub type RecognizeLoader<'a> = dyn Fn(Option<&Path>) -> Result<RecognizeConfig, BrotError> + 'a;

/// Loads the effective [`Config`] for a directory (used by `pre-tool` to read
/// `[guard]` and `[deny]`, design §13; P24).
pub type GuardConfigLoader<'a> = dyn Fn(Option<&Path>) -> Result<Config, BrotError> + 'a;

/// Lazily builds [`CleanEnv`] for deny-list checks in `pre-tool` (called only
/// when `[guard] mode` is `warn`/`block` and a destructive command is parsed).
pub type CleanEnvLoader<'a> = dyn Fn() -> Option<CleanEnv> + 'a;

/// Whether `session-start` is in `evaluate.triggers` for a directory (the
/// event's working directory; a project file may not change the key,
/// design §13). The loader answers `false` when the configuration cannot
/// be read: no network call the configuration did not ask for (NFR-2).
pub type TriggerLoader<'a> = dyn Fn(Option<&Path>) -> bool + 'a;

/// The dispatcher `brot hook` runs.
pub struct HookHandler<'a> {
    /// Types, local ports, and host facts. Its store is never opened here:
    /// `apply` writes through the transaction it is given.
    pub svc: Services<'a>,
    /// Process, liveness, and harness-record ports.
    pub ports: HookPorts<'a>,
    /// The event name as the harness's hook declaration gave it: the
    /// `<event>` half of a registration's `origin`.
    pub event_name: &'a str,
    /// The user's home directory, for `~` and the FR-OBJ-9a exclusions.
    pub home: Option<&'a Path>,
    /// The hook's environment redirects git (`GIT_DIR` and siblings): no
    /// git object is registered (P04 review R8).
    pub git_env: bool,
    /// Reads `[recognize]`; called only when a file write is a candidate.
    pub recognize: &'a RecognizeLoader<'a>,
    /// Reads the layered configuration for `pre-tool` (`[guard]` / `[deny]`).
    pub guard_config: &'a GuardConfigLoader<'a>,
    /// Builds [`CleanEnv`] lazily for `pre-tool` deny-list checks.
    pub clean_env: &'a CleanEnvLoader<'a>,
    /// Reads whether the session-start trigger is on; called only at a
    /// session start.
    pub session_start_trigger: &'a TriggerLoader<'a>,
    /// Starts the detached background refresh (FR-STAT-6).
    pub refresh: &'a dyn RefreshPort,
}

/// The harness process recorded at session start (design §10.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessProcess {
    /// Its PID.
    pub pid: i64,
    /// Its start time, as [`LivenessPort::process_started`] reports it.
    pub started: String,
}

/// One accepted hook creation candidate enriched with pre-transaction probes.
#[derive(Debug)]
pub struct EnrichedAccepted {
    accepted: Accepted,
    on_disk: crate::clean::deny::OnDisk,
    creation_sha: Option<String>,
    repo_common_dir: Option<String>,
    creation_proving: bool,
}

/// What [`HookHandler::gather`] found.
#[derive(Debug)]
pub enum HookFacts {
    /// Nothing to gather for this event.
    Nothing,
    /// A session start.
    Start {
        /// Physical cwd at event time, before a symlink can be retargeted.
        physical_cwd: Option<std::path::PathBuf>,
        /// The harness process, when it could be determined.
        process: Option<HarnessProcess>,
        /// The fork parent's harness session ID, from the harness's own
        /// records.
        forked_from: Option<String>,
        /// Whether `session-start` is in `evaluate.triggers`.
        refresh_enabled: bool,
        /// When a conflicting active `instance_id` owner already had a
        /// recorded `harness_pid` that was verified gone or reused in
        /// `gather`, records `(pid, started)` so `apply` can verify the row
        /// did not change and allow restart takeover without I/O inside `tx`.
        dead_owner_process: Option<(i64, Option<String>)>,
    },
    /// A tool use: the creation candidates to register and/or close targets to record.
    Tool {
        /// The accepted creation candidates, in command order, enriched with
        /// gathered disk/provenance metadata.
        accepted: Vec<EnrichedAccepted>,
        /// How many candidates the registration type check dropped (a
        /// directory written as a file, design §9.4): only those are lost;
        /// the others are recorded.
        contradicted: usize,
        /// Prepared post-tool auto-close targets (already locally verified where local).
        closes: PreparedClose,
    },
    /// A `pre-tool` event while `[guard] mode = "off"` (default pass-through).
    PreToolOff,
    /// A `pre-tool` event in `warn`/`block` mode whose command contains no
    /// raw-delete verb (zero-spawn fast path).
    PreToolBenign,
    /// A `pre-tool` event in `warn`/`block` mode with resolved destructive targets.
    PreTool {
        /// Targets resolved outside the database transaction.
        prepared: PreparedGuard,
    },
    /// Gathering failed; `apply` fails with this, so the event is recorded
    /// as `error` and nothing else is written.
    Failed(BrotError),
}

/// Command names that are a shell the harness may run a hook command
/// through (design §10.4).
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash"];

/// The bare name of a `ps -o comm=` value: the last path component, without
/// a login shell's leading `-`.
fn binary_name(command: &str) -> &str {
    let base = command.trim().rsplit('/').next().unwrap_or_default();
    base.strip_prefix('-').unwrap_or(base)
}

/// Whether `command` is the harness's own binary (design §10.4, V8): as
/// captured, `claude` for Claude Code, `muse-bin-<version>` for Muse (D11),
/// the native `codex` binary for Codex (P18), `borg1` for Borg One, and
/// standalone `pi` binaries for Pi (Node-hosted Pi installs report `node` and
/// keep `harness_pid = NULL`, relying on `transcript_path` mtime). OpenCode
/// and Antigravity never match: their harness PID stays NULL rather than
/// being guessed.
fn is_harness_binary(harness: Harness, command: &str) -> bool {
    let name = binary_name(command);
    match harness {
        Harness::ClaudeCode => name == "claude",
        Harness::Muse => name.starts_with("muse-bin-"),
        Harness::Codex => name == "codex",
        Harness::Borg1 => name == "borg1",
        Harness::Pi => name == "pi",
        Harness::OpenCode | Harness::Antigravity | Harness::DeepSeekHarness | Harness::Other => {
            false
        }
    }
}

/// The harness process for a hook whose parent is `ports.processes.parent`
/// (design §10.4), or `None` when it cannot be determined: the parent, or
/// its parent when the parent is a shell (one level only), provided that
/// process is the harness's own binary and its start time can be read.
#[must_use]
pub fn harness_process(harness: Harness, ports: &HookPorts<'_>) -> Option<HarnessProcess> {
    let info = |pid| ports.processes.info(pid).ok().flatten();
    let mut pid = ports.processes.parent()?;
    let mut process = info(pid)?;
    if SHELLS.contains(&binary_name(&process.command)) {
        pid = process.ppid;
        process = info(pid)?;
    }
    if !is_harness_binary(harness, &process.command) {
        return None;
    }
    let started = ports.liveness.process_started(pid).ok().flatten()?;
    Some(HarnessProcess { pid, started })
}

/// The rule recorded on a `spawned` link: where the event named the parent
/// (design §10.3).
const fn spawn_rule(harness: Harness) -> &'static str {
    match harness {
        Harness::Muse => "env.MUSE_SESSION_ID",
        Harness::OpenCode => "payload.data.parentID",
        Harness::Antigravity => "payload.rootConversationId",
        Harness::Borg1 => "payload.parent_session_id",
        Harness::DeepSeekHarness => "payload.parentSessionId",
        Harness::ClaudeCode | Harness::Codex | Harness::Pi | Harness::Other => "payload.agent_id",
    }
}

/// The rule recorded on a `continues` link named in the hook payload.
const fn clear_payload_rule(harness: Harness) -> &'static str {
    match harness {
        Harness::Borg1 => "payload.cleared_from",
        _ => "payload.clearedFrom",
    }
}

/// The rule recorded on a `forked_from` link named in the hook payload.
const fn fork_payload_rule(harness: Harness) -> &'static str {
    match harness {
        Harness::Borg1 => "payload.forked_from",
        _ => "payload.forkedFrom",
    }
}

/// The rule recorded on a `forked_from` link read from the harness's own
/// records (FR-HOOK-3). Only OpenCode has a reader (design §10.3).
const fn fork_rule(harness: Harness) -> &'static str {
    match harness {
        Harness::OpenCode => "opencode.session_v2.fork_session_id",
        Harness::Muse => "muse.sessions.msp_fork_source_session_id",
        Harness::ClaudeCode
        | Harness::Codex
        | Harness::Antigravity
        | Harness::Borg1
        | Harness::Pi
        | Harness::DeepSeekHarness
        | Harness::Other => "harness-records",
    }
}

/// Resolve the harness process for `event`: prefers the OS parent-process walk
/// ([`harness_process`]), falling back to a validated `"v": 2` envelope `pid`
/// only when that PID also names the harness's own binary and reports a start
/// time (preserving NULL `harness_pid` for shared-server harnesses).
fn harness_process_for_event(event: &HookEvent, ports: &HookPorts<'_>) -> Option<HarnessProcess> {
    if let Some(proc) = harness_process(event.harness, ports) {
        return Some(proc);
    }
    let pid = event.pid?;
    let info = ports.processes.info(pid).ok().flatten()?;
    if !is_harness_binary(event.harness, &info.command) {
        return None;
    }
    let started = ports.liveness.process_started(pid).ok().flatten()?;
    Some(HarnessProcess { pid, started })
}

/// The same-process `continues` rule's name (design §10.3).
const SAME_PROCESS_CLEAR: &str = "same-process-clear";

/// The SQLite-backed same-instance `continues` rule's name (`sessions.instance_id`
/// + `sessions_instance_cwd`, Migration 16 / #9).
const SAME_INSTANCE_CLEAR: &str = "same-instance-clear";

/// The registration type check (design §9.4, from P05) of an event's
/// candidates, outside the write transaction: a contradiction drops only
/// its own candidate (P14-T06) and is counted; a path that cannot be read
/// still fails the event.
///
/// # Errors
/// `BROT101` when a candidate's path cannot be read.
fn type_checked(
    candidates: Vec<Accepted>,
    ports: &crate::ports::Ports<'_>,
) -> Result<(Vec<(Accepted, crate::clean::deny::OnDisk)>, usize), BrotError> {
    let mut accepted = Vec::new();
    let mut contradicted = 0;
    for a in candidates {
        match crate::clean::deny::check_registration_type(&a.locator, ports) {
            Ok(on_disk) => accepted.push((a, on_disk)),
            Err(e) if e.code == ErrorCode::Usage => contradicted += 1,
            Err(e) => return Err(e),
        }
    }
    Ok((accepted, contradicted))
}

/// Convert structured [`PreToolTarget`]s into [`DeleteTarget`]s (shared by
/// `PreToolTargets` guards and `PostToolUse` structured auto-close).
fn pre_targets_to_delete_targets(items: &[PreToolTarget]) -> Vec<DeleteTarget> {
    items
        .iter()
        .map(|t| match t {
            PreToolTarget::HarnessWorktreeRemove { path, cwd } => DeleteTarget::Worktree {
                path: path.clone(),
                cwd: cwd.clone(),
                rule: DeleteRule::HarnessWorktreeRemove,
            },
            PreToolTarget::McpPrClose {
                url,
                number,
                repo,
                cwd,
            } => DeleteTarget::Pr {
                url: url.clone(),
                number: *number,
                repo: repo.clone(),
                cwd: cwd.clone(),
                rule: DeleteRule::McpPrClose,
            },
            PreToolTarget::PatchDelete { path, cwd } => DeleteTarget::Path {
                path: path.clone(),
                cwd: cwd.clone(),
                recursive: false,
                rule: DeleteRule::PatchDelete,
            },
        })
        .collect()
}

/// Outcome of applying a [`EventKind::SessionStart`] event.
enum SessionStartOutcome {
    /// Session was created, reopened, or updated normally.
    Started(SessionId),
    /// Duplicate `startup` from another plugin instance while the session is
    /// already active under a different `instance_id` (#9).
    DuplicateInstance(SessionId),
}

/// The end reason a subagent stop writes on the child.
const SUBAGENT_STOP: &str = "subagent-stop";

impl HookHandler<'_> {
    /// Gather pre-tool guard facts for `EventKind::PreToolUse` (P24).
    /// Zero external spawns on `off` mode and on benign commands.
    fn pre_tool_facts(&self, event: &HookEvent, command: &str, cwd: Option<&Path>) -> HookFacts {
        let config_dir = event.cwd.as_deref().or(cwd);
        let config = match (self.guard_config)(config_dir) {
            Ok(c) => c,
            Err(e) => {
                // Code only: never quote config paths or error details in `hook.log`.
                return HookFacts::Failed(BrotError::new(
                    e.code,
                    format!(
                        "{}: the configuration could not be read, so pre-tool guard was skipped",
                        e.code
                    ),
                ));
            }
        };
        if !config.guard.is_active() {
            return HookFacts::PreToolOff;
        }
        let targets = recognize_deletes_with_config(
            &DeleteCall {
                command,
                cwd,
                home: self.home,
                git_env: self.git_env,
            },
            &config,
        );
        self.prepare_guard_targets(&targets, &config)
    }

    /// Gather pre-tool guard facts for structured non-shell `EventKind::PreToolTargets`.
    fn pre_tool_targets_facts(&self, event: &HookEvent, items: &[PreToolTarget]) -> HookFacts {
        let config = match (self.guard_config)(event.cwd.as_deref()) {
            Ok(c) => c,
            Err(e) => {
                return HookFacts::Failed(BrotError::new(
                    e.code,
                    format!(
                        "{}: the configuration could not be read, so pre-tool guard was skipped",
                        e.code
                    ),
                ));
            }
        };
        if !config.guard.is_active() {
            return HookFacts::PreToolOff;
        }
        let targets: Vec<DeleteTarget> = items
            .iter()
            .map(|t| match t {
                PreToolTarget::HarnessWorktreeRemove { path, cwd } => DeleteTarget::Worktree {
                    path: path.clone(),
                    cwd: cwd.clone(),
                    rule: DeleteRule::HarnessWorktreeRemove,
                },
                PreToolTarget::McpPrClose {
                    url,
                    number,
                    repo,
                    cwd,
                } => DeleteTarget::Pr {
                    url: url.clone(),
                    number: *number,
                    repo: repo.clone(),
                    cwd: cwd.clone(),
                    rule: DeleteRule::McpPrClose,
                },
                PreToolTarget::PatchDelete { path, cwd } => DeleteTarget::Path {
                    path: path.clone(),
                    cwd: cwd.clone(),
                    recursive: false,
                    rule: DeleteRule::PatchDelete,
                },
            })
            .collect();
        self.prepare_guard_targets(&targets, &config)
    }

    fn prepare_guard_targets(&self, targets: &[DeleteTarget], config: &Config) -> HookFacts {
        if targets.is_empty() {
            return HookFacts::PreToolBenign;
        }
        let clean_env = (self.clean_env)();
        let prepared = super::guard::prepare(
            targets,
            config,
            clean_env.as_ref(),
            self.svc.types,
            &self.svc.ports,
        );
        if prepared.paths.is_empty()
            && prepared.worktrees.is_empty()
            && prepared.branches.is_empty()
            && prepared.prs.is_empty()
            && prepared.protected.is_empty()
            && prepared.custom_commands.is_empty()
            && prepared.skipped.is_none()
        {
            return HookFacts::PreToolBenign;
        }
        HookFacts::PreTool { prepared }
    }

    /// Gather post-tool auto-close targets for shell commands and structured
    /// close/delete tools (orthogonal to `[guard]`; zero network calls).
    fn prepare_post_tool_closes(
        &self,
        event: &HookEvent,
        tool: &ToolUse,
    ) -> Result<PreparedClose, BrotError> {
        if !matches!(
            tool,
            ToolUse::Shell { failed: false, .. }
                | ToolUse::Patch { .. }
                | ToolUse::CloseTargets { .. }
        ) {
            return Ok(PreparedClose::default());
        }
        let config_dir = match tool {
            ToolUse::Shell { cwd, .. } => event.cwd.as_deref().or(cwd.as_deref()),
            _ => event.cwd.as_deref(),
        };
        let Ok(config) = (self.guard_config)(config_dir) else {
            return Ok(PreparedClose::default());
        };
        if !config.close.is_active() {
            return Ok(PreparedClose::default());
        }
        let (targets, exit_known, pending, output): (Vec<DeleteTarget>, bool, bool, Option<&str>) =
            match tool {
                ToolUse::Shell {
                    command,
                    cwd,
                    failed,
                    exit_known,
                    pending,
                    output,
                } => {
                    if *failed {
                        return Ok(PreparedClose::default());
                    }
                    let t = recognize_closes_with_config(
                        &DeleteCall {
                            command,
                            // Preserve the adapter's deliberate `cwd = None` for relative tool workdirs.
                            cwd: cwd.as_deref(),
                            home: self.home,
                            git_env: self.git_env,
                        },
                        &config,
                    );
                    (t, *exit_known, *pending, output.as_deref())
                }
                ToolUse::Patch { deletes, .. } => {
                    (pre_targets_to_delete_targets(deletes), true, false, None)
                }
                ToolUse::CloseTargets { targets, output } => (
                    pre_targets_to_delete_targets(targets),
                    // Codex MCP responses carry error text rather than a shell exit code.
                    event.harness != Harness::Codex,
                    false,
                    output.as_deref(),
                ),
                _ => return Ok(PreparedClose::default()),
            };
        if targets.is_empty() {
            return Ok(PreparedClose::default());
        }
        super::close::prepare_with_store(
            &targets,
            &config,
            exit_known,
            pending,
            output,
            self.svc.types,
            &self.svc.ports,
            Some(self.svc.store),
        )
    }

    /// The candidates a tool use names, canonicalized and filtered through
    /// the ports (design §10.3 + central rule registry).
    fn tool_facts(&self, event: &HookEvent, tool: &ToolUse) -> HookFacts {
        if matches!(tool, ToolUse::Shell { failed: true, .. }) {
            return HookFacts::Tool {
                accepted: Vec::new(),
                contradicted: 0,
                closes: PreparedClose::default(),
            };
        }
        let closes = match self.prepare_post_tool_closes(event, tool) {
            Ok(c) => c,
            Err(e) => return HookFacts::Failed(e),
        };
        let rec_cfg = match (self.recognize)(event.cwd.as_deref()) {
            Ok(c) => c,
            Err(e) => {
                return HookFacts::Failed(BrotError::new(
                    e.code,
                    format!(
                        "{}: the configuration could not be read, so recognition was skipped",
                        e.code
                    ),
                ));
            }
        };
        if !rec_cfg.enabled {
            return HookFacts::Tool {
                accepted: Vec::new(),
                contradicted: 0,
                closes,
            };
        }
        let candidates = match tool {
            ToolUse::Shell {
                command,
                cwd,
                failed,
                output,
                ..
            } => {
                let call = CommandCall {
                    command,
                    cwd: cwd.as_deref(),
                    stdout: output.as_deref(),
                    failed: *failed,
                    home: self.home,
                    git_env: self.git_env,
                };
                recognize_command_with_config(&call, &rec_cfg).candidates
            }
            ToolUse::FileWrite { path, change } => {
                if rec_cfg.effective_rule("file-write") != CaptureRuleAction::On {
                    Vec::new()
                } else {
                    let change = match change {
                        FileChange::Created => Change::Created,
                        FileChange::Modified => Change::Modified,
                        FileChange::Unknown => Change::Unknown,
                    };
                    let path = match path {
                        WritePath::Absolute(p) | WritePath::Relative(p) => p,
                    };
                    recognize_file_write(path, None, change)
                        .into_iter()
                        .collect()
                }
            }
            ToolUse::FileWrites { writes } | ToolUse::Patch { writes, .. } => {
                if rec_cfg.effective_rule("file-write") != CaptureRuleAction::On {
                    Vec::new()
                } else {
                    writes
                        .iter()
                        .filter_map(|wp| {
                            let p = match wp {
                                WritePath::Absolute(p) | WritePath::Relative(p) => p,
                            };
                            recognize_file_write(p, None, Change::Created)
                        })
                        .collect()
                }
            }
            ToolUse::WorktreeCreated { path, branch, cwd } => {
                if rec_cfg.effective_rule(Rule::HarnessWorktree.as_str()) != CaptureRuleAction::On {
                    Vec::new()
                } else {
                    let mut out = Vec::new();
                    if let Some(p_str) = path.to_str() {
                        out.push(Candidate {
                            type_key: "worktree",
                            raw: RawLocator::with_cwd(p_str, cwd.clone()),
                            rule: Rule::HarnessWorktree,
                            custom: None,
                            exit_proved: true,
                        });
                    }
                    if let Some(br) = branch.as_deref().filter(|b| !b.is_empty()) {
                        let full = if br.starts_with("refs/heads/") {
                            br.to_owned()
                        } else {
                            format!("refs/heads/{br}")
                        };
                        let mut raw = RawLocator::with_cwd(full, cwd.clone());
                        raw.repo = Some(path.clone());
                        out.push(Candidate {
                            type_key: "branch",
                            raw,
                            rule: Rule::HarnessWorktree,
                            custom: None,
                            exit_proved: true,
                        });
                    }
                    out
                }
            }
            ToolUse::PrCreated { url, cwd } => {
                if rec_cfg.effective_rule(Rule::McpPrCreate.as_str()) != CaptureRuleAction::On {
                    Vec::new()
                } else {
                    vec![Candidate {
                        type_key: "pr",
                        raw: RawLocator::with_cwd(url.clone(), cwd.clone()),
                        rule: Rule::McpPrCreate,
                        custom: None,
                        exit_proved: true,
                    }]
                }
            }
            ToolUse::CloseTargets { .. } => Vec::new(),
        };
        if candidates.is_empty() {
            return HookFacts::Tool {
                accepted: Vec::new(),
                contradicted: 0,
                closes,
            };
        }
        // Stage 1 in-event dedup: coalesce exact raw duplicates before git/FS
        // canonicalization while preserving all RawLocator fields (including
        // `remote` and `subtype`), distinct origins (F08, M2), and preferring
        // an exit-proved occurrence over an earlier unproved duplicate (P36-T06).
        let mut seen_raw: std::collections::HashMap<_, usize> = std::collections::HashMap::new();
        let mut deduped_raw: Vec<Candidate> = Vec::with_capacity(candidates.len());
        for c in candidates {
            let key = (c.type_key, c.raw.clone(), c.origin(self.event_name));
            match seen_raw.entry(key) {
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(deduped_raw.len());
                    deduped_raw.push(c);
                }
                std::collections::hash_map::Entry::Occupied(e) => {
                    let slot = &mut deduped_raw[*e.get()];
                    if !slot.exit_proved && c.exit_proved {
                        *slot = c;
                    }
                }
            }
        }
        let candidates = deduped_raw;
        let exclusions = Exclusions::new(self.home, &rec_cfg.file_exclude_prefixes);
        let filtered = filter_candidates(candidates, self.svc.types, &self.svc.ports, &exclusions);
        match type_checked(filtered.accepted, &self.svc.ports) {
            Ok((accepted, contradicted)) => {
                // Stage 2 in-event dedup: coalesce canonical duplicates produced
                // by the same rule origin within one tool call (for example
                // two URL forms of the same PR in one command's stdout, or a
                // repeated creation using a different raw path spelling),
                // preferring an exit-proved representative so later proved
                // creations and paired worktrees retain proof (P36-T06).
                let mut seen_canon: std::collections::HashMap<_, usize> =
                    std::collections::HashMap::new();
                let mut deduped_canon: Vec<(Accepted, crate::clean::deny::OnDisk)> =
                    Vec::with_capacity(accepted.len());
                for (a, on_disk) in accepted {
                    let key = (
                        a.locator.type_key,
                        a.locator.key.clone(),
                        a.candidate.origin(self.event_name),
                    );
                    match seen_canon.entry(key) {
                        std::collections::hash_map::Entry::Vacant(e) => {
                            e.insert(deduped_canon.len());
                            deduped_canon.push((a, on_disk));
                        }
                        std::collections::hash_map::Entry::Occupied(e) => {
                            let slot = &mut deduped_canon[*e.get()];
                            if !slot.0.candidate.exit_proved && a.candidate.exit_proved {
                                *slot = (a, on_disk);
                            }
                        }
                    }
                }
                let accepted = deduped_canon;
                // P36-T06 fail-closed creation proof: for shell tool calls, the
                // harness MUST confirm exit 0 (not pending/unknown as on Codex
                // plain-string responses or Muse/DeepSeek background runs) AND
                // the recognizer MUST confirm the subcommand's exit status could
                // not be masked by compound shell syntax (`Candidate::exit_proved`).
                let shell_exit_proved = match tool {
                    ToolUse::Shell {
                        failed,
                        exit_known,
                        pending,
                        ..
                    } => !failed && *exit_known && !pending,
                    // Structured non-shell tools (`EnterWorktree`, etc.) only
                    // emit candidates on a confirmed non-error response.
                    _ => true,
                };
                // Gather creation_sha, repo_common_dir, and creation_proving outside
                // the DB transaction. For `git worktree add -b`, the paired C102
                // branch candidate proves ONLY the worktree at its matching canonical
                // path created a new branch and shares its commit SHA without a
                // second git spawn (strictly keyed by `(repo, canonical_wt_path)` so
                // compound commands cannot taint a non-creation-proving `C101` worktree,
                // and gated on `shell_exit_proved && exit_proved` so a masked failing
                // `git worktree add -b <existing> <wt>; true` neither taints the
                // worktree nor borrows an unrelated branch's SHA).
                let canon_path = |p: &Path| {
                    self.svc
                        .ports
                        .fs
                        .realpath(p)
                        .unwrap_or_else(|_| crate::clean::deny::normalize(p))
                };
                let c102_by_repo_wt: std::collections::BTreeSet<(String, std::path::PathBuf)> =
                    accepted
                        .iter()
                        .filter(|(a, _)| {
                            a.candidate.rule == Rule::GitWorktreeAddBranch
                                && shell_exit_proved
                                && a.candidate.exit_proved
                        })
                        .filter_map(|(a, _)| {
                            let repo = a.locator.fields.get("repo")?.clone();
                            let raw_wt = a.candidate.raw.repo.as_deref()?;
                            Some((repo, canon_path(raw_wt)))
                        })
                        .collect();
                let mut c102_branch_shas: std::collections::BTreeMap<
                    (String, std::path::PathBuf),
                    String,
                > = std::collections::BTreeMap::new();
                // Pre-gather `creation_sha` for paired exit-proved C102 branches
                // so C101 worktrees (which appear earlier in `accepted`) can borrow
                // ONLY their exact paired C102 branch SHA without an extra spawn.
                let mut hints_by_idx: Vec<(Option<String>, Option<String>)> =
                    Vec::with_capacity(accepted.len());
                for (a, _) in &accepted {
                    let h = super::gather_provenance_hints(
                        &a.locator,
                        a.candidate.raw.cwd.as_deref().or(event.cwd.as_deref()),
                        &self.svc.ports,
                        false,
                    );
                    if a.candidate.rule == Rule::GitWorktreeAddBranch
                        && shell_exit_proved
                        && a.candidate.exit_proved
                        && let (Some(repo), Some(raw_wt), Some(sha)) = (
                            a.locator.fields.get("repo"),
                            a.candidate.raw.repo.as_deref(),
                            h.0.as_ref(),
                        )
                    {
                        c102_branch_shas.insert((repo.clone(), canon_path(raw_wt)), sha.clone());
                    }
                    hints_by_idx.push(h);
                }
                let mut enriched = Vec::with_capacity(accepted.len());
                for ((a, on_disk), (mut creation_sha, repo_common_dir)) in
                    accepted.into_iter().zip(hints_by_idx)
                {
                    let wt_key = (a.locator.type_key == "worktree")
                        .then(|| {
                            let repo = a.locator.fields.get("repo")?.clone();
                            let wt_path = a.locator.fields.get("path").map(Path::new)?;
                            Some((repo, canon_path(wt_path)))
                        })
                        .flatten();
                    let creation_proving = match a.candidate.rule {
                        Rule::GitWorktreeAddBranch
                        | Rule::GitBranch
                        | Rule::GitCheckoutB
                        | Rule::GitSwitchC => shell_exit_proved && a.candidate.exit_proved,
                        Rule::HarnessWorktree => true,
                        Rule::GitWorktreeAdd => {
                            wt_key.as_ref().is_some_and(|k| c102_by_repo_wt.contains(k))
                        }
                        _ => false,
                    };
                    if creation_sha.is_none()
                        && let Some(key) = wt_key.as_ref()
                        && let Some(sha) = c102_branch_shas.get(key)
                    {
                        creation_sha = Some(sha.clone());
                    }
                    enriched.push(EnrichedAccepted {
                        accepted: a,
                        on_disk,
                        creation_sha,
                        repo_common_dir,
                        creation_proving,
                    });
                }
                HookFacts::Tool {
                    accepted: enriched,
                    contradicted,
                    closes,
                }
            }
            Err(e) => HookFacts::Failed(e),
        }
    }

    /// The session's row, created on first sight with `source`, revived
    /// when presumed dead, and stamped with `last_event_at`. A session that
    /// acts is alive, so an `ended` one is reopened (`active`, end facts
    /// cleared), except by the event that ends it (`keep_ended`: its own
    /// `SessionEnd` or `SubagentStop`).
    fn touch(
        &self,
        tx: &mut dyn StoreTx,
        harness: Harness,
        id: &str,
        source: StartSource,
        keep_ended: bool,
        now: &str,
    ) -> StoreResult<SessionRow> {
        let slug = harness.slug();
        let sid = match tx.session_by_harness(&slug, id)? {
            Some(s) => {
                if s.liveness == Liveness::Ended && !keep_ended {
                    tx.set_session_end(s.id, None)?;
                }
                s.id
            }
            None => tx.insert_session(&slug, id, source, now)?,
        };
        super::liveness::revive(tx, sid, now)?;
        tx.set_last_event(sid, now)?;
        tx.session(sid)?
            .ok_or_else(|| BrotError::new(crate::ErrorCode::Unexpected, "session vanished"))
    }

    /// Record how a session started, keeping what an earlier start already
    /// recorded: a known source and a directory are not overwritten, and
    /// an ended session (a resume that keeps its ID) is active again.
    fn started(
        tx: &mut dyn StoreTx,
        row: &SessionRow,
        source: StartSource,
        cwd: Option<&Path>,
    ) -> StoreResult<()> {
        let source = match row.start_source {
            Some(known) if known != StartSource::Unknown => known,
            _ => source,
        };
        let cwd = row
            .start_cwd
            .clone()
            .or_else(|| cwd.map(|p| p.to_string_lossy().into_owned()));
        tx.set_session_start(row.id, source, cwd.as_deref())?;
        if row.liveness == Liveness::Ended {
            tx.set_session_end(row.id, None)?;
        }
        Ok(())
    }

    /// Backfill missing `start_cwd` and `transcript_path` on `row` from a
    /// non-start event without overwriting existing non-null values or
    /// changing `start_source`, `harness_pid`, or `harness_pid_started`.
    fn backfill_session_meta(
        tx: &mut dyn StoreTx,
        row: &SessionRow,
        cwd: Option<&Path>,
        transcript: Option<&Path>,
    ) -> StoreResult<()> {
        if row.start_cwd.is_none()
            && let Some(cwd) = cwd
        {
            let source = row.start_source.unwrap_or(StartSource::Unknown);
            let cwd_str = cwd.to_string_lossy();
            tx.set_session_start(row.id, source, Some(cwd_str.as_ref()))?;
        }
        if row.transcript_path.is_none()
            && let Some(transcript) = transcript
        {
            tx.set_session_process(
                row.id,
                &SessionProcess {
                    transcript_path: Some(transcript.to_string_lossy().into_owned()),
                    harness_pid: row.harness_pid,
                    harness_pid_started: row.harness_pid_started.clone(),
                },
            )?;
        }
        Ok(())
    }

    /// Backfill `instance_id` on `row` when the event carries one and the row
    /// has no active owner yet, was just reopened from `ended`/`presumed-dead`,
    /// or `allow_no_pid_transfer` is true (tool execution events only, never
    /// server-broadcast stream events like `execution-ended`, `post-compact`,
    /// or `subagent-start`) on a no-PID shared-server harness (#9).
    fn backfill_instance_id(
        tx: &mut dyn StoreTx,
        row: &SessionRow,
        was_inactive: bool,
        instance_id: Option<&str>,
        allow_no_pid_transfer: bool,
    ) -> StoreResult<()> {
        if let Some(inst) = instance_id
            && (row.instance_id.is_none()
                || was_inactive
                || (allow_no_pid_transfer
                    && row.harness_pid.is_none()
                    && row.instance_id.as_deref() != Some(inst)))
        {
            tx.set_session_instance_id(row.id, Some(inst))?;
        }
        Ok(())
    }

    /// Touch the acting session for a non-start event, linking `parent spawned
    /// child` when the event came from a subagent, and backfill missing
    /// `start_cwd` / `transcript_path` / `instance_id` on the session that owns
    /// them without changing `harness_pid`.
    fn touch_actor(
        &self,
        tx: &mut dyn StoreTx,
        event: &HookEvent,
        now: &str,
    ) -> StoreResult<SessionId> {
        let h = event.harness;
        let cwd = event.cwd.as_deref();
        let transcript = event.transcript.as_deref();
        let instance_id = event.instance_id.as_deref();
        let allow_no_pid_transfer = matches!(
            event.kind,
            EventKind::ToolUsed { .. }
                | EventKind::PreToolUse { .. }
                | EventKind::PreToolTargets { .. }
        );
        match event.subagent.as_ref().filter(|c| **c != event.session) {
            Some(child) => {
                let prev_child_inactive = tx
                    .session_by_harness(&h.slug(), child)?
                    .is_some_and(|s| s.liveness != Liveness::Active);
                let (parent, child_row) = self.spawned(tx, h, &event.session, child, false, now)?;
                match h {
                    // In Antigravity, Borg One, and Muse (whose transcript is
                    // null), the payload's transcript path and cwd belong to
                    // the subagent conversation itself.
                    Harness::Antigravity | Harness::Borg1 | Harness::Muse => {
                        Self::backfill_session_meta(tx, &child_row, cwd, transcript)?;
                    }
                    // In Claude Code and Codex, `transcript_path` on a
                    // subagent tool event is the parent session's transcript,
                    // not the subagent's.
                    _ => {
                        Self::backfill_session_meta(tx, &parent, cwd, transcript)?;
                        Self::backfill_session_meta(tx, &child_row, cwd, None)?;
                    }
                }
                Self::backfill_instance_id(
                    tx,
                    &child_row,
                    prev_child_inactive,
                    instance_id,
                    allow_no_pid_transfer,
                )?;
                Ok(child_row.id)
            }
            None => {
                let prev_inactive = tx
                    .session_by_harness(&h.slug(), &event.session)?
                    .is_some_and(|s| s.liveness != Liveness::Active);
                let row = self.touch(tx, h, &event.session, StartSource::Unknown, false, now)?;
                Self::backfill_session_meta(tx, &row, cwd, transcript)?;
                Self::backfill_instance_id(
                    tx,
                    &row,
                    prev_inactive,
                    instance_id,
                    allow_no_pid_transfer,
                )?;
                Ok(row.id)
            }
        }
    }

    /// Ensure `parent spawned child` (design §10.3); idempotent.
    fn spawned(
        &self,
        tx: &mut dyn StoreTx,
        harness: Harness,
        parent: &str,
        child: &str,
        child_stopping: bool,
        now: &str,
    ) -> StoreResult<(SessionRow, SessionRow)> {
        // A `SubagentStop` reopens nothing: neither the child it ends nor
        // the parent it names, whose end facts the same-process rule reads.
        let p = self.touch(
            tx,
            harness,
            parent,
            StartSource::Unknown,
            child_stopping,
            now,
        )?;
        let c = self.touch(
            tx,
            harness,
            child,
            StartSource::Subagent,
            child_stopping,
            now,
        )?;
        let c = if c.start_source == Some(StartSource::Unknown) {
            tx.set_session_start(c.id, StartSource::Subagent, c.start_cwd.as_deref())?;
            SessionRow {
                start_source: Some(StartSource::Subagent),
                ..c
            }
        } else {
            c
        };
        tx.insert_session_link(
            &SessionLinkRow {
                src: p.id,
                dst: c.id,
                kind: "spawned".to_owned(),
                link_source: "hook".to_owned(),
                rule: spawn_rule(harness).to_owned(),
            },
            now,
        )?;
        Ok((p, c))
    }

    /// The same-process `continues` rule (design §10.3) for a session that
    /// starts with source `clear`. The earlier session is the one in the
    /// same process (PID and start time both equal) that no session
    /// started since continues yet, and that, per harness as captured (P17):
    /// - Claude Code: ended with reason `clear`;
    /// - Muse: ended, for any reason (Muse ends it with `other`);
    /// - Codex: is still open and not a subagent (Codex sends no end); it is
    ///   then ended with reason `clear`;
    /// - Borg One: ended with reason `clear` or `new_session` (fallback when
    ///   `cleared_from` was not provided in the payload).
    ///
    /// With no such session, or more than one, no link is made.
    fn continued(
        tx: &mut dyn StoreTx,
        row: &SessionRow,
        process: &HarnessProcess,
        now: &str,
    ) -> StoreResult<()> {
        let mut earlier = Vec::new();
        for s in tx.sessions()? {
            let ended = s.liveness == Liveness::Ended;
            let fits = match row.harness.known_harness() {
                Some(Harness::ClaudeCode) => ended && s.end_reason.as_deref() == Some("clear"),
                Some(Harness::Muse) => ended,
                Some(Harness::Codex) => !ended && s.start_source != Some(StartSource::Subagent),
                Some(Harness::Borg1) => {
                    ended && matches!(s.end_reason.as_deref(), Some("clear" | "new_session"))
                }
                _ => false,
            };
            let same = s.harness == row.harness
                && s.id != row.id
                && fits
                && s.harness_pid == Some(process.pid)
                && s.harness_pid_started.as_deref() == Some(process.started.as_str());
            if !same {
                continue;
            }
            // A session that already continues this one disqualifies it
            // only if it started after this end: a session reopened (a
            // resume keeps its ID) and cleared again is continued again.
            let mut continued = false;
            for l in tx.session_links(s.id)? {
                if l.kind != "continues" || l.dst != s.id {
                    continue;
                }
                let started = tx.session(l.src)?.map(|n| n.started_at);
                if started.as_deref() >= s.ended_at.as_deref() {
                    continued = true;
                }
            }
            if !continued {
                earlier.push(s.id);
            }
        }
        if let [dst] = earlier.as_slice() {
            tx.insert_session_link(
                &SessionLinkRow {
                    src: row.id,
                    dst: *dst,
                    kind: "continues".to_owned(),
                    link_source: "inferred".to_owned(),
                    rule: SAME_PROCESS_CLEAR.to_owned(),
                },
                now,
            )?;
            if row.harness == Harness::Codex {
                tx.set_session_end(
                    *dst,
                    Some(&SessionEnd {
                        reason: "clear".to_owned(),
                        at: now.to_owned(),
                    }),
                )?;
            }
        }
        Ok(())
    }

    /// SQLite-backed `same-instance-clear` lineage inference using
    /// `sessions.instance_id` and `sessions_instance_cwd` (Migration 16 / #9).
    ///
    /// Links `row continues dst` with `link_source = "inferred"` and
    /// `rule = "same-instance-clear"`, ends `dst` with reason `"clear"`, and
    /// returns `Ok(true)` ONLY when **exactly one** other active non-subagent
    /// session owned by `(harness, instance_id)` in the same `start_cwd` exists
    /// and is not already continued. When zero or multiple active peers exist,
    /// records nothing (strict ambiguity safety).
    fn continued_by_instance(
        tx: &mut dyn StoreTx,
        row: &SessionRow,
        instance_id: &str,
        effective_cwd: Option<&str>,
        now: &str,
    ) -> StoreResult<bool> {
        // CF-6 / R1-ADVERSARIAL: if `row` already has an incoming `continues`
        // link (another session already superseded it), a delayed startup or
        // clear event for `row` must never reverse-continue its successor (or
        // transitive successor) and forcibly end a live session.
        if tx
            .session_links(row.id)?
            .iter()
            .any(|l| l.kind == "continues" && l.dst == row.id)
        {
            return Ok(false);
        }
        let filter = effective_cwd.map_or(InstanceCwdFilter::Missing, InstanceCwdFilter::Exact);
        // Count ALL active non-subagent, non-spawned peers BEFORE checking
        // whether any peer was already continued so a reopened predecessor
        // alongside its successor stays ambiguous instead of silently linking
        // and ending the wrong live root.
        let mut active_roots = Vec::new();
        for s in tx.active_sessions_by_instance(&row.harness, instance_id, filter)? {
            if s.id == row.id || s.start_source == Some(StartSource::Subagent) {
                continue;
            }
            let links = tx.session_links(s.id)?;
            let is_spawned_child = links.iter().any(|l| l.kind == "spawned" && l.dst == s.id);
            if !is_spawned_child {
                let already_continued =
                    links.iter().any(|l| l.kind == "continues" && l.dst == s.id);
                active_roots.push((s.id, already_continued));
            }
        }
        if let [(dst, false)] = active_roots.as_slice() {
            // Also guard against any transitive reachability cycle (`dst ->* row`).
            if tx.related_sessions(*dst)?.contains(&row.id) {
                return Ok(false);
            }
            tx.insert_session_link(
                &SessionLinkRow {
                    src: row.id,
                    dst: *dst,
                    kind: "continues".to_owned(),
                    link_source: "inferred".to_owned(),
                    rule: SAME_INSTANCE_CLEAR.to_owned(),
                },
                now,
            )?;
            tx.set_session_end(
                *dst,
                Some(&SessionEnd {
                    reason: "clear".to_owned(),
                    at: now.to_owned(),
                }),
            )?;
            return Ok(true);
        }
        Ok(false)
    }

    fn session_start(
        &self,
        tx: &mut dyn StoreTx,
        event: &HookEvent,
        source: StartSource,
        synthetic: bool,
        facts: &HookFacts,
        now: &str,
    ) -> StoreResult<SessionStartOutcome> {
        let (process, forked_from, dead_owner_process) = match facts {
            HookFacts::Start {
                process,
                forked_from,
                dead_owner_process,
                ..
            } => (
                process.as_ref(),
                forked_from.as_deref(),
                dead_owner_process.as_ref(),
            ),
            _ => (None, None, None),
        };
        let h = event.harness;
        let slug = h.slug();
        let subagent = event.subagent.as_deref().filter(|c| *c != event.session);
        let existing_before = match subagent {
            Some(child) => tx.session_by_harness(&slug, child)?,
            None => tx.session_by_harness(&slug, &event.session)?,
        };
        let owner_dead = existing_before.as_ref().is_some_and(|existing| {
            dead_owner_process.is_some_and(|(checked_pid, checked_started)| {
                existing.harness_pid == Some(*checked_pid)
                    && existing.harness_pid_started == *checked_started
            })
        });
        // Multi-instance dedup: if another plugin instance whose process is not
        // known to be dead already owns this active root session, suppress
        // duplicate `startup` start events without stealing `instance_id`,
        // emitting duplicate FYI, or inferring `/clear` across instances (#9).
        if subagent.is_none()
            && source == StartSource::Startup
            && !owner_dead
            && let (Some(inst), Some(existing)) =
                (event.instance_id.as_deref(), existing_before.as_ref())
            && existing.liveness == Liveness::Active
            && existing
                .instance_id
                .as_deref()
                .is_some_and(|owner| owner != inst)
        {
            return Ok(SessionStartOutcome::DuplicateInstance(existing.id));
        }

        let was_inactive = existing_before
            .as_ref()
            .is_some_and(|s| s.liveness != Liveness::Active);
        let is_first_start = existing_before
            .as_ref()
            .is_none_or(|s| s.start_source.is_none_or(|src| src == StartSource::Unknown));

        let (row, effective_source) = match subagent {
            Some(child) => {
                let (_parent, child_row) =
                    self.spawned(tx, h, &event.session, child, false, now)?;
                (child_row, StartSource::Subagent)
            }
            None => (
                self.touch(tx, h, &event.session, source, false, now)?,
                source,
            ),
        };
        Self::started(tx, &row, effective_source, event.cwd.as_deref())?;
        if let HookFacts::Start {
            physical_cwd: Some(cwd),
            ..
        } = facts
        {
            // Retain both the original and latest physical start, even if the
            // harness resumes the same session through another path.
            let key = super::watch::usage::cwd_key(row.id);
            let mut paths = tx
                .meta_get(&key)?
                .and_then(|s| serde_json::from_str::<(String, Vec<std::path::PathBuf>)>(&s).ok())
                .filter(|(started, _)| *started == row.started_at)
                .map(|(_, p)| p)
                .unwrap_or_default();
            paths.truncate(1);
            if !paths.contains(cwd) {
                paths.push(cwd.clone());
            }
            if let Ok(data) = serde_json::to_string(&(&row.started_at, paths)) {
                tx.meta_set(&key, &data)?;
            }
        }
        let effective_cwd = row
            .start_cwd
            .clone()
            .or_else(|| event.cwd.as_ref().map(|p| p.to_string_lossy().into_owned()));

        if let Some(inst) = event.instance_id.as_deref()
            && (row.instance_id.is_none()
                || was_inactive
                || owner_dead
                || effective_source == StartSource::Resume)
        {
            tx.set_session_instance_id(row.id, Some(inst))?;
        }
        // Recorded at every start: a resume may run in a new process, and
        // an unknown process is NULL rather than the previous one.
        tx.set_session_process(
            row.id,
            &SessionProcess {
                transcript_path: row.transcript_path.clone().or_else(|| {
                    event
                        .transcript
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                }),
                harness_pid: process.map(|p| p.pid),
                harness_pid_started: process.map(|p| p.started.clone()),
            },
        )?;
        // When the payload names the cleared session (`cleared_from` on Borg One,
        // `clearedFrom` on Pi / DeepSeek / OpenCode), record `continues`.
        // OpenCode itself does not name the replaced session on `/clear`; its
        // plugin infers `clearedFrom` heuristically from live server roots, so
        // OpenCode's `clearedFrom` MUST be downgraded to `link_source = "inferred"`
        // to preserve authoritative vs inferred disposal-authority separation
        // (`SCOPE_CTE` / `inferred_only`). Harnesses whose runtime or session
        // header explicitly names the cleared session keep `link_source = "hook"`.
        let payload_cleared = match &event.kind {
            EventKind::SessionStart {
                cleared_from: Some(old),
                ..
            } if *old != row.harness_session_id => Some(old.as_str()),
            _ => None,
        };
        let mut linked_clear = false;
        if let Some(old) = payload_cleared {
            let dst = match tx.session_by_harness(&slug, old)? {
                Some(s) => s.id,
                None => tx.insert_session(&slug, old, StartSource::Unknown, now)?,
            };
            let link_source = match h {
                Harness::OpenCode => "inferred",
                _ => "hook",
            };
            tx.insert_session_link(
                &SessionLinkRow {
                    src: row.id,
                    dst,
                    kind: "continues".to_owned(),
                    link_source: link_source.to_owned(),
                    rule: clear_payload_rule(h).to_owned(),
                },
                now,
            )?;
            linked_clear = true;
        } else if subagent.is_none()
            && !synthetic
            && let Some(inst) = event.instance_id.as_deref()
            && (effective_source == StartSource::Clear
                || (h == Harness::OpenCode
                    && effective_source == StartSource::Startup
                    && is_first_start))
        {
            linked_clear =
                Self::continued_by_instance(tx, &row, inst, effective_cwd.as_deref(), now)?;
            if linked_clear && effective_source == StartSource::Startup {
                tx.set_session_start(row.id, StartSource::Clear, effective_cwd.as_deref())?;
            }
        }
        if !linked_clear
            && let (
                Some(process),
                Harness::ClaudeCode | Harness::Muse | Harness::Codex | Harness::Borg1,
                StartSource::Clear,
            ) = (process, h, effective_source)
        {
            Self::continued(tx, &row, process, now)?;
        }
        // The payload's parent (`hook`) wins; the records' (`inferred`)
        // are read only without one (see `gather`).
        let named = match &event.kind {
            EventKind::SessionStart {
                forked_from: Some(p),
                ..
            } => Some((p.as_str(), "hook", fork_payload_rule(h))),
            _ => forked_from.map(|p| (p, "inferred", fork_rule(h))),
        };
        if let Some((parent, link_source, rule)) =
            named.filter(|(p, ..)| *p != row.harness_session_id)
        {
            let dst = match tx.session_by_harness(&slug, parent)? {
                Some(s) => s.id,
                None => tx.insert_session(&slug, parent, StartSource::Unknown, now)?,
            };
            tx.insert_session_link(
                &SessionLinkRow {
                    src: row.id,
                    dst,
                    kind: "forked_from".to_owned(),
                    link_source: link_source.to_owned(),
                    rule: rule.to_owned(),
                },
                now,
            )?;
        }
        Ok(SessionStartOutcome::Started(row.id))
    }

    /// The tool use's session and registrations; returns the session and
    /// the note for `hook.log` when a candidate was not registered.
    fn tool_used(
        &self,
        tx: &mut dyn StoreTx,
        event: &HookEvent,
        facts: &HookFacts,
        now: &str,
    ) -> StoreResult<(SessionId, Option<String>)> {
        let h = event.harness;
        let actor_id = self.touch_actor(tx, event, now)?;
        let HookFacts::Tool {
            accepted,
            contradicted,
            closes,
        } = facts
        else {
            return Ok((actor_id, None));
        };
        let who = Actor {
            session: Some((actor_id, h.slug())),
            source: Source::Hook,
        };
        let mut busy = 0;
        for item in accepted {
            let a = &item.accepted;
            let origin = a.candidate.origin(self.event_name);
            let prepared = Prepared {
                loc: a.locator.clone(),
                origin: &origin,
                note: None,
                blockers: Vec::new(),
                on_disk: item.on_disk,
                creation_sha: item.creation_sha.clone(),
                repo_common_dir: item.repo_common_dir.clone(),
                creation_proving: item.creation_proving,
            };
            match self.svc.record_registration(tx, &who, &prepared, now) {
                Ok(_) => {}
                // `BROT508` (the object is being cleaned, or lies inside a
                // claimed root) is refused before the registration writes
                // anything, so the transaction can go on without it
                // (P14-T06). Every other error still fails the event.
                Err(e) if e.code == ErrorCode::CleanClaimRefused => busy += 1,
                Err(e) => return Err(e),
            }
        }
        if !closes.is_empty() {
            super::close::apply_closes(&self.svc, tx, &who, closes, self.event_name, now)?;
        }
        // An error code and fixed text, never payload-derived (`hook.log`).
        let note = [
            (ErrorCode::Usage, *contradicted),
            (ErrorCode::CleanClaimRefused, busy),
        ]
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .map(|(code, n)| format!("{code}: {n} candidate(s) of the event were not registered"))
        .collect::<Vec<_>>();
        Ok((actor_id, (!note.is_empty()).then(|| note.join("; "))))
    }

    /// Render and stamp post-compaction context (P21, T4 `SL-04`), skipping
    /// context and `last_fyi_at` fail-open on read failure while keeping
    /// earlier writes in the transaction.
    fn apply_post_compact_fyi(
        tx: &mut dyn StoreTx,
        sid: SessionId,
        now: &str,
    ) -> StoreResult<(HookOutput, Option<String>)> {
        match super::fyi::post_compact_fyi(tx, sid) {
            Err(e) => Ok((
                HookOutput::Nothing,
                Some(format!("{}: the post-compact context was skipped", e.code)),
            )),
            Ok(fyi) => {
                let newest = fyi
                    .cleared
                    .iter()
                    .filter_map(|i| i.cleared_at.as_deref())
                    .max();
                tx.set_last_fyi(sid, newest.filter(|t| *t > now).unwrap_or(now))?;
                let output = fyi
                    .render()
                    .map_or(HookOutput::Nothing, HookOutput::PostCompactContext);
                Ok((output, None))
            }
        }
    }
}

impl HookDispatcher for HookHandler<'_> {
    type Facts = HookFacts;

    fn gather(&self, event: &HookEvent) -> HookFacts {
        match &event.kind {
            EventKind::SessionStart {
                source,
                forked_from,
                ..
            } => {
                // When a different `instance_id` sends `startup` for a session
                // already owned by an active row with a recorded PID, probe that
                // PID outside the write transaction so a crash-then-restart
                // (e.g. `pi --continue` after `SIGKILL`) can take over ownership.
                let dead_owner_process = if *source == StartSource::Startup
                    && event.subagent.is_none()
                    && let Some(inst) = event.instance_id.as_deref()
                    && let Ok(Some(existing)) = crate::store::read(self.svc.store, |r| {
                        r.session_by_harness(&event.harness.slug(), &event.session)
                    })
                    && existing.liveness == Liveness::Active
                    && existing
                        .instance_id
                        .as_deref()
                        .is_some_and(|owner| owner != inst)
                    && let Some(pid) = existing.harness_pid
                {
                    let dead = match self.ports.liveness.process_started(pid) {
                        Ok(None) => true,
                        Ok(Some(started)) => existing
                            .harness_pid_started
                            .as_deref()
                            .is_some_and(|rec| rec != started),
                        Err(_) => false,
                    };
                    dead.then_some((pid, existing.harness_pid_started))
                } else {
                    None
                };
                HookFacts::Start {
                    physical_cwd: event
                        .cwd
                        .as_deref()
                        .and_then(|p| self.svc.ports.fs.realpath(p).ok()),
                    process: harness_process_for_event(event, &self.ports),
                    // A parent the payload names is used as is (`hook`); the
                    // harness's records are read only without one.
                    forked_from: if forked_from.is_some() || event.subagent.is_some() {
                        None
                    } else if *source == StartSource::Fork {
                        self.ports
                            .records
                            .forked_from(event.harness, &event.session)
                            .ok()
                            .flatten()
                    } else {
                        None
                    },
                    // Compaction re-injects stored state only and never reads
                    // `evaluate.triggers` or starts a background refresh (NFR-2).
                    refresh_enabled: *source != StartSource::Compact
                        && (self.session_start_trigger)(event.cwd.as_deref()),
                    dead_owner_process,
                }
            }
            EventKind::ToolUsed { tool } => self.tool_facts(event, tool),
            EventKind::PreToolUse { command, cwd } => {
                self.pre_tool_facts(event, command, cwd.as_deref())
            }
            EventKind::PreToolTargets { targets } => self.pre_tool_targets_facts(event, targets),
            _ => HookFacts::Nothing,
        }
    }

    fn apply(
        &self,
        tx: &mut dyn StoreTx,
        event: &HookEvent,
        facts: &HookFacts,
        now: &str,
    ) -> StoreResult<Applied> {
        if let HookFacts::Failed(e) = facts {
            return Err(e.clone());
        }
        let h = event.harness;
        let mut output = HookOutput::Nothing;
        let mut refresh = false;
        let mut skipped = None;
        let session = match &event.kind {
            EventKind::SessionStart {
                source, synthetic, ..
            } => {
                let sid = match self.session_start(tx, event, *source, *synthetic, facts, now)? {
                    SessionStartOutcome::Started(id) => id,
                    SessionStartOutcome::DuplicateInstance(id) => {
                        return Ok(Applied {
                            session: Some(id),
                            ignored: Some(IgnoreReason::DuplicateInstanceStart),
                            ..Applied::default()
                        });
                    }
                };
                if matches!(h, Harness::ClaudeCode | Harness::Borg1)
                    && *source == StartSource::Compact
                {
                    // Claude Code discards `PostCompact` stdout and delivers
                    // post-compaction context on the immediately following
                    // `SessionStart` with `source = "compact"` (P21, T4 SL-04);
                    // Borg One signals post-compaction directly through
                    // `SessionStart` with `source = "compact"`. Neither starts
                    // a background refresh (NFR-2).
                    (output, skipped) = Self::apply_post_compact_fyi(tx, sid, now)?;
                } else {
                    // The context is rendered after the links, so a `/clear`
                    // continuation already sees its inherited scope (§7).
                    // A context that cannot be rendered must not cost the
                    // session record (FR-SES-6): the context and its stamp are
                    // skipped, and the session writes commit.
                    match super::fyi::session_fyi(tx, sid) {
                        Err(e) => {
                            skipped =
                                Some(format!("{}: the session-start context was skipped", e.code));
                        }
                        Ok(fyi) => {
                            // A clear written after this hook's start time but before
                            // its transaction is listed now; stamping the later time
                            // keeps it from being listed again.
                            let newest = fyi
                                .cleared
                                .iter()
                                .filter_map(|i| i.cleared_at.as_deref())
                                .max();
                            tx.set_last_fyi(sid, newest.filter(|t| *t > now).unwrap_or(now))?;
                            if let Some(text) = fyi.render() {
                                output = HookOutput::SessionContext(text);
                            }
                            refresh = fyi.checked > 0
                                && matches!(
                                    facts,
                                    HookFacts::Start {
                                        refresh_enabled: true,
                                        ..
                                    }
                                );
                        }
                    }
                }
                sid
            }
            EventKind::InstanceShutdown { scope_cwd, reason } => {
                let Some(inst) = event.instance_id.as_deref() else {
                    return Ok(Applied {
                        ignored: Some(IgnoreReason::UnstartedSession),
                        ..Applied::default()
                    });
                };
                let filter = scope_cwd
                    .as_deref()
                    .and_then(Path::to_str)
                    .map_or(InstanceCwdFilter::Any, InstanceCwdFilter::Exact);
                let active = tx.active_sessions_by_instance(&h.slug(), inst, filter)?;
                if active.is_empty() {
                    return Ok(Applied {
                        ignored: Some(IgnoreReason::UnstartedSession),
                        ..Applied::default()
                    });
                }
                for s in &active {
                    tx.set_last_event(s.id, now)?;
                    tx.set_session_end(
                        s.id,
                        Some(&SessionEnd {
                            reason: reason.clone(),
                            at: now.to_owned(),
                        }),
                    )?;
                }
                return Ok(Applied {
                    session: (active.len() == 1).then(|| active[0].id),
                    output: HookOutput::Nothing,
                    refresh: false,
                    skipped: None,
                    ignored: None,
                });
            }
            EventKind::SessionEnd { reason } => {
                // Ignore a SessionEnd for a session brot has never seen (for
                // example Claude Code's spurious SessionEnd on `--resume` or
                // `--fork-session`, P20): leave `sessions` untouched and record
                // the audit row as `ignored`.
                let h_slug = h.slug();
                if let Some(child) = event.subagent.as_ref().filter(|c| **c != event.session) {
                    let Some(existing) = tx.session_by_harness(&h_slug, child)? else {
                        return Ok(Applied {
                            ignored: Some(IgnoreReason::UnstartedSession),
                            ..Applied::default()
                        });
                    };
                    let (_parent, child_row) =
                        self.spawned(tx, h, &event.session, child, true, now)?;
                    if child_row.liveness != Liveness::Ended {
                        tx.set_session_end(
                            child_row.id,
                            Some(&SessionEnd {
                                reason: reason.clone(),
                                at: now.to_owned(),
                            }),
                        )?;
                    }
                    existing.id
                } else {
                    let Some(existing) = tx.session_by_harness(&h_slug, &event.session)? else {
                        return Ok(Applied {
                            ignored: Some(IgnoreReason::UnstartedSession),
                            ..Applied::default()
                        });
                    };
                    super::liveness::revive(tx, existing.id, now)?;
                    tx.set_last_event(existing.id, now)?;
                    if existing.liveness != Liveness::Ended {
                        tx.set_session_end(
                            existing.id,
                            Some(&SessionEnd {
                                reason: reason.clone(),
                                at: now.to_owned(),
                            }),
                        )?;
                    }
                    existing.id
                }
            }
            EventKind::ToolUsed { .. } => {
                let (session, note) = self.tool_used(tx, event, facts, now)?;
                skipped = note;
                session
            }
            EventKind::PreToolUse { .. } | EventKind::PreToolTargets { .. } => match facts {
                HookFacts::PreToolOff => {
                    // Name a known session, so the start of its command is on
                    // record. Nothing is created or touched.
                    let actor = event.subagent.as_deref().unwrap_or(&event.session);
                    return Ok(Applied {
                        session: tx.session_by_harness(&h.slug(), actor)?.map(|s| s.id),
                        ignored: Some(IgnoreReason::GuardDisabled),
                        ..Applied::default()
                    });
                }
                HookFacts::PreToolBenign => self.touch_actor(tx, event, now)?,
                HookFacts::PreTool { prepared } => {
                    let actor_id = self.touch_actor(tx, event, now)?;
                    let found = super::guard::match_store(tx, prepared)?;
                    if let Some((action, msg)) = super::guard::render_match(&found) {
                        output = match action {
                            GuardRuleAction::Warn => HookOutput::PreToolWarn(msg),
                            GuardRuleAction::Block => HookOutput::PreToolBlock(msg),
                            GuardRuleAction::Ignore => HookOutput::Nothing,
                        };
                    }
                    skipped.clone_from(&prepared.skipped);
                    actor_id
                }
                _ => self.touch_actor(tx, event, now)?,
            },
            EventKind::SubagentStart { child, .. } if *child != event.session => {
                let prev_parent_inactive = tx
                    .session_by_harness(&h.slug(), &event.session)?
                    .is_some_and(|s| s.liveness != Liveness::Active);
                let prev_child_inactive = tx
                    .session_by_harness(&h.slug(), child)?
                    .is_some_and(|s| s.liveness != Liveness::Active);
                let (parent_row, child_row) =
                    self.spawned(tx, h, &event.session, child, false, now)?;
                // Only DeepSeek Harness, Borg One, and OpenCode supply the
                // child's own transcript path (Claude Code supplies the parent's
                // transcript, which must never be copied onto the child). Every
                // harness's `cwd` may backfill `child.start_cwd` when missing so
                // directory-scoped `InstanceShutdown` finds active subagents.
                let child_transcript = matches!(
                    h,
                    Harness::DeepSeekHarness | Harness::Borg1 | Harness::OpenCode
                )
                .then(|| event.transcript.as_deref())
                .flatten();
                Self::backfill_session_meta(
                    tx,
                    &child_row,
                    event.cwd.as_deref(),
                    child_transcript,
                )?;
                Self::backfill_instance_id(
                    tx,
                    &child_row,
                    prev_child_inactive,
                    event.instance_id.as_deref(),
                    false,
                )?;
                Self::backfill_instance_id(
                    tx,
                    &parent_row,
                    prev_parent_inactive,
                    event.instance_id.as_deref(),
                    false,
                )?;
                // CF-5: attribute the subagent start event to the child session
                // so `session current` verifies the child's own start hook
                // without misattributing it to a nested-subagent parent.
                child_row.id
            }
            EventKind::SubagentStop { child } if *child != event.session => {
                // Ignore a SubagentStop for a child brot never saw start (for
                // example Claude Code's internal ephemeral micro-agents that
                // emit SubagentStop without SubagentStart).
                if tx.session_by_harness(&h.slug(), child)?.is_none() {
                    return Ok(Applied {
                        ignored: Some(IgnoreReason::UnstartedSession),
                        ..Applied::default()
                    });
                }
                let (parent, child) = self.spawned(tx, h, &event.session, child, true, now)?;
                if child.liveness != Liveness::Ended {
                    tx.set_session_end(
                        child.id,
                        Some(&SessionEnd {
                            reason: SUBAGENT_STOP.to_owned(),
                            at: now.to_owned(),
                        }),
                    )?;
                }
                parent.id
            }
            EventKind::Compacted => {
                // Compaction keeps the session ID (no link) and never starts
                // a background refresh (NFR-2).
                let sid = self.touch_actor(tx, event, now)?;
                if h != Harness::ClaudeCode {
                    // Claude Code discards `PostCompact` stdout and fires
                    // `SessionStart` (`source = "compact"`) immediately after,
                    // so Claude Code leaves `last_fyi_at` untouched here and
                    // emits `post_compact_fyi` on that `SessionStart` instead.
                    // Codex, Muse, and OpenCode emit bounded post-compaction
                    // context here (P21, T4 SL-04), skipping context fail-open
                    // on read failure while committing `last_event_at`.
                    (output, skipped) = Self::apply_post_compact_fyi(tx, sid, now)?;
                }
                sid
            }
            // An OpenCode execution that ended or an Antigravity turn-end Stop
            // leaves the session active (FR-HOOK-12) while still linking a
            // subagent and backfilling missing session metadata.
            EventKind::ExecutionEnded { .. } => self.touch_actor(tx, event, now)?,
            // A subagent event naming one session as both ends links nothing.
            _ => {
                self.touch(tx, h, &event.session, StartSource::Unknown, false, now)?
                    .id
            }
        };
        Ok(Applied {
            session: Some(session),
            output,
            refresh,
            skipped,
            ignored: None,
        })
    }

    /// Start the detached refresh (FR-STAT-6) once the session-start write
    /// has committed. The port reports its own failures (to `hook.log`):
    /// this phase never fails and never waits.
    fn after_commit(&self, _event: &HookEvent, applied: &Applied) {
        if let (true, Some(session)) = (applied.refresh, applied.session) {
            let _ = self.refresh.start(session);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::fakes::{FakeFs, FakeGit};
    use crate::recognize::{Candidate, Rule};
    use crate::types::{Locator, RawLocator};

    fn file(path: &str) -> Accepted {
        Accepted {
            candidate: Candidate {
                type_key: "file",
                raw: RawLocator::with_cwd(path, None),
                rule: Rule::FileWrite,
                custom: None,
                exit_proved: true,
            },
            locator: Locator {
                type_key: "file",
                subtype: None,
                key: format!("file:{path}"),
                fields: BTreeMap::from([("path".to_owned(), path.to_owned())]),
            },
        }
    }

    fn paths(accepted: &[(Accepted, crate::clean::deny::OnDisk)]) -> Vec<&str> {
        accepted
            .iter()
            .map(|(a, _)| a.locator.fields["path"].as_str())
            .collect()
    }

    /// Review m7 (P14): of an event's two candidates, the type
    /// contradiction is dropped and counted, and the other is kept, in
    /// either order.
    #[test]
    fn a_contradiction_drops_only_its_own_candidate() {
        let fs = FakeFs::new();
        fs.dir("/d/notes").file("/d/ok.txt");
        let git = FakeGit::new();
        let ports = crate::ports::Ports { fs: &fs, git: &git };
        for order in [["/d/notes", "/d/ok.txt"], ["/d/ok.txt", "/d/notes"]] {
            let (kept, contradicted) =
                type_checked(order.iter().map(|p| file(p)).collect(), &ports).unwrap();
            assert_eq!(paths(&kept), ["/d/ok.txt"], "{order:?}");
            assert_eq!(contradicted, 1, "{order:?}");
        }
    }

    /// Review m7 (P14): a candidate whose path cannot be read fails the
    /// whole event with `BROT101`, whatever the other candidates are.
    #[test]
    fn an_unreadable_path_fails_the_whole_event() {
        let fs = FakeFs::new();
        fs.dir("/d/notes")
            .file("/d/ok.txt")
            .dir("/d/locked")
            .file("/d/locked/x.txt")
            .unsearchable("/d/locked");
        let git = FakeGit::new();
        let ports = crate::ports::Ports { fs: &fs, git: &git };
        for order in [
            ["/d/ok.txt", "/d/locked/x.txt"],
            ["/d/locked/x.txt", "/d/ok.txt"],
            ["/d/notes", "/d/locked/x.txt"],
        ] {
            let e = type_checked(order.iter().map(|p| file(p)).collect(), &ports).unwrap_err();
            assert_eq!(e.code, ErrorCode::Io, "{order:?}: {e:?}");
        }
    }

    /// Regression (PR #70 T23): an explicit relative tool workdir produces
    /// `ToolUse::Shell { cwd: None }` across OpenCode, Antigravity, and Muse;
    /// post-tool auto-close must NOT fall back to `event.cwd` and close an
    /// unrelated PR in the outer repo.
    #[test]
    fn post_tool_close_preserves_unknown_relative_workdir_across_adapters() {
        use crate::fakes::{
            FakeHarnessRecords, FakeLiveness, FakeProcesses, FakeRefresh, FakeRepo,
        };
        use crate::hook::{self, EventKind, HookEnv};
        use crate::model::Harness;
        use crate::service::HostFacts;
        use crate::store::InMemoryStore;
        use crate::types::builtin_registry;
        use std::collections::BTreeMap;
        use std::path::PathBuf;

        let payloads: [(Harness, &str, &[u8]); 3] = [
            (
                Harness::OpenCode,
                "tool-after",
                br#"{"sessionID":"s-oc","directory":"/w/outer","tool":"shell","status":"completed","input":{"command":"gh pr close 7","workdir":"proj"},"result":{"output":{"exitCode":0,"output":""}}}"#,
            ),
            (
                Harness::Antigravity,
                "post-tool-use",
                br#"{"conversationId":"s-ag","cwd":"/w/outer","toolCall":{"name":"run_command","args":{"CommandLine":"gh pr close 7","Cwd":"proj"}}}"#,
            ),
            (
                Harness::Muse,
                "post-tool-use",
                br#"{"session_id":"s-mu","cwd":"/w/outer","tool_name":"bash","tool_input":{"command":"gh pr close 7","workdir":"proj"},"tool_response":{"exit_code":0,"output":""}}"#,
            ),
        ];

        for (harness, event_name, raw) in payloads {
            let store = InMemoryStore::new();
            let fs = FakeFs::new();
            let git = FakeGit::new();
            let mut remotes = BTreeMap::new();
            remotes.insert(
                "origin".to_owned(),
                "https://github.com/acme/outer.git".to_owned(),
            );
            git.repo(FakeRepo {
                common_dir: PathBuf::from("/w/outer/.git"),
                worktrees: vec![PathBuf::from("/w/outer")],
                remotes,
                ..FakeRepo::default()
            });
            let now = "2026-12-19T00:00:00Z";
            let clock = crate::fakes::FixedClock::new(now.parse().unwrap());
            let host = HostFacts {
                hostname: "host-a".to_owned(),
                os_user: "dev".to_owned(),
                brot_version: "0.11.0".to_owned(),
            };
            let types = builtin_registry();
            let ports = crate::ports::Ports { fs: &fs, git: &git };
            let svc = crate::service::Services {
                store: &store,
                types: &types,
                ports,
                clock: &clock,
                host: &host,
            };
            let procs = FakeProcesses::default();
            let live = FakeLiveness::default();
            let recs = FakeHarnessRecords::default();
            let no_ref = FakeRefresh::default();
            let rec_loader = |_: Option<&Path>| Ok(crate::config::RecognizeConfig::default());
            let guard_loader = |_: Option<&Path>| Ok(crate::config::Config::default());
            let clean_env_loader = || None;
            let trigger_loader = |_: Option<&Path>| false;
            let handler = super::HookHandler {
                svc,
                ports: super::HookPorts {
                    processes: &procs,
                    liveness: &live,
                    records: &recs,
                },
                event_name,
                home: Some(Path::new("/Users/dev")),
                git_env: false,
                recognize: &rec_loader,
                guard_config: &guard_loader,
                clean_env: &clean_env_loader,
                session_start_trigger: &trigger_loader,
                refresh: &no_ref,
            };

            let parsed = hook::parse(harness, event_name, raw, &HookEnv::default()).unwrap();
            let hook::Parsed::Event(ev) = parsed else {
                panic!("expected event for {harness:?}");
            };
            let EventKind::ToolUsed { ref tool } = ev.kind else {
                panic!("expected ToolUsed for {harness:?}");
            };
            assert!(
                matches!(tool, crate::hook::ToolUse::Shell { cwd: None, .. }),
                "{harness:?} must leave relative workdir as None"
            );
            let prepared = handler
                .prepare_post_tool_closes(&ev, tool)
                .expect("prepare_post_tool_closes");
            assert!(
                prepared.is_empty(),
                "{harness:?} must not resolve outer-repo PR when tool workdir was relative: {prepared:?}"
            );
        }
    }
}
