---
name: brot
description: "Track what this session creates (worktrees, branches, PRs, out-of-repo scratch files, cloud resources) in the brot registry and clean it up safely through brot checks instead of raw git worktree remove, git branch -D, or gh pr close. Use whenever removing or cleaning up a git worktree, branch, PR, cloud resource, or session-created scratch file (including post-merge worktree/branch cleanup), verifying hook tracking, recording blockers, checking cleanup policy, restoring soft-deleted objects, adopting orphans, or writing the end-of-session report of outstanding artifacts. Not for removing ordinary in-repo build/cache outputs (dist/, target/, node_modules/), routine code edits, or general session loose ends such as unpushed commits or zombie jobs (session-loose-ends)."
metadata:
  brot-stub: "1"
  brot-managed-by: "cli"
---
<!-- Installed by "brot skill install". Remove with "brot skill uninstall". -->

> **NEVER RAW-DELETE A TRACKED OBJECT.** Use `brot object clean` (for cloud
> objects, run only the user-approved printed delete command, then
> `brot object mark-cleaned`). Register untracked items first.

Run `brot skill view -o table` and follow the guide and topic routing table it
prints. Require actual loaded guide content before running cleanup,
`--force-agent`, or `brot quarantine purge`.

If `brot` is missing, tell the user to run
`cargo install --git https://github.com/smorinlabs/bitrot-sanitation.git --locked`
and stop registering (never keep a substitute registry in notes). If
`brot skill view -o table` fails, inspect `brot --version -o json` and
`brot --help`: you may run read-only checks and register, but withhold cleanup,
`--force-agent`, and `brot quarantine purge` until actual guidance loads.
