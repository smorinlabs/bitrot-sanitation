# Muse hook fixtures

- **Harness version:** `muse --version` = `Muse Code 1.4.20 (1.4.20-R8619.1)`. Model: `muse-spark-1.3-contributor` (provider `meta`), `--reasoning-effort low`.
- **Captured:** 2026-11-14.
- **Payload delivery:** JSON on stdin of a `command` hook. No argv. The hook's direct parent is the `muse-bin-…` process. The agent shell and every hook get `MUSE_SESSION_ID` (the root session) and `MUSE_THREAD_ID` (the current thread: the child session inside a subagent).

## What `muse plugins hook test` does

`muse plugins hook test <plugin>:<hook> --fixture <path>` **replays a fixture you write**. It does not produce a real payload. The fixture is `{"event", "matcher_input", "cwd", "stdin"}`, and the hook receives `stdin` verbatim. This was verified with a sentinel field: `plugin-hook-test/fixture.json` was sent and `plugin-hook-test/received-stdin.json` is what the hook read, unchanged. The command is therefore a way to run fixtures through an installed plugin hook (useful for P04-TS02), not a way to capture them. Its useful output is the plugin hook's environment in `plugin-hook-test/received.env.json`: `MUSE_PLUGIN_ROOT`, `MUSE_PLUGIN_ID`, `MUSE_PLUGIN_DATA_DIR`, `PLUGIN_ROOT`, `PLUGIN_DATA`, `CLAUDE_PLUGIN_ROOT`, `CLAUDE_PLUGIN_DATA`.

Plugin setup for that test, fully isolated (`XDG_CONFIG_HOME` and `XDG_DATA_HOME` both under scratch, no login needed):

```bash
XDG_CONFIG_HOME=<scratch>/xdg-iso/config XDG_DATA_HOME=<scratch>/xdg-iso/data MUSE_NO_AUTO_UPDATE=1 MUSE_LOGIN=0 \
  muse plugins validate <plugin-dir> --json      # valid:true, diagnostics:[]
  muse plugins install  <plugin-dir> --json
  muse plugins approve  brot-capture --json
  muse plugins hook test brot-capture:post-tool-use --fixture <scratch>/muse-fixture-sentinel.json --json
```

The manifest is `.muse-plugin/plugin.json` with `capabilities.hooks[] = {id, event, command: [argv…], timeoutMs}`. The validator rejects two hooks that share one command source file (`reuses source … already used by`).

## Real session capture

Real payloads came from settings-style hooks passed for one run with `-c` (not persisted), so the owner's `settings.json` hooks and the `managed_hooks_path` (Orca) hooks were replaced for that run:

```bash
cd <scratch>/muse/repo   # throwaway git repo: one commit with existing.txt = "seed"
XDG_DATA_HOME=<scratch>/xdg-data-muse3 MUSE_NO_AUTO_UPDATE=1 \
muse exec --reasoning-effort low --max-model-steps 20 --user-input-auto-resolve \
  -c "hooks=<JSON: {Event: [{matcher:"", hooks:[{type:"command", command:"<capture> …"}]}]}>" \
  -c 'managed_hooks_path=null' --prompt-file <scratch>/prompt.txt
```

