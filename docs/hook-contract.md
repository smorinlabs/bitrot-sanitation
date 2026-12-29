# `brot hook`: the contract for harness plugins

This document is for the separate plugin and skill repository (T4, `smorinlabs/bitrot-sanitation-skill`). It states what a plugin declares in each harness, what it passes to `brot`, and what `brot` gives back. brot owns this contract; T4 implements it. Every statement here follows the code in `crates/core/src/hook/`, `crates/core/src/service/hook.rs`, `crates/core/src/service/fyi.rs`, `src/hook.rs` and `src/refresh.rs`, and design §10. Where this document and design §10 disagree, the design is wrong and is fixed.

brot never writes harness configuration (FR-HOOK-17). It installs no hook, no plugin and no manifest. The declarations below are T4's to ship.

## 1. One command per event

**One-shot watches.** Forward the normal session lifecycle events. An
explicit end updates the session record. A separately authorized
[`brot watch` runner](watch.md) can observe that change. Never run
`watch create`, `watch run` or a callback from a plugin hook. A turn
finishing or an agent process disappearing cannot stand in for a session
end. Preserve the harness session ID and absolute working directory when
available. Never invent a PID for a shared server.

On session start or resume Brot can preserve the first and most recent
resolved working directories alongside the reported path. This helps a
runner recognize a path alias even if it is retargeted later. For watches
the hook records facts only. It never inventories users or waits for them.
Do not launch `watch wait` inside a hook or block on the ending session
from that same session.

The companion skill loads the embedded guide with `brot skill view -o table`.
Follow its cleanup topic for deferred work. On a client without
`brot watch create --help`, leave cleanup pending. Check support for
`--object-unused`, `--unused-for` and `brot watch wait --help` before
suggesting a separate observer. The observer only gets a signal to review
the object. It acquires no ownership or approval. These instructions
require no new hook event, payload field or plugin capability.

