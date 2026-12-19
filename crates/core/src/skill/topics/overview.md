# brot

`brot` is a per-machine registry of objects coding agents create, paired with a
safe cleanup pipeline. Harness hooks (`brot hook <harness> <event>`) capture
supported creations in the background, preserve session/subagent lineage and
post-compaction context, and run the optional pre-tool raw-delete guard. You
handle judgment: registering what hooks miss, validating captures, managing
blockers and `[clean] policy`, running reversible clean/restore, and writing the
end-of-session report.

> **NEVER RAW-DELETE A TRACKED OBJECT.** Use `brot object clean` for every local
> or Git object (for cloud objects, run only the user-approved printed delete
> command, then `brot object mark-cleaned`). Register untracked items first.

## Core rules

- **Verify hooks on first use:** Check the `Harness hooks` line above and, after
  creating a tracked artifact, confirm `brot object list -o json` recorded it.
  If hooks are missing or silent, load `brot skill view degraded-modes` and
  report each cause once per session.
- **Dry run first:** Always run `brot object clean <obj> --dry-run -o json`
  (`-o json` selects output format only and never replaces `--dry-run`). Read
  `effective_policy`, `risk_class`, `mode`, `restore_command`, and `refusals[]`.
- **Follow `[clean] policy`:** Under `confirm-each`, `confirm-batch`, or
  `auto-low-risk` on a `soft-risk` item, show the dry-run plan, get explicit user
  approval, and pass `--on-behalf-of user --yes`. Never pass `--on-behalf-of user`
  without explicit approval in this session.
- **Respect refusals:** Hard stops (`hard-stop`) and deny-list matches (`BROT505`)
  are never bypassed. Never use `--force-agent` on your own — only when the user
  explicitly asks, passing their words as `--reason`.
- **Never purge unprompted:** Do not run `brot quarantine purge` unless the user
  asks. Never clean an orphaned object before adopting it with user agreement.
- **Never fabricate a registry:** If `brot` is missing or broken, report it; do
  not maintain a substitute registry in notes or files.

## Topic routing (progressive disclosure)

Load only the topic you need for the task at hand:

| When you need to… | Run |
|---|---|
| Register missed objects, check `needs_validation`, inspect status, or link sessions | `brot skill view registration` |
| Add, evaluate, list, or resolve checked and free-text blockers | `brot skill view blockers` |
| Run dry-run/clean, apply `[clean] policy`, handle refusals, restore, adopt, or purge | `brot skill view cleanup` |
| Diagnose missing `brot`, uninitialized DB, broken hooks, or failed registrations | `brot skill view degraded-modes` |
| Wrap up ("tie this off", "done for today") and write the end-of-session report | `brot skill view end-report` |
| Inspect or explain built-in and custom capture/guard hook rules | `brot skill view rules` |
| Track, check, print-clean, or mark-cleaned cloud resources | `brot skill view cloud` |

For exact flags and live state, use Layer 3 CLI introspection instead of guessing:
`brot --help`, `brot config view --show-origin -o json`, `brot rule list`, and
`brot skill list` (or `brot skill view --all` for the full guide).

## Red flags

| Thought | Reality |
|---|---|
| "It's just a scratch file, `rm` is fine" | If tracked, `rm` skips safety checks, leaves stale state, and trips `[guard]` when enabled. Clean through `brot object clean`. |
| "The hook probably registered it" | Hooks fail silently. Verify with `brot object list` and see `brot skill view degraded-modes`. |
| "Dry run looks fine, pass `--on-behalf-of user --yes`" | Check `effective_policy` and `risk_class`. Only explicit user confirmation authorizes `--on-behalf-of user --yes`. |
| "A hard stop, I'll pass `--force-agent`" | Hard stops cannot be bypassed under any policy, and `--force-agent` requires explicit user instruction as `--reason`. |
| "This orphaned worktree is dead, clean it" | Ask first and adopt it (`brot object adopt <obj>`) before cleaning. |
