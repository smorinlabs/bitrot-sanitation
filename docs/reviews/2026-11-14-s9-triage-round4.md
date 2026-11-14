# Triage of round 4 of the deletion design review (P05-T00 gate)

Coordinator notes, 2026-11-14. Round 4 reviewed revision 3 at `915b66c`.
Reports: `2026-11-14-s9-codex-round4.md`, `2026-11-14-s9-claude-round4.md`.

## Result: the gate did not pass

| Reviewer | Gate | Blockers inside the threat model | Majors | Minors |
|---|---|---|---|---|
| Codex | BLOCKED | 2 | 0 | 0 |
| Second reviewer (Claude) | BLOCKED | 1 | 4 | 14 |

Blockers per round, both reviewers together: 22, 15, 14, 3. No blocker of
round 4 was found by both reviewers.

## The three blockers and where the pass rule sends each

| # | Found by | Component | Finding | Reproduced | Reviewer's smallest change | Route under the rule |
|---|---|---|---|---|---|---|
| 1 | Codex B1 | cross-volume copy | T4 records a source file's metadata only after reading it. A write through an already-open descriptor between the read and that record passes T7 and T10, and the older copy replaces the newer source. Same gap in R3, R4, R7 | Yes (python, forced ordering) | Record the metadata before and after the read; abandon unless both match; use that snapshot for T7 and T10 | Back to the owner |
| 2 | Codex B2 | branch and remote branch | A repository that borrows objects through git alternates (`git clone --shared`) passes the checks; its backup ref does not keep the objects when the donor garbage-collects | Yes for remote-branch delete; the reviewer says a separate run reproduced the loss for a borrowed worktree HEAD too | A non-overridable refusal for repositories with alternates | Narrow P05 to files and folders |
| 3 | Second reviewer B1 | branch and remote branch | In a shallow clone the backup ref holds only the commits above the shallow boundary; the remote branch is deleted and cannot be restored from the backup ref | Yes (depth-1 clone; restore push rejected) | Widen the `partial-clone` refusal to shallow repositories | Narrow P05 to files and folders |

Blockers 2 and 3 are two members of one class: a repository that does not
hold its own complete object history (partial clone, already refused; shallow;
alternates).

## Majors (second reviewer)

| # | Component | Finding | End state |
|---|---|---|---|
| M1 | recovery | The closed list of five `--assume-lost` states is narrower than the general rule stated elsewhere; three states normal recovery cannot end are outside it | Under the closed list those three never end |
| M2 | rename core | One process's empty-directory sweep can unlink `area.json` while another starts a capture in the same `<machine_id>/` | The captured item fails the identity check for good, and every later quarantine or `hard` clean on that volume refuses until a person empties the folder |
| M3 | worktree removal | Under a cleared `submodules` refusal, commits that exist only in the submodule's git directory are destroyed unseen | Reproduced with git |
| M4 | recovery | `object restore` and `doctor --fix` end a crashed `hard` clean in opposite ways | Read from the text |

Narrowing P05 to files and folders removes blockers 2 and 3 and M3. It does
not remove blocker 1 (the copy stage is files and folders) or M1, M2 and M4.
Every route forward therefore needs fixes that only a confirmation pass would
check.

## Checked by the coordinator after the round

The second reviewer inferred that the macOS attribute `com.apple.provenance`
makes most transfers refuse. Checked on macOS 27.2.1: three files created in
this session carried `0102003BBC4709DD289541`; an existing file created by
another application carried `010200EFEAC5CE65AF67CA`; writing a different
value returned exit 0 and changed nothing. So an item created under another
application than the one running brot would fail verification at T6: the
transfer refuses and the item stays beside its original. The safe direction,
but the copy stage would rarely complete on macOS until the design leaves
that operating-system-managed attribute out of the comparison (open
verification V14).

## Conduct note

The second reviewer ran `git status` once on the `bitrot-sanitation-s9fix`
checkout to verify it was unchanged, which its brief told it to leave alone;
it changed nothing.

## State

No design commit and no P05 code since `915b66c`. The pass rule sends this
result to the owner. Both review worktrees and the Codex session
(`01a1db21-0539-7390-9cad-3d024fa5daee`) are kept for a confirmation pass if
the owner allows one.

## Owner decisions after round 4, 2026-11-14

- How to proceed: **A, fix and confirm.** The three blockers, the four majors
  and the macOS provenance issue are fixed in the text; each reviewer then
  confirms only the fixes to its own findings. Worktrees, branches and the
  cross-volume copy all stay in P05. "No fifth round" becomes "no fifth full
  round".
- The four majors, reviewed with the owner one by one, each "Accept the fix":
  M1 (one general `--assume-lost` rule, three states added); M2 (one
  registry-wide lock around the area marker); M3 (a named, overridable refusal
  for unpushed submodule commits, listed in the plan); M4 (`restore` refuses
  once a deletion has started; `doctor --fix` finishes it).

The fix instructions are in `s9-round4-fix-brief.md`.

## Confirmation pass, Codex, 2026-11-14: NOT ALL CLOSED

Report: `2026-11-14-s9-codex-round4-confirm.md` (at `ef951a2`). Both original
findings are closed; each fix has a new blocker in it.

