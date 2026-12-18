# P04 hook payloads: what each harness actually sends

**Purpose.** This note records the hook payloads captured for P04-TS01 (FR-HOOK-10, design §18 V4). For each harness it states where every field `brot` needs actually lives. It then lists each place where design §10 disagrees with the capture. Fixtures are in `tests/fixtures/hooks/<harness>/`, and each directory's README gives the exact commands.

**Date and versions (2026-11-14).**

| Harness | Version | Result |
|---|---|---|
| Claude Code | `2.1.325` | Captured: session, tool, failure, subagent and stop events |
| Muse | `Muse Code 1.4.20 (1.4.20-R8619.1)` | Captured: session, tool, failure, subagent, batch and stop events |
| OpenCode | `v2.3.0` → **`v2.5.1`** | `v2.3.0` captured plugin events, tool/shell hooks, and the fork hook. **Follow-up capture on `v2.5.1` (2026-12-17)** closed the remaining gaps: root `session.created`, `session.deleted`, `session.execution.interrupted` (`reason: "user"`), `session.compaction.started`/`.ended`, `tool.execute.before` live guard block (`executed: false`), `session.hook("context")` (`e.system` `{type:"text",text}`), and `ctx.session.get` returning `fork.sessionID` + `location.directory` inside the fork hook (`tests/fixtures/hooks/opencode/README.md`, `docs/research/opencode.md`) |
| Codex | `codex-cli 0.169.0` | **Captured 2026-11-18** (one `codex exec` run with `--dangerously-bypass-hook-trust`, owner-approved): session, prompt, tool and stop events. Subagents, compaction, resume and fork captured 2026-11-23 on codex-cli 0.171.0 (P17; subagent `session_id` is the parent, so brot links them); `/clear` not reached |

**Evidence labels used in the tables.**
- **captured**: seen in a fixture from this capture.
- **docs**: stated by the tool's documentation or its embedded help, not seen in a capture.
- **unknown**: neither.

All four harnesses got the same prompt in a throwaway git repository:
1. `git worktree add wt/x-fix -b x-fix`;
2. `false`;
3. a file-write tool call creating `notes.txt`;
4. a file-write tool call overwriting `existing.txt`;
5. `env | grep` for session variables;
6. one subagent running `ls`.

---

## 1. Claude Code 2.1.325

**Declaration.** A `hooks` object in a settings file: `{"hooks": {"<Event>": [{"matcher": "", "hooks": [{"type": "command", "command": "…"}]}]}}`. The capture used `--settings <file> --setting-sources project`. A T4 plugin uses `hooks/hooks.json` with the same shape (docs).
**Arrival.** JSON on stdin. No argv. The hook's environment holds `CLAUDE_CODE_SESSION_ID`, `CLAUDE_PROJECT_DIR`, `CLAUDE_CODE_CHILD_SESSION=1` and `CLAUDE_CODE_SESSION_ATTENDED=0`. The hook's direct parent process is `claude` (captured).

| Event (harness name) | Captured | Fixture |
|---|---|---|
| `SessionStart` | yes, `source: "startup"` | `SessionStart.json` |
| `UserPromptSubmit` | yes | `UserPromptSubmit.json` |
| `PostToolUse` | yes: `Bash`, `Write` (create and update), `Read`, `Agent`, and `Bash` inside a subagent | `PostToolUse.*.json` |
| `PostToolUseFailure` | yes, `Bash` exit 1 | `PostToolUseFailure.bash-false.json` |
| `SubagentStart`, `SubagentStop` | yes | `Subagent*.delegated.json` |
| `Stop` | yes | `Stop.json` |
| `SessionEnd` | yes, `reason: "other"` | `SessionEnd.json` |
| `PreCompact`, `PostCompact`, `SessionStart source=compact/clear/resume/fork` | no: they need an interactive or persisted session | n/a |

