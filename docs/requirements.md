# `brot` requirements (T3)

| Field | Value |
|---|---|
| Status | **Final — requirements complete (2026-11-12); amended by design (D-20, D-21, D-22)** |
| Phase | Requirements. The design (`design.md`) and milestones (`../PROJECTS.md`) build on this file; no implementation yet. |
| Repo | `smorinlabs/bitrot-sanitation` (not created; needs approval). Crate `bitrot-sanitation`, binary `brot`. |
| Companion | `smorinlabs/bitrot-sanitation-skill` (T4) consumes §5 (hooks) and §3–§7 (commands). |
| Evidence | Per-harness research reports with per-claim citations: `research/claude-code.md`, `research/codex.md`, `research/opencode.md`, `research/muse.md`, `research/pi.md`. |
| Last updated | 2026-11-12 |

**Status labels used on each requirement**
- **Decided**: the user chose this in the interview (the decision ID is cited).
- **Confirmed**: drafted from the brief or the research, then accepted by the user in the batch review (D-17).
- **Open**: deliberately left undecided. See §11.

Requirement IDs are stable. The design phase references them. Never renumber; retire an ID with `[-]`.

---

## 1. Problem and goals

Agents lose track of what they created (files, worktrees, branches, PRs, cloud resources, other things) and what each object depends on. As a result, cleanup costs tokens, gets missed, or is done unsafely, for example by deleting the wrong thing. Sessions crash, and the knowledge goes with them.

`brot` is a per-machine CLI. It keeps a durable record of objects and sessions and performs cleanup deterministically and safely.

| ID | Goal |
|---|---|
| G-1 | Nothing an agent creates is forgotten, even if the session crashes. |
| G-2 | Registration costs close to zero agent tokens. |
| G-3 | Cleanup never touches anything outside its intended target. |
| G-4 | `brot` evaluates blockers itself from exact references, so no agent has to re-derive them. |

## 2. Decision log

