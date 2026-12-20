# brot

`brot` is a per-machine registry of objects coding agents create, paired with a
safe cleanup pipeline. Harness hooks (`brot hook <harness> <event>` across
Claude Code, Codex, Muse, OpenCode, Antigravity, Borg One, Pi, and DeepSeek
Harness) auto-capture supported creations (`C*`), auto-close tracked objects on
external deletes (`X*`), preserve session/post-compact context, and run the
optional pre-tool raw-delete guard (`G*`). Start with `brot status` (strictly
read-only) and `brot sweep` (zero-override safe cleanup), dropping down to
`brot object clean` only for targeted cleans or explicit user-approved overrides.

> **NEVER RAW-DELETE A TRACKED OBJECT.** Use `brot sweep` for safe batch
> cleanup or `brot object clean` for targeted items (for cloud objects, run
> only the user-approved printed delete command, then `brot object mark-cleaned`).
> Register untracked items first.

## Core rules

- **Start with `brot status` and `brot sweep`:** Run `brot status` (100%
  read-only; add `--details` or `--explain <obj>`, or `--json`) to inspect
  session/repo scope and every safety check (`K101`–`K405`). Run `brot sweep`
  (`--dry-run` to preview, `--offline` or `--local-only` to bound network,
  `--fetch` to refresh `refs/remotes/*` only) to auto-reconcile and safely clean
  every low-risk reversible item in authority without `--force` or `--override`.
- **Verify hooks on first use:** Check `brot session view <ses> -o json`
  (treating missing sessions or `session.start_source: "unknown"` as unverified)
  and, after a capturable command, inspect `brot object view <obj> -o json` for
  a matching current-session `source: "hook"` entry in `object.registration_list[]`.
  If hooks are silent, report unverified once per cause and load
  `brot skill view degraded-modes -o table`.
- **Follow `[clean] policy`:** Policy governs consent only, never the safety
  ceiling. Under `confirm-batch`, show `brot sweep --dry-run`, get explicit
  approval, and run `brot sweep --on-behalf-of user --yes`. Under
  `confirm-each` (where `brot sweep` stays report-only for non-TTY agents) or
  `auto-low-risk` on `soft-risk`, preview and get approval per object
  (`brot object clean <obj> --dry-run -o json`), then run separate
  `brot object clean <obj> --on-behalf-of user --yes` calls (or have the user
  run `brot sweep` interactively at a TTY). Never pass `--on-behalf-of user`
  unapproved.
- **Respect refusals and read-only checks:** Inspect check definitions with
  `brot check list` and `brot check view <id>`. Never bypass `hard-stop` or
  deny-list (`BROT505`). Never pass `--force-agent` unasked — only on explicit
  user request with `--reason` via `brot object clean`.
- **Never purge unprompted or fabricate a registry:** Never run
  `brot quarantine purge` unasked or clean an unadopted orphan. If `brot` is
  missing or broken, report it; do not keep a substitute registry in notes.

## Topic routing (progressive disclosure)

| When you need to… | Run |
|---|---|
| Register missed objects, validate captures, inspect `brot status`, or link sessions | `brot skill view registration -o table` |
| Add, evaluate, list, or resolve checked and free-text blockers | `brot skill view blockers -o table` |
| Run `brot sweep`, `brot check list`, `brot object clean`, `[clean] policy`, `reconcile`, restore, purge | `brot skill view cleanup -o table` |
| Diagnose missing `brot`, uninitialized DB, broken hooks, or attribution gaps | `brot skill view degraded-modes -o table` |
| Wrap up ("tie this off", "done for today") and write the end-of-session report | `brot skill view end-report -o table` |
| Inspect or explain built-in and custom capture/close/guard hook rules | `brot skill view rules -o table` |
| Track, check, print-clean, or mark-cleaned cloud resources | `brot skill view cloud -o table` |

For exact flags and live state, query the CLI directly: `brot --help`,
`brot status`, `brot check list`, `brot config view --show-origin -o json`,
`brot rule list`, and `brot skill list`.

## Red flags

| Thought | Reality |
|---|---|
| "It's just a scratch file, `rm` is fine" | Raw `rm` skips safety checks, trips `[guard]`, and logs a bypass or stale state. Use `brot sweep` or `brot object clean`. |
| "The branch is pushed, so it's safe to delete" | Pushed != Done. Open PRs (`K201`) and unmerged tips (`K104`/`K202`) stay in `Data at risk`; run `brot status` first. |
| "Dry run looks fine, pass `--on-behalf-of user --yes`" | Check `effective_policy` and `risk_class`. Only explicit user confirmation authorizes `--on-behalf-of user --yes`. |
| "A hard stop, I'll pass `--force-agent`" | Hard stops cannot be bypassed; `brot sweep` forbids override flags, and `object clean --force-agent` needs explicit user `--reason`. |
| "This orphaned worktree is dead, clean it" | Agents never sweep others' orphans. Ask first and adopt (`brot object adopt <obj>`) or let a human run `brot sweep` at a TTY. |