| Field `brot` needs | Location | Evidence |
|---|---|---|
| Session ID | `session_id` (every event). It matches `CLAUDE_CODE_SESSION_ID` in hooks and in the agent shell | captured |
| cwd | `cwd` | captured |
| Transcript path | `transcript_path` (absolute, under `~/.claude/projects/<slug>/<session>.jsonl`). The subagent's is in `SubagentStop.agent_transcript_path` | captured |
| Tool name | `tool_name`: `Bash`, `Write`, `Read`, `Agent` | captured |
| Shell command | `tool_input.command` | captured |
| File path | `tool_input.file_path` (absolute) | captured |
| Tool response | `tool_response` is an **object**. Bash: `{stdout, stderr, interrupted, isImage, noOutputExpected}`. Write: `{type, filePath, content, structuredPatch, originalFile, userModified}` | captured |
| Create vs. edit (V3) | `tool_response.type` is `"create"` (with `originalFile: null`) or `"update"` | captured |
| Failure | `PostToolUseFailure` with `error: "Exit code 1"`, `is_interrupt`, `duration_ms`, and no `tool_response` | captured |
| Parent / child link | `SubagentStart`/`SubagentStop`: `session_id` is the **parent**, `agent_id` is the child, plus `agent_type`. Tool hooks inside the subagent carry the parent `session_id` and add `agent_id` and `agent_type` | captured |
| Fork / previous session | no field | docs (research/claude-code.md) |
| Session-start source | `SessionStart.source` | captured (`startup` only) |
| PID | No payload field. The hook's parent PID is the `claude` process, with no intermediate shell | captured |
| Plugin root | `CLAUDE_PLUGIN_ROOT` for plugin hooks | docs (not exercised: the hooks came from `--settings`) |

Other observations (captured):
- `SessionStart` has only `session_id`, `transcript_path`, `cwd`, `hook_event_name` and `source`. It has no `model` and no `permission_mode`.
- Every event after `SessionStart` carries `prompt_id`. Tool and stop events carry `effort: {level}`.
- The subagent tool is named `Agent`.

---

## 2. Muse 1.4.20

**Declaration.**
- **Settings:** a `hooks` key in `settings.json` with the Claude Code shape. The capture passed it for one run with `-c hooks=<json>` and `-c managed_hooks_path=null`.
- **Plugin:** `.muse-plugin/plugin.json`, `capabilities.hooks[] = {id, event, command: [argv…], timeoutMs?, statusMessage?}`. Install with `muse plugins install`, then approve with `muse plugins approve <id>` before the hook runs (docs, verified in an isolated config).
- **Constraints:**
  - `ToolUseStart` and `Interrupt` must be `async: true`.
  - `Setup` is rejected as an unsupported event.
  - Two plugin hooks may not share one command source file.

**Arrival.** JSON on stdin. No argv. The hook's environment holds:
- `MUSE_SESSION_ID`: the root session;
- `MUSE_THREAD_ID`: the current thread, which is the child session inside a subagent.

Plugin hooks also get `MUSE_PLUGIN_ROOT`, `MUSE_PLUGIN_ID`, `MUSE_PLUGIN_DATA_DIR`, `PLUGIN_ROOT`, `PLUGIN_DATA`, `CLAUDE_PLUGIN_ROOT` and `CLAUDE_PLUGIN_DATA` (captured through `muse plugins hook test`). The hook's direct parent is the `muse-bin-…` process.

**`muse plugins hook test` replays, it does not capture.** It takes `--fixture` = `{event, matcher_input, cwd, stdin}` and pipes `stdin` to the hook verbatim. This was verified with a sentinel field. Real payloads therefore came from a real `muse exec` session.

| Event (harness name) | Captured | Fixture |
|---|---|---|
| `SessionStart` | yes, `source: "startup"` | `SessionStart.json` |
| `UserPromptSubmit` | yes | `UserPromptSubmit.json` |
| `PreToolUse`, `ToolUseStart`, `PermissionRequest` | yes (one example each) | `PreToolUse.bash-worktree.json` and the others |
| `PostToolUse` | yes: `bash`, `write_file` (create and update), `workflow`, and the subagent's `bash` and `submit_result` | `PostToolUse.*.json` |
| `PostToolUseFailure` | yes, `bash` exit 1 | `PostToolUseFailure.bash-false.json` |
| `PostToolBatch` | yes | `PostToolBatch.*.json` |
| `SubagentStart`, `SubagentStop` | yes: the delegated subagent and four built-in reminder observers | `Subagent*.json` |
| `Stop` | yes (twice in one run) | `Stop.json` |
| `SessionEnd` | yes, `reason: "other"` | `SessionEnd.json` |
| `SessionStart source=resume` | yes (echo provider, `muse exec --session-id <existing>`): same `session_id` | `echo-provider/SessionStart.resume.json` |
| `PreCompact`, `PostCompact`, `SessionFork`, `StopFailure`, `Notification`, `Interrupt`; `SessionStart source=fork/clear` | no: fork and `/clear` are interactive, and no compaction happened | n/a |