| ID | Question | Decision | Date |
|---|---|---|---|
| D-1 | How do objects get registered? | **Both.** Hooks auto-register recognized patterns as `source=hook` (FR-OBJ-5). The agent explicitly registers everything else and can add blockers and notes to any object. | 2026-11-12 |
| D-2 | Q-EXEC: what does `brot` execute? | **Local + git remote.** `brot` executes cleanup of local files, directories, worktrees, and branches, and of git-remote objects (it deletes remote branches and closes PRs). For cloud resources it only tracks and checks state, and prints the exact delete command. Read-only state checks apply to every type. | 2026-11-12 |
| D-3 | Q-AUTH: who may trigger a real delete? | **Agent-autonomous (default), amended in Phase 2 (P22, owner decision 2026-12-04 Q1.B) to configurable `[clean] policy`.** The default remains `auto` (any cleanup whose sanity pass, type checks, and blockers all pass may run without a human; flagged items are refused unless overridden with `--force` or `--force-agent --reason <text>`, D-15; nothing overrides the deny list, FR-DEL-3). Users may configure `[clean] policy` across `confirm-each`, `confirm-batch`, `auto-low-risk`, `auto`, `direct` in layered `brot_config.toml` (project configs may tighten, never loosen), inspect it via `brot config view`, and see per-plan `risk_class` (`low`, `soft-risk`, `hard-stop`) and `effective_policy`. | 2026-11-12 (amended 2026-12-16) |
| D-5 | Q-GUARD: should a pre-tool hook guard raw destructive commands? | **Off by default; amended in Phase 2 (P24, owner decision 2026-12-04 Q1.B) to optional `[guard] mode`.** At v1 there was no hook guard; Phase 2 adds `[guard] mode = "off" \| "warn" \| "block"` (default `"off"`) inside `brot hook <h> pre-tool` (project configs may tighten, never weaken, `BROT203`), keeping exit 0 (`FR-HOOK-8`), zero network calls (`NFR-2`), and < 100 ms p95 (`FR-HOOK-7`). | 2026-11-12 (amended 2026-12-16) |
| D-6 | Q-EVAL: when are blockers checked, and by whom? | **Two blocker kinds, configurable triggers.** (1) *Checked* blockers: `brot` evaluates them itself. (2) *Agent-checked* blockers: `brot` only stores and lists them; the agent checks them and marks them resolved. Not every blocker must be programmatic. Evaluation triggers are configurable; the defaults are on demand and at session start. At session start, `brot` gives the agent an FYI about blockers that have cleared, scoped strictly to that session's own objects. | 2026-11-12 |
| D-7 | Q-OWN: how does `brot` know which session it is acting for, and what is "that session's" object? | **Per-action provenance.** Every `brot` call detects its calling session from the harness environment variable passed into the call. Every action is recorded with session, harness (agent), machine, and time: register, update status, resolve a blocker, clean, or "cleaned manually outside `brot`". One object can be registered by several sessions and harnesses. A session's related objects are those it has any recorded action on, and `brot` shows those by default. | 2026-11-12 |
| D-8 | Q-LIFE: which statuses exist, and how are they kept correct? | **Stored state machine plus an on-demand recompute.** Every status is stored, and normal reads use the stored value. Each `brot` action, blocker check, and liveness check writes the new status when it learns of a change. `brot doctor` re-derives statuses from the underlying facts (blockers, session liveness, existence), reports the differences, and fixes them only on request. `brot clean` never trusts the stored status: it re-derives the status of the object it is about to delete. A dead session's objects are never auto-cleaned or auto-reassigned; they show as `orphaned` until a live session adopts or cleans them. | 2026-11-12 |
| D-9 | Q-FILES: which file writes do hooks auto-register, and how much are hook-added objects trusted? | **Q9.A plus trust levels.** Hooks auto-register only new files and directories created outside any git repository, minus a configurable exclusion list. Every registration records who added the object and how. Sources are ranked by trust, and hook-added objects rank lowest. A hook-added object is something to keep an eye on, not a statement that it needs cleanup: it must be validated before it can be cleaned. Hooks are an aid, not a replacement: `brot` never assumes hooks caught everything. | 2026-11-12 |
| D-10 | Q10 (Q-TRUST): should `agent` be split? | **Four trust levels:** `human` > `agent-requested` (the agent declares that the user asked, via `--on-behalf-of user`) > `agent` (the default when no flag is given) > `hook`. `agent-requested` is a self-reported claim, not proof. | 2026-11-12 |
| D-11 | Q11 (Q-STORE): retention of cleaned records | **Keep everything; prune only on command.** `brot prune --cleaned-before <date>` exports first, then deletes. | 2026-11-12 |
| D-12 | Q13 (Q-OOS): what is out of scope for v1 | **Confirmed** as listed in §12, with two clarifications. A remote VM used like a local machine is supported (OOS-8). A TUI is a possible v2 (OOS-12). | 2026-11-12 |
| D-13 | Q12 (Q-CLOUD): how does `brot` check cloud resources in v1? | **Track-only, plus an optional user-supplied check command.** A cloud record stores its identifiers and the delete command, which `brot` prints and never runs. Confirmation that a resource is gone comes from `brot mark-cleaned`, or from running a user-supplied check command when one is registered. Built-in provider checks wait for Q-EXT. | 2026-11-12 |
| D-14 | Q14: trust when no session is detected | **No session variable and no TTY means `unattributed`, the lowest trust.** No variable plus a TTY means `human`. | 2026-11-12 |
| D-15 | Q15: can `--force` override the deny list? | **The deny list is absolute.** No flag overrides it. An agent can still go around `brot` with raw commands (D-5), but `brot` itself refuses. A new flag `--force-agent` lets an agent, with no TTY, override type-check and sanity-pass refusals. It does not override the deny list. Confirmed by read-back (Q17.A). | 2026-11-12 |
| D-16 | Q16: who installs hooks? | **The T4 plugins ship the hooks**, and each calls `brot hook <harness> <event>`. `brot` never edits harness config files. `brot doctor` checks that hooks are present and trusted. **Amended in P32 (2026-12-18):** `brot doctor`, `brot hook`, and all read commands remain strictly read-only on harness configs; explicit user-invoked `brot skill install` / `uninstall` may write thin `SKILL.md` stubs and clean direct hooks (Claude Code, Codex, OpenCode, Antigravity) only when no `brot` plugin or existing brot hook covers that harness, and may remove only proven CLI-owned stubs and exact CLI-owned direct hooks (even if a plugin is also installed, to clear duplicates without touching the plugin), using locked atomic writes and strict ownership verification while refusing symlinks and never editing Muse's Orca-owned `managed_hooks_path` (hands off to native Muse plugin commands). | 2026-11-12 (amended 2026-12-18) |
| D-17 | Batch review: accept the rows drafted from the brief and the research? | **Confirmed as written.** Every row previously marked Proposed is now Confirmed (D-17). This includes FR-DEL-3a, FR-DEL-4, FR-DEL-6, FR-DEL-14, FR-HOOK-2, FR-HOOK-8, FR-HOOK-19, and FR-CLOUD-7. | 2026-11-12 |
| D-18 | Q20: how should `brot` use `smorinlabs/rs-launch-blueprint`? | **As the stack reference, not as a template.** The blueprint has no Rust code yet. Its P02 research decisions guide the design phase, which scaffolds `brot` by hand and researches SQLite access separately, because the blueprint does not cover it. `brot` thereby becomes the first real test of those proposals (blueprint P03). | 2026-11-12 |
| D-19 | PR #1 review (Copilot, 9 findings): fix internal contradictions? | **Fixed in place.** Branch locators carry the full ref and remote (FR-OBJ-2); only real OpenCode lifecycle termination ends a session (FR-HOOK-12); OpenCode's attribution-only `execute.before` is allowed (FR-HOOK-19); report-only `doctor` writes nothing (FR-STAT-9); linked worktrees are not repo roots and quarantine purge/restore is permitted (FR-DEL-3a); remote branch deletes are leased and backed up (FR-DEL-4, FR-DEL-7); network scope covers configured triggers and git-remote cleanup (NFR-2). | 2026-11-12 |
| D-20 | Q23 (part of Q-EXT): how are object types made extensible? | **Internal trait now; loading method deferred.** One `ObjectType` trait carries the type-specific behavior (list/locate, check of state and blockers, sanity-pass contributions, delete/clean). Every built-in type implements it, and a contract test suite runs against every implementation. Choosing between external `brot-<type>` binaries on `PATH`, compiled-in Cargo features, or WASM components is deferred (OOS-5). | 2026-11-12 |
| D-21 | Q24 (Q-CHAIN): should session links widen the default object scope? | **Follow `continues` backward and `spawned` downward; forks get a hint.** A session's default related objects are its own, plus those of every earlier session on its `continues` chain, plus those of its `spawned` subagents, recursively. A `forked_from` session does not inherit its parent's objects; it prints one hint line instead (for example `3 objects in parent session <id>; use --session`). A missing link falls back to D-7 (own objects only) and is never guessed. `--all` and `--session <id>` keep their meaning. Amends FR-OBJ-13; FR-SES-5 uses the same scope. | 2026-11-12 |
| D-22 | Q26 (design phase): which command surface satisfies NFR-3? | **Noun-verb canonical commands** (CLI Design Standard R1.1), for example `brot object clean`, `brot blocker list --mine`. Command spellings in the FR rows below are kept as written and map to canonical commands through the table in `design.md` §12.2. Requirement IDs and behavior are unchanged. | 2026-11-12 |
| D-4 | Q-AUTH part 2: how are local files (and Phase 2 non-file objects) deleted? | **Configurable.** Local files/directories: `brot` quarantine (with `brot object restore` and `brot quarantine purge`), macOS Trash (available on macOS only), and hard delete. **Amended in Phase 2 (2026-12-04 Q1.B / P23):** extended with selectable soft-delete modes for linked worktrees (`archive` \| `hard`, with `brot object restore`), local branches (`backup-ref` \| `hard`, with `brot object restore`), and PRs (`close`, preserving remote head branch). | 2026-11-12 (amended 2026-12-16) |

---

## 3. Object registry (FR-OBJ)

