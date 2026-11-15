# Round 4 confirmation, second reviewer (Claude), at `ef951a2`

Saved by the coordinator on 2026-11-14 from the reviewer's hand-back.
Experiments in the reviewer's scratch directory (`e11`, `e12`, `e13`).

Confirmation: NOT ALL CLOSED

19 of 20 items are closed: B1 (shallow clone), M1, M2, M4, m1 to m14 (m1 and m4
accepted as listed limits), and the `com.apple.provenance` item. M3 is closed
with a new problem in the fix.

## New problem found while checking the M3 fix

Level: blocker by the round-4 definition. Component: worktree removal. Inside
the threat model. The route existed at `915b66c`; the reviewer did not report
it in round 4. Reproduced with git.

1. Linked worktree W has an initialized submodule `lib`. A commit c1 exists
   only in `<common-dir>/worktrees/W/modules/lib`. W's own branch is pushed.
2. The directory W is removed without git. Git still lists W as prunable. c1
   is still in the submodule repository under the administrative entry.
3. `brot object clean` on the `gone` worktree takes the stale-entry plan. Its
   check asks only `partial-clone`, `unborn-head`, `locked` and
   `operation-in-progress`; all pass. Neither `submodules` nor
   `submodule-unpushed-commits` is raised, and no override is needed.
4. `git worktree remove <path>` exits 0 and deletes the entry with
   `modules/lib`. Afterwards c1 is in no repository.

Sentences that allow it: §6.2 "Stale entry" ("The check asks what the
administrative entry can answer … The directory checks have nothing to
read."); the new check is defined on the directory; and the §9.6 sentence the
fix added says such a commit "is no longer deleted unseen".

Smallest change: in "Stale entry", for each repository under
`<common-dir>/worktrees/<entry>/modules/`, nested ones included, run
`rev-list --all --not --remotes` with `--git-dir` and an explicit
`--work-tree` (the stored `core.worktree` points into the missing directory;
without it the call exited 128, with it the call printed c1). A commit found
raises `submodule-unpushed-commits`, clearable by name with the commits in the
plan. Add the case to P05-TS25 and correct the §9.6 sentence. The reviewer
notes the same "nothing to read" sentence also skips the entry's index and
did not examine that.

## Minor points in the fixes

1. B1: the rule also refuses a worktree clean and a local-branch clean in a
   shallow clone, wider than the finding needed; the safe direction.
2. M1: "reports the object" should name the recovery tables of §8.3.
3. M2: no lock-order or deadlock problem found.
4. M2: say that the sweep lists `<machine_id>/` under the exclusive hold (it
   matters for a restore's staging area).
5. M2: a sweep that loses `try_lock` leaves a beside-item area holding only
   its marker; a clean of the parent then refuses with `BROT505` until a later
   sweep.
6. M3: `rev-list --all --not --remotes` also prints commits that are on the
   remote only under a tag; the refusal and the plan should say "on no
   remote-tracking branch".
7. M4: the older line of P05-TS09 still lists `object restore` as `BROT508`
   against a `cleaning` object without saying "lock held".

Conduct: worktree confirmed at `ef951a2`; only read-only git calls there;
experiments only in its scratch directory; no git command in the
`bitrot-sanitation-s9fix` checkout.
