# Codex hook fixtures

- **Harness version:** `codex --version` = `codex-cli 0.169.0`. Model: `gpt-6.2-sol`.
- **Captured:** 2026-11-18, one `codex exec` run, with `--dangerously-bypass-hook-trust` approved by the owner.
- **Payload delivery:** JSON on stdin of a `command` hook.

## Setup

```bash
cd <scratch>/codexcap/repo   # throwaway git repo: one commit with existing.txt = "seed"
timeout 540 codex exec --ignore-user-config --ephemeral -s workspace-write --json \
  -c 'hooks.SessionStart=[{hooks=[{type="command",command="<capture> SessionStart"}]}]' \
  … one -c per event: SessionEnd UserPromptSubmit PreToolUse PostToolUse PostToolUseFailure SubagentStart SubagentStop PreCompact PostCompact Stop … \
  --dangerously-bypass-hook-trust "<prompt>" < /dev/null
```

Without `< /dev/null` the run waits at "Reading additional input from stdin…". The owner's `~/.codex/config.toml` and `~/.codex/hooks.json` checksums were unchanged afterwards.

The prompt asked for, in order: `git worktree add wt/x-fix -b x-fix`; `false`; creating `notes.txt`; overwriting `existing.txt`; `mkdir -p sub && cd sub && pwd`; `env | grep -i codex | cut -d= -f1`.

## What the capture showed

- Events fired: `SessionStart` (`source: startup`), `UserPromptSubmit`, one `PreToolUse`/`PostToolUse` pair per command (6), `Stop`, `SessionEnd` (`reason: other`). No `PostToolUseFailure`, subagent or compaction event.
- Every tool call was `Bash`, file writes included (`printf … > notes.txt`). `apply_patch` was not used.
- `tool_response` is the command's output as a plain string, with no exit status. `false` gave `tool_response: ""` in an ordinary `PostToolUse`. So brot counts every Codex command as succeeded unless a non-zero `exit_code` is given (owner decision, option A).
- `cwd` is the directory from before the command, also for `cd sub`.
- `transcript_path` is null. Payloads also carry `turn_id`, `tool_use_id` (`exec-…`), `model` and `permission_mode`.
- The agent shell has `CODEX_THREAD_ID`; the hook's environment does not.

## Redactions

IDs are replaced with `00000000-0000-4000-8000-…` placeholders, the scratch path with `/Users/USER/src/demo`, and `Stop.last_assistant_message` with `<redacted>`. `PostToolUse.bash-env.json` drops two names inherited from the session that ran the capture (`CODEX_COMPANION_SESSION_ID`, `CLAUDE_PLUGIN_DATA`). The capture's environment files are not included: they held the same inherited variables.

## Files

| File | Event | Expected mapping |
|---|---|---|
| `SessionStart.json` | `session-start` | session start, `startup`; no transcript |
| `UserPromptSubmit.json`, `PreToolUse.bash-worktree.json`, `Stop.json` | — | ignored, `unknown-event` |
| `PostToolUse.bash-worktree.json` | `post-tool-use` | shell tool use, succeeded; registers the worktree and the branch |
| `PostToolUse.bash-false.json` | `post-tool-use` | shell tool use, succeeded (no exit status is given) |
| `PostToolUse.bash-write-create.json`, `.bash-write-update.json`, `.bash-cd.json`, `.bash-env.json` | `post-tool-use` | shell tool use, succeeded |
| `SessionEnd.json` | `session-end` | session end, `other` |

Events the capture did not reach are in `documented/`, written by hand from the docs.