| Field `brot` needs | Location | Evidence |
|---|---|---|
| Session ID | `session_id`. In the main thread it equals `MUSE_SESSION_ID`. **Inside a subagent it is the child's ID** | captured |
| cwd | `cwd` | captured |
| Transcript path | `transcript_path` is **`null`** in every event, including with the session log on. The log is at `$XDG_DATA_HOME/muse/sessions/YYYY/MM/DD/<session>/` | captured |
| Tool name | `tool_name`: `bash`, `write_file`, `workflow`, `submit_result`, `submit_reminder_decision` (lowercase) | captured |
| Shell command | `tool_input.command`, plus `tool_input.workdir` and `tool_input.description` | captured |
| File path | `tool_input.path` is **relative**. `tool_response.filePath` is absolute | captured |
| Tool response | Bash: `tool_response` is a **JSON-encoded string** holding `exit_code`, `output`, `terminal_status`. `write_file`: an object `{filePath, structuredPatch}` | captured |
| Create vs. edit | No flag. A create shows a `structuredPatch` hunk with `oldLines: 0` and only `+` lines; an update shows `-` lines | captured |
| Failure | `PostToolUseFailure`: `tool_response` absent, `error` is a JSON-encoded string with `exit_code`, plus `is_interrupt` and `duration_ms` | captured |
| Parent / child link | `SubagentStart`/`SubagentStop`: `session_id` = `child_session_id` = the child; `subagent_id` is a UUID for a delegated subagent or a name such as `skill-reminder`. **No `parent_session_id` field.** The parent is only in the hook process's `MUSE_SESSION_ID` | captured |
| Fork / previous session | Resume keeps the same `session_id` with `source: "resume"` (captured). Fork not exercised | captured (resume) / unknown (fork) |
| Session-start source | `SessionStart.source` | captured (`startup` only) |
| PID | No payload field. The hook's parent PID is `muse-bin-…`, with no intermediate shell | captured |
| Plugin root | `MUSE_PLUGIN_ROOT`, `PLUGIN_ROOT`, `CLAUDE_PLUGIN_ROOT` | captured (hook test) |

Other observations (captured):
- Every event carries `model`, `model_provider` and `permission_mode`. Turn-scoped events carry `turn_id`.
- The built-in reminder observers (`skill-reminder`, `todo-reminder`, `goal-reminder`, `verify-reminder`) fire `SubagentStart`/`SubagentStop` and tool hooks on every turn, each with its own child `session_id`. In the echo-provider run, 3 `SubagentStart` produced 12–15 `SubagentStop`.
- The model delegated through the `workflow` tool. Its `PostToolUse` response is launch metadata, not the subagent's result.

---

## 3. OpenCode 2.3.0

**Declaration.** A V2 server plugin file. The capture auto-discovered it from `<config dir>/plugins/brot-capture.js`, with `OPENCODE_CONFIG_DIR` pointing at scratch. The file default-exports `{ id, async setup(ctx) }`. The `plugins` array in `opencode.json(c)` is the documented alternative (docs).

**Arrival.** In-process JavaScript objects; there is no stdin hook. The plugin used:
- `ctx.event.subscribe()`;
- `ctx.tool.hook("execute.before" | "execute.after")`;
- `ctx.shell.hook("create.before")`;
- `ctx.session.hook("fork")`.

These fixtures are therefore **inputs to the T4 plugin**, not the payload `brot hook opencode …` will read. T4 defines that payload.

