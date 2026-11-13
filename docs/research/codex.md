## Codex CLI hook gap analysis for `brot`

Installed: `codex-cli 0.167.2`. Per `gh release list -R openai/codex`, that is the latest stable release (2026-11-11). I did not read the changelog per release, so "present in 0.167.2" below means the docs describe it as current and your config uses it. The version when each event was added is unverified.

Your `~/.codex/hooks.json` already registers `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PermissionRequest`, `PostToolUse`, `PostToolUseFailure`, `SubagentStart`, `SubagentStop` and `Stop`. `config.toml` has `features.hooks = true` and a `notify` program.

Hooks docs: https://learn.chatgpt.com/docs/hooks. The old URL developers.openai.com/codex/hooks answers with a 308 redirect to it.

| Cap | Status | Event(s) | Key fields (JSON keys on stdin) | Block / inject | Citation |
|---|---|---|---|---|---|
| C1 Session start | Supported | `SessionStart`, matcher `startup\|resume\|clear\|compact\|fork` | `session_id`, `transcript_path` (nullable), `cwd`, `hook_event_name`, `model`, `permission_mode`, `source` | Cannot block. Inject via stdout or `hookSpecificOutput.additionalContext`. | hooks doc |
| C2 Session end | Partial | `SessionEnd` | `reason`, which is always `other`. It is not fired for subagents. | Advisory only. Timeout default is 1s, max 3s. Always sync. No MCP-tool hooks. | hooks doc |
| C3 Pre-tool block or rewrite | Supported | `PreToolUse`, matcher on tool name. `apply_patch` also matches `Edit` and `Write`. | `tool_name`, `tool_use_id`, `tool_input` (`tool_input.command` for Bash and `apply_patch`), `turn_id` | Deny: `permissionDecision:"deny"`, `decision:"block"`, or exit 2. Rewrite: `permissionDecision:"allow"` plus `updatedInput` (needs a string `command`). Inject: `additionalContext`. | hooks doc |
| C4 Post-tool with input and output | Supported | `PostToolUse` | `tool_name`, `tool_use_id`, `tool_input`, `tool_response`, `turn_id` | Cannot undo side effects. `decision:"block"` replaces the tool result with feedback. Inject: `additionalContext`. `updatedMCPToolOutput` is unsupported. | hooks doc |
| C5 Subagents | Partial | `SubagentStart`, `SubagentStop` (matcher is agent type) | Start: `agent_id`, `agent_type`, `turn_id`. Stop adds `agent_transcript_path`, `stop_hook_active`, `last_assistant_message`. In subagent hooks, `session_id` is the parent session id. | Start can inject context. Stop can force continuation. | hooks doc |
| C6 Resume / fork | Partial | `SessionStart` with `source:"resume"` or `"fork"` | The hook payload has no prior-session id field. Rollout `session_meta` and the source code carry `forked_from_id`. | n/a | hooks doc; https://github.com/openai/codex/blob/main/codex-rs/core/src/thread_startup_metadata.rs |
| C7 Compaction | Supported | `PreCompact`, `PostCompact` (matcher `manual\|auto`); `SessionStart` with `source:"compact"` | `trigger`, `turn_id` | `continue:false` stops. The docs do not say these can inject context. | hooks doc |
| C8 Turn end | Supported | `Stop` (hook); `notify` (`agent-turn-complete`) | Stop: `turn_id`, `stop_hook_active`, `last_assistant_message`. Notify argv JSON: `type`, `thread-id`, `turn-id`, `cwd`, `input-messages`, `last-assistant-message`. | Stop `decision:"block"` plus `reason` creates a continuation prompt. `notify` is observe-only. | hooks doc; https://learn.chatgpt.com/docs/config-file/config-advanced |
| C9 Context injection | Supported | `SessionStart`, `UserPromptSubmit` (`prompt`), `SubagentStart`, `PreToolUse`, `PostToolUse` | `additionalContext` | Added as developer context. The default cap is about 2,500 tokens; larger output spills to a file. Per-handler `additionalContextLimit`. | hooks doc |
| C10 Session env var in agent shell | Supported | n/a (not a hook) | `CODEX_THREAD_ID` is injected when a thread id is provided. The hooks doc lists no env vars for hook commands except the plugin ones. | n/a | https://github.com/openai/codex/blob/main/codex-rs/protocol/src/shell_environment.rs and `codex-rs/core/src/exec_env.rs` |
| C11 Session files | Supported | n/a | See note 3 below. | n/a | Local inspection, plus the hooks doc ("format isn't a stable interface") |
| C12 Crash detection | Missing | None | No PID field in any hook payload. `Interrupt` covers a user interrupt only. | n/a | hooks doc |
| C13 Config, packaging, timeouts | Supported | n/a | See note 4 below. | n/a | hooks doc |

### Notes

