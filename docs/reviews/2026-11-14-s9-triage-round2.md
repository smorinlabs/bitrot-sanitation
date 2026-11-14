# Triage of the round-2 reviews of design §9 (P05-T00 gate)

Coordinator notes, 2026-11-14. Round 2 reviewed the revised text at `43a8531`.
`2026-11-14-s9-codex-round2.md` reports 11 blockers, 3 majors and 3 minors. It
confirms that the round-1 fixes for restore publication, prior-status release,
per-attempt backup names, `keep` precedence, scoped overrides and PR
postconditions hold.

## Why a threat model is needed (owner decision Q-D)

Round 2's blockers are of two kinds. Some are ordinary gaps (a fetch that
follows extra configured mappings, two databases sharing a quarantine folder,
a crash before the quarantine folder exists). Others assume a second process
that changes git or the file tree inside the few milliseconds between brot's
last check and its action (swapping a branch for a symbolic ref of the same
commit, repointing a remote between fetch and push). brot cannot lock other
programs out of a repository or a directory, so a review with no stated threat
model can always find one more such window, and the gate cannot converge.

Working default, pending owner decision Q-D:
- **In scope.** A crash or kill at any point; several brot processes at once;
  ordinary concurrent work by other tools and agents (commits, file writes,
  configuration that already exists such as extra fetch mappings, partial
  clones, bind mounts, symlinked directories). For concurrent work by other
  programs brot promises detection at defined points and effects that can be
  undone where the platform allows, not exclusion.
- **Out of scope.** A program that deliberately races brot's checks, and a
  hostile local user. Where one flag hardens against such a race (for example
  `--no-deref`), the design takes it; such cases are listed under "Guarantees
  and limits" and are not gate blockers.

## Resolutions (Codex round 2)

