# Applying the owner's automatic endings to the deletion design

Written by the coordinator on 2026-11-14. The second confirmation pass by
Codex did not confirm either of its items
(`2026-11-14-s9-codex-round4-confirm-2.md` in this folder). The owner decided
beforehand what then happens: the unconfirmed part is deferred to a later
project, nothing is fixed again, and P05 code starts. This edit removes the
deferred parts from the P05 design. It is the last edit before code.

Work on `docs/p05-s9-design-fixes` in
`/Users/stevemorin/c/bitrot-sanitation-s9fix`, on top of `da7c3fc`.
Documents only. Do not push.

## 1. The cross-volume copy is deferred (Codex item 1)

Not confirmed because of two reproduced losses on APFS that no metadata
comparison catches: a write through a memory mapping that leaves the file's
times unchanged, and a timestamp-preserving write to a later name of a
hard-link group.

Remove from P05: the transfer (steps T1 to T11), the cross-volume restore
(R1 to R8), the transfer manifest, the stability snapshot, "Fresh entries",
"Where the copy stage runs", "A clock that moves backward", the
operating-system-managed attribute list, the flush rules that exist only for
the copy, `PRAGMA fullfsync` where it exists only for the copy's markers, the
columns that exist only for it (`transfer_started_at`, `transfer_area_id`,
`manifest_sha256`, `source_delete_started_at`, `restore_publish_started_at`,
`source_left_path`), their recovery rows, their `--assume-lost` states,
their tests (P05-TS28, P05-TS29 and lines elsewhere), their tasks, and
V13 to V16 where they concern only the copy.

What P05 does instead, stated once and plainly:

- An item on another volume than the central area is captured by the same
  exclusive rename into the beside-item area on its own volume and stays
  `held` there. That is its quarantine. Restore is a same-volume exclusive
  rename back; purge and `hard` work there as they do in the central area.
- An item in the central area is always on the central area's volume, so a
  restore whose original path is on another volume cannot occur for an item
  P05 quarantined; say what `object restore` returns if the volumes differ
  anyway (for example the original's volume was replaced): a refusal that
  changes nothing.
- §9.7: FR-DEL-14's sentence "A cross-volume quarantine is a copy, then
  verify, then delete" is a departure again. Status: "deferred by the
  owner's decision of 2026-11-14 (automatic ending after the confirmation
  pass); see project P10". Keep the reason short and factual: two reproduced
  ways for the copy to replace newer content with older.
- §9.6: an item quarantined beside its original shares that volume's fate
  (a reboot that clears a tmpfs `/tmp`, removal of the volume); the plan and
  the result say where the item is held.

Keep everything the copy stage shared with the rest and that the reviewers
accepted: the record file, area markers and the area-marker lock, attempt
tokens, phase markers of capture, restore and destroy, the one deletion rule
inside attempt directories, the flush of the two directories before
`verified_at` (second reviewer m6).

## 2. Deleting a remote branch is deferred (Codex item 2)

Not confirmed because a repository whose `objects` directory is a symbolic
link to another repository's passes all four completeness tests, and the
other repository's garbage collection can then remove the objects behind
brot's backup ref. Reproduced with a remote-branch delete.

