# Muse (Meta Muse Code) hook gap analysis for brot

Version checked: `muse --version` -> `Muse Code 1.4.15 (1.4.15-R8339.1)`. Date: 2026-11-12.

## Web-search result
No official public Muse Code hooks/plugins documentation found via web search on 2026-11-12 (two searches). Only third-party material surfaced:
- https://developer.meta.com/ai/resources/blog/muse-code-new-plans-and-features/ (Meta blog; no hooks spec found in snippet)
- https://supermemory.ai/docs/integrations/muse-code (third-party plugin docs; says plugin hooks+MCP are inert until `muse plugins approve`)
- https://www.withone.ai/blog/muse-code-skills-not-mcp/md (third-party; Aug 2026 claim that plugins needed `MUSE_EXPERIMENTAL_PLUGINS=1`)
- https://docs.openclaw.ai/plugins/muse (unrelated wrapper around the Muse CLI)
Correction vs. earlier report: none required. The experimental-flag claim is dated; on 1.4.15 `muse plugins` works locally without it. Review sites say the CLI is not open source (unverified). All hook claims below remain local-evidence only.

## Identity
Muse is NOT OpenCode-derived. `strings` on `~/.local/bin/muse-bin-1.4.15-R8339.1` finds zero "opencode" matches; it has its own MSP protocol, `.muse-plugin/plugin.json` manifests and session store. `~/.claude/skills/muse-github-setup/SKILL.md` only uses the OpenCode GitHub Action with Muse Spark as the model (CI integration, not lineage). OpenCode plugin mechanism not exposed (unverified beyond absent strings).

## Capability table

| Cap | Status | Event(s) | Key fields | Block / inject | Citation |
|---|---|---|---|---|---|
| C1 Session start | Supported | `SessionStart` | `source` = startup/resume/clear/fork. Payload fields session_id/cwd/transcript_path unverified. | Inject via `hookSpecificOutput.additionalContext` | `~/.orca/agent-hooks/muse-hooks.json`; binary strings; superpowers `hooks/session-start` |
| C2 Session end | Supported | `SessionEnd` | payload unverified | unknown | muse-hooks.json; binary strings |
| C3 Pre-tool block/rewrite | Supported | `PreToolUse` | `tool_name`, `tool_input`, `tool_use_id` | `hookSpecificOutput.permissionDecision`; allow requires `updatedInput`; deny requires `permissionDecisionReason` | binary strings |
| C4 Post-tool in+out | Supported | `PostToolUse`, `PostToolUseFailure` | `tool_name`, `tool_input`, `tool_response`; failure adds `is_interrupt`, `duration_ms` | cannot replace built-in tool output; `updatedMCPToolOutput` for MCP; `decision: block` needs `reason` | binary strings |
| C5 Subagent spawn/stop | Partial | `SubagentStart`, `SubagentStop` | `agent_id`, `agent_type`, `parent_session_id`; Stop has `transcript_path` | unknown | binary strings; Orca file registers only SubagentStart |
| C6 Resume/fork linkage | Partial | `SessionStart` source resume/fork | prior-session ID in hook payload unverified; log event `session.started` has `previous_session_stream` | n/a | binary strings; session.jsonl keys |
| C7 Compaction | Supported | `PreCompact`, `PostCompact` | payload unverified | unknown | binary strings (names only) |
| C8 Turn end / Stop | Partial | `Stop`, `StopFailure` | payload unverified | strings show `continue`, `stopReason`, `post_stop`; force-continue not confirmed | muse-hooks.json; binary strings |
| C9 Context injection | Supported | `SessionStart`, `UserPromptSubmit`, `PostToolUse` | `additionalContext` | inject | superpowers `hooks/session-start` L47-83; binary strings |
| C10 Session env vars in agent shell | Partial | n/a | strings contain `MUSE_SESSION_ID`, `MUSE_THREAD_ID`, `MUSE_PARENT_SESSION_ID`, `MUSE_PARENT_SESSION_PROJECT`, `MUSE_PARENT_SESSION_THREAD`, `MUSE_CURRENT_SESSION_LOG`; export to bash tool unverified | n/a | binary strings only |
| C11 Session files | Supported | n/a | `~/.local/share/muse/sessions/YYYY/MM/DD/<uuidv7>/session.jsonl` (+ `cron.db`, `cli-<uuid>.log`, `subagent/`); index `~/.local/share/muse/session-index.db` | n/a | direct listing |
| C12 Crash/PID | Partial | n/a | `<session-dir>/.session.lock` holds `pid=` and `host=`; `muse sessions --json` lists running sessions | n/a | direct read; `muse sessions --help` |
| C13 Config/packaging | Supported | n/a | see notes | sync, 10s timeout in Orca file | see notes |

## Notes
- Output contract (binary strings): `decision: block` needs non-empty `reason`; bare `allow` rejected; legacy top-level `permissionDecision` rejected; `PermissionRequest` hooks can deny with `message`.
- Full event list seen: SessionStart, SessionEnd, UserPromptSubmit, PreToolUse, PostToolUse, PostToolUseFailure, PostToolBatch, PermissionRequest, PermissionDenied, PreCompact, PostCompact, PreModelSwitch, PostModelSwitch, Notification, Stop, StopFailure, SubagentStart, SubagentStop, Setup (enumeration incomplete).
- Orca registers 11 events in `~/.orca/agent-hooks/muse-hooks.json`, referenced by `managed_hooks_path` in `~/.config/muse/settings.json` (symlink into dotfiles; also `managed_hooks_env_vars`).
- Plugin hooks: `.muse-plugin/plugin.json` `capabilities.hooks[]` = `{id, event, command[], timeoutMs}`. Install `muse plugins install <path|plugin@marketplace>`, then `muse plugins approve <id>` (required before hooks run). `muse plugins hook test <plugin>:<hook> --fixture <path>` captures real payloads. Env: `MUSE_PLUGIN_ROOT`, `MUSE_PLUGIN_ID`, `MUSE_PLUGIN_DATA_DIR`. Hooks declare `async: true|false`.
- Binary references `.claude/settings` and `CLAUDE_CODE_TOOL_USE_ID`; whether Muse reads Claude-style settings hooks is unverified.
- Other: `muse export` (JSON with fork/subagent lineage), `muse trace inspect`, `muse sessions --json --watch`, `-w/--worktree` native session worktrees, `session-message`.

## Gaps for brot
1. No verified hook payload schema; capture via `muse plugins hook test`.
2. Unverified `MUSE_SESSION_ID` export to the bash tool.
3. `SessionEnd`/`Stop` force-continue semantics unverified.
4. Prior-session ID on resume/fork not confirmed in hook payload.
5. session.jsonl is internal, sharded, unstable schema.

## Sources consulted
Commands: `muse --version/--help`, `muse plugins [hook] --help`, `muse config/sessions/resume/export/trace/schema/init --help`, `muse sessions --json`. Files: `~/.local/bin/muse`, `~/.local/bin/muse-bin-1.4.15-R8339.1` (strings), `~/.config/muse/settings.json` (redacted), `approval-policy.json` and `trust.json` (top-level keys only), `~/.orca/agent-hooks/muse-hooks.json` and `muse-hook.sh`, `~/.local/share/muse/` (sessions, plugins/installed.json), a `.session.lock`, head of one `session.jsonl`, superpowers 7.0.0 plugin (`.muse-plugin/plugin.json`, `hooks/`, README, RELEASE-NOTES, `muse-tools.md`), `~/.claude/skills/muse-github-setup/SKILL.md`. Web: URLs above. `auth.json` was never read.