| ID | Requirement | Status |
|---|---|---|
| FR-OBJ-1 | Each object has a type: `file`, `directory`, `worktree`, `branch`, `pr`, `cloud`, or `custom` (a free-form subtype string). | Confirmed (D-17) |
| FR-OBJ-2 | Each object stores an exact, deterministic locator for its type: an absolute canonical path; for a branch, the repo plus its full ref: a local branch is `refs/heads/<name>`, and a remote branch adds the remote name and the remote URL (so a local branch and a same-named remote branch are distinct objects under FR-OBJ-8); a PR URL; or a cloud provider + account/project + region + resource ID. | Confirmed (D-17) |
| FR-OBJ-3 | Each object has free-text notes, which can be appended to over time. | Confirmed (D-17) |
| FR-OBJ-4 | Each object stores one lifecycle status (`active`, `blocked`, `ready`, `cleaning`, `quarantined`, `cleaned`, `gone`, `keep`) plus two independent stored flags: `orphaned` (FR-OBJ-4d) and `needs_validation` (FR-OBJ-5b). Flags are separate because they combine with any status; an object can be blocked and orphaned at once. Normal reads (`status`, `blocked`, session-start FYI) use the stored values and make no checks. | Decided (D-8) |
| FR-OBJ-4a | Writers keep the stored status current. Every `brot` action, blocker evaluation (FR-STAT-5), and liveness check updates the status of each object it affects, in the same transaction as the fact it recorded. | Decided (D-8) |
| FR-OBJ-4b | Each stored status records `status_checked_at` (when it was last confirmed against the facts) and `status_reason` (which fact set it). All output shows freshness, for example "blocked, as of 09:14". | Decided (D-8) |
| FR-OBJ-4c | `brot clean` re-derives the status of the target object immediately before acting: blockers, existence, and type checks (FR-DEL-4). If the fresh status disagrees with the stored one, it corrects the record and refuses to delete. | Decided (D-8) |
| FR-OBJ-4d | Dead sessions: their objects are never auto-cleaned and never auto-reassigned. They become `orphaned` until a live session runs `brot adopt` or cleans them. | Decided (D-8) |
| FR-OBJ-5 | Each registration records its source. `human`: plain CLI with no session. `agent`: an explicit `brot` call from an agent session. `hook`: inferred by a harness hook. It also records the exact hook event or command line that produced it. | Decided (D-1, D-9) |
| FR-OBJ-5a | Sources carry trust levels: `human` (highest), then `agent-requested`, then `agent`, then `hook`, then `unattributed` (lowest, D-14). `agent-requested` is set only when the agent passes `--on-behalf-of user`. Output labels it as self-reported. An object's trust is the highest trust among its registrations. | Decided (D-9, D-10) |
| FR-OBJ-5b | An object whose only registrations are `hook` is marked `needs_validation`. It appears in status output, but it is **not cleanable** until an agent or human validates it (`brot validate <id>`, optionally with `--keep`) or re-registers it explicitly. Validation is recorded in the action log. | Decided (D-9) |
| FR-OBJ-5c | Output and the session-start FYI label hook-added objects as "auto-detected; verify before cleanup". `brot blockers --mine` and `brot status` list validation work alongside blockers. The T4 skill defines how much scrutiny an agent applies at each trust level. | Decided (D-9) |
| FR-OBJ-5d | Hooks are an aid, not a guarantee. No requirement, output, or report may imply that hook coverage is complete (see FR-HOOK-18). | Decided (D-9) |
| FR-OBJ-6 | Objects can link to each other: `depends_on` (A needs B to exist) and `blocked_by` (A must not be cleaned up until condition C holds). | Confirmed (D-17) |
| FR-OBJ-7 | A blocker stores a machine-checkable condition with an exact reference, such as "PR `<url>` is merged or closed", "path `<p>` no longer exists", "branch `<b>` is merged into `<base>`", or "object `<id>` is cleaned". `brot` evaluates blockers itself (G-4). | Confirmed (D-17) |
| FR-OBJ-7a | Every blocker has a kind: `checked` or `agent`. A `checked` blocker has a condition type that `brot` knows how to evaluate (FR-OBJ-7). An `agent` blocker stores a free-text condition plus an optional exact reference (URL, path, or ID). `brot` lists it but never evaluates it. | Decided (D-6) |
| FR-OBJ-7b | `brot blocker resolve <id> [--note …]` marks a blocker resolved. It works for both kinds, and records the resolving session and the note. | Decided (D-6) |
| FR-OBJ-7c | An object is cleanable only when every blocker on it is resolved, whether `brot` evaluated it or an agent marked it. | Decided (D-6) |
| FR-OBJ-7d | `brot blockers --mine` lists the current session's unresolved blockers, `agent` blockers first, with each condition and reference. This gives an agent its work list. | Decided (D-6) |
| FR-OBJ-8 | When an inferred object and an explicit registration describe the same locator, they merge into one object. Registration is idempotent on (type, locator). | Decided (D-1) |
| FR-OBJ-9 | `brot` keeps a set of recognizers (rules) that map tool calls to object registrations. The minimum set: `git worktree add`, `git branch` / `git checkout -b` / `git switch -c`, `gh pr create`, harness-native worktree creation, file writes (FR-OBJ-9a), and known cloud CLI create commands. | Decided (D-1); rule set Confirmed (D-17) |
| FR-OBJ-9a | File recognizer: register only **new** files and directories (not edits) whose path is outside any git work tree, and not under an excluded prefix. The default exclusion list covers harness paths (`~/.borg1/`, `~/.claude/`, `~/.codex/`, `~/.config/opencode/`, `~/.gemini/`, `~/.local/share/muse/`, `~/.local/share/opencode/`, `~/.local/state/opencode/`, `~/.opencode/`, `~/.pi/`), session scratchpad dirs, and cache dirs. The list is configurable. Files inside repos are left to git and to the worktree type checks (FR-DEL-4). | Decided (D-9; amended P19, Borg One, Pi) |
| FR-OBJ-10 | An object can be registered by several sessions, from one or more harnesses. Explicit registrations (`human`, `agent`, `agent-requested`, `unattributed`) each append their own registration record and `register` action, never creating a duplicate object (FR-OBJ-8). **Narrow hook-only amendment (schema v14):** repeated `hook` observations of the same canonical object from the same session, rule origin, and resource lifetime generation (`objects.lifetime == registrations.lifetime`, live `active`/`ready`/`blocked`/`keep`, no live quarantine item, no note/blockers) coalesce onto the existing local hook registration by incrementing `seen_count` and advancing `last_seen_at` monotonically (`>= created_at`) while preserving the original `created_at`/`updated_at` timestamps; duplicate `PostToolUse` deliveries with the same tool-call ID and pre-normalization invocation fingerprint are deduplicated exactly once via `hook_events.delivery_key`; and a hook re-observing an already `cleaned`/`gone` `pr` never revives it (with or without notes/blockers). | Decided (D-7; amended v14) |
| FR-OBJ-11 | Object history is an append-only action log. Each entry records: action (`register`, `update`, `link`, `note`, `blocker-add`, `blocker-resolve`, `clean`, `clean-manual`, `restore`, `adopt`), object, session ID, harness, machine hostname, OS user, timestamp (UTC), and `brot` version. **Narrow hook-only amendment (schema v14):** coalesced hook repeat observations and ignored duplicate tool-call deliveries do not append duplicate `register` entries to `action_log` (coalesced repeats update `registrations.seen_count`, `registrations.last_seen_at`, and `objects.revision`, while duplicate deliveries append one `hook_events` audit row with `outcome = 'ignored'` and `delivery_key = NULL`); explicit registrations, first-seen hook registrations, new-session/new-origin hook observations, and post-lifetime hook observations still append `register` entries as before. | Decided (D-7; amended v14) |
| FR-OBJ-12 | `brot mark-cleaned <id> [--note …]` records that an object was cleaned outside `brot` (`clean-manual`). It verifies the object is actually gone where that can be checked, and records the result either way. | Decided (D-7) |
| FR-OBJ-13 | A session's **related objects** are those with at least one action-log entry from that session, **plus** those of every session reached by following its `continues` links backward and its `spawned` links downward, recursively (D-21). `forked_from` links are not followed; a fork shows one hint line naming the parent session and its object count. A missing link means only the session's own objects (D-7); `brot` never guesses a link. By default `status`, `blockers`, and the session-start FYI show only the calling session's related objects. `--all` and `--session <id>` widen or change the scope; `--session <id>` applies the same rule from `<id>`. | Decided (D-7, amended by D-21) |
| FR-OBJ-13a | With no calling session (a human at a plain terminal), the default scope is all objects on the machine. | Confirmed (D-17) |

