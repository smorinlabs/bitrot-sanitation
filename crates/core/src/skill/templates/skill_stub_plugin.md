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

Run `brot skill view -o table` and follow its guide and topic routing table.
Once per session, compare `brot --version -o json` against `../../compat.toml`;
if out of range or missing capabilities, report installed version, required
range, and missing capabilities. Require actual loaded guide content before
running cleanup, `--force-agent`, or `brot quarantine purge`.

If `brot` is missing, tell the user to run
`cargo install --git https://github.com/smorinlabs/bitrot-sanitation.git --locked`
and stop registering (never keep a substitute registry in notes). If
`brot skill view -o table` fails, inspect `brot --version -o json` and
`brot --help`: you may run read-only checks and register, but withhold cleanup,
`--force-agent`, and `brot quarantine purge` until actual guidance loads.
