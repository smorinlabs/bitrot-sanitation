# Park a local worktree or branch

Use `brot object clean --preserve-local` when you want to put away a specific
checkout while keeping the original commits recoverable. This is an explicit
choice to archive locally. It says nothing about whether a task is finished.
An unattended sweep still requires its own completion and ownership evidence.

**Protect unique work. Let delivered work follow normal retention.** A publisher
can recreate commits with different timestamps and therefore different Git
object IDs. Checking only the final files would miss a local experiment added
in one commit and reverted in the next.

| What brot can verify | Result of an authorized local archive |
|---|---|
| Original tip equals the head of a merged pull request in the same repository | Normal backup refs and retention |
| A single merged pull request matches every recreated step | Same retention, with original IDs and the ordered correspondence in the receipt |
| Unpublished work, missing or ambiguous history, or extra private refs | Protected recovery bundle and protected backup refs |
| Open pull request, GitHub lookup unavailable, another active owner or user, changed target, or unsafe files | Stop and explain the blocker |

A publisher should push the originals when possible. If it recreates them, it
should retain the original and published commit IDs for each step and the pull
request URL. Keep the published objects available locally for verification.
A helper's assertion, a patch match or a remote-tracking ref alone cannot
establish delivery. Brot independently checks Git and the forge. It never
pushes, fetches missing history or changes the pull request in this workflow.
If the configured upstream branch has a different name, brot checks both names
for open pull requests. Only the local name is used to prove delivery.

## Archive in two independent steps

The examples use a worktree registered as `obj_12` and its branch as `obj_13`.
Use IDs from this machine's `brot handoff list`. Leave the worktree first.
Commit the work to keep. Move any valuable untracked or ignored files to safe
storage. Allowed ignored caches will be discarded. Dirty or untracked files,
unknown ignored files, sensitive state, detached HEAD and initialized
submodules block this path. Use a live linked checkout with a named branch.

Preview the worktree. Inspect the evidence, ignored paths, backup refs and
recovery destination. Copy `clean.plan_fingerprint` from the JSON response into
the second command in place of `<worktree-plan>`.

```sh
brot object clean obj_12 --preserve-local --dry-run -o json
brot object clean obj_12 --preserve-local --yes --expect-plan '<worktree-plan>'
```

Only after the worktree is quarantined, preview the branch. Check the tip
against the worktree receipt and use this new fingerprint for the branch.

```sh
brot object clean obj_13 --preserve-local --dry-run -o json
brot object clean obj_13 --preserve-local --yes --expect-plan '<branch-plan>'
```

Read each object's `preservation` record. A preview lists a proposed destination.
Only a completed archive reports `verified: true`. If the branch moved or is
checked out again, keep it and review the new state. A failed second step
leaves the first recovery point available. After interruption inspect
`brot doctor` and `brot quarantine list` before retrying. Use
`brot doctor --fix --object obj_12` for a stranded claim after the process exits.

## Recovery and retention

Use `brot object restore obj_13` for the branch and then
`brot object restore obj_12` for the worktree. Resolve collisions explicitly.
Normal recovery follows the configured retention window and size cap.
Protected entries are excluded from both and from age-based purge. Only a
human at a terminal can purge the protected object's managed recovery refs by
explicit ID. The separate bundle remains on disk even after restore or purge.

Use a database directory outside the primary checkout, target checkout and
Git directory. Database export and import preserve the recovery holds and
original paths. They do not copy bundle files or transfer delegation rights.
Copy the recovery files separately when moving between computers.

The bundle is a full local Git history and may contain sensitive data.
It costs extra disk space. Losing the computer can destroy every local copy.
Keep a verified copy elsewhere if the work matters. If the original repository
is lost, fetch from the bundle into a fresh repository of the same object
format. For a worktree, use `HEAD`. For a branch, substitute the full branch
ref shown in `preservation.evidence.refs`. Inspect the fetched commit ID against
`preservation.evidence.tip` before using it.

```sh
git bundle list-heads '<bundle-path>'
git fetch '<bundle-path>' HEAD
git rev-parse FETCH_HEAD
git branch recovered FETCH_HEAD
```

Fetch any private refs listed in the receipt separately. A Git bundle does
not include ignored caches, reflogs, external large-file payloads or the
contents of separate submodule repositories.

## Delegate one terminal-owned archive

For an object registered by a human without a session owner, the human can
name one active worker, such as `ses_2`. Preview and authorize the exact same
plan from a human terminal. Strict ownership disables delegation.

```sh
brot object clean obj_12 --preserve-local --delegate-to ses_2 --dry-run
brot object clean obj_12 --preserve-local --delegate-to ses_2 \
  --yes --expect-plan '<delegation-plan>'
```

This issues permission without performing the archive. The named worker uses
its own detected session and the ordinary preservation preview and execution
shown above. If multiple agent sessions are detected, use `--session` or
`BROT_SESSION` to select the worker's detected identity. An arbitrary session ID
cannot exercise the grant. It expires after 15 minutes and is spent at claim, even
if the operation later fails. It grants no ownership, override, remote,
restore or purge rights. The branch needs its own review. The human can
withdraw an outstanding grant with
`brot object clean obj_12 --preserve-local --revoke-delegation --yes`.
Revocation cannot undo an effect that has already started.
