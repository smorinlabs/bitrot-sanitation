# Claude Code hooks: gap analysis for `brot`

Local install: `claude --version` = **2.1.322 (Claude Code)**. Docs were fetched live on 2026-11-12 from code.claude.com. The `.md` suffix serves the raw page.
Abbreviations: H = https://code.claude.com/docs/en/hooks (section anchors in brackets), E = .../env-vars, S = .../sessions, D = .../claude-directory, C = .../cli-reference, P = .../plugins-reference.

| Cap | Status | Event(s) | Key fields (exact JSON keys) | Block / inject | Cite |
|---|---|---|---|---|---|
| C1 Session start | Supported | `SessionStart`. Matcher values: `startup`, `resume`, `clear`, `compact`, `fork` | Common: `session_id`, `transcript_path`, `cwd`, `hook_event_name`, `permission_mode`. Event-specific: `source`, optional `model`, `agent_type`, `session_title`. Resume/fork add `seconds_since_last_response`, `context_tokens`. | Cannot block. Injects via `hookSpecificOutput.additionalContext` or plain stdout. Can also set `sessionTitle` and `watchPaths`. | H#sessionstart, H#common-input-fields |
| C2 Session end | Supported | `SessionEnd`. Matcher is the reason. | `reason` is one of `clear`, `resume`, `logout`, `prompt_input_exit`, `other`, plus the common fields. | Cannot block; JSON output is discarded. Default budget is only **1.5 s**. A per-hook `timeout` raises it (max 60 s), but plugin-hook timeouts do not raise it. `CLAUDE_CODE_SESSIONEND_HOOKS_TIMEOUT_MS` overrides it. | H#sessionend |
| C3 Pre-tool block/rewrite | Supported | `PreToolUse`. Matcher is the tool name. Optional `if` such as `Bash(rm *)`. | `tool_name`, `tool_input` (Bash: `command`, `description`, `timeout`, `run_in_background`), `tool_use_id`. File-tool paths arrive absolute. | **Block**: `hookSpecificOutput.permissionDecision` = `deny`/`allow`/`ask`/`defer`, or exit 2. **Rewrite**: `hookSpecificOutput.updatedInput` replaces the whole input. **Inject**: `additionalContext`. | H#pretooluse, H#pretooluse-decision-control |
| C4 Post-tool with output | Supported | `PostToolUse` (success), `PostToolUseFailure` (failure), `PostToolBatch` | `tool_name`, `tool_input`, `tool_response`, `tool_use_id`, `duration_ms`. Bash `tool_response` has `stdout`, `stderr`, `interrupted`, `isImage`. Bash can also carry `bashEditDiff` (changed files, v2.1.269+). | Cannot undo the call. `decision:"block"` adds `reason` next to the output. `additionalContext` injects. `updatedToolOutput` rewrites the output. | H#posttooluse, H#pretooluse (bashEditDiff) |
| C5 Subagent spawn/stop | Partial | `SubagentStart`, `SubagentStop` | Start: `agent_id`, `agent_type`. Stop adds `agent_transcript_path`, `last_assistant_message`, `stop_hook_active`. `session_id` is the parent's, so it is the only parent link. Tool hooks inside a subagent also carry `agent_id` and `agent_type`. | Start cannot block but injects `additionalContext` into the subagent. Stop can block with `decision:"block"`. | H#subagentstart, H#subagentstop |
| C6 Resume / fork / continue | Partial | `SessionStart` with `source` = `resume` or `fork`. `SessionEnd` with `reason:"resume"` when switching via `/resume`. | No documented field for a parent or previous session ID. | Resume reuses the same ID. Fork gets a new ID with no documented parent field. | C (`--fork-session`), S (branch section), H#sessionstart |
| C7 Compaction | Supported | `PreCompact`, `PostCompact`. `SessionStart` with `source:"compact"`. | `trigger` (`manual`/`auto`), `custom_instructions` (Pre), `compact_summary` (Post). | PreCompact can block (exit 2 or `decision:"block"`) and its stdout feeds the summary instructions. PostCompact has no control. | H#precompact, H#postcompact |
| C8 Turn end | Supported | `Stop` (main agent). `StopFailure` on API error. | `stop_hook_active`, `last_assistant_message`, `background_tasks[]`, `session_crons[]`. | `decision:"block"` + `reason` forces Claude to continue, as does `hookSpecificOutput.additionalContext`. Capped at 8 consecutive continuations (`CLAUDE_CODE_STOP_HOOK_BLOCK_CAP`). Does not fire on user interrupt. `StopFailure` has no control. | H#stop, H#stopfailure |
| C9 Context injection | Supported | `SessionStart`, `UserPromptSubmit`. Also `SubagentStart`, `PreToolUse`, `PostToolUse`. | `UserPromptSubmit` receives `prompt`. `additionalContext` is the output field. | Inject only; `UserPromptSubmit` can also block the prompt. `UserPromptSubmit` timeout default is 30 s, and a timed-out hook's context is discarded. | H#userpromptsubmit |
| C10 Session-id env var | Supported | None. This is an env var, not an event. | `CLAUDE_CODE_SESSION_ID` is set in Bash/PowerShell tool subprocesses, hook subprocesses and stdio MCP subprocesses. It matches hook `session_id` and updates on `/clear`. Also `CLAUDECODE=1` and `CLAUDE_CODE_CHILD_SESSION=1`. | N/A. Caveat: an MCP subprocess keeps its spawn-time ID, and on `--continue` or `--resume` without an explicit ID it may get the startup ID instead. | E (`CLAUDE_CODE_SESSION_ID`, `CLAUDECODE`, `CLAUDE_CODE_CHILD_SESSION`) |
| C11 Transcripts | Supported | Path is given in every hook payload as `transcript_path`. | `~/.claude/projects/<project>/<session-id>.jsonl`. `<project>` is the cwd with non-alphanumerics replaced by `-`. Subagents: `<session>/subagents/`. Spilled tool outputs: `<session>/tool-results/`. Set-aside files: `.orphaned-*` and `.superseded-*`. Written asynchronously, so it may lag. Plain text, unencrypted. | N/A | S#where-transcripts-are-stored, D (projects table) |
| C12 Crash detection | Missing | No event fires on SIGKILL or crash. Not documented for SIGTERM or SIGHUP either: **unverified**. | No PID field found in the hook input (searched H for pid/ppid, none). | A hook process is a child of `claude`, so its parent PID is the Claude Code PID. This is inferred, not documented. | H (search), S |
| C13 Config / plugin / timing | Supported | N/A | Locations: `~/.claude/settings.json`, `.claude/settings.json`, `.claude/settings.local.json`, managed policy, plugin `hooks/hooks.json` or the manifest `hooks` key, skill and subagent frontmatter. Handler types are `command`, `http`, `mcp_tool`, `prompt` and `agent`. Plugin hook paths use `${CLAUDE_PLUGIN_ROOT}`. | Matching hooks run **in parallel**. Hooks are sync by default. `"async": true` (command type only) cannot block or rewrite. `timeout` defaults to 600 s for command/http/mcp_tool, 30 s for prompt, 60 s for agent. A failing hook lets the action proceed unless `"onFailure":"block"` is set (v2.1.295+). | H#hook-locations, H#hook-handler-fields, H#run-hooks-in-the-background, P#hooks |