- `XDG_DATA_HOME` moved the session store, plugin cache and session index to scratch. The login stayed in the real `~/.config/muse/auth.json`; it was not copied.
- Default approval and sandbox settings were kept. The worktree was created inside the repo (`wt/x-fix`).
- Events declared: `SessionStart`, `SessionEnd`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `ToolUseStart`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`, `Stop`, `StopFailure`, `SessionFork`, `Notification`, `Interrupt`, `PostToolBatch`, `PermissionRequest`. `ToolUseStart` and `Interrupt` must be declared `"async": true` (startup warning otherwise); `Setup` is rejected as an unsupported event.
- The prompt asked for: `git worktree add wt/x-fix -b x-fix`; `false`; `write_file` of a new `notes.txt`; `write_file` over `existing.txt`; `env | grep … SESSION|THREAD …`; one subagent running `ls`.

A second, free run with `--provider echo` (no model, no tools) is in `echo-provider/`. It shows `model: "unknown"` and the same session-event shapes.

`echo-provider/SessionStart.resume.json` and `SessionEnd.resume.json` come from a third free run that resumed an earlier echo session headlessly: `muse exec --provider echo --session-id <existing session> …` with the same scratch `XDG_DATA_HOME`. It produced `SessionStart` with `source: "resume"` and the **same** `session_id`.

## Files

| File | Event | Notes |
|---|---|---|
| `SessionStart.json` | `SessionStart` | `source: "startup"`; `transcript_path: null` even with the session log on |
| `UserPromptSubmit.json` | `UserPromptSubmit` | `prompt` redacted |
| `PreToolUse.bash-worktree.json`, `ToolUseStart.bash-worktree.json` | pre-tool | One example each (brot installs no pre-tool hooks, FR-HOOK-16) |
| `PostToolUse.bash-worktree.json` | `PostToolUse` | `tool_name: "bash"`; `tool_input.command`, `tool_input.workdir`; **`tool_response` is a JSON-encoded string** holding `exit_code`, `output`, `terminal_status` |
| `PostToolUseFailure.bash-false.json` | `PostToolUseFailure` | `error` is a JSON-encoded string with `exit_code: 1`; `is_interrupt`, `duration_ms` |
| `PostToolUse.write-create.json` / `.write-update.json` | `PostToolUse` | `tool_name: "write_file"`; `tool_input.path` is **relative**; `tool_response` is an object `{filePath (absolute), structuredPatch}`. No create/update flag: a create shows `oldLines: 0` and only `+` lines |
| `PostToolUse.bash-env.json` | `PostToolUse` | Agent shell has `MUSE_SESSION_ID` and `MUSE_THREAD_ID` |
| `PostToolUse.workflow.json` | `PostToolUse` | The model delegated through the `workflow` tool (`host.agent(...)`) |
| `SubagentStart.delegated.json`, `SubagentStop.delegated.json` | subagent | **`session_id` equals `child_session_id` (the child)**; `subagent_id` is a UUID. The parent ID is only in the hook's environment, `MUSE_SESSION_ID` (see the `.env.json`) |
| `PostToolUse.bash-ls.json`, `PostToolUse.submit-result.json`, `PermissionRequest.submit-result.json` | inside the subagent | `session_id` is the child |
| `PostToolBatch.main.json`, `.subagent.json`, `.reminder.json` | `PostToolBatch` | The subagent batch carries `agent_id`, `agent_type: "workflow-subagent"` |
| `SubagentStart.reminder-*.json`, `SubagentStop.reminder-*.json`, `*.submit-reminder-decision.json` | subagent | Muse's built-in reminder observers (`skill-`, `todo-`, `goal-`, `verify-reminder`) fire subagent and tool hooks on every turn, with their own child `session_id`. In the real run, 7 `SubagentStart` matched 7 `SubagentStop`. In the echo-provider runs, 3 `SubagentStart` produced 12 and 15 `SubagentStop` |
| `Stop.json` | `Stop` | Fired twice in the real run |
| `SessionEnd.json` | `SessionEnd` | `reason: "other"` |

## Not captured, and why

| Event / case | Reason |
|---|---|
| `PreCompact`, `PostCompact` | No compaction in a short run; the echo provider ignores the `--context-compaction-*-threshold` flags. |
| `SessionStart source=fork/clear`, `SessionFork` | Fork and `/clear` are interactive (TUI). Resume was captured headlessly through `muse exec --session-id` (see above). |
| `StopFailure`, `Notification`, `Interrupt` | Not triggered by a successful headless run. |
| Plugin-delivered real payloads | Approving a plugin writes its approval under `XDG_CONFIG_HOME` (in the isolated capture: `settings.json` `runtime_capabilities."plugin:<id>:hook:<hook-id>"`, and no `trust.json`; P04-T05), so the plugin route needed an isolated config dir, which has no login. Real payloads were captured through `-c hooks=…` instead; plugin hooks are expected to get the same stdin plus the plugin variables above (unverified). |

## Side effects on the owner's state

None found: config checksums unchanged, and no file under `~/.config/muse` or `~/.local/share/muse` was newer than the pre-run marker.

## Interactive capture (P17, 2026-11-26)

Muse 1.4.25 TUI driven through Rex, with the same settings-hook capture (`-c hooks=…`, scratch `XDG_DATA_HOME`). `PostCompact.manual.json` (`/compact`: no `PreCompact`, no compaction `SessionStart`), `SessionEnd.before-clear.json` and `SessionStart.clear.json` (`/clear`: old ends `other`, new starts `clear`), `SessionStart.fork.json` (`/fork` fires no hook; the fork's first run starts with `source: fork`, no parent field).
