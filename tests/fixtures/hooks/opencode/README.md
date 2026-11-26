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

## Fork probe (`fork/`)

A second, fully isolated pair of runs used a free model and no login, with the data directory in scratch as well:

```bash
XDG_DATA_HOME=<scratch>/oc-xdg-data XDG_STATE_HOME=<scratch>/oc-xdg-state OPENCODE_CONFIG_DIR=<scratch>/oc-config \
OPENCODE_DB=<scratch>/oc-xdg-data/opencode.db OPENCODE_DISABLE_AUTOUPDATE=1 OPENCODE_DISABLE_CLAUDE_CODE=1 \
opencode run --standalone --format json -m opencode/big-pickle "Reply with the single word: ok"
#   then, with the same environment:
opencode run --standalone --format json -m opencode/big-pickle --session <id from the first run> --fork "Reply with the single word: forked"
```

- `fork/session.hook.fork.json`: `ctx.session.hook("fork")` received only `{sessionID}`, and that ID is the **new** (forked) session.
- No `session.forked` event reached the subscription.
- In the database, `session_v2` holds the link: the new row has `fork_session_id` = the original session and an empty `parent_id`.
- This pair wrote nothing under the owner's `~/.local/share/opencode`.

## Resume and fork (P17, 2026-11-23)

The same isolation as the fork probe, with a capture plugin in a scratch `OPENCODE_CONFIG_DIR`, three `opencode run --standalone` runs on `opencode/big-pickle`: a base run, `--session <id>` (resume) and `--session <id> --fork`. No new files: every payload had a shape already captured here.
- **Resume:** the same `sessionID`, new `session.execution.started` and `.succeeded` events, and no `session.created`. The brot plugin therefore sends `session-created` for it again when its first tool runs; brot treats that as a session start and does not duplicate the session.
- **Fork:** only `ctx.session.hook("fork")` with the new `sessionID`, as in `fork/`; no `session.forked` event.

## Not captured, and why

| Event / case | Reason |
|---|---|
| Root `session.created` | Observed in both `opencode run --standalone` runs (the main run and the fork probe): the root session's `session.created` (`durable.seq: 0`) was not delivered; the first root-session event received had `durable.seq: 2`. The likely cause is that the session is created before the plugin's event subscription starts. A long-lived service may behave differently (unverified). |
| `session.forked` event | Not delivered in the fork probe (see `fork/` below), for the same apparent reason as the root `session.created`. |
| `session.deleted`, `session.execution.interrupted` | Not produced by a normal headless exit (observed in all three runs). |
| `session.compaction.*` | No compaction in a short run. |

## Side effects on the owner's state

Config checksums unchanged. OpenCode still wrote under `~/.local/share/opencode`, keyed by the throwaway repo's project ID (its root commit, `c2183f0f…`):
- `snapshot/c2183f0f2609a752a59cef6819570bcb662d34e1/` (a git snapshot store of the throwaway repo);
- `shell/c2183f0f2609a752a59cef6819570bcb662d34e1/sh_*.out` (four shell output files);
- `log/opencode.log` (appended).

Earlier, one `opencode models` call (to list model names) ran without `--standalone`. It listed providers that the scratch config does not define, so it most likely went through the owner's already-running background service (`opencode serve --service`, started before this capture). The real `~/.local/share/opencode/opencode.db` was written at that moment; the service may have written it on its own. The service was left running as found.

## Interactive `/clear` (P17, 2026-11-26)

`session.created.clear-root.json`: in the TUI (`opencode --standalone`, scratch config with a capture plugin), `/clear` delivered a new root `session.created` (no `parentID`) and nothing for the old session.
