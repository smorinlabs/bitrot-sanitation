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