| # | Finding | Resolution |
|---|---|---|
| B1 | The pinned fetch still follows `remote.<name>.fetch` mappings and can overwrite an unrelated local branch | Add an empty `--refmap=` and fetch into an explicit destination only. P05-TS06 adds forced extra mappings into a local branch, a tag and a backup ref, and asserts no other ref changes |
| B2 | Two databases (`BROT_DB`) with colliding IDs share a quarantine wrapper; `hard` and purge delete the whole wrapper | The quarantine path gains a registry namespace: `<area>/<machine_id>/<obj-id>/<n>/`. The attempt directory `<n>/` is created exclusively (`mkdir`, fail if present) and every component is validated without following symlinks. Purge and `hard` delete only the recorded payload entry, then `rmdir` the now-empty wrapper; they never delete co-resident entries |
| B3 | Worktree removal is detached from the approved files and HEAD: a commit or an ignored file created after the checks is destroyed | Capture-then-verify applies to worktrees too. Effects in order: back up HEAD; rename the worktree directory into the quarantine area (exclusive rename, same volume); in the captured location re-read HEAD and re-run the full check (status with untracked and ignored files, hidden-change flags); any difference moves it back with an exclusive rename and releases the claim; otherwise `git worktree repair <captured>` and `git worktree remove <captured>`. A process that already has the directory open can still write during the last step; that residual is listed under limits |
| B4 | In a partial clone the backup ref can point at history whose blobs were never fetched | A repository with a promisor remote or `extensions.partialclone` refuses remote-branch cleanup and worktree cleanup with a new non-overridable key `partial-clone` (`BROT504`). brot does not try to materialize objects |
| B5 | `update-ref` follows a symbolic ref, so a same-SHA symbolic substitution deletes another branch | The transaction uses the non-dereferencing form (`option no-deref` before each `delete`/`verify`), and a branch or tracking ref that is symbolic refuses at stage 4 and again at step 10b |
| B6 | The remote is addressed by name after its last check; it can be repointed between fetch and push | brot reads the push URL once at step 10b, compares its credential-stripped form with the recorded URL, and then fetches from and pushes to that exact URL value held in memory, never the remote's name. The unstripped value is used only for the two commands and is never stored or logged |
| B7 | Deny entries are canonicalized with the `file` locator function, which leaves a final symlink unresolved | Deny entries keep the written path and the fully resolved path (`realpath`, final component included). Object locators keep their own rule |
| B8 | A same-device bind mount passes the `st_dev` test | Mount points are detected from the mount table as well as `st_dev`: `/proc/self/mountinfo` on Linux, `getmntinfo`/`statfs` mount names on macOS, checked for the root and every directory in the walk, and again during destructive traversal. If the mount table cannot be read, recursive effects refuse |
| B9 | Recovery promotes a captured but unverified item to `held`, which purge may then delete | Migration 3 adds `verified_at` and the expected identity (`st_dev`, `st_ino`, manifest hash) to `quarantine_items`. Only a row with `verified_at` is ever `held`. A captured item without it stays `pending`, is reported by `doctor`, is never purged, and is settled only by `object restore` |
| B10 | A free lock does not prove a destructive child process has stopped | The lock file descriptor is inherited by every mutating child process (not close-on-exec), so the lock stays held while any of them lives. Timeouts kill the child's process group before releasing |
| B11 | A crash after the claim but before the quarantine area exists leaves a claim that recovery never releases | The `pending` row records the item's parent directory and its identity. Recovery distinguishes "parent present, area or destination absent" (the move never happened: release) from "parent unavailable" (change nothing) |
| M1 | A read-only SQLite connection can still create `-wal` and `-shm` files | The dry-run promise is restated honestly: no change to the registry's contents, the action log, any git repository or the file tree. SQLite's own `-wal` and `-shm` sidecar files may be created and are not counted. P05-TS08 compares logical content |
| M2 | Local git calls can lazily fetch in a partial clone | Every local-only git call sets `GIT_NO_LAZY_FETCH=1`; a call that then fails for a missing object gives `unknown` or refuses |
| M3 | A crash after restore or purge commits but before `rmdir` leaves empty quarantine directories that block the parent forever | `doctor --fix` and every purge remove empty brot-owned quarantine directories that have no live row |
| C1 | Contract C4 forbids paths the effects must touch | C4 names the captured-source mapping and the git footprint (objects, `FETCH_HEAD`, the one tracking ref, the backup ref, the worktree's admin entry) |
| C2 | Two recovery rules for a `cleaning` object with no claim row contradict each other; "claim present, pending row missing" has no rule | One table with three rows: claim missing; pending row missing; both missing |
| C3 | P05-TS06 expects `BROT504:remote-url` where step 10b prescribes `BROT509` | `BROT504:remote-url` at stage 4; `BROT509` when it changes by step 10b |

Effect on the owner questions: Q-A (quarantine never copies) stands, with B2
and B9 added. Q-B (ignored files) now relies on the worktree capture in B3.
Q-C (named override keys) had no finding.

---

# Addendum: second round-2 review merged

`2026-11-14-s9-claude-round2.md` reports 4 blockers, 12 majors and 15 minors,
most verified in scratch repositories on macOS. Its findings are ordinary gaps,
inside the threat model. Resolutions (IDs prefixed `F-` are from this review):

| # | Finding | Resolution |
|---|---|---|
| F-B1 | "Evidence unavailable" never ends when the directory is gone for good: an object stays `cleaning` or `quarantined` forever | (a) For an item quarantined beside its original, the containing directory is the original's parent, and "original present" alone proves the capture never happened. (b) The `quarantine_items` row records the volume's mount root; evidence is unavailable only while that mount root is not mounted, otherwise a missing directory counts as absent and the both-absent rules apply. (c) An explicit exit for what remains: `brot doctor --fix --assume-lost <id>`, from an `agent` or `human` caller, ends the claim or the held row as lost and logs it |
| F-B2 | A worktree with a paused rebase passes every check; `git worktree remove` discards the autostash | A new non-overridable refusal key `operation-in-progress` (`BROT504`) when the worktree's git directory holds `rebase-merge/`, `rebase-apply/`, `MERGE_HEAD`, `CHERRY_PICK_HEAD`, `REVERT_HEAD`, `BISECT_LOG`, `sequencer/` or `MERGE_AUTOSTASH` |
| F-B3 | `git push --delete … <remote> <name>` can delete a same-named tag | Push the full ref: `git push --force-with-lease=refs/heads/<name>:<sha> <url> :refs/heads/<name>`. A departure from FR-DEL-7's literal command; list it in §9.7 |
| F-B4 | Same as Codex B8 (same-device bind mount) | See Codex B8: mount table plus, on Linux, mount IDs (`statx` `STATX_MNT_ID`) |
| F-M1 | Rename changes the root's ctime, so capture verification can never pass | The post-capture comparison excludes the root entry's ctime (step 10b still compares it) |
| F-M2 | Same as Codex B7 (deny entries not fully resolved) | See Codex B7 |
| F-M3 | A failure between the capture rename and the end of verification releases the claim with the item already moved | Any failure after the rename takes the move-back path. `doctor --fix` moves an unverified capture (a row without `verified_at`) back with an exclusive rename and releases; if the original path is occupied it stays `pending` and is reported |
| F-M4 | The lock directory follows `XDG_DATA_HOME` while `BROT_DB` moves the database | Locks live beside the database file, like `migrate.lock` |
| F-M5 | Cleaning children first dead-ends the parent; leftover quarantine directories block ancestors; same-path objects deadlock | A `quarantined` child whose item lies outside the plan's roots passes step 6e. `quarantine purge <id>…` is added. Emptied `<n>/`, `<obj-id>/`, `<machine_id>/` and `.brot-quarantine/` directories are removed on every exit path (success, release, move-back, `hard`). Objects of another type at the same path are exempt from 6e and end with the clean. P05-TS12 is corrected to match |
| F-M6 | Step 6e matches stored locator strings, so a child registered under a different spelling escapes | Step 6e matches by identity: each live path object is located and compared by `(st_dev, st_ino)` against the step-6a manifest, as well as by canonical path |
| F-M7 | Purge revives an object without a registration | After purge the object is `cleaned` unless a registration arrived after `moved_at`; then §3.4's revival rule applies (this replaces the round-1 decision under F-M1) |
| F-M8 | `checked-out` misses a branch under rebase in another worktree | Also refuse when any worktree's `rebase-merge/head-name`, `rebase-apply/head-name` or `BISECT_START` names the branch |
| F-M9 | A nested linked worktree inside a worktree plan is deleted | The linked-worktree deny rule applies to every `.git` file below the root of any plan, worktree plans included |
| F-M10 | `hidden-changes` refuses every sparse checkout; `remote-url` refuses every `pushInsteadOf` setup | `hidden-changes` refuses only when a `skip-worktree` path exists on disk. URL comparison normalizes both sides to host and path (lowercase host, no scheme, no user, no `.git` suffix) |
| F-M11 | The pinned fetch recurses into submodules; the tracking ref survives a delete in a single-branch clone | Add `--no-recurse-submodules`. Delete the tracking ref explicitly, at the leased commit, after the push |
| F-M12 | `doctor --fix` marks objects on an unmounted volume `gone` | A path whose containing directory is missing is `unknown`, not `gone`, in `doctor` too. **Fixed in P03 before it merges**; the design text follows |
| F-minor | 15 consistency and wording items (m1 to m15) | Fix all. m14: a worktree whose directory was deleted by hand is `gone`; cleaning it only runs `git worktree remove <path>` to drop the stale admin entry |