| Event / hook (harness name) | Captured | Fixture |
|---|---|---|
| `session.created` | child session only (`parentID` set). **Root session's was not delivered** | `session.created.json` |
| `session.execution.started` / `.succeeded` | yes | `session.execution.*.json` |
| `session.renamed`, `session.step.*`, `session.text.*`, `session.reasoning.*`, `session.tool.*`, `session.inbox.*`, `session.instructions.updated` | yes | same names |
| `shell.created`, `shell.exited` | yes | same names |
| `location.shutdown` | yes; the last event before exit | `location.shutdown.json` |
| `tool.execute.before` / `.after` | yes: `shell`, `write` (create and update), `subagent`, and `shell` inside the child | `tool.execute.*.json` |
| `shell.create.before` | yes | `shell.create.before.json` (env reduced to names) |
| `session.hook("fork")` | yes: `{sessionID}` = the **new** session | `fork/session.hook.fork.json` |
| `session.forked`, `session.deleted`, `session.execution.interrupted`, `session.compaction.*` | no (not delivered or not triggered) | n/a |

| Field `brot` needs | Location | Evidence |
|---|---|---|
| Session ID | `data.sessionID` (events); `sessionID` (tool hooks). **The agent shell has `OPENCODE_SESSION_ID=<sessionID>` set by OpenCode** | captured |
| cwd | `location.directory` (events); `input.workdir` (shell tool); `cwd` (`shell.create.before`) | captured |
| Transcript path | none; sessions are rows in the SQLite DB (`OPENCODE_DB` relocates it) | captured (DB written to scratch) |
| Tool name | `tool`: `shell`, `write`, `subagent` | captured |
| Shell command | `input.command` | captured |
| File path | `input.path` (relative) | captured |
| Tool response | `result.output` is `{output, exitCode, wallTimeSeconds}` for `shell` and a string for `write`; `result.metadata.exit` | captured |
| Create vs. edit | only the text: `"Created file successfully: …"` vs `"Wrote file successfully: …"` | captured |
| Failure | a non-zero exit is still `status: "completed"`, with `exitCode: 1` | captured |
| Parent / child link | `session.created.data.parentID` on the child; the `subagent` tool result holds the child `sessionID` | captured |
| Fork link | Not in any delivered event. The fork hook has only the new ID. The DB row `session_v2.fork_session_id` holds the original (`parent_id` stays empty) | captured (fork probe) |
| Session-start source | none; inferred from `parentID` (FR-HOOK-11) | captured (child only) |
| PID | the plugin's `process.pid` is the OpenCode server; `shell.created.data.info.pid` is each shell | captured |
| Session ID in `shell.create.before` | absent | captured |

---

## 4. Codex 0.169.0

One run was captured on 2026-11-18 (model `gpt-6.2-sol`), with `--dangerously-bypass-hook-trust` approved by the owner; the owner's `~/.codex/config.toml` and `~/.codex/hooks.json` checksums were unchanged afterwards. Fixtures: `tests/fixtures/hooks/codex/`. Rows marked "captured" were checked against it; the others still rest on the documentation.

**Declaration.** `hooks.json` or inline `[hooks]` in `config.toml`, as `[[hooks.<Event>]]` with `matcher` and `[[hooks.<Event>.hooks]]` `{type="command", command, timeout}` (docs). Non-managed hooks run only after their definition hash is trusted in `config.toml` `[hooks.state."…"]`, or with `--dangerously-bypass-hook-trust` for one invocation (docs).
**Arrival.** JSON on stdin (docs). The plugin variables are `PLUGIN_ROOT`, `PLUGIN_DATA`, `CLAUDE_PLUGIN_ROOT` and `CLAUDE_PLUGIN_DATA` (docs).

