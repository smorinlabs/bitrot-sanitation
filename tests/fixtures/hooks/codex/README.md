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

## Second capture (P17, 2026-11-23)

codex-cli 0.171.0, the same isolation (`--ignore-user-config`, one `-c hooks.<Event>=…` per event, `--dangerously-bypass-hook-trust`), but **not** `--ephemeral`, so the session could be resumed and forked. The owner's `~/.codex/config.toml` checksum was unchanged afterwards.

1. `codex exec … -c model_auto_compact_token_limit=6000 "<prompt>"`: the prompt spawned one subagent running `ls`, then ran four commands. The low limit forced automatic compaction.
2. `codex exec resume … <session> "<prompt>"`.
3. `codex exec fork … <session> "<prompt>"`.

Findings:
- `SubagentStart` and `SubagentStop` carry `session_id` = **parent** and `agent_id` = child. `SubagentStop` adds `agent_transcript_path`, `stop_hook_active` and `last_assistant_message`. brot now links parent `spawned` child.
- Compaction fired `PreCompact` and `PostCompact` (`trigger: "auto"`) and then `SessionStart` with `source: "compact"` and the same session ID, once per compaction (7 times in this run).
- Resume: `SessionStart`, `source: "resume"`, same session ID. Fork: `SessionStart`, `source: "fork"`, a new session ID, no parent field.
- `transcript_path` is set when the run is not `--ephemeral`.

## Redactions

IDs are replaced with `00000000-0000-4000-8000-…` placeholders (P17: parent `…0001`, subagent `…0003`, fork `…0004`), rollout paths with `/Users/USER/.codex/sessions/…`, the scratch path with `/Users/USER/src/demo`, and `Stop.last_assistant_message` with `<redacted>`. `PostToolUse.bash-env.json` drops two names inherited from the session that ran the capture (`CODEX_COMPANION_SESSION_ID`, `CLAUDE_PLUGIN_DATA`). The capture's environment files are not included: they held the same inherited variables.

## Files

| File | Event | Expected mapping |
|---|---|---|
| `SessionStart.json` | `session-start` | session start, `startup`; no transcript |
| `UserPromptSubmit.json`, `PreToolUse.bash-worktree.json`, `Stop.json` | — | ignored, `unknown-event` |
| `PostToolUse.bash-worktree.json` | `post-tool-use` | shell tool use, succeeded; registers the worktree and the branch |
| `PostToolUse.bash-false.json` | `post-tool-use` | shell tool use, succeeded (no exit status is given) |
| `PostToolUse.bash-write-create.json`, `.bash-write-update.json`, `.bash-cd.json`, `.bash-env.json` | `post-tool-use` | shell tool use, succeeded |
| `SessionEnd.json` | `session-end` | session end, `other` |
| `SubagentStart.json`, `SubagentStop.json` (P17) | `subagent-start`, `subagent-stop` | subagent start and stop; links parent `spawned` child |
| `PostCompact.json` (P17) | `post-compact` | compacted |
| `SessionStart.compact.json`, `.resume.json`, `.fork.json` (P17) | `session-start` | session start with source `compact`, `resume` (same ID), `fork` (new ID, no parent) |
| `SessionStart.clear.json`, `SessionEnd.after-clear.json` (P17, interactive) | `session-start`, `session-end` | `/clear` in the TUI: a new ID with source `clear`; no end for the old session; the new one ends on quit (`other`) |

Only `apply_patch` is still in `documented/`, written by hand from the docs.
