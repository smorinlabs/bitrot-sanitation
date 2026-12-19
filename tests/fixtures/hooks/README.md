# Hook payload fixtures (P04-TS01)

Real hook payloads captured on 2026-11-14 for `brot hook <harness> <event>` adapter tests (FR-HOOK-10, design §18 V4).
Each harness directory has its own README with the harness version, the isolated setup, the exact commands, what was redacted, and what could not be captured.

## File naming

- `<Event>.json` is the payload exactly as the harness delivered it, after redaction. Field names and JSON structure are unchanged.
- `<Event>.<variant>.json` is used when one event was captured more than once with different content. Example: `PostToolUse.bash-worktree.json` and `PostToolUse.write-create.json`.
- `<Event>[.<variant>].env.json` is what the capture hook saw besides the payload. For the command-hook harnesses (Claude Code, Muse) that is:
  - `argv` (the capture script's own arguments; the harness passes none);
  - `pid`, `ppid`, `cwd`, `stdin_is_tty`;
  - `parent_chain`: up to four ancestor processes as `{pid, ppid, comm}`. Levels above the harness process are the capture environment, not part of the harness;
  - `env_names`: names of all environment variables, minus any name containing KEY, TOKEN, SECRET, PASSWORD, AUTH, COOKIE or CREDENTIAL;
  - `env_values`: values only for variables whose names contain SESSION, THREAD, HOOK, PLUGIN, CLAUDE_PROJECT, CODEX, OPENCODE, MUSE, ANTIGRAVITY or PI, minus the same credential-like names.
- OpenCode and Pi have no stdin command hooks. Their files are the in-process plugin/extension payloads; see `opencode/README.md` and `pi/README.md`. Antigravity camelCase command-hook payloads live under `antigravity/`; see `antigravity/README.md`.

## Redaction (all harnesses)

| What | Replaced with |
|---|---|
| The throwaway repository path | `/Users/USER/src/demo` (and its Claude project slug with `-Users-USER-src-demo`) |
| The scratch capture directory | `/Users/USER/scratch` |
| The home directory and user name | `/Users/USER`, `USER` |
| Every UUID (session, thread, turn, prompt, subagent IDs) | `00000000-0000-<version nibble>000-8000-<counter>`. The mapping is stable across all files of one capture run, so equal IDs stay equal |
| OpenCode `ses_…` IDs | `ses_FAKE<n>000…` (same 30-character length) |
| Claude Code `agent_id` (17 hex characters) | `a` + 16 digits |
| Transcript text: `prompt`, `last_assistant_message`, OpenCode reasoning, text and inbox text | `REDACTED` |

Tool inputs and tool outputs were kept, except that a key named `prompt` is redacted wherever it appears (this includes Claude Code's `Agent` `tool_input.prompt` and `tool_response.prompt`). They were kept because they are synthetic (`git worktree add`, `false`, `notes.txt`) and the recognizers need them.
Commit hashes, tool-use IDs, OpenCode `msg_`/`evt_` IDs, and the OpenCode `projectID` (the throwaway repo's root commit) were kept.

## Codex

No Codex payload was captured. See `codex/README.md` for the reason and the owner steps.
