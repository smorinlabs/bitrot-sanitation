# brot

`brot` is a per-machine registry of objects coding agents create, paired with a
safe cleanup pipeline. Harness hooks (`brot hook <harness> <event>` across
Claude Code, Codex, Muse, OpenCode, Antigravity, Borg One, Pi, and DeepSeek
Harness) auto-capture supported creations (`C*`), auto-close tracked objects on
external deletes (`X*`), preserve session/post-compact context, and run the
optional pre-tool raw-delete guard (`G*`). You handle judgment: registering
missed objects, validating captures, managing blockers, `[clean] policy`,
`brot reconcile`, reversible clean/restore, and the end-of-session report.

> **NEVER RAW-DELETE A TRACKED OBJECT.** Use `brot object clean` for every local
> or Git object (for cloud objects, run only the user-approved printed delete
> command, then `brot object mark-cleaned`). Register untracked items first.

## Core rules

- **Verify hooks on first use:** Check `brot session view <ses> -o json`
  (treating missing sessions or `session.start_source: "unknown"` as unverified)
  and, after a capturable command, inspect `brot object view <obj> -o json` for
  a matching current-session `source: "hook"` entry in `object.registration_list[]`.
  If activity cannot be verified or hooks are silent, report it as unverified
  once per cause per session and load `brot skill view degraded-modes -o table`.
- **Dry run first:** Always run `brot object clean <obj> --dry-run -o json`
  (`-o json` selects format only, never replaces `--dry-run`). Read
  `effective_policy`, `risk_class`, `mode`, `restore_command`, and `refusals[]`.
- **Follow `[clean] policy`:** Under `confirm-each`, `confirm-batch`, or
  `auto-low-risk` on `soft-risk`, show the dry-run plan, get explicit approval,
  and pass `--on-behalf-of user --yes`. Never pass `--on-behalf-of user`
  without explicit approval in this session.
- **Respect refusals:** Never bypass `hard-stop` or deny-list (`BROT505`). Never
  pass `--force-agent` unasked — only on explicit user request with `--reason`.
- **Never purge unprompted or fabricate a registry:** Never run
  `brot quarantine purge` unasked or clean an unadopted orphan. If `brot` is
  missing or broken, report it; do not keep a substitute registry in notes.

## Topic routing (progressive disclosure)

| When you need to… | Run |
|---|---|
| Register missed objects, validate captures, inspect status, or link sessions | `brot skill view registration -o table` |
| Add, evaluate, list, or resolve checked and free-text blockers | `brot skill view blockers -o table` |
| Dry-run/clean, `[clean] policy`, `[close]`/`reconcile`, refusals, restore, adopt, purge | `brot skill view cleanup -o table` |
| Diagnose missing `brot`, uninitialized DB, broken hooks, or attribution gaps | `brot skill view degraded-modes -o table` |
| Wrap up ("tie this off", "done for today") and write the end-of-session report | `brot skill view end-report -o table` |
| Inspect or explain built-in and custom capture/close/guard hook rules | `brot skill view rules -o table` |
| Track, check, print-clean, or mark-cleaned cloud resources | `brot skill view cloud -o table` |

For exact flags and live state, query the CLI directly: `brot --help`,
`brot config view --show-origin -o json`, `brot rule list`,
`brot reconcile --dry-run`, and `brot skill list`.

## Red flags

| Thought | Reality |
|---|---|
| "It's just a scratch file, `rm` is fine" | Raw `rm` skips safety checks, trips `[guard]`, and logs a bypass or stale state. Use `brot object clean`. |
| "The hook probably registered it" | Hooks fail silently. Check `source=hook` via `brot object view <obj> -o json` and `brot skill view degraded-modes -o table`. |
| "Dry run looks fine, pass `--on-behalf-of user --yes`" | Check `effective_policy` and `risk_class`. Only explicit user confirmation authorizes `--on-behalf-of user --yes`. |
| "A hard stop, I'll pass `--force-agent`" | Hard stops cannot be bypassed; `--force-agent` requires explicit user instruction as `--reason`. |
| "This orphaned worktree is dead, clean it" | Ask first and adopt it (`brot object adopt <obj>`) before cleaning. |