For [recorded decisions](watch.md#watch-a-recorded-decision), check create
help for the requested option. The companion guide routes blocker clearance
to the blockers topic and worker completion or verified PR merges to the
cleanup topic. An unverified hook close cannot prove a merge. Never use a
hook to reconcile on behalf of a watch, authorize a callback, infer a
worker report or start cleanup. A separate authorized reconciliation can
supply the merge evidence.

Each hook runs one process:

```
brot hook <harness> <event>
```

- `hook` must be the first argument. `<harness>` is `claude-code`, `codex`, `muse`, `opencode`, `antigravity`, `borg1`, `pi`, or `deepseek-harness`.
- The payload is JSON on stdin, at most 1 MiB (1,048,576 bytes). For an event brot handles, a longer payload is drained and recorded as an `error`. For an event name brot does not handle, stdin is read to end-of-file and discarded without being kept or parsed, so the harness never gets a broken pipe, and the event is recorded as `ignored`. For an unknown harness stdin is drained the same way and nothing is recorded. stdin that is a terminal is not read.
- **The plugin must close stdin after writing the payload.** brot reads stdin to end-of-file. If the pipe stays open, the hook waits until its deadline: **1 s** for the whole run, after which it writes one line to `hook.log` (naming the harness, the event, and what it was doing: reading stdin, waiting for the database, running the dispatcher, or writing stdout) and exits 0 having recorded nothing, so the event is lost and the harness waited about a second. The same deadline applies if the harness stops reading stdout: the hook then exits within about 100 ms more, and its stdout line may be cut off; the log line says so. Claude Code, Codex, Muse, Antigravity and Borg One close stdin themselves; the OpenCode plugin, Pi extension, and DeepSeek Harness plugin must end the stream they write.
- Session and subagent IDs must be at most 256 bytes with no control character; otherwise the event is recorded as `error`. A directory (`cwd`, `repo_root`, `transcript_path`, `transcriptPath`, `log_path`, `sessionFile`, a tool's working directory, OpenCode's `directory`, Antigravity's `workspacePaths`) is used only when absolute; a relative one is treated as absent.
- Claude Code, Muse and Borg One payloads carry `hook_event_name`; Antigravity payloads may carry camelCase `hookEventName`; Pi payloads may carry native snake_case `type` (`session_start`, `session_shutdown`, `tool_call`, `tool_result`, `session_compact`). When present and it does not name the event on the command line (`PostToolUse` for `post-tool-use`; `PreToolUse` for `pre-tool`), the event is recorded as `error`. For Codex the name is compared ignoring case and separators (the capture sent exact names; the lenient rule predates it and is kept) (`session_start` and `SESSION-START` both match `session-start`, and both `PreToolUse` and `pre-tool` match `pre-tool`), and a mismatch is recorded as `ignored`, not `error`.
- The process's working directory does not matter. brot takes the session's directory from the payload, and uses it to find a project configuration file. The background refresh child (§5) runs in `/`, so it reads no project configuration from either.
- An event name brot does not handle is accepted, recorded as `ignored`, prints nothing, and writes no `hook.log` line (it is logged only at `debug`). A plugin may therefore declare an event, such as `user-prompt-submit`, before brot handles it (design §15, C-1). `pre-tool` is handled across all seven harnesses, defaulting to pass-through (`[guard] mode = "off"`).
- **Exact-once delivery deduplication & hook coalescing (schema v14):** When a non-pending `PostToolUse`-class payload carries a usable tool-call ID (`tool_use_id` or `call_id` on Claude Code/Codex/Muse/Borg One, `toolCall.id` on Antigravity, `id`/`callID`/`call_id` on OpenCode, `toolCallId`/`call_id` on Pi, `callId`/`call_id` on DeepSeek Harness — a non-empty string of at most 256 bytes containing no control characters; an absent or unusable ID safely disables call-ID delivery deduplication for that event), brot computes an injective JSON 5-tuple delivery key `[harness, acting_session, event, call_id, tool_fingerprint]` (using the acting session `subagent ?? session` and a versioned 64-bit FNV-1a digest combining the normalized `ToolUse` with canonicalized pre-normalization tool input/response subtrees, storing only the 16-hex digest with zero raw paths, contents, or arguments) and persists it on committed `ok` events. Two distinct invocations that reuse the same `call_id` (even two `Write` calls to the same path with different file contents) hash differently and both execute; genuinely indistinguishable byte-equivalent repeated calls with the same `call_id` in the same session are treated as a duplicate delivery. A duplicate delivery is safely ignored (`duplicate-delivery`, exit 0, empty stderr, no `hook.log` line, no object/registration/`action_log` mutations, and no `after_commit` side effects), appending only a lightweight `hook_events` audit row (`outcome = 'ignored'`, `delivery_key = NULL`). Pending background shell events (`background_running`, DeepSeek `background`/`promoted`) omit `delivery_key` so their later completion delivery is not suppressed. Committed `delivery_key` receipts (enforced to require `outcome = 'ok'` on import) travel with `hook_events` across `db export`/`db import` so replaying an identical tool delivery after backup/restore or migration stays deduplicated while any new invocation with a distinct `call_id` or payload records fresh local provenance. Distinct tool calls in the same session, rule origin, and object `lifetime` generation that resolve to the same canonical live object (for example PR URL variants such as mixed case, `www.github.com`, default `:443`/`:80`, `/files`, or leading zeros) coalesce idempotently into the existing registration, preserving original timestamps and incrementing `seen_count`. `PreToolUse` events are never deduplicated by call ID so guards always check live state.

## 2. Events to declare, per harness

### Claude Code

Declare in the plugin's `hooks/hooks.json` (the settings `hooks` shape: `{"hooks": {"<Event>": [{"matcher": "", "hooks": [{"type": "command", "command": "…"}]}]}}`). The payload is Claude Code's own hook input, passed unchanged on stdin.

| Claude Code event | Command | What brot does |
|---|---|---|
| `SessionStart` | `brot hook claude-code session-start` | Creates or reopens the session; records the source, directory, transcript path and harness PID; links `/clear` continuations; prints the session-start context (§4), or on `source: "compact"` prints the bounded post-compaction context (§4) without starting a background refresh |
| `SessionEnd` | `brot hook claude-code session-end` | Marks an already-known session ended, with the reason; a `SessionEnd` for a session `brot` has never seen (such as Claude Code's `--resume`/`--fork-session` unstarted end) is recorded as `ignored` (`unstarted-session`) without creating a session row |
| `PreToolUse` | `brot hook claude-code pre-tool` | Optional raw-delete guard (P24, `[guard] mode`): pass-through (`ignored`) when `off` (default); warns or blocks (`§4`) when `Bash` runs a raw delete targeting a tracked object or deny-listed path |
| `PostToolUse` | `brot hook claude-code post-tool-use` | Registers worktrees, branches, PRs and new files the tool created (`Bash`, `Write`) |
| `PostToolUseFailure` | `brot hook claude-code post-tool-use-failure` | Records the event; a failed command registers nothing |
| `SubagentStart` | `brot hook claude-code subagent-start` | Links parent `spawned` child |
| `SubagentStop` | `brot hook claude-code subagent-stop` | The same link; marks the child ended |
| `PostCompact` | `brot hook claude-code post-compact` | Stamps `last_event_at` only (leaves `last_fyi_at` untouched, prints nothing, starts no background refresh). Claude Code discards `PostCompact` stdout and immediately fires `SessionStart` with `source: "compact"`, which delivers the post-compaction context (§4) |

brot reads only the `Bash` and `Write` tools. Other tools are recorded as `ignored` (`untracked-tool`). A `PostToolUse` matcher limited to `Bash|Write` saves one process per other tool call; an empty matcher is also correct.

### Codex (captured 2026-11-18 and 2026-11-23)

Declare in `hooks.json` or `[hooks]` in `config.toml`, as `[[hooks.<Event>]]` with `[[hooks.<Event>.hooks]]` `{type = "command", command = "…"}`. Codex runs a non-managed hook only after its definition is trusted (`[hooks.state.*]` in `~/.codex/config.toml`).

| Codex event | Command |
|---|---|
| `SessionStart` | `brot hook codex session-start` |
| `SessionEnd` | `brot hook codex session-end` |
| `PreToolUse` | `brot hook codex pre-tool` |
| `PostToolUse` | `brot hook codex post-tool-use` |
| `SubagentStart` | `brot hook codex subagent-start` |
| `SubagentStop` | `brot hook codex subagent-stop` |
| `PostCompact` | `brot hook codex post-compact` |

Codex 0.171.0 has no `PostToolUseFailure` event: it is not in Codex's hook documentation or its binary (checked 2026-11-22). Do not declare it; a failed command arrives as an ordinary `PostToolUse` (below). brot still accepts `brot hook codex post-tool-use-failure` if a later Codex adds the event.

One `codex exec` run was captured (codex-cli 0.169.0; P04-TS01; `tests/fixtures/hooks/codex/README.md`). It fired `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop` and `SessionEnd`; brot now handles `PreToolUse` (`pre-tool`, P24, pass-through when `[guard] mode = "off"`), while `UserPromptSubmit` and `Stop` are recorded as `ignored` (`unknown-event`), so declaring those two costs a process per event and gains nothing. A second capture (codex-cli 0.171.0, 2026-11-23; P17) reached subagents, automatic compaction, resume and fork:

- **Subagent events link parent `spawned` child.** Captured: `session_id` is the parent and `agent_id` the child, on both `SubagentStart` and `SubagentStop` (unlike Muse, which puts the child in `session_id`).
- **Compaction** sends `PreCompact` and `PostCompact` (`trigger: "auto"`), then `SessionStart` with `source: "compact"` and the same session ID. `PostCompact` currently emits bounded post-compaction context (§4) and stamps `last_fyi_at`, and neither `PostCompact` nor `SessionStart` (`source: "compact"`) starts a background refresh (`NFR-2`). Note: Codex's hook documentation does not confirm whether `PostCompact` accepts `additionalContext` (unverified in a live capture; kept on `PostCompact` until verified). **Resume** (`codex exec resume`) sends `SessionStart` with `source: "resume"` and the same session ID. **Fork** (`codex exec fork`) sends `SessionStart` with `source: "fork"`, a new session ID, and no parent field, so no fork link is recorded.
- `transcript_path` is null only for an `--ephemeral` run; otherwise it names the session's rollout file.
- **Every shell command counts as succeeded.** The captured `Bash` `tool_response` is the output as a plain string, with no exit status, and a failing `false` arrived as an ordinary `PostToolUse` (no `PostToolUseFailure` fired). A response that does carry a non-zero `exit_code` still counts as failed. A command that failed can therefore register an object; it is marked as needing validation (`brot object validate`), as with Claude Code's masked failures.
- **Parallel commands fire hooks once each.** Codex can run several shell commands in one tool call (`Promise.allSettled([exec_command(…), exec_command(…)])`); each fires its own `PreToolUse` and `PostToolUse` (observed 2026-11-22, codex-cli 0.171.0: 3 commands, 3 of each). Two events a few milliseconds apart are two commands, not a duplicate hook.
- **`cwd` is the directory from before the command**, as for Claude Code (`mkdir -p sub && cd sub && pwd` reported the parent). `transcript_path` was null.
- **`apply_patch` is ignored.** One patch can touch several files, and its response is undocumented.
- **Harness PID and the `/clear` link (P18).** The hook's direct parent is the native `codex` binary (V8, captured 2026-11-26), so brot records `harness_pid`. Codex's `/clear` (captured interactively, P17) starts a new session ID with `source: "clear"` and sends **no** `SessionEnd` for the old one. brot links the new session `continues` the one session of the same process that is still open and not a subagent (`rule: same-process-clear`), and ends that old session with reason `clear`.
- **No fork link.** The rollout's `forked_from_id` key is unverified, so nothing reads it.
- The `PostToolUseFailure` payload is undocumented and did not fire in the capture; the event is recorded and registers nothing.

### Muse

Declare in the plugin manifest `.muse-plugin/plugin.json`, as `capabilities.hooks[] = {id, event, command: [argv…]}`. Muse runs plugin hooks only after `muse plugins approve <id>`. The command is an argument vector, for example `["brot", "hook", "muse", "session-start"]`.

| Muse event | Command (argv) |
|---|---|
| `SessionStart` | `brot hook muse session-start` |
| `SessionEnd` | `brot hook muse session-end` |
| `PreToolUse` | `brot hook muse pre-tool` |
| `PostToolUse` | `brot hook muse post-tool-use` |
| `PostToolUseFailure` | `brot hook muse post-tool-use-failure` |
| `SubagentStart` | `brot hook muse subagent-start` |
| `SubagentStop` | `brot hook muse subagent-stop` |
| `PostCompact` | `brot hook muse post-compact` |

Captured interactively (P17, Muse 1.4.25): `/compact` sends only `PostCompact` (`trigger: "manual"`), with no `PreCompact` and no compaction `SessionStart`; `PostCompact` emits bounded post-compaction context (§4) without starting a background refresh. `/clear` ends the old session with `reason: "other"`, then starts a new ID with `source: "clear"`; `/fork` fires no hook, and the fork's first run sends `SessionStart` with `source: "fork"` and no parent field. brot links a Muse `/clear` (P18): a `SessionStart` with `source: "clear"` `continues` the session of the same `muse-bin-*` process that ended, for any reason, and that nothing continues yet (`rule: same-process-clear`).

brot reads the `bash` and `write_file` tools. Muse does not say whether a `write_file` created a file, so file writes register nothing; `bash` commands register normally. Inside a subagent, Muse puts the child's ID in `session_id`; brot takes the parent from `MUSE_SESSION_ID` (§3). Muse's built-in reminder observers (`subagent_id` ending in `-reminder`) are ignored.

### OpenCode

OpenCode has no command hooks. The T4 plugin is an OpenCode server plugin; it receives JavaScript objects and runs `brot` itself, writing the object it received to stdin as JSON, **unchanged**, except for the two optional fields named below.

| OpenCode source | Command | Object on stdin |
|---|---|---|
| the `session.created` event | `brot hook opencode session-created` | the event (`data.sessionID`; `data.parentID` on a child) |
| `session.hook("fork")` or `session.forked` | `brot hook opencode session-forked` | the hook input `{sessionID}` (the new session), plus optional `forkedFrom` and `directory` (or raw `session.forked` event envelope) |
| a `session.execution.*` event other than `started` | `brot hook opencode execution-ended` | the event (`data.sessionID`, `data.reason`) |
| the `session.deleted` event | `brot hook opencode session-deleted` | the event (`data.sessionID`) |
| `tool.execute.before` | `brot hook opencode pre-tool` | the hook input (`sessionID`, `tool`, `input`), plus optional `directory`; prints guard decision JSON (`§4`) when `[guard] mode` is `warn` or `block` |
| `tool.execute.after` | `brot hook opencode tool-after` | the hook input (`sessionID`, `tool`, `input`, `result`), plus optional `directory` |
| `session.compaction.ended` (or compaction hook, P21) | `brot hook opencode post-compact` | the event (`data.sessionID`, `location.directory`) or hook input (`sessionID`); prints `{"context": …}` (§4) when there are tracked objects or blockers |

Optional fields the plugin adds at the top level:

- **`clearedFrom`** on a root `session-created` (P18): the session that `/clear` replaced. brot then records the start as `clear` and links the new session `continues` that one (`link_source = hook`, `rule = payload.clearedFrom`). OpenCode itself names no old session on `/clear`.

- **`forkedFrom`** on `session-forked`: the parent session's ID. OpenCode's `session.hook("fork")` input carries only `{ sessionID }`, but **verified live on OpenCode v2.5.1**: calling `await ctx.session.get({ sessionID })` inside the fork hook returns `{ id, fork: { sessionID: "<parent>", boundary }, location: { directory } }`. The T4 plugin sends `forkedFrom` (and `directory`) from `ctx.session.get`, so `brot` records `forked_from` with `link_source = hook` immediately without touching SQLite. Without `forkedFrom`, brot falls back to reading `session_v2.fork_session_id` from OpenCode's database only when no `-wal`/`-shm`/`-journal` side files exist (OpenCode keeps side files while running, and even after standalone exit on v2.5.1).
- **`directory`** on `pre-tool`, `tool-after`, `session-forked`, and synthetic root `session-created`: the session's directory (tracked from `session.created`, `session.compaction.ended`, and `ctx.session.get`, falling back to `ctx.location.directory`). **OpenCode v2.5.1 omits `input.workdir` on default-cwd `shell` tool calls**, so attaching `directory` ensures relative paths in `pre-tool` and `tool-after` resolve against the session workspace. (OpenCode `write` still reports create vs overwrite only in result text on v2.5.1, so file writes stay `FileChange::Unknown` and register nothing; `shell` commands register normally.)

**Root sessions: send `session-created` yourself (recommended).** OpenCode does not deliver the root session's `session.created` to plugins (D8). The plugin should therefore run, the first time it sees a root session (one with no parent), `brot hook opencode session-created` with the minimal object:

```json
{"data":{"sessionID":"<root session ID>"}}
```

brot treats it as a session start: it prints the session-start context (§4) and, when configured, starts the background refresh (§5). Without it, a root OpenCode session gets no session-start context and no background refresh; its session row is still created, on its first tool event. Sending it again for the same session is harmless: the row is not duplicated, blockers already reported are not reported again (each session start reports only what cleared since the last one), and no second refresh starts while one for that session runs (`tests/hook_context.rs`, `tests/cli_hook_refresh.rs`).

**`/clear` in the TUI** (P17): OpenCode delivers a new root `session.created` (no `parentID`) for the new session and nothing for the old one, which ends by liveness. A headless `opencode run` never delivers the root `session.created`.

Not forwarded: `location.shutdown` (no session; such sessions end by liveness, design §10.4).

**Attribution of explicit `brot` calls (FR-HOOK-4).** Calls the agent makes in its shell (`brot object register …`) find their session from the environment. OpenCode 2.3.0 sets `OPENCODE_SESSION_ID` in the agent shell, and brot reads it, so nothing is needed there. For older OpenCode versions, the plugin's `tool.execute.before` hook prefixes the shell command with exactly:

```
BROT_SESSION=opencode:<sessionID> 
```

(the session ID, then one space, then the original command).

### Antigravity

Declare in the plugin's root `hooks.json` (native Antigravity plugins load `<plugin-root>/hooks.json`, never `hooks/hooks.json`), or in global `~/.gemini/config/hooks.json` or workspace `<cwd>/.agents/hooks.json`. Top-level keys in `hooks.json` are named hook groups (`{"brot": {"SessionStart": [...], "PreToolUse": [{"matcher": "...", "hooks": [...]}], "PostToolUse": [{"matcher": "...", "hooks": [...]}], "Stop": [...]}}`). `PreToolUse` and `PostToolUse` wrap handlers in `{"matcher": ..., "hooks": [...]}`; `SessionStart` and `Stop` take a flat array of handler objects `[{"type": "command", "command": "…"}]`. The payload is Antigravity's camelCase JSON hook input, passed unchanged on stdin.

| Antigravity event | Command | What brot does |
|---|---|---|
| `SessionStart` | `brot hook antigravity session-start` | Creates or reopens the session (`conversationId`, `cwd` or first absolute entry in `workspacePaths`, `transcriptPath`); links `rootConversationId` `spawned` `conversationId` when they differ; prints the session-start context (§4) or `{}` |
| `PreToolUse` | `brot hook antigravity pre-tool` | Optional raw-delete guard (P24, `[guard] mode`): checks `run_command` (`args.CommandLine`, `args.Cwd`) against tracked objects and the deny list; links subagents via `rootConversationId`; prints `{}` when `off`/safe/fail-open, `{"decision":"allow","reason":…}` in `warn` mode, or `{"decision":"deny","reason":…}` in `block` mode (§4) |
| `PostToolUse` | `brot hook antigravity post-tool-use` | Registers worktrees, branches, PRs (from `result`), and newly created files (`run_command`, `write_file`, `write_to_file`); links subagents via `rootConversationId`; ignores failed calls (`error` non-empty or non-zero exit code in `result`) and other tools; prints `{}` |
| `Stop` | `brot hook antigravity stop` | Stamps `last_event_at` (`ExecutionEnded`) without closing the session; links subagents via `rootConversationId`; prints `{}` to allow the stop |

Details and limits verified against Antigravity CLI 1.5.22+ / App 2.38.0+ (backward-compatible with 1.5.16) and the Antigravity hook specification:

- **CamelCase common fields.** brot reads `conversationId` as the session ID, optional `rootConversationId` for subagent parent attribution (below), `transcriptPath` (when absolute) as the transcript path, `cwd` (when absolute) as the session directory falling back to the first absolute path in `workspacePaths`, and optional `hookEventName` (verified to match the CLI event name). When `SessionStart` was missed (for example an existing conversation resumed across a plugin install), non-start events (`PreToolUse` when the guard is enabled, `PostToolUse`, `Stop`) backfill `transcript_path` and `start_cwd` if currently empty without overwriting existing values.
- **Subagent attribution via `rootConversationId` (CLI `v1.5.22+` / App `v2.38.0+`).** Antigravity sends `rootConversationId` in common hook fields on all events (`SessionStart`, `PreToolUse`, `PostToolUse`, `Stop`). In a top-level conversation it equals `conversationId` (no link); inside a subagent it names the top-level conversation while `conversationId` is the subagent UUID. When `rootConversationId` is present and differs from `conversationId`, brot links `rootConversationId` `spawned` `conversationId` (`link_source = hook`, `rule = payload.rootConversationId`), attributes the subagent's tool registrations to the child session (making them visible in the parent's D-21 scope), and records the child's own `transcriptPath` and `cwd` on the child row.
- **Tools read by `PostToolUse`.** `toolCall` carries `name` and `args`; a non-empty top-level `error` string marks the tool call as failed and registers nothing.
  - `run_command`: `args.CommandLine` is passed to brot's shell command recognizer, with working directory from `args.Cwd` (if present and absolute; a relative `args.Cwd` stays unknown rather than falling back to the session directory) or, when `args.Cwd` is absent, the session directory. On Antigravity CLI `v1.5.22+` / App `v2.38.0+`, `PostToolUse` also includes a top-level `result` string (e.g. `"Command exited with code 0.\n\nCommand output:\n…"`): brot marks the command failed when `result` reports a non-zero exit code (even if `error` is empty) and extracts the command output (after `"Command output:\n"` when present, or raw `result` otherwise) so commands whose locator appears only in stdout (such as `gh pr create`) are auto-detected. On older Antigravity versions without `result`, `output` stays absent and `gh pr create` is not auto-detected.
  - `write_file` (Antigravity CLI tool): `args.Path` (absolute, or joined to the session directory when relative). `write_file` fails if the target exists unless `args.Overwrite` or `args.Append` is `true`, so a successful call with neither flag set registers a newly created file (`FileChange::Created`), while `Overwrite: true` or `Append: true` maps to `FileChange::Unknown` and registers nothing (no guessing).
  - `write_to_file` (Antigravity App / IDE tool): `args.TargetFile` (absolute, or joined to the session directory when relative). A successful call with `args.Overwrite` absent or `false` registers a newly created file (`FileChange::Created`); `Overwrite: true` maps to `FileChange::Unknown` and registers nothing.
  - Other tools (`read_file`, `view_file`, `edit_file`, `replace_file_content`, `multi_replace_file_content`, etc.) are recorded as `ignored` (`untracked-tool`). A `PostToolUse` matcher of `run_command|write_file|write_to_file` saves one process per other tool call; `""` or `"*"` is also correct.
- **`PreToolUse` `"allow"` vs `"auto_approve"` (verified).** In Antigravity's `PreToolUse` response schema, `"decision": "allow"` is a no-op with respect to approval policy (standard permission rules, sandbox checks, and user confirmation prompts still apply); only `"auto_approve"` suppresses interactive confirmation prompts. brot's `[guard] mode = "warn"` therefore emits `{"decision":"allow","reason":…}` safely without ever auto-approving a destructive command.
- **`Stop` is turn-end, not session-end.** Antigravity's `Stop` hook fires whenever an execution loop/turn terminates (`terminationReason`, `fullyIdle`), not when a conversation is permanently closed. brot therefore maps `Stop` to `ExecutionEnded` (stamping `last_event_at` while keeping the session `active`), never `SessionEnd`, so active conversations are not falsely marked ended between turns. Sessions transition to `presumed-dead` via transcript staleness (`transcriptPath` mtime).
- **No harness PID and no `SessionEnd` event.** Antigravity does not currently expose a `SessionEnd` or dedicated `SubagentStart`/`SubagentStop` hook event (subagent lineage comes from `rootConversationId` above), and its process tree is not verified, so `harness_pid` stays empty.
- **Home exclusions.** Files under `~/.gemini` (Antigravity's internal brain/artifacts/config) are excluded from automatic file-creation registration by default.
- **Attribution of explicit `brot` calls (FR-HOOK-4).** Antigravity sets `ANTIGRAVITY_CONVERSATION_ID` in every shell command run by the agent, and brot reads it automatically.

### Borg One (`borg1`)

Declare hooks in user `~/.borg1/config.toml` (always loaded) or project `<repo>/.borg1/config.toml` (loaded only when the repository's canonical root is trusted in `~/.borg1/trust.toml`). Every `brot` hook in Borg One **must** set `format = "claude"` (Borg One defaults to `"simple"`, which does not pass Claude-format JSON on stdin).

| Borg One event | Config | Command | What brot does |
|---|---|---|---|
| `SessionStart` | `[[hooks.SessionStart]]` (`format = "claude"`) | `brot hook borg1 session-start` | Creates or reopens the session (`startup`, `resume`, `fork`, `clear`, `compact`); records `harness_pid` for `borg1`; links `forked_from`, `/clear` continuations, and child subagents (`is_subagent = true`, `parent_session_id`); prints session-start context — or, when `source == "compact"`, post-compaction context without starting a background refresh (§4) |
| `SessionEnd` | `[[hooks.SessionEnd]]` (`matcher = "*"`, `format = "claude"`) | `brot hook borg1 session-end` | Marks an already-known session ended with `reason` (reusing the P20 unstarted-session ignore rule); `matcher = "*"` ensures `subagent_complete` also fires |
| `PreToolUse` | `[[hooks.PreToolUse]]` (`matcher = "Bash\|Monitor"`, `format = "claude"`) | `brot hook borg1 pre-tool` | Optional raw-delete guard (`[guard] mode`): checks `Bash` and `Monitor` (`tool_input.command`) against tracked objects and the deny list; prints Claude-format `PreToolUse` warn/deny JSON (§4) |
| `PostToolUse` | `[[hooks.PostToolUse]]` (`matcher = "Bash\|Write"`, `format = "claude"`) | `brot hook borg1 post-tool-use` | Registers worktrees, branches, PRs, and newly created files (`Bash`, `Write`); ignores failed calls and other tools |

`brot` also accepts `brot hook borg1 post-tool-use-failure` if ever sent (marking the call failed and registering nothing).

Details of Borg One's `format = "claude"` contract (v1):

- **Common fields and subagent lineage.** Every event sends `session_id`, `transcript_path`, `cwd`, `permission_mode`, and `hook_event_name`, plus optional additive `parent_session_id` (present on child subagents and forks) and `is_subagent` (`true` on spawned child subagents; omitted when false). When `is_subagent` is `true` and `parent_session_id` names another session:
  - `SessionStart` links `parent_session_id spawned session_id` (`link_source = hook`, `rule = payload.parent_session_id`) and prints nothing (so child subagents do not consume the parent's `last_fyi_at` or receive parent FYI).
  - `PreToolUse` and `PostToolUse` normalize to parent + child so objects registered inside a subagent belong to the child (and join the parent's D-21 scope) and ensure the `spawned` link exists.
  - `SessionEnd` (when `is_subagent` is `true` or `reason == "subagent_complete"`, with `parent_session_id` or legacy `parent`) ends only the child session with `reason`, leaves the parent active, and records the `spawned` link if absent; an unstarted child `SessionEnd` is still ignored (`unstarted-session`).
- **Compaction via `SessionStart` (`source == "compact"`).** Borg One has no separate `PostCompact` event; it fires `SessionStart` with `"source": "compact"`. brot renders the full post-compaction context (outstanding tracked objects + cleared blockers + open checked and agent blockers), stamps `last_fyi_at`, starts **no** background refresh (`NFR-2`), and emits it in the `SessionStart` `additionalContext` envelope (§4).
- **Fork and `/clear` links.** `SessionStart` accepts optional `forked_from` (falling back to `parent_session_id` when `source == "fork"` and not a subagent; `link_source = hook`, `rule = payload.forked_from`) and optional `cleared_from` (`link_source = hook`, `rule = payload.cleared_from`). When `source == "clear"` arrives without `cleared_from`, brot falls back to the same-process `/clear` rule (`rule = same-process-clear`) matching the unique `borg1` session of the same PID that ended with reason `clear` or `new_session`.
- **Tools read by `PostToolUse`.**
  - `Bash`: prefers additive `tool_ok` (`true`/`false`) for failure detection, falling back on older `borg1` builds to checking `tool_response` for `[exit code N]`, `[timed out …]`, `[aborted]`, or `failed to start bash: ` (and object `tool_response` `interrupted`/`exit_code`). Prefers additive `tool_stdout` for stdout, falling back to `tool_response` split before `\n[stderr]\n` (treating `(no output)` and `[stderr]`-only responses as empty) so `gh pr create` URL recognition works cleanly.
  - `Write`: ignores failed writes (`tool_ok == false`). Maps additive `file_created`: `true` → `FileChange::Created` (registers file), `false` → `FileChange::Modified` (registers nothing), absent → `FileChange::Unknown` (no guessing).
  - Other tools are recorded as `ignored` (`untracked-tool`).
- **Harness PID and home exclusions.** The hook's direct (or shell-wrapped) parent binary `borg1` records `harness_pid`. Files under `~/.borg1` (config, trust store, session logs, traces, context views) are excluded from automatic file-creation registration by default.
- **Attribution of explicit `brot` calls (FR-HOOK-4).** Borg One exports `BORG1_SESSION_ID` in `Bash` and `Monitor` tool shells, and brot reads it automatically.

### Pi (`@earendil-works/pi`)

Pi has no declarative command hooks. The companion TypeScript extension (installed globally under `~/.pi/agent/extensions/`, via a Pi package in `settings.json`, or project-locally under `<cwd>/.pi/extensions/`) subscribes to in-process lifecycle events via `pi.on(...)` and spawns `brot hook pi <event>` with `node:child_process` `spawn` (closing stdin with `p.stdin.end(json)`). See `docs/research/pi.md`.

| Pi event (`type`) | Command | Key JSON fields on stdin | What brot does |
|---|---|---|---|
| `session_start` | `brot hook pi session-start` | `sessionId`, `cwd?`, `sessionFile?`, `reason?` (`startup\|reload\|new\|resume\|fork`), `forkedFrom?`, `clearedFrom?` | Creates or reopens the session; records `sessionFile` as `transcript_path`; maps `new` → `clear` (`continues` via `clearedFrom`), `fork` or `startup`+`forkedFrom` (CLI `pi --fork`) → `fork` (`forked_from` via `forkedFrom`), `resume`/`reload` → `resume`; prints `{"context":"…"}` (§4) when non-empty |
| `session_shutdown` | `brot hook pi session-end` | `sessionId`, `cwd?`, `sessionFile?`, `reason?` (`quit\|reload\|new\|resume\|fork`) | `reason: "reload"` maps to `ExecutionEnded` so the session stays `active`; all other reasons mark an already-known session `ended` (unstarted sessions are ignored per P20) |
| `tool_call` | `brot hook pi pre-tool` | `sessionId`, `cwd?`, `sessionFile?`, `toolName`, `input` | Optional raw-delete guard (`[guard] mode`): checks `bash` only (`powershell` and other tools are `untracked-tool`); prints empty on `off`/safe/fail-open, `{"context":"…","decision":"warn","reason":"…"}` on `warn`, or `{"decision":"deny","reason":"…"}` on `block` (extension returns `{ block: true, reason }`) |
| `tool_result` | `brot hook pi post-tool-use` | `sessionId`, `cwd?`, `sessionFile?`, `toolName`, `input`, `isError?`, `exitCode?`, `output?`, `structuredContent?`, `content?` | `bash`: registers worktrees, branches, and PRs (failed when `isError == true`, `exitCode != 0`, or both are absent; output read from `output`, `structuredContent.output`, or text `content`). `write`: `FileChange::Unknown` (D5: Pi's `write` overwrites unconditionally without reporting create vs. overwrite, so writes register nothing; `isError: true` is `FailedFileWrite`). Other tools (including `powershell`) are `untracked-tool` |
| `session_compact` | `brot hook pi post-compact` | `sessionId`, `cwd?`, `sessionFile?`, `reason?` | Stamps `last_event_at` and `last_fyi_at`, prints `{"context":"…"}` (§4) when non-empty; never starts a background refresh |

Details and limits verified against Pi 1.10.0:

- **Context injection without mutating the transcript.** The extension queues any `{"context":"…"}` returned by `session-start`, `post-compact`, or `pre-tool` `warn` and delivers it once on the next `context` event as a non-persisted `role: "custom"` (`display: false`) message so `session.jsonl` is untouched and prompt caching is preserved on idle turns.
- **Lineage across extension reloads.** Because Pi reloads extension instances on `/new`, `/fork`, and `/clone`, the extension reads line 1 (`SessionHeader.id`) of `header.parentSession` or `event.previousSessionFile` read-only and forwards it as `forkedFrom` or `clearedFrom`.
- **Payload bounding.** Because Pi's `tool_result` for `write` embeds the full file body and `session_compact` embeds `compactionEntry.systemMessage`, the extension forwards trimmed payloads (`input.path` only for `write`, bounded `output` for `bash`, metadata only for `post-compact`) so events stay well under `brot`'s 1 MiB limit.
- **No built-in subagents; `harness_pid` policy.** Pi core has no built-in subagent runtime. On Homebrew/npm installs Pi runs under `node`, so `harness_pid` stays empty and liveness uses `sessionFile` mtime (standalone Bun-compiled `pi` binaries record `harness_pid`). Ephemeral `--no-session` runs have no `sessionFile` and end normally via `session_shutdown`.
- **Home exclusions & attribution.** Files under `~/.pi` are excluded from automatic file registration. Pi automatically sets `PI_SESSION_ID` in `bash` and `powershell` tool calls, and `brot` reads it automatically.

### DeepSeek Harness (`dsh`)

DeepSeek Harness (`@deepseek-ai/dsh`, built on `@deepseek-ai/cordis`) runs plugins in-process in the `dsh` Host. The companion T4 plugin (`plugins/brot/deepseek-harness/brot.mjs` in `bitrot-sanitation-skill`, also packaged as a `dsh.bundle`) listens to Cordis lifecycle and tool events and runs `brot hook deepseek-harness <event>` outside `dsh`'s workspace shell sandbox (`docs/research/deepseek-harness.md`).

| Cordis source | Command | Payload on stdin |
|---|---|---|
| `agent/created` | `brot hook deepseek-harness session-start` | `{sessionId, source?, origin?, isSeeded?, parentSession?, clearedFrom?, cwd?, transcriptPath?}`; prints `{"context": …}` (§4) when non-empty |
| `agent/disposed` | `brot hook deepseek-harness session-end` | `{sessionId, reason: "disposed", cwd?}` |
| `tools/pre-execute` | `brot hook deepseek-harness pre-tool` | `{sessionId, callId?, tool, host?, cwd?, input}` for local `bash`/`pwsh`; prints guard decision JSON (§4) when `[guard] mode` is `warn` or `block` |
| `tools/result` | `brot hook deepseek-harness tool-after` | `{sessionId, callId?, tool, host?, cwd?, input, result}` for local `bash`, `pwsh`, `write`, `str_replace_editor` |
| `subagent/start` | `brot hook deepseek-harness subagent-start` | `{parentSessionId, id, provider?, runId?, cwd?}` (links parent `spawned` child) |
| `subagent/end` | `brot hook deepseek-harness subagent-stop` | `{parentSessionId, id, provider?, runId?, stopReason?, cwd?}` (ends child) |
| `session/event` (`compaction/end` without error) | `brot hook deepseek-harness post-compact` | `{sessionId, cwd?}`; prints `{"context": …}` (§4) when non-empty (must be called asynchronously outside the synchronous `session/event` listener) |

Details and limits verified against `deepseek-ai/deepseek-harness` commit `9e7a0955` (`@deepseek-ai/dsh@0.3.0-rc.4`; documented / source-verified, see §6):

- **Tools read by `tool-after` and `pre-tool`.**
  - `bash` and `pwsh`: one-shot results carry structured `result.value` (`{kind: "foreground" | "background" | "promoted", cwd, exitCode, signal, timedOut, aborted, sandbox: {denied}, stdout: {text}}`); persistent PTY results carry string `result.value` with failure trailers (`[Command finished with exit code N]`, `[exit code: N]`, `[Command timed out or OOM]`, `[shell killed by signal: ...]`, `[shell exited: ...]`). Background, promoted, aborted, timed-out, sandbox-denied, or non-zero exit calls fail closed and register nothing.
  - `write`: structured `result.value.operation` (`"create"` vs `"update"`, falling back to `result.meta.operation`). Only `"create"` registers a new file (`FileChange::Created`); `"update"` maps to `FileChange::Modified` and registers nothing; `isError: true` is ignored (`failed-file-write`).
  - `str_replace_editor`: `input.command == "create"` with `isError: false` registers `input.path` as `FileChange::Created`; other subcommands are ignored (`untracked-tool`).
  - **Remote execution hosts.** When `host` (`exec.host`) is present and non-empty, `pre-tool` and `tool-after` are ignored (`remote-host`) so remote filesystem/git paths are never registered locally.
- **Session lineage, transcript path, and liveness.**
  - `agent/created` with `origin: "subagent"` and `parentSession` maps to `SubagentStart`; `origin: "side" | "rewind"` or `isSeeded: true` (when `source != "resume"`) maps to `StartSource::Fork` with `forked_from = parentSession`.
  - Under default JSONL persistence (`dsh-session-persistence-jsonl`), the plugin computes `transcriptPath` deterministically under `$DSH_HOME/sessions/<projectDir>/<encodeSegment(sessionId)>/session.v4.jsonl[.zstd]` (omitting it when `$DSH_HOME/sessions/.segments/sessions.sqlite` is present). `brot` leaves `harness_pid = NULL` (single Host serves multiple sessions) and uses `transcriptPath` mtime for liveness (`presumed-dead`).
- **Context injection format (v4).** When injecting `{"context": text}` into `agent.inject(...)` (on `session-start` / `post-compact`) or `tools/post-execute` `additionalContexts` (on `pre-tool` `warn`), the plugin emits a v4 `UserMessage` with UUID `id`, `role: "user"`, `content: [{type: "text", text}]`, and `source: {kind: "brot"}`.
- **Home exclusions.** Files under `~/.dsh` are excluded from automatic file-creation registration by default.
- **Attribution of explicit `brot` calls (FR-HOOK-4).** DeepSeek Harness sets `DSH_SESSION_ID` in local `bash`/`pwsh` and persistent PTY shells, and `brot` reads it automatically.

## 3. Environment variables

Inside `brot hook`, the payload's session ID is authoritative, and the session variables of the environment (`CLAUDE_CODE_SESSION_ID`, `CODEX_THREAD_ID`, `OPENCODE_SESSION_ID`, `ANTIGRAVITY_CONVERSATION_ID`, `BORG1_SESSION_ID`, `PI_SESSION_ID`, `DSH_SESSION_ID`, `BROT_SESSION`) are ignored, with one exception.

| Variable | Read by `brot hook` | Why |
|---|---|---|
| `MUSE_SESSION_ID` | yes, Muse only | The root Muse session. Inside a subagent it is the only source of the parent; without it a Muse subagent event is ignored, and a tool event in a subagent is attributed to the child alone |
| `MUSE_PLUGIN_ROOT`, `CLAUDE_PLUGIN_ROOT`, `PLUGIN_ROOT` | yes | Plugin-version discovery (§7) |
| `OPENCODE_DB`, else `$XDG_DATA_HOME/opencode/opencode.db` | yes, OpenCode `session-forked` without `forkedFrom` | The fork-record read (§2, OpenCode) |
| `BROT_DB`, `XDG_DATA_HOME` | yes | The database (`$XDG_DATA_HOME/brot/brot.db`) |
| `XDG_STATE_HOME` | yes | `hook.log` and the refresh locks (`$XDG_STATE_HOME/brot/`) |
| `XDG_CONFIG_HOME`, `XDG_CONFIG_DIRS`, `BROT_CONFIG` | yes | Configuration (`[guard]`, `[recognize]`, `evaluate.triggers`, `[deny]`) |
| `BROT_LOG_LEVEL` | yes | The `hook.log` level (default `warn`) |

In the agent's shell (not in the hook), `CLAUDE_CODE_SESSION_ID`, `CODEX_THREAD_ID`, `MUSE_SESSION_ID`, `OPENCODE_SESSION_ID`, `ANTIGRAVITY_CONVERSATION_ID`, `BORG1_SESSION_ID`, `PI_SESSION_ID`, `DSH_SESSION_ID` and `BROT_SESSION` attribute explicit `brot` calls (design §10.2). Inside a Muse subagent's shell `MUSE_SESSION_ID` is still the root session, so explicit calls there attribute to the root.

## 4. What brot prints, and when

Only **session start**, **post-compaction** (P21), or the **pre-tool raw-delete guard** (`pre-tool`, P24, when `[guard] mode` is `warn` or `block`) can print non-empty output, and only when there is something to say. Every other event carries no output (except Antigravity's `{}` acknowledgement on handled events).

- The **session-start** events are `session-start` (Claude Code, Codex, Muse, Antigravity, Borg One, Pi, DeepSeek Harness), and for OpenCode a root `session-created` (no `parentID`; the plugin sends it itself, §2) and `session-forked`. A child's `session-created` (OpenCode), `is_subagent: true` `session-start` (Borg One), or `origin: "subagent"` `session-start` (DeepSeek Harness) prints nothing.
- The **post-compaction** context (P21) is emitted on `session-start` with `source: "compact"` for Claude Code and Borg One (Claude Code discards `PostCompact` stdout and immediately fires `SessionStart` with `source: "compact"`, so `brot hook claude-code post-compact` stamps `last_event_at` only, leaves `last_fyi_at` untouched, and prints nothing; Borg One has no `PostCompact` event and signals compaction directly via `SessionStart` with `source: "compact"`), and on `post-compact` for Codex, Muse, OpenCode, Pi, and DeepSeek Harness. Antigravity has no `post-compact` event.
- The **pre-tool guard** event is `pre-tool` (Claude Code, Codex, Muse, OpenCode, Antigravity, Borg One, Pi, DeepSeek Harness). It prints nothing (or `{}` on Antigravity) when `[guard] mode = "off"` (the default), when the tool is not a shell command, when no raw-delete verb targets a tracked object or deny-listed path, or on any config/database fail-open path.

When brot prints, stdout is exactly one line of JSON followed by a newline:

| Harness | stdout with session-start context | stdout with post-compaction context | stdout with no context / other handled events |
|---|---|---|---|
| Claude Code | `{"hookSpecificOutput":{"additionalContext":"<text>","hookEventName":"SessionStart"}}` (`session-start`) | `{"hookSpecificOutput":{"additionalContext":"<text>","hookEventName":"SessionStart"}}` (`session-start` with `source: "compact"`; `post-compact` is always empty) | empty |
| Borg One | `{"hookSpecificOutput":{"additionalContext":"<text>","hookEventName":"SessionStart"}}` (`session-start`) | `{"hookSpecificOutput":{"additionalContext":"<text>","hookEventName":"SessionStart"}}` (`session-start` with `source: "compact"`) | empty |
| Codex, Muse | `{"hookSpecificOutput":{"additionalContext":"<text>","hookEventName":"SessionStart"}}` (`session-start`) | `{"hookSpecificOutput":{"additionalContext":"<text>","hookEventName":"PostCompact"}}` (`post-compact`) | empty |
| OpenCode, Pi, DeepSeek Harness | `{"context":"<text>"}`; the plugin/extension injects `<text>` into session context (`session.hook("context")` on OpenCode; `pi.on("context")` on Pi; `agent.inject(UserMessage)` on DeepSeek Harness) | `{"context":"<text>"}` (`post-compact`) | empty |
| Antigravity | `{"injectSteps":[{"systemMessage":{"systemMessage":"<text>"}}]}` | — (unhandled event; empty) | `{}` on handled events (`session-start`, `pre-tool`, `post-tool-use`, `stop`); empty on unhandled events |

Pre-tool raw-delete guard (`pre-tool`, P24) stdout when a raw delete (`rm`, `rmdir`, `unlink`, `git worktree remove`, `git branch -d/-D`, `gh pr close`) matches an outstanding tracked object or a deny-listed / brot-managed path:

| Harness | `[guard] mode = "warn"` | `[guard] mode = "block"` | `off` / safe / fail-open |
|---|---|---|---|
| Claude Code, Codex, Muse, Borg One | `{"hookSpecificOutput":{"additionalContext":"<text>","hookEventName":"PreToolUse"}}` *(omits `permissionDecision` so warn never auto-approves)* | `{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"<text>"}}` | empty |
| OpenCode, Pi, DeepSeek Harness | `{"context":"<text>","decision":"warn","reason":"<text>"}` | `{"decision":"deny","reason":"<text>"}` | empty |
| Antigravity | `{"decision":"allow","reason":"<text>"}` *(strict protojson; `"allow"` is a no-op, unlike `"auto_approve"`, so warn never auto-approves)* | `{"decision":"deny","reason":"<text>"}` | `{}` |

For Claude Code, Codex, Muse, OpenCode, Borg One, Pi, and DeepSeek Harness, when nothing is printed stdout is empty and a plugin must treat empty stdout as "no context / allow". For Antigravity, whose hook contract expects a JSON object on stdout, brot always prints `{}` on its handled events (`session-start`, `pre-tool`, `post-tool-use`, `stop`) when there is no context or guard decision to emit (including fail-open paths), and prints nothing on unhandled events. Guard messages sanitize control and bidirectional characters, are bounded to at most 1,024 bytes, and name matched object IDs with `brot object clean <ids>` and/or protected paths.

**Session-start context** lists only the starting session's related objects (design §7) and holds two lists: blockers that cleared since the session last saw them, and its still-open agent blockers. An object a hook registered carries `auto-detected; verify before cleanup`. Example:

```
brot: blockers on this session's related objects (details: brot blocker list --mine)
Cleared since this session last saw them (1):
- blk_1 path-absent /w/lockfile · satisfied 2026-11-12 09:00Z · on obj_1 file /w/report.txt (auto-detected; verify before cleanup)
Still-open agent blockers (1):
- blk_2 "wait for design review" · open · on obj_1 file /w/report.txt (auto-detected; verify before cleanup)
```

**Post-compaction context (P21, T4 `SL-04`)** re-injects the session's outstanding related objects (excluding `cleaned` and `gone`), blockers that cleared since the session last saw them (`last_fyi_at`), and all still-open blockers (`agent` blockers first, then `checked`). It reads stored rows only and **never** starts a background refresh (`NFR-2`). On Claude Code, `PostCompact` has no context output slot (Claude Code discards its stdout and immediately fires `SessionStart` with `source: "compact"`), so `brot hook claude-code post-compact` stamps `last_event_at` without advancing `last_fyi_at` and prints nothing, and `brot hook claude-code session-start` (`source: "compact"`) delivers the post-compaction context in a `SessionStart` envelope and advances `last_fyi_at`. On Codex, Muse, and OpenCode, `post-compact` delivers the context directly. When there are no outstanding related objects or blockers, stdout is empty while `last_event_at` (and `last_fyi_at` on the delivering event) still stamps. If rendering fails, context and `last_fyi_at` are skipped while `last_event_at` commits (`outcome = ok`, code-only line in `hook.log`). Example:

```
brot: tracked objects and blockers after compaction (details: brot object list; brot blocker list --mine)
Tracked objects (1):
- obj_1 file · blocked · /w/report.txt (auto-detected; verify before cleanup)
Cleared since this session last saw them (1):
- blk_1 path-absent /w/lockfile · satisfied 2026-11-12 09:00Z · on obj_1 file /w/report.txt (auto-detected; verify before cleanup)
Open blockers (2):
- blk_3 "wait for design review" · open · on obj_1 file /w/report.txt (auto-detected; verify before cleanup)
- blk_2 path-absent /w/still-open · open · on obj_1 file /w/report.txt (auto-detected; verify before cleanup)
```

Both texts are at most 25 lines, 5,025 characters and 4,096 bytes: at most 10 items per list (fewer when the lines or bytes would exceed the cap; the rest are counted), each line at most 200 characters (a long locator is shortened in the middle, then a long blocker text at its end; IDs, status/state and the validation label are always kept when they fit). Control characters, U+2028, U+2029 and bidirectional controls in stored text become spaces. The wording is not a stable interface; a plugin passes it through and does not parse it.

## 5. Guarantees

- **Exit status 0, always.** A malformed payload, an unknown harness or event, a missing, locked or older-schema database, an unreadable configuration and a panic all exit 0. Failures go to `$XDG_STATE_HOME/brot/hook.log`. Each line holds an error code and fixed text, plus the harness, event and outcome: never payload or command text, never a path, and never an error's own message (which can quote either). A harness or event name that is not plain `[A-Za-z0-9._-]` text is logged as `invalid`. Past 1 MiB, `hook.log` is renamed to `hook.log.1`, replacing the previous copy, so the two files hold at most about 2 MiB; concurrent hooks rotate once and lose no line.
- **A deadline of 1 s for the whole run** (above). It is the design's `session-start` and `session-end` budget; a normal run takes the 250 ms busy wait at most plus a few milliseconds.
- **Nothing on stderr.**
- **Nothing on stdout** except §4.
- **No prompt, no terminal input.**
- **No database creation or migration.** With no database, or one whose schema is behind, the event is logged and not recorded; the next ordinary `brot` command migrates.
- **Time budgets** (design §10.1): `pre-tool` and `post-tool-use` p95 under 100 ms (`pre-tool` performs zero external process spawns when `[guard] mode = "off"` or no destructive verb is present, and zero network calls `NFR-2`); `session-end` and `session-start` under 1 s. Measured p95 on macOS arm64, debug build: 33.4 ms for the slowest `post-tool-use` case, 6.3 ms / 7.5 ms / 18.5 ms for `pre-tool` (`ls` / `rm -rf` tracked / `git branch -D` tracked under `guard = block`), 5.7 ms for `session-end`, 8.0 ms for `session-start` (that figure with a parent process that is not a harness, an empty context and no refresh spawn). A harness timeout of 1 s or more does not cut a normal run; a hook the harness kills loses that one event.
- **No harness configuration written,** and no file created, removed or changed in another tool's data directory.
- **A background process at session start, only when configured.** When `session-start` is in `evaluate.triggers` (the default is `["on-demand", "session-start"]`) and the session's objects have a checked blocker, a non-compaction session-start hook (`source != "compact"`) starts `brot blocker evaluate --session ses_<n> --trigger session-start` and returns without waiting. (`SessionStart` with `source: "compact"` never reads `evaluate.triggers` and never starts a refresh, `NFR-2`.) That child may call `gh` (pull-request blockers; NFR-2). It runs in its own process group, in `/`, with stdin, stdout and stderr not connected to any terminal or to the harness (it keeps the harness's controlling terminal and session: brot cannot call `setsid` without `unsafe`), and at most one runs per session at a time. At 120 s it stops the `gh` call in flight and starts no further check, records the results it already has, logs how many were left, and exits 0; the next refresh checks the never-checked and oldest-checked blockers first. It exits by 125 s at the latest. It inherits any other file descriptor the harness left open without close-on-exec (brot cannot close those without `unsafe`), so a harness that waits for end-of-file on such a descriptor waits for the child, up to 125 s. Removing `session-start` from `evaluate.triggers` (user or system configuration; a project file may not change it) turns it off.

## 6. What is documented but not captured

These parts of the contract come from harness documentation or are inferred from neighbouring captures, not from a captured payload (P04-TS01, `docs/research/p04-hook-payloads.md`). They are what a capture should check first.

- **Codex:** `apply_patch` (§2, Codex).
- **The output envelopes.** Claude Code's `SessionStart` (`additionalContext` supported) and `PostCompact` (no decision control; stdout discarded) are verified against the live Claude Code hooks documentation (`code.claude.com/docs/en/hooks.md`, Claude Code 2.1.352, checked 2026-12-17). Codex and Muse `PostCompact` acceptance of `additionalContext` has not yet been verified in a live capture (Codex's hooks docs do not confirm context injection on `PostCompact`). On OpenCode v2.5.1, `session.hook("context")` (`e.system` elements of `{ type: "text", text }`) and `tool.execute.before` throwing `new Error(reason)` (`session.tool.failed` with `executed: false`) are verified live (`docs/research/opencode.md`), and the Pi `{"context": …}` / `{"decision": …}` envelopes are verified end-to-end on live Pi 1.10.0 (`docs/research/pi.md`).
- **OpenCode:** `session-deleted` (`session.deleted.json`), `session.execution.interrupted` (`reason: "user"`, confirming `data.sessionID` + `data.reason`), `session.compaction.ended` (`post-compact`), and `tool.execute.before` (`pre-tool`) are captured live on `opencode v2.5.1`. On `SIGTERM` mid-execution in `opencode run --standalone` (`v2.5.1`), OpenCode sets `session_v2.time_suspended` and delivers `location.shutdown` rather than `session.execution.interrupted` with `data.reason: "shutdown"`, so the `"shutdown"` reason value itself remains uncaptured.
- **DeepSeek Harness (`dsh`):** All fixtures under `tests/fixtures/hooks/deepseek-harness/` are source-verified against `deepseek-ai/deepseek-harness` commit `9e7a0955` (`@deepseek-ai/dsh@0.3.0-rc.4`) rather than captured from a live `dsh` run (see "Source-Verified vs. Unverified / Pending Capture" in [`docs/research/deepseek-harness.md`](research/deepseek-harness.md#source-verified-vs-unverified--pending-capture) for what a live capture should check first, including `agent.inject(...)` behavior on `agent/created` and `compaction/end`, `DSH_SESSION_ID` in persistent PTY shells, and `session.v4.jsonl.zstd` mtime updates).

## 7. Plugin-version discovery

brot stores the plugin's version with every event (`hook_events.plugin_version`), best-effort:

1. The first non-empty of `MUSE_PLUGIN_ROOT`, `CLAUDE_PLUGIN_ROOT`, `PLUGIN_ROOT` in the hook's environment, in that order, that yields a version.
2. Under that directory, the first of `.claude-plugin/plugin.json`, `.muse-plugin/plugin.json`, `.codex-plugin/plugin.json`, `.antigravity-plugin/plugin.json`, `plugin.json`, `package.json` that is readable JSON with a non-empty string `version` (the first 64 KiB are read; at most 64 bytes are kept).
3. Otherwise none.

Claude Code and Muse export these variables to plugin hooks; Codex documents `PLUGIN_ROOT` and `CLAUDE_PLUGIN_ROOT`; Antigravity exports `PLUGIN_ROOT` to plugin command hooks. OpenCode, Pi, and DeepSeek Harness export none, so the T4 OpenCode plugin (`plugins/brot/opencode/brot.js`), Pi extension (`plugins/brot/pi/brot.ts`), and DeepSeek Harness plugin (`plugins/brot/deepseek-harness/brot.mjs`) set `PLUGIN_ROOT` to their resolved package directory (following symlinks via `realpathSync`), where `brot` reads `version` from `package.json`.

## 8. How `brot doctor` detects the declaration

`brot doctor` reports, per harness, whether a brot hook is declared, whether the harness will run it, and the last event seen (design §8.3, §10.5). It reads harness files read-only and runs no harness. A declaration counts only if it matches this rule, so declare the hooks in this form:

- **Claude Code, Codex, Muse settings hooks, Antigravity `hooks.json`, and Borg One `config.toml`:** a `command` string in which `brot` is at a command position. The string is read as shell: quoting, comments, operators, redirections and heredocs are understood, so a redirection's target (`echo hi >& brot …`) and a heredoc's body are not commands. A command position is the first word of a simple command (the start, or after `;`, `&&`, `||`, `|`, `&` or a newline, and inside a `( … )` subshell), after any unquoted shell keyword `if`, `then`, `else`, `elif`, `while`, `until`, `do`, `{` or `!`, any `NAME=value` prefix, and any of the wrappers `command`, `env`, `exec`, `nohup`, `time` with only these options: `command -p`, `env -i` / `-` / `--ignore-environment` (then more `NAME=value` words), `exec -c` / `-l` / `-cl` / `-lc`, `time -p`, and `--` after any of them. The word's last path component must be exactly `brot` (`brot`, `/opt/homebrew/bin/brot`), followed by the words `hook` and the exact harness name; the next word is the event. `brot hook claude-code session-start`, `cd /x && brot hook claude-code session-start`, `if command -v brot >/dev/null; then brot hook claude-code session-start; fi`, `{ brot hook claude-code x; }`, `env -i brot hook claude-code x` and `time -p brot hook claude-code x` match.
- **Muse plugin hooks and `command` arrays:** an argument vector whose program is `brot`, or a wrapper (with the options above) followed by `brot`, then `hook` and the harness, for example `["brot", "hook", "muse", "session-start"]`.
- **OpenCode, Pi, and DeepSeek Harness:** JS/TS plugin/extension files (`.js`, `.mjs`, `.cjs`, `.ts`, `.mts` or `.cts`) and package directories — for OpenCode under `<config>/plugins/`, `~/.opencode/plugins/` (when `OPENCODE_CONFIG_DIR` is unset), workspace `<cwd>/.opencode/plugins/`, and `"plugins"` entries in `opencode.json` / `opencode.jsonc` (local files/directories, `file://` URIs, tuple `[spec, options]`, `{package}` objects, and cached npm/git packages under `$XDG_CACHE_HOME/opencode/npm/`); for Pi under `<agent_dir>/extensions/`, referenced by `settings.json` (`extensions` / local, `npm:`, or `git:` `packages`), or under project `<cwd>/.pi/`; for DeepSeek Harness, files referenced by a Cordis patch entry (`insert[].name`) in `$DSH_HOME/cordis.patch.yml`, `$DSH_HOME/profiles/<name>/cordis.patch.yml`, or an out-of-tree bundle patch listed in `$DSH_HOME/profiles/<name>/package.json` (`dsh.profile.bundles` → `dsh.bundle.patch`). Each entry file is read as code with comments removed, and declares the hook when it runs brot in one of these forms (using `"opencode"`, `"pi"`, or `"deepseek-harness"` respectively):
  - a string literal that is itself such a shell command: `` $`brot hook opencode tool-after` ``, `"brot hook pi " + event`, `"brot hook deepseek-harness " + event`;
  - an array literal starting `"brot", "hook", "<harness>"`: `Bun.spawn(["brot", "hook", "opencode", event])`;
  - a call whose first argument is `"brot"` and whose second is an array starting `"hook", "<harness>"`: `spawn("brot", ["hook", "pi", event])`, `spawn("brot", ["hook", "deepseek-harness", event])`.

  None of these counts inside the arguments of a logging call: a call whose name's last `.` part is `log`, `info`, `warn`, `error`, `debug` or `trace` (`console.log(…)`, `client.app.log({ body: { message: … } })`, `logger.info(…)`), at any depth of object, array or grouping brackets, unless a nearer call or a function body (`) {`, `=> {`) encloses it (`console.log(spawn("brot", […]))` and `logger.debug(() => { $`brot hook opencode x` })` still count). The rule applies to plain string and untagged template literals only: a tagged template (`` $`…` ``, any `` tag`…` ``) runs its text, so `console.log(await $`brot hook opencode tool-after`)` counts. A template right after `)` or `]` (`` $.cwd(dir)`…` ``) may or may not be tagged; inside a logging call it gives unknown when it names brot. Known limit: an arrow function's expression body inside a logging call (`log(() => "brot hook opencode x")`) is treated as logged. A mention in a comment, or `"brot"`, `"hook"` and `"opencode"` as separate arguments or statements, does not count. A file with an unclosed string, comment or regular expression is reported as unknown. An uncached package specifier in `opencode.json[c]` that names `brot` reports `unknown` (without quoting the specifier) until OpenCode caches the package; a negative entry (`"-brot"`, `"-brot-opencode"`, `"-*"`) marks matching plugins `not-trusted`.

**Unknown, not "not declared".** When a hook command, a `command` array element or an OpenCode/Pi string literal outside a logging call names `brot` as a word (a run of letters, digits, `_`, `-` and `.` that is exactly `brot`) and the rule above does not match, `doctor` reports the harness as `unknown` with the reason "a brot command is present but not in a form brot can check", unless a declaration is found elsewhere. Examples: `sudo brot hook …`, `sh -c 'brot hook …'`, `env -u X brot hook …`, `command -v brot`, a heredoc body or redirection target naming brot, and `const BIN = "brot"; spawn(BIN, ["hook", "opencode", e])`. Declare the hook in one of the matching forms to get a definite answer. A string that is only logged counts for nothing.

**Known limits of the rule.** The rule reads text; it does not run or fully parse it. These read as `declared` although brot may never run: a shell function named `brot` defined in the same command (`brot() { :; }; brot hook claude-code x`), a `then` that follows a command other than `if` (`true; then brot hook claude-code x`), and an OpenCode/Pi string outside a logging call that is never run (`throw new Error("brot hook opencode failed")`). These read as `unknown` although brot does run: `$(brot hook …)`, `` `brot hook …` `` (backticks), and a `case` arm (`case $e in x) brot hook claude-code x;; esac`). An OpenCode plugin or Pi extension that never spells `"brot"` as a string literal (it builds the name, or reads it from a variable or file) reads as `not-declared`.

Where brot looks:

| Harness | Declaration | Consent |
|---|---|---|
| Claude Code | `settings.json` `hooks`; each plugin's `hooks/hooks.json` from `plugins/installed_plugins.json` | `settings.json` `enabledPlugins.<name>@<marketplace>` |
| Codex | `hooks.json`; `config.toml` `[hooks]`; for each plugin enabled in `config.toml` `[plugins."<plugin>@<marketplace>"]`, the hook files its cached manifest names (`plugins/cache/<marketplace>/<plugin>/<version>/.codex-plugin/plugin.json` `hooks`, else `hooks/hooks.json`) | `config.toml` `[hooks.state.*]` (brot cannot verify the hash, so it reports trust unknown when any is recorded; a plugin with none recorded for its hook files is not trusted, and a disabled plugin is not trusted) |
| Muse | `settings.json` `hooks`; each plugin's `.muse-plugin/plugin.json` from `plugins/installed.json` | `settings.json` `runtime_capabilities."plugin:<id>:hook:<hook-id>"` |
| OpenCode | `<config>/plugins/` (files + package subdirs), `~/.opencode/plugins/` (when `OPENCODE_CONFIG_DIR` unset), `opencode.json` / `opencode.jsonc` `"plugins"` (local paths + cached packages under `$XDG_CACHE_HOME/opencode/npm/`), and workspace `opencode.json[c]` / `.opencode/` | none for enabled plugins (`not-applicable`); plugins disabled via `"-<pattern>"` in `opencode.json[c]` report `not-trusted`; unreadable/malformed `opencode.json[c]` leaves trust `unknown` |
| Antigravity | global `~/.gemini/config/hooks.json`; installed plugins `~/.gemini/config/plugins/*/hooks.json`; workspace `<cwd>/.agents/hooks.json` and `<cwd>/.agents/plugins/*/hooks.json` | none for enabled declarations; disabled hook groups (`"enabled": false`), plugins disabled in `~/.gemini/config/config.json` (`plugins.<dir>.enabled: false`), and plugins shipping `"disabled": true` in `.antigravity-plugin/plugin.json` or `plugin.json` (unless overridden in `config.json`) report `not-trusted` |
| Borg One | global `~/.borg1/config.toml` (`[[hooks.<Event>]]`); project `<repo>/.borg1/config.toml` | none for global `~/.borg1/config.toml`; project `<repo>/.borg1/config.toml` checks `~/.borg1/trust.toml` `[projects]` keyed by canonical repository root (`true` → `trusted`, `false` or absent → `not-trusted`); any matched brot hook omitting `format = "claude"` (or setting `format = "simple"`) reports trust `unknown` |
| Pi | global `$PI_CODING_AGENT_DIR` (default `~/.pi/agent`) `extensions/` (`*.{ts,js}`, `*/index.{ts,js}`, `*/package.json` `pi.extensions`), `settings.json` (`extensions`, local/`npm:`/`git:` `packages`); project `<cwd>/.pi/` (`extensions/`, `settings.json`) | none for enabled global extensions (`not-applicable`); disabled extensions/packages (`-path`, `!glob`, or `extensions: []`) report `not-trusted`; project extensions under `<cwd>/.pi/` check nearest-ancestor trust in `<agent_dir>/trust.json` and global `defaultProjectTrust` (`"always"` → `trusted`, `"never"` / unrecorded `"ask"` → `not-trusted`) |
| DeepSeek Harness | `$DSH_HOME/cordis.patch.yml`, `$DSH_HOME/profiles/*/cordis.patch.yml`, and non-builtin bundle patches (`profiles/*/package.json` `dsh.profile.bundles` → `node_modules/<bundle>/package.json` `dsh.bundle.patch`), resolving inserted local JS/TS files (`./`, `../`, absolute, `file://`, or package entry) | none for enabled declarations; `disabled: true` (including home-level overrides in `$DSH_HOME/cordis.patch.yml`) reports `not-trusted`, and dynamic `!!js` `disabled` expressions report `unknown` |

The directories follow each harness's variables: `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `XDG_CONFIG_HOME` and `XDG_DATA_HOME` (Muse), `OPENCODE_CONFIG_DIR` and `XDG_CACHE_HOME` (OpenCode, plus `~/.opencode/plugins/` when `OPENCODE_CONFIG_DIR` is unset and workspace `opencode.json[c]` / `.opencode/`), `PI_CODING_AGENT_DIR` (Pi, plus `<cwd>/.pi/`), and `DSH_HOME` (DeepSeek Harness, defaulting to `~/.dsh`), each defaulting under `HOME`; Antigravity global configuration lives under `~/.gemini/config` (plus the current workspace's `.agents/`), and Borg One configuration lives under `~/.borg1` (plus `<repo>/.borg1/config.toml`). A plugin's `installPath` (Claude Code) or `cache_path` (Muse) is followed wherever it points, so a locally developed plugin outside the harness directory is found. A Codex plugin is read from Codex's own cache, and a manifest `hooks` path that is not `./`-prefixed or leaves the plugin root is not read; OpenCode `package.json` `exports`/`main` paths and Pi `package.json` `pi.extensions` paths that escape the package root are likewise rejected. There brot reads only `hooks/hooks.json`, `.muse-plugin/plugin.json`, the Codex manifest and the hook files it names, OpenCode `opencode.json[c]` / plugin manifests / entry files, Antigravity's `hooks.json` / `.antigravity-plugin/plugin.json` / `plugin.json` / `config.json`, Borg One's `config.toml` / `trust.toml`, Pi's extension files / `package.json` / `settings.json` / `trust.json`, or DeepSeek Harness's `cordis.patch.yml` / profile `package.json` / referenced local JS/TS plugin files, only a regular file, at most 1 MiB, and never prints its content. In Claude Code, `disableAllHooks: true` in `settings.json` is reported, because no hook runs then. brot never writes any of these files (FR-HOOK-17); `doctor` says what to do instead.

## 9. Versioned `"v": 2` structured hook envelope, SQLite instance lineage, and asset generation

Starting with capability `hook-v2` (schema v16, ADR-0001 §3.2 `#6` and `#9`), `brot hook <harness> <event>` accepts a versioned structured stdin JSON envelope alongside legacy `v1` payloads:

```json
{
  "v": 2,
  "session": "<harness-session-id>",
  "instance_id": "<opaque-plugin-instance-id>",
  "call_id": "<tool-call-id>",
  "cwd": "/abs/workspace/path",
  "pid": 12345,
  "event": "<event-name>",
  "evidence": { },
  "harness_fields": { }
}
```

- **Version dispatch & `v1` fallback:** When `"v"` is absent, `null`, or `1`, `brot hook` dispatches to the harness's legacy `v1` adapter unchanged. When `"v"` is `2`, `brot` parses the structured envelope (`v`, `session`, `instance_id`, `call_id`, `cwd`, `pid`, `event`, `evidence`, `harness_fields`). Any other `"v"` value is rejected fail-open (`outcome = error`, exit `0`, code-only `hook.log` line).
- **Deterministic `v2` `delivery_key` fingerprint (`H1`):** For committed non-pending `ToolUsed` `"v": 2` events with a usable `call_id`, `brot` hashes the normalized `ToolUse` together with explicit canonicalized pre-normalization inputs (`v`, `event`, `call_id`, `evidence`, and `harness_fields`) under a dedicated domain separator (`brot-delivery-envelope-v2`), storing only the 16-hex FNV-1a digest inside `[harness, acting_session, bounded_event, call_id, fingerprint]` with zero raw paths, commands, or contents.
- **SQLite-backed multi-instance & `/clear` lineage (`sessions.instance_id`):**
  - `instance_id` is persisted on `sessions.instance_id` and queried via the partial index `sessions_instance_cwd(harness, instance_id, start_cwd, liveness) WHERE instance_id IS NOT NULL`.
  - Duplicate `startup` events from a different `instance_id` for an already-active session are ignored (`duplicate-instance-start`) without stealing ownership or re-emitting FYI, unless the previously recorded `harness_pid` is verified gone or reused (allowing clean restart takeover after a crash). For no-PID harnesses (such as OpenCode or Node-hosted Pi, which recover on `source = "resume"` or their first tool call), only tool-execution events (`tool-after`, `post-tool-use`, `post-tool-use-failure`, `pre-tool`) transfer `instance_id`; broadcast stream events (`execution-ended`, `post-compact`, `subagent-start`) never steal an active owner.
  - Non-synthetic `SessionStart` events with `instance_id` and no explicit `cleared_from` infer `continues` (`link_source = "inferred"`, `rule = "same-instance-clear"`) and end the replaced session with `reason = "clear"` ONLY when **exactly one** other active non-subagent root session owned by `(harness, instance_id)` in the same `start_cwd` exists and was not already continued (counting all active roots before checking prior continuation links so reopened predecessors remain ambiguous).
  - `location-shutdown` (or `session-end`) with `instance_id`, no `session`, and an explicit `evidence.scope` (`"directory"` with an absolute `cwd`, or `"instance"`) atomically ends all matching active sessions owned by `(harness, instance_id)`. `session-deleted` always requires `session` and never widens to an instance shutdown; missing `evidence.scope` or missing/relative `cwd` on a directory shutdown fails closed (`BROT201`).
- **Single-source one-way asset generator & deterministic capability negotiation:**
  - `brot --version -o json` and `brot skill compat -o json` advertise append-only contract capability tokens (`guide-v1`, `hook-v1`, `hook-v2`), replacing hard `<0.12.0` / `<0.13.0` semver upper-cap ranges in `compat.toml`.
  - `brot skill generate [--target plugin|cli|adapter-templates] [--group ...] [--harness ...] [--out <dir>] [--check]` emits canonical `SKILL.md` stubs, capability-based `compat.toml`, declarative hook JSON/TOML (`hooks/hooks.json`, `hooks/codex-hooks.json`, `hooks/antigravity-hooks.json`, `hooks.json`, `hooks/borg1-hooks.toml`, and `hooks/muse-hooks.json` as the canonical `capabilities.hooks` fragment for `.muse-plugin/plugin.json`), OpenCode plugin JS, and `"v": 2` adapter starter templates from one single source of truth.