## 4. Session registry (FR-SES)

| ID | Requirement | Status |
|---|---|---|
| FR-SES-1 | Each session records: the harness (`claude-code`, `codex`, `opencode`, `muse`, `antigravity`, `borg1`, `pi`, `other`), the harness session ID, the start cwd, and the start source (startup, resume, clear, compact, fork). | Confirmed (D-17; amended P19, Borg One, Pi) |
| FR-SES-2 | Each session records its on-disk transcript/session location, captured once at registration (the table in §5.3 lists per-harness paths). No later lookup is needed. | Confirmed (D-17) |
| FR-SES-3 | Sessions link to each other: `continues` (resume/clear/compact chain), `forked_from`, and `spawned` (parent → subagent). | Confirmed (D-17) |
| FR-SES-4 | Each session has a liveness state: `active`, `ended` (end hook seen), or `presumed-dead` (no end hook and the process/liveness check failed). | Confirmed (D-17) |
| FR-SES-5 | Each session has a cleanup state, computed over its related objects (FR-OBJ-13, including the D-21 scope): `clean` (none outstanding), `outstanding`, or `blocked`. | Confirmed (D-17); scope per D-21 |
| FR-SES-6 | Session records survive crashes. Registration writes durably at `SessionStart` before any other work. | Confirmed (D-17) |
| FR-SES-7 | `brot adopt <object-id or session-id>` lets a live session take on objects, typically a dead session's orphaned objects. Adoption adds an `adopt` action, which makes the objects related to the adopting session (FR-OBJ-13). | Decided (D-8) |

## 5. Hooks and harness integration (FR-HOOK)

### 5.1 Capabilities `brot` needs from a harness

| Cap | What `brot` uses it for |
|---|---|
| C1 Session start | Register the session and inject outstanding-object context. |
| C2 Session end | Mark the session ended and report outstanding objects. |
| C3 Pre-tool block/rewrite | Not used in v1 (D-5). It is reserved for a future delete guard. |
| C4 Post-tool with input + output | Inferred registration (D-1). |
| C5 Subagent start/stop + parent link | `spawned` links (FR-SES-3). |
| C6 Resume/fork + prior-session ID | `continues` / `forked_from` links. |
| C7 Compaction | `continues` chain; re-inject context after compaction. |
| C8 Turn end, can force continuation | Optional end-of-work reminder. |
| C9 Context injection | Tell the agent what it owns and what is blocked. |
| C10 Session-ID env var in the agent's shell | Let a plain `brot add …` attribute itself without the agent passing an ID. |
| C11 Transcript location | FR-SES-2. |
| C12 Crash signal / PID | FR-SES-4 `presumed-dead`. |
| C13 Packaging | How the T4 plugin ships the hooks. |

### 5.2 Gap table

Legend: ✅ supported · 🟡 partial · ❌ missing · ❓ unverified.
Versions checked on 2026-11-12: Claude Code 2.1.322, Codex CLI 0.167.2, OpenCode 2.2.7, Muse Code 1.4.15.