## Notes

- **brot design implications**
  - A plain `brot register` in the agent's shell can read `$CLAUDE_CODE_SESSION_ID` (C10). The agent does not have to pass the ID.
  - Detecting `git worktree add`, `git branch` and `gh pr create` is done by `PostToolUse` on `Bash`, reading `tool_input.command` and `tool_response.stdout`. A `PostToolUse` hook with `if:"Bash(git worktree *)"` narrows the matches.
  - `PostToolUse` does not fire when a tool fails. Register a `PostToolUseFailure` hook as well.
  - Files written by a Bash command are visible through `tool_response.bashEditDiff`.
- **Block-and-redirect for `rm -rf`**: use `PreToolUse` with `permissionDecision:"deny"` plus `permissionDecisionReason`, so the reason text goes back to the model. The official guide example blocks `rm -rf` this way (H, line ~95). Alternatively use `updatedInput` to rewrite the command.
- **Worktrees**
  - `WorktreeCreate` and `WorktreeRemove` exist (fields `name` and `worktree_path`), but `WorktreeCreate` **replaces** git's default worktree behaviour, so it is the wrong tool for passive logging.
  - `WorktreeCreate` does not fire for `git worktree add` run through Bash (the docs say to use `PreToolUse` on Bash). It does fire for `EnterWorktree`, `isolation:"worktree"` and `--worktree`.
  - Claude Code keeps subagent worktrees after the subagent finishes, and does not run `WorktreeRemove` for them. These are cleanup candidates for brot.
  - `${CLAUDE_PROJECT_DIR}` stays at the original project root when a worktree is entered, so use `cwd` instead. Source: H#hook-handler-fields (the worktree note, line ~615).