| Field `brot` needs | Location | Evidence |
|---|---|---|
| Session ID | `session_id`; `CODEX_THREAD_ID` in the agent shell, not in the hook's environment | captured |
| cwd, transcript path | `cwd` (the directory from before the command), `transcript_path` (null) | captured |
| Tool name / input | `tool_name`; `tool_input.command` for `Bash` (file writes also went through `Bash`; `apply_patch` was not used) | captured (`Bash`) |
| Tool response | `Bash`: the output as a plain string, no exit status; `apply_patch`: not seen | captured (`Bash`) |
| Failure | `false` produced an ordinary `PostToolUse` with `tool_response: ""`; no `PostToolUseFailure` fired | captured |
| Parent / child link | `SubagentStart`/`SubagentStop`: `agent_id`, `agent_type`; `session_id` is the parent | docs |
| Fork link | rollout `session_meta.forked_from_id` | docs (source; JSON key unverified) |
| Session-start source | `SessionStart.source` (`startup`) | captured |
| `SessionEnd` reason | `other` | captured |
| `/clear` event order (V2), env pass-through (V5), PID parent (V8) | — | unknown |

### Codex: owner steps

Done for the non-interactive events: the owner chose Option A, and the run is above. Still open: subagent events, compaction and `/clear` (V2), which need an interactive session. The options as they were offered:

- **Option A (recommended): allow `--dangerously-bypass-hook-trust` for one capture run.** The command is in `tests/fixtures/hooks/codex/README.md`. It writes no config; only hook trust is skipped, for that one invocation. A run with `--ignore-user-config` has not been shown to skip the owner's `~/.codex/hooks.json`. So run it once with a `PATH` shim that logs calls to `bash` and `rex`, and confirm that the owner's hooks do not fire.
- **Option B: a separate Codex login in an isolated home.** The owner runs `CODEX_HOME=<scratch>/codex-home codex login`. Hook trust can then persist into that scratch `config.toml`, through `/hooks` in an interactive session. This leaves `~/.codex` untouched, but it creates a second stored credential.

Either option also needs an interactive session for `/clear`, to close V2 (event order and same-PID).

### Owner steps for the other uncaptured events

These all need an interactive TUI session, or session persistence in the owner's real home; both are owner decisions. The capture script is `<scratch>/bin/capture.py`, where `<scratch>` is the capture session's scratch directory (its absolute path was given in the capture report). It lives in a scratch directory that can be cleared, so copy it out first if it is needed later.

| Harness | Events still owed | How |
|---|---|---|
| Claude Code | **Captured 2026-11-23 (P17)**, headless: `/clear` (`SessionEnd reason=clear`, then `SessionStart source=clear`), `PreCompact`/`PostCompact` (`trigger: manual`), `SessionStart source=compact/resume/fork`. See `tests/fixtures/hooks/claude-code/README.md` | Nothing left |
| Muse | `SessionFork`, `SessionStart source=fork/clear`, `PreCompact`/`PostCompact` | Run `XDG_DATA_HOME=<scratch>/xdg-data-muse3 muse -c "hooks=$(cat <scratch>/muse-hooks.json)" -c managed_hooks_path=null` in the throwaway repo, then use `/clear`, `/compact` and the fork action in the TUI. |
| OpenCode | `session.deleted`, `session.execution.interrupted`, `session.compaction.*`; root `session.created` under a long-lived service | With the fully isolated environment from the fork probe, run `opencode` (TUI, `--standalone`): interrupt a running turn, compact, and delete the session. A free `opencode/*` model needs no login. |

---

## 5. Disagreements with design §10 (and the requirements it cites)

Each row compares design §10 (or the requirement it cites) with what this capture showed.

