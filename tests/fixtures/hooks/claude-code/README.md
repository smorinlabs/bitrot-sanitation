# Claude Code hook fixtures

- **Harness version:** `claude --version` = `2.1.325 (Claude Code)`. Model used: `haiku`.
- **Captured:** 2026-11-14, one `claude -p` run.
- **Payload delivery:** JSON on stdin of a `command` hook. No argv. The hook's direct parent process is `claude` (see `parent_chain` in any `.env.json`).

## Isolated setup

The owner's login lives in the macOS keychain under the default config. `CLAUDE_CONFIG_DIR=<scratch>` and `HOME=<scratch>` both report `loggedIn: false` from `claude auth status`. The run therefore used the real config directory with per-run flags only:

```bash
cd <scratch>/claude/repo          # throwaway git repo: one commit with existing.txt = "seed"
claude -p --no-session-persistence \
  --setting-sources project \      # no user/local settings: no owner hooks, no owner-enabled plugins
  --settings <scratch>/claude-settings.json \   # only the capture hooks below
  --strict-mcp-config --model haiku \
  --allowedTools "Bash(git worktree add:*)" "Bash(false)" "Bash(env:*)" Write Read Task \
  --output-format json "<prompt>"
```

The environment was cleaned of the parent session's `CLAUDE*` variables first (the capture ran from inside another Claude Code session).

The run's `system` init message (in the `--output-format json` result) listed `mcp_servers: []` and five plugins, all `@builtin` (`cc-plugin-agents-md`, `cc-plugin-telemetry`, `cc-plugin-privacy`, `cc-plugin-plugin-authoring`, `cc-plugin-easel`). None of the owner's installed plugins loaded. Whether the builtin plugins register hooks of their own was not checked.

`claude-settings.json` declared one `command` hook per event, with an empty `matcher`, for: `SessionStart`, `SessionEnd`, `UserPromptSubmit`, `PostToolUse`, `PostToolUseFailure`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`, `Stop`. The hook command was a capture script that copies stdin, argv and a filtered environment to the scratch directory and prints nothing.

The prompt asked for, in order: `git worktree add wt/x-fix -b x-fix`; `false`; a `Write` of a new `notes.txt`; a `Read` and then a `Write` overwriting `existing.txt`; `env | grep … SESSION|THREAD …`; and one `general-purpose` subagent running `ls`.
The worktree path is inside the repo (`wt/x-fix`) rather than `../x-fix`, to keep every write inside the scratch directory.

## Files

| File | Event | Notes |
|---|---|---|
| `SessionStart.json` | `SessionStart` | `source: "startup"` |
| `UserPromptSubmit.json` | `UserPromptSubmit` | `prompt` redacted |
| `PostToolUse.bash-worktree.json` | `PostToolUse` | `tool_name: "Bash"`; `tool_input.command`; `tool_response.stdout` |
| `PostToolUseFailure.bash-false.json` | `PostToolUseFailure` | `error: "Exit code 1"`, `is_interrupt`; no `tool_response` |
| `PostToolUse.write-create.json` | `PostToolUse` | `tool_name: "Write"`; `tool_response.type: "create"`, `originalFile: null` |
| `PostToolUse.read.json` | `PostToolUse` | `Read` of `existing.txt` |
| `PostToolUse.write-update.json` | `PostToolUse` | `tool_response.type: "update"`, `originalFile` holds the old text |
| `PostToolUse.bash-env.json` | `PostToolUse` | Agent-shell environment: `CLAUDE_CODE_SESSION_ID`, `CLAUDE_CODE_CHILD_SESSION`, `CLAUDE_CODE_SESSION_ATTENDED` |
| `SubagentStart.delegated.json` | `SubagentStart` | `session_id` is the parent; `agent_id`, `agent_type` |
| `PostToolUse.bash-ls.json` | `PostToolUse` | Tool call inside the subagent: carries `agent_id`, `agent_type`; `session_id` is still the parent |
| `SubagentStop.delegated.json` | `SubagentStop` | `agent_transcript_path` |
| `PostToolUse.agent.json` | `PostToolUse` | The subagent tool is named `Agent` (not `Task`) |
| `Stop.json` | `Stop` | `last_assistant_message` redacted |
| `SessionEnd.json` | `SessionEnd` | `reason: "other"` (end of a `-p` run) |
| `SessionStart.resume.json` (P17) | `SessionStart` | `source: "resume"`, same session ID; adds `seconds_since_last_response`, `context_tokens`, `prompt_cache_likely_expired`, `estimated_cache_write_usd` |
| `SessionStart.fork.json` (P17) | `SessionStart` | `source: "fork"`, a new session ID, no parent field |
| `PostCompact.manual.json` (P17) | `PostCompact` | `trigger: "manual"`; `compact_summary` redacted |
| `SessionStart.compact.json` (P17) | `SessionStart` | `source: "compact"`, same session ID |
| `SessionEnd.clear.json`, `SessionStart.clear.json` (P17) | `SessionEnd`, `SessionStart` | `/clear`: the old session ends with `reason: "clear"`, then a new session ID starts with `source: "clear"`, in that order |
| `SessionEnd.unstarted.json` (P17) | `SessionEnd` | Sent on every `--resume` or `--fork-session` run for a session that never started: no `SessionStart`, no transcript file. Since P20 (`v0.8.6`), brot ignores a `SessionEnd` for an unknown session (`hook_events.outcome = 'ignored'`, `session_id = NULL`) and leaves `sessions` untouched |

## Second capture (P17, 2026-11-23)

Claude Code 2.1.330, five headless runs in a scratch repo with `--settings <scratch>/settings.json` declaring `SessionStart`, `SessionEnd`, `PreCompact` and `PostCompact` capture hooks, on `--model haiku`, with session persistence on:

1. `claude -p "<prompt>"` (base);
2. `--resume <id>`;
3. `--resume <id> --fork-session`;
4. `--resume <id> "/compact"`;
5. `--resume <id> "/clear"`.

Slash commands work as the `-p` prompt, so `/compact` and `/clear` were reached headlessly. The owner's `~/.claude/settings.json` checksum was unchanged.

## Not captured, and why

| Event / case | Reason |
|---|---|
| `SessionEnd reason=resume` | Not sent by a headless `--resume`; interactive `/resume` only. |
| Plugin-delivered hooks (`CLAUDE_PLUGIN_ROOT`) | Hooks were declared through `--settings`, not a plugin. Plugin hooks should receive the same payloads plus the plugin variables (unverified). |

## Side effects on the owner's state

The config checksums (settings, plugin lists, and the `hooks`/`mcpServers`/`projects` keys of `~/.claude.json`) were unchanged after the run. Despite `--no-session-persistence`, these were created or written under `~/.claude` during the run window:
- `~/.claude/projects/-private-tmp-…-claude-repo/<session>/subagents/agent-<id>.meta.json` (one subagent metadata file, in a new project directory);
- `~/.claude/session-env/<session>/` (a new empty directory);
- `~/.claude/cache/model-catalog/<id>.json` and `~/.claude/plugins/store/cc-plugin-agents-md_builtin-<hash>.json` (caches).
