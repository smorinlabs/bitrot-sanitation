# DeepSeek Harness (`dsh`) plugin fixtures (documented / source-verified)

- **Upstream source:** `deepseek-ai/deepseek-harness` commit `9e7a0955` (`@deepseek-ai/dsh@0.3.0-rc.4`).
- **Status:** **Documented / source-verified**, not live-captured (`dsh` is not installed on this machine; see `docs/research/deepseek-harness.md` and `docs/hook-contract.md` §6).
- **Delivery:** DeepSeek Harness runs in-process `@deepseek-ai/cordis` plugins. The companion Cordis plugin (`plugins/brot/deepseek-harness/brot.mjs` in `bitrot-sanitation-skill`) listens to Cordis events (`agent/created`, `agent/disposed`, `tools/pre-execute`, `tools/result`, `subagent/start`, `subagent/end`, `session/event`) and pipes these JSON payloads on stdin to `brot hook deepseek-harness <event>`.

## Files

| File | Event arg | Notes |
|---|---|---|
| `SessionStart.json` | `session-start` | Root startup with computed `session.v4.jsonl.zstd` `transcriptPath` |
| `SessionStart.resume.json` | `session-start` | Resumed session (`source: "resume"`) |
| `SessionStart.fork-rewind.json` | `session-start` | Rewind/fork (`origin: "rewind"`, `isSeeded: true`, `parentSession`) |
| `SessionStart.subagent-origin.json` | `session-start` | Subagent agent creation (`origin: "subagent"`, `parentSession`) |
| `SessionEnd.json` | `session-end` | Agent disposal (`reason: "disposed"`) |
| `PreToolUse.bash.json`, `PreToolUse.pwsh.json` | `pre-tool` | Local shell pre-execution guard |
| `ToolAfter.bash-worktree.json` | `tool-after` | One-shot `bash` (`kind: "foreground"`, `exitCode: 0`, `stdout.text`) |
| `ToolAfter.bash-pr-create.json` | `tool-after` | One-shot `bash` printing PR URL in `stdout.text` |
| `ToolAfter.bash-failed.json` | `tool-after` | One-shot `bash` (`isError: false`, `exitCode: 1`) |
| `ToolAfter.bash-background.json` | `tool-after` | Background `bash` (`kind: "background"`, fail-closed) |
| `ToolAfter.bash-pty-failed.json` | `tool-after` | Persistent PTY `bash` string value with exit-code trailer |
| `ToolAfter.bash-remote.json` | `tool-after` | Remote execution host (`host` set, ignored as `remote-host`) |
| `ToolAfter.pwsh-branch.json` | `tool-after` | Local `pwsh` foreground command |
| `ToolAfter.write-create.json`, `ToolAfter.write-update.json` | `tool-after` | Structured `write` (`operation: "create"` vs `"update"`) |
| `ToolAfter.write-failed.json` | `tool-after` | Failed `write` (`isError: true`, ignored as `failed-file-write`) |
| `ToolAfter.str-replace-create.json` | `tool-after` | `str_replace_editor` with `command: "create"` |
| `ToolAfter.read.json` | `tool-after` | Untracked `read` tool |
| `SubagentStart.json`, `SubagentStop.json` | `subagent-start` / `subagent-stop` | Explicit `parentSessionId` -> `id` subagent lifecycle |
| `PostCompact.json` | `post-compact` | `session/event` (`compaction/end`, no error) |
| `TurnEnd.json` | `turn-end` | Unhandled event, ignored as `unknown-event` |