| Fix | New problem | Shown by |
|---|---|---|
| B1, "Fresh entries" (an entry's timestamps must be 3 seconds old) | The rule assumes the entry's timestamps and brot's clock are the same clock. On a filesystem stamped by a lagging server clock, a fresh write looks old; a same-size overwrite in the same tick during the copy passes T4, T6, T7 and T10, and the older copy replaces the newer source. The design lists this as a residual; the reviewer says a listed loss is not an enforced precondition | Inferred; arithmetic modelled; no real network filesystem |
| B2, the one rule (partial, shallow, alternates) | A filtered clone whose remote was removed and re-added has no partial-clone configuration left, is not shallow and has no alternates, but still lacks blobs (its `.promisor` pack remains) | Reproduced with git 2.54.0 |

Reviewer's smallest changes: make the clock assumption an enforced
prerequisite (refuse sources whose timestamp clock or resolution cannot meet
the guard); extend the predicate to surviving promisor-pack markers.

Coordinator's scratch test (git 2.54.0, Apple) of a direct check instead of
more indicators: `GIT_NO_LAZY_FETCH=1 git rev-list --objects --missing=error
<ref>` exits 0 on a full clone and 128 (`fatal: missing blob object …`) on a
filtered clone, with its configuration intact and with it removed. It exits 0
on a shallow clone (the walk stops at the boundary) and on a `--shared` clone
(objects are found through the alternate), so those two checks are still
needed.

## Confirmation pass, second reviewer, 2026-11-14: NOT ALL CLOSED

Report: `2026-11-14-s9-claude-round4-confirm.md`. 19 of 20 items closed. One
new blocker in the M3 fix (worktree removal): the stale-entry plan (the
worktree's directory was removed by hand, git still lists it) deletes
unpushed submodule commits held under the administrative entry with no
refusal. Reproduced. Seven minor points in the fixes.

## Where this leaves the gate

Three items are open after the confirmation passes, one per mechanism:

| Item | Component | Reviewer's smallest change | Coordinator's note |
|---|---|---|---|
| Lagging-clock write during the copy (Codex) | cross-volume copy | Enforce the clock assumption: refuse sources whose timestamps cannot meet the guard | Comparing the content again (a hash) immediately before each unlink needs no clock assumption and would remove the 3-second wait |
| Filtered clone with its configuration removed (Codex) | branch and remote branch | Also refuse surviving promisor-pack markers | A direct check (`git rev-list --objects --missing=error`) fails on every missing object whatever the cause; tested |
| Stale entry with unpushed submodule commits (second reviewer) | worktree removal | Run the submodule test against the entry's `modules/` repositories | Exact command given and reproduced by the reviewer |

Both passes found a hole in a fix made hours earlier. That pattern, and the
choice of what to do about the copy stage in particular, goes to the owner.

## Owner decision after the first confirmation pass, 2026-11-14

Option A: one more fix-and-confirm pass with automatic endings. The three
fail-closed fixes are applied and each reviewer confirms its own item. If the
copy stage is still not confirmed, it is deferred to a later project without
asking again (items on other volumes stay quarantined beside their
original). If a git fix is not confirmed, the git cleanup it protects is
deferred the same way. P05 code starts after this pass in every case. The
owner accepted the stated window for the copy stage: a write by a program
that holds the file open, between brot's last check and the delete.

Coordinator's tests before that decision: re-hashing a file while another
descriptor overwrites bytes behind the read position still matched the
manifest, so a content comparison cannot prove stability (the earlier claim
to the owner was corrected); `git rev-list --objects --missing=error` is
fooled by a replace ref unless `GIT_NO_REPLACE_OBJECTS=1` is set. Brief:
`s9-round4-fix2-brief.md`.

## Second (last) confirmation pass, 2026-11-14, at `da7c3fc`

| Reviewer | Item | Verdict | What blocked it | Reproduced |
|---|---|---|---|---|
| Codex | Copy stage | NOT CONFIRMED | A write through a memory mapping that leaves the file's times unchanged passes every comparison; also a timestamp-preserving write to a later hard-link name. The clock fix itself closed the earlier sequence | Yes, on APFS |
| Codex | Repository completeness | NOT CONFIRMED | A repository whose `objects` directory is a symbolic link to another repository's passes all four tests; the donor's garbage collection then removes what the backup ref points at | Yes, with a remote-branch delete |
| Second reviewer | Stale entry | NOT CLOSED | Everything it raised is closed; a paused operation inside a submodule repository under the entry (an autostash) is deleted with no refusal. "The hole exists only for a stale entry that has a `modules/` directory" | Yes |

Reports: `2026-11-14-s9-codex-round4-confirm-2.md`,
`2026-11-14-s9-claude-round4-confirm-2.md`.

## The owner's automatic endings, as applied by the coordinator

The owner decided beforehand: an unconfirmed part is deferred to a later
project, nothing is fixed again, and P05 code starts.

| Deferred from P05 | New project | What P05 does instead |
|---|---|---|
| The cross-volume copy (transfer and cross-volume restore) | P10 | An item on another volume stays quarantined beside its original and is restored by a same-volume rename |
| Deleting a remote branch | P11 | brot prints the leased command for a person to run, as it does for a cloud object |
| Cleaning a hand-deleted worktree whose entry holds submodule repositories | P12 | brot refuses and names the git command that drops the entry |

Reading of "the git cleanup the fix protects" for the completeness check: the
remote-branch delete, because it is the one clean in which brot itself removes
the last ref that kept the commits safe. Worktree removal and local-branch
deletion stay, with the completeness rule as written plus the reviewer's
suggested refusal of symlinked object directories (not confirmed by any
reviewer). Stated to the owner, who may narrow further.

In P05 after the endings: file and folder quarantine (same volume or beside
the item), `trash`, `hard`, restore, purge, worktree removal, local-branch
deletion, PR closing, recovery. Instructions for the edit:
`s9-endings-brief.md`.
