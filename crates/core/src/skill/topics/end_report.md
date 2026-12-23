# End-of-session report

When wrapping up a session ("tie this off", "done for today", handoff), gather
live state first (start with read-only `brot status` and `brot sweep --dry-run`):

```sh
brot status -o json
brot sweep --dry-run
brot object list -o json
brot object list --all -o json
brot blocker list -o json
brot quarantine list -o json
```

Note: all read commands above (`status`, `sweep --dry-run`, `object list`,
`blocker list`, `quarantine list`, `session list`, and report-only `doctor`)
are 100% read-only—they perform zero database writes and never spawn background
workers. By default `[delete] auto-purge = "notify"` and `[reconcile] mode = "notify"`;
when maintenance is due, JSON output includes `"maintenance_due": true` so you
can offer to run `brot maintain --dry-run` (or `brot maintain --yes` if the
user approves). Report recoverability as of the check.

## What to include

1. **Outstanding objects in session scope.** Inspect creator attribution before
   claiming this session created every object returned by `brot object list`
   (which includes continued and spawned sessions). For each object, report:
   - its object ID (`obj_<n>`), type, and locator;
   - its lifecycle status (`active`, `blocked`, `keep`, etc.) and any separate
     boolean flags (`needs_validation`, `orphaned`, `overridden`); note that a
     `keep` object stays `keep` even when open blockers exist;
   - every open blocker (agent blockers first, then checked blockers);
   - the exact `brot object clean <obj>` command that will clean it once
     unblocked.
2. **Orphaned objects in the current directory/workspace.** Filter the
   `brot object list --all -o json` output by workspace path and `orphaned: true`
   so unrelated orphans in the same workspace are not missed. Offer to adopt
   them (`brot object adopt <obj>` or `brot session adopt <ses>`). Never clean
   an orphaned object this session has not adopted.
3. **Held quarantine items and backup refs.** Mention how many items/archives
   and Git backup refs are held (`brot quarantine list`), noting that held items
   stay recoverable as of the check until automatic retention/size-cap eviction
   or an explicit human `brot quarantine purge`.

## Scope boundary

The `brot` end report covers registry-tracked objects only. General session
loose ends outside the `brot` registry (unpushed commits on long-lived branches,
running background processes, unkept promises) belong to `session-loose-ends`.

## See also

- `brot skill view cleanup -o table` — executing approved cleanups before closing out
- `brot skill view blockers -o table` — resolving remaining blockers