| # | Design says | Capture shows | Effect on P04 |
|---|---|---|---|
| D1 | V4 / FR-HOOK-10 / P04-TS01: capture Muse payloads "via `muse plugins hook test`". | `hook test` pipes a fixture you write to the hook unchanged (sentinel test). It cannot capture a payload. | Real Muse fixtures come from a real session (done). `hook test` stays useful for running fixtures through the T4 plugin's installed hook in P04-TS02. FR-HOOK-10 wording should change. |
| D2 | §10.3 Muse row: "same as Claude Code"; `spawned` from `parent_session_id` ❓. | No `parent_session_id` field. In `SubagentStart`/`SubagentStop`, `session_id` is the **child** (`= child_session_id`), the opposite of Claude Code, where `session_id` is the parent. The parent is only in the hook's environment, `MUSE_SESSION_ID`. | The Muse adapter cannot reuse the Claude Code mapping. Parent = `$MUSE_SESSION_ID` of the hook process (or the session that issued the `workflow` call); child = `child_session_id`. §10.2 says "inside `brot hook` … the environment is ignored", so it needs an exception for Muse subagent events. |
| D3 | §10.3 Muse: subagent events map to `spawned` links. | Muse's built-in reminder observers fire `SubagentStart`/`SubagentStop` and tool hooks every turn, each with its own child session ID. The real run had 7 starts and 7 stops for one delegated subagent. The two echo-provider runs had 3 starts and 12 and 15 stops. | Without a filter, `brot` would register dozens of `spawned` sessions per conversation, and repeated `SubagentStop` per child. Filter `subagent_id` ending in `-reminder`, and make `SubagentStop` idempotent. |
| D4 | §10.3: Muse tool events are "same as Claude Code". | Tool names are lowercase (`bash`, `write_file`). Bash `tool_response` is a JSON-encoded **string**. Failure `error` is a JSON string. `write_file` `tool_input.path` is relative. Tool calls inside a subagent carry the child `session_id`. | A separate Muse tool parser. Decode `tool_response` when it is a string. Resolve `path` against `cwd`, or use `tool_response.filePath`. |
| D5 | §10.3 recognizers: "New file, not an edit" from the tool response where reported; Claude Code `Write` field ❓ (V3). | **V3 closed:** Claude Code `tool_response.type` is `"create"` / `"update"`. Muse has no flag; `structuredPatch` with `oldLines: 0` implies a create (it is ambiguous for an empty existing file). OpenCode only has the result text `Created file…` vs `Wrote file…`. | Claude Code: enable the file recognizer on `type == "create"`. Muse and OpenCode: per the "no guessing" rule, register nothing, or accept the weaker signal by decision. |
| D6 | §10.4 liveness uses transcript mtime; §10.1 implies `transcript_path` is available. | Muse sends `transcript_path: null` in every event. | The Muse transcript must be located from the session store (`$XDG_DATA_HOME/muse/sessions/…/<session>/`), or Muse liveness relies on the PID and `muse sessions --json` only. |
| D7 | FR-HOOK-4 / §10.3 / §15: OpenCode has no session variable, so the T4 plugin prefixes `BROT_SESSION=opencode:<id> ` in `execute.before`. §10.2 resolver order lists no OpenCode variable. | OpenCode 2.3.0 sets `OPENCODE_SESSION_ID=<sessionID>` in the agent shell itself (captured; the binary sets it in the shell tool's environment). `shell.create.before` still has no `sessionID`. | The prefix is redundant on 2.3.0+. Add `OPENCODE_SESSION_ID` to the §10.2 resolver order. Keep the prefix only for older OpenCode versions, or drop the attribution-only `execute.before` exception from FR-HOOK-19. |
| D8 | FR-HOOK-11 / §10.3: SessionStart from `session.created`. | Observed in both `opencode run --standalone` runs that started a new session: the root session's `session.created` (`seq: 0`) was not delivered to the plugin, and the first root event had `durable.seq: 2`. Only the subagent's `session.created` arrived. A long-lived service was not tested. | The T4 plugin needs a fallback, such as registering on the first event or tool hook for an unknown `sessionID` (that matches §10.2's auto-create), or reading `ctx.session.list` at setup. |
| D9 | FR-HOOK-12 / §10.3: session end from `session.deleted` or `session.execution.interrupted` with `reason: "shutdown"`. | In all three `opencode run` runs, a normal exit sent neither, only `session.execution.succeeded` and `location.shutdown` (with no `sessionID`). | For one-shot runs, session-end never fires. Map `location.shutdown` (or plugin cleanup) to an end for the sessions seen, or leave it to liveness. A decision is needed. |
| D10 | §10.3 recognizers match "the Bash command". | The OpenCode shell tool is named `shell`. A failing command is `status: "completed"` with `result.output.exitCode: 1`, not `status: "error"`. | The OpenCode mapping keys on `tool == "shell"` and uses `exitCode` for `failed`. |
| D11 | §10.4: the hook's parent, or its grandparent through a shell, is the harness (V8, "inferred"). | Claude Code: the parent is `claude`. Muse: the parent is `muse-bin-…`. Neither has a shell in between. OpenCode: no hook process; the plugin's `process.pid` is the server, and `shell.created` reports shell PIDs. Codex: unknown. | V8 is confirmed for Claude Code and Muse, for the simple command strings used here. Keep the §10.4 shell step-up: a hook command that the harness runs through a shell (for example one with pipes) may still have a shell parent. The Muse binary name is versioned (`muse-bin-1.4.20-R8619.1`), so "known harness binary" must match the `muse-bin-` prefix. |
| D12 | §10.2: a `--session`-less `brot` call in the agent shell attributes via `MUSE_SESSION_ID`. | Inside a Muse subagent, the shell's `MUSE_SESSION_ID` is still the **root** session; `MUSE_THREAD_ID` is the child. | Objects created by a Muse subagent attribute to the root unless `MUSE_THREAD_ID` is preferred. Pick one and document it. |
| D13 | §10.3 Claude Code: the subagent tool. | The subagent tool's `tool_name` is `Agent` (not `Task`). Tool hooks inside a subagent keep the parent `session_id` and add `agent_id`. | Matches the design's link rule; only the tool name is new. |
| D14 | research/claude-code.md: common fields include `permission_mode`; `SessionStart` has optional `model`. | `SessionStart` (2.1.325, `-p`) carries only `session_id`, `transcript_path`, `cwd`, `hook_event_name`, `source`. | The adapter must not require `permission_mode` or `model`. |
| D15 | §10.3 Codex row (all events), V2, V5. | Captured 2026-11-18: no exit status in `tool_response`, and no `PostToolUseFailure` for a failing command. | The adapter counts every Codex command as succeeded unless a non-zero `exit_code` is given (owner decision, option A). Subagents, compaction, resume and fork captured 2026-11-23 (P17). The same-process `/clear` rule stays open. |
| D16 | §10.3 OpenCode: `forked_from` from `parentID` on `session.forked`; research/opencode.md: the fork hook exposes the new `sessionID`. | In the fork probe, `session.forked` was not delivered. `session.hook("fork")` gave only the new `sessionID`. The original session appears only in the DB (`session_v2.fork_session_id`), not in `parent_id`. | The T4 plugin cannot learn the fork parent from what it receives in `opencode run --fork`. `brot` must read `session_v2.fork_session_id` read-only (FR-HOOK-3 style, `link_source=inferred`), or the plugin must look the session up through `ctx.session.get`. |
| D17 | §10.3 Muse: fork/resume via `previous_session_stream` ❓. | Resume through `muse exec --session-id <existing>` keeps the same `session_id` and sends `source: "resume"`. No previous-session field is needed for resume. | Resume needs no link. Fork stays unverified. |

## 6. How the capture was isolated

- **Config checksums.** Before any run, a SHA-256 list was recorded for these files: the owner's Claude Code settings and plugin lists; the `hooks`, `mcpServers` and `projects` keys of `~/.claude.json`; Codex `config.toml`, `hooks.json` and `auth.json`; OpenCode config and plugin files; Muse `settings.json`, `trust.json`, `approval-policy.json`, `auth.json`, its hooks directory, plugin lists and the Orca hooks file. **The list was unchanged after every run.**
- **Files written outside scratch.** These were found with a marker file and `find -newer`; they are listed per harness in the fixture READMEs:
  - Claude Code: one subagent `.meta.json` under `~/.claude/projects/…`, a model-catalog cache, and a plugin store file;
  - OpenCode: `snapshot/` and `shell/` directories keyed by the throwaway repo's root commit, plus `log/opencode.log`;
  - Claude Code also created `~/.claude/session-env/<session>/`;
  - OpenCode: one earlier `opencode models` call most likely went through the owner's running background service, and the real `opencode.db` was written at that moment. The fork probe used a scratch `XDG_DATA_HOME` and wrote nothing there;
  - Muse: none.
- **Credentials.** No credential was copied, printed or created. Each harness used its existing login in place.
