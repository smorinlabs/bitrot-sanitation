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

## OpenCode v2.5.1 parity capture (2026-12-17)

Captured on `opencode v2.5.1` in a fully isolated scratch `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME`, `XDG_STATE_HOME`, and `OPENCODE_CONFIG_DIR` (zero writes to `~/.config/opencode/` or `~/.local/share/opencode/`):

| File | Source | Notes |
|---|---|---|
| `session.created.root-v251.json` | event (server API) | Root `session.created` (`version: "2.5.1"`, no `parentID`, `location.directory` set) |
| `session.deleted.json` | event (`ctx.session.remove`) | Real `session.deleted` payload (`data.sessionID`), closing the previously uncaptured gap in `docs/hook-contract.md` §6 |
| `session.execution.interrupted.user.json` | event (`ctx.session.interrupt`, tools disabled) | Real `session.execution.interrupted` payload (`data.sessionID`, `data.reason: "user"`). On `SIGTERM` mid-execution in `opencode run --standalone`, `v2.5.1` sets `session_v2.time_suspended` and delivers `location.shutdown` instead of `reason: "shutdown"` |
| `session.compaction.started.json`, `session.compaction.ended.json` | events (`ctx.session.compact`, tools disabled) | Real compaction payloads (`location.directory`, `data.sessionID`, `data.reason: "manual"`; summary text redacted) |
| `tool.execute.before.shell-v251.json`, `tool.execute.after.shell-env-v251.json` | tool hooks | `v2.5.1` adds `info` and `codemode: false`, omits `input.workdir` when default (making the plugin's `directory` field essential), and officially documents and exports `OPENCODE_SESSION_ID` in the shell tool |
| `session.tool.failed.guard-deny-v251.json` | event (`execute.before` throw) | Confirms throwing `Error` in `tool.execute.before` blocks command execution (`executed: false`) and returns the guard reason in `data.error.message` |

Additional `v2.5.1` probes (recorded in `docs/research/opencode.md`, not fixture files):
- **Fork (`ctx.session.get`):** inside `ctx.session.hook("fork")` (tools disabled), `await ctx.session.get({ sessionID })` returned `fork.sessionID` (the exact parent session ID) and `location.directory`, enabling live `forkedFrom` links without touching SQLite.
- **Context injection (`ctx.session.hook("context")`):** `e.sessionID` is set and every entry in `e.system` is `{ type: "text", text }`.
- **Plugin packaging (`opencode plugin add`):** local `git+file://…#main::path:plugins/brot/opencode` installed cleanly to `$XDG_CACHE_HOME/opencode/npm/<slug>/<timestamp>/node_modules/<pkg>/` with wrapper `package.json` `"dependencies"` and added the specifier to `opencode.json` `"plugins"`. Auto-discovered package directories under `<config>/plugins/<dir>/` and local directory entries in `opencode.jsonc` also loaded.
- **Database side files:** `opencode.db-wal` (0 B) and `opencode.db-shm` (32 KiB) remained on disk even after a clean `opencode run --standalone` exit.

