# brot — live state: `brot session current -o json` and `brot status -o json`

`brot` is a per-machine registry of objects coding agents create, paired with a
safe cleanup pipeline. Harness hooks (`brot hook <harness> <event>` across
Claude Code, Codex, Muse, OpenCode, Antigravity, Borg One, Pi, and DeepSeek
Harness) auto-capture supported creations (`C*`), auto-close tracked objects on
external deletes (`X*`), preserve session/post-compact context, and run the
optional pre-tool raw-delete guard (`G*`). This guide is 100% pure static: run
`brot session current -o json` for live identity, config, DB, and hook status,
`brot status -o json` for tracked objects and safety checks (`K101`–`K405`), and
`brot sweep` for zero-override safe cleanup.

> **NEVER RAW-DELETE A TRACKED OBJECT.** Use `brot sweep` for safe batch
> cleanup or `brot object clean` for targeted items (for cloud objects, run
> only the user-approved printed delete command, then `brot object mark-cleaned`).
> Register untracked items first.

## Core rules

- **Introspect first (zero writes, zero probes):** Run
  `brot session current -o json` to confirm caller attribution, session
  registration (`session.start_hook_verified`), effective `[clean] policy`,
  database readiness, and current harness hook configuration in one call. Run
  `brot status -o json` (100% read-only; add `--details` or `--explain <obj>`)
  to inspect tracked objects and safety checks (`K101`–`K405`), and
  `brot session report -o json` for a single-call end-of-session report. If
  `brot session current -o json` shows broken hooks, missing DB, or
  unattributed calls, load `brot skill view degraded-modes -o table`.
- **Follow `[clean] policy` with plan-bound approval:** Policy governs consent
  only, never the safety ceiling. Under `confirm-each`, preview and approve one
  object at a time with `brot object clean <obj> --dry-run -o json` (multi-item
  `brot sweep` refuses `BROT205`). Under `confirm-batch` or `auto-low-risk` on
  `soft-risk`, preview with `brot sweep --dry-run -o json` or
  `brot object clean <obj> --dry-run -o json`, present the plan and
  `plan_fingerprint`, get explicit user approval, and pass
  `--expect-plan <fp> --yes` (bare `--yes` and `--on-behalf-of user --yes`
  without `--expect-plan <fp>` refuse `BROT205`; drift refuses `BROT509`).
  `--on-behalf-of user` is an audit hint only and never weakens policy.
- **Respect refusals and read-only checks:** Inspect check definitions with
  `brot check list` and `brot check view <id>`. Never bypass `hard-stop` or
  deny-list (`BROT505`). Never pass `--force-agent` unasked — only on explicit
  user request with `--reason` via `brot object clean`.
- **Never purge unprompted or fabricate a registry:** Never run
  `brot quarantine purge` or `brot maintain` unasked, and never clean an
  unadopted orphan. If `brot` is missing or broken, report it; do not keep a
  substitute registry in notes.

## Topic routing (progressive disclosure)

| When you need to… | Run |
|---|---|
| Register missed objects, validate captures, inspect `brot status`, or link sessions | `brot skill view registration -o table` |
| Add, evaluate, list, or resolve checked and free-text blockers | `brot skill view blockers -o table` |
| Defer cleanup when a session, shell or editor still uses a merged worktree (check support with `brot watch create --help`) | `brot skill view cleanup -o table` |
| Review `brot handoff list`, `brot sweep`, `brot check list`, `brot object clean`, `[clean] policy`, `reconcile`, restore, purge | `brot skill view cleanup -o table` |
| Diagnose missing `brot`, uninitialized DB, broken hooks, or attribution gaps | `brot skill view degraded-modes -o table` |
| Wrap up ("tie this off", "done for today") with `brot session report -o json` | `brot skill view end-report -o table` |
| Inspect or explain built-in and custom capture/close/guard hook rules | `brot skill view rules -o table` |
| Track, check, print-clean, or mark-cleaned cloud resources | `brot skill view cloud -o table` |

For exact flags and live state, query the CLI directly: `brot --help`,
`brot session current -o json`, `brot status -o json`, `brot check list`,
`brot config view --show-origin -o json`, `brot rule list`, and `brot skill list`.

## Red flags

| Thought | Reality |
|---|---|
| "It's just a scratch file, `rm` is fine" | Raw `rm` skips safety checks, trips `[guard]`, and logs a bypass or stale state. Use `brot sweep` or `brot object clean`. |
| "The branch is pushed, so it's safe to delete" | Pushed != Done. Open PRs (`K201`) and unmerged tips (`K104`/`K202`) stay in `Not finished`; run `brot status` first. |
| "Dry run looks fine, pass `--yes` or `--on-behalf-of user`" | Check `effective_policy` and `risk_class`. Only explicit user confirmation authorizes `--expect-plan <fp> --yes`; `--on-behalf-of user` never loosens policy. |
| "A hard stop, I'll pass `--force-agent`" | Hard stops cannot be bypassed; `brot sweep` forbids override flags, and `object clean --force-agent` needs explicit user `--reason`. |
| "This orphaned worktree is dead, clean it" | Agents never sweep others' orphans. Ask first and adopt (`brot object adopt <obj>`) or let a human run `brot sweep` at a TTY. |
