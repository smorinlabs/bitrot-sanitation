# OpenCode plugin fixtures

- **Harness version:** `opencode --version` = `v2.3.0`. Model: `cerebras/gpt-oss-120b`.
- **Captured:** 2026-11-14, one `opencode run` run.
- **Delivery:** OpenCode has no stdin/command hooks. A V2 server plugin runs in-process and receives JavaScript objects. These files are those objects serialized with `JSON.stringify`. **They are not what `brot hook opencode <event>` will receive**: the T4 plugin defines that payload when it shells out to `brot`. Use these files to design the T4 plugin's mapping and its JSON to `brot`.
- `.env.json` files here hold only the plugin process's `pid`/`ppid` and the capture channel.

## Isolated setup

```bash
cd <scratch>/opencode/repo   # throwaway git repo: one commit with existing.txt = "seed"
OPENCODE_CONFIG_DIR=<scratch>/oc-config \      # replaces ~/.config/opencode: no owner plugins, no owner config
OPENCODE_DB=<scratch>/oc-data/opencode.db \     # session database in scratch
OPENCODE_DISABLE_AUTOUPDATE=1 OPENCODE_DISABLE_CLAUDE_CODE=1 \
opencode run --standalone --archived --format json -m cerebras/gpt-oss-120b "<prompt>"
```

- `--standalone` runs a private server instead of attaching to the owner's background service.
- The login stayed in the real `~/.local/share/opencode/auth.json`; it was not copied.
- The plugin is `oc-config/plugins/brot-capture.js`, auto-discovered from the config dir's `plugins/` folder. It default-exports `{ id, async setup(ctx) }` (no `@opencode/plugin` import needed) and registers:
  - `ctx.event.subscribe()` (all event types; streaming `*.delta` events recorded as type only);
  - `ctx.tool.hook("execute.before")` and `ctx.tool.hook("execute.after")`;
  - `ctx.session.hook("fork")`;
  - `ctx.shell.hook("create.before")`.
- The prompt was the same as for the other harnesses: `git worktree add wt/x-fix -b x-fix`; `false`; `write` a new `notes.txt`; `write` over `existing.txt`; `env | grep …`; one subagent running `ls`.

## Files

| File | Source | Notes |
|---|---|---|
| `plugin-setup-context.json` | `setup(ctx)` | Keys of `ctx`, `ctx.session`, `ctx.tool`, `ctx.shell`, and `ctx.location` |
| `session.created.json` | event | **The subagent's** session: `data.parentID` is the parent session. The root session's `session.created` was not delivered (see below) |
| `session.execution.started.json`, `session.execution.succeeded.json` | event | `data.sessionID` only |
| `session.renamed.json`, `session.instructions.updated.json`, `session.inbox.*.json`, `session.step.*.json`, `session.text.*.json`, `session.reasoning.*.json`, `session.tool.*.json` | event | Every event carries `durable: {aggregateID, seq, version}`; text fields redacted |
| `shell.created.json`, `shell.exited.json` | event | `data.info.pid` is the shell's PID; `data.info.metadata.sessionID` |
| `location.shutdown.json` | event | Last event before the process exited. No `session.deleted` and no `session.execution.interrupted` with `reason: "shutdown"` were sent |
| `vcs.branch.updated.json` | event | |
| `tool.execute.before.shell-*.json`, `tool.execute.after.shell-*.json` | tool hook | `tool: "shell"` (not `bash`); `sessionID`, `agent`, `messageID`, `id`, `input.command`, `input.workdir`. After: `status`, `result.output.{output, exitCode}`, `result.metadata.exit` |
| `tool.execute.after.shell-false.json` | tool hook | A non-zero exit is still `status: "completed"`, with `exitCode: 1` |
| `tool.execute.after.write-create.json` / `.write-update.json` | tool hook | `tool: "write"`, `input.path` relative. Create vs. overwrite only in the text: `"Created file successfully: …"` vs `"Wrote file successfully: …"` |
| `tool.execute.after.shell-env.json` | tool hook | The agent shell has **`OPENCODE_SESSION_ID=<sessionID>`** set by OpenCode itself |
| `tool.execute.*.subagent.json` | tool hook | `tool: "subagent"`; the after-result holds the child `sessionID`, and the child runs in the background |
| `tool.execute.*.shell-ls-subagent.json` | tool hook | Tool call inside the child: `sessionID` is the child, `agent: "general"` |
| `shell.create.before.json` | shell hook | `{command, cwd, timeout, shell, env}`, with **no `sessionID`**. `env` was reduced to its variable **names** (the real object holds the full process environment, including credentials) |

## Not captured, and why

| Event / case | Reason |
|---|---|
| Root `session.created` | Under `opencode run --standalone` the root session is created before the plugin's event subscription starts. The first root-session event received has `durable.seq: 3`. A long-lived service may behave differently (unverified). |
| `session.forked`, `session.hook("fork")` | `opencode run --fork` needs an existing session; not run, to keep runs few. |
| `session.deleted`, `session.execution.interrupted` | Not produced by a normal headless exit. |
| `session.compaction.*` | No compaction in a short run. |

## Side effects on the owner's state

Config checksums unchanged. OpenCode still wrote under `~/.local/share/opencode`, keyed by the throwaway repo's project ID (its root commit, `c2183f0f…`):
- `snapshot/c2183f0f2609a752a59cef6819570bcb662d34e1/` (a git snapshot store of the throwaway repo);
- `shell/c2183f0f2609a752a59cef6819570bcb662d34e1/sh_*.out` (four shell output files);
- `log/opencode.log` (appended).
