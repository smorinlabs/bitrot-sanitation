# `brot hook`: the contract for harness plugins

This document is for the separate plugin and skill repository (T4, `smorinlabs/bitrot-sanitation-skill`). It states what a plugin declares in each harness, what it passes to `brot`, and what `brot` gives back. brot owns this contract; T4 implements it. Every statement here follows the code in `crates/core/src/hook/`, `crates/core/src/service/hook.rs`, `crates/core/src/service/fyi.rs`, `src/hook.rs` and `src/refresh.rs`, and design §10. Where this document and design §10 disagree, the design is wrong and is fixed.

brot never writes harness configuration (FR-HOOK-17). It installs no hook, no plugin and no manifest. The declarations below are T4's to ship.

## 1. One command per event

Each hook runs one process:

```
brot hook <harness> <event>
```

- `hook` must be the first argument. `<harness>` is `claude-code`, `codex`, `muse`, `opencode`, `antigravity` or `borg1`.
- The payload is JSON on stdin, at most 1 MiB (1,048,576 bytes). For an event brot handles, a longer payload is drained and recorded as an `error`. For an event name brot does not handle, stdin is read to end-of-file and discarded without being kept or parsed, so the harness never gets a broken pipe, and the event is recorded as `ignored`. For an unknown harness stdin is drained the same way and nothing is recorded. stdin that is a terminal is not read.
- **The plugin must close stdin after writing the payload.** brot reads stdin to end-of-file. If the pipe stays open, the hook waits until its deadline: **1 s** for the whole run, after which it writes one line to `hook.log` (naming the harness, the event, and what it was doing: reading stdin, waiting for the database, running the dispatcher, or writing stdout) and exits 0 having recorded nothing, so the event is lost and the harness waited about a second. The same deadline applies if the harness stops reading stdout: the hook then exits within about 100 ms more, and its stdout line may be cut off; the log line says so. Claude Code, Codex, Muse, Antigravity and Borg One close stdin themselves; the OpenCode plugin must end the stream it writes.
- Session and subagent IDs must be at most 256 bytes with no control character; otherwise the event is recorded as `error`. A directory (`cwd`, `repo_root`, `transcript_path`, `transcriptPath`, `log_path`, a tool's working directory, OpenCode's `directory`, Antigravity's `workspacePaths`) is used only when absolute; a relative one is treated as absent.
- Claude Code, Muse and Borg One payloads carry `hook_event_name`; Antigravity payloads may carry camelCase `hookEventName`. When present and it does not name the event on the command line (`PostToolUse` for `post-tool-use`; `PreToolUse` for `pre-tool`), the event is recorded as `error`. For Codex the name is compared ignoring case and separators (the capture sent exact names; the lenient rule predates it and is kept) (`session_start` and `SESSION-START` both match `session-start`, and both `PreToolUse` and `pre-tool` match `pre-tool`), and a mismatch is recorded as `ignored`, not `error`.
- The process's working directory does not matter. brot takes the session's directory from the payload, and uses it to find a project configuration file. The background refresh child (§5) runs in `/`, so it reads no project configuration from either.
- An event name brot does not handle is accepted, recorded as `ignored`, prints nothing, and writes no `hook.log` line (it is logged only at `debug`). A plugin may therefore declare an event, such as `user-prompt-submit`, before brot handles it (design §15, C-1). `pre-tool` is handled across all six harnesses, defaulting to pass-through (`[guard] mode = "off"`).

## 2. Events to declare, per harness

### Claude Code

Declare in the plugin's `hooks/hooks.json` (the settings `hooks` shape: `{"hooks": {"<Event>": [{"matcher": "", "hooks": [{"type": "command", "command": "…"}]}]}}`). The payload is Claude Code's own hook input, passed unchanged on stdin.

| Claude Code event | Command | What brot does |
|---|---|---|
| `SessionStart` | `brot hook claude-code session-start` | Creates or reopens the session; records the source, directory, transcript path and harness PID; links `/clear` continuations; prints the session-start context (§4) |
| `SessionEnd` | `brot hook claude-code session-end` | Marks an already-known session ended, with the reason; a `SessionEnd` for a session `brot` has never seen (such as Claude Code's `--resume`/`--fork-session` unstarted end) is recorded as `ignored` (`unstarted-session`) without creating a session row |
| `PreToolUse` | `brot hook claude-code pre-tool` | Optional raw-delete guard (P24, `[guard] mode`): pass-through (`ignored`) when `off` (default); warns or blocks (`§4`) when `Bash` runs a raw delete targeting a tracked object or deny-listed path |
| `PostToolUse` | `brot hook claude-code post-tool-use` | Registers worktrees, branches, PRs and new files the tool created (`Bash`, `Write`) |
| `PostToolUseFailure` | `brot hook claude-code post-tool-use-failure` | Records the event; a failed command registers nothing |
| `SubagentStart` | `brot hook claude-code subagent-start` | Links parent `spawned` child |
| `SubagentStop` | `brot hook claude-code subagent-stop` | The same link; marks the child ended |
| `PostCompact` | `brot hook claude-code post-compact` | Stamps `last_event_at` and `last_fyi_at`, and prints the bounded post-compaction context (§4; never starts a background refresh) |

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
- **Compaction** sends `PreCompact` and `PostCompact` (`trigger: "auto"`), then `SessionStart` with `source: "compact"` and the same session ID. `PostCompact` emits bounded post-compaction context (§4) and stamps `last_fyi_at` without starting a background refresh. **Resume** (`codex exec resume`) sends `SessionStart` with `source: "resume"` and the same session ID. **Fork** (`codex exec fork`) sends `SessionStart` with `source: "fork"`, a new session ID, and no parent field, so no fork link is recorded.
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
| `session.hook("fork")` | `brot hook opencode session-forked` | the hook input `{sessionID}` (the new session), plus optional `forkedFrom` |
| a `session.execution.*` event other than `started` | `brot hook opencode execution-ended` | the event |
| the `session.deleted` event | `brot hook opencode session-deleted` | the event (`data.sessionID`) |
| `tool.execute.before` | `brot hook opencode pre-tool` | the hook input (`sessionID`, `tool`, `input`), plus optional `directory`; prints guard decision JSON (`§4`) when `[guard] mode` is `warn` or `block` |
| `tool.execute.after` | `brot hook opencode tool-after` | the hook input (`sessionID`, `tool`, `input`, `result`), plus optional `directory` |
| compaction event or hook (optional, P21) | `brot hook opencode post-compact` | the event (`data.sessionID`) or hook input (`sessionID`); prints `{"context": …}` (§4) when there are tracked objects or blockers |

Optional fields the plugin adds at the top level:

- **`clearedFrom`** on a root `session-created` (P18): the session that `/clear` replaced. brot then records the start as `clear` and links the new session `continues` that one (`link_source = hook`, `rule = payload.clearedFrom`). OpenCode itself names no old session on `/clear`.

- **`forkedFrom`** on `session-forked`: the parent session's ID. OpenCode's fork hook gives only the new session's ID. **Send it when you can**, for example from OpenCode's own session API. brot then records `forked_from` with `link_source = hook`. Without it, brot reads `session_v2.fork_session_id` from OpenCode's database, but only when that read cannot write a file: never while OpenCode holds `-wal`/`-shm` side files beside the database. OpenCode keeps them while it runs, so **without `forkedFrom` the fork link is normally missing while OpenCode runs**.
- **`directory`** on `tool-after`: the plugin's `ctx.location.directory`. A relative `write` path is joined to it; without it the path stays relative and registers nothing. (OpenCode does not say whether a `write` created a file, so file writes register nothing today in any case; `shell` commands register normally.)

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
| `SessionStart` | `brot hook antigravity session-start` | Creates or reopens the session (`conversationId`, `cwd` or first absolute entry in `workspacePaths`, `transcriptPath`); prints the session-start context (§4) or `{}` |
| `PreToolUse` | `brot hook antigravity pre-tool` | Optional raw-delete guard (P24, `[guard] mode`): checks `run_command` (`args.CommandLine`, `args.Cwd`) against tracked objects and the deny list; prints `{}` when `off`/safe/fail-open, `{"decision":"allow","reason":…}` in `warn` mode, or `{"decision":"deny","reason":…}` in `block` mode (§4) |
| `PostToolUse` | `brot hook antigravity post-tool-use` | Registers worktrees, branches, and newly created files (`run_command`, `write_file`, `write_to_file`); ignores failed calls (`error` non-empty) and other tools; prints `{}` |
| `Stop` | `brot hook antigravity stop` | Stamps `last_event_at` (`ExecutionEnded`) without closing the session; prints `{}` to allow the stop |

Details and limits verified against Antigravity 1.5.16 and the Antigravity hook specification:

- **CamelCase common fields.** brot reads `conversationId` as the session ID, `transcriptPath` (when absolute) as the transcript path, `cwd` (when absolute) as the session directory falling back to the first absolute path in `workspacePaths`, and optional `hookEventName` (verified to match the CLI event name).
- **Tools read by `PostToolUse`.** `toolCall` carries `name` and `args`; a non-empty top-level `error` string marks the tool call as failed and registers nothing.
  - `run_command`: `args.CommandLine` is passed to brot's shell command recognizer, with working directory from `args.Cwd` (if present and absolute; a relative `args.Cwd` stays unknown rather than falling back to the session directory) or, when `args.Cwd` is absent, the session directory. Antigravity's `PostToolUse` payload carries no tool stdout/output, so commands that only expose their locator in stdout (such as `gh pr create`) cannot be auto-detected from hooks.
  - `write_file` (Antigravity CLI tool): `args.Path` (absolute, or joined to the session directory when relative). `write_file` fails if the target exists unless `args.Overwrite` or `args.Append` is `true`, so a successful call with neither flag set registers a newly created file (`FileChange::Created`), while `Overwrite: true` or `Append: true` maps to `FileChange::Unknown` and registers nothing (no guessing).
  - `write_to_file` (Antigravity App / IDE tool): `args.TargetFile` (absolute, or joined to the session directory when relative). A successful call with `args.Overwrite` absent or `false` registers a newly created file (`FileChange::Created`); `Overwrite: true` maps to `FileChange::Unknown` and registers nothing.
  - Other tools (`read_file`, `view_file`, `edit_file`, `replace_file_content`, `multi_replace_file_content`, etc.) are recorded as `ignored` (`untracked-tool`). A `PostToolUse` matcher of `run_command|write_file|write_to_file` saves one process per other tool call; `""` or `"*"` is also correct.
- **`Stop` is turn-end, not session-end.** Antigravity's `Stop` hook fires whenever an execution loop/turn terminates (`terminationReason`, `fullyIdle`), not when a conversation is permanently closed. brot therefore maps `Stop` to `ExecutionEnded` (stamping `last_event_at` while keeping the session `active`), never `SessionEnd`, so active conversations are not falsely marked ended between turns. Sessions transition to `presumed-dead` via transcript staleness (`transcriptPath` mtime).
- **No harness PID and no subagent hook event.** Antigravity does not currently expose a `SessionEnd` or `SubagentStart`/`SubagentStop` hook event, and its process tree is not verified, so `harness_pid` stays empty.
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

## 3. Environment variables

Inside `brot hook`, the payload's session ID is authoritative, and the session variables of the environment (`CLAUDE_CODE_SESSION_ID`, `CODEX_THREAD_ID`, `OPENCODE_SESSION_ID`, `ANTIGRAVITY_CONVERSATION_ID`, `BORG1_SESSION_ID`, `BROT_SESSION`) are ignored, with one exception.

| Variable | Read by `brot hook` | Why |
|---|---|---|
| `MUSE_SESSION_ID` | yes, Muse only | The root Muse session. Inside a subagent it is the only source of the parent; without it a Muse subagent event is ignored, and a tool event in a subagent is attributed to the child alone |
| `MUSE_PLUGIN_ROOT`, `CLAUDE_PLUGIN_ROOT`, `PLUGIN_ROOT` | yes | Plugin-version discovery (§7) |
| `OPENCODE_DB`, else `$XDG_DATA_HOME/opencode/opencode.db` | yes, OpenCode `session-forked` without `forkedFrom` | The fork-record read (§2, OpenCode) |
| `BROT_DB`, `XDG_DATA_HOME` | yes | The database (`$XDG_DATA_HOME/brot/brot.db`) |
| `XDG_STATE_HOME` | yes | `hook.log` and the refresh locks (`$XDG_STATE_HOME/brot/`) |
| `XDG_CONFIG_HOME`, `XDG_CONFIG_DIRS`, `BROT_CONFIG` | yes | Configuration (`[guard]`, `[recognize]`, `evaluate.triggers`, `[deny]`) |
| `BROT_LOG_LEVEL` | yes | The `hook.log` level (default `warn`) |

In the agent's shell (not in the hook), `CLAUDE_CODE_SESSION_ID`, `CODEX_THREAD_ID`, `MUSE_SESSION_ID`, `OPENCODE_SESSION_ID`, `ANTIGRAVITY_CONVERSATION_ID`, `BORG1_SESSION_ID` and `BROT_SESSION` attribute explicit `brot` calls (design §10.2). Inside a Muse subagent's shell `MUSE_SESSION_ID` is still the root session, so explicit calls there attribute to the root.

## 4. What brot prints, and when

Only **session start**, **post-compaction** (`post-compact`, P21, or `session-start` with `source == "compact"` on Borg One), or the **pre-tool raw-delete guard** (`pre-tool`, P24, when `[guard] mode` is `warn` or `block`) can print non-empty output, and only when there is something to say. Every other event carries no output (except Antigravity's `{}` acknowledgement on handled events).

- The **session-start** events are `session-start` (Claude Code, Codex, Muse, Antigravity, Borg One), and for OpenCode a root `session-created` (no `parentID`; the plugin sends it itself, §2) and `session-forked`. A child's `session-created` (OpenCode) or `is_subagent: true` `session-start` (Borg One) prints nothing.
- The **post-compaction** event is `post-compact` (Claude Code, Codex, Muse, OpenCode), and on Borg One `session-start` with `source == "compact"` (which emits post-compaction context inside the `SessionStart` envelope without starting a background refresh). Antigravity has no `post-compact` event.
- The **pre-tool guard** event is `pre-tool` (Claude Code, Codex, Muse, OpenCode, Antigravity, Borg One). It prints nothing (or `{}` on Antigravity) when `[guard] mode = "off"` (the default), when the tool is not a shell command, when no raw-delete verb targets a tracked object or deny-listed path, or on any config/database fail-open path.

When brot prints, stdout is exactly one line of JSON followed by a newline:

| Harness | stdout with session-start context | stdout with post-compaction context | stdout with no context / other handled events |
|---|---|---|---|
| Claude Code, Codex, Muse | `{"hookSpecificOutput":{"additionalContext":"<text>","hookEventName":"SessionStart"}}` | `{"hookSpecificOutput":{"additionalContext":"<text>","hookEventName":"PostCompact"}}` (`post-compact`) | empty |
| Borg One | `{"hookSpecificOutput":{"additionalContext":"<text>","hookEventName":"SessionStart"}}` | `{"hookSpecificOutput":{"additionalContext":"<text>","hookEventName":"SessionStart"}}` (`session-start` with `source == "compact"`) | empty |
| OpenCode | `{"context":"<text>"}`; the plugin passes `<text>` to OpenCode's session context (`session.hook("context")`) | `{"context":"<text>"}` (`post-compact`) | empty |
| Antigravity | `{"injectSteps":[{"systemMessage":{"systemMessage":"<text>"}}]}` | — (unhandled event; empty) | `{}` on handled events (`session-start`, `pre-tool`, `post-tool-use`, `stop`); empty on unhandled events |

Pre-tool raw-delete guard (`pre-tool`, P24) stdout when a raw delete (`rm`, `rmdir`, `unlink`, `git worktree remove`, `git branch -d/-D`, `gh pr close`) matches an outstanding tracked object or a deny-listed / brot-managed path:

| Harness | `[guard] mode = "warn"` | `[guard] mode = "block"` | `off` / safe / fail-open |
|---|---|---|---|
| Claude Code, Codex, Muse, Borg One | `{"hookSpecificOutput":{"additionalContext":"<text>","hookEventName":"PreToolUse"}}` *(omits `permissionDecision` so warn never auto-approves)* | `{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"<text>"}}` | empty |
| OpenCode | `{"context":"<text>","decision":"warn","reason":"<text>"}` | `{"decision":"deny","reason":"<text>"}` | empty |
| Antigravity | `{"decision":"allow","reason":"<text>"}` *(strict protojson; no unknown keys)* | `{"decision":"deny","reason":"<text>"}` | `{}` |

For Claude Code, Codex, Muse, OpenCode, and Borg One, when nothing is printed stdout is empty and a plugin must treat empty stdout as "no context / allow". For Antigravity, whose hook contract expects a JSON object on stdout, brot always prints `{}` on its handled events (`session-start`, `pre-tool`, `post-tool-use`, `stop`) when there is no context or guard decision to emit (including fail-open paths), and prints nothing on unhandled events. Guard messages sanitize control and bidirectional characters, are bounded to at most 1,024 bytes, and name matched object IDs with `brot object clean <ids>` and/or protected paths.

**Session-start context** lists only the starting session's related objects (design §7) and holds two lists: blockers that cleared since the session last saw them, and its still-open agent blockers. An object a hook registered carries `auto-detected; verify before cleanup`. Example:

```
brot: blockers on this session's related objects (details: brot blocker list --mine)
Cleared since this session last saw them (1):
- blk_1 path-absent /w/lockfile · satisfied 2026-11-12 09:00Z · on obj_1 file /w/report.txt (auto-detected; verify before cleanup)
Still-open agent blockers (1):
- blk_2 "wait for design review" · open · on obj_1 file /w/report.txt (auto-detected; verify before cleanup)
```

**Post-compaction context (P21, T4 `SL-04`)** re-injects the session's outstanding related objects (excluding `cleaned` and `gone`), blockers that cleared since the session last saw them (`last_fyi_at`), and all still-open blockers (`agent` blockers first, then `checked`). It reads stored rows only and **never** starts a background refresh (`NFR-2`). When there are no outstanding related objects or blockers, stdout is empty and `last_event_at` is still stamped. If rendering fails, context and `last_fyi_at` are skipped while `last_event_at` commits (`outcome = ok`, code-only line in `hook.log`). Example:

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
- **A background process at session start, only when configured.** When `session-start` is in `evaluate.triggers` (the default is `["on-demand", "session-start"]`) and the session's objects have a checked blocker, the session-start hook starts `brot blocker evaluate --session ses_<n> --trigger session-start` and returns without waiting. That child may call `gh` (pull-request blockers; NFR-2). It runs in its own process group, in `/`, with stdin, stdout and stderr not connected to any terminal or to the harness (it keeps the harness's controlling terminal and session: brot cannot call `setsid` without `unsafe`), and at most one runs per session at a time. At 120 s it stops the `gh` call in flight and starts no further check, records the results it already has, logs how many were left, and exits 0; the next refresh checks the never-checked and oldest-checked blockers first. It exits by 125 s at the latest. It inherits any other file descriptor the harness left open without close-on-exec (brot cannot close those without `unsafe`), so a harness that waits for end-of-file on such a descriptor waits for the child, up to 125 s. Removing `session-start` from `evaluate.triggers` (user or system configuration; a project file may not change it) turns it off.

## 6. What is documented but not captured

These parts of the contract come from harness documentation or are inferred from neighbouring captures, not from a captured payload (P04-TS01, `docs/research/p04-hook-payloads.md`). They are what a capture should check first.

- **Codex:** `apply_patch` (§2, Codex).
- **The output envelopes.** No harness has yet been seen accepting brot's session-start output. The Claude Code, Codex and Muse envelope follows their documentation; the OpenCode `{"context": …}` object is brot's own definition for the plugin.
- **OpenCode:** `session-deleted` (`data.sessionID`) and the `execution-ended` interrupt with `data.reason: "shutdown"`: their field paths are inferred from the captured events.

## 7. Plugin-version discovery

brot stores the plugin's version with every event (`hook_events.plugin_version`), best-effort:

1. The first non-empty of `MUSE_PLUGIN_ROOT`, `CLAUDE_PLUGIN_ROOT`, `PLUGIN_ROOT` in the hook's environment, in that order, that yields a version.
2. Under that directory, the first of `.claude-plugin/plugin.json`, `.muse-plugin/plugin.json`, `.codex-plugin/plugin.json`, `.antigravity-plugin/plugin.json`, `plugin.json` that is readable JSON with a non-empty string `version` (the first 64 KiB are read; at most 64 bytes are kept).
3. Otherwise none.

Claude Code and Muse export these variables to plugin hooks; Codex documents `PLUGIN_ROOT` and `CLAUDE_PLUGIN_ROOT`; Antigravity exports `PLUGIN_ROOT` to plugin command hooks. OpenCode exports none: an OpenCode plugin that wants its version recorded sets `PLUGIN_ROOT` in the environment of the `brot` process it starts, pointing at a directory with one of the manifest paths above.

## 8. How `brot doctor` detects the declaration

`brot doctor` reports, per harness, whether a brot hook is declared, whether the harness will run it, and the last event seen (design §8.3, §10.5). It reads harness files read-only and runs no harness. A declaration counts only if it matches this rule, so declare the hooks in this form:

- **Claude Code, Codex, Muse settings hooks, Antigravity `hooks.json`, and Borg One `config.toml`:** a `command` string in which `brot` is at a command position. The string is read as shell: quoting, comments, operators, redirections and heredocs are understood, so a redirection's target (`echo hi >& brot …`) and a heredoc's body are not commands. A command position is the first word of a simple command (the start, or after `;`, `&&`, `||`, `|`, `&` or a newline, and inside a `( … )` subshell), after any unquoted shell keyword `if`, `then`, `else`, `elif`, `while`, `until`, `do`, `{` or `!`, any `NAME=value` prefix, and any of the wrappers `command`, `env`, `exec`, `nohup`, `time` with only these options: `command -p`, `env -i` / `-` / `--ignore-environment` (then more `NAME=value` words), `exec -c` / `-l` / `-cl` / `-lc`, `time -p`, and `--` after any of them. The word's last path component must be exactly `brot` (`brot`, `/opt/homebrew/bin/brot`), followed by the words `hook` and the exact harness name; the next word is the event. `brot hook claude-code session-start`, `cd /x && brot hook claude-code session-start`, `if command -v brot >/dev/null; then brot hook claude-code session-start; fi`, `{ brot hook claude-code x; }`, `env -i brot hook claude-code x` and `time -p brot hook claude-code x` match.
- **Muse plugin hooks and `command` arrays:** an argument vector whose program is `brot`, or a wrapper (with the options above) followed by `brot`, then `hook` and the harness, for example `["brot", "hook", "muse", "session-start"]`.
- **OpenCode:** a plugin file directly in `<config>/plugins/` (`.js`, `.mjs`, `.cjs`, `.ts`, `.mts` or `.cts`), read as code with comments removed, that runs brot in one of these forms:
  - a string literal that is itself such a shell command: `` $`brot hook opencode tool-after` ``, `"brot hook opencode " + event`;
  - an array literal starting `"brot", "hook", "opencode"`: `Bun.spawn(["brot", "hook", "opencode", event])`;
  - a call whose first argument is `"brot"` and whose second is an array starting `"hook", "opencode"`: `spawn("brot", ["hook", "opencode", event])`.

  None of these counts inside the arguments of a logging call: a call whose name's last `.` part is `log`, `info`, `warn`, `error`, `debug` or `trace` (`console.log(…)`, `client.app.log({ body: { message: … } })`, `logger.info(…)`), at any depth of object, array or grouping brackets, unless a nearer call or a function body (`) {`, `=> {`) encloses it (`console.log(spawn("brot", […]))` and `logger.debug(() => { $`brot hook opencode x` })` still count). The rule applies to plain string and untagged template literals only: a tagged template (`` $`…` ``, any `` tag`…` ``) runs its text, so `console.log(await $`brot hook opencode tool-after`)` counts. A template right after `)` or `]` (`` $.cwd(dir)`…` ``) may or may not be tagged; inside a logging call it gives unknown when it names brot. Known limit: an arrow function's expression body inside a logging call (`log(() => "brot hook opencode x")`) is treated as logged. A mention in a comment, or `"brot"`, `"hook"` and `"opencode"` as separate arguments or statements, does not count. A file with an unclosed string, comment or regular expression is reported as unknown. A plugin installed by package name in `opencode.json` is not checked.

**Unknown, not "not declared".** When a hook command, a `command` array element or an OpenCode string literal outside a logging call names `brot` as a word (a run of letters, digits, `_`, `-` and `.` that is exactly `brot`) and the rule above does not match, `doctor` reports the harness as `unknown` with the reason "a brot command is present but not in a form brot can check", unless a declaration is found elsewhere. Examples: `sudo brot hook …`, `sh -c 'brot hook …'`, `env -u X brot hook …`, `command -v brot`, a heredoc body or redirection target naming brot, and `const BIN = "brot"; spawn(BIN, ["hook", "opencode", e])`. Declare the hook in one of the matching forms to get a definite answer. A string that is only logged counts for nothing.

**Known limits of the rule.** The rule reads text; it does not run or fully parse it. These read as `declared` although brot may never run: a shell function named `brot` defined in the same command (`brot() { :; }; brot hook claude-code x`), a `then` that follows a command other than `if` (`true; then brot hook claude-code x`), and an OpenCode string outside a logging call that is never run (`throw new Error("brot hook opencode failed")`). These read as `unknown` although brot does run: `$(brot hook …)`, `` `brot hook …` `` (backticks), and a `case` arm (`case $e in x) brot hook claude-code x;; esac`). An OpenCode plugin that never spells `"brot"` as a string literal (it builds the name, or reads it from a variable or file) reads as `not-declared`.

Where brot looks:

| Harness | Declaration | Consent |
|---|---|---|
| Claude Code | `settings.json` `hooks`; each plugin's `hooks/hooks.json` from `plugins/installed_plugins.json` | `settings.json` `enabledPlugins.<name>@<marketplace>` |
| Codex | `hooks.json`; `config.toml` `[hooks]`; for each plugin enabled in `config.toml` `[plugins."<plugin>@<marketplace>"]`, the hook files its cached manifest names (`plugins/cache/<marketplace>/<plugin>/<version>/.codex-plugin/plugin.json` `hooks`, else `hooks/hooks.json`) | `config.toml` `[hooks.state.*]` (brot cannot verify the hash, so it reports trust unknown when any is recorded; a plugin with none recorded for its hook files is not trusted, and a disabled plugin is not trusted) |
| Muse | `settings.json` `hooks`; each plugin's `.muse-plugin/plugin.json` from `plugins/installed.json` | `settings.json` `runtime_capabilities."plugin:<id>:hook:<hook-id>"` |
| OpenCode | `plugins/*.js` and the other extensions above | none: OpenCode loads plugin files without a consent step |
| Antigravity | global `~/.gemini/config/hooks.json`; installed plugins `~/.gemini/config/plugins/*/hooks.json`; workspace `<cwd>/.agents/hooks.json` and `<cwd>/.agents/plugins/*/hooks.json` | none for enabled declarations; disabled hook groups (`"enabled": false`), plugins disabled in `~/.gemini/config/config.json` (`plugins.<dir>.enabled: false`), and plugins shipping `"disabled": true` in `.antigravity-plugin/plugin.json` or `plugin.json` (unless overridden in `config.json`) report `not-trusted` |
| Borg One | global `~/.borg1/config.toml` (`[[hooks.<Event>]]`); project `<repo>/.borg1/config.toml` | none for global `~/.borg1/config.toml`; project `<repo>/.borg1/config.toml` checks `~/.borg1/trust.toml` `[projects]` keyed by canonical repository root (`true` → `trusted`, `false` or absent → `not-trusted`); any matched brot hook omitting `format = "claude"` (or setting `format = "simple"`) reports trust `unknown` |

The directories follow each harness's variables: `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `XDG_CONFIG_HOME` and `XDG_DATA_HOME` (Muse), `OPENCODE_CONFIG_DIR`, each defaulting under `HOME`; Antigravity global configuration lives under `~/.gemini/config` (plus the current workspace's `.agents/`), and Borg One configuration lives under `~/.borg1` (plus `<repo>/.borg1/config.toml`). A plugin's `installPath` (Claude Code) or `cache_path` (Muse) is followed wherever it points, so a locally developed plugin outside the harness directory is found. A Codex plugin is read from Codex's own cache, and a manifest `hooks` path that is not `./`-prefixed or leaves the plugin root is not read. There brot reads only `hooks/hooks.json`, `.muse-plugin/plugin.json`, the Codex manifest and the hook files it names, Antigravity's `hooks.json` / `.antigravity-plugin/plugin.json` / `plugin.json` / `config.json`, or Borg One's `config.toml` / `trust.toml`, only a regular file, at most 1 MiB, and never prints its content. In Claude Code, `disableAllHooks: true` in `settings.json` is reported, because no hook runs then. brot never writes any of these files (FR-HOOK-17); `doctor` says what to do instead.

