# End-of-session report

When wrapping up a session ("tie this off", "done for today", handoff), gather
live state in a single read-only call built on `brot status` core:

```sh
brot session report -o json
```

Optional bounds: add `--offline` (zero network), `--local-only` (read PRs, skip
remote-branch checks), `--repo <path>`, or `--all` (machine-wide). Preview a
cleanup plan separately with `brot sweep --dry-run -o json` when ready items
exist. When called unattributed (`caller.attributed == false`), `session report`
inherits `brot status`'s read-only `view_only: true` fallback (current repo
inside Git, or machine-wide outside Git)—check `brot session current -o json`
first if attribution looks unexpected.

Note: `brot session report` (along with `session current`, `status`,
`sweep --dry-run`, `object list`, `blocker list`, `quarantine list`,
`session list`, and report-only `doctor`) is 100% read-only—it performs zero
database writes and never spawns background workers. By default
`[delete] auto-purge = "notify"` and `[reconcile] mode = "notify"`; when
maintenance is due, JSON output includes `"maintenance_due": true` so you can
offer to run `brot maintain --dry-run` (or `brot maintain --yes` if the user
approves). Report recoverability as of the check.

## What to include from `brot session report -o json`

1. **Outstanding objects and readiness (`status.items[]` and `objects[]`).**
   Inspect creator attribution before claiming this session created every object
   in scope (which includes continued and spawned sessions). For each object,
   report:
   - its object ID (`obj_<n>`), type, and locator;
   - its readiness bucket (`ready`, `not-finished`, `data-at-risk`,
     `needs-review`, `blocked`, `other-sessions`, `unknown`, `pinned`,
     `quarantined`), lifecycle status (`active`, `blocked`, `keep`, etc.), and
     boolean flags (`needs_validation`, `orphaned`, `overridden`); note that a
     `keep` object stays `keep` even when open blockers exist;
   - every open blocker from `blockers[]` (agent blockers first, then checked
     blockers) and validation items from `needs_validation[]`;
   - the exact `brot sweep` or `brot object clean <obj>` command that will clean
     it once unblocked.
2. **Orphaned objects in the current workspace (`workspace_orphans[]`).**
   Report unrelated orphaned objects in the current repository or workspace and
   offer to adopt them (`brot object adopt <obj>` or `brot session adopt <ses>`).
   Never clean an orphaned object this session has not adopted.
3. **Held quarantine items and backup refs (`quarantine.held[]` and
   `quarantine.backup_refs[]`).** Mention how many items/archives and Git backup
   refs are held, noting that held items stay recoverable as of the check until
   retention/size-cap maintenance (`brot maintain`) or an explicit human
   `brot quarantine purge`.

4. **What this session may have created (`status.possibly_yours[]`).** Hooks do
   not see what a script does. These worktrees and branches are not tracked, and
   were created while a command of this session, or of a session it spawned or
   continued as, was running. Another agent may have made them in the same
   moment, and every session whose command was running is asked. Run an item's
   `register` command only if you know that your command created it: the script
   you ran says so, or the name is yours. Otherwise leave it, and do not clean
   it. `possibly_yours_incomplete[]` says what could not be checked. Both are
   absent when empty. `brot status` shows the same list. Not with `--repo`,
   `--all` or `--session`.

If `status.items[].handoffs` is present, identify each reporting session
and what it finished. Check the object's actual status separately.
Cleaned objects leave the outstanding list. Use `brot handoff list -o json`
to find your retained receipts after cleanup or `brot handoff list <obj>
-o json` for the full history of an exact object. A completion receipt
grants no disposal rights.

## Deferred worktree cleanup

If a tracked worktree is still in use, read
`brot skill view cleanup -o table` before proposing a watch. Check
`brot watch list --all --object obj_12` with the relevant ID and
`brot watch history watch_1` with the returned watch ID. Include the
deadline, last reason, and separate worktree and branch outcomes. A
detached launch is pending. An expired watch may have done nothing.
A `partial` result requires checking both objects and the archive.
For a pending watch, `brot watch explain watch_1` compares the saved state
with a live sample if supported. A local wait timeout (exit 124) leaves the
watch unchanged. Report a completed observation separately from any actual
cleanup. For a lifecycle event, include `watch.result.receipt` from JSON,
the action ID of the matching blocker decision, worker report or verified
merge. A worker report alone does not release a directory. Never start
a runner to generate a report.

## Scope boundary

The `brot` end report covers registry-tracked objects only. General session
loose ends outside the `brot` registry (unpushed commits on long-lived branches,
running background processes, unkept promises) belong to `session-loose-ends`.

## See also

- `brot skill view cleanup -o table` — executing approved cleanups before closing out
- `brot skill view blockers -o table` — resolving remaining blockers