The owner's rule defers "the git cleanup the fix protects". That is the
remote-branch delete: it is the one clean in which brot itself removes the
last ref that kept the commits safe (the remote's). Worktree removal and
local-branch deletion stay in P05: neither removes a protection the commits
had (the branch survives a worktree removal; the FR-DEL-4 check and the
remote hold a local branch's commits), and the backup ref is an extra guard
there.

- Remove from P05: `GitFetchPinned`, `GitPushDeleteLeased`, the remote-branch
  effects and their recovery rows, the `remote-url` check where it serves
  only this effect, the recorded fetch and push URLs if nothing else reads
  them, the remote-branch rows of the tables, and their tests and tasks. Say
  in one place what `brot object clean` does for a remote branch in P05: it
  runs nothing, prints the leased command for a person to run
  (`git push --force-with-lease=refs/heads/<name>:<sha> <remote> :refs/heads/<name>`),
  and tells them to run `brot object mark-cleaned <id>` afterwards, as it
  already does for a cloud object. Choose the error code and wording by
  analogy with the cloud case and say which you used.
- The never-overridable keys: `remote-url` exists only for this effect. If it
  goes, the list holds seven keys; say so wherever "eight" appears, with the
  reason. Do not renumber or rename anything else.
- §9.7: FR-DEL-7's "brot executes git-remote cleanup itself: it deletes
  remote branches" is a departure for remote branches; closing a PR stays.
  Status: "deferred by the owner's decision of 2026-11-14; see project P11".
  The two approved FR-DEL-7 departures (backup ref name, full ref name in
  the push) stay recorded: the first still applies to local branches and
  worktrees, the second now describes the command brot prints.
- The completeness rule stays for local branches and worktrees exactly as
  written, and gains one more refusal, taken from the reviewer's own
  "smallest closing change" and marked as not confirmed by any reviewer: the
  `objects` directory of the common git directory, its `pack` directory and
  the object fan-out directories must not be symbolic links (tested without
  following links). Correct the sentence "With no alternates, every object
  git can find is in this repository's own object store" so that it claims
  only what the tests establish.

## 3. PROJECTS.md

- P05 goal, scope lines and Out of Scope: no cross-volume copy, no
  remote-branch delete; each with a pointer to its new project.
- The P05-T00 note: the second confirmation pass (Codex: neither item
  confirmed, with the three reproduced sequences in one line each); the
  automatic endings applied; "P05 code starts" with what is in scope.
- Two new project stubs after P05, in the file's format, status `[ ]`:
  - `P10: Cross-volume quarantine transfer` with the requirement
    (FR-DEL-14), what was designed and why it was deferred (the two
    reproduced sequences; a source-stability mechanism that covers writable
    mappings and timestamp-preserving writers is the open problem), and the
    pointer to the design text at commit `da7c3fc`.
  - `P11: Remote-branch deletion` with the requirement (FR-DEL-7), what was
    designed, why it was deferred (independent retention of the backup's
    objects is not established when an object store is shared at the
    file-system level), and the same pointer.
  Do not number anything P09: that number is taken on another branch.
- Retire P05 tests and tasks that only served the deferred parts with `[-]`
  and a one-clause reason; do not renumber survivors.

## 4. Care

This removes a large amount of accepted text. After editing, search the
design and PROJECTS.md for every name of a removed thing and report what the
search found: `T1`…`T11`, `R1`…`R8`, `transfer`, `manifest`, `.incoming`,
`.restoring`, `source_left_path`, `fullfsync`, `Fresh entries`, `allow-list`
or the file-system list, `provenance`, `GitFetchPinned`,
`GitPushDeleteLeased`, `remote-url`, `fetch_url`, `push_url`, `V13`…`V16`,
`P05-TS28`, `P05-TS29`. A surviving mention must be deliberate. Re-read §9.5,
§8.3 and §6.2 in full once afterwards.

A third item (the stale-entry plan for a hand-deleted worktree, the second
reviewer's) is still with its reviewer. I will message you with its outcome;
do not change that text meanwhile.

Hand back: the commits, the search results, the new count of
never-overridable keys, the size of §9 before and after, and anything the
removal forced you to decide.

## 5. Added after the second reviewer answered: a hand-deleted worktree with submodules is deferred

The second reviewer's final confirmation
(`2026-11-14-s9-claude-round4-confirm-2.md`) closed everything it had raised,
and did not confirm the stale-entry table as a whole: a paused operation
inside a submodule repository under the entry (for example a rebase with an
autostash) is deleted with no refusal. Its words: "The hole exists only for a
stale entry that has a `modules/` directory. Every other row of the table
held in my runs."

Automatic ending, applied as narrowly as that: in P05 brot does not clean a
stale entry that has a `modules/` directory holding any repository.

- In the stale-entry plan, such an entry refuses with the existing key
  `BROT504:submodules`, and in this plan that key cannot be cleared: the
  message says so and tells the person to drop the entry with git
  (`git worktree remove <path>`, or `git worktree prune`) after looking at
  what `modules/` holds. Say plainly that brot does not look inside those
  repositories in P05.
- Remove from the stale-entry table the rows that test a submodule
  repository (its commits, its index) and the fail-closed discovery rules
  that existed only for the `modules/` walk; the presence test replaces them.
  Keep every other row (HEAD, private refs, the entry's own index, an
  operation in progress, a lock, the owner-accepted loss).
- The live-worktree rules (`submodules`, `submodule-unpushed-commits`, the
  two keys that select `--force`) stay exactly as the reviewer confirmed
  them.
- PROJECTS.md: a third stub, `P12: Hand-deleted worktrees with submodules,
  and submodule follow-ups`, holding the deferred clean and the reviewer's
  four lesser points (a paused operation in a live worktree's submodule is
  deleted unlisted under the named `submodules` override; an entry made with
  `--no-checkout` has no index; a `BROT103` stop should name the git command
  that drops the entry; the `--work-tree` note). Retire or adjust the
  P05-TS25 lines that tested the removed rows.
- The P05-T00 note: one more line for this outcome.

Add `modules/` walk, `rev-list --all --not --remotes` with `--git-dir`, and
"stale" submodule rows to the list of names you search for afterwards.