| Cap | Claude Code | Codex | OpenCode (V2 plugins) | Muse |
|---|---|---|---|---|
| C1 | ✅ `SessionStart` (`source`: startup/resume/clear/compact/fork; `session_id`, `transcript_path`, `cwd`) | ✅ `SessionStart` (same `source` values; `transcript_path` nullable) | 🟡 event `session.created` only (no hook); has `sessionID`, `location`, `parentID?`; no start source | ✅ `SessionStart` (`source` startup/resume/clear/fork); payload fields ❓ |
| C2 | ✅ `SessionEnd` (`reason`); default budget **1.5 s** | 🟡 `SessionEnd`, `reason` always `other`; timeout 1 s (max 3 s); not fired on crash/kill | 🟡 events `session.execution.succeeded/failed/interrupted`, `session.idle`, `session.deleted` | ✅ `SessionEnd`; payload ❓ |
| C3 | ✅ `PreToolUse`: `permissionDecision` deny/ask, or `updatedInput` rewrite | ✅ `PreToolUse`: deny, or allow + `updatedInput` | ✅ `tool.hook("execute.before")`: mutate `input` or throw | ✅ `PreToolUse`: deny needs a reason; allow needs `updatedInput` |
| C4 | ✅ `PostToolUse` + `PostToolUseFailure` (`tool_input`, `tool_response`; Bash `bashEditDiff`) | ✅ `PostToolUse` (`tool_input`, `tool_response`); `PostToolUseFailure` ❓ | ✅ `tool.hook("execute.after")` (`input`, `result`); shell tool name/shape ❓ | ✅ `PostToolUse`, `PostToolUseFailure` |
| C5 | 🟡 `SubagentStart/Stop`; parent link is only `session_id` = parent | 🟡 `SubagentStart/Stop`; `session_id` = parent | ✅ `session.created.parentID`; no subagent-stop event | 🟡 `SubagentStart/Stop` with `parent_session_id` ❓ |
| C6 | 🟡 fork gets a new ID with **no parent field**; resume reuses the ID | 🟡 no prior ID in the hook; rollout `session_meta` has `forked_from_id` (JSON key ❓) | 🟡 `session.forked` has `parentID`; resume reuses the ID | 🟡 prior ID ❓; session log has `previous_session_stream` |
| C7 | ✅ `PreCompact`, `PostCompact` | ✅ `PreCompact`, `PostCompact` | ✅ `session.hook("compaction")` + events | ✅ event names only; payload ❓ |
| C8 | ✅ `Stop` can force continuation (cap 8) | ✅ `Stop` `decision:block` | 🟡 turn end observable (`session.idle`, `session.step.ended`); no stop hook; force-continue ❓ (plugin could send a synthetic prompt) | 🟡 `Stop`; force-continue ❓ |
| C9 | ✅ `additionalContext` (SessionStart, UserPromptSubmit, tool hooks) | ✅ `additionalContext` (~2,500-token cap by default) | ✅ `session.hook("context")`, `instructions.entry.put` | ✅ `additionalContext` |
| C10 | ✅ `CLAUDE_CODE_SESSION_ID` | ✅ `CODEX_THREAD_ID` (source/SDK only; can be stripped by `shell_environment_policy`) | ❌ none; plugin can set `env` via `shell.hook("create.before")`, but that payload has no `sessionID` | ❓ `MUSE_SESSION_ID` (+ `MUSE_PARENT_SESSION_ID`) in binary strings; export not verified |
| C11 | ✅ `~/.claude/projects/<cwd-slug>/<session-id>.jsonl` | ✅ `~/.codex/sessions/YYYY/MM/DD/rollout-<ts>-<uuid>.jsonl` (format unstable) | ✅ SQLite `~/.local/share/opencode/opencode.db` (`session_v2`) | ✅ `~/.local/share/muse/sessions/YYYY/MM/DD/<uuid>/session.jsonl` |
| C12 | ❌ no crash event; no PID in payload (hook's parent PID = harness, inferred) | ❌ no crash event; no PID | ❌ none; `interrupted` with `reason:"shutdown"` only | 🟡 `.session.lock` holds `pid=`; `muse sessions --json` lists live sessions |
| C13 | ✅ plugin `hooks/hooks.json`; sync by default; matching hooks run in parallel | ✅ `hooks/hooks.json` in plugin; **hash-based trust** (changed hooks skipped until re-trusted) | ✅ JS/TS plugin, in-process; shells out via `child_process` | ✅ `.muse-plugin/plugin.json` `capabilities.hooks[]`; needs `muse plugins approve` |

### 5.3 Gaps → requirements

| ID | Gap | Requirement | Status |
|---|---|---|---|
| FR-HOOK-1 | All harnesses | `brot` exposes one hook entry point, `brot hook <harness> <event>`. It reads the payload from stdin, normalizes it into a common event model, and writes harness-correct JSON to stdout. Harness-specific code stays in adapters. | Confirmed (D-17) |
| FR-HOOK-2 | C12 everywhere | `brot` detects dead sessions itself. Methods: process liveness (hook parent PID recorded at `SessionStart`), transcript mtime staleness, and harness-native session lists (`muse sessions --json`, the OpenCode DB). | Confirmed (D-17) |
| FR-HOOK-3 | C6 Claude Code, Codex, Muse | Fork/resume linkage is resolved after the fact by reading the harness's own session files, marked `link_source=inferred`. Inputs: Codex `forked_from_id` (JSON key ❓), Claude Code transcript (parent field ❓), Muse `previous_session_stream` ❓. All of these formats are documented as unstable or undocumented, so this requirement is best-effort: a failed lookup leaves the link empty and never blocks registration. | Confirmed (D-17) |
| FR-HOOK-4 | C10 OpenCode | The OpenCode plugin injects `BROT_SESSION` into each shell (rewrite `command` in `execute.before` or set `env`), so explicit registration works the same way as in other harnesses. | Confirmed (D-17) |
| FR-HOOK-5 | C10 general | Every `brot` invocation detects its calling context. Session ID resolution order: `--session` flag → `BROT_SESSION` → harness env vars (`CLAUDE_CODE_SESSION_ID`, `CODEX_THREAD_ID`, `MUSE_SESSION_ID`, `OPENCODE_SESSION_ID`, `ANTIGRAVITY_CONVERSATION_ID`, `BORG1_SESSION_ID`, `PI_SESSION_ID`). The harness is derived from whichever variable matched. If none is set: with an interactive TTY on stdin the actor is `human`; without one it is `unattributed`, the lowest trust (below `hook`). Unattributed registrations get `needs_validation` and cannot set check commands. A human scripting `brot` can pass `--as-human`, which is accepted only from a TTY. `brot` never guesses a session. | Decided (D-7, D-14; amended P19, Borg One, Pi) |
| FR-HOOK-5a | Env pass-through must be verified per harness: the session variable must reach `brot` when it is called from the agent's shell tool, and also from hooks. Known risks: Codex `shell_environment_policy` can strip `CODEX_THREAD_ID`; Muse export is unverified; OpenCode has no variable (FR-HOOK-4). `brot doctor` reports, per harness, whether attribution works. | Decided (D-7) |
| FR-HOOK-5b | Machine identity is recorded on every action as hostname plus a stable machine ID generated once and stored with the database. This keeps exports from different machines distinguishable. | Confirmed (D-17) |
| FR-HOOK-6 | C2 short budgets (1–1.5 s) | End-of-session hook work must finish under 1 s: a single local DB write. No network. | Confirmed (D-17) |
| FR-HOOK-7 | Hook latency | All hooks on the tool path (C3, C4) complete in under 100 ms p95, with no network calls. | Confirmed (D-17) |
| FR-HOOK-8 | Hook failure | A `brot` hook failure never blocks the agent (fail-open). Failures go to a local log. | Confirmed (D-17) |
| FR-HOOK-9 | C13 Codex trust, Muse approval | `brot doctor` reports, per harness, whether the hooks are installed, trusted or approved, and actually firing (last event seen). | Decided (D-16) |
| FR-HOOK-10 | Muse payload ❓ | Capture real Muse payloads with `muse plugins hook test` and fixtures before implementing the adapter. | Confirmed (D-17) |
| FR-HOOK-11 | OpenCode C1 | The OpenCode plugin builds `SessionStart` from the `session.created` event. It derives the start source: `parentID` set means fork or subagent; otherwise startup. Resume is not detectable, which is an accepted gap. | Confirmed (D-17) |
| FR-HOOK-12 | OpenCode C2 | The OpenCode plugin maps `session.deleted`, and `session.execution.interrupted` with `reason: "shutdown"`, to session-end. Interruptions with any other reason (`user`, `superseded`, `inactivity`) end one execution, not the session: they are recorded as events and the session stays active. `session.idle` is **not** treated as the end of a session. | Confirmed (D-17) |
| FR-HOOK-13 | OpenCode C5 | Subagent stop in OpenCode is derived from the child session's `session.execution.*` events. | Confirmed (D-17) |
| FR-HOOK-14 | OpenCode C8 | Accepted gap: OpenCode has no forced end-of-turn reminder. Session-start context (C9) covers the reminder instead. | Confirmed (D-17) |
| FR-HOOK-15 | Codex C2 | Accepted gap: Codex `SessionEnd` carries no reason and does not fire on crash. FR-HOOK-2 covers it. | Confirmed (D-17) |
| FR-HOOK-16 | C3 everywhere | No pre-tool delete guard active by default (`[guard] mode = "off"`). `brot` still installs no `PreToolUse` / `execute.before` hooks (FR-HOOK-17). Amended in Phase 2 (P24, D-5): `brot hook <h> pre-tool` supports optional `[guard] mode = "off" \| "warn" \| "block"` (project config may tighten, never weaken) using each harness's native pre-tool decision/context envelope (`PreToolUse` / `tool.execute.before`). | Decided (D-5; amended P24) |
| FR-HOOK-17 | Existing hook config | `brot doctor`, `brot hook`, and read commands never edit harness config files. Hooks ship inside the T4 plugin for each harness, using that harness's own plugin install, trust, and approval flow. **Amended in P32 (D-16):** explicit user-invoked `brot skill install` / `uninstall` provides an opt-in direct install channel for harnesses without a `brot` plugin or existing brot hook installed (locked atomic JSON merge preserving foreign keys, custom hooks, and `enabled: false` settings for Claude Code, Codex, and Antigravity; standalone CLI-marked `brot.js` for OpenCode; skips plugin-managed harnesses on install; uninstalls only proven CLI-owned files/handlers while leaving plugins and symlinks untouched; never edits Muse's Orca-owned `managed_hooks_path`). | Decided (D-16; amended P32) |
| FR-HOOK-19 | Hook install matrix for v1 (no pre-tool guard hooks, D-5; the one exception is OpenCode's attribution-only `execute.before` hook for FR-HOOK-4, which only adds `BROT_SESSION` and never blocks or rejects a tool call): `SessionStart`, `SessionEnd`, `PostToolUse` (+ `PostToolUseFailure` where present), `SubagentStart`/`SubagentStop`, and `PostCompact`. OpenCode uses the event equivalents in FR-HOOK-11–13. `Stop` / end-of-turn reminders are not used in v1. | Confirmed (D-17) |
| FR-HOOK-18 | Hooks can be bypassed | Hooks can be disabled (managed-only settings), skipped (Codex hosted tools, untrusted hooks), or absent (remote/cloud sessions). `brot` therefore never assumes hook coverage is complete. Reconciliation (`brot doctor`, FR-STAT-3/9) is mandatory. | Confirmed (D-17) |

## 6. Status checks (FR-STAT)

| ID | Requirement | Status |
|---|---|---|
| FR-STAT-1 | `brot status` lists outstanding objects, grouped by status, with trust level and freshness. It is scoped by FR-OBJ-13. | Confirmed (D-17) |
| FR-STAT-2 | `brot blocked` lists blocked objects with each blocker's condition and its current evaluated state. | Confirmed (D-17) |
| FR-STAT-3 | `brot doctor --discover` also reports things `brot` does not have registered: worktrees and local branches in repos where `brot` has registered objects. These are listed as candidates, never auto-registered. Reconciliation is a required feature (FR-HOOK-18). | Confirmed (D-17) |
| FR-STAT-5 | The triggers that run `checked`-blocker evaluation are configurable. Available triggers: `on-demand` (`brot doctor`, and the per-object re-check inside `brot clean`) and `session-start`. Both are on by default. `brot status` and `brot blocked` never evaluate; they read stored state (D-8). Other triggers, such as a scheduled job, are out of scope for v1 but must fit the same configuration. | Decided (D-6) |
| FR-STAT-6 | The session-start trigger respects hook budgets. It injects the cached state immediately, and any network evaluation runs detached in the background. The hook never waits on the network (FR-HOOK-7). | Confirmed (D-17) |
| FR-STAT-7 | The session-start context includes an FYI listing blockers that cleared since the session last saw them. It also lists the session's still-open `agent` blockers. Both lists cover **only the session's related objects** (FR-OBJ-13). Nothing else appears. | Decided (D-6) |
| FR-STAT-8 | Each blocker evaluation stores its result and timestamp, and output shows the "as of" time (see FR-OBJ-4b). | Decided (D-8) |
| FR-STAT-9 | `brot doctor` recomputes statuses from the underlying facts: blockers re-evaluated, session liveness, and whether the object still exists. The default is report-only. For each object it shows the stored status, the computed status, what changed and why, and whether a fix is recommended. It writes changes only with `--fix`. A report-only run is exempt from FR-OBJ-4a and FR-STAT-8: it computes in memory and writes no statuses or blocker results; it only appends one `doctor` entry to the action log. | Decided (D-8) |
| FR-STAT-10 | `brot doctor` scope flags: `--object <id>`, `--session <id>`, `--type <t>`, `--all` (the default is the calling session's related objects, FR-OBJ-13). Output warns that `--all` makes a network call for every checked blocker. | Decided (D-8) |
| FR-STAT-4 | Every command supports `--json` with a stable schema. | Confirmed (D-17) |

## 7. Safe deletion (FR-DEL)

| ID | Requirement | Status |
|---|---|---|
| FR-DEL-1 | Every cleanup command runs a sanity pass before acting. It produces the full resolved set of paths and resources it would touch. | Confirmed (D-17) |
| FR-DEL-2 | The sanity pass resolves symlinks. Any link that resolves outside the target tree is flagged, and a recursive delete refuses to proceed. | Confirmed (D-17) |
| FR-DEL-3 | A configurable deny list of protected paths and prefixes always blocks deletion. No flag overrides it (`--force` and `--force-agent` included). To delete a protected path, a human first edits the deny list in config. | Decided (D-15) |
| FR-DEL-3a | Default deny list: exact paths `/`, `$HOME`, and every primary git repository root (a directory whose `.git` is a directory; a registered linked worktree, whose `.git` is a file, is not a repo root for this rule and is gated by FR-DEL-4 instead); prefixes `/System`, `/usr`, `/bin`, `/sbin`, `/etc`, `/Library`, `~/.ssh`, `~/.gnupg`, and `brot`'s own data dir. Inside the data dir, only `brot restore` and `brot purge` may remove entries of the quarantine area that the database records as quarantined items (FR-DEL-11); the database, config, and everything else stay protected. This is a rule of the list itself, not a flag override (FR-DEL-3). | Confirmed (D-17) |
| FR-DEL-4 | Type-specific checks gate every clean (they are the safety net under D-3). `worktree`: no uncommitted or untracked changes, and every commit is reachable from a remote branch. Local `branch`: merged into its base, its head commit exists on a remote, or (amended in P30, controlled by `[clean] check-pr-merge = "auto" \| "never"`, default `"auto"`) deterministically matched by a merged GitHub PR (`local_sha == headRefOid` or local ancestry into `headRefOid`, failing safe to `BROT504:unmerged` offline or when local commits extend past `headRefOid`). Remote `branch` (amended in P31, superseding retired P11): hard-refuses the repository's default branch (`BROT504:default-branch`, never overridable, checked via both `refs/remotes/<remote>/HEAD` and `git ls-remote --symref HEAD`), verifies remote URL has not drifted (`BROT507`) and local repository completeness in `backup-ref` mode (`BROT504:partial-clone`), passes (`low` risk) when already absent on the remote (`MarkOnly`) or matched by a merged GitHub PR at the exact remote SHA (`S == headRefOid`), refuses `BROT504:pr-open` for open PRs, `BROT504:pr-closed-unmerged` for closed unmerged PRs, and `BROT504:unmerged` for post-merge remote commits, no PR, offline/unauthenticated `gh`, or non-GitHub remotes in delete mode; retains exact remote SHA under a local backup ref and leases deletion to it (`FR-DEL-7`). `pr`: cleaning a merged or closed PR passes as `low` risk and marks it cleaned; cleaning an open PR refuses with overridable `BROT504:pr-open` (`soft-risk`) and closes it only when explicitly overridden, preserving the remote head branch (amended P27). `file` / `directory`: sanity pass (FR-DEL-1–3). | Confirmed (D-17; amended P27, P30, P31) |
| FR-DEL-5 | `--dry-run` prints the plan with no side effects. | Confirmed (D-17) |
| FR-DEL-6 | Only registered objects can be cleaned by `brot`. | Confirmed (D-17) |
| FR-DEL-7 | `brot` executes git-remote cleanup itself: it deletes remote branches and closes PRs (`gh pr close`). Amended in P31 (superseding retired P11): for GitHub remote branches (`backup-ref` default mode), before deleting a remote branch, `brot` verifies local repo completeness, fetches the exact branch ref (`git fetch --no-tags --no-write-fetch-head -- <remote> refs/heads/<name>:refs/brot/backup/<object-id>/<k>`), verifies the fetched SHA and reachable object walk, records the held `backup_refs` row so `brot object restore <id>` pushes the ref back with an empty lease (`BROT507` if occupied), executes the leased full-ref delete (`git push --force-with-lease=refs/heads/<name>:<sha> -- <remote> :refs/heads/<name>`, never matching tags), and prunes any stale local tracking ref best-effort; if the remote head moved, `brot` refuses (`BROT509`) and reports the new head. Non-GitHub remotes default cleanly to `print` mode (P05 print-only fallback). | Decided (D-2; restored & scoped P31) |
| FR-DEL-8 | Agents may run cleanup autonomously when every check passes under the default `auto` policy (no confirmation prompt is needed without a TTY). Amended in Phase 2 (P22, D-3): `[clean] policy` (`confirm-each`, `confirm-batch`, `auto-low-risk`, `auto`, `direct`) controls when confirmation is required, and `hard-stop` refusals are never bypassed. | Decided (D-3; amended P22) |
| FR-DEL-9 | `--force` (a human, TTY required) and `--force-agent` (no TTY required) both override type-check and sanity-pass refusals. Neither overrides the deny list (FR-DEL-3). `--force-agent` requires `--reason <text>`. Every override is logged with the session, trust level, and reason, and is listed in `brot status`. | Decided (D-3, D-15) |
| FR-DEL-10 | The delete mode is configurable globally (`file`/`directory`: `quarantine`, `trash`, or `hard`), per object type (`[delete.mode-by-type]`), and per command (`--mode`). Amended in Phase 2 (P23, D-4; updated P28, P31): `worktree` defaults to `archive` for live linked worktrees (falling back cleanly to `backup-ref` for stale entries) and accepts `archive` \| `backup-ref` \| `hard`; local `branch` defaults to `backup-ref` and accepts `backup-ref` \| `hard`; `remote-branch` defaults to `backup-ref` for GitHub remotes and `print` for non-GitHub remotes, and accepts `backup-ref` \| `print` \| `hard` (project configs forbid `hard` and forbid loosening `print` to `backup-ref`); `pr` uses `close` (keep branch); invalid type/mode pairs fail with `BROT201`/`BROT203`, and project configs still forbid `hard`. | Decided (D-4; amended P23, P28, P31) |
| FR-DEL-11 | `quarantine` mode moves the item to a `brot`-managed area on the same volume and records its original path. `brot restore <id>` puts it back; it refuses if the original path is now occupied (`BROT507`). `brot purge` removes quarantined items older than the retention window. Amended in Phase 2 (P23, D-4; updated P28, P29, P31): `worktree` `archive` (default for live worktrees) stores a central archive bundle (HEAD backup ref, staged/unstaged patches, untracked files except ignored ones) restored by `brot object restore <id>` (`BROT507` if occupied); local `branch`, `remote-branch`, and `worktree` `backup-ref` cleans record `refs/brot/backup/<id>/<k>` in `backup_refs` (never `refs/tags/*`), surface in `brot quarantine list`, restore via `brot object restore <id>` (`BROT507` if branch/path exists), and purge on the unified `delete.quarantine-retention` window (`14d` default) plus oldest-first `delete.quarantine-max-size` (`10GiB` default, `0`/`unlimited` disables) via `brot quarantine purge` (removing worktree archive bundles and linked backup refs together without running `git gc`). Opportunistic maintenance is controlled by user/system-only `delete.auto-purge` (`background` default via detached lock-guarded child, `notify` via concise `stderr` notice gated by TTY/`delete.notify-when-non-tty` and suppressed by `--quiet`, or `off`), never firing on `brot hook` tool paths. | Decided (D-4; amended P23, P28, P29, P31) |
| FR-DEL-12 | `trash` mode uses the macOS Trash through the system API. It is available only on macOS; on other platforms, choosing it is a configuration error. | Decided (D-4) |
| FR-DEL-13 | `hard` mode unlinks the item immediately. | Decided (D-4) |
| FR-DEL-14 | The default mode is `quarantine`, with a 14-day retention window. A cross-volume quarantine is a copy, then verify, then delete. | Confirmed (D-17) |

## 8. Cloud resources (FR-CLOUD)

| ID | Requirement | Status |
|---|---|---|
| FR-CLOUD-1 | Cloud resources are registered with provider, account/project, region, resource type, and resource ID. | Confirmed (D-17) |
| FR-CLOUD-2 | Cloud state checks, when they run, use the user's existing provider CLI and credentials. `brot` stores no secrets. | Confirmed (D-17) |
| FR-CLOUD-3 | `brot` never deletes a cloud resource. Each cloud record stores a delete command, supplied at registration. `brot clean` prints it for a human or agent to run, and never executes it. | Decided (D-2, D-13) |
| FR-CLOUD-5 | In v1 `brot` has no built-in provider checks. A cloud object is confirmed gone by `brot mark-cleaned` (FR-OBJ-12), or by its check command (FR-CLOUD-6) when one is registered. Built-in checks are deferred to Q-EXT. | Decided (D-13) |
| FR-CLOUD-6 | A cloud object may carry a user-supplied check command. `brot` runs it on demand, from `brot doctor`, and before `mark-cleaned`. Exit 0 means the resource exists, exit 1 means it is gone, and any other exit or a timeout means unknown. | Decided (D-13) |
| FR-CLOUD-7 | Safety rules for check commands. (a) Only a `human`-source call (TTY, D-14) can set or change a check command; agent, hook, and unattributed calls cannot. (b) It runs as an argument vector with no shell, so it has no pipes and no expansion. (c) It has a timeout (default 30 s). (d) It never runs inside a hook. (e) Only its exit code is used; its output is logged, never interpreted. (f) Every run is recorded in the action log. | Confirmed (D-17) |
| FR-CLOUD-4 | The model allows cloud execution to be added later without schema changes. | Decided (D-2) |

## 9. Storage (NFR-STO)

| ID | Requirement | Status |
|---|---|---|
| NFR-STO-1 | One SQLite database per machine. | Decided (brief) |
| NFR-STO-2 | Safe concurrent writes from many sessions at once (WAL mode, busy timeout, short transactions). | Confirmed (D-17) |
| NFR-STO-3 | Versioned schema migrations, applied automatically and forward-only, with a backup taken before each migration. | Confirmed (D-17) |
| NFR-STO-4 | `brot export` / `brot import` in JSON for backup and inspection. | Confirmed (D-17) |
| NFR-STO-5 | Database location follows the org CLI Design Standard's XDG chain (`cli-standards` §5): `$XDG_DATA_HOME/brot/brot.db`, defaulting to `~/.local/share/brot/brot.db`, with the quarantine area at `…/brot/quarantine/`. Overridable with `BROT_DB`. Config lives in `$XDG_CONFIG_HOME/brot/`. | Confirmed (D-17, per standard) |
| NFR-STO-6 | Cleaned objects and their action logs are kept indefinitely. Nothing is pruned automatically. | Decided (D-11) |
| NFR-STO-7 | `brot prune --cleaned-before <date>` runs `brot export` first, then deletes only records whose status is `cleaned` or `gone` and whose last action is older than the given date. It supports `--dry-run`. | Decided (D-11) |

## 10. Non-functional (NFR)

| ID | Requirement | Status |
|---|---|---|
| NFR-1 | Written in Rust; the binary is named `brot`. | Decided (brief) |
| NFR-1a | Shipped as a single self-contained binary with SQLite bundled. | Confirmed (D-17) |
| NFR-2 | Makes network calls only for: (a) blocker and cloud state checks, run by an explicit command or by a configured evaluation trigger (FR-STAT-5, including the background session-start refresh in FR-STAT-6); and (b) git-remote cleanup, remote restore, remote crash recovery, and PR merge verification during `brot clean` / `brot object restore` / `brot doctor --fix` (FR-DEL-4/FR-DEL-7: `gh pr view`, `gh pr close`, `gh pr list` for GitHub branches when `[clean] check-pr-merge = "auto"`, and from P31 `git ls-remote`, `git fetch --no-tags --no-write-fetch-head`, and leased `git push --force-with-lease` for remote branches in `backup-ref`/`hard` mode — never in `print` mode and never in `brot hook`). Nothing else touches the network. | Confirmed (D-17; amended P30, P31) |
| NFR-3 | Follows the org CLI Design Standard (`cli-standards` skill) for exit codes, flags, and config paths. | Confirmed (D-17) |
| NFR-4 | Stack choices follow the `smorinlabs/rs-launch-blueprint` P02 research decisions, pinned to a commit: R60 (`clap` derive), R05 (synchronous library and CLI, no async runtime), R67 (error and exit-code contract), R57 (`etcetera` XDG paths), R58 (`tracing`), R32 and R33 (test stack), and R02 (workspace layout, without the web package). Pin: tag `v0.2.0` (merge commit `4deb25c8`). The cited decisions are identical to the earlier pre-merge pin `27dc3395`. R69 (web framework) is reopened in that release but is not cited, since `brot` has no web service. SQLite access, which the blueprint does not cover, is chosen in the design phase within NFR-1a. Where `brot` departs from a decision, the design records why. | Decided (D-18) |

## 11. Open questions

| ID | Question | Status |
|---|---|---|
| Q-EXT | Extensibility of object types through callbacks or plugins. T7 (`simonw/llm` plugin pattern research) informed this. | **Seam decided (D-20); loading method deferred** (OOS-5) |
| Q-CHAIN | D-7 scopes "related objects" by session ID. After `/clear` or a fork, the new ID has no actions on the earlier objects. Should `continues` / `forked_from` links (FR-SES-3) widen the default scope? | **Resolved (D-21):** `continues` and `spawned` widen it; `forked_from` does not (hint line instead). See FR-OBJ-13. |

## 12. Out of scope (v1)

Confirmed by the user in D-12 (2026-11-12).

| ID | Out of scope | Note |
|---|---|---|
| OOS-1 | The agent-facing plugin and skill | Task T4. |
| OOS-2 | Milestones and implementation design | Done in the design phase: `design.md` and `../PROJECTS.md`. |
| OOS-3 | A pre-tool guard hook that blocks raw deletes | D-5. Out of scope for v1; adopted in Phase 2 (P24, `v0.9.0`) as an opt-in `[guard] mode = "off" \| "warn" \| "block"` (default `"off"`). |
| OOS-4 | `brot` deleting cloud resources | D-2. `brot` prints the command instead. |
| OOS-5 | Pluggable object types and providers | The internal `ObjectType` trait and its contract tests are in scope (D-20). Loading types from outside the binary (external binaries, Cargo features, or WASM) stays out of scope for v1. |
| OOS-6 | A background daemon or scheduled job | D-6. Triggers must still fit the same config (FR-STAT-5). |
| OOS-7 | Syncing the registry across machines | Explicitly excluded. `brot` is per-machine. Export/import moves data between machines but does not sync. |
| OOS-8 | Remote and cloud agent sessions (for example claude.ai/code web sessions, Codex cloud tasks) | `brot` is for a machine the user works on directly. A remote VM used like a local machine (for example an AWS host you SSH into and run agents on) is in scope, because `brot` simply runs there as its own machine. |
| OOS-9 | Windows | macOS and Linux only. |
| OOS-10 | Recovering or reopening sessions | That is `lost-sessions` (T6). `brot` only records where sessions live. |
| OOS-11 | A shared multi-user or team database | Explicitly not a supported use. |
| OOS-12 | A GUI or a TUI | v1 is CLI only, with `--json`. A TUI is a possible v2. |

## 13. Sources

- Claude Code: https://code.claude.com/docs/en/hooks, /env-vars, /sessions, /claude-directory, /cli-reference, /plugins-reference (fetched 2026-11-12).
- Codex: https://learn.chatgpt.com/docs/hooks; https://learn.chatgpt.com/docs/config-file/config-advanced; openai/codex source `codex-rs/protocol/src/shell_environment.rs`, `codex-rs/core/src/exec_env.rs`, `codex-rs/core/src/thread_startup_metadata.rs`; `sdk/typescript/README.md`.
- OpenCode: https://opencode.ai/docs/plugins/, https://opencode.ai/docs/build/plugins/server.md, https://opencode.ai/docs/build/plugins/migrate-v1.md; anomalyco/opencode @ 33aefad1 (`packages/plugin/src/effect/tool.ts`, `shell.ts`; `packages/client/src/promise/generated/types.ts`; `packages/cli/src/database-path.ts`).
- Muse: web-search result recorded in `research/muse.md`. Local sources: `muse --help` / `muse plugins hook --help` / `muse sessions --help`, `strings` on `~/.local/bin/muse-bin-1.4.15-R8339.1`, `~/.orca/agent-hooks/muse-hooks.json`, and superpowers 7.0.0 `.muse-plugin/plugin.json`. Muse rows marked ❓ are string-presence evidence only.
- Pi (`@earendil-works/pi` 1.10.0): recorded with citations in `research/pi.md` (Pi `packages/coding-agent/docs/{extensions,environment-variables,sessions,session-format,packages,skills}.md`, Pi source, and isolated live runs on `pi 1.10.0`, 2026-12-17).
