---
name: brot
description: "Track what this session creates (worktrees, branches, PRs, files, cloud resources) in the brot registry and clean it up safely through brot's checks. Use when registering an object, recording what blocks its cleanup, checking status or cleanup policy, cleaning up, restoring soft-deleted objects, writing the end-of-session report of outstanding objects, adopting orphaned objects, or linking sessions. Not for general session loose ends such as unpushed commits or zombie jobs (session-loose-ends)."
metadata:
  brot-stub: "1"
  brot-managed-by: "plugin"
---
<!-- Shipped by smorinlabs/bitrot-sanitation-skill. Manage via your harness plugin manager. -->

> **NEVER RAW-DELETE A TRACKED OBJECT.** Use `brot object clean` (for cloud
> objects, run only the user-approved printed delete command, then
> `brot object mark-cleaned`). Register untracked items first.

Run `brot skill view -o table` and follow the guide and topic routing table it
prints (and check `brot --version -o json` against `../../compat.toml` once per
session). Require actual guide content before running cleanup, `--force-agent`,
or `brot quarantine purge`.

If `brot` is missing, tell the user to install it and stop registering (never
keep a substitute registry in notes). If `brot skill view -o table` fails (older
binary or env error), inspect `brot --version -o json` and `brot --help`: you
may do read-only checks and registration, but withhold cleanup, `--force-agent`,
and purge until guidance loads or the user explicitly approves a `--dry-run` plan.
