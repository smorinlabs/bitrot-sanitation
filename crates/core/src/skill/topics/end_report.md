# End-of-session report

When wrapping up a session ("tie this off", "done for today", handoff), gather
live state first:

```sh
brot object list -o json
brot blocker list -o json
brot quarantine list -o json
```

## What to include

1. **Outstanding objects created by this session.** For each one, report:
   - its object ID (`obj_<n>`), type, and locator;
   - its current status (`active`, `blocked`, `needs_validation`, `keep`);
   - every open blocker (agent blockers first, then checked blockers);
   - the exact `brot object clean <obj>` command that will clean it once
     unblocked.
2. **Orphaned objects in the current directory/workspace.** List them separately
   and offer to adopt them (`brot object adopt <obj>` or
   `brot session adopt <ses>`). Never clean an orphaned object this session has
   not adopted.
3. **Held quarantine items and backup refs.** Mention how many items/archives
   and Git backup refs are held (`brot quarantine list`), noting that they stay
   recoverable via `brot object restore <obj>` until auto-purge or an explicit
   human `brot quarantine purge`.

## Scope boundary

The `brot` end report covers registry-tracked objects only. General session
loose ends outside the `brot` registry (unpushed commits on long-lived branches,
running background processes, unkept promises) belong to `session-loose-ends`.

## See also

- `brot skill view cleanup` — executing approved cleanups before closing out
- `brot skill view blockers` — resolving remaining blockers