1. **C10: the env var is documented only in source and the SDK README.** I did not verify it in the live shell, because `env` here showed only `CODEX_COMPANION_SESSION_ID` and I was not inside a Codex session. The user docs page does not list it. The source says it is injected "even when" the env policy would otherwise strip it. The comment is truncated, so the exact condition is unverified. The SDK README example is `process.env.CODEX_THREAD_ID`. The ID is the same value as `session_id` in hooks (a UUIDv7, as seen in rollout filenames). The `session_id` and `id` fields in `session_meta` are equal in the sample I inspected.
2. **C6: hook-only linkage is incomplete.** `SessionStart` tells brot that the session is a fork or resume, but not from which session. brot can read the new session's rollout `session_meta` (the source defines `forked_from_id`; I did not find it in a sample rollout). Alternatively, brot could correlate by `cwd` and time. The `forked_from_id` field is in the source at `codex-rs/core/src/thread_startup_metadata.rs`. Its serialized JSON key is unverified.
3. **C11: rollout files.** They live at `~/.codex/sessions/YYYY/MM/DD/rollout-<ISO-ts>-<uuid>.jsonl`. There is also `archived_sessions/`, `session_index.jsonl` and SQLite state (`state_5.sqlite`). Each JSONL line is `{timestamp, ordinal, type, payload}`. The first line is `type:"session_meta"`, with payload keys `session_id`, `id`, `timestamp`, `cwd`, `runtime_workspace_roots`, `originator`, `cli_version`, `source`, `thread_source`, `model_provider`. Later `type` values include `event_msg`, `response_item`, `turn_context`, `token_usage_record` and `world_state`. This is from my local sample file (written by version 0.155.1). The docs say the transcript format is not a stable interface. The `history.jsonl` file is described in the config-advanced doc as session transcripts if persistence is enabled.
4. **C13: configuration.**
   - **Locations:** `~/.codex/hooks.json`, `~/.codex/config.toml` (inline `[hooks]`), `<repo>/.codex/hooks.json` and `<repo>/.codex/config.toml`. Layers merge. Project hooks load only if the project is trusted. Managed hooks come from `requirements.toml`.
   - **Trust:** hooks are trusted per hash, recorded in `config.toml` under `[hooks.state."<path>:<event>:<n>:<n>"]`. A changed hook is skipped until re-trusted via `/hooks`. The bypass flag is `--dangerously-bypass-hook-trust`.
   - **Handler types:** `command` and `mcp_tool` work. `prompt` and `agent` are parsed but skipped.
   - **Command fields:** `type`, `command`, `commandWindows`/`command_windows`, `statusMessage`, `timeout`, `async`, `additionalContextLimit`. The default timeout is 600s.
   - **Async:** `async:true` hooks cannot block or rewrite. There are at most 8 per session, and unfinished ones are cancelled at session end.
   - **Plugins:** `hooks/hooks.json` in the plugin root, or a `hooks` entry in `.codex-plugin/plugin.json`. Hook commands get `PLUGIN_ROOT`, `PLUGIN_DATA`, `CLAUDE_PLUGIN_ROOT` and `CLAUDE_PLUGIN_DATA`.
5. **Other notable behaviors:**
   - **Hook coverage gaps:** hosted tools such as `WebSearch` do not fire tool hooks. `SessionEnd` fires on archive, delete, normal close, or 30 minutes idle with no client. It does not fire on a crash, kill or unsubscribe.
   - **Other events:** `PermissionRequest` can allow or deny before approval prompts. `Interrupt` (user interrupt on the main thread) and `PreModelRequest`/`PostModelRequest` (diagnostic only) also exist.
   - **Config detail:** `[features] hooks` is on by default, and `codex_hooks` is a deprecated alias. `PostToolUseFailure` is in your local `hooks.json` but I did not find it in the docs page I fetched, so its payload is unverified.
   - **Shell env policy:** `shell_environment_policy` (`inherit`, `set`, `filters`) can strip env vars from agent shells. Check that it does not strip `CODEX_THREAD_ID` for brot users.
6. **Not verified:** the exact hooks implementation files in the source repo (I used code search for `CODEX_THREAD_ID`, `forked_from_id` and `parent_thread_id` only). The docs-site changelog and a per-version feature check were not done. `SubagentStart`/`SubagentStop` field detail comes from the docs page only. There is no verified child-to-parent link beyond `session_id` meaning the parent.

### URLs consulted
- https://developers.openai.com/codex/hooks (redirects to the next entry)
- https://learn.chatgpt.com/docs/hooks
- https://developers.openai.com/codex/config-advanced (redirects to the next entry)
- https://learn.chatgpt.com/docs/config-file/config-advanced
- https://github.com/openai/codex/blob/main/codex-rs/protocol/src/shell_environment.rs
- https://github.com/openai/codex/blob/main/codex-rs/core/src/exec_env.rs
- https://github.com/openai/codex/blob/main/codex-rs/core/src/thread_startup_metadata.rs
- https://github.com/openai/codex/blob/main/codex-rs/protocol/src/protocol.rs (`parent_thread_id`)
- https://github.com/openai/codex/blob/main/codex-rs/ext/agent/src/lib.rs
- https://github.com/openai/codex/blob/main/sdk/typescript/README.md
- https://github.com/openai/codex/blob/main/codex-rs/exec-server/README.md
- https://github.com/openai/codex/releases (via `gh release list`)
- Local only: `~/.codex/config.toml` (secret-like lines filtered out), `~/.codex/hooks.json` (event names only), one `~/.codex/sessions` rollout file.
