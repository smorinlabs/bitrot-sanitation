# Codex hook fixtures: documented, not captured

**Every file here was written by hand.** None is a payload Codex sent. No Codex payload has been captured yet (see `../README.md` and `docs/research/p04-hook-payloads.md`, "Codex: owner steps"). Replace these with real captures, and update the adapter, once the owner runs the capture.

- **Version the docs describe:** `codex-cli 0.169.0` (`codex --version`, 2026-11-14).
- **Sources, by field:**
  - Common fields (`session_id`, `transcript_path` nullable, `cwd`, `hook_event_name`, `model`, `permission_mode`), `SessionStart.source`, `SessionEnd.reason` (always `other`), tool fields (`turn_id`, `tool_name`, `tool_use_id`, `tool_input.command` for `Bash` and `apply_patch`, `tool_response`), subagent fields (`agent_id`, `agent_type`; `session_id` is the parent; stop adds `agent_transcript_path`, `stop_hook_active`, `last_assistant_message`), and `PostCompact.trigger`: the Codex hooks documentation as summarized in `docs/research/codex.md` (https://learn.chatgpt.com/docs/hooks).
  - `hookSpecificOutput.additionalContext` for `SessionStart` output: the same documentation; the binary's own strings also name `SessionStartHookSpecificOutputWire` with `hookEventName` and `additionalContext` (`strings` on the installed binary, not documentation).
- **Invented, because the docs do not say:**
  - the shape of `tool_response` for `Bash` and `apply_patch` (written here as a plain string);
  - every ID, the model name, and the command output;
  - `agent_type: "default"`.
- **`hook_event_name` spelling unverified.** The adapter compares it with the event argument ignoring case and separators, and a mismatch is `ignored` (reason `event-name-mismatch`), not `error`, so a spelling the docs got wrong does not turn every Codex event into an error. Claude Code and Muse keep the exact check.
- **Not written:** `PostToolUseFailure`. It is in the binary's event list but not on the docs page, so its payload is unknown.

| File | Event | Expected mapping |
|---|---|---|
| `SessionStart.json` | `session-start` | session start, `startup` |
| `SessionEnd.json` | `session-end` | session end, `other` |
| `PostToolUse.bash-worktree.json` | `post-tool-use` | shell tool use, counted as failed: the string response gives no exit status, and the docs do not say `PostToolUse` fires only on success |
| `PostToolUse.apply-patch.json` | `post-tool-use` | ignored: `apply_patch` is not mapped (one patch can touch several files, and its response is undocumented) |
| `SubagentStart.json`, `SubagentStop.json` | `subagent-start`, `subagent-stop` | subagent start and stop; the docs say the parent is `session_id`. Link direction unverified; no link is recorded |
| `PostCompact.json` | `post-compact` | compacted |
