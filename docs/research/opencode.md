# OpenCode hook/event gap analysis for `brot`

**Version facts.**
- Local install: `opencode v2.2.7` (`~/.opencode/bin/opencode --version`).
- Latest docs at opencode.ai are **V2**. V1 docs are kept at /v1/docs/.
- V2 plugin code does not run V1 plugins; it is a different API (`Plugin.define({id, setup(ctx)})`, per https://opencode.ai/docs/build/plugins/migrate-v1.md).
- Source checked: `anomalyco/opencode` `dev`, commit 33aefad1 (cloned 2026-11-12). Plugin type files cited below are under `packages/plugin/src/effect/`.

**Mechanism.** Plugins are JS/TS that run in-process inside the OpenCode server. There are no shell hooks. A plugin has two ways to see activity:
- It registers typed hooks per domain: `ctx.tool.hook`, `ctx.session.hook`, `ctx.shell.hook`, `ctx.permission.hook`.
- It subscribes to the server event stream: `ctx.event.subscribe({types})`.
(https://opencode.ai/docs/build/plugins/server.md)

## Table

| Cap | Status | Event / hook | Key fields | Block / inject | Citation |
|---|---|---|---|---|---|
| C1 Session start | Partial (event only, no hook) | event `session.created` | `data`: `sessionID`, `projectID`, `location`, `subpath?`, `parentID?`, `slug`, `title?`, `agent?`, `model?`, `version`. No storage path and no "start source" field. | Observe only. Context can be injected separately via `session.hook("context")` (C9). | `packages/client/src/promise/generated/types.ts` (`SessionCreated`) |
| C2 Session end | Partial | events `session.execution.succeeded` / `.failed` (with `error`) / `.interrupted` (`reason`: user, shutdown, superseded, inactivity); `session.idle`; `session.deleted`. Plugin `setup` can return a cleanup function that runs on unload. | `data.sessionID` | Observe only. | `types.ts`; server.md "Lifecycle" |
| C3 Pre-tool block/rewrite | Supported | `ctx.tool.hook("execute.before")` | `tool`, `sessionID`, `agent`, `messageID`, `id`, `input` (mutable) | **Both.** Edit `input` to rewrite. Throw to reject: only `execute.before` has a failure channel (`Tool.Error`), and the docs example throws `Error`. | `plugin/src/effect/tool.ts`; migrate-v1.md |
| C4 Post-tool | Supported | `ctx.tool.hook("execute.after")` | `tool`, `sessionID`, `agent`, `messageID`, `id`, `input`. When `status:"completed"`, `result` is `{output?, content, metadata?}`. When `status:"error"`, `error`. | `result` is mutable, so output can be altered. This is not documented as model context injection. | `tool.ts`; `core/src/tool.ts` lines ~124-175 |
| C5 Subagent link | Supported (event + DB) | `session.created` carries `parentID`. The subagent tool sets `parentID: context.sessionID` on the child. | `parentID`. DB column `session_v2.parent_id`. No dedicated subagent-stop event found. Use the child's `session.execution.*`. | Observe only. | `types.ts`; `core/src/tool/plugin/subagent.ts` line ~183 |
| C6 Resume / fork | Supported for fork, Missing for resume | `ctx.session.hook("fork", ({sessionID}))` and event `session.forked` | Event `data`: `sessionID` (new), `parentID` (prior), `boundary`. The hook payload only exposes the new `sessionID`. Resume reuses the same session ID, so there is no "learns prior ID" event (inference, unverified). | Observe only. | server.md "Forks"; `types.ts` (`SessionForked`) |
| C7 Compaction | Supported | hook `session.hook("compaction")`; events `session.compaction.started` (`reason`: auto or manual), `.ended`, `.failed`. V1 equivalent: `experimental.session.compacting`. | Hook sees `messages`, `system`, `tools`, `options`. | **Modify and inject:** set `event.result={summary}` to skip the model call, or edit `system` and `messages`. | server.md "Model requests"; v1 docs |
| C8 Turn end / idle | Partial | events `session.idle`, `session.status`, `session.execution.*`, `session.step.ended` | `sessionID`, `status` | Observe only. Force-continue is **unverified**. Plugins can call `ctx.session.prompt` or `ctx.session.synthetic` to send a new message after an event. That is an API possibility, not a documented stop-hook. | `types.ts`; server.md "Sessions" |
| C9 Context injection | Supported | `ctx.session.hook("context")`; `"prompt"` for user input at admission; `ctx.session.instructions.entry.put({sessionID,key,value})` | `system[]`, `messages[]`, `tools`, `options`, `agent`, `model` | **Modify and inject.** `context` runs per agent model request and changes only the outgoing call, not history. | server.md "Model requests", "Prompt admission" |
| C10 Session env var in agent shell | **Missing** | `ctx.shell.hook("create.before")` can edit `env`, `cwd`, `command`, `timeout`, `shell` | The `ShellCreateBefore` type (`plugin/src/effect/shell.ts`) has **no `sessionID`**. Core sets only `TERM` and `OPENCODE_TERMINAL=1` (`core/src/shell.ts` ~lines 885-895). No `OPENCODE_SESSION_ID`-style variable turned up in my grep of core/cli source (grep may be incomplete). | Can modify `command` and `env` before a shell runs. | `plugin/src/effect/shell.ts`; `core/src/shell.ts` |
| C11 Storage | Supported | SQLite at `~/.local/share/opencode/opencode.db` (WAL). Path is `OPENCODE_DB`, or `opencode-<channel>.db` on non-default channels. A `storage/` directory also exists locally (what it holds is unverified). | Tables `session_v2` (`id`, `parent_id`, `fork_session_id`, `directory`, `project_id`, `slug`, `time_created`, ...), `session_message`, `event`, `project`, `worktree`. I checked this against the local DB schema. | Read-only for `brot`. | `cli/src/database-path.ts`; local `sqlite3 .schema` |
| C12 Crash detection | Missing | None found. Cleanup runs only on a normal plugin unload. A server-side `session.execution.interrupted` with `reason:"shutdown"` exists. PID info is not exposed to plugins. | none | Not applicable | `types.ts`; no PID in the plugin API (unverified beyond grep) |
| C13 Config / packaging | Supported | Config `plugins` array in `~/.config/opencode/opencode.jsonc`, `./opencode.jsonc`, `./.opencode/opencode.jsonc`. Auto-discovery of `.ts`/`.js` files and plugin package directories in `.opencode/plugins/`, and `~/.config/opencode/plugins/` globally (V1 docs). npm, git, or local directory entries. `{package, options}` form, with options read from `ctx.options`. CLI: `opencode plugin add\|list\|check\|update\|remove`. | Hooks are async-capable: callbacks return `Promise<void>\|void`. Tool `execute.before` is awaited before the tool runs (inferred from its failure channel). Transforms are synchronous. | n/a | opencode.ai/docs/plugins/; /docs/build/plugins.md; server.md |

## How a plugin shells out to `brot`
The plugin runs inside the server and the context has no Bun `$` helper. The migration table says "import and manage the process API your plugin uses" (migrate-v1.md). I verified nothing beyond that, so use Node `child_process`, assuming the runtime allows it:
- Spawn `brot register --harness opencode --session <id> ...` from `session.created`, `tool.execute.after`, and `session.forked` handlers.
- `tool.execute.after` is the signal to detect `git worktree add`, `gh pr create`, and cloud CLIs by inspecting `input` and `result`.
- The shell tool's exact name (`bash`?) and its `input` shape are **unverified**. Confirm against `packages/core/src/tool/`.

## Notable points and gaps for `brot`
- **Plugins are shared and long-lived.** They run in the server (`opencode service` exists), so there is one plugin instance for many sessions. `ctx.location` is the plugin's location, not each session's. Read `directory` from the session or event data (server.md "Context").
- **No per-session env tag.** `brot` cannot learn the session ID from inside a shell command. Workaround: the plugin could rewrite `command` in `execute.before`, or call `brot` itself with the known `sessionID`. A session-id env variable would be a new feature request.
- **`session.created` has no cwd-at-start or transcript path.** `data.location` and `subpath` give the directory, and the DB path is global.
- **Durable events.** Events carry `durable:{aggregateID, seq}`, so a catch-up read by `brot` from the `event` table after a crash is plausible. This is unverified as a supported contract.
- **Plugin storage.** `ctx.storage` offers durable JSON key-value storage scoped by plugin `id`.
- **V1 and V2 split.** V1 used `tool.execute.before/after`, `shell.env`, `event`, and `experimental.*` hooks. A plugin may export both `server()` for V1 and `setup()` for V2. Existing V1 users will not run V2 plugins.
- **Permission hook.** `ctx.permission.hook("evaluate")` can set `effect` to allow, ask, or deny, with `action` and `resources`. This is a second block point (server.md "Permissions").

## URLs consulted
- https://opencode.ai/docs/plugins/
- https://opencode.ai/docs/build/plugins.md
- https://opencode.ai/docs/build/plugins/server.md
- https://opencode.ai/docs/build/plugins/migrate-v1.md
- https://opencode.ai/v1/docs/plugins/
- https://opencode.ai/v1/docs/plugins.md
- https://opencode.ai/docs/api.md (404; the `/api` schema page was not retrievable)
- https://github.com/anomalyco/opencode (commit 33aefad1, files: `packages/plugin/src/effect/tool.ts`, `shell.ts`; `packages/core/src/tool.ts`, `shell.ts`, `tool/plugin/subagent.ts`, `plugin/hooks.ts`; `packages/client/src/promise/generated/types.ts`; `packages/cli/src/database-path.ts`)