- **Other useful events**
  - `CwdChanged`, `FileChanged` (matcher is a filename) and `DirectoryAdded` are standalone events.
  - `TaskCreated` and `TaskCompleted` exist.
  - `PermissionRequest`, `PermissionDenied` and `Notification` exist.
  - `PostModelSwitch` exists.
  - `InstructionsLoaded` exists.
  - `Setup` runs only with `--init`, `--init-only` or `--maintenance`.
- **`SessionStart` caveats**
  - Interactive `SessionStart` hooks run in the background, and Claude's first reply waits for them.
  - `SessionStart` supports only `command` and `mcp_tool` handler types.
  - `SessionStart` can persist env vars into later Bash commands through `CLAUDE_ENV_FILE`. This is an alternative way to export session IDs.
- **Crash and orphan handling (C12)**: because no crash event exists, brot should record the session as "open" at `SessionStart` and reconcile against transcript mtime or process liveness. `SessionEnd` is not guaranteed on SIGKILL, which is unverified. The docs confirm only that a tool still running at a crash is not re-run on resume (S, "What a resumed session restores").
- **Session ID semantics**
  - `/clear` produces a new `session_id`, with `SessionEnd reason:"clear"` followed by `SessionStart source:"clear"`.
  - Resume reuses the ID (C: `--fork-session` is described as creating "a new session ID instead of reusing the original").
  - `/branch` and `--fork-session` create new IDs ("get their own session IDs", S).
  - To link a fork to its parent, brot must infer it, for example from the transcript, or from `claude --resume <id> --fork-session` on the process command line. Neither method is documented as a stable linkage. Treat as unverified.
- **Trust and enforcement**: the `allowManagedHooksOnly` managed setting can disable user, project and plugin hooks. Hook-based registration is therefore not tamper-proof.
- **Not verified**
  - Exact `tool_response` schemas for tools other than Bash and Write.
  - Whether `SessionEnd` fires on terminal close or SIGHUP.
  - Cloud and remote sessions do not read `~/.claude/settings.json`.
  - Hook payloads in other harnesses.

## URLs consulted (all fetched 2026-11-12)
- https://code.claude.com/docs/en/hooks.md
- https://code.claude.com/docs/en/env-vars.md
- https://code.claude.com/docs/en/sessions.md
- https://code.claude.com/docs/en/claude-directory.md
- https://code.claude.com/docs/en/cli-reference.md
- https://code.claude.com/docs/en/plugins-reference.md
- https://code.claude.com/docs/en/tools-reference.md (fetched; not cited)
- https://code.claude.com/docs/en/worktrees.md (fetched; not cited)

The fetched pages were kept locally during research and are not included in this repository; cite the URLs above. The changelog and the source repo were not consulted.
