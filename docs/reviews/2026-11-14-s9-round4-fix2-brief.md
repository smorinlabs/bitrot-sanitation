# Second fix pass after round 4 (the last one)

Written by the coordinator on 2026-11-14. The first confirmation pass closed
19 of the second reviewer's 20 items and both of Codex's original findings,
and found a hole in three of the fixes. The owner chose one more
fix-and-confirm pass **with automatic endings**: if the copy stage is still
not confirmed after this pass it is deferred to a later project; if a git fix
is not confirmed, the git cleanup it protects is deferred; P05 code starts
after this pass in every case. So this is the last edit of the design before
code. Read `2026-11-14-s9-codex-round4-confirm.md`,
`2026-11-14-s9-claude-round4-confirm.md` and the end of `s9-triage-round4.md`
in this folder first.

Work on `docs/p05-s9-design-fixes` in
`/Users/stevemorin/c/bitrot-sanitation-s9fix`, on top of `ef951a2`. Documents
only. Do not push. Do not touch the review worktrees.

The lesson of the first pass: two fixes listed known bad cases, and a
reviewer found a case not on the list. Every rule below must **fail closed**:
check the property directly, or allow only what is known good and refuse the
rest.

## 1. The copy stage: enforce the freshness rule's precondition (Codex)

Codex confirmed that the snapshot comparison and the "Fresh entries" rule are
sound under two assumptions: the entry's timestamps come from the same clock
brot reads, and that clock does not move backward. The design listed their
failure as a residual; it must instead refuse. Keep the snapshots and the
"Fresh entries" rule as they are. Add:

- **An allow-list of file-system types.** A transfer, and a cross-volume
  restore, runs only when the volume of the source and the volume of the
  destination each have a file-system type on a closed, named list of local
  file systems (name each one, per platform; the mount table the design
  already reads gives the type). Any other type, a network or FUSE file
  system, or a type that cannot be read, refuses the transfer: the item stays
  `held` where the capture put it, outcome `transfer-refused`, reason named.
  For a restore across such a volume say what the command returns and that
  the item stays `held` in the central area. The list grows only by name,
  through the P05-T01 spike.
- **A clock that moves backward.** State how brot notices it during a
  transfer or a restore (the real-time clock compared with the monotonic
  clock, at stated points, with a stated tolerance) and that it abandons
  before T9, and stops deleting after T9, when it does.
- **What remains, as an owner-accepted loss** (the owner accepted it on
  2026-11-14 with these words): a write by a program that still holds a file
  open, landing between brot's last comparison of that entry and its
  deletion. Label it owner-accepted in §9.6, and say plainly that no
  comparison can prove a file is unchanged while another program has it open.
  Do not add a content re-hash before the unlink: tested by the coordinator,
  a write behind the read position passes it, so it would add cost and a
  false sense of proof.
- Tests in P05-TS28 and P05-TS29: a source on a network type, a type not on
  the list, an unreadable type, and a clock set back during the copy; each
  must leave the source intact and the item restorable.

## 2. Repositories that lack their own history: check the property (Codex)

Replace "look for the signs of a partial clone" with a direct check, and keep
the two cases the direct check cannot see.

- **The direct check.** For exactly the commits the backup refs of this clean
  will hold (a remote branch: the tip after the pinned fetch; a local branch:
  its tip; a worktree: HEAD and every private ref), brot runs
  `git rev-list --objects --missing=error <commit>…` with
  `GIT_NO_LAZY_FETCH=1` and `GIT_NO_REPLACE_OBJECTS=1`; it must exit 0.
  Observed by the coordinator on git 2.54.0: exit 0 on a full clone; exit 128
  (`fatal: missing blob object …`) on a filtered clone with its configuration
  intact and with its remote removed and re-added (Codex's reproduced case);
  without `GIT_NO_REPLACE_OBJECTS=1` a replace ref that swaps the tip for a
  commit with an empty tree makes it exit 0, with it the check fails as it
  should. Say where it runs (after the pinned fetch and before any backup ref
  or deletion; and where stage 4 can already run it), that the time limit
  applies, and that hitting the limit or any other non-zero exit refuses.
  Say that it reads the whole history behind the commit and what that costs.
- **Still needed, because the direct check passes on both (observed):** the
  shallow test and the alternates test, as written.
- A `info/grafts` file in the common directory refuses too (not tested by
  anyone; say so): it alters the history the check walks.
- The configuration test for a partial clone may stay as an early refusal at
  stage 4; the direct check is what decides.
- Keep the key `partial-clone`, never overridable, the count of eight, and a
  message that names the case.
- Tests in P05-TS06, TS11, TS17: Codex's fixture (a filtered clone that keeps
  a local topic branch, remote removed and re-added) refuses before any
  deletion; the replace-ref fixture refuses.

## 3. A worktree whose directory was removed by hand: the stale-entry plan (second reviewer)

The plan said the administrative entry had "nothing to read" beyond four
checks. Give everything git still holds for that worktree exactly one
disposition, in a table like the one for live worktrees:

| Under the administrative entry | Disposition |
|---|---|
| HEAD | backup ref (as today) |
| Private refs | backup refs (as today) |
| Submodule repositories under `modules/`, nested ones included | The reviewer's exact test: `rev-list --all --not --remotes` with `--git-dir` and an explicit `--work-tree` (without it the call exits 128, because the stored `core.worktree` points into the missing directory). A commit found raises `submodule-unpushed-commits`, clearable by name, with the commits in the plan. No `submodules` key and no `--force` here |
| The index, when it holds changes that are staged and not committed | The staged content exists only as objects reachable from that index; removing the entry orphans them. Refuse with `dirty-tree`, clearable by name, with the staged paths in the plan. Say which command answers this from the entry alone |
| An operation in progress, a lock | The existing refusals |
| The reflog and every other file of the entry | Owner-accepted loss, as for a live worktree |

Correct the "nothing to read" sentence and the §9.6 sentence the M3 fix
added. Add the cases to P05-TS25. If a row cannot be answered from the entry
alone, say so in the hand-back; do not guess.

## 4. Minor points of the second reviewer's confirmation

Apply points 2, 4, 6 and 7 as written. For point 5 add one sentence (a sweep
that loses `try_lock` leaves the marker to a later sweep; until then a clean
of the parent refuses with `BROT505`). Point 6 changes wording to "on no
remote-tracking branch" wherever the submodule test is described. Points 1
and 3 need no change.

## 5. Records

In the P05-T00 note: the first confirmation pass (second reviewer 19 of 20
closed; Codex both closed; three holes in fixes); the owner's choice on
2026-11-14 of one more pass with automatic endings, stated exactly as in the
first paragraph of this brief. In the resolution map: a section for the
confirmation findings and their disposition. Add a file
`docs/reviews/2026-11-14-s9-round4-fixes-2.md` that lists, for each of the
three items and each minor point, what changed and where, written for the
reviewer who raised it; I will copy the two confirmation reports in myself.

## 6. Limits

Change nothing else. No renumbered steps, no renamed keys, no restructuring.
Hand back the commits, the per-item list, what you ran in scratch, and
anything you could not do as specified.
