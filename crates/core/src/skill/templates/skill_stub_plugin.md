---
name: brot
description: "Track what this session creates (worktrees, branches, PRs, files, cloud resources) in the brot registry and clean it up safely through brot's checks. Use when registering an object, recording what blocks its cleanup, checking status or cleanup policy, cleaning up, restoring soft-deleted objects, writing the end-of-session report of outstanding objects, adopting orphaned objects, or linking sessions. Not for general session loose ends such as unpushed commits or zombie jobs (session-loose-ends)."
metadata:
  brot-stub: "1"
---
<!-- Shipped by smorinlabs/bitrot-sanitation-skill. Manage via your harness plugin manager. -->

> **NEVER DELETE A TRACKED OBJECT EXCEPT THROUGH `brot object clean`.** No raw
> `rm`, `git worktree remove`, `git branch -D`, `gh pr close`, or cloud delete
> for anything `brot` tracks; register untracked items first, then clean through
> `brot`.

Run `brot skill view` and follow the guide and topic routing table it prints.
The guide ships inside the installed `brot` binary, so it always matches that
version's commands, cleanup policies, and refusals.

If `brot` is missing, tell the user to install it and stop registering (do not
keep a substitute registry in notes or files). If `brot skill view` fails, the
installed `brot` predates the built-in guide: start with `brot --version -o json`,
`brot config view --show-origin -o json`, and `brot --help`.
